//! Platform-neutral tray model: what the tray shows and offers, independent of the host
//! protocol (`Design.md` §7 `[runtime] systray`).

use audigma_dsp::{CrossfeedVariant, DsdBitRateHz, EqSlot, VolumeLevel};
use audigma_engine::{
    ConfigState, DaemonOutputFormat, DaemonState, DaemonTelemetry, DaemonVolumeMode, PauseReason,
};
use audigma_settings::Settings;

use crate::commands::loudness::reference_given;

/// An action the user can trigger from the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    Pause,
    Resume,
    Mute,
    Unmute,
    Stop,
    /// Open the web configurator on the running configuration.
    Configure,
    /// Write the running configuration to the daemon's config file.
    SaveConfig,
    /// Write the running configuration over a config file that changed on disk.
    OverwriteConfig,
    /// Apply the config file that changed on disk, replacing the running configuration.
    ReloadConfig,
    /// Select a preset for an EQ slot (`None`: off); applied live, not saved.
    SetEq {
        slot: EqSlot,
        preset: Option<String>,
    },
    /// Switch loudness compensation on or off; applied live, not saved.
    SetLoudness(bool),
    /// Make the current volume the loudness reference; applied live, not saved.
    SetLoudnessReferenceCurrent,
    /// Switch the crossfeed on or off, and set its variant when one is given; applied live,
    /// not saved.
    SetCrossfeed {
        enabled: bool,
        variant: Option<CrossfeedVariant>,
    },
    /// Select the convolution preset (`None`: off); applied by a rebuild (a short gap), not saved.
    SetConvolution {
        preset: Option<String>,
    },
}

/// One entry of the neutral tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    /// Read-only, disabled status line.
    Status(String),
    Separator,
    Action {
        label: String,
        action: TrayAction,
        enabled: bool,
    },
    /// A nested menu.
    SubMenu {
        label: String,
        entries: Vec<MenuEntry>,
        enabled: bool,
    },
    /// Mutually exclusive choices; `selected` indexes `options`.
    Radio {
        options: Vec<RadioOption>,
        selected: usize,
        enabled: bool,
    },
}

/// One choice of a [`MenuEntry::Radio`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioOption {
    pub label: String,
    pub action: TrayAction,
}

/// The EQ presets and selection the tray offers, read from the running configuration when the
/// menu opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EqMenu {
    pub enabled: bool,
    /// `(name, label)` in name order; the label is the description when set, else the name.
    pub presets: Vec<(String, String)>,
    pub primary: Option<String>,
    pub overlay: Option<String>,
}

impl EqMenu {
    pub fn from_settings(settings: &Settings) -> Self {
        let eq = settings.eq_config();
        Self {
            enabled: eq.enabled(),
            presets: eq
                .presets
                .iter()
                .map(|(name, preset)| {
                    let label = preset.description.as_deref().unwrap_or(name);
                    (name.clone(), label.to_string())
                })
                .collect(),
            primary: eq.slot(EqSlot::Primary).map(str::to_string),
            overlay: eq.slot(EqSlot::Overlay).map(str::to_string),
        }
    }

    /// Records a choice made in the menu before the daemon applied it, so the radio shows it at once.
    pub fn select(&mut self, slot: EqSlot, preset: Option<String>) {
        match slot {
            EqSlot::Primary => self.primary = preset,
            EqSlot::Overlay => self.overlay = preset,
        }
    }

    fn selected(&self, slot: EqSlot) -> Option<&str> {
        match slot {
            EqSlot::Primary => self.primary.as_deref(),
            EqSlot::Overlay => self.overlay.as_deref(),
        }
    }

    /// The submenu for `slot`: one radio of `Off` and every preset.
    fn submenu(&self, slot: EqSlot, enabled: bool) -> MenuEntry {
        let choice = |preset: Option<String>| TrayAction::SetEq { slot, preset };
        let mut options = vec![RadioOption {
            label: "Off".into(),
            action: choice(None),
        }];
        options.extend(self.presets.iter().map(|(name, label)| RadioOption {
            label: label.clone(),
            action: choice(Some(name.clone())),
        }));
        // A name that is not a listed preset cannot happen after validation: show `Off`.
        let index = self
            .selected(slot)
            .and_then(|name| self.presets.iter().position(|(n, _)| n == name));
        let selected = index.map_or(0, |i| i + 1);
        let current = index.map_or("Off", |i| self.presets[i].1.as_str());

        let mut label = match slot {
            EqSlot::Primary => format!("EQ: {current}"),
            EqSlot::Overlay => format!("EQ overlay: {current}"),
        };
        if !self.enabled {
            label.push_str(" (disabled)");
        }
        // The overlay is skipped when it repeats the primary preset; compare names, as two
        // presets may share a description.
        if slot == EqSlot::Overlay && self.primary.is_some() && self.primary == self.overlay {
            label.push_str(" (inactive)");
        }
        MenuEntry::SubMenu {
            label,
            entries: vec![MenuEntry::Radio {
                options,
                selected,
                enabled,
            }],
            enabled,
        }
    }
}

/// The loudness switch and reference the tray offers, read from the running configuration when
/// the menu opens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessMenu {
    pub enabled: bool,
    /// The reference as stored (`audigma_settings::ReferenceVolume`).
    pub reference: VolumeLevel,
}

impl LoudnessMenu {
    pub fn from_settings(settings: &Settings) -> Self {
        let loudness = settings.loudness();
        Self {
            enabled: loudness.enabled,
            reference: loudness.reference,
        }
    }

    /// The *Loudness* submenu: *Enable* while off; *Disable* and *Set current volume as
    /// reference* while on.
    fn submenu(&self, enabled: bool) -> MenuEntry {
        let action = |label: &str, action: TrayAction| MenuEntry::Action {
            label: label.into(),
            action,
            enabled,
        };
        let (label, entries) = if self.enabled {
            (
                format!("Loudness (on, ref {})", reference_given(self.reference)),
                vec![
                    action("Disable", TrayAction::SetLoudness(false)),
                    action(
                        "Set current volume as reference",
                        TrayAction::SetLoudnessReferenceCurrent,
                    ),
                ],
            )
        } else {
            (
                "Loudness (off)".to_string(),
                vec![action("Enable", TrayAction::SetLoudness(true))],
            )
        };
        MenuEntry::SubMenu {
            label,
            entries,
            enabled,
        }
    }
}

/// The convolution presets and selection the tray offers, read from the running configuration
/// when the menu opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConvolutionMenu {
    pub enabled: bool,
    /// `(name, label)` in name order; the label is the description when set, else the name.
    pub presets: Vec<(String, String)>,
    /// The selected preset; `None` is off.
    pub selected: Option<String>,
}

impl ConvolutionMenu {
    pub fn from_settings(settings: &Settings) -> Self {
        let convolution = settings.convolution_config();
        Self {
            enabled: convolution.enabled(),
            presets: convolution
                .presets
                .iter()
                .map(|(name, preset)| {
                    let label = preset.description.as_deref().unwrap_or(name);
                    (name.clone(), label.to_string())
                })
                .collect(),
            selected: convolution.selected_name().map(str::to_string),
        }
    }

    /// Records a choice made in the menu before the daemon applied it, so the radio shows it at once.
    pub fn select(&mut self, preset: Option<String>) {
        self.selected = preset;
    }

    /// The *Convolution* submenu: one radio of *Off* and every preset, its label showing the
    /// selection.
    fn submenu(&self, enabled: bool) -> MenuEntry {
        let choice = |preset: Option<String>| TrayAction::SetConvolution { preset };
        let mut options = vec![RadioOption {
            label: "Off".into(),
            action: choice(None),
        }];
        options.extend(self.presets.iter().map(|(name, label)| RadioOption {
            label: label.clone(),
            action: choice(Some(name.clone())),
        }));
        // A name that is not a listed preset cannot happen after validation: show `Off`.
        let index = self
            .selected
            .as_deref()
            .and_then(|name| self.presets.iter().position(|(n, _)| n == name));
        let selected = index.map_or(0, |i| i + 1);
        let current = index.map_or("Off", |i| self.presets[i].1.as_str());
        let mut label = format!("Convolution: {current}");
        if !self.enabled {
            label.push_str(" (disabled)");
        }
        MenuEntry::SubMenu {
            label,
            entries: vec![MenuEntry::Radio {
                options,
                selected,
                enabled,
            }],
            enabled,
        }
    }
}

/// The crossfeed state the tray offers, read from the running configuration when the menu opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrossfeedMenu {
    pub enabled: bool,
    /// The configured variant, also while the stage is off.
    pub variant: CrossfeedVariant,
}

impl CrossfeedMenu {
    pub fn from_settings(settings: &Settings) -> Self {
        let crossfeed = settings.crossfeed.clone().unwrap_or_default();
        Self {
            enabled: crossfeed.enabled,
            variant: crossfeed.variant,
        }
    }

    /// Records a choice made in the menu before the daemon applied it, so the radio shows it at once.
    pub fn select(&mut self, enabled: bool, variant: Option<CrossfeedVariant>) {
        self.enabled = enabled;
        if let Some(variant) = variant {
            self.variant = variant;
        }
    }

    /// The *Crossfeed* submenu: one radio of *Off*, *Bauer* and *Meier*, its label showing the state.
    fn submenu(&self, enabled: bool) -> MenuEntry {
        let choice = |label: &str, on: bool, variant: Option<CrossfeedVariant>| RadioOption {
            label: label.into(),
            action: TrayAction::SetCrossfeed {
                enabled: on,
                variant,
            },
        };
        let options = vec![
            choice("Off", false, None),
            choice("Bauer", true, Some(CrossfeedVariant::Bauer)),
            choice("Meier", true, Some(CrossfeedVariant::Meier)),
        ];
        let (label, selected) = match (self.enabled, self.variant) {
            (false, _) => ("Crossfeed (off)".to_string(), 0),
            (true, CrossfeedVariant::Bauer) => ("Crossfeed (Bauer)".to_string(), 1),
            (true, CrossfeedVariant::Meier) => ("Crossfeed (Meier)".to_string(), 2),
        };
        MenuEntry::SubMenu {
            label,
            entries: vec![MenuEntry::Radio {
                options,
                selected,
                enabled,
            }],
            enabled,
        }
    }
}

/// The subset of daemon telemetry the tray renders. Equality drives change detection, so only
/// fields that change what is displayed belong here.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayModel {
    pub instance: String,
    pub state: DaemonState,
    pub pause_reason: Option<PauseReason>,
    pub input_rate_hz: u32,
    /// DSD bit rate of the input stream; `None` for PCM input.
    pub input_dsd_bit_rate_hz: Option<u32>,
    pub output_format: DaemonOutputFormat,
    pub output_rate_hz: u32,
    /// Volume rounded to 0.1 dB so meter jitter does not cause updates.
    pub volume_tenth_db: i32,
    /// Volume in whole percent (perceptual curve).
    pub volume_percent: u32,
    /// The volume is never applied as gain (`volume_control = "none"`); it only drives loudness.
    pub volume_loudness_only: bool,
    pub muted: bool,
    /// The running configuration differs from the config file.
    pub unsaved: bool,
}

/// One scroll-wheel notch in StatusNotifierItem `Scroll` delta units (Qt's angle-delta
/// convention, used by KDE). Hosts that report smaller units accumulate until a notch.
pub const SCROLL_NOTCH: i32 = 120;

/// A delta of exactly this size is a whole notch counted by the host, not a fraction of a Qt
/// notch. GNOME's AppIndicator extension sends `floor(dy)` of Clutter's smooth-scroll delta,
/// which is ±1 for a wheel notch, and Qt wheels never report 1. Larger deltas are ambiguous: a
/// GNOME touchpad flick (`floor(dy)` of 2 or more) cannot be told from a small Qt touchpad
/// delta, so they are taken as Qt units and accumulate. Clutter's sign is the opposite of Qt's:
/// `+1` is a notch **down**.
const SCROLL_HOST_COUNTED_NOTCH: u32 = 1;

/// Volume change per scroll notch, in percent.
pub const SCROLL_STEP_PERCENT: f64 = 2.0;

/// Turns raw scroll deltas into whole notches, carrying the remainder so high-resolution
/// wheels and touchpads step once per notch's worth of travel.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScrollAccumulator {
    remainder: i32,
}

impl ScrollAccumulator {
    /// Adds `delta` and returns the whole notches reached: positive for scroll up (volume
    /// up). A direction change discards the remainder of the previous direction. A delta of
    /// ±[`SCROLL_HOST_COUNTED_NOTCH`] is one notch immediately, in Clutter's sign (positive is
    /// down, so it is negated), and also discards the remainder (the host counts notches
    /// itself); other deltas accumulate per [`SCROLL_NOTCH`] in Qt's sign.
    pub fn push(&mut self, delta: i32) -> i32 {
        if delta.unsigned_abs() == SCROLL_HOST_COUNTED_NOTCH {
            self.remainder = 0;
            return -delta;
        }
        if delta != 0 && self.remainder != 0 && (delta < 0) != (self.remainder < 0) {
            self.remainder = 0;
        }
        self.remainder = self.remainder.saturating_add(delta);
        let notches = self.remainder / SCROLL_NOTCH;
        self.remainder -= notches * SCROLL_NOTCH;
        notches
    }
}

/// Applies `notches` to `current_percent`, clamped to 0..=100 (100 % is 0 dBFS).
pub fn step_percent(current_percent: f64, notches: i32) -> f64 {
    let base = if current_percent.is_finite() {
        current_percent
    } else {
        0.0
    };
    (base + f64::from(notches) * SCROLL_STEP_PERCENT).clamp(0.0, 100.0)
}

impl TrayModel {
    pub fn from_telemetry(instance: &str, t: &DaemonTelemetry) -> Self {
        Self {
            instance: instance.to_string(),
            state: t.state,
            pause_reason: t.pause_reason,
            input_rate_hz: t.input_rate_hz,
            input_dsd_bit_rate_hz: t.input_dsd_bit_rate_hz,
            output_format: t.output_format,
            output_rate_hz: t.output_rate_hz,
            volume_tenth_db: (t.volume_db * 10.0).round() as i32,
            volume_percent: t.volume_percent.round().clamp(0.0, 100.0) as u32,
            volume_loudness_only: t.volume_mode == DaemonVolumeMode::None,
            muted: t.is_muted,
            unsaved: t.config_state == Some(ConfigState::Unsaved),
        }
    }

    /// Status line, e.g. `k17: Running - 96 kHz -> DSD256 - -12 dB`.
    pub fn status_line(&self) -> String {
        let body = match self.state {
            DaemonState::Paused => match self.pause_reason {
                Some(PauseReason::DeviceWaitExpired) => "Paused (device not found)".to_string(),
                _ => "Paused".to_string(),
            },
            DaemonState::Running => {
                let vol = if self.muted {
                    "muted".to_string()
                } else {
                    format!(
                        "{}{} dB ({}%)",
                        if self.volume_loudness_only {
                            "Volume (loudness only): "
                        } else {
                            ""
                        },
                        trim_decimal(f64::from(self.volume_tenth_db) / 10.0),
                        self.volume_percent
                    )
                };
                format!(
                    "Running - {} -> {} - {vol}",
                    self.input_label(),
                    self.output_label(),
                )
            }
            DaemonState::Stopped => "Stopped".to_string(),
            DaemonState::WaitingForDevice => "Waiting for device".to_string(),
            DaemonState::Preparing => "Preparing".to_string(),
            DaemonState::Priming => "Priming".to_string(),
            DaemonState::DrainingMuting => "Draining".to_string(),
            DaemonState::Reconfiguring => "Reconfiguring".to_string(),
            DaemonState::Recovering => "Recovering".to_string(),
            DaemonState::DeviceLost => "Device lost".to_string(),
        };
        let unsaved = if self.unsaved { " - unsaved" } else { "" };
        format!("{}: {body}{unsaved}", self.instance)
    }

    /// Input side of the status line: `DSD64` for DSD input, else the PCM rate.
    fn input_label(&self) -> String {
        match self.input_dsd_bit_rate_hz.and_then(DsdBitRateHz::new) {
            Some(dsd) => dsd.short_label(),
            None => format_rate(self.input_rate_hz),
        }
    }

    /// Output side of the status line: `DSD256` for DSD, `192 kHz` for PCM.
    fn output_label(&self) -> String {
        match self.output_format {
            DaemonOutputFormat::Pcm => format_rate(self.output_rate_hz),
            DaemonOutputFormat::Dsd => DsdBitRateHz::new(self.output_rate_hz)
                .map_or_else(|| format_rate(self.output_rate_hz), |d| d.short_label()),
        }
    }

    /// Short tooltip / title text.
    pub fn title(&self) -> String {
        format!("Audigma ({})", self.instance)
    }

    /// Freedesktop icon name for the current state.
    pub fn icon_name(&self) -> &'static str {
        match self.state {
            DaemonState::Paused => "media-playback-pause",
            DaemonState::DeviceLost | DaemonState::Recovering => "dialog-warning",
            _ => "audio-card",
        }
    }

    /// Menu: status line, Mute or Unmute, Pause or Resume (by state), Stop, then (when `eq` has
    /// presets) the *EQ* and *EQ overlay* submenus, then the *Loudness* and *Crossfeed* submenus,
    /// then (when `convolution` has presets) the *Convolution* submenu, then *Configure (Web)*
    /// and, while the running configuration is unsaved, *Save configuration*. When the config
    /// file changed on disk (`file_changed`, checked when the menu opens) a save would be
    /// refused, so the user chooses between overwriting the file and loading it instead.
    pub fn menu(
        &self,
        file_changed: bool,
        eq: &EqMenu,
        loudness: &LoudnessMenu,
        crossfeed: &CrossfeedMenu,
        convolution: &ConvolutionMenu,
    ) -> Vec<MenuEntry> {
        let stopped = self.state == DaemonState::Stopped;
        let mute = if self.muted {
            MenuEntry::Action {
                label: "Unmute".into(),
                action: TrayAction::Unmute,
                enabled: !stopped,
            }
        } else {
            MenuEntry::Action {
                label: "Mute".into(),
                action: TrayAction::Mute,
                enabled: !stopped,
            }
        };
        let toggle = if self.state == DaemonState::Paused {
            MenuEntry::Action {
                label: "Resume".into(),
                action: TrayAction::Resume,
                enabled: true,
            }
        } else {
            MenuEntry::Action {
                label: "Pause".into(),
                action: TrayAction::Pause,
                enabled: !stopped,
            }
        };
        let mut entries = vec![
            MenuEntry::Status(self.status_line()),
            MenuEntry::Separator,
            mute,
            toggle,
            MenuEntry::Action {
                label: "Stop".into(),
                action: TrayAction::Stop,
                enabled: !stopped,
            },
        ];
        entries.push(MenuEntry::Separator);
        if !eq.presets.is_empty() {
            for slot in [EqSlot::Primary, EqSlot::Overlay] {
                entries.push(eq.submenu(slot, !stopped));
            }
        }
        entries.push(loudness.submenu(!stopped));
        entries.push(crossfeed.submenu(!stopped));
        if !convolution.presets.is_empty() {
            entries.push(convolution.submenu(!stopped));
        }
        // The web page is the live editor's only graphical frontend; a build without it
        // has nothing to open.
        if cfg!(feature = "web") {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Action {
                label: "Configure (Web)…".into(),
                action: TrayAction::Configure,
                enabled: !stopped,
            });
            if file_changed {
                entries.push(MenuEntry::Action {
                    label: "Config file changed on disk: overwrite it".into(),
                    action: TrayAction::OverwriteConfig,
                    enabled: !stopped,
                });
                entries.push(MenuEntry::Action {
                    label: "Config file changed on disk: load it".into(),
                    action: TrayAction::ReloadConfig,
                    enabled: !stopped,
                });
            } else if self.unsaved {
                entries.push(MenuEntry::Action {
                    label: "Save configuration".into(),
                    action: TrayAction::SaveConfig,
                    enabled: !stopped,
                });
            }
        }
        entries
    }
}

/// `44100` -> `44.1 kHz`, `96000` -> `96 kHz`.
fn format_rate(hz: u32) -> String {
    format!("{} kHz", trim_decimal(f64::from(hz) / 1000.0))
}

/// One decimal, without a trailing `.0`.
fn trim_decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> TrayModel {
        TrayModel {
            instance: "k17".into(),
            state: DaemonState::Running,
            pause_reason: None,
            input_rate_hz: 96_000,
            input_dsd_bit_rate_hz: None,
            output_format: DaemonOutputFormat::Dsd,
            output_rate_hz: 11_289_600,
            volume_tenth_db: -120,
            volume_percent: 85,
            volume_loudness_only: false,
            muted: false,
            unsaved: false,
        }
    }

    #[test]
    fn running_status_line_shows_rates_and_volume() {
        assert_eq!(
            running().status_line(),
            "k17: Running - 96 kHz -> DSD256 - -12 dB (85%)"
        );
    }

    #[test]
    fn pcm_target_and_fractional_values() {
        let mut m = running();
        m.input_rate_hz = 44_100;
        m.output_format = DaemonOutputFormat::Pcm;
        m.output_rate_hz = 352_800;
        m.volume_tenth_db = -125;
        assert_eq!(
            m.status_line(),
            "k17: Running - 44.1 kHz -> 352.8 kHz - -12.5 dB (85%)"
        );
    }

    #[test]
    fn dsd_48k_family_label() {
        let mut m = running();
        m.output_rate_hz = 12_288_000;
        assert!(m.status_line().contains("DSD256"));
    }

    #[test]
    fn dsd_input_shows_dsd_rate_not_intermediate() {
        let mut m = running();
        m.input_rate_hz = 176_400;
        m.input_dsd_bit_rate_hz = Some(2_822_400);
        assert_eq!(
            m.status_line(),
            "k17: Running - DSD64 -> DSD256 - -12 dB (85%)"
        );
    }

    #[test]
    fn none_mode_marks_the_volume_as_loudness_only() {
        let mut m = running();
        m.volume_loudness_only = true;
        assert_eq!(
            m.status_line(),
            "k17: Running - 96 kHz -> DSD256 - Volume (loudness only): -12 dB (85%)"
        );
        m.muted = true;
        assert_eq!(m.status_line(), "k17: Running - 96 kHz -> DSD256 - muted");
    }

    #[test]
    fn from_telemetry_reads_the_volume_mode() {
        let control = audigma_engine::DaemonControlHandle::new(
            48_000,
            DaemonOutputFormat::Pcm,
            192_000,
            "linear",
            0.0,
        );
        control.set_volume_mode(DaemonVolumeMode::Software);
        let t = control.get_telemetry();
        assert!(!TrayModel::from_telemetry("k17", &t).volume_loudness_only);
        control.set_volume_mode(DaemonVolumeMode::None);
        let t = control.get_telemetry();
        assert!(TrayModel::from_telemetry("k17", &t).volume_loudness_only);
    }

    #[test]
    fn muted_replaces_volume() {
        let mut m = running();
        m.muted = true;
        assert_eq!(m.status_line(), "k17: Running - 96 kHz -> DSD256 - muted");
    }

    #[test]
    fn paused_status_reuses_pause_reason() {
        let mut m = running();
        m.state = DaemonState::Paused;
        assert_eq!(m.status_line(), "k17: Paused");
        m.pause_reason = Some(PauseReason::DeviceWaitExpired);
        assert_eq!(m.status_line(), "k17: Paused (device not found)");
    }

    #[test]
    fn menu_offers_pause_while_running_and_resume_while_paused() {
        let m = running();
        let menu = m.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none());
        assert_eq!(menu[0], MenuEntry::Status(m.status_line()));
        assert_eq!(menu[1], MenuEntry::Separator);
        assert_eq!(
            menu[2],
            MenuEntry::Action {
                label: "Mute".into(),
                action: TrayAction::Mute,
                enabled: true
            }
        );
        assert_eq!(
            menu[3],
            MenuEntry::Action {
                label: "Pause".into(),
                action: TrayAction::Pause,
                enabled: true
            }
        );
        assert_eq!(
            menu[4],
            MenuEntry::Action {
                label: "Stop".into(),
                action: TrayAction::Stop,
                enabled: true
            }
        );

        let mut p = running();
        p.state = DaemonState::Paused;
        assert_eq!(
            p.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none())[3],
            MenuEntry::Action {
                label: "Resume".into(),
                action: TrayAction::Resume,
                enabled: true
            }
        );
    }

    #[test]
    #[cfg(feature = "web")]
    fn menu_offers_configure_and_save_only_while_unsaved() {
        let configure = MenuEntry::Action {
            label: "Configure (Web)…".into(),
            action: TrayAction::Configure,
            enabled: true,
        };
        let m = running();
        assert_eq!(
            m.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none())[8..],
            [MenuEntry::Separator, configure.clone()]
        );

        let mut u = running();
        u.unsaved = true;
        assert_eq!(
            u.status_line(),
            "k17: Running - 96 kHz -> DSD256 - -12 dB (85%) - unsaved"
        );
        assert_eq!(
            u.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none())[8..],
            [
                MenuEntry::Separator,
                configure,
                MenuEntry::Action {
                    label: "Save configuration".into(),
                    action: TrayAction::SaveConfig,
                    enabled: true
                }
            ]
        );
    }

    #[test]
    #[cfg(feature = "web")]
    fn changed_file_replaces_save_with_overwrite_or_load() {
        let mut m = running();
        m.unsaved = true;
        let labels: Vec<_> = m.menu(true, &EqMenu::default(), &off(), &cf_off(), &cv_none())[8..]
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Action { action, .. } => Some(action.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            labels,
            [
                TrayAction::Configure,
                TrayAction::OverwriteConfig,
                TrayAction::ReloadConfig
            ]
        );
    }

    #[test]
    fn menu_offers_unmute_while_muted() {
        let mut m = running();
        m.muted = true;
        assert_eq!(
            m.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none())[2],
            MenuEntry::Action {
                label: "Unmute".into(),
                action: TrayAction::Unmute,
                enabled: true
            }
        );
    }

    #[test]
    fn stopped_disables_actions() {
        let mut m = running();
        m.state = DaemonState::Stopped;
        for e in m.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none()) {
            if let MenuEntry::Action { enabled, .. } = e {
                assert!(!enabled);
            }
        }
    }

    fn eq_menu() -> EqMenu {
        EqMenu {
            enabled: true,
            presets: vec![("a".into(), "Alpha".into()), ("b".into(), "b".into())],
            primary: Some("b".into()),
            overlay: None,
        }
    }

    fn off() -> LoudnessMenu {
        LoudnessMenu {
            enabled: false,
            reference: VolumeLevel::Percent(70.0),
        }
    }

    fn cf_off() -> CrossfeedMenu {
        CrossfeedMenu {
            enabled: false,
            variant: CrossfeedVariant::Bauer,
        }
    }

    fn cv_none() -> ConvolutionMenu {
        ConvolutionMenu::default()
    }

    /// `(label, entries, enabled)` of the *Crossfeed* submenu.
    fn crossfeed_submenu(menu: &[MenuEntry]) -> (&str, &[MenuEntry], bool) {
        menu.iter()
            .find_map(|e| match e {
                MenuEntry::SubMenu {
                    label,
                    entries,
                    enabled,
                } if label.starts_with("Crossfeed") => {
                    Some((label.as_str(), entries.as_slice(), *enabled))
                }
                _ => None,
            })
            .expect("a Crossfeed submenu")
    }

    #[test]
    fn the_crossfeed_submenu_follows_the_state() {
        let choice = |enabled, variant| TrayAction::SetCrossfeed { enabled, variant };
        let radio = |menu: &[MenuEntry]| match &crossfeed_submenu(menu).1[0] {
            MenuEntry::Radio {
                options, selected, ..
            } => (
                options
                    .iter()
                    .map(|o| (o.label.clone(), o.action.clone()))
                    .collect::<Vec<_>>(),
                *selected,
            ),
            other => panic!("{other:?}"),
        };
        let menu = running().menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none());
        assert_eq!(crossfeed_submenu(&menu).0, "Crossfeed (off)");
        let (options, selected) = radio(&menu);
        assert_eq!(selected, 0);
        assert_eq!(
            options,
            [
                ("Off".to_string(), choice(false, None)),
                (
                    "Bauer".to_string(),
                    choice(true, Some(CrossfeedVariant::Bauer))
                ),
                (
                    "Meier".to_string(),
                    choice(true, Some(CrossfeedVariant::Meier))
                ),
            ]
        );
        for (variant, label, index) in [
            (CrossfeedVariant::Bauer, "Crossfeed (Bauer)", 1),
            (CrossfeedVariant::Meier, "Crossfeed (Meier)", 2),
        ] {
            let on = CrossfeedMenu {
                enabled: true,
                variant,
            };
            let menu = running().menu(false, &EqMenu::default(), &off(), &on, &cv_none());
            assert_eq!(crossfeed_submenu(&menu).0, label);
            assert_eq!(radio(&menu).1, index);
        }
        // Off keeps showing as off whatever variant the configuration holds.
        let off_meier = CrossfeedMenu {
            enabled: false,
            variant: CrossfeedVariant::Meier,
        };
        let menu = running().menu(false, &EqMenu::default(), &off(), &off_meier, &cv_none());
        assert_eq!(crossfeed_submenu(&menu).0, "Crossfeed (off)");
        assert_eq!(radio(&menu).1, 0);
    }

    #[test]
    fn stopped_disables_the_crossfeed_submenu() {
        let mut m = running();
        m.state = DaemonState::Stopped;
        let menu = m.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none());
        let (_, entries, enabled) = crossfeed_submenu(&menu);
        assert!(!enabled);
        assert!(matches!(
            entries[0],
            MenuEntry::Radio { enabled: false, .. }
        ));
    }

    #[test]
    fn crossfeed_menu_reads_the_running_configuration() {
        let settings = Settings::from_toml_str(
            r#"schema_version = 1
[target]
format = "pcm"
pcm_rate_hz = 96000

[crossfeed]
enabled = true
variant = "meier"
"#,
        )
        .unwrap();
        assert_eq!(
            CrossfeedMenu::from_settings(&settings),
            CrossfeedMenu {
                enabled: true,
                variant: CrossfeedVariant::Meier,
            }
        );
        let none = Settings::from_toml_str(
            "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n",
        )
        .unwrap();
        assert!(!CrossfeedMenu::from_settings(&none).enabled);
    }

    fn on(reference: VolumeLevel) -> LoudnessMenu {
        LoudnessMenu {
            enabled: true,
            reference,
        }
    }

    /// `(label, entries, enabled)` of the *Loudness* submenu.
    fn loudness_submenu(menu: &[MenuEntry]) -> (&str, &[MenuEntry], bool) {
        menu.iter()
            .find_map(|e| match e {
                MenuEntry::SubMenu {
                    label,
                    entries,
                    enabled,
                } if label.starts_with("Loudness") => {
                    Some((label.as_str(), entries.as_slice(), *enabled))
                }
                _ => None,
            })
            .expect("a Loudness submenu")
    }

    fn plain(label: &str, action: TrayAction, enabled: bool) -> MenuEntry {
        MenuEntry::Action {
            label: label.into(),
            action,
            enabled,
        }
    }

    #[test]
    fn loudness_submenu_is_offered_without_eq_presets() {
        let menu = running().menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none());
        assert!(eq_submenus(&menu).is_empty());
        assert_eq!(menu[5], MenuEntry::Separator);
        let (label, entries, enabled) = loudness_submenu(&menu);
        assert_eq!(label, "Loudness (off)");
        assert!(enabled);
        assert_eq!(
            entries,
            [plain("Enable", TrayAction::SetLoudness(true), true)]
        );
    }

    #[test]
    fn loudness_submenu_when_on_shows_the_reference_as_stored() {
        let m = running();
        let menu = m.menu(
            false,
            &eq_menu(),
            &on(VolumeLevel::Percent(70.0)),
            &cf_off(),
            &cv_none(),
        );
        let (label, entries, _) = loudness_submenu(&menu);
        assert_eq!(label, "Loudness (on, ref 70%)");
        assert_eq!(
            entries,
            [
                plain("Disable", TrayAction::SetLoudness(false), true),
                plain(
                    "Set current volume as reference",
                    TrayAction::SetLoudnessReferenceCurrent,
                    true
                ),
            ]
        );

        let menu = m.menu(
            false,
            &eq_menu(),
            &on(VolumeLevel::Db(-18.0)),
            &cf_off(),
            &cv_none(),
        );
        assert_eq!(loudness_submenu(&menu).0, "Loudness (on, ref -18 dB)");
    }

    #[test]
    fn stopped_disables_the_loudness_submenu() {
        let mut m = running();
        m.state = DaemonState::Stopped;
        let menu = m.menu(
            false,
            &EqMenu::default(),
            &on(VolumeLevel::Db(-18.0)),
            &cf_off(),
            &cv_none(),
        );
        let (_, entries, enabled) = loudness_submenu(&menu);
        assert!(!enabled);
        assert!(
            entries
                .iter()
                .all(|e| matches!(e, MenuEntry::Action { enabled: false, .. }))
        );
    }

    #[test]
    fn loudness_menu_reads_the_running_configuration() {
        let settings = Settings::from_toml_str(
            r#"schema_version = 1
[target]
format = "pcm"
pcm_rate_hz = 96000

[loudness]
enabled = true
reference_volume = -18
"#,
        )
        .unwrap();
        assert_eq!(
            LoudnessMenu::from_settings(&settings),
            on(VolumeLevel::Db(-18.0))
        );
    }

    /// The `(label, entries, enabled)` of the EQ and EQ overlay submenus.
    fn eq_submenus(menu: &[MenuEntry]) -> Vec<(&str, &[MenuEntry], bool)> {
        menu.iter()
            .filter_map(|e| match e {
                MenuEntry::SubMenu {
                    label,
                    entries,
                    enabled,
                } if label.starts_with("EQ") => {
                    Some((label.as_str(), entries.as_slice(), *enabled))
                }
                _ => None,
            })
            .collect()
    }

    /// The `(options, selected, enabled)` of the single radio a submenu holds.
    fn radio(entries: &[MenuEntry]) -> (&[RadioOption], usize, bool) {
        match entries {
            [
                MenuEntry::Radio {
                    options,
                    selected,
                    enabled,
                },
            ] => (options.as_slice(), *selected, *enabled),
            other => panic!("expected one radio, got {other:?}"),
        }
    }

    #[test]
    fn no_presets_means_no_eq_submenus() {
        let m = running();
        let menu = m.menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none());
        assert!(eq_submenus(&menu).is_empty());
        let with_selection = EqMenu {
            primary: Some("a".into()),
            ..EqMenu::default()
        };
        assert_eq!(
            m.menu(false, &with_selection, &off(), &cf_off(), &cv_none()),
            menu
        );
    }

    #[test]
    fn eq_submenus_follow_the_presets_and_selection() {
        let menu = running().menu(false, &eq_menu(), &off(), &cf_off(), &cv_none());
        assert_eq!(menu[5], MenuEntry::Separator);
        let subs = eq_submenus(&menu);
        assert_eq!(subs.len(), 2);

        let (label, entries, enabled) = subs[0];
        assert_eq!(label, "EQ: b");
        assert!(enabled);
        let (options, selected, radio_enabled) = radio(entries);
        assert!(radio_enabled);
        let labels: Vec<_> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Off", "Alpha", "b"]);
        assert_eq!(selected, 2);
        let actions: Vec<_> = options.iter().map(|o| o.action.clone()).collect();
        let set = |preset: Option<&str>| TrayAction::SetEq {
            slot: EqSlot::Primary,
            preset: preset.map(str::to_string),
        };
        assert_eq!(actions, [set(None), set(Some("a")), set(Some("b"))]);

        let (label, entries, _) = subs[1];
        assert_eq!(label, "EQ overlay: Off");
        let (options, selected, _) = radio(entries);
        assert_eq!(selected, 0);
        assert!(options.iter().all(|o| matches!(
            o.action,
            TrayAction::SetEq {
                slot: EqSlot::Overlay,
                ..
            }
        )));
    }

    #[test]
    fn eq_labels_flag_inactive_overlay_and_disabled_eq() {
        let mut eq = eq_menu();
        eq.overlay = Some("b".into());
        let menu = running().menu(false, &eq, &off(), &cf_off(), &cv_none());
        assert_eq!(eq_submenus(&menu)[1].0, "EQ overlay: b (inactive)");

        eq.overlay = None;
        eq.enabled = false;
        let menu = running().menu(false, &eq, &off(), &cf_off(), &cv_none());
        let subs = eq_submenus(&menu);
        assert!(subs[0].0.ends_with(" (disabled)"), "{}", subs[0].0);
        assert!(subs[1].0.ends_with(" (disabled)"), "{}", subs[1].0);
    }

    #[test]
    fn stopped_disables_eq_submenus() {
        let mut m = running();
        m.state = DaemonState::Stopped;
        let menu = m.menu(false, &eq_menu(), &off(), &cf_off(), &cv_none());
        let subs = eq_submenus(&menu);
        assert_eq!(subs.len(), 2);
        for (_, entries, enabled) in subs {
            assert!(!enabled);
            assert!(!radio(entries).2);
        }
    }

    #[test]
    fn eq_menu_reads_presets_and_slots_from_settings() {
        let settings = Settings::from_toml_str(
            r#"schema_version = 1
[target]
format = "pcm"
pcm_rate_hz = 96000

[eq]
enabled = false
primary = "off"
overlay = "a"

[eq.presets.b]

[eq.presets.a]
description = "Alpha"
"#,
        )
        .unwrap();
        assert_eq!(
            EqMenu::from_settings(&settings),
            EqMenu {
                enabled: false,
                presets: vec![("a".into(), "Alpha".into()), ("b".into(), "b".into())],
                primary: None,
                overlay: Some("a".into()),
            }
        );
    }

    #[test]
    fn selecting_in_the_menu_moves_the_radio() {
        let mut eq = eq_menu();
        eq.select(EqSlot::Primary, Some("a".into()));
        eq.select(EqSlot::Overlay, Some("b".into()));
        let menu = running().menu(false, &eq, &off(), &cf_off(), &cv_none());
        let subs = eq_submenus(&menu);
        assert_eq!(subs[0].0, "EQ: Alpha");
        assert_eq!(radio(subs[0].1).1, 1);
        assert_eq!(radio(subs[1].1).1, 2);
        assert_eq!(subs[1].0, "EQ overlay: b");

        eq.select(EqSlot::Primary, None);
        let menu = running().menu(false, &eq, &off(), &cf_off(), &cv_none());
        assert_eq!(radio(eq_submenus(&menu)[0].1).1, 0);
    }

    fn convolution_settings() -> Settings {
        Settings::from_toml_str(
            r#"schema_version = 1
[target]
format = "pcm"
pcm_rate_hz = 96000

[convolution]
preset = "room"

[convolution.presets.room]
description = "Living room"
file = "ir/room.wav"

[convolution.presets.hp]
file = "ir/hp.wav"
"#,
        )
        .unwrap()
    }

    /// `(label, options, selected)` of the *Convolution* submenu, if the menu has one.
    fn convolution_submenu(menu: &[MenuEntry]) -> Option<(&str, &[RadioOption], usize)> {
        menu.iter().find_map(|e| match e {
            MenuEntry::SubMenu { label, entries, .. } if label.starts_with("Convolution") => {
                match &entries[0] {
                    MenuEntry::Radio {
                        options, selected, ..
                    } => Some((label.as_str(), options.as_slice(), *selected)),
                    other => panic!("{other:?}"),
                }
            }
            _ => None,
        })
    }

    #[test]
    fn the_convolution_submenu_lists_off_and_the_presets_by_description() {
        let cv = ConvolutionMenu::from_settings(&convolution_settings());
        assert_eq!(
            cv.presets,
            [
                ("hp".to_string(), "hp".to_string()),
                ("room".to_string(), "Living room".to_string())
            ]
        );
        let menu = running().menu(false, &EqMenu::default(), &off(), &cf_off(), &cv);
        let (label, options, selected) = convolution_submenu(&menu).expect("a submenu");
        assert_eq!(label, "Convolution: Living room");
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Off", "hp", "Living room"]);
        assert_eq!(selected, 2);
        assert_eq!(
            options[0].action,
            TrayAction::SetConvolution { preset: None }
        );
        assert_eq!(
            options[2].action,
            TrayAction::SetConvolution {
                preset: Some("room".into())
            }
        );
    }

    #[test]
    fn the_convolution_submenu_is_hidden_without_presets_and_follows_a_selection() {
        let none = running().menu(false, &EqMenu::default(), &off(), &cf_off(), &cv_none());
        assert!(convolution_submenu(&none).is_none());

        let mut cv = ConvolutionMenu::from_settings(&convolution_settings());
        cv.select(None);
        let menu = running().menu(false, &EqMenu::default(), &off(), &cf_off(), &cv);
        let (label, _, selected) = convolution_submenu(&menu).unwrap();
        assert_eq!((label, selected), ("Convolution: Off", 0));
        cv.enabled = false;
        cv.select(Some("hp".into()));
        let menu = running().menu(false, &EqMenu::default(), &off(), &cf_off(), &cv);
        assert_eq!(
            convolution_submenu(&menu).unwrap().0,
            "Convolution: hp (disabled)"
        );
    }

    #[test]
    fn icon_follows_state() {
        let mut m = running();
        assert_eq!(m.icon_name(), "audio-card");
        m.state = DaemonState::Paused;
        assert_eq!(m.icon_name(), "media-playback-pause");
    }

    #[test]
    fn scroll_host_counted_notch_follows_clutter_sign() {
        // GNOME's AppIndicator extension sends +1 per wheel notch down and -1 per notch up,
        // the opposite of Qt's angle delta.
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(1), -1);
        assert_eq!(a.push(1), -1);
        assert_eq!(a.push(-1), 1);
        // A pending Qt-style remainder is dropped rather than completed by a counted notch.
        assert_eq!(a.push(100), 0);
        assert_eq!(a.push(-1), 1);
        assert_eq!(a, ScrollAccumulator::default());
    }

    #[test]
    fn scroll_extreme_deltas_saturate_instead_of_overflowing() {
        // The delta comes straight from D-Bus, so any i32 can arrive.
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(i32::MIN), i32::MIN / SCROLL_NOTCH);
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(i32::MAX), i32::MAX / SCROLL_NOTCH);
    }

    #[test]
    fn scroll_one_notch_is_one_step() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(120), 1);
        assert_eq!(a.push(-120), -1);
    }

    #[test]
    fn scroll_partial_deltas_accumulate_and_carry() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(50), 0);
        assert_eq!(a.push(50), 0);
        assert_eq!(a.push(50), 1); // 150 -> 1 notch, 30 carried
        assert_eq!(a.push(90), 1); // 120 -> 1 notch
        assert_eq!(a, ScrollAccumulator::default());
    }

    #[test]
    fn scroll_fast_flick_gives_multiple_notches() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(-240), -2);
        assert_eq!(a.push(0), 0);
    }

    #[test]
    fn scroll_direction_change_drops_remainder() {
        let mut a = ScrollAccumulator::default();
        assert_eq!(a.push(100), 0);
        // Without the reset, +100 - 100 - 30 would stay under a notch.
        assert_eq!(a.push(-100), 0);
        assert_eq!(a.push(-30), -1);
    }

    #[test]
    fn step_percent_clamps() {
        assert_eq!(step_percent(50.0, 1), 52.0);
        assert_eq!(step_percent(50.0, -2), 46.0);
        assert_eq!(step_percent(99.0, 1), 100.0);
        assert_eq!(step_percent(1.0, -1), 0.0);
        assert_eq!(step_percent(f64::NAN, 1), 2.0);
    }
}
