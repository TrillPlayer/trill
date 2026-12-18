use super::*;

#[test]
fn threshold_seeks_repeats_and_listener_switches() {
    let mut play = Progress::new(Some(1), 0);
    for t in 1..=10 {
        assert_eq!(play.advance(Some(1), t * 1000, 60_000), None);
    }
    play.seek(30_000);
    for t in 31..50 {
        assert_eq!(play.advance(Some(1), t * 1000, 60_000), None);
    }
    assert_eq!(play.advance(Some(1), 50_000, 60_000), Some((1, play.start)));
    play.seek(0);
    for t in 1..=60 {
        assert_eq!(play.advance(Some(1), t * 1000, 60_000), None);
    }
    let mut play = Progress::new(None, 0);
    for t in 1..=30 {
        assert_eq!(play.advance(None, t * 1000, 600_000), None);
    }
    for t in 31..=230 {
        assert_eq!(play.advance(Some(1), t * 1000, 600_000), None);
    }
    for t in 231..471 {
        assert_eq!(play.advance(Some(2), t * 1000, 600_000), None);
    }
    assert_eq!(play.advance(Some(2), 471_000, 600_000), Some((2, play.start)));
    let mut short = Progress::new(Some(1), 0);
    for t in 1..=30 {
        assert_eq!(short.advance(Some(1), t * 1000, 30_000), None);
    }
}

#[test]
fn signed_requests_and_listen_payload() {
    let s = Service {
        name: "lastfm".into(),
        allowed: true,
        key: "abcd".into(),
        secret: "xyz".into(),
        base: String::new(),
        revision: 0,
    };
    let mut fields = BTreeMap::from([("method", "auth.getToken".to_string())]);
    s.sign(&mut fields);
    assert_eq!(fields["api_sig"], "3a949e961e70f7cde13299eb31f4a28c");
    let song = Song {
        artist: "A & B".into(),
        title: "Song".into(),
        album: "Album".into(),
        duration: 123456,
        start: 1700000000,
    };
    let data = song.listen();
    assert_eq!(data["listen_type"], "single");
    assert_eq!(data["payload"][0]["listened_at"], song.start);
    let meta = &data["payload"][0]["track_metadata"];
    assert_eq!(meta["artist_name"], song.artist);
    assert_eq!(meta["track_name"], song.title);
    assert_eq!(meta["release_name"], song.album);
    assert_eq!(meta["additional_info"]["duration_ms"], song.duration);
    assert_eq!(
        destination("https://host.example/apis/listenbrainz/").unwrap().path(),
        "/apis/listenbrainz/1/submit-listens"
    );
    for bad in [
        "http://host.example",
        "http://127.1",
        "https://10.0.0.1",
        "https://me@host.example",
        "https://host.example/?t=x",
        "https://host.example/#fragment",
    ] {
        assert!(destination(bad).is_err());
    }
}

#[tokio::test]
async fn queue_retries_and_services_do_not_leak_credentials() {
    let path = std::env::temp_dir().join(format!("trill-scrobble-{}.db", crate::security::random_hex(12)));
    let db = Db::open(&path).unwrap();
    let policy = |revision, base: &str, allowed| {
        serde_json::from_value(json!({"service":"custom","revision":revision,"base":base,"allowed":allowed})).unwrap()
    };
    let action = |revision, action: &str| {
        serde_json::from_value(json!({"service":"custom","revision":revision,"user":1,"action":action,"token":"private-key"}))
            .unwrap()
    };
    db.write(|c| c.execute_batch("INSERT INTO users(id,name,role,created) VALUES(1,'A','adult',0),(2,'B','adult',0)"))
        .unwrap();
    let last = serde_json::from_value(json!({"service":"lastfm","revision":0,"allowed":true,
        "key":"a".repeat(32),"secret":"b".repeat(32)}))
    .unwrap();
    configure(&db, last).unwrap();
    let mut service = Service::get(&db, "lastfm").unwrap();
    assert_ne!(service.secret, vec![b'b'; 32]);
    service.unlock(&db).unwrap();
    assert_eq!(service.secret, vec![b'b'; 32]);
    assert!(!settings(&db, None).unwrap().to_string().contains(&"b".repeat(32)));
    assert!(edit(&db, 1, action(0, "connect")).await.is_err());
    configure(&db, policy(0, "https://example.org", true)).unwrap();
    assert!(edit(&db, 2, action(1, "connect")).await.is_err());
    edit(&db, 1, action(1, "connect")).await.unwrap();
    assert!(!settings(&db, Some(1)).unwrap().to_string().contains("private-key"));
    for user in [None, Some(2)] {
        assert!(settings(&db, user).unwrap()["custom"]["account"].is_null());
    }
    let queue = || {
        db.write(|c| {
            c.execute(
                "INSERT INTO scrobble_queue(account,song) SELECT id,'{}' FROM scrobble_accounts",
                [],
            )
        })
        .unwrap()
    };
    queue();
    let job = next(&db).unwrap().unwrap();
    assert_ne!(job.token, b"private-key");
    assert_eq!(
        secrets::open(&db, &job.service.context(1), job.token.clone()).unwrap(),
        "private-key"
    );
    assert!(secrets::open(&db, &job.service.context(2), job.token.clone()).is_err());
    finish(&db, &job, Err(Failure::Retry)).unwrap();
    assert!(next(&db).unwrap().is_none());
    assert_eq!(settings(&db, Some(1)).unwrap()["custom"]["account"]["queued"], 1);
    edit(&db, 1, action(1, "pause")).await.unwrap();
    assert_eq!(settings(&db, Some(1)).unwrap()["custom"]["account"]["queued"], 0);
    edit(&db, 1, action(1, "resume")).await.unwrap();
    queue();
    finish(&db, &next(&db).unwrap().unwrap(), Ok(())).unwrap();
    assert!(settings(&db, Some(1)).unwrap()["custom"]["account"]["last_sent"].is_number());
    queue();
    configure(&db, policy(1, "", false)).unwrap();
    assert_eq!(settings(&db, Some(1)).unwrap()["custom"]["account"]["queued"], 0);
    assert!(edit(&db, 1, action(2, "resume")).await.is_err());
    configure(&db, policy(2, "https://other.example.org", true)).unwrap();
    assert!(settings(&db, Some(1)).unwrap()["custom"]["account"].is_null());
    assert!(edit(&db, 1, action(1, "connect")).await.is_err());
    edit(&db, 1, action(3, "connect")).await.unwrap();
    queue();
    db.write(|c| c.execute("DELETE FROM users WHERE id=1", [])).unwrap();
    assert_eq!(
        db.read(|c| c.query_row("SELECT count(*) FROM scrobble_queue", [], |r| r.get::<_, i64>(0)))
            .unwrap(),
        0
    );
    drop(db);
    std::fs::remove_file(path.with_extension("scrobble.key")).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn self_hosted_delivery() {
    use axum::{Json, Router, http::HeaderMap, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    crate::outbound::configure(&[address]);
    let app = Router::new().route(
        "/apis/listenbrainz/1/submit-listens",
        post(|headers: HeaderMap, Json(data): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Token local-test");
            assert_eq!(data["payload"][0]["track_metadata"]["artist_name"], "A & B");
            Json(json!({"status":"ok"}))
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let service = Service {
        name: "custom".into(),
        allowed: true,
        key: String::new(),
        secret: Vec::new(),
        base: format!("http://{address}/apis/listenbrainz"),
        revision: 1,
    };
    let song = Song {
        artist: "A & B".into(),
        title: "Song".into(),
        album: "Album".into(),
        duration: 123456,
        start: 1700000000,
    };
    service.submit(&client().unwrap(), "local-test", &song).await.unwrap();
    server.abort();
}
