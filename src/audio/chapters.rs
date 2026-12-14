//! MP4 box reading in the worker: the edit list that says how much
//! encoder delay to skip.

use std::io::{self, Read, Seek, SeekFrom};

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_mp4_boxes_end_quietly() {
        for data in [vec![0u8; 3], b"\x00\x00\x00\x01moov\xff\xff\xff\xff\xff\xff\xff\xff".to_vec(), b"\x00\x00\x00\x10moov\x00\x00\x00\x08udta".to_vec()] {
            let _ = mp4_edit(&mut std::io::Cursor::new(data));
        }
    }
}
