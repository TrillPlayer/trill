//! Announcements: a typed message or a recording, spoken on players over
//! whatever they are playing.
//!
//! * [`prepare`] turns a clip into a [`Voice`]: decoded in the sandboxed
//!   audio worker, levelled, and given a chime.
//! * [`mix`] plays a voice over a turned-down song, in one continuous stream.
//! * [`piper`] speaks typed messages, through a Wyoming server such as Piper.
//! * [`pace`] has them spoken at a comfortable speed.
//! * `core::announce` decides when, and moves players on and off the mix.
//!
//! Clips are only ever in memory, and go when the song they were mixed into
//! does.

pub mod mix;
pub mod pace;
pub mod piper;

pub use mix::Mix;

use std::sync::Arc;

/// The longest recording.
pub const MAX_SECS: u32 = 30;
/// The longest typed message, spoken: enough for all of `MAX_TEXT`, slowly.
pub const MAX_SPOKEN_SECS: u32 = 75;
/// The longest typed message, in characters.
pub const MAX_TEXT: usize = 500;
/// The largest recording accepted: 30 s of 48 kHz stereo WAV, and a little.
pub const MAX_CLIP: usize = 6 << 20;

/// The loudest a voice gets. With the music's share while it is turned down
/// (`mix::DUCK`) this stays under full scale, so nothing can clip.
pub const VOICE_PEAK: f32 = 0.8;
const _: () = assert!(VOICE_PEAK + mix::DUCK < 1.0);
/// A quiet recording is turned up by at most this much.
const MAX_GAIN: f32 = 10.0;
const CHIME_MS: u32 = 700;

/// A message ready to play: mono, at both the rates players are sent.
pub struct Voice {
    at_44k: Vec<f32>,
    at_48k: Vec<f32>,
    pub ms: u32,
}

impl Voice {
    pub fn samples(&self, rate: u32) -> &[f32] {
        if rate == 48_000 { &self.at_48k } else { &self.at_44k }
    }

    #[cfg(test)]
    pub fn test(ms: u32) -> Arc<Voice> {
        let tone = |rate: u32| (0..rate as usize * ms as usize / 1000)
            .map(|i| VOICE_PEAK * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin()).collect();
        Arc::new(Voice { at_44k: tone(44_100), at_48k: tone(48_000), ms })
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

/// Where the sound is in a clip, in ms, and its peak: silence at either end
/// of a recording is dead air on the player.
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
    Some((first.saturating_sub(5) as u32 * 10, last as u32 * 10 + AFTER_MS, peak))
}

/// Two soft notes, so people know to listen.
fn chime(rate: u32) -> Vec<f32> {
    let n = rate as usize * CHIME_MS as usize / 1000;
    let note = |t: f32, at: f32, freq: f32| {
        let t = t - at;
        if t < 0.0 { return 0.0; }
        let shape = (t / 0.008).min(1.0) * (-t * 6.0).exp();
        let w = std::f32::consts::TAU * freq * t;
        shape * (w.sin() + 0.25 * (2.0 * w).sin())
    };
    (0..n).map(|i| {
        let t = i as f32 / rate as f32;
        let end = ((n - i) as f32 / (rate as f32 * 0.05)).min(1.0);
        0.3 * end * (note(t, 0.0, 659.3) + note(t, 0.22, 880.0))
    }).collect()
}

fn assemble(samples: &[f32], rate: u32, (from, to, peak): (u32, u32, f32), with_chime: bool) -> Vec<f32> {
    let at = |ms: u32| (rate as usize * ms as usize / 1000).min(samples.len());
    let gain = (VOICE_PEAK / peak).min(MAX_GAIN);
    let speech = &samples[at(from)..at(to)];
    let edge = rate as usize / 200;
    let mut out = if with_chime { chime(rate) } else { vec![] };
    out.extend(speech.iter().enumerate().map(|(i, s)| {
        let soft = (i.min(speech.len() - i) as f32 / edge as f32).min(1.0);
        // The two rates peak a touch differently.
        (s * gain * soft).clamp(-VOICE_PEAK, VOICE_PEAK)
    }));
    out
}

/// Get a clip ready to play.
pub async fn prepare(clip: bytes::Bytes, with_chime: bool, max_secs: u32) -> Result<Arc<Voice>, String> {
    let (a, b) = tokio::join!(decode(clip.clone(), 44_100, max_secs), decode(clip, 48_000, max_secs));
    let (a, b) = (a?, b?);
    // Both are cut at the same moments, so players in a group stay together.
    let extent = extent(&b, 48_000).ok_or("There was nothing to hear in that recording")?;
    let voice = Voice { at_44k: assemble(&a, 44_100, extent, with_chime), at_48k: assemble(&b, 48_000, extent, with_chime), ms: 0 };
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
        let out = assemble(&clip, rate, found, true);
        let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - VOICE_PEAK).abs() < 0.01, "{peak}");
        assert!(chime(rate).iter().all(|s| s.abs() < VOICE_PEAK));
        assert!(extent(&vec![0.0; 48_000], rate).is_none());
        // A hiss isn't blown up to full volume.
        let quiet = assemble(&[0.01; 4800], rate, (0, 100, 0.01), false);
        assert!(quiet.iter().all(|s| s.abs() <= 0.1001));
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
