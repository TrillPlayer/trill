//! Chapter marks: read from a file and written into a converted one, so a
//! Medic conversion keeps an audiobook's chapters.
//!
//! - MP4 (m4a, m4b): Nero `chpl` chapters, or a QuickTime chapter text
//!   track. Parsed in the sandboxed worker (`Output::Chapters`).
//! - MP3: ID3v2 `CHAP` frames (with a `CTOC` when written).
//! - FLAC and Ogg: `CHAPTER001=00:00:00.000` and `CHAPTER001NAME` comments.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    /// Milliseconds.
    pub start: u64,
    pub end: u64,
}

const MAX_CHAPTERS: usize = 4096;

/// Chapters, with each end filled from the next start (or the length).
fn finish(mut list: Vec<(u64, String)>, duration_ms: u64) -> Vec<Chapter> {
    list.sort_by_key(|c| c.0);
    let starts: Vec<u64> = list.iter().map(|c| c.0).collect();
    list.into_iter()
        .enumerate()
        .map(|(i, (start, title))| Chapter { title, start, end: starts.get(i + 1).copied().unwrap_or(duration_ms.max(start)) })
        .collect()
}

pub fn is_mp4(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "m4a" | "m4b" | "mp4" | "mov"))
}

/// A file's chapters. MP4 is parsed by the sandboxed worker.
pub fn read(path: &Path) -> io::Result<Vec<Chapter>> {
    if is_mp4(path) {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
        let job = super::job::Job { input: super::job::Input::File { ext }, output: super::job::Output::Chapters, seek_ms: 0, sound: None, strict: false };
        let out = super::job::run_to_end(&job, path, 4 << 20)?;
        return serde_json::from_slice(&out).map_err(io::Error::other);
    }
    let file = match lofty::read_from_path(path) {
        Ok(file) => file,
        Err(_) => return Ok(vec![]),
    };
    let duration = lofty::file::AudioFile::properties(&file).duration().as_millis() as u64;
    let mut list = vec![];
    if let Some(id3) = read_id3(path) {
        for frame in &id3 {
            if let lofty::id3::v2::Frame::Binary(b) = frame
                && b.id().as_str() == "CHAP"
                && let Some(c) = parse_chap(&b.data, id3.original_version())
            {
                list.push(c);
            }
        }
        if !list.is_empty() {
            list.sort_by_key(|c: &Chapter| c.start);
            list.truncate(MAX_CHAPTERS);
            return Ok(list);
        }
    }
    if let Some(comments) = vorbis(path) {
        let mut found = vec![];
        for (key, value) in comments.items() {
            let key = key.to_ascii_uppercase();
            let Some(n) = key.strip_prefix("CHAPTER").filter(|n| n.len() == 3 && n.bytes().all(|b| b.is_ascii_digit())) else { continue };
            let Some(start) = parse_time(value) else { continue };
            let name = format!("CHAPTER{n}NAME");
            let title = comments.items().find(|(k, _)| k.eq_ignore_ascii_case(&name)).map_or("", |(_, v)| v).to_string();
            found.push((start, title));
            if found.len() >= MAX_CHAPTERS {
                break;
            }
        }
        if !found.is_empty() {
            return Ok(finish(found, duration));
        }
    }
    Ok(list)
}

fn vorbis(path: &Path) -> Option<lofty::ogg::VorbisComments> {
    use lofty::file::AudioFile;
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    let mut f = std::fs::File::open(path).ok()?;
    let options = lofty::config::ParseOptions::new();
    match ext.as_str() {
        "flac" => lofty::flac::FlacFile::read_from(&mut f, options).ok()?.remove_vorbis_comments(),
        "ogg" | "oga" => lofty::ogg::VorbisFile::read_from(&mut f, options).ok().map(|mut v| std::mem::take(v.vorbis_comments_mut())),
        "opus" => lofty::ogg::OpusFile::read_from(&mut f, options).ok().map(|mut v| std::mem::take(v.vorbis_comments_mut())),
        _ => None,
    }
}

fn read_id3(path: &Path) -> Option<lofty::id3::v2::Id3v2Tag> {
    use lofty::file::AudioFile;
    let ext = path.extension().and_then(|e| e.to_str())?.to_ascii_lowercase();
    if ext != "mp3" {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let mut mp3 = lofty::mpeg::MpegFile::read_from(&mut f, lofty::config::ParseOptions::new()).ok()?;
    mp3.remove_id3v2()
}

/// `HH:MM:SS.mmm`.
fn parse_time(s: &str) -> Option<u64> {
    let mut parts = s.trim().split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    let (h, m): (u64, u64) = (h.parse().ok()?, m.parse().ok()?);
    let sec: f64 = sec.parse().ok().filter(|v: &f64| v.is_finite() && *v >= 0.0 && *v < 60.0)?;
    Some(h.checked_mul(3_600_000)?.checked_add(m.checked_mul(60_000)?)?.checked_add((sec * 1000.0).round() as u64)?)
}

fn format_time(ms: u64) -> String {
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// An ID3v2 `CHAP` frame's body: element ID, times, offsets, then sub-frames
/// (the title is `TIT2`).
fn parse_chap(data: &[u8], version: lofty::id3::v2::Id3v2Version) -> Option<Chapter> {
    let id_end = data.iter().position(|&b| b == 0)?;
    let rest = data.get(id_end + 1..)?;
    let start = u32::from_be_bytes(rest.get(0..4)?.try_into().ok()?) as u64;
    let end = u32::from_be_bytes(rest.get(4..8)?.try_into().ok()?) as u64;
    let mut sub = rest.get(16..)?;
    let mut title = String::new();
    while sub.len() >= 10 {
        let raw = u32::from_be_bytes(sub[4..8].try_into().ok()?);
        let size = if version == lofty::id3::v2::Id3v2Version::V4 {
            ((raw >> 24 & 0x7f) << 21 | (raw >> 16 & 0x7f) << 14 | (raw >> 8 & 0x7f) << 7 | (raw & 0x7f)) as usize
        } else {
            raw as usize
        };
        let body = sub.get(10..10 + size)?;
        if &sub[..4] == b"TIT2" && !body.is_empty() {
            title = text(body[0], &body[1..]);
        }
        sub = &sub[10 + size..];
    }
    Some(Chapter { title, start, end })
}

fn text(encoding: u8, b: &[u8]) -> String {
    match encoding {
        1 | 2 => {
            let (be, b) = match b {
                [0xfe, 0xff, rest @ ..] => (true, rest),
                [0xff, 0xfe, rest @ ..] => (false, rest),
                _ => (encoding == 2, b),
            };
            let units: Vec<u16> = b.chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
            String::from_utf16_lossy(&units)
        }
        3 => String::from_utf8_lossy(b).into_owned(),
        _ => b.iter().map(|&c| c as char).collect(),
    }
    .trim_end_matches('\0')
    .to_string()
}

/// Write chapters into a converted file: ID3v2 `CHAP` and `CTOC` frames for
/// MP3, comments for FLAC.
pub fn write(path: &Path, chapters: &[Chapter]) -> io::Result<()> {
    if chapters.is_empty() {
        return Ok(());
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "mp3" => write_id3(path, chapters),
        "flac" => write_flac(path, chapters),
        _ => Err(io::Error::other("Can't write chapters into this format")),
    }
}

fn write_id3(path: &Path, chapters: &[Chapter]) -> io::Result<()> {
    use lofty::config::WriteOptions;
    use lofty::id3::v2::{BinaryFrame, Frame, FrameId, Id3v2Tag};
    use lofty::tag::TagExt;
    let mut tag = read_id3(path).unwrap_or_else(Id3v2Tag::new);
    let mut ids = vec![];
    for (i, c) in chapters.iter().enumerate() {
        let id = format!("ch{i}");
        let mut data = id.as_bytes().to_vec();
        data.push(0);
        data.extend((c.start as u32).to_be_bytes());
        data.extend((c.end as u32).to_be_bytes());
        data.extend([0xff; 8]);
        // TIT2 sub-frame in UTF-8, ID3v2.4 synchsafe size.
        let mut body = vec![3];
        body.extend(c.title.as_bytes());
        let n = body.len() as u32;
        data.extend(b"TIT2");
        data.extend([(n >> 21 & 0x7f) as u8, (n >> 14 & 0x7f) as u8, (n >> 7 & 0x7f) as u8, (n & 0x7f) as u8, 0, 0]);
        data.extend(body);
        tag.insert(Frame::Binary(BinaryFrame::new(FrameId::Valid("CHAP".into()), data)));
        ids.push(id);
    }
    let mut toc = b"toc\0".to_vec();
    toc.push(0x03); // top-level, ordered
    toc.push(ids.len().min(255) as u8);
    for id in ids.iter().take(255) {
        toc.extend(id.as_bytes());
        toc.push(0);
    }
    tag.insert(Frame::Binary(BinaryFrame::new(FrameId::Valid("CTOC".into()), toc)));
    tag.save_to_path(path, WriteOptions::default()).map_err(io::Error::other)
}

fn write_flac(path: &Path, chapters: &[Chapter]) -> io::Result<()> {
    use lofty::file::AudioFile;
    let mut file = {
        let mut f = std::fs::File::open(path)?;
        lofty::flac::FlacFile::read_from(&mut f, lofty::config::ParseOptions::new()).map_err(io::Error::other)?
    };
    if file.vorbis_comments().is_none() {
        file.set_vorbis_comments(lofty::ogg::VorbisComments::default());
    }
    let tag = file.vorbis_comments_mut().unwrap();
    for (i, c) in chapters.iter().enumerate() {
        let n = format!("CHAPTER{:03}", i + 1);
        tag.push(n.clone(), format_time(c.start));
        tag.push(format!("{n}NAME"), c.title.clone());
    }
    file.save_to_path(path, lofty::config::WriteOptions::default()).map_err(io::Error::other)
}

// ---------------------------------------------------------------------------
// MP4, in the worker.
// ---------------------------------------------------------------------------

struct Atom {
    kind: [u8; 4],
    /// Where the body starts and ends.
    start: u64,
    end: u64,
}

fn atoms<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> io::Result<Vec<Atom>> {
    let mut out = vec![];
    let mut pos = start;
    while pos + 8 <= end && out.len() < 4096 {
        r.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 8];
        r.read_exact(&mut h)?;
        let mut size = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let mut header = 8;
        if size == 1 {
            let mut big = [0u8; 8];
            r.read_exact(&mut big)?;
            size = u64::from_be_bytes(big);
            header = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header || pos + size > end {
            break;
        }
        out.push(Atom { kind: h[4..8].try_into().unwrap(), start: pos + header, end: pos + size });
        pos += size;
    }
    Ok(out)
}

fn child<R: Read + Seek>(r: &mut R, parent: &Atom, kind: &[u8; 4]) -> io::Result<Option<Atom>> {
    Ok(atoms(r, parent.start, parent.end)?.into_iter().find(|a| &a.kind == kind))
}

fn body<R: Read + Seek>(r: &mut R, atom: &Atom, max: u64) -> io::Result<Vec<u8>> {
    let len = atom.end - atom.start;
    if len > max {
        return Err(io::Error::other("MP4 box too large"));
    }
    let mut b = vec![0; len as usize];
    r.seek(SeekFrom::Start(atom.start))?;
    r.read_exact(&mut b)?;
    Ok(b)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// (timescale, duration) from an `mvhd` or `mdhd`.
fn header_time(b: &[u8]) -> Option<(u64, u64)> {
    if b.first()? == &1 {
        Some((be32(b, 20)? as u64, be64(b, 24)?))
    } else {
        Some((be32(b, 12)? as u64, be32(b, 16)? as u64))
    }
}

/// The first audio track's edit: how many samples of encoder delay to skip
/// (in the track's timescale), and how long to play (in seconds), from an
/// `elst`. Fragmented files keep it in the `moov` too.
pub fn mp4_edit<R: Read + Seek>(r: &mut R) -> io::Result<Option<(u64, f64)>> {
    let end = r.seek(SeekFrom::End(0))?;
    let Some(moov) = atoms(r, 0, end)?.into_iter().find(|a| &a.kind == b"moov") else { return Ok(None) };
    let Some(mvhd) = child(r, &moov, b"mvhd")? else { return Ok(None) };
    let Some((movie_scale, _)) = header_time(&body(r, &mvhd, 4096)?).filter(|t| t.0 > 0) else { return Ok(None) };
    for trak in atoms(r, moov.start, moov.end)?.into_iter().filter(|a| &a.kind == b"trak") {
        let Some(mdia) = child(r, &trak, b"mdia")? else { continue };
        let Some(hdlr) = child(r, &mdia, b"hdlr")? else { continue };
        if body(r, &hdlr, 4096)?.get(8..12) != Some(b"soun") {
            continue;
        }
        let Some(edts) = child(r, &trak, b"edts")? else { return Ok(None) };
        let Some(elst) = child(r, &edts, b"elst")? else { return Ok(None) };
        let b = body(r, &elst, 1 << 16)?;
        // One edit only: anything fancier isn't encoder delay.
        if be32(&b, 4) != Some(1) {
            return Ok(None);
        }
        let (duration, media_time) = if b.first() == Some(&1) {
            (be64(&b, 8), be64(&b, 16).map(|t| t as i64))
        } else {
            (be32(&b, 8).map(u64::from), be32(&b, 12).map(|t| t as i32 as i64))
        };
        return Ok(match (duration, media_time) {
            (Some(d), Some(t)) if t >= 0 => Some((t as u64, d as f64 / movie_scale as f64)),
            _ => None,
        });
    }
    Ok(None)
}

pub fn mp4<R: Read + Seek>(r: &mut R) -> io::Result<Vec<Chapter>> {
    let end = r.seek(SeekFrom::End(0))?;
    let Some(moov) = atoms(r, 0, end)?.into_iter().find(|a| &a.kind == b"moov") else { return Ok(vec![]) };
    let duration = match child(r, &moov, b"mvhd")? {
        Some(mvhd) => header_time(&body(r, &mvhd, 4096)?).filter(|t| t.0 > 0).map_or(0, |(scale, d)| d.saturating_mul(1000) / scale),
        None => 0,
    };
    // Nero chapters: moov/udta/chpl.
    if let Some(udta) = child(r, &moov, b"udta")?
        && let Some(chpl) = child(r, &udta, b"chpl")?
    {
        let b = body(r, &chpl, 1 << 20)?;
        let mut at = if b.first() == Some(&1) { 9 } else { 5 };
        let count = *b.get(at - 1).unwrap_or(&0) as usize;
        let mut list = vec![];
        for _ in 0..count {
            let (Some(start), Some(&len)) = (be64(&b, at), b.get(at + 8)) else { break };
            let Some(title) = b.get(at + 9..at + 9 + len as usize) else { break };
            list.push((start / 10_000, String::from_utf8_lossy(title).into_owned()));
            at += 9 + len as usize;
        }
        if !list.is_empty() {
            return Ok(finish(list, duration));
        }
    }
    // QuickTime chapters: a text track named by another track's tref/chap.
    let traks: Vec<Atom> = atoms(r, moov.start, moov.end)?.into_iter().filter(|a| &a.kind == b"trak").collect();
    let mut chapter_track = None;
    for trak in &traks {
        if let Some(tref) = child(r, trak, b"tref")?
            && let Some(chap) = child(r, &tref, b"chap")?
        {
            chapter_track = be32(&body(r, &chap, 1024)?, 0);
        }
    }
    let Some(wanted) = chapter_track else { return Ok(vec![]) };
    for trak in &traks {
        let Some(tkhd) = child(r, trak, b"tkhd")? else { continue };
        let t = body(r, &tkhd, 4096)?;
        let id = if t.first() == Some(&1) { be32(&t, 20) } else { be32(&t, 12) };
        if id != Some(wanted) {
            continue;
        }
        return text_track(r, trak, duration);
    }
    Ok(vec![])
}

fn text_track<R: Read + Seek>(r: &mut R, trak: &Atom, duration: u64) -> io::Result<Vec<Chapter>> {
    let none = || io::Error::other("incomplete chapter track");
    let mdia = child(r, trak, b"mdia")?.ok_or_else(none)?;
    let mdhd = child(r, &mdia, b"mdhd")?.ok_or_else(none)?;
    let (scale, _) = header_time(&body(r, &mdhd, 4096)?).filter(|t| t.0 > 0).ok_or_else(none)?;
    let minf = child(r, &mdia, b"minf")?.ok_or_else(none)?;
    let stbl = child(r, &minf, b"stbl")?.ok_or_else(none)?;
    let table = |r: &mut R, kind: &[u8; 4]| -> io::Result<Option<Vec<u8>>> {
        Ok(match child(r, &stbl, kind)? {
            Some(a) => Some(body(r, &a, 1 << 20)?),
            None => None,
        })
    };
    let stts = table(r, b"stts")?.ok_or_else(none)?;
    let stsz = table(r, b"stsz")?.ok_or_else(none)?;
    let stsc = table(r, b"stsc")?.ok_or_else(none)?;
    let offsets: Vec<u64> = if let Some(stco) = table(r, b"stco")? {
        (0..be32(&stco, 4).unwrap_or(0).min(MAX_CHAPTERS as u32) as usize).filter_map(|i| be32(&stco, 8 + 4 * i).map(u64::from)).collect()
    } else if let Some(co64) = table(r, b"co64")? {
        (0..be32(&co64, 4).unwrap_or(0).min(MAX_CHAPTERS as u32) as usize).filter_map(|i| be64(&co64, 8 + 8 * i)).collect()
    } else {
        return Err(none());
    };
    // Sample times, sizes and chunk positions.
    let mut times = vec![];
    let mut t = 0u64;
    for i in 0..be32(&stts, 4).unwrap_or(0) as usize {
        let (Some(count), Some(delta)) = (be32(&stts, 8 + 8 * i), be32(&stts, 12 + 8 * i)) else { break };
        for _ in 0..count {
            if times.len() >= MAX_CHAPTERS {
                break;
            }
            times.push(t);
            t += delta as u64;
        }
    }
    let fixed = be32(&stsz, 4).unwrap_or(0);
    let count = (be32(&stsz, 8).unwrap_or(0) as usize).min(times.len());
    let sizes: Vec<u32> = (0..count).map(|i| if fixed > 0 { Some(fixed) } else { be32(&stsz, 12 + 4 * i) }).collect::<Option<_>>().ok_or_else(none)?;
    let runs: Vec<(u32, u32)> = (0..be32(&stsc, 4).unwrap_or(0) as usize).filter_map(|i| Some((be32(&stsc, 8 + 12 * i)?, be32(&stsc, 12 + 12 * i)?))).collect();
    let mut list = vec![];
    let mut sample = 0usize;
    for (chunk, &offset) in offsets.iter().enumerate() {
        let per = runs.iter().rev().find(|(first, _)| *first as usize <= chunk + 1).map_or(1, |r| r.1) as usize;
        let mut pos = offset;
        for _ in 0..per {
            if sample >= count {
                break;
            }
            let size = sizes[sample] as u64;
            if size >= 2 && size < 4096 {
                let mut b = vec![0; size as usize];
                r.seek(SeekFrom::Start(pos))?;
                r.read_exact(&mut b)?;
                let len = (u16::from_be_bytes([b[0], b[1]]) as usize).min(b.len() - 2);
                list.push((times[sample] * 1000 / scale, String::from_utf8_lossy(&b[2..2 + len]).into_owned()));
            }
            pos += size;
            sample += 1;
        }
    }
    Ok(finish(list, duration))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_round_trip() {
        assert_eq!(parse_time("01:02:03.456"), Some(3_723_456));
        assert_eq!(format_time(3_723_456), "01:02:03.456");
        assert_eq!(parse_time("1:2"), None);
        assert_eq!(parse_time("00:00:61.000"), None);
    }

    #[test]
    fn ends_follow_the_next_start() {
        let list = finish(vec![(5000, "Two".into()), (0, "One".into())], 9000);
        assert_eq!(list, vec![
            Chapter { title: "One".into(), start: 0, end: 5000 },
            Chapter { title: "Two".into(), start: 5000, end: 9000 },
        ]);
    }

    #[test]
    fn hostile_mp4_boxes_end_quietly() {
        for data in [vec![0u8; 3], b"\x00\x00\x00\x01moov\xff\xff\xff\xff\xff\xff\xff\xff".to_vec(), b"\x00\x00\x00\x10moov\x00\x00\x00\x08udta".to_vec()] {
            let _ = mp4(&mut std::io::Cursor::new(data));
        }
    }
}

#[cfg(test)]
mod fixtures {
    /// `TRILL_CHAPTER_FILES=a.m4b:b.mp3 TRILL_CHAPTER_TARGETS=c.mp3:d.flac cargo test chapter_fixtures -- --ignored`
    #[test]
    #[ignore = "needs chapter fixtures and a built target/debug/trill"]
    fn chapter_fixtures() {
        let _ = crate::media_worker::configure_workers(false);
        let files = std::env::var("TRILL_CHAPTER_FILES").unwrap();
        for f in files.split(':') {
            let path = std::path::Path::new(f);
            let list = super::read(path).unwrap();
            eprintln!("{f}: {} chapters, {:?}", list.len(), &list[..list.len().min(4)]);
            assert!(!list.is_empty(), "{f}");
            for ext in ["mp3", "flac"] {
                let out = std::env::temp_dir().join(format!("trill-chapters-{}.{ext}", crate::security::random_hex(6)));
                let targets = std::env::var("TRILL_CHAPTER_TARGETS").unwrap();
                std::fs::copy(targets.split(':').find(|f| f.ends_with(ext)).unwrap(), &out).unwrap();
                strip(&out);
                assert!(super::read(&out).unwrap().is_empty());
                super::write(&out, &list).unwrap();
                let back = super::read(&out).unwrap();
                eprintln!("  -> {ext}: {} chapters", back.len());
                // The last chapter ends where the test file does.
                let key = |l: &[super::Chapter]| l.iter().map(|c| (c.title.clone(), c.start)).collect::<Vec<_>>();
                assert_eq!(key(&back), key(&list));
                if std::env::var_os("TRILL_CHAPTER_KEEP").is_none() {
                    std::fs::remove_file(out).unwrap();
                }
            }
        }
    }

    fn strip(path: &std::path::Path) {
        use lofty::file::TaggedFileExt;
        use lofty::tag::TagExt;
        let file = lofty::read_from_path(path).unwrap();
        for tag in file.tags() {
            tag.remove_from_path(path).unwrap();
        }
    }
}
