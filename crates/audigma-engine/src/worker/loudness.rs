//! The loudness stage of one channel at the EQ site (`Design.md §3.4`): a bank of five peaking
//! sections whose coefficients move with the volume, and the preamp that keeps the boost from clipping
//! (the contract is `docs/processing/Loudness.md §7`).
//!
//! The coordinator hands every dispatch the bank at the dispatch's start and end and the preamp ramp
//! ([`LoudnessControls`], see [`crate::loudness_slew`] for how they are chosen). The stage:
//!
//! - **Smooths per sub-block, not per sample.** A section's update coefficients depend on its warped
//!   corner through a division, and the sections are evaluated five times per sample, so retuning every
//!   sample would cost more than the filters themselves. The sections are instead blended between the
//!   two banks once per sub-block, at the sub-block's midpoint, and held inside it. Each held step is
//!   a stable SVF ([`SvfSection::lerp`] rebuilds the update coefficients exactly), and the SVF's state
//!   variables carry over a coefficient change without a transient to speak of (the reason the
//!   realisation is an SVF, see `audigma_dsp::eq`).
//! - **The sub-block has a fixed duration, not a fixed length.** The staircase error against a
//!   per-sample blend is proportional to the block's duration (44.1 kHz, 5.8 ms tiles, 100 dB/s sweep,
//!   worst sample re the noise's rms: -49 dB for 32 samples, -62 dB for 8). [`subblock_samples`]
//!   therefore takes 8 samples at 44.1 kHz and the same duration (0.18 ms) at every rate: 8 at
//!   44.1/48 kHz, 16 at 88.2/96 kHz, 32 at 176.4/192 kHz, 64 at 352.8/384 kHz. The staircase error is
//!   then the same at every rate, and the expensive high-rate case does fewer blends per second than a
//!   fixed 8 samples would.
//! - **Blends by position in the dispatch.** The input stage (decimation, SRC) decides how many
//!   EQ-site samples a dispatch has, so the blend position of a sample is `(offset + i) / total` with
//!   `total` the dispatch's EQ-site length, which the caller reads off the slice the input stage handed it
//!   (the same count the EQ crossfade runs on). The preamp ramps geometrically from `preamp_start` to
//!   `preamp_end` over the same positions.
//! - **Is bit-identical when off.** Without controls the stage returns its input untouched and does not
//!   run; it forgets its states then, so a later start is from silence.

use audigma_dsp::SvfSection;
use audigma_dsp::SvfState;
use audigma_dsp::loudness::BANDS;
use audigma_dsp::rates::PcmRateHz;

use super::pretouch;
use crate::loudness_slew::LoudnessControls;

/// Samples per coefficient step at `rate_hz`: the duration of 8 samples at 44.1 kHz, at least 8 samples
/// (see the module documentation).
pub(super) fn subblock_samples(rate_hz: u32) -> usize {
    ((f64::from(rate_hz) * 8.0 / 44_100.0).round() as usize).max(8)
}

/// One channel's stage: the section states and a scratch for the subtile (the stage works in place, but
/// its input is the caller's or the EQ's).
pub(super) struct LoudnessStage {
    states: [SvfState; BANDS],
    /// The stage ran in the previous subtile, so its states are not zero.
    running: bool,
    /// Samples per coefficient step ([`subblock_samples`]).
    subblock: usize,
    scratch: Vec<f64>,
}

impl LoudnessStage {
    pub(super) fn new(subtile_frames: usize, rate: PcmRateHz) -> Self {
        let mut scratch = vec![0.0; subtile_frames];
        pretouch(&mut scratch);
        Self {
            states: [SvfState::ZERO; BANDS],
            running: false,
            subblock: subblock_samples(rate.get()),
            scratch,
        }
    }

    /// Runs the stage over `tile`, which starts `offset` EQ-site samples into a dispatch of `total`.
    /// Returns `tile` itself when `controls` is `None`.
    #[inline]
    pub(super) fn process<'a>(
        &'a mut self,
        tile: &'a [f64],
        controls: Option<&LoudnessControls>,
        offset: usize,
        total: usize,
    ) -> &'a [f64] {
        let Some(controls) = controls else {
            self.reset();
            return tile;
        };
        debug_assert!(
            offset + tile.len() <= total,
            "a subtile lies in its dispatch"
        );
        self.running = true;
        let out = &mut self.scratch[..tile.len()];
        out.copy_from_slice(tile);

        if controls.start == controls.end {
            for (section, state) in controls.start.iter().zip(&mut self.states) {
                section.process(state, out);
            }
        } else {
            let total = total as f64;
            let mut position = offset;
            for block in out.chunks_mut(self.subblock) {
                let t = ((position as f64 + 0.5 * block.len() as f64) / total).min(1.0);
                for ((a, b), state) in controls
                    .start
                    .iter()
                    .zip(&controls.end)
                    .zip(&mut self.states)
                {
                    SvfSection::lerp(a, b, t).process(state, block);
                }
                position += block.len();
            }
        }
        apply_preamp(out, controls, offset, total);
        out
    }

    /// Forgets the states (the stage dropped out, or the channel was reset).
    pub(super) fn reset(&mut self) {
        if self.running {
            self.states = [SvfState::ZERO; BANDS];
            self.running = false;
        }
    }
}

/// Multiplies `out`, which starts `offset` samples into a dispatch of `total`, by the geometric ramp
/// `preamp_start * (preamp_end / preamp_start)^(p / total)` at position `p`.
#[inline]
fn apply_preamp(out: &mut [f64], controls: &LoudnessControls, offset: usize, total: usize) {
    let (start, end) = (controls.preamp_start, controls.preamp_end);
    if start == end {
        if start != 1.0 {
            for x in out {
                *x *= start;
            }
        }
        return;
    }
    let ratio_per_dispatch = end / start;
    // One `powf` for the subtile's first gain, one for the per-sample ratio; the per-sample product
    // then drifts by about `1e-16 * len` relative, far below anything audible, and the next subtile
    // starts from the exact value again.
    let first = start * ratio_per_dispatch.powf(offset as f64 / total as f64);
    let ratio = ratio_per_dispatch.powf(1.0 / total as f64);
    let mut gain = first;
    for x in out {
        *x *= gain;
        gain *= ratio;
    }
}
