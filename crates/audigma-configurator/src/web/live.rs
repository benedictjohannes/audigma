//! The web configurator attached to a running daemon: how a [`Session`] opens on a
//! [`LiveLink`], previews, applies and resolves conflicts, and the views the API returns for
//! them. The bookkeeping itself (base, revisions, conflicts) is [`crate::live::LiveEditor`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use audigma_engine::ConfigState;
use audigma_settings::meta::ConfigValue;
use audigma_settings::{ApplyTier, Change};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::session::{ApiError, DraftView, Session};
use crate::live::{
    Applied, ApplyFailure, ApplyReport, AutoOutcome, ConfigDocument, ConfigError, Conflict,
    DaemonChange, LiveEditor, LiveLink, Resolution, SaveOutcome, Side,
};

/// What a live session adds to `GET /api/draft`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LiveView {
    /// The daemon instance being edited (`default` for the default one).
    pub instance: String,
    /// The daemon's revision this draft is based on.
    pub revision: u64,
    /// The running configuration differs from the config file.
    pub unsaved: bool,
    /// The keys the running configuration has that the config file does not (`old` = the
    /// file's value). Empty when the file is missing or unusable: `file_issue` says why.
    pub unsaved_keys: Vec<ChangeView>,
    pub file_issue: Option<String>,
    /// Keys whose running value waits for a restart.
    pub pending_restart: Vec<String>,
    /// The daemon refused the last apply because someone else changed its configuration.
    pub conflict: Option<ConflictView>,
    /// Edits are applied as they are made; `last` is what the last automatic apply did.
    pub auto: AutoView,
    /// With auto-apply on: `session`-tier changes the daemon has not been given; they wait for
    /// an explicit Apply. Empty with auto-apply off.
    pub held: Vec<ChangeView>,
    /// The draft differs from what the daemon runs, so quitting would lose changes.
    pub unapplied: bool,
}

/// Auto-apply's state.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AutoView {
    pub enabled: bool,
    /// An apply is scheduled; the page fetches the draft again shortly to see its outcome.
    pub pending: bool,
    pub last: Option<AutoLast>,
}

/// The result of an automatic apply that is worth showing.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AutoLast {
    Applied {
        report: ApplyReportView,
    },
    /// The daemon refused; nothing changed. The next edit tries again.
    Skipped {
        error: ApiError,
    },
}

/// Body of `PUT /api/live/auto`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutoRequest {
    pub enabled: bool,
}

/// One changed key of an apply.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ChangeView {
    pub key: String,
    pub tier: ApplyTier,
    #[schemars(with = "Option<ConfigValue>")]
    pub old: Option<Value>,
    #[schemars(with = "Option<ConfigValue>")]
    pub new: Option<Value>,
}

/// What an apply did, or (for a dry run) would do.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ApplyReportView {
    pub dry_run: bool,
    pub changes: Vec<ChangeView>,
    /// The mechanism used: the highest tier among the changes that run; null when none does.
    pub applied: Option<ApplyTier>,
    /// The daemon is paused: the changes take effect on resume.
    pub deferred: bool,
    pub pending_restart: Vec<String>,
    /// Why the daemon rebuilds although no changed key says so, in words (an IR file overwritten
    /// in place); empty for every other apply.
    pub rebuild_reasons: Vec<String>,
    pub revision: u64,
}

/// Where a save wrote the configuration.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SavedView {
    pub path: String,
    pub unchanged: bool,
    pub backup: Option<String>,
}

/// A key that differs between the loaded document, the daemon's current one and the draft.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConflictRowView {
    pub key: String,
    pub tier: ApplyTier,
    pub changed_by: Side,
    #[schemars(with = "Option<ConfigValue>")]
    pub base: Option<Value>,
    #[schemars(with = "Option<ConfigValue>")]
    pub theirs: Option<Value>,
    #[schemars(with = "Option<ConfigValue>")]
    pub mine: Option<Value>,
}

/// The cost of one way out of a conflict, or why it is not available.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PreviewView {
    pub report: Option<ApplyReportView>,
    pub error: Option<ApiError>,
}

/// The conflict after a refused apply: what differs and what each way out would cost.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConflictView {
    /// The daemon's current revision.
    pub revision: u64,
    pub rows: Vec<ConflictRowView>,
    /// Current document plus my changes.
    pub merge: PreviewView,
    /// My draft as it is.
    pub overwrite: PreviewView,
}

/// What the apply endpoints return.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LiveApplied {
    /// Null after *Discard my changes*: nothing was applied.
    pub report: Option<ApplyReportView>,
    pub saved: Option<SavedView>,
    /// The draft as it is now (a merge or a discard replaces it).
    pub draft: DraftView,
}

/// Body of `POST /api/live/resolve`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    pub action: Resolution,
    /// Also write the config file (Apply & Save). Defaults to `false`.
    #[serde(default)]
    pub save: bool,
}

fn json(v: &toml::Value) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

impl From<&Change> for ChangeView {
    fn from(c: &Change) -> Self {
        Self {
            key: c.key.clone(),
            tier: c.tier,
            old: c.old.as_ref().map(json),
            new: c.new.as_ref().map(json),
        }
    }
}

impl From<&ApplyReport> for ApplyReportView {
    fn from(r: &ApplyReport) -> Self {
        Self {
            dry_run: r.dry_run,
            changes: r.changes.iter().map(Into::into).collect(),
            applied: r.applied,
            deferred: r.deferred,
            pending_restart: r.pending_restart.clone(),
            revision: r.revision,
            rebuild_reasons: r.rebuild_reasons.iter().map(ToString::to_string).collect(),
        }
    }
}

impl From<&SaveOutcome> for SavedView {
    fn from(o: &SaveOutcome) -> Self {
        Self {
            path: o.path.display().to_string(),
            unchanged: o.unchanged,
            backup: o.backup.as_ref().map(|b| b.display().to_string()),
        }
    }
}

/// A [`ConfigError`] as the API reports it: the field is named when the daemon knows it.
pub fn api_error(e: &ConfigError) -> ApiError {
    ApiError {
        error: e.to_string(),
        path: match e {
            ConfigError::Invalid { path, .. } => path.clone(),
            _ => None,
        },
    }
}

fn preview_view(p: &Result<ApplyReport, ConfigError>) -> PreviewView {
    match p {
        Ok(r) => PreviewView {
            report: Some(r.into()),
            error: None,
        },
        Err(e) => PreviewView {
            report: None,
            error: Some(api_error(e)),
        },
    }
}

impl From<&Conflict> for ConflictView {
    fn from(c: &Conflict) -> Self {
        Self {
            revision: c.revision,
            rows: c
                .rows
                .iter()
                .map(|r| ConflictRowView {
                    key: r.key.clone(),
                    tier: r.tier,
                    changed_by: r.changed_by,
                    base: r.base.as_ref().map(json),
                    theirs: r.theirs.as_ref().map(json),
                    mine: r.mine.as_ref().map(json),
                })
                .collect(),
            merge: preview_view(&c.merge_preview),
            overwrite: preview_view(&c.overwrite_preview),
        }
    }
}

/// Why a live request did not happen. A conflict is kept on the session (`GET /api/draft`
/// shows it) and is not repeated here.
#[derive(Debug, Clone)]
pub enum LiveError {
    /// The daemon's configuration changed since the page loaded it.
    Conflict,
    Refused(ConfigError),
    /// The configuration was applied, but the file could not be written.
    NotSaved(ConfigError),
}

fn not_live() -> LiveError {
    LiveError::Refused(ConfigError::Failed(
        "this configurator is not attached to a running daemon".into(),
    ))
}

impl Session {
    /// Opens a session on the running configuration of the daemon behind `link`, the instance
    /// named `instance`. The page edits it like a file that exists; guided setup is off and
    /// Save is replaced by Apply.
    pub fn open_live(link: Arc<dyn LiveLink>, instance: &str) -> Result<Self, ConfigError> {
        let (editor, draft) = LiveEditor::connect(link)?;
        let path = editor.info().config_path.clone();
        let mut session = Self::with_draft(&path, draft, true);
        session.live = Some(editor);
        session.instance = instance.to_string();
        Ok(session)
    }

    /// The daemon link of a live session.
    pub fn live_link(&self) -> Option<Arc<dyn LiveLink>> {
        self.live.as_ref().map(LiveEditor::link)
    }

    /// Asks the daemon again how its config file compares with what runs. `GET /api/draft` does
    /// this (the page fetches it on focus), since a save from elsewhere is not announced.
    pub fn live_sync(&mut self) {
        if let Some(editor) = self.live.as_mut() {
            editor.refresh();
        }
    }

    /// Takes in the daemon's document after someone else changed its configuration (the tray,
    /// `audigma set`, another editor), see [`LiveEditor::daemon_changed`]. The page sees the
    /// result the next time it fetches the draft.
    pub fn live_daemon_changed(&mut self, doc: ConfigDocument) {
        let Some(editor) = self.live.as_mut() else {
            return;
        };
        match editor.daemon_changed(&mut self.draft, doc) {
            DaemonChange::Unchanged => {}
            DaemonChange::Reloaded { .. } => {
                self.conflict = None;
                self.auto_last = None;
            }
            DaemonChange::Conflict(c) => {
                self.auto_last = None;
                self.conflict = Some(*c);
            }
        }
    }

    pub fn live_view(&self) -> Option<LiveView> {
        let editor = self.live.as_ref()?;
        let info = editor.info();
        Some(LiveView {
            instance: self.instance.clone(),
            revision: info.revision,
            unsaved: info.file.state() == ConfigState::Unsaved,
            unsaved_keys: info.file.unsaved().iter().map(Into::into).collect(),
            file_issue: info.file.issue(),
            pending_restart: info.pending_restart.clone(),
            conflict: self.conflict.as_ref().map(ConflictView::from),
            auto: AutoView {
                enabled: self.auto,
                pending: editor.auto_pending(),
                last: self.auto_last.clone(),
            },
            held: if self.auto {
                editor.held(&self.draft).iter().map(Into::into).collect()
            } else {
                Vec::new()
            },
            unapplied: editor.unapplied(&self.draft),
        })
    }

    /// What applying the draft would change and cost. Nothing is applied.
    pub fn live_preview(&mut self) -> Result<ApplyReport, LiveError> {
        let editor = self.live.as_ref().ok_or_else(not_live)?;
        let result = editor.dry_run(&self.draft);
        result.map_err(|e| self.keep(e))
    }

    /// Applies the draft, and with `save` writes the daemon's config file too.
    pub fn live_apply(&mut self, save: bool) -> Result<Applied, LiveError> {
        self.auto_last = None;
        let editor = self.live.as_mut().ok_or_else(not_live)?;
        let result = editor.apply(&self.draft, save);
        let applied = self.finish(result, None)?;
        self.remember(&applied);
        Ok(applied)
    }

    /// Stores what an automatic apply did for the page. A conflict is kept for the page.
    fn map_auto(&mut self, outcome: AutoOutcome) {
        match outcome {
            AutoOutcome::Idle => self.auto_last = None,
            AutoOutcome::Applied(report) => {
                self.auto_last = Some(AutoLast::Applied {
                    report: (&report).into(),
                });
            }
            AutoOutcome::Refused(e) => {
                self.auto_last = Some(AutoLast::Skipped {
                    error: api_error(&e),
                });
            }
            AutoOutcome::Conflict(c) => {
                self.auto_last = None;
                self.conflict = Some(*c);
            }
        }
    }

    /// After an accepted edit: a stored conflict is stale, and with auto-apply on the apply
    /// is scheduled `delay` after the first edit it carries (see [`LiveEditor::auto_edited`]).
    pub fn live_edited(&mut self, now: Instant) {
        let Some(editor) = self.live.as_mut().filter(|_| self.auto) else {
            return;
        };
        self.conflict = None;
        if let Some(outcome) = editor.auto_edited(&self.draft, now) {
            self.map_auto(outcome);
        }
    }

    /// Runs the waiting automatic apply once it is due.
    pub fn live_auto_due(&mut self, now: Instant) {
        let Some(editor) = self.live.as_mut().filter(|_| self.auto) else {
            return;
        };
        if let Some(outcome) = editor.auto_due(&self.draft, now) {
            self.map_auto(outcome);
        }
    }

    /// Runs the waiting automatic apply now.
    pub fn live_auto_flush(&mut self) {
        let Some(editor) = self.live.as_mut() else {
            return;
        };
        if let Some(outcome) = editor.auto_flush(&self.draft) {
            self.map_auto(outcome);
        }
    }

    /// Sets how long auto-apply waits after an edit before it applies (no-op offline).
    pub fn set_auto_delay(&mut self, delay: Duration) {
        if let Some(editor) = self.live.as_mut() {
            editor.set_auto_delay(delay);
        }
    }

    /// Turns auto-apply on or off; turning it on applies what is pending at once.
    pub fn set_auto(&mut self, enabled: bool) -> Result<(), LiveError> {
        if self.live.is_none() {
            return Err(not_live());
        }
        if !enabled {
            self.live_auto_flush();
        }
        self.auto = enabled;
        self.auto_last = None;
        if enabled {
            self.conflict = None;
            if let Some(editor) = self.live.as_mut() {
                let outcome = editor.auto_apply(&self.draft);
                self.map_auto(outcome);
            }
        }
        Ok(())
    }

    /// Leaves the stored conflict. `None`: the draft was replaced by the daemon's document.
    pub fn live_resolve(
        &mut self,
        how: Resolution,
        save: bool,
    ) -> Result<Option<Applied>, LiveError> {
        self.auto_last = None;
        let editor = self.live.as_mut().ok_or_else(not_live)?;
        let conflict = self.conflict.take().ok_or_else(|| {
            LiveError::Refused(ConfigError::Failed(
                "there is no conflict to resolve".into(),
            ))
        })?;
        let result = editor.resolve(&mut self.draft, &conflict, how, save);
        let done = self.finish(result, Some(conflict))?;
        if let Some(applied) = &done {
            self.remember(applied);
        }
        Ok(done)
    }

    /// What an explicit apply did, for the status strip (the next edit replaces it).
    fn remember(&mut self, applied: &Applied) {
        if !applied.report.changes.is_empty() {
            self.auto_last = Some(AutoLast::Applied {
                report: (&applied.report).into(),
            });
        }
    }

    /// Settles the stored conflict after an apply: gone when the daemon took the configuration,
    /// `previous` kept (to try again) after a refusal, replaced by a newer one.
    fn finish<T>(
        &mut self,
        result: Result<T, ApplyFailure>,
        previous: Option<Conflict>,
    ) -> Result<T, LiveError> {
        self.conflict = None;
        match result {
            Ok(done) => Ok(done),
            Err(ApplyFailure::NotSaved(e)) => Err(LiveError::NotSaved(e)),
            Err(failure) => {
                self.conflict = previous;
                Err(self.keep(failure))
            }
        }
    }

    /// Stores a conflict for the page and reduces a failure to what the API reports.
    fn keep(&mut self, failure: ApplyFailure) -> LiveError {
        match failure {
            ApplyFailure::Conflict(c) => {
                self.conflict = Some(*c);
                LiveError::Conflict
            }
            ApplyFailure::Refused(e) => LiveError::Refused(e),
            ApplyFailure::NotSaved(e) => LiveError::NotSaved(e),
        }
    }
}
