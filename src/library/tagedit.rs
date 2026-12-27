//! Editing tags in the music files themselves (album details, track titles
//! and artists, cover art). The caller re-reads just the files written
//! (`Server::refresh_files`) instead of rescanning the library. Edits made in
//! the album editor reach the library first and the files afterwards
//! (tagqueue.rs).
//!
//! A file is only written when its tags actually change, and then into a
//! hidden temporary file beside it that is synced and renamed over the
//! original, so a crash never leaves a half-written song. Each write is
//! remembered (size and modified time) so the folder watcher can tell
//! Trill's own writes from changes made by something else.

use super::*;
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, Tag};

/// Changes to one file. `None` leaves a field alone; `Some("")` clears it.
#[derive(Default, Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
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

macro_rules! each_field {
    ($each:ident) => { $each!(title artist album album_artist year genre track disc compilation series series_part) };
}

impl TagChanges {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Add `newer` on top: where both change a field, the newer one counts.
    pub fn merge(&mut self, newer: &TagChanges) {
        macro_rules! take { ($($f:ident)*) => { $(if newer.$f.is_some() { self.$f = newer.$f.clone(); })* } }
        each_field!(take);
    }

    /// Forget the fields that `other` changes.
    pub fn without(&mut self, other: &TagChanges) {
        macro_rules! forget { ($($f:ident)*) => { $(if other.$f.is_some() { self.$f = None; })* } }
        each_field!(forget);
    }

    /// Can these be written at all? (Checked before anything is saved.)
    pub fn check(&self) -> Result<(), String> {
        if let Some(y) = self.year.as_deref().map(str::trim)
            && !y.is_empty()
            && !(y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(format!("\"{y}\" isn't a year"));
        }
        if let Some(p) = self.series_part.as_deref().map(str::trim)
            && !p.is_empty()
            && p.parse::<u32>().is_err()
        {
            return Err(format!("\"{p}\" isn't a whole number"));
        }
        Ok(())
    }

    /// What reading the file will say once these are written to it.
    pub(crate) fn apply(&self, r: &mut super::scan::RawTrack) {
        let list = |v: &String| super::scan::split_multi(std::iter::once(v.as_str()));
        let text = |v: &String| v.trim().to_string();
        let number = |n: u32| n.min(u16::MAX as u32) as u16;
        if let Some(v) = &self.title { r.title = text(v); }
        if let Some(v) = &self.artist { r.artists = list(v); }
        if let Some(v) = &self.album { r.album = text(v); }
        if let Some(v) = &self.album_artist { r.album_artists = list(v); }
        if let Some(v) = &self.genre { r.genres = list(v); }
        if let Some(v) = &self.year { r.year = v.trim().parse().unwrap_or(0); }
        if let Some(n) = self.track { r.track_no = number(n); }
        if let Some(n) = self.disc { r.disc = number(n); }
        if let Some(on) = self.compilation { r.compilation = on; }
        if let Some(v) = &self.series { r.series = text(v); }
        if let Some(v) = &self.series_part { r.series_part = text(v); }
    }
}

fn set_text(tag: &mut Tag, key: ItemKey, value: &str) {
    if value.trim().is_empty() {
        tag.remove_key(&key);
    } else {
        tag.insert_text(key, value.trim().to_string());
    }
}

/// Remove the other names a value may be kept under, so clearing it sticks.
fn forget_custom(tag: &mut Tag, names: &[&str]) {
    tag.retain(|item| !matches!(item.key(), ItemKey::Unknown(k) if names.iter().any(|n| k.eq_ignore_ascii_case(n))));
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
    } else {
        disk_trouble(error).unwrap_or_else(|| format!("its tags couldn't be read ({error})"))
    }
}

/// Errors from the disk rather than the tags, in the same plain words.
pub(super) fn disk_trouble(error: &str) -> Option<String> {
    Some(if error.contains("Permission denied") || error.contains("Operation not permitted") {
        "Trill isn't allowed to change it (check the permissions of the file and its folder)".into()
    } else if error.contains("No space left") || error.contains("quota exceeded") {
        "the disk is full".into()
    } else if error.contains("Read-only file system") {
        "the disk is read-only".into()
    } else if error.contains("No such file") {
        "it isn't there any more (it was moved or deleted, or its disk isn't connected)".into()
    } else {
        return None;
    })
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

/// Write `c` into the file at `path`. False when the file already said all
/// that, and was left alone.
pub fn write_tags(path: &Path, c: &TagChanges) -> Result<bool, String> {
    write_inner(path,c,None,false)
}

/// Only for a private copy, never called on an original. Save all changes together.
pub(crate) fn write_staged(path:&Path,c:&TagChanges,analysis:Option<&super::analysis::Analysis>)->Result<bool,String>{
    write_inner(path,c,analysis,true)
}
fn write_inner(path:&Path,c:&TagChanges,analysis:Option<&super::analysis::Analysis>,staged:bool)->Result<bool,String>{
    if c == &TagChanges::default() && analysis.is_none() { return Ok(false); }
    let mut tf = (if staged {lofty::read_from_path(path).map_err(|e|e.to_string())}else{open(path)}).map_err(|e| format!("{}: {e}", name(path)))?;
    if tf.primary_tag_mut().is_none() {
        let tt = tf.primary_tag_type();
        tf.insert_tag(Tag::new(tt));
    }
    let tag = tf.primary_tag_mut().ok_or("this file can't hold tags")?;
    let before = Snapshot::of(tag);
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
                Ok(n) => {
                    // This may only change the date; a separate year goes too.
                    tag.set_year(n);
                    if tag.get_string(&ItemKey::Year).is_some() {
                        set_text(tag, ItemKey::Year, y);
                    }
                }
                Err(_) => return Err(format!("\"{y}\" isn't a year")),
            }
        }
    }
    if let Some(n) = c.track {
        if n == 0 { tag.remove_track(); tag.remove_track_total() } else { tag.set_track(n) }
    }
    if let Some(n) = c.disc {
        if n == 0 { tag.remove_disk(); tag.remove_disk_total() } else { tag.set_disk(n) }
    }
    if let Some(v) = &c.series {
        set_text(tag, ItemKey::Movement, v);
        if v.trim().is_empty() {
            forget_custom(tag, super::scan::SERIES_TAGS);
        }
    }
    if let Some(v) = &c.series_part {
        let p = v.trim();
        if !p.is_empty() && p.parse::<u32>().is_err() {
            return Err(format!("\"{p}\" isn't a whole number"));
        }
        set_text(tag, ItemKey::MovementNumber, p);
        if p.is_empty() {
            forget_custom(tag, super::scan::SERIES_PART_TAGS);
        }
    }
    if let Some(on) = c.compilation {
        if on {
            tag.insert_text(ItemKey::FlagCompilation, "1".into());
        } else {
            tag.remove_key(&ItemKey::FlagCompilation);
        }
    }
    // Lofty's generic ID3 writer can flatten multi-value TCON frames.
    // Keep the list in a single frame using Trill's portable separator.
    if staged && tag.tag_type() == lofty::tag::TagType::Id3v2 && c.genre.is_none() {
        let values = super::scan::split_multi(tag.get_strings(&ItemKey::Genre));
        if values.len() > 1 {
            set_text(tag, ItemKey::Genre, &values.join("; "));
        }
    }
    if let Some(data)=analysis {
        use lofty::tag::{TagItem,ItemValue,TagType};
        let prefix=match tag.tag_type(){
            TagType::Mp4Ilst=>"----:com.apple.iTunes:",
            TagType::Id3v2|TagType::VorbisComments=>"",
            _=>return Err("No portable analysis tag support for this format".into()),
        };
        let json=serde_json::to_value(data).map_err(|e|e.to_string())?;
        for (key,v) in json.as_object().unwrap(){
            if v.is_null() || key=="bpm" || key=="moods"{continue}
            let suffix=match key.as_str(){"uuid"=>"ID".into(),"model"=>"ANALYSIS".into(),"audio_hash"=>"AUDIO_SHA256".into(),other=>other.to_ascii_uppercase()};
            let name=format!("{prefix}TRILL_{suffix}");
            let value=v.as_str().map(str::to_string).unwrap_or_else(||v.to_string());
            tag.retain(|item| !matches!(item.key(),ItemKey::Unknown(k) if k.eq_ignore_ascii_case(&name)));
            tag.insert_unchecked(TagItem::new(ItemKey::Unknown(name),ItemValue::Text(value)));
        }
        if !data.moods.is_empty() && tag.get_string(&ItemKey::Mood).is_none(){
            set_text(tag,ItemKey::Mood,&data.moods.join("; "));
        }
    }
    if !differs(&before, tag) {
        return Ok(false);
    }
    fit_id3v1(&mut tf);
    if staged {
        return tf.save_to_path(path,WriteOptions::default()).map(|_|true).map_err(|e|e.to_string());
    }
    save(&tf, path).map(|()| true)
}

/// A tag's contents, to tell whether an edit changed anything.
struct Snapshot {
    items: Vec<lofty::tag::TagItem>,
    pictures: Vec<Picture>,
}

impl Snapshot {
    fn of(tag: &Tag) -> Self {
        Snapshot { items: tag.items().cloned().collect(), pictures: tag.pictures().to_vec() }
    }
}

/// Did the tag change? (The order items are kept in doesn't count.)
fn differs(before: &Snapshot, tag: &Tag) -> bool {
    let items: Vec<&lofty::tag::TagItem> = tag.items().collect();
    items.len() != before.items.len()
        || !items.iter().all(|i| before.items.contains(i))
        || !before.items.iter().all(|i| items.contains(&i))
        || tag.pictures() != before.pictures.as_slice()
}

/// The hidden file a write goes to before it replaces `path` (the scanner
/// and the watcher skip names starting with a dot).
pub(crate) fn temp_path(path: &Path) -> PathBuf {
    path.with_file_name(format!(".{}.trill-tmp", name(path)))
}

/// Write the tagged file: read it once, change it in memory, write it to a
/// temporary file beside it with the same permissions and owner, sync, and
/// rename it into place.
fn save(tf: &lofty::file::TaggedFile, path: &Path) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: &dyn std::fmt::Display| {
        let e = e.to_string();
        format!("{}: it couldn't be saved ({})", name(path), disk_trouble(&e).unwrap_or(e))
    };
    let md = std::fs::metadata(path).map_err(|e| fail(&e))?;
    let mut buf = std::io::Cursor::new(std::fs::read(path).map_err(|e| fail(&e))?);
    tf.save_to(&mut buf, WriteOptions::default()).map_err(|e| fail(&e))?;
    let bytes = buf.into_inner();
    let tmp = temp_path(path);
    let _ = std::fs::remove_file(&tmp);
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&bytes)?;
        f.set_permissions(md.permissions())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // Only root can give a file away; keeping the group is enough otherwise.
            if std::os::unix::fs::fchown(&f, Some(md.uid()), Some(md.gid())).is_err() {
                let _ = std::os::unix::fs::fchown(&f, None, Some(md.gid()));
            }
        }
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = path.parent()
            && let Ok(d) = std::fs::File::open(dir)
        {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(&e));
    }
    remember_write(path);
    Ok(())
}

/// How long a write is remembered for the watcher.
const REMEMBER: std::time::Duration = std::time::Duration::from_secs(600);

struct Written {
    size: u64,
    modified: Option<std::time::SystemTime>,
    at: std::time::Instant,
}

static WRITES: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<PathBuf, Written>>> = std::sync::LazyLock::new(Default::default);

pub(crate) fn remember_write(path: &Path) {
    let Ok(md) = std::fs::metadata(path) else { return };
    let mut w = WRITES.lock();
    w.retain(|_, v| v.at.elapsed() < REMEMBER);
    w.insert(path.to_path_buf(), Written { size: md.len(), modified: md.modified().ok(), at: std::time::Instant::now() });
}

/// Is the file at `path` exactly as Trill last wrote it (recently)? Then a
/// change seen there was Trill's own, and the library already knows it.
pub fn is_own_write(path: &Path) -> bool {
    let w = WRITES.lock();
    let Some(v) = w.get(path) else { return false };
    v.at.elapsed() < REMEMBER
        && std::fs::metadata(path).is_ok_and(|md| md.len() == v.size && md.modified().ok() == v.modified)
}

/// Put cover art inside a file (for folders shared by several albums,
/// where a cover.jpg would belong to all of them).
pub fn embed_cover(path: &Path, jpeg: &[u8]) -> Result<bool, String> {
    let mut tf = open(path).map_err(|e| format!("{}: {e}", name(path)))?;
    if tf.primary_tag_mut().is_none() {
        let tt = tf.primary_tag_type();
        tf.insert_tag(Tag::new(tt));
    }
    let tag = tf.primary_tag_mut().ok_or("this file can't hold artwork")?;
    let before = Snapshot::of(tag);
    tag.remove_picture_type(PictureType::CoverFront);
    tag.push_picture(Picture::new_unchecked(PictureType::CoverFront, Some(MimeType::Jpeg), None, jpeg.to_vec()));
    if !differs(&before, tag) {
        return Ok(false);
    }
    fit_id3v1(&mut tf);
    save(&tf, path).map(|()| true)
}

/// Cut an ID3v1 tag's text to the bytes its fields hold, at a character
/// boundary. lofty 0.22 cuts them at a byte count itself and panics inside
/// an accent: a Latin-1 title read back as UTF-8 grows past 30 bytes.
fn fit_id3v1(tf: &mut lofty::file::TaggedFile) {
    use lofty::tag::{ItemValue, TagType};
    let Some(tag) = tf.tag_mut(TagType::Id3v1) else { return };
    for (key, max) in [(ItemKey::TrackTitle, 30), (ItemKey::TrackArtist, 30), (ItemKey::AlbumTitle, 30), (ItemKey::Year, 4), (ItemKey::Comment, 28)] {
        if let Some(v) = tag.get_string(&key).filter(|v| v.len() > max) {
            let cut = v[..v.floor_char_boundary(max)].to_string();
            tag.insert_unchecked(lofty::tag::TagItem::new(key, ItemValue::Text(cut)));
        }
    }
}

/// An image as JPEG (covers are saved as JPEG whatever was uploaded).
pub fn to_jpeg(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() > 16 << 20 {
        return Err("Cover images must be 16 MiB or smaller".into());
    }
    let (w, h) = crate::artfetch::dimensions(bytes).ok_or("That isn't a supported picture")?;
    if !crate::artfetch::safe_size(w, h) {
        return Err("Cover images must be at most 24 megapixels and 8192 pixels per side".into());
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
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
                    "SELECT EXISTS(SELECT 1 FROM albums WHERE id = ?1 AND dir_id IS NULL) OR EXISTS(SELECT 1 FROM tracks t WHERE t.album_id <> ?1 AND t.dir_id IN (SELECT dir_id FROM tracks WHERE album_id = ?1))",
                    [album],
                    |r| r.get::<_, bool>(0),
                )
            })
            .unwrap_or(true)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny FLAC: the marker, STREAMINFO, padding and some bytes standing
    /// in for audio.
    fn tiny_flac(path: &Path) {
        let mut b = b"fLaC".to_vec();
        b.extend_from_slice(&[0x00, 0, 0, 34]);
        let mut info = [0u8; 34];
        info[0..2].copy_from_slice(&4096u16.to_be_bytes());
        info[2..4].copy_from_slice(&4096u16.to_be_bytes());
        // 44100 Hz, 2 channels, 16 bits, no samples counted.
        let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36);
        info[10..18].copy_from_slice(&packed.to_be_bytes());
        b.extend_from_slice(&info);
        // A last PADDING block, as encoders leave.
        b.extend_from_slice(&[0x81, 0, 0, 16]);
        b.extend_from_slice(&[0u8; 16]);
        b.extend_from_slice(&[0xFF, 0xF8, 1, 2, 3, 4, 5, 6, 7, 8]);
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn writes_by_rename_and_skips_files_already_right() {
        let dir = std::env::temp_dir().join(format!("trill-tagedit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("01 Song.flac");
        tiny_flac(&path);
        let change = TagChanges { title: Some("New Title".into()), genre: Some("Jazz".into()), ..Default::default() };
        assert_eq!(write_tags(&path, &change), Ok(true));
        assert!(!temp_path(&path).exists());
        assert!(is_own_write(&path));
        let tf = lofty::read_from_path(&path).unwrap();
        assert_eq!(tf.primary_tag().and_then(|t| t.title()).as_deref(), Some("New Title"));
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.ends_with(&[0xFF, 0xF8, 1, 2, 3, 4, 5, 6, 7, 8]), "the audio is kept");
        // The same change again leaves the file alone.
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(write_tags(&path, &change), Ok(false));
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
        // Something else changing the file makes it not ours any more.
        std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, b"x")).unwrap();
        assert!(!is_own_write(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An MP3 with an ID3v1 tag whose Latin-1 title fills all 30 bytes and
    /// has accents, so read back as UTF-8 it is longer than 30 bytes.
    #[test]
    fn writes_mp3s_with_accented_id3v1_titles() {
        let dir = std::env::temp_dir().join(format!("trill-tagedit-v1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("3-09 Etude.mp3");
        let mut b = Vec::new();
        for _ in 0..4 {
            // MPEG-1 layer III, 128 kbit/s, 44.1 kHz: 417-byte frames.
            b.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
            b.extend_from_slice(&[0; 413]);
        }
        let title: Vec<u8> = "Étude pour les Notes Répétées, L. 136".chars().map(|c| c as u8).take(30).collect();
        let mut v1 = b"TAG".to_vec();
        v1.extend_from_slice(&title);
        v1.extend_from_slice(&[0; 30 + 30 + 4 + 30]);
        v1.push(255);
        b.extend_from_slice(&v1);
        std::fs::write(&path, &b).unwrap();
        let change = TagChanges { genre: Some("Classical".into()), ..Default::default() };
        assert_eq!(write_tags(&path, &change), Ok(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
