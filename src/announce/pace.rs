//! How fast typed messages are spoken.
//!
//! Wyoming has no way to ask for a speed, and Piper servers are often set to
//! one that rushes some voices. So Trill times a sentence in the chosen
//! voice, then slows or quickens messages itself, keeping the pitch.

use super::piper;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Something ordinary, without a pause in it, to time a voice by.
const SENTENCE: &str = "Please bring all the washing in from the garden before the rain gets here this afternoon.";
/// Piper's settings can change, so voices are timed again after this long.
const FRESH: Duration = Duration::from_secs(3600);
/// A gap this long is between sentences. It isn't stretched.
const PAUSE_MS: usize = 300;

/// Speak `text` at `speed` words a minute, or for 0 as Piper does.
pub async fn speak(address: &str, text: &str, voice: &str, speaker: &str, speed: u32) -> Result<Vec<u8>, String> {
    let wav = piper::speak(address, text, voice, speaker).await?;
    if speed == 0 { return Ok(wav); }
    let natural = match natural(address, voice, speaker).await {
        Ok(natural) => natural,
        Err(error) => {
            tracing::warn!("couldn't time {voice}, so it speaks at its own speed: {error}");
            return Ok(wav);
        }
    };
    let times = (natural / speed as f32).clamp(0.6, 2.2);
    if (0.97..1.03).contains(&times) { return Ok(wav); }
    tokio::task::spawn_blocking(move || {
        let (samples, rate) = mono(&wav);
        let pcm: Vec<u8> = stretch(&samples, rate, times).iter().flat_map(|s| (*s as i16).to_le_bytes()).collect();
        super::wav(&pcm, rate, 1)
    }).await.map_err(|e| e.to_string())
}

/// How many words a minute a voice says by itself.
async fn natural(address: &str, voice: &str, speaker: &str) -> Result<f32, String> {
    type Timed = HashMap<[String; 3], (f32, Instant)>;
    static TIMED: Mutex<Option<Timed>> = Mutex::new(None);
    let key = [address, voice, speaker].map(String::from);
    if let Some((speed, _)) = TIMED.lock().get_or_insert_default().get(&key).filter(|(_, at)| at.elapsed() < FRESH) {
        return Ok(*speed);
    }
    let (samples, rate) = mono(&piper::speak(address, SENTENCE, voice, speaker).await?);
    let (from, to, _) = super::extent(&samples.iter().map(|s| s / 32_768.0).collect::<Vec<_>>(), rate).ok_or("it was silent")?;
    let speed = SENTENCE.split(' ').count() as f32 * 60_000.0 / to.saturating_sub(from + super::AFTER_MS).max(1) as f32;
    tracing::info!("{} speaks at {speed:.0} words a minute", if voice.is_empty() { "Piper's own voice" } else { voice });
    let mut timed = TIMED.lock();
    let timed = timed.get_or_insert_default();
    timed.retain(|_, (_, at)| at.elapsed() < FRESH);
    timed.insert(key, (speed, Instant::now()));
    Ok(speed)
}

/// The samples and rate of a WAV from [`super::wav`].
fn mono(wav: &[u8]) -> (Vec<f32>, u32) {
    let channels = usize::from(u16::from_le_bytes([wav[22], wav[23]]));
    let samples: Vec<f32> = wav[44..].chunks_exact(2).map(|s| f32::from(i16::from_le_bytes([s[0], s[1]]))).collect();
    (samples.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32).collect(),
        u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]))
}

/// Make speech last `times` as long at the same pitch: overlapping frames,
/// each taken from where it best carries on from the one before (WSOLA).
fn stretch(x: &[f32], rate: u32, times: f32) -> Vec<f32> {
    let hop = rate as usize * 15 / 1000;
    let frame = hop * 2;
    // Far enough to line up the slowest vibration of a deep voice.
    let reach = rate as usize * 12 / 1000;
    if x.len() < frame + reach { return x.to_vec(); }
    let pause = pauses(x, rate);
    let window: Vec<f32> = (0..frame).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / frame as f32).cos()).collect();
    let mut out: Vec<f32> = x[..hop].to_vec();
    out.resize(frame, 0.0);
    for i in hop..frame { out[i] = x[i] * window[i]; }
    let (mut at, mut last) = (0f64, 0usize);
    loop {
        let quiet = pause[(at as usize / (rate as usize / 100)).min(pause.len() - 1)];
        at += if quiet { hop as f64 } else { hop as f64 / f64::from(times) };
        let (low, high) = ((at as usize).saturating_sub(reach), at as usize + reach);
        let follows = last + hop;
        if high + frame > x.len() || follows + frame > x.len() { break; }
        let wanted = &x[follows..follows + frame];
        let mut best = (f32::MIN, at as usize);
        for start in low..=high {
            let there = &x[start..start + frame];
            let (mut alike, mut power) = (0f32, 1f32);
            for (a, b) in wanted.iter().zip(there) { alike += a * b; power += b * b; }
            let score = alike / power.sqrt();
            if score > best.0 { best = (score, start); }
        }
        last = best.1;
        let begin = out.len() - hop;
        out.resize(begin + frame, 0.0);
        for i in 0..frame { out[begin + i] += x[last + i] * window[i]; }
    }
    // What's left goes on as it is.
    let begin = out.len() - hop;
    let rest = &x[last + hop..];
    out.resize(begin + rest.len().max(hop), 0.0);
    for (i, s) in rest.iter().enumerate() { out[begin + i] += s * if i < hop { window[i] } else { 1.0 }; }
    for s in &mut out { *s = s.clamp(-32_768.0, 32_767.0); }
    out
}

/// Which hundredths of a second are in a gap between sentences.
fn pauses(x: &[f32], rate: u32) -> Vec<bool> {
    let limit = x.iter().fold(0f32, |m, s| m.max(s.abs())) * 0.02;
    let mut quiet: Vec<bool> = x.chunks(rate as usize / 100).map(|w| w.iter().all(|s| s.abs() <= limit)).collect();
    for run in quiet.chunk_by_mut(|a, b| a == b) {
        if run[0] && run.len() * 10 < PAUSE_MS { run.fill(false); }
    }
    quiet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, ms: u32, hz: f32) -> Vec<f32> {
        (0..rate * ms / 1000).map(|i| 9000.0 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin()).collect()
    }
    fn hertz(x: &[f32], rate: u32) -> f32 {
        x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32 * rate as f32 / x.len() as f32
    }

    #[test]
    fn lasts_longer_at_the_same_pitch() {
        for rate in [16_000, 22_050] {
            for (hz, times) in [(90.0, 1.7), (220.0, 1.4), (220.0, 0.7), (1000.0, 2.0)] {
                let out = stretch(&tone(rate, 2000, hz), rate, times);
                let took = out.len() as f32 / rate as f32 / 2.0;
                assert!((took / times - 1.0).abs() < 0.04, "{rate} {hz} {times}: {took}");
                assert!((hertz(&out, rate) / hz - 1.0).abs() < 0.02, "{rate} {hz} {times}: {}", hertz(&out, rate));
                // No bumps or dips where the frames join.
                let peaks: Vec<f32> = out.chunks_exact(rate as usize / 40).map(|w| w.iter().fold(0f32, |m, s| m.max(s.abs()))).collect();
                assert!(peaks.iter().all(|p| (7800.0..9900.0).contains(p)), "{rate} {hz} {times}: {peaks:?}");
            }
        }
    }

    #[test]
    fn gaps_between_sentences_stay_as_they_are() {
        let rate = 22_050;
        let said = [tone(rate, 1000, 200.0), vec![0.0; rate as usize], tone(rate, 1000, 200.0)].concat();
        let out = stretch(&said, rate, 1.5);
        let secs = out.len() as f32 / rate as f32;
        assert!((3.85..4.1).contains(&secs), "{secs}");
        // Nothing to work with is left alone.
        assert_eq!(stretch(&[1.0; 100], rate, 1.5).len(), 100);
    }

    #[tokio::test]
    async fn speaks_at_the_speed_asked_for() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        // A 16 kHz voice that takes two seconds over anything: 480 words a minute.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            loop {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                stream.read_line(&mut String::new()).await.unwrap();
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let pcm: Vec<u8> = tone(16_000, 2000, 200.0).iter().flat_map(|s| (*s as i16).to_le_bytes()).collect();
                let mut reply = format!("{{\"type\":\"audio-start\",\"data\":{{\"rate\":16000,\"width\":2,\"channels\":1}}}}\n{{\"type\":\"audio-chunk\",\"payload_length\":{}}}\n", pcm.len()).into_bytes();
                reply.extend(pcm);
                reply.extend(b"{\"type\":\"audio-stop\"}\n");
                stream.get_mut().write_all(&reply).await.unwrap();
            }
        });
        let secs = |wav: Vec<u8>| { let (x, rate) = mono(&wav); assert_eq!(rate, 16_000); x.len() as f32 / rate as f32 };
        assert_eq!(secs(speak(&address, "Tea", "", "", 0).await.unwrap()), 2.0);
        let slower = secs(speak(&address, "Tea", "", "", 320).await.unwrap());
        assert!((2.85..3.15).contains(&slower), "{slower}");
        let faster = secs(speak(&address, "Tea", "", "", 600).await.unwrap());
        assert!((1.5..1.7).contains(&faster), "{faster}");
        // The voice is only timed once.
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 4);
    }
}
