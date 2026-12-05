//! `[convolution]`: per-channel FIR convolution presets and the slot that selects one.
//!
//! The types here are what a config file holds; parsing them does no I/O. The files the presets
//! name are read, verified and decoded by `load_convolution` (and the bytes-level
//! `load_convolution_bytes`), both behind the `ir-files` feature: the one validation path of
//! import, `config check`, startup and `config apply`. The feature keeps `sha2` out of embedders
//! that hand bytes to the engine. Without it parsing, validation, `parse_sha256` and the pin
//! format check behave the same.
//! The DSP rules (length limit, finite samples) are `audigma_dsp::convolution`'s.
//!
//! A preset holds exactly one of
//! - `file`: a mono file (applied to every channel) or a file with one channel per input channel,
//!   in `input.channel_positions` order;
//! - `channels`: a map from channel position to file. A position the map leaves out runs a unit
//!   impulse (identity), at the same delay as the filtered ones.
//!
//! `sha256` pins a file's bytes. It sits next to `file`, or inside a `channels` entry written as
//! `FL = { file = "ir/l.wav", sha256 = "…" }`; a plain string entry has no pin.

#[cfg(feature = "ir-files")]
mod load;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[cfg(feature = "ir-files")]
pub use load::{
    ConvolutionLoadError, ConvolutionLoadErrorKind, IrFile, IrSource, LoadedIr, load_convolution,
    load_convolution_bytes, max_ir_file_bytes,
};

use crate::{Settings, SettingsError, is_valid_instance_name};

/// The `preset` value that turns convolution off, the same as omitting the key. It is reserved,
/// so no preset can be named like it.
pub const CONVOLUTION_PRESET_OFF: &str = "off";

/// `[convolution]` section.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvolutionConfig {
    /// Global bypass (default `true`). The preset and the presets stay set while it is `false`.
    pub enabled: Option<bool>,
    /// Preset name, or `"off"` (read through [`ConvolutionConfig::selected_name`]).
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub presets: BTreeMap<String, ConvolutionPreset>,
}

/// One named preset, `[convolution.presets.<name>]`. Exactly one of `file` and `channels`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvolutionPreset {
    /// One line of free text.
    pub description: Option<String>,
    /// A mono file (applied to every channel) or one with exactly the input channel count, in
    /// `input.channel_positions` order. Relative paths resolve against the config file's directory.
    pub file: Option<String>,
    /// Channel position -> file. Positions left out run a unit impulse.
    pub channels: Option<BTreeMap<String, ConvolutionChannel>>,
    /// SHA-256 (64 hex digits) of `file`'s bytes; only with `file`.
    pub sha256: Option<String>,
}

/// One entry of `channels`: a path, or a path with a pin.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConvolutionChannel {
    Path(String),
    Pinned(PinnedFile),
}

/// `{ file = "…", sha256 = "…" }`
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedFile {
    pub file: String,
    pub sha256: Option<String>,
}

impl ConvolutionChannel {
    /// The path as written.
    pub fn file(&self) -> &str {
        match self {
            Self::Path(file) => file,
            Self::Pinned(p) => &p.file,
        }
    }

    /// The pin as written.
    pub fn sha256(&self) -> Option<&str> {
        match self {
            Self::Path(_) => None,
            Self::Pinned(p) => p.sha256.as_deref(),
        }
    }
}

/// Parses 64 hex digits (either case) into a digest.
pub fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let digit = |c: u8| (c as char).to_digit(16);
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = (digit(bytes[2 * i])? * 16 + digit(bytes[2 * i + 1])?) as u8;
    }
    Some(out)
}

/// Lower-case hex of a digest.
pub fn format_sha256(digest: &[u8; 32]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
/// `[convolution]` with every key unset, for a configuration without the section.
static NO_CONVOLUTION: ConvolutionConfig = ConvolutionConfig {
    enabled: None,
    preset: None,
    presets: BTreeMap::new(),
};

impl ConvolutionConfig {
    /// A section with the preset `"off"` and no presets (`Settings::default_offline`).
    pub fn off() -> Self {
        Self {
            enabled: None,
            preset: Some(CONVOLUTION_PRESET_OFF.to_string()),
            presets: BTreeMap::new(),
        }
    }

    /// `enabled` (default `true`).
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// The preset name `preset` selects: `None` when the key is missing or `"off"`.
    pub fn selected_name(&self) -> Option<&str> {
        self.preset
            .as_deref()
            .filter(|name| *name != CONVOLUTION_PRESET_OFF)
    }

    /// The preset that runs: `None` when `enabled = false`, nothing is selected, or the name is
    /// unknown (validation reports that).
    pub fn active(&self) -> Option<(&str, &ConvolutionPreset)> {
        if !self.enabled() {
            return None;
        }
        let name = self.selected_name()?;
        self.presets
            .get_key_value(name)
            .map(|(k, v)| (k.as_str(), v))
    }

    /// Checks every preset, selected or not, and the selection: presets can be selected at
    /// runtime, so a bad one must fail here, not when it is selected later. Returns the first
    /// problem of [`ConvolutionConfig::validate_all`]. Files are not touched.
    pub(crate) fn validate(&self, positions: &[String]) -> Result<(), SettingsError> {
        match self.validate_all(positions).into_iter().next() {
            Some(first) => Err(first),
            None => Ok(()),
        }
    }

    /// Every problem [`ConvolutionConfig::validate`] can find: per preset the name, the
    /// `file`/`channels` shape, the channel positions and the pins; then the selection.
    pub fn validate_all(&self, positions: &[String]) -> Vec<SettingsError> {
        let mut errors = Vec::new();
        for (name, preset) in &self.presets {
            let at = format!("convolution.presets.{name}");
            if name == CONVOLUTION_PRESET_OFF {
                errors.push(SettingsError::invalid(
                    at.clone(),
                    "`off` is reserved: as the preset value it turns convolution off",
                ));
            }
            if !is_valid_instance_name(name) {
                errors.push(SettingsError::invalid(
                    at.clone(),
                    "a preset name is 1 to 32 characters of A-Z, a-z, 0-9, `_` and `-`",
                ));
            }
            if let Some(description) = &preset.description
                && description.contains(['\n', '\r'])
            {
                errors.push(SettingsError::invalid(
                    format!("{at}.description"),
                    "must be one line",
                ));
            }
            let pin = |key: String, pin: Option<&str>, errors: &mut Vec<SettingsError>| {
                if let Some(text) = pin
                    && parse_sha256(text).is_none()
                {
                    errors.push(SettingsError::invalid(
                        key,
                        "must be 64 hexadecimal digits (a SHA-256 digest)",
                    ));
                }
            };
            let empty = |key: String, file: &str, errors: &mut Vec<SettingsError>| {
                if file.is_empty() {
                    errors.push(SettingsError::invalid(key, "the file path is empty"));
                }
            };
            match (&preset.file, &preset.channels) {
                (Some(file), None) => {
                    empty(format!("{at}.file"), file, &mut errors);
                    pin(
                        format!("{at}.sha256"),
                        preset.sha256.as_deref(),
                        &mut errors,
                    );
                }
                (None, Some(channels)) => {
                    if preset.sha256.is_some() {
                        errors.push(SettingsError::invalid(
                            format!("{at}.sha256"),
                            "is only allowed with `file`; pin a `channels` entry as `FL = { file = \"…\", sha256 = \"…\" }`",
                        ));
                    }
                    if channels.is_empty() {
                        errors.push(SettingsError::invalid(
                            format!("{at}.channels"),
                            "names no file; give at least one channel",
                        ));
                    }
                    for (position, entry) in channels {
                        let key = format!("{at}.channels.{position}");
                        if !positions.contains(position) {
                            errors.push(SettingsError::invalid(
                                key.clone(),
                                format!(
                                    "`{position}` is not an input channel position (input.channel_positions: {})",
                                    positions.join(", ")
                                ),
                            ));
                        }
                        empty(key.clone(), entry.file(), &mut errors);
                        pin(format!("{key}.sha256"), entry.sha256(), &mut errors);
                    }
                }
                (Some(_), Some(_)) => errors.push(SettingsError::invalid(
                    at.clone(),
                    "has both `file` and `channels`; give exactly one",
                )),
                (None, None) => errors.push(SettingsError::invalid(
                    at.clone(),
                    "needs one of `file` and `channels`",
                )),
            }
        }
        if let Some(name) = self.selected_name()
            && !self.presets.contains_key(name)
        {
            let message = if self.presets.is_empty() {
                format!("unknown preset `{name}`; no presets are defined")
            } else {
                let defined = self.presets.keys().map(String::as_str);
                format!(
                    "unknown preset `{name}`; defined presets: {}",
                    defined.collect::<Vec<_>>().join(", ")
                )
            };
            errors.push(SettingsError::invalid("convolution.preset", message));
        }
        errors
    }
}

impl Settings {
    /// `[convolution]`, or an all-unset section when the file has none.
    pub fn convolution_config(&self) -> &ConvolutionConfig {
        self.convolution.as_ref().unwrap_or(&NO_CONVOLUTION)
    }

    /// Selects `preset` (`None` is `"off"`), creating the section when absent. Nothing is
    /// validated here: the caller validates the whole document (`audigma set convolution`, the
    /// tray).
    pub fn set_convolution(&mut self, preset: Option<String>) {
        let c = self.convolution.get_or_insert_with(Default::default);
        c.preset = Some(preset.unwrap_or_else(|| CONVOLUTION_PRESET_OFF.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(toml: &str) -> Result<Settings, SettingsError> {
        Settings::from_toml_str(&format!(
            "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n{toml}"
        ))
    }

    fn path_of(err: SettingsError) -> String {
        match err {
            SettingsError::Validation { path, .. } => path,
            other => panic!("{other}"),
        }
    }

    const PIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn all_forms_parse_and_round_trip() {
        let toml = format!(
            r#"
[convolution]
enabled = true
preset = "room"
[convolution.presets.room]
description = "REW living room"
file = "ir/room.wav"
sha256 = "{PIN}"
[convolution.presets.split]
channels = {{ FL = "ir/l.wav", FR = {{ file = "ir/r.wav", sha256 = "{PIN}" }} }}
[convolution.presets.left]
channels = {{ FL = "ir/l.wav" }}
"#
        );
        let s = parse(&toml).unwrap();
        let c = s.convolution_config();
        assert_eq!(c.active().unwrap().0, "room");
        let split = &c.presets["split"].channels.as_ref().unwrap();
        assert_eq!(split["FL"].sha256(), None);
        assert_eq!(split["FR"].sha256(), Some(PIN));
        let again = Settings::from_toml_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(again, s);
    }

    #[test]
    fn selection_rules() {
        let s = parse("[convolution]\npreset = \"off\"\n").unwrap();
        assert_eq!(s.convolution_config().selected_name(), None);
        assert!(s.convolution_config().active().is_none());
        let s = parse("[convolution]\nenabled = false\npreset = \"a\"\n[convolution.presets.a]\nfile = \"a.wav\"\n").unwrap();
        assert!(s.convolution_config().active().is_none());
        assert_eq!(
            path_of(parse("[convolution]\npreset = \"nope\"\n").unwrap_err()),
            "convolution.preset"
        );
    }

    #[test]
    fn preset_rules() {
        let p =
            |body: &str| path_of(parse(&format!("[convolution.presets.a]\n{body}")).unwrap_err());
        assert_eq!(p(""), "convolution.presets.a");
        assert_eq!(
            p("file = \"a.wav\"\nchannels = { FL = \"a.wav\" }"),
            "convolution.presets.a"
        );
        assert_eq!(p("file = \"\""), "convolution.presets.a.file");
        assert_eq!(p("channels = {}"), "convolution.presets.a.channels");
        assert_eq!(
            p("channels = { BOGUS = \"a.wav\" }"),
            "convolution.presets.a.channels.BOGUS"
        );
        assert_eq!(
            p("file = \"a.wav\"\nsha256 = \"abc\""),
            "convolution.presets.a.sha256"
        );
        assert_eq!(
            p("channels = { FL = \"a.wav\" }\nsha256 = \"abc\""),
            "convolution.presets.a.sha256"
        );
        assert_eq!(
            p("channels = { FL = { file = \"a.wav\", sha256 = \"zz\" } }"),
            "convolution.presets.a.channels.FL.sha256"
        );
        assert_eq!(
            p("file = \"a.wav\"\ndescription = \"a\\nb\""),
            "convolution.presets.a.description"
        );
        let name = |n: &str| {
            path_of(parse(&format!("[convolution.presets.\"{n}\"]\nfile = \"a.wav\"")).unwrap_err())
        };
        assert_eq!(name("off"), "convolution.presets.off");
        assert_eq!(name("a b"), "convolution.presets.a b");
    }

    #[test]
    fn setter_mirrors_the_eq_slot() {
        let mut s = parse("").unwrap();
        s.set_convolution(Some("room".into()));
        assert_eq!(s.convolution_config().preset.as_deref(), Some("room"));
        s.set_convolution(None);
        assert_eq!(s.convolution_config().preset.as_deref(), Some("off"));
        assert_eq!(s.convolution_config().selected_name(), None);
    }

    #[test]
    fn sha256_text() {
        let digest = parse_sha256(PIN).unwrap();
        assert_eq!(format_sha256(&digest), PIN);
        assert_eq!(parse_sha256(&PIN.to_uppercase()), Some(digest));
        assert_eq!(parse_sha256(&PIN[1..]), None);
        assert_eq!(parse_sha256(&format!("g{}", &PIN[1..])), None);
    }
}
