use super::*;
use crate::{
    core::{self, CoreMsg},
    queue::Item,
    slimproto::Helo,
};
use std::sync::atomic::Ordering::Relaxed;
const ROOM: &str = "02:12:34:56:78:90";
struct Fixture(Arc<Server>, tokio::task::JoinHandle<()>, mpsc::Receiver<Bytes>);
impl Drop for Fixture {
    fn drop(&mut self) {
        self.1.abort();
        let _ = std::fs::remove_dir_all(&self.0.cfg.data_dir);
    }
}
impl Fixture {
    fn new() -> Self {
        let mut cfg = crate::config::Config::default();
        cfg.cast.inputs = vec![format!("{ROOM}=Kitchen"), "02:ac:03:04:05:06=Other".into()];
        cfg.network.bind = [127, 0, 0, 1].into();
        cfg.data_dir = std::env::temp_dir().join(format!("trill-casting-{}", crate::security::random_hex(8)));
        let (server, rx) = Server::new(cfg);
        let task = tokio::spawn(core::run(server.clone(), rx));
        let (tx, rx) = mpsc::channel(256);
        server.core(CoreMsg::Connect {
            helo: Helo { device_id: 12, mac: ROOM.into(), ..Default::default() },
            conn_id: 1,
            tx,
            ip: [127, 0, 0, 1].into(),
        });
        Self(server, task, rx)
    }
    fn target(&self) -> Target {
        Target::parse(self.0.clone(), &format!("{ROOM}=Trill test"), ARIA).unwrap()
    }
    async fn audio(&mut self) -> Vec<u8> {
        tokio::time::timeout(Duration::from_secs(9), async {
            loop {
                let f = self.2.recv().await.unwrap();
                if f.get(2..7) != Some(b"strms") {
                    continue;
                }
                let plan = self.0.call(|c| c.players[ROOM].plans.back().unwrap().1.clone()).await;
                let (_, _, mut input) = crate::stream::open(plan).await.unwrap();
                while let Some(b) = input.recv().await {
                    let b = b.unwrap();
                    if b.iter().any(|s| *s != 0) {
                        return b.to_vec();
                    }
                }
            }
        })
        .await
        .expect("no decoded audio on the player")
    }
}

#[test]
fn one_permission_per_player() {
    let legacy = r#"[cast]
airplay_inputs = ["02:12:34:56:78:90=Kitchen"]
raop_inputs = ["02:12:34:56:78:90=Kitchen Classic"]
ariacast_inputs = ["02:ac:03:04:05:06=Studio"]
"#;
    let (cfg, _) = crate::config::parse(legacy).unwrap();
    assert_eq!(cfg.cast.inputs, ["02:12:34:56:78:90=Kitchen", "02:ac:03:04:05:06=Studio"]);
    let disabled = crate::config::parse(&format!("{legacy}inputs = []")).unwrap().0;
    assert!(disabled.cast.inputs.is_empty());
    let edited = crate::config::edit::edit_text(legacy, &[("cast.inputs".into(), serde_json::json!([]))], &[]).unwrap();
    assert!(!edited.contains("_inputs"));
    assert!(crate::config::parse(&edited).unwrap().0.cast.inputs.is_empty());
}

#[tokio::test]
async fn opted_out_room_blocks_group_casting() {
    let f = Fixture::new();
    let (tx, _rx) = mpsc::channel(64);
    const OTHER: &str = "02:11:22:33:44:55";
    f.0.core(CoreMsg::Connect {
        helo: Helo { device_id: 12, mac: OTHER.into(), ..Default::default() },
        conn_id: 2,
        tx,
        ip: [127, 0, 0, 1].into(),
    });
    f.0.call(|c| {
        for protocol in ["AriaCast", "AirPlay"] {
            assert!(c.start_input(OTHER, protocol, RATE, Tee::new()).is_none());
        }
        c.cmd_sync(OTHER, ROOM).unwrap();
        assert!(c.start_input(ROOM, "AirPlay", RATE, Tee::new()).is_none());
        c.cmd_unsync(OTHER);
        assert!(c.start_input(ROOM, "AriaCast", RATE, Tee::new()).is_some());
    })
    .await;
}

/// Home Assistant's Squeezebox library fails on a null artwork address.
#[tokio::test]
async fn a_stream_without_artwork_leaves_the_field_out() {
    let f = Fixture::new();
    f.0.call(|c| {
        let item = Item::Url { title: "Announcement".into(), url: "http://10.0.0.5:8123/api/tts_proxy/a.mp3".into() };
        c.players.get_mut(ROOM).unwrap().queue.append(vec![item]);
        let status = c.status(ROOM, Some(0), 10, "", false);
        assert_eq!(status["remoteMeta"]["title"], "Announcement");
        assert!(status["remoteMeta"].get("artwork_url").is_none());
        assert_eq!(status["playlist_loop"][0]["title"], "Announcement");
        assert!(status["playlist_loop"][0].get("artwork_url").is_none());
    })
    .await;
}

#[tokio::test]
async fn session_policy_and_queue() {
    let f = Fixture::new();
    assert!(Target::parse(f.0.clone(), "invalid=room", ARIA).is_none());
    f.0.call(|c| {
        let item = Item::Url { title: "Saved station".into(), url: "https://example.org/radio".into() };
        let p = c.players.get_mut(ROOM).unwrap();
        p.queue.append(vec![item.clone()]);
        p.prefs.baby_mode = true;
        assert!(c.start_input(ROOM, "AirPlay", RATE, Tee::new()).is_none());
        let p = c.players.get_mut(ROOM).unwrap();
        p.prefs.baby_mode = false;
        p.bedtime_end = Some(std::time::Instant::now() + Duration::from_secs(60));
        assert!(c.start_input(ROOM, "AriaCast", RATE, Tee::new()).is_none());
        c.players.get_mut(ROOM).unwrap().bedtime_end = None;
        c.server.state.lock().players.get_mut(ROOM).unwrap().casting = Some(false);
        c.reload_prefs(ROOM);
        assert!(c.start_input(ROOM, "AirPlay", RATE, Tee::new()).is_none());
        c.server.state.lock().players.get_mut(ROOM).unwrap().casting = Some(true);
        c.reload_prefs(ROOM);
        let p = c.players.get_mut(ROOM).unwrap();
        p.caps.max_rate = 44100;
        assert_eq!(c.input_rate(ROOM), RATE);
        let (_, seq) = c.start_input(ROOM, "AirPlay", RATE, Tee::new()).unwrap();
        assert!(c.start_input(ROOM, "AriaCast", RATE, Tee::new()).is_none());
        c.input_title(ROOM, seq, "Now playing".into());
        assert_eq!(c.status(ROOM, None, 1, "", true)["remoteMeta"]["title"], "Now playing");
        c.cmd_stop(ROOM);
        assert!(!c.input_active(ROOM, seq));
        assert_eq!(c.players[ROOM].queue.get(0), Some(&item));
    })
    .await;
}

fn player() -> Arc<output::Playback> {
    Arc::new(output::Playback { seq: 1, gain: 65536.into(), paused: false.into(), frames: 0.into() })
}
fn audio() -> mpsc::Receiver<Bytes> {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        for _ in 0..400 {
            if tx
                .send(Bytes::from([3300i16.to_le_bytes(), (-3300i16).to_le_bytes()].concat().repeat(352)))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    rx
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn aria_roundtrip() {
    let mut f = Fixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = aria::router(f.target());
    let serve = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap()
    });
    let p = player();
    let play = p.clone();
    let send = tokio::spawn(async move {
        aria::send(addr, audio(), play, serde_json::json!({"title":"Trill test"}), 48000).await.unwrap()
    });
    let bytes = f.audio().await;
    assert_eq!(&bytes[..4], &[228, 12, 28, 243]);
    assert!(p.frames.load(Relaxed) > 0);
    assert_eq!(
        f.0.call(|c| crate::stream::pcm_format(&c.players[ROOM].plans.back().unwrap().1)).await,
        Some((48000, 16, 2))
    );
    send.abort();
    serve.abort();
}

async fn air_roundtrip(classic: bool) {
    assert!(std::env::var("CI").is_ok(), "set CI=1 to disable test announcements");
    let mut f = Fixture::new();
    let mut receiver = airplay::receiver(f.target(), 0).unwrap();
    receiver.start().await.unwrap();
    let addr = SocketAddr::new([127, 0, 0, 1].into(), receiver.service_info().port);
    let dev = output::Device {
        addr,
        kind: if classic { RAOP } else { AIR },
        encrypted: false,
        name: "Local".into(),
        mac: "".into(),
    };
    let rx = audio();
    let mut task = tokio::task::spawn_blocking(move || send::play(dev, rx, player()));
    tokio::select! {
        result=&mut task=>panic!("sender ended before audio arrived: {result:?}"),
        bytes=f.audio()=>assert!(bytes.len()>=4)
    }
    receiver.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires loopback sockets and CI=1 to suppress Bonjour"]
async fn classic_roundtrip() {
    air_roundtrip(true).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires loopback sockets and CI=1 to suppress Bonjour"]
async fn airplay2_roundtrip() {
    air_roundtrip(false).await
}

#[tokio::test]
async fn live_stream_access_ends_with_session() {
    use axum::{body::Body, extract::ConnectInfo, http::Request};
    use tower::ServiceExt;
    let mut f = Fixture::new();
    let stream = Tee::new();
    stream.push(Bytes::from_static(b"12345678"));
    f.0.call(move |c| c.start_input(ROOM, "AriaCast", 48000, stream)).await.unwrap();
    let path = loop {
        let b = f.2.recv().await.unwrap();
        if b.get(2..7) == Some(b"strms") {
            break std::str::from_utf8(&b[30..]).unwrap().split_whitespace().nth(1).unwrap().to_owned();
        }
    };
    let request = |path: &str| {
        let mut req = Request::get(path).header("host", "localhost").body(Body::empty()).unwrap();
        req.extensions_mut().insert(ConnectInfo("127.0.0.1:19000".parse::<SocketAddr>().unwrap()));
        crate::http::router(f.0.clone()).oneshot(req)
    };
    assert_eq!(request(path.split_once("&input=").unwrap().0).await.unwrap().status(), 404);
    let response = request(&path).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "audio/L16;rate=48000;channels=2");
    f.0.call(|c| c.cmd_stop(ROOM)).await;
    assert_eq!(request(&path).await.unwrap().status(), 404);
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn bridge_routes_live_input_to_an_aria_player() {
    let mut f = Fixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = aria::router(f.target());
    let serve = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap()
    });
    const OUT: &str = "02:ac:03:04:05:06";
    let dev = output::Device { addr, kind: ARIA, encrypted: false, name: "Aria".into(), mac: OUT.into() };
    let bridge = tokio::spawn(output::run(f.0.clone(), dev));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !f.0.call(|c| c.connected(OUT)).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let tee = Tee::new();
    tee.push(Bytes::from(vec![30; 44100 * 4]));
    f.0.call(move |c| {
        c.cmd_volume(OUT, 85);
        assert!(c.cmd_sync(OUT, ROOM).is_err());
        c.start_input(OUT, "AirPlay", 44100, tee).unwrap()
    })
    .await;
    let data = f.audio().await;
    assert_eq!(data.len(), 3840);
    f.0.call(|c| c.cmd_stop(OUT)).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.0.call(|c| c.casting(ROOM)).await {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    bridge.abort();
    serve.abort();
}

#[tokio::test]
async fn phone_input_keeps_public_receivers_opt_in_and_honours_room_rules() {
    let f = Fixture::new();
    f.0.call(|c| {
        c.players.get_mut(ROOM).unwrap().prefs.casting = None;
        assert!(c.start_input(ROOM, "AirPlay", RATE, Tee::new()).is_none());
        let (_, seq) = c.start_phone_input(ROOM, RATE, Tee::new()).unwrap();
        assert!(c.input_active(ROOM, seq));
        assert!(c.start_phone_input(ROOM, RATE, Tee::new()).is_none());
        c.stop_group(ROOM);
        let p = c.players.get_mut(ROOM).unwrap();
        p.prefs.casting = Some(false);
        assert!(c.start_phone_input(ROOM, RATE, Tee::new()).is_none());
        let p = c.players.get_mut(ROOM).unwrap();
        p.prefs.casting = None;
        p.prefs.baby_mode = true;
        assert!(c.start_phone_input(ROOM, RATE, Tee::new()).is_none());
    }).await;
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn phone_stream_admission_audio_and_teardown() {
    use crate::users;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::{Message, client::IntoClientRequest}};

    let mut f = Fixture::new();
    let db = &f.0.lib.db;
    let session = |input| {
        let id = users::save(db, None, &serde_json::from_value(input).unwrap()).unwrap();
        let user = users::get(db, id).unwrap();
        let token = users::new_session(db, &user, "Phone", None).unwrap();
        format!("{}={token}", users::SESSION_COOKIE)
    };
    let cookie = session(serde_json::json!({"name":"Listener","role":"admin","pin":"2431"}));
    let child = session(serde_json::json!({"name":"Child","role":"child","profile":"Kids"}));
    let saved = Item::Url { title: "Original".into(), url: "https://example.org/radio".into() };
    let item = saved.clone();
    f.0.call(move |c| c.players.get_mut(ROOM).unwrap().queue.append(vec![item])).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = crate::http::router(f.0.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap()
    });
    let http = crate::http_client().no_proxy().build().unwrap();
    let targets = format!("http://{addr}/api/audio-share/targets?from=phone");
    assert_eq!(http.get(&targets).send().await.unwrap().status(), 401);
    assert!(!http.get(&targets).header("cookie", child).send().await.unwrap().status().is_success());
    let rooms = http.get(&targets).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(rooms.status(), 200);
    let rooms: serde_json::Value = serde_json::from_slice(&rooms.bytes().await.unwrap()).unwrap();
    assert_eq!(rooms["rooms"][0]["id"], ROOM);
    let request = |from: &str, group: &str| {
        let url = format!("ws://{addr}/api/audio-share/stream?from={from}&id={ROOM}&group={group}");
        let mut req = url.into_client_request().unwrap();
        req.headers_mut().insert("cookie", cookie.parse().unwrap());
        req
    };
    assert!(connect_async(request(ROOM, ROOM)).await.is_err());
    assert!(connect_async(request("phone", "stale")).await.is_err());
    let mut cross_site = request("phone", ROOM);
    cross_site.headers_mut().insert("origin", "https://example.org".parse().unwrap());
    assert!(connect_async(cross_site).await.is_err());
    let (mut ws, _) = connect_async(request("phone", ROOM)).await.unwrap();
    let hello = ws.next().await.unwrap().unwrap();
    let format: serde_json::Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
    let size = format["bytes"].as_u64().unwrap() as usize;
    assert!(matches!(size, 3528 | 3840));
    ws.send(Message::Binary(vec![0; size].into())).await.unwrap();
    ws.send(Message::Ping(Bytes::new())).await.unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Pong(_)))));
    assert!(!f.0.call(|c| c.casting(ROOM)).await);
    ws.send(Message::Binary(vec![42; size].into())).await.unwrap();
    assert_eq!(ws.next().await.unwrap().unwrap().to_text().unwrap(), "playing");
    assert_eq!(f.audio().await, vec![42; size]);
    let status = f.0.call(|c| c.status(ROOM, None, 1, "", true)).await;
    assert_eq!(status["live_input"], "Phone audio");
    assert_eq!(status["suspended_tracks"], 1);
    ws.close(None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while f.0.call(|c| c.casting(ROOM)).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(f.0.call(|c| c.players[ROOM].queue.get(0).cloned()).await, Some(saved));
    task.abort();
}
