//! Layer-2 input of the per-channel FIR convolution stage: the pre-built filters a pool runs.
//!
//! The pure building blocks (compile, resample, `Convolver`) live in `audigma_dsp::convolution`. The
//! engine only consumes their results: a [`ConvolutionBank`] holds one [`CompiledConvolution`] per
//! running rate, and a pool (re)build picks the entry for its cascade input rate. Nothing here reads
//! files or settings, and nothing here compiles: the owner compiles every reachable rate off the
//! real-time and loop threads, so a rate switch only selects an entry and allocates `Convolver` state.

use std::collections::BTreeMap;
use std::sync::Arc;

use audigma_dsp::convolution::CompiledConvolution;
use audigma_dsp::rates::PcmRateHz;

use crate::traits::EngineError;

/// Pre-built convolutions keyed by running rate (the cascade input rate, `PipelineTopology::intermediate_rate`).
///
/// Every entry has the same channel count. Share it by `Arc` between a pipeline description and the
/// rebuilds it feeds; the filters inside are `Arc`s already, so cloning an entry is cheap.
#[derive(Default, Clone)]
pub struct ConvolutionBank {
    by_rate: BTreeMap<u32, Arc<CompiledConvolution>>,
}

impl ConvolutionBank {
    /// An empty bank. A pool given an empty bank fails with [`EngineError::ConvolutionRateMissing`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the convolution for `rate_hz`, replacing an earlier entry for that rate.
    ///
    /// # Errors
    /// [`EngineError::ConvolutionRateMismatch`] if `compiled.rate_hz != rate_hz`;
    /// [`EngineError::ConvolutionChannelMismatch`] if its channel count differs from the entries
    /// already held.
    pub fn insert(
        &mut self,
        rate_hz: u32,
        compiled: Arc<CompiledConvolution>,
    ) -> Result<(), EngineError> {
        if compiled.rate_hz != rate_hz {
            return Err(EngineError::ConvolutionRateMismatch {
                requested_hz: rate_hz,
                compiled_hz: compiled.rate_hz,
            });
        }
        if let Some(expected) = self.channels()
            && compiled.filters.len() != expected
        {
            return Err(EngineError::ConvolutionChannelMismatch {
                expected,
                found: compiled.filters.len(),
            });
        }
        self.by_rate.insert(rate_hz, compiled);
        Ok(())
    }

    /// The entry for `rate_hz`, if any.
    pub fn get(&self, rate_hz: u32) -> Option<&Arc<CompiledConvolution>> {
        self.by_rate.get(&rate_hz)
    }

    /// The rates with an entry, ascending.
    pub fn rates(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_rate.keys().copied()
    }

    /// Channel count shared by all entries; `None` while empty.
    pub fn channels(&self) -> Option<usize> {
        self.by_rate
            .values()
            .next()
            .map(|compiled| compiled.filters.len())
    }

    /// The entry a pool running at `rate` with `channels` channels uses.
    ///
    /// # Errors
    /// [`EngineError::ConvolutionRateMissing`] (never a silent bypass) if there is no entry for `rate`;
    /// [`EngineError::ConvolutionChannelMismatch`] if its channel count is not `channels`.
    pub fn select(
        &self,
        rate: PcmRateHz,
        channels: usize,
    ) -> Result<&Arc<CompiledConvolution>, EngineError> {
        let compiled =
            self.by_rate
                .get(&rate.get())
                .ok_or_else(|| EngineError::ConvolutionRateMissing {
                    rate_hz: rate.get(),
                    available: self.rates().collect(),
                })?;
        if compiled.filters.len() != channels {
            return Err(EngineError::ConvolutionChannelMismatch {
                expected: channels,
                found: compiled.filters.len(),
            });
        }
        Ok(compiled)
    }
}
