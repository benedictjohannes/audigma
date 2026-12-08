//! Linear-phase EQ rendering: one fixed-length symmetric FIR per channel from the analog prototypes.
//!
//! # Why this shape
//!
//! - **Length.** `N = 16384 k - 1` taps with `k = block_size_for_rate(rate) / 512` (16383, 32767, 65535,
//!   131071 at 44.1/48, 88.2/96, 176.4/192, 352.8/384 kHz). `N` is odd (a Type I FIR): an even length
//!   (Type II) forces a zero at Nyquist, which breaks high shelves, and has a half-sample delay. Scaling
//!   `N` with the block size keeps the partition count `P = ceil(N / B)` at 32 and the frequency resolution
//!   and the latency in seconds constant within a rate family; it is also what lets every EQ filter at a
//!   rate share one input-spectrum history in the crossfade ([`crate::convolution::ConvolverState`]).
//! - **Target.** The product of the filters' analog prototype magnitudes ([`EqFilter::prototype_magnitude`]),
//!   the response the IIR realisation is also measured against, sampled exactly up to Nyquist: no corner
//!   clamp, no matched-design warp. For a graphical preset the filters are its compensated sections, so the
//!   linear and minimum-phase realisations differ in phase only.
//! - **Rendering.** Frequency sampling on `M = next_pow2(8 N)` points DC..Nyquist, a zero-phase inverse real
//!   FFT, the `N` taps centred on the impulse, a Kaiser window with `beta = 3`. The oversampled grid keeps
//!   the time aliasing of the sampled response below the window's own error; `beta = 3` was chosen by a
//!   sweep of window, length and filter bandwidth, as the best trade of main-lobe width (how narrow a band
//!   resolves) against ripple.
//! - **Resolution limit.** The FIR cannot resolve a band narrower than about its main lobe: a filter with
//!   `fc / Q` below [`EQ_LINEAR_MIN_BANDWIDTH_HZ`] is realised with a larger error and is reported by
//!   [`EqFilter::linear_warning`]. A notch is realised only as deep as the window allows.

use realfft::RealFftPlanner;
use realfft::num_complex::Complex;

use crate::convolution::block_size_for_rate;
use crate::rates::PcmRateHz;

use super::EqFilter;

/// Kaiser window shape of the rendered FIR.
pub const EQ_LINEAR_KAISER_BETA: f64 = 3.0;
/// Grid oversampling of the rendered response: the frequency grid has `next_pow2(8 N)` points.
pub const EQ_LINEAR_GRID_OVERSAMPLING: usize = 8;
/// A filter with `fc / Q` below this many Hz resolves poorly in the linear-phase FIR
/// ([`EqFilter::linear_warning`]).
pub const EQ_LINEAR_MIN_BANDWIDTH_HZ: f64 = 20.0;

/// Number of taps `N` of the linear-phase EQ FIR at `rate`: `16384 k - 1`, `k = B / 512`.
pub fn linear_taps(rate: PcmRateHz) -> usize {
    16384 * (block_size_for_rate(rate.get()) / 512) - 1
}

/// Delay of the linear-phase FIR in samples, `(N - 1) / 2` (an integer, `8192 k - 1`).
pub fn linear_delay_samples(rate: PcmRateHz) -> usize {
    (linear_taps(rate) - 1) / 2
}

/// Total delay of the linear-phase EQ stage in samples: the FIR's centre delay plus the block delay `B` of
/// the partitioned convolution. This is also the length of the pure-delay path that stands for "no EQ".
pub fn linear_stage_delay_samples(rate: PcmRateHz) -> usize {
    linear_delay_samples(rate) + block_size_for_rate(rate.get())
}

/// Why a filter is reported under `phase = "linear"`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LinearWarning {
    /// `fc / Q` (`bandwidth_hz`) is below [`EQ_LINEAR_MIN_BANDWIDTH_HZ`]; `max_error_db` is the worst
    /// magnitude error class measured for that bandwidth against the analog prototype over 20 Hz to
    /// 20 kHz (a lower bound below 5 Hz, where the filter is essentially unresolved).
    NarrowBand {
        bandwidth_hz: f64,
        max_error_db: f64,
    },
    /// An all-pass has `|H| = 1`: a linear-phase (zero-phase) realisation is the identity, so the
    /// filter has no effect.
    AllPass,
}

/// Renders the linear-phase FIR of the product of `filters`' prototype magnitudes at `rate`:
/// [`linear_taps`] taps, centre at [`linear_delay_samples`], DC gain and everything else exactly as
/// designed (no preamp). Filters are not validated; the caller selects the ones that apply to the channel.
/// An empty list (or all-pass / flat only) gives a unit impulse at the centre.
///
/// Off the real-time thread; allocates `M` reals plus `M / 2 + 1` complex values (about 2 MB at 44.1 kHz,
/// 16 MB at 384 kHz).
pub fn render_linear_taps(filters: &[&EqFilter], rate: PcmRateHz) -> Vec<f64> {
    let n = linear_taps(rate);
    let centre = (n - 1) / 2;
    let grid = (EQ_LINEAR_GRID_OVERSAMPLING * n).next_power_of_two();
    let bin_hz = f64::from(rate.get()) / grid as f64;
    let inverse = RealFftPlanner::<f64>::new().plan_fft_inverse(grid);
    // Real target at every bin DC..Nyquist; the inverse transform of a real spectrum is the zero-phase
    // (even) impulse response.
    let mut spectrum: Vec<Complex<f64>> = (0..=grid / 2)
        .map(|j| {
            let hz = j as f64 * bin_hz;
            Complex::new(
                filters.iter().map(|f| f.prototype_magnitude(hz)).product(),
                0.0,
            )
        })
        .collect();
    let mut even = vec![0.0; grid];
    let mut scratch = inverse.make_scratch_vec();
    inverse
        .process_with_scratch(&mut spectrum, &mut even, &mut scratch)
        .expect("sizes match the plan");
    // Reading `even[|i - centre|]` makes the taps exactly symmetric whatever the round-off, and the
    // window is symmetric by construction.
    let norm = 1.0 / grid as f64 / bessel_i0(EQ_LINEAR_KAISER_BETA);
    (0..n)
        .map(|i| {
            let k = i.abs_diff(centre);
            let r = k as f64 / centre as f64;
            let window = bessel_i0(EQ_LINEAR_KAISER_BETA * (1.0 - r * r).max(0.0).sqrt());
            even[k] * window * norm
        })
        .collect()
}

/// Modified Bessel function of the first kind, order 0, by its power series (converges fast for the
/// small arguments of a Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let q = 0.25 * x * x;
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1..60 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < 1e-17 * sum {
            break;
        }
    }
    sum
}
