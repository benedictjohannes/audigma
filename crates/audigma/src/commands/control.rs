//! Handlers for daemon control and IPC subcommands (`stop`, `pause`, `resume`, `status`, `set`).

use clap::{Args, Subcommand};
use serde_json::json;

use audigma_configurator::live::ApplyReport;
use audigma_dsp::{EqSlot, VolumeLevel};

use super::InstanceArgs;
use super::crossfeed::{CrossfeedChoice, variant_label};
use super::limiter::{limiter_line, per_channel};
use super::loudness::reference_given;
use crate::error::CliError;
use crate::ipc::{
    ControlClient, Instance, IpcError, IpcRequest, IpcResponse, LoudnessReference,
    list_live_instances,
};
use crate::volume::{VolumeArg, parse_volume_arg, validate_volume_db};

#[derive(Args, Debug)]
pub struct StopArgs {
    #[command(flatten)]
    pub instance: InstanceArgs,
}

#[derive(Args, Debug)]
pub struct PauseArgs {
    #[command(flatten)]
    pub instance: InstanceArgs,
}

#[derive(Args, Debug)]
pub struct ResumeArgs {
    #[command(flatten)]
    pub instance: InstanceArgs,
}

#[derive(Args, Debug)]
pub struct StatusArgs {
    /// Continuously watch daemon status telemetry
    #[arg(short = 'w', long = "watch")]
    pub watch: bool,

    /// Output report in structured JSON format
    #[arg(long = "json")]
    pub json: bool,

    #[command(flatten)]
    pub instance: InstanceArgs,
}

#[derive(Args, Debug)]
pub struct SetArgs {
    #[command(subcommand)]
    pub command: SetCommands,

    #[command(flatten)]
    pub instance: InstanceArgs,
}

#[derive(Subcommand, Debug)]
pub enum SetCommands {
    /// Set live playback volume in dB (-120..=+12, e.g. -3.0 or 0) or percentage (e.g. 80% or 0%)
    Volume {
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Select the primary EQ preset, or `off`; applied live, not saved to the config file
    Eq { preset: String },
    /// Select the overlay EQ preset, or `off`; applied live, not saved to the config file
    EqOverlay { preset: String },
    /// Switch loudness compensation on or off; applied live, not saved to the config file
    Loudness { state: OnOff },
    /// Set the loudness reference: `current` (the live volume, in the unit it is held in), a
    /// dB number (e.g. -18) or a percentage (e.g. 70%); applied live, not saved to the config file
    LoudnessReference {
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Switch the stereo crossfeed: `on` (the configured variant), `off`, `bauer` or `meier`
    /// (switch it on with that variant); applied live, not saved to the config file
    Crossfeed { state: CrossfeedChoice },
    /// Select the convolution preset, or `off`; applied by rebuilding the pipeline (a short gap), not saved to the config file
    Convolution { preset: String },
}

/// `on` / `off` argument.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnOff {
    On,
    Off,
}

/// Picks the instance a control command targets.
/// Explicit name wins; otherwise the sole live instance; with none live, `default` (so errors
/// read "not running"); with several live, an error listing them.
pub(crate) fn resolve_target(explicit: Option<&str>) -> Result<Instance, CliError> {
    if let Some(name) = explicit {
        return Ok(Instance::new(name)?);
    }
    let mut live = list_live_instances(None);
    match live.len() {
        0 => Ok(Instance::default_instance()),
        1 => Ok(Instance::new(live.remove(0))?),
        _ => Err(CliError::Other(format!(
            "multiple audigma instances are running ({}); choose one with -i/--instance",
            live.join(", ")
        ))),
    }
}

fn print_config_path(telem: &audigma_engine::DaemonTelemetry) {
    if let Some(path) = &telem.config_path {
        let state = match telem.config_state {
            Some(audigma_engine::ConfigState::Unsaved) => " [UNSAVED]",
            _ => "",
        };
        let revision = telem
            .revision
            .map(|r| format!(" (revision {r})"))
            .unwrap_or_default();
        println!("  Config:              {}{revision}{state}", path.display());
    }
    if !telem.pending_restart.is_empty() {
        println!(
            "  Pending Restart:     {}",
            telem.pending_restart.join(", ")
        );
    }
}

fn print_telemetry(telem: &audigma_engine::DaemonTelemetry) {
    if telem.state == audigma_engine::DaemonState::Paused {
        let why = match telem.pause_reason {
            Some(audigma_engine::PauseReason::DeviceWaitExpired) => " (device not found)",
            _ => "",
        };
        println!("  State:               {}{why}", telem.state);
        print_config_path(telem);
        // No pipeline exists while paused; only process-level facts are meaningful.
        println!("  Uptime:              {}s", telem.daemon_uptime_secs);
        let mute_str = if telem.is_muted { " [MUTED]" } else { "" };
        println!(
            "  Volume:              {:.1} dB ({:.0}%){mute_str}",
            telem.volume_db, telem.volume_percent
        );
        return;
    }
    println!("  State:               {}", telem.state);
    print_config_path(telem);
    if let Some(ref target) = telem.device_target {
        println!("  Device Target:       {}", target);
    }
    if let Some(dur) = telem.disconnect_duration_ms {
        println!("  Disconnected For:    {} ms", dur);
    }
    println!("  Uptime:              {}s", telem.daemon_uptime_secs);
    println!("  Stream Uptime:       {}s", telem.stream_uptime_secs);

    match telem
        .input_dsd_bit_rate_hz
        .and_then(audigma_dsp::DsdBitRateHz::new)
    {
        Some(dsd) => println!(
            "  Input Rate:          {dsd} (decimated to {} Hz)",
            telem.input_rate_hz
        ),
        None => println!("  Input Rate:          {} Hz", telem.input_rate_hz),
    }
    println!(
        "  Output Target:       {} @ {} Hz",
        telem.output_format, telem.output_rate_hz
    );
    if let Some(graph) = telem.graph_rate_hz {
        if graph == telem.output_rate_hz {
            println!("  PipeWire Graph:      {graph} Hz");
        } else {
            println!(
                "  PipeWire Graph:      {graph} Hz [RESAMPLING: output is {} Hz]",
                telem.output_rate_hz
            );
        }
    }
    println!("  Filter:              {}", telem.filter);
    let vol_pct = telem.volume_percent;
    let mute_str = if telem.is_muted { " [MUTED]" } else { "" };
    println!(
        "  Volume:              {:.1} dB ({:.0}%){mute_str} (mode: {})",
        telem.volume_db, vol_pct, telem.volume_mode
    );
    let decimator = telem
        .dsd_gain_db
        .map(|g| format!(", decimator {g:.1}"))
        .unwrap_or_default();
    println!(
        "  Configured Gain:     {:.1} dB (preamp {:.1}, modulator headroom {:.1}{decimator})",
        telem.configured_gain_db, telem.preamp_db, telem.profile_headroom_db
    );
    if let Some(eq) = &telem.eq {
        println!("  EQ:                  {}", eq_line(eq));
    }
    if let Some(loudness) = &telem.loudness {
        println!("  Loudness:            {}", loudness_line(loudness));
    }
    if let Some(crossfeed) = &telem.crossfeed {
        println!("  Crossfeed:           {}", crossfeed_line(crossfeed));
    }
    if let Some(convolution) = &telem.convolution {
        println!("  Convolution:         {}", convolution_line(convolution));
    }
    if let Some(latency) = &telem.latency {
        println!("  Latency:             {}", latency_line(latency));
    }
    if let Some(reported) = &telem.reported_latency {
        println!("  Reported Latency:    {}", reported_latency_line(reported));
    }
    println!(
        "  Frames In / Out:     {} / {}",
        telem.total_input_frames, telem.total_output_frames
    );
    println!(
        "  Queue Occupancy:     {:.1}% ({:.1} ms)",
        telem.queue_fill_pct, telem.buffer_fill_ms
    );
    println!(
        "  Input Ring Chunks:   {} processed, {} dropped",
        telem.processed_chunks, telem.dropped_chunks
    );
    let fault_str = if telem.asrc_fault_active {
        " [FAULT ACTIVE]"
    } else {
        ""
    };
    println!(
        "  ASRC:                {}, correction {:+.1} ppm, estimated drift {} (starvations: {}, overruns: {}){fault_str}",
        telem.asrc_mode.as_str(),
        telem.asrc_correction_ppm,
        telem
            .drift_estimate_ppm
            .map_or_else(|| "n/a".to_string(), |ppm| format!("{ppm:+.1} ppm")),
        telem.asrc_starvations,
        telem.asrc_overruns
    );
    println!(
        "  Pipeline Health:     {} empty polls, {} idle entries ({} tiles)",
        telem.empty_polls, telem.idle_entries, telem.idle_tiles
    );
    println!(
        "  DSP Tile Execution:  max {} µs, {} late tiles",
        telem.max_dsp_tile_us, telem.late_dsp_tiles
    );
    println!("  Overload Events:     {}", telem.overload_count);
    if let Some(limiter) = &telem.limiter {
        println!("  Limiter:             {}", limiter_line(limiter));
    }
    if let Some(overs) = &telem.pcm_overs {
        println!("  PCM Overs:           {}", per_channel(overs));
    }
    println!("  Output XRuns:        {}", telem.xrun_count);
    if telem.rate_switch_count > 0 {
        println!("  Rate Switches:       {}", telem.rate_switch_count);
    }
}

/// The `status` line of the loudness compensation: the resolved reference, the slewed level
/// offset below it, and the realised boost with the preamp cut that pays for it.
fn loudness_line(l: &audigma_engine::LoudnessStatus) -> String {
    // `+ 0.0` turns a rounded `-0.0` into `0.0`.
    let r = |v: f64| (v * 10.0).round() / 10.0 + 0.0;
    let state = if l.enabled { "on" } else { "off (gliding out)" };
    format!(
        "{state}, ref {:.1} dB, level {:.1} dB, boost {:+.1} dB, preamp {:.1} dB",
        r(l.reference_db),
        r(l.level_db),
        r(l.peak_boost_db),
        r(l.preamp_db)
    )
}

/// The `status` line of the crossfeed: the target and the preamp of the realised design. The
/// parameters are those of the target, so they are absent while the stage glides out.
fn crossfeed_line(c: &audigma_engine::CrossfeedTelemetry) -> String {
    // `+ 0.0` turns a rounded `-0.0` into `0.0`.
    let preamp = (c.preamp_db * 10.0).round() / 10.0 + 0.0;
    match (c.enabled, c.variant, c.cutoff_hz, c.feed_db) {
        (true, Some(variant), Some(cutoff), Some(feed)) => format!(
            "on, {}, cutoff {cutoff} Hz, feed {feed} dB, preamp {preamp:.1} dB",
            variant_label(variant)
        ),
        (true, ..) => format!("on, preamp {preamp:.1} dB"),
        (false, ..) => format!("off (gliding out), preamp {preamp:.1} dB"),
    }
}

/// The `status` line of the convolution stage: the selection, and the running filter's rates,
/// preamp and lead while a stream uses it.
fn convolution_line(c: &audigma_engine::ConvolutionTelemetry) -> String {
    // `+ 0.0` turns a rounded `-0.0` into `0.0`.
    let r = |v: f64| (v * 10.0).round() / 10.0 + 0.0;
    let label = match (&c.preset, &c.description) {
        (Some(p), Some(d)) => format!("{p} ({d})"),
        (Some(p), None) => p.clone(),
        (None, _) => String::new(),
    };
    let (Some(rate), Some(lead), Some(preamp), Some(peak)) = (
        c.running_rate_hz,
        c.lead_samples,
        c.preamp_db,
        c.peak_gain_db,
    ) else {
        return if c.enabled {
            format!("{label}, not running")
        } else {
            format!("disabled ({})", c.preset.as_deref().unwrap_or(""))
        };
    };
    let source = c
        .source_rate_hz
        .map_or_else(String::new, |s| format!("{s} -> "));
    let running = format!(
        "{source}{rate} Hz, preamp {:.1} dB, peak {:+.1} dB, lead {lead} samples",
        r(preamp),
        r(peak)
    );
    match (&c.preset, c.enabled) {
        (Some(_), true) => format!("{label}, {running}"),
        (Some(_), false) => format!("disabled ({label}), still running {running}"),
        (None, _) => format!("switched off, still running {running}"),
    }
}

/// The `status` line of the latency: the total and where it comes from.
fn latency_line(l: &audigma_engine::LatencyTelemetry) -> String {
    format!(
        "{:.1} ms (input {:.1}, eq {:.1}, convolution {:.1}, cascade {:.1}, limiter {:.1})",
        l.total_ms, l.input_ms, l.eq_ms, l.convolution_ms, l.cascade_ms, l.limiter_ms
    )
}

/// The `status` line of the latency the input reports to its sources: the total and its parts.
fn reported_latency_line(l: &audigma_engine::ReportedLatencyTelemetry) -> String {
    format!(
        "{:.1} ms (input buffer {:.1}, dsp {:.1}, output buffer {:.1}, device {:.1})",
        l.total_ms, l.input_buffer_ms, l.dsp_ms, l.output_buffer_ms, l.device_ms
    )
}

/// The `status` line of the EQ.
fn eq_line(eq: &audigma_engine::EqStatus) -> String {
    let set: Vec<String> = [("primary", &eq.primary), ("overlay", &eq.overlay)]
        .into_iter()
        .filter_map(|(slot, name)| name.as_ref().map(|n| format!("{slot} {n}")))
        .collect();
    if !eq.enabled {
        return if set.is_empty() {
            "disabled".to_string()
        } else {
            format!("disabled ({})", set.join(", "))
        };
    }
    if set.is_empty() {
        return "off".to_string();
    }
    let mut parts = vec![format!(
        "primary {}",
        eq.primary.as_deref().unwrap_or("off")
    )];
    if let Some(overlay) = &eq.overlay {
        parts.push(if eq.overlay_active {
            format!("overlay {overlay}")
        } else {
            format!("overlay {overlay} (inactive: same as primary)")
        });
    }
    if let Some(preamp) = eq.preamp_db {
        // A preamp that rounds to zero (a fitted cut a few µdB above 0 dB) prints as `0.0`.
        let preamp = (preamp * 10.0).round() / 10.0 + 0.0;
        parts.push(format!("preamp {preamp:.1} dB"));
    }
    parts.join(", ")
}

/// Sends a request that must reach a running daemon (`pause`/`resume`); `verb` names it in output.
fn send_lifecycle(instance: Option<&str>, request: IpcRequest, done: &str) -> Result<(), CliError> {
    let target = resolve_target(instance)?;
    match ControlClient::send(&target, request) {
        Ok(IpcResponse::Ok) => {
            eprintln!("audigma: instance '{}' {done}.", target.name());
            Ok(())
        }
        Ok(IpcResponse::Error(msg)) => Err(CliError::Daemon(msg)),
        Ok(_) => Ok(()),
        Err(IpcError::DaemonNotRunning(name)) => Err(CliError::Daemon(format!(
            "instance '{name}' is not running"
        ))),
        Err(e) => Err(CliError::Ipc(e)),
    }
}

pub fn run_pause(args: PauseArgs) -> Result<(), CliError> {
    send_lifecycle(
        args.instance.instance.as_deref(),
        IpcRequest::Pause,
        "paused",
    )
}

pub fn run_resume(args: ResumeArgs) -> Result<(), CliError> {
    send_lifecycle(
        args.instance.instance.as_deref(),
        IpcRequest::Resume,
        "resumed",
    )
}

pub fn run_stop(args: StopArgs) -> Result<(), CliError> {
    let target = resolve_target(args.instance.instance.as_deref())?;
    match ControlClient::send(&target, IpcRequest::Stop) {
        Ok(IpcResponse::Ok) => {
            eprintln!(
                "audigma: stop request sent to instance '{}'.",
                target.name()
            );
            Ok(())
        }
        Ok(IpcResponse::Error(msg)) => Err(CliError::Daemon(msg)),
        Ok(_) => Ok(()),
        Err(IpcError::DaemonNotRunning(name)) => {
            eprintln!("audigma: instance '{name}' is not running.");
            Ok(())
        }
        Err(e) => Err(CliError::Ipc(e)),
    }
}

/// Queries one instance. `Ok(None)` means it is not running.
fn query_status(
    target: &Instance,
) -> Result<Option<Box<audigma_engine::DaemonTelemetry>>, CliError> {
    match ControlClient::send(target, IpcRequest::GetStatus) {
        Ok(IpcResponse::Telemetry(telem)) => Ok(Some(telem)),
        Ok(IpcResponse::Error(msg)) => Err(CliError::Daemon(msg)),
        Ok(_) => Ok(None),
        Err(IpcError::DaemonNotRunning(_)) => Ok(None),
        Err(e) => Err(CliError::Ipc(e)),
    }
}

fn telemetry_json(
    name: &str,
    telem: &audigma_engine::DaemonTelemetry,
) -> Result<serde_json::Value, CliError> {
    let mut value =
        serde_json::to_value(telem).map_err(|e| CliError::Serialization(e.to_string()))?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("instance".to_string(), json!(name));
    }
    Ok(value)
}

pub fn run_status(args: StatusArgs) -> Result<(), CliError> {
    // Bare `status` reports every live instance; `-i` reports exactly one.
    let targets: Vec<Instance> = match args.instance.instance.as_deref() {
        Some(name) => vec![Instance::new(name)?],
        None => {
            let live = list_live_instances(None);
            if live.is_empty() {
                vec![Instance::default_instance()]
            } else {
                live.into_iter()
                    .map(Instance::new)
                    .collect::<Result<_, _>>()?
            }
        }
    };
    if args.watch && targets.len() > 1 {
        return Err(CliError::Other(
            "--watch needs a single instance; choose one with -i/--instance".to_string(),
        ));
    }

    loop {
        let mut json_out = Vec::new();
        for (idx, target) in targets.iter().enumerate() {
            match query_status(target)? {
                Some(telem) if args.json => json_out.push(telemetry_json(target.name(), &telem)?),
                Some(telem) => {
                    if idx > 0 {
                        println!();
                    }
                    println!("Audigma Daemon Status (instance: {}):", target.name());
                    print_telemetry(&telem);
                }
                None if args.json => json_out.push(json!({
                    "instance": target.name(),
                    "status": "stopped",
                    "running": false
                })),
                None => eprintln!("audigma: instance '{}' is not running.", target.name()),
            }
        }
        if args.json {
            let value = if json_out.len() == 1 {
                json_out.remove(0)
            } else {
                serde_json::Value::Array(json_out)
            };
            let text = serde_json::to_string_pretty(&value)
                .map_err(|e| CliError::Serialization(e.to_string()))?;
            println!("{text}");
        }

        if !args.watch {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1000));
    }

    Ok(())
}

/// Sends `SetEq` for `slot` (`off` clears it) and reports what the daemon did.
fn set_eq(target: &Instance, slot: EqSlot, preset: &str) -> Result<(), CliError> {
    let name = (preset != "off").then(|| preset.to_string());
    let request = IpcRequest::SetEq { slot, preset: name };
    let report = send_set_apply(target, request)?;
    print!("{}", eq_set_message(slot, preset, &report));
    Ok(())
}

/// What `audigma set eq` prints for the daemon's report.
fn eq_set_message(slot: EqSlot, preset: &str, report: &ApplyReport) -> String {
    if report.changes.is_empty() {
        return format!("EQ {slot} is already {preset}.\n");
    }
    applied_suffix(&format!("EQ {slot} set to {preset}"), report)
}

/// Sends `SetLoudness` and reports what the daemon did.
fn set_loudness(target: &Instance, enabled: bool) -> Result<(), CliError> {
    let report = send_set_apply(target, IpcRequest::SetLoudness { enabled })?;
    print!("{}", loudness_set_message(enabled, &report));
    Ok(())
}

/// Sends `SetLoudnessReference` for `value` (`current` or a volume as `set volume` takes it).
fn set_loudness_reference(target: &Instance, value: &str) -> Result<(), CliError> {
    let (reference, given) = if value == "current" {
        (LoudnessReference::Current, None)
    } else {
        let level = match parse_volume_arg(value).map_err(CliError::Volume)? {
            VolumeArg::Percent(p) => VolumeLevel::Percent(p),
            VolumeArg::Db(db) => VolumeLevel::Db(validate_volume_db(db).map_err(CliError::Volume)?),
        };
        let reference = match level {
            VolumeLevel::Percent(p) => LoudnessReference::Percent(p),
            VolumeLevel::Db(db) => LoudnessReference::Db(db),
        };
        (reference, Some(reference_given(level)))
    };
    let report = send_set_apply(target, IpcRequest::SetLoudnessReference { reference })?;
    print!("{}", loudness_reference_message(given, &report));
    Ok(())
}

/// Sends an apply-only `set` request and returns the daemon's report.
fn send_set_apply(target: &Instance, request: IpcRequest) -> Result<ApplyReport, CliError> {
    match ControlClient::send(target, request) {
        Ok(IpcResponse::ConfigApplied(report)) => Ok(*report),
        Ok(IpcResponse::ConfigError(e)) => Err(CliError::Daemon(e.to_string())),
        Ok(IpcResponse::Error(msg)) => Err(CliError::Daemon(msg)),
        Ok(_) => Err(CliError::Daemon("unexpected reply from the daemon".into())),
        Err(e) => Err(CliError::Ipc(e)),
    }
}

/// The trailing lines of every apply-only `set` message.
fn applied_suffix(what: &str, report: &ApplyReport) -> String {
    let mut text = format!(
        "{what} (revision {}). Run `audigma config save` to keep it.\n",
        report.revision
    );
    if report.deferred {
        text.push_str("The daemon is paused: it takes effect at resume.\n");
    }
    text
}

/// What `audigma set loudness` prints for the daemon's report.
fn loudness_set_message(enabled: bool, report: &ApplyReport) -> String {
    let state = if enabled { "on" } else { "off" };
    if report.changes.is_empty() {
        return format!("Loudness is already {state}.\n");
    }
    applied_suffix(&format!("Loudness {state}"), report)
}

/// What `audigma set loudness-reference` prints. `given` is the reference as requested; for
/// `current` it is `None` and the stored value is read from the report's change entry (which
/// holds the value as written to the config: `"63%"` or a dB number). With no change there is
/// no entry, and the message says the reference already is the current volume.
fn loudness_reference_message(given: Option<String>, report: &ApplyReport) -> String {
    let stored = report
        .changes
        .iter()
        .find(|c| c.key == "loudness.reference_volume")
        .and_then(|c| match c.new.as_ref()? {
            toml::Value::String(s) => Some(s.clone()),
            toml::Value::Float(db) => Some(format!("{db} dB")),
            _ => None,
        });
    if report.changes.is_empty() {
        return match given {
            Some(r) => format!("Loudness reference is already {r}.\n"),
            None => "Loudness reference is already the current volume.\n".to_string(),
        };
    }
    let shown = given
        .or(stored)
        .unwrap_or_else(|| "the current volume".into());
    applied_suffix(&format!("Loudness reference set to {shown}"), report)
}

/// Sends `SetCrossfeed` for `choice` and reports what the daemon did.
fn set_crossfeed(target: &Instance, choice: CrossfeedChoice) -> Result<(), CliError> {
    let (enabled, variant) = choice.edit();
    let report = send_set_apply(target, IpcRequest::SetCrossfeed { enabled, variant })?;
    print!("{}", crossfeed_set_message(choice, &report));
    Ok(())
}

/// What `audigma set crossfeed` prints for the daemon's report.
fn crossfeed_set_message(choice: CrossfeedChoice, report: &ApplyReport) -> String {
    let what = match choice {
        CrossfeedChoice::Off => "off".to_string(),
        CrossfeedChoice::On => "on".to_string(),
        CrossfeedChoice::Bauer | CrossfeedChoice::Meier => {
            let (_, variant) = choice.edit();
            format!("on ({})", variant_label(variant.expect("a variant choice")))
        }
    };
    if report.changes.is_empty() {
        return format!("Crossfeed is already {what}.\n");
    }
    applied_suffix(&format!("Crossfeed {what}"), report)
}

/// Sends `SetConvolution` for `preset` (`off` clears it) and reports what the daemon did. The
/// daemon reads and compiles the preset's files before it answers, so a bad file is an error here.
fn set_convolution(target: &Instance, preset: &str) -> Result<(), CliError> {
    let request = IpcRequest::SetConvolution {
        preset: super::convolution::preset_choice(preset),
    };
    let report = send_set_apply(target, request)?;
    print!("{}", convolution_set_message(preset, &report));
    Ok(())
}

/// What `audigma set convolution` prints for the daemon's report.
fn convolution_set_message(preset: &str, report: &ApplyReport) -> String {
    if report.changes.is_empty() {
        return format!("Convolution is already {preset}.\n");
    }
    applied_suffix(&format!("Convolution set to {preset}"), report)
}

pub fn run_set(args: SetArgs) -> Result<(), CliError> {
    let target = resolve_target(args.instance.instance.as_deref())?;
    let req = match args.command {
        SetCommands::Eq { preset } => return set_eq(&target, EqSlot::Primary, &preset),
        SetCommands::EqOverlay { preset } => return set_eq(&target, EqSlot::Overlay, &preset),
        SetCommands::Loudness { state } => return set_loudness(&target, state == OnOff::On),
        SetCommands::Crossfeed { state } => return set_crossfeed(&target, state),
        SetCommands::Convolution { preset } => return set_convolution(&target, &preset),
        SetCommands::LoudnessReference { value } => {
            return set_loudness_reference(&target, &value);
        }
        SetCommands::Volume { value } => {
            match parse_volume_arg(&value).map_err(CliError::Volume)? {
                VolumeArg::Percent(percent) => IpcRequest::SetVolumePercent { percent },
                VolumeArg::Db(volume_db) => IpcRequest::SetVolume {
                    volume_db: validate_volume_db(volume_db).map_err(CliError::Volume)?,
                },
            }
        }
    };

    match ControlClient::send(&target, req) {
        Ok(IpcResponse::Ok) => {
            eprintln!("audigma: setting updated successfully.");
            Ok(())
        }
        Ok(IpcResponse::Error(msg)) => Err(CliError::Daemon(msg)),
        Ok(_) => Ok(()),
        Err(e) => Err(CliError::Ipc(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audigma_engine::EqStatus;

    fn status(
        enabled: bool,
        primary: Option<&str>,
        overlay: Option<&str>,
        overlay_active: bool,
        preamp_db: Option<f64>,
    ) -> EqStatus {
        EqStatus {
            enabled,
            primary: primary.map(str::to_string),
            overlay: overlay.map(str::to_string),
            overlay_active,
            preamp_db,
        }
    }

    #[test]
    fn the_loudness_line_reports_the_resolved_state() {
        let mut l = audigma_engine::LoudnessStatus {
            enabled: true,
            reference_db: -8.24,
            level_db: -12.0,
            peak_boost_db: 9.4,
            preamp_db: -9.4,
        };
        assert_eq!(
            loudness_line(&l),
            "on, ref -8.2 dB, level -12.0 dB, boost +9.4 dB, preamp -9.4 dB"
        );
        l.enabled = false;
        l.level_db = -0.01;
        assert!(loudness_line(&l).starts_with("off (gliding out), ref -8.2 dB, level 0.0 dB"));
    }

    #[test]
    fn the_crossfeed_line_reports_the_target_and_the_preamp() {
        let mut c = audigma_engine::CrossfeedTelemetry {
            enabled: true,
            active: true,
            variant: Some(audigma_dsp::CrossfeedVariant::Meier),
            cutoff_hz: Some(650.0),
            feed_db: Some(10.0),
            preamp_db: -3.456,
        };
        assert_eq!(
            crossfeed_line(&c),
            "on, Meier, cutoff 650 Hz, feed 10 dB, preamp -3.5 dB"
        );
        c.enabled = false;
        c.variant = None;
        c.cutoff_hz = None;
        c.feed_db = None;
        assert_eq!(crossfeed_line(&c), "off (gliding out), preamp -3.5 dB");
    }

    #[test]
    fn the_crossfeed_set_message_names_the_choice() {
        let changed = report(
            vec![audigma_settings::Change {
                key: "crossfeed.enabled".into(),
                tier: audigma_settings::ApplyTier::Live,
                old: None,
                new: Some(true.into()),
            }],
            false,
        );
        assert_eq!(
            crossfeed_set_message(CrossfeedChoice::Meier, &changed),
            "Crossfeed on (Meier) (revision 7). Run `audigma config save` to keep it.\n"
        );
        assert!(
            crossfeed_set_message(CrossfeedChoice::Off, &changed).starts_with("Crossfeed off (")
        );
        assert_eq!(
            crossfeed_set_message(CrossfeedChoice::On, &report(Vec::new(), false)),
            "Crossfeed is already on.\n"
        );
        assert_eq!(
            crossfeed_set_message(CrossfeedChoice::Bauer, &report(Vec::new(), false)),
            "Crossfeed is already on (Bauer).\n"
        );
    }

    fn convolution_telemetry(active: bool) -> audigma_engine::ConvolutionTelemetry {
        audigma_engine::ConvolutionTelemetry {
            enabled: true,
            preset: Some("room".into()),
            description: Some("Living room".into()),
            active,
            source_rate_hz: Some(48_000),
            running_rate_hz: active.then_some(176_400),
            lead_samples: active.then_some(123),
            preamp_db: active.then_some(-3.24),
            peak_gain_db: active.then_some(3.24),
        }
    }

    #[test]
    fn the_convolution_line_reports_the_selection_and_the_running_filter() {
        assert_eq!(
            convolution_line(&convolution_telemetry(true)),
            "room (Living room), 48000 -> 176400 Hz, preamp -3.2 dB, peak +3.2 dB, lead 123 samples"
        );
        assert_eq!(
            convolution_line(&convolution_telemetry(false)),
            "room (Living room), not running"
        );
        let mut off = convolution_telemetry(false);
        off.enabled = false;
        assert_eq!(convolution_line(&off), "disabled (room)");
        let mut gone = convolution_telemetry(true);
        gone.preset = None;
        assert!(convolution_line(&gone).starts_with("switched off, still running 48000"));
    }

    #[test]
    fn the_latency_line_splits_the_total() {
        let l = audigma_engine::LatencyTelemetry {
            input_ms: 0.94,
            eq_ms: 14.2,
            convolution_ms: 5.3,
            cascade_ms: 0.06,
            limiter_ms: 1.7,
            total_ms: 22.2,
        };
        assert_eq!(
            latency_line(&l),
            "22.2 ms (input 0.9, eq 14.2, convolution 5.3, cascade 0.1, limiter 1.7)"
        );
    }

    #[test]
    fn the_convolution_set_message_names_the_choice() {
        let changed = report(
            vec![audigma_settings::Change {
                key: "convolution.preset".into(),
                tier: audigma_settings::ApplyTier::Rebuild,
                old: None,
                new: Some(toml::Value::String("room".into())),
            }],
            false,
        );
        assert_eq!(
            convolution_set_message("room", &changed),
            "Convolution set to room (revision 7). Run `audigma config save` to keep it.\n"
        );
        assert_eq!(
            convolution_set_message("off", &report(Vec::new(), false)),
            "Convolution is already off.\n"
        );
    }

    #[test]
    fn the_eq_line_names_the_slots_and_the_preamp() {
        let line = |s| eq_line(&s);
        assert_eq!(
            line(status(true, Some("hd650"), Some("vocal"), true, Some(-4.0))),
            "primary hd650, overlay vocal, preamp -4.0 dB"
        );
        assert_eq!(
            line(status(true, None, Some("vocal"), true, Some(-2.5))),
            "primary off, overlay vocal, preamp -2.5 dB"
        );
        assert_eq!(
            line(status(true, Some("bassless"), None, false, Some(-2.25e-6))),
            "primary bassless, preamp 0.0 dB"
        );
        assert_eq!(
            line(status(true, Some("hd650"), Some("hd650"), false, None)),
            "primary hd650, overlay hd650 (inactive: same as primary)"
        );
        assert_eq!(
            line(status(false, Some("hd650"), None, false, None)),
            "disabled (primary hd650)"
        );
        assert_eq!(line(status(true, None, None, false, None)), "off");
    }

    fn report(changes: Vec<audigma_settings::Change>, deferred: bool) -> ApplyReport {
        ApplyReport {
            dry_run: false,
            changes,
            applied: None,
            deferred,
            pending_restart: Vec::new(),
            revision: 7,
            rebuild_reasons: Vec::new(),
        }
    }

    fn reference_change(new: toml::Value) -> audigma_settings::Change {
        audigma_settings::Change {
            key: "loudness.reference_volume".into(),
            tier: audigma_settings::ApplyTier::Live,
            old: None,
            new: Some(new),
        }
    }

    #[test]
    fn the_loudness_reference_message_reads_current_back_from_the_report() {
        let percent = report(vec![reference_change("63%".into())], false);
        assert_eq!(
            loudness_reference_message(None, &percent),
            "Loudness reference set to 63% (revision 7). Run `audigma config save` to keep it.\n"
        );
        let db = report(vec![reference_change(toml::Value::Float(-24.5))], true);
        let text = loudness_reference_message(None, &db);
        assert!(text.starts_with("Loudness reference set to -24.5 dB (revision 7)."));
        assert!(text.ends_with("The daemon is paused: it takes effect at resume.\n"));
        assert_eq!(
            loudness_reference_message(Some("70%".into()), &report(Vec::new(), false)),
            "Loudness reference is already 70%.\n"
        );
        assert_eq!(
            loudness_reference_message(None, &report(Vec::new(), false)),
            "Loudness reference is already the current volume.\n"
        );
    }
}
