//! An offline conversion with `[eq] phase = "linear"` keeps its length and its alignment: the stage's
//! delay is part of the pipeline latency, so the conversion discards it at the start and flushes it at
//! the end, with and without a chain.

use std::collections::BTreeMap;
use std::io::Cursor;

use audigma_dsp::{DitherType, EqFilterType, FilterPhase, PcmRateHz, SampleFormat};
use audigma_engine::OfflinePipeline;
use audigma_engine::traits::{MockAudioInput, SeekableSink};
use audigma_format::AudioStreamInfo;
use audigma_settings::{
    EqConfig, EqFilterConfig, EqPreset, OutputContainer, OutputTransport, PeakAnalysisMode,
    Settings, TargetRateFamily,
};

/// Left channel of the conversion of `frames` frames holding one impulse at `at`. `eq`: `None` leaves
/// the EQ section out, `Some(phase)` selects a +6 dB peak at 1 kHz in that phase.
fn convert(
    in_rate: PcmRateHz,
    out_rate: PcmRateHz,
    frames: usize,
    at: usize,
    eq: Option<FilterPhase>,
) -> Vec<f32> {
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let target = settings.target.as_mut().unwrap();
    target.pcm_rate_hz = Some(out_rate);
    // The default offline target is the 48 kHz family, which overrides `pcm_rate_hz`.
    target.rate_family = if out_rate.get().is_multiple_of(441) {
        TargetRateFamily::Hz44100
    } else {
        TargetRateFamily::Hz48000
    };
    target.sample_format = Some(SampleFormat::F32);
    target.dither = Some(DitherType::None);
    settings.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
    settings.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::SinglePass;
    if let Some(phase) = eq {
        settings.eq = Some(EqConfig {
            enabled: None,
            phase: Some(phase),
            primary: Some("boost".into()),
            overlay: None,
            presets: BTreeMap::from([(
                "boost".to_string(),
                EqPreset {
                    description: None,
                    graphical: None,
                    filters: vec![EqFilterConfig {
                        filter_type: EqFilterType::Peaking,
                        freq_hz: 1_000.0,
                        gain_db: Some(6.0),
                        q: Some(2.0),
                        channels: None,
                    }],
                },
            )]),
        });
    }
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

/// The impulse comes out where it went in (scaled to the output rate), the output has the expected
/// length, and an impulse in the last frames is not cut: the symmetric FIR puts the response's centre
/// at the impulse, and the delay it adds is trimmed and flushed.
#[test]
fn linear_eq_keeps_length_and_alignment() {
    for (in_hz, out_hz) in [
        (44_100u32, 48_000u32),
        (96_000, 48_000),
        (44_100, 96_000),
        (44_100, 44_100),
        (44_100, 88_200),
    ] {
        let (in_rate, out_rate) = (
            PcmRateHz::new(in_hz).unwrap(),
            PcmRateHz::new(out_hz).unwrap(),
        );
        let ratio = f64::from(out_hz) / f64::from(in_hz);
        // Whole phase periods of the 147-frame rational ratio, plus 3 (as in the alignment test).
        let frames = 54 * 147 + 3;
        let expected_len = (frames as f64 * ratio).round() as usize;
        for eq in [None, Some(FilterPhase::Minimum), Some(FilterPhase::Linear)] {
            let tag = format!("{in_hz} -> {out_hz}, eq {eq:?}");
            let at = 147 * 27;
            let out = convert(in_rate, out_rate, frames, at, eq);
            assert_eq!(out.len(), expected_len, "{tag}: length");
            let (index, height) = peak(&out);
            assert!(height > 0.05, "{tag}: no response");
            let expected = at as f64 * ratio;
            assert!(
                (index as f64 - expected).abs() <= 1.5,
                "{tag}: peak at {index}, expected {expected:.1}"
            );

            // The last frames: the response must still be there after the flush.
            let late = convert(in_rate, out_rate, frames, frames - 3, eq);
            assert_eq!(late.len(), expected_len, "{tag}: late length");
            let (index, height) = peak(&late);
            assert!(height > 0.05, "{tag}: the tail was cut");
            assert!(
                (index as f64 - (frames - 3) as f64 * ratio).abs() <= 1.5,
                "{tag}: late peak at {index}"
            );
        }
    }
}
