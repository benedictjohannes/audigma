//! The per-channel real-time stage.

use std::sync::Arc;

use realfft::num_complex::Complex;

use super::ConvolutionFilter;
use super::state::ConvolverState;

/// A zero-filled vector with a write to every page: an allocator may hand out lazily mapped zero pages
/// (`calloc`), and a plain fill after it can be elided, so the writes are volatile. The first-touch page
/// faults then happen here, not on the real-time thread.
pub(super) fn zeroed<T: Copy>(zero: T, len: usize) -> Vec<T> {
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
    state: ConvolverState,
}

/// The state's token for the one filter a [`Convolver`] ever runs.
const FILTER_ID: u64 = 0;

impl Convolver {
    /// Builds the stage for one channel. Allocates; call off the real-time thread.
    pub fn new(filter: Arc<ConvolutionFilter>) -> Self {
        let state = ConvolverState::with_plans(
            filter.block_size(),
            filter.partitions(),
            0,
            filter.forward.clone(),
            filter.scratch_len(),
        );
        Self { filter, state }
    }

    /// The filter this stage runs.
    pub fn filter(&self) -> &Arc<ConvolutionFilter> {
        &self.filter
    }

    /// Latency in samples (the filter's block size).
    pub fn latency_samples(&self) -> usize {
        self.filter.block_size()
    }

    /// Clears all signal state to silence in O(B), whatever the IR length (see [`ConvolverState::reset`]).
    pub fn reset(&mut self) {
        self.state.reset();
    }

    /// Writes `input` convolved with the taps and delayed by [`Self::latency_samples`] into `output`.
    /// `input.len()` may be anything from 0 and must equal `output.len()` (panics otherwise).
    pub fn process(&mut self, input: &[f64], output: &mut [f64]) {
        self.state
            .process_with(&self.filter, FILTER_ID, input, output);
    }

    /// In-place variant of [`Self::process`].
    pub fn process_in_place(&mut self, buf: &mut [f64]) {
        self.state
            .process_in_place_with(&self.filter, FILTER_ID, buf);
    }

    /// `(samples received in the block, tail partitions accumulated)`, for the spreading tests.
    #[cfg(test)]
    pub(super) fn spread_state(&self) -> (usize, usize) {
        self.state.spread_state()
    }
}

/// `acc += h * x` over equal-length spectra.
#[inline]
pub(super) fn mac(acc: &mut [Complex<f64>], h: &[Complex<f64>], x: &[Complex<f64>]) {
    for ((a, h), x) in acc.iter_mut().zip(h).zip(x) {
        a.re += h.re * x.re - h.im * x.im;
        a.im += h.re * x.im + h.im * x.re;
    }
}
