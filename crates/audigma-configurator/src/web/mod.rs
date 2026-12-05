//! Web frontend of `audigma configure`: a one-shot localhost server with a JSON API.
//!
//! The server owns one [`Session`] (draft, guided flow, probe, benchmark) and answers
//! [`api::handle`]. It binds `127.0.0.1` on a random port by default, requires a random token on
//! every request and exits after a save, an explicit quit or an idle timeout. There is no `Host`
//! allowlist and no CORS: the token is the access control, and a request with
//! an `Origin` must come from the page's own origin.
//!
//! Tests build a [`Server`] with a fake [`Backend`] and talk to it over a socket, or call
//! [`api::handle`] directly.

pub mod api;
pub mod convolution;
pub mod eq;
mod http;
pub mod jobs;
pub mod live;
pub mod session;

use std::io::Read;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use audigma_io::{AlsaProbeReport, PipeWireProbeReport};
use audigma_settings::Settings;
use serde_json::Value;

pub use http::{Body, Request, Response};
pub use session::{PreviewResponse, SaveResponse, Session};

use crate::assist::benchmark::{self, BenchmarkHandle, BenchmarkRequest};
use crate::live::{ConfigError, LiveLink};
use jobs::Job;

/// The side effects the server needs: probing the machine and running benchmarks. The real
/// implementation is [`SystemBackend`]; tests substitute fakes.
pub trait Backend: Send + Sync + 'static {
    fn probe_alsa(&self) -> Result<AlsaProbeReport, String>;
    fn probe_pipewire(&self) -> Result<PipeWireProbeReport, String>;
    fn start_benchmark(&self, settings: Settings) -> BenchmarkHandle;
}

/// Probes the real machine and benchmarks at full size.
pub struct SystemBackend;

impl Backend for SystemBackend {
    fn probe_alsa(&self) -> Result<AlsaProbeReport, String> {
        crate::assist::probe::probe_alsa()
    }
    fn probe_pipewire(&self) -> Result<PipeWireProbeReport, String> {
        crate::assist::probe::probe_pipewire()
    }
    fn start_benchmark(&self, settings: Settings) -> BenchmarkHandle {
        benchmark::start(BenchmarkRequest::new(settings))
    }
}

/// Why the server stopped.
#[derive(Debug, Clone)]
pub enum EndReason {
    /// The configuration was written.
    Saved(SaveResponse),
    /// A live configurator applied the draft to the daemon and saved its config file.
    AppliedAndSaved(crate::live::SaveOutcome),
    Quit,
    Idle,
    /// A live session's daemon stopped answering.
    DaemonGone,
}

pub struct ServeOptions {
    pub bind: SocketAddr,
    /// Stop after this long without a request or a running benchmark.
    pub idle_timeout: Option<Duration>,
    /// How often a live session asks its daemon whether it is still there.
    pub liveness: Duration,
    /// How long a live session waits after the first edit since its last apply before it applies
    /// again (see [`crate::live::AUTO_APPLY_DELAY`]).
    pub auto_apply_delay: Duration,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            idle_timeout: Some(Duration::from_secs(30 * 60)),
            liveness: Duration::from_secs(5),
            auto_apply_delay: crate::live::AUTO_APPLY_DELAY,
        }
    }
}

/// State shared by the connection threads.
pub struct Shared {
    session: Arc<Mutex<Session>>,
    pub(crate) backend: Arc<dyn Backend>,
    pub(crate) token: String,
    pub(crate) cookie_name: String,
    pub(crate) meta: Value,
    pub(crate) next_job: AtomicU64,
    jobs: Mutex<Vec<Arc<Job>>>,
    end: Mutex<Option<EndReason>>,
    shutdown: AtomicBool,
    last_activity: Mutex<Instant>,
}

impl Shared {
    pub(crate) fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().expect("session")
    }

    pub(crate) fn touch(&self) {
        *self.last_activity.lock().expect("activity") = Instant::now();
    }

    pub(crate) fn add_job(&self, job: Arc<Job>) {
        let mut jobs = self.jobs.lock().expect("jobs");
        jobs.push(job);
        let excess = jobs.len().saturating_sub(8);
        jobs.drain(..excess);
    }

    pub(crate) fn job(&self, id: u64) -> Option<Arc<Job>> {
        self.jobs
            .lock()
            .expect("jobs")
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    /// Records why the server stops (the first reason wins).
    pub(crate) fn finish(&self, reason: EndReason) {
        self.end.lock().expect("end").get_or_insert(reason);
    }
}

/// A running server.
pub struct Server {
    pub addr: SocketAddr,
    pub token: String,
    shared: Arc<Shared>,
    accept: std::thread::JoinHandle<()>,
}

/// 24 random bytes from the kernel, hex encoded.
fn random_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

const MAX_CONNECTIONS: usize = 64;

impl Server {
    pub fn start(
        session: Session,
        backend: Arc<dyn Backend>,
        opts: &ServeOptions,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(opts.bind)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let token = random_token()?;
        let meta = crate::schema::meta_json();
        let mut session = session;
        session.set_auto_delay(opts.auto_apply_delay);
        let link = session.live_link();
        let shared = Arc::new(Shared {
            session: Arc::new(Mutex::new(session)),
            backend,
            token: token.clone(),
            cookie_name: format!("audigma_token_{}", addr.port()),
            meta,
            next_job: AtomicU64::new(1),
            jobs: Mutex::new(Vec::new()),
            end: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            last_activity: Mutex::new(Instant::now()),
        });
        let sh = Arc::clone(&shared);
        if let Some(link) = link {
            let auto_sh = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("audigma-web-auto".into())
                .spawn(move || auto_apply_due(&auto_sh))?;
            let (watch_sh, every) = (Arc::clone(&shared), opts.liveness);
            std::thread::Builder::new()
                .name("audigma-web-live".into())
                .spawn(move || watch_daemon(&link, &watch_sh, every))?;
        }
        let idle = opts.idle_timeout;
        let accept = std::thread::Builder::new()
            .name("audigma-web".into())
            .spawn(move || accept_loop(&listener, &sh, idle))?;
        Ok(Self {
            addr,
            token,
            shared,
            accept,
        })
    }

    /// The URL to open: the token is traded for a cookie on the first visit.
    pub fn url(&self) -> String {
        format!("http://{}/?token={}", self.addr, self.token)
    }

    /// Blocks until the server stops.
    pub fn wait(self) -> EndReason {
        let _ = self.accept.join();
        self.shared
            .end
            .lock()
            .expect("end")
            .take()
            .unwrap_or(EndReason::Quit)
    }

    /// Asks the server to stop (as `POST /api/quit` does).
    pub fn stop(&self) {
        self.shared.finish(EndReason::Quit);
        self.shared.shutdown.store(true, Ordering::Relaxed);
    }
}

fn accept_loop(listener: &TcpListener, sh: &Arc<Shared>, idle: Option<Duration>) {
    let live = Arc::new(AtomicUsize::new(0));
    while !sh.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if live.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    drop(stream);
                    continue;
                }
                live.fetch_add(1, Ordering::Relaxed);
                let (conn_sh, conn_live) = (Arc::clone(sh), Arc::clone(&live));
                let spawned = std::thread::Builder::new()
                    .name("audigma-web-conn".into())
                    .spawn(move || {
                        serve_connection(stream, &conn_sh);
                        conn_live.fetch_sub(1, Ordering::Relaxed);
                    });
                if spawned.is_err() {
                    live.fetch_sub(1, Ordering::Relaxed);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
        if let Some(limit) = idle {
            let quiet = sh.last_activity.lock().expect("activity").elapsed() > limit;
            if quiet && !sh.session().busy {
                sh.finish(EndReason::Idle);
                sh.shutdown.store(true, Ordering::Relaxed);
            }
        }
    }
    // Stop a running benchmark and give it a moment to wind down.
    for job in sh.jobs.lock().expect("jobs").iter() {
        job.cancel();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while sh.session().busy && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Runs a live session's waiting automatic apply when it falls due. A thread of its own: its
/// period is much shorter than the daemon check's, and the daemon check must not hold the
/// session lock.
fn auto_apply_due(sh: &Arc<Shared>) {
    while !sh.shutdown.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(20));
        sh.session().live_auto_due(Instant::now());
    }
}

/// Consecutive failed waits after which a live session's daemon counts as gone.
const DAEMON_MISSES: u32 = 3;

/// Follows the daemon behind a live session with [`LiveLink::wait`] and ends the server once it
/// has failed [`DAEMON_MISSES`] times in a row. An editor that outlives its daemon could only
/// show errors, and with no idle timeout nothing else would end it.
///
/// A wait returns when the daemon's revision changes, after `every` with no change, or at once
/// when the connection breaks, so a daemon that dies is noticed without waiting out `every`. A
/// failed wait is retried after `every`, which is also the time a daemon that restarts gets.
/// Answers of any other kind (a refused request) prove the daemon is there.
fn watch_daemon(link: &Arc<dyn LiveLink>, sh: &Arc<Shared>, every: Duration) {
    let mut misses = 0;
    // Revisions start at 1, so the first wait answers at once with the current one.
    let mut seen = 0;
    while !sh.shutdown.load(Ordering::Relaxed) {
        match link.wait(seen, every) {
            Ok(Some(doc)) => {
                seen = doc.revision;
                misses = 0;
                sh.session().live_daemon_changed(doc);
            }
            Ok(None) => misses = 0,
            Err(ConfigError::Unreachable(_) | ConfigError::BuildMismatch) => {
                misses += 1;
                if misses >= DAEMON_MISSES {
                    sh.finish(EndReason::DaemonGone);
                    sh.shutdown.store(true, Ordering::Relaxed);
                    return;
                }
                let due = Instant::now() + every;
                while Instant::now() < due && !sh.shutdown.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Err(_) => misses = 0,
        }
    }
}

fn serve_connection(mut stream: TcpStream, sh: &Arc<Shared>) {
    let _ = stream.set_nonblocking(false);
    let big = (
        "POST",
        convolution::IMPORT_PATH,
        convolution::IMPORT_BODY_LIMIT,
    );
    let resp = match http::read_request(&mut stream, Some(big), |r| api::token_matches(sh, r)) {
        Ok(req) => api::handle(sh, &req),
        Err(http::ReadError::Closed | http::ReadError::Io) => return,
        Err(http::ReadError::TooLarge) => {
            Response::json(413, &session::ApiError::new("the request is too large"))
        }
        Err(http::ReadError::Bad(why)) => Response::json(400, &session::ApiError::new(why)),
    };
    let _ = http::write_response(&mut stream, &resp);
    if resp.then_shutdown {
        sh.shutdown.store(true, Ordering::Relaxed);
    }
}

/// `true` when `addr` is not a loopback address (the caller warns about plain HTTP).
pub fn is_exposed(addr: &SocketAddr) -> bool {
    !addr.ip().is_loopback()
}
