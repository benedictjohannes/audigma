//! Handler for `audigma run` daemon subcommand.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use audigma_dsp::config::TargetRateSpec;
use audigma_dsp::rates::PcmRateHz;
use audigma_engine::StreamExitReason;
use audigma_engine::live_pipeline::{
    DaemonControlHandle, DaemonOutputFormat, DaemonState, DaemonVolumeMode, DspSession,
    LivePipeline,
};
use audigma_engine::traits::{AudioInput, AudioOutput, EngineError};
use audigma_engine::{PauseReason, PipelineTopology};
use audigma_io::alsa::{
    AlsaAudioOutput, AlsaHardwareMixer, AlsaOutputConfig, is_alsa_device_present,
    resolve_card_index, wait_for_alsa_device,
};
#[cfg(feature = "dbus")]
use audigma_io::dbus::DeviceReservation;
#[cfg(feature = "pipewire")]
use audigma_io::pipewire::{PipeWirePcmOutput, PipeWireVirtualSink};
use audigma_settings::DeviceWaitExpiry;
use audigma_settings::{InputBackend, OutputBackend, Settings};
use clap::Args;

use super::resolve_config_path;
use crate::error::CliError;
use crate::ipc::{ControlServer, Instance};
use crate::live_config::{self, ApplySource, DaemonConfig};

/// Atomic pointer to the daemon running flag for signal handler shutdown.
static DAEMON_RUNNING_PTR: AtomicPtr<AtomicBool> = AtomicPtr::new(std::ptr::null_mut());

/// Set by `SIGHUP`; the `audigma-sighup` thread applies the config file.
static SIGHUP_PENDING: AtomicBool = AtomicBool::new(false);

extern "C" fn sigint_sigterm_handler(_: libc::c_int) {
    let ptr = DAEMON_RUNNING_PTR.load(Ordering::SeqCst);
    if !ptr.is_null() {
        unsafe {
            (*ptr).store(false, Ordering::SeqCst);
        }
    }
}

extern "C" fn sighup_handler(_: libc::c_int) {
    SIGHUP_PENDING.store(true, Ordering::SeqCst);
}

/// Applies the config file on `SIGHUP` (`systemctl --user reload`), like `audigma config
/// apply`; the apply logs its outcome. Polls the flag the signal handler sets, since nothing
/// else may run in a handler.
fn spawn_sighup_applier(config: Arc<DaemonConfig>, running: Arc<AtomicBool>) {
    let spawned = std::thread::Builder::new()
        .name("audigma-sighup".to_string())
        .spawn(move || {
            while running.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(200));
                if !SIGHUP_PENDING.swap(false, Ordering::SeqCst) {
                    continue;
                }
                let _ = config.apply(ApplySource::File, false);
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(target: "audigma::daemon", "could not start the SIGHUP handler: {e}");
    }
}

#[derive(Args, Debug)]
pub struct RunArgs {
    /// Optional configuration file path (default: $AUDIGMA_CONFIG, else ~/.config/audigma/config.toml)
    #[arg(short = 'c', long = "config", env = "AUDIGMA_CONFIG")]
    pub config: Option<PathBuf>,

    #[command(flatten)]
    pub instance: super::InstanceArgs,
}

/// Daemon-level telemetry values derived from a configuration.
struct StreamSummary {
    input_rate_hz: u32,
    output_format: DaemonOutputFormat,
    output_rate_hz: u32,
    filter: String,
    preamp_db: f64,
}

fn summarize(settings: &Settings) -> Result<StreamSummary, CliError> {
    let in_cfg = settings
        .input
        .as_ref()
        .ok_or_else(|| CliError::Config("missing [input] section in config".to_string()))?;
    if settings.output.is_none() {
        return Err(CliError::Config(
            "missing [output] section in config".to_string(),
        ));
    }
    let input_rate = in_cfg.rate_hz.unwrap_or(PcmRateHz::PCM_48000);
    let plan = settings.explain_for_input_rate(input_rate)?;
    let (output_format, output_rate_hz) = match plan.stream_spec.target {
        TargetRateSpec::Dsd { bit_rate } => (DaemonOutputFormat::Dsd, bit_rate.get()),
        TargetRateSpec::Pcm { rate, .. } => (DaemonOutputFormat::Pcm, rate.get()),
    };
    Ok(StreamSummary {
        input_rate_hz: input_rate.get(),
        output_format,
        output_rate_hz,
        filter: PipelineTopology::resolve(input_rate, plan.stream_spec.target)?
            .filter_description(&plan.dsp_config),
        preamp_db: plan.dsp_config.preamp_db,
    })
}

/// Whether the configured output exists, for the device-wait logic.
///
/// ALSA outputs are present while the card is; a PipeWire output with `target_node` set is
/// present while a node with that `node.name` is in the registry. A PipeWire output without a
/// target (the default sink) has nothing to wait for.
struct OutputPresence {
    alsa_device: Option<String>,
    #[cfg(feature = "pipewire")]
    pipewire: Option<audigma_io::PipeWireSinkWatcher>,
}

impl OutputPresence {
    fn new(out_cfg: &audigma_settings::OutputConfig, device: &str) -> Self {
        #[cfg(feature = "pipewire")]
        let pipewire = (out_cfg.backend == Some(OutputBackend::Pipewire))
            .then(|| out_cfg.target_node.as_deref().map(str::trim))
            .flatten()
            .filter(|n| !n.is_empty())
            .map(audigma_io::PipeWireSinkWatcher::start);
        Self {
            alsa_device: (out_cfg.backend == Some(OutputBackend::Alsa)).then(|| device.to_string()),
            #[cfg(feature = "pipewire")]
            pipewire,
        }
    }

    fn is_present(&self) -> bool {
        if let Some(device) = &self.alsa_device {
            return is_alsa_device_present(device);
        }
        #[cfg(feature = "pipewire")]
        if let Some(watcher) = &self.pipewire {
            return watcher.is_present();
        }
        true
    }

    /// Blocks up to `ms` until the output is present (hotplug event for ALSA, registry event
    /// for PipeWire). Returns whether it is present.
    fn wait_present(&self, ms: i64, cancel: &AtomicBool) -> bool {
        if let Some(device) = &self.alsa_device {
            return wait_for_alsa_device(device, ms, cancel).unwrap_or(false);
        }
        #[cfg(feature = "pipewire")]
        if let Some(watcher) = &self.pipewire {
            return watcher.wait_present(Duration::from_millis(ms.max(0) as u64), cancel);
        }
        true
    }

    /// The pinned PipeWire sink's presence flag, for the output stream to poll.
    fn pipewire_flag(&self) -> Option<Arc<AtomicBool>> {
        #[cfg(feature = "pipewire")]
        if let Some(watcher) = &self.pipewire {
            return Some(watcher.presence_flag());
        }
        None
    }

    /// A PipeWire target that is pinned but absent. A streaming I/O error in this state is the
    /// output stream starving because its sink went away, so it is handled as a device loss.
    fn pipewire_target_missing(&self) -> bool {
        #[cfg(feature = "pipewire")]
        if let Some(watcher) = &self.pipewire {
            return !watcher.is_present();
        }
        false
    }
}

/// How often the output-loop guard samples the PipeWire graph.
#[cfg(feature = "pipewire")]
const OUTPUT_LOOP_POLL: Duration = Duration::from_secs(5);

/// Starts a low-priority thread that reports when the PipeWire output stream is linked into
/// audigma's own input sink.
///
/// The session manager links a stream to the default sink when its `target.object` is unset or
/// matches no node, and the default sink can be audigma's own virtual sink. The audio then
/// recirculates inside audigma and nothing reaches a device, so the daemon looks healthy while
/// playing silence. The check looks at the actual links, so it also catches a stale
/// `output.target_node` and a default sink that changes while running. It logs once when the
/// loop appears and once when it clears.
#[cfg(feature = "pipewire")]
fn spawn_output_loop_guard(settings: &Settings, instance: &Instance, running: Arc<AtomicBool>) {
    let Some(sink_node) = settings.input.as_ref().and_then(|i| i.node_name.clone()) else {
        return;
    };
    let stream_node = format!("audigma_pcm_out_{}", instance.name());
    let spawned = std::thread::Builder::new()
        .name("audigma-loop-guard".to_string())
        .spawn(move || {
            let mut looped = false;
            let mut next_poll = Instant::now() + Duration::from_secs(2);
            while running.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(200));
                if Instant::now() < next_poll {
                    continue;
                }
                next_poll = Instant::now() + OUTPUT_LOOP_POLL;
                let Ok(targets) = audigma_io::output_link_targets(&stream_node) else {
                    continue;
                };
                let now = targets.contains(&sink_node);
                if now && !looped {
                    tracing::error!(
                        target: "audigma::daemon",
                        event = "output_loop",
                        stream = %stream_node,
                        sink = %sink_node,
                        "the PipeWire output is linked to audigma's own input sink, so audio recirculates and nothing is played; set `output.target_node` to a hardware sink, or choose another default sink"
                    );
                } else if !now && looped {
                    tracing::info!(
                        target: "audigma::daemon",
                        event = "output_loop_cleared",
                        stream = %stream_node,
                        "the PipeWire output is no longer linked to audigma's own sink"
                    );
                }
                looped = now;
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(target: "audigma::daemon", "could not start the output-loop guard: {e}");
    }
}

pub fn run_run(args: RunArgs) -> Result<(), CliError> {
    let instance = match args.instance.instance.clone() {
        Some(name) => Instance::new(name)?,
        None => Instance::default_instance(),
    };
    let daemon_start_time = Instant::now();
    // Absolute, so `status` names the file unambiguously for a client in another directory.
    let config_path = resolve_config_path(args.config.as_deref());
    let config_path = std::path::absolute(&config_path).unwrap_or(config_path);
    let (config_text, desired) = live_config::read_file(&config_path)?;
    // What runs at start; later sessions take the effective settings from `config`.
    let initial = live_config::runnable(&desired, &instance);

    // Take the single-instance lock before touching any device or PipeWire node, so a duplicate
    // instance fails fast without disturbing the running one.
    let instance_lock = instance.acquire_lock()?;

    #[cfg(feature = "pipewire")]
    if initial.output_backend() == Some(OutputBackend::Pipewire)
        && initial
            .output
            .as_ref()
            .is_none_or(|o| o.target_node.as_deref().is_none_or(|n| n.trim().is_empty()))
    {
        tracing::warn!(
            target: "audigma::daemon",
            event = "config_warning",
            "`output.target_node`: unset with a PipeWire output; if audigma's own sink becomes the default sink, the output is linked back into its own input and playback is silent. Setting it is strongly recommended"
        );
    }

    let summary = summarize(&initial)?;
    let channels = initial.input_channels();

    // Resolve placement once, before any thread is spawned or affinity narrowed, then restrict
    // the supervisor to the housekeeping set so helper threads inherit it. Placement is fixed
    // for the process lifetime: a `[runtime]` change needs a restart.
    let placement = crate::runtime::resolve(&initial, usize::from(channels), false)?;
    crate::runtime::apply_housekeeping(&placement);

    let control = DaemonControlHandle::new(
        summary.input_rate_hz,
        summary.output_format,
        summary.output_rate_hz,
        &summary.filter,
        summary.preamp_db,
    );
    control.set_config_path(config_path.clone());
    let config = DaemonConfig::new(
        config_path,
        instance.clone(),
        control.clone(),
        config_text,
        desired,
    )?;
    config.publish_live(&initial).map_err(CliError::Config)?;

    // Install SIGINT / SIGTERM handler to stop daemon cleanly
    DAEMON_RUNNING_PTR.store(Arc::as_ptr(&control.running) as *mut _, Ordering::SeqCst);
    unsafe {
        libc::signal(
            libc::SIGINT,
            sigint_sigterm_handler as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            sigint_sigterm_handler as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGHUP,
            sighup_handler as *const () as libc::sighandler_t,
        );
    }
    spawn_sighup_applier(Arc::clone(&config), control.running.clone());

    // Restore the saved volume and mute state, then keep saving changes until the daemon exits.
    // Done before the control socket is bound so the restored level is never raced by a client.
    // Read once at process start. Independent of `volume_control`: under `"none"` the volume is
    // kept (and saved) but not applied, while mute still is (`DaemonVolumeMode`).
    let _persister = initial
        .runtime_config()
        .persist_state
        .then(|| crate::persist::start(&instance, &control))
        .flatten();

    // System tray (`[runtime] systray`); read once at process start. The guard removes the icon
    // when the daemon exits. A `required` failure aborts before the control socket is bound.
    let _tray = crate::tray::start(
        initial.runtime_config().systray,
        &instance,
        &control,
        &config,
    )?;

    // Start Unix Control Socket. It outlives every pipeline session so `resume`/`stop` stay
    // reachable while paused.
    let _server = ControlServer::start(
        instance.clone(),
        instance_lock,
        control.clone(),
        Arc::clone(&config),
    )
    .map_err(CliError::Ipc)?;
    tracing::info!(
        target: "audigma::ipc",
        event = audigma_log::CONTROL_SOCKET_BOUND,
        instance = instance.name(),
        endpoint = %instance.display_endpoint(),
        "control socket bound"
    );

    // With a PipeWire output, watch for the output stream being linked into audigma's own sink.
    #[cfg(feature = "pipewire")]
    if initial.output_backend() == Some(OutputBackend::Pipewire) {
        spawn_output_loop_guard(&initial, &instance, control.running.clone());
    }

    // Supervisor loop: one pipeline session per iteration, each from the effective settings;
    // a pause parks here until resume, an applied `session`-tier change starts the next one.
    let mut held_input: Option<HeldInput> = None;
    let session_result: Result<(), CliError> = loop {
        let settings = config.effective();
        match summarize(&settings) {
            Ok(s) => control.reconfigure(
                s.input_rate_hz,
                s.output_format,
                s.output_rate_hz,
                &s.filter,
            ),
            Err(e) => break Err(e),
        }
        // This session starts from the current settings: it answers a waiting apply, and a
        // rebuild requested before it is already covered.
        control.take_rebuild_request();
        config.finish_pending(Ok(()));
        let result = run_session(
            &settings,
            &config,
            &placement,
            &control,
            &instance,
            &mut held_input,
        );
        if result.is_err() {
            held_input = None;
        }
        if result.is_err() || !control.is_running() {
            break result;
        }
        if !control.pause_requested() {
            if control.take_session_restart() {
                tracing::info!(
                    target: "audigma::daemon",
                    event = audigma_log::SESSION_RESTART,
                    instance = instance.name(),
                    "session released; starting it again with the applied configuration"
                );
                continue;
            }
            break result;
        }

        // A session restart requested together with the pause is covered by the resume.
        // Pause releases the sink as before.
        control.take_session_restart();
        held_input = None;
        config.finish_pending(Ok(()));
        tracing::info!(
            target: "audigma::daemon",
            event = audigma_log::DAEMON_PAUSE,
            instance = instance.name(),
            "pipeline released; daemon paused"
        );
        // The resume starts from the effective settings (applies while paused update them);
        // it does not re-read the file, which is `audigma config apply`'s job.
        if !control.park_until_resume(Duration::from_millis(100)) {
            break Ok(());
        }
        tracing::info!(
            target: "audigma::daemon",
            event = audigma_log::DAEMON_RESUME,
            instance = instance.name(),
            "resuming pipeline"
        );
    };

    // Unregister signal handler
    DAEMON_RUNNING_PTR.store(std::ptr::null_mut(), Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_DFL);
        libc::signal(libc::SIGTERM, libc::SIG_DFL);
    }

    session_result?;

    tracing::info!(
        target: "audigma::daemon",
        event = audigma_log::DAEMON_STOP,
        reason = "clean",
        uptime_s = daemon_start_time.elapsed().as_secs(),
        "daemon stopped cleanly"
    );

    Ok(())
}

/// Prepares the pipeline from the current effective settings at `rate`. Every re-prepare
/// (rate switch, rebuild, device return) goes through here, so it also completes a pending
/// rebuild request.
fn prepare_current(
    config: &DaemonConfig,
    control: &DaemonControlHandle,
    rate: PcmRateHz,
    worker_setup: &audigma_engine::WorkerSetup,
) -> Result<(Settings, LivePipeline), CliError> {
    let rebuild = control.take_rebuild_request();
    let (settings, convolution) = config.effective_with_convolution();
    // The bank was compiled by the apply thread; this only picks the entry of `rate`.
    let prepared =
        LivePipeline::prepare_with_workers(settings.clone(), rate, Some(worker_setup.clone()))
            .and_then(|p| p.with_convolution(convolution));
    if rebuild {
        config.finish_pending(prepared.as_ref().map(|_| ()).map_err(ToString::to_string));
    }
    Ok((settings, prepared?))
}

/// The input sink (and its real-time log drainer) kept alive between two sessions.
///
/// A session-tier apply that changes no `[input]` key restarts only the output side. Dropping
/// the PipeWire sink anyway would unregister it, and WirePlumber does not bring the apps'
/// streams back to it: they stay on the default sink (observed in live playback tests).
/// While no session runs, the sink's ring fills and PipeWire leaves the buffers queued, so the
/// apps wait instead of losing audio.
struct HeldInput {
    driver: Box<dyn AudioInput>,
    drainer: audigma_log::RtLogDrainerHandle,
    /// The settings the sink was registered with.
    settings: Settings,
}

/// Whether a sink registered with `held` can serve a session of `new`: only a session-tier
/// `[input]` change (backend, node name, rates, buffers, DSD limit) needs a new registration.
fn sink_reusable(held: &Settings, new: &Settings) -> bool {
    !held
        .diff(new)
        .iter()
        .any(|c| c.tier == audigma_settings::ApplyTier::Session && c.key.starts_with("input."))
}

/// Runs one pipeline session (devices, PipeWire sink, DSP workers, feed loop) until the daemon
/// is stopped or paused, then releases all of it but a sink handed back in `held_input`.
/// `settings` holds the session-tier values for the whole session; re-prepares take the
/// then-current effective settings from `config`.
fn run_session(
    settings: &Settings,
    config: &DaemonConfig,
    placement: &audigma_engine::Placement,
    control: &DaemonControlHandle,
    instance: &Instance,
    held_input: &mut Option<HeldInput>,
) -> Result<(), CliError> {
    let in_cfg = settings
        .input
        .as_ref()
        .ok_or_else(|| CliError::Config("missing [input] section in config".to_string()))?;
    let out_cfg = settings
        .output
        .as_ref()
        .ok_or_else(|| CliError::Config("missing [output] section in config".to_string()))?;

    // A sink held over from the previous session is reused when no `[input]` key it was
    // registered with changed. The pipeline then starts at the rate the sink last acknowledged,
    // not the configured one: a dynamic rate switch may have moved it, and the sink's queued
    // audio and format state stay valid only for that rate.
    let held = held_input
        .take()
        .filter(|h| sink_reusable(&h.settings, settings));
    let input_rate = match &held {
        Some(h) => h.driver.info().sample_rate,
        None => in_cfg.rate_hz.unwrap_or(PcmRateHz::PCM_48000),
    };
    let channels = in_cfg.channels.unwrap_or(2);

    let worker_setup = crate::runtime::worker_setup(placement);
    #[cfg(feature = "pipewire")]
    let pw_placement = placement.pipewire();

    let plan = settings.explain_for_input_rate(input_rate)?;
    let target_spec = plan.stream_spec.target;

    // The supervisor published the configured input rate. A kept sink may run at another one
    // (a dynamic rate switch moved it), and nothing switches rate to correct the telemetry.
    {
        let (output_format, output_rate_hz) = match target_spec {
            TargetRateSpec::Dsd { bit_rate } => (DaemonOutputFormat::Dsd, bit_rate.get()),
            TargetRateSpec::Pcm { rate, .. } => (DaemonOutputFormat::Pcm, rate.get()),
        };
        control.set_stream_config(
            input_rate.get(),
            output_format,
            output_rate_hz,
            &PipelineTopology::resolve(input_rate, target_spec)?
                .filter_description(&plan.dsp_config),
        );
    }

    tracing::info!(
        target: "audigma::daemon",
        event = audigma_log::DAEMON_START,
        instance = instance.name(),
        config = %config.path().display(),
        input_backend = ?in_cfg.backend,
        input_rate_hz = input_rate.get(),
        channels,
        output_backend = ?out_cfg.backend,
        filter = %PipelineTopology::resolve(input_rate, target_spec)?.filter_description(&plan.dsp_config),
        "starting live daemon"
    );

    // Set up Input Backend helper closure
    let out_buf_ms = out_cfg.buffer_ms();

    let create_input_driver =
        |in_cfg: &audigma_settings::InputConfig| -> Result<Box<dyn AudioInput>, EngineError> {
            match in_cfg.backend() {
                #[cfg(feature = "pipewire")]
                InputBackend::Pipewire => {
                    let mut sink = PipeWireVirtualSink::from_input_config_with_placement(
                        in_cfg,
                        input_rate.get(),
                        128,
                        Some(pw_placement.clone()),
                    )
                    .map_err(|e| EngineError::AudioBackend {
                        backend: "pipewire",
                        message: format!("failed to bind PipeWire virtual sink: {e}"),
                    })?;
                    // Audigma is authoritative: seed the stream's Props before PipeWire
                    // reports its own defaults (the streaming loop repeats this as a handshake).
                    sink.push_volume(audigma_engine::volume_sync::seed(control));
                    Ok(Box::new(sink))
                }
                #[cfg(not(feature = "pipewire"))]
                InputBackend::Pipewire => Err(EngineError::AudioBackend {
                    backend: "pipewire",
                    message: "PipeWire feature is disabled in this build".to_string(),
                }),
            }
        };

    let (mut input_driver, rt_drainer_handle, sink_settings) = match held {
        Some(h) => {
            tracing::info!(
                target: "audigma::daemon",
                event = "input_sink_kept",
                input_rate_hz = input_rate.get(),
                "kept the registered input sink across the session restart"
            );
            (Some(h.driver), Some(h.drainer), h.settings)
        }
        None => {
            let mut driver = create_input_driver(in_cfg)?;
            // Drain the sink's real-time log events on their own thread.
            let mut rt_drainer = audigma_log::RtLogDrainer::new();
            if let Some(consumer) = driver.take_rt_consumer() {
                let dropped = driver
                    .dropped_rt_events()
                    .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicU64::new(0)));
                rt_drainer.add_channel(consumer, dropped);
            }
            if let Some(recorder) = driver.decimation_recorder() {
                rt_drainer.add_decimation_recorder(recorder);
            }
            (Some(driver), Some(rt_drainer.spawn()), settings.clone())
        }
    };

    // Helper closure to create/open output backend driver. `settings` are the current
    // effective settings: the target keys may have changed since the session started.
    let create_output_driver = |settings: &Settings,
                                out_cfg: &audigma_settings::OutputConfig,
                                target: &TargetRateSpec,
                                target_presence: Option<Arc<AtomicBool>>|
     -> Result<Box<dyn AudioOutput>, EngineError> {
        #[cfg(not(feature = "pipewire"))]
        let _ = &target_presence;
        match out_cfg.backend {
            Some(OutputBackend::Alsa) => {
                let alsa_config =
                    AlsaOutputConfig::from_settings(settings, target).map_err(|e| {
                        EngineError::DeviceUnavailable {
                            device: settings
                                .output
                                .as_ref()
                                .and_then(|o| o.device.clone())
                                .unwrap_or_else(|| "default".to_string()),
                            reason: format!("failed to configure ALSA output: {e}"),
                        }
                    })?;
                let target_device = alsa_config.device.clone();
                let alsa_out = AlsaAudioOutput::open(alsa_config).map_err(|e| match e {
                    audigma_io::AlsaOutputError::DeviceDisconnected(reason) => {
                        EngineError::DeviceDisconnected(reason)
                    }
                    audigma_io::AlsaOutputError::Io(err) => EngineError::Io(err),
                    other => EngineError::DeviceUnavailable {
                        device: target_device,
                        reason: format!("failed to open ALSA output: {other}"),
                    },
                })?;
                Ok(Box::new(alsa_out))
            }
            #[cfg(feature = "pipewire")]
            Some(OutputBackend::Pipewire) => {
                let target_node = out_cfg.target_node.as_deref();
                let pw_rate = match target {
                    TargetRateSpec::Pcm { rate, .. } => rate.get(),
                    TargetRateSpec::Dsd { bit_rate } => {
                        return Err(EngineError::InvalidTopology {
                            message: format!(
                                "PipeWire PCM output cannot carry DSD bit rate {bit_rate}"
                            ),
                        });
                    }
                };
                let mut pw_out = PipeWirePcmOutput::new(
                    &format!("audigma_pcm_out_{}", instance.name()),
                    target_node,
                    pw_rate,
                    channels as u32,
                    out_buf_ms,
                    out_cfg.quantum_frames().frames(),
                    Some(pw_placement.clone()),
                )
                .map_err(|e| EngineError::AudioBackend {
                    backend: "pipewire",
                    message: format!("failed to initialize PipeWire output: {e}"),
                })?;
                if let Some(flag) = target_presence {
                    pw_out.set_target_presence(flag);
                }
                Ok(Box::new(pw_out))
            }
            #[cfg(not(feature = "pipewire"))]
            Some(OutputBackend::Pipewire) => Err(EngineError::AudioBackend {
                backend: "pipewire",
                message: "PipeWire feature is disabled in this build".to_string(),
            }),
            None => Err(EngineError::InvalidTopology {
                message: "[output] backend is required for 'audigma run'".to_string(),
            }),
        }
    };

    // Daemon loop runs on its own `audigma-loop` thread; this thread stays SCHED_OTHER as supervisor.
    let (startup_tx, startup_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let loop_result: Result<(), CliError> = std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("audigma-loop".to_string())
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, || -> Result<(), CliError> {
                // Loop placement: housekeeping affinity (or `loop_cpu`) + RT `p`
                // (RESET_ON_FORK: children start SCHED_OTHER)
                let loop_fatal = crate::runtime::rt_failure_is_fatal(placement, &placement.loop_);
                let loop_rt = crate::runtime::apply_logged(
                    "audigma-loop",
                    None,
                    &placement.loop_,
                    loop_fatal,
                );
                let fatal = loop_fatal && loop_rt.is_err();
                // Startup handshake: tell the supervisor whether placement succeeded.
                let _ = startup_tx.send(loop_rt.clone());
                if fatal {
                    return Err(CliError::Realtime(loop_rt.unwrap_err()));
                }

                    // D-Bus device reservation if exclusive ALSA output is selected
                    #[cfg(feature = "dbus")]
                    let mut _reservation: Option<DeviceReservation> =
                        if out_cfg.backend == Some(OutputBackend::Alsa) && out_cfg.reserve_device.unwrap_or(true) {
                            let card_idx = out_cfg
                                .device
                                .as_deref()
                                .and_then(resolve_card_index)
                                .unwrap_or(0);

                            match DeviceReservation::acquire(card_idx, "audigma", 100) {
                                Ok(res) => {
                                    tracing::info!(
                                        target: "audigma::daemon",
                                        event = audigma_log::DEVICE_LOCK,
                                        acquired = true,
                                        card = card_idx,
                                        name = res.well_known_name(),
                                        "device lock acquired via D-Bus org.freedesktop.ReserveDevice1"
                                    );
                                    Some(res)
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        target: "audigma::daemon",
                                        event = audigma_log::DEVICE_LOCK,
                                        acquired = false,
                                        card = card_idx,
                                        error = %e,
                                        "failed to acquire D-Bus reservation"
                                    );
                                    None
                                }
                            }
                        } else {
                            None
                        };

                    // Prepare and Run Live Pipeline
                    // The settings and the convolution bank read together: `pipeline` is prepared
                    // from exactly this pair.
                    let (pipeline_settings, convolution) = config.effective_with_convolution();
                    let mut pipeline = LivePipeline::prepare_with_workers(
                        pipeline_settings.clone(),
                        input_rate,
                        Some(worker_setup.clone()),
                    )?
                    .with_convolution(convolution)?;
                    // The settings `pipeline` was prepared from.
                    let mut current_settings = pipeline_settings;
                    // Worker pool persists across rate switches and device reconnects.
                    let mut dsp_session = DspSession::new();
                    let mut current_input_rate = input_rate;
                    let mut current_target_spec = target_spec;
                    let mut generation: u64 = 1;

                    let target_device = match out_cfg.backend {
                        Some(OutputBackend::Pipewire) => out_cfg
                            .target_node
                            .clone()
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| "default".to_string()),
                        _ => out_cfg
                            .device
                            .clone()
                            .unwrap_or_else(|| "default".to_string()),
                    };
                    let presence = OutputPresence::new(out_cfg, &target_device);
                    let custom_mixer_control = out_cfg.mixer_control();
                    let vol_control_mode = out_cfg.volume_control();
                    // `device_wait_*` and `keep_audio_sink_ms` are read when a wait starts,
                    // so an applied change takes effect at the next wait.

                    let mut hw_mixer: Option<AlsaHardwareMixer> = if out_cfg.backend == Some(OutputBackend::Alsa) {
                        match AlsaHardwareMixer::open(&target_device, custom_mixer_control) {
                            Ok(m) => {
                                tracing::info!(
                                    target: "audigma::alsa",
                                    event = "hardware_mixer_bound",
                                    control = m.element_name(),
                                    "bound to ALSA mixer control"
                                );
                                Some(m)
                            }
                            Err(e) => {
                                tracing::info!(
                                    target: "audigma::alsa",
                                    event = audigma_log::HARDWARE_MIXER_UNAVAILABLE,
                                    device = %target_device,
                                    error = %e,
                                    "hardware mixer unavailable"
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };

                    let active_vol_mode = match vol_control_mode {
                        audigma_settings::VolumeControlMode::HardwareSoftwareFallback => {
                            if hw_mixer.is_some() {
                                DaemonVolumeMode::Hardware
                            } else {
                                DaemonVolumeMode::Software
                            }
                        }
                        audigma_settings::VolumeControlMode::Hardware => {
                            if hw_mixer.is_none() {
                                tracing::warn!(
                                    target: "audigma::daemon",
                                    event = audigma_log::VOLUME_MODE,
                                    "hardware volume requested but no mixer element found; digital gain locked at 0 dBFS"
                                );
                            }
                            DaemonVolumeMode::Hardware
                        }
                        audigma_settings::VolumeControlMode::Software => DaemonVolumeMode::Software,
                        audigma_settings::VolumeControlMode::None => DaemonVolumeMode::None,
                    };
                    control.set_volume_mode(active_vol_mode);
                    tracing::info!(
                        target: "audigma::daemon",
                        event = audigma_log::VOLUME_MODE,
                        active = %active_vol_mode,
                        configured = ?vol_control_mode,
                        "volume mode configured"
                    );

                    let mut current_output: Option<Box<dyn AudioOutput>> = None;
                let mut drain_bufs: Vec<Vec<f64>> = vec![vec![0.0; 256]; channels as usize];

                    // Resilient daemon loop
                    while control.is_active() {
                        // Step 1: Ensure output device is connected and opened
                        if current_output.is_none() {
                            if !presence.is_present() {
                                let wait_cfg = config.effective().output.unwrap_or_default();
                                let device_wait_ms = wait_cfg.device_wait_ms();
                                let expiry = wait_cfg.device_wait_expiry();
                                let keep_audio_sink_ms = wait_cfg.keep_audio_sink_ms();
                                if device_wait_ms == 0 {
                                    if expiry == DeviceWaitExpiry::Pause {
                                        tracing::warn!(
                                            target: "audigma::daemon",
                                            event = "device_wait_timeout",
                                            device = %target_device,
                                            "output device absent and device_wait_ms = 0; pausing"
                                        );
                                        control.request_pause(PauseReason::DeviceWaitExpired);
                                        break;
                                    }
                                    return Err(EngineError::DeviceDisconnected(format!(
                                        "target output '{target_device}' is not present at startup"
                                    ))
                                    .into());
                                }

                                tracing::info!(
                                    target: "audigma::daemon",
                                    event = audigma_log::DEVICE_WAIT_TICK,
                                    device = %target_device,
                                    elapsed_s = 0,
                                    sink_active = true,
                                    device_wait_ms,
                                    keep_audio_sink_ms,
                                    "waiting for output device"
                                );
                                control.set_state(DaemonState::WaitingForDevice);
                                control.set_disconnect_info(Some(target_device.clone()), Some(0));

                                let wait_start = Instant::now();
                                let mut sink_dropped = false;
                                let mut wait_tick_backoff = WaitTickBackoff::new();

                                while control.is_active() {
                                    // An applied rebuild needs no device: re-prepare now, so
                                    // the apply is answered and the device returns to it.
                                    if control.rebuild_requested() {
                                        let (s, p) = prepare_current(config, control, current_input_rate, &worker_setup)?;
                                        current_target_spec = p.plan().stream_spec.target;
                                        current_settings = s;
                                        pipeline = p;
                                    }
                                    let elapsed_ms = wait_start.elapsed().as_millis() as u64;
                                    let elapsed_secs = elapsed_ms / 1000;
                                    control.set_disconnect_info(Some(target_device.clone()), Some(elapsed_ms));

                                    // Periodic waiting heartbeat with backoff (1s doubling to 1024s, then 30 min, then hourly)
                                    if wait_tick_backoff.should_log(elapsed_secs) {
                                        tracing::info!(
                                            target: "audigma::daemon",
                                            event = audigma_log::DEVICE_WAIT_TICK,
                                            device = %target_device,
                                            elapsed_s = elapsed_secs,
                                            sink_active = !sink_dropped,
                                            "still waiting for output device"
                                        );
                                    }

                                    // Check device_wait_ms timeout
                                    if device_wait_ms > 0 && elapsed_ms >= device_wait_ms as u64 {
                                        if expiry == DeviceWaitExpiry::Pause {
                                            tracing::warn!(
                                                target: "audigma::daemon",
                                                event = "device_wait_timeout",
                                                device = %target_device,
                                                elapsed_ms,
                                                timeout_ms = device_wait_ms,
                                                "device_wait_ms timeout reached; pausing"
                                            );
                                            control.request_pause(PauseReason::DeviceWaitExpired);
                                            break;
                                        }
                                        tracing::error!(
                                            target: "audigma::daemon",
                                            event = "device_wait_timeout",
                                            device = %target_device,
                                            elapsed_ms,
                                            timeout_ms = device_wait_ms,
                                            "device_wait_ms timeout reached; exiting"
                                        );
                                        return Err(EngineError::DeviceDisconnected(format!(
                                            "timed out waiting for device '{target_device}' after {device_wait_ms} ms"
                                        )).into());
                                    }

                                    // Check keep_audio_sink_ms grace period
                                    if !sink_dropped
                                        && keep_audio_sink_ms >= 0
                                        && elapsed_ms >= keep_audio_sink_ms as u64
                                    {
                                        tracing::warn!(
                                            target: "audigma::daemon",
                                            event = "keep_audio_sink_expired",
                                            device = %target_device,
                                            keep_audio_sink_ms,
                                            "keep_audio_sink_ms expired; unregistering virtual sink from PipeWire graph"
                                        );
                                        input_driver = None; // Drop virtual sink to unregister from PipeWire
                                        sink_dropped = true;
                                    }

                                    // If virtual sink is still registered, bit-bucket drain incoming frames pacingly
                                    if let Some(ref mut input) = input_driver {
                                        for buf in drain_bufs.iter_mut() {
                                buf.fill(0.0);
                            }
                            let mut refs: Vec<&mut [f64]> =
                                drain_bufs.iter_mut().map(|b| b.as_mut_slice()).collect();
                            let _ = input.read_channels(&mut refs);
                                    }

                                    // Wait for inotify event or slice
                                    if presence.wait_present(200, &control.running)
                                    {
                                        tracing::info!(
                                            target: "audigma::daemon",
                                            event = "hotplug_event_detected",
                                            device = %target_device,
                                            "hotplug event detected: output device is present"
                                        );
                                        break;
                                    }
                                }

                                if !control.is_active() {
                                    break;
                                }

                                // Re-register input virtual sink if it was dropped
                                if input_driver.is_none() {
                                    tracing::info!(
                                        target: "audigma::daemon",
                                        event = "input_sink_rebind",
                                        "re-registering virtual sink in PipeWire graph"
                                    );
                                    input_driver = Some(create_input_driver(in_cfg)?);
                                }

                                // Re-acquire D-Bus device reservation if needed
                                #[cfg(feature = "dbus")]
                                if out_cfg.backend == Some(OutputBackend::Alsa)
                                    && out_cfg.reserve_device.unwrap_or(true)
                                {
                                    let card_idx = resolve_card_index(&target_device).unwrap_or(0);
                                    match DeviceReservation::acquire(card_idx, "audigma", 100) {
                                        Ok(res) => {
                                            tracing::info!(
                                                target: "audigma::daemon",
                                                event = audigma_log::DEVICE_LOCK,
                                                acquired = true,
                                                card = card_idx,
                                                name = res.well_known_name(),
                                                "re-acquired D-Bus device reservation"
                                            );
                                            _reservation = Some(res);
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                target: "audigma::daemon",
                                                event = audigma_log::DEVICE_LOCK,
                                                acquired = false,
                                                card = card_idx,
                                                error = %e,
                                                "failed to re-acquire D-Bus reservation"
                                            );
                                        }
                                    }
                                }
                            }

                            // Open output device
                            match create_output_driver(&current_settings, out_cfg, &current_target_spec, presence.pipewire_flag()) {
                                Ok(out) => {
                                    tracing::info!(
                                        target: "audigma::alsa",
                                        event = audigma_log::OUTPUT_DEVICE_OPENED,
                                        device = %target_device,
                                        backend = ?out_cfg.backend,
                                        "opened output device; resuming streaming"
                                    );
                                    current_output = Some(out);
                                    control.set_disconnect_info(None, None);

                                    // Re-bind ALSA hardware mixer if applicable
                                    if out_cfg.backend == Some(OutputBackend::Alsa) {
                                        hw_mixer =
                                            match AlsaHardwareMixer::open(&target_device, custom_mixer_control) {
                                                Ok(mut m) => {
                                                    tracing::info!(
                                                        target: "audigma::alsa",
                                                        event = "hardware_mixer_rebound",
                                                        control = m.element_name(),
                                                        "re-bound ALSA hardware mixer"
                                                    );
                                                    let cur_vol = control.get_volume();
                                                    let is_muted = control.is_muted();
                                                    let _ = m.set_volume_db(cur_vol);
                                                    let _ = m.set_mute(is_muted);
                                                    Some(m)
                                                }
                                                Err(_) => None,
                                            };
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(
                                        target: "audigma::alsa",
                                        event = "output_open_retry",
                                        device = %target_device,
                                        error = %e,
                                        "failed to open output device; retrying in 500ms"
                                    );
                                    std::thread::sleep(Duration::from_millis(500));
                                    continue;
                                }
                            }
                        }

                        // Ensure input driver is active
                        if input_driver.is_none() {
                            input_driver = Some(create_input_driver(in_cfg)?);
                        }

                        let input = input_driver.as_mut().unwrap();
                        let output = current_output.as_mut().unwrap();

                        // An EQ edit applied since `prepare` saw no running site: reconcile it now.
                        if let Err(e) = config.eq_pipeline_starting(
                            &current_settings,
                            pipeline.eq(),
                            pipeline.intermediate_rate(),
                            usize::from(channels),
                        ) {
                            tracing::warn!(target: "audigma::daemon", "EQ not applied to the starting pipeline: {e}");
                        }

                        // Run streaming loop
                        match pipeline.run_streaming_with_session(
                            &mut dsp_session,
                            &mut **input,
                            &mut **output,
                            control.clone(),
                            hw_mixer
                                .as_mut()
                                .map(|m| m as &mut dyn audigma_engine::HardwareVolumeBridge),
                        ) {
                            Ok(StreamExitReason::Stopped) => break,
                            Ok(exit @ (StreamExitReason::RateChanged { .. } | StreamExitReason::Rebuild)) => {
                                let rate_switch = match exit {
                                    StreamExitReason::RateChanged { new_rate, .. } => Some(new_rate),
                                    _ => None,
                                };
                                let new_rate = rate_switch.unwrap_or(current_input_rate);
                                // Takes the current effective settings: a rate switch also
                                // picks up a pending rebuild, a rebuild the same input rate.
                                let (new_settings, new_pipeline) =
                                    prepare_current(config, control, new_rate, &worker_setup)?;
                                let new_target_spec = new_pipeline.plan().stream_spec.target;
                                let need_reopen_output = new_target_spec != current_target_spec;

                                let (output_format, output_rate_hz) = match new_target_spec {
                                    TargetRateSpec::Dsd { bit_rate } => (DaemonOutputFormat::Dsd, bit_rate.get()),
                                    TargetRateSpec::Pcm { rate, .. } => (DaemonOutputFormat::Pcm, rate.get()),
                                };

                                let from_hz = current_input_rate.get();
                                let from_dsd_bit_rate_hz = input.info().dsd_bit_rate.map(|r| r.get());
                                current_input_rate = new_rate;

                                if need_reopen_output {
                                    tracing::info!(
                                        target: "audigma::output",
                                        event = audigma_log::OUTPUT_REOPENED,
                                        device = %target_device,
                                        reason = if rate_switch.is_some() { "rate_switch" } else { "config_apply" },
                                        "re-opening output stream for new target"
                                    );
                                    current_output = None;
                                }

                                pipeline = new_pipeline;
                                current_settings = new_settings;
                                current_target_spec = new_target_spec;

                                if rate_switch.is_some() {
                                    // Bump generation and update active rate on virtual sink
                                    generation += 1;
                                    control.generation.store(generation, Ordering::SeqCst);
                                    control.inc_rate_switch();
                                    input.set_generation(generation);
                                    input.set_active_rate(new_rate);

                                    tracing::info!(
                                        target: "audigma::clock",
                                        event = audigma_log::RATE_SWITCH,
                                        from_hz,
                                        to_hz = new_rate.get(),
                                        from_dsd_bit_rate_hz,
                                        to_dsd_bit_rate_hz = input.info().dsd_bit_rate.map(|r| r.get()),
                                        generation,
                                        reopened_output = need_reopen_output,
                                        target_format = ?output_format,
                                        "dynamic input format switch detected"
                                    );
                                } else {
                                    tracing::info!(
                                        target: "audigma::daemon",
                                        event = audigma_log::PIPELINE_REBUILT,
                                        input_rate_hz = new_rate.get(),
                                        reopened_output = need_reopen_output,
                                        target_format = ?output_format,
                                        "pipeline rebuilt with the applied configuration"
                                    );
                                }

                                // Update telemetry; the active filter follows the new stage-0 rate.
                                control.set_stream_config(
                                    new_rate.get(),
                                    output_format,
                                    output_rate_hz,
                                    &pipeline
                                        .topology()
                                        .filter_description(&pipeline.plan().dsp_config),
                                );

                                continue;
                            }
                            Err(e)
                                if matches!(e, EngineError::DeviceDisconnected(_))
                                    || (matches!(e, EngineError::Io(_))
                                        && presence.pipewire_target_missing()) =>
                            {
                                let reason = match &e {
                                    EngineError::DeviceDisconnected(r) => r.clone(),
                                    other => other.to_string(),
                                };
                                tracing::warn!(
                                    target: "audigma::alsa",
                                    event = audigma_log::OUTPUT_DEVICE_DISCONNECTED,
                                    device = %target_device,
                                    error = %reason,
                                    "output device disconnected"
                                );
                                current_output = None; // Force output driver teardown
                                hw_mixer = None;
                                #[cfg(feature = "dbus")]
                                {
                                    tracing::info!(
                                        target: "audigma::daemon",
                                        event = audigma_log::DEVICE_LOCK,
                                        acquired = false,
                                        "releasing D-Bus reservation for disconnected device"
                                    );
                                    _reservation = None; // Release D-Bus reservation while device is gone
                                }
                                control.set_state(DaemonState::WaitingForDevice);
                                control.set_disconnect_info(Some(target_device.clone()), Some(0));
                            }

                            Err(e) => {
                                tracing::error!(
                                    target: "audigma::live",
                                    event = audigma_log::STREAMING_ERROR,
                                    error = %e,
                                    error_kind = "runtime",
                                    "runtime streaming error"
                                );
                                return Err(e.into());
                            }
                        }
                    }

                Ok(())
            })?;
        if let Ok(startup) = startup_rx.recv() {
            match startup {
                Ok(()) => {
                    tracing::debug!(target: "audigma::daemon", "audigma-loop placement ready")
                }
                Err(e) => {
                    tracing::debug!(target: "audigma::daemon", error = %e, "audigma-loop placement failed")
                }
            }
        }
        match handle.join() {
            Ok(res) => res,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    });

    // Hand the sink to the next session; the supervisor drops it unless that session starts
    // from a restart request (`pause`, `stop` and errors release the sink).
    if let (Some(driver), Some(drainer)) = (input_driver, rt_drainer_handle) {
        *held_input = Some(HeldInput {
            driver,
            drainer,
            settings: sink_settings,
        });
    }
    loop_result
}

const DEVICE_WAIT_TICK_INITIAL_SECS: u64 = 1;
/// Doubling stops here; the schedule then steps to 30 minutes and finally hourly.
const DEVICE_WAIT_TICK_DOUBLING_MAX_SECS: u64 = 1024;
const DEVICE_WAIT_TICK_HALF_HOUR_SECS: u64 = 1800;
const DEVICE_WAIT_TICK_MAX_SECS: u64 = 3600;

/// Backoff for `device_wait_tick` logs: the gap between ticks is 1s, 2s, 4s, ..., 1024s,
/// then 1800s, then 3600s (hourly) for as long as the wait lasts.
struct WaitTickBackoff {
    next_log_secs: u64,
    interval_secs: u64,
}

impl WaitTickBackoff {
    fn new() -> Self {
        Self {
            next_log_secs: DEVICE_WAIT_TICK_INITIAL_SECS,
            interval_secs: DEVICE_WAIT_TICK_INITIAL_SECS,
        }
    }

    fn next_interval(interval_secs: u64) -> u64 {
        if interval_secs < DEVICE_WAIT_TICK_DOUBLING_MAX_SECS {
            (interval_secs * 2).min(DEVICE_WAIT_TICK_DOUBLING_MAX_SECS)
        } else if interval_secs < DEVICE_WAIT_TICK_HALF_HOUR_SECS {
            DEVICE_WAIT_TICK_HALF_HOUR_SECS
        } else {
            DEVICE_WAIT_TICK_MAX_SECS
        }
    }

    /// Returns `true` when `elapsed_secs` has reached the next scheduled tick,
    /// then schedules the following one with the next (longer) gap.
    fn should_log(&mut self, elapsed_secs: u64) -> bool {
        if elapsed_secs < self.next_log_secs {
            return false;
        }
        self.interval_secs = Self::next_interval(self.interval_secs);
        self.next_log_secs = elapsed_secs.saturating_add(self.interval_secs);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(input_quantum: u32, output_buffer_ms: u32, dsd_gain_db: i32) -> Settings {
        Settings::from_toml_str(&format!(
            r#"
schema_version = 1

[input]
backend = "pipewire"
channels = 2
rate_hz = 44100
quantum_frames = {input_quantum}

[input.dsd]
gain_db = {dsd_gain_db}

[output]
backend = "alsa"
device = "hw:CARD=K17,DEV=0"
buffer_ms = {output_buffer_ms}
period_ms = 5

[target]
format = "dsd"
dsd_rate = "dsd256"
"#
        ))
        .expect("valid settings")
    }

    #[test]
    fn sink_survives_output_and_live_changes_only() {
        let held = settings(512, 20, 0);
        assert!(sink_reusable(&held, &settings(512, 30, 0)), "output key");
        assert!(
            sink_reusable(&held, &settings(512, 20, 3)),
            "live input key"
        );
        assert!(
            !sink_reusable(&held, &settings(1024, 20, 0)),
            "session input key"
        );
    }

    #[test]
    fn wait_tick_backoff_doubles_to_1024s_then_half_hour_then_hourly() {
        let mut backoff = WaitTickBackoff::new();
        let mut logged_at = Vec::new();
        for sec in 0..=15_000 {
            if backoff.should_log(sec) {
                logged_at.push(sec);
            }
        }
        // Gaps: 1, 2, 4, ..., 512, 1024, 1800, 3600, 3600
        assert_eq!(
            logged_at,
            vec![
                1, 3, 7, 15, 31, 63, 127, 255, 511, 1023, 2047, 3847, 7447, 11047, 14647
            ]
        );
    }
}
