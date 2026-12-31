//! Announcements: a typed message, a recording or a sound from the
//! soundboard, played on players over whatever they are playing.
//!
//! * [`prepare`] turns a clip into a [`Voice`]: decoded in the sandboxed
//!   audio worker and levelled.
//! * [`mix`] plays a voice over a turned-down song, in one continuous stream.
//! * [`piper`] speaks typed messages, through a Wyoming server such as Piper.
//! * [`clips`] are the soundboard's sounds.
//! * [`pace`] has them spoken at a comfortable speed.
//! * `core::announce` decides when, and moves players on and off the mix.
//!
//! Recordings are only ever in memory, and go when the song they were mixed into
//! does.

pub mod clips;
pub mod mix;
pub mod pace;
pub mod piper;

pub use mix::Mix;

use std::collections::VecDeque;
use std::sync::Arc;

/// The longest recording, or sound.
pub const MAX_SECS: u32 = 30;
/// The longest typed message, spoken: enough for all of `MAX_TEXT`, slowly.
pub const MAX_SPOKEN_SECS: u32 = 75;
/// The longest typed message, in characters.
pub const MAX_TEXT: usize = 500;
/// The largest recording accepted: 30 s of 48 kHz stereo WAV, and a little.
pub const MAX_CLIP: usize = 6 << 20;

/// The loudest a voice gets. With the music's share while it is turned down
/// (`mix::DUCK`) this stays under full scale, so nothing can clip.
pub const VOICE_PEAK: f32 = 0.88;
const _: () = assert!(VOICE_PEAK + mix::DUCK < 1.0);
/// How loud a voice is made while there's sound in it (RMS): as loud as a
/// loud record, so it carries over music and from a player turned down low.
const LOUDNESS: f32 = 0.25;
/// A quiet recording is turned up by at most this much.
const MAX_GAIN: f32 = 20.0;

/// A message ready to play: mono, at both the rates players are sent.
pub struct Voice {
    at_44k: Vec<f32>,
    at_48k: Vec<f32>,
    pub ms: u32,
    /// Off the soundboard: whatever is sent next cuts it off.
    pub sound: bool,
    /// Framed for players that are sent it whole.
    frames: std::sync::OnceLock<Vec<bytes::Bytes>>,
}

impl Voice {
    pub fn frames(&self) -> &[bytes::Bytes] {
        self.frames.get_or_init(|| crate::slimproto::sound_data(&self.at_48k))
    }

    /// About how much memory it takes.
    pub fn size(&self) -> usize {
        self.at_44k.len() * 4 + self.at_48k.len() * 6
    }

    pub fn samples(&self, rate: u32) -> &[f32] {
        if rate == 48_000 { &self.at_48k } else { &self.at_44k }
    }

    #[cfg(test)]
    pub fn test(ms: u32) -> Arc<Voice> {
        Voice::tone(ms, false)
    }

    #[cfg(test)]
    pub fn tone(ms: u32, sound: bool) -> Arc<Voice> {
        let tone = |rate: u32| (0..rate as usize * ms as usize / 1000)
            .map(|i| VOICE_PEAK * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin()).collect();
        Arc::new(Voice { at_44k: tone(44_100), at_48k: tone(48_000), ms, sound, frames: Default::default() })
    }
}

/// Decode a clip of any audio format to stereo at `rate`, folded to mono.
/// The clip came from outside, so only the sandboxed worker reads it.
async fn decode(clip: bytes::Bytes, rate: u32, max_secs: u32) -> Result<Vec<f32>, String> {
    use crate::audio::job::{Input, Job, Output, spawn};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let failed = |_| "Trill couldn't read that recording".to_string();
    let sound = crate::stream::sound(0, 2, 0);
    let job = Job { input: Input::Pipe, output: Output::Pcm { rate, bits: 16, channels: 2 }, seek_ms: 0, sound, strict: false };
    let mut child = spawn(&job, None).map_err(failed)?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("Trill couldn't read that recording".into());
    };
    let max = u64::from(rate) * 4 * u64::from(max_secs + 1);
    let mut pcm = Vec::new();
    let work = async {
        let feed = async {
            // The worker stops reading once it has had enough.
            let _ = stdin.write_all(&clip).await;
            drop(stdin);
        };
        let mut stdout = stdout.take(max + 1);
        tokio::join!(feed, stdout.read_to_end(&mut pcm)).1
    };
    let read = tokio::time::timeout(std::time::Duration::from_secs(20), work).await;
    let _ = child.start_kill();
    read.map_err(|_| "That recording took too long to read".to_string())?.map_err(failed)?;
    if pcm.len() as u64 > max {
        return Err(format!("Messages can be up to {max_secs} seconds"));
    }
    Ok(pcm.chunks_exact(4)
        .map(|f| (f32::from(i16::from_le_bytes([f[0], f[1]])) + f32::from(i16::from_le_bytes([f[2], f[3]]))) / 65_536.0)
        .collect())
}

/// Kept after the last of the sound, for the end of a quiet consonant.
const AFTER_MS: u32 = 120;

/// Where the sound is in a clip, in ms, and how far to turn it up: silence at
/// either end of a recording is dead air on the player.
fn extent(samples: &[f32], rate: u32) -> Option<(u32, u32, f32)> {
    let window = rate as usize / 100;
    let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    if peak < 0.005 {
        return None;
    }
    let loud = |w: &[f32]| w.iter().any(|s| s.abs() > (peak * 0.01).max(0.002));
    let windows: Vec<_> = samples.chunks(window).collect();
    let first = windows.iter().position(|w| loud(w))?;
    let last = windows.iter().rposition(|w| loud(w))?;
    // By loudness, as speech with one sharp consonant is quiet for its peak;
    // but one that is dense already keeps the loudness its peak allows.
    let gain = (LOUDNESS / loudness(samples, rate)).max(VOICE_PEAK / peak).min(MAX_GAIN);
    Some((first.saturating_sub(5) as u32 * 10, last as u32 * 10 + AFTER_MS, gain))
}

/// The RMS of the parts with sound in them, leaving out pauses.
fn loudness(samples: &[f32], rate: u32) -> f32 {
    let powers: Vec<f32> = samples.chunks(rate as usize / 10).map(|w| w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).collect();
    let mean_over = |least: f32| {
        let (sum, n) = powers.iter().filter(|p| **p > least).fold((0.0, 0), |(sum, n), p| (sum + p, n + 1));
        sum / n.max(1) as f32
    };
    // Nothing under -60 dB counts, nor anything 10 dB below the rest.
    mean_over(mean_over(1e-6) * 0.1).sqrt().max(1e-6)
}

/// Turn peaks down to `VOICE_PEAK`, beginning just before each one and
/// letting go slowly, so that it isn't heard as distortion.
fn limit(samples: &mut [f32], rate: u32) {
    let ahead = rate as usize / 200;
    let release = 1.0 / (rate as f32 * 0.04);
    let need: Vec<f32> = samples.iter().map(|s| (VOICE_PEAK / s.abs().max(VOICE_PEAK)).min(1.0)).collect();
    // The least of the next `ahead` samples, then the average of the last:
    // it has reached what a peak needs by the time the peak comes.
    let mut lowest = VecDeque::<usize>::new();
    let mut recent = VecDeque::from(vec![1.0f32; ahead + 1]);
    let (mut held, mut sum) = (1.0f32, (ahead + 1) as f64);
    let mut next = 0;
    for (i, sample) in samples.iter_mut().enumerate() {
        while next < need.len() && next <= i + ahead {
            while lowest.back().is_some_and(|b| need[*b] >= need[next]) { lowest.pop_back(); }
            lowest.push_back(next);
            next += 1;
        }
        while lowest.front().is_some_and(|f| *f < i) { lowest.pop_front(); }
        held = (held + (1.0 - held) * release).min(lowest.front().map_or(1.0, |f| need[*f]));
        sum += f64::from(held) - f64::from(recent.pop_front().unwrap_or(1.0));
        recent.push_back(held);
        // A peak in the first moments comes before the average has settled.
        *sample = (*sample * (sum / (ahead + 1) as f64) as f32).clamp(-VOICE_PEAK, VOICE_PEAK);
    }
}

fn assemble(samples: &[f32], rate: u32, (from, to, gain): (u32, u32, f32)) -> Vec<f32> {
    let at = |ms: u32| (rate as usize * ms as usize / 1000).min(samples.len());
    let speech = &samples[at(from)..at(to)];
    let edge = rate as usize / 200;
    let mut out: Vec<f32> = speech.iter().enumerate().map(|(i, s)| {
        let soft = (i.min(speech.len() - i) as f32 / edge as f32).min(1.0);
        s * gain * soft
    }).collect();
    limit(&mut out, rate);
    out
}

/// Get a clip ready to play. `sound`: it's off the soundboard.
pub async fn prepare(clip: bytes::Bytes, max_secs: u32, sound: bool) -> Result<Arc<Voice>, String> {
    let (a, b) = tokio::join!(decode(clip.clone(), 44_100, max_secs), decode(clip, 48_000, max_secs));
    let (a, b) = (a?, b?);
    // Both are cut at the same moments, so players in a group stay together.
    let extent = extent(&b, 48_000).ok_or("There was nothing to hear in that recording")?;
    let voice = Voice { at_44k: assemble(&a, 44_100, extent), at_48k: assemble(&b, 48_000, extent), ms: 0, sound, frames: Default::default() };
    let ms = (voice.at_48k.len() / 48) as u32;
    Ok(Arc::new(Voice { ms, ..voice }))
}

/// 16-bit PCM as a WAV file.
pub fn wav(pcm: &[u8], rate: u32, channels: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    let block = channels * 2;
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0");
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(b"\x10\0data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_speech_and_levels_it() {
        let rate = 48_000;
        let mut clip = vec![0.0; rate as usize];
        clip.extend((0..rate).map(|i| 0.1 * (i as f32 * 0.05).sin()));
        clip.extend(vec![0.0; rate as usize]);
        let found = extent(&clip, rate).unwrap();
        assert!((900..1000).contains(&found.0) && (2000..2150).contains(&found.1), "{found:?}");
        let out = assemble(&clip, rate, found);
        // A steady tone is as loud as its peak allows.
        let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - VOICE_PEAK).abs() < 0.01, "{peak}");
        // Nothing goes before the speech.
        assert_eq!(out.len(), (rate * (found.1 - found.0) / 1000) as usize);
        assert!(extent(&vec![0.0; 48_000], rate).is_none());
        // A hiss isn't blown up to full volume.
        let quiet = assemble(&[0.01; 4800], rate, extent(&[0.01; 4800], rate).unwrap());
        assert!(quiet.iter().all(|s| s.abs() <= 0.01 * MAX_GAIN + 0.001));
    }

    #[test]
    fn makes_speech_loud_without_clipping() {
        // Like speech: quiet for its peaks, with pauses between the words.
        for rate in [44_100u32, 48_000] {
            let clip: Vec<f32> = (0..rate * 3).map(|i| {
                let t = i as f32 / rate as f32;
                if t % 1.0 > 0.7 { return 0.0; }
                let sharp = if t % 0.25 < 0.004 { 0.6 } else { 0.05 };
                sharp * (t * 300.0 * std::f32::consts::TAU).sin()
            }).collect();
            let found = extent(&clip, rate).unwrap();
            let out = assemble(&clip, rate, found);
            let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!(peak <= VOICE_PEAK, "{peak}");
            // By its peak alone it would be 1.5 times as loud.
            let louder = loudness(&out, rate) / loudness(&clip, rate);
            assert!(louder > 1.9, "{louder}");
            // The limiter glides: no steps that would click.
            let steady: Vec<f32> = (0..rate).map(|i| if i == rate / 2 { 4.0 } else { 0.5 }).collect();
            let mut limited = steady.clone();
            limit(&mut limited, rate);
            let mid = rate as usize / 2;
            assert!(limited[mid] <= VOICE_PEAK && limited[mid] > VOICE_PEAK * 0.95, "{}", limited[mid]);
            assert!(limited[..mid].windows(2).chain(limited[mid + 1..].windows(2)).all(|w| (w[1] - w[0]).abs() < 0.01));
            assert_eq!(limited[mid - 1000], 0.5);
        }
    }

    #[test]
    fn writes_wav() {
        let w = wav(&[1, 0, 2, 0], 22_050, 1);
        assert_eq!(w.len(), 48);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 22_050);
        assert_eq!(u32::from_le_bytes(w[28..32].try_into().unwrap()), 44_100);
        assert_eq!(u16::from_le_bytes(w[34..36].try_into().unwrap()), 16);
        assert_eq!(&w[36..40], b"data");
    }
}
