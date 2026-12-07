//! MusicBrainz for Trill: covers from the Cover Art Archive and genres
//! (MusicBrainz's community-curated genre list).

use serde_json::{Value, json};

const SERVICE: &str = "MusicBrainz";

fn quote(s: &str) -> String {
    s.replace(['"', '\\'], "")
}

fn groups(title: &str, artist: &str, free: &str, limit: u32) -> Result<Vec<Value>, String> {
    let q = if !free.is_empty() {
        quote(free)
    } else if artist.is_empty() || fold(artist) == "various artists" {
        format!("releasegroup:\"{}\"", quote(title))
    } else {
        format!("releasegroup:\"{}\" AND artist:\"{}\"", quote(title), quote(artist))
    };
    let url = format!("https://musicbrainz.org/ws/2/release-group/?query={}&fmt=json&limit={limit}", enc(&q));
    Ok(get_json(&url, 300)?.and_then(|v| v["release-groups"].as_array().cloned()).unwrap_or_default())
}

fn credit(g: &Value) -> &str {
    g["artist-credit"].as_array().and_then(|a| a.first()).and_then(|a| a["name"].as_str()).unwrap_or_default()
}

/// Genre names, most-voted first.
fn genre_names(v: &Value) -> Vec<String> {
    let mut list: Vec<(u64, String)> = v["genres"].as_array().into_iter().flatten()
        .filter_map(|g| Some((g["count"].as_u64().unwrap_or(0), g["name"].as_str()?.to_string()))).collect();
    list.sort_by(|a, b| b.0.cmp(&a.0));
    list.into_iter().take(5).map(|(_, n)| n).collect()
}

fn run(input: Value) -> Result<Value, String> {
    let (title, artist) = (input_text(&input, "title"), input_text(&input, "artist"));
    match input["operation"].as_str().unwrap_or_default() {
        "artwork" => {
            if input["book"] == true {
                return Ok(Value::Null);
            }
            let options: Vec<Value> = groups(&title, &artist, &input_text(&input, "query"), 6)?.iter().filter_map(|g| {
                let id = g["id"].as_str()?;
                Some(json!({
                    "title": g["title"].as_str().unwrap_or_default(),
                    "artist": credit(g),
                    "year": g["first-release-date"].as_str().map(|d| d.chars().take(4).collect::<String>()),
                    "score": g["score"].as_i64(),
                    "thumb": format!("https://coverartarchive.org/release-group/{id}/front-250"),
                    "url": format!("https://coverartarchive.org/release-group/{id}/front-1200"),
                }))
            }).collect();
            Ok(if options.is_empty() { Value::Null } else { json!({"options": options}) })
        }
        "genres" => {
            let album = input_text(&input, "album");
            if album.is_empty() {
                return Ok(Value::Null);
            }
            let various = artist.is_empty() || fold(&artist) == "various artists";
            let want = fold(&album);
            let found = groups(&album, &artist, "", 5)?;
            let Some(group) = found.iter().find(|g| g["score"].as_i64().unwrap_or(0) >= 90 && g["title"].as_str().map(fold).as_deref() == Some(want.as_str())) else {
                return Ok(Value::Null);
            };
            let id = group["id"].as_str().unwrap_or_default();
            let mut genres = get_json(&format!("https://musicbrainz.org/ws/2/release-group/{id}?inc=genres&fmt=json"), 300)?.map(|v| genre_names(&v)).unwrap_or_default();
            // A little-known album has no votes of its own: the artist's genres stand in.
            if genres.is_empty() && !various && input["album_only"] != true
                && let Some(artist_id) = group["artist-credit"].as_array().and_then(|a| a.first()).and_then(|a| a["artist"]["id"].as_str())
            {
                genres = get_json(&format!("https://musicbrainz.org/ws/2/artist/{artist_id}?inc=genres&fmt=json"), 300)?.map(|v| genre_names(&v)).unwrap_or_default();
            }
            Ok(if genres.is_empty() { Value::Null } else { json!({"genres": genres, "musicbrainz_id": id}) })
        }
        _ => Err("Unknown MusicBrainz operation".into()),
    }
}

include!("../../common/guest.rs");
