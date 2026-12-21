//! Deezer for Trill: top tracks, related artists, discographies, album genres
//! and how popular each song on an album is. No key needed.

use serde_json::{Value, json};

const SERVICE: &str = "Deezer";

fn deezer(url: &str) -> Result<Option<Value>, String> {
    let v = get_json(url, 300)?;
    // Deezer answers 200 with {"error": …} for missing records and limits.
    if let Some(e) = v.as_ref().and_then(|v| v.get("error")) {
        return if e["code"].as_i64() == Some(800) { Ok(None) } else { Err(format!("Deezer: {}", e["message"].as_str().unwrap_or("error"))) };
    }
    Ok(v)
}

/// Deezer's id for an artist. Of the results named like the artist (or one
/// of the `aliases` Trill sends), the one with the most fans: Deezer can hold
/// a tiny namesake ("Korn", 108 fans) beside the band itself ("KoЯn").
/// Else the most popular result.
fn artist_id(input: &Value) -> Result<Option<i64>, String> {
    let name = input_text(input, "artist");
    let aliases: Vec<String> = input["aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    let wanted: Vec<String> = std::iter::once(&name).chain(&aliases).map(|n| loose(n)).filter(|n| !n.is_empty()).collect();
    let mut first = None;
    // Search by the artist's name, then by each other name until one is found.
    for q in std::iter::once(&name).chain(&aliases) {
        let Some(found) = deezer(&format!("https://api.deezer.com/search/artist?q={}&limit=10", enc(q)))? else { continue };
        let hits = found["data"].as_array().cloned().unwrap_or_default();
        // Without an exact name, fall back to the top hit only when one name
        // contains the other ("Notorious B.I.G." for "The Notorious B.I.G."),
        // never to an unrelated artist: "Edvard Grieg" finds Schubert first.
        first = first.or_else(|| hits.first().filter(|a| a["name"].as_str().map(loose)
            .is_some_and(|n| !n.is_empty() && wanted.iter().any(|w| w.contains(&n) || n.contains(w.as_str())))).and_then(|a| a["id"].as_i64()));
        let best = hits.iter()
            .filter(|a| a["name"].as_str().is_some_and(|n| wanted.contains(&loose(n))))
            .max_by_key(|a| a["nb_fan"].as_u64().unwrap_or(0))
            .and_then(|a| a["id"].as_i64());
        if best.is_some() {
            return Ok(best);
        }
    }
    // Deezer files some composers under the surname alone ("Grieg" for
    // "Edvard Grieg", whose full name finds Schubert first): search by it and
    // take only a hit named exactly that, or exactly one of the names.
    let surname = name.split_whitespace().last().map(loose).unwrap_or_default();
    if surname.chars().count() >= 4 && !wanted.contains(&surname) {
        if let Some(found) = deezer(&format!("https://api.deezer.com/search/artist?q={}&limit=10", enc(&surname)))? {
            let best = found["data"].as_array().into_iter().flatten()
                .filter(|a| a["name"].as_str().map(loose).is_some_and(|n| n == surname || wanted.contains(&n)))
                .max_by_key(|a| a["nb_fan"].as_u64().unwrap_or(0))
                .and_then(|a| a["id"].as_i64());
            if best.is_some() {
                return Ok(best);
            }
        }
    }
    Ok(first)
}

/// A name folded for comparison. In a Latin name, Cyrillic letters used for
/// their looks count as the letter they stand for ("KoЯn" is "Korn").
fn loose(name: &str) -> String {
    let latin = name.chars().any(|c| c.is_ascii_alphabetic());
    let name: String = name.chars().map(|c| match c {
        'Я' | 'я' if latin => 'r',
        'И' | 'и' if latin => 'n',
        c => c,
    }).collect();
    fold(&name)
}

fn top_tracks(input: &Value) -> Result<Value, String> {
    let Some(id) = artist_id(input)? else { return Ok(Value::Null) };
    let Some(top) = deezer(&format!("https://api.deezer.com/artist/{id}/top?limit=40"))? else { return Ok(Value::Null) };
    let tracks: Vec<Value> = top["data"].as_array().into_iter().flatten().filter_map(|t| {
        Some(json!({"title": t["title"].as_str()?, "plays": t["rank"].as_u64(), "album": t["album"]["title"].as_str(), "explicit": t["explicit_lyrics"].as_bool()}))
    }).collect();
    Ok(if tracks.is_empty() { Value::Null } else { json!({"tracks": tracks}) })
}

fn related(input: &Value) -> Result<Value, String> {
    let Some(id) = artist_id(input)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/artist/{id}/related?limit=25"))? else { return Ok(Value::Null) };
    let names: Vec<&str> = v["data"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    Ok(if names.is_empty() { Value::Null } else { json!({"artists": names}) })
}

/// Deezer's id for an album by an artist (any artist for "Various Artists").
fn album_id(artist: &str, album: &str) -> Result<Option<i64>, String> {
    let various = artist.is_empty() || fold(artist) == "various artists";
    let q = if various { format!("album:\"{album}\"") } else { format!("artist:\"{artist}\" album:\"{album}\"") };
    let Some(found) = deezer(&format!("https://api.deezer.com/search/album?q={}&limit=10", enc(&q)))? else { return Ok(None) };
    let want = fold(album);
    Ok(found["data"].as_array().into_iter().flatten()
        .find(|a| a["title"].as_str().map(fold).as_deref() == Some(want.as_str())
            && (various || a["artist"]["name"].as_str().map(fold) == Some(fold(artist))))
        .and_then(|a| a["id"].as_i64()))
}

fn genres(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let Some(id) = album_id(&artist, &album)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/album/{id}"))? else { return Ok(Value::Null) };
    let names: Vec<&str> = v["genres"]["data"].as_array().into_iter().flatten().filter_map(|g| g["name"].as_str()).collect();
    Ok(if names.is_empty() { Value::Null } else { json!({"genres": names}) })
}

/// How popular each song on an album is: Deezer's rank for every track.
fn album_popularity(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let Some(id) = album_id(&artist, &album)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/album/{id}/tracks?limit=200"))? else { return Ok(Value::Null) };
    let tracks: Vec<Value> = v["data"].as_array().into_iter().flatten().filter_map(|t| {
        Some(json!({"title": t["title"].as_str()?, "plays": t["rank"].as_u64()?, "disc": t["disk_number"].as_u64(), "track": t["track_position"].as_u64()}))
    }).collect();
    Ok(if tracks.is_empty() { Value::Null } else { json!({"tracks": tracks}) })
}

/// Artists whose names match a search, most popular first.
fn artist_search(input: &Value) -> Result<Value, String> {
    let q = input_text(input, "query");
    if q.trim().is_empty() {
        return Ok(Value::Null);
    }
    let Some(found) = deezer(&format!("https://api.deezer.com/search/artist?q={}&limit=12", enc(&q)))? else { return Ok(Value::Null) };
    let artists: Vec<Value> = found["data"].as_array().into_iter().flatten().filter_map(|a| {
        Some(json!({"name": a["name"].as_str()?, "image": a["picture_medium"].as_str(), "fans": a["nb_fan"].as_u64(), "url": a["link"].as_str()}))
    }).collect();
    Ok(if artists.is_empty() { Value::Null } else { json!({"artists": artists}) })
}

/// An artist's releases, newest first: albums, EPs, singles, compilations.
fn artist_albums(input: &Value) -> Result<Value, String> {
    let Some(id) = artist_id(input)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/artist/{id}/albums?limit=150"))? else { return Ok(Value::Null) };
    let albums: Vec<Value> = v["data"].as_array().into_iter().flatten().filter_map(|a| {
        Some(json!({
            "title": a["title"].as_str()?,
            "released": a["release_date"].as_str(),
            "type": match a["record_type"].as_str().unwrap_or("album") { "compile" => "compilation", t => t },
            "cover": a["cover_big"].as_str().or(a["cover_medium"].as_str()),
            "fans": a["fans"].as_u64(),
            "explicit": a["explicit_lyrics"].as_bool(),
            "url": a["link"].as_str(),
        }))
    }).collect();
    Ok(if albums.is_empty() { Value::Null } else { json!({"albums": albums}) })
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "top_tracks" => top_tracks(&input),
        "related_artists" => related(&input),
        "genres" => genres(&input),
        "album_popularity" => album_popularity(&input),
        "artist_albums" => artist_albums(&input),
        "artist_search" => artist_search(&input),
        _ => Err("Unknown Deezer operation".into()),
    }
}

include!("../../common/guest.rs");
