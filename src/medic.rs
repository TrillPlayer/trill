//! The Medic: looks over the library and its files, and reports what needs
//! attention, each with a plain explanation and a fix. Checks run in the
//! background after the library changes (and at least daily) and on demand;
//! the last report is kept in `metadata.db` so it shows straight away.
//!
//! Scan and fix supports library overlays and explicit file writes. Removed music is
//! moved to the removed-albums folder, never deleted outright.

use crate::library::{Kind, Library};
use crate::server::Server;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub mod identify;
pub mod models;
pub mod jobs;
pub(crate) mod enrich;
pub(crate) mod provider;
mod writer;
pub mod terminal;

/// Items listed per finding (the count is always the full number).
const MAX_ITEMS: usize = 500;
const AUDIO: &[&str] = &["mp3", "flac", "m4a", "m4b", "aac", "ogg", "oga", "opus", "wav", "aif", "aiff", "wma", "ape", "wv", "mpc", "dsf", "alac"];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Item {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<u32>,
    #[serde(default)]
    pub book: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    /// "problem" (something is broken), "tidy" (worth doing) or "info".
    pub severity: String,
    pub title: String,
    pub explain: String,
    pub total: usize,
    pub items: Vec<Item>,
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub at: i64,
    pub took_ms: u64,
    pub files: usize,
    pub findings: Vec<Finding>,
    /// Checks that passed, for the "all good" list.
    pub passed: Vec<String>,
}

static REPORT: Mutex<Option<Report>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
static CHECKED_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn report() -> (Option<Report>, bool) {
    let mut r = REPORT.lock();
    if r.is_none() {
        *r = crate::toplists::report("medic").and_then(|j| serde_json::from_str(&j).ok());
    }
    (r.clone(), RUNNING.load(Ordering::SeqCst))
}

/// Drop findings about albums that have left the library and files or
/// folders that no longer exist, without waiting for the next check.
/// Blocking (it looks at the disk).
pub fn prune(lib: &Library) -> usize {
    let Some(mut r) = report().0 else { return 0 };
    let mut gone = 0;
    for f in &mut r.findings {
        let before = f.items.len();
        f.items.retain(|i| i.album_id.is_none_or(|id| lib.album(id).is_some()) && i.path.as_ref().is_none_or(|p| Path::new(p).exists()));
        let n = before - f.items.len();
        f.total = f.total.saturating_sub(n);
        gone += n;
    }
    r.findings.retain(|f| f.total > 0 || f.items.len() > 0);
    if gone > 0 {
        if let Ok(json) = serde_json::to_string(&r) {
            crate::toplists::keep_report("medic", &json);
        }
        *REPORT.lock() = Some(r);
    }
    gone
}

/// Look at missing covers again after one has been saved, so the album
/// leaves the report (and the Issues badge) now instead of at the next full
/// check. Saving cover.jpg doesn't change the library, so nothing else would
/// prompt one. Blocking (it reads artwork from disk).
pub fn recheck_covers(lib: &Library) {
    let Some(mut r) = report().0 else { return };
    let Some(at) = r.findings.iter().position(|f| f.id == "missing_covers") else { return };
    match missing_covers(lib) {
        Some(f) => r.findings[at] = f,
        None => {
            r.findings.remove(at);
        }
    }
    if let Ok(json) = serde_json::to_string(&r) {
        crate::toplists::keep_report("medic", &json);
    }
    *REPORT.lock() = Some(r);
}

/// Look the library over now (unless already doing so).
pub fn check(server: Arc<Server>) -> bool {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    finish_check(server);
    true
}

/// Check again with the current settings: now, or straight after the check
/// that is running (which started with the old ones).
pub fn recheck(server: Arc<Server>) {
    AGAIN.store(true, Ordering::SeqCst);
    if check(server) {
        AGAIN.store(false, Ordering::SeqCst);
    }
}

static AGAIN: AtomicBool = AtomicBool::new(false);

fn finish_check(server: Arc<Server>) {
    tokio::task::spawn_blocking(move || loop {
        let generation = server.lib.generation();
        let start = std::time::Instant::now();
        let mut report = run(&server);
        report.took_ms = start.elapsed().as_millis() as u64;
        tracing::info!("medic: {} finding(s) in {} ms", report.findings.len(), report.took_ms);
        if let Ok(json) = serde_json::to_string(&report) {
            crate::toplists::keep_report("medic", &json);
        }
        *REPORT.lock() = Some(report);
        CHECKED_GENERATION.store(generation, Ordering::SeqCst);
        if AGAIN.swap(false, Ordering::SeqCst) {
            continue;
        }
        RUNNING.store(false, Ordering::SeqCst);
        // Asked for while this one finished: go round again.
        if !AGAIN.swap(false, Ordering::SeqCst) || RUNNING.swap(true, Ordering::SeqCst) {
            break;
        }
    });
}

/// Re-check after the library changes (once things have been quiet a few
/// minutes), and at least once a day.
pub fn start(server: Arc<Server>) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(90)).await;
        let mut seen = server.lib.generation();
        let mut changed_at = std::time::Instant::now();
        loop {
            let generation = server.lib.generation();
            if generation != seen {
                seen = generation;
                changed_at = std::time::Instant::now();
                let s = server.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    prune(&s.lib);
                    jobs::sweep(&s)
                })
                .await;
            }
            let age = report().0.map_or(i64::MAX, |r| chrono::Utc::now().timestamp() - r.at);
            let stale = CHECKED_GENERATION.load(Ordering::SeqCst) != generation && changed_at.elapsed().as_secs() > 180;
            if (stale || age > 86400) && !server.scan.running.load(Ordering::SeqCst) {
                check(server.clone());
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
}

/// Import folders (when they sit inside a library folder) aren't checked.
fn skip_dirs(roots: &[(PathBuf, Kind)]) -> Vec<PathBuf> {
    roots.iter().map(|(r, _)| crate::intake::inbox_of(r)).collect()
}

fn roots(server: &Server) -> Vec<(PathBuf, Kind)> {
    crate::intake::folder_paths(server).map(|(p, k)| (p.canonicalize().unwrap_or_else(|_| p.to_owned()), k)).collect()
}

fn run(server: &Server) -> Report {
    let lib = &server.lib;
    let mut report = Report { at: chrono::Utc::now().timestamp(), ..Default::default() };
    let on = jobs::policy(server).checks;
    let mut add = |enabled: bool, name: &str, finding: &dyn Fn() -> Option<Finding>| {
        if !enabled {
            return;
        }
        match finding() {
            Some(f) => report.findings.push(f),
            None => report.passed.push(name.to_string()),
        }
    };
    add(on.misplaced_book, "No likely audiobooks in Music", &|| misplaced_books(lib));
    add(on.damaged_tags, "Tags read cleanly", &|| damaged_tags(lib));
    add(on.missing_covers, "Every album has a cover", &|| missing_covers(lib));
    add(on.missing_genres, "Every album has a genre", &|| missing_genres(lib));
    add(on.unknown_release, "Music has album tags", &|| identify::missing_albums(lib));
    let songs = album_songs(lib);
    // Albums the fixes sort out completely leave the muddled list; an album
    // whose numbers clash even without its copies stays on it.
    let resolved = |al: &u32, away: &[&Song]| {
        let mut seen = HashSet::new();
        !songs[al].iter().filter(|s| !away.iter().any(|a| a.path == s.path)).any(|s| s.track > 0 && !seen.insert((s.disc, s.track)))
    };
    let mut handled: HashSet<u32> = HashSet::new();
    if on.copies {
        handled.extend(album_copies(&songs).into_iter().filter(|(al, _, away)| resolved(al, away)).map(|(al, _, _)| al));
    }
    if on.unnumbered_discs {
        handled.extend(album_discs(&songs).into_iter().map(|(al, _)| al));
    }
    add(on.copies, "No songs in twice", &|| copies(lib, &songs));
    add(on.unnumbered_discs, "Every disc is numbered", &|| unnumbered_discs(lib, &songs));
    add(on.track_numbers, "Track numbers are in order", &|| track_numbers(lib, &handled));
    add(on.books_without_year, "Every audiobook has a year", &|| books_without_year(lib));
    let roots = roots(server);
    let walk = if on.empty_folders || on.orphan_lyrics { folders(&roots) } else { Walk::default() };
    add(on.bins, "No bins inside the library", &|| bins(&roots));
    add(on.empty_folders, "No empty folders", &|| empty_folders(&walk));
    add(on.orphan_lyrics, "No lyrics files without songs", &|| orphan_lyrics(&walk));
    add(on.disk, "Room on the disk", &|| disk(&roots));
    add(on.imports, "No imports waiting", &|| imports(server));
    report.files = songs.values().map(Vec::len).sum();
    let order = |s: &str| match s { "problem" => 0, "tidy" => 1, _ => 2 };
    report.findings.sort_by_key(|f| order(&f.severity));
    report
}

fn album_item(lib: &Library, id: u32, note: String) -> Item {
    let al = lib.album(id);
    Item {
        label: al.as_ref().map(|a| a.title.clone()).unwrap_or_else(|| format!("Album {id}")),
        note: [al.as_ref().map(|a| a.artist.clone()).unwrap_or_default(), note].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
        album_id: Some(id),
        book: al.is_some_and(|a| a.kind == Kind::Audiobook),
        path: None,
    }
}

// ------------------------------------------------------------------ checks

fn misplaced_books(lib: &Library) -> Option<Finding> {
    let sql = format!("SELECT d.path || '/' || t.file, t.duration_ms, t.album_id
        FROM tracks t JOIN dirs d ON t.dir_id=d.id WHERE t.kind=0 AND {} ORDER BY d.path,t.file",
        crate::library::dj::LIKELY_BOOK);
    let mut items: Vec<Item> = lib.db.read(|c| {
        let mut stmt = c.prepare(&sql)?;
        stmt.query_map([], |r| {
            let path = PathBuf::from(r.get::<_, String>(0)?);
            let mins = r.get::<_, u32>(1)? / 60000;
            Ok(Item {
                label: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                note: format!("{} h {} min · {}", mins / 60, mins % 60, path.display()),
                path: Some(path.display().to_string()), album_id: r.get(2)?, book: false,
            })
        })?.collect()
    }).ok()?;
    let total = items.len();
    if total == 0 {return None;}
    items.truncate(MAX_ITEMS);
    Some(Finding {
        id: "misplaced_book".into(), severity: "tidy".into(), title: "Possible audiobooks in Music".into(),
        explain: "These files run for at least an hour and have audiobook markers. DJ and Scan and fix skip them. Check for another edition in Books before moving a file.".into(),
        total, items, actions: vec![],
    })
}

/// MP3s whose MP3Gain (APE) tag says it holds more items than it does: the
/// tag reader gives up on them, so their tags can't be changed.
fn damaged_tags(lib: &Library) -> Option<Finding> {
    let files: Vec<(u32, String, i64, i64)> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT t.album_id, d.path || '/' || t.file, t.size, t.mtime FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE lower(t.file) LIKE '%.mp3'")?;
        st.query_map([], |r| Ok((r.get::<_, Option<u32>>(0)?.unwrap_or(0), r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }).unwrap_or_default();
    // Files are only read again when they change.
    let known: HashMap<String, (i64, i64, bool)> = crate::toplists::with(|c| {
        let mut st = c.prepare("SELECT path, size, mtime, ape_bad FROM file_checks")?;
        st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?.collect()
    }).unwrap_or_default();
    let mut fresh = Vec::new();
    let mut bad: Vec<(u32, PathBuf)> = Vec::new();
    for (al, path, size, mtime) in &files {
        let is_bad = match known.get(path) {
            Some((s, m, b)) if s == size && m == mtime => *b,
            _ => {
                let b = crate::library::tagedit::ape_miscounted(Path::new(path));
                fresh.push((path.clone(), *size, *mtime, b));
                b
            }
        };
        if is_bad {
            bad.push((*al, PathBuf::from(path)));
        }
    }
    if !fresh.is_empty() {
        crate::toplists::with(|c| {
            let tx = c.unchecked_transaction()?;
            {
                let mut st = tx.prepare("INSERT OR REPLACE INTO file_checks(path, size, mtime, ape_bad) VALUES(?1, ?2, ?3, ?4)")?;
                for (p, s, m, b) in &fresh {
                    st.execute(rusqlite::params![p, s, m, b])?;
                }
            }
            tx.commit()
        });
    }
    if bad.is_empty() {
        return None;
    }
    let mut per_album: HashMap<u32, usize> = HashMap::new();
    for (al, _) in &bad {
        *per_album.entry(*al).or_default() += 1;
    }
    let mut items: Vec<Item> = per_album.iter().map(|(al, n)| album_item(lib, *al, format!("{n} file{}", if *n == 1 { "" } else { "s" }))).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    Some(Finding {
        id: "damaged_tags".into(),
        severity: "problem".into(),
        title: format!("{} file{} with damaged tags", bad.len(), if bad.len() == 1 { "" } else { "s" }),
        explain: "These MP3s carry an extra tag (left by MP3Gain or an old tagger) that claims more entries than it holds, so their tags can't be changed: writing a genre or cover fails. Repairing corrects the count; nothing else in the file changes.".into(),
        total: bad.len(),
        items,
        actions: vec![Action { id: "repair_tags".into(), label: "Repair them".into(), confirm: Some(format!("Repair the tags in {} files?", bad.len())) }],
    })
}

fn missing_covers(lib: &Library) -> Option<Finding> {
    let missing = crate::artfetch::missing(lib);
    if missing.is_empty() {
        return None;
    }
    Some(Finding {
        id: "missing_covers".into(),
        severity: "tidy".into(),
        title: format!("{} album{} without a cover", missing.len(), if missing.len() == 1 { "" } else { "s" }),
        explain: "Trill can look these up (asking the cover providers in Plugins) and save each as cover.jpg in the album's folder, or you can choose one yourself.".into(),
        total: missing.len(),
        items: missing.iter().take(MAX_ITEMS).map(|(id, title, artist, kind, year)| Item {
            label: if title.is_empty() { "Untitled".into() } else { title.clone() },
            note: [artist.clone(), if *year > 0 { year.to_string() } else { String::new() }].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
            album_id: Some(*id),
            book: *kind == Kind::Audiobook,
            path: None,
        }).collect(),
        actions: vec![],
    })
}

fn missing_genres(lib: &Library) -> Option<Finding> {
    let without = crate::genres::albums_without_genres(lib);
    if without.is_empty() {
        return None;
    }
    let waiting = crate::genres::pending(lib).len();
    Some(Finding {
        id: "missing_genres".into(),
        severity: "tidy".into(),
        title: format!("{} album{} without a genre", without.len(), if without.len() == 1 { "" } else { "s" }),
        explain: if waiting > 0 {
            format!("{waiting} suggestion{} waiting for you to review. Genres help shuffles, radio and similar artists.", if waiting == 1 { " is" } else { "s are" })
        } else {
            "Trill can look these up and suggest genres for you to review. Genres help shuffles, radio and similar artists.".into()
        },
        total: without.len(),
        items: without.iter().take(MAX_ITEMS).map(|(id, _)| album_item(lib, *id, String::new())).collect(),
        actions: vec![],
    })
}

/// An indexed file, for spotting copies and unnumbered discs.
#[derive(Default)]
struct Song {
    path: PathBuf,
    title: String,
    duration_ms: i64,
    format: u8,
    bitrate: i64,
    size: i64,
    disc: i64,
    track: i64,
    book: bool,
}

fn album_songs(lib: &Library) -> HashMap<u32, Vec<Song>> {
    songs_for(lib, None)
}

fn songs_for(lib: &Library, album: Option<u32>) -> HashMap<u32, Vec<Song>> {
    let rows: Vec<(u32, Song)> = lib.db.read(|c| {
        let filter = if album.is_some() { "= ?1" } else { "IS NOT NULL" };
        let mut st = c.prepare(&format!("SELECT t.album_id, d.path, t.file, t.title, t.duration_ms, t.format, t.bitrate, t.size, t.disc, t.track_no, t.kind FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE t.album_id {filter}"))?;
        st.query_map(rusqlite::params_from_iter(album), |r| Ok((r.get(0)?, Song {
            path: Path::new(&r.get::<_, String>(1)?).join(r.get::<_, String>(2)?), title: r.get(3)?, duration_ms: r.get(4)?,
            format: r.get(5)?, bitrate: r.get(6)?, size: r.get(7)?, disc: r.get(8)?, track: r.get(9)?, book: r.get::<_, i64>(10)? != 0,
        })))?.collect()
    }).unwrap_or_default();
    let mut out: HashMap<u32, Vec<Song>> = HashMap::new();
    for (al, s) in rows {
        out.entry(al).or_default().push(s);
    }
    out
}

/// Letters and digits only, lowercased: "Watch The World" = "watch the world".
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != cb)).min(row[j] + 1).min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// Words that make a title a different recording, not a copy.
const VERSIONS: &[&str] = &["remix", "live", "edit", "version", "mix", "acoustic", "demo", "instrumental", "reprise", "extended", "radio", "dub", "unplugged", "session", "take", "mono", "stereo", "recording", "segue", "alternate", "outtake", "rehearsal"];

/// The same recording twice: the same disc and track number, nearly the
/// same title (a letter or two apart, or one with a "feat." the other lacks)
/// and within 3 seconds. Songs at different numbers are never copies: albums
/// have "Infinite Content" and "Infinite_Content", or takes #1 and #2.
fn same_song(a: &Song, b: &Song) -> bool {
    if a.track == 0 || a.track != b.track || a.disc != b.disc || (a.duration_ms - b.duration_ms).abs() > 3000 {
        return false;
    }
    let digits = |t: &str| t.chars().filter(char::is_ascii_digit).collect::<String>();
    if digits(&a.title) != digits(&b.title) {
        return false;
    }
    let (x, y) = (squash(&a.title), squash(&b.title));
    if x.is_empty() || y.is_empty() {
        return false;
    }
    if x == y {
        return true;
    }
    let (short, long) = if x.len() <= y.len() { (&x, &y) } else { (&y, &x) };
    if long.contains(short.as_str()) {
        let extra = long.replacen(short.as_str(), "", 1);
        return short.len() >= 4 && !VERSIONS.iter().any(|v| extra.contains(v));
    }
    let (xc, yc): (Vec<char>, Vec<char>) = (x.chars().collect(), y.chars().collect());
    edit_distance(&xc, &yc) * 10 <= xc.len().max(yc.len()).max(10)
}

/// Better copies first: lossless, then the higher bitrate, then a name
/// without "(1)" or "copy", then the bigger file.
fn copy_rank(s: &Song) -> (u8, i64, bool, i64) {
    use crate::library::Format;
    let f = Format::from_u8(s.format);
    let kind = if f.lossless() { 0 } else if matches!(f, Format::Mp3 | Format::Other) { 2 } else { 1 };
    let name = s.path.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    (kind, -s.bitrate, name.ends_with("(1)") || name.ends_with("(2)") || name.contains("copy"), -s.size)
}

/// For each album with the same song twice: the files to move away (keeping the best copy of each).
fn album_copies(songs: &HashMap<u32, Vec<Song>>) -> Vec<(u32, Vec<&Song>, Vec<&Song>)> {
    let mut out = Vec::new();
    for (al, list) in songs {
        if list.iter().any(|s| s.book) {
            continue;
        }
        let mut done = vec![false; list.len()];
        let (mut keep, mut away) = (Vec::new(), Vec::new());
        for i in 0..list.len() {
            if done[i] {
                continue;
            }
            let mut group = vec![i];
            for j in i + 1..list.len() {
                if !done[j] && same_song(&list[i], &list[j]) {
                    group.push(j);
                }
            }
            if group.len() < 2 {
                continue;
            }
            for &g in &group {
                done[g] = true;
            }
            group.sort_by_key(|&g| copy_rank(&list[g]));
            keep.push(&list[group[0]]);
            away.extend(group[1..].iter().map(|&g| &list[g]));
        }
        if !away.is_empty() {
            out.push((*al, keep, away));
        }
    }
    out
}

fn format_name(f: u8) -> &'static str {
    use crate::library::Format;
    match Format::from_u8(f) { Format::Flac => "FLAC", Format::Mp3 => "MP3", Format::Aac => "AAC", Format::Alac => "ALAC", Format::Vorbis => "Ogg",
        Format::Opus => "Opus", Format::Wav => "WAV", Format::Aiff => "AIFF", Format::Ape => "APE", Format::WavPack => "WavPack", _ => "other" }
}

fn copies(lib: &Library, songs: &HashMap<u32, Vec<Song>>) -> Option<Finding> {
    let found = album_copies(songs);
    if found.is_empty() {
        return None;
    }
    let files: usize = found.iter().map(|(_, _, away)| away.len()).sum();
    let mut items: Vec<Item> = found.iter().map(|(al, keep, away)| {
        let kept: HashSet<&str> = keep.iter().map(|s| format_name(s.format)).collect();
        let note = if kept.len() == 1 && away.iter().any(|s| s.format != keep[0].format) {
            format!("{} cop{}, keeping the {}", away.len(), if away.len() == 1 { "y" } else { "ies" }, kept.into_iter().next().unwrap_or_default())
        } else {
            format!("{} cop{}", away.len(), if away.len() == 1 { "y" } else { "ies" })
        };
        album_item(lib, *al, note)
    }).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    Some(Finding {
        id: "copies".into(),
        severity: "tidy".into(),
        title: format!("{} album{} with songs in twice", items.len(), if items.len() == 1 { "" } else { "s" }),
        explain: "The same recording is on these albums twice: nearly the same title and length, often an MP3 beside a FLAC. The best copy of each stays (lossless first, then the higher bitrate); the others, with their lyrics files, go to the removed-albums folder.".into(),
        total: items.len(),
        items: items.into_iter().take(MAX_ITEMS).collect(),
        actions: vec![Action { id: "move_copies".into(), label: "Move the copies away".into(),
            confirm: Some(format!("Move {files} copies from {} albums to the removed-albums folder?", found.len())) }],
    })
}

/// "(CD2)", "Disc 2", "Part 2" in a file name: that disc's number.
fn disc_in_name(name: &str) -> Option<u32> {
    let lower = name.to_lowercase();
    for word in ["cd", "disc", "disk", "part"] {
        let mut from = 0;
        while let Some(at) = lower[from..].find(word).map(|i| i + from) {
            from = at + word.len();
            let before_ok = at == 0 || !lower[..at].chars().next_back().is_some_and(char::is_alphanumeric);
            let rest = lower[from..].trim_start_matches([' ', '_', '-', '.']);
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if before_ok && !digits.is_empty() && !rest[digits.len()..].starts_with(|c: char| c.is_alphabetic()) {
                return digits.parse().ok().filter(|n| (1..100).contains(n));
            }
        }
    }
    None
}

/// Albums whose discs each start again at track 1 with no disc numbers, but
/// whose file names say which disc ("(CD2)", "Part 2"): (album, [(file, disc)]).
fn album_discs(songs: &HashMap<u32, Vec<Song>>) -> Vec<(u32, Vec<(PathBuf, u32)>)> {
    let mut out = Vec::new();
    for (al, list) in songs {
        let clash = {
            let mut seen = HashSet::new();
            list.iter().any(|s| s.track > 0 && !seen.insert((s.disc, s.track)))
        };
        if !clash || list.iter().any(|s| s.disc > 1) {
            continue;
        }
        let named: Vec<Option<u32>> = list.iter().map(|s| s.path.file_name().and_then(|n| disc_in_name(&n.to_string_lossy()))).collect();
        if named.iter().any(Option::is_none) || named.iter().collect::<HashSet<_>>().len() < 2 {
            continue;
        }
        let mut seen = HashSet::new();
        if list.iter().zip(&named).any(|(s, d)| s.track > 0 && !seen.insert((*d, s.track))) {
            continue;
        }
        out.push((*al, list.iter().zip(named).map(|(s, d)| (s.path.clone(), d.unwrap_or(1))).collect()));
    }
    out
}

/// The disc a song should have, when its album's discs aren't numbered but
/// the file names say which is which. Blocking.
pub(crate) fn disc_hint(lib: &Library, track: u32, path: &Path) -> Option<u32> {
    let album: u32 = lib.db.read(|c| c.query_row("SELECT album_id FROM tracks WHERE id = ?1 AND album_id IS NOT NULL", [track], |r| r.get(0))).ok()?;
    album_discs(&songs_for(lib, Some(album))).into_iter().flat_map(|(_, files)| files).find(|(p, _)| p == path).map(|(_, d)| d)
}

fn unnumbered_discs(lib: &Library, songs: &HashMap<u32, Vec<Song>>) -> Option<Finding> {
    let found = album_discs(songs);
    if found.is_empty() {
        return None;
    }
    let files: usize = found.iter().map(|(_, f)| f.len()).sum();
    let mut items: Vec<Item> = found.iter().map(|(al, f)| {
        let discs = f.iter().map(|(_, d)| *d).collect::<HashSet<_>>().len();
        album_item(lib, *al, format!("{discs} discs, named in the file names"))
    }).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    Some(Finding {
        id: "unnumbered_discs".into(),
        severity: "tidy".into(),
        title: format!("{} album{} with discs that aren't numbered", items.len(), if items.len() == 1 { "" } else { "s" }),
        explain: "Each disc starts again at track 1, so the songs play out of order, but the file names say which disc each is on (\"CD2\", \"Part 2\"). Numbering the discs writes that into each file's disc number tag.".into(),
        total: items.len(),
        items: items.into_iter().take(MAX_ITEMS).collect(),
        actions: vec![Action { id: "number_discs".into(), label: "Number the discs".into(),
            confirm: Some(format!("Write disc numbers into {files} files on {} albums?", found.len())) }],
    })
}

/// Albums where two songs claim the same disc and track number (often two
/// discs without disc numbers), or some songs have no number.
fn track_numbers(lib: &Library, handled: &HashSet<u32>) -> Option<Finding> {
    let rows: Vec<(u32, String)> = lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT album_id, CASE WHEN COUNT(*) = 1 THEN 'two songs are track ' || MAX(track_no) ELSE COUNT(*) || ' track numbers are used twice' END FROM (
                 SELECT album_id, disc, track_no FROM tracks WHERE album_id IS NOT NULL AND track_no > 0 GROUP BY album_id, disc, track_no HAVING COUNT(*) > 1)
             GROUP BY album_id
             UNION ALL
             SELECT album_id, COUNT(*) || ' songs have no track number' FROM tracks t WHERE album_id IS NOT NULL AND track_no = 0
                 AND EXISTS(SELECT 1 FROM tracks u WHERE u.album_id = t.album_id AND u.track_no > 0) GROUP BY album_id",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }).unwrap_or_default();
    if rows.is_empty() {
        return None;
    }
    let mut notes: HashMap<u32, Vec<String>> = HashMap::new();
    for (al, note) in rows.into_iter().filter(|(al, _)| !handled.contains(al)) {
        notes.entry(al).or_default().push(note);
    }
    if notes.is_empty() {
        return None;
    }
    let mut items: Vec<Item> = notes.into_iter().map(|(al, n)| album_item(lib, al, n.join("; "))).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    Some(Finding {
        id: "track_numbers".into(),
        severity: "tidy".into(),
        title: format!("{} album{} with muddled track numbers", items.len(), if items.len() == 1 { "" } else { "s" }),
        explain: "Songs play in the wrong order on these, and it needs a person to sort out: different songs share a number, or songs have none. Fix them in the album editor. (Copies of the same song and unnumbered discs are listed separately, with a fix.)".into(),
        total: items.len(),
        items: items.into_iter().take(MAX_ITEMS).collect(),
        actions: vec![],
    })
}

fn books_without_year(lib: &Library) -> Option<Finding> {
    let ids: Vec<u32> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT id FROM albums WHERE kind = 1 AND tracks > 0 AND year = 0 ORDER BY sort")?;
        st.query_map([], |r| r.get(0))?.collect()
    }).unwrap_or_default();
    if ids.is_empty() {
        return None;
    }
    Some(Finding {
        id: "books_without_year".into(),
        severity: "info".into(),
        title: format!("{} audiobook{} without a year", ids.len(), if ids.len() == 1 { "" } else { "s" }),
        explain: "Books are sorted by year within a series, so a missing year can put them out of order. Add it in the book's editor.".into(),
        total: ids.len(),
        items: ids.iter().take(MAX_ITEMS).map(|id| album_item(lib, *id, String::new())).collect(),
        actions: vec![],
    })
}

/// Set when the folders may have changed in ways the Medic's walk would
/// see (any scan, which Trill's own tag writes don't start).
static FOLDERS_CHANGED: AtomicBool = AtomicBool::new(true);
static LAST_WALK: Mutex<Option<(std::time::Instant, Vec<(PathBuf, Kind)>, Walk)>> = Mutex::new(None);

/// The folders may have changed: walk them again next check.
pub fn folders_changed() {
    FOLDERS_CHANGED.store(true, Ordering::SeqCst);
}

/// The walk of the library folders, reused when nothing but Trill's own tag
/// writes happened since (they can't empty a folder or orphan a lyrics
/// file), and done afresh at least once a day.
fn folders(roots: &[(PathBuf, Kind)]) -> Walk {
    let mut last = LAST_WALK.lock();
    let changed = FOLDERS_CHANGED.swap(false, Ordering::SeqCst);
    if let Some((at, previous_roots, w)) = last.as_ref()
        && previous_roots == roots
        && !changed
        && at.elapsed().as_secs() < 86400
    {
        return w.clone();
    }
    let w = walk(roots, &skip_dirs(roots));
    *last = Some((std::time::Instant::now(), roots.to_vec(), w.clone()));
    w
}

#[derive(Clone, Default)]
struct Walk {
    /// Folders with nothing in them.
    empty: Vec<PathBuf>,
    /// `.lrc` files with no song of the same name beside them.
    orphans: Vec<PathBuf>,
}

fn walk(roots: &[(PathBuf, Kind)], skip: &[PathBuf]) -> Walk {
    let mut out = Walk { empty: Vec::new(), orphans: Vec::new() };
    let mut queue: Vec<PathBuf> = roots.iter().map(|(r, _)| r.clone()).collect();
    let tops: HashSet<PathBuf> = queue.iter().cloned().collect();
    let mut seen = HashSet::new();
    while let Some(dir) = queue.pop() {
        if !seen.insert(dir.clone()) || skip.iter().any(|s| dir.starts_with(s)) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut any = false;
        let mut stems = HashSet::new();
        let mut lyrics = Vec::new();
        for e in rd.flatten() {
            any = true;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.starts_with("@eaDir") {
                continue;
            }
            let path = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                queue.push(path);
            } else if ft.is_file() {
                let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                if ext == "lrc" {
                    lyrics.push((stem, path));
                } else if AUDIO.contains(&ext.as_str()) {
                    stems.insert(stem);
                }
            }
        }
        if !any && !tops.contains(&dir) {
            out.empty.push(dir.clone());
        }
        out.orphans.extend(lyrics.into_iter().filter(|(s, _)| !stems.contains(s)).map(|(_, p)| p));
    }
    out.empty.sort();
    out.orphans.sort();
    out
}

fn path_item(path: &Path, roots: &[(PathBuf, Kind)], note: String) -> Item {
    let shown = roots.iter().find_map(|(r, _)| path.strip_prefix(r).ok()).unwrap_or(path);
    Item { label: shown.display().to_string(), note, path: Some(path.display().to_string()), ..Default::default() }
}

/// Desktop bins (`.Trash-1000`) inside a library folder.
fn bins(roots: &[(PathBuf, Kind)]) -> Option<Finding> {
    let mut found = Vec::new();
    for (root, _) in roots {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if (name.starts_with(".Trash") || name == "$RECYCLE.BIN" || name == ".Trashes") && e.path().is_dir() {
                found.push(e.path());
            }
        }
    }
    if found.is_empty() {
        return None;
    }
    let items: Vec<Item> = found.iter().map(|p| {
        let (n, bytes) = size(p);
        Item { note: format!("{n} files, {}", human(bytes)), ..path_item(p, roots, String::new()) }
    }).collect();
    Some(Finding {
        id: "bins".into(),
        severity: "tidy".into(),
        title: format!("{} bin{} inside the library", found.len(), if found.len() == 1 { "" } else { "s" }),
        explain: "A file manager's bin is holding deleted files inside the library folder, using space. Moving it to the removed-albums folder leaves emptying it to you.".into(),
        total: found.len(),
        items,
        actions: vec![Action { id: "move_bins".into(), label: "Move to removed albums".into(), confirm: Some("Move the bins to the removed-albums folder?".into()) }],
    })
}

fn size(dir: &Path) -> (usize, u64) {
    let (mut n, mut bytes) = (0, 0);
    let mut queue = vec![dir.to_path_buf()];
    while let Some(d) = queue.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                queue.push(e.path());
            } else {
                n += 1;
                bytes += md.len();
            }
        }
    }
    (n, bytes)
}

fn human(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1.0 { format!("{gb:.1} GB") } else { format!("{:.0} MB", bytes as f64 / 1e6) }
}

fn empty_folders(walk: &Walk) -> Option<Finding> {
    if walk.empty.is_empty() {
        return None;
    }
    Some(Finding {
        id: "empty_folders".into(),
        severity: "tidy".into(),
        title: format!("{} empty folder{}", walk.empty.len(), if walk.empty.len() == 1 { "" } else { "s" }),
        explain: "Left behind after albums were moved or removed. Removing them changes nothing else.".into(),
        total: walk.empty.len(),
        items: walk.empty.iter().take(MAX_ITEMS).map(|p| Item { label: p.display().to_string(), path: Some(p.display().to_string()), ..Default::default() }).collect(),
        actions: vec![Action { id: "remove_empty".into(), label: "Remove them".into(), confirm: None }],
    })
}

fn orphan_lyrics(walk: &Walk) -> Option<Finding> {
    if walk.orphans.is_empty() {
        return None;
    }
    Some(Finding {
        id: "orphan_lyrics".into(),
        severity: "tidy".into(),
        title: format!("{} lyrics file{} without a song", walk.orphans.len(), if walk.orphans.len() == 1 { "" } else { "s" }),
        explain: "These .lrc files have no song of the same name beside them, usually because the song was renamed or removed. They're moved to the removed-albums folder, not deleted.".into(),
        total: walk.orphans.len(),
        items: walk.orphans.iter().take(MAX_ITEMS).map(|p| Item { label: p.display().to_string(), path: Some(p.display().to_string()), ..Default::default() }).collect(),
        actions: vec![Action { id: "move_orphans".into(), label: "Move them away".into(), confirm: None }],
    })
}

/// How full a disk is, when it's at least 95% full.
fn full(total: u64, free: u64) -> Option<f64> {
    if total == 0 {
        return None;
    }
    let used = 100.0 * (1.0 - free as f64 / total as f64);
    (used >= 95.0).then_some(used)
}

fn disk(roots: &[(PathBuf, Kind)]) -> Option<Finding> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for (root, _) in roots {
        let Some((total, free, dev)) = statvfs(root) else { continue };
        if !seen.insert(dev) || total == 0 {
            continue;
        }
        if let Some(used) = full(total, free) {
            items.push(Item { label: root.display().to_string(), note: format!("{used:.0}% full, {} free of {}", human(free), human(total)), path: Some(root.display().to_string()), ..Default::default() });
        }
    }
    if items.is_empty() {
        return None;
    }
    Some(Finding {
        id: "disk".into(),
        severity: "problem".into(),
        title: "The library's disk is nearly full".into(),
        explain: "Imports, covers and lyrics need room, and a full disk can corrupt files being written. Emptying the removed-albums folder and old import originals (.trill-imported in the import folders) frees space.".into(),
        total: items.len(),
        items,
        actions: vec![],
    })
}

fn statvfs(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let frag = s.f_frsize as u64;
    Some((s.f_blocks as u64 * frag, s.f_bavail as u64 * frag, s.f_fsid as u64))
}

fn imports(server: &Server) -> Option<Finding> {
    let status = server.intake.status(server.cfg.library.intake);
    let waiting: Vec<&serde_json::Value> = status["entries"].as_array().into_iter().flatten().filter(|e| e["status"] == "review").collect();
    if waiting.is_empty() {
        return None;
    }
    Some(Finding {
        id: "imports".into(),
        severity: "info".into(),
        title: format!("{} import{} waiting for you", waiting.len(), if waiting.len() == 1 { "" } else { "s" }),
        explain: "Trill couldn't be sure what these are. Review each one in Settings → Library → Issues.".into(),
        total: waiting.len(),
        items: waiting.iter().take(MAX_ITEMS).map(|e| Item { label: e["path"].as_str().unwrap_or_default().rsplit('/').next().unwrap_or_default().to_string(), ..Default::default() }).collect(),
        actions: vec![],
    })
}

// ------------------------------------------------------------------ fixes

/// What a fix applies to: everything the finding lists, or one of its items.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    All,
    /// An item that names an album or book.
    Album(u32),
    /// An item that names a file or folder.
    Path(PathBuf),
}

impl Target {
    fn album(&self, id: u32) -> bool {
        matches!(self, Target::All) || *self == Target::Album(id)
    }

    fn path(&self, p: &Path) -> bool {
        match self {
            Target::All => true,
            Target::Path(t) => t == p,
            Target::Album(_) => false,
        }
    }
}

/// Carry out a finding's fix, for all of it or for one item. Returns a
/// sentence saying what was done. A single item is only ever one the Medic
/// found: anything else matches nothing.
pub fn fix_for(server: &Server, action: &str, target: &Target) -> Result<String, String> {
    let result = fix_inner(server, action, target)?;
    if *target != Target::All && result.starts_with("Nothing:") {
        return Err("That's already been dealt with. Check again to refresh the list.".into());
    }
    Ok(if result == "Nothing:" { "Nothing to do".into() } else { result })
}

fn fix_inner(server: &Server, action: &str, target: &Target) -> Result<String, String> {
    let roots = roots(server);
    match action {
        "repair_tags" => {
            let mut files: Vec<PathBuf> = crate::toplists::with(|c| {
                let mut st = c.prepare("SELECT path FROM file_checks WHERE ape_bad = 1")?;
                st.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?.collect()
            }).unwrap_or_default();
            if let Target::Album(id) = target {
                let songs = album_songs(&server.lib);
                let mine: HashSet<&Path> = songs.get(id).into_iter().flatten().map(|s| s.path.as_path()).collect();
                files.retain(|p| mine.contains(p.as_path()));
            } else if *target != Target::All {
                files.clear();
            }
            if files.is_empty() {
                return Ok("Nothing:".into());
            }
            let (mut fixed, mut failed) = (0, 0);
            for p in files.iter().filter(|p| crate::library::tagedit::ape_miscounted(p)) {
                let _writing = crate::library::tagqueue::writing();
                match crate::library::tagedit::repair_ape_count(p) {
                    Ok(true) => fixed += 1,
                    _ => failed += 1,
                }
            }
            Ok(if failed > 0 { format!("Repaired {fixed} files; {failed} couldn't be changed") } else { format!("Repaired {fixed} files") })
        }
        "remove_empty" => {
            let w = walk(&roots, &skip_dirs(&roots));
            // Deepest first, so a folder emptied by removing its children goes too.
            let mut n = 0;
            for d in w.empty.iter().rev().filter(|d| target.path(d)) {
                if std::fs::remove_dir(d).is_ok() {
                    n += 1;
                }
            }
            Ok(if n == 0 { "Nothing:".into() } else if n == 1 { "Removed the empty folder".into() } else { format!("Removed {n} empty folders") })
        }
        "move_orphans" => {
            let w = walk(&roots, &skip_dirs(&roots));
            let found: Vec<PathBuf> = w.orphans.into_iter().filter(|p| target.path(p)).collect();
            if found.is_empty() {
                return Ok("Nothing:".into());
            }
            let n = move_away(server, &roots, &found, "lyrics without songs")?;
            Ok(format!("Moved {n} lyrics files to the removed-albums folder"))
        }
        "move_bins" => {
            let found: Vec<PathBuf> = bins(&roots).map(|f| f.items.iter().filter_map(|i| i.path.clone().map(PathBuf::from)).filter(|p| target.path(p)).collect()).unwrap_or_default();
            if found.is_empty() {
                return Ok("Nothing:".into());
            }
            let n = move_away(server, &roots, &found, "bins")?;
            Ok(format!("Moved {n} bins to the removed-albums folder"))
        }
        "move_copies" => {
            let songs = album_songs(&server.lib);
            let mut paths: Vec<PathBuf> = Vec::new();
            for (_, _, away) in album_copies(&songs).into_iter().filter(|(al, _, _)| target.album(*al)) {
                for s in away {
                    // Its lyrics go with it.
                    for ext in ["lrc", "txt"] {
                        let side = s.path.with_extension(ext);
                        if side.exists() && !songs.values().flatten().any(|o| o.path != s.path && o.path.with_extension(ext) == side) {
                            paths.push(side);
                        }
                    }
                    paths.push(s.path.clone());
                }
            }
            let songs_moved = paths.iter().filter(|p| !matches!(p.extension().and_then(|e| e.to_str()), Some("lrc" | "txt"))).count();
            if songs_moved == 0 {
                return Ok("Nothing:".into());
            }
            move_away(server, &roots, &paths, "copies")?;
            Ok(format!("Moved {songs_moved} copies to the removed-albums folder"))
        }
        "number_discs" => {
            let songs = album_songs(&server.lib);
            let (mut written, mut failed) = (0, 0);
            let mut paths = Vec::new();
            let found: Vec<_> = album_discs(&songs).into_iter().filter(|(al, _)| target.album(*al)).collect();
            if found.is_empty() {
                return Ok("Nothing:".into());
            }
            for (_, files) in found {
                for (path, disc) in files {
                    let change = crate::library::tagedit::TagChanges { disc: Some(disc), ..Default::default() };
                    match crate::library::tagqueue::write_now(&server.lib, &path, &change) {
                        Ok(true) => {
                            written += 1;
                            paths.push(path);
                        }
                        Ok(false) => written += 1,
                        Err(_) => failed += 1,
                    }
                }
            }
            server.refresh_files(&paths);
            Ok(if failed > 0 { format!("Numbered the discs in {written} files; {failed} couldn't be changed") } else { format!("Numbered the discs in {written} files") })
        }
        _ => Err("Unknown fix".into()),
    }
}

/// Move paths into a dated folder in the removed-albums folder, keeping
/// where they were under the library folder.
fn move_away(server: &Server, roots: &[(PathBuf, Kind)], paths: &[PathBuf], what: &str) -> Result<usize, String> {
    let base = server.cfg.library.deleted_albums_dir.clone().unwrap_or_else(|| server.cfg.data_dir.join("removed-albums"))
        .join(format!("{} medic {what}", chrono::Local::now().format("%Y-%m-%d %H%M")));
    crate::library::tagqueue::settle(&server.lib, paths);
    let mut n = 0;
    for p in paths {
        let Some((root, _)) = roots.iter().find(|(r, _)| p.starts_with(r)) else { continue };
        let rel = p.strip_prefix(root).unwrap_or(p);
        let to = base.join(root.file_name().unwrap_or_default()).join(rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::rename(p, &to).map_err(|e| format!("couldn't move {}: {e}", p.display()))?;
        let _ = crate::library::tagqueue::forget(&server.lib, &[p.to_string_lossy().into_owned()]);
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tiny FLAC that claims `secs` of 44.1 kHz stereo audio.
    fn flac(path: &Path, secs: u64) {
        let mut b = b"fLaC".to_vec();
        b.extend_from_slice(&[0x00, 0, 0, 34]);
        let mut info = [0u8; 34];
        info[0..2].copy_from_slice(&4096u16.to_be_bytes());
        info[2..4].copy_from_slice(&4096u16.to_be_bytes());
        let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | (secs * 44100);
        info[10..18].copy_from_slice(&packed.to_be_bytes());
        b.extend_from_slice(&info);
        b.extend_from_slice(&[0x81, 0, 0, 16]);
        b.extend_from_slice(&[0u8; 16]);
        b.extend_from_slice(&[0xFF, 0xF8, 1, 2, 3, 4, 5, 6, 7, 8]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b).unwrap();
    }

    pub(crate) fn tagged(path: &Path, secs: u64, title: &str, album: &str, track: u32, disc: Option<u32>, genre: bool, year: bool) {
        flac(path, secs);
        let change = crate::library::tagedit::TagChanges {
            title: Some(title.into()), artist: Some("Fixture Band".into()), album: (!album.is_empty()).then(|| album.into()),
            album_artist: Some("Fixture Band".into()), track: Some(track), disc,
            genre: genre.then(|| "Rock".into()), year: year.then(|| "1999".into()), ..Default::default()
        };
        crate::library::tagedit::write_tags(path, &change).unwrap();
    }

    /// One MPEG-1 Layer III frame and an APE tag that claims two items but
    /// holds one: the MP3Gain damage the Medic looks for.
    fn damaged_mp3(path: &Path) {
        let mut b = vec![0xFF, 0xFB, 0x90, 0x00];
        b.resize(417 * 4, 0);
        for i in 1..4 {
            b[417 * i..417 * i + 4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        }
        let mut body = Vec::new();
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(b"Title\0x");
        let mut foot = b"APETAGEX".to_vec();
        foot.extend_from_slice(&2000u32.to_le_bytes());
        foot.extend_from_slice(&((body.len() + 32) as u32).to_le_bytes());
        foot.extend_from_slice(&2u32.to_le_bytes());
        foot.extend_from_slice(&0u32.to_le_bytes());
        foot.extend_from_slice(&[0u8; 8]);
        b.extend_from_slice(&body);
        b.extend_from_slice(&foot);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b).unwrap();
    }

    /// One library with one example of every check, looked over once: each
    /// kind is found, and switching its check off leaves it out.
    #[test]
    fn one_check_finds_every_kind_and_each_switch_turns_one_off() {
        let dir = std::env::temp_dir().join(format!("trill-medic-checks-{}", crate::security::random_hex(8)));
        let (music, books) = (dir.join("music"), dir.join("books"));
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = dir.join("data");
        cfg.library.music_dirs = vec![music.clone()];
        cfg.library.audiobook_dirs = vec![books.clone()];
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        let (server, _rx) = Server::new(cfg);
        // A clean album: tagged, numbered, a genre and a year.
        tagged(&music.join("Good/01 One.flac"), 200, "One", "Good", 1, Some(1), true, true);
        tagged(&music.join("Good/02 Two.flac"), 210, "Two", "Good", 2, Some(1), true, true);
        // misplaced_book: an hour-long "audiobook" in Music.
        tagged(&music.join("Long/My Audiobook Part.flac"), 4000, "My Audiobook Part", "Long", 1, Some(1), true, true);
        // missing_genres: no genre.
        tagged(&music.join("Plain/01 Plain.flac"), 200, "Plain", "Plain", 1, Some(1), false, true);
        // unknown_release: no album tag.
        tagged(&music.join("Loose/01 Loose.flac"), 200, "Loose", "", 1, Some(1), true, true);
        // copies: the same song twice on one album.
        tagged(&music.join("Twice/01 Same Song.flac"), 230, "Same Song", "Twice", 1, Some(1), true, true);
        tagged(&music.join("Twice/01 Same Song (1).flac"), 230, "Same Song", "Twice", 1, Some(1), true, true);
        // unnumbered_discs: each disc starts at 1, the names say which.
        tagged(&music.join("Discs/CD1 01 Alpha.flac"), 200, "Alpha", "Discs", 1, None, true, true);
        tagged(&music.join("Discs/CD2 01 Beta.flac"), 250, "Beta", "Discs", 1, None, true, true);
        // track_numbers: two different songs both track 3.
        tagged(&music.join("Clash/03 First.flac"), 180, "First", "Clash", 3, Some(1), true, true);
        tagged(&music.join("Clash/03 Second.flac"), 300, "Second", "Clash", 3, Some(1), true, true);
        // books_without_year.
        tagged(&books.join("Author/A Book/01 Chapter.flac"), 600, "Chapter", "A Book", 1, Some(1), true, false);
        // damaged_tags: an MP3 whose APE tag miscounts its items.
        damaged_mp3(&music.join("Damaged/01 Damaged.mp3"));
        // bins, empty_folders, orphan_lyrics.
        std::fs::create_dir_all(music.join(".Trash-1000/files")).unwrap();
        std::fs::write(music.join(".Trash-1000/files/old.mp3"), b"x").unwrap();
        std::fs::create_dir_all(music.join("Empty")).unwrap();
        std::fs::write(music.join("Good/03 Gone.lrc"), b"[00:01.00]la").unwrap();
        let roots = vec![(music.clone(), Kind::Music), (books.clone(), Kind::Audiobook)];
        crate::library::scan::scan(&server.lib, &roots, &[], true, false, &Default::default());
        folders_changed();
        let ids = |r: &Report| r.findings.iter().map(|f| f.id.clone()).collect::<HashSet<_>>();
        let all = ids(&run(&server));
        let kinds = ["misplaced_book", "damaged_tags", "missing_covers", "missing_genres", "unknown_release", "copies",
            "unnumbered_discs", "track_numbers", "books_without_year", "bins", "empty_folders", "orphan_lyrics"];
        let missing: Vec<_> = kinds.iter().filter(|k| !all.contains(**k)).collect();
        assert!(missing.is_empty(), "not found: {missing:?} (found {all:?})");
        for kind in kinds {
            let mut p = jobs::policy(&server);
            let mut checks = serde_json::to_value(&p.checks).unwrap();
            checks[kind] = serde_json::Value::Bool(false);
            p.checks = serde_json::from_value(checks).unwrap();
            jobs::configure(&server, &p).unwrap();
            folders_changed();
            let found = ids(&run(&server));
            assert!(!found.contains(kind), "{kind} still found with its check off");
            assert!(found.len() >= all.len() - 2, "turning off {kind} hid more than it should: {found:?}");
            p.checks = jobs::Checks::default();
            jobs::configure(&server, &p).unwrap();
        }
        // Jobs for songs whose files are gone are forgotten; the rest stay.
        let real = server.lib.db.read(|c| c.query_row("SELECT t.id, d.path || '/' || t.file FROM tracks t JOIN dirs d ON d.id = t.dir_id LIMIT 1", [], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))).unwrap();
        server.lib.db.write(|c| {
            c.execute("INSERT INTO medic_work(id,path,size,ns,status) VALUES(?1,?2,1,1,'review')", rusqlite::params![real.0, real.1])?;
            c.execute("INSERT INTO medic_work(id,path,size,ns,status) VALUES(999999,'/nowhere/gone.flac',1,1,'review')", [])?;
            c.execute("INSERT INTO medic_work(id,path,size,ns,status) VALUES(999998,?1,1,1,'failed')", [music.join("Good/missing.flac").to_string_lossy()])
        }).unwrap();
        assert_eq!(jobs::sweep(&server).unwrap(), 2);
        let left: Vec<u32> = server.lib.db.read(|c| c.prepare("SELECT id FROM medic_work")?.query_map([], |r| r.get(0))?.collect()).unwrap();
        assert_eq!(left, vec![real.0]);
        // The old single switch, off, turns every check off.
        server.lib.db.set_setting("medic.policy", Some(r#"{"library":false}"#));
        assert!(run(&server).findings.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn import_permission_only_applies_to_new_music() {
        let dir = std::env::temp_dir().join(format!("trill-new-music-{}", crate::security::random_hex(8)));
        let music = dir.join("music");
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = dir.join("data");
        cfg.library.music_dirs = vec![music.clone()];
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        let (s, _rx) = Server::new(cfg);
        let roots = [(music.clone(), Kind::Music)];
        let scan = || crate::library::scan::scan(&s.lib, &roots, &[], true, false, &Default::default());
        let jobs = || s.lib.db.read(|db| {
            db.prepare("SELECT path, status FROM medic_work ORDER BY id")?
                .query_map([], |row| Ok((row.get::<_, String>(0)?,row.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()
        }).unwrap();
        let mut opt = jobs::Policy { incoming: true, ..Default::default() };
        jobs::configure(&s, &opt).unwrap();
        let old = music.join("Old/01 One.flac");
        tagged(&old, 200, "One", "Old", 0, None, true, true);
        scan();
        assert!(jobs().is_empty(), "first inventory");
        let new = music.join("New/03 Three.flac");
        tagged(&new, 200, "Three", "New", 0, None, true, true);
        tagged(&music.join("Staged/02 Two.flac"), 200, "Two", "Staged", 2, None, true, true);
        std::fs::write(music.join("Staged/.trill-import.json"), "{}").unwrap();
        tagged(&music.join("Book/My Audiobook.flac"), 4000, "My Audiobook", "Book", 1, None, true, true);
        scan();
        assert_eq!(jobs(),vec![(new.display().to_string(),"pending".into())]);
        jobs::run(s.clone()).await.unwrap();
        assert_eq!(jobs()[0].1,"done");
        assert_eq!(crate::library::scan::read_file(&new,new.metadata().unwrap().len(),0).track_no,3);
        scan();
        assert_eq!(jobs().len(),1);
        assert_eq!(jobs()[0].1,"done");
        opt.incoming = false;
        jobs::configure(&s, &opt).unwrap();
        tagged(&music.join("Other/04 Four.flac"), 200, "Four", "Other", 0, None, true, true);
        scan();
        assert_eq!(jobs().len(),1);
        let id=s.lib.find_track_by_path(&old).unwrap();
        jobs::command(&s,serde_json::json!({"action":"scan","id":id})).await.unwrap();
        jobs::run(s.clone()).await.unwrap();
        assert!(jobs().iter().any(|(path,state)|path==old.to_str().unwrap() && state=="review"));
        assert_eq!(crate::library::scan::read_file(&old,old.metadata().unwrap().len(),0).track_no,0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn full_disk_threshold() {
        assert_eq!(full(100, 4).map(|u| u.round()), Some(96.0));
        assert_eq!(full(100, 6), None);
        assert_eq!(full(0, 0), None);
    }

    #[test]
    fn a_target_picks_one_item() {
        let p = PathBuf::from("/m/a/Thumbs.db");
        assert!(Target::All.album(3) && Target::All.path(&p));
        assert!(Target::Album(3).album(3) && !Target::Album(3).album(4) && !Target::Album(3).path(&p));
        assert!(Target::Path(p.clone()).path(&p) && !Target::Path(p.clone()).path(Path::new("/m/b")) && !Target::Path(p).album(3));
    }

    fn song(title: &str, secs: i64) -> Song {
        Song { path: PathBuf::from(format!("/x/{title}.mp3")), title: title.into(), duration_ms: secs * 1000, format: 1, bitrate: 320, size: 1, track: 1, ..Default::default() }
    }

    #[test]
    fn copies_and_not() {
        assert!(same_song(&song("Watch The World", 232), &song("Watch the World", 232)));
        assert!(same_song(&song("Feel So Good", 320), &song("Feels So Good", 320)));
        assert!(same_song(&song("Hey Baby (feat. Bounty Killer)", 206), &song("Hey Baby", 206)));
        assert!(same_song(&song("Hangin' 'Round", 214), &song("Hangin' Around", 217)));
        assert!(!same_song(&song("Boom Boom Pow", 307), &song("Where Ya Wanna Go", 308)));
        assert!(!same_song(&song("Yoshimi Battles The Pink Robots Pt. 1", 285), &song("Yoshimi Battles the Pink Robots", 276)));
        assert!(!same_song(&song("Song", 200), &song("Song (Live)", 201)));
        assert!(!same_song(&song("Nebraska #1", 75), &song("Nebraska #2", 73)));
        assert!(!same_song(&song("Sell Me a Coat", 183), &song("Sell Me a Coat (mono)", 182)));
        let mut later = song("Infinite_Content", 99);
        later.track = 2;
        assert!(!same_song(&song("Infinite Content", 101), &later));
    }

    #[test]
    fn discs_in_names() {
        assert_eq!(disc_in_name("Danny the Champion of the World (CD2) - 01 .mp3"), Some(2));
        assert_eq!(disc_in_name("(Roald Dahl) George's Marvellous Medicine (Part 2) - 01.mp3"), Some(2));
        assert_eq!(disc_in_name("1-06 Homebound Train.mp3"), None);
        assert_eq!(disc_in_name("Discotheque.mp3"), None);
        assert_eq!(disc_in_name("Madame Rosette part1 - 06.mp3"), Some(1));
    }
}
