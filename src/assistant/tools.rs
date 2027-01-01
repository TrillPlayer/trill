//! The tools an agent uses to work Trill: one list, served over MCP to
//! outside agents and given directly to the built-in assistant.

use crate::access::Caller;
use crate::server::Server;
use serde_json::{Value, json};
use std::sync::Arc;

/// Who is acting, and with what token (for `trill_api`).
pub struct Ctx {
    pub server: Arc<Server>,
    pub caller: Caller,
    pub token: String,
    /// The assistant conversation this run belongs to, if any.
    pub session: Option<i64>,
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name": name, "description": description,
        "input_schema": {"type": "object", "properties": properties, "required": required}})
}

const PLAYER: &str = "A player's name (e.g. \"Kitchen\") or MAC address, from `players`.";

pub fn list() -> Vec<Value> {
    vec![
        tool("players", "Every player in the house: name, MAC, power, playback mode, bedtime timer (seconds remaining or null), what's on and how long its queue is. Start here before playing anything.", json!({}), &[]),
        tool("import_guide", "Save a Listening Guide on this server from a public ranked music article. Pass url to fetch the list, artwork and notes. For unsupported pages pass guide with trill_guide:1, id (lowercase slug), title, sources [{title,url}], and stops [{album:{artist,title} OR song:{artist,title}, rank, section, text, images:[{src:HTTPS URL,credit}]}]. Preserve order, never guess entries. Only on user request. While running, call again with only job until result or error. Report counts and link. Does not play or download music.",
            json!({"url":{"type":"string"}, "kind":{"type":"string","enum":["album","song"],"description":"Optional hint for a single-kind list. Omit for mixed lists."},
                   "images":{"type":"boolean","description":"Save source images locally (default true)."}, "guide":{"type":"object"}, "job":{"type":"string"}}), &[]),
        tool("search_library", "Search the music library by words in titles, artists and albums. Returns matching songs (with ids, artist, album, year, genre, duration), albums and artists.",
            json!({"query": {"type": "string"}, "limit": {"type": "integer", "description": "Songs to return, default 25, at most 200."}}), &["query"]),
        tool("browse", "Browse the library. what: artist_albums | artist_tracks | album_tracks (need id), genres (all genres with ids), genre_albums | genre_tracks (genre id), year_albums | year_tracks (id is the year), random_tracks (optionally id = genre id). Track lists include ids, artist, album, year, genre and duration; random_tracks gives a fresh random sample each time, good for digging out forgotten songs.",
            json!({"what": {"type": "string", "enum": ["artist_albums", "artist_tracks", "album_tracks", "genres", "genre_albums", "genre_tracks", "year_albums", "year_tracks", "random_tracks"]},
                   "id": {"type": "integer"}, "limit": {"type": "integer", "description": "Default 100, at most 500."}}), &["what"]),
        tool("artist_info", "About an artist: biography, similar artists in the library (with reasons), similar artists who aren't in the library, and their most popular songs (marking which ones the library has).",
            json!({"artist_id": {"type": "integer"}}), &["artist_id"]),
        tool("listening_history", "What the household has listened to: the most recently played songs and the most played ever, as file paths (Artist/Album/NN Title) with play counts.",
            json!({"limit": {"type": "integer", "description": "Default 40."}}), &[]),
        tool("play", "Play songs on a player. Give track_ids (played in the order given) or one of album_id, artist_id, genre_id, year (everything from that year, in order), or any of best_of_artist_id, best_of_genre_id and one of best_of_year or best_of_decade together (a shuffled mix of up to 40 of the best-known songs, for requests like \"play the best songs of 2009\" or \"the best of 80s rock\"; always replaces the queue). mode: replace (clear the queue and play now), next (play after the current song) or add (end of the queue).",
            json!({"player": {"type": "string", "description": PLAYER}, "track_ids": {"type": "array", "items": {"type": "integer"}},
                   "album_id": {"type": "integer"}, "artist_id": {"type": "integer"}, "genre_id": {"type": "integer"}, "year": {"type": "integer"},
                   "best_of_artist_id": {"type": "integer"}, "best_of_genre_id": {"type": "integer"}, "best_of_year": {"type": "integer"}, "best_of_decade": {"type": "integer", "description": "The decade's first year, e.g. 1990."},
                   "mode": {"type": "string", "enum": ["replace", "next", "add"]}}), &["player", "mode"]),
        tool("queue", "A player's queue: what's playing (index, elapsed seconds) and the songs in order, with ids and indexes.",
            json!({"player": {"type": "string", "description": PLAYER}}), &["player"]),
        tool("control", "Control a player. action: pause | resume | stop | next | previous | volume (value 0-100) | jump (value = queue index) | remove (value = queue index) | clear | power_on | power_off.",
            json!({"player": {"type": "string", "description": PLAYER}, "action": {"type": "string", "enum": ["pause", "resume", "stop", "next", "previous", "volume", "jump", "remove", "clear", "power_on", "power_off"]},
                   "value": {"type": "integer"}}), &["player", "action"]),
        tool("announce", "Show a short note to the listener on a player's Now Playing screen in Trill (and in the conversation), e.g. why this song, who the artist is. One or two sentences.",
            json!({"player": {"type": "string", "description": PLAYER}, "text": {"type": "string"}}), &["player", "text"]),
        tool("start_session", "Keep DJing on a player after this reply: Trill wakes you when the queue is running low or the listener skips songs (dj), or at every new song (tour, for narrating a guided tour of discovery). Use it when asked to DJ, keep music going, or take someone on a tour. brief: the mood or theme in the listener's words, plus anything you've learnt about their taste.",
            json!({"player": {"type": "string", "description": PLAYER}, "kind": {"type": "string", "enum": ["dj", "tour"]}, "brief": {"type": "string"}}), &["player", "kind", "brief"]),
        tool("end_session", "Stop the DJ or tour session in this conversation (the music keeps playing).", json!({}), &[]),
        tool("medic", "The library health report from Trill's Medic: damaged tags, missing covers and genres, muddled track numbers, books without years, leftovers and disk space. Run listed fixes with trill_api POST /api/medic/fix/{action}.", json!({}), &[]),
        tool("lyrics_options", "Look up afresh the lyrics a song, or every song on an album, could have. Each song lists its choices: the lyrics it has now (current), what the lyrics providers found, and ones replaced earlier, each with an id, the album and length of the recording they were written for, whether they're timed, whether they use explicit words, and their opening lines. best marks the likeliest match by name and length, which can still be the wrong words: compare the opening lines. An album can take a minute.",
            json!({"track_id": {"type": "integer"}, "album_id": {"type": "integer", "description": "Instead of track_id."}, "query": {"type": "string", "description": "With track_id: search for these words instead of the song's own artist and title."}}), &[]),
        tool("set_lyrics", "Give a song one of the choices from lyrics_options, or no lyrics. It replaces the song's lyrics files, updates whether the song counts as explicit, and automatic lookups leave the choice alone afterwards. The old lyrics stay among the choices, so it can be undone.",
            json!({"track_id": {"type": "integer"}, "choice": {"type": "string", "description": "A choice's id, or \"none\" for no lyrics."}}), &["track_id", "choice"]),
        tool("list_folder", "Look inside a folder in the music or audiobook library: every file with its size and date, and for songs their length, bitrate and tags. hashes: true adds a SHA-256 per file and lists the files that are byte-for-byte identical. No path lists the library folders. Use it to sort out duplicates and stray files before remove_files or rename_file.",
            json!({"path": {"type": "string", "description": "Absolute, or relative to the first library folder."}, "hashes": {"type": "boolean"}}), &[]),
        tool("remove_files", "Move files out of the library (never deleted): they go to a dated batch in the removed-albums folder, which the owner empties, and restore_files puts a batch back. Up to 200 files. A song can only be removed as a duplicate: give keep, mapping each song being removed to the copy that stays (it must exist, stay, and be the same length). Other files (images, playlists, junk) need no keep. Check with list_folder first, and say what you removed.",
            json!({"paths": {"type": "array", "items": {"type": "string"}}, "keep": {"type": "object", "description": "For each song in paths: {\"<path removed>\": \"<path of the copy kept>\"}.", "additionalProperties": {"type": "string"}},
                   "reason": {"type": "string", "description": "Why, in a few words (names the batch)."}}), &["paths", "reason"]),
        tool("restore_files", "Put back a batch that remove_files moved out, by its batch name. Files whose place has been taken since are skipped.",
            json!({"batch": {"type": "string"}}), &["batch"]),
        tool("rename_file", "Rename or move one file within the library folders (the new folder must exist). It never overwrites and can't change the extension; a song's .lrc lyrics follow it. Fix tags with trill_api, not file names.",
            json!({"from": {"type": "string"}, "to": {"type": "string"}}), &["from", "to"]),
        tool("lms_command", "Run any Lyrion/LMS-compatible CLI command, as the apps do (e.g. [\"albums\",\"0\",\"20\",\"tags:lyja\",\"sort:new\"], [\"songinfo\",\"0\",\"100\",\"track_id:5\"], [\"playlist\",\"move\",\"5\",\"1\"]). player is needed for player commands.",
            json!({"player": {"type": "string", "description": PLAYER}, "command": {"type": "array", "items": {"type": "string"}}}), &["command"]),
        tool("trill_api", "Call Trill's admin web API for managing music only (metadata, artwork, genres, Medic, scans, intake, plugin actions); people, players, security and settings are refused. Useful: GET /api/medic; POST /api/medic (re-check); POST /api/medic/fix/{repair_tags|remove_empty|move_orphans|move_bins}; GET /api/albums/{id}/details; PUT /api/albums/{id}/details with {\"album\": {title, artist, album, album_artist, year, genre, compilation, series, series_part}, \"tracks\": [{\"id\", title, artist, track, disc, year, genre}]} (only the fields to change; writes the files' tags); GET /api/albums/{id}/genres (suggestions); POST /api/genres/apply {\"picks\": [[album_id, \"Genre\", \"source\"]]}; GET /api/artwork/missing; GET /api/intake; POST /api/scan; GET /api/plugin-actions?place=top_track.missing; POST /api/plugins/{plugin}/actions/{action} {\"context\":{...},\"values\":{...}} (e.g. the downloads plugin's \"get\" with values {query, format, preview}); GET /api/activity. Changes are written to the audit log.",
            json!({"method": {"type": "string", "enum": ["GET", "POST", "PUT", "DELETE"]}, "path": {"type": "string", "description": "Starts with /api/"}, "body": {"type": "object"}}), &["method", "path"]),
    ]
}

/// Admin API routes the assistant may call through trill_api: managing music
/// only. Text it reads (player names, stream titles, tags) can carry injected
/// instructions, so people, pairing, players, security and settings stay out
/// of reach. `*` matches one path segment.
const MUSIC_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/medic"), ("POST", "/api/medic"), ("POST", "/api/medic/fix/*"),
    ("GET", "/api/albums/*/details"), ("PUT", "/api/albums/*/details"), ("GET", "/api/albums/*/genres"),
    ("GET", "/api/albums/*/cover/options"), ("POST", "/api/albums/*/cover/restore"), ("PUT", "/api/artists/*/aliases"),
    ("GET", "/api/genres/lookup"), ("POST", "/api/genres/lookup"), ("DELETE", "/api/genres/lookup"),
    ("GET", "/api/genres/apply"), ("POST", "/api/genres/apply"),
    ("GET", "/api/artwork"), ("POST", "/api/artwork"), ("DELETE", "/api/artwork"), ("GET", "/api/artwork/missing"),
    ("GET", "/api/intake"), ("POST", "/api/intake/*"), ("GET", "/api/scan"), ("POST", "/api/scan"),
    ("GET", "/api/plugin-actions"), ("POST", "/api/plugins/*/actions/*"), ("GET", "/api/plugins/navigation"),
    ("GET", "/api/plugin-tracks/details"), ("POST", "/api/plugin-tracks/keep"),
    ("GET", "/api/activity"), ("GET", "/api/stats"), ("POST", "/api/rate"),
];

fn music_route(method: &str, path: &str) -> bool {
    // Judge the path the request will actually reach: no dot segments or escapes.
    let path = path.split(['?', '#']).next().unwrap_or("");
    if path.contains('%') || path.contains('\\') || path.split('/').any(|s| s == "." || s == "..") {
        return false;
    }
    let got: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    MUSIC_ROUTES.iter().any(|(m, pattern)| {
        let want: Vec<&str> = pattern.split('/').collect();
        *m == method && want.len() == got.len() && want.iter().zip(&got).all(|(w, g)| *w == "*" && !g.is_empty() || w == g)
    })
}

#[cfg(test)]
#[test]
fn trill_api_reaches_music_routes_only() {
    assert!(music_route("GET", "/api/medic"));
    assert!(music_route("PUT", "/api/albums/12/details"));
    assert!(music_route("POST", "/api/plugins/downloads/actions/get"));
    assert!(music_route("GET", "/api/plugin-actions?place=top_track.missing"));
    for (m, p) in [("POST", "/api/people"), ("POST", "/api/remote/pair"), ("PUT", "/api/security"), ("DELETE", "/api/people/1"),
        ("GET", "/api/medic/../people"), ("POST", "/api/medic/fix/%2e%2e/x"), ("PUT", "/api/profiles/kids"), ("GET", "/api/albums//details"),
        ("PUT", "/api/plugins/downloads"), ("POST", "/api/albums/3/remove"), ("PUT", "/api/tracks/3/explicit")] {
        assert!(!music_route(m, p), "{m} {p}");
    }
}

async fn exec(ctx: &Ctx, player: Option<&str>, cmd: &[&str]) -> Result<Value, String> {
    let cmd: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
    crate::commands::execute(&ctx.server, &ctx.caller, player, &cmd).await
}

/// A player's MAC from its name or MAC.
async fn player_id(ctx: &Ctx, name: &str) -> Result<String, String> {
    let list = exec(ctx, None, &["players", "0", "100"]).await?;
    let want = name.trim().to_lowercase();
    list["players_loop"].as_array().into_iter().flatten()
        .find(|p| p["name"].as_str().is_some_and(|n| n.to_lowercase() == want) || p["playerid"].as_str().is_some_and(|m| m.to_lowercase() == want))
        .and_then(|p| p["playerid"].as_str().map(str::to_string))
        .ok_or_else(|| format!("No player called {name}"))
}

const TRACK_TAGS: &str = "tags:alydgeso";

fn tracks(v: &Value) -> Value {
    json!(v["titles_loop"].as_array().into_iter().flatten().map(|t| json!({
        "id": t["id"], "title": t["title"], "artist": t["artist"], "album": t["album"], "album_id": t["album_id"],
        "artist_id": t["artist_id"], "year": t["year"], "genre": t["genre"], "seconds": t["duration"].as_f64().map(|d| d.round()),
    })).collect::<Vec<_>>())
}

fn albums(v: &Value) -> Value {
    json!(v["albums_loop"].as_array().into_iter().flatten().map(|a| json!({
        "id": a["id"], "album": a["album"], "artist": a["artist"], "artist_id": a["artist_id"], "year": a["year"],
    })).collect::<Vec<_>>())
}

/// A song's lyric choices, with only enough of the words to tell them apart.
fn lyrics_summary(found: &Value, most: usize) -> Value {
    let seconds = |v: &Value| v.as_f64().map(|ms| (ms / 1000.0).round());
    json!({"track_id": found["track_id"], "title": found["title"], "artist": found["artist"], "seconds": seconds(&found["duration_ms"]),
        "chosen_by_hand": found["chosen"], "problem": found["problem"],
        "choices": found["options"].as_array().into_iter().flatten().take(most).map(|o| json!({
            "id": o["id"], "current": o["current"], "best": o["best"], "replaced_earlier": o["earlier"], "from": o["source"],
            "title": o["title"], "artist": o["artist"], "album": o["album"], "seconds": seconds(&o["duration_ms"]), "timed": o["timed"], "explicit": o["explicit"],
            "opening": o["text"].as_str().unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).take(2).collect::<Vec<_>>().join(" / ").chars().take(120).collect::<String>(),
        })).collect::<Vec<_>>()})
}

pub async fn call(ctx: &Ctx, name: &str, args: &Value) -> Result<Value, String> {
    let s = |k: &str| args[k].as_str().map(str::trim).filter(|x| !x.is_empty());
    let n = |k: &str| args[k].as_i64();
    let limit = |default: i64, max: i64| n("limit").unwrap_or(default).clamp(1, max).to_string();
    match name {
        "import_guide" => crate::tours::import_guide(ctx.server.clone(), ctx.caller.clone(), args).await,
        "players" => {
            let list = exec(ctx, None, &["serverstatus", "0", "100", "picker:1"]).await?;
            let mut out = Vec::new();
            for p in list["players_loop"].as_array().into_iter().flatten() {
                let id = p["playerid"].as_str().unwrap_or_default();
                let st = exec(ctx, Some(id), &["status", "-", "1", "tags:al"]).await.unwrap_or(Value::Null);
                let now = &st["playlist_loop"][0];
                out.push(json!({"name": p["name"], "id": id, "model": p["modelname"], "connected": p["connected"], "power": p["power"],
                    "bedtime_in": list["picker_states"][id]["bedtime_in"],
                    "mode": st["mode"], "volume": st["mixer volume"], "now_playing": if now.is_null() { Value::Null } else { json!(format!("{} - {} ({})", now["artist"].as_str().unwrap_or("?"), now["title"].as_str().unwrap_or("?"), now["album"].as_str().unwrap_or(""))) },
                    "queue_length": st["playlist_tracks"], "queue_index": st["playlist_cur_index"]}));
            }
            Ok(json!(out))
        }
        "search_library" => {
            let q = s("query").ok_or("Say what to search for")?;
            let term = format!("search:{q}");
            let songs = exec(ctx, None, &["titles", "0", &limit(25, 200), &term, TRACK_TAGS]).await?;
            let al = exec(ctx, None, &["albums", "0", "15", &term, "tags:lyja"]).await?;
            let ar = exec(ctx, None, &["artists", "0", "15", &term]).await?;
            Ok(json!({"songs": tracks(&songs), "song_count": songs["count"], "albums": albums(&al),
                "artists": ar["artists_loop"].as_array().into_iter().flatten().map(|a| json!({"id": a["id"], "artist": a["artist"]})).collect::<Vec<_>>()}))
        }
        "browse" => {
            let what = s("what").ok_or("Say what to browse")?;
            let id = n("id");
            let need = || id.map(|i| i.to_string()).ok_or_else(|| format!("{what} needs an id"));
            let lim = limit(100, 500);
            Ok(match what {
                "genres" => {
                    let g = exec(ctx, None, &["genres", "0", "1000"]).await?;
                    json!(g["genres_loop"].as_array().into_iter().flatten().map(|g| json!({"id": g["id"], "genre": g["genre"]})).collect::<Vec<_>>())
                }
                "artist_albums" => albums(&exec(ctx, None, &["albums", "0", &lim, &format!("artist_id:{}", need()?), "tags:lyja", "sort:yearalbum"]).await?),
                "genre_albums" => albums(&exec(ctx, None, &["albums", "0", &lim, &format!("genre_id:{}", need()?), "tags:lyja"]).await?),
                "year_albums" => albums(&exec(ctx, None, &["albums", "0", &lim, &format!("year:{}", need()?), "tags:lyja"]).await?),
                "album_tracks" => tracks(&exec(ctx, None, &["titles", "0", &lim, &format!("album_id:{}", need()?), TRACK_TAGS, "sort:tracknum"]).await?),
                "artist_tracks" => tracks(&exec(ctx, None, &["titles", "0", &lim, &format!("artist_id:{}", need()?), TRACK_TAGS]).await?),
                "genre_tracks" => tracks(&exec(ctx, None, &["titles", "0", &lim, &format!("genre_id:{}", need()?), TRACK_TAGS, "sort:random"]).await?),
                "year_tracks" => tracks(&exec(ctx, None, &["titles", "0", &lim, &format!("year:{}", need()?), TRACK_TAGS, "sort:random"]).await?),
                "random_tracks" => {
                    let genre = id.map(|g| format!("genre_id:{g}"));
                    let mut cmd = vec!["titles", "0", &lim, TRACK_TAGS, "sort:random"];
                    if let Some(g) = &genre { cmd.push(g); }
                    tracks(&exec(ctx, None, &cmd).await?)
                }
                other => return Err(format!("Can't browse {other}")),
            })
        }
        "artist_info" => {
            let id = format!("artist_id:{}", n("artist_id").ok_or("artist_id is needed")?);
            let info = exec(ctx, None, &["artistinfo", &id]).await?;
            let top = exec(ctx, None, &["toptracks", &id]).await.unwrap_or(Value::Null);
            Ok(json!({"bio": info["bio"], "similar_in_library": info["similar"], "similar_elsewhere": info["related"].as_array().map(|r| r.iter().filter(|x| x["artist_id"].is_null()).take(10).collect::<Vec<_>>()),
                "top_tracks": top["items"].as_array().map(|items| items.iter().map(|i| json!({"rank": i["rank"], "title": i["title"], "track_id": i["track_id"], "explicit": i["explicit"], "in_library": !i["track_id"].is_null()})).collect::<Vec<_>>())}))
        }
        "listening_history" => {
            let lim = n("limit").unwrap_or(40).clamp(1, 200);
            let roots: Vec<String> = ctx.server.cfg.library.music_dirs.iter().map(|p| format!("{}/", p.display())).collect();
            let short = |p: String| roots.iter().find_map(|r| p.strip_prefix(r.as_str()).map(str::to_string)).unwrap_or(p);
            let rows = |order: &str| ctx.server.lib.db.read(|c| {
                let mut st = c.prepare(&format!("SELECT path, plays, last_played FROM stats WHERE plays > 0 ORDER BY {order} DESC LIMIT ?1"))?;
                st.query_map([lim], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?.collect::<Result<Vec<_>, _>>()
            }).unwrap_or_default();
            let fmt = |v: Vec<(String, i64, i64)>| v.into_iter().map(|(p, plays, at)| json!({"song": short(p), "plays": plays,
                "last_played": chrono::DateTime::from_timestamp(at, 0).map(|d| d.format("%Y-%m-%d %H:%M").to_string())})).collect::<Vec<_>>();
            Ok(json!({"recent": fmt(rows("last_played")), "most_played": fmt(rows("plays"))}))
        }
        "play" => {
            let pid = player_id(ctx, s("player").ok_or("Say which player")?).await?;
            let mode = match s("mode").unwrap_or("replace") { "next" => "insert", "add" => "add", _ => "load" };
            let best: Vec<String> = [("best_of_artist_id", "artist_id"), ("best_of_genre_id", "genre_id"), ("best_of_year", "year"), ("best_of_decade", "decade")]
                .iter().filter_map(|(arg, tag)| Some(format!("{tag}:{}", n(arg)?))).collect();
            if !best.is_empty() {
                if mode != "load" { return Err("A best-of mix replaces the queue: use mode replace".into()); }
                if let Some(sid) = ctx.session { super::mark_own_change(sid); }
                let command: Vec<&str> = ["bestof", "play"].into_iter().chain(best.iter().map(String::as_str)).collect();
                let r = exec(ctx, Some(&pid), &command).await?;
                return Ok(json!({"ok": true, "count": r["count"]}));
            }
            let filter = if let Some(ids) = args["track_ids"].as_array().filter(|a| !a.is_empty()) {
                format!("track_id:{}", ids.iter().filter_map(Value::as_i64).map(|i| i.to_string()).collect::<Vec<_>>().join(","))
            } else if let Some(a) = n("album_id") { format!("album_id:{a}") }
            else if let Some(a) = n("artist_id") { format!("artist_id:{a}") }
            else if let Some(g) = n("genre_id") { format!("genre_id:{g}") }
            else if let Some(y) = n("year") { format!("year:{y}") }
            else { return Err("Give track_ids, album_id, artist_id, genre_id or year".into()) };
            if let Some(sid) = ctx.session { super::mark_own_change(sid); }
            let r = exec(ctx, Some(&pid), &["playlistcontrol", &format!("cmd:{mode}"), &filter]).await?;
            Ok(json!({"ok": true, "message": r["message"], "count": r["count"]}))
        }
        "queue" => {
            let pid = player_id(ctx, s("player").ok_or("Say which player")?).await?;
            let st = exec(ctx, Some(&pid), &["status", "0", "200", "tags:altde"]).await?;
            Ok(json!({"mode": st["mode"], "current_index": st["playlist_cur_index"], "elapsed": st["time"], "length": st["playlist_tracks"],
                "songs": st["playlist_loop"].as_array().into_iter().flatten().map(|t| json!({"index": t["playlist index"], "id": t["id"], "title": t["title"], "artist": t["artist"], "album": t["album"], "seconds": t["duration"].as_f64().map(|d| d.round())})).collect::<Vec<_>>()}))
        }
        "control" => {
            let pid = player_id(ctx, s("player").ok_or("Say which player")?).await?;
            let v = n("value").map(|v| v.to_string());
            let need = || v.clone().ok_or("This action needs a value");
            let cmd: Vec<String> = match s("action").unwrap_or_default() {
                "pause" => vec!["pause".into(), "1".into()],
                "resume" => vec!["pause".into(), "0".into()],
                "stop" => vec!["stop".into()],
                "next" => vec!["playlist".into(), "index".into(), "+1".into()],
                "previous" => vec!["playlist".into(), "index".into(), "-1".into()],
                "volume" => vec!["mixer".into(), "volume".into(), need()?],
                "jump" => vec!["playlist".into(), "index".into(), need()?],
                "remove" => vec!["playlist".into(), "delete".into(), need()?],
                "clear" => vec!["playlist".into(), "clear".into()],
                "power_on" => vec!["power".into(), "1".into()],
                "power_off" => vec!["power".into(), "0".into()],
                other => return Err(format!("Unknown action {other}")),
            };
            let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
            if let Some(sid) = ctx.session { super::mark_own_change(sid); }
            exec(ctx, Some(&pid), &refs).await?;
            Ok(json!({"ok": true}))
        }
        "announce" => {
            let player = s("player").ok_or("Say which player")?;
            let pid = player_id(ctx, player).await?;
            let text = s("text").ok_or("Say something")?;
            super::announce(&ctx.server, &pid, ctx.session, text);
            Ok(json!({"ok": true}))
        }
        "start_session" => {
            let sid = ctx.session.ok_or("Sessions only work in a Trill conversation (the Ask panel). From outside, keep the queue going yourself.")?;
            let pid = player_id(ctx, s("player").ok_or("Say which player")?).await?;
            let kind = if s("kind") == Some("tour") { "tour" } else { "dj" };
            super::start_session(&ctx.server, sid, &pid, kind, s("brief").unwrap_or_default())?;
            Ok(json!({"ok": true, "message": format!("Trill will wake you on {} ({kind}).", s("player").unwrap_or_default())}))
        }
        "end_session" => {
            let sid = ctx.session.ok_or("Not in a Trill conversation")?;
            super::end_session(&ctx.server, sid, "ended by the assistant");
            Ok(json!({"ok": true}))
        }
        "lyrics_options" => {
            use futures_util::StreamExt;
            let one = n("track_id").and_then(|i| u32::try_from(i).ok());
            let ids: Vec<u32> = match (one, n("album_id")) {
                (Some(id), _) => vec![id],
                (None, Some(album)) => exec(ctx, None, &["titles", "0", "500", &format!("album_id:{album}"), "sort:tracknum"]).await?["titles_loop"]
                    .as_array().into_iter().flatten().filter_map(|t| t["id"].as_u64().or_else(|| t["id"].as_str()?.parse().ok())).filter_map(|i| u32::try_from(i).ok()).collect(),
                _ => return Err("Give a track_id or an album_id".into()),
            };
            let query = s("query").filter(|_| one.is_some());
            // A whole album lists fewer choices for each song.
            let most = if one.is_some() { 20 } else { 6 };
            let songs: Vec<Value> = futures_util::stream::iter(ids).map(|id| async move {
                match ctx.server.lib.lyrics_options(id, query).await {
                    Ok(found) => lyrics_summary(&found, most),
                    Err(e) => json!({"track_id": id, "error": e}),
                }
            }).buffered(2).collect().await;
            Ok(json!({"songs": songs}))
        }
        "set_lyrics" => {
            let id = n("track_id").and_then(|i| u32::try_from(i).ok()).ok_or("track_id is needed")?;
            let choice = s("choice").ok_or("Give a choice's id from lyrics_options, or \"none\"")?.to_string();
            let lib = ctx.server.lib.clone();
            tokio::task::spawn_blocking(move || {
                lib.choose_lyrics(id, (choice != "none").then_some(choice.as_str()))?;
                Ok(json!({"ok": true, "explicit": lib.track(id).map(|t| t.explicit())}))
            }).await.map_err(|e| e.to_string())?
        }
        "list_folder" => {
            let (server, args) = (ctx.server.clone(), args.clone());
            tokio::task::spawn_blocking(move || super::files::list_folder(&server, &args)).await.map_err(|e| e.to_string())?
        }
        "remove_files" | "restore_files" | "rename_file" => {
            let (server, args, name) = (ctx.server.clone(), args.clone(), name.to_string());
            tokio::task::spawn_blocking(move || match name.as_str() {
                "remove_files" => super::files::remove_files(&server, &args),
                "restore_files" => super::files::restore_files(&server, &args),
                _ => super::files::rename_file(&server, &args),
            }).await.map_err(|e| e.to_string())?
        }
        "medic" => {
            let (report, running) = crate::medic::report();
            Ok(json!({"running": running, "report": report}))
        }
        "lms_command" => {
            let cmd: Vec<String> = args["command"].as_array().ok_or("command is a list of strings")?
                .iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect();
            let pid = match s("player") { Some(p) => Some(player_id(ctx, p).await?), None => None };
            if let Some(sid) = ctx.session { super::mark_own_change(sid); }
            crate::commands::execute(&ctx.server, &ctx.caller, pid.as_deref(), &cmd).await
        }
        "trill_api" => {
            let path = s("path").ok_or("path is needed")?;
            if !path.starts_with("/api/") { return Err("path must start with /api/".into()); }
            let method = reqwest::Method::from_bytes(s("method").unwrap_or("GET").as_bytes()).map_err(|e| e.to_string())?;
            if !music_route(method.as_str(), path) {
                return Err("trill_api only manages music: what's playing, playlists, metadata, artwork, genres, Medic, scans, intake and plugin actions. People, players, security and settings are for the owner in Settings.".into());
            }
            let port = ctx.server.cfg.network.http_port;
            let mut req = super::client().request(method, format!("http://127.0.0.1:{port}{path}")).bearer_auth(&ctx.token);
            if !args["body"].is_null() {
                req = req.header("content-type", "application/json").body(serde_json::to_vec(&args["body"]).map_err(|e| e.to_string())?);
            }
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let bytes = crate::outbound::bounded(resp, 16 << 20).await?;
            let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes[..bytes.len().min(4000)])));
            if status >= 400 { return Err(format!("HTTP {status}: {body}")); }
            Ok(body)
        }
        other => Err(format!("No tool called {other}")),
    }
}
