//! Matched second-order design and its SVF realisation.
//!
//! # Fidelity target
//!
//! A section reproduces the *analog prototype's* magnitude ([`EqFilter::prototype_magnitude`]) at every
//! running rate, not a bilinear-transform approximation of it. The stage runs at the cascade input rate,
//! which is the source rate for same-family PCM, so with the bilinear transform the same preset would
//! sound different above ~10 kHz on a 44.1 kHz FLAC than on a DSF (the bilinear transform compresses the
//! whole analog axis into `0..fs/2`). Near the source Nyquist this deliberately differs from APO, which
//! uses the bilinear transform at the source rate.
//!
//! # Matched design
//!
//! - **Poles** are the analog poles mapped by `z = e^{sT}` (impulse invariance of the pole pair; two real
//!   poles for `Q < 0.5`). Their position and damping are exact, which is what a resonance needs. Two
//!   exceptions follow below (cut orientation, a real pole above Nyquist).
//! - **Numerator** (the zeros) is chosen so the magnitude matches the analog prototype. The squared
//!   numerator magnitude is linear in three coefficients (Vicanek, *Matched Second Order Digital Filters*,
//!   2016, fits them at DC, `f_c` and Nyquist). Here they are written in the SVF's own analog-equivalent
//!   domain (below): `|N(j t)|^2 = c0^2 + (c1^2 - 2 c0 c2) t^2 + c2^2 t^4`, `t` the warped frequency.
//!   Per type:
//!   - `peaking`, shelves, `low-pass`: `c0` matches DC exactly (unity, or the low shelf's gain); the two
//!     remaining coefficients minimise the squared relative error of `|H|^2` (≈ the dB error) by linear
//!     least squares on a log grid, 10 Hz to 20 kHz at weight 1 plus 20 kHz to Nyquist at weight 0.01,
//!     densified around the pole and zero frequencies. Three fixed points are not enough: the shelves'
//!     zeros sit an octave or more from `f_c`, and with DC and Nyquist both pinned their dip lands in the
//!     wrong place at high `Q` (a 10 kHz, `Q` 20 shelf at 384 kHz erred by 3 dB in band). The low ultrasonic
//!     weight gives the audible band priority where the two conflict (a 20 kHz peak at 88.2 kHz: 0.09 dB
//!     in band against 0.16 dB at weight 0.1), while the ultrasonic part stays in the fit so a high
//!     shelf's plateau above 20 kHz still follows the prototype (auto-preamp sees it).
//!   - `high-pass`: a double zero at DC (`c0 = c1 = 0`, the analog zeros at `s = 0` matched like the
//!     poles), so the stopband keeps its 12 dB/octave slope; the gain `c2` by the same least squares.
//!   - `notch`: zeros exactly on the unit circle at `f_c` (an infinitely deep notch at the right
//!     frequency), gain normalised at DC.
//!   - `all-pass`: numerator = reversed denominator, so `|H| = 1` exactly and the phase follows the poles.
//! - **Cut orientation.** A cut `peaking`, a cut `low-shelf` and a boost `high-shelf` are realised as the
//!   reciprocal of the mirrored section (gain negated). The RBJ forms satisfy `H(-g) = 1/H(g)` for these
//!   types, so this is the same prototype; it keeps the matched pole pair on the root pair that needs it:
//!   the sharper pair for `peaking` (a cut's narrow dip is placed exactly), the lower-frequency pair for
//!   the shelves. A boost high shelf has its analog poles at `f_c sqrt(A)`, which can lie above Nyquist
//!   (a 15 kHz +12 dB shelf at 44.1 kHz: 21.2 kHz; at +20 dB: 26.7 kHz), where `z = e^{sT}` aliases a
//!   resonance into the band (a 15 kHz, `Q` 20, -12 dB low shelf at 44.1 kHz erred by 58 dB). Oriented
//!   this way every matched pole pair lies at or below `f_c <= 0.45 fs`, and a boost and the equal cut
//!   cancel exactly.
//! - **Fitted real pole above Nyquist.** An overdamped pair (`Q < 0.5` of the designed orientation) has a
//!   real pole at `w0 (zeta + sqrt(zeta^2 - 1))`, which for low `Q` and a high `f_c` lies above Nyquist
//!   (`Q` 0.3 at 20 kHz: ~60 kHz). `z = e^{sT}` maps it close to `z = 0`, where it shapes nothing, and
//!   with the zeros fixed (`high-pass`, `notch`) nothing is left to correct the band below Nyquist, where
//!   the fixed zeros droop against the prototype (a double zero at DC follows `2 sin(wT/2)`, not `wT`).
//!   So such a pole is not matched: its digital position is a free real pole in `[-0.98, 0.98]`, chosen (scan, then
//!   golden section) to minimise the same weighted least-squares error as the numerator fit, with the
//!   numerator refitted for every candidate (the high-pass gain; nothing for the notch, whose DC gain
//!   stays exactly 1). It settles on the negative real axis, rising towards Nyquist. The lower real pole
//!   stays matched. A 20 kHz `Q` 0.1 notch at 88.2 kHz went from 0.87 dB to under 0.1 dB in band. The
//!   rule applies to every type except `all-pass`, whose magnitude is exactly 1 for any pole.
//! - **Safety floors.** Shelves and `peaking` keep `c2 >= 0.5 |H_proto(fs/2)|` and a zero damping of at least
//!   half the prototype's (capped at 1): the fitted zeros become poles in the reciprocal orientation, and an
//!   unconstrained fit near Nyquist at 44.1/48 kHz can put them on the unit circle.
//!
//! The measured error of every type against `scipy.signal.freqs` of the prototype, per rate and band, is in
//! `docs/measurements/equalizer.md` (`tools/measure`, family `equalizer`).
//!
//! # SVF realisation
//!
//! The section runs as a Simper/Cytomic state-variable filter (trapezoidal integration), not a direct-form
//! biquad:
//! - its states are integrator outputs, so with poles near `z = 1` (a 20 Hz `Q` 20 section at 384 kHz)
//!   the coefficients stay well scaled (`a3 = g^2 a1`) where a direct form's `1 + a1 + a2` cancels to
//!   ~`w^2`;
//! - coefficient changes are well behaved (no state rescaling), which a continuously retuned section
//!   (loudness) needs.
//!
//! Trapezoidal integration is the bilinear transform, so the SVF realises exactly the analog biquad that is
//! the inverse bilinear transform of the matched digital biquad: `D(v) = v^2 + K v + 1` with
//! `v = (1 - z^-1) / (G (1 + z^-1))`, `G^2 = (1 + a1 + a2) / (1 - a1 + a2)`,
//! `K = 2 (1 - a2) / sqrt((1 + a1 + a2)(1 - a1 + a2))`, and the numerator through the mixing coefficients
//! `y = m0 v0 + m1 v1 + m2 v2` (input, band-pass, low-pass), i.e. `N(v) = m0 v^2 + (m0 K + m1) v + m0 + m2`.
//! The sums `1 ± a1 + a2` and `1 - a2` are computed from the pole radius and angle with `expm1`, never by
//! cancellation, so the realisation is exact up to rounding (unit test against the direct form).

use std::f64::consts::PI;

use super::{EqFilter, EqFilterType, Prototype};
use crate::rates::PcmRateHz;

/// Lowest frequency of the numerator fit grid (the lowest accepted `freq_hz`).
const FIT_MIN_HZ: f64 = super::EQ_FREQ_MIN_HZ;
/// Upper edge of the audible band the fit gives full weight.
const FIT_BAND_HZ: f64 = crate::rates::DEFAULT_AUDIO_BASEBAND_HZ;
/// Log-spaced fit points from [`FIT_MIN_HZ`] to the band edge (or Nyquist when lower).
const FIT_BAND_POINTS: usize = 192;
/// Log-spaced fit points from the band edge to Nyquist.
const FIT_ULTRASONIC_POINTS: usize = 64;
/// Weight of a fit point above the band edge relative to one inside it.
const FIT_ULTRASONIC_WEIGHT: f64 = 0.01;
/// Extra fit points around each pole and zero frequency (±2 bandwidths, at most ±2 octaves).
const FIT_REFINE_POINTS: usize = 17;
/// Floors of the fitted numerator, as a fraction of the prototype's Nyquist gain and zero damping.
const FIT_FLOOR_FRACTION: f64 = 0.5;
/// A notch's fit ignores grid points where the prototype is below -60 dB (its null).
const NOTCH_FIT_FLOOR_SQ: f64 = 1e-6;
/// Range of a fitted real pole (stays strictly inside the unit circle).
const POLE_FIT_LIMIT: f64 = 0.98;
/// Coarse scan points of a fitted real pole over `[-POLE_FIT_LIMIT, POLE_FIT_LIMIT]`.
const POLE_FIT_SCAN: usize = 99;
/// Golden-section iterations refining it (the bracket shrinks to 0.618^60 of one scan step).
const POLE_FIT_ITERATIONS: usize = 60;

/// Integrator state of one [`SvfSection`]. Owned by the caller (the engine's stage keeps one per section
/// per channel); zero is silence.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SvfState {
    ic1: f64,
    ic2: f64,
}

impl SvfState {
    /// Silence.
    pub const ZERO: Self = Self { ic1: 0.0, ic2: 0.0 };

    /// Returns the state to silence.
    pub fn reset(&mut self) {
        *self = Self::ZERO;
    }
}

/// One realised EQ section: a Simper SVF with mixing coefficients (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvfSection {
    /// Warped corner `G` and damping `K` of the denominator `v^2 + K v + 1`.
    g: f64,
    k: f64,
    m0: f64,
    m1: f64,
    m2: f64,
    a1: f64,
    a2: f64,
    a3: f64,
}

/// A direct-form biquad `(b0 + b1 z^-1 + b2 z^-2) / (1 + a1 z^-1 + a2 z^-2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl SvfSection {
    /// The section that passes its input unchanged.
    pub const IDENTITY: Self = Self {
        g: 1.0,
        k: 1.0,
        m0: 1.0,
        m1: 0.0,
        m2: 0.0,
        a1: 1.0 / 3.0,
        a2: 1.0 / 3.0,
        a3: 1.0 / 3.0,
    };

    /// The SVF realising `(n[0] v^2 + n[1] v + n[2]) / (v^2 + k v + 1)`, `v = (1 - z^-1) / (g (1 + z^-1))`.
    fn from_analog(g: f64, k: f64, n: [f64; 3]) -> Self {
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        Self {
            g,
            k,
            m0: n[0],
            m1: n[1] - n[0] * k,
            m2: n[2] - n[0],
            a1,
            a2,
            a3: g * a2,
        }
    }

    /// The section whose analog parameters (`g`, `k` and the mixing coefficients) are the linear blend
    /// `(1 - t) a + t b` of two sections, with the update coefficients `a1..a3` rebuilt exactly from the
    /// blended `g` and `k`. `t = 0` gives `a` and `t = 1` gives `b`, bit for bit.
    ///
    /// Blending the parameters and not the update coefficients keeps every intermediate a stable SVF:
    /// `g` and `k` stay positive (a convex combination of positive numbers), which is all the trapezoidal
    /// realisation needs, whereas a blend of `a1..a3` would not satisfy `a2 = g a1`, `a3 = g a2`.
    /// This is how a continuously retuned stage (loudness) steps its sections between two designs at
    /// block rate instead of per sample.
    pub fn lerp(a: &Self, b: &Self, t: f64) -> Self {
        let s = 1.0 - t;
        let mix = |x: f64, y: f64| s * x + t * y;
        let g = mix(a.g, b.g);
        let k = mix(a.k, b.k);
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        Self {
            g,
            k,
            m0: mix(a.m0, b.m0),
            m1: mix(a.m1, b.m1),
            m2: mix(a.m2, b.m2),
            a1,
            a2,
            a3: g * a2,
        }
    }

    /// Numerator `[v^2, v, 1]` of the realised analog-equivalent biquad, from the mixing coefficients.
    fn numerator(&self) -> [f64; 3] {
        [self.m0, self.m0 * self.k + self.m1, self.m0 + self.m2]
    }

    /// Filters `buf` in place, carrying `state`. No allocation.
    #[inline]
    pub fn process(&self, state: &mut SvfState, buf: &mut [f64]) {
        let Self {
            m0,
            m1,
            m2,
            a1,
            a2,
            a3,
            ..
        } = *self;
        let (mut ic1, mut ic2) = (state.ic1, state.ic2);
        for x in buf.iter_mut() {
            let v0 = *x;
            let v3 = v0 - ic2;
            let v1 = a1 * ic1 + a2 * v3;
            let v2 = ic2 + a2 * ic1 + a3 * v3;
            ic1 = 2.0 * v1 - ic1;
            ic2 = 2.0 * v2 - ic2;
            *x = m0 * v0 + m1 * v1 + m2 * v2;
        }
        state.ic1 = ic1;
        state.ic2 = ic2;
    }

    /// Realised magnitude `|H(e^{j 2 pi f / fs})|` at `freq_hz` (0 to `rate / 2`).
    pub fn magnitude(&self, freq_hz: f64, rate: PcmRateHz) -> f64 {
        let tau = (PI * freq_hz / f64::from(rate.get())).tan() / self.g;
        let [n2, n1, n0] = self.numerator();
        let t2 = tau * tau;
        (n0 - n2 * t2).hypot(n1 * tau) / (1.0 - t2).hypot(self.k * tau)
    }

    /// The equivalent direct-form biquad (bilinear transform of the realised analog biquad).
    pub fn to_biquad(&self) -> Biquad {
        let [n2, n1, n0] = self.numerator();
        let (g, k) = (self.g, self.k);
        let g2 = g * g;
        let a0 = 1.0 + k * g + g2;
        Biquad {
            b0: (n2 + n1 * g + n0 * g2) / a0,
            b1: 2.0 * (n0 * g2 - n2) / a0,
            b2: (n2 - n1 * g + n0 * g2) / a0,
            a1: 2.0 * (g2 - 1.0) / a0,
            a2: (1.0 - k * g + g2) / a0,
        }
    }

    /// Pole and zero resonance frequencies in Hz with their relative bandwidths (`1/Q`); the auto-preamp
    /// peak search refines around them. A section without a finite zero pair reports its pole twice.
    pub(crate) fn resonances(&self, rate: PcmRateHz) -> [(f64, f64); 2] {
        let fs = f64::from(rate.get());
        let warp = |tau: f64| (self.g * tau).atan() * fs / PI;
        let pole = (warp(1.0), self.k);
        let [n2, n1, n0] = self.numerator();
        let zero = if n2 > 0.0 && n0 > 0.0 {
            (warp((n0 / n2).sqrt()), (n1 / (n0 * n2).sqrt()).abs())
        } else {
            pole
        };
        [pole, zero]
    }
}

/// Designs the realised section of a validated `filter` at `rate` (see the module documentation).
pub(super) fn design(filter: &EqFilter, rate: PcmRateHz) -> SvfSection {
    let fs = f64::from(rate.get());
    let fc = filter.design_freq_hz(rate);
    let wc = 2.0 * PI * fc / fs;
    let q = filter.q;
    let gain_db = filter.gain_db.unwrap_or(0.0);
    let ty = filter.filter_type;

    let inverted = match ty {
        EqFilterType::Peaking | EqFilterType::LowShelf => gain_db < 0.0,
        EqFilterType::HighShelf => gain_db > 0.0,
        _ => false,
    };
    let gain_db = if inverted { -gain_db } else { gain_db };
    let proto = Prototype::of(ty, q, gain_db);
    let a = 10f64.powf(gain_db / 40.0);
    let sa = a.sqrt();
    // Analog pole and zero pairs of the designed orientation: (frequency in rad/sample, Q).
    let (pole, zero) = match ty {
        EqFilterType::Peaking => ((wc, a * q), (wc, q / a)),
        EqFilterType::LowShelf => ((wc / sa, q), (wc * sa, q)),
        EqFilterType::HighShelf => ((wc * sa, q), (wc / sa, q)),
        _ => ((wc, q), (wc, q)),
    };
    let fit = Fit {
        proto,
        fc,
        fs,
        // The notch's relative error is meaningless inside its null (both sides near 0; a point a rounding
        // error away from f_c dominated the sum), so the pole fit skips it there.
        min_proto_sq: if ty == EqFilterType::Notch {
            NOTCH_FIT_FLOOR_SQ
        } else {
            0.0
        },
        centres: [
            (pole.0 * fs / (2.0 * PI), pole.1),
            (zero.0 * fs / (2.0 * PI), zero.1),
        ],
    };
    let numerator_for = |g: f64, k: f64| match ty {
        EqFilterType::AllPass => [1.0, -k, 1.0],
        EqFilterType::Notch => {
            let tc = (wc / 2.0).tan() / g;
            [1.0 / (tc * tc), 0.0, 1.0]
        }
        EqFilterType::HighPass => [fit.gain_only(g, k), 0.0, 0.0],
        EqFilterType::LowPass => fit.numerator(g, k, 1.0, None),
        EqFilterType::Peaking | EqFilterType::LowShelf | EqFilterType::HighShelf => {
            let c0 = proto.magnitude(0.0);
            let c2_min = FIT_FLOOR_FRACTION * proto.magnitude(0.5 * fs / fc);
            let damping_min = FIT_FLOOR_FRACTION * (1.0 / zero.1).min(1.0);
            fit.numerator(g, k, c0, Some((c2_min, damping_min)))
        }
    };

    let (g, k) = match upper_real_pole_above_nyquist(pole.0, pole.1) {
        // The all-pass magnitude is exactly 1 whatever its poles: nothing to fit.
        Some(sigma1) if ty != EqFilterType::AllPass => {
            let error = |r: f64| {
                let (g, k) = real_pole_pair(sigma1, r);
                fit.error(g, k, numerator_for(g, k))
            };
            real_pole_pair(sigma1, minimise(error))
        }
        _ => matched_poles(pole.0, pole.1),
    };
    let numerator = numerator_for(g, k);

    if inverted {
        // 1 / [(c2 s^2 + c1 s + c0) / (s^2 + k s + 1)], renormalised to v = s / sqrt(c0 / c2).
        let [c2, c1, c0] = numerator;
        let wn = (c0 / c2).sqrt();
        SvfSection::from_analog(
            g * wn,
            c1 / (c0 * c2).sqrt(),
            [1.0 / c2, k * wn / c0, 1.0 / c0],
        )
    } else {
        SvfSection::from_analog(g, k, numerator)
    }
}

/// SVF `(G, K)` from the sums `1 + a1 + a2 = |1 - p|^2`, `1 - a1 + a2 = |1 + p|^2` and `1 - a2` of a
/// stable digital pole pair.
fn svf_denominator(sum_dc: f64, sum_nyq: f64, one_minus_a2: f64) -> (f64, f64) {
    (
        (sum_dc / sum_nyq).sqrt(),
        2.0 * one_minus_a2 / (sum_dc * sum_nyq).sqrt(),
    )
}

/// SVF denominator `(G, K)` of the analog pole pair `s^2 + s wp/qp + wp^2` (`wp` in rad/sample) mapped by
/// `z = e^{sT}`.
fn matched_poles(wp: f64, qp: f64) -> (f64, f64) {
    let zeta = 0.5 / qp;
    if zeta < 1.0 {
        let sigma = zeta * wp;
        let theta = wp * (1.0 - zeta * zeta).sqrt();
        let r = (-sigma).exp();
        let one_minus_r = -(-sigma).exp_m1();
        let s2 = (0.5 * theta).sin().powi(2);
        svf_denominator(
            one_minus_r * one_minus_r + 4.0 * r * s2,
            (1.0 + r) * (1.0 + r) - 4.0 * r * s2,
            -(-2.0 * sigma).exp_m1(),
        )
    } else {
        let (sigma1, sigma2) = real_poles(wp, zeta);
        real_pole_pair(sigma1, (-sigma2).exp())
    }
}

/// The two real analog poles `s = -sigma1, -sigma2` (`sigma1 <= sigma2`, rad/sample) of an overdamped pair
/// (`zeta >= 1`); `sigma1` is computed without cancellation.
fn real_poles(wp: f64, zeta: f64) -> (f64, f64) {
    let root = (zeta * zeta - 1.0).sqrt();
    (wp / (zeta + root), wp * (zeta + root))
}

/// `Some(sigma1)` when the pair is overdamped and its upper real pole lies above Nyquist (`sigma2 > pi`).
fn upper_real_pole_above_nyquist(wp: f64, qp: f64) -> Option<f64> {
    let zeta = 0.5 / qp;
    if zeta < 1.0 {
        return None;
    }
    let (sigma1, sigma2) = real_poles(wp, zeta);
    (sigma2 > PI).then_some(sigma1)
}

/// SVF denominator of the digital poles `e^{-sigma1}` (matched) and `p2` (real, `|p2| < 1`).
fn real_pole_pair(sigma1: f64, p2: f64) -> (f64, f64) {
    let p1 = (-sigma1).exp();
    let one_minus_p1 = -(-sigma1).exp_m1();
    svf_denominator(
        one_minus_p1 * (1.0 - p2),
        (1.0 + p1) * (1.0 + p2),
        // 1 - p1 p2 without cancellation when both are near 1.
        one_minus_p1 + p1 * (1.0 - p2),
    )
}

/// The fitted real pole minimising `error` on `[-POLE_FIT_LIMIT, POLE_FIT_LIMIT]`: a coarse scan, then a
/// golden-section search between the best scan point's neighbours.
fn minimise(error: impl Fn(f64) -> f64) -> f64 {
    let at =
        |i: usize| -POLE_FIT_LIMIT + 2.0 * POLE_FIT_LIMIT * i as f64 / (POLE_FIT_SCAN - 1) as f64;
    let best = (0..POLE_FIT_SCAN)
        .map(|i| (i, error(at(i))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(0, |(i, _)| i);
    let (mut a, mut b) = (
        at(best.saturating_sub(1)),
        at((best + 1).min(POLE_FIT_SCAN - 1)),
    );
    const INV_PHI: f64 = 0.618_033_988_749_894_9;
    let mut c = b - INV_PHI * (b - a);
    let mut d = a + INV_PHI * (b - a);
    let (mut ec, mut ed) = (error(c), error(d));
    for _ in 0..POLE_FIT_ITERATIONS {
        if ec <= ed {
            b = d;
            d = c;
            ed = ec;
            c = b - INV_PHI * (b - a);
            ec = error(c);
        } else {
            a = c;
            c = d;
            ec = ed;
            d = a + INV_PHI * (b - a);
            ed = error(d);
        }
    }
    if ec <= ed { c } else { d }
}

/// Least-squares fit against the prototype, for a given SVF denominator `(g, k)`.
struct Fit {
    proto: Prototype,
    fc: f64,
    fs: f64,
    /// Grid points where `|H_proto|^2` is not above this are skipped.
    min_proto_sq: f64,
    /// Pole and zero frequency (Hz) and Q: the grid is densified around them.
    centres: [(f64, f64); 2],
}

impl Fit {
    /// Calls `visit(t^2, r, weight)` for every grid point: `t` the warped frequency and
    /// `r = |H_proto|^2 |D(j t)|^2`, the squared numerator magnitude that reproduces the prototype.
    fn for_each_point(&self, g: f64, k: f64, mut visit: impl FnMut(f64, f64, f64)) {
        let nyq = 0.5 * self.fs;
        let mut point = |f: f64, w: f64| {
            let t = (PI * f / self.fs).tan() / g;
            let t2 = t * t;
            let d = (1.0 - t2) * (1.0 - t2) + k * k * t2;
            let h2 = self.proto.magnitude_sq(f / self.fc);
            let r = h2 * d;
            if h2 > self.min_proto_sq && r > 0.0 && r.is_finite() {
                visit(t2, r, w);
            }
        };
        let top = FIT_BAND_HZ.min(nyq);
        let span = (top / FIT_MIN_HZ).ln();
        for i in 0..FIT_BAND_POINTS {
            let x = i as f64 / (FIT_BAND_POINTS - 1) as f64;
            point(FIT_MIN_HZ * (span * x).exp(), 1.0);
        }
        if nyq > FIT_BAND_HZ {
            let span = (nyq / FIT_BAND_HZ).ln();
            for i in 1..=FIT_ULTRASONIC_POINTS {
                let x = i as f64 / FIT_ULTRASONIC_POINTS as f64;
                point(FIT_BAND_HZ * (span * x).exp(), FIT_ULTRASONIC_WEIGHT);
            }
        }
        for (centre, q) in self.centres {
            let octaves = (1.0 / q.max(0.5)).min(1.0);
            for i in 0..FIT_REFINE_POINTS {
                let x = -2.0 + 4.0 * i as f64 / (FIT_REFINE_POINTS - 1) as f64;
                let f = centre * (x * octaves).exp2();
                if (FIT_MIN_HZ..nyq).contains(&f) {
                    point(
                        f,
                        if f <= FIT_BAND_HZ {
                            1.0
                        } else {
                            FIT_ULTRASONIC_WEIGHT
                        },
                    );
                }
            }
        }
    }

    /// `[c2, c1, c0]` with `c0` given: minimises `sum w (|N|^2 / r - 1)^2` over `Y2 = c1^2 - 2 c0 c2` and
    /// `Y1 = c2^2` (linear), then applies the optional floors `(c2_min, damping_min)`.
    fn numerator(&self, g: f64, k: f64, c0: f64, floors: Option<(f64, f64)>) -> [f64; 3] {
        let (mut s11, mut s12, mut s22, mut v1, mut v2) = (0.0, 0.0, 0.0, 0.0, 0.0);
        self.for_each_point(g, k, |t2, r, w| {
            let b1 = t2 / r;
            let b2 = t2 * t2 / r;
            let e = 1.0 - c0 * c0 / r;
            s11 += w * b1 * b1;
            s12 += w * b1 * b2;
            s22 += w * b2 * b2;
            v1 += w * b1 * e;
            v2 += w * b2 * e;
        });
        // Normal equations, equilibrated (the two columns differ in scale by t^2).
        let (n1, n2) = (s11.sqrt(), s22.sqrt());
        let rho = s12 / (n1 * n2);
        let (u1, u2) = (v1 / n1, v2 / n2);
        let det = 1.0 - rho * rho;
        let mut y2 = (u1 - rho * u2) / det / n1;
        let mut y1 = (u2 - rho * u1) / det / n2;
        let (c2_min, damping_min) = floors.unwrap_or((0.0, 0.0));
        if y1 < c2_min * c2_min {
            y1 = c2_min * c2_min;
            y2 = (v1 - s12 * y1) / s11;
        }
        let c2 = y1.max(0.0).sqrt();
        let c1 = (y2 + 2.0 * c0 * c2)
            .max(0.0)
            .sqrt()
            .max(damping_min * (c0 * c2).sqrt());
        [c2, c1, c0]
    }

    /// `c2` of `c2 s^2` (the high-pass numerator): least squares of the same relative error.
    fn gain_only(&self, g: f64, k: f64) -> f64 {
        let (mut num, mut den) = (0.0, 0.0);
        self.for_each_point(g, k, |t2, r, w| {
            let rho = t2 * t2 / r;
            num += w * rho;
            den += w * rho * rho;
        });
        (num / den).sqrt()
    }

    /// `sum w (|N(j t)|^2 / r - 1)^2` of the numerator `[c2, c1, c0]` over denominator `(g, k)`: the
    /// criterion the numerator fits minimise, used to place a fitted pole.
    fn error(&self, g: f64, k: f64, [c2, c1, c0]: [f64; 3]) -> f64 {
        let mut sum = 0.0;
        self.for_each_point(g, k, |t2, r, w| {
            let re = c0 - c2 * t2;
            let e = (re * re + c1 * c1 * t2) / r - 1.0;
            sum += w * e * e;
        });
        sum
    }
}
