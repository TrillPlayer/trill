//! Browse and search queries, and parental views.
//!
//! A [`View`] is a rule set's allowed slice of the library. It is built once
//! (per rule set and library generation) into the `allowed` table, which
//! queries join against, plus an in-memory bitset of allowed tracks for the
//! instant hard-enforcement check before streaming.

use super::*;
use crate::parental::Profile;
use rusqlite::types::Value;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub struct BitSet(Vec<u64>);

impl BitSet {
    pub fn new(n: usize) -> Self {
        BitSet(vec![0; n.div_ceil(64)])
    }
    #[inline]
    pub fn set(&mut self, i: u32) {
        let i = i as usize;
        if i / 64 >= self.0.len() {
            self.0.resize(i / 64 + 1, 0);
        }
        self.0[i / 64] |= 1 << (i % 64);
    }
    #[inline]
    pub fn get(&self, i: u32) -> bool {
        let i = i as usize;
        self.0.get(i / 64).map(|w| w & (1 << (i % 64)) != 0).unwrap_or(false)
    }
    #[cfg(test)]
    pub fn count(&self) -> u32 {
        self.0.iter().map(|w| w.count_ones()).sum()
    }
}

pub struct View {
    pub generation: u64,
    pub profile: String,
    pub tracks: BitSet,
}

/// A dynamically built WHERE clause with positional parameters.
#[derive(Default)]
pub(super) struct Where {
    pub(super) sql: String,
    pub(super) vals: Vec<Value>,
}

impl Where {
    pub(super) fn and(&mut self, cond: &str, vals: impl IntoIterator<Item = Value>) {
        self.sql.push_str(" AND ");
        self.sql.push_str(cond);
        self.vals.extend(vals);
    }
    pub(super) fn view(&mut self, view: Option<&View>, col: &str, kind: &str) {
        if let Some(v) = view {
            self.and(&format!("{col} IN (SELECT id FROM allowed WHERE profile = ? AND kind = '{kind}')"), [Value::Text(v.profile.clone())]);
        }
    }
}

fn text_array(items: &[String]) -> Value {
    // rarray() takes an Rc<Vec<Value>>; bind through a Blob-free path by
    // expanding into a JSON-free IN list instead (simple and portable).
    Value::Text(items.join("\u{1f}"))
}

struct Search {
    exact: String,
    fuzzy: String,
    /// Whether `fuzzy` lists spelling variants (hundreds of terms, so
    /// worth matching once rather than in both the count and the page).
    expanded: bool,
}

/// One part of a search: a loose word, or a "quoted phrase" matched literally.
#[derive(Debug, PartialEq)]
enum Term {
    Word(String),
    /// Something punctuated, or initials: "u.s", "ac/dc", "r e m". Matches
    /// its parts apart or closed up.
    Split(Vec<String>, String),
    /// The phrase folded, and with its punctuation closed up.
    Phrase(String, String),
}

impl Term {
    /// FTS5 for this term with no spelling correction: words match as
    /// prefixes while typing, phrases match whole words in order.
    fn literal(&self) -> String {
        match self {
            Term::Word(word) => format!("\"{word}\"*"),
            Term::Split(parts, joined) => {
                let parts = parts.iter().map(|part| format!("\"{part}\"*")).collect::<Vec<_>>().join(" AND ");
                format!("(({parts}) OR \"{joined}\"*)")
            }
            Term::Phrase(phrase, joined) if joined != phrase => format!("(\"{phrase}\" OR \"{joined}\")"),
            Term::Phrase(phrase, _) => format!("\"{phrase}\""),
        }
    }

    /// The folded text, as the title ordering compares it.
    fn texts(&self) -> &[String] {
        match self {
            Term::Word(text) | Term::Phrase(text, _) => std::slice::from_ref(text),
            Term::Split(parts, _) => parts,
        }
    }
}

/// Split a query into loose words and double-quoted phrases. An unclosed
/// quote runs to the end, so a phrase is already literal while it is typed.
fn terms(query: &str) -> Vec<Term> {
    let mut out = Vec::new();
    for (i, part) in query.split(['"', '\u{201c}', '\u{201d}']).enumerate() {
        let folded = fold(part);
        if i % 2 == 1 {
            if !folded.is_empty() {
                out.push(Term::Phrase(folded, joined(part)));
            }
        } else {
            let mut initials = Vec::new();
            for chunk in part.split_whitespace() {
                let mut words: Vec<String> = fold(chunk).split_whitespace().map(str::to_string).collect();
                match words.len() {
                    0 => {}
                    1 if words[0].len() == 1 => initials.append(&mut words),
                    _ => {
                        out.extend(term(std::mem::take(&mut initials)));
                        out.extend(term(words));
                    }
                }
            }
            out.extend(term(initials));
        }
    }
    out
}

fn term(mut words: Vec<String>) -> Option<Term> {
    if words.len() > 1 {
        let joined = words.concat();
        return Some(Term::Split(words, joined));
    }
    words.pop().map(Term::Word)
}

impl Search {
    fn new(query: &str) -> Option<Self> {
        let terms = terms(query);
        if terms.is_empty() {
            return None;
        }
        let exact = terms.iter().map(Term::literal).collect::<Vec<_>>().join(" AND ");
        // Only loose words get spelling variants, and only the first six of them.
        let mut loose = 0;
        let mut expanded = false;
        let fuzzy = terms
            .iter()
            .map(|term| match term {
                Term::Word(word) if loose < 6 => {
                    loose += 1;
                    expanded |= (4..=24).contains(&word.len());
                    fuzzy_word(word)
                }
                // Its parts are corrected as if they were typed apart.
                Term::Split(parts, joined) if loose < 6 => {
                    let parts = parts.iter().map(|word| {
                        loose += 1;
                        if loose > 6 { return format!("\"{word}\"*"); }
                        expanded |= (4..=24).contains(&word.len());
                        fuzzy_word(word)
                    }).collect::<Vec<_>>().join(" AND ");
                    format!("(({parts}) OR \"{joined}\"*)")
                }
                _ => term.literal(),
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        Some(Self { exact, fuzzy, expanded })
    }

    fn add_filter(&self, db: &super::Db, filter: &mut Where, column: &str, kind: char) {
        if self.expanded {
            let found = db.read(|c| {
                let mut st = c.prepare_cached("SELECT ref FROM fts WHERE fts MATCH ?1 AND kind = ?2")?;
                st.query_map(rusqlite::params![self.fuzzy, kind.to_string()], |r| r.get::<_, i64>(0))?.collect::<DbResult<Vec<i64>>>()
            });
            if let Ok(ids) = found {
                let list = if ids.is_empty() { "NULL".to_string() } else { ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",") };
                filter.and(&format!("{column} IN ({list})"), []);
                return;
            }
        }
        filter.and(&format!("{column} IN (SELECT ref FROM fts WHERE fts MATCH ? AND kind = '{kind}')"), [Value::Text(self.fuzzy.clone())]);
    }

    fn exact_first(&self, column: &str, kind: char, order: &str) -> String {
        format!("{column} NOT IN (SELECT ref FROM fts WHERE fts MATCH ? AND kind = '{kind}'), {order}")
    }
}

/// A folded name as compared with a whole search: spaces and "and" don't
/// count, so "rem" is "R.E.M." and "earth wind and fire" is "Earth, Wind & Fire".
fn whole(folded: &str) -> Value {
    Value::Text(folded.replace(" and ", " ").replace(' ', ""))
}

/// SQL doing what `whole` does.
fn whole_sql(column: &str) -> String {
    format!("replace(replace({column}, ' and ', ' '), ' ', '')")
}

fn fuzzy_word(word: &str) -> String {
    let prefix = format!("\"{word}\"*");
    // Keep short queries precise, and limit the size of the FTS expression.
    if !(4..=24).contains(&word.len()) {
        return prefix;
    }
    const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
    let mut edits = std::collections::BTreeSet::new();
    for i in 0..=word.len() {
        let (head, tail) = word.split_at(i);
        for ch in ALPHABET.chars() {
            edits.insert(format!("{head}{ch}{tail}"));
            if let Some(rest) = tail.get(1..) {
                edits.insert(format!("{head}{ch}{rest}"));
            }
        }
        if let Some(rest) = tail.get(1..) {
            edits.insert(format!("{head}{rest}"));
        }
        if tail.len() >= 2 {
            edits.insert(format!("{head}{}{}{}", &tail[1..2], &tail[..1], &tail[2..]));
        }
    }
    edits.remove(word);
    // Corrections match whole words. Ordinary prefix matches still support partial input.
    let alternatives = edits.into_iter().map(|word| format!("\"{word}\"")).collect::<Vec<_>>().join(" OR ");
    format!("({prefix} OR {alternatives})")
}

fn page(start: usize, count: usize) -> String {
    format!(" LIMIT {} OFFSET {}", if count == usize::MAX { -1 } else { count as i64 }, start)
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum AlbumSort {
    #[default]
    Title,
    Artist,
    Year,
    New,
    RecentlyPlayed,
    Random,
    SeededRandom(u32),
}

pub(super) fn shuffle_order(seed: u32, id: &str) -> String {
    let multiplier = (seed & 0x7fff_ffff) | 0x4000_0001;
    format!("(({id} * {multiplier}) & 2147483647), {id}")
}

pub(super) fn album_shuffle_order(seed: u32) -> String {
    shuffle_order(seed, "al.id")
}

#[derive(Clone, Copy)]
pub enum AlbumHistory {
    Played,
    Rediscover,
    Unplayed,
}

/// `col` is in library `k`; `wide` lets Music include Classical too (an
/// artist's page, search), where browsing keeps them apart.
fn kind_sql(col: &str, k: Kind, wide: bool) -> String {
    if wide && k == Kind::Music { format!("{col} IN (0, 2)") } else { format!("{col} = {}", k as i64) }
}

#[derive(Default)]
pub struct AlbumQuery<'a> {
    pub kind: Option<Kind>,
    pub search: Option<&'a str>,
    pub artist: Option<ArtistId>,
    pub genre: Option<GenreId>,
    pub year: Option<u16>,
    pub decade: Option<u16>,
    pub history: Option<AlbumHistory>,
    pub compilation: Option<bool>,
    pub sort: AlbumSort,
}

#[derive(Clone, Debug)]
pub struct ArtistRow {
    pub id: ArtistId,
    pub name: String,
    pub sort: String,
}

#[derive(Default, Serialize)]
pub struct MusicPreview {
    album_count: usize,
    covers: Vec<TrackId>,
}

#[derive(Default)]
pub struct ArtistQuery<'a> {
    pub kind: Option<Kind>,
    pub search: Option<&'a str>,
    pub genre: Option<GenreId>,
    pub album: Option<AlbumId>,
    /// Include composer-only artists.
    pub all_roles: bool,
    /// Only artists credited as an album's artist (LMS `role_id:ALBUMARTIST`).
    pub album_artists: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrackSort {
    #[default]
    Title,
    AlbumTrack,
    TrackNum,
    Random,
    New,
}

#[derive(Default, Clone)]
pub struct TrackQuery<'a> {
    pub kind: Option<Kind>,
    pub search: Option<&'a str>,
    pub album: Option<AlbumId>,
    pub artist: Option<ArtistId>,
    pub genre: Option<GenreId>,
    pub year: Option<u16>,
    pub dir: Option<DirId>,
    pub sort: Option<TrackSort>,
}

impl Library {
    fn count_and<T>(
        &self,
        select: &str,
        from: &str,
        w: &Where,
        (order, order_vals): (&str, &[Value]),
        start: usize,
        count: usize,
        map: impl Fn(&rusqlite::Row) -> DbResult<T>,
    ) -> (usize, Vec<T>) {
        let r = self.db.read(|c| {
            let total: i64 = c.query_row(&format!("SELECT COUNT(*) {from} WHERE 1{}", w.sql), rusqlite::params_from_iter(w.vals.iter()), |r| r.get(0))?;
            let mut st = c.prepare(&format!("SELECT {select} {from} WHERE 1{} ORDER BY {order}{}", w.sql, page(start, count)))?;
            let rows = st.query_map(rusqlite::params_from_iter(w.vals.iter().chain(order_vals)), map)?.collect::<DbResult<Vec<T>>>()?;
            Ok((total as usize, rows))
        });
        r.unwrap_or_else(|e| {
            tracing::error!("query failed: {e}");
            (0, vec![])
        })
    }

    pub fn albums(&self, view: Option<&View>, q: &AlbumQuery, start: usize, count: usize) -> (usize, Vec<AlbumInfo>) {
        let mut w = Where::default();
        w.and("al.tracks > 0", []);
        if let Some(k) = q.kind {
            // An artist's page and search span Music and Classical; browsing
            // music doesn't.
            w.and(&kind_sql("al.kind", k, q.artist.is_some() || q.search.is_some()), []);
        }
        if let Some(a) = q.artist {
            w.and(
                "(al.artist_id = ? OR al.id IN (SELECT t.album_id FROM tracks t JOIN track_artists ta ON ta.track_id = t.id WHERE ta.artist_id = ? AND ta.role = 0))",
                [Value::Integer(a as i64), Value::Integer(a as i64)],
            );
        }
        if let Some(g) = q.genre {
            let mut songs = Where::default();
            songs.and("tg.genre_id = ?", [Value::Integer(g as i64)]);
            songs.view(view, "t.id", "t");
            w.and(&format!("al.id IN (SELECT t.album_id FROM tracks t JOIN track_genres tg ON tg.track_id = t.id WHERE 1{})", songs.sql), songs.vals);
        }
        if let Some(decade) = q.decade {
            w.and("al.year BETWEEN ? AND ?", [Value::from(decade), Value::from(decade.saturating_add(9))]);
        }
        if let Some(history) = q.history {
            // A recent play of any visible song rules the whole record out
            // of Rediscover. Ignore plays of hidden tracks on a shared album.
            let mut songs = Where::default();
            songs.view(view, "t.id", "t");
            let op = if matches!(history, AlbumHistory::Unplayed) { "NOT IN" } else { "IN" };
            let older = if matches!(history, AlbumHistory::Rediscover) {
                songs.vals.push(Value::Integer(super::mixes::rediscover_cutoff()));
                " GROUP BY t.album_id HAVING MAX(s.last_played) < ?"
            } else { "" };
            w.and(&format!(
                "al.id {op} (SELECT t.album_id FROM stats s {STATS_TRACK}
                 WHERE s.last_played > 0 AND t.album_id IS NOT NULL{}{older})", songs.sql), songs.vals);
        }
        if let Some(y) = q.year {
            w.and("al.year = ?", [Value::Integer(y as i64)]);
        }
        if let Some(c) = q.compilation {
            w.and("al.compilation = ?", [Value::Integer(c as i64)]);
        }
        let search = q.search.and_then(Search::new);
        if let Some(search) = &search {
            search.add_filter(&self.db, &mut w, "al.id", 'a');
        }
        w.view(view, "al.id", "a");
        let recent_from;
        let from = if q.sort == AlbumSort::RecentlyPlayed {
            recent_from = format!(
                "{ALBUM_FROM} JOIN (SELECT t.album_id, MAX(s.last_played) AS last_played
                 FROM stats s {STATS_TRACK} WHERE s.last_played > 0 AND t.album_id IS NOT NULL
                 GROUP BY t.album_id) recent ON recent.album_id = al.id"
            );
            &recent_from
        } else {
            ALBUM_FROM
        };
        let shuffled;
        let order = match q.sort {
            AlbumSort::Title => "al.sort, al.year",
            AlbumSort::Artist => "a.sort, al.year, al.sort",
            AlbumSort::Year => "al.year, al.sort",
            AlbumSort::New => "al.added DESC, al.sort, al.id",
            AlbumSort::RecentlyPlayed => "recent.last_played DESC, al.id",
            AlbumSort::Random => "random()",
            AlbumSort::SeededRandom(seed) => {
                shuffled = album_shuffle_order(seed);
                &shuffled
            }
        };
        if let Some(search) = search.filter(|_| q.sort == AlbumSort::Title) {
            let order = search.exact_first("al.id", 'a', &format!("{} <> ?, al.sort, al.year, al.id", whole_sql("al.sort")));
            return self.count_and(ALBUM_COLS, ALBUM_FROM, &w, (&order, &[Value::Text(search.exact), whole(&sort_key(q.search.unwrap_or_default()))]), start, count, album_from_row);
        }
        self.count_and(ALBUM_COLS, from, &w, (order, &[]), start, count, album_from_row)
    }

    pub fn artists(&self, view: Option<&View>, q: &ArtistQuery, start: usize, count: usize) -> (usize, Vec<ArtistRow>) {
        let mut w = Where::default();
        let role = match q.kind {
            Some(Kind::Audiobook) => roles::AUTHOR,
            _ => roles::MUSIC,
        };
        if let Some(al) = q.album {
            w.and(
                "(a.id IN (SELECT artist_id FROM albums WHERE id = ?) OR a.id IN (SELECT ta.artist_id FROM track_artists ta JOIN tracks t ON t.id = ta.track_id WHERE t.album_id = ? AND ta.role = 0))",
                [Value::Integer(al as i64), Value::Integer(al as i64)],
            );
        } else if q.album_artists {
            w.and(&format!("a.id IN (SELECT artist_id FROM albums al WHERE {} AND tracks > 0)", kind_sql("al.kind", q.kind.unwrap_or(Kind::Music), q.search.is_some())), []);
        } else if q.all_roles || q.search.is_some() {
            w.and("(a.roles & ?) != 0", [Value::Integer(role | roles::COMPOSER)]);
        } else {
            w.and("(a.roles & ?) != 0", [Value::Integer(role)]);
        }
        if let Some(g) = q.genre {
            w.and(
                "a.id IN (SELECT ta.artist_id FROM track_artists ta JOIN track_genres tg ON tg.track_id = ta.track_id WHERE tg.genre_id = ? AND ta.role = 0)",
                [Value::Integer(g as i64)],
            );
        }
        if q.kind == Some(Kind::Audiobook) {
            let mut books = Where::default();
            books.and("al.kind = ? AND al.tracks > 0", [Value::Integer(Kind::Audiobook as i64)]);
            if let Some(id) = q.album {
                books.and("al.id = ?", [Value::from(id)]);
            }
            if let Some(g) = q.genre {
                books.and("al.id IN (SELECT t.album_id FROM tracks t JOIN track_genres tg ON tg.track_id = t.id WHERE tg.genre_id = ?)", [Value::from(g)]);
            }
            books.view(view, "al.id", "a");
            let track_authors = if q.album_artists { "" } else {
                "UNION SELECT ta.artist_id FROM books JOIN tracks t ON t.album_id = books.id
                 JOIN track_artists ta ON ta.track_id = t.id WHERE ta.role = 0"
            };
            w.and(&format!("a.id IN (
                WITH books AS (SELECT al.id, al.artist_id FROM albums al WHERE 1{})
                SELECT artist_id FROM books {track_authors}
            )", books.sql), books.vals);
        }
        let search = q.search.and_then(Search::new);
        let (order, order_vals) = if let Some(search) = search {
            search.add_filter(&self.db, &mut w, "a.id", 'r');
            (search.exact_first("a.id", 'r', &format!("{} <> ?, a.sort, a.id", whole_sql("a.sort"))),
                vec![Value::Text(search.exact), whole(&sort_key(q.search.unwrap_or_default()))])
        } else {
            ("a.sort".to_string(), vec![])
        };
        w.view(view, "a.id", "r");
        self.count_and("a.id, a.name, a.sort", "FROM artists a", &w, (&order, &order_vals), start, count, |r| {
            Ok(ArtistRow { id: r.get(0)?, name: r.get(1)?, sort: r.get(2)? })
        })
    }

    pub fn genres(&self, view: Option<&View>, search: Option<&str>, start: usize, count: usize) -> (usize, Vec<(GenreId, String)>) {
        let mut w = Where::default();
        w.and("g.used", []);
        if let Some(s) = search {
            let f = fold(s);
            if !f.is_empty() {
                w.and("g.fold LIKE ? ESCAPE '\\'", [Value::Text(format!("%{}%", f.replace('%', "\\%").replace('_', "\\_")))]);
            }
        }
        w.view(view, "g.id", "g");
        self.count_and("g.id, g.name", "FROM genres g", &w, ("g.fold", &[]), start, count, |r| Ok((r.get(0)?, r.get(1)?)))
    }

    pub fn years(&self, view: Option<&View>) -> Vec<u16> {
        let mut w = Where::default();
        w.and("al.tracks > 0 AND al.kind = 0", []);
        w.view(view, "al.id", "a");
        self.db
            .read(|c| {
                let mut st = c.prepare(&format!("SELECT DISTINCT al.year FROM albums al WHERE 1{} ORDER BY al.year DESC", w.sql))?;
                st.query_map(rusqlite::params_from_iter(w.vals.iter()), |r| r.get(0))?.collect()
            })
            .unwrap_or_default()
    }

    /// Each row is one album in a category. Keep a small sample without
    /// sorting the entire library or fetching each category separately.
    fn music_previews(&self, sql: &str, vals: Vec<Value>, limit: usize, seed: u32) -> DbResult<HashMap<u32, MusicPreview>> {
        self.db.read(|c| {
            let mut st = c.prepare(sql)?;
            let mut rows = st.query(rusqlite::params_from_iter(vals))?;
            let mut previews = HashMap::<u32, MusicPreview>::new();
            // A page's seed keeps the covers in place on Back.
            let mut rng = fastrand::Rng::with_seed(seed.into());
            while let Some(row) = rows.next()? {
                let sample = previews.entry(row.get(0)?).or_default();
                sample.album_count += 1;
                let Some(cover) = row.get::<_, Option<TrackId>>(1)? else { continue };
                if sample.covers.len() < limit {
                    sample.covers.push(cover);
                } else {
                    let slot = rng.usize(0..sample.album_count);
                    if slot < limit { sample.covers[slot] = cover; }
                }
            }
            Ok(previews)
        })
    }

    pub fn genre_previews(&self, view: Option<&View>, seed: u32) -> DbResult<HashMap<GenreId, MusicPreview>> {
        // On mixed albums use only visible songs that carry this tag.
        let mut w = Where::default();
        w.view(view, "t.id", "t");
        let sql = format!(
            "SELECT tg.genre_id, MIN(t.id) FROM track_genres tg JOIN tracks t ON t.id = tg.track_id
             WHERE t.kind = 0 AND t.album_id IS NOT NULL{}
             GROUP BY tg.genre_id, t.album_id ORDER BY tg.genre_id, t.album_id", w.sql);
        self.music_previews(&sql, w.vals, 3, seed)
    }

    pub fn year_previews(&self, view: Option<&View>, seed: u32) -> DbResult<HashMap<u32, MusicPreview>> {
        // Match the album page's release year even on compilations.
        let mut w = Where::default();
        w.view(view, "t.id", "t");
        let sql = if view.is_some() {
            format!("SELECT al.year, MIN(t.id) FROM albums al JOIN tracks t ON t.album_id = al.id
                     WHERE al.kind = 0 AND al.tracks > 0{} GROUP BY al.id ORDER BY al.id", w.sql)
        } else {
            "SELECT year, art_track FROM albums WHERE kind = 0 AND tracks > 0 ORDER BY id".into()
        };
        self.music_previews(&sql, w.vals, 1, seed)
    }

    /// A "best of" mix. Rank music from release tags, how well known each song is (`popular`,
    /// 0 to 1) and local listening signals, then mix among the highest-ranked
    /// candidates without repeating a recording. Songs that really belong to an
    /// earlier year (on a later compilation or reissue) come last.
    pub fn best_mix(&self, popular: &HashMap<TrackId, f32>, view: Option<&View>, best: &super::best::Best, favourites: &std::collections::HashSet<String>, clean: bool) -> DbResult<Vec<TrackId>> {
        use std::collections::HashSet;
        let mut w = best.filter();
        if clean {
            w.and("(t.flags & ?) = 0", [Value::from(flags::EXPLICIT)]);
        }
        w.view(view, "t.id", "t");
        let candidates = self.db.read(|db| {
            let mut query = db.prepare(&format!(
                "SELECT t.id, t.title, COALESCE((SELECT ta.artist_id FROM track_artists ta
                    WHERE ta.track_id = t.id AND ta.role = 0 ORDER BY ta.pos LIMIT 1), al.artist_id, 0),
                    al.id, COALESCE(al.compilation, 0), d.path || '/' || t.file,
                    COALESCE(stats.plays, 0), COALESCE(stats.rating, 0), COALESCE(al.title, '')
                 FROM tracks t JOIN dirs d ON d.id = t.dir_id LEFT JOIN albums al ON al.id = t.album_id
                 LEFT JOIN stats ON stats.path = (d.path || '/' || t.file) WHERE 1{}", w.sql))?;
            query.query_map(rusqlite::params_from_iter(w.vals.iter()), |r| {
                Ok((r.get::<_, TrackId>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?, r.get::<_, Option<u32>>(3)?,
                    r.get::<_, bool>(4)?, r.get::<_, String>(5)?, r.get::<_, u32>(6)?, r.get::<_, u32>(7)?, r.get::<_, String>(8)?))
            })?.collect::<DbResult<Vec<_>>>()
        })?;
        let name = |title: &str| fold(title.split(['(', '[']).next().filter(|s| !s.trim().is_empty()).unwrap_or(title));
        let earlier: HashSet<(u32, String)> = self.db.read(|db| {
            let mut query = db.prepare(
                "SELECT ta.artist_id, t.title FROM tracks t JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0
                 WHERE t.kind = 0 AND t.year > 0 AND t.year < ?1")?;
            query.query_map([best.years.map_or(0, |y| y.0)], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?.map(|row| row.map(|(artist, title)| (artist, name(&title)))).collect()
        })?;
        // A reissue or retrospective carries its own year, not the songs'.
        let reissue = |title: &str, album: &str| {
            let (title, album) = (title.to_lowercase(), album.to_lowercase());
            title.contains("remaster") || ["remaster", "best of", "greatest hits", "anthology", "the collection"].iter().any(|w| album.contains(w))
        };
        let mut songs = HashMap::<_, (i32, TrackId, u32, HashSet<u32>)>::new();
        let mut known = HashMap::<_, f32>::new();
        for (id, title, artist, album, compilation, path, plays, rating, album_title) in candidates {
            let signature = (artist, name(&title));
            // Any copy's popularity is the song's.
            let best_known = known.entry(signature.clone()).or_default();
            *best_known = best_known.max(popular.get(&id).copied().unwrap_or(0.0));
            let saved = if favourites.is_empty() {
                false
            } else {
                favourites.contains(&crate::fields::track_url(Path::new(&path)))
            };
            let album_saved = album.is_some_and(|id| favourites.contains(&format!("trill:album:{id}")));
            let score = 3 * plays.saturating_add(1).ilog2() as i32 + rating as i32 / 10
                + 8 * i32::from(saved) + 4 * i32::from(album_saved);
            // The song itself, rather than a remix, demo or live take.
            let plain = !["remix", "mix)", "live", "demo", "edit", "reprise", "instrumental", "acoustic", "version"].iter().any(|w| {
                title.find(['(', '[']).is_some_and(|i| title[i..].to_lowercase().contains(w))
            });
            let version = score * 2 + i32::from(!compilation) + 3 * i32::from(plain)
                // Its year is only wrong when the mix goes by year.
                - if best.years.is_some() { 24 } else { 4 } * i32::from(reissue(&title, &album_title));
            let song = songs.entry(signature).or_insert((version, id, artist, HashSet::new()));
            if let Some(album) = album { song.3.insert(album); }
            if version > song.0 { (song.0, song.1) = (version, id); }
        }
        // A small choice of songs still leaves some out, or it's no "best of".
        let size = match (best.artist, best.genre) {
            (None, None) => 40,
            (artist, _) => (songs.len() / 2).clamp(10, if artist.is_some() { 25 } else { 40 }),
        };
        let mut ranked: Vec<_> = songs.into_iter().map(|(signature, (score, id, artist, releases))| {
            let popular = (60.0 * known.get(&signature).copied().unwrap_or(0.0)) as i32;
            let old = 100 * i32::from(earlier.contains(&signature));
            (score + popular - old + 4 * releases.len().saturating_sub(1).min(3) as i32 + fastrand::i32(0..6), id, artist)
        }).collect();
        ranked.sort_by_key(|&(score, _, _)| std::cmp::Reverse(score));
        let mut artists = HashMap::<_, usize>::new();
        let mut mix = Vec::new();
        let mut deferred = Vec::new();
        for (_, id, artist) in ranked {
            if mix.len() == size { break; }
            let count = artists.entry(artist).or_default();
            if artist == 0 || best.artist.is_some() || *count < 3 {
                mix.push(id);
                *count += 1;
            } else {
                deferred.push(id);
            }
        }
        mix.extend(deferred.into_iter().take(size - mix.len()));
        fastrand::shuffle(&mut mix);
        Ok(mix)
    }

    fn track_where(&self, view: Option<&View>, q: &TrackQuery) -> (Where, (String, Vec<Value>)) {
        let mut w = Where::default();
        if let Some(k) = q.kind {
            w.and(&kind_sql("t.kind", k, q.artist.is_some() || q.album.is_some() || q.search.is_some() || q.dir.is_some()), []);
        }
        let mut natural = "t.sort";
        if let Some(a) = q.album {
            w.and("t.album_id = ?", [Value::Integer(a as i64)]);
            natural = "t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END, t.file, t.id";
        }
        if let Some(a) = q.artist {
            w.and(
                "(t.id IN (SELECT track_id FROM track_artists WHERE artist_id = ? AND role = 0) OR t.album_id IN (SELECT id FROM albums WHERE artist_id = ?))",
                [Value::Integer(a as i64), Value::Integer(a as i64)],
            );
            if q.album.is_none() {
                natural = "al.year, al.sort, t.album_id, t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END";
            }
        }
        if let Some(g) = q.genre {
            w.and("t.id IN (SELECT track_id FROM track_genres WHERE genre_id = ?)", [Value::Integer(g as i64)]);
            if q.album.is_none() && q.artist.is_none() {
                natural = "al.sort, t.album_id, t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END";
            }
        }
        if let Some(y) = q.year {
            w.and("t.year = ?", [Value::Integer(y as i64)]);
        }
        if let Some(d) = q.dir {
            w.and("t.dir_id = ?", [Value::Integer(d as i64)]);
            natural = "t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END, t.file, t.id";
        }
        let mut order_vals = Vec::new();
        let mut exact_order = None;
        if let Some(query) = q.search
            && let Some(search) = Search::new(query)
        {
            search.add_filter(&self.db, &mut w, "t.id", 't');
            if q.sort.is_none() {
                let words = Value::Text(serde_json::json!(terms(query).iter().flat_map(Term::texts).collect::<Vec<_>>()).to_string());
                // The whole title, titles with every word, songs by exactly that artist,
                // titles on the same word prefixes as FTS, then any other credits.
                let by_title = format!("CASE WHEN {} = ? THEN 0
                    WHEN NOT EXISTS (SELECT 1 FROM json_each(?) AS word WHERE instr(' ' || t.sort || ' ', ' ' || word.value || ' ') = 0) THEN 1
                    WHEN EXISTS (SELECT 1 FROM track_artists ta JOIN artists x ON x.id = ta.artist_id WHERE ta.track_id = t.id AND ta.role = 0 AND {} = ?) THEN 2
                    WHEN NOT EXISTS (SELECT 1 FROM json_each(?) AS word WHERE instr(' ' || t.sort, ' ' || word.value) = 0) THEN 3
                    ELSE 4 END, t.sort, t.id", whole_sql("t.sort"), whole_sql("x.sort"));
                exact_order = Some(search.exact_first("t.id", 't', &by_title));
                order_vals = vec![Value::Text(search.exact), whole(&fold(query)), words.clone(), whole(&sort_key(query)), words];
            }
        }
        w.view(view, "t.id", "t");
        let order = match q.sort {
            None => natural,
            Some(TrackSort::Title) => "t.sort",
            Some(TrackSort::AlbumTrack) => "al.year, al.sort, t.album_id, t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END",
            Some(TrackSort::TrackNum) => "t.disc, t.track_no, CASE WHEN al.dir_id IS NULL THEN t.sort END, t.file, t.id",
            Some(TrackSort::Random) => "random()",
            Some(TrackSort::New) => "t.added DESC",
        };
        (w, (exact_order.unwrap_or_else(|| order.to_string()), order_vals))
    }

    pub fn tracks(&self, view: Option<&View>, q: &TrackQuery, start: usize, count: usize) -> (usize, Vec<TrackInfo>) {
        let (w, (order, order_vals)) = self.track_where(view, q);
        let (total, ids) = self.count_and("t.id", TRACK_FROM, &w, (&order, &order_vals), start, count, |r| r.get::<_, u32>(0));
        (total, self.tracks_info(&ids))
    }

    pub fn track_ids(&self, view: Option<&View>, q: &TrackQuery) -> Vec<TrackId> {
        let (w, (order, order_vals)) = self.track_where(view, q);
        self.count_and("t.id", TRACK_FROM, &w, (&order, &order_vals), 0, usize::MAX, |r| r.get::<_, u32>(0)).1
    }


    /// Build (or rebuild) the allowed slice of the library for a rule set.
    pub fn build_view(&self, name: &str, p: &Profile, book_age: Option<u8>) -> View {
        let mut w = Where::default();
        let list = |v: &Vec<String>| -> Vec<String> { v.iter().map(|s| fold(s)).filter(|s| !s.is_empty()).collect() };
        let in_list = |v: &[String]| -> String { v.iter().map(|_| "?").collect::<Vec<_>>().join(", ") };
        if p.block_explicit {
            w.and(if book_age.is_some() { "(t.kind = 1 OR (t.flags & 1) = 0)" } else { "(t.flags & 1) = 0" }, []);
        }
        if p.block_audiobooks {
            w.and("t.kind = 0", []);
        } else if let Some(age) = book_age {
            w.and(
                "(t.kind = 0 OR EXISTS(SELECT 1 FROM albums al
                    JOIN book_age_ratings rating ON rating.album_key = al.key
                    WHERE al.id = t.album_id AND rating.minimum_age <= ?))",
                [Value::Integer(i64::from(age))],
            );
        }
        let bg = list(&p.blocked_genres);
        if !bg.is_empty() {
            w.and(
                &format!("(t.kind = 1 OR NOT EXISTS(SELECT 1 FROM track_genres tg JOIN genres g ON g.id = tg.genre_id WHERE tg.track_id = t.id AND g.fold IN ({})))", in_list(&bg)),
                bg.iter().cloned().map(Value::Text),
            );
        }
        // "Only allow": by one of these artists OR with one of these tags.
        let ag = list(&p.allowed_genres);
        let aa = list(&p.allowed_artists);
        if !ag.is_empty() || !aa.is_empty() {
            let mut parts = vec![];
            let mut vals: Vec<Value> = vec![];
            if !ag.is_empty() {
                parts.push(format!("EXISTS(SELECT 1 FROM track_genres tg JOIN genres g ON g.id = tg.genre_id WHERE tg.track_id = t.id AND g.fold IN ({}))", in_list(&ag)));
                vals.extend(ag.iter().cloned().map(Value::Text));
            }
            if !aa.is_empty() {
                let l = in_list(&aa);
                parts.push(format!(
                    "EXISTS(SELECT 1 FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id = t.id AND a.fold IN ({l})) \
                     OR EXISTS(SELECT 1 FROM albums al3 JOIN artists a ON a.id = al3.artist_id WHERE al3.id = t.album_id AND a.fold IN ({l}))"
                ));
                vals.extend(aa.iter().cloned().chain(aa.iter().cloned()).map(Value::Text));
            }
            w.and(&format!("(t.kind = 1 OR {})", parts.join(" OR ")), vals);
        }
        let ba = list(&p.blocked_artists);
        if !ba.is_empty() {
            let l = in_list(&ba);
            w.and(
                &format!(
                    "NOT EXISTS(SELECT 1 FROM track_artists ta JOIN artists a ON a.id = ta.artist_id WHERE ta.track_id = t.id AND a.fold IN ({l})) \
                     AND NOT EXISTS(SELECT 1 FROM albums al2 JOIN artists a ON a.id = al2.artist_id WHERE al2.id = t.album_id AND a.fold IN ({l}))"
                ),
                ba.iter().cloned().chain(ba.iter().cloned()).map(Value::Text),
            );
        }
        let folder = |f: &String| -> (String, [Value; 3]) {
            let f = f.trim_end_matches('/').to_string();
            ("(d.path = ? OR substr(d.path, 1, length(?) + 1) = ? || '/')".to_string(), [Value::Text(f.clone()), Value::Text(f.clone()), Value::Text(f)])
        };
        if !p.allowed_folders.is_empty() {
            let parts: Vec<(String, [Value; 3])> = p.allowed_folders.iter().map(folder).collect();
            let sql = parts.iter().map(|p| p.0.clone()).collect::<Vec<_>>().join(" OR ");
            w.and(&format!("({sql})"), parts.into_iter().flat_map(|p| p.1));
        }
        let _ = text_array;
        let generation = self.generation();
        let mut tracks = BitSet::new(0);
        let r = self.db.write(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM allowed WHERE profile = ?1", [name])?;
            let mut vals = vec![Value::Text(name.to_string())];
            vals.extend(w.vals.iter().cloned());
            tx.execute(
                &format!("INSERT INTO allowed(profile, kind, id) SELECT ?, 't', t.id FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE 1{}", w.sql),
                rusqlite::params_from_iter(vals.iter()),
            )?;
            tx.execute_batch(&format!(
                "INSERT OR IGNORE INTO allowed(profile, kind, id) SELECT '{n}', 'a', t.album_id FROM tracks t \
                   WHERE t.id IN (SELECT id FROM allowed WHERE profile = '{n}' AND kind = 't') AND t.album_id IS NOT NULL;
                 INSERT OR IGNORE INTO allowed(profile, kind, id) SELECT '{n}', 'r', ta.artist_id FROM track_artists ta \
                   WHERE ta.track_id IN (SELECT id FROM allowed WHERE profile = '{n}' AND kind = 't');
                 INSERT OR IGNORE INTO allowed(profile, kind, id) SELECT '{n}', 'r', al.artist_id FROM albums al \
                   WHERE al.id IN (SELECT id FROM allowed WHERE profile = '{n}' AND kind = 'a') AND al.artist_id IS NOT NULL;
                 INSERT OR IGNORE INTO allowed(profile, kind, id) SELECT '{n}', 'g', tg.genre_id FROM track_genres tg \
                   WHERE tg.track_id IN (SELECT id FROM allowed WHERE profile = '{n}' AND kind = 't');",
                n = name.replace('\'', "''")
            ))?;
            {
                let mut st = tx.prepare("SELECT id FROM allowed WHERE profile = ?1 AND kind = 't'")?;
                for id in st.query_map([name], |r| r.get::<_, u32>(0))? {
                    tracks.set(id?);
                }
            }
            tx.commit()
        });
        if let Err(e) = r {
            tracing::error!("building parental view for {name}: {e}");
        }
        View { generation, profile: name.to_string(), tracks }
    }
}

#[test]
fn quoted_phrases_skip_spelling_correction() {
    assert_eq!(
        terms("love \"Hey Jude\" beatles"),
        vec![Term::Word("love".into()), Term::Phrase("hey jude".into(), "hey jude".into()), Term::Word("beatles".into())]
    );
    assert_eq!(terms("\u{201c}Abbey Road\u{201d}"), vec![Term::Phrase("abbey road".into(), "abbey road".into())]);
    assert_eq!(terms("\"unclosed phr"), vec![Term::Phrase("unclosed phr".into(), "unclosed phr".into())]);
    assert_eq!(terms("\"\" x"), vec![Term::Word("x".into())]);
    let search = Search::new("\"Hello\"").unwrap();
    assert_eq!(search.fuzzy, "\"hello\"");
    assert!(!search.expanded);
    let search = Search::new("helo \"Hey Jude\"").unwrap();
    assert!(search.fuzzy.starts_with("(\"helo\"* OR "));
    assert!(search.fuzzy.ends_with(" AND \"hey jude\""));
    assert_eq!(search.exact, "\"helo\"* AND \"hey jude\"");

    use crate::library::scan::{RawTrack, apply};
    let dir = std::env::temp_dir().join(format!("trill-quoted-search-{}", crate::security::random_hex(8)));
    std::fs::create_dir_all(&dir).unwrap();
    let lib = Library::open(&dir.join("lib.db")).unwrap();
    let roots = [("/music".into(), Kind::Music)];
    let tracks = ["Hey Jude", "Jude Hey", "Hello", "Hullo", "Hello Again"]
        .iter()
        .enumerate()
        .map(|(n, title)| RawTrack {
            kind: Some(Kind::Music), path: format!("/music/a/{n:02}.mp3").into(), title: title.to_string(),
            album: "A".into(), ..Default::default()
        })
        .collect();
    lib.db.write(|c| apply(c, &roots, tracks, &[])).unwrap();
    let titles = |query: &str| {
        let mut out = lib.tracks(None, &TrackQuery { search: Some(query), ..Default::default() }, 0, 50).1
            .into_iter().map(|t| t.title).collect::<Vec<_>>();
        out.sort();
        out
    };
    assert_eq!(titles("hullo"), ["Hello", "Hello Again", "Hullo"]);
    assert_eq!(titles("\"hullo\""), ["Hullo"]);
    assert_eq!(titles("\"hello\""), ["Hello", "Hello Again"]);
    assert_eq!(titles("\"hel\""), Vec::<String>::new());
    assert_eq!(titles("\"hey jude\""), ["Hey Jude"]);
    assert_eq!(titles("hey jude"), ["Hey Jude", "Jude Hey"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn names_are_found_however_they_are_punctuated() {
    use crate::library::scan::{RawTrack, apply};
    let dir = std::env::temp_dir().join(format!("trill-punctuation-{}", crate::security::random_hex(8)));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("lib.db");
    let lib = Library::open(&path).unwrap();
    let tracks = ["U.S. Girls", "R.E.M.", "AC/DC", "Fenix*TX", "MØ", "Earth, Wind & Fire", "Jay-Z", "ABBA", "The Bee Gees"].iter().enumerate()
        .map(|(n, artist)| RawTrack {
            kind: Some(Kind::Music), path: format!("/music/{n}/1.mp3").into(), title: format!("Song {n}"), album: format!("Live {n}"),
            artists: vec![artist.to_string()], album_artists: vec![artist.to_string()], ..Default::default()
        }).chain([RawTrack {
            kind: Some(Kind::Music), path: "/music/9/1.mp3".into(), title: "Born in the U.S.A.".into(), album: "Born in the U.S.A.".into(), ..Default::default()
        }]).collect();
    lib.db.write(|c| apply(c, &[("/music".into(), Kind::Music)], tracks, &[])).unwrap();
    let check = |lib: &Library| {
        for (artist, searches) in [
            ("U.S. Girls", &["U.S. Girls", "u.s girls", "us girls", "u s girls", "u.s. gir", "us grils", "\"us girls\"", "\"u.s. girls\""][..]),
            ("R.E.M.", &["r.e.m.", "R.E.M", "rem", "r e m", "r. e. m."]),
            ("AC/DC", &["ac/dc", "acdc", "ac dc", "ac-dc"]),
            ("Fenix*TX", &["fenix*tx", "fenixtx", "fenix tx"]),
            ("MØ", &["mø", "mo"]),
            ("Earth, Wind & Fire", &["earth wind and fire", "earth, wind & fire", "earth wind fire", "\"earth wind and fire\""]),
            ("Jay-Z", &["jay z", "jayz", "jay-z"]),
            ("ABBA", &["abba", "A.B.B.A.", "a b b a"]),
        ] {
            for search in searches {
                let artists = lib.artists(None, &ArtistQuery { search: Some(search), ..Default::default() }, 0, 50).1;
                assert_eq!(artists.first().map(|a| a.name.as_str()), Some(artist), "{search}");
                let songs = lib.tracks(None, &TrackQuery { search: Some(search), ..Default::default() }, 0, 50).1;
                assert!(songs.iter().any(|t| t.artists.iter().any(|a| a.1 == artist)), "songs for {search}");
            }
        }
        for search in ["born in the usa", "born in the u.s.a"] {
            assert_eq!(lib.albums(None, &AlbumQuery { search: Some(search), ..Default::default() }, 0, 50).0, 1, "{search}");
            assert_eq!(lib.tracks(None, &TrackQuery { search: Some(search), ..Default::default() }, 0, 50).0, 1, "{search}");
        }
        assert_eq!(lib.artists(None, &ArtistQuery { search: Some("us boys"), ..Default::default() }, 0, 50).0, 0);
    };
    check(&lib);
    // An index from before this is brought up to date when it's opened.
    lib.db.write(|c| c.execute_batch(
        "UPDATE fts SET text = (SELECT name FROM artists WHERE id = ref) WHERE kind = 'r';
         UPDATE fts SET text = (SELECT title FROM albums WHERE id = ref) WHERE kind = 'a';
         UPDATE fts SET text = (SELECT t.title || ' ' || COALESCE(group_concat(a.name, ' '), '') FROM tracks t LEFT JOIN track_artists ta ON ta.track_id = t.id
           LEFT JOIN artists a ON a.id = ta.artist_id WHERE t.id = ref) WHERE kind = 't';
         DELETE FROM settings WHERE key = 'fts_joined';")).unwrap();
    drop(lib);
    check(&Library::open(&path).unwrap());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn whole_names_come_before_partial_ones() {
    use crate::library::scan::{RawTrack, apply};
    let dir = std::env::temp_dir().join(format!("trill-whole-names-{}", crate::security::random_hex(8)));
    std::fs::create_dir_all(&dir).unwrap();
    let lib = Library::open(&dir.join("lib.db")).unwrap();
    let tracks = [("A Day to Remember", "A Remix", "A Remedy"), ("R.E.M.", "Drive", "R.E.M."), ("Rema", "Calm Down", "Rave"), ("Sleepers", "REM Sleep", "Dreams")]
        .iter().enumerate().map(|(n, (artist, title, album))| RawTrack {
            kind: Some(Kind::Music), path: format!("/music/{n}/1.mp3").into(), title: title.to_string(), album: album.to_string(),
            artists: vec![artist.to_string()], album_artists: vec![artist.to_string()], ..Default::default()
        }).collect();
    lib.db.write(|c| apply(c, &[("/music".into(), Kind::Music)], tracks, &[])).unwrap();
    for search in ["rem", "REM", "r.e.m", "R.E.M."] {
        let artists = lib.artists(None, &ArtistQuery { search: Some(search), ..Default::default() }, 0, 50).1;
        assert_eq!(artists.iter().take(2).map(|a| a.name.as_str()).collect::<Vec<_>>(), ["R.E.M.", "A Day to Remember"], "{search}");
        assert_eq!(lib.albums(None, &AlbumQuery { search: Some(search), ..Default::default() }, 0, 50).1[0].title, "R.E.M.", "{search}");
    }
    let songs = lib.tracks(None, &TrackQuery { search: Some("rem"), ..Default::default() }, 0, 50).1.into_iter().map(|t| t.title).collect::<Vec<_>>();
    assert_eq!(songs, ["REM Sleep", "Drive", "A Remix", "Calm Down"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn era_mix_plays_the_best_known_songs_that_year_first_released() {
    use crate::library::scan::{RawTrack, apply};

    let dir = std::env::temp_dir().join(format!("trill-era-mix-{}", crate::security::random_hex(8)));
    std::fs::create_dir_all(&dir).unwrap();
    let lib = Library::open(&dir.join("lib.db")).unwrap();
    let roots = [("/music".into(), Kind::Music)];
    let track = |path: &str, artist: &str, title: &str, album: &str, year: u16| RawTrack {
        kind: Some(Kind::Music), path: format!("/music/{path}.mp3").into(), title: title.into(), album: album.into(),
        artists: vec![artist.into()], album_artists: vec![artist.into()], year, ..Default::default()
    };
    let mut tracks = vec![
        track("hit", "Hit Maker", "The Hit", "Debut", 2009),
        track("hit-remix", "Hit Maker", "The Hit (Someone's Remix)", "Singles", 2009),
        track("old-2006", "Old Band", "Old Song", "First", 2006),
        track("old-2009", "Old Band", "Old Song", "Second", 2009),
    ];
    tracks.extend((0..60).map(|n| track(&format!("filler{n}"), &format!("Artist {n}"), &format!("Filler {n}"), &format!("Album {n}"), 2009)));
    lib.db.write(|c| apply(c, &roots, tracks, &[])).unwrap();
    let id = |name: &str| lib.find_track_by_path(Path::new(&format!("/music/{name}.mp3"))).unwrap();
    // A remix known by the song's name lends the song its popularity.
    let popular = HashMap::from([(id("hit-remix"), 0.9), (id("old-2009"), 1.0)]);
    for _ in 0..20 {
        let mix = lib.best_mix(&popular, None, &super::best::Best { years: Some((2009, 2009)), ..Default::default() }, &Default::default(), false).unwrap();
        assert_eq!(mix.len(), 40);
        assert!(mix.contains(&id("hit")) && !mix.contains(&id("hit-remix")));
        assert!(!mix.contains(&id("old-2009")), "it came out in 2006");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn music_previews_count_albums_and_show_only_visible_music() {
    use crate::library::scan::{RawTrack, apply};

    let dir = std::env::temp_dir().join(format!("trill-music-previews-{}", crate::security::random_hex(8)));
    std::fs::create_dir_all(&dir).unwrap();
    let lib = Library::open(&dir.join("lib.db")).unwrap();
    let roots = [("/music".into(), Kind::Music), ("/books".into(), Kind::Audiobook)];
    let mut tracks = (1..=5).map(|n| RawTrack {
        kind: Some(Kind::Music), path: format!("/music/{n}/01.mp3").into(), album: n.to_string(),
        year: 1999, genres: vec!["Pop".into()], ..Default::default()
    }).collect::<Vec<_>>();
    tracks[0].genres.push("Blocked".into());
    tracks.push(RawTrack {
        kind: Some(Kind::Music), path: "/music/1/02.mp3".into(), album: "1".into(),
        year: 2001, genres: vec!["Pop".into(), "Soul".into()], ..Default::default()
    });
    tracks.push(RawTrack {
        kind: Some(Kind::Audiobook), path: "/books/Story/01.mp3".into(), album: "Story".into(),
        year: 1999, genres: vec!["Pop".into()], ..Default::default()
    });
    lib.db.write(|c| apply(c, &roots, tracks, &[])).unwrap();
    let genres = lib.genres(None, None, 0, 10).1;
    let id = |genre: &str| genres.iter().find(|(_, name)| name == genre).unwrap().0;
    let all = lib.genre_previews(None, 42).unwrap();
    assert_eq!(all[&id("Pop")].album_count, 5);
    assert_eq!(all[&id("Pop")].covers.len(), 3);
    assert_eq!(all[&id("Pop")].covers, lib.genre_previews(None, 42).unwrap()[&id("Pop")].covers);
    let years = lib.year_previews(None, 42).unwrap();
    assert_eq!(years.len(), 1);
    assert_eq!(years[&1999].album_count, 5);
    assert_eq!(years[&1999].covers.len(), 1);

    let view = lib.build_view("restricted", &Profile { allowed_genres: vec!["Soul".into()], all_audiobooks: true, ..Default::default() }, None);
    let allowed = lib.find_track_by_path(Path::new("/music/1/02.mp3")).unwrap();
    let filtered = lib.genre_previews(Some(&view), 42).unwrap();
    assert!(!filtered.contains_key(&id("Blocked")));
    assert_eq!(filtered[&id("Pop")].album_count, 1);
    assert_eq!(filtered[&id("Pop")].covers, [allowed]);
    assert_eq!(lib.year_previews(Some(&view), 42).unwrap()[&1999].covers, [allowed]);

    // The same album, genre and decade filters apply before shuffling or
    // paging. Only the allowed song on album 1 has been left alone for weeks.
    lib.record_play(Path::new("/music/1/02.mp3"));
    lib.record_play(Path::new("/music/2/01.mp3"));
    lib.db.write(|c| c.execute("UPDATE stats SET last_played = 1", [])).unwrap();
    lib.record_play(Path::new("/music/1/01.mp3"));
    let picks = |view, history, decade, genre| lib.albums(view, &AlbumQuery {
        kind: Some(Kind::Music), sort: AlbumSort::SeededRandom(17), genre: Some(id(genre)),
        decade: Some(decade), history: Some(history), ..Default::default()
    }, 0, 1);
    use AlbumHistory::*;
    assert_eq!(picks(None, Played, 1990, "Pop").0, 2);
    assert_eq!(picks(None, Unplayed, 1990, "Pop").0, 3);
    assert_eq!(picks(None, Rediscover, 1990, "Pop").1[0].title, "2");
    assert_eq!(picks(None, Played, 2000, "Pop").0, 0);
    assert_eq!(picks(Some(&view), Rediscover, 1990, "Soul").1[0].title, "1");
    assert_eq!(picks(Some(&view), Played, 1990, "Blocked").0, 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
mod bench {
    use super::*;
    use crate::library::scan::{RawTrack, apply};
    use std::time::Instant;

    fn rss_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()))
            .unwrap_or(0)
    }

    fn time<R>(label: &str, n: u32, mut f: impl FnMut() -> R) -> R {
        let t = Instant::now();
        let mut r = f();
        for _ in 1..n {
            r = f();
        }
        println!("{label}: {:.2?}", t.elapsed() / n);
        r
    }

    /// `cargo test --release sqlite_100k -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sqlite_100k() {
        let dir = std::env::temp_dir().join(format!("sqz-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rss0 = rss_kib();
        let lib = Library::open(&dir.join("bench.db")).unwrap();
        let raws: Vec<RawTrack> = (0..100_000u32)
            .map(|i| {
                let album = i / 11;
                let artist = album % 4000;
                RawTrack {
                    kind: Some(Kind::Music),
                    path: PathBuf::from(format!("/music/Artist {artist:04}/Album {album:05}/{:02} - Some Song Title {i}.flac", i % 11 + 1)),
                    title: format!("Some Song Title {i}"),
                    artists: vec![format!("Artist {artist:04}")],
                    album: format!("Album {album:05}"),
                    genres: vec![format!("Genre {}", i % 40)],
                    track_no: (i % 11 + 1) as u16,
                    year: 1960 + (album % 60) as u16,
                    duration_ms: 200_000,
                    sample_rate: 44100,
                    bits: 16,
                    channels: 2,
                    format: Some(Format::Flac),
                    explicit: if i % 17 == 0 { Some(true) } else { None },
                    rg_track: RG_NONE,
                    rg_album: RG_NONE,
                    ..Default::default()
                }
            })
            .collect();
        let roots = vec![(PathBuf::from("/music"), Kind::Music)];
        let t = Instant::now();
        lib.db.write(|c| apply(c, &roots, raws, &[])).unwrap();
        println!("full import of 100k tracks: {:.2?}", t.elapsed());
        let db = std::fs::metadata(dir.join("bench.db")).map(|m| m.len()).unwrap_or(0)
            + std::fs::metadata(dir.join("bench.db-wal")).map(|m| m.len()).unwrap_or(0);
        println!("database on disk: {:.1} MiB", db as f64 / 1048576.0);
        let q = AlbumQuery { kind: Some(Kind::Music), ..Default::default() };
        let (n, _) = time("albums, first page of 100 (sorted, with count)", 20, || lib.albums(None, &q, 0, 100));
        println!("  ({n} albums)");
        time("albums, page 50 of 100", 20, || lib.albums(None, &q, 5000, 100));
        let (n, _) = time("track search 'title 4242'", 20, || lib.tracks(None, &TrackQuery { search: Some("title 4242"), ..Default::default() }, 0, 50));
        println!("  ({n} hits)");
        time("album tracks with full info", 50, || lib.tracks(None, &TrackQuery { album: Some(500), ..Default::default() }, 0, 100));
        let ids: Vec<u32> = (1..=100).collect();
        time("100 tracks by id (status/queue page)", 50, || lib.tracks_info(&ids));
        let p = crate::parental::Profile { block_explicit: true, blocked_genres: vec!["Genre 3".into()], ..Default::default() };
        let v = time("parental view build (allowed table + bitset)", 3, || lib.build_view("kids", &p, None));
        println!("  ({} visible)", v.tracks.count());
        let (n, _) = time("filtered album search 'album 01'", 20, || {
            lib.albums(Some(&v), &AlbumQuery { kind: Some(Kind::Music), search: Some("album 01"), ..Default::default() }, 0, 100)
        });
        println!("  ({n} albums)");
        // incremental: one changed file
        let one = vec![RawTrack {
            id: Some(4242),
            kind: Some(Kind::Music),
            path: PathBuf::from("/music/Artist 0385/Album 00385/08 - Some Song Title 4242.flac"),
            title: "Retagged title".into(),
            artists: vec!["Artist 0385".into()],
            album: "Album 00385".into(),
            rg_track: RG_NONE,
            rg_album: RG_NONE,
            ..Default::default()
        }];
        time("incremental update of one changed file", 1, || lib.db.write(|c| apply(c, &roots, one.clone(), &[])).unwrap());
        println!("process RSS growth: {:.1} MiB", (rss_kib() as f64 - rss0 as f64) / 1024.0);
        drop(lib);
        let t = Instant::now();
        let lib = Library::open(&dir.join("bench.db")).unwrap();
        let c = lib.counts(Kind::Music);
        println!("reopen + count: {:.2?} ({} tracks)", t.elapsed(), c.tracks);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
