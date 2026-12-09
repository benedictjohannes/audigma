//! The linear-phase EQ at pool level: the mode is a pool property (a chain of the other phase is
//! refused), the stage's delay is reported as latency and covered by the drain, and with no chain it
//! delays the signal by exactly that much.
//!
//! The stage's own behaviour (static response, fade placement) is tested next to the stage.

use std::sync::Arc;

use audigma_dsp::convolution::{CompiledConvolution, block_size_for_rate};
use audigma_dsp::{
    Apodization, AppliedApodization, CompiledEq, EqFilter, EqFilterType, FilterPhase, PcmRateHz,
    PreampMode, SampleFormat, TargetRateSpec, linear_stage_delay_samples,
};
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
};
use audigma_engine::{
    BlockAction, ConvolutionBank, EngineError, FrameGain, GainRamp, IdleCarrierFormat,
    LifecycleController, TileProcessorExtras,
};

const FRAMES: usize = 256;

fn chain(phase: FilterPhase, rate: PcmRateHz) -> CompiledEq {
    let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
    peak.gain_db = Some(6.0);
    CompiledEq::compile(&[peak], None, &["FL"], rate, PreampMode::Auto, phase)
        .unwrap()
        .expect("non-flat")
}

fn input_pool(phase: FilterPhase) -> ChannelWorkerPool {
    ChannelWorkerPool::new_with_input(
        1,
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        Some(InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        }),
        None,
        TileProcessorExtras {
            convolution: None,
            eq_phase: phase,
            hooks: None,
            limiter: false,
        },
    )
    .unwrap()
}

fn dispatch(pool: &mut ChannelWorkerPool, eq: EqControls<'_>) -> Result<usize, EngineError> {
    let input = [0.25; FRAMES];
    let gains = [FrameGain::Preserve; FRAMES];
    pool.process_input_pcm(
        &[&input],
        InputTileControls {
            frame_gains: &gains,
            gain: GainRamp::constant(1.0),
            drift_ppm: 0.0,
            eq,
            loudness: None,
            crossfeed: None,
            hook: audigma_engine::HookControls::none(),
            dsd_safety_margin_db: 0.0,
        },
    )
}

/// The chain's phase must be the pool's, in `current` and in `incoming`, like its rate.
#[test]
fn a_chain_of_the_other_phase_is_refused() {
    let rate = PcmRateHz::PCM_44100;
    let minimum = chain(FilterPhase::Minimum, rate);
    let linear = chain(FilterPhase::Linear, rate);
    let refused = |result: Result<usize, EngineError>| {
        let Err(EngineError::Pipeline(message)) = result else {
            panic!("expected a refusal, got {result:?}");
        };
        assert!(message.contains("phase"), "{message}");
    };

    let mut pool = input_pool(FilterPhase::Minimum);
    assert!(dispatch(&mut pool, EqControls::current(Some(&minimum))).is_ok());
    refused(dispatch(&mut pool, EqControls::current(Some(&linear))));
    refused(dispatch(
        &mut pool,
        EqControls::fading(Some(&minimum), Some(&linear), 0),
    ));
    refused(dispatch(
        &mut pool,
        EqControls::fading(None, Some(&linear), 0),
    ));

    let mut pool = input_pool(FilterPhase::Linear);
    assert!(dispatch(&mut pool, EqControls::current(Some(&linear))).is_ok());
    assert!(dispatch(&mut pool, EqControls::fading(Some(&linear), None, 10)).is_ok());
    refused(dispatch(&mut pool, EqControls::current(Some(&minimum))));
    refused(dispatch(
        &mut pool,
        EqControls::fading(Some(&linear), Some(&minimum), 0),
    ));
}

fn dsd_free_processor(
    input_rate: PcmRateHz,
    target_rate: PcmRateHz,
    phase: FilterPhase,
    convolution: Option<&ConvolutionBank>,
) -> TileProcessor {
    let target = TargetRateSpec::Pcm {
        rate: target_rate,
        sample_format: SampleFormat::F64,
    };
    let topology = PipelineTopology::resolve(input_rate, target).unwrap();
    let config = InputDspConfig {
        pcm_decimation_stages: topology.decimation_stages,
        dsd: None,
        resampling: if topology.requires_rational_src {
            InputResampling::Rational {
                input_rate,
                output_rate: topology.intermediate_rate,
            }
        } else {
            InputResampling::None
        },
    };
    TileProcessor::new_with_input(
        1,
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        None,
        false,
        config,
        None,
        TileProcessorExtras {
            convolution,
            eq_phase: phase,
            hooks: None,
            limiter: false,
        },
    )
    .unwrap()
}

/// Latency: zero for minimum phase; `D` cascade-input samples, `D / E` seconds and `D * m` output
/// samples for linear phase, in the total and nowhere else. The pool reports `D` as `eq_stage_delay`.
#[test]
fn latency_and_stage_delay_include_d() {
    for (input_rate, target_rate) in [
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_44100),
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_176400),
        (PcmRateHz::PCM_96000, PcmRateHz::PCM_48000),
        (PcmRateHz::PCM_48000, PcmRateHz::PCM_352800),
    ] {
        let minimum = dsd_free_processor(input_rate, target_rate, FilterPhase::Minimum, None);
        let linear = dsd_free_processor(input_rate, target_rate, FilterPhase::Linear, None);
        let cascade_rate = linear.cascade_input_rate();
        let d = linear_stage_delay_samples(cascade_rate);
        let mult = linear.rate_multiplier() as f64;
        let rate = f64::from(cascade_rate.get());

        assert_eq!(minimum.eq_stage_delay(), 0);
        assert_eq!(linear.eq_stage_delay(), d);
        assert_eq!(linear.eq_phase(), FilterPhase::Linear);

        let base = minimum.latency(false).unwrap();
        assert_eq!(base.eq.output_samples, 0.0);
        assert_eq!(base.eq.seconds, 0.0);
        let got = linear.latency(false).unwrap();
        assert_eq!(got.eq.output_samples, d as f64 * mult);
        assert!((got.eq.seconds - d as f64 / rate).abs() < 1e-12);
        // Only the EQ group changed, and the total is the sum of the groups.
        assert_eq!(got.input, base.input);
        assert_eq!(got.convolution, base.convolution);
        assert_eq!(got.cascade, base.cascade);
        assert!(
            (got.total.output_samples - (base.total.output_samples + d as f64 * mult)).abs() < 1e-9
        );
        assert!((got.total.seconds - (base.total.seconds + d as f64 / rate)).abs() < 1e-12);
    }
}

/// With no chain the stage is a pure delay by `D`: the pool's output is the minimum-phase pool's,
/// `D * m` output samples later, with silence ahead of it.
#[test]
fn without_a_chain_the_pool_delays_by_exactly_d() {
    const STAGES: usize = 1;
    let build = |phase| {
        ChannelWorkerPool::new_with_input(
            1,
            FilterPhase::Linear,
            AppliedApodization::Off,
            STAGES,
            PcmRateHz::PCM_44100,
            FRAMES,
            None,
            None,
            None,
            TileProcessorExtras {
                convolution: None,
                eq_phase: phase,
                hooks: None,
                limiter: false,
            },
        )
        .unwrap()
    };
    let (mut minimum, mut linear) = (build(FilterPhase::Minimum), build(FilterPhase::Linear));
    let d = linear.eq_stage_delay();
    assert_eq!(d, linear_stage_delay_samples(PcmRateHz::PCM_44100));
    let mut state = 99u64;
    let tiles = d / FRAMES + 12;
    let (mut want, mut got) = (Vec::new(), Vec::new());
    for _ in 0..tiles {
        let tile: Vec<f64> = (0..FRAMES)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                0.5 * ((state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0)
            })
            .collect();
        minimum.process_tile_pcm(&[&tile]).unwrap();
        want.extend_from_slice(minimum.channel_pcm(0));
        linear.process_tile_pcm(&[&tile]).unwrap();
        got.extend_from_slice(linear.channel_pcm(0));
    }
    let shift = d << STAGES;
    assert!(got[..shift].iter().all(|x| x.abs() < 1e-12));
    let worst = (0..got.len() - shift)
        .map(|i| (got[i + shift] - want[i]).abs())
        .fold(0.0, f64::max);
    assert!(worst < 1e-12, "worst deviation {worst:e}");
}

/// The drain: the EQ's `D` and the convolution's `B + lead` are summed in cascade-input samples and
/// converted once to frames of the decimated input (the lifecycle's unit); the lifecycle drains
/// that many frames more than its base.
#[test]
fn drain_covers_the_eq_delay_and_the_convolution_together() {
    let target = PcmRateHz::PCM_176400;
    // Cross-family: the decimated input runs at 48 kHz, the stages at 44.1 kHz.
    let (input, cascade) = (PcmRateHz::PCM_48000, PcmRateHz::PCM_44100);
    let mut bank = ConvolutionBank::new();
    let mut taps = vec![0.0; 10];
    taps[9] = 1.0;
    bank.insert(
        cascade.get(),
        Arc::new(
            CompiledConvolution::compile(cascade.get(), &[taps], 9, PreampMode::Fixed(0.0))
                .unwrap(),
        ),
    )
    .unwrap();
    let d = linear_stage_delay_samples(cascade);
    let b = block_size_for_rate(cascade.get());

    let off = dsd_free_processor(input, target, FilterPhase::Minimum, None);
    assert_eq!(off.cascade_input_rate(), cascade);
    assert_eq!(off.stage_drain_frames(), 0);
    let eq_only = dsd_free_processor(input, target, FilterPhase::Linear, None);
    assert_eq!(eq_only.stage_drain_frames(), (d * 48_000).div_ceil(44_100));
    let conv_only = dsd_free_processor(input, target, FilterPhase::Minimum, Some(&bank));
    assert_eq!(
        conv_only.stage_drain_frames(),
        ((b + 9) * 48_000).div_ceil(44_100)
    );
    let both = dsd_free_processor(input, target, FilterPhase::Linear, Some(&bank));
    let expected = ((d + b + 9) * 48_000).div_ceil(44_100);
    assert_eq!(both.stage_drain_frames(), expected);

    let (base, fade) = (256, 256);
    let mut lifecycle = LifecycleController::new(
        IdleCarrierFormat::Pcm,
        base + both.stage_drain_frames(),
        fade,
    );
    lifecycle.start().unwrap();
    lifecycle.request_stop();
    let mut gains = vec![FrameGain::Preserve; 64];
    let mut frames = 0;
    loop {
        frames += gains.len();
        if lifecycle.prepare_input_gains(&mut gains) == BlockAction::Drained {
            break;
        }
        assert!(frames < 200_000, "never drained");
    }
    let needed = base + fade + expected;
    assert!(frames >= needed && frames < needed + gains.len());
}
