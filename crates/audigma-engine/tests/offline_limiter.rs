//! The safety limiter in `convert`: its delay is trimmed and flushed like every other stage's, so an
//! idle limiter leaves the output as it is; a converged two-pass DSD conversion never engages it
//! (`M > 0`); and a hot single-pass conversion stays under full scale, where the PCM over counter
//! shows what it prevents.
//!
//! A DSD conversion is not compared bit for bit: with the limiter, the modulator first sees the
//! delay line's `D * m` samples of silence, so its dither and state are elsewhere when the music
//! starts.

use std::io::Cursor;

use audigma_dsp::{DsdMultiplier, LimiterStats, PcmRateHz, SampleFormat};
use audigma_engine::traits::{MockAudioInput, SeekableSink};
use audigma_engine::{OfflinePipeline, OfflineReport};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, OutputTransport, PeakAnalysisMode, Settings};

/// A decaying tone burst that starts well after zero, so a misalignment shows as a shift.
fn burst(rate: PcmRateHz, amplitude: f64, phase: f64) -> Vec<f64> {
    let rate = f64::from(rate.get());
    (0..(0.25 * rate) as usize)
        .map(|i| {
            let t = i as f64 / rate;
            let envelope = if t < 0.02 {
                0.0
            } else {
                (-(t - 0.02) * 25.0).exp()
            };
            amplitude * envelope * (2.0 * std::f64::consts::PI * 1_234.0 * t + phase).sin()
        })
        .collect()
}

fn convert(
    settings: Settings,
    rate: PcmRateHz,
    amplitude: f64,
    limiter: bool,
) -> (Vec<u8>, OfflineReport) {
    let pipeline = OfflinePipeline::prepare(settings, rate)
        .unwrap()
        .with_limiter(limiter)
        .unwrap();
    let (left, right) = (burst(rate, amplitude, 0.0), burst(rate, amplitude, 1.0));
    let info = AudioStreamInfo::new_pcm(rate, 2, Some(left.len() as u64), Some(16));
    let mut input = MockAudioInput::new(info, left, right, true);
    let mut out = Cursor::new(Vec::new());
    let report = pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out)))
        .unwrap();
    (out.into_inner(), report)
}

fn pcm_settings(target_rate: PcmRateHz, preamp_db: f64) -> Settings {
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let target = settings.target.as_mut().unwrap();
    target.pcm_rate_hz = Some(target_rate);
    target.sample_format = Some(SampleFormat::F32);
    target.dither = Some(audigma_dsp::DitherType::None);
    settings.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
    settings.gain.as_mut().unwrap().preamp_db = preamp_db;
    settings
}

fn wav_f32(bytes: Vec<u8>) -> Vec<u32> {
    hound::WavReader::new(Cursor::new(bytes))
        .unwrap()
        .samples::<f32>()
        .map(|x| x.unwrap().to_bits())
        .collect()
}

#[test]
fn an_idle_limiter_leaves_a_pcm_conversion_identical() {
    for (in_rate, target) in [
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_176400),
        (PcmRateHz::PCM_48000, PcmRateHz::PCM_88200),
    ] {
        let (plain, plain_report) = convert(pcm_settings(target, 0.0), in_rate, 0.5, false);
        let (with, with_report) = convert(pcm_settings(target, 0.0), in_rate, 0.5, true);
        assert_eq!(
            with_report.total_output_frames,
            plain_report.total_output_frames
        );
        assert_eq!(wav_f32(with), wav_f32(plain), "{in_rate} -> {target}");
        assert_eq!(plain_report.limiter, None);
        assert_eq!(with_report.limiter, Some([LimiterStats::default(); 2]));
    }
}

#[test]
fn a_converged_two_pass_dsd_conversion_never_engages_the_limiter() {
    let in_rate = PcmRateHz::PCM_44100;
    let settings = || {
        let mut settings = Settings::default_offline(OutputContainer::Dsf);
        settings.target.as_mut().unwrap().dsd_rate = Some(DsdMultiplier::Dsd128);
        let gain = settings.gain.as_mut().unwrap();
        gain.peak_analysis = PeakAnalysisMode::TwoPass;
        // Ask for more than fits, so two-pass places the peak at `L - M`.
        gain.preamp_db = 6.0;
        assert!(gain.dsd_safety_margin_db > 0.0);
        settings
    };
    let (plain, plain_report) = convert(settings(), in_rate, 0.9, false);
    let (with, with_report) = convert(settings(), in_rate, 0.9, true);
    assert!(with_report.peak_converged);
    // Pass 1 measures ahead of the limiter: the same peak and gain.
    assert_eq!(
        with_report.measured_peak_dbfs,
        plain_report.measured_peak_dbfs
    );
    assert_eq!(with_report.applied_gain_db, plain_report.applied_gain_db);
    assert!(with_report.applied_gain_db < 6.0);
    assert_eq!(with_report.limiter, Some([LimiterStats::default(); 2]));
    assert_eq!(with_report.overload_count, 0);
    // The delay is trimmed: the same length.
    let samples = |bytes: &[u8]| {
        audigma_format::dsf::parse_stereo_dsf_file(bytes)
            .unwrap()
            .0
            .sample_count_per_channel
    };
    assert_eq!(samples(&with), samples(&plain));
    assert_eq!(
        with_report.total_output_frames,
        plain_report.total_output_frames
    );
}

#[test]
fn a_hot_pcm_conversion_stays_at_full_scale_and_the_overs_are_counted() {
    let (in_rate, target) = (PcmRateHz::PCM_44100, PcmRateHz::PCM_176400);
    // 0.4 at +9 dB is about 1.13: over full scale.
    let (plain, plain_report) = convert(pcm_settings(target, 9.0), in_rate, 0.4, false);
    let (with, with_report) = convert(pcm_settings(target, 9.0), in_rate, 0.4, true);
    let peak = |samples: &[u32]| {
        samples
            .iter()
            .map(|&x| f32::from_bits(x).abs())
            .fold(0.0, f32::max)
    };
    assert!(peak(&wav_f32(plain)) > 1.1);
    assert!(peak(&wav_f32(with)) <= 1.0);
    assert!(plain_report.pcm_over_counts.iter().all(|&n| n > 0));
    assert_eq!(with_report.pcm_over_counts, [0, 0]);
    let [left, right] = with_report.limiter.unwrap();
    assert!(left.over_blocks > 0 && right.over_blocks > 0);
    assert!(left.engagements > 0);
    assert_eq!(left.engaged_blocks, right.engaged_blocks);
    assert_eq!(left.min_gain, right.min_gain);
}
