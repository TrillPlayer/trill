//! Audio delivery: format negotiation per player, and the HTTP stream
//! endpoint players fetch audio from.
//!
//! Strategy (cheapest first):
//! 1. **Direct**: send the file untouched when the player decodes it natively
//!    and no seek is needed (zero CPU, zero copies beyond the socket).
//! 2. **Re-wrapped**: MP3 from part-way, or AAC out of its MP4 wrapper, cut
//!    at a frame without decoding.
//! 3. **PCM**: decoded in Trill's sandboxed audio worker (`crate::audio`):
//!    seeks, the formats a player can't decode, hi-res downsampling for older
//!    hardware, and a player's sound settings.
//! 4. **Encoded**: AAC for players away from home, MP3 for low bandwidth.

use crate::library::Format;
use crate::slimproto::StrmFormat;
use bytes::Bytes;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
pub use crate::audio::dsp::Sound;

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
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Input {
    File(PathBuf),
    Internet(String),
}

/// Plans serialise so the streamer (`crate::streamer`) can serve them; the
/// ones holding in-process state (`Live`) never leave the main server.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Plan {
    /// A temporary LAN input. Old stream requests cannot keep it alive.
    #[serde(skip)]
    Live { input: std::sync::Weak<crate::casting::Input>, start: u64, rate:u32 },
    /// An announcement mixed over `base` (`None`: by itself), from `start_ms`
    /// into the mix. `token`: only for the live session that carries it.
    #[serde(skip)]
    Mixed { mix: std::sync::Arc<crate::announce::Mix>, base: Option<Box<Plan>>, start_ms: u32, rate: u32, song: f32, out: crate::announce::mix::Out, token: Option<String> },
    Direct { path: PathBuf, mime: String },
    /// A FLAC file from part-way: its header, then the file from the frame
    /// at `offset` (as Lyrion does), so nothing is decoded.
    FlacFrom { path: PathBuf, header_end: u64, offset: u64 },
    /// AAC in an MP4 file (.m4a), taken out of the MP4 wrapper as plain AAC
    /// frames (ADTS) for players that decode AAC: nothing is decoded.
    Adts { path: PathBuf, seek_ms: u32 },
    /// Decoded, with the player's sound settings if it has any. Sent as
    /// FLAC (`flac`) to players that take it: raw PCM is 1.4 Mbit/s, more
    /// than a player on poor Wi-Fi can always get.
    Pcm { path: PathBuf, seek_ms: u32, out_rate: u32, bits: u8, channels: u8, sound: Option<Sound>, flac: bool },
    /// Re-encoded as MP3 at `kbps`, for a player whose connection can't
    /// carry the audio as it is (mono at 48 kbit/s and below).
    LowBandwidth { path: PathBuf, seek_ms: u32, sound: Option<Sound>, kbps: u32 },
    /// Lossless audio as AAC, for a player reached through the relay.
    Aac { path: PathBuf, seek_ms: u32, sound: Option<Sound> },
    /// An internet source fetched once per group into a shared buffer: PCM,
    /// or compressed (`carry`) for a lone player that decodes it itself.
    Shared { key: String, url: String, start: u64, from_ms: u32, on_demand: bool, carry: Option<Carry> },
    /// A recorded internet source (a podcast episode) passed on compressed,
    /// for a lone player that decodes it itself. Resumable.
    Passthrough { input: Input, seek_ms: u32, carry: Carry },
}

/// How compressed internet audio goes on to a player that decodes it itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Carry {
    /// MP3 as it comes.
    Mp3,
    /// FLAC as it comes.
    Flac,
    /// As AAC-LC in ADTS frames: the source's own frames when they are
    /// plain AAC-LC no faster than `max_rate` (BBC's HLS, for one);
    /// otherwise (HE-AAC, Ogg and the rest, which the player can't decode
    /// as they come) converted. The worker decides from the first frames.
    /// `he`: the player decodes HE-AAC (v1 and v2) too, so that is kept as
    /// well. `max_kbps`: what the player's connection should carry (0: no
    /// limit), for choosing an HLS rendition and any conversion's bitrate.
    Aac { max_rate: u32, he: bool, max_kbps: u32 },
}

impl Carry {
    /// From the source's detected format (a strm format letter).
    pub fn for_source(url: &str, format: u8, tunnelled: bool, caps: &Caps, max_kbps: u32) -> Carry {
        let aac = Carry::Aac { max_rate: caps.max_rate, he: caps.has("heaac"), max_kbps };
        match format {
            _ if url.contains(".m3u8") => aac,
            b'm' => Carry::Mp3,
            b'f' if !tunnelled => Carry::Flac,
            _ => aac,
        }
    }

    /// Which HLS rendition to take for this player.
    pub fn want(self) -> crate::adaptive::Want {
        match self {
            Carry::Aac { he, max_kbps, .. } => crate::adaptive::Want { max_kbps, aac: true, he },
            _ => crate::adaptive::Want::default(),
        }
    }

    pub fn strm(self) -> StrmFormat {
        StrmFormat::auto(match self { Carry::Mp3 => b'm', Carry::Flac => b'f', Carry::Aac { .. } => b'a' })
    }

    pub fn mime(self) -> &'static str {
        match self { Carry::Mp3 => "audio/mpeg", Carry::Flac => "audio/flac", Carry::Aac { .. } => "audio/aac" }
    }

}

impl Plan {
    /// Can the stream be made again byte for byte, so a player that lost its
    /// connection can carry on from the byte it got to?
    pub fn resumable(&self) -> bool {
        matches!(self, Plan::Direct { .. } | Plan::FlacFrom { .. } | Plan::Adts { .. } | Plan::Aac { .. } | Plan::Passthrough { .. }
            | Plan::Pcm { .. })
            || matches!(self, Plan::Mixed { base: Some(base), token: None, .. } if matches!(**base, Plan::Pcm { .. }))
    }

    /// Can the streamer serve it? Live inputs and shared internet buffers
    /// live in the main server's memory, so they stay there.
    pub fn portable(&self) -> bool {
        !matches!(self, Plan::Live { .. } | Plan::Mixed { .. } | Plan::Shared { .. } | Plan::Passthrough { input: Input::Internet(_), .. })
    }

    /// Is the audio sent without loss (so worth compressing over a slow link)?
    pub fn lossless(&self) -> bool {
        match self {
            Plan::Direct { mime, .. } => mime == "audio/flac",
            Plan::FlacFrom { .. } | Plan::Pcm { .. } => true,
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

fn decodes(f: Format) -> bool {
    !matches!(f, Format::Other)
}

/// A player's sound settings, if they change anything. See [`Sound`].
pub fn sound(soften: u8, even_out: u8, balance: i8) -> Option<Sound> {
    Sound::new(soften, even_out, balance)
}

/// A file with sound settings: always decoded, in stereo.
pub fn sound_plan(path: &Path, src: SourceInfo, caps: &Caps, seek_ms: u32, sound: Sound) -> (Plan, StrmFormat) {
    let rate = best_rate(src.sample_rate, caps.max_rate);
    decoded(Plan::Pcm { path: path.to_path_buf(), seek_ms, out_rate: rate, bits: 16, channels: 2, sound: Some(sound), flac: false }, caps)
}

/// The same audio for every player in a group: an MP3 that would go as it is
/// gets decoded here instead, as players trim the silence that encoders add
/// by different rules. `raw`: uncompressed, even if the player takes FLAC.
pub fn level(plan: Plan, fmt: StrmFormat, src: SourceInfo, caps: &Caps, raw: bool) -> (Plan, StrmFormat) {
    let (path, seek_ms) = match plan {
        Plan::Direct { path, mime } if mime == "audio/mpeg" => (path, 0),
        Plan::Passthrough { input: Input::File(path), seek_ms, carry: Carry::Mp3 } => (path, seek_ms),
        plan => return (plan, fmt),
    };
    let (out_rate, bits, channels) = (best_rate(src.sample_rate, caps.max_rate), 16, src.channels.clamp(1, 2));
    let plan = Plan::Pcm { path, seek_ms, out_rate, bits, channels, sound: None, flac: false };
    if raw { (plan, StrmFormat::pcm(out_rate, bits, channels)) } else { decoded(plan, caps) }
}

/// Decoded audio as FLAC for a player that takes it, else raw PCM.
fn decoded(plan: Plan, caps: &Caps) -> (Plan, StrmFormat) {
    match plan {
        Plan::Pcm { path, seek_ms, out_rate, bits, channels, sound, .. } if caps.has("flc") =>
            (Plan::Pcm { path, seek_ms, out_rate, bits, channels, sound, flac: true }, StrmFormat::auto(b'f')),
        Plan::Pcm { out_rate, bits, channels, .. } => {
            let fmt = StrmFormat::pcm(out_rate, bits, channels);
            (plan, fmt)
        }
        plan => unreachable!("not a decoded plan: {plan:?}"),
    }
}

/// How a stream reaches the player, for people: ("direct" | "decoded" |
/// "converted" | "internet", why the server had to step in).
pub fn describe(plan: &Plan, src: Option<SourceInfo>, caps: &Caps, shared_by_group: bool) -> (&'static str, Option<String>) {
    let fmt = src.map(|s| format!("{:?}", s.format).to_uppercase()).unwrap_or_default();
    let too_fast = src.filter(|s| s.sample_rate > caps.max_rate).map(|s| format!("{} kHz is more than this player takes ({} kHz)", s.sample_rate as f64 / 1000.0, caps.max_rate as f64 / 1000.0));
    match plan {
        Plan::Direct { .. } | Plan::FlacFrom { .. } | Plan::Adts { .. } => ("direct", None),
        Plan::Pcm { sound: Some(_), .. } => ("converted", Some("of this player's sound settings".into())),
        // It could have had the MP3 itself: see `level`.
        Plan::Pcm { .. } if too_fast.is_none() && caps.has("mp3") && src.is_some_and(|s| matches!(s.format, Format::Mp3)) =>
            ("decoded", Some("players in its group trim MP3s differently, so they all get the same audio".into())),
        Plan::Pcm { seek_ms, .. } => {
            let why = too_fast
                .or_else(|| (*seek_ms > 0).then(|| "it started part-way through".to_string()))
                .or_else(|| (!fmt.is_empty()).then(|| format!("this player can't play {fmt}")));
            ("decoded", why)
        }
        Plan::LowBandwidth { kbps, .. } => ("converted", Some(format!("this player's connection is slow, so it gets {kbps} kbit/s MP3"))),
        Plan::Aac { .. } => ("converted", Some("the player is away from home, so it gets compressed audio".into())),
        Plan::Passthrough { input: Input::File(_), .. } => ("direct", None),
        // The worker keeps plain AAC-LC as it comes and converts the rest.
        Plan::Shared { url, carry: Some(Carry::Aac { .. }), .. } | Plan::Passthrough { input: Input::Internet(url), carry: Carry::Aac { .. }, .. } =>
            match crate::shared::aac_kept(url) {
                Some(true) => ("internet", None),
                Some(false) => ("converted", Some("the player can't decode this source's own audio".into())),
                None => ("internet", Some("its AAC goes as it comes if the player can decode it".into())),
            },
        Plan::Shared { carry: Some(_), .. } | Plan::Passthrough { .. } => ("internet", None),
        Plan::Shared { .. } if shared_by_group => ("decoded", Some("the active players share one copy of the stream".into())),
        Plan::Shared { url, .. } if url.contains(".m3u8") => ("decoded", Some("the station sends its audio in HLS segments".into())),
        Plan::Mixed { .. } => ("decoded", Some("an announcement was mixed into it".into())),
        Plan::Shared { .. } | Plan::Live { .. } => ("decoded", None),
    }
}

pub fn plan(path: &Path, src: SourceInfo, caps: &Caps, seek_ms: u32) -> Option<(Plan, StrmFormat)> {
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
            return Some((Plan::Direct { path: path.to_path_buf(), mime: mime.into() }, StrmFormat::auto(code)));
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
    if seek_ms > 0 && rate_ok && matches!(src.format, Format::Mp3) && caps.has("mp3") {
        return Some((Plan::Passthrough { input: Input::File(path.to_owned()), seek_ms, carry: Carry::Mp3 }, StrmFormat::auto(b'm')));
    }
    // AAC players get the AAC itself, just out of its MP4 wrapper.
    if matches!(src.format, Format::Aac) && caps.has("aac") && rate_ok {
        return Some((Plan::Adts { path: path.to_path_buf(), seek_ms }, StrmFormat { format: b'a', sample_size: b'2', sample_rate: b'?', channels: b'?', endian: b'?' }));
    }
    let out_rate = best_rate(src.sample_rate, caps.max_rate);
    if decodes(src.format) {
        let channels = src.channels.clamp(1, 2);
        let bits = if src.bits > 16 && caps.max_bits >= 24 && src.format.lossless() { 24 } else { 16 };
        return Some(decoded(Plan::Pcm { path: path.to_path_buf(), seek_ms, out_rate, bits, channels, sound: None, flac: false }, caps));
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

const CHUNK: usize = 64 * 1024;

/// About how many kbit/s a plan for a library file sends, given the
/// file's own bitrate (0 if unknown): what a slow link has to carry.
pub fn estimated_kbps(plan: &Plan, file_kbps: u32) -> u32 {
    let file = if file_kbps > 0 { file_kbps } else { 320 };
    match plan {
        Plan::Direct { .. } | Plan::FlacFrom { .. } | Plan::Adts { .. } | Plan::Passthrough { .. } => file,
        Plan::LowBandwidth { kbps, .. } => *kbps,
        Plan::Aac { .. } => 192,
        // Lossless FLAC of decoded audio: about half of raw PCM for music,
        // less for speech. Never less than the file itself.
        Plan::Pcm { out_rate, bits, channels, flac: true, .. } => (out_rate * u32::from(*bits) * u32::from(*channels) / 2000).max(file),
        Plan::Pcm { out_rate, bits, channels, flac: false, .. } => out_rate * u32::from(*bits) * u32::from(*channels) / 1000,
        Plan::Live { rate, .. } => rate * 32 / 1000,
        Plan::Mixed { rate, out, .. } => match out {
            crate::announce::mix::Out::Pcm => rate * 32 / 1000,
            crate::announce::mix::Out::Flac => rate * 32 / 1500,
            crate::announce::mix::Out::Aac(bitrate) => bitrate / 1000,
        },
        Plan::Shared { .. } => 1411,
    }
}

/// The MP3 bitrates a slow player steps down through.
pub const LOW_BANDWIDTH_KBPS: [u32; 6] = [192, 128, 96, 64, 48, 32];

/// (rate, bits, channels) when a plan produces raw PCM.
pub fn pcm_format(plan: &Plan) -> Option<(u32, u8, u8)> {
    match plan {
        Plan::Pcm { out_rate, bits, channels, flac: false, .. } => Some((*out_rate, *bits, *channels)),
        Plan::Live { rate, .. } | Plan::Mixed { rate, out: crate::announce::mix::Out::Pcm, .. } => Some((*rate,16,2)),
        Plan::Shared { carry: None, .. } => Some((crate::shared::RATE, 16, 2)),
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
pub async fn open(plan: Plan) -> std::io::Result<(String, Option<u64>, ByteRx)> {
    use crate::announce::mix::{Base, Out, open as mixed};
    let Plan::Mixed { mix, base, start_ms, rate, song, out, .. } = plan else { return open_one(plan).await };
    let base = match base {
        None => Base::None,
        Some(plan) if matches!(*plan, Plan::Pcm { .. }) => Base::File(open_one(*plan).await?.2),
        Some(plan) => Base::Live(open_one(*plan).await?.2),
    };
    let mime = match out {
        Out::Pcm => format!("audio/L16;rate={rate};channels=2"),
        Out::Flac => "audio/flac".into(),
        Out::Aac(_) => "audio/aac".into(),
    };
    Ok((mime, None, mixed(mix, rate, start_ms, song, base, out)?))
}

async fn open_one(plan: Plan) -> std::io::Result<(String, Option<u64>, ByteRx)> {
    use crate::audio::job::{self, Output};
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
        Plan::Pcm { path, seek_ms, out_rate, bits, channels, sound, flac: true } => {
            Ok(("audio/flac".into(), None, job::file(&path, Output::FlacStream { rate: out_rate, bits, channels }, seek_ms, sound, "decoder failed")?))
        }
        Plan::Pcm { path, seek_ms, out_rate, bits, channels, sound, flac: false } => {
            let mime = format!("audio/L{bits};rate={out_rate};channels={channels}");
            Ok((mime, None, job::file(&path, Output::Pcm { rate: out_rate, bits, channels }, seek_ms, sound, "decoder failed")?))
        }
        Plan::Adts { path, seek_ms } => Ok(("audio/aac".into(), None, job::file(&path, Output::Adts, seek_ms, None, "couldn't unwrap the AAC")?)),
        // The same request gives the same bytes, so a player that lost its
        // connection can carry on from the byte it got to.
        Plan::Aac { path, seek_ms, sound } => {
            Ok(("audio/aac".into(), None, job::file(&path, Output::Aac { rate: 44100, bitrate: 192_000 }, seek_ms, sound, "AAC encoder failed")?))
        }
        Plan::LowBandwidth { path, seek_ms, sound, kbps } => Ok(("audio/mpeg".into(), None, job::mp3(&path, seek_ms, sound, kbps)?)),
        Plan::Live { input, start, rate } => {
            let tee = input.upgrade().ok_or_else(|| std::io::Error::other("Cast ended"))?;
            Ok((format!("audio/L16;rate={rate};channels=2"), None, crate::shared::read(tee.tee.clone(), start)))
        }
        Plan::Mixed { .. } => Err(std::io::Error::other("a mix inside a mix")),
        Plan::Shared { key, url, start, from_ms, on_demand, carry } => {
            drop(tx);
            let rx = crate::shared::open(&key, &url, start, from_ms, on_demand, carry);
            Ok((carry.map_or("audio/L16;rate=44100;channels=2", Carry::mime).into(), None, rx))
        }
        Plan::Passthrough { input: Input::File(path), seek_ms, carry } => {
            let output = match carry {
                Carry::Mp3 => Output::Mp3,
                Carry::Aac { .. } => Output::Aac { rate: 44100, bitrate: 160_000 },
                Carry::Flac => return Err(std::io::Error::other("FLAC files go direct")),
            };
            Ok((carry.mime().into(), None, job::file(&path, output, seek_ms, None, "couldn't pass the file on")?))
        }
        Plan::Passthrough { input: Input::Internet(url), seek_ms, carry } => {
            Ok((carry.mime().into(), None, crate::shared::passthrough(&url, seek_ms, carry)))
        }
    }
}

/// The HTTP response for a stream request: the same for the main server
/// and the streamer. `framed`: a native Trill player's resumable stream,
/// from byte `offset`. `wav`: raw PCM wrapped as WAV (for Cast devices).
pub async fn respond(plan: Plan, framed: bool, offset: u64, wav: bool, cast_peer: bool) -> axum::response::Response {
    use axum::body::Body;
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    let paced = matches!(plan, Plan::LowBandwidth { .. });
    if framed {
        let frame_bytes = pcm_format(&plan).map(|(_, bits, channels)| u64::from(bits / 8) * u64::from(channels));
        // Raw PCM resumes on a whole frame; compressed audio at any byte.
        if !plan.resumable() || frame_bytes.is_some_and(|width| !offset.is_multiple_of(width)) || wav {
            return (StatusCode::BAD_REQUEST, "invalid native PCM request").into_response();
        }
    } else if offset != 0 {
        return (StatusCode::BAD_REQUEST, "PCM resume requires a native stream").into_response();
    }
    let wav = if wav { pcm_format(&plan) } else { None };
    match open(plan).await {
        Ok((mime, len, rx)) => {
            let (mime, rx) = match wav {
                Some((rate, bits, ch)) if mime.starts_with("audio/L") => ("audio/wav".to_string(), with_wav_header(rx, rate, bits, ch)),
                _ => (mime, rx),
            };
            let body = if framed {
                use futures_util::StreamExt;
                let chunks = resume_from(rx, offset).map(|part| part.map(|bytes| {
                    use bytes::BufMut;
                    let mut frame = bytes::BytesMut::with_capacity(4 + bytes.len());
                    frame.put_u32(bytes.len() as u32);
                    frame.extend_from_slice(&bytes);
                    frame.freeze()
                }));
                Body::from_stream(chunks.chain(futures_util::stream::once(async {
                    Ok::<_, std::io::Error>(Bytes::from_static(&[0; 4]))
                })))
            } else if paced {
                Body::from_stream(pace_mp3(rx))
            } else {
                Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) }))
            };
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(&mime).unwrap_or(HeaderValue::from_static("audio/flac")));
            headers.insert(header::SERVER, HeaderValue::from_static(crate::PRODUCT_NAME));
            headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
            if cast_peer {
                headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static(crate::cast::RECEIVER_ORIGIN));
            }
            if framed {
                headers.insert("x-trill-pcm", HeaderValue::from_static("framed"));
            } else if let Some(l) = len {
                headers.insert(header::CONTENT_LENGTH, HeaderValue::from(l));
            }
            (StatusCode::OK, headers, body).into_response()
        }
        Err(e) => {
            tracing::warn!("stream open failed: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
        }
    }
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
        let (pl, fmt) = plan(p, aac, &caps(&["aac", "pcm"]), 5000).unwrap();
        assert!(matches!(pl, Plan::Adts { seek_ms: 5000, .. }));
        assert_eq!(fmt.format, b'a');
        // Without AAC it's decoded as before.
        assert!(!matches!(plan(p, aac, &caps(&["pcm"]), 0).unwrap().0, Plan::Adts { .. }));
    }
    #[test]
    fn a_group_with_a_squeezebox_gets_the_same_audio() {
        let (p, c) = (Path::new("/x.mp3"), caps(&["mp3", "flc", "pcm"], 48000));
        let mp3 = SourceInfo { format: Format::Mp3, sample_rate: 44100, bits: 16, channels: 2 };
        for seek in [0, 5000] {
            let (pl, f) = plan(p, mp3, &c, seek).unwrap();
            assert!(!matches!(pl, Plan::Pcm { .. }));
            let (raw, rf) = level(pl.clone(), f, mp3, &c, true);
            assert!(matches!(raw, Plan::Pcm { seek_ms, flac: false, .. } if seek_ms == seek));
            assert_eq!(rf.format, b'p');
            let (pl, f) = level(pl, f, mp3, &c, false);
            assert!(matches!(pl, Plan::Pcm { seek_ms, out_rate: 44100, flac: true, .. } if seek_ms == seek));
            assert_eq!(f.format, b'f');
            assert!(describe(&pl, Some(mp3), &c, false).1.unwrap().contains("trim"));
        }
        // Lossless files already come out the same everywhere.
        let flac = SourceInfo { format: Format::Flac, ..mp3 };
        let (pl, f) = plan(Path::new("/x.flac"), flac, &c, 0).unwrap();
        assert!(matches!(level(pl, f, flac, &c, true).0, Plan::Direct { .. }));
    }
    #[test]
    fn planning() {
        assert_eq!(best_rate(0, 48000), 44100);
        assert!(best_rate(u32::MAX, u32::MAX - 1) < u32::MAX);
        let p = Path::new("/x.flac");
        let flac = SourceInfo { format: Format::Flac, sample_rate: 44100, bits: 16, channels: 2 };
        let (pl, f) = plan(p, flac, &caps(&["flc", "pcm"], 192000), 0).unwrap();
        assert!(matches!(pl, Plan::Direct { .. }));
        assert_eq!(f.format, b'f');
        let (pl, f) = plan(p, flac, &caps(&["flc", "pcm"], 192000), 5000).unwrap();
        assert!(matches!(pl, Plan::Pcm { seek_ms: 5000, out_rate: 44100, bits: 16, flac: true, .. }));
        // Decoded audio goes to the player as FLAC, not 1.4 Mbit/s of PCM.
        assert_eq!(f.format, b'f');
        let hires = SourceInfo { format: Format::Flac, sample_rate: 96000, bits: 24, channels: 2 };
        let (pl, _) = plan(p, hires, &caps(&["flc", "pcm"], 48000), 0).unwrap();
        assert!(matches!(pl, Plan::Pcm { out_rate: 48000, bits: 24, .. }));
        let opus = SourceInfo { format: Format::Opus, sample_rate: 48000, bits: 16, channels: 2 };
        assert!(matches!(plan(p, opus, &caps(&["ops"], 48000), 0).unwrap().0, Plan::Direct { .. }));
        assert!(matches!(plan(p, opus, &caps(&["pcm"], 44100), 1200).unwrap().0, Plan::Pcm { out_rate: 44100, .. }));
        let wv = SourceInfo { format: Format::WavPack, sample_rate: 44100, bits: 16, channels: 2 };
        // WavPack and APE are decoded in Trill's own worker.
        let (pl, f) = plan(p, wv, &caps(&["flc", "pcm"], 48000), 0).unwrap();
        assert!(matches!(pl, Plan::Pcm { out_rate: 44100, sound: None, flac: true, .. }));
        assert_eq!(f.format, b'f');
        let (pl, f) = sound_plan(p, wv, &caps(&["pcm"], 48000), 0, Sound { balance: 20, ..Default::default() });
        assert!(matches!(pl, Plan::Pcm { channels: 2, sound: Some(_), flac: false, .. }));
        assert_eq!(f.format, b'p');
        let (pl, f) = sound_plan(p, wv, &caps(&["flc", "pcm"], 48000), 0, Sound { balance: 100, ..Default::default() });
        assert!(matches!(pl, Plan::Pcm { channels: 2, sound: Some(_), flac: true, .. }));
        assert_eq!(f.format, b'f');
        assert_eq!(best_rate(176400, 96000), 88200);
        assert_eq!(best_rate(192000, 48000), 48000);
    }
}
