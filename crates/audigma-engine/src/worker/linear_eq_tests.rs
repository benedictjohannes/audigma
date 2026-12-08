//! The linear-phase EQ stage on its own: static response, the pure-delay path, fade placement by
//! output index, and reset.
//!
//! References are the stage itself in simpler configurations, which the convolver's own tests pin
//! against the per-sample blend of two full-history paths: a stage run with `EqControls::current(chain)`
//! over the whole signal gives the chain's output, one run with `EqControls::none()` gives the delayed
//! dry signal. A fade must then equal `(1 - w) * current + w * incoming` evaluated at the *output* sample
//! index `p`, `w = (p - start) / F`, whatever the dispatch and subtile sizes are.

use super::*;
use audigma_dsp::{EqFilter, EqFilterType, PreampMode, render_linear_taps};
use std::sync::LazyLock;
const RATE: PcmRateHz = PcmRateHz::PCM_44100;
/// Frames per dispatch and per subtile: the subtile does not divide the dispatch, so offsets vary.
const DISPATCH: usize = 512;
const SUBTILE: usize = 200;

fn noise(len: usize, seed: u64) -> Vec<f64> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        })
        .collect()
}

fn compile(filters: &[EqFilter]) -> CompiledEq {
    CompiledEq::compile(
        filters,
        None,
        &["FL"],
        RATE,
        PreampMode::Auto,
        FilterPhase::Linear,
    )
    .unwrap()
    .expect("non-flat")
}

/// Two distinct chains, compiled once per test binary (a linear compile renders a 16k-tap FIR).
static CHAINS: LazyLock<(EqFilter, EqFilter, CompiledEq, CompiledEq)> = LazyLock::new(|| {
    let a = filter(EqFilterType::Peaking, 1_000.0, 1.0, 9.0);
    let b = filter(EqFilterType::HighShelf, 8_000.0, 0.707, -6.0);
    let (ca, cb) = (
        compile(std::slice::from_ref(&a)),
        compile(std::slice::from_ref(&b)),
    );
    (a, b, ca, cb)
});

fn chains() -> &'static (EqFilter, EqFilter, CompiledEq, CompiledEq) {
    &CHAINS
}
fn filter(filter_type: EqFilterType, freq_hz: f64, q: f64, gain_db: f64) -> EqFilter {
    let mut f = EqFilter::new(filter_type, freq_hz);
    f.q = q;
    f.gain_db = Some(gain_db);
    f
}

fn stage() -> EqStage {
    EqStage::new(0, RATE, SUBTILE, FilterPhase::Linear)
}

fn delay() -> usize {
    audigma_dsp::linear_stage_delay_samples(RATE)
}

/// All of `input` through `stage` as the pool feeds it: dispatches of [`DISPATCH`] frames, each cut
/// into subtiles of [`SUBTILE`]. `controls(base)` is the dispatch's controls for a dispatch whose first
/// EQ-site sample is `base`.
fn run<'c>(
    stage: &mut EqStage,
    input: &[f64],
    mut controls: impl FnMut(usize) -> EqControls<'c>,
) -> Vec<f64> {
    let mut out = Vec::with_capacity(input.len());
    for (d, dispatch) in input.chunks(DISPATCH).enumerate() {
        let eq = controls(d * DISPATCH);
        for (s, tile) in dispatch.chunks(SUBTILE).enumerate() {
            out.extend_from_slice(stage.process(tile, eq, s * SUBTILE));
        }
    }
    out
}

fn max_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

/// Run with a fixed chain (or none) for the whole signal.
fn run_static(input: &[f64], chain: Option<&CompiledEq>) -> Vec<f64> {
    run(&mut stage(), input, |_| EqControls::current(chain))
}

/// The controls a caller builds for a fade `from -> to` that starts at EQ-site output index `gs`: the
/// fade is carried by every dispatch from the one containing `gs` until `F` samples later, then `to`
/// runs alone (the promotion).
fn fade_controls<'c>(
    from: Option<&'c CompiledEq>,
    to: Option<&'c CompiledEq>,
    gs: usize,
    fade: usize,
) -> impl FnMut(usize) -> EqControls<'c> {
    move |base| {
        if base + DISPATCH <= gs {
            EqControls::current(from)
        } else if base < gs + fade {
            EqControls::fading(from, to, gs as i64 - base as i64)
        } else {
            EqControls::current(to)
        }
    }
}

/// `(1 - w) * a + w * b` by output index, `w = (p - start) / fade` clamped to `[0, 1]`.
fn blend(a: &[f64], b: &[f64], start: usize, fade: usize) -> Vec<f64> {
    (0..a.len())
        .map(|p| {
            if p < start {
                a[p]
            } else if p - start >= fade {
                b[p]
            } else {
                let w = (p - start) as f64 / fade as f64;
                (1.0 - w) * a[p] + w * b[p]
            }
        })
        .collect()
}

/// Static response: the output is the direct convolution of the input with the rendered taps, times the
/// chain's preamp, delayed by the block `B` the partitioned convolution adds (the taps themselves put
/// their centre at `(N - 1) / 2`, so the whole stage is `D` behind the zero-phase response).
#[test]
fn static_response_is_the_direct_convolution_of_the_rendered_taps() {
    let (a, _, chain, _) = chains();
    let taps = render_linear_taps(&[a], RATE);
    assert_eq!(taps.len(), audigma_dsp::linear_taps(RATE));
    let gain = 10f64.powf(chain.preamp_db() / 20.0);
    let b = audigma_dsp::convolution::block_size_for_rate(RATE.get());
    let input = noise(9_000, 3);
    let got = run_static(&input, Some(chain));
    let expected: Vec<f64> = (0..input.len())
        .map(|n| {
            let Some(last) = n.checked_sub(b) else {
                return 0.0;
            };
            gain * taps[..=last.min(taps.len() - 1)]
                .iter()
                .enumerate()
                .map(|(k, h)| h * input[last - k])
                .sum::<f64>()
        })
        .collect();
    assert!(
        max_diff(&got, &expected) < 1e-9,
        "{}",
        max_diff(&got, &expected)
    );
    // The centre of the taps is where the delay `D` comes from.
    assert_eq!(delay(), (taps.len() - 1) / 2 + b);
}

/// No chain is a pure delay by exactly `D`, bit for bit, whatever the dispatch and subtile sizes.
#[test]
fn no_chain_is_a_pure_delay_by_d() {
    let input = noise(delay() + 3_000, 5);
    let got = run_static(&input, None);
    let d = delay();
    assert!(got[..d].iter().all(|&x| x == 0.0));
    assert_eq!(&got[d..], &input[..input.len() - d]);
}

/// E11: a click at EQ-site sample `n0` reaches the output at index `n0 + D`; a fade whose start is
/// `n0 + D - F / 2` weighs the delayed click by exactly one half there.
#[test]
fn a_click_lands_exactly_by_output_index() {
    let (_, _, chain, _) = chains();
    let fade = audigma_dsp::eq_fade_samples(RATE);
    let d = delay();
    let n0 = 2_000;
    let mut input = vec![0.0; 20_000];
    input[n0] = 1.0;
    let dry = run_static(&input, None);
    assert_eq!(dry[n0 + d], 1.0);
    assert!(
        dry.iter()
            .enumerate()
            .all(|(p, &x)| p == n0 + d || x == 0.0)
    );
    let wet = run_static(&input, Some(chain));

    // Delay -> chain, the switch placed on the click's content boundary: start = n0 + D.
    for start in [n0 + d, n0 + d - fade / 2, n0 + d - fade] {
        let got = run(
            &mut stage(),
            &input,
            fade_controls(None, Some(chain), start, fade),
        );
        assert!(max_diff(&got, &blend(&dry, &wet, start, fade)) < 1e-9);
        let w = ((n0 + d) as f64 - start as f64).clamp(0.0, fade as f64) / fade as f64;
        let at_click = (1.0 - w) * 1.0 + w * wet[n0 + d];
        assert!((got[n0 + d] - at_click).abs() < 1e-9, "start {start}");
    }
    // Starting one sample after the click leaves it entirely to the current (delay) path.
    let late = n0 + d + 1;
    let got = run(
        &mut stage(),
        &input,
        fade_controls(None, Some(chain), late, fade),
    );
    assert_eq!(got[n0 + d], 1.0);
}

/// A fade between two chains at a dispatch boundary and in mid-dispatch (and mid-subtile), through its
/// end and the promotion: every output sample is the blend of the two full-history outputs at its index.
#[test]
fn a_fade_between_chains_blends_by_output_index_at_and_between_tile_boundaries() {
    let (_, _, a, b) = chains();
    let fade = audigma_dsp::eq_fade_samples(RATE);
    assert_eq!(fade, 882);
    let input = noise(delay() + 8_000, 11);
    let ya = run_static(&input, Some(a));
    let yb = run_static(&input, Some(b));
    let boundary = (delay() / DISPATCH + 2) * DISPATCH;
    for gs in [
        boundary,
        boundary + 137,
        boundary + 3 * SUBTILE,
        boundary + DISPATCH - 1,
    ] {
        let got = run(
            &mut stage(),
            &input,
            fade_controls(Some(a), Some(b), gs, fade),
        );
        let err = max_diff(&got, &blend(&ya, &yb, gs, fade));
        assert!(err < 1e-9, "start {gs}: {err:e}");
    }
}

/// A fade scheduled by the real [`EqResolver`] (published before a dispatch, `2 B` ahead of that dispatch,
/// promoted `F` after its start) equals the blend of the two full-history outputs placed at that start:
/// the lead puts the incoming filter's first sight a block or more ahead of its start, and the promotion
/// continues with it exactly.
#[test]
fn a_resolver_scheduled_fade_blends_by_output_index() {
    use crate::eq_resolver::{EqResolver, EqSlot};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    let (fa, fb, _, _) = chains();
    let (a, b) = (
        Arc::new(compile(std::slice::from_ref(fa))),
        Arc::new(compile(std::slice::from_ref(fb))),
    );
    let fade = audigma_dsp::eq_fade_samples(RATE);
    let input = noise(delay() + 8_000, 19);
    let (ya, yb) = (run_static(&input, Some(&a)), run_static(&input, Some(&b)));
    let lead = 2 * audigma_dsp::convolution::block_size_for_rate(RATE.get());
    // Publish before this dispatch, once the stage has run steadily for a while.
    let publish_at = (delay() / DISPATCH + 2) * DISPATCH;
    let gs = publish_at + lead;

    let slot: EqSlot = Mutex::new(None);
    let generation = AtomicU64::new(0);
    let (mut returns, mut returned) = rtrb::RingBuffer::<Arc<CompiledEq>>::new(8);
    let mut resolver = EqResolver::new(Some(a.clone()), RATE, FilterPhase::Linear, 1, fade);
    assert_eq!(resolver.fade_lead_samples(), lead);
    let mut stage = stage();
    let mut got = Vec::with_capacity(input.len());
    for (d, dispatch) in input.chunks(DISPATCH).enumerate() {
        let base = d * DISPATCH;
        if base == publish_at {
            *slot.lock().unwrap() = Some(Some(b.clone()));
            generation.fetch_add(1, Ordering::Release);
        }
        let eq = resolver.begin(&slot, &generation, &mut returns);
        if base == publish_at {
            assert_eq!(eq.fade.map(|f| f.start), Some(lead as i64));
        }
        for (s, tile) in dispatch.chunks(SUBTILE).enumerate() {
            got.extend_from_slice(stage.process(tile, eq, s * SUBTILE));
        }
        resolver.advance(dispatch.len(), &mut returns);
    }
    assert!(!resolver.is_fading(), "the fade was promoted");
    assert_eq!(returned.pop().map(|c| c.id()), Ok(a.id()));
    assert!(max_diff(&got, &blend(&ya, &yb, gs, fade)) < 1e-9);
}

/// Fades to and from no EQ run against the delayed dry signal, and the stage keeps its delay.
#[test]
fn fades_to_and_from_no_eq_blend_with_the_delayed_dry_signal() {
    let (_, _, a, _) = chains();
    let fade = audigma_dsp::eq_fade_samples(RATE);
    let input = noise(delay() + 8_000, 13);
    let dry = run_static(&input, None);
    let wet = run_static(&input, Some(a));
    let boundary = (delay() / DISPATCH + 2) * DISPATCH;
    for gs in [boundary, boundary + 211] {
        let to = run(&mut stage(), &input, fade_controls(None, Some(a), gs, fade));
        assert!(
            max_diff(&to, &blend(&dry, &wet, gs, fade)) < 1e-9,
            "to, {gs}"
        );
        let from = run(&mut stage(), &input, fade_controls(Some(a), None, gs, fade));
        assert!(
            max_diff(&from, &blend(&wet, &dry, gs, fade)) < 1e-9,
            "from, {gs}"
        );
    }
}

/// A fade scheduled ahead of the dispatch (`start` beyond its length) leaves the output untouched until
/// it begins, and still gives the incoming chain its full history.
#[test]
fn a_fade_scheduled_ahead_is_exact_from_its_first_sample() {
    let (_, _, a, b) = chains();
    let fade = audigma_dsp::eq_fade_samples(RATE);
    let input = noise(delay() + 8_000, 17);
    let (ya, yb) = (run_static(&input, Some(a)), run_static(&input, Some(b)));
    let gs = (delay() / DISPATCH + 4) * DISPATCH + 40;
    let got = run(&mut stage(), &input, |base| {
        if base < gs + fade {
            EqControls::fading(Some(a), Some(b), gs as i64 - base as i64)
        } else {
            EqControls::current(Some(b))
        }
    });
    assert!(max_diff(&got, &blend(&ya, &yb, gs, fade)) < 1e-9);
}

/// A reset forgets the history and the filters: the run after it equals a fresh stage's.
#[test]
fn reset_returns_the_stage_to_its_start() {
    let (_, _, a, b) = chains();
    let input = noise(delay() + 3_000, 19);
    let mut s = stage();
    let first = run(&mut s, &input, |_| EqControls::current(Some(a)));
    let _ = run(&mut s, &noise(5_000, 23), |_| {
        EqControls::fading(Some(a), Some(b), 100)
    });
    s.reset();
    let again = run(&mut s, &input, |_| EqControls::current(Some(a)));
    assert_eq!(first, again);
}
