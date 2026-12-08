//! Tests of [`ConvolverState`]: borrowed-filter processing and the crossfade.
//!
//! Tolerance: `1e-9` absolute against the direct time-domain sum, as in `tests.rs` (inputs and taps uniform in
//! `[-1, 1]`, a few thousand taps, FFT round-off ~`1e-15` relative). The delay path is exact (`0.0`).
//!
//! The oracle for a crossfade is the per-sample blend of two *independent* full-history outputs: for output
//! index `p`, `(1 - w) y_current[p] + w y_incoming[p]` with `w = clamp((p - start) / len, 0, 1)`, where each
//! `y` is the direct convolution (or the plain delay) of the whole input. It covers the claims that the
//! incoming path needs no ring-up, that a fade may start anywhere relative to block boundaries and call
//! boundaries, and that a promotion changes nothing.

use std::sync::Arc;

use super::*;
use crate::eq::PreampMode;

const RATE: u32 = 44_100;
const B: usize = 512;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }

    fn vec(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.next()).collect()
    }
}

/// `y[n] = sum_k h[k] x[n - k]`, delayed by `delay`, truncated to `x.len()`.
fn direct_delayed(x: &[f64], h: &[f64], delay: usize) -> Vec<f64> {
    (0..x.len())
        .map(|n| {
            let Some(m) = n.checked_sub(delay) else {
                return 0.0;
            };
            (0..h.len().min(m + 1)).map(|k| h[k] * x[m - k]).sum()
        })
        .collect()
}

fn delayed(x: &[f64], delay: usize) -> Vec<f64> {
    (0..x.len())
        .map(|n| n.checked_sub(delay).map_or(0.0, |m| x[m]))
        .collect()
}

fn compile(taps: &[f64]) -> ConvolutionFilter {
    let c = CompiledConvolution::compile(RATE, &[taps], 0, PreampMode::Fixed(0.0)).unwrap();
    Arc::try_unwrap(c.filters.into_iter().next().unwrap())
        .ok()
        .unwrap()
}

/// Blend weight of output index `p` for a fade of `len` samples from `start`.
fn weight(p: usize, start: usize, len: usize) -> f64 {
    if p < start {
        0.0
    } else {
        ((p - start) as f64 / len as f64).min(1.0)
    }
}

fn blend(yc: &[f64], yi: &[f64], start: usize, len: usize) -> Vec<f64> {
    (0..yc.len())
        .map(|p| {
            let w = weight(p, start, len);
            (1.0 - w) * yc[p] + w * yi[p]
        })
        .collect()
}

fn assert_close(a: &[f64], b: &[f64], tol: f64) {
    assert_eq!(a.len(), b.len());
    let (worst_at, worst) = a
        .iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .enumerate()
        .fold((0, 0.0), |m, v| if v.1 > m.1 { v } else { m });
    assert!(
        worst <= tol,
        "max abs error {worst:e} at {worst_at} > {tol:e}"
    );
}

/// Runs `x` through `state` in calls of `sizes` (cycled); `plan` maps the call's first output index to the plan.
fn run<'a>(
    state: &mut ConvolverState,
    x: &[f64],
    sizes: &[usize],
    plan: impl Fn(usize) -> Crossfade<'a>,
) -> Vec<f64> {
    let mut y = vec![0.0; x.len()];
    let (mut pos, mut i) = (0, 0);
    while pos < x.len() {
        let n = sizes[i % sizes.len()].min(x.len() - pos);
        i += 1;
        state.process_fade(
            &plan(pos),
            pos as u64,
            &x[pos..pos + n],
            &mut y[pos..pos + n],
        );
        pos += n;
    }
    y
}

const SIZES: [&[usize]; 4] = [&[B], &[1, 7, 300, 1000, 513], &[4096, 63], &[B - 1, 2]];

struct Fixture {
    x: Vec<f64>,
    ha: Vec<f64>,
    fa: ConvolutionFilter,
    fb: ConvolutionFilter,
    ya: Vec<f64>,
    yb: Vec<f64>,
}

fn fixture(len: usize) -> Fixture {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (x, ha, hb) = (rng.vec(len), rng.vec(3000), rng.vec(2500));
    let ya = direct_delayed(&x, &ha, B);
    let yb = direct_delayed(&x, &hb, B);
    Fixture {
        fa: compile(&ha),
        fb: compile(&hb),
        x,
        ha,
        ya,
        yb,
    }
}

fn path<'a>(f: &'a ConvolutionFilter, id: u64) -> FadePath<'a> {
    FadePath::Filter { filter: f, id }
}

#[test]
fn process_with_matches_direct_convolution_at_every_call_size() {
    let fx = fixture(9000);
    for sizes in SIZES {
        let mut state = ConvolverState::new(B, fx.fa.partitions(), 0);
        let mut y = vec![0.0; fx.x.len()];
        let (mut pos, mut i) = (0, 0);
        while pos < fx.x.len() {
            let n = sizes[i % sizes.len()].min(fx.x.len() - pos);
            i += 1;
            state.process_with(&fx.fa, 1, &fx.x[pos..pos + n], &mut y[pos..pos + n]);
            pos += n;
        }
        assert_close(&y, &fx.ya, 1e-9);
    }
}

#[test]
fn process_with_matches_the_owning_convolver() {
    let fx = fixture(6000);
    let mut state = ConvolverState::new(B, fx.fa.partitions(), 0);
    let mut y = vec![0.0; fx.x.len()];
    state.process_with(&fx.fa, 1, &fx.x, &mut y);
    let mut conv = Convolver::new(Arc::new(compile(&fx.ha)));
    let mut want = vec![0.0; fx.x.len()];
    conv.process(&fx.x, &mut want);
    assert_close(&y, &want, 1e-12);
}

#[test]
fn in_place_matches_out_of_place() {
    let fx = fixture(5000);
    let plan = Crossfade {
        current: path(&fx.fa, 1),
        incoming: Some(Incoming {
            path: path(&fx.fb, 2),
            start: 1200,
            len: 700,
        }),
    };
    let mut a = ConvolverState::new(B, fx.fa.partitions(), 0);
    let mut b = ConvolverState::new(B, fx.fa.partitions(), 0);
    let mut out = vec![0.0; fx.x.len()];
    a.process_fade(&plan, 0, &fx.x, &mut out);
    let mut buf = fx.x.clone();
    b.process_fade_in_place(&plan, 0, &mut buf);
    assert_eq!(out, buf);
}

#[test]
fn replacing_the_filter_with_a_new_id_is_exact_from_the_next_sample() {
    let fx = fixture(8000);
    let switch = 3333;
    let mut state = ConvolverState::new(B, fx.fa.partitions(), 0);
    let mut y = vec![0.0; fx.x.len()];
    for (lo, hi, f, id) in [(0, switch, &fx.fa, 1), (switch, 8000, &fx.fb, 2)] {
        state.process_with(f, id, &fx.x[lo..hi], &mut y[lo..hi]);
    }
    let want: Vec<f64> = (0..8000)
        .map(|p| if p < switch { fx.ya[p] } else { fx.yb[p] })
        .collect();
    assert_close(&y, &want, 1e-9);
}

#[test]
fn crossfade_equals_the_per_sample_blend_of_the_full_history_outputs() {
    let fx = fixture(9000);
    let len = 882;
    // (start, known_at): at a block boundary; inside the block being filled; inside the block whose output is
    // playing (the burst that also needs that block's output); several blocks ahead; not at all ahead
    // (known exactly at the start); start 0; start in the past (the fade is seen half way).
    for (start, known_at) in [
        (2048, 1536),
        (2300, 2100),
        (2300, 2290),
        (5000, 1000),
        (3000, 3000),
        (0, 0),
        (1500, 2000),
    ] {
        for sizes in SIZES {
            let mut state = ConvolverState::new(B, fx.fa.partitions(), 0);
            let y = run(&mut state, &fx.x, sizes, |first| Crossfade {
                current: path(&fx.fa, 1),
                incoming: (first >= known_at).then_some(Incoming {
                    path: path(&fx.fb, 2),
                    start: start as u64,
                    len,
                }),
            });
            // The plan is constant within a call, so the oracle blends by whole calls.
            let want = blend_by_calls(&fx.ya, &fx.yb, sizes, start, len, known_at);
            assert_close(&y, &want, 1e-9);
        }
    }
}

#[test]
fn promotion_after_the_fade_continues_with_the_incoming_filter() {
    let fx = fixture(9000);
    let (start, len) = (1300usize, 882usize);
    for sizes in SIZES {
        let mut state = ConvolverState::new(B, fx.fa.partitions(), 0);
        let y = run(&mut state, &fx.x, sizes, |first| {
            if first >= start + len {
                Crossfade {
                    current: path(&fx.fb, 2),
                    incoming: None,
                }
            } else {
                Crossfade {
                    current: path(&fx.fa, 1),
                    incoming: Some(Incoming {
                        path: path(&fx.fb, 2),
                        start: start as u64,
                        len,
                    }),
                }
            }
        });
        // Calls before `start + len` carry the fade; a call that straddles the end still blends to w = 1
        // and then beyond (clamped), which equals the incoming output.
        let want = blend(&fx.ya, &fx.yb, start, len);
        assert_close(&y, &want, 1e-9);
    }
}

#[test]
fn a_second_fade_can_follow_the_first() {
    let fx = fixture(12000);
    let mut rng = Rng(7);
    let hc = rng.vec(2000);
    let fc = compile(&hc);
    let yc = direct_delayed(&fx.x, &hc, B);
    let (s1, s2, len) = (1000usize, 6000usize, 882usize);
    let mut state = ConvolverState::new(B, fx.fa.partitions(), 0);
    // Calls of 250 samples so that every plan change lands on a call boundary.
    let y = run(&mut state, &fx.x, &[250], |first| {
        if first >= s2 + len {
            Crossfade {
                current: path(&fc, 3),
                incoming: None,
            }
        } else if first >= s2 {
            Crossfade {
                current: path(&fx.fb, 2),
                incoming: Some(Incoming {
                    path: path(&fc, 3),
                    start: s2 as u64,
                    len,
                }),
            }
        } else if first >= s1 + len {
            Crossfade {
                current: path(&fx.fb, 2),
                incoming: None,
            }
        } else {
            Crossfade {
                current: path(&fx.fa, 1),
                incoming: Some(Incoming {
                    path: path(&fx.fb, 2),
                    start: s1 as u64,
                    len,
                }),
            }
        }
    });
    let first = blend(&fx.ya, &fx.yb, s1, len);
    let second = blend(&fx.yb, &yc, s2, len);
    let want: Vec<f64> = (0..fx.x.len())
        .map(|p| if p < s2 { first[p] } else { second[p] })
        .collect();
    assert_close(&y, &want, 1e-9);
}

#[test]
fn delay_path_is_the_input_delayed_exactly() {
    let fx = fixture(6000);
    let delay = 1234;
    let mut state = ConvolverState::new(B, fx.fa.partitions(), delay);
    assert_eq!(state.delay_samples(), delay);
    let y = run(&mut state, &fx.x, &[1, 500, 77, 2000], |_| Crossfade {
        current: FadePath::Delay,
        incoming: None,
    });
    assert_eq!(y, delayed(&fx.x, delay));
}

#[test]
fn fade_from_filter_to_delay_and_back_matches_the_delayed_dry_blend() {
    let fx = fixture(9000);
    let delay = 777;
    let dry = delayed(&fx.x, delay);
    let (start, len) = (2500usize, 882usize);
    for sizes in SIZES {
        // Filter -> Delay.
        let mut state = ConvolverState::new(B, fx.fa.partitions(), delay);
        let y = run(&mut state, &fx.x, sizes, |_| Crossfade {
            current: path(&fx.fa, 1),
            incoming: Some(Incoming {
                path: FadePath::Delay,
                start: start as u64,
                len,
            }),
        });
        assert_close(&y, &blend(&fx.ya, &dry, start, len), 1e-9);

        // Delay -> Filter, from the very first sample (the delay line has no history before it: zeros).
        let mut state = ConvolverState::new(B, fx.fa.partitions(), delay);
        let y = run(&mut state, &fx.x, sizes, |_| Crossfade {
            current: FadePath::Delay,
            incoming: Some(Incoming {
                path: path(&fx.fb, 2),
                start: start as u64,
                len,
            }),
        });
        assert_close(&y, &blend(&dry, &fx.yb, start, len), 1e-9);
    }
}

#[test]
fn a_filter_fade_with_full_length_filters_is_exact_at_p_32() {
    // The linear EQ's own geometry: N = 16383 taps, P = 32 at 44.1 kHz.
    let mut rng = Rng(42);
    let (ha, hb) = (rng.vec(16383), rng.vec(16383));
    let (fa, fb) = (compile(&ha), compile(&hb));
    assert_eq!(fa.partitions(), 32);
    let x = rng.vec(10_000);
    let (ya, yb) = (direct_delayed(&x, &ha, B), direct_delayed(&x, &hb, B));
    let (start, len) = (6100usize, 882usize);
    let mut state = ConvolverState::new(B, 32, 8191 + B);
    let known_at = start - 999;
    let y = run(&mut state, &x, &[1000, 333], |first| Crossfade {
        current: path(&fa, 1),
        incoming: (first >= known_at).then_some(Incoming {
            path: path(&fb, 2),
            start: start as u64,
            len,
        }),
    });
    let want = blend_by_calls(&ya, &yb, &[1000, 333], start, len, known_at);
    assert_close(&y, &want, 1e-9);
}

/// The oracle for a plan that carries the fade in every call whose first index is at least `known_at` and
/// not before: inside a call the plan is constant, so a call straddling `known_at` is blended from its own
/// first sample's point of view (indices before `start` still have weight 0).
fn blend_by_calls(
    ya: &[f64],
    yb: &[f64],
    sizes: &[usize],
    start: usize,
    len: usize,
    known_at: usize,
) -> Vec<f64> {
    let n = ya.len();
    let mut want = vec![0.0; n];
    let (mut pos, mut i) = (0, 0);
    while pos < n {
        let m = sizes[i % sizes.len()].min(n - pos);
        i += 1;
        let fade_present = pos >= known_at;
        for p in pos..pos + m {
            let w = if fade_present {
                weight(p, start, len)
            } else {
                0.0
            };
            want[p] = (1.0 - w) * ya[p] + w * yb[p];
        }
        pos += m;
    }
    want
}

#[test]
fn reset_equals_a_fresh_state() {
    let fx = fixture(5000);
    let plan = |first: usize| Crossfade {
        current: path(&fx.fa, 1),
        incoming: (first >= 700).then_some(Incoming {
            path: path(&fx.fb, 2),
            start: 1500,
            len: 400,
        }),
    };
    let mut used = ConvolverState::new(B, fx.fa.partitions(), 300);
    let noise = Rng(5).vec(4321);
    run(&mut used, &noise, &[512, 100], plan);
    used.reset();
    let a = run(&mut used, &fx.x, &[512, 100], plan);
    let mut fresh = ConvolverState::new(B, fx.fa.partitions(), 300);
    let b = run(&mut fresh, &fx.x, &[512, 100], plan);
    assert_eq!(a, b);
}

#[test]
fn state_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<ConvolverState>();
}
