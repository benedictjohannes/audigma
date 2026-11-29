use audigma_dsp::DsdMultiplier;
use audigma_dsp::config::TargetFormat;
use audigma_dsp::{
    DitherType, DsdBitRateHz, HalfBandDecimationCascade, Modulator, ModulatorNtf, OverloadPolicy,
    PcmRateHz, max_stable_input_dbfs,
};
use audigma_engine::traits::{MockAudioInput, SeekableSink, StreamSink};
use audigma_engine::{EngineError, OfflinePipeline};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, PeakAnalysisMode, Settings};
use std::f64::consts::PI;
use std::io::Cursor;

fn generate_synthetic_stereo_sine(
    sample_rate: PcmRateHz,
    duration_secs: f64,
    frequency_hz: f64,
    amplitude: f64,
) -> (Vec<f64>, Vec<f64>) {
    let num_samples = (sample_rate.get() as f64 * duration_secs).round() as usize;
    let mut left = Vec::with_capacity(num_samples);
    let mut right = Vec::with_capacity(num_samples);

    let dt = 1.0 / sample_rate.get() as f64;
    for i in 0..num_samples {
        let t = i as f64 * dt;
        let s_l = amplitude * (2.0 * PI * frequency_hz * t).sin();
        let s_r = amplitude * (2.0 * PI * frequency_hz * t + PI * 0.5).sin(); // 90 degree phase shift
        left.push(s_l);
        right.push(s_r);
    }

    (left, right)
}

#[test]
fn test_offline_pipeline_dsf_conversion_trim_to_duration() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.1, 1000.0, 0.5);
    let total_frames = left.len() as u64;

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let settings = Settings::default_offline(OutputContainer::Dsf);
    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion run failed");

    assert_eq!(report.input_rate, in_rate);
    assert_eq!(report.target_format, TargetFormat::Dsd);
    assert_eq!(report.total_input_frames, total_frames);
    assert_eq!(report.overload_count, 0);

    // Verify DSF container bytes
    let dsf_bytes = out_buffer.into_inner();
    assert!(dsf_bytes.len() > 92);
    assert_eq!(&dsf_bytes[0..4], b"DSD ");

    // Parse DSF header via audigma_format
    let (header, _, _) =
        audigma_format::dsf::parse_stereo_dsf_file(&dsf_bytes).expect("valid DSF file");
    assert_eq!(header.channels, 2);
    assert_eq!(header.bit_rate.get(), 11_289_600); // DSD256

    // In TrimToDuration, exact sample count matches input duration (total_frames * 256)
    let expected_dsd_samples = total_frames * 256;
    assert_eq!(header.sample_count_per_channel, expected_dsd_samples);
}

#[test]
fn test_offline_pipeline_dsf_conversion_dsd512() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.5);
    let total_frames = left.len() as u64;

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let mut settings = Settings::default_offline(OutputContainer::Dsf);
    settings.target.as_mut().unwrap().dsd_rate = Some(DsdMultiplier::Dsd512);
    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion run failed");

    assert_eq!(report.input_rate, in_rate);
    assert_eq!(report.target_format, TargetFormat::Dsd);
    assert_eq!(report.total_input_frames, total_frames);
    assert_eq!(report.overload_count, 0);

    // Verify DSF container bytes
    let dsf_bytes = out_buffer.into_inner();
    assert!(dsf_bytes.len() > 92);
    assert_eq!(&dsf_bytes[0..4], b"DSD ");

    // Parse DSF header via audigma_format
    let (header, _, _) =
        audigma_format::dsf::parse_stereo_dsf_file(&dsf_bytes).expect("valid DSF file");
    assert_eq!(header.channels, 2);
    assert_eq!(header.bit_rate.get(), 22_579_200); // DSD512

    // In TrimToDuration, exact sample count matches input duration (total_frames * 512)
    let expected_dsd_samples = total_frames * 512;
    assert_eq!(header.sample_count_per_channel, expected_dsd_samples);
}

#[test]
fn test_offline_pipeline_wav_conversion_two_pass() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.95);
    let total_frames = left.len() as u64;

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let mut settings = Settings::default_offline(OutputContainer::Wav);
    // Configure two-pass peak analysis
    if let Some(ref mut gain) = settings.gain {
        gain.peak_analysis = PeakAnalysisMode::TwoPass;
        gain.preamp_db = 0.0;
    }

    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");
    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion failed");

    assert_eq!(report.total_input_frames, total_frames);
    assert!(report.measured_peak_dbfs.is_some());
    let measured_peak = report.measured_peak_dbfs.unwrap();
    // Inter-sample transient peak of abruptly started sine wave is captured accurately around +0.57 dBFS
    assert!((measured_peak - 0.57).abs() < 0.1);
    // PCM targets are limited by full scale (L = 0 dBFS), so with no safety margin (M applies to DSD only) the two-pass
    // gain is 0 - P, with no modulator profile attenuation.
    assert!((report.applied_gain_db - (-measured_peak)).abs() < 0.01);

    // Read back with hound
    let wav_bytes = out_buffer.into_inner();
    let reader = hound::WavReader::new(Cursor::new(wav_bytes)).expect("valid WAV header");
    let spec = reader.spec();
    assert_eq!(spec.sample_rate, 192000);
    assert_eq!(spec.channels, 2);
}

#[test]
fn test_offline_pipeline_flac_conversion() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 440.0, 0.7);
    let total_frames = left.len() as u64;

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let settings = Settings::default_offline(OutputContainer::Flac);
    let pipeline = OfflinePipeline::prepare(settings, in_rate)
        .expect("prepare failed")
        .with_container(OutputContainer::Flac);
    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion failed");

    assert_eq!(report.total_input_frames, total_frames);

    let flac_bytes = out_buffer.into_inner();
    assert!(flac_bytes.len() > 4);
    assert_eq!(&flac_bytes[0..4], b"fLaC");
}

#[test]
fn test_offline_pipeline_rejects_nonseekable_output_for_dsf() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.01, 1000.0, 0.5);

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(left.len() as u64), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let dummy_sink = StreamSink(Vec::new()); // Non-seekable stream (e.g. stdout)

    let settings = Settings::default_offline(OutputContainer::Dsf);
    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");

    let err = pipeline
        .run(&mut input, Box::new(dummy_sink))
        .expect_err("must reject non-seekable output for DSF");

    match err {
        EngineError::SeekableOutputRequired { container } => {
            assert_eq!(container, "dsf");
        }
        other => panic!("expected SeekableOutputRequired, got: {other:?}"),
    }
}

#[test]
fn test_offline_pipeline_rejects_unseekable_input_for_two_pass() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.01, 1000.0, 0.5);

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(left.len() as u64), Some(16));

    // allow_rewind = false (simulates unseekable stdin stream)
    let mut input = MockAudioInput::new(info, left, right, false);
    let mut out_buffer = Cursor::new(Vec::new());

    let mut settings = Settings::default_offline(OutputContainer::Wav);
    if let Some(ref mut gain) = settings.gain {
        gain.peak_analysis = PeakAnalysisMode::TwoPass;
    }

    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");
    let err = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect_err("must reject unseekable input in two-pass mode");

    match err {
        EngineError::TwoPassRequiresSeekableInput => {}
        other => panic!("expected TwoPassRequiresSeekableInput, got: {other:?}"),
    }
}

#[test]
fn test_offline_pipeline_cross_family_48k_to_dsd256() {
    let in_rate = PcmRateHz::PCM_48000;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.5);
    let total_frames = left.len() as u64;

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    // Target is DSD256 (44.1k family: 11.2896 MHz), requiring 48k -> 44.1k rational SRC
    let settings = Settings::default_offline(OutputContainer::Dsf);
    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("cross-family conversion failed");

    assert_eq!(report.input_rate, in_rate);
    assert_eq!(report.target_format, TargetFormat::Dsd);
    assert_eq!(report.overload_count, 0);

    let dsf_bytes = out_buffer.into_inner();
    let (header, _, _) =
        audigma_format::dsf::parse_stereo_dsf_file(&dsf_bytes).expect("valid DSF file");
    assert_eq!(header.bit_rate.get(), 11_289_600);
}

#[test]
fn test_offline_pipeline_cross_family_192k_to_dsd256() {
    let in_rate = PcmRateHz::PCM_192000;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.5);
    let total_frames = left.len() as u64;

    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(24));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    // Target is DSD256 (44.1k family: 11.2896 MHz), requiring 192k -> 44.1k rational SRC
    let settings = Settings::default_offline(OutputContainer::Dsf);
    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("192k to DSD256 conversion failed");

    assert_eq!(report.input_rate, in_rate);
    assert_eq!(report.target_format, TargetFormat::Dsd);
    assert_eq!(report.overload_count, 0);

    let dsf_bytes = out_buffer.into_inner();
    let (header, _, _) =
        audigma_format::dsf::parse_stereo_dsf_file(&dsf_bytes).expect("valid DSF file");
    assert_eq!(header.bit_rate.get(), 11_289_600);
}

/// A 1 kHz-ish sine at `level_dbfs`, modulated to DSD at `bit_rate` with a production modulator.
///
/// The period is a whole number of bits, a multiple of 64, so it is also a whole number of
/// samples at every decimated rate the decoder below uses. Returns the MSB-first bytes.
fn modulate_sine_to_dsd(
    bit_rate: DsdBitRateHz,
    level_dbfs: f64,
    period_bits: usize,
    total_bits: usize,
) -> Vec<u8> {
    // The shipped modulator with the highest stable input level at this rate.
    let (order, ntf, limit) = (1..=u8::MAX)
        .flat_map(|order| {
            ModulatorNtf::ALL.into_iter().filter_map(move |ntf| {
                max_stable_input_dbfs(order, bit_rate, ntf)
                    .ok()
                    .map(|l| (order, ntf, l))
            })
        })
        .fold(None::<(u8, ModulatorNtf, f64)>, |best, c| match best {
            Some(b) if b.2 >= c.2 => Some(b),
            _ => Some(c),
        })
        .expect("a shipped modulator at this rate");
    assert!(limit >= level_dbfs, "source level exceeds modulator limit");
    let mut modulator = Modulator::new(
        order,
        ntf,
        bit_rate,
        DitherType::Tpdf,
        OverloadPolicy::MuteRecover,
    )
    .expect("source modulator");
    modulator.set_dither_seed(54_321);

    let amp = 10.0_f64.powf(level_dbfs / 20.0);
    let mut bytes = vec![0u8; total_bits / 8];
    let mut scratch = vec![0.0; 32_768];
    let mut offset = 0usize;
    for chunk in bytes.chunks_mut(scratch.len() / 8) {
        let samples = &mut scratch[..chunk.len() * 8];
        for (i, s) in samples.iter_mut().enumerate() {
            let phase = ((offset + i) % period_bits) as f64 / period_bits as f64;
            *s = amp * (2.0 * PI * phase).sin();
        }
        modulator.process_tile_bytes(samples, chunk).unwrap();
        offset += samples.len();
    }
    bytes
}

/// Decodes MSB-first DSD bytes with the production decimation cascade down to `pcm_rate`
/// and returns the amplitude (dBFS) of the tone with `period_bits` bits per cycle.
///
/// The first `skip_bits` are discarded (filter and DC-blocker settling); the rest is trimmed to
/// a whole number of tone periods, so the single-bin DFT has no leakage from the tone itself.
fn dsd_tone_level_dbfs(
    bytes: &[u8],
    bit_rate: DsdBitRateHz,
    pcm_rate: PcmRateHz,
    period_bits: usize,
    skip_bits: usize,
) -> f64 {
    let stages = bit_rate
        .power_of_two_decimation_stages_to(pcm_rate)
        .expect("decimation stages") as usize;
    let divider = 1usize << stages;
    let bits: Vec<f64> = bytes
        .iter()
        .flat_map(|&b| {
            (0..8)
                .rev()
                .map(move |i| if (b >> i) & 1 == 1 { 1.0 } else { -1.0 })
        })
        .collect();
    let mut cascade = HalfBandDecimationCascade::new(stages, bits.len());
    let mut pcm = vec![0.0; bits.len() / divider];
    let n = cascade.process_tile(&bits, &mut pcm).unwrap();
    pcm.truncate(n);

    let period = period_bits / divider;
    assert_eq!(period * divider, period_bits);
    let skip = skip_bits / divider;
    let cycles = (pcm.len() - skip) / period;
    assert!(
        cycles >= 100,
        "measurement window too short: {cycles} cycles"
    );
    let window = &pcm[pcm.len() - cycles * period..];
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &x) in window.iter().enumerate() {
        let a = 2.0 * PI * (i % period) as f64 / period as f64;
        re += x * a.cos();
        im += x * a.sin();
    }
    let amplitude = 2.0 * re.hypot(im) / window.len() as f64;
    20.0 * amplitude.log10()
}

/// Same-rate DSD -> DSD runs the processed path at every volume: no bit-exact shortcut at 0 dB,
/// so the tone level is `source + L - M` at 0 dB and 1 dB lower at -1 dB, with no step between.
fn check_same_rate_remodulation(bit_rate: DsdBitRateHz) {
    const LEVEL_DBFS: f64 = -6.0;
    // Tolerance: source and output are decoded by the same cascade, so its 1 kHz response
    // cancels; what is left is the remodulator's in-band noise and the DFT estimate's noise
    // (both measured below 0.001 dB). 0.05 dB is far above that and far below the 1 dB step.
    const TOLERANCE_DB: f64 = 0.05;

    let rate_hz = bit_rate.get() as usize;
    let period_bits = (rate_hz / 1000 / 64) * 64;
    // 0.2 s of audio, a whole number of periods and of tile bytes.
    let total_bits = (rate_hz / 5 / period_bits) * period_bits;
    let total_bits = total_bits.div_ceil(32_768) * 32_768;
    let skip_bits = total_bits / 4;
    let source = modulate_sine_to_dsd(bit_rate, LEVEL_DBFS, period_bits, total_bits);

    let run = |volume_db: f64| {
        let info = AudioStreamInfo::new_dsd(bit_rate, 2, Some(total_bits as u64));
        let pcm_rate = info.sample_rate;
        let mut input = MockAudioInput::new_dsd(info, source.clone(), source.clone(), true);
        let mut out_buffer = Cursor::new(Vec::new());

        let mut settings = Settings::default_offline(OutputContainer::Dsf);
        settings.target.as_mut().unwrap().dsd_rate = bit_rate.dsd_multiplier();
        let pipeline = OfflinePipeline::prepare_for_input(settings, &input, None)
            .expect("prepare failed")
            .with_user_volume_db(volume_db);
        let dsp = pipeline.plan().dsp_config.clone();
        let report = pipeline
            .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
            .expect("same-rate DSD run failed");

        assert_eq!(report.target_format, TargetFormat::Dsd);
        assert_eq!(report.overload_count, 0);

        let dsf_bytes = out_buffer.into_inner();
        let (header, out_l, _) =
            audigma_format::dsf::parse_stereo_dsf_file(&dsf_bytes).expect("valid DSF file");
        assert_eq!(header.bit_rate, bit_rate);
        let level = dsd_tone_level_dbfs(&out_l, bit_rate, pcm_rate, period_bits, skip_bits);
        (level, dsp)
    };

    let source_level = {
        let pcm_rate = AudioStreamInfo::new_dsd(bit_rate, 2, None).sample_rate;
        dsd_tone_level_dbfs(&source, bit_rate, pcm_rate, period_bits, skip_bits)
    };
    assert!(
        (source_level - LEVEL_DBFS).abs() < TOLERANCE_DB,
        "source decodes to {source_level} dBFS"
    );

    let (level_0db, dsp) = run(0.0);
    let (level_minus_1db, _) = run(-1.0);
    let expected_0db = source_level + dsp.profile_headroom_db + dsp.preamp_db;
    println!(
        "{bit_rate}: source {source_level:.4} dBFS, L-M {:.4} dB, 0 dB: {level_0db:.4} \
         (expected {expected_0db:.4}), -1 dB: {level_minus_1db:.4}",
        dsp.profile_headroom_db
    );
    assert!(
        (level_0db - expected_0db).abs() < TOLERANCE_DB,
        "0 dB: {level_0db} vs expected {expected_0db}"
    );
    assert!(
        (level_0db - level_minus_1db - 1.0).abs() < TOLERANCE_DB,
        "-1 dB step: {level_0db} -> {level_minus_1db}"
    );
}

#[test]
fn test_offline_pipeline_dsd64_to_dsd64_remodulates_with_headroom_gain() {
    check_same_rate_remodulation(DsdBitRateHz::DSD64);
}

#[test]
fn test_offline_pipeline_dsd256_to_dsd256_remodulates_with_headroom_gain() {
    check_same_rate_remodulation(DsdBitRateHz::DSD256);
}

#[test]
fn test_offline_pipeline_user_volume_layers_on_preamp() {
    let in_rate = PcmRateHz::PCM_44100;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.5);
    let total_frames = left.len() as u64;
    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(16));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let mut settings = Settings::default_offline(OutputContainer::Wav);
    if let Some(ref mut gain) = settings.gain {
        gain.peak_analysis = PeakAnalysisMode::SinglePass;
        gain.preamp_db = -3.0;
    }

    let pipeline = OfflinePipeline::prepare(settings, in_rate)
        .expect("prepare failed")
        .with_user_volume_db(-6.0);

    // User volume is additive: the configured preamp is preserved.
    assert_eq!(pipeline.plan().dsp_config.preamp_db, -3.0);
    assert_eq!(pipeline.plan().dsp_config.user_volume_db, -6.0);
    let expected_gain_db = pipeline.plan().dsp_config.total_configured_gain_db();

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion failed");

    assert!((report.applied_gain_db - expected_gain_db).abs() < 1e-9);
}

#[test]
fn test_offline_pipeline_same_family_192k_to_48k_wav() {
    let in_rate = PcmRateHz::PCM_192000;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.5);
    let total_frames = left.len() as u64;
    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(24));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let mut settings = Settings::default_offline(OutputContainer::Wav);
    if let Some(ref mut target) = settings.target {
        target.format = TargetFormat::Pcm;
        target.pcm_rate_hz = Some(PcmRateHz::PCM_48000);
        target.rate_family = audigma_settings::TargetRateFamily::Source;
    }

    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");
    assert_eq!(pipeline.topology().decimation_stages, 2);
    assert_eq!(pipeline.topology().intermediate_rate, PcmRateHz::PCM_48000);

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion failed");

    assert_eq!(report.input_rate, in_rate);
    assert_eq!(report.target_format, TargetFormat::Pcm);
    assert_eq!(report.total_input_frames, total_frames);
    // 192k / 4 = 48k frames
    assert_eq!(report.total_output_frames, total_frames / 4);
}

#[test]
fn test_offline_pipeline_same_family_176k_to_44k_wav() {
    let in_rate = PcmRateHz::PCM_176400;
    let (left, right) = generate_synthetic_stereo_sine(in_rate, 0.05, 1000.0, 0.5);
    let total_frames = left.len() as u64;
    let info = AudioStreamInfo::new_pcm(in_rate, 2, Some(total_frames), Some(24));

    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out_buffer = Cursor::new(Vec::new());

    let mut settings = Settings::default_offline(OutputContainer::Wav);
    if let Some(ref mut target) = settings.target {
        target.format = TargetFormat::Pcm;
        target.pcm_rate_hz = Some(PcmRateHz::PCM_48000); // 48k config with "source" resolves to 44.1k
        target.rate_family = audigma_settings::TargetRateFamily::Source;
    }

    let pipeline = OfflinePipeline::prepare(settings, in_rate).expect("prepare failed");
    assert_eq!(pipeline.topology().decimation_stages, 2);
    assert_eq!(pipeline.topology().intermediate_rate, PcmRateHz::PCM_44100);

    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out_buffer)))
        .expect("conversion failed");

    assert_eq!(report.input_rate, in_rate);
    assert_eq!(report.target_format, TargetFormat::Pcm);
    assert_eq!(report.total_input_frames, total_frames);
    // 176.4k / 4 = 44.1k frames
    assert_eq!(report.total_output_frames, total_frames / 4);
}
