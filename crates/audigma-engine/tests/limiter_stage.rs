//! The safety limiter at the cascade output, in the worker pool: its delay is the reported latency and
//! nothing else changes while it is idle; it holds the ceiling with every channel at the same gain
//! whatever the dispatch sizes; each dispatch's DSD safety margin sets the ceiling; the
//! interpolate-only (two-pass peak) dispatches bypass it; and inline and threaded pools agree.

use audigma_dsp::modulator::max_stable_input_dbfs;
use audigma_dsp::{
    AppliedApodization, DitherType, DsdBitRateHz, FilterPhase, LimiterStats, ModulatorNtf,
    OverloadPolicy, PcmRateHz,
};
use audigma_engine::{
    ChannelWorkerPool, EqControls, FrameGain, GainRamp, HookControls, InputDspConfig,
    InputResampling, InputTileControls, TargetDsdConfig, TileProcessorExtras, WorkerSetup,
};

const TILE: usize = 256;
/// Dispatch sizes, cycled: full, short and single-frame tiles, as SRC, EOF and flushes produce.
const SIZES: [usize; 6] = [256, 17, 200, 1, 256, 99];

/// A PCM pool at 44.1 kHz with three cascade stages (`m = 8`), no input stage.
fn pcm_pool(channels: usize, limiter: bool, workers: Option<usize>) -> ChannelWorkerPool {
    pool(channels, limiter, workers, None, PcmRateHz::PCM_44100, None)
}

/// A DSD64 pool from 352.8 kHz (`m = 8`), order 5.
fn dsd_pool(
    channels: usize,
    limiter: bool,
    workers: Option<usize>,
    input: Option<InputDspConfig>,
) -> ChannelWorkerPool {
    let target = TargetDsdConfig {
        bit_rate: DsdBitRateHz::DSD64,
        modulator_order: 5,
        modulator_ntf: ModulatorNtf::Reference,
        dither: DitherType::Tpdf,
        overload_policy: OverloadPolicy::MuteRecover,
        seed_base: 7,
    };
    pool(
        channels,
        limiter,
        workers,
        Some(target),
        PcmRateHz::PCM_352800,
        input,
    )
}

fn pool(
    channels: usize,
    limiter: bool,
    workers: Option<usize>,
    target: Option<TargetDsdConfig>,
    rate: PcmRateHz,
    input: Option<InputDspConfig>,
) -> ChannelWorkerPool {
    ChannelWorkerPool::new_with_input(
        channels,
        FilterPhase::Linear,
        AppliedApodization::Off,
        3,
        rate,
        TILE,
        target,
        input,
        Some(WorkerSetup {
            workers,
            ..WorkerSetup::default()
        }),
        TileProcessorExtras {
            limiter,
            ..TileProcessorExtras::default()
        },
    )
    .unwrap()
}

fn sine(len: usize, amplitude: f64, step: f64) -> Vec<f64> {
    (0..len)
        .map(|i| amplitude * (i as f64 * step).sin())
        .collect()
}

/// Feeds `inputs` through output-only dispatches of the cycled [`SIZES`]; returns each channel's
/// PCM output, or its DSD bytes widened to `f64`.
fn run(pool: &mut ChannelWorkerPool, inputs: &[Vec<f64>], dsd: bool) -> Vec<Vec<f64>> {
    let mut out = vec![Vec::new(); inputs.len()];
    let (mut at, mut call) = (0, 0);
    while at < inputs[0].len() {
        let k = SIZES[call % SIZES.len()].min(inputs[0].len() - at);
        call += 1;
        let tiles: Vec<&[f64]> = inputs.iter().map(|x| &x[at..at + k]).collect();
        if dsd {
            pool.process_tile_dsd(&tiles).unwrap();
        } else {
            pool.process_tile_pcm(&tiles).unwrap();
        }
        for (c, o) in out.iter_mut().enumerate() {
            if dsd {
                o.extend(pool.channel_dsd(c).iter().map(|&b| f64::from(b)));
            } else {
                o.extend_from_slice(pool.channel_pcm(c));
            }
        }
        at += k;
    }
    out
}

fn stats(pool: &ChannelWorkerPool) -> Vec<LimiterStats> {
    (0..pool.channels())
        .map(|c| pool.channel_limiter_stats(c).unwrap())
        .collect()
}

fn bits(x: &[f64]) -> Vec<u64> {
    x.iter().map(|v| v.to_bits()).collect()
}

#[test]
fn an_impulse_lands_at_the_reported_latency_and_idle_is_a_pure_delay() {
    let len = 6_000;
    let mut impulse = vec![0.0; len];
    impulse[700] = 0.5;
    let inputs = vec![impulse, sine(len, 0.6, 0.031)];
    let mut off = pcm_pool(2, false, None);
    let mut on = pcm_pool(2, true, None);
    let (lat_off, lat_on) = (off.latency(false).unwrap(), on.latency(false).unwrap());
    assert_eq!(lat_off.limiter.output_samples, 0.0);
    let d = lat_on.limiter.output_samples;
    assert!(d > 0.0 && d.fract() == 0.0);
    assert_eq!(
        lat_on.total.output_samples,
        lat_off.total.output_samples + d
    );
    assert!((lat_on.limiter.seconds - d / (44_100.0 * 8.0)).abs() < 1e-15);
    let d = d as usize;

    let (want, got) = (run(&mut off, &inputs, false), run(&mut on, &inputs, false));
    let peak = |x: &[f64]| {
        (0..x.len())
            .max_by(|&a, &b| x[a].abs().total_cmp(&x[b].abs()))
            .unwrap()
    };
    assert_eq!(peak(&got[0]), peak(&want[0]) + d);
    for (got, want) in got.iter().zip(&want) {
        assert!(got[..d].iter().all(|&x| x == 0.0));
        assert_eq!(bits(&got[d..]), bits(&want[..want.len() - d]));
    }
    assert!(stats(&on).iter().all(|s| *s == LimiterStats::default()));
    assert!(off.channel_limiter_stats(0).is_none());
}

#[test]
fn linked_channels_share_the_gain_under_the_ceiling_for_varying_dispatch_sizes() {
    let len = 8_000;
    let quiet = sine(len, 0.5, 0.013);
    let mut hot = sine(len, 0.45, 0.021);
    for x in &mut hot[3_000..3_300] {
        *x *= 3.0;
    }
    let inputs = vec![quiet, hot];
    let mut off = pcm_pool(2, false, None);
    let mut on = pcm_pool(2, true, None);
    let d = on.latency(false).unwrap().limiter.output_samples as usize;
    let (want, got) = (run(&mut off, &inputs, false), run(&mut on, &inputs, false));

    let mut reduced = 0;
    for i in 0..want[0].len() - d {
        let (a, b) = (want[0][i], want[1][i]);
        if a.abs() > 1e-3 && b.abs() > 1e-3 {
            let (ga, gb) = (got[0][i + d] / a, got[1][i + d] / b);
            assert!(
                (ga - gb).abs() <= 1e-12,
                "gains differ at {i}: {ga} vs {gb}"
            );
            reduced += usize::from(ga < 1.0);
        }
    }
    assert!(reduced > 0, "the limiter never engaged");
    assert!(want[1].iter().any(|x| x.abs() > 1.0));
    assert!(got.iter().flatten().all(|x| x.abs() <= 1.0));

    let s = stats(&on);
    assert_eq!(s[0].over_blocks, 0);
    assert!(s[1].over_blocks > 0 && s[1].overs > 0);
    assert!(s[0].engaged_blocks > 0);
    assert_eq!(s[0].engaged_blocks, s[1].engaged_blocks);
    assert_eq!(s[0].engagements, s[1].engagements);
    assert_eq!(s[0].min_gain, s[1].min_gain);
    // The burst is 3 * 0.45 = 1.35 at the cascade output, about 2.6 dB over full scale.
    assert!(s[0].max_reduction_db() > 2.0 && s[0].max_reduction_db() < 3.0);
}

/// The ceiling travels with every input dispatch: a margin change moves it from the next block on.
#[test]
fn the_dispatch_safety_margin_moves_the_ceiling() {
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::None,
    };
    let mut pool = dsd_pool(2, true, None, Some(config));
    // Between the ceilings of M = 0.5 dB (L - 0.49 dB) and M = 0 (L).
    let limit = max_stable_input_dbfs(5, DsdBitRateHz::DSD64, ModulatorNtf::Reference).unwrap();
    let signal = sine(
        TILE * 120,
        10f64.powf((limit - 0.25) / 20.0),
        std::f64::consts::TAU * 1_000.0 / 352_800.0,
    );
    let gains = [FrameGain::Preserve; TILE];
    let mut tiles = signal.chunks(TILE);
    let mut feed = |pool: &mut ChannelWorkerPool, count: usize, margin: f64| {
        for tile in tiles.by_ref().take(count) {
            let controls = InputTileControls {
                frame_gains: &gains[..tile.len()],
                gain: GainRamp::constant(1.0),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness: None,
                crossfeed: None,
                hook: HookControls::none(),
                dsd_safety_margin_db: margin,
            };
            pool.process_input_pcm(&[tile, tile], controls).unwrap();
        }
        pool.channel_limiter_stats(0).unwrap().over_blocks
    };
    let wide = feed(&mut pool, 40, 0.5);
    assert!(wide > 0, "M = 0.5 dB: the sine is over the ceiling");
    assert_eq!(feed(&mut pool, 40, 0.0), wide, "M = 0: the sine is under L");
    assert!(feed(&mut pool, 40, 0.5) > wide);
    assert_eq!(pool.total_overload_count(), 0);
    // A modulating dispatch leaves the PCM buffer unwritten: the modulator read the delay line.
    assert!(pool.channel_pcm(0).is_empty());
}

/// Two-pass pass 1 measures the cascade output ahead of the limiter, and does not advance it.
#[test]
fn interpolated_dispatches_bypass_the_limiter_without_advancing_it() {
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::None,
    };
    let mut off = pool(2, false, None, None, PcmRateHz::PCM_44100, Some(config));
    let mut on = pool(2, true, None, None, PcmRateHz::PCM_44100, Some(config));
    let d = on.latency(false).unwrap().limiter.output_samples as usize;
    // Hot, then silence long enough to clear the cascade's history before the limited phase.
    let mut hot = sine(TILE * 8, 1.5, 0.02);
    hot.resize(TILE * 10, 0.0);
    let quiet = sine(TILE * 24, 0.3, 0.05);
    let gains = [FrameGain::Preserve; TILE];
    let controls = |frames: usize| InputTileControls {
        frame_gains: &gains[..frames],
        gain: GainRamp::constant(1.0),
        drift_ppm: 0.0,
        eq: EqControls::none(),
        loudness: None,
        crossfeed: None,
        hook: HookControls::none(),
        dsd_safety_margin_db: 0.0,
    };
    let (mut want, mut got) = (Vec::new(), Vec::new());
    let mut measured = 0.0f64;
    for tile in hot.chunks(TILE) {
        off.process_input_pcm_interpolated(&[tile, tile], controls(tile.len()))
            .unwrap();
        on.process_input_pcm_interpolated(&[tile, tile], controls(tile.len()))
            .unwrap();
        assert_eq!(bits(on.channel_pcm(0)), bits(off.channel_pcm(0)));
        measured = on
            .channel_pcm(0)
            .iter()
            .fold(measured, |p, x| p.max(x.abs()));
    }
    assert!(measured > 1.4, "pass 1 saw a flattened peak: {measured}");
    assert_eq!(
        on.channel_limiter_stats(0).unwrap(),
        LimiterStats::default()
    );
    // The delay line is still silent at position 0: the next limited dispatches are the plain
    // output delayed by `D`.
    for tile in quiet.chunks(TILE) {
        off.process_input_pcm(&[tile, tile], controls(tile.len()))
            .unwrap();
        on.process_input_pcm(&[tile, tile], controls(tile.len()))
            .unwrap();
        want.extend_from_slice(off.channel_pcm(1));
        got.extend_from_slice(on.channel_pcm(1));
    }
    assert!(got[..d].iter().all(|&x| x == 0.0));
    assert_eq!(bits(&got[d..]), bits(&want[..want.len() - d]));
}

#[test]
fn inline_and_threaded_pools_are_bit_identical() {
    let len = 5_000;
    let mut inputs = vec![
        sine(len, 0.4, 0.011),
        sine(len, 0.3, 0.017),
        sine(len, 0.5, 0.007),
    ];
    for x in &mut inputs[2][1_500..1_900] {
        *x *= 3.0;
    }
    for dsd in [false, true] {
        let build = |workers| {
            if dsd {
                dsd_pool(3, true, workers, None)
            } else {
                pcm_pool(3, true, workers)
            }
        };
        let mut inline = build(Some(0));
        let want = run(&mut inline, &inputs, dsd);
        assert!(stats(&inline)[2].over_blocks > 0, "dsd={dsd}: never over");
        for workers in [None, Some(2)] {
            let mut pool = build(workers);
            let got = run(&mut pool, &inputs, dsd);
            for (g, w) in got.iter().zip(&want) {
                assert_eq!(bits(g), bits(w), "dsd={dsd} workers={workers:?}");
            }
            assert_eq!(stats(&pool), stats(&inline));
        }
    }
}

#[test]
fn reset_silences_the_delay_and_keeps_the_stats() {
    let len = 3_000;
    let inputs = vec![sine(len, 2.0, 0.02)];
    let mut on = pcm_pool(1, true, None);
    let first = run(&mut on, &inputs, false);
    let engaged = stats(&on)[0];
    assert!(engaged.engagements > 0);
    on.reset().unwrap();
    assert_eq!(stats(&on)[0], engaged);
    let mut fresh = pcm_pool(1, true, None);
    let quiet = vec![sine(len, 0.2, 0.03)];
    assert_eq!(
        bits(&run(&mut on, &quiet, false)[0]),
        bits(&run(&mut fresh, &quiet, false)[0])
    );
    assert!(first[0].iter().all(|x| x.abs() <= 1.0));
}
