//! The media library: a compact, immutable, in-memory index.
//!
//! Design goals:
//! * **Small**: every string lives once in a single interned pool; entities are
//!   fixed-size structs of `u32` ids; relations are CSR (offsets + flat array).
//!   Roughly ~150 bytes per track all-in.
//! * **Fast**: browse/sort orders are precomputed; search is a linear scan over
//!   pre-folded ASCII keys (sub-millisecond for 100k tracks); no locks on the
//!   read path (the whole library is swapped atomically after a scan).
//! * **Stable ids**: track/album/artist/genre ids survive rescans so that
//!   playlists, favourites and remote apps keep working.

//! The previous in-memory library format, kept only to import an existing
//! `library.bin` into SQLite on upgrade.
#![allow(dead_code)]

pub mod build;
pub mod query;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub type StrId = u32;
pub type TrackId = u32;
pub type AlbumId = u32;
pub type ArtistId = u32;
pub type GenreId = u32;
pub type DirId = u32;

pub const NONE: u32 = u32::MAX;

/// String pool. Id 0 is always the empty string.
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Interner {
    data: String,
    ends: Vec<u32>,
}

impl Interner {
    pub fn new() -> Self {
        Interner { data: String::new(), ends: vec![0] }
    }
    #[inline]
    pub fn get(&self, id: StrId) -> &str {
        let id = id as usize;
        if id == 0 || id >= self.ends.len() {
            return "";
        }
        &self.data[self.ends[id - 1] as usize..self.ends[id] as usize]
    }
    pub fn push(&mut self, s: &str) -> StrId {
        if s.is_empty() {
            return 0;
        }
        self.data.push_str(s);
        self.ends.push(self.data.len() as u32);
        (self.ends.len() - 1) as StrId
    }
    pub fn shrink(&mut self) {
        self.data.shrink_to_fit();
        self.ends.shrink_to_fit();
    }
    pub fn heap_bytes(&self) -> usize {
        self.data.capacity() + self.ends.capacity() * 4
    }
}

/// Compressed sparse rows: `rows[i]` = `values[offsets[i]..offsets[i+1]]`.
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Csr {
    offsets: Vec<u32>,
    values: Vec<u32>,
}

impl Csr {
    pub fn from_lists(lists: Vec<Vec<u32>>) -> Self {
        let mut offsets = Vec::with_capacity(lists.len() + 1);
        let total: usize = lists.iter().map(|l| l.len()).sum();
        let mut values = Vec::with_capacity(total);
        offsets.push(0);
        for l in lists {
            values.extend_from_slice(&l);
            offsets.push(values.len() as u32);
        }
        Csr { offsets, values }
    }
    #[inline]
    pub fn row(&self, i: u32) -> &[u32] {
        let i = i as usize;
        if i + 1 >= self.offsets.len() {
            return &[];
        }
        &self.values[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }
    pub fn heap_bytes(&self) -> usize {
        (self.offsets.capacity() + self.values.capacity()) * 4
    }
}

pub use crate::library::Format;

pub mod flags {
    pub const EXPLICIT: u8 = 1;
    pub const CLEAN: u8 = 2;
    pub const COMPILATION: u8 = 4;
    pub const REMOVED: u8 = 8;
}

/// Replay gain in hundredths of a dB; `RG_NONE` when absent.
pub const RG_NONE: i16 = i16::MIN;

#[derive(Serialize, Deserialize, Clone)]
pub struct Track {
    pub dir: DirId,
    pub file: StrId,
    pub title: StrId,
    pub fold: StrId,
    pub album: AlbumId,
    pub track_no: u16,
    pub disc: u16,
    pub year: u16,
    pub bits: u8,
    pub channels: u8,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bitrate_kbps: u16,
    pub rg_track: i16,
    pub rg_album: i16,
    pub format: Format,
    pub flags: u8,
    pub size: u64,
    pub mtime: i64,
    pub added: u32,
}

impl Track {
    pub fn removed(&self) -> bool {
        self.flags & flags::REMOVED != 0
    }
    pub fn explicit(&self) -> bool {
        self.flags & flags::EXPLICIT != 0
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Album {
    pub title: StrId,
    pub fold: StrId,
    pub sort: StrId,
    pub artist: ArtistId,
    pub year: u16,
    pub discs: u16,
    pub compilation: bool,
    pub explicit: bool,
    pub dir: DirId,
    pub added: u32,
    pub duration_ms: u32,
    pub artist_from_tag: bool,
    pub title_from_tag: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Artist {
    pub name: StrId,
    pub fold: StrId,
    pub sort: StrId,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Genre {
    pub name: StrId,
    pub fold: StrId,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Dir {
    pub parent: DirId,
    pub name: StrId,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Library {
    pub generation: u64,
    pub scanned_at: i64,
    pub strings: Interner,
    pub roots: Vec<DirId>,
    pub dirs: Vec<Dir>,
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub genres: Vec<Genre>,
    /// Id of the synthetic "Various Artists" artist.
    pub various: ArtistId,

    // track -> X
    pub track_artists: Csr,
    pub track_genres: Csr,
    pub track_composers: Csr,
    // X -> tracks / albums
    pub album_tracks: Csr,
    pub artist_albums: Csr,
    pub artist_tracks: Csr,
    pub genre_albums: Csr,
    pub genre_tracks: Csr,
    pub dir_children: Csr,
    pub dir_tracks: Csr,
    // precomputed browse orders
    pub albums_by_title: Vec<AlbumId>,
    pub artists_by_name: Vec<ArtistId>,
    /// Artists that are album artists or track artists (excludes composer-only).
    pub artists_browse: Vec<ArtistId>,
    pub genres_by_name: Vec<GenreId>,
    pub tracks_by_title: Vec<TrackId>,
    pub live_tracks: u32,
}

impl Library {
    #[inline]
    pub fn s(&self, id: StrId) -> &str {
        self.strings.get(id)
    }

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.get(id as usize).filter(|t| !t.removed())
    }
    pub fn album(&self, id: AlbumId) -> Option<&Album> {
        self.albums.get(id as usize)
    }
    pub fn artist(&self, id: ArtistId) -> Option<&Artist> {
        self.artists.get(id as usize)
    }
    pub fn genre(&self, id: GenreId) -> Option<&Genre> {
        self.genres.get(id as usize)
    }

    pub fn dir_path(&self, mut id: DirId) -> PathBuf {
        let mut parts = Vec::new();
        while let Some(d) = self.dirs.get(id as usize) {
            parts.push(self.s(d.name));
            id = d.parent;
        }
        let mut p = PathBuf::new();
        for part in parts.iter().rev() {
            p.push(part);
        }
        p
    }

    pub fn track_path(&self, id: TrackId) -> Option<PathBuf> {
        let t = self.track(id)?;
        let mut p = self.dir_path(t.dir);
        p.push(self.s(t.file));
        Some(p)
    }

    pub fn track_title(&self, t: &Track) -> &str {
        let s = self.s(t.title);
        if s.is_empty() { self.s(t.file) } else { s }
    }

    pub fn track_artist_names(&self, id: TrackId) -> impl Iterator<Item = &str> {
        self.track_artists.row(id).iter().filter_map(move |a| self.artist(*a).map(|a| self.s(a.name)))
    }

    pub fn track_artist_joined(&self, id: TrackId) -> String {
        let v: Vec<&str> = self.track_artist_names(id).collect();
        v.join(", ")
    }

    pub fn track_genre_joined(&self, id: TrackId) -> String {
        let v: Vec<&str> = self
            .track_genres
            .row(id)
            .iter()
            .filter_map(|g| self.genre(*g).map(|g| self.s(g.name)))
            .collect();
        v.join(", ")
    }

    pub fn find_track_by_path(&self, path: &Path) -> Option<TrackId> {
        // Walk the dir tree from the matching root. Paths are short, so this is cheap.
        let parent = path.parent()?;
        let file = path.file_name()?.to_str()?;
        let dir = self.find_dir(parent)?;
        self.dir_tracks
            .row(dir)
            .iter()
            .copied()
            .find(|t| self.tracks.get(*t as usize).map(|t| self.s(t.file) == file).unwrap_or(false))
    }

    pub fn find_dir(&self, path: &Path) -> Option<DirId> {
        for &r in &self.roots {
            let root = PathBuf::from(self.s(self.dirs[r as usize].name));
            if let Ok(rest) = path.strip_prefix(&root) {
                let mut cur = r;
                'comp: for comp in rest.components() {
                    let name = comp.as_os_str().to_str()?;
                    for &c in self.dir_children.row(cur) {
                        if self.s(self.dirs[c as usize].name) == name {
                            cur = c;
                            continue 'comp;
                        }
                    }
                    return None;
                }
                return Some(cur);
            }
        }
        None
    }

    /// Approximate heap usage (bytes), for diagnostics.
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.strings.heap_bytes()
            + self.dirs.capacity() * size_of::<Dir>()
            + self.tracks.capacity() * size_of::<Track>()
            + self.albums.capacity() * size_of::<Album>()
            + self.artists.capacity() * size_of::<Artist>()
            + self.genres.capacity() * size_of::<Genre>()
            + [
                &self.track_artists,
                &self.track_genres,
                &self.track_composers,
                &self.album_tracks,
                &self.artist_albums,
                &self.artist_tracks,
                &self.genre_albums,
                &self.genre_tracks,
                &self.dir_children,
                &self.dir_tracks,
            ]
            .iter()
            .map(|c| c.heap_bytes())
            .sum::<usize>()
            + (self.albums_by_title.capacity()
                + self.artists_by_name.capacity()
                + self.artists_browse.capacity()
                + self.genres_by_name.capacity()
                + self.tracks_by_title.capacity())
                * 4
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("tmp");
        {
            let f = std::fs::File::create(&tmp)?;
            let mut w = std::io::BufWriter::with_capacity(1 << 20, f);
            w.write_all(MAGIC)?;
            bincode::serialize_into(&mut w, self).map_err(std::io::Error::other)?;
            w.flush()?;
        }
        std::fs::rename(tmp, path)
    }

    pub fn load(path: &Path) -> std::io::Result<Library> {
        let f = std::fs::File::open(path)?;
        let mut r = std::io::BufReader::with_capacity(1 << 20, f);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(std::io::Error::other("library cache version mismatch"));
        }
        bincode::deserialize_from(r).map_err(std::io::Error::other)
    }
}

use std::io::{Read, Write};
const MAGIC: &[u8; 8] = b"SQZLIB03";

/// Fold a string for searching / sorting: transliterate to ASCII, lowercase,
/// keep alphanumerics, collapse whitespace.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = true;
    let ascii: std::borrow::Cow<str> = if s.is_ascii() { s.into() } else { deunicode::deunicode(s).into() };
    for c in ascii.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            space = false;
        } else if !space && (c.is_whitespace() || c == '-' || c == '_' || c == '/' || c == '&' || c == '.' || c == ',') {
            out.push(' ');
            space = true;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Sort key: folded with leading articles removed.
pub fn sort_key(s: &str) -> String {
    let f = fold(s);
    for art in ["the ", "a ", "an ", "le ", "la ", "les ", "el ", "los ", "die ", "der "] {
        if let Some(rest) = f.strip_prefix(art)
            && !rest.is_empty() {
                return rest.to_string();
            }
    }
    f
}

/// A shared handle to the current library snapshot.

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folding() {
        assert_eq!(fold("  Björk — Hyperballad!! "), "bjork hyperballad");
        assert_eq!(sort_key("The Beatles"), "beatles");
        assert_eq!(sort_key("The"), "the");
        assert_eq!(fold("AC/DC"), "ac dc");
    }
    #[test]
    fn interner() {
        let mut i = Interner::new();
        let a = i.push("hello");
        let b = i.push("");
        let c = i.push("world");
        assert_eq!(i.get(a), "hello");
        assert_eq!(i.get(b), "");
        assert_eq!(i.get(c), "world");
    }
}
