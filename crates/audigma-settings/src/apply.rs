//! Apply tiers: how a running daemon takes a change of each configuration key, and
//! [`Settings::diff`], which lists the changed keys with their tier.
//!
//! The tier of every key is decided here, in Rust, because this is what protects the process:
//! each section is destructured without `..`, so a new config field does not compile until it is
//! walked here and given a tier. The configurator shows the same tiers from the meta catalog
//! (`apply = "..."` in `meta/*.toml`); a catalog test keeps both equal.

use std::collections::{BTreeMap, BTreeSet};

use crate::{ConvolutionConfig, CrossfeedConfig};
use crate::{
    DEFAULT_MAX_CLOCK_DRIFT_PPM, DsdInputConfig, EqConfig, GainConfig, InputConfig, LoggingConfig,
    LoudnessConfig, OfflineConfig, OutputConfig, ResamplerConfig, RuntimeConfig, Settings,
    SettingsError, TargetConfig,
};
use audigma_dsp::EqSlot;
use serde::{Deserialize, Serialize};

/// How a running daemon takes a change of one key. Ordered by cost: an apply uses the highest
/// tier among the changed keys that are applied (`Restart` keys wait, `None` keys are ignored).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApplyTier {
    /// Offline-only key; the daemon ignores it.
    None,
    /// Published to the running pipeline without a gap.
    Live,
    /// Pipeline rebuilt at the current input rate (like a rate switch); devices and sink kept.
    Rebuild,
    /// Full session teardown and startup; devices and sink released and re-acquired.
    Session,
    /// Fixed for the process life; takes effect after a restart.
    Restart,
}

/// One changed key. Values are resolved: an unset key compares as its default where the section
/// resolves one, so writing a default explicitly is not a change. `None` is an unset key without
/// a plain default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// Absolute dotted key, e.g. `gain.preamp_db`.
    pub key: String,
    pub tier: ApplyTier,
    pub old: Option<toml::Value>,
    pub new: Option<toml::Value>,
}

impl Settings {
    /// Keys whose resolved value differs between `self` and `new`, section by section.
    pub fn diff(&self, new: &Settings) -> Vec<Change> {
        let mut out = Vec::new();
        walk(self, new, &mut Walk::Diff(&mut out));
        out
    }

    /// Every configuration key with its apply tier, in [`Settings::diff`] order.
    pub fn apply_tiers() -> Vec<(&'static str, ApplyTier)> {
        let empty = Settings {
            schema_version: crate::SCHEMA_VERSION_V1,
            input: None,
            output: None,
            target: None,
            gain: None,
            loudness: None,
            crossfeed: None,
            eq: None,
            convolution: None,
            resampler: None,
            offline: None,
            logging: None,
            runtime: None,
        };
        let mut out = Vec::new();
        walk(&empty, &empty, &mut Walk::Tiers(&mut out));
        out
    }

    /// What a daemon running `running` can run of `self`: `self` with every `Restart`-tier key
    /// taken from `running`. Validated, since a cross-field rule may tie a restart key to
    /// another one.
    pub fn effective_from(&self, running: &Settings) -> Result<Settings, SettingsError> {
        let mut desired = toml::Table::try_from(self)?;
        let running = toml::Table::try_from(running)?;
        for (key, tier) in Self::apply_tiers() {
            if tier != ApplyTier::Restart {
                continue;
            }
            let (section, leaf) = key.rsplit_once('.').expect("keys are section.leaf paths");
            let kept = table_at(&running, section)
                .and_then(|t| t.get(leaf))
                .cloned();
            match (kept, table_at_mut(&mut desired, section)) {
                (Some(v), Some(t)) => {
                    t.insert(leaf.to_string(), v);
                }
                (Some(v), None) => {
                    let mut t = toml::Table::new();
                    t.insert(leaf.to_string(), v);
                    insert_table(&mut desired, section, t);
                }
                (None, Some(t)) => {
                    t.remove(leaf);
                }
                (None, None) => {}
            }
        }
        Settings::from_toml_table(desired)
    }
}

fn table_at<'a>(root: &'a toml::Table, path: &str) -> Option<&'a toml::Table> {
    path.split('.')
        .try_fold(root, |t, part| t.get(part)?.as_table())
}

fn table_at_mut<'a>(root: &'a mut toml::Table, path: &str) -> Option<&'a mut toml::Table> {
    path.split('.')
        .try_fold(root, |t, part| t.get_mut(part)?.as_table_mut())
}

/// Inserts `table` at `path`, creating missing parent tables.
fn insert_table(root: &mut toml::Table, path: &str, table: toml::Table) {
    let (parent, leaf) = match path.rsplit_once('.') {
        Some((p, l)) => (Some(p), l),
        None => (None, path),
    };
    let parent = match parent {
        Some(p) => {
            if table_at(root, p).is_none() {
                insert_table(root, p, toml::Table::new());
            }
            table_at_mut(root, p).expect("parent table just inserted")
        }
        None => root,
    };
    parent.insert(leaf.to_string(), toml::Value::Table(table));
}

enum Walk<'a> {
    /// Changed keys with their values ([`Settings::diff`]).
    Diff(&'a mut Vec<Change>),
    /// Every key, changed or not ([`Settings::apply_tiers`]).
    Tiers(&'a mut Vec<(&'static str, ApplyTier)>),
}

impl Walk<'_> {
    fn key<T: PartialEq + Serialize>(
        &mut self,
        key: &'static str,
        tier: ApplyTier,
        old: T,
        new: T,
    ) {
        let same = old == new;
        self.key_by(key, tier, same, old, new);
    }

    /// Like [`Walk::key`], with the comparison done by the caller: `same` compares the resolved
    /// values, while `old`/`new` are the values as written (they go into the [`Change`], so a
    /// merge writes them back in the user's form).
    fn key_by<T: Serialize>(
        &mut self,
        key: &'static str,
        tier: ApplyTier,
        same: bool,
        old: T,
        new: T,
    ) {
        match self {
            Walk::Diff(out) if !same => out.push(Change {
                key: key.to_string(),
                tier,
                old: value(&old),
                new: value(&new),
            }),
            Walk::Diff(_) => {}
            Walk::Tiers(out) => out.push((key, tier)),
        }
    }

    /// A map of named entries (e.g. `eq.presets`): each entry is one value, so an edit inside
    /// one entry is one change keyed `<key>.<name>`. [`Settings::apply_tiers`] lists `key`.
    fn entries<V: Serialize>(
        &mut self,
        key: &'static str,
        tier: ApplyTier,
        old: &BTreeMap<String, V>,
        new: &BTreeMap<String, V>,
        same: impl Fn(&V, &V) -> bool,
    ) {
        self.entries_tiered(key, tier, old, new, same, |_| tier);
    }

    /// Like [`Walk::entries`], with the tier chosen per entry name by `tier_of`. `max` is the
    /// highest tier `tier_of` can return: [`Settings::apply_tiers`] lists `key` at `max`, so the
    /// catalog's `apply` for the key is the cost of its most expensive entry change.
    fn entries_tiered<V: Serialize>(
        &mut self,
        key: &'static str,
        max: ApplyTier,
        old: &BTreeMap<String, V>,
        new: &BTreeMap<String, V>,
        same: impl Fn(&V, &V) -> bool,
        tier_of: impl Fn(&str) -> ApplyTier,
    ) {
        let out = match self {
            Walk::Diff(out) => out,
            Walk::Tiers(out) => return out.push((key, max)),
        };
        let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
        for name in names {
            let (o, n) = (old.get(name), new.get(name));
            let unchanged = match (o, n) {
                (Some(o), Some(n)) => same(o, n),
                _ => false,
            };
            if !unchanged {
                out.push(Change {
                    key: format!("{key}.{name}"),
                    tier: tier_of(name),
                    old: o.and_then(value),
                    new: n.and_then(value),
                });
            }
        }
    }
}

/// `None` for an unset `Option`: TOML has no null, so serializing it fails.
fn value<T: Serialize>(v: &T) -> Option<toml::Value> {
    toml::Value::try_from(v).ok()
}

fn walk(o: &Settings, n: &Settings, w: &mut Walk) {
    let Settings {
        schema_version: _,
        input: _,
        output: _,
        target: _,
        gain: _,
        loudness: _,
        crossfeed: _,
        eq: _,
        convolution: _,
        resampler: _,
        offline: _,
        logging: _,
        runtime: _,
    } = o;
    let (input_d, output_d) = (InputConfig::default(), OutputConfig::default());
    let (gain_d, resampler_d) = (GainConfig::default(), ResamplerConfig::default());
    let (offline_d, logging_d) = (OfflineConfig::default(), LoggingConfig::default());
    let (runtime_d, loudness_d) = (RuntimeConfig::default(), LoudnessConfig::default());
    let crossfeed_d = CrossfeedConfig::default();
    input(
        o.input.as_ref().unwrap_or(&input_d),
        n.input.as_ref().unwrap_or(&input_d),
        w,
    );
    output(
        o.output.as_ref().unwrap_or(&output_d),
        n.output.as_ref().unwrap_or(&output_d),
        w,
    );
    target(o.target.as_ref(), n.target.as_ref(), w);
    gain(
        o.gain.as_ref().unwrap_or(&gain_d),
        n.gain.as_ref().unwrap_or(&gain_d),
        w,
    );
    loudness(
        o.loudness.as_ref().unwrap_or(&loudness_d),
        n.loudness.as_ref().unwrap_or(&loudness_d),
        w,
    );
    crossfeed(
        o.crossfeed.as_ref().unwrap_or(&crossfeed_d),
        n.crossfeed.as_ref().unwrap_or(&crossfeed_d),
        w,
    );
    eq(o.eq_config(), n.eq_config(), w);
    convolution(o.convolution_config(), n.convolution_config(), w);
    resampler(
        o.resampler.as_ref().unwrap_or(&resampler_d),
        n.resampler.as_ref().unwrap_or(&resampler_d),
        w,
    );
    offline(
        o.offline.as_ref().unwrap_or(&offline_d),
        n.offline.as_ref().unwrap_or(&offline_d),
        w,
    );
    runtime(
        o.runtime.as_ref().unwrap_or(&runtime_d),
        n.runtime.as_ref().unwrap_or(&runtime_d),
        w,
    );
    logging(
        o.logging.as_ref().unwrap_or(&logging_d),
        n.logging.as_ref().unwrap_or(&logging_d),
        w,
    );
}

fn input(o: &InputConfig, n: &InputConfig, w: &mut Walk) {
    use ApplyTier::*;
    let InputConfig {
        backend: _,
        node_name: _,
        sample_format: _,
        rate_hz: _,
        channels: _,
        channel_positions: _,
        rate_mode: _,
        allowed_rates: _,
        allow_dsd: _,
        buffer_ms: _,
        quantum_frames: _,
        dsd: _,
    } = o;
    w.key("input.backend", Session, o.backend(), n.backend());
    w.key("input.node_name", Session, &o.node_name, &n.node_name);
    w.key(
        "input.sample_format",
        Session,
        o.sample_format,
        n.sample_format,
    );
    w.key("input.rate_hz", Session, o.rate_hz, n.rate_hz);
    // The worker pool and channel count are fixed for the process life.
    w.key("input.channels", Restart, o.channels(), n.channels());
    // Compared as written: the default list follows `channels`, whose change is a restart.
    w.key(
        "input.channel_positions",
        Session,
        &o.channel_positions,
        &n.channel_positions,
    );
    w.key("input.rate_mode", Session, o.rate_mode(), n.rate_mode());
    w.key(
        "input.allowed_rates",
        Session,
        o.resolved_allowed_rates(),
        n.resolved_allowed_rates(),
    );
    w.key("input.allow_dsd", Session, o.allow_dsd(), n.allow_dsd());
    w.key("input.buffer_ms", Session, o.buffer_ms(), n.buffer_ms());
    w.key(
        "input.quantum_frames",
        Session,
        o.quantum_frames(),
        n.quantum_frames(),
    );

    let DsdInputConfig {
        max_intermediate_rate_hz: _,
        gain_db: _,
    } = o.dsd.as_ref().unwrap_or(&DsdInputConfig::default());
    // The PipeWire sink decodes DSD to a PCM rate chosen with this limit when it is registered.
    w.key(
        "input.dsd.max_intermediate_rate_hz",
        Session,
        o.dsd_max_intermediate_rate_hz(),
        n.dsd_max_intermediate_rate_hz(),
    );
    w.key("input.dsd.gain_db", Live, o.dsd_gain_db(), n.dsd_gain_db());
}

fn output(o: &OutputConfig, n: &OutputConfig, w: &mut Walk) {
    use ApplyTier::*;
    let OutputConfig {
        backend: _,
        target_node: _,
        device: _,
        transport: _,
        dop_sample_format: _,
        reserve_device: _,
        buffer_ms: _,
        period_ms: _,
        quantum_frames: _,
        volume_control: _,
        device_wait_ms: _,
        device_wait_expiry: _,
        keep_audio_sink_ms: _,
        mixer_control: _,
    } = o;
    w.key("output.backend", Session, o.backend, n.backend);
    w.key(
        "output.target_node",
        Session,
        &o.target_node,
        &n.target_node,
    );
    w.key("output.device", Session, &o.device, &n.device);
    w.key("output.transport", Session, o.transport, n.transport);
    w.key(
        "output.dop_sample_format",
        Session,
        o.dop_sample_format(),
        n.dop_sample_format(),
    );
    w.key(
        "output.reserve_device",
        Session,
        o.reserve_device_enabled(),
        n.reserve_device_enabled(),
    );
    w.key("output.buffer_ms", Session, o.buffer_ms(), n.buffer_ms());
    w.key("output.period_ms", Session, o.period_ms, n.period_ms);
    w.key(
        "output.quantum_frames",
        Session,
        o.quantum_frames(),
        n.quantum_frames(),
    );
    w.key(
        "output.volume_control",
        Session,
        o.volume_control(),
        n.volume_control(),
    );
    // Supervisor policy values, read when a device wait starts.
    w.key(
        "output.device_wait_ms",
        Live,
        o.device_wait_ms(),
        n.device_wait_ms(),
    );
    w.key(
        "output.device_wait_expiry",
        Live,
        o.device_wait_expiry(),
        n.device_wait_expiry(),
    );
    w.key(
        "output.keep_audio_sink_ms",
        Live,
        o.keep_audio_sink_ms(),
        n.keep_audio_sink_ms(),
    );
    w.key(
        "output.mixer_control",
        Session,
        o.mixer_control(),
        n.mixer_control(),
    );
}

/// `[target]` has no default (its `format` is required), so a missing section compares as unset
/// keys. The rate-switch path decides whether the output has to be reopened.
fn target(o: Option<&TargetConfig>, n: Option<&TargetConfig>, w: &mut Walk) {
    use ApplyTier::*;
    if let Some(TargetConfig {
        format: _,
        rate_family: _,
        pcm_rate_hz: _,
        dsd_rate: _,
        sample_format: _,
        dither: _,
        dither_tpdf_seed: _,
    }) = o
    {}
    w.key(
        "target.format",
        Rebuild,
        o.map(|t| t.format),
        n.map(|t| t.format),
    );
    w.key(
        "target.rate_family",
        Rebuild,
        o.map(|t| t.rate_family),
        n.map(|t| t.rate_family),
    );
    w.key(
        "target.pcm_rate_hz",
        Rebuild,
        o.and_then(|t| t.pcm_rate_hz),
        n.and_then(|t| t.pcm_rate_hz),
    );
    w.key(
        "target.dsd_rate",
        Rebuild,
        o.and_then(|t| t.dsd_rate),
        n.and_then(|t| t.dsd_rate),
    );
    w.key(
        "target.sample_format",
        Rebuild,
        o.and_then(|t| t.sample_format),
        n.and_then(|t| t.sample_format),
    );
    w.key(
        "target.dither",
        Rebuild,
        o.and_then(|t| t.dither),
        n.and_then(|t| t.dither),
    );
    w.key(
        "target.dither_tpdf_seed",
        Rebuild,
        o.and_then(|t| t.dither_tpdf_seed),
        n.and_then(|t| t.dither_tpdf_seed),
    );
}

fn gain(o: &GainConfig, n: &GainConfig, w: &mut Walk) {
    use ApplyTier::*;
    let GainConfig {
        preamp_db: _,
        peak_analysis: _,
        overload_policy: _,
        dsd_safety_margin_db: _,
        limiter: _,
    } = o;
    w.key("gain.preamp_db", Live, o.preamp_db, n.preamp_db);
    // `convert` only.
    w.key("gain.peak_analysis", None, o.peak_analysis, n.peak_analysis);
    // A modulator constructor argument.
    w.key(
        "gain.overload_policy",
        Rebuild,
        o.overload_policy,
        n.overload_policy,
    );
    // Only moves the profile headroom `L - M`; the overload guard's threshold is fixed.
    w.key(
        "gain.dsd_safety_margin_db",
        Live,
        o.dsd_safety_margin_db,
        n.dsd_safety_margin_db,
    );
    // A build option of the pool: the look-ahead delay changes the latency.
    w.key("gain.limiter", Rebuild, o.limiter, n.limiter);
}

/// Every `[loudness]` key is published to the running pipeline, which slews to the new settings.
/// `reference_volume` compares by the form given: a percent resolves only against the active
/// volume curve, which is unknown here, so `"70%"` and `-18` differ even if they coincide on
/// some DAC. The cap compares resolved, so an absent key and the documented default are no change.
fn loudness(o: &LoudnessConfig, n: &LoudnessConfig, w: &mut Walk) {
    use ApplyTier::*;
    let LoudnessConfig {
        enabled: _,
        reference_volume: _,
        strength: _,
        max_boost_db: _,
    } = o;
    w.key("loudness.enabled", Live, o.enabled, n.enabled);
    w.key(
        "loudness.reference_volume",
        Live,
        o.reference_volume,
        n.reference_volume,
    );
    w.key("loudness.strength", Live, o.strength, n.strength);
    let cap = |c: &LoudnessConfig| {
        c.max_boost_db
            .unwrap_or(audigma_dsp::loudness::MAX_BOOST_DB)
    };
    w.key_by(
        "loudness.max_boost_db",
        Live,
        cap(o) == cap(n),
        o.max_boost_db,
        n.max_boost_db,
    );
}

/// Every `[crossfeed]` key is published to the running pipeline, which glides to the new
/// parameters. `cutoff_hz` and `feed_db` compare as written: an absent key follows the variant,
/// so resolved values would report a change of the variant twice.
fn crossfeed(o: &CrossfeedConfig, n: &CrossfeedConfig, w: &mut Walk) {
    use ApplyTier::*;
    let CrossfeedConfig {
        enabled: _,
        variant: _,
        cutoff_hz: _,
        feed_db: _,
    } = o;
    w.key("crossfeed.enabled", Live, o.enabled, n.enabled);
    w.key("crossfeed.variant", Live, o.variant, n.variant);
    w.key("crossfeed.cutoff_hz", Live, o.cutoff_hz, n.cutoff_hz);
    w.key("crossfeed.feed_db", Live, o.feed_db, n.feed_db);
}

/// Every `[eq]` key but `phase` is published to the running pipeline, which crossfades to the new
/// chain. The slots compare by the preset they select, so `"off"` and a missing key are no change.
/// `phase` changes the EQ stage's latency, so it rebuilds.
fn eq(o: &EqConfig, n: &EqConfig, w: &mut Walk) {
    use ApplyTier::*;
    let EqConfig {
        enabled: _,
        phase: _,
        primary: _,
        overlay: _,
        presets: _,
    } = o;
    w.key("eq.enabled", Live, o.enabled(), n.enabled());
    w.key("eq.phase", Rebuild, o.phase(), n.phase());
    w.key_by(
        "eq.primary",
        Live,
        o.slot(EqSlot::Primary) == n.slot(EqSlot::Primary),
        &o.primary,
        &n.primary,
    );
    w.key_by(
        "eq.overlay",
        Live,
        o.slot(EqSlot::Overlay) == n.slot(EqSlot::Overlay),
        &o.overlay,
        &n.overlay,
    );
    w.entries("eq.presets", Live, &o.presets, &n.presets, |a, b| {
        a.same_as(b)
    });
}

/// Every `[convolution]` key rebuilds the pipeline at the current rate (the stage is fixed for a
/// pool's life, not a live control). The selection compares by the preset it selects, so `"off"`
/// and a missing key are no change. A preset entry compares by its keys: a file that changed on
/// disk under the same path is not a config change.
///
/// An entry is `Rebuild` only when it is the running preset (enabled and selected) in the old or
/// the new settings; editing, adding or removing any other preset changes nothing that runs, and
/// the configurator applies every accepted edit, so it must not cost a rebuild. The catalog lists
/// `convolution.presets` at the maximum, `rebuild`.
fn convolution(o: &ConvolutionConfig, n: &ConvolutionConfig, w: &mut Walk) {
    use ApplyTier::*;
    let ConvolutionConfig {
        enabled: _,
        preset: _,
        presets: _,
    } = o;
    w.key("convolution.enabled", Rebuild, o.enabled(), n.enabled());
    w.key_by(
        "convolution.preset",
        Rebuild,
        o.selected_name() == n.selected_name(),
        &o.preset,
        &n.preset,
    );
    let running = |name: &str| {
        o.active().is_some_and(|(active, _)| active == name)
            || n.active().is_some_and(|(active, _)| active == name)
    };
    w.entries_tiered(
        "convolution.presets",
        Rebuild,
        &o.presets,
        &n.presets,
        |a, b| a == b,
        |name| if running(name) { Rebuild } else { None },
    );
}

fn resampler(o: &ResamplerConfig, n: &ResamplerConfig, w: &mut Walk) {
    use ApplyTier::*;
    let ResamplerConfig {
        phase: _,
        apodization: _,
        modulator_order: _,
        modulator_ntf: _,
        drift_correction: _,
        max_clock_drift_ppm: _,
    } = o;
    w.key("resampler.phase", Rebuild, o.phase, n.phase);
    w.key(
        "resampler.apodization",
        Rebuild,
        o.apodization,
        n.apodization,
    );
    w.key(
        "resampler.modulator_order",
        Rebuild,
        o.modulator_order,
        n.modulator_order,
    );
    w.key(
        "resampler.modulator_ntf",
        Rebuild,
        o.modulator_ntf,
        n.modulator_ntf,
    );
    w.key(
        "resampler.drift_correction",
        Rebuild,
        o.drift_correction,
        n.drift_correction,
    );
    w.key(
        "resampler.max_clock_drift_ppm",
        Rebuild,
        o.max_clock_drift_ppm.unwrap_or(DEFAULT_MAX_CLOCK_DRIFT_PPM),
        n.max_clock_drift_ppm.unwrap_or(DEFAULT_MAX_CLOCK_DRIFT_PPM),
    );
}

fn offline(o: &OfflineConfig, n: &OfflineConfig, w: &mut Walk) {
    use ApplyTier::*;
    let OfflineConfig {
        tail_policy: _,
        write_report: _,
        dsf_pad_mode: _,
    } = o;
    w.key("offline.tail_policy", None, o.tail_policy, n.tail_policy);
    w.key("offline.write_report", None, o.write_report, n.write_report);
    w.key("offline.dsf_pad_mode", None, o.dsf_pad_mode, n.dsf_pad_mode);
}

/// Placement, the worker pool and the tray are fixed for the process life.
fn runtime(o: &RuntimeConfig, n: &RuntimeConfig, w: &mut Walk) {
    use ApplyTier::*;
    let RuntimeConfig {
        dsp_threads: _,
        realtime: _,
        realtime_priority: _,
        core_selection: _,
        smt_siblings: _,
        loop_cpu: _,
        dsp_cpus: _,
        systray: _,
        persist_state: _,
    } = o;
    w.key("runtime.dsp_threads", Restart, o.dsp_threads, n.dsp_threads);
    w.key("runtime.realtime", Restart, o.realtime, n.realtime);
    w.key(
        "runtime.realtime_priority",
        Restart,
        o.realtime_priority,
        n.realtime_priority,
    );
    w.key(
        "runtime.core_selection",
        Restart,
        o.core_selection,
        n.core_selection,
    );
    w.key(
        "runtime.smt_siblings",
        Restart,
        o.smt_siblings,
        n.smt_siblings,
    );
    w.key("runtime.loop_cpu", Restart, o.loop_cpu, n.loop_cpu);
    w.key("runtime.dsp_cpus", Restart, &o.dsp_cpus, &n.dsp_cpus);
    w.key("runtime.systray", Restart, o.systray, n.systray);
    w.key(
        "runtime.persist_state",
        Restart,
        o.persist_state,
        n.persist_state,
    );
}

fn logging(o: &LoggingConfig, n: &LoggingConfig, w: &mut Walk) {
    use ApplyTier::*;
    let LoggingConfig {
        format: _,
        level: _,
        rt_report_interval_ms: _,
    } = o;
    // The subscriber's output format is chosen once at process start.
    w.key("logging.format", Restart, &o.format, &n.format);
    w.key("logging.level", Live, &o.level, &n.level);
    w.key(
        "logging.rt_report_interval_ms",
        Rebuild,
        o.rt_report_interval_ms(),
        n.rt_report_interval_ms(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ApplyTier::*;

    const BASE: &str = r#"
schema_version = 1

[input]
node_name = "audigma"

[output]
backend = "alsa"
device = "hw:CARD=K17"

[target]
format = "dsd"
dsd_rate = "dsd256"
"#;

    fn with(extra: &str) -> Settings {
        let doc = merge(BASE, extra);
        Settings::from_toml_str(&doc).unwrap_or_else(|e| panic!("{e}\n{doc}"))
    }

    /// `BASE` with the tables of `extra` merged in, key by key.
    fn merge(base: &str, extra: &str) -> String {
        let mut base: toml::Table = toml::from_str(base).unwrap();
        let extra: toml::Table = toml::from_str(extra).unwrap();
        for (section, table) in extra {
            let into = base
                .entry(section)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .unwrap();
            for (k, v) in table.as_table().unwrap() {
                into.insert(k.clone(), v.clone());
            }
        }
        toml::to_string(&base).unwrap()
    }

    /// Changed keys with their tiers; keys as the `'static` names of [`Settings::apply_tiers`].
    fn tiers(old: &Settings, new: &Settings) -> Vec<(&'static str, ApplyTier)> {
        let all = Settings::apply_tiers();
        old.diff(new)
            .into_iter()
            .map(|c| (all.iter().find(|(k, _)| *k == c.key).unwrap().0, c.tier))
            .collect()
    }

    #[test]
    fn representative_edits_get_their_tier() {
        let base = with("");
        let cases: &[(&str, &[(&str, ApplyTier)])] = &[
            ("[gain]\npreamp_db = -3.0", &[("gain.preamp_db", Live)]),
            ("[loudness]\nenabled = true", &[("loudness.enabled", Live)]),
            (
                "[crossfeed]\nenabled = true",
                &[("crossfeed.enabled", Live)],
            ),
            (
                "[crossfeed]\nvariant = \"meier\"",
                &[("crossfeed.variant", Live)],
            ),
            (
                "[crossfeed]\ncutoff_hz = 500",
                &[("crossfeed.cutoff_hz", Live)],
            ),
            ("[crossfeed]\nfeed_db = 6", &[("crossfeed.feed_db", Live)]),
            (
                "[loudness]\nreference_volume = -18",
                &[("loudness.reference_volume", Live)],
            ),
            (
                "[loudness]\nstrength = \"50%\"",
                &[("loudness.strength", Live)],
            ),
            (
                "[loudness]\nmax_boost_db = 12",
                &[("loudness.max_boost_db", Live)],
            ),
            ("[input.dsd]\ngain_db = 2.0", &[("input.dsd.gain_db", Live)]),
            (
                "[resampler]\napodization = \"gentle\"",
                &[("resampler.apodization", Rebuild)],
            ),
            (
                "[target]\ndsd_rate = \"dsd128\"",
                &[("target.dsd_rate", Rebuild)],
            ),
            ("[output]\nbuffer_ms = 40", &[("output.buffer_ms", Session)]),
            (
                "[runtime]\nsystray = \"auto\"",
                &[("runtime.systray", Restart)],
            ),
            ("[input]\nchannels = 4", &[("input.channels", Restart)]),
            (
                "[offline]\ntail_policy = \"preserve-tail\"",
                &[("offline.tail_policy", None)],
            ),
        ];
        for (extra, expected) in cases {
            assert_eq!(tiers(&base, &with(extra)), *expected, "{extra}");
        }
    }

    #[test]
    fn changes_carry_resolved_values() {
        let changes = with("").diff(&with("[gain]\npreamp_db = -3.0\n[output]\nperiod_ms = 5"));
        assert_eq!(
            changes,
            [
                Change {
                    key: "output.period_ms".into(),
                    tier: Session,
                    old: Option::None,
                    new: Some(toml::Value::Integer(5)),
                },
                Change {
                    key: "gain.preamp_db".into(),
                    tier: Live,
                    old: Some(toml::Value::Float(0.0)),
                    new: Some(toml::Value::Float(-3.0)),
                },
            ]
        );
    }

    const PRESETS: &str = r#"
[eq]
primary = "hd650"
[[eq.presets.hd650.filters]]
type = "peaking"
freq_hz = 1000
gain_db = -3
[[eq.presets.hd650.filters]]
type = "low-shelf"
freq_hz = 100
gain_db = 4
[eq.presets.spare]
description = "spare"
"#;

    #[test]
    fn a_preset_edit_is_one_change_keyed_by_the_preset() {
        let old = with(PRESETS);
        let new = with(&PRESETS.replace("gain_db = 4", "gain_db = 5\nq = 2.0"));
        let changes = old.diff(&new);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].key, "eq.presets.hd650");
        assert_eq!(changes[0].tier, Live);
        let filters =
            |v: &Option<toml::Value>| v.as_ref().unwrap()["filters"].as_array().unwrap().len();
        assert_eq!((filters(&changes[0].old), filters(&changes[0].new)), (2, 2));

        // Adding and removing a preset name it too; an explicit default `q` is no change.
        let added = with(&format!("{PRESETS}[eq.presets.extra]\n"));
        let keys = |c: Vec<Change>| c.into_iter().map(|c| (c.key, c.tier)).collect::<Vec<_>>();
        assert_eq!(
            keys(old.diff(&added)),
            [("eq.presets.extra".to_string(), Live)]
        );
        assert_eq!(added.diff(&old)[0].new, Option::None);
        let explicit_q =
            with(&PRESETS.replace("gain_db = 4", "gain_db = 4\nq = 0.7071067811865476"));
        assert_eq!(old.diff(&explicit_q), []);
        assert!(Settings::apply_tiers().contains(&("eq.presets", Live)));
    }

    #[test]
    fn off_and_a_missing_slot_are_no_change() {
        let missing = with(&PRESETS.replace("primary = \"hd650\"", ""));
        let off = with(&PRESETS.replace(
            "primary = \"hd650\"",
            "primary = \"off\"\noverlay = \"off\"",
        ));
        assert_eq!(missing.diff(&off), []);
        assert_eq!(off.diff(&missing), []);
        // Selecting and deselecting is a change that carries the values as written.
        let on = with(PRESETS);
        assert_eq!(
            off.diff(&on),
            [Change {
                key: "eq.primary".into(),
                tier: Live,
                old: Some(toml::Value::String("off".into())),
                new: Some(toml::Value::String("hd650".into())),
            }]
        );
        let disabled = with(&PRESETS.replace(
            "primary = \"hd650\"",
            "primary = \"hd650\"\nenabled = false",
        ));
        assert_eq!(tiers(&on, &disabled), [("eq.enabled", Live)]);
    }

    #[test]
    fn writing_a_default_explicitly_is_not_a_change() {
        let explicit = with(
            "[output]\nbuffer_ms = 20\nreserve_device = true\n[input]\nchannels = 2\n\
             [resampler]\nmax_clock_drift_ppm = 500\n[runtime]\nrealtime_priority = 20\n\
             [logging]\nrt_report_interval_ms = 10000",
        );
        assert_eq!(tiers(&with(""), &explicit), []);
    }

    #[test]
    fn every_key_is_listed_once() {
        let all = Settings::apply_tiers();
        let mut keys: Vec<_> = all.iter().map(|(k, _)| *k).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), all.len(), "duplicate key in the walk");
    }

    #[test]
    fn effective_settings_keep_the_running_restart_keys() {
        let running = with("[runtime]\ndsp_threads = 2\n[logging]\nformat = \"json\"");
        let desired = with(
            "[runtime]\ndsp_threads = 1\nsystray = \"auto\"\n[input]\nchannels = 4\n\
             [gain]\npreamp_db = -6.0",
        );
        let effective = desired.effective_from(&running).unwrap();
        assert_eq!(tiers(&running, &effective), [("gain.preamp_db", Live)]);
        assert_eq!(
            tiers(&effective, &desired),
            [
                ("input.channels", Restart),
                ("runtime.dsp_threads", Restart),
                ("runtime.systray", Restart),
                ("logging.format", Restart),
            ]
        );
    }

    /// Tiers of the convolution preset entries changed between two documents.
    fn conv_tiers(old: &Settings, new: &Settings) -> Vec<(String, ApplyTier)> {
        old.diff(new)
            .into_iter()
            .filter(|c| c.key.starts_with("convolution.presets."))
            .map(|c| (c.key, c.tier))
            .collect()
    }

    #[test]
    fn only_the_running_convolution_preset_rebuilds() {
        const CONV: &str = "[convolution]\npreset = \"a\"\n[convolution.presets.a]\nfile = \"a.wav\"\n[convolution.presets.b]\nfile = \"b.wav\"\n";
        let base = with(CONV);
        // An unselected preset: no applied tier, whether edited, added or removed.
        let edit_b = with(&CONV.replace("b.wav", "b2.wav"));
        assert_eq!(
            conv_tiers(&base, &edit_b),
            [("convolution.presets.b".to_string(), ApplyTier::None)]
        );
        let add_c = with(&format!(
            "{CONV}[convolution.presets.c]\nfile = \"c.wav\"\n"
        ));
        assert_eq!(
            conv_tiers(&base, &add_c),
            [("convolution.presets.c".to_string(), ApplyTier::None)]
        );
        assert_eq!(
            conv_tiers(&add_c, &base),
            [("convolution.presets.c".to_string(), ApplyTier::None)]
        );
        // The selected preset rebuilds.
        let edit_a = with(&CONV.replace("a.wav", "a2.wav"));
        assert_eq!(
            conv_tiers(&base, &edit_a),
            [("convolution.presets.a".to_string(), ApplyTier::Rebuild)]
        );
        // A preset the same change selects rebuilds, and so does the one it deselects.
        let switch = with(
            &CONV
                .replace("preset = \"a\"", "preset = \"b\"")
                .replace("b.wav", "b2.wav"),
        );
        assert_eq!(
            conv_tiers(&base, &switch),
            [("convolution.presets.b".to_string(), ApplyTier::Rebuild)]
        );
        let switch_edit_a = with(
            &CONV
                .replace("preset = \"a\"", "preset = \"b\"")
                .replace("a.wav", "a2.wav"),
        );
        assert_eq!(
            conv_tiers(&base, &switch_edit_a),
            [("convolution.presets.a".to_string(), ApplyTier::Rebuild)]
        );
        // Disabled: editing the selected preset runs nothing.
        let off = with(&CONV.replace("preset = \"a\"", "enabled = false\npreset = \"a\""));
        let off_edit = with(
            &CONV
                .replace("preset = \"a\"", "enabled = false\npreset = \"a\"")
                .replace("a.wav", "a2.wav"),
        );
        assert_eq!(
            conv_tiers(&off, &off_edit),
            [("convolution.presets.a".to_string(), ApplyTier::None)]
        );
        assert!(Settings::apply_tiers().contains(&("convolution.presets", ApplyTier::Rebuild)));
    }
}
