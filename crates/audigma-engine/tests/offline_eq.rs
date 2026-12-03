//! The EQ offline: compiled at prepare, measured by two-pass pass 1, and a bad selection refused
//! before any file is opened.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::io::Cursor;

use audigma_dsp::{CompiledEq, EqFilter, EqFilterType, EqSlot, PcmRateHz, PreampMode};
use audigma_engine::traits::{MockAudioInput, SeekableSink};
use audigma_engine::{
    EngineError, InputDspConfig, InputResampling, OFFLINE_CHANNEL_POSITIONS, OfflinePipeline,
    PipelineTopology, TileProcessor, measure_true_peak_pass1,
};
use audigma_format::AudioStreamInfo;
use audigma_settings::{
    EqConfig, EqFilterConfig, EqPreset, OutputContainer, PeakAnalysisMode, Settings,
};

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

fn input(tone: &[f64]) -> MockAudioInput {
    let info = AudioStreamInfo::new_pcm(RATE, 2, Some(tone.len() as u64), Some(16));
    MockAudioInput::new(info, tone.to_vec(), tone.to_vec(), true)
}

fn two_pass_settings() -> Settings {
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let gain = settings.gain.as_mut().unwrap();
    gain.peak_analysis = PeakAnalysisMode::TwoPass;
    gain.preamp_db = 0.0;
    settings
}

fn filter(filter_type: EqFilterType, freq_hz: f64, gain_db: f64) -> EqFilterConfig {
    EqFilterConfig {
        filter_type,
        freq_hz,
        gain_db: Some(gain_db),
        q: Some(2.0),
        channels: None,
    }
}

/// `boost`: +6 dB at 1 kHz on both channels. `center`: a filter for `FC`, which a 5.1 config
/// accepts but stereo offline does not.
fn with_presets(mut settings: Settings, primary: &str) -> Settings {
    let mut center = filter(EqFilterType::Peaking, 500.0, 3.0);
    center.channels = Some(vec!["FC".into()]);
    settings.eq = Some(EqConfig {
        enabled: None,
        primary: Some(primary.into()),
        overlay: None,
        presets: BTreeMap::from([
            (
                "boost".to_string(),
                EqPreset {
                    description: None,
                    graphical: None,
                    filters: vec![filter(EqFilterType::Peaking, 1_000.0, 6.0)],
                },
            ),
            (
                "center".to_string(),
                EqPreset {
                    description: None,
                    graphical: None,
                    filters: vec![center],
                },
            ),
        ]),
    });
    settings
}

fn db(linear: f64) -> f64 {
    20.0 * linear.log10()
}

/// Pass 1 at `TileProcessor` level with a boost the preamp does not compensate: the measured
/// peak rises by the chain's gain at the tone, and the calibrated gain falls with it.
#[test]
fn pass1_peak_and_gain_include_a_boosting_eq() {
    let settings = two_pass_settings();
    let plan = settings.explain_for_input_rate(RATE).unwrap();
    let topology = PipelineTopology::resolve(RATE, plan.stream_spec.target).unwrap();
    let mut processor = TileProcessor::new_with_input(
        2,
        plan.dsp_config.phase,
        plan.dsp_config.apodization,
        topology,
        512,
        None,
        false,
        InputDspConfig {
            pcm_decimation_stages: topology.decimation_stages,
            dsd: None,
            resampling: if topology.requires_rational_src {
                InputResampling::Rational {
                    input_rate: RATE,
                    output_rate: topology.intermediate_rate,
                }
            } else {
                InputResampling::None
            },
        },
        None,
    )
    .unwrap();
    let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
    peak.gain_db = Some(6.0);
    let chain = CompiledEq::compile(
        &[peak],
        None,
        &OFFLINE_CHANNEL_POSITIONS,
        topology.intermediate_rate,
        PreampMode::Fixed(0.0),
    )
    .unwrap()
    .unwrap();

    let tone = faded_tone(1_000.0, 0.7);
    let flat = measure_true_peak_pass1(
        &mut input(&tone),
        &mut processor,
        false,
        None,
        &plan.dsp_config,
    )
    .unwrap();
    let boosted = measure_true_peak_pass1(
        &mut input(&tone),
        &mut processor,
        false,
        Some(&chain),
        &plan.dsp_config,
    )
    .unwrap();

    let expected = db(chain.magnitude(0, 1_000.0));
    assert!((expected - 6.0).abs() < 0.1, "chain gain {expected}");
    let rise = boosted.peak_dbfs - flat.peak_dbfs;
    assert!(
        (rise - expected).abs() < 0.02,
        "{rise} dB, expected {expected}"
    );
    // Flat, the configured 0 dB binds (peak about -3 dBFS). Boosted, the peak (about +3 dBFS)
    // makes `L - M - P` the binding term: PCM has L = 0, M = 0.
    assert_eq!(flat.calibrated_gain_db, 0.0, "{flat:?}");
    assert!(
        (boosted.calibrated_gain_db + boosted.peak_dbfs).abs() < 1e-9,
        "{boosted:?}"
    );
    assert!(boosted.calibrated_gain_db < -2.0, "{boosted:?}");
}

/// End to end with the config EQ (auto-preamp): the chain is compiled at prepare for the running
/// rate, and the two-pass peak moves by its realised gain at the tone, preamp included.
#[test]
fn offline_two_pass_measures_the_configured_eq() {
    let tone = faded_tone(3_000.0, 0.5);
    let run = |settings: Settings| {
        let pipeline = OfflinePipeline::prepare(settings, RATE).unwrap();
        let chain = pipeline.eq().cloned();
        let explain = pipeline.eq_explain();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(&mut input(&tone), Box::new(SeekableSink(&mut out)))
            .unwrap();
        (report, chain, explain)
    };
    let (flat, no_chain, no_explain) = run(two_pass_settings());
    assert!(no_chain.is_none() && no_explain.is_none());
    let (eq, chain, explain) = run(with_presets(two_pass_settings(), "boost"));
    let chain = chain.unwrap();
    let explain = explain.unwrap();

    assert_eq!(explain.primary.as_deref(), Some("boost"));
    assert_eq!(explain.overlay, None);
    assert_eq!(explain.running_rate, chain.rate());
    assert!((explain.peak_gain_db - 6.0).abs() < 0.1, "{explain:?}");
    assert_eq!(explain.preamp_db, -explain.peak_gain_db);

    let expected = db(chain.magnitude(0, 3_000.0));
    assert!(expected < -3.0, "chain gain at 3 kHz {expected}");
    let change = eq.measured_peak_dbfs.unwrap() - flat.measured_peak_dbfs.unwrap();
    assert!(
        (change - expected).abs() < 0.02,
        "{change} dB, expected {expected}"
    );
}

fn settings_error_path(error: EngineError) -> String {
    match error {
        EngineError::Settings(e) => e.path().unwrap().to_string(),
        other => panic!("expected a settings error, got {other:?}"),
    }
}

/// D12/D5: an unknown preset or a token other than FL/FR is refused with no input rate and no
/// file, and `prepare` refuses the same.
#[test]
fn offline_refuses_an_unknown_preset_or_a_non_stereo_token_before_any_file() {
    let mut settings = with_presets(Settings::default_offline(OutputContainer::Wav), "boost");
    OfflinePipeline::check_eq(&settings).unwrap();
    assert!(
        OfflinePipeline::prepare(settings.clone(), RATE)
            .unwrap()
            .eq()
            .is_some()
    );

    settings.set_eq_slot(EqSlot::Overlay, Some("nope".into()));
    let refused = OfflinePipeline::check_eq(&settings).unwrap_err();
    assert_eq!(settings_error_path(refused), "eq.overlay");
    let refused = OfflinePipeline::prepare(settings.clone(), RATE)
        .err()
        .unwrap();
    assert_eq!(settings_error_path(refused), "eq.overlay");

    settings.set_eq_slot(EqSlot::Overlay, Some("center".into()));
    let refused = OfflinePipeline::check_eq(&settings).unwrap_err();
    assert_eq!(
        settings_error_path(refused),
        "eq.presets.center.filters[0].channels"
    );
    let refused = OfflinePipeline::prepare(settings.clone(), RATE)
        .err()
        .unwrap();
    assert_eq!(
        settings_error_path(refused),
        "eq.presets.center.filters[0].channels"
    );

    // Both slots off: no chain, nothing to refuse.
    settings.set_eq_slot(EqSlot::Primary, None);
    settings.set_eq_slot(EqSlot::Overlay, None);
    OfflinePipeline::check_eq(&settings).unwrap();
    assert!(
        OfflinePipeline::prepare(settings, RATE)
            .unwrap()
            .eq()
            .is_none()
    );
}
