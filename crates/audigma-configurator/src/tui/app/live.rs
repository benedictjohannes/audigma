//! The form attached to a running daemon (`audigma configure tui --live`): auto-apply, the
//! Apply page and the conflict page. The bookkeeping and the policy (what auto-apply holds, how
//! a conflict resolves) are [`LiveEditor`]'s; this module only keeps the state the screens show,
//! like the web `Session` does. Calls to the daemon are synchronous: the screen waits for the
//! answer.

use std::sync::Arc;
use std::time::{Duration, Instant};

use audigma_settings::{ApplyTier, Change};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

use super::{App, Screen};
use crate::live::{
    ApplyFailure, ApplyReport, AutoOutcome, ConfigDocument, ConfigError, Conflict, DaemonChange,
    LiveEditor, LiveLink, Resolution, SaveOutcome,
};

/// What the last automatic or explicit apply left to say.
#[derive(Debug, Clone)]
pub enum Last {
    Applied(ApplyReport),
    /// The daemon refused; nothing changed and the next edit tries again.
    Skipped(ConfigError),
}

/// The live session's state next to the draft.
pub struct LiveState {
    editor: LiveEditor,
    /// Which daemon this is, for the header.
    pub label: String,
    pub auto: bool,
    pub last: Option<Last>,
    pub conflict: Option<Conflict>,
    /// The Apply page's dry run of the draft.
    pub preview: Option<ApplyReport>,
    /// An explicit apply done from the Apply page, for it to report.
    pub applied: Option<ApplyReport>,
    /// Why the last apply, dry run or resolution did not happen.
    pub error: Option<String>,
    /// The conflict page's cursor: 0 merge, 1 overwrite, 2 discard.
    pub sel: usize,
    /// Write the daemon's config file after a merge or an overwrite.
    pub save_after: bool,
    /// Set when the session ended with Apply & Save.
    pub saved: Option<SaveOutcome>,
}

impl LiveState {
    /// What the daemon reported when the editor loaded it, kept current across applies.
    pub fn info(&self) -> &ConfigDocument {
        self.editor.info()
    }
}

/// How a key takes effect in a running daemon, in the words `audigma config apply` uses.
pub fn effect(tier: ApplyTier) -> &'static str {
    match tier {
        ApplyTier::Live => "applies live",
        ApplyTier::Rebuild => "short gap, devices kept",
        ApplyTier::Session => "devices reopened",
        ApplyTier::Restart => "saved only: needs restart",
        ApplyTier::None => "not used by the daemon",
    }
}

/// What an apply as a whole costs.
pub fn report_effect(r: &ApplyReport) -> String {
    match r.applied {
        None => "nothing that runs changes".into(),
        Some(t) if r.deferred => format!("{}, once the daemon resumes", effect(t)),
        Some(t) => effect(t).into(),
    }
}

/// `a, b, c and 2 more`: up to three keys, then the count of the rest.
pub fn key_list<S: AsRef<str>>(keys: &[S]) -> String {
    let shown: Vec<&str> = keys.iter().take(3).map(AsRef::as_ref).collect();
    match keys.len().saturating_sub(3) {
        0 => shown.join(", "),
        rest => format!("{} and {rest} more", shown.join(", ")),
    }
}

impl App {
    /// Opens the form on the running configuration of the daemon behind `link`. `label` names
    /// the daemon in the header.
    pub fn open_live(link: Arc<dyn LiveLink>, label: &str) -> Result<Self, ConfigError> {
        let (editor, draft) = LiveEditor::connect(link)?;
        let path = editor.info().config_path.clone();
        let mut app = Self::with_draft(&path, draft, false);
        app.live = Some(Box::new(LiveState {
            editor,
            label: label.to_string(),
            auto: true,
            last: None,
            conflict: None,
            preview: None,
            applied: None,
            error: None,
            sel: 0,
            save_after: false,
            saved: None,
        }));
        Ok(app)
    }

    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// Changes auto-apply keeps in the draft for an explicit Apply.
    pub fn live_held(&self) -> Vec<Change> {
        match &self.live {
            Some(l) if l.auto => l.editor.held(&self.draft),
            _ => Vec::new(),
        }
    }

    /// Quitting would lose something: the draft differs from what the daemon runs.
    pub fn live_unapplied(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| l.editor.unapplied(&self.draft))
    }

    /// The applied configuration differs from the daemon's config file.
    pub fn live_unsaved(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| l.editor.info().file.state() == audigma_engine::ConfigState::Unsaved)
    }

    /// Asks the daemon again how its config file compares, for the pages that show it: the
    /// file may have been saved from elsewhere without a revision change.
    pub(super) fn live_sync(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.editor.refresh();
        }
    }

    /// The transport of a live session, for the event loop's watcher thread.
    pub fn live_link(&self) -> Option<Arc<dyn LiveLink>> {
        self.live.as_ref().map(|l| l.editor.link())
    }

    /// Takes in the daemon's document after someone else changed its configuration (the tray,
    /// `audigma set`, another editor), see [`LiveEditor::daemon_changed`]. The event loop calls
    /// it for every document its watcher reports.
    pub fn on_daemon_change(&mut self, doc: ConfigDocument) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        match live.editor.daemon_changed(&mut self.draft, doc) {
            DaemonChange::Unchanged => {}
            DaemonChange::Reloaded { changes } => {
                live.conflict = None;
                live.last = None;
                let keys: Vec<&str> = changes.iter().map(|c| c.key.as_str()).collect();
                self.notice = Some(format!(
                    "The daemon's configuration changed ({}); the form shows it.",
                    key_list(&keys)
                ));
                // The draft was replaced.
                self.refresh();
                self.clamp();
                if self.screen == Screen::Apply {
                    self.live_preview();
                }
            }
            DaemonChange::Conflict(c) => {
                live.last = None;
                live.conflict = Some(*c);
                self.notice = Some(
                    "The daemon's configuration changed and conflicts with your edits: press c."
                        .into(),
                );
                if self.screen == Screen::Apply {
                    self.open_conflict();
                }
            }
        }
    }

    /// Where the session's Apply & Save wrote, when it did.
    pub fn live_saved(&self) -> Option<&SaveOutcome> {
        self.live.as_ref()?.saved.as_ref()
    }

    /// Sets how long auto-apply waits after an edit before it applies (no-op offline).
    pub fn set_auto_apply_delay(&mut self, delay: Duration) {
        if let Some(live) = self.live.as_mut() {
            live.editor.set_auto_delay(delay);
        }
    }

    /// Runs the waiting automatic apply once it is due. The event loop calls it every pass.
    pub fn tick(&mut self, now: Instant) {
        let Some(live) = self.live.as_mut().filter(|l| l.auto) else {
            return;
        };
        let outcome = live.editor.auto_due(&self.draft, now);
        self.live_outcome(outcome);
    }

    /// How long the event loop may wait for a key: 80 ms, less when an apply is due sooner.
    pub fn poll_timeout(&self, now: Instant) -> Duration {
        const IDLE: Duration = Duration::from_millis(80);
        match self.live.as_ref().and_then(|l| l.editor.auto_deadline()) {
            Some(due) => IDLE.min(due.saturating_duration_since(now)),
            None => IDLE,
        }
    }

    /// After an accepted edit: a stored conflict is stale, and with auto-apply on the edit goes
    /// to the daemon (`session`-tier changes are held).
    pub(super) fn live_edited(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        live.conflict = None;
        if !live.auto {
            return;
        }
        let outcome = live.editor.auto_edited(&self.draft, Instant::now());
        self.live_outcome(outcome);
    }

    /// Stores what an automatic apply did, if one ran.
    fn live_outcome(&mut self, outcome: Option<AutoOutcome>) {
        let (Some(live), Some(outcome)) = (self.live.as_mut(), outcome) else {
            return;
        };
        match outcome {
            AutoOutcome::Idle => live.last = None,
            AutoOutcome::Applied(report) => live.last = Some(Last::Applied(report)),
            AutoOutcome::Refused(e) => live.last = Some(Last::Skipped(e)),
            AutoOutcome::Conflict(c) => {
                live.last = None;
                live.conflict = Some(*c);
            }
        }
    }

    /// Runs the waiting automatic apply now (before auto-apply goes off, or Quit).
    pub(super) fn live_flush(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let outcome = live.editor.auto_flush(&self.draft);
        self.live_outcome(outcome);
    }

    fn live_toggle(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        if live.auto {
            self.live_flush();
        }
        let Some(live) = self.live.as_mut() else {
            return;
        };
        live.auto = !live.auto;
        live.last = None;
        if live.auto {
            live.conflict = None;
            let outcome = live.editor.auto_apply(&self.draft);
            self.live_outcome(Some(outcome));
        }
    }

    // ---- keys ---------------------------------------------------------------------------

    /// Keys of the form that only exist when attached to a daemon. `false`: not handled.
    pub(super) fn live_form_key(&mut self, code: KeyCode) -> bool {
        if self.live.is_none() {
            return false;
        }
        match code {
            KeyCode::Char('t') => self.live_toggle(),
            KeyCode::Char('A') => self.open_apply(),
            KeyCode::Char('c') => {
                if self.live.as_ref().is_some_and(|l| l.conflict.is_some()) {
                    self.open_conflict();
                } else {
                    self.notice = Some("There is no conflict.".into());
                }
            }
            // Save: with nothing waiting the file is written at once, else Apply decides.
            KeyCode::Char('s') => {
                if self.live_unapplied() {
                    self.open_apply();
                } else {
                    self.live_apply(true);
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn apply_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.screen = Screen::Form,
            KeyCode::Char('q') => {
                self.request_quit();
            }
            KeyCode::Enter | KeyCode::Char('a') => {
                if self
                    .live
                    .as_ref()
                    .and_then(|l| l.preview.as_ref())
                    .is_some_and(|p| !p.changes.is_empty())
                {
                    self.live_apply(false);
                } else {
                    self.notice = Some("Nothing to apply.".into());
                }
            }
            KeyCode::Char('s') => self.live_apply(true),
            _ => {}
        }
    }

    pub(super) fn conflict_key(&mut self, key: KeyEvent) {
        let Some(live) = self.live.as_mut() else {
            self.screen = Screen::Form;
            return;
        };
        let sel = live.sel;
        match key.code {
            KeyCode::Esc => self.screen = Screen::Form,
            KeyCode::Char('q') => {
                self.request_quit();
            }
            KeyCode::Up | KeyCode::Char('k') => live.sel = live.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => live.sel = (live.sel + 1).min(2),
            KeyCode::Char('w') => live.save_after = !live.save_after,
            KeyCode::Char('m') => self.live_resolve(Resolution::Merge),
            KeyCode::Char('o') => self.live_resolve(Resolution::Overwrite),
            KeyCode::Char('d') => self.live_resolve(Resolution::Discard),
            KeyCode::Enter => self.live_resolve(match sel {
                0 => Resolution::Merge,
                1 => Resolution::Overwrite,
                _ => Resolution::Discard,
            }),
            _ => {}
        }
    }

    // ---- pages --------------------------------------------------------------------------

    fn open_conflict(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.sel = 0;
            live.error = None;
            self.screen = Screen::Conflict;
        }
    }

    pub(super) fn open_apply(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        live.error = None;
        live.editor.refresh();
        live.applied = None;
        if live.conflict.is_some() {
            self.open_conflict();
            return;
        }
        self.screen = Screen::Apply;
        self.live_preview();
    }

    /// The Apply page's dry run. A stale revision turns into the conflict page.
    fn live_preview(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        live.preview = None;
        if self.draft.has_errors() {
            live.error = Some("Fix the errors before applying; see the review page (r).".into());
            return;
        }
        match live.editor.dry_run(&self.draft) {
            Ok(report) => live.preview = Some(report),
            Err(ApplyFailure::Conflict(c)) => {
                live.conflict = Some(*c);
                self.open_conflict();
            }
            Err(ApplyFailure::Refused(e) | ApplyFailure::NotSaved(e)) => {
                live.error = Some(e.to_string());
            }
        }
    }

    /// Applies the draft; with `save` also writes the daemon's config file and ends the session.
    fn live_apply(&mut self, save: bool) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        live.error = None;
        live.applied = None;
        live.last = None;
        if self.draft.has_errors() {
            live.error = Some("Fix the errors before applying; see the review page (r).".into());
            self.notice = live.error.clone();
            return;
        }
        let failure = match live.editor.apply(&self.draft, save) {
            Ok(done) => {
                if !done.report.changes.is_empty() {
                    live.last = Some(Last::Applied(done.report.clone()));
                }
                if let Some(saved) = done.saved {
                    live.saved = Some(saved);
                    self.quit = true;
                } else {
                    live.applied = Some(done.report);
                    self.live_preview();
                }
                return;
            }
            Err(f) => f,
        };
        match failure {
            ApplyFailure::Conflict(c) => {
                live.conflict = Some(*c);
                self.open_conflict();
            }
            ApplyFailure::Refused(e) => self.fail(e.to_string()),
            ApplyFailure::NotSaved(e) => {
                self.fail(format!("Applied, but the file was not written: {e}"));
                self.live_preview();
            }
        }
    }

    /// Leaves the stored conflict.
    fn live_resolve(&mut self, how: Resolution) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let Some(conflict) = live.conflict.take() else {
            self.screen = Screen::Form;
            return;
        };
        live.error = None;
        live.applied = None;
        live.last = None;
        let save = live.save_after && how != Resolution::Discard;
        match live.editor.resolve(&mut self.draft, &conflict, how, save) {
            Ok(None) => self.screen = Screen::Form,
            Ok(Some(done)) => {
                if !done.report.changes.is_empty() {
                    live.last = Some(Last::Applied(done.report));
                }
                if let Some(saved) = done.saved {
                    live.saved = Some(saved);
                    self.quit = true;
                }
                self.screen = Screen::Form;
            }
            Err(ApplyFailure::Conflict(c)) => live.conflict = Some(*c),
            Err(ApplyFailure::Refused(e)) => {
                live.conflict = Some(conflict);
                self.fail(e.to_string());
            }
            Err(ApplyFailure::NotSaved(e)) => {
                self.screen = Screen::Form;
                self.fail(format!("Applied, but the file was not written: {e}"));
            }
        }
        // Merge and Discard replace the draft.
        self.refresh();
        self.clamp();
    }

    /// Reports a failure where the user is looking: the page's error line, or on the form the
    /// status line.
    fn fail(&mut self, message: String) {
        if self.screen == Screen::Form {
            self.notice = Some(message.clone());
        }
        if let Some(live) = self.live.as_mut() {
            live.error = Some(message);
        }
    }
}
