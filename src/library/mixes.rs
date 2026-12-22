//! Ready-to-play mixes for the music home page. The returned tracks are the
//! actual selection, so pressing play keeps the artists and covers shown.
use super::query::{View, Where};
use super::*;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
enum Theme {
    #[serde(rename = "In rotation")]
    Rotation,
    #[serde(rename = "Deep cuts")]
    DeepCuts,
    Rediscover,
    #[serde(rename = "Library shuffle")]
    Shuffle,
}

#[derive(Serialize)]
pub struct Mixes {
    mixes: Vec<Mix>,
    play_for_me: Vec<TrackId>,
}

#[derive(Serialize)]
struct Mix {
    title: Theme,
    subtitle: String,
    covers: Vec<TrackId>,
    track_ids: Vec<TrackId>,
}

struct Song {
    id: TrackId,
    album: Option<AlbumId>,
    artist: ArtistId,
    name: String,
    title: String,
    plays: u32,
    last: i64,
    rating: u32,
}

#[derive(Default)]
struct Selection {
    mixes: Vec<Mix>,
    used: HashSet<(ArtistId, String)>,
}

impl Selection {
    fn add(&mut self, title: Theme, songs: Vec<Song>, min: usize) {
        // Prefer a different artist for each slot, then make another pass
        // through the artists if necessary. Keep small collections playable.
        let mut artists = HashMap::<ArtistId, usize>::new();
        let mut seen = self.used.clone();
        let mut pool = Vec::new();
        for song in songs {
            if !seen.insert((song.artist, song.title.clone())) { continue; }
            let count = artists.entry(song.artist).or_default();
            pool.push((*count, song));
            *count += 1;
        }
        if pool.len() < min { return; }
        pool.sort_by_key(|(round, _)| *round);
        let mut names = Vec::new();
        let mut albums = HashSet::new();
        let mut covers = Vec::new();
        let mut track_ids = Vec::new();
        for (_, song) in pool.into_iter().take(24) {
            self.used.insert((song.artist, song.title));
            if names.len() < 3 && !song.name.is_empty() && !names.contains(&song.name) {
                names.push(song.name);
            }
            if covers.len() < 4 && (song.album.is_none() || albums.insert(song.album)) {
                // A different track on this album could be blocked.
                covers.push(song.id);
            }
            track_ids.push(song.id);
        }
        let subtitle = names.join(", ");
        self.mixes.push(Mix { title, subtitle, covers, track_ids });
    }

    // Start with something familiar, and space discoveries between recent
    // and older favourites. Empty pools drop out as the queue fills.
    fn finish(self) -> Mixes {
        use Theme::*;
        let mut play_for_me = Vec::new();
        let mut pools: Vec<_> = self.mixes.iter().map(|m| (m.title, m.track_ids.iter())).collect();
        while play_for_me.len() < 24 {
            let before = play_for_me.len();
            for theme in [Rotation, Rediscover, DeepCuts, Rotation, Shuffle] {
                if let Some((_, songs)) = pools.iter_mut().find(|(t, _)| *t == theme)
                    && let Some(id) = songs.next()
                {
                    play_for_me.push(*id);
                    if play_for_me.len() == 24 { break; }
                }
            }
            if play_for_me.len() == before { break; }
        }
        Mixes { mixes: self.mixes, play_for_me }
    }
}

pub(super) fn rediscover_cutoff() -> i64 {
    chrono::Utc::now().timestamp() - 42 * 86_400
}

impl Library {
    pub fn mixes(&self, views: &[&View], clean: bool, favourites: &[String], seed: u32) -> DbResult<Mixes> {
        // Only the seed travels in browser history. Recheck permissions and
        // reselect from the current library each time this page is visited.
        let mut rng = fastrand::Rng::with_seed(u64::from(seed));
        let order = query::shuffle_order(seed, "t.id");
        let mut w = Where::default();
        w.and(&format!("t.kind = 0 AND NOT {}", dj::LIKELY_BOOK), []);
        if clean {
            w.and("(t.flags & ?) = 0", [flags::EXPLICIT.into()]);
        }
        for view in views {
            // Probe each candidate instead of materialising the whole view.
            w.and("EXISTS (SELECT 1 FROM allowed WHERE profile = ? AND kind = 't' AND id = t.id)",
                [view.profile.clone().into()]);
        }
        self.db.read(|db| {
            // Start with the stats / artist indexes, applying all the rules
            // before taking a sample. Fetch metadata only for that short list.
            let fetch = |from: &str, order: &str| -> DbResult<Vec<Song>> {
                let mut st = db.prepare(&format!(
                    "SELECT t.id, t.album_id, COALESCE(ar.id, 0), COALESCE(ar.name, ''), t.title,
                            COALESCE(s.plays, 0), COALESCE(s.last_played, 0), COALESCE(s.rating, 0)
                     FROM tracks t JOIN dirs d ON d.id = t.dir_id
                     LEFT JOIN stats s ON s.path = d.path || '/' || t.file
                     LEFT JOIN albums al ON al.id = t.album_id
                     LEFT JOIN track_artists ta ON ta.track_id = t.id AND ta.role = 0 AND ta.pos = 0
                     LEFT JOIN artists ar ON ar.id = COALESCE(ta.artist_id, al.artist_id)
                     WHERE t.id IN (SELECT t.id FROM {from} WHERE 1{} {order} LIMIT 240) ORDER BY t.id", w.sql))?;
                st.query_map(rusqlite::params_from_iter(&w.vals), |r| {
                    let title: String = r.get(4)?;
                    let key = fold(title.split(['(', '[']).next().unwrap_or_default());
                    Ok(Song {
                        id: r.get(0)?, album: r.get(1)?, artist: r.get(2)?, name: r.get(3)?,
                        title: if key.is_empty() { title } else { key },
                        plays: r.get(5)?, last: r.get(6)?, rating: r.get(7)?,
                    })
                })?.collect()
            };
            let ids = |set: &HashSet<u32>| set.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            let now = chrono::Utc::now().timestamp();
            let cutoff = rediscover_cutoff();
            let mut current = fetch(&format!("stats s {STATS_TRACK}"),
                &format!("AND s.last_played >= {cutoff} ORDER BY s.last_played DESC"))?;
            let mut saved = HashSet::new();
            if !favourites.is_empty() {
                // Resolve both types of favourite in one indexed lookup.
                let albums: Vec<_> = favourites.iter().filter_map(|url| url.strip_prefix("trill:album:")?.parse().ok()).collect();
                let paths: rusqlite::vtab::array::Array = std::rc::Rc::new(favourites.iter()
                    .filter_map(|url| crate::fields::url_to_path(url))
                    .map(|path| path.to_string_lossy().into_owned().into()).collect());
                let mut st = db.prepare(&format!(
                    "SELECT t.id FROM (SELECT value AS path FROM rarray(?1)) s {STATS_TRACK}
                     UNION ALL SELECT id FROM tracks WHERE album_id IN rarray(?2)"))?;
                saved = st.query_map([paths, id_array(&albums)], |r| r.get(0))?.collect::<DbResult<_>>()?;
                current.extend(fetch("tracks t NOT INDEXED", &format!("AND t.id IN ({}) ORDER BY {order}", ids(&saved)))?);
            }
            let mut unique = HashSet::new();
            current.retain(|song| unique.insert(song.id));
            let mut trends = HashMap::<ArtistId, u32>::new();
            let mut ranked: Vec<_> = current.into_iter().map(|song| {
                let score = 8 * u32::from(saved.contains(&song.id)) + 3 * song.plays.saturating_add(1).ilog2()
                    + song.rating / 10 + 3 * u32::from(song.last >= now - 7 * 86_400);
                if song.artist != 0 && song.name != "Various Artists" {
                    *trends.entry(song.artist).or_default() += score;
                }
                (score + rng.u32(0..7), song)
            }).collect();
            ranked.sort_unstable_by_key(|(score, _)| Reverse(*score));
            let mut selection = Selection::default();
            selection.add(Theme::Rotation, ranked.into_iter().map(|(_, song)| song).collect(), 4);

            if !trends.is_empty() {
                let mut ranked: Vec<_> = trends.into_iter().collect();
                ranked.sort_unstable_by_key(|(artist, score)| (Reverse(*score), *artist));
                let artists = ranked.into_iter().take(12).map(|(artist, _)| artist).collect();
                let mut cuts = fetch("track_artists ta CROSS JOIN tracks t ON t.id = ta.track_id",
                    &format!("AND ta.artist_id IN ({}) AND ta.role = 0 AND ta.pos = 0 ORDER BY {order}", ids(&artists)))?;
                cuts.retain(|song| song.plays == 0);
                rng.shuffle(&mut cuts);
                selection.add(Theme::DeepCuts, cuts, 4);
            }
            // Walk down the play-count index until we have enough songs.
            // Sorting by plays after a date scan looks up every old file.
            let mut past = fetch(&format!("stats s INDEXED BY stats_plays {STATS_TRACK}"),
                &format!("AND s.last_played > 0 AND s.last_played < {cutoff} ORDER BY s.plays DESC"))?;
            past.sort_by_cached_key(|song| Reverse(song.plays.saturating_add(1).ilog2() * 3 + song.rating / 10 + rng.u32(0..8)));
            selection.add(Theme::Rediscover, past, 4);
            if selection.mixes.len() < 3 {
                // Sample by rowid on large libraries. Fall back to a full
                // shuffle for small libraries, sparse ids or narrow views.
                let max: u32 = db.query_row("SELECT COALESCE(max(id), 0) FROM tracks", [], |r| r.get(0))?;
                let mut shuffle = Vec::new();
                if max > 1024 {
                    let sample = (0..240).map(|_| rng.u32(1..=max)).collect();
                    shuffle = fetch("tracks t NOT INDEXED", &format!("AND t.id IN ({})", ids(&sample)))?;
                }
                if shuffle.len() < 96 {
                    shuffle = fetch("tracks t", &format!("ORDER BY {order}"))?;
                }
                rng.shuffle(&mut shuffle);
                let min = if selection.mixes.is_empty() { 1 } else { 4 };
                selection.add(Theme::Shuffle, shuffle, min);
            }
            Ok(selection.finish())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::scan::{RawTrack, apply};

    #[test]
    fn recent_unheard_and_older_plays_make_distinct_mixes() {
        let root = std::env::temp_dir().join(format!("trill-mixes-{}", fastrand::u64(..)));
        std::fs::create_dir(&root).unwrap();
        let lib = Library::open(&root.join("trill.db")).unwrap();
        let songs = (0..6).flat_map(|i| ["recent", "old", "unheard", "recent (live)"].map(|song| RawTrack {
            kind: Some(Kind::Music), path: format!("/music/{i}/{song}.mp3").into(),
            title: song.into(), artists: vec![format!("Artist {i}")],
            album: format!("Album {i}"), ..Default::default()
        })).collect();
        lib.db.write(|c| apply(c, &[("/music".into(), Kind::Music)], songs, &[])).unwrap();
        for i in 0..5 {
            lib.record_play(Path::new(&format!("/music/{i}/old.mp3")));
        }
        lib.db.write(|c| c.execute("UPDATE stats SET last_played = 1", [])).unwrap();
        for i in 0..5 {
            lib.record_play(Path::new(&format!("/music/{i}/recent.mp3")));
        }
        let Mixes { mixes, play_for_me } = lib.mixes(&[], false, &[], 42).unwrap();
        assert_eq!(mixes.len(), 3);
        assert_eq!(play_for_me.len(), 15);
        assert_eq!(play_for_me.iter().collect::<HashSet<_>>().len(), 15);
        assert_eq!(play_for_me[..3], [mixes[0].track_ids[0], mixes[2].track_ids[0], mixes[1].track_ids[0]]);
        for (mix, (title, song)) in mixes.iter().zip([(Theme::Rotation, "recent"), (Theme::DeepCuts, "unheard"), (Theme::Rediscover, "old")]) {
            assert_eq!(mix.title, title);
            assert_eq!(mix.covers.len(), 4);
            assert!(mix.covers.iter().all(|id| mix.track_ids.contains(id)));
            let tracks = lib.tracks_info(&mix.track_ids);
            assert_eq!(tracks.len(), 5);
            assert!(tracks.iter().all(|t| t.title == song && t.artist_names() != "Artist 5"));
        }
        // On a newer server there may be no long-ago plays yet.
        lib.db.write(|c| c.execute("UPDATE stats SET last_played = unixepoch()", [])).unwrap();
        lib.db.write(|c| c.execute_batch(
            "WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM ids WHERE i < 2000)
             INSERT INTO tracks(dir_id, file, kind, title, sort)
             SELECT (SELECT min(id) FROM dirs), i || '.mp3', 0, 'Extra ' || i, 'extra' FROM ids"
        )).unwrap();
        let Mixes { mixes, play_for_me } = lib.mixes(&[], false, &[], 42).unwrap();
        assert_eq!(play_for_me.len(), 24);
        assert_eq!(lib.mixes(&[], false, &[], 42).unwrap().play_for_me, play_for_me);
        assert_ne!(lib.mixes(&[], false, &[], 43).unwrap().play_for_me, play_for_me);
        assert_eq!(mixes[2].title, Theme::Shuffle);
        assert_eq!(mixes[2].track_ids.len(), 24);
        let count: usize = mixes.iter().map(|m| m.track_ids.len()).sum();
        assert_eq!(mixes.iter().flat_map(|m| &m.track_ids).collect::<HashSet<_>>().len(), count);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn mixes_respect_the_person_and_player_before_playback() {
        use crate::{access::Caller, commands::execute, parental::Profile, server::Server, users::{Role, User}};
        use serde_json::json;

        let mut cfg = crate::config::Config::default();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-mixes-rpc-{}", fastrand::u64(..)));
        let (server, rx) = Server::new(cfg);
        let task = tokio::spawn(crate::core::run(server.clone(), rx));
        let lib = &server.lib;
        let cmd = ["mixes".into()];
        let anon = Caller::default();
        assert_eq!(execute(&server, &anon, None, &cmd).await.unwrap(), json!({"mixes":[], "play_for_me":[]}));
        let mut songs = (0..6).map(|i| RawTrack {
            kind: Some(Kind::Music), path: format!("/music/{i}/song.mp3").into(),
            title: format!("Song {i}"), album: format!("Album {i}"), artists: vec![format!("Artist {i}")],
            genres: vec!["Pop".into()], year: 1993, explicit: Some(i == 5), duration_ms: 120_000, format: Some(Format::Mp3), ..Default::default()
        }).collect::<Vec<_>>();
        songs.push(RawTrack { kind: Some(Kind::Audiobook), path: "/books/Story/01.mp3".into(), title: "Story".into(), ..Default::default() });
        let roots = [("/music".into(), Kind::Music), ("/books".into(), Kind::Audiobook)];
        lib.db.write(|c| apply(c, &roots, songs, &[])).unwrap();
        let path = |i| PathBuf::from(format!("/music/{i}/song.mp3"));
        let track = |i| lib.find_track_by_path(&path(i)).unwrap();
        let player = "02:aa:00:00:00:23";
        {
            let mut state = server.state.lock();
            state.profiles.insert("restricted".into(), Profile {
                blocked_artists: vec!["Artist 4".into()], ..Default::default()
            });
            let p = state.players.entry(player.into()).or_default();
            p.profile = Some("restricted".into());
            p.assumed_user = Some(14);
            p.baby_mode = true;
            for i in 0..4 {
                state.favorites.push(crate::state::Favorite {
                    player: Some("u:14".into()), title: format!("Song {i}"),
                    url: if i == 0 {
                        format!("trill:album:{}", lib.track(track(i)).unwrap().album_id.unwrap())
                    } else { crate::fields::track_url(&path(i)) },
                });
            }
        }
        let guest = execute(&server, &anon, Some(player), &cmd).await.unwrap();
        // The same offline player must not show blocked albums in the
        // filtered random strip, the full grid, or the category previews.
        let picks = ["albums", "0", "72", "sort:random", "shuffle_seed:13", "album_history:unplayed", "decade:1990"].map(String::from);
        let records = execute(&server, &anon, Some(player), &picks).await.unwrap();
        assert_eq!(records["count"], 5);
        assert!(!records["albums_loop"].as_array().unwrap().iter().any(|a| a["album"] == "Album 4"));
        for category in ["years", "genres"] {
            let query = [category, "0", "5000", "previews:1"].map(String::from);
            let response = execute(&server, &anon, Some(player), &query).await.unwrap();
            assert_eq!(response[format!("{category}_loop")][0]["preview"]["album_count"], 5);
        }
        assert_eq!(guest["mixes"][0]["title"], "Library shuffle");
        assert_eq!(guest["play_for_me"], guest["mixes"][0]["track_ids"]);
        let visible: HashSet<_> = (0..4).map(|i| track(i) as u64).collect();
        for field in ["track_ids", "covers"] {
            let ids = guest["mixes"][0][field].as_array().unwrap().iter().filter_map(serde_json::Value::as_u64).collect::<HashSet<_>>();
            assert_eq!(ids, visible);
        }
        let caller = Caller { user: Some(User {
            id: 14, role: Role::Adult, name: "Listener".into(), pin_hash: None, google: None, profile: None, book_age: None, announce: None,
        }), ..Default::default() };
        assert_eq!(execute(&server, &caller, None, &cmd).await.unwrap()["mixes"][0]["title"], "In rotation");
        server.state.lock().favorites.clear();
        crate::prefs::update(&lib.db, 14, &json!({"hide_explicit":true})).unwrap();
        let clean = execute(&server, &caller, None, &cmd).await.unwrap();
        let ids = clean["mixes"][0]["track_ids"].as_array().unwrap();
        assert_eq!(ids.len(), 5);
        assert!(!ids.contains(&json!(track(5))));
        // The ordinary queue command takes the exact selection in order.
        let (tx, _rx) = tokio::sync::mpsc::channel(128);
        server.call(move |c| {
            let helo = crate::slimproto::Helo { device_id: 12, mac: player.into(), caps: vec!["mp3".into()], ..Default::default() };
            c.on_connect(helo, 1, tx, "127.0.0.1".parse().unwrap());
        }).await;
        let ordered: Vec<TrackId> = serde_json::from_value(guest["mixes"][0]["track_ids"].clone()).unwrap();
        let list = ordered.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let load = ["playlistcontrol".into(), "cmd:load".into(), format!("track_id:{list}")];
        execute(&server, &caller, Some(player), &load).await.unwrap();
        let queue = server.call(move |c| c.players[player].queue.iter().cloned().collect::<Vec<_>>()).await;
        assert_eq!(queue, ordered.into_iter().map(crate::queue::Item::Track).collect::<Vec<_>>());
        task.abort();
        let _ = std::fs::remove_dir_all(&server.cfg.data_dir);
    }
}
