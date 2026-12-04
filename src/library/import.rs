//! One-time import from the earlier file-based storage (`library.bin` +
//! `state.json`) so upgrading doesn't need a full rescan.

use super::scan::RawTrack;
use super::*;
use crate::state::{Favorite, PlayerPrefs};
use std::collections::{BTreeMap, HashMap};

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct LegacyStat {
    plays: u32,
    last_played: i64,
    rating: u8,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct LegacyState {
    uuid: String,
    players: BTreeMap<String, PlayerPrefs>,
    profiles: BTreeMap<String, crate::parental::Profile>,
    admin_pin: Option<String>,
    favorites: Vec<Favorite>,
    stats: HashMap<String, LegacyStat>,
}

/// Import the old library cache into an empty database.
pub fn import_library(lib: &Library, data_dir: &Path, music_dirs: &[PathBuf]) {
    let old = data_dir.join("library.bin");
    if !old.exists() {
        return;
    }
    let has_tracks: bool = lib.db.read(|c| c.query_row("SELECT EXISTS(SELECT 1 FROM tracks)", [], |r| r.get(0))).unwrap_or(true);
    if has_tracks {
        return;
    }
    let t0 = std::time::Instant::now();
    let legacy = match crate::legacy::Library::load(&old) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("old library cache not imported ({e}); a full scan will run");
            return;
        }
    };
    let raws: Vec<RawTrack> = (0..legacy.tracks.len() as u32)
        .filter_map(|id| legacy.to_raw(id))
        .map(|r| RawTrack {
            id: r.id,
            kind: Some(Kind::Music),
            path: r.path,
            title: r.title,
            artists: r.artists,
            album_artists: r.album_artists,
            composers: r.composers,
            album: r.album,
            genres: r.genres,
            track_no: r.track_no,
            disc: r.disc,
            year: r.year,
            duration_ms: r.duration_ms,
            sample_rate: r.sample_rate,
            bitrate_kbps: r.bitrate_kbps,
            bits: r.bits,
            channels: r.channels,
            format: r.format,
            explicit: r.explicit,
            compilation: r.compilation,
            rg_track: r.rg_track,
            rg_album: r.rg_album,
            size: r.size,
            mtime: r.mtime,
            added: r.added,
            series: String::new(),
            series_part: String::new(),
        })
        .collect();
    let n = raws.len();
    drop(legacy);
    let roots: Vec<(PathBuf, Kind)> = music_dirs.iter().map(|d| (d.canonicalize().unwrap_or_else(|_| d.clone()), Kind::Music)).collect();
    match lib.db.write(|c| super::scan::apply(c, &roots, raws, &[])) {
        Ok(()) => {
            lib.bump_generation();
            let _ = std::fs::rename(&old, data_dir.join("library.bin.imported"));
            tracing::info!("imported {n} tracks from the old library cache in {:.2?}", t0.elapsed());
        }
        Err(e) => tracing::error!("importing old library cache: {e}"),
    }
}

/// Import old `state.json` settings into the database (once).
pub fn import_state(lib: &Library, data_dir: &Path) {
    let old = data_dir.join("state.json");
    if !old.exists() {
        return;
    }
    let Ok(bytes) = std::fs::read(&old) else { return };
    let st: LegacyState = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("old state.json not imported: {e}");
            return;
        }
    };
    let r = lib.db.write(|c| {
        let tx = c.transaction()?;
        if !st.uuid.is_empty() {
            tx.execute("INSERT OR IGNORE INTO settings(key, value) VALUES('uuid', ?1)", [&st.uuid])?;
        }
        if let Some(pin) = &st.admin_pin {
            tx.execute("INSERT OR IGNORE INTO settings(key, value) VALUES('admin_pin', ?1)", [crate::state::hash_pin(pin)])?;
        }
        for (id, p) in &st.players {
            tx.execute("INSERT OR IGNORE INTO players(id, prefs) VALUES(?1, ?2)", rusqlite::params![id, serde_json::to_string(p).unwrap_or_default()])?;
        }
        for (name, p) in &st.profiles {
            tx.execute("INSERT OR IGNORE INTO profiles(name, rules) VALUES(?1, ?2)", rusqlite::params![name, serde_json::to_string(p).unwrap_or_default()])?;
        }
        for (i, f) in st.favorites.iter().enumerate() {
            tx.execute("INSERT OR IGNORE INTO favorites(pos, title, url) VALUES(?1, ?2, ?3)", rusqlite::params![i as i64, f.title, f.url])?;
        }
        for (path, s) in &st.stats {
            tx.execute(
                "INSERT OR IGNORE INTO stats(path, plays, last_played, rating) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![path, s.plays, s.last_played, s.rating],
            )?;
        }
        tx.commit()
    });
    match r {
        Ok(()) => {
            let _ = std::fs::rename(&old, data_dir.join("state.json.imported"));
            tracing::info!("imported settings from state.json");
        }
        Err(e) => tracing::error!("importing state.json: {e}"),
    }
}
