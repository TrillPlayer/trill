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

/// Write `c` into the file at `path`.
pub fn write_tags(path: &Path, c: &TagChanges) -> Result<(), String> {
    let mut tf = lofty::read_from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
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
    tf.save_to_path(path, WriteOptions::default()).map_err(|e| format!("couldn't save {}: {e}", path.display()))
}

/// Put cover art inside a file (for folders shared by several albums,
/// where a cover.jpg would belong to all of them).
pub fn embed_cover(path: &Path, jpeg: &[u8]) -> Result<(), String> {
    let mut tf = lofty::read_from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if tf.primary_tag_mut().is_none() {
        let tt = tf.primary_tag_type();
        tf.insert_tag(Tag::new(tt));
    }
    let tag = tf.primary_tag_mut().ok_or("this file can't hold artwork")?;
    tag.remove_picture_type(PictureType::CoverFront);
    tag.push_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Jpeg), None, jpeg.to_vec()));
    tf.save_to_path(path, WriteOptions::default()).map_err(|e| format!("couldn't save {}: {e}", path.display()))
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
