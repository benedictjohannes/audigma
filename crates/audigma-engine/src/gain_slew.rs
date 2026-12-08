//! Slew-limited software gain: the total gain (preamp, profile headroom, DSD gain, user volume)
//! moves toward its target at a bounded rate in dB per second, and mute fades the amplitude.
//!
//! A step in dB is a constant ratio in amplitude, so a dB-linear ramp costs one multiply per
//! sample plus a clamp at the target; no `powf` per sample. The step per sample is `S / fs`,
//! so the ramp takes the same time at every rate. Mute cannot be slewed in dB (its target is
//! −∞), so it is a short linear amplitude fade on top of the slewed gain.
//!
//! The coordinator ([`GainSlew`]) computes one [`GainRamp`] per tile; every channel worker
//! applies the same ramp, so all channels stay sample-aligned without per-channel state.

use audigma_dsp::DspConfiguration;

/// Largest gain change rate in dB per second. A 20 dB volume jump takes 0.2 s, a 3 dB preamp
/// change 30 ms; fast enough to feel immediate, slow enough not to zipper.
pub const GAIN_SLEW_DB_PER_SEC: f64 = 100.0;

/// Length of the mute / unmute amplitude fade.
pub const MUTE_FADE_SECS: f64 = 0.005;

/// Total gain at or below which the output is silent, like a mute
/// ([`DspConfiguration::compute_linear_gain`]).
const SILENCE_DB: f64 = -119.0;

/// Per-sample gain of one tile: a geometric ramp from `start` toward `target`, times a linear
/// fade from `fade_start` in steps of `fade_step`, clamped to `[0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainRamp {
    start: f64,
    ratio: f64,
    target: f64,
    fade_start: f64,
    fade_step: f64,
}

impl GainRamp {
    /// A constant linear gain (offline conversion, tests).
    pub const fn constant(gain: f64) -> Self {
        Self {
            start: gain,
            ratio: 1.0,
            target: gain,
            fade_start: 1.0,
            fade_step: 0.0,
        }
    }

    /// The gain of the first sample.
    #[inline]
    pub fn first(&self) -> f64 {
        self.gain_at(0)
    }

    /// The linear gain at baseband frame `index` within this tile's ramp, matching [`Self::apply`].
    #[inline]
    pub fn gain_at(&self, index: usize) -> f64 {
        if index == 0 || (self.ratio == 1.0 && self.fade_step == 0.0) {
            return self.start * self.fade_start;
        }
        let raw = self.start * self.ratio.powf(index as f64);
        let gain = if self.ratio > 1.0 {
            raw.min(self.target)
        } else if self.ratio < 1.0 {
            raw.max(self.target)
        } else {
            self.start
        };
        let fade = (self.fade_start + self.fade_step * index as f64).clamp(0.0, 1.0);
        gain * fade
    }

    /// Multiplies `samples` by the ramp.
    #[inline]
    pub fn apply(&self, samples: &mut [f64]) {
        if self.ratio == 1.0 && self.fade_step == 0.0 {
            let gain = self.start * self.fade_start;
            for s in samples {
                *s *= gain;
            }
            return;
        }
        let (mut gain, mut fade) = (self.start, self.fade_start);
        let rising = self.ratio > 1.0;
        for s in samples {
            *s *= gain * fade;
            gain *= self.ratio;
            gain = if rising {
                gain.min(self.target)
            } else {
                gain.max(self.target)
            };
            fade = (fade + self.fade_step).clamp(0.0, 1.0);
        }
    }
}

/// Coordinator state of the slewed gain across tiles.
#[derive(Debug, Clone, Default)]
pub struct GainSlew {
    /// Current gain in dB; `None` before the first tile, which starts at its target.
    gain_db: Option<f64>,
    fade: f64,
    target_db: f64,
    fade_target: f64,
}

impl GainSlew {
    pub fn new() -> Self {
        Self::default()
    }

    /// The ramp for the next `frames` samples at `rate_hz`, moving toward `target_db`
    /// (silent when `muted`), and advances the state past them.
    pub fn next(&mut self, target_db: f64, muted: bool, frames: usize, rate_hz: f64) -> GainRamp {
        let silent = muted || target_db <= SILENCE_DB;
        self.target_db = target_db.max(SILENCE_DB);
        self.fade_target = if silent { 0.0 } else { 1.0 };
        let Some(current_db) = self.gain_db else {
            self.gain_db = Some(self.target_db);
            self.fade = self.fade_target;
            return GainRamp {
                fade_start: self.fade,
                ..GainRamp::constant(DspConfiguration::db_to_linear(self.target_db))
            };
        };

        let step_db = GAIN_SLEW_DB_PER_SEC / rate_hz;
        let distance_db = self.target_db - current_db;
        let ratio = if distance_db == 0.0 {
            1.0
        } else {
            DspConfiguration::db_to_linear(step_db.copysign(distance_db))
        };
        let fade_distance = self.fade_target - self.fade;
        let fade_step = if fade_distance == 0.0 {
            0.0
        } else {
            fade_distance.signum() / (MUTE_FADE_SECS * rate_hz)
        };
        let ramp = GainRamp {
            start: DspConfiguration::db_to_linear(current_db),
            ratio,
            target: DspConfiguration::db_to_linear(self.target_db),
            fade_start: self.fade,
            fade_step,
        };

        let travel_db = (step_db * frames as f64).min(distance_db.abs());
        self.gain_db = Some(current_db + travel_db.copysign(distance_db));
        self.fade = (self.fade + fade_step * frames as f64).clamp(0.0, 1.0);
        ramp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    fn db(x: f64) -> f64 {
        20.0 * x.abs().log10()
    }

    /// Runs `tiles` tiles of `frames` ones through the slew and returns every sample.
    fn run(slew: &mut GainSlew, target_db: f64, muted: bool, tiles: usize) -> Vec<f64> {
        let mut out = Vec::new();
        for _ in 0..tiles {
            let mut tile = vec![1.0; 256];
            slew.next(target_db, muted, tile.len(), RATE)
                .apply(&mut tile);
            out.extend(tile);
        }
        out
    }

    /// Whether the next ramp (taken from a copy, so `slew` is untouched) is constant at the
    /// target gain and fade: no gain change is in progress.
    fn settled(slew: &GainSlew, target_db: f64, muted: bool, rate_hz: f64) -> bool {
        let silent = muted || target_db <= SILENCE_DB;
        let target = DspConfiguration::db_to_linear(target_db.max(SILENCE_DB));
        let ramp = slew.clone().next(target_db, muted, 1, rate_hz);
        ramp == GainRamp {
            start: target,
            ratio: 1.0,
            target,
            fade_start: if silent { 0.0 } else { 1.0 },
            fade_step: 0.0,
        }
    }

    #[test]
    fn constant_ramp_is_a_plain_multiply() {
        let mut s = [0.3, -0.7];
        GainRamp::constant(0.5).apply(&mut s);
        assert_eq!(s, [0.15, -0.35]);
    }

    #[test]
    fn first_tile_starts_at_its_target() {
        let mut slew = GainSlew::new();
        let out = run(&mut slew, -6.0, false, 1);
        assert!(out.iter().all(|&g| (db(g) + 6.0).abs() < 1e-9));
        assert!(settled(&slew, -6.0, false, RATE));
    }

    #[test]
    fn a_step_is_spread_at_the_slew_rate_and_continuous_across_tiles() {
        let mut slew = GainSlew::new();
        run(&mut slew, 0.0, false, 1);
        // -20 dB at 100 dB/s takes 0.2 s = 9600 samples = 37.5 tiles.
        let out = run(&mut slew, -20.0, false, 40);
        let max_step_db = GAIN_SLEW_DB_PER_SEC / RATE;
        for w in out.windows(2) {
            assert!((db(w[1]) - db(w[0])).abs() <= max_step_db * (1.0 + 1e-6));
        }
        let reached = out
            .iter()
            .position(|&g| (db(g) + 20.0).abs() < 1e-9)
            .unwrap();
        assert!((9599..=9601).contains(&reached), "{reached}");
        assert!(settled(&slew, -20.0, false, RATE));
    }

    #[test]
    fn the_ramp_takes_the_same_time_at_every_rate() {
        for rate in [44_100.0, 192_000.0] {
            let mut slew = GainSlew::new();
            slew.next(0.0, false, 1, rate);
            let frames = (0.03 * rate) as usize; // 3 dB at 100 dB/s
            slew.next(-3.0, false, frames - 1, rate);
            assert!(!settled(&slew, -3.0, false, rate), "{rate}");
            slew.next(-3.0, false, 1, rate);
            assert!(settled(&slew, -3.0, false, rate), "{rate}");
        }
    }

    #[test]
    fn mute_fades_out_and_back_in() {
        let mut slew = GainSlew::new();
        run(&mut slew, 0.0, false, 1);
        let fade_frames = (MUTE_FADE_SECS * RATE) as usize; // 240
        let out = run(&mut slew, 0.0, true, 2);
        assert!(out[0] > 0.99 && out[fade_frames / 2] > 0.4 && out[fade_frames / 2] < 0.6);
        assert!(out[fade_frames + 1..].iter().all(|&g| g.abs() < 1e-12));
        assert!(settled(&slew, 0.0, true, RATE));
        let back = run(&mut slew, 0.0, false, 2);
        assert_eq!(back[0], 0.0);
        assert!(
            back[fade_frames + 1..]
                .iter()
                .all(|&g| (g - 1.0).abs() < 1e-12)
        );
    }

    #[test]
    fn gain_at_matches_apply_across_clamped_ramps_and_fades() {
        // Rising ramp hitting target partway through
        let mut slew = GainSlew::new();
        slew.next(-10.0, false, 1, RATE);
        let ramp = slew.next(-9.5, false, 512, RATE);
        let mut applied = vec![1.0; 512];
        ramp.apply(&mut applied);
        for (i, &expected) in applied.iter().enumerate() {
            assert!(
                (ramp.gain_at(i) - expected).abs() < 1e-12,
                "rising mismatch at {i}: {} vs {expected}",
                ramp.gain_at(i)
            );
        }

        // Falling ramp hitting target partway through
        let mut slew = GainSlew::new();
        slew.next(0.0, false, 1, RATE);
        let ramp = slew.next(-0.5, false, 512, RATE);
        let mut applied = vec![1.0; 512];
        ramp.apply(&mut applied);
        for (i, &expected) in applied.iter().enumerate() {
            assert!(
                (ramp.gain_at(i) - expected).abs() < 1e-12,
                "falling mismatch at {i}: {} vs {expected}",
                ramp.gain_at(i)
            );
        }

        // Mute fade clamping to 0.0 partway through
        let mut slew = GainSlew::new();
        slew.next(0.0, false, 1, RATE);
        let ramp = slew.next(0.0, true, 512, RATE);
        let mut applied = vec![1.0; 512];
        ramp.apply(&mut applied);
        for (i, &expected) in applied.iter().enumerate() {
            assert!(
                (ramp.gain_at(i) - expected).abs() < 1e-12,
                "mute fade mismatch at {i}: {} vs {expected}",
                ramp.gain_at(i)
            );
        }

        // Constant ramps (including 0.0)
        for g in [0.0, 0.5, 1.0] {
            let ramp = GainRamp::constant(g);
            assert_eq!(ramp.first(), g);
            assert_eq!(ramp.gain_at(0), g);
            assert_eq!(ramp.gain_at(250), g);
        }
    }
}
