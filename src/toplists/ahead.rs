//! What the web knows about the library, ahead of time: similar artists,
//! top tracks and album popularity first, as playlists use them, then records,
//! credits, introductions and book descriptions. It is fetched slowly in the
//! background (Settings → Plugins, off by default) so pages open at once and
//! mixes know which songs are well known. It all goes in the same caches the pages use, so a restart carries
//! on where it left off and a stale chart is renewed when its time comes.

use super::{Who, cache_key, has_recent, norm_title, now, read, refresh_popularity, refresh_top};
use crate::library::{Library, TrackId};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Between lookups. Faster than this, Wikipedia and MusicBrainz start refusing.
const PAUSE: Duration = Duration::from_secs(2);
/// A kind of lookup that fails this many times running is left until the next pass.
const GIVE_UP: u32 = 5;
/// As is one whose service asks to be left alone for longer than this.
const LONG_REST: Duration = Duration::from_secs(900);
/// Artists with fewer songs than this (guests, one song on a compilation)
/// only get the quick "Popular now" chart.
const FEW: i64 = 5;

struct Artist {
    id: u32,
    /// Has albums of their own, rather than only appearing on others'.
    main: bool,
    songs: i64,
}

struct Album {
    id: u32,
    key: String,
    artist: String,
    title: String,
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
        tracing::warn!("couldn't list artists to look up: {e}");
        Vec::new()
    })
}

/// Every album of music, or every audiobook.
fn albums(lib: &Library, books: bool) -> Vec<Album> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT al.id, al.key, COALESCE(ar.name, ''), al.title FROM albums al LEFT JOIN artists ar ON ar.id = al.artist_id
             WHERE (al.kind = 1) = ?1 AND al.tracks > 0 ORDER BY al.id",
        )?;
        st.query_map([books], |r| Ok(Album { id: r.get(0)?, key: r.get(1)?, artist: r.get(2)?, title: r.get(3)? }))?.collect()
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
    let Ok((artists, music, books)) = tokio::task::spawn_blocking(move || (artists(&l2), albums(&l2, false), albums(&l2, true))).await else { return };
    let started = std::time::Instant::now();
    let mut done = 0;
    // What playlists use comes first; within that, artists with their own albums.
    for job in [Job::Similar, Job::Top, Job::Best, Job::Records] {
        let mut pace = Pace::default();
        let due = match job {
            Job::Similar => due_times("artist_info", "artist_fold"),
            Job::Records => due_times("artist_albums", "artist_fold"),
            _ => due_times("artist_top", "artist_fold"),
        };
        for artist in &artists {
            let wanted = match job { Job::Best => artist.main || artist.songs >= FEW, Job::Records => artist.main, _ => true };
            if !wanted { continue; }
            if pace.over() { break; }
            let (l2, id) = (lib.clone(), artist.id);
            let Ok(Some((who, recent))) = tokio::task::spawn_blocking(move || Some((Who::artist(&l2, id)?, has_recent(&l2, id)))).await else { continue };
            if due.get(&cache_key(&who, matches!(job, Job::Best))).is_some_and(|at| now() < *at) && !(matches!(job, Job::Top) && super::unsettled(&who)) { continue; }
            let since = now();
            let kinds: &[&str] = match job {
                Job::Similar => { super::artist_info(lib.clone(), id, false).await; &["artist_bio", "artist_photo", "related_artists"] }
                Job::Top => { let _ = refresh_top(&who, recent, false).await; &["top_tracks"] }
                Job::Best => { let _ = refresh_top(&who, recent, true).await; &["best_tracks"] }
                Job::Records => { super::artist_albums(lib.clone(), &who.name, Some(id)).await; &["artist_albums"] }
            };
            done += 1;
            pace.wait(kinds, since).await;
        }
        if matches!(job, Job::Top) {
            done += each_album(lib, &music, "album_pop", "album_popularity").await;
        }
    }
    done += each_album(lib, &music, "album_details", "album_details").await;
    done += each_album(lib, &music, "album_article", "album_info").await;
    done += each_album(lib, &books, "book_extra", "catalogue").await;
    if done > 0 {
        tracing::info!("looked up {done} things about the library ahead of time in {} s", started.elapsed().as_secs());
    }
}

enum Job {
    /// Similar artists, with the biography and photo that come with them.
    Similar,
    Top,
    Best,
    Records,
}

async fn each_album(lib: &Arc<Library>, albums: &[Album], table: &'static str, kind: &'static str) -> usize {
    let due = if table == "book_extra" {
        // A description never goes stale, and pages renew a miss themselves.
        read(|c| c.prepare("SELECT album_key FROM book_extra")?.query_map([], |r| Ok((r.get(0)?, i64::MAX)))?.collect()).unwrap_or_default()
    } else {
        due_times(table, "album_key")
    };
    let (mut done, mut pace) = (0, Pace::default());
    for album in albums {
        if pace.over() { break; }
        if due.get(&album.key).is_some_and(|at| now() < *at) { continue; }
        let since = now();
        match kind {
            "album_popularity" => { let _ = refresh_popularity(&album.key, &album.artist, &album.title).await; }
            "album_details" => { super::album_details(lib.clone(), album.id).await; }
            "album_info" => { super::album_info(lib.clone(), album.id).await; }
            _ => { super::book_synopsis(lib.clone(), album.id).await; }
        }
        done += 1;
        pace.wait(&[kind], since).await;
    }
    done
}

/// Leaves the services time between lookups, and longer each time one refuses.
#[derive(Default)]
struct Pace {
    failures: u32,
}

impl Pace {
    /// Switched off, or the service keeps failing: leave the rest for later.
    fn over(&self) -> bool {
        self.failures >= GIVE_UP || !crate::plugins::charts_ahead()
    }

    async fn wait(&mut self, kinds: &[&str], since: i64) {
        self.failures = if crate::plugins::failed_since(kinds, since) { self.failures + 1 } else { 0 };
        let backoff = if self.failures == 0 { PAUSE } else { Duration::from_secs(60 << (self.failures - 1)) };
        let rest = crate::plugins::resting(kinds).unwrap_or_default();
        if rest > LONG_REST {
            self.failures = GIVE_UP;
            return;
        }
        tokio::time::sleep(backoff.max(rest + Duration::from_millis(500))).await;
    }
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
    let albums = albums(lib, false);
    let similar = due_times("artist_info", "artist_fold");
    let similar: HashSet<&str> = similar.keys().map(|k| name_of(k)).collect();
    let top = due_times("artist_top", "artist_fold");
    let names: HashSet<&str> = top.keys().filter(|k| !k.starts_with("best\n")).map(|k| name_of(k)).collect();
    let pop = due_times("album_pop", "album_key");
    json!({
        "similar_done": artists.iter().filter(|a| similar.contains(a.as_str())).count(),
        "artists": artists.len(), "artists_done": artists.iter().filter(|a| names.contains(a.as_str())).count(),
        "albums": albums.len(), "albums_done": albums.iter().filter(|a| pop.contains_key(&a.key)).count(),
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

/// How well known each song a mix could use is, 0 to 1, from the charts
/// already kept (nothing is looked up). Songs no chart has are left out.
pub fn popularity(lib: &Library, best: &crate::library::best::Best) -> HashMap<TrackId, f32> {
    let (filter, vals) = best.sql();
    let songs: Vec<(TrackId, String, String, String)> = lib.db.read(|c| {
        let mut st = c.prepare(&format!(
            "SELECT t.id, t.title, COALESCE(al.key, ''), COALESCE(ar.fold, '') FROM tracks t LEFT JOIN albums al ON al.id = t.album_id
             LEFT JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0 LEFT JOIN artists ar ON ar.id = ta.artist_id
             WHERE 1{filter}",
        ))?;
        st.query_map(rusqlite::params_from_iter(vals.iter()), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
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
