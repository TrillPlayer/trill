//! What a favourite's address stands for, and what to suggest saving.
//!
//! Songs are kept by file, stations and episodes by source. The rest of the
//! library goes by id: `trill:album:N` (albums and audiobooks) and those here.

use super::*;
use std::cmp::Reverse;

pub(super) const ARTIST: &str = "trill:artist:";
pub(super) const GENRE: &str = "trill:genre:";
pub(super) const YEAR: &str = "trill:year:";
/// A person's own saved playlist: nobody else can see or play it.
pub(super) const PLAYLIST: &str = "trill:playlist:";
pub(super) const ALBUM: &str = "trill:album:";

fn number<T: std::str::FromStr>(url: &str, kind: &str) -> Option<T> {
    url.strip_prefix(kind)?.parse().ok()
}

/// The audiobook an address names.
pub(super) fn book(lib: &Library, url: &str) -> Option<u32> {
    lib.album(number(url, ALBUM)?).filter(|al| al.kind == Kind::Audiobook).map(|al| al.id)
}

/// Save (`1`), remove (`0`) or just look up a listener's favourite.
/// Returns whether it's saved now.
pub(super) fn save(server: &Server, owner: &str, url: &str, title: String, change: Option<&str>) -> bool {
    let mut state = server.state.lock();
    let matches = |f: &crate::state::Favorite| f.player.as_deref() == Some(owner) && f.url == url;
    let saved = state.favorites.iter().any(matches);
    match change {
        Some("1") if !saved => state.favorites.push(crate::state::Favorite { title, url: url.to_owned(), player: Some(owner.to_owned()) }),
        Some("0") if saved => state.favorites.retain(|f| !matches(f)),
        _ => return saved,
    }
    drop(state);
    server.mark_dirty();
    !saved
}

fn playlist(server: &Server, who: Option<&str>, url: &str) -> Option<(i64, crate::users::PlaylistSummary)> {
    let user = who?.strip_prefix("u:")?.parse().ok()?;
    let id: i64 = number(url, PLAYLIST)?;
    let list = crate::users::playlists(&server.lib.db, user).ok()?.into_iter().find(|p| p.id == id)?;
    Some((user, list))
}

/// What an address plays, saved playlists included.
pub(super) fn resolve(server: &Server, who: Option<&str>, view: Option<&View>, rules: &[Profile], url: &str, title: &str) -> Vec<Item> {
    if !url.starts_with(PLAYLIST) {
        return resolve_url(&server.lib, view, url, title);
    }
    let Some((user, list)) = playlist(server, who, url) else { return vec![] };
    let saved = crate::users::playlist_items(&server.lib.db, user, list.id).unwrap_or_default();
    saved.iter().filter_map(|item| item.to_item(&server.lib)).filter(|item| match item {
        Item::Track(id) => view.is_none_or(|v| v.tracks.get(*id)),
        Item::Url { url, .. } => check_favorite_access(server, rules, url).is_ok(),
    }).collect()
}

/// The name an address is saved under. `given` is what the app called it,
/// used only for what the server has no name of its own for.
pub(super) fn title(server: &Server, who: Option<&str>, view: Option<&View>, url: &str, given: Option<&str>) -> Result<String, String> {
    let lib = &server.lib;
    let named = |table: &str, id: u32| -> Option<String> {
        lib.db.read(|c| c.query_row(&format!("SELECT name FROM {table} WHERE id = ?1"), [id], |r| r.get(0))).ok()
    };
    let known = if let Some(id) = number(url, ALBUM) {
        lib.album(id).map(|al| al.title)
    } else if let Some(id) = number(url, ARTIST) {
        named("artists", id)
    } else if let Some(id) = number(url, GENRE) {
        named("genres", id)
    } else if let Some(year) = number::<u16>(url, YEAR) {
        (year > 0).then(|| year.to_string())
    } else if url.starts_with(PLAYLIST) {
        return playlist(server, who, url).map(|(_, list)| list.name).ok_or_else(|| "Unknown playlist".into());
    } else if url.starts_with("file://") {
        fields::url_to_path(url).and_then(|path| lib.find_track_by_path(&path)).and_then(|id| lib.track(id)).map(|t| t.title)
    } else {
        return remote_title(server, url, given).ok_or_else(|| "This can't be a favourite".into());
    };
    let known = known.ok_or("That isn't in the library any more")?;
    if resolve_url(lib, view, url, "").is_empty() {
        return Err(if view.is_some() { "Blocked by parental controls" } else { "There's nothing to play there" }.into());
    }
    Ok(known)
}

fn remote_title(server: &Server, url: &str, given: Option<&str>) -> Option<String> {
    let lib = &server.lib;
    let given = given.filter(|t| !t.is_empty()).map(str::to_owned);
    if let Some(key) = url.strip_prefix("podcast:show:") {
        return crate::podcasts::find_show(lib, key).and_then(|id| crate::podcasts::show_title(lib, id)).map(|s| s.0);
    }
    if let Some(id) = crate::podcasts::episode_id(url) {
        return crate::podcasts::episode_source(lib, id).map(|s| s.2);
    }
    if let Some(id) = url.strip_prefix(crate::radio::PREFIX) {
        return crate::radio::station(&lib.db, id).map(|s| s.title);
    }
    if !crate::plugins::is_source(url) {
        return given.filter(|_| url.starts_with("http://") || url.starts_with("https://"));
    }
    if let Some(song) = crate::plugins::tracks::meta(&lib.db, url) {
        return Some(song.title);
    }
    let plugin = server.plugins.source(url)?;
    if plugin.recorded_source(url) {
        return plugin.episode_metadata(url).map(|e| e.title);
    }
    let id = url.strip_prefix(plugin.manifest.source_prefix.as_deref()?)?;
    plugin.cached_station(id).and_then(|s| s["title"].as_str().map(str::to_owned))
        .or(given)
        .or_else(|| url.starts_with("bbc:live:").then(|| log::station_name(id)))
}

/// What kind of thing an address is, or whose, to tell suggestions apart.
pub(super) fn about(server: &Server, url: &str) -> String {
    let lib = &server.lib;
    let kind = if let Some(al) = number(url, ALBUM).and_then(|id| lib.album(id)) {
        let kind = if al.kind == Kind::Audiobook { "Audiobook" } else { "Album" };
        return if al.artist.is_empty() { kind.into() } else { format!("{kind} by {}", al.artist) };
    } else if url.starts_with("file://") {
        let track = fields::url_to_path(url).and_then(|path| lib.find_track_by_path(&path)).and_then(|id| lib.track(id));
        return track.map(|t| t.artist_names()).filter(|by| !by.is_empty()).map_or("Song".into(), |by| format!("Song by {by}"));
    } else if let Some(song) = crate::plugins::tracks::meta(&lib.db, url) {
        return if song.artist.is_empty() { "Song".into() } else { format!("Song by {}", song.artist) };
    } else if url.starts_with(ARTIST) { "Artist" }
    else if url.starts_with(GENRE) { "Genre" }
    else if url.starts_with(YEAR) { "Year" }
    else if url.starts_with(PLAYLIST) { "Playlist" }
    else if url.starts_with("podcast:show:") { "Podcast" }
    else if crate::podcasts::episode_id(url).is_some() || server.plugins.source(url).is_some_and(|p| p.recorded_source(url)) { "Episode" }
    else { "Radio station" };
    kind.into()
}

/// How far back "a lot" looks, and how often that is.
const OFTEN_DAYS: i64 = 90;
const OFTEN_PLAYS: i64 = 2;

/// What a listener has put on most lately, by address: a person's own plays
/// on any player and those started with the buttons of a player that's
/// theirs, or what an unassigned player's own buttons started.
pub(super) fn often_played(server: &Server, listener: &str) -> Vec<(String, i64)> {
    let lib = &server.lib;
    let user: Option<i64> = listener.strip_prefix("u:").and_then(|id| id.parse().ok());
    let players: Vec<String> = match user {
        Some(user) => server.state.lock().players.iter().filter(|(_, p)| p.assumed_user == Some(user)).map(|(id, _)| id.clone()).collect(),
        None => vec![listener.to_owned()],
    };
    let since = chrono::Utc::now().timestamp_millis() - OFTEN_DAYS * 86_400_000;
    let players = serde_json::to_string(&players).unwrap_or_default();
    let rows: Vec<(Option<String>, String, i64, i64)> = lib.db.read(|c| {
        c.prepare_cached(
            "SELECT item, detail, count(*), max(at_ms) FROM audit_event
             WHERE kind = 'player.play' AND at_ms >= ?1 AND (item IS NOT NULL OR at_ms < ?5)
               AND (user_id = ?2 OR (user_id IS NULL AND player IN (SELECT value FROM json_each(?3))))
             GROUP BY item, CASE WHEN item IS NULL THEN detail END HAVING item IS NOT NULL OR count(*) >= ?4")?
            .query_map(rusqlite::params![since, user, players, OFTEN_PLAYS, WORDS_UNTIL], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }).unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read what's played often");
        vec![]
    });
    let mut plays = HashMap::<String, (i64, i64)>::new();
    for (item, detail, count, last) in rows {
        let Some(url) = item.or_else(|| from_words(lib, &detail)) else { continue };
        let entry = plays.entry(url).or_default();
        *entry = (entry.0 + count, entry.1.max(last));
    }
    let mut plays: Vec<_> = plays.into_iter().filter(|(_, (count, _))| *count >= OFTEN_PLAYS).collect();
    plays.sort_by_key(|(url, (count, last))| (Reverse(*count), Reverse(*last), url.clone()));
    plays.into_iter().map(|(url, (count, _))| (url, count)).collect()
}

/// Events record the address of what was played from 2027 on (unix ms).
/// This and `from_words` can go once those before are `OFTEN_DAYS` old.
pub(super) const WORDS_UNTIL: i64 = 1_798_761_600_000;

/// The address of what an older event says was played.
fn from_words(lib: &Library, detail: &str) -> Option<String> {
    let (_, rest) = detail.split_once('“')?;
    let (name, rest) = rest.split_once('”')?;
    if let Some(id) = crate::podcasts::episode_id(name) {
        let show = crate::podcasts::episode_show(lib, id)?;
        return Some(format!("podcast:show:{}", crate::podcasts::show_key(lib, show)?));
    }
    if crate::plugins::is_source(name) {
        return Some(name.to_owned());
    }
    let by = rest.strip_prefix(" by ")?.trim_end_matches(" to the queue").trim_end_matches(" to play next");
    let ids = |sql: &str| -> Vec<u32> {
        lib.db.read(|c| c.prepare_cached(sql)?.query_map([name], |r| r.get(0))?.collect()).unwrap_or_default()
    };
    if let Some(al) = ids("SELECT id FROM albums WHERE title = ?1").into_iter().filter_map(|id| lib.album(id)).find(|al| al.artist == by) {
        return Some(format!("{ALBUM}{}", al.id));
    }
    let track = ids("SELECT id FROM tracks WHERE title = ?1").into_iter().filter_map(|id| lib.track(id)).find(|t| t.artist_names() == by)?;
    Some(log::track_address(&track))
}
