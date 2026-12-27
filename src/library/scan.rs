//! Filesystem scanner: parallel directory walk + parallel tag reading, with
//! incremental reuse of unchanged files (size + mtime match).

use super::*;
use rusqlite::{OptionalExtension, Transaction, params};
use lofty::config::ParseOptions;
use lofty::file::{FileType, TaggedFile, TaggedFileExt};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Instant, UNIX_EPOCH};

#[derive(Default)]
pub struct ScanProgress {
    /// A scan must never see a partially published Medic file write.
    pub(crate) file_changes: Mutex<()>,
    pub running: AtomicBool,
    pub found: AtomicU32,
    pub read: AtomicU32,
    pub to_read: AtomicU32,
    pub phase: Mutex<String>,
}

impl ScanProgress {
    fn set_phase(&self, p: &str) {
        *self.phase.lock() = p.to_string();
    }
}

struct FileEntry {
    path: PathBuf,
    size: u64,
    mtime: i64,
    /// A lyrics sidecar (.lrc or .txt), not a song.
    lyrics: bool,
}

fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Parallel recursive walk collecting audio files.
fn walk(roots: &[PathBuf], inboxes: &[PathBuf], progress: &ScanProgress) -> Vec<FileEntry> {
    let queue: Mutex<Vec<PathBuf>> = Mutex::new(roots.iter().filter(|root| !inboxes.iter().any(|inbox| root.starts_with(inbox))).cloned().collect());
    let active = AtomicUsize::new(0);
    let out: Mutex<Vec<FileEntry>> = Mutex::new(Vec::new());
    #[cfg(unix)]
    let visited: Mutex<HashSet<(u64, u64)>> = Mutex::new(HashSet::new());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let next = {
                        let mut q = queue.lock();
                        let d = q.pop();
                        if d.is_some() {
                            active.fetch_add(1, Ordering::SeqCst);
                        }
                        d
                    };
                    let Some(dir) = next else {
                        if active.load(Ordering::SeqCst) == 0 && queue.lock().is_empty() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        continue;
                    };
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if let Ok(md) = std::fs::metadata(&dir)
                            && !visited.lock().insert((md.dev(), md.ino())) {
                                active.fetch_sub(1, Ordering::SeqCst);
                                continue;
                            }
                    }
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        let mut subdirs = Vec::new();
                        for e in rd.flatten() {
                            let name = e.file_name();
                            let Some(name) = name.to_str() else { continue };
                            if name.starts_with('.') || name.starts_with("@eaDir") {
                                continue;
                            }
                            let p = e.path();
                            if inboxes.iter().any(|inbox| &p == inbox)
                                || e.file_type().ok().is_some_and(|t| t.is_symlink()) && p.canonicalize().ok().is_none_or(|target| {
                                    !roots.iter().any(|root| target.starts_with(root)) || inboxes.iter().any(|inbox| target.starts_with(inbox))
                                })
                            {
                                continue;
                            }
                            let Ok(md) = std::fs::metadata(&p) else { continue };
                            if md.is_dir() {
                                subdirs.push(p);
                            } else if md.is_file() {
                                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                                if Format::from_ext(ext).is_some() {
                                    local.push(FileEntry { path: p, size: md.len(), mtime: mtime_of(&md), lyrics: false });
                                    progress.found.fetch_add(1, Ordering::Relaxed);
                                } else if ext == "lrc" || ext == "txt" {
                                    local.push(FileEntry { path: p, size: md.len(), mtime: mtime_of(&md), lyrics: true });
                                }
                            }
                        }
                        if !subdirs.is_empty() {
                            queue.lock().extend(subdirs);
                        }
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                }
                out.lock().extend(local);
            });
        }
    });
    out.into_inner()
}

pub(super) fn split_multi<'a>(vals: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in vals {
        for part in v.split(['\0', ';']) {
            let p = part.trim();
            if !p.is_empty() && !out.iter().any(|o| o == p) {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// Bump when the credit-splitting rules change, so existing libraries are
/// re-read once with the new rules.
pub const CREDIT_RULES: &str = "2";
pub const DATE_RULES: &str = "1";

/// Find `pat` (lowercase) in `lower` at a word boundary.
fn find_word(lower: &str, pat: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = lower[from..].find(pat).map(|i| i + from) {
        let before = lower[..i].chars().next_back();
        let after = lower[i + pat.len()..].chars().next();
        let edge = |c: Option<char>| c.map(|c| !c.is_alphanumeric()).unwrap_or(true);
        if edge(before) && edge(after) {
            return Some(i);
        }
        from = i + pat.len();
    }
    None
}

/// Split an artist credit into the people in it:
/// "David Guetta feat. Sia" -> ["David Guetta", "Sia"],
/// "Calvin Harris & Dua Lipa" -> ["Calvin Harris", "Dua Lipa"].
/// Names in `groups` (artists with albums of their own, e.g. "Simon &
/// Garfunkel", "Earth, Wind & Fire") are never split on "&", "," or "x".
/// The full credit stays searchable on the track.
pub fn split_credit(credit: &str, groups: &HashSet<String>) -> Vec<String> {
    let credit = credit.trim();
    // The separators are ASCII. Unicode lowercasing can change byte offsets
    // and make a match unsafe to slice out of the original credit.
    let lower = credit.to_ascii_lowercase();
    if groups.contains(&fold(credit)) {
        return vec![credit.to_string()];
    }
    // "Main (feat. Guest)" / "Main feat. Guest" / "Main featuring Guest"
    let mut main = credit;
    let mut guests = "";
    let feat = ["(feat.", "(feat ", "(ft.", "(ft ", "(featuring ", "(with ", "[feat.", "[ft.", "feat.", "ft.", "featuring", "feat"]
        .iter()
        .filter_map(|p| find_word(&lower, p).or_else(|| if p.starts_with(['(', '[']) { lower.find(p) } else { None }).map(|i| (i, *p)))
        // Earliest match; the longest pattern there ("feat." over "feat").
        .min_by_key(|(i, p)| (*i, std::cmp::Reverse(p.len())));
    if let Some((i, p)) = feat {
        main = credit[..i].trim();
        guests = credit[i + p.len()..].trim().trim_end_matches([')', ']']).trim();
    }
    let mut out: Vec<String> = vec![];
    let mut seen = HashSet::new();
    let mut push = |s: &str| {
        let s = s.trim().trim_matches(['(', ')', '[', ']']).trim();
        if !s.is_empty() && seen.insert(fold(s)) {
            out.push(s.to_string());
        }
    };
    let split_people = |s: &str| -> Vec<String> {
        if groups.contains(&fold(s)) {
            return vec![s.to_string()];
        }
        let mut parts = vec![s.to_string()];
        for sep in [" & ", ", ", " x ", " X ", " vs. ", " vs ", " Vs ", " and "] {
            // "and" only splits guest lists, never a main credit ("Hootie and the Blowfish").
            parts = parts.into_iter().flat_map(|p| p.split(sep).map(str::to_string).collect::<Vec<_>>()).collect();
        }
        parts
    };
    if !main.is_empty() {
        let mut parts = vec![main.to_string()];
        if !groups.contains(&fold(main)) {
            for sep in [" & ", ", ", " x ", " X ", " vs. ", " vs ", " Vs "] {
                parts = parts.into_iter().flat_map(|p| p.split(sep).map(str::to_string).collect::<Vec<_>>()).collect();
            }
        }
        for p in parts {
            push(&p);
        }
    }
    for g in split_people(guests) {
        push(&g);
    }
    if out.is_empty() {
        out.push(credit.to_string());
    }
    out
}

fn credits_empty(a: &[String]) -> bool {
    a.iter().all(|x| x.trim().is_empty() || x == "No Artist")
}

/// "2026 - A Parade of Horribles" -> "A Parade of Horribles"
fn strip_year_prefix(name: &str) -> String {
    let t = name.trim();
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 4 {
        let rest = t[4..].trim_start_matches([' ', '-', '.', '_', ')', ']']).trim();
        if !rest.is_empty() {
            return rest.to_string();
        }
    }
    t.to_string()
}

fn parse_num(s: &str) -> u16 {
    let digits: String = s.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

fn parse_year(s: &str) -> u16 {
    let s = s.trim();
    // "2001", "2001-05-03", "05/03/2001"
    if let Some(y) = s.get(0..4).and_then(|y| y.parse::<u16>().ok()) {
        return y;
    }
    s.split(|c: char| !c.is_ascii_digit()).filter(|p| p.len() == 4).find_map(|p| p.parse().ok()).unwrap_or(0)
}

fn tag_year(tag: &Tag) -> Option<u16> {
    [ItemKey::Year, ItemKey::RecordingDate, ItemKey::ReleaseDate, ItemKey::OriginalReleaseDate]
        .iter()
        .flat_map(|key| tag.get_strings(key))
        .chain(tag.items().filter_map(|item| {
            let ItemKey::Unknown(key) = item.key() else { return None };
            let key = key.to_ascii_uppercase();
            let key = key.strip_prefix("TXXX:").unwrap_or(&key);
            matches!(key, "YEAR" | "DATE" | "TYER" | "TDRC" | "TDRL" | "TDOR" | "TORY"
                | "ORIGINALDATE" | "ORIGINALYEAR" | "RELEASEDATE")
                .then(|| item.value().text()).flatten()
        }))
        .map(parse_year)
        .find(|&year| year > 0)
}

/// A malformed trailing APE tag can prevent Lofty from returning a usable
/// leading ID3 tag. Read that ID3 tag from a bounded prefix in that case.
fn leading_mp3_tags(path: &Path) -> Option<TaggedFile> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0; 10];
    file.read_exact(&mut header).ok()?;
    if &header[..3] != b"ID3" || !matches!(header[3], 2..=4) || header[6..].iter().any(|&byte| byte > 127) {
        return None;
    }
    let size = header[6..].iter().fold(0_u64, |size, &byte| (size << 7) | u64::from(byte));
    if size > 32 * 1024 * 1024 {
        return None;
    }
    let mut prefix = header.to_vec();
    file.take(size + 8192).read_to_end(&mut prefix).ok()?;
    Probe::with_file_type(Cursor::new(prefix), FileType::Mpeg)
        .options(ParseOptions::new().read_cover_art(false).read_properties(false))
        .read().ok()
}

fn parse_gain(s: &str) -> i16 {
    let num: String = s.trim().chars().take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+' || *c == '.').collect();
    num.parse::<f32>().map(|g| (g * 100.0).round().clamp(-32000.0, 32000.0) as i16).unwrap_or(RG_NONE)
}

fn has_explicit_marker(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.contains("[explicit]") || l.contains("(explicit)") || l.contains("(explicit version)")
}

fn explicit_from_tag(tag: &Tag) -> Option<bool> {
    if let Some(v) = tag.get_string(&ItemKey::ParentalAdvisory) {
        return match v.trim() {
            "1" | "4" => Some(true),
            "2" => Some(false),
            "0" => None,
            other => match other.to_ascii_lowercase().as_str() {
                "explicit" | "yes" | "true" => Some(true),
                "clean" | "no" | "false" => Some(false),
                _ => None,
            },
        };
    }
    for item in tag.items() {
        if let ItemKey::Unknown(k) = item.key() {
            let k = k.to_ascii_uppercase();
            if k == "EXPLICIT" || k == "ITUNESADVISORY" || k == "CONTENTRATING" || k.ends_with(":ITUNESADVISORY") {
                let v = item.value().text().unwrap_or("").trim().to_ascii_lowercase();
                return match v.as_str() {
                    "1" | "4" | "explicit" | "yes" | "true" => Some(true),
                    "2" | "clean" | "no" | "false" => Some(false),
                    _ => None,
                };
            }
        }
    }
    None
}

pub(super) const SERIES_TAGS: &[&str] = &["SERIES", "TXXX:SERIES", "----:com.apple.iTunes:SERIES"];
pub(super) const SERIES_PART_TAGS: &[&str] = &["SERIES-PART", "SERIES_PART", "TXXX:SERIES-PART", "----:com.apple.iTunes:SERIES-PART"];

pub fn read_file(path: &Path, size: u64, mtime: i64) -> RawTrack {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut r = RawTrack {
        path: path.to_path_buf(),
        size,
        mtime,
        format: Format::from_ext(ext),
        rg_track: RG_NONE,
        rg_album: RG_NONE,
        ..Default::default()
    };
    let probe = match Probe::open(path) {
        Ok(p) => p.options(ParseOptions::new().read_cover_art(false)),
        Err(_) => return r,
    };
    let mut fallback = None;
    let tf = match probe.read() {
        Ok(tf) => tf,
        Err(e) => {
            tracing::debug!("tag read failed for {}: {e}", path.display());
            if r.format != Some(Format::Mp3) {
                return r;
            }
            let Some(tags) = leading_mp3_tags(path) else { return r };
            match Probe::open(path).and_then(|p| p.options(ParseOptions::new().read_tags(false)).read()) {
                Ok(audio) => {
                    fallback = Some(tags);
                    audio
                }
                Err(_) => tags,
            }
        }
    };
    let props = tf.properties();
    r.duration_ms = props.duration().as_millis() as u32;
    r.sample_rate = props.sample_rate().unwrap_or(0);
    r.bits = props.bit_depth().unwrap_or(0);
    r.channels = props.channels().unwrap_or(0);
    r.bitrate_kbps = props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0).min(u16::MAX as u32) as u16;
    r.format = Some(match tf.file_type() {
        FileType::Flac => Format::Flac,
        FileType::Mpeg => Format::Mp3,
        FileType::Mp4 => {
            if props.bit_depth().is_some() {
                Format::Alac
            } else {
                Format::Aac
            }
        }
        FileType::Aac => Format::Aac,
        FileType::Vorbis => Format::Vorbis,
        FileType::Opus => Format::Opus,
        FileType::Wav => Format::Wav,
        FileType::Aiff => Format::Aiff,
        FileType::WavPack => Format::WavPack,
        FileType::Ape => Format::Ape,
        _ => r.format.unwrap_or(Format::Other),
    });
    let metadata = fallback.as_ref().unwrap_or(&tf);
    let Some(tag) = metadata.primary_tag().or_else(|| metadata.first_tag()) else { return r };
    r.title = tag.title().map(|s| s.to_string()).unwrap_or_default();
    r.artists = split_multi(tag.get_strings(&ItemKey::TrackArtists));
    if r.artists.is_empty() {
        r.artists = split_multi(tag.get_strings(&ItemKey::TrackArtist));
    }
    r.album_artists = split_multi(tag.get_strings(&ItemKey::AlbumArtist));
    r.composers = split_multi(tag.get_strings(&ItemKey::Composer));
    r.album = tag.album().map(|s| s.to_string()).unwrap_or_default();
    // Series: MP4 ©mvn/©mvi, ID3 MVNM/MVIN, Vorbis MOVEMENTNAME/MOVEMENT,
    // or the SERIES/SERIES-PART some tools write instead.
    let custom = |names: &[&str]| {
        tag.items().find_map(|i| match i.key() {
            ItemKey::Unknown(k) if names.iter().any(|n| k.eq_ignore_ascii_case(n)) => i.value().text().map(|s| s.trim().to_string()),
            _ => None,
        })
    };
    r.series = tag.get_string(&ItemKey::Movement).map(|s| s.trim().to_string()).or_else(|| custom(SERIES_TAGS)).unwrap_or_default();
    r.series_part = tag
        .get_string(&ItemKey::MovementNumber)
        .map(|s| s.trim().to_string())
        .or_else(|| custom(SERIES_PART_TAGS))
        .unwrap_or_default();
    r.analysis = analysis::Analysis::from_tag(tag);
    r.recording_id=tag.get_string(&ItemKey::MusicBrainzRecordingId).map(str::to_owned);
    r.release_id=tag.get_string(&ItemKey::MusicBrainzReleaseId).map(str::to_owned);
    r.release_track_id=tag.get_string(&ItemKey::MusicBrainzTrackId).map(str::to_owned);
    r.genres = split_multi(tag.get_strings(&ItemKey::Genre));
    r.track_no = tag.track().unwrap_or(0).min(u16::MAX as u32) as u16;
    if r.track_no == 0 {
        r.track_no = tag.get_string(&ItemKey::TrackNumber).map(parse_num).unwrap_or(0);
    }
    r.disc = tag.disk().unwrap_or(0).min(u16::MAX as u32) as u16;
    r.year = tag_year(tag)
        .or_else(|| metadata.tags().iter().find_map(tag_year))
        .unwrap_or(0);
    r.compilation = tag
        .get_string(&ItemKey::FlagCompilation)
        .map(|v| matches!(v.trim(), "1" | "true" | "True" | "TRUE"))
        .unwrap_or(false);
    r.rg_track = tag.get_string(&ItemKey::ReplayGainTrackGain).map(parse_gain).unwrap_or(RG_NONE);
    r.rg_album = tag.get_string(&ItemKey::ReplayGainAlbumGain).map(parse_gain).unwrap_or(RG_NONE);
    r.explicit = explicit_from_tag(tag);
    if r.explicit.is_none() && (has_explicit_marker(&r.title) || has_explicit_marker(&r.album)) {
        r.explicit = Some(true);
    }
    r
}

/// A track as read from disk. Only exists transiently during a scan.
#[derive(Clone, Debug, Default)]
pub struct RawTrack {
    pub id: Option<TrackId>,
    pub kind: Option<Kind>,
    pub path: PathBuf,
    pub title: String,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    pub composers: Vec<String>,
    pub album: String,
    pub genres: Vec<String>,
    pub analysis: analysis::Analysis,
    pub recording_id: Option<String>,
    pub release_id: Option<String>,
    pub release_track_id: Option<String>,
    pub track_no: u16,
    pub disc: u16,
    pub year: u16,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bitrate_kbps: u16,
    pub bits: u8,
    pub channels: u8,
    pub format: Option<Format>,
    pub explicit: Option<bool>,
    pub compilation: bool,
    pub rg_track: i16,
    pub rg_album: i16,
    pub size: u64,
    pub mtime: i64,
    pub added: u32,
    /// Book series and position (the "movement" tags audiobook tools use).
    pub series: String,
    pub series_part: String,
    /// For a track taken from the library rather than from its file: its
    /// flags and whether it has lyrics, so nothing is looked up on the disk.
    pub stored: Option<(u8, bool)>,
}

pub struct ScanSummary {
    pub changed: bool,
    pub stats: String,
}

/// The library folder (and its kind) that holds `path`: the deepest, when
/// one sits inside another.
fn root_of<'a>(roots: &'a [(PathBuf, Kind)], path: &Path) -> Option<&'a (PathBuf, Kind)> {
    roots.iter().filter(|(r, _)| path.starts_with(r)).max_by_key(|(r, _)| r.components().count())
}

/// Folders to scan instead of the whole library: the outermost of `dirs`
/// that sit inside a library folder (nested ones are covered by them).
pub fn outermost(roots: &[(PathBuf, Kind)], dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut inside: Vec<PathBuf> = dirs.iter().filter(|d| root_of(roots, d).is_some()).cloned().collect();
    inside.sort_by_key(|d| d.components().count());
    let mut out: Vec<PathBuf> = Vec::new();
    for d in inside {
        if !out.iter().any(|o| d.starts_with(o)) {
            out.push(d);
        }
    }
    out
}

/// Re-read files Trill has just written and update their rows, without
/// walking the library. Paths outside the library folders are ignored.
/// True if anything was updated.
pub fn refresh(lib: &Library, roots: &[(PathBuf, Kind)], paths: &[PathBuf]) -> bool {
    let roots: Vec<(PathBuf, Kind)> = roots.iter().map(|(r, k)| (r.canonicalize().unwrap_or_else(|_| r.clone()), *k)).collect();
    let now = chrono::Utc::now().timestamp() as u32;
    let mut raws = Vec::new();
    for path in paths {
        let Some(&(_, root_kind)) = root_of(&roots, path) else { continue };
        let Ok(md) = std::fs::metadata(path) else { continue };
        let (Some(dir), Some(file)) = (path.parent(), path.file_name()) else { continue };
        let known: Option<(TrackId, i64, u32)> = lib
            .db
            .read(|c| {
                c.query_row(
                    "SELECT t.id, t.kind, t.added FROM tracks t JOIN dirs d ON d.id = t.dir_id WHERE d.path = ?1 AND t.file = ?2",
                    params![dir.to_string_lossy(), file.to_string_lossy()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
            })
            .ok()
            .flatten();
        let mut r = read_file(path, md.len(), mtime_of(&md));
        r.id = known.map(|k| k.0);
        r.kind = Some(known.map_or(root_kind, |k| Kind::from_i64(k.1)));
        r.added = known.map_or(now, |k| k.2);
        raws.push(r);
    }
    if raws.is_empty() {
        return false;
    }
    if let Err(e) = lib.db.write(|c| apply(c, &roots, raws, &[])) {
        tracing::error!("library update failed: {e}");
        return false;
    }
    lib.bump_generation();
    true
}

/// Scan `roots` into the library. Files whose size and mtime are unchanged
/// are not re-read unless `full`. With `only` (folders inside the roots),
/// just those folders are walked and only their tracks can be removed.
pub fn scan(lib: &Library, roots: &[(PathBuf, Kind)], only: &[PathBuf], full: bool, intake: bool, progress: &ScanProgress) -> ScanSummary {
    let _files = progress.file_changes.lock();
    let t0 = Instant::now();
    progress.found.store(0, Ordering::Relaxed);
    progress.read.store(0, Ordering::Relaxed);
    progress.set_phase("discovering files");
    let roots: Vec<(PathBuf, Kind)> = roots.iter().map(|(r, k)| (r.canonicalize().unwrap_or_else(|_| r.clone()), *k)).collect();
    let inboxes: Vec<_> = if intake { roots.iter().map(|(r, _)| crate::intake::inbox_of(r)).collect() } else { vec![] };
    let only = outermost(&roots, only);
    // A watcher may pass a directory reached through a symlink.
    let only: Vec<_> = only.into_iter().filter(|p| p.canonicalize().map_or(true, |real| real == *p)).collect();
    let partial = !only.is_empty();
    // A library folder that has gone (an unmounted disk) or is empty isn't
    // walked, and its songs stay in the library until it is back.
    let missing: Vec<PathBuf> = roots.iter().map(|(r, _)| r.clone())
        .filter(|r| std::fs::read_dir(r).map_or(true, |mut d| d.next().is_none())).collect();
    for m in &missing {
        tracing::warn!("library folder {} is missing or empty; keeping its songs until it is back", m.display());
    }
    let roots: Vec<(PathBuf, Kind)> = roots.into_iter().filter(|(r, _)| !missing.contains(r)).collect();
    let mut files: Vec<(FileEntry, Kind)> = Vec::new();
    for kind in [Kind::Music, Kind::Classical, Kind::Audiobook] {
        let rs: Vec<PathBuf> = if partial {
            only.iter().filter(|d| root_of(&roots, d).is_some_and(|r| r.1 == kind)).cloned().collect()
        } else {
            roots.iter().filter(|r| r.1 == kind).map(|r| r.0.clone()).collect()
        };
        if !rs.is_empty() {
            files.extend(walk(&rs, &inboxes, progress).into_iter().map(|f| (f, kind)));
        }
    }
    let t_walk = t0.elapsed();

    let mut existing: HashMap<PathBuf, (TrackId, u64, i64, Kind, u32)> = lib
        .db
        .read(|c| {
            let mut st = c.prepare("SELECT d.path, t.file, t.id, t.size, t.mtime, t.kind, t.added FROM tracks t JOIN dirs d ON d.id = t.dir_id")?;
            let rows = st.query_map([], |r| {
                Ok((
                    Path::new(&r.get::<_, String>(0)?).join(r.get::<_, String>(1)?),
                    (r.get(2)?, r.get::<_, i64>(3)? as u64, r.get(4)?, Kind::from_i64(r.get(5)?), r.get(6)?),
                ))
            })?;
            rows.collect()
        })
        .unwrap_or_default();
    if partial {
        existing.retain(|p, _| only.iter().any(|d| p.starts_with(d)));
    }
    existing.retain(|p, _| !missing.iter().any(|m| p.starts_with(m)));
    // Lyrics sidecars written since the last scan: their songs' explicit
    // verdicts are checked again, whoever wrote them.
    let since: i64 = lib.db.get_setting("last_scan").and_then(|v| v.parse().ok()).unwrap_or(i64::MAX);
    let (sidecars, files): (Vec<_>, Vec<_>) = files.into_iter().partition(|(f, _)| f.lyrics);
    let fresh: HashSet<PathBuf> = sidecars.into_iter()
        .filter(|(f, kind)| *kind == Kind::Music && f.mtime >= since - 5)
        .map(|(f, _)| f.path.with_extension("")).collect();
    let mut lyrics_changed: Vec<TrackId> = Vec::new();
    let mut seen: HashSet<TrackId> = HashSet::new();
    let now = chrono::Utc::now().timestamp() as u32;
    let mut to_read: Vec<(FileEntry, Kind, Option<TrackId>, u32)> = Vec::new();
    for (f, kind) in files {
        match existing.get(&f.path) {
            Some(&(id, size, mtime, k, added)) => {
                seen.insert(id);
                if !fresh.is_empty() && fresh.contains(&f.path.with_extension("")) {
                    lyrics_changed.push(id);
                }
                if full || size != f.size || mtime != f.mtime || k != kind {
                    to_read.push((f, kind, Some(id), added));
                }
            }
            None => to_read.push((f, kind, None, now)),
        }
    }
    let removed: Vec<TrackId> = existing.values().map(|v| v.0).filter(|id| !seen.contains(id)).collect();
    let nread = to_read.len();
    progress.to_read.store(nread as u32, Ordering::Relaxed);
    progress.set_phase("reading tags");

    let idx = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 12);
    let read: Mutex<Vec<RawTrack>> = Mutex::new(Vec::with_capacity(nread));
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let i = idx.fetch_add(1, Ordering::Relaxed);
                    let Some((f, kind, id, added)) = to_read.get(i) else { break };
                    let mut r = read_file(&f.path, f.size, f.mtime);
                    r.id = *id;
                    r.kind = Some(*kind);
                    r.added = *added;
                    local.push(r);
                    progress.read.fetch_add(1, Ordering::Relaxed);
                }
                read.lock().extend(local);
            });
        }
    });
    let raws = read.into_inner();
    let t_read = t0.elapsed();
    let changed = !raws.is_empty() || !removed.is_empty();
    progress.set_phase("updating library");
    if changed {
        // First inventory and ordinary re-reads must never auto-tag an existing library.
        let incoming = since != i64::MAX && lib.db.get_setting("medic.policy")
            .and_then(|s| serde_json::from_str::<crate::medic::jobs::Policy>(&s).ok())
            .is_some_and(|p| p.incoming && (p.analysis || p.genres || p.repair));
        if let Err(e) = lib.db.write(|c| apply_scan(c, &roots, raws, &removed, incoming)) {
            tracing::error!("library update failed: {e}");
        } else if incoming {
            crate::medic::jobs::wake();
        }
        lib.bump_generation();
    } else {
        // Roots may still need registering (first run with an empty folder).
        let _ = lib.db.write(|c| apply(c, &roots, vec![], &[]));
    }
    if !lyrics_changed.is_empty() {
        lib.refresh_explicit(&lyrics_changed);
    }
    // A partial scan hasn't seen sidecars elsewhere, so the next scan still
    // looks back to the last whole one.
    if !partial {
        lib.db.set_setting("last_scan", Some(&chrono::Utc::now().timestamp().to_string()));
    }
    let counts = lib.counts(Kind::Music);
    let books = counts.books;
    let stats = format!(
        "{}{} tracks, {} albums, {} books ({} read, {} removed); walk {:.2?}, tags {:.2?}, total {:.2?}",
        if partial { format!("{} folder(s) only; ", only.len()) } else { String::new() },
        counts.tracks,
        counts.albums,
        books,
        nread,
        removed.len(),
        t_walk,
        t_read - t_walk,
        t0.elapsed()
    );
    progress.set_phase("idle");
    ScanSummary { changed, stats }
}

fn is_disc_dir(name: &str) -> bool {
    let f = fold(name).replace(' ', "");
    for p in ["cd", "disc", "disk", "side", "part"] {
        if let Some(rest) = f.strip_prefix(p) {
            if !rest.is_empty() && rest.len() <= 3 && rest.chars().all(|c| c.is_ascii_alphanumeric()) {
                return true;
            }
        }
    }
    false
}

struct Ids<'a> {
    tx: &'a Transaction<'a>,
    roots: HashMap<String, Kind>,
    dirs: HashMap<String, i64>,
    artists: HashMap<String, i64>,
    genres: HashMap<String, i64>,
}

impl Ids<'_> {
    fn dir(&mut self, path: &Path, kind: Kind) -> rusqlite::Result<i64> {
        let p = path.to_string_lossy().to_string();
        if let Some(id) = self.dirs.get(&p) {
            return Ok(*id);
        }
        if let Some(id) = self.tx.query_row("SELECT id FROM dirs WHERE path = ?1", [&p], |r| r.get::<_, i64>(0)).optional()? {
            self.dirs.insert(p, id);
            return Ok(id);
        }
        let parent = if self.roots.contains_key(&p) {
            None
        } else {
            match path.parent() {
                Some(pp) if pp != path => Some(self.dir(pp, kind)?),
                _ => None,
            }
        };
        let name = if parent.is_none() { p.clone() } else { path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default() };
        self.tx.execute("INSERT INTO dirs(parent, name, path, kind) VALUES(?1, ?2, ?3, ?4)", params![parent, name, p, kind as i64])?;
        let id = self.tx.last_insert_rowid();
        self.dirs.insert(p, id);
        Ok(id)
    }

    fn artist(&mut self, name: &str) -> rusqlite::Result<i64> {
        let key = super::aliases::artist_key(name);
        if let Some(id) = self.artists.get(&key) {
            return Ok(*id);
        }
        let id = match self.tx.query_row("SELECT id FROM artists WHERE fold = ?1", [&key], |r| r.get::<_, i64>(0)).optional()? {
            Some(id) => id,
            None => {
                self.tx.execute("INSERT INTO artists(name, sort, fold) VALUES(?1, ?2, ?3)", params![name, sort_key(name), key])?;
                let id = self.tx.last_insert_rowid();
                self.tx.execute("INSERT INTO fts(rowid, text, kind, ref) VALUES(?2 * 4 + 2, ?1, 'r', ?2)", params![super::fts_text(name), id])?;
                id
            }
        };
        self.artists.insert(key, id);
        Ok(id)
    }

    fn genre(&mut self, name: &str) -> rusqlite::Result<i64> {
        let key = super::aliases::artist_key(name);
        if let Some(id) = self.genres.get(&key) {
            return Ok(*id);
        }
        self.tx.execute("INSERT OR IGNORE INTO genres(name, fold) VALUES(?1, ?2)", params![name, key])?;
        let id = self.tx.query_row("SELECT id FROM genres WHERE fold = ?1", [&key], |r| r.get::<_, i64>(0))?;
        self.genres.insert(key, id);
        Ok(id)
    }
}

/// Apply scanned changes to the database in one transaction.
pub fn apply(c: &mut rusqlite::Connection, roots: &[(PathBuf, Kind)], raws: Vec<RawTrack>, removed: &[TrackId]) -> rusqlite::Result<()> {
    apply_scan(c, roots, raws, removed, false)
}

fn apply_scan(c: &mut rusqlite::Connection, roots: &[(PathBuf, Kind)], raws: Vec<RawTrack>, removed: &[TrackId], incoming: bool) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    apply_in(&tx, roots, raws, removed, incoming)?;
    tx.commit()
}

/// `apply` as part of a larger transaction. Edits still waiting to be
/// written to the files are laid over what was read from them.
pub(super) fn apply_in(tx: &Transaction, roots: &[(PathBuf, Kind)], mut raws: Vec<RawTrack>, removed: &[TrackId], incoming: bool) -> rusqlite::Result<()> {
    let mut established = HashSet::new();
    if incoming {
        for (root,kind) in roots {
            if *kind == Kind::Music && tx.prepare_cached("SELECT 1 FROM dirs WHERE path=? AND parent IS NULL")?.exists([root.to_string_lossy()])? {
                established.insert(root);
            }
        }
    }
    let mut affected: HashSet<i64> = HashSet::new();
    {
        for (root, kind) in roots {
            let p = root.to_string_lossy().to_string();
            tx.execute(
                "INSERT INTO dirs(parent, name, path, kind) VALUES(NULL, ?1, ?1, ?2) ON CONFLICT(path) DO UPDATE SET parent = NULL, kind = ?2",
                params![p, *kind as i64],
            )?;
        }
        crate::medic::jobs::overlay(tx, &mut raws)?;
        analysis::relink(tx, &mut raws, removed)?;
        tagqueue::overlay(tx, &mut raws, removed)?;
        // Allocate new IDs above the old high-water mark, even when a
        // removed ID is being reclaimed later in this transaction.
        let mut next_id: i64 = tx.query_row("SELECT COALESCE(MAX(id), 0) FROM tracks", [], |r| r.get(0))?;
        for id in removed {
            tx.execute("DELETE FROM track_analysis WHERE track_id = ?1", [id])?;
            if let Some(Some(al)) = tx.query_row("SELECT album_id FROM tracks WHERE id = ?1", [id], |r| r.get::<_, Option<i64>>(0)).optional()? {
                affected.insert(al);
            }
            tx.execute("DELETE FROM tracks WHERE id = ?1", [id])?;
            tx.execute("DELETE FROM track_artists WHERE track_id = ?1", [id])?;
            tx.execute("DELETE FROM track_genres WHERE track_id = ?1", [id])?;
            tx.execute("DELETE FROM fts WHERE rowid = ?1 * 4", [id])?;
        }
        let mut ids = Ids {
            tx,
            roots: roots.iter().map(|(p, k)| (p.to_string_lossy().to_string(), *k)).collect(),
            dirs: HashMap::new(),
            artists: HashMap::new(),
            genres: HashMap::new(),
        };
        ids.artist("Various Artists")?;
        // Artists who have albums of their own are acts, not collaborations:
        // never split their names.
        let mut groups: HashSet<String> = raws.iter().flat_map(|r| r.album_artists.iter().map(|a| fold(a.trim()))).collect();
        {
            let mut st = tx.prepare("SELECT ar.fold FROM albums al JOIN artists ar ON ar.id = al.artist_id WHERE al.tracks > 0")?;
            for f in st.query_map([], |r| r.get::<_, String>(0))? {
                groups.insert(f?);
            }
        }
        // ...unless an album artist is itself a "feat." credit.
        groups.retain(|g| find_word(g, "feat").is_none() && find_word(g, "ft").is_none() && find_word(g, "featuring").is_none());
        for mut r in raws {
            let kind = r.kind.unwrap_or(Kind::Music);
            if r.artists.iter().all(|a| a.trim().is_empty()) {
                r.artists = if r.album_artists.is_empty() { vec!["No Artist".to_string()] } else { r.album_artists.clone() };
            }
            let parent = r.path.parent().unwrap_or(Path::new("/")).to_path_buf();
            let dir_id = ids.dir(&parent, kind)?;
            let mut root_dir = parent.clone();
            if parent.file_name().map(|n| is_disc_dir(&n.to_string_lossy())).unwrap_or(false) && !ids.roots.contains_key(&parent.to_string_lossy().to_string()) {
                if let Some(pp) = parent.parent() {
                    root_dir = pp.to_path_buf();
                }
            }
            // Untagged audiobooks are usually filed as Author/Title: use the folders.
            if kind == Kind::Audiobook && r.album_artists.is_empty() && credits_empty(&r.artists) {
                // Only when the book sits in an author folder, not directly in the library root.
                if let Some(parent) = root_dir.parent().filter(|p| !ids.roots.contains_key(&p.to_string_lossy().to_string()))
                    && let Some(author) = parent.file_name()
                {
                    let author = author.to_string_lossy().to_string();
                    r.album_artists = vec![author.clone()];
                    r.artists = vec![author];
                }
            }
            // A deliberate blank Various Artists release spans folders. Keep
            // numbered compilations and ordinary incomplete albums separate.
            let singleton = kind == Kind::Music && r.album.trim().is_empty()
                && r.album_artists.len() == 1 && r.album_artists[0].trim().eq_ignore_ascii_case("Various Artists")
                && r.track_no == 0 && r.disc == 0;
            let (title, from_tag) = if singleton {
                ("Singletons".to_string(), false)
            } else if r.album.trim().is_empty() {
                let name = root_dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "No Album".into());
                (if kind == Kind::Audiobook { strip_year_prefix(&name) } else { name }, false)
            } else {
                (r.album.trim().to_string(), true)
            };
            // "David Guetta feat. Sia" as an album artist files under David Guetta.
            let aa = r.album_artists.first().map(|s| split_credit(s, &groups).into_iter().next().unwrap_or_default()).unwrap_or_default();
            let (key, album_dir) = if singleton {
                ("trill:singletons".to_string(), None)
            } else {
                let key = format!("{}\0{}\0{}", if from_tag { fold(&title) } else { String::new() }, fold(&aa), root_dir.display());
                (key, Some(ids.dir(&root_dir, kind)?))
            };
            tx.execute(
                "INSERT OR IGNORE INTO albums(key, kind, title, sort, title_from_tag, dir_id) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![key, kind as i64, title, sort_key(&title), from_tag as i64, album_dir],
            )?;
            let album_id: i64 = tx.query_row("SELECT id FROM albums WHERE key = ?1", [&key], |r| r.get(0))?;
            if affected.insert(album_id) && kind == Kind::Audiobook && r.id.is_none() {
                crate::intake::apply_rating(tx, &root_dir, &key)?;
            }

            let file = r.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let ttitle = if r.title.trim().is_empty() {
                Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
            } else {
                r.title.trim().to_string()
            };
            let mut fl = 0u8;
            match r.explicit {
                Some(true) => fl |= flags::TAG_EXPLICIT,
                Some(false) => fl |= flags::CLEAN,
                None => {}
            }
            let lyrics_explicit = match r.stored {
                Some((old, _)) => old & flags::LYRICS_EXPLICIT != 0,
                None => kind == Kind::Music && super::explicit::lyrics_explicit(&r.path),
            };
            if lyrics_explicit {
                fl |= flags::LYRICS_EXPLICIT;
            }
            fl = super::explicit::verdict(fl, super::explicit::marked(tx, &r.path.to_string_lossy())?);
            if r.compilation {
                fl |= flags::COMPILATION;
            }
            let lyrics = r.stored.map_or_else(|| super::lyrics::has_lyrics(&r.path), |(_, lyrics)| lyrics) as i64;
            if let Some(old_id) = r.id {
                if let Some(Some(old)) = tx.query_row("SELECT album_id FROM tracks WHERE id = ?1", [old_id], |r| r.get::<_, Option<i64>>(0)).optional()? {
                    affected.insert(old);
                }
                tx.execute("DELETE FROM tracks WHERE id = ?1", [old_id])?;
            }
            tx.prepare_cached(
                "INSERT INTO tracks(id, dir_id, file, kind, title, sort, album_id, track_no, disc, year, duration_ms, sample_rate, bits, channels, \
                 bitrate, format, flags, rg_track, rg_album, size, mtime, added, aa_tag, lyrics, series, series_part) \
                 VALUES(?24, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?25, ?26)",
            )?
            .execute(params![
                dir_id, file, kind as i64, ttitle, fold(&ttitle), album_id, r.track_no, r.disc, r.year, r.duration_ms, r.sample_rate, r.bits,
                r.channels, r.bitrate_kbps, r.format.unwrap_or(Format::Other) as u8 as i64, fl as i64, r.rg_track, r.rg_album, r.size as i64,
                r.mtime, r.added, aa, lyrics, r.id.map(i64::from).unwrap_or_else(|| { next_id += 1; next_id }),
                (!r.series.is_empty()).then_some(&r.series), (!r.series_part.is_empty()).then_some(&r.series_part)
            ])?;
            let id: i64 = tx.last_insert_rowid();
            if kind.is_music() {
                r.analysis.store(tx, id)?;
                if kind == Kind::Music && incoming && r.id.is_none() && established.iter().any(|root|r.path.starts_with(root)) {
                    crate::medic::jobs::queue_import(tx, id, &r)?;
                }
            } else {
                tx.execute("DELETE FROM track_analysis WHERE track_id = ?1", [id])?;
            }
            tx.execute("DELETE FROM track_artists WHERE track_id = ?1", [id])?;
            tx.execute("DELETE FROM track_genres WHERE track_id = ?1", [id])?;
            tx.execute("DELETE FROM fts WHERE rowid = ?1 * 4", [id])?;
            let mut pos = 0;
            let credits: Vec<String> = r.artists.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_string).collect();
            let mut people: Vec<String> = vec![];
            for c in &credits {
                for p in split_credit(c, &groups) {
                    if !people.iter().any(|x| fold(x) == fold(&p)) {
                        people.push(p);
                    }
                }
            }
            for a in people.iter().map(|s| s.as_str()) {
                let aid = ids.artist(a)?;
                tx.prepare_cached("INSERT OR IGNORE INTO track_artists(track_id, artist_id, role, pos) VALUES(?1, ?2, 0, ?3)")?.execute(params![id, aid, pos])?;
                pos += 1;
            }
            for a in r.composers.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                let aid = ids.artist(a)?;
                tx.prepare_cached("INSERT OR IGNORE INTO track_artists(track_id, artist_id, role, pos) VALUES(?1, ?2, 1, ?3)")?.execute(params![id, aid, pos])?;
                pos += 1;
            }
            for g in r.genres.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                let gid = ids.genre(g)?;
                tx.prepare_cached("INSERT OR IGNORE INTO track_genres(track_id, genre_id) VALUES(?1, ?2)")?.execute(params![id, gid])?;
            }
            // The full credit stays searchable ("Guetta Sia" finds the song),
            // and so does the composer ("Debussy" finds "Clair de lune").
            let composers = r.composers.iter().map(|s| s.trim()).filter(|s| !s.is_empty() && !credits.iter().any(|c| fold(c) == fold(s)));
            let search_text = std::iter::once(ttitle.as_str()).chain(credits.iter().map(String::as_str)).chain(composers).collect::<Vec<_>>().join(" ");
            tx.prepare_cached("INSERT INTO fts(rowid, text, kind, ref) VALUES(?2 * 4, ?1, 't', ?2)")?.execute(params![super::fts_text(&search_text), id])?;
        }
        let various = ids.artist("Various Artists")?;
        for al in affected {
            recompute_album(tx, al, various)?;
        }
        // Remove folders left empty (repeat for nesting).
        loop {
            let n = tx.execute(
                "DELETE FROM dirs WHERE parent IS NOT NULL AND id NOT IN (SELECT dir_id FROM tracks) \
                 AND id NOT IN (SELECT parent FROM dirs WHERE parent IS NOT NULL) AND id NOT IN (SELECT dir_id FROM albums WHERE dir_id IS NOT NULL)",
                [],
            )?;
            if n == 0 {
                break;
            }
        }
        tx.execute_batch(
            "UPDATE artists SET roles =
               (CASE WHEN EXISTS(SELECT 1 FROM albums WHERE artist_id = artists.id AND kind IN (0, 2) AND tracks > 0)
                       OR EXISTS(SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id WHERE ta.artist_id = artists.id AND ta.role = 0 AND t.kind IN (0, 2))
                     THEN 1 ELSE 0 END)
             | (CASE WHEN EXISTS(SELECT 1 FROM albums WHERE artist_id = artists.id AND kind = 1 AND tracks > 0)
                       OR EXISTS(SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id WHERE ta.artist_id = artists.id AND ta.role = 0 AND t.kind = 1)
                     THEN 2 ELSE 0 END)
             | (CASE WHEN EXISTS(SELECT 1 FROM track_artists WHERE artist_id = artists.id AND role = 1) THEN 4 ELSE 0 END);
             DELETE FROM fts WHERE rowid IN (SELECT id * 4 + 2 FROM artists WHERE roles = 0 AND fold <> 'various artists');
             DELETE FROM artists WHERE roles = 0 AND fold <> 'various artists';
             UPDATE genres SET used = EXISTS(SELECT 1 FROM track_genres tg JOIN tracks t ON t.id = tg.track_id WHERE tg.genre_id = genres.id AND t.kind = 0);
             DELETE FROM genres WHERE NOT EXISTS(SELECT 1 FROM track_genres WHERE genre_id = genres.id);",
        )?;
    }
    Ok(())
}

fn recompute_album(tx: &Transaction, id: i64, various: i64) -> rusqlite::Result<()> {
    struct Row {
        id: i64,
        disc: u16,
        year: u16,
        dur: i64,
        flags: i64,
        added: i64,
        aa: String,
        first: Option<i64>,
    }
    let rows: Vec<Row> = {
        let mut st = tx.prepare_cached(
            "SELECT t.id, t.disc, t.year, t.duration_ms, t.flags, t.added, t.aa_tag, \
             (SELECT artist_id FROM track_artists WHERE track_id = t.id AND role = 0 ORDER BY pos LIMIT 1) \
             FROM tracks t WHERE t.album_id = ?1 ORDER BY t.disc, t.track_no, t.file",
        )?;
        st.query_map([id], |r| {
            Ok(Row { id: r.get(0)?, disc: r.get(1)?, year: r.get(2)?, dur: r.get(3)?, flags: r.get(4)?, added: r.get(5)?, aa: r.get(6)?, first: r.get(7)? })
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    tx.execute("DELETE FROM fts WHERE rowid = ?1 * 4 + 1", [id])?;
    if rows.is_empty() {
        tx.execute("DELETE FROM albums WHERE id = ?1", [id])?;
        return Ok(());
    }
    let tagged_comp = rows.iter().any(|r| r.flags as u8 & flags::COMPILATION != 0);
    let aa = rows.iter().map(|r| r.aa.trim()).find(|a| !a.is_empty()).map(|s| s.to_string());
    let (artist, from_tag, compilation) = if let Some(aa) = aa {
        let key = super::aliases::artist_key(&aa);
        let aid: i64 = match tx.query_row("SELECT id FROM artists WHERE fold = ?1", [&key], |r| r.get(0)).optional()? {
            Some(x) => x,
            None => {
                tx.execute("INSERT INTO artists(name, sort, fold) VALUES(?1, ?2, ?3)", params![aa, sort_key(&aa), key])?;
                let x = tx.last_insert_rowid();
                tx.execute("INSERT INTO fts(rowid, text, kind, ref) VALUES(?2 * 4 + 2, ?1, 'r', ?2)", params![super::fts_text(&aa), x])?;
                x
            }
        };
        (aid, true, tagged_comp || aid == various)
    } else {
        let first = rows[0].first;
        let same = rows.iter().all(|r| r.first == first);
        match first {
            Some(a) if (same && !tagged_comp) || rows.len() == 1 => (a, false, false),
            _ => (various, false, true),
        }
    };
    let year = rows.iter().map(|r| r.year).filter(|y| *y > 0).min().unwrap_or(0);
    let discs = rows.iter().map(|r| r.disc).max().unwrap_or(0).max(1);
    let dur: i64 = rows.iter().map(|r| r.dur).sum();
    let explicit = rows.iter().filter(|r| r.flags as u8 & flags::EXPLICIT != 0).count();
    let added = rows.iter().map(|r| r.added).max().unwrap_or(0);
    tx.execute(
        "UPDATE albums SET artist_id = ?2, aa_from_tag = ?3, compilation = ?4, year = CASE WHEN dir_id IS NULL THEN 0 ELSE ?5 END, discs = ?6, duration_ms = ?7, explicit = ?8, \
         added = ?9, art_track = ?10, tracks = ?11 WHERE id = ?1",
        params![id, artist, from_tag as i64, compilation as i64, year, discs, dur, explicit as i64, added, rows[0].id, rows.len() as i64],
    )?;
    let title: String = tx.query_row("SELECT title FROM albums WHERE id = ?1", [id], |r| r.get(0))?;
    tx.execute("INSERT INTO fts(rowid, text, kind, ref) VALUES(?2 * 4 + 1, ?1, 'a', ?2)", params![super::fts_text(&title), id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn singletons_span_folders_without_absorbing_untagged_albums() {
        let path = std::env::temp_dir().join(format!("trill-singletons-{}.db", fastrand::u64(..)));
        let lib = Library::open(&path).unwrap();
        let song = RawTrack {
            path: "/music/a/1.mp3".into(), title: "Zulu".into(), year: 1990,
            album_artists: vec!["Various Artists".into()], artists: vec!["A".into()],
            ..Default::default()
        };
        let other = RawTrack { path: "/music/b/2.mp3".into(), title: "Alpha".into(), ..song.clone() };
        let numbered = RawTrack { path: "/music/b/3.mp3".into(), track_no: 1, ..song.clone() };
        let unknown = RawTrack { path: "/music/a/4.mp3".into(), album_artists: vec![], ..song.clone() };
        lib.db.write(|db| apply(db, &[("/music".into(), Kind::Music)], vec![song, other, numbered, unknown], &[])).unwrap();
        let id = lib.find_track_by_path(Path::new("/music/a/1.mp3")).unwrap();
        let album = lib.track(id).unwrap().album_id.unwrap();
        let al = lib.album(album).unwrap();
        assert!(al.dir_id.is_none() && al.compilation && al.year == 0);
        assert_eq!(al.title, "Singletons");
        let alpha = lib.find_track_by_path(Path::new("/music/b/2.mp3")).unwrap();
        assert_eq!(lib.album_track_ids(album), [alpha, id]);
        drop(lib);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn parsers() {
        assert_eq!(parse_year("2001-05-03"), 2001);
        assert_eq!(parse_year("05/03/1999"), 1999);
        assert_eq!(parse_gain("-6.53 dB"), -653);
        assert_eq!(parse_gain("+1.2 dB"), 120);
        assert_eq!(parse_num("3/12"), 3);
        assert_eq!(split_multi(["A; B", "B\0C"].into_iter()), vec!["A", "B", "C"]);
    }

    #[test]
    fn credits() {
        let mut groups = HashSet::new();
        groups.insert(fold("Simon & Garfunkel"));
        groups.insert(fold("Earth, Wind & Fire"));
        let g = |s: &str| split_credit(s, &groups);
        assert_eq!(g("David Guetta feat. Sia"), vec!["David Guetta", "Sia"]);
        assert_eq!(g("David Guetta Featuring Nicki Minaj & Lil Wayne"), vec!["David Guetta", "Nicki Minaj", "Lil Wayne"]);
        assert_eq!(g("David Guetta (feat. Usher)"), vec!["David Guetta", "Usher"]);
        assert_eq!(g("David Guetta & Chris Willis"), vec!["David Guetta", "Chris Willis"]);
        assert_eq!(g("Calvin Harris ft. Rihanna"), vec!["Calvin Harris", "Rihanna"]);
        assert_eq!(g("Simon & Garfunkel"), vec!["Simon & Garfunkel"]);
        assert_eq!(g("Earth, Wind & Fire"), vec!["Earth, Wind & Fire"]);
        assert_eq!(g("Hootie and the Blowfish"), vec!["Hootie and the Blowfish"]);
        assert_eq!(g("İİİİİİİ feat. A"), vec!["İİİİİİİ", "A"]);
        assert_eq!(g("K ft. Björk"), vec!["K", "Björk"]);
        assert_eq!(g("Feathers"), vec!["Feathers"]);
        assert_eq!(g("Daft Punk"), vec!["Daft Punk"]);
        assert_eq!(strip_year_prefix("2026 - A Parade of Horribles"), "A Parade of Horribles");
        assert_eq!(strip_year_prefix("1984"), "1984");
    }
}

