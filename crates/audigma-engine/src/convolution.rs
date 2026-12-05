//! Layer-2 input of the per-channel FIR convolution stage: the pre-built filters a pool runs.
//!
//! The pure building blocks (compile, resample, `Convolver`) live in `audigma_dsp::convolution`. The
//! engine only consumes their results: a [`ConvolutionBank`] holds one [`CompiledConvolution`] per
//! running rate, and a pool (re)build picks the entry for its cascade input rate. Nothing here reads
//! files or settings. The only code that compiles is [`ConvolutionBank::prepare`], which the owner
//! calls off the real-time and loop threads for every reachable rate, so a rate switch only selects
//! an entry and allocates `Convolver` state.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use audigma_dsp::PreampMode;
use audigma_dsp::convolution::{CompiledConvolution, ConvolutionError, resample_ir};
use audigma_dsp::rates::PcmRateHz;

use crate::traits::EngineError;

/// Most rates [`ConvolutionBank::prepare`] compiles at once.
///
/// Compiling one rate transiently holds the peak-search grid, `PEAK_OVERSAMPLING * len` rounded up
/// to a power of two, per channel one after the other: about 130 MB for a 2 s IR at 384 kHz
/// (`CompiledConvolution::compile`). Every default rate at once, on a many-core machine, would hold
/// close to 1 GB for a stage that is built on every startup and configuration apply. The daemon
/// also runs on small hosts (Pi-class boxes) where a 0.5 GB spike is too much, so the concurrency
/// is capped at two rates in flight: the transient stays near 260 MB, and a full multi-rate
/// prepare of a 2 s stereo IR still takes about 1.5 s, off the loop thread.
pub const MAX_PREPARE_THREADS: usize = 2;

/// Pre-built convolutions keyed by running rate (the cascade input rate, `PipelineTopology::intermediate_rate`).
///
/// Every entry has the same channel count. Share it by `Arc` between a pipeline description and the
/// rebuilds it feeds; the filters inside are `Arc`s already, so cloning an entry is cheap.
#[derive(Default, Clone)]
pub struct ConvolutionBank {
    by_rate: BTreeMap<u32, Arc<CompiledConvolution>>,
}

impl ConvolutionBank {
    /// Resamples `channels` (one impulse response per input channel, at `source_rate_hz`, all
    /// sharing one lead) to every rate in `rates` and compiles each, in parallel: one rate per
    /// task, at most `min(available_parallelism, `[`MAX_PREPARE_THREADS`]`)` at a time.
    ///
    /// Duplicate rates are compiled once. An empty `rates` is an empty bank. This is CPU- and
    /// memory-heavy (seconds for a 2 s IR at 384 kHz): call it off the loop thread.
    ///
    /// # Errors
    /// [`EngineError::Convolution`] for the first failing rate in ascending order (an invalid IR,
    /// no channels, an unsupported ratio); no partial bank is returned.
    pub fn prepare<T: AsRef<[f64]> + Sync>(
        source_rate_hz: u32,
        channels: &[T],
        rates: &[u32],
        preamp: PreampMode,
    ) -> Result<Self, EngineError> {
        let rates: Vec<u32> = rates
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let threads = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(MAX_PREPARE_THREADS)
            .min(rates.len())
            .max(1);
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let results: Mutex<Vec<(usize, Result<CompiledConvolution, ConvolutionError>)>> =
            Mutex::new(Vec::with_capacity(rates.len()));
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while !failed.load(Ordering::Relaxed) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&rate_hz) = rates.get(index) else {
                            break;
                        };
                        let compiled =
                            resample_ir(channels, source_rate_hz, rate_hz).and_then(|r| {
                                CompiledConvolution::compile(
                                    rate_hz,
                                    &r.channels,
                                    r.lead_samples,
                                    preamp,
                                )
                            });
                        if compiled.is_err() {
                            failed.store(true, Ordering::Relaxed);
                        }
                        results
                            .lock()
                            .expect("a compile thread panicked")
                            .push((index, compiled));
                    }
                });
            }
        });
        let mut results = results.into_inner().expect("a compile thread panicked");
        results.sort_by_key(|(index, _)| *index);
        let mut bank = Self::new();
        for (index, compiled) in results {
            bank.insert(rates[index], Arc::new(compiled?))?;
        }
        Ok(bank)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn taps(len: usize, seed: f64) -> Vec<f64> {
        (0..len)
            .map(|i| ((i as f64 * seed).sin()) / (1.0 + i as f64 * 0.05))
            .collect()
    }

    #[test]
    fn prepare_equals_sequential_compile() {
        let channels = vec![taps(300, 0.7), taps(120, 1.3)];
        let rates = [96_000, 44_100, 48_000, 88_200, 44_100];
        let bank = ConvolutionBank::prepare(44_100, &channels, &rates, PreampMode::Auto).unwrap();
        assert_eq!(
            bank.rates().collect::<Vec<_>>(),
            [44_100, 48_000, 88_200, 96_000]
        );
        assert_eq!(bank.channels(), Some(2));
        for rate in bank.rates() {
            let resampled = resample_ir(&channels, 44_100, rate).unwrap();
            let expected = CompiledConvolution::compile(
                rate,
                &resampled.channels,
                resampled.lead_samples,
                PreampMode::Auto,
            )
            .unwrap();
            let got = bank.get(rate).unwrap();
            assert_eq!(got.rate_hz, expected.rate_hz);
            assert_eq!(got.lead_samples, expected.lead_samples);
            assert_eq!(got.latency_samples(), expected.latency_samples());
            assert_eq!(got.peak_gain_db, expected.peak_gain_db);
            assert_eq!(got.preamp_db, expected.preamp_db);
            assert_eq!(got.filters.len(), expected.filters.len());
            for (a, b) in got.filters.iter().zip(&expected.filters) {
                assert_eq!(a.block_size(), b.block_size());
                assert_eq!(a.partitions(), b.partitions());
                assert_eq!(a.heap_bytes(), b.heap_bytes());
            }
        }
    }

    #[test]
    fn prepare_reports_errors_and_handles_no_rates() {
        let empty = ConvolutionBank::prepare(44_100, &[taps(8, 1.0)], &[], PreampMode::Auto);
        assert_eq!(empty.unwrap().rates().count(), 0);
        let nan = vec![vec![1.0, f64::NAN]];
        let err = ConvolutionBank::prepare(44_100, &nan, &[44_100, 48_000], PreampMode::Auto);
        assert!(matches!(err, Err(EngineError::Convolution(_))));
        let none: [Vec<f64>; 0] = [];
        let err = ConvolutionBank::prepare(44_100, &none, &[44_100], PreampMode::Auto);
        assert!(matches!(err, Err(EngineError::Convolution(_))));
    }
}
