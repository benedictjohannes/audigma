//! The `[loudness]` reference resolves on the active volume curve and the live pipeline reports the
//! stage in telemetry (`DaemonTelemetry::loudness`).

use audigma_dsp::rates::PcmRateHz;
use audigma_dsp::{DEFAULT_SOFTWARE_MIN_DB, VolumeLevel, alsamixer_percentage_to_db};
use audigma_engine::live_pipeline::{
    DaemonControlHandle, DaemonOutputFormat, DaemonVolumeMode, LivePipeline,
};
use audigma_engine::traits::{AudioOutput, EngineError, HardwareVolumeBridge, MockAudioInput};
use audigma_engine::{LoudnessSettings, LoudnessStatus};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, Settings};
use std::io::Write;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Sink;

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl AudioOutput for Sink {}

struct Bridge(Option<(f64, f64)>);

impl HardwareVolumeBridge for Bridge {
    fn set_volume_db(&mut self, _db: f64) -> Result<(), EngineError> {
        Ok(())
    }

    fn set_mute(&mut self, _muted: bool) -> Result<(), EngineError> {
        Ok(())
    }

    fn get_db_range(&self) -> Option<(f64, f64)> {
        self.0
    }
}

/// Runs a looping stream under `mode` with `settings` and the volume `volume_db`, and returns the
/// telemetry's loudness status once `ready` accepts it (or the last one seen after 3 s).
fn run(
    mode: DaemonVolumeMode,
    mixer_range: Option<(f64, f64)>,
    settings: LoudnessSettings,
    volume_db: f64,
    ready: impl Fn(&Option<LoudnessStatus>) -> bool,
) -> Option<LoudnessStatus> {
    let rate = PcmRateHz::new(44100).unwrap();
    let pipeline =
        LivePipeline::prepare(Settings::default_offline(OutputContainer::Raw), rate).unwrap();
    let frames = 44100;
    let info = AudioStreamInfo::new_pcm(rate, 2, Some(frames as u64), Some(32));
    let mut input = MockAudioInput::new(info, vec![0.1; frames], vec![0.1; frames], true);
    let control = DaemonControlHandle::new(
        44100,
        DaemonOutputFormat::Dsd,
        11289600,
        "linear, apodization off",
        0.0,
    );
    control.set_volume_mode(mode);
    control.set_volume(volume_db);
    control.set_loudness(settings);
    let ctrl = control.clone();
    let handle = std::thread::spawn(move || {
        let mut bridge = Bridge(mixer_range);
        let bridge: Option<&mut dyn HardwareVolumeBridge> =
            (mode == DaemonVolumeMode::Hardware).then_some(&mut bridge);
        pipeline.run_streaming_with_bridge(&mut input, &mut Sink, ctrl, bridge)
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut status = control.get_telemetry().loudness;
    while !ready(&status) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        status = control.get_telemetry().loudness;
    }
    control.stop();
    let _ = handle.join().unwrap();
    status
}

fn on(reference: VolumeLevel) -> LoudnessSettings {
    LoudnessSettings {
        enabled: true,
        reference,
        ..LoudnessSettings::default()
    }
}

fn boosting(status: &Option<LoudnessStatus>) -> bool {
    status.is_some_and(|s| s.peak_boost_db > 0.0)
}

#[test]
fn percent_reference_uses_the_mixer_range_in_hardware_mode() {
    let range = (-40.0, 0.0);
    let s = run(
        DaemonVolumeMode::Hardware,
        Some(range),
        on(VolumeLevel::Percent(70.0)),
        -35.0,
        boosting,
    )
    .expect("loudness on");
    let reference = alsamixer_percentage_to_db(70.0, range.0);
    assert!(s.enabled);
    assert!((s.reference_db - reference).abs() < 1e-9, "{s:?}");
    assert!((s.level_db - (-35.0 - reference)).abs() < 1e-6, "{s:?}");
    assert!(s.peak_boost_db > 0.0, "{s:?}");
    // The volume is applied in hardware: the preamp only holds the boost back.
    assert!((s.preamp_db + s.peak_boost_db).abs() < 1e-6, "{s:?}");
}

#[test]
fn hardware_mode_without_a_mixer_range_falls_back_to_minus_50() {
    let s = run(
        DaemonVolumeMode::Hardware,
        None,
        on(VolumeLevel::Percent(70.0)),
        -45.0,
        boosting,
    )
    .expect("loudness on");
    let reference = alsamixer_percentage_to_db(70.0, -50.0);
    assert!((s.reference_db - reference).abs() < 1e-9, "{s:?}");
}

#[test]
fn percent_reference_uses_the_software_curve_otherwise() {
    let reference = alsamixer_percentage_to_db(70.0, DEFAULT_SOFTWARE_MIN_DB);
    for mode in [DaemonVolumeMode::Software, DaemonVolumeMode::None] {
        let s = run(
            mode,
            Some((-40.0, 0.0)),
            on(VolumeLevel::Percent(70.0)),
            reference - 12.0,
            boosting,
        )
        .expect("loudness on");
        assert!((s.reference_db - reference).abs() < 1e-9, "{mode:?} {s:?}");
        assert!(
            (s.level_db - -12.0).abs() < 1e-6 || mode == DaemonVolumeMode::None,
            "{mode:?} {s:?}"
        );
        assert!(s.peak_boost_db > 0.0, "{mode:?} {s:?}");
        if mode == DaemonVolumeMode::None {
            assert!((s.preamp_db + s.peak_boost_db).abs() < 1e-6, "{s:?}");
        }
    }
}

#[test]
fn a_db_reference_is_taken_as_is() {
    let s = run(
        DaemonVolumeMode::Software,
        None,
        on(VolumeLevel::Db(-10.0)),
        -30.0,
        boosting,
    )
    .expect("loudness on");
    assert!((s.reference_db - -10.0).abs() < 1e-12);
    assert!((s.level_db - -20.0).abs() < 1e-6, "{s:?}");
}

#[test]
fn status_is_absent_when_off_and_idle() {
    let off = LoudnessSettings::default();
    assert!(!off.enabled);
    assert_eq!(off.reference, VolumeLevel::Percent(70.0));
    // Before any stream.
    let control = DaemonControlHandle::new(44100, DaemonOutputFormat::Dsd, 11289600, "f", 0.0);
    assert_eq!(control.get_telemetry().loudness, None);
    control.set_loudness(on(VolumeLevel::Db(-10.0)));
    assert_eq!(control.loudness().reference, VolumeLevel::Db(-10.0));
    let idle = control.get_telemetry().loudness.expect("on, no stream");
    assert_eq!(
        (idle.level_db, idle.peak_boost_db, idle.preamp_db),
        (0.0, 0.0, 0.0)
    );
    // During a stream.
    let s = run(DaemonVolumeMode::Software, None, off, -30.0, |s| {
        s.is_some()
    });
    assert_eq!(s, None);
}
