//! Convolution in the daemon's apply flow: IR files loaded and the bank prepared on the apply
//! thread, a changed file rebuilding without a changed key, a bad file refused with nothing
//! changed, rate-set changes, `SetConvolution` and `config check`. A fake supervisor mirrors
//! `run_run` (no devices); IR files are WAVs written with `hound`.

use audigma_cli::CliError;
use audigma_cli::ipc::{ControlClient, ControlServer, Instance, IpcRequest, IpcResponse};
use audigma_cli::live_config::{ApplySource, DaemonConfig};
use audigma_configurator::live::{ApplyReport, ConfigError, RebuildReason};
use audigma_engine::{ConvolutionBank, DaemonControlHandle, DaemonOutputFormat, DaemonState};
use audigma_settings::{ApplyTier, Settings};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

const BASE: &str = "schema_version = 1\n\n[input]\nallowed_rates = [44100, 48000]\n\n\
                    [output]\nbackend = \"alsa\"\ndevice = \"hw:0\"\n\n\
                    [target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n";

const CONVOLUTION: &str = "\n[convolution]\npreset = \"room\"\n\n\
                           [convolution.presets.room]\ndescription = \"Living room\"\nfile = \"ir/room.wav\"\n\n\
                           [convolution.presets.alt]\nfile = \"ir/alt.wav\"\n";

/// A short mono impulse response with `decay` as its second tap, 16-bit at `rate_hz`.
fn write_ir(path: &Path, rate_hz: u32, decay: f64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate_hz,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    let taps = [0.5, 0.5 * decay, 0.25 * decay, 0.0, 0.1 * decay];
    for tap in taps {
        writer.write_sample((tap * 32767.0) as i16).unwrap();
    }
    writer.finalize().unwrap();
}

struct Fixture {
    dir: tempfile::TempDir,
    control: DaemonControlHandle,
    config: Arc<DaemonConfig>,
    inst: Instance,
    _server: ControlServer,
    supervisor: Option<JoinHandle<()>>,
    rebuilds: Arc<AtomicUsize>,
}

impl Fixture {
    fn path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn ir(&self, name: &str) -> PathBuf {
        self.dir.path().join("ir").join(name)
    }

    fn bank(&self) -> Option<Arc<ConvolutionBank>> {
        self.config.effective_with_convolution().1
    }

    fn rebuilds(&self) -> usize {
        self.rebuilds.load(Ordering::SeqCst)
    }
}

fn fixture_with(text: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    write_ir(&dir.path().join("ir/room.wav"), 48_000, 0.8);
    write_ir(&dir.path().join("ir/alt.wav"), 48_000, 0.3);
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).unwrap();

    let control = DaemonControlHandle::new(48000, DaemonOutputFormat::Pcm, 192000, "linear", 0.0);
    let inst = Instance::with_base_dir("default", dir.path().to_path_buf()).unwrap();
    let lock = inst.acquire_lock().unwrap();
    let config = DaemonConfig::new(
        path,
        inst.clone(),
        control.clone(),
        text.to_string(),
        Settings::from_toml_str(text).unwrap(),
    )
    .unwrap();
    let server =
        ControlServer::start(inst.clone(), lock, control.clone(), Arc::clone(&config)).unwrap();

    let rebuilds = Arc::new(AtomicUsize::new(0));
    let supervisor = {
        let control = control.clone();
        let config = Arc::clone(&config);
        let rebuilds = Arc::clone(&rebuilds);
        std::thread::spawn(move || {
            loop {
                control.take_rebuild_request();
                config.finish_pending(Ok(()));
                control.set_state(DaemonState::Running);
                while control.is_active() {
                    if control.take_rebuild_request() {
                        rebuilds.fetch_add(1, Ordering::SeqCst);
                        config.finish_pending(Ok(()));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                if !control.is_running() {
                    break;
                }
                if !control.pause_requested() {
                    if control.take_session_restart() {
                        continue;
                    }
                    break;
                }
                control.take_session_restart();
                config.finish_pending(Ok(()));
                if !control.park_until_resume(Duration::from_millis(5)) {
                    break;
                }
            }
        })
    };
    let f = Fixture {
        dir,
        control,
        config,
        inst,
        _server: server,
        supervisor: Some(supervisor),
        rebuilds,
    };
    for _ in 0..200 {
        if f.control.state() == DaemonState::Running {
            return f;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("supervisor did not start a session");
}

fn fixture() -> Fixture {
    fixture_with(&format!("{BASE}{CONVOLUTION}"))
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.control.stop();
        if let Some(h) = self.supervisor.take() {
            let _ = h.join();
        }
    }
}

fn send(f: &Fixture, request: IpcRequest) -> IpcResponse {
    ControlClient::send(&f.inst, request).unwrap()
}

/// Applies the config file as it is on disk.
fn apply_file(f: &Fixture, dry_run: bool) -> Result<ApplyReport, ConfigError> {
    let request = IpcRequest::ConfigApply {
        source: ApplySource::File,
        dry_run,
    };
    match send(f, request) {
        IpcResponse::ConfigApplied(r) => Ok(*r),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

fn write_config(f: &Fixture, text: &str) {
    std::fs::write(f.path(), text).unwrap();
}

fn set_convolution(f: &Fixture, preset: Option<&str>) -> Result<ApplyReport, ConfigError> {
    let request = IpcRequest::SetConvolution {
        preset: preset.map(str::to_string),
    };
    match send(f, request) {
        IpcResponse::ConfigApplied(r) => Ok(*r),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn startup_prepares_the_bank_for_every_reachable_rate() {
    let f = fixture();
    let bank = f.bank().expect("a bank for the active preset");
    let rates: Vec<u32> = bank.rates().collect();
    assert!(!rates.is_empty());
    let settings = Settings::from_toml_str(&format!("{BASE}{CONVOLUTION}")).unwrap();
    assert_eq!(
        rates,
        audigma_engine::PipelineTopology::reachable_intermediate_rates(&settings)
    );
    assert_eq!(bank.channels(), Some(2));
    let status = f.control.get_telemetry().convolution.unwrap();
    assert_eq!(status.preset.as_deref(), Some("room"));
    assert_eq!(status.description.as_deref(), Some("Living room"));
    assert_eq!(status.source_rate_hz, Some(48_000));
}

#[test]
fn a_bad_ir_at_startup_is_a_config_error() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("{BASE}{CONVOLUTION}");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, &text).unwrap();
    // No `ir/room.wav` was written.
    let control = DaemonControlHandle::new(48000, DaemonOutputFormat::Pcm, 192000, "linear", 0.0);
    let inst = Instance::with_base_dir("default", dir.path().to_path_buf()).unwrap();
    let result = DaemonConfig::new(
        path,
        inst,
        control,
        text.clone(),
        Settings::from_toml_str(&text).unwrap(),
    );
    match result {
        Err(CliError::Config(message)) => {
            assert!(message.contains("room.wav"), "{message}");
        }
        Err(other) => panic!("expected a configuration error, got {other}"),
        Ok(_) => panic!("a missing IR file must refuse the start"),
    }
}

#[test]
fn an_overwritten_ir_rebuilds_though_the_config_text_is_unchanged() {
    let f = fixture();
    let before = f.bank().unwrap();
    let revision = f.config.document().unwrap().revision;

    write_ir(&f.ir("room.wav"), 48_000, 0.2);
    let report = apply_file(&f, false).unwrap();

    assert!(report.changes.is_empty(), "{:?}", report.changes);
    assert_eq!(report.applied, Some(ApplyTier::Rebuild));
    assert_eq!(
        report.rebuild_reasons,
        [RebuildReason::ConvolutionFilesChanged {
            preset: "room".into()
        }]
    );
    assert_eq!(f.rebuilds(), 1);
    assert_eq!(report.revision, revision, "no key changed");
    assert!(!Arc::ptr_eq(&before, &f.bank().unwrap()));
}

#[test]
fn an_unchanged_ir_on_a_file_apply_does_not_rebuild() {
    let f = fixture();
    let before = f.bank().unwrap();

    let report = apply_file(&f, false).unwrap();

    assert_eq!(report.applied, None);
    assert!(report.rebuild_reasons.is_empty());
    assert_eq!(f.rebuilds(), 0);
    assert!(Arc::ptr_eq(&before, &f.bank().unwrap()), "the bank is kept");
}

#[test]
fn editing_a_preset_that_does_not_run_does_nothing() {
    let f = fixture();
    let before = f.bank().unwrap();
    // `alt` is not selected: neither the path nor the file's content matter to what runs.
    write_config(
        &f,
        &format!(
            "{BASE}{}",
            CONVOLUTION.replace("ir/alt.wav", "ir/renamed.wav")
        ),
    );
    let report = apply_file(&f, false).unwrap();

    assert_eq!(report.changes.len(), 1, "the key is a change");
    assert_eq!(report.applied, None);
    assert!(report.rebuild_reasons.is_empty());
    assert_eq!(f.rebuilds(), 0);
    assert!(Arc::ptr_eq(&before, &f.bank().unwrap()));
}

#[test]
fn a_loader_error_rejects_the_apply_and_keeps_the_old_state() {
    let f = fixture();
    let before = f.bank().unwrap();
    let doc = f.config.document().unwrap();

    std::fs::write(f.ir("room.wav"), b"not a wav file").unwrap();
    let err = apply_file(&f, false).unwrap_err();
    match &err {
        ConfigError::Invalid { message, .. } => {
            assert!(message.contains("room.wav"), "{message}");
        }
        other => panic!("expected the loader's error, got {other:?}"),
    }
    assert_eq!(f.rebuilds(), 0);
    assert_eq!(f.config.document().unwrap().revision, doc.revision);
    assert!(Arc::ptr_eq(&before, &f.bank().unwrap()));

    // Selecting a preset whose file is missing is refused the same way.
    write_config(
        &f,
        &format!("{BASE}{CONVOLUTION}\n[convolution.presets.broken]\nfile = \"ir/missing.wav\"\n"),
    );
    std::fs::write(f.ir("room.wav"), std::fs::read(f.ir("alt.wav")).unwrap()).unwrap();
    apply_file(&f, false).unwrap();
    let selected = f.bank().unwrap();
    let err = set_convolution(&f, Some("broken")).unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid { message, .. } if message.contains("missing.wav")),
        "{err:?}"
    );
    assert!(Arc::ptr_eq(&selected, &f.bank().unwrap()));
}

#[test]
fn a_dry_run_reads_the_files_but_changes_nothing() {
    let f = fixture();
    let before = f.bank().unwrap();
    write_ir(&f.ir("room.wav"), 48_000, 0.2);

    let report = apply_file(&f, true).unwrap();

    assert!(report.dry_run);
    assert_eq!(report.applied, Some(ApplyTier::Rebuild));
    assert_eq!(report.rebuild_reasons.len(), 1);
    assert_eq!(f.rebuilds(), 0);
    assert!(Arc::ptr_eq(&before, &f.bank().unwrap()));

    // A dry run of a broken file reports the loader's error.
    std::fs::write(f.ir("room.wav"), b"junk").unwrap();
    assert!(apply_file(&f, true).is_err());
}

/// The stream runs at 48 kHz. An apply that removes 48 kHz from `allowed_rates` succeeds, as it
/// does without convolution (the stream keeps its rate until the next rate change), and the
/// bank still holds the entry that rate's pipeline picks.
#[test]
fn narrowing_allowed_rates_keeps_the_running_rate_in_the_bank() {
    let f = fixture();
    let text = format!("{BASE}{CONVOLUTION}");
    let old = Settings::from_toml_str(&text).unwrap();
    let running = audigma_engine::LivePipeline::prepare(old, audigma_dsp::PcmRateHz::PCM_48000)
        .unwrap()
        .intermediate_rate()
        .get();

    let narrowed = text.replace("[44100, 48000]", "[96000]");
    let reachable = audigma_engine::PipelineTopology::reachable_intermediate_rates(
        &Settings::from_toml_str(&narrowed).unwrap(),
    );
    assert!(
        !reachable.contains(&running),
        "the test needs a rate set that drops {running}: {reachable:?}"
    );

    write_config(&f, &narrowed);
    let report = apply_file(&f, false).expect("narrowing must not be refused");
    assert!(report.applied >= Some(ApplyTier::Rebuild), "{report:?}");
    let bank = f.bank().unwrap();
    assert!(
        bank.get(running).is_some(),
        "{:?}",
        bank.rates().collect::<Vec<_>>()
    );
    for rate in reachable {
        assert!(bank.get(rate).is_some());
    }
}

#[test]
fn a_changed_rate_set_prepares_a_new_bank() {
    let f = fixture();
    let before = f.bank().unwrap();
    let before_rates: Vec<u32> = before.rates().collect();

    let widened = format!("{BASE}{CONVOLUTION}").replace("[44100, 48000]", "[44100, 48000, 96000]");
    write_config(&f, &widened);
    let report = apply_file(&f, false).unwrap();

    assert!(report.applied >= Some(ApplyTier::Rebuild), "{report:?}");
    let after = f.bank().unwrap();
    assert!(!Arc::ptr_eq(&before, &after));
    let after_rates: Vec<u32> = after.rates().collect();
    assert!(
        after_rates.len() > before_rates.len(),
        "{before_rates:?} -> {after_rates:?}"
    );
    let settings = Settings::from_toml_str(&widened).unwrap();
    assert_eq!(
        after_rates,
        audigma_engine::PipelineTopology::reachable_intermediate_rates(&settings)
    );
}

#[test]
fn a_description_edit_keeps_the_compiled_bank() {
    let f = fixture();
    let before = f.bank().unwrap();
    write_config(
        &f,
        &format!("{BASE}{}", CONVOLUTION.replace("Living room", "Study")),
    );
    apply_file(&f, false).unwrap();
    let after = f.bank().unwrap();
    assert!(
        Arc::ptr_eq(&before, &after),
        "same files, positions and rates: the compiled bank is reused"
    );
    let status = f.control.get_telemetry();
    assert_eq!(
        status.convolution.and_then(|c| c.description).as_deref(),
        Some("Study")
    );
}

#[test]
fn set_convolution_is_apply_only_and_off_drops_the_bank() {
    let f = fixture();
    let on_disk = std::fs::read_to_string(f.path()).unwrap();
    let revision = f.config.document().unwrap().revision;

    let report = set_convolution(&f, None).unwrap();
    assert_eq!(report.applied, Some(ApplyTier::Rebuild));
    assert_eq!(f.rebuilds(), 1);
    assert!(f.bank().is_none(), "off holds no bank");
    assert_eq!(f.config.document().unwrap().revision, revision + 1);
    assert_eq!(std::fs::read_to_string(f.path()).unwrap(), on_disk);
    assert!(f.control.get_telemetry().convolution.is_none());

    let again = set_convolution(&f, None).unwrap();
    assert!(again.changes.is_empty());
    assert_eq!(f.rebuilds(), 1);

    let report = set_convolution(&f, Some("alt")).unwrap();
    assert_eq!(report.applied, Some(ApplyTier::Rebuild));
    assert_eq!(f.rebuilds(), 2);
    assert!(f.bank().is_some());
    let telemetry = f.control.get_telemetry().convolution.unwrap();
    assert_eq!(telemetry.preset.as_deref(), Some("alt"));
    assert_eq!(telemetry.source_rate_hz, Some(48_000));
    assert!(!telemetry.active, "no stream runs in this fixture");

    assert!(set_convolution(&f, Some("nope")).is_err());
}

#[test]
fn a_paused_daemon_defers_a_forced_rebuild_but_holds_the_new_bank() {
    let f = fixture();
    assert!(matches!(send(&f, IpcRequest::Pause), IpcResponse::Ok));
    let before = f.bank().unwrap();

    write_ir(&f.ir("room.wav"), 48_000, 0.2);
    let report = apply_file(&f, false).unwrap();

    assert!(report.deferred);
    assert_eq!(report.applied, Some(ApplyTier::Rebuild));
    assert_eq!(report.rebuild_reasons.len(), 1);
    assert_eq!(f.rebuilds(), 0, "taken at resume");
    assert!(!Arc::ptr_eq(&before, &f.bank().unwrap()));
}

fn audigma(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_audigma"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn config_check_errors_on_the_active_preset_and_warns_on_the_others() {
    let dir = tempfile::tempdir().unwrap();
    write_ir(&dir.path().join("ir/room.wav"), 48_000, 0.8);
    let path = dir.path().join("config.toml");
    let text = format!("{BASE}{CONVOLUTION}");

    // `alt` has no file: a warning, the active preset loads.
    std::fs::write(&path, &text).unwrap();
    let out = audigma(&["config", "check", "-c", path.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning") && stderr.contains("alt.wav"),
        "{stderr}"
    );

    // The active preset's file is missing: an error.
    std::fs::remove_file(dir.path().join("ir/room.wav")).unwrap();
    let out = audigma(&["config", "check", "-c", path.to_str().unwrap()]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("room.wav"), "{stderr}");

    // Off: nothing is active, so every failing preset is only a warning.
    std::fs::write(&path, text.replace("preset = \"room\"", "preset = \"off\"")).unwrap();
    let out = audigma(&["config", "check", "-c", path.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn config_explain_json_reports_the_convolution_and_the_latency() {
    let dir = tempfile::tempdir().unwrap();
    write_ir(&dir.path().join("ir/room.wav"), 48_000, 0.8);
    write_ir(&dir.path().join("ir/alt.wav"), 48_000, 0.3);
    let path = dir.path().join("config.toml");
    std::fs::write(&path, format!("{BASE}{CONVOLUTION}")).unwrap();

    let out = audigma(&[
        "config",
        "explain",
        "-c",
        path.to_str().unwrap(),
        "--input-rate",
        "48000",
        "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let c = &json["convolution"];
    assert_eq!(c["preset"], "room");
    assert_eq!(c["description"], "Living room");
    assert_eq!(c["source_rate_hz"], 48_000);
    assert!(c["running_rate_hz"].as_u64().unwrap() >= 48_000);
    assert!(c["block_size"].as_u64().unwrap() > 0);
    assert!(c["lead_samples"].is_u64());
    assert!(c["peak_gain_db"].is_f64());
    assert!(c["preamp_db"].as_f64().unwrap() <= 0.0);
    assert_eq!(c["files"].as_array().unwrap().len(), 1);

    let l = &json["latency"];
    for key in [
        "input_ms",
        "eq_ms",
        "convolution_ms",
        "cascade_ms",
        "total_ms",
    ] {
        assert!(l[key].is_f64(), "{key}: {l}");
    }
    assert!(l["convolution_ms"].as_f64().unwrap() > 0.0);
    let sum = l["input_ms"].as_f64().unwrap()
        + l["eq_ms"].as_f64().unwrap()
        + l["convolution_ms"].as_f64().unwrap()
        + l["cascade_ms"].as_f64().unwrap();
    assert!((sum - l["total_ms"].as_f64().unwrap()).abs() < 1e-9);

    // Off: no block, and the convolution term of the latency is zero.
    std::fs::write(
        &path,
        format!("{BASE}{CONVOLUTION}").replace("preset = \"room\"", "preset = \"off\""),
    )
    .unwrap();
    let out = audigma(&[
        "config",
        "explain",
        "-c",
        path.to_str().unwrap(),
        "--input-rate",
        "48000",
        "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json["convolution"].is_null());
    assert_eq!(json["latency"]["convolution_ms"], 0.0);
}
