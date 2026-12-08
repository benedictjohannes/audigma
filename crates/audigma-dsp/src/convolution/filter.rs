//! Prepared (immutable, shareable) filters and the multi-channel compile.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use super::{ConvolutionError, block_size_for_rate, max_compiled_len, validate_with_cap};
use crate::eq::PreampMode;

/// Oversampling of the peak search grid: the zero-padded FFT has at least `PEAK_OVERSAMPLING * len` points.
const PEAK_OVERSAMPLING: usize = 8;

/// Added to the guarded peak in dB to cover FFT round-off (~1e-15 relative, so ~1e-14 dB; 1e-9 leaves five
/// orders of margin). It makes the `Auto` bound hold in floating point, not only in exact arithmetic.
pub(super) const ROUNDING_GUARD_DB: f64 = 1e-9;

/// One channel's prepared filter: the partition spectra with the preamp and the inverse-FFT normalisation
/// already folded in, plus the shared FFT plans. Immutable after construction and `Send + Sync`, so one
/// `Arc` can back any number of [`super::Convolver`]s.
///
/// Layout: `P = ceil(len / B)` partitions, each the real FFT (size `2B`, zero-padded) of `B` taps, stored as
/// `B + 1` interleaved complex `f64` bins, partition-major in one allocation: `16 * P * (B + 1)` bytes,
/// about 16 bytes per tap (twice the 8 bytes of the taps themselves).
pub struct ConvolutionFilter {
    block: usize,
    partitions: usize,
    spectra: Vec<Complex<f64>>,
    pub(super) forward: Arc<dyn RealToComplex<f64>>,
    pub(super) inverse: Arc<dyn ComplexToReal<f64>>,
}

impl std::fmt::Debug for ConvolutionFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConvolutionFilter")
            .field("block", &self.block)
            .field("partitions", &self.partitions)
            .finish_non_exhaustive()
    }
}

impl ConvolutionFilter {
    fn build(
        taps: &[f64],
        block: usize,
        scale: f64,
        forward: &Arc<dyn RealToComplex<f64>>,
        inverse: &Arc<dyn ComplexToReal<f64>>,
    ) -> Self {
        let bins = block + 1;
        let partitions = taps.len().div_ceil(block);
        let mut spectra = vec![Complex::new(0.0, 0.0); partitions * bins];
        let mut time = vec![0.0; 2 * block];
        let mut scratch = vec![Complex::new(0.0, 0.0); forward.get_scratch_len()];
        for (part, out) in taps.chunks(block).zip(spectra.chunks_mut(bins)) {
            time[..part.len()].copy_from_slice(part);
            time[part.len()..].fill(0.0);
            forward
                .process_with_scratch(&mut time, out, &mut scratch)
                .expect("sizes match the plan");
            for c in out.iter_mut() {
                *c *= scale;
            }
        }
        Self {
            block,
            partitions,
            spectra,
            forward: forward.clone(),
            inverse: inverse.clone(),
        }
    }

    /// Block size `B` (also the latency in samples).
    pub fn block_size(&self) -> usize {
        self.block
    }

    /// Number of partitions `P`.
    pub fn partitions(&self) -> usize {
        self.partitions
    }

    /// Latency in samples; equals [`Self::block_size`].
    pub fn latency_samples(&self) -> usize {
        self.block
    }

    /// Heap bytes held by the prepared spectra.
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(self.spectra.as_slice())
    }

    /// Spectrum of partition `k`: `B + 1` bins.
    #[inline]
    pub(super) fn partition(&self, k: usize) -> &[Complex<f64>] {
        let bins = self.block + 1;
        &self.spectra[k * bins..(k + 1) * bins]
    }

    /// Scratch length (in complex values) the plans need.
    pub(super) fn scratch_len(&self) -> usize {
        self.forward
            .get_scratch_len()
            .max(self.inverse.get_scratch_len())
    }
}

/// The result of compiling all channels: shareable filters and the levels they were built with.
#[derive(Debug, Clone)]
pub struct CompiledConvolution {
    /// The running rate in Hz the taps were compiled for, as passed to [`Self::compile`]. A consumer
    /// checks it against the rate it runs at: the block size, and so the latency, depend on it.
    pub rate_hz: u32,
    /// One prepared filter per input channel, preamp folded in.
    pub filters: Vec<Arc<ConvolutionFilter>>,
    /// Max over channels of the magnitude response of the taps (before preamp) in dB, taken on the
    /// zero-padded FFT grid. It is a grid *estimate*: the true peak can exceed it by up to the guard
    /// documented on [`Self::compile`]. `-inf` for all-zero taps.
    pub peak_gain_db: f64,
    /// The preamp applied to every channel, in dB.
    pub preamp_db: f64,
    /// Lead in samples of the taps (0 for taps that were not resampled), as passed to [`Self::compile`].
    pub lead_samples: usize,
}

/// Grid peak (linear) of one channel on a zero-padded real FFT of `grid` points, and the proven guard factor.
fn grid_peak(taps: &[f64], grid: usize, planner: &mut RealFftPlanner<f64>) -> (f64, f64) {
    let plan = planner.plan_fft_forward(grid);
    let mut time = vec![0.0; grid];
    time[..taps.len()].copy_from_slice(taps);
    let mut spec = plan.make_output_vec();
    let mut scratch = plan.make_scratch_vec();
    plan.process_with_scratch(&mut time, &mut spec, &mut scratch)
        .expect("sizes match the plan");
    let peak = spec.iter().map(|c| c.norm()).fold(0.0, f64::max);
    (peak, guard_factor(taps.len(), grid))
}

/// Proven upper bound on `max |H| / max over grid |H|` for `len` taps on a `grid`-point DFT:
/// `1 / cos(pi * (len - 1) / (2 * grid))`. See [`CompiledConvolution::compile`].
pub(super) fn guard_factor(len: usize, grid: usize) -> f64 {
    1.0 / (std::f64::consts::PI * (len - 1) as f64 / (2.0 * grid as f64)).cos()
}

impl CompiledConvolution {
    /// Compiles per-channel `taps` (already at the running `rate_hz`) with one preamp shared by all
    /// channels. Each channel is checked like [`super::validate_ir`], except that the length limit is
    /// [`max_compiled_len`], so any IR that passed validation at its source rate and was then resampled is
    /// accepted. `lead_samples` is the lead [`super::resample_ir`] returned (0 for taps already at the
    /// running rate); it is recorded and counted in [`Self::latency_samples`]. [`PreampMode::Fixed`] is
    /// applied verbatim (it must be finite).
    ///
    /// Off the real-time thread; allocates. All FFT planning happens here.
    ///
    /// # Peak and the strict `Auto` guarantee
    ///
    /// The peak is searched on a zero-padded real FFT of `M`, the smallest power of two at least `8 * len`
    /// points, per channel (one channel at a time to bound the transient memory: about 16 bytes per grid
    /// point, 130 MB for 2 s at 384 kHz). `peak_gain_db` is that grid maximum, an estimate.
    ///
    /// `Auto` must never leave a gain above 0 dB *between* grid points, so it adds a proven guard. Let
    /// `H(w) = sum_k h_k e^{-jwk}` with `len = N` taps and `n = (N - 1) / 2`.
    ///
    /// *Theorem (Szegő's inequality; Zygmund, Trigonometric Series II, ch. X; Ehlich and Zeller 1964 for the
    /// sampling form).* A real trigonometric polynomial `t` of degree `n` obeys `t'(x)^2 + n^2 t(x)^2 <=
    /// n^2 max|t|^2`. Hence if `t(w0) = max|t|`, then `t(w0 + x) >= max|t| * cos(n x)` for `|x| <= pi / n`.
    ///
    /// *Application.* Let `w0` maximise `|H|` and pick the phase `phi` so that `t(w) = Re(e^{j phi} e^{j w n}
    /// H(w))` equals `|H(w0)|` at `w0`. `t` has frequencies in `-n ..= n` (half-integers when `N` is even;
    /// substitute `w = 2u` to get an integer-degree polynomial of degree `N - 1` in `u`, which gives the same
    /// inequality for `n` and `x`), and `t <= |H|` everywhere. A grid point lies within `x = pi / M` of `w0`,
    /// so `max over grid |H| >= max|t| cos(n pi / M)`, i.e.
    ///
    /// `max|H| <= grid_peak / cos(pi (N - 1) / (2 M))`.
    ///
    /// With `M >= 8 N` the factor is below `1 / cos(pi / 16) = 1.0196`, a guard of at most 0.169 dB (it is
    /// 0 for a single tap and shrinks as `M` grows past `8 N`). `Auto` is
    /// `-max(0, max over channels of (grid_peak_db + guard_db))`, so the true peak after the preamp is at or
    /// below 0 dB, and a response whose guarded peak is at or below 0 dB gets exactly 0 dB.
    ///
    /// A further 1e-9 dB covers floating-point round-off of the FFT, so the bound holds in `f64` and not only
    /// in exact arithmetic. A unit impulse (exactly 0 dB) therefore gets a preamp of -1e-9 dB.
    pub fn compile<T: AsRef<[f64]>>(
        rate_hz: u32,
        channels: &[T],
        lead_samples: usize,
        preamp: PreampMode,
    ) -> Result<Self, ConvolutionError> {
        if channels.is_empty() {
            return Err(ConvolutionError::NoChannels);
        }
        if let PreampMode::Fixed(db) = preamp
            && !db.is_finite()
        {
            return Err(ConvolutionError::InvalidPreamp(db));
        }
        let cap = max_compiled_len(rate_hz);
        for ch in channels {
            validate_with_cap(rate_hz, ch.as_ref(), cap)?;
        }

        // Channels with identical taps (e.g. a broadcast mono IR) share one peak search and one
        // prepared `Arc<ConvolutionFilter>`.
        let same_as: Vec<Option<usize>> = channels
            .iter()
            .enumerate()
            .map(|(i, ch)| {
                let taps = ch.as_ref();
                channels[..i].iter().position(|prev| prev.as_ref() == taps)
            })
            .collect();

        let mut planner = RealFftPlanner::<f64>::new();
        let mut grid_peak_db = f64::NEG_INFINITY;
        let mut guarded_db = f64::NEG_INFINITY;
        for (ch, duplicate) in channels.iter().zip(&same_as) {
            if duplicate.is_some() {
                continue;
            }
            let taps = ch.as_ref();
            let grid = (PEAK_OVERSAMPLING * taps.len()).next_power_of_two().max(16);
            let (peak, guard) = grid_peak(taps, grid, &mut planner);
            let db = 20.0 * peak.log10();
            grid_peak_db = grid_peak_db.max(db);
            guarded_db = guarded_db.max(db + 20.0 * guard.log10() + ROUNDING_GUARD_DB);
        }
        let preamp_db = match preamp {
            PreampMode::Auto => 0.0 - guarded_db.max(0.0),
            PreampMode::Fixed(db) => db,
        };

        let block = block_size_for_rate(rate_hz);
        let forward = planner.plan_fft_forward(2 * block);
        let inverse = planner.plan_fft_inverse(2 * block);
        // The inverse real FFT is unnormalised: fold 1 / (2B) in with the preamp.
        let scale = 10f64.powf(preamp_db / 20.0) / (2 * block) as f64;
        let mut filters: Vec<Arc<ConvolutionFilter>> = Vec::with_capacity(channels.len());
        for (ch, duplicate) in channels.iter().zip(&same_as) {
            let filter = match duplicate {
                Some(prev) => Arc::clone(&filters[*prev]),
                None => Arc::new(ConvolutionFilter::build(
                    ch.as_ref(),
                    block,
                    scale,
                    &forward,
                    &inverse,
                )),
            };
            filters.push(filter);
        }
        Ok(Self {
            filters,
            peak_gain_db: grid_peak_db,
            preamp_db,
            rate_hz,
            lead_samples,
        })
    }

    /// Latency of the compiled stage in samples at the running rate: the stage's block delay `B` plus
    /// [`Self::lead_samples`]. The lead is a delay audigma adds (see [`super::resample_ir`]), so it counts
    /// towards the reported latency for A/V sync; [`super::Convolver::latency_samples`] is `B` only.
    pub fn latency_samples(&self) -> usize {
        self.filters[0].block_size() + self.lead_samples
    }
}
