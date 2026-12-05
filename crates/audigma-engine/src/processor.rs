//! Centralized DSP tile execution, multi-channel cascade dispatch, and deadline tracking (`Design.md §4.2`).

use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use audigma_dsp::config::{Apodization, FilterPhase, TargetRateSpec};

use crate::convolution::ConvolutionBank;
use crate::late::LateTileTelemetry;
use crate::pipeline_topology::PipelineTopology;
use crate::traits::EngineError;
use crate::worker::{
    ChannelWorkerPool, InputDspConfig, InputResampling, InputTileControls, TargetDsdConfig,
    WorkerSetup,
};

/// Pool entry point taking one block of raw planar DSD input.
type PoolInputDsd =
    fn(&mut ChannelWorkerPool, &[&[u8]], InputTileControls<'_>) -> Result<usize, EngineError>;

/// Pool entry point taking one block of planar PCM input.
type PoolInputPcm =
    fn(&mut ChannelWorkerPool, &[&[f64]], InputTileControls<'_>) -> Result<usize, EngineError>;

/// Executes individual audio tiles through the half-band filter cascade and delta-sigma modulators,
/// measuring wall-clock execution against real-time deadline budgets when real-time tracking is enabled.
pub struct TileProcessor {
    worker_pool: ChannelWorkerPool,
    topology: PipelineTopology,
    tile_baseband_frames: usize,
    tile_budget: Option<Duration>,
    late_telemetry: Option<Arc<LateTileTelemetry>>,
}

impl TileProcessor {
    /// Creates a new `TileProcessor` configured for the specified channel count, filter parameters, and topology.
    ///
    /// If `is_realtime` is `true`, execution time is measured against `tile_baseband_frames / intermediate_rate`
    /// and late tile deadline misses are tracked. If `false` (offline mode), timing overhead is bypassed completely.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        channels: usize,
        phase: FilterPhase,
        apodization: Apodization,
        topology: PipelineTopology,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        is_realtime: bool,
        worker_setup: Option<WorkerSetup>,
    ) -> Result<Self, EngineError> {
        Self::new_configured(
            channels,
            phase,
            apodization,
            topology,
            tile_baseband_frames,
            target_dsd,
            is_realtime,
            None,
            worker_setup,
            None,
        )
    }

    /// Includes input decimation, lifecycle gain, and SRC in worker execution
    /// and timing. A full job's budget is its duration before SRC, so cross-family
    /// conversion does not mistake a larger SRC result for additional input time.
    /// `convolution` adds the per-channel FIR stage ([`ChannelWorkerPool::new_with_input`]).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_input(
        channels: usize,
        phase: FilterPhase,
        apodization: Apodization,
        topology: PipelineTopology,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        is_realtime: bool,
        input_config: InputDspConfig,
        worker_setup: Option<WorkerSetup>,
        convolution: Option<&ConvolutionBank>,
    ) -> Result<Self, EngineError> {
        Self::new_configured(
            channels,
            phase,
            apodization,
            topology,
            tile_baseband_frames,
            target_dsd,
            is_realtime,
            Some(input_config),
            worker_setup,
            convolution,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_configured(
        channels: usize,
        phase: FilterPhase,
        apodization: Apodization,
        topology: PipelineTopology,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        is_realtime: bool,
        input_config: Option<InputDspConfig>,
        worker_setup: Option<WorkerSetup>,
        convolution: Option<&ConvolutionBank>,
    ) -> Result<Self, EngineError> {
        let worker_pool = ChannelWorkerPool::new_with_input(
            channels,
            phase,
            apodization.applied_at(topology.stage0_rate()),
            topology.cascade_stages,
            topology.intermediate_rate,
            tile_baseband_frames,
            target_dsd,
            input_config,
            worker_setup,
            convolution,
        )?;

        let (tile_budget, late_telemetry) =
            Self::timing_for(&topology, tile_baseband_frames, is_realtime, input_config);

        Ok(Self {
            worker_pool,
            topology,
            tile_baseband_frames,
            tile_budget,
            late_telemetry,
        })
    }

    /// Deadline budget and late-tile telemetry for one stream configuration.
    fn timing_for(
        topology: &PipelineTopology,
        tile_baseband_frames: usize,
        is_realtime: bool,
        input_config: Option<InputDspConfig>,
    ) -> (Option<Duration>, Option<Arc<LateTileTelemetry>>) {
        let budget_rate = match input_config.map(|config| config.resampling) {
            Some(
                InputResampling::Rational { input_rate, .. }
                | InputResampling::Adaptive { input_rate, .. },
            ) => input_rate,
            _ => topology.intermediate_rate,
        };
        let tile_budget = if is_realtime {
            Some(Duration::from_secs_f64(
                tile_baseband_frames as f64 / budget_rate.get() as f64,
            ))
        } else {
            None
        };

        let late_telemetry = tile_budget.map(|budget| {
            let output_rate_hz = match topology.target_spec {
                TargetRateSpec::Dsd { bit_rate } => bit_rate.get(),
                TargetRateSpec::Pcm { rate, .. } => rate.get(),
            };
            Arc::new(LateTileTelemetry::new(
                tile_baseband_frames,
                budget,
                topology.input_rate.get(),
                output_rate_hz,
            ))
        });

        (tile_budget, late_telemetry)
    }

    /// Re-targets the persistent worker pool to a new stream configuration
    /// (rate switch, reconnect) without respawning worker threads. Telemetry
    /// counters start fresh, as they did with a newly built processor.
    /// `convolution` is given again on every call: the bank's entry for the new cascade input rate
    /// is picked, or the stage is dropped with `None` ([`ChannelWorkerPool::reconfigure`]).
    #[allow(clippy::too_many_arguments)]
    pub fn reconfigure(
        &mut self,
        phase: FilterPhase,
        apodization: Apodization,
        topology: PipelineTopology,
        tile_baseband_frames: usize,
        target_dsd: Option<TargetDsdConfig>,
        is_realtime: bool,
        input_config: Option<InputDspConfig>,
        convolution: Option<&ConvolutionBank>,
    ) -> Result<(), EngineError> {
        self.worker_pool.reconfigure(
            phase,
            apodization.applied_at(topology.stage0_rate()),
            topology.cascade_stages,
            topology.intermediate_rate,
            tile_baseband_frames,
            target_dsd,
            input_config,
            convolution,
        )?;
        let (tile_budget, late_telemetry) =
            Self::timing_for(&topology, tile_baseband_frames, is_realtime, input_config);
        self.topology = topology;
        self.tile_baseband_frames = tile_baseband_frames;
        self.tile_budget = tile_budget;
        self.late_telemetry = late_telemetry;
        Ok(())
    }

    /// Processes one multi-channel tile through the half-band FIR cascade (PCM output).
    pub fn process_tile_pcm(&mut self, inputs: &[&[f64]]) -> Result<(), EngineError> {
        if let Some(budget) = self.tile_budget {
            let frames = inputs.first().map(|s| s.len()).unwrap_or(0);
            let start = Instant::now();
            self.worker_pool.process_tile_pcm(inputs)?;
            self.record_tile_metrics(frames, start.elapsed(), budget);
        } else {
            self.worker_pool.process_tile_pcm(inputs)?;
        }
        Ok(())
    }

    /// Processes one multi-channel tile through the half-band cascade and delta-sigma modulators (DSD output).
    pub fn process_tile_dsd(&mut self, inputs: &[&[f64]]) -> Result<(), EngineError> {
        if let Some(budget) = self.tile_budget {
            let frames = inputs.first().map(|s| s.len()).unwrap_or(0);
            let start = Instant::now();
            self.worker_pool.process_tile_dsd(inputs)?;
            self.record_tile_metrics(frames, start.elapsed(), budget);
        } else {
            self.worker_pool.process_tile_dsd(inputs)?;
        }
        Ok(())
    }

    /// Dispatches input PCM before any channel DSP and measures all worker stages.
    pub fn process_input_pcm(
        &mut self,
        inputs: &[&[f64]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.timed_input_pcm(inputs, controls, ChannelWorkerPool::process_input_pcm)
    }

    /// [`process_input_pcm`](Self::process_input_pcm) stopping after the interpolation
    /// cascade (no modulation); `channel_pcm` holds the result.
    pub fn process_input_pcm_interpolated(
        &mut self,
        inputs: &[&[f64]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.timed_input_pcm(
            inputs,
            controls,
            ChannelWorkerPool::process_input_pcm_interpolated,
        )
    }

    fn timed_input_pcm(
        &mut self,
        inputs: &[&[f64]],
        controls: InputTileControls<'_>,
        dispatch: PoolInputPcm,
    ) -> Result<usize, EngineError> {
        if let Some(budget) = self.tile_budget {
            let frames = self
                .worker_pool
                .pcm_baseband_frames(inputs.first().map_or(0, |input| input.len()))?;
            let start = Instant::now();
            let produced = dispatch(&mut self.worker_pool, inputs, controls)?;
            self.record_tile_metrics(frames, start.elapsed(), budget);
            Ok(produced)
        } else {
            dispatch(&mut self.worker_pool, inputs, controls)
        }
    }

    /// Dispatches raw DSD before unpacking/decimation and measures all worker stages.
    pub fn process_input_dsd(
        &mut self,
        inputs: &[&[u8]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.timed_input_dsd(inputs, controls, ChannelWorkerPool::process_input_dsd)
    }

    /// [`process_input_dsd`](Self::process_input_dsd) stopping after the interpolation
    /// cascade (no modulation); `channel_pcm` holds the result.
    pub fn process_input_dsd_interpolated(
        &mut self,
        inputs: &[&[u8]],
        controls: InputTileControls<'_>,
    ) -> Result<usize, EngineError> {
        self.timed_input_dsd(
            inputs,
            controls,
            ChannelWorkerPool::process_input_dsd_interpolated,
        )
    }

    fn timed_input_dsd(
        &mut self,
        inputs: &[&[u8]],
        controls: InputTileControls<'_>,
        dispatch: PoolInputDsd,
    ) -> Result<usize, EngineError> {
        if let Some(budget) = self.tile_budget {
            let frames = self
                .worker_pool
                .dsd_baseband_frames(inputs.first().map_or(0, |input| input.len()))?;
            let start = Instant::now();
            let produced = dispatch(&mut self.worker_pool, inputs, controls)?;
            self.record_tile_metrics(frames, start.elapsed(), budget);
            Ok(produced)
        } else {
            dispatch(&mut self.worker_pool, inputs, controls)
        }
    }

    #[inline]
    fn record_tile_metrics(&self, frames: usize, elapsed: Duration, budget: Duration) {
        let Some(telemetry) = self.late_telemetry.as_ref() else {
            return;
        };

        let us = elapsed.as_micros() as u64;
        let is_full = frames == self.tile_baseband_frames;

        // Only full-size tiles count as deadline misses. Partial tiles are dominated by
        // fixed dispatch/wake-up overhead that does not scale with tile length.
        let is_late = is_full && elapsed > budget;

        // Reading the monotonic clock is deferred to the rare late path only.
        let mono_ns = is_late.then(|| telemetry.mono_ns());
        telemetry.record_tile(is_full, us, is_late, mono_ns);
    }

    /// Returns the pipeline topology for this processor.
    #[inline]
    pub fn topology(&self) -> &PipelineTopology {
        &self.topology
    }

    /// Returns the baseband tile frame capacity.
    #[inline]
    pub fn tile_baseband_frames(&self) -> usize {
        self.tile_baseband_frames
    }

    /// Rate of the decimated input, ahead of the SRC: what a [`crate::CrossfeedSlew`] must design at
    /// ([`ChannelWorkerPool::input_baseband_rate`]).
    #[inline]
    pub fn crossfeed_rate(&self) -> audigma_dsp::rates::PcmRateHz {
        self.worker_pool.input_baseband_rate()
    }

    /// Returns the real-time deadline budget for a full baseband tile, or `None` in offline mode.
    #[inline]
    pub fn tile_budget(&self) -> Option<Duration> {
        self.tile_budget
    }

    /// Returns the maximum observed single-tile DSP execution time in microseconds.
    #[inline]
    pub fn max_dsp_tile_us(&self) -> u64 {
        self.late_telemetry
            .as_ref()
            .map(|t| t.max_tile_us())
            .unwrap_or(0)
    }

    /// Returns the total number of full tiles whose execution exceeded `tile_budget`.
    #[inline]
    pub fn total_late_tiles(&self) -> u64 {
        self.late_telemetry
            .as_ref()
            .map(|t| t.total_late_tiles())
            .unwrap_or(0)
    }

    /// Returns the total number of tiles processed since initialization.
    #[inline]
    pub fn total_tiles_processed(&self) -> u64 {
        self.late_telemetry
            .as_ref()
            .map(|t| t.total_tiles_processed())
            .unwrap_or(0)
    }

    /// Worker/dispatch timing histograms; persists across `reconfigure`.
    pub fn timings(&self) -> Arc<crate::timing::PoolTimings> {
        self.worker_pool.timings()
    }

    /// Returns the shared deadline-miss telemetry, if this processor is real-time.
    #[inline]
    pub fn late_telemetry(&self) -> Option<Arc<LateTileTelemetry>> {
        self.late_telemetry.clone()
    }

    /// Updates the buffer-fill context sampled for the next late tile.
    #[inline]
    pub fn set_buffer_fill_ms(&self, fill_ms: Option<f64>) {
        if let Some(telemetry) = self.late_telemetry.as_ref() {
            telemetry.set_current_fill_ms(fill_ms);
        }
    }
}

impl Deref for TileProcessor {
    type Target = ChannelWorkerPool;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.worker_pool
    }
}

impl DerefMut for TileProcessor {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.worker_pool
    }
}
