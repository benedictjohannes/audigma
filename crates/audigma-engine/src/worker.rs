//! Persistent real-time multi-channel worker pool (`Design.md §3.4`).
//!
//! Provides:
//! - Persistent worker threads created once per daemon; channel `c` runs on worker `c % workers`.
//! - Lock-free synchronization barrier using cache-line aligned atomic flags; blocking waits go
//!   through the platform-supplied [`Waiter`].
//! - Per-thread placement and real-time priority applied through a caller-supplied hook (the
//!   engine makes no scheduling syscalls), and thread-local hardware FTZ/DAZ denormal guards.
//! - Zero heap allocation and zero lock contention during steady-state processing.
//! - Isolated per-channel FIR cascade and CRFB modulator states.
//! - Bounded internal DSD subtiles without additional worker synchronization.
//! - Two DSD channels of one worker advance in step, their modulators in one vector kernel
//!   (`dsd_tile`), with the same output as one worker per channel.
//! - Optional input decimation on the caller's thread, then worker-local gain and SRC in the same
//!   dispatch.

mod dsd_tile;
mod input;
mod loudness;
mod waiter;

pub use input::{
    EqControls, EqFade, InputDspConfig, InputResampling, InputStageDelay, InputTileControls,
};
pub use waiter::{WaitFn, Waiter, WakeFn};

use crate::convolution::ConvolutionBank;
use crate::cpu::ThreadPlacement;
use crate::decimator::ChannelInputDecimator;
use crate::gain_slew::GainRamp;
use crate::hooks::{
    ChannelHook, FrameHook, HookControls, HookCtx, HookFactory, Linearity, validate_hook_contract,
};
use crate::latency::{PipelineLatency, StageDelay};
use crate::lifecycle::FrameGain;
use crate::loudness_slew::LoudnessControls;
use crate::timing::PoolTimings;
use crate::traits::EngineError;
use audigma_dsp::config::{
    AppliedApodization, DitherType, FilterPhase, ModulatorNtf, OverloadPolicy,
};
use audigma_dsp::convolution::{
    ConvolutionFilter, Convolver, ConvolverState, Crossfade, FadePath, Incoming,
};
use audigma_dsp::crossfeed::CrossfeedState;
use audigma_dsp::fir::{FirError, HalfBandCascade};
use audigma_dsp::ftz::ScopedFtzDaz;
use audigma_dsp::limiter::{
    Limiter, LimiterConfig, LimiterStats, LinkHistory, PCM_LIMITER_CEILING, dsd_limiter_ceiling,
};
use audigma_dsp::modulator::{Modulator, max_stable_input_dbfs};
use audigma_dsp::rates::{DsdBitRateHz, PcmRateHz};
use audigma_dsp::{CompiledEq, DcBlocker, EQ_MAX_SECTIONS_PER_CHANNEL, SvfState};
use dsd_tile::DsdTile;
use input::{InputBounds, InputProcessor};
use loudness::LoudnessStage;
use std::any::Any;
use std::cell::UnsafeCell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

const CMD_IDLE: u32 = 0;
const CMD_PCM: u32 = 1;
const CMD_DSD: u32 = 2;
const CMD_RESET: u32 = 3;
const CMD_STOP: u32 = 4;
const CMD_INPUT_PCM: u32 = 5;
const CMD_INPUT_DSD: u32 = 6;
const CMD_RESET_OUTPUT: u32 = 7;
const CMD_RECONFIGURE: u32 = 8;
/// Input PCM through the input stage and interpolation cascade only (no modulator):
/// two-pass peak analysis measures the cascade output before modulation.
const CMD_INPUT_PCM_INTERP: u32 = 9;
/// Raw DSD counterpart of [`CMD_INPUT_PCM_INTERP`].
const CMD_INPUT_DSD_INTERP: u32 = 10;

// At DSD512 this is 32 baseband frames; at DSD256 it is 64. Keep the
// externally scheduled tile intact and interpolate/modulate each slice while
// it is still hot, rather than rereading the whole high-rate PCM tile later.
const DSD_SUBTILE_SAMPLES: usize = 16_384;

/// One bank of section states and the chain it belongs to.
struct EqBank {
    states: Box<[SvfState]>,
    /// [`CompiledEq::id`] of the chain the states belong to; `None` when free.
    id: Option<u64>,
}

/// The minimum-phase parametric EQ of one channel, at the cascade input rate (the chain's running rate).
///
/// The compiled chains are the caller's ([`EqControls`]); the stage owns only what changes while it
/// runs: two banks of [`SvfState`]s ([`EQ_MAX_SECTIONS_PER_CHANNEL`] sections each, so a chain and
/// its fade partner each have one) and two subtile scratches. All of it is sized when the channel
/// state is built, whether or not a chain is set then, because a chain can appear later without a
/// rebuild. Processing never allocates, locks or frees.
///
/// Bank rule, at every [`process`](Self::process) call: a bank whose chain is neither the current
/// nor the incoming one is freed (a chain that leaves and returns starts from zero); a chain uses the
/// bank tagged with its id, or takes a free bank, zeroed. At most two chains are referenced, so one
/// is always free. A promotion (`current = incoming`, no fade) needs nothing: the bank follows the id.
struct IirEqStage {
    /// This channel's index into the chain ([`CompiledEq::process`]).
    channel: usize,
    banks: [EqBank; 2],
    /// Crossfade length in samples at this rate.
    fade_samples: usize,
    /// The current chain's output (also the mixed output) and the incoming chain's, per subtile.
    scratch: Vec<f64>,
    incoming: Vec<f64>,
}

impl IirEqStage {
    fn new(channel: usize, rate: PcmRateHz, subtile_frames: usize) -> Self {
        let bank = || EqBank {
            states: vec![SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL].into_boxed_slice(),
            id: None,
        };
        let mut scratch = vec![0.0; subtile_frames];
        pretouch(&mut scratch);
        let mut incoming = vec![0.0; subtile_frames];
        pretouch(&mut incoming);
        Self {
            channel,
            banks: [bank(), bank()],
            fade_samples: audigma_dsp::eq_fade_samples(rate),
            scratch,
            incoming,
        }
    }

    /// The bank of chain `id`: its tagged one, or a free one, zeroed and tagged.
    fn bank_of(&mut self, id: u64) -> usize {
        if let Some(index) = self.banks.iter().position(|bank| bank.id == Some(id)) {
            return index;
        }
        let index = self
            .banks
            .iter()
            .position(|bank| bank.id.is_none())
            .expect("two banks cover the current and the incoming chain");
        self.banks[index].states.fill(SvfState::ZERO);
        self.banks[index].id = Some(id);
        index
    }

    /// Runs `eq` over `tile`, which starts `offset` samples into the dispatch's EQ-site samples.
    /// Returns `tile` itself when there is no chain and no fade.
    #[inline]
    fn process<'a>(&'a mut self, tile: &'a [f64], eq: EqControls<'_>, offset: usize) -> &'a [f64] {
        let current_id = eq.current.map(CompiledEq::id);
        let incoming_id = eq.fade.and_then(|fade| fade.incoming).map(CompiledEq::id);
        debug_assert!(
            current_id.is_none() || current_id != incoming_id,
            "a fade needs two different chains"
        );
        for bank in &mut self.banks {
            if bank.id.is_some() && bank.id != current_id && bank.id != incoming_id {
                bank.id = None;
            }
        }
        let current_bank = current_id.map(|id| self.bank_of(id));
        let incoming_bank = incoming_id.map(|id| self.bank_of(id));
        if eq.current.is_none() && eq.fade.is_none() {
            return tile;
        }

        let n = tile.len();
        // Samples `i` of the tile with `p = offset + i - start`: the current chain runs for p < F,
        // the incoming one from p >= 0.
        let (current_end, incoming_begin) = match eq.fade {
            None => (n, n),
            Some(fade) => {
                let begin = fade.start - offset as i64;
                (
                    (begin + self.fade_samples as i64).clamp(0, n as i64) as usize,
                    begin.clamp(0, n as i64) as usize,
                )
            }
        };

        let out = &mut self.scratch[..n];
        out[..current_end].copy_from_slice(&tile[..current_end]);
        if let (Some(chain), Some(bank)) = (eq.current, current_bank) {
            // A linear-phase chain never reaches this stage: the mode is checked when the controls
            // are published, so there is always a chain to run here.
            let _ = chain.process(
                self.channel,
                &mut self.banks[bank].states,
                &mut out[..current_end],
            );
        }
        let Some(fade) = eq.fade else {
            return out;
        };
        let inc = &mut self.incoming[..n - incoming_begin];
        inc.copy_from_slice(&tile[incoming_begin..]);
        if let (Some(chain), Some(bank)) = (fade.incoming, incoming_bank) {
            let _ = chain.process(self.channel, &mut self.banks[bank].states, inc);
        }
        let f = self.fade_samples as f64;
        for (i, out) in out.iter_mut().enumerate().skip(incoming_begin) {
            let yi = inc[i - incoming_begin];
            *out = if i < current_end {
                let w = (offset as i64 + i as i64 - fade.start) as f64 / f;
                (1.0 - w) * *out + w * yi
            } else {
                yi
            };
        }
        out
    }

    fn reset(&mut self) {
        for bank in &mut self.banks {
            bank.states.fill(SvfState::ZERO);
            bank.id = None;
        }
    }
}

/// Offset added to every output index the linear stage hands the convolver state.
///
/// The state uses an index only as the position of the blend weight, `p - start`, so any origin
/// works as long as `first_index` and `start` share it. The stage numbers samples from the first
/// EQ-site sample of the dispatch; a running counter would add state that must survive resets for
/// nothing. [`EqFade::start`] is relative to the dispatch: negative once the fade began in an earlier one
/// (by less than `F`), and positive while it is scheduled ahead (the resolver's linear lead of `2 B`,
/// which lets the state start the incoming filter without a burst), so the origin is lifted to keep the
/// converted `start` unsigned.
const LINEAR_INDEX_ORIGIN: u64 = 1 << 32;

/// The linear-phase parametric EQ of one channel, at the cascade input rate: a [`ConvolverState`]
/// that runs the chain's FIR (or the pure delay for "no EQ") and, during a fade, both paths from one
/// shared input history.
///
/// Whatever the dispatch carries, the signal goes through the state, so the stage delays by
/// `D = (N - 1) / 2 + B` samples ([`audigma_dsp::linear_stage_delay_samples`]) with and without a
/// chain, and the delay never changes with the selection. The state (input history ring of `P = 32`
/// spectra, two partial-result slots, the delay line) and the subtile scratch are allocated when the
/// channel state is built, whether or not a chain is set then, because a chain can appear later
/// without a rebuild. Processing never allocates, locks or frees.
///
/// [`EqControls`] become a [`Crossfade`] each call: `current` is `FadePath::Filter` with the chain's
/// FIR for this channel and [`CompiledEq::id`] as token, or `Delay` for no chain; `fade` is an
/// [`Incoming`] of the same shape, starting at the fade's start and lasting `F`. The blend weight is
/// applied by *output* index, the EQ-site numbering the controls already use, so a caller schedules
/// fades exactly as for minimum phase; the output at index `p` carries input `p - D`
/// ([`ChannelWorkerPool::eq_stage_delay`]).
///
/// Borrowing. The filters in the [`Crossfade`] are borrowed from the `&CompiledEq`s of the
/// [`EqControls`] and live only inside one [`process`](Self::process) call; across calls the state
/// keeps ids, never references. A chain is therefore free to be dropped, or its `id` reused by
/// nothing (ids are unique per compile), as soon as the dispatch that carried it returns: its slot
/// then holds only a partial result that the next call either promotes (same `id` as `current`) or
/// discards.
struct LinearEqStage {
    /// This channel's index into the chain ([`CompiledEq::fir_filter`]).
    channel: usize,
    state: ConvolverState,
    /// Crossfade length in samples at this rate.
    fade_samples: usize,
    /// The stage's output per subtile.
    scratch: Vec<f64>,
}

impl LinearEqStage {
    /// Allocates the state for `rate` (`B = block_size_for_rate`, 32 partitions, delay `D`).
    fn new(channel: usize, rate: PcmRateHz, subtile_frames: usize) -> Self {
        let mut scratch = vec![0.0; subtile_frames];
        pretouch(&mut scratch);
        Self {
            channel,
            // Every linear FIR has `P = ceil((16384 k - 1) / (512 k)) = 32` partitions at any tier.
            state: ConvolverState::new(
                audigma_dsp::convolution::block_size_for_rate(rate.get()),
                32,
                audigma_dsp::linear_stage_delay_samples(rate),
            ),
            fade_samples: audigma_dsp::eq_fade_samples(rate),
            scratch,
        }
    }

    /// The path of `chain` for this channel: its FIR, or the delay for no chain.
    fn path<'c>(&self, chain: Option<&'c CompiledEq>) -> FadePath<'c> {
        match chain {
            Some(chain) => FadePath::Filter {
                filter: chain
                    .fir_filter(self.channel)
                    .expect("a linear-phase chain has a FIR for every channel")
                    .as_ref(),
                id: chain.id(),
            },
            None => FadePath::Delay,
        }
    }

    /// Runs `eq` over `tile`, which starts `offset` samples into the dispatch's EQ-site samples.
    /// Always returns the stage's scratch: even with no chain the signal is delayed.
    #[inline]
    fn process<'a>(&'a mut self, tile: &[f64], eq: EqControls<'_>, offset: usize) -> &'a [f64] {
        let plan = Crossfade {
            current: self.path(eq.current),
            incoming: eq.fade.map(|fade| Incoming {
                path: self.path(fade.incoming),
                start: LINEAR_INDEX_ORIGIN.wrapping_add_signed(fade.start),
                len: self.fade_samples,
            }),
        };
        let out = &mut self.scratch[..tile.len()];
        self.state
            .process_fade(&plan, LINEAR_INDEX_ORIGIN + offset as u64, tile, out);
        out
    }

    fn reset(&mut self) {
        self.state.reset();
    }
}

/// The EQ of one channel, in the pool's phase ([`ChannelWorkerPool::eq_phase`]).
///
/// The two realisations differ in kind, not only in arithmetic (state banks against a convolver
/// state, no delay against a delay of `D`), so each is its own type and the pool picks one at build.
/// Only `Iir` may return its input untouched; `Linear` always delays.
enum EqStage {
    Iir(IirEqStage),
    /// Boxed: its convolver state is far larger than the SVF banks.
    Linear(Box<LinearEqStage>),
}

impl EqStage {
    fn new(channel: usize, rate: PcmRateHz, subtile_frames: usize, phase: FilterPhase) -> Self {
        match phase {
            FilterPhase::Minimum => Self::Iir(IirEqStage::new(channel, rate, subtile_frames)),
            FilterPhase::Linear => {
                Self::Linear(Box::new(LinearEqStage::new(channel, rate, subtile_frames)))
            }
        }
    }

    #[inline]
    fn process<'a>(&'a mut self, tile: &'a [f64], eq: EqControls<'_>, offset: usize) -> &'a [f64] {
        match self {
            Self::Iir(stage) => stage.process(tile, eq, offset),
            Self::Linear(stage) => stage.process(tile, eq, offset),
        }
    }

    fn reset(&mut self) {
        match self {
            Self::Iir(stage) => stage.reset(),
            Self::Linear(stage) => stage.reset(),
        }
    }
}

/// Per-channel external S2 hook at the cascade input rate, with its pre-touched subtile scratch
/// and optional output trim for `B > 0` (`Design.md §3.4`).
struct ChannelHookStage {
    hook: Box<dyn ChannelHook>,
    scratch: Vec<f64>,
    trim: Option<f64>,
}

impl ChannelHookStage {
    fn new(hook: Box<dyn ChannelHook>, subtile_frames: usize, trim: Option<f64>) -> Self {
        let mut scratch = vec![0.0; subtile_frames];
        pretouch(&mut scratch);
        Self {
            hook,
            scratch,
            trim,
        }
    }
}

/// Pool-wide S1 external frame hook at the input baseband rate, with optional output trim for
/// `B > 0` (`Design.md §3.4`).
struct FrameHookStage {
    hook: Box<dyn FrameHook>,
    trim: Option<f64>,
}

/// Per-dispatch S2 hook parameters forwarded to `PreCascade::process`.
///
/// Only `Some` on `CMD_INPUT_*` dispatches; output-only `CMD_PCM`/`CMD_DSD` pass `None` and skip S2.
#[derive(Clone, Copy)]
struct PreCascadeHook<'a> {
    gain: GainRamp,
    gain_frames: usize,
    controls: Option<&'a (dyn Any + Send + Sync)>,
}

/// What a dispatch hands the stages ahead of the cascade.
#[derive(Clone, Copy)]
struct TileControls<'a> {
    eq: EqControls<'a>,
    loudness: Option<LoudnessControls>,
    hook: Option<PreCascadeHook<'a>>,
}

impl TileControls<'_> {
    /// Output-only dispatches carry none.
    fn none() -> Self {
        Self {
            eq: EqControls::none(),
            loudness: None,
            hook: None,
        }
    }
}

/// The PCM site ahead of the interpolation cascade, present for every target.
///
/// It runs per subtile, after the input stage and the slewed software gain, and hands the cascade
/// either the input slice itself or the output of its stages:
/// 1. the parametric EQ, when the dispatch carries a chain or a fade ([`EqControls`]);
/// 2. the FIR convolution, when the pool was built with one (`ConvolutionStage`): a fixed stage, not
///    a dispatch control, so a change rebuilds the pool state; it delays by `B + lead` samples;
/// 3. the optional S2 external channel hook (`ChannelHookStage`), on input dispatches;
/// 4. the loudness stage, when the dispatch carries [`LoudnessControls`]: the volume-dependent bank
///    and its preamp, with its own states (no crossfade, not part of the EQ chain);
/// 5. the DC blocker, only for DSD targets (`Design.md §4.1`). It comes after the EQ, the convolution,
///    the S2 hook and the loudness bank, so it also removes DC a low-shelf boost or nonlinear stage adds.
///
/// With no chain, no convolution, no S2 hook, no loudness stage, a minimum-phase EQ and a PCM target
/// the input passes through untouched, so a pipeline without them is bit-identical to one without the
/// site. A linear-phase EQ always delays the signal by its stage delay, chain or not.
///
/// Its stages are built for the cascade input rate (`PipelineTopology::intermediate_rate`), passed
/// to [`PreCascade::new`]. For a DSD target that rate equals `bit_rate / 2^stages`, which
/// `build_channel_states` verifies exactly before the blocker is built from it. The EQ chains' rate
/// is checked against the same rate when the controls are published.
struct PreCascade {
    rate: PcmRateHz,
    eq: EqStage,
    conv: Option<ConvolutionStage>,
    hook: Option<ChannelHookStage>,
    loudness: LoudnessStage,
    dc: Option<DcBlocker>,
    /// Subtile output of the DC blocker; allocated only for DSD targets.
    scratch: Vec<f64>,
}

/// The FIR convolution of one channel at the cascade input rate: a [`Convolver`] and the subtile
/// scratch it writes to (the convolver cannot run in place on the borrowed input slice).
///
/// Everything is allocated and written once in [`Self::new`] (on the building thread, so no first-touch
/// page fault lands on a worker); processing never allocates. It adds exactly `B + lead` samples of
/// delay ([`audigma_dsp::convolution::CompiledConvolution::latency_samples`]).
struct ConvolutionStage {
    convolver: Convolver,
    scratch: Vec<f64>,
}

impl ConvolutionStage {
    fn new(filter: Arc<ConvolutionFilter>, subtile_frames: usize) -> Self {
        // `Convolver::new` writes every buffer itself (the whole spectrum ring included), so its pages
        // are faulted in here; `Convolver::reset` is O(B) and does not touch the ring.
        let convolver = Convolver::new(filter);
        let mut scratch = vec![0.0; subtile_frames];
        pretouch(&mut scratch);
        Self { convolver, scratch }
    }
}

impl PreCascade {
    fn new(
        channel: usize,
        rate: PcmRateHz,
        eq_phase: FilterPhase,
        dc_blocker: bool,
        subtile_frames: usize,
        convolution: Option<Arc<ConvolutionFilter>>,
        hook: Option<ChannelHookStage>,
    ) -> Self {
        let dc = dc_blocker.then(|| DcBlocker::production(f64::from(rate.get())));
        let scratch = if dc.is_some() {
            vec![0.0; subtile_frames]
        } else {
            Vec::new()
        };
        Self {
            rate,
            eq: EqStage::new(channel, rate, subtile_frames, eq_phase),
            conv: convolution.map(|filter| ConvolutionStage::new(filter, subtile_frames)),
            hook,
            loudness: LoudnessStage::new(subtile_frames, rate),
            dc,
            scratch,
        }
    }

    /// Returns the slice to feed the cascade for this subtile, which starts `offset` EQ-site samples
    /// into a dispatch of `total` EQ-site samples: `tile` itself when no stage is active, otherwise
    /// the stages' output in a scratch.
    #[inline]
    fn process<'a>(
        &'a mut self,
        tile: &'a [f64],
        controls: &TileControls<'_>,
        offset: usize,
        total: usize,
    ) -> &'a [f64] {
        let input = self.eq.process(tile, controls.eq, offset);
        let input = match &mut self.conv {
            Some(stage) => {
                let out = &mut stage.scratch[..input.len()];
                stage.convolver.process(input, out);
                &*out
            }
            None => input,
        };
        let input = match (&mut self.hook, controls.hook) {
            (Some(stage), Some(h)) => {
                let buf = &mut stage.scratch[..input.len()];
                buf.copy_from_slice(input);
                let ctx = HookCtx {
                    rate: self.rate,
                    offset,
                    total,
                    gain: h.gain,
                    gain_frames: h.gain_frames,
                    controls: h.controls,
                };
                stage.hook.process(buf, &ctx);
                if let Some(trim) = stage.trim {
                    for s in buf.iter_mut() {
                        *s *= trim;
                    }
                }
                &*buf
            }
            _ => input,
        };
        let input = self
            .loudness
            .process(input, controls.loudness.as_ref(), offset, total);
        match &mut self.dc {
            Some(blocker) => {
                let out = &mut self.scratch[..input.len()];
                blocker.process(input, out);
                out
            }
            None => input,
        }
    }

    fn reset(&mut self) {
        self.eq.reset();
        if let Some(stage) = &mut self.conv {
            stage.convolver.reset();
        }
        if let Some(stage) = &mut self.hook {
            stage.hook.reset();
        }
        self.loudness.reset();
        if let Some(blocker) = &mut self.dc {
            blocker.reset();
        }
    }
}

/// What the safety limiters of all channels share: every channel's published block ratios, and the
/// ceiling of the dispatch in flight.
///
/// Each channel pushes into its own [`LinkHistory`] and folds all of them; the histories' slots
/// are relaxed atomics, ordered by the dispatch barrier: a worker's pushes happen before it
/// publishes its completed generation (release), which the coordinator acquires before it releases
/// the next target generation, which the other workers acquire before they fold. Within one
/// dispatch the window a channel folds and the slots any channel pushes never overlap
/// ([`LinkHistory`]), so no read races a write. The ceiling follows the same order: the
/// coordinator stores it before it starts a dispatch.
struct LimiterLink {
    histories: Box<[LinkHistory]>,
    /// The linear ceiling of the dispatch in flight, as `f64` bits.
    ceiling: AtomicU64,
}

/// One channel's safety limiter at the cascade output, ahead of the modulator or the PCM output
/// (lagged linking: [`audigma_dsp::limiter`]).
///
/// The cascade writes each subtile straight into the limiter's delay line; the delayed blocks go to
/// the modulator (DSD) or are copied to the channel's PCM output. The interpolate-only dispatches of
/// two-pass peak analysis bypass it without advancing it, so pass 1 measures the cascade output
/// ahead of the limiter.
struct LimiterStage {
    limiter: Limiter,
    link: Arc<LimiterLink>,
    channel: usize,
    /// The linked ratios of the dispatch in flight, `K` blocks.
    linked: Vec<f64>,
    /// The ratios of one subtile, `subtile_frames` blocks.
    ratios: Vec<f64>,
}

impl LimiterStage {
    fn new(
        config: &LimiterConfig,
        link: Arc<LimiterLink>,
        channel: usize,
        subtile_frames: usize,
    ) -> Self {
        let mut linked = vec![0.0; config.max_blocks];
        let mut ratios = vec![0.0; subtile_frames];
        pretouch(&mut linked);
        pretouch(&mut ratios);
        Self {
            // Faults its delay line in here, on the building thread.
            limiter: Limiter::new(config),
            link,
            channel,
            linked,
            ratios,
        }
    }

    /// Folds every channel's history into the linked window of a dispatch of `blocks` blocks and
    /// returns the dispatch's ceiling.
    fn begin(&mut self, blocks: usize) -> f64 {
        let position = self.limiter.position();
        let linked = &mut self.linked[..blocks];
        linked.fill(1.0);
        for history in &self.link.histories {
            history.min_into(position, linked);
        }
        f64::from_bits(self.link.ceiling.load(Ordering::Relaxed))
    }

    /// [`Limiter::process`] over blocks `offset..offset + blocks` of the dispatch [`begin`](Self::begin)
    /// opened, then publishes their ratios.
    fn process<A, B>(
        &mut self,
        offset: usize,
        blocks: usize,
        ceiling: f64,
        emit: impl FnOnce(&[f64], &[f64]) -> A,
        fill: impl FnOnce(&mut [f64], &mut [f64]) -> B,
    ) -> (A, B) {
        let position = self.limiter.position();
        let ratios = &mut self.ratios[..blocks];
        let out = self.limiter.process(
            &self.linked[offset..offset + blocks],
            ceiling,
            ratios,
            emit,
            fill,
        );
        self.link.histories[self.channel].push(position, ratios);
        out
    }

    /// Silent delay line, gain 1.0, empty history; the stats are kept.
    fn reset(&mut self) {
        self.limiter.reset();
        self.link.histories[self.channel].reset();
    }
}

/// The cascade output of `tile` into the limiter's slots `a` and `b` (split on a block boundary;
/// `b` is empty unless the delay line wraps).
fn cascade_into(
    cascade: &mut HalfBandCascade,
    tile: &[f64],
    a: &mut [f64],
    b: &mut [f64],
) -> Result<(), FirError> {
    let split = a.len() / cascade.rate_multiplier();
    cascade.process_tile(&tile[..split], a)?;
    if !b.is_empty() {
        cascade.process_tile(&tile[split..], b)?;
    }
    Ok(())
}

/// The cascade per subtile into `output`: directly, or through the limiter's delay line when there
/// is one (then `output` holds the delayed, limited cascade output).
fn process_pcm_tile(
    cascade: &mut HalfBandCascade,
    pre: &mut PreCascade,
    limiter: Option<&mut LimiterStage>,
    controls: TileControls<'_>,
    input: &[f64],
    output: &mut [f64],
    subtile_frames: usize,
) -> Result<(), EngineError> {
    let total = input.len();
    let subtile_samples = subtile_frames * cascade.rate_multiplier();
    let mut limiter = limiter.map(|stage| {
        let ceiling = stage.begin(total);
        (stage, ceiling)
    });
    for (index, (tile, out)) in input
        .chunks(subtile_frames)
        .zip(output.chunks_mut(subtile_samples))
        .enumerate()
    {
        let offset = index * subtile_frames;
        let tile = pre.process(tile, &controls, offset, total);
        match &mut limiter {
            None => {
                cascade.process_tile(tile, out)?;
            }
            Some((stage, ceiling)) => {
                let ((), filled) = stage.process(
                    offset,
                    tile.len(),
                    *ceiling,
                    |a, b| {
                        let (out_a, out_b) = out.split_at_mut(a.len());
                        out_a.copy_from_slice(a);
                        out_b.copy_from_slice(b);
                    },
                    |a, b| cascade_into(cascade, tile, a, b),
                );
                filled?;
            }
        }
    }
    Ok(())
}

/// Target DSD configuration for channel workers.
#[derive(Debug, Clone)]
pub struct TargetDsdConfig {
    pub bit_rate: DsdBitRateHz,
    pub modulator_order: u8,
    pub modulator_ntf: ModulatorNtf,
    pub dither: DitherType,
    pub overload_policy: OverloadPolicy,
    pub seed_base: u64,
}

/// Dedicated 64-byte aligned synchronization and telemetry slot for one channel worker.
#[repr(align(64))]
struct WorkerSync {
    target_generation: AtomicU32,
    completed_generation: AtomicU32,
    command: AtomicU32,
    input_len: AtomicUsize,
    output_len: AtomicUsize,
    has_error: AtomicBool,
}

impl WorkerSync {
    fn new() -> Self {
        Self {
            target_generation: AtomicU32::new(0),
            completed_generation: AtomicU32::new(0),
            command: AtomicU32::new(CMD_IDLE),
            input_len: AtomicUsize::new(0),
            output_len: AtomicUsize::new(0),
            has_error: AtomicBool::new(false),
        }
    }
}

/// Pre-allocated, zero-copy shared buffers for one channel worker.
struct WorkerBuffers {
    in_buf: UnsafeCell<Vec<f64>>,
    pcm_out_buf: UnsafeCell<Vec<f64>>,
    dsd_out_buf: UnsafeCell<Vec<u8>>,
    /// Modulator overload count of this channel (written by its worker).
    overload_count: AtomicU64,
    /// Limiter figures of this channel (written by its worker; all zero without a limiter).
    limiter_stats: SharedLimiterStats,
}

unsafe impl Sync for WorkerBuffers {}

/// A [`LimiterStats`] a writer publishes and any thread reads, like the overload count: each field
/// is current, the set may straddle an update. The workers publish after every limited dispatch;
/// the live loop copies them out for `status`.
#[derive(Debug)]
pub(crate) struct SharedLimiterStats {
    over_blocks: AtomicU64,
    overs: AtomicU64,
    engaged_blocks: AtomicU64,
    engagements: AtomicU64,
    /// `f64` bits.
    min_gain: AtomicU64,
}

impl SharedLimiterStats {
    pub(crate) fn new() -> Self {
        Self {
            over_blocks: AtomicU64::new(0),
            overs: AtomicU64::new(0),
            engaged_blocks: AtomicU64::new(0),
            engagements: AtomicU64::new(0),
            min_gain: AtomicU64::new(1f64.to_bits()),
        }
    }

    pub(crate) fn store(&self, stats: LimiterStats) {
        self.over_blocks.store(stats.over_blocks, Ordering::Relaxed);
        self.overs.store(stats.overs, Ordering::Relaxed);
        self.engaged_blocks
            .store(stats.engaged_blocks, Ordering::Relaxed);
        self.engagements.store(stats.engagements, Ordering::Relaxed);
        self.min_gain
            .store(stats.min_gain.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn load(&self) -> LimiterStats {
        LimiterStats {
            over_blocks: self.over_blocks.load(Ordering::Relaxed),
            overs: self.overs.load(Ordering::Relaxed),
            engaged_blocks: self.engaged_blocks.load(Ordering::Relaxed),
            engagements: self.engagements.load(Ordering::Relaxed),
            min_gain: f64::from_bits(self.min_gain.load(Ordering::Relaxed)),
        }
    }
}

/// One immutable control block shared by all channel workers. Publication and
/// reclamation use the same generation barrier as the per-channel audio buffers.
struct InputControlBuffer {
    frame_gains: UnsafeCell<Vec<FrameGain>>,
    frames: AtomicUsize,
    gain: UnsafeCell<GainRamp>,
    drift_ppm: AtomicU64,
    /// [`EqControls::current`] of the dispatch in flight, as a pointer: the buffer outlives every
    /// borrow a caller hands in, so it cannot hold the reference itself. Set by
    /// [`publish`](Self::publish), cleared by [`retire`](Self::retire); see `publish` for why the
    /// workers' reads are sound.
    eq_current: UnsafeCell<Option<NonNull<CompiledEq>>>,
    /// [`EqControls::fade`] of the dispatch in flight: the incoming chain pointer and `start`. Same
    /// lifecycle and safety argument as `eq_current`.
    eq_fade: UnsafeCell<Option<(Option<NonNull<CompiledEq>>, i64)>>,
    /// [`InputTileControls::loudness`] of the dispatch in flight (plain data, overwritten by every
    /// [`publish`](Self::publish)).
    loudness: UnsafeCell<Option<LoudnessControls>>,
    /// [`HookControls::s2`] of the dispatch in flight, as a pointer: same lifecycle and safety
    /// argument as `eq_current` (`s1` never leaves the calling thread).
    hook_s2: UnsafeCell<Option<NonNull<dyn Any + Send + Sync>>>,
}

// SAFETY: The coordinator writes only while every worker is stopped at the
// completion barrier. Workers read after acquiring their target generation and
// release all references before publishing their completed generation.
unsafe impl Sync for InputControlBuffer {}
// SAFETY: Only `eq_current`, `eq_fade`, and `hook_s2` keep the auto trait from applying. They
// point to `Sync` immutable data (`CompiledEq` / `'static dyn Any + Send + Sync`), and are
// dereferenced only under the barrier contract of `publish`, whichever thread holds the buffer.
unsafe impl Send for InputControlBuffer {}

impl InputControlBuffer {
    fn new(frames: usize) -> Self {
        Self {
            frame_gains: UnsafeCell::new(vec![FrameGain::Preserve; frames]),
            frames: AtomicUsize::new(0),
            gain: UnsafeCell::new(GainRamp::constant(1.0)),
            drift_ppm: AtomicU64::new(0.0f64.to_bits()),
            eq_current: UnsafeCell::new(None),
            eq_fade: UnsafeCell::new(None),
            loudness: UnsafeCell::new(None),
            hook_s2: UnsafeCell::new(None),
        }
    }

    /// SAFETY: Every worker must have completed the preceding dispatch.
    ///
    /// The EQ chains (current and incoming) and S2 hook controls are stored as pointers derived from
    /// the caller's references. Reading them back as references is sound because:
    /// - the only publisher is `process_input_*`, which takes the controls by value for the
    ///   whole call, so the caller's borrows outlive the call;
    /// - that call returns only after `dispatch_command` observed every worker's completed
    ///   generation (or its thread ended), and workers derive the references in
    ///   [`controls`](Self::controls) inside one `ChannelState::run` or `run_pair` and drop them
    ///   before they publish completion, so no worker reads them after the call returns;
    /// - the coordinator [`retire`](Self::retire)s the pointers right after the dispatch (or on
    ///   drop if decimation/S1 aborts), so no later command can see them; every command that reads
    ///   them publishes first;
    /// - the targets are `Sync` and only shared-read across workers.
    unsafe fn publish(&self, controls: InputTileControls<'_>) {
        let gains = unsafe { &mut *self.frame_gains.get() };
        gains[..controls.frame_gains.len()].copy_from_slice(controls.frame_gains);
        self.frames
            .store(controls.frame_gains.len(), Ordering::Relaxed);
        unsafe { *self.gain.get() = controls.gain };
        self.drift_ppm
            .store(controls.drift_ppm.to_bits(), Ordering::Relaxed);
        unsafe { *self.eq_current.get() = controls.eq.current.map(NonNull::from) };
        unsafe {
            *self.eq_fade.get() = controls
                .eq
                .fade
                .map(|fade| (fade.incoming.map(NonNull::from), fade.start));
        };
        unsafe { *self.loudness.get() = controls.loudness };
        unsafe { *self.hook_s2.get() = controls.hook.s2.map(NonNull::from) };
    }

    /// Drops the borrowed pointers of the finished dispatch.
    ///
    /// SAFETY: Every worker must have completed the dispatch that used them (or the dispatch
    /// never started).
    unsafe fn retire(&self) {
        unsafe { *self.eq_current.get() = None };
        unsafe { *self.eq_fade.get() = None };
        unsafe { *self.hook_s2.get() = None };
    }

    /// SAFETY: Called only by a worker between its acquire/release barriers.
    unsafe fn controls(&self) -> InputTileControls<'_> {
        let gains = unsafe { &*self.frame_gains.get() };
        // SAFETY: see `publish`: the chains and S2 hook controls are alive for the whole dispatch.
        let current = unsafe { (*self.eq_current.get()).map(|chain| chain.as_ref()) };
        let fade = unsafe { *self.eq_fade.get() }.map(|(incoming, start)| EqFade {
            incoming: incoming.map(|chain| unsafe { chain.as_ref() }),
            start,
        });
        let s2 = unsafe { (*self.hook_s2.get()).map(|ptr| ptr.as_ref()) };
        InputTileControls {
            frame_gains: &gains[..self.frames.load(Ordering::Relaxed)],
            gain: unsafe { *self.gain.get() },
            drift_ppm: f64::from_bits(self.drift_ppm.load(Ordering::Relaxed)),
            eq: EqControls { current, fade },
            loudness: unsafe { *self.loudness.get() },
            crossfeed: None,
            hook: HookControls { s1: None, s2 },
            // The workers read the dispatch's limiter ceiling from `LimiterLink`.
            dsd_safety_margin_db: 0.0,
        }
    }
}

/// One worker thread. It owns the states of the channels assigned to it
/// (`channel % workers`, in channel order).
struct WorkerSlot {
    sync: Arc<WorkerSync>,
    error: Arc<Mutex<Option<EngineError>>>,
    /// Staging area for `CMD_RECONFIGURE`: the coordinator parks the new states here,
    /// the worker swaps them with its own and leaves the retired states behind.
    mailbox: Arc<Mutex<Option<Vec<ChannelState>>>>,
}

/// Everything one channel worker owns that depends on the active rate and filter.
struct ChannelState {
    cascade: HalfBandCascade,
    pre: PreCascade,
    modulator: Option<Modulator>,
    input_processor: Option<InputProcessor>,
    buffers: Arc<WorkerBuffers>,
    input_controls: Option<Arc<InputControlBuffer>>,
    mult: usize,
    subtile_frames: usize,
    /// The safety limiter at the cascade output, when the pool was built with one.
    limiter: Option<LimiterStage>,
}

/// The cascade input of a dispatch and what the stages ahead of the cascade need with it: the
/// tile itself for output-only commands, else the input stage's output (gains and SRC).
fn cascade_input<'a>(
    processor: Option<&'a mut InputProcessor>,
    controls: Option<&'a InputControlBuffer>,
    buffers: &'a WorkerBuffers,
    cmd: u32,
    input_len: usize,
) -> Result<(&'a [f64], TileControls<'a>), EngineError> {
    if matches!(cmd, CMD_PCM | CMD_DSD) {
        // SAFETY: the worker owns its channels' buffers between its acquire/release barriers.
        let in_buf = unsafe { &*buffers.in_buf.get() };
        return Ok((&in_buf[..input_len], TileControls::none()));
    }
    let (Some(processor), Some(controls)) = (processor, controls) else {
        return Err(EngineError::InvalidTopology {
            message: "channel worker has no input DSP configuration".into(),
        });
    };
    // SAFETY: called by the worker between its acquire/release barriers.
    let controls = unsafe { controls.controls() };
    let tile_controls = TileControls {
        eq: controls.eq,
        loudness: controls.loudness,
        hook: Some(PreCascadeHook {
            gain: controls.gain,
            gain_frames: controls.frame_gains.len(),
            controls: controls.hook.s2,
        }),
    };
    // The caller decimated into `in_buf`; the gains and SRC run in place.
    // SAFETY: as above.
    let in_buf = unsafe { &mut *buffers.in_buf.get() };
    let prepared = processor.finish(&mut in_buf[..input_len], controls)?;
    Ok((prepared, tile_controls))
}

impl ChannelState {
    /// Whether `cmd` runs this channel's modulator.
    fn modulates(&self, cmd: u32) -> bool {
        self.modulator.is_some() && matches!(cmd, CMD_DSD | CMD_INPUT_PCM | CMD_INPUT_DSD)
    }

    /// Runs the input stage of a [`modulates`](Self::modulates) command and returns the rest of it.
    fn dsd_tile(&mut self, cmd: u32, input_len: usize) -> Result<DsdTile<'_>, EngineError> {
        let (input, controls) = cascade_input(
            self.input_processor.as_mut(),
            self.input_controls.as_deref(),
            &self.buffers,
            cmd,
            input_len,
        )?;
        let samples = input.len() * self.mult;
        // SAFETY: the worker owns its channels' buffers between its acquire/release barriers.
        let (pcm, dsd) = unsafe {
            (
                &mut *self.buffers.pcm_out_buf.get(),
                &mut *self.buffers.dsd_out_buf.get(),
            )
        };
        Ok(DsdTile::new(
            &mut self.cascade,
            self.modulator.as_mut().expect("a modulating command"),
            &mut self.pre,
            self.limiter.as_mut(),
            controls,
            input,
            &mut pcm[..samples],
            &mut dsd[..samples / 8],
            self.subtile_frames,
        ))
    }

    /// Executes one dispatched command; returns the result and produced frame count.
    fn run(&mut self, cmd: u32, input_len: usize) -> (Result<(), EngineError>, usize) {
        let mut output_frames = 0;
        let result = match cmd {
            CMD_RESET | CMD_RESET_OUTPUT => {
                self.cascade.reset();
                self.pre.reset();
                if let Some(ref mut m) = self.modulator {
                    m.reset();
                }
                if let Some(stage) = &mut self.limiter {
                    stage.reset();
                }
                if cmd == CMD_RESET
                    && let Some(ref mut processor) = self.input_processor
                {
                    processor.reset();
                }
                Ok(())
            }
            _ if self.modulates(cmd) => self.dsd_tile(cmd, input_len).and_then(|tile| {
                output_frames = tile.frames();
                tile.run()
            }),
            CMD_PCM | CMD_DSD | CMD_INPUT_PCM | CMD_INPUT_DSD | CMD_INPUT_PCM_INTERP
            | CMD_INPUT_DSD_INTERP => cascade_input(
                self.input_processor.as_mut(),
                self.input_controls.as_deref(),
                &self.buffers,
                cmd,
                input_len,
            )
            .and_then(|(input, controls)| {
                output_frames = input.len();
                // SAFETY: the worker owns its channels' buffers between its acquire/release barriers.
                let pcm = unsafe { &mut *self.buffers.pcm_out_buf.get() };
                // Two-pass peak analysis measures the cascade output: no modulator, and the
                // limiter is bypassed without advancing.
                let interpolate_only = matches!(cmd, CMD_INPUT_PCM_INTERP | CMD_INPUT_DSD_INTERP);
                process_pcm_tile(
                    &mut self.cascade,
                    &mut self.pre,
                    self.limiter.as_mut().filter(|_| !interpolate_only),
                    controls,
                    input,
                    &mut pcm[..input.len() * self.mult],
                    self.subtile_frames,
                )
            }),
            _ => Ok(()),
        };
        self.publish(cmd);
        (result, output_frames)
    }

    /// [`run`](Self::run) for two channels whose modulators `cmd` runs, in step ([`DsdTile`]).
    fn run_pair(
        a: &mut Self,
        b: &mut Self,
        cmd: u32,
        input_len: usize,
    ) -> [(Result<(), EngineError>, usize); 2] {
        let tiles = (a.dsd_tile(cmd, input_len), b.dsd_tile(cmd, input_len));
        let frames =
            |tile: &Result<DsdTile<'_>, EngineError>| tile.as_ref().map_or(0, |tile| tile.frames());
        let (frames_a, frames_b) = (frames(&tiles.0), frames(&tiles.1));
        let [result_a, result_b] = match tiles {
            (Ok(a), Ok(b)) => DsdTile::run_pair(a, b),
            (a, b) => [a.and_then(DsdTile::run), b.and_then(DsdTile::run)],
        };
        a.publish(cmd);
        b.publish(cmd);
        [(result_a, frames_a), (result_b, frames_b)]
    }

    /// Publishes the counters `cmd` may have advanced.
    fn publish(&self, cmd: u32) {
        if let Some(m) = self.modulator.as_ref().filter(|_| self.modulates(cmd)) {
            self.buffers
                .overload_count
                .store(m.overload_count(), Ordering::Relaxed);
        }
        if let Some(stage) = &self.limiter
            && matches!(cmd, CMD_PCM | CMD_DSD | CMD_INPUT_PCM | CMD_INPUT_DSD)
        {
            self.buffers.limiter_stats.store(stage.limiter.stats());
        }
    }
}

/// Splits per-channel states into per-worker groups: channel `c` goes to worker `c % workers`.
fn distribute_states(states: Vec<ChannelState>, workers: usize) -> Vec<Vec<ChannelState>> {
    let mut groups: Vec<Vec<ChannelState>> = (0..workers).map(|_| Vec::new()).collect();
    for (ch, state) in states.into_iter().enumerate() {
        groups[ch % workers].push(state);
    }
    groups
}

/// Runs one command over every channel a worker owns, modulating channels two at a time. Returns
/// the first error in channel order and the produced frame count (all of a worker's channels must
/// agree).
fn run_channels(
    states: &mut [ChannelState],
    cmd: u32,
    input_len: usize,
) -> (Result<(), EngineError>, usize) {
    let mut result = Ok(());
    let mut frames = None;
    let mut absorb = |(r, f): (Result<(), EngineError>, usize)| {
        if let Err(e) = r
            && result.is_ok()
        {
            result = Err(e);
        }
        match frames {
            None => frames = Some(f),
            Some(prev) if prev != f && result.is_ok() => {
                result = Err(EngineError::Pipeline(
                    "channels of one worker produced different frame counts".into(),
                ));
            }
            _ => {}
        }
    };
    for pair in states.chunks_mut(2) {
        match pair {
            [a, b] if a.modulates(cmd) && b.modulates(cmd) => {
                ChannelState::run_pair(a, b, cmd, input_len)
                    .into_iter()
                    .for_each(&mut absorb);
            }
            _ => {
                for state in pair {
                    absorb(state.run(cmd, input_len));
                }
            }
        }
    }
    (result, frames.unwrap_or(0))
}

/// Page granularity used for pre-touching (the smallest common page size).
const PRETOUCH_STRIDE_BYTES: usize = 4096;

/// Writes one element per page so first-touch page faults happen at construction, not in
/// the first tiles. Leaves the contents unchanged (the buffers are zero-filled).
///
/// `mlockall` is deliberately not used instead: under a finite `RLIMIT_MEMLOCK` it would
/// break arena creation.
fn pretouch<T: Copy + Default>(buf: &mut [T]) {
    let elem = std::mem::size_of::<T>().max(1);
    let step = (PRETOUCH_STRIDE_BYTES / elem).max(1);
    let mut i = 0;
    while i < buf.len() {
        // SAFETY: `i < buf.len()`.
        unsafe { std::ptr::write_volatile(buf.as_mut_ptr().add(i), T::default()) };
        i += step;
    }
    if let Some(last) = buf.last_mut() {
        // SAFETY: valid exclusive reference.
        unsafe { std::ptr::write_volatile(last, T::default()) };
    }
}

/// Pool-level facts derived while building the per-channel states.
struct PoolShape {
    input_bounds: Option<InputBounds>,
    input_controls: Option<Arc<InputControlBuffer>>,
    input_decimators: Vec<ChannelInputDecimator>,
    frame_hook: Option<FrameHookStage>,
    mult: usize,
    group_delay_output_samples: usize,
    /// `B + lead` of the convolution stage at the cascade input rate; 0 when there is none.
    convolution_latency_samples: usize,
    /// S2 channel hooks' latency at the cascade input rate; 0.0 when there is none.
    hook_latency_samples: f64,
    /// Whether any S1 or S2 hook reported [`Linearity::NonLinear`].
    has_nonlinear_hook: bool,
    input_stage_delay: InputStageDelay,
    limiter: Option<PoolLimiter>,
}

/// The pool's side of the safety limiter: the shared link it writes each dispatch's ceiling into,
/// and what the ceiling and the delay derive from.
struct PoolLimiter {
    link: Arc<LimiterLink>,
    /// The modulator's input limit `L` in dBFS for a DSD target; `None` for a PCM target, whose
    /// ceiling is full scale.
    input_limit_dbfs: Option<f64>,
    /// `D` in blocks (cascade-input samples).
    delay_blocks: usize,
}

impl PoolLimiter {
    /// Stores the ceiling for the next dispatch: `min(L, L - M + 0.01 dB)` with the DSD safety
    /// margin `M`, or full scale for a PCM target.
    ///
    /// The coordinator calls it only while every worker is idle at the barrier; the dispatch that
    /// follows orders it before the workers' reads ([`LimiterLink`]).
    fn set_ceiling(&self, dsd_safety_margin_db: f64) {
        let ceiling = self.input_limit_dbfs.map_or(PCM_LIMITER_CEILING, |limit| {
            dsd_limiter_ceiling(limit, dsd_safety_margin_db)
        });
        self.link
            .ceiling
            .store(ceiling.to_bits(), Ordering::Relaxed);
    }
}

/// Optional pieces of a [`ChannelWorkerPool`] / [`crate::TileProcessor`] configuration beyond the
/// core cascade, given again on every `reconfigure`.
#[derive(Clone, Copy)]
pub struct TileProcessorExtras<'a> {
    /// The FIR convolution stage: the bank's entry for the cascade input rate is picked, or the
    /// stage is absent with `None`.
    pub convolution: Option<&'a ConvolutionBank>,
    /// Phase of the EQ stage.
    pub eq_phase: FilterPhase,
    /// External DSP hook factory (S1 frame hook and S2 per-channel hooks).
    pub hooks: Option<&'a dyn HookFactory>,
    /// The safety limiter at the cascade output, ahead of the modulator or the PCM output
    /// ([`audigma_dsp::limiter`]): a look-ahead peak limiter, linked across channels, that keeps the
    /// cascade output under the ceiling (DSD: [`InputTileControls::dsd_safety_margin_db`] sets it;
    /// PCM: full scale). It delays the signal by [`PipelineLatency::limiter`] and is otherwise
    /// bit-transparent while it does not engage. Off (`false`): no stage, no delay, no allocation.
    pub limiter: bool,
}

impl Default for TileProcessorExtras<'_> {
    fn default() -> Self {
        Self {
            convolution: None,
            eq_phase: FilterPhase::Minimum,
            hooks: None,
            limiter: false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_channel_states(
    channels: usize,
    phase: FilterPhase,
    apodization: AppliedApodization,
    stages: usize,
    cascade_input_rate: PcmRateHz,
    tile_baseband_frames: usize,
    target_dsd: Option<&TargetDsdConfig>,
    input_config: Option<InputDspConfig>,
    extras: TileProcessorExtras<'_>,
) -> Result<(Vec<ChannelState>, PoolShape), EngineError> {
    if channels == 0 {
        return Err(EngineError::InvalidTopology {
            message: "ChannelWorkerPool requires at least 1 channel".into(),
        });
    }
    if tile_baseband_frames == 0 {
        return Err(EngineError::InvalidTopology {
            message: "ChannelWorkerPool requires a nonzero tile capacity".into(),
        });
    }
    // Picked before anything is allocated: a missing rate or a channel mismatch fails the build, it
    // never bypasses the stage.
    let convolution = extras
        .convolution
        .map(|bank| bank.select(cascade_input_rate, channels))
        .transpose()?;
    let convolution_latency_samples = convolution.map_or(0, |compiled| compiled.latency_samples());

    let input_bounds = input_config
        .map(|config| config.bounds(tile_baseband_frames))
        .transpose()?;
    // Output-only commands remain valid on input-configured pools, even
    // when SRC downsampling produces fewer frames than the outer tile.
    let output_frames = input_bounds.map_or(tile_baseband_frames, |bounds| {
        bounds.output_frames.max(tile_baseband_frames)
    });
    let input_controls =
        input_config.map(|_| Arc::new(InputControlBuffer::new(tile_baseband_frames)));

    let mult = 1usize << stages;
    let subtile_frames = if target_dsd.is_some() {
        tile_baseband_frames.min((DSD_SUBTILE_SAMPLES / mult).max(1))
    } else {
        tile_baseband_frames
    };
    let cascade_probe = HalfBandCascade::new(phase, apodization, stages, subtile_frames);
    let mult = cascade_probe.rate_multiplier();
    // The cascade runs at f_bit / mult; the blocker is built from the passed rate, so it must be
    // exactly that (an exact division, not a rounded one).
    if let Some(dsd_cfg) = target_dsd {
        let bit_rate = dsd_cfg.bit_rate.get() as u64;
        let mult = mult as u64;
        if !bit_rate.is_multiple_of(mult) || bit_rate / mult != u64::from(cascade_input_rate.get())
        {
            return Err(EngineError::InvalidTopology {
                message: format!(
                    "cascade input rate {} Hz does not equal DSD bit rate {} Hz / {mult}",
                    cascade_input_rate.get(),
                    bit_rate
                ),
            });
        }
    }
    let group_delay_output_samples = cascade_probe.total_group_delay_output_samples();
    let cascade_tile_len =
        output_frames
            .checked_mul(mult)
            .ok_or_else(|| EngineError::InvalidTopology {
                message: "worker output tile capacity overflow".into(),
            })?;
    let dsd_tile_bytes = cascade_tile_len / 8;

    let input_baseband_rate = match input_config.map(|c| c.resampling) {
        Some(
            InputResampling::Rational { input_rate, .. }
            | InputResampling::Adaptive { input_rate, .. },
        ) => input_rate,
        _ => cascade_input_rate,
    };

    let mut s1_latency = 0.0;
    let mut has_nonlinear_hook = false;
    let frame_hook = match extras.hooks {
        Some(factory) => match factory
            .frame_hook(channels, input_baseband_rate, tile_baseband_frames)
            .map_err(|message| EngineError::InvalidTopology { message })?
        {
            Some(hook) => {
                let (latency, trim) = validate_hook_contract(
                    "S1 frame hook",
                    hook.latency_samples(),
                    hook.peak_gain_bound_db(),
                )?;
                s1_latency = latency;
                has_nonlinear_hook |= hook.linearity() == Linearity::NonLinear;
                Some(FrameHookStage { hook, trim })
            }
            None => None,
        },
        None => None,
    };

    let mut hook_latency_samples = 0.0;
    let mut channel_hooks: Vec<Option<ChannelHookStage>> = Vec::with_capacity(channels);
    for ch in 0..channels {
        let stage = match extras.hooks {
            Some(factory) => match factory
                .channel_hook(ch, cascade_input_rate, subtile_frames)
                .map_err(|message| EngineError::InvalidTopology { message })?
            {
                Some(hook) => {
                    let (latency, trim) = validate_hook_contract(
                        "S2 channel hook",
                        hook.latency_samples(),
                        hook.peak_gain_bound_db(),
                    )?;
                    if ch == 0 {
                        hook_latency_samples = latency;
                    } else if latency != hook_latency_samples {
                        return Err(EngineError::InvalidTopology {
                            message: format!(
                                "S2 channel {ch} hook latency ({latency}) differs from channel 0 ({hook_latency_samples})"
                            ),
                        });
                    }
                    has_nonlinear_hook |= hook.linearity() == Linearity::NonLinear;
                    Some(ChannelHookStage::new(hook, subtile_frames, trim))
                }
                None => {
                    if ch > 0 && hook_latency_samples != 0.0 {
                        return Err(EngineError::InvalidTopology {
                            message: format!(
                                "S2 channel {ch} has no hook while channel 0 reported latency {hook_latency_samples}"
                            ),
                        });
                    }
                    None
                }
            },
            None => None,
        };
        channel_hooks.push(stage);
    }

    // The limiter's blocks are cascade-input samples; a dispatch pushes at most `output_frames` of
    // them (input dispatches after SRC, and output-only dispatches of up to a tile).
    let limiter = if extras.limiter {
        if target_dsd.is_some() && !mult.is_multiple_of(8) {
            return Err(EngineError::InvalidTopology {
                message: format!(
                    "the limiter needs a cascade multiplier divisible by 8 for a DSD target, got {mult}"
                ),
            });
        }
        let config = LimiterConfig::new(f64::from(cascade_input_rate.get()), mult, output_frames);
        let input_limit_dbfs = target_dsd
            .map(|dsd| max_stable_input_dbfs(dsd.modulator_order, dsd.bit_rate, dsd.modulator_ntf))
            .transpose()?;
        let link = Arc::new(LimiterLink {
            histories: (0..channels).map(|_| LinkHistory::new(&config)).collect(),
            ceiling: AtomicU64::new(PCM_LIMITER_CEILING.to_bits()),
        });
        let pool = PoolLimiter {
            link,
            input_limit_dbfs,
            delay_blocks: config.latency_blocks(),
        };
        // Every dispatch sets its own: output-only ones carry no margin (the ceiling is `L`),
        // input ones carry `M`.
        pool.set_ceiling(0.0);
        Some((config, pool))
    } else {
        None
    };

    let mut states = Vec::with_capacity(channels);
    let mut input_decimators = Vec::new();
    for (ch, ch_hook) in channel_hooks.into_iter().enumerate() {
        // The input buffer holds the post-decimation baseband tile: the caller decimates into it.
        let mut in_buf = vec![0.0f64; tile_baseband_frames];
        let mut pcm_out_buf = vec![0.0f64; cascade_tile_len];
        let mut dsd_out_buf = vec![0u8; dsd_tile_bytes.max(1)];
        // Zeroed allocations are lazily mapped; fault the pages in now, off the hot path.
        pretouch(&mut in_buf);
        pretouch(&mut pcm_out_buf);
        pretouch(&mut dsd_out_buf);
        let buffers = Arc::new(WorkerBuffers {
            in_buf: UnsafeCell::new(in_buf),
            pcm_out_buf: UnsafeCell::new(pcm_out_buf),
            dsd_out_buf: UnsafeCell::new(dsd_out_buf),
            overload_count: AtomicU64::new(0),
            limiter_stats: SharedLimiterStats::new(),
        });
        let cascade = HalfBandCascade::new(phase, apodization, stages, subtile_frames);
        let modulator = if let Some(dsd_cfg) = target_dsd {
            let mut m = Modulator::new(
                dsd_cfg.modulator_order,
                dsd_cfg.modulator_ntf,
                dsd_cfg.bit_rate,
                dsd_cfg.dither,
                dsd_cfg.overload_policy,
            )?;
            m.set_dither_seed(dsd_cfg.seed_base.wrapping_add(ch as u64));
            Some(m)
        } else {
            None
        };
        let input_processor = input_config
            .zip(input_bounds)
            .map(|(config, bounds)| InputProcessor::new(config, bounds))
            .transpose()?;
        if let Some((config, bounds)) = input_config.zip(input_bounds) {
            input_decimators.push(ChannelInputDecimator::new(
                config.pcm_decimation_stages,
                config.dsd,
                bounds.pcm_frames,
                bounds.dsd_bytes,
            )?);
        }
        let pre = PreCascade::new(
            ch,
            cascade_input_rate,
            extras.eq_phase,
            target_dsd.is_some(),
            subtile_frames,
            convolution.map(|compiled| Arc::clone(&compiled.filters[ch])),
            ch_hook,
        );
        states.push(ChannelState {
            cascade,
            pre,
            modulator,
            input_processor,
            buffers,
            input_controls: input_controls.clone(),
            mult,
            subtile_frames,
            limiter: limiter.as_ref().map(|(config, pool)| {
                LimiterStage::new(config, Arc::clone(&pool.link), ch, subtile_frames)
            }),
        });
    }

    // Every channel runs the same input filters; read the delay off the first.
    let input_stage_delay = match (&states[0].input_processor, input_decimators.first()) {
        (Some(processor), Some(decimator)) => {
            processor.delay(decimator.group_delay_baseband(), s1_latency)
        }
        _ => InputStageDelay::ZERO,
    };
    Ok((
        states,
        PoolShape {
            input_bounds,
            input_controls,
            input_decimators,
            frame_hook,
            mult,
            group_delay_output_samples,
            convolution_latency_samples,
            hook_latency_samples,
            has_nonlinear_hook,
            input_stage_delay,
            limiter: limiter.map(|(_, pool)| pool),
        },
    ))
}

/// Spin iterations before a waiting thread falls back to a blocking [`Waiter`] wait.
const WORKER_SPIN_ITERATIONS: u32 = 2048;

/// Per-worker OS setup callback: `(worker index, placement)`. Runs on the worker thread after
/// `ScopedFtzDaz`, before the worker loop. The engine performs no syscalls itself.
pub type ThreadInitHook = Arc<dyn Fn(usize, &ThreadPlacement) -> Result<(), String> + Send + Sync>;

/// Placement and OS-setup hook for a pool's worker threads.
///
/// `workers` is the number of worker threads (`None` = one per channel, capped at the channel
/// count). Channel `c` runs on worker `c % workers`. `Some(0)` selects inline mode: no threads,
/// no hand-off; every command runs sequentially on the calling thread (which must already have
/// its own placement applied; hook and `placements` are ignored).
/// `placements[w]` describes worker `w` (missing entries use `ThreadPlacement::default()`:
/// unpinned, normal priority, spinning allowed). The worker reads its own `spin` flag; the
/// coordinator only spins at the barrier when every worker may spin.
#[derive(Clone, Default)]
pub struct WorkerSetup {
    pub workers: Option<usize>,
    pub placements: Vec<ThreadPlacement>,
    pub hook: Option<ThreadInitHook>,
    /// Startup handshake: when true, `new_with_input` waits for every worker's hook result and
    /// fails (stopping the workers) if any hook returned an error. When false, hook errors are
    /// only logged by the hook itself.
    pub require_hook_ok: bool,
    /// Blocking wait/wake for the worker barrier. Defaults to [`Waiter::PORTABLE`].
    pub waiter: Waiter,
}

/// Persistent real-time worker pool for multi-channel audio DSP.
pub struct ChannelWorkerPool {
    /// One per worker thread (empty in inline mode).
    slots: Vec<WorkerSlot>,
    /// Inline mode: per-channel states run on the calling thread (empty when workers exist).
    inline_states: Vec<ChannelState>,
    inline: bool,
    /// One per channel.
    channel_buffers: Vec<Arc<WorkerBuffers>>,
    thread_handles: Vec<JoinHandle<()>>,
    failed_worker: Option<usize>,
    current_generation: u32,
    last_frames: usize,
    /// Whether the last dispatch wrote `pcm_out_buf`: not a modulating dispatch with the limiter,
    /// whose modulator reads the limiter's delay line instead.
    last_pcm_written: bool,
    tile_baseband_frames: usize,
    mult: usize,
    group_delay_output_samples: usize,
    /// `B + lead` of the convolution stage at the cascade input rate; 0 when there is none.
    convolution_latency_samples: usize,
    /// S2 channel hooks' latency at the cascade input rate; 0.0 when there is none.
    hook_latency_samples: f64,
    /// Whether any S1 or S2 hook reported [`Linearity::NonLinear`].
    has_nonlinear_hook: bool,
    /// Phase of the EQ stage this pool was configured with.
    eq_phase: FilterPhase,
    /// Rate of the site ahead of the cascade, where the EQ runs.
    cascade_input_rate: PcmRateHz,
    input_stage_delay: InputStageDelay,
    input_config: Option<InputDspConfig>,
    input_bounds: Option<InputBounds>,
    input_controls: Option<Arc<InputControlBuffer>>,
    /// Per-channel input decimation, run on the thread that calls `process_input_*` (workers
    /// receive PCM at the baseband rate). Timings recorded for the workers and the dispatch
    /// ([`PoolTimings`]) exclude it; the caller's timed wrapper covers it.
    input_decimators: Vec<ChannelInputDecimator>,
    pcm_residue_frames: usize,
    /// Integrator states of the crossfeed stage, which runs on the caller's thread after decimation
    /// ([`InputTileControls::crossfeed`]); zero whenever the stage did not run.
    crossfeed_state: CrossfeedState,
    /// Pool-wide S1 external frame hook, run on the caller's thread after crossfeed.
    frame_hook: Option<FrameHookStage>,
    dsd_residue_bytes: usize,
    coordinator_spin: bool,
    timings: Arc<PoolTimings>,
    waiter: Waiter,
    /// The safety limiter's pool side, when built with one ([`TileProcessorExtras::limiter`]).
    limiter: Option<PoolLimiter>,
}

impl ChannelWorkerPool {
    /// Spawns $N$ persistent channel worker threads upon pipeline preparation.
    // The constructor mirrors the prepared pipeline configuration explicitly.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        channels: usize,
        phase: FilterPhase,
        apodization: AppliedApodization,
        stages: usize,
        cascade_input_rate: PcmRateHz,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        worker_setup: Option<WorkerSetup>,
    ) -> Result<Self, EngineError> {
        Self::new_with_input(
            channels,
            phase,
            apodization,
            stages,
            cascade_input_rate,
            tile_baseband_frames,
            target_dsd,
            None,
            worker_setup,
            TileProcessorExtras::default(),
        )
    }

    /// Prepares the entire channel DSP chain, without adding another worker pool
    /// or an intermediate decimation/SRC barrier. `None` retains the original
    /// interpolation/modulation-only worker API and buffer capacities.
    ///
    /// `convolution`, when given, adds the per-channel FIR stage after the EQ and before the loudness
    /// stage, at `cascade_input_rate`: the entry of the bank for exactly that rate is used, and its
    /// `Convolver`s are allocated and written here, on the calling thread.
    ///
    /// # Errors
    /// [`EngineError::ConvolutionRateMissing`] if the bank has no entry for `cascade_input_rate`,
    /// [`EngineError::ConvolutionChannelMismatch`] if the entry's channel count is not `channels`.
    /// With `None` the pool has no convolution, no extra latency and no extra allocation.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_input(
        channels: usize,
        phase: FilterPhase,
        apodization: AppliedApodization,
        stages: usize,
        cascade_input_rate: PcmRateHz,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        input_config: Option<InputDspConfig>,
        worker_setup: Option<WorkerSetup>,
        extras: TileProcessorExtras<'_>,
    ) -> Result<Self, EngineError> {
        let (states, shape) = build_channel_states(
            channels,
            phase,
            apodization,
            stages,
            cascade_input_rate,
            tile_baseband_frames,
            target_dsd.as_ref(),
            input_config,
            extras,
        )?;

        let setup = worker_setup.unwrap_or_default();
        let inline = setup.workers == Some(0);
        let worker_count = if inline {
            0
        } else {
            setup.workers.unwrap_or(channels).clamp(1, channels)
        };
        let mut inline_states = Vec::new();
        let channel_buffers: Vec<Arc<WorkerBuffers>> =
            states.iter().map(|s| Arc::clone(&s.buffers)).collect();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<(usize, Result<(), String>)>();
        let coordinator_spin =
            (0..worker_count).all(|w| setup.placements.get(w).is_none_or(|p| p.spin));
        let timings = PoolTimings::new(worker_count.max(1));
        let mut slots = Vec::with_capacity(worker_count);
        let mut thread_handles = Vec::with_capacity(worker_count);

        let groups = if inline {
            inline_states = states;
            Vec::new()
        } else {
            distribute_states(states, worker_count)
        };
        for (w, mut states) in groups.into_iter().enumerate() {
            let sync = Arc::new(WorkerSync::new());
            let error = Arc::new(Mutex::new(None));
            let mailbox: Arc<Mutex<Option<Vec<ChannelState>>>> = Arc::new(Mutex::new(None));
            slots.push(WorkerSlot {
                sync: Arc::clone(&sync),
                error: Arc::clone(&error),
                mailbox: Arc::clone(&mailbox),
            });

            let thread_hook = setup.hook.clone();
            let waiter = setup.waiter;
            let ready = ready_tx.clone();
            let worker_timings = Arc::clone(&timings);
            let placement = setup
                .placements
                .get(w)
                .cloned()
                .unwrap_or_else(ThreadPlacement::default);
            let spin_limit: u32 = if placement.spin {
                WORKER_SPIN_ITERATIONS
            } else {
                0
            };
            let handle = std::thread::Builder::new()
                .name(format!("audigma-dsp-{w}"))
                .spawn(move || {
                    let _ftz = ScopedFtzDaz::new();

                    let hook_result = match thread_hook {
                        Some(ref hook) => hook(w, &placement),
                        None => Ok(()),
                    };
                    if let Err(ref e) = hook_result {
                        tracing::debug!(worker = w, error = %e, "worker placement hook failed");
                    }
                    // Report and release the sender so the constructor never waits on a
                    // worker that already finished its setup (or died before it).
                    let _ = ready.send((w, hook_result));
                    drop(ready);

                    let mut current_gen = 0u32;
                    loop {
                        let mut spins = 0;
                        while sync.target_generation.load(Ordering::Acquire) == current_gen
                            && spins < spin_limit
                        {
                            core::hint::spin_loop();
                            spins += 1;
                        }
                        while sync.target_generation.load(Ordering::Acquire) == current_gen {
                            waiter.wait(&sync.target_generation, current_gen);
                        }

                        current_gen = sync.target_generation.load(Ordering::Acquire);
                        let cmd = sync.command.load(Ordering::Acquire);

                        let (result, output_frames) = match cmd {
                            CMD_STOP => break,
                            CMD_RECONFIGURE => {
                                // Swap in the coordinator-built states and hand the old
                                // ones back through the same Vec: no allocation here, and
                                // the coordinator frees them off the real-time thread.
                                let mut slot = mailbox.lock().unwrap();
                                let result = match slot.as_mut() {
                                    Some(next) => {
                                        std::mem::swap(&mut states, next);
                                        Ok(())
                                    }
                                    None => Err(EngineError::Pipeline(
                                        "worker reconfigure without staged state".into(),
                                    )),
                                };
                                (result, 0)
                            }
                            CMD_PCM | CMD_DSD | CMD_INPUT_PCM | CMD_INPUT_DSD
                            | CMD_INPUT_PCM_INTERP | CMD_INPUT_DSD_INTERP => {
                                // Execution time only: the wake-up is already behind us.
                                let t0 = Instant::now();
                                let out = run_channels(
                                    &mut states,
                                    cmd,
                                    sync.input_len.load(Ordering::Relaxed),
                                );
                                worker_timings.record_worker(w, t0.elapsed().as_nanos() as u64);
                                out
                            }
                            _ => run_channels(
                                &mut states,
                                cmd,
                                sync.input_len.load(Ordering::Relaxed),
                            ),
                        };
                        sync.output_len.store(output_frames, Ordering::Relaxed);
                        if let Err(e) = result {
                            sync.has_error.store(true, Ordering::Release);
                            let mut err = error.lock().unwrap();
                            *err = Some(e);
                        }

                        sync.completed_generation
                            .store(current_gen, Ordering::Release);
                        waiter.wake_one(&sync.completed_generation);
                    }
                })
                .map_err(|e| EngineError::WorkerThread {
                    channel: w,
                    reason: format!("failed to spawn worker thread {w}: {e}"),
                })?;

            thread_handles.push(handle);
        }

        drop(ready_tx);

        let pool = Self {
            slots,
            inline_states,
            inline,
            channel_buffers,
            thread_handles,
            failed_worker: None,
            current_generation: 0,
            last_frames: 0,
            last_pcm_written: true,
            tile_baseband_frames,
            mult: shape.mult,
            group_delay_output_samples: shape.group_delay_output_samples,
            convolution_latency_samples: shape.convolution_latency_samples,
            hook_latency_samples: shape.hook_latency_samples,
            has_nonlinear_hook: shape.has_nonlinear_hook,
            eq_phase: extras.eq_phase,
            cascade_input_rate,
            input_stage_delay: shape.input_stage_delay,
            limiter: shape.limiter,
            input_config,
            input_bounds: shape.input_bounds,
            input_controls: shape.input_controls,
            input_decimators: shape.input_decimators,
            crossfeed_state: CrossfeedState::ZERO,
            frame_hook: shape.frame_hook,
            pcm_residue_frames: 0,
            dsd_residue_bytes: 0,
            coordinator_spin,
            waiter: setup.waiter,
            timings,
        };

        // Startup handshake: collect every worker's setup result. A worker that died before
        // reporting simply disconnects its sender; that surfaces on first dispatch instead.
        let mut first_failure = None;
        while let Ok((ch, result)) = ready_rx.recv() {
            if let Err(reason) = result
                && first_failure.is_none()
            {
                first_failure = Some((ch, reason));
            }
        }
        if setup.require_hook_ok
            && let Some((channel, reason)) = first_failure
        {
            // Dropping `pool` stops and joins the workers.
            return Err(EngineError::WorkerThread {
                channel,
                reason: format!("worker {channel} setup failed: {reason}"),
            });
        }
        Ok(pool)
    }

    /// Rebuilds every channel's per-rate DSP state (cascade, modulator, input
    /// processor, buffers) and swaps it into the running workers, keeping the
    /// threads (and their placement) alive. All allocation happens on the
    /// calling thread before the swap; the result is equivalent to a freshly
    /// constructed pool (filter history, residues and overload counts reset).
    /// The channel count is fixed for the pool's lifetime.
    ///
    /// `convolution` is as for [`Self::new_with_input`]: the entry for the new `cascade_input_rate` is
    /// picked here (a rate switch passes the same bank), and the stage's state is allocated on this
    /// thread. An error leaves the running states untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn reconfigure(
        &mut self,
        phase: FilterPhase,
        apodization: AppliedApodization,
        stages: usize,
        cascade_input_rate: PcmRateHz,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        input_config: Option<InputDspConfig>,
        extras: TileProcessorExtras<'_>,
    ) -> Result<(), EngineError> {
        self.ensure_ready()?;
        let (mut states, shape) = build_channel_states(
            self.channel_buffers.len(),
            phase,
            apodization,
            stages,
            cascade_input_rate,
            tile_baseband_frames,
            target_dsd.as_ref(),
            input_config,
            extras,
        )?;
        let new_buffers: Vec<Arc<WorkerBuffers>> =
            states.iter().map(|s| Arc::clone(&s.buffers)).collect();
        if self.inline {
            // Nothing runs concurrently: swap directly and free the old states here.
            std::mem::swap(&mut self.inline_states, &mut states);
            drop(states);
        } else {
            for (slot, group) in self
                .slots
                .iter()
                .zip(distribute_states(states, self.slots.len()))
            {
                *slot.mailbox.lock().unwrap() = Some(group);
            }

            let result = self.dispatch_command(CMD_RECONFIGURE, 0);
            // Workers are idle at the barrier: reclaim the previous state here.
            let retired: Vec<_> = self
                .slots
                .iter()
                .map(|slot| slot.mailbox.lock().unwrap().take())
                .collect();
            result?;
            drop(retired);
        }

        self.channel_buffers = new_buffers;
        self.tile_baseband_frames = tile_baseband_frames;
        self.mult = shape.mult;
        self.group_delay_output_samples = shape.group_delay_output_samples;
        self.convolution_latency_samples = shape.convolution_latency_samples;
        self.hook_latency_samples = shape.hook_latency_samples;
        self.has_nonlinear_hook = shape.has_nonlinear_hook;
        self.eq_phase = extras.eq_phase;
        self.cascade_input_rate = cascade_input_rate;
        self.input_stage_delay = shape.input_stage_delay;
        self.limiter = shape.limiter;
        self.input_config = input_config;
        self.input_bounds = shape.input_bounds;
        self.input_controls = shape.input_controls;
        self.input_decimators = shape.input_decimators;
        self.crossfeed_state.reset();
        self.frame_hook = shape.frame_hook;
        self.pcm_residue_frames = 0;
        self.dsd_residue_bytes = 0;
        self.last_frames = 0;
        Ok(())
    }

    /// Shared timing histograms (persist across `reconfigure`).
    pub fn timings(&self) -> Arc<PoolTimings> {
        Arc::clone(&self.timings)
    }

    /// Number of audio channels.
    #[inline]
    pub fn channels(&self) -> usize {
        self.channel_buffers.len()
    }

    /// Number of worker threads (at most `channels()`; 0 in inline mode).
    #[inline]
    pub fn worker_count(&self) -> usize {
        self.slots.len()
    }

    /// Maximum PCM frames per channel accepted by an input-DSP dispatch.
    pub fn input_frame_capacity(&self) -> usize {
        self.input_bounds
            .map_or(self.tile_baseband_frames, |bounds| bounds.pcm_frames)
    }

    /// Maximum raw DSD bytes per channel accepted by an input-DSP dispatch.
    pub fn input_dsd_byte_capacity(&self) -> usize {
        self.input_bounds.map_or(0, |bounds| bounds.dsd_bytes)
    }

    /// Maximum post-SRC baseband frames produced by a single dispatch.
    pub fn output_frame_capacity(&self) -> usize {
        self.input_bounds
            .map_or(self.tile_baseband_frames, |bounds| bounds.output_frames)
    }

    /// Predicts the PCM-decimated length using a channel-independent residue
    /// count. Worker FIR history and audio data remain private to each channel.
    pub fn pcm_baseband_frames(&self, frames: usize) -> Result<usize, EngineError> {
        let bounds = self
            .input_bounds
            .ok_or_else(|| EngineError::InvalidTopology {
                message: "worker pool has no input DSP configuration".into(),
            })?;
        if frames > bounds.pcm_frames {
            return Err(EngineError::InvalidTopology {
                message: "PCM input exceeds worker capacity".into(),
            });
        }
        Ok((self.pcm_residue_frames + frames) / bounds.pcm_divider)
    }

    /// Predicts the DSD-decimated length without unpacking or filtering input.
    pub fn dsd_baseband_frames(&self, bytes: usize) -> Result<usize, EngineError> {
        self.pcm_baseband_frames(self.dsd_decoded_frames(bytes)?)
    }

    /// PCM frames produced by raw DSD decoding, before optional PCM downsampling.
    pub fn dsd_decoded_frames(&self, bytes: usize) -> Result<usize, EngineError> {
        let bounds = self
            .input_bounds
            .filter(|bounds| bounds.dsd_bytes > 0)
            .ok_or_else(|| EngineError::InvalidTopology {
                message: "worker pool has no raw DSD input configuration".into(),
            })?;
        if bytes > bounds.dsd_bytes {
            return Err(EngineError::InvalidTopology {
                message: "DSD input exceeds worker capacity".into(),
            });
        }
        let alignment = bounds.dsd_divider.div_ceil(8);
        let aligned = (self.dsd_residue_bytes + bytes) / alignment * alignment;
        Ok(aligned * 8 / bounds.dsd_divider)
    }

    /// Rate multiplier from baseband input to output ($2^K$).
    #[inline]
    pub fn rate_multiplier(&self) -> usize {
        self.mult
    }

    /// Total filter group delay in output samples.
    #[inline]
    pub fn total_group_delay_output_samples(&self) -> usize {
        self.group_delay_output_samples
    }

    /// Delay of the convolution stage in cascade-input-rate samples, `B + lead` (0 without one).
    #[inline]
    pub fn convolution_latency_samples(&self) -> usize {
        self.convolution_latency_samples
    }

    /// Delay of the S2 external channel hooks in cascade-input-rate samples (0.0 without one).
    #[inline]
    pub fn hook_latency_samples(&self) -> f64 {
        self.hook_latency_samples
    }

    /// Whether any S1 or S2 external hook reported [`Linearity::NonLinear`].
    #[inline]
    pub fn has_nonlinear_hook(&self) -> bool {
        self.has_nonlinear_hook
    }

    /// Phase of the EQ stage, as given at construction or the last `reconfigure`.
    #[inline]
    pub fn eq_phase(&self) -> FilterPhase {
        self.eq_phase
    }

    /// Delay of the EQ stage in EQ-site (cascade-input-rate) samples: `D = (N - 1) / 2 + B`
    /// ([`audigma_dsp::linear_stage_delay_samples`]) for [`FilterPhase::Linear`], 0 for
    /// [`FilterPhase::Minimum`]. Constant for the pool's life: it does not depend on the chain, or on
    /// whether there is one.
    ///
    /// A crossfade ([`EqControls::fading`]) is placed by *output* index: the blend weight at stage
    /// output sample `p` is `(p - start) / F`, and that sample carries the input of EQ-site sample
    /// `p - D`. An embedder that wants the switch on a content boundary, the first EQ-site input
    /// sample `n` that must be heard through the new chain, sets `start = n + D`; the new chain is then
    /// fully in at `n + D + F`. With `start = n` the fade would begin when output sample `n` arrives,
    /// which still carries input `n - D`: the transition would run `D` samples ahead of the content.
    /// A caller that does not care about content boundaries (the daemon's "next tile") needs no shift.
    #[inline]
    pub fn eq_stage_delay(&self) -> usize {
        match self.eq_phase {
            FilterPhase::Minimum => 0,
            FilterPhase::Linear => audigma_dsp::linear_stage_delay_samples(self.cascade_input_rate),
        }
    }

    /// The delay a planned stop drains, in frames of the decimated input, the unit
    /// [`LifecycleController`](crate::LifecycleController) counts its drain in: the stages that delay
    /// by whole blocks of cascade-input samples, the pre-cascade FIR stages (the EQ and the
    /// convolution) and the S2 hooks ahead of the cascade, and the safety limiter after it. The
    /// lifecycle gain runs after decimation and ahead of the SRC, at [`Self::input_baseband_rate`], so
    /// `s` cascade-input samples are `ceil(s * baseband_rate / cascade_input_rate)` of them; `s` is the
    /// sum of the stages ([`Self::eq_stage_delay`], [`Self::convolution_latency_samples`],
    /// [`Self::hook_latency_samples`], [`PipelineLatency::limiter`]), rounded once. A drain adds this
    /// to its base so the faded tail clears every such stage before the pool is rebuilt.
    ///
    /// Deliberately the stages' delay only, not their impulse response lengths: that is the time the
    /// faded signal needs to reach the output. The IR's own ringing after the fade (up to 2 s) is cut
    /// when the pool is rebuilt, because waiting that long on every stop or rate switch costs more than
    /// cutting a tail that has been fading and decaying already. A stage that delays by whole blocks
    /// belongs in this sum.
    pub fn stage_drain_frames(&self) -> usize {
        let samples = (self.eq_stage_delay()
            + self.convolution_latency_samples
            + self.limiter_delay_blocks()) as u64;
        let rate = u64::from(self.input_baseband_rate().get());
        let cascade = u64::from(self.cascade_input_rate.get());
        if self.hook_latency_samples == 0.0 {
            (samples * rate).div_ceil(cascade) as usize
        } else {
            ((samples as f64 + self.hook_latency_samples) * rate as f64 / cascade as f64).ceil()
                as usize
        }
    }

    /// The safety limiter's delay `D` in cascade-input samples; 0 without one.
    fn limiter_delay_blocks(&self) -> usize {
        self.limiter
            .as_ref()
            .map_or(0, |limiter| limiter.delay_blocks)
    }

    /// Whether the pool runs the safety limiter ([`TileProcessorExtras::limiter`]).
    #[inline]
    pub fn has_limiter(&self) -> bool {
        self.limiter.is_some()
    }

    /// The safety limiter's figures for a channel, `None` without a limiter. Cumulative since the
    /// pool was built or last reconfigured (resets keep them). The over counts (`over_blocks`,
    /// `overs`) are the channel's own: where the signal crossed the ceiling. The applied reduction
    /// (`engaged_blocks`, `engagements`, `min_gain`) is the same on every channel, since the
    /// channels are linked. Blocks are cascade-input samples.
    pub fn channel_limiter_stats(&self, channel: usize) -> Option<LimiterStats> {
        self.limiter
            .as_ref()
            .map(|_| self.channel_buffers[channel].limiter_stats.load())
    }

    /// Where the pool delays the signal, per stage group and in total (see [`PipelineLatency`]).
    ///
    /// With `E` the cascade input rate, `m` the cascade multiplier and `R = E * m` the output rate:
    /// input `d` EQ-site samples ([`InputStageDelay`], the PCM or the raw-DSD figure) are `d / E`
    /// seconds and `d * m` output samples; the convolution's `B + lead` samples are `(B + lead) / E`
    /// and `(B + lead) * m`; the S2 hooks' delay is `h / E` and `h * m`; the cascade's group delay
    /// `g` output samples is `g / R`. The DC blocker and the loudness bank are IIR and count as
    /// zero, and so does a minimum-phase EQ; a linear-phase one delays by `D` samples
    /// ([`Self::eq_stage_delay`]), `D / E` seconds and `D * m` output samples. The safety limiter
    /// delays by its `K + A + 1` blocks (cascade-input samples), exactly `(K + A + 1) * m` output
    /// samples.
    ///
    /// # Errors
    /// If `raw_dsd_input` is set and the pool does not decode raw DSD.
    pub fn latency(&self, raw_dsd_input: bool) -> Result<PipelineLatency, EngineError> {
        let input_samples = if raw_dsd_input {
            self.input_stage_delay
                .dsd
                .ok_or_else(|| EngineError::InvalidTopology {
                    message: "worker pool has no raw DSD input configuration".into(),
                })?
        } else {
            self.input_stage_delay.pcm
        };
        let rate = f64::from(self.cascade_input_rate.get());
        let mult = self.mult as f64;
        let at_cascade_input = |samples: f64| StageDelay {
            seconds: samples / rate,
            output_samples: samples * mult,
        };
        let input = at_cascade_input(input_samples);
        let eq = at_cascade_input(self.eq_stage_delay() as f64);
        let convolution = at_cascade_input(self.convolution_latency_samples as f64);
        let hooks = at_cascade_input(self.hook_latency_samples);
        let cascade = StageDelay {
            seconds: self.group_delay_output_samples as f64 / (rate * mult),
            output_samples: self.group_delay_output_samples as f64,
        };
        let limiter = at_cascade_input(self.limiter_delay_blocks() as f64);
        let total = StageDelay {
            seconds: input.seconds
                + eq.seconds
                + convolution.seconds
                + hooks.seconds
                + cascade.seconds
                + limiter.seconds,
            output_samples: input.output_samples
                + eq.output_samples
                + convolution.output_samples
                + hooks.output_samples
                + cascade.output_samples
                + limiter.output_samples,
        };
        Ok(PipelineLatency {
            input,
            eq,
            convolution,
            hooks,
            cascade,
            limiter,
            total,
        })
    }

    /// How far the input stage delays an input frame, in cascade-input-rate samples (the EQ site):
    /// see [`InputStageDelay`] for the convention. A caller places an EQ change relative to an
    /// input frame with it. Zero for a pool without an input stage.
    #[inline]
    pub fn input_stage_delay(&self) -> InputStageDelay {
        self.input_stage_delay
    }

    /// Rate of the site ahead of the cascade: the rate the EQ chain must be compiled for.
    #[inline]
    pub fn cascade_input_rate(&self) -> PcmRateHz {
        self.cascade_input_rate
    }

    /// Rate of the decimated input, ahead of the SRC: the rate the crossfeed stage runs at and the
    /// [`CrossfeedControls`](crate::crossfeed_slew::CrossfeedControls) must be designed for
    /// ([`crate::PipelineTopology::baseband_rate`]).
    /// The SRC's input rate with an SRC, else [`cascade_input_rate`](Self::cascade_input_rate).
    #[inline]
    pub fn input_baseband_rate(&self) -> PcmRateHz {
        match self.input_config.map(|config| config.resampling) {
            Some(
                InputResampling::Rational { input_rate, .. }
                | InputResampling::Adaptive { input_rate, .. },
            ) => input_rate,
            _ => self.cascade_input_rate,
        }
    }

    /// Length in EQ-site samples of the crossfade between two EQ chains at this pool's cascade input
    /// rate ([`audigma_dsp::eq_fade_samples`]): the `F` of [`EqControls`].
    #[inline]
    pub fn eq_fade_samples(&self) -> usize {
        audigma_dsp::eq_fade_samples(self.cascade_input_rate)
    }

    /// Cumulative overload count across all channels.
    #[inline]
    pub fn total_overload_count(&self) -> u64 {
        self.channel_buffers
            .iter()
            .map(|b| b.overload_count.load(Ordering::Relaxed))
            .sum()
    }

    /// Overload count for a specific channel.
    #[inline]
    pub fn channel_overload_count(&self, channel: usize) -> u64 {
        self.channel_buffers[channel]
            .overload_count
            .load(Ordering::Relaxed)
    }

    fn ensure_ready(&self) -> Result<(), EngineError> {
        if let Some(channel) = self.failed_worker {
            return Err(EngineError::WorkerThread {
                channel,
                reason: format!("worker thread {channel} terminated unexpectedly"),
            });
        }
        Ok(())
    }

    fn dispatch_command(&mut self, cmd: u32, frames: usize) -> Result<(), EngineError> {
        self.ensure_ready()?;
        self.last_pcm_written = !(self
            .limiter
            .as_ref()
            .is_some_and(|limiter| limiter.input_limit_dbfs.is_some())
            && matches!(cmd, CMD_DSD | CMD_INPUT_PCM | CMD_INPUT_DSD));
        let timed = matches!(
            cmd,
            CMD_PCM
                | CMD_DSD
                | CMD_INPUT_PCM
                | CMD_INPUT_DSD
                | CMD_INPUT_PCM_INTERP
                | CMD_INPUT_DSD_INTERP
        );
        if self.inline {
            // The guard restores the caller's FP environment on return.
            let _ftz = ScopedFtzDaz::new();
            let t0 = timed.then(Instant::now);
            let (result, output_frames) = run_channels(&mut self.inline_states, cmd, frames);
            if let Some(t0) = t0 {
                let ns = t0.elapsed().as_nanos() as u64;
                self.timings.record_worker(0, ns);
                self.timings.record_dispatch(ns);
            }
            self.last_frames = if result.is_ok() { output_frames } else { 0 };
            return result;
        }
        let next_gen = self.current_generation.wrapping_add(1);
        let dispatch_start = timed.then(Instant::now);

        for slot in &self.slots {
            slot.sync.input_len.store(frames, Ordering::Relaxed);
            slot.sync.command.store(cmd, Ordering::Relaxed);
            slot.sync
                .target_generation
                .store(next_gen, Ordering::Release);
            self.waiter.wake_one(&slot.sync.target_generation);
        }

        let coordinator_spin_limit = if self.coordinator_spin {
            WORKER_SPIN_ITERATIONS
        } else {
            0
        };
        let mut failed_worker = None;
        for (ch, slot) in self.slots.iter().enumerate() {
            let mut spins = 0;
            while slot.sync.completed_generation.load(Ordering::Acquire) != next_gen
                && spins < coordinator_spin_limit
            {
                core::hint::spin_loop();
                spins += 1;
            }
            while slot.sync.completed_generation.load(Ordering::Acquire) != next_gen {
                if self.thread_handles[ch].is_finished() {
                    failed_worker.get_or_insert(ch);
                    break;
                }
                self.waiter
                    .wait(&slot.sync.completed_generation, self.current_generation);
            }
        }

        self.current_generation = next_gen;
        if let Some(start) = dispatch_start
            && failed_worker.is_none()
        {
            self.timings
                .record_dispatch(start.elapsed().as_nanos() as u64);
        }
        if failed_worker.is_some() {
            // Reclaim shared buffers only after all surviving workers have
            // completed, and reject later dispatches before publishing controls.
            self.failed_worker = failed_worker;
            self.last_frames = 0;
            return self.ensure_ready();
        }

        let mut first_error = None;
        for slot in &self.slots {
            if slot.sync.has_error.load(Ordering::Acquire) {
                slot.sync.has_error.store(false, Ordering::Release);
                if let Some(err) = slot.error.lock().unwrap().take() {
                    first_error.get_or_insert(err);
                }
            }
        }

        let output_frames = self.slots[0].sync.output_len.load(Ordering::Relaxed);
        let aligned = self
            .slots
            .iter()
            .all(|slot| slot.sync.output_len.load(Ordering::Relaxed) == output_frames);
        self.last_frames = if aligned { output_frames } else { 0 };
        if let Some(err) = first_error {
            return Err(err);
        }
        if !aligned {
            return Err(EngineError::Pipeline(
                "channel workers produced different frame counts".into(),
            ));
        }
        Ok(())
    }

    /// Processes one multi-channel tile through the half-band FIR cascade only (PCM output).
    /// Takes no controls, so no EQ runs (the DC blocker of DSD targets still does).
    pub fn process_tile_pcm(&mut self, inputs: &[&[f64]]) -> Result<(), EngineError> {
        self.ensure_ready()?;
        if inputs.len() != self.channel_buffers.len() {
            return Err(EngineError::Pipeline(format!(
                "ChannelWorkerPool channel count mismatch: expected {}, got {}",
                self.channel_buffers.len(),
                inputs.len()
            )));
        }
        if inputs.is_empty() {
            return Ok(());
        }
        let frames = inputs[0].len();
        for (i, in_ch) in inputs.iter().enumerate() {
            if in_ch.len() != frames {
                return Err(EngineError::Pipeline(format!(
                    "ChannelWorkerPool input channel {i} length {} differs from channel 0 length {frames}",
                    in_ch.len()
                )));
            }
            if frames > self.tile_baseband_frames {
                return Err(EngineError::Pipeline(format!(
                    "ChannelWorkerPool input frames {frames} exceeds capacity {}",
                    self.tile_baseband_frames
                )));
            }
            unsafe {
                let buf = &mut *self.channel_buffers[i].in_buf.get();
                buf[..frames].copy_from_slice(in_ch);
            }
        }

        if let Some(limiter) = &self.limiter {
            limiter.set_ceiling(0.0);
        }
        self.dispatch_command(CMD_PCM, frames)
    }

    /// Processes one multi-channel tile through the half-band cascade and CRFB modulator (DSD output).
    /// Takes no controls, so no EQ runs.
    pub fn process_tile_dsd(&mut self, inputs: &[&[f64]]) -> Result<(), EngineError> {
        self.ensure_ready()?;
        if inputs.len() != self.channel_buffers.len() {
            return Err(EngineError::Pipeline(format!(
                "ChannelWorkerPool channel count mismatch: expected {}, got {}",
                self.channel_buffers.len(),
                inputs.len()
            )));
        }
        if inputs.is_empty() {
            return Ok(());
        }
        let frames = inputs[0].len();
        for (i, in_ch) in inputs.iter().enumerate() {
            if in_ch.len() != frames {
                return Err(EngineError::Pipeline(format!(
                    "ChannelWorkerPool input channel {i} length {} differs from channel 0 length {frames}",
                    in_ch.len()
                )));
            }
            if frames > self.tile_baseband_frames {
                return Err(EngineError::Pipeline(format!(
                    "ChannelWorkerPool input frames {frames} exceeds capacity {}",
                    self.tile_baseband_frames
                )));
            }
            unsafe {
                let buf = &mut *self.channel_buffers[i].in_buf.get();
                buf[..frames].copy_from_slice(in_ch);
            }
        }

        if let Some(limiter) = &self.limiter {
            limiter.set_ceiling(0.0);
        }
        self.dispatch_command(CMD_DSD, frames)
    }

    fn validate_input_channels<T>(
        &self,
        inputs: &[&[T]],
        capacity: usize,
    ) -> Result<usize, EngineError> {
        if inputs.len() != self.channel_buffers.len() {
            return Err(EngineError::Pipeline(
                "input DSP channel count mismatch".into(),
            ));
        }
        let frames = inputs[0].len();
        if frames > capacity || inputs.iter().any(|input| input.len() != frames) {
            return Err(EngineError::Pipeline(
                "input DSP channel lengths differ or exceed capacity".into(),
            ));
        }
        Ok(frames)
    }

    fn publish_input_controls(
        &self,
        controls: InputTileControls<'_>,
        frames: usize,
    ) -> Result<(), EngineError> {
        let config = self
            .input_config
            .ok_or_else(|| EngineError::InvalidTopology {
                message: "worker pool has no input DSP configuration".into(),
            })?;
        if controls.frame_gains.len() != frames {
            return Err(EngineError::Pipeline(
                "input DSP lifecycle frame count mismatch".into(),
            ));
        }
        config.validate_controls(controls)?;
        let incoming = controls.eq.fade.and_then(|fade| fade.incoming);
        for chain in [controls.eq.current, incoming].into_iter().flatten() {
            if chain.channel_count() != self.channels() || chain.rate() != self.cascade_input_rate {
                return Err(EngineError::Pipeline(format!(
                    "EQ chain compiled for {} channels at {} Hz; the pool runs {} channels at {} Hz",
                    chain.channel_count(),
                    chain.rate().get(),
                    self.channels(),
                    self.cascade_input_rate.get()
                )));
            }
            if chain.phase() != self.eq_phase {
                return Err(EngineError::Pipeline(format!(
                    "EQ chain compiled for {:?} phase; the pool's EQ runs {:?} phase",
                    chain.phase(),
                    self.eq_phase
                )));
            }
        }
        if let Some(crossfeed) = controls.crossfeed {
            if self.channels() != 2 {
                return Err(EngineError::Pipeline(format!(
                    "crossfeed needs 2 channels; the pool runs {}",
                    self.channels()
                )));
            }
            if crossfeed.rate != self.input_baseband_rate() {
                return Err(EngineError::Pipeline(format!(
                    "crossfeed designed for {} Hz; the pool's decimated input runs at {} Hz",
                    crossfeed.rate.get(),
                    self.input_baseband_rate().get()
                )));
            }
        }
        if !controls.dsd_safety_margin_db.is_finite() {
            return Err(EngineError::Pipeline(format!(
                "DSD safety margin {} dB is not finite",
                controls.dsd_safety_margin_db
            )));
        }
        // The synchronous dispatch API guarantees the previous job is complete.
        unsafe { self.input_controls.as_ref().unwrap().publish(controls) };
        if let Some(limiter) = &self.limiter {
            limiter.set_ceiling(controls.dsd_safety_margin_db);
        }
        Ok(())
    }

    /// Dispatches an input command whose controls were just published, then retires the
    /// borrowed EQ chain: every worker has completed (or ended) when the dispatch returns.
    fn dispatch_input(&mut self, cmd: u32, len: usize) -> Result<(), EngineError> {
        let result = self.dispatch_command(cmd, len);
        // SAFETY: `dispatch_command` returns only after every worker completed or ended.
        unsafe { self.input_controls.as_ref().unwrap().retire() };
        result
    }

    /// Processes raw PCM through decimation (on the calling thread), lifecycle gain, SRC, the EQ chain of
    /// `controls.eq` and output DSP in one dispatch. Returns the common post-SRC frame count.
    /// The workers borrow the chain only for this call; a chain compiled for another channel
    /// count or rate than the pool's is rejected before dispatch.
    /// Dispatched input advances residue even if output modulation fails; input
    /// stage errors require a full reset before continuing.
    pub fn process_input_pcm(
        &mut self,
        inputs: &[&[f64]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.process_input_pcm_cmd(CMD_INPUT_PCM, inputs, controls)
    }

    /// Like [`process_input_pcm`](Self::process_input_pcm) but stops after the
    /// interpolation cascade: DSD targets are not modulated and `channel_pcm`
    /// holds the cascade output. Used to measure true peaks before pass 2.
    pub fn process_input_pcm_interpolated(
        &mut self,
        inputs: &[&[f64]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.process_input_pcm_cmd(CMD_INPUT_PCM_INTERP, inputs, controls)
    }

    /// Decimates every channel's `inputs` on the calling thread, straight into the workers' input
    /// buffers (idle at the barrier), and checks each against the predicted `baseband_frames`.
    ///
    /// Subnormals are flushed for the span: the caller's thread is a DSP thread too (`Design.md
    /// §4.1`), and the guard restores its floating-point environment on return. A channel that
    /// fails leaves the decimators partly advanced, which is the same "full reset required"
    /// state an input-stage error left before decimation moved off the workers.
    fn decimate_inputs<T>(
        &mut self,
        inputs: &[&[T]],
        baseband_frames: usize,
        controls: &InputTileControls<'_>,
        decimate: impl Fn(&mut ChannelInputDecimator, &[T], &mut [f64]) -> Result<usize, EngineError>,
    ) -> Result<(), EngineError> {
        let _ftz = ScopedFtzDaz::new();
        for ((decimator, buffers), input) in self
            .input_decimators
            .iter_mut()
            .zip(&self.channel_buffers)
            .zip(inputs)
        {
            // SAFETY: every worker has completed the preceding dispatch, so the coordinator owns
            // the buffer until the next dispatch publishes.
            let out = unsafe { &mut *buffers.in_buf.get() };
            if decimate(decimator, input, out)? != baseband_frames {
                return Err(EngineError::InvalidTopology {
                    message: "channel worker's decimation residue lost alignment".into(),
                });
            }
        }
        match controls.crossfeed.as_ref() {
            Some(crossfeed) => {
                // SAFETY: as above; the two channels' buffers are distinct allocations, and the
                // control check guarantees exactly two channels.
                let left = unsafe { &mut *self.channel_buffers[0].in_buf.get() };
                let right = unsafe { &mut *self.channel_buffers[1].in_buf.get() };
                let (left, right) = (&mut left[..baseband_frames], &mut right[..baseband_frames]);
                crossfeed.process(&mut self.crossfeed_state, left, right);
            }
            None => self.crossfeed_state.reset(),
        }
        let rate = self.input_baseband_rate();
        if baseband_frames > 0
            && let Some(stage) = self.frame_hook.as_mut()
        {
            let channels = self.channel_buffers.len();
            let ctx = HookCtx {
                rate,
                offset: 0,
                total: baseband_frames,
                gain: controls.gain,
                gain_frames: baseband_frames,
                controls: controls.hook.s1,
            };
            let mut run_hook = |slices: &mut [&mut [f64]]| {
                for ch in slices.iter_mut() {
                    for s in ch.iter_mut() {
                        if !s.is_finite() {
                            *s = 0.0;
                        }
                    }
                }
                stage.hook.process(slices, &ctx);
                if let Some(trim) = stage.trim {
                    for ch in slices.iter_mut() {
                        for s in ch.iter_mut() {
                            *s *= trim;
                        }
                    }
                }
            };
            if channels <= 16 {
                let mut stack: [&mut [f64]; 16] = Default::default();
                for (slot, buffers) in stack[..channels].iter_mut().zip(&self.channel_buffers) {
                    // SAFETY: workers are idle at the barrier; each channel buffer is distinct.
                    *slot = &mut unsafe { &mut *buffers.in_buf.get() }[..baseband_frames];
                }
                run_hook(&mut stack[..channels]);
            } else {
                let mut vec_slices: Vec<&mut [f64]> = self
                    .channel_buffers
                    .iter()
                    .map(|buffers| &mut unsafe { &mut *buffers.in_buf.get() }[..baseband_frames])
                    .collect();
                run_hook(&mut vec_slices);
            }
        }
        Ok(())
    }

    /// Runs `decimated` (the caller-side decimation) and dispatches `cmd` over its result.
    /// `advance` moves the residue counters once the decimators have run, whether or not the
    /// dispatch then succeeds.
    fn decimate_and_dispatch<T>(
        &mut self,
        cmd: u32,
        inputs: &[&[T]],
        baseband_frames: usize,
        controls: InputTileControls<'_>,
        decimate: impl Fn(&mut ChannelInputDecimator, &[T], &mut [f64]) -> Result<usize, EngineError>,
        advance: impl FnOnce(&mut Self),
    ) -> Result<usize, EngineError> {
        struct RetireOnDrop {
            controls: Arc<InputControlBuffer>,
            armed: bool,
        }
        impl Drop for RetireOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    // SAFETY: workers have not been dispatched yet.
                    unsafe { self.controls.retire() };
                }
            }
        }

        let decimated = {
            let mut guard = RetireOnDrop {
                controls: Arc::clone(self.input_controls.as_ref().unwrap()),
                armed: true,
            };
            let res = self.decimate_inputs(inputs, baseband_frames, &controls, decimate);
            if res.is_ok() {
                guard.armed = false;
            }
            res
        };
        advance(self);
        decimated?;
        self.dispatch_input(cmd, baseband_frames)?;
        Ok(self.last_frames)
    }

    fn process_input_pcm_cmd(
        &mut self,
        cmd: u32,
        inputs: &[&[f64]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.ensure_ready()?;
        let frames = self.validate_input_channels(inputs, self.input_frame_capacity())?;
        let baseband_frames = self.pcm_baseband_frames(frames)?;
        self.publish_input_controls(controls, baseband_frames)?;
        let divider = self.input_bounds.unwrap().pcm_divider;
        self.decimate_and_dispatch(
            cmd,
            inputs,
            baseband_frames,
            controls,
            |decimator, input, out| decimator.process_pcm(input, out),
            |pool| pool.pcm_residue_frames = (pool.pcm_residue_frames + frames) % divider,
        )
    }

    /// Processes raw MSB-first DSD through unpacking/decimation, lifecycle gain,
    /// SRC, and output DSP in one dispatch. The unpacking and decimation run on the calling
    /// thread; incomplete decimation groups are retained per channel, not discarded or padded
    /// at block boundaries.
    /// Dispatched input advances residue even if output modulation fails; input
    /// stage errors require a full reset before continuing.
    pub fn process_input_dsd(
        &mut self,
        inputs: &[&[u8]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.process_input_dsd_cmd(CMD_INPUT_DSD, inputs, controls)
    }

    /// Like [`process_input_dsd`](Self::process_input_dsd) but stops after the
    /// interpolation cascade (no modulation); `channel_pcm` holds the result.
    pub fn process_input_dsd_interpolated(
        &mut self,
        inputs: &[&[u8]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.process_input_dsd_cmd(CMD_INPUT_DSD_INTERP, inputs, controls)
    }

    fn process_input_dsd_cmd(
        &mut self,
        cmd: u32,
        inputs: &[&[u8]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.ensure_ready()?;
        let bytes = self.validate_input_channels(inputs, self.input_dsd_byte_capacity())?;
        let decoded_frames = self.dsd_decoded_frames(bytes)?;
        let baseband_frames = self.dsd_baseband_frames(bytes)?;
        self.publish_input_controls(controls, baseband_frames)?;
        let bounds = self.input_bounds.unwrap();
        self.decimate_and_dispatch(
            cmd,
            inputs,
            baseband_frames,
            controls,
            |decimator, input, out| decimator.process_dsd(input, out),
            |pool| {
                pool.pcm_residue_frames =
                    (pool.pcm_residue_frames + decoded_frames) % bounds.pcm_divider;
                pool.dsd_residue_bytes =
                    (pool.dsd_residue_bytes + bytes) % bounds.dsd_divider.div_ceil(8);
            },
        )
    }

    /// Returns the interpolated PCM output slice for a given channel from the last processed tile:
    /// the cascade output, through the limiter when the pool has one (but never on an
    /// `_interpolated` dispatch, which bypasses it). Empty after a modulating dispatch of a pool
    /// with a limiter: its modulator reads the limiter's delay line, so the PCM buffer is not
    /// written.
    #[inline]
    pub fn channel_pcm(&self, channel: usize) -> &[f64] {
        let out_len = if self.last_pcm_written {
            self.last_frames * self.mult
        } else {
            0
        };
        unsafe {
            let buf = &*self.channel_buffers[channel].pcm_out_buf.get();
            &buf[..out_len]
        }
    }

    /// Returns the 1-bit packed DSD output byte slice for a given channel from the last processed tile.
    #[inline]
    pub fn channel_dsd(&self, channel: usize) -> &[u8] {
        let out_bytes = (self.last_frames * self.mult) / 8;
        unsafe {
            let buf = &*self.channel_buffers[channel].dsd_out_buf.get();
            &buf[..out_bytes]
        }
    }

    /// Resets input residue, SRC phase, filter delay lines, and modulators together.
    pub fn reset(&mut self) -> Result<(), EngineError> {
        self.dispatch_command(CMD_RESET, 0)?;
        for decimator in &mut self.input_decimators {
            decimator.reset();
        }
        self.crossfeed_state.reset();
        if let Some(stage) = &mut self.frame_hook {
            stage.hook.reset();
        }
        self.pcm_residue_frames = 0;
        self.dsd_residue_bytes = 0;
        Ok(())
    }

    /// Reprimes output DSP after idle without discarding queued input residue or
    /// changing the input SRC phase. This preserves the live idle-resume contract.
    pub fn reset_output(&mut self) -> Result<(), EngineError> {
        self.dispatch_command(CMD_RESET_OUTPUT, 0)
    }
}

impl Drop for ChannelWorkerPool {
    fn drop(&mut self) {
        let next_gen = self.current_generation.wrapping_add(1);
        for slot in &self.slots {
            slot.sync.command.store(CMD_STOP, Ordering::Release);
            slot.sync
                .target_generation
                .store(next_gen, Ordering::Release);
            self.waiter.wake_one(&slot.sync.target_generation);
        }
        for handle in self.thread_handles.drain(..) {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod linear_eq_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    #[test]
    fn test_dsd_subtile_errors_preserve_whole_tile_state() {
        for stages in [0, 1, 2, 3, 9] {
            let mult = 1 << stages;
            let subtile_frames = 32;
            for order in [5, 7] {
                for policy in [OverloadPolicy::Error, OverloadPolicy::MuteRecover] {
                    let mut whole = HalfBandCascade::new(
                        FilterPhase::Linear,
                        AppliedApodization::Off,
                        stages,
                        97,
                    );
                    let mut tiled = HalfBandCascade::new(
                        FilterPhase::Linear,
                        AppliedApodization::Off,
                        stages,
                        subtile_frames,
                    );
                    let mut expected_mod = Modulator::new(
                        order,
                        ModulatorNtf::Reference,
                        DsdBitRateHz::DSD512,
                        DitherType::Tpdf,
                        policy,
                    )
                    .unwrap();
                    let mut actual_mod = expected_mod.clone();
                    let mut expected_pcm = vec![0.0; 97 * mult];
                    let mut actual_pcm = expected_pcm.clone();
                    let mut expected_dsd = vec![0xa5; 97 * mult / 8];
                    let mut actual_dsd = expected_dsd.clone();
                    for (frames, amplitude) in
                        [(96, 0.0), (96, 5.0), (97, 0.0), (96, f64::NAN), (96, 0.0)]
                    {
                        let input = vec![amplitude; frames];
                        let expected_pcm = &mut expected_pcm[..frames * mult];
                        let actual_pcm = &mut actual_pcm[..frames * mult];
                        let expected_dsd = &mut expected_dsd[..frames * mult / 8];
                        let actual_dsd = &mut actual_dsd[..frames * mult / 8];
                        whole.process_tile(&input, expected_pcm).unwrap();
                        let expected = expected_mod.process_tile_bytes(expected_pcm, expected_dsd);
                        let actual = DsdTile::new(
                            &mut tiled,
                            &mut actual_mod,
                            &mut PreCascade::new(
                                0,
                                PcmRateHz::PCM_44100,
                                FilterPhase::Minimum,
                                false,
                                subtile_frames,
                                None,
                                None,
                            ),
                            None,
                            TileControls::none(),
                            &input,
                            actual_pcm,
                            actual_dsd,
                            subtile_frames,
                        )
                        .run();
                        match (expected, actual) {
                            (Ok(()), Ok(())) => {}
                            (Err(e), Err(EngineError::Modulator(a))) => {
                                // NaNs are not PartialEq, so compare diagnostic text and
                                // the exact persisted state/dither progression separately.
                                assert_eq!(format!("{a:?}"), format!("{e:?}"));
                            }
                            (e, a) => panic!("error mismatch: {e:?} vs {a:?}"),
                        }
                        for (a, e) in actual_pcm.iter().zip(expected_pcm) {
                            assert_eq!(a.to_bits(), e.to_bits());
                        }
                        assert_eq!(actual_dsd, expected_dsd);
                        assert_eq!(actual_mod.overload_count(), expected_mod.overload_count());
                        for (a, e) in actual_mod
                            .state_slice()
                            .iter()
                            .zip(expected_mod.state_slice())
                        {
                            assert_eq!(a.to_bits(), e.to_bits());
                        }
                    }
                    // Remove the NaN-contaminated FIR history without reseeding
                    // dither, and verify the PRNG continuation after error paths.
                    whole.reset();
                    tiled.reset();
                    expected_mod.reset();
                    actual_mod.reset();
                    let input = [0.0; 96];
                    whole
                        .process_tile(&input, &mut expected_pcm[..96 * mult])
                        .unwrap();
                    expected_mod
                        .process_tile_bytes(
                            &expected_pcm[..96 * mult],
                            &mut expected_dsd[..96 * mult / 8],
                        )
                        .unwrap();
                    DsdTile::new(
                        &mut tiled,
                        &mut actual_mod,
                        &mut PreCascade::new(
                            0,
                            PcmRateHz::PCM_44100,
                            FilterPhase::Minimum,
                            false,
                            subtile_frames,
                            None,
                            None,
                        ),
                        None,
                        TileControls::none(),
                        &input,
                        &mut actual_pcm[..96 * mult],
                        &mut actual_dsd[..96 * mult / 8],
                        subtile_frames,
                    )
                    .run()
                    .unwrap();
                    assert_eq!(&actual_dsd[..96 * mult / 8], &expected_dsd[..96 * mult / 8]);
                }
            }
        }
    }

    /// Two DSD channels on the calling thread, with an input stage.
    fn inline_pair() -> ChannelWorkerPool {
        ChannelWorkerPool::new_with_input(
            2,
            FilterPhase::Linear,
            AppliedApodization::Off,
            6,
            PcmRateHz::PCM_44100,
            64,
            Some(TargetDsdConfig {
                bit_rate: DsdBitRateHz::DSD64,
                modulator_order: 5,
                modulator_ntf: ModulatorNtf::Reference,
                dither: DitherType::Tpdf,
                overload_policy: OverloadPolicy::MuteRecover,
                seed_base: 7,
            }),
            Some(InputDspConfig {
                pcm_decimation_stages: 0,
                dsd: None,
                resampling: InputResampling::None,
            }),
            Some(WorkerSetup {
                workers: Some(0),
                ..WorkerSetup::default()
            }),
            TileProcessorExtras::default(),
        )
        .unwrap()
    }

    #[test]
    fn an_input_stage_error_leaves_the_other_channel_running() {
        let gains = [FrameGain::Preserve; 64];
        let input: Vec<f64> = (0..64).map(|i| 0.3 * (i as f64 * 0.1).sin()).collect();
        let dispatch = |pool: &mut ChannelWorkerPool| {
            let controls = InputTileControls {
                frame_gains: &gains,
                gain: GainRamp::constant(1.0),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness: None,
                crossfeed: None,
                hook: HookControls::none(),
                dsd_safety_margin_db: 0.0,
            };
            pool.process_input_pcm(&[&input, &input], controls)
        };
        let mut healthy = inline_pair();
        dispatch(&mut healthy).unwrap();
        for failing in [0, 1] {
            let mut pool = inline_pair();
            pool.inline_states[failing].input_processor = None;
            assert!(matches!(
                dispatch(&mut pool),
                Err(EngineError::InvalidTopology { .. })
            ));
            let state = |pool: &ChannelWorkerPool, channel: usize| {
                let modulator = pool.inline_states[channel].modulator.as_ref().unwrap();
                modulator.state_slice().to_vec()
            };
            assert_eq!(state(&pool, 1 - failing), state(&healthy, 1 - failing));
            assert!(state(&pool, failing).iter().all(|x| *x == 0.0));
        }
    }

    #[test]
    fn the_first_channels_error_is_reported() {
        let mut pool = inline_pair();
        for (state, capacity) in pool.inline_states.iter_mut().zip([1, 2]) {
            state.cascade =
                HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, 6, capacity);
        }
        let input = [0.1; 64];
        let error = pool.process_tile_dsd(&[&input, &input]).unwrap_err();
        let first = pool.inline_states[0]
            .cascade
            .process_tile(&input, &mut [0.0; 64 * 64])
            .unwrap_err();
        assert_eq!(
            format!("{error:?}"),
            format!("{:?}", EngineError::from(first))
        );
    }

    #[test]
    fn test_zero_tile_capacity_is_rejected() {
        assert!(matches!(
            ChannelWorkerPool::new(
                1,
                FilterPhase::Linear,
                AppliedApodization::Off,
                9,
                PcmRateHz::PCM_44100,
                0,
                None,
                None
            ),
            Err(EngineError::InvalidTopology { .. })
        ));
    }

    #[test]
    fn test_worker_pool_bit_exact_with_sequential() {
        const CHANNELS: usize = 2;
        const STAGES: usize = 6; // 64x upsampling
        const FRAMES: usize = 256;
        const BIT_RATE: DsdBitRateHz = DsdBitRateHz::DSD64;

        let dsd_cfg = TargetDsdConfig {
            bit_rate: BIT_RATE,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::MuteRecover,
            seed_base: 12345,
        };

        let mut pool = ChannelWorkerPool::new(
            CHANNELS,
            FilterPhase::Linear,
            AppliedApodization::Off,
            STAGES,
            PcmRateHz(BIT_RATE.get() >> STAGES),
            FRAMES,
            Some(dsd_cfg.clone()),
            None,
        )
        .expect("worker pool creation failed");

        // Sequential reference
        let mut seq_cascade_l =
            HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, STAGES, FRAMES);
        let mut seq_cascade_r =
            HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, STAGES, FRAMES);
        let mut seq_mod_l = Modulator::new(
            dsd_cfg.modulator_order,
            dsd_cfg.modulator_ntf,
            BIT_RATE,
            dsd_cfg.dither,
            dsd_cfg.overload_policy,
        )
        .unwrap();
        seq_mod_l.set_dither_seed(12345);
        let mut seq_mod_r = Modulator::new(
            dsd_cfg.modulator_order,
            dsd_cfg.modulator_ntf,
            BIT_RATE,
            dsd_cfg.dither,
            dsd_cfg.overload_policy,
        )
        .unwrap();
        seq_mod_r.set_dither_seed(12346);
        // The pool removes DC ahead of the cascade on DSD targets.
        let baseband_hz = BIT_RATE.get() as f64 / (1usize << STAGES) as f64;
        let mut seq_dc_l = DcBlocker::production(baseband_hz);
        let mut seq_dc_r = DcBlocker::production(baseband_hz);
        let mut dc_left = vec![0.0f64; FRAMES];
        let mut dc_right = vec![0.0f64; FRAMES];

        // Generate synthetic stereo signal
        let mut left = vec![0.0f64; FRAMES];
        let mut right = vec![0.0f64; FRAMES];
        for i in 0..FRAMES {
            left[i] = 0.5 * (2.0 * PI * 1000.0 * (i as f64 / 44100.0)).sin();
            right[i] = 0.4 * (2.0 * PI * 2000.0 * (i as f64 / 44100.0)).sin();
        }

        let mult = pool.rate_multiplier();
        let req_out = FRAMES * mult;
        let mut seq_pcm_l = vec![0.0f64; req_out];
        let mut seq_pcm_r = vec![0.0f64; req_out];
        let mut seq_dsd_l = vec![0u8; req_out / 8];
        let mut seq_dsd_r = vec![0u8; req_out / 8];

        for _ in 0..10 {
            // Sequential step
            seq_dc_l.process(&left, &mut dc_left);
            seq_dc_r.process(&right, &mut dc_right);
            seq_cascade_l
                .process_tile(&dc_left, &mut seq_pcm_l)
                .unwrap();
            seq_cascade_r
                .process_tile(&dc_right, &mut seq_pcm_r)
                .unwrap();
            seq_mod_l
                .process_tile_bytes(&seq_pcm_l, &mut seq_dsd_l)
                .unwrap();
            seq_mod_r
                .process_tile_bytes(&seq_pcm_r, &mut seq_dsd_r)
                .unwrap();

            // Parallel worker pool step
            pool.process_tile_dsd(&[&left, &right]).unwrap();
            let pool_pcm_l = pool.channel_pcm(0);
            let pool_pcm_r = pool.channel_pcm(1);
            let pool_dsd_l = pool.channel_dsd(0);
            let pool_dsd_r = pool.channel_dsd(1);

            // Verify PCM bit-exact equivalence
            assert_eq!(seq_pcm_l.as_slice(), pool_pcm_l);
            assert_eq!(seq_pcm_r.as_slice(), pool_pcm_r);

            // Verify DSD bit-exact equivalence
            assert_eq!(seq_dsd_l.as_slice(), pool_dsd_l);
            assert_eq!(seq_dsd_r.as_slice(), pool_dsd_r);
        }
    }

    #[test]
    fn test_worker_pool_dsd7_bit_exact() {
        const CHANNELS: usize = 2;
        const STAGES: usize = 7; // 128x upsampling -> DSD128
        const FRAMES: usize = 256;
        const BIT_RATE: DsdBitRateHz = DsdBitRateHz::DSD128;

        let dsd_cfg = TargetDsdConfig {
            bit_rate: BIT_RATE,
            modulator_order: 7,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::MuteRecover,
            seed_base: 98765,
        };

        let mut pool = ChannelWorkerPool::new(
            CHANNELS,
            FilterPhase::Linear,
            AppliedApodization::Off,
            STAGES,
            PcmRateHz(BIT_RATE.get() >> STAGES),
            FRAMES,
            Some(dsd_cfg.clone()),
            None,
        )
        .expect("worker pool creation failed");

        let mut seq_cascade_l =
            HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, STAGES, FRAMES);
        let mut seq_cascade_r =
            HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, STAGES, FRAMES);
        let mut seq_mod_l = Modulator::new(
            dsd_cfg.modulator_order,
            dsd_cfg.modulator_ntf,
            BIT_RATE,
            dsd_cfg.dither,
            dsd_cfg.overload_policy,
        )
        .unwrap();
        seq_mod_l.set_dither_seed(98765);
        let mut seq_mod_r = Modulator::new(
            dsd_cfg.modulator_order,
            dsd_cfg.modulator_ntf,
            BIT_RATE,
            dsd_cfg.dither,
            dsd_cfg.overload_policy,
        )
        .unwrap();
        seq_mod_r.set_dither_seed(98766);
        // The pool removes DC ahead of the cascade on DSD targets.
        let baseband_hz = BIT_RATE.get() as f64 / (1usize << STAGES) as f64;
        let mut seq_dc_l = DcBlocker::production(baseband_hz);
        let mut seq_dc_r = DcBlocker::production(baseband_hz);
        let mut dc_left = vec![0.0f64; FRAMES];
        let mut dc_right = vec![0.0f64; FRAMES];

        let mut left = vec![0.0f64; FRAMES];
        let mut right = vec![0.0f64; FRAMES];
        for i in 0..FRAMES {
            left[i] = 0.5 * (2.0 * PI * 1000.0 * (i as f64 / 44100.0)).sin();
            right[i] = 0.4 * (2.0 * PI * 2000.0 * (i as f64 / 44100.0)).sin();
        }

        let mult = pool.rate_multiplier();
        let req_out = FRAMES * mult;
        let mut seq_pcm_l = vec![0.0f64; req_out];
        let mut seq_pcm_r = vec![0.0f64; req_out];
        let mut seq_dsd_l = vec![0u8; req_out / 8];
        let mut seq_dsd_r = vec![0u8; req_out / 8];

        for _ in 0..10 {
            seq_dc_l.process(&left, &mut dc_left);
            seq_dc_r.process(&right, &mut dc_right);
            seq_cascade_l
                .process_tile(&dc_left, &mut seq_pcm_l)
                .unwrap();
            seq_cascade_r
                .process_tile(&dc_right, &mut seq_pcm_r)
                .unwrap();
            seq_mod_l
                .process_tile_bytes(&seq_pcm_l, &mut seq_dsd_l)
                .unwrap();
            seq_mod_r
                .process_tile_bytes(&seq_pcm_r, &mut seq_dsd_r)
                .unwrap();

            pool.process_tile_dsd(&[&left, &right]).unwrap();

            let pool_dsd_l = pool.channel_dsd(0);
            let pool_dsd_r = pool.channel_dsd(1);

            assert_eq!(seq_dsd_l.as_slice(), pool_dsd_l);
            assert_eq!(seq_dsd_r.as_slice(), pool_dsd_r);
        }
    }

    #[test]
    fn test_worker_pool_multichannel_5_1_pcm() {
        const CHANNELS: usize = 6;
        const STAGES: usize = 2; // 4x
        const FRAMES: usize = 128;

        let mut pool = ChannelWorkerPool::new(
            CHANNELS,
            FilterPhase::Linear,
            AppliedApodization::Off,
            STAGES,
            PcmRateHz::PCM_44100,
            FRAMES,
            None,
            None,
        )
        .expect("multichannel worker pool failed");

        assert_eq!(pool.channels(), 6);
        assert_eq!(pool.rate_multiplier(), 4);

        let channels_data: Vec<Vec<f64>> = (0..CHANNELS)
            .map(|ch| vec![(ch as f64 + 1.0) * 0.1; FRAMES])
            .collect();
        let input_slices: Vec<&[f64]> = channels_data.iter().map(|v| v.as_slice()).collect();

        pool.process_tile_pcm(&input_slices).unwrap();

        for ch in 0..CHANNELS {
            let pcm = pool.channel_pcm(ch);
            assert_eq!(pcm.len(), FRAMES * 4);
        }
    }

    #[test]
    fn test_worker_pool_reset() {
        const CHANNELS: usize = 2;
        const STAGES: usize = 2;
        const FRAMES: usize = 128;

        let mut pool = ChannelWorkerPool::new(
            CHANNELS,
            FilterPhase::Linear,
            AppliedApodization::Off,
            STAGES,
            PcmRateHz::PCM_44100,
            FRAMES,
            None,
            None,
        )
        .expect("worker pool creation failed");

        let input_a = vec![1.0f64; FRAMES];
        let input_b = vec![1.0f64; FRAMES];

        pool.process_tile_pcm(&[&input_a, &input_b]).unwrap();
        let out_dirty = pool.channel_pcm(0).to_vec();

        pool.reset().unwrap();

        pool.process_tile_pcm(&[&input_a, &input_b]).unwrap();
        let out_reset = pool.channel_pcm(0).to_vec();

        // After reset, processing the exact same initial block must yield the exact same output as the initial clean state
        assert_eq!(out_dirty, out_reset);
    }

    #[test]
    fn test_worker_pool_zero_channels_returns_invalid_topology() {
        let res = ChannelWorkerPool::new(
            0,
            FilterPhase::Linear,
            AppliedApodization::Off,
            2,
            PcmRateHz::PCM_44100,
            128,
            None,
            None,
        );
        match res {
            Err(EngineError::InvalidTopology { message }) => {
                assert!(message.contains("requires at least 1 channel"));
            }
            _ => panic!("expected InvalidTopology"),
        }
    }

    #[test]
    fn test_cascade_input_rate_must_match_dsd_bit_rate() {
        let dsd = || TargetDsdConfig {
            bit_rate: DsdBitRateHz::DSD64,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::MuteRecover,
            seed_base: 1,
        };
        let build = |stages, rate| {
            ChannelWorkerPool::new(
                1,
                FilterPhase::Linear,
                AppliedApodization::Off,
                stages,
                rate,
                128,
                Some(dsd()),
                None,
            )
        };
        assert!(build(6, PcmRateHz::PCM_44100).is_ok());
        for (stages, rate) in [
            (6, PcmRateHz::PCM_48000),
            (5, PcmRateHz::PCM_44100),
            (0, PcmRateHz(2_822_401)),
        ] {
            assert!(matches!(
                build(stages, rate),
                Err(EngineError::InvalidTopology { .. })
            ));
        }
    }

    /// A stereo chain that boosts and holds a filter for `FL` only, so the channels differ.
    fn boost_chain(rate: PcmRateHz) -> CompiledEq {
        use audigma_dsp::{EqFilter, EqFilterType, PreampMode};
        let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
        peak.gain_db = Some(6.0);
        let mut shelf = EqFilter::new(EqFilterType::LowShelf, 120.0);
        shelf.gain_db = Some(4.0);
        shelf.channels = Some(vec!["FL".into()]);
        CompiledEq::compile(
            &[peak, shelf],
            None,
            &["FL", "FR"],
            rate,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn test_pre_cascade_runs_eq_before_dc_blocker_and_restarts_on_a_new_chain() {
        const SUBTILE: usize = 32;
        let rate = PcmRateHz::PCM_44100;
        let first = boost_chain(rate);
        let second = boost_chain(rate);
        assert_ne!(first.id(), second.id());
        let input: Vec<f64> = (0..3 * SUBTILE + 7)
            .map(|i| 0.3 * (i as f64 * 0.11).sin() + 0.05)
            .collect();
        let run = |pre: &mut PreCascade, chain: Option<&CompiledEq>| {
            let mut out = Vec::new();
            for (index, tile) in input.chunks(SUBTILE).enumerate() {
                out.extend_from_slice(pre.process(
                    tile,
                    &TileControls {
                        eq: EqControls::current(chain),
                        ..TileControls::none()
                    },
                    index * SUBTILE,
                    input.len(),
                ));
            }
            out
        };

        for channel in [0, 1] {
            let mut pre = PreCascade::new(
                channel,
                rate,
                FilterPhase::Minimum,
                true,
                SUBTILE,
                None,
                None,
            );
            let mut dc = DcBlocker::production(f64::from(rate.get()));
            let mut states = vec![SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL];
            // Sequential reference: the chain over the whole block, then the DC blocker.
            let reference =
                |states: &mut [SvfState], dc: &mut DcBlocker, chain: Option<&CompiledEq>| {
                    let mut buf = input.clone();
                    if let Some(chain) = chain {
                        let processed = chain.process(channel, states, &mut buf);
                        debug_assert!(processed, "the stage runs minimum-phase chains only");
                    }
                    let mut out = vec![0.0; buf.len()];
                    dc.process(&buf, &mut out);
                    out
                };
            // The same chain carries its state; a new id, or a block without a chain, restarts it.
            for (chain, fresh) in [
                (Some(&first), true),
                (Some(&first), false),
                (Some(&second), true),
                (None, true),
                (Some(&second), true),
            ] {
                if fresh {
                    states.fill(SvfState::ZERO);
                }
                let expected = reference(&mut states, &mut dc, chain);
                let actual = run(&mut pre, chain);
                for (a, e) in actual.iter().zip(&expected) {
                    assert_eq!(a.to_bits(), e.to_bits(), "channel {channel}");
                }
            }
            // Reset zeroes the sections and the blocker but keeps the chain.
            pre.reset();
            dc.reset();
            states.fill(SvfState::ZERO);
            let expected = reference(&mut states, &mut dc, Some(&second));
            assert_eq!(run(&mut pre, Some(&second)), expected);
        }
    }

    #[test]
    fn test_pre_cascade_without_chain_passes_pcm_through() {
        let mut pre = PreCascade::new(
            0,
            PcmRateHz::PCM_44100,
            FilterPhase::Minimum,
            false,
            16,
            None,
            None,
        );
        let tile = [0.25, -0.5, 1.0];
        assert!(std::ptr::eq(
            pre.process(&tile, &TileControls::none(), 0, tile.len()),
            &tile[..]
        ));
    }

    #[test]
    fn test_input_control_buffer_strong_count_does_not_leak_across_dispatches() {
        let mut pool = ChannelWorkerPool::new_with_input(
            2,
            FilterPhase::Minimum,
            AppliedApodization::Off,
            0,
            PcmRateHz::PCM_44100,
            16,
            None,
            Some(InputDspConfig {
                pcm_decimation_stages: 0,
                dsd: None,
                resampling: InputResampling::None,
            }),
            Some(WorkerSetup {
                workers: Some(0),
                ..WorkerSetup::default()
            }),
            TileProcessorExtras::default(),
        )
        .unwrap();
        let controls_buf = Arc::clone(pool.input_controls.as_ref().unwrap());
        let initial_count = Arc::strong_count(&controls_buf);
        let input = [0.25; 16];
        let gains = [FrameGain::Preserve; 16];
        let controls = InputTileControls {
            frame_gains: &gains,
            gain: GainRamp::constant(1.0),
            drift_ppm: 0.0,
            eq: EqControls::none(),
            loudness: None,
            crossfeed: None,
            hook: HookControls::none(),
            dsd_safety_margin_db: 0.0,
        };
        for _ in 0..8 {
            pool.process_input_pcm(&[&input, &input], controls).unwrap();
        }
        assert_eq!(Arc::strong_count(&controls_buf), initial_count);
    }
}
