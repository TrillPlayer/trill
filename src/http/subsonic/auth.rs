use super::*;
use crate::security::random_hex;
use md5::{Digest, Md5};
use sha2::Sha256;
use subtle::ConstantTimeEq;

const BAD_LOGIN: Error = Error(40, "Wrong username or password");
const BAD_KEY: Error = Error(44, "Invalid API key");

// The salted MD5 challenge requires a recoverable password. Derive each app's
// random password with a private key kept outside the library and DB backups.
// The separate API key needs only a digest. Neither grants a web session.
fn password(server: &Server, nonce: &str, create: bool) -> Result<String> {
    use std::io::Write;
    let path = server.cfg.data_dir.join("subsonic.key");
    if create && !path.exists() {
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&path).map_err(|_| INTERNAL)?;
        f.write_all(random_hex(32).as_bytes()).map_err(|_| INTERNAL)?;
    }
    let secret = std::fs::read(path).map_err(|_| INTERNAL)?;
    if secret.len() != 64 {
        return Err(INTERNAL);
    }
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret);
    Ok(ring::hmac::sign(&key, nonce.as_bytes()).as_ref()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn hash(key: &str) -> String {
    use sha2::Digest;
    Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn authenticate(server: &Server, p: &Params) -> Result<(User, i64)> {
    let db = &server.lib.db;
    let token = p.get("t").is_some() || p.get("s").is_some();
    if ["u", "p", "s", "t", "apiKey"].iter().any(|k| p.all(k).count() > 1)
        || (p.get("apiKey").is_some() && (p.get("u").is_some() || p.get("p").is_some() || token))
        || (token && p.get("p").is_some())
    {
        return Err(Error(43, "Conflicting authentication parameters"));
    }
    let (uid, id) = if let Some(key) = p.get("apiKey") {
        db.read(|c| {
            c.query_row("SELECT user_id,id FROM subsonic_devices WHERE api_hash=?1", [hash(key)], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
        })?
        .ok_or(BAD_KEY)?
    } else {
        let name = p.need("u")?;
        let (presented, salt) = if token {
            (p.need("t")?, Some(p.need("s")?))
        } else {
            (p.need("p")?, None)
        };
        if presented.len() > 100 || salt.is_some_and(|s| s.len() > 1024) {
            return Err(BAD_LOGIN);
        }
        let devices = db.read(|c| {
            let mut st = c.prepare(
                "SELECT user_id,d.id,nonce
                 FROM subsonic_devices d
                 JOIN users u ON u.id=d.user_id
                 WHERE u.name=?1",
            )?;
            st.query_map([name], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let mut matched = None;
        for (uid, id, nonce) in devices {
            let pwd = password(server, &nonce, false)?;
            let candidate = if let Some(s) = salt {
                format!("{:x}", Md5::digest(format!("{pwd}{s}")))
            } else if presented.starts_with("enc:") {
                format!("enc:{}", pwd.bytes().map(|b| format!("{b:02x}")).collect::<String>())
            } else {
                pwd
            };
            if bool::from(presented.as_bytes().ct_eq(candidate.as_bytes())) {
                matched = Some((uid, id))
            }
        }
        matched.ok_or(BAD_LOGIN)?
    };
    let user = users::get(db, uid).filter(|u| u.role != Role::Child).ok_or(DENIED)?;
    Ok((user, id))
}

fn list(server: &Server, id: i64) -> Result<Vec<Value>> {
    Ok(server.lib.db.read(|c| {
        let mut st = c.prepare("SELECT id,label FROM subsonic_devices WHERE user_id=?1 ORDER BY id")?;
        st.query_map([id], |r| Ok(json!({"id":r.get::<_,i64>(0)?,"label":r.get::<_,String>(1)?})))?
            .collect()
    })?)
}

// An authenticated request is evidence of contact only. Clients can fetch
// entire libraries in the background. Only explicit reports start sessions.
pub(super) fn record_activity(server: &Server, device: i64, client: &str, ip: std::net::IpAddr) {
    // Avoid writing for every artwork request during a library sync. Never
    // recreate a row after concurrent revocation, even during a long request.
    let address = ip.to_string();
    let seen = now();
    let db = &server.lib.db;
    // Keep repeat requests off the single writer, especially during scans.
    if db
        .read(|c| {
            c.prepare_cached(
                "SELECT 1 FROM subsonic_activity
        WHERE device=? AND client=? AND address=? AND last_seen>?",
            )?
            .exists(params![device, client, address, seen - 30])
        })
        .unwrap_or(false)
    {
        return;
    }
    let result = db.write(|c| {
        c.prepare_cached(
            "INSERT INTO subsonic_activity(device,client,address,last_seen)
             SELECT id,?2,?3,?4 FROM subsonic_devices WHERE id=?1
             ON CONFLICT(device) DO UPDATE SET
               client=excluded.client,address=excluded.address,last_seen=excluded.last_seen
             WHERE client!=excluded.client OR address!=excluded.address OR last_seen<=excluded.last_seen-30",
        )?
        .execute(params![device, client, address, seen])
    });
    if let Err(e) = result {
        tracing::warn!("Could not record OpenSubsonic activity: {e}");
    }
}

fn overview_data(server: &Server, owner: Option<i64>) -> Result<Value> {
    let rows = server.lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT d.id,d.label,u.id,u.name,a.client,a.address,a.last_seen
             FROM subsonic_devices d JOIN users u ON d.user_id=u.id
             LEFT JOIN subsonic_activity a ON a.device=d.id
             WHERE u.role IN ('admin','adult') AND (?1 IS NULL OR u.id=?1)
             ORDER BY d.label COLLATE NOCASE,d.id",
        )?;
        st.query_map([owner], |r| {
            let device: i64 = r.get(0)?;
            let mut row = json!({
                "id":device, "label":r.get::<_,String>(1)?, "user":r.get::<_,i64>(2)?,
                "listener":r.get::<_,String>(3)?, "client":r.get::<_,Option<String>>(4)?,
                "last_seen":r.get::<_,Option<i64>>(6)?
            });
            if owner.is_none() {
                row["address"] = json!(r.get::<_, Option<String>>(5)?);
            }
            Ok((device, row))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    })?;
    let sessions = server.subsonic.lock().clone();
    let devices = rows
        .into_iter()
        .map(|(device, mut row)| {
            if let Some(playback) = sessions.get(&device).and_then(|s| s.details(server)) {
                row["playback"] = playback;
            }
            row
        })
        .collect::<Vec<_>>();
    let network = &server.cfg.network;
    let base = network
        .advertise
        .map(|ip| format!("http://{}", SocketAddr::new(ip, network.http_port)));
    Ok(json!({"devices":devices,"server":base}))
}

pub(super) async fn overview(State(s): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let caller = super::super::identify_http(&s, addr, &headers, crate::access::Via::Web).await;
    let owner = if caller.admin {
        None
    } else if let Some(u) = caller.user.filter(|u| u.role == Role::Adult) {
        Some(u.id)
    } else {
        return StatusCode::FORBIDDEN.into_response();
    };
    admin_response(overview_data(&s, owner))
}

fn device_label(label: &str) -> Result<&str> {
    let label = label.trim();
    if label.is_empty() || label.len() > 128 || label.chars().any(char::is_control) {
        return Err(INVALID);
    }
    Ok(label)
}

pub(super) async fn rename(
    State(s): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((id, device)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(e) = super::super::check_admin(&s, addr, &headers).await {
        return e;
    }
    admin_response((|| {
        let label = device_label(body["label"].as_str().unwrap_or(""))?;
        let changed = s.lib.db.write(|c| {
            c.execute(
                "UPDATE subsonic_devices SET label=? WHERE user_id=? AND id=?",
                params![label, id, device],
            )
        })?;
        if changed == 0 {
            return Err(NOT_FOUND);
        }
        Ok(json!({"label":label}))
    })())
}

pub(super) fn create(server: &Server, id: i64, label: &str) -> Result<Value> {
    let label = device_label(label)?;
    let u = users::get(&server.lib.db, id).filter(|u| u.role != Role::Child).ok_or(DENIED)?;
    let nonce = random_hex(24);
    let pwd = password(server, &nonce, true)?;
    let key = random_hex(24);
    let device: i64 = server.lib.db.write(|c| {
        c.query_row(
            "INSERT INTO subsonic_devices(user_id,label,nonce,api_hash)
             SELECT id,?2,?3,?4 FROM users WHERE id=?1 AND role IN ('adult','admin')
             RETURNING id",
            params![id, label, nonce, hash(&key)],
            |r| r.get(0),
        )
    })?;
    Ok(json!({"id":device,"username":u.name,"password":pwd,"apiKey":key,"devices":list(server,id)?}))
}

fn admin_response(result: Result<Value>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(Error(_, message)) => (StatusCode::BAD_REQUEST, Json(json!({"error":message}))).into_response(),
    }
}
pub(super) async fn devices(
    State(s): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(e) = super::super::check_admin(&s, addr, &headers).await {
        return e;
    }
    admin_response(list(&s, id).map(|devices| json!({"devices":devices})))
}
pub(super) async fn issue(
    State(s): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(e) = super::super::check_admin(&s, addr, &headers).await {
        return e;
    }
    admin_response(create(&s, id, body["label"].as_str().unwrap_or("")))
}
pub(super) async fn revoke(
    State(s): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((id, device)): Path<(i64, i64)>,
) -> Response {
    if let Err(e) = super::super::check_admin(&s, addr, &headers).await {
        return e;
    }
    admin_response((|| {
        let n = s
            .lib
            .db
            .write(|c| c.execute("DELETE FROM subsonic_devices WHERE user_id=? AND id=?", params![id, device]))?;
        if n != 1 {
            return Err(NOT_FOUND);
        }
        s.subsonic.lock().remove(&device);
        Ok(json!({"devices":list(&s,id)?}))
    })())
}
