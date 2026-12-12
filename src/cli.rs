//! LMS telnet CLI (port 9090): URL-encoded, space-separated terms, one
//! command per line. Supports `listen` and `subscribe` notifications.

use crate::server::Server;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::Value;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const ENC: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~').remove(b'*');

fn enc(s: &str) -> String {
    utf8_percent_encode(s, ENC).to_string()
}

fn is_mac(s: &str) -> bool {
    s.len() == 17 && s.split(':').count() == 6 && s.split(':').all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Render a result in LMS CLI form: the original terms with `?` replaced by
/// `_`-prefixed results, followed by `key:value` pairs (loops flattened).
pub fn render(player: Option<&str>, cmd: &[String], result: &Value) -> String {
    let mut out: Vec<String> = Vec::new();
    if let Some(p) = player {
        out.push(enc(p));
    }
    let obj = result.as_object();
    let mut underscored: Vec<String> = obj
        .map(|o| o.iter().filter(|(k, _)| k.starts_with('_')).map(|(_, v)| scalar(v)).collect())
        .unwrap_or_default();
    underscored.reverse();
    for c in cmd {
        if c == "?" {
            out.push(enc(&underscored.pop().unwrap_or_default()));
        } else {
            out.push(enc(c));
        }
    }
    if let Some(o) = obj {
        for (k, v) in o {
            if k.starts_with('_') {
                continue;
            }
            match v {
                Value::Array(items) => {
                    for it in items {
                        if let Some(io) = it.as_object() {
                            for (ik, iv) in io {
                                out.push(enc(&format!("{ik}:{}", scalar(iv))));
                            }
                        }
                    }
                }
                Value::Object(_) => {}
                _ => out.push(enc(&format!("{k}:{}", scalar(v)))),
            }
        }
    }
    out.join(" ")
}

pub async fn run(server: Arc<Server>) -> std::io::Result<()> {
    let listener = TcpListener::bind((server.cfg.network.bind, server.cfg.network.cli_port)).await?;
    tracing::info!("cli listening on {}", listener.local_addr()?);
    loop {
        static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
        let (sock, peer) = listener.accept().await?;
        let Ok(slot) = SLOTS.try_acquire() else { continue };
        if !server.ip_allowed(peer.ip()) {
            tracing::info!("refused CLI connection from {peer}: network not allowed");
            continue;
        }
        let server = server.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let _ = handle(server, sock, peer.ip()).await;
        });
    }
}

async fn handle(server: Arc<Server>, sock: tokio::net::TcpStream, peer: std::net::IpAddr) -> std::io::Result<()> {
    let (rd, mut wr) = sock.into_split();
    const LIMIT: u64 = 64 * 1024;
    let mut lines = BufReader::new(rd).take(LIMIT).lines();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);
    let writer = tokio::spawn(async move {
        while let Some(l) = rx.recv().await {
            if wr.write_all(l.as_bytes()).await.is_err() || wr.write_all(b"\n").await.is_err() {
                break;
            }
        }
    });
    let mut listener: Option<tokio::task::JoinHandle<()>> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if lines.get_mut().limit() == 0 { break; }
        lines.get_mut().set_limit(LIMIT);
        let terms: Vec<String> = line
            .split_whitespace()
            .map(|t| percent_decode_str(t).decode_utf8_lossy().to_string())
            .collect();
        if terms.is_empty() {
            continue;
        }
        tracing::debug!(target: "wire", "{peer} cli {} bytes", line.len());
        let (player, cmd) = if is_mac(&terms[0]) { (Some(terms[0].clone()), terms[1..].to_vec()) } else { (None, terms.clone()) };
        match cmd.first().map(|s| s.as_str()) {
            Some("exit") | Some("shutdown") => break,
            Some("login") => {
                if tx.try_send(format!("login {} ******", enc(cmd.get(1).map(|s| s.as_str()).unwrap_or("")))).is_err() { break; }
                continue;
            }
            Some("listen") | Some("subscribe") => {
                let on = cmd.first().map(|s| s == "subscribe").unwrap_or(false) || cmd.get(1).map(|s| s != "0").unwrap_or(true);
                let filter: Option<Vec<String>> = if cmd[0] == "subscribe" {
                    cmd.get(1).map(|f| f.split(',').map(|s| s.to_string()).collect())
                } else {
                    None
                };
                if let Some(h) = listener.take() {
                    h.abort();
                }
                if on {
                    let mut ev = server.events.subscribe();
                    let tx2 = tx.clone();
                    listener = Some(tokio::spawn(async move {
                        while let Ok(e) = ev.recv().await {
                            if let Some(f) = &filter
                                && !e.cmd.first().map(|c| f.contains(c)).unwrap_or(false) {
                                    continue;
                                }
                            let mut parts: Vec<String> = Vec::new();
                            if let Some(p) = &e.player {
                                parts.push(enc(p));
                            }
                            parts.extend(e.cmd.iter().map(|c| enc(c)));
                            if tx2.try_send(parts.join(" ")).is_err() {
                                break;
                            }
                        }
                    }));
                }
                if tx.try_send(line.trim().to_string()).is_err() { break; }
                continue;
            }
            _ => {}
        }
        // Identify per command: rule sets may change while the session is open.
        let caller = crate::access::identify(&server, peer, crate::access::Via::Cli, None, None).await;
        let res = crate::commands::execute(&server, &caller, player.as_deref(), &cmd).await.unwrap_or(Value::Null);
        if tx.try_send(render(player.as_deref(), &cmd, &res)).is_err() { break; }
    }
    if let Some(h) = listener {
        h.abort();
    }
    drop(tx);
    let mut writer = writer;
    if tokio::time::timeout(std::time::Duration::from_secs(5), &mut writer).await.is_err() {
        writer.abort();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn render_query() {
        let cmd: Vec<String> = ["mixer", "volume", "?"].iter().map(|s| s.to_string()).collect();
        assert_eq!(render(Some("aa:bb:cc:dd:ee:ff"), &cmd, &json!({"_volume": 40})), "aa%3Abb%3Acc%3Add%3Aee%3Aff mixer volume 40");
        let cmd: Vec<String> = ["artists", "0", "1"].iter().map(|s| s.to_string()).collect();
        assert_eq!(render(None, &cmd, &json!({"count": 2, "artists_loop": [{"id": 1, "artist": "A B"}]})), "artists 0 1 count%3A2 id%3A1 artist%3AA%20B");
    }
}
