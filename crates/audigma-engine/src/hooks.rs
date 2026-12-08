//! External DSP hook traits and controls (`Design.md §3.4`).
//!
//! Embedders (such as a player) may inject custom DSP stages into [`crate::TileProcessor`] and
//! [`crate::OfflinePipeline`] at two tap points without forking the engine:
//! - **S1 ([`FrameHook`]):** calling thread, after crossfeed and before worker hand-off, at
//!   [`ChannelWorkerPool::input_baseband_rate`](crate::ChannelWorkerPool::input_baseband_rate).
//!   Receives all channels together and is the only site that may mix channels. Ahead of the
//!   lifecycle gain, [`GainRamp`], and the SRC.
//! - **S2 ([`ChannelHook`]):** per channel on the worker thread, inside `PreCascade` between the
//!   FIR convolution and the loudness stage, per subtile at
//!   [`ChannelWorkerPool::cascade_input_rate`](crate::ChannelWorkerPool::cascade_input_rate).
//!
//! # Contracts
//! - **Real-time safety:** [`HookFactory::frame_hook`] and [`HookFactory::channel_hook`] run on
//!   the calling thread during pool construction and every `reconfigure`; all buffers and state
//!   must be allocated and pre-touched there. `process` and `reset` run on the audio path and must
//!   never allocate, lock, or block.
//! - **Input paths only:** hooks run on `process_input_*` (including `*_interpolated` for two-pass
//!   peak analysis) and are skipped by output-only `process_tile_pcm` / `process_tile_dsd`.
//! - **Panics:** panics in `process` are not caught. A panic in S2 ends the worker thread
//!   (`EngineError::WorkerThread`); a panic in S1 unwinds on the caller's thread.
//! - **Reset scope:** S2 resets on both `reset()` and `reset_output()`. S1 resets only on
//!   `reset()`, so an idle resume preserves its state.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use audigma_dsp::rates::PcmRateHz;

use crate::gain_slew::GainRamp;
use crate::traits::EngineError;

/// Whether a hook stage is Linear Time-Invariant or nonlinear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linearity {
    /// Output scales linearly with input; single-pass peak measurement remains exact.
    Lti,
    /// Output does not scale linearly with input (e.g. saturation, waveshaping, dynamics);
    /// two-pass offline conversion runs an iterative verify loop (`Design.md §3.4`).
    NonLinear,
}

/// Borrowed per-dispatch parameter snapshots passed through [`crate::InputTileControls::hook`].
///
/// Both fields require `'static` (via `dyn Any + Send + Sync`) so no borrowed references can escape
/// the dispatch, and hooks read them back with `ctx.controls?.downcast_ref::<MyParams>()`. Smooth
/// parameter changes should be represented as per-dispatch ramp endpoints in the embedder's own
/// `'static` parameter struct, updated in place between tiles and borrowed here; hooks interpolate
/// across the dispatch using [`HookCtx::offset`] and [`HookCtx::total`].
#[derive(Clone, Copy, Default)]
pub struct HookControls<'a> {
    /// Controls forwarded to the S1 [`FrameHook`] on the calling thread.
    pub s1: Option<&'a (dyn Any + Send + Sync)>,
    /// Controls published to every S2 [`ChannelHook`] on the workers.
    pub s2: Option<&'a (dyn Any + Send + Sync)>,
}

impl fmt::Debug for HookControls<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookControls")
            .field("s1", &self.s1.is_some())
            .field("s2", &self.s2.is_some())
            .finish()
    }
}

impl<'a> HookControls<'a> {
    /// No hook controls at either site.
    pub const fn none() -> Self {
        Self { s1: None, s2: None }
    }
}

/// Owned hook controls for [`crate::OfflinePipeline::with_hooks`].
///
/// Held by the pipeline and lent as [`HookControls`] to every dispatch in Pass 1, any verify
/// passes, and Pass 2.
#[derive(Debug, Clone, Default)]
pub struct OfflineHookControls {
    /// Controls forwarded to the S1 [`FrameHook`].
    pub s1: Option<Arc<dyn Any + Send + Sync>>,
    /// Controls forwarded to every S2 [`ChannelHook`].
    pub s2: Option<Arc<dyn Any + Send + Sync>>,
}

impl OfflineHookControls {
    /// Borrows the owned controls for a single dispatch.
    pub fn as_controls(&self) -> HookControls<'_> {
        HookControls {
            s1: self.s1.as_deref(),
            s2: self.s2.as_deref(),
        }
    }
}

/// Per-call context passed to [`FrameHook::process`] and [`ChannelHook::process`].
#[derive(Clone, Copy)]
pub struct HookCtx<'a> {
    /// Sample rate at this hook's site (`input_baseband_rate` for S1, `cascade_input_rate` for S2).
    pub rate: PcmRateHz,
    /// First sample of this call within the current dispatch (`0` at S1; subtile offset at S2).
    pub offset: usize,
    /// Total samples in the current dispatch at this site (always `> 0`).
    pub total: usize,
    /// Software gain ramp of the current dispatch.
    ///
    /// At S1 this gain is about to be applied by the workers; at S2 it has already been applied.
    /// Note that at S2 this is the *current dispatch's* ramp — it is not delay-compensated through
    /// the SRC, linear-phase EQ, or convolution during a live slew.
    pub gain: GainRamp,
    /// Length of [`Self::gain`] in its own baseband frame domain.
    pub gain_frames: usize,
    /// Per-dispatch controls for this site from [`HookControls`].
    pub controls: Option<&'a (dyn Any + Send + Sync)>,
}

impl fmt::Debug for HookCtx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookCtx")
            .field("rate", &self.rate)
            .field("offset", &self.offset)
            .field("total", &self.total)
            .field("gain", &self.gain)
            .field("gain_frames", &self.gain_frames)
            .field("has_controls", &self.controls.is_some())
            .finish()
    }
}

impl HookCtx<'_> {
    /// Software linear gain corresponding to `sample_in_slice` (`0..slice.len()`), mapping the
    /// site's sample index into the dispatch's baseband [`GainRamp`] domain.
    #[inline]
    pub fn gain_at(&self, sample_in_slice: usize) -> f64 {
        let idx = (self.offset + sample_in_slice) * self.gain_frames / self.total;
        self.gain.gain_at(idx)
    }
}

/// Per-channel external DSP hook at site S2 (between FIR convolution and loudness, at
/// `cascade_input_rate`).
pub trait ChannelHook: Send {
    /// Processes `io` in place for one subtile (`io.len() > 0`). Must never allocate, lock, or block.
    fn process(&mut self, io: &mut [f64], ctx: &HookCtx<'_>);
    /// Clears internal filter/delay state. Called on `reset()` and `reset_output()`.
    fn reset(&mut self);
    /// Constant stage latency in samples at `cascade_input_rate` (must be finite and `>= 0.0`).
    /// All channel hooks in a pool must report the same latency.
    fn latency_samples(&self) -> f64;
    /// Upper bound on output peak relative to input peak in dB (`B`; must be finite).
    /// If `B > 0.0`, the engine multiplies the hook's output by `10^(-B/20)` so headroom holds.
    fn peak_gain_bound_db(&self) -> f64;
    /// Whether this stage is LTI or nonlinear.
    fn linearity(&self) -> Linearity;
}

/// Multi-channel external DSP hook at site S1 (calling thread, after crossfeed and before worker
/// hand-off, at `input_baseband_rate`).
pub trait FrameHook: Send {
    /// Processes `channels` in place (`channels[ch].len() > 0`). Must never allocate, lock, or block.
    fn process(&mut self, channels: &mut [&mut [f64]], ctx: &HookCtx<'_>);
    /// Clears internal filter/delay state. Called on `reset()` only (preserved across `reset_output()`).
    fn reset(&mut self);
    /// Constant stage latency in samples at `input_baseband_rate` (must be finite and `>= 0.0`).
    fn latency_samples(&self) -> f64;
    /// Upper bound on output peak relative to input peak in dB (`B`; must be finite).
    /// If `B > 0.0`, the engine multiplies the hook's output by `10^(-B/20)` so headroom holds.
    fn peak_gain_bound_db(&self) -> f64;
    /// Whether this stage is LTI or nonlinear.
    fn linearity(&self) -> Linearity;
}

/// Factory that builds external DSP hook instances off the real-time path during pool creation
/// and every `reconfigure`.
pub trait HookFactory: Send + Sync {
    /// Builds the pool-wide S1 [`FrameHook`] for `channels` at `rate` with at most `max_frames`
    /// per call. Returning `Ok(None)` leaves S1 inactive; returning `Err` aborts pool build or
    /// `reconfigure` with [`EngineError::InvalidTopology`].
    fn frame_hook(
        &self,
        _channels: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn FrameHook>>, String> {
        Ok(None)
    }

    /// Builds the S2 [`ChannelHook`] for `channel` at `rate` with at most `max_frames` per
    /// subtile. Returning `Ok(None)` leaves S2 inactive for that channel; returning `Err` aborts
    /// pool build or `reconfigure` with [`EngineError::InvalidTopology`].
    fn channel_hook(
        &self,
        _channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok(None)
    }
}

/// Validates a hook's reported latency and peak gain bound, returning `(latency, output_trim)`.
pub(crate) fn validate_hook_contract(
    site: &str,
    latency_samples: f64,
    peak_gain_bound_db: f64,
) -> Result<(f64, Option<f64>), EngineError> {
    if !latency_samples.is_finite() || latency_samples < 0.0 {
        return Err(EngineError::InvalidTopology {
            message: format!(
                "{site} reported invalid latency {latency_samples} (must be finite and >= 0)"
            ),
        });
    }
    if !peak_gain_bound_db.is_finite() {
        return Err(EngineError::InvalidTopology {
            message: format!("{site} reported non-finite peak_gain_bound_db {peak_gain_bound_db}"),
        });
    }
    let latency = if latency_samples == 0.0 {
        0.0 // Normalize -0.0 to +0.0.
    } else {
        latency_samples
    };
    let trim = (peak_gain_bound_db > 0.0).then(|| 10.0_f64.powf(-peak_gain_bound_db / 20.0));
    Ok((latency, trim))
}
