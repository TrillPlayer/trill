//! Open Opus for Trill: a composer's best-known works, the ones Open Opus's
//! editors mark popular and recommended. No key needed.

use serde_json::{Value, json};

const SERVICE: &str = "Open Opus";
const MONTH: u32 = 30 * 86400;

fn flag(v: &Value) -> bool {
    v.as_str() == Some("1") || v.as_bool() == Some(true) || v.as_i64() == Some(1)
}

/// Open Opus's id for a composer: one whose full name, or surname alone
/// ("Grieg"), is the artist's name or one of their other names.
fn composer_id(input: &Value) -> Result<Option<String>, String> {
    let name = input_text(input, "artist");
    let aliases: Vec<String> = input["aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    let wanted: Vec<String> = std::iter::once(&name).chain(&aliases).map(|n| fold(n)).filter(|n| !n.is_empty()).collect();
    let Some(surname) = fold(&name).rsplit(' ').next().map(str::to_string).filter(|s| s.len() >= 3) else { return Ok(None) };
    let Some(found) = get_json(&format!("https://api.openopus.org/composer/list/search/{}.json", enc(&surname)), MONTH)? else { return Ok(None) };
    Ok(found["composers"].as_array().into_iter().flatten()
        .find(|c| ["complete_name", "name"].iter().any(|k| c[*k].as_str().is_some_and(|n| wanted.contains(&fold(n)))))
        .and_then(|c| c["id"].as_str().map(str::to_string).or_else(|| c["id"].as_i64().map(|i| i.to_string()))))
}

/// Their popular and recommended works, popular and recommended first.
fn best_tracks(input: &Value) -> Result<Value, String> {
    let Some(id) = composer_id(input)? else { return Ok(Value::Null) };
    let Some(v) = get_json(&format!("https://api.openopus.org/work/list/composer/{id}/genre/all.json"), MONTH)? else { return Ok(Value::Null) };
    let mut works: Vec<(u8, String)> = v["works"].as_array().into_iter().flatten().filter_map(|w| {
        let rank = match (flag(&w["popular"]), flag(&w["recommended"])) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            _ => return None,
        };
        let title = w["title"].as_str()?.trim();
        let subtitle = w["subtitle"].as_str().map(str::trim).filter(|s| !s.is_empty());
        Some((rank, subtitle.map_or_else(|| title.to_string(), |s| format!("{title}, {s}"))))
    }).collect();
    if works.is_empty() {
        return Ok(Value::Null);
    }
    works.sort_by_key(|w| w.0);
    Ok(json!({"tracks": works.into_iter().take(40).map(|(rank, title)| json!({"title": title, "popular": rank < 2})).collect::<Vec<_>>()}))
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "best_tracks" => best_tracks(&input),
        _ => Err("Unknown Open Opus operation".into()),
    }
}

include!("../../common/guest.rs");
