//! Apple's public catalogue (the iTunes Search API) for Trill: album and
//! audiobook editions, with descriptions and covers.

use serde_json::{Value, json};

const SERVICE: &str = "Apple";

fn search(term: &str, book: bool, limit: u32, country: &str) -> Result<Vec<Value>, String> {
    let (media, entity) = if book { ("audiobook", "audiobook") } else { ("music", "album") };
    let mut url = format!("https://itunes.apple.com/search?term={}&media={media}&entity={entity}&limit={limit}", enc(term));
    if !country.is_empty() {
        url.push_str(&format!("&country={}", enc(country)));
    }
    Ok(get_json(&url, 300)?.and_then(|v| v["results"].as_array().cloned()).unwrap_or_default())
}

fn https(url: &str) -> Option<String> {
    url.starts_with("https://").then(|| url.to_string())
}

fn run(input: Value) -> Result<Value, String> {
    let country = { let c = setting(&input, "country"); if c.is_empty() { "GB".to_string() } else { c } };
    match input["operation"].as_str().unwrap_or_default() {
        // Editions matching a search, for intake and book descriptions.
        "catalogue" => {
            let book = input["media"] == "audiobook";
            let results = search(&input_text(&input, "term"), book, 12, &country)?;
            let editions: Vec<Value> = results.iter().filter_map(|r| {
                Some(json!({
                    "title": r["collectionName"].as_str()?.trim(),
                    "artist": r["artistName"].as_str()?.trim(),
                    "year": r["releaseDate"].as_str().and_then(|d| d.get(..4)).and_then(|y| y.parse::<u32>().ok()),
                    "narrator": r["narratorName"].as_str().unwrap_or_default().trim(),
                    "description": r["description"].as_str().unwrap_or_default(),
                    "url": r["collectionViewUrl"].as_str().or(r["trackViewUrl"].as_str()).and_then(https),
                }))
            }).collect();
            Ok(if editions.is_empty() { Value::Null } else { json!({"editions": editions}) })
        }
        // Covers: Trill decides which match.
        "artwork" => {
            let (title, artist) = (input_text(&input, "title"), input_text(&input, "artist"));
            let query = input_text(&input, "query");
            let term = if !query.is_empty() { query } else if artist.is_empty() || fold(&artist) == "various artists" { title } else { format!("{artist} {title}") };
            let results = search(&term, input["book"] == true, 25, &country)?;
            let options: Vec<Value> = results.iter().filter_map(|r| {
                let small = r["artworkUrl100"].as_str()?;
                Some(json!({
                    "title": r["collectionName"].as_str().unwrap_or_default(),
                    "artist": r["artistName"].as_str().unwrap_or_default(),
                    "year": r["releaseDate"].as_str().map(|d| d.chars().take(4).collect::<String>()),
                    "thumb": small.replace("100x100bb", "300x300bb"),
                    "url": small.replace("100x100bb", "1400x1400bb"),
                }))
            }).collect();
            Ok(if options.is_empty() { Value::Null } else { json!({"options": options}) })
        }
        _ => Err("Unknown Apple catalogue operation".into()),
    }
}

include!("../../common/guest.rs");
