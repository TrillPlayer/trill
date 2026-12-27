//! Queue sections are inferred from the same play order that the transport
//! consumes. All checks and edits run in one turn of the player actor.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    Next,
    Add,
    After,
    Auto,
}

impl Core {
    pub fn queue_revision(&self, id: &str) -> String {
        let m = self.master_of(id);
        let Some(p) = self.players.get(&m) else {
            return String::new();
        };
        // Include the master and cursor: a sync change or a song ending may
        // change the meaning of an edit without changing the playlist stamp.
        format!(
            "{}/{}/{}/{}/{}/{}",
            self.group(&m).join(","),
            p.playlist_ts.to_bits(),
            self.queue_index(&m),
            p.queue.context.pending,
            p.queue.context.finished,
            p.prefs.keep_queue
        )
    }

    pub fn check_revision(&self, id: &str, revision: Option<&str>) -> Result<(), String> {
        if revision.is_some_and(|r| r != self.queue_revision(id)) {
            return Err("The queue changed. Try again from the updated queue.".into());
        }
        Ok(())
    }

    pub(super) fn queue_status(&self, m: &str, result: &mut Map<String, Value>) {
        let p = &self.players[m];
        let q = &p.queue;
        let index = self.queue_index(m);
        let mut sections = Vec::new();
        let mut manual = 0;
        let mut after = false;
        if !q.is_empty() && !q.context.pending && !q.context.finished {
            sections.push(json!({"start":index, "kind":"current"}));
        }
        let runs = q.sections(index);
        for (i, &(start, role)) in runs.iter().enumerate() {
            sections.push(json!({"start":start, "kind":role}));
            if role.requested() {
                manual += runs.get(i + 1).map_or(q.len(), |r| r.0) - start;
            }
            after |= role == Role::Source;
        }
        result.insert("queue_revision".into(), json!(self.queue_revision(m)));
        result.insert("queue_sections".into(), json!(sections));
        result.insert("queue_source".into(), json!(q.context.source));
        result.insert("queue_key".into(), json!(q.context.key));
        result.insert("queue_manual".into(), json!(manual));
        result.insert(
            "queue_can_after".into(),
            json!(
                after
                    && !q.context.key.starts_with("book:")
                    && p.cur.as_ref().is_none_or(|c| c.book.is_none())
            ),
        );
        result.insert("queue_finished".into(), json!(q.context.finished));
        result.insert("queue_pending".into(), json!(q.context.pending));
    }

    pub fn enqueue(
        &mut self,
        id: &str,
        items: Vec<Item>,
        action: Placement,
    ) -> Result<(usize, usize), String> {
        let m = self.master_of(id);
        let (items, _) = self.without_explicit(&m, items, None)?;
        if items.is_empty() {
            return Err("No playable tracks".into());
        }
        self.server.prepare_lyrics(&items);
        let index = self.queue_index(&m);
        let p = self.players.get_mut(&m).ok_or("Unknown player")?;
        let q = &mut p.queue;
        let idle = q.is_empty() || q.context.finished;
        let first = q.upcoming(index);
        // A book's parts are one continuous recording.
        let book = !idle
            && (q.context.key.starts_with("book:")
                || p.cur.as_ref().is_some_and(|c| c.book.is_some()));
        let (at, role) = match action {
            Placement::Auto => (q.len(), Role::Auto),
            Placement::Next if !book => (first, Role::Manual),
            Placement::Add if !book => {
                let end = q.manual_end(index);
                let trailing = end > first && q.role(end - 1) == Role::After;
                (end, if trailing { Role::After } else { Role::Manual })
            }
            Placement::Next => (q.insertion(index, Role::Source), Role::After),
            Placement::Add | Placement::After => {
                let at = q.insertion(index, Role::After);
                let role = if book || at > q.insertion(index, Role::Manual) {
                    Role::After
                } else {
                    Role::Manual
                };
                (at, role)
            }
        };
        if role != Role::Auto {
            for item in &items {
                if let Item::Track(t) = item {
                    q.rejected.retain(|x| x != t);
                }
            }
        }
        let n = q.insert_as(at, items, role);
        if idle {
            p.index = at;
            q.context.pending = true;
            q.context.finished = false;
            q.context.source.clear();
            q.context.key.clear();
        } else if !q.context.pending {
            self.shift_positions(&m, |pos| Some(if pos >= at { pos + n } else { pos }));
            self.drop_stale_next(&m);
        }
        self.touch_playlist(&m);
        self.notify(
            id,
            &[
                "playlist",
                if action == Placement::Next {
                    "inserttracks"
                } else {
                    "addtracks"
                },
                &n.to_string(),
            ],
        );
        Ok((at, n))
    }

    pub(super) fn finish_pending(&mut self, master: &str, index: usize) {
        let p = self.players.get_mut(master).unwrap();
        if p.queue.context.pending && index >= p.queue.len() {
            p.queue.context.pending = false;
            p.queue.context.finished = !p.queue.is_empty();
            p.index = 0;
        }
    }

    pub fn clear_requests(
        &mut self,
        id: &str,
        range: Option<std::ops::Range<usize>>,
    ) -> Result<usize, String> {
        let m = self.master_of(id);
        let index = self.queue_index(&m);
        let p = self.players.get_mut(&m).ok_or("Unknown player")?;
        let first = p.queue.upcoming(index);
        let range = range.unwrap_or(first..p.queue.len());
        if range.start < first || range.end > p.queue.len() || range.is_empty() {
            return Err("Those tracks are no longer queued".into());
        }
        let removed = p.queue.remove_requests(range);
        if removed.is_empty() {
            return Ok(0);
        }
        self.finish_pending(&m, index);
        self.shift_positions(&m, |i| {
            let n = removed.partition_point(|&pos| pos < i);
            (removed.get(n) != Some(&i)).then_some(i - n)
        });
        self.drop_stale_next(&m);
        self.touch_playlist(&m);
        self.notify(id, &["playlist", "delete"]);
        Ok(removed.len())
    }

    /// A source row is an occurrence, not just a track. Keep all requests
    /// when jumping within the same ordered source, including repeated songs.
    pub fn jump_source(
        &mut self,
        id: &str,
        items: Vec<Item>,
        index: usize,
        key: &str,
    ) -> Result<(), String> {
        let m = self.master_of(id);
        let (items, index) = self.without_explicit(&m, items, Some(index))?;
        let current = self.queue_index(&m);
        let p = self.players.get_mut(&m).ok_or("Unknown player")?;
        let q = &mut p.queue;
        let Some(mut target) = q
            .source_position(&items, index)
            .filter(|_| !key.is_empty() && key == q.context.key)
        else {
            return Err("This collection changed. Open it again to play the new order.".into());
        };
        // Rotate skipped requests behind the selected song, in request order.
        if target > current {
            let first = current + 1;
            let end = q.insertion(current, Role::Manual).min(target);
            if end > first {
                q.move_block(first, end, target + 1);
                target -= end - first;
                self.touch_playlist(&m);
            }
        }
        self.cmd_jump(id, target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{
        Format, Kind,
        scan::{self, RawTrack},
    };
    use std::path::PathBuf;

    const PLAYER: &str = "02:ab:00:00:00:01";

    async fn command(server: &Arc<Server>, args: &[&str]) -> Result<Value, String> {
        let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        crate::commands::execute(server, &Default::default(), Some(PLAYER), &args).await
    }

    #[tokio::test]
    async fn queue_requests() {
        let mut cfg = crate::config::Config::default();
        cfg.data_dir =
            std::env::temp_dir().join(format!("trill-requests-{}", crate::security::random_hex(8)));
        let dir = cfg.data_dir.clone();
        let (server, core) = Server::new(cfg);
        let task = tokio::spawn(run(server.clone(), core));
        let song = |album: &str, title: &str, n| RawTrack {
            path: PathBuf::from(format!("/test/{album}/{title}.mp3")),
            title: title.into(),
            kind: Some(Kind::Music),
            album: album.into(),
            artists: vec!["Artist".into()],
            album_artists: vec!["Artist".into()],
            track_no: n,
            duration_ms: 120_000,
            format: Some(Format::Mp3),
            ..Default::default()
        };
        let mut tracks: Vec<_> = (1..=8).map(|i| song("Eight", &i.to_string(), i)).collect();
        for (album, names) in [("Three", ["A", "B", "C"]), ("Extra", ["X", "Y", "Z"])] {
            for (i, name) in names.iter().enumerate() {
                tracks.push(song(album, name, (i + 1) as u16));
            }
        }
        let lib = &server.lib;
        lib.db
            .write(|c| scan::apply(c, &[(PathBuf::from("/test"), Kind::Music)], tracks, &[]))
            .unwrap();
        let album = |name: &str| {
            lib.db
                .read(|c| {
                    c.query_row("SELECT id FROM albums WHERE title = ?1", [name], |r| {
                        r.get::<_, u32>(0)
                    })
                })
                .unwrap()
        };
        let source = format!("album_id:{}", album("Eight"));
        let three = format!("album_id:{}", album("Three"));
        let ids = lib.album_track_ids(album("Extra"));
        let xy = format!("track_id:{},{}", ids[0], ids[1]);
        let z = format!("track_id:{}", ids[2]);
        let _rx = server
            .call(|c| {
                let (tx, rx) = mpsc::channel(1024);
                c.on_connect(
                    Helo {
                        device_id: 12,
                        mac: PLAYER.into(),
                        caps: vec!["mp3".into()],
                        ..Default::default()
                    },
                    1,
                    tx,
                    "127.0.0.1".parse().unwrap(),
                );
                rx
            })
            .await;
        let status = || command(&server, &["status", "0", "50"]);
        let sequence = |st: &Value| {
            st["playlist_loop"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["title"].as_str().unwrap())
                .collect::<String>()
        };
        for (action, items, expected) in [
            ("cmd:insert", &z, "123ZXY45678"),
            ("cmd:add", &z, "123XYZ45678"),
            ("cmd:after", &z, "123XY45678Z"),
            ("cmd:insert", &three, "123ABCXY45678"),
            ("cmd:add", &three, "123XYABC45678"),
            ("cmd:after", &three, "123XY45678ABC"),
        ] {
            command(
                &server,
                &["playlistcontrol", "cmd:load", &source, "play_index:2"],
            )
            .await
            .unwrap();
            let seq = server
                .call(|c| c.players[PLAYER].cur.as_ref().unwrap().seq)
                .await;
            command(&server, &["playlistcontrol", "cmd:add", &xy])
                .await
                .unwrap();
            let st = status().await.unwrap();
            assert_eq!(sequence(&st), "123XY45678");
            assert_eq!(st["queue_manual"], 2);
            let stale = format!("queue_revision:{}", st["queue_revision"].as_str().unwrap());
            command(&server, &["playlistcontrol", action, items])
                .await
                .unwrap();
            for cmd in [
                vec!["playlistcontrol", "cmd:load", &three, &stale],
                vec!["playlist", "delete", "3", &stale],
                vec!["playlist", "clearmanual", &stale],
            ] {
                assert!(
                    command(&server, &cmd)
                        .await
                        .unwrap_err()
                        .contains("queue changed")
                );
            }
            assert_eq!(sequence(&status().await.unwrap()), expected);
            command(&server, &["playlist", "clearmanual"])
                .await
                .unwrap();
            let st = status().await.unwrap();
            assert_eq!(sequence(&st), "12345678");
            assert_eq!(st["playlist_cur_index"], "2");
            assert_eq!(st["queue_manual"], 0);
            assert_eq!(
                server
                    .call(|c| c.players[PLAYER].cur.as_ref().unwrap().seq)
                    .await,
                seq
            );
        }
        command(&server, &["pause", "1"]).await.unwrap();
        let edit = command(&server, &["playlistcontrol", "cmd:add", &xy])
            .await
            .unwrap();
        assert_eq!(status().await.unwrap()["mode"], "pause");
        let rev = format!(
            "queue_revision:{}",
            edit["queue_revision"].as_str().unwrap()
        );
        command(&server, &["playlist", "undoadd", "3", "2", &rev])
            .await
            .unwrap();
        assert_eq!(sequence(&status().await.unwrap()), "12345678");
        assert_eq!(status().await.unwrap()["mode"], "pause");
        command(&server, &["playlistcontrol", "cmd:add", &xy])
            .await
            .unwrap();
        command(
            &server,
            &[
                "playlistcontrol",
                "cmd:load",
                &source,
                "play_index:5",
                "reuse:1",
            ],
        )
        .await
        .unwrap();
        let st = status().await.unwrap();
        assert_eq!(sequence(&st), "123456XY78");
        assert_eq!(st["playlist_cur_index"], "5");
        command(&server, &["playlist", "move", "6", "8"])
            .await
            .unwrap();
        assert_eq!(status().await.unwrap()["queue_manual"], 1);
        command(&server, &["playlist", "clear"]).await.unwrap();
        command(&server, &["playlistcontrol", "cmd:add", &xy])
            .await
            .unwrap();
        command(&server, &["playlistcontrol", "cmd:insert", &z])
            .await
            .unwrap();
        let st = status().await.unwrap();
        assert_eq!(sequence(&st), "ZXY");
        assert_eq!(st["mode"], "stop");
        assert_eq!(st["queue_pending"], true);
        assert_eq!(st["queue_manual"], 3);
        command(&server, &["playlist", "index", "2"]).await.unwrap();
        server
            .call(|c| {
                c.on_track_started(PLAYER, PLAYER, 0);
                c.on_underrun(PLAYER, PLAYER);
            })
            .await;
        assert_eq!(status().await.unwrap()["queue_finished"], true);
        // Skipping while stopped plays, even past either end of the queue.
        for (from, skip, to) in [("0", "+1", "1"), ("2", "+1", "0"), ("0", "-1", "0"), ("2", "-1", "1")] {
            command(&server, &["playlist", "index", from]).await.unwrap();
            command(&server, &["stop"]).await.unwrap();
            assert_eq!(status().await.unwrap()["mode"], "stop");
            command(&server, &["playlist", "index", skip]).await.unwrap();
            let st = status().await.unwrap();
            assert_eq!((&st["mode"], &st["playlist_cur_index"]), (&json!("play"), &json!(to)), "{skip} from {from}");
        }
        // While playing, skipping past the end still finishes the queue.
        command(&server, &["playlist", "index", "2"]).await.unwrap();
        command(&server, &["playlist", "index", "+1"]).await.unwrap();
        let st = status().await.unwrap();
        assert_eq!(st["mode"], "stop");
        assert_eq!(st["queue_finished"], true);
        command(&server, &["playlistcontrol", "cmd:add", &three])
            .await
            .unwrap();
        let st = status().await.unwrap();
        assert_eq!(st["playlist_cur_index"], "3");
        assert_eq!(st["mode"], "stop");
        assert_eq!(st["queue_manual"], 3);
        command(&server, &["playlist", "move", "3", "5"])
            .await
            .unwrap();
        let st = status().await.unwrap();
        assert_eq!(sequence(&st), "ZXYBCA");
        assert_eq!(st["playlist_cur_index"], "3");
        command(&server, &["playlist", "clearmanual"])
            .await
            .unwrap();
        assert_eq!(status().await.unwrap()["queue_finished"], true);

        // A decoder has already accepted the next source song. The edit must
        // leave the current stream alone, then advance to the requested song.
        command(&server, &["playlistcontrol", "cmd:load", &source])
            .await
            .unwrap();
        let stream = server
            .call(|c| {
                c.on_track_started(PLAYER, PLAYER, 0);
                c.queue_next(PLAYER, PLAYER);
                assert!(c.players[PLAYER].next.is_some());
                c.players[PLAYER].cur.as_ref().unwrap().seq
            })
            .await;
        command(&server, &["playlistcontrol", "cmd:insert", &z])
            .await
            .unwrap();
        server
            .call(move |c| {
                assert_eq!(c.players[PLAYER].cur.as_ref().unwrap().seq, stream);
                c.on_track_started(PLAYER, PLAYER, 0);
                assert_eq!(c.players[PLAYER].cur.as_ref().unwrap().pos, 1);
            })
            .await;
        assert_eq!(status().await.unwrap()["playlist_loop"][1]["title"], "Z");
        // A "best of" mix that a search offers plays with the params it came with.
        let offered = command(&server, &["bestof", "suggest", "term:best of art"]).await.unwrap();
        assert_eq!((&offered["count"], &offered["suggest_loop"][0]["name"]), (&json!(1), &json!("Artist")));
        let params = offered["suggest_loop"][0]["params"][0].as_str().unwrap();
        assert_eq!(command(&server, &["bestof", "play", params]).await.unwrap()["count"], 10);
        assert_eq!(status().await.unwrap()["playlist_tracks"], 10);
        assert!(command(&server, &["bestof", "play"]).await.is_err());
        task.abort();
        let _ = std::fs::remove_dir_all(dir);
    }
}
