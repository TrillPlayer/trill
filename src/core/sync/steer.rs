//! Steering one of Trill's own players by its speed.
//!
//! Each comparison with the group's leader is a few ms out either way, and a
//! change of speed is heard only once the audio already queued has played, up
//! to four seconds later. So the steering keeps its own running estimate of
//! the error and of the difference between the two players' clocks, corrects
//! it a little with every comparison, and works out where the error will be
//! when a change made now is heard. The clock difference is cancelled all the
//! time; what's left of the error is closed over several seconds.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How quickly the estimates follow the comparisons: noise shorter than this
/// is averaged out.
const SMOOTH_S: f64 = 12.0;
/// An error is closed over about this long.
const CLOSE_S: f64 = 10.0;
/// More than two clocks can differ by.
const MAX_CLOCK_PPM: f64 = 500.0;
/// Until it has been measured: a deep output queue.
const DEFAULT_DELAY_S: f64 = 3.0;
/// A comparison this far from the estimate is left out, unless it lasts.
const OUTLIER_MS: f64 = 20.0;
/// After a jump, learn the clock difference again once the error is known.
const LEARN_AFTER: u32 = 10;
/// Too small a change of pitch to hear.
pub(super) const GENTLE_PPM: f64 = 5000.0;

pub(super) struct Steer {
    /// The leader and stream the estimates are for.
    reference: String,
    stream: u32,
    error_ms: f64,
    /// ms gained on the leader per second, were the speed not adjusted.
    clock: f64,
    samples: u32,
    outliers: u8,
    last: Option<Instant>,
    /// Speed adjustments sent, in ms per second.
    sent: VecDeque<(Instant, f64)>,
    delay_s: f64,
    delay_known: bool,
    delay_spread_s: f64,
    noise: f64,
}

impl Default for Steer {
    fn default() -> Self {
        Self {
            reference: String::new(),
            stream: 0,
            error_ms: 0.0,
            clock: 0.0,
            samples: 0,
            outliers: 0,
            last: None,
            sent: VecDeque::new(),
            delay_s: DEFAULT_DELAY_S,
            delay_known: false,
            delay_spread_s: 0.0,
            noise: 0.0,
        }
    }
}

impl Steer {
    /// Start the error estimate afresh. What was learned about the players
    /// is kept.
    pub(super) fn restart(&mut self) {
        self.samples = 0;
        self.outliers = 0;
        self.last = None;
    }

    /// Follow `reference` through `stream`. For a new leader, `clock_ppm` is a
    /// first idea of how fast this player runs. The error can jump at a new
    /// track, as decoders trim its ends differently.
    pub(super) fn follow(&mut self, reference: &str, stream: u32, clock_ppm: i32) {
        if self.stream != stream {
            self.stream = stream;
            self.restart();
        }
        if self.reference != reference {
            self.reference = reference.to_string();
            self.clock = f64::from(clock_ppm).clamp(-MAX_CLOCK_PPM, MAX_CLOCK_PPM) / 1000.0;
            self.restart();
        }
    }

    /// A hold or skip was heard this long after it was sent.
    pub(super) fn learn_delay(&mut self, delay: Duration) {
        let delay = delay.as_secs_f64().min(5.0);
        if self.delay_known {
            self.delay_spread_s += ((delay - self.delay_s).abs() - self.delay_spread_s) / 4.0;
            self.delay_s += (delay - self.delay_s) / 4.0;
        } else {
            self.delay_s = delay;
            self.delay_known = true;
        }
    }

    /// How far the adjustments heard between two times moved the player.
    fn moved(&self, from: Instant, to: Instant) -> f64 {
        let mut total = 0.0;
        for (i, (start, rate)) in self.sent.iter().enumerate() {
            let end = self.sent.get(i + 1).map_or(to, |next| next.0.min(to));
            total += end.saturating_duration_since((*start).max(from)).as_secs_f64() * rate;
        }
        total
    }

    /// Take in a comparison, `error` ms ahead of the leader, and return the
    /// speed adjustment to use from now on, in ppm. `trust` is 1 for a prompt
    /// report, and less for one whose timing is uncertain.
    pub(super) fn update(&mut self, error: f64, trust: f64, limit_ppm: f64, at: Instant) -> i32 {
        let delay = Duration::from_secs_f64(self.delay_s);
        let heard = |t: Instant| t.checked_sub(delay).unwrap_or(t);
        let dt = self.last.map_or(0.0, |last| at.saturating_duration_since(last).as_secs_f64());
        if dt > 5.0 {
            self.restart();
        }
        if let Some(last) = self.last {
            self.error_ms += self.clock * dt + self.moved(heard(last), heard(at));
        }
        let off = error - self.error_ms;
        if self.samples == 0 {
            self.error_ms = error;
            self.samples = 1;
        } else if off.abs() > OUTLIER_MS && self.outliers < 3 {
            self.outliers += 1;
        } else if off.abs() > OUTLIER_MS {
            // A real step, as when two decoders trim a track differently.
            self.error_ms = error;
            self.samples = 1;
            self.outliers = 0;
        } else {
            self.outliers = 0;
            self.samples += 1;
            self.noise += (off * off - self.noise) * (dt / 60.0).min(1.0);
            let settled = 2.0 / SMOOTH_S * dt;
            self.error_ms += off * trust * settled.max(1.0 / f64::from(self.samples)).min(1.0);
            if self.samples > LEARN_AFTER {
                self.clock += off * trust * dt / (SMOOTH_S * SMOOTH_S);
            }
            self.clock = self.clock.clamp(-MAX_CLOCK_PPM / 1000.0, MAX_CLOCK_PPM / 1000.0);
        }
        self.last = Some(at);

        let ahead = self.error_ms + self.clock * self.delay_s + self.moved(heard(at), at);
        let close = (ahead / CLOSE_S).clamp(-limit_ppm / 1000.0, limit_ppm / 1000.0);
        ((-self.clock - close) * 1000.0).round() as i32
    }

    /// The adjustment that only cancels the clock difference.
    pub(super) fn steady_ppm(&self) -> i32 {
        (-self.clock * 1000.0).round() as i32
    }

    pub(super) fn sent(&mut self, ppm: i32, at: Instant) {
        self.sent.push_back((at, f64::from(ppm) / 1000.0));
        // Keep the one in force before the oldest time still needed.
        while self.sent.get(1).is_some_and(|next| at.saturating_duration_since(next.0) > Duration::from_secs(12)) {
            self.sent.pop_front();
        }
    }

    pub(super) fn report(&self) -> serde_json::Value {
        let known = |v: f64| self.last.is_some().then(|| (v * 10.0).round() / 10.0);
        serde_json::json!({
            "error_ms": known(self.error_ms),
            "gains_ppm": known(self.clock * 1000.0),
            "noise_ms": known(self.noise.sqrt()),
            "correction_delay_ms": self.delay_known.then_some((self.delay_s * 1000.0) as u32),
            "correction_delay_spread_ms": self.delay_known.then_some((self.delay_spread_s * 1000.0) as u32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steer a player that starts `error` ms ahead and gains `clock` ppm on
    /// the leader. Changes are heard `delay` seconds late, and comparisons,
    /// one a second, are up to 6 ms out. Returns the true error each second.
    fn run(steer: &mut Steer, mut error: f64, clock: f64, delay: usize, seconds: usize) -> (Vec<f64>, Vec<i32>) {
        let start = Instant::now();
        let (mut heard, mut errors, mut rates) = (VecDeque::from(vec![0; delay]), Vec::new(), Vec::new());
        let mut seed = 1_u64;
        for second in 0..seconds {
            let at = start + Duration::from_secs(second as u64);
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let noise = (seed >> 33) as f64 / f64::from(1_u32 << 31) * 12.0 - 6.0;
            let ppm = steer.update((error + noise).round(), 1.0, GENTLE_PPM, at);
            steer.sent(ppm, at);
            heard.push_back(ppm);
            rates.push(ppm);
            error += (clock + f64::from(heard.pop_front().unwrap())) / 1000.0;
            errors.push(error);
        }
        (errors, rates)
    }

    #[test]
    fn a_clock_difference_is_learned_and_cancelled() {
        let mut steer = Steer::default();
        let (errors, _) = run(&mut steer, 0.0, 110.0, 3, 600);
        let settled = &errors[90..];
        let mean = settled.iter().sum::<f64>() / settled.len() as f64;
        assert!(mean.abs() < 0.5, "mean {mean}");
        assert!(settled.iter().all(|e| e.abs() < 3.0), "{errors:?}");
        assert!((steer.clock * 1000.0 - 110.0).abs() < 100.0, "{}", steer.clock);
    }

    #[test]
    fn an_error_closes_without_swinging_whatever_the_delay() {
        for delay in [0, 1, 3, 5] {
            let (errors, rates) = run(&mut Steer::default(), 50.0, -80.0, delay, 300);
            assert!(errors[45..].iter().all(|e| e.abs() < 5.0), "{delay}: {errors:?}");
            assert!(errors.iter().all(|e| *e > -5.0), "{delay}: {errors:?}");
            assert!(rates.iter().all(|r| r.abs() <= 5500));
        }
    }

    #[test]
    fn a_jump_at_a_new_track_is_not_taken_for_a_clock_difference() {
        let mut steer = Steer::default();
        steer.follow("leader", 1, 0);
        run(&mut steer, 0.0, 100.0, 3, 300);
        let before = steer.clock;
        steer.follow("leader", 2, 0);
        let (errors, _) = run(&mut steer, -14.0, 100.0, 3, 60);
        assert!((steer.clock - before).abs() < 0.1, "{before} {}", steer.clock);
        assert!(errors[25..].iter().all(|e| e.abs() < 4.0), "{errors:?}");
    }

    #[test]
    fn one_bad_comparison_is_ignored_and_a_step_is_followed() {
        let mut steer = Steer::default();
        let start = Instant::now();
        let mut feed = |second: u64, error: f64| {
            let at = start + Duration::from_secs(second);
            let ppm = steer.update(error, 1.0, GENTLE_PPM, at);
            steer.sent(ppm, at);
            ppm
        };
        for second in 0..20 {
            feed(second, 0.0);
        }
        assert_eq!(feed(20, 45.0), 0);
        for second in 21..24 {
            feed(second, -40.0);
        }
        assert!(feed(24, -40.0) > 2000);
    }
}
