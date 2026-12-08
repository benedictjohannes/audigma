//! Per-channel FIR convolution (room/headphone correction IRs): pure building blocks, no paths, no config.
//!
//! The pieces, in the order an embedder uses them:
//!
//! 1. [`validate_ir`]: the one shared check (zero rate, empty, longer than [`MAX_IR_SECONDS`], non-finite).
//! 2. [`resample_ir`]: off-thread conversion of a channel set from its own rate to the running rate, with
//!    one shared lead.
//! 3. [`CompiledConvolution::compile`]: per-channel prepared filters ([`ConvolutionFilter`], immutable,
//!    `Arc`-shared) plus the measured peak gain and the one preamp shared by all channels.
//! 4. [`Convolver`]: the per-channel real-time stage. It owns all mutable state and holds an
//!    `Arc<ConvolutionFilter>`.
//!
//! # Latency
//!
//! The stage is uniformly partitioned overlap-save convolution (UPOLS) with block size
//! [`block_size_for_rate`] `B`. The output is the input convolved with the taps and then delayed by exactly
//! `B` samples ([`latency_samples`]). `B` is a function of the rate only, so the latency is roughly 11.6 ms at
//! 44.1 kHz and 10.7 ms at 384 kHz, roughly constant in time.
//!
//! # Why uniform partitions with a spread tail
//!
//! One FFT of `2B` per block with the whole spectrum multiply-accumulate (MAC) at the block boundary would put
//! `P` partition MACs into one call; for a 2 s IR that is hundreds of microseconds in a single callback while
//! every other call does nothing. The tail partitions (index >= 1) only need *past* input spectra, which are
//! complete as soon as the previous boundary has passed, so their MAC is spread over the calls of the block in
//! proportion to the samples received. At the boundary only partition 0's MAC and one forward and one inverse
//! real FFT remain.

mod convolver;
mod filter;
mod resample;
mod response;
mod state;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod tests;

use thiserror::Error;

pub use convolver::Convolver;
pub use filter::{CompiledConvolution, ConvolutionFilter};
pub use resample::{ResampledIr, resample_ir, resample_lead_samples};
pub use response::{MAGNITUDE_FLOOR_DB, magnitude_db};
pub use state::{ConvolverState, Crossfade, FadePath, Incoming};

use crate::tables::SRC_TAPS_UNITY;

/// Longest accepted IR in seconds, measured at the IR's own rate.
pub const MAX_IR_SECONDS: f64 = 2.0;

/// Errors of IR validation, resampling and compilation.
#[derive(Debug, Clone, Error, PartialEq)]
pub enum ConvolutionError {
    #[error("sample rate must be non-zero")]
    ZeroRate,
    #[error("impulse response is empty")]
    EmptyIr,
    #[error("impulse response has {len} taps at {rate_hz} Hz, longer than the {max_len}-tap limit")]
    IrTooLong {
        len: usize,
        rate_hz: u32,
        max_len: usize,
    },
    #[error("impulse response sample {index} is not finite")]
    NonFiniteSample { index: usize },
    #[error("no channels to compile")]
    NoChannels,
    #[error("fixed preamp {0} dB is not finite")]
    InvalidPreamp(f64),
    #[error("cannot resample an impulse response from {in_rate_hz} Hz to {out_rate_hz} Hz")]
    UnsupportedRatio { in_rate_hz: u32, out_rate_hz: u32 },
}

/// Maximum IR length in taps at `rate_hz`: `floor(MAX_IR_SECONDS * rate_hz)`. This is the contract on a
/// *source* IR at its own rate; [`validate_ir`] enforces it.
pub fn max_ir_len(rate_hz: u32) -> usize {
    (MAX_IR_SECONDS * f64::from(rate_hz)) as usize
}

/// Longest IR [`CompiledConvolution::compile`] accepts at the running `rate_hz`: [`max_ir_len`] plus the
/// worst-case lead and tail [`resample_ir`] adds, so that every IR that passed [`validate_ir`] at its source
/// rate and was then resampled compiles. Never truncates.
///
/// Lead and tail are each about the kernel's half support, `src_taps_for_scale(scale) / 2` input samples,
/// in output samples: lead is `ceil(half * out / in)`, the tail `floor(half * out / in) + 1` at most.
/// Upsampling (`scale = 1`, 110 taps) gives `55 * out / in`, largest for the lowest source rate; the
/// supported export rates start at 44.1 kHz, so each is at most `ceil(55 * rate_hz / 44100)`. Downsampling
/// gives `(taps / 2) * scale <= 55 + scale < 56` samples each. The allowance is twice the larger of the two,
/// plus 2 for the rounding of `floor(.. * out / in) + 1`.
pub fn max_compiled_len(rate_hz: u32) -> usize {
    let up = (SRC_TAPS_UNITY / 2) as u64 * u64::from(rate_hz);
    let up = up.div_ceil(44_100) as usize;
    max_ir_len(rate_hz) + 2 * up.max(SRC_TAPS_UNITY / 2 + 1) + 2
}

/// The shared IR validation: rejects a zero rate, an empty IR, an IR longer than [`max_ir_len`] at its own
/// rate, and non-finite samples (reporting the first). Does not check channel counts.
pub fn validate_ir(rate_hz: u32, taps: &[f64]) -> Result<(), ConvolutionError> {
    validate_with_cap(rate_hz, taps, max_ir_len(rate_hz))
}

fn validate_with_cap(rate_hz: u32, taps: &[f64], max_len: usize) -> Result<(), ConvolutionError> {
    if rate_hz == 0 {
        return Err(ConvolutionError::ZeroRate);
    }
    if taps.is_empty() {
        return Err(ConvolutionError::EmptyIr);
    }
    if taps.len() > max_len {
        return Err(ConvolutionError::IrTooLong {
            len: taps.len(),
            rate_hz,
            max_len,
        });
    }
    if let Some(index) = taps.iter().position(|v| !v.is_finite()) {
        return Err(ConvolutionError::NonFiniteSample { index });
    }
    Ok(())
}

/// Block size `B` (and so the latency in samples) for a running rate: 512 up to 50 kHz, 1024 up to 100 kHz,
/// 2048 up to 200 kHz, 4096 above (44.1/48, 88.2/96, 176.4/192, 352.8/384 kHz).
pub fn block_size_for_rate(rate_hz: u32) -> usize {
    match rate_hz {
        0..=50_000 => 512,
        50_001..=100_000 => 1024,
        100_001..=200_000 => 2048,
        _ => 4096,
    }
}

/// Latency of the stage in samples at `rate_hz`; always equal to [`block_size_for_rate`].
pub fn latency_samples(rate_hz: u32) -> usize {
    block_size_for_rate(rate_hz)
}
