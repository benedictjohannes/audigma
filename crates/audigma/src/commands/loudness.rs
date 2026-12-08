//! The loudness-compensation pieces shared by `config explain`, `play` and `convert`
//! (`Design.md §6`, `docs/processing/Loudness.md §8`): the settings handed to the engine and the
//! report lines and JSON objects.

use audigma_dsp::loudness::{LoudnessParams, MAX_BOOST_DB, peak_boost_db, solve};
use audigma_dsp::{DEFAULT_SOFTWARE_MIN_DB, VolumeLevel};
use audigma_engine::LoudnessSettings;
use audigma_settings::{Settings, VolumeControlMode};
use serde_json::{Value, json};

/// Mixer range assumed for the example dB of a percent reference under hardware volume.
const EXAMPLE_MIXER_MIN_DB: f64 = -50.0;

/// Listening levels, dB below the reference, at which `config explain` reports the peak boost.
const EXPLAIN_LEVELS_DB: [f64; 4] = [10.0, 20.0, 30.0, 40.0];

/// The `[loudness]` section as the engine takes it.
pub fn engine_settings(settings: &Settings) -> LoudnessSettings {
    let l = settings.loudness();
    LoudnessSettings {
        enabled: l.enabled,
        reference: l.reference,
        strength: l.strength,
        cap_db: l.cap_db,
    }
}

/// The reference as the user wrote it: `70%` or `-18 dB`.
pub(crate) fn reference_given(reference: VolumeLevel) -> String {
    match reference {
        VolumeLevel::Percent(p) => format!("{p}%"),
        VolumeLevel::Db(db) => format!("{db} dB"),
    }
}

/// Realised peak boost at `level_db` relative to the reference, dB.
fn peak_boost_at(s: &LoudnessSettings, level_db: f64) -> f64 {
    peak_boost_db(&solve(&LoudnessParams {
        level_db,
        strength: s.strength,
        cap_db: s.cap_db,
    }))
}

/// The loudness block of `config explain`.
pub struct ExplainLoudness {
    settings: LoudnessSettings,
    volume_control: VolumeControlMode,
}

impl ExplainLoudness {
    /// `None` when `[loudness]` is off.
    pub fn new(settings: &Settings) -> Option<Self> {
        let s = engine_settings(settings);
        s.enabled.then(|| Self {
            settings: s,
            volume_control: settings
                .output
                .as_ref()
                .map(|o| o.volume_control())
                .unwrap_or_default(),
        })
    }

    /// The reference in dB and what that value rests on. With a hardware mixer the percent
    /// curve depends on the DAC's range, known only at runtime, so a -50 dB mixer is the example.
    fn reference_db(&self) -> (f64, &'static str) {
        let hardware = matches!(
            self.volume_control,
            VolumeControlMode::Hardware | VolumeControlMode::HardwareSoftwareFallback
        );
        match self.settings.reference {
            VolumeLevel::Db(db) => (db, "as given"),
            p @ VolumeLevel::Percent(_) if hardware => (
                p.to_db(EXAMPLE_MIXER_MIN_DB),
                "example for a -50 dB mixer range; at runtime it follows the DAC's mixer range",
            ),
            p @ VolumeLevel::Percent(_) => {
                (p.to_db(DEFAULT_SOFTWARE_MIN_DB), "software volume curve")
            }
        }
    }

    pub fn lines(&self) -> Vec<String> {
        let s = &self.settings;
        let (ref_db, basis) = self.reference_db();
        let mut lines = vec![
            format!(
                "Loudness:      on, strength {}%, max boost {} dB (curve maximum {MAX_BOOST_DB} dB)",
                s.strength * 100.0,
                s.cap_db
            ),
            format!(
                "Loudness Ref:  {} = {ref_db:.2} dB ({basis})",
                reference_given(s.reference)
            ),
        ];
        let peaks: Vec<String> = EXPLAIN_LEVELS_DB
            .iter()
            .map(|d| format!("{:+.1} dB at {d} dB below", peak_boost_at(s, -d)))
            .collect();
        lines.push(format!("Loudness Peak: {}", peaks.join(", ")));
        lines
    }

    pub fn json(&self) -> Value {
        let s = &self.settings;
        let (ref_db, basis) = self.reference_db();
        let reference = match s.reference {
            VolumeLevel::Percent(p) => json!(format!("{p}%")),
            VolumeLevel::Db(db) => json!(db),
        };
        let peaks: Vec<Value> = EXPLAIN_LEVELS_DB
            .iter()
            .map(|d| json!({"below_reference_db": d, "peak_boost_db": peak_boost_at(s, -d)}))
            .collect();
        json!({
            "enabled": true,
            "reference_volume": reference,
            "reference_db": ref_db,
            "reference_db_basis": basis,
            "strength_percent": s.strength * 100.0,
            "max_boost_db": s.cap_db,
            "curve_max_boost_db": MAX_BOOST_DB,
            "peak_boost_db": peaks,
        })
    }
}

/// `config explain` text for the section: the block, or `Loudness: off`.
pub fn explain_lines(explain: Option<&ExplainLoudness>) -> Vec<String> {
    explain.map_or_else(
        || vec!["Loudness:      off".to_string()],
        ExplainLoudness::lines,
    )
}

/// What `play` applies for `volume_db` (0 without `-v`): the static level below the reference on
/// the software curve (the offline volume curve) and the boost it brings.
pub struct OfflineLoudness {
    pub reference_db: f64,
    pub level_db: f64,
    pub peak_boost_db: f64,
}

impl OfflineLoudness {
    pub fn new(settings: &LoudnessSettings, volume_db: f64) -> Self {
        let reference_db = settings.reference.to_db(DEFAULT_SOFTWARE_MIN_DB);
        let level_db = volume_db - reference_db;
        Self {
            reference_db,
            level_db,
            peak_boost_db: if level_db < 0.0 {
                peak_boost_at(settings, level_db)
            } else {
                0.0
            },
        }
    }

    /// The banner line.
    pub fn line(&self) -> String {
        if self.level_db < 0.0 {
            format!(
                "Loudness:      on, ref {:.1} dB, level {:.1} dB, boost {:+.1} dB",
                self.reference_db, self.level_db, self.peak_boost_db
            )
        } else {
            format!(
                "Loudness:      not applied (volume at or above the {:.1} dB reference)",
                self.reference_db
            )
        }
    }
}

/// The `convert` report line when `[loudness]` is enabled: offline conversion has no listening
/// volume, so the stage never runs.
pub const CONVERT_NOT_APPLIED: &str = "Loudness:      not applied (no listening volume offline)";

/// The `loudness` key of the `convert` JSON report.
pub fn convert_json(enabled: bool) -> Value {
    json!({"enabled": enabled, "applied": false})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(reference: VolumeLevel) -> LoudnessSettings {
        LoudnessSettings {
            enabled: true,
            reference,
            strength: 1.0,
            cap_db: MAX_BOOST_DB,
        }
    }

    #[test]
    fn offline_applies_below_the_reference_only() {
        let s = on(VolumeLevel::Db(-10.0));
        let applied = OfflineLoudness::new(&s, -30.0);
        assert_eq!(applied.level_db, -20.0);
        assert!(applied.peak_boost_db > 0.0);
        assert!(applied.line().contains("level -20.0 dB, boost +"));
        let at = OfflineLoudness::new(&s, 0.0);
        assert_eq!(at.peak_boost_db, 0.0);
        assert!(at.line().contains("not applied"));
    }
}
