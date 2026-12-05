//! The FIR convolution offline: a stage that delays by `B + lead` cascade-input samples must leave the
//! conversion's length and alignment as they are without it (the delay is discarded at the start and
//! flushed at the end like the cascade's), in the single-pass loop and in two-pass pass 1.
//!
//! A unit-impulse IR at Fixed 0 dB is the identity up to the delay, so the output must equal the
//! output without a convolution up to FFT round-off.

use std::io::Cursor;
use std::sync::Arc;

use audigma_dsp::convolution::CompiledConvolution;
use audigma_dsp::{DsdMultiplier, PcmRateHz, PreampMode, SampleFormat};
use audigma_engine::traits::{MockAudioInput, SeekableSink};
use audigma_engine::{ConvolutionBank, EngineError, OfflinePipeline};
use audigma_format::AudioStreamInfo;
use audigma_settings::{
    OutputContainer, OutputTransport, PeakAnalysisMode, Settings, TargetRateFamily,
};

/// A decaying tone burst that starts well after zero, so a misalignment shows as a shift.
fn burst(rate: PcmRateHz, seconds: f64, phase: f64) -> Vec<f64> {
    let rate = f64::from(rate.get());
    (0..(seconds * rate) as usize)
        .map(|i| {
            let t = i as f64 / rate;
            let onset = (t - 0.02).max(0.0);
            let envelope = if t < 0.02 { 0.0 } else { (-onset * 25.0).exp() };
            0.4 * envelope * (2.0 * std::f64::consts::PI * 1_234.0 * t + phase).sin()
        })
        .collect()
}

fn impulse_bank(rate: PcmRateHz, channels: usize, lead: usize) -> ConvolutionBank {
    let mut taps = vec![0.0; lead + 1];
    taps[lead] = 1.0;
    let compiled = CompiledConvolution::compile(
        rate.get(),
        &vec![taps; channels],
        lead,
        PreampMode::Fixed(0.0),
    )
    .unwrap();
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), Arc::new(compiled)).unwrap();
    bank
}

fn pcm_settings(target_rate: PcmRateHz, peak: PeakAnalysisMode) -> Settings {
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let target = settings.target.as_mut().unwrap();
    target.pcm_rate_hz = Some(target_rate);
    target.sample_format = Some(SampleFormat::F32);
    target.dither = Some(audigma_dsp::DitherType::None);
    settings.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
    settings.gain.as_mut().unwrap().peak_analysis = peak;
    settings
}

fn input(rate: PcmRateHz) -> MockAudioInput {
    let left = burst(rate, 0.25, 0.0);
    let right = burst(rate, 0.25, 1.0);
    let info = AudioStreamInfo::new_pcm(rate, 2, Some(left.len() as u64), Some(16));
    MockAudioInput::new(info, left, right, true)
}

/// The conversion's output bytes and report, with `bank` when given.
fn convert(
    settings: Settings,
    rate: PcmRateHz,
    bank: Option<&ConvolutionBank>,
) -> (Vec<u8>, audigma_engine::OfflineReport) {
    let mut pipeline = OfflinePipeline::prepare(settings, rate).unwrap();
    if let Some(bank) = bank {
        pipeline = pipeline.with_convolution(bank).unwrap();
    }
    let mut out = Cursor::new(Vec::new());
    let report = pipeline
        .run(&mut input(rate), Box::new(SeekableSink(&mut out)))
        .unwrap();
    (out.into_inner(), report)
}

fn wav_f32(bytes: Vec<u8>) -> Vec<f32> {
    hound::WavReader::new(Cursor::new(bytes))
        .unwrap()
        .samples::<f32>()
        .map(Result::unwrap)
        .collect()
}

/// Same length, same alignment, equal up to FFT round-off.
fn check_pcm_identical(in_rate: PcmRateHz, target_rate: PcmRateHz, lead: usize) {
    let settings = || pcm_settings(target_rate, PeakAnalysisMode::SinglePass);
    let topology = OfflinePipeline::prepare(settings(), in_rate)
        .unwrap()
        .topology()
        .intermediate_rate;
    let bank = impulse_bank(topology, 2, lead);
    let (plain, plain_report) = convert(settings(), in_rate, None);
    let (with, with_report) = convert(settings(), in_rate, Some(&bank));
    let (plain, with) = (wav_f32(plain), wav_f32(with));
    assert_eq!(
        with_report.total_output_frames,
        plain_report.total_output_frames
    );
    assert_eq!(with.len(), plain.len());
    assert!(plain.iter().any(|x| x.abs() > 0.05), "signal vanished");
    let worst = plain
        .iter()
        .zip(&with)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    assert!(
        worst < 1e-6,
        "{in_rate} -> {target_rate}, lead {lead}: worst deviation {worst:e}"
    );
}

#[test]
fn impulse_ir_leaves_pcm_conversion_identical() {
    // Interpolation only, then with a lead.
    check_pcm_identical(PcmRateHz::PCM_44100, PcmRateHz::PCM_176400, 0);
    check_pcm_identical(PcmRateHz::PCM_44100, PcmRateHz::PCM_176400, 6);
    // A rational SRC ahead of the stage; the stage sits at the matched tier's rate.
    check_pcm_identical(PcmRateHz::PCM_48000, PcmRateHz::PCM_88200, 0);
    // Decimation, no cascade.
    check_pcm_identical(PcmRateHz::PCM_96000, PcmRateHz::PCM_48000, 3);
}

/// DSD target: the same number of output samples (the discard is aligned to a byte as today). The
/// modulator is nonlinear, so the bits themselves are not compared.
#[test]
fn impulse_ir_keeps_the_dsd_length() {
    let in_rate = PcmRateHz::PCM_44100;
    let bank = impulse_bank(in_rate, 2, 5);
    let run = |bank: Option<&ConvolutionBank>| {
        let mut settings = Settings::default_offline(OutputContainer::Dsf);
        settings.target.as_mut().unwrap().dsd_rate = Some(DsdMultiplier::Dsd128);
        let (bytes, report) = convert(settings, in_rate, bank);
        let (header, _, _) = audigma_format::dsf::parse_stereo_dsf_file(&bytes).unwrap();
        (header.sample_count_per_channel, report.total_output_frames)
    };
    let plain = run(None);
    let with = run(Some(&bank));
    assert_eq!(with, plain);
    assert_eq!(plain.0, 11_025 * 128);
}

/// Pass 1 runs the stage and flushes its delay: the same peak with and without an impulse IR.
#[test]
fn two_pass_sees_the_same_peak_with_an_impulse_ir() {
    for (in_rate, target) in [
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_176400),
        (PcmRateHz::PCM_48000, PcmRateHz::PCM_88200),
    ] {
        let settings = || pcm_settings(target, PeakAnalysisMode::TwoPass);
        let topology = OfflinePipeline::prepare(settings(), in_rate)
            .unwrap()
            .topology()
            .intermediate_rate;
        let bank = impulse_bank(topology, 2, 4);
        let (_, plain) = convert(settings(), in_rate, None);
        let (_, with) = convert(settings(), in_rate, Some(&bank));
        let (plain_peak, with_peak) = (
            plain.measured_peak_dbfs.unwrap(),
            with.measured_peak_dbfs.unwrap(),
        );
        assert!(
            (plain_peak - with_peak).abs() < 1e-6,
            "{in_rate} -> {target}: {plain_peak} vs {with_peak} dBFS"
        );
        assert!((plain.applied_gain_db - with.applied_gain_db).abs() < 1e-6);
    }
}

/// A peak that sits in the last frames of the input is still found: pass 1 flushes the whole latency
/// (input stage, convolution, cascade). Checked against the same impulse followed by silence in the
/// input itself, where nothing can be cut, with and without a stage, with and without a rational SRC
/// ahead of it.
#[test]
fn two_pass_flush_covers_the_whole_latency() {
    let in_rate = PcmRateHz::PCM_44100;
    for source_family in [true, false] {
        let settings = || {
            let mut settings = pcm_settings(PcmRateHz::PCM_88200, PeakAnalysisMode::TwoPass);
            if source_family {
                settings.target.as_mut().unwrap().rate_family = TargetRateFamily::Source;
            }
            settings
        };
        let prepared = OfflinePipeline::prepare(settings(), in_rate).unwrap();
        let topology = *prepared.topology();
        assert_eq!(topology.requires_rational_src, !source_family);
        let bank = impulse_bank(topology.intermediate_rate, 2, 4);
        // `pad` frames of silence after the impulse, which is otherwise the last input sample.
        let run = |bank: Option<&ConvolutionBank>, pad: usize| {
            let mut left = vec![0.0; 2048];
            left.extend(std::iter::once(0.5));
            left.extend(std::iter::repeat_n(0.0, pad));
            let right = left.clone();
            let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(left.len() as u64), Some(16));
            let mut input = MockAudioInput::new(info, left, right, true);
            let mut pipeline = OfflinePipeline::prepare(settings(), in_rate).unwrap();
            if let Some(bank) = bank {
                pipeline = pipeline.with_convolution(bank).unwrap();
            }
            let mut out = Cursor::new(Vec::new());
            pipeline
                .run(&mut input, Box::new(SeekableSink(&mut out)))
                .unwrap()
                .measured_peak_dbfs
                .unwrap()
        };
        let reference = run(None, 4096);
        // Far above the 1e-12 floor of an empty measurement: the impulse's response was seen.
        assert!(reference > -60.0, "no peak measured: {reference}");
        for (name, got) in [
            ("plain", run(None, 0)),
            ("convolution", run(Some(&bank), 0)),
        ] {
            assert!(
                (got - reference).abs() < 1e-6,
                "source family {source_family}, {name}: {got} vs {reference} dBFS"
            );
        }
    }
}

#[test]
fn with_convolution_refuses_a_bank_that_does_not_fit() {
    let in_rate = PcmRateHz::PCM_44100;
    let prepare = || {
        OfflinePipeline::prepare(
            pcm_settings(PcmRateHz::PCM_88200, PeakAnalysisMode::SinglePass),
            in_rate,
        )
        .unwrap()
    };
    let running = prepare().topology().intermediate_rate;
    assert_ne!(running, PcmRateHz::PCM_96000);
    // No entry for the running rate.
    let err = prepare()
        .with_convolution(&impulse_bank(PcmRateHz::PCM_96000, 2, 0))
        .err()
        .expect("must refuse");
    assert!(matches!(err, EngineError::ConvolutionRateMissing { .. }));
    // Offline is stereo.
    let err = prepare()
        .with_convolution(&impulse_bank(running, 1, 0))
        .err()
        .expect("must refuse");
    assert!(matches!(
        err,
        EngineError::ConvolutionChannelMismatch {
            expected: 2,
            found: 1
        }
    ));
}
