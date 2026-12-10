//! Shared radio menus and listener station preferences.

use super::{Catalogue, Plugin};
use crate::{
    commands::Args,
    library::{Db, Library, books::hms},
    parental::{Denied, Profile},
    podcasts,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

pub const CONTINUE_AFTER_MS: u32 = 60_000;

pub fn allows_live(rules: &[Profile]) -> bool {
    rules.iter().all(|rule| rule.allow_remote)
}

pub fn allows_recorded(rules: &[Profile]) -> bool {
    rules.iter().all(Profile::allows_podcasts)
}

pub fn denied_source(
    catalogue: &Catalogue,
    lib: &crate::library::Library,
    url: &str,
    rules: &[Profile],
) -> Option<Denied> {
    if let Some(id) = url.strip_prefix(crate::radio::PREFIX) {
        return if !allows_live(rules) {
            Some(Denied::Remote)
        } else if crate::radio::station(&lib.db, id).is_none() {
            Some(Denied::Station)
        } else {
            None
        };
    }
    let provider = catalogue.source(url);
    let podcast = crate::podcasts::episode_id(url)
        .map(|id| crate::podcasts::episode_source(lib, id).is_none_or(|s| s.1))
        .or_else(|| {
            url.strip_prefix("podcast:show:")
                .map(|key| crate::podcasts::find_show(lib, key).and_then(|id| crate::podcasts::show_title(lib, id)).is_none_or(|s| s.1))
        });
    if podcast.is_some()
        && catalogue
            .get(super::APPLE_PODCASTS)
            .is_none_or(|p| !p.active())
        || super::is_source(url) && provider.is_none_or(|p| !p.active())
    {
        return Some(Denied::Plugin);
    }
    if podcast.is_some() || provider.is_some_and(|p| p.recorded_source(url)) {
        if !allows_recorded(rules) {
            return Some(Denied::Podcasts);
        }
        if rules.iter().any(Profile::blocks_explicit_podcasts)
            && podcast
                .or_else(|| provider.and_then(|p| p.recorded_explicit(url)))
                .unwrap_or(false)
        {
            return Some(Denied::Content);
        }
    } else if (super::is_source(url) || url.starts_with("http://") || url.starts_with("https://"))
        && !allows_live(rules)
    {
        return Some(Denied::Remote);
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Episode {
    pub title: String,
    pub show: String,
    pub published: String,
    pub duration_ms: u32,
    #[serde(default)]
    pub description: String,
    /// The provider's id for the programme, to link back to it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub programme_id: String,
}

impl Episode {
    pub(super) fn from_row(row: &Value) -> Option<Self> {
        let title = row["title"].as_str().filter(|title| !title.is_empty())?;
        let label = |field: &str| row[field].as_str().unwrap_or_default().chars().take(300).collect();
        Some(Self {
            title: title.chars().take(300).collect(),
            show: label("show"),
            published: label("published"),
            duration_ms: Self::duration(row),
            description: label("description"),
            programme_id: label("programme_id"),
        })
    }

    pub(super) fn duration(row: &Value) -> u32 {
        if let Some(ms) = row["duration_ms"].as_u64() {
            return u32::try_from(ms).unwrap_or_default();
        }
        let parsed = row["duration"].as_u64().or_else(|| {
            let clock = row["duration"].as_str()?;
            clock.split(':').try_fold(0u64, |total, part| {
                total.checked_mul(60)?.checked_add(part.parse().ok()?)
            })
        });
        parsed.and_then(|seconds| seconds.checked_mul(1000))
            .and_then(|ms| u32::try_from(ms).ok()).unwrap_or_default()
    }
}

fn position(db: &Db, listener: &str, source: &str) -> (u32, bool) {
    db.read(|conn| conn.query_row(
        "SELECT position_ms, finished FROM radio_progress WHERE listener=?1 AND source=?2",
        params![listener, source], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()).ok().flatten().unwrap_or_default()
}

pub fn resume_ms(db: &Db, listener: &str, source: &str) -> u32 {
    let (offset, finished) = position(db, listener, source);
    if finished { 0 } else { offset }
}

pub fn save_progress(db: &Db, listener: &str, source: &str, offset: u32, duration: u32, listened: u32, ended: bool) {
    let finished = ended || duration > 0 && offset.saturating_add((duration / 33).clamp(15_000, 60_000)) >= duration;
    if let Err(error) = db.write(|conn| conn.execute(
        "INSERT INTO radio_progress(listener, source, position_ms, finished, updated, listened_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(listener,source) DO UPDATE SET position_ms=excluded.position_ms,
           finished=MAX(radio_progress.finished, excluded.finished), updated=excluded.updated,
           listened_ms=COALESCE(radio_progress.listened_ms, radio_progress.position_ms)+excluded.listened_ms",
        params![listener, source, offset, finished, chrono::Utc::now().timestamp(), listened],
    )) {
        tracing::warn!(%error, "saving radio progress");
    }
}

pub(super) fn set_played(db: &Db, listener: &str, source: &str, played: bool) -> Result<(), String> {
    db.write(|conn| {
        if played {
            conn.execute(
                "INSERT INTO radio_progress(listener, source, position_ms, finished, updated, listened_ms) VALUES (?1, ?2, 0, 1, ?3, 0)
                 ON CONFLICT(listener,source) DO UPDATE SET position_ms=0, finished=1, updated=excluded.updated, listened_ms=0",
                params![listener, source, chrono::Utc::now().timestamp()],
            )
        } else {
            conn.execute("DELETE FROM radio_progress WHERE listener=?1 AND source=?2", params![listener, source])
        }
    }).map(|_| ()).map_err(|e| e.to_string())
}

pub(super) fn annotate_progress(db: &Db, listener: &str, episodes: &mut [Value]) {
    for episode in episodes {
        if let Some(source) = episode["url"].as_str() {
            let (offset, finished) = position(db, listener, source);
            episode["position_ms"] = json!(offset);
            episode["finished"] = json!(finished);
        }
    }
}

pub(super) fn in_progress(plugin: &Plugin, db: &Db, listener: &str, hide_explicit: bool) -> Vec<Value> {
    let rows = db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT source, position_ms, updated FROM radio_progress
             WHERE listener=?1 AND finished=0 AND position_ms>0 AND COALESCE(listened_ms,position_ms)>=?2 ORDER BY updated DESC",
        )?;
        stmt.query_map(params![listener, CONTINUE_AFTER_MS], |row| Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?, row.get::<_, i64>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()
    }).unwrap_or_default();
    rows.into_iter().filter_map(|(source, offset, updated)| {
        if !plugin.recorded_source(&source) {
            return None;
        }
        let explicit = plugin.recorded_explicit(&source).unwrap_or(false);
        if hide_explicit && explicit {
            return None;
        }
        let episode = plugin.episode_metadata(&source)?;
        let image = plugin.bbc_episode_artwork(&source);
        Some(json!({"url": source, "title": episode.title, "show": episode.show, "published": episode.published,
            "duration_ms": episode.duration_ms, "description": episode.description, "image": image, "explicit": explicit,
            "position_ms": offset, "updated": updated}))
    }).take(20).collect()
}

fn key(plugin: &Plugin, listener: &str) -> String {
    format!("radio:stations:{}:{listener}", plugin.manifest.id)
}

pub async fn stations(
    plugin: &Arc<Plugin>,
    db: &Db,
    listener: &str,
    all: bool,
    defaults: bool,
) -> Result<Value, String> {
    let personal: Option<BTreeSet<String>> = if listener.is_empty() || defaults {
        None
    } else {
        db.get_setting(&key(plugin, listener))
            .and_then(|data| serde_json::from_str(&data).ok())
    };
    let mut stations = plugin.stations(true).await?;
    for station in &mut stations {
        let selected = match (&personal, station["id"].as_str()) {
            (Some(ids), Some(id)) => ids.contains(id),
            _ => station["server_selected"] == true,
        };
        station["selected"] = json!(selected);
    }
    if !all {
        stations.retain(|row| row["selected"] == true);
    }
    Ok(json!({"count": stations.len(), "stations_loop": stations,
        "personal":personal.is_some(), "can_choose":!listener.is_empty()}))
}

pub async fn save_stations(
    plugin: &Arc<Plugin>,
    db: &Db,
    listener: &str,
    a: &Args,
) -> Result<Value, String> {
    if listener.is_empty() {
        return Err("Sign in or choose a player first".into());
    }
    let key = key(plugin, listener);
    if a.tag("defaults") == Some("1") {
        db.write(|conn| conn.execute("DELETE FROM settings WHERE key=?1", [&key]))
            .map_err(|e| e.to_string())?;
    } else {
        let input = a
            .tags
            .get("ids")
            .ok_or("Choose some stations or use provider defaults")?;
        if input.len() > 65_536 {
            return Err("Too many stations".into());
        }
        let selected: BTreeSet<_> = input
            .split(',')
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        let stations = plugin.stations(true).await?;
        let catalogue: BTreeSet<_> = stations
            .iter()
            .filter_map(|row| row["id"].as_str())
            .collect();
        if selected.iter().any(|id| !catalogue.contains(id.as_str())) {
            return Err("The station list changed. Reopen the station chooser.".into());
        }
        let value = serde_json::to_string(&selected).map_err(|e| e.to_string())?;
        db.write(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES (?1,?2)",
                rusqlite::params![key, value],
            )
        })
        .map_err(|e| e.to_string())?;
    }
    Ok(json!({"ok":true}))
}

pub fn available(catalogue: &Catalogue, rules: &[Profile]) -> bool {
    catalogue.navigation().any(|(p, _)| {
        p.provides_live() && allows_live(rules) || p.provides_recorded() && allows_recorded(rules)
    })
}

pub(super) fn menu_page(title: &str, rows: Vec<Value>, a: &Args) -> Value {
    let offset = a.num(2, 0);
    let count = rows.len();
    let page: Vec<_> = rows.into_iter().skip(offset).take(a.num(3, 200)).collect();
    json!({"count":count,"offset":offset,"item_loop":page,"window":{"text":title,"menustyle":"album"}})
}

fn menu_text(title: &str, caption: &str) -> String {
    let caption = caption.trim();
    if caption.is_empty() {
        title.into()
    } else {
        format!("{title}\n{}", caption.replace('\n', " "))
    }
}

pub(super) fn playable_item(url: &str, title: &str, caption: &str, image: Option<&str>) -> Value {
    let play = json!({"cmd": ["playlist", "play", url, title], "nextWindow": "nowPlaying"});
    let mut row = json!({"text": menu_text(title, caption), "style": "itemplay",
        "actions": {"go": play, "play": play, "add": {"cmd":["playlist","add",url,title]}}});
    if let Some(image) = image {
        row["icon"] = json!(image);
    }
    row
}

pub(super) fn station_item(station: &Value) -> Option<Value> {
    Some(playable_item(station["url"].as_str()?, station["title"].as_str()?,
        station["on_now"].as_str().unwrap_or_default(), station["logo"].as_str()))
}

pub(super) fn programme_item(provider: &str, programme: &super::bbc::Programme) -> Value {
    let caption = programme.synopsis.as_deref().filter(|synopsis| !synopsis.is_empty()).unwrap_or(&programme.network);
    let mut row = json!({"text":menu_text(&programme.title, caption), "actions":{"go":{"cmd":[provider,"items"],
        "params":{"mode":"show","pid":programme.id,"menu":1}}}});
    if let Some(image) = &programme.image {
        row["icon"] = json!(image);
    }
    row
}

fn progress_item(episode: &Value) -> Option<(i64, Value)> {
    let show = episode["show"].as_str().unwrap_or_default();
    let duration = episode["duration_ms"].as_u64().unwrap_or_default();
    let caption = if duration > 0 {
        let left = hms(duration.saturating_sub(episode["position_ms"].as_u64().unwrap_or_default()));
        if show.is_empty() { format!("{left} left") } else { format!("{show}, {left} left") }
    } else { show.to_owned() };
    let row = playable_item(episode["url"].as_str()?, episode["title"].as_str()?, &caption, episode["image"].as_str());
    Some((episode["updated"].as_i64().unwrap_or_default(), row))
}

fn radio_provider_item(id: &str, label: &str) -> Value {
    json!({"text":label, "icon":format!("icons/{id}.png"),
        "actions":{"go":{"cmd":["radio","items"],"params":{"mode":"provider","id":id,"menu":1}}}})
}

async fn live_items(plugin: &Arc<Plugin>, db: &Db, listener: &str, defaults: bool) -> Vec<Value> {
    let response = tokio::time::timeout(Duration::from_secs(3), stations(plugin, db, listener, false, defaults))
        .await.ok().and_then(Result::ok);
    response.as_ref().and_then(|r| r["stations_loop"].as_array())
        .into_iter().flatten().filter_map(station_item).collect()
}

fn append_section(rows: &mut Vec<Value>, title: &str, items: Vec<Value>) {
    if !items.is_empty() {
        rows.push(json!({"text":title,"style":"itemNoAction","action":"none"}));
        rows.extend(items);
    }
}

async fn provider_menu(plugin: &Arc<Plugin>, nav: &super::Navigation, db: &Db, rules: &[Profile], a: &Args) -> Value {
    let id = &plugin.manifest.id;
    let mut rows = Vec::new();
    let recorded = nav.recorded && allows_recorded(rules);
    if recorded && a.tag("display") != Some("vfd") {
        rows.push(json!({"text":"Search","icon":"icons/search.png",
            "input":{"len":1,"help":{"text":nav.search_label}},
            "actions":{"go":{"cmd":[id,"items"],"params":{"mode":"search","search":"__TAGGEDINPUT__","menu":1}}}}));
    }
    if nav.live && allows_live(rules) {
        append_section(&mut rows, "Live stations", live_items(plugin, db, "", true).await);
    }
    if recorded {
        let label = if nav.rss { "Top podcasts" } else { "Browse programmes" };
        rows.push(json!({"text":label,"actions":{"go":{"cmd":[id,"items"],"params":{"mode":"browse","menu":1}}}}));
        if nav.rss {
            rows.push(json!({"text":"Browse by category","icon":"icons/genres.png",
                "actions":{"go":{"cmd":[id,"items"],"params":{"mode":"genres","menu":1}}}}));
        }
    }
    menu_page(&nav.label, rows, a)
}

pub async fn menu(catalogue: &Catalogue, lib: &Library, listener: &str, rules: &[Profile], a: &Args) -> Result<Value, String> {
    let live = allows_live(rules);
    let recorded = allows_recorded(rules);
    let hide = rules.iter().any(Profile::blocks_explicit_podcasts);
    let providers = || catalogue.navigation().filter(|(plugin, _)| {
        plugin.provides_live() && live || plugin.provides_recorded() && recorded
    });

    match a.tag("mode") {
        Some("provider") => {
            let (plugin, nav) = providers().find(|(p, _)| Some(p.manifest.id.as_str()) == a.tag("id"))
                .ok_or("This radio provider is unavailable on this player")?;
            return Ok(provider_menu(plugin, nav, &lib.db, rules, a).await);
        }
        Some(kind @ ("live" | "recorded")) => {
            let title = if kind == "live" { "Live radio" } else { "Recorded programmes" };
            let items = providers().filter(|(p, _)| {
                if kind == "live" { p.provides_live() && live } else { p.provides_recorded() && recorded }
            }).map(|(p, nav)| json!({"text":nav.label,"icon":format!("icons/{}.png",p.manifest.id),
                "actions":{"go":{"cmd":[p.manifest.id,"items"],"params":{"mode":kind,"menu":1}}}})).collect();
            return Ok(menu_page(title, items, a));
        }
        _ => {}
    }

    let listings = futures_util::future::join_all(providers().map(|(plugin, nav)| async move {
        let stations = async {
            if live && nav.live { live_items(plugin, &lib.db, listener, false).await } else { vec![] }
        };
        let subscriptions = async {
            if !recorded || !nav.recorded {
                vec![]
            } else if nav.rss {
                podcasts::shows(lib, listener, true, hide).iter().map(super::rss::show_item).collect()
            } else {
                plugin.programme_subscriptions(&lib.db, listener).await.iter()
                    .filter(|p| !hide || !p.explicit).map(|p| programme_item(&plugin.manifest.id, p)).collect()
            }
        };
        let (stations, subscriptions) = tokio::join!(stations, subscriptions);
        let progress = if !recorded || !nav.recorded {
            vec![]
        } else if nav.rss {
            podcasts::in_progress(lib, listener, hide).iter()
                .map(|e| (e.updated.unwrap_or_default(), super::rss::episode_item(e, true))).collect()
        } else {
            in_progress(plugin, &lib.db, listener, hide).iter().filter_map(progress_item).collect()
        };
        (stations, progress, subscriptions)
    })).await;
    let (mut stations, mut progress, mut subscriptions) = (Vec::new(), Vec::new(), Vec::new());
    for (live_rows, resume_rows, shows) in listings {
        stations.extend(live_rows);
        progress.extend(resume_rows);
        subscriptions.extend(shows);
    }
    progress.sort_by_key(|(updated, _)| std::cmp::Reverse(*updated));
    let mut rows = Vec::new();
    append_section(&mut rows, "Live stations", stations);
    append_section(&mut rows, "Continue listening", progress.into_iter().map(|(_, row)| row).collect());
    append_section(&mut rows, "Subscribed programmes", subscriptions);
    append_section(&mut rows, "Providers", providers().map(|(p, nav)| radio_provider_item(&p.manifest.id, &nav.label)).collect());
    Ok(menu_page("Radio", rows, a))
}
