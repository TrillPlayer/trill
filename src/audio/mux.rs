//! Small muxers for keeping a plugin song in the library without
//! re-encoding: AAC into a plain (unfragmented) MP4 with its index first,
//! and Opus from WebM into Ogg. Tags and the cover go in afterwards with
//! lofty.

/// AAC access units with their durations (in `timescale` units).
pub struct Mp4Audio {
    pub asc: Vec<u8>,
    pub timescale: u32,
    pub channels: u16,
    pub rate: u32,
    pub packets: Vec<(Vec<u8>, u32)>,
    /// Encoder delay to skip and how long to play, both in `timescale`
    /// units, as the source's edit list gave them.
    pub edit: Option<(u32, u32)>,
}

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend(((body.len() + 8) as u32).to_be_bytes());
    out.extend(kind);
    out.extend(body);
    out
}

fn full(kind: &[u8; 4], version_flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = version_flags.to_be_bytes().to_vec();
    b.extend(body);
    atom(kind, &b)
}

fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    // Four-byte length form, as most muxers write it.
    let n = body.len() as u32;
    let mut out = vec![tag, 0x80 | (n >> 21 & 0x7f) as u8, 0x80 | (n >> 14 & 0x7f) as u8, 0x80 | (n >> 7 & 0x7f) as u8, (n & 0x7f) as u8];
    out.extend(body);
    out
}

impl Mp4Audio {
    pub fn write(&self) -> Result<Vec<u8>, &'static str> {
        if self.packets.is_empty() || self.timescale == 0 || self.asc.is_empty() || self.asc.len() > 64 {
            return Err("no audio to keep");
        }
        let total: u64 = self.packets.iter().map(|p| p.1 as u64).sum();
        let data: usize = self.packets.iter().map(|p| p.0.len()).sum();
        if total > u32::MAX as u64 || data > (1 << 31) {
            return Err("song too long");
        }
        let (media, count) = (total as u32, self.packets.len() as u32);
        let duration = self.edit.map_or(media, |e| e.1);
        let ftyp = atom(b"ftyp", b"M4A \x00\x00\x02\x00M4A mp42isom\x00\x00\x00\x00");
        let matrix: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
        let mut mvhd = vec![0u8; 12];
        mvhd.extend(self.timescale.to_be_bytes());
        mvhd.extend(duration.to_be_bytes());
        mvhd.extend(0x10000u32.to_be_bytes());
        mvhd.extend(0x0100u16.to_be_bytes());
        mvhd.extend([0; 10]);
        matrix.iter().for_each(|v| mvhd.extend(v.to_be_bytes()));
        mvhd.extend([0; 24]);
        mvhd.extend(2u32.to_be_bytes());
        let mut tkhd = vec![0u8; 12];
        tkhd.extend(1u32.to_be_bytes());
        tkhd.extend([0; 4]);
        tkhd.extend(duration.to_be_bytes());
        tkhd.extend([0; 8]);
        tkhd.extend([0, 0, 0, 0, 0x01, 0x00, 0, 0]);
        matrix.iter().for_each(|v| tkhd.extend(v.to_be_bytes()));
        tkhd.extend([0; 8]);
        let mut mdhd = vec![0u8; 12];
        mdhd.extend(self.timescale.to_be_bytes());
        mdhd.extend(media.to_be_bytes());
        mdhd.extend([0x55, 0xc4, 0, 0]);
        let hdlr = full(b"hdlr", 0, b"\x00\x00\x00\x00soun\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00SoundHandler\x00");
        let smhd = full(b"smhd", 0, &[0; 4]);
        let dinf = atom(b"dinf", &full(b"dref", 0, &[&1u32.to_be_bytes()[..], &full(b"url ", 1, &[])].concat()));
        // stsd: one mp4a entry with its esds.
        let avg = (data as u64 * 8 * self.timescale as u64 / total.max(1)) as u32;
        let mut dcd = vec![0x40, 0x15, 0, 0, 0];
        dcd.extend(avg.to_be_bytes());
        dcd.extend(avg.to_be_bytes());
        dcd.extend(descriptor(5, &self.asc));
        let mut es = vec![0, 0, 0];
        es.extend(descriptor(4, &dcd));
        es.extend(descriptor(6, &[2]));
        let esds = full(b"esds", 0, &descriptor(3, &es));
        let mut mp4a = vec![0u8; 6];
        mp4a.extend(1u16.to_be_bytes());
        mp4a.extend([0; 8]);
        mp4a.extend(self.channels.to_be_bytes());
        mp4a.extend(16u16.to_be_bytes());
        mp4a.extend([0; 4]);
        mp4a.extend((self.rate.min(65535) << 16).to_be_bytes());
        mp4a.extend(esds);
        let stsd = full(b"stsd", 0, &[&1u32.to_be_bytes()[..], &atom(b"mp4a", &mp4a)].concat());
        let mut runs: Vec<(u32, u32)> = vec![];
        for p in &self.packets {
            match runs.last_mut() {
                Some((n, d)) if *d == p.1 => *n += 1,
                _ => runs.push((1, p.1)),
            }
        }
        let mut stts = (runs.len() as u32).to_be_bytes().to_vec();
        runs.iter().for_each(|(n, d)| {
            stts.extend(n.to_be_bytes());
            stts.extend(d.to_be_bytes());
        });
        let stsc = full(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), count.to_be_bytes(), 1u32.to_be_bytes()].concat());
        let mut stsz = vec![0u8; 4];
        stsz.extend(count.to_be_bytes());
        self.packets.iter().for_each(|p| stsz.extend((p.0.len() as u32).to_be_bytes()));
        // An empty tag. lofty only moves the chunk offset when it changes a tag
        // that's there; adding the first one leaves it pointing at the tag.
        let tag_hdlr = full(b"hdlr", 0, b"\x00\x00\x00\x00mdirappl\x00\x00\x00\x00\x00\x00\x00\x00\x00");
        let udta = atom(b"udta", &full(b"meta", 0, &[tag_hdlr, atom(b"ilst", &[])].concat()));
        // The moov's size doesn't depend on the chunk offset, so build it
        // once with a placeholder, then once more with the real offset.
        let moov = |offset: u32| {
            let stco = full(b"stco", 0, &[1u32.to_be_bytes(), offset.to_be_bytes()].concat());
            let stbl = atom(b"stbl", &[stsd.clone(), full(b"stts", 0, &stts), stsc.clone(), full(b"stsz", 0, &stsz), stco].concat());
            let minf = atom(b"minf", &[smhd.clone(), dinf.clone(), stbl].concat());
            let mdia = atom(b"mdia", &[full(b"mdhd", 0, &mdhd[4..]), hdlr.clone(), minf].concat());
            let edts = match self.edit {
                Some((skip, play)) => {
                    let mut elst = 1u32.to_be_bytes().to_vec();
                    elst.extend(play.to_be_bytes());
                    elst.extend(skip.to_be_bytes());
                    elst.extend(0x10000u32.to_be_bytes());
                    atom(b"edts", &full(b"elst", 0, &elst))
                }
                None => vec![],
            };
            let trak = atom(b"trak", &[full(b"tkhd", 3, &tkhd[4..]), edts, mdia].concat());
            atom(b"moov", &[full(b"mvhd", 0, &mvhd[4..]), trak, udta.clone()].concat())
        };
        let offset = ftyp.len() + moov(0).len() + 8;
        let mut out = Vec::with_capacity(offset + data);
        out.extend(&ftyp);
        out.extend(moov(offset as u32));
        out.extend(((data + 8) as u32).to_be_bytes());
        out.extend(b"mdat");
        self.packets.iter().for_each(|p| out.extend(&p.0));
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// WebM: the only thing Symphonia leaves out is the last block's
// DiscardPadding, which trims the encoder's padding off the end.
// ---------------------------------------------------------------------------

fn vint(b: &[u8], at: usize, strip: bool) -> Option<(u64, usize)> {
    let first = *b.get(at)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let mut v = if strip { (first as u64) & (0xff >> len) } else { first as u64 };
    for i in 1..len {
        v = v << 8 | *b.get(at + i)? as u64;
    }
    // All ones: unknown size.
    if strip && v == (1u64 << (7 * len)) - 1 {
        v = u64::MAX;
    }
    Some((v, len))
}

/// Nanoseconds of padding on the last block of a WebM file.
pub fn webm_padding(b: &[u8]) -> u64 {
    const SEGMENT: u64 = 0x1853_8067;
    const CLUSTER: u64 = 0x1F43_B675;
    const BLOCK_GROUP: u64 = 0xA0;
    const DISCARD: u64 = 0x75A2;
    const SIMPLE_BLOCK: u64 = 0xA3;
    let mut last = 0i64;
    // Walk the elements, descending only into the segment, clusters and
    // block groups. Every step moves forward, so this always ends.
    let mut at = 0usize;
    let mut stack: Vec<usize> = vec![b.len()];
    let mut steps = 0;
    while let Some(&end) = stack.last() {
        steps += 1;
        if at >= end || steps > 10_000_000 {
            stack.pop();
            if stack.is_empty() || steps > 10_000_000 {
                break;
            }
            continue;
        }
        let Some((id, n)) = vint(b, at, false) else { break };
        let Some((size, m)) = vint(b, at + n, true) else { break };
        let start = at + n + m;
        if start > end {
            break;
        }
        let stop = if size == u64::MAX { end } else { start.saturating_add(size.min(usize::MAX as u64) as usize).min(end) };
        match id {
            SEGMENT | CLUSTER | BLOCK_GROUP => {
                if id == BLOCK_GROUP {
                    last = 0;
                }
                stack.push(stop);
                at = start;
                continue;
            }
            SIMPLE_BLOCK => last = 0,
            DISCARD if size <= 8 => {
                let raw = b[start..stop].iter().fold(0i64, |v, &x| v << 8 | x as i64);
                let bits = 8 * (stop - start) as u32;
                last = if bits > 0 && bits < 64 { (raw << (64 - bits)) >> (64 - bits) } else { raw };
            }
            _ => {}
        }
        if stop <= at {
            break;
        }
        at = stop;
    }
    last.max(0) as u64
}

// ---------------------------------------------------------------------------
// Ogg Opus.
// ---------------------------------------------------------------------------

fn crc(data: &[u8]) -> u32 {
    static TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            }
            *v = r;
        }
        t
    });
    data.iter().fold(0, |c, &b| (c << 8) ^ TABLE[((c >> 24) as u8 ^ b) as usize])
}

/// Samples (at 48 kHz) in one Opus packet, from its TOC byte.
pub fn opus_samples(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][(config % 4) as usize],
        12..=15 => [480, 960][(config % 2) as usize],
        _ => [120, 240, 480, 960][(config % 4) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*packet.get(1)? & 0x3f) as u32,
    };
    (frames * frame <= 5760).then_some(frames * frame)
}

pub struct Ogg {
    serial: u32,
    seq: u32,
    out: Vec<u8>,
}

impl Ogg {
    pub fn new(serial: u32) -> Ogg {
        Ogg { serial, seq: 0, out: vec![] }
    }

    /// One page per packet (Opus packets are small), flagged first or last.
    pub fn page(&mut self, packet: &[u8], granule: u64, first: bool, last: bool) {
        let mut lacing = vec![255u8; packet.len() / 255];
        lacing.push((packet.len() % 255) as u8);
        // A packet over 255 × 255 bytes would need continuation pages.
        let lacing = &lacing[..lacing.len().min(255)];
        let mut page = b"OggS\x00".to_vec();
        page.push(if first { 2 } else { 0 } | if last { 4 } else { 0 });
        page.extend(granule.to_le_bytes());
        page.extend(self.serial.to_le_bytes());
        page.extend(self.seq.to_le_bytes());
        page.extend([0; 4]);
        page.push(lacing.len() as u8);
        page.extend(lacing);
        page.extend(packet);
        let sum = crc(&page);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        self.seq += 1;
        self.out.extend(page);
    }

    /// Opus from another container: `head` is its OpusHead, and `trim` the
    /// samples of padding to drop from the end.
    pub fn opus(head: &[u8], packets: &[Vec<u8>], trim: u64) -> Result<Vec<u8>, &'static str> {
        if !head.starts_with(b"OpusHead") || head.len() < 19 || packets.is_empty() {
            return Err("not Opus");
        }
        let mut ogg = Ogg::new(0x5472_696c);
        ogg.page(head, 0, true, false);
        let mut tags = b"OpusTags".to_vec();
        tags.extend(5u32.to_le_bytes());
        tags.extend(b"Trill");
        tags.extend(0u32.to_le_bytes());
        ogg.page(&tags, 0, false, false);
        let mut granule = 0u64;
        for (i, p) in packets.iter().enumerate() {
            if p.len() > 255 * 255 - 1 {
                return Err("Opus packet too large");
            }
            granule += opus_samples(p).ok_or("bad Opus packet")? as u64;
            let last = i + 1 == packets.len();
            // The last page's granule marks where the audio really ends.
            let end = if last { granule.saturating_sub(trim.min(opus_samples(p).unwrap_or(0) as u64)) } else { granule };
            ogg.page(p, end, false, last);
        }
        Ok(ogg.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webm_padding_survives_truncated_elements() {
        // A DiscardPadding element whose header runs past its parent.
        assert_eq!(webm_padding(&[0x18, 0x53, 0x80, 0x67, 0x82, 0x75, 0xa2]), 0);
        // Segment > Cluster > BlockGroup > DiscardPadding of 6.5 ms.
        let pad = 6_500_000i64.to_be_bytes();
        let mut group = vec![0x75, 0xa2, 0x84];
        group.extend(&pad[4..]);
        let mut cluster = vec![0xa0, 0x80 | group.len() as u8];
        cluster.extend(&group);
        let mut file = vec![0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x1f, 0x43, 0xb6, 0x75, 0x80 | cluster.len() as u8];
        file.extend(&cluster);
        assert_eq!(webm_padding(&file), 6_500_000);
    }

    #[test]
    fn ogg_crc_matches_the_spec() {
        // The CRC of "123456789" with Ogg's polynomial, no reflection.
        assert_eq!(crc(b"123456789"), 0x89a1_897f);
    }

    #[test]
    fn opus_packet_lengths() {
        assert_eq!(opus_samples(&[0xfc]), Some(960)); // 20 ms CELT
        assert_eq!(opus_samples(&[0xfd]), Some(1920));
        assert_eq!(opus_samples(&[0x0b, 0x03]), Some(2880));
        assert_eq!(opus_samples(&[]), None);
    }
}
