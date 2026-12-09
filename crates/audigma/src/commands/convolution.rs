//! The convolution (`[convolution]`) pieces shared by `config check`, `config explain`, the
//! daemon, `convert` and `play`: the `--convolution` override, the one way presets are loaded
//! and prepared, and the report blocks (`docs/processing/Convolution.md`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use audigma_dsp::PreampMode;
use audigma_dsp::convolution::{CompiledConvolution, block_size_for_rate};
use audigma_engine::{
    ConvolutionBank, OFFLINE_CHANNEL_POSITIONS, OfflinePipeline, PipelineLatency,
};
use audigma_settings::{ConvolutionPreset, LoadedIr, Settings, load_convolution};
use clap::Args;
use serde_json::{Value, json};

use crate::error::CliError;

/// `--convolution`: override `[convolution] preset` for one offline run.
#[derive(Args, Debug, Default)]
pub struct ConvolutionArgs {
    /// Convolution preset of `[convolution.presets]`, or `off`; overrides `[convolution] preset`
    #[arg(long = "convolution", value_name = "PRESET|off")]
    pub convolution: Option<String>,
}

impl ConvolutionArgs {
    /// Writes the flag into `[convolution]`. Validation is the caller's, after every override.
    pub fn apply(&self, settings: &mut Settings) {
        if let Some(name) = &self.convolution {
            settings.set_convolution(preset_choice(name));
        }
    }
}

/// `off` is no preset; any other word names one.
pub fn preset_choice(name: &str) -> Option<String> {
    (name != audigma_settings::CONVOLUTION_PRESET_OFF).then(|| name.to_string())
}

/// The directory relative IR paths resolve against: the config file's, `.` when its path has no
/// directory part (the rule the configurator uses too).
pub fn config_dir(config_file: &Path) -> PathBuf {
    match config_file.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// The active preset of `settings` with its files read and validated.
pub struct ActiveIr {
    pub name: String,
    pub description: Option<String>,
    pub loaded: LoadedIr,
}

/// Loads the active preset of `settings` (`None`: convolution is off) with the shared loader.
/// `positions` are the input channel positions; `base_dir` resolves relative paths.
///
/// # Errors
/// The loader's error, as [`CliError::Config`].
pub fn load_active(
    settings: &Settings,
    positions: &[String],
    base_dir: Option<&Path>,
) -> Result<Option<ActiveIr>, CliError> {
    let Some((name, preset)) = settings.convolution_config().active() else {
        return Ok(None);
    };
    let loaded = load_preset(name, preset, positions, base_dir)?;
    Ok(Some(ActiveIr {
        name: name.to_string(),
        description: preset.description.clone(),
        loaded,
    }))
}

/// Loads one preset, mapping the loader's error to a [`CliError`].
pub fn load_preset(
    name: &str,
    preset: &ConvolutionPreset,
    positions: &[String],
    base_dir: Option<&Path>,
) -> Result<LoadedIr, CliError> {
    load_convolution(name, preset, positions, base_dir).map_err(|e| CliError::Config(e.to_string()))
}

/// Resamples and compiles `loaded` for every rate in `rates` (off the real-time threads: this
/// takes seconds for a long IR).
pub fn prepare_bank(loaded: &LoadedIr, rates: &[u32]) -> Result<ConvolutionBank, CliError> {
    Ok(ConvolutionBank::prepare(
        loaded.source_rate_hz,
        &loaded.channels,
        rates,
        PreampMode::Auto,
    )?)
}

/// A one-rate bank, for tools that run a single pipeline.
pub fn prepare_single(loaded: &LoadedIr, rate_hz: u32) -> Result<Arc<ConvolutionBank>, CliError> {
    Ok(Arc::new(prepare_bank(loaded, &[rate_hz])?))
}

/// The convolution stage as a report shows it: the preset, its files and the filter compiled at
/// the running rate.
pub struct ConvolutionReport {
    pub preset: String,
    pub description: Option<String>,
    pub files: Vec<PathBuf>,
    pub source_rate_hz: u32,
    pub running_rate_hz: u32,
    pub block_size: usize,
    pub lead_samples: usize,
    pub peak_gain_db: f64,
    pub preamp_db: f64,
}

/// Loads the active preset for an offline command: the stereo `FL`/`FR` input
/// ([`OFFLINE_CHANNEL_POSITIONS`]), relative paths resolved against the directory of the `-c`
/// file. Without one a relative path is the loader's error, since nothing says where it is.
///
/// # Errors
/// The loader's error.
pub fn load_offline(
    settings: &Settings,
    config_file: Option<&Path>,
) -> Result<Option<ActiveIr>, CliError> {
    let positions: Vec<String> = OFFLINE_CHANNEL_POSITIONS
        .iter()
        .map(ToString::to_string)
        .collect();
    let base = config_file.map(config_dir);
    load_active(settings, &positions, base.as_deref())
}

/// Compiles `active` for the one rate `pipeline` runs its cascade at and attaches it. The offline
/// intermediate rate is the only rate there is, so the bank holds one entry.
///
/// # Errors
/// The compiler's or the pipeline's error.
pub fn attach_offline(
    pipeline: OfflinePipeline,
    active: Option<&ActiveIr>,
) -> Result<(OfflinePipeline, Option<ConvolutionReport>), CliError> {
    let Some(active) = active else {
        return Ok((pipeline, None));
    };
    let rate = pipeline.topology().intermediate_rate.get();
    let bank = prepare_single(&active.loaded, rate)?;
    let report = bank
        .get(rate)
        .map(|compiled| ConvolutionReport::new(active, compiled));
    Ok((pipeline.with_convolution(&bank)?, report))
}

impl ConvolutionReport {
    pub fn new(active: &ActiveIr, compiled: &CompiledConvolution) -> Self {
        Self {
            preset: active.name.clone(),
            description: active.description.clone(),
            files: active.loaded.files.clone(),
            source_rate_hz: active.loaded.source_rate_hz,
            running_rate_hz: compiled.rate_hz,
            block_size: block_size_for_rate(compiled.rate_hz),
            lead_samples: compiled.lead_samples,
            peak_gain_db: compiled.peak_gain_db,
            preamp_db: compiled.preamp_db,
        }
    }

    /// The `convolution` object of the JSON reports (the caller writes `null` when it is off).
    pub fn json(&self) -> Value {
        json!({
            "preset": self.preset,
            "description": self.description,
            "files": self.files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>(),
            "source_rate_hz": self.source_rate_hz,
            "running_rate_hz": self.running_rate_hz,
            "block_size": self.block_size,
            "lead_samples": self.lead_samples,
            "peak_gain_db": self.peak_gain_db,
            "preamp_db": self.preamp_db,
        })
    }

    /// The one-line text form (`Convolution:   none` when there is none: [`none_line`]).
    pub fn line(&self) -> String {
        let label = match &self.description {
            Some(d) => format!("{} ({d})", self.preset),
            None => self.preset.clone(),
        };
        format!(
            "Convolution:   {label}, {} Hz -> {} Hz, block {}, lead {} samples, peak {:+.2} dB, preamp {:.2} dB",
            self.source_rate_hz,
            self.running_rate_hz,
            self.block_size,
            self.lead_samples,
            self.peak_gain_db,
            self.preamp_db
        )
    }

    /// The text lines: [`Self::line`] and the files.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.line()];
        for file in &self.files {
            lines.push(format!("               file: {}", file.display()));
        }
        lines
    }
}

/// The text line of a report without a convolution.
pub fn none_line() -> String {
    "Convolution:   none".to_string()
}

/// The `latency` object of the JSON reports, in milliseconds (and output samples of the total).
pub fn latency_json(latency: &PipelineLatency) -> Value {
    json!({
        "input_ms": latency.input.seconds * 1e3,
        "eq_ms": latency.eq.seconds * 1e3,
        "convolution_ms": latency.convolution.seconds * 1e3,
        "cascade_ms": latency.cascade.seconds * 1e3,
        "limiter_ms": latency.limiter.seconds * 1e3,
        "total_ms": latency.total.seconds * 1e3,
        "total_output_samples": latency.total.output_samples,
    })
}

/// The text line of the latency breakdown.
pub fn latency_line(latency: &PipelineLatency) -> String {
    format!(
        "Latency:       {:.2} ms (input {:.2}, eq {:.2}, convolution {:.2}, cascade {:.2}, limiter {:.2})",
        latency.total.seconds * 1e3,
        latency.input.seconds * 1e3,
        latency.eq.seconds * 1e3,
        latency.convolution.seconds * 1e3,
        latency.cascade.seconds * 1e3,
        latency.limiter.seconds * 1e3
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_is_no_preset() {
        assert_eq!(preset_choice("off"), None);
        assert_eq!(preset_choice("room"), Some("room".to_string()));
    }

    #[test]
    fn the_config_dir_is_the_files_parent_or_the_current_dir() {
        assert_eq!(config_dir(Path::new("/etc/a/c.toml")), Path::new("/etc/a"));
        assert_eq!(config_dir(Path::new("c.toml")), Path::new("."));
    }
}
