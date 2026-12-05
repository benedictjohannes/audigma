//! Offline output is aligned with the input and its tail is not cut.
//!
//! The pipeline delays the signal by the input stage (decimation, SRC) and the cascade. The conversion
//! discards that whole latency at the start and flushes it at the end, so an input frame `n` appears at
//! output sample `n * f_out / f_in`, and an impulse in the last input frames still comes out.

use std::io::Cursor;

use audigma_dsp::{DitherType, PcmRateHz, SampleFormat};
use audigma_engine::OfflinePipeline;
use audigma_engine::traits::{MockAudioInput, SeekableSink};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, OutputTransport, PeakAnalysisMode, Settings};

/// Left channel of the conversion of `frames` input frames holding one impulse at `at`.
fn convert(in_rate: PcmRateHz, out_rate: PcmRateHz, frames: usize, at: usize) -> Vec<f32> {
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let target = settings.target.as_mut().unwrap();
    target.pcm_rate_hz = Some(out_rate);
    target.sample_format = Some(SampleFormat::F32);
    target.dither = Some(DitherType::None);
    settings.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
    settings.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::SinglePass;
    let mut left = vec![0.0; frames];
    left[at] = 0.5;
    let right = left.clone();
    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(frames as u64), Some(16));
    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out = Cursor::new(Vec::new());
    OfflinePipeline::prepare(settings, in_rate)
        .unwrap()
        .run(&mut input, Box::new(SeekableSink(&mut out)))
        .unwrap();
    hound::WavReader::new(Cursor::new(out.into_inner()))
        .unwrap()
        .samples::<f32>()
        .map(Result::unwrap)
        .step_by(2)
        .collect()
}

fn peak(x: &[f32]) -> (usize, f32) {
    x.iter()
        .enumerate()
        .map(|(i, v)| (i, v.abs()))
        .fold((0, 0.0), |best, v| if v.1 > best.1 { v } else { best })
}

#[test]
fn impulse_lands_at_its_scaled_position_and_the_tail_is_kept() {
    // SRC then 1x, decimation, SRC then a 2x cascade.
    for (in_hz, out_hz) in [(44_100u32, 48_000u32), (96_000, 48_000), (44_100, 96_000)] {
        let (in_rate, out_rate) = (
            PcmRateHz::new(in_hz).unwrap(),
            PcmRateHz::new(out_hz).unwrap(),
        );
        let ratio = f64::from(out_hz) / f64::from(in_hz);
        // The sampled peak depends on where the impulse falls between output samples; positions a
        // whole number of `period` frames apart fall at the same phase, so peaks are comparable.
        let gcd = (1..=in_hz.min(out_hz))
            .rev()
            .find(|d| in_hz % d == 0 && out_hz % d == 0)
            .unwrap();
        let period = (in_hz / gcd) as usize;
        let periods = 8000 / period;
        let frames = periods * period + 3;
        let expected_len = (frames as f64 * ratio).round() as usize;

        // In the middle: aligned with the input.
        let at = periods / 2 * period;
        let out = convert(in_rate, out_rate, frames, at);
        assert_eq!(out.len(), expected_len, "{in_hz} -> {out_hz}: length");
        let (index, mid_peak) = peak(&out);
        assert!(mid_peak > 0.05, "{in_hz} -> {out_hz}: no response");
        let expected = at as f64 * ratio;
        assert!(
            (index as f64 - expected).abs() <= 1.5,
            "{in_hz} -> {out_hz}: peak at {index}, expected {expected:.1}"
        );

        // Three frames from the end: the response is flushed, not cut off.
        let at = periods * period;
        let out = convert(in_rate, out_rate, frames, at);
        assert_eq!(out.len(), expected_len);
        let (index, end_peak) = peak(&out);
        let expected = at as f64 * ratio;
        assert!(
            (index as f64 - expected).abs() <= 1.5,
            "{in_hz} -> {out_hz}: end peak at {index}, expected {expected:.1}"
        );
        assert!(
            (end_peak - mid_peak).abs() < 0.01 * mid_peak,
            "{in_hz} -> {out_hz}: end peak {end_peak} vs {mid_peak}"
        );
    }
}
