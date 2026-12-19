//! Native RSS subscriptions, progress, and playback, with optional Apple discovery.
use super::{APPLE_PODCASTS, Plugin};
use crate::{commands::Args, parental::Profile, podcasts as pc, queue::Item, server::Server};
use serde_json::{Value, json};
use std::sync::Arc;

fn err(message: impl Into<String>) -> Result<Value, String> {
    Err(message.into())
}

fn directory_results(provider: &Plugin, rows: Value, hide_explicit: bool) -> Value {
    let rows: Vec<_> = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            if hide_explicit && row["explicit"] == true {
                return None;
            }
            let mut row = row.clone();
            provider.filter_artwork(&mut row, "image");
            Some(row)
        })
        .collect();
    json!({"count": rows.len(), "results": rows})
}

pub(super) fn episode_item(e: &pc::Episode, with_show: bool) -> Value {
    let play = |id: i64, mode: &str| json!({"cmd": [APPLE_PODCASTS, "play"], "params": {"id": id.to_string(), "mode": mode}, "nextWindow": "nowPlaying"});
    let when = chrono::DateTime::from_timestamp(e.published, 0)
        .map(|d| d.format("%-d %b %Y").to_string())
        .unwrap_or_default();
    let left = match e.position_ms {
        Some(p) if p > 0 && !e.finished => format!(
            ", {} left",
            crate::library::books::hms(e.duration_ms.saturating_sub(p))
        ),
        _ if e.finished => ", played".into(),
        _ => String::new(),
    };
    let second = if with_show {
        format!("{}{left}", e.show)
    } else {
        format!("{when}{left}")
    };
    let mut it = json!({"text": format!("{}\n{second}", e.title), "style": "itemplay",
        "actions": {"go": play(e.id, "play"), "play": play(e.id, "play"), "add": {"cmd": [APPLE_PODCASTS, "play"], "params": {"id": e.id.to_string(), "mode": "add"}}}});
    if let Some(i) = &e.image {
        it["icon"] = json!(crate::jive::remote_icon(i));
    }
    it
}

/// Find Apple's ids for shows added by feed address or before ids were kept,
/// once per run, then move favourites onto the lasting keys.
fn backfill_apple_ids(server: &Arc<Server>, provider: &Arc<Plugin>) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let (server, provider) = (server.clone(), provider.clone());
    tokio::spawn(async move {
        let lib = server.lib.clone();
        for (id, title, feed) in pc::shows_without_apple_id(&lib) {
            let Ok(rows) = provider
                .call(json!({"operation":"search","country":server.cfg.podcasts.country,"term":title,"hide_explicit":false}))
                .await
            else {
                continue;
            };
            let found = rows.as_array().into_iter().flatten().find(|row| row["feed_url"].as_str() == Some(feed.as_str()));
            if let Some(apple) = found.and_then(|row| row["apple_id"].as_str()) {
                pc::set_apple_id(&lib, id, apple);
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        let mut changed = false;
        for favourite in server.state.lock().favorites.iter_mut() {
            let Some(old) = favourite.url.strip_prefix("podcast:show:") else { continue };
            if let Some(key) = pc::find_show(&lib, old).and_then(|id| pc::show_key(&lib, id)).filter(|key| key != old) {
                favourite.url = format!("podcast:show:{key}");
                changed = true;
            }
        }
        if changed {
            server.mark_dirty();
        }
    });
}

pub(super) fn show_item(s: &pc::Show) -> Value {
    let second = if s.new_episodes > 0 { format!("{} new", s.new_episodes) } else { s.author.clone() };
    let mut it = json!({"text": format!("{}\n{second}", s.title),
        "actions": {"go": {"cmd": [APPLE_PODCASTS, "items"], "params": {"mode": "episodes", "id": s.key, "menu": 1}}}});
    if let Some(i) = &s.image {
        it["icon"] = json!(crate::jive::remote_icon(i));
    }
    it
}

/// Podcasts, per player:
///   `podcasts genres` | `podcasts chart [genre:<id>]` | `podcasts search term:`
///   `podcasts subscribe url:|apple_id: [explicit:1]` | `podcasts unsubscribe id:`
///   `podcasts shows` (this player's subscriptions) | `podcasts episodes id:`
///   `podcasts inprogress` | `podcasts play id:<episode> [mode:play|add|insert] [restart:1]`
///   `podcasts played id:<episode> played:0|1`
/// Players whose rules block explicit content never see explicit shows or
/// episodes; players and callers with podcasts disabled see none.
pub(crate) async fn dispatch(
    server: &Arc<Server>,
    lib: &Arc<crate::library::Library>,
    pid: Option<&str>,
    who: Option<&str>,
    rules: &[Profile],
    a: &Args,
) -> Result<Value, String> {
    let apple = server.plugins.get(APPLE_PODCASTS).filter(|provider| provider.active());
    if a.p(0) == APPLE_PODCASTS && apple.is_none() {
        if matches!(
            a.p(1),
            "play" | "played" | "open" | "subscribe" | "unsubscribe"
        ) {
            return err("Apple Podcasts is disabled.");
        }
        return Ok(
            json!({"count":0,"shows":[],"episodes":[],"results":[],"blocked":"Apple Podcasts is disabled."}),
        );
    }
    let provider = || apple.as_ref().ok_or("Apple Podcasts discovery is disabled");
    if rules.iter().any(|p| !p.allows_podcasts()) {
        if matches!(
            a.p(1),
            "play" | "played" | "open" | "subscribe" | "unsubscribe"
        ) {
            return err(crate::parental::Denied::Podcasts.message());
        }
        return Ok(
            json!({"count": 0, "shows": [], "episodes": [], "results": [], "blocked": "Podcasts aren't allowed on this player."}),
        );
    }
    let hide = rules.iter().any(Profile::blocks_explicit_podcasts);
    // Subscriptions and progress belong to the listener (see users.rs);
    // `pid` is the player, for parental rules and playback.
    let player = who.unwrap_or("").to_string();
    let need_player = || {
        if player.is_empty() {
            Err("choose a player first".to_string())
        } else {
            Ok(())
        }
    };
    let ep_id = || {
        a.tag("id")
            .and_then(|i| i.parse::<i64>().ok())
            .ok_or_else(|| "missing id".to_string())
    };
    // A show by its key, fetching it if it's new to this server (a link or
    // favourite from elsewhere). Old local ids still work.
    let show_id = || async {
        let key = a.tag("id").ok_or("missing id")?;
        if let Some(id) = pc::find_show(lib, key) {
            return Ok::<i64, String>(id);
        }
        if let Some(apple) = key.strip_prefix("id").and_then(pc::apple_id) {
            let show = provider()?.call(json!({"operation":"lookup","id":apple,"country":server.cfg.podcasts.country})).await?;
            if hide && show["explicit"] == true {
                return Err("Explicit podcasts aren't allowed on this player.".into());
            }
            let id = pc::ensure(lib, show["feed_url"].as_str().ok_or("Couldn't find that show")?, show["explicit"] == true).await?;
            pc::set_apple_id(lib, id, apple);
            return Ok(id);
        }
        if let Some(feed) = key.strip_prefix("feed:").filter(|f| f.starts_with("https://") || f.starts_with("http://")) {
            return pc::ensure(lib, feed, false).await;
        }
        Err("Unknown podcast".into())
    };
    let keyed = |id: i64| json!({"id": id, "key": pc::show_key(lib, id)});
    if let Some(apple) = &apple {
        backfill_apple_ids(server, apple);
    }
    match a.p(1) {
        "genres" => Ok(json!({"genres": provider()?.call(json!({"operation":"genres"})).await?})),
        "chart" => {
            let provider = provider()?;
            let rows = provider.call(json!({"operation":"chart","country":server.cfg.podcasts.country,"genre":a.tag_u32("genre")})).await?;
            Ok(directory_results(provider, rows, hide))
        }
        "search" => {
            let provider = provider()?;
            let rows = provider
                .call(
                    json!({"operation":"search","country":server.cfg.podcasts.country,
                "term":a.tag("term").unwrap_or(""),"hide_explicit":hide}),
                )
                .await?;
            Ok(directory_results(provider, rows, hide))
        }
        "open" => {
            let url = a.tag("url").ok_or("missing url")?;
            let explicit = a.tag("explicit") == Some("1");
            if hide && explicit {
                return err("Explicit podcasts aren't allowed on this player.");
            }
            let id = pc::ensure(lib, url, explicit).await?;
            if let Some(apple) = a.tag("apple_id") {
                pc::set_apple_id(lib, id, apple);
            }
            if hide && pc::show_title(lib, id).is_some_and(|(_, explicit)| explicit) {
                return err("Explicit podcasts aren't allowed on this player.");
            }
            Ok(keyed(id))
        }
        "subscribe" if a.tag("id").is_some() => {
            // A show by its key.
            need_player()?;
            let id = show_id().await?;
            let (_, explicit) = pc::show_title(lib, id).ok_or("Unknown podcast")?;
            if hide && explicit {
                return err("Explicit podcasts aren't allowed on this player.");
            }
            let now = chrono::Utc::now().timestamp();
            lib.db
                .write(|c| c.execute("INSERT OR IGNORE INTO podcast_subs(player, podcast_id, added) VALUES(?1, ?2, ?3)", rusqlite::params![player, id, now]))
                .map_err(|e| e.to_string())?;
            Ok(keyed(id))
        }
        "subscribe" => {
            need_player()?;
            let (url, explicit) = match (a.tag("url"), a.tag("apple_id")) {
                (Some(u), _) => (u.to_string(), a.tag("explicit") == Some("1")),
                (None, Some(id)) => {
                    let show = provider()?.call(json!({"operation":"lookup","id":id,"country":server.cfg.podcasts.country})).await?;
                    let url = show["feed_url"].as_str().ok_or("Couldn't find that show")?;
                    (url.to_owned(), show["explicit"] == true)
                }
                _ => return err("missing url"),
            };
            if hide && explicit {
                return err("Explicit podcasts aren't allowed on this player.");
            }
            let id = pc::ensure(lib, &url, explicit).await?;
            if hide && pc::show_title(lib, id).is_some_and(|(_, explicit)| explicit) {
                return err("Explicit podcasts aren't allowed on this player.");
            }
            let id = pc::subscribe(lib, &player, &url, explicit).await?;
            if let Some(apple) = a.tag("apple_id") {
                pc::set_apple_id(lib, id, apple);
            }
            Ok(keyed(id))
        }
        "unsubscribe" => {
            need_player()?;
            pc::unsubscribe(lib, &player, show_id().await?);
            Ok(json!({}))
        }
        // Menus for Squeezebox apps and controllers.
        "items" if a.tag("mode") == Some("genres") => {
            let genres = provider()?.call(json!({"operation":"genres"})).await?;
            let rows = genres.as_array().into_iter().flatten().map(|genre| json!({
                "text":genre["name"], "actions":{"go":{"cmd":[APPLE_PODCASTS,"items"],
                    "params":{"menu":1,"mode":"browse","genre":genre["id"]}}}
            })).collect();
            Ok(super::radio::menu_page("Podcast categories", rows, a))
        }
        "items" if matches!(a.tag("mode"), Some("search" | "browse")) => {
            let provider = provider()?;
            let input = if a.tag("mode") == Some("search") {
                json!({"operation":"search","country":server.cfg.podcasts.country,
                    "term":a.tag("search").unwrap_or_default(),"hide_explicit":hide})
            } else {
                json!({"operation":"chart","country":server.cfg.podcasts.country,"genre":a.tag_u32("genre")})
            };
            let result = directory_results(provider, provider.call(input).await?, hide);
            let rows: Vec<_> = result["results"].as_array().into_iter().flatten().map(|show| {
                json!({"text": show["title"], "icon": crate::jive::remote_icon(show["image"].as_str().unwrap_or_default()), "actions":{"go":{"cmd":[APPLE_PODCASTS, "items"],
                    "params":{"mode":"feed","apple_id":show["apple_id"],"menu":1}}}})
            }).collect();
            Ok(super::radio::menu_page("Apple Podcasts", rows, a))
        }
        "items" => {
            let (items, title): (Vec<Value>, String) = match a.tag("mode") {
                Some("inprogress") => (pc::in_progress(lib, &player, hide).iter().map(|e| episode_item(e, true)).collect(), "Continue listening".into()),
                Some("episodes" | "feed") => {
                    let id = if a.tag("mode") == Some("feed") {
                        let show = provider()?.call(json!({"operation":"lookup","id":a.tag("apple_id").ok_or("Missing show")?,
                            "country":server.cfg.podcasts.country})).await?;
                        if hide && show["explicit"] == true {
                            return err("Explicit podcasts aren't allowed on this player.");
                        }
                        let id = pc::ensure(lib, show["feed_url"].as_str().ok_or("Couldn't find that show")?, show["explicit"] == true).await?;
                        if let Some(apple) = a.tag("apple_id") {
                            pc::set_apple_id(lib, id, apple);
                        }
                        id
                    } else { show_id().await? };
                    pc::refresh(lib, id, 3600).await;
                    let title = pc::shows(lib, &player, false, hide).into_iter().find(|s| s.id == id).map(|s| s.title).unwrap_or_default();
                    (pc::episodes(lib, &player, id, hide, 100).iter().map(|e| episode_item(e, false)).collect(), title)
                }
                _ => (
                    pc::shows(lib, &player, true, hide)
                        .iter()
                        .map(show_item)
                        .collect(),
                    "Podcasts".into(),
                ),
            };
            // "Continue listening" heads the list of shows.
            let mut items = items;
            if !matches!(a.tag("mode"), Some("inprogress" | "episodes" | "feed"))
                && !pc::in_progress(lib, &player, hide).is_empty()
            {
                items.insert(0, json!({"text": "Continue listening", "icon": "icons/continue.png",
                    "actions": {"go": {"cmd": [APPLE_PODCASTS, "items"], "params": {"mode": "inprogress", "menu": 1}}}}));
            }
            if a.tag("mode") == Some("recorded") {
                items.insert(0, json!({"text":"Browse Apple Podcasts",
                    "actions":{"go":{"cmd":[APPLE_PODCASTS,"items"],"params":{"mode":"browse","menu":1}}}}));
                items.insert(0, json!({"text":"Search","icon":"icons/search.png",
                    "input":{"len":1,"help":{"text":"Find an Apple podcast"}},
                    "actions":{"go":{"cmd":[APPLE_PODCASTS,"items"],"params":{"mode":"search","search":"__TAGGEDINPUT__","menu":1}}}}));
            }
            let empty = match a.tag("mode") {
                Some("inprogress") => "Nothing under way",
                Some("episodes") => "No episodes",
                _ => "No podcasts yet: subscribe in the web app",
            };
            let items = if items.is_empty() {
                vec![json!({"text": empty, "style": "itemNoAction", "action": "none"})]
            } else {
                items
            };
            let (start, count) = (a.num(2, 0), a.num(3, 200));
            let total = items.len();
            let page: Vec<Value> = items.into_iter().skip(start).take(count).collect();
            Ok(
                json!({"count": total, "offset": start, "item_loop": page, "window": {"menustyle": "album", "text": title}}),
            )
        }
        "shows" => {
            let shows = pc::shows(lib, &player, true, hide);
            Ok(json!({"count": shows.len(), "shows": shows}))
        }
        "episodes" => {
            let id = show_id().await?;
            pc::refresh(lib, id, 3600).await;
            let show = pc::shows(lib, &player, false, hide)
                .into_iter()
                .find(|s| s.id == id)
                .ok_or("not available on this player")?;
            let eps = pc::episodes(lib, &player, id, hide, 300);
            Ok(json!({"show": show, "count": eps.len(), "episodes": eps}))
        }
        "inprogress" => {
            let eps = pc::in_progress(lib, &player, hide);
            Ok(json!({"count": eps.len(), "episodes": eps}))
        }
        "played" => {
            need_player()?;
            pc::set_played(lib, &player, ep_id()?, a.tag("played") != Some("0"));
            Ok(json!({}))
        }
        "play" => {
            need_player()?;
            let ep = ep_id()?;
            let (_, explicit, title, _, _) =
                pc::episode_source(lib, ep).ok_or("unknown episode")?;
            if hide && explicit {
                return err("Explicit podcasts aren't allowed on this player.");
            }
            let item = Item::Url {
                url: format!("podcast:ep:{ep}"),
                title,
            };
            let resume = if a.tag("restart") == Some("1") {
                0
            } else {
                pc::resume_ms(lib, &player, ep)
            };
            let mode = a.tag("mode").unwrap_or("play").to_string();
            let revision = a.tag("queue_revision").map(str::to_owned);
            let p2 = pid.ok_or("choose a player first")?.to_string();
            server
                .call(move |c| -> Result<Value, String> {
                    match mode.as_str() {
                        "add" => {
                            c.queue_add(&p2, vec![item])?;
                        }
                        "insert" => {
                            c.queue_insert(&p2, vec![item])?;
                        }
                        _ => {
                            c.check_revision(&p2, revision.as_deref())?;
                            c.queue_load_at(&p2, vec![item], 0, true, resume)?;
                        }
                    }
                    Ok(json!({"resumed_ms": resume}))
                })
                .await
        }
        _ => err("unknown podcasts command"),
    }
}
