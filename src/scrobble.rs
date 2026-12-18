//! Scrobbling is opt-in twice. Only an admin can choose destinations, and
//! each listener authorises their own accounts. No network I/O on the core.
use crate::library::{Db, DbResult, Kind, SharedLibrary, TrackInfo};
use crate::outbound;
use md5::{Digest, Md5};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

mod secrets;
#[cfg(test)]
mod tests;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS scrobble_services(
  service TEXT PRIMARY KEY, allowed INTEGER NOT NULL DEFAULT 0,
  api_key TEXT NOT NULL DEFAULT '', secret BLOB NOT NULL DEFAULT X'', base TEXT NOT NULL DEFAULT '',
  revision INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO scrobble_services(service) VALUES ('lastfm'),('librefm'),('listenbrainz'),('custom');
CREATE TABLE IF NOT EXISTS scrobble_accounts(
  id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER NOT NULL, service TEXT NOT NULL,
  token BLOB NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, connected INTEGER NOT NULL,
  last_sent INTEGER, error TEXT, UNIQUE(user_id,service)
);
CREATE TABLE IF NOT EXISTS scrobble_queue(
  id INTEGER PRIMARY KEY AUTOINCREMENT, account INTEGER NOT NULL, song TEXT NOT NULL,
  due INTEGER NOT NULL DEFAULT 0, attempts INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS scrobble_due ON scrobble_queue(due);
CREATE TRIGGER IF NOT EXISTS scrobble_user_deleted AFTER DELETE ON users BEGIN
  DELETE FROM scrobble_accounts WHERE user_id=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS scrobble_account_deleted AFTER DELETE ON scrobble_accounts BEGIN
  DELETE FROM scrobble_queue WHERE account=OLD.id;
END;
"#;

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Keep this with the current song on the group master. Accumulate advances
/// in playback, excluding seek offsets, stalls and time spent paused.
#[derive(Clone, Debug)]
pub struct Progress {
    user: Option<i64>,
    start: i64,
    position: u32,
    heard: u32,
    sent: bool,
}

impl Progress {
    pub fn new(user: Option<i64>, position: u32) -> Self {
        Self {
            user,
            start: now(),
            position,
            heard: 0,
            sent: false,
        }
    }

    pub fn seek(&mut self, position: u32) {
        self.position = position;
    }

    pub fn advance(&mut self, user: Option<i64>, position: u32, duration: u32) -> Option<(i64, i64)> {
        if self.sent || duration <= 30_000 {
            return None;
        }
        if user != self.user {
            *self = Self::new(user, position);
            return None;
        }
        let user = user?;
        self.heard += position.saturating_sub(self.position).min(3000);
        self.position = position;
        if self.heard < duration.div_ceil(2).min(240_000) {
            return None;
        }
        self.sent = true;
        Some((user, self.start))
    }
}

#[derive(Serialize, Deserialize)]
struct Song {
    artist: String,
    title: String,
    album: String,
    duration: u32,
    start: i64,
}

pub fn enqueue(db: &Db, user: i64, track: &TrackInfo, start: i64) {
    if track.kind != Kind::Music || track.duration_ms <= 30_000 || track.title.trim().is_empty() {
        return;
    }
    let artist = track.artist_names();
    let artist = if artist.is_empty() {
        track.album_artist.as_ref().map(|a| a.1.clone()).unwrap_or_default()
    } else {
        artist
    };
    if artist.trim().is_empty() {
        return;
    }
    let song = Song {
        artist,
        title: track.title.clone(),
        album: track.album.clone(),
        duration: track.duration_ms,
        start,
    };
    let song = serde_json::to_string(&song).expect("serialisable song");
    // Never backfill history from before a connection or its last re-enable.
    if let Err(e) = db.write(|c| {
        c.execute(
            "INSERT INTO scrobble_queue(account,song)
         SELECT a.id,? FROM scrobble_accounts a JOIN scrobble_services USING(service)
         WHERE user_id=? AND enabled AND allowed AND connected<=? AND ?<=unixepoch()+60",
            params![song, user, start, start],
        )
    }) {
        tracing::warn!("Could not queue scrobble: {e}");
    }
}

struct Service {
    name: String,
    allowed: bool,
    revision: i64,
    key: String,
    secret: Vec<u8>,
    base: String,
}

impl Service {
    fn read(row: &rusqlite::Row<'_>) -> DbResult<Self> {
        Ok(Self {
            name: row.get("service")?,
            allowed: row.get("allowed")?,
            revision: row.get("revision")?,
            key: row.get("api_key")?,
            secret: row.get("secret")?,
            base: row.get("base")?,
        })
    }

    fn get(db: &Db, name: &str) -> DbResult<Self> {
        db.read(|c| c.query_row("SELECT * FROM scrobble_services WHERE service=?", [name], Self::read))
    }

    fn context(&self, user: i64) -> String {
        format!("{user}:{}:{}", self.name, self.base)
    }

    fn unlock(&mut self, db: &Db) -> Result<(), &'static str> {
        if self.name == "lastfm" {
            self.secret = secrets::open(db, &self.key, std::mem::take(&mut self.secret))?.into_bytes();
        }
        Ok(())
    }

    fn fm(&self) -> Option<(&str, &str)> {
        match self.name.as_str() {
            "lastfm" => Some(("https://ws.audioscrobbler.com/2.0/", "https://www.last.fm/api/auth/")),
            "librefm" => Some(("https://libre.fm/2.0/", "https://libre.fm/api/auth/")),
            _ => None,
        }
    }

    fn sign(&self, fields: &mut BTreeMap<&str, String>) {
        // GNU FM accepts an application identifier without registration.
        let key = if self.name == "librefm" { "trill" } else { &self.key };
        fields.insert("api_key", key.to_owned());
        let mut hash = Md5::new();
        for (k, v) in fields.iter() {
            hash.update(k);
            hash.update(v);
        }
        hash.update(&self.secret);
        fields.insert("api_sig", format!("{:x}", hash.finalize()));
        fields.insert("format", "json".into());
    }

    async fn fm_request(&self, client: &reqwest::Client, mut fields: BTreeMap<&str, String>) -> Result<Value, Failure> {
        let (url, _) = self.fm().ok_or(Failure::Rejected)?;
        self.sign(&mut fields);
        let request = if fields["method"].starts_with("auth.") {
            client.get(url).query(&fields)
        } else {
            client.post(url).form(&fields)
        };
        let data = response(request).await?;
        match data
            .get("error")
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        {
            Some(11 | 16 | 29) => Err(Failure::Retry),
            Some(_) => Err(Failure::Rejected),
            None => Ok(data),
        }
    }

    async fn begin(&self) -> Result<Value, &'static str> {
        let (_, auth) = self.fm().ok_or("Choose Last.fm or Libre.fm")?;
        let data = self
            .fm_request(&client()?, BTreeMap::from([("method", "auth.getToken".into())]))
            .await
            .map_err(|_| "Could not start authorisation. Check the service and API settings.")?;
        let token = data["token"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or("Missing authorisation token")?;
        let mut link = reqwest::Url::parse(auth).unwrap();
        link.query_pairs_mut()
            .append_pair("api_key", if self.name == "librefm" { "trill" } else { &self.key })
            .append_pair("token", token);
        Ok(json!({"url":link.as_str(),"token":token}))
    }

    async fn connect(&self, token: &str) -> Result<String, &'static str> {
        if token.is_empty() || token.len() > 512 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Enter a valid token");
        }
        if self.fm().is_some() {
            let data = self
                .fm_request(
                    &client()?,
                    BTreeMap::from([("method", "auth.getSession".into()), ("token", token.into())]),
                )
                .await
                .map_err(|_| "Approve access on the service first, or start again.")?;
            return data["session"]["key"]
                .as_str()
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .ok_or("Could not get a session");
        }
        if self.name == "listenbrainz" {
            let data = response(
                client()?
                    .get("https://api.listenbrainz.org/1/validate-token")
                    .header("Authorization", format!("Token {token}")),
            )
            .await
            .map_err(|_| "Could not verify your ListenBrainz token")?;
            if data["valid"] != true {
                return Err("ListenBrainz rejected this token");
            }
        }
        // Compatible servers need only implement submit-listens.
        Ok(token.to_owned())
    }

    async fn submit(&self, client: &reqwest::Client, token: &str, song: &Song) -> Result<(), Failure> {
        if self.fm().is_some() {
            let mut fields = BTreeMap::from([
                ("method", "track.scrobble".into()),
                ("sk", token.into()),
                ("artist", song.artist.clone()),
                ("track", song.title.clone()),
                ("timestamp", song.start.to_string()),
                ("duration", (song.duration / 1000).to_string()),
            ]);
            if !song.album.is_empty() {
                fields.insert("album", song.album.clone());
            }
            let result = self.fm_request(client, fields).await?;
            let accepted = &result["scrobbles"]["@attr"]["accepted"];
            if accepted != 1 && accepted != "1" {
                return Err(Failure::Rejected);
            }
        } else {
            let base = if self.name == "listenbrainz" {
                "https://api.listenbrainz.org"
            } else {
                &self.base
            };
            let url = destination(base).map_err(|_| Failure::Rejected)?;
            let body = song.listen();
            let data = response(
                client
                    .post(url)
                    .header("Authorization", format!("Token {token}"))
                    .header("Content-Type", "application/json")
                    .body(body.to_string()),
            )
            .await?;
            if data["status"] != "ok" {
                return Err(Failure::Rejected);
            }
        }
        Ok(())
    }
}

impl Song {
    fn listen(&self) -> Value {
        let mut meta = json!({"artist_name":self.artist,"track_name":self.title,
            "additional_info":{"submission_client":"Trill","submission_client_version":env!("CARGO_PKG_VERSION"),"duration_ms":self.duration}});
        if !self.album.is_empty() {
            meta["release_name"] = json!(self.album);
        }
        json!({"listen_type":"single","payload":[{"listened_at":self.start,"track_metadata":meta}]})
    }
}

fn client() -> Result<reqwest::Client, &'static str> {
    outbound::client()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| "Could not create scrobbling client")
}

fn destination(base: &str) -> Result<reqwest::Url, &'static str> {
    let invalid = "Use an HTTPS API base URL or a LAN address allowed in network.private_media";
    let url = outbound::url(&format!("{}/1/submit-listens", base.trim_end_matches('/'))).map_err(|_| invalid)?;
    let private = url
        .host_str()
        .and_then(|h| h.trim_matches(['[', ']']).parse().ok())
        .is_some_and(|ip| !outbound::public_ip(ip));
    if url.query().is_some() || url.fragment().is_some() || (url.scheme() != "https" && !private) {
        return Err(invalid);
    }
    Ok(url)
}

#[derive(Debug)]
enum Failure {
    Retry,
    Rejected,
}

async fn response(request: reqwest::RequestBuilder) -> Result<Value, Failure> {
    let response = request.send().await.map_err(|_| Failure::Retry)?;
    let status = response.status();
    if status.is_server_error() || status.as_u16() == 429 {
        return Err(Failure::Retry);
    }
    if !status.is_success() {
        return Err(Failure::Rejected);
    }
    let bytes = outbound::bounded(response, 64 * 1024).await.map_err(|_| Failure::Retry)?;
    serde_json::from_slice(&bytes).map_err(|_| Failure::Rejected)
}

/// Settings responses deliberately omit all credentials and submission data.
pub fn settings(db: &Db, user: Option<i64>) -> DbResult<Value> {
    db.read(|c| {
        let mut services = json!({});
        let mut query = c.prepare(
            "SELECT s.*,a.id,a.enabled,a.last_sent,a.error,
             (SELECT count(*) FROM scrobble_queue WHERE account=a.id) AS queued
             FROM scrobble_services s LEFT JOIN scrobble_accounts a ON a.service=s.service AND a.user_id=?",
        )?;
        let mut rows = query.query([user])?;
        while let Some(row) = rows.next()? {
            let s = Service::read(row)?;
            let mut v = json!({"allowed":s.allowed,"revision":s.revision,"base":s.base,"configured":match s.name.as_str(){
                "lastfm"=>!s.key.is_empty(),"custom"=>!s.base.is_empty(),_=>true}});
            if user.is_some() && row.get::<_, Option<i64>>("id")?.is_some() {
                v["account"] = json!({"enabled":row.get::<_,bool>("enabled")?, "last_sent":row.get::<_,Option<i64>>("last_sent")?,
                    "error":row.get::<_,Option<String>>("error")?,"queued":row.get::<_,i64>("queued")?});
            }
            services[&s.name] = v;
        }
        Ok(services)
    })
}

#[derive(Deserialize)]
pub struct Policy {
    service: String,
    revision: i64,
    allowed: bool,
    #[serde(default)]
    key: String,
    #[serde(default)]
    secret: String,
    #[serde(default)]
    base: String,
}

const STORAGE: &str = "Could not save scrobbling settings";
const STALE: &str = "Scrobbling settings changed. Reload Preferences and try again.";

pub fn configure(db: &Db, policy: Policy) -> Result<(), &'static str> {
    let mut s = Service::get(db, &policy.service).map_err(|_| "Unknown service")?;
    let mut reset = false;
    if s.name == "lastfm" && (!policy.key.is_empty() || !policy.secret.is_empty()) {
        if ![&policy.key, &policy.secret]
            .iter()
            .all(|v| v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("Enter both the Last.fm API key and shared secret");
        }
        reset = policy.key != s.key || secrets::open(db, &s.key, s.secret).as_ref() != Ok(&policy.secret);
        s.key = policy.key;
        s.secret = secrets::seal(db, &s.key, &policy.secret)?;
    }
    if s.name == "custom" && !policy.base.is_empty() {
        let base = policy.base.trim().trim_end_matches('/');
        destination(base)?;
        reset = base != s.base;
        s.base = base.into();
    }
    if policy.allowed && ((s.name == "lastfm" && s.key.is_empty()) || (s.name == "custom" && s.base.is_empty())) {
        return Err("Complete the service settings before switching on");
    }
    let updated = db
        .write(|c| {
            let tx = c.transaction()?;
            if tx.execute(
                "UPDATE scrobble_services SET allowed=?,api_key=?,secret=?,base=?,revision=revision+1
             WHERE service=? AND revision=?",
                params![policy.allowed, s.key, s.secret, s.base, s.name, policy.revision],
            )? == 0
            {
                return Ok(false);
            }
            // Never forward an existing user's credentials to a new host.
            if reset {
                tx.execute("DELETE FROM scrobble_accounts WHERE service=?", [&s.name])?;
            } else if !policy.allowed {
                tx.execute(
                    "DELETE FROM scrobble_queue WHERE account IN (SELECT id FROM scrobble_accounts WHERE service=?)",
                    [&s.name],
                )?;
            } else if !s.allowed {
                tx.execute(
                    "UPDATE scrobble_accounts SET connected=unixepoch() WHERE service=?",
                    [&s.name],
                )?;
            }
            tx.commit()?;
            Ok(true)
        })
        .map_err(|_| STORAGE)?;
    updated.then_some(()).ok_or(STALE)
}

#[derive(Deserialize)]
pub struct Edit {
    user: i64,
    service: String,
    revision: i64,
    action: String,
    #[serde(default)]
    token: String,
}

pub async fn edit(db: &Db, user: i64, edit: Edit) -> Result<Value, &'static str> {
    if edit.user != user {
        return Err("The signed-in person changed. Reload Preferences.");
    }
    let mut s = Service::get(db, &edit.service).map_err(|_| "Unknown service")?;
    if edit.action == "disconnect" {
        db.write(|c| {
            c.execute(
                "DELETE FROM scrobble_accounts WHERE user_id=? AND service=?",
                params![user, s.name],
            )
        })
        .map_err(|_| STORAGE)?;
        return Ok(json!({"ok":true}));
    }
    if !s.allowed {
        return Err("An admin has turned off this service");
    }
    if edit.revision != s.revision {
        return Err(STALE);
    }
    if matches!(edit.action.as_str(), "begin" | "connect") {
        s.unlock(db)?;
    }
    let token = match edit.action.as_str() {
        "begin" => return s.begin().await,
        "connect" => Some(secrets::seal(db, &s.context(user), &s.connect(edit.token.trim()).await?)?),
        "pause" | "resume" => None,
        _ => return Err("Unknown scrobbling action"),
    };
    // Recheck the policy after network calls.
    let saved = db
        .write(|c| {
            let tx = c.transaction()?;
            if !tx
                .prepare("SELECT 1 FROM scrobble_services,users WHERE service=? AND allowed AND revision=? AND users.id=?")?
                .exists(params![s.name, s.revision, user])?
            {
                return Ok(false);
            }
            let changed = if let Some(token) = token {
                tx.execute(
                    "INSERT OR IGNORE INTO scrobble_accounts(user_id,service,token,connected) VALUES(?,?,?,unixepoch())",
                    params![user, s.name, token],
                )?
            } else {
                let enabled = edit.action == "resume";
                if !enabled {
                    tx.execute(
                        "DELETE FROM scrobble_queue WHERE account IN
                            (SELECT id FROM scrobble_accounts WHERE user_id=? AND service=?)",
                        params![user, s.name],
                    )?;
                }
                tx.execute(
                    "UPDATE scrobble_accounts SET enabled=?,connected=unixepoch(),error=NULL
                        WHERE user_id=? AND service=?",
                    params![enabled, user, s.name],
                )?
            };
            tx.commit()?;
            Ok(changed == 1)
        })
        .map_err(|_| STORAGE)?;
    saved.then(|| json!({"ok":true})).ok_or(STALE)
}

struct Job {
    id: i64,
    account: i64,
    user: i64,
    token: Vec<u8>,
    service: Service,
    song: String,
    attempts: u32,
}

fn next(db: &Db) -> DbResult<Option<Job>> {
    db.read(|c| {
        c.query_row(
            "SELECT s.*,q.id AS job,q.account,q.song,q.attempts,a.user_id,a.token FROM scrobble_queue q
         JOIN scrobble_accounts a ON a.id=q.account JOIN scrobble_services s USING(service)
         WHERE s.allowed AND a.enabled AND q.due<=unixepoch() ORDER BY q.due,q.id LIMIT 1",
            [],
            |r| {
                Ok(Job {
                    id: r.get("job")?,
                    account: r.get("account")?,
                    user: r.get("user_id")?,
                    token: r.get("token")?,
                    service: Service::read(r)?,
                    song: r.get("song")?,
                    attempts: r.get("attempts")?,
                })
            },
        )
        .optional()
    })
}

fn finish(db: &Db, job: &Job, result: Result<(), Failure>) -> DbResult<()> {
    db.write(|c| {
        let tx = c.transaction()?;
        let retry = matches!(result, Err(Failure::Retry)) && job.attempts < 12;
        let updated = if retry {
            let delay = (30_i64 << job.attempts).min(3600);
            tx.execute(
                "UPDATE scrobble_queue SET attempts=attempts+1,due=unixepoch()+? WHERE id=?",
                params![delay, job.id],
            )?
        } else {
            tx.execute("DELETE FROM scrobble_queue WHERE id=?", [job.id])?
        };
        if updated > 0 {
            let error = match result {
                Ok(()) => None,
                Err(_) if retry => Some("Service unavailable. Trill will retry."),
                Err(Failure::Retry) => Some("Could not send a play after repeated attempts."),
                Err(Failure::Rejected) => Some("Service rejected a play. Check your connection."),
            };
            tx.execute(
                "UPDATE scrobble_accounts SET error=?1,
                        last_sent=CASE WHEN ?1 IS NULL THEN unixepoch() ELSE last_sent END WHERE id=?2",
                params![error, job.account],
            )?;
        }
        tx.commit()
    })
}

impl Job {
    async fn send(&mut self, db: &Db, client: &reqwest::Client) -> Result<(), Failure> {
        let song = serde_json::from_str(&self.song).map_err(|_| Failure::Rejected)?;
        self.service.unlock(db).map_err(|_| Failure::Rejected)?;
        let token = secrets::open(db, &self.service.context(self.user), std::mem::take(&mut self.token))
            .map_err(|_| Failure::Rejected)?;
        self.service.submit(client, &token, &song).await
    }
}

pub async fn run(lib: SharedLibrary) {
    let Ok(client) = client() else {
        tracing::error!("Could not start scrobbling");
        return;
    };
    loop {
        let wait = match next(&lib.db) {
            Ok(Some(mut job)) => {
                let result = job.send(&lib.db, &client).await;
                if let Err(e) = finish(&lib.db, &job, result) {
                    tracing::warn!("Saving scrobble status: {e}");
                    10_000
                } else {
                    500
                }
            }
            Ok(None) => 5000,
            Err(e) => {
                tracing::warn!("Reading scrobble queue: {e}");
                30_000
            }
        };
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
}
