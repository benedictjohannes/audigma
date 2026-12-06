//! Importing impulse-response files into a convolution preset (`docs/processing/Convolution.md §8`).
//!
//! The flow is the EQ import's: path popup, name popup, and a replace confirmation when the name
//! or an `ir/` file is taken. The validation and the writes are the web import's
//! ([`crate::web::convolution::prepare`] and [`Prepared::commit`](Prepared)); this module only
//! reads the typed host paths and feeds the draft. Reading the paths happens in the explicit
//! import action only, never while the form is browsed.

use std::path::Path;

use audigma_settings::{CONVOLUTION_PRESET_OFF, max_ir_file_bytes};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use serde_json::Value;

use super::import::{expand_path, name_problem};
use super::{App, InputTarget, Popup};
use crate::apo;
use crate::draft::Draft;
use crate::web::convolution::{
    ImportDraft, ImportEnv, ImportFailure, ImportFile, ImportRequest, Prepared, prepare,
};
use crate::web::session::ApiError;

/// Files read from the typed paths, waiting for a preset name.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingIr {
    /// The key path that selects the preset afterwards (`convolution.preset`).
    pub slot: String,
    /// One file without a position (a `file` preset), or one per channel position.
    pub files: Vec<(Option<String>, String, Vec<u8>)>,
    /// What the name popup shows as its hint.
    pub summary: String,
}

/// Splits what the user typed into `(position, path)` entries: one path, or `FL=path; FR=path`
/// with every entry carrying a position. A text where some entries lack `POS=` is one path.
fn parse_paths(text: &str) -> Vec<(Option<String>, &str)> {
    let entries: Vec<&str> = text
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .collect();
    let keyed: Option<Vec<(Option<String>, &str)>> = entries
        .iter()
        .map(|e| {
            let (pos, path) = e.split_once('=')?;
            let pos = pos.trim();
            (!pos.is_empty() && pos.bytes().all(|b| b.is_ascii_alphanumeric()))
                .then_some((Some(pos.to_string()), path.trim()))
        })
        .collect();
    keyed.unwrap_or_else(|| vec![(None, text.trim())])
}

/// Reads `path`, refusing a folder and a file over the loader's byte cap before reading it.
fn read_ir(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if meta.is_dir() {
        return Err(format!("{} is a folder, not a file.", path.display()));
    }
    if meta.len() > max_ir_file_bytes() {
        return Err(format!(
            "{} is larger than the {} byte limit.",
            path.display(),
            max_ir_file_bytes()
        ));
    }
    std::fs::read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))
}

fn name_popup(pending: Box<PendingIr>, buf: String, error: Option<String>) -> Popup {
    Popup::Input {
        title: "Preset name".into(),
        hint: pending.summary.clone(),
        buf,
        error,
        target: InputTarget::IrName(pending),
        path: String::new(),
        integer_only: false,
    }
}

/// The popup that asks for the file path(s) of an import into `slot`.
pub(super) fn path_popup(slot: String) -> Popup {
    Popup::Input {
        title: "Import impulse response".into(),
        hint: "Path to a WAV or FLAC file: mono for every channel, or one channel per input \
               channel. For one file per channel type FL=left.wav; FR=right.wav. ~ is your home \
               folder."
            .into(),
        buf: String::new(),
        error: None,
        target: InputTarget::IrPath { slot },
        path: String::new(),
        integer_only: false,
    }
}

/// The draft of the app as an [`ImportDraft`]: the preset and the selecting slot go in as one
/// batch, and the app is told of the change only once the files are in place.
struct AppDraft<'a> {
    app: &'a mut App,
    slot: &'a str,
    name: &'a str,
    before: Option<Draft>,
}

impl ImportDraft for AppDraft<'_> {
    fn set(&mut self, mut edits: Vec<(String, Value)>) -> Result<(), ApiError> {
        edits.push((self.slot.to_string(), Value::String(self.name.to_string())));
        let before = self.app.draft.clone();
        for (path, v) in &edits {
            if let Err(e) = self.app.draft.set(path, v) {
                self.app.draft = before;
                return Err(ApiError::new(format!("{path}: {e}")));
            }
        }
        self.before = Some(before);
        Ok(())
    }

    fn undo(&mut self) {
        if let Some(before) = self.before.take() {
            self.app.draft = before;
        }
    }

    fn done(&mut self) {
        self.app.refresh();
        self.app.live_edited();
        self.app.clamp();
    }
}

fn failure_text(f: ImportFailure) -> Result<String, ()> {
    match f {
        ImportFailure::Error(_, e) => Ok(e.error),
        ImportFailure::Exists(_) => Err(()),
    }
}

impl App {
    /// Enter on the path popup: reads the files, then offers the name popup.
    pub(super) fn commit_ir_path(&mut self, slot: &str, text: &str) -> Result<Popup, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Enter a file path.".into());
        }
        let home = std::env::var_os("HOME");
        let home = home.as_deref().map(Path::new);
        let mut files = Vec::new();
        for (position, typed) in parse_paths(text) {
            if typed.is_empty() {
                return Err("Enter a file path.".into());
            }
            let path = expand_path(typed, home);
            let bytes = read_ir(&path)?;
            let file_name = path
                .file_name()
                .map_or_else(|| typed.to_string(), |n| n.to_string_lossy().into_owned());
            files.push((position, file_name, bytes));
        }
        let name = apo::suggested_name(&files[0].1);
        let summary = match files.as_slice() {
            [(None, file, _)] => file.clone(),
            many => many
                .iter()
                .map(|(p, f, _)| format!("{}={f}", p.as_deref().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", "),
        };
        let pending = Box::new(PendingIr {
            slot: slot.to_string(),
            files,
            summary,
        });
        Ok(name_popup(pending, name, None))
    }

    /// Enter on the name popup: runs the import, or asks to replace (`Some`), or fails.
    /// `Ok(None)` means it was applied and the popup closes.
    pub(super) fn commit_ir_name(
        &mut self,
        pending: &PendingIr,
        text: &str,
    ) -> Result<Option<Popup>, String> {
        let name = text.trim();
        if let Some(problem) = name_problem(name) {
            return Err(problem.into());
        }
        match self.run_ir_import(pending, name, false) {
            Ok(()) => Ok(None),
            Err(f) => match failure_text(f) {
                Ok(text) => Err(text),
                Err(()) => Ok(Some(Popup::ConfirmReplaceIr {
                    pending: Box::new(pending.clone()),
                    name: name.to_string(),
                    sel: 1,
                })),
            },
        }
    }

    fn run_ir_import(
        &mut self,
        pending: &PendingIr,
        name: &str,
        overwrite: bool,
    ) -> Result<(), ImportFailure> {
        debug_assert_ne!(name, CONVOLUTION_PRESET_OFF);
        let env = ImportEnv::of(&self.path, self.draft.settings(), name);
        let req = ImportRequest {
            name: name.to_string(),
            description: None,
            overwrite,
            files: pending
                .files
                .iter()
                .map(|(position, file_name, bytes)| ImportFile {
                    position: position.clone(),
                    file_name: file_name.clone(),
                    bytes: bytes.clone(),
                })
                .collect(),
        };
        let prepared: Prepared = prepare(&env, req)?;
        prepared
            .commit(&mut AppDraft {
                app: self,
                slot: &pending.slot,
                name,
                before: None,
            })
            .map(|_| ())
    }

    /// A key on the replace confirmation of an impulse-response import.
    pub(super) fn replace_ir_key(
        &mut self,
        key: KeyEvent,
        pending: Box<PendingIr>,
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
                if let Err(f) = self.run_ir_import(&pending, &name, true) {
                    let text = failure_text(f).unwrap_or_else(|()| "Already exists.".into());
                    self.popup = Some(name_popup(pending, name, Some(text)));
                }
                return;
            }
            _ => {}
        }
        self.popup = Some(Popup::ConfirmReplaceIr { pending, name, sel });
    }
}
