//! Writing what was read from Lyrion into Trill. Safe to run more than once.

use super::{Found, Mapping};
use crate::server::Server;
use crate::state::{Favorite, SavedItem};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// What the person chose to bring over.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Choices {
    /// Players to bring over, by id.
    pub players: Vec<String>,
    pub favorites: bool,
    pub playlists: bool,
    pub queues: bool,
    pub stats: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub players: usize,
    /// Players connected right now: only their names were changed.
    pub players_connected: usize,
    pub favorites: usize,
    pub playlists: usize,
    pub stats: usize,
    /// Favourites and playlist entries Trill can't play, by kind.
    pub skipped: Vec<String>,
}

/// A Lyrion URL as Trill plays it, or `None` for services Trill doesn't have.
pub fn convert(url: &str, mapping: &Mapping) -> Option<String> {
    if url.starts_with("file://") {
        return mapping.inside(url).map(|p| crate::fields::track_url(&p));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(url.to_string());
    }
    // Lyrion's BBC iPlayer plugin: iplayer://live?…&onair=bbc_radio_one
    if url.starts_with("iplayer://live") {
        let station = url.split(['?', '&']).find_map(|kv| kv.strip_prefix("onair="))
            .or_else(|| url.split('/').find(|s| s.starts_with("bbc_")))?;
        return Some(format!("bbc:live:{station}"));
    }
    None
}

/// A queue or playlist entry. Streams take their favourite's name when
/// there is one.
fn saved_item(url: &str, mapping: &Mapping, found: &Found) -> Option<SavedItem> {
    if url.starts_with("file://") {
        return mapping.inside(url).map(|p| SavedItem::Path(p.to_string_lossy().into_owned()));
    }
    let title = found.favorites.iter().chain(found.players.iter().flat_map(|p| &p.presets))
        .find(|f| f.url == url).map(|f| f.title.clone());
    convert(url, mapping).map(|u| SavedItem::Url { title: title.unwrap_or_else(|| u.clone()), url: u })
}

fn kind(url: &str) -> String {
    url.split(':').next().unwrap_or("unknown").to_string()
}

pub async fn run(server: Arc<Server>, found: &Found, mapping: &Mapping, choices: &Choices, user: i64) -> Result<Report, String> {
    let mut report = Report::default();
    let mut skipped = std::collections::BTreeMap::<String, usize>::new();

    if choices.favorites {
        let mut st = server.state.lock();
        for f in &found.favorites {
            match convert(&f.url, mapping) {
                Some(url) if !st.favorites.iter().any(|x| x.url == url && x.player.is_none()) => {
                    st.favorites.push(Favorite { title: f.title.clone(), url, player: None });
                    report.favorites += 1;
                }
                Some(_) => {}
                None => *skipped.entry(kind(&f.url)).or_default() += 1,
            }
        }
    }

    // Players: connected ones only take the name; the rest get Lyrion's
    // name, volume, queue and sync group, ready for when they connect.
    let chosen: Vec<&super::Player> = found.players.iter().filter(|p| choices.players.contains(&p.id)).collect();
    let ids: Vec<String> = chosen.iter().map(|p| p.id.clone()).collect();
    let connected: Vec<String> = server.call(move |c| ids.into_iter().filter(|id| c.players.get(id).is_some_and(|p| p.conn.is_some())).collect()).await;
    for p in &chosen {
        if connected.contains(&p.id) {
            let (id, name) = (p.id.clone(), p.name.clone());
            server.call(move |c| c.cmd_name(&id, &name)).await;
            report.players_connected += 1;
            continue;
        }
        let master = p.sync_group.as_ref().and_then(|g| chosen.iter().find(|q| q.sync_group.as_ref() == Some(g)))
            .map(|m| m.id.clone()).filter(|m| *m != p.id);
        let mut st = server.state.lock();
        let new = !st.players.contains_key(&p.id);
        let prefs = st.players.entry(p.id.clone()).or_default();
        if prefs.name.is_none() {
            prefs.name = Some(p.name.clone());
        }
        if new && let Some(v) = p.volume {
            prefs.volume = v;
        }
        if prefs.sync_master.is_none() {
            prefs.sync_master = master;
        }
        if choices.queues && prefs.queue.is_empty() {
            prefs.queue = p.queue.iter().filter_map(|u| saved_item(u, mapping, found)).collect();
            prefs.queue_order = vec![];
            prefs.index = 0;
        }
        if choices.favorites {
            for f in &p.presets {
                // A preset several players share is everyone's favourite.
                let shared = chosen.iter().filter(|q| q.presets.iter().any(|x| x.url == f.url)).count() > 1;
                let owner = (!shared).then(|| p.id.clone());
                if let Some(url) = convert(&f.url, mapping)
                    && !st.favorites.iter().any(|x| x.url == url && (x.player.is_none() || x.player == owner)) {
                    st.favorites.push(Favorite { title: f.title.clone(), url, player: owner });
                    report.favorites += 1;
                }
            }
        }
        report.players += 1;
    }
    server.mark_dirty();
    server.save_state_if_dirty();

    if choices.playlists {
        let existing: Vec<String> = server.lib.db.read(|c| {
            let mut st = c.prepare("SELECT name FROM saved_playlists WHERE user_id = ?1")?;
            st.query_map([user], |r| r.get(0))?.collect()
        }).map_err(|e| e.to_string())?;
        for list in &found.playlists {
            if existing.iter().any(|n| n.eq_ignore_ascii_case(&list.name)) {
                continue;
            }
            let items: Vec<SavedItem> = list.urls.iter().filter_map(|u| {
                let item = saved_item(u, mapping, found);
                if item.is_none() { *skipped.entry(kind(u)).or_default() += 1; }
                item
            }).collect();
            if !items.is_empty() && crate::users::save_playlist(&server.lib.db, user, &list.name, &items).is_ok() {
                report.playlists += 1;
            }
        }
    }

    if choices.stats {
        let rows: Vec<(String, u32, u8, i64)> = found.stats.iter()
            .filter_map(|s| Some((mapping.inside(&s.url)?.to_string_lossy().into_owned(), s.plays, s.rating, s.last_played)))
            .collect();
        report.stats = server.lib.db.write(|c| {
            let tx = c.transaction()?;
            let mut n = 0;
            {
                // Only fill gaps: what Trill already knows stays.
                let mut st = tx.prepare(
                    "INSERT INTO stats(path, plays, rating, last_played) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(path) DO UPDATE SET
                       plays = CASE WHEN plays = 0 THEN excluded.plays ELSE plays END,
                       rating = CASE WHEN rating = 0 THEN excluded.rating ELSE rating END,
                       last_played = CASE WHEN last_played = 0 THEN excluded.last_played ELSE last_played END")?;
                for (path, plays, rating, last) in &rows {
                    n += st.execute(rusqlite::params![path, plays, rating, last])?;
                }
            }
            tx.commit()?;
            Ok(n)
        }).map_err(|e| format!("Couldn't save play counts: {e}"))?;
    }

    report.skipped = skipped.into_iter().map(|(k, n)| format!("{n} {k}")).collect();
    Ok(report)
}

#[test]
fn converts_lyrion_urls() {
    let m = Mapping(vec![("/media/steve/music".into(), "/data/music".into())]);
    assert_eq!(convert("file:///media/steve/music/A%20B/c.mp3", &m).as_deref(), Some("file:///data/music/A%20B/c.mp3"));
    assert_eq!(convert("iplayer://live?hls=http://a/bbc_radio_one.m3u8&onair=bbc_radio_one", &m).as_deref(), Some("bbc:live:bbc_radio_one"));
    assert_eq!(convert("http://opml.radiotime.com/Tune.ashx?id=s1", &m).as_deref(), Some("http://opml.radiotime.com/Tune.ashx?id=s1"));
    assert_eq!(convert("spotify:track:1", &m), None);
    assert_eq!(convert("file:///media/steve/audiobooks/x.mp3", &m), None);
    let found = Found { favorites: vec![super::Fav { title: "Radio X".into(), url: "http://x".into() }], ..Default::default() };
    assert_eq!(saved_item("file:///media/steve/music/x.mp3", &m, &found), Some(SavedItem::Path("/data/music/x.mp3".into())));
    assert_eq!(saved_item("http://x", &m, &found), Some(SavedItem::Url { url: "http://x".into(), title: "Radio X".into() }));
}
