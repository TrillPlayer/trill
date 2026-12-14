//! On-demand AcoustID lookups. Routine library checks never send fingerprints.
use super::{Finding, Kind, Library, MAX_ITEMS, Server, album_item};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::time::{Instant, timeout};

pub(super) fn missing_albums(lib: &Library) -> Option<Finding> {
    let ids: Vec<u32> = lib
        .db
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT id FROM albums WHERE kind=0 AND tracks>0 AND dir_id IS NOT NULL
            AND (title_from_tag=0 OR lower(trim(title)) IN ('unknown album', 'unknown'))
            ORDER BY tracks DESC, id",
            )?;
            stmt.query_map([], |r| r.get(0))?.collect()
        })
        .ok()?;
    if ids.is_empty() {
        return None;
    }
    Some(Finding {
        id: "unknown_release".into(), severity: "tidy".into(),
        title: "Missing album tags".into(),
        explain: "These tracks share a folder or placeholder album name. Identify recordings by audio and review the artist and title for each track. A recording may appear on several releases.".into(),
        total: ids.len(),
        items: ids.into_iter().take(MAX_ITEMS).map(|id| album_item(lib, id, String::new())).collect(),
        actions: vec![],
    })
}

#[derive(Deserialize)]
struct Print {
    duration: f64,
    fingerprint: String,
}

async fn fingerprint(path: &Path) -> Result<Print, String> {
    let (cmd, input) = crate::media_worker::decoder(Path::new("/usr/bin/fpcalc"), path)
        .map_err(|_| "Could not open the fingerprint worker")?;
    let output = timeout(
        Duration::from_secs(30),
        tokio::process::Command::from(cmd)
            .args(["-json", "-length", "120"])
            .arg(input)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| "Audio fingerprint timed out")?
    .map_err(|_| "Install libchromaprint-tools on the server for audio identification")?;
    // fpcalc can return 3 with a usable fingerprint when a short MP3 has trailing junk.
    let data: Print = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Could not fingerprint this audio. Check that fpcalc is installed.")?;
    if !matches!(output.status.code(), Some(0 | 3))
        || data.duration < 1.
        || data.fingerprint.is_empty()
    {
        return Err("Not enough decodable audio to identify this track".into());
    }
    Ok(data)
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

// An AcoustID score belongs to the fingerprint, not to any particular artist.
fn candidates(data: &Value) -> Vec<Value> {
    let mut items = Vec::new();
    for result in list(&data["results"]) {
        for rec in list(&result["recordings"]) {
            let Some(title) = rec["title"].as_str().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let artist = list(&rec["artists"])
                .filter_map(|a| a["name"].as_str())
                .collect::<Vec<_>>()
                .join("; ");
            if artist.is_empty() || !rec["id"].is_string() {
                continue;
            }
            let releases = list(&rec["releasegroups"])
                .filter_map(|g| g["title"].as_str())
                .take(5)
                .collect::<Vec<_>>();
            items.push(
                json!({"id": rec["id"], "artist":artist, "title":title, "releases":releases,
                "score":result["score"], "sources":rec["sources"], "seconds":rec["duration"]}),
            );
        }
    }
    items.sort_by(|a, b| {
        b["score"]
            .as_f64()
            .partial_cmp(&a["score"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b["sources"].as_u64().cmp(&a["sources"].as_u64()))
    });
    let mut seen = std::collections::HashSet::new();
    items.retain(|v| seen.insert(v["id"].as_str().unwrap().to_owned()));
    items
}

// Serialize decoding and provider calls across all open tabs. Keep the deadline
// across cancelled requests so a new client cannot bypass rate limiting.
static NEXT: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);
const LIMIT: usize = 1024 * 1024;

// Read at lookup time so the owner can configure or rotate keys without
// interrupting playback. A user key is never included in the build.
async fn key_file(config: Option<&Path>) -> String {
    let Some(path) = config.map(|p| p.with_file_name("acoustid-keys")) else {
        return String::new();
    };
    let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
        return String::new();
    };
    if !meta.is_file() || meta.len() > 4096 {
        return String::new();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return String::new();
        }
    }
    tokio::fs::read_to_string(path).await.unwrap_or_default()
}

fn key(text: &str, name: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .find(|(k, v)| k.trim() == name && !v.trim().is_empty())
        .map(|(_, v)| v.trim().to_owned())
}

pub async fn lookup(server: &Server, id: u32) -> Result<Value, String> {
    let track = server
        .lib
        .track(id)
        .filter(|t| t.kind == Kind::Music)
        .ok_or("Unknown music track")?;
    let path = tokio::fs::canonicalize(track.path)
        .await
        .map_err(|_| "Missing file")?;
    if !super::roots(server)
        .iter()
        .any(|(root, kind)| *kind == Kind::Music && path.starts_with(root))
    {
        return Err("Track is outside the music library".into());
    }
    lookup_path(server, &path).await
}
pub(super) async fn lookup_path(server: &Server, path: &Path) -> Result<Value, String> {
    let mut next = NEXT.try_lock().map_err(|_| "Another track is being identified. Try again shortly.")?;
    let fp = fingerprint(path).await?;
    let seconds = fp.duration as u64;
    let hash = Sha256::digest(format!("{seconds}:{}", fp.fingerprint));
    let dir = server.cfg.data_dir.join("cache/acoustid");
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let file = dir.join(format!("{hex}.json"));
    if let Ok(meta) = tokio::fs::metadata(&file).await
        && meta.len() <= LIMIT as u64
        && meta
            .modified()
            .and_then(|t| t.elapsed().map_err(std::io::Error::other))
            .is_ok_and(|age| age < Duration::from_secs(30 * 86400))
        && let Ok(bytes) = tokio::fs::read(&file).await
        && let Ok(data) = serde_json::from_slice::<Value>(&bytes)
        && data["status"] == "ok"
    {
        return Ok(json!({"matches":candidates(&data), "seconds":seconds}));
    }
    let keys = key_file(server.cfg.source.as_deref()).await;
    let app = std::env::var("TRILL_ACOUSTID_APP_KEY")
        .ok()
        .or_else(|| key(&keys, "app"))
        .or_else(|| crate::plugins::built_in_key("ACOUSTID_APP_KEY").map(str::to_owned))
        .filter(|k| !k.is_empty())
        .ok_or("Add app= to acoustid-keys beside trill.toml or set TRILL_ACOUSTID_APP_KEY for new lookups.")?;
    if let Some(at) = *next
        && at > Instant::now() + Duration::from_secs(1)
    {
        return Err("AcoustID is busy. Retry shortly.".into());
    }
    let client = crate::outbound::client()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(18))
        .build()
        .map_err(|_| "Could not start AcoustID lookup")?;
    let user = std::env::var("TRILL_ACOUSTID_USER_KEY")
        .ok()
        .or_else(|| key(&keys, "user"))
        .filter(|k| !k.is_empty());
    // Lookups work without a user key today. A user key AcoustID doesn't
    // know (error 6) would otherwise fail every lookup: try once more
    // without it, and say so if that's all that went wrong.
    let mut send_user = user.is_some();
    let mut dropped_user = false;
    let (bytes, data) = loop {
        let mut request = client
            .post("https://api.acoustid.org/v2/lookup")
            .header("Acoustid-App-Key", &app);
        if send_user && let Some(user) = &user {
            request = request.header("Acoustid-User-Key", user);
        }
        if let Some(at) = *next {
            tokio::time::sleep_until(at).await;
        }
        // AcoustID allows three requests a second for each application.
        *next = Some(Instant::now() + Duration::from_millis(400));
        let response = request
            .form(&[
                ("duration", seconds.to_string()),
                ("fingerprint", fp.fingerprint.clone()),
                ("meta", "recordings releasegroups sources".into()),
            ])
            .send()
            .await
            .map_err(|_| "AcoustID is unavailable")?;
        if matches!(response.status().as_u16(), 429 | 503) {
            *next = Some(Instant::now() + Duration::from_secs(super::provider::delay(&response) as u64));
            return Err("AcoustID is busy. Wait a minute before retrying.".into());
        }
        let bytes = crate::outbound::bounded(response, LIMIT)
            .await
            .map_err(|_| "Could not read the AcoustID result")?;
        let data: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid AcoustID response")?;
        let code = data["error"]["code"].as_u64();
        if data["status"] != "ok" && code == Some(6) && send_user {
            tracing::warn!("AcoustID doesn't know the configured user key; looking up without it");
            send_user = false;
            dropped_user = true;
            continue;
        }
        if data["status"] != "ok" {
            if code == Some(14) {
                *next = Some(Instant::now() + Duration::from_secs(10));
            }
            let message = data["error"]["message"].as_str().unwrap_or("no reason given");
            tracing::warn!("AcoustID lookup failed: error {} ({message})", code.unwrap_or(0));
            return Err(refusal(code, dropped_user));
        }
        break (bytes, data);
    };
    if tokio::fs::create_dir_all(&dir).await.is_ok() {
        let _ = tokio::fs::write(file, bytes).await;
    }
    Ok(json!({"matches":candidates(&data), "seconds":seconds}))
}

/// What to tell the user when AcoustID turns a lookup down, by its error code
/// (https://acoustid.org/webservice). Only key problems point at the keys.
fn refusal(code: Option<u64>, dropped_user: bool) -> String {
    let user = if dropped_user { " AcoustID also doesn't recognise the user key in acoustid-keys; copy it again from acoustid.org/api-key." } else { "" };
    let main = match code {
        Some(4 | 17) => "AcoustID doesn't recognise the server's application key. Register one at acoustid.org/new-application and put it in acoustid-keys.",
        Some(6) => "AcoustID doesn't recognise the user key in acoustid-keys. Copy it again from acoustid.org/api-key.",
        Some(3) => "AcoustID couldn't read this song's fingerprint. The file may be damaged or too short.",
        Some(8) => "AcoustID didn't accept this song's length.",
        Some(14) => "AcoustID is busy with too many requests. Wait a minute before retrying.",
        Some(5 | 13) => "AcoustID is unavailable. Retry shortly.",
        Some(c) => return format!("AcoustID turned down the lookup (error {c}).{user}"),
        None => "AcoustID turned down the lookup without saying why.",
    };
    format!("{main}{user}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_key_errors_blame_the_keys() {
        assert!(refusal(Some(4), false).contains("application key"));
        assert!(refusal(Some(6), false).contains("user key"));
        assert!(!refusal(Some(3), false).contains("key"));
        assert!(refusal(Some(14), false).contains("busy"));
        assert!(refusal(Some(3), true).contains("user key"));
    }

    #[test]
    fn optional_user_key_is_independent_of_the_application() {
        assert_eq!(key("app=abc\nuser=  ", "user"), None);
        assert_eq!(key("app=abc\nuser= def", "app").as_deref(), Some("abc"));
        assert_eq!(key("app=abc\nuser= def", "user").as_deref(), Some("def"));
    }

    #[test]
    fn conflicting_credits_are_preserved_and_ranked_within_a_match() {
        let data = json!({"results":[{"score":0.99,"recordings":[
            {"id":"empty","sources":99},
            {"id":"a","title":"Song","artists":[{"name":"A"}],"sources":2},
            {"id":"b","title":"Cover","artists":[{"name":"B"}],"sources":7}]},
            {"score":0.3,"recordings":[{"id":"a","title":"Song","artists":[{"name":"A"}],"sources":20}]}]});
        let rows = candidates(&data);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["artist"], "B");
        assert_eq!(rows[1]["score"], 0.99);
        assert!(candidates(&json!({"results":[]})).is_empty());
    }
}
