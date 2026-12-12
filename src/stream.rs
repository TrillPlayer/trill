//! Audio delivery: format negotiation per player, and the HTTP stream
//! endpoint players fetch audio from.
//!
//! Strategy (cheapest first):
//! 1. **Direct**: send the file untouched when the player decodes it natively
//!    and no seek is needed (zero CPU, zero copies beyond the socket).
//! 2. **PCM**: decode in-process with symphonia (seeks, AAC/ALAC/WAV/AIFF,
//!    hi-res downsampling for older hardware via rubato).
//! 3. **ffmpeg**: for codecs symphonia lacks (WavPack, APE) if ffmpeg is installed.

use crate::library::Format;
use crate::slimproto::StrmFormat;
use bytes::Bytes;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

/// What a player can decode.
#[derive(Debug, Clone)]
pub struct Caps {
    pub formats: Vec<String>,
    pub max_rate: u32,
    pub max_bits: u8,
}

impl Caps {
    pub fn has(&self, f: &str) -> bool {
        self.formats.iter().any(|x| x == f)
    }
}

/// Keep remote addresses distinct from local paths all the way to exec.
#[derive(Debug, Clone)]
pub enum Input {
    File(PathBuf),
    Internet(String),
}

impl Input {
    fn worker(self, bin: &Path) -> std::io::Result<(tokio::process::Command, PathBuf, [&'static str; 2])> {
        match self {
            Self::File(path) => local_worker(bin, &path),
            Self::Internet(url) => Ok((crate::media_worker::internet(bin, &url)?, url.into(), INTERNET_PROTOCOLS)),
        }
    }
}

fn local_worker(bin: &Path, path: &Path) -> std::io::Result<(tokio::process::Command, PathBuf, [&'static str; 2])> {
    let (cmd, input) = crate::media_worker::local(bin, path)?;
    Ok((cmd.into(), input, ["-protocol_whitelist", "file"]))
}

#[derive(Debug, Clone)]
pub enum Plan {
    Direct { path: PathBuf, mime: &'static str },
    /// A FLAC file from part-way: its header, then the file from the frame
    /// at `offset` (as Lyrion does), so nothing is decoded.
    FlacFrom { path: PathBuf, header_end: u64, offset: u64 },
    /// AAC in an MP4 file (.m4a), taken out of the MP4 wrapper as plain AAC
    /// frames (ADTS) for players that decode AAC: nothing is decoded.
    Adts { path: PathBuf, seek_ms: u32 },
    Pcm { path: PathBuf, seek_ms: u32, out_rate: u32, bits: u8, channels: u8 },
    Ffmpeg { input: Input, seek_ms: u32, out_rate: Option<u32>, pcm: bool, filter: Option<String> },
    LowBandwidth { path: PathBuf, seek_ms: u32, filter: Option<String> },
    /// Lossless audio as AAC, for a player reached through the relay.
    Aac { path: PathBuf, seek_ms: u32, filter: Option<String> },
    Remote { url: String },
    /// An internet source fetched once per group into a shared buffer: PCM,
    /// or compressed (`carry`) for a lone player that decodes it itself.
    Shared { key: String, url: String, start: u64, from_ms: u32, on_demand: bool, carry: Option<Carry> },
    /// A recorded internet source (a podcast episode) passed on compressed,
    /// for a lone player that decodes it itself. Resumable.
    Passthrough { input: Input, seek_ms: u32, carry: Carry },
}

/// How compressed internet audio goes on to a player that decodes it itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// MP3 as it comes.
    Mp3,
    /// FLAC as it comes.
    Flac,
    /// Converted to plain AAC (AAC-LC): broadcasters' HE-AAC, Ogg and the
    /// rest, which the player can't decode as they come.
    Aac,
}

impl Carry {
    /// From the source's detected format (a strm format letter).
    pub fn for_source(url: &str, format: u8, tunnelled: bool) -> Carry {
        match format {
            _ if url.contains(".m3u8") => Carry::Aac,
            b'm' => Carry::Mp3,
            b'f' if !tunnelled => Carry::Flac,
            _ => Carry::Aac,
        }
    }

    pub fn strm(self) -> StrmFormat {
        StrmFormat::auto(match self { Carry::Mp3 => b'm', Carry::Flac => b'f', Carry::Aac => b'a' })
    }

    pub fn mime(self) -> &'static str {
        match self { Carry::Mp3 => "audio/mpeg", Carry::Flac => "audio/flac", Carry::Aac => "audio/aac" }
    }

    /// ffmpeg's output arguments (one thread, so the same input gives the same bytes).
    pub fn ffmpeg_args(self) -> &'static [&'static str] {
        match self {
            Carry::Mp3 => &["-c:a", "copy", "-f", "mp3", "-"],
            Carry::Flac => &["-c:a", "copy", "-f", "flac", "-"],
            Carry::Aac => &["-threads", "1", "-ac", "2", "-c:a", "aac", "-b:a", "160k", "-f", "adts", "-"],
        }
    }
}

impl Plan {
    /// Can the stream be made again byte for byte, so a player that lost its
    /// connection can carry on from the byte it got to?
    pub fn resumable(&self) -> bool {
        matches!(self, Plan::Direct { .. } | Plan::FlacFrom { .. } | Plan::Adts { .. } | Plan::Aac { .. } | Plan::Passthrough { .. }
            | Plan::Pcm { .. } | Plan::Ffmpeg { .. })
    }

    /// Is the audio sent without loss (so worth compressing over a slow link)?
    pub fn lossless(&self) -> bool {
        match self {
            Plan::Direct { mime, .. } => *mime == "audio/flac",
            Plan::FlacFrom { .. } | Plan::Pcm { .. } | Plan::Ffmpeg { .. } => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SourceInfo {
    pub format: Format,
    pub sample_rate: u32,
    pub bits: u8,
    pub channels: u8,
}

fn best_rate(src: u32, max: u32) -> u32 {
    if src == 0 { return 44100.min(max); }
    if src <= max {
        return src;
    }
    let base = if src.is_multiple_of(44100) { 44100 } else { 48000 };
    let mut r = base;
    while r <= max / 2 {
        r *= 2;
    }
    if r > max { 44100.min(max) } else { r }
}

fn symphonia_decodes(f: Format) -> bool {
    matches!(f, Format::Flac | Format::Mp3 | Format::Aac | Format::Alac | Format::Vorbis | Format::Opus | Format::Wav | Format::Aiff)
}

/// A player's sound settings as an ffmpeg filter chain, for speech.
/// `soften` (0-3) tames sibilance and dips the harsh presence band, leaving
/// the lows and the top alone (cutting those makes voices muffled).
/// `even_out` (0-2) is a slow compressor, so it rides the level without
/// pumping; a limiter catches what the make-up gain pushes too far.
/// `balance` (-100 left to 100 right) turns the other side down.
pub fn sound_filter(soften: u8, even_out: u8, balance: i8) -> Option<String> {
    let mut f: Vec<String> = match soften {
        1 => vec!["deesser=i=0.4", "equalizer=f=3200:t=q:w=1:g=-2"],
        2 => vec!["deesser=i=0.6", "equalizer=f=3200:t=q:w=1:g=-3.5", "equalizer=f=6500:t=q:w=1.5:g=-2"],
        3.. => vec!["deesser=i=0.8", "equalizer=f=3000:t=q:w=0.9:g=-5", "equalizer=f=6500:t=q:w=1.5:g=-3"],
        _ => vec![],
    }
    .into_iter()
    .map(String::from)
    .collect();
    match even_out {
        0 => {}
        1 => f.push("acompressor=threshold=0.05:ratio=2:attack=200:release=2000:knee=6:makeup=1.6".into()),
        _ => f.push("acompressor=threshold=0.0316:ratio=3.5:attack=120:release=1500:knee=6:makeup=2.24".into()),
    }
    if even_out > 0 {
        f.push("alimiter=limit=0.95:level=0".into());
    }
    if balance != 0 {
        let b = balance.clamp(-100, 100) as f32 / 100.0;
        let (l, r) = ((1.0 - b).min(1.0), (1.0 + b).min(1.0));
        f.push(format!("aformat=channel_layouts=stereo,pan=stereo|c0={l:.2}*c0|c1={r:.2}*c1"));
    }
    (!f.is_empty()).then(|| f.join(","))
}

/// A file through ffmpeg with a filter: FLAC if the player takes it, else PCM.
pub fn filtered_plan(path: &Path, src: SourceInfo, caps: &Caps, seek_ms: u32, filter: String) -> (Plan, StrmFormat) {
    if caps.has("flc") {
        let out_rate = (src.sample_rate == 0 || src.sample_rate > caps.max_rate).then(|| best_rate(src.sample_rate, caps.max_rate).max(44100).min(caps.max_rate));
        (Plan::Ffmpeg { input: Input::File(path.to_path_buf()), seek_ms, out_rate, pcm: false, filter: Some(filter) }, StrmFormat::auto(b'f'))
    } else {
        let rate = if src.sample_rate == 0 { 44100.min(caps.max_rate) } else { best_rate(src.sample_rate, caps.max_rate) };
        (Plan::Ffmpeg { input: Input::File(path.to_path_buf()), seek_ms, out_rate: Some(rate), pcm: true, filter: Some(filter) }, StrmFormat::pcm(rate, 16, 2))
    }
}

/// How a stream reaches the player, for people: ("direct" | "decoded" |
/// "converted" | "internet", why the server had to step in).
pub fn describe(plan: &Plan, src: Option<SourceInfo>, caps: &Caps, shared_by_group: bool) -> (&'static str, Option<String>) {
    let fmt = src.map(|s| format!("{:?}", s.format).to_uppercase()).unwrap_or_default();
    let too_fast = src.filter(|s| s.sample_rate > caps.max_rate).map(|s| format!("{} kHz is more than this player takes ({} kHz)", s.sample_rate as f64 / 1000.0, caps.max_rate as f64 / 1000.0));
    match plan {
        Plan::Direct { .. } | Plan::FlacFrom { .. } | Plan::Adts { .. } => ("direct", None),
        Plan::Remote { .. } => ("internet", None),
        Plan::Pcm { seek_ms, .. } | Plan::Ffmpeg { seek_ms, filter: None, .. } => {
            let why = too_fast
                .or_else(|| (*seek_ms > 0).then(|| "it started part-way through".to_string()))
                .or_else(|| (!fmt.is_empty()).then(|| format!("this player can't play {fmt}")));
            (if matches!(plan, Plan::Pcm { .. }) { "decoded" } else { "converted" }, why)
        }
        Plan::Ffmpeg { filter: Some(_), .. } => ("converted", Some("of this player's sound settings".into())),
        Plan::LowBandwidth { .. } => ("converted", Some("this player is using low-bandwidth audio".into())),
        Plan::Aac { .. } => ("converted", Some("the player is away from home, so it gets compressed audio".into())),
        Plan::Passthrough { input: Input::File(_), .. } => ("direct", None),
        Plan::Shared { carry: Some(Carry::Aac), .. } | Plan::Passthrough { carry: Carry::Aac, .. } =>
            ("converted", Some("the player can't decode this source's own audio".into())),
        Plan::Shared { carry: Some(_), .. } | Plan::Passthrough { .. } => ("internet", None),
        Plan::Shared { .. } if shared_by_group => ("decoded", Some("the active players share one copy of the stream".into())),
        Plan::Shared { url, .. } if url.contains(".m3u8") => ("decoded", Some("the station sends its audio in HLS segments".into())),
        Plan::Shared { .. } => ("decoded", None),
    }
}

pub fn plan(path: &Path, src: SourceInfo, caps: &Caps, seek_ms: u32, ffmpeg: bool) -> Option<(Plan, StrmFormat)> {
    let rate_ok = src.sample_rate == 0 || src.sample_rate <= caps.max_rate;
    if seek_ms == 0 && rate_ok {
        let direct = match src.format {
            Format::Flac if caps.has("flc") => Some((b'f', "audio/flac")),
            Format::Mp3 if caps.has("mp3") => Some((b'm', "audio/mpeg")),
            Format::Vorbis if caps.has("ogg") => Some((b'o', "audio/ogg")),
            Format::Opus if caps.has("ops") => Some((b'u', "audio/ogg")),
            _ => None,
        };
        if let Some((code, mime)) = direct {
            return Some((Plan::Direct { path: path.to_path_buf(), mime }, StrmFormat::auto(code)));
        }
    }
    if seek_ms > 0
        && rate_ok
        && matches!(src.format, Format::Flac)
        && caps.has("flc")
        && let Some((header_end, offset)) = flac_seek_point(path, seek_ms)
    {
        return Some((Plan::FlacFrom { path: path.to_path_buf(), header_end, offset }, StrmFormat::auto(b'f')));
    }
    // An MP3 from part-way: cut at the nearest frame, not decoded.
    if seek_ms > 0 && rate_ok && matches!(src.format, Format::Mp3) && caps.has("mp3") && ffmpeg {
        return Some((Plan::Passthrough { input: Input::File(path.to_owned()), seek_ms, carry: Carry::Mp3 }, StrmFormat::auto(b'm')));
    }
    // AAC players get the AAC itself, just out of its MP4 wrapper.
    if matches!(src.format, Format::Aac) && caps.has("aac") && ffmpeg && rate_ok {
        return Some((Plan::Adts { path: path.to_path_buf(), seek_ms }, StrmFormat { format: b'a', sample_size: b'2', sample_rate: b'?', channels: b'?', endian: b'?' }));
    }
    let out_rate = best_rate(src.sample_rate, caps.max_rate);
    if symphonia_decodes(src.format) {
        let channels = src.channels.clamp(1, 2);
        let bits = if src.bits > 16 && caps.max_bits >= 24 && src.format.lossless() { 24 } else { 16 };
        return Some((
            Plan::Pcm { path: path.to_path_buf(), seek_ms, out_rate, bits, channels },
            StrmFormat::pcm(out_rate, bits, channels),
        ));
    }
    if ffmpeg {
        if caps.has("flc") {
            let out_rate = if rate_ok { None } else { Some(out_rate) };
            return Some((Plan::Ffmpeg { input: Input::File(path.to_path_buf()), seek_ms, out_rate, pcm: false, filter: None }, StrmFormat::auto(b'f')));
        }
        // Raw PCM needs a known output rate up front.
        let rate = if src.sample_rate == 0 { 44100.min(caps.max_rate) } else { out_rate };
        return Some((Plan::Ffmpeg { input: Input::File(path.to_path_buf()), seek_ms, out_rate: Some(rate), pcm: true, filter: None }, StrmFormat::pcm(rate, 16, 2)));
    }
    None
}

/// Where to start a FLAC file part-way through without decoding it:
/// (length of the header, offset of the audio frame that starts at or just
/// before `seek_ms`). Uses the file's seek table if it has one, else an
/// estimate, then reads frame headers forward. A frame only counts if the
/// next frame header follows on from it, so stray sync patterns in the
/// audio can't be mistaken for frames.
pub fn flac_seek_point(path: &Path, seek_ms: u32) -> Option<(u64, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }
    let (mut rate, mut total, mut fixed_bs) = (0u64, 0u64, 0u64);
    let mut points: Vec<(u64, u64)> = vec![];
    let mut pos = 4u64;
    loop {
        let mut h = [0u8; 4];
        f.read_exact(&mut h).ok()?;
        let n = u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        // Do not allocate for contradictory or excessive metadata. A failed
        // direct seek falls back to the normal decoder.
        if pos + 4 + n > len || pos + 4 + n > 64 << 20 { return None; }
        match h[0] & 0x7f {
            0 if n >= 18 => {
                let mut b = [0u8; 18];
                f.read_exact(&mut b).ok()?;
                f.seek(SeekFrom::Current(n as i64 - 18)).ok()?;
                let (min, max) = (u16::from_be_bytes([b[0], b[1]]) as u64, u16::from_be_bytes([b[2], b[3]]) as u64);
                fixed_bs = if min == max { max } else { 0 };
                rate = ((b[10] as u64) << 12) | ((b[11] as u64) << 4) | ((b[12] as u64) >> 4);
                total = (((b[13] & 0x0f) as u64) << 32) | u32::from_be_bytes([b[14], b[15], b[16], b[17]]) as u64;
            }
            3 => {
                if n % 18 != 0 || points.len() + n as usize / 18 > 131072 { return None; }
                let mut b = vec![0u8; n as usize];
                f.read_exact(&mut b).ok()?;
                for c in b.chunks_exact(18) {
                    let s = u64::from_be_bytes(c[0..8].try_into().ok()?);
                    if s != u64::MAX {
                        points.push((s, u64::from_be_bytes(c[8..16].try_into().ok()?)));
                    }
                }
            }
            _ => {
                f.seek(SeekFrom::Current(n as i64)).ok()?;
            }
        }
        pos += 4 + n;
        if h[0] & 0x80 != 0 {
            break;
        }
    }
    let header_end = pos;
    if rate == 0 || header_end >= len {
        return None;
    }
    let target = seek_ms as u64 * rate / 1000;
    if total > 0 && target >= total {
        return None;
    }
    if points.iter().any(|&(_, offset)| offset >= len - header_end) { return None; }
    let mut from = points.iter().filter(|(s, _)| *s <= target).map(|(_, o)| header_end + o).next_back().unwrap_or_else(|| {
        let est = if total > 0 { header_end + ((len - header_end) as u128 * target as u128 / total as u128) as u64 } else { header_end };
        est.saturating_sub(512 * 1024).max(header_end)
    });
    const WINDOW: u64 = 2 * 1024 * 1024;
    let mut best: Option<(u64, u64)> = None; // (offset, first sample)
    for _ in 0..12 {
        f.seek(SeekFrom::Start(from)).ok()?;
        let mut buf = vec![0u8; WINDOW.min(len - from) as usize];
        f.read_exact(&mut buf).ok()?;
        let frames: Vec<(usize, u64, u64)> = (0..buf.len().saturating_sub(16))
            .filter(|&i| buf[i] == 0xff && buf[i + 1] & 0xfe == 0xf8)
            .filter_map(|i| flac_frame_header(&buf[i..], fixed_bs).map(|(s, bs)| (i, s, bs)))
            .collect();
        let starts: std::collections::HashSet<u64> = frames.iter().map(|f| f.1).collect();
        let confirmed: Vec<(u64, u64)> = frames.iter().filter(|f| starts.contains(&(f.1 + f.2))).map(|f| (from + f.0 as u64, f.1)).collect();
        let Some(&(_, first)) = confirmed.first() else { return best.map(|(o, _)| (header_end, o)) };
        if first > target && best.is_none() {
            // Started past it: look earlier.
            if from == header_end {
                return None;
            }
            from = from.saturating_sub(WINDOW).max(header_end);
            continue;
        }
        for &(o, s) in &confirmed {
            if s <= target {
                best = Some((o, s));
            }
        }
        let last = confirmed.last().unwrap();
        if last.1 > target || from + buf.len() as u64 >= len {
            break;
        }
        from = last.0;
    }
    best.map(|(o, _)| (header_end, o))
}

/// A FLAC frame header at the start of `b`: (first sample, block size), if
/// it is one (its CRC-8 checks out).
pub(crate) fn flac_frame_header(b: &[u8], fixed_bs: u64) -> Option<(u64, u64)> {
    if b.len() < 5 { return None; }
    let variable = b[1] & 1 == 1;
    let (bs_code, sr_code) = (b[2] >> 4, b[2] & 0x0f);
    if bs_code == 0 || sr_code == 15 || b[3] >> 4 > 10 || b[3] & 1 != 0 {
        return None;
    }
    // The frame or sample number, UTF-8 style.
    let lead = b[4].leading_ones() as usize;
    let (mut num, extra) = match lead {
        0 => (b[4] as u64, 0),
        2..=7 => ((b[4] & (0x7f >> lead)) as u64, lead - 1),
        _ => return None,
    };
    let mut i = 5;
    for _ in 0..extra {
        let c = *b.get(i)?;
        if c & 0xc0 != 0x80 {
            return None;
        }
        num = (num << 6) | (c & 0x3f) as u64;
        i += 1;
    }
    let bs = match bs_code {
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => {
            i += 1;
            *b.get(i - 1)? as u64 + 1
        }
        7 => {
            i += 2;
            u16::from_be_bytes([*b.get(i - 2)?, *b.get(i - 1)?]) as u64 + 1
        }
        _ => 256 << (bs_code - 8),
    };
    i += match sr_code {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let crc = b.get(..i)?.iter().fold(0u8, |mut c, &x| {
        c ^= x;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 };
        }
        c
    });
    if *b.get(i)? != crc {
        return None;
    }
    let sample = if variable {
        num
    } else if fixed_bs > 0 {
        num * fixed_bs
    } else {
        num * bs
    };
    Some((sample, bs))
}

/// Format to announce for a remote stream, based on its content type.
pub fn remote_format(content_type: &str) -> Option<StrmFormat> {
    let ct = content_type.to_ascii_lowercase();
    Some(if ct.contains("mpeg") || ct.contains("mp3") {
        StrmFormat::auto(b'm')
    } else if ct.contains("aac") || ct.contains("aacp") || ct.contains("mp4") {
        StrmFormat { format: b'a', sample_size: b'2', sample_rate: b'?', channels: b'?', endian: b'?' }
    } else if ct.contains("ogg") || ct.contains("vorbis") {
        StrmFormat::auto(b'o')
    } else if ct.contains("flac") {
        StrmFormat::auto(b'f')
    } else {
        return None;
    })
}

pub const INTERNET_PROTOCOLS: [&str; 2] = ["-protocol_whitelist", "http,https,tcp,tls,crypto"];

const CHUNK: usize = 64 * 1024;

/// (rate, bits, channels) when a plan produces raw PCM.
pub fn pcm_format(plan: &Plan) -> Option<(u32, u8, u8)> {
    match plan {
        Plan::Pcm { out_rate, bits, channels, .. } => Some((*out_rate, *bits, *channels)),
        Plan::Shared { carry: None, .. } => Some((crate::shared::RATE, 16, 2)),
        Plan::Ffmpeg { pcm: true, out_rate, .. } => Some((out_rate.unwrap_or(44100), 16, 2)),
        _ => None,
    }
}

/// Prefix a raw PCM stream with a streaming WAV header (unknown length).
pub fn with_wav_header(mut rx: ByteRx, rate: u32, bits: u8, channels: u8) -> ByteRx {
    let (tx, out) = mpsc::channel(4);
    let block = channels as u32 * bits as u32 / 8;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&(channels as u16).to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * block).to_le_bytes());
    h.extend_from_slice(&(block as u16).to_le_bytes());
    h.extend_from_slice(&(bits as u16).to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    tokio::spawn(async move {
        if tx.send(Ok(Bytes::from(h))).await.is_err() {
            return;
        }
        while let Some(b) = rx.recv().await {
            if tx.send(b).await.is_err() {
                break;
            }
        }
    });
    out
}

pub type ByteRx = mpsc::Receiver<Result<Bytes, std::io::Error>>;

/// Resume a finite PCM response at an exact byte boundary, preserving decoder,
/// resampler and filter state even for sources without precise seek points.
pub fn resume_from(rx: ByteRx, offset: u64) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    futures_util::stream::unfold((rx, offset), |(mut rx, mut offset)| async move {
        while let Some(item) = rx.recv().await {
            match item {
                Ok(bytes) if offset >= bytes.len() as u64 => offset -= bytes.len() as u64,
                Ok(bytes) => return Some((Ok(bytes.slice(offset as usize..)), (rx, 0))),
                Err(err) => return Some((Err(err), (rx, 0))),
            }
        }
        (offset > 0).then(|| (Err(std::io::Error::other("PCM resume offset is past the end")), (rx, 0)))
    })
}

/// Pace MP3 transfers after a startup burst. Keep headroom above playout
/// speed and let device TCP backpressure handle slower links.
pub fn pace_mp3(rx: ByteRx) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    const BYTES_PER_SECOND: u64 = 48_000;
    const BURST: u64 = 192 * 1024;
    futures_util::stream::unfold((rx, tokio::time::Instant::now()), |(mut rx, mut deadline)| async move {
        let item = rx.recv().await?;
        if let Ok(bytes) = &item {
            let now = tokio::time::Instant::now();
            deadline = deadline.max(now - std::time::Duration::from_millis(1000 * BURST / BYTES_PER_SECOND))
                + std::time::Duration::from_micros(bytes.len() as u64 * 1_000_000 / BYTES_PER_SECOND);
            tokio::time::sleep_until(deadline).await;
        }
        Some((item, (rx, deadline)))
    })
}

/// Start producing the bytes for a plan. Returns (mime, content-length, rx).
pub async fn open(plan: Plan, ffmpeg: Option<PathBuf>) -> std::io::Result<(String, Option<u64>, ByteRx)> {
    let (tx, rx) = mpsc::channel(4);
    match plan {
        Plan::Direct { path, mime } => {
            use tokio::io::AsyncReadExt;
            let mut f = tokio::fs::File::open(&path).await?;
            let len = f.metadata().await.ok().map(|m| m.len());
            tokio::spawn(async move {
                loop {
                    let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                    match f.read_buf(&mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx.send(Ok(buf.freeze())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e)).await;
                            break;
                        }
                    }
                }
            });
            Ok((mime.to_string(), len, rx))
        }
        Plan::FlacFrom { path, header_end, offset } => {
            use tokio::io::{AsyncReadExt, AsyncSeekExt};
            let mut f = tokio::fs::File::open(&path).await?;
            let len = f.metadata().await?.len();
            let mut header = vec![0u8; header_end as usize];
            f.read_exact(&mut header).await?;
            f.seek(std::io::SeekFrom::Start(offset)).await?;
            tokio::spawn(async move {
                if tx.send(Ok(bytes::Bytes::from(header))).await.is_err() {
                    return;
                }
                loop {
                    let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                    match f.read_buf(&mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx.send(Ok(buf.freeze())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e)).await;
                            break;
                        }
                    }
                }
            });
            Ok(("audio/flac".into(), Some(header_end + len.saturating_sub(offset)), rx))
        }
        Plan::Pcm { path, seek_ms, out_rate, bits, channels } => {
            let mime = format!("audio/L{bits};rate={out_rate};channels={channels}");
            let ff = ffmpeg.clone();
            tokio::task::spawn_blocking(move || {
                let sent = std::sync::atomic::AtomicBool::new(false);
                if let Err(e) = decode_pcm(&path, seek_ms, out_rate, bits, channels, &tx, &sent) {
                    // Some files trip the built-in decoder; ffmpeg copes with
                    // nearly anything, so hand over if nothing was sent yet.
                    match ff {
                        Some(bin) if !sent.load(std::sync::atomic::Ordering::Relaxed) => {
                            tracing::info!("built-in decoder couldn't read {} ({e}); using ffmpeg", path.display());
                            ffmpeg_pcm_blocking(&bin, &path, seek_ms, out_rate, bits, channels, &tx);
                        }
                        _ => tracing::warn!("decode of {} failed: {e}", path.display()),
                    }
                }
            });
            Ok((mime, None, rx))
        }
        Plan::Adts { path, seek_ms } => {
            use tokio::io::AsyncReadExt;
            let bin = ffmpeg.ok_or_else(|| std::io::Error::other("ffmpeg not available"))?;
            let (mut cmd, path, protocols) = local_worker(&bin, &path)?;
            cmd.args(["-hide_banner", "-loglevel", "error"]);
            if seek_ms > 0 {
                cmd.args(["-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)]);
            }
            cmd.args(protocols).arg("-i").arg(&path).args(["-map", "0:a:0", "-vn", "-c:a", "copy", "-f", "adts", "-"]);
            cmd.stdout(std::process::Stdio::piped()).stdin(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = cmd.spawn()?;
            let mut out = child.stdout.take().unwrap();
            tokio::spawn(async move {
                loop {
                    let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                    match out.read_buf(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if tx.send(Ok(buf.freeze())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = child.kill().await;
            });
            Ok(("audio/aac".into(), None, rx))
        }
        Plan::Aac { path, seek_ms, filter } => {
            use tokio::io::AsyncReadExt;
            let bin = ffmpeg.ok_or_else(|| std::io::Error::other("ffmpeg not available"))?;
            let (mut cmd, path, protocols) = local_worker(&bin, &path)?;
            cmd.args(["-hide_banner", "-loglevel", "error"]);
            if seek_ms > 0 {
                cmd.args(["-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)]);
            }
            cmd.args(protocols).arg("-i").arg(&path).args(["-map", "0:a:0", "-vn"]);
            if let Some(f) = &filter {
                cmd.args(["-af", f]);
            }
            // One thread, so the same request gives the same bytes (resuming
            // after a dropped connection skips what the player already has).
            cmd.args(["-threads", "1", "-ar", "44100", "-ac", "2", "-c:a", "aac", "-b:a", "192k", "-f", "adts", "-"])
                .stdout(std::process::Stdio::piped()).stdin(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = cmd.spawn()?;
            let mut out = child.stdout.take().unwrap();
            tokio::spawn(async move {
                loop {
                    let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                    match out.read_buf(&mut buf).await {
                        Ok(0) => break,
                        Ok(_) => if tx.send(Ok(buf.freeze())).await.is_err() { return },
                        Err(err) => { let _ = tx.send(Err(err)).await; return },
                    }
                }
                if !child.wait().await.is_ok_and(|status| status.success()) {
                    let _ = tx.send(Err(std::io::Error::other("AAC encoder failed"))).await;
                }
            });
            Ok(("audio/aac".into(), None, rx))
        }
        Plan::LowBandwidth { path, seek_ms, filter } => {
            use tokio::io::AsyncReadExt;
            let bin = ffmpeg.ok_or_else(|| std::io::Error::other("ffmpeg not available"))?;
            let (mut cmd, path, protocols) = local_worker(&bin, &path)?;
            cmd.args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)])
                .args(protocols).arg("-i").arg(&path).args(["-map", "0:a:0"]);
            if let Some(f) = &filter {
                cmd.args(["-af", f]);
            }
            cmd.args(["-ar", "44100", "-ac", "2", "-c:a", "libmp3lame", "-b:a", "128k", "-f", "mp3", "-"])
                .stdout(std::process::Stdio::piped()).stdin(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = cmd.spawn()?;
            let mut out = child.stdout.take().unwrap();
            tokio::spawn(async move {
                let mut bytes = vec![0; 8192];
                loop {
                    match out.read(&mut bytes).await {
                        Ok(0) => break,
                        Ok(n) => if tx.send(Ok(Bytes::copy_from_slice(&bytes[..n]))).await.is_err() { return },
                        Err(err) => { let _ = tx.send(Err(err)).await; return },
                    }
                }
                if !child.wait().await.is_ok_and(|status| status.success()) {
                    let _ = tx.send(Err(std::io::Error::other("MP3 encoder failed"))).await;
                }
            });
            Ok(("audio/mpeg".into(), None, rx))
        }
        Plan::Ffmpeg { input, seek_ms, out_rate, pcm, filter } => {
            use tokio::io::AsyncReadExt;
            let bin = ffmpeg.ok_or_else(|| std::io::Error::other("ffmpeg not available"))?;
            let (mut cmd, path, protocols) = input.worker(&bin)?;
            cmd.args(["-hide_banner", "-loglevel", "error"]);
            if seek_ms > 0 {
                cmd.args(["-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)]);
            }
            cmd.args(protocols).arg("-i").arg(&path).args(["-map", "0:a:0", "-ac", "2"]);
            if let Some(f) = &filter {
                cmd.args(["-af", f]);
            }
            if let Some(r) = out_rate {
                cmd.args(["-ar", &r.to_string()]);
            }
            if pcm {
                cmd.args(["-f", "s16le", "-acodec", "pcm_s16le", "-"]);
            } else {
                cmd.args(["-sample_fmt", "s16", "-f", "flac", "-compression_level", "0", "-"]);
            }
            cmd.stdout(std::process::Stdio::piped()).stdin(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = cmd.spawn()?;
            let mut out = child.stdout.take().unwrap();
            tokio::spawn(async move {
                loop {
                    let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                    match out.read_buf(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if tx.send(Ok(buf.freeze())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = child.kill().await;
            });
            Ok((if pcm { "audio/L16".into() } else { "audio/flac".into() }, None, rx))
        }
        Plan::Shared { key, url, start, from_ms, on_demand, carry } => {
            drop(tx);
            let rx = crate::shared::open(&key, &url, start, from_ms, on_demand, carry, ffmpeg);
            Ok((carry.map_or("audio/L16;rate=44100;channels=2", Carry::mime).into(), None, rx))
        }
        Plan::Passthrough { input, seek_ms, carry } => {
            use tokio::io::AsyncReadExt;
            let bin = ffmpeg.ok_or_else(|| std::io::Error::other("ffmpeg not available"))?;
            let (mut cmd, path, protocols) = input.worker(&bin)?;
            cmd.args(["-hide_banner", "-loglevel", "error"]);
            if protocols == INTERNET_PROTOCOLS {
                cmd.args(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "10"]);
            }
            if seek_ms > 0 {
                cmd.args(["-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)]);
            }
            cmd.args(protocols).arg("-i").arg(&path).args(["-map", "0:a:0", "-vn"]).args(carry.ffmpeg_args())
                .stdout(std::process::Stdio::piped()).stdin(std::process::Stdio::null()).kill_on_drop(true);
            let mut child = cmd.spawn()?;
            let mut out = child.stdout.take().unwrap();
            tokio::spawn(async move {
                loop {
                    let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                    match out.read_buf(&mut buf).await {
                        Ok(0) => break,
                        Ok(_) => if tx.send(Ok(buf.freeze())).await.is_err() { return },
                        Err(err) => { let _ = tx.send(Err(err)).await; return },
                    }
                }
                if !child.wait().await.is_ok_and(|status| status.success()) {
                    let _ = tx.send(Err(std::io::Error::other("couldn't fetch the episode"))).await;
                }
            });
            Ok((carry.mime().into(), None, rx))
        }
        Plan::Remote { url } => {
            let client = crate::outbound::client()
                .build()
                .map_err(std::io::Error::other)?;
            let resp = client.get(crate::outbound::url(&url).map_err(std::io::Error::other)?).send().await.map_err(std::io::Error::other)?;
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("audio/mpeg")
                .to_string();
            tokio::spawn(async move {
                use futures_util::StreamExt;
                let mut s = resp.bytes_stream();
                while let Some(chunk) = s.next().await {
                    match chunk {
                        Ok(b) => {
                            if tx.send(Ok(b)).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(std::io::Error::other(e))).await;
                            break;
                        }
                    }
                }
            });
            Ok((ct, None, rx))
        }
    }
}

/// Decode with ffmpeg to raw little-endian PCM in the given format (used
/// when the built-in decoder fails on a file).
fn ffmpeg_pcm_blocking(bin: &Path, path: &Path, seek_ms: u32, rate: u32, bits: u8, channels: u8, tx: &mpsc::Sender<Result<Bytes, std::io::Error>>) {
    use std::io::Read;
    let Ok((mut cmd, input)) = crate::media_worker::local(bin, path) else { return };
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if seek_ms > 0 {
        cmd.args(["-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)]);
    }
    let (fmt, codec) = if bits == 24 { ("s24le", "pcm_s24le") } else { ("s16le", "pcm_s16le") };
    cmd.args(["-protocol_whitelist", "file", "-i"]).arg(input).args(["-map", "0:a:0", "-ac", &channels.to_string(), "-ar", &rate.to_string(), "-f", fmt, "-acodec", codec, "-"]);
    cmd.stdout(std::process::Stdio::piped()).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        tracing::warn!("couldn't start ffmpeg for {}", path.display());
        return;
    };
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; CHUNK];
    loop {
        match out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.blocking_send(Ok(Bytes::copy_from_slice(&buf[..n]))).is_err() {
                    break;
                }
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

struct PcmWriter<'a> {
    tx: &'a mpsc::Sender<Result<Bytes, std::io::Error>>,
    sent: &'a std::sync::atomic::AtomicBool,
    buf: Vec<u8>,
    bits: u8,
}

impl PcmWriter<'_> {
    #[inline]
    fn push_i32(&mut self, s: i32) {
        if self.bits == 24 {
            let v = s >> 8;
            self.buf.extend_from_slice(&v.to_le_bytes()[0..3]);
        } else {
            self.buf.extend_from_slice(&((s >> 16) as i16).to_le_bytes());
        }
    }
    #[inline]
    fn push_f32(&mut self, s: f32) {
        let v = (s.clamp(-1.0, 1.0) as f64 * 2147483647.0) as i32;
        self.push_i32(v);
    }
    /// Returns false when the receiver went away.
    fn flush(&mut self, force: bool) -> bool {
        if self.buf.len() >= CHUNK || (force && !self.buf.is_empty()) {
            let b = Bytes::from(std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK + 8192)));
            self.sent.store(true, std::sync::atomic::Ordering::Relaxed);
            return self.tx.blocking_send(Ok(b)).is_ok();
        }
        true
    }
}

pub fn decode_pcm(
    path: &Path,
    seek_ms: u32,
    out_rate: u32,
    bits: u8,
    channels: u8,
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    sent: &std::sync::atomic::AtomicBool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let file = std::fs::File::open(path)?;
    decode_source(Box::new(file), Some(path), seek_ms, out_rate, bits, channels, tx, sent)
}

// The network worker reads only a pipe. Keep URL handling in the parent.
pub fn decode_pipe(segmented: bool) -> std::io::Result<()> {
    use std::io::Write;
    let (tx, mut rx) = mpsc::channel(2);
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        let mut out = std::io::stdout().lock();
        while let Some(bytes) = rx.blocking_recv() {
            let bytes: Result<Bytes, std::io::Error> = bytes;
            out.write_all(&bytes?)?;
        }
        out.flush()
    });
    let input: Box<dyn std::io::Read + Send + Sync> = if segmented {
        Box::new(crate::adaptive::Segments::new(std::io::stdin()))
    } else { Box::new(std::io::stdin()) };
    let src = symphonia::core::io::ReadOnlySource::new(input);
    let result = decode_source(Box::new(src), None, 0, 44100, 16, 2, &tx, &Default::default());
    drop(tx);
    writer.join().map_err(|_| std::io::Error::other("PCM pipe closed"))??;
    result.map_err(std::io::Error::other)
}

#[allow(clippy::too_many_arguments)]
fn decode_source(
    source: Box<dyn symphonia::core::io::MediaSource>,
    path: Option<&Path>, seek_ms: u32, out_rate: u32, bits: u8, channels: u8,
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    sent: &std::sync::atomic::AtomicBool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SErr;
    use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    use symphonia::core::units::Time;

    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.and_then(Path::extension).and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions { enable_gapless: true, ..Default::default() },
        &MetadataOptions::default(),
    )?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let src_rate = track.codec_params.sample_rate.unwrap_or(out_rate);
    if !(1..=2).contains(&channels) || !(1000..=768000).contains(&out_rate)
        || !(1000..=768000).contains(&src_rate) {
        return Err("unsupported audio format".into());
    }
    static CODECS: std::sync::LazyLock<symphonia::core::codecs::CodecRegistry> = std::sync::LazyLock::new(|| {
        let mut registry = symphonia::core::codecs::CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_all::<symphonia_adapter_libopus::OpusDecoder>();
        registry
    });
    let mut decoder = CODECS.make(&track.codec_params, &DecoderOptions::default())?;
    if seek_ms > 0 {
        format.seek(
            SeekMode::Accurate,
            SeekTo::Time { time: Time::from(seek_ms as f64 / 1000.0), track_id: Some(track_id) },
        )?;
        decoder.reset();
    }
    let ch_out = channels as usize;
    let mut w = PcmWriter { tx, sent, buf: Vec::with_capacity(CHUNK + 8192), bits };
    let resample = src_rate != out_rate;
    let mut resampler: Option<rubato::FftFixedIn<f32>> = None;
    let mut pending: Vec<Vec<f32>> = vec![Vec::new(); ch_out];
    let mut ibuf: Option<SampleBuffer<i32>> = None;
    let mut fbuf: Option<SampleBuffer<f32>> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SErr::ResetRequired) => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SErr::DecodeError(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let spec = *decoded.spec();
        let nch = spec.channels.count();
        if nch == 0 || decoded.capacity() > (4 << 20) / nch || decoded.frames() > decoded.capacity() {
            return Err("invalid decoded audio buffer".into());
        }
        let frames = decoded.frames();
        if !resample {
            let sb = ibuf.get_or_insert_with(|| SampleBuffer::<i32>::new(decoded.capacity() as u64, spec));
            if sb.capacity() < decoded.capacity() * nch {
                *sb = SampleBuffer::<i32>::new(decoded.capacity() as u64, spec);
            }
            sb.copy_interleaved_ref(decoded);
            let s = sb.samples();
            for f in 0..frames {
                for c in 0..ch_out {
                    let src_c = if c < nch { c } else { 0 };
                    w.push_i32(s[f * nch + src_c]);
                }
            }
        } else {
            let sb = fbuf.get_or_insert_with(|| SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
            if sb.capacity() < decoded.capacity() * nch {
                *sb = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
            }
            sb.copy_interleaved_ref(decoded);
            let s = sb.samples();
            for f in 0..frames {
                for (c, p) in pending.iter_mut().enumerate() {
                    let src_c = if c < nch { c } else { 0 };
                    p.push(s[f * nch + src_c]);
                }
            }
            let rs = match resampler.as_mut() {
                Some(r) => r,
                None => {
                    resampler = Some(rubato::FftFixedIn::<f32>::new(src_rate as usize, out_rate as usize, 1024, 2, ch_out)?);
                    resampler.as_mut().unwrap()
                }
            };
            use rubato::Resampler;
            while pending[0].len() >= rs.input_frames_next() {
                let n = rs.input_frames_next();
                let chunk: Vec<&[f32]> = pending.iter().map(|p| &p[..n]).collect();
                let out = rs.process(&chunk, None)?;
                for p in pending.iter_mut() {
                    p.drain(..n);
                }
                for i in 0..out[0].len() {
                    for ch in out.iter() {
                        w.push_f32(ch[i]);
                    }
                }
            }
        }
        if !w.flush(false) {
            return Ok(()); // player hung up
        }
    }
    if let Some(rs) = resampler.as_mut() {
        use rubato::Resampler;
        if !pending[0].is_empty() {
            let chunk: Vec<&[f32]> = pending.iter().map(|p| p.as_slice()).collect();
            if let Ok(out) = rs.process_partial(Some(&chunk), None) {
                for i in 0..out[0].len() {
                    for ch in out.iter() {
                        w.push_f32(ch[i]);
                    }
                }
            }
        }
    }
    w.flush(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn caps(f: &[&str], max: u32) -> Caps {
        Caps { formats: f.iter().map(|s| s.to_string()).collect(), max_rate: max, max_bits: 24 }
    }
    /// FLAC_TEST=<file.flac> cargo test flac_seek_real -- --ignored
    #[test]
    #[ignore]
    fn flac_seek_real() {
        let path = std::path::PathBuf::from(std::env::var("FLAC_TEST").unwrap());
        for ms in [1000, 28011, 61500, 150000] {
            let Some((h, o)) = flac_seek_point(&path, ms) else { panic!("no seek point at {ms}") };
            let data = std::fs::read(&path).unwrap();
            let mut out = data[..h as usize].to_vec();
            out.extend_from_slice(&data[o as usize..]);
            let tmp = std::env::temp_dir().join(format!("seek-{ms}.flac"));
            std::fs::write(&tmp, out).unwrap();
            println!("{ms} ms -> header {h}, frame at {o}: {}", tmp.display());
        }
    }
    #[test]
    fn aac_goes_as_aac_to_aac_players() {
        let p = std::path::Path::new("/x/book.m4a");
        let aac = SourceInfo { format: Format::Aac, sample_rate: 44100, bits: 16, channels: 2 };
        let caps = |f: &[&str]| Caps { formats: f.iter().map(|s| s.to_string()).collect(), max_rate: 48000, max_bits: 24 };
        let (pl, fmt) = plan(p, aac, &caps(&["aac", "pcm"]), 5000, true).unwrap();
        assert!(matches!(pl, Plan::Adts { seek_ms: 5000, .. }));
        assert_eq!(fmt.format, b'a');
        // Without AAC (or without ffmpeg to unwrap it) it's decoded as before.
        assert!(!matches!(plan(p, aac, &caps(&["pcm"]), 0, true).unwrap().0, Plan::Adts { .. }));
        assert!(!matches!(plan(p, aac, &caps(&["aac", "pcm"]), 0, false).unwrap().0, Plan::Adts { .. }));
    }
    #[test]
    fn planning() {
        assert_eq!(best_rate(0, 48000), 44100);
        assert!(best_rate(u32::MAX, u32::MAX - 1) < u32::MAX);
        let p = Path::new("/x.flac");
        let flac = SourceInfo { format: Format::Flac, sample_rate: 44100, bits: 16, channels: 2 };
        let (pl, f) = plan(p, flac, &caps(&["flc", "pcm"], 192000), 0, false).unwrap();
        assert!(matches!(pl, Plan::Direct { .. }));
        assert_eq!(f.format, b'f');
        let (pl, f) = plan(p, flac, &caps(&["flc", "pcm"], 192000), 5000, false).unwrap();
        assert!(matches!(pl, Plan::Pcm { seek_ms: 5000, out_rate: 44100, bits: 16, .. }));
        assert_eq!(f.sample_rate, b'3');
        let hires = SourceInfo { format: Format::Flac, sample_rate: 96000, bits: 24, channels: 2 };
        let (pl, _) = plan(p, hires, &caps(&["flc", "pcm"], 48000), 0, false).unwrap();
        assert!(matches!(pl, Plan::Pcm { out_rate: 48000, bits: 24, .. }));
        let opus = SourceInfo { format: Format::Opus, sample_rate: 48000, bits: 16, channels: 2 };
        assert!(matches!(plan(p, opus, &caps(&["ops"], 48000), 0, false).unwrap().0, Plan::Direct { .. }));
        assert!(matches!(plan(p, opus, &caps(&["pcm"], 44100), 1200, false).unwrap().0, Plan::Pcm { out_rate: 44100, .. }));
        let wv = SourceInfo { format: Format::WavPack, sample_rate: 44100, bits: 16, channels: 2 };
        assert!(plan(p, wv, &caps(&["flc", "pcm"], 48000), 0, false).is_none());
        assert!(matches!(plan(p, wv, &caps(&["flc", "pcm"], 48000), 0, true).unwrap().0, Plan::Ffmpeg { pcm: false, .. }));
        let (pl, f) = plan(p, wv, &caps(&["pcm"], 48000), 0, true).unwrap();
        assert!(matches!(pl, Plan::Ffmpeg { pcm: true, out_rate: Some(44100), .. }));
        assert_eq!(f.format, b'p');
        assert_eq!(best_rate(176400, 96000), 88200);
        assert_eq!(best_rate(192000, 48000), 48000);
    }
}
