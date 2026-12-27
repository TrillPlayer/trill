//! Lazy artwork lookup (folder images, then embedded) with on-disk resize cache.

use super::*;
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;

const MAX_ART_BYTES: usize = 16 << 20;

fn read_cover(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_ART_BYTES as u64 { return None; }
    let mut bytes = Vec::new();
    file.take(MAX_ART_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= MAX_ART_BYTES).then_some(bytes)
}

const FOLDER_NAMES: &[&str] = &["cover", "folder", "front", "albumart", "album", "albumartsmall", "thumb"];

/// The folder's cover image. Names rank as in FOLDER_NAMES; between images
/// of the same name (cover.jpg and cover.png), the newest wins, so a cover
/// just saved from the web UI replaces whatever was there.
fn folder_image(dir: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(usize, std::time::SystemTime, PathBuf)> = None;
    let mut any: Option<PathBuf> = None;
    for e in rd.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_file()) { continue; }
        let p = e.path();
        let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()) else { continue };
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
            continue;
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        if let Some(rank) = FOLDER_NAMES.iter().position(|n| *n == stem) {
            let modified = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().map(|(r, m, _)| rank < *r || (rank == *r && modified > *m)).unwrap_or(true) {
                best = Some((rank, modified, p));
            }
        } else if any.is_none() {
            any = Some(p);
        }
    }
    best.map(|b| b.2).or(any)
}

/// Original artwork bytes for a track: (bytes, mime).
pub fn original(lib: &Library, track: TrackId) -> Option<(Vec<u8>, &'static str)> {
    // Folder art (track dir, then album root dir)
    let t = lib.track(track)?;
    let path = t.path.clone();
    let mut dirs = vec![path.parent()?.to_path_buf()];
    if let Some(d) = t.album_id.and_then(|a| lib.album(a)).and_then(|a| a.dir_id).and_then(|d| lib.dir(d)) {
        if !dirs.contains(&d.path) {
            dirs.push(d.path);
        }
    }
    for d in &dirs {
        // A cover just chosen, on its way to the folder.
        if let Some(bytes) = coverqueue::waiting(lib, &d.join("cover.jpg")) {
            return Some((bytes, "image/jpeg"));
        }
        if let Some(img) = folder_image(d)
            && let Some(bytes) = read_cover(&img) {
                let mime = if img.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("png")).unwrap_or(false) {
                    "image/png"
                } else {
                    "image/jpeg"
                };
                return Some((bytes, mime));
            }
    }
    if let Some(bytes) = coverqueue::waiting(lib, &path) {
        return Some((bytes, "image/jpeg"));
    }
    // Embedded art
    let tf = Probe::open(&path).ok()?.options(ParseOptions::new().read_properties(false)).read().ok()?;
    let mut pics: Vec<&lofty::picture::Picture> = tf.tags().iter().flat_map(|t| t.pictures()).collect();
    pics.sort_by_key(|p| if p.pic_type() == PictureType::CoverFront { 0 } else { 1 });
    let p = pics.first()?;
    if p.data().len() > MAX_ART_BYTES { return None; }
    let data = p.data().to_vec();
    let mime = if data.starts_with(b"\x89PNG") { "image/png" } else { "image/jpeg" };
    Some((data, mime))
}

/// Decode an image, using JPEG DCT scaling (1/2, 1/4, 1/8) so huge covers are
/// never materialised at full size when a thumbnail is wanted.
pub(crate) fn decode_scaled(bytes: &[u8], w: u32, h: u32) -> Option<image::DynamicImage> {
    let (width, height) = crate::artfetch::dimensions(bytes)?;
    if !crate::artfetch::safe_size(width, height) { return None; }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_max_decoding_buffer_size(96 << 20);
        if dec.read_info().is_ok() {
            let _ = dec.scale(w.min(u16::MAX as u32) as u16, h.min(u16::MAX as u32) as u16);
            if let (Ok(px), Some(info)) = (dec.decode(), dec.info()) {
                let (iw, ih) = (info.width as u32, info.height as u32);
                use jpeg_decoder::PixelFormat::*;
                let img = match info.pixel_format {
                    RGB24 => image::RgbImage::from_raw(iw, ih, px).map(image::DynamicImage::ImageRgb8),
                    L8 => image::GrayImage::from_raw(iw, ih, px).map(image::DynamicImage::ImageLuma8),
                    CMYK32 => {
                        let rgb: Vec<u8> = px
                            .chunks_exact(4)
                            .flat_map(|c| {
                                let k = c[3] as u32;
                                [(c[0] as u32 * k / 255) as u8, (c[1] as u32 * k / 255) as u8, (c[2] as u32 * k / 255) as u8]
                            })
                            .collect();
                        image::RgbImage::from_raw(iw, ih, rgb).map(image::DynamicImage::ImageRgb8)
                    }
                    L16 => None,
                };
                if img.is_some() {
                    return img;
                }
            }
        }
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    reader.decode().ok()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub w: u32,
    pub h: u32,
    pub png: bool,
}

/// Parse LMS-style artwork file names: `cover.jpg`, `cover_300x300_m.jpg`,
/// `cover_150x150_o`, `thumb.png`, `cover_100.jpg`.
pub fn parse_spec(name: &str) -> Spec {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, e),
        None => (name, ""),
    };
    let png = ext.eq_ignore_ascii_case("png");
    let mut spec = Spec { w: 0, h: 0, png };
    let mut parts = stem.split('_').skip(1);
    if let Some(sz) = parts.next() {
        let mut it = sz.split('x');
        let w = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let h = it.next().and_then(|v| v.parse().ok()).unwrap_or(w);
        spec.w = w.min(2000);
        spec.h = h.min(2000);
    }
    spec
}

fn artwork_key(lib: &Library, t: &TrackInfo) -> String {
    let id = t.album_id.unwrap_or(0);
    // Batch edits can give every singleton the same modification time.
    if t.album == "Singletons" && lib.album(id).is_some_and(|a| a.dir_id.is_none()) {
        format!("{id}_track_{}", t.id)
    } else {
        id.to_string()
    }
}

/// Counts covers changed. Held while a resized copy is saved, so one made
/// from the old cover can't be saved after `forget` cleared them.
static CHANGES: Mutex<u64> = Mutex::new(0);

/// Drop the resized copies of an album's cover, after it has changed.
pub fn forget(cache_dir: &Path, album: AlbumId) {
    let mut changes = CHANGES.lock();
    *changes += 1;
    let prefix = format!("{album}_");
    for e in std::fs::read_dir(cache_dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Fetch artwork, resized per spec, using `cache_dir` for resized results.
/// The cover at this size if it has been resized before (or the original,
/// which needs no resizing): what `get` returns without decoding anything.
pub fn cached(lib: &Library, track: TrackId, spec: Spec, cache_dir: &Path) -> Option<(Vec<u8>, &'static str)> {
    if spec.w == 0 {
        return None;
    }
    let t = lib.track(track)?;
    let ext = if spec.png { "png" } else { "jpg" };
    let cache = cache_dir.join(format!("{}_{}_{}x{}.{}", artwork_key(lib, &t), t.mtime, spec.w, spec.h, ext));
    read_cover(&cache).map(|b| (b, if spec.png { "image/png" } else { "image/jpeg" }))
}

pub fn get(lib: &Library, track: TrackId, spec: Spec, cache_dir: &Path) -> Option<(Vec<u8>, &'static str)> {
    let t = lib.track(track)?;
    let album_key = artwork_key(lib, &t);
    if spec.w == 0 {
        return original(lib, track);
    }
    let ext = if spec.png { "png" } else { "jpg" };
    let cache = cache_dir.join(format!("{}_{}_{}x{}.{}", album_key, t.mtime, spec.w, spec.h, ext));
    if let Some(b) = read_cover(&cache) {
        return Some((b, if spec.png { "image/png" } else { "image/jpeg" }));
    }
    let changes = *CHANGES.lock();
    let (orig, _) = original(lib, track)?;
    let img = decode_scaled(&orig, spec.w, spec.h.max(1))?;
    let (ow, oh) = (img.width(), img.height());
    let out_img = if ow > spec.w || oh > spec.h {
        // Integer area-averaging: good quality when shrinking, no float buffers.
        img.thumbnail(spec.w, spec.h.max(1))
    } else {
        img
    };
    let mut buf = std::io::Cursor::new(Vec::new());
    if spec.png {
        out_img.write_to(&mut buf, image::ImageFormat::Png).ok()?;
    } else {
        let rgb = out_img.to_rgb8();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 85);
        rgb.write_with_encoder(enc).ok()?;
    }
    let bytes = buf.into_inner();
    let _ = std::fs::create_dir_all(cache_dir);
    let now = CHANGES.lock();
    if *now == changes {
        let _ = std::fs::write(&cache, &bytes);
    }
    drop(now);
    Some((bytes, if spec.png { "image/png" } else { "image/jpeg" }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newest_cover_of_the_same_name_wins() {
        let dir = std::env::temp_dir().join(crate::security::random_hex(16));
        std::fs::create_dir(&dir).unwrap();
        let (png, jpg, folder) = (dir.join("cover.png"), dir.join("cover.jpg"), dir.join("folder.jpg"));
        for p in [&png, &jpg, &folder] {
            std::fs::write(p, b"x").unwrap();
        }
        let at = |p: &Path, secs| std::fs::File::options().write(true).open(p).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        at(&png, 2_000);
        at(&jpg, 1_000);
        at(&folder, 3_000);
        assert_eq!(folder_image(&dir), Some(png.clone()));
        at(&jpg, 4_000);
        assert_eq!(folder_image(&dir), Some(jpg.clone()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn rejects_oversized_and_linked_covers() {
        let dir = std::env::temp_dir().join(crate::security::random_hex(16));
        std::fs::create_dir(&dir).unwrap();
        let cover = dir.join("cover.jpg");
        let link = dir.join("link.jpg");
        let fh = std::fs::File::create_new(&cover).unwrap();
        std::os::unix::fs::symlink(&cover, &link).unwrap();
        assert!(read_cover(&link).is_none());
        fh.set_len(MAX_ART_BYTES as u64 + 1).unwrap();
        assert!(read_cover(&cover).is_none());
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!crate::artfetch::safe_size(8192, 8192));
        assert!(crate::artfetch::safe_size(3000, 3000));
    }

    #[test]
    fn spec() {
        assert_eq!(parse_spec("cover.jpg"), Spec { w: 0, h: 0, png: false });
        assert_eq!(parse_spec("cover_300x300_m.jpg"), Spec { w: 300, h: 300, png: false });
        assert_eq!(parse_spec("cover_150x150_o"), Spec { w: 150, h: 150, png: false });
        assert_eq!(parse_spec("cover_100.png"), Spec { w: 100, h: 100, png: true });
    }
}
