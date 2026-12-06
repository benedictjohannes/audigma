//! Convolution (IR) plots and import for the web API.
//!
//! `GET /api/convolution/presets/{name}/response` loads a preset of the draft with the shared
//! loader ([`load_convolution`]) and returns its per-channel magnitude on the EQ plot grid
//! ([`super::eq::grid`]), the files read, and the peak gain and auto preamp from
//! [`CompiledConvolution::compile`] at the IR's own (source) rate. The daemon compiles per running
//! rate, so its applied preamp can differ slightly from the shown one. A load failure is data: the
//! status is 200 and `error` carries the loader's text.
//!
//! Relative file paths resolve against the config file's directory, like the daemon's: the
//! directory of the session's config path, with an empty parent (`-c k.toml`) meaning `.`. While
//! the config file does not exist yet there is no directory to resolve against; relative paths
//! then fail with a message asking to save first or use an absolute path.
//!
//! `POST /api/convolution/import` is an explicit user action that writes files next to the config
//! (the daemon never does): see [`import`].

use std::path::{Path, PathBuf};
use std::time::Instant;

use audigma_dsp::PreampMode;
use audigma_dsp::convolution::{CompiledConvolution, magnitude_db};
use audigma_settings::{
    CONVOLUTION_PRESET_OFF, ConvolutionConfig, ConvolutionLoadError, ConvolutionLoadErrorKind,
    ConvolutionPreset, IrFile, IrSource, Settings, format_sha256, is_valid_instance_name,
    load_convolution, load_convolution_bytes, max_ir_file_bytes,
};
use base64::Engine;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::Shared;
use super::api::resolved_positions;
use super::session::{ApiError, DraftEdit, Session};
use crate::draft::Draft;

/// The import route, which alone may carry a body larger than the generic limit.
pub const IMPORT_PATH: &str = "/api/convolution/import";

/// Most files one import takes (the largest channel layout has eight positions).
pub const IMPORT_MAX_FILES: usize = 8;

/// Largest request body of [`IMPORT_PATH`]: 256 MiB, a fixed cap. The whole body (and then its
/// decoded bytes) lives in memory, so the cap is far above any real IR set but not the loader's
/// per-file byte cap times the file count (gigabytes): eight channels of a 2 s, 384 kHz, 64-bit
/// float IR are about 50 MB raw, 66 MB as base64. A request whose declared `Content-Length`
/// exceeds it is refused before any body is read, and only an authenticated request gets this
/// limit instead of the generic 1 MiB one.
pub const IMPORT_BODY_LIMIT: usize = 256 * 1024 * 1024;

/// The directory relative IR paths resolve against: the config file's directory (`.` for a bare
/// file name) when the file exists, `None` before it is first saved.
pub fn base_dir(config_path: &Path) -> Option<PathBuf> {
    if !config_path.exists() {
        return None;
    }
    Some(match config_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    })
}

/// One channel's curve of a [`ConvolutionResponse`].
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConvolutionChannelCurve {
    /// The channel position token.
    pub position: String,
    /// Magnitude of the channel's IR in dB at each grid frequency, preamp not included, floored at
    /// -120.
    pub magnitude_db: Vec<f64>,
}

/// What `GET /api/convolution/presets/{name}/response` returns.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConvolutionResponse {
    /// The shared plot grid (same as the EQ responses).
    pub freqs_hz: Vec<f64>,
    /// Sample rate of the files; `None` when `error` is set.
    pub source_rate_hz: Option<u32>,
    /// One curve per entry of `input.channel_positions`, in that order. Empty when `error` is set.
    pub channels: Vec<ConvolutionChannelCurve>,
    /// The files read, in position order. Empty when `error` is set.
    pub files: Vec<String>,
    /// Highest channel gain on a dense grid, in dB, at the source rate.
    pub peak_gain_db: Option<f64>,
    /// The auto preamp (<= 0 dB) computed at the source rate. The daemon computes it per running
    /// rate, so its applied value can differ slightly.
    pub preamp_db: Option<f64>,
    /// Why the preset does not load, as the daemon's loader words it.
    pub error: Option<String>,
}

fn failed(error: String) -> ConvolutionResponse {
    ConvolutionResponse {
        freqs_hz: super::eq::grid(),
        source_rate_hz: None,
        channels: Vec::new(),
        files: Vec::new(),
        peak_gain_db: None,
        preamp_db: None,
        error: Some(error),
    }
}

fn load_error_text(e: &ConvolutionLoadError) -> String {
    if matches!(e.kind, ConvolutionLoadErrorKind::RelativePathWithoutBase) {
        let file = e
            .file
            .as_ref()
            .map(|f| format!(", file `{}`", f.display()))
            .unwrap_or_default();
        format!(
            "convolution preset `{}`{file}: the config file does not exist yet, so a relative \
             path has nothing to resolve against. Save the config first, or use an absolute path",
            e.preset
        )
    } else {
        e.to_string()
    }
}

/// Loads `preset` and computes its response. `base_dir` is [`base_dir`] of the session.
pub fn response(
    name: &str,
    preset: &ConvolutionPreset,
    positions: &[String],
    base_dir: Option<&Path>,
) -> ConvolutionResponse {
    let loaded = match load_convolution(name, preset, positions, base_dir) {
        Ok(l) => l,
        Err(e) => return failed(load_error_text(&e)),
    };
    let rate = loaded.source_rate_hz;
    let compiled = match CompiledConvolution::compile(rate, &loaded.channels, 0, PreampMode::Auto) {
        Ok(c) => c,
        Err(e) => return failed(format!("convolution preset `{name}`: {e}")),
    };
    let freqs_hz = super::eq::grid();
    // A mono file is cloned to every position: compute equal neighbours once.
    let mut curves: Vec<Vec<f64>> = Vec::with_capacity(loaded.channels.len());
    for (i, taps) in loaded.channels.iter().enumerate() {
        let same = loaded.channels[..i].iter().position(|t| t == taps);
        let curve = match same {
            Some(j) => curves[j].clone(),
            None => magnitude_db(taps, rate, &freqs_hz),
        };
        curves.push(curve);
    }
    ConvolutionResponse {
        freqs_hz,
        source_rate_hz: Some(rate),
        channels: positions
            .iter()
            .zip(curves)
            .map(|(p, magnitude_db)| ConvolutionChannelCurve {
                position: p.clone(),
                magnitude_db,
            })
            .collect(),
        files: loaded
            .files
            .iter()
            .map(|f| f.display().to_string())
            .collect(),
        peak_gain_db: Some(compiled.peak_gain_db),
        preamp_db: Some(compiled.preamp_db),
        error: None,
    }
}

/// What `POST /api/convolution/import` takes.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConvolutionImportRequest {
    /// The preset to add or update (`[A-Za-z0-9_-]`, 1 to 32 characters, not `off`); it also names
    /// the written files.
    pub name: String,
    /// One line of text; defaults to the first file's name.
    #[serde(default)]
    pub description: Option<String>,
    /// Replace files and a preset that already exist (default: refuse).
    #[serde(default)]
    pub overwrite: bool,
    /// One file without a `position` (a `file` preset), or one file per channel position (a
    /// `channels` preset).
    pub files: Vec<ConvolutionImportFile>,
}

/// One uploaded file.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConvolutionImportFile {
    /// The channel position the file serves; absent for the single file of a `file` preset.
    #[serde(default)]
    pub position: Option<String>,
    /// The name on the user's disk, for the default description only (never used as a path).
    pub file_name: String,
    /// The file's bytes, standard base64.
    pub data_base64: String,
}

/// What a successful import returns.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConvolutionImportResponse {
    /// The preset name.
    pub name: String,
    /// Paths written, relative to the config file's directory. A file already there with the
    /// same content is reused and not listed.
    pub written: Vec<String>,
    /// Sample rate of the files.
    pub source_rate_hz: u32,
    /// The preset as added to the draft.
    pub preset: ConvolutionPreset,
}

/// The 409 body when an import would replace something and `overwrite` is not set.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ConvolutionImportExists {
    pub error: String,
    /// Files of the import's names that already exist with other content, relative to the config
    /// file's directory.
    pub files: Vec<String>,
    /// The draft already has a preset of this name.
    pub preset: bool,
}

/// Why an import did not happen. Nothing was written.
pub enum ImportFailure {
    Error(u16, ApiError),
    Exists(ConvolutionImportExists),
}

fn refuse(status: u16, msg: impl Into<String>) -> ImportFailure {
    ImportFailure::Error(status, ApiError::new(msg))
}

/// The container of `bytes` by its magic number, as the extension to write. The decoder probes
/// the content, so the extension is only the file's honest name.
fn container_ext(bytes: &[u8]) -> Option<&'static str> {
    let tag = bytes.get(..4)?;
    if (tag == b"RIFF" || tag == b"RF64") && bytes.get(8..12) == Some(b"WAVE") {
        Some("wav")
    } else if tag == b"fLaC" {
        Some("flac")
    } else {
        None
    }
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

struct Staged {
    position: Option<String>,
    bytes: Vec<u8>,
    sha256: [u8; 32],
    /// Relative to the config directory, `/`-separated.
    rel: String,
    ext: &'static str,
    /// The target already holds these exact bytes: nothing to write.
    present: bool,
}

/// Hex digits of the content hash in an imported file's name. The name only has to differ from
/// the other imports of one preset and position; a same-name file with other content is caught
/// by comparing bytes, never silently reused.
const NAME_HASH_HEX: usize = 8;

/// One file of an import, already in memory.
pub struct ImportFile {
    /// The channel position the file serves; `None` for the single file of a `file` preset.
    pub position: Option<String>,
    /// The name on the user's disk, for the default description only (never used as a path).
    pub file_name: String,
    pub bytes: Vec<u8>,
}

/// What [`prepare`] takes: [`ConvolutionImportRequest`] with the files decoded.
pub struct ImportRequest {
    pub name: String,
    pub description: Option<String>,
    pub overwrite: bool,
    pub files: Vec<ImportFile>,
}

/// What an import needs to know about the draft, copied out so no lock is held while the files
/// are validated.
pub struct ImportEnv {
    pub config_path: PathBuf,
    pub positions: Vec<String>,
    /// The draft already has a preset of the imported name.
    pub preset_exists: bool,
}

impl ImportEnv {
    pub fn of(config_path: &Path, settings: &Settings, name: &str) -> Self {
        Self {
            config_path: config_path.to_path_buf(),
            positions: resolved_positions(settings),
            preset_exists: settings.convolution_config().presets.contains_key(name),
        }
    }
}

/// An import that passed validation: its files are staged as temporary files in `ir/` (removed
/// if this is dropped) and its draft edit is ready. See [`Prepared::commit`].
pub struct Prepared {
    name: String,
    overwrite: bool,
    base: PathBuf,
    staged: Vec<Staged>,
    temps: Vec<tempfile::NamedTempFile>,
    preset_json: serde_json::Map<String, Value>,
    preset: ConvolutionPreset,
    source_rate_hz: u32,
}

/// Validates an import and stages its files next to the config file; [`Prepared::commit`] then adds
/// the preset to the draft and moves the files into place. The one core behind the web upload and
/// the TUI's typed file path.
///
/// 1. The config file must exist (files go into `<config dir>/ir/`).
/// 2. The name and positions are checked (the name with the settings crate's name rule, positions
///    against the input's channel positions and `[A-Za-z0-9]`), so every written file name is
///    built from validated parts only: `ir/<name>-<hash>.<ext>` or `ir/<name>-<POS>-<hash>.<ext>`,
///    `<hash>` the first [`NAME_HASH_HEX`] hex digits of the file's SHA-256.
/// 3. Files must be WAV or FLAC by content and pass [`load_convolution_bytes`] (decode, length,
///    channels, one rate), with the pins computed from the uploaded bytes. Nothing is written
///    before this succeeds.
/// 4. An existing preset of the name, or a file of the same name with other content, is refused
///    unless `overwrite`. A file of the same name and content is reused.
/// 5. The files are staged as temporary files in `ir/`; [`Prepared::commit`] applies the draft
///    edit (all or nothing), and only then renames the files into place (a new file never replaces one
///    that appeared meanwhile unless `overwrite`).
///
/// The file name follows the content so that re-importing a preset never changes a file the
/// saved config (or another preset) still pins: the draft moves to the new file, while the saved
/// file, the running daemon after a discard, and a restart still find the bytes they pinned.
/// Superseded files are left in `ir/`.
///
/// The preset uses relative paths and `sha256` pins; `convolution.preset` and
/// `convolution.enabled` are not touched.
pub fn prepare(env: &ImportEnv, req: ImportRequest) -> Result<Prepared, ImportFailure> {
    let ImportEnv {
        config_path,
        positions,
        preset_exists,
    } = env;
    let Some(base) = base_dir(config_path) else {
        return Err(refuse(
            422,
            "the config file does not exist yet; save the config first (imported files are \
             written next to it)",
        ));
    };
    if !is_valid_instance_name(&req.name) || req.name == CONVOLUTION_PRESET_OFF {
        return Err(refuse(
            422,
            "a preset name is 1 to 32 characters of A-Z, a-z, 0-9, `_` and `-`, and not `off`",
        ));
    }
    if req.files.is_empty() || req.files.len() > IMPORT_MAX_FILES {
        return Err(refuse(
            422,
            format!("an import takes 1 to {IMPORT_MAX_FILES} files"),
        ));
    }
    let single = req.files[0].position.is_none();
    if req.files.iter().any(|f| f.position.is_none() != single) || (single && req.files.len() > 1) {
        return Err(refuse(
            422,
            "give either one file without a position, or a position for every file",
        ));
    }

    let first_name = req.files[0].file_name.clone();
    let mut staged: Vec<Staged> = Vec::with_capacity(req.files.len());
    for f in req.files {
        if let Some(p) = &f.position {
            if !positions.contains(p) {
                return Err(refuse(
                    422,
                    format!(
                        "`{p}` is not an input channel position (input.channel_positions: {})",
                        positions.join(", ")
                    ),
                ));
            }
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(refuse(
                    422,
                    format!("channel position `{p}` cannot name a file: use letters and digits"),
                ));
            }
            if staged.iter().any(|s| s.position.as_ref() == Some(p)) {
                return Err(refuse(422, format!("position `{p}` is given twice")));
            }
        }
        let bytes = f.bytes;
        if bytes.len() as u64 > max_ir_file_bytes() {
            return Err(refuse(
                422,
                format!(
                    "`{}` is {} bytes, more than the {} byte limit",
                    one_line(&f.file_name),
                    bytes.len(),
                    max_ir_file_bytes()
                ),
            ));
        }
        let Some(ext) = container_ext(&bytes) else {
            return Err(refuse(
                422,
                format!("`{}` is not a WAV or FLAC file", one_line(&f.file_name)),
            ));
        };
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        let hash = &format_sha256(&sha256)[..NAME_HASH_HEX];
        let leaf = match &f.position {
            Some(p) => format!("{}-{p}-{hash}.{ext}", req.name),
            None => format!("{}-{hash}.{ext}", req.name),
        };
        staged.push(Staged {
            position: f.position.clone(),
            bytes,
            sha256,
            rel: format!("ir/{leaf}"),
            ext,
            present: false,
        });
    }

    // The same validation the daemon applies, from the bytes about to be written.
    let paths: Vec<PathBuf> = staged.iter().map(|s| PathBuf::from(&s.rel)).collect();
    let ir_files: Vec<IrFile<'_>> = staged
        .iter()
        .zip(&paths)
        .map(|(s, p)| IrFile {
            path: p,
            bytes: &s.bytes,
            sha256: Some(s.sha256),
        })
        .collect();
    let source = if single {
        IrSource::File(ir_files[0])
    } else {
        IrSource::Channels(
            staged
                .iter()
                .zip(&ir_files)
                .map(|(s, f)| {
                    (
                        s.position.as_deref().expect("every file has a position"),
                        *f,
                    )
                })
                .collect(),
        )
    };
    let loaded = load_convolution_bytes(&req.name, positions, &source)
        .map_err(|e| refuse(422, load_error_text(&e)))?;

    let ir_dir = base.join("ir");
    let mut existing: Vec<String> = Vec::new();
    for s in &mut staged {
        let target = base.join(&s.rel);
        if target.symlink_metadata().is_ok() {
            s.present = std::fs::read(&target).is_ok_and(|on_disk| on_disk == s.bytes);
            if !s.present {
                existing.push(s.rel.clone());
            }
        }
    }
    if !req.overwrite && (!existing.is_empty() || *preset_exists) {
        return Err(ImportFailure::Exists(ConvolutionImportExists {
            error: "already exists; set `overwrite` to replace it".to_string(),
            files: existing,
            preset: *preset_exists,
        }));
    }

    let description = req
        .description
        .as_deref()
        .map(one_line)
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| {
            let leaf = first_name.rsplit(['/', '\\']).next().unwrap_or_default();
            Some(one_line(leaf))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| req.name.clone())
        });
    let mut preset_json = serde_json::Map::new();
    preset_json.insert("description".into(), json!(description));
    let mut preset = ConvolutionPreset {
        description: Some(description),
        ..ConvolutionPreset::default()
    };
    if single {
        let s = &staged[0];
        preset_json.insert("file".into(), json!(s.rel));
        preset_json.insert("sha256".into(), json!(format_sha256(&s.sha256)));
        preset.file = Some(s.rel.clone());
        preset.sha256 = Some(format_sha256(&s.sha256));
    } else {
        let mut map = serde_json::Map::new();
        let mut typed = std::collections::BTreeMap::new();
        for s in &staged {
            let pos = s.position.clone().expect("every file has a position");
            let pin = format_sha256(&s.sha256);
            map.insert(pos.clone(), json!({ "file": s.rel, "sha256": pin }));
            typed.insert(
                pos,
                audigma_settings::ConvolutionChannel::Pinned(audigma_settings::PinnedFile {
                    file: s.rel.clone(),
                    sha256: Some(pin),
                }),
            );
        }
        preset_json.insert("channels".into(), Value::Object(map));
        preset.channels = Some(typed);
    }

    std::fs::create_dir_all(&ir_dir)
        .map_err(|e| refuse(500, format!("cannot create `{}`: {e}", ir_dir.display())))?;
    // `tempfile` creates 0600; imported files sit next to the config and share its audience, so
    // they take its mode (minus exec bits). Best-effort, as in `writer::save`.
    let mode = file_mode_of(config_path);
    let mut temps = Vec::with_capacity(staged.len());
    for s in staged.iter().filter(|s| !s.present) {
        let mut tmp = tempfile::Builder::new()
            .prefix(".ir-import-")
            .suffix(&format!(".{}", s.ext))
            .tempfile_in(&ir_dir)
            .map_err(|e| refuse(500, format!("cannot write in `{}`: {e}", ir_dir.display())))?;
        std::io::Write::write_all(&mut tmp, &s.bytes)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| refuse(500, format!("cannot write `{}`: {e}", s.rel)))?;
        if let Some(p) = &mode {
            let _ = std::fs::set_permissions(tmp.path(), p.clone());
        }
        temps.push(tmp);
    }

    Ok(Prepared {
        name: req.name,
        overwrite: req.overwrite,
        base,
        staged,
        temps,
        preset_json,
        preset,
        source_rate_hz: loaded.source_rate_hz,
    })
}

/// The draft an import writes its preset into: the web session, or the TUI's app.
pub trait ImportDraft {
    /// Sets the keys, all or nothing: an `Err` leaves the draft as it was.
    fn set(&mut self, edits: Vec<(String, Value)>) -> Result<(), ApiError>;
    /// Puts the draft back to before the last successful [`ImportDraft::set`].
    fn undo(&mut self);
    /// Every file is in place: the draft's change may now be pushed to a live daemon.
    fn done(&mut self);
}

impl Prepared {
    /// Applies the draft edit, then moves the staged files into place; a failure puts the draft
    /// back and removes the files this import created. The caller holds whatever lock guards
    /// `draft` across the call.
    pub fn commit(
        self,
        draft: &mut impl ImportDraft,
    ) -> Result<ConvolutionImportResponse, ImportFailure> {
        draft
            .set(vec![(
                format!("convolution.presets.{}", self.name),
                Value::Object(self.preset_json),
            )])
            .map_err(|e| ImportFailure::Error(409, e))?;
        let mut created: Vec<PathBuf> = Vec::new();
        for (tmp, s) in self
            .temps
            .into_iter()
            .zip(self.staged.iter().filter(|s| !s.present))
        {
            let target = self.base.join(&s.rel);
            let fresh = target.symlink_metadata().is_err();
            let done = if self.overwrite {
                tmp.persist(&target).map(|_| ())
            } else {
                tmp.persist_noclobber(&target).map(|_| ())
            };
            match done {
                Ok(()) => {
                    if fresh {
                        created.push(target);
                    }
                }
                Err(e) => {
                    draft.undo();
                    for p in created {
                        let _ = std::fs::remove_file(p);
                    }
                    return Err(refuse(
                        500,
                        format!("cannot write `{}`: {}", s.rel, e.error),
                    ));
                }
            }
        }
        draft.done();
        Ok(ConvolutionImportResponse {
            name: self.name,
            written: self
                .staged
                .iter()
                .filter(|s| !s.present)
                .map(|s| s.rel.clone())
                .collect(),
            source_rate_hz: self.source_rate_hz,
            preset: self.preset,
        })
    }
}

/// The web session as an [`ImportDraft`]: the edit goes through [`Session::edit`], so a running
/// benchmark or guided setup refuses it.
struct SessionDraft<'a> {
    session: &'a mut Session,
    before: Option<Draft>,
}

impl ImportDraft for SessionDraft<'_> {
    fn set(&mut self, edits: Vec<(String, Value)>) -> Result<(), ApiError> {
        let before = self.session.draft.clone();
        self.session.edit(&DraftEdit {
            set: edits.into_iter().collect(),
            ..DraftEdit::default()
        })?;
        self.before = Some(before);
        Ok(())
    }

    fn undo(&mut self) {
        if let Some(before) = self.before.take() {
            self.session.draft = before;
        }
    }

    fn done(&mut self) {
        self.session.live_edited(Instant::now());
    }
}

/// The web import: decodes the upload, prepares it against the draft the session holds, then
/// commits into that draft.
pub fn import(
    sh: &Shared,
    req: &ConvolutionImportRequest,
) -> Result<ConvolutionImportResponse, ImportFailure> {
    if req.files.len() > IMPORT_MAX_FILES {
        return Err(refuse(
            422,
            format!("an import takes 1 to {IMPORT_MAX_FILES} files"),
        ));
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let mut files = Vec::with_capacity(req.files.len());
    for f in &req.files {
        let bytes = engine.decode(&f.data_base64).map_err(|e| {
            refuse(
                400,
                format!("`{}` is not valid base64: {e}", one_line(&f.file_name)),
            )
        })?;
        files.push(ImportFile {
            position: f.position.clone(),
            file_name: f.file_name.clone(),
            bytes,
        });
    }
    let env = {
        let s = sh.session();
        ImportEnv::of(&s.path, s.draft.settings(), &req.name)
    };
    let prepared = prepare(
        &env,
        ImportRequest {
            name: req.name.clone(),
            description: req.description.clone(),
            overwrite: req.overwrite,
            files,
        },
    )?;
    let mut session = sh.session();
    prepared.commit(&mut SessionDraft {
        session: &mut session,
        before: None,
    })
}

/// The config file's permissions with the execute bits cleared; `None` where not applicable.
fn file_mode_of(config: &Path) -> Option<std::fs::Permissions> {
    let meta = std::fs::metadata(config).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(std::fs::Permissions::from_mode(
            meta.permissions().mode() & 0o666,
        ))
    }
    #[cfg(not(unix))]
    {
        Some(meta.permissions())
    }
}

/// The draft's `[convolution]` section and channel positions, cloned so the lock is not held
/// while files load, and the base directory.
pub fn inputs(sh: &Shared) -> (ConvolutionConfig, Vec<String>, Option<PathBuf>) {
    let s = sh.session();
    let settings = s.draft.settings();
    (
        settings.convolution_config().clone(),
        resolved_positions(settings),
        base_dir(&s.path),
    )
}
