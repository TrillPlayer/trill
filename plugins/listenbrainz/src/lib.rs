#![allow(dead_code)]
//! ListenBrainz for Trill: an artist's best-known songs, ranked by how often
//! ListenBrainz's listeners have ever played them, so the list moves slowly
//! and old favourites keep their place. Needs a (free) user token, which
//! Trill sends as the Authorization header.

use serde_json::{Value, json};

const SERVICE: &str = "ListenBrainz";
const MONTH: u32 = 30 * 86400;

/// The artist's MusicBrainz id: an artist of exactly that name, the best
/// scored first.
fn artist_mbid(name: &str) -> Result<Option<String>, String> {
    let query = format!("artist:\"{}\"", name.replace('"', ""));
    let Some(v) = get_json(&format!("https://musicbrainz.org/ws/2/artist?query={}&limit=10&fmt=json", enc(&query)), MONTH)? else { return Ok(None) };
    let want = fold(name);
    Ok(v["artists"].as_array().into_iter().flatten()
        .filter(|a| a["name"].as_str().map(fold).as_deref() == Some(want.as_str())
            || a["aliases"].as_array().into_iter().flatten().any(|x| x["name"].as_str().map(fold).as_deref() == Some(want.as_str())))
        .max_by_key(|a| a["score"].as_u64().unwrap_or(0))
        .and_then(|a| a["id"].as_str().map(str::to_string)))
}

fn best_tracks(input: &Value) -> Result<Value, String> {
    if setting(input, "token").is_empty() {
        return Err("ListenBrainz needs a user token".into());
    }
    let name = input_text(input, "artist");
    let aliases: Vec<String> = input["aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    for q in std::iter::once(&name).chain(&aliases).filter(|q| !q.is_empty()).take(2) {
        let Some(id) = artist_mbid(q)? else { continue };
        let Some(v) = get_json(&format!("https://api.listenbrainz.org/1/popularity/top-recordings-for-artist/{id}"), MONTH)? else { continue };
        // One line per song: the same recording turns up on several releases.
        let mut seen = std::collections::HashSet::new();
        let mut tracks: Vec<(u64, u64, String, String)> = v.as_array().into_iter().flatten().filter_map(|r| Some((
            r["total_listen_count"].as_u64().unwrap_or(0),
            r["total_user_count"].as_u64().unwrap_or(0),
            r["recording_name"].as_str()?.to_string(),
            r["release_name"].as_str().unwrap_or_default().to_string(),
        ))).collect();
        tracks.sort_by(|a, b| b.0.cmp(&a.0));
        tracks.retain(|t| seen.insert(fold(&t.2)));
        if tracks.is_empty() {
            continue;
        }
        return Ok(json!({"tracks": tracks.into_iter().take(50).map(|(plays, listeners, title, album)| json!({"title": title, "plays": plays, "listeners": listeners, "album": album})).collect::<Vec<_>>()}));
    }
    Ok(Value::Null)
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "best_tracks" => best_tracks(&input),
        _ => Err("Unknown ListenBrainz operation".into()),
    }
}

include!("../../common/guest.rs");
