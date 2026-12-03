//! Terminal frontend of `audigma configure`.
//!
//! [`App`] is the pure state machine and [`draw`] the pure renderer (both tested on a
//! `TestBackend`); [`run`] is the only part that owns the terminal and the worker threads.

pub mod app;
mod markdown;
mod view;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event};

use crate::live::ConfigDocument;

pub use app::{App, Effect, ListItem, LoadError, Mode, Popup, Screen};
pub use view::{MIN_HEIGHT, MIN_WIDTH, draw, help_lines};

use crate::assist::benchmark::{self, BenchmarkHandle, BenchmarkRequest};
use crate::assist::probe::{ProbeReport, probe_all};

/// Runs the form until the user quits. Restores the terminal on return and on panic.
pub fn run(app: &mut App) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> io::Result<()> {
    let mut probe_rx: Option<Receiver<ProbeReport>> = None;
    let mut bench: Option<BenchmarkHandle> = None;
    // A live form follows the daemon: documents arrive when someone else changes its configuration.
    let (stop_watch, daemon_rx) = watch_daemon(app);
    let _stop = StopOnDrop(stop_watch);
    loop {
        terminal.draw(|f| draw(f, app))?;
        if app.quit {
            if let Some(b) = bench.take() {
                b.cancel();
                let _ = b.wait();
            }
            return Ok(());
        }
        let mut effects = Vec::new();
        if event::poll(app.poll_timeout(Instant::now()))?
            && let Event::Key(key) = event::read()?
        {
            effects.extend(app.handle_key(key));
        }
        app.tick(Instant::now());
        if let Some(rx) = &daemon_rx {
            while let Ok(doc) = rx.try_recv() {
                app.on_daemon_change(doc);
            }
        }
        perform(effects, &mut probe_rx, &mut bench);
        if let Some(rx) = &probe_rx
            && let Ok(report) = rx.try_recv()
        {
            app.on_probe(report);
            probe_rx = None;
        }
        if let Some(b) = &bench {
            let mut finished = false;
            let mut effects = Vec::new();
            while let Ok(ev) = b.events.try_recv() {
                finished |= !matches!(ev, benchmark::BenchmarkEvent::Progress { .. });
                effects.extend(app.on_bench(ev));
            }
            if finished && let Some(b) = bench.take() {
                let _ = b.wait();
            }
            perform(effects, &mut probe_rx, &mut bench);
        }
    }
}

/// Sets the flag when dropped, so the watcher thread ends after its current wait.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// How long the watcher's request waits for a change before asking again, and how long it pauses
/// after an answer that failed.
const WATCH_WAIT: Duration = Duration::from_secs(5);

/// For a live form: a thread that long-polls the daemon ([`crate::live::LiveLink::wait`]) and
/// sends every document that arrives with a new revision. The first wait answers at once with the
/// current document, which the app already has. Errors are not reported here: a daemon that
/// stops answering is the apply's to tell. The flag ends the thread.
fn watch_daemon(app: &App) -> (Arc<AtomicBool>, Option<Receiver<ConfigDocument>>) {
    let stop = Arc::new(AtomicBool::new(false));
    let Some(link) = app.live_link() else {
        return (stop, None);
    };
    let (tx, rx) = channel();
    let flag = Arc::clone(&stop);
    std::thread::spawn(move || {
        // Revisions start at 1, so the first wait answers at once.
        let mut seen = 0;
        while !flag.load(Ordering::Relaxed) {
            match link.wait(seen, WATCH_WAIT) {
                Ok(Some(doc)) => {
                    seen = doc.revision;
                    if tx.send(doc).is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(_) => std::thread::sleep(WATCH_WAIT),
            }
        }
    });
    (stop, Some(rx))
}

/// Runs the work the app asked for.
fn perform(
    effects: Vec<Effect>,
    probe_rx: &mut Option<Receiver<ProbeReport>>,
    bench: &mut Option<BenchmarkHandle>,
) {
    for effect in effects {
        match effect {
            Effect::Probe => {
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    let _ = tx.send(probe_all());
                });
                *probe_rx = Some(rx);
            }
            Effect::StartBenchmark(settings) => {
                *bench = Some(benchmark::start(BenchmarkRequest::new(*settings)));
            }
            Effect::CancelBenchmark => {
                if let Some(b) = bench {
                    b.cancel();
                }
            }
        }
    }
}
