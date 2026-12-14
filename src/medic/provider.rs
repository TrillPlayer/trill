//! Quota shared by background, importer and interactive MusicBrainz traffic.
use super::{
    Server,
    enrich::{Patch, canonical},
    jobs::Policy,
};
use crate::library::{fold, scan::RawTrack};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};
use tokio::time::Instant;
pub enum Failure {
    Wait(i64),
    Error(String),
}
static NEXT: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);
static UNTIL: AtomicI64 = AtomicI64::new(0);
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
pub async fn slot() -> Result<(), i64> {
    let mut next = NEXT.lock().await;
    if let Some(t) = *next {
        tokio::time::sleep_until(t).await;
    }
    let until = UNTIL.load(Ordering::Relaxed);
    if until > now() {
        return Err(until);
    }
    *next = Some(Instant::now() + Duration::from_millis(1100));
    Ok(())
}
pub fn delay(response: &reqwest::Response) -> i64 {
    let raw = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    raw.parse::<u32>()
        .map(i64::from)
        .ok()
        .or_else(|| {
            httpdate::parse_http_date(raw)
                .ok()?
                .duration_since(SystemTime::now())
                .ok()
                .map(|d| d.as_secs() as i64 + 1)
        })
        .unwrap_or(60)
        .max(5)
}
pub fn cooldown(seconds: i64) -> i64 {
    let t = now() + seconds + fastrand::i64(1..6);
    UNTIL.fetch_max(t, Ordering::Relaxed).max(t)
}
fn deferred(s: &Server, seconds: i64) -> Failure {
    let until = cooldown(seconds);
    s.lib
        .db
        .set_setting("medic.mb.until", Some(&until.to_string()));
    Failure::Wait(until)
}
pub fn restore(s: &Server) {
    if let Some(t) = s
        .lib
        .db
        .get_setting("medic.mb.until")
        .and_then(|x| x.parse().ok())
    {
        UNTIL.fetch_max(t, Ordering::Relaxed);
    }
}
fn valid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
static FETCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
async fn get(s: &Server, key: &str) -> Result<Value, Failure> {
    let _lock = FETCH.lock().await;
    if let Ok(Some(txt)) = s.lib.db.read(|c| {
        c.query_row(
            "SELECT result FROM medic_catalogue WHERE key=? AND expires>unixepoch()",
            [key],
            |r| r.get::<_, String>(0),
        )
        .optional()
    }) && let Ok(v) = serde_json::from_str(&txt)
    {
        return Ok(v);
    }
    slot().await.map_err(Failure::Wait)?;
    let response = crate::outbound::client()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!(
            "Trill/",
            env!("CARGO_PKG_VERSION"),
            " (https://github.com/TrillPlayer/trill)"
        ))
        .build()
        .map_err(|e| Failure::Error(e.to_string()))?
        .get(format!("https://musicbrainz.org/ws/2/{key}&fmt=json"))
        .send()
        .await
        .map_err(|_| deferred(s, 45))?;
    let status = response.status().as_u16();
    let (v, ttl) = match status {
        404 => (Value::Null, 3600),
        429 | 500..=599 => return Err(deferred(s, delay(&response))),
        200 => {
            let body = crate::outbound::bounded(response, 4 * 1024 * 1024)
                .await
                .map_err(Failure::Error)?;
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| Failure::Error("Malformed MusicBrainz response".into()))?;
            if !v.is_object() || v.get("error").is_some() {
                return Err(Failure::Error("Invalid catalogue response".into()));
            }
            let miss = v["releases"].as_array().is_some_and(Vec::is_empty);
            (v, if miss { 3600 } else { 30 * 86400 })
        }
        _ => {
            return Err(Failure::Error(format!(
                "MusicBrainz returned HTTP {status}"
            )));
        }
    };
    let _ = s.lib.db.write(|c| {
        c.execute(
            "INSERT OR REPLACE INTO medic_catalogue VALUES(?,?,unixepoch()+?)",
            rusqlite::params![key, v.to_string(), ttl],
        )
    });
    Ok(v)
}
fn credit(v: &Value) -> String {
    v["artist-credit"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["name"].as_str())
        .collect::<Vec<_>>()
        .join("; ")
}
fn same(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && fold(a) == fold(b)
}
fn duration(r: &RawTrack, v: &Value) -> bool {
    v["length"]
        .as_u64()
        .is_none_or(|ms| r.duration_ms == 0 || ms.abs_diff(r.duration_ms.into()) <= 5000)
}
fn suggest(raw: &RawTrack, rec: &Value, policy: &Policy, p: &mut Patch) {
    if policy.repair {
        let artist = credit(rec);
        if raw.title.is_empty() {
            p.title = rec["title"].as_str().map(str::to_owned);
        }
        if raw.artists.is_empty() && !artist.is_empty() {
            p.artist = Some(artist);
        }
    }
    if !policy.genres || !policy.mb_genres {
        return;
    }
    let Some(best) = rec["genres"]
        .as_array()
        .into_iter()
        .flatten()
        .max_by_key(|v| v["count"].as_i64().unwrap_or(0))
    else {
        return;
    };
    if best["count"].as_i64().unwrap_or(0) < 2 {
        return;
    }
    let Some(name) = best["name"]
        .as_str()
        .filter(|n| !n.trim().is_empty() && n.len() < 100)
    else {
        return;
    };
    if raw.genres.iter().any(|g| same(g, name)) {
        return;
    }
    p.evidence.push("MusicBrainz recording votes".into());
    if raw.genres.is_empty() {
        p.genre = Some(canonical(name));
    } else {
        p.suggestion = Some(canonical(name));
    }
}
pub async fn enrich(s: &Server, r: &RawTrack, pol: &Policy, p: &mut Patch) -> Result<(), Failure> {
    let genres = if pol.genres && pol.mb_genres {
        "+genres"
    } else {
        ""
    };
    let fingerprint = p.recording.clone();
    let rid = r
        .recording_id
        .as_deref()
        .or(fingerprint.as_deref())
        .filter(|id| valid(id));
    let mut release = r.release_id.clone().filter(|id| valid(id));
    if let Some(id) = rid {
        let rec = get(s, &format!("recording/{id}?inc=artist-credits{genres}")).await?;
        if rec["id"] == id
            && duration(r, &rec)
            && (r.artists.is_empty()
                || r.artists.iter().any(|a| same(a, &credit(&rec)))
                || same(&r.artists.join("; "), &credit(&rec)))
            && (r.title.is_empty() || same(&r.title, rec["title"].as_str().unwrap_or_default()))
        {
            suggest(r, &rec, pol, p);
        } else {
            p.review = true;
            p.evidence
                .push("Recording ID conflicts with local metadata".into());
            return Ok(());
        }
        if !pol.repair || (release.is_none() && (r.album.is_empty() || r.artists.is_empty())) {
            return Ok(());
        }
    }
    if release.is_none() {
        let Some(artist) = r.album_artists.first().or(r.artists.first()) else {
            return Ok(());
        };
        if artist.is_empty() || r.album.is_empty() {
            return Ok(());
        }
        let clean = |v: &str| {
            v.chars()
                .take(160)
                .map(|c| if c.is_alphanumeric() { c } else { ' ' })
                .collect::<String>()
        };
        let term = format!(
            "artist:\"{}\" AND release:\"{}\"",
            clean(artist),
            clean(&r.album)
        );
        let query =
            percent_encoding::utf8_percent_encode(&term, percent_encoding::NON_ALPHANUMERIC);
        let d = get(s, &format!("release?limit=10&query={query}")).await?;
        let matches = d["releases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| {
                same(&r.album, x["title"].as_str().unwrap_or_default()) && same(artist, &credit(x))
            })
            .collect::<Vec<_>>();
        if let [v] = matches.as_slice() {
            release = v["id"].as_str().filter(|x| valid(x)).map(str::to_owned)
        }
    }
    let Some(id) = release else { return Ok(()) };
    let d = get(
        s,
        &format!("release/{id}?inc=recordings+artist-credits{genres}"),
    )
    .await?;
    let mut matches = vec![];
    for disc in d["media"].as_array().into_iter().flatten() {
        for track in disc["tracks"].as_array().into_iter().flatten() {
            let rec = &track["recording"];
            let matches_id = rid.is_some_and(|id| rec["id"] == id)
                || r.release_track_id
                    .as_deref()
                    .is_some_and(|id| valid(id) && track["id"] == id);
            let named = same(&r.title, track["title"].as_str().unwrap_or_default())
                && r.artists
                    .iter()
                    .any(|a| same(a, &credit(rec)) || same(a, &credit(track)));
            let consistent = r
                .release_track_id
                .as_deref()
                .filter(|id| valid(id))
                .is_none_or(|id| track["id"] == id);
            let timed = track["length"].is_u64() && r.duration_ms > 0;
            if consistent
                && (matches_id || (named && timed))
                && rid.is_none_or(|id| rec["id"] == id)
                && duration(r, track)
            {
                matches.push((disc, track, rec));
            }
        }
    }
    if matches.len() > 1 || (matches.is_empty() && r.release_id.is_some()) {
        p.review = true;
        p.evidence
            .push("Could not assign a unique release track".into());
    }
    if let [(disc, track, rec)] = matches.as_slice() {
        suggest(r, rec, pol, p);
        if pol.repair {
            if r.album.is_empty() {
                p.album = d["title"].as_str().map(str::to_owned);
            }
            let num = |v: &Value| {
                v["position"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n > 0)
            };
            if let (Some(disc), Some(track)) = (num(disc), num(track)) {
                p.position = Some((id.clone(), disc, track));
            }
            p.track = num(track).filter(|&n| n != r.track_no);
            p.disc = num(disc).filter(|&n| n != r.disc && (n > 1 || r.disc != 0));
            if p.track.is_some() || p.disc.is_some() {
                p.review = true;
                p.evidence.push(format!(
                    "Release {id}, currently disc {} track {}",
                    r.disc, r.track_no
                ));
            }
        }
    }
    Ok(())
}
