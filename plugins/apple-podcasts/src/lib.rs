use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

#[link(wasm_import_module = "trill")]
unsafe extern "C" {
    fn http_get(url: *const u8, length: usize, cache_secs: u32) -> i32;
    fn http_copy(destination: *mut u8, length: usize);
}

fn fetch(url: &str, cache_secs: u32) -> Result<Vec<u8>, String> {
    // The host supplies a bounded response or a negative HTTP status.
    let size = unsafe { http_get(url.as_ptr(), url.len(), cache_secs) };
    if size < 0 {
        return Err(if size == -404 {
            "This programme isn't available as a podcast".into()
        } else {
            format!("The upstream service returned {}", -size)
        });
    }
    let mut data = vec![0; size as usize];
    unsafe { http_copy(data.as_mut_ptr(), data.len()) };
    Ok(data)
}

fn get_json(url: &str, cache_secs: u32) -> Result<Value, String> {
    serde_json::from_slice(&fetch(url, cache_secs)?).map_err(|_| "Invalid upstream response".into())
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub const GENRES: &[(u32, &str)] = &[
    (1301, "Arts"), (1321, "Business"), (1303, "Comedy"), (1304, "Education"), (1483, "Fiction"), (1511, "Government"),
    (1512, "Health & Fitness"), (1487, "History"), (1305, "Kids & Family"), (1502, "Leisure"), (1310, "Music"), (1489, "News"),
    (1314, "Religion & Spirituality"), (1533, "Science"), (1324, "Society & Culture"), (1545, "Sports"), (1318, "Technology"),
    (1488, "True Crime"), (1309, "TV & Film"),
];


fn show(item: &Value) -> Option<Value> {
    let feed = item["feedUrl"].as_str()?;
    if !matches!(feed.split_once("://"), Some(("https" | "http", _))) {
        return None;
    }
    let explicit = ["collectionExplicitness", "trackExplicitness", "contentAdvisoryRating"]
        .iter().any(|k| string(&item[k]).eq_ignore_ascii_case("explicit"));
    Some(json!({
        "apple_id": item["collectionId"].as_u64()?.to_string(),
        "title": string(&item["collectionName"]),
        "author": string(&item["artistName"]),
        "feed_url": feed,
        "image": item["artworkUrl600"].as_str().or(item["artworkUrl100"].as_str()),
        "explicit": explicit,
        "genre": string(&item["primaryGenreName"]),
    }))
}

fn lookup(ids: &str, country: &str) -> Result<Vec<Value>, String> {
    let data = get_json(&format!("https://itunes.apple.com/lookup?id={ids}&country={country}"), 300)?;
    Ok(data["results"].as_array().into_iter().flatten().filter_map(show).collect())
}

fn chart(country: &str, genre: Option<u64>) -> Result<Value, String> {
    let genre_path = genre.map(|id| format!("/genre={id}")).unwrap_or_default();
    let legacy = get_json(&format!("https://itunes.apple.com/{country}/rss/toppodcasts/limit=60{genre_path}/json"), 300);
    let mut ids: Vec<String> = legacy.as_ref().ok().and_then(|data| data["feed"]["entry"].as_array())
        .into_iter().flatten().filter_map(|entry| entry["id"]["attributes"]["im:id"].as_str())
        .filter(|id| id.bytes().all(|byte| byte.is_ascii_digit())).map(str::to_owned).collect();
    if ids.is_empty() && genre.is_none() {
        let data = get_json(&format!("https://rss.applemarketingtools.com/api/v2/{country}/podcasts/top/50/podcasts.json"), 300)?;
        ids = data["feed"]["results"].as_array().into_iter().flatten()
            .filter_map(|entry| entry["id"].as_str())
            .filter(|id| id.bytes().all(|byte| byte.is_ascii_digit())).map(str::to_owned).collect();
    }
    if ids.is_empty() {
        return legacy.map(|_| json!([]));
    }
    let mut shows = lookup(&ids.join(","), country)?;
    for show in &mut shows {
        show["rank"] = json!(ids.iter().position(|id| id == &show["apple_id"]).unwrap_or(ids.len()) + 1);
    }
    shows.sort_by_key(|show| show["rank"].as_u64());
    Ok(json!(shows))
}

fn run(input: Value) -> Result<Value, String> {
    let country = string(&input["country"]);
    let country = if country.len() == 2 && country.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        country.to_ascii_lowercase()
    } else {
        "gb".into()
    };
    match string(&input["operation"]) {
        "genres" => Ok(json!(GENRES.iter().map(|(id, name)| json!({"id":id,"name":name})).collect::<Vec<_>>())),
        "chart" => chart(&country, input["genre"].as_u64()),
        "lookup" => {
            let id = string(&input["id"]);
            if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("Invalid Apple podcast ID".into());
            }
            Ok(json!(lookup(id, &country)?.into_iter().next()))
        }
        "search" => {
            let term = string(&input["term"]).trim();
            if term.is_empty() { return Ok(json!([])); }
            let explicit = if input["hide_explicit"] == true { "No" } else { "Yes" };
            let term: String = term.chars().take(160).collect();
            let term = utf8_percent_encode(&term, NON_ALPHANUMERIC);
            let data = get_json(&format!("https://itunes.apple.com/search?term={term}&country={country}&media=podcast&entity=podcast&limit=30&explicit={explicit}"), 300)?;
            Ok(json!(data["results"].as_array().into_iter().flatten().filter_map(show).collect::<Vec<_>>()))
        }
        _ => Err("Unknown Apple Podcasts operation".into()),
    }
}

#[unsafe(no_mangle)]
extern "C" fn trill_alloc(length: usize) -> *mut u8 {
    Box::into_raw(vec![0; length].into_boxed_slice()).cast()
}

// Invocations receive a fresh instance, which owns the returned allocation.
#[unsafe(no_mangle)]
extern "C" fn trill_run(input: *const u8, length: usize) -> u64 {
    let input = unsafe { std::slice::from_raw_parts(input, length) };
    let response = match serde_json::from_slice(input)
        .map_err(|e| e.to_string())
        .and_then(run)
    {
        Ok(value) => json!({"result": value}),
        Err(error) => json!({"error": error}),
    };
    let body = serde_json::to_vec(&response)
        .expect("plugin response")
        .into_boxed_slice();
    let len = body.len() as u64;
    (Box::into_raw(body).cast::<u8>() as u64) << 32 | len
}
