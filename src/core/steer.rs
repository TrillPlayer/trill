//! DJ steering: what the DJ steers a queue from, and the listener's
//! corrections to it (see `queue::Steer`). The web app's DJ panel shows the
//! first and edits the second.

use super::*;
use crate::library::{ArtistId, GenreId, dj::Seeds};
use crate::queue::Steer;

/// Requests the DJ steers from at most.
const ANCHORS: usize = 8;

pub(crate) struct DjSeeds {
    pub manual: Vec<TrackId>,
    pub recent: Vec<TrackId>,
    pub exclude: Vec<TrackId>,
    pub rejected: Vec<TrackId>,
    pub steer: Steer,
    pub clean: bool,
    /// Artists the DJ steers from, and those similar to them once worked out.
    pub artists: Vec<ArtistId>,
    pub similar: Option<Vec<(ArtistId, f32)>>,
}

impl DjSeeds {
    pub fn seeds(&self) -> Seeds<'_> {
        Seeds {
            manual: &self.manual,
            recent: &self.recent,
            rejected: &self.rejected,
            exclude: &self.exclude,
            clean: self.clean,
            prefer: &self.steer.prefer,
            avoid: &self.steer.avoid,
            energy: self.steer.energy,
            similar: self.similar.as_deref().unwrap_or_default(),
        }
    }
}

/// One change to the steering, from the `djsteer` command.
pub enum SteerEdit {
    Pin(TrackId),
    Unpin(TrackId),
    Drop(TrackId),
    Restore(TrackId),
    Forgive(Option<TrackId>),
    Prefer(GenreId),
    Avoid(GenreId),
    Unsteer(GenreId),
    Energy(i8),
    Reset,
}

impl Core {
    /// The anchors (the latest requests, without dropped ones, with pinned
    /// suggestions), the recent queue and what the DJ must leave out.
    pub(crate) fn dj_seeds(&self, m: &str) -> Option<DjSeeds> {
        let mp = self.players.get(m)?;
        let q = &mp.queue;
        let steer = q.context.steer.clone();
        let track = |i: &Item| if let Item::Track(t) = i { Some(*t) } else { None };
        let recent: Vec<TrackId> = q.iter().rev().take(12).filter_map(track).collect();
        let exclude = q.iter().filter_map(track).collect();
        let manual: Vec<TrackId> = q.iter().enumerate().rev().filter_map(|(i, item)| {
            let t = track(item)?;
            let steers = if q.role(i) == Role::Auto { steer.pinned.contains(&t) } else { !steer.dropped.contains(&t) };
            steers.then_some(t)
        }).take(ANCHORS).collect();
        let lib = self.lib();
        let from = if manual.is_empty() { &recent[..recent.len().min(ANCHORS)] } else { &manual };
        let mut artists = Vec::new();
        for (id, _) in lib.tracks_info(from).into_iter().flat_map(|t| t.artists) {
            if !artists.contains(&id) { artists.push(id); }
        }
        let similar = crate::similar::ready(&lib, &artists);
        Some(DjSeeds { manual, recent, exclude, rejected: q.rejected.clone(), steer, clean: self.baby_mode(m), artists, similar })
    }

    /// The artists the DJ steers from, to `similar::prepare` before showing the panel.
    pub fn dj_artists(&self, id: &str) -> Vec<ArtistId> {
        self.dj_seeds(&self.master_of(id)).map(|s| s.artists).unwrap_or_default()
    }

    /// Everything steering the DJ in this player's queue, for the DJ panel.
    pub fn dj_steering(&self, id: &str) -> Value {
        let m = self.master_of(id);
        let Some(s) = self.dj_seeds(&m) else { return json!({"error": "Unknown player"}) };
        let lib = self.lib();
        let tracks = |ids: &[TrackId]| -> Vec<Value> {
            let info = lib.tracks_info(ids);
            ids.iter().filter_map(|id| info.iter().find(|t| t.id == *id)).map(|t| json!({
                "id": t.id, "title": t.title, "album_id": t.album_id,
                "artist": t.artists.iter().map(|a| a.1.as_str()).collect::<Vec<_>>().join(", "),
            })).collect()
        };
        let q = &self.players[&m].queue;
        let mut auto = Vec::new();
        for (i, item) in q.iter().enumerate().rev() {
            if let Item::Track(t) = item && q.role(i) == Role::Auto && !s.steer.pinned.contains(t) && !auto.contains(t) {
                auto.push(*t);
            }
        }
        auto.truncate(8);
        let dropped: Vec<TrackId> = q.iter().enumerate().rev().filter_map(|(i, item)| match item {
            Item::Track(t) if q.role(i) != Role::Auto && s.steer.dropped.contains(t) => Some(*t),
            _ => None,
        }).take(ANCHORS).collect();
        let rejected: Vec<TrackId> = s.rejected.iter().rev().take(20).copied().collect();
        let explain = lib.dj_explain(&s.seeds());
        let view = self.server.view_for_player(&m);
        let (_, all) = lib.genres(view.as_deref(), None, 0, 2000);
        let named = |ids: &[GenreId]| -> Vec<Value> {
            ids.iter().map(|g| json!({"id": g, "name": all.iter().find(|x| x.0 == *g).map_or("Genre", |x| x.1.as_str())})).collect()
        };
        // Only artists with something this player may play.
        let similar: Vec<Value> = s.similar.iter().flatten().filter(|(a, _)| {
            lib.tracks(view.as_deref(), &crate::library::query::TrackQuery { artist: Some(*a), kind: Some(crate::library::Kind::Music), ..Default::default() }, 0, 0).0 > 0
        }).take(12).filter_map(|(a, _)| Some(json!({"id": a, "name": lib.db.read(|c| c.query_row("SELECT name FROM artists WHERE id = ?", [a], |r| r.get::<_, String>(0))).ok()?}))).collect();
        json!({
            "on": self.queue_dj(&m),
            "from": if !s.manual.is_empty() { "requests" } else if !s.recent.is_empty() { "recent" } else { "none" },
            "anchors": tracks(if s.manual.is_empty() { &s.recent[..s.recent.len().min(ANCHORS)] } else { &s.manual }),
            "pinned": s.steer.pinned,
            "dropped": tracks(&dropped),
            "suggestions": tracks(&auto),
            "rejected": tracks(&rejected),
            "genres": explain.genres.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
            "prefer": named(&s.steer.prefer),
            "avoid": named(&s.steer.avoid),
            "similar": similar,
            "year": explain.year,
            "target": explain.target.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "energy": explain.energy,
            "nudge": s.steer.energy,
            "held_artists": explain.held_artists,
            "clean": s.clean,
            "restricted": view.is_some(),
            "all_genres": all.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        })
    }

    /// Correct the DJ's steering for this player's queue. Later suggestions
    /// follow at once: the queued ones the DJ added stay.
    pub fn dj_steer(&mut self, id: &str, edit: SteerEdit) {
        let m = self.master_of(id);
        let Some(p) = self.players.get_mut(&m) else { return };
        let q = &mut p.queue;
        let s = &mut q.context.steer;
        fn add<T: PartialEq>(v: &mut Vec<T>, x: T) { if !v.contains(&x) { v.push(x); } }
        match edit {
            SteerEdit::Pin(t) => { add(&mut s.pinned, t); s.dropped.retain(|x| *x != t); }
            SteerEdit::Unpin(t) => s.pinned.retain(|x| *x != t),
            SteerEdit::Drop(t) => { add(&mut s.dropped, t); s.pinned.retain(|x| *x != t); }
            SteerEdit::Restore(t) => s.dropped.retain(|x| *x != t),
            SteerEdit::Forgive(Some(t)) => q.rejected.retain(|x| *x != t),
            SteerEdit::Forgive(None) => q.rejected.clear(),
            SteerEdit::Prefer(g) => { add(&mut s.prefer, g); s.avoid.retain(|x| *x != g); }
            SteerEdit::Avoid(g) => { add(&mut s.avoid, g); s.prefer.retain(|x| *x != g); }
            SteerEdit::Unsteer(g) => { s.prefer.retain(|x| *x != g); s.avoid.retain(|x| *x != g); }
            SteerEdit::Energy(e) => s.energy = e.clamp(-2, 2),
            SteerEdit::Reset => { *s = Steer::default(); q.rejected.clear(); }
        }
        p.dj_last_attempt = None;
        self.mark(&m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Format, Kind, scan::{self, RawTrack}};
    use std::path::PathBuf;

    const PLAYER: &str = "02:ab:00:00:00:02";

    #[tokio::test]
    async fn dj_keeps_songs_ahead_and_replaces_removed_ones() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-ahead-{}", crate::security::random_hex(8)));
        let dir = cfg.data_dir.clone();
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(run(server.clone(), core));
        let tracks = (0..40).map(|i| RawTrack {
            path: PathBuf::from(format!("/test/{i}.mp3")),
            title: format!("Song {i}"),
            kind: Some(Kind::Music),
            album: "Hits".into(),
            artists: vec![format!("Artist {i}")],
            genres: vec!["Folk".into()],
            duration_ms: 120_000,
            format: Some(Format::Mp3),
            ..Default::default()
        }).collect();
        server.lib.db.write(|c| scan::apply(c, &[(PathBuf::from("/test"), Kind::Music)], tracks, &[])).unwrap();
        let first = server.lib.find_track_by_path(&PathBuf::from("/test/0.mp3")).unwrap();
        let _rx = server.call(|c| {
            let (tx, rx) = mpsc::channel(1024);
            c.on_connect(Helo { device_id: 12, mac: PLAYER.into(), caps: vec!["mp3".into()], ..Default::default() }, 1, tx, "127.0.0.1".parse().unwrap());
            rx
        }).await;
        let args = ["playlistcontrol".to_string(), "cmd:load".into(), format!("track_id:{first}")];
        crate::commands::execute(&server, &Default::default(), Some(PLAYER), &args).await.unwrap();
        server.call(|c| {
            // As the tick does, once it has waited long enough for similar artists.
            fn fill(c: &mut Core) {
                c.players.get_mut(PLAYER).unwrap().dj_waiting = Instant::now().checked_sub(Duration::from_secs(6));
                c.fill_dj_queue(PLAYER, true, true);
            }
            fn songs(c: &Core) -> Vec<Item> { c.players[PLAYER].queue.iter().cloned().collect() }
            c.players.get_mut(PLAYER).unwrap().prefs.queue_dj = Some(true);
            fill(c);
            let full = songs(c);
            assert_eq!(full.len(), 1 + DJ_AHEAD);
            fill(c);
            assert_eq!(songs(c), full);

            // Removing several in a row isn't interrupted by songs being added.
            c.queue_delete(PLAYER, 3);
            fill(c);
            c.queue_delete(PLAYER, 3);
            fill(c);
            assert_eq!(songs(c).len(), DJ_AHEAD - 1);
            c.players.get_mut(PLAYER).unwrap().dj_trimmed = Instant::now().checked_sub(DJ_SETTLE);
            fill(c);
            let refilled = songs(c);
            assert_eq!(refilled.len(), 1 + DJ_AHEAD);
            assert!(!refilled.contains(&full[3]) && !refilled.contains(&full[4]));

            // With nothing left to play, it doesn't wait.
            while c.players[PLAYER].queue.len() > 1 { c.queue_delete(PLAYER, 1); }
            fill(c);
            assert_eq!(songs(c).len(), 1 + DJ_AHEAD);
        }).await;
        task.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
