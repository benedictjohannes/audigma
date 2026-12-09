//! Prepared offline audio converter pipeline (`Design.md §3.1`, `§3.4`, `§4.4`, `§5.2–§5.3`).
//!
//! Orchestrates:
//! - Channel validation & stereo conditioning
//! - Gain staging & two-pass true-peak analysis (`peak_analysis = "two-pass"`)
//! - Linear/minimum-phase half-band FIR cascade & polyphase rational SRC
//! - Modulator input peak meter & overload guard
//! - 5th-order CRFB Delta-Sigma Modulator or TPDF dithered PCM quantizer
//! - Tail management (`trim-to-duration` vs `preserve-tail`)
//! - Container and transport packing (DSF, WAV, FLAC, Native DSD, DoP, Raw)

use crate::convolution::ConvolutionBank;
use crate::crossfeed_slew::{CrossfeedControls, CrossfeedSlew};
use crate::hooks::{HookFactory, OfflineHookControls};
use crate::loudness_slew::{LoudnessControls, LoudnessSettings, LoudnessSlew, LoudnessTarget};
use crate::offline_feed::{InputFeeder, latency_output_samples};
use crate::peak::measure_true_peak_pass1;
use crate::pipeline_topology::PipelineTopology;
use crate::processor::TileProcessor;
use crate::tail::TailManager;
use crate::traits::{AudioInput, AudioOutput, DsdDecodeConfig, EngineError};
use crate::worker::TileProcessorExtras;
use crate::worker::{InputDspConfig, InputResampling};
use audigma_dsp::DSD_IDLE_BYTE;
use audigma_dsp::PcmQuantizer;
use audigma_dsp::config::{
    DspConfiguration, FilterPhase, SampleFormat, TargetFormat, TargetRateSpec,
};
use audigma_dsp::crossfeed::CrossfeedParams;
use audigma_dsp::ftz::ScopedFtzDaz;
use audigma_dsp::rates::PcmRateHz;
use audigma_dsp::{CompiledEq, LimiterStats, PreampMode};
use audigma_format::dop::DopPacker;
use audigma_format::dsd_u32::{STEREO_DSD_U32_FRAME_BYTES, pack_stereo_dsd_u32_be};
use audigma_format::dsf::{DsfBitOrder, DsfPadMode};
use audigma_format::dsf_writer::DsfFileWriter;
use audigma_format::flac_writer::FlacEncoder;
use audigma_format::wav_writer::PcmWavWriter;
use audigma_settings::{
    EqExplain, OutputContainer, OutputTransport, PeakAnalysisMode, ResolvedPipelinePlan, Settings,
    TailPolicy,
};
use std::sync::Arc;
use std::time::Instant;

/// Baseband frames per tile of the offline processor.
const OFFLINE_TILE_BASEBAND_FRAMES: usize = 512;

/// Channel positions of offline conversion, which is stereo (`Design.md §3.4`): the EQ resolves
/// its `channels` tokens against these.
pub const OFFLINE_CHANNEL_POSITIONS: [&str; 2] = ["FL", "FR"];

/// Result report from executing an offline conversion pipeline.
#[derive(Debug, Clone, PartialEq)]
pub struct OfflineReport {
    /// Source PCM sample rate.
    pub input_rate: PcmRateHz,
    /// Destination format (`Pcm` or `Dsd`).
    pub target_format: TargetFormat,
    /// Total input baseband frames processed.
    pub total_input_frames: u64,
    /// Total output frames or DSD samples per channel written.
    pub total_output_frames: u64,
    /// Total output bytes written to sink.
    pub total_bytes_written: u64,
    /// Measured true peak in dBFS during Pass 1 (if `two-pass` was active).
    pub measured_peak_dbfs: Option<f64>,
    /// Verified true peak in dBFS on a nonlinear `two-pass` pipeline: equals the peak at
    /// `applied_gain_db` when `peak_converged` is `true`, and otherwise holds the last verify
    /// pass's measured peak (while `applied_gain_db` carries the next stepped-down gain); `None`
    /// for `single-pass` and LTI-only `two-pass`.
    pub verified_peak_dbfs: Option<f64>,
    /// Number of peak measurement passes run (`0` for `single-pass`, `1` for LTI `two-pass`,
    /// `1..=4` for nonlinear `two-pass`).
    pub peak_passes: usize,
    /// Whether two-pass peak analysis converged within tolerance (`true` for `single-pass` and
    /// LTI `two-pass`).
    pub peak_converged: bool,
    /// Final applied pre-modulator gain in dB.
    pub applied_gain_db: f64,
    /// Cumulative count of modulator overload events.
    pub overload_count: u64,
    /// The safety limiter's figures per channel (left, right), `None` when it was off
    /// ([`OfflinePipeline::with_limiter`], [`crate::ChannelWorkerPool::channel_limiter_stats`]).
    pub limiter: Option<[LimiterStats; 2]>,
    /// PCM samples written above full scale per channel (left, right): clipped for integer formats,
    /// verbatim for float ones ([`PcmQuantizer::over_counts`]). Zero for DSD targets.
    pub pcm_over_counts: [u64; 2],
    /// Total conversion wall-clock time in milliseconds.
    pub elapsed_ms: u64,
}

/// Sink container wrapper encapsulating container writers (DSF, WAV, FLAC, Raw).
enum ContainerWriter<'a> {
    Dsf(DsfFileWriter<Box<dyn AudioOutput + 'a>>),
    Wav(PcmWavWriter<Box<dyn AudioOutput + 'a>>),
    Flac(FlacEncoder<Box<dyn AudioOutput + 'a>>),
    RawDsdNative {
        output: Box<dyn AudioOutput + 'a>,
        staging_u32: Vec<u8>,
        residue_left: Vec<u8>,
        residue_right: Vec<u8>,
        frames_written: u64,
        bytes_written: u64,
    },
    RawDsdDop {
        output: Box<dyn AudioOutput + 'a>,
        packer: DopPacker,
        staging_dop: Vec<u8>,
        residue_left: Vec<u8>,
        residue_right: Vec<u8>,
        frames_written: u64,
        bytes_written: u64,
    },
    RawPcm {
        output: Box<dyn AudioOutput + 'a>,
        quantizer: PcmQuantizer,
        staging_pcm: Vec<u8>,
        frames_written: u64,
        bytes_written: u64,
    },
}

impl<'a> ContainerWriter<'a> {
    fn new(
        settings: &Settings,
        dsp_config: &DspConfiguration,
        target_spec: &TargetRateSpec,
        container: Option<OutputContainer>,
        output: Box<dyn AudioOutput + 'a>,
        metadata: Option<audigma_format::AudioMetadata>,
    ) -> Result<Self, EngineError> {
        let dither = dsp_config.dither;
        let dither_seed = dsp_config.dither_tpdf_seed;
        let container = container.unwrap_or(match target_spec {
            TargetRateSpec::Dsd { .. } => OutputContainer::Dsf,
            TargetRateSpec::Pcm { .. } => OutputContainer::Wav,
        });

        match container {
            OutputContainer::Dsf => {
                if !output.can_seek() {
                    return Err(EngineError::SeekableOutputRequired { container: "dsf" });
                }
                let bit_rate = match target_spec {
                    TargetRateSpec::Dsd { bit_rate } => *bit_rate,
                    TargetRateSpec::Pcm { .. } => {
                        return Err(EngineError::InvalidTopology {
                            message: "cannot write DSF container for PCM target format".into(),
                        });
                    }
                };
                let pad_mode = settings
                    .offline
                    .as_ref()
                    .map(|o| o.dsf_pad_mode)
                    .unwrap_or(DsfPadMode::SpecZero);
                let mut writer =
                    DsfFileWriter::new(output, bit_rate, DsfBitOrder::LsbFirst, pad_mode)?;
                if let Some(m) = metadata {
                    writer = writer.with_metadata(m);
                }
                Ok(Self::Dsf(writer))
            }
            OutputContainer::Wav => {
                if !output.can_seek() {
                    return Err(EngineError::SeekableOutputRequired { container: "wav" });
                }
                let (pcm_rate, sample_format) = match target_spec {
                    TargetRateSpec::Pcm {
                        rate,
                        sample_format,
                    } => (*rate, *sample_format),
                    TargetRateSpec::Dsd { .. } => {
                        return Err(EngineError::InvalidTopology {
                            message: "cannot write WAV container for DSD target format".into(),
                        });
                    }
                };
                let writer =
                    PcmWavWriter::new_with_metadata(output, pcm_rate, sample_format, metadata)?
                        .with_dither(dither, dither_seed);
                Ok(Self::Wav(writer))
            }
            OutputContainer::Flac => {
                let (pcm_rate, sample_format) = match target_spec {
                    TargetRateSpec::Pcm {
                        rate,
                        sample_format,
                        ..
                    } => (*rate, *sample_format),
                    TargetRateSpec::Dsd { .. } => {
                        return Err(EngineError::InvalidTopology {
                            message: "cannot write FLAC container for DSD target format".into(),
                        });
                    }
                };
                let bits_per_sample = match sample_format {
                    SampleFormat::S16Le => 16,
                    SampleFormat::S24Le | SampleFormat::S24_3Le => 24,
                    SampleFormat::S32Le => 32,
                    other => {
                        return Err(EngineError::InvalidTopology {
                            message: format!(
                                "FLAC cannot carry sample format {other:?}; use s16le, s24le, s24_3le or s32le"
                            ),
                        });
                    }
                };
                let mut writer = FlacEncoder::new(output, pcm_rate, bits_per_sample)?
                    .with_dither(dither, dither_seed);
                if let Some(m) = metadata {
                    writer = writer.with_metadata(m);
                }
                Ok(Self::Flac(writer))
            }
            OutputContainer::Raw => {
                let transport = settings
                    .output
                    .as_ref()
                    .and_then(|o| o.transport)
                    .unwrap_or(OutputTransport::Pcm);
                match transport {
                    OutputTransport::Native => Ok(Self::RawDsdNative {
                        output,
                        staging_u32: Vec::new(),
                        residue_left: Vec::new(),
                        residue_right: Vec::new(),
                        frames_written: 0,
                        bytes_written: 0,
                    }),
                    OutputTransport::Dop => {
                        // A device sink (`play`) reports the word it was opened with; a file or
                        // pipe has none, so the configured word (`auto` = `s32le`) applies.
                        let dop_fmt = output.dop_format().unwrap_or_else(|| {
                            settings
                                .output
                                .as_ref()
                                .map(|o| o.dop_sample_format().without_device())
                                .unwrap_or_default()
                        });
                        Ok(Self::RawDsdDop {
                            output,
                            packer: DopPacker::new(dop_fmt),
                            staging_dop: Vec::new(),
                            residue_left: Vec::new(),
                            residue_right: Vec::new(),
                            frames_written: 0,
                            bytes_written: 0,
                        })
                    }
                    OutputTransport::Pcm => {
                        let sample_format = match target_spec {
                            TargetRateSpec::Pcm { sample_format, .. } => *sample_format,
                            TargetRateSpec::Dsd { .. } => {
                                return Err(EngineError::InvalidTopology {
                                    message: "raw PCM transport requires a PCM target".into(),
                                });
                            }
                        };
                        let quantizer = PcmQuantizer::new(sample_format, dither, dither_seed, 2)
                            .ok_or_else(|| EngineError::InvalidTopology {
                                message: "raw PCM transport requires a PCM sample format".into(),
                            })?;
                        Ok(Self::RawPcm {
                            output,
                            quantizer,
                            staging_pcm: Vec::new(),
                            frames_written: 0,
                            bytes_written: 0,
                        })
                    }
                }
            }
        }
    }

    fn write_stereo_pcm(&mut self, left: &[f64], right: &[f64]) -> Result<(), EngineError> {
        match self {
            Self::Wav(w) => {
                w.write_stereo_samples(left, right)?;
            }
            Self::Flac(w) => {
                w.write_stereo_samples(left, right)?;
            }
            Self::RawPcm {
                output,
                quantizer,
                staging_pcm,
                frames_written,
                bytes_written,
                ..
            } => {
                staging_pcm.clear();
                quantizer.write_interleaved(&[left, right], staging_pcm);
                output.write_all(staging_pcm)?;
                *frames_written += left.len() as u64;
                *bytes_written += staging_pcm.len() as u64;
            }
            _ => {
                return Err(EngineError::InvalidTopology {
                    message: "attempted to write PCM samples to DSD container".into(),
                });
            }
        }
        Ok(())
    }

    fn write_stereo_dsd(
        &mut self,
        left_bytes: &[u8],
        right_bytes: &[u8],
    ) -> Result<(), EngineError> {
        match self {
            Self::Dsf(w) => {
                w.write_stereo_dsd_bytes(left_bytes, right_bytes)?;
            }
            Self::RawDsdNative {
                output,
                staging_u32,
                residue_left,
                residue_right,
                frames_written,
                bytes_written,
            } => {
                let (combined_l, combined_r) = if !residue_left.is_empty() {
                    let mut l = std::mem::take(residue_left);
                    let mut r = std::mem::take(residue_right);
                    l.extend_from_slice(left_bytes);
                    r.extend_from_slice(right_bytes);
                    (l, r)
                } else {
                    (left_bytes.to_vec(), right_bytes.to_vec())
                };

                let whole_u32_words = combined_l.len() / 4;
                let whole_bytes = whole_u32_words * 4;

                if whole_u32_words > 0 {
                    let required_bytes = whole_u32_words * STEREO_DSD_U32_FRAME_BYTES;
                    staging_u32.resize(required_bytes, 0);

                    let bytes_packed = pack_stereo_dsd_u32_be(
                        &combined_l[..whole_bytes],
                        &combined_r[..whole_bytes],
                        false,
                        staging_u32,
                    )?;
                    output.write_all(&staging_u32[..bytes_packed])?;
                    *frames_written += (whole_bytes * 8) as u64;
                    *bytes_written += bytes_packed as u64;
                }

                if whole_bytes < combined_l.len() {
                    residue_left.extend_from_slice(&combined_l[whole_bytes..]);
                    residue_right.extend_from_slice(&combined_r[whole_bytes..]);
                }
            }
            Self::RawDsdDop {
                output,
                packer,
                staging_dop,
                residue_left,
                residue_right,
                frames_written,
                bytes_written,
            } => {
                let (combined_l, combined_r) = if !residue_left.is_empty() {
                    let mut l = std::mem::take(residue_left);
                    let mut r = std::mem::take(residue_right);
                    l.extend_from_slice(left_bytes);
                    r.extend_from_slice(right_bytes);
                    (l, r)
                } else {
                    (left_bytes.to_vec(), right_bytes.to_vec())
                };

                let whole_dop_frames = combined_l.len() / 2;
                let whole_bytes = whole_dop_frames * 2;

                if whole_dop_frames > 0 {
                    let frame_bytes = packer.format().bytes_per_stereo_frame();
                    let required_bytes = whole_dop_frames * frame_bytes;
                    staging_dop.resize(required_bytes, 0);

                    let dop_bytes_packed = packer.pack_stereo_frames(
                        &combined_l[..whole_bytes],
                        &combined_r[..whole_bytes],
                        staging_dop,
                    )?;
                    output.write_all(&staging_dop[..dop_bytes_packed])?;
                    *frames_written += (whole_bytes * 8) as u64;
                    *bytes_written += dop_bytes_packed as u64;
                }

                if whole_bytes < combined_l.len() {
                    residue_left.extend_from_slice(&combined_l[whole_bytes..]);
                    residue_right.extend_from_slice(&combined_r[whole_bytes..]);
                }
            }
            _ => {
                return Err(EngineError::InvalidTopology {
                    message: "attempted to write DSD bytes to PCM container".into(),
                });
            }
        }
        Ok(())
    }

    /// Samples above full scale written so far, per channel (zero for DSD containers).
    fn pcm_over_counts(&self) -> [u64; 2] {
        let counts = match self {
            Self::Wav(w) => w.over_counts(),
            Self::Flac(w) => w.over_counts(),
            Self::RawPcm { quantizer, .. } => quantizer.over_counts(),
            _ => return [0; 2],
        };
        [counts[0], counts[1]]
    }

    fn finalize(self) -> Result<(u64, u64), EngineError> {
        match self {
            Self::Dsf(w) => {
                let (samples, total_bytes) = w.finalize()?;
                Ok((samples, total_bytes))
            }
            Self::Wav(w) => {
                let frames = w.finalize()?;
                Ok((frames, frames * 8))
            }
            Self::Flac(w) => {
                let frames = w.finalize()?;
                Ok((frames, frames * 8))
            }
            Self::RawDsdNative {
                mut output,
                mut staging_u32,
                mut residue_left,
                mut residue_right,
                mut frames_written,
                mut bytes_written,
            } => {
                if !residue_left.is_empty() {
                    let pad = 4 - residue_left.len();
                    residue_left.resize(4, DSD_IDLE_BYTE);
                    residue_right.resize(4, DSD_IDLE_BYTE);

                    let bytes_packed = pack_stereo_dsd_u32_be(
                        &residue_left,
                        &residue_right,
                        false,
                        &mut staging_u32,
                    )?;
                    output.write_all(&staging_u32[..bytes_packed])?;
                    frames_written += ((4 - pad) * 8) as u64;
                    bytes_written += bytes_packed as u64;
                }
                output.flush()?;
                Ok((frames_written, bytes_written))
            }
            Self::RawDsdDop {
                mut output,
                mut packer,
                mut staging_dop,
                mut residue_left,
                mut residue_right,
                mut frames_written,
                mut bytes_written,
            } => {
                if !residue_left.is_empty() {
                    let pad = 2 - residue_left.len();
                    residue_left.resize(2, DSD_IDLE_BYTE);
                    residue_right.resize(2, DSD_IDLE_BYTE);

                    let frame_bytes = packer.format().bytes_per_stereo_frame();
                    staging_dop.resize(frame_bytes, 0);
                    let dop_bytes_packed = packer.pack_stereo_frames(
                        &residue_left,
                        &residue_right,
                        &mut staging_dop,
                    )?;
                    output.write_all(&staging_dop[..dop_bytes_packed])?;
                    frames_written += ((2 - pad) * 8) as u64;
                    bytes_written += dop_bytes_packed as u64;
                }
                output.flush()?;
                Ok((frames_written, bytes_written))
            }
            Self::RawPcm {
                mut output,
                frames_written,
                bytes_written,
                ..
            } => {
                output.flush()?;
                Ok((frames_written, bytes_written))
            }
        }
    }
}

/// Offline audio conversion pipeline runner.
pub struct OfflinePipeline {
    plan: ResolvedPipelinePlan,
    settings: Settings,
    topology: PipelineTopology,
    processor: TileProcessor,
    /// Raw DSD input decoded by the workers (`None`: the input delivers decoded PCM).
    raw_dsd: bool,
    mult: usize,
    /// Output container; `None` writes DSF for DSD targets and WAV for PCM targets.
    container: Option<OutputContainer>,
    /// The EQ of the configured slots, compiled once for the running rate.
    eq: Option<CompiledEq>,
    /// Loudness compensation of the conversion (static: the user volume does not move offline).
    loudness: Option<LoudnessSettings>,
    /// Crossfeed of the conversion (static; validated, at a rate the stage supports).
    crossfeed: Option<CrossfeedParams>,
    /// The input stage the processor was built with, kept to rebuild it ([`Self::with_convolution`],
    /// [`Self::with_hooks`]).
    input_config: InputDspConfig,
    /// The EQ phase the processor was built with, given again when it is re-targeted.
    eq_phase: FilterPhase,
    /// Optional FIR convolution bank, preserved across `with_hooks`.
    convolution: Option<ConvolutionBank>,
    /// Optional external DSP hook factory, preserved across `with_convolution`.
    hooks: Option<Arc<dyn HookFactory>>,
    /// Owned hook controls lent to every dispatch.
    hook_controls: OfflineHookControls,
    /// Whether the processor runs the safety limiter ([`Self::with_limiter`]).
    limiter: bool,
}

impl OfflinePipeline {
    /// Refuses an EQ selection offline cannot run, without an input rate and before any file is
    /// opened: an unknown preset in either slot, or a selected preset with a `channels` token other
    /// than `FL`/`FR` ([`OFFLINE_CHANNEL_POSITIONS`]). Use it after overriding a slot with
    /// [`Settings::set_eq_slot`]; [`prepare`](Self::prepare) refuses the same through the compile.
    pub fn check_eq(settings: &Settings) -> Result<(), EngineError> {
        Ok(settings.check_eq(&OFFLINE_CHANNEL_POSITIONS)?)
    }

    /// Prepares a new offline pipeline for the given input sample rate and settings.
    pub fn prepare(settings: Settings, input_rate: PcmRateHz) -> Result<Self, EngineError> {
        Self::prepare_with_workers(settings, input_rate, None)
    }

    /// Like [`prepare`](Self::prepare), with explicit placement for the DSP workers
    /// (`[runtime]`; offline callers must not request real-time priority).
    pub fn prepare_with_workers(
        settings: Settings,
        input_rate: PcmRateHz,
        worker_setup: Option<crate::worker::WorkerSetup>,
    ) -> Result<Self, EngineError> {
        Self::prepare_with_dsd_input(settings, input_rate, None, worker_setup)
    }

    /// Prepares the pipeline for a concrete `input`: its (decoded) PCM rate, and, when it
    /// offers raw DSD (`dsd_decode_config`), DSD decoding in the workers as in the live loop.
    pub fn prepare_for_input(
        settings: Settings,
        input: &dyn AudioInput,
        worker_setup: Option<crate::worker::WorkerSetup>,
    ) -> Result<Self, EngineError> {
        Self::prepare_with_dsd_input(
            settings,
            input.info().sample_rate,
            input.dsd_decode_config(),
            worker_setup,
        )
    }

    fn prepare_with_dsd_input(
        settings: Settings,
        input_rate: PcmRateHz,
        dsd_input: Option<DsdDecodeConfig>,
        worker_setup: Option<crate::worker::WorkerSetup>,
    ) -> Result<Self, EngineError> {
        let plan = settings.explain_for_input_rate(input_rate)?;

        let topology = PipelineTopology::resolve(input_rate, plan.stream_spec.target)?;
        let intermediate_rate = topology.intermediate_rate;
        // Before the workers exist: a bad selection fails cheaply. The chain stays the same for the
        // whole conversion (no fades offline).
        let eq = settings.compile_eq(
            &OFFLINE_CHANNEL_POSITIONS,
            intermediate_rate,
            PreampMode::Auto,
        )?;

        // Decimation and rational SRC run in the workers' input stage, as in the live loop.
        let resampling = if topology.requires_rational_src {
            InputResampling::Rational {
                input_rate,
                output_rate: intermediate_rate,
            }
        } else {
            InputResampling::None
        };
        let input_config = InputDspConfig {
            pcm_decimation_stages: topology.decimation_stages,
            dsd: dsd_input,
            resampling,
        };

        let target_dsd = topology.target_dsd_config(&plan.dsp_config);
        let eq_phase = settings.eq_config().phase();
        let limiter = settings.limiter();

        let processor = TileProcessor::new_with_input(
            2,
            plan.dsp_config.phase,
            plan.dsp_config.apodization,
            topology,
            OFFLINE_TILE_BASEBAND_FRAMES,
            target_dsd,
            false,
            input_config,
            worker_setup,
            TileProcessorExtras {
                convolution: None,
                eq_phase,
                hooks: None,
                limiter,
            },
        )?;
        let mult = processor.rate_multiplier();

        Ok(Self {
            plan,
            settings,
            topology,
            processor,
            raw_dsd: dsd_input.is_some(),
            mult,
            container: None,
            eq,
            loudness: None,
            crossfeed: None,
            input_config,
            eq_phase,
            convolution: None,
            hooks: None,
            hook_controls: OfflineHookControls::default(),
            limiter,
        })
    }

    /// Returns the resolved pipeline plan.
    pub fn plan(&self) -> &ResolvedPipelinePlan {
        &self.plan
    }

    /// Returns the resolved pipeline topology.
    pub fn topology(&self) -> &PipelineTopology {
        &self.topology
    }

    /// Returns the underlying tile processor.
    pub fn processor(&self) -> &TileProcessor {
        &self.processor
    }

    /// The EQ chain the conversion runs (compiled at [`PipelineTopology::intermediate_rate`]),
    /// `None` when there is none.
    pub fn eq(&self) -> Option<&CompiledEq> {
        self.eq.as_ref()
    }

    /// The EQ as a report: presets as resolved (an overlay equal to the primary is dropped), peak
    /// gain, preamp, running rate and clamped filters. `None` when there is no chain.
    pub fn eq_explain(&self) -> Option<EqExplain> {
        self.eq
            .as_ref()
            .map(|chain| self.settings.describe_eq(chain))
    }

    /// Selects the output container (the CLI derives it from the output file extension).
    pub fn with_container(mut self, container: OutputContainer) -> Self {
        self.container = Some(container);
        self
    }

    /// Layers a runtime user-volume attenuation (dB) on top of `[gain] preamp_db`.
    ///
    /// Mirrors the daemon's live `set volume`: the value participates in
    /// `total_configured_gain_db()` and feeds the two-pass gain solver. Must be called
    /// before `run`.
    pub fn with_user_volume_db(mut self, db: f64) -> Self {
        self.plan.dsp_config.user_volume_db = db;
        self
    }

    /// Runs the loudness stage at the EQ site, static for the whole conversion: the level offset is
    /// the user volume ([`Self::with_user_volume_db`], applied digitally offline) minus
    /// `settings.reference`, so call it in either order before `run`. The two-pass peak measurement
    /// runs the same stage, so the calibrated gain sees its boost (and its preamp).
    ///
    /// A percent reference resolves on the software curve (`DEFAULT_SOFTWARE_MIN_DB`), the curve the
    /// offline volume percent uses, since offline volume is applied digitally.
    pub fn with_loudness(mut self, settings: LoudnessSettings) -> Self {
        self.loudness = Some(settings);
        self
    }

    /// Runs the stereo crossfeed on the decimated input, static for the whole conversion (offline is
    /// always stereo). The two-pass peak measurement runs the same stage, so the calibrated gain sees
    /// its (at most 0 dB) preamp. A glide never happens offline: the stage starts at its design.
    ///
    /// # Errors
    /// If the parameters are out of range, or the decimated input runs below the stage's lowest rate
    /// ([`audigma_dsp::CROSSFEED_MIN_RATE_HZ`]).
    pub fn with_crossfeed(mut self, params: CrossfeedParams) -> Result<Self, EngineError> {
        params
            .validate()
            .map_err(|e| EngineError::Pipeline(format!("crossfeed: {e}")))?;
        let rate = self.processor.crossfeed_rate();
        if rate.get() < audigma_dsp::CROSSFEED_MIN_RATE_HZ {
            return Err(EngineError::Pipeline(format!(
                "crossfeed needs a decimated input rate of at least {} Hz; this conversion runs at {} Hz",
                audigma_dsp::CROSSFEED_MIN_RATE_HZ,
                rate.get()
            )));
        }
        self.crossfeed = Some(params);
        Ok(self)
    }

    fn reconfigure_processor(
        &mut self,
        convolution: Option<&ConvolutionBank>,
        hooks: Option<&dyn HookFactory>,
    ) -> Result<(), EngineError> {
        let target_dsd = self.topology.target_dsd_config(&self.plan.dsp_config);
        self.processor.reconfigure(
            self.plan.dsp_config.phase,
            self.plan.dsp_config.apodization,
            self.topology,
            OFFLINE_TILE_BASEBAND_FRAMES,
            target_dsd,
            false,
            Some(self.input_config),
            TileProcessorExtras {
                convolution,
                eq_phase: self.eq_phase,
                hooks,
                limiter: self.limiter,
            },
        )
    }

    /// Runs the per-channel FIR convolution of `bank` in the conversion (offline is stereo, so the
    /// bank's entry for this pipeline's [`PipelineTopology::intermediate_rate`] must have two
    /// channels). It sits after the EQ and before the loudness stage, as in the live loop, and the
    /// two-pass peak measurement runs it too. Rebuilds the processor's per-rate state on the calling
    /// thread, keeping the worker threads.
    ///
    /// The stage's `B + lead` samples of delay are discarded at the start and flushed at the end like
    /// the cascade's, so the output keeps the length and alignment it has without a convolution.
    ///
    /// # Errors
    /// [`EngineError::ConvolutionRateMissing`] / [`EngineError::ConvolutionChannelMismatch`].
    pub fn with_convolution(mut self, bank: &ConvolutionBank) -> Result<Self, EngineError> {
        let hooks = self.hooks.clone();
        self.reconfigure_processor(Some(bank), hooks.as_deref())?;
        self.convolution = Some(bank.clone());
        Ok(self)
    }

    /// Attaches external DSP hooks (`S1` frame hook and/or `S2` per-channel hooks) to the offline
    /// conversion, preserving any configured convolution. Rebuilds the processor's per-rate state on
    /// the calling thread, keeping the worker threads.
    ///
    /// # Errors
    /// [`EngineError::InvalidTopology`] if the factory fails or any hook violates its contract.
    pub fn with_hooks(
        mut self,
        factory: Arc<dyn HookFactory>,
        controls: OfflineHookControls,
    ) -> Result<Self, EngineError> {
        let convolution = self.convolution.clone();
        self.reconfigure_processor(convolution.as_ref(), Some(factory.as_ref()))?;
        self.hooks = Some(factory);
        self.hook_controls = controls;
        Ok(self)
    }

    /// Switches the safety limiter at the cascade output ([`TileProcessorExtras::limiter`]), with the
    /// ceiling of the plan's safety margin, preserving any configured convolution and hooks. The
    /// pipeline starts with `[gain] limiter`; this overrides it. Rebuilds the processor's per-rate
    /// state on the calling thread, keeping the worker threads.
    ///
    /// Its delay is discarded at the start and flushed at the end like every other stage's, so the
    /// output keeps its length and alignment. Two-pass peak analysis measures ahead of it.
    ///
    /// # Errors
    /// As [`TileProcessor::reconfigure`].
    pub fn with_limiter(mut self, enabled: bool) -> Result<Self, EngineError> {
        self.limiter = enabled;
        let convolution = self.convolution.clone();
        let hooks = self.hooks.clone();
        self.reconfigure_processor(convolution.as_ref(), hooks.as_deref())?;
        Ok(self)
    }

    /// The static controls of the crossfeed stage for this conversion.
    fn crossfeed_controls(&self) -> Option<CrossfeedControls> {
        let params = self.crossfeed?;
        // The first call of the controller starts at its target: a static stage, no glide.
        CrossfeedSlew::new(self.processor.crossfeed_rate()).next(Some(&params), 1)
    }

    /// The static controls of the loudness stage for this conversion, `None` when it is off or the
    /// level is at or above the reference.
    fn loudness_controls(&self) -> Option<LoudnessControls> {
        let settings = self.loudness?;
        let volume_db = self.plan.dsp_config.user_volume_db;
        // The first call of the controller starts at its target: a static stage, no glide.
        LoudnessSlew::new(self.topology.intermediate_rate).next(
            &LoudnessTarget {
                enabled: settings.enabled,
                level_db: volume_db
                    - settings
                        .reference
                        .to_db(audigma_dsp::DEFAULT_SOFTWARE_MIN_DB),
                strength: settings.strength,
                cap_db: settings.cap_db,
                digital_volume_db: volume_db,
            },
            1,
            1.0,
        )
    }

    /// Executes the prepared offline conversion pipeline from `input` to `output`.
    pub fn run<'a>(
        mut self,
        input: &mut dyn AudioInput,
        output: Box<dyn AudioOutput + 'a>,
    ) -> Result<OfflineReport, EngineError> {
        let start_time = Instant::now();
        let _ftz = ScopedFtzDaz::new();

        let input_rate = input.info().sample_rate;
        // Held outside `self` so the feeder can borrow them while `self` is borrowed mutably.
        let eq = self.eq.take();
        let hook_controls_owned = std::mem::take(&mut self.hook_controls);
        let hook_controls = hook_controls_owned.as_controls();
        let loudness = self.loudness_controls();
        let crossfeed = self.crossfeed_controls();
        let target_spec = self.plan.stream_spec.target;
        let is_dsd = matches!(target_spec, TargetRateSpec::Dsd { .. });

        let peak_mode = self
            .settings
            .gain
            .as_ref()
            .map(|g| g.peak_analysis)
            .unwrap_or(PeakAnalysisMode::SinglePass);

        // Step 1: Gain Staging (Single-Pass vs. Two-Pass)
        let (applied_gain_db, measured_peak_dbfs, verified_peak_dbfs, peak_passes, peak_converged) =
            match peak_mode {
                PeakAnalysisMode::SinglePass => (
                    self.plan.dsp_config.total_configured_gain_db(),
                    None,
                    None,
                    0,
                    true,
                ),
                PeakAnalysisMode::TwoPass if !self.processor.has_nonlinear_hook() => {
                    let peak_result = measure_true_peak_pass1(
                        input,
                        &mut self.processor,
                        self.raw_dsd,
                        eq.as_ref(),
                        loudness,
                        crossfeed,
                        hook_controls,
                        0.0,
                        &self.plan.dsp_config,
                    )?;
                    (
                        peak_result.calibrated_gain_db,
                        Some(peak_result.peak_dbfs),
                        None,
                        1,
                        true,
                    )
                }
                PeakAnalysisMode::TwoPass => {
                    const MAX_VERIFY_PASSES: usize = 3;
                    const TOL_DB: f64 = audigma_dsp::TWO_PASS_TOLERANCE_DB;
                    let ceiling_db = self.plan.dsp_config.max_safe_gain_db(0.0);
                    let g_cfg = self.plan.dsp_config.total_configured_gain_db();
                    let p1 = measure_true_peak_pass1(
                        input,
                        &mut self.processor,
                        self.raw_dsd,
                        eq.as_ref(),
                        loudness,
                        crossfeed,
                        hook_controls,
                        0.0,
                        &self.plan.dsp_config,
                    )?;
                    let mut g_curr = p1.calibrated_gain_db;
                    if g_curr == 0.0 && p1.peak_dbfs <= ceiling_db + TOL_DB {
                        (0.0, Some(p1.peak_dbfs), Some(p1.peak_dbfs), 1, true)
                    } else {
                        let mut passes = 1usize;
                        let mut prev_g = 0.0;
                        let mut prev_p = p1.peak_dbfs;
                        let mut last_p = p1.peak_dbfs;
                        let mut converged = false;
                        for _ in 0..MAX_VERIFY_PASSES {
                            let v = measure_true_peak_pass1(
                                input,
                                &mut self.processor,
                                self.raw_dsd,
                                eq.as_ref(),
                                loudness,
                                crossfeed,
                                hook_controls,
                                g_curr,
                                &self.plan.dsp_config,
                            )?;
                            passes += 1;
                            last_p = v.peak_dbfs;
                            if v.peak_dbfs <= ceiling_db + TOL_DB {
                                converged = true;
                                break;
                            }
                            let dg = g_curr - prev_g;
                            let slope = if dg.abs() > 1e-9 {
                                ((v.peak_dbfs - prev_p) / dg).clamp(0.1, 1.0)
                            } else {
                                1.0
                            };
                            let overshoot = (v.peak_dbfs - ceiling_db).max(0.0);
                            let next_g = g_cfg.min(g_curr - overshoot / slope);
                            prev_g = g_curr;
                            prev_p = v.peak_dbfs;
                            g_curr = next_g;
                        }
                        (g_curr, Some(p1.peak_dbfs), Some(last_p), passes, converged)
                    }
                }
            };

        let linear_gain = DspConfiguration::compute_linear_gain(applied_gain_db, false);

        // Step 2: Tail Policy & Duration Setup
        let tail_policy = self
            .settings
            .offline
            .as_ref()
            .and_then(|o| o.tail_policy)
            .unwrap_or(TailPolicy::TrimToDuration);

        // The input's own decoder (decoded reads only), input stage (decimation, SRC), convolution and
        // cascade, in output samples: source time zero appears that far into the stream. Discarding it
        // aligns the output with the source; flushing it at the end keeps the tail from being cut.
        let total_latency_output_samples =
            latency_output_samples(&self.processor, input, self.raw_dsd)?;
        let target_output_samples = input.info().total_frames.map(|frames| match target_spec {
            TargetRateSpec::Dsd { bit_rate } => {
                (frames as f64 * (bit_rate.get() as f64 / input_rate.get() as f64)).round() as u64
            }
            TargetRateSpec::Pcm { rate, .. } => {
                (frames as f64 * (rate.get() as f64 / input_rate.get() as f64)).round() as u64
            }
        });

        // Round to the nearest whole byte (multiple of 8) for seamless DSD streaming.
        let aligned_group_delay = if is_dsd {
            ((total_latency_output_samples + 4) / 8) * 8
        } else {
            total_latency_output_samples
        };

        let mut tail_manager =
            TailManager::new(tail_policy, aligned_group_delay, target_output_samples);

        let mut container_writer = ContainerWriter::new(
            &self.settings,
            &self.plan.dsp_config,
            &target_spec,
            self.container,
            output,
            input.metadata().cloned(),
        )?;

        let mut feeder = InputFeeder::new(
            &self.processor,
            self.raw_dsd,
            eq.as_ref(),
            loudness,
            crossfeed,
            hook_controls,
            self.plan.dsp_config.safety_margin_db,
        );
        let mut total_input_frames = 0u64;

        // Step 3: Stream Processing Loop. Decimation, the pre-modulator gain, rational
        // SRC and the EQ run in the workers (shared with the live loop).
        while let Some(frames_read) = feeder.read(&self.processor, input)? {
            total_input_frames += frames_read as u64;

            let produced = feeder.process(&mut self.processor, linear_gain, false)?;
            if produced > 0 {
                self.process_interpolated_block(
                    produced,
                    &mut tail_manager,
                    &mut container_writer,
                    &target_spec,
                )?;
            }
        }

        // Set exact target output samples now that input EOF total is known
        let computed_target_output_samples = match target_spec {
            TargetRateSpec::Dsd { bit_rate } => (total_input_frames as f64
                * (bit_rate.get() as f64 / input_rate.get() as f64))
                .round() as u64,
            TargetRateSpec::Pcm { rate, .. } => (total_input_frames as f64
                * (rate.get() as f64 / input_rate.get() as f64))
                .round() as u64,
        };
        tail_manager.set_target_output_samples(computed_target_output_samples);

        // Step 4: Flush the input-stage residue and filter tail with digital silence
        // until `flush_delay_frames` baseband frames came out (or the target is met).
        let flush_delay_frames = (aligned_group_delay / self.mult) + 48;
        let mut flushed = 0;
        while flushed < flush_delay_frames && !tail_manager.is_target_satisfied() {
            let chunk = (flush_delay_frames - flushed).min(feeder.silence_capacity());
            let produced =
                feeder.process_silence(&mut self.processor, chunk, linear_gain, false)?;
            if produced > 0 {
                self.process_interpolated_block(
                    produced,
                    &mut tail_manager,
                    &mut container_writer,
                    &target_spec,
                )?;
            }
            flushed += produced;
        }

        // Step 5: Finalize Container
        let pcm_over_counts = container_writer.pcm_over_counts();
        let (total_output_frames, total_bytes_written) = container_writer.finalize()?;
        let overload_count = self.processor.total_overload_count();
        let limiter = self.processor.has_limiter().then(|| {
            [0, 1].map(|channel| {
                self.processor
                    .channel_limiter_stats(channel)
                    .unwrap_or_default()
            })
        });
        let elapsed_ms = start_time.elapsed().as_millis() as u64;

        Ok(OfflineReport {
            input_rate,
            target_format: match target_spec {
                TargetRateSpec::Dsd { .. } => TargetFormat::Dsd,
                TargetRateSpec::Pcm { .. } => TargetFormat::Pcm,
            },
            total_input_frames,
            total_output_frames,
            total_bytes_written,
            measured_peak_dbfs,
            verified_peak_dbfs,
            peak_passes,
            peak_converged,
            applied_gain_db,
            overload_count,
            limiter,
            pcm_over_counts,
            elapsed_ms,
        })
    }

    #[inline]
    fn process_interpolated_block(
        &mut self,
        chunk_frames: usize,
        tail_manager: &mut TailManager,
        container_writer: &mut ContainerWriter,
        target_spec: &TargetRateSpec,
    ) -> Result<(), EngineError> {
        match target_spec {
            TargetRateSpec::Dsd { .. } => {
                let req_bytes = (chunk_frames * self.mult) / 8;
                let dsd_l = self.processor.channel_dsd(0);
                let dsd_r = self.processor.channel_dsd(1);

                // Discard ramp-up / trim at byte boundary
                if let Some((start_b, end_b)) = tail_manager
                    .process_slice_range(req_bytes * 8)
                    .map(|(s, e)| (s / 8, e / 8))
                    && end_b > start_b
                {
                    container_writer
                        .write_stereo_dsd(&dsd_l[start_b..end_b], &dsd_r[start_b..end_b])?;
                }
            }
            TargetRateSpec::Pcm { .. } => {
                let pcm_l = self.processor.channel_pcm(0);
                let pcm_r = self.processor.channel_pcm(1);

                if let Some((start, end)) = tail_manager.process_slice_range(pcm_l.len())
                    && end > start
                {
                    container_writer.write_stereo_pcm(&pcm_l[start..end], &pcm_r[start..end])?;
                }
            }
        }

        Ok(())
    }
}
