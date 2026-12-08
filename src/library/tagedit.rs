//! Editing tags in the music files themselves (album details, track titles
//! and artists, cover art). The library is updated by the rescan that
//! follows, so the files stay the single source of truth.

use super::*;
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, Tag};

/// Changes to one file. `None` leaves a field alone; `Some("")` clears it.
#[derive(Default, Debug, Clone, serde::Deserialize)]
pub struct TagChanges {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub year: Option<String>,
    pub genre: Option<String>,
    pub track: Option<u32>,
    pub disc: Option<u32>,
    pub compilation: Option<bool>,
    /// Book series and position in it ("" clears).
    pub series: Option<String>,
    pub series_part: Option<String>,
}

fn set_text(tag: &mut Tag, key: ItemKey, value: &str) {
    if value.trim().is_empty() {
        tag.remove_key(&key);
    } else {
        tag.insert_text(key, value.trim().to_string());
    }
}

/// Read a file's tags to change them. An APEv2 tag (MP3Gain leaves them on
/// MP3s) that claims more items than it holds stops the tag reader, so its
/// count is corrected (nothing else in the file changes) and it is read again.
fn open(path: &Path) -> Result<lofty::file::TaggedFile, String> {
    match lofty::read_from_path(path) {
        Ok(tf) => Ok(tf),
        Err(e) => {
            if let Ok(true) = repair_ape_count(path) {
                tracing::info!("corrected the APE tag item count in {}", path.display());
                if let Ok(tf) = lofty::read_from_path(path) {
                    return Ok(tf);
                }
            }
            Err(explain(&e.to_string()))
        }
    }
}

fn name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Tag-reader errors in words someone can act on.
fn explain(error: &str) -> String {
    if error.contains("invalid item size") || error.contains("too big or too small") {
        "its tags are damaged (an item's recorded size is wrong), so they can't be read safely. Re-tagging the file in a tag editor such as Picard or Mp3tag rewrites them cleanly".into()
    } else if error.contains("No format could be determined") || error.contains("unsupported") {
        "it isn't a format Trill can write tags to".into()
    } else if error.contains("Permission denied") {
        "Trill isn't allowed to change it (check the file's permissions)".into()
    } else {
        format!("its tags couldn't be read ({error})")
    }
}

/// Fix an APEv2 tag whose header and footer claim more items than it holds.
/// True if the file was changed.
pub(crate) fn repair_ape_count(path: &Path) -> std::io::Result<bool> {
    ape_miscount(path, true)
}

/// Does the file's APEv2 tag claim more items than it holds? (Only reads.)
pub(crate) fn ape_miscounted(path: &Path) -> bool {
    ape_miscount(path, false).unwrap_or(false)
}

fn ape_miscount(path: &Path, fix: bool) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new().read(true).write(fix).open(path)?;
    let len = f.metadata()?.len();
    // The footer is last, or just before a 128-byte ID3v1 tag.
    let mut footer_at = None;
    for back in [32u64, 160] {
        if len < back {
            continue;
        }
        let mut b = [0u8; 8];
        f.seek(SeekFrom::Start(len - back))?;
        f.read_exact(&mut b)?;
        if &b == b"APETAGEX" {
            footer_at = Some(len - back);
            break;
        }
    }
    let Some(at) = footer_at else { return Ok(false) };
    let mut foot = [0u8; 32];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut foot)?;
    let word = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (size, count, flags) = (word(&foot, 12) as u64, word(&foot, 16), word(&foot, 20));
    if size < 32 || size > at + 32 || size > 16 << 20 {
        return Ok(false);
    }
    let mut body = vec![0u8; size as usize - 32];
    f.seek(SeekFrom::Start(at + 32 - size))?;
    f.read_exact(&mut body)?;
    let mut items = 0u32;
    let mut i = 0usize;
    while items < count && i + 8 <= body.len() {
        let vlen = word(&body, i) as usize;
        let Some(end) = body[i + 8..].iter().position(|&c| c == 0).map(|p| i + 8 + p) else { break };
        let key = &body[i + 8..end];
        if key.len() < 2 || key.len() > 255 || !key.iter().all(|c| (0x20..0x7f).contains(c)) || end + 1 + vlen > body.len() {
            break;
        }
        i = end + 1 + vlen;
        items += 1;
    }
    if items == count || items == 0 {
        return Ok(false);
    }
    if !fix {
        return Ok(true);
    }
    f.seek(SeekFrom::Start(at + 16))?;
    f.write_all(&items.to_le_bytes())?;
    // The matching header, when there is one, sits just before the items.
    if flags & 0x8000_0000 != 0 && at + 32 >= size + 32 {
        let head = at + 32 - size - 32;
        let mut b = [0u8; 8];
        f.seek(SeekFrom::Start(head))?;
        f.read_exact(&mut b)?;
        if &b == b"APETAGEX" {
            f.seek(SeekFrom::Start(head + 16))?;
            f.write_all(&items.to_le_bytes())?;
        }
    }
    f.sync_all()?;
    Ok(true)
}

/// Write `c` into the file at `path`.
pub fn write_tags(path: &Path, c: &TagChanges) -> Result<(), String> {
    let mut tf = open(path).map_err(|e| format!("{}: {e}", name(path)))?;
    if tf.primary_tag_mut().is_none() {
        let tt = tf.primary_tag_type();
        tf.insert_tag(Tag::new(tt));
    }
    let tag = tf.primary_tag_mut().ok_or("this file can't hold tags")?;
    if let Some(v) = &c.title {
        set_text(tag, ItemKey::TrackTitle, v);
    }
    if let Some(v) = &c.artist {
        set_text(tag, ItemKey::TrackArtist, v);
        // The scanner credits the ARTISTS list before ARTIST, so it has to
        // follow: one name becomes the new one; a list that no longer fits
        // the new artist is removed (the scanner then splits ARTIST).
        let listed: Vec<String> = tag.get_strings(&ItemKey::TrackArtists).map(str::to_string).collect();
        let new = v.trim().to_lowercase();
        if listed.len() == 1 {
            set_text(tag, ItemKey::TrackArtists, v);
        } else if !listed.is_empty() && !listed.iter().all(|a| new.contains(&a.trim().to_lowercase())) {
            tag.remove_key(&ItemKey::TrackArtists);
        }
    }
    if let Some(v) = &c.album {
        set_text(tag, ItemKey::AlbumTitle, v);
    }
    if let Some(v) = &c.album_artist {
        set_text(tag, ItemKey::AlbumArtist, v);
    }
    if let Some(v) = &c.genre {
        set_text(tag, ItemKey::Genre, v);
    }
    if let Some(v) = &c.year {
        let y = v.trim();
        if y.is_empty() {
            tag.remove_key(&ItemKey::Year);
            tag.remove_key(&ItemKey::RecordingDate);
        } else {
            match y.parse::<u32>() {
                Ok(n) => tag.set_year(n),
                Err(_) => return Err(format!("\"{y}\" isn't a year")),
            }
        }
    }
    if let Some(n) = c.track {
        if n == 0 { tag.remove_track() } else { tag.set_track(n) }
    }
    if let Some(n) = c.disc {
        if n == 0 { tag.remove_disk() } else { tag.set_disk(n) }
    }
    if let Some(v) = &c.series {
        set_text(tag, ItemKey::Movement, v);
    }
    if let Some(v) = &c.series_part {
        let p = v.trim();
        if !p.is_empty() && p.parse::<u32>().is_err() {
            return Err(format!("\"{p}\" isn't a whole number"));
        }
        set_text(tag, ItemKey::MovementNumber, p);
    }
    if let Some(on) = c.compilation {
        if on {
            tag.insert_text(ItemKey::FlagCompilation, "1".into());
        } else {
            tag.remove_key(&ItemKey::FlagCompilation);
        }
    }
    tf.save_to_path(path, WriteOptions::default()).map_err(|e| format!("{}: it couldn't be saved ({e})", name(path)))
}

/// Put cover art inside a file (for folders shared by several albums,
/// where a cover.jpg would belong to all of them).
pub fn embed_cover(path: &Path, jpeg: &[u8]) -> Result<(), String> {
    let mut tf = open(path).map_err(|e| format!("{}: {e}", name(path)))?;
    if tf.primary_tag_mut().is_none() {
        let tt = tf.primary_tag_type();
        tf.insert_tag(Tag::new(tt));
    }
    let tag = tf.primary_tag_mut().ok_or("this file can't hold artwork")?;
    tag.remove_picture_type(PictureType::CoverFront);
    tag.push_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Jpeg), None, jpeg.to_vec()));
    tf.save_to_path(path, WriteOptions::default()).map_err(|e| format!("{}: it couldn't be saved ({e})", name(path)))
}

/// An image as JPEG (covers are saved as JPEG whatever was uploaded).
pub fn to_jpeg(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?.into_dimensions().map_err(|_| "that isn't a picture".to_string())?;
        return Ok(bytes.to_vec());
    }
    let img = image::load_from_memory(bytes).map_err(|_| "that isn't a picture (use JPEG, PNG or WebP)".to_string())?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.to_rgb8()
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90))
        .map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

impl Library {
    /// Does the album's folder also hold other albums' tracks?
    pub fn album_folder_shared(&self, album: AlbumId) -> bool {
        self.db
            .read(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tracks t WHERE t.album_id <> ?1 AND t.dir_id IN (SELECT dir_id FROM tracks WHERE album_id = ?1))",
                    [album],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(true)
    }
}

