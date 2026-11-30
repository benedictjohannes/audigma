//! The EQ pieces shared by `config explain`, `convert` and `play`: the offline slot overrides
//! (`--eq`, `--eq-overlay`) and the EQ report (text lines and the JSON `eq` object).

use audigma_dsp::EqSlot;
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

/// The `eq` object of the JSON reports (the caller writes `null` when there is no chain).
pub fn eq_json(eq: &EqExplain) -> serde_json::Value {
    json!({
        "running_rate_hz": eq.running_rate.get(),
        "primary": eq.primary,
        "overlay": eq.overlay,
        "peak_gain_db": eq.peak_gain_db,
        "preamp_db": eq.preamp_db,
        "warnings": eq.clamped.iter().map(|w| json!({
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
    let slots: Vec<String> = [("primary", &eq.primary), ("overlay", &eq.overlay)]
        .into_iter()
        .filter_map(|(slot, name)| Some(format!("{slot} {}", name.as_deref()?)))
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
    lines.extend(eq.clamped.iter().map(|w| format!("warning: {w}")));
    lines
}
