//! The two-lane (`f64x2` / `u64x2`) operations of the pair kernel, on the baseline vector set of the
//! target (SSE2, NEON), and the pair's dither maker.
//!
//! Only plain IEEE operations (no FMA), so every lane computes exactly the scalar result.

/// One `f64` or `u64` per channel.
pub(super) trait Lane {
    /// `f64` lanes.
    type V: Copy;
    /// `u64` lanes.
    type I: Copy;

    fn gather(a: &f64, b: &f64) -> Self::V;
    fn load(a: &[f64; 2]) -> Self::V;
    fn to(v: Self::V) -> [f64; 2];
    fn add(a: Self::V, b: Self::V) -> Self::V;
    fn sub(a: Self::V, b: Self::V) -> Self::V;
    fn mul(a: Self::V, b: Self::V) -> Self::V;
    /// `copysign(g, v)` for `g` with a clear sign bit.
    fn signed(g: Self::V, v: Self::V) -> Self::V;

    fn zero() -> Self::I;
    fn ito(v: Self::I) -> [u64; 2];
    /// `flags | !(|x| <= t)` per lane (all ones when exceeded or NaN), for `t >= 0`.
    fn flag(flags: Self::I, x: Self::V, t: Self::V) -> Self::I;
    /// Bit `l` set when lane `l` is flagged.
    fn flagged(flags: Self::I) -> u32;
    /// `(acc << 1) | sign(y)` per lane.
    fn push_sign(acc: Self::I, y: Self::V) -> Self::I;
}

#[cfg(target_arch = "x86_64")]
pub(super) use x86::{Sse2 as Simd, fill_dither};

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::super::{DITHER_GOLDEN, DITHER_MUL, DITHER_U32_INV, TpdfDither};
    use super::Lane;
    use std::arch::x86_64::*;

    /// Wraps an intrinsic that only touches registers.
    macro_rules! sse2 {
        ($e:expr) => {
            // SAFETY: SSE2 is part of the x86-64 baseline and the intrinsics wrapped here access no
            // memory.
            unsafe { $e }
        };
    }

    pub(in super::super) struct Sse2;

    impl Lane for Sse2 {
        type V = __m128d;
        type I = __m128i;

        #[inline(always)]
        fn gather(a: &f64, b: &f64) -> __m128d {
            sse2!(_mm_set_pd(*b, *a))
        }
        #[inline(always)]
        fn load(a: &[f64; 2]) -> __m128d {
            // SAFETY: SSE2 is baseline; `a` is readable for the 16 bytes of the unaligned load.
            unsafe { _mm_loadu_pd(a.as_ptr()) }
        }
        #[inline(always)]
        fn to(v: __m128d) -> [f64; 2] {
            let mut a = [0.0; 2];
            // SAFETY: SSE2 is baseline; `a` is writable for the 16 bytes of the unaligned store.
            unsafe { _mm_storeu_pd(a.as_mut_ptr(), v) };
            a
        }
        #[inline(always)]
        fn add(a: __m128d, b: __m128d) -> __m128d {
            sse2!(_mm_add_pd(a, b))
        }
        #[inline(always)]
        fn sub(a: __m128d, b: __m128d) -> __m128d {
            sse2!(_mm_sub_pd(a, b))
        }
        #[inline(always)]
        fn mul(a: __m128d, b: __m128d) -> __m128d {
            sse2!(_mm_mul_pd(a, b))
        }
        #[inline(always)]
        fn signed(g: __m128d, v: __m128d) -> __m128d {
            sse2!(_mm_or_pd(g, _mm_and_pd(v, _mm_set1_pd(-0.0))))
        }
        #[inline(always)]
        fn zero() -> __m128i {
            sse2!(_mm_setzero_si128())
        }
        #[inline(always)]
        fn ito(v: __m128i) -> [u64; 2] {
            let mut a = [0; 2];
            // SAFETY: SSE2 is baseline; `a` is writable for the 16 bytes of the unaligned store.
            unsafe { _mm_storeu_si128(a.as_mut_ptr().cast(), v) };
            a
        }
        #[inline(always)]
        fn flag(flags: __m128i, x: __m128d, t: __m128d) -> __m128i {
            sse2!({
                let magnitude = _mm_andnot_pd(_mm_set1_pd(-0.0), x);
                _mm_or_si128(flags, _mm_castpd_si128(_mm_cmpnle_pd(magnitude, t)))
            })
        }
        #[inline(always)]
        fn flagged(flags: __m128i) -> u32 {
            sse2!(_mm_movemask_pd(_mm_castsi128_pd(flags))) as u32
        }
        #[inline(always)]
        fn push_sign(acc: __m128i, y: __m128d) -> __m128i {
            sse2!({
                let sign = _mm_srli_epi64::<63>(_mm_castpd_si128(y));
                _mm_or_si128(_mm_add_epi64(acc, acc), sign)
            })
        }
    }

    /// One xorshift64 state advance per lane.
    #[inline(always)]
    fn xorshift(x: __m128i) -> __m128i {
        sse2!({
            let x = _mm_xor_si128(x, _mm_srli_epi64::<12>(x));
            let x = _mm_xor_si128(x, _mm_slli_epi64::<25>(x));
            _mm_xor_si128(x, _mm_srli_epi64::<27>(x))
        })
    }

    /// `(x * DITHER_MUL) >> 32` of the wrapping 64-bit product. Only bits 32..63 are used, so
    /// 32x32 -> 64 multiplies suffice, exactly: hi(lo*lo') + hi*lo' + lo*hi' (mod 2^32).
    #[inline(always)]
    fn mul_hi(x: __m128i) -> __m128i {
        sse2!({
            let c_lo = _mm_set1_epi64x((DITHER_MUL & 0xffff_ffff) as i64);
            let c_hi = _mm_set1_epi64x((DITHER_MUL >> 32) as i64);
            let low = _mm_srli_epi64::<32>(_mm_mul_epu32(x, c_lo));
            let cross = _mm_add_epi64(
                _mm_mul_epu32(_mm_srli_epi64::<32>(x), c_lo),
                _mm_mul_epu32(x, c_hi),
            );
            _mm_and_si128(_mm_add_epi64(low, cross), _mm_set1_epi64x(0xffff_ffff))
        })
    }

    /// [`TpdfDither::next_sample`] of both channels in one vector, `out.len()` samples each.
    ///
    /// On x86-64 this is faster than two scalar generators; the samples are the same.
    #[inline(always)]
    pub(in super::super) fn fill_dither(dither: &mut [TpdfDither; 2], out: &mut [[f64; 2]]) {
        let [a, b] = dither;
        let mut state = sse2!(_mm_set_epi64x(b.state as i64, a.state as i64));
        let golden = sse2!(_mm_set1_epi64x(DITHER_GOLDEN as i64));
        let inv = sse2!(_mm_set1_pd(DITHER_U32_INV));
        let one = sse2!(_mm_set1_pd(1.0));
        let amplitude = sse2!(_mm_set_pd(b.amplitude, a.amplitude));
        // `u64 -> f64` via the 2^52 bias (no packed conversion in SSE2); exact below 2^52.
        let bias = sse2!(_mm_set1_pd(4_503_599_627_370_496.0));
        for sample in out {
            state = xorshift(state);
            let next = xorshift(sse2!(_mm_add_epi64(state, golden)));
            let sum = sse2!(_mm_add_epi64(mul_hi(state), mul_hi(next)));
            let sum = sse2!(_mm_sub_pd(_mm_or_pd(_mm_castsi128_pd(sum), bias), bias));
            let value = sse2!(_mm_mul_pd(_mm_sub_pd(_mm_mul_pd(sum, inv), one), amplitude));
            // SAFETY: SSE2 is baseline; `sample` is writable for the 16 bytes of the unaligned store.
            unsafe { _mm_storeu_pd(sample.as_mut_ptr(), value) };
        }
        let mut states = [0; 2];
        // SAFETY: SSE2 is baseline; `states` is writable for the 16 bytes of the unaligned store.
        unsafe { _mm_storeu_si128(states.as_mut_ptr().cast(), state) };
        [a.state, b.state] = states;
    }
}

#[cfg(target_arch = "aarch64")]
pub(super) use arm::{Neon as Simd, fill_dither};

#[cfg(target_arch = "aarch64")]
mod arm {
    use super::super::TpdfDither;
    use super::Lane;
    use std::arch::aarch64::*;

    /// Wraps an intrinsic that only touches registers.
    macro_rules! neon {
        ($e:expr) => {
            // SAFETY: NEON is part of the aarch64 baseline and the intrinsics wrapped here access no
            // memory.
            unsafe { $e }
        };
    }

    pub(in super::super) struct Neon;

    impl Lane for Neon {
        type V = float64x2_t;
        type I = uint64x2_t;

        #[inline(always)]
        fn gather(a: &f64, b: &f64) -> float64x2_t {
            // SAFETY: NEON is baseline; each reference is readable for the one `f64` loaded from it.
            unsafe { vcombine_f64(vld1_f64(a), vld1_f64(b)) }
        }
        #[inline(always)]
        fn load(a: &[f64; 2]) -> float64x2_t {
            // SAFETY: NEON is baseline; `a` is readable for the two `f64` loaded.
            unsafe { vld1q_f64(a.as_ptr()) }
        }
        #[inline(always)]
        fn to(v: float64x2_t) -> [f64; 2] {
            let mut a = [0.0; 2];
            // SAFETY: NEON is baseline; `a` is writable for the two `f64` stored.
            unsafe { vst1q_f64(a.as_mut_ptr(), v) };
            a
        }
        #[inline(always)]
        fn add(a: float64x2_t, b: float64x2_t) -> float64x2_t {
            neon!(vaddq_f64(a, b))
        }
        #[inline(always)]
        fn sub(a: float64x2_t, b: float64x2_t) -> float64x2_t {
            neon!(vsubq_f64(a, b))
        }
        #[inline(always)]
        fn mul(a: float64x2_t, b: float64x2_t) -> float64x2_t {
            neon!(vmulq_f64(a, b))
        }
        #[inline(always)]
        fn signed(g: float64x2_t, v: float64x2_t) -> float64x2_t {
            neon!(vbslq_f64(vdupq_n_u64(1 << 63), v, g))
        }
        #[inline(always)]
        fn zero() -> uint64x2_t {
            neon!(vdupq_n_u64(0))
        }
        #[inline(always)]
        fn ito(v: uint64x2_t) -> [u64; 2] {
            let mut a = [0; 2];
            // SAFETY: NEON is baseline; `a` is writable for the two `u64` stored.
            unsafe { vst1q_u64(a.as_mut_ptr(), v) };
            a
        }
        #[inline(always)]
        fn flag(flags: uint64x2_t, x: float64x2_t, t: float64x2_t) -> uint64x2_t {
            // OR-NOT of the absolute compare `|x| <= |t|`.
            neon!(vornq_u64(flags, vcaleq_f64(x, t)))
        }
        #[inline(always)]
        fn flagged(flags: uint64x2_t) -> u32 {
            // Lanes are all ones or zero: narrow to 32 bits each and test once in a GPR.
            let n = neon!(vget_lane_u64::<0>(vreinterpret_u64_u32(vmovn_u64(flags))));
            if n == 0 {
                0
            } else {
                (n & 1) as u32 | ((n >> 32) as u32 & 1) << 1
            }
        }
        #[inline(always)]
        fn push_sign(acc: uint64x2_t, y: float64x2_t) -> uint64x2_t {
            neon!(vsraq_n_u64::<63>(
                vaddq_u64(acc, acc),
                vreinterpretq_u64_f64(y)
            ))
        }
    }

    /// `out.len()` samples of both channels.
    ///
    /// Scalar on purpose: NEON has no 64-bit multiply, and on Cortex-A73 class cores the vector
    /// form of the generator is slower than two scalar ones. Alternating the two generators was
    /// also measured faster there than a pass per channel with strided writes.
    #[inline(always)]
    pub(in super::super) fn fill_dither(dither: &mut [TpdfDither; 2], out: &mut [[f64; 2]]) {
        let [mut a, mut b] = dither.clone();
        for sample in out {
            *sample = [a.next_sample(), b.next_sample()];
        }
        *dither = [a, b];
    }
}
