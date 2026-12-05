use audigma_engine::traits::{AudioInput, AudioOutput};
use audigma_io::stdio::{StdioAudioInput, StdioAudioOutput};
use std::io::Write;

#[test]
fn test_stdio_input_and_output_basics() {
    let out = StdioAudioOutput::new();
    assert!(!out.can_seek());

    // Input metadata
    let in_stream = StdioAudioInput::new(
        audigma_dsp::config::SampleFormat::S16Le,
        audigma_dsp::PcmRateHz::PCM_44100,
        2,
    );
    assert!(!in_stream.can_rewind());
    assert_eq!(
        in_stream.info().sample_rate,
        audigma_dsp::PcmRateHz::PCM_44100
    );
    assert_eq!(in_stream.info().original_channels, 2);
}

#[test]
fn test_file_input_and_output_seekability() {
    let temp_dir = std::env::temp_dir();
    let test_file = temp_dir.join("audigma_test_out.raw");

    let mut out = audigma_io::file::FileAudioOutput::create(&test_file).unwrap();
    assert!(out.can_seek());
    out.write_all(b"test").unwrap();
    out.flush().unwrap();

    let _ = std::fs::remove_file(test_file);
}

#[test]
fn test_file_audio_input_dsf_reading_and_decimation() {
    let temp_dir = tempfile::tempdir().unwrap();
    let dsf_path = temp_dir.path().join("test_in.dsf");

    let bit_rate = audigma_dsp::DsdBitRateHz::DSD128;
    let num_bytes = 8192; // 2 blocks of 4096
    let left_bytes: Vec<u8> = (0..num_bytes).map(|i| (i % 256) as u8).collect();
    let right_bytes: Vec<u8> = (0..num_bytes).map(|i| ((i + 77) % 256) as u8).collect();

    let dsf_file_bytes = audigma_format::dsf::pack_stereo_dsf_file(
        bit_rate,
        &left_bytes,
        &right_bytes,
        audigma_format::dsf::DsfBitOrder::LsbFirst,
        audigma_format::dsf::DsfPadMode::SpecZero,
    )
    .expect("pack dsf file");
    std::fs::write(&dsf_path, &dsf_file_bytes).unwrap();

    let mut file_in = audigma_io::file::FileAudioInput::open(&dsf_path).expect("open dsf input");
    assert!(file_in.info().is_dsd());
    assert_eq!(file_in.info().dsd_bit_rate, Some(bit_rate));
    assert!(file_in.can_rewind());

    // 1. Read raw DSD bytes
    let mut read_l = vec![0u8; 4096];
    let mut read_r = vec![0u8; 4096];
    let bytes_read = file_in
        .read_dsd_bytes(&mut [&mut read_l, &mut read_r])
        .expect("read dsd bytes");
    assert_eq!(bytes_read, 4096);
    assert_eq!(&read_l[..], &left_bytes[..4096]);
    assert_eq!(&read_r[..], &right_bytes[..4096]);

    // 2. Rewind
    file_in.rewind().expect("rewind");

    // 3. Read PCM decimated frames (default 0.0 dB gain: unity, abs <= 1.0)
    let mut pcm_l = vec![0.0f64; 256];
    let mut pcm_r = vec![0.0f64; 256];
    let pcm_read = file_in
        .read_stereo(&mut pcm_l, &mut pcm_r)
        .expect("read stereo decimated");
    assert_eq!(pcm_read, 256);
    for &s in &pcm_l {
        assert!(s.is_finite() && s.abs() <= 1.0);
    }

    // 4. Also verify unity (0.0 dB) gain with open_with_dsd_gain
    let mut file_in_unity = audigma_io::file::FileAudioInput::open_with_dsd_gain(&dsf_path, 0.0)
        .expect("open dsf unity");
    let mut pcm_u_l = vec![0.0f64; 256];
    let mut pcm_u_r = vec![0.0f64; 256];
    let read_u = file_in_unity
        .read_stereo(&mut pcm_u_l, &mut pcm_u_r)
        .expect("read stereo unity");
    assert_eq!(read_u, 256);
    for &s in &pcm_u_l {
        assert!(s.is_finite() && s.abs() <= 1.0);
    }
}

#[test]
fn test_offline_pipeline_dsf_to_dsf_same_rate_remodulation() {
    let temp_dir = tempfile::tempdir().unwrap();
    let in_dsf_path = temp_dir.path().join("in_dsd256.dsf");
    let out_dsf_path = temp_dir.path().join("out_dsd256.dsf");

    let bit_rate = audigma_dsp::DsdBitRateHz::DSD256;
    let num_bytes = 8192; // 2 blocks
    // DSD idle pattern: a valid zero-signal stream.
    let left_bytes: Vec<u8> = vec![0x69; num_bytes];
    let right_bytes: Vec<u8> = vec![0x69; num_bytes];

    let dsf_file_bytes = audigma_format::dsf::pack_stereo_dsf_file(
        bit_rate,
        &left_bytes,
        &right_bytes,
        audigma_format::dsf::DsfBitOrder::LsbFirst,
        audigma_format::dsf::DsfPadMode::SpecZero,
    )
    .expect("pack dsf file");
    std::fs::write(&in_dsf_path, &dsf_file_bytes).unwrap();

    let mut file_in = audigma_io::file::FileAudioInput::open(&in_dsf_path).expect("open dsf");
    let file_out = audigma_io::file::FileAudioOutput::create(&out_dsf_path).expect("create dsf");

    // The default offline target is DSD256: same rate as the input, remodulated.
    let settings =
        audigma_settings::Settings::default_offline(audigma_settings::OutputContainer::Dsf);
    let pipeline = audigma_engine::OfflinePipeline::prepare(settings, file_in.info().sample_rate)
        .expect("prepare pipeline");

    let report = pipeline
        .run(&mut file_in, Box::new(file_out))
        .expect("run remodulation");

    assert_eq!(report.target_format, audigma_dsp::config::TargetFormat::Dsd);
    assert_eq!(report.overload_count, 0);

    // Read back output DSF file
    let out_bytes = std::fs::read(&out_dsf_path).expect("read out dsf");
    let (header, out_l, out_r) =
        audigma_format::dsf::parse_stereo_dsf_file(&out_bytes).expect("valid out dsf");
    assert_eq!(header.bit_rate, bit_rate);
    assert_eq!(header.sample_count_per_channel, report.total_output_frames);
    assert_eq!(out_l.len() as u64 * 8, report.total_output_frames);
    assert_eq!(out_r.len() as u64 * 8, report.total_output_frames);
}

#[test]
fn test_offline_pipeline_dsf_remodulation_dsd64_to_dsd256() {
    let temp_dir = tempfile::tempdir().unwrap();
    let in_dsf_path = temp_dir.path().join("in_dsd64.dsf");
    let out_dsf_path = temp_dir.path().join("out_dsd256.dsf");

    let bit_rate_in = audigma_dsp::DsdBitRateHz::DSD64;
    let num_bytes = 4096; // 1 block
    let left_bytes: Vec<u8> = vec![0x69; num_bytes]; // DSD silence pattern
    let right_bytes: Vec<u8> = vec![0x69; num_bytes];

    let dsf_file_bytes = audigma_format::dsf::pack_stereo_dsf_file(
        bit_rate_in,
        &left_bytes,
        &right_bytes,
        audigma_format::dsf::DsfBitOrder::LsbFirst,
        audigma_format::dsf::DsfPadMode::SpecZero,
    )
    .expect("pack dsf file");
    std::fs::write(&in_dsf_path, &dsf_file_bytes).unwrap();

    let mut file_in = audigma_io::file::FileAudioInput::open(&in_dsf_path).expect("open dsf");
    let file_out = audigma_io::file::FileAudioOutput::create(&out_dsf_path).expect("create dsf");

    // Target is DSD256
    let settings =
        audigma_settings::Settings::default_offline(audigma_settings::OutputContainer::Dsf);
    let pipeline = audigma_engine::OfflinePipeline::prepare(settings, file_in.info().sample_rate)
        .expect("prepare pipeline");

    let report = pipeline
        .run(&mut file_in, Box::new(file_out))
        .expect("run remodulation");

    assert_eq!(report.target_format, audigma_dsp::config::TargetFormat::Dsd);
    assert_eq!(report.overload_count, 0);

    // Read back output DSF file
    let out_bytes = std::fs::read(&out_dsf_path).expect("read out dsf");
    let (header, _, _) =
        audigma_format::dsf::parse_stereo_dsf_file(&out_bytes).expect("valid out dsf");
    assert_eq!(header.bit_rate.get(), 11_289_600); // DSD256
}

#[test]
fn test_offline_pipeline_dsf_decimation_to_wav() {
    let temp_dir = tempfile::tempdir().unwrap();
    let in_dsf_path = temp_dir.path().join("in_dsd64.dsf");
    let out_wav_path = temp_dir.path().join("out.wav");

    let bit_rate_in = audigma_dsp::DsdBitRateHz::DSD64;
    let num_bytes = 4096;
    let left_bytes: Vec<u8> = vec![0x69; num_bytes];
    let right_bytes: Vec<u8> = vec![0x69; num_bytes];

    let dsf_file_bytes = audigma_format::dsf::pack_stereo_dsf_file(
        bit_rate_in,
        &left_bytes,
        &right_bytes,
        audigma_format::dsf::DsfBitOrder::LsbFirst,
        audigma_format::dsf::DsfPadMode::SpecZero,
    )
    .expect("pack dsf file");
    std::fs::write(&in_dsf_path, &dsf_file_bytes).unwrap();

    let mut file_in = audigma_io::file::FileAudioInput::open(&in_dsf_path).expect("open dsf");
    let file_out = audigma_io::file::FileAudioOutput::create(&out_wav_path).expect("create wav");

    let settings =
        audigma_settings::Settings::default_offline(audigma_settings::OutputContainer::Wav);
    let pipeline = audigma_engine::OfflinePipeline::prepare(settings, file_in.info().sample_rate)
        .expect("prepare pipeline");

    let report = pipeline
        .run(&mut file_in, Box::new(file_out))
        .expect("run wav decimation");

    assert_eq!(report.target_format, audigma_dsp::config::TargetFormat::Pcm);

    // Read back with hound
    let reader = hound::WavReader::open(&out_wav_path).expect("valid wav header");
    let spec = reader.spec();
    assert_eq!(spec.channels, 2);
    assert_eq!(spec.sample_rate, 192000);
}

/// Offline conversion of a DSF must give the same output whether the file reader decodes
/// DSD to PCM itself (`prepare`) or the workers decode raw DSD like the live loop
/// (`prepare_for_input`).
#[test]
fn test_offline_dsf_raw_dsd_worker_decode_matches_reader_decode() {
    use audigma_engine::traits::{AudioInput, SeekableSink};
    use audigma_settings::{OutputContainer, PeakAnalysisMode, Settings};

    let temp_dir = tempfile::tempdir().unwrap();
    let dsf_path = temp_dir.path().join("in_dsd64.dsf");

    // First-order sigma-delta bitstream of a 1 kHz sine (MSB-first within each byte).
    let num_bytes = 4096 * 3;
    let mut bits = Vec::with_capacity(num_bytes * 8);
    let (mut integ, mut prev) = (0.0f64, 0.0f64);
    for i in 0..num_bytes * 8 {
        let x = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 2_822_400.0).sin();
        integ += x - prev;
        prev = if integ >= 0.0 { 1.0 } else { -1.0 };
        bits.push(prev > 0.0);
    }
    let bytes: Vec<u8> = bits
        .chunks(8)
        .map(|c| c.iter().fold(0u8, |b, &bit| (b << 1) | bit as u8))
        .collect();
    let dsf = audigma_format::dsf::pack_stereo_dsf_file(
        audigma_dsp::DsdBitRateHz::DSD64,
        &bytes,
        &bytes,
        audigma_format::dsf::DsfBitOrder::MsbFirst,
        audigma_format::dsf::DsfPadMode::SpecZero,
    )
    .expect("pack dsf");
    std::fs::write(&dsf_path, &dsf).unwrap();

    let convert = |raw: bool| {
        let mut input = audigma_io::file::FileAudioInput::open(&dsf_path).unwrap();
        assert!(input.dsd_decode_config().is_some());
        let mut settings = Settings::default_offline(OutputContainer::Wav);
        settings.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::TwoPass;
        let pipeline = if raw {
            audigma_engine::OfflinePipeline::prepare_for_input(settings, &input, None)
        } else {
            audigma_engine::OfflinePipeline::prepare(settings, input.info().sample_rate)
        }
        .unwrap();
        let mut out = std::io::Cursor::new(Vec::new());
        let report = pipeline
            .run(&mut input, Box::new(SeekableSink(&mut out)))
            .unwrap();
        (out.into_inner(), report)
    };

    let (decoded_bytes, decoded_report) = convert(false);
    let (raw_bytes, raw_report) = convert(true);
    assert!(raw_report.total_output_frames > 0);
    assert_eq!(
        raw_report.total_input_frames,
        decoded_report.total_input_frames
    );
    assert_eq!(raw_report.applied_gain_db, decoded_report.applied_gain_db);
    assert_eq!(raw_bytes, decoded_bytes);
}

/// Offline conversion of a DSF is aligned with the source on both decode paths: a DSD pulse comes
/// out where it is in the source. Both decoders delay the signal (the reader's own on the decoded
/// path, the workers' on the raw path); the conversion must discard exactly that delay, so equal
/// output of the two paths alone would not catch both being off by the same amount.
#[test]
fn test_offline_dsf_pulse_is_aligned_with_the_source_on_both_decode_paths() {
    use audigma_dsp::{DitherType, SampleFormat};
    use audigma_engine::traits::SeekableSink;
    use audigma_settings::{OutputContainer, OutputTransport, PeakAnalysisMode, Settings};

    const BYTES: usize = 4096 * 8;
    const PULSE_BYTE: usize = BYTES / 2;
    const PULSE_BYTES: usize = 8;
    let temp_dir = tempfile::tempdir().unwrap();
    // Balanced idle pattern (no DC), with an optional run of all-ones bytes: a short positive pulse.
    let write_dsf = |name: &str, pulse: bool| {
        let mut bytes = vec![0x69u8; BYTES];
        if pulse {
            bytes[PULSE_BYTE..PULSE_BYTE + PULSE_BYTES].fill(0xFF);
        }
        let dsf = audigma_format::dsf::pack_stereo_dsf_file(
            audigma_dsp::DsdBitRateHz::DSD64,
            &bytes,
            &bytes,
            audigma_format::dsf::DsfBitOrder::MsbFirst,
            audigma_format::dsf::DsfPadMode::SpecZero,
        )
        .unwrap();
        let path = temp_dir.path().join(name);
        std::fs::write(&path, dsf).unwrap();
        path
    };
    let (idle_path, pulse_path) = (write_dsf("idle.dsf", false), write_dsf("pulse.dsf", true));

    // Left channel, F32 without dither at a fixed gain: the conversion is linear.
    let convert = |path: &std::path::Path, raw: bool| -> (Vec<f64>, u32) {
        let mut input = audigma_io::file::FileAudioInput::open(path).unwrap();
        let mut settings = Settings::default_offline(OutputContainer::Wav);
        let target = settings.target.as_mut().unwrap();
        target.sample_format = Some(SampleFormat::F32);
        target.dither = Some(DitherType::None);
        settings.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
        settings.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::SinglePass;
        let pipeline = if raw {
            audigma_engine::OfflinePipeline::prepare_for_input(settings, &input, None)
        } else {
            audigma_engine::OfflinePipeline::prepare(settings, input.info().sample_rate)
        }
        .unwrap();
        let mut out = std::io::Cursor::new(Vec::new());
        pipeline
            .run(&mut input, Box::new(SeekableSink(&mut out)))
            .unwrap();
        let reader = hound::WavReader::new(std::io::Cursor::new(out.into_inner())).unwrap();
        let rate = reader.spec().sample_rate;
        let left = reader
            .into_samples::<f32>()
            .step_by(2)
            .map(|s| f64::from(s.unwrap()))
            .collect();
        (left, rate)
    };

    for raw in [false, true] {
        let (idle, rate) = convert(&idle_path, raw);
        let (pulse, _) = convert(&pulse_path, raw);
        // The pulse's response alone; every filter on the path is symmetric, so its centroid is
        // where the pulse's centre lands.
        let response: Vec<f64> = pulse.iter().zip(&idle).map(|(p, i)| p - i).collect();
        let (num, den) = response
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(num, den), (j, v)| {
                (num + j as f64 * v, den + v)
            });
        let centre = num / den;
        let centre_bit = (PULSE_BYTE * 8) as f64 + (PULSE_BYTES * 8 - 1) as f64 / 2.0;
        let expected = centre_bit * f64::from(rate) / 2_822_400.0;
        // Whole output samples are discarded, so up to half a sample of rounding remains.
        assert!(
            (centre - expected).abs() <= 0.5,
            "raw = {raw}: pulse centre at {centre:.3}, expected {expected:.3}"
        );
    }
}
