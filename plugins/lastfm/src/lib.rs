#![allow(dead_code)]
//! Last.fm for Trill: an artist's best-known songs, ranked by how many people
//! have ever listened to them, so the list moves slowly and old favourites
//! keep their place. Needs an API key.

use serde_json::{Value, json};

const SERVICE: &str = "Last.fm";
const MONTH: u32 = 30 * 86400;

fn lastfm(input: &Value, query: &str) -> Result<Option<Value>, String> {
    let key = setting(input, "key");
    if key.is_empty() {
        return Err("Last.fm needs an API key".into());
    }
    let v = get_json(&format!("https://ws.audioscrobbler.com/2.0/?{query}&api_key={}&format=json", enc(&key)), MONTH)?;
    // Errors come back as {"error": 6, "message": "The artist you supplied could not be found"}.
    if let Some(e) = v.as_ref().and_then(|v| v.get("error")) {
        return if e.as_i64() == Some(6) { Ok(None) } else { Err(format!("Last.fm: {}", v.as_ref().and_then(|v| v["message"].as_str()).unwrap_or("error"))) };
    }
    Ok(v)
}

fn count(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// The artist's songs by all-time listeners, the first name (or other name)
/// Last.fm knows them by.
fn best_tracks(input: &Value) -> Result<Value, String> {
    let name = input_text(input, "artist");
    let aliases: Vec<String> = input["aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    for q in std::iter::once(&name).chain(&aliases).filter(|q| !q.is_empty()) {
        let Some(v) = lastfm(input, &format!("method=artist.gettoptracks&artist={}&autocorrect=1&limit=50", enc(q)))? else { continue };
        let mut tracks: Vec<(u64, u64, String)> = v["toptracks"]["track"].as_array().into_iter().flatten()
            .filter_map(|t| Some((count(&t["listeners"]), count(&t["playcount"]), t["name"].as_str()?.to_string()))).collect();
        if tracks.is_empty() {
            continue;
        }
        tracks.sort_by(|a, b| b.0.cmp(&a.0));
        return Ok(json!({"tracks": tracks.into_iter().map(|(listeners, plays, title)| json!({"title": title, "plays": plays, "listeners": listeners})).collect::<Vec<_>>()}));
    }
    Ok(Value::Null)
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "best_tracks" => best_tracks(&input),
        _ => Err("Unknown Last.fm operation".into()),
    }
}

include!("../../common/guest.rs");
