//! The per-channel real-time stage.

use std::sync::Arc;

use realfft::num_complex::Complex;

use super::ConvolutionFilter;

const ZERO: Complex<f64> = Complex::new(0.0, 0.0);

/// A zero-filled vector with a write to every page: an allocator may hand out lazily mapped zero pages
/// (`calloc`), and a plain fill after it can be elided, so the writes are volatile. The first-touch page
/// faults then happen here, not on the real-time thread.
fn zeroed<T: Copy>(zero: T, len: usize) -> Vec<T> {
    const PAGE_BYTES: usize = 4096;
    let mut v = vec![zero; len];
    let step = (PAGE_BYTES / std::mem::size_of::<T>()).max(1);
    for i in (0..len).step_by(step).chain(len.checked_sub(1)) {
        // SAFETY: `i < len`, and the vector is uniquely borrowed.
        unsafe { std::ptr::write_volatile(v.as_mut_ptr().add(i), zero) };
    }
    v
}

/// Per-channel mutable state of the partitioned convolution; borrows the shared filter through an `Arc`.
///
/// Everything is sized in [`Self::new`] (no FFT planning there: the plans live in the filter);
/// [`Self::process`] never allocates, locks or makes syscalls. [`Self::reset`] is O(B).
///
/// State: the input window `[previous block | current block]` (`2B` reals), a ring of the last `P - 1` input
/// spectra (`B + 1` complex bins each; `P` = partitions), the tail accumulator and the current spectrum
/// (`B + 1` bins each), the output block (`B` reals), and FFT work buffers (`2B` reals, the plans' scratch).
/// About `16 * (P - 1) * (B + 1) + 72 * B` bytes per channel, i.e. ~16 bytes per tap plus ~72 bytes per
/// block sample.
///
/// # Work spreading
///
/// Block `m` produces output block `m` (played during block `m + 1`). Its tail,
/// `sum_{k >= 1} H_k * X_{m-k}`, needs only spectra that exist at the previous boundary. After `s` of the
/// block's `B` input samples the first `floor((P - 1) * s / B)` tail partitions are accumulated, so a call of
/// `n` samples does `ceil((P - 1) * n / B)` partition MACs at most, never more than `P - 1` per block, and all
/// of them are done when `s = B`. At the boundary: `H_0 * X_m`, one forward and one inverse FFT.
pub struct Convolver {
    filter: Arc<ConvolutionFilter>,
    block: usize,
    /// `[previous block | current block being filled]`.
    window: Vec<f64>,
    /// Forward FFT input; then the inverse FFT output (`2B`).
    fft_buf: Vec<f64>,
    /// Spectrum of the block just completed (`B + 1`).
    current: Vec<Complex<f64>>,
    /// Tail accumulator for the block being filled (`B + 1`).
    acc: Vec<Complex<f64>>,
    /// Spectra of the last `P - 1` blocks, `B + 1` bins per slot.
    ring: Vec<Complex<f64>>,
    /// Slot of the newest spectrum (age 1 while the next block fills).
    ring_newest: usize,
    /// Output block being played (`B`).
    out: Vec<f64>,
    scratch: Vec<Complex<f64>>,
    /// Samples of the current block received.
    filled: usize,
    /// Tail partitions accumulated for the current block.
    tail_done: usize,
    /// Ring slots holding a spectrum received since the last reset (at most `P - 1`); slot age `k`
    /// is valid iff `k <= valid`.
    valid: usize,
}

impl Convolver {
    /// Builds the stage for one channel. Allocates; call off the real-time thread.
    pub fn new(filter: Arc<ConvolutionFilter>) -> Self {
        let block = filter.block_size();
        let bins = block + 1;
        let tail = filter.partitions() - 1;
        // Every buffer is written to here (see `zeroed`): `reset` is O(B) and never touches the ring,
        // so this is the only place the ring's pages are first touched.
        Self {
            block,
            window: zeroed(0.0, 2 * block),
            fft_buf: zeroed(0.0, 2 * block),
            current: zeroed(ZERO, bins),
            acc: zeroed(ZERO, bins),
            ring: zeroed(ZERO, tail * bins),
            ring_newest: 0,
            out: zeroed(0.0, block),
            scratch: zeroed(ZERO, filter.scratch_len()),
            filled: 0,
            tail_done: 0,
            valid: 0,
            filter,
        }
    }

    /// The filter this stage runs.
    pub fn filter(&self) -> &Arc<ConvolutionFilter> {
        &self.filter
    }

    /// Latency in samples (the filter's block size).
    pub fn latency_samples(&self) -> usize {
        self.block
    }

    /// Clears all signal state to silence in O(B), whatever the IR length.
    ///
    /// Only the block-sized buffers are written (window, current spectrum, accumulator, output block,
    /// FFT buffer) and the counters. The spectrum ring, the bulk of the state (`16 * (P - 1) * (B + 1)`
    /// bytes), is not touched: `valid` forgets its slots, and the tail MAC treats a partition whose
    /// input spectrum predates the reset as zero, so stale slots are never read.
    pub fn reset(&mut self) {
        self.window.fill(0.0);
        self.fft_buf.fill(0.0);
        self.current.fill(ZERO);
        self.acc.fill(ZERO);
        self.out.fill(0.0);
        self.ring_newest = 0;
        self.valid = 0;
        self.filled = 0;
        self.tail_done = 0;
    }

    /// Writes `input` convolved with the taps and delayed by [`Self::latency_samples`] into `output`.
    /// `input.len()` may be anything from 0 and must equal `output.len()` (panics otherwise).
    pub fn process(&mut self, input: &[f64], output: &mut [f64]) {
        assert_eq!(input.len(), output.len(), "input and output lengths differ");
        let mut pos = 0;
        while pos < input.len() {
            let n = (input.len() - pos).min(self.block - self.filled);
            let at = self.block + self.filled;
            self.window[at..at + n].copy_from_slice(&input[pos..pos + n]);
            output[pos..pos + n].copy_from_slice(&self.out[self.filled..self.filled + n]);
            self.advance(n);
            pos += n;
        }
    }

    /// In-place variant of [`Self::process`].
    pub fn process_in_place(&mut self, buf: &mut [f64]) {
        let mut pos = 0;
        while pos < buf.len() {
            let n = (buf.len() - pos).min(self.block - self.filled);
            let at = self.block + self.filled;
            let chunk = &mut buf[pos..pos + n];
            self.window[at..at + n].copy_from_slice(chunk);
            chunk.copy_from_slice(&self.out[self.filled..self.filled + n]);
            self.advance(n);
            pos += n;
        }
    }

    /// Accounts for `n` samples already copied into the window: spreads the tail work, runs the boundary.
    fn advance(&mut self, n: usize) {
        self.filled += n;
        let tail = self.filter.partitions() - 1;
        let target = tail * self.filled / self.block;
        debug_assert!(target <= tail && self.tail_done <= target);
        let bins = self.block + 1;
        let (first, last) = (self.tail_done + 1, target);
        // Partitions whose input spectrum predates the last reset (`k > valid`) see silence: skipped,
        // and counted as done below.
        for k in first..=last.min(self.valid) {
            // Age k lives `k - 1` slots behind the newest.
            let slot = (self.ring_newest + tail + 1 - k) % tail;
            mac(
                &mut self.acc,
                self.filter.partition(k),
                &self.ring[slot * bins..(slot + 1) * bins],
            );
        }
        self.tail_done = target.max(self.tail_done);
        if self.filled == self.block {
            self.boundary(tail);
        }
    }

    /// Block complete: transform it, add partition 0, invert, stage the next output block.
    fn boundary(&mut self, tail: usize) {
        let b = self.block;
        debug_assert_eq!(
            self.tail_done, tail,
            "tail MACs must all be done by the boundary"
        );
        self.fft_buf.copy_from_slice(&self.window);
        self.window.copy_within(b.., 0);
        let ok = self.filter.forward.process_with_scratch(
            &mut self.fft_buf,
            &mut self.current,
            &mut self.scratch,
        );
        debug_assert!(ok.is_ok());
        mac(&mut self.acc, self.filter.partition(0), &self.current);
        let ok = self.filter.inverse.process_with_scratch(
            &mut self.acc,
            &mut self.fft_buf,
            &mut self.scratch,
        );
        debug_assert!(ok.is_ok());
        self.out.copy_from_slice(&self.fft_buf[b..]);
        self.acc.fill(ZERO);
        if tail > 0 {
            // The oldest slot (age `tail`) is no longer needed: reuse it for the newest spectrum.
            self.ring_newest = (self.ring_newest + 1) % tail;
            let bins = b + 1;
            let at = self.ring_newest * bins;
            self.ring[at..at + bins].copy_from_slice(&self.current);
            self.valid = (self.valid + 1).min(tail);
        }
        self.filled = 0;
        self.tail_done = 0;
    }

    /// `(samples received in the block, tail partitions accumulated)`, for the spreading tests.
    #[cfg(test)]
    pub(super) fn spread_state(&self) -> (usize, usize) {
        (self.filled, self.tail_done)
    }
}

/// `acc += h * x` over equal-length spectra.
#[inline]
fn mac(acc: &mut [Complex<f64>], h: &[Complex<f64>], x: &[Complex<f64>]) {
    for ((a, h), x) in acc.iter_mut().zip(h).zip(x) {
        a.re += h.re * x.re - h.im * x.im;
        a.im += h.re * x.im + h.im * x.re;
    }
}
