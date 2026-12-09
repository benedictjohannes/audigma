//! Convolver state that borrows its filter per call, and the crossfading path used by the linear-phase EQ.
//!
//! [`Convolver`](super::Convolver) owns an `Arc<ConvolutionFilter>` and so can only ever run that filter.
//! The linear-phase EQ swaps filters live (a slot change, an editor drag, a gapless track switch) and
//! fades between the old and the new one without rebuilding anything, so its state must outlive any one
//! filter. [`ConvolverState`] is that state: the same uniformly partitioned overlap-save engine as
//! `Convolver`, but the filter is an argument of every call.
//!
//! # Why one shared input history
//!
//! Every EQ filter at a rate has the same block size `B` and partition count `P` (the tap count is fixed
//! per rate), so the ring of the last `P - 1` input spectra is a property of the *input*, not of a filter.
//! A filter that becomes active mid-stream only needs its own partial sums to be (re)built from that ring,
//! and then its output is exact from its first sample: the same samples a filter that had been running all
//! along would have produced. No ring-up, no zero-state transient.
//!
//! # Paths, slots and the blend
//!
//! A [`FadePath`] is either a filter or the pure-delay path (a delay line, not an impulse convolution:
//! cheaper, exact, and it never costs a partition MAC). The state keeps two *slots* of per-path partial
//! results (tail accumulator and the output block being played), keyed by the path's identity token. A
//! slot whose token the state does not recognise is started from the shared ring: for free when its output
//! is first needed two blocks ahead, spread over the block when one block ahead, in one burst otherwise
//! (see [`ConvolverState::process_fade`]); a call whose `current` carries the token of the previous call's
//! `incoming` promotes that slot without recomputing anything.
//!
//! The blend `out = (1 - w) * current + w * incoming`, `w = p / len`, is evaluated per *output* sample
//! index `p` counted from the fade start, so the fade length and position are exact whatever the call
//! sizes are.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use super::ConvolutionFilter;
use super::convolver::mac;
use crate::mem::zeroed;

const ZERO: Complex<f64> = Complex::new(0.0, 0.0);

/// One of the two signal paths a [`Crossfade`] blends.
#[derive(Clone, Copy)]
pub enum FadePath<'a> {
    /// The convolution with `filter`, delayed by the block size `B` like every partitioned convolution.
    ///
    /// `id` names the filter for the state: the same `id` in a later call must denote the same filter,
    /// and two different filters must never share one (the state keeps a partial tail per `id`). A
    /// compiled EQ's [`CompiledEq::id`](crate::eq::CompiledEq::id) is a valid token for every channel of
    /// that compile.
    Filter {
        filter: &'a ConvolutionFilter,
        id: u64,
    },
    /// The input delayed by the state's delay-path length (see [`ConvolverState::new`]), i.e. the output
    /// an identity filter with the same latency as the filters would give ("no EQ").
    Delay,
}

/// The fade being applied: which path comes in, from which output sample, and over how many.
#[derive(Clone, Copy)]
pub struct Incoming<'a> {
    pub path: FadePath<'a>,
    /// Output sample index (same numbering as `first_index` of
    /// [`ConvolverState::process_fade`]) at which the weight is 0. May lie inside the block being
    /// produced, in a later block, or in the past (the fade then is already under way).
    pub start: u64,
    /// Fade length `F` in samples, at least 1. At index `start + F` the weight reaches 1 and the output
    /// is the incoming path alone.
    pub len: usize,
}

/// What a call of [`ConvolverState::process_fade`] outputs.
#[derive(Clone, Copy)]
pub struct Crossfade<'a> {
    /// The path heard before the fade (and after it, once the caller promotes `incoming` to `current`).
    pub current: FadePath<'a>,
    /// The fade in progress or scheduled, if any. While it is `Some` both paths are computed from the
    /// first call that carries it, so the incoming one is exact from its first audible sample.
    pub incoming: Option<Incoming<'a>>,
}

/// Mutable state of a per-channel partitioned convolution whose filter is borrowed per call, with an
/// optional second path for crossfading and a pure-delay path.
///
/// Sizes are fixed at construction: the input window `2B` reals, a ring of the last `P` input spectra
/// (`P`, not `P - 1`: a path built mid-block needs the spectrum of the block that just completed as well,
/// whose own partition `P - 1` reaches back `P - 1` blocks), two slots (tail accumulator `B + 1` bins and
/// output block `B` reals each), FFT work buffers, and the delay line. About
/// `16 P (B + 1) + 2 (16 (B + 1) + 8 B) + 72 B + 8 D` bytes, with `D` the delay-path length (`0` when none):
/// for the linear EQ at 44.1 kHz (`B = 512`, `P = 32`, `D = 8703`) roughly 0.4 MB per channel, 3.1 MB at
/// 384 kHz (`B = 4096`, `D = 69631`). No allocation after construction.
///
/// The arithmetic of a single path is that of the owning [`super::Convolver`] (which wraps this type): tail
/// partitions are accumulated in ascending order spread over the block, then partition 0 at the boundary.
pub struct ConvolverState {
    block: usize,
    partitions: usize,
    /// `[previous block | current block being filled]`.
    window: Vec<f64>,
    /// Forward FFT input; then an inverse FFT output (`2B`).
    fft_buf: Vec<f64>,
    /// Spectrum of the block just completed (`B + 1`).
    current_spectrum: Vec<Complex<f64>>,
    /// Spectra of the last `P` blocks, `B + 1` bins per slot.
    ring: Vec<Complex<f64>>,
    /// Slot of the newest spectrum (age 1 while the next block fills).
    ring_newest: usize,
    forward: Arc<dyn RealToComplex<f64>>,
    scratch: Vec<Complex<f64>>,
    /// Samples of the current block received.
    filled: usize,
    /// Ring slots holding a spectrum received since the last reset (at most `P`); age `j` is valid iff
    /// `j <= valid`.
    valid: usize,
    slots: [Slot; 2],
    delay: Vec<f64>,
    delay_pos: usize,
    /// Partition MACs done so far, for the work-bound tests.
    #[cfg(test)]
    macs: u64,
    /// Samples received since construction or the last reset. The caller's output indices are only
    /// meaningful within one call (the engine restarts its numbering per dispatch), so validity of a
    /// slot's output is tracked on this clock instead.
    clock: u64,
}

/// Per-path partial results; see the module docs.
struct Slot {
    id: Option<u64>,
    /// Tail accumulator for the block being filled (`B + 1`).
    acc: Vec<Complex<f64>>,
    /// Output block being played (`B`).
    out: Vec<f64>,
    /// Tail partitions accumulated for the current block.
    tail_done: usize,
    /// The slot was first seen too late to be deferred but early enough to skip the output block that is
    /// playing: its tail for the block being filled must be complete at the coming boundary, so the
    /// catch-up is spread over the rest of the block (see [`ConvolverState::process_fade`]).
    catch_up: bool,
    /// The slot was first seen early enough to need nothing now: it takes no part in the block being
    /// filled and starts accumulating at the next block start.
    pending: bool,
    /// First [`ConvolverState`] clock value (sample count) whose output sample `out` holds exactly.
    /// Reading the slot earlier is a bug: the blend reads `incoming` only from `start`, and `start` is
    /// what chose the plan.
    valid_from: i128,
}

/// Where a path's samples come from during one call.
#[derive(Clone, Copy)]
enum Src {
    Slot(usize),
    Delay,
}

/// How a path first seen by [`ConvolverState::process_fade`] is started; see its `# Work`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FirstSeen {
    /// Rebuild the output block now playing and the tail so far in one burst.
    Full,
    /// Skip the playing block; spread the tail of the block being filled so it is complete at the boundary.
    Spread,
    /// Compute nothing; start accumulating at the next block start.
    Defer,
}

impl ConvolverState {
    /// Builds the state for filters of block size `block` and at most `partitions` partitions.
    /// `delay_samples` is the length of the pure-delay path ([`FadePath::Delay`]); `0` builds none. For
    /// the linear EQ it is the filters' centre delay plus `block`, so a filter and the delay path have
    /// equal latency. Plans its own forward FFT. Allocates; call off the real-time thread.
    pub fn new(block: usize, partitions: usize, delay_samples: usize) -> Self {
        let mut planner = RealFftPlanner::<f64>::new();
        let forward = planner.plan_fft_forward(2 * block);
        let inverse = planner.plan_fft_inverse(2 * block);
        let scratch_len = forward.get_scratch_len().max(inverse.get_scratch_len());
        Self::with_plans(block, partitions, delay_samples, forward, scratch_len)
    }

    /// [`Self::new`] with the forward plan (and the scratch length covering both directions) of an existing
    /// filter, so [`super::Convolver`] keeps using its filter's plans.
    pub(super) fn with_plans(
        block: usize,
        partitions: usize,
        delay_samples: usize,
        forward: Arc<dyn RealToComplex<f64>>,
        scratch_len: usize,
    ) -> Self {
        assert!(block > 0 && partitions > 0, "empty geometry");
        let bins = block + 1;
        let slot = || Slot {
            id: None,
            acc: zeroed(ZERO, bins),
            out: zeroed(0.0, block),
            tail_done: 0,
            catch_up: false,
            pending: false,
            valid_from: 0,
        };
        // Every buffer is written to here (see `zeroed`): `reset` never touches the ring, so this is the
        // only place its pages are first touched.
        Self {
            block,
            partitions,
            window: zeroed(0.0, 2 * block),
            fft_buf: zeroed(0.0, 2 * block),
            current_spectrum: zeroed(ZERO, bins),
            ring: zeroed(ZERO, partitions * bins),
            ring_newest: 0,
            forward,
            scratch: zeroed(ZERO, scratch_len),
            filled: 0,
            valid: 0,
            slots: [slot(), slot()],
            delay: zeroed(0.0, delay_samples),
            delay_pos: 0,
            #[cfg(test)]
            macs: 0,
            clock: 0,
        }
    }

    /// Block size `B` the state was built for.
    pub fn block_size(&self) -> usize {
        self.block
    }

    /// Delay-path length in samples (`0` when none).
    pub fn delay_samples(&self) -> usize {
        self.delay.len()
    }

    /// Clears all signal state to silence: window, spectra validity, slots, delay line. O(B + D); the
    /// spectrum ring, the bulk of the state, is not touched: `valid` forgets its slots, and a partition
    /// whose input spectrum predates the reset is treated as zero, so stale slots are never read.
    pub fn reset(&mut self) {
        self.window.fill(0.0);
        self.fft_buf.fill(0.0);
        self.current_spectrum.fill(ZERO);
        for slot in &mut self.slots {
            slot.id = None;
            slot.acc.fill(ZERO);
            slot.out.fill(0.0);
            slot.tail_done = 0;
            slot.catch_up = false;
            slot.pending = false;
            slot.valid_from = 0;
        }
        self.delay.fill(0.0);
        self.delay_pos = 0;
        self.ring_newest = 0;
        self.valid = 0;
        self.filled = 0;
        self.clock = 0;
    }

    /// [`Convolver::process`](super::Convolver::process) with a borrowed `filter`: the input convolved with
    /// the taps and delayed by `B`. A filter the state has no partial sums for (the first call after
    /// construction or [`Self::reset`], or after a different `id` was used) is built from the shared
    /// history, so changing `filter` between calls is exact but costs one burst (see [`Self::process_fade`]).
    ///
    /// # Panics
    /// If `input.len() != output.len()`, or `filter`'s block size differs from the state's or it has more
    /// partitions than the state was built for.
    pub fn process_with(
        &mut self,
        filter: &ConvolutionFilter,
        id: u64,
        input: &[f64],
        output: &mut [f64],
    ) {
        let plan = Crossfade {
            current: FadePath::Filter { filter, id },
            incoming: None,
        };
        self.process_fade(&plan, 0, input, output);
    }

    /// In-place variant of [`Self::process_with`].
    pub fn process_in_place_with(&mut self, filter: &ConvolutionFilter, id: u64, buf: &mut [f64]) {
        let plan = Crossfade {
            current: FadePath::Filter { filter, id },
            incoming: None,
        };
        self.process_fade_in_place(&plan, 0, buf);
    }

    /// Writes the blend of `plan.current` and `plan.incoming` into `output`. `first_index` is the output
    /// sample index of `output[0]` (the caller's running count of samples this state has produced since the
    /// stage started, the same numbering as `Incoming::start`).
    ///
    /// For output index `p`: `p < start` gives `current`; `start <= p < start + len` gives
    /// `(1 - w) current + w incoming` with `w = (p - start) / len`; `p >= start + len` gives `incoming`.
    /// Both paths are full-history convolutions (or delays) of the same input.
    ///
    /// # Work
    ///
    /// Steady state does what [`Convolver::process`](super::Convolver::process) does: tail MACs spread
    /// over the block (`<= ceil((P - 1) n / B)` per call of `n` samples), the `H_0` MAC and one forward and
    /// one inverse FFT per boundary. While `incoming` is `Some` and is a filter, a second accumulator is
    /// spread the same way and each boundary does a second `H_0` MAC and inverse FFT. The delay line costs
    /// one copy per sample and is always maintained, so the delay path is exact from its first use.
    ///
    /// A filter path the state has no partial result for (a fade first seen, a replaced filter, the first
    /// call after a reset) is started by the cheapest exact plan, chosen from where its output is first
    /// needed. Let `q = first_index - filled` be the index at which the output block now playing starts;
    /// the block produced at the coming boundary then covers `[q + B, q + 2B)`. The tail MACs read the
    /// shared ring, which has the full history, so a slot that starts accumulating at a block start gives
    /// an exact output block at that block's boundary and needs no catch-up.
    ///
    /// - `start >= q + 2B` (defer): nothing is computed now. The slot takes no part in the block being
    ///   filled and starts the normal spread accumulation at the next block start. Cost: nothing extra.
    /// - `q + B <= start < q + 2B` (spread): the output block now playing is not needed, so its `P` MACs and
    ///   inverse FFT are skipped; only the tail of the block being filled must be complete at the coming
    ///   boundary. The `P - 1` tail MACs are spread over the rest of the block: each call does the usual
    ///   share and at least its `n / (B - filled)` share of what is missing. Cost: up to
    ///   `ceil((P - 1) n / (B - filled))` MACs in a call of `n` samples, an inverse FFT and an `H_0` MAC at
    ///   the boundary like any path; the whole catch-up is a single call's burst only for a call that ends
    ///   the block.
    /// - `start < q + B` (full build): the burst: the tail so far (`<= P - 1` MACs) plus the playing block
    ///   (`P` MACs and one inverse FFT), `2 P - 1` MACs in all. Only a caller that schedules a fade
    ///   inside the block being produced hits it; a replaced `current` filter, which is needed now, always
    ///   does.
    ///
    /// None of this changes a result: the accumulation order is the same, so the output equals that of a
    /// path that had been running all along. `incoming` is read only from `max(start, first index)`, which
    /// is never before the slot's first exact output; the state asserts it in debug builds, so a caller
    /// must not move `start` of a fade it has already shown earlier. A `current` whose `id` is the previous
    /// call's `incoming` is a promotion and costs nothing.
    ///
    /// # Panics
    /// If lengths differ, a filter does not fit the state, a [`FadePath::Delay`] is used with no delay path,
    /// or `len == 0`.
    pub fn process_fade(
        &mut self,
        plan: &Crossfade<'_>,
        first_index: u64,
        input: &[f64],
        output: &mut [f64],
    ) {
        assert_eq!(input.len(), output.len(), "input and output lengths differ");
        self.run(plan, first_index, Some(input), output);
    }

    /// In-place variant of [`Self::process_fade`].
    pub fn process_fade_in_place(
        &mut self,
        plan: &Crossfade<'_>,
        first_index: u64,
        buf: &mut [f64],
    ) {
        self.run(plan, first_index, None, buf);
    }

    /// `(samples received in the block, tail partitions accumulated)` of slot 0, for the spreading tests.
    #[cfg(test)]
    pub(super) fn spread_state(&self) -> (usize, usize) {
        (self.filled, self.slots[0].tail_done)
    }

    /// Partition MACs done so far.
    #[cfg(test)]
    pub(super) fn macs(&self) -> u64 {
        self.macs
    }

    fn run(
        &mut self,
        plan: &Crossfade<'_>,
        first_index: u64,
        src: Option<&[f64]>,
        dst: &mut [f64],
    ) {
        if let Some(inc) = &plan.incoming {
            assert!(inc.len > 0, "fade length must be at least 1");
        }
        if dst.is_empty() {
            return;
        }
        let (cur, inc, filters) = self.bind(plan, first_index);
        let mut pos = 0;
        while pos < dst.len() {
            let n = (dst.len() - pos).min(self.block - self.filled);
            let at = self.block + self.filled;
            match src {
                Some(s) => self.window[at..at + n].copy_from_slice(&s[pos..pos + n]),
                None => self.window[at..at + n].copy_from_slice(&dst[pos..pos + n]),
            }
            self.emit(cur, inc, first_index + pos as u64, &mut dst[pos..pos + n]);
            self.advance(n, &filters);
            pos += n;
        }
    }

    /// Resolves the plan's paths to slots (promoting, reusing or building), and frees unused slots.
    #[allow(clippy::type_complexity)]
    fn bind<'f>(
        &mut self,
        plan: &Crossfade<'f>,
        first_index: u64,
    ) -> (
        Src,
        Option<(Src, u64, usize)>,
        [Option<&'f ConvolutionFilter>; 2],
    ) {
        let wanted = |p: &FadePath<'f>| match p {
            FadePath::Filter { filter, id } => Some((*id, *filter)),
            FadePath::Delay => None,
        };
        let cur_want = wanted(&plan.current);
        let inc_want = plan.incoming.as_ref().and_then(|i| wanted(&i.path));
        let mut filters: [Option<&'f ConvolutionFilter>; 2] = [None, None];
        let wants = [cur_want, inc_want];
        debug_assert!(
            !matches!(wants, [Some((a, _)), Some((b, _))] if a == b),
            "current and incoming must have different ids"
        );
        let mut assigned: [Option<usize>; 2] =
            wants.map(|w| w.and_then(|(id, _)| (0..2).find(|&s| self.slots[s].id == Some(id))));
        for (k, want) in wants.into_iter().enumerate() {
            let Some((id, filter)) = want else { continue };
            assert_eq!(
                filter.block_size(),
                self.block,
                "filter block size differs from the state's"
            );
            assert!(
                filter.partitions() <= self.partitions,
                "filter has more partitions than the state"
            );
            let slot = match assigned[k] {
                Some(s) => s,
                None => {
                    // A slot the other path of this call holds is off limits; prefer an empty one.
                    let taken = assigned[1 - k];
                    let s = (0..2)
                        .filter(|&s| Some(s) != taken)
                        .min_by_key(|&s| self.slots[s].id.is_some())
                        .expect("two slots, at most one is taken");
                    self.slots[s].id = Some(id);
                    let first_seen = match &plan.incoming {
                        Some(inc) if k == 1 => self.first_seen(inc.start, first_index),
                        _ => FirstSeen::Full,
                    };
                    let q = self.clock as i128 - self.filled as i128;
                    self.start_slot(s, filter, first_seen, q);
                    assigned[k] = Some(s);
                    s
                }
            };
            filters[slot] = Some(filter);
        }
        for (s, slot) in self.slots.iter_mut().enumerate() {
            if !assigned.contains(&Some(s)) {
                slot.id = None;
            }
        }
        let src = |p: &FadePath<'f>, a: Option<usize>| match (p, a) {
            (FadePath::Filter { .. }, Some(s)) => Src::Slot(s),
            _ => {
                assert!(
                    !self.delay.is_empty(),
                    "delay path used but the state has none"
                );
                Src::Delay
            }
        };
        let cur = src(&plan.current, assigned[0]);
        let inc = plan
            .incoming
            .as_ref()
            .map(|i| (src(&i.path, assigned[1]), i.start, i.len));
        (cur, inc, filters)
    }

    /// Picks the plan for an incoming filter first seen in a call starting at output index `first_index`
    /// that must be exact from `start` on (see [`Self::process_fade`]'s `# Work`).
    fn first_seen(&self, start: u64, first_index: u64) -> FirstSeen {
        let b = self.block as i128;
        let q = i128::from(first_index) - self.filled as i128;
        let start = i128::from(start);
        if start >= q + 2 * b {
            FirstSeen::Defer
        } else if start >= q + b {
            FirstSeen::Spread
        } else {
            FirstSeen::Full
        }
    }

    /// Starts slot `s` for `filter` according to `kind`; `q` is the clock value at which the block now
    /// playing starts (see `valid_from`).
    fn start_slot(&mut self, s: usize, filter: &ConvolutionFilter, kind: FirstSeen, q: i128) {
        let b = self.block as i128;
        match kind {
            FirstSeen::Full => self.build(s, filter),
            FirstSeen::Spread => {
                let slot = &mut self.slots[s];
                slot.acc.fill(ZERO);
                slot.tail_done = 0;
            }
            FirstSeen::Defer => self.slots[s].tail_done = 0,
        }
        let slot = &mut self.slots[s];
        slot.catch_up = kind == FirstSeen::Spread;
        slot.pending = kind == FirstSeen::Defer;
        slot.valid_from = match kind {
            FirstSeen::Full => q,
            FirstSeen::Spread => q + b,
            FirstSeen::Defer => q + 2 * b,
        };
    }

    /// Builds slot `s`'s partial results for `filter` from the ring: the output block of the block that just
    /// completed, and the tail accumulated so far for the block being filled. Same accumulation order as
    /// the running path (tail partitions ascending, then partition 0).
    fn build(&mut self, s: usize, filter: &ConvolutionFilter) {
        let (b, cap, valid) = (self.block, self.partitions, self.valid);
        let bins = b + 1;
        let tail = filter.partitions() - 1;
        let ring = &self.ring;
        let newest = self.ring_newest;
        let age = |j: usize| {
            let slot = (newest + cap + 1 - j) % cap;
            &ring[slot * bins..(slot + 1) * bins]
        };
        let slot = &mut self.slots[s];
        slot.acc.fill(ZERO);
        if valid == 0 {
            slot.out.fill(0.0);
        } else {
            // Output block of the completed block `m`: `sum_k H_k X_{m-k}`, `X_{m-k}` at age `k + 1`.
            for k in 1..=tail.min(valid - 1) {
                mac(&mut slot.acc, filter.partition(k), age(k + 1));
                #[cfg(test)]
                {
                    self.macs += 1;
                }
            }
            mac(&mut slot.acc, filter.partition(0), age(1));
            #[cfg(test)]
            {
                self.macs += 1;
            }
            let ok = filter.inverse.process_with_scratch(
                &mut slot.acc,
                &mut self.fft_buf,
                &mut self.scratch,
            );
            debug_assert!(ok.is_ok());
            slot.out.copy_from_slice(&self.fft_buf[b..]);
            slot.acc.fill(ZERO);
        }
        let target = tail * self.filled / b;
        for k in 1..=target.min(valid) {
            mac(&mut slot.acc, filter.partition(k), age(k));
            #[cfg(test)]
            {
                self.macs += 1;
            }
        }
        slot.tail_done = target;
    }

    /// Writes this chunk's output (the paths and the blend) and keeps the delay line current.
    fn emit(&mut self, cur: Src, inc: Option<(Src, u64, usize)>, p0: u64, out: &mut [f64]) {
        let n = out.len();
        let f = self.filled;
        let at = self.block + f;
        let d = self.delay.len();
        // A slot's output block is exact only from `valid_from` (on the state's clock): the current path is
        // read from the first sample, the incoming one from `start` (weight 0 before it, and `start` chose
        // the plan).
        let clock = self.clock as i128;
        if let Src::Slot(s) = cur {
            debug_assert!(
                clock >= self.slots[s].valid_from,
                "current path read before its output is valid"
            );
        }
        if let Some((Src::Slot(s), start, _)) = inc {
            let first_read = start.max(p0);
            debug_assert!(
                first_read >= p0 + n as u64
                    || clock + i128::from(first_read - p0) >= self.slots[s].valid_from,
                "incoming path read before its output is valid: its start moved earlier than first seen"
            );
        }
        if let (Src::Slot(s), None) = (cur, inc) {
            out.copy_from_slice(&self.slots[s].out[f..f + n]);
            if d > 0 {
                for &x in &self.window[at..at + n] {
                    self.delay[self.delay_pos] = x;
                    self.delay_pos += 1;
                    if self.delay_pos == d {
                        self.delay_pos = 0;
                    }
                }
            }
            return;
        }
        let slots = &self.slots;
        for (i, o) in out.iter_mut().enumerate() {
            let dv = if d > 0 {
                let v = self.delay[self.delay_pos];
                self.delay[self.delay_pos] = self.window[at + i];
                self.delay_pos += 1;
                if self.delay_pos == d {
                    self.delay_pos = 0;
                }
                v
            } else {
                0.0
            };
            let get = |src: Src| match src {
                Src::Slot(k) => slots[k].out[f + i],
                Src::Delay => dv,
            };
            let a = get(cur);
            *o = match inc {
                None => a,
                Some((src, start, len)) => {
                    let p = p0 + i as u64;
                    if p < start {
                        a
                    } else if p - start >= len as u64 {
                        get(src)
                    } else {
                        let w = (p - start) as f64 / len as f64;
                        (1.0 - w) * a + w * get(src)
                    }
                }
            };
        }
    }

    /// Accounts for `n` samples already copied into the window: spreads the tail work, runs the boundary.
    fn advance(&mut self, n: usize, filters: &[Option<&ConvolutionFilter>; 2]) {
        let before = self.filled;
        self.filled += n;
        self.clock += n as u64;
        let (cap, bins) = (self.partitions, self.block + 1);
        for (slot, filter) in self.slots.iter_mut().zip(filters) {
            let Some(filter) = filter else { continue };
            if slot.pending {
                continue;
            }
            let tail = filter.partitions() - 1;
            let mut target = tail * self.filled / self.block;
            if slot.catch_up {
                // Reach `tail` exactly at the boundary: this call's share of what is still missing is
                // `n / (B - before)`, rounded up (`n = B - before` at the last call completes it).
                let rest = self.block - before;
                let share = ((tail - slot.tail_done) * n).div_ceil(rest);
                target = target.max(slot.tail_done + share);
            }
            debug_assert!(target <= tail && slot.tail_done <= target);
            // Partitions whose input spectrum predates the last reset (`k > valid`) see silence: skipped,
            // and counted as done below.
            for k in slot.tail_done + 1..=target.min(self.valid) {
                // Age k lives `k - 1` slots behind the newest.
                let ring_slot = (self.ring_newest + cap + 1 - k) % cap;
                mac(
                    &mut slot.acc,
                    filter.partition(k),
                    &self.ring[ring_slot * bins..(ring_slot + 1) * bins],
                );
                #[cfg(test)]
                {
                    self.macs += 1;
                }
            }
            slot.tail_done = target.max(slot.tail_done);
        }
        if self.filled == self.block {
            self.boundary(filters);
        }
    }

    /// Block complete: transform it once, then per active path add partition 0, invert, stage the output.
    /// A pending slot only starts here: nothing of the block just completed is needed for it.
    fn boundary(&mut self, filters: &[Option<&ConvolutionFilter>; 2]) {
        let b = self.block;
        self.fft_buf.copy_from_slice(&self.window);
        self.window.copy_within(b.., 0);
        let ok = self.forward.process_with_scratch(
            &mut self.fft_buf,
            &mut self.current_spectrum,
            &mut self.scratch,
        );
        debug_assert!(ok.is_ok());
        for (slot, filter) in self.slots.iter_mut().zip(filters) {
            let Some(filter) = filter else { continue };
            slot.catch_up = false;
            if slot.pending {
                slot.pending = false;
                slot.acc.fill(ZERO);
                slot.tail_done = 0;
                continue;
            }
            debug_assert_eq!(slot.tail_done, filter.partitions() - 1);
            mac(&mut slot.acc, filter.partition(0), &self.current_spectrum);
            #[cfg(test)]
            {
                self.macs += 1;
            }
            let ok = filter.inverse.process_with_scratch(
                &mut slot.acc,
                &mut self.fft_buf,
                &mut self.scratch,
            );
            debug_assert!(ok.is_ok());
            slot.out.copy_from_slice(&self.fft_buf[b..]);
            slot.acc.fill(ZERO);
            slot.tail_done = 0;
        }
        // The oldest slot (age `P`) is no longer needed: reuse it for the newest spectrum.
        self.ring_newest = (self.ring_newest + 1) % self.partitions;
        let bins = b + 1;
        let at = self.ring_newest * bins;
        self.ring[at..at + bins].copy_from_slice(&self.current_spectrum);
        self.valid = (self.valid + 1).min(self.partitions);
        self.filled = 0;
    }
}
