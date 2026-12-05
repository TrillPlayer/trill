use super::{Core, Mode, Strm, StrmFormat};
use crate::{
    plugins::spotify::room::{Control, Room, SOURCE},
    queue::{Item, Queue},
};
use std::sync::Arc;

#[derive(Debug)]
pub struct PreviousQueue {
    pub queue: Queue,
    pub index: usize,
    pub shuffle: u8,
    pub repeat: u8,
    pub dj: Option<bool>,
}

impl Core {
    pub fn spotify_stream_allowed(&self, player: &str, seq: u32, ip: std::net::IpAddr) -> bool {
        self.players
            .get(player)
            .and_then(|p| p.conn.as_ref())
            .is_some_and(|c| c.ip.to_canonical() == ip.to_canonical())
            && self
                .players
                .get(&self.master_of(player))
                .and_then(|p| p.cur.as_ref())
                .is_some_and(|cur| cur.seq == seq && cur.spotify.is_some())
            && self.spotify_player_allowed(player)
    }

    pub(super) fn spotify_player_allowed(&self, id: &str) -> bool {
        let Some(p) = self.players.get(id) else {
            return false;
        };
        let child = self
            .server
            .state
            .lock()
            .players
            .get(id)
            .map(|p| [p.assumed_user, p.listener])
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .any(|id| {
                crate::users::get(&self.server.lib.db, id)
                    .is_some_and(|u| u.role == crate::users::Role::Child)
            });
        !p.prefs.baby_mode
            && !child
            && self.server.profile_for_player(id).is_none_or(|(_, p)| {
                p.allow_remote
                    && !p.block_explicit
                    && p.allowed_genres.is_empty()
                    && p.allowed_artists.is_empty()
                    && p.blocked_genres.is_empty()
                    && p.blocked_artists.is_empty()
                    && p.allowed_folders.is_empty()
            })
            && p.caps.has("pcm")
    }

    pub fn spotify_destination(&self, player: &str) -> Result<String, String> {
        let m = self.master_of(player);
        if !self.players.get(player).is_some_and(|p| p.conn.is_some()) {
            return Err("Select a connected Trill player for Spotify".into());
        }
        if self
            .group(&m)
            .iter()
            .any(|id| !self.spotify_player_allowed(id))
        {
            return Err("A player in this group cannot play Spotify audio under its current rules or capabilities".into());
        }
        self.check_power_on(player)?;
        self.time_check(&m).map_err(|(_, d)| d.message())?;
        Ok(m)
    }

    pub fn route_spotify(
        &mut self,
        player: &str,
        room: Arc<Room>,
        title: String,
    ) -> Result<(), String> {
        let m = self.spotify_destination(player)?;
        if !self
            .server
            .plugins
            .get("spotify")
            .is_some_and(|p| p.active())
        {
            return Err("Spotify is disabled".into());
        }
        self.cmd_power(player, true)?;
        self.time_check(&m).map_err(|(_, d)| d.message())?;
        self.stop_group(&m);
        for member in self.group(&m) {
            self.end_bedtime(&member);
        }
        let item = Item::Url {
            url: SOURCE.into(),
            title,
        };
        {
            let p = self.players.get_mut(&m).unwrap();
            *room.previous.lock() = Some(PreviousQueue {
                queue: std::mem::replace(&mut p.queue, Queue::from_items(vec![item.clone()])),
                index: p.index,
                shuffle: p.shuffle,
                repeat: p.repeat,
                dj: p.prefs.queue_dj,
            });
            p.index = 0;
            p.shuffle = 0;
            p.repeat = 0;
            p.prefs.queue_dj = Some(false);
            p.radio = None;
            p.remote_title = None;
            p.denied = None;
        }
        let mut playing = self.make_playing(&m, 0, item, 0);
        playing.remote = Some((SOURCE.into(), StrmFormat::pcm(crate::shared::RATE, 16, 2)));
        playing.spotify = Some(room);
        let p = self.players.get_mut(&m).unwrap();
        p.cur = Some(playing.clone());
        p.mode = Mode::Play;
        self.touch_playlist(&m);
        self.launch(&m, &playing);
        Ok(())
    }

    fn spotify_master(&self, room: &Arc<Room>) -> Option<String> {
        self.players.iter().find_map(|(id, p)| {
            let active = p.cur.as_ref()?.spotify.as_ref()?;
            Arc::ptr_eq(active, room).then(|| id.clone())
        })
    }

    pub fn spotify_is_current(&self, room: &Arc<Room>) -> bool {
        let Some(master) = self.spotify_master(room) else {
            return false;
        };
        !self.active_members(&master).is_empty()
            && self
                .group(&master)
                .iter()
                .all(|id| self.spotify_player_allowed(id))
    }

    pub fn stop_spotify(&mut self, room: &Arc<Room>) {
        if let Some(master) = self.spotify_master(room) {
            self.stop_group(&master);
        }
    }

    pub fn spotify_metadata_changed(&mut self, room: &Arc<Room>) {
        if let Some(master) = self.spotify_master(room) {
            let mode = self.players[&master].mode;
            let status = room.metadata.lock()["status"].as_str().map(str::to_owned);
            match (mode, status.as_deref()) {
                (Mode::Play, Some("paused")) => self.spotify_transport(room, Control::Pause),
                (Mode::Pause, Some("playing")) => self.spotify_transport(room, Control::Resume),
                _ => {}
            }
            for member in self.group(&master) {
                self.notify(&member, &["playlist", "newsong"]);
            }
        }
    }

    pub fn spotify_transport(&mut self, room: &Arc<Room>, control: Control) {
        let Some(master) = self.spotify_master(room) else {
            return;
        };
        if matches!(control, Control::Pause) {
            self.pause_transport(&master, Some(true));
        } else if self.players[&master].mode != Mode::Pause || matches!(control, Control::Resume) {
            // The old monitor timeline contains buffered audio from before the command.
            // Start new readers at the current capture point.
            let elapsed = room.feed.end_ms();
            let cur = self.players[&master].cur.clone().unwrap();
            let mut playing = self.make_playing(&master, cur.pos, cur.item, elapsed);
            playing.spotify = cur.spotify;
            playing.remote = cur.remote;
            for id in self.active_members(&master) {
                self.send(&id, Strm::simple(b'q', 0).encode());
                self.players.get_mut(&id).unwrap().tr.reset_stream();
            }
            let player = self.players.get_mut(&master).unwrap();
            player.cur = Some(playing.clone());
            player.mode = Mode::Play;
            self.launch(&master, &playing);
        }
    }
}
