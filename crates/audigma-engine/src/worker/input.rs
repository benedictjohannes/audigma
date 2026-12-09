//! Worker-local input DSP: lifecycle gain, software gain and SRC. Each channel retains its own SRC
//! phase; the coordinator supplies shared frame controls. Input decimation is not here: it runs on
//! the caller's thread before the hand-off ([`crate::decimator::ChannelInputDecimator`]).

use crate::crossfeed_slew::CrossfeedControls;
use crate::gain_slew::GainRamp;
use crate::hooks::HookControls;
use crate::lifecycle::FrameGain;
use crate::loudness_slew::LoudnessControls;
use crate::traits::{DsdDecodeConfig, EngineError};
use audigma_dsp::CompiledEq;
use audigma_dsp::fir::PolyphaseResampler;
use audigma_dsp::rates::PcmRateHz;

/// Resampling after input decimation, before the output interpolation cascade.
#[derive(Debug, Clone, Copy)]
pub enum InputResampling {
    None,
    Rational {
        input_rate: PcmRateHz,
        output_rate: PcmRateHz,
    },
    Adaptive {
        input_rate: PcmRateHz,
        output_rate: PcmRateHz,
        max_correction_ppm: f64,
    },
}

/// Optional input stages run by the existing persistent channel workers.
#[derive(Debug, Clone, Copy)]
pub struct InputDspConfig {
    pub pcm_decimation_stages: usize,
    pub dsd: Option<DsdDecodeConfig>,
    pub resampling: InputResampling,
}

/// Immutable controls shared by every channel for one input block.
#[derive(Debug, Clone, Copy)]
pub struct InputTileControls<'a> {
    pub frame_gains: &'a [FrameGain],
    /// Software gain, applied after the lifecycle envelope.
    pub gain: GainRamp,
    pub drift_ppm: f64,
    /// The parametric EQ of this block, run at the cascade input rate ahead of the DC blocker.
    pub eq: EqControls<'a>,
    /// The loudness stage of this block (the volume-dependent bank and its preamp), run per channel
    /// after the EQ and before the DC blocker; `None` runs no stage, bit-identical to a pipeline
    /// without it. The same value for every channel.
    pub loudness: Option<LoudnessControls>,
    /// The crossfeed stage of this block, run on the caller's thread after decimation and before the
    /// dispatch (stereo pools only, at the pool's
    /// [`input_baseband_rate`](super::ChannelWorkerPool::input_baseband_rate)); `None` runs no stage,
    /// bit-identical to a pipeline without it. The workers never see it.
    pub crossfeed: Option<CrossfeedControls>,
    /// Per-dispatch parameter snapshots for external DSP hooks (S1 on the calling thread, S2 on the
    /// workers).
    pub hook: HookControls<'a>,
    /// The DSD safety margin `M` in dB (`gain.dsd_safety_margin_db`, `Design.md §4.4`) for this
    /// block. It sets the safety limiter's ceiling for a DSD target, `min(L, L - M + 0.01 dB)`
    /// ([`audigma_dsp::dsd_limiter_ceiling`]), so a live change takes effect with the next block.
    /// Ignored for PCM targets (the ceiling is full scale) and by a pool without a limiter
    /// ([`TileProcessorExtras::limiter`](super::TileProcessorExtras::limiter)).
    pub dsd_safety_margin_db: f64,
}

/// The parametric EQ of one dispatch. The chain runs per channel at the cascade input rate, after the
/// input stage and the software gain, before the DC blocker.
///
/// The workers borrow the chains only while the dispatch runs; the caller keeps ownership and decides
/// when a chain changes and when a fade starts.
///
/// **Crossfade.** With `fade: None` the dispatch runs `current` (no EQ for `None`). With a fade it
/// moves from `current` to `fade.incoming` over [`eq_fade_samples`](audigma_dsp::eq_fade_samples)
/// `F` EQ-site samples, linear in amplitude. Count the dispatch's EQ-site samples (the samples the
/// input stage hands the EQ, across all its subtiles) as `k = 0, 1, ...` and let
/// `p = k - fade.start`: for `p < 0` the output is the current chain's, for `0 <= p < F` it is
/// `(1 - w) * yc + w * yi` with `w = p / F`, and for `p >= F` it is the incoming chain's. `None` on
/// either side is a chain-less path, so a fade to or from no EQ is a crossfade with the dry signal.
///
/// **State banks.** Each channel keeps two banks of section states, each tagged with the
/// [`CompiledEq::id`] it belongs to. A chain referenced by the dispatch (`current` or `incoming`)
/// keeps its bank across dispatches; a chain not referenced loses it, so it starts from zero when it
/// next appears. A chain with no bank takes a free one, zeroed. The incoming chain processes
/// nothing before `p = 0`, so its states are zero exactly at its first sample and its ring-up
/// happens under the fade. The current chain processes nothing from `p = F` on.
///
/// **Caller contract.**
/// - `start` is relative to this dispatch's first EQ-site sample, in cascade-input-rate samples: it is
///   negative once the fade began in an earlier dispatch, so the caller advances it by the number of
///   samples each dispatch produced ([`InputStageDelay`] places it relative to an input frame).
/// - `start` may also lie at or beyond this dispatch's length (a fade scheduled ahead): the incoming
///   chain then gets its bank, zeroed, but processes nothing and the output is the current chain's.
/// - The incoming chain's id differs from the current one's (the same chain is a no-op the caller
///   skips; debug-asserted).
/// - The incoming chain must not change until the fade ends (`p >= F` for the whole dispatch). The
///   caller then promotes it (`current = incoming`, `fade = None`) and the bank follows the id.
/// - Every chain must be compiled for the pool's channel count, cascade input rate and EQ phase
///   ([`ChannelWorkerPool::eq_phase`](super::ChannelWorkerPool::eq_phase)); a mismatch is refused
///   before dispatch.
///
/// **Linear phase.** In a pool built for [`FilterPhase::Linear`](audigma_dsp::config::FilterPhase) the
/// chains are FIRs and the stage always delays by `D`
/// ([`ChannelWorkerPool::eq_stage_delay`](super::ChannelWorkerPool::eq_stage_delay)), with or without a
/// chain. The same `start` and `F` apply, but to the stage's *output* samples: output sample `k`
/// carries input `k - D`. The incoming chain has the full input history instead of zero states (no
/// ring-up), and no bank rule applies: only the ids of the two paths matter between dispatches. To
/// switch on a content boundary at EQ-site input sample `n`, use `start = n + D`.
#[derive(Debug, Clone, Copy, Default)]
pub struct EqControls<'a> {
    /// The chain this dispatch runs; `None` runs no EQ, bit-identical to a pipeline without the stage.
    pub current: Option<&'a CompiledEq>,
    /// A crossfade from `current` to another chain, if one is running.
    pub fade: Option<EqFade<'a>>,
}

/// A running EQ crossfade, see [`EqControls`].
#[derive(Debug, Clone, Copy)]
pub struct EqFade<'a> {
    /// The chain faded in; `None` fades to no EQ.
    pub incoming: Option<&'a CompiledEq>,
    /// First sample of the fade (weight 0), in cascade-input-rate samples relative to this dispatch's
    /// first EQ-site sample. Negative once the fade began in an earlier dispatch.
    pub start: i64,
}

impl<'a> EqControls<'a> {
    /// No EQ.
    pub const fn none() -> Self {
        Self {
            current: None,
            fade: None,
        }
    }

    /// Runs `chain` (or nothing for `None`) for the whole dispatch.
    pub const fn current(chain: Option<&'a CompiledEq>) -> Self {
        Self {
            current: chain,
            fade: None,
        }
    }

    /// Fades from `current` to `incoming` (either may be `None`, no EQ), starting at `start`.
    pub const fn fading(
        current: Option<&'a CompiledEq>,
        incoming: Option<&'a CompiledEq>,
        start: i64,
    ) -> Self {
        Self {
            current,
            fade: Some(EqFade { incoming, start }),
        }
    }
}

/// How far the input stage delays an input frame, in cascade-input-rate samples (the rate the EQ runs
/// at, [`PipelineTopology::intermediate_rate`](crate::PipelineTopology)).
///
/// Convention: input frame `n`, counted at the input stage's input rate `f_in` (DSD bits for raw DSD,
/// PCM frames otherwise) from the last full `reset`, reaches the EQ site at sample
/// `n * f_eq / f_in + delay`, counted from the first sample the input stage produced since that reset
/// (the sum of the `process_input_*` return values). The value is the group delay of the input-stage
/// filters: they are all symmetric FIRs, so it is also where an impulse's response peaks. It may be
/// fractional (a decimation stage centres its output between two input samples, a rational SRC places
/// its outputs between input samples). The cascade phase setting does not apply to the input stage
/// (decimation is always linear phase, the SRC prototype is symmetric), so it does not change the
/// delay.
///
/// Zero when there is no input stage. Under ASRC ([`InputResampling::Adaptive`]) the delay varies with
/// the accumulated drift correction and is out of scope: the value is then the delay at the nominal
/// ratio before any correction, not a placement guarantee.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputStageDelay {
    /// Delay of PCM input (`process_input_pcm*`): PCM decimation, then SRC.
    pub pcm: f64,
    /// Delay of raw DSD input (`process_input_dsd*`): DSD decimation, PCM decimation, then SRC;
    /// `None` when the stage does not decode DSD.
    pub dsd: Option<f64>,
}

impl InputStageDelay {
    /// No input stage.
    pub const ZERO: Self = Self {
        pcm: 0.0,
        dsd: None,
    };
}

#[derive(Debug, Clone, Copy)]
pub(super) struct InputBounds {
    pub pcm_frames: usize,
    pub dsd_bytes: usize,
    pub output_frames: usize,
    pub pcm_divider: usize,
    pub dsd_divider: usize,
}

fn invalid(message: &str) -> EngineError {
    EngineError::InvalidTopology {
        message: message.into(),
    }
}

fn divider(stages: usize) -> Result<usize, EngineError> {
    let shift =
        u32::try_from(stages).map_err(|_| invalid("input decimation stage count overflow"))?;
    1usize
        .checked_shl(shift)
        .ok_or_else(|| invalid("input decimation stage count overflow"))
}

impl InputDspConfig {
    pub(super) fn bounds(self, baseband_frames: usize) -> Result<InputBounds, EngineError> {
        let pcm_divider = divider(self.pcm_decimation_stages)?;
        let pcm_frames = baseband_frames
            .checked_mul(pcm_divider)
            .ok_or_else(|| invalid("PCM input tile capacity overflow"))?;
        let dsd_divider = self
            .dsd
            .map(|dsd| divider(dsd.decimation_stages))
            .transpose()?
            .unwrap_or(1);
        let dsd_bytes = if self.dsd.is_some() {
            let bits = pcm_frames
                .checked_mul(dsd_divider)
                .ok_or_else(|| invalid("DSD input tile capacity overflow"))?;
            if bits < 8 {
                return Err(invalid(
                    "input tile must hold at least one complete DSD byte",
                ));
            }
            bits / 8
        } else {
            0
        };

        let output_frames = match self.resampling {
            InputResampling::None => baseband_frames,
            InputResampling::Rational {
                input_rate,
                output_rate,
            } => Self::resampled_capacity(baseband_frames, input_rate, output_rate, 0.0)?,
            InputResampling::Adaptive {
                input_rate,
                output_rate,
                max_correction_ppm,
            } => {
                if !max_correction_ppm.is_finite()
                    || !(0.0..1_000_000.0).contains(&max_correction_ppm)
                {
                    return Err(invalid(
                        "ASRC correction limit must be finite and below 1000000 ppm",
                    ));
                }
                Self::resampled_capacity(
                    baseband_frames,
                    input_rate,
                    output_rate,
                    max_correction_ppm,
                )?
            }
        };

        Ok(InputBounds {
            pcm_frames,
            dsd_bytes,
            output_frames,
            pcm_divider,
            dsd_divider,
        })
    }

    fn resampled_capacity(
        frames: usize,
        input_rate: PcmRateHz,
        output_rate: PcmRateHz,
        max_ppm: f64,
    ) -> Result<usize, EngineError> {
        // Reserve the worst negative correction plus one phase-boundary frame.
        // The whole SRC result stays in one worker dispatch, including short tails
        // that previously required a second interpolation/modulation barrier.
        let capacity = (frames as f64 * output_rate.get() as f64
            / (input_rate.get() as f64 * (1.0 - max_ppm * 1e-6)))
            .ceil();
        if !capacity.is_finite() || capacity >= usize::MAX as f64 {
            return Err(invalid("resampled tile capacity overflow"));
        }
        (capacity as usize)
            .checked_add(1)
            .ok_or_else(|| invalid("resampled tile capacity overflow"))
    }

    pub(super) fn validate_controls(
        self,
        controls: InputTileControls<'_>,
    ) -> Result<(), EngineError> {
        if let InputResampling::Adaptive {
            max_correction_ppm, ..
        } = self.resampling
            && (!controls.drift_ppm.is_finite() || controls.drift_ppm.abs() > max_correction_ppm)
        {
            return Err(invalid("ASRC correction exceeds the prepared worker limit"));
        }
        Ok(())
    }
}

/// The worker-side input DSP of one channel: lifecycle gain, software gain and SRC over PCM the
/// caller already decimated to the baseband rate (`ChannelInputDecimator`).
pub(super) struct InputProcessor {
    resampler: Option<PolyphaseResampler>,
    resampled: Vec<f64>,
}

impl InputProcessor {
    pub(super) fn new(config: InputDspConfig, bounds: InputBounds) -> Result<Self, EngineError> {
        let resampler = match config.resampling {
            InputResampling::None => None,
            InputResampling::Rational {
                input_rate,
                output_rate,
            } => Some(PolyphaseResampler::new_rational(input_rate, output_rate)?),
            InputResampling::Adaptive {
                input_rate,
                output_rate,
                ..
            } => Some(PolyphaseResampler::new_asrc(input_rate, output_rate)),
        };
        let resampled_frames = if resampler.is_some() {
            bounds.output_frames
        } else {
            0
        };
        Ok(Self {
            resampler,
            resampled: vec![0.0; resampled_frames],
        })
    }

    pub(super) fn reset(&mut self) {
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.reset();
        }
    }

    /// [`InputStageDelay`] of the input stage: `decimation` is the caller-side decimation's
    /// delay in baseband samples (`(pcm, dsd)`, see
    /// [`ChannelInputDecimator::group_delay_baseband`]), and `s1_latency` is any S1 external hook's
    /// delay at the same baseband rate. The SRC's FIR centres its output `j` on input
    /// `(j * in / out) - group_delay`, so its delay adds to decimation + S1 in baseband samples
    /// (the SRC's input rate) and then scales by `out / in`.
    pub(super) fn delay(&self, decimation: (f64, Option<f64>), s1_latency: f64) -> InputStageDelay {
        // Built with no drift applied, so the ratio is the nominal one.
        let through_src = |baseband: f64| match &self.resampler {
            Some(src) => {
                (baseband + s1_latency + src.group_delay_input_samples() as f64)
                    / src.input_per_output_ratio()
            }
            None => baseband + s1_latency,
        };
        InputStageDelay {
            pcm: through_src(decimation.0),
            dsd: decimation.1.map(through_src),
        }
    }

    /// Applies the lifecycle envelope, the software gain and the SRC to `baseband` (decimated
    /// frames, in place) and returns the result, which is `baseband` itself without SRC.
    pub(super) fn finish<'a>(
        &'a mut self,
        baseband: &'a mut [f64],
        controls: InputTileControls<'_>,
    ) -> Result<&'a [f64], EngineError> {
        let frames = baseband.len();
        debug_assert_eq!(controls.frame_gains.len(), frames);
        for (sample, gain) in baseband.iter_mut().zip(controls.frame_gains) {
            // Lifecycle silence must discard nonfinite input before the software gain.
            *sample = gain.apply(*sample);
        }
        controls.gain.apply(baseband);
        if frames == 0 {
            return Ok(&baseband[..0]);
        }
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.set_drift_ppm(controls.drift_ppm);
            let (consumed, produced) = resampler.process(baseband, &mut self.resampled);
            if consumed != frames {
                return Err(invalid(
                    "channel worker's SRC output exceeded its prepared capacity",
                ));
            }
            Ok(&self.resampled[..produced])
        } else {
            Ok(baseband)
        }
    }
}
