use super::*;

pub(crate) type Sessions = HashMap<i64, Session>;
#[derive(Clone)]
pub(crate) struct Session {
    user: i64,
    track: u32,
    client: String,
    state: String,
    position: u32,
    rate: f64,
    updated: i64,
    expires: i64,
    counted: bool,
    started: i64,
}

pub(super) async fn stream(t: TrackInfo, headers: &HeaderMap, p: &Params, download: bool) -> Result<Response> {
    let format = p.get("format").unwrap_or("");
    let limit = p.num("maxBitRate", 0)?;
    let mp3 = format == "mp3" && mobile::mime(&t) != Some("audio/mpeg");
    if !download && format != "raw" && (mp3 || (limit > 0 && (t.format.lossless() || u32::from(t.bitrate_kbps) > limit))) {
        static ENCODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
        let permit = ENCODERS.try_acquire().map_err(|_| Error(0, "Transcoders busy"))?;
        let kbps = [320, 256, 224, 192, 160, 128, 112, 96, 80, 64, 56, 48, 40, 32]
            .into_iter()
            .find(|n| *n <= if limit == 0 { 192 } else { limit })
            .ok_or(INVALID)?;
        let rx = crate::audio::job::mp3(&t.path, 0, None, kbps).map_err(|_| Error(0, "Could not start MP3 stream"))?;
        let stream = futures_util::stream::unfold((rx, permit), |(mut rx, permit)| async move {
            rx.recv().await.map(|item| (item, (rx, permit)))
        });
        return Ok(([(header::CONTENT_TYPE, "audio/mpeg")], Body::from_stream(stream)).into_response());
    }
    let mut response = mobile::serve_track(t, headers).await.map_err(|_| NOT_FOUND)?;
    if download {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, header::HeaderValue::from_static("attachment"));
    }
    Ok(response)
}

fn active(s: &Server) -> Result<Vec<(i64, Session, String)>> {
    let valid = s.lib.db.read(|c| {
        c.prepare(
            "SELECT d.id,u.id,u.name
                 FROM subsonic_devices d
                 JOIN users u ON u.id=d.user_id
                 WHERE u.role!='child'",
        )?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?, r.get::<_, String>(2)?))))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
    })?;
    let mut sessions = s.subsonic.lock();
    sessions.retain(|k, v| v.expires > now() && valid.get(k).is_some_and(|(uid, _)| *uid == v.user));
    Ok(sessions.iter().map(|(&k, v)| (k, v.clone(), valid[&k].1.clone())).collect())
}

impl Session {
    pub(super) fn details(&self, s: &Server) -> Option<Value> {
        if self.expires <= now() {
            return None;
        }
        let t = s.lib.track(self.track).filter(|t| t.kind == Kind::Music)?;
        Some(json!({
            "client":self.client,"title":t.title,"artist":t.artist_names(),"track":t.id,
            "state":self.state,"position":self.position(&t)/1000,"duration":t.duration_ms/1000
        }))
    }

    fn elapsed(&self) -> i64 {
        (chrono::Utc::now().timestamp_millis() - self.updated).max(0)
    }
    fn position(&self, t: &TrackInfo) -> u32 {
        let additional = if self.state == "playing" {
            (self.elapsed() as f64 * self.rate) as u32
        } else {
            0
        };
        self.position.saturating_add(additional).min(t.duration_ms)
    }
}

// Read-only entries in the household picker. They never enter the core's
// player registry, so no controller can enqueue to or synchronise with them.
pub(super) async fn list(State(s): S, headers: HeaderMap) -> Response {
    if !super::super::session_token(&headers)
        .and_then(|t| users::session_user(&s.lib.db, &t))
        .is_some_and(|u| u.role != Role::Child)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut entries = Vec::new();
    for (_, entry, name) in active(&s).unwrap_or_default() {
        if let Some(mut row) = entry.details(&s) {
            row["listener"] = json!(name);
            entries.push(row);
        }
    }
    Json(entries).into_response()
}

impl Request<'_> {
    fn report(&self, t: &TrackInfo, state: &str, position: u32, rate: f64, ignore: bool, legacy: bool) -> Result<()> {
        let mut sessions = self.server.subsonic.lock();
        let previous = sessions
            .remove(&self.device)
            .filter(|e| e.track == t.id && e.expires > now() && state != "starting");
        let started = previous.as_ref().map_or_else(|| now() - i64::from(position / 1000), |e| e.started);
        let mut counted = previous.as_ref().is_some_and(|e| e.counted);
        let threshold = (t.duration_ms / 2).min(240000);
        let count = !legacy && !ignore && !counted && state != "starting" && threshold > 0 && position >= threshold;
        counted |= count;
        if state != "stopped" {
            let remaining = t.duration_ms.saturating_sub(position);
            let duration = (f64::from(remaining) / rate / 1000.0).ceil() as i64;
            sessions.insert(
                self.device,
                Session {
                    user: self.user.id,
                    track: t.id,
                    client: self.p.need("c")?.to_string(),
                    state: state.to_string(),
                    position,
                    rate,
                    updated: chrono::Utc::now().timestamp_millis(),
                    expires: now() + duration.max(1) + if legacy { 30 } else { 1800 },
                    counted,
                    started,
                },
            );
        }
        drop(sessions);
        if count {
            self.server.lib.record_play(&t.path);
            crate::scrobble::enqueue(&self.server.lib.db, self.user.id, t, started);
        }
        Ok(())
    }
    pub(super) fn playback(&self, method: &str) -> Result<Value> {
        let p = self.p;
        match method {
            "getNowPlaying" => {
                let mut entries = Vec::new();
                for (device, e, name) in active(self.server)? {
                    let Some(t) = self.server.lib.track(e.track).filter(|t| t.kind == Kind::Music) else {
                        continue;
                    };
                    let mut v = self.song(&t);
                    v["username"] = json!(name);
                    v["playerId"] = json!(device);
                    v["playerName"] = json!(e.client);
                    v["minutesAgo"] = json!(e.elapsed() / 60000);
                    v["state"] = json!(e.state);
                    v["positionMs"] = json!(e.position(&t));
                    v["playbackRate"] = json!(e.rate);
                    entries.push(v)
                }
                return Ok(json!({"nowPlaying":{"entry":entries}}));
            }
            "reportPlayback" => {
                if p.need("mediaType")? != "song" {
                    return Err(NOT_FOUND);
                }
                let t = self.track(p.need("mediaId")?)?;
                let state = p.need("state")?;
                if !matches!(state, "starting" | "playing" | "paused" | "stopped") {
                    return Err(INVALID);
                }
                let ms = p.need("positionMs")?.parse().map_err(|_| INVALID)?;
                let rate = p.get("playbackRate").unwrap_or("1").parse::<f64>().map_err(|_| INVALID)?;
                if !(0.01..=100.0).contains(&rate) {
                    return Err(INVALID);
                }
                self.report(&t, state, ms, rate, p.flag("ignoreScrobble", false)?, false)?;
            }
            _ => {
                p.need("id")?;
                let tracks = p.all("id").map(|s| self.track(s)).collect::<Result<Vec<_>>>()?;
                let times = p
                    .all("time")
                    .map(|s| s.parse::<i64>().map_err(|_| INVALID))
                    .collect::<Result<Vec<_>>>()?;
                if !times.is_empty() && (times.len() != tracks.len() || times.iter().any(|t| *t < 0)) {
                    return Err(INVALID);
                }
                if p.flag("submission", true)? {
                    self.server.lib.db.write(|c| {
                        let tx = c.transaction()?;
                        for (i, t) in tracks.iter().enumerate() {
                            let timestamp = times.get(i).map_or_else(now, |ms| ms / 1000);
                            tx.execute(
                                "INSERT INTO stats(path,plays,last_played)
                 VALUES(?,1,?)
                 ON CONFLICT(path)
                 DO UPDATE
                 SET plays=plays+1,last_played=max(last_played,excluded.last_played)",
                                params![t.path.to_string_lossy(), timestamp],
                            )?;
                        }
                        tx.commit()
                    })?;
                    for (i, t) in tracks.iter().enumerate() {
                        let start = times.get(i).map_or_else(now, |ms| ms / 1000);
                        crate::scrobble::enqueue(&self.server.lib.db, self.user.id, t, start);
                    }
                } else if let Some(t) = tracks.last() {
                    self.report(t, "playing", 0, 1.0, true, true)?;
                }
            }
        }
        Ok(json!({}))
    }
}
