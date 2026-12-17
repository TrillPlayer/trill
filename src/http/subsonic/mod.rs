//! OpenSubsonic music API. A client fetches tracks and owns its transport.
//! No SlimProto players or control rights are created by an API login.
use super::{S, mobile};
use crate::{
    library::{AlbumInfo, Kind, TrackInfo},
    server::Server,
    users::{self, Role, User},
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, net::SocketAddr, sync::Arc};

mod auth;
mod catalog;
mod personal;
mod playback;
pub(crate) use playback::Sessions;
#[cfg(test)]
mod tests;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/rest/{method}", get(handle).post(handle))
        .route("/api/people/{id}/subsonic", get(auth::devices).post(auth::issue))
        .route(
            "/api/people/{id}/subsonic/{device}",
            axum::routing::delete(auth::revoke).put(auth::rename),
        )
        .route("/api/subsonic/devices", get(auth::overview))
        .route("/api/subsonic/playing", get(playback::list))
}

#[derive(Debug, Clone, Copy)]
struct Error(u8, &'static str);
type Result<T> = std::result::Result<T, Error>;
const MISSING: Error = Error(10, "Required parameter is missing");
const INVALID: Error = Error(0, "Invalid parameter");
const NOT_FOUND: Error = Error(70, "Requested data not found");
const DENIED: Error = Error(50, "Operation not permitted");
const INTERNAL: Error = Error(0, "Trill could not complete the request");
impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        tracing::warn!("OpenSubsonic database operation failed: {error}");
        INTERNAL
    }
}

#[derive(Default)]
struct Params(HashMap<String, Vec<String>>);
impl Params {
    fn parse(query: &str, body: &[u8]) -> Self {
        let mut p = Self::default();
        for (k, v) in form_urlencoded::parse(query.as_bytes()).chain(form_urlencoded::parse(body)) {
            p.0.entry(k.into_owned()).or_default().push(v.into_owned());
        }
        p
    }
    fn all(&self, k: &str) -> impl Iterator<Item = &str> {
        self.0.get(k).into_iter().flatten().map(String::as_str)
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.all(k).next()
    }
    fn need(&self, k: &str) -> Result<&str> {
        self.get(k).filter(|s| !s.is_empty()).ok_or(MISSING)
    }
    fn num(&self, k: &str, default: u32) -> Result<u32> {
        self.get(k).map_or(Ok(default), |v| v.parse().map_err(|_| INVALID))
    }
    fn flag(&self, k: &str, default: bool) -> Result<bool> {
        match self.get(k) {
            Some("1" | "true") => Ok(true),
            Some("0" | "false") => Ok(false),
            None => Ok(default),
            _ => Err(INVALID),
        }
    }
    fn page(&self, count: &str, offset: &str, default: u32, max: u32) -> Result<(usize, usize)> {
        Ok((self.num(offset, 0)? as usize, self.num(count, default)?.min(max) as usize))
    }
}

fn date(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {}
            _ => out.push(c),
        }
    }
}

// The JSON mapping uses arrays for repeated elements and "value" for simple
// content. Element/attribute names are exclusively server-defined constants.
fn xml(out: &mut String, name: &str, v: &Value) {
    use std::fmt::Write;
    if let Some(items) = v.as_array() {
        for item in items {
            xml(out, name, item)
        }
        return;
    }
    let _ = write!(out, "<{name}");
    if name == "subsonic-response" {
        out.push_str(" xmlns=\"http://subsonic.org/restapi\"")
    }
    if let Some(obj) = v.as_object() {
        for (k, x) in obj {
            if k != "value" && !x.is_array() && !x.is_object() && !x.is_null() {
                let _ = write!(out, " {k}=\"");
                if let Some(s) = x.as_str() {
                    escape(out, s)
                } else {
                    let _ = write!(out, "{x}");
                }
                out.push('"');
            }
        }
        out.push('>');
        for (k, x) in obj {
            if k == "value" {
                escape(out, x.as_str().unwrap_or(""))
            } else if x.is_array() || x.is_object() {
                xml(out, k, x)
            }
        }
    } else {
        out.push('>');
        if let Some(s) = v.as_str() {
            escape(out, s)
        } else {
            let _ = write!(out, "{v}");
        }
    }
    let _ = write!(out, "</{name}>");
}

fn reply(json_format: bool, result: Result<Value>) -> Response {
    let mut data =
        json!({"status":"ok","version":"1.16.1","type":"Trill","serverVersion":env!("CARGO_PKG_VERSION"),"openSubsonic":true});
    match result {
        Ok(Value::Object(fields)) => data.as_object_mut().unwrap().extend(fields),
        Err(Error(code, message)) => {
            data["status"] = json!("failed");
            data["error"] = json!({ "code":code,"message":message });
        }
        _ => {}
    }
    if json_format {
        Json(json!({"subsonic-response":data})).into_response()
    } else {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
        xml(&mut out, "subsonic-response", &data);
        ([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], out).into_response()
    }
}

struct Request<'a> {
    server: &'a Server,
    user: User,
    device: i64,
    p: &'a Params,
    marks: std::cell::OnceCell<personal::Marks>,
}
enum Output {
    Response(Response),
    Media(TrackInfo),
    Cover(u32, u32),
}

async fn handle(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(method): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let form = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|s| {
        s.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
    });
    let p = Arc::new(Params::parse(query.as_deref().unwrap_or(""), if form { &body } else { &[] }));
    let srv = server.clone();
    let method = method.strip_suffix(".view").unwrap_or(&method).to_owned();
    let download = method == "download";
    let binary = matches!(method.as_str(), "stream" | "download" | "getCoverArt");
    let params = p.clone();
    let output = tokio::task::spawn_blocking(move || dispatch(&srv, &method, &params, addr.ip().to_canonical())).await;
    let json_format = !binary && p.get("f") == Some("json");
    match output.unwrap_or(Err(INTERNAL)) {
        Ok(Output::Response(response)) => response,
        Ok(Output::Media(t)) => playback::stream(t, &headers, &p, download)
            .await
            .unwrap_or_else(|e| reply(json_format, Err(e))),
        Ok(Output::Cover(id, size)) => {
            super::artwork(
                State(server),
                headers,
                Path((id.to_string(), format!("cover_{size}.jpg"))),
                axum::extract::Query(HashMap::new()),
            )
            .await
        }
        Err(err) => reply(json_format, Err(err)),
    }
}

fn dispatch(server: &Server, method: &str, p: &Params, ip: std::net::IpAddr) -> Result<Output> {
    let document = |value| Ok(Output::Response(reply(p.get("f") == Some("json"), Ok(value))));
    if method == "getOpenSubsonicExtensions" {
        let extensions =
            ["formPost", "apiKeyAuthentication", "playbackReport", "songLyrics"].map(|name| json!({"name":name,"versions":[1]}));
        return document(json!({"openSubsonicExtensions":extensions}));
    }
    let client = p.need("c")?;
    if client.len() > 128 || client.chars().any(char::is_control) {
        return Err(INVALID);
    }
    let mut version = p.need("v")?.split('.');
    let major = version.next().and_then(|s| s.parse::<u32>().ok()).ok_or(INVALID)?;
    let minor = version.next().and_then(|s| s.parse::<u32>().ok()).ok_or(INVALID)?;
    if major < 1 {
        return Err(Error(20, "Client must upgrade"));
    }
    if (major, minor) > (1, 16) {
        return Err(Error(30, "Server must upgrade"));
    }
    let (user, device) = auth::authenticate(server, p)?;
    auth::record_activity(server, device, client, ip);
    // Bound the cost of expanding repeated IDs into metadata.
    if p.0.values().map(Vec::len).sum::<usize>() > 10_020 {
        return Err(Error(0, "Too many parameters"));
    }
    let r = Request {
        server,
        user,
        device,
        p,
        marks: Default::default(),
    };
    if p.get("musicFolderId").is_some_and(|id| id != "1") {
        return Err(NOT_FOUND);
    }
    let result = match method {
        "ping" => json!({}),
        "tokenInfo" if p.get("apiKey").is_some() => json!({"tokenInfo":{"username":r.user.name}}),
        "tokenInfo" => return Err(MISSING),
        "getLicense" => json!({"license":{"valid":true}}),
        "getUser" => {
            if p.need("username")? != r.user.name {
                return Err(DENIED);
            }
            json!({"user":{"username":r.user.name,"scrobblingEnabled":true,"adminRole":false,"settingsRole":false,"downloadRole":true,"uploadRole":false,"playlistRole":true,"coverArtRole":true,"commentRole":false,"podcastRole":false,"streamRole":true,"jukeboxRole":false,"shareRole":false,"videoConversionRole":false,"folder":[1]}})
        }
        "getScanStatus" => {
            json!({"scanStatus":{"scanning":server.scan.running.load(std::sync::atomic::Ordering::Relaxed),"count":server.lib.counts(Kind::Music).tracks}})
        }
        "getMusicFolders" => json!({"musicFolders":{"musicFolder":[{"id":1,"name":"Music"}]}}),
        "stream" | "download" => return Ok(Output::Media(r.track(p.need("id")?)?)),
        "getCoverArt" => {
            return Ok(Output::Cover(r.cover(p.need("id")?)?, p.num("size", 0)?.min(2000)));
        }
        "getPlaylists" | "getPlaylist" | "createPlaylist" | "updatePlaylist" | "deletePlaylist" => r.playlists(method)?,
        "savePlayQueue" | "getPlayQueue" => r.queue(method)?,
        "star" | "unstar" | "setRating" => r.mark(method)?,
        "scrobble" | "reportPlayback" | "getNowPlaying" => r.playback(method)?,
        _ => r.catalog(method)?,
    };
    document(result)
}
