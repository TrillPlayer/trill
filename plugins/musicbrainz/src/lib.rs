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

const DAY: u32 = 86400;

/// MusicBrainz's list of genres: tags that aren't on it ("seen live",
/// "british") are left out.
fn genre_list() -> Result<std::collections::HashSet<String>, String> {
    let text = get_text("https://musicbrainz.org/ws/2/genre/all?fmt=txt", DAY)?.unwrap_or_default();
    Ok(text.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect())
}

/// Genres from the tags on some release groups, most-voted first.
fn tag_genres<'a>(found: impl IntoIterator<Item = &'a Value>, known: &std::collections::HashSet<String>) -> Vec<String> {
    let mut votes: Vec<(String, u64)> = Vec::new();
    for g in found {
        for t in g["tags"].as_array().into_iter().flatten() {
            let Some(name) = t["name"].as_str().map(str::to_lowercase) else { continue };
            if !known.contains(&name) {
                continue;
            }
            let n = t["count"].as_u64().unwrap_or(1).max(1);
            match votes.iter_mut().find(|(v, _)| *v == name) {
                Some(v) => v.1 += n,
                None => votes.push((name, n)),
            }
        }
    }
    votes.sort_by(|a, b| b.1.cmp(&a.1));
    votes.into_iter().take(5).map(|(n, _)| n).collect()
}

/// Every release group credited to `artist` (up to 100), in one request that
/// later albums by the same artist share.
fn artist_groups(artist: &str) -> Result<Vec<Value>, String> {
    let q = format!("artist:\"{}\"", quote(artist));
    let url = format!("https://musicbrainz.org/ws/2/release-group/?query={}&fmt=json&limit=100", enc(&q));
    let want = fold(artist);
    Ok(get_json(&url, DAY)?.and_then(|v| v["release-groups"].as_array().cloned()).unwrap_or_default()
        .into_iter().filter(|g| fold(credit(g)) == want).collect())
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
            let titled = |g: &&Value| g["title"].as_str().map(fold).as_deref() == Some(want.as_str());
            let known = genre_list()?;
            // Search results carry each release group's tags, so one search
            // for the artist answers for all their albums.
            let mine = if various { Vec::new() } else { artist_groups(&artist)? };
            let mut group = mine.iter().find(titled).cloned();
            if group.is_none() {
                group = groups(&album, &artist, "", 5)?.into_iter().find(|g| g["score"].as_i64().unwrap_or(0) >= 90 && titled(&g));
            }
            let Some(group) = group else { return Ok(Value::Null) };
            let id = group["id"].as_str().unwrap_or_default().to_string();
            let mut genres = tag_genres([&group], &known);
            // A little-known album has no votes of its own: the artist's
            // other records stand in.
            if genres.is_empty() && !various && input["album_only"] != true {
                genres = tag_genres(&mine, &known);
                if genres.is_empty()
                    && let Some(artist_id) = group["artist-credit"].as_array().and_then(|a| a.first()).and_then(|a| a["artist"]["id"].as_str())
                {
                    genres = get_json(&format!("https://musicbrainz.org/ws/2/artist/{artist_id}?inc=genres&fmt=json"), DAY)?.map(|v| genre_names(&v)).unwrap_or_default();
                }
            }
            Ok(if genres.is_empty() { Value::Null } else { json!({"genres": genres, "musicbrainz_id": id}) })
        }
        _ => Err("Unknown MusicBrainz operation".into()),
    }
}

include!("../../common/guest.rs");
