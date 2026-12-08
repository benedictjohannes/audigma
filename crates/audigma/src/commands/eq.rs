//! The EQ pieces shared by `config explain`, `convert` and `play`: the offline slot overrides
//! (`--eq`, `--eq-overlay`) and the EQ report (text lines and the JSON `eq` object).

use audigma_dsp::{EqSlot, FilterPhase};
use audigma_engine::OfflinePipeline;
use audigma_settings::{EQ_SLOT_OFF, EqExplain, Settings};
use clap::Args;
use serde_json::json;

use crate::error::CliError;

/// `--eq` / `--eq-overlay`: override the `eq.primary` / `eq.overlay` slots of the configuration.
#[derive(Args, Debug, Default)]
pub struct EqArgs {
    /// EQ preset for the primary slot (a name under [eq.presets]), or `off`; overrides `eq.primary`
    #[arg(long = "eq", value_name = "PRESET|off")]
    pub eq: Option<String>,

    /// EQ preset for the overlay slot, or `off`; overrides `eq.overlay`
    #[arg(long = "eq-overlay", value_name = "PRESET|off")]
    pub eq_overlay: Option<String>,
}

impl EqArgs {
    /// Writes the given flags into their slots (`off` turns a slot off). Validation is the
    /// caller's: [`validate_offline`] after every other override.
    pub fn apply(&self, settings: &mut Settings) {
        for (slot, value) in [
            (EqSlot::Primary, &self.eq),
            (EqSlot::Overlay, &self.eq_overlay),
        ] {
            if let Some(name) = value {
                let preset = (name != EQ_SLOT_OFF).then(|| name.clone());
                settings.set_eq_slot(slot, preset);
            }
        }
    }
}

/// Validates the settings an offline command runs, before any input or output file is opened:
/// the whole configuration, then the EQ selection against the offline channels (`FL`/`FR`).
/// An unknown preset or a `channels` token offline cannot run is refused with its key path.
pub fn validate_offline(settings: &Settings) -> Result<(), CliError> {
    settings.validate()?;
    OfflinePipeline::check_eq(settings)?;
    Ok(())
}

/// The config spelling of an EQ phase (`[eq] phase`).
pub fn phase_name(phase: FilterPhase) -> &'static str {
    match phase {
        FilterPhase::Minimum => "minimum",
        FilterPhase::Linear => "linear",
    }
}

/// The `eq` object of the JSON reports (the caller writes `null` when there is no chain).
pub fn eq_json(eq: &EqExplain) -> serde_json::Value {
    json!({
        "running_rate_hz": eq.running_rate.get(),
        "primary": eq.primary,
        "primary_graphical": eq.primary_graphical,
        "overlay": eq.overlay,
        "overlay_graphical": eq.overlay_graphical,
        "peak_gain_db": eq.peak_gain_db,
        "preamp_db": eq.preamp_db,
        "phase": phase_name(eq.phase),
        "warnings": eq.warnings.iter().map(|w| json!({
            "path": w.path,
            "message": w.message,
        })).collect::<Vec<_>>(),
    })
}

/// The EQ lines of the text reports (`EQ:            none` when there is no chain).
pub fn eq_lines(eq: Option<&EqExplain>) -> Vec<String> {
    let Some(eq) = eq else {
        return vec!["EQ:            none".to_string()];
    };
    let slots: Vec<String> = [
        ("primary", &eq.primary, eq.primary_graphical),
        ("overlay", &eq.overlay, eq.overlay_graphical),
    ]
    .into_iter()
    .filter_map(|(slot, name, layout)| {
        let name = name.as_deref()?;
        Some(match layout {
            Some(layout) => format!("{slot} {name} (graphical {layout})"),
            None => format!("{slot} {name}"),
        })
    })
    .collect();
    let mut lines = vec![
        format!(
            "EQ:            {} at {} Hz",
            slots.join(", "),
            eq.running_rate.get()
        ),
        format!(
            "EQ Gain:       peak {:+.2} dB, auto-preamp {:+.2} dB",
            eq.peak_gain_db, eq.preamp_db
        ),
    ];
    lines.push(format!("EQ Phase:      {}", phase_name(eq.phase)));
    lines.extend(eq.warnings.iter().map(|w| format!("warning: {w}")));
    lines
}

#[cfg(test)]
mod tests {
    use audigma_dsp::{GraphicLayout, PcmRateHz};

    use super::*;

    fn explain(
        primary_graphical: Option<GraphicLayout>,
        overlay_graphical: Option<GraphicLayout>,
        overlay: Option<&str>,
    ) -> EqExplain {
        EqExplain {
            running_rate: PcmRateHz::PCM_48000,
            primary: Some("hd650".to_string()),
            primary_graphical,
            overlay: overlay.map(str::to_string),
            overlay_graphical,
            peak_gain_db: 3.0,
            preamp_db: -3.0,
            phase: FilterPhase::Minimum,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn the_text_report_prints_the_layout_beside_the_preset_name() {
        let e = explain(
            Some(GraphicLayout::Iso10),
            Some(GraphicLayout::Winamp10),
            Some("air"),
        );
        assert_eq!(
            eq_lines(Some(&e))[0],
            "EQ:            primary hd650 (graphical 10), overlay air (graphical 10_winamp) at 48000 Hz"
        );
        let parametric = explain(None, None, Some("air"));
        assert_eq!(
            eq_lines(Some(&parametric))[0],
            "EQ:            primary hd650, overlay air at 48000 Hz"
        );
    }

    #[test]
    fn the_json_report_carries_the_layouts_as_serialised_or_null() {
        let e = explain(
            Some(GraphicLayout::Iso10),
            Some(GraphicLayout::Winamp10),
            Some("air"),
        );
        let json = eq_json(&e);
        assert_eq!(json["primary_graphical"], serde_json::json!(10));
        assert_eq!(json["overlay_graphical"], serde_json::json!("10_winamp"));
        let off = eq_json(&explain(None, None, None));
        assert_eq!(off["primary_graphical"], serde_json::Value::Null);
        assert_eq!(off["overlay_graphical"], serde_json::Value::Null);
    }
}
