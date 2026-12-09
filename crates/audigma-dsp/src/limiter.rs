//! Look-ahead peak limiter on the interpolation cascade output, ahead of the modulator or the PCM
//! quantizer.
//!
//! The limiter sees exactly the signal the modulator's input limit `L` and PCM full scale describe,
//! so its detection needs no oversampling and no error bound. It works on *blocks*: one block is the
//! `m` output samples one cascade-input sample becomes (`m` = the cascade's rate multiplier), so the
//! envelope runs at the cascade input rate and only the peak scan and the gain run per output sample.
//!
//! # Signal path
//! 1. Each block's absolute peak `p` gives a ratio `r = min(1, c / p)` for the ceiling `c`, rounded
//!    down until `fl(p * r) <= c`, so the product of any sample of the block with `r` stays at or
//!    under the ceiling in floating point. Non-finite samples are left out of the peak (and pass the
//!    limiter unchanged): they never reach the envelope.
//! 2. Channels are linked by taking, per block, the minimum ratio over all channels ([`LinkHistory`]).
//!    Every channel runs the same deterministic envelope on the same linked ratios, so all channels get
//!    the same gain and the image never shifts.
//! 3. The envelope, per block `i`: `w[i]` = minimum of the linked ratios over `[i - A - 1, i]`; a
//!    release `e[i] = min(w[i], e[i-1] + (1 - e[i-1]) * alpha)`; the gain `g[j]` = mean of `e` over
//!    `[j, j + A]`. Every term of the mean covers blocks `j - 1` and `j`, so `g[j]` and `g[j + 1]` are
//!    both at most `r[j]`: the gain interpolated linearly across block `j` never exceeds what its peak
//!    allows, and the attack is a linear ramp over `A + 1` blocks that completes before the peak.
//! 4. The audio is delayed by `D` blocks in a ring at the output rate; the gain multiplies a delayed
//!    block only while it is below 1.0, so an idle limiter is a pure delay (bit-identical samples).
//!
//! # Delay and linking
//! A channel sees the other channels' ratios only from earlier dispatches, so the ratio a block's
//! envelope needs must be at least one dispatch old: with dispatches of at most `K` blocks,
//! `D = K + A + 1` blocks. The ratio window a call consumes therefore lags the blocks it pushes by
//! `K`, and the history holds `2K` ratios so the owner's writes never touch what the others read.
//! Each channel's history is shared with the threads of the other channels: the owner publishes
//! while they read the older window, so the slots are relaxed atomics and the caller orders a
//! dispatch's publications before the next dispatch's reads (the engine's dispatch barrier).
//!
//! # Exactly 1.0 when idle
//! The release snaps to 1.0 once it is within [`RELEASE_SNAP`] of it, and the mean is kept as a sum of
//! deficits `1 - e` recomputed exactly every `A + 1` blocks; with no deficit in the window the gain is
//! exactly 1.0. So after an engagement the limiter is bit-identical again, not only before the first.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::mem::zeroed;

/// Attack time: the gain ramps down over this long before a peak, and the look-ahead it needs.
pub const LIMITER_ATTACK_S: f64 = 1e-3;

/// Release time constant of the one-pole return towards unity gain.
pub const LIMITER_RELEASE_S: f64 = 0.1;

/// The release snaps to exactly 1.0 once `1 - e` is below this.
pub const RELEASE_SNAP: f64 = 1e-9;

/// Ceiling for PCM targets: full scale, no tolerance.
pub const PCM_LIMITER_CEILING: f64 = 1.0;

/// Ceiling for DSD targets, linear: `min(L, L - M + TWO_PASS_TOLERANCE_DB)` dBFS, with `L` the
/// modulator's input limit and `M` the safety margin.
///
/// The tolerance is the two-pass acceptance bound, so a converged two-pass run with `M > 0` never
/// engages the limiter; the ceiling never lets the signal above `L`.
pub fn dsd_limiter_ceiling(input_limit_dbfs: f64, safety_margin_db: f64) -> f64 {
    let db = input_limit_dbfs
        .min(input_limit_dbfs - safety_margin_db + crate::defaults::TWO_PASS_TOLERANCE_DB);
    10f64.powf(db / 20.0)
}

/// Shape of a [`Limiter`] and its [`LinkHistory`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterConfig {
    /// Block rate: the cascade input rate in Hz.
    pub block_rate_hz: f64,
    /// Output samples per block: the cascade's rate multiplier.
    pub multiplier: usize,
    /// Largest number of blocks a dispatch (one `process` call or a sequence of them sharing one
    /// linked window) pushes.
    pub max_blocks: usize,
    /// Attack time in seconds ([`LIMITER_ATTACK_S`]).
    pub attack_s: f64,
    /// Release time constant in seconds ([`LIMITER_RELEASE_S`]).
    pub release_s: f64,
}

impl LimiterConfig {
    /// The production attack and release for a cascade running at `block_rate_hz` with multiplier
    /// `multiplier`, fed dispatches of at most `max_blocks` blocks.
    pub fn new(block_rate_hz: f64, multiplier: usize, max_blocks: usize) -> Self {
        Self {
            block_rate_hz,
            multiplier,
            max_blocks,
            attack_s: LIMITER_ATTACK_S,
            release_s: LIMITER_RELEASE_S,
        }
    }

    /// Attack `A` in blocks (at least 1).
    pub fn attack_blocks(&self) -> usize {
        ((self.attack_s * self.block_rate_hz).ceil() as usize).max(1)
    }

    /// Delay `D = K + A + 1` in blocks.
    pub fn latency_blocks(&self) -> usize {
        self.max_blocks + self.attack_blocks() + 1
    }

    /// Delay in output samples (`D * m`).
    pub fn latency_samples(&self) -> usize {
        self.latency_blocks() * self.multiplier
    }

    fn validate(&self) {
        assert!(
            self.block_rate_hz.is_finite()
                && self.block_rate_hz > 0.0
                && self.multiplier > 0
                && self.max_blocks > 0
                && self.attack_s.is_finite()
                && self.attack_s > 0.0
                && self.release_s.is_finite()
                && self.release_s > 0.0,
            "invalid limiter configuration {self:?}"
        );
    }
}

/// Cumulative engagement figures of one channel's limiter; kept across [`Limiter::reset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterStats {
    /// Blocks of this channel whose peak was above the ceiling (what this channel triggered).
    pub over_blocks: u64,
    /// Runs of consecutive over blocks.
    pub overs: u64,
    /// Blocks the gain reduced (identical on every linked channel).
    pub engaged_blocks: u64,
    /// Runs of consecutive reduced blocks.
    pub engagements: u64,
    /// Smallest gain applied, 1.0 if never engaged.
    pub min_gain: f64,
}

impl Default for LimiterStats {
    fn default() -> Self {
        Self {
            over_blocks: 0,
            overs: 0,
            engaged_blocks: 0,
            engagements: 0,
            min_gain: 1.0,
        }
    }
}

impl LimiterStats {
    /// Largest gain reduction in dB (0 if never engaged).
    pub fn max_reduction_db(&self) -> f64 {
        -20.0 * self.min_gain.log10()
    }
}

/// One channel's published block ratios, read back by every linked channel as the window a
/// [`Limiter`] consumes.
///
/// Holds `2K` ratios. At position `n` ([`Limiter::position`], the blocks the limiter processed so
/// far) a call of `k <= K` blocks consumes the window `[n - K, n - K + k)` and publishes
/// `[n, n + k)`, so the two never share a slot. Ratios before the first push read as 1.0.
///
/// Shared across threads: the owner pushes through `&self` while the other channels fold the older
/// window. The slots are relaxed atomics (`f64` bits), which is enough only because the caller orders
/// every push before the reads that consume it: in the engine a dispatch publishes and the next one
/// reads, with the dispatch barrier (release/acquire) between them.
#[derive(Debug)]
pub struct LinkHistory {
    buf: Box<[AtomicU64]>,
    lag: usize,
}

impl LinkHistory {
    /// An empty history for limiters of shape `config`.
    pub fn new(config: &LimiterConfig) -> Self {
        config.validate();
        Self {
            buf: (0..2 * config.max_blocks)
                .map(|_| AtomicU64::new(1f64.to_bits()))
                .collect(),
            lag: config.max_blocks,
        }
    }

    /// Publishes the ratios a [`Limiter::process`] call at `position` wrote.
    #[inline]
    pub fn push(&self, position: u64, ratios: &[f64]) {
        debug_assert!(ratios.len() <= self.lag);
        let len = self.buf.len();
        let mut at = (position % len as u64) as usize;
        for &r in ratios {
            self.buf[at].store(r.to_bits(), Ordering::Relaxed);
            at = wrap(at + 1, len);
        }
    }

    /// Folds the ratios a limiter at `position` consumes next (`out.len()` blocks) into `out` by
    /// minimum. Start `out` at 1.0 and fold every linked channel's history into it.
    #[inline]
    pub fn min_into(&self, position: u64, out: &mut [f64]) {
        debug_assert!(out.len() <= self.lag);
        let len = self.buf.len();
        let mut at = ((position + self.lag as u64) % len as u64) as usize;
        for o in out {
            *o = o.min(f64::from_bits(self.buf[at].load(Ordering::Relaxed)));
            at = wrap(at + 1, len);
        }
    }

    /// Back to no history (every ratio 1.0), for a limiter [`reset`](Limiter::reset) to position 0.
    pub fn reset(&self) {
        for slot in &self.buf {
            slot.store(1f64.to_bits(), Ordering::Relaxed);
        }
    }
}

/// The deterministic gain envelope over linked ratios (module docs, step 3).
///
/// Every ring index is advanced by a compare-and-wrap, never a division: the envelope runs once per
/// block, which is 256 times per live tile.
#[derive(Debug, Clone)]
struct Envelope {
    /// Linked ratios of the last `A + 2` blocks.
    ratios: Box<[f64]>,
    /// Where the next ratio goes; the slot after it holds the oldest ratio of the window.
    ratio_slot: usize,
    /// Monotonic deque of the window's ratios below 1.0 (increasing front to back), as block index
    /// and value; empty means every ratio of the window is 1.0.
    deque_block: Box<[u64]>,
    deque_value: Box<[f64]>,
    deque_front: usize,
    deque_len: usize,
    /// Blocks ingested so far.
    ingested: u64,
    release_alpha: f64,
    release: f64,
    /// Deficits `1 - e` of the last `A + 1` blocks.
    deficits: Box<[f64]>,
    deficit_head: usize,
    deficit_sum: f64,
    nonzero: usize,
    since_exact: usize,
    gain: f64,
}

#[inline(always)]
fn wrap(index: usize, len: usize) -> usize {
    if index >= len { index - len } else { index }
}

impl Envelope {
    fn new(config: &LimiterConfig) -> Self {
        let attack = config.attack_blocks();
        let window = attack + 2;
        Self {
            ratios: vec![1.0; window].into_boxed_slice(),
            ratio_slot: 0,
            deque_block: vec![0; window].into_boxed_slice(),
            deque_value: vec![1.0; window].into_boxed_slice(),
            deque_front: 0,
            deque_len: 0,
            ingested: 0,
            release_alpha: -(-1.0 / (config.release_s * config.block_rate_hz)).exp_m1(),
            release: 1.0,
            deficits: vec![0.0; attack + 1].into_boxed_slice(),
            deficit_head: 0,
            deficit_sum: 0.0,
            nonzero: 0,
            since_exact: 0,
            gain: 1.0,
        }
    }

    fn reset(&mut self) {
        self.ratios.fill(1.0);
        self.ratio_slot = 0;
        self.deque_front = 0;
        self.deque_len = 0;
        self.ingested = 0;
        self.release = 1.0;
        self.deficits.fill(0.0);
        self.deficit_head = 0;
        self.deficit_sum = 0.0;
        self.nonzero = 0;
        self.since_exact = 0;
        self.gain = 1.0;
    }

    /// Ingests the linked ratio of block `i` and returns, for block `j = i - A - 1`, the gains at
    /// its start and at the next block's start and its own ratio (the bound every sample's gain is
    /// clamped to, which only removes rounding).
    #[inline]
    fn ingest(&mut self, r: f64) -> (f64, f64, f64) {
        let window = self.ratios.len();
        let i = self.ingested;
        self.ingested += 1;
        self.ratios[self.ratio_slot] = r;
        self.ratio_slot = wrap(self.ratio_slot + 1, window);

        // Quiet: every ratio of the window is 1.0 (empty deque), the release is at 1.0 and every
        // deficit is 0, so the gain is exactly 1.0 and a ratio of 1.0 changes nothing else.
        if r == 1.0 && self.deque_len == 0 && self.release == 1.0 && self.nonzero == 0 {
            self.deficit_head = wrap(self.deficit_head + 1, self.deficits.len());
            return (1.0, 1.0, 1.0);
        }

        // The oldest ratio still in the window, block `i - A - 1`: the block this call emits.
        let bound = self.ratios[self.ratio_slot];

        // Sliding minimum over `[i - A - 1, i]`: expire block `i - A - 2`, then push `r` (a ratio
        // of 1.0 is never pushed: an empty deque reads as 1.0).
        if self.deque_len > 0 && self.deque_block[self.deque_front] + (window as u64) <= i {
            self.deque_front = wrap(self.deque_front + 1, window);
            self.deque_len -= 1;
        }
        while self.deque_len > 0
            && self.deque_value[wrap(self.deque_front + self.deque_len - 1, window)] >= r
        {
            self.deque_len -= 1;
        }
        if r < 1.0 {
            let back = wrap(self.deque_front + self.deque_len, window);
            self.deque_block[back] = i;
            self.deque_value[back] = r;
            self.deque_len += 1;
        }
        let w = if self.deque_len > 0 {
            self.deque_value[self.deque_front]
        } else {
            1.0
        };

        // Release towards 1.0, never above the window minimum.
        let mut rel = self.release + (1.0 - self.release) * self.release_alpha;
        if 1.0 - rel < RELEASE_SNAP {
            rel = 1.0;
        }
        self.release = rel.min(w);

        // Mean over `A + 1` blocks as a deficit sum.
        let len = self.deficits.len();
        let d = 1.0 - self.release;
        let old = std::mem::replace(&mut self.deficits[self.deficit_head], d);
        self.deficit_head = wrap(self.deficit_head + 1, len);
        self.nonzero = self.nonzero + usize::from(d != 0.0) - usize::from(old != 0.0);
        let next = if self.nonzero == 0 {
            self.deficit_sum = 0.0;
            self.since_exact = 0;
            1.0
        } else {
            self.since_exact += 1;
            if self.since_exact >= len {
                self.deficit_sum = self.deficits.iter().sum();
                self.since_exact = 0;
            } else {
                self.deficit_sum += d - old;
            }
            (1.0 - self.deficit_sum / len as f64).max(0.0)
        };
        let start = std::mem::replace(&mut self.gain, next);
        (start, next, bound)
    }
}

/// One channel's look-ahead peak limiter (module docs).
///
/// Zero allocation after [`Self::new`], which also faults in the delay line's pages;
/// [`Self::reset`] keeps the [`LimiterStats`].
#[derive(Debug, Clone)]
pub struct Limiter {
    multiplier: usize,
    max_blocks: usize,
    delay_blocks: usize,
    /// `D` blocks of `m` samples; block `n` lives in slot `n mod D`.
    ring: Box<[f64]>,
    slot: usize,
    /// Blocks processed since construction or the last reset.
    position: u64,
    /// `s / m` for `s` in `0..m`: the interpolation position of each sample of a block.
    ramp: Box<[f64]>,
    envelope: Envelope,
    stats: LimiterStats,
    in_over: bool,
    in_engagement: bool,
}

impl Limiter {
    /// A limiter of shape `config`, its delay line silent.
    ///
    /// # Panics
    /// If `config` has a non-positive rate, multiplier, block count, attack or release.
    pub fn new(config: &LimiterConfig) -> Self {
        config.validate();
        let delay_blocks = config.latency_blocks();
        let m = config.multiplier;
        Self {
            multiplier: m,
            max_blocks: config.max_blocks,
            delay_blocks,
            ring: zeroed(0.0, delay_blocks * m).into_boxed_slice(),
            slot: 0,
            position: 0,
            ramp: (0..m).map(|s| s as f64 / m as f64).collect(),
            envelope: Envelope::new(config),
            stats: LimiterStats::default(),
            in_over: false,
            in_engagement: false,
        }
    }

    /// Delay in blocks (`D`).
    pub fn latency_blocks(&self) -> usize {
        self.delay_blocks
    }

    /// Delay in output samples (`D * m`).
    pub fn latency_samples(&self) -> usize {
        self.delay_blocks * self.multiplier
    }

    /// Cumulative engagement figures.
    pub fn stats(&self) -> LimiterStats {
        self.stats
    }

    /// Blocks processed since construction or the last [`reset`](Self::reset): the position the
    /// [`LinkHistory`] calls of the next [`process`](Self::process) take.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Silences the delay line and returns the gain to 1.0; the stats are kept.
    pub fn reset(&mut self) {
        self.ring.fill(0.0);
        self.slot = 0;
        self.position = 0;
        self.envelope.reset();
        self.in_over = false;
        self.in_engagement = false;
    }

    /// Advances by `k = linked.len()` blocks (`k <= K`).
    ///
    /// 1. Applies the envelope, driven by `linked` (the window [`LinkHistory::min_into`] gives at
    ///    [`Self::position`]), to
    ///    the `k` delayed blocks and hands them to `emit` as one or two contiguous slices (two where
    ///    the ring wraps; each a whole number of blocks).
    /// 2. Hands the same slots to `fill`, which must overwrite every sample with the next `k * m`
    ///    input samples (the cascade writes its output straight into them).
    /// 3. Scans the new blocks against `ceiling` (linear, finite, positive) and writes their ratios
    ///    to `ratios` (length `k`), for the caller to publish ([`LinkHistory::push`] at the
    ///    position before this call).
    ///
    /// Returns what `emit` and `fill` return.
    ///
    /// # Panics
    /// If `k > K` or `ratios.len() != k`.
    pub fn process<A, B>(
        &mut self,
        linked: &[f64],
        ceiling: f64,
        ratios: &mut [f64],
        emit: impl FnOnce(&[f64], &[f64]) -> A,
        fill: impl FnOnce(&mut [f64], &mut [f64]) -> B,
    ) -> (A, B) {
        let k = linked.len();
        assert!(
            k <= self.max_blocks && ratios.len() == k,
            "limiter: {k} blocks (max {}), {} ratios",
            self.max_blocks,
            ratios.len()
        );
        debug_assert!(ceiling.is_finite() && ceiling > 0.0);
        let m = self.multiplier;

        let mut slot = self.slot;
        for &r in linked {
            let (g0, g1, bound) = self.envelope.ingest(r);
            if g0 < 1.0 || g1 < 1.0 {
                let block = &mut self.ring[slot * m..(slot + 1) * m];
                apply_gain(block, &self.ramp, g0, g1, bound);
                self.stats.engaged_blocks += 1;
                if !self.in_engagement {
                    self.stats.engagements += 1;
                    self.in_engagement = true;
                }
                self.stats.min_gain = self.stats.min_gain.min(g0.min(g1).min(bound));
            } else {
                self.in_engagement = false;
            }
            slot = wrap(slot + 1, self.delay_blocks);
        }

        let start = self.slot * m;
        let end = start + k * m;
        let len = self.ring.len();
        let (a, b) = if end <= len {
            let (head, _) = self.ring[start..].split_at_mut(k * m);
            let out_a = emit(head, &[]);
            let out_b = fill(head, &mut []);
            (out_a, out_b)
        } else {
            let (wrapped, tail) = self.ring.split_at_mut(start);
            let wrapped = &mut wrapped[..end - len];
            let out_a = emit(tail, wrapped);
            let out_b = fill(tail, wrapped);
            (out_a, out_b)
        };

        let mut slot = self.slot;
        for ratio in ratios.iter_mut() {
            let peak = block_peak(&self.ring[slot * m..(slot + 1) * m]);
            *ratio = if peak > ceiling {
                self.stats.over_blocks += 1;
                if !self.in_over {
                    self.stats.overs += 1;
                    self.in_over = true;
                }
                conservative_ratio(ceiling, peak)
            } else {
                self.in_over = false;
                1.0
            };
            slot = wrap(slot + 1, self.delay_blocks);
        }
        self.slot = slot;
        self.position += k as u64;
        (a, b)
    }
}

/// Multiplies `block` by the gain interpolated from `g0` to `g1` over `ramp`, clamped to `bound`.
/// Written with plain comparisons (not `f64::min`, whose NaN rule blocks packed `minpd`) so the
/// loop vectorises.
#[inline]
fn apply_gain(block: &mut [f64], ramp: &[f64], g0: f64, g1: f64, bound: f64) {
    if g0 == g1 {
        let g = if g0 < bound { g0 } else { bound };
        for x in block {
            *x *= g;
        }
    } else {
        let delta = g1 - g0;
        for (x, &t) in block.iter_mut().zip(ramp) {
            let g = g0 + delta * t;
            *x *= if g < bound { g } else { bound };
        }
    }
}

/// Largest finite absolute sample of `block` (0.0 if none).
///
/// Eight independent accumulators and plain comparisons, so the scan vectorises (`f64::max`
/// would not); non-finite samples compare false against `f64::MAX` and count as 0.
#[inline]
fn block_peak(block: &[f64]) -> f64 {
    const LANES: usize = 8;
    let mut acc = [0.0f64; LANES];
    let (chunks, rest) = block.as_chunks::<LANES>();
    for chunk in chunks {
        for (peak, &x) in acc.iter_mut().zip(chunk) {
            let a = x.abs();
            let a = if a <= f64::MAX { a } else { 0.0 };
            *peak = if a > *peak { a } else { *peak };
        }
    }
    for (peak, &x) in acc.iter_mut().zip(rest) {
        let a = x.abs();
        let a = if a <= f64::MAX { a } else { 0.0 };
        *peak = if a > *peak { a } else { *peak };
    }
    acc.into_iter().fold(0.0, |p, a| if a > p { a } else { p })
}

/// `c / p`, rounded down until `fl(p * r) <= c` (`p > c > 0`, both finite): then `fl(|x| * g) <= c`
/// for every `|x| <= p` and `g <= r`, since rounding is monotonic.
#[inline]
fn conservative_ratio(ceiling: f64, peak: f64) -> f64 {
    let mut r = ceiling / peak;
    while peak * r > ceiling {
        r = r.next_down();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppliedApodization, FilterPhase};
    use crate::fir::HalfBandCascade;

    /// Runs `channels` linked limiters over per-channel inputs of equal length, in calls of the
    /// block counts `sizes` (cycled), and returns the outputs (input samples delayed by `D * m`).
    fn run_linked(
        config: &LimiterConfig,
        ceiling: f64,
        inputs: &[Vec<f64>],
        sizes: &[usize],
    ) -> (Vec<Vec<f64>>, Vec<LimiterStats>) {
        let m = config.multiplier;
        let mut limiters: Vec<_> = inputs.iter().map(|_| Limiter::new(config)).collect();
        let histories: Vec<_> = inputs.iter().map(|_| LinkHistory::new(config)).collect();
        let mut outputs = vec![Vec::new(); inputs.len()];
        let blocks = inputs[0].len() / m;
        let (mut at, mut call) = (0, 0);
        while at < blocks {
            let k = sizes[call % sizes.len()].min(blocks - at);
            call += 1;
            let position = limiters[0].position();
            let mut linked = vec![1.0; k];
            for h in &histories {
                h.min_into(position, &mut linked);
            }
            let mut published = Vec::new();
            for (c, lim) in limiters.iter_mut().enumerate() {
                let mut ratios = vec![0.0; k];
                let src = &inputs[c][at * m..(at + k) * m];
                let out = &mut outputs[c];
                lim.process(
                    &linked,
                    ceiling,
                    &mut ratios,
                    |a, b| {
                        out.extend_from_slice(a);
                        out.extend_from_slice(b);
                    },
                    |a, b| {
                        let (sa, sb) = src.split_at(a.len());
                        a.copy_from_slice(sa);
                        b.copy_from_slice(sb);
                    },
                );
                published.push(ratios);
            }
            for (h, r) in histories.iter().zip(&published) {
                h.push(position, r);
            }
            at += k;
        }
        let stats = limiters.iter().map(Limiter::stats).collect();
        (outputs, stats)
    }

    fn noise(len: usize, amp: f64, seed: u64) -> Vec<f64> {
        let mut s = seed | 1;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                amp * ((s >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0)
            })
            .collect()
    }

    #[test]
    fn idle_is_a_pure_delay_for_varying_call_sizes() {
        let config = LimiterConfig::new(44_100.0, 8, 64);
        let input = noise(8 * 4000, 0.9, 7);
        let (out, stats) = run_linked(
            &config,
            1.0,
            std::slice::from_ref(&input),
            &[64, 17, 63, 1, 40],
        );
        let d = config.latency_samples();
        assert!(out[0][..d].iter().all(|&x| x == 0.0));
        assert_eq!(&out[0][d..], &input[..input.len() - d]);
        assert_eq!(stats[0], LimiterStats::default());
    }

    #[test]
    fn ceiling_holds_after_the_real_cascade() {
        // Worst intersample cases through the production cascade: fs/4 at 45 degrees and a
        // full-scale square wave, both driven hot, plus a nonlinear (tanh) stage with an
        // optimistic bound.
        let stages = 3;
        let tile = 64;
        let m = 1 << stages;
        let rate = 352_800.0;
        let ceiling = dsd_limiter_ceiling(-4.25, 0.25);
        let n = 30_000;
        let sources: [Box<dyn Fn(usize) -> f64>; 3] = [
            Box::new(|i| {
                1.4 * (std::f64::consts::FRAC_PI_2 * i as f64 + 0.25 * std::f64::consts::PI).sin()
            }),
            Box::new(|i| if (i / 40) % 2 == 0 { 1.0 } else { -1.0 }),
            Box::new(|i| 1.3 * (3.0 * (0.013 * i as f64).sin()).tanh()),
        ];
        for source in &sources {
            let mut cascade =
                HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, stages, tile);
            let config = LimiterConfig::new(rate, m, tile);
            let mut lim = Limiter::new(&config);
            let hist = LinkHistory::new(&config);
            let input: Vec<f64> = (0..n).map(source).collect();
            let mut out = Vec::new();
            for chunk in input.chunks(tile) {
                let position = lim.position();
                let mut linked = vec![1.0; chunk.len()];
                hist.min_into(position, &mut linked);
                let mut ratios = vec![0.0; chunk.len()];
                lim.process(
                    &linked,
                    ceiling,
                    &mut ratios,
                    |a, b| {
                        out.extend_from_slice(a);
                        out.extend_from_slice(b);
                    },
                    |a, b| {
                        let split = a.len() / m;
                        cascade.process_tile(&chunk[..split], a).unwrap();
                        cascade.process_tile(&chunk[split..], b).unwrap();
                    },
                );
                hist.push(position, &ratios);
            }
            let peak = out.iter().fold(0.0f64, |p, x| p.max(x.abs()));
            assert!(peak <= ceiling, "peak {peak} above ceiling {ceiling}");
            assert!(lim.stats().engagements > 0);
            assert!(
                peak > 0.99 * ceiling,
                "limited far below the ceiling: {peak}"
            );
        }
    }

    #[test]
    fn gain_ramps_without_steps_and_returns_to_exactly_one() {
        let rate = 44_100.0;
        let config = LimiterConfig::new(rate, 4, 32);
        let m = 4;
        let x = 0.5;
        // A 2 ms burst at 4x the ceiling inside a constant signal below it.
        // The release snaps after about `ln(1 / RELEASE_SNAP)` time constants (~2 s).
        let blocks = 130_000;
        let mut input = vec![x; blocks * m];
        for s in &mut input[10_000 * m..10_088 * m] {
            *s = 4.0 * x;
        }
        let ceiling = 1.2 * x;
        let (out, stats) = run_linked(&config, ceiling, &[input.clone()], &[32, 7]);
        let d = config.latency_samples();
        let gains: Vec<f64> = out[0][d..].iter().zip(&input).map(|(y, x)| y / x).collect();
        let a = config.attack_blocks() as f64;
        let max_step = gains
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f64::max);
        // The deepest gain is 0.3 and reached over `A + 1` blocks of `m` samples.
        assert!(
            max_step <= 1.0 / ((a + 1.0) * m as f64) + 1e-12,
            "step {max_step}"
        );
        assert!(out[0][d..].iter().all(|y| y.abs() <= ceiling));
        assert_eq!(stats[0].engagements, 1);
        assert!((stats[0].max_reduction_db() - 20.0 * (4.0f64 / 1.2).log10()).abs() < 1e-9);
        // Well after the release, the signal is bit-identical again.
        let tail = 120_000 * m;
        assert!(
            out[0][d + tail..]
                .iter()
                .zip(&input[tail..])
                .all(|(y, x)| y == x)
        );
    }

    #[test]
    fn linked_channels_share_the_gain_for_varying_call_sizes() {
        let config = LimiterConfig::new(96_000.0, 2, 300);
        let len = 2 * 20_000;
        let left = noise(len, 0.4, 3);
        let mut right = noise(len, 0.4, 5);
        for s in &mut right[2 * 9000..2 * 9100] {
            *s *= 5.0;
        }
        let sizes = [278, 279, 17, 300, 256];
        let (out, stats) = run_linked(&config, 1.0, &[left.clone(), right.clone()], &sizes);
        let d = config.latency_samples();
        let mut reduced = 0;
        for i in 0..len - d {
            let (gl, gr) = (out[0][d + i] / left[i], out[1][d + i] / right[i]);
            assert!(
                (gl - gr).abs() <= 1e-12 * gl.abs().max(1.0),
                "gain differs at {i}"
            );
            reduced += usize::from(gl < 1.0);
            assert!(out[1][d + i].abs() <= 1.0);
        }
        assert!(reduced > 0);
        assert_eq!(stats[0].over_blocks, 0);
        assert!(stats[1].over_blocks > 0);
        assert_eq!(stats[0].engaged_blocks, stats[1].engaged_blocks);
    }

    #[test]
    fn non_finite_samples_pass_and_leave_the_state_finite() {
        let config = LimiterConfig::new(44_100.0, 8, 16);
        let mut input = noise(8 * 2000, 0.5, 11);
        input[100] = f64::NAN;
        input[200] = f64::INFINITY;
        input[300] = f64::NEG_INFINITY;
        let (out, stats) = run_linked(&config, 1.0, &[input.clone()], &[16]);
        let d = config.latency_samples();
        for (y, x) in out[0][d..].iter().zip(&input) {
            assert!(y == x || (y.is_nan() && x.is_nan()));
        }
        assert_eq!(stats[0], LimiterStats::default());
    }

    #[test]
    fn reset_silences_the_delay_and_keeps_the_stats() {
        let config = LimiterConfig::new(44_100.0, 1, 8);
        let mut lim = Limiter::new(&config);
        let mut ratios = [0.0; 8];
        lim.process(&[1.0; 8], 0.5, &mut ratios, |_, _| (), |a, _| a.fill(0.9));
        assert!(ratios.iter().all(|&r| r * 0.9 <= 0.5 && r > 0.55));
        assert_eq!(lim.stats().over_blocks, 8);
        lim.reset();
        let mut seen: Vec<f64> = Vec::new();
        for _ in 0..config.latency_blocks().div_ceil(8) {
            lim.process(
                &[1.0; 8],
                0.5,
                &mut ratios,
                |a, b| seen.extend(a.iter().chain(b)),
                |a, b| {
                    a.fill(0.1);
                    b.fill(0.1);
                },
            );
        }
        assert!(seen[..config.latency_samples()].iter().all(|&x| x == 0.0));
        assert_eq!(lim.stats().over_blocks, 8);
    }

    #[test]
    fn envelope_matches_a_direct_evaluation() {
        // Runs of rising ratios longer than the window (a decaying overload) fill the deque to
        // capacity; dips, plateaus and returns to 1.0 exercise expiry and the quiet path.
        let config = LimiterConfig::new(8_000.0, 1, 8);
        let a = config.attack_blocks();
        let window = a + 2;
        let mut ratios = Vec::new();
        for burst in 0..6 {
            ratios.extend(std::iter::repeat_n(1.0, 3 * window + burst));
            ratios.extend((0..3 * window).map(|i| 0.2 + 0.7 * i as f64 / (3 * window) as f64));
            ratios.extend(
                noise(window, 0.5, burst as u64 + 1)
                    .iter()
                    .map(|x| 0.5 + x.abs()),
            );
            ratios.extend(std::iter::repeat_n(0.6, window / 2));
        }
        ratios.extend(std::iter::repeat_n(1.0, 20_000));

        let alpha = -(-1.0 / (config.release_s * config.block_rate_hz)).exp_m1();
        let at = |v: &[f64], i: isize| if i < 0 { 1.0 } else { v[i as usize] };
        let mut release = Vec::new();
        let mut env = Envelope::new(&config);
        for i in 0..ratios.len() as isize {
            let w = (i - a as isize - 1..=i)
                .map(|j| at(&ratios, j))
                .fold(1.0, f64::min);
            let prev = at(&release, i - 1);
            let mut rel = prev + (1.0 - prev) * alpha;
            if 1.0 - rel < RELEASE_SNAP {
                rel = 1.0;
            }
            release.push(rel.min(w));
            let gain = (i - a as isize..=i).map(|j| at(&release, j)).sum::<f64>() / (a + 1) as f64;

            let (_, next, bound) = env.ingest(ratios[i as usize]);
            assert_eq!(bound, at(&ratios, i - a as isize - 1), "bound at block {i}");
            assert!(
                (next - gain).abs() < 1e-12,
                "gain {next} vs {gain} at block {i}"
            );
        }
        assert_eq!(env.gain, 1.0);
        assert_eq!(env.deque_len, 0);
    }

    #[test]
    fn conservative_ratio_never_overshoots() {
        let c = dsd_limiter_ceiling(-1.75, 0.0);
        for (i, p) in noise(100_000, 1.0, 13).into_iter().enumerate() {
            let p = c * (1.0 + p.abs() * 1e-6 + (i % 7) as f64 * f64::EPSILON);
            if p > c {
                let r = conservative_ratio(c, p);
                assert!(p * r <= c && r < 1.0);
            }
        }
    }

    #[test]
    fn dsd_ceiling_follows_the_two_pass_tolerance_and_never_exceeds_l() {
        let db = |x: f64| 20.0 * x.log10();
        assert!((db(dsd_limiter_ceiling(-4.25, 0.25)) - (-4.49)).abs() < 1e-12);
        assert!((db(dsd_limiter_ceiling(-4.25, 0.0)) - (-4.25)).abs() < 1e-12);
    }
}
