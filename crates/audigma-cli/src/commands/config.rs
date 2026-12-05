//! Handler for `audigma config` subcommand.

use std::path::PathBuf;

use audigma_dsp::rates::PcmRateHz;
use audigma_engine::{LivePipeline, PipelineTopology};
use audigma_settings::{ApplyTier, Settings, load_convolution};
use clap::{Args, Subcommand};
use serde_json::json;

use super::control::resolve_target;
use super::convolution::{
    ConvolutionReport, config_dir, latency_json, latency_line, load_active, none_line,
    prepare_single,
};
use super::crossfeed::{CrossfeedReport, report_json, report_line};
use super::eq::{eq_json, eq_lines};
use super::loudness::{ExplainLoudness, explain_lines};
use super::{InstanceArgs, resolve_config_path};
use crate::error::CliError;
use crate::ipc::{ControlClient, Instance, IpcError, IpcRequest, IpcResponse};
use crate::live_config::ApplySource;
use audigma_configurator::live::ApplyReport;

#[derive(Args, Debug)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommands,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommands {
    /// Validate configuration file syntax and invariants
    Check {
        /// Configuration file path (default: $AUDIGMA_CONFIG, else ~/.config/audigma/config.toml)
        #[arg(short = 'c', long = "config", env = "AUDIGMA_CONFIG")]
        config: Option<PathBuf>,
    },

    /// Explain the resolved DSP plan for an input sample rate
    Explain {
        /// Configuration file path (default: $AUDIGMA_CONFIG, else ~/.config/audigma/config.toml)
        #[arg(short = 'c', long = "config", env = "AUDIGMA_CONFIG")]
        config: Option<PathBuf>,

        /// Input PCM sample rate in Hz (defaults to 44100)
        #[arg(long = "input-rate", default_value = "44100")]
        input_rate: u32,

        /// Output explanation in JSON format
        #[arg(long = "json")]
        json: bool,
    },

    /// Re-read the running daemon's config file and apply it with the least disruptive
    /// mechanism each change allows (live, short gap, devices reopened; `[runtime]` waits for a
    /// restart). Same as sending the daemon SIGHUP
    Apply {
        /// Only report what would change and how
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Output the report in JSON format
        #[arg(long = "json")]
        json: bool,

        #[command(flatten)]
        instance: InstanceArgs,
    },

    /// Write the running daemon's configuration (as last applied) to its config file
    Save {
        /// Overwrite the file even if it changed on disk since the daemon read it
        #[arg(long = "force")]
        force: bool,

        #[command(flatten)]
        instance: InstanceArgs,
    },
}

pub fn run_config(args: ConfigArgs) -> Result<(), CliError> {
    match args.command {
        ConfigCommands::Check { config } => {
            let path = resolve_config_path(config.as_deref());
            let content = std::fs::read_to_string(&path).map_err(|e| {
                CliError::Config(format!(
                    "failed to read config file '{}': {e}",
                    path.display()
                ))
            })?;
            let settings = Settings::from_toml_str(&content)?;
            settings.validate()?;
            println!("Configuration '{}' is valid.", path.display());
            for warning in settings.warnings() {
                eprintln!("warning: {warning}");
            }
            check_convolution(&settings, &path)?;
            Ok(())
        }
        ConfigCommands::Explain {
            config,
            input_rate,
            json,
        } => {
            let path = resolve_config_path(config.as_deref());
            let content = std::fs::read_to_string(&path).map_err(|e| {
                CliError::Config(format!(
                    "failed to read config file '{}': {e}",
                    path.display()
                ))
            })?;
            let settings = Settings::from_toml_str(&content)?;
            settings.validate()?;

            let pcm_rate = PcmRateHz::new(input_rate).ok_or_else(|| {
                CliError::Config(format!("unsupported input sample rate {input_rate} Hz"))
            })?;
            let plan = settings.explain_for_input_rate(pcm_rate)?;
            let topology = PipelineTopology::resolve(pcm_rate, plan.stream_spec.target)?;
            let applied = plan
                .dsp_config
                .apodization
                .applied_at(topology.stage0_rate());
            // The EQ runs at the cascade input rate.
            let eq = settings.explain_eq(topology.intermediate_rate)?;
            let loudness = ExplainLoudness::new(&settings);
            // The crossfeed runs on the decimated input, ahead of the SRC.
            let crossfeed =
                CrossfeedReport::new(settings.crossfeed.as_ref(), topology.baseband_rate());
            // The convolution runs at the cascade input rate; the pipeline reports the latency of
            // the stages it builds.
            let positions = settings
                .input
                .clone()
                .unwrap_or_default()
                .resolved_channel_positions();
            let active = load_active(&settings, &positions, Some(&config_dir(&path)))?;
            let bank = active
                .as_ref()
                .map(|a| prepare_single(&a.loaded, topology.intermediate_rate.get()))
                .transpose()?;
            let conv = active.as_ref().zip(bank.as_ref()).and_then(|(a, b)| {
                b.get(topology.intermediate_rate.get())
                    .map(|c| ConvolutionReport::new(a, c))
            });
            let latency = LivePipeline::prepare(settings.clone(), pcm_rate)?
                .with_convolution(bank)?
                .latency(false)?;

            if json {
                let json_val = json!({
                    "config_file": path.display().to_string(),
                    "input_rate_hz": input_rate,
                    "phase": plan.dsp_config.phase,
                    "apodization": applied.pass_edge_hz().map_or(json!("off"), |hz| json!(hz)),
                    "target_spec": format!("{:?}", plan.stream_spec.target),
                    "total_configured_gain_db": plan.dsp_config.total_configured_gain_db(),
                    "preamp_db": plan.dsp_config.preamp_db,
                    "profile_headroom_db": plan.dsp_config.profile_headroom_db,
                    "max_stable_input_dbfs": plan.dsp_config.max_stable_input_dbfs,
                    "safety_margin_db": plan.dsp_config.safety_margin_db,
                    "dither": format!("{:?}", plan.dsp_config.dither),
                    "overload_policy": format!("{:?}", plan.dsp_config.overload_policy),
                    "eq": eq.as_ref().map(eq_json),
                    "loudness": loudness
                        .as_ref()
                        .map_or_else(|| json!({"enabled": false}), ExplainLoudness::json),
                    "crossfeed": report_json(crossfeed.as_ref()),
                    "convolution": conv.as_ref().map(ConvolutionReport::json),
                    "latency": latency_json(&latency),
                });
                println!("{}", serde_json::to_string_pretty(&json_val).unwrap());
            } else {
                println!("Configuration: {}", path.display());
                println!("Input Rate:    {} Hz", input_rate);
                for line in eq_lines(eq.as_ref()) {
                    println!("{line}");
                }
                for line in explain_lines(loudness.as_ref()) {
                    println!("{line}");
                }
                println!("{}", report_line(crossfeed.as_ref()));
                println!(
                    "Filter:        {}",
                    topology.filter_description(&plan.dsp_config)
                );
                println!("Target:        {:?}", plan.stream_spec.target);
                println!(
                    "Total Gain:    {:.2} dB (preamp: {:.2} dB, headroom: {:.2} dB)",
                    plan.dsp_config.total_configured_gain_db(),
                    plan.dsp_config.preamp_db,
                    plan.dsp_config.profile_headroom_db
                );
                println!(
                    "Max Input:     {:.2} dBFS",
                    plan.dsp_config.max_stable_input_dbfs
                );
                println!(
                    "Margin:        {:.2} dB (DSD only; 0 for PCM targets)",
                    plan.dsp_config.safety_margin_db
                );
                println!("Dither:        {:?}", plan.dsp_config.dither);
                println!("Overload:      {:?}", plan.dsp_config.overload_policy);
                println!("{}", conv.as_ref().map_or_else(none_line, |c| c.line()));
                for file in conv.iter().flat_map(|c| &c.files) {
                    println!("               file: {}", file.display());
                }
                println!("{}", latency_line(&latency));
            }
            Ok(())
        }
        ConfigCommands::Apply {
            dry_run,
            json,
            instance,
        } => {
            let target = resolve_target(instance.instance.as_deref())?;
            let request = IpcRequest::ConfigApply {
                source: ApplySource::File,
                dry_run,
            };
            let report = match send(&target, request)? {
                IpcResponse::ConfigApplied(report) => report,
                other => return Err(unexpected(other)),
            };
            if json {
                let value = serde_json::to_value(&*report)
                    .map_err(|e| CliError::Serialization(e.to_string()))?;
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
            } else {
                print_report(target.name(), &report);
            }
            Ok(())
        }
        ConfigCommands::Save { force, instance } => {
            let target = resolve_target(instance.instance.as_deref())?;
            let request = IpcRequest::ConfigSave {
                base_revision: None,
                build_id: None,
                force,
            };
            match send(&target, request)? {
                IpcResponse::ConfigSaved(outcome) if outcome.unchanged => {
                    println!(
                        "{} already holds the running configuration.",
                        outcome.path.display()
                    );
                }
                IpcResponse::ConfigSaved(outcome) => {
                    println!(
                        "Saved the running configuration to {}.",
                        outcome.path.display()
                    );
                    if let Some(backup) = outcome.backup {
                        println!("Backup: {}", backup.display());
                    }
                }
                other => return Err(unexpected(other)),
            }
            Ok(())
        }
    }
}

/// Sends a config request to a running daemon; a refused request is an error.
fn send(target: &Instance, request: IpcRequest) -> Result<IpcResponse, CliError> {
    match ControlClient::send(target, request) {
        Ok(IpcResponse::ConfigError(e)) => Err(CliError::Daemon(e.to_string())),
        Ok(IpcResponse::Error(msg)) => Err(CliError::Daemon(msg)),
        Ok(resp) => Ok(resp),
        Err(IpcError::DaemonNotRunning(name)) => Err(CliError::Daemon(format!(
            "instance '{name}' is not running"
        ))),
        Err(e) => Err(CliError::Ipc(e)),
    }
}

fn unexpected(resp: IpcResponse) -> CliError {
    CliError::Daemon(format!("unexpected answer from the daemon: {resp:?}"))
}

/// What a tier costs, in the words the configurators use.
fn tier_effect(tier: ApplyTier) -> &'static str {
    match tier {
        ApplyTier::Live => "applies live",
        ApplyTier::Rebuild => "short gap, devices kept",
        ApplyTier::Session => "devices reopened",
        ApplyTier::Restart => "saved only: needs restart",
        ApplyTier::None => "not used by the daemon",
    }
}

fn show(v: &Option<toml::Value>) -> String {
    v.as_ref()
        .map_or_else(|| "(unset)".to_string(), ToString::to_string)
}

/// Reads every `[convolution]` preset's files with the shared loader, relative to the config
/// file's directory. A failure of the active preset is an error; of any other preset a warning,
/// since it is not what runs.
fn check_convolution(settings: &Settings, path: &std::path::Path) -> Result<(), CliError> {
    let config = settings.convolution_config();
    let active = config.active().map(|(name, _)| name);
    let positions = settings
        .input
        .clone()
        .unwrap_or_default()
        .resolved_channel_positions();
    let base = config_dir(path);
    for (name, preset) in &config.presets {
        match load_convolution(name, preset, &positions, Some(&base)) {
            Ok(_) => {}
            Err(e) if active == Some(name.as_str()) => {
                return Err(CliError::Config(e.to_string()));
            }
            Err(e) => eprintln!("warning: {e}"),
        }
    }
    Ok(())
}

fn print_report(instance: &str, report: &ApplyReport) {
    if report.changes.is_empty() && report.rebuild_reasons.is_empty() {
        println!("No changes: instance '{instance}' already runs this configuration.");
        return;
    }
    let width = report
        .changes
        .iter()
        .map(|c| c.key.len())
        .max()
        .unwrap_or(0);
    for c in &report.changes {
        println!(
            "  {:width$}  {} -> {}  ({})",
            c.key,
            show(&c.old),
            show(&c.new),
            tier_effect(c.tier)
        );
    }
    let how = match report.applied {
        Some(tier) if report.deferred => format!("{}, on resume", tier_effect(tier)),
        Some(tier) => tier_effect(tier).to_string(),
        None => "nothing that runs changed".to_string(),
    };
    if report.dry_run {
        println!("Dry run: would apply to instance '{instance}' ({how}).");
    } else {
        println!(
            "Applied to instance '{instance}' ({how}); revision {}.",
            report.revision
        );
    }
    for reason in &report.rebuild_reasons {
        println!("rebuild: {reason}");
    }
    let convolution_involved = !report.rebuild_reasons.is_empty()
        || report
            .changes
            .iter()
            .any(|c| c.key.starts_with("convolution."));
    if report.dry_run && convolution_involved {
        println!(
            "Convolution files were read and checked; the filters were not compiled in a dry run."
        );
    }
    if !report.pending_restart.is_empty() {
        println!(
            "Pending until restart: {}",
            report.pending_restart.join(", ")
        );
    }
}
