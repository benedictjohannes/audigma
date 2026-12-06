//! Web backend: the JSON API over a real socket, with fake probes and a tiny benchmark.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use audigma_configurator::assist::benchmark::{
    self, BenchmarkEvent, BenchmarkHandle, BenchmarkParams, BenchmarkRequest,
};
use audigma_configurator::web::{Backend, EndReason, ServeOptions, Server, Session, is_exposed};
use audigma_dsp::GraphicLayout;
use audigma_io::{AlsaProbeReport, PipeWireProbeReport, PipeWireSinkInfo};
use audigma_settings::Settings;
use serde_json::{Value, json};

struct Gate {
    released: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn new() -> Self {
        Self {
            released: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn wait(&self, cancel: &AtomicBool) {
        let mut released = self.released.lock().unwrap();
        while !*released && !cancel.load(Ordering::Relaxed) {
            let (r, _) = self
                .cv
                .wait_timeout(released, Duration::from_millis(10))
                .unwrap();
            released = r;
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

struct ReleaseHandle(Arc<Gate>);

impl Drop for ReleaseHandle {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Fake probes, and benchmarks shrunk to minimal audio duration with an optional pause gate.
#[derive(Default)]
struct Fake {
    gate: Mutex<Option<Arc<Gate>>>,
}

impl Backend for Fake {
    fn probe_alsa(&self) -> Result<AlsaProbeReport, String> {
        Ok(AlsaProbeReport { cards: vec![] })
    }
    fn probe_pipewire(&self) -> Result<PipeWireProbeReport, String> {
        Ok(PipeWireProbeReport {
            sinks: vec![PipeWireSinkInfo {
                id: 1,
                node_name: "alsa_output.speaker".into(),
                description: Some("Speaker".into()),
                device_api: None,
                alsa_card: None,
                alsa_card_name: None,
                alsa_path: None,
            }],
        })
    }
    fn start_benchmark(&self, settings: Settings) -> BenchmarkHandle {
        let mut req = BenchmarkRequest::new(settings);
        req.params = BenchmarkParams {
            seconds: 1,
            blocks: 250,
        };
        let real = benchmark::start(req);
        let gate = self.gate.lock().unwrap().take();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_for_thread = Arc::clone(&cancel);
        let (tx, rx) = std::sync::mpsc::channel();

        let join = std::thread::Builder::new()
            .name("fake-benchmark-proxy".into())
            .spawn(move || {
                loop {
                    if cancel_for_thread.load(Ordering::Relaxed) {
                        real.cancel();
                    }
                    match real.events.recv_timeout(Duration::from_millis(10)) {
                        Ok(BenchmarkEvent::Progress { stage, fraction }) => {
                            let _ = tx.send(BenchmarkEvent::Progress { stage, fraction });
                        }
                        Ok(terminal) => {
                            if cancel_for_thread.load(Ordering::Relaxed) {
                                let _ = tx.send(BenchmarkEvent::Cancelled);
                                return;
                            }
                            if let Some(ref g) = gate {
                                g.wait(&cancel_for_thread);
                            }
                            if cancel_for_thread.load(Ordering::Relaxed) {
                                let _ = tx.send(BenchmarkEvent::Cancelled);
                            } else {
                                let _ = tx.send(terminal);
                            }
                            return;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            let _ = tx.send(if cancel_for_thread.load(Ordering::Relaxed) {
                                BenchmarkEvent::Cancelled
                            } else {
                                BenchmarkEvent::Failed("benchmark ended unexpectedly".into())
                            });
                            return;
                        }
                    }
                }
            })
            .expect("spawn fake benchmark proxy");

        BenchmarkHandle::new(rx, cancel, Some(join))
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn raw(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: {addr}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    s.write_all(req.as_bytes()).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("a complete response");
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Reply {
        status,
        headers,
        body: body.to_string(),
    }
}

struct T {
    server: Server,
    addr: SocketAddr,
    auth: String,
    backend: Arc<Fake>,
}

const NEW_PATH: &str = "/nonexistent/audigma/config.toml";

fn new_session() -> Session {
    Session::open(Path::new(NEW_PATH)).unwrap()
}

impl T {
    fn new(session: Session) -> Self {
        Self::with(session, &ServeOptions::default())
    }

    fn with(session: Session, opts: &ServeOptions) -> Self {
        let backend = Arc::new(Fake::default());
        let server = Server::start(session, backend.clone() as Arc<dyn Backend>, opts).unwrap();
        let auth = format!("Bearer {}", server.token);
        Self {
            addr: server.addr,
            server,
            auth,
            backend,
        }
    }

    fn hold_benchmark(&self) -> ReleaseHandle {
        let gate = Arc::new(Gate::new());
        *self.backend.gate.lock().unwrap() = Some(Arc::clone(&gate));
        ReleaseHandle(gate)
    }

    fn call(&self, method: &str, path: &str, body: &str) -> Reply {
        raw(
            self.addr,
            method,
            path,
            &[("Authorization", &self.auth)],
            body,
        )
    }

    fn get(&self, path: &str) -> Reply {
        self.call("GET", path, "")
    }

    fn put_draft(&self, body: Value) -> Reply {
        self.call("PUT", "/api/draft", &body.to_string())
    }

    fn post(&self, path: &str, body: Value) -> Reply {
        self.call("POST", path, &body.to_string())
    }

    fn answer(&self, key: &str) -> Value {
        let r = self.post("/api/guided/answer", json!({ "key": key }));
        assert_eq!(r.status, 200, "{key}: {}", r.body);
        r.json()
    }

    /// Runs the PipeWire guided flow up to the discover step.
    fn guided_to_discover(&self) {
        assert_eq!(self.post("/api/guided/start", json!({})).status, 200);
        self.answer("interactive-desktop");
        assert_eq!(self.answer("pipewire")["next"], "probed");
        self.answer("alsa_output.speaker");
        self.answer("neutral");
        let s = self.answer("source");
        assert_eq!(s["state"]["step"]["id"], "discover");
    }
}

/// The text of an event stream up to its end.
fn events(t: &T, id: u64) -> String {
    let r = t.get(&format!("/api/benchmark/{id}/events"));
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/event-stream"));
    r.body
}

fn last_event(stream: &str) -> &str {
    stream
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("event: "))
        .expect("at least one event")
}

const PCM_FILE: &str = "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 88200\n";

fn existing_session(dir: &Path) -> Session {
    let path = dir.join("config.toml");
    std::fs::write(&path, PCM_FILE).unwrap();
    Session::open(&path).unwrap()
}

#[test]
fn every_request_needs_the_token() {
    let t = T::new(new_session());
    let none = raw(t.addr, "GET", "/api/meta", &[], "");
    assert_eq!(none.status, 401);
    let wrong = raw(
        t.addr,
        "GET",
        "/api/meta",
        &[("Authorization", "Bearer nope")],
        "",
    );
    assert_eq!(wrong.status, 401);
    let q = raw(t.addr, "GET", "/api/meta?token=nope", &[], "");
    assert_eq!(q.status, 401);
    let page = raw(t.addr, "GET", "/", &[], "");
    assert_eq!(page.status, 401);
    assert!(
        page.body.contains("needs its access link"),
        "a browser without the cookie is told what to do: {}",
        page.body
    );
    let ok = t.get("/api/meta");
    assert_eq!(ok.status, 200);
    assert!(ok.json()["sections"].is_array() || ok.json().is_object());
    // A token in the query works for the API too (curl).
    let via_query = raw(
        t.addr,
        "GET",
        &format!("/api/draft?token={}", t.server.token),
        &[],
        "",
    );
    assert_eq!(via_query.status, 200);
}

#[test]
fn the_url_token_becomes_a_cookie_and_leaves_the_address() {
    let t = T::new(new_session());
    let first = raw(
        t.addr,
        "GET",
        &format!("/?token={}", t.server.token),
        &[],
        "",
    );
    assert_eq!(first.status, 302);
    assert_eq!(first.header("location"), Some("/"));
    let cookie = first.header("set-cookie").unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    let pair = cookie.split(';').next().unwrap();
    let page = raw(t.addr, "GET", "/", &[("Cookie", pair)], "");
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Audigma configurator"));
    if audigma_configurator::web::api::UI_EMBEDDED {
        assert!(page.body.contains("id=\"root\""), "the built app");
        assert!(page.body.len() > 50_000);
    } else {
        assert!(
            page.body.contains("has no web interface"),
            "the fallback page"
        );
    }
    // The cookie also opens the API.
    assert_eq!(
        raw(t.addr, "GET", "/api/draft", &[("Cookie", pair)], "").status,
        200
    );
}

#[test]
fn there_is_no_host_allowlist() {
    let t = T::new(new_session());
    for host in ["example.com", "audigma.lan:8080", "192.168.1.5"] {
        let r = raw(
            t.addr,
            "GET",
            "/api/draft",
            &[("Authorization", &t.auth), ("Host", host)],
            "",
        );
        assert_eq!(r.status, 200, "Host: {host}");
    }
}

#[test]
fn an_origin_must_match_the_host_on_changes_only() {
    let t = T::new(new_session());
    let body = json!({ "use_case": "headless-appliance" }).to_string();
    let put = |origin: &str, host: &str| {
        raw(
            t.addr,
            "PUT",
            "/api/draft",
            &[
                ("Authorization", &t.auth),
                ("Origin", origin),
                ("Host", host),
            ],
            &body,
        )
    };
    assert_eq!(put("https://evil.example", "127.0.0.1:1").status, 403);
    assert_eq!(put("null", "127.0.0.1:1").status, 403);
    // Behind a proxy the origin and the forwarded host agree, whatever they are.
    assert_eq!(put("https://audigma.lan", "audigma.lan").status, 200);
    assert_eq!(put("http://127.0.0.1:1", "127.0.0.1:1").status, 200);
    let get = raw(
        t.addr,
        "GET",
        "/api/draft",
        &[
            ("Authorization", &t.auth),
            ("Origin", "https://evil.example"),
        ],
        "",
    );
    assert_eq!(get.status, 200);
}

#[test]
fn unknown_paths_and_methods_are_refused() {
    let t = T::new(new_session());
    assert_eq!(t.get("/api/nothing").status, 404);
    assert_eq!(t.call("DELETE", "/api/draft", "").status, 405);
    assert_eq!(t.get("/api/probe/usb").status, 404);
    assert_eq!(t.get("/api/benchmark/abc").status, 400);
    assert_eq!(t.get("/api/benchmark/99").status, 404);
    let bad = t.call("PUT", "/api/draft", "{not json");
    assert_eq!(bad.status, 400);
    let unknown = t.put_draft(json!({ "nope": 1 }));
    assert_eq!(unknown.status, 400);
}

#[test]
fn meta_is_the_catalog_bundle() {
    let t = T::new(new_session());
    let meta = t.get("/api/meta").json();
    assert_eq!(meta, audigma_configurator::schema::meta_json());
}

#[test]
fn draft_edits_are_attributed_and_all_or_nothing() {
    let t = T::new(new_session());
    let d = t.get("/api/draft").json();
    assert_eq!(d["is_new"], true);
    assert_eq!(d["exists"], false);
    assert!(
        d["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["error"] == true)
    );

    let ok = t.put_draft(json!({
        "set": { "target.format": "pcm", "target.pcm_rate_hz": 88200 },
        "use_case": "interactive-desktop",
    }));
    assert_eq!(ok.status, 200, "{}", ok.body);
    let d = ok.json();
    assert_eq!(d["use_case"], "interactive-desktop");
    assert_eq!(d["values"]["target"]["pcm_rate_hz"], 88200);
    assert!(
        d["touched"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "target.pcm_rate_hz")
    );

    // The second key is wrong: nothing of the edit stays, and the error names the key.
    let bad = t.put_draft(json!({
        "set": { "output.backend": "pipewire", "target.pcm_rate_hz": "fast" },
    }));
    assert_eq!(bad.status, 422);
    assert_eq!(bad.json()["path"], "target.pcm_rate_hz");
    let d = t.get("/api/draft").json();
    assert_eq!(d["values"]["target"]["pcm_rate_hz"], 88200);
    assert!(d["values"].get("output").is_none(), "{d}");
    assert!(
        !d["touched"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "output.backend")
    );

    let unset = t.put_draft(json!({ "unset": ["target.pcm_rate_hz"], "use_case": null }));
    assert_eq!(unset.status, 200);
    let d = unset.json();
    assert!(d["values"]["target"].get("pcm_rate_hz").is_none());
    assert_eq!(d["use_case"], Value::Null);
}

/// `values` is typed as a `ValueTree` in the schema: objects whose leaves are `ConfigValue`s,
/// i.e. scalars, lists of scalars, tables, or lists of tables (a preset's `filters`).
fn is_value_tree(v: &Value) -> bool {
    let scalar = |x: &Value| x.is_string() || x.is_number() || x.is_boolean();
    match v {
        Value::Object(m) => m.values().all(is_value_tree),
        Value::Array(a) => {
            a.iter().all(scalar) || a.iter().all(|x| x.is_object() && is_value_tree(x))
        }
        other => scalar(other),
    }
}

#[test]
fn draft_values_have_the_declared_shape() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    let d = t.get("/api/draft").json();
    assert!(
        d["values"].is_object() && is_value_tree(&d["values"]),
        "{}",
        d["values"]
    );
    let g = T::new(new_session());
    g.guided_to_discover();
    g.answer("skip");
    let done = g.answer("176400");
    assert!(is_value_tree(&done["draft"]["values"]));
}

const PRESETS_FILE: &str = r#"schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 88200

[eq]
primary = "hd650"

[eq.presets.hd650]
description = "HD 650"

[[eq.presets.hd650.filters]]
type = "low-shelf"
freq_hz = 105.0
gain_db = 5.5

[[eq.presets.hd650.filters]]
type = "notch"
freq_hz = 50.0
channels = ["FL"]
"#;

/// A file with presets loads, shows them as one value per preset, takes a preset as one edit
/// and saves it back as tables.
#[test]
fn a_config_with_presets_loads_edits_and_saves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, PRESETS_FILE).unwrap();
    let t = T::new(Session::open(&path).unwrap());
    let d = t.get("/api/draft").json();
    assert!(is_value_tree(&d["values"]), "{}", d["values"]);
    let hd650 = &d["values"]["eq"]["presets"]["hd650"];
    assert_eq!(hd650["description"], "HD 650");
    assert_eq!(hd650["filters"][1]["channels"], json!(["FL"]));
    assert_eq!(d["issues"], json!([]));

    // A filter key out of range is an issue on its full path.
    let mut edited = hd650.clone();
    edited["filters"][0]["q"] = json!(25.0);
    let r = t.put_draft(json!({ "set": { "eq.presets.hd650": edited } }));
    assert_eq!(r.status, 200, "{}", r.body);
    let issues = r.json()["issues"].clone();
    assert_eq!(
        issues[0]["path"], "eq.presets.hd650.filters[0].q",
        "{issues}"
    );

    edited["filters"][0]["q"] = json!(2.0);
    let r = t.put_draft(json!({ "set": { "eq.presets.hd650": edited } }));
    assert_eq!(r.json()["issues"], json!([]));
    let saved = t.post("/api/save", json!({}));
    assert_eq!(saved.status, 200, "{}", saved.body);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("[[eq.presets.hd650.filters]]\ntype = \"low-shelf\"\nfreq_hz = 105.0\ngain_db = 5.5\nq = 2.0\n"),
        "{text}"
    );
    assert!(text.contains("channels = [\"FL\"]"), "{text}");
}

/// A graphical preset as the slider editor writes it (every band, exact `q`) saves with
/// `graphical` before the filters and every band's `q` digits as the layout table holds them
/// (`docs/processing/ParametricEq.md` §10).
#[test]
fn a_graphical_preset_saves_every_band_with_its_exact_q() {
    // JSON numbers as the browser sends them: integral values without a fraction.
    let num = |v: f64| {
        if v.fract() == 0.0 {
            json!(v as i64)
        } else {
            json!(v)
        }
    };
    // TOML writes a float with at least one fractional digit.
    let toml_float = |v: f64| {
        let s = v.to_string();
        if s.contains('.') { s } else { format!("{s}.0") }
    };
    let bands = GraphicLayout::Iso10.bands();
    let filters: Vec<Value> = bands
        .iter()
        .enumerate()
        .map(|(i, b)| {
            json!({
                "type": b.filter_type,
                "freq_hz": num(b.freq_hz),
                "gain_db": if i == 3 { -12 } else { 0 },
                "q": b.q,
            })
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, PRESETS_FILE).unwrap();
    let t = T::new(Session::open(&path).unwrap());
    let preset = json!({ "description": "Sliders", "graphical": 10, "filters": filters });
    let r = t.put_draft(json!({ "set": { "eq.presets.sliders": preset } }));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["issues"], json!([]), "{}", r.body);
    let saved = t.post("/api/save", json!({}));
    assert_eq!(saved.status, 200, "{}", saved.body);
    let text = std::fs::read_to_string(&path).unwrap();

    let mut want =
        String::from("[eq.presets.sliders]\ndescription = \"Sliders\"\ngraphical = 10\n");
    for (i, b) in bands.iter().enumerate() {
        let kind = serde_json::to_value(b.filter_type).unwrap();
        want.push_str(&format!(
            "\n[[eq.presets.sliders.filters]]\ntype = \"{}\"\nfreq_hz = {}\ngain_db = {}\nq = {}\n",
            kind.as_str().unwrap(),
            toml_float(b.freq_hz),
            if i == 3 { "-12.0" } else { "0.0" },
            b.q,
        ));
    }
    assert!(text.contains(&want), "want:\n{want}\ngot:\n{text}");
}

#[test]
fn validate_reports_issues_with_their_keys() {
    let t = T::new(new_session());
    let v = t.post("/api/validate", json!({})).json();
    assert_eq!(v["ok"], false);
    t.put_draft(json!({ "set": { "target.format": "pcm", "target.pcm_rate_hz": 88200 } }));
    let v = t.post("/api/validate", json!({})).json();
    assert_eq!(v["ok"], true, "{v}");
}

#[test]
fn probes_use_the_backend_and_feed_the_session() {
    let t = T::new(new_session());
    let alsa = t.get("/api/probe/alsa").json();
    assert_eq!(alsa["error"], Value::Null);
    assert_eq!(alsa["report"]["cards"], json!([]));
    let pw = t.get("/api/probe/pipewire").json();
    assert_eq!(pw["report"]["sinks"][0]["node_name"], "alsa_output.speaker");
}

#[test]
fn guided_setup_runs_the_pipewire_flow_to_the_review() {
    let t = T::new(new_session());
    let state = t.get("/api/guided/state").json();
    assert_eq!(state["active"], false);

    t.guided_to_discover();
    let step = t.answer("skip");
    assert_eq!(step["state"]["step"]["id"], "rate");
    let done = t.answer("176400");
    assert_eq!(done["next"], "review");
    assert_eq!(done["state"]["active"], false);
    let d = &done["draft"];
    assert_eq!(d["use_case"], "interactive-desktop");
    assert_eq!(d["values"]["output"]["backend"], "pipewire");
    assert_eq!(d["values"]["output"]["target_node"], "alsa_output.speaker");
    assert_eq!(d["values"]["target"]["pcm_rate_hz"], 176400);
    assert_eq!(d["guided_active"], false);
}

#[test]
fn guided_back_and_skip_leave_a_usable_draft() {
    let t = T::new(new_session());
    t.post("/api/guided/start", json!({}));
    t.answer("headless-appliance");
    let back = t.post("/api/guided/back", json!({}));
    assert_eq!(back.status, 200);
    assert_eq!(back.json()["state"]["step"]["id"], "use-case");
    assert_eq!(t.post("/api/guided/back", json!({})).status, 409);
    t.answer("headless-appliance");
    let skip = t.post("/api/guided/skip", json!({}));
    assert_eq!(skip.status, 200);
    assert_eq!(skip.json()["state"]["active"], false);
    assert_eq!(t.post("/api/guided/skip", json!({})).status, 409);
    let bad = t.post("/api/guided/answer", json!({ "key": "x" }));
    assert_eq!(bad.status, 409);
}

#[test]
fn guided_setup_is_refused_for_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    let d = t.get("/api/draft").json();
    assert_eq!(d["is_new"], false);
    assert_eq!(d["values"]["target"]["pcm_rate_hz"], 88200);
    assert_eq!(t.post("/api/guided/start", json!({})).status, 409);
}

#[test]
fn offline_guided_setup_ends_in_the_form() {
    let t = T::new(new_session());
    t.post("/api/guided/start", json!({}));
    t.answer("offline-conversion");
    t.answer("dsd");
    let done = t.answer("dsd256");
    assert_eq!(done["next"], "form_offline");
}

#[test]
fn validating_streams_progress_and_marks_a_later_edit_stale() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    let release = t.hold_benchmark();
    let started = t.post("/api/benchmark", json!({}));
    assert_eq!(started.status, 200, "{}", started.body);
    let id = started.json()["id"].as_u64().unwrap();

    // While it runs, edits and a second run are refused.
    let busy = t.put_draft(json!({ "set": { "target.rate_family": "44100" } }));
    assert_eq!(busy.status, 409);
    assert_eq!(t.post("/api/benchmark", json!({})).status, 409);

    drop(release);

    let stream = events(&t, id);
    assert!(stream.contains("event: progress"), "{stream}");
    assert_eq!(last_event(&stream), "finished", "{stream}");
    // The log is kept: reading again replays it.
    assert_eq!(events(&t, id), stream);
    let status = t.get(&format!("/api/benchmark/{id}")).json();
    assert_eq!(status["done"], true);

    let d = t.get("/api/draft").json();
    assert_eq!(d["validation"]["stale"], false);
    assert!(
        d["validation"]["result"]["worker_throughput_x"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    t.put_draft(json!({ "set": { "target.rate_family": "44100" } }));
    let d = t.get("/api/draft").json();
    assert_eq!(d["validation"]["stale"], true);
}

#[test]
fn validating_needs_a_valid_draft() {
    let t = T::new(new_session());
    assert_eq!(t.post("/api/benchmark", json!({})).status, 422);
}

#[test]
fn a_discovery_sweep_can_be_cancelled() {
    let t = T::new(new_session());
    let _hold = t.hold_benchmark();
    t.guided_to_discover();
    let started = t.answer("run");
    assert_eq!(started["next"], "benchmark");
    let id = started["benchmark_id"].as_u64().unwrap();
    assert_eq!(
        t.call("DELETE", &format!("/api/benchmark/{id}"), "").status,
        202
    );
    let stream = events(&t, id);
    assert_eq!(last_event(&stream), "cancelled", "{stream}");
    let state = t.get("/api/guided/state").json();
    assert_eq!(state["discovery"]["active"], false);
    let tiers = state["discovery"]["tiers"].as_array().unwrap();
    assert!(tiers.iter().any(|x| x["state"] == "cancelled"), "{state}");
    // The flow is usable again after the sweep.
    assert_eq!(state["step"]["id"], "discover");
}

#[test]
fn saving_writes_the_file_reports_next_steps_and_stops_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("out.toml");
    let t = T::new(new_session());
    t.put_draft(json!({ "set": { "target.format": "pcm", "target.pcm_rate_hz": 88200 } }));
    let r = t.post(
        "/api/save",
        json!({ "path": path.display().to_string(), "comment_level": "none", "only_changed": false }),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let body = r.json();
    assert_eq!(body["created"], true);
    assert!(body["next"][1].as_str().unwrap().contains("audigma run -c"));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("pcm_rate_hz = 88200"), "{text}");
    assert!(!text.contains("##"));
    assert!(matches!(t.server.wait(), EndReason::Saved(_)));
}

#[test]
fn saving_is_refused_while_the_draft_has_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.toml");
    let t = T::new(new_session());
    let r = t.post("/api/save", json!({ "path": path.display().to_string() }));
    assert_eq!(r.status, 422);
    assert!(!path.exists());
    // The server is still up.
    assert_eq!(t.get("/api/draft").status, 200);
    t.post("/api/quit", json!({}));
    assert!(matches!(t.server.wait(), EndReason::Quit));
}

#[test]
fn an_idle_server_stops() {
    let t = T::with(
        new_session(),
        &ServeOptions {
            idle_timeout: Some(Duration::from_millis(300)),
            ..ServeOptions::default()
        },
    );
    assert!(matches!(t.server.wait(), EndReason::Idle));
}

#[test]
fn the_server_binds_loopback_by_default() {
    let t = T::new(new_session());
    assert!(!is_exposed(&t.addr));
    assert!(is_exposed(&SocketAddr::from(([0, 0, 0, 0], 1))));
    assert!(t.server.url().contains(&t.server.token));
    t.server.stop();
    assert!(matches!(t.server.wait(), EndReason::Quit));
}

fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn valid_draft(t: &T) {
    let r = t.put_draft(json!({ "set": { "target.format": "pcm", "target.pcm_rate_hz": 96000 } }));
    assert_eq!(r.status, 200, "{}", r.body);
}

#[test]
fn previewing_needs_the_token_and_the_origin_rule() {
    let t = T::new(new_session());
    let none = raw(t.addr, "POST", "/api/preview", &[], "{}");
    assert_eq!(none.status, 401);
    let cross = raw(
        t.addr,
        "POST",
        "/api/preview",
        &[
            ("Authorization", &t.auth),
            ("Origin", "https://evil.example"),
        ],
        "{}",
    );
    assert_eq!(cross.status, 403);
    assert_eq!(t.get("/api/preview").status, 405);
}

#[test]
fn previewing_is_refused_with_the_same_error_as_saving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.toml");
    let t = T::new(new_session());
    let body = json!({ "path": path.display().to_string() });
    let p = t.post("/api/preview", body.clone());
    let s = t.post("/api/save", body);
    assert_eq!(p.status, 422);
    assert_eq!((p.status, p.json()), (s.status, s.json()));
    assert!(dir_names(dir.path()).is_empty());
}

#[test]
fn previewing_writes_nothing_and_keeps_the_server_running() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    let before = dir_names(dir.path());
    let file = std::fs::read(dir.path().join("config.toml")).unwrap();
    t.put_draft(json!({ "set": { "target.pcm_rate_hz": 96000 } }));
    for _ in 0..2 {
        let r = t.post("/api/preview", json!({}));
        assert_eq!(r.status, 200, "{}", r.body);
    }
    // A new-file target in a directory that does not exist is not created either.
    let missing = dir.path().join("nope").join("x.toml");
    let r = t.post(
        "/api/preview",
        json!({ "path": missing.display().to_string() }),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!dir.path().join("nope").exists());
    assert_eq!(dir_names(dir.path()), before);
    assert_eq!(std::fs::read(dir.path().join("config.toml")).unwrap(), file);
    // Still serving, not saved, still savable.
    assert_eq!(t.get("/api/draft").status, 200);
    t.post("/api/quit", json!({}));
    assert!(matches!(t.server.wait(), EndReason::Quit));
}

#[test]
fn a_preview_reports_existing_text_and_whether_it_changes_anything() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    let path = dir.path().join("config.toml");
    let p = t.post("/api/preview", json!({})).json();
    assert_eq!(p["exists"], true);
    assert_eq!(p["existing"], PCM_FILE);
    assert_eq!(p["filename"], "config.toml");
    assert_eq!(p["path"], path.display().to_string());
    // The default level adds the generated comments, so the file would change.
    assert_eq!(p["unchanged"], false);
    let p = t
        .post("/api/preview", json!({ "comment_level": "none" }))
        .json();
    assert_eq!(p["unchanged"], true, "{p}");
    assert_eq!(p["text"], p["existing"]);

    t.put_draft(json!({ "set": { "target.pcm_rate_hz": 96000 } }));
    let p = t.post("/api/preview", json!({})).json();
    assert_eq!(p["unchanged"], false);
    assert_eq!(p["existing"], PCM_FILE);
    assert!(p["text"].as_str().unwrap().contains("96000"), "{p}");

    // A target that does not exist: null, and the default path is the session's.
    let new = T::new(new_session());
    valid_draft(&new);
    let p = new.post("/api/preview", json!({})).json();
    assert_eq!(p["exists"], false);
    assert_eq!(p["existing"], Value::Null);
    assert_eq!(p["path"], NEW_PATH);
    assert_eq!(p["filename"], "config.toml");
    assert_eq!(p["unchanged"], false);
}

#[test]
fn an_unreadable_target_is_an_error_not_a_null() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(new_session());
    valid_draft(&t);
    // A directory cannot be read as text.
    let r = t.post(
        "/api/preview",
        json!({ "path": dir.path().display().to_string() }),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(r.json()["error"].is_string());
    // So is a file that is not UTF-8.
    let bin = dir.path().join("bin.toml");
    std::fs::write(&bin, [0xff, 0xfe, 0x00]).unwrap();
    let r = t.post("/api/preview", json!({ "path": bin.display().to_string() }));
    assert_eq!(r.status, 422, "{}", r.body);
}

#[test]
fn a_preview_is_allowed_while_a_benchmark_runs() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    let release = t.hold_benchmark();
    let id = t.post("/api/benchmark", json!({})).json()["id"]
        .as_u64()
        .unwrap();
    assert_eq!(t.post("/api/preview", json!({})).status, 200);
    // Saving would end the server mid-run, so it stays refused.
    assert_eq!(t.post("/api/save", json!({})).status, 409);
    drop(release);
    events(&t, id);
}

#[test]
fn saving_writes_exactly_the_previewed_text() {
    let dir = tempfile::tempdir().unwrap();
    for (level, only_changed) in [("none", true), ("brief", true), ("full", false)] {
        // Update in place, with user comments the update must keep.
        let user = "# my notes\nschema_version = 1\n\n# keep this\n[target]\nformat = \"pcm\"\n\
                    pcm_rate_hz = 88200 # inline\n";
        let existing = dir.path().join(format!("in-place-{level}.toml"));
        std::fs::write(&existing, user).unwrap();
        let new_file = dir.path().join(format!("new-{level}.toml"));
        for (path, edit) in [
            (&existing, json!({ "set": { "target.pcm_rate_hz": 96000 } })),
            (
                &new_file,
                json!({ "set": { "target.format": "pcm", "target.pcm_rate_hz": 96000 } }),
            ),
        ] {
            let t = T::new(Session::open(&existing).unwrap());
            assert_eq!(t.put_draft(edit).status, 200);
            let opts = json!({
                "path": path.display().to_string(),
                "comment_level": level,
                "only_changed": only_changed,
            });
            let before = std::fs::read(path).ok();
            let p = t.post("/api/preview", opts.clone());
            assert_eq!(p.status, 200, "{}", p.body);
            let p = p.json();
            assert_eq!(std::fs::read(path).ok(), before, "preview wrote");
            let s = t.post("/api/save", opts);
            assert_eq!(s.status, 200, "{}", s.body);
            assert!(matches!(t.server.wait(), EndReason::Saved(_)));
            let saved = std::fs::read_to_string(path).unwrap();
            assert_eq!(saved, p["text"].as_str().unwrap(), "{level}");
            if path == &existing {
                assert_eq!(p["existing"], user);
                assert!(
                    saved.contains("# my notes") && saved.contains("# keep this"),
                    "{saved}"
                );
            } else {
                assert_eq!(p["exists"], false);
            }
        }
    }
}

const UPLOAD: &str = "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n";

#[test]
fn loading_a_file_replaces_the_draft_and_touches_its_keys() {
    let t = T::new(new_session());
    let r = t.post("/api/load", json!({ "text": UPLOAD, "name": "mine.toml" }));
    assert_eq!(r.status, 200, "{}", r.body);
    let d = r.json();
    assert_eq!(d["loaded_from"], "mine.toml");
    assert_eq!(d["values"]["target"]["pcm_rate_hz"], 96000);
    // The save target is the session's, not the uploaded name; the keys count as touched.
    assert_eq!(d["path"], NEW_PATH);
    let touched = d["touched"].as_array().unwrap();
    assert!(touched.contains(&json!("target.pcm_rate_hz")), "{d}");
    assert_eq!(t.get("/api/draft").json()["loaded_from"], "mine.toml");
}

#[test]
fn a_loaded_file_is_written_over_an_existing_target() {
    let dir = tempfile::tempdir().unwrap();
    let t = T::new(existing_session(dir.path()));
    assert_eq!(t.post("/api/load", json!({ "text": UPLOAD })).status, 200);
    let p = t
        .post("/api/preview", json!({ "comment_level": "none" }))
        .json();
    assert_eq!(p["unchanged"], false, "{p}");
    assert!(p["text"].as_str().unwrap().contains("96000"), "{p}");
}

#[test]
fn a_bad_upload_names_the_problem_and_changes_nothing() {
    let t = T::new(new_session());
    valid_draft(&t);
    let r = t.post(
        "/api/load",
        json!({ "text": "schema_version = [", "name": "x.toml" }),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.json()["error"].as_str().unwrap().contains("x.toml"),
        "{}",
        r.body
    );
    let r = t.post(
        "/api/load",
        json!({ "text": "schema_version = 1\n[target]\nbogus = 1\n" }),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    let d = t.get("/api/draft").json();
    assert_eq!(d["values"]["target"]["pcm_rate_hz"], 96000);
    assert_eq!(d["loaded_from"], Value::Null);
    assert_eq!(t.post("/api/load", json!({})).status, 400);
}

#[test]
fn loading_needs_the_token_and_the_origin_rule() {
    let t = T::new(new_session());
    let body = json!({ "text": UPLOAD }).to_string();
    assert_eq!(raw(t.addr, "POST", "/api/load", &[], &body).status, 401);
    let foreign = raw(
        t.addr,
        "POST",
        "/api/load",
        &[
            ("Authorization", &t.auth),
            ("Origin", "http://evil.example"),
        ],
        &body,
    );
    assert_eq!(foreign.status, 403, "{}", foreign.body);
    assert_eq!(t.get("/api/load").status, 405);
}

#[test]
fn loading_is_refused_during_guided_setup_and_guided_setup_after_loading() {
    let t = T::new(new_session());
    assert_eq!(t.post("/api/guided/start", json!({})).status, 200);
    assert_eq!(t.post("/api/load", json!({ "text": UPLOAD })).status, 409);
    assert_eq!(t.post("/api/guided/skip", json!({})).status, 200);
    assert_eq!(t.post("/api/load", json!({ "text": UPLOAD })).status, 200);
    assert_eq!(t.post("/api/guided/start", json!({})).status, 409);
}

#[test]
fn loading_is_refused_while_a_benchmark_runs() {
    let t = T::new(new_session());
    valid_draft(&t);
    let _hold = t.hold_benchmark();
    let id = t.post("/api/benchmark", json!({})).json()["id"]
        .as_u64()
        .unwrap();
    assert_eq!(t.post("/api/load", json!({ "text": UPLOAD })).status, 409);
    t.call("DELETE", &format!("/api/benchmark/{id}"), "");
    events(&t, id);
}

const EQ_FILE: &str = r#"schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 88200

[eq]
primary = "a"
overlay = "a2"

[eq.presets.a]
[[eq.presets.a.filters]]
type = "peaking"
freq_hz = 1000.0
gain_db = 6.0
q = 1.0

[eq.presets.a2]
[[eq.presets.a2.filters]]
type = "peaking"
freq_hz = 1000.0
gain_db = 6.0
q = 1.0
"#;

fn eq_session(text: &str) -> (tempfile::TempDir, Session) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    let session = Session::open(&path).unwrap();
    (dir, session)
}

fn db_curve(r: &Value, i: usize) -> f64 {
    r["response"]["channels"][0]["magnitude_db"][i]
        .as_f64()
        .unwrap()
}

#[test]
fn eq_preset_response_matches_the_dsp_function() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.get("/api/eq/presets/a/response");
    assert_eq!(r.status, 200, "{}", r.body);
    let r = r.json();
    assert_eq!(r["freqs_hz"].as_array().unwrap().len(), 512);
    assert_eq!(r["preamp_rate_hz"], 384_000);
    assert_eq!(r["response"]["uniform"], true);
    assert_eq!(r["response"]["skipped"], json!([]));
    let mut f = audigma_dsp::EqFilter::new(audigma_dsp::EqFilterType::Peaking, 1000.0);
    f.gain_db = Some(6.0);
    f.q = 1.0;
    for i in [0, 100, 300, 511] {
        let hz = r["freqs_hz"][i].as_f64().unwrap();
        let want = 20.0 * audigma_dsp::prototype_magnitude(&[f.clone()], "FL", hz).log10();
        assert!((db_curve(&r, i) - want).abs() < 1e-12, "{i}");
    }
}

#[test]
fn eq_response_reflects_an_unsaved_draft_edit() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let before = t.get("/api/eq/presets/a/response").json();
    let edited =
        json!({ "filters": [{ "type": "peaking", "freq_hz": 1000.0, "gain_db": 3.0, "q": 1.0 }] });
    let r = t.put_draft(json!({ "set": { "eq.presets.a": edited } }));
    assert_eq!(r.status, 200, "{}", r.body);
    let after = t.get("/api/eq/presets/a/response").json();
    assert_ne!(before["response"], after["response"]);
    assert!((after["response"]["preamp_db"].as_f64().unwrap() + 3.0).abs() < 0.05);
}

#[test]
fn eq_endpoints_refuse_unknown_presets_and_wrong_methods() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.get("/api/eq/presets/nope/response");
    assert_eq!(r.status, 404);
    assert!(
        r.json()["error"].as_str().unwrap().contains("`nope`"),
        "{}",
        r.body
    );
    assert_eq!(t.post("/api/eq/current", json!({})).status, 405);
    assert_eq!(t.post("/api/eq/presets/a/response", json!({})).status, 405);
}

#[test]
fn eq_layouts_lists_every_graphic_layout_exactly() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.get("/api/eq/layouts");
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    let layouts = v["layouts"].as_array().unwrap();
    assert_eq!(layouts.len(), GraphicLayout::ALL.len());
    for (got, layout) in layouts.iter().zip(GraphicLayout::ALL) {
        assert_eq!(got["layout"], serde_json::to_value(layout).unwrap());
        assert_eq!(got["name"], layout.name());
        let bands = got["bands"].as_array().unwrap();
        assert_eq!(bands.len(), layout.bands().len(), "{layout}");
        for (b, want) in bands.iter().zip(layout.bands()) {
            assert_eq!(b["type"], serde_json::to_value(want.filter_type).unwrap());
            assert_eq!(b["freq_hz"].as_f64().unwrap(), want.freq_hz, "{layout}");
            assert_eq!(b["q"].as_f64().unwrap(), want.q, "{layout}");
        }
    }
    assert_eq!(layouts[1]["layout"], json!(5));
    assert_eq!(layouts[8]["layout"], json!("10_winamp"));
    assert_eq!(t.post("/api/eq/layouts", json!({})).status, 405);
}

#[test]
fn every_layout_sent_back_with_its_exact_q_validates() {
    // The web writes each band's `q` as the layouts endpoint gave it; the draft must parse it to
    // the same bits, or the exact-`q` rule of graphical presets would refuse it (layout 7 has a
    // value that a non-roundtrip float parser reads 1 ulp off).
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let v = t.get("/api/eq/layouts").json();
    for l in v["layouts"].as_array().unwrap() {
        let filters: Vec<Value> = l["bands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| json!({"type": b["type"], "freq_hz": b["freq_hz"], "gain_db": 1.0, "q": b["q"]}))
            .collect();
        let preset = json!({"graphical": l["layout"], "filters": filters});
        let r = t.put_draft(json!({"set": {"eq.presets.g": preset}}));
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["issues"], json!([]), "layout {}", l["name"]);
    }
}

#[test]
fn eq_current_drops_a_duplicate_overlay_and_handles_no_slots() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let c = t.get("/api/eq/current").json();
    assert_eq!(c["enabled"], true);
    assert_eq!(c["primary"]["preset"], "a");
    assert_eq!(c["overlay"], Value::Null);
    assert_eq!(c["combined"], c["primary"]["response"]);

    let r = t.put_draft(json!({ "set": { "eq.primary": "off", "eq.overlay": "off" } }));
    assert_eq!(r.status, 200, "{}", r.body);
    let c = t.get("/api/eq/current").json();
    assert_eq!(c["primary"], Value::Null);
    assert_eq!(c["overlay"], Value::Null);
    assert_eq!(c["combined"], Value::Null);
}

#[test]
fn eq_response_lists_an_invalid_filter_as_skipped() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let edited = json!({ "filters": [
        { "type": "peaking", "freq_hz": 1000.0, "gain_db": 6.0, "q": 1.0 },
        { "type": "peaking", "freq_hz": 5.0, "gain_db": 6.0, "q": 1.0 },
    ] });
    let r = t.put_draft(json!({ "set": { "eq.presets.a": edited } }));
    assert_eq!(r.status, 200, "{}", r.body);
    let r = t.get("/api/eq/presets/a/response");
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.json()["response"]["skipped"],
        json!(["eq.presets.a.filters[1]"])
    );
}

#[test]
fn eq_unset_removes_one_preset_and_keeps_the_others() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.put_draft(json!({ "set": { "eq.overlay": "off" }, "unset": ["eq.presets.a2"] }));
    assert_eq!(r.status, 200, "{}", r.body);
    let d = t.get("/api/draft").json();
    let presets = d["values"]["eq"]["presets"].as_object().unwrap();
    assert!(presets.contains_key("a"), "{presets:?}");
    assert!(!presets.contains_key("a2"), "{presets:?}");
    assert_eq!(d["issues"], json!([]));
}

#[test]
fn eq_rename_of_the_primarys_preset_is_one_accepted_edit() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let old = t.get("/api/draft").json()["values"]["eq"]["presets"]["a"].clone();
    let r = t.put_draft(json!({
        "set": { "eq.presets.renamed": old, "eq.primary": "renamed" },
        "unset": ["eq.presets.a"],
    }));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["issues"], json!([]), "{}", r.body);
    let d = t.get("/api/draft").json();
    let presets = d["values"]["eq"]["presets"].as_object().unwrap();
    assert!(presets.contains_key("renamed") && !presets.contains_key("a"));
    assert_eq!(d["values"]["eq"]["primary"], "renamed");
    assert_eq!(d["issues"], json!([]));
}

#[test]
fn eq_empty_preset_table_is_accepted_and_flat() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.put_draft(json!({ "set": { "eq.presets.fresh": {} } }));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["issues"], json!([]), "{}", r.body);
    let d = t.get("/api/draft").json();
    assert!(
        d["values"]["eq"]["presets"]
            .as_object()
            .unwrap()
            .contains_key("fresh")
    );
    let r = t.get("/api/eq/presets/fresh/response");
    assert_eq!(r.status, 200, "{}", r.body);
    let r = r.json();
    for c in r["response"]["channels"].as_array().unwrap() {
        assert!(
            c["magnitude_db"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v.as_f64().unwrap().abs() < 1e-9),
            "{c}"
        );
    }
}

const AUTOEQ_TEXT: &str = "Preamp: -6.2 dB\n\
    Filter 1: ON LSC Fc 105 Hz Gain 4.5 dB Q 0.70\n\
    Filter 2: ON PK Fc 1000 Hz Gain -2.0 dB Q 1.41\n";

#[test]
fn eq_import_of_a_file_suggests_name_and_description() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let before = t.get("/api/draft").json();
    let r = t.post(
        "/api/eq/import",
        json!({ "text": AUTOEQ_TEXT, "file_name": "Sennheiser HD 650 ParametricEQ.txt" }),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let r = r.json();
    assert_eq!(r["name"], "sennheiser-hd-650");
    assert_eq!(r["preset"]["description"], "Sennheiser HD 650");
    assert_eq!(r["preset"]["filters"].as_array().unwrap().len(), 2);
    assert_eq!(r["preamps"].as_array().unwrap().len(), 1);
    assert_eq!(r["errors"], json!([]));
    assert_eq!(t.get("/api/draft").json(), before);
}

#[test]
fn eq_import_of_pasted_text_suggests_no_name() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.post("/api/eq/import", json!({ "text": AUTOEQ_TEXT }));
    assert_eq!(r.status, 200, "{}", r.body);
    let r = r.json();
    assert!(r["name"].is_null());
    assert!(r["preset"]["description"].is_null());
    assert_eq!(r["preset"]["filters"].as_array().unwrap().len(), 2);
}

#[test]
fn eq_import_reports_every_bad_line() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let text = "Preamp: -3 dB\nInclude: other.txt\nChannel: SL\n";
    let r = t.post("/api/eq/import", json!({ "text": text }));
    assert_eq!(r.status, 200, "{}", r.body);
    let r = r.json();
    assert!(r["preset"].is_null() && r["name"].is_null());
    assert_eq!(r["preamps"], json!([]));
    assert_eq!(r["notes"], json!([]));
    let lines: Vec<u64> = r["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [2, 3], "{r}");
}

#[test]
fn eq_convert_writes_the_compensated_rounded_gains_with_exact_qs() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let preset = json!({
        "graphical": 10,
        "filters": [
            { "type": "peaking", "freq_hz": 1000.0, "gain_db": -12.0 },
            { "type": "peaking", "freq_hz": 2000.0, "gain_db": -12.0 },
        ],
    });
    let r = t.post("/api/eq/convert", json!({ "preset": preset }));
    assert_eq!(r.status, 200, "{}", r.body);
    let out = r.json()["preset"].clone();
    assert!(out.get("graphical").is_none_or(|g| g.is_null()), "{out}");
    let filters = out["filters"].as_array().unwrap();
    assert!(filters.len() >= 2);
    let q = filters[0]["q"].as_f64().unwrap();
    for f in filters {
        assert_eq!(f["q"].as_f64().unwrap(), q);
        let g = f["gain_db"].as_f64().unwrap();
        assert_eq!((g * 100.0).round() / 100.0, g, "rounded to 0.01 dB: {g}");
    }
    // Compensation moves the section away from its slider.
    let at_1k = filters.iter().find(|f| f["freq_hz"] == 1000.0).unwrap();
    assert_ne!(at_1k["gain_db"].as_f64().unwrap(), -12.0);
    assert_eq!(t.get("/api/eq/convert").status, 405);
    assert_eq!(t.call("POST", "/api/eq/convert", "{").status, 400);
}

#[test]
fn eq_import_refuses_other_methods_and_bad_json() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    assert_eq!(t.get("/api/eq/import").status, 405);
    assert_eq!(t.call("POST", "/api/eq/import", "{").status, 400);
}

#[test]
fn eq_import_uses_the_draft_channel_positions() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let text = "Channel: SL\nFilter: ON PK Fc 1000 Hz Gain -2.0 dB Q 1.41\n";
    let r = t.post("/api/eq/import", json!({ "text": text }));
    assert!(
        !r.json()["errors"].as_array().unwrap().is_empty(),
        "{}",
        r.body
    );
    let r = t.put_draft(json!({
        "set": { "input.channel_positions": ["FL", "FR", "SL", "SR"] }
    }));
    assert_eq!(r.status, 200, "{}", r.body);
    let r = t.post("/api/eq/import", json!({ "text": text }));
    assert_eq!(r.status, 200, "{}", r.body);
    let r = r.json();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(r["preset"]["filters"][0]["channels"], json!(["SL"]));
}

#[test]
fn eq_setting_an_existing_preset_replaces_it_and_keeps_the_slots() {
    let (_dir, session) = eq_session(EQ_FILE);
    let t = T::new(session);
    let r = t.put_draft(json!({ "set": { "eq.presets.a": {
        "description": "old",
        "filters": [{ "type": "peaking", "freq_hz": 1000.0, "gain_db": 6.0, "q": 1.0 }],
    } } }));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        t.get("/api/draft").json()["values"]["eq"]["presets"]["a"]["description"],
        "old"
    );
    let new =
        json!({ "filters": [{ "type": "peaking", "freq_hz": 500.0, "gain_db": -3.0, "q": 2.0 }] });
    let r = t.put_draft(json!({ "set": { "eq.presets.a": new } }));
    assert_eq!(r.status, 200, "{}", r.body);
    let d = t.get("/api/draft").json();
    assert_eq!(d["values"]["eq"]["primary"], "a");
    let a = &d["values"]["eq"]["presets"]["a"];
    assert_eq!(a["filters"][0]["freq_hz"], 500.0);
    assert!(a["description"].is_null(), "{a}");
    assert_eq!(d["issues"], json!([]));
}

// ---- convolution ---------------------------------------------------------------------------

/// A mono 32-bit float WAV at `rate` holding `taps`.
fn wav_bytes(rate: u32, taps: &[f32]) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut out = std::io::Cursor::new(Vec::new());
    let mut w = hound::WavWriter::new(&mut out, spec).unwrap();
    for t in taps {
        w.write_sample(*t).unwrap();
    }
    w.finalize().unwrap();
    out.into_inner()
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

const CONV_FILE: &str = r#"schema_version = 1
[target]
format = "pcm"
pcm_rate_hz = 88200
[convolution]
enabled = true
preset = "room"
[convolution.presets.room]
file = "ir/room.wav"
"#;

/// A saved config with `ir/room.wav` (taps 0.5, 0.25 at 48 kHz) next to it.
fn conv_session() -> (tempfile::TempDir, Session) {
    let (dir, session) = eq_session(CONV_FILE);
    std::fs::create_dir(dir.path().join("ir")).unwrap();
    std::fs::write(
        dir.path().join("ir/room.wav"),
        wav_bytes(48_000, &[0.5, 0.25]),
    )
    .unwrap();
    (dir, session)
}

fn import_body(name: &str, bytes: &[u8], overwrite: bool) -> Value {
    json!({
        "name": name,
        "overwrite": overwrite,
        "files": [{ "file_name": "My Room.wav", "data_base64": b64(bytes) }],
    })
}

/// Where an import puts `bytes` as WAV: `ir/<stem>-<first 8 hex of its SHA-256>.wav`.
fn imported(stem: &str, bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("ir/{stem}-{}.wav", &hex[..8])
}

#[test]
fn convolution_response_reports_curves_files_peak_and_preamp() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    let r = t.get("/api/convolution/presets/room/response");
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    assert_eq!(v["error"], Value::Null, "{v}");
    assert_eq!(v["source_rate_hz"], 48_000);
    assert_eq!(v["freqs_hz"].as_array().unwrap().len(), 512);
    let channels = v["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0]["position"], "FL");
    // |H(10 Hz)| is almost |0.5 + 0.25| = 0.75, so -2.5 dB; the peak is at DC.
    let first = channels[0]["magnitude_db"][0].as_f64().unwrap();
    assert!((first - 20.0 * 0.75f64.log10()).abs() < 0.01, "{first}");
    assert_eq!(channels[0]["magnitude_db"].as_array().unwrap().len(), 512);
    let peak = v["peak_gain_db"].as_f64().unwrap();
    assert!((peak - 20.0 * 0.75f64.log10()).abs() < 0.05, "{peak}");
    assert_eq!(v["preamp_db"].as_f64().unwrap(), 0.0);
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert!(
        files[0].as_str().unwrap().ends_with(&format!(
            "{}/ir/room.wav",
            dir.path().display().to_string().trim_end_matches('/')
        )),
        "{files:?}"
    );
}

#[test]
fn convolution_response_gives_the_loader_error_as_data() {
    let (dir, session) = conv_session();
    std::fs::remove_file(dir.path().join("ir/room.wav")).unwrap();
    let t = T::new(session);
    let r = t.get("/api/convolution/presets/room/response");
    assert_eq!(r.status, 200);
    let v = r.json();
    let error = v["error"].as_str().unwrap();
    assert!(
        error.contains("room") && error.contains("room.wav"),
        "{error}"
    );
    assert_eq!(v["channels"], json!([]));
    assert_eq!(v["peak_gain_db"], Value::Null);
    assert_eq!(v["freqs_hz"].as_array().unwrap().len(), 512);
}

#[test]
fn convolution_response_needs_a_saved_config_for_relative_paths_only() {
    let t = T::new(new_session());
    let put = |file: &str| {
        let r = t.put_draft(json!({ "set": {
            "convolution.presets.room": { "file": file }
        }}));
        assert_eq!(r.status, 200, "{}", r.body);
    };
    put("ir/room.wav");
    let v = t.get("/api/convolution/presets/room/response").json();
    let error = v["error"].as_str().unwrap();
    assert!(
        error.contains("Save the config first, or use an absolute path"),
        "{error}"
    );

    let dir = tempfile::tempdir().unwrap();
    let abs = dir.path().join("abs.wav");
    std::fs::write(&abs, wav_bytes(44_100, &[1.0])).unwrap();
    put(abs.to_str().unwrap());
    let v = t.get("/api/convolution/presets/room/response").json();
    assert_eq!(v["error"], Value::Null, "{v}");
    assert_eq!(v["source_rate_hz"], 44_100);
}

#[test]
fn convolution_endpoints_refuse_unknown_presets_and_wrong_methods() {
    let (_dir, session) = conv_session();
    let t = T::new(session);
    assert_eq!(t.get("/api/convolution/presets/nope/response").status, 404);
    assert_eq!(
        t.post("/api/convolution/presets/room/response", json!({}))
            .status,
        405
    );
    assert_eq!(t.get("/api/convolution/import").status, 405);
}

#[test]
fn convolution_import_writes_files_and_the_draft_entry_with_pins() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    // Over the generic 1 MiB body limit: a 300k-tap IR is 1.2 MB, 1.6 MB as base64.
    let bytes = wav_bytes(
        192_000,
        &vec![0.0; 300_000]
            .into_iter()
            .chain([0.5])
            .collect::<Vec<f32>>(),
    );
    let r = t.post(
        "/api/convolution/import",
        import_body("hall", &bytes, false),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    let hall = imported("hall", &bytes);
    assert_eq!(v["written"], json!([hall]));
    assert_eq!(v["source_rate_hz"], 192_000);
    assert_eq!(std::fs::read(dir.path().join(&hall)).unwrap(), bytes);

    use sha2::{Digest, Sha256};
    let pin: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let d = t.get("/api/draft").json();
    let p = &d["values"]["convolution"]["presets"]["hall"];
    assert_eq!(p["file"], hall.as_str());
    assert_eq!(p["sha256"], pin.as_str());
    assert_eq!(p["description"], "My Room.wav");
    // Nothing is selected or enabled by an import.
    assert_eq!(d["values"]["convolution"]["preset"], "room");
    assert_eq!(d["issues"], json!([]));
    // The new entry loads through the plot endpoint with its pin.
    let plot = t.get("/api/convolution/presets/hall/response").json();
    assert_eq!(plot["error"], Value::Null, "{plot}");
    // The config file itself is untouched until the user saves.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        CONV_FILE
    );
}

#[test]
fn convolution_import_of_per_position_files_writes_a_channels_preset() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    let l = wav_bytes(48_000, &[1.0, 0.5]);
    let r_bytes = wav_bytes(48_000, &[0.5]);
    let r = t.post(
        "/api/convolution/import",
        json!({
            "name": "pair",
            "description": "left and right",
            "files": [
                { "position": "FL", "file_name": "l.wav", "data_base64": b64(&l) },
                { "position": "FR", "file_name": "r.wav", "data_base64": b64(&r_bytes) },
            ],
        }),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let (fl, fr) = (imported("pair-FL", &l), imported("pair-FR", &r_bytes));
    assert_eq!(r.json()["written"], json!([fl, fr]));
    assert_eq!(std::fs::read(dir.path().join(&fr)).unwrap(), r_bytes);
    let d = t.get("/api/draft").json();
    let p = &d["values"]["convolution"]["presets"]["pair"];
    assert_eq!(p["description"], "left and right");
    assert_eq!(p["channels"]["FL"]["file"], fl.as_str());
    assert_eq!(p["channels"]["FR"]["sha256"].as_str().unwrap().len(), 64);
    assert!(p.get("file").is_none(), "{p}");
}

#[test]
fn convolution_import_names_the_file_by_its_container() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    let mut flac = b"fLaC".to_vec();
    flac.extend_from_slice(&[0; 8]);
    // Not decodable, so refused, but only after the container was recognised (no WAV/FLAC
    // complaint) and before anything is written.
    let r = t.post("/api/convolution/import", import_body("f", &flac, false));
    assert_eq!(r.status, 422);
    assert!(
        !r.json()["error"]
            .as_str()
            .unwrap()
            .contains("not a WAV or FLAC"),
        "{}",
        r.body
    );
    let names: Vec<_> = std::fs::read_dir(dir.path().join("ir"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["room.wav"]);
}

#[test]
fn convolution_import_validates_before_writing_anything() {
    let dir = tempfile::tempdir().unwrap();
    let (_keep, session) = {
        let path = dir.path().join("config.toml");
        std::fs::write(&path, PCM_FILE).unwrap();
        (dir.path().to_path_buf(), Session::open(&path).unwrap())
    };
    let t = T::new(session);
    let before = t.get("/api/draft").json()["values"].clone();
    let truncated = {
        let mut b = wav_bytes(48_000, &[0.5; 64]);
        b.truncate(30);
        b
    };
    let two_ch = {
        let spec = hound::WavSpec {
            channels: 3,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut out = std::io::Cursor::new(Vec::new());
        let mut w = hound::WavWriter::new(&mut out, spec).unwrap();
        for _ in 0..9 {
            w.write_sample(0.1f32).unwrap();
        }
        w.finalize().unwrap();
        out.into_inner()
    };
    for (what, bytes) in [
        ("text", b"just some text".to_vec()),
        ("truncated", truncated),
        ("three channels for a stereo input", two_ch),
    ] {
        let r = t.post("/api/convolution/import", import_body("bad", &bytes, false));
        assert_eq!(r.status, 422, "{what}: {}", r.body);
    }
    let r = t.post(
        "/api/convolution/import",
        json!({"name": "bad", "files": [{"file_name": "x.wav", "data_base64": "***"}]}),
    );
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(!dir.path().join("ir").exists(), "nothing may be written");
    assert_eq!(t.get("/api/draft").json()["values"], before);
}

#[test]
fn convolution_import_refuses_to_overwrite_unless_confirmed() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    let first = wav_bytes(48_000, &[1.0]);
    let second = wav_bytes(48_000, &[0.5, 0.5]);
    assert_eq!(
        t.post("/api/convolution/import", import_body("x", &first, false))
            .status,
        200
    );
    let r = t.post("/api/convolution/import", import_body("x", &second, false));
    assert_eq!(r.status, 409, "{}", r.body);
    let v = r.json();
    assert_eq!(v["files"], json!([]));
    assert_eq!(v["preset"], true);
    assert!(!dir.path().join(imported("x", &second)).exists());
    // A file of the import's name with other content is refused too, and replaced when confirmed.
    let squatter = imported("y", &second);
    std::fs::write(dir.path().join(&squatter), b"not the upload").unwrap();
    let r = t.post("/api/convolution/import", import_body("y", &second, false));
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.json()["files"], json!([squatter]));
    assert_eq!(r.json()["preset"], false);
    let r = t.post("/api/convolution/import", import_body("y", &second, true));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(std::fs::read(dir.path().join(&squatter)).unwrap(), second);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("ir"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// Imported files take the config file's permissions (not the temp file's 0600), minus exec bits.
#[cfg(unix)]
#[test]
fn convolution_import_gives_files_the_config_files_mode() {
    use std::os::unix::fs::PermissionsExt;
    let mode_of = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    for (config_mode, expected) in [(0o640, 0o640), (0o755, 0o644)] {
        let (dir, session) = conv_session();
        std::fs::set_permissions(
            dir.path().join("config.toml"),
            std::fs::Permissions::from_mode(config_mode),
        )
        .unwrap();
        let t = T::new(session);
        let bytes = wav_bytes(48_000, &[1.0]);
        let r = t.post("/api/convolution/import", import_body("m", &bytes, false));
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(
            mode_of(&dir.path().join(imported("m", &bytes))),
            expected,
            "config mode {config_mode:o}"
        );
    }
}

/// Re-importing a saved preset with new content must not touch the file the saved config pins:
/// discarding the draft or restarting the daemon would otherwise fail on a `sha256` mismatch.
#[test]
fn convolution_reimport_keeps_the_file_the_saved_config_pins() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    let first = wav_bytes(48_000, &[1.0]);
    let second = wav_bytes(48_000, &[0.5, 0.5]);
    assert_eq!(
        t.post("/api/convolution/import", import_body("x", &first, false))
            .status,
        200
    );
    let saved = t.post("/api/save", json!({}));
    assert_eq!(saved.status, 200, "{}", saved.body);
    // A save ends the configurator; reopen it on the saved file.
    drop(t);
    let t = T::new(Session::open(&dir.path().join("config.toml")).unwrap());

    let r = t.post("/api/convolution/import", import_body("x", &second, true));
    assert_eq!(r.status, 200, "{}", r.body);
    let new = imported("x", &second);
    assert_eq!(r.json()["written"], json!([new]));
    let d = t.get("/api/draft").json();
    assert_eq!(
        d["values"]["convolution"]["presets"]["x"]["file"],
        new.as_str()
    );

    // The saved file still loads as the daemon would at startup, with the first IR.
    let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
    let settings = Settings::from_toml_str(&text).unwrap();
    let preset = &settings.convolution_config().presets["x"];
    let ir =
        audigma_settings::load_convolution("x", preset, &["FL", "FR"], Some(dir.path())).unwrap();
    assert_eq!(ir.channels, vec![vec![1.0]; 2]);

    // Importing the first content again reuses its file instead of writing it.
    let r = t.post("/api/convolution/import", import_body("x", &first, true));
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["written"], json!([]));
    assert_eq!(
        t.get("/api/draft").json()["values"]["convolution"]["presets"]["x"]["file"],
        imported("x", &first).as_str()
    );
}

#[test]
fn convolution_import_refuses_unsafe_names_and_positions() {
    let (dir, session) = conv_session();
    let t = T::new(session);
    let ok = wav_bytes(48_000, &[1.0]);
    for name in ["../evil", "a/b", "a.b", "off", "", &"n".repeat(33)] {
        let r = t.post("/api/convolution/import", import_body(name, &ok, false));
        assert_eq!(r.status, 422, "{name:?}: {}", r.body);
    }
    for position in ["../FL", "F/L", "XX", ""] {
        let r = t.post(
            "/api/convolution/import",
            json!({"name": "p", "files": [
                { "position": position, "file_name": "a.wav", "data_base64": b64(&ok) },
                { "position": "FR", "file_name": "b.wav", "data_base64": b64(&ok) },
            ]}),
        );
        assert_eq!(r.status, 422, "{position:?}: {}", r.body);
    }
    // A mix of positioned and unpositioned files, and a position given twice.
    for files in [
        json!([{ "file_name": "a.wav", "data_base64": b64(&ok) },
               { "position": "FR", "file_name": "b.wav", "data_base64": b64(&ok) }]),
        json!([{ "position": "FL", "file_name": "a.wav", "data_base64": b64(&ok) },
               { "position": "FL", "file_name": "b.wav", "data_base64": b64(&ok) }]),
    ] {
        let r = t.post(
            "/api/convolution/import",
            json!({"name": "p", "files": files}),
        );
        assert_eq!(r.status, 422, "{}", r.body);
    }
    let names: Vec<_> = std::fs::read_dir(dir.path().join("ir"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["room.wav"]);
    assert!(!dir.path().join("evil.wav").exists());
}

#[test]
fn convolution_import_needs_a_saved_config() {
    let t = T::new(new_session());
    let r = t.post(
        "/api/convolution/import",
        import_body("x", &wav_bytes(48_000, &[1.0]), false),
    );
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        r.json()["error"]
            .as_str()
            .unwrap()
            .contains("save the config first")
    );
}

#[test]
fn convolution_import_body_limit_is_for_authenticated_import_requests_only() {
    let (_dir, session) = conv_session();
    let t = T::new(session);
    // Only the headers are sent: an over-limit length is refused before any body is read.
    let declared = |path: &str, auth: Option<&str>, len: usize| {
        let mut s = TcpStream::connect(t.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut req = format!("POST {path} HTTP/1.1\r\nHost: {}\r\n", t.addr);
        if let Some(a) = auth {
            req.push_str(&format!("Authorization: {a}\r\n"));
        }
        req.push_str(&format!("Content-Length: {len}\r\n\r\n"));
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out.split(' ').nth(1).unwrap_or_default().to_string()
    };
    let over_generic = 2 * 1024 * 1024;
    let cap = audigma_configurator::web::convolution::IMPORT_BODY_LIMIT;
    assert_eq!(cap, 256 * 1024 * 1024);
    assert_eq!(
        declared("/api/eq/import", Some(&t.auth), over_generic),
        "413"
    );
    assert_eq!(
        declared("/api/convolution/import", None, over_generic),
        "413"
    );
    assert_eq!(
        declared("/api/convolution/import", Some("Bearer nope"), over_generic),
        "413"
    );
    // Even an authenticated import is refused from its declared length alone above the cap.
    assert_eq!(
        declared("/api/convolution/import", Some(&t.auth), cap + 1),
        "413"
    );
}

#[test]
fn convolution_import_refuses_an_ir_over_the_length_cap_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, PCM_FILE).unwrap();
    let t = T::new(Session::open(&path).unwrap());
    let before = t.get("/api/draft").json()["values"].clone();
    // 2.1 s at 48 kHz is over `max_ir_len` (2 s at the file's own rate).
    let long = wav_bytes(48_000, &vec![0.1; 100_800]);
    let r = t.post("/api/convolution/import", import_body("long", &long, false));
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        !dir.path().join("ir").exists(),
        "nothing may be written to ir/"
    );
    assert_eq!(t.get("/api/draft").json()["values"], before);
    // The cap itself (exactly 2 s) is accepted.
    let cap = wav_bytes(48_000, &vec![0.1; 96_000]);
    let r = t.post("/api/convolution/import", import_body("cap", &cap, false));
    assert_eq!(r.status, 200, "{}", r.body);
}
