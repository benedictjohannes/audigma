//! The form's state machine. Pure: key events go in, state changes and [`Effect`]s come out.
//! Probes and benchmarks run elsewhere (see `tui::run`) and report back through
//! [`App::on_probe`] / [`App::on_bench`], so everything here is testable without a terminal.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use audigma_settings::meta::{AssistKind, Catalog, Command, Field, FieldKind, UseCase, Widget};
use audigma_settings::{EQ_SLOT_OFF, Settings};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::Value;

use crate::assist::benchmark::{BenchmarkEvent, BenchmarkResult, Stage};
use crate::assist::capability::{self, CapabilityFinding};
use crate::assist::probe::ProbeReport;
pub use crate::draft::LoadError;
use crate::draft::{Draft, Issue};
use crate::guided::{DiscoveryNext, Guided, Outcome, StepKind, StepView};
use crate::writer::text::{option_text, show_value};
use crate::writer::{CommentLevel, SaveReport, WriteOptions, save};

mod import;
mod import_ir;
mod live;

pub use import::{PendingImport, expand_path};
pub use import_ir::PendingIr;
pub use live::{Last, LiveState, effect, key_list, report_effect};

/// Work the runner has to do for the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Run both probes and report with [`App::on_probe`].
    Probe,
    /// Benchmark exactly this configuration; report with [`App::on_bench`].
    StartBenchmark(Box<Settings>),
    CancelBenchmark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// New file: guided setup or direct editing.
    Start,
    /// Guided setup, for a new file.
    Guided,
    Form,
    Review,
    Save,
    /// Live editing: the dry run of the draft and Apply / Apply & Save.
    Apply,
    /// Live editing: the running configuration changed under the draft.
    Conflict,
}

/// Which commands the form shows keys for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    All,
    /// `run` and `play`.
    Live,
    /// `convert`.
    Offline,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::All => "all",
            Mode::Live => "live",
            Mode::Offline => "offline",
        }
    }

    fn commands(self) -> &'static [Command] {
        match self {
            Mode::All => &[Command::Run, Command::Play, Command::Convert],
            Mode::Live => &[Command::Run, Command::Play],
            Mode::Offline => &[Command::Convert],
        }
    }

    fn next(self) -> Self {
        match self {
            Mode::All => Mode::Live,
            Mode::Live => Mode::Offline,
            Mode::Offline => Mode::All,
        }
    }

    /// The mode a use case starts the form in.
    pub fn for_use_case(u: Option<UseCase>) -> Self {
        match u {
            None => Mode::All,
            Some(UseCase::OfflineConversion) => Mode::Offline,
            Some(_) => Mode::Live,
        }
    }
}

pub fn use_case_label(u: UseCase) -> &'static str {
    match u {
        UseCase::InteractiveDesktop => "interactive desktop",
        UseCase::HeadlessAppliance => "headless appliance",
        UseCase::OfflineConversion => "offline conversion",
    }
}

pub const USE_CASES: [(UseCase, &str); 3] = [
    (
        UseCase::InteractiveDesktop,
        "A daemon that stays ready on a desktop; apps, browsers and MPD play into it.",
    ),
    (
        UseCase::HeadlessAppliance,
        "A dedicated music box with no desktop sound server.",
    ),
    (
        UseCase::OfflineConversion,
        "Converting files with `audigma convert`.",
    ),
];

/// A row of the form's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Section(String),
    /// A key or a group heading, by absolute path.
    Field(String),
}

/// What choosing a list item does.
#[derive(Debug, Clone, PartialEq)]
pub enum ListAction {
    Set(Vec<(String, Value)>),
    Unset(String),
    /// Ask for a whole number for this key (the `also_integer` entry).
    Integer(String),
    /// Ask for an APO / AutoEQ file to import into this EQ slot.
    ImportFile(String),
    /// Ask for impulse-response file(s) to import into this convolution preset slot.
    ImportImpulse(String),
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    pub label: String,
    pub summary: String,
    /// Option index in the focused field, so the help pane can show its description and caution.
    pub option: Option<usize>,
    pub action: ListAction,
}

/// What an `Input` popup's text is for.
#[derive(Debug, Clone, PartialEq)]
pub enum InputTarget {
    Field,
    SavePath,
    /// The file to import into EQ slot `slot` (a key path such as `eq.primary`).
    ImportPath {
        slot: String,
    },
    /// The name of the imported preset, which is waiting here until it is applied.
    ImportName(Box<PendingImport>),
    /// The file path(s) to import into the convolution slot `slot` (`convolution.preset`).
    IrPath {
        slot: String,
    },
    /// The name of the imported convolution preset, whose files wait here until it is applied.
    IrName(Box<PendingIr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Popup {
    UseCase {
        sel: usize,
    },
    List {
        title: String,
        items: Vec<ListItem>,
        sel: usize,
    },
    Input {
        title: String,
        hint: String,
        buf: String,
        error: Option<String>,
        target: InputTarget,
        /// For [`InputTarget::Field`]: the key being edited; the number replaces an option.
        path: String,
        integer_only: bool,
    },
    ConfirmQuit,
    /// Leave guided setup for the form.
    ConfirmSkip,
    /// The imported preset's name is taken: replace it or choose another name.
    ConfirmReplace {
        pending: Box<PendingImport>,
        name: String,
        /// 0 replaces, 1 goes back to the name.
        sel: usize,
    },
    /// The imported convolution preset's name (or one of its `ir/` files) is taken.
    ConfirmReplaceIr {
        pending: Box<PendingIr>,
        name: String,
        /// 0 replaces, 1 goes back to the name.
        sel: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Bench {
    Idle,
    Running { stage: Stage, fraction: f64 },
    Done(Box<BenchmarkResult>),
    Failed(String),
    Cancelled,
}

/// Settings of the save page.
#[derive(Debug, Clone, PartialEq)]
pub struct SaveState {
    pub path: String,
    pub options: WriteOptions,
    /// Row focus: 0 path, 1 only changed, 2 comment level, 3 save.
    pub focus: usize,
    /// Whether `path` exists (the file is then updated in place, after a backup).
    pub exists: bool,
    pub outcome: Option<Result<SaveReport, String>>,
}

pub struct App {
    pub catalog: Catalog,
    pub draft: Draft,
    pub path: PathBuf,
    pub is_new: bool,
    pub screen: Screen,
    pub popup: Option<Popup>,
    pub use_case: Option<UseCase>,
    pub mode: Mode,
    pub show_all: bool,
    pub folded: BTreeSet<String>,
    pub cursor: usize,
    /// Lines the help pane is scrolled down.
    pub help_scroll: u16,
    /// The start screen's cursor: 0 guided setup, 1 edit directly.
    pub start_sel: usize,
    /// The review page says the values come from guided setup.
    pub review_banner: bool,
    /// Lines the review page is scrolled down.
    pub review_scroll: u16,
    /// Largest useful `review_scroll`, set by the view each frame (0 when everything fits).
    pub review_max_scroll: std::cell::Cell<u16>,
    /// Guided setup in progress (a new file only).
    pub guided: Option<Guided>,
    /// The choice the guided cursor is on.
    pub guided_sel: usize,
    pub notice: Option<String>,
    pub probe: Option<ProbeReport>,
    pub probe_running: bool,
    /// An assist (id, key path) waiting for the probe it asked for.
    pending_assist: Option<(String, String)>,
    pub bench: Bench,
    /// The draft the last benchmark ran on, to mark a stale result.
    pub bench_draft: Option<Draft>,
    pub save: SaveState,
    pub quit: bool,
    /// Resolved values (defaults overlaid with the draft's) for conditions.
    resolved: BTreeMap<String, Value>,
    /// Values the draft sets explicitly.
    set: BTreeMap<String, Value>,
    /// Attached to a running daemon (`configure tui --live`).
    pub live: Option<Box<LiveState>>,
}

/// Dotted path -> value for every key of the draft. A table-valued key (`eq.presets`) is one
/// value: flattening stops at every catalog key, and only goes into section and group tables.
fn flatten(catalog: &Catalog, prefix: &str, t: &toml::Table, out: &mut BTreeMap<String, Value>) {
    for (k, v) in t {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        let is_key = catalog
            .field(&path)
            .is_some_and(|f| f.kind == FieldKind::Value);
        match v {
            toml::Value::Table(sub) if !is_key => flatten(catalog, &path, sub, out),
            other => {
                if let Ok(j) = serde_json::to_value(other) {
                    out.insert(path, j);
                }
            }
        }
    }
}

fn is_bool_field(f: &Field) -> bool {
    f.default.as_ref().is_some_and(Value::is_boolean)
        || f.recommended.values().any(|r| r.value.is_boolean())
        || f.default_text
            .as_deref()
            .is_some_and(|t| t.starts_with("true") || t.starts_with("false"))
}

impl App {
    /// Opens the form on `existing` (the target's current text) or a new file when `None`.
    pub fn new(path: &Path, existing: Option<&str>) -> Result<Self, LoadError> {
        let draft = match existing {
            Some(text) => Draft::from_file_text(path, text)?,
            None => Draft::empty(),
        };
        Ok(Self::with_draft(path, draft, existing.is_none()))
    }

    /// The form on `draft`; `is_new` starts on the start screen.
    fn with_draft(path: &Path, draft: Draft, is_new: bool) -> Self {
        let catalog = Catalog::load().expect("the metadata catalog is valid");
        let folded = catalog
            .sections()
            .into_iter()
            .filter(|s| catalog.section(s).is_some_and(|m| m.advanced))
            .map(str::to_string)
            .collect();
        let mut app = Self {
            catalog,
            draft,
            path: path.to_path_buf(),
            is_new,
            screen: if is_new { Screen::Start } else { Screen::Form },
            popup: None,
            use_case: None,
            mode: Mode::All,
            show_all: false,
            folded,
            cursor: 0,
            help_scroll: 0,
            start_sel: 0,
            review_banner: false,
            review_scroll: 0,
            review_max_scroll: std::cell::Cell::new(0),
            guided: None,
            guided_sel: 0,
            notice: None,
            probe: None,
            probe_running: false,
            pending_assist: None,
            bench: Bench::Idle,
            bench_draft: None,
            save: SaveState {
                path: path.display().to_string(),
                options: WriteOptions::default(),
                focus: 3,
                exists: path.exists(),
                outcome: None,
            },
            quit: false,
            resolved: BTreeMap::new(),
            set: BTreeMap::new(),
            live: None,
        };
        app.refresh();
        app
    }

    /// Reads `path` (a missing file is a new one) and opens the form on it.
    pub fn open(path: &Path) -> Result<Self, LoadError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::new(path, Some(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::new(path, None),
            Err(source) => Err(LoadError::Read {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Rebuilds the value caches after the draft changed.
    fn refresh(&mut self) {
        let mut set = BTreeMap::new();
        if let Ok(t) = self.draft.values() {
            flatten(&self.catalog, "", &t, &mut set);
        }
        let mut resolved = BTreeMap::new();
        for f in self.catalog.fields() {
            if f.kind == FieldKind::Value
                && let Some(d) = &f.default
            {
                resolved.insert(f.path.clone(), d.clone());
            }
        }
        resolved.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.set = set;
        self.resolved = resolved;
    }

    // ---- queries -----------------------------------------------------------------------

    /// The value the draft sets for `path`, if any.
    pub fn set_value(&self, path: &str) -> Option<&Value> {
        self.set.get(path)
    }

    /// The value in effect for `path`: the draft's, else the documented default.
    pub fn resolved_value(&self, path: &str) -> Option<&Value> {
        self.resolved.get(path)
    }

    pub fn dirty(&self) -> bool {
        !self.draft.touched().is_empty()
    }

    pub fn issues(&self) -> Vec<Issue> {
        self.draft.issues()
    }

    /// Whether `path` applies to the current mode (`applies_to` empty means every command).
    fn applies(&self, applies_to: &[Command]) -> bool {
        applies_to.is_empty() || applies_to.iter().any(|c| self.mode.commands().contains(c))
    }

    /// Why `path` is hidden, if it is: `None` means shown.
    pub fn hidden_reason(&self, f: &Field) -> Option<&'static str> {
        let section = f.path.split('.').next().unwrap_or("");
        let section_ok = self
            .catalog
            .section(section)
            .is_none_or(|s| self.applies(&s.applies_to));
        if !section_ok || !self.applies(&f.applies_to) {
            return Some("other mode");
        }
        if !self.catalog.is_visible(&f.path, &self.resolved) {
            return Some("not applicable to the current choices");
        }
        None
    }

    pub fn is_required(&self, f: &Field) -> bool {
        self.mode
            .commands()
            .iter()
            .any(|c| self.catalog.is_required(&f.path, *c, &self.resolved))
    }

    /// The list rows in display order.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for section in self.catalog.sections() {
            let meta = self.catalog.section(section);
            let fields: Vec<&Field> = self
                .catalog
                .fields()
                .iter()
                .filter(|f| f.path.split('.').next() == Some(section))
                // A key whose widget replaces the row (the presets) has no form row.
                .filter(|f| f.widget.is_none_or(|w| !w.replaces_row()))
                .filter(|f| self.show_all || self.hidden_reason(f).is_none())
                .collect();
            let section_hidden = meta.is_some_and(|m| !self.applies(&m.applies_to));
            if fields.is_empty() || (section_hidden && !self.show_all) {
                continue;
            }
            rows.push(Row::Section(section.to_string()));
            if self.folded.contains(section) {
                continue;
            }
            rows.extend(fields.into_iter().map(|f| Row::Field(f.path.clone())));
        }
        rows
    }

    pub fn focused(&self) -> Option<Row> {
        self.rows().get(self.cursor).cloned()
    }

    pub fn focused_field(&self) -> Option<&Field> {
        match self.focused()? {
            Row::Field(p) => self.catalog.field(&p),
            Row::Section(_) => None,
        }
    }

    /// Findings of the capability pre-check, when an ALSA probe is available.
    pub fn capability_findings(&self) -> Vec<CapabilityFinding> {
        let Some(Ok(alsa)) = self.probe.as_ref().map(|p| &p.alsa) else {
            return Vec::new();
        };
        if self.draft.has_errors() {
            return Vec::new();
        }
        capability::check(self.draft.settings(), alsa)
    }

    /// The preset bundle whose values all match the draft's resolved values.
    pub fn matching_preset(&self, assist_id: &str) -> Option<String> {
        let a = self.catalog.assist(assist_id)?;
        a.presets
            .iter()
            .find(|p| {
                p.values.iter().all(|(k, v)| {
                    let v = normalized(&self.catalog, k, v);
                    self.resolved.get(k).is_some_and(|r| same(r, &v))
                })
            })
            .map(|p| p.label.clone())
    }

    pub fn bench_is_stale(&self) -> bool {
        self.bench_draft.as_ref().is_some_and(|d| d != &self.draft)
    }

    // ---- navigation helpers -------------------------------------------------------------

    fn clamp(&mut self) {
        let n = self.rows().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
    }

    /// Moves the cursor to `path`, unfolding its section and showing hidden keys if needed.
    pub fn goto_field(&mut self, path: &str) {
        self.screen = Screen::Form;
        self.review_banner = false;
        let section = path.split('.').next().unwrap_or("").to_string();
        self.folded.remove(&section);
        // An issue about a whole section (`target`) lands on the section row.
        let want = if self.catalog.field(path).is_some() {
            Row::Field(path.to_string())
        } else {
            Row::Section(section)
        };
        if !self.rows().contains(&want) {
            self.show_all = true;
        }
        if let Some(i) = self.rows().iter().position(|r| *r == want) {
            self.cursor = i;
        }
    }

    fn set_use_case(&mut self, u: Option<UseCase>) {
        self.use_case = u;
        self.mode = Mode::for_use_case(u);
        self.clamp();
    }

    // ---- editing ------------------------------------------------------------------------

    /// Sets every edit or none: the first failure restores the draft as it was, so a batch
    /// never leaves half its keys applied. A restored draft is unchanged, so live mode is not
    /// told about an edit (it would have nothing to push).
    fn apply(&mut self, edits: &[(String, Value)]) -> Result<(), String> {
        let before = self.draft.clone();
        let mut failed = None;
        for (path, v) in edits {
            if let Err(e) = self.draft.set(path, v) {
                failed = Some(format!("{path}: {e}"));
                break;
            }
        }
        if failed.is_some() {
            self.draft = before;
        }
        self.refresh();
        if failed.is_none() {
            self.live_edited();
        }
        self.clamp();
        failed.map_or(Ok(()), Err)
    }

    fn unset(&mut self, path: &str) {
        if let Err(e) = self.draft.unset(path) {
            self.notice = Some(format!("{path}: {e}"));
        }
        self.refresh();
        self.live_edited();
        self.clamp();
    }

    /// Opens the editor for the focused field.
    fn edit_focused(&mut self) {
        let Some(f) = self.focused_field().cloned() else {
            return;
        };
        if f.kind == FieldKind::Group {
            return;
        }
        if matches!(
            f.widget,
            Some(Widget::EqPresetRef | Widget::ConvolutionPresetRef)
        ) {
            self.popup = Some(self.preset_picker(&f));
        } else if !f.options.is_empty() {
            let recommended = self
                .use_case
                .and_then(|u| f.recommended.get(&u).map(|r| (u, option_text(&r.value))));
            let visible: Vec<(usize, &audigma_settings::meta::OptionMeta)> = f
                .options
                .iter()
                .enumerate()
                .filter(|(_, o)| o.show_if.as_ref().is_none_or(|c| c.eval(&self.resolved)))
                .collect();
            let mut items: Vec<ListItem> = visible
                .iter()
                .map(|(i, o)| {
                    let mut label = option_label(&o.key, &o.label);
                    if let Some((u, Some(r))) = &recommended
                        && *r == o.key
                    {
                        label.push_str(&format!(" (Recommended for {})", use_case_label(*u)));
                    }
                    ListItem {
                        label,
                        summary: o.summary.clone(),
                        option: Some(*i),
                        action: ListAction::Set(vec![(f.path.clone(), option_value(&o.key))]),
                    }
                })
                .collect();
            if let Some(n) = &f.also_integer {
                items.push(ListItem {
                    label: n.label.clone(),
                    summary: n.summary.clone(),
                    option: None,
                    action: ListAction::Integer(f.path.clone()),
                });
            }
            // Cursor: the value the draft sets, else the use case's recommendation, else the
            // schema default, else the first item.
            let target = self
                .set
                .get(&f.path)
                .and_then(option_text)
                .or_else(|| recommended.and_then(|(_, r)| r))
                .or_else(|| f.default.as_ref().and_then(option_text));
            let sel = target
                .and_then(|t| visible.iter().position(|(_, o)| o.key == t))
                .unwrap_or(0);
            self.popup = Some(Popup::List {
                title: f.key.clone(),
                items,
                sel,
            });
        } else if is_bool_field(&f) {
            let now = self
                .set
                .get(&f.path)
                .and_then(Value::as_bool)
                .or_else(|| {
                    let u = self.use_case?;
                    f.recommended.get(&u)?.value.as_bool()
                })
                .or_else(|| f.default.as_ref().and_then(Value::as_bool));
            let rec = self
                .use_case
                .and_then(|u| Some((u, f.recommended.get(&u)?.value.as_bool()?)));
            let items = [true, false]
                .into_iter()
                .map(|b| ListItem {
                    label: match rec {
                        Some((u, r)) if r == b => {
                            format!("{b} (Recommended for {})", use_case_label(u))
                        }
                        _ => b.to_string(),
                    },
                    summary: String::new(),
                    option: None,
                    action: ListAction::Set(vec![(f.path.clone(), Value::Bool(b))]),
                })
                .collect();
            self.popup = Some(Popup::List {
                title: f.key.clone(),
                items,
                sel: usize::from(now == Some(false)),
            });
        } else {
            let buf = self.set.get(&f.path).map(input_text).unwrap_or_default();
            self.popup = Some(Popup::Input {
                title: f.key.clone(),
                hint: input_hint(&f),
                buf,
                error: None,
                target: InputTarget::Field,
                path: f.path.clone(),
                integer_only: false,
            });
        }
    }

    /// The list for an EQ slot: `off`, then the presets the draft defines, in name order.
    fn preset_picker(&self, f: &Field) -> Popup {
        let item = |label: &str, summary: &str| ListItem {
            label: label.to_string(),
            summary: summary.to_string(),
            option: None,
            action: ListAction::Set(vec![(f.path.clone(), Value::String(label.to_string()))]),
        };
        let mut items = vec![item(EQ_SLOT_OFF, "No preset in this slot")];
        if f.widget == Some(Widget::ConvolutionPresetRef) {
            let presets = &self.draft.settings().convolution_config().presets;
            items.extend(
                presets
                    .iter()
                    .map(|(name, p)| item(name, p.description.as_deref().unwrap_or_default())),
            );
            items.push(ListItem {
                label: "Import impulse response…".into(),
                summary: "Create a preset from WAV or FLAC file(s) and select it".into(),
                option: None,
                action: ListAction::ImportImpulse(f.path.clone()),
            });
        } else {
            let presets = &self.draft.settings().eq_config().presets;
            items.extend(
                presets
                    .iter()
                    .map(|(name, p)| item(name, p.description.as_deref().unwrap_or_default())),
            );
            items.push(ListItem {
                label: "Import APO / AutoEQ file…".into(),
                summary: "Create a preset from a file and select it in this slot".into(),
                option: None,
                action: ListAction::ImportFile(f.path.clone()),
            });
        }
        let sel = self
            .set
            .get(&f.path)
            .and_then(Value::as_str)
            .and_then(|v| items.iter().position(|i| i.label == v))
            .unwrap_or(0);
        Popup::List {
            title: f.key.clone(),
            items,
            sel,
        }
    }

    fn open_assist(&mut self) -> Vec<Effect> {
        let Some(f) = self.focused_field().cloned() else {
            return Vec::new();
        };
        let mut effects = Vec::new();
        for id in &f.assist {
            let Some(a) = self.catalog.assist(id).cloned() else {
                continue;
            };
            match (id.as_str(), a.kind) {
                ("alsa-detect", _) | ("pipewire-sinks", _) => {
                    // Device lists are never reused: every press probes again, and the
                    // modal opens from `on_probe` once the fresh report arrives.
                    self.pending_assist = Some((id.clone(), f.path.clone()));
                    if !self.probe_running {
                        self.probe_running = true;
                        effects.push(Effect::Probe);
                    }
                    self.notice = Some("Probing devices...".into());
                    return effects;
                }
                (_, AssistKind::Preset) => {
                    let items = a
                        .presets
                        .iter()
                        .map(|p| ListItem {
                            label: p.label.clone(),
                            summary: p.summary.clone(),
                            option: None,
                            action: ListAction::Set(
                                p.values
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.clone()))
                                    .collect(),
                            ),
                        })
                        .collect();
                    self.popup = Some(Popup::List {
                        title: a.label.clone(),
                        items,
                        sel: 0,
                    });
                    return effects;
                }
                _ => {}
            }
        }
        self.notice = Some("No assist for this key here.".into());
        effects
    }

    fn assist_list(&self, id: &str, f: &Field) -> Option<Popup> {
        let probe = self.probe.as_ref()?;
        let mut items = Vec::new();
        let is_alsa_device = id == "alsa-detect" && f.path == "output.device";
        if is_alsa_device {
            match &probe.alsa {
                Ok(r) => {
                    for c in &r.cards {
                        for d in &c.devices {
                            let mut s = format!("{} / {}", c.longname, d.name);
                            if d.is_busy {
                                s.push_str(" (busy)");
                            }
                            items.push(ListItem {
                                label: d.device_path.clone(),
                                summary: s,
                                option: None,
                                action: ListAction::Set(vec![(
                                    "output.device".into(),
                                    Value::String(d.device_path.clone()),
                                )]),
                            });
                        }
                    }
                }
                Err(e) => return Some(message_list("ALSA probe failed", e)),
            }
        } else if id == "pipewire-sinks" {
            match &probe.pipewire {
                Ok(r) => {
                    for s in &r.sinks {
                        items.push(ListItem {
                            label: s.node_name.clone(),
                            summary: s.description.clone().unwrap_or_default(),
                            option: None,
                            action: ListAction::Set(vec![(
                                "output.target_node".into(),
                                Value::String(s.node_name.clone()),
                            )]),
                        });
                    }
                }
                Err(e) => return Some(message_list("PipeWire probe failed", e)),
            }
        } else {
            return None;
        }
        if items.is_empty() {
            return Some(message_list("Nothing found", "The probe found no devices."));
        }
        Some(Popup::List {
            title: if is_alsa_device {
                "ALSA devices".into()
            } else {
                "PipeWire sinks".into()
            },
            items,
            sel: 0,
        })
    }

    // ---- guided setup -------------------------------------------------------------------

    /// The current guided step, ready to draw.
    pub fn guided_view(&self) -> Option<StepView> {
        let g = self.guided.as_ref()?;
        Some(g.view(&self.catalog, &self.draft, self.probe.as_ref()))
    }

    /// Puts the guided cursor on the step's preselected choice.
    fn guided_sync(&mut self) {
        if let Some(v) = self.guided_view() {
            self.guided_sel = v.selected;
        }
    }

    /// Whether a guided benchmark sweep is running.
    pub fn discovering(&self) -> bool {
        self.guided.as_ref().is_some_and(|g| g.discovery.active)
    }

    fn guided_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(view) = self.guided_view() else {
            self.screen = Screen::Form;
            return Vec::new();
        };
        let discovering = self.discovering();
        let has_results = view.kind == StepKind::Discover
            && self
                .guided
                .as_ref()
                .is_some_and(|g| !g.discovery.is_empty());
        let last = view.choices.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('q') if !discovering => return self.request_quit(),
            KeyCode::Esc => {
                if discovering {
                    return vec![Effect::CancelBenchmark];
                }
                self.popup = Some(Popup::ConfirmSkip);
            }
            KeyCode::Up | KeyCode::Char('k') => self.guided_sel = self.guided_sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.guided_sel = (self.guided_sel + 1).min(last),
            KeyCode::Backspace | KeyCode::Char('b') if !discovering => {
                if let Some(g) = self.guided.as_mut()
                    && g.back(&mut self.draft)
                {
                    self.refresh();
                    self.sync_use_case();
                    self.guided_sync();
                }
            }
            KeyCode::Char('r') if !discovering => {
                if has_results {
                    return self.guided_answer("run");
                }
                if matches!(view.kind, StepKind::AlsaDevice | StepKind::PipewireSink) {
                    return self.guided_probe();
                }
            }
            KeyCode::Enter if !discovering && !view.waiting_for_probe => {
                if has_results {
                    return self.guided_answer("continue");
                }
                let Some(c) = view.choices.get(self.guided_sel) else {
                    return Vec::new();
                };
                if let Some(why) = &c.disabled {
                    self.notice = Some(why.clone());
                } else {
                    return self.guided_answer(&c.key.clone());
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn guided_probe(&mut self) -> Vec<Effect> {
        self.probe = None;
        if self.probe_running {
            return Vec::new();
        }
        self.probe_running = true;
        vec![Effect::Probe]
    }

    fn guided_answer(&mut self, key: &str) -> Vec<Effect> {
        let Some(g) = self.guided.as_mut() else {
            return Vec::new();
        };
        let result = g.answer(&self.catalog, &mut self.draft, self.probe.as_ref(), key);
        self.refresh();
        self.sync_use_case();
        match result {
            Err(e) => {
                self.notice = Some(e);
                Vec::new()
            }
            Ok(Outcome::Next) => {
                self.guided_sync();
                Vec::new()
            }
            Ok(Outcome::NeedsProbe) => {
                self.guided_sel = 0;
                self.guided_probe()
            }
            Ok(Outcome::StartBenchmark(s)) => vec![Effect::StartBenchmark(s)],
            Ok(Outcome::Done) => {
                self.leave_guided(true);
                Vec::new()
            }
        }
    }

    /// Takes the guided use case into the form's mode.
    fn sync_use_case(&mut self) {
        if let Some(g) = &self.guided {
            let u = g.use_case;
            if u != self.use_case {
                self.set_use_case(u);
            }
        }
    }

    /// Ends guided setup. `done`: the flow ran to the end (recommendations are in the draft).
    fn leave_guided(&mut self, done: bool) {
        self.guided = None;
        self.refresh();
        self.clamp();
        if done && self.use_case == Some(UseCase::OfflineConversion) {
            self.goto_field("offline");
            self.notice = Some("Guided setup done. The rest takes its defaults.".into());
        } else if done {
            self.screen = Screen::Review;
            self.review_scroll = 0;
            self.review_banner = true;
        } else {
            self.screen = Screen::Form;
        }
    }

    // ---- runner callbacks ---------------------------------------------------------------

    pub fn on_probe(&mut self, report: ProbeReport) {
        self.probe_running = false;
        self.probe = Some(report);
        self.notice = Some("Device probe finished.".into());
        if self.guided.is_some() {
            self.notice = None;
            self.guided_sync();
        }
        // Open the assist that asked for this probe, if the user is still on that key.
        if let Some((id, path)) = self.pending_assist.take() {
            let still_there =
                self.popup.is_none() && self.focused_field().is_some_and(|f| f.path == path);
            if still_there
                && let Some(f) = self.focused_field().cloned()
                && let Some(p) = self.assist_list(&id, &f)
            {
                self.notice = None;
                self.popup = Some(p);
            }
        }
    }

    /// Feeds a benchmark event. A guided sweep may ask for the next tier's benchmark.
    pub fn on_bench(&mut self, ev: BenchmarkEvent) -> Vec<Effect> {
        if let Some(g) = self.guided.as_mut().filter(|g| g.discovery.active) {
            return match g.on_discovery(&self.catalog, &self.draft, self.probe.as_ref(), &ev) {
                DiscoveryNext::StartBenchmark(s) => vec![Effect::StartBenchmark(s)],
                DiscoveryNext::Nothing => Vec::new(),
                DiscoveryNext::Finished => {
                    self.guided_sync();
                    Vec::new()
                }
            };
        }
        self.bench = match ev {
            BenchmarkEvent::Progress { stage, fraction } => Bench::Running { stage, fraction },
            BenchmarkEvent::Finished(r) => Bench::Done(r),
            BenchmarkEvent::Failed(m) => Bench::Failed(m),
            BenchmarkEvent::Cancelled => Bench::Cancelled,
        };
        Vec::new()
    }

    // ---- keys ---------------------------------------------------------------------------

    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        self.notice = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return self.request_quit();
        }
        if self.popup.is_some() {
            return self.popup_key(key);
        }
        match self.screen {
            Screen::Start => self.start_key(key),
            Screen::Guided => self.guided_key(key),
            Screen::Form => self.form_key(key),
            Screen::Review => self.review_key(key),
            Screen::Save => self.save_key(key),
            Screen::Apply => {
                self.apply_key(key);
                Vec::new()
            }
            Screen::Conflict => {
                self.conflict_key(key);
                Vec::new()
            }
        }
    }

    fn request_quit(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if matches!(self.bench, Bench::Running { .. }) || self.discovering() {
            effects.push(Effect::CancelBenchmark);
        }
        self.live_flush();
        let loses_work = if self.live.is_some() {
            self.live_unapplied()
        } else {
            self.dirty() && !self.saved()
        };
        if loses_work {
            self.popup = Some(Popup::ConfirmQuit);
        } else {
            self.quit = true;
        }
        effects
    }

    fn saved(&self) -> bool {
        matches!(self.save.outcome, Some(Ok(_)))
    }

    fn start_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.start_sel = 0,
            KeyCode::Down | KeyCode::Char('j') => self.start_sel = 1,
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Enter => {
                if self.start_sel == 0 {
                    self.guided = Some(Guided::new());
                    self.screen = Screen::Guided;
                    self.guided_sync();
                } else {
                    self.screen = Screen::Form;
                    self.popup = Some(Popup::UseCase { sel: 0 });
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn form_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let before = (self.cursor, self.popup.is_some());
        let effects = self.form_key_inner(key);
        if before.0 != self.cursor {
            self.help_scroll = 0;
        }
        effects
    }

    fn form_key_inner(&mut self, key: KeyEvent) -> Vec<Effect> {
        let n = self.rows().len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(n.saturating_sub(1));
            }
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(10),
            KeyCode::PageDown => self.cursor = (self.cursor + 10).min(n.saturating_sub(1)),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = n.saturating_sub(1),
            KeyCode::Left | KeyCode::Right => {
                if let Some(Row::Section(s)) = self.focused() {
                    self.toggle_fold(&s, key.code == KeyCode::Left);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.focused() {
                Some(Row::Section(s)) => {
                    let fold = !self.folded.contains(&s);
                    self.toggle_fold(&s, fold);
                }
                Some(Row::Field(_)) => self.edit_focused(),
                None => {}
            },
            KeyCode::Backspace | KeyCode::Delete => {
                if let Some(Row::Field(p)) = self.focused()
                    && self.set.contains_key(&p)
                {
                    self.unset(&p);
                }
            }
            KeyCode::Char(']') => self.help_scroll = self.help_scroll.saturating_add(3),
            KeyCode::Char('[') => self.help_scroll = self.help_scroll.saturating_sub(3),
            code if self.live_form_key(code) => {}
            KeyCode::Char('a') => return self.open_assist(),
            KeyCode::Char('u') => {
                let sel = self
                    .use_case
                    .and_then(|u| USE_CASES.iter().position(|(c, _)| *c == u))
                    .unwrap_or(0);
                self.popup = Some(Popup::UseCase { sel });
            }
            KeyCode::Char('m') => {
                self.mode = self.mode.next();
                self.clamp();
            }
            KeyCode::Char('*') => {
                self.show_all = !self.show_all;
                self.clamp();
            }
            KeyCode::Char('r') | KeyCode::F(2) => {
                self.live_sync();
                self.screen = Screen::Review;
                self.review_scroll = 0;
            }
            KeyCode::Char('q') | KeyCode::Esc => return self.request_quit(),
            _ => {}
        }
        Vec::new()
    }

    fn toggle_fold(&mut self, section: &str, fold: bool) {
        if fold {
            self.folded.insert(section.to_string());
        } else {
            self.folded.remove(section);
        }
        self.clamp();
    }

    fn review_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('f') => {
                if matches!(self.bench, Bench::Running { .. }) {
                    return vec![Effect::CancelBenchmark];
                }
                self.screen = Screen::Form;
                self.review_banner = false;
            }
            KeyCode::Char('g') => {
                if let Some(path) = self.issues().into_iter().find_map(|i| i.path) {
                    self.goto_field(&path);
                }
            }
            KeyCode::Char('p') => {
                if !self.probe_running {
                    self.probe_running = true;
                    return vec![Effect::Probe];
                }
            }
            KeyCode::Char('b') if self.live.is_some() => {
                self.notice =
                    Some("Validating is off while editing a running daemon: it would compete with the audio.".into());
            }
            KeyCode::Char('b') => {
                if self.draft.has_errors() {
                    self.notice = Some("Fix the errors before validating.".into());
                } else if !matches!(self.bench, Bench::Running { .. }) {
                    self.bench = Bench::Running {
                        stage: Stage::EndToEnd,
                        fraction: 0.0,
                    };
                    self.bench_draft = Some(self.draft.clone());
                    return vec![Effect::StartBenchmark(Box::new(
                        self.draft.settings().clone(),
                    ))];
                }
            }
            KeyCode::Char('c') => {
                if matches!(self.bench, Bench::Running { .. }) {
                    return vec![Effect::CancelBenchmark];
                }
            }
            KeyCode::Char('s') | KeyCode::Enter if self.live.is_some() => self.open_apply(),
            KeyCode::Char('s') | KeyCode::Enter => {
                if self.draft.has_errors() {
                    self.notice = Some("Fix the errors before saving.".into());
                } else {
                    self.screen = Screen::Save;
                    self.save.exists = Path::new(&self.save.path).exists();
                }
            }
            KeyCode::Down => self.scroll_review(1),
            KeyCode::Up => self.scroll_review(-1),
            KeyCode::PageDown => self.scroll_review(10),
            KeyCode::PageUp => self.scroll_review(-10),
            KeyCode::Home => self.review_scroll = 0,
            KeyCode::End => self.review_scroll = self.review_max_scroll.get(),
            KeyCode::Char('q') => return self.request_quit(),
            _ => {}
        }
        Vec::new()
    }

    fn scroll_review(&mut self, delta: i32) {
        let max = i32::from(self.review_max_scroll.get());
        let next = (i32::from(self.review_scroll) + delta).clamp(0, max);
        self.review_scroll = next as u16;
    }

    fn save_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if self.saved() {
            if matches!(key.code, KeyCode::Char('q') | KeyCode::Enter | KeyCode::Esc) {
                self.quit = true;
            }
            return Vec::new();
        }
        match key.code {
            KeyCode::Esc => self.screen = Screen::Review,
            KeyCode::Up | KeyCode::Char('k') => self.save.focus = self.save.focus.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.save.focus = (self.save.focus + 1).min(3);
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter => {
                match self.save.focus {
                    0 if key.code == KeyCode::Enter => {
                        self.popup = Some(Popup::Input {
                            title: "Write to".into(),
                            hint: "Path of the configuration file.".into(),
                            buf: self.save.path.clone(),
                            error: None,
                            target: InputTarget::SavePath,
                            path: String::new(),
                            integer_only: false,
                        });
                    }
                    1 => self.save.options.only_changed = !self.save.options.only_changed,
                    2 => {
                        self.save.options.comment_level =
                            match (self.save.options.comment_level, key.code == KeyCode::Left) {
                                (CommentLevel::None, false) | (CommentLevel::Full, true) => {
                                    CommentLevel::Brief
                                }
                                (CommentLevel::Brief, false) | (CommentLevel::None, true) => {
                                    CommentLevel::Full
                                }
                                (CommentLevel::Full, false) | (CommentLevel::Brief, true) => {
                                    CommentLevel::None
                                }
                            };
                    }
                    3 if key.code == KeyCode::Enter => self.do_save(),
                    _ => {}
                }
            }
            KeyCode::Char('q') => return self.request_quit(),
            _ => {}
        }
        Vec::new()
    }

    fn do_save(&mut self) {
        let path = PathBuf::from(&self.save.path);
        self.save.outcome =
            Some(save(&self.draft, &path, &self.save.options).map_err(|e| e.to_string()));
    }

    fn popup_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(popup) = self.popup.take() else {
            return Vec::new();
        };
        match popup {
            Popup::ConfirmQuit => {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Enter => self.quit = true,
                    _ => {}
                }
                Vec::new()
            }
            Popup::ConfirmSkip => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
                    self.leave_guided(false);
                }
                Vec::new()
            }
            Popup::UseCase { mut sel } => {
                let last = USE_CASES.len() + 1; // "no use case" and "skip" share the last row
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => sel = (sel + 1).min(last - 1),
                    KeyCode::Esc => {
                        return Vec::new();
                    }
                    KeyCode::Enter => {
                        self.set_use_case(USE_CASES.get(sel).map(|(u, _)| *u));
                        return Vec::new();
                    }
                    _ => {}
                }
                self.popup = Some(Popup::UseCase { sel });
                Vec::new()
            }
            Popup::List {
                title,
                items,
                mut sel,
            } => {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => {
                        sel = (sel + 1).min(items.len().saturating_sub(1));
                    }
                    KeyCode::Esc => return Vec::new(),
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        let action = items[sel].action.clone();
                        self.run_action(action);
                        return Vec::new();
                    }
                    _ => {}
                }
                self.popup = Some(Popup::List { title, items, sel });
                Vec::new()
            }
            Popup::Input {
                title,
                hint,
                mut buf,
                mut error,
                target,
                path,
                integer_only,
            } => {
                match key.code {
                    KeyCode::Esc => return Vec::new(),
                    KeyCode::Backspace => {
                        buf.pop();
                        error = None;
                    }
                    KeyCode::Char(c) => {
                        buf.push(c);
                        error = None;
                    }
                    KeyCode::Enter => match &target {
                        InputTarget::SavePath => {
                            if !buf.trim().is_empty() {
                                let home = std::env::var_os("HOME");
                                let path = expand_path(buf.trim(), home.as_deref().map(Path::new));
                                self.save.path = path.display().to_string();
                                self.save.exists = path.exists();
                            }
                            return Vec::new();
                        }
                        InputTarget::Field => match self.commit_input(&path, &buf, integer_only) {
                            Ok(()) => return Vec::new(),
                            Err(e) => error = Some(e),
                        },
                        InputTarget::ImportPath { slot } => {
                            match self.commit_import_path(slot, &buf) {
                                Ok(next) => {
                                    self.popup = Some(next);
                                    return Vec::new();
                                }
                                Err(e) => error = Some(e),
                            }
                        }
                        InputTarget::IrPath { slot } => match self.commit_ir_path(slot, &buf) {
                            Ok(next) => {
                                self.popup = Some(next);
                                return Vec::new();
                            }
                            Err(e) => error = Some(e),
                        },
                        InputTarget::IrName(pending) => match self.commit_ir_name(pending, &buf) {
                            Ok(next) => {
                                self.popup = next;
                                return Vec::new();
                            }
                            Err(e) => error = Some(e),
                        },
                        InputTarget::ImportName(pending) => {
                            match self.commit_import_name(pending, &buf) {
                                Ok(next) => {
                                    self.popup = next;
                                    return Vec::new();
                                }
                                Err(e) => error = Some(e),
                            }
                        }
                    },
                    _ => {}
                }
                self.popup = Some(Popup::Input {
                    title,
                    hint,
                    buf,
                    error,
                    target,
                    path,
                    integer_only,
                });
                Vec::new()
            }
            Popup::ConfirmReplace { pending, name, sel } => {
                self.replace_key(key, pending, name, sel);
                Vec::new()
            }
            Popup::ConfirmReplaceIr { pending, name, sel } => {
                self.replace_ir_key(key, pending, name, sel);
                Vec::new()
            }
        }
    }

    fn run_action(&mut self, action: ListAction) {
        match action {
            ListAction::Set(edits) => {
                if let Err(e) = self.apply(&edits) {
                    self.notice = Some(e);
                }
            }
            ListAction::ImportFile(slot) => {
                self.popup = Some(Popup::Input {
                    title: "Import APO / AutoEQ file".into(),
                    hint: "Path to an Equalizer APO or AutoEQ file, such as ParametricEQ.txt. ~ is your home folder."
                        .into(),
                    buf: String::new(),
                    error: None,
                    target: InputTarget::ImportPath { slot },
                    path: String::new(),
                    integer_only: false,
                });
            }
            ListAction::ImportImpulse(slot) => self.popup = Some(import_ir::path_popup(slot)),
            ListAction::Unset(p) => self.unset(&p),
            ListAction::Close => {}
            ListAction::Integer(path) => {
                let range = self
                    .catalog
                    .field(&path)
                    .and_then(|f| f.also_integer.as_ref())
                    .map(|n| format!("A whole number from {} to {}.", n.range[0], n.range[1]))
                    .unwrap_or_default();
                let buf = self
                    .set
                    .get(&path)
                    .filter(|v| v.is_i64() || v.is_u64())
                    .map(input_text)
                    .unwrap_or_default();
                self.popup = Some(Popup::Input {
                    title: path.rsplit('.').next().unwrap_or("").to_string(),
                    hint: range,
                    buf,
                    error: None,
                    target: InputTarget::Field,
                    path,
                    integer_only: true,
                });
            }
        }
    }

    /// Parses the typed text and sets the key; the error is shown in the popup.
    fn commit_input(&mut self, path: &str, text: &str, integer_only: bool) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            self.unset(path);
            return Ok(());
        }
        let value = if integer_only {
            text.parse::<i64>()
                .map(Value::from)
                .map_err(|_| "Enter a whole number.".to_string())?
        } else {
            parse_input(text)
        };
        if let (Some([lo, hi]), Some(x)) = (
            self.catalog.field(path).and_then(|f| f.range),
            value.as_f64(),
        ) && (x < lo || x > hi)
        {
            return Err(format!(
                "Must be between {} and {}.",
                show_num(lo),
                show_num(hi)
            ));
        }
        self.draft.set(path, &value).map_err(|e| e.to_string())?;
        self.refresh();
        self.clamp();
        self.live_edited();
        Ok(())
    }
}

/// `key - Label`, as the picker shows an option (just the label when they read the same).
fn option_label(key: &str, label: &str) -> String {
    if key.eq_ignore_ascii_case(label) {
        label.to_string()
    } else {
        format!("{key} - {label}")
    }
}

fn message_list(title: &str, body: &str) -> Popup {
    Popup::List {
        title: title.to_string(),
        items: vec![ListItem {
            label: "Close".into(),
            summary: body.to_string(),
            option: None,
            action: ListAction::Close,
        }],
        sel: 0,
    }
}

/// The JSON value of option `key`, typed like the key's current value (numbers and booleans
/// match by decimal text in the metadata).
fn option_value(key: &str) -> Value {
    if let Ok(i) = key.parse::<i64>() {
        return Value::from(i);
    }
    if let Ok(b) = key.parse::<bool>() {
        return Value::Bool(b);
    }
    Value::String(key.to_string())
}

/// `v` as the settings store it (`apodization = "gentle"` is kept as its 19 kHz edge).
fn normalized(catalog: &Catalog, path: &str, v: &Value) -> Value {
    let mut d = Draft::empty();
    if d.set(path, v).is_err() {
        return v.clone();
    }
    let mut flat = BTreeMap::new();
    if let Ok(t) = d.values() {
        flatten(catalog, "", &t, &mut flat);
    }
    flat.remove(path).unwrap_or_else(|| v.clone())
}

fn same(a: &Value, b: &Value) -> bool {
    match (option_text(a), option_text(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// Text shown when editing an existing value.
fn input_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Interprets typed text: a TOML value (number, boolean, array, quoted string) when it parses
/// as one, else a bare string.
pub fn parse_input(text: &str) -> Value {
    let probe = format!("v = {text}");
    match toml::from_str::<toml::Table>(&probe) {
        Ok(t) => t
            .get("v")
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or_else(|| Value::String(text.to_string())),
        Err(_) => Value::String(text.to_string()),
    }
}

fn input_hint(f: &Field) -> String {
    let mut parts = Vec::new();
    if let Some([lo, hi]) = f.range {
        parts.push(format!("Range: {} to {}.", show_num(lo), show_num(hi)));
    }
    match (&f.default, &f.default_text) {
        (Some(d), _) => parts.push(format!("Default: {}.", show_value(d))),
        (None, Some(t)) => parts.push(format!("Default: {t}.")),
        _ => {}
    }
    parts.push("Empty resets to the default.".into());
    parts.join(" ")
}

fn show_num(x: f64) -> String {
    if x.fract() == 0.0 {
        format!("{}", x as i64)
    } else {
        x.to_string()
    }
}
