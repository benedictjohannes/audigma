//! `[eq]`: parametric EQ presets and the two slots that select them.
//!
//! The types here are what a config file holds. They convert into the config-free
//! [`audigma_dsp::EqFilter`] values that `audigma-dsp` validates and compiles, so the accepted
//! ranges and the `gain_db` rule live in one place ([`EqFilter::validate`] and the `EQ_*`
//! constants). Every slot read goes through [`EqConfig::slot`], so `"off"` and a missing key are
//! the same everywhere: validation, compile, explain and the apply diff.

use std::collections::BTreeMap;

use audigma_dsp::{
    CompiledEq, EQ_DEFAULT_Q, EQ_FC_CLAMP_FRACTION, EQ_LINEAR_MIN_BANDWIDTH_HZ,
    EQ_MAX_FILTERS_PER_PRESET, EqError, EqFilter, EqFilterType, EqSlot, FilterPhase, FilterProblem,
    GRAPHIC_SLIDER_LIMIT_DB, GraphicLayout, LinearWarning, PcmRateHz, PreampMode,
};
use serde::{Deserialize, Serialize};

use crate::{FieldIssue, Settings, SettingsError, is_valid_instance_name};

/// The slot value that turns a slot off, the same as omitting the key. It is reserved, so no
/// preset can be named like it.
pub const EQ_SLOT_OFF: &str = "off";

/// `[eq]` section.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EqConfig {
    /// Global bypass (default `true`). Presets and slots stay set while it is `false`.
    pub enabled: Option<bool>,
    /// Phase characteristic of every EQ chain (default `minimum`, read through [`EqConfig::phase`]).
    pub phase: Option<FilterPhase>,
    /// Preset name, or `"off"` (read through [`EqConfig::slot`]).
    pub primary: Option<String>,
    /// Preset name, or `"off"` (read through [`EqConfig::slot`]).
    pub overlay: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub presets: BTreeMap<String, EqPreset>,
}

/// One named preset, `[eq.presets.<name>]`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EqPreset {
    pub description: Option<String>,
    /// A graphical EQ layout (`docs/processing/ParametricEq.md` §10). The layout fixes every
    /// filter's `type`, `freq_hz` and `q`; only the gains move. Absent means parametric.
    pub graphical: Option<GraphicLayout>,
    /// May be empty or omitted: a flat preset compiles to no chain.
    #[serde(default)]
    pub filters: Vec<EqFilterConfig>,
}

/// One filter of a preset, `[[eq.presets.<name>.filters]]`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EqFilterConfig {
    #[serde(rename = "type")]
    pub filter_type: EqFilterType,
    pub freq_hz: f64,
    pub gain_db: Option<f64>,
    /// Defaults to [`EQ_DEFAULT_Q`]; in a graphical preset, to the band's Q.
    pub q: Option<f64>,
    /// Channel position tokens of `input.channel_positions`; omitted means every channel.
    pub channels: Option<Vec<String>>,
}

impl EqFilterConfig {
    /// The parametric library filter value (an omitted `q` is [`EQ_DEFAULT_Q`], nothing
    /// validated). A graphical preset resolves its filters through [`EqPreset::to_filters`].
    pub fn to_filter(&self) -> EqFilter {
        EqFilter {
            filter_type: self.filter_type,
            freq_hz: self.freq_hz,
            q: self.q.unwrap_or(EQ_DEFAULT_Q),
            gain_db: self.gain_db,
            channels: self.channels.clone(),
        }
    }
}

impl EqPreset {
    /// The filters that run, as library values. A parametric preset: the file's filters in order,
    /// an omitted `q` being [`EQ_DEFAULT_Q`]. A graphical preset: every band of the layout in
    /// band order, at the section gains compensated from the file's sliders
    /// ([`GraphicLayout::filters`]; an omitted band is a slider at 0). A graphical preset whose
    /// filters do not map onto the layout (validation reports it) resolves to
    /// [`EqPreset::file_filters`], so nothing is compensated from garbage.
    pub fn to_filters(&self) -> Vec<EqFilter> {
        match self.graphic_sliders() {
            Some((layout, sliders)) => layout.filters(&sliders),
            None => self.file_filters(),
        }
    }

    /// The filters as written, in file order, with an omitted `q` resolved: the band's Q in a
    /// graphical preset (`EQ_DEFAULT_Q` for a frequency that is no band), [`EQ_DEFAULT_Q`]
    /// otherwise. In a graphical preset these carry sliders, not section gains.
    pub fn file_filters(&self) -> Vec<EqFilter> {
        self.filters
            .iter()
            .map(|f| {
                let mut filter = f.to_filter();
                if let (Some(layout), None) = (self.graphical, f.q)
                    && let Some((_, band)) = layout.band_at(f.freq_hz)
                {
                    filter.q = band.q;
                }
                filter
            })
            .collect()
    }

    /// The same sound as a parametric preset (*Convert to parametric*). A graphical preset that
    /// maps onto its layout becomes the sections that run: the compensated, rounded gains with
    /// the exact band `q`, flat sections left out. A broken one (which cannot be compiled)
    /// keeps its filters as written, each gaining its band's `q` where omitted.
    pub fn to_parametric(&self) -> EqPreset {
        let filters = match self.graphic_sliders() {
            Some((layout, sliders)) => layout
                .filters(&sliders)
                .into_iter()
                .filter(|f| f.gain_db != Some(0.0))
                .map(|f| EqFilterConfig {
                    filter_type: f.filter_type,
                    freq_hz: f.freq_hz,
                    gain_db: f.gain_db,
                    q: Some(f.q),
                    channels: None,
                })
                .collect(),
            None => self
                .filters
                .iter()
                .map(|f| {
                    let mut f = f.clone();
                    if let (Some(layout), None) = (self.graphical, f.q)
                        && let Some((_, band)) = layout.band_at(f.freq_hz)
                    {
                        f.q = Some(band.q);
                    }
                    f
                })
                .collect(),
        };
        EqPreset {
            description: self.description.clone(),
            graphical: None,
            filters,
        }
    }

    /// The layout and one slider per band when this is a graphical preset whose filters all map
    /// onto it (see [`check_graphical`]) with sliders within the window; `None` otherwise.
    fn graphic_sliders(&self) -> Option<(GraphicLayout, Vec<f64>)> {
        let layout = self.graphical?;
        let bands = layout.bands();
        let mut sliders: Vec<Option<f64>> = vec![None; bands.len()];
        for f in &self.filters {
            let (index, band) = layout.band_at(f.freq_hz)?;
            let gain = f.gain_db?;
            let in_window = gain.abs() <= GRAPHIC_SLIDER_LIMIT_DB;
            let valid = f.filter_type == band.filter_type
                && f.q.is_none_or(|q| q == band.q)
                && f.channels.is_none()
                && in_window
                && sliders[index].is_none();
            if !valid {
                return None;
            }
            sliders[index] = Some(gain);
        }
        Some((
            layout,
            sliders.into_iter().map(|g| g.unwrap_or(0.0)).collect(),
        ))
    }

    /// Equal once defaults are filled in (an explicit default `q` is no change).
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.description == other.description
            && self.graphical == other.graphical
            && self.file_filters() == other.file_filters()
    }
}

/// `[eq]` with every key unset, for a configuration without the section.
static NO_EQ: EqConfig = EqConfig {
    enabled: None,
    phase: None,
    primary: None,
    overlay: None,
    presets: BTreeMap::new(),
};

impl EqConfig {
    /// `enabled` (default `true`).
    pub fn enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// `phase` (default [`FilterPhase::Minimum`]).
    pub fn phase(&self) -> FilterPhase {
        self.phase.unwrap_or(FilterPhase::Minimum)
    }

    /// The preset name `slot` selects: `None` when the key is missing or `"off"`.
    pub fn slot(&self, slot: EqSlot) -> Option<&str> {
        match slot {
            EqSlot::Primary => self.primary.as_deref(),
            EqSlot::Overlay => self.overlay.as_deref(),
        }
        .filter(|name| *name != EQ_SLOT_OFF)
    }

    /// The preset `slot` selects with its name; an unknown name is an error on `eq.<slot>`.
    fn selected(&self, slot: EqSlot) -> Result<Option<(&str, &EqPreset)>, SettingsError> {
        let Some(name) = self.slot(slot) else {
            return Ok(None);
        };
        match self.presets.get(name) {
            Some(preset) => Ok(Some((name, preset))),
            None => {
                let message = if self.presets.is_empty() {
                    format!("unknown preset `{name}`; no presets are defined")
                } else {
                    let defined = self.presets.keys().map(String::as_str);
                    let defined = defined.collect::<Vec<_>>().join(", ");
                    format!("unknown preset `{name}`; defined presets: {defined}")
                };
                Err(SettingsError::invalid(format!("eq.{slot}"), message))
            }
        }
    }

    /// Checks every preset, selected or not, and both slots. Channel tokens are checked in every
    /// preset because the slots also change at runtime (`audigma set eq`): a bad token must fail
    /// here, not when a preset is selected later. Returns the first problem of
    /// [`EqConfig::validate_all`].
    pub(crate) fn validate(&self, positions: &[String]) -> Result<(), SettingsError> {
        match self.validate_all(positions).into_iter().next() {
            Some(first) => Err(first),
            None => Ok(()),
        }
    }

    /// Every problem [`EqConfig::validate`] can find, in its checking order: per preset the name,
    /// the filter count, then each filter's values and channel token; then the two slots.
    ///
    /// Only the EQ section collects: its rules are independent of each other, so a form can show
    /// them all at once. In the rest of `Settings::validate` one rule gates the next (a missing
    /// target hides the rate rules, for example), so there only the first error is meaningful.
    pub fn validate_all(&self, positions: &[String]) -> Vec<SettingsError> {
        let mut errors = Vec::new();
        for (name, preset) in &self.presets {
            let at = format!("eq.presets.{name}");
            if name == EQ_SLOT_OFF {
                errors.push(SettingsError::invalid(
                    at.clone(),
                    "`off` is reserved: as a slot value it turns the slot off",
                ));
            }
            if !is_valid_instance_name(name) {
                errors.push(SettingsError::invalid(
                    at.clone(),
                    "a preset name is 1 to 32 characters of A-Z, a-z, 0-9, `_` and `-`",
                ));
            }
            if preset.filters.len() > EQ_MAX_FILTERS_PER_PRESET {
                errors.push(SettingsError::invalid(
                    format!("{at}.filters"),
                    format!(
                        "has {} filters; at most {EQ_MAX_FILTERS_PER_PRESET} are allowed",
                        preset.filters.len()
                    ),
                ));
            }
            let resolved = preset.file_filters();
            let mut band_users: Vec<Option<usize>> =
                vec![None; preset.graphical.map_or(0, |l| l.bands().len())];
            for (index, filter) in preset.filters.iter().enumerate() {
                let filter_at = format!("{at}.filters[{index}]");
                if let Err(problem) = resolved[index].validate() {
                    errors.push(SettingsError::invalid(
                        format!("{filter_at}.{}", problem_key(&problem)),
                        problem.to_string(),
                    ));
                }
                if let Some(layout) = preset.graphical {
                    check_graphical(
                        layout,
                        filter,
                        index,
                        &filter_at,
                        &mut band_users,
                        &mut errors,
                    );
                    continue;
                }
                if let Some(token) = filter
                    .channels
                    .iter()
                    .flatten()
                    .find(|t| !positions.contains(t))
                {
                    errors.push(SettingsError::invalid(
                        format!("{filter_at}.channels"),
                        unknown_channel(token, positions),
                    ));
                }
            }
        }
        for slot in [EqSlot::Primary, EqSlot::Overlay] {
            if let Err(e) = self.selected(slot) {
                errors.push(e);
            }
        }
        errors
    }

    pub(crate) fn warnings(&self, out: &mut Vec<FieldIssue>) {
        if self.phase() == FilterPhase::Linear {
            for (name, preset) in &self.presets {
                out.extend(linear_issues(name, preset));
            }
        }
        if let (Some(primary), Some(overlay)) =
            (self.slot(EqSlot::Primary), self.slot(EqSlot::Overlay))
            && primary == overlay
        {
            out.push(FieldIssue {
                path: "eq.overlay".to_string(),
                message: format!(
                    "selects `{overlay}`, the preset of eq.primary; the overlay is ignored"
                ),
            });
        }
    }
}

/// The filters of `preset` that `phase = "linear"` realises with a caveat
/// ([`EqFilter::linear_warning`]), keyed like the corner-clamp warnings: a parametric preset by
/// filter, a graphical one by its `graphical` key (its sections are the layout's bands, not file
/// filters). A filter that fails validation is skipped: validation reports it.
fn linear_issues(name: &str, preset: &EqPreset) -> Vec<FieldIssue> {
    let parametric = preset.graphical.is_none();
    preset
        .to_filters()
        .iter()
        .enumerate()
        .filter(|(_, filter)| filter.validate().is_ok())
        .filter_map(|(index, filter)| {
            let message = match filter.linear_warning()? {
                LinearWarning::NarrowBand {
                    bandwidth_hz,
                    max_error_db,
                } => format!(
                    "bandwidth {bandwidth_hz:.1} Hz (freq_hz / q) is below {EQ_LINEAR_MIN_BANDWIDTH_HZ} Hz: with phase = \"linear\" its magnitude is realised with an error of up to {max_error_db} dB"
                ),
                LinearWarning::AllPass => {
                    "an all-pass has no effect with phase = \"linear\"".to_string()
                }
            };
            Some(FieldIssue {
                path: if parametric {
                    format!("eq.presets.{name}.filters[{index}]")
                } else {
                    format!("eq.presets.{name}.graphical")
                },
                message,
            })
        })
        .collect()
}

/// The filter key a [`FilterProblem`] is about.
fn problem_key(problem: &FilterProblem) -> &'static str {
    match problem {
        FilterProblem::FreqOutOfRange(_) => "freq_hz",
        FilterProblem::QOutOfRange(_) => "q",
        FilterProblem::GainOutOfRange(_)
        | FilterProblem::GainRequired(_)
        | FilterProblem::GainNotAllowed(_) => "gain_db",
        FilterProblem::NoChannels => "channels",
    }
}

/// The rules a filter of a graphical preset adds to the parametric ones
/// (`docs/processing/ParametricEq.md` §10): it applies to every channel and sits exactly on a
/// band of the layout with that band's type and Q, at most once per band. `band_users` holds, per
/// band, the index of the filter that already set it.
fn check_graphical(
    layout: GraphicLayout,
    filter: &EqFilterConfig,
    index: usize,
    filter_at: &str,
    band_users: &mut [Option<usize>],
    errors: &mut Vec<SettingsError>,
) {
    if filter.channels.is_some() {
        errors.push(SettingsError::invalid(
            format!("{filter_at}.channels"),
            format!(
                "a graphical preset (layout `{layout}`) applies to every channel; convert it to parametric to set channels"
            ),
        ));
    }
    if let Some(gain) = filter.gain_db
        && gain.abs() > GRAPHIC_SLIDER_LIMIT_DB
    {
        errors.push(SettingsError::invalid(
            format!("{filter_at}.gain_db"),
            format!(
                "a graphical slider is within ±{GRAPHIC_SLIDER_LIMIT_DB} dB, got {gain}; convert the preset to parametric for larger gains"
            ),
        ));
    }
    let Some((band_index, band)) = layout.band_at(filter.freq_hz) else {
        let bands: Vec<String> = layout
            .bands()
            .iter()
            .map(|b| b.freq_hz.to_string())
            .collect();
        errors.push(SettingsError::invalid(
            format!("{filter_at}.freq_hz"),
            format!(
                "`{}` Hz is not a band of graphical layout `{layout}` (bands: {})",
                filter.freq_hz,
                bands.join(", ")
            ),
        ));
        return;
    };
    if filter.filter_type != band.filter_type {
        errors.push(SettingsError::invalid(
            format!("{filter_at}.type"),
            format!(
                "the {} Hz band of graphical layout `{layout}` is `{}`",
                band.freq_hz, band.filter_type
            ),
        ));
    }
    if let Some(q) = filter.q
        && q != band.q
    {
        errors.push(SettingsError::invalid(
            format!("{filter_at}.q"),
            format!(
                "the {} Hz band of graphical layout `{layout}` has q {}; omit `q` or write exactly that value",
                band.freq_hz, band.q
            ),
        ));
    }
    match band_users[band_index] {
        Some(first) => errors.push(SettingsError::invalid(
            format!("{filter_at}.freq_hz"),
            format!(
                "the {} Hz band of graphical layout `{layout}` is already set by filters[{first}]",
                band.freq_hz
            ),
        )),
        None => band_users[band_index] = Some(index),
    }
}

fn unknown_channel<S: AsRef<str>>(token: &str, positions: &[S]) -> String {
    let known: Vec<&str> = positions.iter().map(AsRef::as_ref).collect();
    format!(
        "`{token}` is not an input channel position (input.channel_positions: {})",
        known.join(", ")
    )
}

/// The EQ a configuration runs at one running rate (`audigma config explain`, the offline report).
#[derive(Debug, Clone, PartialEq)]
pub struct EqExplain {
    /// The rate the chain runs at: the cascade input rate.
    pub running_rate: PcmRateHz,
    /// The primary preset, `None` when the slot is off.
    pub primary: Option<String>,
    /// The graphical layout of the primary preset; `None` when it is parametric or the slot is off.
    pub primary_graphical: Option<GraphicLayout>,
    /// The overlay preset, `None` when the slot is off or the overlay is ignored (same filters as
    /// the primary).
    pub overlay: Option<String>,
    /// The graphical layout of the overlay preset; `None` when it is parametric or the overlay is
    /// not reported.
    pub overlay_graphical: Option<GraphicLayout>,
    /// [`CompiledEq::peak_gain_db`].
    pub peak_gain_db: f64,
    /// [`CompiledEq::preamp_db`]: the auto-preamp ([`PreampMode::Auto`]) on every config path.
    pub preamp_db: f64,
    /// The phase the chain is realised in.
    pub phase: FilterPhase,
    /// Under `minimum`: one warning per realised filter whose `freq_hz` is clamped to
    /// [`EQ_FC_CLAMP_FRACTION`] × the running rate, keyed by the filter's `freq_hz` path. Under
    /// `linear` (no clamp): one per realised filter with a [`LinearWarning`], keyed by the filter.
    pub warnings: Vec<FieldIssue>,
}

impl Settings {
    /// Every EQ validation error ([`EqConfig::validate_all`]) against the input's channel
    /// positions; empty when there is no `[eq]` section or it is valid.
    pub fn eq_validation_errors(&self) -> Vec<SettingsError> {
        let Some(eq) = &self.eq else {
            return Vec::new();
        };
        let positions = self
            .input
            .clone()
            .unwrap_or_default()
            .resolved_channel_positions();
        eq.validate_all(&positions)
    }

    /// The `[eq]` section, with every key unset when the section is absent.
    pub fn eq_config(&self) -> &EqConfig {
        self.eq.as_ref().unwrap_or(&NO_EQ)
    }

    /// Compiles the EQ the slots select for `channel_positions` at `rate` (the running rate, i.e.
    /// the cascade input rate). `Ok(None)` is no chain: `enabled = false`, no slot set, or only
    /// flat filters. A refused input names its key, e.g. `eq.presets.hd650.filters[2].channels`
    /// for a token that is not in `channel_positions`; errors with no key are
    /// [`SettingsError::Eq`].
    pub fn compile_eq<S: AsRef<str>>(
        &self,
        channel_positions: &[S],
        rate: PcmRateHz,
        preamp: PreampMode,
    ) -> Result<Option<CompiledEq>, SettingsError> {
        let eq = self.eq_config();
        if !eq.enabled() {
            return Ok(None);
        }
        let primary = eq.selected(EqSlot::Primary)?;
        let overlay = eq.selected(EqSlot::Overlay)?;
        if primary.is_none() && overlay.is_none() {
            return Ok(None);
        }
        let primary_filters = primary.map(|(_, p)| p.to_filters()).unwrap_or_default();
        let overlay_filters = overlay.map(|(_, p)| p.to_filters());
        CompiledEq::compile(
            &primary_filters,
            overlay_filters.as_deref(),
            channel_positions,
            rate,
            preamp,
            eq.phase(),
        )
        .map_err(|e| {
            let name = |slot| match slot {
                EqSlot::Primary => primary.map_or("", |(n, _)| n),
                EqSlot::Overlay => overlay.map_or("", |(n, _)| n),
            };
            match e {
                EqError::TooManyFilters { slot, count } => SettingsError::invalid(
                    format!("eq.presets.{}.filters", name(slot)),
                    format!("has {count} filters; at most {EQ_MAX_FILTERS_PER_PRESET} are allowed"),
                ),
                EqError::InvalidFilter {
                    slot,
                    index,
                    problem,
                } => SettingsError::invalid(
                    format!(
                        "eq.presets.{}.filters[{index}].{}",
                        name(slot),
                        problem_key(&problem)
                    ),
                    problem.to_string(),
                ),
                EqError::UnknownChannel { slot, index, token } => SettingsError::invalid(
                    format!("eq.presets.{}.filters[{index}].channels", name(slot)),
                    unknown_channel(&token, channel_positions),
                ),
                other => SettingsError::Eq(other),
            }
        })
    }

    /// Points `slot` at `preset`; `None` writes [`EQ_SLOT_OFF`], so the slot is off and a saved
    /// file says so (D10). Nothing is validated here: [`Self::check_eq`] does it without a rate.
    /// The offline `--eq` / `--eq-overlay` overrides go through this.
    pub fn set_eq_slot(&mut self, slot: EqSlot, preset: Option<String>) {
        let eq = self.eq.get_or_insert_with(EqConfig::default);
        let value = Some(preset.unwrap_or_else(|| EQ_SLOT_OFF.to_string()));
        match slot {
            EqSlot::Primary => eq.primary = value,
            EqSlot::Overlay => eq.overlay = value,
        }
    }

    /// Refuses, without a running rate and without designing a filter, what
    /// [`Self::compile_eq`] over `channel_positions` would refuse about the slots: an unknown
    /// preset in either slot (checked even with `enabled = false`, as loading does), and, when
    /// the EQ is enabled, a selected preset with a `channels` token that is not in
    /// `channel_positions`. Filter values are not rechecked: loading validated every preset.
    pub fn check_eq<S: AsRef<str>>(&self, channel_positions: &[S]) -> Result<(), SettingsError> {
        let eq = self.eq_config();
        let selected = [eq.selected(EqSlot::Primary)?, eq.selected(EqSlot::Overlay)?];
        if !eq.enabled() {
            return Ok(());
        }
        for (name, preset) in selected.into_iter().flatten() {
            for (index, filter) in preset.filters.iter().enumerate() {
                if let Some(token) = filter
                    .channels
                    .iter()
                    .flatten()
                    .find(|t| !channel_positions.iter().any(|p| p.as_ref() == t.as_str()))
                {
                    return Err(SettingsError::invalid(
                        format!("eq.presets.{name}.filters[{index}].channels"),
                        unknown_channel(token, channel_positions),
                    ));
                }
            }
        }
        Ok(())
    }

    /// The EQ this configuration runs at `running_rate` with the auto-preamp, over
    /// `input.channel_positions`. `Ok(None)` when there is no chain ([`Self::compile_eq`]).
    pub fn explain_eq(&self, running_rate: PcmRateHz) -> Result<Option<EqExplain>, SettingsError> {
        let positions = self
            .input
            .clone()
            .unwrap_or_default()
            .resolved_channel_positions();
        Ok(self
            .compile_eq(&positions, running_rate, PreampMode::Auto)?
            .map(|chain| self.describe_eq(&chain)))
    }

    /// Describes `chain`, compiled from this configuration by [`Self::compile_eq`] (for any channel
    /// positions and preamp mode): the presets it runs, its phase, its peak and preamp, and the
    /// warnings about its filters: clamped at its rate under `minimum`, caveats of the linear
    /// realisation under `linear`.
    pub fn describe_eq(&self, chain: &CompiledEq) -> EqExplain {
        let running_rate = chain.rate();
        let eq = self.eq_config();
        let primary = eq.slot(EqSlot::Primary);
        let overlay = eq.slot(EqSlot::Overlay).filter(|_| chain.overlay_active());
        let phase = chain.phase();
        let mut warnings = Vec::new();
        for name in primary.into_iter().chain(overlay) {
            let preset = &eq.presets[name];
            if phase == FilterPhase::Linear {
                warnings.extend(linear_issues(name, preset));
                continue;
            }
            for (index, filter) in preset.to_filters().iter().enumerate() {
                if filter.is_flat() || !filter.is_clamped_at(running_rate) {
                    continue;
                }
                warnings.push(FieldIssue {
                    // A graphical preset's sections are the layout's bands, not its file filters.
                    path: match preset.graphical {
                        Some(_) => format!("eq.presets.{name}.graphical"),
                        None => format!("eq.presets.{name}.filters[{index}].freq_hz"),
                    },
                    message: format!(
                        "{} Hz runs at {} Hz: at {} Hz the corner is clamped to {EQ_FC_CLAMP_FRACTION} × the running rate",
                        filter.freq_hz,
                        filter.design_freq_hz(running_rate),
                        running_rate.get()
                    ),
                });
            }
        }
        EqExplain {
            running_rate,
            primary: primary.map(str::to_string),
            primary_graphical: primary.and_then(|name| eq.presets[name].graphical),
            overlay: overlay.map(str::to_string),
            overlay_graphical: overlay.and_then(|name| eq.presets[name].graphical),
            peak_gain_db: chain.peak_gain_db(),
            preamp_db: chain.preamp_db(),
            phase,
            warnings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n";

    fn parse(extra: &str) -> Result<Settings, SettingsError> {
        Settings::from_toml_str(&format!("{BASE}{extra}"))
    }

    fn error_path(extra: &str) -> String {
        let e = parse(extra).expect_err("must be rejected");
        e.path()
            .unwrap_or_else(|| panic!("no path: {e}"))
            .to_string()
    }

    const HD650: &str = r#"
[eq.presets.hd650]
description = "HD 650"

[[eq.presets.hd650.filters]]
type = "low-shelf"
freq_hz = 105
gain_db = 5.5
q = 0.7

[[eq.presets.hd650.filters]]
type = "peaking"
freq_hz = 2000
gain_db = -2
channels = ["FL"]
"#;

    const BROKEN: &str = r#"
[eq.presets.a]
[[eq.presets.a.filters]]
type = "peaking"
freq_hz = 0
gain_db = 1
[[eq.presets.a.filters]]
type = "peaking"
freq_hz = 1000
gain_db = 1
q = -1
[eq.presets.b]
[[eq.presets.b.filters]]
type = "peaking"
freq_hz = 1000
gain_db = 1
channels = ["XX"]
"#;

    #[test]
    fn validate_all_lists_every_problem_and_validate_keeps_the_first() {
        let settings = Settings::from_toml_str_unvalidated(&format!("{BASE}{BROKEN}")).unwrap();
        let all = settings.eq_validation_errors();
        let paths: Vec<_> = all.iter().filter_map(SettingsError::path).collect();
        assert_eq!(paths.len(), 3, "{all:?}");
        assert!(
            paths[0].starts_with("eq.presets.a.filters[0]."),
            "{paths:?}"
        );
        assert!(
            paths[1].starts_with("eq.presets.a.filters[1]."),
            "{paths:?}"
        );
        assert_eq!(paths[2], "eq.presets.b.filters[0].channels");
        let first = settings.validate().expect_err("invalid");
        assert_eq!(first.to_string(), all[0].to_string());
        assert_eq!(first.path(), all[0].path());
        let valid = parse(HD650).unwrap();
        assert!(valid.eq_validation_errors().is_empty());
    }

    #[test]
    fn an_unknown_preset_lists_the_defined_ones() {
        let message = |extra: &str| match parse(extra).expect_err("must be rejected") {
            SettingsError::Validation { path, message } => {
                assert_eq!(path, "eq.primary");
                message
            }
            other => panic!("{other}"),
        };
        let with_presets = format!("[eq]\nprimary = \"nosuch\"\n{HD650}");
        assert_eq!(
            message(&with_presets),
            "unknown preset `nosuch`; defined presets: hd650"
        );
        let two = format!("{with_presets}\n[eq.presets.a]\nfilters = []\n");
        assert_eq!(
            message(&two),
            "unknown preset `nosuch`; defined presets: a, hd650"
        );
        assert_eq!(
            message("[eq]\nprimary = \"nosuch\"\n"),
            "unknown preset `nosuch`; no presets are defined"
        );
    }

    #[test]
    fn a_preset_parses_and_converts() {
        let s = parse(&format!("[eq]\nprimary = \"hd650\"\n{HD650}")).unwrap();
        let eq = s.eq_config();
        assert!(eq.enabled());
        assert_eq!(eq.slot(EqSlot::Primary), Some("hd650"));
        let filters = eq.presets["hd650"].to_filters();
        assert_eq!(filters[1].q, EQ_DEFAULT_Q);
        assert_eq!(
            filters[1].channels.as_deref(),
            Some(&["FL".to_string()][..])
        );
    }

    #[test]
    fn off_and_a_missing_slot_are_the_same() {
        let off = parse(&format!("[eq]\nprimary = \"off\"\n{HD650}")).unwrap();
        let missing = parse(HD650).unwrap();
        assert_eq!(off.eq_config().slot(EqSlot::Primary), None);
        assert_eq!(missing.eq_config().slot(EqSlot::Primary), None);
        let rate = PcmRateHz::PCM_44100;
        assert_eq!(off.explain_eq(rate).unwrap(), None);
        assert_eq!(missing.explain_eq(rate).unwrap(), None);
    }

    #[test]
    fn errors_name_the_filter_key() {
        let mut filters = String::new();
        for _ in 0..3 {
            filters.push_str("[[eq.presets.hd650.filters]]\ntype = \"notch\"\nfreq_hz = 50\n");
        }
        filters.push_str(
            "[[eq.presets.hd650.filters]]\ntype = \"peaking\"\nfreq_hz = 50\ngain_db = 1\nq = 25\n",
        );
        assert_eq!(error_path(&filters), "eq.presets.hd650.filters[3].q");
        let e = parse(&filters).unwrap_err().to_string();
        assert!(
            e.contains("`eq.presets.hd650.filters[3].q`") && e.contains("q 25"),
            "{e}"
        );

        let gain = "[[eq.presets.x.filters]]\ntype = \"notch\"\nfreq_hz = 50\ngain_db = 1\n";
        assert_eq!(error_path(gain), "eq.presets.x.filters[0].gain_db");
        let no_gain = "[[eq.presets.x.filters]]\ntype = \"peaking\"\nfreq_hz = 50\n";
        assert_eq!(error_path(no_gain), "eq.presets.x.filters[0].gain_db");
        let freq = "[[eq.presets.x.filters]]\ntype = \"notch\"\nfreq_hz = 5\n";
        assert_eq!(error_path(freq), "eq.presets.x.filters[0].freq_hz");
        let empty = "[[eq.presets.x.filters]]\ntype = \"notch\"\nfreq_hz = 50\nchannels = []\n";
        assert_eq!(error_path(empty), "eq.presets.x.filters[0].channels");
    }

    #[test]
    fn too_many_filters_is_an_error_and_none_is_fine() {
        let one = "[[eq.presets.x.filters]]\ntype = \"notch\"\nfreq_hz = 50\n";
        assert_eq!(
            error_path(&one.repeat(EQ_MAX_FILTERS_PER_PRESET + 1)),
            "eq.presets.x.filters"
        );
        parse(&one.repeat(EQ_MAX_FILTERS_PER_PRESET)).unwrap();
        // D16: a preset without filters is valid, selected or not.
        parse("[eq]\nprimary = \"flat\"\n[eq.presets.flat]\n").unwrap();
        parse("[eq]\nprimary = \"flat\"\n[eq.presets.flat]\nfilters = []\n").unwrap();
    }

    #[test]
    fn slots_must_name_a_preset() {
        assert_eq!(error_path("[eq]\nprimary = \"nope\"\n"), "eq.primary");
        assert_eq!(
            error_path(&format!("[eq]\noverlay = \"nope\"\n{HD650}")),
            "eq.overlay"
        );
        // Also while EQ is bypassed.
        assert_eq!(
            error_path("[eq]\nenabled = false\nprimary = \"nope\"\n"),
            "eq.primary"
        );
    }

    #[test]
    fn check_eq_refuses_what_compile_would_without_a_rate() {
        // A 5.1 input accepts an `FC` token at load; an FL/FR run (offline) does not.
        let surround = "[input]\nchannels = 6\n";
        let fc =
            "[[eq.presets.center.filters]]\ntype = \"notch\"\nfreq_hz = 50\nchannels = [\"FC\"]\n";
        let mut s = parse(&format!("{surround}{HD650}{fc}")).unwrap();
        let stereo = ["FL", "FR"];
        s.check_eq(&stereo).unwrap();

        s.set_eq_slot(EqSlot::Primary, Some("hd650".into()));
        s.check_eq(&stereo).unwrap();
        s.set_eq_slot(EqSlot::Overlay, Some("center".into()));
        let e = s.check_eq(&stereo).unwrap_err();
        assert_eq!(e.path(), Some("eq.presets.center.filters[0].channels"));
        // The same refusal as the compile, which needs a rate.
        let compiled = s
            .compile_eq(&stereo, PcmRateHz::PCM_44100, PreampMode::Auto)
            .unwrap_err();
        assert_eq!(compiled.path(), e.path());

        s.set_eq_slot(EqSlot::Overlay, None);
        assert_eq!(s.eq_config().overlay.as_deref(), Some(EQ_SLOT_OFF));
        s.check_eq(&stereo).unwrap();

        s.set_eq_slot(EqSlot::Primary, Some("nope".into()));
        assert_eq!(s.check_eq(&stereo).unwrap_err().path(), Some("eq.primary"));
        // Unknown names are refused while bypassed too; tokens only matter when a chain runs.
        s.eq.as_mut().unwrap().enabled = Some(false);
        assert_eq!(s.check_eq(&stereo).unwrap_err().path(), Some("eq.primary"));
        s.set_eq_slot(EqSlot::Primary, Some("center".into()));
        s.check_eq(&stereo).unwrap();
    }

    #[test]
    fn preset_names_follow_the_name_rule_and_off_is_reserved() {
        assert_eq!(error_path("[eq.presets.off]\n"), "eq.presets.off");
        assert!(
            parse("[eq.presets.off]\n")
                .unwrap_err()
                .to_string()
                .contains("reserved")
        );
        assert_eq!(error_path("[eq.presets.\"a b\"]\n"), "eq.presets.a b");
        parse("[eq.presets.Az09_-]\n").unwrap();
    }

    #[test]
    fn tokens_of_an_unselected_preset_must_be_input_positions() {
        let bad =
            "[[eq.presets.spare.filters]]\ntype = \"notch\"\nfreq_hz = 50\nchannels = [\"FC\"]\n";
        assert_eq!(
            error_path(&format!("[eq]\nprimary = \"hd650\"\n{HD650}{bad}")),
            "eq.presets.spare.filters[0].channels"
        );
        // The same token is fine once the input has that position.
        parse(&format!(
            "[input]\nchannels = 3\nchannel_positions = [\"FL\", \"FR\", \"FC\"]\n{bad}"
        ))
        .unwrap();
    }

    #[test]
    fn overlay_equal_to_primary_warns() {
        let s = parse(&format!(
            "[eq]\nprimary = \"hd650\"\noverlay = \"hd650\"\n{HD650}"
        ))
        .unwrap();
        let w = s.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].path, "eq.overlay");
        let explain = s.explain_eq(PcmRateHz::PCM_48000).unwrap().unwrap();
        assert_eq!(explain.overlay, None);
    }

    #[test]
    fn explain_reports_peak_preamp_and_clamped_filters() {
        let hi =
            "[[eq.presets.air.filters]]\ntype = \"high-shelf\"\nfreq_hz = 19900\ngain_db = 2\n";
        let s = parse(&format!(
            "[eq]\nprimary = \"hd650\"\noverlay = \"air\"\n{HD650}{hi}"
        ))
        .unwrap();
        let at_44 = s.explain_eq(PcmRateHz::PCM_44100).unwrap().unwrap();
        assert_eq!(at_44.primary.as_deref(), Some("hd650"));
        assert_eq!(at_44.overlay.as_deref(), Some("air"));
        assert!(at_44.peak_gain_db > 5.0, "{at_44:?}");
        assert_eq!(at_44.preamp_db, -at_44.peak_gain_db);
        assert_eq!(at_44.warnings.len(), 1);
        assert_eq!(at_44.warnings[0].path, "eq.presets.air.filters[0].freq_hz");
        let at_48 = s.explain_eq(PcmRateHz::PCM_48000).unwrap().unwrap();
        assert!(at_48.warnings.is_empty());
    }

    const LINEAR_CAVEATS: &str = r#"
[[eq.presets.hd650.filters]]
type = "peaking"
freq_hz = 100
gain_db = 3
q = 20

[[eq.presets.hd650.filters]]
type = "all-pass"
freq_hz = 1000
[[eq.presets.other.filters]]
type = "peaking"
freq_hz = 100
gain_db = 3
q = 10
"#;

    #[test]
    fn linear_phase_warns_about_narrow_bands_and_all_pass_in_every_preset() {
        let s = parse(&format!(
            "[eq]\nphase = \"linear\"\nprimary = \"hd650\"\n{HD650}{LINEAR_CAVEATS}"
        ))
        .unwrap();
        let w = s.warnings();
        let paths: Vec<_> = w.iter().map(|i| i.path.as_str()).collect();
        // `other` is not selected but is still reported.
        assert_eq!(
            paths,
            [
                "eq.presets.hd650.filters[2]",
                "eq.presets.hd650.filters[3]",
                "eq.presets.other.filters[0]"
            ],
            "{w:?}"
        );
        assert!(w[0].message.contains("5.0 Hz"), "{}", w[0].message);
        assert!(w[1].message.contains("no effect"), "{}", w[1].message);
        // Explain reports the selected preset only, with no corner-clamp warning.
        let e = s.explain_eq(PcmRateHz::PCM_44100).unwrap().unwrap();
        assert_eq!(e.phase, FilterPhase::Linear);
        let paths: Vec<_> = e.warnings.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            paths,
            ["eq.presets.hd650.filters[2]", "eq.presets.hd650.filters[3]"]
        );
        // Never an error, and silent under minimum phase.
        let minimum = parse(&format!(
            "[eq]\nprimary = \"hd650\"\n{HD650}{LINEAR_CAVEATS}"
        ))
        .unwrap();
        assert!(minimum.warnings().is_empty());
        let e = minimum.explain_eq(PcmRateHz::PCM_44100).unwrap().unwrap();
        assert_eq!(e.phase, FilterPhase::Minimum);
        assert!(e.warnings.is_empty());
    }

    #[test]
    fn linear_phase_has_no_corner_clamp_warning() {
        let hi =
            "[[eq.presets.air.filters]]\ntype = \"high-shelf\"\nfreq_hz = 19900\ngain_db = 2\n";
        let s = parse(&format!(
            "[eq]\nphase = \"linear\"\nprimary = \"air\"\n{hi}"
        ))
        .unwrap();
        let e = s.explain_eq(PcmRateHz::PCM_44100).unwrap().unwrap();
        assert!(e.warnings.is_empty(), "{:?}", e.warnings);
    }

    #[test]
    fn no_chain_when_disabled_or_flat() {
        let disabled = parse(&format!(
            "[eq]\nenabled = false\nprimary = \"hd650\"\n{HD650}"
        ))
        .unwrap();
        assert_eq!(disabled.explain_eq(PcmRateHz::PCM_44100).unwrap(), None);
        let flat = parse(
            "[eq]\nprimary = \"flat\"\n[[eq.presets.flat.filters]]\ntype = \"peaking\"\nfreq_hz = 100\ngain_db = 0\n",
        )
        .unwrap();
        assert_eq!(flat.explain_eq(PcmRateHz::PCM_44100).unwrap(), None);
    }

    #[test]
    fn compile_names_the_key_of_a_token_outside_the_given_positions() {
        let s = parse(
            "[input]\nchannels = 3\nchannel_positions = [\"FL\", \"FR\", \"FC\"]\n[eq]\nprimary = \"c\"\n\
             [[eq.presets.c.filters]]\ntype = \"notch\"\nfreq_hz = 50\nchannels = [\"FC\"]\n",
        )
        .unwrap();
        let e = s
            .compile_eq(&["FL", "FR"], PcmRateHz::PCM_44100, PreampMode::Auto)
            .unwrap_err();
        assert_eq!(e.path(), Some("eq.presets.c.filters[0].channels"));
    }

    fn band_filter(layout: GraphicLayout, index: usize, gain: f64, with_q: bool) -> String {
        let band = layout.bands()[index];
        let q = if with_q {
            format!("q = {:?}\n", band.q)
        } else {
            String::new()
        };
        format!(
            "[[eq.presets.g.filters]]\ntype = \"{}\"\nfreq_hz = {:?}\ngain_db = {gain}\n{q}",
            band.filter_type.name(),
            band.freq_hz
        )
    }

    #[test]
    fn graphical_loads_from_an_integer_or_a_string_and_rejects_unknown_layouts() {
        let int = parse("[eq.presets.g]\ngraphical = 5\n").unwrap();
        let string = parse("[eq.presets.g]\ngraphical = \"5\"\n").unwrap();
        assert_eq!(
            int.eq_config().presets["g"].graphical,
            Some(GraphicLayout::Bands5)
        );
        assert_eq!(int.eq_config().presets, string.eq_config().presets);
        let e = parse("[eq.presets.g]\ngraphical = 9\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("10_winamp"), "{e}");
    }

    #[test]
    fn a_graphical_filter_of_the_wrong_type_is_refused_naming_the_band() {
        let extra = "[[eq.presets.g.filters]]\ntype = \"peaking\"\nfreq_hz = 80.0\ngain_db = 1\n";
        let extra = format!("[eq.presets.g]\ngraphical = 5\n{extra}");
        assert_eq!(error_path(&extra), "eq.presets.g.filters[0].type");
        let e = parse(&extra).unwrap_err().to_string();
        assert!(
            e.contains("80 Hz band") && e.contains("`5`") && e.contains("low-shelf"),
            "{e}"
        );
    }

    #[test]
    fn a_graphical_frequency_off_the_band_table_is_refused_listing_the_bands() {
        let extra = "[eq.presets.g]\ngraphical = 10\n[[eq.presets.g.filters]]\ntype = \"peaking\"\nfreq_hz = 1000.0001\ngain_db = 1\n";
        assert_eq!(error_path(extra), "eq.presets.g.filters[0].freq_hz");
        let e = parse(extra).unwrap_err().to_string();
        assert!(
            e.contains(
                "`1000.0001` Hz is not a band of graphical layout `10` (bands: 31.5, 63, 125"
            ),
            "{e}"
        );
    }

    #[test]
    fn a_graphical_q_that_is_not_exactly_the_band_q_is_refused() {
        let band = GraphicLayout::Bands5.bands()[0];
        let extra = format!(
            "[eq.presets.g]\ngraphical = 5\n[[eq.presets.g.filters]]\ntype = \"low-shelf\"\nfreq_hz = 80.0\ngain_db = 1\nq = {:?}\n",
            band.q + 1e-5
        );
        assert_eq!(error_path(&extra), "eq.presets.g.filters[0].q");
        let e = parse(&extra).unwrap_err().to_string();
        assert!(
            e.contains(&format!("{:?}", band.q)) && e.contains("omit `q`"),
            "{e}"
        );
        let exact = extra.replace(&format!("{:?}", band.q + 1e-5), &format!("{:?}", band.q));
        parse(&exact).unwrap();
    }

    #[test]
    fn a_graphical_preset_refuses_channels() {
        let extra = "[eq.presets.g]\ngraphical = 5\n[[eq.presets.g.filters]]\ntype = \"low-shelf\"\nfreq_hz = 80.0\ngain_db = 1\nchannels = [\"FL\"]\n";
        assert_eq!(error_path(extra), "eq.presets.g.filters[0].channels");
        let e = parse(extra).unwrap_err().to_string();
        assert!(
            e.contains("every channel") && e.contains("parametric"),
            "{e}"
        );
        // An unknown token is reported once, as the graphical rule, not as an unknown channel.
        let unknown = extra.replace("FL", "XX");
        let s = Settings::from_toml_str_unvalidated(&format!("{BASE}{unknown}")).unwrap();
        assert_eq!(s.eq_validation_errors().len(), 1);
    }

    #[test]
    fn a_second_filter_on_a_graphical_band_is_refused() {
        let mut extra = String::from("[eq.presets.g]\ngraphical = 10\n");
        extra.push_str(&band_filter(GraphicLayout::Iso10, 0, 1.0, false));
        extra.push_str(&band_filter(GraphicLayout::Iso10, 5, 1.0, false));
        extra.push_str(&band_filter(GraphicLayout::Iso10, 3, 1.0, false));
        extra.push_str(&band_filter(GraphicLayout::Iso10, 5, 2.0, false));
        assert_eq!(error_path(&extra), "eq.presets.g.filters[3].freq_hz");
        let e = parse(&extra).unwrap_err().to_string();
        assert!(e.contains("already set by filters[1]"), "{e}");
    }

    #[test]
    fn convert_to_parametric_keeps_the_sections_that_run() {
        for (layout, extra) in [
            (GraphicLayout::Iso31, 12),
            (GraphicLayout::Bands6, 3),
            (GraphicLayout::Spotify6, 2),
        ] {
            let mut text = format!(
                "[eq.presets.g]\ngraphical = {}\n",
                layout
                    .number()
                    .map_or(format!("\"{}\"", layout.name()), |n| n.to_string(),)
            );
            for index in 0..layout.bands().len().min(extra + 1) {
                let gain = if index % 2 == 0 { -7.5 } else { 4.25 };
                text.push_str(&band_filter(layout, index, gain, false));
            }
            let settings = parse(&text).unwrap();
            let preset = &settings.eq_config().presets["g"];
            let converted = preset.to_parametric();
            assert_eq!(converted.graphical, None);
            let run = |p: &EqPreset| -> Vec<EqFilter> {
                p.to_filters()
                    .into_iter()
                    .filter(|f| !f.is_flat())
                    .collect()
            };
            assert_eq!(run(&converted), run(preset), "{layout}");
        }
    }

    #[test]
    fn a_graphical_slider_beyond_12_db_is_refused_with_its_key_path() {
        let band = |gain: f64| band_filter(GraphicLayout::Iso10, 4, gain, false);
        let base = "[eq.presets.g]\ngraphical = 10\n";
        assert!(parse(&format!("{base}{}", band(12.0))).is_ok());
        assert!(parse(&format!("{base}{}", band(-12.0))).is_ok());
        assert_eq!(
            error_path(&format!("{base}{}", band(12.01))),
            "eq.presets.g.filters[0].gain_db"
        );
        assert_eq!(
            error_path(&format!("{base}{}", band(-12.01))),
            "eq.presets.g.filters[0].gain_db"
        );
    }

    #[test]
    fn a_graphical_filter_without_gain_is_refused() {
        let extra = "[eq.presets.g]\ngraphical = 5\n[[eq.presets.g.filters]]\ntype = \"low-shelf\"\nfreq_hz = 80.0\n";
        assert_eq!(error_path(extra), "eq.presets.g.filters[0].gain_db");
    }

    #[test]
    fn a_graphical_preset_may_omit_q_and_bands_and_takes_the_band_qs() {
        let layout = GraphicLayout::Iso10;
        let mut implicit = String::from("[eq.presets.g]\ngraphical = 10\n");
        let mut explicit = implicit.clone();
        // Bands out of file order and not all present.
        for index in [7, 2, 4] {
            implicit.push_str(&band_filter(layout, index, 3.0, false));
            explicit.push_str(&band_filter(layout, index, 3.0, true));
        }
        let implicit = parse(&implicit).unwrap();
        let explicit = parse(&explicit).unwrap();
        let filters = implicit.eq_config().presets["g"].to_filters();
        // Every band runs, in band order, at the compensated section gains of the sliders.
        let mut sliders = vec![0.0; layout.bands().len()];
        for index in [7, 2, 4] {
            sliders[index] = 3.0;
        }
        assert_eq!(filters, layout.filters(&sliders));
        for (filter, band) in filters.iter().zip(layout.bands()) {
            assert_eq!(filter.q, band.q);
            assert_ne!(filter.q, EQ_DEFAULT_Q);
        }
        assert!(
            filters[2].gain_db.unwrap() > 3.0,
            "compensation raised the section"
        );
        assert!(implicit.eq_config().presets["g"].same_as(&explicit.eq_config().presets["g"]));
        // The graphical layout is part of the preset's identity.
        let mut parametric = implicit.eq_config().presets["g"].clone();
        parametric.graphical = None;
        assert!(!implicit.eq_config().presets["g"].same_as(&parametric));
    }

    #[test]
    fn a_full_31_band_graphical_preset_fits_the_filter_limit() {
        let mut extra = String::from("[eq.presets.g]\ngraphical = 31\n");
        for index in 0..31 {
            extra.push_str(&band_filter(GraphicLayout::Iso31, index, 1.0, false));
        }
        parse(&extra).unwrap();
    }

    #[test]
    fn serialising_a_graphical_preset_writes_an_integer_or_a_string_layout() {
        let text = |layout: &str| {
            let s = parse(&format!("[eq.presets.g]\ngraphical = {layout}\n")).unwrap();
            toml::to_string(&s).unwrap()
        };
        let int = text("5");
        assert!(int.contains("graphical = 5\n"), "{int}");
        let winamp = text("\"10_winamp\"");
        assert!(winamp.contains("graphical = \"10_winamp\"\n"), "{winamp}");
        let parametric = toml::to_string(&parse(HD650).unwrap()).unwrap();
        assert!(!parametric.contains("graphical"), "{parametric}");
    }

    #[test]
    fn explain_reports_the_layout_of_each_slot() {
        let layout = GraphicLayout::Iso10;
        let mut extra = String::from(
            "[eq]\nprimary = \"g\"\noverlay = \"w\"\n[eq.presets.g]\ngraphical = 10\n",
        );
        extra.push_str(&band_filter(layout, 2, 3.0, false));
        extra.push_str("[eq.presets.w]\ngraphical = \"10_winamp\"\n");
        extra.push_str(
            "[[eq.presets.w.filters]]\ntype = \"peaking\"\nfreq_hz = 70.0\ngain_db = 2\n",
        );
        let s = parse(&extra).unwrap();
        let e = s.explain_eq(PcmRateHz::PCM_48000).unwrap().unwrap();
        assert_eq!(e.primary_graphical, Some(GraphicLayout::Iso10));
        assert_eq!(e.overlay_graphical, Some(GraphicLayout::Winamp10));
        let plain = parse(&format!("[eq]\nprimary = \"hd650\"\n{HD650}")).unwrap();
        let e = plain.explain_eq(PcmRateHz::PCM_48000).unwrap().unwrap();
        assert_eq!((e.primary_graphical, e.overlay_graphical), (None, None));
    }
}
