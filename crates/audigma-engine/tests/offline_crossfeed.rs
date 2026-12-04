//! The crossfeed offline: a static stage on the decimated input, run by pass 1 as well as pass 2.

use std::f64::consts::PI;
use std::io::Cursor;

use audigma_dsp::PcmRateHz;
use audigma_dsp::crossfeed::{Crossfeed, CrossfeedParams};
use audigma_engine::traits::{MockAudioInput, SeekableSink};
use audigma_engine::{EngineError, OfflinePipeline};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, PeakAnalysisMode, Settings};

const RATE: PcmRateHz = PcmRateHz::PCM_44100;

/// A tone with 20 ms raised-cosine fades, so the onset adds no overshoot of its own.
fn faded_tone(freq_hz: f64, amplitude: f64) -> Vec<f64> {
    let rate = f64::from(RATE.get());
    let len = (0.3 * rate) as usize;
    let fade = (0.02 * rate) as usize;
    (0..len)
        .map(|i| {
            let edge = i.min(len - 1 - i);
            let envelope = if edge < fade {
                0.5 - 0.5 * (PI * edge as f64 / fade as f64).cos()
            } else {
                1.0
            };
            amplitude * envelope * (2.0 * PI * freq_hz * i as f64 / rate).sin()
        })
        .collect()
}

fn two_pass_settings() -> Settings {
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let gain = settings.gain.as_mut().unwrap();
    gain.peak_analysis = PeakAnalysisMode::TwoPass;
    gain.preamp_db = 0.0;
    settings
}

/// Pass 1's measured peak with `crossfeed`; `anti` feeds `R = -L`, else `R = L`.
fn measured_peak(crossfeed: Option<CrossfeedParams>, tone: &[f64], anti: bool) -> f64 {
    let right: Vec<f64> = tone.iter().map(|x| if anti { -x } else { *x }).collect();
    let info = AudioStreamInfo::new_pcm(RATE, 2, Some(tone.len() as u64), Some(16));
    let mut input = MockAudioInput::new(info, tone.to_vec(), right, true);
    let mut pipeline = OfflinePipeline::prepare(two_pass_settings(), RATE).unwrap();
    if let Some(params) = crossfeed {
        pipeline = pipeline.with_crossfeed(params).unwrap();
    }
    let mut out = Cursor::new(Vec::new());
    pipeline
        .run(&mut input, Box::new(SeekableSink(&mut out)))
        .unwrap()
        .measured_peak_dbfs
        .unwrap()
}

/// The two-pass peak moves by the stage's realised gain on the tone, for both inter-channel phases.
#[test]
fn two_pass_peak_includes_the_crossfeed() {
    let freq = 300.0;
    let tone = faded_tone(freq, 0.5);
    for params in [CrossfeedParams::BAUER_DEFAULT, CrossfeedParams::MEIER] {
        let response = Crossfeed::realise(&params, RATE).response(freq, RATE);
        let flat = measured_peak(None, &tone, false);
        for (anti, gain) in [
            (false, (response.direct + response.cross).abs()),
            (true, (response.direct - response.cross).abs()),
        ] {
            let change = measured_peak(Some(params), &tone, anti) - flat;
            let expected = 20.0 * gain.log10();
            assert!(
                (change - expected).abs() < 0.3,
                "{:?} anti={anti}: {change} dB, expected {expected}",
                params.variant
            );
        }
    }
}

#[test]
fn with_crossfeed_refuses_out_of_range_parameters() {
    let pipeline = OfflinePipeline::prepare(two_pass_settings(), RATE).unwrap();
    assert!(matches!(
        pipeline.with_crossfeed(CrossfeedParams::bauer(50.0, 6.0)),
        Err(EngineError::Pipeline(_))
    ));
}
