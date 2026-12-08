//! The configuration of a running daemon and the apply engine behind `audigma config apply`,
//! `audigma config save`, `SIGHUP` and live configurators.
//!
//! The daemon keeps two documents. *Desired* is the last applied configuration, keys that
//! need a restart included; `config save` writes it and configurators load it. *Effective* is
//! what runs: the desired settings with the restart-tier keys kept at their start values, and
//! the runtime fills applied (the instance's sink name). An apply validates exactly as startup
//! does, then uses the least disruptive mechanism its changed keys allow
//! ([`audigma_settings::ApplyTier`]).
//!
//! Applies and saves are serialized by `apply_lock` for their whole duration, including the
//! wait for the supervisor or loop thread; `state` is held only briefly, because the loop
//! thread reads the effective settings while an apply waits for it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use audigma_configurator::draft::Draft;
use audigma_configurator::live::{
    ApplyReport, ConfigDocument, ConfigError, FileComparison, SaveOutcome,
};
use audigma_configurator::writer::{self, CommentLevel, WriteOptions};
use audigma_dsp::rates::PcmRateHz;
use audigma_dsp::{CompiledEq, CrossfeedVariant, EqFilter, EqSlot, PreampMode, VolumeLevel};
use audigma_engine::{
    ConfigStatus, ConvolutionBank, ConvolutionSelection, DaemonControlHandle, DaemonState,
    EqSelection, LivePipeline, PipelineTopology,
};
use audigma_settings::{ApplyTier, Change, EqPreset, Settings, SettingsError};
use serde::{Deserialize, Serialize};

use crate::commands::convolution::config_dir;
use crate::commands::eq::phase_name;
use crate::error::CliError;
use crate::ipc::{Instance, LoudnessReference};
use crate::live_convolution::{self, Prepared, Wanted};

/// How long an apply waits for the supervisor or the loop thread to take a rebuild or session
/// restart (they normally take it within one drain).
const APPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// How often a [`DaemonConfig::wait_document`] looks at its stop condition between wake-ups.
const WAIT_SLICE: Duration = Duration::from_millis(200);

/// What to apply.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApplySource {
    /// Re-read the daemon's own config file.
    File,
    /// A full configuration from an editor that loaded revision `base_revision`.
    Document {
        toml: String,
        base_revision: u64,
        build_id: String,
    },
}

/// Identity of this executable, so a live editor of another build is refused: a hash of the
/// binary, which tells apart builds of the same version. `/proc/self/exe` still reads the
/// running binary after a package upgrade replaced the file on disk.
pub fn build_id() -> &'static str {
    static ID: LazyLock<String> = LazyLock::new(|| {
        use std::hash::{Hash, Hasher};
        let version = env!("CARGO_PKG_VERSION");
        match std::fs::read("/proc/self/exe") {
            Ok(bytes) => {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                bytes.hash(&mut h);
                format!("{version}-{:016x}", h.finish())
            }
            Err(_) => version.to_string(),
        }
    });
    &ID
}

struct State {
    desired: Settings,
    effective: Settings,
    /// The filters prepared for `effective`, `None` while convolution is off. Changes together
    /// with `effective`.
    convolution: Option<Arc<Prepared>>,
    revision: u64,
    /// The config file's text as last read or written by the daemon (`None`: missing).
    file_text: Option<String>,
}

/// The configuration of a running daemon.
pub struct DaemonConfig {
    path: PathBuf,
    instance: Instance,
    control: DaemonControlHandle,
    state: Mutex<State>,
    /// Notified whenever `state.revision` grows, for [`Self::wait_document`].
    changed: Condvar,
    apply_lock: Mutex<()>,
    /// The apply waiting for a rebuild or session restart to be taken.
    waiter: Mutex<Option<mpsc::Sender<Result<(), String>>>>,
    /// The EQ source (see [`EqSource`]) the running or about-to-run pipeline has. Updated only
    /// when a chain is published or a pipeline starts ([`Self::eq_pipeline_starting`]); an apply
    /// with no running site leaves it alone.
    eq_published: Mutex<EqSource>,
}

/// Everything a compiled EQ chain and its `eq_apply` log line depend on besides the running
/// rate: `enabled`, the slot names, the resolved filters of the presets the slots name and the
/// channel positions. Filters are compared resolved ([`EqPreset::to_filters`]), so an omitted `q`
/// and the explicit band Q of a graphical preset are equal, while removing `graphical` from a
/// preset that omits `q` is a change. Editing anything else in `[eq]` (a preset no slot names, a
/// description) leaves it equal, so such an apply publishes and logs nothing.
#[derive(Debug, Clone, PartialEq)]
struct EqSource {
    enabled: bool,
    primary: Option<String>,
    overlay: Option<String>,
    /// The resolved filters of the preset `primary` names; `None` when unnamed or missing.
    primary_filters: Option<Vec<EqFilter>>,
    /// The resolved filters of the preset `overlay` names; `None` when unnamed or missing.
    overlay_filters: Option<Vec<EqFilter>>,
    channel_positions: Vec<String>,
}

impl EqSource {
    fn of(settings: &Settings) -> Self {
        let eq = settings.eq_config();
        let slot = |slot| {
            let name = eq.slot(slot)?;
            let filters = eq.presets.get(name).map(EqPreset::to_filters);
            Some((name.to_string(), filters))
        };
        let (primary, primary_filters) = slot(EqSlot::Primary).unzip();
        let (overlay, overlay_filters) = slot(EqSlot::Overlay).unzip();
        Self {
            enabled: eq.enabled(),
            primary,
            overlay,
            primary_filters: primary_filters.flatten(),
            overlay_filters: overlay_filters.flatten(),
            channel_positions: settings
                .input
                .clone()
                .unwrap_or_default()
                .resolved_channel_positions(),
        }
    }
}

/// The EQ chain a probe pipeline ([`LivePipeline::prepare`] on the settings being applied) already
/// compiled, at the probe's running rate. The apply publishes it instead of compiling the same
/// chain again: a linear-phase compile takes tens to hundreds of milliseconds, and an apply holds
/// the apply lock while it runs.
struct ProbedEq {
    rate: PcmRateHz,
    chain: Option<Arc<CompiledEq>>,
}

impl ProbedEq {
    fn of(probe: &LivePipeline) -> Self {
        Self {
            rate: probe.intermediate_rate(),
            chain: probe.eq_shared(),
        }
    }

    /// The probe's chain (`Some(None)`: the probe had none) when it is the one
    /// [`Settings::compile_eq`] of `settings` would give at the running `rate` for `channels`;
    /// `None` when it is not (another rate, channel count or phase), and the caller compiles.
    /// The probe is prepared from the same settings and positions, so a match on the three
    /// makes the chains identical.
    fn reusable(
        &self,
        settings: &Settings,
        rate: PcmRateHz,
        channels: usize,
    ) -> Option<Option<Arc<CompiledEq>>> {
        if self.rate != rate {
            return None;
        }
        if let Some(chain) = &self.chain
            && (chain.channel_count() != channels || chain.phase() != settings.eq_config().phase())
        {
            return None;
        }
        Some(self.chain.clone())
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Parses and validates a configuration document, logging its warnings.
fn parse(text: &str) -> Result<Settings, SettingsError> {
    let settings = Settings::from_toml_str(text)?;
    log_warnings(&settings);
    Ok(settings)
}

fn log_warnings(settings: &Settings) {
    for warning in settings.warnings() {
        tracing::warn!(event = "config_warning", "{warning}");
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, std::io::Error> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn keys(changes: &[Change]) -> Vec<String> {
    changes.iter().map(|c| c.key.clone()).collect()
}

/// Reads and validates a daemon's config file (`run` start): its text and settings.
pub fn read_file(path: &Path) -> Result<(String, Settings), CliError> {
    let Some(text) = read_optional(path)? else {
        return Err(CliError::ConfigNotFound {
            path: path.to_path_buf(),
        });
    };
    let settings = parse(&text)?;
    Ok((text, settings))
}

impl DaemonConfig {
    /// The configuration of a daemon started from `path`, whose text was `text` and parsed to
    /// `desired` ([`read_file`]).
    pub fn new(
        path: PathBuf,
        instance: Instance,
        control: DaemonControlHandle,
        text: String,
        desired: Settings,
    ) -> Result<Arc<Self>, CliError> {
        let effective = runnable(&desired, &instance);
        // The IR files are read and the filters compiled before anything streams: a preset that
        // does not load is as fatal as an invalid config.
        let convolution = live_convolution::startup(&effective, &path).map_err(CliError::Config)?;
        let eq_published = Mutex::new(EqSource::of(&effective));
        let config = Arc::new(Self {
            path,
            instance,
            control,
            state: Mutex::new(State {
                desired,
                effective,
                convolution,
                revision: 1,
                file_text: Some(text),
            }),
            changed: Condvar::new(),
            apply_lock: Mutex::new(()),
            waiter: Mutex::new(None),
            eq_published,
        });
        config.publish_status();
        Ok(config)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The settings that run.
    pub fn effective(&self) -> Settings {
        lock(&self.state).effective.clone()
    }

    /// The settings that run (a copy) with the convolution bank prepared for them, read under one
    /// lock so a pipeline never pairs the settings of one apply with the bank of another.
    pub fn effective_with_convolution(&self) -> (Settings, Option<Arc<ConvolutionBank>>) {
        let state = lock(&self.state);
        (
            state.effective.clone(),
            state.convolution.as_ref().map(|c| Arc::clone(&c.bank)),
        )
    }

    /// Publishes the live-tier values of `settings` to the running pipeline: the configured
    /// gains (the streaming loop slews to them), the loudness compensation, the crossfeed, the
    /// log level and the EQ.
    ///
    /// The EQ is compiled here, off the real-time thread, for the running rate, only when its source
    /// (the `[eq]` section and the channel positions) differs from the last published one, so a
    /// gain-only apply never fades. With no pipeline running nothing is published or recorded: the
    /// next pipeline is reconciled by [`Self::eq_pipeline_starting`].
    pub fn publish_live(&self, settings: &Settings) -> Result<(), String> {
        self.publish_live_probed(settings, None)
    }

    /// [`Self::publish_live`] that reuses the EQ `probe` compiled, see [`ProbedEq`].
    fn publish_live_probed(
        &self,
        settings: &Settings,
        probe: Option<&ProbedEq>,
    ) -> Result<(), String> {
        let rate = self.current_input_rate();
        let plan = settings
            .explain_for_input_rate(rate)
            .map_err(|e| e.to_string())?;
        self.control.set_live_gains(
            plan.dsp_config.preamp_db,
            plan.dsp_config.profile_headroom_db,
            settings.input.as_ref().map_or(0.0, |i| i.dsd_gain_db()),
        );
        self.control
            .set_loudness(crate::commands::loudness::engine_settings(settings));
        self.control
            .set_crossfeed(settings.crossfeed())
            .map_err(|e| format!("crossfeed: {e}"))?;
        let level = settings.logging.as_ref().and_then(|l| l.level.as_deref());
        audigma_log::apply_settings_level(level).map_err(|e| e.to_string())?;
        self.publish_eq(settings, probe)
    }

    /// Publishes the EQ of `settings` if it differs from what the running pipeline has. Holds the
    /// `eq_published` lock across the site check and the publish, so it serialises with
    /// [`Self::eq_pipeline_starting`]. With no running site nothing is recorded: the pipeline that
    /// starts next learns the effective settings from `eq_pipeline_starting`.
    fn publish_eq(&self, settings: &Settings, probe: Option<&ProbedEq>) -> Result<(), String> {
        let mut published = lock(&self.eq_published);
        let Some((rate, channels)) = self.control.eq_running_site() else {
            return Ok(());
        };
        let source = EqSource::of(settings);
        if *published == source {
            return Ok(());
        }
        self.compile_and_publish(settings, &source, rate, channels, probe)?;
        *published = source;
        Ok(())
    }

    fn compile_and_publish(
        &self,
        settings: &Settings,
        source: &EqSource,
        rate: PcmRateHz,
        channels: usize,
        probe: Option<&ProbedEq>,
    ) -> Result<(), String> {
        let chain = match probe.and_then(|p| p.reusable(settings, rate, channels)) {
            Some(chain) => chain,
            None => settings
                .compile_eq(&source.channel_positions, rate, PreampMode::Auto)
                .map_err(|e| e.to_string())?
                .map(Arc::new),
        };
        if let Some(chain) = &chain
            && chain.channel_count() != channels
        {
            return Err(format!(
                "input.channel_positions names {} channels, the stream has {channels}",
                chain.channel_count()
            ));
        }
        log_eq_apply(settings, chain.as_deref(), rate);
        self.control.publish_eq(chain);
        Ok(())
    }

    /// Call right before a streaming run starts on a pipeline prepared from `prepared_from` with
    /// the EQ chain `prepared` ([`LivePipeline::eq`]), whose EQ site is `rate` and `channels`.
    /// Closes the window between `LivePipeline::prepare` and the loop going live: an apply in that
    /// window saw no running site and published nothing, so if the effective settings' EQ differs
    /// from `prepared_from`'s it is compiled and published here (the loop takes it on its first
    /// tile and fades in). Otherwise it logs `eq_apply` for the prepared chain, if there is one.
    ///
    /// The running site is set first, then `eq_published` is locked, the same lock `publish_live`
    /// holds while it reads the site, so an apply lands on one side of this call. An apply that
    /// both sees the site and is seen by the comparison here publishes twice; the two chains are
    /// identical and the cost is an inaudible fade between them.
    pub fn eq_pipeline_starting(
        &self,
        prepared_from: &Settings,
        prepared: Option<&CompiledEq>,
        rate: PcmRateHz,
        channels: usize,
    ) -> Result<(), String> {
        self.control.set_eq_running_site(Some((rate, channels)));
        let mut published = lock(&self.eq_published);
        let effective = self.effective();
        let source = EqSource::of(&effective);
        let prepared_source = EqSource::of(prepared_from);
        if source != prepared_source {
            self.compile_and_publish(&effective, &source, rate, channels, None)?;
            *published = source;
        } else {
            if let Some(chain) = prepared {
                log_eq_apply(prepared_from, Some(chain), rate);
            }
            *published = source;
        }
        Ok(())
    }

    /// The desired settings for an editor.
    pub fn document(&self) -> Result<ConfigDocument, ConfigError> {
        let state = lock(&self.state);
        Ok(ConfigDocument {
            desired_toml: toml::to_string(&state.desired)
                .map_err(|e| ConfigError::Failed(e.to_string()))?,
            revision: state.revision,
            config_path: self.path.clone(),
            file: file_comparison(&state),
            pending_restart: self.pending_restart(&state),
            build_id: build_id().to_string(),
        })
    }

    /// The desired settings once their revision differs from `since`, or `None` after `timeout`
    /// with no change. Returns at once when the revision already differs. `stop` is polled
    /// every [`WAIT_SLICE`], so a daemon that stops never waits for a client's timeout: the
    /// answer is `None` and the client's next request finds the socket closed.
    pub fn wait_document(
        &self,
        since: u64,
        timeout: Duration,
        stop: impl Fn() -> bool,
    ) -> Result<Option<ConfigDocument>, ConfigError> {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.state);
        while state.revision == since {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || stop() {
                return Ok(None);
            }
            state = self
                .changed
                .wait_timeout(state, left.min(WAIT_SLICE))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(state);
        self.document().map(Some)
    }

    /// Applies the desired configuration with `eq.<slot>` set to `preset` (`None` writes `"off"`),
    /// exactly as an apply of that document would: validated, revision bumped when it changes
    /// something, the config file untouched (`audigma set eq`, the tray).
    pub fn set_eq(&self, slot: EqSlot, preset: Option<String>) -> Result<ApplyReport, ConfigError> {
        let _serial = lock(&self.apply_lock);
        let result = self.set_eq_locked(slot, preset);
        if let Err(e) = &result {
            log_apply_failed(e);
        }
        result
    }

    fn set_eq_locked(
        &self,
        slot: EqSlot,
        preset: Option<String>,
    ) -> Result<ApplyReport, ConfigError> {
        self.apply_edited(|new| new.set_eq_slot(slot, preset))
    }

    /// Applies the desired configuration with `loudness.enabled` set, like [`Self::set_eq`]
    /// (`audigma set loudness`, the tray).
    pub fn set_loudness(&self, enabled: bool) -> Result<ApplyReport, ConfigError> {
        let _serial = lock(&self.apply_lock);
        let result = self.apply_edited(|new| new.set_loudness_enabled(enabled));
        if let Err(e) = &result {
            log_apply_failed(e);
        }
        result
    }

    /// Applies the desired configuration with `[crossfeed]` switched on or off, and its variant
    /// set when given, like [`Self::set_eq`] (`audigma set crossfeed`, the tray). The cutoff and
    /// feed overrides stay. Validation refuses it for a non-stereo input.
    pub fn set_crossfeed(
        &self,
        enabled: bool,
        variant: Option<CrossfeedVariant>,
    ) -> Result<ApplyReport, ConfigError> {
        let _serial = lock(&self.apply_lock);
        let result = self.apply_edited(|new| new.set_crossfeed(enabled, variant));
        if let Err(e) = &result {
            log_apply_failed(e);
        }
        result
    }

    /// Applies the desired configuration with `[convolution] preset` set (`None` writes `"off"`),
    /// like [`Self::set_eq`] (`audigma set convolution`, the tray). Loads the preset's files and
    /// compiles its filters first: a preset that does not load is refused.
    pub fn set_convolution(&self, preset: Option<String>) -> Result<ApplyReport, ConfigError> {
        let _serial = lock(&self.apply_lock);
        let result = self.apply_edited(|new| new.set_convolution(preset));
        if let Err(e) = &result {
            log_apply_failed(e);
        }
        result
    }

    /// Applies the desired configuration with `loudness.reference_volume` set, like
    /// [`Self::set_eq`]. [`LoudnessReference::Current`] is resolved here, under the apply lock,
    /// to the live volume in the unit it is held in (a percent stays a percent). A volume the
    /// reference cannot hold is refused by validation, not clamped.
    pub fn set_loudness_reference(
        &self,
        reference: LoudnessReference,
    ) -> Result<ApplyReport, ConfigError> {
        let _serial = lock(&self.apply_lock);
        let level = match reference {
            LoudnessReference::Db(db) => VolumeLevel::Db(db),
            LoudnessReference::Percent(p) => VolumeLevel::Percent(p),
            LoudnessReference::Current => self
                .control
                .get_volume_percent()
                .map(VolumeLevel::Percent)
                .unwrap_or_else(|| VolumeLevel::Db(self.control.get_volume())),
        };
        let result = self
            .apply_edited(|new| new.set_loudness_reference(level))
            .map_err(|e| match (reference, e) {
                (
                    LoudnessReference::Current,
                    ConfigError::Invalid {
                        path: path @ Some(_),
                        message,
                    },
                ) if path.as_deref() == Some("loudness.reference_volume") => ConfigError::Invalid {
                    path,
                    message: format!(
                        "the current volume ({}) cannot be the reference: {message}",
                        crate::commands::loudness::reference_given(level)
                    ),
                },
                (_, e) => e,
            });
        if let Err(e) = &result {
            log_apply_failed(e);
        }
        result
    }

    /// Applies a copy of the desired settings after `edit`: validated, revision bumped when it
    /// changes something, the file untouched. The caller holds `apply_lock`.
    fn apply_edited(&self, edit: impl FnOnce(&mut Settings)) -> Result<ApplyReport, ConfigError> {
        let mut new = lock(&self.state).desired.clone();
        edit(&mut new);
        new.validate()?;
        log_warnings(&new);
        self.apply_locked(new, None, false)
    }

    /// Validates `source` and applies it with the least disruptive mechanism its changes allow.
    /// A failed apply is logged (dry runs are an editor's preview and are not).
    pub fn apply(&self, source: ApplySource, dry_run: bool) -> Result<ApplyReport, ConfigError> {
        let result = self.apply_serialized(source, dry_run);
        if let Err(e) = &result
            && !dry_run
        {
            log_apply_failed(e);
        }
        result
    }

    fn apply_serialized(
        &self,
        source: ApplySource,
        dry_run: bool,
    ) -> Result<ApplyReport, ConfigError> {
        let _serial = lock(&self.apply_lock);
        let (new, file_text) = match source {
            ApplySource::File => {
                let text = read_optional(&self.path)
                    .map_err(|e| ConfigError::Failed(format!("{}: {e}", self.path.display())))?
                    .ok_or_else(|| {
                        ConfigError::Failed(format!(
                            "configuration file not found: {}",
                            self.path.display()
                        ))
                    })?;
                (parse(&text)?, Some(text))
            }
            ApplySource::Document {
                toml,
                base_revision,
                build_id: client_build,
            } => {
                if client_build != build_id() {
                    return Err(ConfigError::BuildMismatch);
                }
                self.check_revision(base_revision)?;
                (parse(&toml)?, None)
            }
        };
        self.apply_locked(new, file_text, dry_run)
    }

    /// The part of an apply after the source became settings. The caller holds `apply_lock`.
    fn apply_locked(
        &self,
        new: Settings,
        file_text: Option<String>,
        dry_run: bool,
    ) -> Result<ApplyReport, ConfigError> {
        let (old_desired, old_effective, revision) = {
            let state = lock(&self.state);
            (
                state.desired.clone(),
                state.effective.clone(),
                state.revision,
            )
        };
        let new_runnable = runnable(&new, &self.instance);
        let new_effective = new_runnable.effective_from(&old_effective)?;
        // Files are read and filters compiled here, on the apply thread, before anything changes.
        let current_convolution = lock(&self.state).convolution.clone();
        let convolution = live_convolution::resolve(
            current_convolution.as_ref(),
            Wanted::of(
                &new_effective,
                &config_dir(&self.path),
                &self.running_intermediate_rates(&old_effective, &new_effective),
            ),
            // A file apply re-reads the IR files: an overwritten file is a changed filter.
            file_text.is_some(),
            !dry_run,
        )
        .map_err(|message| ConfigError::Invalid {
            path: None,
            message,
        })?;
        let new_bank = convolution.next.as_ref().map(|c| Arc::clone(&c.bank));
        // Same planning as a session start or rate switch, at the current input rate, before
        // anything changes: a failure leaves the running audio untouched.
        let invalid = |e: audigma_engine::traits::EngineError| ConfigError::Invalid {
            path: None,
            message: e.to_string(),
        };
        let probe = LivePipeline::prepare(new_effective.clone(), self.current_input_rate())
            .map_err(invalid)?;
        let probed = ProbedEq::of(&probe);
        // A dry run holds no new bank to check against.
        if !dry_run {
            probe.with_convolution(new_bank).map_err(invalid)?;
        }

        let changes = runnable(&old_desired, &self.instance).diff(&new_runnable);
        let mut applied = old_effective
            .diff(&new_effective)
            .iter()
            .map(|c| c.tier)
            .filter(|t| *t != ApplyTier::None)
            .max();
        // Facts no key shows (an IR overwritten in place, a changed rate set) rebuild only when
        // the changed keys do not already.
        let mut rebuild_reasons = Vec::new();
        if applied.is_none_or(|t| t < ApplyTier::Rebuild) && !convolution.reasons.is_empty() {
            applied = Some(ApplyTier::Rebuild);
            rebuild_reasons = convolution.reasons.clone();
        }
        let pending_restart = keys(&new_effective.diff(&new_runnable));
        let deferred =
            self.control.state() == DaemonState::Paused || self.control.pause_requested();
        let mut report = ApplyReport {
            dry_run,
            changes,
            applied,
            deferred: deferred && applied.is_some(),
            pending_restart,
            revision,
            rebuild_reasons,
        };
        if dry_run {
            return Ok(report);
        }

        {
            let mut state = lock(&self.state);
            if state.desired != new {
                state.revision += 1;
            }
            state.desired = new;
            state.effective = new_effective.clone();
            state.convolution = convolution.next.clone();
            if let Some(text) = file_text {
                state.file_text = Some(text);
            }
            report.revision = state.revision;
        }
        self.changed.notify_all();
        self.publish_status();
        if let Some(event) = &convolution.event {
            live_convolution::log(event);
        }
        tracing::info!(
            target: "audigma::daemon",
            event = audigma_log::CONFIG_APPLY,
            applied = ?report.applied,
            deferred = report.deferred,
            changes = %keys(&report.changes).join(", "),
            rebuild_reasons = %report
                .rebuild_reasons
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            pending_restart = %report.pending_restart.join(", "),
            revision = report.revision,
            "configuration applied"
        );
        if !report.pending_restart.is_empty() {
            tracing::warn!(
                target: "audigma::daemon",
                event = audigma_log::CONFIG_PENDING_RESTART,
                keys = %report.pending_restart.join(", "),
                "changed keys take effect only after a restart"
            );
        }

        let Some(tier) = report.applied else {
            return Ok(report);
        };
        self.publish_live_probed(&new_effective, Some(&probed))
            .map_err(ConfigError::Failed)?;
        if report.deferred {
            return Ok(report);
        }
        let taken = match tier {
            ApplyTier::Rebuild => self.request_and_wait(|| self.control.request_rebuild()),
            ApplyTier::Session => self.request_and_wait(|| self.control.request_session_restart()),
            _ => Ok(()),
        };
        taken.map_err(|e| ConfigError::Failed(format!("applied, but not taken: {e}")))?;
        Ok(report)
    }

    /// Whether the config file on disk differs from the text the daemon last read or wrote,
    /// i.e. whether a `save` would be refused with `FileChanged`. An unreadable file counts as
    /// unchanged: the save reports that error itself.
    pub fn file_changed_on_disk(&self) -> bool {
        match read_optional(&self.path) {
            Ok(on_disk) => on_disk != lock(&self.state).file_text,
            Err(_) => false,
        }
    }

    /// Writes the desired settings to the config file, updating it in place.
    pub fn save(
        &self,
        base_revision: Option<u64>,
        client_build: Option<&str>,
        force: bool,
    ) -> Result<SaveOutcome, ConfigError> {
        let _serial = lock(&self.apply_lock);
        if client_build.is_some_and(|b| b != build_id()) {
            return Err(ConfigError::BuildMismatch);
        }
        if let Some(base) = base_revision {
            self.check_revision(base)?;
        }
        let failed = |e: &dyn std::fmt::Display| ConfigError::Failed(e.to_string());
        let on_disk = read_optional(&self.path).map_err(|e| failed(&e))?;
        let (desired, revision) = {
            let state = lock(&self.state);
            if !force && on_disk != state.file_text {
                return Err(ConfigError::FileChanged {
                    path: self.path.clone(),
                });
            }
            (state.desired.clone(), state.revision)
        };
        // A file that already resolves to the desired settings is left alone, even when its
        // text differs (comments, `0` for `0.0`, a default written out).
        let holds_desired = on_disk
            .as_deref()
            .and_then(|t| Settings::from_toml_str(t).ok())
            .is_some_and(|file| file.diff(&desired).is_empty());
        if holds_desired {
            lock(&self.state).file_text = on_disk;
            self.publish_status();
            return Ok(SaveOutcome {
                path: self.path.clone(),
                unchanged: true,
                backup: None,
                revision,
            });
        }

        let draft = draft_for(&desired, on_disk.as_deref()).map_err(|e| failed(&e))?;
        let opts = WriteOptions {
            only_changed: true,
            comment_level: on_disk
                .as_deref()
                .and_then(writer::detect_comment_level)
                .unwrap_or(CommentLevel::Brief),
        };
        let report = writer::save(&draft, &self.path, &opts).map_err(|e| failed(&e))?;
        let written = read_optional(&self.path).map_err(|e| failed(&e))?;
        lock(&self.state).file_text = written;
        self.publish_status();
        tracing::info!(
            target: "audigma::daemon",
            event = audigma_log::CONFIG_SAVE,
            path = %report.path.display(),
            unchanged = report.unchanged,
            backup = ?report.backup,
            revision,
            "configuration saved"
        );
        Ok(SaveOutcome {
            path: report.path,
            unchanged: report.unchanged,
            backup: report.backup,
            revision,
        })
    }

    /// Completes the waiting apply, if any: called by the supervisor once it starts a session
    /// and by the loop thread once it re-prepared the pipeline.
    pub fn finish_pending(&self, result: Result<(), String>) {
        if let Some(tx) = lock(&self.waiter).take() {
            let _ = tx.send(result);
        }
    }

    fn request_and_wait(&self, request: impl FnOnce()) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        *lock(&self.waiter) = Some(tx);
        request();
        match rx.recv_timeout(APPLY_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.waiter).take();
                Err("timed out waiting for the pipeline to take the new configuration".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("daemon is stopping".into()),
        }
    }

    fn check_revision(&self, base: u64) -> Result<(), ConfigError> {
        let state = lock(&self.state);
        if base == state.revision {
            return Ok(());
        }
        Err(ConfigError::Conflict {
            revision: state.revision,
            desired_toml: toml::to_string(&state.desired)
                .map_err(|e| ConfigError::Failed(e.to_string()))?,
        })
    }

    fn current_input_rate(&self) -> PcmRateHz {
        PcmRateHz::new(self.control.get_telemetry().input_rate_hz).unwrap_or(PcmRateHz::PCM_48000)
    }

    /// The cascade input rates of the pipeline running now (under `old`) and of the one the same
    /// input rate would get under `new`. A narrowed `allowed_rates` or a changed target must not
    /// strand a stream that keeps its rate until the next rate change, so the convolution bank
    /// also holds these. Rates that do not resolve are left out.
    fn running_intermediate_rates(&self, old: &Settings, new: &Settings) -> Vec<u32> {
        let rate = self.current_input_rate();
        [old, new]
            .into_iter()
            .filter_map(|settings| {
                let plan = settings.explain_for_input_rate(rate).ok()?;
                let topology = PipelineTopology::resolve(rate, plan.stream_spec.target).ok()?;
                Some(topology.intermediate_rate.get())
            })
            .collect()
    }

    fn pending_restart(&self, state: &State) -> Vec<String> {
        keys(
            &state
                .effective
                .diff(&runnable(&state.desired, &self.instance)),
        )
    }

    fn publish_status(&self) {
        let state = lock(&self.state);
        self.control.set_config_status(ConfigStatus {
            revision: state.revision,
            state: file_comparison(&state).state(),
            pending_restart: self.pending_restart(&state),
            eq: eq_selection(&state.effective),
            convolution: convolution_selection(&state.effective, state.convolution.as_deref()),
        });
    }
}

/// The convolution selection of `settings` as `status` reports it, with the source rate of the
/// loaded files.
fn convolution_selection(settings: &Settings, prepared: Option<&Prepared>) -> ConvolutionSelection {
    let config = settings.convolution_config();
    let name = config.selected_name();
    ConvolutionSelection {
        enabled: config.enabled(),
        preset: name.map(str::to_string),
        description: name
            .and_then(|n| config.presets.get(n))
            .and_then(|p| p.description.clone()),
        source_rate_hz: prepared.map(|p| p.source_rate_hz),
    }
}

/// The EQ selection of `settings` as `status` reports it.
fn eq_selection(settings: &Settings) -> EqSelection {
    let eq = settings.eq_config();
    let primary = eq.slot(EqSlot::Primary);
    let overlay = eq.slot(EqSlot::Overlay);
    EqSelection {
        enabled: eq.enabled(),
        primary: primary.map(str::to_string),
        overlay: overlay.map(str::to_string),
        overlay_active: overlay.is_some() && overlay != primary,
    }
}

/// Logs the `eq_apply` event: the selection of `settings` and the `chain` now published
/// (`None`: bypassed) at the running `rate`.
fn log_eq_apply(settings: &Settings, chain: Option<&CompiledEq>, rate: PcmRateHz) {
    let eq = eq_selection(settings);
    tracing::info!(
        target: "audigma::daemon",
        event = audigma_log::EQ_APPLY,
        enabled = eq.enabled,
        primary = eq.primary.as_deref().unwrap_or("off"),
        overlay = eq.overlay.as_deref().unwrap_or("off"),
        overlay_active = eq.overlay_active,
        phase = phase_name(settings.eq_config().phase()),
        chain = chain.is_some(),
        preamp_db = chain.map_or(0.0, CompiledEq::preamp_db),
        peak_gain_db = chain.map_or(0.0, CompiledEq::peak_gain_db),
        running_rate_hz = rate.get(),
        "{}",
        if chain.is_some() { "EQ applied" } else { "EQ bypassed" }
    );
}

fn log_apply_failed(error: &ConfigError) {
    tracing::warn!(
        target: "audigma::daemon",
        event = audigma_log::CONFIG_APPLY_FAILED,
        error = %error,
        "configuration apply failed"
    );
}

/// The config file as the daemon last read or wrote it, against the desired settings. The same
/// text `save` guards with, so the list and the `FileChanged` refusal agree.
fn file_comparison(state: &State) -> FileComparison {
    match state.file_text.as_deref() {
        None => FileComparison::Missing,
        Some(text) => match Settings::from_toml_str(text) {
            Ok(file) => FileComparison::Differs {
                unsaved: file.diff(&state.desired),
            },
            Err(e) => FileComparison::Unusable {
                reason: e.to_string(),
            },
        },
    }
}

/// `settings` with the runtime fills a daemon applies: an explicit input node name wins;
/// otherwise one derived from the instance, so concurrent instances never create identically
/// named virtual sinks. `[input]` is optional (every key defaults).
pub fn runnable(settings: &Settings, instance: &Instance) -> Settings {
    let mut settings = settings.clone();
    let input = settings.input.get_or_insert_with(Default::default);
    if input
        .node_name
        .as_deref()
        .is_none_or(|n| n.trim().is_empty())
    {
        input.node_name = Some(format!("audigma_sink_{}", instance.name()));
    }
    settings
}

/// A writer draft holding `desired`, with every key touched whose value differs from the file
/// (all keys when there is no readable file), so the writer changes exactly those and keeps
/// every other line as written. A table-valued key (`eq.presets`) is compared and touched per
/// entry, so a save leaves the presets that did not change as written.
fn draft_for(desired: &Settings, on_disk: Option<&str>) -> Result<Draft, toml::ser::Error> {
    let mut draft = Draft::new(desired.clone());
    let want = toml::Table::try_from(desired)?;
    let have = on_disk.and_then(|t| toml::from_str::<toml::Table>(t).ok());
    for (key, _) in Settings::apply_tiers() {
        let want_value = lookup(&want, key);
        let Some(have) = &have else {
            if want_value.is_some() {
                draft.touch(key);
            }
            continue;
        };
        let have_value = lookup(have, key);
        match (
            have_value.and_then(toml::Value::as_table),
            want_value.and_then(toml::Value::as_table),
        ) {
            (Some(have_entries), Some(want_entries)) => {
                let names: std::collections::BTreeSet<&String> =
                    have_entries.keys().chain(want_entries.keys()).collect();
                for name in names {
                    if !same_value(have_entries.get(name), want_entries.get(name)) {
                        draft.touch(&format!("{key}.{name}"));
                    }
                }
            }
            _ => {
                if !same_value(have_value, want_value) {
                    draft.touch(key);
                }
            }
        }
    }
    Ok(draft)
}

/// Value equality where an integer equals the same float, at any depth: a file's
/// `preamp_db = 0` is the settings' `0.0`, and so is a preset filter's `freq_hz = 400`.
fn same_value(a: Option<&toml::Value>, b: Option<&toml::Value>) -> bool {
    use toml::Value::{Array, Float, Integer, Table};
    match (a, b) {
        (Some(Integer(i)), Some(Float(f))) | (Some(Float(f)), Some(Integer(i))) => *i as f64 == *f,
        (Some(Table(x)), Some(Table(y))) => {
            x.len() == y.len() && x.iter().all(|(k, v)| same_value(Some(v), y.get(k)))
        }
        (Some(Array(x)), Some(Array(y))) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same_value(Some(v), Some(w)))
        }
        (a, b) => a == b,
    }
}

fn lookup<'a>(table: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    let (parents, leaf) = path.rsplit_once('.')?;
    let mut cur = table;
    for part in parents.split('.') {
        cur = cur.get(part)?.as_table()?;
    }
    cur.get(leaf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use audigma_engine::ConfigState;

    const FILE: &str = "schema_version = 1\n\n[output]\nbackend = \"alsa\"\ndevice = \"hw:0\"\n\n\
                        [target]\nformat = \"pcm\"\npcm_rate_hz = 192000\n";

    fn state(file_text: Option<&str>, desired: &str) -> State {
        let desired = Settings::from_toml_str(desired).unwrap();
        State {
            effective: desired.clone(),
            desired,
            convolution: None,
            revision: 1,
            file_text: file_text.map(str::to_string),
        }
    }

    #[test]
    fn a_file_is_compared_as_the_daemon_last_read_it() {
        let running = format!("{FILE}\n[gain]\npreamp_db = -3.0\n");
        match file_comparison(&state(Some(FILE), &running)) {
            FileComparison::Differs { unsaved } => {
                assert_eq!(keys(&unsaved), ["gain.preamp_db"]);
                assert_eq!(unsaved[0].new, Some(toml::Value::Float(-3.0)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            file_comparison(&state(Some(FILE), FILE)).state(),
            ConfigState::Saved
        );
    }

    #[test]
    fn a_missing_or_invalid_file_is_unsaved_without_keys() {
        let missing = file_comparison(&state(None, FILE));
        assert_eq!(missing, FileComparison::Missing);
        let invalid = file_comparison(&state(Some("schema_version = ["), FILE));
        assert!(
            matches!(invalid, FileComparison::Unusable { .. }),
            "{invalid:?}"
        );
        for c in [missing, invalid] {
            assert_eq!(c.state(), ConfigState::Unsaved);
            assert!(c.unsaved().is_empty() && c.issue().is_some());
        }
    }

    #[test]
    fn an_edit_between_prepare_and_run_is_published_when_the_pipeline_starts() {
        use audigma_engine::DaemonOutputFormat;
        let dir = std::env::temp_dir().join(format!("audigma-eqstart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let eq = "\n[eq]\nprimary = \"a\"\n\n[eq.presets.a]\nfilters = \
                  [{ type = \"peaking\", freq_hz = 1000.0, gain_db = 3.0 }]\n";
        let e1 = Settings::from_toml_str(FILE).unwrap();
        let e2 = Settings::from_toml_str(&format!("{FILE}{eq}")).unwrap();
        let control =
            DaemonControlHandle::new(44_100, DaemonOutputFormat::Pcm, 192_000, "linear", 0.0);
        let config = DaemonConfig::new(
            dir.join("config.toml"),
            Instance::with_base_dir("default", dir.clone()).unwrap(),
            control.clone(),
            FILE.to_string(),
            e1.clone(),
        )
        .unwrap();
        // The pipeline was prepared from E1; an apply then makes E2 effective with no site set.
        lock(&config.state).effective = runnable(&e2, &config.instance);
        let g0 = control.eq_generation();
        config.publish_live(&e2).unwrap();
        assert_eq!(
            control.eq_generation(),
            g0,
            "no running site: nothing published"
        );

        let rate = PcmRateHz::PCM_44100;
        config.eq_pipeline_starting(&e1, None, rate, 2).unwrap();
        assert_eq!(
            control.eq_generation(),
            g0 + 1,
            "the lost edit is published"
        );
        assert_eq!(control.eq_running_site(), Some((rate, 2)));
        // The same source is not published again.
        config.publish_live(&e2).unwrap();
        assert_eq!(control.eq_generation(), g0 + 1);

        // Prepared from what is effective: nothing to reconcile.
        let chain = e2
            .compile_eq(&["FL", "FR"], rate, PreampMode::Auto)
            .unwrap()
            .unwrap();
        config
            .eq_pipeline_starting(&e2, Some(&chain), rate, 2)
            .unwrap();
        assert_eq!(control.eq_generation(), g0 + 1);
    }

    #[test]
    fn the_probes_chain_is_reused_only_for_its_rate_channels_and_phase() {
        let eq = "\n[eq]\nprimary = \"a\"\n\n[eq.presets.a]\nfilters = \
                  [{ type = \"peaking\", freq_hz = 1000.0, gain_db = 3.0 }]\n";
        let minimum = Settings::from_toml_str(&format!("{FILE}{eq}")).unwrap();
        let linear = Settings::from_toml_str(&format!(
            "{FILE}{}",
            eq.replace("[eq]\n", "[eq]\nphase = \"linear\"\n")
        ))
        .unwrap();
        let rate = PcmRateHz::PCM_44100;
        let compiled = minimum
            .compile_eq(&["FL", "FR"], rate, PreampMode::Auto)
            .unwrap()
            .map(Arc::new);
        let id = compiled.as_ref().unwrap().id();
        let probe = ProbedEq {
            rate,
            chain: compiled,
        };
        let reused = probe.reusable(&minimum, rate, 2).unwrap().unwrap();
        assert_eq!(reused.id(), id, "the probe's chain, not a new compile");
        assert!(probe.reusable(&minimum, PcmRateHz::PCM_48000, 2).is_none());
        assert!(probe.reusable(&minimum, rate, 3).is_none());
        assert!(probe.reusable(&linear, rate, 2).is_none());
        let none = ProbedEq { rate, chain: None };
        assert!(matches!(none.reusable(&minimum, rate, 2), Some(None)));
    }

    #[test]
    fn the_eq_is_published_only_when_what_the_chain_depends_on_changes() {
        use audigma_engine::DaemonOutputFormat;
        let dir = std::env::temp_dir().join(format!("audigma-eqpub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let eq = |enabled: bool, primary: &str, desc: &str, gain: f64, other: f64| {
            format!(
                "{FILE}\n[eq]\nenabled = {enabled}\nprimary = \"{primary}\"\n\n\
                 [eq.presets.a]\ndescription = \"{desc}\"\nfilters = [{{ type = \"peaking\", \
                 freq_hz = 1000.0, gain_db = {gain} }}]\n\n[eq.presets.b]\nfilters = \
                 [{{ type = \"peaking\", freq_hz = 500.0, gain_db = {other} }}]\n"
            )
        };
        let parse = |text: String| Settings::from_toml_str(&text).unwrap();
        let base = parse(eq(true, "a", "x", 3.0, 1.0));
        let control =
            DaemonControlHandle::new(44_100, DaemonOutputFormat::Pcm, 192_000, "linear", 0.0);
        let config = DaemonConfig::new(
            dir.join("config.toml"),
            Instance::with_base_dir("default", dir.clone()).unwrap(),
            control.clone(),
            FILE.to_string(),
            base.clone(),
        )
        .unwrap();
        control.set_eq_running_site(Some((PcmRateHz::PCM_44100, 2)));
        let g0 = control.eq_generation();

        config.publish_eq(&base, None).unwrap();
        assert_eq!(control.eq_generation(), g0, "unchanged");
        config
            .publish_eq(&parse(eq(true, "a", "x", 3.0, 9.0)), None)
            .unwrap();
        assert_eq!(control.eq_generation(), g0, "a preset no slot names");
        config
            .publish_eq(&parse(eq(true, "a", "renamed", 3.0, 1.0)), None)
            .unwrap();
        assert_eq!(control.eq_generation(), g0, "the primary's description");
        config
            .publish_eq(&parse(eq(true, "a", "x", 4.0, 1.0)), None)
            .unwrap();
        assert_eq!(control.eq_generation(), g0 + 1, "a filter of the primary");
        config
            .publish_eq(&parse(eq(true, "b", "x", 4.0, 1.0)), None)
            .unwrap();
        assert_eq!(control.eq_generation(), g0 + 2, "the slot name");
        config
            .publish_eq(&parse(eq(false, "b", "x", 4.0, 1.0)), None)
            .unwrap();
        assert_eq!(control.eq_generation(), g0 + 3, "enabled");
    }

    #[test]
    fn the_eq_source_compares_resolved_filters() {
        let source = |graphical: &str, q: &str| {
            let text = format!(
                "{FILE}\n[eq]\nprimary = \"g\"\n\n[eq.presets.g]\n{graphical}filters = \
                 [{{ type = \"low-shelf\", freq_hz = 80.0, gain_db = 3.0{q} }}]\n"
            );
            EqSource::of(&Settings::from_toml_str(&text).unwrap())
        };
        let band_q = audigma_dsp::GraphicLayout::Bands5.bands()[0].q;
        let implicit = source("graphical = 5\n", "");
        // An omitted `q` and the explicit band Q are the same chain.
        assert_eq!(
            implicit,
            source("graphical = 5\n", &format!(", q = {band_q:?}"))
        );
        // Dropping `graphical` turns the omitted `q` into the parametric default: a new chain.
        assert_ne!(implicit, source("", ""));
    }
}
