//! Read-only EQ frequency responses computed from the session draft.
//!
//! The functions here are pure: they take the draft's [`EqConfig`] and channel positions and
//! return the analog prototype magnitude of a preset (or of the current slot selection) on one
//! shared log-spaced grid, plus the auto-preamp the daemon would apply
//! (`docs/processing/ParametricEq.md §5`). Filters that the daemon would refuse are left out of
//! the curves and listed in `skipped`, so a draft with a half-typed filter still plots.

use audigma_dsp::{
    CompiledEq, EQ_MAX_FILTERS_PER_PRESET, EqFilter, EqFilterType, EqSlot, FilterPhase,
    GraphicLayout, PcmRateHz, PreampMode, prototype_magnitude,
};
use audigma_settings::{EqConfig, EqPreset};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::apo::{self, ApoLineError, ApoLineNote, ApoPreamp};

/// Points of the shared plot grid, log-spaced from `EQ_GRID_MIN_HZ` to `EQ_GRID_MAX_HZ` inclusive.
pub const EQ_GRID_POINTS: usize = 512;
/// First grid frequency.
pub const EQ_GRID_MIN_HZ: f64 = 10.0;
/// Last grid frequency.
pub const EQ_GRID_MAX_HZ: f64 = 20_000.0;
/// Magnitudes are floored here, so a notch's null stays a finite JSON number.
pub const EQ_PLOT_FLOOR_DB: f64 = -120.0;
/// The running rate the shown minimum-phase auto-preamp is computed at: the highest one, so the
/// value does not change with the source. The daemon's applied value can differ slightly at lower
/// running rates.
pub const EQ_PREAMP_RATE: PcmRateHz = PcmRateHz::PCM_384000;
/// The rate the shown linear-phase auto-preamp is computed at: the base rate of
/// [`EQ_PREAMP_RATE`]'s family. The linear FIR's resolution in Hz is the same at every rate of a
/// family, so its realised peak (and the preamp) is essentially the one at [`EQ_PREAMP_RATE`],
/// while a linear compile costs about 40 ms here instead of about 300 ms.
pub const EQ_LINEAR_PREAMP_RATE: PcmRateHz = PcmRateHz::PCM_48000;

/// The rate the preview preamp of `phase` is computed at.
pub fn preamp_rate(phase: FilterPhase) -> PcmRateHz {
    match phase {
        FilterPhase::Minimum => EQ_PREAMP_RATE,
        FilterPhase::Linear => EQ_LINEAR_PREAMP_RATE,
    }
}

/// The response of one filter set on the grid.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqResponse {
    /// One curve per entry of `input.channel_positions`, in that order (a repeated label repeats).
    pub channels: Vec<EqChannelCurve>,
    /// No used filter names `channels`: every curve is the same.
    pub uniform: bool,
    /// Auto-preamp of this set at `preamp_rate_hz`, in dB (≤ 0; 0 when nothing boosts or the set is flat).
    pub preamp_db: f64,
    /// Key paths of filters left out of the curves and the preamp, e.g. `eq.presets.hd650.filters[3]`.
    pub skipped: Vec<String>,
}

/// One channel's curve of an [`EqResponse`].
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqChannelCurve {
    /// The channel position token.
    pub position: String,
    /// Analog prototype magnitude in dB at each grid frequency, preamp not included, floored at -120.
    pub magnitude_db: Vec<f64>,
}

/// A slot's part of the current selection.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqSlotPart {
    /// The preset the slot names.
    pub preset: String,
    /// That preset on its own.
    pub response: EqResponse,
}

/// What `GET /api/eq/presets/{name}/response` returns.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqPresetResponse {
    /// The grid, shared by every curve.
    pub freqs_hz: Vec<f64>,
    /// The running rate the preamp is computed at: [`preamp_rate`] of the configured phase.
    pub preamp_rate_hz: u32,
    /// The preset on its own: no slot or overlay context.
    pub response: EqResponse,
}

/// What `GET /api/eq/current` returns: the draft's slots.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqCurrentResponse {
    /// The grid, shared by every curve.
    pub freqs_hz: Vec<f64>,
    /// The running rate the preamps are computed at: [`preamp_rate`] of the configured phase.
    pub preamp_rate_hz: u32,
    /// `eq.enabled`: when false the daemon bypasses the EQ; the parts are still computed.
    pub enabled: bool,
    /// The primary slot's preset; `null` when off or naming a missing preset.
    pub primary: Option<EqSlotPart>,
    /// `null` when off, naming a missing preset, or ignored as a duplicate of the primary.
    pub overlay: Option<EqSlotPart>,
    /// Primary and overlay as one chain; `null` when both parts are `null`. With only one part it equals that part.
    pub combined: Option<EqResponse>,
}

/// What `GET /api/eq/layouts` returns: every graphic band layout
/// (`docs/processing/ParametricEq.md §10`), in canonical order.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqLayoutsResponse {
    pub layouts: Vec<EqLayout>,
}

/// One graphic band layout.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqLayout {
    /// The value written as `graphical`: a bare integer for numbered layouts, a string otherwise.
    pub layout: GraphicLayout,
    /// The layout's name: `"4"`, ..., `"31"`, `"10_winamp"`, `"6_spotify"`.
    pub name: String,
    /// The bands in ascending frequency.
    pub bands: Vec<EqLayoutBand>,
}

/// One band of a graphic layout; the gain is the preset's.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqLayoutBand {
    #[serde(rename = "type")]
    pub filter_type: EqFilterType,
    pub freq_hz: f64,
    pub q: f64,
}

/// Every graphic layout with its bands, for `GET /api/eq/layouts`.
pub fn layouts_response() -> EqLayoutsResponse {
    EqLayoutsResponse {
        layouts: GraphicLayout::ALL
            .iter()
            .map(|&layout| EqLayout {
                layout,
                name: layout.name().to_string(),
                bands: layout
                    .bands()
                    .iter()
                    .map(|b| EqLayoutBand {
                        filter_type: b.filter_type,
                        freq_hz: b.freq_hz,
                        q: b.q,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// The shared plot grid: `EQ_GRID_POINTS` frequencies, log-spaced, endpoints exact.
pub fn grid() -> Vec<f64> {
    let last = (EQ_GRID_POINTS - 1) as f64;
    let ratio = EQ_GRID_MAX_HZ / EQ_GRID_MIN_HZ;
    let mut g: Vec<f64> = (0..EQ_GRID_POINTS)
        .map(|i| EQ_GRID_MIN_HZ * ratio.powf(i as f64 / last))
        .collect();
    g[0] = EQ_GRID_MIN_HZ;
    g[EQ_GRID_POINTS - 1] = EQ_GRID_MAX_HZ;
    g
}

/// The filters of `preset` (named `name`) that the curves and the preamp use, and the key paths
/// of the ones left out.
pub fn usable(name: &str, preset: &EqPreset, positions: &[String]) -> (Vec<EqFilter>, Vec<String>) {
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    for (i, f) in preset.to_filters().into_iter().enumerate() {
        let unknown_channel = f.channels.iter().flatten().any(|c| !positions.contains(c));
        if i >= EQ_MAX_FILTERS_PER_PRESET || f.validate().is_err() || unknown_channel {
            skipped.push(format!("eq.presets.{name}.filters[{i}]"));
        } else {
            kept.push(f);
        }
    }
    (kept, skipped)
}

/// The response of `primary` followed by `overlay` (both already [`usable`]); `skipped` is carried
/// into the result.
pub fn response(
    positions: &[String],
    primary: &[EqFilter],
    overlay: Option<&[EqFilter]>,
    skipped: Vec<String>,
    phase: FilterPhase,
) -> EqResponse {
    let freqs = grid();
    let both = || primary.iter().chain(overlay.into_iter().flatten());
    let channels = positions
        .iter()
        .map(|position| {
            let magnitude_db = freqs
                .iter()
                .map(|&f| {
                    let mag = prototype_magnitude(primary, position, f)
                        * overlay.map_or(1.0, |o| prototype_magnitude(o, position, f));
                    (20.0 * mag.log10()).max(EQ_PLOT_FLOOR_DB)
                })
                .collect();
            EqChannelCurve {
                position: position.clone(),
                magnitude_db,
            }
        })
        .collect();
    let preamp_db = match CompiledEq::compile(
        primary,
        overlay,
        positions,
        preamp_rate(phase),
        PreampMode::Auto,
        phase,
    ) {
        Ok(Some(c)) => c.preamp_db(),
        Ok(None) => 0.0,
        Err(e) => {
            debug_assert!(false, "usable filters must compile: {e}");
            0.0
        }
    };
    EqResponse {
        channels,
        uniform: both().all(|f| f.channels.is_none()),
        preamp_db,
        skipped,
    }
}

/// The response of the preset `name` alone; `None` when the config has no such preset.
pub fn preset_response(
    config: &EqConfig,
    positions: &[String],
    name: &str,
) -> Option<EqPresetResponse> {
    let preset = config.presets.get(name)?;
    let (filters, skipped) = usable(name, preset, positions);
    Some(EqPresetResponse {
        freqs_hz: grid(),
        preamp_rate_hz: preamp_rate(config.phase()).get(),
        response: response(positions, &filters, None, skipped, config.phase()),
    })
}

/// What the slots of `config` select, whether or not the EQ is enabled.
pub fn current_response(config: &EqConfig, positions: &[String]) -> EqCurrentResponse {
    let selected = |slot| {
        let name = config.slot(slot)?;
        Some((name, config.presets.get(name)?))
    };
    let primary = selected(EqSlot::Primary);
    // The compiler drops an overlay equal to the primary: compare the raw lists.
    let overlay = selected(EqSlot::Overlay).filter(|(name, preset)| {
        primary.is_none_or(|(p_name, p_preset)| {
            *name != p_name && preset.to_filters() != p_preset.to_filters()
        })
    });
    let part = |(name, preset): (&str, &EqPreset)| {
        let (filters, skipped) = usable(name, preset, positions);
        (name.to_string(), filters, skipped)
    };
    let primary = primary.map(part);
    let overlay = overlay.map(part);
    let slot_part = |p: &(String, Vec<EqFilter>, Vec<String>)| EqSlotPart {
        preset: p.0.clone(),
        response: response(positions, &p.1, None, p.2.clone(), config.phase()),
    };
    let primary_part = primary.as_ref().map(slot_part);
    let overlay_part = overlay.as_ref().map(slot_part);
    let combined = match (&primary, &overlay) {
        (Some(p), Some(o)) => {
            let mut skipped = p.2.clone();
            skipped.extend(o.2.iter().cloned());
            // Lists that differ only in skipped filters are equal once skipped: the compiler then
            // drops the overlay, so the curve must too.
            let overlay = (o.1 != p.1).then_some(o.1.as_slice());
            Some(response(positions, &p.1, overlay, skipped, config.phase()))
        }
        _ => primary_part
            .as_ref()
            .or(overlay_part.as_ref())
            .map(|p| p.response.clone()),
    };
    EqCurrentResponse {
        freqs_hz: grid(),
        preamp_rate_hz: preamp_rate(config.phase()).get(),
        enabled: config.enabled(),
        primary: primary_part,
        overlay: overlay_part,
        combined,
    }
}

/// What `POST /api/eq/import` takes.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EqImportRequest {
    /// The APO config text (`docs/processing/ParametricEq.md §9`).
    pub text: String,
    /// The file's name when the text came from a file: the source of the suggested name and
    /// description. Absent for pasted text.
    #[serde(default)]
    pub file_name: Option<String>,
}

/// What `POST /api/eq/import` returns. A parse failure is data: the status is still 200.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqImportResponse {
    /// The parsed preset, `None` when `errors` is not empty. Its `description` is the one
    /// suggested by the file name, `None` for pasted text.
    pub preset: Option<EqPreset>,
    /// Suggested preset name from the file name, `None` for pasted text.
    pub name: Option<String>,
    /// Every `Preamp:` line of the file (dropped by the import; audigma's auto-preamp
    /// replaces it). Empty when `errors` is not empty.
    pub preamps: Vec<ApoPreamp>,
    /// Things that were accepted but changed or skipped. Empty when `errors` is not empty.
    pub notes: Vec<ApoLineNote>,
    /// Every line that cannot be imported, in file order. Empty on success.
    pub errors: Vec<ApoLineError>,
}

/// Parses `req.text` against the draft's channel `positions`.
pub fn import(req: &EqImportRequest, positions: &[String]) -> EqImportResponse {
    match apo::parse(&req.text, positions) {
        Ok(mut imported) => {
            imported.preset.description = req.file_name.as_deref().map(apo::suggested_description);
            EqImportResponse {
                preset: Some(imported.preset),
                name: req.file_name.as_deref().map(apo::suggested_name),
                preamps: imported.preamps,
                notes: imported.notes,
                errors: Vec::new(),
            }
        }
        Err(errors) => EqImportResponse {
            preset: None,
            name: None,
            preamps: Vec::new(),
            notes: Vec::new(),
            errors,
        },
    }
}

/// What `POST /api/eq/convert` takes.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EqConvertRequest {
    /// The preset to convert (`ParametricEq.md` §2 *Editing*).
    pub preset: EqPreset,
}

/// What `POST /api/eq/convert` returns.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EqConvertResponse {
    /// The parametric preset with the same sound: a graphical preset's compensated gains, rounded to
    /// 0.01 dB, with its band Qs.
    pub preset: EqPreset,
}

pub fn convert(req: &EqConvertRequest) -> EqConvertResponse {
    EqConvertResponse {
        preset: req.preset.to_parametric(),
    }
}

#[cfg(test)]
mod tests {
    use audigma_dsp::EqFilterType;
    use audigma_settings::EqFilterConfig;

    use super::*;

    fn pos(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    fn lr() -> Vec<String> {
        pos(&["FL", "FR"])
    }

    fn fc(t: EqFilterType, freq: f64, gain: Option<f64>, q: Option<f64>) -> EqFilterConfig {
        EqFilterConfig {
            filter_type: t,
            freq_hz: freq,
            gain_db: gain,
            q,
            channels: None,
        }
    }

    fn peak(freq: f64, gain: f64) -> EqFilterConfig {
        fc(EqFilterType::Peaking, freq, Some(gain), Some(1.0))
    }

    fn preset(filters: Vec<EqFilterConfig>) -> EqPreset {
        EqPreset {
            description: None,
            graphical: None,
            filters,
        }
    }

    fn config(
        presets: &[(&str, EqPreset)],
        primary: Option<&str>,
        overlay: Option<&str>,
    ) -> EqConfig {
        EqConfig {
            enabled: None,
            phase: None,
            primary: primary.map(str::to_string),
            overlay: overlay.map(str::to_string),
            presets: presets
                .iter()
                .map(|(n, p)| ((*n).to_string(), p.clone()))
                .collect(),
        }
    }

    fn of(p: &EqPreset, name: &str) -> EqResponse {
        let cfg = config(&[(name, p.clone())], None, None);
        preset_response(&cfg, &lr(), name).unwrap().response
    }

    fn curve<'a>(r: &'a EqResponse, position: &str) -> &'a [f64] {
        &r.channels
            .iter()
            .find(|c| c.position == position)
            .unwrap()
            .magnitude_db
    }

    #[test]
    fn grid_is_512_log_spaced_points_with_exact_ends() {
        let g = grid();
        assert_eq!(g.len(), 512);
        assert_eq!(g[0], 10.0);
        assert_eq!(g[511], 20_000.0);
        assert!(g.windows(2).all(|w| w[0] < w[1]));
        let ratio = g[1] / g[0];
        for w in g.windows(2) {
            assert!((w[1] / w[0] - ratio).abs() < 1e-9, "{w:?}");
        }
    }

    #[test]
    fn curve_equals_the_dsp_prototype_in_db() {
        let p = preset(vec![
            peak(1000.0, 6.0),
            fc(EqFilterType::LowShelf, 100.0, Some(-4.0), Some(0.7)),
        ]);
        let r = of(&p, "a");
        let filters = p.to_filters();
        let g = grid();
        for i in [0, 37, 200, 311, 450, 511] {
            let want = 20.0 * prototype_magnitude(&filters, "FL", g[i]).log10();
            assert!((curve(&r, "FL")[i] - want).abs() < 1e-12, "{i}");
            assert!((curve(&r, "FR")[i] - want).abs() < 1e-12, "{i}");
        }
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn a_notch_on_a_grid_frequency_is_floored_and_finite() {
        let g = grid();
        let r = of(
            &preset(vec![fc(EqFilterType::Notch, g[100], None, None)]),
            "n",
        );
        assert_eq!(curve(&r, "FL")[100], EQ_PLOT_FLOOR_DB);
        assert!(curve(&r, "FL").iter().all(|v| v.is_finite()));
        serde_json::to_string(&r).unwrap();
    }

    #[test]
    fn uniform_is_false_only_when_a_used_filter_names_channels() {
        let r = of(&preset(vec![peak(1000.0, 6.0)]), "a");
        assert!(r.uniform);
        assert_eq!(curve(&r, "FL"), curve(&r, "FR"));

        let mut f = peak(1000.0, 6.0);
        f.channels = Some(vec!["FL".into()]);
        let r = of(&preset(vec![f]), "a");
        assert!(!r.uniform);
        assert_ne!(curve(&r, "FL"), curve(&r, "FR"));
    }

    #[test]
    fn unusable_filters_are_skipped_with_their_paths() {
        let good = peak(1000.0, 6.0);
        let mut bad_channel = peak(2000.0, 3.0);
        bad_channel.channels = Some(vec!["RL".into()]);
        let mut filters = vec![good.clone(), peak(5.0, 3.0), bad_channel];
        while filters.len() < 32 {
            filters.push(good.clone());
        }
        filters.push(peak(3000.0, 9.0)); // index 32: one too many
        let r = of(&preset(filters), "p");
        assert_eq!(
            r.skipped,
            vec![
                "eq.presets.p.filters[1]",
                "eq.presets.p.filters[2]",
                "eq.presets.p.filters[32]"
            ]
        );
        // Same as the 30 remaining filters on their own.
        let mut rest = vec![good.clone()];
        rest.extend(std::iter::repeat_n(good, 29));
        let want = of(&preset(rest), "p");
        assert_eq!(curve(&r, "FL"), curve(&want, "FL"));
        assert_eq!(r.preamp_db, want.preamp_db);
    }

    #[test]
    fn preamp_follows_the_compiled_chain() {
        let p = preset(vec![peak(1000.0, 6.0)]);
        let r = of(&p, "a");
        let compiled = CompiledEq::compile(
            &p.to_filters(),
            None,
            &lr(),
            EQ_PREAMP_RATE,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap();
        assert_eq!(r.preamp_db, compiled.preamp_db());
        assert!((r.preamp_db + 6.0).abs() < 0.05, "{}", r.preamp_db);

        let cut = of(&preset(vec![peak(1000.0, -6.0)]), "c");
        assert_eq!(cut.preamp_db, 0.0);

        let empty = of(&preset(vec![]), "e");
        assert_eq!(empty.preamp_db, 0.0);
        assert!(curve(&empty, "FL").iter().all(|v| *v == 0.0));
        assert_eq!(empty.channels.len(), 2);
    }

    fn two_presets() -> [(&'static str, EqPreset); 2] {
        [
            ("a", preset(vec![peak(1000.0, 6.0)])),
            ("b", preset(vec![peak(100.0, 4.0), peak(5000.0, -3.0)])),
        ]
    }

    #[test]
    fn overlay_equal_by_name_is_ignored() {
        let cfg = config(&two_presets(), Some("a"), Some("a"));
        let c = current_response(&cfg, &lr());
        assert!(c.primary.is_some());
        assert!(c.overlay.is_none());
        let combined = c.combined.unwrap();
        let primary = c.primary.unwrap().response;
        assert_eq!(curve(&combined, "FL"), curve(&primary, "FL"));
        assert_eq!(combined.preamp_db, primary.preamp_db);
    }

    #[test]
    fn overlay_equal_by_filters_is_ignored() {
        let same = preset(vec![peak(1000.0, 6.0)]);
        let cfg = config(
            &[("a", same.clone()), ("copy", same)],
            Some("a"),
            Some("copy"),
        );
        let c = current_response(&cfg, &lr());
        assert!(c.overlay.is_none());
        assert_eq!(
            c.combined.unwrap().preamp_db,
            c.primary.unwrap().response.preamp_db
        );
    }

    #[test]
    fn overlay_alone_is_kept_and_is_the_combined() {
        let cfg = config(&two_presets(), None, Some("b"));
        let c = current_response(&cfg, &lr());
        assert!(c.primary.is_none());
        let overlay = c.overlay.unwrap();
        assert_eq!(overlay.preset, "b");
        let combined = c.combined.unwrap();
        assert_eq!(curve(&combined, "FR"), curve(&overlay.response, "FR"));
        assert_eq!(combined.preamp_db, overlay.response.preamp_db);
    }

    #[test]
    fn linear_phase_keeps_the_prototype_curve_and_takes_the_preamp_from_the_fir() {
        let presets = [("a", preset(vec![peak(1000.0, 6.0)]))];
        let minimum = config(&presets, Some("a"), None);
        let mut linear = minimum.clone();
        linear.phase = Some(audigma_dsp::FilterPhase::Linear);
        let (m, l) = (
            current_response(&minimum, &lr()),
            current_response(&linear, &lr()),
        );
        let (m, l) = (m.combined.unwrap(), l.combined.unwrap());
        // The plotted curve is the prototype in both modes.
        assert_eq!(curve(&m, "FL"), curve(&l, "FL"));
        let want = CompiledEq::compile(
            &presets[0].1.to_filters(),
            None,
            &lr(),
            EQ_LINEAR_PREAMP_RATE,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Linear,
        )
        .unwrap()
        .unwrap()
        .preamp_db();
        assert_eq!(l.preamp_db, want);
        assert_eq!(current_response(&linear, &lr()).preamp_rate_hz, 48_000);
        assert_eq!(current_response(&minimum, &lr()).preamp_rate_hz, 384_000);
        assert!((l.preamp_db + 6.0).abs() < 0.3, "{}", l.preamp_db);
    }

    #[test]
    fn combined_is_the_sum_of_both_parts() {
        let presets = two_presets();
        let cfg = config(&presets, Some("a"), Some("b"));
        let c = current_response(&cfg, &lr());
        let (a, b) = (c.primary.unwrap().response, c.overlay.unwrap().response);
        let combined = c.combined.unwrap();
        for i in 0..EQ_GRID_POINTS {
            let sum = curve(&a, "FL")[i] + curve(&b, "FL")[i];
            assert!((curve(&combined, "FL")[i] - sum).abs() < 1e-9, "{i}");
        }
        let both = presets[0].1.to_filters();
        let overlay = presets[1].1.to_filters();
        let want = CompiledEq::compile(
            &both,
            Some(&overlay),
            &lr(),
            EQ_PREAMP_RATE,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap()
        .preamp_db();
        assert_eq!(combined.preamp_db, want);
    }

    #[test]
    fn empty_and_dangling_slots_give_no_parts() {
        let cfg = config(&two_presets(), None, None);
        let c = current_response(&cfg, &lr());
        assert!(c.primary.is_none() && c.overlay.is_none() && c.combined.is_none());

        let cfg = config(&two_presets(), Some("missing"), Some("off"));
        let c = current_response(&cfg, &lr());
        assert!(c.primary.is_none() && c.overlay.is_none() && c.combined.is_none());

        let cfg = config(&two_presets(), Some("missing"), Some("b"));
        let c = current_response(&cfg, &lr());
        assert!(c.primary.is_none());
        assert!(c.overlay.is_some());
    }

    #[test]
    fn disabled_eq_still_has_its_parts() {
        let mut cfg = config(&two_presets(), Some("a"), Some("b"));
        cfg.enabled = Some(false);
        let c = current_response(&cfg, &lr());
        assert!(!c.enabled);
        assert!(c.primary.is_some() && c.overlay.is_some() && c.combined.is_some());
        assert_eq!(c.preamp_rate_hz, 384_000);
        assert_eq!(c.freqs_hz.len(), 512);
    }

    #[test]
    fn an_overlay_equal_once_skipped_is_left_out_of_the_combined() {
        let a = preset(vec![peak(1000.0, 6.0)]);
        let b = preset(vec![peak(1000.0, 6.0), peak(5.0, 3.0)]);
        let cfg = config(&[("a", a), ("b", b)], Some("a"), Some("b"));
        let c = current_response(&cfg, &lr());
        assert!(c.overlay.is_some());
        let combined = c.combined.unwrap();
        let primary = c.primary.unwrap().response;
        assert_eq!(curve(&combined, "FL"), curve(&primary, "FL"));
        assert_eq!(combined.preamp_db, primary.preamp_db);
        assert_eq!(combined.skipped, vec!["eq.presets.b.filters[1]"]);
    }

    #[test]
    fn an_unknown_preset_has_no_response() {
        let cfg = config(&two_presets(), None, None);
        assert!(preset_response(&cfg, &lr(), "zzz").is_none());
    }
}
