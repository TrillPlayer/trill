//! Trill as an MCP server (streamable HTTP, JSON replies): any agent with an
//! agent token can use the same tools as the built-in assistant.
//!
//! Claude Code: `claude mcp add --transport http trill http://127.0.0.1:9000/mcp
//! --header "Authorization: Bearer <token from agent-tokens>"`.

use super::tools;
use crate::server::Server;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Deserialize)]
pub struct McpQuery {
    /// The built-in assistant's conversation (honoured for its own token only).
    session: Option<i64>,
}

pub const INSTRUCTIONS: &str = "Trill is this household's music server (Squeezebox-compatible). These tools \
browse and play the music library on the house's players, read listening history and discovery data, and look \
after the library (tags, genres, covers, the Medic health report) with admin rights. Call `players` first to \
find player names. Only control a bedroom player or a player with an active bedtime timer when the user names it.";

pub async fn handle(State(server): State<Arc<Server>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Query(q): Query<McpQuery>,
    headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let caller = crate::http::identify_http(&server, addr, &headers, crate::access::Via::Web).await;
    if !caller.admin || !caller.user.as_ref().is_some_and(|u| u.id == -1) {
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")],
            axum::Json(json!({"error": "An agent token is needed (see docs/agent-access.md)"}))).into_response();
    }
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or_default().trim().to_string();
    let session = q.session.filter(|_| token == crate::agents::internal_token());
    let ctx = tools::Ctx { server: server.clone(), caller, token, session };
    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return axum::Json(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}})).into_response();
    };
    let replies: Vec<Value> = match req {
        Value::Array(batch) => {
            let mut out = Vec::new();
            for r in batch { if let Some(v) = one(&ctx, r).await { out.push(v); } }
            if out.is_empty() { return StatusCode::ACCEPTED.into_response(); }
            return axum::Json(Value::Array(out)).into_response();
        }
        r => one(&ctx, r).await.into_iter().collect(),
    };
    match replies.into_iter().next() {
        Some(v) => axum::Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// No server-to-client stream: everything is answered inline.
pub async fn get() -> Response {
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn one(ctx: &tools::Ctx, req: Value) -> Option<Value> {
    let id = req.get("id").cloned()?; // notifications get no reply
    let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    let params = &req["params"];
    Some(match req["method"].as_str().unwrap_or_default() {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(VERSIONS[0]);
            ok(json!({"protocolVersion": version, "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "trill", "title": "Trill", "version": env!("CARGO_PKG_VERSION")}, "instructions": INSTRUCTIONS}))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": tools::list().into_iter().map(|mut t| {
            let schema = t.as_object_mut().and_then(|o| o.remove("input_schema")).unwrap_or(json!({"type": "object"}));
            t["inputSchema"] = schema;
            t
        }).collect::<Vec<_>>()})),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let result = tools::call(ctx, name, &args).await;
            super::audit_tool(ctx, name, &args, &result);
            match result {
                Ok(v) => ok(json!({"content": [{"type": "text", "text": super::clip(&v.to_string(), 60_000)}], "isError": false})),
                Err(e) => ok(json!({"content": [{"type": "text", "text": e}], "isError": true})),
            }
        }
        other => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {other}")}}),
    })
}
