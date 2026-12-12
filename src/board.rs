//! Little displays (e.g. an LED lyric board) and internet artwork.
//!
//! A display follows one player over three plain-HTTP endpoints, simple
//! enough for a microcontroller (HTTP/1.0, no JSON, no chunked bodies):
//!
//! * `GET /board/<player>/events`: one long response. A line whenever the
//!   player changes, and every 5 s regardless (so the display can resync its
//!   clock and notice a dead connection):
//!   `mode<TAB>position<TAB>duration<TAB>key<TAB>title<TAB>artist`.
//!   `mode` is play, pause or stop; times are seconds. For radio the
//!   position is into the current song (so synced lyrics line up). `key`
//!   changes when the song does: fetch lyrics and cover again then.
//! * `GET /board/<player>/lyrics`: the current song's synced lyrics as
//!   `seconds<TAB>text` lines (404 if there are none).
//! * `GET /board/<player>/cover?size=32&dim=80`: the current cover as raw
//!   RGB888, `size*size*3` bytes, square-cropped and dimmed (percent).
//!
//! Internet artwork (radio stations and programmes, podcasts) is also served
//! for Squeezebox controllers through `/imageproxy/…`, as Lyrion does, and as
//! the "current cover" of a player playing it.

use crate::server::Server;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;

/// Recently fetched internet images (the same station art is asked for
/// over and over).
static RECENT: Mutex<VecDeque<(String, Arc<Vec<u8>>)>> = Mutex::new(VecDeque::new());

pub async fn remote_image(url: &str) -> Option<Arc<Vec<u8>>> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    if let Some(b) = RECENT.lock().iter().find(|(u, _)| u == url).map(|(_, b)| b.clone()) {
        return Some(b);
    }
    let b = Arc::new(crate::artfetch::fetch_image(url).await?);
    let mut r = RECENT.lock();
    r.push_front((url.to_string(), b.clone()));
    r.truncate(16);
    Some(b)
}

/// Scale an image to fit `w`×`h` (0 = as is), as JPEG.
pub fn resized(bytes: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    if w == 0 {
        return Some(bytes.to_vec());
    }
    let img = crate::library::artwork::decode_scaled(bytes, w, h.max(1))?;
    let img = img.thumbnail(w, if h == 0 { w } else { h });
    let mut out = std::io::Cursor::new(Vec::new());
    img.to_rgb8().write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}

/// Raw RGB888 for a tiny display: transparency onto black, square-cropped,
/// scaled to `size`, dimmed to `dim` percent.
pub fn raw_rgb(bytes: &[u8], size: u32, dim: u32) -> Option<Vec<u8>> {
    let img = crate::library::artwork::decode_scaled(bytes, size, size)?.to_rgba8();
    let mut flat = image::RgbImage::new(img.width(), img.height());
    for (x, y, p) in img.enumerate_pixels() {
        let a = p[3] as u32;
        flat.put_pixel(x, y, image::Rgb([0, 1, 2].map(|i| (p[i] as u32 * a / 255) as u8)));
    }
    let side = flat.width().min(flat.height());
    let (x0, y0) = ((flat.width() - side) / 2, (flat.height() - side) / 2);
    let square = image::imageops::crop_imm(&flat, x0, y0, side, side).to_image();
    let small = image::imageops::resize(&square, size, size, image::imageops::FilterType::Lanczos3);
    let dim = dim.min(100);
    Some(small.into_raw().into_iter().map(|v| (v as u32 * dim / 100) as u8).collect())
}

/// What a player is playing, from its status: (status, current item).
async fn now(server: &Arc<Server>, player: &str) -> Option<(Value, Value)> {
    let caller = crate::access::Caller::default();
    let cmd: Vec<String> = ["status", "-", "1", "tags:alKd"].iter().map(|s| s.to_string()).collect();
    let st = crate::commands::execute(server, &caller, Some(player), &cmd).await.ok()?;
    let cur = st["playlist_loop"][0].clone();
    Some((st, cur))
}

/// The full-size cover of what a player is playing: the library's, or the
/// programme's, station's or episode's from the internet.
pub async fn current_cover(server: &Arc<Server>, player: &str) -> Option<Vec<u8>> {
    let (_, cur) = now(server, player).await?;
    if let Some(id) = cur["id"].as_i64().or_else(|| cur["id"].as_str().and_then(|s| s.parse().ok())).filter(|i| *i >= 0) {
        let (lib, cache) = (server.lib.clone(), server.cfg.artwork_cache());
        let spec = crate::library::artwork::parse_spec("cover_300x300_o.jpg");
        return tokio::task::spawn_blocking(move || crate::library::artwork::get(&lib, id as u32, spec, &cache).map(|(b, _)| b)).await.ok().flatten();
    }
    let url = cur["artwork_url"].as_str()?;
    remote_image(url).await.map(|b| b.to_vec())
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// The display's line for a player's state now.
pub async fn event_line(server: &Arc<Server>, player: &str) -> String {
    let Some((st, cur)) = now(server, player).await else { return "stop\t0\t0\t\t\t\n".into() };
    let power = st["power"].as_i64().unwrap_or(1) != 0;
    let mode = if power { st["mode"].as_str().unwrap_or("stop") } else { "stop" };
    let title = cur["title"].as_str().unwrap_or("");
    let mut artist = cur["artist"].as_str().or(cur["album"].as_str()).unwrap_or("").to_string();
    // Radio between songs: the programme is the title; under it, the
    // station and what the programme is about (as the web app's bar shows).
    let prog = if st["programme"].is_object() { &st["programme"] } else { &cur["programme"] };
    if prog.is_object() && prog["title"].as_str() == Some(title) {
        artist = [prog["station"].as_str(), prog["synopsis"].as_str()].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
    }
    let mut pos = st["time"].as_f64().unwrap_or(0.0);
    let mut dur = st["duration"].as_f64().unwrap_or(0.0);
    // Radio: time into the song being heard, as its lyrics are timed.
    if let Some(start) = cur["song_start_ms"].as_i64() {
        pos = ((chrono::Utc::now().timestamp_millis() - start) as f64 / 1000.0).max(0.0);
        dur = 0.0;
    }
    let key = match cur["id"].as_i64().or_else(|| cur["id"].as_str().and_then(|s| s.parse().ok())) {
        Some(id) if id >= 0 => format!("t{id}"),
        _ => format!("r{}", crate::library::fold(&format!("{artist} {title}"))),
    };
    format!("{mode}\t{pos:.1}\t{dur:.1}\t{key}\t{}\t{}\n", clean(title), clean(&artist))
}

/// The current song's synced lyrics as `seconds<TAB>text` lines.
pub async fn lyrics_tsv(server: &Arc<Server>, player: &str) -> Option<String> {
    let caller = crate::access::Caller::default();
    let r = crate::commands::execute(server, &caller, Some(player), &["lyrics".to_string()]).await.ok()?;
    let lines = r["synced"].as_array()?;
    if lines.is_empty() {
        return None;
    }
    let mut out = String::new();
    for l in lines {
        let ms = l["ms"].as_f64().unwrap_or(0.0);
        out.push_str(&format!("{:.2}\t{}\n", ms / 1000.0, clean(l["text"].as_str().unwrap_or(""))));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_cover_is_square_and_dimmed() {
        // 4x2 white image: cropped to 2x2, scaled to 1x1, dimmed to half.
        let img = image::RgbImage::from_pixel(4, 2, image::Rgb([255, 255, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let raw = raw_rgb(&png.into_inner(), 1, 50).unwrap();
        assert_eq!(raw, vec![127, 127, 127]);
    }
}
