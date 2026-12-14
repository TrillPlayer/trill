//! Automated intake for new media. The normal scanner only sees published albums.

mod layout;
mod media;
pub(crate) use media::rename_exclusive;
mod research;

use crate::library::Kind;
use crate::server::Server;
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const INBOX: &str = "incoming";

static INBOXES: parking_lot::RwLock<Vec<(PathBuf, PathBuf)>> = parking_lot::RwLock::new(Vec::new());

/// Use the inbox folders set in the config (`music_inbox`, `audiobook_inbox`)
/// for every library folder of that kind.
pub fn configure(cfg: &crate::config::LibraryConfig) {
    let mut list = Vec::new();
    for (roots, inbox) in [(&cfg.music_dirs, &cfg.music_inbox), (&cfg.audiobook_dirs, &cfg.audiobook_inbox)] {
        let Some(inbox) = inbox else { continue };
        let _ = std::fs::create_dir_all(inbox);
        let inbox = inbox.canonicalize().unwrap_or_else(|_| inbox.clone());
        for root in roots {
            list.push((root.clone(), inbox.clone()));
            if let Ok(real) = root.canonicalize() {
                list.push((real, inbox.clone()));
            }
        }
    }
    *INBOXES.write() = list;
}

/// Where new albums or books for the library folder `root` are dropped:
/// the configured inbox, or `incoming` inside the library folder.
pub fn inbox_of(root: &Path) -> PathBuf {
    INBOXES.read().iter().find(|(r, _)| r == root).map_or_else(|| root.join(INBOX), |(_, inbox)| inbox.clone())
}
pub const WORK: &str = ".trill-import-work";
pub const INFO: &str = "trill-metadata.nfo";
const QUIET: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Metadata {
    title: String,
    artist: String,
    year: Option<u16>,
    narrator: String,
    /// Book series and position, from the folders or the catalogue.
    series: String,
    series_part: Option<u16>,
    synopsis: String,
    minimum_age: Option<u8>,
    source: String,
    source_url: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Review {
    #[serde(default,skip_serializing_if="HashMap::is_empty")]
    medic: HashMap<PathBuf,crate::medic::enrich::Patch>,
    metadata: Metadata,
    candidates: Vec<Metadata>,
    issues: Vec<String>,
    can_import: bool,
    needs_order: bool,
    approved: bool,
}

#[derive(Clone, Serialize)]
struct Entry {
    id: String,
    path: PathBuf,
    kind: Kind,
    revision: String,
    status: &'static str,
    review: Option<Review>,
}

#[derive(Clone, Serialize)]
struct Inbox {
    path: PathBuf,
    kind: Kind,
    error: Option<String>,
}

#[derive(Default)]
pub struct Queue {
    inboxes: Mutex<Vec<Inbox>>,
    entries: Mutex<HashMap<String, Entry>>,
    wake: Notify,
}

#[derive(Deserialize)]
pub struct Decision {
    revision: String,
    #[serde(default)]
    retry: bool,
    metadata: Option<Metadata>,
    #[serde(default)]
    filename_order: bool,
    #[serde(default)]
    leave_unrated: bool,
}

impl Queue {
    pub fn status(&self, enabled: bool) -> serde_json::Value {
        let mut entries: Vec<_> = self.entries.lock().values().cloned().collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        serde_json::json!({"enabled": enabled, "quiet_seconds": QUIET.as_secs(), "inboxes": self.inboxes.lock().clone(), "entries": entries})
    }

    fn update(&self, entry: &Entry) {
        let mut entries = self.entries.lock();
        // A review read just before a decision must not make the old form available again.
        if entry.status == "review"
            && entries
                .get(&entry.id)
                .is_some_and(|old| old.status == "queued" && old.revision == entry.revision)
        {
            return;
        }
        entries.insert(entry.id.clone(), entry.clone());
    }
}

pub fn decide(server: &Server, id: &str, decision: Decision) -> Result<(), String> {
    let mut entries = server.intake.entries.lock();
    let entry = entries
        .get_mut(id)
        .ok_or("This item is no longer in the inbox")?;
    if !matches!(entry.status, "review") || entry.revision != decision.revision {
        return Err("The item has changed. Refresh the import list and try again.".into());
    }
    let review = entry
        .review
        .as_mut()
        .ok_or("This item is still being checked")?;
    if decision.retry {
        server
            .lib
            .db
            .write(|db| {
                db.execute(
                    "DELETE FROM intake_jobs WHERE id = ?1 AND revision = ?2",
                    params![id, decision.revision],
                )
            })
            .map_err(|e| e.to_string())?;
    } else {
        let mut metadata = decision
            .metadata
            .ok_or("Enter the title and creator to import this item")?;
        metadata.title = metadata.title.trim().to_owned();
        metadata.artist = metadata.artist.trim().to_owned();
        if metadata.title.is_empty()
            || metadata.artist.is_empty()
            || metadata.title.len() > 1024
            || metadata.artist.len() > 1024
        {
            return Err("Enter a title and creator".into());
        }
        metadata.series = metadata.series.trim().to_owned();
        if metadata.series.is_empty() {
            metadata.series_part = None;
        }
        if metadata.synopsis.len() > 80_000
            || metadata.narrator.len() > 2048
            || metadata.series.len() > 1024
        {
            return Err("Shorten the description or narrator field".into());
        }
        if metadata.minimum_age.is_some_and(|age| age > 18)
            || metadata
                .year
                .is_some_and(|year| !(1000..=2199).contains(&year))
        {
            return Err("Enter a valid year and an age between 0 and 18".into());
        }
        if !review.can_import {
            return Err("Fix the files in the inbox before importing this item".into());
        }
        if review.needs_order && !decision.filename_order {
            return Err("Confirm the filename order or number the tracks before importing".into());
        }
        if entry.kind == Kind::Music {
            metadata.minimum_age = None;
        } else if metadata.minimum_age.is_none() && !decision.leave_unrated {
            return Err("Choose an age or confirm that this book should stay unrated".into());
        }
        metadata.source = "Household import review".into();
        metadata.source_url = metadata
            .source_url
            .filter(|url| !url.trim().is_empty())
            .map(|url| {
                research::https_url(&url)
                    .filter(|url| url.len() <= 2048)
                    .ok_or("Enter an HTTPS source URL")
            })
            .transpose()?;
        let mut next = review.clone();
        next.approved = true;
        next.metadata = metadata;
        save(server, entry, &next)?;
        entry.review = Some(next);
    }
    entry.status = "queued";
    server.intake.wake.notify_one();
    Ok(())
}

fn load(server: &Server, entry: &Entry) -> Option<Review> {
    let json: String = server
        .lib
        .db
        .read(|db| {
            db.query_row(
                "SELECT job FROM intake_jobs WHERE id = ?1 AND revision = ?2",
                params![entry.id, entry.revision],
                |r| r.get(0),
            )
            .optional()
        })
        .ok()
        .flatten()?;
    serde_json::from_str(&json).ok()
}

fn save(server: &Server, entry: &Entry, review: &Review) -> Result<(), String> {
    let json = serde_json::to_string(review).map_err(|e| e.to_string())?;
    server.lib.db.write(|db| db.execute(
        "INSERT INTO intake_jobs(id, revision, job) VALUES(?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET revision = excluded.revision, job = excluded.job",
        params![entry.id, entry.revision, json],
    )).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn folder_paths(server: &Server) -> impl Iterator<Item = (&Path, Kind)> {
    server
        .cfg
        .library
        .music_dirs
        .iter()
        .map(|p| (p.as_path(), Kind::Music))
        .chain(
            server
                .cfg
                .library
                .audiobook_dirs
                .iter()
                .map(|p| (p.as_path(), Kind::Audiobook)),
        )
}

fn discover(roots: &[(PathBuf, Kind)]) -> (Vec<Inbox>, Vec<media::Drop>) {
    let mut inboxes = Vec::new();
    let mut drops = Vec::new();
    let mut seen = HashSet::new();
    for (root, kind) in roots {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let path = inbox_of(&root);
        if !seen.insert(path.clone()) {
            continue;
        }
        let result = media::inbox(&root, *kind);
        let error = match result {
            Ok(items) => {
                drops.extend(items);
                None
            }
            Err(e) => Some(e.to_string()),
        };
        inboxes.push(Inbox {
            path,
            kind: *kind,
            error,
        });
    }
    drops.sort_by(|a, b| a.path.cmp(&b.path));
    (inboxes, drops)
}

pub fn start(server: Arc<Server>) {
    let roots: Vec<_> = folder_paths(&server)
        .map(|(path, kind)| (path.to_owned(), kind))
        .collect();
    tokio::spawn(async move {
        let roots = Arc::new(roots);
        let mut observations = HashMap::<String, (String, Instant)>::new();
        let catalogue = research::Catalogue::new();
        let mut tick = tokio::time::interval(POLL);
        let mut last_seen = HashSet::<String>::new();
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! { _ = tick.tick() => {}, _ = server.intake.wake.notified() => {} }
            let roots = roots.clone();
            let Ok((inboxes, drops)) = tokio::task::spawn_blocking(move || discover(&roots)).await
            else {
                continue;
            };
            let all_read = inboxes.iter().all(|inbox| inbox.error.is_none());
            *server.intake.inboxes.lock() = inboxes;
            let seen: HashSet<_> = drops.iter().map(|drop| drop.id.as_str()).collect();
            // Forget saved reviews for drops that have gone (imported, removed,
            // or split into separate books), but only when every inbox could
            // be read, so a passing read error doesn't lose decisions.
            let current: HashSet<String> = seen.iter().map(|id| id.to_string()).collect();
            if all_read && current != last_seen {
                last_seen = current;
                let keep = &last_seen;
                let _ = server.lib.db.write(|db| {
                    let stale: Vec<String> = db
                        .prepare("SELECT id FROM intake_jobs")?
                        .query_map([], |row| row.get(0))?
                        .filter_map(Result::ok)
                        .filter(|id: &String| !keep.contains(id))
                        .collect();
                    for id in stale {
                        db.execute("DELETE FROM intake_jobs WHERE id = ?1", [id])?;
                    }
                    Ok(())
                });
            }
            server
                .intake
                .entries
                .lock()
                .retain(|id, _| seen.contains(id.as_str()));
            observations.retain(|id, _| seen.contains(id.as_str()));
            for drop in drops {
                let mut entry = Entry {
                    id: drop.id.clone(),
                    path: drop.path.clone(),
                    kind: drop.kind,
                    revision: drop.revision.clone(),
                    status: "settling",
                    review: None,
                };
                let observation = observations
                    .entry(entry.id.clone())
                    .or_insert_with(|| (entry.revision.clone(), Instant::now()));
                if observation.0 != entry.revision {
                    *observation = (entry.revision.clone(), Instant::now());
                }
                if observation.1.elapsed() < QUIET || drop.incomplete {
                    server.intake.update(&entry);
                    continue;
                }
                // A removed album moved back into the inbox goes back where it was.
                let top = drop.top().to_path_buf();
                if !drop.path.exists() {
                    continue;
                }
                if top.join(crate::library::removal::RESTORE).is_file() {
                    let host = server.clone();
                    let folder = top.clone();
                    let restored = tokio::task::spawn_blocking(move || {
                        crate::library::removal::restore_album(&host.cfg, &folder)
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                    match restored {
                        Ok(count) => {
                            tracing::info!("put {count} removed file(s) back from {}", top.display());
                            server.audit("album.restored", None, None,
                                format!("{count} files put back from {}", top.display()));
                            let _ = server.lib.db.write(|db| {
                                db.execute("DELETE FROM intake_jobs WHERE id = ?1", [&entry.id])
                            });
                            server.intake.entries.lock().remove(&entry.id);
                            observations.remove(&entry.id);
                            server.rescan(false);
                        }
                        Err(issue) => {
                            entry.status = "review";
                            entry.review = Some(Review {
                                medic:HashMap::new(),
                                metadata: Metadata::default(),
                                candidates: vec![],
                                issues: vec![format!("This is a removed album, but it can't go back: {issue}")],
                                can_import: false,
                                needs_order: false,
                                approved: false,
                            });
                            server.intake.update(&entry);
                        }
                    }
                    continue;
                }
                let previous = load(&server, &entry);
                if let Some(review) = &previous
                    && !review.approved
                {
                    entry.status = "review";
                    entry.review = Some(review.clone());
                    server.intake.update(&entry);
                    continue;
                }
                let Ok((drop, writing)) = tokio::task::spawn_blocking(move || {
                    let writing = media::writer_open(&drop);
                    (drop, writing)
                })
                .await
                else {
                    continue;
                };
                if writing {
                    observation.1 = Instant::now();
                    server.intake.update(&entry);
                    continue;
                }
                entry.status = if previous.is_some() {
                    "importing"
                } else {
                    "researching"
                };
                server.intake.update(&entry);
                if process(&server, &catalogue, &mut entry, drop, previous).await {
                    server.intake.entries.lock().remove(&entry.id);
                    observations.remove(&entry.id);
                    server.rescan(false);
                } else {
                    server.intake.update(&entry);
                }
            }
        }
    });
}

async fn process(
    server: &Server,
    catalogue: &research::Catalogue,
    entry: &mut Entry,
    drop: media::Drop,
    previous: Option<Review>,
) -> bool {
    let Ok((drop, inspected)) = tokio::task::spawn_blocking(move || {
        let inspected = media::inspect(&drop);
        (drop, inspected)
    })
    .await
    else {
        return false;
    };
    let mut inspected = match inspected {
        Ok(inspected) => inspected,
        Err(issue) => {
            entry.status = "review";
            let review = Review {
                medic:HashMap::new(),
                metadata: Metadata::default(),
                candidates: vec![],
                issues: vec![issue],
                can_import: false,
                needs_order: false,
                approved: false,
            };
            let _ = save(server, entry, &review);
            entry.review = Some(review);
            return false;
        }
    };
    let policy=crate::medic::jobs::policy(server);
    let enrich=entry.kind==Kind::Music && policy.incoming;
    if enrich && crate::medic::jobs::paused(server) {
        entry.status="paused";
        return false;
    }
    let mut review = if let Some(previous) = previous {
        previous
    } else {
        if enrich {
            entry.status="analysing";
            server.intake.update(entry);
            let mut issues=Vec::new();
            for track in &mut inspected.tracks {
                if crate::medic::jobs::paused(server){entry.status="paused";return false;}
                let plan=crate::medic::jobs::incoming(server,&track.source,&drop.revision,&inspected.metadata.artist,&inspected.metadata.title).await;
                match plan {
                    Ok((patch,None)) => {
                        if patch.review {
                            let file=track.source.file_name().unwrap_or_default().to_string_lossy();
                            issues.push(format!("{file} · {} {} · {}", patch.artist.as_deref().unwrap_or(""),patch.title.as_deref().unwrap_or(""),patch.evidence.join(" · ")));
                        }
                        track.medic=patch;
                    }
                    Ok((_,Some(_)))=>{entry.status="deferred";return false;}
                    Err(e)=>issues.push(e.to_string()),
                }
            }
            inspected.issues.extend(issues);
            inspected.resolve_order();
        }
        catalogue.enrich(entry.kind, &mut inspected).await;
        Review {
            medic:if enrich { inspected.tracks.iter().map(|t|(t.source.clone(),t.medic.clone())).collect() } else {HashMap::new()},
            metadata: inspected.metadata.clone(),
            candidates: inspected.candidates.clone(),
            issues: inspected.issues.clone(),
            can_import: true,
            needs_order: inspected.needs_order,
            approved: inspected.issues.is_empty(),
        }
    };
    if review.approved {
        // Persist the chosen destination and its provenance before any filesystem changes.
        if let Err(e) = save(server, entry, &review) {
            review
                .issues
                .push(format!("Couldn’t save the import decision: {e}"));
        } else {
            if !review.medic.is_empty() {
                for track in &mut inspected.tracks {
                    track.medic=review.medic.get(&track.source).cloned().unwrap_or_default();
                }
                inspected.resolve_order();
            }
            entry.status = "importing";
            server.intake.update(entry);
            let metadata = review.metadata.clone();
            match tokio::task::spawn_blocking(move || {
                media::publish(&drop, inspected.tracks, &metadata)
            })
            .await
            {
                Ok(Ok(())) => {
                    let _ = server.lib.db.write(|db| {
                        db.execute(
                            "DELETE FROM intake_jobs WHERE id = ?1 AND revision = ?2",
                            params![entry.id, entry.revision],
                        )
                    });
                    return true;
                }
                Ok(Err(media::PublishError::Changed)) => {
                    entry.status = "settling";
                    return false;
                }
                Ok(Err(media::PublishError::Review(issue))) => review.issues.push(issue),
                Err(e) => review.issues.push(format!("Import worker failed: {e}")),
            }
        }
    }
    review.approved = false;
    if let Err(e) = save(server, entry, &review) {
        tracing::warn!("could not save import review: {e}");
    }
    entry.review = Some(review);
    entry.status = "review";
    false
}

fn digest(value: &[u8]) -> String {
    Sha256::digest(value)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn apply_rating(
    db: &rusqlite::Connection,
    folder: &Path,
    album_key: &str,
) -> rusqlite::Result<()> {
    if let Some((age, source, url)) = media::published_rating(folder) {
        db.execute(
            "INSERT OR IGNORE INTO book_age_ratings(album_key, minimum_age, source, source_url) VALUES(?1, ?2, ?3, ?4)",
            params![album_key, age, source, url],
        )?;
    }
    Ok(())
}
