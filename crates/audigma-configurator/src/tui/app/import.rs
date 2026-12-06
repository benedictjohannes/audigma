//! Importing an Equalizer APO / AutoEQ file into an EQ slot (`docs/processing/ParametricEq.md §9`).
//!
//! The flow is path popup, name popup, and a replace confirmation when the name is taken. The
//! parsed preset travels inside the popups ([`PendingImport`]), so nothing outlives the dialog.

use std::path::{Path, PathBuf};

use audigma_settings::{EQ_SLOT_OFF, EqPreset, is_valid_instance_name};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use serde_json::Value;

use super::{App, InputTarget, Popup};
use crate::apo::{self, ApoImport, ApoLineError, ApoLineNote, ApoPreamp};

/// The web body's cap for an imported file.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The longest preset name.
const NAME_MAX: usize = 32;

/// A parsed file waiting for a name.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingImport {
    /// The slot key path (`eq.primary` / `eq.overlay`) that selects the preset afterwards.
    pub slot: String,
    /// The preset to store, with its description set from the file name.
    pub preset: EqPreset,
    /// What the name popup shows as its hint.
    pub summary: String,
}

/// `text` with a leading `~` (alone, or before `/`) replaced by `home`. `~user/…`, a missing
/// home and every other text stay as typed; a relative path stays relative to the cwd.
pub fn expand_path(text: &str, home: Option<&Path>) -> PathBuf {
    match (home, text) {
        (Some(home), "~") => home.to_path_buf(),
        (Some(home), _) => text
            .strip_prefix("~/")
            .map_or_else(|| PathBuf::from(text), |rest| home.join(rest)),
        (None, _) => PathBuf::from(text),
    }
}

/// `Line 3: message`, as the web shows a line.
fn line_text(line: usize, message: &str) -> String {
    format!("Line {line}: {message}")
}

/// The first line error, then `+N more` on its own line when there are others.
fn errors_text(errors: &[ApoLineError]) -> String {
    let Some(first) = errors.first() else {
        return String::new();
    };
    let mut text = line_text(first.line, &first.message);
    if errors.len() > 1 {
        text.push_str(&format!("\n+{} more", errors.len() - 1));
    }
    text
}

/// `-6.4 dB` (U+2212 minus, at most 2 decimals) with ` on FL+FR` when channel-scoped.
fn preamp_text(p: &ApoPreamp) -> String {
    let mag = (p.gain_db.abs() * 100.0).round() / 100.0;
    let value = if mag == 0.0 || p.gain_db > 0.0 {
        format!("{mag}")
    } else {
        format!("\u{2212}{mag}")
    };
    let on = p
        .channels
        .as_ref()
        .filter(|c| !c.is_empty())
        .map(|c| format!(" on {}", c.join("+")))
        .unwrap_or_default();
    format!("{value} dB{on}")
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The name popup's hint: counts, the dropped preamps and the first note.
fn summary(filters: usize, preamps: &[ApoPreamp], notes: &[ApoLineNote]) -> String {
    let mut first = plural(filters, "filter", "filters");
    if !preamps.is_empty() {
        let list: Vec<String> = preamps.iter().map(preamp_text).collect();
        first.push_str(&format!(" · preamp {} dropped", list.join(", ")));
    }
    if !notes.is_empty() {
        first.push_str(&format!(" · {}", plural(notes.len(), "note", "notes")));
    }
    match notes.first() {
        Some(n) => format!("{first}\n{}", line_text(n.line, &n.message)),
        None => first,
    }
}

/// `preset` as TOML-storable JSON: `None` fields serialise as `null`, which TOML cannot hold.
fn preset_value(preset: &EqPreset) -> Result<Value, String> {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(o) => {
                o.retain(|_, m| !m.is_null());
                o.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v = serde_json::to_value(preset).map_err(|e| e.to_string())?;
    strip(&mut v);
    Ok(v)
}

/// Why `name` cannot name a preset, worded as the web does.
pub(super) fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Enter a name.")
    } else if name.len() > NAME_MAX {
        Some("At most 32 characters.")
    } else if name == EQ_SLOT_OFF {
        Some("\u{201c}off\u{201d} is reserved.")
    } else if !is_valid_instance_name(name) {
        Some("Use letters, digits, _ and - only.")
    } else {
        None
    }
}

/// The name popup for `pending`.
fn name_popup(pending: Box<PendingImport>, buf: String, error: Option<String>) -> Popup {
    Popup::Input {
        title: "Preset name".into(),
        hint: pending.summary.clone(),
        buf,
        error,
        target: InputTarget::ImportName(pending),
        path: String::new(),
        integer_only: false,
    }
}

/// Reads `path` as UTF-8 text of at most [`MAX_FILE_BYTES`].
fn read_text(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read the file: {e}"))?;
    if meta.is_dir() {
        return Err("This is a folder, not a file.".into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err("The file is larger than 1 MiB.".into());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read the file: {e}"))?;
    String::from_utf8(bytes).map_err(|_| "The file is not UTF-8 text.".into())
}

impl App {
    /// Enter on the path popup: reads and parses the file, then offers the name popup.
    pub(super) fn commit_import_path(&mut self, slot: &str, text: &str) -> Result<Popup, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Enter a file path.".into());
        }
        let home = std::env::var_os("HOME");
        let path = expand_path(text, home.as_deref().map(Path::new));
        let contents = read_text(&path)?;
        let positions = self
            .draft
            .settings()
            .input
            .clone()
            .unwrap_or_default()
            .resolved_channel_positions();
        let ApoImport {
            mut preset,
            preamps,
            notes,
        } = apo::parse(&contents, &positions).map_err(|e| errors_text(&e))?;
        let file_name = path
            .file_name()
            .map_or_else(|| text.to_string(), |n| n.to_string_lossy().into_owned());
        preset.description = Some(apo::suggested_description(&file_name));
        let pending = Box::new(PendingImport {
            slot: slot.to_string(),
            summary: summary(preset.filters.len(), &preamps, &notes),
            preset,
        });
        let name = apo::suggested_name(&file_name);
        Ok(name_popup(pending, name, None))
    }

    /// Enter on the name popup: applies the import, or asks to replace (`Some`), or fails.
    /// `Ok(None)` means it was applied and the popup closes.
    pub(super) fn commit_import_name(
        &mut self,
        pending: &PendingImport,
        text: &str,
    ) -> Result<Option<Popup>, String> {
        let name = text.trim();
        if let Some(problem) = name_problem(name) {
            return Err(problem.into());
        }
        if self.draft.settings().eq_config().presets.contains_key(name) {
            return Ok(Some(Popup::ConfirmReplace {
                pending: Box::new(pending.clone()),
                name: name.to_string(),
                sel: 1,
            }));
        }
        self.apply_import(pending, name).map(|()| None)
    }

    /// One batch: the preset and the slot that selects it.
    fn apply_import(&mut self, pending: &PendingImport, name: &str) -> Result<(), String> {
        let edits = [
            (format!("eq.presets.{name}"), preset_value(&pending.preset)?),
            (pending.slot.clone(), Value::String(name.to_string())),
        ];
        self.apply(&edits)
    }

    /// A key on the replace confirmation.
    pub(super) fn replace_key(
        &mut self,
        key: KeyEvent,
        pending: Box<PendingImport>,
        name: String,
        mut sel: usize,
    ) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => sel = (sel + 1).min(1),
            KeyCode::Esc => {
                self.popup = Some(name_popup(pending, name, None));
                return;
            }
            KeyCode::Enter if sel == 1 => {
                self.popup = Some(name_popup(pending, name, None));
                return;
            }
            KeyCode::Enter => {
                match self.apply_import(&pending, &name) {
                    Ok(()) => {}
                    Err(e) => self.popup = Some(name_popup(pending, name, Some(e))),
                }
                return;
            }
            _ => {}
        }
        self.popup = Some(Popup::ConfirmReplace { pending, name, sel });
    }
}
