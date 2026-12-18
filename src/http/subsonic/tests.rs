//! Protocol tests using the real router with a temporary database, without
//! opening a socket, launching a client or touching the household library.
use super::*;
use axum::http::Request as HttpRequest;
use md5::{Digest, Md5};
use tower::ServiceExt;

struct Fixture {
    server: Arc<Server>,
    credentials: Value,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.server.cfg.data_dir);
    }
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("trill-subsonic-{}", crate::security::random_hex(12)));
        let (server, _rx) = Server::new(crate::config::Config {
            data_dir: dir.clone(),
            ..Default::default()
        });
        std::fs::write(dir.join("song.mp3"), b"0123456789").unwrap();
        server
            .lib
            .db
            .write(|c| {
                c.execute("INSERT INTO dirs(id,name,path,kind) VALUES(1,'Music',?,0)", [dir.to_string_lossy()])?;
                c.execute_batch(
                    "INSERT INTO users(id,name,role,created) VALUES(1,'A','adult',0),(2,'B','adult',0),(3,'C','child',0);
         INSERT INTO artists(id,name,sort,fold,roles) VALUES(1,'M & M','m','m m',1);
         INSERT INTO albums(id,key,kind,title,sort,artist_id,year,art_track,tracks,duration_ms)
            VALUES(1,'a',0,'First','first',1,2020,1,1,200000);
         INSERT INTO tracks(id,dir_id,file,kind,title,sort,album_id,track_no,year,duration_ms,size) VALUES
          (1,1,'song.mp3',0,'One <two>','one two',1,1,2020,200000,10),(2,1,'book.mp3',1,'Book','book',NULL,1,2020,2000,0);
         INSERT INTO track_artists VALUES(1,1,0,0);
         INSERT INTO genres(id,name,fold,used) VALUES(1,'Rock','rock',1);
         INSERT INTO track_genres VALUES(1,1);
         INSERT INTO fts(rowid,text,kind,ref) VALUES(4,'one two','t',1);",
                )
            })
            .unwrap();
        let credentials = auth::create(&server, 1, "Phone").unwrap();
        Self { server, credentials }
    }
    fn auth(&self) -> String {
        format!("c=test&v=1.16.1&apiKey={}", self.credentials["apiKey"].as_str().unwrap())
    }
    async fn send(&self, uri: &str, body: Option<&str>, range: Option<&str>) -> Response {
        let mut b = HttpRequest::builder()
            .uri(uri)
            .header("host", "localhost")
            .extension(ConnectInfo("127.0.0.1:8888".parse::<SocketAddr>().unwrap()));
        if let Some(value) = range {
            b = b.header("range", value)
        }
        if body.is_some() {
            b = b.method("POST").header("content-type", "application/x-www-form-urlencoded")
        }
        crate::http::router(self.server.clone())
            .oneshot(b.body(Body::from(body.unwrap_or("").to_owned())).unwrap())
            .await
            .unwrap()
    }
    async fn json(&self, path: &str) -> Value {
        let response = self.send(&format!("/rest/{path}&f=json"), None, None).await;
        assert_eq!(response.status(), 200);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()["subsonic-response"].take()
    }
    async fn ok(&self, path: &str) -> Value {
        let data = self.json(&format!("{path}&{}", self.auth())).await;
        assert_eq!(data["status"], "ok", "{path}: {data}");
        data
    }
}

#[tokio::test]
async fn login_formats_and_revocation() {
    let f = Fixture::new();
    let pass = f.credentials["password"].as_str().unwrap();
    let hex = pass.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let token = format!("{:x}", Md5::digest(format!("{pass}c19b2d")));
    for login in [format!("p={pass}"), format!("p=enc:{hex}"), format!("t={token}&s=c19b2d")] {
        let data = f.json(&format!("ping.view?u=A&v=1.13.0&c=test&{login}")).await;
        assert_eq!(data["status"], "ok");
        assert_eq!(data["type"], "Trill");
        assert_eq!(data["openSubsonic"], true)
    }
    assert_eq!(f.ok("tokenInfo?").await["tokenInfo"]["username"], "A");
    assert_eq!(f.ok("getUser?username=A").await["user"]["jukeboxRole"], false);
    assert!(auth::create(&f.server, 3, "Phone").is_err());
    for (params, code) in [
        ("u=A&p=bad", 40),
        ("apiKey=invalid", 44),
        ("apiKey=x&u=A", 43),
        ("u=A&p=abc&t=a&s=b", 43),
        ("u=A&t=no", 10),
    ] {
        assert_eq!(f.json(&format!("ping?c=c&v=1.16.1&{params}")).await["error"]["code"], code)
    }
    assert!(f.json("getOpenSubsonicExtensions?").await["openSubsonicExtensions"].is_array());
    f.server.lib.db.write(|c| c.execute("DELETE FROM subsonic_devices", [])).unwrap();
    assert_eq!(f.json(&format!("ping?{}", f.auth())).await["error"]["code"], 44);
    assert_eq!(f.json(&format!("ping?u=A&v=1.16&c=t&p={pass}")).await["error"]["code"], 40);
}

#[tokio::test]
async fn catalog_formats_and_paging() {
    let f = Fixture::new();
    std::fs::write(f.server.cfg.data_dir.join("song.lrc"), "[00:01.23]Hello").unwrap();
    let lyrics = f.ok("getLyricsBySongId?id=t1").await;
    assert_eq!(lyrics["lyricsList"]["structuredLyrics"][0]["line"][0]["start"], 1230);
    let response = f.send(&format!("/rest/getAlbum.view?{}&id=a1", f.auth()), None, None).await;
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
    let xml = roxmltree::Document::parse(std::str::from_utf8(&body).unwrap()).unwrap();
    assert_eq!(xml.root_element().tag_name().namespace(), Some("http://subsonic.org/restapi"));
    let song = xml.descendants().find(|e| e.tag_name().name() == "song").unwrap();
    assert_eq!(song.attribute("title"), Some("One <two>"));
    assert_eq!(song.attribute("artist"), Some("M & M"));
    assert_eq!(f.ok("getArtists?").await["artists"]["index"][0]["artist"][0]["id"], "r1");
    assert_eq!(f.ok("getArtist?id=r1").await["artist"]["album"][0]["id"], "a1");
    assert_eq!(f.ok("getMusicDirectory?id=a1").await["directory"]["child"][0]["id"], "t1");
    assert_eq!(f.ok("getGenres?").await["genres"]["genre"][0]["songCount"], 1);
    for path in [
        "getSongsByGenre?genre=Rock",
        "getRandomSongs?genre=Rock",
        "search3?query=",
        "search3?query=one",
        "getAlbumList2?type=byGenre&genre=Rock",
        "getAlbumList2?type=byYear&fromYear=2021&toYear=2019",
    ] {
        let data = f.ok(path).await.to_string();
        assert!(data.contains("t1"), "{path} {data}");
        assert!(!data.contains("Book"));
    }
    assert_eq!(f.ok("search3?query=&songOffset=1").await["searchResult3"]["song"], json!([]));
    let page = "search3?songCount=500&songOffset=0&albumCount=0&artistCount=0";
    let songs = f.ok(page).await;
    assert_eq!(songs["searchResult3"], f.ok(&format!("{page}&query=")).await["searchResult3"]);
    assert_eq!(songs["searchResult3"]["song"][0]["id"], "t1");
    assert_eq!(
        f.ok("search3?songCount=500&songOffset=500").await["searchResult3"]["song"],
        json!([])
    );
    assert_eq!(f.json(&format!("search3?{}", f.auth())).await["error"]["code"], 10);
    assert_eq!(f.json(&format!("getSong?id=t2&{}", f.auth())).await["error"]["code"], 70);
}

#[tokio::test]
async fn stream_ranges_scrobble_and_reports() {
    let f = Fixture::new();
    for method in ["stream", "download.view"] {
        let response = f.send(&format!("/rest/{method}?id=t1&{}", f.auth()), None, Some("bytes=2-5")).await;
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["content-range"], "bytes 2-5/10");
        assert_eq!(axum::body::to_bytes(response.into_body(), 16).await.unwrap(), &b"2345"[..]);
    }
    let path = f.server.cfg.data_dir.join("song.mp3");
    assert!(f.server.lib.stats_for(&path).is_none());
    f.ok("scrobble?id=t1&submission=false").await;
    assert_eq!(f.ok("getNowPlaying?").await["nowPlaying"]["entry"][0]["id"], "t1");
    f.ok("reportPlayback?mediaId=t1&mediaType=song&state=paused&positionMs=110000&ignoreScrobble=true")
        .await;
    assert_eq!(f.ok("getNowPlaying?").await["nowPlaying"]["entry"][0]["positionMs"], 110000);
    assert!(f.server.lib.stats_for(&path).is_none());
    f.ok("reportPlayback?mediaId=t1&mediaType=song&state=stopped&positionMs=110000")
        .await;
    assert_eq!(f.ok("getNowPlaying?").await["nowPlaying"]["entry"], json!([]));
    f.ok("scrobble?id=t1&id=t1&time=1000&time=2000").await;
    assert_eq!(f.server.lib.stats_for(&path).unwrap().0, 3);
    assert_eq!(f.ok("getAlbumList2?type=frequent").await["albumList2"]["album"][0]["id"], "a1");
}

#[tokio::test]
async fn personal_data_and_duplicate_tracks() {
    let f = Fixture::new();
    let body = format!("{}&f=json&name=My+Mix&songId=t1&songId=t1", f.auth());
    let response = f.send("/rest/createPlaylist.view", Some(&body), None).await;
    let data: Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(data["subsonic-response"]["playlist"]["songCount"], 2, "{data}");
    f.ok("updatePlaylist?playlistId=1&songIndexToRemove=0&name=Mix").await;
    assert_eq!(f.ok("getPlaylist?id=1").await["playlist"]["songCount"], 1);
    f.ok("savePlayQueue?id=t1&id=t1&current=t1&position=100").await;
    assert_eq!(f.ok("getPlayQueue?").await["playQueue"]["entry"].as_array().unwrap().len(), 2);
    f.ok("star?id=t1&artistId=r1&albumId=a1").await;
    f.ok("setRating?id=a1&rating=5").await;
    assert_eq!(f.ok("getStarred2?").await["starred2"]["album"][0]["userRating"], 5);
    assert_eq!(f.server.state.lock().favorites.len(), 2);
    let other = auth::create(&f.server, 2, "Laptop").unwrap();
    let auth = format!("v=1.16.1&c=c&apiKey={}", other["apiKey"].as_str().unwrap());
    assert_eq!(f.json(&format!("deletePlaylist?id=1&{auth}")).await["error"]["code"], 70);
    assert_eq!(f.json(&format!("getStarred2?{auth}")).await["starred2"]["album"], json!([]));
    assert!(f.json(&format!("getPlayQueue?{auth}")).await["playQueue"].is_null());
    f.ok("deletePlaylist?id=1").await;
    f.ok("unstar?id=t1&albumId=a1&artistId=r1").await;
    assert!(f.server.state.lock().favorites.is_empty());
}

#[tokio::test]
async fn private_and_mixed_playlists_are_protected() {
    let f = Fixture::new();
    let items = [crate::state::SavedItem::Url {
        url: "https://example.org/song".into(),
        title: "Radio".into(),
    }];
    users::save_playlist(&f.server.lib.db, 1, "Radio", &items).unwrap();
    assert_eq!(f.ok("getPlaylists?").await["playlists"]["playlist"][0]["readonly"], true);
    for method in [
        "deletePlaylist?id=1",
        "createPlaylist?playlistId=1&songId=t1",
        "updatePlaylist?playlistId=1&songIdToAdd=t1",
    ] {
        assert_eq!(f.json(&format!("{method}&{}", f.auth())).await["error"]["code"], 50);
    }
    assert_eq!(users::playlist_items(&f.server.lib.db, 1, 1).unwrap(), items);
    assert_eq!(
        f.json(&format!("savePlayQueue?id=t1&current=t2&{}", f.auth())).await["status"],
        "failed"
    );
    assert_eq!(
        f.json(&format!("jukeboxControl?action=start&{}", f.auth())).await["status"],
        "failed"
    );
}

#[tokio::test]
async fn admin_can_issue_and_revoke_but_clients_cannot_manage_access() {
    let f = Fixture::new();
    let db = &f.server.lib.db;
    db.write(|c| c.execute("UPDATE users SET role='admin' WHERE id=2", [])).unwrap();
    let cookie = |id| {
        let token = users::new_session(db, &users::get(db, id).unwrap(), "browser", None).unwrap();
        format!("{}={token}", users::SESSION_COOKIE)
    };
    let admin = cookie(2);
    let adult = cookie(1);
    let request = |method: &str, path: &str, cookie: &str| {
        let req = HttpRequest::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .extension(ConnectInfo("127.0.0.1:8888".parse::<SocketAddr>().unwrap()))
            .body(Body::from(if method == "PUT" {
                r#"{"label":"Kitchen radio"}"#
            } else {
                r#"{"label":"Kitchen tablet"}"#
            }))
            .unwrap();
        crate::http::router(f.server.clone()).oneshot(req)
    };
    let path = "/api/people/1/subsonic";
    for value in ["", adult.as_str()] {
        assert_eq!(request("POST", path, value).await.unwrap().status(), 403);
    }
    let issued = request("POST", path, &admin).await.unwrap();
    assert_eq!(issued.headers()["cache-control"], "no-store");
    let data: Value = serde_json::from_slice(&axum::body::to_bytes(issued.into_body(), 65536).await.unwrap()).unwrap();
    let key = data["apiKey"].as_str().unwrap();
    let list = request("GET", path, &admin).await.unwrap();
    let list: Value = serde_json::from_slice(&axum::body::to_bytes(list.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(list, json!({"devices":data["devices"]}));
    assert!(!list.to_string().contains(key));
    let ping = format!("ping?c=test&v=1.16.1&apiKey={key}");
    assert_eq!(f.json(&ping).await["status"], "ok");
    assert_eq!(data["id"], data["devices"][1]["id"]);
    let device = format!("{path}/{}", data["id"]);
    let overview = "/api/subsonic/devices";
    let devices = async |cookie: &str| {
        let response = request("GET", overview, cookie).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
        serde_json::from_slice::<Value>(&body).unwrap()["devices"].take()
    };
    assert_eq!(request("GET", overview, "").await.unwrap().status(), 403);
    assert_eq!(request("GET", overview, &cookie(3)).await.unwrap().status(), 403);
    auth::create(&f.server, 2, "Admin device").unwrap();
    let rows = devices(&admin).await;
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert!(!rows.to_string().contains(key));
    let row = &rows[1];
    assert_eq!(row["label"], "Kitchen tablet");
    assert_eq!(row["client"], "test");
    assert_eq!(row["address"], "127.0.0.1");
    assert!(row["last_seen"].is_number());
    assert!(rows[2]["last_seen"].is_null());
    let own = devices(&adult).await;
    assert_eq!(own.as_array().unwrap().len(), 2);
    assert!(own[0].get("address").is_none());
    assert_eq!(request("PUT", &device, &adult).await.unwrap().status(), 403);
    assert_eq!(request("PUT", &device, &admin).await.unwrap().status(), 200);
    let stream = f.send(&format!("/rest/stream?id=t1&apiKey={key}&v=1.16.1&c=App"), None, None).await;
    assert_eq!(stream.status(), 200);
    let rows = devices(&adult).await;
    assert_eq!(rows[0]["label"], "Kitchen radio");
    assert_eq!(rows[0]["client"], "App");
    assert!(rows[0]["playback"].is_null());
    let report = format!("reportPlayback?mediaId=t1&mediaType=song&positionMs=9000&apiKey={key}&v=1.16.1&c=App");
    assert_eq!(f.json(&format!("{report}&state=paused")).await["status"], "ok");
    let rows = devices(&admin).await;
    assert_eq!(rows[1]["playback"]["position"], 9);
    assert_eq!(rows[1]["playback"]["state"], "paused");
    assert_eq!(rows[1]["playback"]["track"], 1);
    assert_eq!(f.json(&format!("{report}&state=stopped")).await["status"], "ok");
    assert!(devices(&adult).await[0]["playback"].is_null());
    assert_eq!(request("DELETE", &device, &adult).await.unwrap().status(), 403);
    assert_eq!(request("DELETE", &device, &admin).await.unwrap().status(), 200);
    assert_eq!(f.json(&ping).await["error"]["code"], 44);
    assert_eq!(devices(&adult).await.as_array().unwrap().len(), 1);
    assert!(!db.read(|c| c.prepare("SELECT 1 FROM subsonic_activity")?.exists([])).unwrap());
    f.ok("ping?").await;
}

#[tokio::test]
async fn scrobbling_requires_admin_permission_and_listener_consent() {
    let f = Fixture::new();
    let db = &f.server.lib.db;
    db.write(|c| c.execute("UPDATE users SET role='admin' WHERE id=2", [])).unwrap();
    let cookie = |id| {
        let user = users::get(db, id).unwrap();
        let token = users::new_session(db, &user, "test", None).unwrap();
        format!("{}={token}", users::SESSION_COOKIE)
    };
    let personal = "/api/me/scrobbling";
    let admin = "/api/security/scrobbling";
    let request = |path: &str, cookie: String, body: Value| {
        let req = HttpRequest::builder().uri(path)
            .method(if path == admin { "PUT" } else { "POST" })
            .header("host", "localhost").header("cookie", cookie).header("content-type","application/json")
            .extension(ConnectInfo("127.0.0.1:8888".parse::<SocketAddr>().unwrap()))
            .body(Body::from(body.to_string())).unwrap();
        crate::http::router(f.server.clone()).oneshot(req)
    };
    let policy = json!({"service":"custom","base":"https://example.org","revision":0,"allowed":true});
    let connect = json!({"user":1,"service":"custom","revision":1,"action":"connect","token":"secret"});
    assert_eq!(request(admin, cookie(1), policy.clone()).await.unwrap().status(), 403);
    assert_eq!(request(admin, cookie(2), policy).await.unwrap().status(), 200);
    assert_eq!(request(personal, String::new(), connect.clone()).await.unwrap().status(), 401);
    assert_eq!(request(personal, cookie(2), connect.clone()).await.unwrap().status(), 400);
    assert_eq!(request(personal, cookie(1), connect).await.unwrap().status(), 200);
    let queued = || crate::scrobble::settings(db, Some(1)).unwrap()["custom"]["account"]["queued"].clone();
    f.ok("scrobble?id=t1&submission=false").await;
    f.ok("reportPlayback?mediaId=t1&mediaType=song&state=playing&positionMs=110000&ignoreScrobble=true").await;
    f.ok("scrobble?id=t1&time=1000").await;
    crate::scrobble::enqueue(db, 1, &f.server.lib.track(2).unwrap(), now());
    crate::scrobble::enqueue(db, 2, &f.server.lib.track(1).unwrap(), now());
    assert_eq!(queued(), 0);
    f.ok("reportPlayback?mediaId=t1&mediaType=song&state=playing&positionMs=110000").await;
    f.ok("reportPlayback?mediaId=t1&mediaType=song&state=stopped&positionMs=119000").await;
    assert_eq!(queued(), 1);
    f.ok("scrobble?id=t1").await;
    assert_eq!(queued(), 2);
    let disable = json!({"service":"custom","revision":1,"allowed":false});
    assert_eq!(request(admin, cookie(2), disable).await.unwrap().status(), 200);
    f.ok("scrobble?id=t1").await;
    assert_eq!(queued(), 0);
    let disconnect = json!({"user":1,"service":"custom","action":"disconnect","revision":2});
    assert_eq!(request(personal, cookie(1), disconnect).await.unwrap().status(), 200);
    assert!(queued().is_null());
}
