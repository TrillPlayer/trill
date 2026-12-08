//! Discogs for Trill: album facts and credits (label, catalogue number,
//! pressing, producers, engineers, players), and genres with Discogs'
//! finer-grained styles. Needs a Discogs application's key and secret, which
//! Trill builds in; an admin can enter their own.

use serde_json::{Map, Value, json};

const SERVICE: &str = "Discogs";
const WEEK: u32 = 7 * 86400;

fn discogs(input: &Value, path: &str) -> Result<Option<Value>, String> {
    let (key, secret) = (setting(input, "key"), setting(input, "secret"));
    if key.is_empty() || secret.is_empty() {
        return Err("Discogs needs a consumer key and secret".into());
    }
    let join = if path.contains('?') { '&' } else { '?' };
    get_json(&format!("https://api.discogs.com{path}{join}key={}&secret={}", enc(&key), enc(&secret)), WEEK)
}

/// "Liam Howlett (2)" is Discogs' second Liam Howlett: the number and the
/// "*" marking a name variation aren't part of the name.
fn clean_name(name: &str) -> String {
    let name = name.trim().trim_end_matches('*');
    match name.rsplit_once(" (") {
        Some((base, n)) if n.trim_end_matches(')').chars().all(|c| c.is_ascii_digit()) => base.to_string(),
        _ => name.to_string(),
    }
}

/// A name without a leading "The": Discogs lists "Lightning Seeds" and
/// finds nothing for "The Lightning Seeds".
fn bare(name: &str) -> String {
    let n = name.trim();
    match n.get(..4) {
        Some(t) if t.eq_ignore_ascii_case("the ") => n[4..].trim().to_string(),
        _ => n.to_string(),
    }
}

/// The master release (or, failing that, release) for an album: (kind, id).
fn find(input: &Value, artist: &str, album: &str) -> Result<Option<(&'static str, i64)>, String> {
    let various = artist.is_empty() || fold(artist) == "various artists";
    let want = fold(album);
    for kind in ["master", "release"] {
        let mut q = format!("/database/search?type={kind}&release_title={}&per_page=10", enc(album));
        if !various {
            q.push_str(&format!("&artist={}", enc(&bare(artist))));
        }
        let Some(found) = discogs(input, &q)? else { continue };
        // Titles are "Artist - Album".
        let hit = found["results"].as_array().into_iter().flatten().find(|r| {
            let title = r["title"].as_str().unwrap_or_default();
            let (who, what) = title.split_once(" - ").unwrap_or(("", title));
            fold(what) == want && (various || fold(&bare(&clean_name(who))) == fold(&bare(artist)))
        });
        if let Some(id) = hit.and_then(|r| r["id"].as_i64()) {
            return Ok(Some((kind, id)));
        }
    }
    Ok(None)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str()).map(str::to_string).collect()
}

/// Credits grouped by role, album-wide ones first, then those on single songs.
fn credits(release: &Value) -> Vec<Value> {
    let mut roles: Vec<(String, Vec<String>)> = Vec::new();
    let tracks = release["tracklist"].as_array().into_iter().flatten().flat_map(|t| t["extraartists"].as_array().into_iter().flatten());
    for a in release["extraartists"].as_array().into_iter().flatten().chain(tracks) {
        // The artist's name, not the credit's spelling ("L. Howlett"), so the same person appears once.
        let name = a["name"].as_str().map(clean_name).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        // "Producer, Mixed By" is two roles; notes in brackets ("Photography By [Live Shots]") are dropped.
        for role in a["role"].as_str().unwrap_or_default().split(", ").map(|r| r.split(" [").next().unwrap_or(r).trim()).filter(|r| !r.is_empty()) {
            match roles.iter_mut().find(|(r, _)| r == role) {
                Some((_, names)) if !names.contains(&name) => names.push(name.clone()),
                Some(_) => {}
                None => roles.push((role.to_string(), vec![name.clone()])),
            }
        }
    }
    roles.into_iter().take(40).map(|(role, names)| json!({"role": role, "names": names})).collect()
}

fn album_details(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let Some((kind, id)) = find(input, &artist, &album)? else { return Ok(Value::Null) };
    let master = if kind == "master" { discogs(input, &format!("/masters/{id}"))? } else { None };
    let release_id = match &master {
        Some(m) => m["main_release"].as_i64(),
        None => Some(id),
    };
    let Some(release) = release_id.map(|r| discogs(input, &format!("/releases/{r}"))).transpose()?.flatten() else { return Ok(Value::Null) };
    let top = master.as_ref().unwrap_or(&release);
    let mut out = Map::new();
    let year = top["year"].as_i64().filter(|y| *y > 0);
    // The main release's date, if it's from the original year; else the year.
    let released = release["released"].as_str().filter(|d| year.is_none_or(|y| d.starts_with(&y.to_string())) && !d.starts_with('0'))
        .map(|d| d.trim_end_matches("-00").to_string()).or(year.map(|y| y.to_string()));
    out.insert("released".into(), json!(released));
    if let Some(l) = release["labels"].as_array().and_then(|l| l.first()) {
        out.insert("label".into(), json!(l["name"].as_str().map(clean_name)));
        out.insert("catalogue".into(), json!(l["catno"].as_str().filter(|c| !c.eq_ignore_ascii_case("none"))));
    }
    out.insert("country".into(), json!(release["country"].as_str()));
    if let Some(f) = release["formats"].as_array().and_then(|f| f.first()) {
        let mut format = f["name"].as_str().unwrap_or_default().to_string();
        let desc = strings(&f["descriptions"]);
        if !desc.is_empty() {
            format = format!("{format} ({})", desc.join(", "));
        }
        out.insert("format".into(), json!(format));
    }
    out.insert("genres".into(), json!(strings(&top["genres"])));
    out.insert("styles".into(), json!(strings(&top["styles"])));
    let credits = credits(&release);
    if !credits.is_empty() {
        out.insert("credits".into(), json!(credits));
    }
    let r = &release["community"]["rating"];
    if r["count"].as_u64().unwrap_or(0) >= 5 {
        out.insert("rating".into(), json!({"average": r["average"], "votes": r["count"], "of": 5}));
    }
    out.insert("url".into(), json!(top["uri"].as_str()));
    out.retain(|_, v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()));
    Ok(Value::Object(out))
}

/// Styles ("Big Beat", "Breakbeat") first: they say more than genres ("Electronic").
fn genres(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let Some((kind, id)) = find(input, &artist, &album)? else { return Ok(Value::Null) };
    let Some(v) = discogs(input, &format!("/{kind}s/{id}"))? else { return Ok(Value::Null) };
    let mut names = strings(&v["styles"]);
    names.extend(strings(&v["genres"]));
    names.dedup();
    Ok(if names.is_empty() { Value::Null } else { json!({"genres": names}) })
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "album_details" => album_details(&input),
        "genres" => genres(&input),
        _ => Err("Unknown Discogs operation".into()),
    }
}

include!("../../common/guest.rs");
