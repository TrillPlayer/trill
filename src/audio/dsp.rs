//! A player's sound settings, applied in Trill's own pipeline: speech
//! softening (a de-esser and presence cuts), evening out (a slow compressor
//! and a limiter) and left/right balance. These used to be an FFmpeg filter
//! chain (`deesser`, `equalizer`, `acompressor`, `alimiter`, `pan`), and the
//! settings keep the same strengths.
//!
//! Everything works on interleaved stereo `f32` at the output rate.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sound {
    /// 0-3: tames sibilance and dips the harsh presence band, leaving the
    /// lows and the top alone (cutting those makes voices muffled).
    pub soften: u8,
    /// 0-2: a slow compressor, so it rides the level without pumping, with
    /// a limiter for what the make-up gain pushes too far.
    pub even_out: u8,
    /// -100 (left only) to 100 (right only): turns the other side down.
    pub balance: i8,
}

impl Sound {
    pub fn new(soften: u8, even_out: u8, balance: i8) -> Option<Sound> {
        let sound = Sound { soften: soften.min(3), even_out: even_out.min(2), balance: balance.clamp(-100, 100) };
        (sound != Sound::default()).then_some(sound)
    }
}

/// A second-order filter (RBJ cookbook), one state per channel.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [[f32; 2]; 2],
}

impl Biquad {
    /// A peaking EQ: `gain_db` at `freq`, with bandwidth `q`.
    fn peaking(rate: f32, freq: f32, q: f32, gain_db: f32) -> Biquad {
        let a = 10f32.powf(gain_db / 40.0);
        let w = std::f32::consts::TAU * freq.min(rate * 0.45) / rate;
        let alpha = w.sin() / (2.0 * q);
        let cos = w.cos();
        let a0 = 1.0 + alpha / a;
        Biquad::norm([1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a], a0, [-2.0 * cos, 1.0 - alpha / a])
    }

    fn highpass(rate: f32, freq: f32, q: f32) -> Biquad {
        let w = std::f32::consts::TAU * freq.min(rate * 0.45) / rate;
        let alpha = w.sin() / (2.0 * q);
        let cos = w.cos();
        let a0 = 1.0 + alpha;
        Biquad::norm([(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0], a0, [-2.0 * cos, 1.0 - alpha])
    }

    fn norm(b: [f32; 3], a0: f32, a: [f32; 2]) -> Biquad {
        Biquad { b: b.map(|v| v / a0), a: a.map(|v| v / a0), z: [[0.0; 2]; 2] }
    }

    #[inline]
    fn run(&mut self, ch: usize, x: f32) -> f32 {
        // Transposed direct form II.
        let z = &mut self.z[ch];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

fn coef(rate: f32, ms: f32) -> f32 {
    (-1.0 / (rate * ms / 1000.0).max(1.0)).exp()
}

/// Turns sibilance down: the band above about 5 kHz is followed, and when it
/// stands out from the rest of the signal it's pulled back, up to `intensity`.
struct DeEsser {
    split: Biquad,
    intensity: f32,
    attack: f32,
    release: f32,
    env_high: f32,
    env_all: f32,
}

impl DeEsser {
    fn new(rate: f32, intensity: f32) -> DeEsser {
        DeEsser {
            split: Biquad::highpass(rate, 5000.0, 0.707),
            intensity,
            attack: coef(rate, 1.0),
            release: coef(rate, 60.0),
            env_high: 0.0,
            env_all: 0.0,
        }
    }

    #[inline]
    fn run(&mut self, l: &mut f32, r: &mut f32) {
        let (hl, hr) = (self.split.run(0, *l), self.split.run(1, *r));
        let follow = |env: f32, level: f32, attack, release| {
            let c = if level > env { attack } else { release };
            level + c * (env - level)
        };
        self.env_high = follow(self.env_high, hl.abs().max(hr.abs()), self.attack, self.release);
        self.env_all = follow(self.env_all, l.abs().max(r.abs()), self.attack, self.release);
        // How much of the signal is sibilance: past a third, start pulling it back.
        let share = self.env_high / (self.env_all + 1e-6);
        let amount = ((share - 0.33) / 0.4).clamp(0.0, 1.0);
        let cut = self.intensity * amount * amount * (3.0 - 2.0 * amount);
        *l -= hl * cut;
        *r -= hr * cut;
    }
}

/// A feed-forward compressor with a soft knee, linked across both channels,
/// detecting RMS like FFmpeg's `acompressor`.
struct Compressor {
    threshold_db: f32,
    ratio: f32,
    knee_db: f32,
    makeup: f32,
    attack: f32,
    release: f32,
    env: f32,
}

impl Compressor {
    fn new(rate: f32, threshold: f32, ratio: f32, attack_ms: f32, release_ms: f32, knee_db: f32, makeup: f32) -> Compressor {
        Compressor {
            threshold_db: 20.0 * threshold.log10(),
            ratio,
            knee_db,
            makeup,
            attack: coef(rate, attack_ms),
            release: coef(rate, release_ms),
            env: 0.0,
        }
    }

    #[inline]
    fn run(&mut self, l: &mut f32, r: &mut f32) {
        let power = (*l * *l + *r * *r) / 2.0;
        let c = if power > self.env { self.attack } else { self.release };
        self.env = power + c * (self.env - power);
        let level = 10.0 * (self.env + 1e-12).log10();
        let over = level - self.threshold_db;
        let half = self.knee_db / 2.0;
        let reduce = if over <= -half {
            0.0
        } else if over >= half {
            over * (1.0 - 1.0 / self.ratio)
        } else {
            (1.0 - 1.0 / self.ratio) * (over + half).powi(2) / (2.0 * self.knee_db)
        };
        let gain = 10f32.powf(-reduce / 20.0) * self.makeup;
        *l *= gain;
        *r *= gain;
    }
}

/// A look-ahead peak limiter: nothing leaves above `limit`. The gain falls
/// over the look-ahead before a peak and recovers over the release.
struct Limiter {
    limit: f32,
    delay: std::collections::VecDeque<(f32, f32)>,
    /// (sample number, needed gain), increasing gains: a sliding minimum.
    needed: std::collections::VecDeque<(u64, f32)>,
    n: u64,
    lookahead: usize,
    gain: f32,
    release: f32,
}

impl Limiter {
    fn new(rate: f32, limit: f32) -> Limiter {
        let lookahead = (rate * 0.005) as usize + 1;
        Limiter {
            limit,
            delay: std::collections::VecDeque::with_capacity(lookahead + 1),
            needed: std::collections::VecDeque::with_capacity(lookahead + 1),
            n: 0,
            lookahead,
            gain: 1.0,
            release: coef(rate, 50.0),
        }
    }

    /// Takes a frame in, gives the frame from `lookahead` ago out (silence
    /// until the delay line fills).
    #[inline]
    fn run(&mut self, l: &mut f32, r: &mut f32) {
        let peak = l.abs().max(r.abs());
        let need = if peak > self.limit { self.limit / peak } else { 1.0 };
        while self.needed.back().is_some_and(|&(_, g)| g >= need) {
            self.needed.pop_back();
        }
        self.needed.push_back((self.n, need));
        let oldest = self.n.saturating_sub(self.lookahead as u64);
        while self.needed.front().is_some_and(|&(i, _)| i < oldest) {
            self.needed.pop_front();
        }
        self.n += 1;
        self.delay.push_back((*l, *r));
        let target = self.needed.front().map_or(1.0, |&(_, g)| g);
        // Fall towards the target within the look-ahead, never above it.
        self.gain = if target < self.gain {
            (self.gain - (self.gain - target) / self.lookahead as f32 * 4.0).max(target)
        } else {
            target + self.release * (self.gain - target)
        };
        if self.delay.len() <= self.lookahead {
            *l = 0.0;
            *r = 0.0;
            return;
        }
        let (dl, dr) = self.delay.pop_front().unwrap();
        // The window still holds this sample's need, so this is only a safety net.
        let g = self.gain.min(self.needed.front().map_or(1.0, |&(_, g)| g));
        *l = (dl * g).clamp(-self.limit, self.limit);
        *r = (dr * g).clamp(-self.limit, self.limit);
    }

    /// Frames still in the delay line, for the end of the stream.
    fn drain(&mut self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.delay.len() * 2);
        for _ in 0..self.lookahead.min(self.delay.len()) {
            let (mut l, mut r) = (0.0, 0.0);
            self.run(&mut l, &mut r);
            out.extend([l, r]);
        }
        out
    }
}

/// The whole chain, in FFmpeg's order: de-esser and EQ, compressor,
/// limiter, then balance.
pub struct Chain {
    deesser: Option<DeEsser>,
    eq: Vec<Biquad>,
    compressor: Option<Compressor>,
    limiter: Option<Limiter>,
    gains: (f32, f32),
}

impl Chain {
    pub fn new(sound: Sound, rate: u32) -> Chain {
        let rate = rate as f32;
        let (intensity, eq): (f32, &[(f32, f32, f32)]) = match sound.soften {
            1 => (0.4, &[(3200.0, 1.0, -2.0)]),
            2 => (0.6, &[(3200.0, 1.0, -3.5), (6500.0, 1.5, -2.0)]),
            3.. => (0.8, &[(3000.0, 0.9, -5.0), (6500.0, 1.5, -3.0)]),
            _ => (0.0, &[]),
        };
        // FFmpeg's equalizer width `w` with `t=q` is a Q.
        let compressor = match sound.even_out {
            0 => None,
            1 => Some(Compressor::new(rate, 0.05, 2.0, 200.0, 2000.0, 6.0, 1.6)),
            _ => Some(Compressor::new(rate, 0.0316, 3.5, 120.0, 1500.0, 6.0, 2.24)),
        };
        let b = sound.balance.clamp(-100, 100) as f32 / 100.0;
        Chain {
            deesser: (intensity > 0.0).then(|| DeEsser::new(rate, intensity)),
            eq: eq.iter().map(|&(f, q, g)| Biquad::peaking(rate, f, q, g)).collect(),
            limiter: compressor.is_some().then(|| Limiter::new(rate, 0.95)),
            compressor,
            gains: ((1.0 - b).min(1.0), (1.0 + b).min(1.0)),
        }
    }

    /// Process interleaved stereo in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        for frame in buf.chunks_exact_mut(2) {
            let (mut l, mut r) = (frame[0], frame[1]);
            if let Some(d) = &mut self.deesser {
                d.run(&mut l, &mut r);
            }
            for eq in &mut self.eq {
                l = eq.run(0, l);
                r = eq.run(1, r);
            }
            if let Some(c) = &mut self.compressor {
                c.run(&mut l, &mut r);
            }
            if let Some(lim) = &mut self.limiter {
                lim.run(&mut l, &mut r);
            }
            frame[0] = l * self.gains.0;
            frame[1] = r * self.gains.1;
        }
    }

    /// Audio still held back by the limiter's look-ahead.
    pub fn finish(&mut self) -> Vec<f32> {
        let mut tail = self.limiter.as_mut().map(Limiter::drain).unwrap_or_default();
        for frame in tail.chunks_exact_mut(2) {
            frame[0] *= self.gains.0;
            frame[1] *= self.gains.1;
        }
        tail
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: f32, secs: f32, level: f32) -> Vec<f32> {
        (0..(rate * secs) as usize)
            .flat_map(|i| {
                let v = level * (std::f32::consts::TAU * freq * i as f32 / rate).sin();
                [v, v]
            })
            .collect()
    }

    fn rms(buf: &[f32], ch: usize) -> f32 {
        let n = buf.len() / 2;
        (buf.iter().skip(ch).step_by(2).map(|v| v * v).sum::<f32>() / n as f32).sqrt()
    }

    #[test]
    fn balance_turns_the_other_side_down() {
        let mut buf = tone(440.0, 44100.0, 0.5, 0.5);
        Chain::new(Sound { balance: -50, ..Default::default() }, 44100).process(&mut buf);
        let (l, r) = (rms(&buf, 0), rms(&buf, 1));
        assert!((l - 0.3535).abs() < 0.01, "{l}");
        assert!((r / l - 0.5).abs() < 0.01, "{r}");
        let mut buf = tone(440.0, 44100.0, 0.5, 0.5);
        Chain::new(Sound { balance: 100, ..Default::default() }, 44100).process(&mut buf);
        assert_eq!(rms(&buf, 0), 0.0);
    }

    #[test]
    fn softening_cuts_presence_but_not_the_lows() {
        for soften in 1..=3 {
            let chain = |freq| {
                let mut buf = tone(freq, 48000.0, 1.0, 0.3);
                Chain::new(Sound { soften, ..Default::default() }, 48000).process(&mut buf);
                rms(&buf[48000..], 0) / (0.3 / 2f32.sqrt())
            };
            let (low, mid, high) = (chain(200.0), chain(3200.0), chain(7000.0));
            assert!((low - 1.0).abs() < 0.03, "lows changed at {soften}");
            assert!(mid < 0.85, "presence not cut at {soften}");
            assert!(high < 0.9, "sibilance not cut at {soften}");
        }
    }

    #[test]
    fn evening_out_lifts_quiet_speech_and_never_clips() {
        let mut quiet = tone(300.0, 44100.0, 3.0, 0.02);
        Chain::new(Sound { even_out: 2, ..Default::default() }, 44100).process(&mut quiet);
        assert!(rms(&quiet[88200..], 0) > 0.02 / 2f32.sqrt() * 1.8);
        let mut loud = tone(300.0, 44100.0, 3.0, 1.0);
        let mut chain = Chain::new(Sound { even_out: 1, ..Default::default() }, 44100);
        chain.process(&mut loud);
        let tail = chain.finish();
        assert!(loud.iter().chain(&tail).all(|v| v.abs() <= 0.95 + 1e-6));
        // About 11 dB of gain reduction, as FFmpeg's acompressor gives.
        assert!((0.15..0.4).contains(&rms(&loud[88200..], 0)));
    }

    #[test]
    fn neutral_settings_are_no_settings() {
        assert_eq!(Sound::new(0, 0, 0), None);
        assert_eq!(Sound::new(9, 9, 0), Some(Sound { soften: 3, even_out: 2, balance: 0 }));
    }
}
