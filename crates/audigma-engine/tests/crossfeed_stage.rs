//! The crossfeed stage in the worker pool: the caller-side stage after decimation, its controller's
//! glide, its sanitising and its refusals. A PCM target with no cascade stage and no EQ passes the
//! stage's output through untouched, so the pool's output is the stage's output.

use audigma_dsp::crossfeed::{Crossfeed, CrossfeedParams, CrossfeedState};
use audigma_dsp::{AppliedApodization, FilterPhase, PcmRateHz};
use audigma_engine::TileProcessorExtras;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
};
use audigma_engine::{
    CROSSFEED_GLIDE_SECS, CrossfeedControls, CrossfeedSlew, DaemonControlHandle,
    DaemonOutputFormat, EngineError, GainRamp,
};

const TILE: usize = 256;
const RATE: PcmRateHz = PcmRateHz::PCM_44100;

fn pool(channels: usize) -> ChannelWorkerPool {
    ChannelWorkerPool::new_with_input(
        channels,
        FilterPhase::Linear,
        AppliedApodization::Off,
        0,
        RATE,
        TILE,
        None,
        Some(InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        }),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap()
}

fn run(
    pool: &mut ChannelWorkerPool,
    inputs: &[&[f64]],
    crossfeed: Option<CrossfeedControls>,
) -> Result<Vec<Vec<f64>>, EngineError> {
    let gains = [FrameGain::Preserve; TILE];
    let frames = inputs[0].len();
    let produced = pool.process_input_pcm(
        inputs,
        InputTileControls {
            frame_gains: &gains[..frames],
            gain: GainRamp::constant(1.0),
            drift_ppm: 0.0,
            eq: EqControls::none(),
            loudness: None,
            crossfeed,
            hook: audigma_engine::HookControls::none(),
            dsd_safety_margin_db: 0.0,
        },
    )?;
    assert_eq!(produced, frames);
    Ok((0..inputs.len())
        .map(|c| pool.channel_pcm(c).to_vec())
        .collect())
}

/// Deterministic noise in -0.5..0.5.
fn noise(seed: u64, n: usize) -> Vec<f64> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((x >> 11) as f64 / (1u64 << 53) as f64) - 0.5
        })
        .collect()
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

#[test]
fn static_stage_matches_a_serial_reference_for_both_variants() {
    for params in [CrossfeedParams::BAUER_DEFAULT, CrossfeedParams::MEIER] {
        let design = Crossfeed::realise(&params, RATE);
        let mut slew = CrossfeedSlew::new(RATE);
        let mut pool = pool(2);
        let mut state = CrossfeedState::ZERO;
        for tile in 0..4u64 {
            let (mut l, mut r) = (noise(1 + tile, TILE), noise(100 + tile, TILE));
            if tile == 0 {
                // An impulse on the left: the cross path's response shows on the right.
                l = vec![0.0; TILE];
                l[0] = 1.0;
                r = vec![0.0; TILE];
            }
            let out = run(&mut pool, &[&l, &r], slew.next(Some(&params), TILE)).unwrap();
            design.process(&mut state, &mut l, &mut r);
            assert_eq!(out[0], l);
            assert_eq!(out[1], r);
        }
        assert!(!slew.gliding() && slew.active());
    }
}

#[test]
fn off_is_bit_identical_and_a_finished_glide_to_bypass_drops_out() {
    let mut pool = pool(2);
    let mut slew = CrossfeedSlew::new(RATE);
    let p = CrossfeedParams::CHU_MOY;
    let (l, r) = (noise(7, TILE), noise(8, TILE));
    // Settled on, then off: glides out, then returns `None` and the output is the input bit for bit.
    run(&mut pool, &[&l, &r], slew.next(Some(&p), TILE)).unwrap();
    let mut dropped = false;
    for _ in 0..8 {
        let controls = slew.next(None, TILE);
        let out = run(&mut pool, &[&l, &r], controls).unwrap();
        if controls.is_none() {
            dropped = true;
            assert_eq!(out[0], l);
            assert_eq!(out[1], r);
        }
    }
    assert!(dropped);
    // Off from the start.
    let out = run(&mut pool, &[&l, &r], None).unwrap();
    assert_eq!((&out[0], &out[1]), (&l, &r));
}

#[test]
fn reset_returns_the_stage_to_silence() {
    let mut pool = pool(2);
    let controls = CrossfeedSlew::new(RATE).next(Some(&CrossfeedParams::MEIER), TILE);
    let (l, r) = (noise(3, TILE), noise(4, TILE));
    let first = run(&mut pool, &[&l, &r], controls).unwrap();
    run(&mut pool, &[&r, &l], controls).unwrap();
    pool.reset().unwrap();
    assert_eq!(run(&mut pool, &[&l, &r], controls).unwrap(), first);
}

/// The worst case per channel: full-scale tones, correlated (`R = L`) and anti-correlated (`R = -L`).
fn tones(freq: f64, anti: bool, n: usize) -> (Vec<f64>, Vec<f64>) {
    let l: Vec<f64> = (0..n)
        .map(|i| (std::f64::consts::TAU * freq * i as f64 / 44_100.0).sin())
        .collect();
    let r = if anti {
        l.iter().map(|x| -x).collect()
    } else {
        l.clone()
    };
    (l, r)
}

/// Runs a glide on, a retarget in mid-glide, and a glide off, over `tiles` tiles of the tone, returning
/// the largest output magnitude and whether the stage ever ran.
fn glide_peak(params: [CrossfeedParams; 2], freq: f64, anti: bool) -> f64 {
    let tiles = 60;
    let (l, r) = tones(freq, anti, TILE * tiles);
    let mut pool = pool(2);
    let mut slew = CrossfeedSlew::new(RATE);
    let mut peak = 0.0f64;
    for tile in 0..tiles {
        let target = match tile {
            0..=9 => None,
            10..=12 => Some(&params[0]),
            13..=29 => Some(&params[1]),
            30..=44 => Some(&params[0]),
            _ => None,
        };
        let span = tile * TILE..(tile + 1) * TILE;
        let out = run(
            &mut pool,
            &[&l[span.clone()], &r[span]],
            slew.next(target, TILE),
        )
        .unwrap();
        for ch in &out {
            for &s in ch {
                peak = peak.max(s.abs());
            }
        }
    }
    peak
}

#[test]
fn a_glide_never_adds_level_to_full_scale_tones() {
    // Bounds: the stage must not add level at any frequency, so a full-scale tone stays at or below
    // 0 dBFS. The staircase of a sub-block blend and the start-up of the integrators add at most a
    // fraction of a dB over the steady state (measured, with this margin).
    const MARGIN_DB: f64 = 0.05;
    let pairs = [
        [CrossfeedParams::BAUER_DEFAULT, CrossfeedParams::MEIER],
        [
            CrossfeedParams::bauer(300.0, 1.0),
            CrossfeedParams::meier(2000.0, 15.0),
        ],
    ];
    for params in pairs {
        for freq in [30.0, 120.0, 400.0, 650.0, 1_000.0, 2_500.0, 9_000.0] {
            for anti in [false, true] {
                let peak = glide_peak(params, freq, anti);
                assert!(
                    db(peak) <= MARGIN_DB,
                    "{freq} Hz anti={anti}: peak {:.4} dB",
                    db(peak)
                );
            }
        }
    }
}

/// The staircase error: the pool's per-sub-block blend against the same glide evaluated per sample, on
/// full-band noise and the widest glide the parameters allow (corner to corner, across both variants).
/// Measured -50 dB re the signal's rms (the loudness stage's 32-sample step is -49 dB worst sample).
#[test]
fn the_sub_block_blend_follows_a_per_sample_glide() {
    let (from, to) = (
        CrossfeedParams::bauer(300.0, 1.0),
        CrossfeedParams::meier(2000.0, 15.0),
    );
    let (shape_from, shape_to) = (Crossfeed::shape(&from, RATE), Crossfeed::shape(&to, RATE));
    let tiles = 5;
    let (l, r) = (noise(21, TILE * tiles), noise(22, TILE * tiles));
    let mut pool = pool(2);
    let mut slew = CrossfeedSlew::new(RATE);
    // Settle on `from`, then glide to `to`.
    slew.next(Some(&from), TILE);
    let mut state = CrossfeedState::ZERO;
    let (mut ref_l, mut ref_r) = (l.clone(), r.clone());
    let mut got: Vec<Vec<f64>> = vec![Vec::new(), Vec::new()];
    let mut t = 0.0f64;
    let step = TILE as f64 / (44_100.0 * CROSSFEED_GLIDE_SECS);
    let settled = Crossfeed::realise(&from, RATE);
    for tile in 0..tiles {
        let span = tile * TILE..(tile + 1) * TILE;
        let controls = if tile == 0 {
            // The pool's first tile on `from` is static; the glide starts with the next.
            slew.next(Some(&from), TILE)
        } else {
            slew.next(Some(&to), TILE)
        };
        let out = run(&mut pool, &[&l[span.clone()], &r[span.clone()]], controls).unwrap();
        got[0].extend(&out[0]);
        got[1].extend(&out[1]);
        if tile == 0 {
            settled.process(&mut state, &mut ref_l[span.clone()], &mut ref_r[span]);
        } else {
            let t0 = t;
            t = (t + step).min(1.0);
            for i in span {
                let pos = (i % TILE) as f64 + 0.5;
                let tt = t0 + (t - t0) * pos / TILE as f64;
                let design = Crossfeed::lerp(&shape_from, &shape_to, tt).auto_preamp(RATE);
                let (a, b) = (i..i + 1, i..i + 1);
                design.process(&mut state, &mut ref_l[a], &mut ref_r[b]);
            }
        }
    }
    let err: f64 = got[0]
        .iter()
        .zip(&ref_l)
        .chain(got[1].iter().zip(&ref_r))
        .map(|(a, b)| (a - b).powi(2))
        .sum();
    let sig: f64 = ref_l.iter().chain(&ref_r).map(|x| x * x).sum();
    let rel_db = db((err / sig).sqrt());
    assert!(
        rel_db < -48.0,
        "staircase error {rel_db:.1} dB re the signal"
    );
}

#[test]
fn non_finite_input_in_one_channel_does_not_reach_the_other() {
    let params = CrossfeedParams::BAUER_DEFAULT;
    let controls = CrossfeedSlew::new(RATE).next(Some(&params), TILE);
    let design = Crossfeed::realise(&params, RATE);
    let mut pool = pool(2);
    let mut state = CrossfeedState::ZERO;
    for tile in 0..3 {
        let mut l = noise(31 + tile, TILE);
        let r = noise(41 + tile, TILE);
        if tile == 0 {
            l[10] = f64::NAN;
            l[11] = f64::INFINITY;
            l[12] = f64::NEG_INFINITY;
        }
        let out = run(&mut pool, &[&l, &r], controls).unwrap();
        // The stage runs on the input with the bad samples replaced by 0, state included.
        let (mut ref_l, mut ref_r) = (l.clone(), r.clone());
        for s in &mut ref_l {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        design.process(&mut state, &mut ref_l, &mut ref_r);
        assert!(out.iter().flatten().all(|s| s.is_finite()));
        assert_eq!(out[0], ref_l);
        assert_eq!(out[1], ref_r);
    }
}

#[test]
fn without_the_stage_non_finite_input_is_untouched() {
    let mut pool = pool(2);
    let mut l = noise(5, TILE);
    l[3] = f64::NAN;
    let r = noise(6, TILE);
    let out = run(&mut pool, &[&l, &r], None).unwrap();
    assert!(out[0][3].is_nan());
    assert_eq!(out[1], r);
}

#[test]
fn the_stage_refuses_other_channel_counts_and_rates_before_dispatch() {
    let controls = CrossfeedSlew::new(RATE).next(Some(&CrossfeedParams::MEIER), TILE);
    let x = noise(9, TILE);

    let mut mono = pool(1);
    assert!(matches!(
        run(&mut mono, &[&x], controls),
        Err(EngineError::Pipeline(_))
    ));
    assert!(run(&mut mono, &[&x], None).is_ok());

    let mut three = pool(3);
    assert!(matches!(
        run(&mut three, &[&x, &x, &x], controls),
        Err(EngineError::Pipeline(_))
    ));

    let mut stereo = pool(2);
    let other = CrossfeedSlew::new(PcmRateHz::PCM_48000).next(Some(&CrossfeedParams::MEIER), TILE);
    assert!(matches!(
        run(&mut stereo, &[&x, &x], other),
        Err(EngineError::Pipeline(_))
    ));
    // Nothing was dispatched: the pool carries on.
    assert!(run(&mut stereo, &[&x, &x], controls).is_ok());
    assert_eq!(stereo.input_baseband_rate(), RATE);
}

#[test]
fn the_live_target_validates_and_round_trips() {
    let control =
        DaemonControlHandle::new(44_100, DaemonOutputFormat::Dsd, 11_289_600, "linear", 0.0);
    assert_eq!(control.crossfeed(), None);
    let status = control.crossfeed_status();
    assert!(!status.active && status.params.is_none() && status.preamp_db == 0.0);

    let p = CrossfeedParams::meier(800.0, 8.0);
    control.set_crossfeed(Some(p)).unwrap();
    assert_eq!(control.crossfeed(), Some(p));
    assert_eq!(control.crossfeed_status().params, Some(p));

    // A refusal leaves the target as it was.
    assert!(
        control
            .set_crossfeed(Some(CrossfeedParams::bauer(50.0, 6.0)))
            .is_err()
    );
    assert_eq!(control.crossfeed(), Some(p));

    control.set_crossfeed(None).unwrap();
    assert_eq!(control.crossfeed(), None);
}
