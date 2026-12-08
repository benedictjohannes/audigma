//! The FIR convolution stage in the worker pool (layer 2): where it sits, what it delays, what it
//! reports and what it refuses.
//!
//! The stage runs per channel at the cascade input rate, after the EQ and before the DC blocker and the
//! cascade. The tests check it at that site: a unit impulse IR must give today's output delayed by
//! exactly `B + lead` cascade-input samples (`x mult` output samples), and a real IR must give what the
//! reference `Convolver` gives the same samples, bit for bit.

use std::sync::Arc;

use audigma_dsp::convolution::{CompiledConvolution, Convolver, block_size_for_rate};
use audigma_dsp::fir::HalfBandCascade;
use audigma_dsp::{
    Apodization, AppliedApodization, DcBlocker, DitherType, DsdBitRateHz, FilterPhase,
    ModulatorNtf, OverloadPolicy, PcmRateHz, PreampMode, SampleFormat, TargetRateSpec,
};
use audigma_engine::TileProcessorExtras;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::traits::DsdDecodeConfig;
use audigma_engine::worker::{ChannelWorkerPool, InputDspConfig, InputResampling, TargetDsdConfig};
use audigma_engine::{
    BlockAction, ConvolutionBank, EngineError, IdleCarrierFormat, LifecycleController,
};

const FRAMES: usize = 256;

fn noise(len: usize, seed: u64, amplitude: f64) -> Vec<f64> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            amplitude * ((state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0)
        })
        .collect()
}

/// A decaying pseudo-random IR of `len` taps.
fn decaying_ir(len: usize, seed: u64) -> Vec<f64> {
    noise(len, seed, 1.0)
        .into_iter()
        .enumerate()
        .map(|(i, x)| x * (-6.0 * i as f64 / len as f64).exp() * 0.1)
        .collect()
}

/// `taps` per channel, Fixed 0 dB, compiled at `rate` with `lead`.
fn compiled(rate: PcmRateHz, channels: &[Vec<f64>], lead: usize) -> Arc<CompiledConvolution> {
    Arc::new(
        CompiledConvolution::compile(rate.get(), channels, lead, PreampMode::Fixed(0.0)).unwrap(),
    )
}

fn bank(rate: PcmRateHz, channels: &[Vec<f64>], lead: usize) -> ConvolutionBank {
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), compiled(rate, channels, lead))
        .unwrap();
    bank
}

/// `lead` zeros then a unit tap: a unit impulse that the stage's `lead` accounts for.
fn impulse_with_lead(lead: usize) -> Vec<f64> {
    let mut taps = vec![0.0; lead + 1];
    taps[lead] = 1.0;
    taps
}

fn dsd_cfg(bit_rate: DsdBitRateHz) -> TargetDsdConfig {
    TargetDsdConfig {
        bit_rate,
        modulator_order: 5,
        modulator_ntf: ModulatorNtf::Reference,
        dither: DitherType::Tpdf,
        overload_policy: OverloadPolicy::MuteRecover,
        seed_base: 424242,
    }
}

/// A pool with no input stage: PCM at `stages` interpolation stages, or DSD64 (6 stages at 44.1 kHz).
fn pool(
    channels: usize,
    stages: usize,
    dsd: Option<DsdBitRateHz>,
    convolution: Option<&ConvolutionBank>,
) -> ChannelWorkerPool {
    ChannelWorkerPool::new_with_input(
        channels,
        FilterPhase::Linear,
        AppliedApodization::Off,
        stages,
        PcmRateHz::PCM_44100,
        FRAMES,
        dsd.map(dsd_cfg),
        None,
        None,
        TileProcessorExtras {
            convolution,
            ..TileProcessorExtras::default()
        },
    )
    .unwrap()
}

/// All `tiles` tiles of `input` through `pool` (`dsd` selects the DSD dispatch; the PCM view is
/// collected either way), per channel.
fn run(pool: &mut ChannelWorkerPool, input: &[Vec<f64>], dsd: bool) -> Vec<Vec<f64>> {
    let mut out = vec![Vec::new(); input.len()];
    for tile in 0..input[0].len() / FRAMES {
        let slices: Vec<&[f64]> = input
            .iter()
            .map(|ch| &ch[tile * FRAMES..(tile + 1) * FRAMES])
            .collect();
        if dsd {
            pool.process_tile_dsd(&slices).unwrap();
        } else {
            pool.process_tile_pcm(&slices).unwrap();
        }
        for (ch, out) in out.iter_mut().enumerate() {
            out.extend_from_slice(pool.channel_pcm(ch));
        }
    }
    out
}

/// `on` is `off` delayed by `delay` output samples, up to FFT round-off, with silence ahead of it.
fn assert_delayed(on: &[Vec<f64>], off: &[Vec<f64>], delay: usize) {
    for (ch, (on, off)) in on.iter().zip(off).enumerate() {
        assert_eq!(on.len(), off.len());
        assert!(
            on[..delay].iter().all(|x| x.abs() < 1e-12),
            "channel {ch}: not silent ahead of the delay"
        );
        let worst = (0..on.len() - delay)
            .map(|i| (on[i + delay] - off[i]).abs())
            .fold(0.0, f64::max);
        assert!(worst < 1e-9, "channel {ch}: worst deviation {worst:e}");
        assert!(off.iter().any(|x| x.abs() > 1e-3), "test signal vanished");
    }
}

/// Impulse IR with a lead: output is today's, delayed by exactly `(B + lead) * mult`, PCM target.
#[test]
fn impulse_ir_delays_pcm_output_by_the_convolution_latency() {
    const STAGES: usize = 2;
    let rate = PcmRateHz::PCM_44100;
    let input: Vec<Vec<f64>> = (0..2).map(|c| noise(40 * FRAMES, 7 + c, 0.5)).collect();
    let reference = run(&mut pool(2, STAGES, None, None), &input, false);
    for lead in [0, 5] {
        let taps = impulse_with_lead(lead);
        let bank = bank(rate, &[taps.clone(), taps], lead);
        let mut with = pool(2, STAGES, None, Some(&bank));
        let latency = block_size_for_rate(rate.get()) + lead;
        assert_eq!(with.convolution_latency_samples(), latency);
        let got = run(&mut with, &input, false);
        assert_delayed(&got, &reference, latency << STAGES);
    }
}

/// The same for a DSD target (DC blocker after the stage, a subtile smaller than the tile), checked on
/// the cascade output ahead of the modulator.
#[test]
fn impulse_ir_delays_dsd_target_output_by_the_convolution_latency() {
    const STAGES: usize = 6;
    let rate = PcmRateHz::PCM_44100;
    let input: Vec<Vec<f64>> = (0..2)
        .map(|c| {
            noise(30 * FRAMES, 11 + c, 0.3)
                .into_iter()
                .map(|x| x + 0.05)
                .collect()
        })
        .collect();
    let reference = run(
        &mut pool(2, STAGES, Some(DsdBitRateHz::DSD64), None),
        &input,
        true,
    );
    let taps = impulse_with_lead(3);
    let bank = bank(rate, &[taps.clone(), taps], 3);
    let mut with = pool(2, STAGES, Some(DsdBitRateHz::DSD64), Some(&bank));
    let latency = block_size_for_rate(rate.get()) + 3;
    let got = run(&mut with, &input, true);
    assert_delayed(&got, &reference, latency << STAGES);
}

/// A real IR per channel: the pool's PCM equals the reference `Convolver` fed the same tiles, bit for
/// bit, and a reset returns it to the start.
#[test]
fn pool_equals_reference_convolver_pcm() {
    let rate = PcmRateHz::PCM_44100;
    let irs = [decaying_ir(1500, 1), decaying_ir(3000, 2)];
    let compiled = compiled(rate, &irs, 0);
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), Arc::clone(&compiled)).unwrap();
    let input: Vec<Vec<f64>> = (0..2).map(|c| noise(40 * FRAMES, 21 + c, 0.5)).collect();
    // Stage 0 interpolation stages: the cascade is a copy, so the output is the stage's output.
    let mut with = pool(2, 0, None, Some(&bank));
    let got = run(&mut with, &input, false);
    for ch in 0..2 {
        let mut convolver = Convolver::new(Arc::clone(&compiled.filters[ch]));
        let mut expected = vec![0.0; input[ch].len()];
        for (i, o) in input[ch].chunks(FRAMES).zip(expected.chunks_mut(FRAMES)) {
            convolver.process(i, o);
        }
        assert!(
            got[ch]
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "channel {ch} differs from the reference convolver"
        );
    }
    with.reset().unwrap();
    let again = run(&mut with, &input, false);
    assert_eq!(got, again, "reset did not clear the convolver state");
}

/// The same for a DSD target: convolver, then the DC blocker, then the cascade, per subtile.
#[test]
fn pool_equals_reference_chain_dsd_target() {
    const STAGES: usize = 6;
    let rate = PcmRateHz::PCM_44100;
    let irs = [decaying_ir(900, 3), decaying_ir(2200, 4)];
    let compiled = compiled(rate, &irs, 0);
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), Arc::clone(&compiled)).unwrap();
    let input: Vec<Vec<f64>> = (0..2)
        .map(|c| {
            noise(20 * FRAMES, 31 + c, 0.3)
                .into_iter()
                .map(|x| x + 0.05)
                .collect()
        })
        .collect();
    let mut with = pool(2, STAGES, Some(DsdBitRateHz::DSD64), Some(&bank));
    let got = run(&mut with, &input, true);
    for ch in 0..2 {
        let mut convolver = Convolver::new(Arc::clone(&compiled.filters[ch]));
        let mut blocker = DcBlocker::production(f64::from(rate.get()));
        let mut cascade =
            HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, STAGES, FRAMES);
        let mut convolved = vec![0.0; FRAMES];
        let mut blocked = vec![0.0; FRAMES];
        let mut pcm = vec![0.0; FRAMES << STAGES];
        let mut expected = Vec::new();
        for tile in input[ch].chunks(FRAMES) {
            convolver.process(tile, &mut convolved);
            blocker.process(&convolved, &mut blocked);
            cascade.process_tile(&blocked, &mut pcm).unwrap();
            expected.extend_from_slice(&pcm);
        }
        assert!(
            got[ch]
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "channel {ch} differs from the reference chain"
        );
    }
}

/// A convolution-off pool and a pool built with `None` after a convolution one are the same pool.
#[test]
fn reconfigure_to_none_removes_the_stage() {
    let rate = PcmRateHz::PCM_44100;
    let bank = bank(rate, &[decaying_ir(700, 5)], 0);
    let input = vec![noise(10 * FRAMES, 41, 0.5)];
    let reference = run(&mut pool(1, 1, None, None), &input, false);
    let mut p = pool(1, 1, None, Some(&bank));
    assert!(p.convolution_latency_samples() > 0);
    p.reconfigure(
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        rate,
        FRAMES,
        None,
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    assert_eq!(p.convolution_latency_samples(), 0);
    assert_eq!(run(&mut p, &input, false), reference);
}

/// A bank holds one entry per rate; a rebuild at another rate picks that rate's entry (a different
/// block size), and a rate with no entry is an error that leaves the running pool alone.
#[test]
fn reconfigure_picks_the_entry_of_the_new_rate() {
    let (low, high) = (PcmRateHz::PCM_44100, PcmRateHz::PCM_96000);
    let mut both = ConvolutionBank::new();
    both.insert(low.get(), compiled(low, &[decaying_ir(600, 6)], 0))
        .unwrap();
    both.insert(high.get(), compiled(high, &[decaying_ir(1300, 7)], 2))
        .unwrap();
    assert_eq!(both.rates().collect::<Vec<_>>(), [44_100, 96_000]);
    let mut p = pool(1, 1, None, Some(&both));
    assert_eq!(p.convolution_latency_samples(), 512);
    let rebuild = |p: &mut ChannelWorkerPool, rate, bank: &ConvolutionBank| {
        p.reconfigure(
            FilterPhase::Linear,
            AppliedApodization::Off,
            1,
            rate,
            FRAMES,
            None,
            None,
            TileProcessorExtras {
                convolution: Some(bank),
                ..TileProcessorExtras::default()
            },
        )
    };
    rebuild(&mut p, high, &both).unwrap();
    assert_eq!(p.convolution_latency_samples(), 1024 + 2);
    assert_eq!(p.cascade_input_rate(), high);

    let low_only = bank(low, &[decaying_ir(600, 6)], 0);
    let err = rebuild(&mut p, high, &low_only).unwrap_err();
    assert!(
        matches!(&err, EngineError::ConvolutionRateMissing { rate_hz: 96_000, available } if available == &[44_100]),
        "{err}"
    );
    // The failed rebuild changed nothing.
    assert_eq!(p.convolution_latency_samples(), 1024 + 2);
    p.process_tile_pcm(&[&noise(FRAMES, 8, 0.1)]).unwrap();
}

#[test]
fn rate_and_channel_mismatches_are_errors() {
    let rate = PcmRateHz::PCM_44100;
    // A bank without the pool's rate: an error, never a bypass.
    let other = bank(PcmRateHz::PCM_48000, &[decaying_ir(100, 9)], 0);
    let err = ChannelWorkerPool::new_with_input(
        1,
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        rate,
        FRAMES,
        None,
        None,
        None,
        TileProcessorExtras {
            convolution: Some(&other),
            ..TileProcessorExtras::default()
        },
    )
    .err()
    .expect("missing rate must fail");
    assert!(matches!(
        err,
        EngineError::ConvolutionRateMissing {
            rate_hz: 44_100,
            ..
        }
    ));
    assert!(matches!(
        ConvolutionBank::new().select(rate, 1),
        Err(EngineError::ConvolutionRateMissing { .. })
    ));

    // Channel count of the entry against the pool's.
    let stereo = bank(rate, &[decaying_ir(100, 9), decaying_ir(100, 10)], 0);
    let err = ChannelWorkerPool::new_with_input(
        1,
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        rate,
        FRAMES,
        None,
        None,
        None,
        TileProcessorExtras {
            convolution: Some(&stereo),
            ..TileProcessorExtras::default()
        },
    )
    .err()
    .expect("channel mismatch must fail");
    assert!(matches!(
        err,
        EngineError::ConvolutionChannelMismatch {
            expected: 1,
            found: 2
        }
    ));

    // An entry filed under a rate it was not compiled for, and entries of different channel counts.
    let mut bank = ConvolutionBank::new();
    let at_48k = compiled(PcmRateHz::PCM_48000, &[decaying_ir(100, 9)], 0);
    assert!(matches!(
        bank.insert(rate.get(), Arc::clone(&at_48k)),
        Err(EngineError::ConvolutionRateMismatch {
            requested_hz: 44_100,
            compiled_hz: 48_000
        })
    ));
    assert!(bank.channels().is_none());
    bank.insert(48_000, at_48k).unwrap();
    assert!(matches!(
        bank.insert(
            96_000,
            compiled(
                PcmRateHz::PCM_96000,
                &[decaying_ir(100, 9), decaying_ir(100, 9)],
                0
            )
        ),
        Err(EngineError::ConvolutionChannelMismatch {
            expected: 1,
            found: 2
        })
    ));
}

/// A processor from `input_rate` to `target`, with an input stage as the daemon builds it.
fn processor(
    input_rate: PcmRateHz,
    target: TargetRateSpec,
    raw_dsd_stages: Option<usize>,
    convolution: Option<&ConvolutionBank>,
) -> TileProcessor {
    let topology = PipelineTopology::resolve(input_rate, target).unwrap();
    let config = InputDspConfig {
        pcm_decimation_stages: topology.decimation_stages,
        dsd: raw_dsd_stages.map(|decimation_stages| DsdDecodeConfig {
            decimation_stages,
            gain_db: 0.0,
        }),
        resampling: if topology.requires_rational_src {
            InputResampling::Rational {
                input_rate,
                output_rate: topology.intermediate_rate,
            }
        } else {
            InputResampling::None
        },
    };
    let target_dsd = match target {
        TargetRateSpec::Dsd { bit_rate } => Some(dsd_cfg(bit_rate)),
        TargetRateSpec::Pcm { .. } => None,
    };
    TileProcessor::new_with_input(
        1,
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        target_dsd,
        false,
        config,
        None,
        TileProcessorExtras {
            convolution,
            ..TileProcessorExtras::default()
        },
    )
    .unwrap()
}

fn pcm_target(rate: PcmRateHz) -> TargetRateSpec {
    TargetRateSpec::Pcm {
        rate,
        sample_format: SampleFormat::F64,
    }
}

/// The breakdown of one case: components against the pieces they are made of, and the total.
fn check_latency(
    input_rate: PcmRateHz,
    target: TargetRateSpec,
    raw_dsd_stages: Option<usize>,
    lead: usize,
) {
    let topology = PipelineTopology::resolve(input_rate, target).unwrap();
    let cascade_rate = topology.intermediate_rate;
    let bank = bank(cascade_rate, &[decaying_ir(800, 12)], lead);
    let plain = processor(input_rate, target, raw_dsd_stages, None);
    let with = processor(input_rate, target, raw_dsd_stages, Some(&bank));
    let mult = with.rate_multiplier() as f64;
    let rate = f64::from(cascade_rate.get());
    let b = block_size_for_rate(cascade_rate.get());

    // Without a convolution that component is zero and the rest is unchanged.
    let base = plain.latency(raw_dsd_stages.is_some()).unwrap();
    assert_eq!(base.convolution.output_samples, 0.0);
    assert_eq!(base.convolution.seconds, 0.0);

    for raw in [false, true] {
        let Ok(got) = with.latency(raw) else {
            assert!(raw && raw_dsd_stages.is_none(), "unexpected error");
            continue;
        };
        let delay = with.input_stage_delay();
        let input_samples = if raw { delay.dsd.unwrap() } else { delay.pcm };
        // Decimation + SRC: the reported input-stage delay, at the cascade input rate.
        assert!((got.input.output_samples - input_samples * mult).abs() < 1e-9);
        assert!((got.input.seconds - input_samples / rate).abs() < 1e-12);
        // Convolution: B + lead cascade-input samples.
        let conv = (b + lead) as f64;
        assert_eq!(with.convolution_latency_samples(), b + lead);
        assert_eq!(got.convolution.output_samples, conv * mult);
        assert!((got.convolution.seconds - conv / rate).abs() < 1e-12);
        // Cascade: its group delay, which is already in output samples.
        let group = with.total_group_delay_output_samples() as f64;
        assert_eq!(got.cascade.output_samples, group);
        assert!((got.cascade.seconds - group / (rate * mult)).abs() < 1e-12);
        // Total.
        assert!(
            (got.total.output_samples - (got.input.output_samples + conv * mult + group)).abs()
                < 1e-9
        );
        assert!(
            (got.total.seconds
                - (got.input.seconds + got.convolution.seconds + got.cascade.seconds))
                .abs()
                < 1e-12
        );
        // Seconds and output samples agree through the output rate.
        let output_rate = rate * mult;
        assert!((got.total.output_samples / output_rate - got.total.seconds).abs() < 1e-9);
        // Adding the stage changed only its own component.
        assert_eq!(got.input, base_input(&plain, raw));
        assert_eq!(got.cascade, base_cascade(&plain, raw));
    }
}

fn base_input(plain: &TileProcessor, raw: bool) -> audigma_engine::StageDelay {
    plain.latency(raw).unwrap().input
}

fn base_cascade(plain: &TileProcessor, raw: bool) -> audigma_engine::StageDelay {
    plain.latency(raw).unwrap().cascade
}

#[test]
fn latency_pcm_to_pcm() {
    // Same family, interpolation only.
    check_latency(
        PcmRateHz::PCM_44100,
        pcm_target(PcmRateHz::PCM_176400),
        None,
        0,
    );
    // Cross family: rational SRC to the matched tier, then the cascade.
    check_latency(
        PcmRateHz::PCM_48000,
        pcm_target(PcmRateHz::PCM_176400),
        None,
        7,
    );
    // Decimation, no cascade.
    check_latency(
        PcmRateHz::PCM_192000,
        pcm_target(PcmRateHz::PCM_48000),
        None,
        0,
    );
    // A cascade input rate with a larger block size.
    check_latency(
        PcmRateHz::PCM_96000,
        pcm_target(PcmRateHz::PCM_192000),
        None,
        3,
    );
}

#[test]
fn latency_pcm_to_dsd() {
    check_latency(
        PcmRateHz::PCM_44100,
        TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD256,
        },
        None,
        0,
    );
    check_latency(
        PcmRateHz::PCM_48000,
        TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD128,
        },
        None,
        11,
    );
}

#[test]
fn latency_dsd_to_dsd() {
    // Raw DSD64 decoded to 44.1 kHz, remodulated to DSD256; the raw-DSD and the PCM figures differ.
    check_latency(
        PcmRateHz::PCM_44100,
        TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD256,
        },
        Some(6),
        4,
    );
    let with = processor(
        PcmRateHz::PCM_44100,
        TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD256,
        },
        Some(6),
        None,
    );
    let raw = with.latency(true).unwrap();
    let pcm = with.latency(false).unwrap();
    assert!(raw.input.output_samples > pcm.input.output_samples);
    // No raw-DSD input stage: that figure does not exist, and asking for it is an error.
    let no_dsd = processor(
        PcmRateHz::PCM_44100,
        TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD256,
        },
        None,
        None,
    );
    assert!(no_dsd.latency(true).is_err());
}

#[test]
fn latency_dsd_to_pcm() {
    check_latency(
        PcmRateHz::PCM_44100,
        pcm_target(PcmRateHz::PCM_88200),
        Some(6),
        0,
    );
}

/// The drain: `B + lead` cascade-input samples in frames of the decimated input (the lifecycle's unit),
/// added to today's value, and the lifecycle drains exactly that many frames more.
#[test]
fn drain_covers_the_convolution_latency() {
    let b = block_size_for_rate(44_100);
    // Cross-family PCM: the decimated input runs at 48 kHz, the stage at 44.1 kHz.
    let target = pcm_target(PcmRateHz::PCM_176400);
    let cascade_rate = PipelineTopology::resolve(PcmRateHz::PCM_48000, target)
        .unwrap()
        .intermediate_rate;
    assert_eq!(cascade_rate, PcmRateHz::PCM_44100);
    let bank = bank(cascade_rate, &[decaying_ir(900, 13)], 9);
    let off = processor(PcmRateHz::PCM_48000, target, None, None);
    let on = processor(PcmRateHz::PCM_48000, target, None, Some(&bank));
    assert_eq!(off.convolution_drain_frames(), 0);
    let expected = ((b + 9) * 48_000).div_ceil(44_100);
    assert_eq!(on.convolution_drain_frames(), expected);
    assert!(on.convolution_drain_frames() >= b + 9);

    // Same rate throughout: the figure is B + lead itself.
    let same = processor(
        PcmRateHz::PCM_44100,
        pcm_target(PcmRateHz::PCM_88200),
        None,
        Some(&self::bank(
            PcmRateHz::PCM_44100,
            &[decaying_ir(900, 13)],
            9,
        )),
    );
    assert_eq!(same.convolution_drain_frames(), b + 9);

    // The lifecycle counts the drain in these frames: base + fade + convolution.
    let (base, fade) = (256, 256);
    let mut lifecycle = LifecycleController::new(
        IdleCarrierFormat::Pcm,
        base + on.convolution_drain_frames(),
        fade,
    );
    lifecycle.start().unwrap();
    lifecycle.request_stop();
    let mut gains = vec![audigma_engine::FrameGain::Preserve; 64];
    let mut frames = 0;
    loop {
        frames += gains.len();
        if lifecycle.prepare_input_gains(&mut gains) == BlockAction::Drained {
            break;
        }
        assert!(frames < 100_000, "never drained");
    }
    let needed = base + fade + on.convolution_drain_frames();
    assert!(frames >= needed && frames < needed + gains.len());
}
