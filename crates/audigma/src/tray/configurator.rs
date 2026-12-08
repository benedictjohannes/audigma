//! The web configurator the tray starts (`Design.md` §7).
//!
//! It is a child process of the same build (`/proc/self/exe configure web --live --json`), so
//! no configurator code, HTTP listener or thread runs in the daemon. The tray keeps its URL
//! and a second click reopens that page instead of starting another editor.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};

use crate::commands::configure::open_browser;

/// Opens `url` in the browser and reports a failure as an event; the URL is already in the
/// `configurator_started` event.
fn open_page(url: &str) {
    let failed = |reason: &str| {
        tracing::warn!(
            target: "audigma::daemon",
            event = "configurator_open_failed",
            reason = %reason,
            "the browser could not be opened; use the url of the configurator_started event"
        );
    };
    match open_browser(url) {
        Err(reason) => failed(&reason),
        // xdg-open exits when it has handed the page over; a non-zero status is its failure.
        Ok(mut child) => {
            std::thread::spawn(move || match child.wait() {
                Ok(status) if !status.success() => {
                    failed(&format!("xdg-open exited with {status}"))
                }
                Ok(_) => {}
                Err(e) => failed(&format!("xdg-open: {e}")),
            });
        }
    }
}

enum Slot {
    Idle,
    /// Spawned; the child has not printed its URL yet.
    Starting,
    Running {
        pid: u32,
        url: String,
    },
}

pub(crate) struct Configurator {
    instance: String,
    slot: Mutex<Slot>,
}

impl Configurator {
    pub(crate) fn new(instance: &str) -> Self {
        Self {
            instance: instance.to_string(),
            slot: Mutex::new(Slot::Idle),
        }
    }

    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens the editor's page, starting the editor when none runs. Blocks until the page is
    /// opened or the editor ends, so it runs on a worker thread, never the tray's.
    pub(crate) fn open(&self) {
        {
            let mut slot = self.slot();
            match &*slot {
                Slot::Running { url, .. } => {
                    open_page(url);
                    return;
                }
                Slot::Starting => return,
                Slot::Idle => *slot = Slot::Starting,
            }
        }
        let outcome = self.run();
        *self.slot() = Slot::Idle;
        if let Err(e) = outcome {
            tracing::warn!(
                target: "audigma::daemon",
                event = "tray_action_failed",
                action = "configure",
                error = %e,
                "the web configurator could not be started"
            );
        }
    }

    /// Runs one editor from spawn to exit.
    ///
    /// The child's stdout is a stream of JSON lines (`ready`, then `ended`) and its stderr
    /// carries only failures (a startup error, a panic). Both are read here and re-emitted as
    /// events in the daemon's own log format; nothing is passed through as raw text, so the
    /// log stays one JSON object per line.
    fn run(&self) -> Result<(), String> {
        let mut child = Command::new("/proc/self/exe")
            .args(["configure", "web", "--live", "--json", "-i", &self.instance])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start the configurator: {e}"))?;
        let stdout = child.stdout.take().ok_or("no configurator output")?;
        let stderr = child.stderr.take().ok_or("no configurator output")?;
        // Drained on its own thread: a full pipe would block the editor.
        let stderr_thread = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                tracing::warn!(
                    target: "audigma::daemon",
                    event = "configurator_stderr",
                    line = %line,
                    "the web configurator reported a problem"
                );
            }
        });

        let mut ended: Option<serde_json::Value> = None;
        let mut ready = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            match msg.get("event").and_then(|e| e.as_str()) {
                Some("ready") if !ready => {
                    let Some(url) = msg.get("url").and_then(|u| u.as_str()) else {
                        continue;
                    };
                    ready = true;
                    *self.slot() = Slot::Running {
                        pid: child.id(),
                        url: url.to_string(),
                    };
                    // The URL carries the access token and is logged on purpose: it is the
                    // fallback when the browser could not be opened.
                    tracing::info!(
                        target: "audigma::daemon",
                        event = "configurator_started",
                        instance = %self.instance,
                        url = %url,
                        addr = msg.get("addr").and_then(|a| a.as_str()).unwrap_or(""),
                        pid = child.id(),
                        "web configurator started"
                    );
                    open_page(url);
                }
                Some("ended") => ended = Some(msg),
                _ => {}
            }
        }
        // Reaps the child; it ends on quit, on save, or when the daemon stops answering.
        let status = child.wait().map_err(|e| e.to_string());
        let _ = stderr_thread.join();
        let status = status?;
        if !ready {
            return Err(format!(
                "the configurator exited before it was ready ({status})"
            ));
        }
        let field = |name: &str| {
            ended
                .as_ref()
                .and_then(|m| m.get(name)?.as_str().map(str::to_string))
        };
        tracing::info!(
            target: "audigma::daemon",
            event = "configurator_ended",
            instance = %self.instance,
            reason = field("reason").as_deref().unwrap_or("unknown"),
            path = field("path").as_deref().unwrap_or(""),
            status = %status,
            "web configurator ended"
        );
        Ok(())
    }

    /// Ends the editor with the tray (the daemon is exiting; what was applied is not lost, the
    /// daemon holds it).
    pub(crate) fn close(&self) {
        if let Slot::Running { pid, .. } = &*self.slot() {
            // SAFETY: plain signal to a child we spawned and have not yet reaped (its slot is
            // cleared only after `wait` returns).
            unsafe { libc::kill(*pid as libc::pid_t, libc::SIGTERM) };
        }
    }
}
