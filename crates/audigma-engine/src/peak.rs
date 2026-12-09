//! Two-pass true inter-sample peak analysis (`Design.md §4.4`).
//!
//! Because the PCM polyphase SRC, the parametric EQ and the 2^K half-band FIR interpolation
//! cascade are Linear and Time-Invariant (LTI), scaling pre-SRC input by gain G scales
//! reconstructed peaks entering the modulator by exactly G.
//!
//! Pass 1 evaluates only the LTI interpolation cascade (after the EQ, so its boost and preamp
//! are part of the measurement) to measure the true inter-sample peak `P` in dBFS, solving
//! `gain_db = min(configured_gain_db, L - M - P)` per Design.md §4.4.

use crate::crossfeed_slew::CrossfeedControls;
use crate::hooks::HookControls;
use crate::loudness_slew::LoudnessControls;
use crate::offline_feed::{InputFeeder, latency_output_samples};
use crate::processor::TileProcessor;
use crate::traits::{AudioInput, EngineError};
use audigma_dsp::CompiledEq;
use audigma_dsp::config::DspConfiguration;

/// Peak analysis measurement result from Pass 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pass1PeakResult {
    /// True inter-sample peak amplitude in linear units (1.0 = 0 dBFS).
    pub peak_linear: f64,
    /// True inter-sample peak in dBFS (20 * log10(peak_linear)).
    pub peak_dbfs: f64,
    /// Calibrated safe pre-modulator gain in dB (`min(configured_gain_db, L - M - P)`).
    pub calibrated_gain_db: f64,
    /// Calibrated safe pre-modulator gain in linear factor (`10^(gain_db / 20)`).
    pub calibrated_gain_linear: f64,
    /// Total baseband input frames measured.
    pub total_input_frames: u64,
}

/// Measures the true inter-sample peak across the interpolation cascade.
///
/// Runs the processor's own input stage (decimation, then the static `crossfeed`, `gain_db`, SRC)
/// together with `eq`, `loudness`, and any external `hook` (what pass 2 runs, so the measured peak
/// includes them), and stops after the cascade, before any modulator. The processor must be
/// configured with an input stage (`TileProcessor::new_with_input`); `raw_dsd` selects raw DSD
/// reads when that stage decodes DSD. It is reset afterwards and `input` is rewound.
#[allow(clippy::too_many_arguments)]
pub fn measure_true_peak_pass1(
    input: &mut dyn AudioInput,
    processor: &mut TileProcessor,
    raw_dsd: bool,
    eq: Option<&CompiledEq>,
    loudness: Option<LoudnessControls>,
    crossfeed: Option<CrossfeedControls>,
    hook: HookControls<'_>,
    gain_db: f64,
    dsp_config: &DspConfiguration,
) -> Result<Pass1PeakResult, EngineError> {
    if !input.can_rewind() {
        return Err(EngineError::TwoPassRequiresSeekableInput);
    }

    let mult = processor.rate_multiplier();
    let linear_gain = DspConfiguration::compute_linear_gain(gain_db, false);
    let mut feeder = InputFeeder::new(
        processor,
        raw_dsd,
        eq,
        loudness,
        crossfeed,
        hook,
        dsp_config.safety_margin_db,
    );
    let mut max_peak = 0.0f64;
    let mut total_frames = 0u64;

    let mut scan = |processor: &TileProcessor| {
        for ch in 0..2 {
            for &sample in processor.channel_pcm(ch) {
                max_peak = max_peak.max(sample.abs());
            }
        }
    };

    while let Some(frames_read) = feeder.read(processor, input)? {
        total_frames += frames_read as u64;
        if feeder.process(processor, linear_gain, true)? > 0 {
            scan(processor);
        }
    }

    // Flush the whole latency (the input's own decoder, input stage, convolution, hooks, cascade)
    // with digital silence, so the response to the last input samples is scanned too.
    let delay_frames = latency_output_samples(processor, input, raw_dsd)?.div_ceil(mult) + 48;
    let mut flushed = 0;
    while flushed < delay_frames {
        let chunk = (delay_frames - flushed).min(feeder.silence_capacity());
        flushed += feeder.process_silence(processor, chunk, linear_gain, true)?;
        scan(processor);
    }

    // Reset worker pool filters back to initial clean state
    processor.reset()?;

    // Rewind input stream back to timestamp 0 for Pass 2
    input.rewind()?;

    // Compute peak in dBFS
    let peak_linear = max_peak.max(1e-12);
    let peak_dbfs = 20.0 * peak_linear.log10();
    let calibrated_gain_db = dsp_config.resolve_two_pass_gain_db(peak_dbfs - gain_db);
    let calibrated_gain_linear = 10.0f64.powf(calibrated_gain_db / 20.0);

    Ok(Pass1PeakResult {
        peak_linear,
        peak_dbfs,
        calibrated_gain_db,
        calibrated_gain_linear,
        total_input_frames: total_frames,
    })
}
