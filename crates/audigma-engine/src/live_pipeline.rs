//! Real-time live audio streaming pipeline runner (`Design.md §1`, `§3.1–§3.4`, `§4.5`).
//!
//! Orchestrates live streaming daemon execution:
//! - Connects audio input (`PipeWireVirtualSink` or `AlsaCapture`) to output (`PipeWirePcmOutput` or `AlsaAudioOutput`).
//! - Decoupled through an SPSC ring buffer (`AudioSpscQueue`) with monotonic generation tags (`u64`).
//! - One persistent DSP worker per channel, dispatched before channel DSP:
//!   - Raw DSD unpacking/decimation or high-rate PCM decimation.
//!   - Pre-modulator gain and dynamic runtime volume.
//!   - Low-rate baseband polyphase SRC/ASRC with worker-local history and phase.
//!   - Power-of-two half-band FIR interpolation cascade ($2^K$).
//!   - 5th/7th-order CRFB Delta-Sigma Modulator for DSD output.
//! - Shared clock-drift control and click-free lifecycle decisions (`LifecycleController`).
//! - Coordinator-side transport packing, PCM quantization, and device writes.
//! - Real-time thread priority acquisition with graceful fallback.
//! - Monitored live telemetry exported via shared state.

use crate::asrc::{ClockDriftConfig, ClockDriftController, ClockDriftError, DriftMode};
use crate::convolution::ConvolutionBank;
use crate::crossfeed_slew::CrossfeedSlew;
use crate::eq_resolver::{EqResolver, EqSlot};
use crate::gain_slew::GainSlew;
use crate::hooks::HookControls;
use crate::late::{HeadroomSource, LateCounterSource, LateCounters, LateTileMonitor};
use crate::latency::{LatencyReport, PipelineLatency};
use crate::lifecycle::{
    BlockAction, FrameGain, IdleCarrierFormat, LifecycleController, LifecycleState,
};
use crate::loop_timing::{LoopProbe, LoopTimingMonitor, LoopTimingTelemetry};
use crate::loudness_slew::{LoudnessSettings, LoudnessSlew, LoudnessTarget};
use crate::pipeline_topology::PipelineTopology;
use crate::processor::TileProcessor;
use crate::traits::DsdDecodeConfig;
use crate::traits::{AudioInput, AudioOutput, EngineError};
use crate::transport::{pack_and_write_stereo_dsd, write_output_all};
use crate::worker::TileProcessorExtras;
use crate::worker::{
    InputDspConfig, InputResampling, InputTileControls, SharedLimiterStats, TargetDsdConfig,
    WorkerSetup,
};
use audigma_dsp::LimiterStats;
use audigma_dsp::VolumeLevel;
use audigma_dsp::config::{SampleFormat, TargetRateSpec};
use audigma_dsp::crossfeed::{CrossfeedParams, CrossfeedProblem, CrossfeedVariant};
use audigma_dsp::ftz::ScopedFtzDaz;
use audigma_dsp::rates::PcmRateHz;
use audigma_dsp::{CompiledEq, PcmQuantizer, PreampMode};
use audigma_format::dop::DopPacker;
use audigma_format::dsd_u32::STEREO_DSD_U32_FRAME_BYTES;
use audigma_settings::{ResolvedPipelinePlan, Settings};
use rtrb::{Consumer, Producer, RingBuffer};
use smallvec::SmallVec;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Frames per tile at the cascade input rate: the live loop's dispatch size (and the one
/// [`LivePipeline::latency`] builds its pool with).
const TILE_BASEBAND_FRAMES: usize = 256;

/// Number of channel slices stored inline by the live loop's scratch lists.
///
/// Typical 2/6/8-channel streams stay entirely on the stack; larger counts spill
/// to the heap rather than imposing a hard channel limit.
const INLINE_CHANNELS: usize = 16;

type ChannelMutSlices<'a> = SmallVec<[&'a mut [f64]; INLINE_CHANNELS]>;
type ChannelSlices<'a> = SmallVec<[&'a [f64]; INLINE_CHANNELS]>;
type DsdMutSlices<'a> = SmallVec<[&'a mut [u8]; INLINE_CHANNELS]>;
type DsdSlices<'a> = SmallVec<[&'a [u8]; INLINE_CHANNELS]>;

/// Sentinel stored in `volume_percent` when the user selected a dB value instead
/// of a percentage. `NaN` is never a valid percentage.
const PERCENT_UNSET_BITS: u64 = f64::NAN.to_bits();

/// Sentinel stored in `disconnect_duration_ms` when the daemon is connected.
const DISCONNECT_NONE: u64 = u64::MAX;

#[inline]
fn load_f64(value: &AtomicU64) -> f64 {
    f64::from_bits(value.load(Ordering::Relaxed))
}

#[inline]
fn store_f64(value: &AtomicU64, v: f64) {
    value.store(v.to_bits(), Ordering::Relaxed);
}

/// High-level daemon state exposed over telemetry and the control socket.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum DaemonState {
    Stopped,
    WaitingForDevice,
    Preparing,
    Priming,
    Running,
    DrainingMuting,
    Reconfiguring,
    Recovering,
    DeviceLost,
    /// Pipeline torn down and device released; the process, control socket and lock stay up.
    Paused,
}

impl DaemonState {
    /// Stable human/JSON-facing name for this state.
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::WaitingForDevice => "WaitingForDevice",
            Self::Preparing => "Preparing",
            Self::Priming => "Priming",
            Self::Running => "Running",
            Self::DrainingMuting => "DrainingMuting",
            Self::Reconfiguring => "Reconfiguring",
            Self::Recovering => "Recovering",
            Self::DeviceLost => "DeviceLost",
            Self::Paused => "Paused",
        }
    }

    #[inline]
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::WaitingForDevice,
            2 => Self::Preparing,
            3 => Self::Priming,
            4 => Self::Running,
            5 => Self::DrainingMuting,
            6 => Self::Reconfiguring,
            7 => Self::Recovering,
            8 => Self::DeviceLost,
            9 => Self::Paused,
            _ => Self::Stopped,
        }
    }
}

impl std::fmt::Display for DaemonState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<LifecycleState> for DaemonState {
    fn from(state: LifecycleState) -> Self {
        match state {
            LifecycleState::Stopped => Self::Stopped,
            LifecycleState::Preparing => Self::Preparing,
            LifecycleState::Priming => Self::Priming,
            LifecycleState::Running => Self::Running,
            LifecycleState::DrainingMuting => Self::DrainingMuting,
            LifecycleState::Reconfiguring => Self::Reconfiguring,
            LifecycleState::Recovering => Self::Recovering,
            LifecycleState::DeviceLost => Self::DeviceLost,
        }
    }
}

/// Active volume control strategy for the live daemon.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DaemonVolumeMode {
    Software,
    Hardware,
    None,
}

impl DaemonVolumeMode {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::Hardware => "hardware",
            Self::None => "none",
        }
    }

    #[inline]
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Hardware,
            2 => Self::None,
            _ => Self::Software,
        }
    }

    /// The user volume (dB) applied as PCM gain. Only software mode scales the signal:
    /// hardware mode drives the DAC mixer instead, and `none` keeps the output at 0 dB. The
    /// volume is still stored in every mode (IPC, persisted state), it just has no effect here.
    #[inline]
    pub fn digital_volume_db(self, volume_db: f64) -> f64 {
        match self {
            Self::Software => volume_db,
            Self::Hardware | Self::None => 0.0,
        }
    }

    /// Whether mute silences the PCM signal. Hardware mode mutes the DAC mixer instead; `none`
    /// has no mixer, so mute still works there.
    #[inline]
    pub fn mutes_digitally(self) -> bool {
        self != Self::Hardware
    }
}

impl std::fmt::Display for DaemonVolumeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Active output transport format for the live daemon.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DaemonOutputFormat {
    Pcm,
    Dsd,
}

impl DaemonOutputFormat {
    #[inline]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pcm => "pcm",
            Self::Dsd => "dsd",
        }
    }

    #[inline]
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Dsd,
            _ => Self::Pcm,
        }
    }
}

impl std::fmt::Display for DaemonOutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether the running (desired) configuration matches the daemon's config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigState {
    Saved,
    Unsaved,
}

/// Configuration status a daemon publishes for `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigStatus {
    pub revision: u64,
    pub state: ConfigState,
    pub pending_restart: Vec<String>,
    pub eq: EqSelection,
    pub convolution: ConvolutionSelection,
}

/// EQ selection of the running configuration (published by the config owner with `ConfigStatus`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EqSelection {
    pub enabled: bool,
    /// Preset in the primary slot; `None` when the slot is off.
    pub primary: Option<String>,
    /// Preset in the overlay slot; `None` when the slot is off.
    pub overlay: Option<String>,
    /// False when the overlay is off or names the primary's preset (then it is ignored).
    pub overlay_active: bool,
}

/// `status` view of the EQ.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EqStatus {
    pub enabled: bool,
    pub primary: Option<String>,
    pub overlay: Option<String>,
    pub overlay_active: bool,
    /// Auto-preamp of the chain the streaming loop runs now, in dB; `None` when no chain runs
    /// (no stream, no slot set, `enabled = false`, or only flat filters).
    pub preamp_db: Option<f64>,
}

/// What the crossfeed stage does ([`DaemonControlHandle::crossfeed_status`]).
///
/// The values describe the stage at the end of the most recent dispatch of the streaming loop; they are
/// inactive and 0 dB while no stream runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossfeedStatus {
    /// The stage ran (or glided, also out to the bypass) in the most recent dispatch.
    pub active: bool,
    /// The target parameters; `None` when the stage is switched off.
    pub params: Option<CrossfeedParams>,
    /// Preamp of the design the stage ends the most recent dispatch with, dB, at most 0.
    pub preamp_db: f64,
}

impl CrossfeedStatus {
    /// The `status` view: `None` while the stage is off and not running (nothing to report).
    pub fn telemetry(&self) -> Option<CrossfeedTelemetry> {
        (self.params.is_some() || self.active).then(|| CrossfeedTelemetry {
            enabled: self.params.is_some(),
            active: self.active,
            variant: self.params.map(|p| p.variant),
            cutoff_hz: self.params.map(|p| p.cutoff_hz),
            feed_db: self.params.map(|p| p.feed_db),
            preamp_db: self.preamp_db,
        })
    }
}

/// `status` view of the crossfeed stage ([`DaemonTelemetry::crossfeed`]).
///
/// The parameters are those of the target ([`CrossfeedStatus::params`]), so they are absent while
/// the stage glides out after being switched off.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CrossfeedTelemetry {
    /// The stage is switched on.
    pub enabled: bool,
    /// The stage ran (or glided) in the most recent dispatch.
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<CrossfeedVariant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_db: Option<f64>,
    /// Preamp of the realised design, dB, at most 0.
    pub preamp_db: f64,
}

/// Loudness compensation state of the running stage (`None` in [`DaemonTelemetry::loudness`] when the
/// stage is off and fully dropped out).
///
/// The values describe the stage at the end of the most recent dispatch of the streaming loop. They
/// are 0 (and the reference resolves on the software curve) while no stream runs.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LoudnessStatus {
    /// The stage is switched on (`false` while it glides out).
    pub enabled: bool,
    /// The reference volume resolved in dB on the active volume curve.
    pub reference_db: f64,
    /// Current slewed level offset (user volume minus reference), dB, at most 0.
    pub level_db: f64,
    /// Realised peak boost of the applied bank, dB.
    pub peak_boost_db: f64,
    /// Preamp attenuation applied for the boost, dB, at most 0.
    pub preamp_db: f64,
}

/// Live engine runtime telemetry snapshot.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DaemonTelemetry {
    pub state: DaemonState,
    /// Set while `state` is `Paused`.
    pub pause_reason: Option<PauseReason>,
    /// PCM rate entering the DSP; for DSD input the intermediate (decimated) rate.
    pub input_rate_hz: u32,
    /// Bit rate of the DSD input stream, `None` for PCM input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_dsd_bit_rate_hz: Option<u32>,
    pub output_format: DaemonOutputFormat,
    pub output_rate_hz: u32,
    /// Active interpolation filter, e.g. `"linear, apodization off"`.
    pub filter: String,
    pub volume_db: f64,
    pub volume_percent: f64,
    pub volume_mode: DaemonVolumeMode,
    pub is_muted: bool,
    pub preamp_db: f64,
    /// Modulator profile headroom `L - M` in dB (0 for PCM targets).
    #[serde(default)]
    pub profile_headroom_db: f64,
    /// Decimator gain `[input.dsd] gain_db`; `None` for PCM input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsd_gain_db: Option<f64>,
    /// `preamp_db + profile_headroom_db + dsd_gain_db` (volume excluded).
    #[serde(default)]
    pub configured_gain_db: f64,
    pub total_input_frames: u64,
    pub total_output_frames: u64,
    pub queue_fill_pct: f64,
    #[serde(default)]
    pub buffer_fill_ms: f64,
    /// Drift handling resolved for the current stream (`Design.md §1.5`).
    #[serde(default)]
    pub asrc_mode: DriftMode,
    /// Correction applied by the ASRC in ppm (0 unless `asrc_mode` is `correct`).
    #[serde(default)]
    pub asrc_correction_ppm: f64,
    /// Measured clock offset in ppm, once the estimator window is valid.
    #[serde(default)]
    pub drift_estimate_ppm: Option<f64>,
    pub overload_count: u64,
    /// The safety limiter of the running pipeline; `None` while no stream runs or the limiter is
    /// off (`[gain] limiter`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limiter: Option<LimiterTelemetry>,
    /// PCM samples above full scale per channel in this run, before dither: clipped for integer
    /// formats, passed on verbatim for float ones. `None` while no stream runs or for DSD targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcm_overs: Option<Vec<u64>>,
    pub xrun_count: u64,
    pub generation: u64,
    /// Configuration file of the daemon; `None` until the daemon sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<std::path::PathBuf>,
    /// The EQ selection; `None` until the config owner published a status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<EqStatus>,
    /// The loudness stage; `None` when it is off and fully dropped out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<LoudnessStatus>,
    /// The crossfeed stage; `None` when it is off and fully glided out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfeed: Option<CrossfeedTelemetry>,
    /// The convolution stage: the selection, and the running filter while a stream uses it.
    /// `None` when nothing is selected and no stream runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convolution: Option<ConvolutionTelemetry>,
    /// Where the running pipeline delays the signal; `None` while no stream runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<LatencyTelemetry>,
    /// The end-to-end delay the input publishes to its sources (the PipeWire sink's playback
    /// latency); `None` while no stream runs or the input publishes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_latency: Option<ReportedLatencyTelemetry>,
    /// Revision of the desired settings; bumped by every change, whatever its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_state: Option<ConfigState>,
    /// Keys whose desired value waits for a daemon restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_restart: Vec<String>,
    /// Seconds since the daemon process started (survives rate switches).
    pub daemon_uptime_secs: u64,
    /// Seconds since the current pipeline was built (resets on rate switch,
    /// together with the frame counters).
    pub stream_uptime_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disconnect_duration_ms: Option<u64>,
    #[serde(default)]
    pub empty_polls: u64,
    #[serde(default)]
    pub idle_entries: u64,
    #[serde(default)]
    pub idle_tiles: u64,
    #[serde(default)]
    pub dropped_chunks: u64,
    #[serde(default)]
    pub processed_chunks: u64,
    #[serde(default)]
    pub asrc_starvations: u64,
    #[serde(default)]
    pub asrc_overruns: u64,
    #[serde(default)]
    pub asrc_fault_active: bool,
    #[serde(default)]
    pub rate_switch_count: u64,
    /// PipeWire graph clock rate seen by the output stream; `None` off PipeWire or before the
    /// first cycle. Differs from `output_rate_hz` when PipeWire resamples the output.
    #[serde(default)]
    pub graph_rate_hz: Option<u32>,
    #[serde(default)]
    pub max_dsp_tile_us: u64,
    #[serde(default)]
    pub late_dsp_tiles: u64,
}

/// Lock-free telemetry storage shared with the IPC thread.
///
/// The live audio loop only ever touches atomics here. The one remaining mutex
/// guards the device target string, which is written by the daemon supervisor
/// and read by the IPC thread, never by the streaming loop.
struct TelemetryState {
    state: AtomicU8,
    input_rate_hz: AtomicU32,
    /// DSD input bit rate; `0` for PCM input.
    input_dsd_bit_rate_hz: AtomicU32,
    output_format: AtomicU8,
    output_rate_hz: AtomicU32,
    filter: Mutex<String>,
    preamp_db: AtomicU64,
    profile_headroom_db: AtomicU64,
    /// NaN encodes "PCM input" (no decimator).
    dsd_gain_db: AtomicU64,
    volume_db: AtomicU64,
    volume_percent: AtomicU64,
    /// Configured `[input.dsd] gain_db`, published by the daemon (`preamp_db` and
    /// `profile_headroom_db` above double as the live values of the other configured gains).
    live_dsd_gain_db: AtomicU64,
    /// Whether [`DaemonControlHandle::set_live_gains`] was called; until then a streaming run
    /// seeds the gains from its own plan, so the modulator headroom is never missing.
    live_gains_published: AtomicBool,
    total_input_frames: AtomicU64,
    total_output_frames: AtomicU64,
    queue_fill_pct: AtomicU64,
    buffer_fill_ms: AtomicU64,
    asrc_mode: AtomicU8,
    asrc_correction_ppm: AtomicU64,
    /// NaN encodes "no estimate".
    drift_estimate_ppm: AtomicU64,
    overload_count: AtomicU64,
    xrun_count: AtomicU64,
    stream_uptime_secs: AtomicU64,
    device_target: Mutex<Option<String>>,
    /// Set once by the daemon at startup.
    config_path: std::sync::OnceLock<std::path::PathBuf>,
    /// Written by the daemon's configuration handling, never by the streaming loop.
    config_status: Mutex<Option<ConfigStatus>>,
    disconnect_duration_ms: AtomicU64,
    empty_polls: AtomicU64,
    idle_entries: AtomicU64,
    idle_tiles: AtomicU64,
    dropped_chunks: AtomicU64,
    processed_chunks: AtomicU64,
    asrc_starvations: AtomicU64,
    asrc_overruns: AtomicU64,
    asrc_fault_active: AtomicBool,
    rate_switch_count: AtomicU64,
    /// 0 encodes "unknown".
    graph_rate_hz: AtomicU32,
    max_dsp_tile_us: AtomicU64,
    late_dsp_tiles: AtomicU64,
}

/// Why the daemon is (or is about to be) paused.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PauseReason {
    /// A client or the tray asked for it.
    Requested = 1,
    /// `[output] device_wait_expiry = "pause"` and the device wait ran out.
    DeviceWaitExpired = 2,
}

impl PauseReason {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Requested),
            2 => Some(Self::DeviceWaitExpired),
            _ => None,
        }
    }
}

/// Pause/resume request flags shared between control clients and the supervisor.
#[derive(Default)]
struct PauseResume {
    pause_requested: AtomicBool,
    pause_reason: AtomicU8,
    resume_requested: AtomicBool,
    /// The supervisor should end the session and start a new one (a `session`-tier apply).
    session_restart_requested: AtomicBool,
    /// The streaming loop should drain and return [`StreamExitReason::Rebuild`].
    rebuild_requested: AtomicBool,
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How often a blocked pause/resume request polls for the supervisor's answer.
const PAUSE_RESUME_POLL: Duration = Duration::from_millis(10);

/// Shared control and telemetry state handle for the live daemon.
#[derive(Clone)]
pub struct DaemonControlHandle {
    pub running: Arc<AtomicBool>,
    pub generation: Arc<AtomicU64>,
    volume_db: Arc<AtomicU64>,
    volume_percent: Arc<AtomicU64>,
    volume_mode: Arc<AtomicU8>,
    is_muted: Arc<AtomicBool>,
    telemetry: Arc<TelemetryState>,
    lifecycle: Arc<PauseResume>,
    daemon_start: Instant,
    eq: Arc<EqChannel>,
    loudness: Arc<LoudnessChannel>,
    crossfeed: Arc<CrossfeedChannel>,
    stream: Arc<StreamChannel>,
}

/// [`LoudnessSettings`] as atomics: the apply thread stores, the streaming loop loads once per tile.
/// The fields are independent (a torn read between two stores only mixes two adjacent settings, and the
/// stage slews toward whatever it reads). That includes `reference` and `reference_is_percent`: a read
/// between their two stores resolves the new number on the old unit for one tile, a level step the
/// slew turns into a glide.
///
/// The `published_*` fields run the other way: the streaming loop stores once per tile
/// ([`Self::publish`]) and `get_telemetry` reads them ([`Self::status`]).
struct LoudnessChannel {
    enabled: AtomicBool,
    /// dB or percent, by `reference_is_percent`.
    reference: AtomicU64,
    reference_is_percent: AtomicBool,
    strength: AtomicU64,
    cap_db: AtomicU64,
    /// The stage has controls (is not fully dropped out) in the last published tile.
    published_active: AtomicBool,
    /// The reference resolved on the active volume curve, dB (f64 bits); NaN while no run publishes.
    published_reference_db: AtomicU64,
    published_level_db: AtomicU64,
    published_peak_boost_db: AtomicU64,
    published_preamp_db: AtomicU64,
}

impl LoudnessChannel {
    fn new() -> Self {
        let d = LoudnessSettings::default();
        let mut channel = Self {
            enabled: AtomicBool::new(d.enabled),
            reference: AtomicU64::new(0),
            reference_is_percent: AtomicBool::new(false),
            strength: AtomicU64::new(d.strength.to_bits()),
            cap_db: AtomicU64::new(d.cap_db.to_bits()),
            published_active: AtomicBool::new(false),
            published_reference_db: AtomicU64::new(0),
            published_level_db: AtomicU64::new(0),
            published_peak_boost_db: AtomicU64::new(0),
            published_preamp_db: AtomicU64::new(0),
        };
        let (reference, is_percent) = match d.reference {
            VolumeLevel::Db(db) => (db, false),
            VolumeLevel::Percent(pct) => (pct, true),
        };
        *channel.reference.get_mut() = reference.to_bits();
        *channel.reference_is_percent.get_mut() = is_percent;
        channel.clear_published();
        channel
    }

    /// Publishes the controller's state at the end of the tile the loop just dispatched: the slewed
    /// level, the realised peak boost and the preamp the dispatch's ramp ends at. The workers apply
    /// the bank one tile behind the controller's targets but ramp to exactly these end values within
    /// that dispatch, so the status describes the stage at the end of the most recent dispatch.
    /// `active` is false when the stage returned no controls (idle). No allocation.
    fn publish(&self, active: bool, reference_db: f64, slew: &LoudnessSlew) {
        store_f64(&self.published_reference_db, reference_db);
        store_f64(&self.published_level_db, slew.level_db().unwrap_or(0.0));
        store_f64(&self.published_peak_boost_db, slew.peak_boost_db());
        store_f64(&self.published_preamp_db, slew.preamp_db());
        self.published_active.store(active, Ordering::Release);
    }

    /// Forgets the published values (a run ended): idle, reference not yet resolved.
    fn clear_published(&self) {
        self.published_active.store(false, Ordering::Release);
        store_f64(&self.published_reference_db, f64::NAN);
        store_f64(&self.published_level_db, 0.0);
        store_f64(&self.published_peak_boost_db, 0.0);
        store_f64(&self.published_preamp_db, 0.0);
    }

    /// The telemetry view; `None` when the stage is off and fully dropped out. Without a running
    /// loop the reference is resolved on the software curve (the hardware range is only known to
    /// the loop) and the level, boost and preamp are 0.
    fn status(&self) -> Option<LoudnessStatus> {
        let enabled = self.enabled.load(Ordering::Acquire);
        if !enabled && !self.published_active.load(Ordering::Acquire) {
            return None;
        }
        let published_reference = load_f64(&self.published_reference_db);
        let reference_db = if published_reference.is_nan() {
            let reference = load_f64(&self.reference);
            if self.reference_is_percent.load(Ordering::Relaxed) {
                VolumeLevel::Percent(reference)
            } else {
                VolumeLevel::Db(reference)
            }
            .to_db(audigma_dsp::DEFAULT_SOFTWARE_MIN_DB)
        } else {
            published_reference
        };
        Some(LoudnessStatus {
            enabled,
            reference_db,
            level_db: load_f64(&self.published_level_db),
            peak_boost_db: load_f64(&self.published_peak_boost_db),
            preamp_db: load_f64(&self.published_preamp_db),
        })
    }
}

/// Clears the published loudness status when a streaming run ends, on every exit path.
struct LoudnessRun<'a>(&'a LoudnessChannel);

impl Drop for LoudnessRun<'_> {
    fn drop(&mut self) {
        self.0.clear_published();
    }
}

/// The crossfeed target as atomics: the apply thread stores ([`DaemonControlHandle::set_crossfeed`]), the
/// streaming loop loads once per tile and glides toward it ([`CrossfeedSlew`]). The fields are
/// independent: a torn read mixes two adjacent valid settings (each value was validated alone and the
/// ranges do not depend on one another), and the stage glides toward whatever it reads.
///
/// The `published_*` fields run the other way: the streaming loop stores once per tile
/// ([`Self::publish`]) and [`DaemonControlHandle::crossfeed_status`] reads them.
struct CrossfeedChannel {
    enabled: AtomicBool,
    variant: AtomicU8,
    cutoff_hz: AtomicU64,
    feed_db: AtomicU64,
    /// The stage ran (or glided) in the last published tile.
    published_active: AtomicBool,
    /// Preamp of the design at the end of the last published tile, dB.
    published_preamp_db: AtomicU64,
}

impl CrossfeedChannel {
    fn new() -> Self {
        let d = CrossfeedParams::default();
        Self {
            enabled: AtomicBool::new(false),
            variant: AtomicU8::new(Self::variant_bits(d.variant)),
            cutoff_hz: AtomicU64::new(d.cutoff_hz.to_bits()),
            feed_db: AtomicU64::new(d.feed_db.to_bits()),
            published_active: AtomicBool::new(false),
            published_preamp_db: AtomicU64::new(0.0f64.to_bits()),
        }
    }

    fn variant_bits(variant: CrossfeedVariant) -> u8 {
        match variant {
            CrossfeedVariant::Bauer => 0,
            CrossfeedVariant::Meier => 1,
        }
    }

    fn variant_from_bits(bits: u8) -> CrossfeedVariant {
        match bits {
            1 => CrossfeedVariant::Meier,
            _ => CrossfeedVariant::Bauer,
        }
    }

    /// The target: `None` while the stage is switched off.
    fn target(&self) -> Option<CrossfeedParams> {
        self.enabled
            .load(Ordering::Acquire)
            .then(|| CrossfeedParams {
                variant: Self::variant_from_bits(self.variant.load(Ordering::Relaxed)),
                cutoff_hz: load_f64(&self.cutoff_hz),
                feed_db: load_f64(&self.feed_db),
            })
    }

    /// Publishes the controller's state at the end of the tile the loop just dispatched. No allocation.
    fn publish(&self, slew: &CrossfeedSlew) {
        store_f64(&self.published_preamp_db, slew.preamp_db());
        self.published_active
            .store(slew.active(), Ordering::Release);
    }

    /// Forgets the published values (a run ended).
    fn clear_published(&self) {
        self.published_active.store(false, Ordering::Release);
        store_f64(&self.published_preamp_db, 0.0);
    }
}

/// Clears the published crossfeed status when a streaming run ends, on every exit path.
struct CrossfeedRun<'a>(&'a CrossfeedChannel);

impl Drop for CrossfeedRun<'_> {
    fn drop(&mut self) {
        self.0.clear_published();
    }
}

/// The convolution selection of the running configuration (published by the config owner with
/// `ConfigStatus`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConvolutionSelection {
    /// `[convolution] enabled`.
    pub enabled: bool,
    /// The selected preset; `None` for `off` or no selection.
    pub preset: Option<String>,
    /// Its `description`, when it has one.
    pub description: Option<String>,
    /// Sample rate of the preset's files, when the filters are loaded.
    pub source_rate_hz: Option<u32>,
}

/// `status` view of the convolution stage ([`DaemonTelemetry::convolution`]).
///
/// `enabled` and the selection come from the configuration; the running fields describe the
/// filter of the stream that is running now and are absent while none uses it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ConvolutionTelemetry {
    /// `[convolution] enabled` with a preset selected.
    pub enabled: bool,
    /// The selected preset; `None` when only a stream still runs a filter that was switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A running stream uses the filter.
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_rate_hz: Option<u32>,
    /// The rate the filter runs at (the cascade input rate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_rate_hz: Option<u32>,
    /// Lead of the resampled taps, in samples at the running rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_samples: Option<usize>,
    /// Preamp folded into the filter, dB, at most 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preamp_db: Option<f64>,
    /// Peak of the filter's magnitude response before the preamp, dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_gain_db: Option<f64>,
}

impl ConvolutionTelemetry {
    fn from_parts(
        selection: Option<&ConvolutionSelection>,
        running: Option<StreamConvolution>,
    ) -> Option<Self> {
        let selected = selection.filter(|s| s.preset.is_some());
        if selected.is_none() && running.is_none() {
            return None;
        }
        Some(Self {
            enabled: selected.is_some_and(|s| s.enabled),
            preset: selected.and_then(|s| s.preset.clone()),
            description: selected.and_then(|s| s.description.clone()),
            active: running.is_some(),
            source_rate_hz: selection.and_then(|s| s.source_rate_hz),
            running_rate_hz: running.map(|r| r.running_rate_hz),
            lead_samples: running.map(|r| r.lead_samples),
            preamp_db: running.map(|r| r.preamp_db),
            peak_gain_db: running.map(|r| r.peak_gain_db),
        })
    }
}

/// `status` view of [`PipelineLatency`] ([`DaemonTelemetry::latency`]), in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LatencyTelemetry {
    pub input_ms: f64,
    /// Zero for a minimum-phase EQ.
    pub eq_ms: f64,
    /// Zero without a convolution.
    pub convolution_ms: f64,
    pub cascade_ms: f64,
    /// The safety limiter's look-ahead; zero with the limiter off.
    pub limiter_ms: f64,
    pub total_ms: f64,
}

impl LatencyTelemetry {
    /// The milliseconds of `latency`.
    pub fn of(latency: &PipelineLatency) -> Self {
        Self {
            input_ms: latency.input.seconds * 1e3,
            eq_ms: latency.eq.seconds * 1e3,
            convolution_ms: latency.convolution.seconds * 1e3,
            cascade_ms: latency.cascade.seconds * 1e3,
            limiter_ms: latency.limiter.seconds * 1e3,
            total_ms: latency.total.seconds * 1e3,
        }
    }
}

/// `status` view of the safety limiter ([`DaemonTelemetry::limiter`], `docs/Telemetry.md`):
/// cumulative over the run. Frames are at the cascade input rate (one limiter block each).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LimiterTelemetry {
    /// Runs of frames with the gain below 1.0. The gain is linked, so this is the same on every
    /// channel.
    pub engagements: u64,
    /// Frames the gain reduced.
    pub engaged_frames: u64,
    /// Largest gain reduction applied, dB (0 if never engaged).
    pub max_reduction_db: f64,
    /// What each channel triggered, in channel order.
    pub channels: Vec<LimiterChannelTelemetry>,
}

/// One channel's part of [`LimiterTelemetry`]: the peaks of this channel that crossed the ceiling.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LimiterChannelTelemetry {
    /// Runs of frames whose peak was above the ceiling.
    pub overs: u64,
    /// Frames whose peak was above the ceiling.
    pub over_frames: u64,
}

impl LimiterTelemetry {
    /// The view of a pool's per-channel figures
    /// ([`ChannelWorkerPool::channel_limiter_stats`](crate::ChannelWorkerPool::channel_limiter_stats)).
    /// The applied reduction is linked, so it comes from the first channel.
    pub fn of(stats: &[LimiterStats]) -> Self {
        let applied = stats.first().copied().unwrap_or_default();
        Self {
            engagements: applied.engagements,
            engaged_frames: applied.engaged_blocks,
            // `+ 0.0`: an unengaged limiter's `-0.0` reads as 0.
            max_reduction_db: applied.max_reduction_db() + 0.0,
            channels: stats
                .iter()
                .map(|s| LimiterChannelTelemetry {
                    overs: s.overs,
                    over_frames: s.over_blocks,
                })
                .collect(),
        }
    }
}

/// `status` view of the [`LatencyReport`] the input publishes to its sources
/// ([`DaemonTelemetry::reported_latency`]), in milliseconds. Each part is the midpoint of its
/// range, the value a PipeWire client adds.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReportedLatencyTelemetry {
    pub input_buffer_ms: f64,
    pub dsp_ms: f64,
    pub output_buffer_ms: f64,
    pub device_ms: f64,
    /// The playback latency the sources see: the sum of the parts.
    pub total_ms: f64,
}

impl ReportedLatencyTelemetry {
    /// The milliseconds of `report`.
    pub fn of(report: &LatencyReport) -> Self {
        let ms = |ns: u64| ns as f64 / 1e6;
        Self {
            input_buffer_ms: ms(report.input.buffer.mid()),
            dsp_ms: ms(report.dsp_ns),
            output_buffer_ms: ms(report.output.buffer.mid()),
            device_ms: ms(report.output.device.mid()),
            total_ms: ms(report.playback().mid()),
        }
    }
}

/// The filter a streaming run uses (from its `CompiledConvolution`).
#[derive(Debug, Clone, Copy)]
struct StreamConvolution {
    running_rate_hz: u32,
    lead_samples: usize,
    preamp_db: f64,
    peak_gain_db: f64,
}

/// What a streaming run publishes for `status`: at its start, and the latency report whenever it
/// changes.
#[derive(Debug, Clone)]
struct StreamInfo {
    convolution: Option<StreamConvolution>,
    latency: PipelineLatency,
    /// The end-to-end delay published to the input's sources; `None` while the input reports none.
    reported: Option<LatencyReport>,
    /// The run's safety counters, which the streaming loop keeps current.
    counters: Arc<SafetyCounters>,
}

/// A run's per-channel safety counters (`docs/Telemetry.md`): the streaming loop stores them with
/// every telemetry sync and `get_telemetry` reads them. Atomics, so the loop never locks for them.
#[derive(Debug)]
struct SafetyCounters {
    /// The limiter's figures per channel; empty without a limiter.
    limiter: Box<[SharedLimiterStats]>,
    /// Samples above full scale per channel ([`PcmQuantizer::over_counts`]); empty for DSD targets.
    pcm_overs: Box<[AtomicU64]>,
}

impl SafetyCounters {
    fn new(channels: usize, limiter: bool, pcm: bool) -> Self {
        let per_channel = |on: bool| if on { channels } else { 0 };
        Self {
            limiter: (0..per_channel(limiter))
                .map(|_| SharedLimiterStats::new())
                .collect(),
            pcm_overs: (0..per_channel(pcm)).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// Copies the pool's limiter figures and the quantizer's over counts.
    fn store(&self, processor: &TileProcessor, quantizer: Option<&PcmQuantizer>) {
        for (channel, shared) in self.limiter.iter().enumerate() {
            if let Some(stats) = processor.channel_limiter_stats(channel) {
                shared.store(stats);
            }
        }
        if let Some(quantizer) = quantizer {
            for (shared, &count) in self.pcm_overs.iter().zip(quantizer.over_counts()) {
                shared.store(count, Ordering::Relaxed);
            }
        }
    }

    fn limiter(&self) -> Option<LimiterTelemetry> {
        (!self.limiter.is_empty()).then(|| {
            let stats: Vec<LimiterStats> = self.limiter.iter().map(|s| s.load()).collect();
            LimiterTelemetry::of(&stats)
        })
    }

    fn pcm_overs(&self) -> Option<Vec<u64>> {
        (!self.pcm_overs.is_empty()).then(|| {
            self.pcm_overs
                .iter()
                .map(|c| c.load(Ordering::Relaxed))
                .collect()
        })
    }
}

/// The run's [`StreamInfo`]. Written by the streaming loop at run start, when the latency report
/// changes and at run end, never per tile; read by `get_telemetry`.
#[derive(Default)]
struct StreamChannel {
    info: Mutex<Option<StreamInfo>>,
}

/// Publishes a run's [`StreamInfo`] and clears it when the run ends, on every exit path.
struct StreamRun<'a>(&'a StreamChannel);

impl<'a> StreamRun<'a> {
    fn start(channel: &'a StreamChannel, info: StreamInfo) -> Self {
        *lock_unpoisoned(&channel.info) = Some(info);
        Self(channel)
    }

    fn set_reported(&self, report: LatencyReport) {
        if let Some(info) = lock_unpoisoned(&self.0.info).as_mut() {
            info.reported = Some(report);
        }
    }
}

impl Drop for StreamRun<'_> {
    fn drop(&mut self) {
        *lock_unpoisoned(&self.0.info) = None;
    }
}

/// The lower boundary (dB) of the volume curve the loop resolves percentages on: the DAC mixer's
/// range in hardware mode (`-50` when the mixer reports none), the software curve otherwise
/// (software and `none`). The current volume and the loudness reference use this one value, so a
/// percent reference is the same perceptual position as the same percent volume.
pub(crate) fn volume_curve_min_db(
    mode: DaemonVolumeMode,
    hardware_range: Option<(f64, f64)>,
) -> f64 {
    if mode == DaemonVolumeMode::Hardware {
        hardware_range.map_or(-50.0, |(min, _)| min)
    } else {
        audigma_dsp::DEFAULT_SOFTWARE_MIN_DB
    }
}

/// Capacity of the EQ return queue: more than the resolver can have outstanding (its backlog holds
/// four) so that a drain per apply keeps up with any edit rate the fade allows.
const EQ_RETURN_QUEUE_CAPACITY: usize = 16;

/// The apply thread's side of live EQ changes, shared by every clone
/// of the [`DaemonControlHandle`].
///
/// # Return queue
/// The streaming loop must never free memory, and the last reference to a retired
/// `Arc<CompiledEq>` is held by the loop's [`EqResolver`]. Instead of dropping it, the resolver
/// pushes it into the `returns` ring, and [`DaemonControlHandle::publish_eq`] drains the ring on the
/// apply thread, so the chain is freed there. This is the codebase's first drop queue. The loop
/// takes the producer when a run starts and puts it back when the run ends; chains left in the ring
/// between runs are drained by the next publish.
struct EqChannel {
    /// Outer `Some` is a change not yet taken by the loop; inner `None` is "no EQ".
    slot: EqSlot,
    /// Bumped (`Release`) after every publish.
    generation: AtomicU64,
    /// `rate_hz << 16 | channels` of the running pipeline's EQ site, 0 when none runs.
    running: AtomicU64,
    /// Auto-preamp (f64 bits) of the chain the loop runs now; NaN when none. Stored by the loop
    /// every tile, read by `get_telemetry`.
    applied_preamp: AtomicU64,
    returns_rx: Mutex<Consumer<Arc<CompiledEq>>>,
    returns_tx: Mutex<Option<Producer<Arc<CompiledEq>>>>,
}

impl EqChannel {
    fn new() -> Self {
        let (tx, rx) = RingBuffer::new(EQ_RETURN_QUEUE_CAPACITY);
        Self {
            slot: Mutex::new(None),
            generation: AtomicU64::new(0),
            running: AtomicU64::new(0),
            applied_preamp: AtomicU64::new(f64::NAN.to_bits()),
            returns_rx: Mutex::new(rx),
            returns_tx: Mutex::new(Some(tx)),
        }
    }

    fn set_running(&self, site: Option<(PcmRateHz, usize)>) {
        let packed = site.map_or(0, |(rate, channels)| {
            u64::from(rate.get()) << 16 | channels as u64
        });
        self.running.store(packed, Ordering::Release);
    }
}

/// Marks the EQ site as running for one streaming run and holds the loop's end of the return queue.
/// Dropping it (every exit path, errors included) clears the running site and hands the producer back.
struct EqRun<'a> {
    eq: &'a EqChannel,
    returns: Option<Producer<Arc<CompiledEq>>>,
}

impl<'a> EqRun<'a> {
    fn start(eq: &'a EqChannel, rate: PcmRateHz, channels: usize) -> Self {
        let returns = lock_unpoisoned(&eq.returns_tx).take();
        debug_assert!(
            returns.is_some(),
            "two streaming runs on one control handle"
        );
        eq.running.store(
            u64::from(rate.get()) << 16 | channels as u64,
            Ordering::Release,
        );
        Self { eq, returns }
    }
}

impl Drop for EqRun<'_> {
    fn drop(&mut self) {
        self.eq.set_running(None);
        self.eq
            .applied_preamp
            .store(f64::NAN.to_bits(), Ordering::Relaxed);
        *lock_unpoisoned(&self.eq.returns_tx) = self.returns.take();
    }
}

impl DaemonControlHandle {
    pub fn new(
        input_rate: u32,
        output_format: DaemonOutputFormat,
        output_rate: u32,
        filter: &str,
        preamp_db: f64,
    ) -> Self {
        let telemetry = TelemetryState {
            state: AtomicU8::new(DaemonState::Stopped as u8),
            input_rate_hz: AtomicU32::new(input_rate),
            input_dsd_bit_rate_hz: AtomicU32::new(0),
            output_format: AtomicU8::new(output_format as u8),
            output_rate_hz: AtomicU32::new(output_rate),
            filter: Mutex::new(filter.to_string()),
            preamp_db: AtomicU64::new(preamp_db.to_bits()),
            profile_headroom_db: AtomicU64::new(0.0f64.to_bits()),
            dsd_gain_db: AtomicU64::new(f64::NAN.to_bits()),
            volume_db: AtomicU64::new(0.0f64.to_bits()),
            volume_percent: AtomicU64::new(100.0f64.to_bits()),
            live_dsd_gain_db: AtomicU64::new(0.0f64.to_bits()),
            live_gains_published: AtomicBool::new(false),
            total_input_frames: AtomicU64::new(0),
            total_output_frames: AtomicU64::new(0),
            queue_fill_pct: AtomicU64::new(0.0f64.to_bits()),
            buffer_fill_ms: AtomicU64::new(0.0f64.to_bits()),
            asrc_mode: AtomicU8::new(0),
            asrc_correction_ppm: AtomicU64::new(0.0f64.to_bits()),
            drift_estimate_ppm: AtomicU64::new(f64::NAN.to_bits()),
            overload_count: AtomicU64::new(0),
            xrun_count: AtomicU64::new(0),
            stream_uptime_secs: AtomicU64::new(0),
            device_target: Mutex::new(None),
            config_path: std::sync::OnceLock::new(),
            config_status: Mutex::new(None),
            disconnect_duration_ms: AtomicU64::new(DISCONNECT_NONE),
            empty_polls: AtomicU64::new(0),
            idle_entries: AtomicU64::new(0),
            idle_tiles: AtomicU64::new(0),
            dropped_chunks: AtomicU64::new(0),
            processed_chunks: AtomicU64::new(0),
            asrc_starvations: AtomicU64::new(0),
            asrc_overruns: AtomicU64::new(0),
            asrc_fault_active: AtomicBool::new(false),
            rate_switch_count: AtomicU64::new(0),
            graph_rate_hz: AtomicU32::new(0),
            max_dsp_tile_us: AtomicU64::new(0),
            late_dsp_tiles: AtomicU64::new(0),
        };

        Self {
            running: Arc::new(AtomicBool::new(true)),
            generation: Arc::new(AtomicU64::new(1)),
            volume_db: Arc::new(AtomicU64::new(0.0f64.to_bits())),
            volume_percent: Arc::new(AtomicU64::new(100.0f64.to_bits())),
            volume_mode: Arc::new(AtomicU8::new(DaemonVolumeMode::Software as u8)),
            is_muted: Arc::new(AtomicBool::new(false)),
            telemetry: Arc::new(telemetry),
            lifecycle: Arc::new(PauseResume::default()),
            daemon_start: Instant::now(),
            eq: Arc::new(EqChannel::new()),
            loudness: Arc::new(LoudnessChannel::new()),
            crossfeed: Arc::new(CrossfeedChannel::new()),
            stream: Arc::new(StreamChannel::default()),
        }
    }

    /// The EQ site of the running pipeline: its cascade input rate and channel count. `None` when no
    /// streaming run is active (the next pipeline compiles its own chain in `prepare`).
    pub fn eq_running_site(&self) -> Option<(PcmRateHz, usize)> {
        let packed = self.eq.running.load(Ordering::Acquire);
        let rate = PcmRateHz::new((packed >> 16) as u32)?;
        Some((rate, (packed & 0xFFFF) as usize))
    }

    /// Declares the EQ site of a pipeline about to run, so that [`Self::publish_eq`] callers know
    /// where chains go. The streaming loop sets it again (idempotent) at run start and clears it at
    /// run end.
    pub fn set_eq_running_site(&self, site: Option<(PcmRateHz, usize)>) {
        self.eq.set_running(site);
    }

    /// Publishes a new EQ chain to the running loop (`None` is the bypass); the loop takes it at its
    /// next tile and crossfades. Apply-thread only.
    ///
    /// First drains the return queue, so chains the loop retired are freed here, then replaces the
    /// slot. A change the loop has not taken yet is replaced and dropped here as well: the newest
    /// wins.
    pub fn publish_eq(&self, chain: Option<Arc<CompiledEq>>) {
        {
            let mut returns = lock_unpoisoned(&self.eq.returns_rx);
            while returns.pop().is_ok() {}
        }
        let displaced = lock_unpoisoned(&self.eq.slot).replace(chain);
        drop(displaced);
        self.eq.generation.fetch_add(1, Ordering::Release);
    }

    /// The generation of the EQ slot: bumped by every [`Self::publish_eq`].
    pub fn eq_generation(&self) -> u64 {
        self.eq.generation.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    #[inline]
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// True while the audio pipeline should keep running: not stopping, pausing or restarting
    /// the session. Pipeline loops use this; the control server and supervisor use
    /// [`Self::is_running`].
    #[inline]
    pub fn is_active(&self) -> bool {
        self.is_running()
            && !self.lifecycle.pause_requested.load(Ordering::SeqCst)
            && !self
                .lifecycle
                .session_restart_requested
                .load(Ordering::SeqCst)
    }

    /// Asks the supervisor to end the current session and start a new one from the effective
    /// settings. Pipeline loops stop as for a pause.
    pub fn request_session_restart(&self) {
        self.lifecycle
            .session_restart_requested
            .store(true, Ordering::SeqCst);
    }

    /// Supervisor side: consumes a pending session restart request.
    pub fn take_session_restart(&self) -> bool {
        self.lifecycle
            .session_restart_requested
            .swap(false, Ordering::SeqCst)
    }

    /// Asks the streaming loop to drain and return [`StreamExitReason::Rebuild`], so the
    /// caller re-prepares the pipeline at the current input rate.
    pub fn request_rebuild(&self) {
        self.lifecycle
            .rebuild_requested
            .store(true, Ordering::SeqCst);
    }

    /// Whether a rebuild is pending (the streaming loop polls this).
    #[inline]
    pub fn rebuild_requested(&self) -> bool {
        self.lifecycle.rebuild_requested.load(Ordering::Relaxed)
    }

    /// Consumes a pending rebuild request (when the pipeline is re-prepared for any reason).
    pub fn take_rebuild_request(&self) -> bool {
        self.lifecycle
            .rebuild_requested
            .swap(false, Ordering::SeqCst)
    }

    #[inline]
    pub fn pause_requested(&self) -> bool {
        self.lifecycle.pause_requested.load(Ordering::SeqCst)
    }

    /// Flags a pause without waiting. The first reason wins while a pause is pending.
    pub fn request_pause(&self, reason: PauseReason) {
        if !self.lifecycle.pause_requested.swap(true, Ordering::SeqCst) {
            self.lifecycle
                .pause_reason
                .store(reason as u8, Ordering::SeqCst);
        }
    }

    /// Why the daemon is paused (or about to be); `None` while running.
    pub fn pause_reason(&self) -> Option<PauseReason> {
        PauseReason::from_u8(self.lifecycle.pause_reason.load(Ordering::SeqCst))
    }

    /// Asks the supervisor to tear the pipeline down and wait; returns once the device is
    /// released (state `Paused`). A no-op when already paused.
    pub fn pause_and_wait(&self, timeout: Duration) -> Result<(), String> {
        if self.state() == DaemonState::Paused {
            return Ok(());
        }
        if !self.is_running() {
            return Err("daemon is stopping".to_string());
        }
        self.request_pause(PauseReason::Requested);
        let deadline = Instant::now() + timeout;
        loop {
            if self.state() == DaemonState::Paused {
                return Ok(());
            }
            if !self.is_running() {
                return Err("daemon is stopping".to_string());
            }
            if Instant::now() >= deadline {
                return Err("timed out waiting for the pipeline to pause".to_string());
            }
            std::thread::sleep(PAUSE_RESUME_POLL);
        }
    }

    /// Asks a paused supervisor to rebuild the pipeline; returns once it has accepted. A no-op
    /// when not paused.
    pub fn resume_and_wait(&self, timeout: Duration) -> Result<(), String> {
        if self.state() != DaemonState::Paused {
            return if self.pause_requested() {
                Err("pause in progress; retry once the daemon is paused".to_string())
            } else {
                Ok(())
            };
        }
        self.lifecycle
            .resume_requested
            .store(true, Ordering::SeqCst);
        let deadline = Instant::now() + timeout;
        loop {
            if self.state() != DaemonState::Paused {
                return Ok(());
            }
            if !self.is_running() {
                return Err("daemon is stopping".to_string());
            }
            if Instant::now() >= deadline {
                self.lifecycle
                    .resume_requested
                    .store(false, Ordering::SeqCst);
                return Err("timed out waiting for the pipeline to resume".to_string());
            }
            std::thread::sleep(PAUSE_RESUME_POLL);
        }
    }

    /// Supervisor side of a pause: marks the daemon `Paused`, then parks until a resume request
    /// arrives (`true`) or the daemon is stopped (`false`).
    pub fn park_until_resume(&self, poll: Duration) -> bool {
        // A resume that arrived before the pause completed referred to an earlier pause.
        self.lifecycle
            .resume_requested
            .store(false, Ordering::SeqCst);
        self.set_state(DaemonState::Paused);
        self.lifecycle
            .pause_requested
            .store(false, Ordering::SeqCst);
        while self.is_running() {
            if self
                .lifecycle
                .resume_requested
                .swap(false, Ordering::SeqCst)
            {
                self.lifecycle.pause_reason.store(0, Ordering::SeqCst);
                self.set_state(DaemonState::Preparing);
                return true;
            }
            std::thread::sleep(poll);
        }
        false
    }

    /// Replaces the configuration-derived telemetry after the settings changed.
    pub fn reconfigure(
        &self,
        input_rate_hz: u32,
        output_format: DaemonOutputFormat,
        output_rate_hz: u32,
        filter: &str,
    ) {
        self.set_stream_config(input_rate_hz, output_format, output_rate_hz, filter);
    }

    /// Publishes the loudness compensation settings. The streaming loop reads them every tile; a change
    /// is a slew (strength, cap, level), never a step, and turning the stage off glides its strength to
    /// 0 before it drops out.
    pub fn set_loudness(&self, settings: LoudnessSettings) {
        let l = &self.loudness;
        let (reference, is_percent) = match settings.reference {
            VolumeLevel::Db(db) => (db, false),
            VolumeLevel::Percent(pct) => (pct, true),
        };
        store_f64(&l.reference, reference);
        l.reference_is_percent.store(is_percent, Ordering::Relaxed);
        store_f64(&l.strength, settings.strength);
        store_f64(&l.cap_db, settings.cap_db);
        l.enabled.store(settings.enabled, Ordering::Release);
    }

    /// Publishes the crossfeed target: `Some` switches the stage on with these parameters, `None`
    /// switches it off. The streaming loop reads it every tile; a change is a 20 ms glide
    /// ([`CrossfeedSlew`]), never a step. The parameters are validated first and a refusal leaves
    /// the target as it was. A stereo stream is the caller's concern: the stage refuses another
    /// channel count before dispatch, which ends the run like any other control error.
    ///
    /// `None` keeps the last parameters, so a later `Some` with the same values needs no re-set.
    pub fn set_crossfeed(&self, params: Option<CrossfeedParams>) -> Result<(), CrossfeedProblem> {
        let c = &self.crossfeed;
        match params {
            Some(p) => {
                p.validate()?;
                c.variant
                    .store(CrossfeedChannel::variant_bits(p.variant), Ordering::Relaxed);
                store_f64(&c.cutoff_hz, p.cutoff_hz);
                store_f64(&c.feed_db, p.feed_db);
                c.enabled.store(true, Ordering::Release);
            }
            None => c.enabled.store(false, Ordering::Release),
        }
        Ok(())
    }

    /// The crossfeed target as last published: `None` while off (also before the first set).
    #[inline]
    pub fn crossfeed(&self) -> Option<CrossfeedParams> {
        self.crossfeed.target()
    }

    /// What the crossfeed stage does now, for telemetry: it runs (or glides) in the most recent
    /// dispatch of the streaming loop, the target, and the preamp of its design at the end of that
    /// dispatch. Inactive with 0 dB while no stream runs.
    pub fn crossfeed_status(&self) -> CrossfeedStatus {
        let c = &self.crossfeed;
        CrossfeedStatus {
            active: c.published_active.load(Ordering::Acquire),
            params: c.target(),
            preamp_db: load_f64(&c.published_preamp_db),
        }
    }

    /// The loudness settings as last published ([`LoudnessSettings::default`] before the first).
    #[inline]
    pub fn loudness(&self) -> LoudnessSettings {
        let l = &self.loudness;
        LoudnessSettings {
            enabled: l.enabled.load(Ordering::Acquire),
            reference: if l.reference_is_percent.load(Ordering::Relaxed) {
                VolumeLevel::Percent(load_f64(&l.reference))
            } else {
                VolumeLevel::Db(load_f64(&l.reference))
            },
            strength: load_f64(&l.strength),
            cap_db: load_f64(&l.cap_db),
        }
    }

    /// Publishes the configured gains: `[gain] preamp_db`, the modulator profile headroom
    /// (`L - M`; 0 for PCM targets) and `[input.dsd] gain_db`. The streaming loop reads them
    /// every tile and slews toward them (`gain_slew`).
    pub fn set_live_gains(&self, preamp_db: f64, profile_headroom_db: f64, dsd_gain_db: f64) {
        store_f64(&self.telemetry.preamp_db, preamp_db);
        store_f64(&self.telemetry.profile_headroom_db, profile_headroom_db);
        store_f64(&self.telemetry.live_dsd_gain_db, dsd_gain_db);
        self.telemetry
            .live_gains_published
            .store(true, Ordering::SeqCst);
    }

    /// `(preamp_db, profile_headroom_db, dsd_gain_db)` as last published.
    #[inline]
    pub fn live_gains(&self) -> (f64, f64, f64) {
        (
            load_f64(&self.telemetry.preamp_db),
            load_f64(&self.telemetry.profile_headroom_db),
            load_f64(&self.telemetry.live_dsd_gain_db),
        )
    }

    #[inline]
    pub fn get_volume(&self) -> f64 {
        load_f64(&self.volume_db)
    }

    #[inline]
    pub fn get_volume_percent(&self) -> Option<f64> {
        let pct = load_f64(&self.volume_percent);
        (!pct.is_nan()).then_some(pct)
    }

    /// Sets the live volume in dB, clamped to the representable range.
    ///
    /// Clamping happens daemon-side (not only in the CLI) because IPC clients
    /// and desktop volume sliders can supply arbitrary values.
    #[inline]
    pub fn set_volume(&self, db: f64) {
        let db = if db.is_nan() {
            audigma_dsp::MIN_VOLUME_DB
        } else {
            db.clamp(audigma_dsp::MIN_VOLUME_DB, audigma_dsp::MAX_VOLUME_DB)
        };
        store_f64(&self.volume_db, db);
        self.volume_percent
            .store(PERCENT_UNSET_BITS, Ordering::Relaxed);
        store_f64(&self.telemetry.volume_db, db);
    }

    #[inline]
    pub fn set_volume_percent(&self, pct: f64) {
        if pct.is_nan() {
            self.volume_percent
                .store(PERCENT_UNSET_BITS, Ordering::Relaxed);
            return;
        }
        store_f64(&self.volume_percent, pct);
        store_f64(&self.telemetry.volume_percent, pct);
    }

    #[inline]
    pub fn sync_telemetry(&self, db: f64, pct: f64) {
        store_f64(&self.telemetry.volume_db, db);
        store_f64(&self.telemetry.volume_percent, pct);
    }

    #[inline]
    pub fn get_volume_mode(&self) -> DaemonVolumeMode {
        DaemonVolumeMode::from_u8(self.volume_mode.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_volume_mode(&self, mode: DaemonVolumeMode) {
        self.volume_mode.store(mode as u8, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_muted(&self) -> bool {
        self.is_muted.load(Ordering::SeqCst)
    }

    #[inline]
    pub fn set_muted(&self, muted: bool) {
        self.is_muted.store(muted, Ordering::SeqCst);
    }

    #[inline]
    pub fn state(&self) -> DaemonState {
        DaemonState::from_u8(self.telemetry.state.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_state(&self, state: DaemonState) {
        self.telemetry.state.store(state as u8, Ordering::Relaxed);
    }

    #[inline]
    pub fn set_lifecycle_state(&self, state: LifecycleState) {
        self.set_state(state.into());
    }

    /// Returns a consistent snapshot of the current daemon telemetry.
    #[inline]
    pub fn get_telemetry(&self) -> DaemonTelemetry {
        let device_target = self.telemetry.device_target.lock().unwrap().clone();
        let config_status = lock_unpoisoned(&self.telemetry.config_status).clone();
        let stream = lock_unpoisoned(&self.stream.info).clone();
        let preamp_db = load_f64(&self.telemetry.preamp_db);
        let profile_headroom_db = load_f64(&self.telemetry.profile_headroom_db);
        let dsd_gain_db = Some(load_f64(&self.telemetry.dsd_gain_db)).filter(|g| !g.is_nan());
        let disconnect_duration_ms = match self
            .telemetry
            .disconnect_duration_ms
            .load(Ordering::Relaxed)
        {
            DISCONNECT_NONE => None,
            ms => Some(ms),
        };

        DaemonTelemetry {
            state: self.state(),
            pause_reason: self
                .pause_reason()
                .filter(|_| self.state() == DaemonState::Paused),
            input_rate_hz: self.telemetry.input_rate_hz.load(Ordering::Relaxed),
            input_dsd_bit_rate_hz: Some(
                self.telemetry.input_dsd_bit_rate_hz.load(Ordering::Relaxed),
            )
            .filter(|&hz| hz > 0),
            output_format: DaemonOutputFormat::from_u8(
                self.telemetry.output_format.load(Ordering::Relaxed),
            ),
            output_rate_hz: self.telemetry.output_rate_hz.load(Ordering::Relaxed),
            filter: lock_unpoisoned(&self.telemetry.filter).clone(),
            volume_db: load_f64(&self.telemetry.volume_db),
            volume_percent: load_f64(&self.telemetry.volume_percent),
            volume_mode: self.get_volume_mode(),
            is_muted: self.is_muted(),
            preamp_db,
            profile_headroom_db,
            dsd_gain_db,
            configured_gain_db: preamp_db + profile_headroom_db + dsd_gain_db.unwrap_or(0.0),
            total_input_frames: self.telemetry.total_input_frames.load(Ordering::Relaxed),
            total_output_frames: self.telemetry.total_output_frames.load(Ordering::Relaxed),
            queue_fill_pct: load_f64(&self.telemetry.queue_fill_pct),
            buffer_fill_ms: load_f64(&self.telemetry.buffer_fill_ms),
            asrc_mode: match self.telemetry.asrc_mode.load(Ordering::Relaxed) {
                1 => DriftMode::Observe,
                2 => DriftMode::Correct,
                _ => DriftMode::Off,
            },
            asrc_correction_ppm: load_f64(&self.telemetry.asrc_correction_ppm),
            drift_estimate_ppm: Some(load_f64(&self.telemetry.drift_estimate_ppm))
                .filter(|v| !v.is_nan()),
            overload_count: self.telemetry.overload_count.load(Ordering::Relaxed),
            limiter: stream.as_ref().and_then(|s| s.counters.limiter()),
            pcm_overs: stream.as_ref().and_then(|s| s.counters.pcm_overs()),
            xrun_count: self.telemetry.xrun_count.load(Ordering::Relaxed),
            generation: self.generation.load(Ordering::Relaxed),
            daemon_uptime_secs: self.daemon_start.elapsed().as_secs(),
            config_path: self.telemetry.config_path.get().cloned(),
            eq: config_status.as_ref().map(|s| EqStatus {
                enabled: s.eq.enabled,
                primary: s.eq.primary.clone(),
                overlay: s.eq.overlay.clone(),
                overlay_active: s.eq.overlay_active,
                preamp_db: Some(f64::from_bits(
                    self.eq.applied_preamp.load(Ordering::Relaxed),
                ))
                .filter(|p| !p.is_nan()),
            }),
            loudness: self.loudness.status(),
            crossfeed: self.crossfeed_status().telemetry(),
            convolution: ConvolutionTelemetry::from_parts(
                config_status.as_ref().map(|s| &s.convolution),
                stream.as_ref().and_then(|s| s.convolution),
            ),
            latency: stream.as_ref().map(|s| LatencyTelemetry::of(&s.latency)),
            reported_latency: stream
                .as_ref()
                .and_then(|s| s.reported.as_ref())
                .map(ReportedLatencyTelemetry::of),
            revision: config_status.as_ref().map(|s| s.revision),
            config_state: config_status.as_ref().map(|s| s.state),
            pending_restart: config_status.map(|s| s.pending_restart).unwrap_or_default(),
            stream_uptime_secs: self.telemetry.stream_uptime_secs.load(Ordering::Relaxed),
            device_target,
            disconnect_duration_ms,
            empty_polls: self.telemetry.empty_polls.load(Ordering::Relaxed),
            idle_entries: self.telemetry.idle_entries.load(Ordering::Relaxed),
            idle_tiles: self.telemetry.idle_tiles.load(Ordering::Relaxed),
            dropped_chunks: self.telemetry.dropped_chunks.load(Ordering::Relaxed),
            processed_chunks: self.telemetry.processed_chunks.load(Ordering::Relaxed),
            asrc_starvations: self.telemetry.asrc_starvations.load(Ordering::Relaxed),
            asrc_overruns: self.telemetry.asrc_overruns.load(Ordering::Relaxed),
            asrc_fault_active: self.telemetry.asrc_fault_active.load(Ordering::Relaxed),
            rate_switch_count: self.telemetry.rate_switch_count.load(Ordering::Relaxed),
            graph_rate_hz: Some(self.telemetry.graph_rate_hz.load(Ordering::Relaxed))
                .filter(|&r| r != 0),
            max_dsp_tile_us: self.telemetry.max_dsp_tile_us.load(Ordering::Relaxed),
            late_dsp_tiles: self.telemetry.late_dsp_tiles.load(Ordering::Relaxed),
        }
    }

    #[inline]
    pub fn set_disconnect_info(&self, target: Option<String>, duration_ms: Option<u64>) {
        *self.telemetry.device_target.lock().unwrap() = target;
        self.telemetry
            .disconnect_duration_ms
            .store(duration_ms.unwrap_or(DISCONNECT_NONE), Ordering::Relaxed);
    }

    /// Records the daemon's configuration file for `status`; only the first call takes effect.
    pub fn set_config_path(&self, path: std::path::PathBuf) {
        let _ = self.telemetry.config_path.set(path);
    }

    /// Publishes the configuration status for `status`.
    pub fn set_config_status(&self, status: ConfigStatus) {
        *lock_unpoisoned(&self.telemetry.config_status) = Some(status);
    }

    /// Returns a cumulative backend counter snapshot for late-tile deltas.
    #[inline]
    pub fn late_counters(&self) -> LateCounters {
        LateCounters {
            xruns: self.telemetry.xrun_count.load(Ordering::Relaxed),
            overruns: self.telemetry.asrc_overruns.load(Ordering::Relaxed),
            starvations: self.telemetry.asrc_starvations.load(Ordering::Relaxed),
            empty_polls: self.telemetry.empty_polls.load(Ordering::Relaxed),
            dropped_chunks: self.telemetry.dropped_chunks.load(Ordering::Relaxed),
            processed_chunks: self.telemetry.processed_chunks.load(Ordering::Relaxed),
        }
    }

    /// Records the DSD bit rate of the current input stream (`None` for PCM input).
    #[inline]
    pub fn set_input_dsd_bit_rate(&self, bit_rate_hz: Option<u32>) {
        self.telemetry
            .input_dsd_bit_rate_hz
            .store(bit_rate_hz.unwrap_or(0), Ordering::Relaxed);
    }

    /// Records the decimator gain applied to the current DSD input (`None` for PCM input).
    #[inline]
    pub fn set_input_dsd_gain_db(&self, gain_db: Option<f64>) {
        store_f64(&self.telemetry.dsd_gain_db, gain_db.unwrap_or(f64::NAN));
    }

    /// Updates the stream rates, target format and active filter after a reconfiguration
    /// (the filter follows the stage-0 rate, `Design.md §4.2`).
    pub fn set_stream_config(
        &self,
        input_rate_hz: u32,
        output_format: DaemonOutputFormat,
        output_rate_hz: u32,
        filter: &str,
    ) {
        self.telemetry
            .input_rate_hz
            .store(input_rate_hz, Ordering::Relaxed);
        self.telemetry
            .output_format
            .store(output_format as u8, Ordering::Relaxed);
        self.telemetry
            .output_rate_hz
            .store(output_rate_hz, Ordering::Relaxed);
        *lock_unpoisoned(&self.telemetry.filter) = filter.to_string();
    }

    /// Increments the sample rate switch counter.
    #[inline]
    pub fn inc_rate_switch(&self) {
        self.telemetry
            .rate_switch_count
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Publishes the output's graph clock rate (`None` clears it).
    #[inline]
    pub fn set_output_graph_rate(&self, rate_hz: Option<u32>) {
        self.telemetry
            .graph_rate_hz
            .store(rate_hz.unwrap_or(0), Ordering::Relaxed);
    }

    /// Updates runtime counters without taking any locks.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn update_runtime_stats(
        &self,
        total_input_frames: u64,
        total_output_frames: u64,
        overload_count: u64,
        queue_fill_pct: Option<f64>,
        buffer_fill_ms: Option<f64>,
        asrc_mode: DriftMode,
        asrc_correction_ppm: f64,
        drift_estimate_ppm: Option<f64>,
        xrun_count: u64,
        empty_polls: u64,
        idle_entries: u64,
        idle_tiles: u64,
        dropped_chunks: u64,
        processed_chunks: u64,
        asrc_starvations: u64,
        asrc_overruns: u64,
        asrc_fault_active: bool,
        max_dsp_tile_us: u64,
        late_dsp_tiles: u64,
        stream_uptime_secs: u64,
    ) {
        self.telemetry
            .total_input_frames
            .store(total_input_frames, Ordering::Relaxed);
        self.telemetry
            .total_output_frames
            .store(total_output_frames, Ordering::Relaxed);
        self.telemetry
            .overload_count
            .store(overload_count, Ordering::Relaxed);
        if let Some(pct) = queue_fill_pct {
            store_f64(&self.telemetry.queue_fill_pct, pct);
        }
        if let Some(ms) = buffer_fill_ms {
            store_f64(&self.telemetry.buffer_fill_ms, ms);
        }
        self.telemetry.asrc_mode.store(
            match asrc_mode {
                DriftMode::Off => 0,
                DriftMode::Observe => 1,
                DriftMode::Correct => 2,
            },
            Ordering::Relaxed,
        );
        store_f64(&self.telemetry.asrc_correction_ppm, asrc_correction_ppm);
        store_f64(
            &self.telemetry.drift_estimate_ppm,
            drift_estimate_ppm.unwrap_or(f64::NAN),
        );
        self.telemetry
            .xrun_count
            .store(xrun_count, Ordering::Relaxed);
        self.telemetry
            .empty_polls
            .store(empty_polls, Ordering::Relaxed);
        self.telemetry
            .idle_entries
            .store(idle_entries, Ordering::Relaxed);
        self.telemetry
            .idle_tiles
            .store(idle_tiles, Ordering::Relaxed);
        self.telemetry
            .dropped_chunks
            .store(dropped_chunks, Ordering::Relaxed);
        self.telemetry
            .processed_chunks
            .store(processed_chunks, Ordering::Relaxed);
        self.telemetry
            .asrc_starvations
            .store(asrc_starvations, Ordering::Relaxed);
        self.telemetry
            .asrc_overruns
            .store(asrc_overruns, Ordering::Relaxed);
        self.telemetry
            .asrc_fault_active
            .store(asrc_fault_active, Ordering::Relaxed);
        self.telemetry
            .max_dsp_tile_us
            .store(max_dsp_tile_us, Ordering::Relaxed);
        self.telemetry
            .late_dsp_tiles
            .store(late_dsp_tiles, Ordering::Relaxed);
        self.telemetry
            .stream_uptime_secs
            .store(stream_uptime_secs, Ordering::Relaxed);
    }
}

/// High-level reason why `run_streaming` exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamExitReason {
    /// Playback was stopped via `control.stop()`.
    Stopped,
    /// An upstream sample rate transition was detected and filter tails have been smoothly drained.
    RateChanged { new_rate: PcmRateHz, channels: u8 },
    /// A rebuild was requested ([`DaemonControlHandle::request_rebuild`]) and filter tails have
    /// been drained; the caller re-prepares the pipeline at the current input rate.
    Rebuild,
}

/// Length of the lifecycle's pre-SRC gain fade, in frames of the decimated input.
const LIFECYCLE_FADE_FRAMES: usize = 256;

/// The part of the stop/rate-switch drain that clears the SRC and the interpolation cascade, in
/// frames of the decimated input. The delay of the stages that delay by whole blocks (a linear-phase
/// EQ, a convolution, the limiter) is added on top of it
/// ([`ChannelWorkerPool::stage_drain_frames`]), so with none of them the drain is exactly this plus
/// the fade.
const DRAIN_BASE_FRAMES: usize = 256;

/// Long-lived DSP worker pool shared by successive streaming sessions (Design §3.4).
///
/// Worker threads (and the placement/RT priority applied to them) are created on
/// the first stream and kept across rate switches and device reconnects; each
/// later stream only rebuilds per-channel DSP state via `reconfigure`.
#[derive(Default)]
pub struct DspSession {
    processor: Option<TileProcessor>,
}

impl DspSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the worker pool has been spawned yet.
    pub fn is_active(&self) -> bool {
        self.processor.is_some()
    }

    #[allow(clippy::too_many_arguments)]
    fn configure(
        &mut self,
        channels: usize,
        phase: audigma_dsp::config::FilterPhase,
        apodization: audigma_dsp::config::Apodization,
        topology: PipelineTopology,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        input_config: InputDspConfig,
        extras: TileProcessorExtras<'_>,
        worker_setup: Option<WorkerSetup>,
    ) -> Result<&mut TileProcessor, EngineError> {
        if self
            .processor
            .as_ref()
            .is_some_and(|p| p.channels() != channels)
        {
            // Channel count is constant for a daemon; a mismatch means a fresh pool.
            self.processor = None;
        }
        match self.processor {
            Some(ref mut processor) => processor.reconfigure(
                phase,
                apodization,
                topology,
                tile_baseband_frames,
                target_dsd,
                true,
                Some(input_config),
                extras,
            )?,
            None => {
                self.processor = Some(TileProcessor::new_with_input(
                    channels,
                    phase,
                    apodization,
                    topology,
                    tile_baseband_frames,
                    target_dsd,
                    true,
                    input_config,
                    worker_setup,
                    extras,
                )?);
            }
        }
        Ok(self.processor.as_mut().expect("processor configured above"))
    }
}

/// Prepared real-time live streaming pipeline.
#[derive(Clone)]
pub struct LivePipeline {
    settings: Settings,
    plan: ResolvedPipelinePlan,
    topology: PipelineTopology,
    carrier: IdleCarrierFormat,
    worker_setup: Option<WorkerSetup>,
    /// The EQ of the configured slots, compiled for this pipeline's running rate.
    eq: Option<Arc<CompiledEq>>,
    /// Pre-built convolutions by running rate, the pool picks the entry of this pipeline's rate
    /// ([`Self::with_convolution`]); `None` is no convolution.
    convolution: Option<Arc<ConvolutionBank>>,
}

impl LivePipeline {
    pub fn prepare(settings: Settings, input_rate: PcmRateHz) -> Result<Self, EngineError> {
        Self::prepare_with_workers(settings, input_rate, None)
    }

    pub fn prepare_with_workers(
        settings: Settings,
        input_rate: PcmRateHz,
        worker_setup: Option<WorkerSetup>,
    ) -> Result<Self, EngineError> {
        let plan = settings.explain_for_input_rate(input_rate)?;
        let target_spec = plan.stream_spec.target;
        let topology = PipelineTopology::resolve(input_rate, target_spec)?;
        let carrier = IdleCarrierFormat::from_settings(&settings, &target_spec);
        // Compiled here, off the real-time thread, for the running rate. A rate switch or a
        // rebuild prepares a new pipeline and so recompiles.
        let positions = settings
            .input
            .clone()
            .unwrap_or_default()
            .resolved_channel_positions();
        let eq = settings.compile_eq(&positions, topology.intermediate_rate, PreampMode::Auto)?;
        if let Some(chain) = &eq
            && chain.channel_count() != usize::from(plan.stream_spec.channels)
        {
            return Err(EngineError::InvalidTopology {
                message: format!(
                    "input.channel_positions names {} channels, the stream has {}",
                    chain.channel_count(),
                    plan.stream_spec.channels
                ),
            });
        }

        Ok(Self {
            settings,
            plan,
            topology,
            carrier,
            worker_setup,
            eq: eq.map(Arc::new),
            convolution: None,
        })
    }

    /// The EQ chain this pipeline runs, compiled at [`Self::intermediate_rate`]; `None` when
    /// there is none.
    pub fn eq(&self) -> Option<&CompiledEq> {
        self.eq.as_deref()
    }

    /// [`Self::eq`] as the shared chain, so a caller that compiled this pipeline only to check a
    /// configuration can publish the same chain instead of compiling it again.
    pub fn eq_shared(&self) -> Option<Arc<CompiledEq>> {
        self.eq.clone()
    }

    /// Sets or replaces the thread initialization hook for channel worker threads.
    pub fn set_worker_setup(&mut self, setup: Option<WorkerSetup>) {
        self.worker_setup = setup;
    }

    /// Runs the per-channel FIR convolution of `bank` in the pool, the entry for this pipeline's
    /// [`Self::intermediate_rate`] (`None` removes it). The bank is compiled off the loop thread for
    /// every rate the stream can reach; a rate switch prepares a new pipeline and hands it the same
    /// bank, so the loop thread only picks the entry and allocates the `Convolver` states. The
    /// stage adds `B + lead` samples of latency, which the stop/drain covers.
    ///
    /// # Errors
    /// [`EngineError::ConvolutionRateMissing`] / [`EngineError::ConvolutionChannelMismatch`]: checked
    /// here so a bad bank fails before the stream starts, never as a silent bypass.
    pub fn with_convolution(
        mut self,
        bank: Option<Arc<ConvolutionBank>>,
    ) -> Result<Self, EngineError> {
        if let Some(bank) = &bank {
            bank.select(
                self.topology.intermediate_rate,
                usize::from(self.plan.stream_spec.channels),
            )?;
        }
        self.convolution = bank;
        Ok(self)
    }

    /// The rate the clock-drift ASRC takes in: the decimated input when the pipeline decimates,
    /// else the input rate.
    fn asrc_in_rate(&self) -> PcmRateHz {
        if self.topology.decimation_stages > 0 {
            self.topology.intermediate_rate
        } else {
            self.topology.input_rate
        }
    }

    /// The input stage of this pipeline's pool: PCM decimation, raw-DSD decode and the resampling
    /// to the cascade input rate. `adaptive` selects the clock-drift ASRC over the fixed rational
    /// SRC. The single place the live loop and [`Self::latency`] build it from.
    fn input_dsp_config(&self, adaptive: bool, dsd: Option<DsdDecodeConfig>) -> InputDspConfig {
        let resampling = if adaptive {
            let asrc_in_rate = self.asrc_in_rate();
            InputResampling::Adaptive {
                input_rate: asrc_in_rate,
                output_rate: self.topology.intermediate_rate,
                max_correction_ppm: f64::from(self.settings.resolved_max_clock_drift_ppm()),
            }
        } else if self.topology.requires_rational_src {
            InputResampling::Rational {
                input_rate: self.topology.input_rate,
                output_rate: self.topology.intermediate_rate,
            }
        } else {
            InputResampling::None
        };
        InputDspConfig {
            pcm_decimation_stages: self.topology.decimation_stages,
            dsd,
            resampling,
        }
    }

    /// Where this pipeline delays the signal, by stage group, as the pool that streaming builds
    /// reports it (`ChannelWorkerPool::latency`): `raw_dsd` selects the native-DSD input figure.
    ///
    /// Builds a throwaway inline pool (no worker threads, not real-time) from this pipeline's own
    /// settings and bank, so the pool stays the single source of truth for the figures. It
    /// assumes drift correction is off (the rational SRC): the adaptive ASRC's delay is the
    /// same filter at the nominal ratio. This allocates the cascade and the convolver state: for
    /// tools (`config explain`, offline reports), not the loop.
    ///
    /// # Errors
    /// Pool construction failures, e.g. a bank without an entry for this rate.
    pub fn latency(&self, raw_dsd: bool) -> Result<PipelineLatency, EngineError> {
        let dsd = raw_dsd.then_some(DsdDecodeConfig {
            decimation_stages: self.topology.decimation_stages,
            gain_db: 0.0,
        });
        let pool = TileProcessor::new_with_input(
            usize::from(self.plan.stream_spec.channels),
            self.plan.dsp_config.phase,
            self.plan.dsp_config.apodization,
            self.topology,
            TILE_BASEBAND_FRAMES,
            self.topology.target_dsd_config(&self.plan.dsp_config),
            false,
            self.input_dsp_config(false, dsd),
            Some(WorkerSetup {
                workers: Some(0),
                ..WorkerSetup::default()
            }),
            TileProcessorExtras {
                convolution: self.convolution.as_deref(),
                eq_phase: self.settings.eq_config().phase(),
                hooks: None,
                limiter: self.settings.limiter(),
            },
        )?;
        pool.latency(raw_dsd)
    }

    /// Returns the resolved input sample rate.
    #[inline]
    pub fn input_rate(&self) -> PcmRateHz {
        self.topology.input_rate
    }

    /// Returns the resolved intermediate sample rate.
    #[inline]
    pub fn intermediate_rate(&self) -> PcmRateHz {
        self.topology.intermediate_rate
    }

    /// Returns the resolved pipeline topology.
    #[inline]
    pub fn topology(&self) -> &PipelineTopology {
        &self.topology
    }

    /// Returns the resolved pipeline plan.
    #[inline]
    pub fn plan(&self) -> &ResolvedPipelinePlan {
        &self.plan
    }

    /// Runs the streaming loop reading from `input`, converting, and writing to `output`.
    pub fn run_streaming(
        &self,
        input: &mut dyn AudioInput,
        output: &mut dyn AudioOutput,
        control: DaemonControlHandle,
    ) -> Result<StreamExitReason, EngineError> {
        self.run_streaming_with_bridge(input, output, control, None)
    }

    /// Runs the streaming loop with an optional hardware volume bridge (`Design.md §1.8`).
    ///
    /// Uses a throwaway [`DspSession`]; long-lived callers should keep one and call
    /// [`Self::run_streaming_with_session`] so worker threads survive rate switches.
    pub fn run_streaming_with_bridge(
        &self,
        input: &mut dyn AudioInput,
        output: &mut dyn AudioOutput,
        control: DaemonControlHandle,
        hw_bridge: Option<&mut dyn crate::traits::HardwareVolumeBridge>,
    ) -> Result<StreamExitReason, EngineError> {
        self.run_streaming_with_session(&mut DspSession::new(), input, output, control, hw_bridge)
    }

    /// Runs the streaming loop on the persistent worker pool owned by `session`.
    /// The pool is created on first use and re-targeted (not respawned) afterwards.
    pub fn run_streaming_with_session(
        &self,
        session: &mut DspSession,
        input: &mut dyn AudioInput,
        output: &mut dyn AudioOutput,
        control: DaemonControlHandle,
        mut hw_bridge: Option<&mut dyn crate::traits::HardwareVolumeBridge>,
    ) -> Result<StreamExitReason, EngineError> {
        let _ftz = ScopedFtzDaz::new();
        let target_spec = self.plan.stream_spec.target;
        let num_channels = self.plan.stream_spec.channels as usize;

        let is_dsd = self.topology.is_dsd();
        let target_dsd = self.topology.target_dsd_config(&self.plan.dsp_config);

        let drift_mode = DriftMode::resolve(
            self.settings.drift_correction(),
            self.settings.output_backend() == Some(audigma_settings::OutputBackend::Alsa),
            input.input_clock(),
        );
        tracing::info!(
            target: "audigma::engine",
            event = audigma_log::DRIFT_MODE,
            setting = ?self.settings.drift_correction(),
            input_clock = ?input.input_clock(),
            mode = drift_mode.as_str(),
            "drift handling resolved"
        );
        // Only `Correct` puts the ASRC in the audio path; `Observe` measures with 0 ppm applied.
        let is_adaptive = drift_mode == DriftMode::Correct;
        let max_ppm = f64::from(self.settings.resolved_max_clock_drift_ppm());
        let asrc_in_rate = self.asrc_in_rate();
        let raw_dsd_input = input.dsd_decode_config();
        let input_config = self.input_dsp_config(is_adaptive, raw_dsd_input);

        let processor = session.configure(
            num_channels,
            self.plan.dsp_config.phase,
            self.plan.dsp_config.apodization,
            self.topology,
            TILE_BASEBAND_FRAMES,
            target_dsd,
            input_config,
            TileProcessorExtras {
                convolution: self.convolution.as_deref(),
                eq_phase: self.settings.eq_config().phase(),
                hooks: None,
                limiter: self.settings.limiter(),
            },
            self.worker_setup.clone(),
        )?;
        let mult = processor.rate_multiplier();

        // The loudness status describes this run only: `_loudness_run` clears it on every exit.
        let _loudness_run = LoudnessRun(&control.loudness);
        // The crossfeed status describes this run only: `_crossfeed_run` clears it on every exit.
        let _crossfeed_run = CrossfeedRun(&control.crossfeed);
        let pipeline_latency = processor.latency(raw_dsd_input.is_some())?;
        // The convolution, latency and safety-counter status describe this run only: `stream_run`
        // clears them.
        let safety_counters = Arc::new(SafetyCounters::new(
            num_channels,
            processor.has_limiter(),
            !is_dsd,
        ));
        let stream_run = StreamRun::start(
            &control.stream,
            StreamInfo {
                convolution: self
                    .convolution
                    .as_deref()
                    .and_then(|bank| {
                        bank.select(self.topology.intermediate_rate, num_channels)
                            .ok()
                    })
                    .map(|c| StreamConvolution {
                        running_rate_hz: c.rate_hz,
                        lead_samples: c.lead_samples,
                        preamp_db: c.preamp_db,
                        peak_gain_db: c.peak_gain_db,
                    }),
                latency: pipeline_latency,
                reported: None,
                counters: Arc::clone(&safety_counters),
            },
        );
        let dsp_latency_ns = (pipeline_latency.total.seconds * 1e9).round() as u64;
        let mut reported_latency: Option<LatencyReport> = None;
        // Publishes the end-to-end delay to the input's sources and the output's graph
        // (`docs/backends/PipeWire.md §5`) when it differs from what this run last published.
        // Its parts are nominal sizes, so it changes only when a device's own latency does.
        macro_rules! publish_latency {
            () => {
                if let Some(input_latency) = input.latency() {
                    let report = LatencyReport {
                        input: input_latency,
                        dsp_ns: dsp_latency_ns,
                        output: output.latency().unwrap_or_default(),
                    };
                    if reported_latency != Some(report) {
                        input.publish_latency(&report);
                        output.publish_latency(&report);
                        stream_run.set_reported(report);
                        reported_latency = Some(report);
                    }
                }
            };
        }
        publish_latency!();

        // The EQ site is live from here to every exit of this run; `eq_run` hands the return queue's
        // producer back and clears the site on drop.
        let mut eq_run = EqRun::start(
            &control.eq,
            processor.cascade_input_rate(),
            processor.channels(),
        );
        let mut eq_resolver = EqResolver::new(
            self.eq.clone(),
            processor.cascade_input_rate(),
            processor.eq_phase(),
            processor.channels(),
            processor.eq_fade_samples(),
        );

        // Deadline-miss aggregation is enabled for every live streaming pipeline. The
        // aggregator owns its own non-real-time thread and only reads atomics updated by
        // the audio loop.
        let late_counters: LateCounterSource = {
            let control = control.clone();
            Arc::new(move || control.late_counters())
        };
        // End-to-end feed-loop timing (read, prep, DSP, emit, device headroom). Same
        // contract as above: the loop touches atomics only; reporting is off-thread.
        let loop_telemetry = Arc::new(LoopTimingTelemetry::new());
        let _late_monitor = processor.late_telemetry().map(|telemetry| {
            let headroom: HeadroomSource = {
                let loop_telemetry = Arc::clone(&loop_telemetry);
                Arc::new(move || loop_telemetry.take_headroom_window())
            };
            LateTileMonitor::spawn(
                telemetry,
                late_counters,
                self.settings.rt_report_interval(),
                Some(processor.timings()),
                Some(headroom),
            )
        });
        let mut loop_probe = LoopProbe::new(Arc::clone(&loop_telemetry));
        let _loop_monitor = LoopTimingMonitor::spawn(
            Arc::clone(&loop_telemetry),
            {
                let control = control.clone();
                Arc::new(move || control.late_counters())
            },
            self.settings.rt_report_interval(),
            processor
                .late_telemetry()
                .map_or(0, |telemetry| telemetry.budget_us()),
            Some(processor.timings()),
        );

        let pcm_sample_format = match target_spec {
            TargetRateSpec::Pcm { sample_format, .. } => sample_format,
            _ => SampleFormat::F32,
        };
        let mut pcm_quantizer = PcmQuantizer::new(
            pcm_sample_format,
            self.plan.dsp_config.dither,
            self.plan.dsp_config.dither_tpdf_seed,
            num_channels,
        );
        // The drift controller is shared; workers only apply its common ratio.
        let mut asrc_drift_ctrl = (drift_mode != DriftMode::Off).then(|| {
            ClockDriftController::new(
                ClockDriftConfig {
                    max_correction_ppm: max_ppm,
                    ..Default::default()
                },
                is_adaptive,
            )
        });

        // The DoP word comes from the opened device when it negotiated one (`auto`).
        let carrier = self.carrier.for_output(output);
        if let IdleCarrierFormat::DoP(fmt) = carrier {
            tracing::info!(
                target: "audigma::engine",
                dop_format = ?fmt,
                negotiated = output.dop_format().is_some(),
                "DoP word resolved"
            );
        }
        let mut dop_packer = match carrier {
            IdleCarrierFormat::DoP(fmt) => Some(DopPacker::new(fmt)),
            _ => None,
        };

        // The drain clears the fade, the cascade and the delay of every stage that delays by whole
        // blocks (the linear-phase EQ, the convolution, the limiter).
        let mut lifecycle = LifecycleController::new(
            carrier,
            DRAIN_BASE_FRAMES + processor.stage_drain_frames(),
            LIFECYCLE_FADE_FRAMES,
        );
        let _ = lifecycle.start();

        let cascade_tile_len = processor.output_frame_capacity() * mult;
        let input_tile_frames = processor.input_frame_capacity();

        let mut in_channels: Vec<Vec<f64>> = (0..num_channels)
            .map(|_| vec![0.0; input_tile_frames])
            .collect();
        let mut dsd_in_channels: Vec<Vec<u8>> = (0..num_channels)
            .map(|_| vec![0; processor.input_dsd_byte_capacity()])
            .collect();
        let mut frame_gains = vec![FrameGain::Preserve; TILE_BASEBAND_FRAMES];

        let staging_len = (cascade_tile_len * 4 * num_channels.max(2)).max(16384);
        let mut transport_staging = vec![0u8; staging_len];

        // Pre-allocate the high-rate PCM output staging buffer so the streaming
        // loop never allocates per tile.
        let pcm_bytes_per_sample = pcm_quantizer.as_ref().map_or(4, |q| q.bytes_per_sample());
        let mut pcm_staging =
            Vec::with_capacity(cascade_tile_len * pcm_bytes_per_sample * num_channels);

        let start_time = Instant::now();
        let mut total_input_frames = 0u64;
        let mut total_output_frames = 0u64;
        let mut overload_events = 0u64;
        let mut consecutive_empty_tiles = 0usize;
        let mut is_idle = false;
        // Require at least ~70-100 ms of continuous zero frames before declaring the stream stopped/idle.
        let idle_threshold_tiles =
            (self.topology.intermediate_rate.get() as usize / (TILE_BASEBAND_FRAMES * 10)).max(20);
        let mut empty_since: Option<Instant> = None;
        // Idle fill must start while the device still holds audio: keep at least this much
        // queued (two tiles plus scheduling slack) before the grace window gives up.
        let idle_fill_margin_us = (2.0 * TILE_BASEBAND_FRAMES as f64
            / self.topology.intermediate_rate.get() as f64
            * 1e6) as u64
            + 5_000;
        let mut empty_polls_total = 0u64;
        let mut idle_entries_total = 0u64;
        let mut idle_tiles_total = 0u64;
        let mut asrc_starvations_total = 0u64;
        let mut asrc_overruns_total = 0u64;
        let mut asrc_in_starvation = false;
        let mut asrc_in_overrun = false;
        let mut current_drift_ppm = 0.0f64;
        let mut pending_rate_switch: Option<PcmRateHz> = None;
        let mut last_telemetry_time = Instant::now();

        let mut reported_state = lifecycle.state();
        control.set_lifecycle_state(reported_state);

        macro_rules! sync_telemetry {
            ($force:expr) => {
                if $force || last_telemetry_time.elapsed() >= Duration::from_millis(150) {
                    last_telemetry_time = Instant::now();
                    let cur_state = lifecycle.state();
                    if cur_state != reported_state {
                        control.set_lifecycle_state(cur_state);
                        reported_state = cur_state;
                    }
                    let q_pct = input.buffer_occupancy().and_then(|(fill, cap)| {
                        (cap > 0).then(|| fill as f64 / cap as f64 * 100.0)
                    });
                    let b_ms = input.buffer_fill_secs().map(|s| s * 1000.0);
                    control.set_input_dsd_bit_rate(input.info().dsd_bit_rate.map(|r| r.get()));
                    control.set_input_dsd_gain_db(
                        input.dsd_decode_config().map(|_| control.live_gains().2),
                    );
                    control.update_runtime_stats(
                        total_input_frames,
                        total_output_frames,
                        overload_events,
                        q_pct,
                        b_ms,
                        drift_mode,
                        current_drift_ppm,
                        asrc_drift_ctrl.as_ref().and_then(|c| c.estimate_ppm()),
                        output.xrun_count(),
                        empty_polls_total,
                        idle_entries_total,
                        idle_tiles_total,
                        input.dropped_chunks(),
                        input.processed_chunks(),
                        asrc_starvations_total,
                        asrc_overruns_total,
                        asrc_in_starvation || asrc_in_overrun,
                        processor.max_dsp_tile_us(),
                        processor.total_late_tiles(),
                        start_time.elapsed().as_secs(),
                    );
                    control.set_output_graph_rate(output.graph_rate_hz());
                    safety_counters.store(&processor, pcm_quantizer.as_ref());
                    publish_latency!();
                }
            };
        }

        // The decimator was built with the DSD gain of this input; a different configured
        // gain is applied as the difference in the software gain.
        let built_dsd_gain_db = raw_dsd_input.map(|c| c.gain_db);
        let mut gain_slew = GainSlew::new();
        // The loudness stage's loop side, designing at the EQ-site rate; allocation-free per tile.
        let mut loudness_slew = LoudnessSlew::new(self.topology.intermediate_rate);
        // The crossfeed stage's loop side, designing at the decimated-input rate (where the stage runs).
        let mut crossfeed_slew = CrossfeedSlew::new(self.topology.baseband_rate());
        let mut pending_rebuild = false;
        if !control
            .telemetry
            .live_gains_published
            .load(Ordering::SeqCst)
        {
            control.set_live_gains(
                self.plan.dsp_config.preamp_db,
                self.plan.dsp_config.profile_headroom_db,
                self.settings
                    .input
                    .as_ref()
                    .map_or(0.0, |i| i.dsd_gain_db()),
            );
        }

        let mut last_hw_vol: Option<f64> = None;
        // Audigma is authoritative at connect: every streaming run starts with a handshake,
        // so a freshly (re)built input never overwrites the user volume with its defaults.
        let mut volume_sync = crate::volume_sync::VolumeSync::new();
        let mut last_hw_mute: Option<bool> = None;

        while control.is_active() {
            // Check for dynamic format changes. The rate may equal the current one: a new DSD
            // bit rate or a PCM/DSD flip at the same rate still rebuilds the input decoder.
            if pending_rate_switch.is_none()
                && let Some(new_rate) = input.check_rate_change()
            {
                pending_rate_switch = Some(new_rate);
                lifecycle.request_stop();
            }
            if !pending_rebuild && control.rebuild_requested() {
                pending_rebuild = true;
                lifecycle.request_stop();
            }
            let switching = pending_rate_switch.is_some() || pending_rebuild;

            // Two-way volume / mute sync with the input driver (handshake, push, echo filter)
            volume_sync.step(Instant::now(), &control, input);

            // Compute current dynamic gain based on active volume mode
            let is_muted = control.is_muted();
            let vol_mode = control.get_volume_mode();
            let cur_pct = control.get_volume_percent();

            let volume_min_db =
                volume_curve_min_db(vol_mode, hw_bridge.as_ref().and_then(|b| b.get_db_range()));
            let (target_db, resolved_pct) = match cur_pct {
                Some(pct) => {
                    let db = audigma_dsp::alsamixer_percentage_to_db(pct, volume_min_db);
                    (db, pct)
                }
                None => {
                    let db = control.get_volume();
                    let pct = audigma_dsp::alsamixer_db_to_percentage(db, volume_min_db);
                    (db, pct)
                }
            };
            control.sync_telemetry(target_db, resolved_pct);

            // Synchronize hardware volume if bridge is present and mode is hardware
            if vol_mode == DaemonVolumeMode::Hardware
                && let Some(ref mut bridge) = hw_bridge
            {
                if last_hw_vol != Some(target_db) {
                    let _ = bridge.set_volume_db(target_db);
                    last_hw_vol = Some(target_db);
                }
                if last_hw_mute != Some(is_muted) {
                    let _ = bridge.set_mute(is_muted);
                    last_hw_mute = Some(is_muted);
                }
            }

            let user_vol = vol_mode.digital_volume_db(target_db);
            let is_digital_muted = is_muted && vol_mode.mutes_digitally();
            let (preamp_db, profile_headroom_db, dsd_gain_db) = control.live_gains();
            let dsd_gain_delta_db = built_dsd_gain_db.map_or(0.0, |built| dsd_gain_db - built);
            let total_gain_db = preamp_db + profile_headroom_db + dsd_gain_delta_db + user_vol;

            // Read/split only: channel DSP begins in the workers, not the input driver.
            // Planned drains inject PCM zeros after DSD decoding, preserving the
            // input decoder history while clearing the downstream filter tails.
            let draining_input = switching && lifecycle.is_draining();
            let read_raw_dsd = raw_dsd_input.is_some() && !draining_input;
            let t_read0 = Instant::now();
            let input_units = if draining_input {
                for ch in in_channels.iter_mut() {
                    ch.fill(0.0);
                }
                TILE_BASEBAND_FRAMES
            } else if read_raw_dsd {
                let mut slices: DsdMutSlices<'_> = dsd_in_channels
                    .iter_mut()
                    .map(|v| v.as_mut_slice())
                    .collect();
                input.read_dsd_bytes(&mut slices)?
            } else {
                let mut slices: ChannelMutSlices<'_> =
                    in_channels.iter_mut().map(|v| v.as_mut_slice()).collect();
                input.read_channels(&mut slices)?
            };

            let t_read1 = Instant::now();
            if input_units == 0 && !switching {
                let empty_for = empty_since.get_or_insert_with(Instant::now).elapsed();
                empty_polls_total = empty_polls_total.saturating_add(1);
                // During active streaming, allow a grace window (up to ~100 ms) for the next
                // PipeWire quantum to arrive before synthesizing and writing idle silence tiles.
                // The window ends early once the device buffer is nearly drained, so idle fill
                // always starts before an underrun (a stop or track change mid-stream).
                let device_low = output
                    .buffered_us()
                    .is_some_and(|b| b <= idle_fill_margin_us + output.pull_us());
                if total_input_frames > 0
                    && !is_idle
                    && empty_for < Duration::from_millis(100)
                    && !device_low
                {
                    sync_telemetry!(false);
                    std::thread::sleep(Duration::from_micros(500));
                    continue;
                }

                // When input is temporarily idle or quiet in live streaming:
                // Emit continuous idle / silence frames to keep DAC clock locked and prevent ALSA XRuns.
                idle_tiles_total = idle_tiles_total.saturating_add(1);
                let idle_tile_frames = TILE_BASEBAND_FRAMES;
                // The glide runs in wall-clock time, not in audio frames: an idle tile ends a
                // glide the stream left unfinished, so a stage that glided in as the input ran
                // dry still reports the design it settles on. The controls are dropped: the
                // pool runs nothing while idle, and the first tile after resume starts from the
                // settled design (the state it holds is the stale one the unchanged design resumes with).
                let _ = crossfeed_slew.next(control.crossfeed().as_ref(), idle_tile_frames);
                control.crossfeed.publish(&crossfeed_slew);
                let idle_bytes = match carrier {
                    IdleCarrierFormat::NativeDsd => {
                        let dsd_u32_frames = (idle_tile_frames * mult) / 32;
                        dsd_u32_frames * STEREO_DSD_U32_FRAME_BYTES
                    }
                    IdleCarrierFormat::DoP(ref fmt) => {
                        let dop_frames = (idle_tile_frames * mult) / 16;
                        dop_frames * fmt.bytes_per_stereo_frame()
                    }
                    IdleCarrierFormat::Pcm => idle_tile_frames * mult * 4 * num_channels,
                };

                let to_write = idle_bytes.min(transport_staging.len());
                let written = lifecycle.emit_idle_frames(&mut transport_staging[..to_write]);
                if written > 0 {
                    loop_probe.timed_emit(output, |o| {
                        write_output_all(o, &transport_staging[..written])
                    })?;
                }
                consecutive_empty_tiles = consecutive_empty_tiles.saturating_add(1);
                if consecutive_empty_tiles >= idle_threshold_tiles && !is_idle {
                    is_idle = true;
                    idle_entries_total = idle_entries_total.saturating_add(1);
                    // The ASRC is not updated while idle; clear the latched fault
                    // state so status does not report a stale [FAULT ACTIVE], and restart
                    // the drift measurement (the estimate is kept).
                    asrc_in_starvation = false;
                    asrc_in_overrun = false;
                    if let Some(ref mut drift_ctrl) = asrc_drift_ctrl {
                        current_drift_ppm = drift_ctrl.on_idle();
                    }
                }
                sync_telemetry!(false);
                // Idle fill must outpace the device: emit a tile per half tile of sleep and
                // let the blocking write absorb the surplus. No sleep floor: at 352.8 kHz and
                // above a tile is under 1 ms, and a 1 ms floor emits less than real time.
                // Skip the sleep entirely while the device is low, so oversleeping cannot
                // underrun it.
                let device_low = output
                    .buffered_us()
                    .is_some_and(|b| b <= idle_fill_margin_us + output.pull_us());
                if !device_low {
                    std::thread::sleep(Duration::from_secs_f64(
                        idle_tile_frames as f64
                            / self.topology.intermediate_rate.get() as f64
                            / 2.0,
                    ));
                }
                continue;
            }

            if is_idle {
                is_idle = false;
                processor.reset_output()?;
                let _ = lifecycle.start();
            }
            empty_since = None;
            consecutive_empty_tiles = 0;
            let baseband_frames = if read_raw_dsd {
                processor.dsd_baseband_frames(input_units)?
            } else {
                processor.pcm_baseband_frames(input_units)?
            };
            // Retain the existing telemetry units: decoded PCM frames for DSD
            // input, source PCM frames otherwise.
            total_input_frames += if read_raw_dsd {
                processor.dsd_decoded_frames(input_units)?
            } else {
                input_units
            } as u64;

            // Prepare one channel-independent lifecycle envelope. Workers apply
            // it after decimation and before SRC, in the original operation order.
            let action = lifecycle.prepare_input_gains(&mut frame_gains[..baseband_frames]);

            // Check if muting drain finished
            if action == BlockAction::Drained {
                if let Some(new_rate) = pending_rate_switch {
                    return Ok(StreamExitReason::RateChanged {
                        new_rate,
                        channels: self.plan.stream_spec.channels,
                    });
                }
                if pending_rebuild {
                    return Ok(StreamExitReason::Rebuild);
                }
                if !control.is_active() {
                    return Ok(StreamExitReason::Stopped);
                }
            }

            // Update the shared drift controller once BEFORE worker SRC execution. Drain
            // tiles are synthesized zeros and say nothing about the producer's clock.
            if baseband_frames > 0 && !draining_input {
                // Baseband frames enter the SRC stage at `asrc_in_rate`.
                let dt = baseband_frames as f64 / asrc_in_rate.get() as f64;
                if let Some(ref mut drift_ctrl) = asrc_drift_ctrl {
                    // Only control the ASRC when the input can report a real
                    // buffered duration. A slot-count fallback would assume a
                    // fixed quantum and inject a wrong correction.
                    if let Some(secs) = input.buffer_fill_secs() {
                        let ppm = match drift_ctrl.update(secs, dt) {
                            Ok(p) => {
                                asrc_in_starvation = false;
                                asrc_in_overrun = false;
                                p
                            }
                            Err(ClockDriftError::Starvation { .. }) => {
                                if !asrc_in_starvation {
                                    asrc_in_starvation = true;
                                    asrc_starvations_total =
                                        asrc_starvations_total.saturating_add(1);
                                }
                                asrc_in_overrun = false;
                                drift_ctrl.applied_ppm()
                            }
                            Err(ClockDriftError::Overrun { .. }) => {
                                if !asrc_in_overrun {
                                    asrc_in_overrun = true;
                                    asrc_overruns_total = asrc_overruns_total.saturating_add(1);
                                }
                                asrc_in_starvation = false;
                                drift_ctrl.applied_ppm()
                            }
                        };
                        current_drift_ppm = ppm;
                    }
                }
            }

            // Update the buffer-fill context used by late-tile capture. This is a
            // lock-free atomic publish; the audio loop adds no I/O or formatting.
            processor.set_buffer_fill_ms(input.buffer_fill_secs().map(|s| s * 1000.0));

            let eq_returns = eq_run
                .returns
                .as_mut()
                .expect("producer taken at run start");
            let loudness_settings = control.loudness();
            let reference_db = loudness_settings.reference.to_db(volume_min_db);
            let loudness = loudness_slew.next(
                &LoudnessTarget {
                    enabled: loudness_settings.enabled,
                    level_db: target_db - reference_db,
                    strength: loudness_settings.strength,
                    cap_db: loudness_settings.cap_db,
                    digital_volume_db: user_vol,
                },
                baseband_frames,
                f64::from(asrc_in_rate.get()),
            );
            control
                .loudness
                .publish(loudness.is_some(), reference_db, &loudness_slew);
            let crossfeed_target = control.crossfeed();
            let crossfeed = crossfeed_slew.next(crossfeed_target.as_ref(), baseband_frames);
            control.crossfeed.publish(&crossfeed_slew);
            let controls = InputTileControls {
                frame_gains: &frame_gains[..baseband_frames],
                gain: gain_slew.next(
                    total_gain_db,
                    is_digital_muted,
                    baseband_frames,
                    f64::from(asrc_in_rate.get()),
                ),
                drift_ppm: current_drift_ppm,
                eq: eq_resolver.begin(&control.eq.slot, &control.eq.generation, eq_returns),
                loudness,
                crossfeed,
                hook: HookControls::none(),
                // `L - M` is published live as the profile headroom (0 for PCM targets).
                dsd_safety_margin_db: self.plan.dsp_config.max_stable_input_dbfs
                    - profile_headroom_db,
            };
            let t_dsp0 = Instant::now();
            let proc_len = if read_raw_dsd {
                let slices: DsdSlices<'_> = dsd_in_channels
                    .iter()
                    .map(|ch| &ch[..input_units])
                    .collect();
                processor.process_input_dsd(&slices, controls)?
            } else {
                let slices: ChannelSlices<'_> =
                    in_channels.iter().map(|ch| &ch[..input_units]).collect();
                processor.process_input_pcm(&slices, controls)?
            };
            eq_resolver.advance(proc_len, eq_returns);
            control.eq.applied_preamp.store(
                eq_resolver
                    .current()
                    .map_or(f64::NAN, |c| c.preamp_db())
                    .to_bits(),
                Ordering::Relaxed,
            );
            loop_probe.record_stages(
                t_read1.saturating_duration_since(t_read0),
                t_dsp0.saturating_duration_since(t_read1),
                t_dsp0.elapsed(),
            );

            if proc_len > 0 {
                let req_out = proc_len * mult;

                if is_dsd {
                    let out_l = processor.channel_dsd(0);
                    let out_r = processor.channel_dsd(1);

                    let ov = processor.total_overload_count();
                    if ov > overload_events {
                        lifecycle.report_overload_trip();
                        overload_events = ov;
                    }

                    // Pack and emit
                    let frames = loop_probe.timed_emit(output, |o| {
                        pack_and_write_stereo_dsd(
                            carrier,
                            &mut dop_packer,
                            out_l,
                            out_r,
                            &mut transport_staging,
                            o,
                        )
                    })?;
                    total_output_frames += frames as u64;
                } else {
                    // High-rate PCM output. Quantize to the configured target sample
                    // format. Writing f32 bit patterns into an integer ALSA stream
                    // previously caused extreme clipping.
                    pcm_staging.clear();
                    if let Some(quantizer) = pcm_quantizer.as_mut() {
                        let channels: ChannelSlices<'_> = (0..num_channels)
                            .map(|c| &processor.channel_pcm(c)[..req_out])
                            .collect();
                        quantizer.write_interleaved(&channels, &mut pcm_staging);
                    }
                    loop_probe.timed_emit(output, |o| write_output_all(o, &pcm_staging))?;

                    total_output_frames += req_out as u64;
                }
            }

            sync_telemetry!(false);
        }

        // Clean planned stop
        sync_telemetry!(true);
        let _ = (reported_state, last_telemetry_time, reported_latency);
        lifecycle.request_stop();
        control.set_state(DaemonState::DrainingMuting);

        // Emit silence/tail frames to guarantee zero clicks
        let tail_bytes = 1024
            * match carrier {
                IdleCarrierFormat::NativeDsd => STEREO_DSD_U32_FRAME_BYTES,
                IdleCarrierFormat::DoP(fmt) => fmt.bytes_per_stereo_frame(),
                IdleCarrierFormat::Pcm => 4 * num_channels,
            };
        let mut tail_buf = vec![0u8; tail_bytes];
        lifecycle.emit_idle_frames(&mut tail_buf);
        let _ = output.write_all(&tail_buf);
        let _ = output.flush();

        control.set_state(DaemonState::Stopped);

        Ok(StreamExitReason::Stopped)
    }
}
