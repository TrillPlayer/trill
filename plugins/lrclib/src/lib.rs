//! LRCLIB lyrics for Trill: a data provider for `lyrics`.
//!
//! Input: `{"operation": "lyrics", "artist", "title", "album", "duration_ms",
//! "loose": bool}`. `loose` is for songs outside the library (the radio):
//! there is no album or duration to check, so credits are trimmed and a
//! search by artist and title is used instead.
//!
//! With `"all": true` the result is `{"options": [...]}` instead: every
//! record a person could choose from, best first, each with its own `title`,
//! `artist`, `album` and `duration_ms`. `query` searches for those words
//! rather than the song's artist and title.
//!
//! Result: `{"lrc": timed LRC text or null, "plain": text or null,
//! "instrumental": bool}`, or null when nothing matches.

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

#[link(wasm_import_module = "trill")]
unsafe extern "C" {
    fn http_get(url: *const u8, length: usize, cache_secs: u32) -> i32;
    fn http_copy(destination: *mut u8, length: usize);
}

/// The body, `Ok(None)` when LRCLIB has no record.
fn fetch(url: &str) -> Result<Option<Value>, String> {
    let size = unsafe { http_get(url.as_ptr(), url.len(), 0) };
    if size == -404 {
        return Ok(None);
    }
    if size < 0 {
        return Err(format!("LRCLIB returned {}", -size));
    }
    let mut data = vec![0; size as usize];
    unsafe { http_copy(data.as_mut_ptr(), data.len()) };
    serde_json::from_slice(&data).map(Some).map_err(|_| "Invalid LRCLIB response".into())
}

fn enc(text: &str) -> String {
    let text: String = text.chars().take(200).collect();
    utf8_percent_encode(&text, NON_ALPHANUMERIC).to_string()
}

fn has_timing(lrc: &str) -> bool {
    lrc.lines().any(|line| {
        let line = line.trim_start();
        line.len() > 4 && line.starts_with('[') && line.as_bytes()[1].is_ascii_digit()
    })
}

/// A record as Trill wants it, if it has anything to show.
fn answer(record: &Value) -> Option<(bool, Value)> {
    let lrc = record["syncedLyrics"].as_str().map(str::trim).filter(|s| !s.is_empty() && has_timing(s));
    let plain = record["plainLyrics"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let instrumental = record["instrumental"].as_bool() == Some(true);
    if lrc.is_none() && plain.is_none() && !instrumental {
        return None;
    }
    Some((lrc.is_some(), json!({"lrc": lrc, "plain": plain, "instrumental": instrumental})))
}

fn fold(text: &str) -> String {
    text.trim().to_lowercase()
}

/// The best search hit: same artist and title, then timed lyrics, the same
/// album, and the closest length (within 2.5 seconds when it is known).
fn search(artist: &str, title: &str, album: &str, duration_ms: u64) -> Result<Option<(bool, Value)>, String> {
    let url = format!("https://lrclib.net/api/search?artist_name={}&track_name={}", enc(artist), enc(title));
    let Some(records) = fetch(&url)? else { return Ok(None) };
    let (artist, title, album) = (fold(artist), fold(title), fold(album));
    let mut hits: Vec<((bool, bool, u64), (bool, Value))> = records.as_array().into_iter().flatten().filter_map(|record| {
        if fold(record["trackName"].as_str()?) != title || fold(record["artistName"].as_str()?) != artist {
            return None;
        }
        let mut difference = 0;
        if duration_ms > 0 {
            difference = (1000.0 * record["duration"].as_f64()? - duration_ms as f64).abs().round() as u64;
            if difference > 2500 {
                return None;
            }
        }
        let other_album = !album.is_empty() && record["albumName"].as_str().is_none_or(|a| fold(a) != album);
        let found = answer(record)?;
        Some(((!found.0, other_album, difference), found))
    }).collect();
    hits.sort_by_key(|(score, _)| *score);
    Ok(hits.into_iter().next().map(|(_, found)| found))
}

/// "Traktor (feat. L Marshall)" -> "Traktor"
fn strip_credits(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    let mut cut = title.len();
    for pat in [" (feat", " [feat", " (ft.", " [ft.", " feat.", " ft.", " (with "] {
        if let Some(i) = lower.find(pat) {
            cut = cut.min(i);
        }
    }
    title[..cut].trim().to_string()
}

/// "Calvin Harris & Dua Lipa" -> "Calvin Harris"
fn main_artist(artist: &str) -> String {
    let lower = artist.to_ascii_lowercase();
    let mut cut = artist.len();
    for pat in [" & ", " x ", " feat", " ft.", ", ", " and "] {
        if let Some(i) = lower.find(pat) {
            cut = cut.min(i);
        }
    }
    artist[..cut].trim().to_string()
}

/// Everything LRCLIB has that could be this song, for choosing by hand: the
/// same title and artist first, then timed lyrics, the same album and the
/// closest length. Nothing is ruled out for its length, only put lower.
fn options(input: &Value) -> Result<Value, String> {
    let text = |key: &str| input[key].as_str().unwrap_or_default().trim().to_string();
    let (artist, title, album, query) = (text("artist"), text("title"), text("album"), text("query"));
    let duration_ms = input["duration_ms"].as_u64().unwrap_or(0) as f64;
    let mut urls = Vec::new();
    if !query.is_empty() {
        urls.push(format!("https://lrclib.net/api/search?q={}", enc(&query)));
    } else if !artist.is_empty() && !title.is_empty() {
        let by_name = |a: &str, t: &str| format!("https://lrclib.net/api/search?artist_name={}&track_name={}", enc(a), enc(t));
        urls.push(by_name(&artist, &title));
        let (a2, t2) = (main_artist(&artist), strip_credits(&title));
        if a2 != artist || t2 != title {
            urls.push(by_name(&a2, &t2));
        }
        // A search returns 20 records at most, which can miss this very recording.
        if !album.is_empty() && duration_ms > 0.0 {
            urls.push(format!("https://lrclib.net/api/get?artist_name={}&track_name={}&album_name={}&duration={}",
                enc(&artist), enc(&title), enc(&album), (duration_ms / 1000.0).round()));
        }
    }
    let (mut records, mut failed, mut answered): (Vec<Value>, _, _) = (Vec::new(), None, false);
    for url in &urls {
        match fetch(url) {
            Ok(Some(Value::Array(found))) => { answered = true; records.extend(found); }
            Ok(Some(one)) => { answered = true; records.push(one); }
            Ok(None) => answered = true,
            Err(error) => failed = Some(error),
        }
    }
    if let (Some(error), false) = (failed, answered) {
        return Err(error);
    }
    let (artist, title, album) = (fold(&artist), fold(&title), fold(&album));
    let mut seen = Vec::new();
    let mut hits: Vec<((bool, bool, bool, bool, u64), Value)> = records.iter().filter_map(|record| {
        if seen.contains(&record["id"]) {
            return None;
        }
        seen.push(record["id"].clone());
        let (timed, mut found) = answer(record)?;
        let length = record["duration"].as_f64().map(|s| s * 1000.0);
        let difference = match length {
            Some(length) if duration_ms > 0.0 => (length - duration_ms).abs().round() as u64,
            _ => 0,
        };
        let is = |key: &str, want: &str| record[key].as_str().is_some_and(|s| fold(s) == want);
        let same_song = is("trackName", &title) && is("artistName", &artist);
        for (to, from) in [("title", "trackName"), ("artist", "artistName"), ("album", "albumName")] {
            found[to] = record[from].clone();
        }
        found["duration_ms"] = json!(length.map(|l| l.round() as u64));
        Some(((!same_song, difference > 2500, !timed, !is("albumName", &album), difference), found))
    }).collect();
    hits.sort_by_key(|(score, _)| *score);
    Ok(json!({"options": hits.into_iter().map(|(_, found)| found).collect::<Vec<_>>()}))
}

fn lyrics(input: &Value) -> Result<Value, String> {
    if input["all"] == true {
        return options(input);
    }
    let text = |key: &str| input[key].as_str().unwrap_or_default().trim().to_string();
    let (artist, title, album) = (text("artist"), text("title"), text("album"));
    if artist.is_empty() || title.is_empty() {
        return Ok(Value::Null);
    }
    let duration_ms = input["duration_ms"].as_u64().unwrap_or(0);
    let found = if input["loose"] == true {
        let direct = search(&artist, &title, "", 0)?;
        let (a2, t2) = (main_artist(&artist), strip_credits(&title));
        if direct.as_ref().is_some_and(|d| d.0) || (a2 == artist && t2 == title) {
            direct
        } else {
            let alternate = search(&a2, &t2, "", 0)?;
            if alternate.as_ref().is_some_and(|a| a.0) || direct.is_none() { alternate } else { direct }
        }
    } else {
        // The exact record for this recording, then a search if it isn't timed.
        let mut url = format!("https://lrclib.net/api/get?artist_name={}&track_name={}", enc(&artist), enc(&title));
        if !album.is_empty() {
            url.push_str(&format!("&album_name={}", enc(&album)));
        }
        if duration_ms > 0 {
            url.push_str(&format!("&duration={}", (duration_ms as f64 / 1000.0).round()));
        }
        let exact = fetch(&url)?.as_ref().and_then(answer);
        if exact.as_ref().is_some_and(|e| e.0) || duration_ms == 0 {
            exact
        } else {
            match search(&artist, &title, &album, duration_ms) {
                Ok(hit) if hit.as_ref().is_some_and(|h| h.0) || exact.is_none() => hit,
                Ok(_) => exact,
                Err(error) if exact.is_none() => return Err(error),
                Err(_) => exact,
            }
        }
    };
    Ok(found.map(|(_, value)| value).unwrap_or(Value::Null))
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "lyrics" => lyrics(&input),
        _ => Err("Unknown LRCLIB operation".into()),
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
    let response = match serde_json::from_slice(input).map_err(|e| e.to_string()).and_then(run) {
        Ok(value) => json!({"result": value}),
        Err(error) => json!({"error": error}),
    };
    let body = serde_json::to_vec(&response).expect("plugin response").into_boxed_slice();
    let len = body.len() as u64;
    (Box::into_raw(body).cast::<u8>() as u64) << 32 | len
}
