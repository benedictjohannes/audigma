//! Loop-side control of the loudness stage: the slewed parameters, the solve, and the per-tile
//! [`LoudnessControls`] the workers run (the EQ site of `Design.md §3.4`; the smoothing contract is
//! `docs/processing/Loudness.md §7`; the curve and bank are [`audigma_dsp::loudness`]).
//!
//! The coordinator owns one [`LoudnessSlew`] and calls [`next`](LoudnessSlew::next) once per tile,
//! beside [`GainSlew`](crate::gain_slew::GainSlew). It moves four quantities toward their targets and
//! solves the bank once per tile for all channels, only while something moves; every worker applies the
//! same controls, so the channels stay sample-aligned and no per-channel state exists here.
//!
//! # Slews
//!
//! One mechanism in every volume mode. The level offset $\ell$ and the cap move at
//! [`GAIN_SLEW_DB_PER_SEC`], the same rate the software gain moves at; the strength moves at
//! `GAIN_SLEW_DB_PER_SEC / MAX_BOOST_DB` per second, i.e. the rate at which a full-strength boost of at
//! most [`MAX_BOOST_DB`] dB would change by [`GAIN_SLEW_DB_PER_SEC`] (0 to 1 in 0.3 s). Stepping follows
//! [`GainSlew`](crate::gain_slew::GainSlew): the step per tile is `rate * frames / baseband_rate`, the first
//! call starts at its targets, a slew never overshoots. Switching the stage on or off is a strength glide
//! from or to 0; a change of the reference level is a step in the target $\ell$. Nothing crossfades: a
//! moving bank is followed by the warm solver ([`LoudnessSolver::update`], two iterations per tile) and
//! the workers blend the sections inside the dispatch ([`LoudnessControls`]).
//!
//! The targets are clamped to where the curve is constant, $\ell \in [$[`LEVEL_FLOOR_DB`]$, 0]$ and
//! cap $\in [0,$ [`MAX_BOOST_DB`]$]$: a volume far below the floor changes nothing, so the glide does not
//! spend time travelling there. Non-finite targets count as 0 (no compensation).
//!
//! # The preamp leads
//!
//! The boost must never raise the signal above where the digital volume already lowers it
//! ([`preamp_db`]). The bank and the preamp are not applied at the same time:
//!
//! - The slew state of call $j$ is the state at the end of tile $j$: bank $B_j$, realised boost
//!   $P_j$ ([`peak_boost_db`]) and digital volume $v_j$ (the controller's own model of it, slewed like
//!   the software gain, so that it moves in lock-step with $\ell$ in software volume mode).
//! - The boost lags by one tile: tile $j$ runs the bank blended from $B_{j-2}$ to $B_{j-1}$.
//! - The headroom tile $j$ needs is $n_j = -$[`preamp_db`]`(max(P_{j-2}, P_{j-1}), min(max(v_{j-1}, v_j), 0))$,
//!   the boost its bank can reach against the largest volume in its signal (the volume ramp is monotone
//!   inside a tile).
//! - The preamp of tile $j$ ramps (geometrically in amplitude, so linearly in dB) from the attenuation
//!   that ended tile $j-1$ to $a_j = -\max(n_{j+1}^\text{pred}, n_j, n_{j-1}, \dots, n_{j-H+1})$, with
//!   $n_{j+1}^\text{pred}$ the next tile's need if the volume target holds (the bank part of it is exact:
//!   $P_j$ is already known because the boost lags) and $H$ tiles covering [`PREAMP_HOLD_SECS`].
//!
//! Both ends of the ramp, $a_{j-1}$ and $a_j$, are at least $n_j$ (the first because
//! $n_j^\text{pred} = n_j$ when the target held), so every sample between them is: a ramp linear in dB
//! between two values each at least $x$ dB is at least $x$ dB throughout. The attenuation therefore
//! *leads* a rising need by a full tile (it already holds $n_{j+1}$, which the bank applies from tile
//! $j+1$) and *lags* a falling one by the hold. The lead covers the blend's overshoot between two designs.
//! The hold is not about the coefficients but about the bank's memory: the section states keep the
//! signal of the past, so the output of a section whose gain just fell still carries the older, larger
//! boost, and a volume that fell leaves the louder part of the signal inside the low sections for their
//! group delay (about 4 to 6 ms at the lowest bank frequencies, measured with a 22 Hz tone under a
//! falling software volume: an overshoot of 0.3 dB at 100 dB/s with a one-tile release lag of 5.8 ms). The
//! hold of [`PREAMP_HOLD_SECS`] covers that with a margin of three; its price is that a release comes that
//! late. The tests `preamp_leads_the_boost` and `preamp_leads_the_boost_in_software_volume_mode` in
//! `tests/loudness_stage.rs` check the consequence on 0 dBFS signals.
//!
//! The volume is the controller's own model: it slews [`LoudnessTarget::digital_volume_db`] at the gain
//! slew rate from the same start as the real ramp. The real software gain moves the *sum* of the volume
//! and every other gain term at that rate, so when another term moves against the volume in the same
//! tile the real volume can lag the model. A volume that rises more slowly than modelled only attenuates
//! more than needed, but one that falls more slowly (it stays larger than the model) can exceed the
//! preamp by at most that lag, and only inside a tile where another gain term moves. The volume's
//! next-tile value is predicted for the lead, assuming the target holds: a target that reverses in the
//! very tile the volume clamps at its old target leaves the preamp short of the real volume by less than
//! a quarter of one tile's slew (0.25 dB at 10 ms).
//!
//! # Idle
//!
//! When the newest slots hold no boost (all gains exactly zero) and the preamp has released (0 dB at both ends) the call returns `None`: the
//! workers run no stage at all and keep nothing, so a pipeline with the stage off is bit-identical to one
//! without it.

use audigma_dsp::DspConfiguration;
use audigma_dsp::SvfSection;
use audigma_dsp::loudness::{
    BANDS, Gains, LEVEL_FLOOR_DB, LoudnessParams, LoudnessSolver, MAX_BOOST_DB, peak_boost_db,
    preamp_db, sections,
};
use audigma_dsp::rates::PcmRateHz;

use crate::gain_slew::GAIN_SLEW_DB_PER_SEC;

/// Below this the digital volume is silence ([`crate::gain_slew`]); the model clamps there.
const VOLUME_FLOOR_DB: f64 = -119.0;

/// How long the preamp keeps the attenuation a tile needed, after that tile (the release hold, see the
/// module documentation).
const PREAMP_HOLD_SECS: f64 = 0.020;
/// Ring length of the hold: tiles of the shortest duration the hold must cover (256 frames at
/// 768 kHz is 0.33 ms, 60 tiles).
const HOLD_TILES_MAX: usize = 64;

/// The bank of five peaking sections at the EQ-site rate.
pub type LoudnessBank = [SvfSection; BANDS];

/// What the coordinator asks of the loudness stage for the next tile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessTarget {
    /// The stage is on. Off glides the strength to 0, then the stage drops out.
    pub enabled: bool,
    /// Listening level relative to the reference, dB ($\ell$): the user volume minus the reference
    /// volume, in every volume mode. At or above 0 there is no compensation.
    pub level_db: f64,
    /// Strength, 0..=1 ([`LoudnessParams::strength`]).
    pub strength: f64,
    /// Cap on the target boost per frequency, dB ([`LoudnessParams::cap_db`]).
    pub cap_db: f64,
    /// The volume applied digitally ahead of the stage, dB ($v_d$): the software volume, 0 when the
    /// volume is applied in hardware or not at all.
    pub digital_volume_db: f64,
}

/// The loudness compensation the daemon asks for
/// ([`DaemonControlHandle::set_loudness`](crate::DaemonControlHandle::set_loudness)) and the offline
/// pipeline runs: what the streaming loop reads every tile and slews toward.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessSettings {
    /// The stage is on. Off glides the strength to 0 and the stage then drops out.
    pub enabled: bool,
    /// The volume that counts as the reference listening level; the level offset the stage gets is
    /// the user volume minus this, in dB, in every volume mode. A percent resolves on the same
    /// volume curve as the current volume (the loop's `min_db`; offline, the software curve).
    pub reference: audigma_dsp::VolumeLevel,
    /// Strength, 0..=1.
    pub strength: f64,
    /// Cap on the target boost per frequency, dB.
    pub cap_db: f64,
}

impl Default for LoudnessSettings {
    /// Off, reference 70 %, full strength, the curve's default cap.
    fn default() -> Self {
        Self {
            enabled: false,
            reference: audigma_dsp::VolumeLevel::Percent(70.0),
            strength: 1.0,
            cap_db: audigma_dsp::loudness::MAX_BOOST_DB,
        }
    }
}

/// What every worker runs for one dispatch: the bank at the dispatch's start and end and the preamp ramp.
///
/// Positions are in EQ-site samples of the dispatch, `0..total` with `total` the dispatch's EQ-site
/// length, which only the workers know (the input stage decides it). The workers blend the sections
/// from `start` to `end` and ramp the preamp from `preamp_start` to `preamp_end` over those `total`
/// samples (see `worker::loudness`). `start == end` and `preamp_start == preamp_end` is a static stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessControls {
    /// The bank at the dispatch's first sample.
    pub start: LoudnessBank,
    /// The bank at the end of the dispatch (the next dispatch's `start`).
    pub end: LoudnessBank,
    /// Linear preamp gain (at most 1) at the dispatch's first sample.
    pub preamp_start: f64,
    /// Linear preamp gain at the end of the dispatch (the next dispatch's `preamp_start`).
    pub preamp_end: f64,
}

impl LoudnessControls {
    /// A static stage: `bank` for the whole dispatch, scaled by the linear gain `preamp` (tests,
    /// offline).
    pub const fn constant(bank: LoudnessBank, preamp: f64) -> Self {
        Self {
            start: bank,
            end: bank,
            preamp_start: preamp,
            preamp_end: preamp,
        }
    }
}

/// The slewed state at the end of one tile.
#[derive(Debug, Clone, Copy)]
struct Slot {
    bank: LoudnessBank,
    /// Realised boost of `bank`, dB.
    peak_db: f64,
    /// The digital volume model, dB.
    volume_db: f64,
    /// All section gains are exactly zero.
    idle: bool,
}

/// The values the slews move.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Moving {
    level_db: f64,
    strength: f64,
    cap_db: f64,
    volume_db: f64,
}

/// Coordinator state of the loudness stage across tiles.
#[derive(Debug, Clone)]
pub struct LoudnessSlew {
    rate: PcmRateHz,
    solver: LoudnessSolver,
    /// The bank of zero gains at `rate`, the idle slot's bank and the blend end the stage drops out at.
    idle_bank: LoudnessBank,
    /// Current slewed values; `None` before the first call, which starts at its targets.
    now: Option<Moving>,
    /// The slots of the two previous tiles, oldest first.
    history: [Slot; 2],
    /// The headroom the last [`HOLD_TILES_MAX`] tiles needed, dB at least 0, as a ring written at `head`.
    needs: [f64; HOLD_TILES_MAX],
    head: usize,
    /// The attenuation (dB) the previous call's preamp ramp ended at: the next ramp starts there.
    attenuation_db: f64,
    /// The newest slot's boost and the preamp attenuation of the last call, for telemetry.
    last_peak_db: f64,
    last_preamp_db: f64,
}

impl LoudnessSlew {
    /// A controller designing its banks at `rate`, the cascade input rate (the rate the workers' stage
    /// runs at).
    ///
    /// # Panics
    /// If `rate` is below [`audigma_dsp::EQ_MIN_RATE_HZ`] (the section design needs it; the EQ
    /// compile rejects such a rate too).
    pub fn new(rate: PcmRateHz) -> Self {
        let idle_bank = sections(&[0.0; BANDS], rate);
        let idle = Slot {
            bank: idle_bank,
            peak_db: 0.0,
            volume_db: 0.0,
            idle: true,
        };
        Self {
            rate,
            solver: LoudnessSolver::new(),
            idle_bank,
            now: None,
            history: [idle; 2],
            needs: [0.0; HOLD_TILES_MAX],
            head: 0,
            attenuation_db: 0.0,
            last_peak_db: 0.0,
            last_preamp_db: 0.0,
        }
    }

    /// Forgets all state: the next call starts at its targets (a new stream).
    pub fn reset(&mut self) {
        *self = Self::new(self.rate);
    }

    /// The slewed level offset $\ell$ in dB at the end of the last tile; `None` before the first call.
    pub fn level_db(&self) -> Option<f64> {
        self.now.map(|now| now.level_db)
    }

    /// The realised peak boost, dB, of the bank at the end of the last tile (0 when idle).
    pub fn peak_boost_db(&self) -> f64 {
        self.last_peak_db
    }

    /// The preamp attenuation (dB, at most 0) the last call's ramp ends at.
    pub fn preamp_db(&self) -> f64 {
        self.last_preamp_db
    }

    /// The controls for the next `frames` baseband frames at `rate_hz` (the rate the gain slew steps
    /// at), moving toward `target`; `None` when the stage does nothing (idle for three tiles). Advances
    /// the state past the tile. Solves only while the level, strength or cap moves. No allocation.
    pub fn next(
        &mut self,
        target: &LoudnessTarget,
        frames: usize,
        rate_hz: f64,
    ) -> Option<LoudnessControls> {
        let goal = Moving {
            level_db: finite_or_zero(target.level_db).clamp(LEVEL_FLOOR_DB, 0.0),
            strength: if target.enabled {
                finite_or_zero(target.strength).clamp(0.0, 1.0)
            } else {
                0.0
            },
            cap_db: if target.cap_db.is_nan() {
                0.0
            } else {
                target.cap_db.clamp(0.0, MAX_BOOST_DB)
            },
            volume_db: finite_or_zero(target.digital_volume_db).max(VOLUME_FLOOR_DB),
        };

        let previous = self.now;
        let now = match previous {
            None => goal,
            Some(now) => {
                let step_db = GAIN_SLEW_DB_PER_SEC / rate_hz * frames as f64;
                Moving {
                    level_db: approach(now.level_db, goal.level_db, step_db),
                    strength: approach(now.strength, goal.strength, step_db / MAX_BOOST_DB),
                    cap_db: approach(now.cap_db, goal.cap_db, step_db),
                    volume_db: approach(now.volume_db, goal.volume_db, step_db),
                }
            }
        };
        self.now = Some(now);

        let newest = match previous {
            None => {
                let slot = self.solve(&now, false);
                self.history = [slot; 2];
                slot
            }
            Some(before)
                if (before.level_db, before.strength, before.cap_db)
                    != (now.level_db, now.strength, now.cap_db) =>
            {
                self.solve(&now, true)
            }
            Some(_) => Slot {
                volume_db: now.volume_db,
                ..self.history[1]
            },
        };

        let [older, old] = self.history;
        self.history = [old, newest];
        self.last_peak_db = newest.peak_db;

        // Headroom (dB, at least 0) the tile being emitted needs: the bank blends from `older` to `old`,
        // and the volume in the signal lies between the previous tile's end and this one's.
        // `min(v, 0)`: a digital volume above unity is the user's own gain; the preamp must not counteract
        // it, only the boost beyond what an attenuating volume absorbs ([`preamp_db`] with `v_d <= 0`).
        let need = |peak_db: f64, volume_db: f64| -preamp_db(peak_db, volume_db.min(0.0));
        let needed_now = need(
            older.peak_db.max(old.peak_db),
            old.volume_db.max(newest.volume_db),
        );
        // The tile after it, if the volume target holds: the bank then blends from `old` to `newest`.
        let step_db = GAIN_SLEW_DB_PER_SEC / rate_hz * frames as f64;
        let volume_next = approach(now.volume_db, goal.volume_db, step_db);
        let needed_next = need(
            old.peak_db.max(newest.peak_db),
            newest.volume_db.max(volume_next),
        );

        self.head = (self.head + 1) % HOLD_TILES_MAX;
        self.needs[self.head] = needed_now;
        let tile_secs = frames as f64 / rate_hz;
        let hold = if tile_secs > 0.0 {
            ((PREAMP_HOLD_SECS / tile_secs).ceil() as usize).clamp(1, HOLD_TILES_MAX)
        } else {
            1
        };
        let held = (0..hold)
            .map(|back| self.needs[(self.head + HOLD_TILES_MAX - back) % HOLD_TILES_MAX])
            .fold(needed_next, f64::max);
        let attenuation = -held;
        let start_attenuation = if previous.is_some() {
            self.attenuation_db
        } else {
            attenuation
        };
        self.attenuation_db = attenuation;
        self.last_preamp_db = attenuation;

        if older.idle && old.idle && newest.idle && attenuation == 0.0 && start_attenuation == 0.0 {
            return None;
        }
        Some(LoudnessControls {
            start: older.bank,
            end: old.bank,
            preamp_start: DspConfiguration::db_to_linear(start_attenuation),
            preamp_end: DspConfiguration::db_to_linear(attenuation),
        })
    }

    /// The slot for slewed values `now`: warm update when `warm`, cold otherwise.
    fn solve(&mut self, now: &Moving, warm: bool) -> Slot {
        let params = LoudnessParams {
            level_db: now.level_db,
            strength: now.strength,
            cap_db: now.cap_db,
        };
        let gains: &Gains = if warm {
            self.solver.update(&params)
        } else {
            self.solver.solve_cold(&params)
        };
        if gains.iter().all(|&g| g == 0.0) {
            return Slot {
                bank: self.idle_bank,
                peak_db: 0.0,
                volume_db: now.volume_db,
                idle: true,
            };
        }
        Slot {
            bank: sections(gains, self.rate),
            peak_db: peak_boost_db(gains),
            volume_db: now.volume_db,
            idle: false,
        }
    }
}

fn finite_or_zero(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

/// `value` moved toward `goal` by at most `step`, never past it.
fn approach(value: f64, goal: f64, step: f64) -> f64 {
    let distance = goal - value;
    if distance.abs() <= step {
        goal
    } else {
        value + step.copysign(distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: PcmRateHz = PcmRateHz::PCM_44100;
    const BASEBAND: f64 = 44_100.0;
    const TILE: usize = 441;

    fn target(level_db: f64) -> LoudnessTarget {
        LoudnessTarget {
            enabled: true,
            level_db,
            strength: 1.0,
            cap_db: MAX_BOOST_DB,
            digital_volume_db: 0.0,
        }
    }

    #[test]
    fn first_call_starts_at_the_target_and_settles_static() {
        let mut slew = LoudnessSlew::new(RATE);
        let c = slew.next(&target(-30.0), TILE, BASEBAND).unwrap();
        assert_eq!(c.start, c.end);
        assert_eq!(c.preamp_start, c.preamp_end);
        assert!(slew.peak_boost_db() > 5.0);
        assert_eq!(slew.level_db(), Some(-30.0));
        // Hardware volume (v_d = 0): the preamp takes the whole boost.
        let preamp = 20.0 * c.preamp_end.log10();
        assert!((preamp + slew.peak_boost_db()).abs() < 1e-9);
    }

    #[test]
    fn level_moves_at_the_gain_slew_rate() {
        let mut slew = LoudnessSlew::new(RATE);
        slew.next(&target(-10.0), TILE, BASEBAND);
        // 0.01 s per tile: 1 dB per tile.
        slew.next(&target(-40.0), TILE, BASEBAND);
        assert!((slew.level_db().unwrap() + 11.0).abs() < 1e-9);
        for _ in 0..40 {
            slew.next(&target(-40.0), TILE, BASEBAND);
        }
        assert_eq!(slew.level_db(), Some(-40.0));
    }

    #[test]
    fn controls_are_continuous_and_the_preamp_leads() {
        let mut slew = LoudnessSlew::new(RATE);
        let mut previous: Option<LoudnessControls> = None;
        let mut worst_lead = f64::INFINITY;
        // The level goes down 45 dB and back up; the boost rises and falls, the preamp around it.
        for tile in 0..120 {
            let goal = if tile < 60 { -45.0 } else { 0.0 };
            let Some(c) = slew.next(&target(goal), TILE, BASEBAND) else {
                continue;
            };
            if let Some(p) = previous {
                assert_eq!(p.end, c.start);
                assert_eq!(p.preamp_end, c.preamp_start);
            }
            // Hardware volume: the attenuation at both ends of the ramp is at least the newest boost
            // less one tile's change, and at the end of the ramp it covers the newest boost.
            let end_db = -20.0 * c.preamp_end.log10();
            worst_lead = worst_lead.min(end_db - slew.peak_boost_db());
            previous = Some(c);
        }
        assert!(worst_lead >= -1e-9, "{worst_lead}");
    }

    #[test]
    fn switching_off_glides_the_strength_and_then_drops_out() {
        let mut slew = LoudnessSlew::new(RATE);
        slew.next(&target(-40.0), TILE, BASEBAND);
        let off = LoudnessTarget {
            enabled: false,
            ..target(-40.0)
        };
        let mut tiles = 0;
        let mut first_gain = None;
        while let Some(c) = slew.next(&off, TILE, BASEBAND) {
            first_gain.get_or_insert(slew.peak_boost_db());
            tiles += 1;
            assert!(tiles < 100);
            let _ = c;
        }
        // Strength 1 -> 0 at 1 / 30 per 0.01 s step: ~0.3 s, plus the lag of the pipeline.
        assert!((29..=34).contains(&tiles), "{tiles} tiles");
        assert!(first_gain.unwrap() < 30.0);
        assert_eq!(slew.peak_boost_db(), 0.0);
        assert_eq!(slew.preamp_db(), 0.0);
        // And stays dropped out without solving.
        assert!(slew.next(&off, TILE, BASEBAND).is_none());
    }

    #[test]
    fn no_compensation_at_or_above_the_reference() {
        let mut slew = LoudnessSlew::new(RATE);
        assert!(slew.next(&target(0.0), TILE, BASEBAND).is_none());
        assert!(slew.next(&target(12.0), TILE, BASEBAND).is_none());
        let nan = LoudnessTarget {
            level_db: f64::NAN,
            ..target(0.0)
        };
        assert!(slew.next(&nan, TILE, BASEBAND).is_none());
    }
}
