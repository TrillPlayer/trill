use super::{INBOX, INFO, Metadata, WORK, digest, research};
use crate::library::scan::{RawTrack, read_file};
use crate::library::tagedit::{TagChanges, write_tags};
use crate::library::{Format, Kind, fold};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const ARCHIVE: &str = ".trill-imported";
const MANIFEST: &str = ".trill-import.json";

#[derive(Debug)]
struct InputFile {
    source: PathBuf,
    relative: PathBuf,
    size: u64,
    modified: u64,
    audio: bool,
}

pub(super) struct Drop {
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
    pub(super) kind: Kind,
    pub(super) id: String,
    pub(super) revision: String,
    pub(super) incomplete: bool,
    files: Result<Vec<InputFile>, String>,
}

pub(super) struct Track {
    source: PathBuf,
    title: String,
    has_artist: bool,
    disc: u16,
    number: u16,
}

pub(super) struct Inspected {
    pub(super) tracks: Vec<Track>,
    pub(super) metadata: Metadata,
    pub(super) candidates: Vec<Metadata>,
    pub(super) issues: Vec<String>,
    pub(super) needs_order: bool,
    pub(super) tagged_identity: bool,
}

fn ext(path: &Path) -> &str {
    path.extension()
        .and_then(|item| item.to_str())
        .unwrap_or_default()
}

fn partial(path: &Path) -> bool {
    matches!(
        ext(path).to_ascii_lowercase().as_str(),
        "part"
            | "partial"
            | "tmp"
            | "download"
            | "crdownload"
            | "incomplete"
            | "filepart"
            | "aria2"
            | "!qb"
    )
}

fn directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "{} must be a plain folder",
                    path.display()
                )))
            }
        }
        result => result,
    }
}

pub(super) fn inbox(root: &Path, kind: Kind) -> io::Result<Vec<Drop>> {
    let inbox = root.join(INBOX);
    directory(&inbox)?;
    let mut items = Vec::new();
    for entry in fs::read_dir(inbox)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = entry.file_type()?;
        let sidecar = matches!(
            ext(&path).to_ascii_lowercase().as_str(),
            "nfo" | "txt" | "jpg" | "jpeg" | "png" | "webp" | "cue" | "log" | "m3u" | "m3u8"
        );
        if !file_type.is_file() || !sidecar {
            items.push(snapshot(root, path, kind));
        }
    }
    Ok(items)
}

fn snapshot(root: &Path, path: PathBuf, kind: Kind) -> Drop {
    let mut signature = String::new();
    let mut incomplete = false;
    let mut files = Vec::new();
    let mut note = None;
    let mut pending = vec![path.clone()];
    while let Some(item) = pending.pop() {
        let md = match fs::symlink_metadata(&item) {
            Ok(md) => md,
            Err(e) => {
                note = Some(format!("Couldn’t read {}: {e}", item.display()));
                continue;
            }
        };
        let modified = md
            .modified()
            .unwrap_or(UNIX_EPOCH)
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let name = item.strip_prefix(&path).unwrap_or(&item);
        use std::fmt::Write as _;
        let _ = write!(
            signature,
            "{:?}:{}:{modified:?};",
            name.as_os_str(),
            md.len()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = write!(
                signature,
                "{}:{}:{}:{};",
                md.dev(),
                md.ino(),
                md.ctime(),
                md.ctime_nsec()
            );
        }
        if partial(&item) {
            incomplete = true;
        }
        if md.is_dir() {
            let children = fs::read_dir(&item).and_then(|entries| {
                entries
                    .map(|entry| entry.map(|e| e.path()))
                    .collect::<io::Result<Vec<_>>>()
            });
            match children {
                Ok(mut children) => {
                    children.sort_unstable();
                    pending.extend(children.into_iter().rev());
                }
                Err(e) => note = Some(format!("Couldn’t read {}: {e}", item.display())),
            }
        } else if md.is_file() {
            let relative = if item == path {
                PathBuf::from(item.file_name().unwrap_or_default())
            } else {
                name.to_owned()
            };
            if relative.to_str().is_none() {
                note = Some("Rename files with unreadable filenames before importing".into());
                continue;
            }
            let audio = Format::from_ext(ext(&item)).is_some();
            if audio && md.len() == 0 {
                incomplete = true;
            }
            files.push(InputFile {
                source: item,
                relative,
                size: md.len(),
                modified: modified.as_secs(),
                audio,
            });
        } else {
            note = Some(format!(
                "Remove links or special files before importing ({})",
                item.display()
            ));
        }
    }
    let id = digest(path.as_os_str().as_encoded_bytes());
    let revision = digest(signature.as_bytes());
    Drop {
        root: root.to_owned(),
        path,
        id,
        revision,
        kind,
        incomplete,
        files: note.map_or(Ok(files), Err),
    }
}

fn distinct(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && seen.insert(fold(s)))
        .collect()
}

pub(super) fn inspect(drop: &Drop) -> Result<Inspected, String> {
    let files = drop.files.as_ref().map_err(Clone::clone)?;
    let raw: Vec<_> = files
        .iter()
        .filter(|file| file.audio)
        .map(|f| (f, read_file(&f.source, f.size, f.modified as i64)))
        .collect();
    if raw.is_empty() {
        return Err("No supported audio files found. Extract any archives and put one book or album in each folder.".into());
    }
    if let Some((file, _)) = raw
        .iter()
        .find(|(_, track)| track.duration_ms == 0 || track.sample_rate == 0)
    {
        return Err(format!(
            "Couldn’t read the audio in {}. Replace or repair it, then retry.",
            file.relative.display()
        ));
    }
    let mut issues = Vec::new();
    let books = drop.kind == Kind::Audiobook;
    let titles = distinct(raw.iter().map(|(_, track)| track.album.clone()));
    let mut artists = distinct(raw.iter().map(|(_, track)| track.album_artists.join("; ")));
    if artists.is_empty() {
        artists = distinct(raw.iter().map(|(_, track)| track.artists.join("; ")));
    }
    if titles.len() > 1 {
        issues.push(
            "The files disagree on the title. Check that this drop contains one book or album."
                .into(),
        );
    }
    if artists.len() > 1 {
        issues.push("The files disagree on the author or album artist.".into());
    }
    let basename = drop
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    // Use the whole directory name even when it contains dots.
    let basename = if drop.path.is_dir() {
        drop.path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(basename)
    } else {
        basename
    };
    let (name_artist, name_title) = basename
        .split_once(" - ")
        .map_or(("", basename), |(a, t)| (a, t));
    let years: HashSet<_> = raw
        .iter()
        .filter_map(|(_, track)| (track.year > 0).then_some(track.year))
        .collect();
    if years.len() > 1 {
        issues.push("The files disagree on the release year.".into());
    }
    let mut metadata = if books {
        sidecar(files, &mut issues)
    } else {
        Metadata::default()
    };
    let tagged_identity = (!metadata.title.is_empty() || titles.len() == 1)
        && (!metadata.artist.is_empty() || artists.len() == 1);
    if let Some(title) = titles.first()
        && !metadata.title.is_empty()
        && fold(title) != fold(&metadata.title)
    {
        issues.push("The file tags and .nfo disagree on the title.".into());
    }
    if let Some(artist) = artists.first()
        && !metadata.artist.is_empty()
        && fold(artist) != fold(&metadata.artist)
    {
        issues.push("The file tags and .nfo disagree on the author.".into());
    }
    if metadata.title.is_empty() {
        metadata.title = titles
            .first()
            .cloned()
            .unwrap_or_else(|| name_title.to_owned());
    }
    if metadata.artist.is_empty() {
        metadata.artist = artists
            .first()
            .cloned()
            .unwrap_or_else(|| name_artist.to_owned());
    }
    if metadata.year.is_none() && years.len() == 1 {
        metadata.year = years.into_iter().next();
    }
    if books && metadata.narrator.is_empty() {
        metadata.narrator = distinct(
            raw.iter()
                .flat_map(|(_, track)| track.composers.iter().cloned()),
        )
        .join(", ");
    }
    if books
        && metadata.synopsis.is_empty()
        && let Ok(tf) = lofty::read_from_path(&raw[0].0.source)
    {
        use lofty::file::TaggedFileExt;
        use lofty::tag::ItemKey;
        if let Some(tag) = tf.primary_tag().or_else(|| tf.first_tag()) {
            metadata.synopsis = tag
                .get_string(&ItemKey::Description)
                .or_else(|| tag.get_string(&ItemKey::Comment))
                .unwrap_or_default()
                .trim()
                .to_owned();
        }
    }
    let mut tracks: Vec<_> = raw
        .iter()
        .map(|(file, track)| track_plan(file, track, raw.len() == 1))
        .collect();
    if tracks.len() > u16::MAX as usize {
        return Err("Split this drop into individual books or releases".into());
    }
    let mut positions = HashSet::new();
    let needs_order = tracks
        .iter()
        .any(|track| track.number == 0 || !positions.insert((track.disc, track.number)));
    if needs_order {
        issues.push(
            "Track order is unclear. Confirm filename order or add track numbers to the files."
                .into(),
        );
        tracks.sort_by_key(|t| t.source.to_string_lossy().to_lowercase());
        for (i, track) in tracks.iter_mut().enumerate() {
            track.disc = 1;
            track.number = (i + 1) as u16;
        }
    } else {
        tracks.sort_by_key(|t| (t.disc, t.number));
    }
    if !books && drop.path.is_file() && tracks[0].number > 1 {
        issues.push("This looks like part of an album. Put the full release in one folder or approve this track on its own.".into());
    }
    Ok(Inspected {
        tracks,
        metadata,
        candidates: vec![],
        issues,
        needs_order,
        tagged_identity,
    })
}

fn leading_number(name: &str) -> Option<u16> {
    let prefix = name
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    prefix.parse().ok().filter(|n| *n > 0)
}

fn track_plan(file: &InputFile, track: &RawTrack, single: bool) -> Track {
    let stem = file
        .relative
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let lower = stem.to_lowercase();
    let disc = track.disc.max(
        file.relative
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .and_then(|name| {
                let name = name.to_ascii_lowercase();
                name.strip_prefix("disc")
                    .or_else(|| name.strip_prefix("disk"))
                    .or_else(|| name.strip_prefix("cd"))
                    .and_then(leading_number)
            })
            .unwrap_or(1),
    );
    let filename_number = leading_number(lower.strip_prefix("chapter ").unwrap_or(&lower));
    Track {
        source: file.source.clone(),
        title: if track.title.trim().is_empty() {
            stem.to_owned()
        } else {
            track.title.trim().to_owned()
        },
        has_artist: !track.artists.is_empty(),
        disc,
        number: if track.track_no > 0 {
            track.track_no
        } else if single {
            1
        } else {
            filename_number.unwrap_or(0)
        },
    }
}

fn read_small(path: &Path) -> io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?.take(262_145).read_to_end(&mut bytes)?;
    if bytes.len() > 262_144 {
        return Err(io::Error::other("metadata file exceeds 256 KiB"));
    }
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| e.as_bytes().iter().map(|&b| char::from(b)).collect()))
}

fn sidecar(files: &[InputFile], issues: &mut Vec<String>) -> Metadata {
    let files: Vec<_> = files
        .iter()
        .filter(|f| ext(&f.relative).eq_ignore_ascii_case("nfo"))
        .collect();
    if files.len() > 1 {
        issues.push("Several .nfo files were supplied. Check the suggested metadata.".into());
        return Metadata::default();
    }
    let Some(file) = files.first() else {
        return Metadata::default();
    };
    let text = match read_small(&file.source) {
        Ok(text) => text,
        Err(e) => {
            issues.push(format!("Couldn’t read the supplied .nfo: {e}"));
            return Metadata::default();
        }
    };
    let mut info = Metadata::default();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim().eq_ignore_ascii_case("Book Description") {
            info.synopsis = lines
                .skip_while(|l| l.trim().chars().all(|c| c == '='))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_owned();
            break;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "title" | "book title" => info.title = value.into(),
            "author" | "written by" => info.artist = value.into(),
            "read by" | "narrator" => info.narrator = value.into(),
            "year" => {
                info.year = value
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1000..=2199).contains(n))
            }
            "minimum age" => info.minimum_age = value.parse::<u8>().ok().filter(|n| *n <= 18),
            "source url" => info.source_url = research::https_url(value),
            _ => {}
        }
    }
    if info.minimum_age.is_some() {
        if info.source_url.is_some() {
            info.source = "Supplied audiobook metadata".into();
        } else {
            info.minimum_age = None;
        }
    }
    info
}

#[derive(Deserialize, Serialize)]
struct Published {
    id: String,
    revision: String,
    metadata: Metadata,
}

fn manifest(folder: &Path) -> Option<Published> {
    let path = folder.join(MANIFEST);
    let md = fs::symlink_metadata(&path).ok()?;
    if !md.is_file() {
        return None;
    }
    serde_json::from_str(&read_small(&path).ok()?).ok()
}

pub(super) fn published_rating(folder: &Path) -> Option<(u8, String, Option<String>)> {
    let metadata = manifest(folder)?.metadata;
    let age = metadata.minimum_age.filter(|n| *n <= 18)?;
    Some((age, metadata.source, metadata.source_url))
}

pub(super) enum PublishError {
    Changed,
    Review(String),
}

impl From<io::Error> for PublishError {
    fn from(e: io::Error) -> Self {
        Self::Review(e.to_string())
    }
}

fn component(text: &str) -> String {
    let safe: String = text
        .chars()
        .map(|c| {
            if c.is_control() || "/\\<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = safe.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let end = safe
        .char_indices()
        .take_while(|(i, c)| i + c.len_utf8() <= 140)
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    safe[..end].trim_end_matches([' ', '.']).to_owned()
}

struct Staging(PathBuf);

impl std::ops::Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unchanged(drop: &Drop) -> bool {
    let fresh = snapshot(&drop.root, drop.path.clone(), drop.kind);
    !fresh.incomplete
        && fresh.files.is_ok()
        && fresh.revision == drop.revision
        && !writer_open(&fresh)
}

// On Linux, also catch writers the server can see that are open but idle.
// The quiet window and fingerprints cover remote or inaccessible writers.
pub(super) fn writer_open(drop: &Drop) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(files) = &drop.files else { return false };
        let paths: HashSet<&Path> = files.iter().map(|file| file.source.as_path()).collect();
        let Ok(processes) = fs::read_dir("/proc") else {
            return false;
        };
        for process in processes.flatten().filter(|p| {
            p.file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
        }) {
            let Ok(descriptors) = fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for fd in descriptors.flatten() {
                let Ok(target) = fs::read_link(fd.path()) else {
                    continue;
                };
                if !paths.contains(target.as_path()) {
                    continue;
                }
                let Ok(info) =
                    fs::read_to_string(process.path().join("fdinfo").join(fd.file_name()))
                else {
                    continue;
                };
                let flags = info
                    .lines()
                    .find_map(|line| line.strip_prefix("flags:"))
                    .and_then(|s| u32::from_str_radix(s.trim(), 8).ok());
                if flags.is_some_and(|bits| bits & libc::O_ACCMODE as u32 != 0) {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn publish(
    drop: &Drop,
    tracks: Vec<Track>,
    metadata: &Metadata,
) -> Result<(), PublishError> {
    let artist = component(&metadata.artist);
    let title = component(&metadata.title);
    if artist.is_empty()
        || title.is_empty()
        || artist.eq_ignore_ascii_case(INBOX)
        || artist.starts_with("@eaDir")
        || title.starts_with("@eaDir")
    {
        return Err(PublishError::Review(
            "The title or creator can’t be used as a library folder name".into(),
        ));
    }
    if !unchanged(drop) {
        return Err(PublishError::Changed);
    }
    let artist_dir = drop.root.join(&artist);
    let destination = artist_dir.join(&title);
    let archive = drop.root.join(INBOX).join(ARCHIVE);
    directory(&archive)?;
    let backup = archive.join(format!("{}-{}", drop.id, drop.revision));
    directory(&backup)?;
    let original = backup.join(drop.path.file_name().unwrap_or_default());
    directory(&artist_dir)?;
    if destination.symlink_metadata().is_ok() {
        let prior = destination.is_dir()
            && !destination.is_symlink()
            && manifest(&destination)
                .is_some_and(|m| m.id == drop.id && m.revision == drop.revision);
        if !prior {
            return Err(PublishError::Review(format!(
                "The library already contains {}. Choose a distinct title or remove the duplicate from the inbox.",
                destination.display()
            )));
        }
    } else {
        let work = drop.root.join(WORK);
        directory(&work)?;
        let stage = work.join(&drop.id);
        // The single intake worker owns this staging tree. Its presence can only
        // mean the last copy stopped before publishing.
        if stage.symlink_metadata().is_ok() {
            fs::remove_dir_all(&stage)?;
        }
        fs::create_dir(&stage)?;
        let stage = Staging(stage);
        let files = drop
            .files
            .as_ref()
            .map_err(|e| PublishError::Review(e.clone()))?;
        for file in files.iter().filter(|f| !f.audio) {
            if file.relative == Path::new(MANIFEST) || file.relative == Path::new(INFO) {
                return Err(PublishError::Review(format!(
                    "Rename the reserved sidecar {} in the inbox first",
                    file.relative.display()
                )));
            }
            let to = stage.0.join(&file.relative);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            copy(&file.source, &to)?;
        }
        let multi_disc = tracks.iter().any(|t| t.disc > 1);
        for track in tracks {
            let number = if multi_disc {
                format!("{:02}-{:02}", track.disc, track.number)
            } else {
                format!("{:02}", track.number)
            };
            let label = component(&track.title);
            let name = if label.is_empty() {
                format!("{number}.{}", ext(&track.source))
            } else {
                format!("{number} - {label}.{}", ext(&track.source))
            };
            let path = stage.0.join(name);
            copy(&track.source, &path)?;
            let tags = TagChanges {
                title: (!track.title.is_empty()).then_some(track.title),
                album: Some(metadata.title.clone()),
                album_artist: Some(metadata.artist.clone()),
                artist: (drop.kind == Kind::Audiobook || !track.has_artist)
                    .then(|| metadata.artist.clone()),
                track: Some(track.number.into()),
                disc: Some(track.disc.into()),
                year: metadata.year.map(|y| y.to_string()),
                ..Default::default()
            };
            write_tags(&path, &tags).map_err(PublishError::Review)?;
            let file = File::open(&path)?;
            let written = read_file(&path, file.metadata()?.len(), 0);
            if written.duration_ms == 0
                || fold(&written.album) != fold(&metadata.title)
                || written.album_artists.is_empty()
            {
                return Err(PublishError::Review(format!(
                    "Couldn’t verify the audio tags on {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )));
            }
            file.sync_all()?;
        }
        write_metadata(&stage.0, drop, metadata)?;
        if !unchanged(drop) {
            return Err(PublishError::Changed);
        }
        rename_new(&stage.0, &destination)?;
    }
    // Recovering an interrupted import with a published manifest only has
    // to archive the unchanged source. Never remove or retag the originals.
    if !unchanged(drop) {
        return Err(PublishError::Changed);
    }
    rename_new(&drop.path, &original)?;
    Ok(())
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(to)?;
    io::copy(&mut source, &mut output)?;
    output.sync_all()
}

fn write_metadata(folder: &Path, drop: &Drop, metadata: &Metadata) -> io::Result<()> {
    let mut file = File::create(folder.join(INFO))?;
    writeln!(
        file,
        "Title: {}\n{}: {}",
        line(&metadata.title),
        if drop.kind == Kind::Audiobook {
            "Written by"
        } else {
            "Artist"
        },
        line(&metadata.artist)
    )?;
    if !metadata.narrator.is_empty() {
        writeln!(file, "Read By: {}", line(&metadata.narrator))?;
    }
    if let Some(year) = metadata.year {
        writeln!(file, "Year: {year}")?;
    }
    if let Some(age) = metadata.minimum_age {
        writeln!(file, "Minimum Age: {age}")?;
    }
    if !metadata.source.is_empty() {
        writeln!(file, "Source: {}", line(&metadata.source))?;
    }
    if let Some(url) = &metadata.source_url {
        writeln!(file, "Source URL: {}", line(url))?;
    }
    if !metadata.synopsis.is_empty() {
        writeln!(
            file,
            "\nBook Description\n================\n{}",
            metadata.synopsis
        )?;
    }
    file.sync_all()?;
    let file = File::create(folder.join(MANIFEST))?;
    serde_json::to_writer_pretty(
        &file,
        &Published {
            id: drop.id.clone(),
            revision: drop.revision.clone(),
            metadata: metadata.clone(),
        },
    )?;
    file.sync_all()?;
    File::open(folder)?.sync_all()
}

fn line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        let source = CString::new(from.as_os_str().as_encoded_bytes())?;
        let target = CString::new(to.as_os_str().as_encoded_bytes())?;
        // Both filenames are NUL-terminated and live for the syscall.
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        if to.symlink_metadata().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Import destination already exists",
            ));
        }
        fs::rename(from, to)?;
    }
    if let Some(parent) = to.parent() {
        File::open(parent)?.sync_all()?;
    }
    if let Some(parent) = from.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}
