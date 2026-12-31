//! The soundboard's sounds: audio files under `soundboard` in the data
//! directory, one folder to a group, each called what its button says. They
//! are the install's own; Trill comes with none.

use std::path::{Path, PathBuf};

const TYPES: &[&str] = &["mp3", "m4a", "ogg", "opus", "flac", "wav"];
/// More than anyone could find a button among.
const MAX: usize = 500;

pub struct Clip {
    /// Its path within the folder, which is also what a sender asks for.
    pub id: String,
    /// Empty for a file outside any group.
    pub group: String,
    pub name: String,
    path: PathBuf,
}

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("soundboard")
}

/// Every sound, by group and then name.
pub fn list(dir: &Path) -> Vec<Clip> {
    let mut clips = vec![];
    for (name, path) in entries(dir) {
        if path.is_dir() {
            for (file, path) in entries(&path) {
                clips.extend(clip(&name, &file, path));
            }
        } else {
            clips.extend(clip("", &name, path));
        }
    }
    clips.sort_by_cached_key(|c| (c.group.to_lowercase(), c.name.to_lowercase(), c.id.clone()));
    clips.truncate(MAX);
    clips
}

/// The sound `id`, as it is on disk. Only ever one that is listed, so an id
/// can't reach another file.
pub fn read(dir: &Path, id: &str) -> Result<(String, Vec<u8>), String> {
    let clip = list(dir).into_iter().find(|c| c.id == id).ok_or("That sound isn't on the soundboard any more")?;
    let unreadable = |_| format!("Trill couldn't read “{}”", clip.name);
    if clip.path.metadata().map_err(unreadable)?.len() > super::MAX_CLIP as u64 {
        return Err(format!("“{}” is too big: sounds can be up to {} MB", clip.name, super::MAX_CLIP >> 20));
    }
    let bytes = std::fs::read(&clip.path).map_err(unreadable)?;
    Ok((clip.name, bytes))
}

fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    std::fs::read_dir(dir).into_iter().flatten().flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .filter(|(name, _)| !name.starts_with('.'))
        .collect()
}

fn clip(group: &str, file: &str, path: PathBuf) -> Option<Clip> {
    let (name, kind) = file.rsplit_once('.')?;
    if !TYPES.contains(&kind.to_ascii_lowercase().as_str()) || !path.is_file() { return None; }
    let id = if group.is_empty() { file.to_string() } else { format!("{group}/{file}") };
    Some(Clip { id, group: group.into(), name: name.into(), path })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_groups_and_reads_only_what_is_listed() {
        let data = std::env::temp_dir().join(format!("trill-clips-{}", crate::security::random_hex(8)));
        let dir = dir(&data);
        assert!(list(&dir).is_empty());
        std::fs::create_dir_all(dir.join("Horns/deeper")).unwrap();
        for file in ["Horns/Sad.mp3", "Horns/air.WAV", "Horns/notes.txt", "Horns/.hidden.mp3", "Horns/deeper/no.mp3", "Loose.ogg", "../secret.mp3"] {
            std::fs::write(dir.join(file), b"x").unwrap();
        }
        let found: Vec<_> = list(&dir).into_iter().map(|c| (c.group, c.name, c.id)).collect();
        let want = [("", "Loose", "Loose.ogg"), ("Horns", "air", "Horns/air.WAV"), ("Horns", "Sad", "Horns/Sad.mp3")];
        assert_eq!(found, want.map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())));
        assert_eq!(read(&dir, "Horns/Sad.mp3").unwrap(), ("Sad".to_string(), b"x".to_vec()));
        for id in ["../secret.mp3", "Horns/../../secret.mp3", "Horns/notes.txt", "Horns/deeper/no.mp3", "Horns", ""] {
            assert!(read(&dir, id).is_err(), "{id}");
        }
        std::fs::File::create(dir.join("Loose.ogg")).unwrap().set_len(super::super::MAX_CLIP as u64 + 1).unwrap();
        assert!(read(&dir, "Loose.ogg").unwrap_err().contains("too big"));
        std::fs::remove_dir_all(data).unwrap();
    }
}
