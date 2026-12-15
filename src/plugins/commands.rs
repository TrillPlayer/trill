use super::Plugin;
use crate::{commands::Args, parental::Profile};
use serde_json::{Value, json};
use std::sync::Arc;

fn string<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

pub async fn dispatch(plugin: &Arc<Plugin>, db: &crate::library::Db, listener: Option<&str>, rules: &[Profile], a: &Args) -> Result<Value, String> {
    let navigation = plugin.manifest.navigation.as_ref().ok_or("Unknown media provider command")?;
    let name = &plugin.manifest.name;
    if !plugin.active() {
        return Ok(json!({"count": 0, "blocked": format!("{name} is disabled.")}));
    }
    let live = matches!((a.p(1), a.tag("mode")), ("stations" | "station_preferences" | "track", _) | ("items", Some("live")));
    let allowed = if live {
        navigation.live && super::radio::allows_live(rules)
    } else {
        navigation.recorded && super::radio::allows_recorded(rules)
    };
    if !allowed {
        return Ok(
            json!({"count": 0, "blocked": format!("{name} is blocked by parental controls.")}),
        );
    }

    let id = &plugin.manifest.id;
    let listener = listener.unwrap_or_default();
    let hide = rules.iter().any(Profile::blocks_explicit_podcasts);
    let permitted = |item: &Value| !hide || item["explicit"] != true;
    let episode_item = |value: &Value| super::radio::playable_item(string(value, "url"), string(value, "title"),
        string(value, "published"), value["image"].as_str());
    let menu = |title: &str, items: Vec<Value>| super::radio::menu_page(title, items, a);
    match (a.p(1), a.tag("mode")) {
        ("archive", _) | ("schedule", _) => {
            let pid = a.tag("pid").or_else(|| a.tag("id")).ok_or("Missing programme or station")?;
            let mut response = plugin.programme_episodes(db, a.p(1), pid, a.tag("date"), a.num(2, 0)).await?;
            if let Some(items) = response["episodes_loop"].as_array_mut() {
                items.retain(permitted);
                super::radio::annotate_progress(db, listener, items);
                response["count"] = json!(items.len());
            }
            response["subscribed"] = json!(super::bbc::subscriptions(db, id, listener).iter().any(|p| p.id == pid));
            Ok(response)
        }
        ("subscriptions", _) => {
            let mut programmes = plugin.programme_subscriptions(db, listener).await;
            programmes.retain(|p| !hide || !p.explicit);
            Ok(json!({"shows_loop":programmes}))
        }
        ("inprogress", _) => Ok(json!({"episodes":super::radio::in_progress(plugin, db, listener, hide)})),
        ("played", _) => {
            if listener.is_empty() {
                return Err("Sign in or choose a player first".into());
            }
            let source = a.tag("url").filter(|url| plugin.recorded_source(url)
                && plugin.episode_metadata(url).is_some()).ok_or("Unknown episode")?;
            if hide && plugin.recorded_explicit(source) == Some(true) {
                return Err("This episode is blocked by parental controls.".into());
            }
            super::radio::set_played(db, listener, source, a.tag("played") != Some("0"))?;
            Ok(json!({"ok":true}))
        }
        ("programme_art", _) => {
            let pid = a.tag("pid").ok_or("Missing programme ID")?;
            Ok(json!({"image": plugin.bbc_programme_art(pid).await}))
        }
        ("programme_info", _) => {
            let pid = a.tag("pid").ok_or("Missing programme ID")?;
            let info = plugin.programme_info(pid).await.filter(|p| !hide || !p.explicit);
            Ok(json!({"programme":info}))
        }
        ("subscribe", _) | ("unsubscribe", _) => {
            let pid = a.tag("pid").ok_or("Choose a BBC programme")?;
            super::bbc::update(db, id, listener, pid, a.tag("title").unwrap_or(pid), a.p(1) == "subscribe")?;
            Ok(json!({"ok":true}))
        }
        ("stations", _) => {
            super::radio::stations(plugin, db, listener, a.tag("all") == Some("1"), a.tag("defaults") == Some("1")).await
        }
        ("station_preferences", _) => {
            super::radio::save_stations(plugin, db, listener, a).await
        }
        ("track", _) => {
            Ok(json!({"track": plugin.track(a.tag("id").ok_or("Missing station ID")?).await}))
        }
        ("search", _) => {
            let mut shows = plugin.shows(a.tag("term").unwrap_or_default()).await?;
            shows.retain(permitted);
            Ok(json!({"count": shows.len(), "shows_loop": shows}))
        }
        ("browse", _) => {
            let mut shelves = plugin.programme_shelves().await?;
            for shelf in &mut shelves {
                if let Some(shows) = shelf["shows"].as_array_mut() { shows.retain(permitted); }
            }
            shelves.retain(|shelf| shelf["shows"].as_array().is_some_and(|shows| !shows.is_empty()));
            Ok(json!({"shelves":shelves}))
        }
        ("episodes", _) => {
            let (title, mut episodes) = plugin
                .episodes(db, a.tag("pid").ok_or("Missing programme ID")?)
                .await?;
            episodes.retain(permitted);
            super::radio::annotate_progress(db, listener, &mut episodes);
            Ok(json!({"title": title, "count": episodes.len(), "episodes_loop": episodes}))
        }
        ("items", Some("live")) => {
            let stations = super::radio::stations(plugin, db, listener, false, false).await?;
            let items = stations["stations_loop"].as_array().into_iter().flatten()
                .filter_map(super::radio::station_item).collect();
            Ok(menu(name, items))
        }
        ("items", Some("recorded")) => Ok(menu(name, vec![json!({
                "text": "Search", "icon": "icons/search.png",
                "input": {"len": 1, "help": {"text": navigation.search_label}},
                "actions": {"go": {"cmd": [id, "items"], "params": {"mode": "search", "search": "__TAGGEDINPUT__", "menu": 1}}}
            }), json!({"text":"My programmes", "actions":{"go":{"cmd":[id,"items"],"params":{"mode":"subscriptions","menu":1}}}}),
                json!({"text":"Browse programmes", "actions":{"go":{"cmd":[id,"items"],"params":{"mode":"browse","menu":1}}}}),
        ])),
        ("items", Some("browse")) => {
            let shelves = plugin.programme_shelves().await?;
            let items = shelves.iter().flat_map(|shelf| shelf["shows"].as_array().into_iter().flatten())
                .filter(|show| permitted(show))
                .map(|show| json!({"text": show["title"], "icon": crate::jive::remote_icon(show["image"].as_str().unwrap_or_default()), "actions":{"go":{"cmd":[id,"items"],
                    "params":{"mode":"show","pid":show["id"],"menu":1}}}})).collect();
            Ok(menu(name, items))
        }
        ("items", Some("search")) => {
            let results = tokio::time::timeout(std::time::Duration::from_secs(3), plugin.shows(a.tag("search").unwrap_or_default()))
                .await.map_err(|_| "BBC search timed out")??;
            let items = results.iter().filter(|show| permitted(show)).map(|show| {
                let mut row = json!({
                    "text": format!("{}\n{}", string(show, "title"), string(show, "network")),
                    "actions": {"go": {"cmd": [id, "items"], "params": {"mode": "show", "pid": show["id"], "menu": 1}}}
                });
                if let Some(image) = show["image"].as_str() {
                    row["icon"] = json!(crate::jive::remote_icon(image));
                }
                row
            }).collect();
            Ok(menu(name, items))
        }
        ("items", Some("show")) => {
            let pid = a.tag("pid").ok_or("Missing programme ID")?;
            let (info, schedule) = tokio::join!(plugin.programme_info(pid), plugin.programme_episodes(db, "archive", pid, None, 0));
            let info = info.filter(|p| !hide || !p.explicit);
            let archive = schedule.ok().filter(|page| page["count"].as_u64().unwrap_or(0) > 0);
            let (title, episodes) = match archive {
                Some(mut page) => (string(&page, "title").to_owned(),
                    page["episodes_loop"].take().as_array_mut().map(std::mem::take).unwrap_or_default()),
                None => plugin.episodes(db, pid).await.or_else(|error| {
                    if let Some(info) = &info { Ok((info.title.clone(), Vec::new())) } else { Err(error) }
                })?,
            };
            let title = info.as_ref().map_or(title.as_str(), |p| p.title.as_str());
            let mut rows = Vec::new();
            if !listener.is_empty() {
                let subscribed = super::bbc::subscriptions(db, id, listener).iter().any(|p| p.id == pid);
                let (label, action) = if subscribed { ("Unsubscribe", "unsubscribe") } else { ("Subscribe", "subscribe") };
                rows.push(json!({"text":label,"actions":{"go":{"cmd":[id,action],"params":{"pid":pid,"title":title},"nextWindow":"parent"}}}));
            }
            if let Some(synopsis) = info.as_ref().and_then(|p| p.synopsis.as_deref()).filter(|s| !s.is_empty()) {
                rows.push(json!({"text":synopsis, "style":"itemNoAction","action":"none"}));
            }
            let start = rows.len();
            rows.extend(episodes.iter().filter(|e| permitted(e)).take(100).map(episode_item));
            if rows.len() == start {
                rows.push(json!({"text":"No episodes available","style":"itemNoAction","action":"none"}));
            }
            Ok(menu(title, rows))
        }
        ("items", Some("subscriptions")) => Ok(menu("My programmes", plugin.programme_subscriptions(db, listener).await.iter()
            .filter(|p| !hide || !p.explicit).map(|p| super::radio::programme_item(id, p)).collect())),
        _ => Err("Unknown media provider command".into()),
    }
}
