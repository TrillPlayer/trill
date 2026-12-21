//! The Classical section: the library's classical albums seen as composers,
//! works and recordings instead of artists and albums.
//!
//! Tags on classical music are usually thin and often wrong, so nothing here
//! depends on them being right:
//!
//! - An album is classical when at least half its songs have a classical
//!   genre (a stray "Opera" song on a pop album doesn't count), or an admin
//!   says so.
//! - A song's composer comes from its COMPOSER tag, else a composer named at
//!   the front of its title ("Satie_ Gymnopédie No. 1"), else an artist or
//!   album artist who is a known composer (Beethoven albums often credit
//!   Beethoven as the artist), else the album's one composer.
//! - Its work and movement come from the title ("Symphony No.3, Op.55:
//!   Scherzo"), else the WORK tag, else the album title when the song is
//!   plainly a movement ("II. Andante").
//!
//! The result is an index (`classical_*` tables) rebuilt after each scan
//! that changes something. Composers and works keep their ids from one
//! rebuild to the next, so links to them last.

pub mod essentials;
pub mod mover;
pub mod parse;

use crate::library::query::View;
use crate::library::{fold, AlbumId, DbResult, Library, TrackId, TrackInfo};
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::config::ParseOptions;
use lofty::tag::ItemKey;
use parse::{find_composer, known};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Tags the main scan doesn't keep, read from the files of classical songs.
#[derive(Default, Debug, Clone)]
struct Extra {
    work: Option<String>,
    movement: Option<String>,
    movement_no: Option<u16>,
    /// (name, role): conductor, orchestra, performers.
    credits: Vec<(String, String)>,
}

fn read_extra(path: &std::path::Path) -> Extra {
    let mut x = Extra::default();
    let Ok(probe) = Probe::open(path) else { return x };
    let Ok(tf) = probe.options(ParseOptions::new().read_cover_art(false).read_properties(false)).read() else { return x };
    let Some(tag) = tf.primary_tag().or_else(|| tf.first_tag()) else { return x };
    let text = |k: &ItemKey| tag.get_string(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let custom = |names: &[&str]| -> Vec<String> {
        tag.items().filter_map(|i| match i.key() {
            ItemKey::Unknown(k) if names.iter().any(|n| k.eq_ignore_ascii_case(n)) => i.value().text().map(|s| s.trim().to_string()),
            _ => None,
        }).filter(|s| !s.is_empty()).collect()
    };
    x.work = text(&ItemKey::Work);
    x.movement = text(&ItemKey::Movement);
    x.movement_no = text(&ItemKey::MovementNumber).and_then(|s| s.split('/').next().and_then(|n| n.trim().parse().ok()));
    for c in tag.get_strings(&ItemKey::Conductor) {
        x.credits.push((c.trim().to_string(), "conductor".into()));
    }
    for o in custom(&["ORCHESTRA", "ENSEMBLE", "TXXX:ORCHESTRA", "TXXX:ENSEMBLE", "----:com.apple.iTunes:ORCHESTRA"]) {
        x.credits.push((o, "orchestra".into()));
    }
    for p in tag.get_strings(&ItemKey::Performer).chain(custom(&["SOLOIST", "SOLOISTS"]).iter().map(|s| s.as_str())) {
        let (name, role) = parse::performer(p);
        x.credits.push((name, role.unwrap_or_default()));
    }
    x.credits.retain(|(n, _)| !n.is_empty());
    x
}

/// A track's place in the index, as worked out from its tags.
#[derive(Debug, Clone, Default)]
struct Placed {
    composer: Option<ComposerKey>,
    work: Option<String>,
    part: Option<String>,
    part_no: Option<u16>,
    /// "BWV 1068": from the title, else the WORK tag.
    catalogue: Option<String>,
    /// The title is the whole work: no movement in it, no work tag used.
    whole: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ComposerKey {
    Known(usize),
    Other(String),
}

impl ComposerKey {
    fn fold(&self) -> String {
        match self {
            ComposerKey::Known(i) => parse::name_key(known(*i).name),
            ComposerKey::Other(n) => parse::name_key(n),
        }
    }
    fn name(&self) -> &str {
        match self {
            ComposerKey::Known(i) => known(*i).name,
            ComposerKey::Other(n) => n,
        }
    }
}

/// A composer tag can hold two names ("Ray Evans/Jay Livingston"): the first.
fn first_credit(s: &str) -> &str {
    s.split(['/', ';']).next().unwrap_or(s).trim()
}

fn place(t: &TrackInfo, x: &Extra, album_artist: Option<&str>) -> Placed {
    let mut p = Placed::default();
    let mut title = t.title.clone();
    if let Some((c, rest)) = parse::composer_in_title(&t.title) {
        p.composer = Some(ComposerKey::Known(c));
        title = rest;
    }
    // Never change a file or alias a miscredited person to another composer.
    let credit = t.artists.first().and_then(|(_, artist)| {
        parse::recording_credit(artist, &t.title, t.composers.first().map_or("", |(_, n)| n.as_str()))
    });
    if let Some((c, clean)) = credit {
        p.composer = Some(ComposerKey::Known(c));
        if !clean.is_empty() {
            title = clean.to_string();
        }
    } else if let Some((_, name)) = t.composers.first() {
        // A COMPOSER tag beats a name in the title.
        let name = first_credit(name);
        p.composer = Some(match find_composer(name, true) {
            Some(i) => ComposerKey::Known(i),
            None if !name.is_empty() => {
                // "Traditional_ Deep River" also has a Traditional tag.
                if let Some((prefix, rest)) = parse::unknown_composer_in_title(&t.title)
                    && parse::name_key(&prefix) == parse::name_key(name)
                {
                    title = rest;
                }
                ComposerKey::Other(name.to_string())
            }
            None => return p,
        });
    }
    if p.composer.is_none() {
        p.composer = t.artists.iter().map(|a| a.1.as_str()).chain(album_artist)
            .find_map(|a| find_composer(a, false)).map(ComposerKey::Known);
    }
    if p.composer.is_none()
        && let Some((who, rest)) = parse::unknown_composer_in_title(&t.title)
    {
        p.composer = Some(ComposerKey::Other(who));
        title = rest;
    }
    let (work, part) = parse::work_and_part(&title);
    p.whole = work.is_some() && part.is_none() && x.movement.is_none();
    p.work = work;
    p.part = x.movement.clone().or(part);
    p.catalogue = p.work.as_deref().and_then(parse::catalogue).or_else(|| x.work.as_deref().and_then(parse::catalogue));
    if p.work.is_none() {
        p.work = x.work.as_deref().map(|w| {
            let w = parse::composer_in_title(w).map(|(_, r)| r).unwrap_or_else(|| w.to_string());
            parse::work_and_part(&w).0.unwrap_or(w)
        }).or_else(|| Some(parse::album_as_work(&t.album)).filter(|w| !w.is_empty() && !parse::generic_album(&t.album)));
    }
    p.part_no = x.movement_no.or_else(|| p.part.as_deref().and_then(parse::movement_number));
    p
}

/// Albums that count as classical: everything in the Classical library,
/// as if an admin had added each by hand. Music is never looked at.
fn classical_albums(c: &rusqlite::Connection) -> DbResult<Vec<(AlbumId, bool)>> {
    let mut st = c.prepare("SELECT id FROM albums WHERE kind = 2 AND tracks > 0")?;
    st.query_map([], |r| Ok((r.get::<_, AlbumId>(0)?, true)))?.collect()
}

/// Rebuild the index from the library. Quick: only classical albums are
/// looked at, and only files changed since last time are opened.
pub fn rebuild(lib: &Library) -> DbResult<usize> {
    let albums = lib.db.read(classical_albums)?;
    let album_ids: Vec<String> = albums.iter().map(|(id, _)| id.to_string()).collect();
    let tracks: Vec<TrackInfo> = if album_ids.is_empty() { vec![] } else {
        lib.db.read(|c| {
            let mut st = c.prepare(&format!("SELECT {} {} WHERE t.album_id IN ({}) ORDER BY t.album_id, t.disc, t.track_no, t.file",
                crate::library::TRACK_COLS, crate::library::TRACK_FROM, album_ids.join(",")))?;
            st.query_map([], crate::library::track_from_row)?.collect()
        })?
    };
    let cached: HashMap<TrackId, (i64, Extra)> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT track_id, mtime, work, movement, movement_no, credits FROM classical_tags")?;
        st.query_map([], |r| {
            let credits: Vec<(String, String)> = serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default();
            Ok((r.get(0)?, (r.get(1)?, Extra { work: r.get(2)?, movement: r.get(3)?, movement_no: r.get(4)?, credits })))
        })?.collect()
    })?;
    let mut extras: HashMap<TrackId, Extra> = HashMap::new();
    let mut fresh: Vec<(TrackId, i64)> = Vec::new();
    for t in &tracks {
        match cached.get(&t.id) {
            Some((mtime, x)) if *mtime == t.mtime => { extras.insert(t.id, x.clone()); }
            _ => {
                extras.insert(t.id, read_extra(&t.path));
                fresh.push((t.id, t.mtime));
            }
        }
    }

    // Place every track, then settle each album's loose ends: a song with no
    // composer on a one-composer album is that composer's.
    let mut placed: Vec<(TrackInfo, Placed)> = tracks.into_iter().map(|t| {
        let aa = t.album_artist.as_ref().map(|a| a.1.clone());
        let p = place(&t, &extras[&t.id], aa.as_deref());
        (t, p)
    }).collect();
    let mut by_album: BTreeMap<AlbumId, Vec<usize>> = BTreeMap::new();
    for (i, (t, _)) in placed.iter().enumerate() {
        by_album.entry(t.album_id.unwrap_or(0)).or_default().push(i);
    }
    let manual: HashSet<AlbumId> = albums.iter().filter(|(_, m)| *m).map(|(id, _)| *id).collect();
    let mut dropped: HashSet<AlbumId> = HashSet::new();
    for (album, idx) in &by_album {
        // Genre alone lets in pop albums tagged "Opera" and crossover
        // records: a classical album has composers Trill knows on at least
        // a third of it (an admin can add any album by hand).
        let known = idx.iter().filter(|i| matches!(placed[**i].1.composer, Some(ComposerKey::Known(_)))).count();
        if known * 3 < idx.len() && !manual.contains(album) {
            dropped.insert(*album);
            continue;
        }
        let composers: HashSet<&ComposerKey> = idx.iter().filter_map(|i| placed[*i].1.composer.as_ref()).collect();
        if composers.len() != 1 {
            continue;
        }
        let only = (*composers.iter().next().unwrap()).clone();
        for i in idx {
            placed[*i].1.composer.get_or_insert_with(|| only.clone());
        }
        // An album named after one of the composer's works ("Handel's
        // Messiah Complete") whose songs name no work of their own: that
        // work, with the songs as its parts in album order.
        if let ComposerKey::Known(c) = only
            && idx.len() >= 3
            && idx.iter().all(|i| placed[*i].1.catalogue.is_none() && extras[&placed[*i].0.id].work.is_none())
            && let Some(e) = essentials::named_in_album(c, &placed[idx[0]].0.album)
        {
            let e = &essentials::list()[e];
            for (n, i) in idx.iter().enumerate() {
                let (t, p) = &mut placed[*i];
                let title = parse::composer_in_title(&t.title).map_or_else(|| t.title.clone(), |(_, rest)| rest);
                p.work = Some(e.title.to_string());
                p.catalogue = e.catalogue.map(str::to_string);
                p.part = Some(parse::tidy_title(&title));
                p.part_no = Some(n as u16 + 1);
                p.whole = false;
            }
            continue;
        }
        // One composer, and no song names a work or movement: the album is
        // the work and its songs the parts ("Glassworks": "Opening",
        // "Floe"...). Not for collections of separate pieces.
        let (first, _) = &placed[idx[0]];
        let collection = first.compilation || parse::generic_album(&first.album);
        if idx.len() >= 3 && !collection && idx.iter().all(|i| placed[*i].1.whole && placed[*i].1.catalogue.is_none()) {
            let work = parse::album_as_work(&first.album);
            if !work.is_empty() {
                for i in idx {
                    let p = &mut placed[*i].1;
                    p.part = p.work.take();
                    p.work = Some(work.clone());
                    p.whole = false;
                }
            }
        }
    }
    placed.retain(|(t, _)| !dropped.contains(&t.album_id.unwrap_or(0)));

    let total = placed.len();
    lib.db.write(|c| {
        let tx = c.transaction()?;
        for (id, mtime) in &fresh {
            let x = &extras[id];
            tx.execute("INSERT OR REPLACE INTO classical_tags(track_id, mtime, work, movement, movement_no, credits) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, mtime, x.work, x.movement, x.movement_no, serde_json::to_string(&x.credits).unwrap_or_default()])?;
        }
        tx.execute("DELETE FROM classical_tracks", [])?;
        let mut composer_ids: HashMap<String, i64> = HashMap::new();
        // Works are named by their longest spelling: "Symphony No. 3 in E
        // flat major, Op. 55" rather than "Symphony 3".
        let mut work_titles: HashMap<(i64, String), (String, Option<String>)> = HashMap::new();
        let mut rows: Vec<(TrackId, AlbumId, Option<i64>, Option<(i64, String)>, &Placed)> = Vec::new();
        for (t, p) in &placed {
            let composer = match &p.composer {
                Some(k) => {
                    let key = k.fold();
                    let id = match composer_ids.get(&key) {
                        Some(id) => *id,
                        None => {
                            let (short, born, died, period, nation) = match k {
                                ComposerKey::Known(i) => {
                                    let c = known(*i);
                                    (c.short.to_string(), c.born, c.died, Some(c.period), Some(c.nation))
                                }
                                ComposerKey::Other(n) => (n.rsplit(' ').next().unwrap_or(n).to_string(), None, None, None, None),
                            };
                            let sort = match k {
                                ComposerKey::Known(i) => format!("{} {}", fold(known(*i).short), fold(known(*i).name)),
                                ComposerKey::Other(n) => fold(n.rsplit(' ').next().unwrap_or(n)),
                            };
                            tx.execute("INSERT INTO classical_composers(name, fold, short, sort, born, died, period, nation) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                                        ON CONFLICT(fold) DO UPDATE SET name = excluded.name, short = excluded.short, sort = excluded.sort,
                                        born = excluded.born, died = excluded.died, period = excluded.period, nation = excluded.nation",
                                params![k.name(), key, short, sort, born, died, period, nation])?;
                            let id: i64 = tx.query_row("SELECT id FROM classical_composers WHERE fold = ?1", [&key], |r| r.get(0))?;
                            composer_ids.insert(key, id);
                            id
                        }
                    };
                    Some(id)
                }
                None => None,
            };
            let work = match (composer, &p.work) {
                (Some(cid), Some(w)) => {
                    // A catalogue number ties spellings together: "Orchestral
                    // Suite No. 3" tagged BWV 1068 is "Suite No. 3, BWV 1068".
                    let key = p.catalogue.as_deref().and_then(parse::work_catalogue).unwrap_or_else(|| parse::work_key(w));
                    if key.is_empty() { None } else {
                        let e = work_titles.entry((cid, key.clone())).or_insert_with(|| (w.clone(), None));
                        if w.chars().count() > e.0.chars().count() {
                            e.0 = w.clone();
                        }
                        if e.1.is_none() {
                            e.1 = p.catalogue.clone();
                        }
                        Some((cid, key))
                    }
                }
                _ => None,
            };
            rows.push((t.id, t.album_id.unwrap_or(0), composer, work, p));
        }
        let mut work_ids: HashMap<(i64, String), i64> = HashMap::new();
        for ((cid, key), (title, cat)) in &work_titles {
            tx.execute("INSERT INTO classical_works(composer_id, key, title, catalogue) VALUES(?1, ?2, ?3, ?4)
                        ON CONFLICT(composer_id, key) DO UPDATE SET title = excluded.title, catalogue = excluded.catalogue",
                params![cid, key, title, cat.clone().or_else(|| parse::catalogue(title))])?;
            let id: i64 = tx.query_row("SELECT id FROM classical_works WHERE composer_id = ?1 AND key = ?2", params![cid, key], |r| r.get(0))?;
            work_ids.insert((*cid, key.clone()), id);
        }
        for (track, album, composer, work, p) in rows {
            let wid = work.and_then(|w| work_ids.get(&w).copied());
            tx.execute("INSERT INTO classical_tracks(track_id, album_id, composer_id, work_id, part, part_no) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![track, album, composer, wid, p.part, p.part_no])?;
        }
        tx.execute_batch(
            "DELETE FROM classical_works WHERE id NOT IN (SELECT work_id FROM classical_tracks WHERE work_id IS NOT NULL);
             DELETE FROM classical_composers WHERE id NOT IN (SELECT composer_id FROM classical_tracks WHERE composer_id IS NOT NULL);
             DELETE FROM classical_tags WHERE track_id NOT IN (SELECT track_id FROM classical_tracks);
             UPDATE classical_composers SET artist_id = (SELECT a.id FROM artists a WHERE a.fold = classical_composers.fold
               OR a.name = classical_composers.name LIMIT 1);",
        )?;
        // Composers the library spells another listed way ("Пётр Ильич
        // Чайковский" for Tchaikovsky) still get their artist page.
        let unlinked: Vec<(i64, usize)> = tx
            .prepare("SELECT id, name FROM classical_composers WHERE artist_id IS NULL")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .filter_map(|(id, name)| find_composer(&name, false).map(|k| (id, k)))
            .collect();
        if !unlinked.is_empty() {
            let artists: Vec<(i64, String)> = tx
                .prepare("SELECT id, name FROM artists WHERE (roles & 1) != 0")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(Result::ok)
                .collect();
            for (cid, k) in unlinked {
                if let Some((aid, _)) = artists.iter().find(|(_, n)| find_composer(n, false) == Some(k)) {
                    tx.execute("UPDATE classical_composers SET artist_id = ?1 WHERE id = ?2", params![aid, cid])?;
                }
            }
        }
        tx.commit()
    })?;
    Ok(total)
}

/// Brief, sourced programme notes for composers or pieces with no article.
/// Match the full title apart from parenthetical arrangement credits.
pub fn introduction(composer: &str, work: Option<&str>) -> Option<Value> {
    let title = work.unwrap_or("").split(" (").next()?.trim();
    include_str!("notes.txt").lines().filter(|line| !line.starts_with('#')).find_map(|line| {
        let mut fields = line.splitn(5, '|');
        if fields.next()? != composer || fields.next()? != title {
            return None;
        }
        Some(json!({"source": fields.next()?, "url": fields.next()?, "text": fields.next()?}))
    })
}

/// Bumped when the rules change, so the next scan rebuilds the index.
const VERSION: &str = "9";
const VERSION_KEY: &str = "classical_index";

/// Whether the index predates the current rules (or was never built).
pub fn stale(lib: &Library) -> bool {
    lib.db.get_setting(VERSION_KEY).as_deref() != Some(VERSION)
}

/// Rebuild, logging rather than failing.
pub fn refresh(lib: &Library) {
    let t0 = std::time::Instant::now();
    match rebuild(lib) {
        Ok(n) => {
            lib.db.set_setting(VERSION_KEY, Some(VERSION));
            tracing::info!("classical index: {n} song(s) in {:?}", t0.elapsed())
        }
        Err(e) => tracing::warn!("classical index failed: {e}"),
    }
}

fn visible(v: Option<&View>, id: TrackId) -> bool {
    v.is_none_or(|v| v.tracks.get(id))
}

fn life(born: Option<u16>, died: Option<u16>) -> Option<String> {
    match (born, died) {
        (Some(b), Some(d)) => Some(format!("{b}–{d}")),
        (Some(b), None) => Some(format!("born {b}")),
        _ => None,
    }
}

fn composer_json(r: &rusqlite::Row) -> DbResult<Value> {
    let born: Option<u16> = r.get(4)?;
    let died: Option<u16> = r.get(5)?;
    Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "short": r.get::<_, String>(2)?,
        "born": born, "died": died, "life": life(born, died), "period": r.get::<_, Option<String>>(6)?,
        "nation": r.get::<_, Option<String>>(7)?, "artist_id": r.get::<_, Option<i64>>(8)?}))
}

const COMPOSER_COLS: &str = "c.id, c.name, c.short, c.sort, c.born, c.died, c.period, c.nation, c.artist_id";

/// Rows of the index a view may see: (track, album, composer, work).
fn rows(lib: &Library, v: Option<&View>, filter: &str, arg: Option<i64>) -> DbResult<Vec<(TrackId, AlbumId, Option<i64>, Option<i64>)>> {
    lib.db.read(|c| {
        let mut st = c.prepare(&format!("SELECT ct.track_id, ct.album_id, ct.composer_id, ct.work_id FROM classical_tracks ct WHERE {filter}"))?;
        let map = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        let all: Vec<_> = match arg {
            Some(a) => st.query_map([a], map)?.collect::<DbResult<_>>()?,
            None => st.query_map([], map)?.collect::<DbResult<_>>()?,
        };
        Ok(all.into_iter().filter(|r: &(TrackId, AlbumId, Option<i64>, Option<i64>)| visible(v, r.0)).collect())
    })
}

/// The front page: composers by period, and the classical albums.
pub fn home(lib: &Library, v: Option<&View>) -> DbResult<Value> {
    let rows = rows(lib, v, "1", None)?;
    let mut tracks: HashMap<i64, usize> = HashMap::new();
    let mut works: HashMap<i64, HashSet<i64>> = HashMap::new();
    let mut art: HashMap<i64, Vec<TrackId>> = HashMap::new();
    let mut seen_albums: HashMap<i64, HashSet<AlbumId>> = HashMap::new();
    let albums: HashSet<AlbumId> = rows.iter().map(|r| r.1).collect();
    for (t, al, c, w) in &rows {
        let Some(c) = c else { continue };
        *tracks.entry(*c).or_default() += 1;
        if let Some(w) = w {
            works.entry(*c).or_default().insert(*w);
        }
        if seen_albums.entry(*c).or_default().insert(*al) {
            art.entry(*c).or_default().push(*t);
        }
    }
    let composers: Vec<Value> = lib.db.read(|c| {
        let mut st = c.prepare(&format!("SELECT {COMPOSER_COLS} FROM classical_composers c ORDER BY c.born IS NULL, c.born, c.sort"))?;
        st.query_map([], composer_json)?.collect()
    })?;
    let mut periods: Vec<Value> = Vec::new();
    let mut by_period: BTreeMap<usize, Vec<Value>> = BTreeMap::new();
    for mut c in composers {
        let id = c["id"].as_i64().unwrap_or(0);
        let Some(n) = tracks.get(&id) else { continue };
        c["tracks"] = json!(n);
        c["works"] = json!(works.get(&id).map_or(0, |w| w.len()));
        c["albums"] = json!(seen_albums.get(&id).map_or(0, |a| a.len()));
        c["art"] = json!(art.get(&id).map(|a| a.iter().take(3).collect::<Vec<_>>()).unwrap_or_default());
        let at = c["period"].as_str().and_then(|p| parse::PERIODS.iter().position(|(n, _)| *n == p)).unwrap_or(parse::PERIODS.len());
        by_period.entry(at).or_default().push(c);
    }
    for (at, list) in by_period {
        let (name, span) = parse::PERIODS.get(at).copied().unwrap_or(("Other composers", ""));
        periods.push(json!({"period": name, "span": span, "composers": list}));
    }
    let unplaced = rows.iter().filter(|r| r.2.is_none()).count();
    Ok(json!({"periods": periods, "albums": album_list(lib, &albums)?, "tracks": rows.len(), "unplaced": unplaced}))
}

fn album_list(lib: &Library, ids: &HashSet<AlbumId>) -> DbResult<Vec<Value>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let list = ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    lib.db.read(|c| {
        let mut st = c.prepare(&format!(
            "SELECT al.id, al.title, COALESCE(a.name, ''), al.year, al.art_track, al.tracks, al.compilation, al.artist_id,
               (SELECT group_concat(short, ', ') FROM (SELECT cc.short FROM classical_tracks ct JOIN classical_composers cc ON cc.id = ct.composer_id
                  WHERE ct.album_id = al.id GROUP BY cc.id ORDER BY COUNT(*) DESC LIMIT 3)),
               (SELECT COUNT(DISTINCT composer_id) FROM classical_tracks WHERE album_id = al.id)
             FROM albums al LEFT JOIN artists a ON a.id = al.artist_id WHERE al.id IN ({list}) ORDER BY al.sort"))?;
        st.query_map([], |r| Ok(json!({"id": r.get::<_, u32>(0)?, "album": r.get::<_, String>(1)?, "artist": r.get::<_, String>(2)?,
            "year": r.get::<_, u16>(3)?, "artwork_track_id": r.get::<_, Option<u32>>(4)?, "tracks": r.get::<_, u32>(5)?,
            "compilation": r.get::<_, i64>(6)?, "artist_id": r.get::<_, Option<u32>>(7)?,
            "composers": r.get::<_, Option<String>>(8)?, "composer_count": r.get::<_, i64>(9)?})))?.collect()
    })
}

struct TrackRow {
    id: TrackId,
    album: AlbumId,
    work: Option<i64>,
    title: String,
    part: Option<String>,
    part_no: Option<u16>,
    duration_ms: u32,
}

// Compilations can scatter the numbered parts of one piece. Order only
// complete runs of explicitly numbered parts, leaving album playback alone.
const RECORDING_ORDER: &str = "ct.album_id, ct.work_id,
    CASE WHEN ct.work_id IS NOT NULL AND
        min(coalesce(ct.part GLOB 'Part [0-9]*' AND ct.part_no IS NOT NULL, 0))
            OVER (PARTITION BY ct.album_id, ct.work_id)
    THEN ct.part_no END, t.disc, t.track_no, t.file";

fn track_rows(lib: &Library, v: Option<&View>, filter: &str, arg: i64) -> DbResult<Vec<TrackRow>> {
    let all: Vec<TrackRow> = lib.db.read(|c| {
        let mut st = c.prepare(&format!(
            "SELECT ct.track_id, ct.album_id, ct.work_id, t.title, ct.part, ct.part_no, t.duration_ms FROM classical_tracks ct
             JOIN tracks t ON t.id = ct.track_id WHERE {filter} ORDER BY {RECORDING_ORDER}"))?;
        st.query_map([arg], |r| Ok(TrackRow { id: r.get(0)?, album: r.get(1)?, work: r.get(2)?, title: r.get(3)?, part: r.get(4)?,
            part_no: r.get(5)?, duration_ms: r.get(6)? }))?.collect()
    })?;
    Ok(all.into_iter().filter(|t| visible(v, t.id)).collect())
}

/// Who plays on a set of tracks: conductor, orchestra and soloists from the
/// tags, else the credited artists who aren't the composer.
fn performers(lib: &Library, tracks: &[TrackId], composer: Option<&str>) -> DbResult<Vec<Value>> {
    if tracks.is_empty() {
        return Ok(vec![]);
    }
    let list = tracks.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let (tagged, artists): (Vec<String>, Vec<(String, i64)>) = lib.db.read(|c| {
        let mut st = c.prepare(&format!("SELECT credits FROM classical_tags WHERE track_id IN ({list})"))?;
        let tagged = st.query_map([], |r| r.get(0))?.collect::<DbResult<Vec<String>>>()?;
        let mut st = c.prepare(&format!(
            "SELECT a.name, a.id FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id IN ({list}) AND ta.role = 0
             UNION ALL SELECT a.name, a.id FROM tracks t JOIN albums al ON al.id = t.album_id JOIN artists a ON a.id = al.artist_id WHERE t.id IN ({list})"))?;
        let artists = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<DbResult<_>>()?;
        Ok((tagged, artists))
    })?;
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let composer = composer.map(parse::name_key);
    fn add(out: &mut Vec<Value>, seen: &mut HashSet<String>, composer: Option<&String>, name: &str, role: &str, id: Option<i64>) {
        let k = parse::name_key(name);
        if k.is_empty() || k == "various artists" || Some(&k) == composer || find_composer(name, false).is_some() || !seen.insert(k) {
            return;
        }
        out.push(json!({"name": name, "role": (!role.is_empty()).then_some(role), "artist_id": id}));
    }
    for j in &tagged {
        let credits: Vec<(String, String)> = serde_json::from_str(j).unwrap_or_default();
        for (n, r) in credits.iter().filter(|(_, r)| r == "conductor") {
            add(&mut out, &mut seen, composer.as_ref(), n, r, None);
        }
        for (n, r) in credits.iter().filter(|(_, r)| r != "conductor") {
            add(&mut out, &mut seen, composer.as_ref(), n, r, None);
        }
    }
    for (name, id) in &artists {
        // "David Parry & London Philharmonic Orchestra" is two credits.
        if name.contains(" & ") && name.split(" & ").all(|p| seen.contains(&parse::name_key(p))) {
            continue;
        }
        add(&mut out, &mut seen, composer.as_ref(), name, "", Some(*id));
    }
    Ok(out)
}

/// Words rips put in artist tags in place of a name.
const ROLE_WORDS: &[&str] = &["compositeur", "composer", "interprete", "performer", "artist", "artiste", "orchestra", "orchestre", "soloist", "soliste", "conductor", "chef d orchestre", "direction"];

/// Who plays the classical music: orchestras, conductors, ensembles and
/// soloists, most played first, then those on the most recordings, with
/// the composers they play most.
pub fn performer_list(lib: &Library, v: Option<&View>) -> DbResult<Value> {
    let rows = rows(lib, v, "1", None)?;
    let (shorts, plays): (HashMap<i64, (String, String)>, HashMap<TrackId, i64>) = lib.db.read(|c| {
        let mut st = c.prepare("SELECT id, name, short FROM classical_composers")?;
        let shorts = st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?.collect::<DbResult<_>>()?;
        let mut st = c.prepare("SELECT ct.track_id, s.plays FROM classical_tracks ct JOIN tracks t ON t.id = ct.track_id
            JOIN dirs d ON d.id = t.dir_id JOIN stats s ON s.path = d.path || '/' || t.file WHERE s.plays > 0")?;
        let plays = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<DbResult<_>>()?;
        Ok((shorts, plays))
    })?;
    // Each recording: an album's songs of one work (or one composer).
    let mut groups: BTreeMap<(AlbumId, Option<i64>, Option<i64>), Vec<TrackId>> = BTreeMap::new();
    for (t, al, c, w) in &rows {
        groups.entry((*al, *w, if w.is_some() { None } else { *c })).or_default().push(*t);
    }
    let composer_of: HashMap<TrackId, i64> = rows.iter().filter_map(|r| r.2.map(|c| (r.0, c))).collect();
    #[derive(Default)]
    struct Who { name: String, artist_id: Option<i64>, role: Option<String>, recordings: usize, plays: i64, composers: HashMap<i64, usize> }
    let mut who: HashMap<String, Who> = HashMap::new();
    for ids in groups.values() {
        let composer = composer_of.get(&ids[0]).and_then(|c| shorts.get(c)).map(|(n, _)| n.as_str());
        for p in performers(lib, ids, composer)? {
            // Rips credit roles as people: "compositeur", "interprète - Christophe Coin".
            let raw = p["name"].as_str().unwrap_or_default();
            let name = raw.split_once(" - ").filter(|(role, _)| ROLE_WORDS.contains(&fold(role).as_str())).map_or(raw, |(_, n)| n.trim());
            if ROLE_WORDS.contains(&fold(name).as_str()) || find_composer(name, false).is_some() {
                continue;
            }
            let w = who.entry(parse::name_key(name)).or_insert_with(|| Who { name: name.to_string(), ..Default::default() });
            w.artist_id = w.artist_id.or(p["artist_id"].as_i64());
            w.role = w.role.take().or(p["role"].as_str().map(str::to_string));
            w.recordings += 1;
            w.plays += ids.iter().filter_map(|t| plays.get(t)).sum::<i64>();
            for t in ids {
                if let Some(c) = composer_of.get(t) {
                    *w.composers.entry(*c).or_default() += 1;
                }
            }
        }
    }
    // "David Parry & London Philharmonic Orchestra" counts for each of them
    // when both are listed in their own right.
    let pairs: Vec<(String, Vec<String>)> = who.iter().filter(|(_, w)| w.name.contains(" & "))
        .map(|(k, w)| (k.clone(), w.name.split(" & ").map(parse::name_key).collect())).collect();
    for (k, parts) in pairs {
        if parts.iter().all(|p| who.contains_key(p)) {
            let pair = who.remove(&k).unwrap();
            for p in parts {
                let w = who.get_mut(&p).unwrap();
                w.plays += pair.plays;
                w.recordings += pair.recordings;
                for (c, n) in &pair.composers {
                    *w.composers.entry(*c).or_default() += n;
                }
            }
        }
    }
    let mut list: Vec<Who> = who.into_values().collect();
    // Credits from tags name people without an artist page link: find it.
    lib.db.read(|c| {
        let mut st = c.prepare("SELECT id FROM artists WHERE fold = ?1")?;
        for w in list.iter_mut().filter(|w| w.artist_id.is_none()) {
            w.artist_id = st.query_row([fold(&w.name)], |r| r.get(0)).optional()?;
        }
        Ok(())
    })?;
    list.sort_by(|a, b| b.plays.cmp(&a.plays).then(b.recordings.cmp(&a.recordings)).then_with(|| fold(&a.name).cmp(&fold(&b.name))));
    Ok(json!({"performers": list.into_iter().map(|w| {
        let mut top: Vec<(i64, usize)> = w.composers.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let composers: Vec<Value> = top.iter().take(3).filter_map(|(c, _)| shorts.get(c).map(|(_, short)| json!({"id": c, "short": short}))).collect();
        json!({"name": w.name, "artist_id": w.artist_id, "role": w.role, "recordings": w.recordings, "plays": w.plays, "composers": composers})
    }).collect::<Vec<_>>()}))
}

fn recordings(lib: &Library, tracks: Vec<TrackRow>, composer: &str) -> DbResult<Vec<Value>> {
    let mut groups: Vec<((AlbumId, Option<i64>), Vec<TrackRow>)> = Vec::new();
    for t in tracks {
        let key = (t.album, t.work);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => g.push(t),
            None => groups.push((key, vec![t])),
        }
    }
    let mut out = Vec::new();
    for ((album, work), ts) in groups {
        let al = lib.album(album);
        let ids: Vec<TrackId> = ts.iter().map(|t| t.id).collect();
        out.push(json!({
            "album_id": album, "work_id": work,
            "album": al.as_ref().map(|a| a.title.clone()), "artist": al.as_ref().map(|a| a.artist.clone()),
            "year": al.as_ref().map(|a| a.year), "artwork_track_id": al.as_ref().and_then(|a| a.art_track),
            "compilation": al.as_ref().map(|a| a.compilation),
            "duration_ms": ts.iter().map(|t| t.duration_ms as u64).sum::<u64>(),
            "performers": performers(lib, &ids, Some(composer))?,
            "tracks": ts.iter().map(|t| json!({"id": t.id, "title": t.part.clone().unwrap_or_else(|| t.title.clone()),
                "song": t.title, "part_no": t.part_no, "duration": t.duration_ms as f64 / 1000.0})).collect::<Vec<_>>(),
        }));
    }
    Ok(out)
}

fn composer_row(lib: &Library, id: i64) -> DbResult<Option<Value>> {
    lib.db.read(|c| c.query_row(&format!("SELECT {COMPOSER_COLS} FROM classical_composers c WHERE c.id = ?1"), [id], composer_json).optional())
}

/// Natural order for works: "Symphony No. 2" before "Symphony No. 10".
fn natural_key(s: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut num = String::new();
    for ch in fold(s).chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
        } else {
            if !num.is_empty() {
                out.push((std::mem::take(&mut text), num.parse().unwrap_or(0)));
                num.clear();
            }
            text.push(ch);
        }
    }
    out.push((text, num.parse().unwrap_or(0)));
    out
}

/// A composer's page: their works, each with its recordings, and the
/// songs of theirs that aren't placed in a work.
pub fn composer(lib: &Library, v: Option<&View>, id: i64) -> DbResult<Option<Value>> {
    let Some(mut c) = composer_row(lib, id)? else { return Ok(None) };
    let tracks = track_rows(lib, v, "ct.composer_id = ?1", id)?;
    if tracks.is_empty() {
        return Ok(None);
    }
    let name = c["name"].as_str().unwrap_or_default().to_string();
    let works: Vec<(i64, String, Option<String>)> = lib.db.read(|db| {
        let mut st = db.prepare("SELECT id, title, catalogue FROM classical_works WHERE composer_id = ?1")?;
        st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
    })?;
    let mut by_work: HashMap<Option<i64>, Vec<TrackRow>> = HashMap::new();
    let albums: HashSet<AlbumId> = tracks.iter().map(|t| t.album).collect();
    for t in tracks {
        by_work.entry(t.work).or_default().push(t);
    }
    let mut list = Vec::new();
    for (wid, title, cat) in works {
        let Some(ts) = by_work.remove(&Some(wid)) else { continue };
        let recs = recordings(lib, ts, &name)?;
        let form = find_composer(&name, false).and_then(|k| essentials::find(k, &title, cat.as_deref()))
            .and_then(|e| essentials::list()[e].form).or_else(|| parse::form(&title));
        list.push((natural_key(&title), json!({"id": wid, "title": title, "catalogue": cat, "form": form, "recordings": recs})));
    }
    list.sort_by(|a, b| a.0.cmp(&b.0));
    // Their essential works, with the library's copy where it has one.
    if let Some(k) = find_composer(&name, false) {
        let ess: Vec<Value> = essentials::list().iter().filter(|e| e.composer == k).map(|e| {
            let work = list.iter().find(|(_, w)| e.matches(w["title"].as_str().unwrap_or_default(), w["catalogue"].as_str())).map(|(_, w)| w["id"].clone());
            json!({"title": e.title, "catalogue": e.catalogue, "form": e.form, "work_id": work})
        }).collect();
        c["essentials"] = json!(ess);
    }
    c["works"] = json!(list.into_iter().map(|(_, w)| w).collect::<Vec<_>>());
    c["other"] = json!(recordings(lib, by_work.remove(&None).unwrap_or_default(), &name)?);
    c["albums"] = json!(album_list(lib, &albums)?);
    if let Some(k) = c["period"].as_str().and_then(|p| parse::PERIODS.iter().find(|(n, _)| *n == p)) {
        c["period_span"] = json!(k.1);
    }
    Ok(Some(c))
}

/// A work's page: its recordings in the library, movement by movement.
pub fn work(lib: &Library, v: Option<&View>, id: i64) -> DbResult<Option<Value>> {
    let Some((cid, title, cat)): Option<(i64, String, Option<String>)> = lib.db.read(|c| c.query_row(
        "SELECT composer_id, title, catalogue FROM classical_works WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())? else { return Ok(None) };
    let Some(composer) = composer_row(lib, cid)? else { return Ok(None) };
    let tracks = track_rows(lib, v, "ct.work_id = ?1", id)?;
    if tracks.is_empty() {
        return Ok(None);
    }
    let name = composer["name"].as_str().unwrap_or_default().to_string();
    Ok(Some(json!({"id": id, "title": title, "catalogue": cat, "composer": composer, "recordings": recordings(lib, tracks, &name)?})))
}

/// Every work the view may hear, for browsing and discovery: its composer,
/// form, how many recordings, and how often it's been played. Each carries
/// its first recording's songs, to play at once.
pub fn works(lib: &Library, v: Option<&View>) -> DbResult<Value> {
    struct Row {
        work: i64,
        album: AlbumId,
        track: TrackId,
        duration: u32,
        plays: i64,
    }
    let rows: Vec<Row> = lib.db.read(|c| {
        let mut st = c.prepare(&format!(
            "SELECT ct.work_id, ct.album_id, ct.track_id, t.duration_ms, COALESCE(s.plays, 0) FROM classical_tracks ct
             JOIN tracks t ON t.id = ct.track_id JOIN dirs d ON d.id = t.dir_id LEFT JOIN stats s ON s.path = d.path || '/' || t.file
             WHERE ct.work_id IS NOT NULL ORDER BY {RECORDING_ORDER}"))?;
        st.query_map([], |r| Ok(Row { work: r.get(0)?, album: r.get(1)?, track: r.get(2)?, duration: r.get(3)?, plays: r.get(4)? }))?.collect()
    })?;
    #[derive(Default)]
    struct Agg {
        albums: Vec<AlbumId>,
        first: Vec<TrackId>,
        duration: u64,
        plays: i64,
    }
    let mut agg: HashMap<i64, Agg> = HashMap::new();
    for r in rows.into_iter().filter(|r| visible(v, r.track)) {
        let a = agg.entry(r.work).or_default();
        if !a.albums.contains(&r.album) {
            a.albums.push(r.album);
        }
        if a.albums[0] == r.album {
            a.first.push(r.track);
            a.duration += r.duration as u64;
        }
        a.plays += r.plays;
    }
    let mut composers: HashMap<usize, (i64, usize)> = HashMap::new();
    let mut have: HashSet<usize> = HashSet::new();
    let list: Vec<Value> = lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT w.id, w.title, w.catalogue, c.id, c.short, c.name, c.born, c.period FROM classical_works w
             JOIN classical_composers c ON c.id = w.composer_id ORDER BY c.born IS NULL, c.born, c.sort, w.title")?;
        st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<u16>>(6)?, r.get::<_, Option<String>>(7)?)))?
            .collect::<DbResult<Vec<_>>>()
    })?.into_iter().filter_map(|(id, title, cat, cid, short, name, born, period)| {
        let a = agg.get(&id)?;
        let known = find_composer(&name, false);
        let essential = known.and_then(|k| essentials::find(k, &title, cat.as_deref()));
        let form = essential.and_then(|e| essentials::list()[e].form).or_else(|| parse::form(&title));
        if let Some(k) = known {
            composers.entry(k).or_insert((cid, 0)).1 += a.first.len();
        }
        if let Some(e) = essential {
            have.insert(e);
        }
        Some(json!({"id": id, "title": title, "catalogue": cat, "composer_id": cid, "short": short, "composer": name, "born": born,
            "period": period, "form": form, "recordings": a.albums.len(), "duration_ms": a.duration, "plays": a.plays, "tracks": a.first,
            "essential": essential.is_some()}))
    }).collect();
    // Essential works the library lacks: by its composers first, the ones
    // it has most of leading, then by composers it doesn't have yet.
    let mut by_period: HashMap<&str, usize> = HashMap::new();
    for (k, (_, n)) in &composers {
        *by_period.entry(known(*k).period).or_default() += n;
    }
    let mut missing: Vec<(bool, usize, Value)> = essentials::list().iter().enumerate().filter(|(i, _)| !have.contains(i)).map(|(_, e)| {
        let k = known(e.composer);
        // Composers the library lacks rank by how much it has from their era.
        let (cid, n) = composers.get(&e.composer).copied()
            .map_or((None, by_period.get(k.period).copied().unwrap_or(0)), |(c, n)| (Some(c), n));
        (cid.is_none(), usize::MAX - n, json!({"title": e.title, "catalogue": e.catalogue, "composer_id": cid, "composer": k.name,
            "short": k.short, "born": k.born, "period": k.period, "form": e.form}))
    }).collect();
    missing.sort_by_key(|(absent, n, _)| (*absent, *n));
    Ok(json!({"works": list, "missing": missing.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>(),
        "forms": parse::FORMS.iter().map(|(n, _)| *n).collect::<Vec<_>>()}))
}

/// What the Now Playing page shows instead of lyrics for a classical song.
/// `None` when the song isn't in the Classical section.
pub fn notes(lib: &Library, v: Option<&View>, track: TrackId) -> DbResult<Option<Value>> {
    if !visible(v, track) {
        return Ok(None);
    }
    let Some((album, cid, wid, part, part_no)): Option<(AlbumId, Option<i64>, Option<i64>, Option<String>, Option<u16>)> = lib.db.read(|c| c.query_row(
        "SELECT album_id, composer_id, work_id, part, part_no FROM classical_tracks WHERE track_id = ?1", [track],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).optional())? else { return Ok(None) };
    let composer = match cid { Some(c) => composer_row(lib, c)?, None => None };
    let name = composer.as_ref().and_then(|c| c["name"].as_str()).unwrap_or_default().to_string();
    let mut out = json!({"track_id": track, "album_id": album, "part": part, "part_no": part_no, "composer": composer});
    let mut same = vec![track];
    if let Some(w) = wid {
        let (title, cat): (String, Option<String>) = lib.db.read(|c| c.query_row("SELECT title, catalogue FROM classical_works WHERE id = ?1", [w], |r| Ok((r.get(0)?, r.get(1)?))))?;
        let movements: Vec<TrackRow> = track_rows(lib, v, "ct.work_id = ?1", w)?.into_iter().filter(|t| t.album == album).collect();
        same = movements.iter().map(|t| t.id).collect();
        let recordings: HashSet<AlbumId> = lib.db.read(|c| {
            let mut st = c.prepare("SELECT track_id, album_id FROM classical_tracks WHERE work_id = ?1")?;
            st.query_map([w], |r| Ok((r.get::<_, TrackId>(0)?, r.get::<_, AlbumId>(1)?)))?.collect::<DbResult<Vec<_>>>()
        })?.into_iter().filter(|(t, _)| visible(v, *t)).map(|(_, a)| a).collect();
        out["work"] = json!({"id": w, "title": title, "catalogue": cat, "recordings": recordings.len()});
        if movements.len() > 1 {
            out["movements"] = json!(movements.iter().map(|t| json!({"id": t.id, "title": t.part.clone().unwrap_or_else(|| t.title.clone()),
                "part_no": t.part_no, "duration": t.duration_ms as f64 / 1000.0, "current": t.id == track})).collect::<Vec<_>>());
        }
    }
    out["performers"] = json!(performers(lib, &same, Some(&name))?);
    if let Some(al) = lib.album(album) {
        out["album"] = json!(al.title);
        out["year"] = json!(al.year);
    }
    Ok(Some(out))
}


/// Whether an album is in the Classical section, and whether by an admin's say.
pub fn album_state(lib: &Library, album: AlbumId) -> DbResult<Value> {
    lib.db.read(|c| {
        let kind: Option<i64> = c.query_row("SELECT kind FROM albums WHERE id = ?1", [album], |r| r.get(0)).optional()?;
        Ok(json!({"classical": kind == Some(crate::library::Kind::Classical as i64), "music": kind == Some(crate::library::Kind::Music as i64)}))
    })
}

/// Per-song composer and work for an album's page.
pub fn album_tracks(lib: &Library, album: AlbumId) -> DbResult<Value> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT ct.track_id, cc.id, cc.name, cc.short, w.id, w.title, ct.part FROM classical_tracks ct
             LEFT JOIN classical_composers cc ON cc.id = ct.composer_id LEFT JOIN classical_works w ON w.id = ct.work_id WHERE ct.album_id = ?1")?;
        let rows = st.query_map([album], |r| Ok((r.get::<_, TrackId>(0)?.to_string(), json!({
            "composer_id": r.get::<_, Option<i64>>(1)?, "composer": r.get::<_, Option<String>>(2)?, "short": r.get::<_, Option<String>>(3)?,
            "work_id": r.get::<_, Option<i64>>(4)?, "work": r.get::<_, Option<String>>(5)?, "part": r.get::<_, Option<String>>(6)?}))))?;
        Ok(Value::Object(rows.collect::<DbResult<serde_json::Map<String, Value>>>()?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Kind;
    use crate::library::scan::{RawTrack, apply};

    fn song(album: &str, aa: &str, n: u16, title: &str, artist: &str, composer: Option<&str>, genre: &str) -> RawTrack {
        RawTrack {
            kind: Some(Kind::Music), path: format!("/music/{album}/{n:02}.flac").into(), album: album.into(), title: title.into(),
            artists: vec![artist.into()], album_artists: if aa.is_empty() { vec![] } else { vec![aa.into()] },
            composers: composer.map(|c| vec![c.to_string()]).unwrap_or_default(), genres: vec![genre.into()], track_no: n,
            mtime: 1, ..Default::default()
        }
    }

    #[test]
    fn introductions_keep_composers_and_works_separate() {
        assert_eq!(introduction("Ivan Božičević", None).unwrap()["source"], "Composers’ Association of Serbia");
        assert!(introduction("Chad Lawson", Some("She (from Unobscured, Season 1)")).unwrap()["text"].as_str().unwrap().contains("podcast"));
        assert!(introduction("Chad Lawson", Some("Unrelated piece")).is_none());
        assert!(introduction("Traditional", None).is_none());
        assert!(introduction("Traditional", Some("Deep River (Arr. Coleridge-Taylor, Kanneh-Mason)")).is_some());
    }

    #[test]
    fn messy_albums_become_composers_and_works() {
        let dir = std::env::temp_dir().join(format!("trill-classical-{}", crate::security::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open(&dir.join("lib.db")).unwrap();
        let roots = [("/music".into(), Kind::Music), ("/classical".into(), Kind::Classical)];
        let lvb = "Ludwig van Beethoven";
        let tracks = vec![
            // Beethoven credited as the artist, no composer tag.
            song("Symphonies 1 & 6", lvb, 1, "Symphony 1- I. Adagio molto", lvb, None, "Classical"),
            song("Symphonies 1 & 6", lvb, 2, "Symphony 1- II. Andante cantabile con moto", lvb, None, "Classical"),
            song("Symphony No.9 In D Minor - Norrington", lvb, 2, "II: Molto Vivace", lvb, None, "Symphony"),
            song("Symphony No.3", lvb, 1, "Symphony No.3 In E Flat Major, Op.55: Allegro con brio", lvb, None, "Classical"),
            // A ripped Various Artists best-of.
            song("Beautiful Classical Music", "", 1, "Gymnopédie No. 1 _ Satie_ Gymnopédie No. 1 - Lent et douloureux", "Lang Lang", None, "Classical"),
            song("Beautiful Classical Music", "", 2, "Winter Ferry RW", "LP Duo", None, "Classical"),
            song("Beautiful Classical Music", "", 3, "Chopin_ Nocturne No. 20 in C-Sharp Minor, Op. posth", "Daniel Barenboim", None, "Classical"),
            song("Beautiful Classical Music", "", 5, "Božičević_ Spring Passes, Pt. 2", "LP Duo", Some("Ivan Božičević"), "Classical"),
            song("Beautiful Classical Music", "", 6, "Božičević_ Spring Passes, Pt. 1", "LP Duo", Some("Ivan Božičević"), "Classical"),
            // A tidy compilation with composer tags.
            song("50 Greatest", "David Parry & London Philharmonic Orchestra", 2, "Orchestral Suite no. 3: Air", "Johann Sebastian Bach", Some("Johann Sebastian Bach"), "Classical"),
            // A pop album with one stray "Opera" song stays out.
            song("Greatest Hits", "Texas", 1, "Say What You Want", "Texas", None, "Opera"),
            song("Greatest Hits", "Texas", 2, "Summer Son", "Texas", None, "Pop"),
            song("Greatest Hits", "Texas", 3, "Halo", "Texas", None, "Pop"),
            song("A Night at the Opera", "Queen", 1, "Bohemian Rhapsody", "Queen", Some("Freddie Mercury"), "Rock"),
            // A whole album tagged "Opera" with no known composer stays out.
            song("Opera Hits", "Texas", 1, "Halo", "Texas", None, "Opera"),
            song("Opera Hits", "Texas", 2, "Black Eyed Boy", "Texas", None, "Opera"),
            // One composer and no movements: the album is the work.
            song("Glassworks", "Philip Glass", 1, "Opening", "Philip Glass", None, "Classical"),
            song("Glassworks", "Philip Glass", 2, "Floe", "Philip Glass", None, "Classical"),
            song("Glassworks", "Philip Glass", 3, "Islands", "Philip Glass", None, "Classical"),
            // Named after the work, songs as numbered parts.
            song("Handel's Messiah Complete", "London Philharmonic Orchestra", 1, "I. Overture", "London Philharmonic Orchestra", Some("George Frideric Handel"), "Classical"),
            song("Handel's Messiah Complete", "London Philharmonic Orchestra", 2, "XXXVII. Hallelujah", "London Philharmonic Orchestra", Some("George Frideric Handel"), "Classical"),
            song("Handel's Messiah Complete", "London Philharmonic Orchestra", 3, "XIII. Pastoral Symphony", "London Philharmonic Orchestra", Some("George Frideric Handel"), "Classical"),
            // The same suite under two names, tied by its BWV number.
            song("Beautiful Classical Music", "", 4, "Suite No. 3 In D Major, BWV 1068 _ J.S. Bach_ Suite No. 3 In D Major, BWV 1068 - 2. Air", "Academy", None, "Classical"),
        ];
        // Everything but the pop albums is in the Classical library; music
        // never counts, whatever its genre or composer tags.
        let tracks: Vec<RawTrack> = tracks.into_iter().map(|mut t| {
            if !["Greatest Hits", "A Night at the Opera", "Opera Hits"].contains(&t.album.as_str()) {
                t.kind = Some(Kind::Classical);
                t.path = std::path::PathBuf::from(t.path.to_string_lossy().replacen("/music/", "/classical/", 1));
            }
            t
        }).collect();
        lib.db.write(|c| apply(c, &roots, tracks, &[])).unwrap();
        // The Air's WORK tag (as read from its file earlier) has BWV 1068.
        let air = lib.find_track_by_path(std::path::Path::new("/classical/50 Greatest/02.flac")).unwrap();
        lib.db.write(|c| c.execute("INSERT INTO classical_tags(track_id, mtime, work, credits) VALUES(?1, 1, ?2, '[]')",
            params![air, "Orchestersuite Nr. 3 D-Dur, BWV 1068: II. Air"])).unwrap();
        assert_eq!(rebuild(&lib).unwrap(), 17);
        // Songs are found by composer as well as title and artist.
        let by_composer: i64 = lib.db.read(|c| c.query_row("SELECT COUNT(*) FROM fts WHERE fts MATCH 'mercury' AND kind = 't'", [], |r| r.get(0))).unwrap();
        assert_eq!(by_composer, 1);
        let home = home(&lib, None).unwrap();
        let names: Vec<&str> = home["periods"].as_array().unwrap().iter()
            .flat_map(|p| p["composers"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap())).collect();
        assert_eq!(names, ["Johann Sebastian Bach", "George Frideric Handel", "Ludwig van Beethoven", "Frédéric Chopin", "Erik Satie", "Philip Glass", "Ivan Božičević", "Sonja Lončar & Andrija Pavlović"]);
        assert_eq!(home["unplaced"], 0);
        assert_eq!(home["albums"].as_array().unwrap().len(), 7);
        // The Messiah album is the Messiah, its songs the parts in order.
        let handel = composer(&lib, None, home["periods"][0]["composers"][1]["id"].as_i64().unwrap()).unwrap().unwrap();
        assert_eq!(handel["works"].as_array().unwrap().len(), 1);
        assert_eq!(handel["works"][0]["title"], "Messiah");
        let parts = &handel["works"][0]["recordings"][0]["tracks"];
        assert_eq!(parts.as_array().unwrap().len(), 3);
        assert_eq!(parts[1]["title"], "XXXVII. Hallelujah");
        assert_eq!(parts[2]["part_no"], 3);
        // Performers, with the composers they play; never a composer.
        let who = performer_list(&lib, None).unwrap();
        let who = who["performers"].as_array().unwrap();
        let lpo = who.iter().find(|p| p["name"] == "London Philharmonic Orchestra").unwrap();
        assert_eq!(lpo["recordings"], 1);
        assert_eq!(lpo["composers"][0]["short"], "Handel");
        assert!(who.iter().all(|p| p["name"] != "Philip Glass" && p["name"] != "Ludwig van Beethoven"));
        let bach = composer(&lib, None, home["periods"][0]["composers"][0]["id"].as_i64().unwrap()).unwrap().unwrap();
        assert_eq!(bach["works"].as_array().unwrap().len(), 1);
        assert_eq!(bach["works"][0]["title"], "Suite No. 3 in D major, BWV 1068");
        assert_eq!(bach["works"][0]["recordings"].as_array().unwrap().len(), 2);
        let glass = composer(&lib, None, home["periods"][4]["composers"][0]["id"].as_i64().unwrap()).unwrap().unwrap();
        assert_eq!(glass["works"][0]["title"], "Glassworks");
        assert_eq!(glass["works"][0]["recordings"][0]["tracks"][1]["title"], "Floe");

        let all = works(&lib, None).unwrap();
        let spring = all["works"].as_array().unwrap().iter().find(|w| w["title"] == "Spring Passes").unwrap();
        let recording = work(&lib, None, spring["id"].as_i64().unwrap()).unwrap().unwrap();
        let parts = &recording["recordings"][0]["tracks"];
        assert_eq!(parts[0]["title"], "Part 1");
        assert_eq!(parts[1]["title"], "Part 2");
        assert_eq!(spring["tracks"], json!([parts[0]["id"], parts[1]["id"]]));

        let lvb_id = home["periods"][1]["composers"][0]["id"].as_i64().unwrap();
        let page = composer(&lib, None, lvb_id).unwrap().unwrap();
        let works: Vec<&str> = page["works"].as_array().unwrap().iter().map(|w| w["title"].as_str().unwrap()).collect();
        assert_eq!(works, ["Symphony 1", "Symphony No. 3 in E flat major, Op. 55", "Symphony No. 9 in D minor"]);
        assert_eq!(page["works"][0]["recordings"][0]["tracks"].as_array().unwrap().len(), 2);
        assert_eq!(page["works"][0]["recordings"][0]["tracks"][1]["part_no"], 2);

        // Ids last across rebuilds.
        let w = page["works"][1]["id"].as_i64().unwrap();
        rebuild(&lib).unwrap();
        assert_eq!(work(&lib, None, w).unwrap().unwrap()["title"], "Symphony No. 3 in E flat major, Op. 55");

        // Notes for the Bach air credit the orchestra and conductor, not Bach.
        let n = notes(&lib, None, air).unwrap().unwrap();
        assert_eq!(n["work"]["title"], "Suite No. 3 in D major, BWV 1068");
        assert_eq!(n["work"]["recordings"], 2);
        assert_eq!(n["part"], "Air");
        let who: Vec<&str> = n["performers"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(who, ["David Parry & London Philharmonic Orchestra"]);

        // Music stays out, whatever its genre says.
        let texas = lib.find_track_by_path(std::path::Path::new("/music/Greatest Hits/01.mp3"))
            .or_else(|| lib.find_track_by_path(std::path::Path::new("/music/Greatest Hits/01.flac"))).unwrap();
        assert!(notes(&lib, None, texas).unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
