//! Moving from Lyrion Music Server (LMS): read what an existing Lyrion
//! install knows and bring the useful parts into Trill. Used by the setup
//! wizard (`src/http/setup.rs`).
//!
//! Two ways to read it, giving the same [`Found`]:
//! - its files ([`files`]): the prefs folder (`server.prefs`,
//!   `favorites.opml`, each player's queue) and `persist.db` (play counts,
//!   ratings, last played). Lyrion needn't be running.
//! - a running Lyrion over its JSON-RPC API ([`remote`]), for a Lyrion on
//!   another machine. That can't see last-played dates or per-player presets.
//!
//! Lyrion names files by the paths *it* sees. In Docker those differ from
//! the real ones (`/library/music` inside, `/host/music` outside), so
//! every path goes through the folder mapping the person confirms, which
//! starts from the container's volume list when one is found.
//!
//! [`import`] writes it all, and is safe to run twice: favourites and
//! playlists already there aren't added again, and play stats only fill
//! gaps.

pub mod files;
pub mod import;
pub mod remote;
pub mod yaml;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Everything read from a Lyrion install, before anything is imported.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Found {
    /// Where it came from, in words: "files in /host/config/prefs".
    pub source: String,
    /// Lyrion's server identity, which apps and controllers remember.
    pub uuid: Option<String>,
    /// The address Lyrion was reached at (a running server only).
    pub address: Option<String>,
    pub http_port: Option<u16>,
    pub folders: Vec<Folder>,
    pub players: Vec<Player>,
    pub favorites: Vec<Fav>,
    pub playlists: Vec<Playlist>,
    #[serde(skip)]
    pub stats: Vec<Stat>,
    pub played: usize,
    pub rated: usize,
    /// Things worth telling the person (what couldn't be read, and why).
    pub notes: Vec<String>,
}

/// A library folder as Lyrion knew it.
#[derive(Debug, Clone, Serialize)]
pub struct Folder {
    /// The path Lyrion used.
    pub lyrion: String,
    /// Where it seems to be on this computer.
    pub path: String,
    pub exists: bool,
    /// "music" or "audiobooks" (a guess from the name; the person decides).
    pub kind: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Player {
    /// MAC address, lower case with colons: Trill's player id.
    pub id: String,
    pub name: String,
    pub volume: Option<u8>,
    /// Lyrion's sync group: players with the same value play together.
    pub sync_group: Option<String>,
    /// The queue as Lyrion left it (URLs).
    #[serde(skip)]
    pub queue: Vec<String>,
    pub queue_len: usize,
    /// Presets 1 to 6 that aren't already favourites.
    pub presets: Vec<Fav>,
    /// A stand-in made by one of Lyrion's bridge plugins (UPnP, AirPlay,
    /// Chromecast): `bb:bb:…`, `cc:cc:…` and the like. Trill has its own.
    pub bridge: bool,
}

/// Lyrion's bridge plugins give their players made-up MACs that repeat
/// their first byte (`bb:bb:`, `cc:cc:`, `aa:aa:`).
pub fn is_bridge(id: &str) -> bool {
    let b: Vec<&str> = id.split(':').collect();
    b.len() == 6 && b[0] == b[1] && ["aa", "bb", "cc"].contains(&b[0])
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Fav {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Playlist {
    pub name: String,
    #[serde(skip)]
    pub urls: Vec<String>,
    pub tracks: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Stat {
    pub url: String,
    pub plays: u32,
    /// 0 to 100, as Trill keeps it.
    pub rating: u8,
    pub last_played: i64,
}

/// A source the person chose in the wizard.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Source {
    /// Lyrion's prefs folder (or the folder above it, as Docker mounts it).
    Files { path: String },
    /// A running Lyrion: an address, with or without `http://` and a port.
    Server { address: String },
}

pub async fn read(source: &Source) -> Result<Found, String> {
    match source {
        Source::Files { path } => {
            let path = PathBuf::from(path.trim());
            tokio::task::spawn_blocking(move || files::read(&path)).await.map_err(|e| e.to_string())?
        }
        Source::Server { address } => remote::read(address).await,
    }
}

/// Places a Lyrion install keeps its prefs, for the wizard to offer.
pub fn find_installs() -> Vec<String> {
    let mut candidates: Vec<PathBuf> = [
        "/var/lib/squeezeboxserver/prefs",
        "/var/lib/lyrionmusicserver/prefs",
        "/var/lib/lyrion/prefs",
        "/config/prefs",
        "/lyrion/prefs",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("Library/Application Support/Squeezebox"));
        candidates.push(home.join(".squeezeboxserver/prefs"));
    }
    // Docker installs are often kept in a folder of their own: /srv/lms,
    // /srv/lyrion, /opt/squeezebox and so on.
    for parent in ["/home", "/srv", "/opt", "/docker", "/data"] {
        if let Ok(dir) = std::fs::read_dir(parent) {
            for e in dir.flatten() {
                candidates.push(e.path().join("prefs"));
                candidates.push(e.path().join("config/prefs"));
            }
        }
    }
    let mut found: Vec<String> = candidates
        .into_iter()
        .filter(|p| p.join("server.prefs").is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    found.dedup();
    found
}

/// Lyrion paths to real ones: (Lyrion's prefix, this computer's prefix).
#[derive(Debug, Clone, Default)]
pub struct Mapping(pub Vec<(String, String)>);

impl Mapping {
    /// The path on this computer for one Lyrion knew, using the longest
    /// matching prefix. Paths no prefix covers are kept as they are.
    pub fn path(&self, lyrion: &str) -> PathBuf {
        let best = self.0.iter()
            .filter(|(from, _)| within(lyrion, from))
            .max_by_key(|(from, _)| from.len());
        match best {
            Some((from, to)) => PathBuf::from(format!("{}{}", to.trim_end_matches('/'), &lyrion[from.trim_end_matches('/').len()..])),
            None => PathBuf::from(lyrion),
        }
    }

    /// The path on this computer for a `file://` URL inside one of the
    /// mapped folders; `None` for anything else.
    pub fn inside(&self, url: &str) -> Option<PathBuf> {
        let path = crate::fields::url_to_path(url)?;
        let path = path.to_string_lossy();
        self.0.iter().any(|(from, _)| within(&path, from)).then(|| self.path(&path))
    }
}

fn within(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
}

/// Forget sync groups with a single member: Lyrion leaves those behind.
pub fn tidy_groups(players: &mut [Player]) {
    let counts: std::collections::HashMap<String, usize> = players.iter().filter_map(|p| p.sync_group.clone())
        .fold(Default::default(), |mut m, g| { *m.entry(g).or_default() += 1; m });
    for p in players.iter_mut() {
        if p.sync_group.as_ref().is_some_and(|g| counts[g] < 2) {
            p.sync_group = None;
        }
    }
}

/// Guess whether a folder holds audiobooks from its name.
pub fn kind_of(path: &str) -> &'static str {
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ["book", "spoken", "hörbuch", "horbuch", "livre"].iter().any(|w| name.contains(w)) { "audiobooks" } else { "music" }
}

/// Lyrion's ratings are 0 to 100, but some plugins store stars (1 to 5).
/// When every rating is 5 or less, treat them all as stars.
pub fn scale_ratings(stats: &mut [Stat]) {
    let max = stats.iter().map(|s| s.rating).max().unwrap_or(0);
    if max > 0 && max <= 5 {
        for s in stats.iter_mut() {
            s.rating *= 20;
        }
    }
}

/// `02000000abcd` or `02-00-00-00-AB-CD` to `02:00:00:00:ab:cd`.
pub fn mac(s: &str) -> Option<String> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_lowercase();
    if hex.len() != 12 || s.chars().any(|c| !c.is_ascii_hexdigit() && !matches!(c, ':' | '-')) {
        return None;
    }
    Some(hex.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_docker_paths() {
        // Synthetic container and host paths. No files or mounts are needed.
        let m = Mapping(vec![
            ("/library".into(), "/host/media/".into()),
            ("/library/music".into(), "/host/music".into()),
        ]);
        assert_eq!(m.path("/library/music/A/b.flac"), PathBuf::from("/host/music/A/b.flac"));
        assert_eq!(m.path("/library/audiobooks/x.m4b"), PathBuf::from("/host/media/audiobooks/x.m4b"));
        assert_eq!(m.path("/library-backup/x"), PathBuf::from("/library-backup/x"));
        assert_eq!(m.inside("file:///library/music/A%20B/c.mp3"), Some(PathBuf::from("/host/music/A B/c.mp3")));
        assert_eq!(m.inside("http://x"), None);
        assert_eq!(m.inside("file:///library/music/a.mp3"), Some(PathBuf::from("/host/music/a.mp3")));
        assert_eq!(m.inside("file:///library-backup/a.mp3"), None);
    }

    #[test]
    fn reads_macs_and_kinds() {
        assert_eq!(mac("02000000abcd").as_deref(), Some("02:00:00:00:ab:cd"));
        assert_eq!(mac("02:00:00:00:AB:CD").as_deref(), Some("02:00:00:00:ab:cd"));
        assert_eq!(mac("not a mac"), None);
        assert_eq!(kind_of("/library/audiobooks"), "audiobooks");
        assert_eq!(kind_of("/library/music"), "music");
        assert!(is_bridge("bb:bb:00:00:00:01") && is_bridge("cc:cc:00:00:00:02"));
        assert!(!is_bridge("02:00:00:00:00:11"));
    }

    #[test]
    fn star_ratings_become_percentages() {
        let mut s = vec![Stat { rating: 5, ..Default::default() }, Stat { rating: 3, ..Default::default() }];
        scale_ratings(&mut s);
        assert_eq!((s[0].rating, s[1].rating), (100, 60));
        let mut s = vec![Stat { rating: 80, ..Default::default() }, Stat { rating: 4, ..Default::default() }];
        scale_ratings(&mut s);
        assert_eq!((s[0].rating, s[1].rating), (80, 4));
    }
}
