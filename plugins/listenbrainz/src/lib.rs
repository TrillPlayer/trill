#![allow(dead_code)]
//! ListenBrainz for Trill: an artist's best-known songs, ranked by how often
//! ListenBrainz's listeners have ever played them, so the list moves slowly
//! and old favourites keep their place. Needs a (free) user token, which
//! Trill sends as the Authorization header.

use serde_json::{Value, json};

const SERVICE: &str = "ListenBrainz";
const MONTH: u32 = 30 * 86400;

/// The artist's MusicBrainz id, from one of their songs in the library:
/// ListenBrainz's own lookup, which doesn't lean on MusicBrainz's search.
fn artist_by_song(name: &str, aliases: &[String], title: &str) -> Option<String> {
    let url = format!("https://api.listenbrainz.org/1/metadata/lookup/?artist_name={}&recording_name={}", enc(name), enc(title));
    let v = get_json(&url, MONTH).ok()??;
    // A lookup finds the nearest song: only trust it when it's by them alone,
    // or by them and their band ("Prince & The Revolution": Prince).
    let credit = v["artist_credit_name"].as_str().map(fold)?;
    let ids = v["artist_mbids"].as_array()?;
    let with_band = [" and the ", " and his ", " and her "].iter().any(|w| credit.contains(w));
    let theirs = credit == fold(name) || aliases.iter().any(|a| credit == fold(a));
    (theirs && (ids.len() == 1 || with_band && ids.len() == 2)).then(|| ids[0].as_str().map(str::to_string)).flatten()
}

/// The artist's MusicBrainz id by name: an artist of exactly that name, the
/// best scored first.
fn artist_mbid(name: &str) -> Result<Option<String>, String> {
    let query = format!("artist:\"{}\"", name.replace('"', ""));
    let Some(v) = get_json(&format!("https://musicbrainz.org/ws/2/artist?query={}&limit=10&fmt=json", enc(&query)), MONTH)
        .map_err(|e| e.replacen(SERVICE, "MusicBrainz", 1))? else { return Ok(None) };
    let want = fold(name);
    Ok(v["artists"].as_array().into_iter().flatten()
        .filter(|a| a["name"].as_str().map(fold).as_deref() == Some(want.as_str())
            || a["aliases"].as_array().into_iter().flatten().any(|x| x["name"].as_str().map(fold).as_deref() == Some(want.as_str())))
        .max_by_key(|a| a["score"].as_u64().unwrap_or(0))
        .and_then(|a| a["id"].as_str().map(str::to_string)))
}

/// One line of an artist's chart. Only these fields are read: the list of a
/// famous artist is too long to read whole.
#[derive(serde::Deserialize)]
struct Recording {
    total_listen_count: Option<u64>,
    total_user_count: Option<u64>,
    recording_name: Option<String>,
    release_name: Option<String>,
}

fn recordings(mbid: &str) -> Result<Option<Vec<Recording>>, String> {
    let Some(text) = get_text(&format!("https://api.listenbrainz.org/1/popularity/top-recordings-for-artist/{mbid}"), MONTH)? else { return Ok(None) };
    serde_json::from_str(&text).map(Some).map_err(|_| "Invalid ListenBrainz response".into())
}

fn best_tracks(input: &Value) -> Result<Value, String> {
    if setting(input, "token").is_empty() {
        return Err("ListenBrainz needs a user token".into());
    }
    let name = input_text(input, "artist");
    let aliases: Vec<String> = input["aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    let titles: Vec<String> = input["titles"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    // A call may make four requests: two to find them, one for the chart,
    // one to spare.
    let by_song = titles.iter().take(2).find_map(|t| artist_by_song(&name, &aliases, t));
    let names: Vec<&String> = if by_song.is_some() { vec![&name] } else { std::iter::once(&name).chain(&aliases).filter(|q| !q.is_empty()).take(2).collect() };
    let mut found = by_song.clone();
    for q in names {
        let id = match found.take() {
            Some(id) => id,
            None => match artist_mbid(q)? { Some(id) => id, None => continue },
        };
        let Some(list) = recordings(&id)? else { continue };
        // One line per song: the same recording turns up on several releases.
        let mut seen = std::collections::HashSet::new();
        let mut tracks: Vec<(u64, u64, String, String)> = list.into_iter().filter_map(|r| Some((
            r.total_listen_count.unwrap_or(0), r.total_user_count.unwrap_or(0), r.recording_name?, r.release_name.unwrap_or_default(),
        ))).collect();
        tracks.sort_by(|a, b| b.0.cmp(&a.0));
        // Only as far as it's needed: a famous artist has tens of thousands.
        let tracks: Vec<_> = tracks.into_iter().filter(|t| seen.insert(fold(&t.2))).take(50).collect();
        if tracks.is_empty() {
            continue;
        }
        return Ok(json!({"tracks": tracks.into_iter().map(|(plays, listeners, title, album)| json!({"title": title, "plays": plays, "listeners": listeners, "album": album})).collect::<Vec<_>>()}));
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
