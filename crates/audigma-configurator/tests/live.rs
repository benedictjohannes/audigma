//! Live editing: the editor's revision and conflict handling against a fake daemon, and the web
//! API of a session attached to it.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use audigma_configurator::assist::benchmark::BenchmarkHandle;
use audigma_configurator::draft::Draft;
use audigma_configurator::live::{ApplyFailure, AutoOutcome, LiveEditor, Resolution, Side};
use audigma_configurator::web::{Backend, EndReason, ServeOptions, Server, Session};
use audigma_io::{AlsaProbeReport, PipeWireProbeReport};
use audigma_settings::{ApplyTier, Settings};
use serde_json::{Value, json};

mod common;

use common::FakeDaemon;

fn set(draft: &mut Draft, path: &str, value: Value) {
    draft.set(path, &value).unwrap();
}

/// A conflict where I changed the preamp (to -3) and the rate, and someone else changed the
/// preamp (to -1) and the log level.
fn conflicted() -> (Arc<FakeDaemon>, LiveEditor, Draft) {
    let daemon = FakeDaemon::new();
    let (editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    set(&mut draft, "gain.preamp_db", json!(-3.0));
    set(&mut draft, "target.pcm_rate_hz", json!(96000));
    daemon.others_apply("\n[gain]\npreamp_db = -1.0\n\n[logging]\nlevel = \"debug\"\n");
    (daemon, editor, draft)
}

fn conflict_of(editor: &LiveEditor, draft: &Draft) -> audigma_configurator::live::Conflict {
    match editor.dry_run(draft) {
        Err(ApplyFailure::Conflict(c)) => *c,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

fn preamp(settings: &Settings) -> f64 {
    settings.gain.as_ref().map_or(0.0, |g| g.preamp_db)
}

#[test]
fn a_loaded_document_is_the_running_one_and_applies_move_the_base() {
    let daemon = FakeDaemon::new();
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    assert_eq!(editor.info().revision, 1);

    set(&mut draft, "gain.preamp_db", json!(-2.0));
    let preview = editor.dry_run(&draft).unwrap();
    assert!(preview.dry_run);
    assert_eq!(daemon.running().1, 1, "a dry run changes nothing");
    assert_eq!(preview.changes[0].key, "gain.preamp_db");
    assert_eq!(preview.applied, Some(ApplyTier::Live));

    let done = editor.apply(&draft, false).unwrap();
    assert_eq!(done.report.revision, 2);
    assert_eq!(editor.info().revision, 2);
    assert_eq!(preamp(&daemon.running().0), -2.0);

    // The next apply is based on the revision the first one produced.
    set(&mut draft, "gain.preamp_db", json!(-2.5));
    editor.apply(&draft, false).unwrap();
    assert_eq!(daemon.running().1, 3);
}

#[test]
fn a_stale_apply_lists_who_changed_which_key() {
    let (_daemon, editor, draft) = conflicted();
    let c = conflict_of(&editor, &draft);
    assert_eq!(c.revision, 2);
    let side = |key: &str| c.rows.iter().find(|r| r.key == key).unwrap().changed_by;
    assert_eq!(side("gain.preamp_db"), Side::Both);
    assert_eq!(side("target.pcm_rate_hz"), Side::Mine);
    assert_eq!(side("logging.level"), Side::Theirs);
    assert_eq!(c.rows.len(), 3);

    let row = c.rows.iter().find(|r| r.key == "gain.preamp_db").unwrap();
    assert_eq!(row.mine, Some(toml::Value::Float(-3.0)));
    assert_eq!(row.theirs, Some(toml::Value::Float(-1.0)));
    assert_eq!(row.tier, ApplyTier::Live);

    // Each way out is previewed at the daemon's current revision.
    let merge = c.merge_preview.as_ref().unwrap();
    assert!(
        merge
            .changes
            .iter()
            .any(|ch| ch.key == "target.pcm_rate_hz")
    );
    assert!(!merge.changes.iter().any(|ch| ch.key == "logging.level"));
    let overwrite = c.overwrite_preview.as_ref().unwrap();
    assert!(overwrite.changes.iter().any(|ch| ch.key == "logging.level"));
}

#[test]
fn merge_keeps_their_keys_and_mine_wins_a_shared_one() {
    let (daemon, mut editor, mut draft) = conflicted();
    let c = conflict_of(&editor, &draft);
    let done = editor
        .resolve(&mut draft, &c, Resolution::Merge, false)
        .unwrap()
        .unwrap();
    assert_eq!(done.report.revision, 3);

    let (running, _) = daemon.running();
    assert_eq!(preamp(&running), -3.0, "mine wins the shared key");
    assert_eq!(
        running.logging.as_ref().and_then(|l| l.level.as_deref()),
        Some("debug"),
        "their key is kept"
    );
    assert_eq!(
        running
            .target
            .as_ref()
            .unwrap()
            .pcm_rate_hz
            .map(|r| r.get()),
        Some(96000)
    );
    assert_eq!(draft.settings(), &running, "the draft became what runs");
    // And the editor is current again.
    editor.apply(&draft, false).unwrap();
}

#[test]
fn overwrite_reverts_what_the_others_changed() {
    let (daemon, mut editor, mut draft) = conflicted();
    let c = conflict_of(&editor, &draft);
    editor
        .resolve(&mut draft, &c, Resolution::Overwrite, false)
        .unwrap();
    let (running, _) = daemon.running();
    assert_eq!(preamp(&running), -3.0);
    assert!(running.logging.as_ref().is_none_or(|l| l.level.is_none()));
}

#[test]
fn discard_reloads_their_document_and_applies_nothing() {
    let (daemon, mut editor, mut draft) = conflicted();
    let c = conflict_of(&editor, &draft);
    let out = editor
        .resolve(&mut draft, &c, Resolution::Discard, false)
        .unwrap();
    assert!(out.is_none());
    assert_eq!(draft.settings(), &daemon.running().0);
    assert_eq!(daemon.running().1, 2, "nothing was applied");
    // Based on their revision now: the next apply goes through.
    set(&mut draft, "gain.preamp_db", json!(-4.0));
    editor.apply(&draft, false).unwrap();
}

#[test]
fn a_key_i_removed_is_removed_in_the_merge_too() {
    let daemon = FakeDaemon::new();
    daemon.others_apply("\n[gain]\npreamp_db = -1.0\n");
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    draft.unset("gain.preamp_db").unwrap();
    daemon.others_apply("\n[logging]\nlevel = \"debug\"\n");
    // The daemon's document lost the preamp meanwhile; I removed it as well: no conflict on it,
    // but the merge still must not bring it back.
    let c = conflict_of(&editor, &draft);
    editor
        .resolve(&mut draft, &c, Resolution::Merge, false)
        .unwrap();
    let (running, _) = daemon.running();
    assert_eq!(preamp(&running), 0.0, "the removed key stays removed");
    assert_eq!(
        running.logging.as_ref().and_then(|l| l.level.as_deref()),
        Some("debug")
    );
}

const PRESETS: &str = r#"
[eq]
primary = "hd650"

[eq.presets.hd650]
description = "HD 650"

[[eq.presets.hd650.filters]]
type = "peaking"
freq_hz = 1000.0
gain_db = -3.0

[eq.presets.spare]
"#;

/// Presets go through the merge as whole entries: my edit of one preset and their edit of
/// another both survive, and a slot keeps the form it was written in.
#[test]
fn merge_round_trips_presets_entry_by_entry() {
    let daemon = FakeDaemon::new();
    daemon.others_apply(PRESETS);
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    set(
        &mut draft,
        "eq.presets.hd650",
        json!({
            "description": "HD 650, softer",
            "filters": [{ "type": "peaking", "freq_hz": 1000.0, "gain_db": -2.0 }],
        }),
    );
    set(&mut draft, "eq.primary", json!("off"));
    daemon.others_apply(&PRESETS.replace(
        "[eq.presets.spare]",
        "[eq.presets.spare]\ndescription = \"theirs\"",
    ));
    let c = conflict_of(&editor, &draft);
    let keys: Vec<(&str, Side)> = c
        .rows
        .iter()
        .map(|r| (r.key.as_str(), r.changed_by))
        .collect();
    assert_eq!(
        keys,
        [
            ("eq.primary", Side::Mine),
            ("eq.presets.hd650", Side::Mine),
            ("eq.presets.spare", Side::Theirs),
        ]
    );
    editor
        .resolve(&mut draft, &c, Resolution::Merge, false)
        .unwrap();
    let (running, _) = daemon.running();
    let eq = running.eq.as_ref().unwrap();
    assert_eq!(
        eq.primary.as_deref(),
        Some("off"),
        "the slot keeps its form"
    );
    assert_eq!(
        eq.presets["hd650"].description.as_deref(),
        Some("HD 650, softer")
    );
    assert_eq!(eq.presets["hd650"].filters[0].gain_db, Some(-2.0));
    assert_eq!(eq.presets["spare"].description.as_deref(), Some("theirs"));
    assert_eq!(draft.settings(), &running);
}

#[test]
fn a_failed_save_leaves_the_apply_in_place() {
    let daemon = FakeDaemon::new();
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    daemon.save_fails.store(true, Ordering::SeqCst);
    match editor.apply(&draft, true) {
        Err(ApplyFailure::NotSaved(e)) => assert!(e.to_string().contains("disk full")),
        other => panic!("expected NotSaved, got {other:?}"),
    }
    assert_eq!(preamp(&daemon.running().0), -2.0);
    // The editor knows it applied: saving again needs no new apply.
    daemon.save_fails.store(false, Ordering::SeqCst);
    let again = editor.apply(&draft, true).unwrap();
    assert!(again.saved.is_some());
    assert_eq!(*daemon.saves.lock().unwrap(), vec![2]);
}

// ---- the web API ------------------------------------------------------------------------

struct NoProbes;

impl Backend for NoProbes {
    fn probe_alsa(&self) -> Result<AlsaProbeReport, String> {
        Ok(AlsaProbeReport { cards: vec![] })
    }
    fn probe_pipewire(&self) -> Result<PipeWireProbeReport, String> {
        Ok(PipeWireProbeReport { sinks: vec![] })
    }
    fn start_benchmark(&self, _settings: Settings) -> BenchmarkHandle {
        panic!("no benchmark may start in a live session");
    }
}

struct Reply {
    status: u16,
    body: Value,
}

fn call(addr: SocketAddr, token: &str, method: &str, path: &str, body: Value) -> Reply {
    let body = body.to_string();
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    Reply {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        body: serde_json::from_str(body).unwrap_or(Value::Null),
    }
}

struct Page {
    server: Server,
    daemon: Arc<FakeDaemon>,
}

impl Page {
    fn open() -> Self {
        let opts = ServeOptions {
            auto_apply_delay: Duration::ZERO,
            ..ServeOptions::default()
        };
        Self::with(&opts)
    }

    /// A page whose auto-apply applies 500 ms after the first edit it carries.
    fn debounced() -> Self {
        let opts = ServeOptions {
            auto_apply_delay: Duration::from_millis(500),
            ..ServeOptions::default()
        };
        Self::with(&opts)
    }

    fn with(opts: &ServeOptions) -> Self {
        let daemon = FakeDaemon::new();
        let session = Session::open_live(daemon.clone(), "default").unwrap();
        let server = Server::start(session, Arc::new(NoProbes), opts).unwrap();
        Self { server, daemon }
    }

    fn call(&self, method: &str, path: &str, body: Value) -> Reply {
        call(self.server.addr, &self.server.token, method, path, body)
    }
}

#[test]
fn the_page_previews_applies_and_resolves_a_conflict() {
    let page = Page::open();
    page.call("PUT", "/api/live/auto", json!({"enabled": false}));
    let draft = page.call("GET", "/api/draft", json!({}));
    assert_eq!(draft.body["live"]["revision"], 1);
    assert_eq!(draft.body["live"]["conflict"], Value::Null);
    assert_eq!(draft.body["is_new"], false);

    let edit = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -3.0, "target.pcm_rate_hz": 96000}}),
    );
    assert_eq!(edit.status, 200, "{:?}", edit.body);

    let preview = page.call("POST", "/api/live/preview", json!({}));
    assert_eq!(preview.status, 200, "{:?}", preview.body);
    assert_eq!(preview.body["dry_run"], true);
    assert_eq!(preview.body["changes"].as_array().unwrap().len(), 2);
    assert_eq!(page.daemon.running().1, 1);

    // Someone else changes the daemon: the apply is refused and the conflict is on the draft.
    page.daemon
        .others_apply("\n[gain]\npreamp_db = -1.0\n\n[logging]\nlevel = \"debug\"\n");
    let refused = page.call("POST", "/api/apply", json!({}));
    assert_eq!(refused.status, 409, "{:?}", refused.body);
    let draft = page.call("GET", "/api/draft", json!({}));
    let conflict = &draft.body["live"]["conflict"];
    assert_eq!(conflict["revision"], 2);
    let rows = conflict["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let shared = rows.iter().find(|r| r["key"] == "gain.preamp_db").unwrap();
    assert_eq!(shared["changed_by"], "both");
    assert_eq!(shared["mine"], -3.0);
    assert_eq!(shared["theirs"], -1.0);
    assert!(conflict["merge"]["report"].is_object());

    // Editing the draft drops the stale conflict.
    page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -3.5}}),
    );
    let draft = page.call("GET", "/api/draft", json!({}));
    assert_eq!(draft.body["live"]["conflict"], Value::Null);
    assert_eq!(
        page.call("POST", "/api/live/resolve", json!({"action": "merge"}))
            .status,
        409,
        "nothing to resolve"
    );

    // Apply again: a new conflict; merge it.
    assert_eq!(page.call("POST", "/api/apply", json!({})).status, 409);
    let merged = page.call("POST", "/api/live/resolve", json!({"action": "merge"}));
    assert_eq!(merged.status, 200, "{:?}", merged.body);
    assert_eq!(merged.body["report"]["revision"], 3);
    assert_eq!(merged.body["saved"], Value::Null);
    assert_eq!(merged.body["draft"]["live"]["revision"], 3);
    assert_eq!(preamp(&page.daemon.running().0), -3.5);
}

#[test]
fn apply_and_save_ends_the_server_and_benchmarks_are_off() {
    let page = Page::open();
    assert_eq!(
        page.call("POST", "/api/benchmark", json!({})).status,
        409,
        "a benchmark would compete with the real-time threads"
    );
    assert_eq!(
        page.call("POST", "/api/guided/start", json!({})).status,
        409
    );
    assert_eq!(
        page.call("POST", "/api/save", json!({})).status,
        422,
        "saving a file is replaced by Apply & Save"
    );
    let invalid = {
        // A value the settings reject never reaches the daemon as a draft.
        page.call(
            "PUT",
            "/api/draft",
            json!({"set": {"gain.preamp_db": "loud"}}),
        )
    };
    assert_eq!(invalid.status, 422);

    page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -2.0}}),
    );
    let done = page.call("POST", "/api/apply-save", json!({}));
    assert_eq!(done.status, 200, "{:?}", done.body);
    assert_eq!(done.body["saved"]["path"], "/etc/audigma/config.toml");
    assert_eq!(*page.daemon.saves.lock().unwrap(), vec![2]);

    let reason = page.server.wait();
    assert!(matches!(
        reason,
        audigma_configurator::web::EndReason::AppliedAndSaved(_)
    ));
}

#[test]
fn auto_apply_runs_edits_as_they_are_made_and_holds_session_changes() {
    let page = Page::open();
    let draft = page.call("GET", "/api/draft", json!({}));
    assert_eq!(draft.body["live"]["auto"]["enabled"], true);

    let edit = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -3.0, "output.buffer_ms": 40}}),
    );
    assert_eq!(edit.status, 200, "{:?}", edit.body);
    let live = &edit.body["live"];
    assert_eq!(preamp(&page.daemon.running().0), -3.0);
    assert_eq!(live["revision"], 2);
    assert_eq!(live["auto"]["last"]["state"], "applied");
    assert_eq!(live["held"].as_array().unwrap().len(), 1);
    assert_eq!(live["held"][0]["key"], "output.buffer_ms");
    assert_eq!(live["unapplied"], true);
    assert_eq!(live["instance"], "default");

    // Turning auto-apply off stops the sending; the explicit flow applies what is held.
    let off = page.call("PUT", "/api/live/auto", json!({"enabled": false}));
    assert_eq!(off.body["live"]["auto"]["enabled"], false);
    assert_eq!(off.body["live"]["held"], json!([]));
    page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -4.0}}),
    );
    assert_eq!(preamp(&page.daemon.running().0), -3.0);

    // Turning it on applies what is pending, the held key still excluded.
    let on = page.call("PUT", "/api/live/auto", json!({"enabled": true}));
    assert_eq!(preamp(&page.daemon.running().0), -4.0);
    assert_eq!(on.body["live"]["held"].as_array().unwrap().len(), 1);

    let applied = page.call("POST", "/api/apply", json!({}));
    assert_eq!(applied.status, 200, "{:?}", applied.body);
    assert_eq!(applied.body["draft"]["live"]["held"], json!([]));
    assert_eq!(applied.body["draft"]["live"]["unapplied"], false);
}

#[test]
fn the_page_lists_what_the_file_lacks_and_asks_the_daemon_when_it_is_fetched() {
    let page = Page::open();
    let live = &page.call("GET", "/api/draft", json!({})).body["live"];
    assert_eq!(live["unsaved"], false);
    assert_eq!(live["unsaved_keys"], json!([]));
    assert_eq!(live["file_issue"], Value::Null);

    let edit = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -3.0}}),
    );
    let live = &edit.body["live"];
    assert_eq!(live["unsaved"], true);
    assert_eq!(live["unsaved_keys"][0]["key"], "gain.preamp_db");
    assert_eq!(live["unsaved_keys"][0]["old"], 0.0);
    assert_eq!(live["unsaved_keys"][0]["new"], -3.0);

    // A save from another client does not change the revision; fetching the draft (the page
    // does on focus) shows it.
    page.daemon.saved_elsewhere();
    let live = &page.call("GET", "/api/draft", json!({})).body["live"];
    assert_eq!(live["unsaved"], false);
    assert_eq!(live["unsaved_keys"], json!([]));

    *page.daemon.file_override.lock().unwrap() =
        Some(audigma_configurator::live::FileComparison::Missing);
    let live = &page.call("GET", "/api/draft", json!({})).body["live"];
    assert_eq!(live["unsaved"], true);
    assert_eq!(live["file_issue"], "No config file yet: saving creates it.");
}

#[test]
fn a_refused_auto_apply_changes_nothing_and_is_retried_on_the_next_edit() {
    let page = Page::open();
    // A dsd target without its rate is a draft state the daemon refuses.
    let edit = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"target.format": "dsd", "gain.preamp_db": -3.0}}),
    );
    assert_eq!(edit.status, 200, "{:?}", edit.body);
    assert_eq!(edit.body["live"]["auto"]["last"]["state"], "skipped");
    assert_eq!(edit.body["live"]["unapplied"], true);
    assert_eq!(page.daemon.running().1, 1, "the daemon is untouched");

    let fixed = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"target.format": "pcm"}}),
    );
    assert_eq!(fixed.body["live"]["auto"]["last"]["state"], "applied");
    assert_eq!(preamp(&page.daemon.running().0), -3.0);
    assert_eq!(fixed.body["live"]["unapplied"], false);
}

#[test]
fn a_change_by_someone_else_meets_held_edits_as_a_conflict_the_page_can_resolve() {
    let page = Page::open();
    // A `session`-tier edit is held for an explicit Apply, so the draft stays different.
    let edit = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"output.buffer_ms": 40}}),
    );
    assert_eq!(edit.status, 200, "{:?}", edit.body);
    assert_eq!(edit.body["live"]["unapplied"], true);

    page.daemon
        .others_apply("\n[gain]\npreamp_db = -1.0\n\n[logging]\nlevel = \"debug\"\n");
    // The page's server follows the daemon, so the conflict is there before anything is applied.
    let due = Instant::now() + Duration::from_secs(5);
    let conflict = loop {
        let draft = page.call("GET", "/api/draft", json!({}));
        if !draft.body["live"]["conflict"].is_null() {
            break draft.body["live"]["conflict"].clone();
        }
        assert!(Instant::now() < due, "no conflict was raised");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(conflict["revision"], 2);
    assert_eq!(preamp(&page.daemon.running().0), -1.0, "nothing was merged");

    let merged = page.call("POST", "/api/live/resolve", json!({"action": "merge"}));
    assert_eq!(merged.status, 200, "{:?}", merged.body);
    // Resolving applies the whole draft, held keys included, on top of what the others did.
    let running = page.daemon.running().0;
    assert_eq!(preamp(&running), -1.0);
    assert_eq!(running.output.as_ref().and_then(|o| o.buffer_ms), Some(40));
}

#[test]
fn a_page_without_edits_shows_a_change_by_someone_else_and_applies_cleanly_after() {
    let page = Page::open();
    page.daemon.others_apply("\n[gain]\npreamp_db = -1.0\n");
    let due = Instant::now() + Duration::from_secs(5);
    while page.call("GET", "/api/draft", json!({})).body["live"]["revision"] != 2 {
        assert!(Instant::now() < due, "the page never saw revision 2");
        std::thread::sleep(Duration::from_millis(20));
    }
    let edit = page.call(
        "PUT",
        "/api/draft",
        json!({"set": {"gain.preamp_db": -3.0}}),
    );
    assert_eq!(
        edit.body["live"]["auto"]["last"]["state"], "applied",
        "{:?}",
        edit.body
    );
    assert!(edit.body["live"]["conflict"].is_null());
    assert_eq!(preamp(&page.daemon.running().0), -3.0);
}

/// A live server on a fake daemon whose `get` fails `unreachable` times, checked every 30 ms.
fn watched(unreachable: u32) -> (Arc<FakeDaemon>, Server) {
    let daemon = FakeDaemon::new();
    let session = Session::open_live(daemon.clone(), "default").unwrap();
    daemon.unreachable_gets.store(unreachable, Ordering::SeqCst);
    let opts = ServeOptions {
        idle_timeout: None,
        liveness: Duration::from_millis(30),
        auto_apply_delay: Duration::ZERO,
        ..ServeOptions::default()
    };
    (
        daemon,
        Server::start(session, Arc::new(NoProbes), &opts).unwrap(),
    )
}

#[test]
fn a_live_page_ends_when_its_daemon_stops_answering() {
    let (_daemon, server) = watched(u32::MAX);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(server.wait()).unwrap());
    let reason = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the server ends by itself");
    assert!(matches!(reason, EndReason::DaemonGone), "{reason:?}");
}

#[test]
fn a_daemon_that_answers_again_keeps_the_page_open() {
    // Two misses are fewer than the server tolerates, and an idle live page never times out.
    let (daemon, server) = watched(2);
    while daemon.unreachable_gets.load(Ordering::SeqCst) > 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(250));
    let draft = call(server.addr, &server.token, "GET", "/api/draft", json!({}));
    assert_eq!(draft.status, 200, "{:?}", draft.body);
    server.stop();
    assert!(matches!(server.wait(), EndReason::Quit));
}

// ---- debounced auto-apply ----------------------------------------------------------------

const WAIT: Duration = Duration::from_millis(200);

fn debounced_editor() -> (Arc<FakeDaemon>, LiveEditor, Draft) {
    let daemon = FakeDaemon::new();
    let (mut editor, draft) = LiveEditor::connect(daemon.clone()).unwrap();
    editor.set_auto_delay(WAIT);
    (daemon, editor, draft)
}

fn ms(t0: Instant, n: u64) -> Instant {
    t0 + Duration::from_millis(n)
}

#[test]
fn an_auto_edit_waits_for_its_deadline_and_applies_once() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    let t0 = Instant::now();
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    assert!(editor.auto_edited(&draft, t0).is_none());
    assert!(editor.auto_pending());
    assert_eq!(editor.auto_deadline(), Some(ms(t0, 200)));
    assert_eq!(daemon.running().1, 1);

    assert!(editor.auto_due(&draft, ms(t0, 199)).is_none());
    assert_eq!(daemon.running().1, 1);
    let outcome = editor.auto_due(&draft, ms(t0, 200));
    assert!(
        matches!(outcome, Some(AutoOutcome::Applied(_))),
        "{outcome:?}"
    );
    assert_eq!(daemon.running().1, 2);
    assert!(!editor.auto_pending());
    assert!(editor.auto_due(&draft, ms(t0, 400)).is_none());
    assert_eq!(daemon.running().1, 2);
}

#[test]
fn a_burst_of_auto_edits_is_one_apply_at_the_first_deadline_of_the_last_value() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    let t0 = Instant::now();
    for (i, v) in [-1.0, -2.0, -3.0, -4.0, -5.0].into_iter().enumerate() {
        set(&mut draft, "gain.preamp_db", json!(v));
        assert!(editor.auto_edited(&draft, ms(t0, 40 * i as u64)).is_none());
        assert_eq!(editor.auto_deadline(), Some(ms(t0, 200)), "edit {i}");
    }
    assert!(editor.auto_due(&draft, ms(t0, 199)).is_none(), "due at 200");
    assert_eq!(daemon.running().1, 1);
    let outcome = editor.auto_due(&draft, ms(t0, 200));
    assert!(
        matches!(outcome, Some(AutoOutcome::Applied(_))),
        "{outcome:?}"
    );
    assert_eq!(daemon.running().1, 2);
    assert_eq!(preamp(&daemon.running().0), -5.0);
    assert!(!editor.auto_pending());
}

#[test]
fn a_continuous_stream_of_auto_edits_applies_about_every_delay() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    let t0 = Instant::now();
    let mut applied = Vec::new();
    for i in 0..=12u64 {
        let t = 50 * i;
        let value = -1.0 - i as f64;
        set(&mut draft, "gain.preamp_db", json!(value));
        // The loop checks the deadline before the edit of the same instant is accepted.
        if let Some(outcome) = editor.auto_due(&draft, ms(t0, t)) {
            assert!(matches!(outcome, AutoOutcome::Applied(_)), "{outcome:?}");
            applied.push((t, preamp(&daemon.running().0)));
        }
        assert!(editor.auto_edited(&draft, ms(t0, t)).is_none());
    }
    // First edit at 0 is due at 200 and carries the value drawn at 200 (-5); the edit at 200
    // starts the next deadline (400), then 600.
    assert_eq!(applied, [(200, -5.0), (400, -9.0), (600, -13.0)]);
    assert_eq!(daemon.running().1, 4);
}

#[test]
fn the_edit_after_an_apply_starts_a_fresh_deadline() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    let t0 = Instant::now();
    set(&mut draft, "gain.preamp_db", json!(-1.0));
    assert!(editor.auto_edited(&draft, t0).is_none());
    assert!(editor.auto_due(&draft, ms(t0, 200)).is_some());
    assert!(!editor.auto_pending());
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    assert!(editor.auto_edited(&draft, ms(t0, 700)).is_none());
    assert_eq!(editor.auto_deadline(), Some(ms(t0, 900)));
    assert!(editor.auto_due(&draft, ms(t0, 899)).is_none());
    assert!(editor.auto_due(&draft, ms(t0, 900)).is_some());
    assert_eq!(preamp(&daemon.running().0), -2.0);
    assert_eq!(daemon.running().1, 3);
}

#[test]
fn an_explicit_apply_cancels_the_waiting_auto_apply() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    let t0 = Instant::now();
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    assert!(editor.auto_edited(&draft, t0).is_none());
    editor.apply(&draft, false).unwrap();
    assert_eq!(daemon.running().1, 2);
    assert!(!editor.auto_pending());
    assert!(editor.auto_due(&draft, ms(t0, 1000)).is_none());
    assert_eq!(daemon.running().1, 2);
}

#[test]
fn a_flush_applies_the_waiting_edit_at_once() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    assert!(editor.auto_flush(&draft).is_none(), "nothing waits");
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    assert!(editor.auto_edited(&draft, Instant::now()).is_none());
    let outcome = editor.auto_flush(&draft);
    assert!(
        matches!(outcome, Some(AutoOutcome::Applied(_))),
        "{outcome:?}"
    );
    assert_eq!(daemon.running().1, 2);
    assert!(!editor.auto_pending());
    assert!(editor.auto_flush(&draft).is_none());
}

#[test]
fn a_zero_delay_applies_an_auto_edit_at_once() {
    let (daemon, mut editor, mut draft) = debounced_editor();
    editor.set_auto_delay(Duration::ZERO);
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    let outcome = editor.auto_edited(&draft, Instant::now());
    assert!(
        matches!(outcome, Some(AutoOutcome::Applied(_))),
        "{outcome:?}"
    );
    assert_eq!(daemon.running().1, 2);
    assert!(!editor.auto_pending());
}

/// Polls `GET /api/draft` every 20 ms (up to 2 s) until the auto-apply is no longer pending.
fn settled(page: &Page) -> Value {
    for _ in 0..150 {
        let draft = page.call("GET", "/api/draft", json!({}));
        if draft.body["live"]["auto"]["pending"] == false {
            return draft.body;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the auto-apply never ran");
}

fn put_preamp(page: &Page, db: f64) -> Reply {
    let r = page.call("PUT", "/api/draft", json!({"set": {"gain.preamp_db": db}}));
    assert_eq!(r.status, 200, "{:?}", r.body);
    r
}

#[test]
fn the_page_applies_a_burst_of_edits_once_with_the_latest_value() {
    let page = Page::debounced();
    for db in [-1.0, -2.0, -3.0, -4.0, -5.0] {
        let r = put_preamp(&page, db);
        assert_eq!(r.body["live"]["auto"]["pending"], true);
        assert_eq!(page.daemon.running().1, 1);
    }
    let draft = settled(&page);
    assert_eq!(draft["live"]["auto"]["last"]["state"], "applied");
    assert_eq!(page.daemon.running().1, 2);
    assert_eq!(preamp(&page.daemon.running().0), -5.0);
}

#[test]
fn turning_auto_apply_off_applies_the_waiting_edit_first() {
    let page = Page::debounced();
    put_preamp(&page, -2.0);
    assert_eq!(page.daemon.running().1, 1);
    let off = page.call("PUT", "/api/live/auto", json!({"enabled": false}));
    assert_eq!(off.status, 200, "{:?}", off.body);
    assert_eq!(off.body["live"]["auto"]["enabled"], false);
    assert_eq!(off.body["live"]["auto"]["pending"], false);
    assert_eq!(preamp(&page.daemon.running().0), -2.0);
}

#[test]
fn quitting_applies_the_waiting_edit_first() {
    let page = Page::debounced();
    put_preamp(&page, -2.0);
    assert_eq!(page.daemon.running().1, 1);
    let quit = page.call("POST", "/api/quit", json!({}));
    assert_eq!(quit.status, 202);
    assert_eq!(preamp(&page.daemon.running().0), -2.0);
}

#[test]
fn an_explicit_apply_cancels_the_waiting_page_apply() {
    let page = Page::debounced();
    put_preamp(&page, -2.0);
    let applied = page.call("POST", "/api/apply", json!({}));
    assert_eq!(applied.status, 200, "{:?}", applied.body);
    assert_eq!(page.daemon.running().1, 2);
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(page.daemon.running().1, 2, "no second apply");
}

// ---- changes made by someone else ---------------------------------------------------------

use audigma_configurator::live::{DaemonChange, LiveLink};

#[test]
fn a_daemon_change_replaces_a_draft_without_edits_and_the_next_apply_is_clean() {
    let daemon = FakeDaemon::new();
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    daemon.others_apply("\n[gain]\npreamp_db = -1.0\n");

    let change = editor.daemon_changed(&mut draft, daemon.get().unwrap());
    let DaemonChange::Reloaded { changes } = change else {
        panic!("expected a reload, got {change:?}");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].key, "gain.preamp_db");
    assert_eq!(preamp(draft.settings()), -1.0);
    assert_eq!(editor.info().revision, 2);

    // Based on the new revision, so an edit applies instead of conflicting.
    set(&mut draft, "gain.preamp_db", json!(-4.0));
    editor.apply(&draft, false).unwrap();
    assert_eq!(preamp(&daemon.running().0), -4.0);
}

#[test]
fn a_daemon_change_against_my_edits_is_the_conflict_an_apply_would_find() {
    let (daemon, mut editor, mut draft) = conflicted();
    let change = editor.daemon_changed(&mut draft, daemon.get().unwrap());
    let DaemonChange::Conflict(c) = change else {
        panic!("expected a conflict, got {change:?}");
    };
    assert_eq!(c.revision, 2);
    assert_eq!(c.rows.len(), 3);
    // My edits are untouched and the editor still works from its old base.
    assert_eq!(preamp(draft.settings()), -3.0);
    assert_eq!(editor.info().revision, 1);
}

#[test]
fn an_edit_that_equals_the_daemons_new_value_is_not_a_conflict() {
    let daemon = FakeDaemon::new();
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    set(&mut draft, "gain.preamp_db", json!(-1.0));
    daemon.others_apply("\n[gain]\npreamp_db = -1.0\n");
    let change = editor.daemon_changed(&mut draft, daemon.get().unwrap());
    assert!(
        matches!(change, DaemonChange::Reloaded { .. }),
        "{change:?}"
    );
    assert_eq!(editor.info().revision, 2);
    assert!(!editor.unapplied(&draft));
}

#[test]
fn the_document_of_my_own_apply_is_not_a_change() {
    let daemon = FakeDaemon::new();
    let (mut editor, mut draft) = LiveEditor::connect(daemon.clone()).unwrap();
    set(&mut draft, "gain.preamp_db", json!(-2.0));
    editor.apply(&draft, false).unwrap();
    let change = editor.daemon_changed(&mut draft, daemon.get().unwrap());
    assert!(matches!(change, DaemonChange::Unchanged), "{change:?}");
    assert_eq!(preamp(draft.settings()), -2.0);
}

#[test]
fn a_live_page_follows_the_daemon_without_being_asked() {
    let (daemon, server) = watched(0);
    daemon.others_apply("\n[gain]\npreamp_db = -1.0\n");
    let due = Instant::now() + Duration::from_secs(5);
    loop {
        let draft = call(server.addr, &server.token, "GET", "/api/draft", json!({}));
        if draft.body["live"]["revision"] == 2 {
            break;
        }
        assert!(Instant::now() < due, "the page never saw revision 2");
        std::thread::sleep(Duration::from_millis(20));
    }
    server.stop();
    server.wait();
}
