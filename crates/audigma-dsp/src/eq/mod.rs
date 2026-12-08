//! Parametric EQ, library layer: filter values, the matched design and its SVF realisation, the analog
//! prototypes, and the compiled per-channel chain.
//!
//! Everything here is pure and config-free: filter lists and channel positions are plain values, so the
//! daemon's settings and an embedder that drives `TileProcessor` itself use the same functions.
//!
//! - [`EqFilter`]: one filter as configured (RBJ cookbook definitions, `Q` for every type).
//! - [`EqFilter::prototype_magnitude`] / [`prototype_magnitude`]: the analog prototype `|H(f)|`, the
//!   response every realised chain is held to (rate independent; what an editor plots).
//! - [`EqFilter::section`]: the realised section at a running rate (matched design, SVF realisation;
//!   see [`SvfSection`]).
//! - [`CompiledEq::compile`]: primary + overlay slots → one chain per channel with one preamp.

mod compile;
mod design;
mod graphic;
mod graphic_tables;
mod linear;

pub use compile::{CompiledEq, EqChannelChain, PreampMode, Realisation};
pub use design::{Biquad, SvfSection, SvfState};
pub use graphic::{GRAPHIC_SLIDER_LIMIT_DB, GraphicBand, GraphicLayout};
pub use linear::{
    EQ_LINEAR_GRID_OVERSAMPLING, EQ_LINEAR_KAISER_BETA, EQ_LINEAR_MIN_BANDWIDTH_HZ, LinearWarning,
    linear_delay_samples, linear_stage_delay_samples, linear_taps, render_linear_taps,
};

use std::f64::consts::FRAC_1_SQRT_2;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::rates::PcmRateHz;

/// Samples of the EQ crossfade at the EQ site running at `rate`: [`EQ_CROSSFADE_SECONDS`] rounded to a
/// whole sample (882 at 44.1 kHz).
pub fn eq_fade_samples(rate: PcmRateHz) -> usize {
    (EQ_CROSSFADE_SECONDS * f64::from(rate.get())).round() as usize
}

/// Most filters one preset (one slot) may hold.
pub const EQ_MAX_FILTERS_PER_PRESET: usize = 32;
/// Capacity of a compiled channel chain: primary + overlay, one section per filter, preallocated.
pub const EQ_MAX_SECTIONS_PER_CHANNEL: usize = 2 * EQ_MAX_FILTERS_PER_PRESET;
/// Length of the crossfade between two EQ chains, in seconds (linear in amplitude).
pub const EQ_CROSSFADE_SECONDS: f64 = 0.020;
/// Default `q` when a filter omits it: the cookbook's shelf slope `S = 1`, Butterworth for the passes.
pub const EQ_DEFAULT_Q: f64 = FRAC_1_SQRT_2;
/// Lowest accepted `freq_hz`.
pub const EQ_FREQ_MIN_HZ: f64 = 10.0;
/// Highest accepted `freq_hz`.
pub const EQ_FREQ_MAX_HZ: f64 = 20_000.0;
/// Lowest accepted `q`.
pub const EQ_Q_MIN: f64 = 0.1;
/// Highest accepted `q`.
pub const EQ_Q_MAX: f64 = 20.0;
/// Lowest accepted `gain_db`.
pub const EQ_GAIN_MIN_DB: f64 = -30.0;
/// Highest accepted `gain_db`.
pub const EQ_GAIN_MAX_DB: f64 = 20.0;
/// The design frequency is clamped to this fraction of the running rate, at every rate: the matched
/// design needs the corner below Nyquist. Within the accepted range the clamp is reachable only at 44.1 kHz
/// (19 845 Hz); at 48 kHz it starts at 21 600 Hz, above the highest accepted `freq_hz`.
pub const EQ_FC_CLAMP_FRACTION: f64 = 0.45;
/// Lowest running rate [`CompiledEq::compile`] and [`EqFilter::section`] accept.
pub const EQ_MIN_RATE_HZ: u32 = 8_000;

/// Filter type, RBJ cookbook definitions evaluated in `s` (see [`EqFilter::prototype_magnitude`]).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EqFilterType {
    Peaking,
    LowShelf,
    HighShelf,
    LowPass,
    HighPass,
    Notch,
    AllPass,
}

impl EqFilterType {
    /// Every type, in declaration order.
    pub const ALL: [Self; 7] = [
        Self::Peaking,
        Self::LowShelf,
        Self::HighShelf,
        Self::LowPass,
        Self::HighPass,
        Self::Notch,
        Self::AllPass,
    ];

    /// `true` for the types that take `gain_db` (and require it): peaking and the shelves.
    pub const fn has_gain(self) -> bool {
        matches!(self, Self::Peaking | Self::LowShelf | Self::HighShelf)
    }

    /// The kebab-case name, as serialised.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Peaking => "peaking",
            Self::LowShelf => "low-shelf",
            Self::HighShelf => "high-shelf",
            Self::LowPass => "low-pass",
            Self::HighPass => "high-pass",
            Self::Notch => "notch",
            Self::AllPass => "all-pass",
        }
    }

    /// Parses the kebab-case name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }
}

impl fmt::Display for EqFilterType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One filter of a preset.
#[derive(Debug, Clone, PartialEq)]
pub struct EqFilter {
    pub filter_type: EqFilterType,
    /// Corner, centre or shelf midpoint in Hz (the prototype's `w0`).
    pub freq_hz: f64,
    /// RBJ cookbook `Q` for every type, shelves included; [`EQ_DEFAULT_Q`] when omitted.
    pub q: f64,
    /// Gain in dB; `Some` exactly for [`EqFilterType::has_gain`] types.
    pub gain_db: Option<f64>,
    /// Channel position tokens the filter applies to; `None` applies it to every channel.
    /// A token matches every channel with that position label (e.g. repeated `MONO`), so a filter follows
    /// the label, not the slot (`Design.md §3.4`).
    pub channels: Option<Vec<String>>,
}

/// Why a filter value is not accepted.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum FilterProblem {
    #[error("freq_hz {0} is outside {EQ_FREQ_MIN_HZ} to {EQ_FREQ_MAX_HZ}")]
    FreqOutOfRange(f64),
    #[error("q {0} is outside {EQ_Q_MIN} to {EQ_Q_MAX}")]
    QOutOfRange(f64),
    #[error("gain_db {0} is outside {EQ_GAIN_MIN_DB} to {EQ_GAIN_MAX_DB}")]
    GainOutOfRange(f64),
    #[error("gain_db is required for {0}")]
    GainRequired(EqFilterType),
    #[error("gain_db is not accepted for {0}")]
    GainNotAllowed(EqFilterType),
    #[error("channels is empty (omit it to apply the filter to every channel)")]
    NoChannels,
}

impl EqFilter {
    /// A filter of `filter_type` at `freq_hz` with [`EQ_DEFAULT_Q`], no gain, on every channel.
    pub fn new(filter_type: EqFilterType, freq_hz: f64) -> Self {
        Self {
            filter_type,
            freq_hz,
            q: EQ_DEFAULT_Q,
            gain_db: None,
            channels: None,
        }
    }

    /// Checks the accepted ranges, the `gain_db` rule and a non-empty `channels` list.
    pub fn validate(&self) -> Result<(), FilterProblem> {
        if !(EQ_FREQ_MIN_HZ..=EQ_FREQ_MAX_HZ).contains(&self.freq_hz) {
            return Err(FilterProblem::FreqOutOfRange(self.freq_hz));
        }
        if !(EQ_Q_MIN..=EQ_Q_MAX).contains(&self.q) {
            return Err(FilterProblem::QOutOfRange(self.q));
        }
        match (self.filter_type.has_gain(), self.gain_db) {
            (true, None) => return Err(FilterProblem::GainRequired(self.filter_type)),
            (false, Some(_)) => return Err(FilterProblem::GainNotAllowed(self.filter_type)),
            (true, Some(g)) if !(EQ_GAIN_MIN_DB..=EQ_GAIN_MAX_DB).contains(&g) => {
                return Err(FilterProblem::GainOutOfRange(g));
            }
            _ => {}
        }
        if self.channels.as_ref().is_some_and(|c| c.is_empty()) {
            return Err(FilterProblem::NoChannels);
        }
        Ok(())
    }

    /// `true` when the filter has no effect at any rate (peaking or shelf at 0 dB) and is dropped at
    /// compile time.
    pub fn is_flat(&self) -> bool {
        self.filter_type.has_gain() && self.gain_db == Some(0.0)
    }

    /// `true` when the filter applies to channel position `position`.
    pub fn applies_to(&self, position: &str) -> bool {
        self.channels
            .as_ref()
            .is_none_or(|c| c.iter().any(|t| t == position))
    }

    /// The frequency the section is designed for at `rate`: `freq_hz`, clamped to
    /// [`EQ_FC_CLAMP_FRACTION`] × the rate.
    pub fn design_freq_hz(&self, rate: PcmRateHz) -> f64 {
        self.freq_hz
            .min(EQ_FC_CLAMP_FRACTION * f64::from(rate.get()))
    }

    /// `true` when [`Self::design_freq_hz`] differs from `freq_hz` at `rate` (`config explain` warns).
    pub fn is_clamped_at(&self, rate: PcmRateHz) -> bool {
        self.design_freq_hz(rate) < self.freq_hz
    }

    /// What is worth a warning when the filter runs under `phase = "linear"` (`config explain` and
    /// validation report it by key path, like [`Self::is_clamped_at`]): an all-pass has no effect, and any
    /// other type with `freq_hz / q` below [`EQ_LINEAR_MIN_BANDWIDTH_HZ`] is realised with a larger error.
    /// Never an error: the filter stays valid in both modes. Flat filters (dropped at compile time) are
    /// not reported.
    pub fn linear_warning(&self) -> Option<LinearWarning> {
        if self.is_flat() {
            return None;
        }
        if self.filter_type == EqFilterType::AllPass {
            return Some(LinearWarning::AllPass);
        }
        let bandwidth_hz = self.freq_hz / self.q;
        (bandwidth_hz < EQ_LINEAR_MIN_BANDWIDTH_HZ).then_some(LinearWarning::NarrowBand {
            bandwidth_hz,
            // Worst measured error by bandwidth class (5-10 Hz: 2.64 dB, 10-20 Hz: 0.96 dB).
            max_error_db: if bandwidth_hz >= 10.0 { 1.0 } else { 2.7 },
        })
    }

    /// Analog prototype magnitude `|H(j 2 pi f)|` at `freq_hz` (rate independent, unclamped `freq_hz`).
    ///
    /// RBJ cookbook transfer functions with `s` normalised to `w0 = 2 pi freq_hz`, `A = 10^(gain_db/40)`:
    /// peaking `(s^2 + s A/Q + 1) / (s^2 + s/(A Q) + 1)`; low shelf
    /// `A (s^2 + s sqrt(A)/Q + A) / (A s^2 + s sqrt(A)/Q + 1)`; high shelf
    /// `A (A s^2 + s sqrt(A)/Q + 1) / (s^2 + s sqrt(A)/Q + A)`; low-pass `1 / D`, high-pass `s^2 / D`,
    /// notch `(s^2 + 1) / D`, all-pass `(s^2 - s/Q + 1) / D` with `D = s^2 + s/Q + 1`.
    pub fn prototype_magnitude(&self, freq_hz: f64) -> f64 {
        Prototype::of(self.filter_type, self.q, self.gain_db.unwrap_or(0.0))
            .magnitude(freq_hz / self.freq_hz)
    }

    /// The realised section at `rate` (matched design at [`Self::design_freq_hz`], see [`SvfSection`]).
    ///
    /// # Panics
    /// If `rate` is below [`EQ_MIN_RATE_HZ`] ([`CompiledEq::compile`] returns an error instead).
    pub fn section(&self, rate: PcmRateHz) -> Result<SvfSection, FilterProblem> {
        self.validate()?;
        assert!(
            rate.get() >= EQ_MIN_RATE_HZ,
            "EQ running rate {} Hz is below {EQ_MIN_RATE_HZ} Hz",
            rate.get()
        );
        Ok(design::design(self, rate))
    }
}

/// The realised section of `filter` at `rate` without the EQ's parameter limits (`validate` is skipped): for
/// stages with their own limits (loudness). The caller guarantees finite, positive F and Q and a finite gain.
///
/// # Panics
/// If `rate` is below [`EQ_MIN_RATE_HZ`].
pub(crate) fn section_unchecked(filter: &EqFilter, rate: PcmRateHz) -> SvfSection {
    assert!(
        rate.get() >= EQ_MIN_RATE_HZ,
        "EQ running rate {} Hz is below {EQ_MIN_RATE_HZ} Hz",
        rate.get()
    );
    design::design(filter, rate)
}

/// Analog prototype magnitude of a filter list at one channel position: the product of the prototypes of
/// the filters that apply to `position`. For a plot of primary + overlay, multiply the two results
/// (or pass the concatenated list). Filters are not validated here.
pub fn prototype_magnitude(filters: &[EqFilter], position: &str, freq_hz: f64) -> f64 {
    filters
        .iter()
        .filter(|f| f.applies_to(position))
        .map(|f| f.prototype_magnitude(freq_hz))
        .product()
}

/// Which slot a filter list came from (error reporting); the wire value of `audigma set eq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EqSlot {
    Primary,
    Overlay,
}

impl fmt::Display for EqSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Primary => "primary",
            Self::Overlay => "overlay",
        })
    }
}

/// Why [`CompiledEq::compile`] refused its inputs.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum EqError {
    #[error("{slot} EQ has {count} filters; at most {EQ_MAX_FILTERS_PER_PRESET} are allowed")]
    TooManyFilters { slot: EqSlot, count: usize },
    #[error("{slot} EQ filter {index}: {problem}")]
    InvalidFilter {
        slot: EqSlot,
        index: usize,
        problem: FilterProblem,
    },
    #[error("{slot} EQ filter {index}: channel `{token}` is not an input channel position")]
    UnknownChannel {
        slot: EqSlot,
        index: usize,
        token: String,
    },
    #[error("EQ needs at least one channel position")]
    NoChannels,
    #[error("EQ running rate {0} Hz is below {EQ_MIN_RATE_HZ} Hz")]
    RateTooLow(u32),
    #[error("fixed EQ preamp {0} dB is not finite")]
    InvalidPreamp(f64),
    #[error("linear-phase EQ filter: {0}")]
    Fir(#[from] crate::convolution::ConvolutionError),
}

/// An analog biquad `(n2 s^2 + n1 s + n0) / (d2 s^2 + d1 s + d0)` in `s` normalised to `w0`.
#[derive(Debug, Clone, Copy)]
struct Prototype {
    n: [f64; 3],
    d: [f64; 3],
}

impl Prototype {
    /// The RBJ prototype of `filter_type` (see [`EqFilter::prototype_magnitude`]); coefficients are
    /// `[s^2, s, 1]`.
    fn of(filter_type: EqFilterType, q: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let sa = a.sqrt();
        let (n, d) = match filter_type {
            EqFilterType::Peaking => ([1.0, a / q, 1.0], [1.0, 1.0 / (a * q), 1.0]),
            EqFilterType::LowShelf => ([a, a * sa / q, a * a], [a, sa / q, 1.0]),
            EqFilterType::HighShelf => ([a * a, a * sa / q, a], [1.0, sa / q, a]),
            EqFilterType::LowPass => ([0.0, 0.0, 1.0], [1.0, 1.0 / q, 1.0]),
            EqFilterType::HighPass => ([1.0, 0.0, 0.0], [1.0, 1.0 / q, 1.0]),
            EqFilterType::Notch => ([1.0, 0.0, 1.0], [1.0, 1.0 / q, 1.0]),
            EqFilterType::AllPass => ([1.0, -1.0 / q, 1.0], [1.0, 1.0 / q, 1.0]),
        };
        Self { n, d }
    }

    /// `|H(j x)|^2` at normalised frequency `x = f / f0`.
    fn magnitude_sq(&self, x: f64) -> f64 {
        let x2 = x * x;
        let quad = |c: &[f64; 3]| {
            let re = c[2] - c[0] * x2;
            let im = c[1] * x;
            re * re + im * im
        };
        quad(&self.n) / quad(&self.d)
    }

    fn magnitude(&self, x: f64) -> f64 {
        self.magnitude_sq(x).sqrt()
    }
}

#[cfg(test)]
mod linear_tests;
#[cfg(test)]
mod tests;
