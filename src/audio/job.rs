//! One audio job in Trill's sandboxed worker (`trill --audio-job JOB [FILE]`):
//! decode, apply a player's sound settings, resample and encode, or re-wrap
//! compressed audio without decoding it. The parent starts the worker and
//! reads its standard output. The worker sees one file read-only, or a pipe
//! the parent feeds; it gets no URLs and no network.

use super::dsp::{Chain, Sound};
use super::source::{self, Block, Error, Source};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Input {
    /// The bound file. The extension picks the decoder.
    File { ext: String },
    /// Bytes on standard input (an internet stream the parent fetches).
    Pipe,
    /// Length-prefixed HLS or DASH segments on standard input.
    Segments,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Output {
    /// Raw little-endian signed PCM.
    Pcm { rate: u32, bits: u8, channels: u8 },
    /// Every channel at the source's rate, as little-endian `f64`: exact,
    /// for checking a conversion lost nothing.
    F64,
    /// AAC-LC in ADTS frames, stereo.
    Aac { rate: u32, bitrate: u32 },
    /// The AAC in an MP4 (or ADTS) file as ADTS frames, not decoded.
    Adts,
    /// The MP3 frames of an MP3 file, not decoded (for starting part-way).
    Mp3,
    /// FLAC at the source's own resolution, into the bound output file.
    Flac { bits: u8 },
    /// Decoded audio as FLAC on standard output, for a player: like `Pcm`,
    /// but a half to a third of the size, for players on slow Wi-Fi.
    FlacStream { rate: u32, bits: u8, channels: u8 },
    /// An MP4 file's chapters, as JSON.
    Chapters,
    /// The AAC of an MP4 (even a fragmented one) as a plain MP4, not decoded.
    Mp4,
    /// The Opus of a WebM or Ogg file as Ogg Opus, not decoded.
    OggOpus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub input: Input,
    pub output: Output,
    #[serde(default)]
    pub seek_ms: u32,
    #[serde(default)]
    pub sound: Option<Sound>,
    /// Fail on the first damaged packet, instead of skipping it (for
    /// checking a conversion, where nothing may go missing).
    #[serde(default)]
    pub strict: bool,
}

const CHUNK: usize = 64 * 1024;

/// The worker's entry point: `--audio-job JOB [INPUT [OUTPUT]]`.
pub fn worker(args: Vec<std::ffi::OsString>) -> std::io::Result<()> {
    let bad = || std::io::Error::other("usage: --audio-job JOB [INPUT [OUTPUT]]");
    let mut args = args.into_iter();
    let job: Job = serde_json::from_str(args.next().ok_or_else(bad)?.to_str().ok_or_else(bad)?).map_err(|_| bad())?;
    let (path, output) = (args.next(), args.next());
    let mut out = std::io::BufWriter::with_capacity(CHUNK, std::io::stdout().lock());
    let result = match (&job.input, path) {
        (Input::File { ext }, Some(path)) => run_file(&job, Path::new(&path), ext, output.as_deref().map(Path::new), &mut out),
        (Input::Pipe, None) => run_stream(&job, Box::new(std::io::stdin()), &mut out),
        (Input::Segments, None) => run_stream(&job, Box::new(crate::adaptive::Segments::new(std::io::stdin())), &mut out),
        _ => return Err(bad()),
    };
    match result {
        Ok(()) => out.flush(),
        // The reader hung up: that's the end, not a failure.
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) => Ok(()),
        Err(e) => Err(std::io::Error::other(e.to_string())),
    }
}

fn run_file(job: &Job, path: &Path, ext: &str, output: Option<&Path>, out: &mut dyn Write) -> Result<(), Error> {
    match job.output {
        Output::Adts | Output::Mp3 => {
            let media = std::fs::File::open(path)?;
            rewrap(Box::new(media), Some(ext), job, out)
        }
        Output::Chapters => {
            let list = super::chapters::mp4(&mut std::io::BufReader::new(std::fs::File::open(path)?))?;
            serde_json::to_writer(&mut *out, &list)?;
            Ok(())
        }
        Output::Mp4 | Output::OggOpus => keep(&|| Ok(Box::new(std::fs::File::open(path)?)), ext, job.output, out),
        Output::Flac { bits } => {
            let output = output.ok_or("no output file")?;
            flac(source::open_file(path, ext, 0, true)?.as_mut(), bits, output)
        }
        _ => render(source::open_file(path, ext, job.seek_ms, job.strict)?.as_mut(), job, out),
    }
}

fn run_stream(job: &Job, input: Box<dyn std::io::Read + Send + Sync>, out: &mut dyn Write) -> Result<(), Error> {
    let media = Box::new(symphonia::core::io::ReadOnlySource::new(input));
    match job.output {
        Output::Adts | Output::Mp3 => rewrap(media, None, job, out),
        Output::Flac { .. } | Output::Chapters | Output::Mp4 | Output::OggOpus => Err("this job needs a file".into()),
        _ => render(source::open_media(media, None, job.seek_ms, job.strict)?.as_mut(), job, out),
    }
}

// ---------------------------------------------------------------------------
// Compressed audio, re-wrapped.
// ---------------------------------------------------------------------------

fn adts_header(object_type: u8, rate: u32, channels: u8, len: usize) -> Result<Vec<u8>, Error> {
    if rusty_aac::sf_index_for_rate(rate).is_none() || !(1..=7).contains(&channels) || !(1..=4).contains(&object_type) || len + 7 >= 1 << 13 {
        return Err("AAC that ADTS can't carry".into());
    }
    Ok(rusty_aac::write_adts_header(&rusty_aac::AdtsHeader { object_type, sample_rate: rate, channels: channels as u16, frame_length: len + 7, header_len: 7 }))
}

fn rewrap(media: Box<dyn symphonia::core::io::MediaSource>, ext: Option<&str>, job: &Job, out: &mut dyn Write) -> Result<(), Error> {
    use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_MP1, CODEC_TYPE_MP2, CODEC_TYPE_MP3};
    use symphonia::core::errors::Error as SErr;
    use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::probe::Hint;
    use symphonia::core::units::Time;

    let mut hint = Hint::new();
    if let Some(ext) = ext {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe().format(&hint, MediaSourceStream::new(media, Default::default()), &FormatOptions::default(), &Default::default())?;
    let mut format = probed.format;
    let track = format.default_track().ok_or("no audio track")?;
    let (id, params) = (track.id, track.codec_params.clone());
    // ADTS wants the core: plain AAC, with any SBR or PS found by the player.
    let adts = match job.output {
        Output::Adts if params.codec == CODEC_TYPE_AAC => match params.extra_data.as_deref().filter(|d| !d.is_empty()) {
            Some(asc) => {
                let c = rusty_aac::config::parse(asc).map_err(|e| format!("AAC config: {e:?}"))?;
                let object = if matches!(c.object_type, 5 | 29) { 2 } else { c.object_type };
                Some((object, c.sample_rate, c.channel_config))
            }
            None => Some((2, params.sample_rate.ok_or("AAC without a rate")?, params.channels.map_or(2, |c| c.count()) as u8)),
        },
        Output::Mp3 if [CODEC_TYPE_MP1, CODEC_TYPE_MP2, CODEC_TYPE_MP3].contains(&params.codec) => None,
        _ => return Err("this file can't be passed on without decoding".into()),
    };
    let time = Time::from(job.seek_ms as f64 / 1000.0);
    // A pipe can't seek: skip whole frames up to the time wanted instead.
    let mut skip_to = None;
    if job.seek_ms > 0 && format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(id) }).is_err() {
        skip_to = Some(params.time_base.ok_or("can't tell where to start")?.calc_timestamp(time));
    }
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(SErr::ResetRequired) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != id || skip_to.is_some_and(|ts| packet.ts() + packet.dur() <= ts) {
            continue;
        }
        if let Some((object, rate, channels)) = adts {
            out.write_all(&adts_header(object, rate, channels, packet.data.len())?)?;
        }
        out.write_all(&packet.data)?;
    }
}

/// A plugin song's audio, re-wrapped for the library without re-encoding.
type Opener<'a> = &'a dyn Fn() -> std::io::Result<Box<dyn symphonia::core::io::MediaSource>>;

fn keep(open: Opener<'_>, ext: &str, output: Output, out: &mut dyn Write) -> Result<(), Error> {
    use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_OPUS};
    use symphonia::core::errors::Error as SErr;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::probe::Hint;
    const MAX: usize = 512 << 20;
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let probed = symphonia::default::get_probe().format(&hint, MediaSourceStream::new(open()?, Default::default()), &FormatOptions::default(), &Default::default())?;
    let mut format = probed.format;
    let track = format.default_track().ok_or("no audio track")?;
    let (id, params) = (track.id, track.codec_params.clone());
    let wanted = if output == Output::Mp4 { CODEC_TYPE_AAC } else { CODEC_TYPE_OPUS };
    if params.codec != wanted {
        return Err("this song can't be kept without re-encoding".into());
    }
    let mut packets = vec![];
    let mut total = 0;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        total += packet.data.len();
        if total > MAX {
            return Err("song too large".into());
        }
        packets.push((packet.data.to_vec(), packet.dur() as u32));
    }
    let extra = params.extra_data.as_deref().unwrap_or_default();
    let bytes = if output == Output::Mp4 {
        let tb = params.time_base.ok_or("no time base")?;
        let timescale = if tb.numer == 1 { tb.denom } else { params.sample_rate.ok_or("no sample rate")? };
        let asc = if extra.is_empty() {
            super::source::lc_config(params.sample_rate.ok_or("no sample rate")?, params.channels.map_or(2, |c| c.count()) as u8).ok_or("unusual rate")?.to_vec()
        } else {
            extra.to_vec()
        };
        let channels = params.channels.map_or(2, |c| c.count()) as u16;
        let media: u64 = packets.iter().map(|p| p.1 as u64).sum();
        let edit = super::chapters::mp4_edit(&mut std::io::BufReader::new(open()?))?
            .map(|(skip, seconds)| (skip, ((seconds * timescale as f64).round() as u64).min(media.saturating_sub(skip))))
            .filter(|&(skip, play)| skip < media && play > 0)
            .map(|(skip, play)| (skip as u32, play as u32));
        super::mux::Mp4Audio { asc, timescale, channels, rate: params.sample_rate.unwrap_or(44100), packets, edit }.write()?
    } else {
        let packets: Vec<Vec<u8>> = packets.into_iter().map(|p| p.0).collect();
        let trim = if matches!(ext, "webm" | "mkv") {
            let mut file = vec![];
            std::io::Read::read_to_end(&mut std::io::Read::take(open()?, MAX as u64 * 2), &mut file)?;
            super::mux::webm_padding(&file) * 48_000 / 1_000_000_000
        } else {
            0
        };
        super::mux::Ogg::opus(extra, &packets, trim)?
    };
    out.write_all(&bytes)?;
    Ok(())
}

/// FLAC, written straight into `output`: the stream info is filled in at
/// the end, when the length and MD5 are known.
fn flac(src: &mut dyn Source, bits: u8, output: &Path) -> Result<(), Error> {
    use flacenc::component::{BitRepr, StreamInfo};
    use flacenc::bitsink::ByteSink;
    let bytes = |x: &dyn Fn(&mut ByteSink) -> Result<(), String>| -> Result<Vec<u8>, Error> {
        let mut sink = ByteSink::new();
        x(&mut sink)?;
        Ok(sink.into_inner())
    };
    use flacenc::error::Verify;
    use flacenc::source::{Context, Fill, FrameBuf};
    use std::io::Seek;
    const BLOCK: usize = 4096;
    if !(8..=24).contains(&bits) {
        return Err("FLAC takes 8 to 24 bits".into());
    }
    let config = flacenc::config::Encoder::default().into_verified().map_err(|e| format!("{e:?}"))?;
    let mut file = std::io::BufWriter::new(std::fs::OpenOptions::new().write(true).truncate(true).open(output)?);
    let mut info: Option<StreamInfo> = None;
    let mut ctx: Option<(FrameBuf, Context)> = None;
    let scale = (1i64 << (bits - 1)) as f64;
    let mut pending: Vec<i32> = vec![];
    let mut shape = None;
    let encode = |samples: &[i32], channels: usize, info: &mut StreamInfo, ctx: &mut (FrameBuf, Context), file: &mut dyn Write| -> Result<(), Error> {
        if samples.len() / channels < BLOCK {
            ctx.0.resize(samples.len() / channels);
        }
        ctx.fill_interleaved(samples).map_err(|e| format!("{e:?}"))?;
        let n = ctx.1.current_frame_number().unwrap_or(0);
        let frame = flacenc::encode_fixed_size_frame(&config, &ctx.0, n, info).map_err(|e| format!("{e:?}"))?;
        info.update_frame_info(&frame);
        file.write_all(&bytes(&|s| frame.write(s).map_err(|e| format!("{e:?}")))?)?;
        Ok(())
    };
    while let Some(block) = src.next()? {
        let (rate, channels) = *shape.get_or_insert((block.rate, block.channels));
        if (rate, channels) != (block.rate, block.channels) || channels > 8 {
            return Err("the format changes part-way".into());
        }
        if info.is_none() {
            let i = StreamInfo::new(rate as usize, channels, bits as usize).map_err(|e| format!("{e:?}"))?;
            // The header, with the stream info to be filled in at the end.
            file.write_all(b"fLaC\x00\x00\x00\x22")?;
            file.write_all(&bytes(&|s| i.write(s).map_err(|e| format!("{e:?}")))?)?;
            // Room for tags, as the reference encoder leaves.
            file.write_all(&[0x81, 0x00, 0x20, 0x00])?;
            file.write_all(&[0; 0x2000])?;
            info = Some(i);
            ctx = Some((FrameBuf::with_size(channels, BLOCK).map_err(|e| format!("{e:?}"))?, Context::new(bits as usize, channels)));
        }
        for &s in &block.samples {
            let v = s * scale;
            if v != v.round() || v < -scale || v >= scale {
                return Err("these samples won't fit in FLAC without loss".into());
            }
            pending.push(v as i32);
        }
        while pending.len() >= BLOCK * channels {
            let rest = pending.split_off(BLOCK * channels);
            encode(&pending, channels, info.as_mut().unwrap(), ctx.as_mut().unwrap(), &mut file)?;
            pending = rest;
        }
    }
    let (Some(mut info), Some(mut ctx), Some((_, channels))) = (info, ctx, shape) else { return Err("no audio".into()) };
    if !pending.is_empty() {
        encode(&pending, channels, &mut info, &mut ctx, &mut file)?;
    }
    // A fixed-size stream: only the last block may be shorter, and the
    // stream info gives the fixed size as both bounds, as libFLAC does.
    info.set_block_sizes(BLOCK, BLOCK).map_err(|e| format!("{e:?}"))?;
    info.set_md5_digest(&ctx.1.md5_digest());
    info.set_total_samples(ctx.1.total_samples());
    let mut file = file.into_inner().map_err(|e| e.into_error())?;
    file.seek(std::io::SeekFrom::Start(8))?;
    file.write_all(&bytes(&|s| info.write(s).map_err(|e| format!("{e:?}")))?)?;
    file.sync_all()?;
    Ok(())
}

/// Every parser of the worker, on hostile bytes (see fuzz/server.rs).
#[cfg(any(test, trill_fuzz))]
pub fn fuzz(data: &[u8]) {
    let Some((&kind, body)) = data.split_first() else { return };
    let ext = ["m4a", "mp3", "webm", "ogg", "aac", "flac", "wav", "mka"][(kind >> 3) as usize % 8];
    let media = || -> Box<dyn symphonia::core::io::MediaSource> { Box::new(std::io::Cursor::new(body.to_vec())) };
    let seek_ms = if kind & 4 != 0 { 1500 } else { 0 };
    let drain = |src: Result<Box<dyn Source>, Error>| {
        if let Ok(mut src) = src {
            for _ in 0..256 {
                match src.next() {
                    Ok(Some(block)) => assert!(block.samples.len() % block.channels == 0),
                    _ => break,
                }
            }
        }
    };
    match kind % 4 {
        0 => {
            drain(source::WavPack::open(std::io::Cursor::new(body), seek_ms).map(|s| Box::new(s) as Box<dyn Source>));
            drain(source::Ape::open(std::io::Cursor::new(body), seek_ms).map(|s| Box::new(s) as Box<dyn Source>));
        }
        1 => drain(source::open_media(media(), Some(ext), seek_ms, false)),
        2 => {
            for output in [Output::Adts, Output::Mp3] {
                let job = Job { input: Input::Pipe, output, seek_ms, sound: None, strict: false };
                let _ = rewrap(media(), Some(ext), &job, &mut std::io::sink());
            }
            let _ = super::chapters::mp4(&mut std::io::Cursor::new(body));
            let _ = super::chapters::mp4_edit(&mut std::io::Cursor::new(body));
        }
        _ => {
            for output in [Output::Mp4, Output::OggOpus] {
                let _ = keep(&|| Ok(media()), ext, output, &mut std::io::sink());
            }
            let _ = super::mux::webm_padding(body);
            let _ = super::mux::opus_samples(body);
        }
    }
}

// ---------------------------------------------------------------------------
// Decoded audio: channels, resampling, sound settings, then the output.
// ---------------------------------------------------------------------------

/// Stereo (or mono) from any channel count. More than two channels fold
/// down with the usual weights, assuming the WAV/FLAC order (FL FR FC LFE
/// BL BR SL SR); the LFE is left out.
fn fold(block: &Block, channels: usize) -> Vec<f32> {
    let n = block.channels;
    let s = &block.samples;
    let mut out = Vec::with_capacity(block.frames() * channels);
    const C: f64 = std::f64::consts::FRAC_1_SQRT_2;
    for f in s.chunks_exact(n) {
        let (l, r) = match n {
            1 => (f[0], f[0]),
            2 => (f[0], f[1]),
            _ => {
                let at = |i: usize| f.get(i).copied().unwrap_or(0.0);
                let centre = at(2) * C;
                let (l, r) = (at(0) + centre + C * (at(4) + at(6)), at(1) + centre + C * (at(5) + at(7)));
                let norm = 1.0 + C + if n > 4 { C } else { 0.0 };
                (l / norm, r / norm)
            }
        };
        if channels == 1 {
            out.push(if n == 1 { f[0] as f32 } else { ((l + r) / 2.0) as f32 });
        } else {
            out.extend([l as f32, r as f32]);
        }
    }
    out
}

struct Resampler {
    from: u32,
    inner: rubato::FftFixedIn<f32>,
    pending: Vec<Vec<f32>>,
}

impl Resampler {
    fn new(from: u32, to: u32, channels: usize) -> Result<Resampler, Error> {
        Ok(Resampler { from, inner: rubato::FftFixedIn::new(from as usize, to as usize, 1024, 2, channels)?, pending: vec![Vec::new(); channels] })
    }

    fn push(&mut self, interleaved: &[f32], out: &mut Vec<f32>, last: bool) -> Result<(), Error> {
        use rubato::Resampler as _;
        let ch = self.pending.len();
        for frame in interleaved.chunks_exact(ch) {
            for (p, &v) in self.pending.iter_mut().zip(frame) {
                p.push(v);
            }
        }
        let mut emit = |planes: Vec<Vec<f32>>| {
            for i in 0..planes[0].len() {
                out.extend(planes.iter().map(|p| p[i]));
            }
        };
        while self.pending[0].len() >= self.inner.input_frames_next() {
            let n = self.inner.input_frames_next();
            let chunk: Vec<&[f32]> = self.pending.iter().map(|p| &p[..n]).collect();
            emit(self.inner.process(&chunk, None)?);
            self.pending.iter_mut().for_each(|p| drop(p.drain(..n)));
        }
        if last && !self.pending[0].is_empty() {
            let chunk: Vec<&[f32]> = self.pending.iter().map(|p| p.as_slice()).collect();
            emit(self.inner.process_partial(Some(&chunk), None)?);
            self.pending.iter_mut().for_each(Vec::clear);
        }
        Ok(())
    }
}

enum Sink {
    Pcm { bits: u8, buf: Vec<u8> },
    Aac { encoder: Box<rusty_aac::AacEncoder>, rate: u32 },
    Flac(Box<FlacStream>),
}

/// FLAC written as it's made, for a player: the stream info goes first,
/// with the length and MD5 left unknown, as the format allows.
struct FlacStream {
    bits: u8,
    info: flacenc::component::StreamInfo,
    config: flacenc::error::Verified<flacenc::config::Encoder>,
    ctx: (flacenc::source::FrameBuf, flacenc::source::Context),
    pending: Vec<i32>,
    started: bool,
}

const FLAC_BLOCK: usize = 4096;

fn flac_bytes(write: &dyn Fn(&mut flacenc::bitsink::ByteSink) -> Result<(), String>) -> Result<Vec<u8>, Error> {
    let mut sink = flacenc::bitsink::ByteSink::new();
    write(&mut sink)?;
    Ok(sink.into_inner())
}

impl FlacStream {
    fn new(rate: u32, bits: u8, channels: usize) -> Result<FlacStream, Error> {
        use flacenc::error::Verify;
        let mut info = flacenc::component::StreamInfo::new(rate as usize, channels, bits as usize).map_err(|e| format!("{e:?}"))?;
        info.set_block_sizes(FLAC_BLOCK, FLAC_BLOCK).map_err(|e| format!("{e:?}"))?;
        Ok(FlacStream {
            bits,
            info,
            config: flacenc::config::Encoder::default().into_verified().map_err(|e| format!("{e:?}"))?,
            ctx: (flacenc::source::FrameBuf::with_size(channels, FLAC_BLOCK).map_err(|e| format!("{e:?}"))?, flacenc::source::Context::new(bits as usize, channels)),
            pending: Vec::with_capacity(FLAC_BLOCK * channels * 2),
            started: false,
        })
    }

    fn push(&mut self, samples: &[f32], channels: usize, out: &mut dyn Write) -> Result<(), Error> {
        use flacenc::component::BitRepr;
        if !self.started {
            // The stream info is the last (and only) metadata block.
            out.write_all(b"fLaC\x80\x00\x00\x22")?;
            let info = &self.info;
            out.write_all(&flac_bytes(&|s| info.write(s).map_err(|e| format!("{e:?}")))?)?;
            self.started = true;
        }
        let max = ((1i64 << (self.bits - 1)) - 1) as f64;
        self.pending.extend(samples.iter().map(|&s| (s.clamp(-1.0, 1.0) as f64 * max).round() as i32));
        while self.pending.len() >= FLAC_BLOCK * channels {
            let rest = self.pending.split_off(FLAC_BLOCK * channels);
            let block = std::mem::replace(&mut self.pending, rest);
            self.encode(&block, channels, out)?;
        }
        Ok(())
    }

    fn encode(&mut self, samples: &[i32], channels: usize, out: &mut dyn Write) -> Result<(), Error> {
        use flacenc::component::BitRepr;
        use flacenc::source::Fill;
        if samples.len() / channels < FLAC_BLOCK {
            self.ctx.0.resize(samples.len() / channels);
        }
        self.ctx.fill_interleaved(samples).map_err(|e| format!("{e:?}"))?;
        let n = self.ctx.1.current_frame_number().unwrap_or(0);
        let frame = flacenc::encode_fixed_size_frame(&self.config, &self.ctx.0, n, &self.info).map_err(|e| format!("{e:?}"))?;
        out.write_all(&flac_bytes(&|s| frame.write(s).map_err(|e| format!("{e:?}")))?)?;
        Ok(())
    }

    fn finish(&mut self, channels: usize, out: &mut dyn Write) -> Result<(), Error> {
        if !self.pending.is_empty() {
            let block = std::mem::take(&mut self.pending);
            self.encode(&block, channels, out)?;
        }
        Ok(())
    }
}

impl Sink {
    fn write(&mut self, samples: &[f32], channels: usize, out: &mut dyn Write) -> Result<(), Error> {
        match self {
            Sink::Pcm { bits, buf } => {
                for &s in samples {
                    let s = s.clamp(-1.0, 1.0) as f64;
                    if *bits == 24 {
                        let v = (s * 8_388_607.0).round() as i32;
                        buf.extend_from_slice(&v.to_le_bytes()[..3]);
                    } else {
                        buf.extend_from_slice(&((s * 32767.0).round() as i16).to_le_bytes());
                    }
                }
                if buf.len() >= CHUNK {
                    out.write_all(buf)?;
                    buf.clear();
                }
            }
            Sink::Aac { encoder, rate } => {
                encoder.push_pcm(samples, channels as u16, *rate).map_err(|e| format!("AAC encoder: {e:?}"))?;
                Self::packets(encoder, *rate, channels, out)?;
            }
            Sink::Flac(flac) => flac.push(samples, channels, out)?,
        }
        Ok(())
    }

    fn packets(encoder: &mut rusty_aac::AacEncoder, rate: u32, channels: usize, out: &mut dyn Write) -> Result<(), Error> {
        while let Ok(packet) = encoder.next_packet() {
            out.write_all(&adts_header(2, rate, channels as u8, packet.data.len())?)?;
            out.write_all(&packet.data)?;
        }
        Ok(())
    }

    fn finish(&mut self, channels: usize, out: &mut dyn Write) -> Result<(), Error> {
        match self {
            Sink::Pcm { buf, .. } => out.write_all(buf)?,
            Sink::Aac { encoder, rate } => {
                encoder.finish();
                Self::packets(encoder, *rate, channels, out)?;
            }
            Sink::Flac(flac) => flac.finish(channels, out)?,
        }
        Ok(())
    }
}

/// Decode everything the source gives into the job's output.
pub fn render(src: &mut dyn Source, job: &Job, out: &mut dyn Write) -> Result<(), Error> {
    let (rate, channels, mut sink) = match job.output {
        Output::F64 => return exact(src, out),
        Output::Pcm { rate, bits, channels } => {
            let bits = if bits == 24 { 24 } else { 16 };
            // Sound settings work in stereo, as they always have.
            let channels = if job.sound.is_some() { 2 } else { channels.clamp(1, 2) as usize };
            (rate, channels, Sink::Pcm { bits, buf: Vec::with_capacity(CHUNK + 8192) })
        }
        Output::FlacStream { rate, bits, channels } => {
            let bits = if bits == 24 { 24 } else { 16 };
            let channels = if job.sound.is_some() { 2 } else { channels.clamp(1, 2) as usize };
            (rate, channels, Sink::Flac(Box::new(FlacStream::new(rate, bits, channels)?)))
        }
        Output::Aac { rate, bitrate } => {
            let mut encoder = rusty_aac::AacEncoder::new(rusty_aac::AacEncoderConfig { bitrate_bps: bitrate.clamp(32_000, 320_000), ..Default::default() });
            // Encode as audio arrives, holding only a few frames.
            encoder.set_streaming(true);
            (rate, 2, Sink::Aac { encoder: Box::new(encoder), rate })
        }
        _ => return Err("not a decoding job".into()),
    };
    if !(8000..=768_000).contains(&rate) {
        return Err("unsupported output rate".into());
    }
    let mut chain = job.sound.map(|s| Chain::new(s, rate));
    let mut resampler: Option<Resampler> = None;
    let mut buf = Vec::new();
    while let Some(block) = src.next()? {
        let folded = fold(&block, channels);
        buf.clear();
        if block.rate == rate {
            // A rate change mid-stream (some radio does it) flushes the old one.
            if let Some(mut r) = resampler.take() {
                r.push(&[], &mut buf, true)?;
            }
            buf.extend_from_slice(&folded);
        } else {
            if resampler.as_ref().is_some_and(|r| r.from != block.rate) {
                resampler.take().unwrap().push(&[], &mut buf, true)?;
            }
            let r = match &mut resampler {
                Some(r) => r,
                None => resampler.insert(Resampler::new(block.rate, rate, channels)?),
            };
            r.push(&folded, &mut buf, false)?;
        }
        if let Some(chain) = &mut chain {
            chain.process(&mut buf);
        }
        sink.write(&buf, channels, out)?;
    }
    buf.clear();
    if let Some(mut r) = resampler {
        r.push(&[], &mut buf, true)?;
    }
    if let Some(chain) = &mut chain {
        chain.process(&mut buf);
        buf.extend(chain.finish());
    }
    sink.write(&buf, channels, out)?;
    sink.finish(channels, out)?;
    Ok(())
}

/// Every sample exactly as decoded, for comparing two files.
fn exact(src: &mut dyn Source, out: &mut dyn Write) -> Result<(), Error> {
    let mut first: Option<(u32, usize)> = None;
    let mut buf = Vec::with_capacity(CHUNK + 8192);
    while let Some(block) = src.next()? {
        if *first.get_or_insert((block.rate, block.channels)) != (block.rate, block.channels) {
            return Err("the format changes part-way".into());
        }
        for s in &block.samples {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        if buf.len() >= CHUNK {
            out.write_all(&buf)?;
            buf.clear();
        }
    }
    out.write_all(&buf)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The parent side.
// ---------------------------------------------------------------------------

/// Start a job in the sandboxed worker. With a file, the worker sees just
/// that file; without, its standard input is piped for the caller to feed.
pub fn spawn(job: &Job, file: Option<&Path>) -> std::io::Result<tokio::process::Child> {
    let exe = crate::media_worker::exe()?;
    let spec = serde_json::to_string(job).map_err(std::io::Error::other)?;
    let mut cmd: tokio::process::Command = match file {
        Some(file) => {
            let (mut cmd, input) = crate::media_worker::decoder(&exe, file)?;
            cmd.arg("--audio-job").arg(&spec).arg(input);
            cmd.into()
        }
        None => {
            let mut cmd = crate::media_worker::pipe(&exe)?;
            cmd.arg("--audio-job").arg(&spec).stdin(std::process::Stdio::piped());
            cmd
        }
    };
    cmd.stdout(std::process::Stdio::piped()).kill_on_drop(true).spawn()
}

/// Run a job on a file to the end and return what it wrote (at most `max`
/// bytes), in the sandbox. Blocking.
pub fn run_to_end(job: &Job, file: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let exe = crate::media_worker::exe()?;
    let (mut cmd, input) = crate::media_worker::decoder(&exe, file)?;
    let spec = serde_json::to_string(job).map_err(std::io::Error::other)?;
    let mut child = cmd.arg("--audio-job").arg(spec).arg(input).stdout(std::process::Stdio::piped()).spawn()?;
    let mut out = vec![];
    let read = child.stdout.take().unwrap().take(max).read_to_end(&mut out);
    if read.is_err() || out.len() as u64 >= max {
        let _ = child.kill();
    }
    let status = child.wait()?;
    read?;
    if !status.success() || out.len() as u64 >= max {
        return Err(std::io::Error::other("the audio worker failed"));
    }
    Ok(out)
}

/// Run a job that writes `output` (which must exist), seeing only the input
/// and that file. Blocking.
pub fn run_into(job: &Job, file: &Path, output: &Path) -> std::io::Result<()> {
    use crate::media_worker::Binding;
    let exe = crate::media_worker::exe()?;
    let files = [Binding { file, target: "/input", writable: false }, Binding { file: output, target: "/output", writable: true }];
    let spec = serde_json::to_string(job).map_err(std::io::Error::other)?;
    let mut cmd = crate::media_worker::bound(&exe, &files)?;
    let status = cmd.arg("--audio-job").arg(spec).arg(files[0].path()).arg(files[1].path()).status()?;
    if !status.success() {
        return Err(std::io::Error::other("the audio worker failed"));
    }
    Ok(())
}

/// Decode a file to PCM and encode it with LAME into `output` (which must
/// exist). Blocking.
pub fn mp3_into(file: &Path, output: &Path, rate: u32, channels: u8, kbps: u32) -> std::io::Result<()> {
    use crate::media_worker::Binding;
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
    let job = Job { input: Input::File { ext }, output: Output::Pcm { rate, bits: 16, channels }, seek_ms: 0, sound: None, strict: true };
    let exe = crate::media_worker::exe()?;
    let (mut decoder, input) = crate::media_worker::decoder(&exe, file)?;
    let spec = serde_json::to_string(&job).map_err(std::io::Error::other)?;
    let mut decoder = decoder.arg("--audio-job").arg(spec).arg(input).stdout(std::process::Stdio::piped()).spawn()?;
    let pcm = decoder.stdout.take().unwrap();
    let out = [Binding { file: output, target: "/output", writable: true }];
    let mut lame = crate::media_worker::bound(Path::new(crate::media_worker::LAME), &out)?;
    let rate = format!("{}", rate as f64 / 1000.0);
    let status = lame
        .args(["--silent", "-r", "-s", &rate, "--bitwidth", "16", "--signed", "--little-endian", "-m", if channels == 1 { "m" } else { "j" }, "--cbr", "-b", &kbps.to_string(), "-q", "2", "-", ])
        .arg(out[0].path())
        .stdin(pcm)
        .status();
    let decoded = decoder.wait()?;
    if !status?.success() || !decoded.success() {
        return Err(std::io::Error::other("Couldn't encode this file. Check the source, LAME and free space."));
    }
    Ok(())
}

pub type ByteRx = tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>;

/// Pass a child's output on, and say so if it failed.
pub fn pump(mut child: tokio::process::Child, what: &'static str) -> ByteRx {
    use tokio::io::AsyncReadExt;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let mut out = child.stdout.take();
    tokio::spawn(async move {
        if let Some(out) = &mut out {
            loop {
                let mut buf = bytes::BytesMut::with_capacity(CHUNK);
                match out.read_buf(&mut buf).await {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(buf.freeze())).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
        }
        if !child.wait().await.is_ok_and(|s| s.success()) {
            let _ = tx.send(Err(std::io::Error::other(what))).await;
        }
    });
    rx
}

/// A library file through the worker.
pub fn file(path: &Path, output: Output, seek_ms: u32, sound: Option<Sound>, what: &'static str) -> std::io::Result<ByteRx> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
    let job = Job { input: Input::File { ext }, output, seek_ms, sound, strict: false };
    Ok(pump(spawn(&job, Some(path))?, what))
}

/// A library file as MP3: the worker's 44.1 kHz PCM through standalone LAME.
pub fn mp3(path: &Path, seek_ms: u32, sound: Option<Sound>, kbps: u32) -> std::io::Result<ByteRx> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
    let job = Job { input: Input::File { ext }, output: Output::Pcm { rate: 44100, bits: 16, channels: 2 }, seek_ms, sound, strict: false };
    let mut decoder = spawn(&job, Some(path))?;
    let pcm: std::process::Stdio = decoder.stdout.take().ok_or_else(|| std::io::Error::other("no decoder output"))?.try_into()?;
    let mut lame = crate::media_worker::pipe(Path::new(crate::media_worker::LAME))?;
    // Low bitrates go mono: speech stays clear where stereo would smear.
    let mode = if kbps <= 48 { "m" } else { "j" };
    lame.args(["--silent", "-r", "-s", "44.1", "--bitwidth", "16", "--signed", "--little-endian", "-m", mode, "-b", &kbps.to_string(), "-t", "-", "-"])
        .stdin(pcm)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    let lame = lame.spawn()?;
    // The decoder ends when LAME stops reading; keep it until then.
    tokio::spawn(async move {
        let _ = decoder.wait().await;
    });
    Ok(pump(lame, "MP3 encoder failed"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn fuzz_seeds_run_clean() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds/server");
        let mut n = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let data = std::fs::read(entry.unwrap().path()).unwrap();
            assert_eq!(data[0], 7);
            super::fuzz(&data[1..]);
            // Truncated and corrupted copies too.
            for cut in [data.len() / 2, data.len() / 3, 40] {
                super::fuzz(&data[1..cut.max(2)]);
            }
            let mut flipped = data.clone();
            for i in (60..flipped.len()).step_by(97) {
                flipped[i] ^= 0x5a;
            }
            super::fuzz(&flipped[1..]);
            n += 1;
        }
        assert!(n >= 10);
    }

    use super::*;

    struct Tone {
        rate: u32,
        channels: usize,
        left: usize,
    }

    impl Source for Tone {
        fn next(&mut self) -> Result<Option<Block>, Error> {
            if self.left == 0 {
                return Ok(None);
            }
            let n = self.left.min(4096);
            self.left -= n;
            let samples = (0..n).flat_map(|i| std::iter::repeat_n((i as f64 / 50.0).sin() * 0.5, self.channels)).collect();
            Ok(Some(Block { rate: self.rate, channels: self.channels, samples }))
        }
    }

    fn job(output: Output) -> Job {
        Job { input: Input::Pipe, output, seek_ms: 0, sound: None, strict: false }
    }

    #[test]
    fn resamples_to_the_length_wanted() {
        let mut out = Vec::new();
        render(&mut Tone { rate: 48000, channels: 1, left: 48000 }, &job(Output::Pcm { rate: 44100, bits: 16, channels: 2 }), &mut out).unwrap();
        let frames = out.len() / 4;
        assert!(frames.abs_diff(44100) < 1100, "{frames}");
    }

    #[test]
    fn keeps_pcm_exact_without_resampling() {
        let mut out = Vec::new();
        render(&mut Tone { rate: 44100, channels: 2, left: 1000 }, &job(Output::Pcm { rate: 44100, bits: 16, channels: 2 }), &mut out).unwrap();
        assert_eq!(out.len(), 4000);
        let second = i16::from_le_bytes([out[4], out[5]]);
        assert_eq!(second, ((1.0f64 / 50.0).sin() * 0.5 * 32767.0).round() as i16);
    }

    #[test]
    fn aac_round_trips_through_rusty_aac() {
        let mut out = Vec::new();
        render(&mut Tone { rate: 44100, channels: 2, left: 44100 }, &job(Output::Aac { rate: 44100, bitrate: 160_000 }), &mut out).unwrap();
        let mut decoder = rusty_aac::AacDecoder::new();
        let (mut pos, mut frames) = (0, 0);
        while pos + 7 <= out.len() {
            let h = rusty_aac::parse_adts(&out[pos..]).unwrap();
            frames += decoder.decode(&out[pos..pos + h.frame_length], None).map_or(0, |a| a.frames());
            pos += h.frame_length;
        }
        assert_eq!(pos, out.len());
        assert!(frames >= 44100, "{frames}");
    }

    #[test]
    fn folds_surround_without_clipping() {
        let block = Block { rate: 48000, channels: 6, samples: vec![1.0; 12] };
        assert!(fold(&block, 2).iter().all(|v| (0.0..=1.0).contains(v)));
        let mono = Block { rate: 48000, channels: 1, samples: vec![0.5, -0.5] };
        assert_eq!(fold(&mono, 2), vec![0.5, 0.5, -0.5, -0.5]);
    }
}

#[cfg(test)]
#[test]
#[ignore = "replays TRILL_FUZZ_CASE"]
fn replay_fuzz_case() {
    let data = std::fs::read(std::env::var("TRILL_FUZZ_CASE").unwrap()).unwrap();
    fuzz(&data[1..]);
}
