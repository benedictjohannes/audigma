//! The web configurator the tray starts (`Design.md` §7).
//!
//! It is a child process of the same build (`/proc/self/exe configure web --live --json`), so
//! no configurator code, HTTP listener or thread runs in the daemon. The tray keeps its URL
//! and a second click reopens that page instead of starting another editor.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};

use crate::commands::configure::open_browser;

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
                    open_browser(url);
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
    fn run(&self) -> Result<(), String> {
        let mut child = Command::new("/proc/self/exe")
            .args(["configure", "web", "--live", "--json", "-i", &self.instance])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // The editor's own messages (why it could not start, why it ended) go to the
            // daemon's stderr.
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("cannot start the configurator: {e}"))?;
        let stdout = child.stdout.take().ok_or("no configurator output")?;
        let mut line = String::new();
        let read = BufReader::new(stdout).read_line(&mut line);
        let url = read
            .ok()
            .and_then(|_| serde_json::from_str::<serde_json::Value>(&line).ok())
            .and_then(|v| v.get("url")?.as_str().map(str::to_string));
        let Some(url) = url else {
            let status = child.wait().map_err(|e| e.to_string())?;
            return Err(format!(
                "the configurator exited before it was ready ({status})"
            ));
        };
        *self.slot() = Slot::Running {
            pid: child.id(),
            url: url.clone(),
        };
        open_browser(&url);
        // Reaps the child; it ends on quit, on save, or when the daemon stops answering.
        child.wait().map(|_| ()).map_err(|e| e.to_string())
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
