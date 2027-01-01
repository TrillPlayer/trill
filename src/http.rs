//! HTTP server: JSON-RPC, Cometd, audio streams, artwork, web UI and the
//! admin API (parental controls, player settings).

use crate::access;
use crate::commands;
use crate::parental::Profile;
use crate::server::Server;
use axum::Router;
use axum::extract::{ConnectInfo, Path, Query, State};
use std::net::SocketAddr;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

mod announce;
mod mobile;
pub(crate) use mobile::local_revision;
pub(crate) mod subsonic;
mod settings;
mod setup;
pub(crate) mod songboards;

type S = State<Arc<Server>>;

pub fn router(server: Arc<Server>) -> Router {
    Router::new()
        .route("/", get(ui_index))
        .route("/ui/{file}", get(ui_asset))
        .route("/icons/{file}", get(ui_icon))
        .route(crate::applets::PATH, get(|| async { ([(header::CONTENT_TYPE, "application/zip")], crate::applets::ZIP.as_slice()) }))
        .route("/jsonrpc.js", post(jsonrpc))
        .merge(subsonic::routes())
        .route("/cometd", post(crate::cometd::handle))
        .route("/stream.mp3", get(stream))
        .route("/music/{id}/{file}", get(artwork))
        .route("/imageproxy/{*rest}", get(imageproxy))
        .route("/board/{player}/events", get(board_events))
        .route("/board/{player}/lyrics", get(board_lyrics))
        .route("/board/{player}/cover", get(board_cover))
        .route("/api/state", get(api_state))
        .route("/api/audio-share/targets", get(crate::casting::phone::targets))
        .route("/api/audio-share/stream", get(crate::casting::phone::stream))
        .route("/api/internet-radio", get(api_internet_radio).put(api_edit_internet_radio))
        .route("/api/profiles/{name}", put(api_put_profile).delete(api_delete_profile))
        .route("/api/players/remembered", get(api_remembered_players))
        .route("/api/me/prefs", get(api_my_prefs).put(api_put_my_prefs))
        .route("/api/players/{id}/prefs", get(api_get_player_prefs).put(api_player_prefs))
        .route("/api/players/{id}/diagnostics", get(api_player_diagnostics))
        .route("/api/players/{id}/timer", post(api_player_timer))
        .route("/api/scan", get(api_scan).post(api_rescan))
        .route("/api/intake", get(api_intake))
        .route("/api/intake/{id}", post(api_intake_decide))
        .route("/api/stats", get(api_stats))
        .route("/api/sync", get(api_sync))
        .route("/api/rate", post(api_rate))
        .route("/api/security", put(api_put_security))
        .route("/api/security/scrobbling", put(scrobble_policy))
        .route("/api/me/scrobbling", post(scrobble_edit))
        .route("/api/remote", get(api_remote))
        .route("/api/remote/pair", post(api_remote_pair))
        .route("/api/remote/devices/{id}", axum::routing::delete(api_remote_forget))
        .route("/api/books/{id}/child-safe", put(api_child_safe))
        .route("/api/tracks/{id}/explicit", put(api_track_explicit))
        .route("/api/tracks/{id}/lyrics", get(api_lyrics_options).put(api_lyrics_choose))
        .route("/api/books/{id}/age-rating", put(api_book_age_rating))
        .route("/api/book-shelves", get(api_book_shelves))
        .route("/api/book-shelves/{band}", put(api_book_shelf_set))
        .route("/api/books/child-safe", get(api_child_safe_list))
        .route("/api/albums/{id}/details", get(api_album_details).put(api_album_save))
        .route("/api/tag-edits", get(api_tag_edits))
        .route("/api/tag-edits/{action}", post(api_tag_edits_act))
        .route("/api/artists/{id}/aliases", axum::routing::put(api_artist_aliases))
        .route("/api/albums/{id}/genres", get(api_album_genres))
        .route("/api/charts", get(api_charts))
        .route("/api/genres/lookup", get(api_genres_status).post(api_genres_start).delete(api_genres_cancel))
        .route("/api/genres/apply", get(api_genres_progress).post(api_genres_apply))
        .route("/api/albums/{id}/remove", post(api_album_remove))
        .route("/api/albums/{id}/files", get(api_album_files))
        .route("/api/activity", get(api_activity))
        .route("/api/albums/{id}/cover", post(api_album_cover).layer(axum::extract::DefaultBodyLimit::max(30 << 20)))
        .route("/api/albums/{id}/cover/restore", post(api_album_cover_restore))
        .route("/api/albums/{id}/cover/previous", get(api_album_cover_previous))
        .route("/api/albums/{id}/cover/options", get(api_cover_options))
        .route("/api/plugins", get(api_plugins))
        .route("/api/plugins/navigation", get(api_plugin_navigation))
        .route("/api/plugin-actions", get(api_plugin_actions))
        .route("/api/plugins/{id}/actions/{action}", post(api_plugin_act))
        .route("/api/plugin-tracks/details", get(api_track_details))
        .route("/api/plugin-tracks/keep", post(api_track_keep))
        .route("/api/data-providers", put(api_data_providers))
        .route("/api/plugins/{id}", put(api_plugin_change))
        .route("/api/plugins/bbc/session", put(api_bbc_session))
        .route("/api/{provider}/hidden", put(api_plugin_hidden))
        .route("/events", get(events))
        .route("/api/webplayer/claim", post(api_webplayer_claim))
        .route("/api/webplayer/release", post(api_webplayer_release))
        .route("/api/webplayer/{id}/control", get(api_webplayer_control))
        .route("/api/webplayer/{id}/state", post(api_webplayer_state))
        .route("/webplayer/{id}/stream.mp3", get(webplayer_stream))
        .route("/api/people", get(api_people).post(api_person_create))
        .route("/api/people/{id}", put(api_person_update).delete(api_person_delete))
        .route("/api/people/{id}/favorites", get(api_person_favorites))
        .route("/api/people/{id}/favorites/{index}", axum::routing::delete(api_person_favorite_delete))
        .route("/api/login", post(api_login).layer(axum::extract::DefaultBodyLimit::max(8192)))
        .route("/api/mobile/v1/download/{kind}/{id}", get(mobile::manifest))
        .route("/api/mobile/v1/media/{id}", get(mobile::media))
        .route("/api/mobile/v1/books/{id}/position", put(mobile::book_position))
        .route("/api/logout", post(api_logout))
        .route("/api/security/sessions", axum::routing::delete(api_revoke_sessions))
        .route("/api/artwork", get(api_artwork_status).post(api_artwork_start).delete(api_artwork_cancel))
        .route("/api/artwork/missing", get(api_artwork_missing))
        .route("/api/medic/jobs",get(api_medic_status).post(api_medic_control))
        .route("/api/medic/count",get(api_medic_count))
        .route("/api/medic", get(api_medic).post(api_medic_check))
        .route("/api/medic/identify/{id}", post(api_identify))
        .route("/api/medic/fix/{action}", post(api_medic_fix))
        .route("/api/security/pending/{id}", axum::routing::delete(api_dismiss_pending))
        .route("/api/players/{id}/approve", post(api_approve_player))
        .route("/api/players/{id}/block", post(api_block_player))
        .merge(settings::routes())
        .merge(announce::routes())
        .merge(setup::routes())
        .merge(songboards::routes())
        .merge(crate::assistant::routes())
        .merge(crate::tours::routes())
        .layer(axum::middleware::from_fn_with_state(server.clone(), guard))
        .with_state(server)
}

// ------------------------------------------------------------------ request guard

fn deny(msg: &str) -> Response {
    (StatusCode::FORBIDDEN, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], msg.to_string()).into_response()
}

/// Network allow-list, Host check (DNS rebinding), cross-site request
/// blocking (CSRF), and CORS for origins listed in Settings.
async fn guard(State(server): S, ConnectInfo(peer): ConnectInfo<SocketAddr>, mut req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    // Behind a trusted reverse proxy, everything below (allow-list, parental
    // rules, who is asking) uses the real device's address.
    for name in ["host", "origin", "x-forwarded-for", "x-forwarded-proto"] {
        let mut values = req.headers().get_all(name).iter();
        if values.next().is_some_and(|v| v.to_str().is_err()) || values.next().is_some() {
            return deny("Invalid or duplicate request header");
        }
    }
    let proxy = server.cfg.network.trusted_proxy(peer.ip());
    let xff = req.headers().get("x-forwarded-for").and_then(|v| v.to_str().ok());
    if proxy && xff.is_some_and(|v| v.split(',').any(|hop| hop.trim().parse::<std::net::IpAddr>().is_err())) {
        return deny("Invalid forwarded address");
    }
    let https = proxy && req.headers().get("x-forwarded-proto").is_some_and(|v| v == "https");
    let addr = SocketAddr::new(server.cfg.network.client_ip(peer.ip(), xff), peer.port());
    if addr != peer {
        req.extensions_mut().insert(ConnectInfo(addr));
    }
    let machine = server.machine_name();
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
    let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
    let net = &server.cfg.network;
    let (ip_ok, host_ok, cross_ok) = (net.ip_allowed(addr.ip()), net.host_allowed(host.as_deref(), &machine), origin.as_deref().map(|o| net.origin_allowed(o)).unwrap_or(false));
    if !ip_ok {
        return deny("This network isn't allowed to use this server. See allowed_networks in the [network] section of the config file.");
    }
    if !host_ok {
        return deny("This server can't be reached by that name. Add it to allowed_hosts in the [network] section of the config file.");
    }
    // Away from home (through the relay), a device's key only opens the door:
    // everything beyond signing in, the UI and its media needs a signed-in person.
    if crate::remote::device_of(addr.ip()).is_some() && !away_without_session(req.method(), req.uri().path()) {
        let signed_in = session_token(req.headers()).and_then(|t| crate::users::session_user(&server.lib.db, &t)).is_some();
        if !signed_in {
            return (StatusCode::UNAUTHORIZED, [(header::CONTENT_TYPE, "application/json")],
                json!({"error": "Sign in to use Trill away from home"}).to_string()).into_response();
        }
    }
    let same_origin = match (&origin, &host) {
        (Some(o), Some(h)) => o.strip_prefix(if https { "https://" } else { "http://" }).is_some_and(|rest| rest.eq_ignore_ascii_case(h)),
        (None, _) => true,
        _ => false,
    };
    let method = req.method().clone();
    if method == axum::http::Method::OPTIONS && origin.is_some() {
        // The hosted Cast receiver can read only its own audio response.
        if req.uri().path() == "/stream.mp3" && origin.as_deref() == Some(crate::cast::RECEIVER_ORIGIN) {
            let mut r = StatusCode::NO_CONTENT.into_response();
            let h = r.headers_mut();
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static(crate::cast::RECEIVER_ORIGIN));
            h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, HEAD"));
            h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Range"));
            return r;
        }
        if !cross_ok {
            return deny("Cross-site requests aren't allowed");
        }
        let mut r = StatusCode::NO_CONTENT.into_response();
        cors_headers(r.headers_mut(), origin.as_deref().unwrap());
        return r;
    }
    let safe = matches!(method, axum::http::Method::GET | axum::http::Method::HEAD);
    if !safe && !same_origin && !cross_ok {
        return deny("Cross-site requests aren't allowed. Add the site to allowed_origins in the [network] section of the config file.");
    }
    let (method_s, uri_s) = (method.to_string(), req.extensions().get::<axum::extract::MatchedPath>().map(|p| p.as_str().to_owned()).unwrap_or_default());
    let gzip_ok = accepts_gzip(req.headers());
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    // Only Trill's own script files run: a `javascript:` link or injected
    // markup from a guide, plugin or tag can't run as the signed-in user.
    headers.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static("script-src 'self'; object-src 'none'; base-uri 'self'"));
    if headers.contains_key(header::SET_COOKIE) || uri_s == "/api/players/{id}/diagnostics" || uri_s.starts_with("/api/remote") || uri_s == "/api/webplayer/claim"
        || uri_s.starts_with("/rest/") || uri_s.contains("/subsonic") {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if https && let Some(cookie) = headers.get_mut(header::SET_COOKIE)
        && let Ok(s) = cookie.to_str() && let Ok(secure) = HeaderValue::from_str(&format!("{s}; Secure"))
    {
        *cookie = secure;
    }
    // Big JSON answers (whole album lists, search results) go gzipped to
    // clients that take it: a tenth of the size over a phone's connection.
    if gzip_ok {
        resp = compress_json(resp).await;
    }
    // What apps ask for, for debugging compatibility (`--log info,wire=debug`).
    if !uri_s.starts_with("/events") && !uri_s.starts_with("/ui/")
        && uri_s != "/api/players/{id}/diagnostics" {
        tracing::debug!(target: "wire", "{} {method_s} {uri_s} -> {}", addr.ip(), resp.status().as_u16());
    }
    if cross_ok {
        cors_headers(resp.headers_mut(), origin.as_deref().unwrap());
    }
    resp
}

async fn compress_json(resp: Response) -> Response {
    const WORTH_IT: u64 = 8 << 10;
    let json = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    let big = axum::body::HttpBody::size_hint(resp.body()).exact().is_some_and(|n| n >= WORTH_IT);
    if !json || !big || resp.headers().contains_key(header::CONTENT_ENCODING) {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 << 20).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let packed = tokio::task::spawn_blocking(move || gzip(&bytes)).await.unwrap_or_default();
    parts.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts.headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(packed))
}

fn cors_headers(h: &mut HeaderMap, origin: &str) {
    if let Ok(v) = HeaderValue::from_str(origin) {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
    }
    h.append(header::VARY, HeaderValue::from_static("Origin"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("content-type, x-admin-pin"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS"));
}

// ------------------------------------------------------------------ security & server settings

async fn api_plugins(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let places: Vec<Value> = crate::plugins::ACTION_PLACES.iter().map(|(id, about)| json!({"id": id, "about": about})).collect();
    axum::Json(json!({"plugins": server.plugins.overview(), "data": data_overview(&server), "action_places": places})).into_response()
}

fn data_overview(server: &Server) -> Value {
    let kinds: Vec<Value> = crate::plugins::DATA_KINDS.iter().map(|(id, label)| json!({"id": id, "label": label})).collect();
    json!({"settings": server.plugins.data_settings(), "kinds": kinds})
}

/// Which data providers are asked, in what order, and where lyrics go.
async fn api_data_providers(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    axum::Json(next): axum::Json<crate::plugins::DataSettings>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let storage = next.lyrics_storage == "database";
    match server.plugins.set_data_settings(&server.lib.db, next) {
        Ok(()) => {
            crate::library::lyrics::set_storage_database(storage);
            server.emit(None, &["plugins", "changed"]);
            axum::Json(json!({"ok": true, "data": data_overview(&server)})).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": error}))).into_response(),
    }
}

async fn api_plugin_navigation(State(server): S) -> axum::Json<Value> {
    let navigation: Vec<_> = server.plugins.navigation().map(|(plugin, nav)| json!({
        "id": plugin.manifest.id, "navigation": nav, "prefix": plugin.manifest.source_prefix
    })).collect();
    axum::Json(json!({"plugins": navigation}))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum BbcSession {
    SignIn { email: String, password: String },
    SignOut,
}

async fn api_bbc_session(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    axum::Json(session): axum::Json<BbcSession>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let Some(plugin) = server.plugins.get("bbc") else { return StatusCode::NOT_FOUND.into_response(); };
    let result = match session {
        BbcSession::SignIn { email, password } => plugin.sign_in_bbc(&email, &password).await,
        BbcSession::SignOut => plugin.sign_out_bbc().await,
    };
    match result {
        Ok(()) => axum::Json(json!({"ok":true,"plugin":plugin.overview()})).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error":error}))).into_response(),
    }
}

async fn api_plugin_change(
    State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Path(id): Path<String>, axum::Json(change): axum::Json<crate::plugins::Change>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let Some(plugin) = server.plugins.get(&id).cloned() else { return StatusCode::NOT_FOUND.into_response() };
    let apply = plugin.clone();
    let db = server.lib.clone();
    let result = server.call(move |core| {
        let changed_visibility = matches!(&change, crate::plugins::Change::Enable { .. } | crate::plugins::Change::Disable | crate::plugins::Change::Remove);
        apply.change(&db.db, change)?;
        if changed_visibility {
            core.stop_plugin_streams(&apply);
            core.refresh_plugin_menus();
        }
        Ok::<(), String>(())
    }).await;
    match result {
        Ok(()) => {
            server.emit(None, &["plugins", "changed"]);
            axum::Json(json!({"ok": true, "plugin": plugin.overview()})).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": error}))).into_response(),
    }
}

/// Compatibility path for station choosers in earlier Android and web clients.
async fn api_plugin_hidden(
    State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Path(provider): Path<String>, axum::Json(ids): axum::Json<Vec<String>>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let Some(plugin) = server.plugins.get(&provider) else { return StatusCode::NOT_FOUND.into_response() };
    if !plugin.active() { return StatusCode::CONFLICT.into_response(); }
    let count = ids.len();
    match plugin.change(&server.lib.db, crate::plugins::Change::Settings { hidden: Some(ids), timing_ms: None, values: None }) {
        Ok(()) => axum::Json(json!({"ok": true, "hidden": count})).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": error}))).into_response(),
    }
}

/// Genres the providers suggest for one album (nothing is written).
async fn api_album_genres(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    match crate::genres::suggest(&server.lib, id).await {
        Some(s) => axum::Json(json!({"genres": s.genres, "source": s.source})).into_response(),
        None => axum::Json(json!({"genres": [], "error": if server.plugins.can_provide("genres") { "No genres found for this album" } else { "No genre provider is switched on (Settings → Plugins)" }})).into_response(),
    }
}

/// How much of the library has its charts (top tracks, album popularity).
async fn api_charts(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    axum::Json(tokio::task::spawn_blocking(move || crate::toplists::ahead::coverage(&lib)).await.unwrap_or_default()).into_response()
}

/// The genre lookup job's progress and the suggestions waiting for review.
async fn api_genres_status(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    let pending = tokio::task::spawn_blocking(move || crate::genres::pending(&lib)).await.unwrap_or_default();
    axum::Json(json!({"status": crate::genres::status(), "suggestions": pending})).into_response()
}

async fn api_genres_start(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let started = crate::genres::start(server.lib.clone());
    axum::Json(json!({"ok": started, "error": if started { None } else { Some("A genre lookup is already running.") }})).into_response()
}

async fn api_genres_cancel(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    crate::genres::cancel(&server.lib);
    axum::Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct GenrePick {
    album_id: u32,
    genre: String,
    #[serde(default)]
    source: String,
}

/// Write accepted genres into the albums' files, then rescan.
/// How far writing genres has got.
async fn api_genres_progress(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    axum::Json(crate::genres::write_progress()).into_response()
}

async fn api_genres_apply(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(picks): axum::Json<Vec<GenrePick>>) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    let list: Vec<(u32, String, String)> = picks.into_iter().map(|p| (p.album_id, p.genre, p.source)).collect();
    // Its own task, so the write and the rescan after it finish even if the
    // page that asked goes away.
    let job = tokio::spawn(async move {
        let lib = server.lib.clone();
        let done = tokio::task::spawn_blocking(move || crate::genres::apply(&lib, &list)).await;
        if let Ok(done) = &done
            && done.files > 0
        {
            server.audit("genres.write", me.user.as_ref(), None, format!("Genres written to {} files in {} albums", done.files, done.albums));
            crate::genres::write_rescanning();
            let host = server.clone();
            let paths = done.paths.clone();
            let _ = tokio::task::spawn_blocking(move || host.refresh_files(&paths)).await;
        }
        crate::genres::write_finished();
        done
    });
    let Ok(Ok(done)) = job.await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": "Writing stopped unexpectedly"}))).into_response();
    };
    axum::Json(json!({"ok": true, "files": done.files, "albums": done.albums, "failed": done.failed})).into_response()
}

async fn api_artwork_missing(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    let list = tokio::task::spawn_blocking(move || crate::artfetch::missing(&lib)).await.unwrap_or_default();
    let albums: Vec<Value> = list
        .into_iter()
        .map(|(id, title, artist, kind, year)| json!({"id": id, "title": title, "artist": artist, "book": kind == crate::library::Kind::Audiobook, "year": year}))
        .collect();
    axum::Json(json!({"albums": albums})).into_response()
}

/// The Medic's last report, whether it is checking now, and the progress of
/// the cover and genre lookups it offers.
async fn api_medic(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    let _ = tokio::task::spawn_blocking(move || crate::medic::prune(&lib)).await;
    let (report, running) = crate::medic::report();
    if report.is_none() && !running {
        crate::medic::check(server.clone());
    }
    axum::Json(json!({"report": report, "running": running || report.is_none(), "artwork": crate::artfetch::status(), "genres": crate::genres::status()})).into_response()
}

async fn api_medic_count(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap)->Response{
    if let Err(r)=check_admin(&server,addr,&headers).await{return r}
    axum::Json(json!({"count":crate::medic::jobs::badge(&server)})).into_response()
}

async fn api_medic_status(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(params):Query<HashMap<String,String>>)->Response{
    if let Err(r)=check_admin(&server,addr,&headers).await{return r}
    let offset=params.get("offset").and_then(|v|v.parse().ok()).unwrap_or(0);
    axum::Json(crate::medic::jobs::status(&server,offset).unwrap_or_else(|e|json!({"error":e.to_string()}))).into_response()
}

async fn api_medic_control(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,axum::Json(v):axum::Json<Value>)->Response{
    let me=match check_admin(&server,addr,&headers).await{Ok(m)=>m,Err(r)=>return r};
    let action=v["action"].as_str().unwrap_or("").to_string();
    match crate::medic::jobs::command(&server,v).await{
        Ok(value)=>{server.audit("medic.job",me.user.as_ref(),None,action);axum::Json(value).into_response()}
        Err(e)=>(StatusCode::BAD_REQUEST,axum::Json(json!({"error":e.to_string()}))).into_response()
    }
}

async fn api_identify(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    match crate::medic::identify::lookup(&server, id).await {
        Ok(result) => axum::Json(result).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error":error}))).into_response(),
    }
}

async fn api_medic_check(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let started = crate::medic::check(server.clone());
    axum::Json(json!({"ok": true, "started": started})).into_response()
}

/// One item of a finding to fix, instead of all of them.
#[derive(Deserialize, Default)]
struct FixTarget {
    album: Option<u32>,
    path: Option<String>,
}

async fn api_medic_fix(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(action): Path<String>,
    Query(only): Query<FixTarget>,
) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    let target = match (only.album, only.path) {
        (Some(id), _) => crate::medic::Target::Album(id),
        (None, Some(p)) => crate::medic::Target::Path(std::path::PathBuf::from(p)),
        (None, None) => crate::medic::Target::All,
    };
    // Its own task, so the fix and the rescan after it finish even if the page goes away.
    let job = tokio::spawn(async move {
        let host = server.clone();
        let a = action.clone();
        let result = tokio::task::spawn_blocking(move || crate::medic::fix_for(&host, &a, &target)).await.unwrap_or_else(|e| Err(e.to_string()));
        if let Ok(done) = &result {
            server.audit("medic.fix", me.user.as_ref(), None, format!("{action}: {done}"));
            // Tag fixes update the library themselves; moves need a scan.
            if action != "number_discs" {
                rescan_and_wait(&server).await;
            }
            crate::medic::check(server.clone());
        }
        result
    });
    match job.await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(done) => axum::Json(json!({"ok": true, "message": done})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct PlaceQuery {
    place: String,
}

/// The actions plugins add to a place in the interface.
async fn api_plugin_actions(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<PlaceQuery>) -> Response {
    let me = identify_http(&server, addr, &headers, access::Via::Web).await;
    axum::Json(json!({"actions": server.plugins.actions(&q.place, me.admin)})).into_response()
}

#[derive(Deserialize)]
struct ActRequest {
    #[serde(default)]
    context: Value,
    #[serde(default)]
    values: Value,
    /// For an action that plays: the player to play on.
    #[serde(default)]
    player: Option<String>,
}

async fn api_plugin_act(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path((id, action)): Path<(String, String)>, axum::Json(r): axum::Json<ActRequest>) -> Response {
    let me = identify_http(&server, addr, &headers, access::Via::Web).await;
    let Some(plugin) = server.plugins.get(&id).cloned() else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "No such plugin"}))).into_response();
    };
    let Some(def) = plugin.manifest.actions.iter().find(|a| a.id == action) else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "No such action"}))).into_response();
    };
    if def.admin_only && !me.admin {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "Only an admin can do that"}))).into_response();
    }
    let label = def.label.clone();
    let plays = def.plays && plugin.manifest.tracks;
    let player = r.player.clone().filter(|p| !p.is_empty());
    if plays && player.is_none() {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Choose a player first"}))).into_response();
    }
    let reply = match plugin.act(&action, r.context, r.values).await {
        Ok(reply) => reply,
        Err(e) => return (StatusCode::BAD_GATEWAY, axum::Json(json!({"error": e}))).into_response(),
    };
    let mut message = reply["message"].as_str().unwrap_or("Done").to_string();
    if plays && let Some(player) = player {
        let found = reply["tracks"].as_array().and_then(|t| t.first()).and_then(|t| {
            let key = t["key"].as_str()?.trim();
            (!key.is_empty() && key.len() <= 200 && !key.chars().any(char::is_control)).then_some(())?;
            Some((format!("{}{key}", crate::plugins::tracks::prefix(&id)), crate::plugins::tracks::Meta::from_value(t)?))
        });
        let Some((source, meta)) = found else {
            let why = reply["message"].as_str().unwrap_or("Nothing found to play");
            return (StatusCode::NOT_FOUND, axum::Json(json!({"error": why}))).into_response();
        };
        crate::plugins::tracks::remember(&server.lib.db, &source, &meta);
        // Play it now, leaving the rest of the queue as it was.
        let run = |cmd: Vec<String>| { let (server, me, player) = (server.clone(), me.clone(), player.clone()); async move { crate::commands::execute(&server, &me, Some(&player), &cmd).await } };
        let s = |x: &str| x.to_string();
        let index = run(vec![s("playlist"), s("index"), s("?")]).await.ok().and_then(|v| v["_index"].as_u64());
        let queued = run(vec![s("status"), s("-"), s("1")]).await.ok().and_then(|v| v["playlist_tracks"].as_u64()).unwrap_or(0);
        let done = if queued == 0 || index.is_none() {
            run(vec![s("playlist"), s("play"), source.clone(), meta.title.clone()]).await
        } else {
            match run(vec![s("playlist"), s("insert"), source.clone(), meta.title.clone()]).await {
                Ok(_) => run(vec![s("playlist"), s("index"), (index.unwrap_or(0) + 1).to_string()]).await,
                Err(e) => Err(e),
            }
        };
        if let Err(e) = done {
            return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response();
        }
        if reply["message"].as_str().is_none() {
            message = format!("Playing {} from {}", meta.title, plugin.manifest.name);
        }
    }
    // Choices to pick from: the action runs again with the picked one's values.
    let choices: Vec<Value> = reply["choices"].as_array().into_iter().flatten().take(10).filter_map(|c| {
        let label = c["label"].as_str()?.chars().take(300).collect::<String>();
        let values = c["values"].as_object()?;
        Some(json!({"label": label, "detail": c["detail"].as_str().map(|d| d.chars().take(300).collect::<String>()), "values": values}))
    }).collect();
    if !choices.is_empty() {
        return axum::Json(json!({"ok": true, "message": reply["message"].as_str(), "choices": choices})).into_response();
    }
    server.audit("plugin.action", me.user.as_ref(), None, format!("{}: {label}", plugin.manifest.name));
    axum::Json(json!({"ok": true, "message": message})).into_response()
}

#[derive(Deserialize)]
struct TrackSource {
    source: String,
}

/// Suggested tags for keeping a plugin's song in the library.
async fn api_track_details(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<TrackSource>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let Some(plugin) = server.plugins.source(&q.source).filter(|_| crate::plugins::tracks::is_track(&q.source)).cloned() else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "Not a plugin's song"}))).into_response();
    };
    match crate::plugins::tracks::details(&plugin, &server.lib.db, &q.source).await {
        Ok(found) => axum::Json(json!({"ok": true, "tags": found})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, axum::Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct KeepRequest {
    source: String,
    #[serde(flatten)]
    tags: crate::plugins::tracks::Keep,
}

/// Keep a plugin's song in the music library, with the tags given.
async fn api_track_keep(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(r): axum::Json<KeepRequest>) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    let Some(plugin) = server.plugins.source(&r.source).filter(|_| crate::plugins::tracks::is_track(&r.source)).cloned() else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "Not a plugin's song"}))).into_response();
    };
    match crate::plugins::tracks::keep(&plugin, &r.source, &r.tags, &server.cfg).await {
        Ok(path) => {
            server.audit("plugin.keep", me.user.as_ref(), None, format!("{}: kept {} as {}", plugin.manifest.name, r.source, path.display()));
            axum::Json(json!({"ok": true, "path": path, "message": format!("Kept {} in the library", r.tags.title)})).into_response()
        }
        Err(e) => {
            tracing::warn!("couldn't keep {}: {e}", r.source);
            (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response()
        }
    }
}

async fn api_artwork_status(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    axum::Json(crate::artfetch::status()).into_response()
}

#[derive(Deserialize)]
struct ArtStart {
    #[serde(default)]
    upgrade: bool,
}

async fn api_artwork_start(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(b): axum::Json<ArtStart>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let started = crate::artfetch::start(server.lib.clone(), server.cfg.artwork_cache(), b.upgrade);
    axum::Json(json!({"ok": started, "error": if started { None } else { Some("A search is already running.") }})).into_response()
}

async fn api_artwork_cancel(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    crate::artfetch::cancel();
    axum::Json(json!({"ok": true})).into_response()
}

// ------------------------------------------------------------------ album editing

async fn api_activity(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Query(filter): Query<crate::audit::Filter>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let summary = match filter.bucket {
        Some(_) => crate::audit::summary(&server.lib.db, &filter).map(Some),
        None => Ok(None),
    };
    match crate::audit::list(&server.lib.db, &filter).and_then(|events| summary.map(|s| (events, s))) {
        Ok((mut events, summary)) => {
            for event in &mut events { crate::commands::fill_in_activity(&server, event); }
            // With the summary (not each time the page follows along), what
            // every player in the log is called, connected or not, and which
            // of them have done anything.
            let (players, active) = match summary {
                Some(_) => (Some(activity_players(&server).await), crate::audit::active_players(&server.lib.db).ok()),
                None => (None, None),
            };
            axum::Json(json!({"events":events, "summary":summary, "players":players, "active_players":active})).into_response()
        }
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error":"Could not read activity"}))).into_response(),
    }
}

/// Player names by id: the current one where Trill still knows the player,
/// else the last one in the log.
async fn activity_players(server: &Arc<Server>) -> std::collections::BTreeMap<String, String> {
    let mut names = crate::audit::player_names(&server.lib.db).unwrap_or_default();
    for (id, prefs) in &server.state.lock().players {
        if let Some(name) = prefs.name.as_ref().or(prefs.last_name.as_ref()) {
            names.insert(id.clone(), name.clone());
        }
    }
    names.extend(server.call(|c| c.players.iter().map(|(id, p)| (id.clone(), p.name.clone())).collect::<Vec<_>>()).await);
    names
}

/// Where an album's songs are on disk, for admins only: the album page
/// shows it in a closed "Files" section, to sort out duplicates and strays.
async fn api_album_files(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Path(id): Path<u32>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await { return response; }
    let lib = server.lib.clone();
    let files = tokio::task::spawn_blocking(move || -> Option<Vec<Value>> {
        lib.album(id)?;
        Some(lib.tracks_info(&lib.album_track_ids(id)).iter().map(|t| json!({"id": t.id, "title": t.title,
            "track": t.track_no, "disc": t.disc, "path": t.path, "size": t.size, "duration_ms": t.duration_ms})).collect())
    }).await.ok().flatten();
    match files {
        Some(files) => axum::Json(json!({"files": files})).into_response(),
        None => (StatusCode::NOT_FOUND, axum::Json(json!({"error": "unknown album"}))).into_response(),
    }
}

async fn api_album_remove(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Path(id): Path<u32>,
) -> Response {
    let me = match check_admin(&server, addr, &headers).await { Ok(me) => me, Err(response) => return response };
    let host = server.clone();
    let result = tokio::task::spawn_blocking(move || {
            let mut paths: Vec<_> = host.lib.tracks_info(&host.lib.album_track_ids(id)).into_iter().map(|t| t.path).collect();
            paths.extend(crate::library::coverqueue::folder_cover(&host.lib, id));
            crate::library::tagqueue::settle(&host.lib, &paths);
            let moved = crate::library::removal::move_album(&host.lib, &host.cfg, id);
            if moved.is_ok() {
                let paths: Vec<_> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                let _ = crate::library::tagqueue::forget(&host.lib, &paths);
            }
            moved
        })
        .await.unwrap_or_else(|_| Err("Album removal was interrupted".into()));
    match result {
        Ok((folder, title, count)) => {
            server.audit("album.removed", me.user.as_ref(), None,
                format!("{title} (album {id}, {count} files) moved to {}", folder.display()));
            rescan_and_wait(&server).await;
            axum::Json(json!({"ok":true,"destination":folder,"files":count})).into_response()
        }
        Err(error) => {
            server.audit("album.remove_failed", me.user.as_ref(), None, format!("Album {id}: {error}"));
            server.rescan(false);
            (StatusCode::BAD_REQUEST, axum::Json(json!({"error":error}))).into_response()
        }
    }
}

/// An album's details for the editor, from the library database: the files
/// aren't read (the database is kept in step with them,
/// `Server::refresh_files`, and is ahead of them just after an edit). Values the scanner filled in when a tag
/// was missing (a title from the file name) are shown as they are; the
/// editor only writes fields that were changed. Books also get the series
/// already in the library, for the Series field's suggestions.
async fn api_album_details(State(server): S, Path(id): Path<u32>) -> Response {
    let lib = server.lib.clone();
    let r = tokio::task::spawn_blocking(move || -> Option<Value> {
        let al = lib.album(id)?;
        let ids = lib.album_track_ids(id);
        let infos = lib.tracks_info(&ids);
        let book = al.kind == crate::library::Kind::Audiobook;
        let first = infos.first();
        let (series, series_part) = if book { lib.tagged_series(id) } else { Default::default() };
        let mut album = json!({"title": al.title,
            "album_artist": first.and_then(|t| t.album_artist.as_ref()).map(|a| a.1.clone()).or_else(|| al_artist(&al)).unwrap_or_default(),
            "year": if al.year > 0 { al.year.to_string() } else { String::new() },
            "genre": first.map(|t| t.genres.iter().map(|g| g.1.as_str()).collect::<Vec<_>>().join("; ")).unwrap_or_default(),
            "series": series, "series_part": series_part,
            "compilation": al.compilation, "kind": if book { "audiobook" } else { "music" },
            "shared_folder": lib.album_folder_shared(id),
            "has_previous_cover": crate::library::coverqueue::folder_cover(&lib, id).is_some_and(|c| crate::library::coverqueue::has_previous(&lib, &c))});
        if book {
            album["age_rating"] = json!(lib.book_age_rating(id));
            album["child_safe"] = json!(lib.book_child_safe(id));
            album["known_series"] = json!(lib.series_names());
        }
        let tracks: Vec<Value> = infos.iter().map(|t| {
            let mark = lib.explicit_mark(t);
            json!({"id": t.id, "file": t.path.file_name().map(|f| f.to_string_lossy().to_string()),
                "title": t.title, "artist": t.artist_names(),
                "track": t.track_no, "disc": t.disc, "explicit": t.explicit(), "explicit_mark": mark,
                "explicit_reason": crate::library::explicit::reason(t.flags, mark)})
        }).collect();
        Some(json!({"album": album, "tracks": tracks}))
    })
    .await
    .ok()
    .flatten();
    match r {
        Some(v) => axum::Json(v).into_response(),
        None => (StatusCode::NOT_FOUND, axum::Json(json!({"error": "unknown album"}))).into_response(),
    }
}

fn al_artist(al: &crate::library::AlbumInfo) -> Option<String> {
    (al.artist != "Various Artists" && al.artist != "No Artist").then(|| al.artist.clone())
}

#[derive(Deserialize)]
struct AlbumEdit {
    #[serde(default)]
    album: crate::library::tagedit::TagChanges,
    #[serde(default)]
    tracks: Vec<TrackEdit>,
}

#[derive(Deserialize)]
struct TrackEdit {
    id: u32,
    #[serde(flatten)]
    changes: crate::library::tagedit::TagChanges,
}

/// Rescan for changed files and wait for it, so the reply reflects the edit.
async fn rescan_and_wait(server: &Arc<Server>) {
    let mut bus = server.events.subscribe();
    server.rescan(false);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    while server.scan.running.load(std::sync::atomic::Ordering::SeqCst) {
        if tokio::time::timeout_at(deadline, bus.recv()).await.is_err() {
            break;
        }
    }
}

/// Save edited details in the library and return the album's (possibly new)
/// id. The files are written in the background (library/tagqueue.rs).
async fn api_album_save(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, axum::Json(e): axum::Json<AlbumEdit>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let host = server.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(usize, u32), String> {
        let lib = &host.lib;
        let ids = lib.album_track_ids(id);
        let first = *ids.first().ok_or("unknown album")?;
        let edits: Vec<_> = ids.iter().map(|t| {
            let mut c = e.album.clone();
            if let Some(te) = e.tracks.iter().find(|x| x.id == *t) {
                // Only what belongs to a song; the rest is album-wide.
                let tc = &te.changes;
                c.merge(&crate::library::tagedit::TagChanges {
                    title: tc.title.clone(), artist: tc.artist.clone(), track: tc.track, disc: tc.disc, ..Default::default()
                });
            }
            (*t, c)
        }).collect();
        let changed = crate::library::tagqueue::edit(lib, &edits)?;
        if changed > 0 {
            host.library_updated();
        }
        Ok((changed, first))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok((n, first)) => {
            let album = server.lib.track(first).and_then(|t| t.album_id);
            axum::Json(json!({"ok": true, "files": n, "album_id": album})).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

/// Album edits still to be written to the files, and those that couldn't be.
async fn api_tag_edits(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    let (waiting, failed) = tokio::task::spawn_blocking(move || (crate::library::tagqueue::count(&lib), crate::library::tagqueue::failures(&lib))).await.unwrap_or_default();
    axum::Json(json!({"waiting": waiting, "failed": failed})).into_response()
}

#[derive(Deserialize)]
struct TagEditPaths {
    paths: Vec<String>,
}

/// Try the edits (and covers) for these files again, or give up on them and
/// go back to what the files have.
async fn api_tag_edits_act(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(action): Path<String>, axum::Json(e): axum::Json<TagEditPaths>) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    let host = server.clone();
    let done = tokio::task::spawn_blocking(move || -> Result<(), String> {
        match action.as_str() {
            "retry" => crate::library::tagqueue::retry(&host.lib, &e.paths).map_err(|e| e.to_string()),
            "discard" => {
                let covers = crate::library::coverqueue::albums(&host.lib, Some(&e.paths));
                crate::library::tagqueue::forget(&host.lib, &e.paths).map_err(|e| e.to_string())?;
                if !covers.is_empty() {
                    crate::library::coverqueue::changed(&host.lib);
                    host.lib.bump_generation();
                    cover_changed(&host, &covers);
                }
                host.audit("tags.discard", me.user.as_ref(), None, format!("Gave up writing edits to {} files", e.paths.len()));
                // Songs only: a folder's cover isn't one.
                host.refresh_files(&e.paths.iter().map(std::path::PathBuf::from).filter(|p| host.lib.find_track_by_path(p).is_some()).collect::<Vec<_>>());
                Ok(())
            }
            _ => Err("Unknown action".into()),
        }
    }).await.unwrap_or_else(|e| Err(e.to_string()));
    match done {
        Ok(()) => axum::Json(json!({"ok": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

/// After an album's cover changed: drop resized copies, and let Medic look
/// again without keeping anyone waiting (it opens files).
fn cover_changed(server: &Arc<Server>, albums: &[u32]) {
    for id in albums {
        crate::library::artwork::forget(&server.cfg.artwork_cache(), *id);
        crate::artfetch::look_again(*id);
    }
    let lib = server.lib.clone();
    tokio::task::spawn_blocking(move || crate::medic::recheck_covers(&lib));
}

#[derive(Deserialize)]
struct CoverUrl {
    url: String,
}

/// Upload a cover (image bytes), or pick one found online (JSON {"url"}).
/// It shows at once; `coverqueue` saves it in the album's folder (the old one
/// kept as cover.previous.jpg), or inside each file when the folder holds
/// other albums too.
async fn api_album_cover(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, body: axum::body::Bytes) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let is_json = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|c| c.contains("json")).unwrap_or(false);
    let bytes = if is_json {
        let Ok(c) = serde_json::from_slice::<CoverUrl>(&body) else {
            return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "expected {\"url\": ...}"}))).into_response();
        };
        if !c.url.starts_with("https://") && !c.url.starts_with("http://") {
            return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "not a web address"}))).into_response();
        }
        match crate::artfetch::fetch_image(&c.url).await {
            Some(b) => bytes::Bytes::from(b),
            None => return (StatusCode::BAD_GATEWAY, axum::Json(json!({"error": "couldn't download that cover"}))).into_response(),
        }
    } else {
        body
    };
    let host = server.clone();
    let res = tokio::task::spawn_blocking(move || {
        let how = crate::library::coverqueue::save(&host.lib, id, &bytes)?;
        cover_changed(&host, &[id]);
        Ok((how, crate::library::coverqueue::version(&host.lib)))
    }).await.unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok((how, covers)) => axum::Json(json!({"ok": true, "saved": how, "covers": covers})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct AliasEdit {
    aliases: Vec<crate::library::aliases::Alias>,
}

/// Replace an artist's other names (saved in the database and artist.nfo).
async fn api_artist_aliases(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, axum::Json(b): axum::Json<AliasEdit>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    match tokio::task::spawn_blocking(move || crate::library::aliases::set(&lib, id, b.aliases)).await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(list) => axum::Json(json!({"aliases": list})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

/// Put back the cover that was replaced (swapping, so it can be undone too).
async fn api_album_cover_restore(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let host = server.clone();
    let res = tokio::task::spawn_blocking(move || {
        crate::library::coverqueue::restore(&host.lib, id)?;
        cover_changed(&host, &[id]);
        Ok(crate::library::coverqueue::version(&host.lib))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok(covers) => axum::Json(json!({"ok": true, "covers": covers})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

/// The cover that was replaced (see `coverqueue::previous`), to look at before restoring.
async fn api_album_cover_previous(State(server): S, headers: HeaderMap, Path(id): Path<u32>) -> Response {
    let lib = server.lib.clone();
    let bytes = tokio::task::spawn_blocking(move || crate::library::coverqueue::folder_cover(&lib, id).and_then(|c| crate::library::coverqueue::previous(&lib, &c))).await.ok().flatten();
    match bytes {
        Some(b) => image_response(&headers, b, "image/jpeg", NO_CACHE),
        None => (StatusCode::NOT_FOUND, "no previous cover").into_response(),
    }
}

/// Covers found online for an album, to pick from.
#[derive(Deserialize)]
struct CoverSearch {
    q: Option<String>,
}

async fn api_cover_options(State(server): S, Path(id): Path<u32>, Query(cs): Query<CoverSearch>) -> Response {
    let Some(al) = server.lib.album(id) else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "unknown album"}))).into_response();
    };
    let artist = if al.artist == "No Artist" { String::new() } else { al.artist.clone() };
    let opts = crate::artfetch::options(&al.title, &artist, al.kind == crate::library::Kind::Audiobook, cs.q.as_deref()).await;
    axum::Json(json!({"options": opts})).into_response()
}

async fn api_child_safe_list(State(server): S) -> Response {
    let lib = server.lib.clone();
    let ids = tokio::task::spawn_blocking(move || lib.child_safe_books()).await.unwrap_or_default();
    axum::Json(json!({"ids": ids})).into_response()
}

#[derive(Deserialize)]
struct ChildSafe {
    safe: bool,
}

/// Mark an audiobook safe (or not) for players with parental rules.
async fn api_child_safe(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, axum::Json(b): axum::Json<ChildSafe>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    let ok = tokio::task::spawn_blocking(move || lib.set_book_child_safe(id, b.safe)).await.unwrap_or(false);
    server.invalidate_views();
    axum::Json(json!({"ok": ok})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExplicitMark {
    /// true or false to decide by hand; null to go by tags and lyrics.
    explicit: Option<bool>,
}

async fn api_track_explicit(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, axum::Json(b): axum::Json<ExplicitMark>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    let explicit = tokio::task::spawn_blocking(move || {
        lib.mark_explicit(id, b.explicit);
        lib.track(id).map(|t| t.explicit())
    }).await.ok().flatten();
    match explicit {
        Some(explicit) => axum::Json(json!({"ok": true, "explicit": explicit})).into_response(),
        None => (StatusCode::NOT_FOUND, axum::Json(json!({"error": "unknown track"}))).into_response(),
    }
}

#[derive(Deserialize)]
struct LyricsSearch {
    q: Option<String>,
}

/// The lyrics a song could have, to pick from (`q` searches for other words).
async fn api_lyrics_options(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, Query(search): Query<LyricsSearch>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    match server.lib.lyrics_options(id, search.q.as_deref()).await {
        Ok(found) => axum::Json(found).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, axum::Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LyricsChoice {
    /// An option's id, or null for no lyrics.
    choice: Option<String>,
}

async fn api_lyrics_choose(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, axum::Json(b): axum::Json<LyricsChoice>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let lib = server.lib.clone();
    match tokio::task::spawn_blocking(move || lib.choose_lyrics(id, b.choice.as_deref())).await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(()) => axum::Json(json!({"ok": true})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BookAgeEdit {
    minimum_age: Option<u8>,
}

async fn api_book_age_rating(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<u32>, axum::Json(edit): axum::Json<BookAgeEdit>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    if edit.minimum_age.is_some_and(|age| age > 18) {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Choose a minimum age from 0 to 18"}))).into_response();
    }
    let lib = server.lib.clone();
    match tokio::task::spawn_blocking(move || lib.set_book_age_rating(id, edit.minimum_age)).await {
        Ok(Ok(true)) => {
            server.invalidate_views();
            axum::Json(json!({"ok": true})).into_response()
        }
        Ok(Ok(false)) => (StatusCode::NOT_FOUND, axum::Json(json!({"error": "Unknown audiobook"}))).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": "Couldn't save the age rating"}))).into_response(),
    }
}

async fn api_book_shelves(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let Some(user) = caller.user else { return StatusCode::UNAUTHORIZED.into_response() };
    let shelves = server.lib.db.read(|db| {
        let mut query = db.prepare_cached("SELECT band FROM collapsed_book_shelves WHERE user_id = ?1 ORDER BY band")?;
        query.query_map([user.id], |row| row.get::<_, u8>(0))?.collect::<rusqlite::Result<Vec<_>>>()
    });
    match shelves {
        Ok(collapsed) => ([(header::CACHE_CONTROL, "no-store")], axum::Json(json!({"collapsed": collapsed}))).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct BookShelfEdit { collapsed: bool }

async fn api_book_shelf_set(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(band): Path<u8>, axum::Json(edit): axum::Json<BookShelfEdit>) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let Some(user) = caller.user else { return StatusCode::UNAUTHORIZED.into_response() };
    if !crate::library::books::BOOK_AGE_BANDS.iter().any(|age| age.min == band) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let sql = if edit.collapsed {
        "INSERT OR IGNORE INTO collapsed_book_shelves(user_id, band) VALUES(?1, ?2)"
    } else {
        "DELETE FROM collapsed_book_shelves WHERE user_id = ?1 AND band = ?2"
    };
    match server.lib.db.write(|db| db.execute(sql, rusqlite::params![user.id, band])) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct SecurityPatch {
    player_approval: Option<bool>,
}

async fn api_put_security(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(p): axum::Json<SecurityPatch>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let connected: Vec<String> = server.call(|c| c.connected_ids()).await;
    let mut st = server.state.lock();
    let mut sec = st.security.clone();
    if let Some(on) = p.player_approval {
        if on && !sec.player_approval {
            // Everything already known or connected stays allowed.
            for id in st.players.keys().cloned().chain(connected) {
                if !sec.approved_players.contains(&id) {
                    sec.approved_players.push(id);
                }
            }
        }
        sec.player_approval = on;
    }
    st.security = sec;
    drop(st);
    server.mark_dirty();
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_approve_player(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let id = id.to_ascii_lowercase();
    {
        let mut st = server.state.lock();
        st.security.pending_players.remove(&id);
        st.security.blocked_players.retain(|m| *m != id);
        if !st.security.approved_players.contains(&id) {
            st.security.approved_players.push(id);
        }
    }
    server.mark_dirty();
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_block_player(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let id = id.to_ascii_lowercase();
    {
        let mut st = server.state.lock();
        st.security.pending_players.remove(&id);
        st.security.approved_players.retain(|m| *m != id);
        if !st.security.blocked_players.contains(&id) {
            st.security.blocked_players.push(id.clone());
        }
    }
    server.mark_dirty();
    server.call(move |c| c.kick(&id)).await;
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_dismiss_pending(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    server.state.lock().security.pending_players.remove(&id.to_ascii_lowercase());
    server.mark_dirty();
    axum::Json(json!({"ok": true})).into_response()
}


// ------------------------------------------------------------------ remote access

/// Remote access: whether it's set up and connected, and (for admins) the
/// paired devices.
async fn api_remote(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let me = identify_http(&server, addr, &headers, access::Via::Web).await;
    let cfg = &server.cfg.remote;
    let enabled = cfg.relay.as_deref().is_some_and(|r| !r.trim().is_empty());
    let mut out = json!({"enabled": enabled, "connected": crate::remote::CONNECTED.load(std::sync::atomic::Ordering::Relaxed),
        "relay": cfg.relay, "server": cfg.server, "remote": crate::remote::device_of(addr.ip()).is_some(),
        "fingerprint": enabled.then(|| crate::remote::identity(&server.cfg.data_dir).ok()).flatten().map(|i| i.fingerprint())});
    if me.admin {
        out["devices"] = json!(crate::remote::devices(&server.lib.db));
    }
    axum::Json(out).into_response()
}

#[derive(Deserialize)]
struct PairRequest {
    #[serde(default)]
    name: String,
}

/// Pair a device for use away from home. Only at home, by someone signed in
/// (not a child); the answer holds the device's token, shown only this once.
async fn api_remote_pair(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(req): axum::Json<PairRequest>) -> Response {
    let me = identify_http(&server, addr, &headers, access::Via::Web).await;
    let refuse = |msg: &str| (StatusCode::FORBIDDEN, axum::Json(json!({"error": msg}))).into_response();
    let cfg = &server.cfg.remote;
    let Some(relay) = cfg.relay.clone().filter(|r| !r.trim().is_empty()) else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "Remote access isn't set up on this server"}))).into_response();
    };
    if crate::remote::device_of(addr.ip()).is_some() {
        return refuse("Pair new devices at home");
    }
    let child = me.user.as_ref().is_some_and(|u| u.role == crate::users::Role::Child);
    if child || (me.user.is_none() && !me.admin) {
        return refuse("Sign in to use Trill away from home");
    }
    let identity = match crate::remote::identity(&server.cfg.data_dir) {
        Ok(i) => i,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": e.to_string()}))).into_response(),
    };
    let who = me.user.as_ref().map(|u| u.name.clone()).unwrap_or_default();
    let name = if req.name.trim().is_empty() { who.clone() } else if who.is_empty() { req.name.clone() } else { format!("{}: {}", who, req.name.trim()) };
    match crate::remote::pair(&server.lib.db, &name) {
        Ok(paired) => {
            server.audit("remote.paired", me.user.as_ref(), None, format!("Paired {name} for use away from home"));
            axum::Json(json!({"relay": relay, "server": cfg.server, "fingerprint": identity.fingerprint(), "token": paired.token,
                "door": paired.door, "device_id": paired.id, "address": crate::remote::device_address(paired.id).to_string()})).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": e}))).into_response(),
    }
}

async fn api_remote_forget(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    axum::Json(json!({"ok": crate::remote::forget(&server.lib.db, id)})).into_response()
}

// ------------------------------------------------------------------ web UI

// Keep the embedded files in statics so editing one doesn't invalidate
// the code of every handler that uses it during incremental builds.
static INDEX_HTML: &str = include_str!("../web/index.html");
static APP_JS: &str = include_str!("../web/app.js");
static APP_CSS: &str = include_str!("../web/app.css");
static RANDOM_GRID_JS: &str = include_str!("../web/random-grid.js");
static SETUP_JS: &str = include_str!("../web/setup.js");
static SONGBOARD_JS: &str = include_str!("../web/songboard-install.js");

/// Identifies this build: the version, the web page and the executable's
/// timestamp, so any upgrade gives a new id.
fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (env!("CARGO_PKG_VERSION"), INDEX_HTML, APP_JS, APP_CSS, RANDOM_GRID_JS, SETUP_JS, SONGBOARD_JS).hash(&mut h);
        std::env::current_exe().and_then(std::fs::metadata).and_then(|m| m.modified()).ok().hash(&mut h);
        format!("{:016x}", h.finish())
    })
}

/// Menu icons for Squeezebox apps and controllers (the Jive menus).
const ICONS: &[(&str, &[u8])] = &[
    ("albums", include_bytes!("../web/icons/albums.png")),
    ("artists", include_bytes!("../web/icons/artists.png")),
    ("audiobooks", include_bytes!("../web/icons/audiobooks.png")),
    ("bedtime", include_bytes!("../web/icons/bedtime.png")),
    ("best", include_bytes!("../web/icons/best.png")),
    ("christmas", include_bytes!("../web/icons/christmas.png")),
    ("continue", include_bytes!("../web/icons/continue.png")),
    ("favorites", include_bytes!("../web/icons/favorites.png")),
    ("folder", include_bytes!("../web/icons/folder.png")),
    ("genres", include_bytes!("../web/icons/genres.png")),
    ("live", include_bytes!("../web/icons/live.png")),
    ("mymusic", include_bytes!("../web/icons/mymusic.png")),
    ("new", include_bytes!("../web/icons/new.png")),
    ("podcasts", include_bytes!("../web/icons/podcasts.png")),
    ("radio", include_bytes!("../web/icons/live.png")),
    ("random", include_bytes!("../web/icons/random.png")),
    ("search", include_bytes!("../web/icons/search.png")),
    ("tours", include_bytes!("../web/icons/tours.png")),
    ("years", include_bytes!("../web/icons/years.png")),
];

/// `/icons/<name>.png`, or `/icons/<name>_<w>x<h>[_m].png` as SqueezePlay
/// asks for icons at its own size.
async fn ui_icon(State(server): S, Path(file): Path<String>) -> Response {
    let stem = file.trim_end_matches(".png");
    let (name, size) = match stem.split_once('_') {
        Some((n, rest)) => (n, rest.split(['x', '_']).next().and_then(|w| w.parse::<u32>().ok())),
        None => (stem, None),
    };
    let Some(png) = ICONS.iter().find(|(n, _)| *n == name).map(|(_, bytes)| *bytes)
        .or_else(|| server.plugins.get(name).map(|plugin| plugin.icon))
    else { return StatusCode::NOT_FOUND.into_response() };
    let bytes = match size.filter(|s| (8..256).contains(s)) {
        Some(s) => match image::load_from_memory(png) {
            Ok(img) => {
                let mut out = std::io::Cursor::new(Vec::new());
                if img.resize(s, s, image::imageops::FilterType::Lanczos3).write_to(&mut out, image::ImageFormat::Png).is_err() {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                out.into_inner()
            }
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        None => png.to_vec(),
    };
    ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "max-age=86400")], bytes).into_response()
}

async fn ui_index(State(server): S, headers: HeaderMap) -> Response {
    ui_file(&server, &headers, "index.html", "text/html; charset=utf-8", INDEX_HTML).await
}

async fn ui_asset(State(server): S, headers: HeaderMap, Path(file): Path<String>) -> Response {
    let (content_type, bytes): (&str, &[u8]) = match file.as_str() {
        "app.js" => return ui_file(&server, &headers, "app.js", "text/javascript; charset=utf-8", APP_JS).await,
        "app.css" => return ui_file(&server, &headers, "app.css", "text/css; charset=utf-8", APP_CSS).await,
        "random-grid.js" => return ui_file(&server, &headers, "random-grid.js", "text/javascript; charset=utf-8", RANDOM_GRID_JS).await,
        "setup.js" => return ui_file(&server, &headers, "setup.js", "text/javascript; charset=utf-8", SETUP_JS).await,
        "songboard-install.js" => return ui_file(&server, &headers, "songboard-install.js", "text/javascript; charset=utf-8", SONGBOARD_JS).await,
        "fonts.css" => ("text/css; charset=utf-8", include_bytes!("../branding/fonts/fonts.css")),
        "BarlowSemiCondensed-Medium.ttf" => ("font/ttf", include_bytes!("../branding/fonts/BarlowSemiCondensed-Medium.ttf")),
        "BarlowSemiCondensed-SemiBold.ttf" => ("font/ttf", include_bytes!("../branding/fonts/BarlowSemiCondensed-SemiBold.ttf")),
        "BarlowSemiCondensed-Bold.ttf" => ("font/ttf", include_bytes!("../branding/fonts/BarlowSemiCondensed-Bold.ttf")),
        "trill-display.woff2" => ("font/woff2", include_bytes!("../branding/fonts/trill-display.woff2")),
        "trill-display-small.woff2" => ("font/woff2", include_bytes!("../branding/fonts/trill-display-small.woff2")),
        "OFL.txt" => ("text/plain; charset=utf-8", include_bytes!("../branding/fonts/OFL.txt")),
        "trill-bird-light.svg" => ("image/svg+xml", include_bytes!("../branding/svg/trill-bird-light.svg")),
        "trill-bird-dark.svg" => ("image/svg+xml", include_bytes!("../branding/svg/trill-bird-dark.svg")),
        "trill-icon.svg" => ("image/svg+xml", include_bytes!("../branding/svg/trill-icon.svg")),
        "trill-nothing-playing.svg" => ("image/svg+xml", include_bytes!("../branding/svg/trill-nothing-playing.svg")),
        "trill-icon-32.png" => ("image/png", include_bytes!("../branding/light/app-icon-32.png")),
        "trill-icon-192.png" => ("image/png", include_bytes!("../branding/light/app-icon-192.png")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "max-age=86400")], bytes).into_response()
}

/// Whether the client takes gzip.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|e| e.trim().split(';').next() == Some("gzip")))
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut z = flate2::write::GzEncoder::new(Vec::with_capacity(bytes.len() / 4), flate2::Compression::fast());
    let _ = z.write_all(bytes);
    z.finish().unwrap_or_default()
}

/// An embedded web file, gzipped once, and its ETag.
struct Packed {
    tag: String,
    gz: Vec<u8>,
}

fn packed(file: &str, body: &'static str) -> &'static Packed {
    use sha2::{Digest, Sha256};
    static PACKS: std::sync::OnceLock<parking_lot::Mutex<HashMap<String, &'static Packed>>> = std::sync::OnceLock::new();
    let mut packs = PACKS.get_or_init(Default::default).lock();
    packs.entry(file.to_string()).or_insert_with(|| {
        let tag = format!("\"{}\"", Sha256::digest(body.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect::<String>());
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let _ = std::io::Write::write_all(&mut z, body.as_bytes());
        Box::leak(Box::new(Packed { tag, gz: z.finish().unwrap_or_default() }))
    })
}

async fn ui_file(server: &Server, headers: &HeaderMap, file: &str, content_type: &'static str, embedded: &'static str) -> Response {
    if let Some(dir) = &server.cfg.web_dir {
        let path = dir.join(file);
        return match tokio::fs::read(&path).await {
            Ok(bytes) => ([(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND.into_response(),
            Err(e) => {
                tracing::warn!("cannot read web asset {}: {e}", path.display());
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        };
    }
    // Checked each time (a new version shows at once), but answered with
    // "not modified" when it hasn't changed, and sent gzipped when it has.
    let p = packed(file, embedded);
    let tag = HeaderValue::from_str(&p.tag).unwrap_or(HeaderValue::from_static("\"\""));
    let vary = (header::VARY, HeaderValue::from_static("Accept-Encoding"));
    let cache = (header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == p.tag)) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag), cache, vary]).into_response();
    }
    if accepts_gzip(headers) && !p.gz.is_empty() {
        return ([(header::CONTENT_TYPE, HeaderValue::from_static(content_type)), (header::CONTENT_ENCODING, HeaderValue::from_static("gzip")), (header::ETAG, tag), cache, vary], p.gz.clone()).into_response();
    }
    ([(header::CONTENT_TYPE, HeaderValue::from_static(content_type)), (header::ETAG, tag), cache, vary], embedded).into_response()
}

// ------------------------------------------------------------------ JSON-RPC

/// What a paired device may reach through the relay without a signed-in
/// person: the sign-in page and picker, the app's files, and media whose
/// address it was given (players and web players have their own keys).
fn away_without_session(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    match *method {
        Method::GET | Method::HEAD => path == "/" || path == "/api/people" || path == "/stream.mp3"
            || ["/ui/", "/icons/", "/music/", "/imageproxy/", "/webplayer/"].iter().any(|p| path.starts_with(p)),
        Method::POST => path == "/api/login",
        _ => false,
    }
}

#[test]
fn relay_devices_need_a_session_for_control() {
    use axum::http::Method;
    assert!(away_without_session(&Method::GET, "/ui/app.js"));
    assert!(away_without_session(&Method::POST, "/api/login"));
    for (m, p) in [(Method::POST, "/jsonrpc.js"), (Method::POST, "/cometd"), (Method::GET, "/api/state"), (Method::GET, "/events"),
        (Method::POST, "/api/webplayer/claim"), (Method::DELETE, "/api/people/1"), (Method::GET, "/board/x/events")] {
        assert!(!away_without_session(&m, p), "{m} {p}");
    }
}

/// The web session token, from the session cookie.
fn session_token(headers: &HeaderMap) -> Option<String> {
    crate::users::token_from_cookies(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()))
}

pub(crate) async fn identify_http(server: &Arc<Server>, addr: SocketAddr, headers: &HeaderMap, via: access::Via) -> access::Caller {
    if let Some(agent) = crate::agents::agent(server.cfg.source.as_deref(), addr.ip(), headers) {
        return access::Caller { ip: Some(addr.ip()), mac: None, admin: true, restriction: None, user: Some(agent), device: None };
    }
    let user_agent = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok());
    let mut caller = access::identify(server, addr.ip(), via, session_token(headers).as_deref(), user_agent).await;
    // Only for the activity log, and only from someone signed in.
    if caller.user.is_some() {
        caller.device = headers.get("x-trill-device").and_then(|v| v.to_str().ok()).and_then(device_name);
    }
    caller
}

/// The app's name for its device, percent-encoded to fit in a header.
fn device_name(value: &str) -> Option<String> {
    let name: String = percent_encoding::percent_decode_str(value).decode_utf8().ok()?
        .chars().filter(|c| !c.is_control()).take(63).collect();
    Some(name.trim().to_owned()).filter(|n| !n.is_empty())
}

// ------------------------------------------------------------------ people & sign-in

/// Everyone in the household, for the "Who's listening?" picker (names
/// only; no secrets), with the players that assume each person.
async fn api_people(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let me = identify_http(&server, addr, &headers, access::Via::Web).await;
    let mut control_ips = if me.admin {
        match crate::users::control_ips(&server.lib.db) {
            Ok(ips) => ips,
            Err(e) => {
                tracing::error!("read linked control IPs: {e}");
                return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": "Couldn't load linked control IP addresses"}))).into_response();
            }
        }
    } else {
        HashMap::new()
    };
    let (assumed, favorite_counts) = {
        let state = server.state.lock();
        let assumed: Vec<_> = state.players.iter().filter_map(|(id, p)| p.assumed_user.map(|u| (id.clone(), u))).collect();
        let mut counts = HashMap::new();
        if me.admin {
            for owner in state.favorites.iter().filter_map(|f| f.player.as_deref()) {
                *counts.entry(owner.to_string()).or_insert(0) += 1;
            }
        }
        (assumed, counts)
    };
    let people: Vec<Value> = crate::users::list(&server.lib.db)
        .into_iter()
        .map(|u| {
            let players: Vec<&String> = assumed.iter().filter(|(_, x)| *x == u.id).map(|(p, _)| p).collect();
            let mut person = json!({"id": u.id, "name": u.name, "role": u.role, "profile": u.profile, "has_pin": u.has_pin(), "google": u.google.is_some(), "players": players});
            if me.admin {
                person["book_age"] = json!(u.book_age);
                person["announce"] = json!(u.may_announce());
                person["control_ips"] = json!(control_ips.remove(&u.id).unwrap_or_default());
                person["favorite_count"] = json!(favorite_counts.get(&u.key()).copied().unwrap_or_default());
            }
            person
        })
        .collect();
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(json!({
        "agent": me.user.as_ref().is_some_and(|u| u.id == -1),
        "people": people, "me": me.user.map(|u| u.id), "admin": me.admin, "player_settings": me.admin || me.restriction.is_none(),
        "server_name": server.cfg.name
    }))).into_response()
}

async fn api_person_create(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(e): axum::Json<crate::users::UserEdit>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    match crate::users::save(&server.lib.db, None, &e) {
        Ok(id) => axum::Json(json!({"ok": true, "id": id})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

async fn api_person_update(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>, axum::Json(e): axum::Json<crate::users::UserEdit>) -> Response {
    // People may change their own PIN; everything else is for admins.
    let me = identify_http(&server, addr, &headers, access::Via::Web).await;
    let own_pin_only = me.user.as_ref().map(|u| u.id == id).unwrap_or(false)
        && e.name.is_none() && e.role.is_none() && e.profile.is_none() && e.control_ips.is_none() && e.books.is_none() && e.announce.is_none();
    if !own_pin_only && let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    match crate::users::save(&server.lib.db, Some(id), &e) {
        Ok(id) => {
            server.invalidate_views();
            axum::Json(json!({"ok": true, "id": id})).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

async fn api_person_delete(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    match crate::users::delete(&server.lib.db, id) {
        Ok(()) => {
            let mut st = server.state.lock();
            for p in st.players.values_mut() {
                if p.assumed_user == Some(id) {
                    p.assumed_user = None;
                }
                if p.listener == Some(id) {
                    p.listener = None;
                }
            }
            drop(st);
            server.mark_dirty();
            axum::Json(json!({"ok": true})).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

fn person_favorites(state: &crate::state::Persisted, owner: &str) -> Vec<Value> {
    state.favorites.iter().enumerate().filter(|(_, f)| f.player.as_deref() == Some(owner))
        .map(|(index, f)| json!({"index": index, "title": f.title, "url": f.url})).collect()
}

async fn api_person_favorites(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let favorites = person_favorites(&server.state.lock(), &crate::users::user_key(id));
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(json!({"favorites": favorites}))).into_response()
}

#[derive(Deserialize)]
struct FavoriteIdentity {
    title: String,
    url: String,
}

async fn api_person_favorite_delete(
    State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Path((id, index)): Path<(i64, usize)>, axum::Json(expected): axum::Json<FavoriteIdentity>,
) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let owner = crate::users::user_key(id);
    let mut state = server.state.lock();
    let matches = state.favorites.get(index).is_some_and(|f| f.player.as_deref() == Some(&owner)
        && f.title == expected.title && f.url == expected.url);
    if matches {
        state.favorites.remove(index);
    }
    let favorites = person_favorites(&state, &owner);
    drop(state);
    if matches {
        server.mark_dirty();
        axum::Json(json!({"favorites": favorites})).into_response()
    } else {
        (StatusCode::CONFLICT, axum::Json(json!({"favorites": favorites, "error": "Favourites changed. Check the updated list and try again."}))).into_response()
    }
}

#[derive(Deserialize)]
struct LoginReq {
    user_id: i64,
    #[serde(default)]
    pin: String,
}

/// Reserve attempts before hashing so concurrent requests cannot bypass the limit.
/// Ten tries per account in five minutes; every further ten wrong PINs in a
/// row lock the account for longer (5 minutes doubling, at most a day).
/// Kept in memory: a restart clears it.
#[derive(Default)]
struct LoginAttempts {
    recent: HashMap<i64, Vec<std::time::Instant>>,
    wrong: HashMap<i64, (u32, Option<std::time::Instant>)>,
    /// Wrong PINs from each paired device away from home.
    devices: HashMap<i64, Vec<std::time::Instant>>,
}

/// Wrong PINs a device away from home may send in a day before it is unpaired.
const DEVICE_WRONG_PINS: usize = 5;

impl LoginAttempts {
    fn allow(&mut self, user: i64, now: std::time::Instant) -> bool {
        if self.wrong.get(&user).and_then(|(_, until)| *until).is_some_and(|until| now < until) { return false; }
        let attempts = self.recent.entry(user).or_default();
        attempts.retain(|at| now.duration_since(*at).as_secs() < 300);
        if attempts.len() >= 10 { return false; }
        attempts.push(now);
        true
    }
    /// A wrong PIN. Returns the lock now in force, if this one started it.
    fn wrong(&mut self, user: i64, now: std::time::Instant) -> Option<std::time::Duration> {
        let (count, until) = self.wrong.entry(user).or_default();
        *count += 1;
        if *count % 10 != 0 { return None; }
        let lock = std::time::Duration::from_secs((300u64 << (*count / 10 - 1).min(9)).min(86_400));
        *until = Some(now + lock);
        Some(lock)
    }
    fn right(&mut self, user: i64) {
        self.recent.remove(&user);
        self.wrong.remove(&user);
    }
    /// A wrong PIN from a paired device. True when it has used up its allowance.
    fn device_wrong(&mut self, device: i64, now: std::time::Instant) -> bool {
        let tries = self.devices.entry(device).or_default();
        tries.retain(|at| now.duration_since(*at).as_secs() < 86_400);
        tries.push(now);
        tries.len() >= DEVICE_WRONG_PINS
    }
}

#[test]
fn wrong_pins_lock_the_account_for_longer_each_time() {
    let mut a = LoginAttempts::default();
    let t = std::time::Instant::now();
    for i in 0..9 { assert!(a.allow(1, t)); assert_eq!(a.wrong(1, t), None, "{i}"); }
    assert!(a.allow(1, t));
    assert_eq!(a.wrong(1, t), Some(std::time::Duration::from_secs(300)));
    assert!(!a.allow(1, t + std::time::Duration::from_secs(299)));
    let later = t + std::time::Duration::from_secs(301);
    for _ in 0..9 { assert!(a.allow(1, later)); a.wrong(1, later); }
    assert!(a.allow(1, later + std::time::Duration::from_secs(300)));
    assert_eq!(a.wrong(1, later), Some(std::time::Duration::from_secs(600)));
    a.right(1);
    assert!(a.allow(1, later));
    for i in 1..DEVICE_WRONG_PINS { assert!(!a.device_wrong(7, t), "{i}"); }
    assert!(a.device_wrong(7, t));
}

async fn api_login(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(r): axum::Json<LoginReq>) -> Response {
    static ATTEMPTS: std::sync::LazyLock<parking_lot::Mutex<LoginAttempts>> = std::sync::LazyLock::new(Default::default);
    static CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let Some(u) = crate::users::get(&server.lib.db, r.user_id) else {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "unknown person"}))).into_response();
    };
    let away = crate::remote::device_of(addr.ip());
    if away.is_some() && !u.has_pin() {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "Away from home, only people with a PIN can sign in. Set one in Settings at home."}))).into_response();
    }
    let mut upgrade = None;
    if u.has_pin() {
        let busy = || (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({"error": "Too many PIN attempts. Try again in five minutes."}))).into_response();
        let Ok(slot) = CHECKS.try_acquire() else { return busy() };
        if !ATTEMPTS.lock().allow(u.id, std::time::Instant::now()) { return busy(); }
        let user = u.clone();
        let checked = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if !user.pin_ok(&r.pin) { return None; }
            Some(user.pin_hash.as_deref().filter(|h| h.starts_with("sha256:")).map(|_| crate::state::hash_pin(&r.pin)))
        }).await;
        let Ok(Some(hash)) = checked else {
            let now = std::time::Instant::now();
            let (lock, spent) = {
                let mut attempts = ATTEMPTS.lock();
                (attempts.wrong(u.id, now), away.is_some_and(|device| attempts.device_wrong(device, now)))
            };
            server.audit("login.failed", Some(&u), None, format!("Wrong PIN from {}", addr.ip()));
            if let Some(lock) = lock {
                tracing::warn!("sign-in for {} locked for {} minutes after repeated wrong PINs", u.name, lock.as_secs() / 60);
                server.audit("login.locked", Some(&u), None, format!("Locked for {} minutes after repeated wrong PINs", lock.as_secs() / 60));
            }
            if spent && let Some(device) = away && crate::remote::forget(&server.lib.db, device) {
                tracing::warn!("remote access: unpaired device {device} after {DEVICE_WRONG_PINS} wrong PINs");
                server.audit("remote.revoked", Some(&u), None, format!("Unpaired device {device} after {DEVICE_WRONG_PINS} wrong PINs away from home"));
            }
            return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "That PIN didn't match"}))).into_response();
        };
        upgrade = hash;
        ATTEMPTS.lock().right(u.id);
    }
    let device = format!("{} {}", addr.ip(), headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or(""));
    match crate::users::new_session(&server.lib.db, &u, &device, upgrade) {
        Ok(token) => {
            let cookie = format!("{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000", crate::users::SESSION_COOKIE);
            ([(header::SET_COOKIE, cookie)], axum::Json(json!({"ok": true, "user": u}))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": e}))).into_response(),
    }
}

/// Emergency revocation after suspected cookie disclosure. Agent credentials
/// and paired devices have independent revocation mechanisms.
async fn api_revoke_sessions(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    match server.lib.db.write(|c| c.execute("DELETE FROM sessions", [])) {
        Ok(count) => {
            server.audit("sessions.revoked", me.user.as_ref(), None, format!("Revoked {count} sign-in sessions"));
            axum::Json(json!({"revoked": count})).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn api_logout(State(server): S, headers: HeaderMap) -> Response {
    if let Some(t) = session_token(&headers) {
        crate::users::end_session(&server.lib.db, &t);
    }
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", crate::users::SESSION_COOKIE);
    ([(header::SET_COOKIE, cookie)], axum::Json(json!({"ok": true}))).into_response()
}

// ------------------------------------------------------------------ push updates

#[derive(Deserialize)]
struct WebClaim {
    device: String,
    tab: String,
    #[serde(default)]
    name: String,
}

/// "Play here": this browser's player, held by this tab.
async fn api_webplayer_claim(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(c): axum::Json<WebClaim>) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    // Name it after the person, if signed in.
    let name = match (&caller.user, c.name.trim()) {
        (Some(u), n) if !n.is_empty() => format!("{}'s {n}", u.name),
        (Some(u), _) => format!("{}'s browser", u.name),
        (None, n) => n.to_string(),
    };
    if !(8..=100).contains(&c.device.len()) || !(1..=100).contains(&c.tab.len()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if !server.admit_player(&crate::webplayer::mac_for(&c.device), crate::webplayer::MODEL, addr.ip()) {
        return deny("This browser player needs approval or is blocked");
    }
    match crate::webplayer::claim(&server, &c.device, &c.tab, &name) {
        Ok(h) => {
            // Give the player time to appear before the UI selects it.
            let mut connected = false;
            for _ in 0..20 {
                let id = h.mac.clone();
                if server.call(move |c| c.connected(&id)).await {
                    connected = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            if !connected {
                return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({"error": "The browser player could not connect"}))).into_response();
            }
            if let Some(u) = &caller.user {
                server.set_listener(&h.mac, Some(u.id));
            }
            axum::Json(json!({"player": h.mac, "token": h.token, "stream": format!("/webplayer/{}/stream.mp3?k={}", h.mac, h.token), "volume": h.volume()})).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct WebRelease {
    player: String,
    tab: String,
}

async fn api_webplayer_release(State(server): S, axum::Json(r): axum::Json<WebRelease>) -> Response {
    crate::webplayer::release(&server, &r.player, &r.tab).await;
    axum::Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct WebKey {
    k: String,
}

fn web_handle(id: &str, k: &str) -> Option<std::sync::Arc<crate::webplayer::Handle>> {
    crate::webplayer::get(id).filter(|h| h.token == k)
}

/// What the playing tab must do now: pause, play, start (reconnect), stop,
/// volume, or "claimed" (another tab took over).
async fn api_webplayer_control(Path(id): Path<String>, Query(q): Query<WebKey>) -> Response {
    use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
    let Some(h) = web_handle(&id, &q.k) else { return (StatusCode::NOT_FOUND, "no such player").into_response() };
    let rx = h.control.subscribe();
    let first = SseEvent::default().data(json!({"op": "hello", "tab": h.tab(), "volume": h.volume()}).to_string());
    let rest = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(v) => return Some((Ok::<_, std::convert::Infallible>(SseEvent::default().data(v.to_string())), rx)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    let stream = futures_util::StreamExt::chain(futures_util::stream::once(async move { Ok(first) }), rest);
    Sse::new(stream).keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(15))).into_response()
}

#[derive(Deserialize)]
struct WebState {
    tab: String,
    playing: bool,
}

/// The tab's audio started or stalled: keeps the position true to what is heard.
async fn api_webplayer_state(Path(id): Path<String>, Query(q): Query<WebKey>, axum::Json(s): axum::Json<WebState>) -> Response {
    match web_handle(&id, &q.k) {
        Some(h) => {
            h.audible(&s.tab, s.playing);
            axum::Json(json!({"ok": true})).into_response()
        }
        None => (StatusCode::NOT_FOUND, "no such player").into_response(),
    }
}

/// The playing tab's audio: one endless MP3 stream.
async fn webplayer_stream(Path(id): Path<String>, Query(q): Query<WebKey>) -> Response {
    let Some(h) = web_handle(&id, &q.k) else { return (StatusCode::NOT_FOUND, "no such player").into_response() };
    let rx = h.listen();
    let body = axum::body::Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, std::io::Error>(b), rx)) }));
    Response::builder()
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .unwrap()
}

#[derive(Deserialize)]
struct EventsQuery {
    player: Option<String>,
    tags: Option<String>,
}

/// Server-Sent Events for the web UI: the selected player's full status,
/// and a summary of every player, pushed the moment anything changes, so
/// the page never polls. (Apps keep using JSON-RPC/Cometd; players use
/// SlimProto.) A burst of changes is coalesced into one update.
async fn events(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<EventsQuery>) -> Response {
    use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let (tx, rx) = tokio::sync::mpsc::channel::<SseEvent>(16);
    let mut bus = server.events.subscribe();
    let tags = q.tags.unwrap_or_else(|| "tags:alcdJKeyoTIrEW".into());
    tokio::spawn(async move {
        let status = |player: String| {
            let (server, caller, tags) = (server.clone(), caller.clone(), tags.clone());
            async move {
                let cmd = vec!["status".to_string(), "-".into(), "1".into(), tags];
                crate::commands::execute(&server, &caller, Some(&player), &cmd).await.ok()
            }
        };
        let players = || {
            let (server, caller) = (server.clone(), caller.clone());
            async move {
                let cmd = ["serverstatus".into(), "0".into(), "100".into(), "local_player:1".into(), "picker:1".into()];
                let list = crate::commands::execute(&server, &caller, None, &cmd).await.ok()?;
                Some(json!({"players": list["players_loop"], "states": list["picker_states"], "local_player": list["local_player"]}))
            }
        };
        let send = |name: &'static str, v: Value| SseEvent::default().event(name).data(v.to_string());
        // Which build of Trill this is, so open pages reload after an upgrade.
        if tx.send(send("hello", json!({"build": build_id(), "covers": crate::library::coverqueue::version(&server.lib)}))).await.is_err() {
            return;
        }
        let mut generation = server.lib.generation();
        if let Some(v) = players().await
            && tx.send(send("players", v)).await.is_err()
        {
            return;
        }
        if let Some(p) = q.player.clone()
            && let Some(v) = status(p).await
            && tx.send(send("status", v)).await.is_err()
        {
            return;
        }
        let mut act = crate::activity::CHANGED.subscribe();
        let activity = |server: Arc<Server>| {
            let (running, recent) = crate::activity::snapshot();
            let mut running: Vec<Value> = running.iter().map(|i| json!(i)).collect();
            // Scans and the artwork job report their own progress.
            if server.scan.running.load(std::sync::atomic::Ordering::Relaxed) {
                let (read, to_read) = (server.scan.read.load(std::sync::atomic::Ordering::Relaxed), server.scan.to_read.load(std::sync::atomic::Ordering::Relaxed));
                let phase = server.scan.phase.lock().clone();
                running.insert(0, json!({"kind": "scan", "label": "Scanning the library", "detail": if to_read > 0 { format!("{phase}: {read} of {to_read} files") } else { phase }}));
            }
            let art = crate::artfetch::status();
            if art.running {
                running.insert(0, json!({"kind": "artwork", "label": "Finding artwork", "detail": format!("{} of {}: {}", art.checked, art.total, art.current)}));
            }
            json!({"running": running, "recent": recent})
        };
        if tx.send(send("activity", activity(server.clone()))).await.is_err() {
            return;
        }
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut was_busy = false;
        loop {
            // Wait for something to happen, then let the burst settle.
            let mut plugins_changed;
            tokio::select! {
                ev = bus.recv() => match ev {
                    Ok(event) if event.cmd.first().is_some_and(|c| c == "assistant") => {
                        // The assistant's conversations, and notes for a player's Now Playing.
                        let note = event.cmd.get(1).is_some_and(|c| c == "note");
                        if note && event.player != q.player { continue; }
                        if tx.send(send("assistant", json!({"session": if note { Value::Null } else { json!(event.cmd.get(1)) }, "note": note}))).await.is_err() { return; }
                        continue;
                    }
                    // A tour started or ended on this player, or the list of them changed.
                    Ok(event) if event.cmd.first().is_some_and(|c| c == "tours") => {
                        let list = event.player.is_none();
                        if (list || event.player == q.player) && tx.send(send("tours", json!({"list": list}))).await.is_err() { return; }
                        continue;
                    }
                    Ok(event) => plugins_changed = event.cmd.first().is_some_and(|c| c == "plugins"),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => plugins_changed = true,
                    Err(_) => return,
                },
                ch = act.changed() => {
                    if ch.is_err() { return; }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    act.mark_unchanged();
                    if tx.send(send("activity", activity(server.clone()))).await.is_err() { return; }
                    continue;
                }
                _ = tick.tick() => {
                    // The library changed (an import, a scan, an edit): pages
                    // showing it can refresh.
                    let now = server.lib.generation();
                    if now != generation {
                        generation = now;
                        if tx.send(send("library", json!({"generation": now, "covers": crate::library::coverqueue::version(&server.lib)}))).await.is_err() { return; }
                    }
                    // Progress of a scan or the artwork job.
                    let busy = server.scan.running.load(std::sync::atomic::Ordering::Relaxed) || crate::artfetch::status().running;
                    if (busy || was_busy) && tx.send(send("activity", activity(server.clone()))).await.is_err() { return; }
                    was_busy = busy;
                    continue;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            while let Ok(event) = bus.try_recv() {
                if event.cmd.first().is_some_and(|c| c == "assistant") {
                    let note = event.cmd.get(1).is_some_and(|c| c == "note");
                    if (!note || event.player == q.player)
                        && tx.send(send("assistant", json!({"session": if note { Value::Null } else { json!(event.cmd.get(1)) }, "note": note}))).await.is_err() { return; }
                    continue;
                }
                if event.cmd.first().is_some_and(|c| c == "tours") {
                    let list = event.player.is_none();
                    if (list || event.player == q.player) && tx.send(send("tours", json!({"list": list}))).await.is_err() { return; }
                    continue;
                }
                plugins_changed |= event.cmd.first().is_some_and(|c| c == "plugins");
            }
            if plugins_changed && tx.send(send("plugins", json!({}))).await.is_err() {
                return;
            }
            if let Some(p) = q.player.clone()
                && let Some(v) = status(p).await
                && tx.send(send("status", v)).await.is_err()
            {
                return;
            }
            if let Some(v) = players().await
                && tx.send(send("players", v)).await.is_err()
            {
                return;
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (Ok::<_, std::convert::Infallible>(e), rx)) });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(20))).into_response()
}

async fn jsonrpc(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("bad json: {e}")).into_response(),
    };
    let caller = identify_http(&server, addr, &headers, access::Via::JsonRpc).await;
    let started = std::time::Instant::now();
    let what = req.get("params").and_then(|p| p.get(1)).and_then(|c| c.as_array())
        .map(|a| a.iter().take(3).map(value_to_arg).collect::<Vec<_>>().join(" ")).unwrap_or_default();
    let resp = handle_rpc(&server, &caller, req).await;
    // Anything slow enough to notice, for finding what holds pages up.
    let took = started.elapsed();
    if took > std::time::Duration::from_millis(50) {
        tracing::debug!(target: "trill::slow", "{} ms: {what}", took.as_millis());
    }
    axum::Json(resp).into_response()
}

pub async fn handle_rpc(server: &Arc<Server>, caller: &access::Caller, mut req: Value) -> Value {
    let params = req.get("params").cloned().unwrap_or(json!([]));
    let player = params.get(0).and_then(|p| p.as_str()).map(|s| s.to_string());
    let cmd: Vec<String> = params
        .get(1)
        .and_then(|c| c.as_array())
        .map(|a| a.iter().map(value_to_arg).collect())
        .unwrap_or_default();
    // A search takes a few tens of milliseconds of database work: let the
    // runtime move other tasks (player connections, audio streams) to
    // another thread meanwhile, instead of waiting behind it.
    let searching = cmd.iter().any(|c| c.starts_with("search:") || c.starts_with("term:"));
    let result = if searching && tokio::runtime::Handle::current().runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
        tokio::task::block_in_place(|| crate::shutdown::block_on(&tokio::runtime::Handle::current(), commands::execute(server, caller, player.as_deref(), &cmd)))
            .unwrap_or_else(|| Err("Trill is shutting down".into()))
    } else {
        commands::execute(server, caller, player.as_deref(), &cmd).await
    };
    match result {
        Ok(r) => {
            req["result"] = r;
        }
        Err(e) => {
            req["result"] = json!({});
            req["error"] = json!(e);
        }
    }
    req
}

pub fn value_to_arg(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

// ------------------------------------------------------------------ streaming

#[derive(Deserialize)]
struct StreamQ {
    player: String,
    seq: u32,
    /// Wrap raw PCM in a WAV header (for Cast devices).
    wav: Option<u8>,
    input: Option<String>,
    native: Option<String>,
    offset: Option<u64>,
}

async fn stream(State(server): S, ConnectInfo(peer): ConnectInfo<SocketAddr>, Query(q): Query<StreamQ>) -> Response {
    let player = q.player.to_ascii_lowercase();
    let seq = q.seq;
    let framed = q.native.is_some();
    let offset = q.offset.unwrap_or(0);
    let token = q.native;
    let (plan, cast_peer) = server.call(move |c| {
        let cast_peer = c.is_cast(&player) && c.players[&player].conn.as_ref()
            .is_some_and(|conn| conn.ip.to_canonical() == peer.ip().to_canonical());
        let plan = match token {
            Some(token) => c.native_media(&player, seq, &token),
            None => c.plan_for(&player, seq),
        };
        (plan, cast_peer)
    }).await;
    let Some(plan) = plan else {
        return (StatusCode::NOT_FOUND, "no such stream").into_response();
    };
    if let crate::stream::Plan::Live { input, .. } = &plan
        && !input.upgrade().is_some_and(|s| q.input.as_ref() == Some(&s.token))
    {
        return (StatusCode::NOT_FOUND, "no such stream").into_response();
    }
    if let crate::stream::Plan::Mixed { token: Some(token), .. } = &plan && q.input.as_ref() != Some(token) {
        return (StatusCode::NOT_FOUND, "no such stream").into_response();
    }
    tracing::debug!("serving stream {} seq {}: {:?}", q.player, q.seq, plan);
    crate::stream::respond(plan, framed, offset, q.wav == Some(1), cast_peer).await
}

// ------------------------------------------------------------------ artwork

/// Artwork is sent with a fingerprint (ETag) and "check before reuse", so a
/// changed cover shows straight away everywhere, while an unchanged one costs
/// only a tiny "not modified" reply.
/// How long a browser may keep an image without asking again.
/// What changes from moment to moment (the current song's cover) is always
/// checked.
const NO_CACHE: &str = "no-cache";
/// A library cover changes only when someone replaces it (the page that
/// did adds `?v=`): kept an hour, then shown at once while it is checked.
const COVER_CACHE: &str = "max-age=3600, stale-while-revalidate=2592000";
/// Another site's picture, by its own address: it doesn't change.
const REMOTE_CACHE: &str = "max-age=604800, stale-while-revalidate=2592000";

fn image_response(headers: &HeaderMap, bytes: Vec<u8>, mime: &'static str, cache: &'static str) -> Response {
    tagged_response(headers, bytes.into(), mime, cache)
}

/// A body with a tag, so a browser that has it already is told so instead.
pub(crate) fn tagged_response(headers: &HeaderMap, bytes: axum::body::Bytes, mime: &'static str, cache: &'static str) -> Response {
    use sha2::{Digest, Sha256};
    let tag = format!("\"{}\"", Sha256::digest(&bytes).iter().take(8).map(|b| format!("{b:02x}")).collect::<String>());
    let fresh = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).map(|v| v.split(',').any(|t| t.trim() == tag)).unwrap_or(false);
    if fresh {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, tag), (header::CACHE_CONTROL, cache.to_string())]).into_response();
    }
    ([(header::CONTENT_TYPE, mime.to_string()), (header::CACHE_CONTROL, cache.to_string()), (header::ETAG, tag)], bytes).into_response()
}

async fn artwork(State(server): S, headers: HeaderMap, Path((id, file)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    let track: Option<u32> = if id == "current" {
        let player = q.get("player").cloned().unwrap_or_default().to_ascii_lowercase();
        server
            .call(move |c| {
                let m = c.master_of(&player);
                let p = c.players.get(&m)?;
                let idx = p.cur.as_ref().map(|x| x.pos).unwrap_or(p.index);
                match p.queue.get(idx)? {
                    crate::queue::Item::Track(t) => Some(*t),
                    _ => None,
                }
            })
            .await
    } else {
        id.parse().ok()
    };
    let spec = crate::library::artwork::parse_spec(&file);
    let Some(track) = track else {
        // Radio, podcasts: the programme's, station's or episode's own image.
        if id == "current"
            && let Some(player) = q.get("player")
            && let Some(bytes) = crate::board::current_cover(&server, &player.to_ascii_lowercase()).await
            && let Some(img) = tokio::task::spawn_blocking(move || crate::board::resized(&bytes, spec.w, spec.h)).await.ok().flatten()
        {
            return image_response(&headers, img, "image/jpeg", NO_CACHE);
        }
        return placeholder();
    };
    let lib = server.lib.clone();
    let cache = server.cfg.artwork_cache();
    // The current song's cover changes with the song; a numbered one doesn't.
    let policy = if id == "current" { NO_CACHE } else { COVER_CACHE };
    // Already resized: read straight from disk, without queueing behind
    // covers that are being resized.
    let found = {
        let (lib, cache) = (lib.clone(), cache.clone());
        tokio::task::spawn_blocking(move || crate::library::artwork::cached(&lib, track, spec, &cache)).await.ok().flatten()
    };
    if let Some((bytes, mime)) = found {
        return image_response(&headers, bytes, mime, policy);
    }
    // Resizing decodes the full-size image; bound how many run at once.
    static RESIZE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _permit = RESIZE.acquire().await;
    let res = tokio::task::spawn_blocking(move || {
        let r = crate::library::artwork::get(&lib, track, spec, &cache);
        crate::mem::trim();
        r
    })
    .await
    .ok()
    .flatten();
    match res {
        Some((bytes, mime)) => image_response(&headers, bytes, mime, policy),
        None => placeholder(),
    }
}

/// Internet artwork for Squeezebox controllers, as Lyrion serves it:
/// `/imageproxy/<url-escaped address>/image_300x300_m.png`.
async fn imageproxy(headers: HeaderMap, Path(rest): Path<String>) -> Response {
    let Some((url, file)) = rest.rsplit_once('/') else { return placeholder() };
    let url = percent_encoding::percent_decode_str(url).decode_utf8_lossy().to_string();
    let spec = crate::library::artwork::parse_spec(file);
    let Some(bytes) = crate::board::remote_image(&url).await else { return placeholder() };
    match tokio::task::spawn_blocking(move || crate::board::resized(&bytes, spec.w, spec.h)).await.ok().flatten() {
        Some(img) => image_response(&headers, img, "image/jpeg", REMOTE_CACHE),
        None => placeholder(),
    }
}

/// A little display following a player: a line per change, and every 5 s.
async fn board_events(State(server): S, Path(player): Path<String>) -> Response {
    board_stream(server, player.to_ascii_lowercase(), None)
}

/// Streams a player's state to a board. A Songboard known by its ID follows
/// whichever player Trill has it set to, switching within a beat of a change.
pub(crate) fn board_stream(server: Arc<Server>, mut player: String, songboard: Option<String>) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(4);
    let mut bus = server.events.subscribe();
    tokio::spawn(async move {
        let mut beat = tokio::time::interval(std::time::Duration::from_secs(5));
        let mut last = String::new();
        loop {
            tokio::select! {
                _ = beat.tick() => {
                    if let Some(id) = &songboard {
                        match songboards::player_for(&server, id) {
                            Some(now) => player = now,
                            None => return,
                        }
                    }
                }
                ev = bus.recv() => match ev {
                    Ok(e) if e.player.as_deref().map(|p| p == player).unwrap_or(true) => {
                        // Let a burst of changes settle; skip repeats between beats.
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        while bus.try_recv().is_ok() {}
                        let line = crate::board::event_line(&server, &player).await;
                        if line == last {
                            continue;
                        }
                        last = line.clone();
                        if tx.send(line.into()).await.is_err() { return; }
                        continue;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                },
            }
            let line = crate::board::event_line(&server, &player).await;
            last = line.clone();
            if tx.send(line.into()).await.is_err() {
                return;
            }
        }
    });
    let body = axum::body::Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, std::io::Error>(b), rx)) }));
    Response::builder().header(header::CONTENT_TYPE, "text/plain; charset=utf-8").header(header::CACHE_CONTROL, "no-store").body(body).unwrap()
}

async fn board_lyrics(State(server): S, Path(player): Path<String>) -> Response {
    match crate::board::lyrics_tsv(&server, &player.to_ascii_lowercase()).await {
        Some(t) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], t).into_response(),
        None => (StatusCode::NOT_FOUND, "no synced lyrics").into_response(),
    }
}

#[derive(Deserialize)]
struct BoardCover {
    size: Option<u32>,
    dim: Option<u32>,
}

async fn board_cover(State(server): S, Path(player): Path<String>, Query(q): Query<BoardCover>) -> Response {
    let (size, dim) = (q.size.unwrap_or(32).clamp(1, 64), q.dim.unwrap_or(100).min(100));
    let Some(bytes) = crate::board::current_cover(&server, &player.to_ascii_lowercase()).await else {
        return (StatusCode::NOT_FOUND, "no cover").into_response();
    };
    match tokio::task::spawn_blocking(move || crate::board::raw_rgb(&bytes, size, dim)).await.ok().flatten() {
        Some(raw) => ([(header::CONTENT_TYPE, "application/octet-stream")], raw).into_response(),
        None => (StatusCode::BAD_GATEWAY, "unreadable cover").into_response(),
    }
}

fn placeholder() -> Response {
    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100" fill="#212523"/><g opacity=".48"><circle cx="50" cy="50" r="30" fill="none" stroke="#C9CDCB" stroke-width="4"/><circle cx="50" cy="50" r="6" fill="#C9CDCB"/></g></svg>"##;
    // Not cached: an album that gets its first cover should show it at once.
    ([(header::CONTENT_TYPE, "image/svg+xml"), (header::CACHE_CONTROL, "no-cache")], SVG).into_response()
}

// ------------------------------------------------------------------ admin API

/// Require a signed-in admin after the household has been set up.
pub(crate) async fn check_admin(server: &Arc<Server>, addr: SocketAddr, headers: &HeaderMap) -> Result<access::Caller, Response> {
    let caller = identify_http(server, addr, headers, access::Via::Web).await;
    if caller.admin {
        return Ok(caller);
    }
    let msg = if crate::users::list(&server.lib.db).is_empty() { "This device can't change household settings" } else { "Only an admin can do that: switch to an admin from the player menu" };
    Err((StatusCode::FORBIDDEN, axum::Json(json!({"error": msg}))).into_response())
}

async fn api_edit_internet_radio(
    State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    axum::Json(edit): axum::Json<crate::radio::Edit>,
) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await {
        return response;
    }
    match crate::radio::edit(&server.lib.db, edit) {
        Ok(catalogue) => {
            server.call(|core| core.stop_disabled_stations()).await;
            axum::Json(json!({"enabled": catalogue.enabled})).into_response()
        }
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": error}))).into_response(),
    }
}

async fn api_internet_radio(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(response) = check_admin(&server, addr, &headers).await {
        return response;
    }
    axum::Json(crate::radio::catalogue(&server.lib.db)).into_response()
}

/// The configuration for Settings, with secrets replaced by whether they're set.
fn shown_config(cfg: &crate::config::Config) -> Value {
    let mut v = serde_json::to_value(cfg).unwrap_or(Value::Null);
    let hide = |v: &mut Value, section: &str, key: &str| {
        if let Some(field) = v.get_mut(section).and_then(|s| s.get_mut(key)) {
            let set = field.as_str().is_some_and(|s| !s.is_empty());
            *field = if set { json!("(set)") } else { Value::Null };
        }
    };
    hide(&mut v, "remote", "token");
    v
}

async fn api_state(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let me = match check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    let players = server
        .call(|c| {
            c.players
                .values()
                .map(|p| {
                    json!({
                        "id": p.id, "name": p.name, "model": p.model_name, "connected": p.conn.is_some(),
                        "ip": p.conn.as_ref().map(|c| c.ip.to_canonical().to_string()),
                        "profile": p.prefs.profile, "denied": p.denied,
                        "listened_today_min": p.prefs.listened.1 / 60,
                    })
                })
                .collect::<Vec<_>>()
        })
        .await;
    let genres: Vec<String> = server.lib.genres(None, None, 0, usize::MAX).1.into_iter().map(|g| g.1).collect();
    let callers: Vec<access::Seen> = server.callers.lock().iter().take(30).cloned().collect();
    let now = chrono::Utc::now().timestamp();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let st = server.state.lock();
    let prefs: serde_json::Map<String, Value> = st
        .players
        .iter()
        .map(|(k, v)| {
            let active = v.stop_at.is_some() && v.resume_at.map(|r| r > now).unwrap_or(true);
            (
                k.clone(),
                json!({"name": v.name.as_ref().or(v.last_name.as_ref()), "modelname": v.last_model, "last_seen": v.last_seen,
                       "listened_today_min": if v.listened.0 == today { v.listened.1 / 60 } else { 0 },
                       "profile": v.profile, "sync_delay_ms": v.sync_delay_ms, "replay_gain": v.replay_gain, "dstm": v.dstm, "crossfade_secs": v.crossfade_secs,
                       "soften": v.soften, "even_out": v.even_out, "balance": v.balance, "sound_all": v.sound_all, "keep_queue": v.keep_queue, "announce_volume": v.announce_volume.unwrap_or(0),
                       "casting": v.casting.unwrap_or(false), "baby_mode": v.baby_mode, "network_mode": v.network_mode, "network_buffer_secs": v.network_buffer_secs,
                       "assumed_user": v.assumed_user, "stop_at": if active { v.stop_at } else { None }, "resume_at": if active { v.resume_at } else { None },
                       "locked": v.profile.as_ref().and_then(|p| st.profiles.get(p)).map(|p| p.lock_settings).unwrap_or(false)}),
            )
        })
        .collect();
    let response = axum::Json(json!({
        "server": {"name": server.cfg.name, "version": env!("CARGO_PKG_VERSION"), "music_dirs": server.cfg.library.music_dirs, "audiobook_dirs": server.cfg.library.audiobook_dirs},
        "players": players,
        "prefs": prefs,
        "profiles": st.profiles,
        "security": st.security,
        "scrobbling": crate::scrobble::settings(&server.lib.db, None).ok(),
        "config": shown_config(&server.cfg),
        "config_file": server.cfg.source,
        "config_warnings": server.cfg.warnings,
        "lyrics_cache_dir": server.cfg.lyrics_cache(),
        "artwork_cache_dir": server.cfg.artwork_cache(),
        "genres": genres,
        "people": crate::users::list(&server.lib.db),
        "me": {"ip": me.ip.map(|i| i.to_string()), "mac": me.mac, "admin": me.admin, "user": me.user,
               "restricted_to": me.restriction.as_ref().map(|r| r.profile.clone()),
               "players": me.restriction.as_ref().map(|r| r.players.clone())},
        "callers": callers,
    }));
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

#[derive(Deserialize)]
struct ProfileEdit {
    #[serde(flatten)]
    profile: Profile,
    rename_to: Option<String>,
    #[serde(default)]
    create_only: bool,
}

async fn api_put_profile(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(name): Path<String>, axum::Json(edit): axum::Json<ProfileEdit>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    let ProfileEdit { profile: mut p, rename_to, create_only } = edit;
    if p.maximum_book_age.is_some_and(|age| age > 18) {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Choose a maximum audiobook age from 0 to 18"}))).into_response();
    }
    p.controllers = p.controllers.iter().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
    let result = server.call(move |c| {
        let new_name = rename_to.as_deref().unwrap_or(&name).trim();
        if new_name.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "Enter a name for the rule set."));
        }
        let renaming = rename_to.is_some() && new_name != name;
        {
            let mut state = c.server.state.lock();
            if renaming && !state.profiles.contains_key(&name) {
                return Err((StatusCode::NOT_FOUND, "That rule set no longer exists."));
            }
            if (renaming || create_only) && state.profiles.contains_key(new_name) {
                return Err((StatusCode::CONFLICT, "A rule set with that name already exists."));
            }
            if renaming {
                let mut updated = state.clone();
                updated.profiles.remove(&name);
                updated.profiles.insert(new_name.to_owned(), p);
                for prefs in updated.players.values_mut() {
                    if prefs.profile.as_deref() == Some(&name) {
                        prefs.profile = Some(new_name.to_owned());
                    }
                }
                if let Err(e) = updated.save_with_profile_rename(&c.server.lib.db, Some((&name, new_name))) {
                    tracing::error!("renaming rule set: {e}");
                    return Err((StatusCode::INTERNAL_SERVER_ERROR, "Could not rename the rule set."));
                }
                *state = updated;
            } else {
                state.profiles.insert(name, p);
                c.server.mark_dirty();
            }
        }
        c.server.invalidate_views();
        for id in c.players.keys().cloned().collect::<Vec<_>>() {
            c.reload_prefs(&id);
        }
        Ok(())
    }).await;
    if let Err((status, message)) = result {
        return (status, axum::Json(json!({"error": message}))).into_response();
    }
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_delete_profile(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    {
        let mut st = server.state.lock();
        st.profiles.remove(&name);
        for p in st.players.values_mut() {
            if p.profile.as_deref() == Some(&name) {
                p.profile = None;
            }
        }
    }
    server.mark_dirty();
    server.invalidate_views();
    reapply_all(&server).await;
    axum::Json(json!({"ok": true})).into_response()
}

async fn reapply_all(server: &Arc<Server>) {
    server
        .call(|c| {
            let ids: Vec<String> = c.players.keys().cloned().collect();
            for id in ids {
                c.reload_prefs(&id);
            }
        })
        .await;
}

async fn scrobble_policy(
    State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(policy): axum::Json<crate::scrobble::Policy>,
) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await { return r; }
    match crate::scrobble::configure(&server.lib.db, policy) {
        Ok(()) => axum::Json(json!({"ok":true,"scrobbling":crate::scrobble::settings(&server.lib.db, None).ok()})).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error":error}))).into_response(),
    }
}

async fn scrobble_edit(State(server): S, headers: HeaderMap, axum::Json(edit): axum::Json<crate::scrobble::Edit>) -> Response {
    let Some(user) = session_token(&headers).and_then(|token| crate::users::session_user(&server.lib.db, &token)) else {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error":"Sign in to Trill"}))).into_response();
    };
    let (status, body) = match crate::scrobble::edit(&server.lib.db, user.id, edit).await {
        Ok(data) => (StatusCode::OK, data),
        Err(error) => (StatusCode::BAD_REQUEST, json!({"error":error})),
    };
    (status, [(header::CACHE_CONTROL, "no-store")], axum::Json(body)).into_response()
}

/// The signed-in person's own preferences (Settings → Preferences).
async fn api_my_prefs(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let Some(user) = caller.user else {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": "Choose who's listening to see your preferences"}))).into_response();
    };
    let prefs = crate::prefs::get(&server.lib.db, user.id);
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(json!({"user": user.name, "role": user.role, "prefs": prefs,
        "scrobbling": crate::scrobble::settings(&server.lib.db, Some(user.id)).ok()}))).into_response()
}

/// Change some of them: `{"field": value, ...}`, `null` to go back to the default.
async fn api_put_my_prefs(
    State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::Json(patch): axum::Json<Value>,
) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let Some(user) = caller.user else {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": "Choose who's listening to change your preferences"}))).into_response();
    };
    match crate::prefs::update(&server.lib.db, user.id, &patch) {
        Ok(prefs) => axum::Json(json!({"ok": true, "prefs": prefs})).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(json!({"error": error}))).into_response(),
    }
}

async fn api_remembered_players(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let connected = server.call(|c| c.connected_ids()).await;
    let st = server.state.lock();
    let linked: std::collections::HashSet<_> = st.players.values().filter_map(|p| p.cast_device.as_ref()).collect();
    let players: Vec<Value> = st.players.iter().filter(|(id, prefs)| {
        !linked.contains(id) && caller.may_control(id) && !connected.contains(id) && !st.security.blocked_players.contains(id)
            && (prefs.last_model.is_some() || !id.starts_with("02:eb:"))
    }).map(|(id, prefs)| json!({
        "playerid": id,
        "name": prefs.name.as_ref().or(prefs.last_name.as_ref()).unwrap_or(id),
        "modelname": prefs.last_model,
        "model": prefs.last_model_key,
        "casting": prefs.casting.unwrap_or(false),
        "connected": 0,
        "last_seen": prefs.last_seen,
        "customised": st.customised(id),
        "settings_locked": prefs.profile.as_ref().and_then(|name| st.profiles.get(name)).is_some_and(|profile| profile.lock_settings),
    })).collect();
    axum::Json(json!({"players": players})).into_response()
}

#[derive(Deserialize)]
struct PrefsPatch {
    name: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    profile: Option<Option<String>>,
    sync_delay_ms: Option<i32>,
    replay_gain: Option<u8>,
    dstm: Option<bool>,
    crossfade_secs: Option<u8>,
    soften: Option<u8>,
    even_out: Option<u8>,
    balance: Option<i8>,
    sound_all: Option<bool>,
    keep_queue: Option<bool>,
    /// 0: the player's own volume.
    announce_volume: Option<u8>,
    baby_mode: Option<bool>,
    casting: Option<bool>,
    network_mode: Option<u8>,
    network_buffer_secs: Option<u16>,
    /// Person this player is usually listened to by (0 = nobody).
    assumed_user: Option<i64>,
}

fn double_option<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

async fn api_player_diagnostics(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap,
    Path(id): Path<String>, Query(params): Query<HashMap<String, String>>) -> Response {
    let id = id.to_ascii_lowercase();
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let locked = server.profile_for_player(&id).is_some_and(|(_, profile)| profile.lock_settings);
    if !caller.may_control(&id) || !caller.admin && (caller.restriction.is_some() || locked) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let since = params.get("since").and_then(|v| v.parse().ok()).unwrap_or(0);
    axum::Json(server.call(move |c| c.diagnostics(&id, since)).await).into_response()
}

async fn api_get_player_prefs(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let id = id.to_ascii_lowercase();
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let locked = server.profile_for_player(&id).is_some_and(|(_, profile)| profile.lock_settings);
    if !caller.admin && (caller.restriction.is_some() || locked) {
        return (StatusCode::FORBIDDEN, axum::Json(json!({"error": "Only an admin can change this player's settings"}))).into_response();
    }
    let Some(p) = server.state.lock().players.get(&id).cloned() else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "Unknown player"}))).into_response();
    };
    axum::Json(json!({
        "name": p.name.or(p.last_name), "modelname": p.last_model, "last_seen": p.last_seen, "sync_delay_ms": p.sync_delay_ms, "replay_gain": p.replay_gain, "dstm": p.dstm, "crossfade_secs": p.crossfade_secs,
        "soften": p.soften, "even_out": p.even_out, "balance": p.balance, "sound_all": p.sound_all, "keep_queue": p.keep_queue, "announce_volume": p.announce_volume.unwrap_or(0),
        "casting": p.casting.unwrap_or(false), "baby_mode": p.baby_mode, "network_mode": p.network_mode, "network_buffer_secs": p.network_buffer_secs,
    })).into_response()
}

async fn api_player_prefs(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>, axum::Json(p): axum::Json<PrefsPatch>) -> Response {
    let id = id.to_ascii_lowercase();
    let locked = server.profile_for_player(&id).map(|(_, pr)| pr.lock_settings).unwrap_or(false);
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    // Rule assignment and locked players need an admin; children can't change any room settings.
    if (p.casting.is_some() || p.profile.is_some() || p.assumed_user.is_some() || locked || caller.restriction.is_some())
        && let Err(r) = check_admin(&server, addr, &headers).await
    {
        return r;
    }
    {
        let mut st = server.state.lock();
        if let Some(enable) = p.casting {
            let Some(current) = st.players.get(&id) else {
                return (StatusCode::NOT_FOUND, axum::Json(json!({"error":"Unknown player"}))).into_response();
            };
            if enable && current.casting != Some(true) && st.players.values().filter(|p| p.casting == Some(true)).count() >= crate::casting::MAX_INPUTS {
                return (StatusCode::BAD_REQUEST, axum::Json(json!({"error":"Up to 32 players can receive casts"}))).into_response();
            }
        }
        let e = st.players.entry(id.clone()).or_default();
        if let Some(name) = p.name {
            let name = name.trim();
            if name.is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
                return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Enter a player name of up to 80 bytes."}))).into_response();
            }
            e.name = Some(name.into());
        }
        if let Some(pr) = p.profile {
            e.profile = pr.filter(|s| !s.is_empty());
        }
        if let Some(v) = p.sync_delay_ms {
            e.sync_delay_ms = v.clamp(-2000, 2000);
        }
        if let Some(v) = p.replay_gain {
            e.replay_gain = v.min(3);
        }
        if let Some(v) = p.dstm {
            e.dstm = v;
        }
        if let Some(v) = p.crossfade_secs {
            e.crossfade_secs = v.min(15);
        }
        if let Some(u) = p.assumed_user {
            e.assumed_user = (u > 0).then_some(u);
            e.listener = e.assumed_user;
        }
        if let Some(v) = p.soften {
            e.soften = v.min(3);
        }
        if let Some(v) = p.even_out {
            e.even_out = v.min(2);
        }
        if let Some(v) = p.balance {
            e.balance = v.clamp(-100, 100);
        }
        if let Some(v) = p.sound_all {
            e.sound_all = v;
        }
        if let Some(v) = p.keep_queue {
            e.keep_queue = v;
        }
        if let Some(v) = p.announce_volume {
            e.announce_volume = (v > 0).then_some(v.min(100));
        }
        if p.casting.is_some() {
            e.casting = p.casting;
        }
        if let Some(v) = p.baby_mode {
            e.baby_mode = v;
        }
        if let Some(v) = p.network_mode {
            e.network_mode = v.min(2);
        }
        if let Some(v) = p.network_buffer_secs {
            e.network_buffer_secs = v.clamp(3, 300);
        }
    }
    server.mark_dirty();
    let id2 = id.clone();
    server.call(move |c| c.reload_prefs(&id2)).await;
    // Sound changes apply at once: restart what's playing from where it is.
    if p.soften.is_some() || p.even_out.is_some() || p.balance.is_some() || p.sound_all.is_some() {
        let caller = access::Caller::default();
        if let Ok(st) = crate::commands::execute(&server, &caller, Some(&id), &["status".into(), "-".into(), "1".into()]).await
            && st["mode"] == "play"
            && let Some(t) = st["time"].as_f64()
        {
            let _ = crate::commands::execute(&server, &caller, Some(&id), &["time".into(), format!("{t:.2}")]).await;
        }
    }
    axum::Json(json!({"ok": true})).into_response()
}

#[derive(Deserialize)]
struct TimerReq {
    /// Stop in this many minutes (or seconds)...
    minutes: Option<u32>,
    seconds: Option<u32>,
    /// ...or at this local time ("HH:MM", today or tomorrow).
    at: Option<String>,
    /// Keep the player off until this local time ("HH:MM"); default 06:00 next morning.
    until: Option<String>,
    /// Remove the timer.
    #[serde(default)]
    clear: bool,
}

fn next_local(hm: &str, after: i64) -> Option<i64> {
    use chrono::{Local, NaiveTime, TimeZone};
    let t = NaiveTime::parse_from_str(hm.trim(), "%H:%M").ok()?;
    let base = Local.timestamp_opt(after, 0).single()?;
    let mut d = base.date_naive();
    loop {
        let cand = Local.from_local_datetime(&d.and_time(t)).earliest()?.timestamp();
        if cand > after {
            return Some(cand);
        }
        d = d.succ_opt()?;
    }
}

async fn api_player_timer(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>, axum::Json(r): axum::Json<TimerReq>) -> Response {
    if let Err(resp) = check_admin(&server, addr, &headers).await {
        return resp;
    }
    let id = id.to_ascii_lowercase();
    let now = chrono::Utc::now().timestamp();
    let (stop_at, resume_at) = if r.clear {
        (None, None)
    } else {
        let stop = match (r.minutes.map(|m| m as i64 * 60).or(r.seconds.map(|s| s as i64)), r.at.as_deref()) {
            (Some(secs), _) => now + secs,
            (None, Some(at)) => match next_local(at, now) {
                Some(t) => t,
                None => return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Use HH:MM for the stop time"}))).into_response(),
            },
            _ => return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Give minutes or a stop time"}))).into_response(),
        };
        let resume = match r.until.as_deref() {
            Some(u) => match next_local(u, stop) {
                Some(t) => t,
                None => return (StatusCode::BAD_REQUEST, axum::Json(json!({"error": "Use HH:MM for the time it may play again"}))).into_response(),
            },
            None => crate::parental::next_morning(stop),
        };
        (Some(stop), Some(resume))
    };
    {
        let mut st = server.state.lock();
        let e = st.players.entry(id.clone()).or_default();
        e.stop_at = stop_at;
        e.resume_at = resume_at;
    }
    server.mark_dirty();
    let id2 = id.clone();
    server.call(move |c| c.reload_prefs(&id2)).await;
    axum::Json(json!({"ok": true, "stop_at": stop_at, "resume_at": resume_at})).into_response()
}


async fn api_intake(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_admin(&server, addr, &headers).await { return resp; }
    axum::Json(server.intake.status(server.cfg.library.intake)).into_response()
}

async fn api_intake_decide(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Path(id): Path<String>, axum::Json(decision): axum::Json<crate::intake::Decision>) -> Response {
    if let Err(resp) = check_admin(&server, addr, &headers).await { return resp; }
    match tokio::task::spawn_blocking(move || crate::intake::decide(&server, &id, decision)).await {
        Ok(Ok(())) => axum::Json(json!({"ok": true})).into_response(),
        Ok(Err(e)) => (StatusCode::CONFLICT, axum::Json(json!({"error": e}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"error": e.to_string()}))).into_response(),
    }
}

async fn api_scan(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    use std::sync::atomic::Ordering::Relaxed;
    let c = server.lib.counts(crate::library::Kind::Music);
    let db_kib = std::fs::metadata(server.cfg.data_dir.join("trill.db")).map(|m| m.len() / 1024).unwrap_or(0);
    axum::Json(json!({
        "running": server.scan.running.load(Relaxed),
        "phase": server.scan.phase.lock().clone(),
        "found": server.scan.found.load(Relaxed),
        "read": server.scan.read.load(Relaxed),
        "to_read": server.scan.to_read.load(Relaxed),
        "tracks": c.tracks,
        "albums": c.albums,
        "artists": c.artists,
        "audiobooks": c.books,
        "db_kib": db_kib,
        "rss_kib": rss_kib(),
        "streamer": crate::streamer::link::status_json(),
    }))
    .into_response()
}

async fn api_rescan(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Err(r) = check_admin(&server, addr, &headers).await {
        return r;
    }
    server.rescan(q.get("full").map(|v| v == "1").unwrap_or(false));
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_stats(State(server): S) -> Response {
    let lib = server.lib.clone();
    let top = lib.top_played(50);
    let ids: Vec<u32> = top.iter().map(|t| t.0).collect();
    let infos: HashMap<u32, crate::library::TrackInfo> = lib.tracks_info(&ids).into_iter().map(|t| (t.id, t)).collect();
    let items: Vec<Value> = top
        .iter()
        .filter_map(|(id, plays, last)| {
            let t = infos.get(id)?;
            let mut f = crate::fields::track(t, "alc", lib.stats_for(&t.path));
            f.insert("plays".into(), json!(plays));
            f.insert("last_played".into(), json!(last));
            Some(Value::Object(f))
        })
        .collect();
    axum::Json(json!({"top": items})).into_response()
}

#[derive(Deserialize)]
struct RateReq {
    track_id: u32,
    rating: u8,
}

async fn api_rate(State(server): S, axum::Json(r): axum::Json<RateReq>) -> Response {
    let Some(path) = server.lib.track_path(r.track_id) else { return StatusCode::NOT_FOUND.into_response() };
    server.lib.set_rating(&path, r.rating);
    axum::Json(json!({"ok": true})).into_response()
}

async fn api_sync(State(server): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    let caller = identify_http(&server, addr, &headers, access::Via::Web).await;
    let mut report = server.call(|c| c.sync_report()).await;
    if let Some(rule) = caller.restriction
        && let Some(groups) = report["groups"].as_array_mut()
    {
        groups.retain(|group| group["members"].as_array().is_some_and(|members| {
            members.iter().all(|member| member["id"].as_str().is_some_and(|id| rule.players.iter().any(|player| player == id)))
        }));
    }
    axum::Json(report).into_response()
}

pub fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

pub async fn run(server: Arc<Server>) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind((server.cfg.network.bind, server.cfg.network.http_port)).await?;
    tracing::info!("http listening on http://{}", listener.local_addr()?);
    let app = router(server.clone());
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(512);
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("http accept: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = sock.set_nodelay(true);
        if !server.ip_allowed(peer.ip()) && !server.cfg.network.trusted_proxy(peer.ip()) { continue; }
        let Ok(slot) = SLOTS.try_acquire() else { continue };
        let svc = app.clone().layer(axum::Extension(ConnectInfo(peer)));
        tokio::spawn(async move {
            let _slot = slot;
            // Title-Case header names ("Content-Length"), as LMS sends:
            // Orange Squeeze's hand-written HTTP client needs them.
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(std::time::Duration::from_secs(30))
                .title_case_headers(true)
                .keep_alive(true)
                .serve_connection(hyper_util::rt::TokioIo::new(sock), hyper_util::service::TowerToHyperService::new(svc))
                .with_upgrades();
            if let Err(e) = conn.await {
                tracing::trace!("http connection {peer}: {e}");
            }
        });
    }
}


#[test]
fn login_limit_reserves_parallel_attempts() {
    let mut limiter = LoginAttempts::default();
    let now = std::time::Instant::now();
    for _ in 0..10 { assert!(limiter.allow(1, now)); }
    assert!(!limiter.allow(1, now));
    assert!(limiter.allow(2, now));
    assert!(limiter.allow(1, now + std::time::Duration::from_secs(300)));
}
