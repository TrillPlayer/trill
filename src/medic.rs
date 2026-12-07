//! The Medic: looks over the library and its files, and reports what needs
//! attention, each with a plain explanation and a fix. Checks run in the
//! background after the library changes (and at least daily) and on demand;
//! the last report is kept in `metadata.db` so it shows straight away.
//!
//! Tags are the truth: fixes change the files on disk. Anything removed is
//! moved to the removed-albums folder, never deleted outright.

use crate::library::{Kind, Library};
use crate::server::Server;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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

/// Look the library over now (unless already doing so).
pub fn check(server: Arc<Server>) -> bool {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    tokio::task::spawn_blocking(move || {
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
        RUNNING.store(false, Ordering::SeqCst);
    });
    true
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
    let mut add = |name: &str, finding: Option<Finding>| match finding {
        Some(f) => report.findings.push(f),
        None => report.passed.push(name.to_string()),
    };
    let (damaged, files) = damaged_tags(lib);
    add("Tags read cleanly", damaged);
    add("Every album has a cover", missing_covers(lib));
    add("Every album has a genre", missing_genres(lib));
    add("Track numbers are in order", track_numbers(lib));
    add("Every audiobook has a year", books_without_year(lib));
    let roots = roots(server);
    let walk = walk(&roots, &skip_dirs(&roots));
    add("No bins inside the library", bins(&roots));
    add("No empty folders", empty_folders(&walk));
    add("No lyrics files without songs", orphan_lyrics(&walk));
    add("Room on the disk", disk(&roots));
    add("No imports waiting", imports(server));
    report.files = files;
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

/// MP3s whose MP3Gain (APE) tag says it holds more items than it does: the
/// tag reader gives up on them, so their tags can't be changed.
fn damaged_tags(lib: &Library) -> (Option<Finding>, usize) {
    let files: Vec<(u32, String, i64, i64)> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT t.album_id, d.path || '/' || t.file, t.size, t.mtime FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE lower(t.file) LIKE '%.mp3'")?;
        st.query_map([], |r| Ok((r.get::<_, Option<u32>>(0)?.unwrap_or(0), r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }).unwrap_or_default();
    let count = files.len();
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
        return (None, count);
    }
    let mut per_album: HashMap<u32, usize> = HashMap::new();
    for (al, _) in &bad {
        *per_album.entry(*al).or_default() += 1;
    }
    let mut items: Vec<Item> = per_album.iter().map(|(al, n)| album_item(lib, *al, format!("{n} file{}", if *n == 1 { "" } else { "s" }))).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    (Some(Finding {
        id: "damaged_tags".into(),
        severity: "problem".into(),
        title: format!("{} file{} with damaged tags", bad.len(), if bad.len() == 1 { "" } else { "s" }),
        explain: "These MP3s carry an extra tag (left by MP3Gain or an old tagger) that claims more entries than it holds, so their tags can't be changed: writing a genre or cover fails. Repairing corrects the count; nothing else in the file changes.".into(),
        total: bad.len(),
        items,
        actions: vec![Action { id: "repair_tags".into(), label: "Repair them".into(), confirm: Some(format!("Repair the tags in {} files?", bad.len())) }],
    }), count)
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

/// Albums where two songs claim the same disc and track number (often two
/// discs without disc numbers), or some songs have no number.
fn track_numbers(lib: &Library) -> Option<Finding> {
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
    for (al, note) in rows {
        notes.entry(al).or_default().push(note);
    }
    let mut items: Vec<Item> = notes.into_iter().map(|(al, n)| album_item(lib, al, n.join("; "))).collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    Some(Finding {
        id: "track_numbers".into(),
        severity: "tidy".into(),
        title: format!("{} album{} with muddled track numbers", items.len(), if items.len() == 1 { "" } else { "s" }),
        explain: "Songs play in the wrong order on these. Usually it's either a two-disc album without disc numbers, so both discs start at 1 (give each song its disc number in the album editor), or the same songs copied in twice, with names ending in (1) (remove the copies).".into(),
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
    Item { label: shown.display().to_string(), note, album_id: None, book: false, path: Some(path.display().to_string()) }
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

fn disk(roots: &[(PathBuf, Kind)]) -> Option<Finding> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for (root, _) in roots {
        let Some((total, free, dev)) = statvfs(root) else { continue };
        if !seen.insert(dev) || total == 0 {
            continue;
        }
        let used = 100.0 * (1.0 - free as f64 / total as f64);
        if used >= 95.0 {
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
        explain: "Trill couldn't be sure what these are. Check them on the Imports page.".into(),
        total: waiting.len(),
        items: waiting.iter().take(MAX_ITEMS).map(|e| Item { label: e["path"].as_str().unwrap_or_default().rsplit('/').next().unwrap_or_default().to_string(), ..Default::default() }).collect(),
        actions: vec![],
    })
}

// ------------------------------------------------------------------ fixes

/// Carry out a finding's fix. Returns a sentence saying what was done.
pub fn fix(server: &Server, action: &str) -> Result<String, String> {
    let roots = roots(server);
    match action {
        "repair_tags" => {
            let files: Vec<PathBuf> = crate::toplists::with(|c| {
                let mut st = c.prepare("SELECT path FROM file_checks WHERE ape_bad = 1")?;
                st.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?.collect()
            }).unwrap_or_default();
            let (mut fixed, mut failed) = (0, 0);
            for p in files.iter().filter(|p| crate::library::tagedit::ape_miscounted(p)) {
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
            for d in w.empty.iter().rev() {
                if std::fs::remove_dir(d).is_ok() {
                    n += 1;
                }
            }
            Ok(format!("Removed {n} empty folders"))
        }
        "move_orphans" => {
            let w = walk(&roots, &skip_dirs(&roots));
            let n = move_away(server, &roots, &w.orphans, "lyrics without songs")?;
            Ok(format!("Moved {n} lyrics files to the removed-albums folder"))
        }
        "move_bins" => {
            let found: Vec<PathBuf> = bins(&roots).map(|f| f.items.iter().filter_map(|i| i.path.clone().map(PathBuf::from)).collect()).unwrap_or_default();
            let n = move_away(server, &roots, &found, "bins")?;
            Ok(format!("Moved {n} bins to the removed-albums folder"))
        }
        _ => Err("Unknown fix".into()),
    }
}

/// Move paths into a dated folder in the removed-albums folder, keeping
/// where they were under the library folder.
fn move_away(server: &Server, roots: &[(PathBuf, Kind)], paths: &[PathBuf], what: &str) -> Result<usize, String> {
    let base = server.cfg.library.deleted_albums_dir.clone().unwrap_or_else(|| server.cfg.data_dir.join("removed-albums"))
        .join(format!("{} medic {what}", chrono::Local::now().format("%Y-%m-%d %H%M")));
    let mut n = 0;
    for p in paths {
        let Some((root, _)) = roots.iter().find(|(r, _)| p.starts_with(r)) else { continue };
        let rel = p.strip_prefix(root).unwrap_or(p);
        let to = base.join(root.file_name().unwrap_or_default()).join(rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::rename(p, &to).map_err(|e| format!("couldn't move {}: {e}", p.display()))?;
        n += 1;
    }
    Ok(n)
}
