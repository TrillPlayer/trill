//! A voice over a turned-down song, as one continuous stream.
//!
//! The core moves a player from the song's own stream to this one while it is
//! silent. The music comes in quietly under the voice, then rises to exactly
//! its own level and stays on this stream to the end of the song, so there is
//! no second change to hear.

use super::Voice;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::sync::mpsc;

/// The music's level under a voice: 20 dB down.
pub const DUCK: f32 = 0.1;
/// The music comes in over this long before the voice starts: enough not to
/// click, and no longer, as someone is waiting to hear it.
const LEAD_MS: u32 = 60;
/// After the voice, the music waits this long...
const HOLD_MS: u32 = 200;
/// A voice by itself is followed by this much silence, for players that stop
/// a little early.
const TAIL_MS: u32 = 400;
/// ...then rises over this long.
const RISE_MS: u32 = 1200;
/// When a player's volume was turned up for the voice, the music drops out
/// after it for this long, and the volume goes back unheard.
const DIP_MS: u32 = 250;
const GAP_MS: u32 = 900;

pub struct Mix {
    voice: Mutex<Option<Arc<Voice>>>,
    voice_ms: u32,
    /// Where in the song (ms) the mix begins.
    pub at_ms: u32,
    lead_ms: u32,
    /// Silent for a moment after the voice (see [`GAP_MS`]).
    gap: bool,
    /// A radio stream fetched again for the mix, as this player had it
    /// compressed: (shared stream key, song position of its first byte).
    pub fresh: Option<(String, u32)>,
}

impl std::fmt::Debug for Mix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mix").field("at_ms", &self.at_ms).field("voice_ms", &self.voice_ms).finish_non_exhaustive()
    }
}

impl Mix {
    pub fn over(voice: Arc<Voice>, at_ms: u32, gap: bool, fresh: Option<(String, u32)>) -> Arc<Mix> {
        Arc::new(Mix { voice_ms: voice.ms, voice: Mutex::new(Some(voice)), at_ms, lead_ms: LEAD_MS, gap, fresh })
    }

    /// A voice by itself, after `lead_ms` of silence.
    pub fn alone(voice: Arc<Voice>, lead_ms: u32) -> Arc<Mix> {
        Arc::new(Mix { voice_ms: voice.ms, voice: Mutex::new(Some(voice)), at_ms: 0, lead_ms, gap: false, fresh: None })
    }

    /// When the voice ends, in ms from the start of the mix.
    pub fn voice_end_ms(&self) -> u32 {
        self.lead_ms + self.voice_ms
    }

    /// The silent moment in which the volume can go back: (from, to).
    pub fn quiet_ms(&self) -> Option<(u32, u32)> {
        let from = self.voice_end_ms() + HOLD_MS + DIP_MS;
        self.gap.then_some((from, from + GAP_MS))
    }

    /// When the music is back to its own level.
    pub fn full_ms(&self) -> u32 {
        self.quiet_ms().map_or(self.voice_end_ms() + HOLD_MS, |(_, to)| to) + RISE_MS
    }

    /// The announcement is over and its song has gone: drop the recording.
    pub fn forget(&self) {
        *self.voice.lock() = None;
    }

    #[cfg(test)]
    pub fn forgotten(&self) -> bool {
        self.voice.lock().is_none()
    }

    /// The music's level `ms` into the mix.
    fn level(&self, ms: f32) -> f32 {
        let smooth = |x: f32| { let x = x.clamp(0.0, 1.0); x * x * (3.0 - 2.0 * x) };
        let hold = (self.voice_end_ms() + HOLD_MS) as f32;
        if ms < self.lead_ms as f32 {
            DUCK * smooth(ms / self.lead_ms as f32)
        } else if ms < hold {
            DUCK
        } else if let Some((from, to)) = self.quiet_ms() {
            if ms < from as f32 { DUCK * (1.0 - smooth((ms - hold) / DIP_MS as f32)) } else { smooth((ms - to as f32) / RISE_MS as f32) }
        } else {
            DUCK + (1.0 - DUCK) * smooth((ms - hold) / RISE_MS as f32)
        }
    }
}

/// Mixes stereo frames, from any point of the mix.
struct Mixer {
    mix: Arc<Mix>,
    voice: Option<Arc<Voice>>,
    rate: u32,
    /// The song's own level (replay gain).
    song: f32,
    frame: u64,
    voice_from: u64,
    full_from: u64,
}

impl Mixer {
    fn new(mix: Arc<Mix>, rate: u32, start_ms: u32, song: f32) -> Mixer {
        let frames = |ms: u32| u64::from(ms) * u64::from(rate) / 1000;
        let voice = mix.voice.lock().clone();
        Mixer { voice, rate, song, frame: frames(start_ms), voice_from: frames(mix.lead_ms), full_from: frames(mix.full_ms()) + 1, mix }
    }

    /// Did the voice end more than `ms` ago?
    fn voice_over(&self, ms: u32) -> bool {
        self.frame > u64::from(self.mix.voice_end_ms() + ms) * u64::from(self.rate) / 1000
    }

    /// Mix the voice over `music` (interleaved stereo), adding to `out`.
    fn push(&mut self, music: impl Iterator<Item = (f32, f32)>, out: &mut Vec<f32>) {
        let mix = self.mix.clone();
        let voice = self.voice.clone();
        let samples = voice.as_ref().map_or(&[][..], |v| v.samples(self.rate));
        for (l, r) in music {
            let (level, voice) = if self.frame >= self.full_from {
                (self.song, 0.0)
            } else {
                let ms = (self.frame as f64 * 1000.0 / f64::from(self.rate)) as f32;
                let spoken = self.frame.checked_sub(self.voice_from).and_then(|i| samples.get(i as usize)).copied().unwrap_or(0.0);
                (self.song * mix.level(ms), spoken)
            };
            out.push(l * level + voice);
            out.push(r * level + voice);
            self.frame += 1;
        }
    }
}

type Rx = crate::stream::ByteRx;

/// What the mix is played over.
pub enum Base {
    /// Nothing: just the voice.
    None,
    /// 16-bit stereo PCM from a file, always the same.
    File(Rx),
    /// 16-bit stereo PCM as it arrives. The voice doesn't wait for it.
    Live(Rx),
}

/// What the mix is sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    /// Raw 16-bit stereo.
    Pcm,
    Flac,
    /// At this many bits a second, for a player reached through the relay.
    Aac(u32),
}

enum Encoder {
    Pcm,
    Flac(Box<crate::audio::job::FlacStream>),
    Aac(Box<crate::audio::job::AacStream>),
}

/// Start mixing.
pub fn open(mix: Arc<Mix>, rate: u32, start_ms: u32, song: f32, base: Base, out: Out) -> std::io::Result<Rx> {
    let (tx, rx) = mpsc::channel(4);
    // Encoding is steady work, for as long as the song takes to send.
    std::thread::Builder::new().name("announce-mix".into()).spawn(move || {
        if let Err(e) = run(Mixer::new(mix, rate, start_ms, song), base, out, &tx)
            && !tx.is_closed()
        {
            tracing::warn!("announcement mix: {e}");
            let _ = tx.blocking_send(Err(std::io::Error::other(e)));
        }
    })?;
    Ok(rx)
}

enum Next {
    Audio(bytes::Bytes),
    Late,
    End,
}

fn run(mut mixer: Mixer, base: Base, out: Out, tx: &mpsc::Sender<Result<bytes::Bytes, std::io::Error>>) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let mut encoder = match out {
        Out::Pcm => Encoder::Pcm,
        Out::Flac => Encoder::Flac(Box::new(crate::audio::job::FlacStream::new(mixer.rate, 16, 2).map_err(|e| e.to_string())?)),
        Out::Aac(bitrate) => Encoder::Aac(Box::new(crate::audio::job::AacStream::new(mixer.rate, bitrate))),
    };
    let (mut base, live) = match base {
        Base::None => (None, false),
        Base::File(rx) => (Some(rx), false),
        Base::Live(rx) => (Some(rx), true),
    };
    let mut rest = Vec::<u8>::new();
    let mut mixed = Vec::new();
    let mut packet = Vec::new();
    let silence = mixer.rate as usize / 10;
    let mut patience = Duration::from_millis(1500);
    loop {
        let next = match &mut base {
            None => Next::End,
            Some(rx) if live && !mixer.voice_over(50) => {
                let until = Instant::now() + patience;
                loop {
                    match rx.try_recv() {
                        Ok(Ok(b)) => { patience = Duration::from_millis(500); break Next::Audio(b); }
                        Ok(Err(_)) | Err(mpsc::error::TryRecvError::Disconnected) => break Next::End,
                        Err(_) if Instant::now() >= until => { patience = Duration::ZERO; break Next::Late; }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                    if tx.is_closed() { return Ok(()); }
                }
            }
            Some(rx) => match rx.blocking_recv() {
                Some(Ok(b)) => Next::Audio(b),
                Some(Err(e)) => { tracing::warn!("announcement: the song ended early: {e}"); Next::End }
                None => Next::End,
            },
        };
        mixed.clear();
        let ended = match next {
            Next::Audio(b) => {
                rest.extend_from_slice(&b);
                let whole = rest.len() & !3;
                let sample = |c: &[u8]| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32_767.0;
                mixer.push(rest[..whole].chunks_exact(4).map(|c| (sample(c), sample(&c[2..]))), &mut mixed);
                rest.drain(..whole);
                false
            }
            // The song ran out, or hasn't come yet: the voice carries on.
            Next::Late => { mixer.push(std::iter::repeat_n((0.0, 0.0), silence), &mut mixed); false }
            Next::End => {
                base = None;
                let over = mixer.voice_over(TAIL_MS);
                if !over { mixer.push(std::iter::repeat_n((0.0, 0.0), silence), &mut mixed); }
                over
            }
        };
        match &mut encoder {
            Encoder::Flac(encoder) => {
                encoder.push(&mixed, 2, &mut packet).map_err(|e| e.to_string())?;
                if ended { encoder.finish(2, &mut packet).map_err(|e| e.to_string())?; }
            }
            Encoder::Aac(encoder) => {
                encoder.push(&mixed, 2, &mut packet).map_err(|e| e.to_string())?;
                if ended { encoder.finish(2, &mut packet).map_err(|e| e.to_string())?; }
            }
            Encoder::Pcm => packet.extend(mixed.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32_767.0).round() as i16).to_le_bytes())),
        }
        if !packet.is_empty() && tx.blocking_send(Ok(std::mem::take(&mut packet).into())).is_err() {
            return Ok(());
        }
        if ended {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(mut rx: Rx) -> Vec<u8> {
        let mut out = vec![];
        while let Some(b) = rx.blocking_recv() { out.extend_from_slice(&b.unwrap()); }
        out
    }

    fn song(frames: usize) -> Vec<u8> {
        (0..frames).flat_map(|i| {
            // As loud as audio gets.
            let s = if (i / 50) % 2 == 0 { 32_767i16 } else { -32_767 };
            [s.to_le_bytes(), (s / 2).to_le_bytes()].concat()
        }).collect()
    }

    fn base(pcm: &[u8], chunk: usize) -> Rx {
        let (tx, rx) = mpsc::channel(1000);
        for c in pcm.chunks(chunk) { tx.try_send(Ok(bytes::Bytes::copy_from_slice(c))).unwrap(); }
        rx
    }

    fn samples(pcm: &[u8]) -> Vec<i16> {
        pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
    }

    #[test]
    fn never_clips_and_gives_the_song_back_exactly() {
        let mix = Mix::over(Voice::test(2000), 60_000, false, None);
        let song = song(44_100 * 6);
        let out = samples(&all(open(mix.clone(), 44_100, 0, 1.0, Base::File(base(&song, 65_533)), Out::Pcm).unwrap()));
        let song = samples(&song);
        assert_eq!(out.len(), song.len(), "the song keeps its length, so its position is unchanged");
        // A sum over full scale would have been cut off at 32767.
        let at = |ms: u32| ms as usize * 441 / 10 * 2;
        assert!(out[at(0)..at(mix.voice_end_ms())].iter().all(|s| s.unsigned_abs() < 32_767));
        assert_eq!(out[0], 0, "it starts from silence");
        // The song is back, sample for sample.
        assert_eq!(out[at(mix.full_ms() + 1)..], song[at(mix.full_ms() + 1)..]);
        // Ducked music between.
        let hold = &out[at(mix.voice_end_ms() + 20)..at(mix.voice_end_ms() + 150)];
        let peak = hold.iter().map(|s| s.unsigned_abs()).max().unwrap() as f32 / 32_767.0;
        assert!((peak - DUCK).abs() < 0.001, "{peak}");
        // It never jumps on the way back up.
        let levels: Vec<f32> = (0..mix.full_ms() + 10).map(|ms| mix.level(ms as f32)).collect();
        assert!(levels.windows(2).all(|w| (w[1] - w[0]).abs() < 0.005));
    }

    #[test]
    fn starts_part_way_like_a_player_rejoining() {
        let mix = Mix::over(Voice::test(1000), 0, false, None);
        let song = song(48_000 * 4);
        let whole = all(open(mix.clone(), 48_000, 0, 0.7, Base::File(base(&song, 4096)), Out::Pcm).unwrap());
        let at = 48 * 700 * 4;
        let part = all(open(mix, 48_000, 700, 0.7, Base::File(base(&song[at..], 1000)), Out::Pcm).unwrap());
        assert_eq!(whole[at..], part);
    }

    #[test]
    fn volume_goes_back_in_silence() {
        let mix = Mix::over(Voice::test(500), 0, true, None);
        let (from, to) = mix.quiet_ms().unwrap();
        assert!(to - from >= 800);
        let out = samples(&all(open(mix.clone(), 48_000, 0, 1.0, Base::File(base(&song(48_000 * 5), 9999)), Out::Pcm).unwrap()));
        assert!(out[from as usize * 96..to as usize * 96].iter().all(|s| *s == 0));
        assert!(mix.full_ms() > to);
    }

    #[test]
    fn a_voice_outlasts_its_song_and_speaks_without_one() {
        let mix = Mix::over(Voice::test(1500), 0, false, None);
        let out = samples(&all(open(mix.clone(), 44_100, 0, 1.0, Base::File(base(&song(4410), 4410)), Out::Pcm).unwrap()));
        assert!(out.len() / 2 > mix.voice_end_ms() as usize * 441 / 10);
        let mix = Mix::alone(Voice::test(300), 100);
        let out = samples(&all(open(mix.clone(), 44_100, 0, 1.0, Base::None, Out::Pcm).unwrap()));
        assert!(out[..8000].iter().all(|s| *s == 0) && out.iter().any(|s| *s > 20_000));
        // Once forgotten, nothing is left to hear.
        mix.forget();
        let out = samples(&all(open(mix, 44_100, 0, 1.0, Base::None, Out::Pcm).unwrap()));
        assert!(out.iter().all(|s| *s == 0));
    }

    #[test]
    fn a_stalled_station_doesnt_hold_up_the_voice() {
        let (tx, rx) = mpsc::channel(4);
        let mix = Mix::over(Voice::test(200), 0, false, None);
        let mut out = open(mix, 44_100, 0, 1.0, Base::Live(rx), Out::Pcm).unwrap();
        let mut heard = false;
        for _ in 0..3 { heard |= out.blocking_recv().unwrap().unwrap().iter().any(|b| *b != 0); }
        assert!(heard);
        tx.blocking_send(Ok(song(100).into())).unwrap();
        drop(tx);
        while out.blocking_recv().is_some() {}
    }

    #[test]
    fn compressed_audio_is_the_same_every_time() {
        let mix = Mix::over(Voice::test(400), 0, false, None);
        let song = song(44_100 * 3);
        for (out, begins) in [(Out::Flac, &b"fLaC"[..]), (Out::Aac(192_000), &[0xff, 0xf1][..])] {
            let one = all(open(mix.clone(), 44_100, 0, 1.0, Base::File(base(&song, 4096)), out).unwrap());
            let two = all(open(mix.clone(), 44_100, 0, 1.0, Base::File(base(&song, 777)), out).unwrap());
            assert_eq!(&one[..begins.len()], begins);
            // So a player that lost its connection can carry on from a byte offset.
            assert!(one == two, "{out:?}");
        }
    }
}
