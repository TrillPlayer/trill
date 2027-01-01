//! LMS command dispatcher, shared by JSON-RPC, the telnet CLI and Cometd.
//!
//! Commands are arrays like `["playlist", "index", "+1"]` with optional
//! `key:value` tagged parameters, exactly as LMS apps send them.

mod favourites;
mod log;

pub(crate) use log::fill_in as fill_in_activity;
use crate::core::Core;
use crate::access::Caller;
use crate::fields;
use crate::library::books::{BOOK_AGE_BANDS, ShelfBook, book_age_band};
use crate::library::query::{AlbumHistory, AlbumQuery, AlbumSort, ArtistQuery, TrackQuery, TrackSort, View};
use crate::library::{Kind, Library, TrackId};
use crate::parental::Profile;
use crate::queue::Item;
use crate::core::Placement;
use crate::server::Server;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;

pub const FOLDER_ID_BASE: u32 = 0x4000_0000;

#[derive(Debug, Default, Clone)]
pub struct Args {
    pub pos: Vec<String>,
    pub tags: HashMap<String, String>,
}

impl Args {
    pub fn parse(cmd: &[String]) -> Args {
        let mut a = Args::default();
        for c in cmd {
            if let Some((k, v)) = c.split_once(':') {
                let is_mac = c.len() == 17 && c.split(':').all(|p| p.len() == 2 && p.chars().all(|ch| ch.is_ascii_hexdigit()));
                let key_ok = !is_mac
                    && !k.is_empty()
                    && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '.')
                    && !(v.starts_with("//") && matches!(k, "file" | "http" | "https" | "db"))
                    && !crate::plugins::is_source(c)
                    && !c.starts_with(crate::radio::PREFIX)
                    && !(k == "podcast" && v.starts_with("ep:"));
                if key_ok && !a.pos.is_empty() {
                    a.tags.insert(k.to_string(), v.to_string());
                    continue;
                }
            }
            a.pos.push(c.clone());
        }
        a
    }
    pub fn p(&self, i: usize) -> &str {
        self.pos.get(i).map(|s| s.as_str()).unwrap_or("")
    }
    pub fn tag(&self, k: &str) -> Option<&str> {
        self.tags.get(k).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }
    pub fn tag_u32(&self, k: &str) -> Option<u32> {
        self.tag(k).and_then(|v| v.parse().ok())
    }
    pub fn num(&self, i: usize, default: usize) -> usize {
        self.pos.get(i).and_then(|s| s.parse().ok()).unwrap_or(default)
    }
}

fn err(msg: impl Into<String>) -> Result<Value, String> {
    Err(msg.into())
}

fn page<T: Copy>(v: &[T], start: usize, count: usize) -> &[T] {
    let s = start.min(v.len());
    let e = s.saturating_add(count).min(v.len());
    &v[s..e]
}

// Share one compiled dispatcher across HTTP, CLI, Cometd and player tasks.
// Otherwise each caller can embed another copy of this large async state
// machine, forcing them all to be recompiled for a single command edit.
pub fn execute<'a>(
    server: &'a Arc<Server>, caller: &'a Caller, player: Option<&'a str>, cmd: &'a [String],
) -> futures_util::future::BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move {
        let note = Note::default();
        let result = dispatch(server, caller, player, cmd, &note).await;
        // Where someone last did something to a book is where they were awake.
        let word = |i: usize| cmd.get(i).map_or("", String::as_str);
        let control = match word(0) {
            "play" | "pause" | "time" | "gototime" | "bookseek" | "button" => true,
            "playlist" => matches!(word(1), "index" | "jump"),
            _ => false,
        };
        if control && result.is_ok() && !cmd.iter().any(|c| c == "?") && let Some(player) = player.map(str::to_owned) {
            server.call(move |c| if let Some(id) = c.resolve_player(&player) { c.book_touched(&id) }).await;
        }
        // Recorded once it's known to have worked: a blocked programme
        // wasn't listened to.
        if let Some((player, entry, source)) = note.into_inner() {
            let (kind, detail) = match &result {
                Err(error) if entry.plays => ("player.command", format!("Didn't work: {} ({error})", entry.detail)),
                Err(_) => return result,
                Ok(_) if entry.plays => ("player.play", entry.detail),
                Ok(_) => ("player.command", entry.detail),
            };
            server.audit_command(kind, caller.user.as_ref(), &player, detail, entry.link, entry.item, source);
        }
        result
    })
}

/// What a command will be in the activity log: its player, what it does and
/// the device it came from.
type Note = parking_lot::Mutex<Option<(String, log::Entry, Option<String>)>>;

async fn dispatch(server: &Arc<Server>, caller: &Caller, player: Option<&str>, cmd: &[String], note: &Note) -> Result<Value, String> {
    if cmd.is_empty() {
        return err("empty command");
    }
    let mut a = Args::parse(cmd);
    let book_query = matches!((a.p(0), a.p(1)),
        ("bookinfo" | "bookextra", _) | ("books", "series" | "seriesinfo" | "inprogress" | "browse"));
    // A saved player can supply listening history and parental rules even
    // before it has reconnected since a restart, and can be forgotten. Never
    // use it for playback.
    let browse = book_query || (a.p(0), a.p(1)) == ("client", "forget") || matches!(a.p(0), "listening" | "mixes" | "albums" | "artists" | "genres" | "years");
    // Resolve player reference (mac, index or name).
    let pid = match player.filter(|p| !p.is_empty() && *p != "-") {
        Some(p) => {
            let p = p.to_string();
            server.call(move |c| c.resolve_player(&p).or_else(|| {
                if !browse { return None; }
                let id = p.to_ascii_lowercase();
                c.server.state.lock().players.contains_key(&id).then_some(id)
            })).await
        }
        None => None,
    };
    // An empty id ("album_id:") must not silently mean "no filter" (that
    // turned an album page into the whole library).
    for k in ["album_id", "artist_id", "track_id", "genre_id", "folder_id"] {
        if a.tags.get(k).map(|v| v.trim().is_empty()).unwrap_or(false) {
            return err(&format!("missing {k}"));
        }
    }
    // Parental: a child's device may only control its own players, never
    // change server-wide state, and always sees its rule set's library.
    if let Some(r) = &caller.restriction {
        if let Some(p) = &pid {
            if !caller.may_control(p) {
                return err("Blocked by parental controls: this device can't control that player");
            }
        }
        let writes = match a.p(0) {
            "rescan" | "wipecache" => a.p(1) != "?",
            "client" => true,
            _ => false,
        };
        if writes {
            return err("Blocked by parental controls: this device can't change server settings");
        }
        let _ = r;
    }
    let lib = server.lib.clone();
    let kind = library_kind(&a);
    let view: Option<Arc<View>> = match &caller.restriction {
        Some(r) => {
            let age = caller.user.as_ref().and_then(|user| user.book_age.or_else(|| {
                (user.role == crate::users::Role::Child && r.profile.is_empty()).then_some(0)
            }));
            let player_age = pid.as_deref().and_then(|id| server.book_age_for_player(id));
            server.view_for_profile_name(&r.profile, age.into_iter().chain(player_age).min())
        }
        None => pid.as_deref().and_then(|p| server.view_for_player(p)),
    };
    let v = view.as_deref();
    let remote_rules = || {
        let player = pid.as_deref().and_then(|id| server.profile_for_player(id)).map(|(_, profile)| profile);
        let caller = caller.restriction.as_ref().and_then(|rule| server.state.lock().profiles.get(&rule.profile).cloned());
        player.into_iter().chain(caller).collect::<Vec<_>>()
    };
    let visible: Option<Vec<String>> = caller.restriction.as_ref().map(|r| r.players.clone());

    // Starting playback makes the signed-in person (else the player's
    // assumed user) the one listening there.
    if a.p(0) == "playlist" && matches!(a.p(1), "play" | "load" | "add" | "append" | "insert" | "insertlist") {
        check_favorite_access(server, &remote_rules(), a.p(2))?;
    }
    // A controller app tapping pause or seeking on a player that's switched
    // off and not playing means "carry on": a phone asleep while a bedtime
    // story ended still shows it playing, so its button sends "pause 1".
    // Switch the player on and resume, unless parental rules keep it off.
    // Only for apps (internal callers such as the web player's release send
    // "pause 1" and must never start anything).
    let wakes = caller.ip.is_some()
        && match a.p(0) {
            "pause" => true,
            "time" | "gototime" => !a.p(1).is_empty() && a.p(1) != "?",
            _ => false,
        }
        && match &pid {
            Some(p) => {
                let p2 = p.clone();
                server.call(move |c| c.switched_off_idle(&p2)).await
            }
            None => false,
        };
    if wakes && a.p(0) == "pause" {
        a.pos.truncate(1);
        a.pos.push("0".into());
    }
    if a.p(0) == "button" && let Some(n) = preset_button(a.p(1)) {
        a.pos = vec!["preset".into(), n.to_string()];
    }
    let starts_playback = wakes || match a.p(0) {
        "playlistcontrol" => a.tag("cmd").unwrap_or("load") == "load",
        "savedplaylists" => a.p(1) == "play" && a.tag("cmd").unwrap_or("load") == "load",
        "play" => true,
        "bedtime" => !matches!(a.p(1), "select" | "prompt" | "dismiss" | "time" | "confirm"),
        "christmas" | "bestof" | "era" => a.p(1) == "play",
        "queuehistory" => a.p(1) == "restore" && a.tag("play") == Some("1"),
        "playlist" => matches!(a.p(1), "play" | "load" | "resume" | "index" | "jump" | "loadtracks" | "playtracks"),
        "podcasts" | crate::plugins::APPLE_PODCASTS => a.p(1) == "play" && a.tag("mode").unwrap_or("play") == "play",
        "favorites" => a.p(1) == "play" || (a.p(1) == "playlist" && !matches!(a.p(2), "add" | "insert")),
        "pause" => a.p(1) == "0",
        "preset" => true,
        _ => false,
    };
    // SqueezePlay devices number their own changes; status echoes the latest.
    if let (Some(p), Some(n)) = (&pid, a.tag("seq_no").and_then(|s| s.parse::<u32>().ok())) {
        let p2 = p.clone();
        server
            .call(move |c| {
                if let Some(pl) = c.players.get_mut(&p2) {
                    pl.seq_no = n;
                }
            })
            .await;
    }
    // A Radio/Touch refreshes volume and power together on reconnect.
    // Echo its sequence number above even when retaining the saved off state.
    let volume = a.p(0) == "mixer" && a.p(1) == "volume" && a.p(2).parse::<u8>().is_ok();
    if (volume || a.p(0) == "power" && matches!(a.p(1), "0" | "1"))
        && let (Some(ip), Some(id)) = (caller.ip, pid.clone())
    {
        let on = a.p(1) == "1";
        if server.call(move |c| c.startup_refresh(&id, ip, volume, on)).await {
            return Ok(json!({}));
        }
    }
    if starts_playback && let Some(p) = &pid {
        // Reject stale confirmations before changing power or listener. Check
        // again in the actor turn that actually replaces the queue.
        let revision = a.tag("queue_revision").map(str::to_owned);
        let p2 = p.clone();
        server
            .call(move |c| {
                c.check_revision(&p2, revision.as_deref())?;
                if c.players.get(&p2).is_some_and(|x| !x.power) {
                    c.cmd_power(&p2, true)
                } else {
                    c.check_power_on(&p2).map_err(str::to_owned)
                }
            })
            .await?;
        let p2 = p.clone();
        let m = server.call(move |c| c.master_of(&p2)).await;
        server.set_listener(&m, caller.user.as_ref().map(|u| u.id));
        // An adult starting it from their own device is in charge; anyone
        // else starting something (the TV's own remote, a child) ends that.
        let adult = caller.user.as_ref().filter(|u| matches!(u.role, crate::users::Role::Admin | crate::users::Role::Adult)).map(|u| u.id);
        server.call(move |c| c.set_adult_in_charge(&m, adult)).await;
    }
    // Whose audiobook places, podcasts and favourites to use: the signed-in
    // person, else whoever is listening on the player.
    let who: Option<String> = match (&caller.user, &pid) {
        (Some(u), _) => Some(u.key()),
        (None, Some(p)) => {
            let p2 = p.clone();
            let m = server.call(move |c| c.master_of(&p2)).await;
            Some(server.listener_key(&m))
        }
        _ => None,
    };
    if let Some(player) = &pid
        && let Some(entry) = log::describe(server, &a, player, caller.user.as_ref().map(|u| u.id)).await
    {
        let source = log::command_source(server, caller, player).await;
        *note.lock() = Some((player.clone(), entry, source));
    }
    match a.p(0) {
        // ------------------------------------------------ server queries
        "serverstatus" => Ok(serverstatus(server, &lib, &a, visible, caller.ip).await),
        "players" => {
            let (start, count) = (a.num(1, 0), a.num(2, 100));
            server
                .call(move |c| {
                    let mut ids = c.connected_ids();
                    if let Some(vis) = &visible {
                        ids.retain(|i| vis.contains(i));
                    }
                    let list: Vec<Value> =
                        ids.iter().enumerate().skip(start).take(count).map(|(i, id)| c.player_json(id, i)).collect();
                    Ok(json!({"count": ids.len(), "players_loop": list}))
                })
                .await
        }
        "player" => {
            let what = a.p(1).to_string();
            let key = a.p(2).to_string();
            server
                .call(move |c| {
                    let ids = c.connected_ids();
                    if what == "count" {
                        return Ok(json!({"_count": ids.len()}));
                    }
                    let Some(id) = c.resolve_player(&key) else { return err("unknown player") };
                    let idx = ids.iter().position(|x| *x == id).unwrap_or(0);
                    let pj = c.player_json(&id, idx);
                    let val = match what.as_str() {
                        "id" => json!(id),
                        "uuid" => pj["uuid"].clone(),
                        "name" => pj["name"].clone(),
                        "ip" => pj["ip"].clone(),
                        "model" => pj["model"].clone(),
                        "isplayer" => json!(1),
                        "displaytype" => pj["displaytype"].clone(),
                        "canpoweroff" => json!(1),
                        _ => return err("unknown player query"),
                    };
                    Ok(json!({ format!("_{what}"): val }))
                })
                .await
        }
        "version" => Ok(json!({"_version": crate::LMS_VERSION})),
        "can" => Ok(json!({"_can": 1})),
        "date" => Ok(json!({"date_epoch": chrono::Utc::now().timestamp(), "date": chrono::Local::now().to_rfc3339()})),
        "firmwareupgrade" => Ok(json!({"firmwareUpgrade": 0, "relativeFirmwareUrl": ""})),
        "getstring" => {
            let toks = a.p(1).split(',').map(|t| (t.to_string(), json!(t))).collect::<Map<_, _>>();
            Ok(Value::Object(toks))
        }
        "pref" | "playerpref" => Ok(pref(server, pid.as_deref(), &a)),
        "rescan" => {
            if a.p(1) == "?" {
                return Ok(json!({"_rescan": server.scan.running.load(std::sync::atomic::Ordering::Relaxed) as u8}));
            }
            if !caller.admin { return Err("Only an admin can rescan the library".into()); }
            server.rescan(a.p(1) == "full");
            Ok(json!({}))
        }
        "wipecache" => {
            if !caller.admin { return Err("Only an admin can rescan the library".into()); }
            server.rescan(true);
            Ok(json!({}))
        }
        "info" if a.p(1) == "total" => {
            let what = a.p(2);
            let c = lib.counts(kind);
            let val = match what {
                "songs" => json!(c.tracks),
                "albums" => json!(lib.albums(v, &AlbumQuery { kind: Some(kind), ..Default::default() }, 0, 0).0),
                "artists" => json!(lib.artists(v, &ArtistQuery { kind: Some(kind), ..Default::default() }, 0, 0).0),
                "genres" => json!(lib.genres(v, None, 0, 0).0),
                "duration" => json!(c.duration_s),
                _ => return err("unknown info"),
            };
            Ok(json!({ format!("_{what}"): val }))
        }

        // ------------------------------------------------ library
        "artists" => {
            let q = ArtistQuery {
                kind: Some(kind),
                search: a.tag("search"),
                genre: a.tag_u32("genre_id"),
                album: a.tag_u32("album_id"),
                all_roles: a.tag("role_id").is_some(),
                album_artists: a.tag("role_id").map(|r| r.eq_ignore_ascii_case("ALBUMARTIST") || r == "5").unwrap_or(false) || a.tag("album_artists") == Some("1"),
            };
            let (total, rows) = lib.artists(v, &q, a.num(1, 0), a.num(2, 100));
            let items: Vec<Value> = rows
                .iter()
                .map(|ar| {
                    let tk = ar.sort.chars().next().map(|c| c.to_ascii_uppercase().to_string()).unwrap_or_default();
                    json!({"id": ar.id, "artist": ar.name, "textkey": tk})
                })
                .collect();
            Ok(json!({"count": total, "artists_loop": items}))
        }
        "albums" => {
            let shuffle = a.tag_u32("shuffle_seed");
            let sort = match a.tag("sort") {
                Some("new") => AlbumSort::New,
                Some("recentlyplayed") => AlbumSort::RecentlyPlayed,
                Some("artistalbum") | Some("artflow") => AlbumSort::Artist,
                Some("yearalbum") | Some("yearartistalbum") => AlbumSort::Year,
                Some("random") => shuffle.map_or(AlbumSort::Random, AlbumSort::SeededRandom),
                _ => AlbumSort::Title,
            };
            let tags = a.tag("tags").unwrap_or("l");
            if a.tag("sort") == Some("similar") {
                let want = a.num(2, 6);
                let recent = a.tag("recent_albums").into_iter().flat_map(|s| s.split(',')).take(5).filter_map(|s| s.parse::<u32>().ok()).collect();
                let page = lib.similar_to_recent(v, recent, shuffle, a.num(1, 0), want.saturating_add(1));
                let more = page.albums.len() > want;
                let items: Vec<Value> = page.albums.into_iter().take(want).filter_map(|id| lib.album(id)).map(|al| Value::Object(fields::album(&al, tags))).collect();
                return Ok(json!({"count": items.len(), "albums_loop": items, "seed": page.title, "recent_albums": page.recent, "has_more": more}));
            }
            if let Some(id) = a.tag_u32("album_id") {
                let al = lib.album(id).filter(|al| v.is_none() || lib.albums(v, &AlbumQuery { kind: Some(al.kind), ..Default::default() }, 0, usize::MAX).1.iter().any(|x| x.id == id));
                let items: Vec<Value> = al.iter().map(|al| Value::Object(fields::album(al, tags))).collect();
                return Ok(json!({"count": items.len(), "albums_loop": items}));
            }
            let q = AlbumQuery {
                kind: Some(kind),
                search: a.tag("search"),
                artist: a.tag_u32("artist_id"),
                genre: a.tag_u32("genre_id"),
                year: a.tag("year").and_then(|y| y.parse().ok()),
                compilation: a.tag("compilation").map(|c| c == "1"),
                decade: a.tag("decade").and_then(|s| s.parse::<u16>().ok()).map(|year| year / 10 * 10),
                history: match a.tag("album_history") {
                    Some("played") => Some(AlbumHistory::Played),
                    Some("rediscover") => Some(AlbumHistory::Rediscover),
                    Some("unplayed") => Some(AlbumHistory::Unplayed),
                    _ => None,
                },
                sort,
            };
            let (total, rows) = lib.albums(v, &q, a.num(1, 0), a.num(2, 100));
            let ages = (kind == Kind::Audiobook && a.tag("book_ages") == Some("1"))
                .then(|| lib.book_age_minimums(&rows.iter().map(|al| al.id).collect::<Vec<_>>()));
            let items: Vec<Value> = rows.iter().map(|al| {
                let mut fields = fields::album(al, tags);
                if let Some(ages) = &ages {
                    let minimum_age = ages.get(&al.id).copied();
                    fields.insert("minimum_age".into(), json!(minimum_age));
                    fields.insert("age_band".into(), json!(book_age_band(minimum_age)));
                }
                Value::Object(fields)
            }).collect();
            Ok(json!({"count": total, "albums_loop": items}))
        }
        "mixes" => {
            // The controller and the player can have different parental rules.
            let mut views: Vec<_> = view.into_iter().collect();
            let clean = if let Some(player) = pid {
                if caller.restriction.is_some() {
                    views.extend(server.view_for_player(&player));
                }
                server.call(move |c| {
                    c.baby_mode(&player) || (!c.players.contains_key(&player)
                        && c.server.state.lock().players.get(&player).is_some_and(|p| p.baby_mode))
                }).await
            } else { false };
            // Plays are library-wide. Only personalise them with the signed-in
            // listener's favourites, never those of a player’s previous listener.
            let owner = caller.user.as_ref().map(|u| u.key());
            let favourites: Vec<_> = server.state.lock().favorites.iter()
                .filter(|f| f.player.is_none() || f.player == owner)
                .filter(|f| f.url.starts_with("file://") || f.url.starts_with("trill:album:"))
                .map(|f| f.url.clone()).collect();
            let seed = a.tag_u32("shuffle_seed").unwrap_or_else(|| fastrand::u32(..));
            let mixes = tokio::task::spawn_blocking(move || {
                let clean = clean || owner.and_then(|key| crate::prefs::for_key(&lib.db, &key)).is_some_and(|p| p.hide_explicit);
                lib.mixes(&views.iter().map(AsRef::as_ref).collect::<Vec<_>>(), clean, &favourites, seed)
            }).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            Ok(json!(mixes))
        }
        // Mixes to offer while someone types: `bestof suggest term:best of 90s`.
        // `params` go to `bestof play`.
        "bestof" if a.p(1) == "suggest" => {
            let (lib, view, term) = (lib.clone(), view.clone(), a.tag("term").unwrap_or_default().to_string());
            let found = tokio::task::spawn_blocking(move || lib.best_suggestions(view.as_deref(), &term)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            let items: Vec<Value> = found.iter().map(|s| {
                let mut params = Vec::new();
                if let Some(id) = s.best.artist { params.push(format!("artist_id:{id}")); }
                if let Some(id) = s.best.genre { params.push(format!("genre_id:{id}")); }
                if let Some((first, last)) = s.best.years { params.push(if first == last { format!("year:{first}") } else { format!("decade:{first}") }); }
                json!({"name": s.name, "songs": s.songs, "params": params})
            }).collect();
            Ok(json!({"count": items.len(), "suggest_loop": items}))
        }
        "christmas" if a.p(1) != "play" => {
            // Christmas albums (mostly Christmas songs) and the Christmas
            // songs on other albums; `mode:mix|best` gives a list to play.
            if let Some(mode) = a.tag("mode") {
                let clean = if let Some(player) = pid {
                    server.call(move |c| c.baby_mode(&player)).await
                } else { false };
                return Ok(json!({"track_ids": christmas_mix(&lib, v, mode, clean)}));
            }
            let (albums, loose, count) = christmas_albums(&lib, v);
            let albums: Vec<Value> = albums.iter().map(|al| Value::Object(fields::album(al, "lajyS"))).collect();
            let tracks: Vec<Value> = lib.tracks_info(&loose).iter().map(|t| Value::Object(fields::track(t, "galdse", None))).collect();
            Ok(json!({"albums_loop": albums, "titles_loop": tracks, "count": count}))
        }
        "genres" | "years" if a.tag("previews") == Some("1") => {
            // Grouping the library by track tags can take a while on a large
            // collection. Keep it off the async runtime's worker threads.
            tokio::task::spawn_blocking(move || {
                let v = view.as_deref();
                let (start, count) = (a.num(1, 0), a.num(2, 100));
                let seed = a.tag_u32("shuffle_seed").unwrap_or_default();
                if a.p(0) == "genres" {
                    let previews = lib.genre_previews(v, seed).map_err(|e| e.to_string())?;
                    // A profile may know a genre only through its audiobooks.
                    let (_, mut rows) = lib.genres(v, a.tag("search"), 0, usize::MAX);
                    rows.retain(|(id, _)| previews.contains_key(id));
                    let items: Vec<_> = rows.iter().skip(start).take(count)
                        .map(|(id, name)| json!({"id": id, "genre": name, "preview": previews[id]})).collect();
                    Ok(json!({"count": rows.len(), "genres_loop": items}))
                } else {
                    let mut years: Vec<_> = lib.year_previews(v, seed).map_err(|e| e.to_string())?.into_iter().collect();
                    years.sort_unstable_by_key(|(year, _)| std::cmp::Reverse(*year));
                    let items: Vec<_> = years.iter().skip(start).take(count)
                        .map(|(year, preview)| json!({"year": year, "preview": preview})).collect();
                    Ok(json!({"count": years.len(), "years_loop": items}))
                }
            }).await.map_err(|e| e.to_string())?
        }
        "genres" => {
            let (total, rows) = lib.genres(v, a.tag("search"), a.num(1, 0), a.num(2, 100));
            let items: Vec<Value> = rows.iter().map(|(id, name)| json!({"id": id, "genre": name})).collect();
            Ok(json!({"count": total, "genres_loop": items}))
        }
        "years" => {
            let ys = lib.years(v);
            let items: Vec<Value> = page(&ys, a.num(1, 0), a.num(2, 100)).iter().map(|y| json!({"year": y})).collect();
            Ok(json!({"count": ys.len(), "years_loop": items}))
        }
        "titles" | "tracks" | "songs" => {
            let tags = a.tag("tags").unwrap_or(fields::DEFAULT_TRACK_TAGS).to_string();
            let (total, tracks) = tracks_page(&lib, v, &a, kind, a.num(1, 0), a.num(2, 100));
            let want_stats = tags.contains('R') || tags.contains('O');
            let items: Vec<Value> = tracks
                .iter()
                .map(|t| Value::Object(fields::track(t, &tags, if want_stats { lib.stats_for(&t.path) } else { None })))
                .collect();
            Ok(json!({"count": total, "titles_loop": items}))
        }
        "songinfo" => {
            let id = match a.tag_u32("track_id") {
                Some(i) => i,
                None => a.tag("url").and_then(fields::url_to_path).and_then(|p| lib.find_track_by_path(&p)).ok_or("no track")?,
            };
            if v.map(|v| !v.tracks.get(id)).unwrap_or(false) {
                return err("not allowed");
            }
            let t = lib.track(id).ok_or("no track")?;
            let tags = a.tag("tags").unwrap_or("aAlcdegjJKostuyrTIHW");
            let m = fields::track(&t, tags, lib.stats_for(&t.path));
            let items: Vec<Value> = m.into_iter().map(|(k, v)| json!({ k: v })).collect();
            Ok(json!({"count": items.len(), "songinfo_loop": items}))
        }
        "search" => {
            let term = a.tag("term").unwrap_or("");
            let (start, count) = (a.num(1, 0), a.num(2, 10));
            let (nar, ar) = lib.artists(v, &ArtistQuery { kind: Some(kind), search: Some(term), ..Default::default() }, start, count);
            let (nal, al) = lib.albums(v, &AlbumQuery { kind: Some(kind), search: Some(term), ..Default::default() }, start, count);
            let (ntr, tr) = lib.tracks(v, &TrackQuery { kind: Some(kind), search: Some(term), ..Default::default() }, start, count);
            let (nge, ge) = lib.genres(v, Some(term), start, count);
            Ok(json!({
                "count": nar + nal + ntr + nge,
                "contributors_count": nar,
                "contributors_loop": ar.iter().map(|x| json!({"contributor_id": x.id, "contributor": x.name})).collect::<Vec<_>>(),
                "albums_count": nal,
                "albums_loop": al.iter().map(|x| json!({"album_id": x.id, "album": x.title})).collect::<Vec<_>>(),
                "tracks_count": ntr,
                "tracks_loop": tr.iter().map(|x| json!({"track_id": x.id, "track": x.title})).collect::<Vec<_>>(),
                "genres_count": nge,
                "genres_loop": ge.iter().map(|(id, name)| json!({"genre_id": id, "genre": name})).collect::<Vec<_>>(),
            }))
        }
        "musicfolder" | "mediafolder" => Ok(musicfolder(&lib, v, &a, kind)),
        "libraries" => Ok(json!({"count": 2, "folder_loop": [{"id": "music", "name": "Music"}, {"id": "audiobooks", "name": "Audiobooks"}]})),
        "bedtime" if matches!(a.p(1), "prompt" | "dismiss" | "time") => {
            if a.p(1) != "prompt" {
                let user = caller.user.as_ref().ok_or("Sign in to change bedtime reminders")?;
                if a.p(1) == "time" {
                    let time = a.tag("at").and_then(|time| chrono::NaiveTime::parse_from_str(time, "%H:%M").ok())
                        .ok_or("Choose a time for the bedtime reminder")?;
                    crate::prefs::update(&lib.db, user.id, &json!({"bedtime_reminder": time.format("%H:%M").to_string()}))?;
                } else {
                    let key = format!("bedtime:dismissed:{}", user.key());
                    let value = bedtime_night(chrono::Local::now().naive_local()).to_string();
                    lib.db.write(|db| db.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, ?2)", rusqlite::params![key, value]))
                        .map_err(|e| e.to_string())?;
                }
            }
            let key = who.as_deref().unwrap_or("");
            let (start, show) = bedtime_reminder(&lib, key);
            let book = show.then(|| current_bedtime_book(&lib, key, v)).flatten();
            Ok(json!({"start": start.format("%H:%M").to_string(), "show": show,
                "book": book.map(|b| json!({"id": b.id, "title": b.title, "extend": lib.bedtime_tonight(key, b.id)}))}))
        }
        "menu" | "menustatus" => {
            let show_bedtime = who.as_deref().is_some_and(|key| bedtime_reminder(&lib, key).1);
            let book = if show_bedtime { who.as_deref().and_then(|key| current_bedtime_book(&lib, key, v)) } else { None };
            let item = show_bedtime.then(|| crate::jive::bedtime_menu_item(book.as_ref()));
            if a.p(0) == "menustatus" {
                let (item, action) = match item {
                    Some(item) => (item, "add"),
                    None => (json!({"id": crate::jive::BEDTIME_MENU_ID, "node": crate::jive::MUSIC_NODE}), "remove"),
                };
                Ok(json!(["menustatus", [item], action, pid]))
            } else {
                Ok(crate::jive::home_menu(item, &server.plugins, &remote_rules()))
            }
        }
        "radio" if a.p(1) == "items" => crate::plugins::radio::menu(
            &server.plugins, &lib, who.as_deref().unwrap_or_default(), &remote_rules(), &a,
        ).await.map(crate::jive::with_context_menus),
        "internet-radio" => {
            let catalogue = crate::radio::catalogue(&lib.db);
            let blocked = !crate::plugins::radio::allows_live(&remote_rules());
            match a.p(1) {
                "stations" => {
                    let stations: Vec<_> = if catalogue.enabled && !blocked {
                        catalogue.stations.iter().map(crate::radio::listing).collect()
                    } else {
                        Vec::new()
                    };
                    Ok(json!({"enabled": catalogue.enabled, "blocked": blocked, "stations_loop": stations}))
                }
                // Anyone who may listen to live radio can browse the directory;
                // only admins add stations to the household's list.
                "directory" | "filters" if !catalogue.enabled => err("Internet radio is turned off"),
                "directory" | "filters" if blocked => err(crate::parental::Denied::Remote.message()),
                "directory" => crate::radio::directory(crate::radio::DirectoryQuery {
                    name: a.tag("name").map(str::to_owned), tag: a.tag("genre").map(str::to_owned),
                    country: a.tag("country").map(str::to_owned), language: a.tag("language").map(str::to_owned),
                    codec: a.tag("codec").map(str::to_owned), min_bitrate: a.tag_u32("min_bitrate"),
                    order: a.tag("order").map(str::to_owned), offset: a.tag_u32("offset").unwrap_or(0),
                }).await.map_err(|error| {
                    tracing::warn!("Radio Browser: {error}");
                    "The station directory is unavailable just now".to_owned()
                }),
                "filters" => crate::radio::directory_filters().await.map_err(|error| {
                    tracing::warn!("Radio Browser filters: {error}");
                    "The station directory is unavailable just now".to_owned()
                }),
                _ => err("Unknown internet radio command"),
            }
        }
        "podcasts" | crate::plugins::APPLE_PODCASTS => crate::plugins::rss::dispatch(server, &lib, pid.as_deref(), who.as_deref(), &remote_rules(), &a).await,
        name if let Some(plugin) = server.plugins.get(name) => crate::plugins::dispatch(plugin, &lib.db, who.as_deref(), &remote_rules(), &a).await,
        // Move what's playing to another player: `<from> transfer to:<player>`.
        "transfer" => {
            let from = pid.clone().ok_or("no player")?;
            let to = a.tag("to").ok_or("missing to")?.to_string();
            // Like syncing: both players must be this device's to control,
            // and locked players need a signed-in admin.
            if let Some(r) = &caller.restriction
                && !caller.may_control(&to)
            {
                let _ = r;
                return err("Blocked by parental controls: this device can't control that player");
            }
            need_admin(server, caller, &from)?;
            need_admin(server, caller, &to)?;
            server.call(move |c| c.cmd_transfer(&from, &to)).await?;
            Ok(json!({}))
        }
        // Bio and related artists: `artistinfo artist_id:<id>`.
        // A synopsis from Apple for books whose files have none: `bookextra album_id:`.
        "bookextra" => {
            let id = a.tag_u32("album_id").ok_or("missing album_id")?;
            if !book_allowed(&lib, v, id) { return err("not allowed"); }
            Ok(json!({"synopsis": crate::toplists::book_synopsis(lib.clone(), id).await}))
        }
        // An album's introduction (album.nfo, else a data provider): `albuminfo album_id:`.
        "albuminfo" => {
            let id = a.tag_u32("album_id").ok_or("missing album_id")?;
            Ok(match crate::toplists::album_info(lib.clone(), id).await {
                Some((text, source, url)) => json!({"text": text, "source": source, "url": url}),
                None => json!({}),
            })
        }
        // Facts and credits for an album, from every provider in order: `albumdetails album_id:`.
        "albumdetails" => {
            let id = a.tag_u32("album_id").ok_or("missing album_id")?;
            Ok(crate::toplists::album_details(lib.clone(), id).await.unwrap_or_else(|| json!({})))
        }
        // An artist the library doesn't have, by name: `artistinfo artist:<name>`
        // (`artist_id` in the answer when the name is one of ours after all).
        "artistinfo" if a.tag_u32("artist_id").is_none() => {
            let name = a.tag("artist").filter(|n| !n.trim().is_empty()).ok_or("missing artist_id or artist")?.trim().to_string();
            let l2 = lib.clone();
            let n2 = name.clone();
            if let Some(id) = tokio::task::spawn_blocking(move || crate::library::aliases::artist_named(&l2, &n2, None)).await.ok().flatten() {
                return Ok(json!({"artist_id": id}));
            }
            let (info, related) = crate::toplists::outside_artist_info(lib.clone(), &name).await;
            Ok(json!({"name": name, "bio": info.bio, "bio_source": info.bio_source, "bio_url": info.bio_url, "image": info.image,
                "related": related, "related_source": info.related_source}))
        }
        // Artists a data provider knows whose names match a search, leaving
        // out those the library has: `searchartists term:<words>`.
        "searchartists" => {
            let term = a.tag("term").unwrap_or_default().trim().to_string();
            if term.chars().count() < 2 {
                return Ok(json!({"count": 0, "artists": []}));
            }
            let Some((source, found)) = crate::plugins::ask("artist_search", json!({"query": term})).await else {
                return Ok(json!({"count": 0, "artists": []}));
            };
            let l2 = lib.clone();
            // Their search also suggests similar artists: keep the names with every word searched for.
            let artists: Vec<Value> = tokio::task::spawn_blocking(move || {
                let mut seen = std::collections::HashSet::new();
                found["artists"].as_array().into_iter().flatten()
                    .filter(|x| x["name"].as_str().is_some_and(|n| {
                        crate::library::name_matches(n, &term) && seen.insert(crate::library::fold(n)) && crate::library::aliases::artist_named(&l2, n, None).is_none()
                    }))
                    .take(8).cloned().collect()
            }).await.unwrap_or_default();
            Ok(json!({"source": source, "count": artists.len(), "artists": artists}))
        }
        // An artist's records from a data provider, ours marked with `album_id`:
        // `artistalbums artist_id:<id>` or `artistalbums artist:<name>`.
        "artistalbums" => {
            let id = a.tag_u32("artist_id");
            let name = match id {
                Some(id) => lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?1", [id], |r| r.get::<_, String>(0))).map_err(|_| "no such artist")?,
                None => a.tag("artist").filter(|n| !n.trim().is_empty()).ok_or("missing artist_id or artist")?.trim().to_string(),
            };
            Ok(match crate::toplists::artist_albums(lib.clone(), &name, id).await {
                Some((source, albums)) => json!({"source": source, "count": albums.len(), "albums": albums}),
                None => json!({"count": 0, "albums": []}),
            })
        }
        "artistinfo" => {
            let id = a.tag_u32("artist_id").ok_or("missing artist_id")?;
            let author = a.tag("kind") == Some("author");
            let found = crate::toplists::artist_info(lib.clone(), id, author).await;
            // Similar artists worked out from the library (online lists help, but aren't needed).
            let online: Vec<String> = found.as_ref().map(|(i, _)| i.related.clone()).unwrap_or_default();
            let l2 = lib.clone();
            let (similar, aliases) = tokio::task::spawn_blocking(move || {
                let similar = if author { Vec::new() } else { crate::similar::similar(&l2, id, &online, 16) };
                (similar, crate::library::aliases::aliases(&l2, id))
            }).await.unwrap_or_default();
            match found {
                Some((info, related)) => Ok(json!({"bio": info.bio, "bio_source": info.bio_source, "bio_url": info.bio_url, "image": info.image,
                    "related": related, "related_source": info.related_source, "similar": similar, "aliases": aliases})),
                None => Ok(json!({"similar": similar, "aliases": aliases})),
            }
        }
        // An artist's most-played songs worldwide, matched to the library:
        // `toptracks artist_id:<id>`.
        "toptracks" if a.tag_u32("artist_id").is_none() => {
            let name = a.tag("artist").filter(|n| !n.trim().is_empty()).ok_or("missing artist_id or artist")?.trim().to_string();
            Ok(match crate::toplists::top_tracks_named(&name, a.tag("chart") == Some("best")).await {
                Some((source, items)) => json!({"count": items.len(), "items": items, "source": source}),
                None => json!({"count": 0, "items": [], "source": null}),
            })
        }
        "toptracks" => {
            let id = a.tag_u32("artist_id").ok_or("missing artist_id")?;
            // `chart:best`: best-known of all time rather than popular now.
            let best = a.tag("chart") == Some("best");
            let Some((source, mut items)) = crate::toplists::chart(lib.clone(), id, best).await else {
                return Ok(json!({"count": 0, "items": [], "source": null}));
            };
            // Songs this player's rules don't allow count as "not in the library".
            if let Some(v) = v {
                for it in &mut items {
                    if it.track_id.map(|t| !v.tracks.get(t)).unwrap_or(false) {
                        it.track_id = None;
                        it.album_id = None;
                    }
                }
            }
            Ok(json!({"count": items.len(), "items": items, "source": source}))
        }
        // How popular each song on an album is: `albumpopularity album_id:<id>`.
        "albumpopularity" => {
            let id = a.tag_u32("album_id").ok_or("missing album_id")?;
            let scores = crate::toplists::album_popularity(lib.clone(), id).await;
            let map: serde_json::Map<String, Value> = scores.into_iter().map(|(t, n)| (t.to_string(), json!(n))).collect();
            Ok(json!({"tracks": map}))
        }
        // Nudge live radio's song/lyrics timing: `radiosync adjust:+1000`.
        "radiosync" => {
            let plugin = server.plugins.get(a.tag("provider").unwrap_or("bbc")).ok_or("Unknown radio provider")?;
            if plugin.manifest.source_prefix.is_none() || !plugin.active() || remote_rules().iter().any(|rule| !rule.allow_remote) {
                return err("Radio provider unavailable");
            }
            let cur = plugin.timing_ms();
            let new = match a.tag("adjust").and_then(|v| v.trim_start_matches('+').parse::<i64>().ok()) {
                Some(d) => cur.saturating_add(d).clamp(-120_000, 120_000),
                None => cur,
            };
            if new != cur {
                plugin.change(&server.lib.db, crate::plugins::Change::Settings { hidden: None, timing_ms: Some(new), values: None })?;
            }
            Ok(json!({"offset_ms": new}))
        }
        "listening" => {
            let Some(listener) = who.as_deref() else { return Ok(json!({"count": 0, "items": []})) };
            let places = lib.listening(listener, v, kind).map_err(|e| e.to_string())?;
            let items: Vec<_> = places.iter().skip(a.num(1, 0)).take(a.num(2, 20)).collect();
            Ok(json!({"count": places.len(), "items": items}))
        }
        "bookinfo" => {
            let album = a.tag_u32("album_id").ok_or("missing album_id")?;
            let al = lib.album(album).ok_or("unknown book")?;
            if !book_allowed(&lib, v, album) { return err("not allowed"); }
            let parts: Vec<Value> = lib
                .book_parts(album)
                .iter()
                .map(|p| json!({"track_id": p.track_id, "title": p.title, "start_ms": p.start_ms, "duration_ms": p.duration_ms}))
                .collect();
            let listener = who.as_deref();
            let progress = listener.and_then(|key| lib.book_progress(key, album));
            let details = lib.book_details(album);
            let age_rating = lib.book_age_rating(album);
            let age_band = book_age_band(age_rating.as_ref().and_then(|rating| rating.minimum_age));
            let nights: Vec<Value> = listener.into_iter()
                .flat_map(|key| lib.book_sessions(key, album, 14))
                .map(|s| json!({"start_ms": s.start_ms, "end_ms": s.end_ms, "started": s.started, "ended": s.ended}))
                .collect();
            let (recap, new) = pid.as_deref().map(|id| server.bedtime_minutes(id))
                .unwrap_or((crate::prefs::BEDTIME_RECAP_MIN, crate::prefs::BEDTIME_NEW_MIN));
            Ok(json!({
                "album_id": al.id, "title": al.title, "author": al.artist, "duration_ms": al.duration_ms,
                "artwork_track_id": al.art_track, "parts": parts,
                "position_ms": progress.as_ref().map(|p| p.book_ms), "updated": progress.as_ref().map(|p| p.updated),
                "nights": nights, "bedtime_recap_min": recap, "bedtime_new_min": new,
                "current_bedtime_book": listener.and_then(|key| lib.bedtime_book(key)) == Some(album),
                "bedtime_extend": pid.as_deref().is_some_and(|id| server.bedtime_now(id)) && listener.is_some_and(|key| lib.bedtime_tonight(key, album)),
                "child_safe": lib.book_child_safe(album),
                "age_rating": age_rating, "age_band": age_band,
                "series": lib.book_series(album).map(|(s, p)| json!({"name": s, "part": p})),
                "author_id": al.artist_id,
                // One tag often lists everyone: "A, B, C".
                "narrators": details.0.iter().flat_map(|n| n.split(',').map(|x| x.trim().to_string())).filter(|n| !n.is_empty()).collect::<Vec<_>>(),
                "synopsis": details.1.as_ref().map(|d| d.0.clone()),
            }))
        }
        // Book series (from the files' tags), each with its books in reading
        // order; books this player may not play are left out.
        "books" if a.p(1) == "series" => {
            let rows: Vec<Value> = lib
                .series_list()
                .into_iter()
                .filter_map(|crate::library::books::Series { name, books, with_author }| {
                    let books: Vec<Value> = books
                        .into_iter()
                        .filter(|(album, _)| book_allowed(&lib, v, *album))
                        .filter_map(|(album, part)| {
                            let al = lib.album(album)?;
                            Some(json!({"album_id": al.id, "part": part, "title": al.title, "author": al.artist, "author_id": al.artist_id,
                                "artwork_track_id": al.art_track, "year": al.year, "duration_ms": al.duration_ms}))
                        })
                        .collect();
                    (!books.is_empty()).then(|| json!({"name": name, "count": books.len(), "books": books, "with_author": with_author}))
                })
                .collect();
            Ok(json!({"count": rows.len(), "series_loop": rows}))
        }
        "books" if a.p(1) == "seriesinfo" => {
            let name = a.tag("name").ok_or("missing name")?;
            Ok(match crate::toplists::series_info(name).await {
                Some((text, url, source)) => json!({"text": text, "url": url, "source": source}),
                None => json!({}),
            })
        }
        "books" if a.p(1) == "inprogress" => {
            let Some(listener) = who.as_deref() else { return Ok(json!({"count": 0, "books_loop": []})) };
            let rows: Vec<Value> = lib
                .books_in_progress(listener)
                .iter()
                .filter_map(|p| {
                    if !book_allowed(&lib, v, p.album_id) { return None; }
                    let al = lib.album(p.album_id)?;
                    Some(json!({"album_id": al.id, "title": al.title, "author": al.artist, "artwork_track_id": al.art_track,
                        "position_ms": p.book_ms, "duration_ms": p.total_ms, "updated": p.updated}))
                })
                .collect();
            let count = rows.len();
            let mut items: Vec<_> = rows.into_iter().skip(a.num(2, 0)).take(a.num(3, usize::MAX)).collect();
            let ids: Vec<_> = items.iter().filter_map(|book| book["album_id"].as_u64().map(|id| id as u32)).collect();
            let ages = lib.book_age_minimums(&ids);
            for (book, id) in items.iter_mut().zip(ids) {
                let minimum_age = ages.get(&id).copied();
                book["minimum_age"] = json!(minimum_age);
                book["age_band"] = json!(book_age_band(minimum_age));
            }
            Ok(json!({"count": count, "books_loop": items}))
        }
        "books" if a.p(1) == "browse" => {
            let person_age = caller.user.as_ref().and_then(|u| u.book_age);
            let player_age = pid.as_deref().and_then(|id| server.book_age_for_player(id));
            books_browse(&lib, v, who.as_deref(), person_age.into_iter().chain(player_age).min(), &a)
        }
        "trackinfo" => {
            let id = a.tag_u32("track_id").ok_or("missing track_id")?;
            if v.is_some_and(|view| !view.tracks.get(id)) {
                return err("not allowed");
            }
            let owner = favorite_owner(server, caller, pid.as_deref(), who).await;
            let url = lib.track(id).map(|t| fields::track_url(&t.path)).unwrap_or_default();
            Ok(crate::jive::trackinfo(&lib, id, is_favorite(server, owner.as_deref(), &url)))
        }
        // The + menu on a Squeezebox Radio, for an item in a list or the queue.
        // Always a menu, even to say no: SqueezePlay can't show an error here.
        "contextmenu" => {
            let owner = favorite_owner(server, caller, pid.as_deref(), who).await;
            Ok(match picked(server, pid.as_deref(), v, &a).await {
                Ok(p) => {
                    let saved = p.url.as_deref().is_some_and(|url| is_favorite(server, owner.as_deref(), url));
                    match p.track {
                        Some(id) => crate::jive::trackinfo(&lib, id, saved),
                        None => crate::jive::context_menu(&p.title, p.sel, p.url.as_deref().map(|url| (url, saved))),
                    }
                }
                Err(e) => crate::jive::message_menu(&e),
            })
        }
        // Holding a Radio's preset button: `jivefavorites set_preset key:1`.
        "jivefavorites" if a.p(1) == "set_preset" => {
            let player = pid.clone().ok_or("choose a player first")?;
            let key = a.tag("key").and_then(|k| k.parse::<u8>().ok()).filter(|n| (1..=6).contains(n)).ok_or("Presets are 1 to 6")?;
            let p = picked(server, Some(&player), v, &a).await?;
            let mut url = p.url.ok_or("Presets hold songs, albums and stations")?;
            let mut title = p.title;
            // A chapter stands for its book, which carries on where it was left.
            if let Some(book) = p.track.and_then(|id| lib.track(id)).filter(|t| t.kind == Kind::Audiobook)
                .and_then(|t| lib.album(t.album_id?)) {
                url = format!("trill:album:{}", book.id);
                title = book.title;
            }
            check_favorite_access(server, &remote_rules(), &url)?;
            let preset = crate::state::Preset { title: title.clone(), url };
            server.call(move |c| c.set_preset(&player, key, preset)).await?;
            Ok(json!({"title": title}))
        }
        // Pressing one (`button preset_1.single`).
        "preset" => {
            let player = pid.clone().ok_or("choose a player first")?;
            let key = a.p(1).parse::<u8>().map_err(|_| "Presets are 1 to 6")?;
            let player2 = player.clone();
            let preset = server.call(move |c| c.preset(&player2, key)).await.ok_or("Nothing is saved on that preset")?;
            play_saved(server, &player, who.as_deref(), v, &remote_rules(), &preset.url, &preset.title, &Args::default()).await
        }
        // Popups are pushed to these subscribers as things happen (cometd.rs).
        "displaystatus" => Ok(json!({})),
        "jiveapplets" => Ok(crate::applets::list(a.tag("target"))),
        // The Classical section: `classical home`, `classical composer
        // composer_id:N`, `classical work work_id:N`, `classical notes
        // track_id:N`, `classical intro work_id:N`, `classical about
        // composer_id:N`, `classical album album_id:N` and (admins)
        // `classical mark album_id:N classical:1|0|auto`.
        "classical" => {
            let num = |k: &str| a.tag(k).and_then(|x| x.parse::<i64>().ok()).ok_or_else(|| format!("missing {k}"));
            let db = |e: rusqlite::Error| e.to_string();
            match a.p(1) {
                // How many albums, and which artists are composers (their
                // artist links open the composer page).
                "count" => lib.db.read(|c| {
                    let n: i64 = c.query_row("SELECT COUNT(DISTINCT album_id) FROM classical_tracks", [], |r| r.get(0))?;
                    let mut st = c.prepare("SELECT artist_id, id FROM classical_composers WHERE artist_id IS NOT NULL
                        AND id IN (SELECT composer_id FROM classical_tracks)")?;
                    let artists: serde_json::Map<String, Value> = st.query_map([], |r| Ok((r.get::<_, i64>(0)?.to_string(), json!(r.get::<_, i64>(1)?))))?
                        .collect::<Result<_, _>>()?;
                    Ok(json!({"albums": n, "artists": artists}))
                }).map_err(db),
                "home" => crate::classical::home(&lib, v).map_err(db),
                "works" => crate::classical::works(&lib, v).map_err(db),
                "performers" => crate::classical::performer_list(&lib, v).map_err(db),
                "composer" => crate::classical::composer(&lib, v, num("composer_id")?).map_err(db)?.ok_or_else(|| "No such composer".into()),
                // The composer an artist is, for their works on the artist page.
                "for_artist" => {
                    let artist = num("artist_id")?;
                    let id: Option<i64> = lib.db.read(|c| rusqlite::OptionalExtension::optional(c.query_row(
                        "SELECT id FROM classical_composers WHERE artist_id = ?1", [artist], |r| r.get(0)))).map_err(db)?;
                    Ok(match id {
                        Some(id) => crate::classical::composer(&lib, v, id).map_err(db)?.unwrap_or_else(|| json!({})),
                        None => json!({}),
                    })
                }
                "work" => crate::classical::work(&lib, v, num("work_id")?).map_err(db)?.ok_or_else(|| "No such work".into()),
                "notes" => Ok(crate::classical::notes(&lib, v, a.tag_u32("track_id").ok_or("missing track_id")?).map_err(db)?
                    .unwrap_or_else(|| json!({"classical": false}))),
                "album" => {
                    let id = a.tag_u32("album_id").ok_or("missing album_id")?;
                    let mut state = crate::classical::album_state(&lib, id).map_err(db)?;
                    state["tracks"] = crate::classical::album_tracks(&lib, id).map_err(db)?;
                    Ok(state)
                }
                "intro" => {
                    let id = num("work_id")?;
                    let found: Option<(String, String, Option<String>)> = lib.db.read(|c| rusqlite::OptionalExtension::optional(c.query_row(
                        "SELECT c.name, w.title, w.catalogue FROM classical_works w JOIN classical_composers c ON c.id = w.composer_id WHERE w.id = ?1",
                        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))).map_err(db)?;
                    let Some((composer, title, catalogue)) = found else { return err("No such work") };
                    Ok(match crate::toplists::work_info(&composer, &title, catalogue.as_deref()).await {
                        Some((text, url, source)) => json!({"text": text, "url": url, "source": source}),
                        None => crate::classical::introduction(&composer, Some(&title)).unwrap_or_else(|| json!({})),
                    })
                }
                "about" => {
                    let id = num("composer_id")?;
                    let name: Option<String> = lib.db.read(|c| rusqlite::OptionalExtension::optional(c.query_row(
                        "SELECT name FROM classical_composers WHERE id = ?1", [id], |r| r.get(0)))).map_err(db)?;
                    let Some(name) = name else { return err("No such composer") };
                    // Traditional is an attribution, not an artist to look up.
                    if name == "Traditional" { return Ok(json!({})); }
                    let (info, _) = crate::toplists::outside_artist_info(lib.clone(), &name).await;
                    if info.bio.as_deref().is_none_or(|text| text.trim().is_empty())
                        && let Some(mut intro) = crate::classical::introduction(&name, None)
                    {
                        intro["image"] = json!(info.image);
                        return Ok(intro);
                    }
                    Ok(json!({"text": info.bio, "url": info.bio_url, "source": info.bio_source, "image": info.image}))
                }
                // Move albums out of Music into the Classical library:
                // `classical move album_id:1,2,3`.
                "move" => {
                    if !caller.admin {
                        return err("Only an admin can change the Classical section");
                    }
                    let ids: Vec<u32> = a.tag("album_id").unwrap_or_default().split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if ids.is_empty() {
                        return err("missing album_id");
                    }
                    let s2 = server.clone();
                    let moved = tokio::task::spawn_blocking(move || crate::classical::mover::move_albums(&s2, &ids))
                        .await.map_err(|e| e.to_string())??;
                    Ok(json!({"moved": moved}))
                }
                _ => err("unknown classical command"),
            }
        }
        // The long description of a recorded programme or podcast episode,
        // to read while it plays: `episodenotes url:<queue url>`.
        "episodenotes" => {
            let url = a.tag("url").ok_or("missing url")?;
            let text = match crate::podcasts::episode_id(url) {
                Some(id) => crate::podcasts::episode_description(&server.lib, id),
                None => server.plugins.source(url).and_then(|p| p.episode_metadata(url)).map(|e| e.description),
            };
            Ok(json!({"description": text.unwrap_or_default()}))
        }
        "lyrics" => {
            let fetch = a.tag("fetch") != Some("0");
            // A song outside the library: given by artist/title, or the
            // radio song the player is hearing.
            let mut song = a.tag("artist").zip(a.tag("title")).map(|(x, y)| (x.to_string(), y.to_string()));
            let id = match a.tag_u32("track_id") {
                Some(i) => Some(i),
                None if song.is_some() => None,
                None => {
                    let p = pid.clone().ok_or("missing track_id")?;
                    let (id, radio) = server
                        .call(move |c| {
                            let m = c.master_of(&p);
                            let mp = c.players.get(&m)?;
                            let radio = mp.radio.as_ref().filter(|h| !h.title.is_empty()).map(|h| (h.artist.clone(), h.title.clone()));
                            match mp.queue.get(mp.cur.as_ref().map(|x| x.pos).unwrap_or(mp.index))? {
                                Item::Track(t) => Some((Some(*t), None)),
                                _ => Some((None, radio)),
                            }
                        })
                        .await
                        .ok_or("nothing playing")?;
                    song = radio;
                    if id.is_none() && song.is_none() {
                        return err("nothing playing");
                    }
                    id
                }
            };
            let Some(id) = id else {
                let (artist, title) = song.unwrap_or_default();
                let found = lib.lyrics_for_song(&artist, &title, &server.cfg.lyrics_cache(), fetch).await;
                if a.p(1) == "items" {
                    return Ok(crate::jive::lyrics_items(&title, found.as_ref().map(|l| l.plain.as_str())));
                }
                return Ok(match found {
                    Some(l) => json!({"artist": artist, "title": title, "synced": l.synced, "plain": l.plain}),
                    None => json!({"artist": artist, "title": title, "synced": [], "plain": ""}),
                });
            };
            if v.map(|v| !v.tracks.get(id)).unwrap_or(false) {
                return err("not allowed");
            }
            let found = lib.lyrics(id, fetch).await;
            if a.p(1) == "items" {
                let title = lib.track(id).map(|t| t.title).unwrap_or_default();
                return Ok(crate::jive::lyrics_items(&title, found.as_ref().map(|l| l.plain.as_str())));
            }
            Ok(match found {
                Some(l) => json!({"track_id": id, "synced": l.synced, "plain": l.plain}),
                None => json!({"track_id": id, "synced": [], "plain": ""}),
            })
        }
        // An artist's top tracks as a menu (players and the TV): the songs we have.
        "browselibrary" if a.tag("mode") == Some("toptracks") => {
            let id = a.tag_u32("artist_id").ok_or("missing artist_id")?;
            let (start, count) = (a.num(2, 0), a.num(3, 100));
            let items: Vec<_> = crate::toplists::top_tracks(lib.clone(), id).await.map(|(_, i)| i).unwrap_or_default()
                .into_iter().filter(|i| i.track_id.is_some_and(|t| v.as_ref().is_none_or(|v| v.tracks.get(t)))).collect();
            let ids: Vec<String> = items.iter().filter_map(|i| i.track_id.map(|t| t.to_string())).collect();
            let mut rows = Vec::new();
            if !ids.is_empty() {
                let all = json!({"cmd": ["playlistcontrol"], "params": {"cmd": "load", "track_id": ids.join(","), "menu": 1}, "nextWindow": "nowPlaying"});
                rows.push(json!({"text": format!("Play all {}", ids.len()), "style": "itemplay", "icon": "icons/best.png", "actions": {"go": all, "play": all}}));
            }
            for (n, i) in items.iter().enumerate() {
                let Some(t) = i.track_id else { continue };
                // Play from this song through the rest of the list.
                let from = json!({"cmd": ["playlistcontrol"], "params": {"cmd": "load", "track_id": ids[n..].join(","), "menu": 1}, "nextWindow": "nowPlaying"});
                let one = |cmd: &str| json!({"cmd": ["playlistcontrol"], "params": {"cmd": cmd, "track_id": t.to_string(), "menu": 1}});
                rows.push(json!({"text": format!("{}\n{}", i.top.title, i.local_album.clone().unwrap_or_default()), "icon-id": t.to_string(), "style": "itemplay",
                    "actions": {"go": from, "play": from, "add": one("add"), "add-hold": one("insert")}}));
            }
            let total = rows.len();
            let rows: Vec<_> = rows.into_iter().skip(start).take(count).collect();
            Ok(crate::jive::with_context_menus(json!({"count": total, "offset": start, "item_loop": rows, "window": {"text": "Top tracks"}})))
        }
        "browselibrary" => {
            let mut menu = crate::jive::browselibrary(&lib, v, who.as_deref(), &a);
            if a.tag("mode") == Some("search") && let Some(term) = a.tag("search")
                && let Some(rows) = menu["item_loop"].as_array_mut()
            {
                let providers: Vec<_> = server.plugins.navigation()
                    .filter(|(plugin, _)| plugin.provides_recorded() && crate::plugins::radio::allows_recorded(&remote_rules()))
                    .map(|(plugin, nav)| (&plugin.manifest.id[..], &nav.label[..])).collect();
                if !providers.is_empty() {
                    rows.retain(|row| row["text"] != "No matches");
                    rows.extend(providers.into_iter().map(|(id, name)| json!({"text": name,
                        "actions":{"go":{"cmd":[id,"items"],"params":{"mode":"search","search":term,"menu":1}}}})));
                    menu["count"] = json!(rows.len());
                }
            }
            Ok(crate::jive::with_context_menus(menu))
        }
        "savedplaylists" => {
            let user = caller.user.as_ref().ok_or("Sign in to use saved playlists")?;
            let rules = remote_rules();
            saved_playlists(server, user.id, pid, v, &rules, &a).await
        }
        "playlists" => Ok(json!({"count": 0, "playlists_loop": []})),
        "favorites" => {
            let restricted = caller.restriction.is_some();
            let owner = favorite_owner(server, caller, pid.as_deref(), who).await;
            favorites(server, pid.as_deref(), owner.as_deref(), restricted, v, &remote_rules(), &a).await
        }
        "artwork" | "listen" | "subscribe" => Ok(json!({})),
        "syncgroups" => Ok(server
            .call(move |c| {
                let mut groups = Vec::new();
                for id in c.players.keys() {
                    if c.master_of(id) == *id {
                        let g = c.group(id);
                        if g.len() > 1 {
                            let names: Vec<String> = g.iter().map(|x| c.players[x].name.clone()).collect();
                            groups.push(json!({"sync_members": g.join(","), "sync_member_names": names.join(",")}));
                        }
                    }
                }
                json!({"syncgroups_loop": groups})
            })
            .await),


        // Load the visible episode list in one operation, including mixed
        // podcast/radio lists. Apply the single-URL rules to every item.
        "playlist" if a.p(1) == "play" && a.tag("episodes").is_some() => {
            let player = pid.as_ref().ok_or("choose a player first")?.clone();
            let episodes: Vec<(String, String)> = serde_json::from_str(a.tag("episodes").unwrap()).map_err(|_| "Invalid episodes")?;
            let (first, _) = episodes.first().ok_or("No episodes")?;
            let rules = remote_rules();
            let resume = who.as_deref().map_or(0, |listener| server.plugins.recorded_resume(&lib, listener, first));
            let mut items = Vec::with_capacity(episodes.len());
            for (url, title) in episodes {
                if crate::podcasts::episode_id(&url).is_none() && !server.plugins.source(&url).is_some_and(|p| p.recorded_source(&url)) {
                    return err("Invalid episode source");
                }
                check_favorite_access(server, &rules, &url)?;
                items.push(Item::Url { url, title });
            }
            let revision = a.tag("queue_revision").map(str::to_owned);
            server.call(move |c| {
                c.check_revision(&player, revision.as_deref())?;
                c.queue_load_at(&player, items, 0, true, resume)?;
                Ok(json!({"resumed_ms":resume}))
            }).await
        }
        // ------------------------------------------------ player commands
        _ => {
            let Some(pid) = pid else { return err(format!("unknown command or missing player: {}", a.p(0))) };
            player_command(server, caller, &lib, view, pid, who.clone(), a).await
        }
    }
}

/// Which library a request is about: `library_id:audiobooks` selects the
/// audiobook library; everything else is music (audiobooks never mix in).
/// One version of each Christmas song: `best` is the 40 standards and hits
/// (recorded by many, on compilations, played most), shuffled; otherwise a
/// shuffled mix of up to 100.
pub fn christmas_mix(lib: &Library, v: Option<&View>, mode: &str, clean: bool) -> Vec<TrackId> {
    let all: Vec<_> = lib.christmas_tracks(clean).into_iter().filter(|t| v.is_none_or(|v| v.tracks.get(t.0))).collect();
    let mut versions: HashMap<String, u32> = HashMap::new();
    for t in &all {
        *versions.entry(christmas_song(&t.2)).or_default() += 1;
    }
    let mut pool: Vec<_> = all.iter().map(|t| (t, fastrand::u32(0..1000))).collect();
    if mode == "best" {
        let score = |t: &(TrackId, Option<u32>, String, u32, bool)| versions[&christmas_song(&t.2)] * 2 + t.3 * 3 + if t.4 { 3 } else { 0 };
        pool.sort_by_key(|(t, r)| (std::cmp::Reverse(score(t)), *r));
    } else {
        pool.sort_by_key(|(_, r)| *r);
    }
    let mut seen = std::collections::HashSet::new();
    let mut ids: Vec<TrackId> = pool.into_iter().filter(|(t, _)| seen.insert(christmas_song(&t.2))).map(|(t, _)| t.0).take(if mode == "best" { 40 } else { 100 }).collect();
    if mode == "best" {
        fastrand::shuffle(&mut ids);
    }
    ids
}

/// A song regardless of version: "Last Christmas (live)" is "last christmas".
fn christmas_song(title: &str) -> String {
    crate::library::fold(title.split(['(', '[']).next().unwrap_or(title))
}

/// Albums that are mostly Christmas songs, and the Christmas songs on others.
pub fn christmas_albums(lib: &Library, v: Option<&View>) -> (Vec<crate::library::AlbumInfo>, Vec<TrackId>, usize) {
    // Finding them reads every title (a fifth of a second): kept until the library changes.
    type Found = Vec<(TrackId, Option<crate::library::AlbumId>, String, u32, bool)>;
    static KEPT: parking_lot::Mutex<Option<(u64, std::sync::Arc<Found>)>> = parking_lot::Mutex::new(None);
    let generation = lib.generation();
    let kept = KEPT.lock().as_ref().filter(|(g, _)| *g == generation).map(|(_, found)| found.clone());
    let found = kept.unwrap_or_else(|| {
        let found = std::sync::Arc::new(lib.christmas_tracks(false));
        *KEPT.lock() = Some((generation, found.clone()));
        found
    });
    let all: Vec<_> = found.iter().cloned().filter(|t| v.is_none_or(|v| v.tracks.get(t.0))).collect();
    let mut per_album: HashMap<u32, usize> = HashMap::new();
    for t in &all {
        if let Some(al) = t.1 {
            *per_album.entry(al).or_default() += 1;
        }
    }
    let (mut albums, mut chosen, mut seen) = (vec![], std::collections::HashSet::new(), std::collections::HashSet::new());
    for t in &all {
        let Some(id) = t.1 else { continue };
        if seen.insert(id)
            && let Some(al) = lib.album(id).filter(|al| per_album[&id] * 10 >= al.tracks as usize * 6)
        {
            chosen.insert(id);
            albums.push(al);
        }
    }
    let loose = all.iter().filter(|t| t.1.is_none_or(|a| !chosen.contains(&a))).map(|t| t.0).collect();
    (albums, loose, all.len())
}

fn library_kind(a: &Args) -> Kind {
    match a.tag("library_id") {
        Some("audiobooks") | Some("books") | Some("1") => Kind::Audiobook,
        _ => Kind::Music,
    }
}

fn track_query<'a>(a: &'a Args, kind: Kind) -> TrackQuery<'a> {
    let sort = match a.tag("sort") {
        Some("title") => Some(TrackSort::Title),
        Some("tracknum") => Some(TrackSort::TrackNum),
        Some("albumtrack") => Some(TrackSort::AlbumTrack),
        Some("random") => Some(TrackSort::Random),
        Some("new") => Some(TrackSort::New),
        _ => None,
    };
    let album = a.tag_u32("album_id");
    TrackQuery {
        // A specific album may be an audiobook; generic browsing is per library.
        kind: if album.is_some() { None } else { Some(kind) },
        search: a.tag("search"),
        album,
        artist: a.tag_u32("artist_id"),
        genre: a.tag_u32("genre_id"),
        year: a.tag("year").and_then(|y| y.parse().ok()),
        dir: None,
        sort,
    }
}

fn folder_arg(a: &Args) -> Option<u32> {
    a.tag_u32("folder_id").filter(|f| *f >= FOLDER_ID_BASE).map(|f| f - FOLDER_ID_BASE)
}

/// All track ids selected by tagged params (track_id list, folder, filters).
fn track_ids_for(lib: &Library, v: Option<&View>, a: &Args, kind: Kind) -> Vec<TrackId> {
    let allowed = |t: &TrackId| v.map(|v| v.tracks.get(*t)).unwrap_or(true);
    if let Some(ids) = a.tag("track_id") {
        return ids.split(',').filter_map(|s| s.trim().parse().ok()).filter(allowed).collect();
    }
    if let Some(dir) = folder_arg(a) {
        return lib.dir_track_ids_recursive(dir).into_iter().filter(allowed).collect();
    }
    lib.track_ids(v, &track_query(a, kind))
}

fn tracks_page(lib: &Library, v: Option<&View>, a: &Args, kind: Kind, start: usize, count: usize) -> (usize, Vec<crate::library::TrackInfo>) {
    if a.tag("track_id").is_some() || folder_arg(a).is_some() {
        let ids = track_ids_for(lib, v, a, kind);
        let total = ids.len();
        let ids: Vec<u32> = ids.into_iter().skip(start).take(count).collect();
        return (total, lib.tracks_info(&ids));
    }
    lib.tracks(v, &track_query(a, kind), start, count)
}

fn musicfolder(lib: &Library, v: Option<&View>, a: &Args, kind: Kind) -> Value {
    let folder = folder_arg(a);
    let roots = lib.roots(kind);
    let dirs = match folder {
        Some(d) => lib.dir_children(d),
        None if roots.len() == 1 => lib.dir_children(roots[0].id),
        None => roots.clone(),
    };
    let mut items: Vec<Value> = Vec::new();
    for d in dirs {
        if v.is_some() && !lib.dir_track_ids_recursive(d.id).iter().any(|t| v.map(|v| v.tracks.get(*t)).unwrap_or(true)) {
            continue; // hide folders with nothing this player may play
        }
        items.push(json!({"id": d.id + FOLDER_ID_BASE, "filename": d.name, "type": "folder"}));
    }
    let tdir = folder.or_else(|| if roots.len() == 1 { Some(roots[0].id) } else { None });
    if let Some(d) = tdir {
        let ids: Vec<u32> = lib.dir_track_ids(d).into_iter().filter(|t| v.map(|v| v.tracks.get(*t)).unwrap_or(true)).collect();
        for t in lib.tracks_info(&ids) {
            items.push(json!({"id": t.id, "filename": t.title, "type": "track", "url": fields::track_url(&t.path), "coverid": t.id.to_string()}));
        }
    }
    let total = items.len();
    let (s, c) = (a.num(1, 0), a.num(2, 100));
    let items: Vec<Value> = items.into_iter().skip(s).take(c).collect();
    json!({"count": total, "folder_loop": items})
}

async fn serverstatus(server: &Arc<Server>, lib: &Library, a: &Args, visible: Option<Vec<String>>, caller_ip: Option<IpAddr>) -> Value {
    let (start, count) = (a.num(1, 0), a.num(2, 50));
    let caller_ip = if a.tag("local_player") == Some("1") { caller_ip.map(|ip| ip.to_canonical()) } else { None };
    let picker = a.tag("picker") == Some("1");
    let (players, native_ips, states) = server
        .call(move |c| {
            let native_ips = caller_ip.map(|_| c.players.values()
                .filter(|p| p.model != crate::webplayer::MODEL)
                .filter_map(|p| p.conn.as_ref().map(|conn| conn.ip.to_canonical()))
                .collect::<Vec<_>>());
            let mut ids = c.connected_ids();
            if let Some(vis) = &visible {
                ids.retain(|i| vis.contains(i));
            }
            let page = ids.iter().enumerate().skip(start).take(count);
            let states = picker.then(|| page.clone().map(|(_, id)| (id.clone(), c.picker_state(id))).collect::<Map<String, Value>>());
            let players = page.map(|(i, id)| c.player_json(id, i)).collect::<Vec<_>>();
            (players, native_ips, states)
        })
        .await;
    let scanning = server.scan.running.load(std::sync::atomic::Ordering::Relaxed);
    let c = lib.counts(Kind::Music);
    let mut r = json!({
        "lastscan": lib.last_scan().to_string(),
        "version": crate::LMS_VERSION,
        "uuid": server.uuid,
        "mac": server_mac(),
        "ip": server.cfg.network.advertise.or_else(|| crate::slimproto::local_ip_for("10.255.255.255:9".parse().unwrap())).map(|i| i.to_string()).unwrap_or_default(),
        "httpport": server.cfg.network.http_port.to_string(),
        "info total albums": c.albums,
        "info total artists": c.artists,
        "info total genres": c.genres,
        "info total songs": c.tracks,
        "info total duration": c.duration_s,
        "info total audiobooks": c.books,
        "player count": players.len(),
        "players_loop": players,
        "other player count": 0,
        "sn player count": 0,
        "trill": env!("CARGO_PKG_VERSION"),
    });
    if let (Some(ip), Some(native_ips)) = (caller_ip, native_ips) {
        // Clients and players on the server itself can use separate local addresses.
        let on_server = |ip: IpAddr| ip.is_loopback() || UdpSocket::bind((ip, 0)).is_ok();
        let local = native_ips.contains(&ip) || (!native_ips.is_empty() && on_server(ip) && native_ips.into_iter().any(on_server));
        r["local_player"] = json!(local);
    }
    if let Some(states) = states {
        r["picker_states"] = json!(states);
    }
    // `prefs:a,b` asks for server preferences alongside the status, as LMS
    // does; Home Assistant names the server from `prefs:libraryname`.
    for name in a.tag("prefs").unwrap_or("").split(',').map(str::trim).filter(|n| !n.is_empty()) {
        r[name] = pref_value(server, None, name);
    }
    if scanning {
        r["rescan"] = json!(1);
        r["progressname"] = json!(server.scan.phase.lock().clone());
        r["progressdone"] = json!(server.scan.read.load(std::sync::atomic::Ordering::Relaxed));
        r["progresstotal"] = json!(server.scan.to_read.load(std::sync::atomic::Ordering::Relaxed));
    }
    r
}

fn pref(server: &Arc<Server>, pid: Option<&str>, a: &Args) -> Value {
    // `pref <name> ?` / `playerpref <name> ?` – return sensible defaults.
    let val = pref_value(server, pid, a.p(1));
    json!({"_p2": val, "_value": val})
}

fn pref_value(server: &Arc<Server>, pid: Option<&str>, name: &str) -> Value {
    match name {
        "language" => json!("EN"),
        "mediadirs" | "audiodir" => json!(server.cfg.library.music_dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(",")),
        "libraryname" => json!(server.cfg.name),
        "playtrackalbum" => json!(1),
        "transitionType" => json!(0),
        "digitalVolumeControl" => json!(1),
        "replayGainMode" => json!(pid.and_then(|p| server.state.lock().players.get(p).map(|x| x.replay_gain)).unwrap_or(0)),
        _ => json!(""),
    }
}

async fn favorites(server: &Arc<Server>, pid: Option<&str>, who: Option<&str>, restricted: bool, view: Option<&View>, rules: &[Profile], a: &Args) -> Result<Value, String> {
    // A favourite's owner is a listener key: a person, or (before people
    // existed) a player. Everyone's (owner None) are shared.
    let visible = |f: &crate::state::Favorite| f.player.is_none() || f.player.as_deref() == who || f.player.as_deref() == pid;
    let own = |f: &crate::state::Favorite| who.is_some() && f.player.as_deref() == who;
    match a.p(1) {
        "song" | "album" | "station" | "episode" | "show" | "radio_episode" => {
            let owner = who.or(pid).ok_or("No listener selected")?;
            let (url, title) = match a.p(1) {
                "song" => {
                    let track = a.tag_u32("track_id").and_then(|id| server.lib.track(id))
                        .filter(|t| t.kind.is_music()).ok_or("Unknown song")?;
                    if view.is_some_and(|v| !v.tracks.get(track.id)) {
                        return err("This song is blocked by parental controls");
                    }
                    (fields::track_url(&track.path), track.title)
                }
                "album" => {
                    let album = a.tag_u32("album_id").and_then(|id| server.lib.album(id))
                        .ok_or("Unknown album")?;
                    let url = format!("trill:album:{}", album.id);
                    if view.is_some() && resolve_url(&server.lib, view, &url, &album.title).is_empty() {
                        return err("This album is blocked by parental controls");
                    }
                    (url, album.title)
                }
                "station" => {
                    let id = a.tag("id").filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
                        .ok_or("Unknown station")?;
                    let provider = a.tag("provider").unwrap_or("bbc");
                    if provider == "internet-radio" {
                        let station = crate::radio::station(&server.lib.db, id).ok_or("Unknown station")?;
                        (format!("{}{id}", crate::radio::PREFIX), station.title)
                    } else {
                        let provider = server.plugins.get(provider).ok_or("Unknown radio provider")?;
                        let title = provider.cached_station(id).and_then(|s| s["title"].as_str().map(str::to_owned))
                            .unwrap_or_else(|| a.tag("title").unwrap_or(id).to_owned());
                        let prefix = provider.manifest.source_prefix.as_deref().ok_or("Unknown radio provider")?;
                        (format!("{prefix}{id}"), title)
                    }
                }
                "episode" => {
                    let id: i64 = a.tag("id").and_then(|id| id.parse().ok()).ok_or("Unknown episode")?;
                    let (_, _, title, _, _) = crate::podcasts::episode_source(&server.lib, id).ok_or("Unknown episode")?;
                    (format!("podcast:ep:{id}"), title)
                }
                "radio_episode" => {
                    let url = a.tag("url").ok_or("Unknown episode")?;
                    let episode = server.plugins.source(url).filter(|p| p.recorded_source(url))
                        .and_then(|p| p.episode_metadata(url)).ok_or("Unknown episode")?;
                    (url.to_owned(), episode.title)
                }
                _ => {
                    let id = a.tag("id").and_then(|key| crate::podcasts::find_show(&server.lib, key)).ok_or("Unknown podcast")?;
                    let (title, _) = crate::podcasts::show_title(&server.lib, id).ok_or("Unknown podcast")?;
                    let key = crate::podcasts::show_key(&server.lib, id).ok_or("Unknown podcast")?;
                    (format!("podcast:show:{key}"), title)
                }
            };
            check_favorite_access(server, rules, &url)?;
            let saved = favourites::save(server, owner, &url, title, a.tag("save"));
            Ok(json!({"saved": saved}))
        }
        // Anything else, by its address: artists, genres, years, playlists,
        // plugin songs and streams.
        "item" => {
            let owner = who.or(pid).ok_or("No listener selected")?;
            let url = a.tag("url").ok_or("missing url")?;
            // A stream's title on screen can be the song that's on: save it
            // under the name it was queued with.
            let queued = if let Some(pid) = pid.filter(|_| url.starts_with("http")) {
                let (pid, url) = (pid.to_owned(), url.to_owned());
                server.call(move |c| c.players.get(&c.master_of(&pid))?.queue.iter().find_map(|item| match item {
                    Item::Url { url: u, title } if *u == url && !title.is_empty() => Some(title.clone()),
                    _ => None,
                })).await
            } else { None };
            let title = favourites::title(server, who, view, url, queued.as_deref().or(a.tag("title")))?;
            check_favorite_access(server, rules, url)?;
            let saved = favourites::save(server, owner, url, title, a.tag("save"));
            Ok(json!({"saved": saved}))
        }
        // What the listener plays most and hasn't saved.
        "suggest" => {
            let Some(owner) = who.or(pid) else { return Ok(json!({"items": []})) };
            let known: std::collections::HashSet<String> = server.state.lock().favorites.iter().filter(|f| visible(f)).map(|f| f.url.clone()).collect();
            let (server2, owner2) = (server.clone(), owner.to_owned());
            let often = tokio::task::spawn_blocking(move || favourites::often_played(&server2, &owner2)).await.map_err(|e| e.to_string())?;
            let items: Vec<Value> = often.into_iter().filter(|(url, _)| !known.contains(url))
                .filter_map(|(url, plays)| {
                    check_favorite_access(server, rules, &url).ok()?;
                    let title = favourites::title(server, who, view, &url, None).ok()?;
                    Some(json!({"name": title, "url": url, "plays": plays, "about": favourites::about(server, &url), "book": favourites::book(&server.lib, &url).is_some()}))
                })
                .take(a.num(2, 8)).collect();
            Ok(json!({"items": items}))
        }
        "items" => {
            // Everyone's favourites plus this player's own. Ids are positions
            // in the full list, so they stay valid across players.
            let favs: Vec<(usize, crate::state::Favorite)> =
                server.state.lock().favorites.iter().cloned().enumerate().filter(|(_, f)| visible(f)).collect();
            let items: Vec<Value> = favs
                .iter()
                .map(|(i, f)| {
                    let show = f.url.starts_with("podcast:show:");
                    json!({"id": format!("{i}"), "name": f.title, "url": f.url, "isaudio": u8::from(!show),
                        "hasitems": u8::from(show), "type": if show { "link" } else { "audio" }, "player": f.player, "personal": own(f),
                        "book": favourites::book(&server.lib, &f.url).is_some()})
                })
                .collect();
            // SqueezePlay shows an empty list unless a menu says its `offset`,
            // and asks for long ones a page at a time.
            let start = a.num(2, 0);
            let menu: Vec<Value> = favs
                .iter()
                .skip(start)
                .take(a.num(3, usize::MAX))
                .map(|(i, f)| {
                    if let Some(id) = f.url.strip_prefix("podcast:show:") {
                        return json!({"text": f.title, "actions": {"go": {"cmd": ["podcasts", "items"],
                            "params": {"mode": "episodes", "id": id, "menu": 1}}}});
                    }
                    let act = json!({"cmd": ["favorites", "playlist", "play"], "params": {"item_id": i.to_string()}, "nextWindow": "nowPlaying"});
                    json!({"text": f.title, "style": "itemplay", "params": {"url": f.url, "title": f.title}, "actions": {"go": act, "play": act,
                        "add": {"cmd": ["favorites", "playlist", "add"], "params": {"item_id": i.to_string()}}}})
                })
                .collect();
            Ok(crate::jive::with_context_menus(json!({"count": items.len(), "offset": start, "title": "Favorites", "loop_loop": items, "item_loop": menu})))
        }
        "add" => {
            let url = a.tag("url").ok_or("missing url")?.to_string();
            let title = a.tag("title").unwrap_or(&url).to_string();
            let player = if restricted {
                if a.tag("everyone") == Some("1") { return err("Only your own favourites can be changed"); }
                Some(who.ok_or("No listener for this player")?.to_string())
            } else if a.tag("everyone") == Some("1") {
                None
            } else {
                who.or(pid).map(str::to_owned)
            };
            let mut state = server.state.lock();
            if !state.favorites.iter().any(|f| f.url == url && f.player == player) {
                state.favorites.push(crate::state::Favorite { title, url, player });
            }
            drop(state);
            server.mark_dirty();
            Ok(json!({"count": 1}))
        }
        "share" => {
            if restricted { return err("Only your own favourites can be changed"); }
            let idx: usize = a.tag("item_id").and_then(|i| i.parse().ok()).ok_or("missing item_id")?;
            let mut st = server.state.lock();
            if let Some(f) = st.favorites.get_mut(idx).filter(|f| visible(f)) {
                if f.url.starts_with(favourites::PLAYLIST) { return err("Saved playlists are personal, so they can't be shared"); }
                f.player = if a.tag("everyone") == Some("1") { None } else { who.or(pid).map(|p| p.to_string()) };
            }
            drop(st);
            server.mark_dirty();
            Ok(json!({}))
        }
        // By address, from a + menu: only ever your own.
        "delete" if a.tag("url").is_some() => {
            let url = a.tag("url").unwrap_or_default();
            server.state.lock().favorites.retain(|f| !(own(f) && f.url == url));
            server.mark_dirty();
            Ok(json!({}))
        }
        "delete" => {
            let idx: usize = a.tag("item_id").and_then(|i| i.parse().ok()).ok_or("missing item_id")?;
            let mut st = server.state.lock();
            if st.favorites.get(idx).is_some_and(|f| if restricted { own(f) } else { visible(f) }) {
                st.favorites.remove(idx);
            } else if restricted {
                return err("Only your own favourites can be changed");
            }
            drop(st);
            server.mark_dirty();
            Ok(json!({}))
        }
        "playlist" => {
            let pid = pid.ok_or("no player")?;
            let idx: usize = a.tag("item_id").and_then(|i| i.parse().ok()).ok_or("missing item_id")?;
            let fav = server.state.lock().favorites.get(idx).filter(|f| visible(f)).cloned().ok_or("no such favorite")?;
            play_saved(server, pid, who, view, rules, &fav.url, &fav.title, a).await
        }
        _ => err("unknown favorites command"),
    }
}

/// Play (or queue: `add`, `insert`) a favourite or preset on a player.
#[allow(clippy::too_many_arguments)]
async fn play_saved(server: &Arc<Server>, pid: &str, who: Option<&str>, view: Option<&View>, rules: &[Profile], url: &str, title: &str, a: &Args) -> Result<Value, String> {
    check_favorite_access(server, rules, url)?;
    if url.starts_with("podcast:show:") {
        return err("Open the podcast to choose an episode.");
    }
    let pid = pid.to_string();
    let lib = server.lib.clone();
    // A book carries on where it was left.
    if !matches!(a.p(2), "add" | "insert") && let Some(book) = favourites::book(&lib, url) {
        if !book_allowed(&lib, view, book) { return err("Blocked by parental controls"); }
        let revision = a.tag("queue_revision").map(str::to_owned);
        return server.call(move |c| {
            c.check_revision(&pid, revision.as_deref())?;
            c.cmd_book_play(&pid, book, None)
        }).await;
    }
    let player_view = server.view_for_player(&pid);
    let mut items = favourites::resolve(server, who, view, rules, url, title);
    if let Some(v) = player_view {
        items.retain(|item| !matches!(item, Item::Track(track) if !v.tracks.get(*track)));
    }
    if items.is_empty() {
        return err("This favourite is unavailable on this player.");
    }
    let resume = who.map_or(0, |owner| server.plugins.recorded_resume(&lib, owner, url));
    let mode = a.p(2).to_string();
    let revision = a.tag("queue_revision").map(str::to_owned);
    server
        .call(move |c| {
            c.check_revision(&pid, revision.as_deref())?;
            match mode.as_str() {
                "add" => {
                    c.queue_add(&pid, items)?;
                }
                "insert" => {
                    c.queue_insert(&pid, items)?;
                }
                _ => c.queue_load_at(&pid, items, 0, true, resume)?,
            }
            Ok(json!({}))
        })
        .await
}

/// Whose favourites a request is about. A player's own buttons use the person
/// it's assigned to, not whoever last started playback there.
async fn favorite_owner(server: &Arc<Server>, caller: &Caller, pid: Option<&str>, who: Option<String>) -> Option<String> {
    let Some(player) = pid.filter(|_| caller.user.is_none()) else { return who };
    let request_player = player.to_owned();
    let ip = caller.ip;
    let own_buttons = caller.restriction.is_some() || server.call(move |c| {
        c.players.get(&request_player).and_then(|p| p.conn.as_ref())
            .is_some_and(|conn| Some(conn.ip.to_canonical()) == ip)
    }).await;
    if !own_buttons {
        return who;
    }
    let st = server.state.lock();
    Some(st.players.get(player).and_then(|p| p.assumed_user)
        .map(crate::users::user_key).unwrap_or_else(|| player.to_owned()))
}

/// What a controller's item is: its title, its address (what favourites and
/// presets save) and its `playlistcontrol` selection.
struct Picked {
    title: String,
    url: Option<String>,
    sel: Option<Value>,
    track: Option<TrackId>,
}

/// Work out what `contextmenu` and `jivefavorites set_preset` are about:
/// `url:` and `title:`, a library id, or `playlist_index:` in the queue.
async fn picked(server: &Arc<Server>, pid: Option<&str>, v: Option<&View>, a: &Args) -> Result<Picked, String> {
    let lib = &server.lib;
    let mut url = a.tag("url").map(str::to_owned);
    let mut title = a.tag("title").unwrap_or_default().to_owned();
    let mut track = a.tag_u32("track_id");
    if url.is_none() && track.is_none()
        && let (Some(index), Some(player)) = (a.tag("playlist_index").and_then(|i| i.parse::<usize>().ok()), pid)
    {
        let player = player.to_owned();
        let item = server.call(move |c| c.players.get(&c.master_of(&player)).and_then(|p| p.queue.get(index).cloned())).await;
        match item.ok_or("That's no longer in the queue")? {
            Item::Track(id) => track = Some(id),
            Item::Url { url: u, title: t } => (url, title) = (Some(u), t),
        }
    }
    let mut album = a.tag_u32("album_id").filter(|_| url.is_none() && track.is_none());
    // Favourites name library music by address too.
    if let Some(u) = &url {
        if let Some(id) = u.strip_prefix("trill:album:").and_then(|id| id.parse().ok()) {
            album = Some(id);
        } else if let [Item::Track(id)] = resolve_url(lib, None, u, "")[..] {
            track = Some(id);
        }
    }
    if let Some(id) = track {
        let t = lib.track(id).ok_or("That song isn't in the library any more")?;
        if v.is_some_and(|v| !v.tracks.get(id)) {
            return Err("Blocked by parental controls".into());
        }
        return Ok(Picked { title: t.title, url: Some(fields::track_url(&t.path)), sel: Some(json!({"track_id": id.to_string()})), track });
    }
    if let Some(id) = album {
        let al = lib.album(id).ok_or("That album isn't in the library any more")?;
        if v.is_some_and(|v| !lib.album_track_ids(id).iter().any(|t| v.tracks.get(*t))) {
            return Err("Blocked by parental controls".into());
        }
        return Ok(Picked { title: al.title, url: Some(format!("trill:album:{id}")), sel: Some(json!({"album_id": id.to_string()})), track: None });
    }
    if let Some(url) = url {
        if title.is_empty() { title = url.clone(); }
        return Ok(Picked { title, url: Some(url), sel: None, track: None });
    }
    let sel: Map<String, Value> = ["artist_id", "genre_id", "year", "folder_id", "library_id"].into_iter()
        .filter_map(|k| a.tag(k).map(|x| (k.to_owned(), json!(x)))).collect();
    if sel.keys().all(|k| k == "library_id") {
        return Err("Nothing to choose here".into());
    }
    Ok(Picked { title: String::new(), url: None, sel: Some(Value::Object(sel)), track: None })
}

/// The number in a preset button press (`preset_3.single`).
fn preset_button(name: &str) -> Option<u8> {
    name.strip_prefix("preset_")?.trim_end_matches(".single").parse().ok().filter(|n| (1..=6).contains(n))
}

/// The popup a Squeezebox Radio, Touch or Controller shows after one of its
/// own commands. It closes its menus without waiting for the answer, so this
/// is also the only place it can say that something was refused.
pub fn popup(server: &Arc<Server>, cmd: &[String], result: &Value) -> Option<Value> {
    let a = Args::parse(cmd);
    let queueing = |mode: &str| match mode { "insert" => Some("Playing next"), "add" => Some("Added to queue"), _ => None };
    let heading = match (a.p(0), a.p(1)) {
        ("playlistcontrol", _) => queueing(a.tag("cmd").unwrap_or("load")).map(str::to_owned),
        ("playlist", mode @ ("play" | "add" | "insert")) => queueing(mode).map(str::to_owned),
        ("favorites", "add") => Some("Added to Favorites".into()),
        ("favorites", "delete") => Some("Removed from Favorites".into()),
        ("favorites", "playlist") => queueing(a.p(2)).map(str::to_owned),
        ("jivefavorites", "set_preset") => Some(format!("Saved to preset {}", a.tag("key").unwrap_or_default())),
        ("button", name) if preset_button(name).is_some() => None,
        _ => return None,
    };
    if let Some(error) = result["error"].as_str() {
        return Some(json!({"type": "text", "text": [error], "duration": 4000}));
    }
    let heading = heading?;
    let lib = &server.lib;
    let title = if let Some(title) = result["title"].as_str().or_else(|| a.tag("title")) {
        title.to_owned()
    } else if let Some(t) = a.tag_u32("track_id").and_then(|id| lib.track(id)) {
        t.title
    } else if let Some(al) = a.tag_u32("album_id").and_then(|id| lib.album(id)) {
        al.title
    } else if a.p(0) == "playlistcontrol" {
        log::library_item(server, &a).name
    } else {
        a.p(3).to_owned()
    };
    let text: Vec<String> = [heading, title].into_iter().filter(|t| !t.is_empty()).collect();
    Some(json!({"type": "text", "text": text, "duration": 3000}))
}

fn is_favorite(server: &Server, owner: Option<&str>, url: &str) -> bool {
    owner.is_some() && server.state.lock().favorites.iter().any(|f| f.player.as_deref() == owner && f.url == url)
}

fn check_favorite_access(server: &Server, rules: &[Profile], url: &str) -> Result<(), String> {
    match crate::plugins::radio::denied_source(&server.plugins, &server.lib, url, rules) {
        Some(denied) => Err(denied.message().into()),
        None => Ok(()),
    }
}

/// This machine's network MAC address (apps show it as the server's).
fn server_mac() -> String {
    let ip = crate::slimproto::local_ip_for("10.255.255.255:9".parse().unwrap());
    let mut best = String::from("00:00:00:00:00:00");
    if let Ok(rd) = std::fs::read_dir("/sys/class/net") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "lo" {
                continue;
            }
            let mac = std::fs::read_to_string(e.path().join("address")).unwrap_or_default().trim().to_string();
            if mac.len() == 17 && mac != "00:00:00:00:00:00" {
                // Prefer the interface carrying the LAN address.
                let carrier = ip.map(|_| std::fs::read_to_string(e.path().join("operstate")).map(|s| s.trim() == "up").unwrap_or(false)).unwrap_or(false);
                if carrier || best == "00:00:00:00:00:00" {
                    best = mac;
                    if carrier {
                        break;
                    }
                }
            }
        }
    }
    best
}

/// Resolve a URL/path argument into queue items.
pub fn resolve_url(lib: &Library, v: Option<&View>, url: &str, title: &str) -> Vec<Item> {
    if let Some(id) = url.strip_prefix("trill:album:").and_then(|id| id.parse().ok()) {
        return lib.album_track_ids(id).into_iter().filter(|&id| v.is_none_or(|v| v.tracks.get(id))).map(Item::Track).collect();
    }
    let of = |kind: &str| url.strip_prefix(kind).and_then(|id| id.parse::<u32>().ok());
    let music = TrackQuery { kind: Some(Kind::Music), ..Default::default() };
    let several = if let Some(id) = of(favourites::ARTIST) { Some(TrackQuery { artist: Some(id), ..music }) }
        else if let Some(id) = of(favourites::GENRE) { Some(TrackQuery { genre: Some(id), ..music }) }
        else { of(favourites::YEAR).map(|year| TrackQuery { year: Some(year as u16), ..music }) };
    if let Some(query) = several {
        return lib.track_ids(v, &query).into_iter().map(Item::Track).collect();
    }
    if url.starts_with("http://") || url.starts_with("https://") || crate::plugins::is_source(url)
        || url.starts_with("podcast:ep:") || url.starts_with(crate::radio::PREFIX) {
        return vec![Item::Url { url: url.to_string(), title: title.to_string() }];
    }
    let path: PathBuf = if url.starts_with("file://") { fields::url_to_path(url).unwrap_or_default() } else { PathBuf::from(url) };
    if let Some(t) = lib.find_track_by_path(&path) {
        if v.map(|v| v.tracks.get(t)).unwrap_or(true) {
            return vec![Item::Track(t)];
        }
        return vec![];
    }
    let allowed = |t: &TrackId| v.map(|v| v.tracks.get(*t)).unwrap_or(true);
    if let Some(d) = lib.find_dir(&path) {
        return lib.dir_track_ids_recursive(d).into_iter().filter(allowed).map(Item::Track).collect();
    }
    // db:album.title=... style
    if let Some(rest) = url.strip_prefix("db:")
        && let Some((k, val)) = rest.split_once('=') {
            let val = percent_encoding::percent_decode_str(val).decode_utf8_lossy().to_string();
            let ids: Vec<TrackId> = match k {
                "album.title" => lib
                    .albums(v, &AlbumQuery { search: Some(&val), ..Default::default() }, 0, usize::MAX)
                    .1
                    .into_iter()
                    .filter(|a| a.title.eq_ignore_ascii_case(&val))
                    .flat_map(|a| lib.album_track_ids(a.id))
                    .filter(allowed)
                    .collect(),
                "contributor.name" => lib
                    .artists(v, &ArtistQuery { search: Some(&val), ..Default::default() }, 0, usize::MAX)
                    .1
                    .into_iter()
                    .filter(|a| a.name.eq_ignore_ascii_case(&val))
                    .flat_map(|a| lib.track_ids(v, &TrackQuery { artist: Some(a.id), ..Default::default() }))
                    .collect(),
                "genre.name" => lib
                    .genres(v, Some(&val), 0, usize::MAX)
                    .1
                    .into_iter()
                    .flat_map(|(g, _)| lib.track_ids(v, &TrackQuery { genre: Some(g), kind: Some(Kind::Music), ..Default::default() }))
                    .collect(),
                _ => vec![],
            };
            return ids.into_iter().map(Item::Track).collect();
        }
    vec![]
}

/// `playlist loadtracks album.id=12` style search terms.
fn resolve_search_terms(lib: &Library, v: Option<&View>, terms: &[String]) -> Vec<Item> {
    let mut q = TrackQuery::default();
    let mut ids: Option<Vec<TrackId>> = None;
    for t in terms {
        let Some((k, val)) = t.split_once('=') else { continue };
        let n: Option<u32> = val.parse().ok();
        match k {
            "album.id" | "album" => q.album = n,
            "contributor.id" | "artist.id" => q.artist = n,
            "genre.id" => q.genre = n,
            "year.id" | "year" => q.year = val.parse().ok(),
            "track.id" => ids = Some(val.split(',').filter_map(|x| x.parse().ok()).collect()),
            "track.titlesearch" | "contributor.namesearch" | "album.titlesearch" => {}
            _ => {}
        }
    }
    let ids = match ids {
        Some(ids) => ids.into_iter().filter(|t| v.map(|v| v.tracks.get(*t)).unwrap_or(true)).collect(),
        None => lib.track_ids(v, &q),
    };
    ids.into_iter().map(Item::Track).collect()
}

/// Items selected by `playlistcontrol`-style tagged params.
fn resolve_tagged(lib: &Library, v: Option<&View>, a: &Args) -> Vec<Item> {
    track_ids_for(lib, v, a, library_kind(a)).into_iter().map(Item::Track).collect()
}

fn parse_rel(s: &str) -> Option<(bool, f64)> {
    if let Some(r) = s.strip_prefix('+') {
        return r.parse().ok().map(|v| (true, v));
    }
    if s.starts_with('-') && s.len() > 1 {
        return s.parse().ok().map(|v| (true, v));
    }
    s.parse().ok().map(|v| (false, v))
}

/// Settings changes on a player whose rule set locks them need an admin caller.
fn need_admin(server: &Server, caller: &Caller, pid: &str) -> Result<(), String> {
    let locked = server.profile_for_player(pid).map(|(_, p)| p.lock_settings).unwrap_or(false);
    if locked && !caller.admin {
        return Err("Only an admin can change this player's settings (locked by parental controls)".into());
    }
    Ok(())
}

/// What steers the DJ in this player's queue. Similar artists are worked out
/// first, off the playback thread.
async fn dj_steering(server: &Arc<Server>, pid: String) -> Value {
    let id = pid.clone();
    let artists = server.call(move |c| c.dj_artists(&id)).await;
    let lib = server.lib.clone();
    let _ = tokio::task::spawn_blocking(move || crate::similar::prepare(&lib, &artists)).await;
    server.call(move |c| c.dj_steering(&pid)).await
}

async fn player_command(server: &Arc<Server>, caller: &Caller, lib: &Arc<Library>, view: Option<Arc<View>>, pid: String, who: Option<String>, a: Args) -> Result<Value, String> {
    let v = view.as_deref();
    let c0 = a.p(0).to_string();
    let c1 = a.p(1).to_string();
    let c2 = a.p(2).to_string();
    let revision = a.tag("queue_revision").map(str::to_owned);
    match c0.as_str() {
        "status" => {
            let current_only = c1 == "-";
            let start = if current_only { None } else { a.pos.get(1).and_then(|s| s.parse().ok()) };
            let count = a.num(2, 0);
            let tags = a.tag("tags").unwrap_or(fields::DEFAULT_TRACK_TAGS).to_string();
            let player = pid.clone();
            let st = server.call(move |c| c.status(&pid, start, count, &tags, current_only && count > 0)).await;
            if a.tag("menu") == Some("menu") {
                let mut menu = crate::jive::status_menu(st, lib);
                menu["preset_loop"] = json!(server.call(move |c| c.preset_loop(&player)).await);
                return Ok(menu);
            }
            Ok(st)
        }
        // Apps: "christmas play mode:mix|best" puts on a Christmas mix.
        "christmas" if c1 == "play" => {
            let mode = a.tag("mode").unwrap_or("mix").to_owned();
            let lib = lib.clone();
            server.call(move |c| {
                c.check_revision(&pid, revision.as_deref())?;
                let ids = christmas_mix(&lib, view.as_deref(), &mode, c.baby_mode(&pid));
                if ids.is_empty() { return err("No playable Christmas music found"); }
                c.queue_load(&pid, ids.into_iter().map(Item::Track).collect(), 0, true)?;
                Ok(json!({}))
            }).await
        }
        // "bestof play" with any of year: or decade:, artist_id: and genre_id:.
        // Pages loaded before an update still say "era".
        "bestof" | "era" if c1 == "play" => {
            let valid = |year: u16| (1..=9999).contains(&year);
            let years = match (a.tag("year"), a.tag("decade")) {
                (Some(year), None) => {
                    let year = year.parse::<u16>().ok().filter(|y| valid(*y)).ok_or("Choose a valid year")?;
                    Some((year, year))
                }
                (None, Some(decade)) => {
                    let first = decade.parse::<u16>().ok().filter(|y| valid(*y) && *y % 10 == 0).ok_or("Choose a valid decade")?;
                    Some((first, first + 9))
                }
                (None, None) => None,
                _ => return err("Choose a year or a decade, not both"),
            };
            let best = crate::library::best::Best { artist: a.tag_u32("artist_id"), genre: a.tag_u32("genre_id"), years };
            if best == Default::default() { return err("Choose an artist, genre, year or decade"); }
            let favourites = server.state.lock().favorites.iter().filter(|f| f.player.is_none() || f.player.as_deref() == who.as_deref())
                .map(|f| f.url.clone()).collect();
            // Work the mix out away from the players' own task.
            let (lib, p2) = (lib.clone(), pid.clone());
            let clean = server.call(move |c| c.baby_mode(&p2)).await;
            let ids = tokio::task::spawn_blocking(move || {
                let popular = crate::toplists::ahead::popularity(&lib, &best);
                lib.best_mix(&popular, view.as_deref(), &best, &favourites, clean)
            }).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            server.call(move |c| {
                c.check_revision(&pid, revision.as_deref())?;
                if c.baby_mode(&pid) && !clean { return err("The player's rules just changed. Try again."); }
                if ids.is_empty() { return err("No playable songs found for this mix"); }
                let count = ids.len();
                c.queue_load(&pid, ids.into_iter().map(Item::Track).collect(), 0, true)?;
                Ok(json!({"count": count}))
            }).await
        }
        // "More like this": add songs like a track to the end of the queue.
        "morelike" => {
            let track = a.tag_u32("track_id").ok_or("no track")?;
            let how = a.tag("how").unwrap_or("artist").to_string();
            let mut artists = vec![];
            if how == "similar" {
                let artist = lib.db.read(|c| rusqlite::OptionalExtension::optional(c.query_row("SELECT artist_id FROM track_artists WHERE track_id = ?1 AND role = 0 LIMIT 1", [track], |r| r.get::<_, u32>(0)))).ok().flatten();
                if let Some(id) = artist {
                    let online = crate::toplists::artist_info(lib.clone(), id, false).await.map(|(i, _)| i.related).unwrap_or_default();
                    let l2 = lib.clone();
                    artists = tokio::task::spawn_blocking(move || crate::similar::similar(&l2, id, &online, 12)).await.unwrap_or_default()
                        .into_iter().map(|s| s.artist_id).collect();
                }
                if artists.is_empty() {
                    return Err("No similar artists in your library".into());
                }
            }
            let lib = lib.clone();
            server.call(move |c| {
                let m = c.master_of(&pid);
                let queued: std::collections::HashSet<_> = c.players.get(&m).into_iter()
                    .flat_map(|p| p.queue.iter()).filter_map(|i| if let Item::Track(t) = i { Some(*t) } else { None }).collect();
                // Ten songs, at most two from any one album.
                let mut per_album: HashMap<u32, u8> = HashMap::new();
                let items: Vec<Item> = lib.more_like(track, &how, &artists, c.baby_mode(&pid))
                    .into_iter()
                    .filter(|(t, _)| !queued.contains(t) && view.as_ref().is_none_or(|v| v.tracks.get(*t)))
                    .filter(|(_, al)| al.is_none_or(|al| { let n = per_album.entry(al).or_default(); *n += 1; *n <= 2 }))
                    .map(|(t, _)| Item::Track(t))
                    .take(10)
                    .collect();
                if items.is_empty() { return err("No matching songs that can be added"); }
                Ok(json!({"added": c.queue_add(&pid, items)?}))
            }).await
        }
        "play" => {
            server.call(move |c| c.cmd_play(&pid)).await;
            Ok(json!({}))
        }
        "stop" => {
            server.call(move |c| c.cmd_stop(&pid)).await;
            Ok(json!({}))
        }
        "pause" => {
            let on = match c1.as_str() {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            server.call(move |c| c.cmd_pause(&pid, on)).await;
            Ok(json!({}))
        }
        "mode" => match c1.as_str() {
            "?" => Ok(server.call(move |c| json!({"_mode": c.players.get(&c.master_of(&pid)).map(|p| p.mode.as_str()).unwrap_or("stop")})).await),
            "play" => {
                server.call(move |c| c.cmd_play(&pid)).await;
                Ok(json!({}))
            }
            "pause" => {
                server.call(move |c| c.cmd_pause(&pid, Some(true))).await;
                Ok(json!({}))
            }
            "stop" => {
                server.call(move |c| c.cmd_stop(&pid)).await;
                Ok(json!({}))
            }
            _ => err("bad mode"),
        },
        "bookseek" => {
            let offset = c1.parse::<i64>().map_err(|_| "Invalid audiobook position")?;
            let relative = c1.starts_with('+') || c1.starts_with('-');
            server.call(move |c| c.cmd_book_seek(&pid, offset, relative)).await?;
            Ok(json!({}))
        }
        "time" | "gototime" => {
            if c1 == "?" {
                return Ok(server.call(move |c| json!({"_time": c.elapsed_ms(&c.master_of(&pid)) as f64 / 1000.0})).await);
            }
            let (rel, val) = parse_rel(&c1).ok_or("bad time")?;
            server
                .call(move |c| {
                    let m = c.master_of(&pid);
                    let base = if rel { c.elapsed_ms(&m) as f64 / 1000.0 } else { 0.0 };
                    let t = (base + val).max(0.0);
                    c.cmd_seek(&pid, (t * 1000.0) as u32);
                })
                .await;
            Ok(json!({}))
        }
        "power" => {
            if c1 == "?" || c1.is_empty() {
                return Ok(server.call(move |c| json!({"_power": c.players.get(&pid).map(|p| p.power as u8).unwrap_or(0)})).await);
            }
            server
                .call(move |c| {
                    let on = match c1.as_str() {
                        "1" => true,
                        "0" => false,
                        _ => !c.players.get(&pid).map(|p| p.power).unwrap_or(false),
                    };
                    c.cmd_power(&pid, on).map(|_| json!({}))
                })
                .await
        }
        "mixer" => match c1.as_str() {
            "volume" => {
                if c2 == "?" {
                    return Ok(server.call(move |c| json!({"_volume": c.players.get(&pid).map(|p| if p.local_volume() { c.output_volume(&pid) } else { p.listening_volume() }).unwrap_or(0)})).await);
                }
                let (rel, val) = parse_rel(&c2).ok_or("bad volume")?;
                server
                    .call(move |c| {
                        let cur = c.players.get(&pid).map(|p| p.listening_volume() as f64).unwrap_or(0.0);
                        let nv = if rel { cur + val } else { val };
                        c.cmd_volume(&pid, nv.round() as i32)
                    })
                    .await;
                Ok(json!({}))
            }
            "muting" => {
                if c2 == "?" {
                    return Ok(server.call(move |c| json!({"_muting": c.players.get(&pid).map(|p| (!p.local_volume() && p.muted) as u8).unwrap_or(0)})).await);
                }
                let on = match c2.as_str() {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                };
                server.call(move |c| c.cmd_mute(&pid, on)).await;
                Ok(json!({}))
            }
            "bass" | "treble" | "pitch" | "loudness" | "stereoxl" => Ok(json!({ format!("_{c1}"): 0 })),
            _ => err("bad mixer command"),
        },
        "name" => {
            if c1 == "?" {
                return Ok(server.call(move |c| json!({"_value": c.players.get(&pid).map(|p| p.name.clone())})).await);
            }
            need_admin(server, caller, &pid)?;
            server.call(move |c| c.cmd_name(&pid, &c1)).await;
            Ok(json!({}))
        }
        // DJ steering for this queue: `djsteer ?` explains it; `djsteer
        // pin|unpin|drop|restore|forgive track_id:<id>`, `djsteer
        // prefer|avoid|unsteer genre_id:<id>`, `djsteer energy value:<-2..2>`,
        // `djsteer forgive` (all) and `djsteer reset` correct it.
        "djsteer" => {
            use crate::core::SteerEdit as E;
            let track = || a.tag("track_id").and_then(|t| t.parse().ok()).ok_or("missing track_id");
            let genre = || a.tag("genre_id").and_then(|t| t.parse().ok()).ok_or("missing genre_id");
            let edit = match c1.as_str() {
                "" | "?" => return Ok(dj_steering(server, pid).await),
                "pin" => E::Pin(track()?),
                "unpin" => E::Unpin(track()?),
                "drop" => E::Drop(track()?),
                "restore" => E::Restore(track()?),
                "forgive" => E::Forgive(a.tag("track_id").map(|t| t.parse().map_err(|_| "bad track_id")).transpose()?),
                "prefer" => E::Prefer(genre()?),
                "avoid" => E::Avoid(genre()?),
                "unsteer" => E::Unsteer(genre()?),
                "energy" => E::Energy(a.tag("value").and_then(|v| v.parse().ok()).ok_or("missing value")?),
                "reset" => E::Reset,
                _ => return err("Unknown DJ steering change"),
            };
            let id = pid.clone();
            server.call(move |c| c.dj_steer(&id, edit)).await;
            Ok(dj_steering(server, pid).await)
        }
        // Earlier queues: `queuehistory items` | `queuehistory restore id:<id> [play:1]`
        "queuehistory" => {
            if c1 == "restore" {
                let saved: i64 = a.tag("id").and_then(|id| id.parse().ok()).ok_or("missing id")?;
                let play = a.tag("play") == Some("1");
                server.call(move |c| { c.check_revision(&pid, revision.as_deref())?; c.restore_queue(&pid, saved, play) }).await?;
                return Ok(json!({}));
            }
            let items = server.call(move |c| c.queue_history(&pid)).await;
            Ok(json!({"count": items.len(), "queues": items}))
        }
        "sleep" => {
            if c1 == "?" {
                return Ok(server
                    .call(move |c| {
                        json!({"_sleep": c.players.get(&pid).and_then(|p| p.sleep_at).map(|t| t.saturating_duration_since(std::time::Instant::now()).as_secs()).unwrap_or(0)})
                    })
                    .await);
            }
            let secs: f64 = c1.parse().unwrap_or(0.0);
            server.call(move |c| c.cmd_sleep(&pid, secs as u32)).await;
            Ok(json!({}))
        }
        "sync" => {
            if c1 == "?" {
                return Ok(server
                    .call(move |c| {
                        let m = c.master_of(&pid);
                        let g: Vec<String> = c.group(&m).into_iter().filter(|x| *x != pid).collect();
                        json!({"_sync": if g.is_empty() { "-".to_string() } else { g.join(",") }})
                    })
                    .await);
            }
            need_admin(server, caller, &pid)?;
            if c1 == "-" {
                server.call(move |c| c.cmd_unsync(&pid)).await;
                return Ok(json!({}));
            }
            let key = c1.clone();
            let target = server.call(move |c| c.resolve_player(&key)).await.ok_or("unknown player")?;
            // Joining a locked player's group changes it too.
            need_admin(server, caller, &target)?;
            if !caller.may_control(&target) {
                return err("Blocked by parental controls: this device can't control that player");
            }
            server.call(move |c| c.cmd_sync(&pid, &target).map(|_| json!({}))).await
        }
        "connected" => Ok(server.call(move |c| json!({"_connected": c.connected(&pid) as u8})).await),
        "signalstrength" => Ok(json!({"_signalstrength": 0})),
        "current_title" | "title" | "artist" | "album" | "genre" | "duration" | "path" | "remote" => {
            let lib = lib.clone();
            Ok(server.call(move |c| current_field(c, &lib, &pid, &c0, None)).await)
        }
        "button" => {
            server
                .call(move |c| match c1.as_str() {
                    "jump_fwd" | "fwd" | "jump_fwd.single" => c.cmd_jump_rel(&pid, 1),
                    "jump_rew" | "rew" | "jump_rew.single" => c.cmd_jump_rel(&pid, -1),
                    "play" | "play.single" => c.cmd_play(&pid),
                    "pause" | "pause.single" => c.cmd_pause(&pid, None),
                    "stop" => c.cmd_stop(&pid),
                    "volup" | "volume_up" => c.cmd_volume_rel(&pid, 2),
                    "voldown" | "volume_down" => c.cmd_volume_rel(&pid, -2),
                    "power" => {
                        let on = !c.players.get(&pid).map(|p| p.power).unwrap_or(false);
                        let _ = c.cmd_power(&pid, on);
                    }
                    "power_on" => {
                        let _ = c.cmd_power(&pid, true);
                    }
                    "power_off" => {
                        let _ = c.cmd_power(&pid, false);
                    }
                    "shuffle" => c.cmd_shuffle(&pid, None),
                    "repeat" => c.cmd_repeat(&pid, None),
                    _ => {}
                })
                .await;
            Ok(json!({}))
        }
        "playlist" => playlist_command(server, lib, v, pid, who.as_deref(), a).await,
        "playlistcontrol" => {
            let album = a.tag_u32("album_id").and_then(|id| lib.album(id));
            if let Some(al) = album.as_ref().filter(|al| al.kind == Kind::Audiobook && a.tag("cmd").unwrap_or("load") == "load") {
                if !book_allowed(lib, v, al.id) { return err("Blocked by parental controls"); }
                let id = al.id;
                let position = if let Some(ms) = a.tag("from_ms") {
                    Some(ms.parse().map_err(|_| "Unknown position")?)
                } else if a.tag("play_index").is_some() || a.tag("restart").is_some() {
                    let index = a.tag_u32("play_index").unwrap_or(0) as usize;
                    Some(lib.book_parts(id).get(index).ok_or("Unknown chapter")?.start_ms)
                } else { None };
                return server.call(move |c| {
                    c.check_revision(&pid, revision.as_deref())?;
                    let m = c.master_of(&pid);
                    let p = c.players.get(&m).ok_or("Unknown player")?;
                    if let Some(ms) = position && (p.cur.as_ref().and_then(|cur| cur.book).is_some_and(|(album, _)| album == id)
                        || (p.cur.is_none() && p.queue.context.key == format!("book:{id}") && p.queue.role(p.index) == crate::queue::Role::Source)) {
                        c.cmd_book_seek(&pid, ms as i64, false)?;
                        return Ok(json!({}));
                    }
                    c.cmd_book_play(&pid, id, position)
                }).await;
            }
            let items = resolve_tagged(lib, v, &a);
            let key = album.as_ref().map(|al| format!("album:{}", al.id)).unwrap_or_default();
            let source = album.as_ref().map(|al| al.title.clone()).unwrap_or_else(|| a.tag("source").unwrap_or_default().chars().take(160).collect());
            let bookmark = album.filter(|al| al.kind.is_music() && al.dir_id.is_some()
                && a.tag("order") != Some("shuffle")
                && ["play_index", "track_id", "folder_id", "artist_id", "genre_id", "year", "search", "from_ms", "sort"]
                    .iter().all(|key| a.tag(key).is_none())).map(|al| al.id);
            server.call(move |c| play_selection(c, &pid, &a, items, key, source, bookmark)).await
        }
        // A player on battery reports it: `battery percent:62 charging:0`, on
        // each change and every few minutes.
        "battery" => {
            let percent = a.tag("percent").and_then(|p| p.parse::<u8>().ok()).filter(|p| *p <= 100).ok_or("percent is 0 to 100")?;
            let charging = a.tag("charging") == Some("1");
            server.call(move |c| c.set_battery(&pid, crate::core::Battery { percent, charging })).await?;
            Ok(json!({}))
        }
        "client" if c1 == "forget" => {
            need_admin(server, caller, &pid)?;
            let user = caller.user.clone();
            server
                .call(move |c| {
                    let name = c.server.state.lock().players.get(&pid).and_then(|p| p.name.clone().or_else(|| p.last_name.clone()));
                    if c.forget_player(&pid) {
                        c.server.audit("player.forgotten", user.as_ref(), Some(&pid), format!("{}: removed from the players list", name.as_deref().unwrap_or(&pid)));
                    }
                })
                .await;
            Ok(json!({}))
        }
        "display" | "displaynow" | "show" => Ok(server.call(move |c| c.display_lines(&pid)).await),
        "bedtime" => {
            let key = who.as_deref().unwrap_or(&pid);
            if c1 == "confirm" {
                return server.call(move |c| c.confirm_bedtime(&pid)).await.map(|()| json!({}));
            }
            let album = a.tag_u32("album_id");
            if c1 == "select" {
                let book = album.and_then(|a| lib.album(a)).filter(|b| b.kind == Kind::Audiobook && b.tracks > 0).ok_or("Unknown book")?;
                if !book_allowed(&lib, v, book.id) { return err("Blocked by parental controls"); }
                lib.set_bedtime_book(key, book.id, true).map_err(|e| e.to_string())?;
                server.emit(Some(&pid), &["bedtime", "select"]);
                return Ok(json!({"album_id": book.id, "title": book.title}));
            }
            let album = album.or_else(|| current_bedtime_book(&lib, key, v).map(|b| b.id))
                .ok_or("Choose an audiobook for bedtime first")?;
            let from = a.tag("from_ms").and_then(|f| f.parse().ok());
            if !book_allowed(&lib, v, album) { return err("Blocked by parental controls"); }
            server.call(move |c| {
                c.check_revision(&pid, revision.as_deref())?;
                c.cmd_bedtime(&pid, album, from).map(|msg| json!({"message": msg}))
            }).await
        }
        "books" if c1 == "forget" => {
            let album = a.tag_u32("album_id").ok_or("missing album_id")?;
            lib.forget_book(&who.clone().unwrap_or_else(|| pid.clone()), album);
            Ok(json!({}))
        }
        "alarms" => Ok(json!({"count": 0, "alarms_loop": []})),
        _ => err(format!("unknown command: {c0}")),
    }
}

fn current_field(c: &Core, lib: &Library, pid: &str, what: &str, pos: Option<usize>) -> Value {
    let m = c.master_of(pid);
    let Some(p) = c.players.get(&m) else { return json!({}) };
    let idx = pos.unwrap_or_else(|| p.cur.as_ref().map(|x| x.pos).unwrap_or(p.index));
    let item = p.queue.get(idx);
    let key = format!("_{what}");
    let val = match item {
        Some(Item::Track(t)) => match lib.track(*t) {
            None => json!(""),
            Some(tr) => match what {
                "title" | "current_title" => json!(tr.title),
                "artist" => json!(tr.artist_names()),
                "album" => json!(tr.album),
                "genre" => json!(tr.genre_names()),
                "duration" => json!(tr.duration_ms as f64 / 1000.0),
                "path" | "url" => json!(fields::track_url(&tr.path)),
                "remote" => json!(0),
                _ => json!(""),
            },
        },
        Some(Item::Url { url, title }) => match what {
            "title" | "current_title" => json!(p.remote_title.clone().unwrap_or_else(|| title.clone())),
            "path" | "url" => json!(url),
            "remote" => json!(1),
            _ => json!(""),
        },
        None => json!(""),
    };
    json!({ key: val })
}

fn books_browse(lib: &Library, view: Option<&View>, listener: Option<&str>, listening_age: Option<u8>, a: &Args) -> Result<Value, String> {
    let mut books = lib.book_shelf(view, listener).map_err(|e| e.to_string())?;
    let mode = a.tag("view").unwrap_or("titles");
    let start = a.num(2, 0);
    let count = a.num(3, 24).min(100);
    let author_id = a.tag_u32("author_id");
    let series = a.tag("series").map(crate::library::fold);
    if let Some(author_id) = author_id {
        books.retain(|book| book.author_id == Some(author_id));
    }
    if let Some(series) = &series {
        books.retain(|book| book.series.as_ref().is_some_and(|name| crate::library::fold(name) == *series));
    }
    let scope_name = books.first().and_then(|book| {
        if series.is_some() { book.series.as_deref() } else { author_id.map(|_| book.author.as_str()) }
    }).map(str::to_string);
    let available = books.len();
    let bands: Vec<_> = BOOK_AGE_BANDS.iter().filter(|band| books.iter().any(|book| book.age_band == Some(band.label))).collect();
    let has_unrated = books.iter().any(|book| book.minimum_age.is_none());
    match a.tag("age_band") {
        None => {}
        Some("unrated") => books.retain(|book| book.minimum_age.is_none()),
        Some(value) => {
            let min = value.parse::<u8>().map_err(|_| "Invalid age band")?;
            let band = BOOK_AGE_BANDS.iter().find(|band| band.min == min).ok_or("Invalid age band")?;
            books.retain(|book| book.age_band == Some(band.label));
        }
    }
    let mut response = json!({
        "available": available, "age_bands": bands, "has_unrated": has_unrated,
        "listening_age": listening_age, "scope_name": scope_name,
    });
    if mode == "listening" {
        books.retain(|book| book.in_progress());
        books.sort_by_key(|book| std::cmp::Reverse(book.updated));
    } else if series.is_some() {
        books.sort_by_key(|book| (book.part.unwrap_or(u32::MAX), book.year));
    } else {
        match a.tag("sort") {
            Some("author") => books.sort_by(|left, right| left.sort_author.cmp(&right.sort_author).then(left.sort_title.cmp(&right.sort_title))),
            Some("new") => books.sort_by_key(|book| std::cmp::Reverse(book.added)),
            Some("year") => books.sort_by_key(|book| if book.year == 0 { u32::MAX } else { book.year }),
            _ => {}
        }
    }
    if matches!(mode, "authors" | "series") {
        let mut groups: HashMap<String, (String, Option<u32>, Vec<&ShelfBook>)> = HashMap::new();
        for book in &books {
            let (key, name, id) = if mode == "authors" {
                let Some(id) = book.author_id else { continue };
                (id.to_string(), book.author.clone(), Some(id))
            } else {
                let Some(name) = &book.series else { continue };
                (crate::library::fold(name), name.clone(), None)
            };
            groups.entry(key).or_insert_with(|| (name, id, vec![])).2.push(book);
        }
        let mut groups: Vec<_> = groups.into_values().map(|(name, id, books)| (crate::library::sort_key(&name), name, id, books)).collect();
        groups.sort_by(|left, right| (&left.0, &left.1, left.2).cmp(&(&right.0, &right.1, right.2)));
        response["count"] = json!(groups.len());
        response["items"] = json!(groups.iter().skip(start).take(count).map(|(_, name, id, books)| {
            let cover = books.iter()
                .filter(|book| book.artwork_track_id.is_some())
                .min_by_key(|book| (book.part.unwrap_or(u32::MAX), book.year));
            json!({"name": name, "author_id": id, "count": books.len(), "artwork_track_id": cover.and_then(|book| book.artwork_track_id)})
        }).collect::<Vec<_>>());
    } else {
        response["count"] = json!(books.len());
        if start == 0 && mode == "titles" && author_id.is_none() && series.is_none() {
            let mut in_progress: Vec<_> = books.iter().filter(|book| book.in_progress()).collect();
            in_progress.sort_by_key(|book| std::cmp::Reverse(book.updated));
            response["continue_books"] = json!(in_progress.into_iter().take(4).collect::<Vec<_>>());
        }
        response["items"] = json!(books.iter().skip(start).take(count).collect::<Vec<_>>());
    }
    Ok(response)
}

fn book_allowed(lib: &Library, view: Option<&View>, album: u32) -> bool {
    view.is_none_or(|v| lib.album_track_ids(album).iter().any(|t| v.tracks.get(*t)))
}

fn current_bedtime_book(lib: &Library, listener: &str, view: Option<&View>) -> Option<crate::library::AlbumInfo> {
    let album = lib.bedtime_book(listener).or_else(|| {
        lib.books_in_progress(listener).into_iter().find(|p| book_allowed(lib, view, p.album_id)).map(|p| p.album_id)
    })?;
    lib.album(album).filter(|book| book_allowed(lib, view, book.id))
}

fn bedtime_night(now: chrono::NaiveDateTime) -> chrono::NaiveDate {
    use chrono::Timelike;
    if now.hour() < 6 { now.date().pred_opt().unwrap_or(now.date()) } else { now.date() }
}

fn bedtime_reminder(lib: &Library, listener: &str) -> (chrono::NaiveTime, bool) {
    use chrono::NaiveTime;
    let start = crate::prefs::for_key(&lib.db, listener).and_then(|p| p.bedtime_reminder)
        .and_then(|time| NaiveTime::parse_from_str(&time, "%H:%M").ok())
        .unwrap_or_else(|| {
            let child = listener.strip_prefix("u:").and_then(|id| id.parse().ok())
                .and_then(|id| crate::users::get(&lib.db, id)).is_some_and(|u| u.role == crate::users::Role::Child);
            NaiveTime::from_hms_opt(if child { 19 } else { 21 }, 0, 0).unwrap()
        });
    let now = chrono::Local::now().naive_local();
    let morning = NaiveTime::from_hms_opt(6, 0, 0).unwrap();
    let in_window = if start < morning {
        (start..morning).contains(&now.time())
    } else {
        now.time() >= start || now.time() < morning
    };
    let show = !listener.is_empty() && in_window && lib.db.get_setting(&format!("bedtime:dismissed:{listener}"))
        .is_none_or(|date| date != bedtime_night(now).to_string());
    (start, show)
}

/// Common path for library selections and saved playlists. The optional
/// revision is checked here, in the same actor turn as the destructive edit.
fn play_selection(c: &mut Core, pid: &str, a: &Args, items: Vec<Item>, key: String, source: String, bookmark: Option<u32>) -> Result<Value, String> {
    c.check_revision(pid, a.tag("queue_revision"))?;
    let count = items.len();
    if count == 0 { return err("No playable tracks"); }
    let cmd = a.tag("cmd").unwrap_or("load");
    match cmd {
        "load" => {
            let m = c.master_of(pid);
            let index = a.tag("play_index").map(|s| s.parse::<usize>()).transpose().map_err(|_| "Invalid track position")?.unwrap_or(0);
            if index >= count { return err("This collection changed. Open it again."); }
            let p = c.players.get(&m).ok_or("Unknown player")?;
            let kept = p.prefs.keep_queue && !p.queue.is_empty();
            let shuffle = a.tag("order").map(|v| v == "shuffle");
            if a.tag("reuse") == Some("1") {
                c.jump_source(pid, items, index, &key)?;
                return Ok(json!({"count": count, "jumped": true}));
            }
            if let Some(album) = bookmark {
                c.play_album(pid, album, items, a.tag("resume") == Some("1") && a.tag("restart").is_none(), shuffle)?;
            } else {
                c.load_ordered(pid, items, index, true, 0, shuffle)?;
            }
            if !kept {
                let context = &mut c.players.get_mut(&m).unwrap().queue.context;
                context.source = source;
                context.key = key;
            }
            Ok(json!({"count": count, "kept": kept}))
        }
        "add" | "insert" | "after" => {
            let action = match cmd {
                "add" => Placement::Add,
                "insert" => Placement::Next,
                _ => Placement::After,
            };
            let (at, added) = c.enqueue(pid, items, action)?;
            Ok(json!({"count": added, "at": at, "queue_revision": c.queue_revision(pid)}))
        }
        "delete" => {
            let set: std::collections::HashSet<Item> = items.into_iter().collect();
            c.queue_delete_where(pid, |i| set.contains(i));
            Ok(json!({"count": count}))
        }
        _ => err("bad cmd"),
    }
}

async fn saved_playlists(server: &Arc<Server>, user: i64, player: Option<String>, view: Option<&View>, rules: &[Profile], a: &Args) -> Result<Value, String> {
    let lib = &server.lib;
    let playlist_id = || a.tag("id").and_then(|id| id.parse::<i64>().ok()).filter(|id| *id > 0).ok_or("Missing playlist ID");
    let stamp = a.tag("queue_stamp").map(str::parse::<f64>).transpose().map_err(|_| "Invalid queue timestamp")?;
    let revision = a.tag("queue_revision").map(str::to_owned);
    let check_queue = move |c: &Core, id: &str| -> Result<String, String> {
        c.check_revision(id, revision.as_deref())?;
        let master = c.master_of(id);
        let player = c.players.get(&master).ok_or("Unknown player")?;
        if stamp.is_some_and(|stamp| stamp != player.playlist_ts) {
            return Err("The queue changed. Try again from the updated queue.".into());
        }
        Ok(master)
    };
    match a.p(1) {
        "" | "list" => Ok(json!({"playlists": crate::users::playlists(&lib.db, user).map_err(|e| e.to_string())?})),
        "save" => {
            let player = player.ok_or("Choose a player first")?;
            let name = a.tag("name").ok_or("Enter a playlist name")?;
            let queue: Vec<_> = server.call(move |c| {
                let master = check_queue(c, &player)?;
                Ok::<_, String>(c.players[&master].queue.iter().cloned().collect())
            }).await?;
            let items: Vec<_> = queue.iter().filter_map(|item| crate::state::SavedItem::from_item(lib, item)).collect();
            if items.is_empty() { return err("The queue has no items to save"); }
            if items.len() != queue.len() { return err("Some queued tracks are unavailable. Remove them before saving."); }
            crate::users::save_playlist(&lib.db, user, name, &items)?;
            Ok(json!({"count": items.len()}))
        }
        "items" | "play" | "restore" => {
            let id = playlist_id()?;
            let saved = crate::users::playlist_items(&lib.db, user, id)?;
            let items: Vec<_> = saved.iter().filter_map(|item| item.to_item(lib)).collect();
            if items.is_empty() { return err("No items in this playlist are available"); }
            for item in &items {
                match item {
                    Item::Track(id) if view.is_some_and(|view| !view.tracks.get(*id)) => return err("Blocked by parental controls"),
                    Item::Url { url, .. } => check_favorite_access(server, rules, url)?,
                    _ => {}
                }
            }
            let count = items.len();
            let name = crate::users::playlists(&lib.db, user).map_err(|e| e.to_string())?.into_iter()
                .find(|p| p.id == id).ok_or("Playlist not found")?.name;
            if a.p(1) == "items" {
                let ids: Vec<_> = items.iter().filter_map(|item| match item { Item::Track(t) => Some(*t), _ => None }).collect();
                let tracks: HashMap<_,_> = lib.tracks_info(&ids).into_iter().map(|t| (t.id,t)).collect();
                let rows = items.iter().enumerate().map(|(i, item)| match item {
                    Item::Track(t) => {
                        let Some(track) = tracks.get(t) else { return Value::Object(fields::missing(*t)) };
                        let mut row = fields::track(track, "adleSKE", None);
                        if track.kind == Kind::Audiobook && let Some((album, ms)) = lib.book_of_track(*t) {
                            row.insert("book_id".into(), json!(album));
                            row.insert("book_ms".into(), json!(ms));
                        }
                        Value::Object(row)
                    }
                    Item::Url { url, title } => json!({"id": -(i as i64 + 1), "url":url, "title":title, "remote":1}),
                }).collect::<Vec<_>>();
                return Ok(json!({"name": name, "items":rows, "missing":saved.len()-count}));
            }
            let player = player.ok_or("Choose a player first")?;
            if a.p(1) == "play" {
                let a = a.clone();
                let (items, key) = if let Some(index) = a.tag_u32("only") {
                    (vec![items.get(index as usize).ok_or("Unknown playlist item")?.clone()], String::new())
                } else {
                    (items, format!("playlist:{id}"))
                };
                return server.call(move |c| play_selection(c, &player, &a, items, key, name, None)).await;
            }
            server.call(move |c| {
                let m = check_queue(c, &player)?;
                c.restore_saved_queue(&player, items)?;
                let context = &mut c.players.get_mut(&m).unwrap().queue.context;
                context.key = format!("playlist:{id}");
                context.source = name;
                context.pending = true;
                Ok::<_, String>(())
            }).await?;
            Ok(json!({"count": count, "missing": saved.len() - count}))
        }
        "delete" => {
            let id = playlist_id()?;
            crate::users::delete_playlist(&lib.db, user, id)?;
            let url = format!("{}{id}", favourites::PLAYLIST);
            server.state.lock().favorites.retain(|f| f.url != url);
            server.mark_dirty();
            Ok(json!({}))
        }
        _ => err("Unknown saved playlists command"),
    }
}

async fn playlist_command(server: &Arc<Server>, lib: &Arc<Library>, v: Option<&View>, pid: String, who: Option<&str>, a: Args) -> Result<Value, String> {
    let sub = a.p(1).to_string();
    let arg = match (a.p(2), a.tag("playlist_index")) {
        ("", Some(i)) => i.to_string(),
        (x, _) => x.to_string(),
    };
    let arg3 = a.p(3).to_string();
    let queue_stamp = a.tag("queue_stamp").and_then(|s| s.parse::<f64>().ok());
    let from_index = a.tag("from_index").and_then(|s| s.parse::<usize>().ok());
    let revision = a.tag("queue_revision").map(str::to_owned);
    let check_queue = move |c: &Core, id: &str| -> Result<(), String> {
        c.check_revision(id, revision.as_deref())?;
        if let Some(p) = c.players.get(&c.master_of(id))
            && (queue_stamp.is_some_and(|stamp| stamp != p.playlist_ts)
                || from_index.is_some_and(|index| index != c.queue_index(id)))
        {
            return Err("The queue changed. Try again from the updated queue.".into());
        }
        Ok(())
    };
    match sub.as_str() {
        "play" | "load" | "add" | "append" | "insert" | "insertlist" => {
            let rules: Vec<_> = server.profile_for_player(&pid).into_iter().map(|(_, profile)| profile).collect();
            let items = favourites::resolve(server, who, v, &rules, &arg, &arg3);
            if items.is_empty() {
                return err("nothing to play (not found or blocked)");
            }
            let resume = if matches!(sub.as_str(), "play" | "load") && a.tag("restart") != Some("1") {
                who.map_or(0, |listener| server.plugins.recorded_resume(lib, listener, &arg))
            } else { 0 };
            server
                .call(move |c| {
                    check_queue(c, &pid)?;
                    match sub.as_str() {
                        "play" | "load" => c.queue_load_at(&pid, items, 0, true, resume)?,
                        "add" | "append" => {
                            c.enqueue(&pid, items, if sub == "append" { Placement::After } else { Placement::Add })?;
                        }
                        _ => {
                            c.queue_insert(&pid, items)?;
                        }
                    }
                    Ok(json!({}))
                })
                .await
        }
        "loadtracks" | "addtracks" | "inserttracks" | "playtracks" => {
            let items = resolve_search_terms(lib, v, &a.pos[2..]);
            server
                .call(move |c| {
                    match sub.as_str() {
                        "loadtracks" | "playtracks" => c.queue_load(&pid, items, 0, true)?,
                        "addtracks" => {
                            c.queue_add(&pid, items)?;
                        }
                        _ => {
                            c.queue_insert(&pid, items)?;
                        }
                    }
                    Ok(json!({}))
                })
                .await
        }
        "playalbum" | "loadalbum" | "addalbum" | "insertalbum" => {
            // playlist playalbum <genre> <artist> <album> <title>  ('*' = any)
            let pick = |i: usize| a.pos.get(i).filter(|s| !s.is_empty() && *s != "*").cloned();
            let (genre, artist, album, title) = (pick(2), pick(3), pick(4), pick(5));
            let eq = |a: &Option<String>, b: &str| a.as_ref().map(|x| x.eq_ignore_ascii_case(b)).unwrap_or(true);
            let candidates: Vec<TrackId> = if let Some(al) = &album {
                lib.albums(v, &AlbumQuery { search: Some(al), ..Default::default() }, 0, usize::MAX)
                    .1
                    .into_iter()
                    .filter(|x| x.title.eq_ignore_ascii_case(al))
                    .flat_map(|x| lib.album_track_ids(x.id))
                    .collect()
            } else if let Some(ar) = &artist {
                lib.artists(v, &ArtistQuery { search: Some(ar), ..Default::default() }, 0, usize::MAX)
                    .1
                    .into_iter()
                    .filter(|x| x.name.eq_ignore_ascii_case(ar))
                    .flat_map(|x| lib.track_ids(v, &TrackQuery { artist: Some(x.id), ..Default::default() }))
                    .collect()
            } else {
                lib.track_ids(v, &TrackQuery { kind: Some(Kind::Music), search: title.as_deref(), ..Default::default() })
            };
            let ids: Vec<TrackId> = lib
                .tracks_info(&candidates)
                .into_iter()
                .filter(|t| {
                    v.map(|v| v.tracks.get(t.id)).unwrap_or(true)
                        && (genre.is_none() || t.genres.iter().any(|g| eq(&genre, &g.1)))
                        && (artist.is_none() || t.artists.iter().any(|x| eq(&artist, &x.1)) || t.album_artist.as_ref().map(|x| eq(&artist, &x.1)).unwrap_or(false))
                        && eq(&album, &t.album)
                        && eq(&title, &t.title)
                })
                .map(|t| t.id)
                .collect();
            let items: Vec<Item> = ids.into_iter().map(Item::Track).collect();
            server
                .call(move |c| {
                    match sub.as_str() {
                        "playalbum" | "loadalbum" => c.queue_load(&pid, items, 0, true)?,
                        "addalbum" => {
                            c.queue_add(&pid, items)?;
                        }
                        _ => {
                            c.queue_insert(&pid, items)?;
                        }
                    }
                    Ok(json!({}))
                })
                .await
        }
        "clear" | "clearmanual" | "undoadd" => {
            let range = if sub == "undoadd" {
                if a.tag("queue_revision").is_none() { return err("Missing queue revision"); }
                let at = arg.parse::<usize>().map_err(|_| "Bad queue position")?;
                let n = arg3.parse::<usize>().map_err(|_| "Bad track count")?;
                Some(at..at.saturating_add(n))
            } else { None };
            server.call(move |c| {
                check_queue(c, &pid)?;
                if sub == "clear" {
                    c.queue_clear(&pid);
                    Ok(json!({}))
                } else {
                    Ok(json!({"removed": c.clear_requests(&pid, range)?}))
                }
            }).await
        }
        "delete" => {
            // playlist delete <url> ; or by index via "playlist delete" in some apps
            if let Ok(i) = arg.parse::<usize>() {
                server.call(move |c| { check_queue(c, &pid)?; c.queue_delete(&pid, i); Ok::<_, String>(()) }).await?;
            } else {
                let items = resolve_url(lib, None, &arg, "");
                let set: std::collections::HashSet<Item> = items.into_iter().collect();
                server.call(move |c| c.queue_delete_where(&pid, |i| set.contains(i))).await;
            }
            Ok(json!({}))
        }
        "deleteitem" => {
            let items = resolve_url(lib, None, &arg, "");
            let set: std::collections::HashSet<Item> = items.into_iter().collect();
            server.call(move |c| c.queue_delete_where(&pid, |i| set.contains(i))).await;
            Ok(json!({}))
        }
        "deletegroup" => {
            let (artist, album) = (a.tag_u32("artist_id"), a.tag_u32("album_id"));
            if artist.is_some() == album.is_some() {
                return err("Choose one artist or album");
            }
            let lib = lib.clone();
            server.call(move |c| {
                check_queue(c, &pid)?;
                let tracks = lib.tracks_info(&c.queue_track_ids(&pid));
                let matches: std::collections::HashSet<_> = tracks.into_iter().filter(|t| {
                    if let Some(artist) = artist {
                        t.artists.iter().any(|(id, _)| *id == artist)
                    } else {
                        t.album_id == album
                    }
                }).map(|t| t.id).collect();
                let removed = c.queue_delete_where(&pid, |item| matches!(item, Item::Track(id) if matches.contains(id)));
                Ok(json!({"removed": removed}))
            }).await
        }
        "move" => {
            let (from, to) = (arg.parse().map_err(|_| "bad index")?, arg3.parse().map_err(|_| "bad index")?);
            server.call(move |c| {
                check_queue(c, &pid)?;
                c.queue_move(&pid, from, to);
                Ok(json!({}))
            }).await
        }
        "index" | "jump" => {
            if arg == "?" {
                return Ok(server.call(move |c| json!({"_index": c.queue_index(&pid)})).await);
            }
            let (rel, val) = parse_rel(&arg).ok_or("bad index")?;
            server
                .call(move |c| {
                    check_queue(c, &pid)?;
                    if rel {
                        c.cmd_jump_rel(&pid, val as i64);
                        Ok(json!({}))
                    } else {
                        c.cmd_jump(&pid, val.max(0.0) as usize).map(|_| json!({}))
                    }
                })
                .await
        }
        "shuffle" => {
            if arg == "?" {
                return Ok(server.call(move |c| json!({"_shuffle": c.players[&c.master_of(&pid)].shuffle})).await);
            }
            let mode = arg.parse().ok();
            server.call(move |c| c.cmd_shuffle(&pid, mode)).await;
            Ok(json!({}))
        }
        "repeat" => {
            if arg == "?" {
                return Ok(server.call(move |c| json!({"_repeat": c.players[&c.master_of(&pid)].repeat})).await);
            }
            let mode = arg.parse().ok();
            server.call(move |c| c.cmd_repeat(&pid, mode)).await;
            Ok(json!({}))
        }
        "mode" => {
            let enabled = match arg.as_str() {
                "on" => Some(Some(true)),
                "off" => Some(Some(false)),
                "default" => Some(None),
                "" | "?" => None,
                _ => return err("Choose on, off, or default for DJ mode"),
            };
            Ok(server.call(move |c| {
                if let Some(enabled) = enabled {
                    c.set_queue_dj(&pid, enabled);
                }
                json!({"_mode": if c.queue_dj(&pid) { "on" } else { "off" }})
            }).await)
        }
        "tracks" => Ok(server.call(move |c| json!({"_tracks": c.players[&c.master_of(&pid)].queue.len()})).await),
        "title" | "artist" | "album" | "genre" | "duration" | "path" | "url" | "remote" => {
            let lib = lib.clone();
            let pos = arg3.parse().ok().or_else(|| arg.parse().ok());
            Ok(server.call(move |c| current_field(c, &lib, &pid, &sub, pos)).await)
        }
        "name" => Ok(json!({"_name": ""})),
        "modified" => Ok(json!({"_modified": 0})),
        "playlistsinfo" => Ok(json!({})),
        "save" => err("saved playlists not supported yet"),
        "zap" => {
            let idx: Option<usize> = arg.parse().ok();
            server
                .call(move |c| {
                    let m = c.master_of(&pid);
                    let i = idx.unwrap_or_else(|| c.players[&m].cur.as_ref().map(|x| x.pos).unwrap_or(c.players[&m].index));
                    c.queue_delete(&pid, i);
                })
                .await;
            Ok(json!({}))
        }
        _ => err(format!("unknown playlist command: {sub}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::scan::{self, RawTrack};

    #[tokio::test]
    async fn browse_books_without_connected_player() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-book-browse-{}", crate::security::random_hex(8)));
        let (server, rx) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), rx));
        let lib = &server.lib;
        let raw = RawTrack {
            kind: Some(Kind::Audiobook), path: "/books/Novel/01.mp3".into(),
            title: "Chapter one".into(), album: "Novel".into(), series: "Trilogy".into(),
            artists: vec!["Author".into()], duration_ms: 120_000, ..Default::default()
        };
        lib.db.write(|c| scan::apply(c, &[("/books".into(), Kind::Audiobook)], vec![raw], &[])).unwrap();
        let track = lib.find_track_by_path(std::path::Path::new("/books/Novel/01.mp3")).unwrap();
        let album = lib.track(track).unwrap().album_id.unwrap();
        let info = ["bookinfo".into(), format!("album_id:{album}")];
        let caller = Caller::default();
        let player = "02:aa:00:00:00:11";
        let offline = Some(player);
        // A previously selected player may be entirely unknown to this server.
        for selected in [None, offline] {
            let book = execute(&server, &caller, selected, &info).await.unwrap();
            assert_eq!(book["parts"][0]["title"], "Chapter one");
            assert!(book["position_ms"].is_null());
            assert_eq!(book["nights"], json!([]));
            let series = execute(&server, &caller, selected, &["books".into(), "series".into()]).await.unwrap();
            assert_eq!(series["series_loop"][0]["name"], "Trilogy");
        }
        // A remembered player has a listener and rules even before reconnecting.
        server.state.lock().players.entry(player.into()).or_default().assumed_user = Some(7);
        lib.save_book_progress("u:7", album, track, 23_000, 23_000);
        let book = execute(&server, &caller, offline, &info).await.unwrap();
        assert_eq!(book["position_ms"], 23_000);
        let progress = ["books".into(), "inprogress".into()];
        assert_eq!(execute(&server, &caller, offline, &progress).await.unwrap()["count"], 1);
        let places = ["listening".into(), "0".into(), "5000".into(), "library_id:audiobooks".into()];
        assert_eq!(execute(&server, &caller, offline, &places).await.unwrap()["items"][0]["position_ms"], 23_000);
        assert_eq!(execute(&server, &caller, None, &progress).await.unwrap()["count"], 0);
        let signed_in = Caller { user: Some(crate::users::User {
            id: 8, name: "Reader".into(), role: crate::users::Role::Adult,
            profile: None, book_age: None, pin_hash: None, google: None, announce: None,
        }), ..Default::default() };
        lib.save_book_progress("u:8", album, track, 42_000, 42_000);
        for selected in [None, offline] {
            assert_eq!(execute(&server, &signed_in, selected, &info).await.unwrap()["position_ms"], 42_000);
        }
        assert!(execute(&server, &caller, offline, &["play".into()]).await.is_err());
        {
            let mut state = server.state.lock();
            state.profiles.insert("restricted".into(), Profile { block_audiobooks: true, ..Default::default() });
            state.players.get_mut(player).unwrap().profile = Some("restricted".into());
        }
        assert!(execute(&server, &caller, offline, &info).await.is_err());
        assert_eq!(execute(&server, &caller, offline, &progress).await.unwrap()["count"], 0);
        let shelf = ["albums".into(), "0".into(), "20".into(), "library_id:audiobooks".into()];
        assert_eq!(execute(&server, &caller, offline, &shelf).await.unwrap()["count"], 0);
        assert_eq!(execute(&server, &caller, offline, &places).await.unwrap()["count"], 0);
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }

}

#[cfg(test)]
mod radio_menu_tests {
    use super::*;
    use crate::library::scan::{self, RawTrack};

    const ID: &str = "00:04:20:00:00:31";

    /// SqueezePlay shows nothing at all unless a menu with items has these.
    fn shown(menu: &Value) {
        assert!(menu["count"].as_u64().unwrap() > 0 && menu["offset"].is_u64() && menu["item_loop"].is_array(), "an empty screen: {menu}");
    }

    /// Send what a Squeezebox Radio would for one of an item's actions: the
    /// item's own, else the list's `base` with the item's `params` mixed in.
    fn press(menu: &Value, row: usize, name: &str) -> Vec<String> {
        shown(menu);
        let item = &menu["item_loop"][row];
        let (action, shared) = match item["actions"].get(name) {
            Some(own) => (own, None),
            None => {
                let base = menu["base"]["actions"].get(name).unwrap_or_else(|| panic!("the Radio would only bump: no {name}"));
                (base, base["itemsParams"].as_str().map(|k| item[k].as_object().expect("item params")))
            }
        };
        let mut cmd: Vec<String> = action["cmd"].as_array().unwrap().iter().map(crate::http::value_to_arg).collect();
        for (k, v) in action["params"].as_object().into_iter().chain(shared).flatten() {
            cmd.push(format!("{k}:{}", crate::http::value_to_arg(v)));
        }
        cmd
    }

    fn row(menu: &Value, text: &str) -> usize {
        shown(menu);
        menu["item_loop"].as_array().unwrap().iter().position(|i| i["text"].as_str().unwrap().starts_with(text))
            .unwrap_or_else(|| panic!("no {text} in {menu}"))
    }

    fn args(cmd: &[&str]) -> Vec<String> {
        cmd.iter().map(|s| s.to_string()).collect()
    }

    #[tokio::test]
    async fn plus_and_preset_buttons_work_everywhere() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-radio-menus-{}", crate::security::random_hex(8)));
        let (server, rx) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), rx));
        let lib = &server.lib;
        let song = |n: u32| RawTrack {
            kind: Some(Kind::Music), path: format!("/music/Band/Record/{n}.mp3").into(), title: format!("Song {n}"),
            album: "Record".into(), artists: vec!["Band".into()], track_no: n as _, duration_ms: 60_000, ..Default::default()
        };
        lib.db.write(|c| scan::apply(c, &[("/music".into(), Kind::Music)], vec![song(1), song(2), song(3)], &[])).unwrap();
        let id = |n: u32| lib.find_track_by_path(std::path::Path::new(&format!("/music/Band/Record/{n}.mp3"))).unwrap();
        let (one, two, three) = (id(1), id(2), id(3));
        let album = lib.track(one).unwrap().album_id.unwrap();
        let (tx, _sink) = tokio::sync::mpsc::channel(1024);
        server.call(move |c| {
            let helo = crate::slimproto::Helo { device_id: 12, mac: ID.into(), caps: vec!["mp3".into()], ..Default::default() };
            c.on_connect(helo, 1, tx, "10.0.0.31".parse().unwrap());
            let station = Item::Url { title: "Station".into(), url: "https://example.org/live.mp3".into() };
            c.players.get_mut(ID).unwrap().queue.append(vec![Item::Track(one), station]);
        }).await;
        server.state.lock().players.entry(ID.into()).or_default().assumed_user = Some(7);
        let radio = Caller { ip: Some("10.0.0.31".parse().unwrap()), ..Default::default() };
        let run = |cmd: Vec<String>| {
            let (server, radio) = (server.clone(), radio.clone());
            async move { execute(&server, &radio, Some(ID), &cmd).await }
        };
        let queue = || server.call(|c| (0..c.players[ID].queue.len()).map(|i| c.players[ID].queue.get(i).unwrap().clone()).collect::<Vec<_>>());
        let favorites = || server.state.lock().favorites.iter().map(|f| (f.url.clone(), f.player.clone())).collect::<Vec<_>>();

        // + on a song: Play next, which closes the menu and says so.
        let songs = run(args(&["browselibrary", "items", "0", "50", "mode:tracks", &format!("album_id:{album}")])).await.unwrap();
        let menu = run(press(&songs, row(&songs, "2. Song 2"), "more")).await.unwrap();
        let next = row(&menu, "Play next");
        assert_eq!(menu["item_loop"][next]["actions"]["go"]["nextWindow"], "parent");
        let cmd = press(&menu, next, "go");
        let done = run(cmd.clone()).await.unwrap();
        assert_eq!(popup(&server, &cmd, &done).unwrap()["text"], json!(["Playing next", "Song 2"]));
        assert_eq!(queue().await[1], Item::Track(two));

        // + on an album and an artist.
        for list in ["albums", "artists"] {
            let list = run(args(&["browselibrary", "items", "0", "50", &format!("mode:{list}")])).await.unwrap();
            let menu = run(press(&list, 0, "more")).await.unwrap();
            let before = queue().await.len();
            run(press(&menu, row(&menu, "Add to queue"), "go")).await.unwrap();
            assert_eq!(queue().await.len(), before + 3);
        }

        // Favourites belong to the person the Radio is assigned to, are saved
        // once, and the same menu then takes them out.
        let albums = run(args(&["browselibrary", "items", "0", "50", "mode:albums"])).await.unwrap();
        let menu = run(press(&albums, 0, "more")).await.unwrap();
        let add = press(&menu, row(&menu, "Add to Favorites"), "go");
        run(add.clone()).await.unwrap();
        run(add).await.unwrap();
        assert_eq!(favorites(), [(format!("trill:album:{album}"), Some("u:7".to_string()))]);
        let listed = run(args(&["favorites", "items", "0", "50", "menu:favorites"])).await.unwrap();
        let menu = run(press(&listed, 0, "more")).await.unwrap();
        run(press(&menu, row(&menu, "Remove from Favorites"), "go")).await.unwrap();
        assert!(favorites().is_empty());

        // Artists and years are favourites too, by address, and play.
        let artist = format!("trill:artist:{}", lib.artists(None, &ArtistQuery::default(), 0, 1).1[0].id);
        for save in ["save:1", "save:1"] {
            assert_eq!(run(args(&["favorites", "item", &format!("url:{artist}"), save])).await.unwrap()["saved"], true);
        }
        assert_eq!(favorites(), [(artist.clone(), Some("u:7".to_string()))]);
        let before = queue().await.len();
        run(args(&["favorites", "playlist", "add", "item_id:0"])).await.unwrap();
        assert_eq!(queue().await.len(), before + 3);
        for unknown in ["trill:artist:999", "trill:playlist:1", "trill:year:0", "file:///nowhere.mp3"] {
            assert!(run(args(&["favorites", "item", &format!("url:{unknown}"), "save:1"])).await.is_err(), "{unknown}");
        }
        assert_eq!(run(args(&["favorites", "item", &format!("url:{artist}"), "save:0"])).await.unwrap()["saved"], false);

        // What's played more than once is suggested, until it's saved.
        // Plays before 2027 are known by the words of the log alone.
        let old = favourites::WORDS_UNTIL - 1000;
        let recent = chrono::Utc::now().timestamp_millis();
        let song = fields::track_url(&lib.track(two).unwrap().path);
        // (The log has this test's own plays by now, written on other threads.)
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        lib.db.write(|c| {
            c.execute("DELETE FROM audit_event", [])?;
            for (at, user, item, detail) in [(recent, None, Some(&song), "Played"), (recent, Some(7), Some(&song), "Played"),
                (recent, Some(8), Some(&artist), "Played"), (recent, Some(8), Some(&artist), "Played"),
                (old, Some(7), None, "Played “Record” by Band"), (old, Some(7), None, "Played “Record” by Band"), (old, Some(7), None, "Played “Record” by Band")] {
                c.execute("INSERT INTO audit_event(at_ms, kind, user_id, player, detail, item) VALUES (?1, 'player.play', ?2, ?3, ?4, ?5)",
                    rusqlite::params![at, user, ID, detail, item])?;
            }
            Ok(())
        }).unwrap();
        let suggest = || async {
            let found = run(args(&["favorites", "suggest"])).await.unwrap();
            found["items"].as_array().unwrap().iter().map(|i| (i["url"].as_str().unwrap().to_owned(), i["plays"].as_i64().unwrap())).collect::<Vec<_>>()
        };
        let record = format!("trill:album:{album}");
        let album_first = suggest().await;
        assert!(album_first.contains(&(song.clone(), 2)) && !album_first.iter().any(|(url, _)| *url == artist), "{album_first:?}");
        // (Real time moves on, and old plays drop out of the 90 days.)
        if recent - old < 80 * 86_400_000 { assert_eq!(album_first[0], (record, 3)); }
        run(args(&["favorites", "item", &format!("url:{song}"), "save:1"])).await.unwrap();
        assert!(!suggest().await.iter().any(|(url, _)| *url == song));
        run(args(&["favorites", "delete", "item_id:0"])).await.unwrap();

        // Now Playing's + names only the queue position; streams work too.
        let station = queue().await.iter().position(|i| matches!(i, Item::Url { .. })).unwrap();
        let menu = run(args(&["contextmenu", "0", "200", &format!("playlist_index:{station}"), "menu:track", "context:playlist"])).await.unwrap();
        run(press(&menu, row(&menu, "Add to Favorites"), "go")).await.unwrap();
        assert_eq!(favorites()[0].0, "https://example.org/live.mp3");
        let status = run(args(&["status", "0", "50", "menu:menu"])).await.unwrap();
        assert_eq!(run(press(&status, station, "more")).await.unwrap()["count"], 3);
        // SqueezePlay fails on an answer without items, so a refusal has one.
        let gone = run(args(&["contextmenu", "0", "200", "playlist_index:999"])).await.unwrap();
        assert_eq!(gone["count"], 1);

        // Presets: nothing at first, then saved from a list and from Now Playing.
        assert_eq!(status["preset_loop"], json!([0, 0, 0, 0, 0, 0]));
        let empty = args(&["button", "preset_4.single"]);
        assert!(run(empty).await.is_err());
        let cmd = press(&songs, row(&songs, "3. Song 3"), "set-preset-2");
        let done = run(cmd.clone()).await.unwrap();
        assert_eq!(popup(&server, &cmd, &done).unwrap()["text"], json!(["Saved to preset 2", "Song 3"]));
        run(args(&["jivefavorites", "set_preset", "playlist_index:0", "key:1"])).await.unwrap();
        let status = run(args(&["status", "0", "50", "menu:menu"])).await.unwrap();
        assert_eq!(status["preset_loop"], json!([1, 1, 0, 0, 0, 0]));
        run(args(&["button", "preset_2.single"])).await.unwrap();
        assert_eq!(queue().await, [Item::Track(three)]);

        // A battery report shows up in the status and the players list.
        assert!(status["battery"].is_null());
        run(args(&["battery", "percent:62", "charging:0"])).await.unwrap();
        assert!(run(args(&["battery", "percent:162"])).await.is_err());
        let status = run(args(&["status", "-", "1"])).await.unwrap();
        assert_eq!(status["battery"], json!({"percent": 62, "charging": false}));

        // Parental rules hold when a preset is pressed, and when one is saved.
        {
            let mut state = server.state.lock();
            state.profiles.insert("strict".into(), Profile { blocked_artists: vec!["Band".into()], ..Default::default() });
            state.players.get_mut(ID).unwrap().profile = Some("strict".into());
        }
        assert!(run(args(&["button", "preset_1.single"])).await.is_err());
        let cmd = args(&["jivefavorites", "set_preset", &format!("track_id:{one}"), "key:3"]);
        assert!(run(cmd.clone()).await.is_err());
        assert_eq!(popup(&server, &cmd, &json!({"error": "Blocked"})).unwrap()["text"], json!(["Blocked"]));

        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}

#[cfg(test)]
mod wake_tests {
    use super::*;

    /// An app tapping pause or seeking on a player that a finished bedtime
    /// story switched off resumes it; internal callers and parental locks
    /// leave it off.
    #[tokio::test]
    async fn pause_or_seek_wakes_a_switched_off_player() {
        use crate::core::Mode;
        const ID: &str = "02:aa:00:00:00:21";
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-wake-{}", crate::security::random_hex(8)));
        let (server, rx) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), rx));
        let (tx, _sink) = tokio::sync::mpsc::channel(1024);
        server.call(move |c| {
            let helo = crate::slimproto::Helo { device_id: 12, mac: ID.into(), caps: vec!["pcm".into(), "mp3".into()], ..Default::default() };
            c.on_connect(helo, 1, tx, "127.0.0.1".parse().unwrap());
            let p = c.players.get_mut(ID).unwrap();
            p.queue.append(vec![Item::Url { title: "Story".into(), url: "https://example.org/story.mp3".into() }]);
        }).await;
        let off = |server: &Arc<Server>| server.call(|c| {
            c.cmd_stop(ID);
            let _ = c.cmd_power(ID, false);
        });
        let state = |server: &Arc<Server>| server.call(|c| (c.players[ID].power, c.players[ID].mode == Mode::Play));
        let app = Caller { ip: Some("10.0.0.5".parse().unwrap()), ..Default::default() };
        let pause = ["pause".to_string(), "1".to_string()];

        // The web player letting go (no address) must not start anything.
        off(&server).await;
        execute(&server, &Caller::default(), Some(ID), &pause).await.unwrap();
        assert_eq!(state(&server).await, (false, false));

        // A stale app's "pause 1" and a seek both switch it on and play.
        execute(&server, &app, Some(ID), &pause).await.unwrap();
        assert_eq!(state(&server).await, (true, true));
        off(&server).await;
        execute(&server, &app, Some(ID), &["time".into(), "67".into()]).await.unwrap();
        assert_eq!(state(&server).await, (true, true));

        // Switched on and playing, "pause 1" still pauses.
        execute(&server, &app, Some(ID), &pause).await.unwrap();
        assert_eq!(state(&server).await, (true, false));

        // Kept off by parental rules: stays off.
        off(&server).await;
        server.state.lock().players.entry(ID.into()).or_default().bedtime_off_until = Some(chrono::Utc::now().timestamp() + 3600);
        let _ = execute(&server, &app, Some(ID), &pause).await;
        let _ = execute(&server, &app, Some(ID), &["time".into(), "67".into()]).await;
        assert_eq!(state(&server).await, (false, false));

        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}
