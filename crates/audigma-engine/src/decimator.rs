//! Multi-channel power-of-two half-band FIR decimation cascade with partial-chunk residue tracking.

use audigma_dsp::fir::HalfBandDecimationCascade;

use crate::traits::{DsdDecodeConfig, EngineError};

/// Multi-channel power-of-two half-band FIR decimation cascade.
///
/// Converts high-rate baseband PCM down to target intermediate baseband PCM (e.g. 176.4k -> 44.1k,
/// 192k -> 48k, 96k -> 48k) using staged 2x half-band FIR filters.
/// Tracks partial input frames across read calls so arbitrary input chunk sizes never fail alignment.
#[derive(Debug, Clone)]
pub struct ChannelDecimatorPool {
    decimators: Vec<HalfBandDecimationCascade>,
    stages: usize,
    divider: usize,
    residue: Vec<Vec<f64>>,
    scratch: Vec<Vec<f64>>,
    max_input_frames: usize,
}

impl ChannelDecimatorPool {
    /// Creates a new multi-channel decimation cascade pool.
    ///
    /// - `stages`: Number of 2x half-band decimation stages ($2^{\text{stages}}$ divider).
    /// - `channels`: Channel count (typically 2 for stereo).
    /// - `max_input_frames`: Maximum input frames processed per channel in a single call.
    pub fn new(stages: usize, channels: usize, max_input_frames: usize) -> Self {
        let divider = 1usize << stages;
        let scratch_capacity = max_input_frames.max(16384);
        let decimators = (0..channels)
            .map(|_| HalfBandDecimationCascade::new(stages, scratch_capacity))
            .collect();
        let residue = (0..channels).map(|_| Vec::with_capacity(divider)).collect();
        let scratch = (0..channels).map(|_| vec![0.0; scratch_capacity]).collect();

        Self {
            decimators,
            stages,
            divider,
            residue,
            scratch,
            max_input_frames: scratch_capacity,
        }
    }

    /// Number of 2x decimation stages.
    #[inline]
    pub const fn stages(&self) -> usize {
        self.stages
    }

    /// Total decimation rate divider ($2^{\text{stages}}$).
    #[inline]
    pub const fn divider(&self) -> usize {
        self.divider
    }

    /// Group delay in input samples ([`HalfBandDecimationCascade::total_group_delay_input_samples`]):
    /// output `j` is centred on input `j * divider() - group_delay_input_samples()`. The residue
    /// only defers output, it does not move it. Every channel runs the same cascade.
    pub fn group_delay_input_samples(&self) -> usize {
        self.decimators.first().map_or(
            0,
            HalfBandDecimationCascade::total_group_delay_input_samples,
        )
    }

    /// Resets all internal delay lines and clears partial-chunk residue.
    pub fn reset(&mut self) {
        for dec in &mut self.decimators {
            dec.reset();
        }
        for res in &mut self.residue {
            res.clear();
        }
    }

    /// Decimates multi-channel input frames into output slices.
    ///
    /// Returns the number of decimated frames produced per channel.
    pub fn process(
        &mut self,
        inputs: &[&[f64]],
        outputs: &mut [&mut [f64]],
    ) -> Result<usize, EngineError> {
        let num_channels = inputs.len().min(outputs.len()).min(self.decimators.len());
        if num_channels == 0 {
            return Ok(0);
        }

        let divider = self.divider;
        let mut min_produced = usize::MAX;

        for c in 0..num_channels {
            let in_slice = inputs[c];
            let out_slice = &mut outputs[c];
            let res_len = self.residue[c].len();
            let total_available = res_len + in_slice.len();
            let aligned_len = (total_available / divider) * divider;
            let frames_to_produce = aligned_len / divider;
            let leftover = total_available - aligned_len;

            if frames_to_produce > out_slice.len() {
                return Err(EngineError::Fir(
                    audigma_dsp::fir::FirError::OutputBufferTooSmall {
                        required: frames_to_produce,
                        provided: out_slice.len(),
                    },
                ));
            }

            if aligned_len == 0 {
                // Not enough samples to produce a decimated frame; accumulate into residue
                self.residue[c].extend_from_slice(in_slice);
                min_produced = 0;
                continue;
            }

            if res_len == 0 && in_slice.len() == aligned_len {
                // Fast path: input is already aligned and there is no prior residue
                let produced = self.decimators[c]
                    .process_tile(in_slice, &mut out_slice[..frames_to_produce])?;
                min_produced = min_produced.min(produced);
            } else {
                // Unaligned or buffered path: combine residue and input into scratch
                if aligned_len > self.max_input_frames {
                    return Err(EngineError::Fir(
                        audigma_dsp::fir::FirError::TileSizeExceeded {
                            provided: aligned_len,
                            max: self.max_input_frames,
                        },
                    ));
                }

                // Copy residue first
                if res_len > 0 {
                    self.scratch[c][..res_len].copy_from_slice(&self.residue[c]);
                }
                // Copy needed input samples
                let needed_from_in = aligned_len - res_len;
                self.scratch[c][res_len..aligned_len].copy_from_slice(&in_slice[..needed_from_in]);

                // Update residue with remaining input samples
                self.residue[c].clear();
                if leftover > 0 {
                    self.residue[c].extend_from_slice(&in_slice[needed_from_in..]);
                }

                // Process through the FIR cascade
                let produced = self.decimators[c].process_tile(
                    &self.scratch[c][..aligned_len],
                    &mut out_slice[..frames_to_produce],
                )?;
                min_produced = min_produced.min(produced);
            }
        }

        Ok(if min_produced == usize::MAX {
            0
        } else {
            min_produced
        })
    }

    /// Flushes any unaligned trailing residue by zero-padding to a full decimation block (EOF).
    pub fn flush(&mut self, outputs: &mut [&mut [f64]]) -> Result<usize, EngineError> {
        let num_channels = outputs.len().min(self.decimators.len());
        if num_channels == 0 || self.residue.iter().all(|r| r.is_empty()) {
            return Ok(0);
        }

        let divider = self.divider;
        let mut min_produced = usize::MAX;

        for (c, output) in outputs.iter_mut().enumerate().take(num_channels) {
            let res_len = self.residue[c].len();
            if res_len == 0 {
                min_produced = 0;
                continue;
            }

            let pad = divider - res_len;
            let total_len = divider; // 1 baseband frame
            if output.is_empty() {
                return Err(EngineError::Fir(
                    audigma_dsp::fir::FirError::OutputBufferTooSmall {
                        required: 1,
                        provided: 0,
                    },
                ));
            }

            self.scratch[c][..res_len].copy_from_slice(&self.residue[c]);
            self.scratch[c][res_len..total_len].fill(0.0);
            self.residue[c].clear();

            let produced =
                self.decimators[c].process_tile(&self.scratch[c][..total_len], &mut output[..1])?;
            min_produced = min_produced.min(produced);
            let _ = pad;
        }

        Ok(if min_produced == usize::MAX {
            0
        } else {
            min_produced
        })
    }
}

/// The input decimation of one channel, run on the thread that calls `process_input_*`.
///
/// Input decimation runs on the caller, not in the per-channel workers, so that a stage mixing
/// channels (crossfeed) can run after it and before the hand-off to the workers (`Design.md §3.4`);
/// the workers receive PCM already at the post-decimation rate. It carries everything that is
/// per-channel and stateful about it: the DSD decoder's FIR history, the unaligned DSD byte
/// residue, and the PCM decimator's history and residue. The two decimation cascades stay
/// distinct: the DSD decoder protects the rate it advertises, then PCM downsampling protects the
/// target. All buffers are sized at construction; processing never allocates.
///
/// The PCM path and the DSD path share the PCM decimator and keep separate histories otherwise, so
/// a caller may feed PCM zeros while the DSD decoder keeps its history (a planned drain).
#[derive(Debug, Clone)]
pub struct ChannelInputDecimator {
    pcm: Option<ChannelDecimatorPool>,
    dsd: Option<HalfBandDecimationCascade>,
    /// Smallest byte count that is a whole number of decimation groups.
    dsd_alignment: usize,
    dsd_residue: Vec<u8>,
    /// Residue plus input, only used when the input is not already aligned.
    dsd_scratch: Vec<u8>,
    /// DSD decoder output ahead of the PCM decimator; empty unless both run.
    dsd_pcm: Vec<f64>,
}

impl ChannelInputDecimator {
    /// - `pcm_decimation_stages`: 2x stages of PCM decimation above the target tier (0 for none).
    /// - `dsd`: raw-DSD decode, or `None` for a PCM-only input.
    /// - `pcm_frames`: most PCM frames one call takes (after DSD decoding, when decoding).
    /// - `dsd_bytes`: most raw DSD bytes one call takes (ignored without `dsd`).
    pub fn new(
        pcm_decimation_stages: usize,
        dsd: Option<DsdDecodeConfig>,
        pcm_frames: usize,
        dsd_bytes: usize,
    ) -> Result<Self, EngineError> {
        let overflow = || EngineError::InvalidTopology {
            message: "DSD residue capacity overflow".into(),
        };
        let pcm = (pcm_decimation_stages > 0)
            .then(|| ChannelDecimatorPool::new(pcm_decimation_stages, 1, pcm_frames));
        let dsd_divider = match dsd {
            Some(dsd) => 1usize
                .checked_shl(u32::try_from(dsd.decimation_stages).map_err(|_| overflow())?)
                .ok_or_else(overflow)?,
            None => 1,
        };
        let dsd_alignment = dsd_divider.div_ceil(8);
        let dsd_cascade = dsd.map(|dsd| {
            HalfBandDecimationCascade::new(dsd.decimation_stages, dsd_bytes * 8)
                .with_gain_db(dsd.gain_db)
        });
        let (scratch_bytes, residue_bytes) = if dsd.is_some() {
            (
                dsd_bytes
                    .checked_add(dsd_alignment - 1)
                    .ok_or_else(overflow)?,
                dsd_alignment,
            )
        } else {
            (0, 0)
        };
        let dsd_pcm_frames = if dsd.is_some() && pcm.is_some() {
            pcm_frames
        } else {
            0
        };
        Ok(Self {
            pcm,
            dsd: dsd_cascade,
            dsd_alignment,
            dsd_residue: Vec::with_capacity(residue_bytes),
            dsd_scratch: vec![0; scratch_bytes],
            dsd_pcm: vec![0.0; dsd_pcm_frames],
        })
    }

    /// Clears every filter history and residue.
    pub fn reset(&mut self) {
        if let Some(pcm) = self.pcm.as_mut() {
            pcm.reset();
        }
        if let Some(dsd) = self.dsd.as_mut() {
            dsd.reset();
        }
        self.dsd_residue.clear();
    }

    /// Group delay of the decimation, in baseband (post-decimation) samples: `(pcm, dsd)`, where
    /// `dsd` is `None` without a DSD decoder. Each FIR centres its output `j` on input
    /// `j * divider - group_delay`, so the delays add up in baseband samples.
    pub fn group_delay_baseband(&self) -> (f64, Option<f64>) {
        let pcm_divider = self.pcm.as_ref().map_or(1, ChannelDecimatorPool::divider) as f64;
        let pcm = self
            .pcm
            .as_ref()
            .map_or(0, ChannelDecimatorPool::group_delay_input_samples) as f64
            / pcm_divider;
        let dsd = self.dsd.as_ref().map(|decoder| {
            decoder.total_group_delay_input_samples() as f64
                / (decoder.rate_divider() as f64 * pcm_divider)
                + pcm
        });
        (pcm, dsd)
    }

    /// Decimates PCM into `output`; returns the frames produced.
    pub fn process_pcm(&mut self, input: &[f64], output: &mut [f64]) -> Result<usize, EngineError> {
        match self.pcm.as_mut() {
            Some(pcm) => pcm.process(&[input], &mut [output]),
            None => {
                output[..input.len()].copy_from_slice(input);
                Ok(input.len())
            }
        }
    }

    /// Unpacks and decimates MSB-first raw DSD into `output`; returns the frames produced. An
    /// incomplete decimation group is kept for the next call.
    pub fn process_dsd(&mut self, input: &[u8], output: &mut [f64]) -> Result<usize, EngineError> {
        let decoder = self
            .dsd
            .as_mut()
            .ok_or_else(|| EngineError::InvalidTopology {
                message: "channel has no raw DSD input configuration".into(),
            })?;
        let residue = self.dsd_residue.len();
        let available = residue + input.len();
        let aligned = available / self.dsd_alignment * self.dsd_alignment;
        // Aligned input with no residue (the steady state) is decoded in place of a copy.
        let bytes: &[u8] = if residue == 0 && aligned == input.len() {
            input
        } else {
            self.dsd_scratch[..residue].copy_from_slice(&self.dsd_residue);
            self.dsd_scratch[residue..available].copy_from_slice(input);
            self.dsd_residue.clear();
            self.dsd_residue
                .extend_from_slice(&self.dsd_scratch[aligned..available]);
            &self.dsd_scratch[..aligned]
        };
        Ok(match self.pcm.as_mut() {
            Some(pcm) => {
                let decoded = decoder.process_dsd_bytes(bytes, &mut self.dsd_pcm)?;
                pcm.process(&[&self.dsd_pcm[..decoded]], &mut [output])?
            }
            None => decoder.process_dsd_bytes(bytes, output)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_channel_decimator_exact_aligned() {
        // 4x decimation (stages = 2)
        let mut pool = ChannelDecimatorPool::new(2, 2, 4096);
        assert_eq!(pool.stages(), 2);
        assert_eq!(pool.divider(), 4);

        let input_l = vec![1.0; 256];
        let input_r = vec![0.5; 256];
        let mut out_l = vec![0.0; 64];
        let mut out_r = vec![0.0; 64];

        let mut out_slices = [&mut out_l[..], &mut out_r[..]];
        let produced = pool
            .process(&[&input_l, &input_r], &mut out_slices)
            .unwrap();

        assert_eq!(produced, 64);
    }

    #[test]
    fn test_channel_decimator_unaligned_residue_accumulation() {
        // 4x decimation (divider = 4)
        let mut pool = ChannelDecimatorPool::new(2, 1, 4096);

        let mut out = vec![0.0; 100];

        // Feed 3 samples -> 0 produced, 3 in residue
        let n1 = pool
            .process(&[&[1.0, 1.0, 1.0]], &mut [&mut out[..]])
            .unwrap();
        assert_eq!(n1, 0);

        // Feed 5 samples -> 3 + 5 = 8 samples -> 2 produced, 0 in residue
        let n2 = pool
            .process(&[&[1.0, 1.0, 1.0, 1.0, 1.0]], &mut [&mut out[..]])
            .unwrap();
        assert_eq!(n2, 2);

        // Feed 6 samples -> 0 + 6 = 6 samples -> 1 produced, 2 in residue
        let n3 = pool.process(&[&[1.0; 6]], &mut [&mut out[..]]).unwrap();
        assert_eq!(n3, 1);

        // Flush residue (2 samples padded with 2 zeros to 4) -> 1 produced
        let n_flush = pool.flush(&mut [&mut out[..]]).unwrap();
        assert_eq!(n_flush, 1);
    }
}
