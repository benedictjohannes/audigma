//! `audigma-engine`: Pure-Rust audio pipeline planner, offline converter, and abstract I/O traits
//! (`Design.md §3.4`).
//!
//! Provides:
//! - Abstract, zero-FFI `AudioInput` and `AudioOutput` stream traits.
//! - Offline pipeline runner (`OfflinePipeline`) chaining channel topology conditioning,
//!   pre-modulator gain staging, two-pass true-peak analysis (`peak_analysis = "two-pass"`),
//!   polyphase rational SRC, 2^K half-band FIR cascades, 5th-order CRFB delta-sigma modulators,
//!   and container egress.
//! - Deterministic seeding, gapless `trim-to-duration` phase-alignment, and `preserve-tail` flushing.

pub mod asrc;
pub mod convolution;
pub mod cpu;
pub mod crossfeed_slew;
pub mod decimator;
pub mod eq_resolver;
pub mod gain_slew;
pub mod hooks;
pub mod late;
pub mod latency;
pub mod lifecycle;
pub mod live_pipeline;
pub mod loop_timing;
pub mod loudness_slew;
mod offline_feed;
pub mod offline_pipeline;
pub mod peak;
pub mod pipeline_topology;
pub mod processor;
pub mod queue;
pub mod tail;
pub mod timing;
pub mod traits;
pub mod transport;
pub mod volume_sync;
pub mod worker;

pub use asrc::{ClockDriftConfig, ClockDriftController, ClockDriftError, DriftMode};
pub use convolution::ConvolutionBank;
pub use cpu::{
    CpuInfo, CpuTopology, Placement, PlacementError, ThreadPlacement, resolve as resolve_placement,
};
pub use crossfeed_slew::{CROSSFEED_GLIDE_SECS, CrossfeedControls, CrossfeedSlew};
pub use decimator::{ChannelDecimatorPool, ChannelInputDecimator};
pub use gain_slew::{GAIN_SLEW_DB_PER_SEC, GainRamp, GainSlew, MUTE_FADE_SECS};
pub use hooks::{
    ChannelHook, FrameHook, HookControls, HookCtx, HookFactory, Linearity, OfflineHookControls,
};
pub use late::{
    HeadroomSource, HeadroomWindow, LateCounterSource, LateCounters, LateEpisodeAggregator,
    LateRecord, LateTileMonitor, LateTileTelemetry,
};
pub use latency::{
    InputLatency, LatencyReport, NsRange, OutputLatency, PipelineLatency, StageDelay,
};
pub use lifecycle::{
    BlockAction, FrameGain, IdleCarrierFormat, LifecycleController, LifecycleState,
};
pub use live_pipeline::{
    ConfigState, ConfigStatus, ConvolutionSelection, ConvolutionTelemetry, CrossfeedStatus,
    CrossfeedTelemetry, DaemonControlHandle, DaemonOutputFormat, DaemonState, DaemonTelemetry,
    DaemonVolumeMode, DspSession, EqSelection, EqStatus, LatencyTelemetry, LimiterChannelTelemetry,
    LimiterTelemetry, LivePipeline, LoudnessStatus, PauseReason, ReportedLatencyTelemetry,
    StreamExitReason,
};
pub use loudness_slew::{
    LoudnessBank, LoudnessControls, LoudnessSettings, LoudnessSlew, LoudnessTarget,
};
pub use offline_pipeline::{OFFLINE_CHANNEL_POSITIONS, OfflinePipeline, OfflineReport};
pub use peak::{Pass1PeakResult, measure_true_peak_pass1};
pub use pipeline_topology::PipelineTopology;
pub use processor::TileProcessor;
pub use queue::{AudioSpscQueue, DEFAULT_CHUNK_SAMPLES, TaggedChunk};
pub use tail::TailManager;
pub use timing::{PoolTimings, StageStats, TimingReport, TimingTracker};
pub use traits::{
    AudioInput, AudioOutput, DecoderInput, DeviceLost, DsdDecodeConfig, EngineError,
    HardwareVolumeBridge, MockAudioInput, SeekableSink, StreamSink, VolumeUpdate,
};
pub use transport::{pack_and_write_stereo_dsd, write_output_all};
pub use worker::{
    ChannelWorkerPool, EqControls, EqFade, InputDspConfig, InputResampling, InputStageDelay,
    InputTileControls, TargetDsdConfig, ThreadInitHook, TileProcessorExtras, WaitFn, Waiter,
    WakeFn, WorkerSetup,
};
