//! TUI tests: the state machine through key events, and golden snapshots of the rendered
//! screens on a `TestBackend`. Regenerate goldens with `UPDATE_GOLDEN=1 cargo test`.
#![cfg(feature = "tui")]

use std::path::Path;
use std::time::{Duration, Instant};

use audigma_configurator::assist::benchmark::BenchmarkEvent;
use audigma_configurator::assist::probe::ProbeReport;
use audigma_configurator::tui::app::Row;
use audigma_configurator::tui::{App, Effect, ListItem, Mode, Popup, Screen, draw};
use audigma_settings::meta::UseCase;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const PATH: &str = "/nonexistent/audigma/config.toml";

fn new_app() -> App {
    App::new(Path::new(PATH), None).unwrap()
}

/// A new file, already in guided setup.
fn new_guided() -> App {
    let mut app = new_app();
    assert_eq!(app.screen, Screen::Start);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Guided);
    app
}

fn existing(text: &str) -> App {
    App::new(Path::new(PATH), Some(text)).unwrap()
}

fn key(app: &mut App, code: KeyCode) -> Vec<Effect> {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn press(app: &mut App, keys: &str) {
    for c in keys.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn enter(app: &mut App) {
    key(app, KeyCode::Enter);
}

fn down(app: &mut App, n: usize) {
    for _ in 0..n {
        key(app, KeyCode::Down);
    }
}

/// Moves the cursor onto the key `path`.
fn focus(app: &mut App, path: &str) {
    app.goto_field(path);
    assert_eq!(
        app.focused_field().map(|f| f.path.as_str()),
        Some(path),
        "{path} is not focusable"
    );
}

fn screen(app: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| draw(f, app)).unwrap();
    let buf = t.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut line = String::new();
        for x in 0..buf.area.width {
            line.push_str(buf[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn golden(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("tui_{name}.txt"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!(
            "missing golden {}; run with UPDATE_GOLDEN=1",
            path.display()
        )
    });
    assert_eq!(
        actual, want,
        "golden {name} differs (UPDATE_GOLDEN=1 to accept)"
    );
}

/// Leaves guided setup (a new file starts in it) for the form; an existing file is there already.
fn into_form(app: &mut App) {
    match app.screen {
        Screen::Start => {
            key(app, KeyCode::Down); // "Edit configuration"
            enter(app);
            key(app, KeyCode::Esc); // skip the use-case question
        }
        Screen::Guided => {
            key(app, KeyCode::Esc);
            press(app, "y");
        }
        _ => {}
    }
    assert_eq!(app.screen, Screen::Form);
}

// ---- state machine ---------------------------------------------------------------------

#[test]
fn a_new_file_offers_the_choice_and_an_existing_one_opens_the_form() {
    let mut app = new_app();
    assert_eq!(app.screen, Screen::Start);
    assert!(app.guided.is_none());
    enter(&mut app); // the first item is guided setup
    assert_eq!(app.screen, Screen::Guided);
    assert!(app.guided.is_some());
    let mut app = new_app();
    key(&mut app, KeyCode::Down);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Form, "direct editing");
    assert!(
        matches!(app.popup, Some(Popup::UseCase { .. })),
        "asks the use case"
    );
    assert!(app.guided.is_none());
    let app = existing("schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n");
    assert_eq!(app.screen, Screen::Form);
    assert!(app.guided.is_none());
}

#[test]
fn skipping_guided_setup_keeps_the_answers_and_applies_no_recommendations() {
    let mut app = new_guided();
    enter(&mut app); // interactive desktop (first choice)
    assert_eq!(app.use_case, Some(UseCase::InteractiveDesktop));
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.popup, Some(Popup::ConfirmSkip));
    key(&mut app, KeyCode::Char('n'));
    assert_eq!(app.screen, Screen::Guided, "any other key stays");
    key(&mut app, KeyCode::Esc);
    press(&mut app, "y");
    assert_eq!(app.screen, Screen::Form);
    assert!(app.guided.is_none());
    assert_eq!(app.mode, Mode::Live);
    assert!(!app.draft.is_touched("output.keep_audio_sink_ms"));
}

#[test]
fn skipping_at_the_first_step_leaves_the_use_case_unset() {
    let mut app = new_app();
    into_form(&mut app);
    assert_eq!(app.use_case, None);
    assert_eq!(app.mode, Mode::All);
}

#[test]
fn back_returns_to_the_previous_step() {
    let mut app = new_guided();
    key(&mut app, KeyCode::Backspace);
    assert_eq!(
        app.guided_view().unwrap().id,
        "use-case",
        "no step before the first"
    );
    enter(&mut app);
    assert_eq!(app.guided_view().unwrap().id, "output-path");
    key(&mut app, KeyCode::Backspace);
    assert_eq!(app.guided_view().unwrap().id, "use-case");
    assert_eq!(app.use_case, None);
}

#[test]
fn guided_offline_ends_in_the_offline_section_of_the_form() {
    let mut app = new_guided();
    down(&mut app, 2);
    enter(&mut app); // offline conversion
    assert_eq!(app.guided_view().unwrap().id, "offline-format");
    down(&mut app, 1);
    enter(&mut app); // dsd
    assert_eq!(app.guided_view().unwrap().id, "rate");
    down(&mut app, 2);
    enter(&mut app); // dsd256
    assert!(app.guided.is_none());
    assert_eq!(app.screen, Screen::Form);
    assert_eq!(app.mode, Mode::Offline);
    assert_eq!(
        app.focused(),
        Some(audigma_configurator::tui::app::Row::Section(
            "offline".into()
        ))
    );
    assert_eq!(
        app.set_value("target.dsd_rate"),
        Some(&serde_json::json!("dsd256"))
    );
}

#[test]
fn guided_live_flow_probes_at_the_device_step_and_ends_on_review() {
    let mut app = new_guided();
    enter(&mut app); // interactive desktop
    key(&mut app, KeyCode::Down); // PipeWire sink
    let fx = key(&mut app, KeyCode::Enter);
    assert_eq!(
        fx,
        vec![Effect::Probe],
        "the device step asks for a fresh probe"
    );
    assert!(app.guided_view().unwrap().waiting_for_probe);
    app.on_probe(ProbeReport {
        alsa: Err("none".into()),
        pipewire: Ok(audigma_io::PipeWireProbeReport { sinks: vec![] }),
    });
    let v = app.guided_view().unwrap();
    assert_eq!(v.id, "pipewire-sink");
    assert_eq!(v.choices.len(), 1, "only 'the default sink'");
    assert!(v.problem.is_some(), "the empty probe is reported");
    enter(&mut app); // default sink; the format answers itself (PCM)
    assert_eq!(app.guided_view().unwrap().id, "quality");
    enter(&mut app); // neutral
    assert_eq!(app.guided_view().unwrap().id, "rate-policy");
    enter(&mut app); // follow the source
    assert_eq!(app.guided_view().unwrap().id, "discover");
    let fx = key(&mut app, KeyCode::Enter); // run the benchmark
    assert!(
        matches!(fx.as_slice(), [Effect::StartBenchmark(_)]),
        "{fx:?}"
    );
    assert!(app.discovering());
    // Esc while measuring cancels the benchmark instead of asking to skip.
    assert_eq!(key(&mut app, KeyCode::Esc), vec![Effect::CancelBenchmark]);
    assert!(app.popup.is_none());
    app.on_bench(BenchmarkEvent::Cancelled);
    assert!(!app.discovering());
    enter(&mut app); // continue
    assert_eq!(app.guided_view().unwrap().id, "rate");
    enter(&mut app); // first tier; volume is skipped on PipeWire
    assert!(app.guided.is_none());
    assert_eq!(app.screen, Screen::Review);
    assert!(
        app.review_banner,
        "the review page says where the values came from"
    );
    golden("guided_review", &screen(&app, 80, 24));
    press(&mut app, "f");
    assert_eq!(app.screen, Screen::Form);
    assert!(!app.review_banner);
    assert!(!app.draft.has_errors(), "{:?}", app.issues());
}

#[test]
fn existing_file_does_not_ask() {
    let mut app =
        existing("schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n");
    into_form(&mut app);
    assert!(app.popup.is_none());
    assert_eq!(app.use_case, None);
}

/// A file with presets opens; the presets are one value and have no form row (they have their
/// own editor), while the slots are plain rows.
#[test]
fn a_config_with_presets_opens_and_the_presets_have_no_row() {
    let mut app = existing(
        "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n\
         [eq]\nprimary = \"hd650\"\n[eq.presets.hd650]\ndescription = \"HD 650\"\n\
         [[eq.presets.hd650.filters]]\ntype = \"peaking\"\nfreq_hz = 1000.0\ngain_db = -3.0\n",
    );
    into_form(&mut app);
    assert!(app.issues().is_empty(), "{:?}", app.issues());
    let presets = app.set_value("eq.presets").expect("presets are one value");
    assert_eq!(presets["hd650"]["filters"][0]["gain_db"], -3.0);
    assert!(app.set_value("eq.presets.hd650.description").is_none());
    focus(&mut app, "eq.primary");
    assert_eq!(
        app.set_value("eq.primary").and_then(|v| v.as_str()),
        Some("hd650")
    );
    app.goto_field("eq.presets");
    assert_ne!(
        app.focused_field().map(|f| f.path.as_str()),
        Some("eq.presets")
    );
}

#[test]
fn use_case_sets_the_mode() {
    let mut app = new_app();
    into_form(&mut app);
    press(&mut app, "u");
    down(&mut app, 2);
    enter(&mut app); // offline conversion
    assert_eq!(app.use_case, Some(UseCase::OfflineConversion));
    assert_eq!(app.mode, Mode::Offline);
    press(&mut app, "u");
    key(&mut app, KeyCode::Up);
    enter(&mut app); // headless appliance
    assert_eq!(app.mode, Mode::Live);
    press(&mut app, "m");
    assert_eq!(app.mode, Mode::Offline);
}

#[test]
fn mode_filters_by_applies_to() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    let rows = |a: &App| a.rows().len();
    app.folded.clear();
    let all = rows(&app);
    press(&mut app, "m"); // live
    let live = rows(&app);
    press(&mut app, "m"); // offline
    let offline = rows(&app);
    assert!(live < all && offline < all);
    // `output.backend` is live-only; `offline.*` is convert-only.
    let has = |a: &App, p: &str| {
        a.rows()
            .contains(&audigma_configurator::tui::app::Row::Field(p.into()))
    };
    assert!(!has(&app, "output.backend"));
    press(&mut app, "m"); // all
    press(&mut app, "m"); // live
    assert!(has(&app, "output.backend"));
    assert!(!has(&app, "offline.tail_policy"));
    // Show all brings hidden keys back.
    press(&mut app, "*");
    assert!(has(&app, "offline.tail_policy"));
}

#[test]
fn backend_before_device_passes_through_an_invalid_state() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app.draft
        .set("target.format", &serde_json::json!("pcm"))
        .unwrap();
    app.draft
        .set("target.pcm_rate_hz", &serde_json::json!(192000))
        .unwrap();
    focus(&mut app, "output.backend");
    enter(&mut app);
    // alsa, pipewire: the cursor starts on alsa
    enter(&mut app);
    assert_eq!(
        app.set_value("output.backend").and_then(|v| v.as_str()),
        Some("alsa")
    );
    let issues = app.issues();
    assert!(
        issues
            .iter()
            .any(|i| i.error && i.path.as_deref() == Some("output.device"))
    );
    focus(&mut app, "output.device");
    enter(&mut app);
    press(&mut app, "hw:CARD=K17,DEV=0");
    enter(&mut app);
    assert_eq!(
        app.set_value("output.device").and_then(|v| v.as_str()),
        Some("hw:CARD=K17,DEV=0")
    );
    assert!(
        !app.issues()
            .iter()
            .any(|i| i.path.as_deref() == Some("output.device"))
    );
}

#[test]
fn input_errors_stay_in_the_popup_and_leave_the_draft_alone() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "output.buffer_ms");
    enter(&mut app);
    press(&mut app, "nonsense");
    enter(&mut app);
    assert!(app.popup.is_some());
    assert!(app.set_value("output.buffer_ms").is_none());
    for _ in 0..8 {
        key(&mut app, KeyCode::Backspace);
    }
    press(&mut app, "60");
    enter(&mut app);
    assert!(app.popup.is_none());
    assert_eq!(
        app.set_value("output.buffer_ms").and_then(|v| v.as_i64()),
        Some(60)
    );
    // Backspace on the row resets it.
    key(&mut app, KeyCode::Backspace);
    assert!(app.set_value("output.buffer_ms").is_none());
}

#[test]
fn dsp_threads_takes_a_number_as_the_extra_choice() {
    let mut app =
        existing("schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n");
    into_form(&mut app);
    app.folded.clear();
    focus(&mut app, "runtime.dsp_threads");
    enter(&mut app);
    down(&mut app, 2); // auto, inline, "a number"
    enter(&mut app);
    press(&mut app, "4");
    enter(&mut app);
    assert_eq!(
        app.set_value("runtime.dsp_threads")
            .and_then(|v| v.as_i64()),
        Some(4)
    );
}

#[test]
fn preset_assist_fills_its_keys_and_reports_the_match() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "resampler.phase");
    assert_eq!(
        app.matching_preset("quality-starting-point").as_deref(),
        Some("Neutral")
    );
    press(&mut app, "a");
    down(&mut app, 1); // Apodizing
    enter(&mut app);
    assert_eq!(
        app.matching_preset("quality-starting-point").as_deref(),
        Some("Apodizing")
    );
    // The settings keep `gentle` as its 19 kHz edge.
    assert_eq!(
        app.set_value("resampler.apodization")
            .and_then(|v| v.as_i64()),
        Some(19000)
    );
    // A manual change makes it Custom.
    focus(&mut app, "resampler.phase");
    enter(&mut app);
    key(&mut app, KeyCode::Up);
    enter(&mut app);
    assert_eq!(app.matching_preset("quality-starting-point"), None);
}

#[test]
fn probe_assist_requests_a_probe_and_offers_the_devices() {
    use audigma_configurator::assist::probe::ProbeReport;
    use audigma_io::{AlsaCardReport, AlsaDeviceReport, AlsaProbeReport, PipeWireProbeReport};
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "output.device");
    assert_eq!(press_effects(&mut app, 'a'), vec![Effect::Probe]);
    app.on_probe(ProbeReport {
        alsa: Ok(AlsaProbeReport {
            cards: vec![AlsaCardReport {
                index: 2,
                id: "K17".into(),
                name: "K17".into(),
                longname: "FiiO K17".into(),
                usb_id: None,
                mixer_controls: vec![],
                devices: vec![AlsaDeviceReport {
                    card_index: 2,
                    device_index: 0,
                    id: "USB Audio".into(),
                    name: "USB Audio".into(),
                    device_path: "hw:CARD=K17,DEV=0".into(),
                    is_busy: false,
                    active_status: None,
                    capabilities: None,
                    error: None,
                }],
            }],
        }),
        pipewire: Ok(PipeWireProbeReport { sinks: vec![] }),
    });
    // The modal opened by itself when the probe finished.
    assert!(matches!(app.popup, Some(Popup::List { .. })));
    enter(&mut app);
    assert_eq!(
        app.set_value("output.device").and_then(|v| v.as_str()),
        Some("hw:CARD=K17,DEV=0")
    );
    // Pressing a again probes again instead of reusing the earlier report.
    focus(&mut app, "output.device");
    assert_eq!(press_effects(&mut app, 'a'), vec![Effect::Probe]);
}

#[test]
fn assist_does_not_open_if_the_cursor_moved_during_the_probe() {
    use audigma_configurator::assist::probe::ProbeReport;
    use audigma_io::{AlsaProbeReport, PipeWireProbeReport};
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "output.device");
    assert_eq!(press_effects(&mut app, 'a'), vec![Effect::Probe]);
    focus(&mut app, "output.backend");
    app.on_probe(ProbeReport {
        alsa: Ok(AlsaProbeReport { cards: vec![] }),
        pipewire: Ok(PipeWireProbeReport { sinks: vec![] }),
    });
    assert!(app.popup.is_none());
}

fn press_effects(app: &mut App, c: char) -> Vec<Effect> {
    key(app, KeyCode::Char(c))
}

#[test]
fn review_blocks_save_while_there_are_errors_and_jumps_to_them() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    press(&mut app, "r");
    assert_eq!(app.screen, Screen::Review);
    press(&mut app, "s");
    assert_eq!(app.screen, Screen::Review);
    assert!(app.notice.is_some());
    press(&mut app, "g");
    assert_eq!(app.screen, Screen::Form);
    assert_eq!(
        app.focused(),
        Some(audigma_configurator::tui::app::Row::Section(
            "target".into()
        ))
    );
}

#[test]
fn review_scrolls_with_arrows_and_clamps_at_both_ends() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    let keys = [
        ("target.format", serde_json::json!("pcm")),
        ("target.pcm_rate_hz", serde_json::json!(192000)),
        ("output.backend", serde_json::json!("alsa")),
        ("output.device", serde_json::json!("hw:CARD=K17,DEV=0")),
        ("input.channels", serde_json::json!(2)),
        ("input.rate_mode", serde_json::json!("dynamic")),
        ("input.allow_dsd", serde_json::json!(true)),
        ("output.period_ms", serde_json::json!(5)),
        ("output.device_wait_ms", serde_json::json!(-1)),
        ("output.keep_audio_sink_ms", serde_json::json!(5000)),
        ("output.device_wait_expiry", serde_json::json!("exit")),
        ("output.volume_control", serde_json::json!("software")),
        ("logging.level", serde_json::json!("info")),
        ("resampler.phase", serde_json::json!("linear")),
        ("output.buffer_ms", serde_json::json!(40)),
    ];
    for (k, v) in &keys {
        app.draft.set(k, v).unwrap();
    }
    press(&mut app, "r");
    let short = screen(&app, 80, 24);
    assert!(!short.contains("... and"), "no truncation line: {short}");
    let top = short.clone();
    key(&mut app, KeyCode::Up);
    assert_eq!(screen(&app, 80, 24), top, "cannot scroll above the top");
    down(&mut app, 100);
    let bottom = screen(&app, 80, 24);
    assert_ne!(bottom, top, "scrolled");
    assert!(bottom.contains("output.buffer_ms"), "last key is reachable");
    key(&mut app, KeyCode::Up);
    assert_ne!(
        screen(&app, 80, 24),
        bottom,
        "one Up undoes overshoot immediately"
    );
    key(&mut app, KeyCode::Home);
    assert_eq!(screen(&app, 80, 24), top);
}

#[test]
fn benchmark_is_requested_for_the_exact_settings_and_goes_stale() {
    use audigma_configurator::assist::benchmark::{BenchmarkEvent, Stage};
    let mut app =
        existing("schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n");
    into_form(&mut app);
    press(&mut app, "r");
    let effects = press_effects(&mut app, 'b');
    assert!(matches!(effects.as_slice(), [Effect::StartBenchmark(_)]));
    app.on_bench(BenchmarkEvent::Progress {
        stage: Stage::Workers,
        fraction: 0.5,
    });
    assert_eq!(press_effects(&mut app, 'c'), vec![Effect::CancelBenchmark]);
    app.on_bench(BenchmarkEvent::Cancelled);
    assert!(!app.bench_is_stale());
    app.draft
        .set("gain.preamp_db", &serde_json::json!(-1.0))
        .unwrap();
    assert!(app.bench_is_stale());
}

#[test]
fn save_writes_the_file_and_reports_the_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut app = App::new(&path, None).unwrap();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app.draft
        .set("target.format", &serde_json::json!("pcm"))
        .unwrap();
    app.draft
        .set("target.pcm_rate_hz", &serde_json::json!(192000))
        .unwrap();
    press(&mut app, "r");
    press(&mut app, "s");
    assert_eq!(app.screen, Screen::Save);
    enter(&mut app); // focus starts on Save
    assert!(path.exists());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("pcm_rate_hz = 192000"));
    audigma_settings::Settings::from_toml_str(&text).unwrap();
    // Leaving after a save does not ask to discard.
    press(&mut app, "q");
    assert!(app.quit);
}

#[test]
fn quitting_a_dirty_draft_asks_first() {
    let mut app = new_app();
    into_form(&mut app);
    app.draft
        .set("target.format", &serde_json::json!("pcm"))
        .unwrap();
    press(&mut app, "q");
    assert!(!app.quit);
    key(&mut app, KeyCode::Char('n'));
    assert!(!app.quit);
    press(&mut app, "q");
    press(&mut app, "y");
    assert!(app.quit);
}

#[test]
fn an_unloadable_file_is_refused_with_the_field_error() {
    let err = App::new(
        Path::new(PATH),
        Some("schema_version = 1\n[target]\nformat = \"pcm\"\n[output]\nbackend = \"alsa\"\n"),
    )
    .err()
    .unwrap();
    let msg = err.to_string();
    assert!(msg.contains(PATH), "{msg}");
    assert!(msg.contains("output.device"), "{msg}");
    let err = App::new(Path::new(PATH), Some("[target\nformat = "))
        .err()
        .unwrap();
    assert!(err.to_string().contains("line 1"), "{err}");
}

// ---- snapshots -------------------------------------------------------------------------

#[test]
fn golden_start_new_file() {
    golden("start_new", &screen(&new_app(), 80, 24));
}

#[test]
fn golden_guided_first_step() {
    golden("guided_use_case", &screen(&new_guided(), 80, 24));
}

#[test]
fn golden_use_case_modal() {
    let mut app = new_app();
    into_form(&mut app);
    press(&mut app, "u");
    golden("use_case", &screen(&app, 80, 24));
}

#[test]
fn golden_form_output_section() {
    let mut app = new_app();
    into_form(&mut app);
    press(&mut app, "u");
    down(&mut app, 1);
    enter(&mut app); // headless appliance
    app.draft
        .set("output.backend", &serde_json::json!("alsa"))
        .unwrap();
    app.draft
        .set("output.device", &serde_json::json!("hw:CARD=K17,DEV=0"))
        .unwrap();
    app.draft
        .set("target.format", &serde_json::json!("dsd"))
        .unwrap();
    focus(&mut app, "output.backend");
    golden("form_output", &screen(&app, 80, 24));
}

#[test]
fn golden_form_with_picker_open() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "resampler.phase");
    enter(&mut app);
    key(&mut app, KeyCode::Down);
    golden("picker", &screen(&app, 80, 24));
}

#[test]
fn golden_input_popup_with_error() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "output.buffer_ms");
    enter(&mut app);
    press(&mut app, "999999");
    enter(&mut app);
    golden("input_error", &screen(&app, 80, 24));
}

#[test]
fn golden_review_with_errors() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app.draft
        .set("output.backend", &serde_json::json!("alsa"))
        .unwrap();
    press(&mut app, "r");
    golden("review_errors", &screen(&app, 80, 24));
}

#[test]
fn golden_save_page() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app.draft
        .set("target.format", &serde_json::json!("pcm"))
        .unwrap();
    app.draft
        .set("target.pcm_rate_hz", &serde_json::json!(192000))
        .unwrap();
    press(&mut app, "r");
    press(&mut app, "s");
    golden("save", &screen(&app, 80, 24));
}

#[test]
fn golden_too_small() {
    golden("too_small", &screen(&new_app(), 60, 12));
}

#[test]
fn golden_picker_wraps_long_option_summaries() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "output.volume_control");
    enter(&mut app);
    golden("picker_long", &screen(&app, 80, 24));
}

fn popup_list(app: &App) -> (&[ListItem], usize) {
    match &app.popup {
        Some(Popup::List { items, sel, .. }) => (items, *sel),
        other => panic!("expected a list popup, got {other:?}"),
    }
}

#[test]
fn picker_starts_on_the_first_option_without_a_use_case_or_default() {
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "output.backend");
    enter(&mut app);
    let (items, sel) = popup_list(&app);
    assert_eq!(sel, 0);
    assert!(items[0].label.starts_with("alsa"));
    assert!(!items.iter().any(|i| i.label.contains("Recommended")));
}

#[test]
fn picker_preselects_and_tags_the_use_case_recommendation() {
    let mut app = new_app();
    app.use_case = Some(UseCase::InteractiveDesktop);
    focus(&mut app, "output.device_wait_expiry");
    enter(&mut app);
    let (items, sel) = popup_list(&app);
    // default is `exit`, listed first; the desktop recommendation is `pause`.
    assert_eq!(sel, 1);
    assert!(items[0].label.starts_with("Exit"));
    assert!(
        items[1]
            .label
            .ends_with("(Recommended for interactive desktop)")
    );
}

#[test]
fn picker_prefers_the_value_already_set() {
    let mut app = new_app();
    app.use_case = Some(UseCase::InteractiveDesktop);
    focus(&mut app, "output.backend");
    enter(&mut app);
    key(&mut app, KeyCode::Down);
    enter(&mut app); // pipewire
    focus(&mut app, "output.backend");
    enter(&mut app);
    // alsa (recommended) is first; the cursor stays on the value the draft already sets.
    assert_eq!(popup_list(&app).1, 1);
}

const SLOTS: &str = "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n\
                     [eq]\nprimary = \"b\"\n[eq.presets.b]\ndescription = \"Bass\"\n\
                     [eq.presets.a]\n";

fn slots_app() -> App {
    let mut app = existing(SLOTS);
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app
}

const IMPORT_LABEL: &str = "Import APO / AutoEQ file…";

fn slot_labels(app: &App) -> Vec<&str> {
    popup_list(app).0.iter().map(|i| i.label.as_str()).collect()
}

#[test]
fn the_eq_slots_keep_their_rows_and_the_presets_do_not() {
    let app = slots_app();
    let rows = app.rows();
    assert!(rows.contains(&Row::Field("eq.primary".into())));
    assert!(rows.contains(&Row::Field("eq.overlay".into())));
    assert!(!rows.contains(&Row::Field("eq.presets".into())));
}

#[test]
fn an_eq_slot_picker_lists_off_and_the_presets_with_the_cursor_on_the_value() {
    let mut app = slots_app();
    focus(&mut app, "eq.primary");
    enter(&mut app);
    assert_eq!(slot_labels(&app), ["off", "a", "b", IMPORT_LABEL]);
    let (items, sel) = popup_list(&app);
    assert_eq!(sel, 2);
    assert_eq!(items[2].summary, "Bass");
    key(&mut app, KeyCode::Up);
    enter(&mut app);
    assert_eq!(
        app.set_value("eq.primary").and_then(|v| v.as_str()),
        Some("a")
    );
    focus(&mut app, "eq.primary");
    enter(&mut app);
    key(&mut app, KeyCode::Up);
    enter(&mut app);
    assert_eq!(
        app.set_value("eq.primary").and_then(|v| v.as_str()),
        Some("off")
    );
}

#[test]
fn an_unset_eq_slot_starts_on_off() {
    let mut app = slots_app();
    focus(&mut app, "eq.overlay");
    enter(&mut app);
    assert_eq!(slot_labels(&app), ["off", "a", "b", IMPORT_LABEL]);
    assert_eq!(popup_list(&app).1, 0);
}

// ---- APO / AutoEQ import ---------------------------------------------------------------

const APO_TEXT: &str = "Preamp: -6.4 dB\n\
                        Filter 1: ON LS Fc 105 Hz Gain 2.5 dB\n\
                        Filter 2: ON PK Fc 1000 Hz Gain -3.0 dB Q 2.0\n\
                        Filter 3: OFF PK Fc 5000 Hz Gain 1.0 dB Q 1.0\n";

/// `SLOTS` with an old description and filter on `a`.
const SLOTS_OLD_A: &str = "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n\
                           [eq]\nprimary = \"b\"\n[eq.presets.b]\ndescription = \"Bass\"\n\
                           [eq.presets.a]\ndescription = \"Old\"\n\
                           filters = [{ type = \"peaking\", freq_hz = 100.0, gain_db = 1.0, q = 1.0 }]\n";

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// From the form: opens `slot`'s picker, chooses the import item and types `path`, without
/// pressing Enter on it.
fn open_import(app: &mut App, slot: &str, path: &str) {
    focus(app, slot);
    enter(app);
    down(app, 10); // clamps on the last item, the import one
    assert_eq!(slot_labels(app).last(), Some(&IMPORT_LABEL));
    enter(app);
    press(app, path);
}

/// The input popup's (title, hint, buf, error).
fn input_popup(app: &App) -> (&str, &str, &str, Option<&str>) {
    match &app.popup {
        Some(Popup::Input {
            title,
            hint,
            buf,
            error,
            ..
        }) => (title, hint, buf, error.as_deref()),
        other => panic!("expected an input popup, got {other:?}"),
    }
}

/// Replaces the input popup's text.
fn retype(app: &mut App, text: &str) {
    for _ in 0..80 {
        key(app, KeyCode::Backspace);
    }
    press(app, text);
}

/// Imports `APO_TEXT` from a file called `name` into `slot`, up to the name popup.
fn import_to_name_popup(app: &mut App, dir: &Path, name: &str, slot: &str) {
    let path = write_file(dir, name, APO_TEXT.as_bytes());
    open_import(app, slot, path.to_str().unwrap());
    enter(app);
    assert_eq!(input_popup(app).0, "Preset name", "{:?}", app.popup);
}

fn has_null(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::Array(a) => a.iter().any(has_null),
        serde_json::Value::Object(o) => o.values().any(has_null),
        _ => false,
    }
}

/// The preset `name` as the draft sets it (the whole `eq.presets` table is one value).
fn preset_of<'a>(app: &'a App, name: &str) -> Option<&'a serde_json::Value> {
    app.set_value("eq.presets")?.get(name)
}

fn slot_value<'a>(app: &'a App, path: &str) -> Option<&'a str> {
    app.set_value(path).and_then(|v| v.as_str())
}

#[test]
fn an_imported_file_goes_through_the_path_and_name_popups_into_the_slot() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    let path = write_file(
        dir.path(),
        "Some HD650 ParametricEQ.txt",
        APO_TEXT.as_bytes(),
    );
    open_import(&mut app, "eq.overlay", path.to_str().unwrap());
    let (title, hint, buf, error) = input_popup(&app);
    assert_eq!(title, "Import APO / AutoEQ file");
    assert!(hint.contains("~ is your home folder"));
    assert_eq!(buf, path.to_str().unwrap());
    assert_eq!(error, None);
    enter(&mut app);

    let (title, hint, buf, error) = input_popup(&app);
    assert_eq!(title, "Preset name");
    assert_eq!(buf, "some-hd650");
    assert_eq!(error, None);
    let mut lines = hint.lines();
    let first = lines.next().unwrap();
    assert!(
        first.starts_with("2 filters · preamp \u{2212}6.4 dB dropped · "),
        "{first}"
    );
    assert!(first.ends_with(" · 1 note"), "{first}");
    assert_eq!(lines.next(), Some("Line 4: filter is OFF, skipped"));
    assert!(!app.dirty());

    enter(&mut app);
    assert!(app.popup.is_none());
    assert!(app.dirty());
    let preset = preset_of(&app, "some-hd650").unwrap();
    assert_eq!(preset["description"], "Some HD650");
    let filters = preset["filters"].as_array().unwrap();
    assert_eq!(filters.len(), 2);
    assert_eq!(filters[1]["freq_hz"], 1000.0);
    assert!(filters[0].get("channels").is_none());
    assert!(!has_null(preset), "{preset}");
    assert_eq!(slot_value(&app, "eq.overlay"), Some("some-hd650"));
    assert_eq!(slot_value(&app, "eq.primary"), Some("b"));
}

#[test]
fn the_suggested_name_can_be_edited() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    import_to_name_popup(
        &mut app,
        dir.path(),
        "Some HD650 ParametricEQ.txt",
        "eq.overlay",
    );
    retype(&mut app, "my_hd-650");
    enter(&mut app);
    assert!(app.popup.is_none());
    assert!(preset_of(&app, "my_hd-650").is_some());
    assert!(preset_of(&app, "some-hd650").is_none());
    assert_eq!(slot_value(&app, "eq.overlay"), Some("my_hd-650"));
}

#[test]
fn a_one_filter_import_reads_in_the_singular() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    let path = write_file(
        dir.path(),
        "one.txt",
        b"Filter: ON PK Fc 1000 Hz Gain -3 dB Q 2\n",
    );
    open_import(&mut app, "eq.primary", path.to_str().unwrap());
    enter(&mut app);
    assert_eq!(input_popup(&app).1, "1 filter");
}

#[test]
fn a_missing_file_keeps_the_path_popup_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    let path = dir.path().join("nope.txt");
    open_import(&mut app, "eq.overlay", path.to_str().unwrap());
    enter(&mut app);
    let (title, _, buf, error) = input_popup(&app);
    assert_eq!(title, "Import APO / AutoEQ file");
    assert_eq!(buf, path.to_str().unwrap());
    assert!(
        error.unwrap().starts_with("Cannot read the file: "),
        "{error:?}"
    );
    assert!(!app.dirty());
}

#[test]
fn an_empty_path_is_refused() {
    let mut app = slots_app();
    open_import(&mut app, "eq.overlay", "  ");
    enter(&mut app);
    assert_eq!(input_popup(&app).3, Some("Enter a file path."));
}

#[test]
fn a_file_that_is_not_utf8_text_and_a_folder_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    // 0xff is never valid UTF-8, and the bytes are not a UTF-8 BOM either.
    let bad = write_file(dir.path(), "bad.txt", &[0xff, 0xfe, 0x00, b'P', 0x00]);
    open_import(&mut app, "eq.overlay", bad.to_str().unwrap());
    enter(&mut app);
    assert_eq!(input_popup(&app).3, Some("The file is not UTF-8 text."));

    retype(&mut app, dir.path().to_str().unwrap());
    enter(&mut app);
    assert_eq!(input_popup(&app).3, Some("This is a folder, not a file."));
    assert!(!app.dirty());
}

#[test]
fn a_file_over_one_mebibyte_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    let big = write_file(dir.path(), "big.txt", &vec![b'#'; 1024 * 1024 + 1]);
    open_import(&mut app, "eq.overlay", big.to_str().unwrap());
    enter(&mut app);
    assert_eq!(input_popup(&app).3, Some("The file is larger than 1 MiB."));
}

#[test]
fn a_file_with_bad_lines_shows_the_first_and_counts_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    let path = write_file(dir.path(), "bad.txt", b"nonsense\nBogus: 1\nPreamp: x\n");
    open_import(&mut app, "eq.overlay", path.to_str().unwrap());
    enter(&mut app);
    let error = input_popup(&app).3.unwrap().to_string();
    assert!(error.starts_with("Line 1: "), "{error}");
    assert!(error.ends_with("\n+2 more"), "{error}");
    assert!(!error.contains("Line 2"), "{error}");
    let text = screen(&app, 80, 24);
    assert!(text.contains("Line 1: "), "{text}");
    assert!(text.contains("+2 more"), "{text}");
    assert!(!app.dirty());
}

#[test]
fn an_import_with_no_filters_is_a_flat_preset() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    let path = write_file(dir.path(), "flat.txt", b"# nothing\n");
    open_import(&mut app, "eq.overlay", path.to_str().unwrap());
    enter(&mut app);
    assert_eq!(input_popup(&app).1, "0 filters");
    enter(&mut app);
    assert_eq!(slot_value(&app, "eq.overlay"), Some("flat"));
}

#[test]
fn an_invalid_preset_name_stays_in_the_name_popup() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    import_to_name_popup(&mut app, dir.path(), "x.txt", "eq.overlay");
    for bad in ["off", "a b", &"n".repeat(33), ""] {
        retype(&mut app, bad);
        enter(&mut app);
        let (title, _, buf, error) = input_popup(&app);
        assert_eq!(title, "Preset name", "{bad:?}");
        assert_eq!(buf, bad);
        assert!(error.is_some(), "{bad:?} was accepted");
        assert!(!app.dirty(), "{bad:?}");
    }
    retype(&mut app, &"n".repeat(32));
    enter(&mut app);
    assert!(app.popup.is_none());
}

#[test]
fn a_taken_name_asks_before_replacing_and_replacing_keeps_the_other_slots() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = existing(SLOTS_OLD_A);
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    focus(&mut app, "eq.primary");
    enter(&mut app);
    key(&mut app, KeyCode::Up);
    enter(&mut app); // eq.primary = a
    assert_eq!(slot_value(&app, "eq.primary"), Some("a"));

    import_to_name_popup(&mut app, dir.path(), "x.txt", "eq.overlay");
    let hint = input_popup(&app).1.to_string();
    retype(&mut app, "a");
    enter(&mut app);
    let confirm_sel = |app: &App| match &app.popup {
        Some(Popup::ConfirmReplace { name, sel, .. }) => {
            assert_eq!(name, "a");
            *sel
        }
        other => panic!("expected the replace confirmation, got {other:?}"),
    };
    assert_eq!(confirm_sel(&app), 1, "starts on Choose another name");

    // Choose another name: back to the name popup with the name and the same hint.
    enter(&mut app);
    let (title, h, buf, error) = input_popup(&app);
    assert_eq!(
        (title, h, buf, error),
        ("Preset name", hint.as_str(), "a", None)
    );
    enter(&mut app);
    confirm_sel(&app);
    // Esc does the same.
    key(&mut app, KeyCode::Esc);
    assert_eq!(input_popup(&app).2, "a");
    assert!(preset_of(&app, "a").unwrap()["description"] == "Old");

    // Replace.
    enter(&mut app);
    key(&mut app, KeyCode::Up);
    assert_eq!(confirm_sel(&app), 0);
    enter(&mut app);
    assert!(app.popup.is_none());
    let preset = preset_of(&app, "a").unwrap();
    assert_eq!(preset["description"], "x");
    let filters = preset["filters"].as_array().unwrap();
    assert_eq!(filters.len(), 2);
    assert_eq!(filters[1]["freq_hz"], 1000.0);
    assert!(!has_null(preset), "{preset}");
    assert_eq!(slot_value(&app, "eq.primary"), Some("a"));
    assert_eq!(slot_value(&app, "eq.overlay"), Some("a"));
}

#[test]
fn escape_on_either_import_popup_leaves_the_draft_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    open_import(&mut app, "eq.overlay", "whatever");
    key(&mut app, KeyCode::Esc);
    assert!(app.popup.is_none());
    assert!(!app.dirty());

    import_to_name_popup(&mut app, dir.path(), "x.txt", "eq.overlay");
    key(&mut app, KeyCode::Esc);
    assert!(app.popup.is_none());
    assert!(!app.dirty());
    assert!(preset_of(&app, "x").is_none());
}

#[test]
fn a_batch_with_a_failing_edit_applies_nothing() {
    use audigma_configurator::tui::app::ListAction;
    let mut app = slots_app();
    let ok = ("target.pcm_rate_hz".to_string(), serde_json::json!(44100));
    // A preset must be a table.
    let bad = ("eq.presets.x".to_string(), serde_json::json!("not a table"));
    app.popup = Some(Popup::List {
        title: "t".into(),
        items: vec![ListItem {
            label: "batch".into(),
            summary: String::new(),
            option: None,
            action: ListAction::Set(vec![ok, bad]),
        }],
        sel: 0,
    });
    enter(&mut app);
    assert!(app.notice.as_deref().unwrap().starts_with("eq.presets.x: "));
    assert_eq!(
        app.set_value("target.pcm_rate_hz"),
        Some(&serde_json::json!(192000))
    );
    assert!(!app.dirty());
}

#[test]
fn expand_path_replaces_a_leading_tilde_only() {
    use audigma_configurator::tui::app::expand_path;
    use std::path::PathBuf;
    let home = Some(Path::new("/home/me"));
    assert_eq!(expand_path("~", home), PathBuf::from("/home/me"));
    assert_eq!(
        expand_path("~/x/y.txt", home),
        PathBuf::from("/home/me/x/y.txt")
    );
    assert_eq!(expand_path("~user/x", home), PathBuf::from("~user/x"));
    assert_eq!(expand_path("/abs/~/x", home), PathBuf::from("/abs/~/x"));
    assert_eq!(expand_path("rel/x", home), PathBuf::from("rel/x"));
    assert_eq!(expand_path("~/x", None), PathBuf::from("~/x"));
    assert_eq!(expand_path("~", None), PathBuf::from("~"));
}

#[test]
fn the_save_path_expands_a_tilde() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let mut app = new_app();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app.draft
        .set("target.format", &serde_json::json!("pcm"))
        .unwrap();
    app.draft
        .set("target.pcm_rate_hz", &serde_json::json!(192000))
        .unwrap();
    press(&mut app, "r");
    press(&mut app, "s");
    assert_eq!(app.screen, Screen::Save);
    for _ in 0..3 {
        key(&mut app, KeyCode::Up); // focus starts on Save
    }
    enter(&mut app); // the path row
    retype(&mut app, "~/out.toml");
    enter(&mut app);
    let want = Path::new(&home).join("out.toml");
    assert_eq!(app.save.path, want.display().to_string());
    assert_eq!(app.save.exists, want.exists());
}

#[test]
fn golden_import_name_popup_with_summary() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    import_to_name_popup(
        &mut app,
        dir.path(),
        "Some HD650 ParametricEQ.txt",
        "eq.overlay",
    );
    golden("import_name", &screen(&app, 80, 24));
}

#[test]
fn golden_import_replace_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = slots_app();
    import_to_name_popup(&mut app, dir.path(), "x.txt", "eq.overlay");
    retype(&mut app, "b");
    enter(&mut app);
    golden("import_replace", &screen(&app, 80, 24));
}

// ---- guided screens --------------------------------------------------------------------

fn k17_probe() -> ProbeReport {
    use audigma_io::alsa::probe::{DeviceCapabilities, DopSupport, NativeDsdSupport};
    use audigma_io::{AlsaCardReport, AlsaDeviceReport, AlsaProbeReport};
    ProbeReport {
        alsa: Ok(AlsaProbeReport {
            cards: vec![AlsaCardReport {
                index: 3,
                id: "K17".into(),
                name: "USB-Audio".into(),
                longname: "FiiO K17".into(),
                usb_id: None,
                mixer_controls: vec![],
                devices: vec![AlsaDeviceReport {
                    card_index: 3,
                    device_index: 0,
                    id: "USB Audio".into(),
                    name: "USB Audio".into(),
                    device_path: "hw:CARD=K17,DEV=0".into(),
                    is_busy: false,
                    active_status: None,
                    capabilities: Some(DeviceCapabilities {
                        formats: vec!["S32_LE".into()],
                        rates_hz: vec![44100, 48000, 88200, 96000, 176400, 192000],
                        min_channels: 2,
                        max_channels: 2,
                        native_dsd: NativeDsdSupport {
                            supported: true,
                            formats: vec![],
                            max_frame_rate_hz: None,
                            max_dsd_tier: Some("DSD512".into()),
                            dsd_raw: None,
                        },
                        dop: DopSupport {
                            supported: false,
                            max_dop_tier: None,
                            supported_containers: vec![],
                        },
                        usb_altsets: vec![],
                    }),
                    error: None,
                }],
            }],
        }),
        pipewire: Err("none".into()),
    }
}

#[test]
fn golden_guided_device_step() {
    let mut app = new_guided();
    enter(&mut app); // interactive desktop
    enter(&mut app); // ALSA
    golden("guided_probing", &screen(&app, 80, 24));
    app.on_probe(k17_probe());
    golden("guided_device", &screen(&app, 80, 24));
}

#[test]
fn golden_guided_rates_with_results_and_unsupported_tiers() {
    let mut app = new_guided();
    enter(&mut app); // interactive desktop
    enter(&mut app); // ALSA
    app.on_probe(k17_probe());
    enter(&mut app); // the K17
    golden("guided_format", &screen(&app, 80, 24)); // no DoP offered
    enter(&mut app); // DSD, native (the recommended one)
    enter(&mut app); // neutral
    enter(&mut app); // follow the source
    let fx = key(&mut app, KeyCode::Enter); // run the benchmark
    assert!(matches!(fx.as_slice(), [Effect::StartBenchmark(_)]));
    app.on_bench(BenchmarkEvent::Failed("no benchmark in tests".into()));
    golden("guided_discovery", &screen(&app, 80, 24));
    enter(&mut app); // continue
    golden("guided_rate", &screen(&app, 80, 24));
}

// ---- live editing (`configure tui --live`) ----------------------------------------------------

mod common;

use std::sync::Arc;

use audigma_configurator::live::{ConfigError, FileComparison};
use audigma_configurator::tui::help_lines;
use common::FakeDaemon;

fn live_app() -> (Arc<FakeDaemon>, App) {
    let daemon = FakeDaemon::new();
    let mut app = App::open_live(daemon.clone(), "default").unwrap();
    app.set_auto_apply_delay(Duration::ZERO);
    (daemon, app)
}

/// A live app whose auto-apply applies 200 ms after the first edit it carries.
fn debounced_app() -> (Arc<FakeDaemon>, App) {
    let (daemon, mut app) = live_app();
    app.set_auto_apply_delay(Duration::from_millis(200));
    (daemon, app)
}

/// Types `text` into the input popup of `path`.
fn type_value(app: &mut App, path: &str, text: &str) {
    focus(app, path);
    enter(app);
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
    enter(app);
    assert!(app.popup.is_none(), "{path}: {:?}", app.popup);
}

fn running_toml(daemon: &FakeDaemon) -> String {
    toml::to_string(&daemon.running().0).unwrap()
}

/// Someone else sets the preamp to -1 and the log level to debug; then I set the preamp to -3,
/// which auto-apply sends at a stale revision.
fn conflicted_app() -> (Arc<FakeDaemon>, App) {
    let (daemon, mut app) = live_app();
    daemon.others_apply("\n[gain]\npreamp_db = -1.0\n\n[logging]\nlevel = \"debug\"\n");
    type_value(&mut app, "gain.preamp_db", "-3.0");
    (daemon, app)
}

fn help_text(app: &App) -> String {
    help_lines(app, 60, None)
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_live_edit_is_applied_at_once_and_a_session_edit_is_held_until_apply() {
    let (daemon, mut app) = live_app();
    assert_eq!(app.screen, Screen::Form);

    type_value(&mut app, "gain.preamp_db", "-2.0");
    assert_eq!(daemon.running().1, 2);
    assert!(running_toml(&daemon).contains("preamp_db = -2.0"));
    assert!(screen(&app, 80, 24).contains("Applied (applies live, revision 2): gain.preamp_db"));

    // `output.buffer_ms` reopens the devices: it stays in the draft.
    type_value(&mut app, "output.buffer_ms", "40");
    assert_eq!(daemon.running().1, 2, "a held change is not sent");
    assert_eq!(app.live_held().len(), 1);
    let shown = screen(&app, 80, 24);
    assert!(
        shown.contains("A applies · 1 change wait (devices reopened): output.buffer_ms"),
        "{shown}"
    );
    assert!(shown.contains("»"), "the held key is marked in the list");

    // Quitting would lose it.
    press(&mut app, "q");
    assert_eq!(app.popup, Some(Popup::ConfirmQuit));
    press(&mut app, "n");
    assert!(!app.quit);

    press(&mut app, "A");
    assert_eq!(app.screen, Screen::Apply);
    assert!(screen(&app, 80, 24).contains("output.buffer_ms"));
    enter(&mut app);
    assert!(running_toml(&daemon).contains("buffer_ms = 40"));
    assert_eq!(daemon.running().1, 3);
    assert!(app.live_held().is_empty());
    assert_eq!(app.screen, Screen::Apply, "Apply keeps the page open");

    press(&mut app, "q");
    assert!(app.quit, "nothing is unapplied any more");
}

#[test]
fn quitting_after_everything_was_applied_does_not_ask() {
    let (_daemon, mut app) = live_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    press(&mut app, "q");
    assert!(app.quit);
    assert!(app.popup.is_none());
}

#[test]
fn a_refused_edit_is_shown_and_sent_again_with_the_next_one() {
    let (daemon, mut app) = live_app();
    *daemon.refuse.lock().unwrap() = Some(ConfigError::Unreachable("no answer".into()));
    type_value(&mut app, "gain.preamp_db", "-2.0");
    assert_eq!(daemon.running().1, 1);
    assert!(
        screen(&app, 80, 24).contains("Not applied: cannot reach the daemon: no answer"),
        "{}",
        screen(&app, 80, 24)
    );
    assert!(app.live_unapplied());
    press(&mut app, "q");
    assert_eq!(app.popup, Some(Popup::ConfirmQuit), "the draft is kept");
    press(&mut app, "n");

    *daemon.refuse.lock().unwrap() = None;
    type_value(&mut app, "input.dsd.gain_db", "-1.5");
    assert_eq!(daemon.running().1, 2);
    let doc = running_toml(&daemon);
    assert!(
        doc.contains("preamp_db = -2.0") && doc.contains("gain_db = -1.5"),
        "{doc}"
    );
    assert!(!app.live_unapplied());
}

#[test]
fn auto_apply_can_be_switched_off_and_on_again() {
    let (daemon, mut app) = live_app();
    press(&mut app, "t");
    assert!(screen(&app, 80, 24).contains("auto-apply off"));
    type_value(&mut app, "gain.preamp_db", "-2.0");
    assert_eq!(daemon.running().1, 1, "nothing is sent with auto-apply off");
    assert!(screen(&app, 80, 24).contains("auto-apply off · unapplied"));
    press(&mut app, "q");
    assert_eq!(app.popup, Some(Popup::ConfirmQuit));
    press(&mut app, "n");

    press(&mut app, "t");
    assert_eq!(
        daemon.running().1,
        2,
        "turning it on applies what is pending"
    );
    assert!(screen(&app, 80, 24).contains("auto-apply on"));
}

#[test]
fn save_writes_the_file_at_once_only_when_nothing_is_unapplied() {
    let (daemon, mut app) = live_app();
    press(&mut app, "s");
    assert!(app.quit);
    assert_eq!(*daemon.saves.lock().unwrap(), vec![1]);
    assert!(app.live_saved().is_some());

    let (daemon, mut app) = live_app();
    type_value(&mut app, "output.buffer_ms", "40");
    press(&mut app, "s");
    assert_eq!(app.screen, Screen::Apply);
    assert!(!app.quit && daemon.saves.lock().unwrap().is_empty());
    press(&mut app, "s"); // Apply & Save
    assert!(app.quit);
    assert!(running_toml(&daemon).contains("buffer_ms = 40"));
    assert_eq!(*daemon.saves.lock().unwrap(), vec![2]);
}

#[test]
fn a_stale_revision_pauses_auto_apply_until_it_is_resolved_with_merge() {
    let (daemon, mut app) = conflicted_app();
    assert_eq!(daemon.running().1, 2, "nothing of mine was applied");
    let shown = screen(&app, 80, 24);
    assert!(shown.contains("c resolves"), "{shown}");

    press(&mut app, "c");
    assert_eq!(app.screen, Screen::Conflict);
    golden("live_conflict", &screen(&app, 80, 24));

    press(&mut app, "m");
    assert_eq!(app.screen, Screen::Form);
    let doc = running_toml(&daemon);
    assert!(doc.contains("preamp_db = -3.0"), "mine wins a shared key");
    assert!(doc.contains("level = \"debug\""), "theirs is kept");
    assert!(!app.live_unapplied());
    assert!(app.live.as_ref().unwrap().conflict.is_none());
}

#[test]
fn overwrite_reverts_what_the_others_changed_and_discard_drops_my_changes() {
    let (daemon, mut app) = conflicted_app();
    press(&mut app, "c");
    press(&mut app, "o");
    let doc = running_toml(&daemon);
    assert!(doc.contains("preamp_db = -3.0"));
    assert!(!doc.contains("debug"), "their log level is reverted");

    let (daemon, mut app) = conflicted_app();
    press(&mut app, "c");
    press(&mut app, "d");
    assert_eq!(daemon.running().1, 2, "discard applies nothing");
    assert_eq!(
        app.resolved_value("gain.preamp_db"),
        Some(&serde_json::json!(-1.0)),
        "the draft is the running document again"
    );
    assert!(!app.live_unapplied());
}

#[test]
fn a_conflict_can_be_left_and_found_again_and_the_picker_selects_with_enter() {
    let (daemon, mut app) = conflicted_app();
    press(&mut app, "c");
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, Screen::Form);
    press(&mut app, "A"); // Apply goes to the conflict while there is one
    assert_eq!(app.screen, Screen::Conflict);
    key(&mut app, KeyCode::Down);
    enter(&mut app); // Overwrite
    assert!(running_toml(&daemon).contains("preamp_db = -3.0"));
    assert!(!running_toml(&daemon).contains("debug"));
}

#[test]
fn validating_is_off_while_editing_a_running_daemon() {
    let (_daemon, mut app) = live_app();
    press(&mut app, "r");
    assert_eq!(app.screen, Screen::Review);
    assert!(key(&mut app, KeyCode::Char('b')).is_empty());
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|n| n.contains("Validating is off"))
    );
    assert!(screen(&app, 80, 24).contains("off while editing a running daemon"));
}

#[test]
fn the_help_pane_says_how_a_key_takes_effect() {
    let (_daemon, mut app) = live_app();
    focus(&mut app, "gain.preamp_db");
    assert!(help_text(&app).contains("Applies: applies live"));
    focus(&mut app, "output.buffer_ms");
    assert!(help_text(&app).contains("Applies: devices reopened"));
    focus(&mut app, "runtime.systray");
    assert!(help_text(&app).contains("needs restart"));
}

#[test]
fn golden_live_form_with_a_held_change() {
    let (_daemon, mut app) = live_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    type_value(&mut app, "output.buffer_ms", "40");
    golden("live_form_held", &screen(&app, 80, 24));
}

#[test]
fn golden_live_apply_page() {
    let (_daemon, mut app) = live_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    type_value(&mut app, "output.buffer_ms", "40");
    press(&mut app, "A");
    golden("live_apply", &screen(&app, 80, 24));
}

#[test]
fn the_review_page_lists_what_the_config_file_lacks_and_follows_a_save_elsewhere() {
    let (daemon, mut app) = live_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    assert!(screen(&app, 80, 24).contains("unsaved (1)"));
    press(&mut app, "r");
    let shown = screen(&app, 80, 40);
    assert!(shown.contains("Not in the config file (1)"), "{shown}");
    assert!(shown.contains("gain.preamp_db: 0.0 → -2.0"), "{shown}");
    assert!(shown.contains("Edited in this session (1)"), "{shown}");
    golden("live_review", &shown);

    // `audigma config save` from elsewhere does not change the revision; opening Review asks.
    daemon.saved_elsewhere();
    key(&mut app, KeyCode::Esc);
    press(&mut app, "r");
    let shown = screen(&app, 80, 40);
    assert!(shown.contains("Not in the config file (0)"), "{shown}");
    assert!(shown.contains("Edited in this session (1)"), "{shown}");
    assert!(screen(&app, 80, 24).contains("rev 2 · saved"));
}

#[test]
fn a_missing_config_file_says_so_instead_of_listing_keys() {
    let (daemon, mut app) = live_app();
    *daemon.file_override.lock().unwrap() = Some(FileComparison::Missing);
    press(&mut app, "r");
    let shown = screen(&app, 80, 40);
    assert!(
        shown.contains("No config file yet: saving creates it."),
        "{shown}"
    );
    assert!(!shown.contains("Not in the config file ("), "{shown}");
}

#[test]
fn a_live_edit_waits_for_the_delay_and_a_tick_applies_it() {
    let (daemon, mut app) = debounced_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    let now = Instant::now();
    assert_eq!(daemon.running().1, 1);
    app.tick(now);
    assert_eq!(daemon.running().1, 1, "not due yet");
    app.tick(now + Duration::from_millis(250));
    assert_eq!(daemon.running().1, 2);
    assert!(screen(&app, 80, 24).contains("Applied (applies live"));
}

#[test]
fn the_poll_timeout_shrinks_towards_a_pending_apply() {
    let (_daemon, mut app) = debounced_app();
    let idle = Instant::now();
    assert_eq!(app.poll_timeout(idle), Duration::from_millis(80));
    type_value(&mut app, "gain.preamp_db", "-2.0");
    let now = Instant::now();
    assert!(app.poll_timeout(now) <= Duration::from_millis(80));
    // The deadline is a little over `now - slack + 200 ms`: ten milliseconds before it,
    // the wait is at most ten milliseconds plus the slack.
    let near = now + Duration::from_millis(190);
    assert!(app.poll_timeout(near) <= Duration::from_millis(30));
    assert_eq!(
        app.poll_timeout(now + Duration::from_secs(5)),
        Duration::ZERO
    );
}

#[test]
fn turning_auto_apply_off_applies_the_waiting_edit() {
    let (daemon, mut app) = debounced_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    assert_eq!(daemon.running().1, 1);
    press(&mut app, "t");
    assert_eq!(daemon.running().1, 2);
    assert!(running_toml(&daemon).contains("preamp_db = -2.0"));
}

#[test]
fn quitting_applies_the_waiting_edit_and_does_not_ask() {
    let (daemon, mut app) = debounced_app();
    type_value(&mut app, "gain.preamp_db", "-2.0");
    assert_eq!(daemon.running().1, 1);
    press(&mut app, "q");
    assert_eq!(daemon.running().1, 2);
    assert!(app.popup.is_none());
    assert!(app.quit);
}

#[test]
fn a_live_eq_slot_pick_is_applied_to_the_daemon() {
    let daemon = FakeDaemon::with("\n[eq.presets.a]\n\n[eq.presets.b]\n");
    let mut app = App::open_live(daemon.clone(), "default").unwrap();
    app.set_auto_apply_delay(Duration::ZERO);
    focus(&mut app, "eq.primary");
    enter(&mut app);
    assert_eq!(popup_list(&app).1, 0);
    key(&mut app, KeyCode::Down);
    enter(&mut app);
    assert!(app.popup.is_none());
    assert!(
        running_toml(&daemon).contains("primary = \"a\""),
        "{}",
        running_toml(&daemon)
    );
}

// ---- impulse-response import -----------------------------------------------------------

const IR_LABEL: &str = "Import impulse response…";

/// A mono 32-bit float WAV of `len` samples at `rate`.
fn ir_wav(rate: u32, len: usize) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut out = std::io::Cursor::new(Vec::new());
    let mut w = hound::WavWriter::new(&mut out, spec).unwrap();
    for _ in 0..len {
        w.write_sample(0.1f32).unwrap();
    }
    w.finalize().unwrap();
    out.into_inner()
}

/// An app on a config file that exists in `dir` (imported files go next to it), on the form.
fn conv_app(dir: &Path) -> App {
    let text = "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n";
    let path = write_file(dir, "config.toml", text.as_bytes());
    let mut app = App::new(&path, Some(text)).unwrap();
    into_form(&mut app);
    key(&mut app, KeyCode::Esc);
    app
}

/// Opens `convolution.preset`'s picker, chooses the import item and types `path`.
fn open_ir_import(app: &mut App, path: &str) {
    focus(app, "convolution.preset");
    enter(app);
    down(app, 10);
    assert_eq!(slot_labels(app).last(), Some(&IR_LABEL));
    enter(app);
    press(app, path);
}

#[test]
fn the_convolution_preset_picker_ends_with_the_import_item_and_the_presets_have_no_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = conv_app(dir.path());
    let rows = app.rows();
    assert!(rows.contains(&Row::Field("convolution.preset".into())));
    assert!(!rows.contains(&Row::Field("convolution.presets".into())));
    focus(&mut app, "convolution.preset");
    enter(&mut app);
    assert_eq!(slot_labels(&app), ["off", IR_LABEL]);
}

#[test]
fn an_impulse_response_import_writes_the_file_and_selects_the_preset() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = conv_app(dir.path());
    let src = write_file(dir.path(), "My Room.wav", &ir_wav(48_000, 64));
    open_ir_import(&mut app, src.to_str().unwrap());
    let (title, _, _, error) = input_popup(&app);
    assert_eq!(title, "Import impulse response");
    assert_eq!(error, None);
    enter(&mut app);
    let (title, hint, buf, _) = input_popup(&app);
    assert_eq!(
        (title, hint, buf),
        ("Preset name", "My Room.wav", "my-room")
    );
    assert!(!dir.path().join("ir").exists(), "nothing before the name");
    enter(&mut app);
    assert!(app.popup.is_none(), "{:?}", app.popup);
    assert!(app.dirty());
    assert_eq!(slot_value(&app, "convolution.preset"), Some("my-room"));
    let preset = app.set_value("convolution.presets").unwrap()["my-room"].clone();
    let file = preset["file"].as_str().unwrap();
    assert!(
        file.starts_with("ir/my-room-") && file.ends_with(".wav"),
        "{file}"
    );
    assert_eq!(preset["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(preset["description"], "My Room.wav");
    assert!(dir.path().join(file).exists());

    // The name is taken now: asks before replacing, and the same bytes need no new file.
    open_ir_import(&mut app, src.to_str().unwrap());
    enter(&mut app);
    enter(&mut app);
    assert!(matches!(app.popup, Some(Popup::ConfirmReplaceIr { .. })));
    key(&mut app, KeyCode::Up);
    enter(&mut app);
    assert!(app.popup.is_none(), "{:?}", app.popup);
}

#[test]
fn an_impulse_response_longer_than_the_cap_is_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = conv_app(dir.path());
    // 2.1 s at 48 kHz: over `max_ir_len` (2 s).
    let src = write_file(dir.path(), "long.wav", &ir_wav(48_000, 100_800));
    open_ir_import(&mut app, src.to_str().unwrap());
    enter(&mut app);
    enter(&mut app);
    let (title, _, _, error) = input_popup(&app);
    assert_eq!(title, "Preset name");
    assert!(error.is_some(), "{:?}", app.popup);
    assert!(!dir.path().join("ir").exists(), "nothing may be written");
    assert!(!app.dirty());
    assert_eq!(slot_value(&app, "convolution.preset"), None);
}

#[test]
fn an_impulse_response_path_that_cannot_be_read_stays_on_the_path_popup() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = conv_app(dir.path());
    open_ir_import(&mut app, dir.path().join("missing.wav").to_str().unwrap());
    enter(&mut app);
    let (title, _, _, error) = input_popup(&app);
    assert_eq!(title, "Import impulse response");
    assert!(error.is_some());
    assert!(!dir.path().join("ir").exists());
}
