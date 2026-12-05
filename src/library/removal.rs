use crate::{
    config::Config,
    library::{Kind, Library},
};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
struct FileMove {
    original: PathBuf,
    recovered: PathBuf,
}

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
    let mut originals = BTreeSet::new();
    for track in tracks.drain(..) {
        if !fs::symlink_metadata(&track.path).is_ok_and(|m| m.file_type().is_file()) {
            return Err("An album file is missing or is not a regular file".into());
        }
        let canonical = fs::canonicalize(&track.path).map_err(|e| e.to_string())?;
        let (index, relative) = roots
            .iter()
            .enumerate()
            .filter_map(|(i, root)| canonical.strip_prefix(root).ok().map(|p| (i, p)))
            .max_by_key(|(i, _)| roots[*i].components().count())
            .ok_or("An album file is outside the configured music folders")?;
        let relative = PathBuf::from(format!("library-{}", index + 1)).join(relative);
        originals.insert((canonical, relative));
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
    Ok((folder, album.title, moves.len()))
}

fn move_file(source: &Path, destination: &Path) -> io::Result<()> {
    if destination.try_exists()? {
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
    match fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            let copied = (|| {
                fs::copy(source, destination)?;
                fs::File::open(destination)?.sync_all()?;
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
