//! Native management of Songboards using their signed LAN OTA protocol.
use super::{S, check_admin};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{ErrorKind, Write},
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

const MAX_UPLOAD: usize = 96 * 1024;
const OTA_PORT: u16 = 8080;
/// The image the browser installer flashes: Pimoroni's MicroPython, from
/// Pimoroni, plus Songboard's filesystem, from Songboard's releases. We don't
/// redistribute Pimoroni's binary. `songboard/songboard.uf2` in the data
/// folder (a local build of both) wins.
const MICROPYTHON_URL: &str =
    "https://github.com/pimoroni/interstate75/releases/download/v0.0.5/i75w_rp2040-v0.0.5-micropython.uf2";
const SONGBOARD_URL: &str =
    "https://github.com/TrillPlayer/songboard/releases/latest/download/songboard-fs.uf2";
const MAX_IMAGE: usize = 8 * 1024 * 1024;
/// Songboard's own modules, as published with each release. Boards whose
/// copies differ are offered the update.
const RELEASE_FILES: [&str; 2] = ["ota.mpy", "app.mpy"];
const RELEASE_URL: &str = "https://github.com/TrillPlayer/songboard/releases/latest/download/";

type Release = Vec<(&'static str, Bytes, String)>;

type Cached = Option<(std::time::Instant, Option<std::sync::Arc<Release>>)>;
static RELEASE: parking_lot::Mutex<Cached> = parking_lot::Mutex::new(None);
static FETCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The cached release and whether it is still fresh: kept an hour, or five
/// minutes after a failed download.
fn cached_release() -> (Option<std::sync::Arc<Release>>, bool) {
    match RELEASE.lock().as_ref() {
        Some((at, files)) => (
            files.clone(),
            at.elapsed() < Duration::from_secs(if files.is_some() { 3600 } else { 300 }),
        ),
        None => (None, false),
    }
}

/// The latest release's modules with their SHA-256, fetched at most hourly.
async fn release() -> Option<std::sync::Arc<Release>> {
    let _fetching = FETCHING.lock().await;
    let (files, fresh) = cached_release();
    if fresh {
        return files;
    }
    let fetch = async {
        let web = crate::http_client().timeout(Duration::from_secs(20)).build().ok()?;
        let mut files = Vec::new();
        for name in RELEASE_FILES {
            let reply = web.get(format!("{RELEASE_URL}{name}")).send().await.ok()?.error_for_status().ok()?;
            let bytes = reply.bytes().await.ok()?;
            // A compiled MicroPython module, small enough to send to the board.
            if bytes.first() != Some(&b'M') || bytes.len() > MAX_UPLOAD {
                return None;
            }
            let hash = hex(&Sha256::digest(&bytes));
            files.push((name, bytes, hash));
        }
        Some(std::sync::Arc::new(files))
    };
    let files = fetch.await;
    *RELEASE.lock() = Some((std::time::Instant::now(), files.clone()));
    files
}

/// The release as last downloaded, without waiting for GitHub: the list of
/// boards shouldn't take seconds while it downloads. A missing or stale copy
/// is fetched in the background, for the next look.
fn release_now() -> Option<std::sync::Arc<Release>> {
    let (files, fresh) = cached_release();
    if !fresh && FETCHING.try_lock().is_ok() {
        tokio::spawn(release());
    }
    files
}

/// The release modules that differ from the board's, given its status.
fn outdated<'a>(release: &'a Release, status: &Value) -> Vec<&'a (&'static str, Bytes, String)> {
    release.iter().filter(|(name, _, hash)| status["files"][*name].as_str() != Some(hash.as_str())).collect()
}

#[derive(Clone, Deserialize, Serialize)]
struct Board {
    /// The board's hardware ID. Older registrations only have an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    address: Ipv4Addr,
    player: String,
    key: String,
}

#[derive(Deserialize)]
struct Adopt {
    name: String,
    address: Ipv4Addr,
    player: Option<String>,
    key: String,
}

#[derive(Deserialize)]
struct Install {
    id: String,
    name: String,
    player: String,
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}

fn gateway(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, message.into())
}

fn storage(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "Songboard registry");
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Unable to access Songboard settings".into(),
    )
}

pub(super) fn routes() -> Router<std::sync::Arc<crate::server::Server>> {
    Router::new()
        .route("/api/songboards", get(list).post(adopt))
        .route("/api/songboards/install", get(install_info).post(install_board))
        .route("/api/songboards/image", get(image))
        .route("/api/songboards/{board}", axum::routing::delete(forget))
        .route("/board/songboard/{id}/hello", get(hello))
        .route("/board/songboard/{id}/events", get(events))
        .route("/board/songboard/{id}/lyrics", get(lyrics))
        .route("/board/songboard/{id}/cover", get(cover))
        .route(
            "/api/songboards/{board}/{action}",
            post(control).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
}

/// The player a Songboard follows, for boards that ask Trill by their ID.
pub(super) fn player_for(server: &crate::server::Server, id: &str) -> Option<String> {
    let id = id.to_ascii_lowercase();
    load(server).ok()?.into_iter().find(|board| board.id.as_deref() == Some(&id)).map(|board| board.player)
}

fn unknown_board() -> Response {
    (StatusCode::NOT_FOUND, "Songboard isn’t set up in Trill").into_response()
}

async fn events(State(server): S, Path(id): Path<String>) -> Response {
    match player_for(&server, &id) {
        Some(player) => super::board_stream(server, player, Some(id)),
        None => unknown_board(),
    }
}

async fn lyrics(State(server): S, Path(id): Path<String>) -> Response {
    let Some(player) = player_for(&server, &id) else { return unknown_board() };
    match crate::board::lyrics_tsv(&server, &player).await {
        Some(text) => ([(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        None => (StatusCode::NOT_FOUND, "no synced lyrics").into_response(),
    }
}

#[derive(Deserialize)]
struct CoverSize {
    size: Option<u32>,
    dim: Option<u32>,
}

async fn cover(State(server): S, Path(id): Path<String>, axum::extract::Query(q): axum::extract::Query<CoverSize>) -> Response {
    let Some(player) = player_for(&server, &id) else { return unknown_board() };
    let (size, dim) = (q.size.unwrap_or(32).clamp(1, 64), q.dim.unwrap_or(100).min(100));
    let Some(bytes) = crate::board::current_cover(&server, &player).await else {
        return (StatusCode::NOT_FOUND, "no cover").into_response();
    };
    match tokio::task::spawn_blocking(move || crate::board::raw_rgb(&bytes, size, dim)).await.ok().flatten() {
        Some(raw) => ([(axum::http::header::CONTENT_TYPE, "application/octet-stream")], raw).into_response(),
        None => (StatusCode::BAD_GATEWAY, "unreadable cover").into_response(),
    }
}

/// Firmware that asks Trill which player to follow, so changing it needs no
/// restart.
fn follows_trill(status: &Value) -> bool {
    status["songboard"]["follows"].as_str() == Some("trill")
}

fn load(server: &crate::server::Server) -> Result<Vec<Board>, ApiError> {
    match std::fs::read(server.cfg.data_dir.join("songboards.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(storage),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(storage(e)),
    }
}

fn save(server: &crate::server::Server, boards: &[Board]) -> Result<(), ApiError> {
    let path = server.cfg.data_dir.join("songboards.json");
    let temp = path.with_extension("new");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).map_err(storage)?;
    serde_json::to_writer(&mut file, boards).map_err(storage)?;
    file.flush().map_err(storage)?;
    file.sync_all().map_err(storage)?;
    std::fs::rename(&temp, &path).map_err(storage)
}

fn valid_id(id: &str) -> bool {
    (8..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Board {
    /// A board is named in URLs by its hardware ID, or by its address if it
    /// was added before boards reported one.
    fn is(&self, reference: &str) -> bool {
        self.id.as_deref() == Some(reference)
            || (self.address != Ipv4Addr::UNSPECIFIED && self.address.to_string() == reference)
    }
}

fn client() -> Result<Client, ApiError> {
    crate::http_client()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(storage)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn signature(key: &str, nonce: &[u8], method: &str, path: &str, body: &[u8]) -> String {
    let mut block = [0; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&Sha256::digest(key.as_bytes()));
    } else {
        block[..key.len()].copy_from_slice(key.as_bytes());
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    inner.update(nonce);
    inner.update(format!(
        "\n{method}\n{path}\n{}",
        hex(&Sha256::digest(body))
    ));
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    hex(&outer.finalize())
}

impl Board {
    async fn request(
        &self,
        client: &Client,
        method: Method,
        path: &str,
        signed: Option<String>,
        body: Bytes,
    ) -> Result<Bytes, ApiError> {
        if self.address == Ipv4Addr::UNSPECIFIED {
            return Err(gateway("Songboard hasn’t connected to Trill yet."));
        }
        if !self.address.is_private() {
            return Err(bad("Enter the Songboard’s private IPv4 address."));
        }
        let mut request =
            client.request(method, format!("http://{}:{OTA_PORT}{path}", self.address));
        if let Some(auth) = signed {
            request = request.header("X-Auth", auth).body(body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| gateway("Songboard is unreachable."))?;
        if !response.status().is_success() {
            return Err(if response.status() == StatusCode::UNAUTHORIZED {
                gateway("Songboard rejected the OTA key.")
            } else {
                gateway(format!(
                    "Songboard returned HTTP {}.",
                    response.status().as_u16()
                ))
            });
        }
        let mut bytes = bytes::BytesMut::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| gateway("Songboard response timed out."))?
        {
            if bytes.len() + chunk.len() > 16 * 1024 {
                return Err(gateway("Songboard response was too large."));
            }
            bytes.extend(chunk);
        }
        Ok(bytes.freeze())
    }

    async fn status(&self, client: &Client) -> Result<Value, ApiError> {
        let bytes = self
            .request(client, Method::GET, "/", None, Bytes::new())
            .await?;
        let status: Value =
            serde_json::from_slice(&bytes).map_err(|_| gateway("Invalid Songboard status."))?;
        if !status["files"].is_object() || !status["mpy"].is_u64() {
            return Err(gateway("This address did not return Songboard OTA status."));
        }
        Ok(status)
    }

    async fn signed(
        &self,
        client: &Client,
        method: Method,
        path: &str,
        bytes: Bytes,
    ) -> Result<Bytes, ApiError> {
        let nonce = self
            .request(client, Method::GET, "/nonce", None, Bytes::new())
            .await?;
        if nonce.len() != 32 || !nonce.iter().all(u8::is_ascii_hexdigit) {
            return Err(gateway("Songboard returned an invalid OTA nonce."));
        }
        let auth = signature(&self.key, &nonce, method.as_str(), path, &bytes);
        self.request(client, method, path, Some(auth), bytes).await
    }

    async fn install(&self, client: &Client, name: &str, bytes: Bytes) -> Result<(), ApiError> {
        let before = self.status(client).await?;
        if matches!(
            before["ota"]["status"].as_str(),
            Some("applying" | "pending")
        ) || before["staged"]
            .as_array()
            .is_some_and(|files| !files.is_empty())
        {
            return Err(gateway("Songboard already has an OTA update in progress."));
        }
        if name.ends_with(".mpy") {
            let abi = before["mpy"].as_u64().unwrap_or_default() as u8;
            if bytes.len() < 4 || bytes[0] != b'M' || bytes[1] != abi || bytes[2] != 0 {
                return Err(bad(
                    "Choose a bytecode-only .mpy file built for this Songboard’s MicroPython version.",
                ));
            }
        }
        let digest = hex(&Sha256::digest(&bytes));
        let twin = name
            .strip_suffix(".mpy")
            .map(|stem| format!("{stem}.py"))
            .filter(|twin| before["files"][twin.as_str()].is_string());
        let changed = before["files"][name].as_str() != Some(&digest);
        if !changed && twin.is_none() {
            return Ok(());
        }
        if changed {
            let upload = self
                .signed(client, Method::PUT, &format!("/f/{name}"), bytes)
                .await?;
            if upload.as_ref() != digest.as_bytes() {
                return Err(gateway("Songboard did not confirm the uploaded file hash."));
            }
        }
        if let Some(twin) = &twin {
            self.signed(client, Method::DELETE, &format!("/f/{twin}"), Bytes::new())
                .await?;
        }
        // A reboot can close the connection before the commit response arrives.
        let committed = self
            .signed(client, Method::POST, "/commit", Bytes::new())
            .await;
        let mut pending = false;
        for _ in 0..45 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if let Ok(status) = self.status(client).await {
                match status["ota"]["status"].as_str() {
                    Some("ok")
                        if status["files"][name].as_str() == Some(&digest)
                            && twin
                                .as_ref()
                                .is_none_or(|twin| status["files"][twin.as_str()].is_null()) =>
                    {
                        return Ok(());
                    }
                    Some("pending") => pending = true,
                    Some("rolled_back") if pending => {
                        return Err(gateway("Songboard rolled back the update."));
                    }
                    _ => {}
                }
            }
        }
        committed?;
        Err(gateway(
            "Songboard has not confirmed the update. Check its status before retrying.",
        ))
    }
}

async fn list(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = check_admin(&server, addr, &headers).await {
        return error;
    }
    let result = async {
        let client = client()?;
        let boards = load(&server)?;
        let release = release_now();
        let mut existing_players = server.call(|core| {
            core.players.iter().map(|(id, player)| (id.clone(), player.name.clone()))
                .collect::<std::collections::HashMap<_, _>>()
        }).await;
        for (id, prefs) in &server.state.lock().players {
            if let Some(name) = prefs.name.as_ref().or(prefs.last_name.as_ref()) {
                existing_players.entry(id.clone()).or_insert_with(|| name.clone());
            }
        }
        let views: Vec<_> = stream::iter(boards.into_iter().map(|board| {
            let client = &client;
            let existing_players = &existing_players;
            let release = &release;
            async move {
            let status = board.status(client).await.ok();
            let via_trill = status.as_ref().is_some_and(follows_trill);
            let reported = status.as_ref().and_then(|value| value["songboard"]["player"].as_str()).filter(|_| !via_trill);
            let player = reported.unwrap_or(&board.player);
            let waiting = board.address == Ipv4Addr::UNSPECIFIED;
            json!({
                "id": board.id, "ref": board.id.clone().unwrap_or_else(|| board.address.to_string()),
                "waiting": waiting, "name": board.name,
                "address": (!waiting).then_some(board.address), "player": player,
                "player_name": existing_players.get(player), "reported_player": via_trill || reported.is_some(),
                "online": status.is_some(), "status": status.as_ref().and_then(|value| value["ota"]["status"].as_str()),
                "micropython": status.as_ref().map(|value| &value["version"]),
                "update": status.as_ref().zip(release.as_deref())
                    .is_some_and(|(status, release)| !outdated(release, status).is_empty()),
            })
        }})).buffered(8).collect().await;
        Ok::<_, ApiError>(Json(json!({"boards": views})))
    }.await;
    result.into_response()
}

async fn adopt(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    input: Result<Json<Adopt>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(error) => return error,
    };
    let result = async {
        let Json(input) =
            input.map_err(|_| bad("Enter a name, private IPv4 address and OTA key."))?;
        let name = input.name.trim();
        if name.is_empty() || name.len() > 80 || input.key.is_empty() || input.key.len() > 128 {
            return Err(bad("Enter a board name and OTA key."));
        }
        let mut board = Board {
            id: None,
            name: name.into(),
            key: input.key,
            address: input.address,
            player: String::new(),
        };
        let _write = server.songboard_write.lock().await;
        let mut boards = load(&server)?;
        if boards
            .iter()
            .any(|existing| existing.address == board.address)
        {
            return Err(bad("A Songboard at that address is already listed."));
        }
        let client = client()?;
        let status = board.status(&client).await?;
        board.id = status["id"].as_str().filter(|id| valid_id(id)).map(str::to_ascii_lowercase);
        if let Some(id) = &board.id
            && boards.iter().any(|existing| existing.id.as_ref() == Some(id))
        {
            return Err(bad("That Songboard is already listed."));
        }
        if status["songboard"].is_object() {
            board
                .signed(&client, Method::POST, "/check", Bytes::new())
                .await?;
        }
        board.player = match status["songboard"]["player"].as_str() {
            Some(player) => player.to_owned(),
            None => {
                let player = input
                    .player
                    .ok_or_else(|| bad("Choose the player already configured on this board."))?;
                verify_player(&server, &player).await?;
                player
            }
        };
        boards.push(board.clone());
        save(&server, &boards)?;
        server.audit(
            "songboard.adopted",
            me.user.as_ref(),
            Some(&board.player),
            &board.name,
        );
        Ok::<_, ApiError>(Json(json!({"ok": true})))
    }
    .await;
    result.into_response()
}

async fn verify_player(server: &crate::server::Server, player: &str) -> Result<(), ApiError> {
    if player.is_empty()
        || player.len() > 128
        || !player
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
        || (!server.state.lock().players.contains_key(player)
            && !server
                .call({
                    let id = player.to_owned();
                    move |core| core.players.contains_key(&id)
                })
                .await)
    {
        return Err(bad("Choose a player known to this Trill server."));
    }
    Ok(())
}

async fn forget(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(reference): Path<String>,
) -> Response {
    if let Err(error) = check_admin(&server, addr, &headers).await {
        return error;
    }
    let result = async {
        let _write = server.songboard_write.lock().await;
        let mut boards = load(&server)?;
        boards.retain(|board| !board.is(&reference));
        save(&server, &boards)?;
        Ok::<_, ApiError>(Json(json!({"ok": true})))
    }
    .await;
    result.into_response()
}

async fn control(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((reference, action)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(error) => return error,
    };
    // Complete the transaction even if the admin closes the page.
    match tokio::spawn(async move {
        let _write = server.songboard_write.try_lock().map_err(|_| {
            ApiError(
                StatusCode::CONFLICT,
                "Trill is still waiting for a Songboard to finish a change. Try again in a minute or two.".into(),
            )
        })?;
        let mut boards = load(&server)?;
        let board = boards
            .iter_mut()
            .find(|board| board.is(&reference))
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Songboard is not listed.".into()))?;
        let client = client()?;
        match action.as_str() {
            "reboot" => {
                board
                    .signed(&client, Method::POST, "/reset", Bytes::new())
                    .await?;
            }
            "player" => {
                let input: Value =
                    serde_json::from_slice(&body).map_err(|_| bad("Invalid player selection."))?;
                let player = input["player"]
                    .as_str()
                    .ok_or_else(|| bad("Choose a player."))?;
                verify_player(&server, player).await?;
                let status = board.status(&client).await?;
                if follows_trill(&status) {
                    // The board picks this up from its event stream.
                    board.player = player.into();
                } else if !status["songboard"]["player"].is_string() {
                    return Err(bad(
                        "This board needs Songboard firmware with player settings.",
                    ));
                } else {
                    // Older firmware keeps its player in a file and restarts.
                    board
                        .install(
                            &client,
                            "songboard.json",
                            Bytes::from(json!({"player": player}).to_string()),
                        )
                        .await?;
                    if board.status(&client).await?["songboard"]["player"].as_str() != Some(player) {
                        return Err(gateway("Songboard did not report the selected player."));
                    }
                    board.player = player.into();
                }
            }
            "app.mpy" | "ota.mpy" => board.install(&client, &action, body).await?,
            "update" => {
                let release = release().await
                    .ok_or_else(|| gateway("Couldn’t download the latest Songboard release."))?;
                let status = board.status(&client).await?;
                // The update module first, so it installs the app with its own fixes.
                for (name, bytes, _) in outdated(&release, &status) {
                    board.install(&client, name, bytes.clone()).await?;
                }
            }
            _ => return Err(bad("Unknown Songboard operation.")),
        }
        server.audit(
            "songboard.control",
            me.user.as_ref(),
            Some(&board.player),
            format!("{} {}", board.name, action),
        );
        if action == "player" {
            save(&server, &boards)?;
        }
        Ok::<_, ApiError>(Json(json!({"ok": true})))
    })
    .await
    {
        Ok(result) => result.into_response(),
        Err(error) => storage(error).into_response(),
    }
}

/// The address the board should use to reach Trill: plain HTTP on the LAN,
/// as the board can't do TLS.
async fn install_info(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = check_admin(&server, addr, &headers).await {
        return error;
    }
    let host = server
        .cfg
        .network
        .advertise
        .or_else(|| crate::slimproto::local_ip_for(addr).filter(|ip| !ip.is_loopback()))
        .map(|ip| ip.to_string());
    Json(json!({"host": host, "port": server.cfg.network.http_port})).into_response()
}

/// The Songboard image, for the browser to flash.
async fn image(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = check_admin(&server, addr, &headers).await {
        return error;
    }
    let result = async {
        let bytes = match std::fs::read(server.cfg.data_dir.join("songboard").join("songboard.uf2")) {
            Ok(bytes) => {
                if !is_uf2(&bytes) {
                    return Err(gateway("The local Songboard image isn’t a valid UF2 file."));
                }
                Bytes::from(bytes)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let web = crate::http_client().timeout(Duration::from_secs(60)).build().map_err(storage)?;
                let firmware = download(&web, MICROPYTHON_URL, "MicroPython from Pimoroni").await?;
                let songboard = download(&web, SONGBOARD_URL, "Songboard from GitHub").await?;
                // Songboard's filesystem first: with MicroPython first, the
                // RP2040 boot ROM restarts before the filesystem is written.
                Bytes::from(join_uf2(&[&songboard, &firmware]))
            }
            Err(e) => return Err(storage(e)),
        };
        Ok::<_, ApiError>(([(axum::http::header::CONTENT_TYPE, "application/octet-stream")], bytes))
    }
    .await;
    result.into_response()
}

fn is_uf2(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= MAX_IMAGE
        && bytes.len().is_multiple_of(512)
        && bytes.chunks(512).all(|block| {
            block.starts_with(b"UF2\n\x57\x51\x5d\x9e") && block.ends_with(&0x0AB1_6F30u32.to_le_bytes())
        })
}

async fn download(web: &Client, url: &str, what: &str) -> Result<Vec<u8>, ApiError> {
    let failed = || gateway(format!("Couldn’t download {what}."));
    let reply = web.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|_| failed())?;
    if reply.content_length().is_some_and(|n| n as usize > MAX_IMAGE) {
        return Err(failed());
    }
    let bytes = reply.bytes().await.map_err(|_| failed())?;
    if !is_uf2(&bytes) {
        return Err(gateway(format!("{what} isn’t a valid UF2 file.")));
    }
    Ok(bytes.to_vec())
}

/// One UF2 from several, numbered as one file so the RP2040's drive accepts it.
fn join_uf2(parts: &[&[u8]]) -> Vec<u8> {
    let mut out: Vec<u8> = parts.concat();
    let total = (out.len() / 512) as u32;
    for (number, block) in out.chunks_mut(512).enumerate() {
        block[20..24].copy_from_slice(&(number as u32).to_le_bytes());
        block[24..28].copy_from_slice(&total.to_le_bytes());
    }
    out
}

/// Registers a board the browser is about to install, and gives it a new key.
/// The board connects with its address when it starts.
async fn install_board(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    input: Result<Json<Install>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(error) => return error,
    };
    let result = async {
        let Json(input) = input.map_err(|_| bad("Choose a name and a player."))?;
        let id = input.id.to_ascii_lowercase();
        let name = input.name.trim();
        if !valid_id(&id) {
            return Err(bad("The board didn’t report a valid hardware ID."));
        }
        if name.is_empty() || name.len() > 80 {
            return Err(bad("Give the Songboard a name."));
        }
        verify_player(&server, &input.player).await?;
        let mut key = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key).map_err(|_| storage("no randomness"))?;
        let key = hex(&key);
        let _write = server.songboard_write.lock().await;
        let mut boards = load(&server)?;
        // Reinstalling a board replaces its old registration and key.
        boards.retain(|board| board.id.as_deref() != Some(&id));
        boards.push(Board {
            id: Some(id),
            name: name.into(),
            address: Ipv4Addr::UNSPECIFIED,
            player: input.player,
            key: key.clone(),
        });
        save(&server, &boards)?;
        server.audit("songboard.installed", me.user.as_ref(), None, name);
        Ok::<_, ApiError>(Json(json!({"key": key})))
    }
    .await;
    result.into_response()
}

/// A board says where it is. Trill believes it only once the board at that
/// address proves it holds the board's key.
async fn hello(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
) -> StatusCode {
    static RECENT: std::sync::Mutex<Vec<(String, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
    let id = id.to_ascii_lowercase();
    let std::net::IpAddr::V4(address) = addr.ip().to_canonical() else {
        return StatusCode::NO_CONTENT;
    };
    if !valid_id(&id) || !address.is_private() {
        return StatusCode::NO_CONTENT;
    }
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|(_, at)| at.elapsed() < Duration::from_secs(30));
        if recent.iter().any(|(seen, _)| *seen == id) || recent.len() > 32 {
            return StatusCode::NO_CONTENT;
        }
        recent.push((id.clone(), std::time::Instant::now()));
    }
    tokio::spawn(async move {
        let Ok(boards) = load(&server) else { return };
        let Some(known) = boards.into_iter().find(|board| board.id.as_deref() == Some(&id)) else {
            return;
        };
        if known.address == address {
            return;
        }
        let candidate = Board { address, ..known };
        let Ok(client) = client() else { return };
        let proven = match candidate.status(&client).await {
            Ok(status) => {
                status["id"].as_str() == Some(&id)
                    && candidate
                        .signed(&client, Method::POST, "/check", Bytes::new())
                        .await
                        .is_ok()
            }
            Err(_) => false,
        };
        if !proven {
            tracing::warn!(%address, %id, "Songboard check-in did not prove its key");
            return;
        }
        let _write = server.songboard_write.lock().await;
        let Ok(mut boards) = load(&server) else { return };
        let mut changed = false;
        for board in &mut boards {
            if board.id.as_deref() == Some(&id) && board.address != address {
                board.address = address;
                changed = true;
            } else if board.id.is_some() && board.address == address {
                // Another board's old address, now taken by this one.
                board.address = Ipv4Addr::UNSPECIFIED;
            }
        }
        if changed && save(&server, &boards).is_ok() {
            tracing::info!(%address, name = %candidate.name, "Songboard checked in");
        }
    });
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(addr: u32, number: u32, total: u32) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        for (at, v) in [(0, 0x0A32_4655u32), (4, 0x9E5D_5157), (8, 0x2000), (12, addr), (16, 256), (20, number), (24, total), (28, 0xE48B_FF56)] {
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[508..].copy_from_slice(&0x0AB1_6F30u32.to_le_bytes());
        b
    }

    #[test]
    fn joined_images_are_numbered_as_one() {
        let a = [block(0x1000_0000, 0, 2), block(0x1000_0100, 1, 2)].concat();
        let b = block(0x1016_0000, 0, 1);
        assert!(is_uf2(&a) && is_uf2(&b) && !is_uf2(&a[..511]));
        let joined = join_uf2(&[&a, &b]);
        assert!(is_uf2(&joined));
        for (n, chunk) in joined.chunks(512).enumerate() {
            assert_eq!(u32::from_le_bytes(chunk[20..24].try_into().unwrap()), n as u32);
            assert_eq!(u32::from_le_bytes(chunk[24..28].try_into().unwrap()), 3);
        }
    }

    #[test]
    fn boards_are_named_by_id_or_address() {
        let board = Board { id: Some("e6614103e7452d2f".into()), name: "x".into(), address: Ipv4Addr::UNSPECIFIED, player: String::new(), key: String::new() };
        assert!(board.is("e6614103e7452d2f") && !board.is("0.0.0.0"));
        assert!(valid_id("e6614103e7452d2f") && !valid_id("../etc") && !valid_id("abc"));
    }
}
