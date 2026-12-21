//! Signed-in audio sharing over Trill's existing HTTP connection. No LAN
//! advertisement, microphone, saved audio or new queue entries.
use super::{Server, Tee, local};
use crate::{core::Core, users};
use axum::{
    Json,
    extract::{
        ConnectInfo, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::Instant;

fn adult(server: &Server, token: &str) -> bool {
    users::session_user(&server.lib.db, token)
        .is_some_and(|u| matches!(u.role, users::Role::Admin | users::Role::Adult))
}

fn authorize(server: &Server, addr: SocketAddr, headers: &HeaderMap) -> Result<String, StatusCode> {
    if !local(addr.ip())
        || crate::remote::device_of(addr.ip()).is_some()
        || headers.contains_key("origin")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    users::token_from_cookies(headers.get("cookie").and_then(|v| v.to_str().ok()))
        .filter(|token| adult(server, token))
        .ok_or(StatusCode::UNAUTHORIZED)
}

#[derive(Deserialize)]
pub(crate) struct Sender {
    from: String,
}

#[derive(Serialize)]
struct Destination {
    id: String,
    name: String,
    group: String,
    rate: u32,
}

// Bind the user's choice to this exact set of players, including those
// currently off. Re-check after Android's consent prompt and at first audio.
fn destination(c: &Core, id: &str, from: &str) -> Option<Destination> {
    if from.is_empty()
        || !c.connected(id)
        || c.master_of(id) != id
        || c.casting(id)
        || !c.input_allowed(id, true)
    {
        return None;
    }
    let members = c.group(id);
    if members.iter().any(|m| m == from) {
        return None;
    }
    let name = members
        .iter()
        .map(|m| c.players[m].name.as_str())
        .collect::<Vec<_>>()
        .join(" + ");
    Some(Destination {
        id: id.to_string(),
        name,
        group: members.join(","),
        rate: c.input_rate(id),
    })
}

pub(crate) async fn targets(
    State(server): State<Arc<Server>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(sender): Query<Sender>,
) -> Result<Response, StatusCode> {
    authorize(&server, addr, &headers)?;
    let mut rooms = server
        .call(move |c| {
            c.connected_ids()
                .into_iter()
                .filter_map(|id| destination(c, &id, &sender.from))
                .collect::<Vec<_>>()
        })
        .await;
    rooms.sort_by_cached_key(|d| d.name.to_lowercase());
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"rooms": rooms})),
    )
        .into_response())
}

#[derive(Deserialize, Clone)]
pub(crate) struct Selection {
    from: String,
    id: String,
    group: String,
}

impl Selection {
    fn check(&self, c: &Core) -> Option<u32> {
        destination(c, &self.id, &self.from)
            .filter(|room| room.group == self.group)
            .map(|room| room.rate)
    }
}

pub(crate) async fn stream(
    State(server): State<Arc<Server>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(selection): Query<Selection>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let token = authorize(&server, addr, &headers)?;
    let (selection, rate) = server
        .call(move |c| {
            let rate = selection.check(c)?;
            Some((selection, rate))
        })
        .await
        .ok_or(StatusCode::CONFLICT)?;
    Ok(ws
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| receive(socket, server, token, selection, rate)))
}

async fn receive(
    mut ws: WebSocket,
    server: Arc<Server>,
    token: String,
    selection: Selection,
    rate: u32,
) {
    // Interleaved signed 16-bit stereo PCM, 20 ms per message. The server
    // selects the rate supported by the whole room, so no codec is needed.
    let size = rate as usize / 50 * 4;
    let ready = json!({"rate": rate, "bytes": size});
    if ws
        .send(Message::Text(ready.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    let tee = Tee::new();
    let mut active: Option<(String, u32)> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut last = Instant::now();
    let mut checked = last;
    let mut last_audio = last;
    let mut next_frame = last;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if last.elapsed() > Duration::from_secs(5) || last_audio.elapsed() > Duration::from_secs(60) {
                    break;
                }
                if checked.elapsed() >= Duration::from_secs(10) {
                    if !adult(&server, &token) { break; }
                    checked = Instant::now();
                }
                if let Some((ref room, seq)) = active {
                    let room = room.clone();
                    if !server.call(move |c| c.connected(&room) && c.input_active(&room, seq)).await { break; }
                }
            }
            msg = ws.recv() => {
                let data = match msg {
                    Some(Ok(Message::Binary(data))) if data.len() == size => data,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => break,
                };
                last = Instant::now();
                // Allow for Wi-Fi jitter but limit bursts into the live buffer.
                if next_frame > last + Duration::from_secs(2) { break; }
                next_frame = next_frame.max(last) + Duration::from_millis(20);
                // Blocked apps deliver silence. Ignore quantisation noise too.
                if data.chunks_exact(2).any(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() > 8) {
                    last_audio = last;
                } else if active.is_none() {
                    continue;
                }
                tee.push(data);
                if active.is_none() {
                    if !adult(&server, &token) { break; }
                    let dest = selection.clone();
                    let stream = tee.clone();
                    active = server.call(move |c| {
                        if dest.check(c)? != rate { return None; }
                        c.start_phone_input(&dest.id, rate, stream)
                    }).await;
                    if active.is_none() || ws.send(Message::Text("playing".into())).await.is_err() { break; }
                }
            }
        }
    }
    tee.finish();
    if let Some((room, seq)) = active {
        server
            .call(move |c| {
                if c.input_active(&room, seq) {
                    c.stop_group(&room);
                }
            })
            .await;
    }
    let _ = ws.send(Message::Close(None)).await;
}
