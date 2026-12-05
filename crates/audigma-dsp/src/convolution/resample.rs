//! Offline IR resampling.

use super::{ConvolutionError, validate_ir};
use crate::fir::{src_band_limit_scale, src_prototype, src_taps_for_scale};

/// Largest number of polyphase rows (`out / gcd(in, out)`) [`resample_ir`] builds. The widest supported pair,
/// 44.1k to 384k, needs 1280.
const MAX_PHASES: u64 = 4096;

/// A set of channels resampled together, sharing one lead.
#[derive(Debug, Clone, PartialEq)]
pub struct ResampledIr {
    /// One resampled IR per input channel, in order.
    pub channels: Vec<Vec<f64>>,
    /// Samples (at the output rate) by which input tap 0 sits after output index 0; the same for every
    /// channel. Pass it to [`super::CompiledConvolution::compile`], where it counts towards the latency.
    pub lead_samples: usize,
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Kernel half support in input samples for the pair (`taps / 2` of the SRC prototype at its band-limit scale).
fn half_support(in_hz: u32, out_hz: u32) -> u64 {
    let scale = src_band_limit_scale(f64::from(in_hz), f64::from(out_hz));
    (src_taps_for_scale(scale) / 2) as u64
}

/// Lead [`resample_ir`] adds for the pair: `ceil(half * out / in)` output samples, with `half` the kernel
/// half support in input samples; 0 for equal rates. Both rates must be non-zero.
pub fn resample_lead_samples(in_hz: u32, out_hz: u32) -> usize {
    if in_hz == out_hz {
        return 0;
    }
    (half_support(in_hz, out_hz) * u64::from(out_hz)).div_ceil(u64::from(in_hz)) as usize
}

/// Length of one resampled channel: `lead + floor((len - 1 + half) * out / in) + 1`; outputs run until the
/// kernel no longer overlaps the last input.
pub(crate) fn resampled_len(len: usize, in_hz: u32, out_hz: u32) -> usize {
    if in_hz == out_hz {
        return len;
    }
    let half = half_support(in_hz, out_hz);
    resample_lead_samples(in_hz, out_hz)
        + ((len as u64 - 1 + half) * u64::from(out_hz) / u64::from(in_hz)) as usize
        + 1
}

/// Resamples a set of IR channels from `in_hz` to `out_hz`, with one shared lead. Off the real-time thread;
/// allocates.
///
/// Evaluates the SRC prototype of `Design.md §4.2` ([`crate::fir::src_prototype`], Kaiser-windowed sinc, band
/// edges on the lower of the two rates) directly at exact output instants rather than running
/// [`crate::fir::PolyphaseResampler`]:
///
/// - **Timing.** The kernel is evaluated at `(j - lead) * in_hz / out_hz` for output index `j`, so input tap
///   `n` lands at output position `lead + n * out_hz / in_hz` exactly, with no fractional group delay.
/// - **Lead.** Output index 0 is placed `lead = ceil(half * out_hz / in_hz)` samples before input tap 0
///   ([`resample_lead_samples`]; `half` is the kernel half support in input samples), so the kernel's
///   pre-ringing before tap 0 is kept and an IR whose energy starts at tap 0 (minimum phase) loses nothing.
///   The lead is a delay added by audigma and counts towards the reported latency
///   ([`super::CompiledConvolution::latency_samples`]). Equal rates have no lead and return exact copies.
/// - **Set.** All channels share the pair, hence the same lead, so they stay time-aligned. Channels of
///   different source rates cannot be one set; the caller (the settings layer) must reject mixed rates.
/// - **Tail.** Outputs run until the kernel no longer overlaps the input, so nothing is cut off. A channel
///   is `lead + floor((len - 1 + half) * out / in) + 1` long, which can exceed [`super::max_ir_len`] by lead
///   plus tail; [`super::max_compiled_len`] allows for both.
/// - **Gain.** Each polyphase row is normalised to unity DC gain (as in the streaming bank) and the result is
///   scaled by `in_hz / out_hz`: a filter's DC gain is `sum(h)`, and `n` times more taps per second would
///   otherwise multiply it by `n`.
/// - **Phases.** One row per distinct fractional position, `out / gcd(in, out)` of them (1280 for 44.1k to
///   384k, above the streaming resampler's 1024-row cap, which exists to bound a real-time bank). Ratios
///   needing more than 4096 rows are refused.
///
/// Every channel is checked by [`super::validate_ir`] at `in_hz` first; no channels is
/// [`ConvolutionError::NoChannels`].
pub fn resample_ir<T: AsRef<[f64]>>(
    channels: &[T],
    in_hz: u32,
    out_hz: u32,
) -> Result<ResampledIr, ConvolutionError> {
    if channels.is_empty() {
        return Err(ConvolutionError::NoChannels);
    }
    for ch in channels {
        validate_ir(in_hz, ch.as_ref())?;
    }
    if out_hz == 0 {
        return Err(ConvolutionError::ZeroRate);
    }
    if in_hz == out_hz {
        return Ok(ResampledIr {
            channels: channels.iter().map(|c| c.as_ref().to_vec()).collect(),
            lead_samples: 0,
        });
    }
    let g = gcd(u64::from(in_hz), u64::from(out_hz));
    let (step, phases) = ((in_hz as u64 / g) as i64, (out_hz as u64 / g) as i64);
    if phases > MAX_PHASES as i64 {
        return Err(ConvolutionError::UnsupportedRatio {
            in_rate_hz: in_hz,
            out_rate_hz: out_hz,
        });
    }
    let scale = src_band_limit_scale(f64::from(in_hz), f64::from(out_hz));
    let kernel = src_taps_for_scale(scale);
    let half = kernel / 2;
    let gain = f64::from(in_hz) / f64::from(out_hz);
    let lead = resample_lead_samples(in_hz, out_hz);

    // Row p: coefficient i weights input `n0 - half + 1 + i` for an output at `n0 + p / phases`.
    let mut bank = Vec::with_capacity(phases as usize * kernel);
    for p in 0..phases {
        let phi = p as f64 / phases as f64;
        let start = bank.len();
        for i in 0..kernel {
            bank.push(src_prototype(
                phi + half as f64 - 1.0 - i as f64,
                scale,
                kernel,
            ));
        }
        let norm = gain / bank[start..].iter().sum::<f64>();
        bank[start..].iter_mut().for_each(|c| *c *= norm);
    }

    let mut resampled: Vec<Vec<f64>> = Vec::with_capacity(channels.len());
    for (idx, ch) in channels.iter().enumerate() {
        let taps = ch.as_ref();
        if let Some(prev) = channels[..idx].iter().position(|c| c.as_ref() == taps) {
            resampled.push(resampled[prev].clone());
            continue;
        }
        let out_len = resampled_len(taps.len(), in_hz, out_hz);
        let mut out = Vec::with_capacity(out_len);
        for j in 0..out_len as i64 {
            // Output instant in input samples is `pos / phases`, negative inside the lead.
            let pos = (j - lead as i64) * step;
            let n0 = pos.div_euclid(phases);
            let row = &bank[pos.rem_euclid(phases) as usize * kernel..][..kernel];
            let first = n0 - half as i64 + 1;
            let lo = (-first).max(0) as usize;
            let hi = (taps.len() as i64 - first).clamp(0, kernel as i64) as usize;
            let mut acc = 0.0;
            for i in lo..hi {
                acc += row[i] * taps[(first + i as i64) as usize];
            }
            out.push(acc);
        }
        resampled.push(out);
    }
    Ok(ResampledIr {
        channels: resampled,
        lead_samples: lead,
    })
}
