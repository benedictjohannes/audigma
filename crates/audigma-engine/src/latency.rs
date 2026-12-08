//! DSP latency of a configured pipeline, as a plain value (reported by the daemon, `Design.md §4`).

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
    /// `input + eq + convolution + hooks + cascade`.
    pub total: StageDelay,
}
