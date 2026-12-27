//! Similar artists from the library itself, so recommendations don't hang
//! on an outside service. Each pair of artists is scored from:
//!
//! - **genres**: how much their songs' genres overlap, with common genres
//!   ("Pop", "Rock") counting for less than distinctive ones ("Britpop");
//! - **shared records**: appearing on the same album (a feature counts for
//!   much more than sharing a 40-artist compilation);
//! - **listening**: being played close together, in the same sitting;
//! - **era**: a small nudge towards artists from the same years;
//! - **providers**: similar-artist lists already fetched from data providers
//!   (used when present, never required).
//!
//! The graph is built in memory from the music database (a few thousand
//! artists: milliseconds) and rebuilt when the library changes.

use crate::library::Library;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize)]
pub struct Similar {
    pub artist_id: u32,
    pub name: String,
    pub score: f32,
    /// Plain-English reasons, strongest first.
    pub why: Vec<String>,
}

struct Artist {
    name: String,
    songs: u32,
    /// Each genre's share of the artist's songs times how distinctive the
    /// genre is (a genre most artists have is worth almost nothing).
    genres: Vec<(u32, f32)>,
    /// How much the genres can be trusted, 0-1: a few songs on
    /// compilations say little, a few albums of their own say a lot.
    genre_trust: f32,
    year: Option<f32>,
    /// Has an album of their own (not only songs on compilations).
    own_album: bool,
}

struct Graph {
    built: Instant,
    tracks: i64,
    generation: u64,
    artists: HashMap<u32, Artist>,
    genre_names: HashMap<u32, String>,
    /// (a, b) with a < b -> weight.
    records: HashMap<(u32, u32), f32>,
    listening: HashMap<(u32, u32), f32>,
}

static GRAPH: Mutex<Option<Arc<Graph>>> = Mutex::new(None);

fn pair(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

fn build(lib: &Library) -> rusqlite::Result<Graph> {
    let generation = lib.generation();
    lib.db.read(|c| {
        let tracks: i64 = c.query_row("SELECT COUNT(*) FROM tracks WHERE kind = 0", [], |r| r.get(0))?;
        let mut artists: HashMap<u32, Artist> = HashMap::new();
        {
            let mut st = c.prepare(
                "SELECT a.id, a.name, a.fold, COUNT(*), AVG(NULLIF(t.year, 0)),
                   EXISTS(SELECT 1 FROM albums al WHERE al.artist_id = a.id AND al.kind = 0 AND NOT al.compilation)
                 FROM artists a JOIN track_artists ta ON ta.artist_id = a.id AND ta.role = 0 JOIN tracks t ON t.id = ta.track_id AND t.kind = 0
                 WHERE a.fold <> 'various artists' GROUP BY a.id",
            )?;
            let rows = st.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, u32>(3)?, r.get::<_, Option<f64>>(4)?, r.get::<_, bool>(5)?)))?;
            for row in rows {
                let (id, name, _, songs, year, own_album) = row?;
                artists.insert(id, Artist { name, songs, genres: Vec::new(), genre_trust: 0.0, year: year.map(|y| y as f32), own_album });
            }
        }
        // Genres per artist, weighted by how rare the genre is among artists.
        let mut counts: HashMap<u32, Vec<(u32, f32)>> = HashMap::new();
        let mut df: HashMap<u32, u32> = HashMap::new();
        {
            let mut st = c.prepare(
                // A compilation's genre says less about each artist on it.
                "SELECT ta.artist_id, tg.genre_id, SUM(CASE WHEN al.compilation THEN 0.25 ELSE 1.0 END)
                 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id AND t.kind = 0
                 JOIN albums al ON al.id = t.album_id JOIN track_genres tg ON tg.track_id = t.id WHERE ta.role = 0 GROUP BY 1, 2",
            )?;
            for row in st.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?, r.get::<_, f64>(2)?)))? {
                let (a, g, n) = row?;
                counts.entry(a).or_default().push((g, n as f32));
                *df.entry(g).or_default() += 1;
            }
        }
        let n = artists.len().max(1) as f32;
        for (a, list) in counts {
            let Some(artist) = artists.get_mut(&a) else { continue };
            let evidence: f32 = list.iter().map(|x| x.1).sum();
            // Eight songs of their own (or 32 on compilations) is full trust.
            artist.genre_trust = (evidence / 8.0).min(1.0);
            let total: f32 = evidence.max(1.0);
            // Full weight for a genre on at most 2% of artists; "Pop", on
            // most of them, counts for next to nothing.
            let distinct = |g: u32| ((n / df[&g] as f32).ln() / 50f32.ln()).clamp(0.0, 1.0);
            let mut v: Vec<(u32, f32)> = list.into_iter().map(|(g, c)| (g, (c / total) * distinct(g))).collect();
            v.sort_by_key(|x| x.0);
            artist.genres = v;
        }
        let genre_names = {
            let mut st = c.prepare("SELECT id, name FROM genres")?;
            st.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        // Records shared: each album shares 1 / (artists on it) between each pair.
        let mut records: HashMap<(u32, u32), f32> = HashMap::new();
        {
            let mut st = c.prepare(
                "SELECT t.album_id, ta.artist_id FROM tracks t JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0
                 WHERE t.kind = 0 AND t.album_id IS NOT NULL GROUP BY 1, 2 ORDER BY 1",
            )?;
            let mut rows: Vec<(u32, u32)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            rows.dedup();
            for chunk in rows.chunk_by(|a, b| a.0 == b.0) {
                if chunk.len() < 2 || chunk.len() > 60 {
                    continue;
                }
                let w = 1.0 / (chunk.len() - 1) as f32;
                for (i, x) in chunk.iter().enumerate() {
                    for y in &chunk[i + 1..] {
                        *records.entry(pair(x.1, y.1)).or_default() += w;
                    }
                }
            }
        }
        // Listening: songs played within half an hour of the one before form
        // a sitting; artists close together in a sitting are linked.
        let mut listening: HashMap<(u32, u32), f32> = HashMap::new();
        {
            let mut st = c.prepare("SELECT last_played, path FROM stats WHERE last_played > 0 ORDER BY last_played")?;
            let played: Vec<(i64, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            let mut who = c.prepare_cached(
                "SELECT ta.artist_id FROM dirs d JOIN tracks t ON t.dir_id = d.id AND t.file = ?2 AND t.kind = 0
                 JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0 WHERE d.path = ?1",
            )?;
            let mut plays: Vec<(i64, u32)> = Vec::new();
            for (at, path) in played {
                let p = std::path::Path::new(&path);
                let (Some(dir), Some(file)) = (p.parent(), p.file_name()) else { continue };
                for a in who.query_map([dir.to_string_lossy(), file.to_string_lossy()], |r| r.get::<_, u32>(0))? {
                    plays.push((at, a?));
                }
            }
            let mut sitting: Vec<(i64, u32)> = Vec::new();
            let mut flush = |s: &mut Vec<(i64, u32)>| {
                for (i, x) in s.iter().enumerate() {
                    for (d, y) in s[i + 1..].iter().take(6).enumerate() {
                        if x.1 != y.1 {
                            *listening.entry(pair(x.1, y.1)).or_default() += 1.0 / (d + 1) as f32;
                        }
                    }
                }
                s.clear();
            };
            for p in plays {
                if sitting.last().is_some_and(|l| p.0 - l.0 > 1800) {
                    flush(&mut sitting);
                }
                sitting.push(p);
            }
            flush(&mut sitting);
        }
        Ok(Graph { built: Instant::now(), generation, tracks, artists, genre_names, records, listening })
    })
}

fn graph(lib: &Library) -> Option<Arc<Graph>> {
    let tracks: i64 = lib.db.read(|c| c.query_row("SELECT COUNT(*) FROM tracks WHERE kind = 0", [], |r| r.get(0))).unwrap_or(0);
    if let Some(g) = GRAPH.lock().as_ref()
        && g.tracks == tracks
        && g.generation == lib.generation()
        && g.built.elapsed() < Duration::from_secs(3600)
    {
        return Some(g.clone());
    }
    let started = Instant::now();
    let g = Arc::new(build(lib).map_err(|e| tracing::warn!("similar artists: {e}")).ok()?);
    tracing::debug!("similar artists: graph of {} artists in {:?}", g.artists.len(), started.elapsed());
    *GRAPH.lock() = Some(g.clone());
    Some(g)
}

/// How much of their (distinctive) genres two artists share, 0-1.
fn overlap(a: &[(u32, f32)], b: &[(u32, f32)]) -> (f32, Vec<(u32, f32)>) {
    let (mut i, mut j, mut sum, mut shared) = (0, 0, 0.0, Vec::new());
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                let w = a[i].1.min(b[j].1);
                sum += w;
                shared.push((a[i].0, w));
                i += 1;
                j += 1;
            }
        }
    }
    shared.sort_by(|x, y| y.1.total_cmp(&x.1));
    (sum, shared)
}

/// Artists in the library most like this one, best first. `provider`: a
/// data provider's similar-artist names for it (already fetched), if any.
pub fn similar(lib: &Library, artist_id: u32, provider: &[String], limit: usize) -> Vec<Similar> {
    let Some(g) = graph(lib) else { return Vec::new() };
    let Some(me) = g.artists.get(&artist_id) else { return Vec::new() };
    let named: HashMap<u32, usize> = provider.iter().enumerate()
        .filter_map(|(rank, n)| Some((crate::library::aliases::artist_named(lib, n, None).filter(|id| g.artists.contains_key(id))?, rank))).collect();
    let max_listen = g.listening.iter().filter(|(k, _)| k.0 == artist_id || k.1 == artist_id).map(|(_, v)| *v).fold(0.0f32, f32::max).max(1.0);
    let mut out: Vec<Similar> = g.artists.iter().filter(|(id, a)| **id != artist_id && a.songs >= 2).filter_map(|(&id, other)| {
        let (genre, shared) = overlap(&me.genres, &other.genres);
        let genre = genre * me.genre_trust.min(other.genre_trust);
        let records = g.records.get(&pair(artist_id, id)).copied().unwrap_or(0.0);
        let listened = g.listening.get(&pair(artist_id, id)).copied().unwrap_or(0.0) / max_listen;
        let rank = named.get(&id).copied();
        let from_provider = rank.map(|r| 1.0 / (1.0 + r as f32 / 5.0)).unwrap_or(0.0);
        // Being played together counts for less between artists with nothing else in common.
        let listen_weight = if genre > 0.1 || records > 0.0 || rank.is_some() { 0.2 } else { 0.05 };
        // The less the library says about this artist, the more the online list counts.
        let provider_weight = 0.35 + 0.35 * (1.0 - me.genre_trust);
        let mut score = 0.5 * genre + 0.3 * (records * 2.0).min(1.0) + listen_weight * listened.min(1.0) + provider_weight * from_provider;
        if score < 0.08 {
            return None;
        }
        if !other.own_album {
            score *= 0.6;
        }
        // Same era: a decade apart costs a quarter.
        if let (Some(a), Some(b)) = (me.year, other.year) {
            score *= 1.0 - ((a - b).abs() / 40.0).min(0.6);
        }
        // Between equals, artists with more here are the better suggestion.
        score *= 1.0 + 0.04 * (other.songs as f32).ln();
        let mut why: Vec<(f32, String)> = Vec::new();
        if genre > 0.15 {
            let names: Vec<&str> = shared.iter().take(2).filter_map(|(gid, _)| g.genre_names.get(gid).map(String::as_str)).collect();
            if !names.is_empty() {
                why.push((0.5 * genre, format!("Both {}", names.join(" and "))));
            }
        }
        if records > 0.0 {
            why.push((0.3 * (records * 2.0).min(1.0), if records >= 0.5 { "Recorded together".into() } else { "On the same compilations".into() }));
        }
        if listened > 0.05 && listen_weight > 0.1 {
            why.push((0.25 * listened, "Often played together here".into()));
        }
        if rank.is_some() {
            why.push((provider_weight * from_provider, "Listed as similar online".into()));
        }
        why.sort_by(|a, b| b.0.total_cmp(&a.0));
        Some(Similar { artist_id: id, name: other.name.clone(), score, why: why.into_iter().map(|w| w.1).collect() })
    }).collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(limit);
    out
}

/// How long the DJ's similar artists are kept before looking again (new
/// provider lists may have arrived).
const READY_FOR: Duration = Duration::from_secs(3600);

/// An artist's similar artists as the DJ uses them, each 0 to 1.
struct Near {
    generation: u64,
    at: Instant,
    artists: Arc<Vec<(u32, f32)>>,
}

static NEAR: Mutex<Option<HashMap<u32, Near>>> = Mutex::new(None);
static PREPARING: Mutex<()> = Mutex::new(());

fn near(lib: &Library, artist: u32) -> Option<Arc<Vec<(u32, f32)>>> {
    NEAR.lock().as_ref()?.get(&artist)
        .filter(|n| n.generation == lib.generation() && n.at.elapsed() < READY_FOR)
        .map(|n| n.artists.clone())
}

/// Work out the similar artists `ready` gives for these. It can take a few
/// hundred milliseconds, so never call it on the playback thread. Uses the
/// lists already fetched from providers and looks nothing up.
pub fn prepare(lib: &Library, artists: &[u32]) {
    let _one_at_a_time = PREPARING.lock();
    for &artist in artists {
        if near(lib, artist).is_some() { continue; }
        let generation = lib.generation();
        let online = crate::toplists::cached_related(lib, artist);
        let found = similar(lib, artist, &online, 30).into_iter().map(|s| (s.artist_id, (s.score / 0.5).min(1.0))).collect();
        let mut kept = NEAR.lock();
        let kept = kept.get_or_insert_default();
        if kept.len() > 2000 { kept.clear(); }
        kept.insert(artist, Near { generation, at: Instant::now(), artists: Arc::new(found) });
    }
}

/// Artists similar to any of these (the first counts most), best first, each
/// 0 to 1. Never waits: None until `prepare` has been through them all.
pub fn ready(lib: &Library, artists: &[u32]) -> Option<Vec<(u32, f32)>> {
    let mut best: HashMap<u32, f32> = HashMap::new();
    for (i, &artist) in artists.iter().enumerate() {
        let weight = if i == 0 { 1.0 } else { 0.6 };
        for &(id, score) in near(lib, artist)?.iter() {
            let slot = best.entry(id).or_default();
            *slot = slot.max(score * weight);
        }
    }
    let mut out: Vec<_> = best.into_iter().filter(|(id, _)| !artists.contains(id)).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    Some(out)
}
