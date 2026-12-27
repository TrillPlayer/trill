//! The library's charts ahead of time: every artist's top tracks and every
//! album's popularity, fetched slowly in the background (Settings → Plugins,
//! off by default) so pages open at once and mixes know which songs are well
//! known. It all goes in the same caches the pages use, so a restart carries
//! on where it left off and a stale chart is renewed when its time comes.

use super::{Who, cache_key, has_recent, norm_title, now, read, refresh_popularity, refresh_top};
use crate::library::{Library, TrackId};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Between lookups, so pages people open are never kept waiting long.
const PAUSE: Duration = Duration::from_millis(500);
/// A chart that fails this many times running is left until the next pass.
const GIVE_UP: u32 = 5;
/// Artists with fewer songs than this (guests, one song on a compilation)
/// only get the quick "Popular now" chart.
const FEW: i64 = 5;

struct Artist {
    id: u32,
    /// Has albums of their own, rather than only appearing on others'.
    main: bool,
    songs: i64,
}

fn artists(lib: &Library) -> Vec<Artist> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT ar.id, EXISTS(SELECT 1 FROM albums al WHERE al.artist_id = ar.id AND al.kind IN (0, 2) AND al.tracks > 0) AS main, COUNT(DISTINCT t.id) AS songs
             FROM artists ar JOIN track_artists ta ON ta.artist_id = ar.id AND ta.role = 0 JOIN tracks t ON t.id = ta.track_id
             WHERE t.kind IN (0, 2) AND ar.fold NOT IN ('', 'various artists', 'various', 'unknown artist')
             GROUP BY ar.id ORDER BY main DESC, songs DESC",
        )?;
        st.query_map([], |r| Ok(Artist { id: r.get(0)?, main: r.get(1)?, songs: r.get(2)? }))?.collect()
    }).unwrap_or_else(|e: rusqlite::Error| {
        tracing::warn!("couldn't list artists for their charts: {e}");
        Vec::new()
    })
}

/// (key, artist, title) of every music album.
fn albums(lib: &Library) -> Vec<(String, String, String)> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT al.key, COALESCE(ar.name, ''), al.title FROM albums al LEFT JOIN artists ar ON ar.id = al.artist_id
             WHERE al.kind IN (0, 2) AND al.tracks > 0 ORDER BY al.id",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
    }).unwrap_or_default()
}

/// When each kept row of a chart table is due again.
fn due_times(table: &str, key: &str) -> HashMap<String, i64> {
    read(|c| {
        let mut st = c.prepare(&format!("SELECT {key}, refresh_after FROM {table}"))?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }).unwrap_or_default()
}

/// Keep the charts filled while the setting is on: a pass a couple of minutes
/// after starting, then every hour for whatever is new or due.
pub async fn run(lib: Arc<Library>) {
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        if crate::plugins::charts_ahead() {
            pass(&lib).await;
            tokio::time::sleep(Duration::from_secs(3600)).await;
        } else {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }
}

async fn pass(lib: &Arc<Library>) {
    let l2 = lib.clone();
    let Ok((artists, albums)) = tokio::task::spawn_blocking(move || (artists(&l2), albums(&l2))).await else { return };
    let started = std::time::Instant::now();
    let mut failures = Failures::default();
    let mut done = 0;
    let (main, guests): (Vec<_>, Vec<_>) = artists.into_iter().partition(|a| a.main);
    done += artist_charts(lib, main, &mut failures).await;
    done += album_charts(albums, &mut failures).await;
    done += artist_charts(lib, guests, &mut failures).await;
    if done > 0 {
        tracing::info!("looked up {done} charts ahead of time in {} s", started.elapsed().as_secs());
    }
}

/// Failures in a row, for each kind of chart.
#[derive(Default)]
struct Failures {
    top: u32,
    best: u32,
    album: u32,
}

fn count<T>(failures: &mut u32, result: &Result<T, String>) {
    *failures = if result.is_err() { *failures + 1 } else { 0 };
}

async fn artist_charts(lib: &Arc<Library>, artists: Vec<Artist>, failures: &mut Failures) -> usize {
    let mut done = 0;
    let due = due_times("artist_top", "artist_fold");
    for artist in artists {
        if !crate::plugins::charts_ahead() || failures.top >= GIVE_UP && failures.best >= GIVE_UP {
            break;
        }
        let l2 = lib.clone();
        let Ok(Some((who, recent))) = tokio::task::spawn_blocking(move || Some((Who::artist(&l2, artist.id)?, has_recent(&l2, artist.id)))).await else { continue };
        let wanted = |best: bool| due.get(&cache_key(&who, best)).is_none_or(|at| now() >= *at);
        let top = failures.top < GIVE_UP && wanted(false);
        let best = failures.best < GIVE_UP && (artist.main || artist.songs >= FEW) && wanted(true);
        if !top && !best {
            continue;
        }
        let ask = |wanted: bool, best: bool| {
            let who = &who;
            async move { if wanted { Some(refresh_top(who, recent, best).await) } else { None } }
        };
        let (a, b) = tokio::join!(ask(top, false), ask(best, true));
        if let Some(r) = &a { count(&mut failures.top, r); }
        if let Some(r) = &b { count(&mut failures.best, r); }
        done += top as usize + best as usize;
        tokio::time::sleep(PAUSE).await;
    }
    done
}

async fn album_charts(albums: Vec<(String, String, String)>, failures: &mut Failures) -> usize {
    let mut done = 0;
    let due = due_times("album_pop", "album_key");
    for (key, artist, title) in albums {
        if !crate::plugins::charts_ahead() || failures.album >= GIVE_UP {
            break;
        }
        if due.get(&key).is_some_and(|at| now() < *at) {
            continue;
        }
        count(&mut failures.album, &refresh_popularity(&key, &artist, &title).await);
        done += 1;
        tokio::time::sleep(PAUSE).await;
    }
    done
}

/// The artist's own name in a chart's key (without other names).
fn name_of(key: &str) -> &str {
    key.split('|').next().unwrap_or(key)
}

/// How many artists and albums have been looked up, for Settings.
pub fn coverage(lib: &Library) -> Value {
    let artists: Vec<String> = lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT DISTINCT ar.fold FROM artists ar JOIN track_artists ta ON ta.artist_id = ar.id AND ta.role = 0 JOIN tracks t ON t.id = ta.track_id
             WHERE t.kind IN (0, 2) AND ar.fold NOT IN ('', 'various artists', 'various', 'unknown artist')",
        )?;
        st.query_map([], |r| r.get(0))?.collect()
    }).unwrap_or_default();
    let albums = albums(lib);
    let top = due_times("artist_top", "artist_fold");
    let names: HashSet<&str> = top.keys().filter(|k| !k.starts_with("best\n")).map(|k| name_of(k)).collect();
    let pop = due_times("album_pop", "album_key");
    json!({
        "artists": artists.len(), "artists_done": artists.iter().filter(|a| names.contains(a.as_str())).count(),
        "albums": albums.len(), "albums_done": albums.iter().filter(|a| pop.contains_key(&a.0)).count(),
    })
}

/// Deezer ranks a song from 0 to a million.
fn deezer(rank: u64) -> f32 {
    (rank as f32 / 1_000_000.0).clamp(0.0, 1.0)
}

/// ListenBrainz counts plays, from a handful to millions: even steps for
/// each time it multiplies, 1 at five million.
fn listens(plays: u64) -> f32 {
    ((plays.max(1) as f32 / 1_000.0).ln() / 5_000f32.ln()).clamp(0.0, 1.0)
}

/// How well known each song from these years is, 0 to 1, from the charts
/// already kept (nothing is looked up). Songs no chart has are left out.
pub fn popularity(lib: &Library, first: u16, last: u16) -> HashMap<TrackId, f32> {
    let songs: Vec<(TrackId, String, String, String)> = lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT t.id, t.title, COALESCE(al.key, ''), COALESCE(ar.fold, '') FROM tracks t LEFT JOIN albums al ON al.id = t.album_id
             LEFT JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0 LEFT JOIN artists ar ON ar.id = ta.artist_id
             WHERE t.kind = 0 AND COALESCE(NULLIF(t.year, 0), al.year) BETWEEN ?1 AND ?2",
        )?;
        st.query_map([first, last], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }).unwrap_or_default();
    let names: HashSet<&str> = songs.iter().map(|s| s.3.as_str()).collect();
    let keys: HashSet<&str> = songs.iter().map(|s| s.2.as_str()).collect();
    // Scores by (artist or album, song).
    let (mut by_artist, mut by_album) = (HashMap::<(String, String), f32>::new(), HashMap::<(String, String), f32>::new());
    let note = |scores: &mut HashMap<(String, String), f32>, of: &str, title: &str, score: f32| {
        let best = scores.entry((of.to_string(), norm_title(title))).or_default();
        *best = best.max(score);
    };
    read(|c| {
        let mut lists = c.prepare("SELECT source, tracks FROM artist_top WHERE artist_fold = ?1")?;
        for key in chart_keys(c, "artist_top", "artist_fold")? {
            let name = name_of(key.strip_prefix("best\n").unwrap_or(&key));
            if !names.contains(name) { continue; }
            let (source, tracks): (String, String) = lists.query_row([&key], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let scale = match source.as_str() { "Deezer" => deezer, "ListenBrainz" => listens, _ => continue };
            for t in serde_json::from_str::<Vec<super::TopTrack>>(&tracks).unwrap_or_default() {
                if let Some(plays) = t.plays { note(&mut by_artist, name, &t.title, scale(plays)); }
            }
        }
        let mut infos = c.prepare("SELECT info FROM album_pop WHERE album_key = ?1")?;
        for key in keys {
            let Some(info) = rusqlite::OptionalExtension::optional(infos.query_row([key], |r| r.get::<_, String>(0)))? else { continue };
            let info: Value = serde_json::from_str(&info).unwrap_or_default();
            if info["source"] != "Deezer" { continue; }
            for t in info["tracks"].as_array().into_iter().flatten() {
                if let (Some(title), Some(plays)) = (t["title"].as_str(), t["plays"].as_u64()) { note(&mut by_album, key, title, deezer(plays)); }
            }
        }
        Ok(())
    });
    let mut found = HashMap::new();
    for (id, title, album, artist) in songs {
        let title = norm_title(&title);
        let score = [by_artist.get(&(artist, title.clone())), by_album.get(&(album, title))].into_iter().flatten().copied().fold(0.0, f32::max);
        if score > 0.0 {
            let best = found.entry(id).or_insert(0.0f32);
            *best = best.max(score);
        }
    }
    found
}

fn chart_keys(c: &rusqlite::Connection, table: &str, key: &str) -> rusqlite::Result<Vec<String>> {
    c.prepare(&format!("SELECT {key} FROM {table}"))?.query_map([], |r| r.get(0))?.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_line_up() {
        assert_eq!(deezer(2_000_000), 1.0);
        assert_eq!(listens(0), 0.0);
        assert!(listens(1_300_000) > 0.8 && listens(5_000) < 0.25);
        assert_eq!(name_of("korn|koяn"), "korn");
    }
}
