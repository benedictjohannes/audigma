//! End-to-end channel DSP equivalence against the former serial input stages.
//! These are correctness tests, not throughput/deadline benchmarks.

use audigma_dsp::DcBlocker;
use audigma_dsp::fir::{HalfBandCascade, HalfBandDecimationCascade, PolyphaseResampler};
use audigma_dsp::modulator::Modulator;
use audigma_dsp::{
    Apodization, AppliedApodization, CompiledEq, DitherType, DsdBitRateHz,
    EQ_MAX_SECTIONS_PER_CHANNEL, EqFilter, EqFilterType, FilterPhase, ModulatorNtf, OverloadPolicy,
    PcmRateHz, PreampMode, SvfState, TargetRateSpec,
};
use audigma_engine::GainRamp;
use audigma_engine::TileProcessorExtras;
use audigma_engine::decimator::ChannelDecimatorPool;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::traits::DsdDecodeConfig;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
    TargetDsdConfig,
};
use audigma_engine::{ThreadInitHook, WorkerSetup};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const FRAMES: usize = 256;
const SEED: u64 = 424242;

struct SerialChannel {
    dsd_decoder: Option<HalfBandDecimationCascade>,
    dsd_alignment: usize,
    dsd_residue: Vec<u8>,
    pcm_decimator: Option<ChannelDecimatorPool>,
    resampler: Option<PolyphaseResampler>,
    cascade: HalfBandCascade,
    /// The EQ ahead of the DC blocker: this channel's index, one state per section, and the id
    /// of the chain the states belong to.
    channel: usize,
    eq_states: Vec<SvfState>,
    eq_id: Option<u64>,
    dc_blocker: Option<DcBlocker>,
    modulator: Option<Modulator>,
    input_capacity: usize,
    output_capacity: usize,
}

impl SerialChannel {
    // Mirror the independently prepared serial chain's DSP configuration.
    #[allow(clippy::too_many_arguments)]
    fn new(
        config: InputDspConfig,
        phase: FilterPhase,
        apodization: AppliedApodization,
        stages: usize,
        target: Option<&TargetDsdConfig>,
        channel: usize,
        pool: &ChannelWorkerPool,
    ) -> Self {
        let input_capacity = pool.input_frame_capacity();
        let output_capacity = pool.output_frame_capacity();
        let dsd_decoder = config.dsd.map(|dsd| {
            HalfBandDecimationCascade::new(
                dsd.decimation_stages,
                pool.input_dsd_byte_capacity() * 8,
            )
            .with_gain_db(dsd.gain_db)
        });
        let dsd_alignment = config
            .dsd
            .map_or(1, |dsd| (1usize << dsd.decimation_stages).div_ceil(8));
        let pcm_decimator = (config.pcm_decimation_stages > 0)
            .then(|| ChannelDecimatorPool::new(config.pcm_decimation_stages, 1, input_capacity));
        let resampler = match config.resampling {
            InputResampling::None => None,
            InputResampling::Rational {
                input_rate,
                output_rate,
            } => Some(PolyphaseResampler::new_rational(input_rate, output_rate).unwrap()),
            InputResampling::Adaptive {
                input_rate,
                output_rate,
                ..
            } => Some(PolyphaseResampler::new_asrc(input_rate, output_rate)),
        };
        let modulator = target.map(|target| {
            let mut modulator = Modulator::new(
                target.modulator_order,
                target.modulator_ntf,
                target.bit_rate,
                target.dither,
                target.overload_policy,
            )
            .unwrap();
            modulator.set_dither_seed(target.seed_base.wrapping_add(channel as u64));
            modulator
        });
        // DSD targets remove DC ahead of the cascade, at the cascade's input rate.
        let dc_blocker = target.map(|target| {
            DcBlocker::production(target.bit_rate.get() as f64 / (1usize << stages) as f64)
        });
        Self {
            dsd_decoder,
            dc_blocker,
            dsd_alignment,
            dsd_residue: Vec::new(),
            pcm_decimator,
            resampler,
            cascade: HalfBandCascade::new(phase, apodization, stages, output_capacity),
            channel,
            eq_states: vec![SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL],
            eq_id: None,
            modulator,
            input_capacity,
            output_capacity,
        }
    }

    fn pcm(
        &mut self,
        input: &[f64],
        controls: InputTileControls<'_>,
    ) -> (Vec<f64>, Vec<u8>, usize) {
        self.finish(input.to_vec(), controls)
    }

    fn dsd(&mut self, input: &[u8], controls: InputTileControls<'_>) -> (Vec<f64>, Vec<u8>, usize) {
        self.dsd_residue.extend_from_slice(input);
        let aligned = self.dsd_residue.len() / self.dsd_alignment * self.dsd_alignment;
        let mut pcm = vec![0.0; self.input_capacity];
        let frames = self
            .dsd_decoder
            .as_mut()
            .unwrap()
            .process_dsd_bytes(&self.dsd_residue[..aligned], &mut pcm)
            .unwrap();
        self.dsd_residue.drain(..aligned);
        pcm.truncate(frames);
        self.finish(pcm, controls)
    }

    fn finish(
        &mut self,
        mut baseband: Vec<f64>,
        controls: InputTileControls<'_>,
    ) -> (Vec<f64>, Vec<u8>, usize) {
        if let Some(decimator) = self.pcm_decimator.as_mut() {
            let mut decimated = vec![0.0; FRAMES];
            let frames = decimator
                .process(&[&baseband], &mut [&mut decimated])
                .unwrap();
            decimated.truncate(frames);
            baseband = decimated;
        }
        assert_eq!(baseband.len(), controls.frame_gains.len());
        for (sample, gain) in baseband.iter_mut().zip(controls.frame_gains) {
            *sample = gain.apply(*sample);
        }
        controls.gain.apply(&mut baseband);
        if !baseband.is_empty()
            && let Some(resampler) = self.resampler.as_mut()
        {
            resampler.set_drift_ppm(controls.drift_ppm);
            let mut resampled = vec![0.0; self.output_capacity];
            let (consumed, produced) = resampler.process(&baseband, &mut resampled);
            assert_eq!(consumed, baseband.len());
            resampled.truncate(produced);
            baseband = resampled;
        }
        // The EQ runs on every non-empty block it is given: a new chain id, or a block without
        // a chain, restarts its sections from silence.
        if !baseband.is_empty() {
            match controls.eq.current {
                Some(chain) => {
                    if self.eq_id != Some(chain.id()) {
                        self.eq_states.fill(SvfState::ZERO);
                        self.eq_id = Some(chain.id());
                    }
                    let processed = chain.process(self.channel, &mut self.eq_states, &mut baseband);
                    debug_assert!(processed, "the stage runs minimum-phase chains only");
                }
                None => self.eq_id = None,
            }
        }
        if let Some(blocker) = self.dc_blocker.as_mut() {
            let input = baseband.clone();
            blocker.process(&input, &mut baseband);
        }
        let frames = baseband.len();
        let mut pcm = vec![0.0; frames * self.cascade.rate_multiplier()];
        self.cascade.process_tile(&baseband, &mut pcm).unwrap();
        let mut dsd = Vec::new();
        if let Some(modulator) = self.modulator.as_mut() {
            dsd.resize(pcm.len() / 8, 0);
            modulator.process_tile_bytes(&pcm, &mut dsd).unwrap();
        }
        (pcm, dsd, frames)
    }

    fn reset_output(&mut self) {
        self.cascade.reset();
        self.eq_states.fill(SvfState::ZERO);
        if let Some(blocker) = self.dc_blocker.as_mut() {
            blocker.reset();
        }
        if let Some(modulator) = self.modulator.as_mut() {
            modulator.reset();
        }
    }

    fn reset(&mut self) {
        self.reset_output();
        self.dsd_residue.clear();
        if let Some(decoder) = self.dsd_decoder.as_mut() {
            decoder.reset();
        }
        if let Some(decimator) = self.pcm_decimator.as_mut() {
            decimator.reset();
        }
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.reset();
        }
    }
}

fn frame_operations(frames: usize) -> Vec<FrameGain> {
    (0..frames)
        .map(|i| match i % 4 {
            0 => FrameGain::Preserve,
            1 => FrameGain::Multiply(0.75),
            2 => FrameGain::Silence,
            _ => FrameGain::Multiply(0.5),
        })
        .collect()
}

fn compare(
    pool: &ChannelWorkerPool,
    channel: usize,
    expected: (Vec<f64>, Vec<u8>, usize),
    frames: usize,
    dsd: bool,
) {
    assert_eq!(expected.2, frames, "channel {channel} frame count");
    assert_eq!(pool.channel_pcm(channel).len(), expected.0.len());
    for (actual, expected) in pool.channel_pcm(channel).iter().zip(expected.0) {
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "channel {channel} PCM mismatch"
        );
    }
    if dsd {
        assert_eq!(pool.channel_dsd(channel), expected.1);
    }
}

#[test]
fn pcm_input_workers_match_serial_decimation_gain_and_src() {
    for decimation in [0, 2] {
        let rate_pairs = [
            (PcmRateHz::PCM_44100, PcmRateHz::PCM_48000),
            (PcmRateHz::PCM_48000, PcmRateHz::PCM_44100),
            (PcmRateHz::PCM_176400, PcmRateHz::PCM_48000),
            (PcmRateHz::PCM_48000, PcmRateHz::PCM_176400),
        ];
        let src_modes = rate_pairs
            .into_iter()
            .flat_map(|(input_rate, output_rate)| {
                [
                    InputResampling::Rational {
                        input_rate,
                        output_rate,
                    },
                    InputResampling::Adaptive {
                        input_rate,
                        output_rate,
                        max_correction_ppm: 500.0,
                    },
                ]
            });
        for resampling in std::iter::once(InputResampling::None).chain(src_modes) {
            for phase in [FilterPhase::Linear, FilterPhase::Minimum] {
                let config = InputDspConfig {
                    pcm_decimation_stages: decimation,
                    dsd: None,
                    resampling,
                };
                let apodization = AppliedApodization::PassEdge19000;
                let mut pool = ChannelWorkerPool::new_with_input(
                    2,
                    phase,
                    apodization,
                    2,
                    match resampling {
                        InputResampling::Rational { output_rate, .. }
                        | InputResampling::Adaptive { output_rate, .. } => output_rate,
                        InputResampling::None => PcmRateHz::PCM_44100,
                    },
                    FRAMES,
                    None,
                    Some(config),
                    None,
                    TileProcessorExtras::default(),
                )
                .unwrap();
                let mut serial: Vec<_> = (0..2)
                    .map(|ch| SerialChannel::new(config, phase, apodization, 2, None, ch, &pool))
                    .collect();
                let left: Vec<_> = (0..pool.input_frame_capacity())
                    .map(|i| (i as f64 * 0.17).sin() * 0.2)
                    .collect();
                let right: Vec<_> = (0..pool.input_frame_capacity())
                    .map(|i| (i as f64 * 0.23).cos() * 0.1)
                    .collect();
                for _ in 0..2 {
                    for (block, input_frames) in
                        [0, 1, 3, 7, 31, 127, 255, pool.input_frame_capacity()]
                            .into_iter()
                            .enumerate()
                    {
                        let gains =
                            frame_operations(pool.pcm_baseband_frames(input_frames).unwrap());
                        let controls = InputTileControls {
                            frame_gains: &gains,
                            gain: GainRamp::constant(0.5),
                            drift_ppm: [-500.0, 0.0, 500.0][block % 3],
                            eq: EqControls::none(),
                            loudness: None,
                            crossfeed: None,
                            hook: audigma_engine::HookControls::none(),
                            dsd_safety_margin_db: 0.0,
                        };
                        let frames = pool
                            .process_input_pcm(
                                &[&left[..input_frames], &right[..input_frames]],
                                controls,
                            )
                            .unwrap();
                        compare(
                            &pool,
                            0,
                            serial[0].pcm(&left[..input_frames], controls),
                            frames,
                            false,
                        );
                        compare(
                            &pool,
                            1,
                            serial[1].pcm(&right[..input_frames], controls),
                            frames,
                            false,
                        );
                        if block == 1 {
                            // A PCM residue can be outstanding across idle reprime.
                            pool.reset_output().unwrap();
                            for channel in &mut serial {
                                channel.reset_output();
                            }
                        }
                    }
                    pool.reset().unwrap();
                    for channel in &mut serial {
                        channel.reset();
                    }
                }
            }
        }
    }
}

#[test]
fn dsd64_to_dsd512_workers_match_serial_pipeline_bit_exactly() {
    for apodization in [AppliedApodization::Off, AppliedApodization::PassEdge18500] {
        for order in [5, 7] {
            for (phase, rate, pcm_rate) in [
                (
                    FilterPhase::Linear,
                    DsdBitRateHz::DSD512,
                    PcmRateHz::PCM_176400,
                ),
                (
                    FilterPhase::Minimum,
                    DsdBitRateHz::DSD512_48,
                    PcmRateHz::PCM_192000,
                ),
            ] {
                let config = InputDspConfig {
                    pcm_decimation_stages: 0,
                    dsd: Some(DsdDecodeConfig {
                        decimation_stages: 4,
                        gain_db: -3.0,
                    }),
                    resampling: InputResampling::Adaptive {
                        input_rate: pcm_rate,
                        output_rate: pcm_rate,
                        max_correction_ppm: 500.0,
                    },
                };
                let target = TargetDsdConfig {
                    bit_rate: rate,
                    modulator_order: order,
                    modulator_ntf: ModulatorNtf::Reference,
                    dither: DitherType::Tpdf,
                    overload_policy: OverloadPolicy::MuteRecover,
                    seed_base: SEED,
                };
                let mut pool = ChannelWorkerPool::new_with_input(
                    2,
                    phase,
                    apodization,
                    7,
                    PcmRateHz(rate.get() >> 7),
                    FRAMES,
                    Some(target.clone()),
                    Some(config),
                    None,
                    TileProcessorExtras::default(),
                )
                .unwrap();
                let mut serial: Vec<_> = (0..2)
                    .map(|ch| {
                        SerialChannel::new(config, phase, apodization, 7, Some(&target), ch, &pool)
                    })
                    .collect();
                let left: Vec<_> = (0..512).map(|i| [0x69, 0x96, 0x5a][i % 3]).collect();
                let right: Vec<_> = (0..512).map(|i| [0x96, 0x5a, 0x69][i % 3]).collect();
                for _ in 0..2 {
                    for (block, bytes) in [0, 1, 3, 31, 255, 511, 512].into_iter().enumerate() {
                        let gains = frame_operations(pool.dsd_baseband_frames(bytes).unwrap());
                        let controls = InputTileControls {
                            frame_gains: &gains,
                            gain: GainRamp::constant(0.5),
                            drift_ppm: [-500.0, 0.0, 500.0][block % 3],
                            eq: EqControls::none(),
                            loudness: None,
                            crossfeed: None,
                            hook: audigma_engine::HookControls::none(),
                            dsd_safety_margin_db: 0.0,
                        };
                        let frames = pool
                            .process_input_dsd(&[&left[..bytes], &right[..bytes]], controls)
                            .unwrap();
                        compare(
                            &pool,
                            0,
                            serial[0].dsd(&left[..bytes], controls),
                            frames,
                            true,
                        );
                        compare(
                            &pool,
                            1,
                            serial[1].dsd(&right[..bytes], controls),
                            frames,
                            true,
                        );
                        for (ch, channel) in serial.iter().enumerate() {
                            assert_eq!(
                                pool.channel_overload_count(ch),
                                channel.modulator.as_ref().unwrap().overload_count()
                            );
                        }
                        if block == 1 {
                            // A raw DSD byte is outstanding across idle reprime.
                            pool.reset_output().unwrap();
                            for channel in &mut serial {
                                channel.reset_output();
                            }
                        }
                    }
                    pool.reset().unwrap();
                    for channel in &mut serial {
                        channel.reset();
                    }
                }
            }
        }
    }
}

#[test]
fn raw_dsd_pcm_downsampling_and_synthetic_drains_preserve_both_residues() {
    let config = InputDspConfig {
        pcm_decimation_stages: 2,
        dsd: Some(DsdDecodeConfig {
            decimation_stages: 4,
            gain_db: 3.0,
        }),
        resampling: InputResampling::Adaptive {
            input_rate: PcmRateHz::PCM_44100,
            output_rate: PcmRateHz::PCM_44100,
            max_correction_ppm: 500.0,
        },
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        0,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        Some(config),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let mut serial: Vec<_> = (0..2)
        .map(|ch| {
            SerialChannel::new(
                config,
                FilterPhase::Linear,
                AppliedApodization::Off,
                0,
                None,
                ch,
                &pool,
            )
        })
        .collect();
    assert_eq!(pool.input_dsd_byte_capacity(), 2048);
    let input = vec![0x69; 2048];
    for bytes in [1, 3, 5, 7, 511, 2048, 1] {
        let gains = frame_operations(pool.dsd_baseband_frames(bytes).unwrap());
        let controls = InputTileControls {
            frame_gains: &gains,
            gain: GainRamp::constant(0.75),
            drift_ppm: 500.0,
            eq: EqControls::none(),
            loudness: None,
            crossfeed: None,
            hook: audigma_engine::HookControls::none(),
            dsd_safety_margin_db: 0.0,
        };
        let frames = pool
            .process_input_dsd(&[&input[..bytes], &input[..bytes]], controls)
            .unwrap();
        for (ch, channel) in serial.iter_mut().enumerate() {
            compare(
                &pool,
                ch,
                channel.dsd(&input[..bytes], controls),
                frames,
                false,
            );
        }

        let zeros = [0.0; FRAMES];
        let gains = frame_operations(pool.pcm_baseband_frames(FRAMES).unwrap());
        let controls = InputTileControls {
            frame_gains: &gains,
            gain: GainRamp::constant(0.75),
            drift_ppm: 500.0,
            eq: EqControls::none(),
            loudness: None,
            crossfeed: None,
            hook: audigma_engine::HookControls::none(),
            dsd_safety_margin_db: 0.0,
        };
        let frames = pool.process_input_pcm(&[&zeros, &zeros], controls).unwrap();
        for (ch, channel) in serial.iter_mut().enumerate() {
            compare(&pool, ch, channel.pcm(&zeros, controls), frames, false);
        }
    }
}

#[test]
fn input_job_validation_does_not_consume_residue_or_change_phase() {
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: Some(DsdDecodeConfig {
            decimation_stages: 4,
            gain_db: 0.0,
        }),
        resampling: InputResampling::Adaptive {
            input_rate: PcmRateHz::PCM_176400,
            output_rate: PcmRateHz::PCM_176400,
            max_correction_ppm: 500.0,
        },
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        0,
        PcmRateHz::PCM_176400,
        FRAMES,
        None,
        Some(config),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let controls = InputTileControls {
        frame_gains: &[],
        gain: GainRamp::constant(1.0),
        drift_ppm: 0.0,
        eq: EqControls::none(),
        loudness: None,
        crossfeed: None,
        hook: audigma_engine::HookControls::none(),
        dsd_safety_margin_db: 0.0,
    };
    assert!(pool.process_input_dsd(&[&[0x69]], controls).is_err());
    assert!(pool.process_input_dsd(&[&[0x69], &[]], controls).is_err());
    assert!(
        pool.process_input_dsd(
            &[&[0x69], &[0x69]],
            InputTileControls {
                frame_gains: &[FrameGain::Preserve],
                ..controls
            }
        )
        .is_err()
    );
    assert!(
        pool.process_input_dsd(
            &[&[0x69], &[0x69]],
            InputTileControls {
                drift_ppm: 501.0,
                ..controls
            }
        )
        .is_err()
    );
    assert_eq!(pool.dsd_baseband_frames(1).unwrap(), 0);
    assert_eq!(
        pool.process_input_dsd(&[&[0x69], &[0x69]], controls)
            .unwrap(),
        0
    );
    assert_eq!(pool.dsd_baseband_frames(1).unwrap(), 1);
    pool.reset().unwrap();
    assert_eq!(pool.dsd_baseband_frames(1).unwrap(), 0);
}

#[test]
fn src_downsampling_keeps_output_only_api_capacity() {
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::Rational {
            input_rate: PcmRateHz::PCM_176400,
            output_rate: PcmRateHz::PCM_48000,
        },
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        2,
        PcmRateHz::PCM_48000,
        FRAMES,
        None,
        Some(config),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    assert!(pool.output_frame_capacity() < FRAMES);
    let input: Vec<_> = (0..FRAMES).map(|i| (i as f64 * 0.17).sin() * 0.2).collect();
    let mut reference =
        HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, 2, FRAMES);
    let mut expected = vec![0.0; FRAMES * 4];
    reference.process_tile(&input, &mut expected).unwrap();
    pool.process_tile_pcm(&[&input, &input]).unwrap();
    for channel in 0..2 {
        compare(
            &pool,
            channel,
            (expected.clone(), Vec::new(), FRAMES),
            FRAMES,
            false,
        );
    }
}

#[test]
fn output_only_errors_keep_pcm_view_and_clear_all_channel_errors() {
    let mut pool = ChannelWorkerPool::new(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        9,
        PcmRateHz::PCM_44100,
        FRAMES,
        Some(TargetDsdConfig {
            bit_rate: DsdBitRateHz::DSD512,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::Error,
            seed_base: SEED,
        }),
        None,
    )
    .unwrap();
    let input = [f64::NAN; 31];
    let mut reference =
        HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, 9, input.len());
    let mut expected = vec![0.0; input.len() * 512];
    reference.process_tile(&input, &mut expected).unwrap();
    assert!(matches!(
        pool.process_tile_dsd(&[&input, &input]),
        Err(audigma_engine::EngineError::Modulator(_))
    ));
    for channel in 0..2 {
        compare(
            &pool,
            channel,
            (expected.clone(), Vec::new(), input.len()),
            input.len(),
            false,
        );
    }
    pool.reset().unwrap();
    pool.process_tile_dsd(&[&[0.0; 31], &[0.0; 31]]).unwrap();
}

#[test]
fn modulation_errors_still_account_for_consumed_input_residue() {
    let config = InputDspConfig {
        pcm_decimation_stages: 2,
        dsd: Some(DsdDecodeConfig {
            decimation_stages: 4,
            gain_db: 0.0,
        }),
        resampling: InputResampling::None,
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        9,
        PcmRateHz::PCM_44100,
        FRAMES,
        Some(TargetDsdConfig {
            bit_rate: DsdBitRateHz::DSD512,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::Error,
            seed_base: SEED,
        }),
        Some(config),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let pcm = [0.1; 1021];
    let gains = [FrameGain::Preserve; FRAMES];
    let frames = pool.pcm_baseband_frames(pcm.len()).unwrap();
    assert!(matches!(
        pool.process_input_pcm(
            &[&pcm, &pcm],
            InputTileControls {
                frame_gains: &gains[..frames],
                gain: GainRamp::constant(f64::INFINITY),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness: None,
                crossfeed: None,
                hook: audigma_engine::HookControls::none(),
                dsd_safety_margin_db: 0.0,
            },
        ),
        Err(audigma_engine::EngineError::Modulator(_))
    ));
    assert_eq!(pool.pcm_baseband_frames(3).unwrap(), 1);
    pool.reset_output().unwrap();

    let dsd = [0x69; 513];
    let frames = pool.dsd_baseband_frames(dsd.len()).unwrap();
    assert!(matches!(
        pool.process_input_dsd(
            &[&dsd, &dsd],
            InputTileControls {
                frame_gains: &gains[..frames],
                gain: GainRamp::constant(f64::INFINITY),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness: None,
                crossfeed: None,
                hook: audigma_engine::HookControls::none(),
                dsd_safety_margin_db: 0.0,
            },
        ),
        Err(audigma_engine::EngineError::Modulator(_))
    ));
    assert_eq!(pool.dsd_decoded_frames(1).unwrap(), 1);
    assert_eq!(pool.pcm_baseband_frames(3).unwrap(), 1);
    pool.reset().unwrap();
    assert_eq!(pool.dsd_decoded_frames(1).unwrap(), 0);
    assert_eq!(pool.pcm_baseband_frames(3).unwrap(), 0);
}

#[test]
fn early_dispatch_reuses_exactly_one_thread_per_channel() {
    let workers = Arc::new(AtomicUsize::new(0));
    let observed = workers.clone();
    let hook: ThreadInitHook = Arc::new(move |channel, _placement| {
        assert_eq!(
            std::thread::current().name().unwrap(),
            format!("audigma-dsp-{channel}")
        );
        observed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::None,
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        0,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        Some(config),
        Some(WorkerSetup {
            placements: Vec::new(),
            hook: Some(hook),
            ..Default::default()
        }),
        TileProcessorExtras::default(),
    )
    .unwrap();
    let input = [0.1; FRAMES];
    let gains = [FrameGain::Preserve; FRAMES];
    pool.process_input_pcm(
        &[&input, &input],
        InputTileControls {
            frame_gains: &gains,
            gain: GainRamp::constant(1.0),
            drift_ppm: 0.0,
            eq: EqControls::none(),
            loudness: None,
            crossfeed: None,
            hook: audigma_engine::HookControls::none(),
            dsd_safety_margin_db: 0.0,
        },
    )
    .unwrap();
    assert_eq!(pool.channels(), 2);
    assert_eq!(workers.load(Ordering::Relaxed), 2);
}

#[test]
fn worker_termination_completes_surviving_jobs_and_rejects_reuse() {
    let workers = Arc::new(AtomicUsize::new(0));
    let observed = workers.clone();
    let hook: ThreadInitHook = Arc::new(move |channel, _placement| {
        assert_ne!(channel, 0, "simulate a terminated worker");
        observed.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        2,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        Some(InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        }),
        Some(WorkerSetup {
            placements: Vec::new(),
            hook: Some(hook),
            ..Default::default()
        }),
        TileProcessorExtras::default(),
    )
    .unwrap();
    let input = [0.1; FRAMES];
    let gains = [FrameGain::Preserve; FRAMES];
    let controls = InputTileControls {
        frame_gains: &gains,
        gain: GainRamp::constant(1.0),
        drift_ppm: 0.0,
        eq: EqControls::none(),
        loudness: None,
        crossfeed: None,
        hook: audigma_engine::HookControls::none(),
        dsd_safety_margin_db: 0.0,
    };
    assert!(matches!(
        pool.process_input_pcm(&[&input, &input], controls),
        Err(audigma_engine::EngineError::WorkerThread { channel: 0, .. })
    ));
    assert_eq!(workers.load(Ordering::Relaxed), 1);
    assert!(pool.channel_pcm(0).is_empty());
    assert!(pool.channel_pcm(1).is_empty());
    assert!(matches!(
        pool.process_input_pcm(&[&input, &input], controls),
        Err(audigma_engine::EngineError::WorkerThread { channel: 0, .. })
    ));
    assert!(matches!(
        pool.process_tile_pcm(&[&input, &input]),
        Err(audigma_engine::EngineError::WorkerThread { channel: 0, .. })
    ));
    assert!(matches!(
        pool.reset(),
        Err(audigma_engine::EngineError::WorkerThread { channel: 0, .. })
    ));
}

#[test]
fn input_dsp_timing_counts_one_job_and_uses_pre_src_duration() {
    let target = audigma_dsp::TargetRateSpec::Pcm {
        rate: PcmRateHz::PCM_48000,
        sample_format: audigma_dsp::SampleFormat::F64,
    };
    let topology = PipelineTopology::resolve(PcmRateHz::PCM_44100, target).unwrap();
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::Rational {
            input_rate: PcmRateHz::PCM_44100,
            output_rate: PcmRateHz::PCM_48000,
        },
    };
    let mut processor = TileProcessor::new_with_input(
        2,
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        None,
        true,
        config,
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    assert_eq!(
        processor.tile_budget().unwrap(),
        std::time::Duration::from_secs_f64(FRAMES as f64 / 44100.0)
    );
    let input = [0.1; FRAMES];
    let gains = [FrameGain::Preserve; FRAMES];
    let frames = processor
        .process_input_pcm(
            &[&input, &input],
            InputTileControls {
                frame_gains: &gains,
                gain: GainRamp::constant(1.0),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness: None,
                crossfeed: None,
                hook: audigma_engine::HookControls::none(),
                dsd_safety_margin_db: 0.0,
            },
        )
        .unwrap();
    assert!(frames > FRAMES);
    assert_eq!(processor.total_tiles_processed(), 1);
}

/// A stereo boost with a filter on `FL` only and one on `FR` only, so the channels differ.
fn boost_chain(rate: PcmRateHz) -> CompiledEq {
    let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
    peak.gain_db = Some(6.0);
    let mut low = EqFilter::new(EqFilterType::LowShelf, 120.0);
    low.gain_db = Some(4.0);
    low.channels = Some(vec!["FL".into()]);
    let mut high = EqFilter::new(EqFilterType::HighShelf, 8_000.0);
    high.gain_db = Some(-3.0);
    high.channels = Some(vec!["FR".into()]);
    CompiledEq::compile(
        &[peak, low, high],
        None,
        &["FL", "FR"],
        rate,
        PreampMode::Auto,
        audigma_dsp::FilterPhase::Minimum,
    )
    .unwrap()
    .unwrap()
}

fn eq_controls<'a>(gains: &'a [FrameGain], chain: Option<&'a CompiledEq>) -> InputTileControls<'a> {
    InputTileControls {
        frame_gains: gains,
        gain: GainRamp::constant(0.5),
        drift_ppm: 0.0,
        eq: EqControls::current(chain),
        loudness: None,
        crossfeed: None,
        hook: audigma_engine::HookControls::none(),
        dsd_safety_margin_db: 0.0,
    }
}

/// What an embedder gets: `TileProcessor` with input stage, a chain in the controls and a DSD
/// target (so the DC blocker runs after the EQ), against the serial chain, bit for bit. The chain
/// changes between blocks: the same chain carries its state, a new chain or a block without one
/// restarts it.
#[test]
fn tile_processor_eq_matches_sequential_reference_for_pcm_and_dsd_input() {
    // PCM 96k: rational SRC to 88.2k, then DSD128. Raw DSD64: decoded to 176.4k, then DSD256.
    let cases = [
        (PcmRateHz::PCM_96000, DsdBitRateHz::DSD128, None),
        (
            PcmRateHz::PCM_176400,
            DsdBitRateHz::DSD256,
            Some(DsdDecodeConfig {
                decimation_stages: 4,
                gain_db: -3.0,
            }),
        ),
    ];
    for (input_rate, bit_rate, dsd) in cases {
        let topology =
            PipelineTopology::resolve(input_rate, TargetRateSpec::Dsd { bit_rate }).unwrap();
        let config = InputDspConfig {
            pcm_decimation_stages: topology.decimation_stages,
            dsd,
            resampling: if topology.requires_rational_src {
                InputResampling::Rational {
                    input_rate,
                    output_rate: topology.intermediate_rate,
                }
            } else {
                InputResampling::None
            },
        };
        let target = TargetDsdConfig {
            bit_rate,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::MuteRecover,
            seed_base: SEED,
        };
        let phase = FilterPhase::Minimum;
        let mut processor = TileProcessor::new_with_input(
            2,
            phase,
            Apodization::Off,
            topology,
            FRAMES,
            Some(target.clone()),
            false,
            config,
            None,
            TileProcessorExtras::default(),
        )
        .unwrap();
        let mut serial: Vec<_> = (0..2)
            .map(|ch| {
                SerialChannel::new(
                    config,
                    phase,
                    AppliedApodization::Off,
                    topology.cascade_stages,
                    Some(&target),
                    ch,
                    &processor,
                )
            })
            .collect();
        let first = boost_chain(topology.intermediate_rate);
        let second = boost_chain(topology.intermediate_rate);
        let chains = [
            Some(&first),
            Some(&first),
            Some(&first),
            None,
            Some(&first),
            Some(&second),
            Some(&second),
        ];

        let pcm_cap = processor.input_frame_capacity();
        let left: Vec<f64> = (0..pcm_cap)
            .map(|i| 0.3 * (i as f64 * 0.05).sin() + 0.1)
            .collect();
        let right: Vec<f64> = (0..pcm_cap)
            .map(|i| 0.2 * (i as f64 * 0.31).cos())
            .collect();
        let dsd_cap = processor.input_dsd_byte_capacity();
        let dsd_left: Vec<u8> = (0..dsd_cap).map(|i| [0x69, 0x96, 0x5a][i % 3]).collect();
        let dsd_right: Vec<u8> = (0..dsd_cap).map(|i| [0x96, 0x5a, 0x69][i % 3]).collect();
        for pass in 0..2 {
            let mut ran_eq = false;
            for (block, chain) in chains.into_iter().enumerate() {
                let len = [1, 7, 255, usize::MAX, usize::MAX, 31, usize::MAX][block];
                let (frames, expected): (usize, Vec<_>) = if dsd.is_some() {
                    let bytes = len.min(dsd_cap);
                    let gains = frame_operations(processor.dsd_baseband_frames(bytes).unwrap());
                    let inputs = [&dsd_left[..bytes], &dsd_right[..bytes]];
                    let frames = processor
                        .process_input_dsd(&inputs, eq_controls(&gains, chain))
                        .unwrap();
                    let expected = serial
                        .iter_mut()
                        .zip(inputs)
                        .map(|(channel, input)| channel.dsd(input, eq_controls(&gains, chain)))
                        .collect();
                    (frames, expected)
                } else {
                    let n = len.min(pcm_cap);
                    let gains = frame_operations(processor.pcm_baseband_frames(n).unwrap());
                    let inputs = [&left[..n], &right[..n]];
                    let frames = processor
                        .process_input_pcm(&inputs, eq_controls(&gains, chain))
                        .unwrap();
                    let expected = serial
                        .iter_mut()
                        .zip(inputs)
                        .map(|(channel, input)| channel.pcm(input, eq_controls(&gains, chain)))
                        .collect();
                    (frames, expected)
                };
                ran_eq |= chain.is_some() && frames > 0;
                for (ch, expected) in expected.into_iter().enumerate() {
                    compare(&processor, ch, expected, frames, true);
                }
                // Early, so the chain has state again when the block without one arrives.
                if block == 1 {
                    processor.reset_output().unwrap();
                    for channel in &mut serial {
                        channel.reset_output();
                    }
                }
            }
            assert!(ran_eq, "pass {pass} ran no EQ");
            processor.reset().unwrap();
            for channel in &mut serial {
                channel.reset();
            }
        }
    }
}

#[test]
fn eq_chain_must_match_the_pool_channels_and_rate() {
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::None,
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        Some(config),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
    peak.gain_db = Some(3.0);
    let compile = |positions: &[&str], rate| {
        CompiledEq::compile(
            &[peak.clone()],
            None,
            positions,
            rate,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap()
    };
    let input = [0.1; FRAMES];
    let gains = [FrameGain::Preserve; FRAMES];
    let mut run = |chain: &CompiledEq| {
        pool.process_input_pcm(&[&input, &input], eq_controls(&gains, Some(chain)))
    };
    assert!(run(&compile(&["FL", "FR"], PcmRateHz::PCM_48000)).is_err());
    assert!(run(&compile(&["FL"], PcmRateHz::PCM_44100)).is_err());
    assert_eq!(
        run(&compile(&["FL", "FR"], PcmRateHz::PCM_44100)).unwrap(),
        FRAMES
    );
}
