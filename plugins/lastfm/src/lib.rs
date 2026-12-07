//! Last.fm for Trill: top tracks, similar artists, biographies and genres.
//! Needs an API key (free from last.fm/api), set in the plugin's settings.

use serde_json::{Value, json};

const SERVICE: &str = "Last.fm";

/// Tags that say how people feel about music, not what it is.
const NOT_GENRES: &[&str] = &[
    "seen live", "favorites", "favourites", "favorite", "favourite", "albums i own", "love", "loved", "awesome",
    "beautiful", "best", "cool", "my music", "spotify", "vinyl", "cd", "owned", "to listen", "check out", "amazing",
    "good", "great", "fun", "sexy", "chill", "mellow", "classic", "under 2000 listeners", "all", "music",
];

fn call(input: &Value, method: &str, params: &[(&str, &str)]) -> Result<Option<Value>, String> {
    let key = setting(input, "api_key");
    if key.is_empty() {
        return Err("Last.fm needs an API key: add one in its settings".into());
    }
    let mut url = format!("https://ws.audioscrobbler.com/2.0/?method={method}&api_key={}&format=json&autocorrect=1", enc(&key));
    for (k, v) in params {
        url.push_str(&format!("&{k}={}", enc(v)));
    }
    // Last.fm answers 403 both for a wrong key and for one that now needs Pro.
    let found = get_json(&url, 300).map_err(|e| if e.ends_with("403") { "Last.fm refused the API key (it now needs the key's owner to have Last.fm Pro, or the key is wrong)".to_string() } else { e })?;
    if let Some(v) = &found
        && let Some(code) = v["error"].as_i64()
    {
        // 6: no such artist or album. Anything else is a problem worth saying.
        return match code {
            6 => Ok(None),
            33 => Err("Last.fm refuses this key: it now needs the key owner to have Last.fm Pro".into()),
            10 | 26 => Err("Last.fm doesn't accept this API key".into()),
            _ => Err(format!("Last.fm: {}", v["message"].as_str().unwrap_or("error"))),
        };
    }
    Ok(found)
}

fn top_tracks(input: &Value) -> Result<Value, String> {
    let artist = input_text(input, "artist");
    let Some(v) = call(input, "artist.gettoptracks", &[("artist", &artist), ("limit", "40")])? else { return Ok(Value::Null) };
    let tracks: Vec<Value> = v["toptracks"]["track"].as_array().into_iter().flatten().filter_map(|t| {
        Some(json!({"title": t["name"].as_str()?, "plays": t["playcount"].as_str().and_then(|p| p.parse::<u64>().ok())}))
    }).collect();
    Ok(if tracks.is_empty() { Value::Null } else { json!({"tracks": tracks}) })
}

fn related(input: &Value) -> Result<Value, String> {
    let artist = input_text(input, "artist");
    let Some(v) = call(input, "artist.getsimilar", &[("artist", &artist), ("limit", "25")])? else { return Ok(Value::Null) };
    let names: Vec<&str> = v["similarartists"]["artist"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    Ok(if names.is_empty() { Value::Null } else { json!({"artists": names}) })
}

fn bio(input: &Value) -> Result<Value, String> {
    if input["author"] == true {
        return Ok(Value::Null);
    }
    let artist = input_text(input, "artist");
    let Some(v) = call(input, "artist.getinfo", &[("artist", &artist)])? else { return Ok(Value::Null) };
    let a = &v["artist"];
    // Summaries end "<a href=...>Read more on Last.fm</a>".
    let text = a["bio"]["summary"].as_str().map(|s| strip_tags(s.split("<a href").next().unwrap_or(s))).unwrap_or_default();
    if text.len() < 20 {
        return Ok(Value::Null);
    }
    Ok(json!({"text": text, "url": a["url"].as_str()}))
}

fn tags(v: &Value, list: &str, exclude: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in v[list]["tag"].as_array().into_iter().flatten() {
        let (Some(name), count) = (t["name"].as_str(), t["count"].as_u64().unwrap_or(0)) else { continue };
        let lower = name.trim().to_lowercase();
        if count < 20 || lower.len() < 2 || NOT_GENRES.contains(&lower.as_str()) || exclude.iter().any(|x| fold(x) == fold(&lower))
            || lower.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        out.push(name.trim().to_string());
        if out.len() == 5 {
            break;
        }
    }
    out
}

fn genres(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    let exclude = vec![artist.clone(), album.clone()];
    let mut found = Vec::new();
    if !album.is_empty() && !artist.is_empty() && fold(&artist) != "various artists"
        && let Some(v) = call(input, "album.gettoptags", &[("artist", &artist), ("album", &album)])? {
        found = tags(&v, "toptags", &exclude);
    }
    if found.is_empty() && input["album_only"] != true && !artist.is_empty() && fold(&artist) != "various artists"
        && let Some(v) = call(input, "artist.gettoptags", &[("artist", &artist)])? {
        found = tags(&v, "toptags", &exclude);
    }
    Ok(if found.is_empty() { Value::Null } else { json!({"genres": found}) })
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "top_tracks" => top_tracks(&input),
        "related_artists" => related(&input),
        "artist_bio" => bio(&input),
        "genres" => genres(&input),
        _ => Err("Unknown Last.fm operation".into()),
    }
}

include!("../../common/guest.rs");
