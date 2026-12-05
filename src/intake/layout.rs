//! How a drop is laid out: which folders are single books or albums, and what
//! their folder names say (series, position, year) when the tags don't.
//!
//! A drop can be one release, or a tree such as `Author/Series/03 - Title/`.
//! A folder holding audio files directly is one release, and so is a folder
//! whose audio is only in disc folders (`CD1`, `Disc 2`, `Part 3`). Any other
//! folder is looked through for releases. Folders without audio, such as a
//! folder of ebooks beside the audiobooks, are left alone.

use crate::library::{Format, fold};
use std::fs;
use std::path::{Path, PathBuf};

fn hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(Format::from_ext)
        .is_some()
}

/// Whether there's audio anywhere under `dir`.
pub(super) fn has_audio(dir: &Path) -> bool {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if hidden(&path) {
                continue;
            }
            match entry.file_type() {
                Ok(t) if t.is_dir() => pending.push(path),
                Ok(t) if t.is_file() && is_audio(&path) => return true,
                _ => {}
            }
        }
    }
    false
}

/// `CD1`, `Disc 02`, `Disk 1 of 2`, `Part 3`, or just `2`.
fn disc_folder(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    let rest = ["disc", "disk", "cd", "part", "pt"]
        .iter()
        .find_map(|p| name.strip_prefix(p))
        .unwrap_or(&name)
        .trim_start_matches([' ', '_', '-', '.']);
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let after = rest[digits..].trim();
    after.is_empty()
        || after.strip_prefix("of").is_some_and(|n| {
            let n = n.trim();
            !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
        })
}

/// The releases in `dir`, deepest first in name order. Empty when there's no
/// audio at all. A folder that can't be read is returned as it is, so the
/// error shows up when it's inspected.
pub(super) fn releases(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![dir.to_path_buf()];
    };
    let mut direct_audio = false;
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if hidden(&path) {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() => folders.push(path),
            Ok(t) if t.is_file() && is_audio(&path) => direct_audio = true,
            _ => {}
        }
    }
    if direct_audio {
        return vec![dir.to_path_buf()];
    }
    folders.sort();
    folders.retain(|f| has_audio(f));
    if folders.is_empty() {
        return vec![];
    }
    if folders.iter().all(|f| {
        f.file_name()
            .is_some_and(|n| disc_folder(&n.to_string_lossy()))
    }) {
        return vec![dir.to_path_buf()];
    }
    folders.iter().flat_map(|f| releases(f)).collect()
}

/// What a release folder's name and the folders around it say.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Named {
    pub title: String,
    pub year: Option<u16>,
    pub series: String,
    pub part: Option<u16>,
}

/// `(Long Earth 02) The Long War` → series "Long Earth", part 2, title.
fn bracketed_series(text: &str) -> Option<(String, u16, String)> {
    let inner = text.strip_prefix('(')?;
    let (inside, title) = inner.split_once(')')?;
    let (series, number) = inside.trim().rsplit_once(' ')?;
    let part = number.parse().ok()?;
    let title = title.trim();
    (!series.trim().is_empty() && !title.is_empty())
        .then(|| (series.trim().to_owned(), part, title.to_owned()))
}

/// A leading number and the separator after it: `34 - Thud!`, `2012- Title`, `99-Title`.
fn numbered(text: &str) -> Option<(u16, String)> {
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let rest = text[digits..].trim_start();
    let rest = rest.strip_prefix(['-', '.', '_'])?.trim();
    let n = text[..digits].parse().ok()?;
    (!rest.is_empty()).then(|| (n, rest.to_owned()))
}

/// A series folder's name without a range of book numbers: `The Long Earth 1-5`.
fn series_name(folder: &str) -> String {
    let folder = folder.trim();
    if let Some((name, range)) = folder.rsplit_once(' ')
        && range.split_once('-').is_some_and(|(a, b)| {
            !a.is_empty() && !b.is_empty() && a.chars().chain(b.chars()).all(|c| c.is_ascii_digit())
        })
    {
        return name.trim().to_owned();
    }
    folder.to_owned()
}

/// Read a release folder's name. `context` holds the folders between the inbox
/// and the release (for example `["Terry Pratchett", "Discworld"]`); the first
/// is taken to be the creator, the last the series.
pub(super) fn name(folder: &str, context: &[String]) -> Named {
    let mut named = Named::default();
    let mut title = folder.trim().to_owned();
    if let Some((series, part, rest)) = bracketed_series(&title) {
        named.series = series;
        named.part = Some(part);
        title = rest;
    } else if let Some((n, rest)) = numbered(&title) {
        if (1900..=2099).contains(&n) {
            named.year = Some(n);
        } else if context.len() >= 2 {
            // A numbered folder inside a folder inside the creator's folder is
            // a place in a series. Directly in the creator's folder, the number
            // is just for ordering.
            named.series = series_name(&context[context.len() - 1]);
            named.part = Some(n);
        }
        title = rest;
    }
    // "Snuff - Terry Pratchett": drop the creator when the folder repeats it.
    if let Some(creator) = context.first()
        && let Some((t, who)) = title.rsplit_once(" - ")
        && fold(who) == fold(creator)
    {
        title = t.trim().to_owned();
    }
    named.title = title;
    named
}

/// Tidy a title from the tags: drop "(Unabridged)" and a series prefix that
/// the folders already supply ("Discworld 34 - Thud!", "(Long Earth 02) The
/// Long War").
pub(super) fn tag_title(tag: &str, series: &str) -> String {
    let mut title = tag.trim().to_owned();
    for marker in ["(Unabridged)", "[Unabridged]", "(unabridged)"] {
        title = title.replace(marker, "");
    }
    title = title.trim().to_owned();
    if let Some((_, _, rest)) = bracketed_series(&title) {
        return rest;
    }
    if !series.is_empty() {
        let folded = fold(&title);
        let prefix = fold(series);
        if folded.starts_with(&prefix)
            && let Some(at) = title.find(" - ")
            && fold(&title[..at])
                .trim_start_matches(&prefix)
                .trim()
                .chars()
                .all(|c| c.is_ascii_digit() || c == ' ')
        {
            return title[at + 3..].trim().to_owned();
        }
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names() {
        let pratchett = ctx(&["Terry Pratchett"]);
        let discworld = ctx(&["Terry Pratchett", "Discworld"]);
        assert_eq!(
            name("34 - Thud!", &discworld),
            Named {
                title: "Thud!".into(),
                year: None,
                series: "Discworld".into(),
                part: Some(34)
            }
        );
        assert_eq!(
            name("39 - Snuff - Terry Pratchett", &discworld).title,
            "Snuff"
        );
        assert_eq!(
            name("1981 - Strata", &pratchett),
            Named {
                title: "Strata".into(),
                year: Some(1981),
                series: String::new(),
                part: None
            }
        );
        assert_eq!(
            name("2012- A Blink of the Screen", &pratchett).year,
            Some(2012)
        );
        let poo = name("99-World Of Poo", &pratchett);
        assert_eq!(
            (poo.title.as_str(), poo.part, poo.series.as_str()),
            ("World Of Poo", None, "")
        );
        let long = name(
            "(Long Earth 02) The Long War",
            &ctx(&["Terry Pratchett", "The Long Earth 1-5"]),
        );
        assert_eq!(
            (long.title.as_str(), long.series.as_str(), long.part),
            ("The Long War", "Long Earth", Some(2))
        );
        assert_eq!(name("07 - Pyramids", &ctx(&["Discworld"])).series, "");
        assert_eq!(series_name("The Long Earth 1-5"), "The Long Earth");
    }

    #[test]
    fn tag_titles() {
        assert_eq!(tag_title("Discworld 34 - Thud!", "Discworld"), "Thud!");
        assert_eq!(
            tag_title("(Long Earth 02) The Long War", "Long Earth"),
            "The Long War"
        );
        assert_eq!(
            tag_title("A Blink of the Screen (Unabridged)", ""),
            "A Blink of the Screen"
        );
        assert_eq!(tag_title("Discworld - The Art", "Discworld"), "The Art");
        assert_eq!(tag_title("Snuff", "Discworld"), "Snuff");
    }

    #[test]
    fn discs() {
        for yes in ["CD1", "Disc 02", "disk 1 of 2", "Part 3", "2"] {
            assert!(disc_folder(yes), "{yes}");
        }
        for no in [
            "34 - Thud!",
            "Discworld",
            "The Long Earth books",
            "1981 - Strata",
        ] {
            assert!(!disc_folder(no), "{no}");
        }
    }

    #[test]
    fn finds_releases_in_a_tree() {
        let root = std::env::temp_dir().join(format!("trill-layout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for file in [
            "Author/Series/01 - One/a.mp3",
            "Author/Series/02 - Two/CD1/a.mp3",
            "Author/Series/02 - Two/CD2/a.mp3",
            "Author/Series/cover.jpg",
            "Author/1990 - Alone/a.mp3",
            "Author/Ebooks/book.epub",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
        let found: Vec<_> = releases(&root.join("Author"))
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            found,
            [
                "Author/1990 - Alone",
                "Author/Series/01 - One",
                "Author/Series/02 - Two"
            ]
        );
        assert!(releases(&root.join("Author/Ebooks")).is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
