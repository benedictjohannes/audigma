//! `audigma-dsp`: Pure numerical processing, strongly typed rate domains, filter/modulator tables,
//! and PCM/DSD DSP primitives (`Design.md §1`, `§4`).
//!
//! Zero OS, file, or network I/O dependencies.

pub mod config;
pub mod convolution;
pub mod crossfeed;
pub mod dc_blocker;
pub mod defaults;
pub mod eq;
pub mod fir;
pub mod ftz;
pub mod limiter;
pub mod loudness;
mod mem;
pub mod modulator;
pub mod quantizer;
pub mod rates;
pub mod tables;
#[cfg(test)]
mod tables_tests;
pub mod volume;

pub use tables::{
    CrfbCoefficients, CrfbCoefficients5, CrfbCoefficients7, HALFBAND_MAX_STAGES, HalfBandTaps,
    SRC_ASRC_PHASES, SRC_CUTOFF, SRC_KAISER_BETA, SRC_PASS_EDGE, SRC_STOP_EDGE, SRC_TAPS_UNITY,
    get_crfb5_coefficients, get_crfb7_coefficients, get_halfband_minimum_taps,
    get_halfband_odd_taps, get_interpolation_stage_filter,
};

pub use config::{
    Apodization, AppliedApodization, DitherType, DspConfiguration, FilterPhase, ModulatorNtf,
    OverloadPolicy, SampleFormat, StreamSpec, TargetFormat, TargetRateSpec,
};
pub use crossfeed::{
    CROSSFEED_CUTOFF_MAX_HZ, CROSSFEED_CUTOFF_MIN_HZ, CROSSFEED_FEED_MAX_DB, CROSSFEED_FEED_MIN_DB,
    CROSSFEED_MIN_RATE_HZ, Complex, Crossfeed, CrossfeedParams, CrossfeedProblem,
    CrossfeedResponse, CrossfeedState, CrossfeedVariant, OnePoleSection, OnePoleState,
};
pub use dc_blocker::{DC_BLOCKER_CORNER_HZ, DcBlocker};
pub use defaults::{
    DEFAULT_MODULATOR_ORDER, DEFAULT_SAFETY_MARGIN_DB, DSD_IDLE_BYTE, DSD_IDLE_U32_BE,
    FILTER_REJECTION_TARGET_DB, TWO_PASS_TOLERANCE_DB,
};
pub use eq::{
    Biquad, CompiledEq, EQ_CROSSFADE_SECONDS, EQ_DEFAULT_Q, EQ_FC_CLAMP_FRACTION, EQ_FREQ_MAX_HZ,
    EQ_FREQ_MIN_HZ, EQ_GAIN_MAX_DB, EQ_GAIN_MIN_DB, EQ_LINEAR_GRID_OVERSAMPLING,
    EQ_LINEAR_KAISER_BETA, EQ_LINEAR_MIN_BANDWIDTH_HZ, EQ_MAX_FILTERS_PER_PRESET,
    EQ_MAX_SECTIONS_PER_CHANNEL, EQ_MIN_RATE_HZ, EQ_Q_MAX, EQ_Q_MIN, EqChannelChain, EqError,
    EqFilter, EqFilterType, EqSlot, FilterProblem, GRAPHIC_SLIDER_LIMIT_DB, GraphicBand,
    GraphicLayout, LinearWarning, PreampMode, Realisation, SvfSection, SvfState, eq_fade_samples,
    linear_delay_samples, linear_stage_delay_samples, linear_taps, prototype_magnitude,
    render_linear_taps,
};
pub use fir::{
    DSD_BYTE_TO_FLOATS, FirError, HalfBandCascade, HalfBandDecimationCascade,
    HalfBandDecimationStage, HalfBandStage, PolyphaseInterpolationStage, PolyphaseMode,
    PolyphaseResampler, SRC_MAX_RATIONAL_PHASES, src_band_limit_scale, src_prototype,
    src_taps_for_scale, unpack_dsd_bytes_to_floats,
};
pub use ftz::ScopedFtzDaz;
pub use limiter::{
    LIMITER_ATTACK_S, LIMITER_RELEASE_S, Limiter, LimiterConfig, LimiterStats, LinkHistory,
    PCM_LIMITER_CEILING, dsd_limiter_ceiling,
};
pub use modulator::{
    CrfbCore, CrfbCore5, CrfbCore7, CrfbModulator, CrfbModulator5, CrfbModulator7,
    GenericCrfbModulator, Modulator, ModulatorError, STABILITY_THRESHOLD, TpdfDither,
    max_stable_input_dbfs,
};
pub use quantizer::{DEFAULT_PCM_DITHER_SEED, PCM_DITHER_AMPLITUDE_LSB, PcmQuantizer};
pub use rates::{
    DEFAULT_AUDIO_BASEBAND_HZ, DsdBitRateHz, DsdMultiplier, PcmRateHz, RateFamily,
    TransportFrameRateHz, select_dsd_intermediate_rate,
};
pub use volume::{
    DEFAULT_SOFTWARE_MIN_DB, MAX_VOLUME_DB, MIN_VOLUME_DB, VolumeLevel, alsamixer_db_to_percentage,
    alsamixer_percentage_to_db,
};
