//! Decoded audio from any source Trill plays, as interleaved `f64` blocks.
//!
//! Symphonia reads the containers and most codecs. AAC (including HE-AAC
//! and HE-AAC v2, which Symphonia can't decode) goes through `rusty_aac`.
//! WavPack goes through `wavicle` and Monkey's Audio through `ape-decoder`.
//! All of them are pure Rust, and Trill runs them in its sandboxed worker.
//! Samples are `f64` so integer sources up to 32 bits and float sources
//! come through exactly.

use std::io::{Read, Seek, SeekFrom};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Interleaved samples in [-1, 1].
pub struct Block {
    pub rate: u32,
    pub channels: usize,
    pub samples: Vec<f64>,
}

impl Block {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }

    /// Drop the first `frames` frames.
    fn skip(&mut self, frames: usize) {
        let n = (frames * self.channels).min(self.samples.len());
        self.samples.drain(..n);
    }
}

pub trait Source: Send {
    /// The next block, or `None` at the end.
    fn next(&mut self) -> Result<Option<Block>, Error>;
}

/// No decoder is allowed to hand back more than this per block (a hostile
/// file must not make the worker allocate without bound).
const MAX_BLOCK_SAMPLES: usize = 4 << 20;
/// Consecutive packets that fail to decode before the stream counts as broken.
const MAX_BAD_PACKETS: u32 = 64;

fn check(block: &Block) -> Result<(), Error> {
    if block.channels == 0 || block.channels > 8 || !(1000..=768_000).contains(&block.rate)
        || block.samples.len() > MAX_BLOCK_SAMPLES || block.samples.len() % block.channels != 0
    {
        return Err("unsupported audio format".into());
    }
    Ok(())
}

/// Skips `frames` frames of a source's output: for exact seeks where the
/// decoder can only land on a packet or block.
struct Trim<S> {
    inner: S,
    /// Seconds still to drop.
    seconds: f64,
}

impl<S: Source> Source for Trim<S> {
    fn next(&mut self) -> Result<Option<Block>, Error> {
        loop {
            let Some(mut block) = self.inner.next()? else { return Ok(None) };
            check(&block)?;
            if self.seconds > 0.0 {
                let frames = (self.seconds * block.rate as f64).round() as usize;
                let n = frames.min(block.frames());
                block.skip(n);
                self.seconds -= n as f64 / block.rate as f64;
                if n == frames {
                    self.seconds = 0.0;
                }
                if block.samples.is_empty() {
                    continue;
                }
            }
            return Ok(Some(block));
        }
    }
}

/// A library file, by its extension.
pub fn open_file(path: &std::path::Path, ext: &str, seek_ms: u32, strict: bool) -> Result<Box<dyn Source>, Error> {
    let file = std::fs::File::open(path)?;
    match ext.to_ascii_lowercase().as_str() {
        "wv" => Ok(Box::new(WavPack::open(file, seek_ms)?)),
        "ape" => Ok(Box::new(Ape::open(std::io::BufReader::new(file), seek_ms)?)),
        ext => open_media(Box::new(file), Some(ext), seek_ms, strict),
    }
}

/// Anything Symphonia can read (a file, or a pipe from the network).
pub fn open_media(source: Box<dyn symphonia::core::io::MediaSource>, ext: Option<&str>, seek_ms: u32, strict: bool) -> Result<Box<dyn Source>, Error> {
    let mut media = Media::open(source, ext, seek_ms)?;
    media.strict = strict;
    let seconds = media.trim;
    Ok(Box::new(Trim { inner: media, seconds }))
}

// ---------------------------------------------------------------------------
// Symphonia, with rusty_aac for AAC.
// ---------------------------------------------------------------------------

enum Codec {
    Symphonia(Box<dyn symphonia::core::codecs::audio::AudioDecoder>),
    Aac(Box<rusty_aac::AacDecoder>),
}

pub struct Media {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    track: u32,
    codec: Codec,
    bad: u32,
    strict: bool,
    /// Seconds to drop: between the packet a seek landed on and the time
    /// wanted, or all of it on a stream that can't seek.
    trim: f64,
}

static CODECS: std::sync::LazyLock<symphonia::core::codecs::registry::CodecRegistry> = std::sync::LazyLock::new(|| {
    let mut registry = symphonia::core::codecs::registry::CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
    registry
});

/// An AudioSpecificConfig for plain AAC-LC from a sample rate and channel
/// count, for ADTS and other streams that carry no config of their own.
/// HE-AAC in them is signalled implicitly, and the decoder finds it.
pub fn lc_config(rate: u32, channels: u8) -> Option<[u8; 2]> {
    let index = rusty_aac::sf_index_for_rate(rate)?;
    let channels = channels.clamp(1, 7);
    Some([(2 << 3) | (index >> 1), ((index & 1) << 7) | (channels << 3)])
}

impl Media {
    pub fn open(source: Box<dyn symphonia::core::io::MediaSource>, ext: Option<&str>, seek_ms: u32) -> Result<Media, Error> {
        use symphonia::core::codecs::audio::AudioDecoderOptions;
        use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
        use symphonia::core::formats::probe::Hint;
        use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
        use symphonia::core::io::MediaSourceStream;
        use symphonia::core::meta::MetadataOptions;
        use symphonia::core::units::Time;

        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = ext {
            hint.with_extension(ext);
        }
        // Gapless trimming is always on in Symphonia 0.6.
        let mut format = symphonia::default::get_probe().probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())?;
        let track = format.first_track_known_codec(TrackType::Audio).ok_or("no audio track")?;
        let (id, time_base) = (track.id, track.time_base);
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("no audio track")?.clone();
        let codec = if params.codec == CODEC_ID_AAC {
            let decoder = match params.extra_data.as_deref() {
                Some(asc) if !asc.is_empty() => rusty_aac::AacDecoder::with_config_bytes(asc).map_err(|e| format!("AAC: {e:?}"))?,
                _ => {
                    let rate = params.sample_rate.ok_or("AAC without a sample rate")?;
                    let channels = params.channels.as_ref().map_or(2, |c| c.count()) as u8;
                    let asc = lc_config(rate, channels).ok_or("AAC with an unusual sample rate")?;
                    rusty_aac::AacDecoder::with_config_bytes(&asc).map_err(|e| format!("AAC: {e:?}"))?
                }
            };
            Codec::Aac(Box::new(decoder))
        } else {
            Codec::Symphonia(CODECS.make_audio_decoder(&params, &AudioDecoderOptions::default())?)
        };
        let mut trim = 0.0;
        if seek_ms > 0 {
            match format.seek(SeekMode::Accurate, SeekTo::Time { time: Time::from_millis(seek_ms as i64), track_id: Some(id) }) {
                Ok(to) => {
                    if let Some(tb) = time_base
                        && to.required_ts > to.actual_ts
                        && let (Some(want), Some(got)) = (tb.calc_time(to.required_ts), tb.calc_time(to.actual_ts))
                    {
                        trim = (want.as_secs_f64() - got.as_secs_f64()).min(60.0);
                    }
                }
                // A pipe can't seek: decode up to the time wanted instead.
                Err(_) => trim = seek_ms as f64 / 1000.0,
            }
        }
        Ok(Media { format, track: id, codec, bad: 0, strict: false, trim })
    }
}

impl Source for Media {
    fn next(&mut self) -> Result<Option<Block>, Error> {
        use symphonia::core::errors::Error as SErr;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(SErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SErr::ResetRequired) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            if packet.track_id != self.track {
                continue;
            }
            let block = match &mut self.codec {
                Codec::Aac(decoder) => match decoder.decode(&packet.data, None) {
                    Ok(out) => Block { rate: out.sample_rate, channels: out.channels as usize, samples: out.samples.iter().map(|&s| s as f64).collect() },
                    Err(rusty_aac::Error::Again) => continue,
                    Err(_) => {
                        self.bad += 1;
                        if self.bad > MAX_BAD_PACKETS || self.strict {
                            return Err("broken AAC packets".into());
                        }
                        continue;
                    }
                },
                Codec::Symphonia(decoder) => match decoder.decode(&packet) {
                    Ok(decoded) => {
                        let (rate, channels) = (decoded.spec().rate(), decoded.spec().channels().count());
                        if channels == 0 || decoded.capacity() > MAX_BLOCK_SAMPLES / channels || decoded.frames() > decoded.capacity() {
                            return Err("invalid decoded audio buffer".into());
                        }
                        let mut samples = Vec::with_capacity(decoded.frames() * channels);
                        decoded.copy_to_vec_interleaved::<f64>(&mut samples);
                        Block { rate, channels, samples }
                    }
                    Err(SErr::DecodeError(_)) => {
                        self.bad += 1;
                        if self.bad > MAX_BAD_PACKETS || self.strict {
                            return Err("broken packets".into());
                        }
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                },
            };
            if block.samples.is_empty() {
                continue;
            }
            self.bad = 0;
            return Ok(Some(block));
        }
    }
}

// ---------------------------------------------------------------------------
// WavPack: block by block, so a long file never sits in memory.
// ---------------------------------------------------------------------------

pub struct WavPack<R> {
    file: R,
    skip: u64,
    done: bool,
}

/// No real block comes near this; a bigger one is a broken or hostile file.
const MAX_WV_BLOCK: u32 = 16 << 20;

impl<R: Read + Seek + Send> WavPack<R> {
    pub fn open(mut file: R, seek_ms: u32) -> Result<WavPack<R>, Error> {
        file.seek(SeekFrom::Start(0))?;
        let mut wv = WavPack { file, skip: 0, done: false };
        if seek_ms > 0 {
            // Every block is self-contained: find the one holding the time wanted.
            let first = wv.header()?.ok_or("not a WavPack file")?;
            let rate = first.flags.sample_rate().unwrap_or(44100) as u64;
            wv.file.seek(SeekFrom::Start(0))?;
            let target = seek_ms as u64 * rate / 1000;
            loop {
                let pos = wv.file.stream_position()?;
                let Some(h) = wv.header()? else { break };
                if h.block_samples > 0 && h.block_index + h.block_samples as u64 > target {
                    wv.file.seek(SeekFrom::Start(pos))?;
                    wv.skip = target.saturating_sub(h.block_index);
                    break;
                }
                wv.file.seek(SeekFrom::Current(h.ck_size as i64 - 24))?;
            }
        }
        Ok(wv)
    }

    /// The next block's header, leaving the file just after it (32 bytes in).
    fn header(&mut self) -> Result<Option<wavicle::BlockHeader>, Error> {
        let mut h = [0u8; 32];
        match self.file.read_exact(&mut h) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        // Trailing tags (APEv2, ID3v1) end the audio.
        if &h[..4] != b"wvpk" {
            return Ok(None);
        }
        let header = wavicle::BlockHeader::parse(&h).map_err(|e| format!("WavPack: {e:?}"))?;
        if header.ck_size < 24 || header.ck_size > MAX_WV_BLOCK {
            return Err("WavPack: bad block size".into());
        }
        Ok(Some(header))
    }
}

impl<R: Read + Seek + Send> Source for WavPack<R> {
    fn next(&mut self) -> Result<Option<Block>, Error> {
        loop {
            if self.done {
                return Ok(None);
            }
            let start = self.file.stream_position()?;
            let Some(h) = self.header()? else {
                self.done = true;
                return Ok(None);
            };
            if h.block_samples == 0 {
                self.file.seek(SeekFrom::Current(h.ck_size as i64 - 24))?;
                continue;
            }
            if !h.flags.initial_block() || h.flags.0 & 0x1000 == 0 {
                // A block of a multichannel group (FINAL_BLOCK is 0x1000).
                return Err("WavPack with more than two channels is not supported".into());
            }
            let mut bytes = vec![0u8; h.ck_size as usize + 8];
            self.file.seek(SeekFrom::Start(start))?;
            self.file.read_exact(&mut bytes)?;
            let decoded = wavicle::decode_stream(&bytes).map_err(|e| format!("WavPack: {e:?}"))?;
            let channels = decoded.channels as usize;
            let scale = if decoded.is_float { 1.0 } else { 2f64.powi(decoded.bits_per_sample as i32 - 1) };
            let mut block = Block {
                rate: decoded.sample_rate,
                channels,
                samples: decoded.samples.iter().map(|&s| if decoded.is_float { f32::from_bits(s as u32) as f64 } else { s as f64 / scale }).collect(),
            };
            if self.skip > 0 {
                let n = (self.skip as usize).min(block.frames());
                block.skip(n);
                self.skip -= n as u64;
            }
            if block.samples.is_empty() {
                continue;
            }
            return Ok(Some(block));
        }
    }
}

// ---------------------------------------------------------------------------
// Monkey's Audio: frame by frame.
// ---------------------------------------------------------------------------

pub struct Ape<R: Read + Seek> {
    decoder: ape_decoder::ApeDecoder<R>,
    frame: u32,
    skip: usize,
}

impl<R: Read + Seek + Send> Ape<R> {
    pub fn open(file: R, seek_ms: u32) -> Result<Ape<R>, Error> {
        let mut decoder = ape_decoder::ApeDecoder::new(file).map_err(|e| format!("APE: {e}"))?;
        let info = decoder.info().clone();
        if info.channels == 0 || info.channels > 8 || !(1000..=768_000).contains(&info.sample_rate)
            || ![8, 16, 24, 32].contains(&info.bits_per_sample) || info.is_big_endian
        {
            return Err("unsupported APE format".into());
        }
        let (mut frame, mut skip) = (0, 0);
        if seek_ms > 0 {
            let pos = decoder.seek(seek_ms as u64 * info.sample_rate as u64 / 1000).map_err(|e| format!("APE: {e}"))?;
            (frame, skip) = (pos.frame_index, pos.skip_samples as usize);
        }
        Ok(Ape { decoder, frame, skip })
    }
}

impl<R: Read + Seek + Send> Source for Ape<R> {
    fn next(&mut self) -> Result<Option<Block>, Error> {
        let info = self.decoder.info();
        if self.frame >= info.total_frames {
            return Ok(None);
        }
        let (channels, bits, rate, float) = (info.channels as usize, info.bits_per_sample as usize, info.sample_rate, info.is_floating_point);
        let pcm = self.decoder.decode_frame(self.frame).map_err(|e| format!("APE: {e}"))?;
        self.frame += 1;
        let width = bits / 8;
        if pcm.len() > MAX_BLOCK_SAMPLES * width {
            return Err("APE frame too large".into());
        }
        let scale = 2f64.powi(bits as i32 - 1);
        let samples = pcm
            .chunks_exact(width)
            .map(|b| match width {
                1 => (b[0] as f64 - 128.0) / 128.0,
                2 => i16::from_le_bytes([b[0], b[1]]) as f64 / scale,
                3 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64 / scale,
                _ if float => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
                _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / scale,
            })
            .collect();
        let mut block = Block { rate, channels, samples };
        if self.skip > 0 {
            let n = self.skip.min(block.frames());
            block.skip(n);
            self.skip -= n;
        }
        Ok(Some(block))
    }
}
