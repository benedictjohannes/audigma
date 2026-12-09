//! DSP latency of a configured pipeline, as a plain value (reported by the daemon, `Design.md §4`),
//! and the end-to-end delay a live input reports to its sources (`docs/backends/PipeWire.md §5`).

/// One stage group's delay, in seconds and in output samples.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StageDelay {
    /// Delay in seconds.
    pub seconds: f64,
    /// Delay in samples at the pool's output rate (the PCM target rate, or the DSD bit rate); may be
    /// fractional (decimation and SRC centre their outputs between input samples).
    pub output_samples: f64,
}

/// Where a pool delays the signal, by stage group; every group is measured to the output.
///
/// The groups are in series, so `total` is their sum.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PipelineLatency {
    /// Input decimation (DSD and PCM), S1 external hook, and rational SRC, from [`crate::InputStageDelay`].
    pub input: StageDelay,
    /// The EQ stage's own delay (zero until the EQ has a linear-phase mode).
    pub eq: StageDelay,
    /// The FIR convolution stage: `B + lead` samples at the cascade input rate; zero when off.
    pub convolution: StageDelay,
    /// S2 external channel hooks' delay at the cascade input rate; zero when none.
    pub hooks: StageDelay,
    /// The half-band interpolation cascade ([`crate::ChannelWorkerPool::total_group_delay_output_samples`]).
    pub cascade: StageDelay,
    /// The safety limiter at the cascade output ([`crate::TileProcessorExtras::limiter`]): its
    /// look-ahead delay line, a whole number of cascade-input samples; zero when off.
    pub limiter: StageDelay,
    /// `input + eq + convolution + hooks + cascade + limiter`.
    pub total: StageDelay,
}

/// A delay that swings between two bounds, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NsRange {
    pub min: u64,
    pub max: u64,
}

impl NsRange {
    /// A delay that does not swing.
    pub const fn fixed(ns: u64) -> Self {
        Self { min: ns, max: ns }
    }

    /// The midpoint, the single value a PipeWire client adds for a range (`pw_stream_get_time_n`).
    pub fn mid(self) -> u64 {
        self.min / 2 + self.max / 2 + (self.min % 2 + self.max % 2) / 2
    }
}

impl std::ops::Add for NsRange {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self {
            min: self.min.saturating_add(rhs.min),
            max: self.max.saturating_add(rhs.max),
        }
    }
}

/// The delays a live input knows of ([`crate::AudioInput::latency`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputLatency {
    /// Audio the input holds between its source and the pipeline (the sink's cushion).
    pub buffer: NsRange,
    /// The capture latency the input's sources report: how long ago the audio they deliver was
    /// captured. Zero for players.
    pub upstream: NsRange,
}

/// The delays an output knows of ([`crate::AudioOutput::latency`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputLatency {
    /// Audio queued by audigma ahead of the device (the output queue or the ALSA ring buffer).
    pub buffer: NsRange,
    /// The delay past the queue to the analog output, as the device reports it.
    pub device: NsRange,
}

/// What a running stream delays its input by, end to end, as published to the input's sources
/// and to the output's graph. Built from nominal values (configured or negotiated sizes, not the
/// queues' momentary fill), so it changes only with the run or the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencyReport {
    pub input: InputLatency,
    /// [`PipelineLatency::total`] of the running pipeline.
    pub dsp_ns: u64,
    pub output: OutputLatency,
}

impl LatencyReport {
    /// The playback latency of the input: from a source handing audio to the input to that audio
    /// leaving the device.
    pub fn playback(&self) -> NsRange {
        self.input.buffer + NsRange::fixed(self.dsp_ns) + self.output.buffer + self.output.device
    }

    /// The capture latency of the output: how long before it reaches the output's graph the audio
    /// was captured upstream of the input.
    pub fn capture(&self) -> NsRange {
        self.input.upstream + self.input.buffer + NsRange::fixed(self.dsp_ns) + self.output.buffer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_and_capture_sum_their_own_parts() {
        let report = LatencyReport {
            input: InputLatency {
                buffer: NsRange { min: 10, max: 30 },
                upstream: NsRange::fixed(1_000),
            },
            dsp_ns: 200,
            output: OutputLatency {
                buffer: NsRange { min: 40, max: 50 },
                device: NsRange::fixed(7),
            },
        };
        // The device is downstream only; the source's capture latency upstream only.
        assert_eq!(report.playback(), NsRange { min: 257, max: 287 });
        assert_eq!(
            report.capture(),
            NsRange {
                min: 1_250,
                max: 1_280
            }
        );
        assert_eq!(report.playback().mid(), 272);
        assert_eq!(NsRange { min: 1, max: 2 }.mid(), 1);
        assert_eq!(
            NsRange {
                min: u64::MAX,
                max: u64::MAX
            }
            .mid(),
            u64::MAX
        );
    }
}
