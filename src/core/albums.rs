//! Progress belongs to an album play, not to every play of its songs.
use super::*;

impl Core {
    pub fn play_album(&mut self, id: &str, album: u32, mut items: Vec<Item>, resume: bool, shuffle: Option<bool>) -> Result<(), String> {
        let m = self.master_of(id);
        let p = self.players.get(&m).ok_or("Unknown player")?;
        let before = if p.prefs.keep_queue { p.queue.len() } else { 0 };
        let first = if before > 0 { p.queue.insertion(self.queue_index(&m), Role::After) } else { 0 };
        let (mut start, seek) = if resume {
            if p.mode == Mode::Play && p.cur.as_ref().and_then(|c| p.queue.album_play(c.pos)).is_some_and(|entry| entry.album == album) {
                self.album_save(&m, false);
            }
            let (track, offset) = self.lib().album_resume(&self.server.listener_key(&m), album)
                .ok_or("There is no saved place for this album")?;
            let index = items.iter().position(|item| *item == Item::Track(track)).ok_or("Saved track unavailable")?;
            (index, offset)
        } else {
            (0, 0)
        };
        // A protected queue will advance into the appended items on its own.
        // Omit the already-heard prefix and keep the seek until playback starts.
        if before > 0 {
            items.drain(..start);
            start = 0;
        }
        self.load_ordered(id, items, start, true, seek, shuffle)?;
        let queue = &mut self.players.get_mut(&m).unwrap().queue;
        queue.mark_album(first, queue.len() - before, album, if before > 0 { seek } else { 0 });
        Ok(())
    }

    pub(super) fn album_save(&mut self, m: &str, ended: bool) {
        let Some(p) = self.players.get(m) else { return };
        let Some(cur) = p.cur.as_ref() else { return };
        let Some(listener) = cur.album_listener.as_ref() else { return };
        let Some(entry) = p.queue.album_play(cur.pos) else { return };
        let Item::Track(track) = cur.item else { return };
        let place = if ended {
            // Gapless advance can go straight into a DJ suggestion or a
            // different album. Only another marked song continues this one.
            (cur.pos + 1..p.queue.len()).find_map(|pos| {
                let next = p.queue.album_play(pos)?;
                let Item::Track(track) = p.queue.get(pos)? else { return None };
                (next.album == entry.album).then_some((*track, next.seek_ms))
            })
        } else {
            let offset = self.elapsed_ms(m);
            if offset == 0 { return; }
            Some((track, offset))
        };
        self.lib().save_album_progress(listener, entry.album, place);
        if ended {
            // A non-gapless advance also calls the ordinary stop/seek saver.
            self.players.get_mut(m).unwrap().cur.as_mut().unwrap().album_listener = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Kind, Format, scan::{self, RawTrack}};
    use std::path::PathBuf;

    const PLAYER: &str = "02:aa:00:00:00:01";

    async fn rpc(server: &Arc<Server>, command: &[&str]) -> Value {
        let args = command.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        crate::commands::execute(server, &Default::default(), Some(PLAYER), &args).await.unwrap()
    }

    #[tokio::test]
    async fn continue_listening() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-album-{}", crate::security::random_hex(8)));
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(run(server.clone(), core));
        let raw = |title: &str, kind: Kind, n| RawTrack {
            path: PathBuf::from(format!("/test/{title}/{n}.mp3")),
            title: format!("Part {n}"), kind: Some(kind), album: title.into(),
            artists: vec!["Artist".into()], album_artists: vec!["Artist".into()],
            track_no: n, duration_ms: 120_000, format: Some(Format::Mp3),
            ..Default::default()
        };
        let tracks = vec![raw("Record", Kind::Music, 1), raw("Record", Kind::Music, 2), raw("Novel", Kind::Audiobook, 1)];
        let roots = [(PathBuf::from("/test/Record"), Kind::Music), (PathBuf::from("/test/Novel"), Kind::Audiobook)];
        let lib = &server.lib;
        lib.db.write(|c| scan::apply(c, &roots, tracks, &[])).unwrap();
        let album = |title| lib.db.read(|c| c.query_row("SELECT id FROM albums WHERE title = ?1", [title], |r| r.get::<_, u32>(0))).unwrap();
        let record = album("Record");
        let book = album("Novel");
        let songs = lib.album_track_ids(record);
        let chapter = lib.album_track_ids(book)[0];
        let _rx = server.call(|c| {
            let (tx, rx) = mpsc::channel(128);
            c.on_connect(Helo { device_id: 12, mac: PLAYER.into(), caps: vec!["mp3".into()], ..Default::default() },
                1, tx, "127.0.0.1".parse().unwrap());
            rx
        }).await;
        let select = format!("album_id:{record}");
        let listen = |c: &mut Core| {
            c.on_track_started(PLAYER, PLAYER, 0);
            let p = c.players.get_mut(PLAYER).unwrap();
            p.tr.elapsed_ms = 32_000;
            p.tr.stat_at = Instant::now();
            c.cmd_pause(PLAYER, Some(true));
        };
        // Song rows also load the whole album. They must not opt in.
        rpc(&server, &["playlistcontrol", "cmd:load", &select, "play_index:0", "restart:1"]).await;
        server.call(listen).await;
        assert_eq!(rpc(&server, &["listening"]).await["count"], 0);

        lib.save_book_progress(PLAYER, book, chapter, 20_000, 20_000);
        lib.db.write(|c| c.execute("UPDATE book_progress SET updated = 1", [])).unwrap();
        rpc(&server, &["playlistcontrol", "cmd:load", &select]).await;
        server.call(|c| {
            c.on_track_started(PLAYER, PLAYER, 0);
            c.queue_next(PLAYER, PLAYER);
        }).await;
        server.call(listen).await;
        let page = rpc(&server, &["listening", "0", "1"]).await;
        assert_eq!(page["count"], 1);
        assert_eq!(page["items"][0]["kind"], "album");
        assert_eq!(page["items"][0]["duration_ms"], 240_000);
        assert!((152_000..153_000).contains(&page["items"][0]["position_ms"].as_u64().unwrap()));
        let books = ["listening", "0", "1", "library_id:audiobooks"];
        let shelf = rpc(&server, &books).await;
        assert_eq!(shelf["count"], 1);
        assert_eq!(shelf["items"][0]["kind"], "book");
        assert!(lib.listening("another listener", None, Kind::Music).unwrap().is_empty());
        let restricted = lib.build_view("restricted", &crate::parental::Profile {
            allowed_artists: vec!["Different artist".into()], block_audiobooks: true, ..Default::default()
        }, None);
        for kind in [Kind::Music, Kind::Audiobook] {
            assert!(lib.listening(PLAYER, Some(&restricted), kind).unwrap().is_empty());
        }

        // A separate play of the same song must leave the bookmark intact.
        rpc(&server, &["playlistcontrol", "cmd:load", &format!("track_id:{}", songs[0])]).await;
        server.call(listen).await;
        assert_eq!(lib.album_resume(PLAYER, record).unwrap().0, songs[1]);

        rpc(&server, &["playlistcontrol", "cmd:load", &select, "resume:1"]).await;
        server.call(move |c| {
            let current = c.players[PLAYER].cur.as_ref().unwrap();
            assert_eq!(current.item, Item::Track(songs[1]));
            assert!((32_000..33_000).contains(&current.offset_ms));
            c.on_track_started(PLAYER, PLAYER, 0);
            c.on_underrun(PLAYER, PLAYER);
        }).await;
        assert_eq!(rpc(&server, &["listening"]).await["count"], 0);
        assert!(lib.album_resume(PLAYER, record).is_none());
        assert_eq!(rpc(&server, &books).await["count"], 1);
        // A short book can finish before the next periodic position save.
        server.call(move |c| {
            c.replace_queue(PLAYER, vec![Item::Track(chapter)], 0, true).unwrap();
            c.on_track_started(PLAYER, PLAYER, 0);
            c.on_underrun(PLAYER, PLAYER);
        }).await;
        assert_eq!(lib.book_progress(PLAYER, book).unwrap().book_ms, 120_000);
        assert_eq!(rpc(&server, &books).await["count"], 0);
        // The TV's Play album explicitly asks to start over.
        rpc(&server, &["playlistcontrol", "cmd:load", &select, "restart:1"]).await;
        server.call(listen).await;
        assert_eq!(lib.album_resume(PLAYER, record).unwrap().0, lib.album_track_ids(record)[0]);

        // Playback of a protected queue continues into the saved song, then
        // into an unrelated copy of that song without restarting the album.
        let tracks = lib.album_track_ids(record);
        lib.save_album_progress(PLAYER, record, Some((tracks[1], 22_000)));
        rpc(&server, &["playlistcontrol", "cmd:load", &format!("track_id:{}", tracks[0])]).await;
        server.call(|c| {
            c.on_track_started(PLAYER, PLAYER, 0);
            c.players.get_mut(PLAYER).unwrap().prefs.keep_queue = true;
        }).await;
        rpc(&server, &["playlistcontrol", "cmd:load", &select, "resume:1"]).await;
        server.call(move |c| {
            assert_eq!(c.players[PLAYER].queue.len(), 2);
            c.queue_add(PLAYER, vec![Item::Track(tracks[1])]).unwrap();
            c.queue_next(PLAYER, PLAYER);
            c.on_track_started(PLAYER, PLAYER, 0);
            assert_eq!(c.players[PLAYER].cur.as_ref().unwrap().offset_ms, 22_000);
            c.queue_next(PLAYER, PLAYER);
            c.on_track_started(PLAYER, PLAYER, 0);
        }).await;
        server.call(listen).await;
        assert!(lib.album_resume(PLAYER, record).is_none());
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}
