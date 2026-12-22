//! DSD channels that share a worker are modulated two at a time. Whatever the worker count, every
//! channel must come out exactly as with one worker per channel, where nothing is ever paired:
//! bytes, overload counts, limiter figures and errors, for every stage ahead of the modulator.

use std::sync::Arc;

use audigma_dsp::convolution::CompiledConvolution;
use audigma_dsp::{
    AppliedApodization, CompiledEq, DitherType, DsdBitRateHz, EqFilter, EqFilterType, FilterPhase,
    LimiterStats, ModulatorNtf, OverloadPolicy, PcmRateHz, PreampMode,
};
use audigma_engine::{
    ChannelHook, ChannelWorkerPool, ConvolutionBank, EqControls, FrameGain, GainRamp, HookControls,
    HookCtx, HookFactory, InputDspConfig, InputResampling, InputTileControls, Linearity,
    TargetDsdConfig, TileProcessorExtras, WorkerSetup,
};

const TILE: usize = 256;
/// Dispatch sizes, cycled. A subtile is 32 frames at 512x, so these end inside and on subtiles, and
/// the limiter's delay line (302 blocks) wraps inside most dispatches.
const SIZES: [usize; 6] = [256, 17, 200, 1, 64, 99];
const POSITIONS: [&str; 5] = ["FL", "FR", "FC", "RL", "RR"];
/// Inline, then fewer workers than channels.
const WORKERS: [usize; 4] = [0, 1, 2, 3];

/// A one-pole hook: its output depends on every sample it has seen.
struct Smoother(f64);

impl ChannelHook for Smoother {
    fn process(&mut self, io: &mut [f64], _ctx: &HookCtx<'_>) {
        for x in io {
            self.0 += 0.6 * (*x - self.0);
            *x = self.0;
        }
    }
    fn reset(&mut self) {
        self.0 = 0.0;
    }
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct Smoothers;

impl HookFactory for Smoothers {
    fn channel_hook(
        &self,
        _channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok(Some(Box::new(Smoother(0.0))))
    }
}

#[derive(Clone, Copy, Debug)]
struct Case {
    channels: usize,
    order: u8,
    limiter: bool,
    policy: OverloadPolicy,
    /// SRC, EQ, convolution and a channel hook, through input dispatches; else output-only ones.
    stages: bool,
}

/// A pool and what its input dispatches need.
struct Rig {
    pool: ChannelWorkerPool,
    case: Case,
    eq: Option<CompiledEq>,
    calls: usize,
}

/// The visible outcome of one dispatch.
#[derive(Debug, PartialEq)]
struct Outcome {
    result: Result<(), String>,
    /// `None` after an error, when only some pools keep the view.
    dsd: Option<Vec<Vec<u8>>>,
    overloads: Vec<u64>,
    limiter: Vec<Option<LimiterStats>>,
}

impl Rig {
    fn new(case: Case, workers: Option<usize>) -> Self {
        // 512x from the cascade input rate.
        let (rate, bit_rate) = if case.stages {
            (PcmRateHz::PCM_48000, DsdBitRateHz::DSD512_48)
        } else {
            (PcmRateHz::PCM_44100, DsdBitRateHz::DSD512)
        };
        let irs: Vec<Vec<f64>> = (0..case.channels)
            .map(|c| {
                (0..700)
                    .map(|i| 0.9f64.powi(i) * 0.1 * (c + 1) as f64)
                    .collect()
            })
            .collect();
        let irs: Vec<&[f64]> = irs.iter().map(Vec::as_slice).collect();
        let mut bank = ConvolutionBank::new();
        bank.insert(
            rate.get(),
            Arc::new(CompiledConvolution::compile(rate.get(), &irs, 0, PreampMode::Auto).unwrap()),
        )
        .unwrap();
        let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
        peak.gain_db = Some(6.0);
        let eq = CompiledEq::compile(
            &[peak],
            None,
            &POSITIONS[..case.channels],
            rate,
            PreampMode::Auto,
            FilterPhase::Minimum,
        )
        .unwrap();
        let pool = ChannelWorkerPool::new_with_input(
            case.channels,
            FilterPhase::Linear,
            AppliedApodization::Off,
            9,
            rate,
            TILE,
            Some(TargetDsdConfig {
                bit_rate,
                modulator_order: case.order,
                modulator_ntf: ModulatorNtf::Reference,
                dither: DitherType::Tpdf,
                overload_policy: case.policy,
                seed_base: 7,
            }),
            case.stages.then_some(InputDspConfig {
                pcm_decimation_stages: 0,
                dsd: None,
                resampling: InputResampling::Adaptive {
                    input_rate: PcmRateHz::PCM_44100,
                    output_rate: PcmRateHz::PCM_48000,
                    max_correction_ppm: 500.0,
                },
            }),
            Some(WorkerSetup {
                workers,
                ..WorkerSetup::default()
            }),
            TileProcessorExtras {
                limiter: case.limiter,
                convolution: case.stages.then_some(&bank),
                hooks: case.stages.then_some(&Smoothers as _),
                ..TileProcessorExtras::default()
            },
        )
        .unwrap();
        Self {
            pool,
            case,
            eq,
            calls: 0,
        }
    }

    fn dispatch(&mut self, tiles: &[&[f64]]) -> Outcome {
        self.calls += 1;
        let result = if self.case.stages {
            let gains = vec![FrameGain::Preserve; tiles[0].len()];
            self.pool
                .process_input_pcm(
                    tiles,
                    InputTileControls {
                        frame_gains: &gains,
                        gain: GainRamp::constant(0.9),
                        drift_ppm: 120.0,
                        // On, off and on again: the sections restart.
                        eq: EqControls::current(
                            self.eq.as_ref().filter(|_| !self.calls.is_multiple_of(5)),
                        ),
                        loudness: None,
                        crossfeed: None,
                        hook: HookControls::none(),
                        dsd_safety_margin_db: 0.5,
                    },
                )
                .map(|_| ())
        } else {
            self.pool.process_tile_dsd(tiles)
        };
        let channels = 0..self.case.channels;
        Outcome {
            dsd: result.is_ok().then(|| {
                let dsd = |c| self.pool.channel_dsd(c).to_vec();
                channels.clone().map(dsd).collect()
            }),
            result: result.map_err(|e| format!("{e:?}")),
            overloads: channels
                .clone()
                .map(|c| self.pool.channel_overload_count(c))
                .collect(),
            limiter: channels
                .map(|c| self.pool.channel_limiter_stats(c))
                .collect(),
        }
    }
}

/// `frames` of a tone per channel, `burst` (a channel) well over the modulator's input limit in the
/// middle.
fn signals(channels: usize, frames: usize, burst: Option<usize>) -> Vec<Vec<f64>> {
    (0..channels)
        .map(|c| {
            let mut x: Vec<f64> = (0..frames)
                .map(|i| 0.3 * (i as f64 * 0.017 * (c as f64 + 1.0)).sin())
                .collect();
            if burst == Some(c) {
                x[frames / 3..frames / 2].fill(5.0);
            }
            x
        })
        .collect()
}

/// Feeds `inputs` in the cycled [`SIZES`] to a pool per worker count and to the unpaired reference;
/// every outcome must match. Returns the reference's outcomes.
fn compare(rigs: &mut [Rig], inputs: &[Vec<f64>]) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    let mut at = 0;
    for size in SIZES.iter().cycle() {
        let end = (at + size).min(inputs[0].len());
        let tiles: Vec<&[f64]> = inputs.iter().map(|x| &x[at..end]).collect();
        let (reference, paired) = rigs.split_first_mut().unwrap();
        let want = reference.dispatch(&tiles);
        for rig in paired {
            let workers = rig.pool.worker_count();
            let got = rig.dispatch(&tiles);
            assert!(got == want, "{:?}, {workers} workers, at {at}", rig.case);
        }
        outcomes.push(want);
        at = end;
        if at == inputs[0].len() {
            break;
        }
    }
    outcomes
}

fn rigs(case: Case) -> Vec<Rig> {
    let mut rigs = vec![Rig::new(case, None)];
    assert_eq!(rigs[0].pool.worker_count(), case.channels);
    rigs.extend(WORKERS.map(|workers| Rig::new(case, Some(workers))));
    rigs
}

#[test]
fn output_does_not_depend_on_which_channels_share_a_worker() {
    for channels in 1..=5 {
        for limiter in [false, true] {
            for stages in [false, true] {
                // Both orders where the cost is small.
                for order in if channels == 2 { &[5, 7][..] } else { &[5] } {
                    let case = Case {
                        channels,
                        order: *order,
                        limiter,
                        policy: OverloadPolicy::MuteRecover,
                        stages,
                    };
                    let mut rigs = rigs(case);
                    let burst = signals(channels, 2400, Some(channels / 2));
                    let last = compare(&mut rigs, &burst).pop().unwrap();
                    if limiter {
                        assert!(last.limiter[0].unwrap().engagements > 0, "{case:?}");
                    } else {
                        assert!(last.overloads[channels / 2] > 0, "{case:?}");
                    }
                    for rig in &mut rigs {
                        rig.pool.reset_output().unwrap();
                    }
                    compare(&mut rigs, &signals(channels, 500, None));
                    for rig in &mut rigs {
                        rig.pool.reset().unwrap();
                    }
                    compare(&mut rigs, &signals(channels, 500, None));
                }
            }
        }
    }
}

/// `OverloadPolicy::Error` with one channel overloading: the same error, the partner untouched, and
/// all channels go on identically.
#[test]
fn a_failing_channel_does_not_affect_its_partner() {
    for channels in [2, 3] {
        for failing in 0..channels {
            for stages in [false, true] {
                let case = Case {
                    channels,
                    order: 5,
                    limiter: false,
                    policy: OverloadPolicy::Error,
                    stages,
                };
                let mut rigs = rigs(case);
                let outcomes = compare(&mut rigs, &signals(channels, 2400, Some(failing)));
                assert!(outcomes[0].result.is_ok(), "{case:?}");
                assert!(outcomes.iter().any(|o| o.result.is_err()), "{case:?}");
                for (c, n) in outcomes.last().unwrap().overloads.iter().enumerate() {
                    assert_eq!(*n > 0, c == failing, "{case:?}, channel {c}");
                }
                // The failed modulator is left at the edge of stability: only a reset is sure to
                // bring it back, and shows every partner's bytes again.
                for rig in &mut rigs {
                    rig.pool.reset().unwrap();
                }
                let outcomes = compare(&mut rigs, &signals(channels, 500, None));
                assert!(outcomes.iter().all(|o| o.result.is_ok()), "{case:?}");
            }
        }
    }
    // The limiter keeps finite signals below overload; NaN passes it.
    for failing in [0, 1] {
        let case = Case {
            channels: 2,
            order: 7,
            limiter: true,
            policy: OverloadPolicy::Error,
            stages: false,
        };
        let mut rigs = rigs(case);
        let mut inputs = signals(2, 1200, None);
        inputs[failing][300] = f64::NAN;
        let outcomes = compare(&mut rigs, &inputs);
        assert!(outcomes.last().unwrap().result.is_err());
        for rig in &mut rigs {
            rig.pool.reset().unwrap();
        }
        let outcomes = compare(&mut rigs, &signals(2, 1200, None));
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
    }
}
