use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

const RMS: &str = "https://rms.api.bbc.co.uk/v2";

#[link(wasm_import_module = "trill")]
unsafe extern "C" {
    fn http_get(url: *const u8, length: usize, cache_secs: u32) -> i32;
    fn http_copy(destination: *mut u8, length: usize);
    fn http_fetched_ms() -> i64;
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

fn image(value: &Value) -> Option<String> {
    value.as_str().map(|s| s.replace("{recipe}", "320x320"))
}

fn national(id: &str) -> bool {
    [
        "radio_one",
        "1xtra",
        "radio_two",
        "radio_three",
        "radio_four",
        "radio_five",
        "6music",
        "asian_network",
        "world_service",
        "radio_scotland",
        "radio_wales",
        "radio_cymru",
        "radio_ulster",
        "radio_foyle",
        "radio_nan_gaidheal",
    ]
    .iter()
    .any(|prefix| {
        id.strip_prefix("bbc_")
            .is_some_and(|id| id.starts_with(prefix))
    })
}

fn stations() -> Result<Vec<Value>, String> {
    let data = get_json(&format!("{RMS}/networks/playable"), 60)?;
    let now = unsafe { http_fetched_ms() };
    Ok(data["data"].as_array().into_iter().flatten().filter_map(|node| {
        let id = node["network"]["id"].as_str()?;
        let name = node["network"]["short_title"].as_str().filter(|s| !s.is_empty()).unwrap_or(id);
        let on_now = string(&node["titles"]["primary"]);
        let started = now / 1_000 - node["progress"]["value"].as_i64().unwrap_or(0);
        let logo = node["network"]["logo_url"].as_str()
            .map(|s| s.replace("{type}", "colour").replace("{size}", "450x450").replace("{format}", "png"));
        Some(json!({
            "id": id, "service": node["id"].as_str().unwrap_or(id), "title": name,
            "url": format!("bbc:live:{id}"), "local": !national(id),
            "default": matches!(id, "bbc_radio_one" | "bbc_radio_two" | "bbc_radio_three"
                | "bbc_radio_four" | "bbc_radio_five_live" | "bbc_6music"),
            "on_now": if on_now == name { "" } else { on_now },
            "slot": string(&node["titles"]["secondary"]), "synopsis": string(&node["synopses"]["short"]),
            "left": string(&node["progress"]["label"]), "logo": logo, "image": image(&node["image_url"]),
            "started": started, "ends": started + node["duration"]["value"].as_i64().unwrap_or(0)
        }))
    }).collect())
}

fn latest_track(id: &str, started: i64) -> Result<Value, String> {
    let data = get_json(&format!("{RMS}/services/{id}/segments/latest?limit=1"), 15)?;
    let Some(segment) = data["data"].as_array().and_then(|a| a.first()) else {
        return Ok(Value::Null);
    };
    Ok(json!({
        "artist": string(&segment["titles"]["primary"]), "title": string(&segment["titles"]["secondary"]),
        "image": image(&segment["image_url"]),
        "start": segment["offset"]["start"].as_i64().map(|s| started + s),
        "end": segment["offset"]["end"].as_i64().map(|s| started + s),
        "now_playing": segment["offset"]["now_playing"].as_bool().unwrap_or(false),
    }))
}

fn heard(station: &Value, song: &Value, heard: i64, now: i64) -> Value {
    let wall = |broadcast: i64| now - (heard - broadcast);
    let playing = song["now_playing"].as_bool().unwrap_or(false);
    let from = song["start"].as_i64().map(|s| 1_000 * s);
    let to = if playing {
        None
    } else {
        song["end"].as_i64().map(|s| 1_000 * s)
    };
    let song_on = !song.is_null()
        && from.map_or(playing, |start| heard >= start)
        && to.is_none_or(|end| heard < end);
    let name = string(&station["title"]);
    let name_on_air = station["on_now"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let art = song_on
        .then(|| song["image"].as_str())
        .flatten()
        .or_else(|| station["image"].as_str())
        .or_else(|| station["logo"].as_str());
    json!({
        "artist": if song_on { string(&song["artist"]) } else { "" },
        "title": if song_on { string(&song["title"]) } else { "" },
        "image": art, "song_start_ms": from.filter(|_| song_on).map(wall),
        "programme": name_on_air, "station": name, "synopsis": station["synopsis"],
        "prog_start_ms": wall(station["started"].as_i64().unwrap_or(0) * 1_000),
        "prog_end_ms": wall(station["ends"].as_i64().unwrap_or(0) * 1_000)
    })
}

fn live_url(station: &Value) -> Result<Value, String> {
    let name = string(&station["title"]);
    let service = string(&station["service"]);
    let q = format!("BBC {}", name.trim_start_matches("BBC ").trim());
    let list = get_json(
        &format!(
            "https://de1.api.radio-browser.info/json/stations/search?name={}&limit=40&hidebroken=true",
            utf8_percent_encode(&q, NON_ALPHANUMERIC),
        ),
        300,
    )?;
    let needle = format!("/{service}/");
    let mut sources: Vec<_> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let url = entry["url_resolved"]
                .as_str()
                .or_else(|| entry["url"].as_str())?;
            // Only choose HLS candidates here. The host also validates the stream origin.
            if !(url.starts_with("https://") || url.starts_with("http://"))
                || !url.contains(".m3u8")
                || (!url.contains(&needle) && !url.ends_with(&format!("/{service}.m3u8")))
            {
                return None;
            }
            let score = i32::from(url.contains("as-hls-ww-live")) * 4
                + i32::from(url.contains("96000")) * 2
                + i32::from(url.contains("norewind"));
            Some((score, url))
        })
        .collect();
    sources.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    if sources.is_empty() {
        return Err(format!("No stream found for {name}"));
    }
    // Radio Browser lists the 96k (or 48k) HE-AAC rendition. The stream's own
    // master playlist also offers 320k plain AAC-LC at 48 kHz, which Trill
    // takes (it picks the best audio), so Trill's own players (phone, TV,
    // Home Assistant) get the AAC as it comes instead of a re-encode, and the
    // rest get the best quality. The listed address follows as a fallback.
    let mut urls: Vec<String> = Vec::new();
    for (_, url) in sources {
        let url = url.replacen("http://", "https://", 1);
        if let Some((dir, file)) = url.rsplit_once('/')
            && dir.ends_with(&format!("/{service}.isml"))
            && file.starts_with(&format!("{service}-audio"))
        {
            let master = format!("{dir}/{service}.m3u8");
            if !urls.contains(&master) {
                urls.push(master);
            }
        }
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    Ok(json!({"urls": urls}))
}

fn show(item: &Value) -> Option<Value> {
    let programme = &item["container"];
    let is_episode = item["type"] == "playable_item";
    let id = if is_episode { programme["id"].as_str()? } else { item["id"].as_str()? };
    if !valid_id(id) { return None; }
    let title = if is_episode { string(&programme["title"]) } else { string(&item["titles"]["primary"]) };
    if title.trim().is_empty() { return None; }
    Some(json!({
        "id": id, "title": title.trim(),
        "network": string(&item["network"]["short_title"]),
        "synopsis": string(&item["synopses"]["short"]), "image": image(&item["image_url"]),
        "explicit": guidance(item).is_some(),
    }))
}

fn browse() -> Result<Value, String> {
    let data = get_json(&format!("{RMS}/experience/inline/speech"), 300)?;
    let shelves: Vec<_> = data["data"].as_array().into_iter().flatten().filter_map(|section| {
        let title = section["title"].as_str()?.trim();
        let mut seen = std::collections::HashSet::new();
        let shows: Vec<_> = section["data"].as_array()?.iter()
            .filter_map(show)
            .filter(|show| seen.insert(show["id"].as_str().unwrap_or_default().to_owned()))
            .take(12).collect();
        (!shows.is_empty()).then(|| json!({"title":title, "shows":shows}))
    }).take(12).collect();
    Ok(json!(shelves))
}

fn search(query: &str) -> Result<Value, String> {
    let data = get_json(
        &format!(
            "{RMS}/experience/inline/search?q={}",
            utf8_percent_encode(query, NON_ALPHANUMERIC)
        ),
        0,
    )?;
    let shows: Vec<_> = data["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|section| section["id"].as_str() == Some("container_search"))
        .flat_map(|section| section["data"].as_array().into_iter().flatten())
        .filter_map(show)
        .collect();
    Ok(json!(shows))
}

fn guidance(item: &Value) -> Option<&str> {
    let warning = &item["guidance"]["warnings"];
    warning["short"].as_str().or(warning["long"].as_str()).map(str::trim).filter(|s| !s.is_empty())
}

fn catchup(item: &Value) -> Option<Value> {
    let pid = item["id"].as_str()?;
    if item["type"] != "playable_item" || !valid_id(pid) { return None; }
    let programme = string(&item["titles"]["primary"]);
    let detail = string(&item["titles"]["secondary"]);
    let title = if detail.is_empty() || detail == programme { programme.to_owned() } else { format!("{programme} · {detail}") };
    let published = item["release"]["label"].as_str().unwrap_or_else(|| string(&item["availability"]["from"]));
    let duration = item["duration"]["value"].as_u64().or_else(|| item["duration"].as_u64()).unwrap_or_default();
    Some(json!({"title": title, "published":published, "description":string(&item["synopses"]["short"]),
        "duration":duration.to_string(), "image":image(&item["image_url"]),
        "programme_id": item["container"]["id"], "show": programme, "vpid":pid,
        "explicit":guidance(item).is_some(), "guidance":guidance(item)}))
}

fn valid_id(id: &str) -> bool { (1..=24).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric()) }

/// A programme (brand), or a BBC Sounds playlist (curation): the "Playlists"
/// shelf holds curations, which share the ID space.
fn programme_info(pid: &str) -> Result<Value, String> {
    // Asking for a playlist as a programme is a 404, so try it either way.
    match container_info(pid, "brand") {
        Ok(found) if !found.is_null() => Ok(found),
        first => container_info(pid, "curation").or(first),
    }
}

fn container_info(pid: &str, kind: &str) -> Result<Value, String> {
    let answer = get_json(&format!("{RMS}/experience/inline/container/urn:bbc:radio:{kind}:{pid}?hero_enabled=true&limit=1"), 300)?;
    let item = answer["data"].as_array().into_iter().flatten()
        .filter(|section| section["id"] == "container")
        .map(|section| &section["data"])
        .find(|item| item["id"] == pid && item["type"] == "container_item");
    let Some((item, mut programme)) = item.and_then(|item| show(item).map(|programme| (item, programme))) else {
        return Ok(Value::Null);
    };
    let synopses = &item["synopses"];
    programme["description"] = json!(["long", "medium", "short"].into_iter()
        .find_map(|size| synopses[size].as_str().filter(|text| !text.trim().is_empty())));
    Ok(programme)
}

fn episode_art(vpid: &str) -> Result<Value, String> {
    let url = |pid| format!("https://www.bbc.co.uk/programmes/{pid}.json");
    let source = get_json(&url(vpid), 300)?;
    let episode = if source["programme"].is_object() {
        source
    } else {
        let pid = string(&source["version"]["parent"]["programme"]["pid"]);
        if !valid_id(pid) { return Ok(Value::Null); }
        get_json(&url(pid), 300)?
    };
    let image_for = |value: &Value| {
        let pid = string(&value["image"]["pid"]);
        valid_id(pid).then(|| format!("https://ichef.bbci.co.uk/images/ic/320x320/{pid}.jpg"))
    };
    let programme = &episode["programme"];
    Ok(json!({"image": image_for(programme), "programme_image": image_for(&programme["parent"]["programme"])}))
}

fn archive(pid: &str, offset: u64) -> Result<Value, String> {
    let mut answer = get_json(&format!("{RMS}/programmes/playable?container={pid}&sort=sequential&type=episode&experience=domestic&offset={offset}&limit=30"), 120)?;
    let mut playlist = false;
    if answer["data"].as_array().is_none_or(|rows| rows.is_empty()) {
        // Not a programme: a playlist's episodes, in the playlist's order.
        answer = get_json(&format!("{RMS}/curations/{pid}/members/playable?experience=domestic&offset={offset}&limit=30"), 120)?;
        playlist = true;
    }
    let rows: Vec<_> = answer["data"].as_array().into_iter().flatten().filter_map(catchup).collect();
    let title = if playlist { "" } else { answer["data"][0]["container"]["title"].as_str().unwrap_or_default() };
    Ok(json!({"title": title, "episodes":rows, "more":rows.len() == 30}))
}

fn schedule(station: &str, date: &str) -> Result<Value, String> {
    let station = if station == "bbc_radio_four" { "bbc_radio_fourfm" } else { station };
    let data = get_json(&format!("{RMS}/experience/inline/schedules/{station}/{date}"), 120)?;
    let rows: Vec<_> = data["data"].as_array().into_iter().flatten()
        .filter(|section| section["id"] == "schedule_items")
        .flat_map(|section| section["data"].as_array().into_iter().flatten())
        .filter_map(|item| catchup(&item["playable_item"])).collect();
    Ok(json!({"title":date, "episodes":rows, "more":false}))
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let i = s.find(&open)?;
    let rest = &s[i + open.len()..];
    let gt = rest.find('>')?;
    if rest[..gt].ends_with('/') {
        return None;
    }
    let body = &rest[gt + 1..];
    let end = body.find(&format!("</{name}>"))?;
    Some(body[..end].trim())
}

fn attr<'a>(s: &'a str, el: &str, name: &str) -> Option<&'a str> {
    let i = s.find(&format!("<{el}"))?;
    let rest = &s[i..];
    let end = rest.find('>')?;
    let el = &rest[..end];
    let k = format!("{name}=\"");
    let j = el.find(&k)? + k.len();
    let v = &el[j..];
    Some(&v[..v.find('"')?])
}

/// Feed descriptions are often HTML: keep just the text.
fn strip_html(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unescape(s: &str) -> String {
    let s = s
        .trim()
        .trim_start_matches("<![CDATA[")
        .trim_end_matches("]]>");
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

/// Parse an RSS podcast feed: (feed title, episodes newest first).
fn parse_rss(xml: &str) -> (String, Option<String>, Vec<Value>) {
    let artwork_url = |value| unescape(value).replacen("http://", "https://", 1);
    let art = |text| attr(text, "itunes:image", "href").or_else(|| attr(text, "media:thumbnail", "url")).map(artwork_url);
    let head = xml.split("<item").next().unwrap_or_default();
    let channel_title = tag(head, "title").map(unescape).unwrap_or_default();
    let channel_art = art(head).or_else(|| tag(head, "image").and_then(|image| tag(image, "url")).map(artwork_url));
    let explicit = |xml| tag(xml, "itunes:explicit").is_some_and(|flag|
        matches!(flag.trim().to_ascii_lowercase().as_str(), "yes" | "true" | "explicit"));
    let show_explicit = explicit(head);
    let mut eps = Vec::new();
    // The web catalogue shows up to 200 episodes and hardware menus show 100.
    for chunk in xml.split("<item").skip(1).take(200) {
        let Some((item, _)) = chunk.split_once("</item>") else { continue };
        let Some(url) = attr(item, "enclosure", "url") else {
            continue;
        };
        eps.push(json!({
            "title": tag(item, "title").map(unescape).unwrap_or_default(),
            "url": unescape(url).replacen("http://", "https://", 1).replace("/proto/http/", "/proto/https/"),
            "published": tag(item, "pubDate").map(unescape).unwrap_or_default(),
            "duration": tag(item, "itunes:duration").map(unescape).unwrap_or_default(),
            "image": art(item),
            "explicit": show_explicit || explicit(item),
            "description": tag(item, "description").map(|d| strip_html(&unescape(d))).map(|d| d.chars().take(280).collect::<String>()).unwrap_or_default(),
        }));
    }
    (channel_title, channel_art, eps)
}

fn id(input: &Value, allow_underscore: bool) -> Result<&str, String> {
    let id = string(&input["id"]);
    if id.is_empty()
        || id.len() > 120
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || allow_underscore && c == b'_')
    {
        return Err("Invalid BBC item ID".into());
    }
    Ok(id)
}

fn run(input: Value) -> Result<Value, String> {
    let now = input["now_ms"].as_i64().ok_or("Missing clock")?;
    match string(&input["operation"]) {
        "stations" => Ok(json!(stations()?)),
        "search" => search(string(&input["query"])),
        "browse" => browse(),
        "programme_art" => Ok(programme_info(id(&input, false)?)?["image"].clone()),
        "programme_info" => programme_info(id(&input, false)?),
        "episode_art" => episode_art(id(&input, false)?),
        "archive" => archive(id(&input, false)?, input["offset"].as_u64().unwrap_or_default().min(3000)),
        "schedule" => {
            let date = string(&input["date"]);
            if date.len() != 10 || !date.bytes().all(|c| c.is_ascii_digit() || c == b'-') { return Err("Invalid schedule date".into()); }
            schedule(id(&input, true)?, date)
        }
        "catchup" => {
            let vpid = id(&input, false)?;
            let answer = get_json(&format!("https://open.live.bbc.co.uk/mediaselector/6/select/version/3.0/mediaset/pc/cvid/urn:bbc:pips:pid:{vpid}/format/json"), 0)?;
            let href = answer["media"].as_array().into_iter().flatten().filter(|media| media["kind"] != "video")
                .flat_map(|media| media["connection"].as_array().into_iter().flatten())
                .find(|link| link["protocol"] == "https" && link["transferFormat"] == "hls")
                .and_then(|link| link["href"].as_str()).ok_or("This BBC programme is unavailable for playback")?;
            Ok(json!(href))
        }
        "episodes" => {
            let pid = id(&input, false)?;
            let xml = fetch(&format!("https://podcasts.files.bbci.co.uk/{pid}.rss"), 300)?;
            let xml = &xml[..xml.len().min(2 << 20)];
            let (title, artwork, episodes) =
                parse_rss(match std::str::from_utf8(xml) {
                    Ok(text) => text,
                    Err(error) if error.error_len().is_none() => {
                        std::str::from_utf8(&xml[..error.valid_up_to()]).map_err(|_| "Invalid podcast feed")?
                    }
                    Err(_) => return Err("Invalid podcast feed".into()),
                });
            Ok(json!({"title": title, "image": artwork, "episodes": episodes}))
        }
        operation @ ("track" | "heard" | "resolve") => {
            let id = id(&input, true)?;
            let station = stations()?
                .into_iter()
                .find(|s| s["id"].as_str() == Some(id));
            if operation == "resolve" {
                let mut resolved = live_url(
                    &station
                        .clone()
                        .unwrap_or_else(|| json!({"title": id.replace('_', " "), "service": id})),
                )?;
                resolved["station"] = json!(station);
                return Ok(resolved);
            }
            let Some(station) = station else {
                return Ok(Value::Null);
            };
            let song =
                latest_track(id, station["started"].as_i64().unwrap_or(0)).unwrap_or(Value::Null);
            if operation == "heard" {
                Ok(heard(
                    &station,
                    &song,
                    input["heard_ms"].as_i64().unwrap_or(now),
                    now,
                ))
            } else {
                Ok(if song["now_playing"].as_bool() == Some(true) {
                    song
                } else {
                    Value::Null
                })
            }
        }
        _ => Err("Unknown media provider operation".into()),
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
