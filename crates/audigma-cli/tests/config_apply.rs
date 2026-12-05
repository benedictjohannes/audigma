//! Live configuration apply and save over the control socket, with a fake supervisor and loop
//! that mirror `run_run` / `run_session` (no devices involved): sessions end on a session
//! restart request, a rebuild request is answered like `prepare_current` does.

use audigma_cli::ipc::{
    ControlClient, ControlServer, Instance, IpcRequest, IpcResponse, LoudnessReference,
};
use audigma_cli::live_config::{ApplySource, DaemonConfig, build_id};
use audigma_configurator::live::{ApplyReport, ConfigDocument, ConfigError};
use audigma_dsp::{EqSlot, VolumeLevel};
use audigma_engine::{ConfigState, DaemonControlHandle, DaemonOutputFormat, DaemonState};
use audigma_settings::{ApplyTier, Settings};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

const BASE: &str = "schema_version = 1\n\n[output]\nbackend = \"alsa\"\ndevice = \"hw:0\"\n\n\
                    [target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n";

struct Fixture {
    control: DaemonControlHandle,
    inst: Instance,
    path: PathBuf,
    _server: ControlServer,
    supervisor: Option<JoinHandle<()>>,
    sessions: Arc<AtomicUsize>,
}

fn fixture(tag: &str) -> Fixture {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("audigma-cfg-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, BASE).unwrap();

    let control = DaemonControlHandle::new(48000, DaemonOutputFormat::Pcm, 192000, "linear", 0.0);
    let inst = Instance::with_base_dir("default", dir.clone()).unwrap();
    let lock = inst.acquire_lock().unwrap();
    let config = DaemonConfig::new(
        path.clone(),
        inst.clone(),
        control.clone(),
        BASE.to_string(),
        Settings::from_toml_str(BASE).unwrap(),
    )
    .unwrap();
    let server =
        ControlServer::start(inst.clone(), lock, control.clone(), Arc::clone(&config)).unwrap();

    let sessions = Arc::new(AtomicUsize::new(0));
    let supervisor = {
        let control = control.clone();
        let sessions = sessions.clone();
        std::thread::spawn(move || {
            loop {
                sessions.fetch_add(1, Ordering::SeqCst);
                control.take_rebuild_request();
                config.finish_pending(Ok(()));
                control.set_state(DaemonState::Running);
                while control.is_active() {
                    if control.take_rebuild_request() {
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
    Fixture {
        control,
        inst,
        path,
        _server: server,
        supervisor: Some(supervisor),
        sessions,
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.control.stop();
        if let Some(h) = self.supervisor.take() {
            let _ = h.join();
        }
    }
}

fn send(f: &Fixture, req: IpcRequest) -> IpcResponse {
    ControlClient::send(&f.inst, req).unwrap()
}

/// Writes `extra` below the base config and applies the file.
fn apply_file(f: &Fixture, extra: &str, dry_run: bool) -> Result<ApplyReport, ConfigError> {
    std::fs::write(&f.path, format!("{BASE}{extra}")).unwrap();
    let source = ApplySource::File;
    match send(f, IpcRequest::ConfigApply { source, dry_run }) {
        IpcResponse::ConfigApplied(r) => Ok(*r),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

fn get(f: &Fixture) -> ConfigDocument {
    match send(f, IpcRequest::ConfigGet) {
        IpcResponse::ConfigDocument(d) => *d,
        other => panic!("unexpected {other:?}"),
    }
}

fn apply_doc(f: &Fixture, toml: &str, base_revision: u64) -> Result<ApplyReport, ConfigError> {
    let source = ApplySource::Document {
        toml: toml.to_string(),
        base_revision,
        build_id: build_id().to_string(),
    };
    match send(
        f,
        IpcRequest::ConfigApply {
            source,
            dry_run: false,
        },
    ) {
        IpcResponse::ConfigApplied(r) => Ok(*r),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

fn save(f: &Fixture, force: bool) -> Result<(), ConfigError> {
    let req = IpcRequest::ConfigSave {
        base_revision: None,
        build_id: None,
        force,
    };
    match send(f, req) {
        IpcResponse::ConfigSaved(_) => Ok(()),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

fn status(f: &Fixture) -> Box<audigma_engine::DaemonTelemetry> {
    match send(f, IpcRequest::GetStatus) {
        IpcResponse::Telemetry(t) => t,
        other => panic!("unexpected {other:?}"),
    }
}

fn wait_running(f: &Fixture) {
    for _ in 0..200 {
        if f.control.state() == DaemonState::Running {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("supervisor did not start a session");
}

#[test]
fn each_tier_uses_its_mechanism() {
    let f = fixture("tiers");
    wait_running(&f);

    let live = apply_file(&f, "\n[gain]\npreamp_db = -3.0\n", false).unwrap();
    assert_eq!(live.applied, Some(ApplyTier::Live));
    assert_eq!(f.control.live_gains().0, -3.0);
    assert_eq!(f.sessions.load(Ordering::SeqCst), 1, "live: no new session");

    let rebuild = apply_file(&f, "\n[resampler]\napodization = \"gentle\"\n", false).unwrap();
    assert_eq!(rebuild.applied, Some(ApplyTier::Rebuild));
    // The preamp left the file again: a live change back to 0 dB, below the rebuild.
    assert_eq!(rebuild.changes.len(), 2);
    assert_eq!(f.control.live_gains().0, 0.0);
    assert_eq!(
        f.sessions.load(Ordering::SeqCst),
        1,
        "rebuild: same session"
    );

    let session = apply_file(
        &f,
        "\n[resampler]\napodization = \"gentle\"\n[output]\n",
        false,
    );
    // `[output]` twice is a TOML error: nothing changes.
    assert!(
        matches!(session, Err(ConfigError::Invalid { .. })),
        "{session:?}"
    );
    let session = apply_file(&f, "[resampler]\napodization = \"gentle\"\n", false);
    let session = session.unwrap();
    assert_eq!(session.applied, None, "same document, nothing to do");

    std::fs::write(
        &f.path,
        BASE.replace("device = \"hw:0\"", "device = \"hw:0\"\nbuffer_ms = 40"),
    )
    .unwrap();
    let r = match send(
        &f,
        IpcRequest::ConfigApply {
            source: ApplySource::File,
            dry_run: false,
        },
    ) {
        IpcResponse::ConfigApplied(r) => r,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(r.applied, Some(ApplyTier::Session));
    assert_eq!(
        f.sessions.load(Ordering::SeqCst),
        2,
        "session: a new session"
    );

    let restart = apply_file(&f, "\n[runtime]\nsystray = \"auto\"\n", false).unwrap();
    assert_eq!(restart.pending_restart, ["runtime.systray"]);
    let t = status(&f);
    assert_eq!(t.pending_restart, ["runtime.systray"]);
    assert_eq!(t.revision, Some(restart.revision));
}

/// `[loudness]` is live: an apply publishes it to the running loop without a new session.
#[test]
fn loudness_edits_are_live_and_published() {
    let f = fixture("loudness");
    wait_running(&f);
    assert!(!f.control.loudness().enabled);

    let extra = "\n[loudness]\nenabled = true\nreference_volume = -18\nstrength = \"50%\"\nmax_boost_db = 12\n";
    let r = apply_file(&f, extra, false).unwrap();
    assert_eq!(r.applied, Some(ApplyTier::Live));
    assert!(r.changes.iter().all(|c| c.key.starts_with("loudness.")));
    let l = f.control.loudness();
    assert!(l.enabled);
    assert_eq!(l.reference, audigma_dsp::VolumeLevel::Db(-18.0));
    assert_eq!(l.strength, 0.5);
    assert_eq!(l.cap_db, 12.0);
    assert_eq!(f.sessions.load(Ordering::SeqCst), 1, "live: no new session");
    assert_eq!(
        std::fs::read_to_string(&f.path).unwrap(),
        format!("{BASE}{extra}")
    );

    // Removing the section publishes the defaults: off again.
    apply_file(&f, "", false).unwrap();
    assert!(!f.control.loudness().enabled);
}

#[test]
fn dry_runs_and_invalid_documents_change_nothing() {
    let f = fixture("dry");
    wait_running(&f);
    let before = get(&f);

    let dry = apply_file(&f, "\n[gain]\npreamp_db = -6.0\n", true).unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.applied, Some(ApplyTier::Live));
    assert_eq!(f.control.live_gains().0, 0.0);

    let invalid = apply_file(&f, "\n[gain]\npreamp_db = 40.0\n", false);
    assert!(
        matches!(invalid, Err(ConfigError::Invalid { .. })),
        "{invalid:?}"
    );
    assert_eq!(get(&f).revision, before.revision);
    assert_eq!(get(&f).desired_toml, before.desired_toml);
}

#[test]
fn editors_are_refused_on_a_stale_revision_or_another_build() {
    let f = fixture("conflict");
    wait_running(&f);
    let doc = get(&f);
    let edited = format!("{BASE}\n[gain]\npreamp_db = -2.0\n");

    let first = apply_doc(&f, &edited, doc.revision).unwrap();
    assert_eq!(first.revision, doc.revision + 1);
    match apply_doc(&f, &edited, doc.revision) {
        Err(ConfigError::Conflict { revision, .. }) => assert_eq!(revision, first.revision),
        other => panic!("expected a conflict, got {other:?}"),
    }

    let source = ApplySource::Document {
        toml: edited,
        base_revision: first.revision,
        build_id: "other".into(),
    };
    let resp = send(
        &f,
        IpcRequest::ConfigApply {
            source,
            dry_run: false,
        },
    );
    assert!(
        matches!(resp, IpcResponse::ConfigError(ConfigError::BuildMismatch)),
        "{resp:?}"
    );
}

#[test]
fn save_writes_the_running_settings_unless_the_file_changed() {
    let f = fixture("save");
    wait_running(&f);
    assert_eq!(status(&f).config_state, Some(ConfigState::Saved));

    let doc = get(&f);
    apply_doc(
        &f,
        &format!("{BASE}\n[gain]\npreamp_db = -2.5\n"),
        doc.revision,
    )
    .unwrap();
    assert_eq!(status(&f).config_state, Some(ConfigState::Unsaved));
    // The document names the key, with the file's value and the running one.
    let doc = get(&f);
    assert_eq!(doc.file.state(), ConfigState::Unsaved);
    let [change] = doc.file.unsaved() else {
        panic!("{:?}", doc.file)
    };
    assert_eq!(change.key, "gain.preamp_db");
    assert_eq!(change.new, Some(toml::Value::Float(-2.5)));

    save(&f, false).unwrap();
    let text = std::fs::read_to_string(&f.path).unwrap();
    assert!(text.contains("preamp_db = -2.5"), "{text}");
    assert!(text.contains("device = \"hw:0\""), "{text}");
    assert_eq!(status(&f).config_state, Some(ConfigState::Saved));
    assert!(get(&f).file.unsaved().is_empty());
    assert_eq!(get(&f).file.state(), ConfigState::Saved);

    // A hand edit after the save: the next save is refused, unless forced.
    std::fs::write(&f.path, format!("{text}# my note\n")).unwrap();
    let doc = get(&f);
    apply_doc(
        &f,
        &format!("{BASE}\n[gain]\npreamp_db = -1.0\n"),
        doc.revision,
    )
    .unwrap();
    assert!(matches!(
        save(&f, false),
        Err(ConfigError::FileChanged { .. })
    ));
    save(&f, true).unwrap();
    let text = std::fs::read_to_string(&f.path).unwrap();
    assert!(
        text.contains("preamp_db = -1.0") && text.contains("# my note"),
        "{text}"
    );
}

#[test]
fn applies_while_paused_wait_for_resume() {
    let f = fixture("paused");
    wait_running(&f);
    assert!(matches!(send(&f, IpcRequest::Pause), IpcResponse::Ok));

    let r = apply_file(&f, "\n[resampler]\nphase = \"minimum\"\n", false).unwrap();
    assert_eq!(r.applied, Some(ApplyTier::Rebuild));
    assert!(r.deferred);
    assert_eq!(f.sessions.load(Ordering::SeqCst), 1);

    assert!(matches!(send(&f, IpcRequest::Resume), IpcResponse::Ok));
    wait_running(&f);
    assert_eq!(f.sessions.load(Ordering::SeqCst), 2);
}

/// A hand-written file says `0` where the settings hold `0.0`, and writes defaults out. Saving
/// it as applied writes nothing; saving a change rewrites only the changed key.
#[test]
fn save_keeps_lines_that_did_not_change() {
    let f = fixture("save-ints");
    wait_running(&f);
    let hand = "\n[input.dsd]\ngain_db = 0\n\n[gain]\npreamp_db = 0\n";
    apply_file(&f, hand, false).unwrap();
    let before = std::fs::read_to_string(&f.path).unwrap();
    save(&f, false).unwrap();
    assert_eq!(std::fs::read_to_string(&f.path).unwrap(), before);
    let backups = || {
        std::fs::read_dir(f.path.parent().unwrap())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak-")
            })
            .count()
    };
    assert_eq!(backups(), 0);

    let edited = before.replace("preamp_db = 0", "preamp_db = -4.5");
    apply_doc(&f, &edited, get(&f).revision).unwrap();
    save(&f, false).unwrap();
    let text = std::fs::read_to_string(&f.path).unwrap();
    assert!(text.contains("preamp_db = -4.5"), "{text}");
    assert!(text.contains("[input.dsd]\ngain_db = 0\n"), "{text}");
}

const EQ_PRESETS: &str = "\n[eq]\nprimary = \"a\"\n\n[eq.presets.a]\nfilters = \
                          [{ type = \"peaking\", freq_hz = 1000.0, gain_db = 3.0 }]\n";

#[test]
fn eq_edits_publish_a_chain_and_gain_edits_do_not() {
    use audigma_dsp::PcmRateHz;
    let f = fixture("eq");
    wait_running(&f);
    let rate = PcmRateHz::PCM_44100;

    // No pipeline running: the edit is applied but nothing is published.
    let g0 = f.control.eq_generation();
    apply_file(&f, EQ_PRESETS, false).unwrap();
    assert_eq!(f.control.eq_generation(), g0);

    f.control.set_eq_running_site(Some((rate, 2)));
    let g0 = f.control.eq_generation();
    // The first live apply with a site publishes the EQ the pipeline does not have yet (the
    // daemon reconciles that at pipeline start); a further gain-only apply must not.
    apply_file(
        &f,
        &format!("{EQ_PRESETS}\n[gain]\npreamp_db = -2.0\n"),
        false,
    )
    .unwrap();
    let g0 = g0 + 1;
    assert_eq!(f.control.eq_generation(), g0);
    let live = apply_file(
        &f,
        &format!("{EQ_PRESETS}\n[gain]\npreamp_db = -3.0\n"),
        false,
    )
    .unwrap();
    assert_eq!(live.applied, Some(ApplyTier::Live));
    assert_eq!(
        f.control.eq_generation(),
        g0,
        "a gain-only apply does not fade"
    );

    // A preset edit publishes.
    let edited = EQ_PRESETS.replace("3.0", "4.0");
    let live = apply_file(&f, &edited, false).unwrap();
    assert_eq!(live.applied, Some(ApplyTier::Live));
    assert_eq!(f.control.eq_generation(), g0 + 1);

    // So does switching the EQ off.
    apply_file(
        &f,
        &format!("{edited}\n").replace("primary = \"a\"", "primary = \"off\""),
        false,
    )
    .unwrap();
    assert_eq!(f.control.eq_generation(), g0 + 2);
}

const TWO_PRESETS: &str = "\n[eq]\n\n[eq.presets.a]\nfilters = \
    [{ type = \"peaking\", freq_hz = 1000.0, gain_db = 3.0 }]\n\n[eq.presets.b]\nfilters = \
    [{ type = \"peaking\", freq_hz = 2000.0, gain_db = -3.0 }]\n";

fn set_eq(f: &Fixture, slot: EqSlot, preset: Option<&str>) -> Result<ApplyReport, ConfigError> {
    let preset = preset.map(str::to_string);
    match send(f, IpcRequest::SetEq { slot, preset }) {
        IpcResponse::ConfigApplied(r) => Ok(*r),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

fn change_keys(report: &ApplyReport) -> Vec<&str> {
    report.changes.iter().map(|c| c.key.as_str()).collect()
}

#[test]
fn set_eq_applies_live_and_leaves_the_file_alone() {
    let f = fixture("seteq");
    wait_running(&f);
    apply_file(&f, TWO_PRESETS, false).unwrap();
    let revision = get(&f).revision;
    let file = std::fs::read(&f.path).unwrap();

    let report = set_eq(&f, EqSlot::Primary, Some("a")).unwrap();
    assert_eq!(change_keys(&report), ["eq.primary"]);
    assert_eq!(report.applied, Some(ApplyTier::Live));
    assert_eq!(report.revision, revision + 1);
    let st = status(&f);
    assert_eq!(st.config_state, Some(ConfigState::Unsaved));
    assert_eq!(st.eq.unwrap().primary.as_deref(), Some("a"));
    assert_eq!(
        std::fs::read(&f.path).unwrap(),
        file,
        "the file is untouched"
    );

    let g0 = f.control.eq_generation();
    let again = set_eq(&f, EqSlot::Primary, Some("a")).unwrap();
    assert!(again.changes.is_empty());
    assert_eq!(f.control.eq_generation(), g0, "nothing is published");
    assert_eq!(again.revision, revision + 1);
    assert_eq!(get(&f).revision, revision + 1);

    set_eq(&f, EqSlot::Primary, None).unwrap();
    assert_eq!(status(&f).eq.unwrap().primary, None);
}

#[test]
fn set_eq_refuses_an_unknown_preset() {
    let f = fixture("seteq-unknown");
    wait_running(&f);
    apply_file(&f, TWO_PRESETS, false).unwrap();
    let revision = get(&f).revision;

    match set_eq(&f, EqSlot::Overlay, Some("nosuch")) {
        Err(ConfigError::Invalid { path, message }) => {
            assert_eq!(path.as_deref(), Some("eq.overlay"));
            assert!(message.contains("defined presets: a, b"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(get(&f).revision, revision);
}

#[test]
fn save_writes_the_selected_slot() {
    let f = fixture("seteq-save");
    wait_running(&f);
    apply_file(&f, TWO_PRESETS, false).unwrap();
    save(&f, false).unwrap();

    set_eq(&f, EqSlot::Primary, Some("a")).unwrap();
    save(&f, false).unwrap();
    let saved = Settings::from_toml_str(&std::fs::read_to_string(&f.path).unwrap()).unwrap();
    assert_eq!(saved.eq_config().slot(EqSlot::Primary), Some("a"));
    assert_eq!(saved.eq_config().presets.len(), 2);

    set_eq(&f, EqSlot::Primary, None).unwrap();
    save(&f, false).unwrap();
    let text = std::fs::read_to_string(&f.path).unwrap();
    assert!(text.contains("primary = \"off\""), "{text}");
}

fn set_loudness(f: &Fixture, enabled: bool) -> Result<ApplyReport, ConfigError> {
    applied(send(f, IpcRequest::SetLoudness { enabled }))
}

fn set_reference(f: &Fixture, reference: LoudnessReference) -> Result<ApplyReport, ConfigError> {
    applied(send(f, IpcRequest::SetLoudnessReference { reference }))
}

fn applied(response: IpcResponse) -> Result<ApplyReport, ConfigError> {
    match response {
        IpcResponse::ConfigApplied(r) => Ok(*r),
        IpcResponse::ConfigError(e) => Err(e),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn set_loudness_applies_live_and_leaves_the_file_alone() {
    let f = fixture("setloud");
    wait_running(&f);
    let revision = get(&f).revision;
    let file = std::fs::read(&f.path).unwrap();

    let report = set_loudness(&f, true).unwrap();
    assert_eq!(change_keys(&report), ["loudness.enabled"]);
    assert_eq!(report.applied, Some(ApplyTier::Live));
    assert_eq!(report.revision, revision + 1);
    assert_eq!(status(&f).config_state, Some(ConfigState::Unsaved));
    assert!(f.control.loudness().enabled);
    assert_eq!(std::fs::read(&f.path).unwrap(), file, "file untouched");

    let again = set_loudness(&f, true).unwrap();
    assert!(again.changes.is_empty());
    assert_eq!(again.revision, revision + 1);
    assert_eq!(get(&f).revision, revision + 1);

    set_loudness(&f, false).unwrap();
    assert!(!f.control.loudness().enabled);
}

#[test]
fn set_loudness_reference_current_keeps_the_unit_of_the_volume() {
    let f = fixture("setloud-current");
    wait_running(&f);

    f.control.set_volume_percent(63.0);
    let report = set_reference(&f, LoudnessReference::Current).unwrap();
    assert_eq!(change_keys(&report), ["loudness.reference_volume"]);
    assert_eq!(report.applied, Some(ApplyTier::Live));
    assert_eq!(f.control.loudness().reference, VolumeLevel::Percent(63.0));
    assert!(
        set_reference(&f, LoudnessReference::Current)
            .unwrap()
            .changes
            .is_empty()
    );

    assert!(matches!(
        send(&f, IpcRequest::SetVolume { volume_db: -24.0 }),
        IpcResponse::Ok
    ));
    set_reference(&f, LoudnessReference::Current).unwrap();
    assert_eq!(f.control.loudness().reference, VolumeLevel::Db(-24.0));
}

#[test]
fn set_loudness_reference_current_above_full_scale_is_refused() {
    let f = fixture("setloud-over");
    wait_running(&f);
    let revision = get(&f).revision;

    f.control.set_volume_percent(150.0);
    match set_reference(&f, LoudnessReference::Current) {
        Err(ConfigError::Invalid { path, message }) => {
            assert_eq!(path.as_deref(), Some("loudness.reference_volume"));
            assert!(message.contains("current volume (150%)"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(get(&f).revision, revision);
}

#[test]
fn set_loudness_reference_takes_an_explicit_volume_and_save_keeps_it() {
    let f = fixture("setloud-explicit");
    wait_running(&f);

    set_reference(&f, LoudnessReference::Db(-18.0)).unwrap();
    assert_eq!(f.control.loudness().reference, VolumeLevel::Db(-18.0));
    set_reference(&f, LoudnessReference::Percent(55.0)).unwrap();
    assert_eq!(f.control.loudness().reference, VolumeLevel::Percent(55.0));
    match set_reference(&f, LoudnessReference::Percent(120.0)) {
        Err(ConfigError::Invalid { path, .. }) => {
            assert_eq!(path.as_deref(), Some("loudness.reference_volume"));
        }
        other => panic!("{other:?}"),
    }

    set_loudness(&f, true).unwrap();
    save(&f, false).unwrap();
    let saved = Settings::from_toml_str(&std::fs::read_to_string(&f.path).unwrap()).unwrap();
    let l = saved.loudness();
    assert!(l.enabled);
    assert_eq!(l.reference, VolumeLevel::Percent(55.0));
}

#[test]
fn an_overlay_equal_to_the_primary_is_inactive() {
    let f = fixture("seteq-overlay");
    wait_running(&f);
    apply_file(&f, TWO_PRESETS, false).unwrap();

    set_eq(&f, EqSlot::Primary, Some("a")).unwrap();
    set_eq(&f, EqSlot::Overlay, Some("a")).unwrap();
    assert!(!status(&f).eq.unwrap().overlay_active);
    set_eq(&f, EqSlot::Overlay, Some("b")).unwrap();
    assert!(status(&f).eq.unwrap().overlay_active);
}

/// Hand-written presets (integers, a comment, a preset with no header of its own) keep their
/// bytes when a save writes a slot or another preset.
#[test]
fn save_leaves_unchanged_presets_as_written() {
    let f = fixture("seteq-save-presets");
    wait_running(&f);
    let presets = "[eq.presets.a]\ndescription = \"Alpha\"\n# a hand comment\n\
                   [[eq.presets.a.filters]]\ntype = \"low-shelf\"\nfreq_hz = 400\ngain_db = -12\n\n\
                   [[eq.presets.b.filters]]\ntype = \"high-shelf\"\nfreq_hz = 6000\ngain_db = -12\n";
    apply_file(&f, &format!("\n[eq]\nenabled = true\n\n{presets}"), false).unwrap();

    set_eq(&f, EqSlot::Primary, Some("a")).unwrap();
    save(&f, false).unwrap();
    let text = std::fs::read_to_string(&f.path).unwrap();
    assert!(text.contains("primary = \"a\""), "{text}");
    assert!(text.contains(presets), "presets rewritten:\n{text}");

    // Editing one preset rewrites that preset only.
    let edited = text.replace(
        "freq_hz = 6000\ngain_db = -12",
        "freq_hz = 6000\ngain_db = -6",
    );
    apply_doc(&f, &edited, get(&f).revision).unwrap();
    save(&f, false).unwrap();
    let text = std::fs::read_to_string(&f.path).unwrap();
    let preset_a = &presets[..presets.find("[[eq.presets.b").unwrap()];
    assert!(text.contains(preset_a), "preset a rewritten:\n{text}");
    assert!(text.contains("gain_db = -6"), "{text}");
}

fn wait_for(f: &Fixture, since: u64, timeout: Duration) -> IpcResponse {
    let request = IpcRequest::ConfigWait {
        since_revision: since,
        timeout_ms: timeout.as_millis() as u64,
    };
    ControlClient::send_with_timeout(&f.inst, request, Some(Duration::from_secs(10))).unwrap()
}

#[test]
fn a_waiting_client_does_not_block_others_and_wakes_on_a_change() {
    let f = fixture("wait-wakes");
    let since = get(&f).revision;

    let waiter = {
        let inst = f.inst.clone();
        std::thread::spawn(move || {
            let request = IpcRequest::ConfigWait {
                since_revision: since,
                timeout_ms: 20_000,
            };
            let started = std::time::Instant::now();
            let response =
                ControlClient::send_with_timeout(&inst, request, Some(Duration::from_secs(25)));
            (response.unwrap(), started.elapsed())
        })
    };
    // Let the waiter park, then use the daemon from other connections while it does: a status
    // request, and the change itself (what the tray's `SetEq` does).
    std::thread::sleep(Duration::from_millis(300));
    assert!(!waiter.is_finished());
    assert!(matches!(
        send(&f, IpcRequest::GetStatus),
        IpcResponse::Telemetry(_)
    ));
    apply_file(&f, "\n[gain]\npreamp_db = -3.0\n", false).unwrap();

    let (response, elapsed) = waiter.join().unwrap();
    let IpcResponse::ConfigDocument(doc) = response else {
        panic!("unexpected {response:?}");
    };
    assert_eq!(doc.revision, since + 1);
    assert!(
        elapsed < Duration::from_secs(5),
        "woke after {elapsed:?}, not on the change"
    );
}

#[test]
fn a_wait_answers_at_once_for_a_stale_revision_and_times_out_otherwise() {
    let f = fixture("wait-basic");
    let current = get(&f).revision;

    let stale = wait_for(&f, current + 100, Duration::from_secs(5));
    assert!(matches!(stale, IpcResponse::ConfigDocument(_)), "{stale:?}");

    let started = std::time::Instant::now();
    let unchanged = wait_for(&f, current, Duration::from_millis(300));
    assert!(
        matches!(unchanged, IpcResponse::ConfigUnchanged),
        "{unchanged:?}"
    );
    assert!(started.elapsed() >= Duration::from_millis(300));
}

#[test]
fn a_waiting_client_is_released_when_the_daemon_stops() {
    let f = fixture("wait-stop");
    let since = get(&f).revision;
    let inst = f.inst.clone();
    let waiter = std::thread::spawn(move || {
        let request = IpcRequest::ConfigWait {
            since_revision: since,
            timeout_ms: 20_000,
        };
        ControlClient::send_with_timeout(&inst, request, Some(Duration::from_secs(25)))
    });
    std::thread::sleep(Duration::from_millis(300));
    let started = std::time::Instant::now();
    f.control.stop();
    let response = waiter.join().unwrap().unwrap();
    assert!(
        matches!(response, IpcResponse::ConfigUnchanged),
        "{response:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

/// `[crossfeed]` is live: an apply publishes it to the running loop without a new session, the
/// variant's defaults fill what the file leaves out, and removing the section switches it off.
#[test]
fn crossfeed_edits_are_live_and_published() {
    use audigma_dsp::{CrossfeedParams, CrossfeedVariant};
    let f = fixture("crossfeed");
    wait_running(&f);
    assert_eq!(f.control.crossfeed(), None);

    let r = apply_file(&f, "\n[crossfeed]\nenabled = true\n", false).unwrap();
    assert_eq!(r.applied, Some(ApplyTier::Live));
    assert_eq!(change_keys(&r), ["crossfeed.enabled"]);
    assert_eq!(f.control.crossfeed(), Some(CrossfeedParams::BAUER_DEFAULT));

    let r = apply_file(
        &f,
        "\n[crossfeed]\nenabled = true\nvariant = \"meier\"\n",
        false,
    )
    .unwrap();
    assert_eq!(r.applied, Some(ApplyTier::Live));
    assert_eq!(change_keys(&r), ["crossfeed.variant"]);
    assert_eq!(
        f.control.crossfeed(),
        Some(CrossfeedParams::new(CrossfeedVariant::Meier, None, None))
    );

    let r = apply_file(
        &f,
        "\n[crossfeed]\nenabled = true\nvariant = \"meier\"\ncutoff_hz = 500\n",
        false,
    )
    .unwrap();
    assert_eq!(change_keys(&r), ["crossfeed.cutoff_hz"]);
    assert_eq!(
        f.control.crossfeed(),
        Some(CrossfeedParams::meier(500.0, 10.0))
    );

    let r = apply_file(
        &f,
        "\n[crossfeed]\nenabled = true\nvariant = \"meier\"\ncutoff_hz = 500\nfeed_db = 6\n",
        false,
    )
    .unwrap();
    assert_eq!(change_keys(&r), ["crossfeed.feed_db"]);
    assert_eq!(
        f.control.crossfeed(),
        Some(CrossfeedParams::meier(500.0, 6.0))
    );
    assert_eq!(f.sessions.load(Ordering::SeqCst), 1, "live: no new session");

    apply_file(&f, "", false).unwrap();
    assert_eq!(f.control.crossfeed(), None);
}

/// Out-of-range values and a non-stereo input are validation errors, also in a dry run.
#[test]
fn crossfeed_validation_errors_name_the_key() {
    let f = fixture("crossfeed-invalid");
    wait_running(&f);
    for (extra, key) in [
        ("\n[crossfeed]\ncutoff_hz = 100\n", "crossfeed.cutoff_hz"),
        ("\n[crossfeed]\nfeed_db = 40\n", "crossfeed.feed_db"),
        (
            "\n[input]\nchannels = 6\n[crossfeed]\nenabled = true\n",
            "crossfeed.enabled",
        ),
    ] {
        match apply_file(&f, extra, true) {
            Err(ConfigError::Invalid { path, .. }) => assert_eq!(path.as_deref(), Some(key)),
            other => panic!("{extra:?}: {other:?}"),
        }
    }
    assert_eq!(f.control.crossfeed(), None);
}

fn set_crossfeed(
    f: &Fixture,
    enabled: bool,
    variant: Option<audigma_dsp::CrossfeedVariant>,
) -> Result<ApplyReport, ConfigError> {
    applied(send(f, IpcRequest::SetCrossfeed { enabled, variant }))
}

#[test]
fn set_crossfeed_applies_live_and_leaves_the_file_alone() {
    use audigma_dsp::{CrossfeedParams, CrossfeedVariant};
    let f = fixture("setcrossfeed");
    wait_running(&f);
    let revision = get(&f).revision;
    let file = std::fs::read(&f.path).unwrap();

    let report = set_crossfeed(&f, true, None).unwrap();
    assert_eq!(change_keys(&report), ["crossfeed.enabled"]);
    assert_eq!(report.applied, Some(ApplyTier::Live));
    assert_eq!(report.revision, revision + 1);
    assert_eq!(status(&f).config_state, Some(ConfigState::Unsaved));
    assert_eq!(f.control.crossfeed(), Some(CrossfeedParams::BAUER_DEFAULT));
    assert_eq!(std::fs::read(&f.path).unwrap(), file, "file untouched");
    let telemetry = status(&f).crossfeed.expect("a crossfeed status");
    assert!(telemetry.enabled);
    assert_eq!(telemetry.variant, Some(CrossfeedVariant::Bauer));
    assert_eq!(telemetry.cutoff_hz, Some(700.0));
    assert_eq!(telemetry.feed_db, Some(4.5));
    let json = serde_json::to_value(&*status(&f)).unwrap();
    let c = &json["crossfeed"];
    assert_eq!(c["enabled"], true);
    assert_eq!(c["active"], false, "no stream runs in this fixture");
    assert_eq!(c["variant"], "bauer");
    assert_eq!(c["cutoff_hz"], 700.0);
    assert_eq!(c["feed_db"], 4.5);
    assert_eq!(c["preamp_db"], 0.0);

    let again = set_crossfeed(&f, true, None).unwrap();
    assert!(again.changes.is_empty());
    assert_eq!(get(&f).revision, revision + 1);

    let report = set_crossfeed(&f, true, Some(CrossfeedVariant::Meier)).unwrap();
    assert_eq!(change_keys(&report), ["crossfeed.variant"]);
    assert_eq!(
        f.control.crossfeed(),
        Some(CrossfeedParams::new(CrossfeedVariant::Meier, None, None))
    );

    // `off` keeps the variant; `on` brings the same one back.
    set_crossfeed(&f, false, None).unwrap();
    assert_eq!(f.control.crossfeed(), None);
    assert!(status(&f).crossfeed.is_none());
    set_crossfeed(&f, true, None).unwrap();
    assert_eq!(
        f.control.crossfeed().map(|p| p.variant),
        Some(CrossfeedVariant::Meier)
    );

    // Cutoff and feed overrides of the configuration survive the switch.
    apply_file(
        &f,
        "\n[crossfeed]\nenabled = false\ncutoff_hz = 500\nfeed_db = 6\n",
        false,
    )
    .unwrap();
    set_crossfeed(&f, true, Some(CrossfeedVariant::Bauer)).unwrap();
    assert_eq!(
        f.control.crossfeed(),
        Some(CrossfeedParams::bauer(500.0, 6.0))
    );
}

#[test]
fn set_crossfeed_is_refused_for_a_non_stereo_input() {
    let f = fixture("setcrossfeed-mono");
    wait_running(&f);
    apply_file(&f, "\n[input]\nchannels = 1\n", false).unwrap();
    let revision = get(&f).revision;
    match set_crossfeed(&f, true, None) {
        Err(ConfigError::Invalid { path, message }) => {
            assert_eq!(path.as_deref(), Some("crossfeed.enabled"));
            assert!(message.contains("stereo"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(get(&f).revision, revision);
    assert_eq!(f.control.crossfeed(), None);
    // Switching it off is always possible.
    assert!(set_crossfeed(&f, false, None).unwrap().changes.is_empty());
}
