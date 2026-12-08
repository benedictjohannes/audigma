//! The stereo-crossfeed pieces shared by `config explain`, `convert`, `play` and `set`
//! (`audigma_dsp::crossfeed`): the `--crossfeed` / `set crossfeed` choice, the settings handed to
//! the engine and the report line and JSON object (`docs/processing/Crossfeed.md` §8, `Design.md §7`).

use audigma_dsp::{CROSSFEED_MIN_RATE_HZ, Crossfeed, CrossfeedParams, CrossfeedVariant, PcmRateHz};
use audigma_settings::{CrossfeedConfig, Settings};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};

/// `off`, `on`, `bauer` or `meier`: what `--crossfeed` and `audigma set crossfeed` take.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossfeedChoice {
    /// Switch the stage off.
    Off,
    /// Switch it on with the configured variant.
    On,
    /// Switch it on with the Bauer variant.
    Bauer,
    /// Switch it on with the Meier variant.
    Meier,
}

impl CrossfeedChoice {
    /// `(enabled, variant)` as [`Settings::set_crossfeed`] takes it: `on` and `off` leave the
    /// variant as configured.
    pub fn edit(self) -> (bool, Option<CrossfeedVariant>) {
        match self {
            Self::Off => (false, None),
            Self::On => (true, None),
            Self::Bauer => (true, Some(CrossfeedVariant::Bauer)),
            Self::Meier => (true, Some(CrossfeedVariant::Meier)),
        }
    }
}

/// `--crossfeed`: override `[crossfeed]` for one offline run.
#[derive(Args, Debug, Default)]
pub struct CrossfeedArgs {
    /// Stereo crossfeed: `off`, `on` (the configured variant), `bauer` or `meier` (switch it on
    /// with that variant); overrides `[crossfeed]`
    #[arg(long = "crossfeed", value_name = "off|on|bauer|meier")]
    pub crossfeed: Option<CrossfeedChoice>,
}

impl CrossfeedArgs {
    /// Writes the flag into `[crossfeed]`; cutoff and feed overrides of the configuration stay.
    /// Validation is the caller's, after every other override.
    pub fn apply(&self, settings: &mut Settings) {
        if let Some(choice) = self.crossfeed {
            let (enabled, variant) = choice.edit();
            settings.set_crossfeed(enabled, variant);
        }
    }
}

/// The variant as the configuration spells it.
pub(crate) fn variant_name(variant: CrossfeedVariant) -> &'static str {
    match variant {
        CrossfeedVariant::Bauer => "bauer",
        CrossfeedVariant::Meier => "meier",
    }
}

/// The variant as the tray and the human reports capitalise it.
pub(crate) fn variant_label(variant: CrossfeedVariant) -> &'static str {
    match variant {
        CrossfeedVariant::Bauer => "Bauer",
        CrossfeedVariant::Meier => "Meier",
    }
}

/// An enabled crossfeed stage as a report shows it: the resolved parameters, which of them are
/// the variant's defaults, and the realised preamp at the rate the stage runs at.
pub struct CrossfeedReport {
    pub params: CrossfeedParams,
    pub cutoff_is_default: bool,
    pub feed_is_default: bool,
    /// The decimated input rate the stage runs at
    /// (`audigma_engine::PipelineTopology::baseband_rate`).
    pub rate: PcmRateHz,
    /// `None` when `rate` is below the lowest rate the stage supports (the engine refuses it).
    pub preamp_db: Option<f64>,
}

impl CrossfeedReport {
    /// `None` when `[crossfeed]` is off.
    pub fn new(config: Option<&CrossfeedConfig>, rate: PcmRateHz) -> Option<Self> {
        let config = config.filter(|c| c.enabled)?;
        let params = config.params();
        Some(Self {
            params,
            cutoff_is_default: config.cutoff_hz.is_none(),
            feed_is_default: config.feed_db.is_none(),
            rate,
            preamp_db: (rate.get() >= CROSSFEED_MIN_RATE_HZ)
                .then(|| Crossfeed::realise(&params, rate).preamp_db()),
        })
    }

    /// The report line, in the layout of the other stage lines.
    pub fn line(&self) -> String {
        let default = |is_default: bool| if is_default { " (default)" } else { "" };
        let preamp = self.preamp_db.map_or_else(
            || format!("not available below {CROSSFEED_MIN_RATE_HZ} Hz"),
            |db| format!("preamp {db:.2} dB"),
        );
        format!(
            "Crossfeed:     {}, cutoff {} Hz{}, feed {} dB{}, {preamp} at {} Hz",
            variant_label(self.params.variant),
            self.params.cutoff_hz,
            default(self.cutoff_is_default),
            self.params.feed_db,
            default(self.feed_is_default),
            self.rate.get()
        )
    }

    pub fn json(&self) -> Value {
        json!({
            "enabled": true,
            "variant": variant_name(self.params.variant),
            "cutoff_hz": self.params.cutoff_hz,
            "cutoff_is_default": self.cutoff_is_default,
            "feed_db": self.params.feed_db,
            "feed_is_default": self.feed_is_default,
            "running_rate_hz": self.rate.get(),
            "preamp_db": self.preamp_db,
        })
    }
}

/// The text line of a report: the block, or `Crossfeed:     off`.
pub fn report_line(report: Option<&CrossfeedReport>) -> String {
    report.map_or_else(|| "Crossfeed:     off".to_string(), CrossfeedReport::line)
}

/// The JSON object of a report: the block, or `{"enabled": false}`.
pub fn report_json(report: Option<&CrossfeedReport>) -> Value {
    report.map_or_else(|| json!({"enabled": false}), CrossfeedReport::json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(body: &str) -> CrossfeedConfig {
        toml::from_str(body).unwrap()
    }

    #[test]
    fn the_choices_edit_enabled_and_the_variant() {
        let mut s = Settings::from_toml_str(
            "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n[crossfeed]\nvariant = \"meier\"\nfeed_db = 6\n",
        )
        .unwrap();
        let run = |s: &mut Settings, choice| {
            CrossfeedArgs {
                crossfeed: Some(choice),
            }
            .apply(s);
            s.crossfeed()
        };
        assert_eq!(
            run(&mut s, CrossfeedChoice::On),
            Some(CrossfeedParams::meier(650.0, 6.0))
        );
        assert_eq!(run(&mut s, CrossfeedChoice::Off), None);
        assert_eq!(
            run(&mut s, CrossfeedChoice::Bauer),
            Some(CrossfeedParams::bauer(700.0, 6.0))
        );
        CrossfeedArgs::default().apply(&mut s);
        assert!(s.crossfeed().is_some());
    }

    #[test]
    fn the_line_marks_defaults_and_reports_the_preamp() {
        let c = config("enabled = true\ncutoff_hz = 500");
        let r = CrossfeedReport::new(Some(&c), PcmRateHz::PCM_48000).unwrap();
        let line = r.line();
        assert!(
            line.starts_with("Crossfeed:     Bauer, cutoff 500 Hz, feed 4.5 dB (default), preamp "),
            "{line}"
        );
        assert!(line.ends_with(" dB at 48000 Hz"), "{line}");
        assert!(r.preamp_db.unwrap() <= 0.0);
        let json = r.json();
        assert_eq!(json["cutoff_is_default"], false);
        assert_eq!(json["feed_is_default"], true);
        assert_eq!(json["variant"], "bauer");
    }

    #[test]
    fn off_has_no_block() {
        let c = config("enabled = false");
        assert!(CrossfeedReport::new(Some(&c), PcmRateHz::PCM_48000).is_none());
        assert!(CrossfeedReport::new(None, PcmRateHz::PCM_48000).is_none());
        assert_eq!(report_line(None), "Crossfeed:     off");
        assert_eq!(report_json(None), json!({"enabled": false}));
    }
}
