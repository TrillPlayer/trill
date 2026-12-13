//! LMS-compatible JSON field rendering for tracks/albums/artists, driven by
//! the `tags:` parameter letters.

use crate::library::{AlbumInfo, RG_NONE, TrackInfo};
use serde_json::{Map, Value, json};

pub const DEFAULT_TRACK_TAGS: &str = "gald";

pub fn track_url(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    format!(
        "file://{}",
        percent_encoding::utf8_percent_encode(&s, &percent_encoding::NON_ALPHANUMERIC)
            .to_string()
            .replace("%2F", "/")
            .replace("%2E", ".")
            .replace("%2D", "-")
            .replace("%5F", "_")
    )
}

pub fn url_to_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let decoded = percent_encoding::percent_decode_str(rest).decode_utf8().ok()?;
    Some(std::path::PathBuf::from(decoded.as_ref()))
}

pub fn missing(id: u32) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("id".into(), json!(id));
    m.insert("title".into(), json!("(missing)"));
    m
}

/// Render a track as an LMS result map.
pub fn track(t: &TrackInfo, tags: &str, stats: Option<(u32, u8)>) -> Map<String, Value> {
    let mut m = Map::new();
    let id = t.id;
    m.insert("id".into(), json!(id));
    m.insert("title".into(), json!(t.title));
    for c in tags.chars() {
        match c {
            'a' => {
                m.insert("artist".into(), json!(t.artist_names()));
            }
            's' => {
                if let Some(a) = t.artists.first() {
                    m.insert("artist_id".into(), json!(a.0.to_string()));
                }
            }
            'S' => {
                let ids: Vec<String> = t.artists.iter().map(|a| a.0.to_string()).collect();
                m.insert("artist_ids".into(), json!(ids.join(",")));
                m.insert("artist_credits".into(), json!(t.artists));
            }
            'A' => {
                if let Some((aid, name)) = &t.album_artist {
                    m.insert("albumartist".into(), json!(name));
                    m.insert("albumartist_ids".into(), json!(aid.to_string()));
                }
                if !t.composers.is_empty() {
                    let c: Vec<&str> = t.composers.iter().map(|a| a.1.as_str()).collect();
                    m.insert("composer".into(), json!(c.join(", ")));
                }
            }
            'l' => {
                m.insert("album".into(), json!(t.album));
            }
            'e' => {
                if let Some(a) = t.album_id {
                    m.insert("album_id".into(), json!(a.to_string()));
                }
            }
            'g' => {
                m.insert("genre".into(), json!(t.genre_names()));
            }
            'G' => {
                m.insert("genres".into(), json!(t.genre_names()));
            }
            'p' => {
                if let Some(g) = t.genres.first() {
                    m.insert("genre_id".into(), json!(g.0.to_string()));
                }
            }
            'P' => {
                let ids: Vec<String> = t.genres.iter().map(|a| a.0.to_string()).collect();
                m.insert("genre_ids".into(), json!(ids.join(",")));
            }
            'd' => {
                m.insert("duration".into(), json!(t.duration_ms as f64 / 1000.0));
            }
            'c' => {
                m.insert("coverid".into(), json!(id.to_string()));
            }
            'J' => {
                m.insert("artwork_track_id".into(), json!(id.to_string()));
            }
            'j' => {
                m.insert("coverart".into(), json!(1));
            }
            'K' => {
                m.insert("artwork_url".into(), json!(format!("/music/{id}/cover.jpg")));
            }
            't' => {
                m.insert("tracknum".into(), json!(t.track_no.to_string()));
            }
            'i' => {
                if t.disc > 0 {
                    m.insert("disc".into(), json!(t.disc.to_string()));
                }
            }
            'q' => {
                m.insert("disccount".into(), json!(t.discs.to_string()));
            }
            'y' => {
                m.insert("year".into(), json!(t.year.to_string()));
            }
            'o' => {
                m.insert("type".into(), json!(t.format.lms_type()));
            }
            'r' => {
                m.insert("bitrate".into(), json!(format!("{}kbps", t.bitrate_kbps)));
            }
            'T' => {
                m.insert("samplerate".into(), json!(t.sample_rate.to_string()));
            }
            'I' => {
                if t.bits > 0 {
                    m.insert("samplesize".into(), json!(t.bits.to_string()));
                }
            }
            'H' => {
                m.insert("channels".into(), json!(t.channels.to_string()));
            }
            'f' => {
                m.insert("filesize".into(), json!(t.size));
            }
            'n' => {
                m.insert("modificationTime".into(), json!(t.mtime));
            }
            'D' => {
                m.insert("addedTime".into(), json!(t.added));
            }
            'u' => {
                m.insert("url".into(), json!(track_url(&t.path)));
            }
            'x' => {
                m.insert("remote".into(), json!(0));
            }
            'R' => {
                m.insert("rating".into(), json!(stats.map(|s| s.1).unwrap_or(0)));
            }
            'O' => {
                m.insert("playcount".into(), json!(stats.map(|s| s.0).unwrap_or(0)));
            }
            'Y' => {
                if t.rg_track != RG_NONE {
                    m.insert("replay_gain".into(), json!(t.rg_track as f64 / 100.0));
                }
            }
            'X' => {
                if t.rg_album != RG_NONE {
                    m.insert("album_replay_gain".into(), json!(t.rg_album as f64 / 100.0));
                }
            }
            'C' => {
                m.insert("compilation".into(), json!(if t.compilation { "1" } else { "0" }));
            }
            'E' => {
                m.insert("explicit".into(), json!(t.explicit() as u8));
            }
            'w' => {
                if let Some(l) = crate::library::lyrics::read(&t.path) {
                    m.insert("lyrics".into(), json!(l.plain));
                }
            }
            'W' => {
                m.insert("has_lyrics".into(), json!(t.lyrics as u8));
            }
            _ => {}
        }
    }
    m
}

/// Render an album as an LMS result map (`albums` command tags).
pub fn album(a: &AlbumInfo, tags: &str) -> Map<String, Value> {
    let mut m = Map::new();
    if a.dir_id.is_none() {
        m.insert("singletons".into(), json!(true));
    }
    m.insert("id".into(), json!(a.id));
    for c in tags.chars() {
        match c {
            'l' => {
                m.insert("album".into(), json!(a.title));
            }
            'y' => {
                m.insert("year".into(), json!(a.year));
            }
            'j' | 'J' => {
                if let Some(t) = a.art_track {
                    m.insert("artwork_track_id".into(), json!(t.to_string()));
                }
            }
            'a' => {
                m.insert("artist".into(), json!(a.artist));
            }
            'S' => {
                if let Some(id) = a.artist_id {
                    m.insert("artist_id".into(), json!(id.to_string()));
                    m.insert("artist_ids".into(), json!(id.to_string()));
                }
            }
            'w' => {
                m.insert("compilation".into(), json!(a.compilation as u8));
            }
            'q' => {
                m.insert("disccount".into(), json!(a.discs));
            }
            's' => {
                let tk = a.sort.chars().next().map(|c| c.to_ascii_uppercase().to_string()).unwrap_or_default();
                m.insert("textkey".into(), json!(tk));
            }
            'E' => {
                m.insert("explicit".into(), json!(a.explicit as u8));
                m.insert("explicit_songs".into(), json!(a.explicit_songs));
                m.insert("compilation".into(), json!(a.compilation as u8));
            }
            'd' => {
                m.insert("duration".into(), json!(a.duration_ms as f64 / 1000.0));
            }
            'D' => {
                m.insert("addedTime".into(), json!(a.added));
            }
            't' => {
                m.insert("title".into(), json!(a.title));
            }
            'k' => {
                m.insert("tracks".into(), json!(a.tracks));
            }
            _ => {}
        }
    }
    if !m.contains_key("album") {
        m.insert("album".into(), json!(a.title));
    }
    m
}
