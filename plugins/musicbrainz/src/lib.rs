//! MusicBrainz for Trill: covers from the Cover Art Archive and genres
//! (MusicBrainz's community-curated genre list), and albums' release facts and credits.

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

/// A relationship as a credit's role: "Producer", "Guitar", "Mixed By".
fn role(rel: &Value) -> Option<String> {
    let attrs: Vec<&str> = rel["attributes"].as_array().into_iter().flatten().filter_map(|a| a.as_str())
        .filter(|a| !matches!(*a, "additional" | "guest" | "solo" | "co" | "assistant" | "executive")).collect();
    let cap = |s: &str| { let mut c = s.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default() };
    Some(match rel["type"].as_str()? {
        "producer" => "Producer".into(),
        "engineer" => "Engineer".into(),
        "mix" => "Mixed By".into(),
        "mastering" => "Mastered By".into(),
        "recording" => "Recorded By".into(),
        "programming" => "Programmed By".into(),
        "arranger" | "instrument arranger" | "vocal arranger" => "Arranged By".into(),
        "vocal" if attrs.is_empty() => "Vocals".into(),
        "vocal" => attrs.iter().map(|a| cap(a)).collect::<Vec<_>>().join(", "),
        "instrument" if !attrs.is_empty() => attrs.iter().map(|a| cap(a)).collect::<Vec<_>>().join(", "),
        "performer" => "Performer".into(),
        "conductor" => "Conductor".into(),
        "orchestra" => "Orchestra".into(),
        _ => return None,
    })
}

/// Facts and credits for an album: its release group's first date, and the
/// label, format and people on its earliest official release.
fn album_details(artist: &str, album: &str) -> Result<Value, String> {
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let various = artist.is_empty() || fold(artist) == "various artists";
    let want = fold(album);
    let Some(group) = groups(album, artist, "", 5)?.into_iter().find(|g| g["score"].as_i64().unwrap_or(0) >= 90
        && g["title"].as_str().map(fold).as_deref() == Some(want.as_str()) && (various || fold(credit(g)) == fold(artist))) else { return Ok(Value::Null) };
    let gid = group["id"].as_str().unwrap_or_default();
    let releases = get_json(&format!("https://musicbrainz.org/ws/2/release?release-group={gid}&status=official&inc=labels+media&fmt=json&limit=50"), DAY)?
        .and_then(|v| v["releases"].as_array().cloned()).unwrap_or_default();
    // The earliest dated release is the original.
    let Some(first) = releases.iter().filter(|r| r["date"].as_str().is_some_and(|d| !d.is_empty())).min_by_key(|r| r["date"].as_str().unwrap_or_default().to_string())
        .or(releases.first()) else { return Ok(Value::Null) };
    let rid = first["id"].as_str().unwrap_or_default();
    let full = get_json(&format!("https://musicbrainz.org/ws/2/release/{rid}?inc=artist-rels+recordings+recording-level-rels+labels&fmt=json"), DAY)?.unwrap_or_else(|| first.clone());
    let mut roles: Vec<(String, Vec<String>)> = Vec::new();
    let tracks = full["media"].as_array().into_iter().flatten().flat_map(|m| m["tracks"].as_array().into_iter().flatten())
        .flat_map(|t| t["recording"]["relations"].as_array().into_iter().flatten());
    for rel in full["relations"].as_array().into_iter().flatten().chain(tracks) {
        let (Some(role), Some(name)) = (role(rel), rel["artist"]["name"].as_str()) else { continue };
        let name = rel["target-credit"].as_str().filter(|s| !s.is_empty()).unwrap_or(name).to_string();
        match roles.iter_mut().find(|(r, _)| *r == role) {
            Some((_, names)) if !names.contains(&name) => names.push(name),
            Some(_) => {}
            None => roles.push((role, vec![name])),
        }
    }
    let label = full["label-info"].as_array().and_then(|l| l.first());
    let media: Vec<&Value> = full["media"].as_array().into_iter().flatten().collect();
    let format = media.first().and_then(|m| m["format"].as_str()).map(|f| if media.len() > 1 { format!("{}× {f}", media.len()) } else { f.to_string() });
    let mut out = serde_json::Map::new();
    out.insert("released".into(), json!(group["first-release-date"].as_str().filter(|d| !d.is_empty())));
    out.insert("label".into(), json!(label.and_then(|l| l["label"]["name"].as_str())));
    out.insert("catalogue".into(), json!(label.and_then(|l| l["catalog-number"].as_str())));
    out.insert("country".into(), json!(full["country"].as_str()));
    out.insert("format".into(), json!(format));
    out.insert("type".into(), json!(group["primary-type"].as_str()));
    if !roles.is_empty() {
        out.insert("credits".into(), json!(roles.into_iter().take(40).map(|(role, names)| json!({"role": role, "names": names})).collect::<Vec<_>>()));
    }
    out.insert("url".into(), json!(format!("https://musicbrainz.org/release-group/{gid}")));
    out.insert("musicbrainz_id".into(), json!(gid));
    out.retain(|_, v| !v.is_null());
    Ok(Value::Object(out))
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
        "album_details" => album_details(&artist, &input_text(&input, "album")),
        _ => Err("Unknown MusicBrainz operation".into()),
    }
}

include!("../../common/guest.rs");
