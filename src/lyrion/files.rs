//! Reading a Lyrion install from its files.

use super::yaml::{self, Yaml};
use super::{Fav, Folder, Found, Mapping, Player, Playlist, Stat};
use std::path::{Path, PathBuf};

const COMPOSE_FILES: &[&str] = &["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml", "lms.yaml", "lyrion.yaml"];

/// Read the install whose prefs folder is `path` (or which holds `prefs/`).
pub fn read(path: &Path) -> Result<Found, String> {
    let prefs = if path.join("server.prefs").is_file() {
        path.to_path_buf()
    } else if path.join("prefs/server.prefs").is_file() {
        path.join("prefs")
    } else {
        return Err(format!("There's no Lyrion server.prefs in {} or a prefs folder inside it", path.display()));
    };
    let text = std::fs::read_to_string(prefs.join("server.prefs"))
        .map_err(|e| format!("Can't read {}: {e}", prefs.join("server.prefs").display()))?;
    let server = yaml::parse(&text);
    let base = prefs.parent().unwrap_or(&prefs).to_path_buf();
    let mut found = Found { source: format!("files in {}", prefs.display()), ..Default::default() };

    // Docker: the paths in the prefs are the container's.
    let mut docker = compose_volumes(&base);
    if docker.0.is_empty() && base != Path::new("/config") && mentions(&server, "/config/") {
        docker.0.push(("/config".into(), base.to_string_lossy().into_owned()));
    }
    if !docker.0.is_empty() {
        found.notes.push(format!("Lyrion ran in a container; its folders were translated using {}",
            docker.0.iter().map(|(c, h)| format!("{c} → {h}")).collect::<Vec<_>>().join(", ")));
    }

    found.uuid = server.get("server_uuid").str().map(str::to_string);
    found.http_port = server.get("httpport").str().and_then(|p| p.parse().ok());
    let mut dirs = server.get("mediadirs").strings();
    if dirs.is_empty() {
        dirs = server.get("audiodir").strings();
    }
    for lyrion in dirs {
        let path = docker.path(&lyrion);
        found.folders.push(Folder {
            kind: super::kind_of(&lyrion).into(),
            exists: path.is_dir(),
            path: path.to_string_lossy().into_owned(),
            lyrion,
        });
    }

    found.favorites = std::fs::read_to_string(prefs.join("favorites.opml")).ok().map(|t| opml(&t)).unwrap_or_default();

    for (key, client) in server.entries() {
        let Some(id) = key.strip_prefix("_client:").and_then(super::mac) else { continue };
        if id == "00:00:00:00:00:00" {
            continue;
        }
        let queue = std::fs::read_to_string(prefs.join(format!("clientplaylist_{}.m3u", id.replace(':', ""))))
            .map(|t| m3u(&t, None)).unwrap_or_default();
        let presets = client.get("presets").items().iter()
            .filter(|p| p.get("type").str() == Some("audio"))
            .filter_map(|p| Some(Fav { title: p.get("text").str()?.to_string(), url: p.get("URL").str()?.to_string() }))
            .filter(|p| !found.favorites.iter().any(|f| f.url == p.url))
            .collect();
        found.players.push(Player {
            name: client.get("playername").str().filter(|n| !n.trim().is_empty()).unwrap_or(&id).to_string(),
            volume: client.get("volume").str().and_then(|v| v.parse::<i32>().ok()).map(|v| v.unsigned_abs().min(100) as u8),
            sync_group: client.get("syncgroupid").str().filter(|g| !g.is_empty() && *g != "0").map(str::to_string),
            queue_len: queue.len(),
            queue,
            presets,
            bridge: super::is_bridge(&id),
            id,
        });
    }

    super::tidy_groups(&mut found.players);

    if let Some(dir) = server.get("playlistdir").str().filter(|d| !d.is_empty()) {
        let real = docker.path(dir);
        match std::fs::read_dir(&real) {
            Ok(entries) => {
                let mut lists: Vec<Playlist> = entries.flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("m3u") || x.eq_ignore_ascii_case("m3u8")))
                    .filter_map(|e| {
                        let urls = m3u(&std::fs::read_to_string(e.path()).ok()?, Some(dir));
                        let name = e.path().file_stem()?.to_string_lossy().into_owned();
                        (!urls.is_empty()).then(|| Playlist { name, tracks: urls.len(), urls })
                    })
                    .collect();
                lists.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                found.playlists = lists;
            }
            Err(e) => found.notes.push(format!("Couldn't read the playlist folder {}: {e}", real.display())),
        }
    }

    let cache = ["librarycachedir", "cachedir"].iter()
        .filter_map(|k| server.get(k).str())
        .map(|d| docker.path(d))
        .chain([base.join("cache")])
        .find(|d| d.join("persist.db").is_file());
    match cache {
        Some(dir) => match stats(&dir.join("persist.db")) {
            Ok(mut stats) => {
                super::scale_ratings(&mut stats);
                found.played = stats.iter().filter(|s| s.plays > 0).count();
                found.rated = stats.iter().filter(|s| s.rating > 0).count();
                found.stats = stats;
            }
            Err(e) => found.notes.push(format!("Couldn't read play counts and ratings: {e}")),
        },
        None => found.notes.push("Lyrion's persist.db (play counts and ratings) wasn't found".into()),
    }
    // Paths inside the prefs (favourites, queues, stats) are translated
    // later, with the folder mapping the person confirms.
    Ok(found)
}

fn mentions(y: &Yaml, prefix: &str) -> bool {
    ["cachedir", "librarycachedir", "playlistdir", "dbsource"].iter()
        .any(|k| y.get(k).str().is_some_and(|v| v.contains(prefix)))
}

/// Volumes of the Lyrion service in a compose file beside the install:
/// (path in the container, path on this computer).
pub fn compose_volumes(base: &Path) -> Mapping {
    for name in COMPOSE_FILES {
        let file = base.join(name);
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let doc = yaml::parse(&text);
        let services = doc.get("services").entries();
        let lyrion: Vec<&Yaml> = services.iter()
            .filter(|(name, s)| {
                let image = s.get("image").str().unwrap_or_default().to_lowercase();
                ["lms", "lyrion", "squeeze", "logitechmediaserver"].iter().any(|w| image.contains(w) || name.to_lowercase().contains(w))
            })
            .map(|(_, s)| s)
            .collect();
        let mut map = vec![];
        for service in lyrion {
            for v in service.get("volumes").items() {
                let (host, container) = match v {
                    Yaml::Str(s) => {
                        let mut parts = s.splitn(3, ':');
                        match (parts.next(), parts.next()) {
                            (Some(h), Some(c)) => (h.to_string(), c.to_string()),
                            _ => continue,
                        }
                    }
                    Yaml::Map(_) => match (v.get("source").str(), v.get("target").str()) {
                        (Some(h), Some(c)) => (h.to_string(), c.to_string()),
                        _ => continue,
                    },
                    _ => continue,
                };
                if !container.starts_with('/') || host.starts_with('/') == false && !host.starts_with('.') {
                    continue; // a named volume: nowhere to find it from here
                }
                let host = if host.starts_with('.') { base.join(&host).to_string_lossy().into_owned() } else { host };
                if ["/etc/localtime", "/etc/timezone"].contains(&container.as_str()) {
                    continue;
                }
                map.push((container, host));
            }
        }
        if !map.is_empty() {
            return Mapping(map);
        }
    }
    Mapping::default()
}

/// Favourites from `favorites.opml`, folders flattened.
pub fn opml(text: &str) -> Vec<Fav> {
    let Ok(doc) = roxmltree::Document::parse(text) else { return vec![] };
    let mut out: Vec<Fav> = vec![];
    for node in doc.descendants().filter(|n| n.has_tag_name("outline")) {
        let (Some(url), Some(title)) = (node.attribute("URL").or(node.attribute("url")), node.attribute("text")) else { continue };
        if node.attribute("type").is_some_and(|t| !matches!(t, "audio" | "playlist")) || url.is_empty() {
            continue;
        }
        if !out.iter().any(|f| f.url == url) {
            out.push(Fav { title: title.to_string(), url: url.to_string() });
        }
    }
    out
}

/// The entries of an m3u playlist as URLs. Plain paths become `file://`
/// URLs; relative ones are taken from `dir`, the folder as Lyrion saw it.
pub fn m3u(text: &str, dir: Option<&str>) -> Vec<String> {
    let mut out = vec![];
    let mut skip_next = false;
    for line in text.lines().map(|l| l.trim_start_matches('\u{feff}').trim()) {
        if let Some(url) = line.strip_prefix("#EXTURL:") {
            out.push(url.trim().to_string());
            skip_next = true;
        } else if line.is_empty() || line.starts_with('#') {
            continue;
        } else if std::mem::take(&mut skip_next) {
            continue;
        } else if line.contains("://") {
            out.push(line.to_string());
        } else {
            let path = match dir {
                Some(dir) if !line.starts_with('/') => PathBuf::from(dir).join(line),
                _ => PathBuf::from(line),
            };
            out.push(crate::fields::track_url(&path));
        }
    }
    out
}

/// Play counts, ratings and last-played times from `persist.db`. The file
/// is copied first: Lyrion may have it open, and its folder may not be ours
/// to write the database's lock files in.
fn stats(db: &Path) -> Result<Vec<Stat>, String> {
    let tmp = std::env::temp_dir().join(format!("trill-lyrion-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        for suffix in ["", "-wal"] {
            let from = PathBuf::from(format!("{}{suffix}", db.display()));
            if from.is_file() {
                std::fs::copy(&from, tmp.join(format!("persist.db{suffix}"))).map_err(|e| format!("{}: {e}", from.display()))?;
            }
        }
        let c = rusqlite::Connection::open(tmp.join("persist.db")).map_err(|e| e.to_string())?;
        let mut st = c.prepare("SELECT url, COALESCE(playCount, 0), COALESCE(rating, 0), COALESCE(lastPlayed, 0) FROM tracks_persistent
            WHERE COALESCE(playCount, 0) > 0 OR COALESCE(rating, 0) > 0").map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| Ok(Stat {
            url: r.get(0)?,
            plays: r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32,
            rating: r.get::<_, i64>(2)?.clamp(0, 100) as u8,
            last_played: r.get(3)?,
        })).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_queues_and_playlists() {
        let q = "\u{feff}#CURTRACK 0\n#EXTM3U\n#EXTURL:file:///m/A/01%20Hello.mp3\n#EXTINF:295,Hello\n/m/A/01 Hello.mp3\nhttp://radio/x\nB/02 Two.flac\n";
        assert_eq!(m3u(q, Some("/m")), vec!["file:///m/A/01%20Hello.mp3", "http://radio/x", "file:///m/B/02%20Two.flac"]);
    }

    #[test]
    fn reads_favourites() {
        let o = r#"<opml version="1.0"><body>
            <outline URL="file:///m/a.mp3" text="A" type="audio" />
            <outline text="Folder"><outline URL="http://r" text="R" type="audio" /></outline>
            <outline URL="http://feed" text="Feed" type="link" />
            <outline URL="file:///m/a.mp3" text="A again" type="audio" /></body></opml>"#;
        assert_eq!(opml(o), vec![Fav { title: "A".into(), url: "file:///m/a.mp3".into() }, Fav { title: "R".into(), url: "http://r".into() }]);
    }
}
