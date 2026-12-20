//! Authenticated library downloads for the native Trill app.

use super::{S, session_token};
use crate::library::{Kind, TrackInfo};
use crate::server::Server;
use crate::users::{self, Role, User};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::io::SeekFrom;
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn adult(server: &Server, headers: &HeaderMap) -> Result<User, Response> {
    let user = session_token(headers)
        .and_then(|token| users::session_user(&server.lib.db, &token))
        .ok_or_else(|| failure(StatusCode::UNAUTHORIZED, "Sign in to Trill"))?;
    if user.role == Role::Child {
        return Err(failure(StatusCode::FORBIDDEN, "Adult account required"));
    }
    Ok(user)
}

pub(super) fn mime(track: &TrackInfo) -> Option<&'static str> {
    match track
        .path
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "flac" | "flc" => Some("audio/flac"),
        "mp3" | "mp2" => Some("audio/mpeg"),
        "aiff" | "aif" | "aifc" => Some("audio/aiff"),
        "ape" => Some("audio/ape"),
        "wv" => Some("audio/wavpack"),
        "m4a" | "m4b" | "mp4" | "alac" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "wav" => Some("audio/wav"),
        "ogg" | "oga" | "opus" => Some("audio/ogg"),
        _ => None,
    }
}

fn revision(track: &TrackInfo, metadata: &std::fs::Metadata) -> String {
    format!("\"{}\"", bare_revision(track.id, metadata))
}

fn bare_revision(id: u32, metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    format!("{:x}-{:x}-{:x}", id, metadata.len(), modified)
}

/// The revision a download of this file carries (without its quotes), so a
/// player can tell whether its copy is this file as it is now.
pub fn local_revision(id: u32, path: &std::path::Path) -> Option<String> {
    std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| bare_revision(id, &m))
}

pub(super) async fn manifest(
    State(server): S,
    headers: HeaderMap,
    Path((kind, id)): Path<(String, u32)>,
) -> Result<Response, Response> {
    let user = adult(&server, &headers)?;
    let lib = server.lib.clone();
    let key = user.key();
    let result = tokio::task::spawn_blocking(move || {
        let track_ids = match kind.as_str() {
            "track" => vec![id],
            "album" => lib.album_track_ids(id),
            "current-book" => {
                let current = lib.books_in_progress(&key).into_iter().find(|book| {
                    book.book_ms > 0 && (book.total_ms == 0 || book.book_ms.saturating_add(60_000.min(book.total_ms / 20)) < book.total_ms)
                });
                let Some(book) = current else { return Ok(json!({"download": null})); };
                lib.album_track_ids(book.album_id)
            }
            _ => return Err((StatusCode::BAD_REQUEST, "Unknown download type")),
        };
        let tracks = lib.tracks_info(&track_ids);
        let first = tracks.first().ok_or((StatusCode::NOT_FOUND, "No tracks found"))?;
        let album = first.album_id.and_then(|id| lib.album(id));
        // A single chapter download would not be enough to resume a book across devices.
        if kind == "track" && first.kind == Kind::Audiobook {
            return Err((StatusCode::BAD_REQUEST, "Download the whole audiobook"));
        }
        let book = (first.kind == Kind::Audiobook).then_some(first.album_id).flatten();
        let progress = book.and_then(|id| lib.book_progress(&key, id));
        let mut items = Vec::with_capacity(tracks.len());
        for track in &tracks {
            let mime = mime(track).ok_or((StatusCode::UNPROCESSABLE_ENTITY, "A track uses a format unavailable for offline playback"))?;
            let metadata = std::fs::metadata(&track.path).ok().filter(|item| item.is_file())
                .ok_or((StatusCode::NOT_FOUND, "A media file is missing"))?;
            items.push(json!({
                "id": track.id, "title": track.title, "artist": track.artist_names(),
                "duration_ms": track.duration_ms, "bytes": metadata.len(), "mime": mime,
                "revision": revision(track, &metadata)
            }));
        }
        let title = if kind == "track" { &first.title } else { &first.album };
        let id = if kind == "track" { format!("track:{}", first.id) } else { format!("album:{}", first.album_id.unwrap_or_default()) };
        Ok(json!({"download": {
            "id": id, "title": title, "artist": album.as_ref().map(|a| a.artist.clone()).unwrap_or_else(|| first.artist_names()),
            "artwork_track_id": album.and_then(|a| a.art_track).unwrap_or(first.id),
            "book_id": book, "position_ms": progress.as_ref().map(|p| p.book_ms).unwrap_or(0),
            "updated": progress.map(|p| p.updated), "tracks": items
        }}))
    }).await.map_err(|_| failure(StatusCode::INTERNAL_SERVER_ERROR, "Couldn't prepare the download"))?;
    let result = result.map_err(|(status, message)| failure(status, message))?;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(result)).into_response())
}

fn byte_range(value: &str, len: u64) -> Option<(u64, u64)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let last = len.checked_sub(1)?;
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        return (suffix > 0).then(|| (len.saturating_sub(suffix), last));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<u64>().ok()?.min(last)
    };
    (start <= end).then_some((start, end))
}

pub(super) async fn media(
    State(server): S,
    headers: HeaderMap,
    Path(id): Path<u32>,
) -> Result<Response, Response> {
    adult(&server, &headers)?;
    let track = server
        .lib
        .track(id)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Unknown track"))?;
    serve_track(track, &headers).await
}

pub(super) async fn serve_track(track: TrackInfo, headers: &HeaderMap) -> Result<Response, Response> {
    let mime = mime(&track)
        .ok_or_else(|| failure(StatusCode::UNPROCESSABLE_ENTITY, "Unsupported format"))?;
    let mut file = tokio::fs::File::open(&track.path)
        .await
        .map_err(|_| failure(StatusCode::NOT_FOUND, "Media file missing"))?;
    let metadata = file
        .metadata()
        .await
        .ok()
        .filter(|item| item.is_file())
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Media file missing"))?;
    let len = metadata.len();
    let etag = revision(&track, &metadata);
    let range = headers.get(header::RANGE).filter(|_| {
        headers
            .get(header::IF_RANGE)
            .is_none_or(|tag| tag == etag.as_str())
    });
    let (status, start, count, content_range) = if let Some(range) = range {
        let Some((start, end)) = range.to_str().ok().and_then(|value| byte_range(value, len))
        else {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{len}"))],
            )
                .into_response());
        };
        (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{len}")),
        )
    } else {
        (StatusCode::OK, 0, len, None)
    };
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|_| failure(StatusCode::INTERNAL_SERVER_ERROR, "Couldn't seek media"))?;
    }
    let body = Body::from_stream(futures_util::stream::try_unfold(
        file.take(count),
        |mut reader| async move {
            let mut chunk = vec![0; 64 * 1024];
            let bytes = reader.read(&mut chunk).await?;
            if bytes == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            chunk.truncate(bytes);
            Ok(Some((chunk, reader)))
        },
    ));
    let mut response = (
        status,
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::CONTENT_LENGTH, count.to_string()),
            (header::ETAG, etag),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        body,
    )
        .into_response();
    if let Some(range) = content_range {
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            range.parse().expect("numeric byte range"),
        );
    }
    Ok(response)
}

#[derive(Deserialize)]
pub(super) struct BookPosition {
    track_id: u32,
    offset_ms: u32,
    previous_position_ms: i64,
    previous_updated: Option<i64>,
}

pub(super) async fn book_position(
    State(server): S,
    headers: HeaderMap,
    Path(album): Path<u32>,
    Json(position): Json<BookPosition>,
) -> Result<Response, Response> {
    use rusqlite::{OptionalExtension, params};
    let user = adult(&server, &headers)?;
    let lib = server.lib.clone();
    let key = user.key();
    let expected = position
        .previous_updated
        .map(|updated| (position.previous_position_ms, updated));
    let book = lib
        .album(album)
        .filter(|item| item.kind == Kind::Audiobook)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Unknown audiobook"))?;
    let part = lib
        .book_parts(book.id)
        .into_iter()
        .find(|p| p.track_id == position.track_id)
        .ok_or_else(|| {
            failure(
                StatusCode::BAD_REQUEST,
                "Chapter does not belong to this book",
            )
        })?;
    let offset = position.offset_ms.min(part.duration_ms);
    let book_ms = (part.start_ms + u64::from(offset)) as i64;
    let result = lib.db.write(|conn| {
        let tx = conn.transaction()?;
        let current: Option<(i64, i64)> = tx.query_row(
            "SELECT book_ms, updated FROM book_progress WHERE player = ?1 AND album_id = ?2",
            params![key, album], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        if let Some((current_ms, updated)) = current
            && current_ms == book_ms {
            return Ok((StatusCode::OK, book_ms, Some(updated)));
        }
        if current != expected {
            let (remote, updated) = current.map_or((0, None), |(ms, updated)| (ms, Some(updated)));
            return Ok((StatusCode::CONFLICT, remote, updated));
        }
        let now = chrono::Utc::now().timestamp();
        tx.execute(
            "INSERT OR REPLACE INTO book_progress(player, album_id, track_id, offset_ms, book_ms, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![key, album, position.track_id, offset, book_ms, now],
        )?;
        tx.commit()?;
        Ok((StatusCode::OK, book_ms, Some(now)))
    }).map_err(|e| {
        tracing::error!("save Android book progress: {e}");
        failure(StatusCode::INTERNAL_SERVER_ERROR, "Couldn't sync book position")
    })?;
    Ok((
        result.0,
        Json(json!({"position_ms": result.1, "updated": result.2})),
    )
        .into_response())
}
