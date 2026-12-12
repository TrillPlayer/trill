//! Reading a running Lyrion through its JSON-RPC API (`/jsonrpc.js`), for
//! one on another computer. It can't give last-played dates or presets.

use super::{Fav, Folder, Found, Player, Playlist, Stat};
use serde_json::{Value, json};
use std::time::Duration;

struct Lyrion {
    client: reqwest::Client,
    url: String,
}

impl Lyrion {
    async fn ask(&self, player: &str, cmd: Value) -> Result<Value, String> {
        let body = json!({"id": 1, "method": "slim.request", "params": [player, cmd]});
        let r = self.client.post(&self.url).header("content-type", "application/json").body(body.to_string()).send().await.map_err(|e| format!("Lyrion didn't answer at {}: {e}", self.url))?;
        if !r.status().is_success() {
            return Err(format!("Lyrion answered {} at {}", r.status(), self.url));
        }
        let bytes = crate::outbound::bounded(r, 256 << 20).await?;
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("That doesn't look like Lyrion at {}: {e}", self.url))?;
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Every item of a paged query, `page` at a time.
    async fn all(&self, player: &str, cmd: &[&str], extra: &[String], key: &str, page: usize) -> Result<Vec<Value>, String> {
        let mut out = vec![];
        loop {
            let mut c: Vec<Value> = cmd.iter().map(|s| json!(s)).collect();
            c.push(json!(out.len()));
            c.push(json!(page));
            c.extend(extra.iter().map(|s| json!(s)));
            let r = self.ask(player, Value::Array(c)).await?;
            let items = r.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
            let count = r.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let got = items.len();
            out.extend(items);
            if got == 0 || out.len() >= count || out.len() >= 200_000 {
                return Ok(out);
            }
        }
    }

    async fn pref(&self, name: &str) -> Value {
        self.ask("", json!(["pref", name, "?"])).await.ok().and_then(|r| r.get("_p2").cloned()).unwrap_or(Value::Null)
    }
}

/// The address someone typed: `lyrion.local`, `192.168.1.5:9000`, `http://…`.
pub fn endpoint(address: &str) -> Result<(String, String), String> {
    let a = address.trim().trim_end_matches('/');
    let a = a.strip_prefix("http://").unwrap_or(a);
    if a.is_empty() || a.contains(['/', '?', '#', '@', ' ']) || a.starts_with("https://") {
        return Err("Enter Lyrion's address, like 192.168.1.5 or lyrion.local:9000".into());
    }
    let with_port = if a.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) && !a.ends_with(']') { a.to_string() } else { format!("{a}:9000") };
    let host = with_port.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']']).to_string()).unwrap_or_default();
    Ok((format!("http://{with_port}/jsonrpc.js"), host))
}

pub async fn read(address: &str) -> Result<Found, String> {
    let (url, host) = endpoint(address)?;
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(120)).build().map_err(|e| e.to_string())?;
    let l = Lyrion { client, url };
    let status = l.ask("", json!(["serverstatus", 0, 999])).await?;
    if status.get("version").is_none() {
        return Err(format!("{address} answered, but not like Lyrion does"));
    }
    let mut found = Found { source: format!("Lyrion at {host}"), address: Some(host), ..Default::default() };
    found.uuid = status.get("uuid").and_then(Value::as_str).map(str::to_string).filter(|u| !u.is_empty());
    if found.uuid.is_none() {
        found.uuid = l.pref("server_uuid").await.as_str().map(str::to_string).filter(|u| !u.is_empty());
    }
    found.http_port = l.url.rsplit_once(':').and_then(|(_, p)| p.split('/').next()?.parse().ok());

    let dirs = match l.pref("mediadirs").await {
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Value::String(s) if !s.is_empty() => s.split(',').map(|d| d.trim().to_string()).collect(),
        _ => vec![],
    };
    for lyrion in dirs {
        let path = std::path::PathBuf::from(&lyrion);
        found.folders.push(Folder { kind: super::kind_of(&lyrion).into(), exists: path.is_dir(), path: lyrion.clone(), lyrion });
    }
    if found.folders.iter().any(|f| !f.exists) {
        found.notes.push("Some of Lyrion's folders aren't at the same place on this computer: say where they are".into());
    }

    // Favourites, opening folders (two levels down is plenty).
    let mut queue = vec![(None::<String>, 0)];
    while let Some((folder, depth)) = queue.pop() {
        let mut extra = vec!["want_url:1".to_string()];
        if let Some(id) = &folder {
            extra.push(format!("item_id:{id}"));
        }
        for item in l.all("", &["favorites", "items"], &extra, "loop_loop", 500).await.unwrap_or_default() {
            let id = item.get("id").and_then(Value::as_str).map(str::to_string);
            let title = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            let url = item.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
            let folderish = item.get("hasitems").and_then(Value::as_u64).unwrap_or(0) > 0 && item.get("isaudio").and_then(Value::as_u64) != Some(1);
            if folderish {
                if depth < 2 && let Some(id) = id { queue.push((Some(id), depth + 1)); }
            } else if !url.is_empty() && !found.favorites.iter().any(|f| f.url == url) {
                found.favorites.push(Fav { title, url });
            }
        }
    }

    // Players, their queues and sync groups.
    for p in status.get("players_loop").and_then(Value::as_array).cloned().unwrap_or_default() {
        let Some(id) = p.get("playerid").and_then(Value::as_str).and_then(super::mac) else { continue };
        let name = p.get("name").and_then(Value::as_str).unwrap_or(&id).to_string();
        let st = l.ask(&id, json!(["status", 0, 1000, "tags:u"])).await.unwrap_or_default();
        let queue: Vec<String> = st.get("playlist_loop").and_then(Value::as_array).into_iter().flatten()
            .filter_map(|t| t.get("url").and_then(Value::as_str).map(str::to_string)).collect();
        let volume = st.get("mixer volume").and_then(Value::as_i64).map(|v| v.unsigned_abs().min(100) as u8);
        found.players.push(Player { name, volume, queue_len: queue.len(), queue, bridge: super::is_bridge(&id), id, ..Default::default() });
    }
    if let Ok(groups) = l.ask("", json!(["syncgroups", "?"])).await {
        for (n, g) in groups.get("syncgroups_loop").and_then(Value::as_array).into_iter().flatten().enumerate() {
            for member in g.get("sync_members").and_then(Value::as_str).unwrap_or_default().split(',').filter_map(super::mac) {
                if let Some(p) = found.players.iter_mut().find(|p| p.id == member) {
                    p.sync_group = Some(format!("group{n}"));
                }
            }
        }
    }

    super::tidy_groups(&mut found.players);

    // Saved playlists.
    for p in l.all("", &["playlists"], &["tags:u".into()], "playlists_loop", 500).await.unwrap_or_default() {
        let (Some(id), Some(name)) = (p.get("id").and_then(|i| i.as_i64().map(|i| i.to_string()).or(i.as_str().map(str::to_string))),
            p.get("playlist").or(p.get("name")).and_then(Value::as_str)) else { continue };
        let urls: Vec<String> = l.all("", &["playlists", "tracks"], &[format!("playlist_id:{id}"), "tags:u".into()], "playlisttracks_loop", 1000).await
            .unwrap_or_default().iter().filter_map(|t| t.get("url").and_then(Value::as_str).map(str::to_string)).collect();
        if !urls.is_empty() {
            found.playlists.push(Playlist { name: name.to_string(), tracks: urls.len(), urls });
        }
    }

    // Play counts and ratings for every track.
    match l.all("", &["titles"], &["tags:uRO".into()], "titles_loop", 5000).await {
        Ok(tracks) => {
            let mut stats: Vec<Stat> = tracks.iter().filter_map(|t| {
                let num = |k: &str| t.get(k).and_then(|v| v.as_u64().or(v.as_str()?.parse().ok())).unwrap_or(0);
                let s = Stat { url: t.get("url")?.as_str()?.to_string(), plays: num("playcount").min(u32::MAX as u64) as u32,
                    rating: num("rating").min(100) as u8, last_played: 0 };
                (s.plays > 0 || s.rating > 0).then_some(s)
            }).collect();
            super::scale_ratings(&mut stats);
            found.played = stats.iter().filter(|s| s.plays > 0).count();
            found.rated = stats.iter().filter(|s| s.rating > 0).count();
            found.stats = stats;
            found.notes.push("Lyrion doesn't share last-played dates over the network; read its files to bring those too".into());
        }
        Err(e) => found.notes.push(format!("Couldn't read play counts: {e}")),
    }
    Ok(found)
}

#[test]
fn reads_addresses() {
    assert_eq!(endpoint("192.168.1.5").unwrap(), ("http://192.168.1.5:9000/jsonrpc.js".into(), "192.168.1.5".into()));
    assert_eq!(endpoint("http://lyrion.local:9002/").unwrap(), ("http://lyrion.local:9002/jsonrpc.js".into(), "lyrion.local".into()));
    assert!(endpoint("http://x/y").is_err());
}
