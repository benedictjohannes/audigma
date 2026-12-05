//! Editing the configuration of a running daemon: the wire types a daemon and its editors
//! exchange, and [`LiveEditor`], the editor-side bookkeeping shared by the web and terminal
//! configurators (`Design.md §7`).
//!
//! The daemon keeps one *desired* configuration with a revision number that grows on every
//! change, whoever makes it. An editor loads the document and remembers it as its *base*; every
//! apply says which revision it was based on, and the daemon refuses it when the revision is no
//! longer current ([`ConfigError::Conflict`]). The editor then works out, key by key, what it
//! changed (*mine*: base against draft) and what someone else did (*theirs*: base against the
//! daemon's current document), and offers [`Resolution::Merge`], [`Resolution::Overwrite`] or
//! [`Resolution::Discard`]. The daemon keeps no history; everything is computed here.
//!
//! The transport is a [`LiveLink`] (the CLI implements it over the control socket, tests with a
//! fake), so this module has no I/O of its own.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audigma_engine::ConfigState;
use audigma_settings::{ApplyTier, Change, Settings, SettingsError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::draft::Draft;

/// Outcome of an apply (or of a dry run).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyReport {
    pub dry_run: bool,
    /// Every key the document changes, with its tier.
    pub changes: Vec<Change>,
    /// The mechanism used: the highest tier among the applied changes; `None` when nothing
    /// that runs changed.
    pub applied: Option<ApplyTier>,
    /// The daemon is paused: the changes take effect on `resume`.
    pub deferred: bool,
    /// Keys whose new value waits for a restart.
    pub pending_restart: Vec<String>,
    /// Revision of the desired settings after the apply.
    pub revision: u64,
    /// Why the daemon rebuilds although the settings alone would not: facts resolved at apply
    /// time that no config key shows. Empty for every other apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rebuild_reasons: Vec<RebuildReason>,
}

/// A resolved fact that forces a rebuild beyond what the changed keys imply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RebuildReason {
    /// The content of the running convolution preset's files changed (an IR overwritten in
    /// place, found by hashing on a file apply).
    ConvolutionFilesChanged { preset: String },
    /// The rates the convolution filters are prepared for changed.
    ConvolutionRatesChanged,
}

impl std::fmt::Display for RebuildReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConvolutionFilesChanged { preset } => {
                write!(f, "convolution files changed ({preset})")
            }
            Self::ConvolutionRatesChanged => f.write_str("convolution rates changed"),
        }
    }
}

/// How the daemon's config file compares with the configuration it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileComparison {
    /// The file parses. `unsaved` lists the keys that differ (`old` = the file's value, `new` =
    /// the running one); empty means the file holds the running configuration.
    Differs { unsaved: Vec<Change> },
    /// There is no config file yet.
    Missing,
    /// The file cannot be read or does not validate, so there is nothing to compare with.
    Unusable { reason: String },
}

impl FileComparison {
    /// Saved exactly when the file parses and holds the running configuration.
    pub fn state(&self) -> ConfigState {
        match self {
            Self::Differs { unsaved } if unsaved.is_empty() => ConfigState::Saved,
            _ => ConfigState::Unsaved,
        }
    }

    /// The keys the running configuration has that the file does not. Empty when the file is
    /// missing or unusable ([`FileComparison::issue`] says why).
    pub fn unsaved(&self) -> &[Change] {
        match self {
            Self::Differs { unsaved } => unsaved,
            _ => &[],
        }
    }

    /// Why there is no key list, in the words both editors show.
    pub fn issue(&self) -> Option<String> {
        match self {
            Self::Differs { .. } => None,
            Self::Missing => Some("No config file yet: saving creates it.".into()),
            Self::Unusable { reason } => Some(format!(
                "The config file is not usable ({reason}): saving rewrites it."
            )),
        }
    }
}

/// The desired settings, for an editor to load.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigDocument {
    pub desired_toml: String,
    pub revision: u64,
    pub config_path: PathBuf,
    pub file: FileComparison,
    pub pending_restart: Vec<String>,
    pub build_id: String,
}

/// Outcome of a save.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveOutcome {
    pub path: PathBuf,
    /// The file already held the desired settings; nothing was written.
    pub unchanged: bool,
    pub backup: Option<PathBuf>,
    pub revision: u64,
}

/// Why an apply or save did not happen. Nothing changed in any of these cases.
#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigError {
    #[error("invalid configuration{}: {message}", path.as_ref().map(|p| format!(" at `{p}`")).unwrap_or_default())]
    Invalid {
        path: Option<String>,
        message: String,
    },
    #[error(
        "the running configuration changed since it was loaded (now revision {revision}); reload it and retry"
    )]
    Conflict { revision: u64, desired_toml: String },
    #[error("the daemon runs a different audigma build; restart it or use its tray")]
    BuildMismatch,
    #[error(
        "{} changed on disk since the daemon read or wrote it; run `audigma config apply` to load it, or save with --force to overwrite it",
        path.display()
    )]
    FileChanged { path: PathBuf },
    /// The daemon could not be asked (not running any more, or the socket failed).
    #[error("cannot reach the daemon: {0}")]
    Unreachable(String),
    #[error("{0}")]
    Failed(String),
}

impl From<SettingsError> for ConfigError {
    fn from(e: SettingsError) -> Self {
        ConfigError::Invalid {
            path: e.path().map(str::to_string),
            message: match e {
                SettingsError::Validation { message, .. } => message,
                other => other.to_string(),
            },
        }
    }
}

/// How an editor talks to a running daemon. The transport owns build identity (`get` refuses a
/// daemon of another build); `apply` and `save` carry the revision the editor based its work on.
pub trait LiveLink: Send + Sync + 'static {
    /// The desired configuration.
    fn get(&self) -> Result<ConfigDocument, ConfigError>;
    /// Blocks until the desired configuration's revision differs from `since_revision`, and
    /// returns the document; `None` when `timeout` passed first. A transport must also fail
    /// (with [`ConfigError::Unreachable`]) soon after the daemon is gone or stops answering,
    /// so this doubles as a liveness probe that costs nothing between changes.
    fn wait(
        &self,
        since_revision: u64,
        timeout: Duration,
    ) -> Result<Option<ConfigDocument>, ConfigError>;
    /// Validates `toml` and, unless `dry_run`, applies it. Refused with
    /// [`ConfigError::Conflict`] when `base_revision` is not current.
    fn apply(
        &self,
        toml: String,
        base_revision: u64,
        dry_run: bool,
    ) -> Result<ApplyReport, ConfigError>;
    /// Writes the desired configuration to the daemon's config file.
    fn save(&self, base_revision: u64) -> Result<SaveOutcome, ConfigError>;
}

/// Who changed a key since the editor loaded its base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Mine,
    Theirs,
    Both,
}

/// One key that differs between the editor's base, the daemon's current document and the draft.
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictRow {
    pub key: String,
    pub tier: ApplyTier,
    pub changed_by: Side,
    /// Resolved values (`None`: unset without a plain default).
    pub base: Option<toml::Value>,
    pub theirs: Option<toml::Value>,
    pub mine: Option<toml::Value>,
}

/// What the editor offers after the daemon refused an apply for a stale revision.
#[derive(Debug, Clone)]
pub struct Conflict {
    /// The daemon's current revision.
    pub revision: u64,
    pub rows: Vec<ConflictRow>,
    /// The daemon's current document.
    pub theirs: Settings,
    /// The current document with every *mine* key set on it (mine wins a key both changed).
    pub merged: Draft,
    /// Dry run of `merged`: its cost, or why it cannot be applied (Merge is then unavailable).
    pub merge_preview: Result<ApplyReport, ConfigError>,
    /// Dry run of the draft as it is.
    pub overwrite_preview: Result<ApplyReport, ConfigError>,
}

/// How to leave a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Apply the current document with my changes on top.
    Merge,
    /// Apply my draft as it is, which also reverts what the others changed.
    Overwrite,
    /// Reload the current document and drop my changes.
    Discard,
}

/// An apply that happened.
#[derive(Debug, Clone)]
pub struct Applied {
    pub report: ApplyReport,
    /// Set when the apply also saved the configuration file.
    pub saved: Option<SaveOutcome>,
}

/// Why an apply did not (fully) happen.
#[derive(Debug, Clone)]
pub enum ApplyFailure {
    /// The daemon's configuration changed since the editor loaded it.
    Conflict(Box<Conflict>),
    /// Nothing changed.
    Refused(ConfigError),
    /// The configuration was applied, but writing the file failed.
    NotSaved(ConfigError),
}

/// What a change made by someone else did to an open editor ([`LiveEditor::daemon_changed`]).
#[derive(Debug, Clone)]
pub enum DaemonChange {
    /// Nothing to do: the editor already has that document.
    Unchanged,
    /// The editor's draft is now the daemon's document; `changes` are the keys that differ from
    /// what the editor had before.
    Reloaded { changes: Vec<Change> },
    /// The draft has edits of its own that the daemon's change contradicts.
    Conflict(Box<Conflict>),
}

/// The highest tier auto-apply applies without asking: a `rebuild` costs a short gap, a
/// `session` change reopens devices and waits for an explicit Apply.
pub const AUTO_CEILING: ApplyTier = ApplyTier::Rebuild;

/// `restart` keys are only stored by the daemon, so they are never held.
fn is_held(tier: ApplyTier) -> bool {
    tier > AUTO_CEILING && tier != ApplyTier::Restart
}

/// How long auto-apply waits after the first accepted edit it will carry before it applies. An
/// apply per edit would pile up crossfades and revisions (each apply bumps the revision and, for
/// `live` keys, starts a crossfade); waiting for a pause would make a continuous edit (a dragged
/// EQ band) inaudible until it stops. So applies are at most one per delay and never later than
/// the delay after an edit: a burst shorter than the delay is one apply of the latest values, a
/// continuous stream applies about every delay.
pub const AUTO_APPLY_DELAY: Duration = Duration::from_millis(200);

/// What an automatic apply did.
#[derive(Debug, Clone)]
pub enum AutoOutcome {
    /// Nothing to send: the draft matches the daemon, or only held changes remain.
    Idle,
    Applied(ApplyReport),
    /// The daemon refused; nothing changed. The next edit tries again.
    Refused(ConfigError),
    Conflict(Box<Conflict>),
}

/// The editor side of a live session.
pub struct LiveEditor {
    link: Arc<dyn LiveLink>,
    /// The daemon's document as the editor last knew it to be (loaded, or applied by it).
    base: Settings,
    info: ConfigDocument,
    /// How long after an edit [`LiveEditor::auto_edited`] schedules the apply; zero applies at
    /// once.
    delay: Duration,
    /// When the waiting automatic apply is due: the first edit since the last apply plus
    /// `delay`; later edits do not move it.
    pending: Option<Instant>,
}

impl LiveEditor {
    /// Loads the daemon's desired configuration: the editor and the draft to edit.
    pub fn connect(link: Arc<dyn LiveLink>) -> Result<(Self, Draft), ConfigError> {
        let info = link.get()?;
        let base = Settings::from_toml_str(&info.desired_toml)?;
        let draft = Draft::new(base.clone());
        let editor = Self {
            link,
            base,
            info,
            delay: AUTO_APPLY_DELAY,
            pending: None,
        };
        Ok((editor, draft))
    }

    /// The transport, for a watcher that must not hold the editor's lock.
    pub fn link(&self) -> Arc<dyn LiveLink> {
        Arc::clone(&self.link)
    }

    /// What the daemon reported at load time, kept current across applies and saves.
    pub fn info(&self) -> &ConfigDocument {
        &self.info
    }

    /// What applying `draft` would change and cost; nothing is applied.
    pub fn dry_run(&self, draft: &Draft) -> Result<ApplyReport, ApplyFailure> {
        self.push(draft, self.info.revision, true)
            .map_err(|e| self.refusal(draft, e))
    }

    /// Applies `draft`, and with `save` also writes the daemon's config file.
    pub fn apply(&mut self, draft: &Draft, save: bool) -> Result<Applied, ApplyFailure> {
        self.apply_at(draft, self.info.revision, save)
    }

    /// Keys of the draft that auto-apply holds for an explicit Apply: `session`-tier changes
    /// the daemon has not been given (`restart` and `none` keys cost nothing, so they go).
    pub fn held(&self, draft: &Draft) -> Vec<Change> {
        self.base
            .diff(draft.settings())
            .into_iter()
            .filter(|c| is_held(c.tier))
            .collect()
    }

    /// The draft differs from what the daemon runs: Quit would lose something.
    pub fn unapplied(&self, draft: &Draft) -> bool {
        !self.base.diff(draft.settings()).is_empty()
    }

    /// Applies what `draft` changed up to [`AUTO_CEILING`]; `session`-tier changes stay in the
    /// draft ([`LiveEditor::held`]). The daemon gets its current document plus those keys, so a
    /// held key never blocks them. A refusal changes nothing; a conflict is analysed on the
    /// whole draft, so resolving it keeps the held keys too.
    pub fn auto_apply(&mut self, draft: &Draft) -> AutoOutcome {
        let (held, free): (Vec<Change>, Vec<Change>) = self
            .base
            .diff(draft.settings())
            .into_iter()
            .partition(|c| is_held(c.tier));
        if free.is_empty() {
            return AutoOutcome::Idle;
        }
        let partial;
        let document = if held.is_empty() {
            draft
        } else {
            partial = match merge(&self.base, &free) {
                Ok(d) => d,
                Err(e) => return AutoOutcome::Refused(e),
            };
            &partial
        };
        match self.push(document, self.info.revision, false) {
            Ok(report) => {
                self.base = document.settings().clone();
                self.info.revision = report.revision;
                self.refresh();
                AutoOutcome::Applied(report)
            }
            Err(e) => match self.refusal(draft, e) {
                ApplyFailure::Conflict(c) => AutoOutcome::Conflict(c),
                ApplyFailure::Refused(e) | ApplyFailure::NotSaved(e) => AutoOutcome::Refused(e),
            },
        }
    }

    /// Sets the wait; `Duration::ZERO` applies at once.
    pub fn set_auto_delay(&mut self, delay: Duration) {
        self.delay = delay;
    }

    /// An accepted edit with auto-apply on. With a zero delay this is [`LiveEditor::auto_apply`]
    /// now (`Some(outcome)`); otherwise nothing is sent (`None`) and, if no apply is waiting,
    /// the deadline is set to `now + delay`. An existing deadline never moves, so the apply
    /// carries the draft as it is at the deadline and a continuous stream of edits (a dragged EQ
    /// band) is heard about every `delay` instead of only once it stops; see [`AUTO_APPLY_DELAY`].
    pub fn auto_edited(&mut self, draft: &Draft, now: Instant) -> Option<AutoOutcome> {
        if self.delay.is_zero() {
            self.pending = None;
            return Some(self.auto_apply(draft));
        }
        self.pending.get_or_insert(now + self.delay);
        None
    }

    /// Runs the waiting apply once its deadline has passed (`now >= deadline`); `None` otherwise.
    /// One attempt per deadline: a refused or conflicting apply waits for the next edit.
    pub fn auto_due(&mut self, draft: &Draft, now: Instant) -> Option<AutoOutcome> {
        if self.pending.is_none_or(|due| now < due) {
            return None;
        }
        self.pending = None;
        Some(self.auto_apply(draft))
    }

    /// Runs the waiting apply now, if there is one.
    pub fn auto_flush(&mut self, draft: &Draft) -> Option<AutoOutcome> {
        self.pending.take()?;
        Some(self.auto_apply(draft))
    }

    /// An apply is waiting.
    pub fn auto_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// When the waiting apply is due (for a loop that sleeps until then).
    pub fn auto_deadline(&self) -> Option<Instant> {
        self.pending
    }

    /// Leaves `conflict`. `draft` is replaced by what ends up running (Merge, Discard) and is
    /// untouched when the apply fails. `Discard` applies nothing: `None`.
    pub fn resolve(
        &mut self,
        draft: &mut Draft,
        conflict: &Conflict,
        how: Resolution,
        save: bool,
    ) -> Result<Option<Applied>, ApplyFailure> {
        self.pending = None;
        match how {
            Resolution::Discard => {
                *draft = Draft::new(conflict.theirs.clone());
                self.base = conflict.theirs.clone();
                self.info.revision = conflict.revision;
                self.refresh();
                Ok(None)
            }
            Resolution::Merge => {
                if let Err(e) = &conflict.merge_preview {
                    return Err(ApplyFailure::Refused(e.clone()));
                }
                let result = self.apply_at(&conflict.merged, conflict.revision, save);
                // The daemon runs the merged document also when only the save failed.
                if matches!(result, Ok(_) | Err(ApplyFailure::NotSaved(_))) {
                    *draft = conflict.merged.clone();
                }
                result.map(Some)
            }
            Resolution::Overwrite => self.apply_at(draft, conflict.revision, save).map(Some),
        }
    }

    fn apply_at(
        &mut self,
        draft: &Draft,
        revision: u64,
        save: bool,
    ) -> Result<Applied, ApplyFailure> {
        // The whole draft goes out, so a waiting auto-apply has nothing left to do.
        self.pending = None;
        let report = self
            .push(draft, revision, false)
            .map_err(|e| self.refusal(draft, e))?;
        self.base = draft.settings().clone();
        self.info.revision = report.revision;
        let saved = if save {
            match self.link.save(report.revision) {
                Ok(outcome) => Some(outcome),
                Err(e) => {
                    self.refresh();
                    return Err(ApplyFailure::NotSaved(e));
                }
            }
        } else {
            None
        };
        self.refresh();
        Ok(Applied { report, saved })
    }

    fn push(
        &self,
        draft: &Draft,
        revision: u64,
        dry_run: bool,
    ) -> Result<ApplyReport, ConfigError> {
        let toml = toml::to_string(draft.settings())
            .map_err(|e| ConfigError::Failed(format!("the draft cannot be serialized: {e}")))?;
        self.link.apply(toml, revision, dry_run)
    }

    /// Re-reads the daemon's state (saved or not and which keys, pending restart) when nobody
    /// else changed the document meanwhile. Runs after every apply and save, and when an editor
    /// comes back to a page that shows it: a `config save` from elsewhere does not bump the
    /// revision, so only asking tells.
    pub fn refresh(&mut self) {
        if let Ok(doc) = self.link.get()
            && doc.revision == self.info.revision
        {
            self.info = doc;
        }
    }

    /// Takes in a document the daemon reports on its own initiative ([`LiveLink::wait`]): its
    /// configuration was changed by someone else (the tray, `audigma set`, another editor).
    ///
    /// - The document is the one the editor has (its own apply, already recorded): nothing to do.
    /// - The draft holds no edits of its own: it becomes the daemon's document, and the editor
    ///   rebases on it. This is what a stale form would otherwise turn into at the next apply,
    ///   as a conflict about changes the user never made.
    /// - The draft has edits: the conflict an apply would have found, ready for the user. The
    ///   editor keeps its old base, so the conflict stays what [`LiveEditor::resolve`] expects.
    pub fn daemon_changed(&mut self, draft: &mut Draft, doc: ConfigDocument) -> DaemonChange {
        if doc.revision == self.info.revision {
            return DaemonChange::Unchanged;
        }
        let Ok(theirs) = Settings::from_toml_str(&doc.desired_toml) else {
            return DaemonChange::Unchanged;
        };
        let own_edits = !self.base.diff(draft.settings()).is_empty();
        if own_edits && !draft.settings().diff(&theirs).is_empty() {
            return match self.analyze(draft, doc.revision, &doc.desired_toml) {
                Ok(conflict) => DaemonChange::Conflict(Box::new(conflict)),
                Err(_) => DaemonChange::Unchanged,
            };
        }
        let changes = self.base.diff(&theirs);
        // An edit that equals the daemon's new value is not a conflict; the draft stays as it is.
        if !own_edits {
            *draft = Draft::new(theirs.clone());
        }
        self.base = theirs;
        self.info = doc;
        self.pending = None;
        DaemonChange::Reloaded { changes }
    }

    fn refusal(&self, draft: &Draft, e: ConfigError) -> ApplyFailure {
        let ConfigError::Conflict {
            revision,
            desired_toml,
        } = &e
        else {
            return ApplyFailure::Refused(e);
        };
        match self.analyze(draft, *revision, desired_toml) {
            Ok(conflict) => ApplyFailure::Conflict(Box::new(conflict)),
            Err(why) => ApplyFailure::Refused(why),
        }
    }

    fn analyze(
        &self,
        draft: &Draft,
        revision: u64,
        theirs_toml: &str,
    ) -> Result<Conflict, ConfigError> {
        let theirs = Settings::from_toml_str(theirs_toml)?;
        let mine_changes = self.base.diff(draft.settings());
        let theirs_changes = self.base.diff(&theirs);

        let mut rows: Vec<ConflictRow> = mine_changes
            .iter()
            .map(|c| ConflictRow {
                key: c.key.clone(),
                tier: c.tier,
                changed_by: Side::Mine,
                base: c.old.clone(),
                theirs: c.old.clone(),
                mine: c.new.clone(),
            })
            .collect();
        for c in &theirs_changes {
            match rows.iter_mut().find(|r| r.key == c.key) {
                Some(row) => {
                    row.changed_by = Side::Both;
                    row.theirs = c.new.clone();
                }
                None => rows.push(ConflictRow {
                    key: c.key.clone(),
                    tier: c.tier,
                    changed_by: Side::Theirs,
                    base: c.old.clone(),
                    theirs: c.new.clone(),
                    mine: c.old.clone(),
                }),
            }
        }

        let merged = merge(&theirs, &mine_changes)?;
        let merge_preview = self.push(&merged, revision, true);
        let overwrite_preview = self.push(draft, revision, true);
        Ok(Conflict {
            revision,
            rows,
            theirs,
            merged,
            merge_preview,
            overwrite_preview,
        })
    }
}

/// `theirs` with every key of `mine` set to its new value (or removed).
fn merge(theirs: &Settings, mine: &[Change]) -> Result<Draft, ConfigError> {
    let mut table = toml::Table::try_from(theirs)
        .map_err(|e| ConfigError::Failed(format!("the document cannot be serialized: {e}")))?;
    for change in mine {
        let (section, leaf) = change
            .key
            .rsplit_once('.')
            .expect("keys are section.leaf paths");
        let mut cur = &mut table;
        for part in section.split('.') {
            cur = cur
                .entry(part.to_string())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .expect("a section is a table");
        }
        match &change.new {
            Some(v) => {
                cur.insert(leaf.to_string(), v.clone());
            }
            None => {
                cur.remove(leaf);
            }
        }
    }
    Ok(Draft::new(Settings::from_toml_table_unvalidated(table)?))
}
