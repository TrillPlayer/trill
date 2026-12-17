use super::*;
use axum::{
    Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use tokio::net::TcpListener;

struct Endpoint {
    target: Target,
    sender: Mutex<Option<IpAddr>>,
    volume: AtomicU32,
    title: watch::Sender<String>,
}
impl Endpoint {
    fn update(&self, ip: IpAddr, msg: Value) {
        if *self.sender.lock() != Some(ip) {
            return;
        }
        if msg["command"] == "volume_set"
            && let Some(n) = msg["level"].as_u64()
        {
            self.volume.store(n.min(100) as u32, Relaxed);
        }
        let data = msg.get("data").unwrap_or(&msg);
        if let Some(title) = data["title"].as_str() {
            self.title.send_replace(label(Some(title), data["artist"].as_str()));
        }
    }
    async fn audio(&self, mut ws: WebSocket) -> Result<()> {
        let id = self.target.id.clone();
        let rate = self.target.server.call(move |c| c.input_rate(&id)).await;
        let mut resample = (rate != 48000).then(|| Resampler::new(48000, rate, 2)).transpose()?;
        let tx = self.target.input("AriaCast", rate, self.title.subscribe());
        ws.send(Message::Text(
            json!({"status":"READY","sample_rate":48000,"channels":2,"frame_size":3840}).to_string().into(),
        ))
        .await?;
        let mut out = Vec::new();
        let mut pending = bytes::BytesMut::new();
        loop {
            let frame = tokio::select! {
                _=tx.closed()=>break,
                frame=ws.recv()=>frame,
            };
            match frame {
                Some(Ok(Message::Binary(b))) if !b.is_empty() && b.len() % 4 == 0 => {
                    let volume = self.volume.load(Relaxed);
                    let bytes = if let Some(r) = &mut resample {
                        out.clear();
                        r.push(&floats(&b), &mut out, false)?;
                        pcm(&out, volume as f32 / 100.)
                    } else if volume == 100 {
                        b
                    } else {
                        pcm(&floats(&b), volume as f32 / 100.)
                    };
                    // A peer may fragment its PCM into arbitrarily small
                    // messages. Bound the number of chunks in the live ring.
                    pending.extend_from_slice(&bytes);
                    if pending.len() >= 1024 && tx.send(pending.split().freeze()).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => (),
                _ => break,
            }
        }
        Ok(())
    }
}

async fn socket(
    State(ep): State<Arc<Endpoint>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    path: axum::http::Uri,
    ws: WebSocketUpgrade,
) -> Response {
    let ip = addr.ip();
    if headers.contains_key("origin") || !local(ip) || !ep.target.server.ip_allowed(ip) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let audio = path.path() == "/audio";
    ws.max_message_size(65536).max_frame_size(65536).on_upgrade(move |mut socket| async move {
        if audio {
            {
                let mut owner = ep.sender.lock();
                if owner.is_some() {
                    return;
                }
                *owner = Some(ip);
                ep.title.send_replace(String::new());
                ep.volume.store(100, Relaxed);
            }
            if let Err(e) = ep.audio(socket).await {
                tracing::debug!("AriaCast audio: {e}");
            }
            *ep.sender.lock() = None;
        } else {
            while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(300), socket.recv()).await {
                if let Message::Text(s) = msg
                    && let Ok(data) = serde_json::from_str(&s)
                {
                    ep.update(ip, data);
                }
            }
        }
    })
}

async fn metadata(
    State(ep): State<Arc<Endpoint>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(msg): Json<Value>,
) -> StatusCode {
    if headers.contains_key("origin") || *ep.sender.lock() != Some(addr.ip()) {
        return StatusCode::FORBIDDEN;
    }
    ep.update(addr.ip(), msg);
    StatusCode::OK
}

pub(super) fn router(target: Target) -> Router {
    Router::new()
        .route("/audio", get(socket))
        .route("/control", get(socket))
        .route("/metadata", get(socket).post(metadata))
        .layer(DefaultBodyLimit::max(65536))
        .with_state(Arc::new(Endpoint {
            target,
            sender: Mutex::new(None),
            volume: AtomicU32::new(100),
            title: watch::channel(String::new()).0,
        }))
}

pub(super) async fn receive(target: Target, port: u16, mut stop: watch::Receiver<bool>) -> Result<()> {
    let cfg = &target.server.cfg.network;
    let listener = TcpListener::bind((cfg.bind, port)).await?;
    let ip = cfg.advertise.unwrap_or(cfg.bind);
    let hw = target.hw.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let props = [
        ("version", "1.0"),
        ("samplerate", "48000"),
        ("channels", "2"),
        ("platform", "Trill"),
        ("device_id", hw.as_str()),
    ];
    let addr = if ip.is_unspecified() { String::new() } else { ip.to_string() };
    let info =
        mdns_sd::ServiceInfo::new(ARIA, &target.name, &format!("trill-{hw}.local."), addr.as_str(), port, &props[..])?;
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let full = info.get_fullname().to_owned();
    daemon.register(if ip.is_unspecified() { info.enable_addr_auto() } else { info })?;
    tracing::info!("AriaCast {} listening on {port}", target.name);
    tokio::select! {
        _ = stop.changed() => {},
        r = async { axum::serve(listener, router(target).into_make_service_with_connect_info::<SocketAddr>()).await } => r?,
    }
    let _ = daemon.unregister(&full);
    let _ = daemon.shutdown();
    Ok(())
}

pub(super) async fn send(
    addr: SocketAddr,
    mut rx: mpsc::Receiver<Bytes>,
    play: Arc<output::Playback>,
    meta: Value,
    rate: u32,
) -> Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async_with_config,
        tungstenite::{Message as Frame, protocol::WebSocketConfig},
    };
    let connect = async {
        let config = WebSocketConfig::default().max_message_size(Some(65536)).max_frame_size(Some(65536));
        let (mut ws, _) = connect_async_with_config(format!("ws://{addr}/audio"), Some(config), true).await?;
        let hello = ws.next().await.ok_or("no AriaCast handshake")??;
        let reply: Value = serde_json::from_str(hello.to_text()?)?;
        if reply["status"] != "READY" || reply["sample_rate"] != 48000 || reply["channels"] != 2 {
            return Err("unsupported AriaCast format".into());
        }
        Ok::<_, crate::audio::source::Error>(ws)
    };
    let mut ws = tokio::time::timeout(Duration::from_secs(6), connect).await??;
    // No redirects or environment proxy for LAN playback.
    let _ = crate::http_client()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()?
        .post(format!("http://{addr}/metadata"))
        .header("content-type", "application/json")
        .body(json!({"data":meta}).to_string())
        .send()
        .await;
    let mut resample = (rate != 48000).then(|| Resampler::new(rate, 48000, 2)).transpose()?;
    let mut samples = Vec::new();
    let mut interval = tokio::time::interval(Duration::from_millis(20));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut done = false;
    loop {
        while samples.len() < 1920 && !done {
            let next = rx.recv().await;
            done = next.is_none();
            let data = floats(next.as_deref().unwrap_or_default());
            if let Some(r) = &mut resample {
                r.push(&data, &mut samples, done)?;
            } else {
                samples.extend(data);
            }
        }
        if samples.is_empty() {
            break;
        }
        tokio::select! {
            _=interval.tick()=>(),
            msg=ws.next()=>match msg {
                Some(Ok(Frame::Close(_)))|None=>return Err("AriaCast speaker disconnected".into()),
                Some(Err(e))=>return Err(e.into()),
                _=>continue,
            }
        }
        if play.paused.load(Relaxed) {
            continue;
        }
        let n = samples.len().min(1920);
        let data = pcm(&samples[..n], play.gain.load(Relaxed) as f32 / 65536.);
        tokio::time::timeout(Duration::from_secs(3), ws.send(Frame::Binary(data))).await??;
        samples.drain(..n);
        play.advance(n * 441 / 960);
    }
    ws.close(None).await?;
    Ok(())
}
