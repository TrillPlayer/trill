use serde_json::{Value, json};
use std::collections::BTreeMap;

fn playable(input: &str) -> Option<(&str, &str)> {
    let input = input.trim();
    let (kind, id) = if let Some(uri) = input.strip_prefix("spotify:") {
        uri.split_once(':')?
    } else {
        let link = input.strip_prefix("https://open.spotify.com/")?;
        let link = link.split(['?', '#']).next()?;
        let (first, tail) = link.split_once('/')?;
        if first.starts_with("intl-") {
            tail.split_once('/')?
        } else {
            (first, tail)
        }
    };
    (matches!(kind, "track" | "album" | "playlist" | "episode")
        && id.len() == 22
        && id.bytes().all(|c| c.is_ascii_alphanumeric()))
    .then_some((kind, id))
}

fn suggestions(tracks: &Value) -> Value {
    let mut artists = BTreeMap::<&str, usize>::new();
    let mut genres = BTreeMap::<(&str, u64), usize>::new();
    for track in tracks.as_array().into_iter().flatten().take(20) {
        let decade = track["year"].as_u64().map_or(0, |year| year / 10 * 10);
        for artist in names(&track["artists"]).take(2) {
            *artists.entry(artist).or_default() += 1;
        }
        for genre in names(&track["genres"]).take(3) {
            *genres.entry((genre, decade)).or_default() += 1;
        }
    }
    let mut artists: Vec<_> = artists.into_iter().collect();
    let mut genres: Vec<_> = genres.into_iter().collect();
    artists.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    genres.sort_by_key(|(_, count)| std::cmp::Reverse(*count));

    let genres = genres.into_iter().take(2).map(|((genre, decade), _)| {
        if decade == 0 {
            json!({"label": genre, "query": format!("genre:{genre}")})
        } else {
            json!({"label": format!("{genre} · {decade}s"), "query": format!("genre:{genre} year:{decade}-{}", decade + 9)})
        }
    });
    let artists = artists
        .into_iter()
        .take(3)
        .map(|(artist, _)| json!({"label": artist, "query": format!("artist:{artist}")}));
    Value::Array(genres.chain(artists).collect())
}

fn names(value: &Value) -> impl Iterator<Item = &str> {
    value.as_array().into_iter().flatten().filter_map(|name| {
        let name = name.as_str()?.trim();
        (!name.is_empty() && name.len() <= 100).then_some(name)
    })
}

fn playback(state: &Value) -> Value {
    let item = &state["item"];
    let decorations = &item["decorations"];
    let artists: Vec<_> = decorations["creators"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|creator| creator["entity"]["decorations"]["identity"]["name"].as_str())
        .collect();
    let image = decorations["visual_identity"]["cover"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| image["url"].as_str())
        .next();
    let link = item["uri"]
        .as_str()
        .and_then(playable)
        .map(|(kind, id)| format!("https://open.spotify.com/{kind}/{id}"));
    json!({
        "status": state["status"], "active": state["is_active"],
        "title": decorations["identity"]["name"], "artist": artists.join(", "),
        "album": decorations["parent"]["entity"]["decorations"]["identity"]["name"],
        "image": image, "url": link,
        "position_ms": state["position"]["position_ms"],
        "timestamp_ms": state["position"]["timestamp_ms"],
        "duration_ms": decorations["playback"]["duration_ms"],
    })
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str() {
        Some("play") => {
            let (kind, id) = input["link"]
                .as_str()
                .and_then(playable)
                .ok_or("Use a Spotify track, album, playlist or episode link")?;
            Ok(json!(format!("spotify:{kind}:{id}")))
        }
        Some("suggestions") => Ok(suggestions(&input["tracks"])),
        Some("catalogue") => Ok(Value::Array(input["items"].as_array().into_iter().flatten().filter_map(|row| {
            let uri = row["uri"].as_str()?;
            let (kind, id) = playable(uri)?;
            let artists = names(&row["artists"]).collect::<Vec<_>>().join(", ");
            Some(json!({"uri": uri, "kind": kind, "title": row["title"].as_str()?, "artist": artists,
                "album": row["album"], "image": row["image"], "duration_ms": row["duration_ms"],
                "explicit": row["explicit"], "url": format!("https://open.spotify.com/{kind}/{id}")}))
        }).collect())),
        Some("playback") if input["state"]["type"] == "playback_state" => {
            Ok(playback(&input["state"]))
        }
        _ => Err("Unknown Spotify plugin operation".into()),
    }
}

#[unsafe(no_mangle)]
extern "C" fn trill_alloc(length: usize) -> *mut u8 {
    Box::into_raw(vec![0; length].into_boxed_slice()).cast()
}

// Trill drops the instance and its allocations after each invocation.
#[cfg(target_arch = "wasm32")]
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
