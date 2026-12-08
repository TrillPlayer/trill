//! Host-side BBC session storage and per-listener programme subscriptions.

mod account;
pub(super) use account::Account;

use super::Plugin;
use crate::library::Db;
use futures_util::{StreamExt, stream};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

pub(super) const CATCHUP: &str = "plugin:bbc:catchup:";
fn episode_art_key(provider: &str) -> String {
    format!("{provider}:episode-art:")
}

pub(super) fn valid_pid(pid: &str) -> bool {
    (1..=24).contains(&pid.len()) && pid.bytes().all(|c| c.is_ascii_alphanumeric())
}

impl Plugin {
    pub async fn sign_in_bbc(&self, email: &str, password: &str) -> Result<(), String> {
        if !self.active() {
            return Err("Enable BBC Sounds before signing in".into());
        }
        let account = self.bbc_session.as_ref().ok_or("Unknown BBC plugin")?;
        account.sign_in(email, password).await
    }

    pub async fn sign_out_bbc(&self) -> Result<(), String> {
        let account = self.bbc_session.as_ref().ok_or("Unknown BBC plugin")?;
        account.sign_out().await
    }

    pub(super) async fn bbc_cookie(
        &self,
        url: &reqwest::Url,
    ) -> Option<reqwest::header::HeaderValue> {
        let account = self.bbc_session.as_ref()?;
        if url.host_str() != Some("rms.api.bbc.co.uk")
            || !matches!(url.path(), "/v2/programmes/playable")
                && !url.path().starts_with("/v2/experience/inline/schedules/")
        {
            return None;
        }
        account.access_cookie(url).await
    }

    pub(super) async fn programme_episodes(
        self: &Arc<Self>,
        db: &Db,
        operation: &str,
        id: &str,
        date: Option<&str>,
        offset: usize,
    ) -> Result<Value, String> {
        if self.manifest.id != "bbc" && operation == "archive" {
            let (title, episodes) = self.episodes(db, id).await?;
            return Ok(
                json!({"title":title, "count":episodes.len(), "episodes_loop": episodes, "more":false}),
            );
        }
        let answer = self
            .call(json!({"operation":operation,"id":id,"date":date,"offset":offset}))
            .await?;
        let mut items: Vec<_> = answer["episodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let mut row = row.clone();
                row["url"] = if self.manifest.id == "bbc" {
                    let pid = row["vpid"].as_str().filter(|pid| valid_pid(pid))?;
                    json!(format!("{CATCHUP}{pid}"))
                } else {
                    json!(self.episode_source(row["url"].as_str()?)?)
                };
                self.filter_artwork(&mut row, "image");
                if row["show"].as_str().is_none_or(str::is_empty) {
                    row["show"] = answer["title"].clone();
                }
                if let (Some(title), Some(show)) = (row["title"].as_str(), row["show"].as_str()) {
                    row["title"] = json!(crate::podcasts::without_show(title, show));
                }
                if operation == "archive" && !row["programme_id"].as_str().is_some_and(valid_pid) {
                    row["programme_id"] = json!(id);
                }
                Some(row)
            })
            .collect();
        let missing: HashSet<_> = items
            .iter()
            .filter(|row| {
                row["image"].is_null()
                    && row["url"]
                        .as_str()
                        .and_then(|url| self.bbc_episode_artwork(url))
                        .is_none()
            })
            .filter_map(|row| {
                row["programme_id"]
                    .as_str()
                    .filter(|id| valid_pid(id))
                    .map(str::to_owned)
            })
            .collect();
        let mut art = stream::iter(missing)
            .map(|id| async move {
                let image = self.bbc_programme_art(&id).await;
                (id, image)
            })
            .buffer_unordered(4);
        let mut backups = HashMap::new();
        let _ = tokio::time::timeout(Duration::from_millis(1500), async {
            while let Some((id, image)) = art.next().await {
                if let Some(image) = image {
                    backups.insert(id, image);
                }
            }
        })
        .await;
        for row in &mut items {
            row["programme_image"] =
                json!(row["programme_id"].as_str().and_then(|id| backups.get(id)));
        }
        self.remember_bbc_episode_art(db, &mut items);
        Ok(
            json!({"title":answer["title"],"episodes_loop":items,"count":items.len(),"more":answer["more"]}),
        )
    }

    pub fn bbc_episode_artwork(&self, source: &str) -> Option<String> {
        self.bbc_episode_images
            .lock()
            .get(source)
            .and_then(|art| art.url.clone())
    }

    pub fn recorded_explicit(&self, source: &str) -> Option<bool> {
        self.bbc_episode_images
            .lock()
            .get(source)
            .and_then(|row| row.explicit)
    }

    pub fn episode_metadata(&self, source: &str) -> Option<super::radio::Episode> {
        self.bbc_episode_images.lock().get(source)?.metadata.clone()
    }

    pub fn needs_bbc_episode_artwork(&self, source: &str) -> bool {
        self.manifest.id == "bbc"
            && source.starts_with(CATCHUP)
            && self.bbc_episode_artwork(source).is_none()
    }

    pub async fn recover_bbc_episode_art(self: &Arc<Self>, db: &Db, source: &str) -> bool {
        let Some(pid) = source.strip_prefix(CATCHUP).filter(|pid| valid_pid(pid)) else {
            return false;
        };
        if self.bbc_episode_artwork(source).is_some() {
            return false;
        }
        let Ok(mut artwork) = self
            .call(json!({"operation": "episode_art", "id": pid}))
            .await
        else {
            return false;
        };
        if !artwork.is_object() {
            return false;
        }
        artwork["url"] = json!(source);
        self.remember_bbc_episode_art(db, std::slice::from_mut(&mut artwork));
        artwork["image"].is_string()
    }

    pub(super) fn remember_bbc_episode_art(&self, db: &Db, rows: &mut [Value]) {
        let candidates: Vec<_> = rows
            .iter()
            .filter_map(|row| {
                let source = row["url"].as_str()?;
                let episode = self.media_url(&row["image"]);
                let is_episode = episode.is_some();
                let image = episode.or_else(|| self.media_url(&row["programme_image"]));
                let explicit = row["explicit"].as_bool();
                let metadata = super::radio::Episode::from_row(row);
                if image.is_none() && explicit.is_none() && metadata.is_none() {
                    return None;
                }
                Some((
                    source,
                    EpisodeArt {
                        url: image.map(String::from),
                        episode: is_episode,
                        explicit,
                        metadata,
                    },
                ))
            })
            .collect();
        let changed = {
            let known = self.bbc_episode_images.lock();
            candidates
                .iter()
                .any(|(source, art)| art.replaces(known.get(*source)))
        };
        if changed {
            if let Err(error) = db.write(|conn| {
                let mut known = self.bbc_episode_images.lock();
                let tx = conn.transaction()?;
                let mut changes = Vec::new();
                for (source, art) in &candidates {
                    if let Some(art) = art.updated(known.get(*source)) {
                        tx.execute(
                            "INSERT INTO settings(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                            params![format!("{}{source}", episode_art_key(&self.manifest.id)), serde_json::to_string(&art).expect("serializable artwork")],
                        )?;
                        changes.push(((*source).to_string(), art));
                    }
                }
                tx.commit()?;
                known.extend(changes);
                Ok(())
            }) {
                tracing::warn!(%error, "saving BBC episode artwork");
            }
        }
        for row in rows {
            row["duration_ms"] = json!(super::radio::Episode::duration(row));
            if let Some(explicit) = row["url"].as_str().and_then(|source| self.recorded_explicit(source)) {
                row["explicit"] = json!(explicit);
            }
            row["image"] = json!(
                row["url"]
                    .as_str()
                    .and_then(|url| self.bbc_episode_artwork(url))
                    .or_else(|| self
                        .media_url(&row["image"])
                        .or_else(|| self.media_url(&row["programme_image"]))
                        .map(String::from))
            );
        }
    }

    pub(super) async fn bbc_programme_art(self: &Arc<Self>, id: &str) -> Option<String> {
        if !valid_pid(id) {
            return None;
        }
        let art = self
            .call(json!({"operation": "programme_art", "id": id}))
            .await
            .ok()?;
        self.media_url(&art).map(String::from)
    }

    pub(super) async fn programme_info(self: &Arc<Self>, id: &str) -> Option<Programme> {
        if !valid_pid(id) {
            return None;
        }
        let mut value = tokio::time::timeout(Duration::from_millis(1500),
            self.call(json!({"operation": "programme_info", "id": id}))).await.ok()?.ok()?;
        if value["id"] != id {
            return None;
        }
        self.filter_artwork(&mut value, "image");
        let mut info: Programme = serde_json::from_value(value).ok()?;
        info.synopsis.get_or_insert_with(String::new);
        Some(info)
    }

    pub(super) async fn programme_subscriptions(
        self: &Arc<Self>,
        db: &Db,
        listener: &str,
    ) -> Vec<Programme> {
        let mut programmes = subscriptions(db, &self.manifest.id, listener);
        let missing: Vec<_> = programmes
            .iter()
            .filter(|programme| programme.synopsis.is_none() && valid_pid(&programme.id))
            .map(|programme| programme.id.clone())
            .collect();
        let mut lookups = stream::iter(missing)
            .map(|id| async move {
                let info = self.programme_info(&id).await;
                (id, info)
            })
            .buffer_unordered(4);
        let mut details = HashMap::new();
        let _ = tokio::time::timeout(Duration::from_millis(1500), async {
            while let Some((id, info)) = lookups.next().await {
                if let Some(info) = info {
                    details.insert(id, info);
                }
            }
        })
        .await;
        if !details.is_empty() {
            let fill = |programmes: &mut Vec<Programme>| {
                for programme in programmes {
                    if programme.synopsis.is_none()
                        && let Some(info) = details.get(&programme.id)
                    {
                        let image = info.image.clone().or_else(|| programme.image.clone());
                        *programme = info.clone();
                        programme.image = image;
                    }
                }
            };
            fill(&mut programmes);
            // Merge into the latest list so subscriptions changed during the
            // lookups are preserved.
            let _ = write_subscriptions(db, &self.manifest.id, listener, fill);
        }
        programmes
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct EpisodeArt {
    url: Option<String>,
    episode: bool,
    #[serde(default)]
    explicit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<super::radio::Episode>,
}

impl EpisodeArt {
    fn replaces(&self, previous: Option<&Self>) -> bool {
        self.updated(previous).is_some()
    }

    fn updated(&self, previous: Option<&Self>) -> Option<Self> {
        let Some(previous) = previous else {
            return Some(self.clone());
        };
        let mut result = if self.url.is_some() && (self.episode || !previous.episode) {
            self.clone()
        } else {
            previous.clone()
        };
        result.explicit = self.explicit.or(previous.explicit);
        result.metadata = self.metadata.clone().or_else(|| previous.metadata.clone());
        (result != *previous).then_some(result)
    }
}

pub(super) fn load_episode_images(db: &Db, provider: &str) -> HashMap<String, EpisodeArt> {
    let prefix = episode_art_key(provider);
    db.read(|conn| {
        let mut stmt = conn.prepare("SELECT key, value FROM settings WHERE key GLOB ?1")?;
        let rows = stmt.query_map([format!("{prefix}*")], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        Ok(rows
            .filter_map(|row| {
                let (key, value) = row.ok()?;
                Some((
                    key.strip_prefix(&prefix)?.to_owned(),
                    serde_json::from_str(&value).ok()?,
                ))
            })
            .collect())
    })
    .unwrap_or_default()
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Programme {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default)]
    pub network: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synopsis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub explicit: bool,
}

pub(super) fn subscriptions(db: &Db, provider: &str, listener: &str) -> Vec<Programme> {
    db.get_setting(&format!("{provider}:subscriptions:{listener}"))
        .and_then(|row| serde_json::from_str(&row).ok())
        .unwrap_or_default()
}

pub(super) fn update(
    db: &Db,
    provider: &str,
    listener: &str,
    pid: &str,
    title: &str,
    subscribe: bool,
) -> Result<(), String> {
    if listener.is_empty() || !valid_pid(pid) {
        return Err("Select a valid programme and sign in or choose a player".into());
    }
    write_subscriptions(db, provider, listener, |list| {
        if subscribe {
            if !list.iter().any(|programme| programme.id == pid) && list.len() < 512 {
                list.push(Programme {
                    id: pid.to_owned(),
                    title: title.chars().take(160).collect(),
                    ..Programme::default()
                });
            }
        } else {
            list.retain(|programme| programme.id != pid);
        }
    })
}

fn write_subscriptions(
    db: &Db,
    provider: &str,
    listener: &str,
    edit: impl FnOnce(&mut Vec<Programme>),
) -> Result<(), String> {
    let key = format!("{provider}:subscriptions:{listener}");
    db.write(|conn| {
        let existing: Option<String> = conn.query_row("SELECT value FROM settings WHERE key=?1", [&key], |row| row.get(0)).optional()?;
        let mut list: Vec<Programme> = existing.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        edit(&mut list);
        let value = serde_json::to_string(&list).expect("serializable programme subscriptions");
        conn.execute("INSERT INTO settings(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])?;
        Ok(())
    }).map_err(|_| "Could not update programme subscriptions".into())
}
