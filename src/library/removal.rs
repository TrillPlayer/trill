use crate::{
    config::Config,
    library::{Kind, Library},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct FileMove {
    original: PathBuf,
    recovered: PathBuf,
}

/// The file map a removed album's folder carries.
pub const RESTORE: &str = "restore.json";

static REMOVAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub fn move_album(
    lib: &Library,
    cfg: &Config,
    id: u32,
) -> Result<(PathBuf, String, usize), String> {
    let _remove = REMOVAL.lock();
    let album = lib
        .album(id)
        .filter(|a| a.kind == Kind::Music)
        .ok_or("Music album not found")?;
    if album.dir_id.is_none() {
        return Err("Singletons cannot be removed as one album".into());
    }
    let mut tracks = lib.tracks_info(&lib.album_track_ids(id));
    if tracks.is_empty() {
        return Err("This album has no indexed files".into());
    }
    let roots: Vec<_> = cfg
        .library
        .music_dirs
        .iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect();
    let library_roots: Vec<_> = roots
        .iter()
        .cloned()
        .chain(
            cfg.library
                .audiobook_dirs
                .iter()
                .filter_map(|p| fs::canonicalize(p).ok()),
        )
        .collect();
    let destination = cfg
        .library
        .deleted_albums_dir
        .clone()
        .unwrap_or_else(|| cfg.data_dir.join("removed-albums"));

    // Resolve all paths before moving anything. Preserve relative paths even for
    // an album spread across several library roots or shared with other albums.
    let place = |canonical: PathBuf| -> Result<(PathBuf, PathBuf), String> {
        let (index, relative) = roots
            .iter()
            .enumerate()
            .filter_map(|(i, root)| canonical.strip_prefix(root).ok().map(|p| (i, p)))
            .max_by_key(|(i, _)| roots[*i].components().count())
            .ok_or("An album file is outside the configured music folders")?;
        let relative = PathBuf::from(format!("library-{}", index + 1)).join(relative);
        Ok((canonical, relative))
    };
    let mut originals = BTreeSet::new();
    for track in tracks.drain(..) {
        if !fs::symlink_metadata(&track.path).is_ok_and(|m| m.file_type().is_file()) {
            return Err("An album file is missing or is not a regular file".into());
        }
        let canonical = fs::canonicalize(&track.path).map_err(|e| e.to_string())?;
        originals.insert(place(canonical)?);
    }
    // The songs' lyrics and other files named after them go too, and so does
    // everything else (covers, notes) in a folder the album has to itself, so
    // the folder doesn't linger and block a later reimport.
    let songs: BTreeSet<PathBuf> = originals.iter().map(|(path, _)| path.clone()).collect();
    let folders: BTreeSet<PathBuf> = songs.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
    for folder in &folders {
        let Ok(entries) = fs::read_dir(folder) else { continue };
        let files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.path())
            .collect();
        let own_folder = files.iter().all(|f| !is_audio(f) || songs.contains(f));
        for file in files {
            if songs.contains(&file) || is_audio(&file) {
                continue;
            }
            let named_after_a_song = songs.iter().any(|song| {
                song.parent() == file.parent() && song.file_stem() == file.file_stem()
            });
            if own_folder || named_after_a_song {
                originals.insert(place(file)?);
            }
        }
    }
    // Avoid creating subdirectories or moving files back into a scanned root.
    let parent = destination
        .ancestors()
        .find_map(|p| fs::canonicalize(p).ok())
        .ok_or("Invalid removed-albums directory")?;
    if library_roots.iter().any(|p| parent.starts_with(p)) {
        return Err("The removed-albums directory must be outside the library folders".into());
    }
    fs::create_dir_all(&destination).map_err(|e| e.to_string())?;
    let destination = fs::canonicalize(&destination).map_err(|e| e.to_string())?;
    if library_roots
        .iter()
        .any(|root| destination.starts_with(root))
    {
        return Err("The removed-albums directory must be outside the library folders".into());
    }
    let stem: String = album
        .title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(70)
        .collect();
    let folder = destination.join(format!(
        "{}-{id}-{:016x}",
        stem.trim_matches('_'),
        fastrand::u64(..)
    ));
    fs::create_dir(&folder).map_err(|e| e.to_string())?;
    let moves: Vec<_> = originals
        .into_iter()
        .map(|(original, relative)| FileMove {
            original,
            recovered: folder.join(relative),
        })
        .collect();
    {
        let mut manifest =
            fs::File::create(folder.join("restore.json")).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut manifest, &moves).map_err(|e| e.to_string())?;
        manifest.sync_all().map_err(|e| e.to_string())?;
    }
    for (index, file) in moves.iter().enumerate() {
        if let Err(error) = move_file(&file.original, &file.recovered) {
            let mut rolled_back = true;
            for file in moves[..index].iter().rev() {
                rolled_back &= move_file(&file.recovered, &file.original).is_ok();
            }
            return Err(if rolled_back {
                format!("Album move failed and moved files were put back: {error}")
            } else {
                format!(
                    "Album move was interrupted. Use the file map at {}: {error}",
                    folder.display()
                )
            });
        }
    }
    for emptied in &folders {
        let _ = fs::remove_dir(emptied);
    }
    // The album leaves the library at once, not at the next scan.
    let gone = lib.album_track_ids(id);
    let roots: Vec<(PathBuf, Kind)> = cfg.library.music_dirs.iter().map(|p| (fs::canonicalize(p).unwrap_or_else(|_| p.clone()), Kind::Music))
        .chain(cfg.library.audiobook_dirs.iter().map(|p| (fs::canonicalize(p).unwrap_or_else(|_| p.clone()), Kind::Audiobook)))
        .collect();
    match lib.db.write(|c| super::scan::apply(c, &roots, Vec::new(), &gone)) {
        Ok(()) => lib.bump_generation(),
        Err(error) => tracing::warn!("removed album {id} is still listed until the next scan: {error}"),
    }
    Ok((folder, album.title, moves.len()))
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(crate::library::Format::from_ext)
        .is_some()
}

/// Restore manifests can arrive in an inbox. Validate both ends, including
/// every existing intermediate component and dangling links.
pub(crate) fn plain_descendant(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else { return false };
    if relative.as_os_str().is_empty() || !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let mut current = root.to_owned();
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else { return false };
        current.push(name);
        match current.symlink_metadata() {
            Ok(meta) if !meta.is_symlink() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }
    true
}

pub(crate) fn read_manifest(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    const MAX: u64 = 4 << 20;
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("Missing or unsafe restore manifest".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path).and_then(|file| file.take(MAX + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX { return Err("Restore manifest too large".into()); }
    Ok(bytes)
}

/// Put a removed album's files back where they were, from the file map in
/// `folder` (a removed album's folder, wherever it has been moved since).
/// Nothing moves unless every file can go back. Returns how many did.
pub fn restore_album(cfg: &Config, folder: &Path) -> Result<usize, String> {
    let _restore = REMOVAL.lock();
    let map = read_manifest(&folder.join(RESTORE))?;
    let moves: Vec<FileMove> =
        serde_json::from_slice(&map).map_err(|e| format!("{RESTORE} can't be read: {e}"))?;
    let roots: Vec<_> = cfg
        .library
        .music_dirs
        .iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect();
    let mut plan = Vec::new();
    for file in &moves {
        // The map names the folder where the album was first put; find each
        // file by its place under that folder instead.
        let relative: PathBuf = file
            .recovered
            .components()
            .skip_while(|c| !c.as_os_str().to_string_lossy().starts_with("library-"))
            .collect();
        let safe = |p: &Path| p.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::RootDir));
        if relative.as_os_str().is_empty() || !safe(&relative) || !safe(&file.original) {
            return Err(format!("{RESTORE} has an unexpected path: {}", file.recovered.display()));
        }
        if !roots.iter().any(|root| plain_descendant(root, &file.original)) {
            return Err(format!("{} isn't in a music folder", file.original.display()));
        }
        let source = folder.join(&relative);
        if !plain_descendant(folder, &source) {
            return Err("Unsafe path in restore folder".into());
        }
        let here = source.symlink_metadata().is_ok_and(|m| m.is_file());
        let back = file.original.symlink_metadata().is_ok();
        match (here, back) {
            (true, false) => plan.push((source, file.original.clone())),
            (false, true) => {} // already back
            (true, true) => return Err(format!("{} is already in the library", file.original.display())),
            (false, false) => return Err(format!("{} is missing", source.display())),
        }
    }
    for (index, (source, original)) in plan.iter().enumerate() {
        if let Err(error) = move_file(source, original) {
            for (source, original) in plan[..index].iter().rev() {
                let _ = move_file(original, source);
            }
            return Err(format!("Couldn't put {} back: {error}", original.display()));
        }
    }
    let _ = fs::remove_file(folder.join(RESTORE));
    remove_empty(folder);
    Ok(plan.len())
}

/// Remove `dir` and the folders in it if they hold no files.
fn remove_empty(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty(&entry.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

pub(crate) fn move_file(source: &Path, destination: &Path) -> io::Result<()> {
    if !source.symlink_metadata()?.is_file() {
        return Err(io::Error::other("source must be a regular file"));
    }
    if destination.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination file already exists",
        ));
    }
    fs::create_dir_all(
        destination
            .parent()
            .ok_or_else(|| io::Error::other("missing destination parent"))?,
    )?;
    match crate::intake::rename_exclusive(source, destination) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            let mut input = fs::File::open(source)?;
            let mut output = fs::File::options().write(true).create_new(true).open(destination)?;
            let copied = (|| {
                io::copy(&mut input, &mut output)?;
                output.set_permissions(input.metadata()?.permissions())?;
                output.sync_all()?;
                fs::remove_file(source)
            })();
            if copied.is_err() {
                let _ = fs::remove_file(destination);
            }
            copied
        }
        Err(e) => Err(e),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn restore_cannot_follow_links_or_clobber_files() {
        let root = std::env::temp_dir().join(crate::security::random_hex(16));
        fs::create_dir(&root).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(root.parent().unwrap(), &link).unwrap();
        assert!(!plain_descendant(&root, &link.join("song")));
        assert!(!plain_descendant(&root, &root.join("missing/../song")));
        assert!(plain_descendant(&root, &root.join("missing/song")));
        let source = root.join("song");
        fs::write(&source, b"audio").unwrap();
        assert!(move_file(&source, &link).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"audio");
        fs::remove_dir_all(&root).unwrap();
    }
}
