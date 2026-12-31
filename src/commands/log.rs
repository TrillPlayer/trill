//! What the activity log says about a player command: what was done, in
//! words, what it played (with a link to it) and which device asked.

use super::*;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

/// What a command does, worked out before it runs.
pub(super) struct Entry {
    /// Something was put on or queued, not just a control.
    pub plays: bool,
    pub detail: String,
    /// The page of what was played: a route in the web app, or a web address.
    pub link: Option<String>,
    /// The address of what was played, as a favourite saves it.
    pub item: Option<String>,
}

/// Something that can be played, as people would say it.
pub(crate) struct Thing {
    pub name: String,
    pub link: Option<String>,
    pub item: Option<String>,
}

impl Thing {
    fn new(name: impl Into<String>, link: Option<String>) -> Self {
        Self { name: name.into(), link, item: None }
    }

    fn at(self, item: impl Into<String>) -> Self {
        Self { item: Some(item.into()), ..self }
    }
}

fn quoted(title: &str, by: &str, joined: &str) -> String {
    if by.is_empty() { format!("“{title}”") } else { format!("“{title}” {joined} {by}") }
}

fn encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn provider_link(id: &str) -> String {
    format!("#/radio/provider/{}", encode(id))
}

/// Which device a command came from: the name the Trill app gave, the
/// player itself, another player's device (such as the TV app), a phone
/// paired for use away from home, or else the address it came from.
pub(super) async fn command_source(server: &Arc<Server>, caller: &Caller, player: &str) -> Option<String> {
    if let Some(device) = &caller.device {
        return Some(device.clone());
    }
    let ip = caller.ip;
    if let Some(name) = ip.and_then(|ip| paired_device(server, ip)) {
        return Some(name);
    }
    let mac = caller.mac.clone();
    let player = player.to_owned();
    server.call(move |c| {
        if let Some(mac) = mac {
            if mac.eq_ignore_ascii_case(&player) {
                return Some("the player".to_owned());
            }
            if let Some(p) = c.players.get(&mac) {
                return Some(p.name.clone());
            }
        }
        let ip = ip?;
        Some(c.players.values().find(|p| p.conn.as_ref().is_some_and(|conn| conn.ip == ip))
            .map(|p| if p.id.eq_ignore_ascii_case(&player) { "the player".to_owned() } else { p.name.clone() })
            .unwrap_or_else(|| ip.to_string()))
    }).await
}

/// A phone paired for use away from home, by its tunnel's address. They are
/// named "Person: Device", and the log has the person already.
pub(crate) fn paired_device(server: &Server, ip: IpAddr) -> Option<String> {
    let id = crate::remote::device_of(ip)?;
    let device = crate::remote::devices(&server.lib.db).into_iter().find(|d| d.id == id)?;
    Some(device.name.split_once(": ").map_or(device.name.as_str(), |(_, name)| name).to_owned())
}

/// A command as people would say it, for the activity log; None for
/// queries and commands not worth recording.
pub(super) async fn describe(server: &Arc<Server>, a: &Args, pid: &str, user: Option<i64>) -> Option<Entry> {
    if a.pos.iter().any(|p| p == "?") {
        return None;
    }
    let turn = |v: &str, on: &str, off: &str, toggle: &str| match v { "1" => on.to_owned(), "0" => off.to_owned(), _ => toggle.to_owned() };
    let played = |detail: String, link: Option<String>| Some(Entry { plays: true, detail, link, item: None });
    let put_on = |how: &str, thing: Thing| {
        let detail = match how {
            "add" | "append" => format!("Added {} to the queue", thing.name),
            "insert" | "insertlist" | "next" => format!("Queued {} to play next", thing.name),
            "after" => format!("Queued {} after the current source", thing.name),
            _ => format!("Played {}", thing.name),
        };
        Some(Entry { plays: true, detail, link: thing.link, item: thing.item })
    };
    let said = match (a.p(0), a.p(1), a.p(2)) {
        ("play", _, _) => "Played".into(),
        ("stop", _, _) => "Stopped".into(),
        ("pause", v, _) => turn(v, "Paused", "Resumed", "Paused or resumed"),
        ("power", v, _) => turn(v, "Switched on", "Switched off", "Switched on or off"),
        ("sync", "-", _) => "Left its group".into(),
        ("sync", other, _) if !other.is_empty() => {
            let other = other.to_owned();
            let name = server.call(move |c| c.players.get(&other).map(|p| p.name.clone())).await;
            format!("Joined {}", name.unwrap_or_else(|| "another player".into()))
        }
        ("sleep", v, _) if !v.is_empty() => match v.parse::<f64>() {
            Ok(secs) if secs > 0.0 => format!("Sleep timer: {} min", (secs / 60.0).round()),
            _ => "Cancelled the sleep timer".into(),
        },
        ("time", t, _) if !t.is_empty() => match t.chars().next() {
            Some('+' | '-') => format!("Skipped {t} s"),
            _ => format!("Moved to {}", clock(t.parse::<f64>().unwrap_or(0.0))),
        },
        ("mixer", "volume", v) if !v.is_empty() => {
            let id = pid.to_owned();
            let from = server.call(move |c| c.players.get(&id).map(|p| p.listening_volume())).await?;
            let (relative, value) = parse_rel(v)?;
            let to = (if relative { f64::from(from) + value } else { value }).clamp(0.0, 100.0).round() as u8;
            // Players and apps repeat the volume they already have.
            if from == to { return None; }
            crate::audit::volume_moved(from, to)
        }
        ("mixer", "muting", v) => turn(v, "Muted", "Unmuted", "Muted or unmuted"),
        ("playlist", "play" | "load" | "add" | "append" | "insert" | "insertlist", item) => {
            let mut thing = if let Some(episodes) = a.tag("episodes") {
                let episodes: Vec<(String, String)> = serde_json::from_str(episodes).ok()?;
                let (url, title) = episodes.first()?;
                let mut first = thing(server, url, title);
                if episodes.len() > 1 { first.name.push_str(&format!(" and {} more", episodes.len() - 1)); }
                first
            } else {
                thing(server, item, a.p(3))
            };
            if thing.name.is_empty() { thing.name = "something".into(); }
            return put_on(a.p(1), thing);
        }
        ("playlist", "loadtracks" | "playtracks" | "playalbum" | "loadalbum", _) => {
            let title = [a.p(4), a.p(3)].into_iter().find(|t| !t.is_empty() && *t != "*").filter(|_| a.p(1).ends_with("album"));
            return played(title.map_or("Played a selection of songs".into(), |t| format!("Played “{t}”")), None);
        }
        ("playlist", "index" | "jump", i) => match i {
            "+1" => "Skipped to the next song".into(),
            "-1" => "Went back a song".into(),
            n => n.parse::<i64>().map(|n| format!("Jumped to song {} in the queue", n + 1)).unwrap_or_else(|_| "Jumped in the queue".into()),
        },
        ("preset", n, _) => {
            let (id, key) = (pid.to_owned(), n.parse::<u8>().ok()?);
            let preset = server.call(move |c| c.preset(&id, key)).await;
            let Some(preset) = preset else { return None };
            let mut thing = thing(server, &preset.url, &preset.title);
            thing.name.push_str(&format!(", preset {n}"));
            return put_on("play", thing);
        }
        ("favorites", "playlist", how) => {
            let index: usize = a.tag("item_id")?.parse().ok()?;
            let favourite = server.state.lock().favorites.get(index).cloned()?;
            return put_on(how, thing(server, &favourite.url, &favourite.title));
        }
        ("podcasts" | crate::plugins::APPLE_PODCASTS, "play", _) => {
            return put_on(a.tag("mode").unwrap_or("play"), thing(server, &format!("podcast:ep:{}", a.tag("id")?), ""));
        }
        ("savedplaylists", "play", _) => {
            let id: i64 = a.tag("id")?.parse().ok()?;
            let list = crate::users::playlists(&server.lib.db, user?).ok()?.into_iter().find(|p| p.id == id)?;
            return put_on(a.tag("cmd").unwrap_or("load"), Thing::new(format!("the playlist “{}”", list.name), Some(format!("#/playlist/{id}"))).at(format!("{}{id}", favourites::PLAYLIST)));
        }
        ("bedtime", how, _) if !matches!(how, "select" | "prompt" | "dismiss" | "time" | "confirm") => {
            let id = pid.to_owned();
            let listener = match user {
                Some(id) => crate::users::user_key(id),
                None => { let m = server.call(move |c| c.master_of(&id)).await; server.listener_key(&m) }
            };
            let album = a.tag_u32("album_id").or_else(|| current_bedtime_book(&server.lib, &listener, None).map(|b| b.id))?;
            let book = album_thing(&server.lib, album);
            return Some(Entry { plays: true, detail: format!("Played {} as a bedtime story", book.name), link: book.link, item: book.item });
        }
        ("christmas", "play", _) => return played("Played a Christmas mix".into(), Some("#/christmas".into())),
        ("bestof" | "era", "play", _) => {
            let of = if let Some(decade) = a.tag("decade") { format!("the {decade}s") }
                else if let Some(year) = a.tag("year") { year.to_owned() }
                else { library_item(server, a).name.trim_start_matches("songs by ").to_owned() };
            return played(format!("Played the best of {of}"), None);
        }
        ("morelike", _, _) => {
            let like = library_item(server, a);
            return played(format!("Added songs like {} to the queue", like.name), like.link);
        }
        ("jivefavorites", "set_preset", _) => format!("Changed preset {}", a.tag("key").unwrap_or_default()),
        ("playlist", "delete", _) => "Removed a song from the queue".into(),
        ("playlist", "clear", _) => "Cleared the queue".into(),
        ("playlist", "move", _) => "Moved a song in the queue".into(),
        ("playlist", "shuffle", v) => match v { "0" => "Shuffle off".into(), "" => "Changed shuffle".into(), _ => "Shuffle on".into() },
        ("playlist", "repeat", v) => match v { "0" => "Repeat off".into(), "1" => "Repeat one song".into(), "2" => "Repeat the queue".into(), _ => "Changed repeat".into() },
        ("playlistcontrol", _, _) => {
            let thing = library_item(server, a);
            match a.tag("cmd").unwrap_or("load") {
                "delete" => format!("Removed {} from the queue", thing.name),
                how => return put_on(how, thing),
            }
        }
        ("queuehistory", "restore", _) => "Restored an earlier queue".into(),
        _ => return None,
    };
    Some(Entry { plays: false, detail: said, link: None, item: None })
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// What a source is: a plugin's song or programme, a podcast episode, a
/// station or a file in the library. `title` is what the app called it.
pub(crate) fn thing(server: &Server, source: &str, title: &str) -> Thing {
    let lib = &server.lib;
    if let Some(id) = source.strip_prefix("trill:album:").and_then(|id| id.parse().ok()) {
        return album_thing(lib, id);
    }
    if let Some((kind, id)) = source.strip_prefix("trill:").and_then(|s| s.split_once(':'))
        && let Some(tag) = match kind { "artist" => Some("artist_id"), "genre" => Some("genre_id"), "year" => Some("year"), _ => None }
    {
        return library_item(server, &Args { tags: HashMap::from([(tag.to_owned(), id.to_owned())]), ..Default::default() });
    }
    if let Some(id) = source.strip_prefix(favourites::PLAYLIST) {
        return Thing::new(format!("the playlist “{title}”"), Some(format!("#/playlist/{id}"))).at(source);
    }
    if let Some(id) = crate::podcasts::episode_id(source)
        && let Some((_, _, episode, show, _)) = crate::podcasts::episode_source(lib, id)
    {
        let key = crate::podcasts::episode_show(lib, id).and_then(|id| crate::podcasts::show_key(lib, id));
        let link = key.as_ref().map(|key| format!("{}/{}", provider_link("podcasts"), encode(key)));
        // An episode is heard once: it's the podcast that's played a lot.
        return Thing { item: key.map(|key| format!("podcast:show:{key}")), ..Thing::new(quoted(&episode, &show, "from"), link) };
    }
    if let Some(id) = source.strip_prefix(crate::radio::PREFIX) {
        let name = crate::radio::station(&lib.db, id).map(|s| s.title).unwrap_or_else(|| title.to_owned());
        return Thing::new(if name.is_empty() { "internet radio".into() } else { format!("“{name}”") }, Some(provider_link("internet-radio"))).at(source);
    }
    if crate::plugins::is_source(source) {
        let plugin = server.plugins.source(source);
        if let Some(song) = crate::plugins::tracks::meta(&lib.db, source) {
            return Thing::new(quoted(&song.title, &song.artist, "by"), plugin.and_then(|p| p.track_page(source))).at(source);
        }
        if let Some(plugin) = plugin {
            if let Some(episode) = plugin.episode_metadata(source) {
                let page = provider_link(&plugin.manifest.id);
                let link = if episode.programme_id.is_empty() { page } else { format!("{page}/{}", encode(&format!("show:{}", episode.programme_id))) };
                return Thing::new(quoted(&episode.title, &episode.show, "from"), Some(link)).at(source);
            }
            let link = Some(provider_link(&plugin.manifest.id));
            if !title.is_empty() { return Thing::new(format!("“{title}”"), link).at(source); }
            if let Some(station) = source.strip_prefix("bbc:live:") { return Thing::new(format!("“{}”", station_name(station)), link).at(source); }
            return Thing::new(format!("“{source}”"), link).at(source);
        }
        return Thing::new(format!("“{}”", if title.is_empty() { source } else { title }), None);
    }
    if !source.starts_with("http://") && !source.starts_with("https://") {
        let path = if source.starts_with("file://") { fields::url_to_path(source).unwrap_or_default() } else { PathBuf::from(source) };
        if let Some(track) = lib.find_track_by_path(&path) { return track_thing(lib, track); }
    }
    if title.is_empty() { Thing::new(item_name(source), None) } else { Thing::new(format!("“{title}”"), None) }
}

/// "bbc_radio_four_extra" as "BBC Radio Four Extra".
pub(super) fn station_name(id: &str) -> String {
    id.split('_').filter(|w| !w.is_empty()).map(|w| {
        let mut chars = w.chars();
        if w == "bbc" { "BBC".to_owned() } else { chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default() }
    }).collect::<Vec<_>>().join(" ")
}

/// The last part of a file's path or a web address.
fn item_name(item: &str) -> String {
    let name = item.trim_end_matches('/').rsplit(['/', '\\']).next().unwrap_or("");
    let name = name.rsplit_once('.').filter(|(stem, ext)| !stem.is_empty() && ext.len() <= 4).map_or(name, |(stem, _)| stem);
    if name.is_empty() { "something".into() } else { format!("“{}”", percent_encoding::percent_decode_str(name).decode_utf8_lossy()) }
}

fn album_thing(lib: &Library, id: u32) -> Thing {
    let Some(album) = lib.album(id) else { return Thing::new("an album", None) };
    let page = if album.kind == Kind::Audiobook { "book" } else { "album" };
    Thing::new(
        if album.artist.is_empty() || album.artist == "Various Artists" { format!("the album “{}”", album.title) }
            else { quoted(&album.title, &album.artist, "by") },
        Some(format!("#/{page}/{id}")),
    ).at(format!("{}{id}", favourites::ALBUM))
}

fn track_thing(lib: &Library, id: TrackId) -> Thing {
    let Some(track) = lib.track(id) else { return Thing::new("a song", None) };
    let page = if track.kind == Kind::Audiobook { "book" } else { "album" };
    Thing::new(quoted(&track.title, &track.artist_names(), "by"), track.album_id.map(|id| format!("#/{page}/{id}"))).at(track_address(&track))
}

/// A song's address; a chapter stands for its book.
pub(super) fn track_address(track: &crate::library::TrackInfo) -> String {
    match track.album_id {
        Some(album) if track.kind == Kind::Audiobook => format!("{}{album}", favourites::ALBUM),
        _ => fields::track_url(&track.path),
    }
}

/// What a library command names: an album, song, artist, genre or year.
pub(super) fn library_item(server: &Server, a: &Args) -> Thing {
    let lib = &server.lib;
    if let Some(id) = a.tag_u32("album_id") {
        return album_thing(lib, id);
    }
    if let Some(ids) = a.tag("track_id")
        && let Some(id) = ids.split(',').next().and_then(|v| v.parse().ok())
    {
        let first = track_thing(lib, id);
        // Several are a mix, not a choice of the first.
        return if ids.contains(',') { Thing { item: None, ..first } } else { first };
    }
    let name = |table: &str, key: &str| -> Option<String> {
        let id: i64 = a.tag(key)?.parse().ok()?;
        lib.db.read(|c| c.query_row(&format!("SELECT name FROM {table} WHERE id = ?1"), [id], |r| r.get(0))).ok()
    };
    if let Some(artist) = name("artists", "artist_id") {
        return Thing::new(format!("songs by {artist}"), a.tag("artist_id").map(|id| format!("#/artist/{id}")))
            .at(format!("{}{}", favourites::ARTIST, a.tag("artist_id").unwrap_or_default()));
    }
    if let Some(genre) = name("genres", "genre_id") {
        return Thing::new(format!("{genre} music"), None).at(format!("{}{}", favourites::GENRE, a.tag("genre_id").unwrap_or_default()));
    }
    if let Some(year) = a.tag("year") {
        return Thing::new(format!("music from {year}"), None).at(format!("{}{year}", favourites::YEAR));
    }
    Thing::new("music", None)
}

/// Fill in what the log didn't know when an event was recorded: the name
/// and page of a plugin's song or programme, and a paired phone's name.
pub(crate) fn fill_in(server: &Server, event: &mut Value) {
    if let Some(name) = event["source"].as_str().and_then(|s| s.parse().ok()).and_then(|ip| paired_device(server, ip)) {
        event["source"] = json!(name);
    }
    if event["kind"] != "player.play" || !event["link"].is_null() {
        return;
    }
    let Some(detail) = event["detail"].as_str() else { return };
    let Some((before, rest)) = detail.split_once('“') else { return };
    let Some((source, after)) = rest.split_once('”') else { return };
    if !crate::plugins::is_source(source) && crate::podcasts::episode_id(source).is_none() {
        return;
    }
    let thing = thing(server, source, "");
    let (detail, link) = (format!("{before}{}{after}", thing.name), thing.link);
    event["detail"] = json!(detail);
    event["link"] = json!(link);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_addresses() {
        assert_eq!(station_name("bbc_radio_four_extra"), "BBC Radio Four Extra");
        assert_eq!(item_name("/music/Leonard%20Cohen/Hey%2C%20That%27s.mp3"), "“Hey, That's”");
        assert_eq!(item_name(""), "something");
        assert_eq!(quoted("Soundscapes", "Mindful Mix", "from"), "“Soundscapes” from Mindful Mix");
        assert_eq!(quoted("Beacon", "", "by"), "“Beacon”");
    }
}
