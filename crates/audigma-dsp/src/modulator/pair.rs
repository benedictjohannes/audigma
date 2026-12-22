//! Two channels of one order in one vector: the kernel behind [`super::Modulator::process_pair_bytes`].
//!
//! A CRFB loop is serial, so vectors cannot speed up one channel, but two channels with equal
//! coefficients are independent and fill the two lanes of an `f64x2`. Each lane computes exactly
//! what [`GenericCrfbModulator::process_tile_bytes`] computes:
//!
//! - The overload flags of a byte's 8 steps are collected and tested once. When they trip (rare),
//!   the byte is replayed from its start state with the per-step test.
//! - Dither is made [`DITHER_CHUNK_BYTES`] ahead of the loop, which is faster than drawing it
//!   inside it.
//! - [`OverloadPolicy::Error`] is left to the one-channel loop: when such a lane trips, both
//!   channels go back to the start of that byte and each finishes its tile alone.

use super::lane::{Lane, Simd, fill_dither};
use super::{
    CrfbCore, CrfbCore5, CrfbCore7, DITHER_CHUNK_BYTES, GenericCrfbModulator, ModulatorError,
    STABILITY_THRESHOLD, TpdfDither,
};
use crate::config::OverloadPolicy;
use crate::defaults::DSD_IDLE_BYTE;

/// The coefficients the loop uses; `g[2]` is zero and unused at 5th order.
pub(super) struct LoopCoeffs<const N: usize> {
    g: [f64; 3],
    gamma: [f64; N],
    b1: f64,
}

impl<const N: usize> LoopCoeffs<N> {
    fn same_bits(&self, other: &Self) -> bool {
        let bits = |c: &Self| {
            (
                c.g.map(f64::to_bits),
                c.gamma.map(f64::to_bits),
                c.b1.to_bits(),
            )
        };
        bits(self) == bits(other)
    }
}

/// [`LoopCoeffs`] and the overload threshold in both lanes.
pub(super) struct Broadcast<L: Lane, const N: usize> {
    g: [L::V; 3],
    gamma: [L::V; N],
    b1: L::V,
    limit: L::V,
}

impl<L: Lane, const N: usize> Broadcast<L, N> {
    #[inline(always)]
    fn new(c: &LoopCoeffs<N>) -> Self {
        Self {
            g: c.g.map(|x| L::load(&[x; 2])),
            // `step` applies `gamma` through `copysign`, which ignores its sign.
            gamma: c.gamma.map(|x| L::load(&[x.abs(); 2])),
            b1: L::load(&[c.b1; 2]),
            limit: L::load(&[STABILITY_THRESHOLD; 2]),
        }
    }
}

/// The orders with a pair kernel.
pub(super) trait PairCore<const N: usize>: CrfbCore<State = [f64; N]> {
    fn loop_coeffs(c: &Self::Coeffs) -> LoopCoeffs<N>;

    /// [`CrfbCore::step`] without the overload test, same operation order in every lane.
    fn step_lanes<L: Lane>(c: &Broadcast<L, N>, s: &[L::V; N], u: L::V, v: L::V) -> [L::V; N];
}

impl PairCore<5> for CrfbCore5 {
    fn loop_coeffs(c: &Self::Coeffs) -> LoopCoeffs<5> {
        LoopCoeffs {
            g: [c.g1, c.g2, 0.0],
            gamma: c.gamma,
            b1: c.b1,
        }
    }

    #[inline(always)]
    fn step_lanes<L: Lane>(c: &Broadcast<L, 5>, s: &[L::V; 5], u: L::V, v: L::V) -> [L::V; 5] {
        let w0 = L::sub(L::add(s[0], L::mul(c.b1, u)), L::mul(c.g[0], s[1]));
        let w2 = L::sub(s[2], L::mul(c.g[1], s[3]));
        let t01 = L::add(w0, s[1]);
        let t23 = L::add(w2, s[3]);
        let p3 = L::add(t01, t23);
        let x1 = L::sub(w0, L::signed(c.gamma[0], v));
        let x2 = L::sub(t01, L::signed(c.gamma[1], v));
        let x3 = L::sub(L::add(t01, w2), L::signed(c.gamma[2], v));
        let x4 = L::sub(p3, L::signed(c.gamma[3], v));
        let x5 = L::sub(L::add(p3, s[4]), L::signed(c.gamma[4], v));
        [x1, x2, x3, x4, x5]
    }
}

impl PairCore<7> for CrfbCore7 {
    fn loop_coeffs(c: &Self::Coeffs) -> LoopCoeffs<7> {
        LoopCoeffs {
            g: [c.g1, c.g2, c.g3],
            gamma: c.gamma,
            b1: c.b1,
        }
    }

    #[inline(always)]
    fn step_lanes<L: Lane>(c: &Broadcast<L, 7>, s: &[L::V; 7], u: L::V, v: L::V) -> [L::V; 7] {
        let w0 = L::sub(L::add(s[0], L::mul(c.b1, u)), L::mul(c.g[0], s[1]));
        let w2 = L::sub(s[2], L::mul(c.g[1], s[3]));
        let w4 = L::sub(s[4], L::mul(c.g[2], s[5]));
        let t01 = L::add(w0, s[1]);
        let t23 = L::add(w2, s[3]);
        let t45 = L::add(w4, s[5]);
        let t456 = L::add(t45, s[6]);
        let p3 = L::add(t01, t23);
        let x1 = L::sub(w0, L::signed(c.gamma[0], v));
        let x2 = L::sub(t01, L::signed(c.gamma[1], v));
        let x3 = L::sub(L::add(t01, w2), L::signed(c.gamma[2], v));
        let x4 = L::sub(p3, L::signed(c.gamma[3], v));
        let x5 = L::sub(L::add(p3, w4), L::signed(c.gamma[4], v));
        let x6 = L::sub(L::add(p3, t45), L::signed(c.gamma[5], v));
        let x7 = L::sub(L::add(p3, t456), L::signed(c.gamma[6], v));
        [x1, x2, x3, x4, x5, x6, x7]
    }
}

/// Runs the two channels in one vector when that is exact and both calls would succeed their
/// argument checks; otherwise one after the other.
pub(super) fn process<C: PairCore<N>, const N: usize>(
    [a, b]: [&mut GenericCrfbModulator<C>; 2],
    [input_a, input_b]: [&[f64]; 2],
    [out_a, out_b]: [&mut [u8]; 2],
) -> [Result<(), ModulatorError>; 2] {
    let coeffs = C::loop_coeffs(&a.coeffs);
    let bytes = input_a.len() / 8;
    let pairable = coeffs.same_bits(&C::loop_coeffs(&b.coeffs))
        && a.dither.is_some() == b.dither.is_some()
        && input_a.len() == input_b.len()
        && input_a.len().is_multiple_of(8)
        && out_a.len() >= bytes
        && out_b.len() >= bytes;
    if !pairable {
        return [
            a.process_tile_bytes(input_a, out_a),
            b.process_tile_bytes(input_b, out_b),
        ];
    }
    run::<Simd, C, N>(
        [a, b],
        &coeffs,
        [input_a.as_chunks().0, input_b.as_chunks().0],
        [&mut out_a[..bytes], &mut out_b[..bytes]],
    )
}

/// Runs the 8 steps of one output byte and returns the new state, the inverted bits per lane and
/// the lanes that overloaded.
///
/// `CHECKED` tests every step and resets an overloaded lane at once, as the one-channel loop does
/// under [`OverloadPolicy::MuteRecover`]. Otherwise the flags are only collected, and the state of a
/// flagged lane is meaningless.
#[inline(always)]
fn byte<L: Lane, C: PairCore<N>, const N: usize, const CHECKED: bool>(
    c: &Broadcast<L, N>,
    mut s: [L::V; N],
    [input_a, input_b]: [&[f64; 8]; 2],
    dither: &[[f64; 2]; 8],
    overloads: &mut [u64; 2],
) -> ([L::V; N], L::I, u32) {
    let (mut bits, mut flags, mut hit) = (L::zero(), L::zero(), 0);
    for j in 0..8 {
        // Zero without dither: the `+ 0.0` is part of the one-channel result (`-0.0` integrator).
        let y = L::add(s[N - 1], L::load(&dither[j]));
        bits = L::push_sign(bits, y);
        s = C::step_lanes::<L>(c, &s, L::gather(&input_a[j], &input_b[j]), y);
        if CHECKED {
            flags = L::zero();
        }
        for x in s {
            flags = L::flag(flags, x, c.limit);
        }
        if CHECKED {
            let now = L::flagged(flags);
            if now != 0 {
                hit |= now;
                reset_lanes::<L, N>(&mut s, now, overloads);
            }
        }
    }
    if !CHECKED {
        hit = L::flagged(flags);
    }
    (s, bits, hit)
}

#[cold]
#[inline(never)]
fn reset_lanes<L: Lane, const N: usize>(s: &mut [L::V; N], lanes: u32, overloads: &mut [u64; 2]) {
    for (lane, count) in overloads.iter_mut().enumerate() {
        *count += u64::from(lanes >> lane & 1);
    }
    for v in s {
        let mut x = L::to(*v);
        for (lane, x) in x.iter_mut().enumerate() {
            if lanes >> lane & 1 != 0 {
                *x = 0.0;
            }
        }
        *v = L::load(&x);
    }
}

/// [`byte`] with the per-step test, for a byte whose flags tripped.
#[cold]
#[inline(never)]
fn replay<L: Lane, C: PairCore<N>, const N: usize>(
    c: &Broadcast<L, N>,
    s: [L::V; N],
    input: [&[f64; 8]; 2],
    dither: &[[f64; 2]; 8],
    overloads: &mut [u64; 2],
) -> ([L::V; N], L::I, u32) {
    byte::<L, C, N, true>(c, s, input, dither, overloads)
}

/// Where the vector loop stopped for a lane under [`OverloadPolicy::Error`].
struct Stop<L: Lane, const N: usize> {
    /// Output bytes finished in both channels.
    done: usize,
    /// Integrators at the start of the next byte.
    state: [L::V; N],
    /// Dither generators at the start of the current chunk.
    chunk_dither: Option<[TpdfDither; 2]>,
    overloads: [u64; 2],
}

/// The vector loop. Both modulators have the coefficients `coeffs` and both or neither have dither;
/// the inputs (in bytes of 8 steps) and outputs all have the same length.
#[inline(never)]
fn run<L: Lane, C: PairCore<N>, const N: usize>(
    pair: [&mut GenericCrfbModulator<C>; 2],
    coeffs: &LoopCoeffs<N>,
    input: [&[[f64; 8]]; 2],
    [out_a, out_b]: [&mut [u8]; 2],
) -> [Result<(), ModulatorError>; 2] {
    let [a, b] = pair;
    let c = Broadcast::<L, N>::new(coeffs);
    let error_lanes = u32::from(a.overload_policy == OverloadPolicy::Error)
        | u32::from(b.overload_policy == OverloadPolicy::Error) << 1;
    let mut state: [L::V; N] = std::array::from_fn(|k| L::load(&[a.state[k], b.state[k]]));
    let mut dither = match (&a.dither, &b.dither) {
        (Some(a), Some(b)) => Some([a.clone(), b.clone()]),
        _ => None,
    };
    let mut overloads = [a.overload_count, b.overload_count];
    // Stays zero without dither.
    let mut chunk = [[0.0; 2]; 8 * DITHER_CHUNK_BYTES];
    let mut stop = None;

    'tile: for (index, (chunk_a, chunk_b)) in out_a
        .chunks_mut(DITHER_CHUNK_BYTES)
        .zip(out_b.chunks_mut(DITHER_CHUNK_BYTES))
        .enumerate()
    {
        let first = index * DITHER_CHUNK_BYTES;
        let chunk_dither = dither.clone();
        if let Some(dither) = &mut dither {
            fill_dither(dither, &mut chunk[..8 * chunk_a.len()]);
        }
        let samples = chunk.as_chunks::<8>().0;
        let bytes = chunk_a.iter_mut().zip(chunk_b).zip(samples);
        for (i, ((byte_a, byte_b), samples)) in bytes.enumerate() {
            let done = first + i;
            let u = [&input[0][done], &input[1][done]];
            let (mut next, mut bits, mut hit) =
                byte::<L, C, N, false>(&c, state, u, samples, &mut overloads);
            if hit != 0 {
                if hit & error_lanes != 0 {
                    stop = Some(Stop::<L, N> {
                        done,
                        state,
                        chunk_dither,
                        overloads,
                    });
                    break 'tile;
                }
                (next, bits, hit) = replay::<L, C, N>(&c, state, u, samples, &mut overloads);
            }
            state = next;
            let bits = L::ito(bits).map(|bits| !(bits as u8));
            *byte_a = if hit & 1 != 0 { DSD_IDLE_BYTE } else { bits[0] };
            *byte_b = if hit & 2 != 0 { DSD_IDLE_BYTE } else { bits[1] };
        }
    }

    match stop {
        Some(stop) => finish_alone([a, b], stop, input, [out_a, out_b]),
        None => {
            store::<L, C, N>([a, b], state, dither, overloads);
            [Ok(()), Ok(())]
        }
    }
}

fn store<L: Lane, C: PairCore<N>, const N: usize>(
    pair: [&mut GenericCrfbModulator<C>; 2],
    state: [L::V; N],
    dither: Option<[TpdfDither; 2]>,
    overloads: [u64; 2],
) {
    let state = state.map(L::to);
    for (lane, m) in pair.into_iter().enumerate() {
        m.state = std::array::from_fn(|k| state[k][lane]);
        m.dither = dither.as_ref().map(|d| d[lane].clone());
        m.overload_count = overloads[lane];
    }
}

/// Puts both modulators at the start of the byte that stopped the vector loop and lets the
/// one-channel loop finish each tile, so that a failing channel ends exactly as it does alone and
/// the other one is not affected.
#[cold]
#[inline(never)]
fn finish_alone<L: Lane, C: PairCore<N>, const N: usize>(
    [a, b]: [&mut GenericCrfbModulator<C>; 2],
    stop: Stop<L, N>,
    [input_a, input_b]: [&[[f64; 8]]; 2],
    [out_a, out_b]: [&mut [u8]; 2],
) -> [Result<(), ModulatorError>; 2] {
    let done = stop.done;
    let mut dither = stop.chunk_dither;
    if let Some(dither) = &mut dither {
        // The generators ran ahead to the end of the chunk: draw again up to the current byte.
        for _ in 0..8 * (done % DITHER_CHUNK_BYTES) {
            for d in dither.iter_mut() {
                d.next_sample();
            }
        }
    }
    store::<L, C, N>([&mut *a, &mut *b], stop.state, dither, stop.overloads);
    [
        a.process_tile_bytes(input_a[done..].as_flattened(), &mut out_a[done..]),
        b.process_tile_bytes(input_b[done..].as_flattened(), &mut out_b[done..]),
    ]
}
