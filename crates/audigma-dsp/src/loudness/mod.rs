//! Equal-loudness (loudness) compensation, layer 1: pure, config-free, plain values.
//!
//! When the listener is below the level they take as reference, the ear loses bass (and, less, the top treble)
//! relative to 1 kHz. This module turns "how far below the reference" into the gains of a fixed bank of five
//! peaking sections that restores it. It has no state beyond what [`LoudnessSolver`] keeps for warm starts, no I/O
//! and no allocation on the per-update path (fixed-size arrays only), so an embedder can call it once per audio
//! tile with its own volume. The behaviour and formulas are specified in `docs/processing/Loudness.md` (§2 the curve,
//! §3 the realisation, §5 strength and cap, §6 the preamp); this documentation holds the reasoning behind the code.
//!
//! # The curve
//!
//! With $L(f, P)$ the SPL of the $P$-phon contour of ISO 226:2023 ("Acoustics: Normal equal-loudness-level
//! contours", Table 1 and Formula (1)), the reference level $P_\text{ref}$ = [`REFERENCE_PHON`] and a level offset
//! $\ell$ = [`LoudnessParams::level_db`] (dB below the reference, so $\ell \le 0$ compensates):
//!
//! $$B(f, \ell) = (P_\text{ref} - P) - \big(L(f, P_\text{ref}) - L(f, P)\big),\quad P = \max(P_\text{ref} + \ell,
//! \text{[`FLOOR_PHON`]})$$
//!
//! normalised to 0 dB at 1 kHz. $B$ is evaluated at runtime at the 29 contour frequencies from the 2023 formula
//! and its Table 1 parameters, so any continuous $\ell$ is exact; $P$ holds at the 20-phon floor (the lowest
//! normative contour) and the boost stops growing at [`LEVEL_FLOOR_DB`]. Between the contour frequencies the curve is
//! interpolated (monotone cubic over log-frequency), and held at its 12.5 kHz value above 12.5 kHz, where the
//! contours end. Where the ear loses less than at 1 kHz (about 1 to 8 kHz) $B$ is negative and the compensation cuts.
//!
//! The strength $s \in [0, 1]$ scales the curve in dB and the cap limits it per frequency:
//! $B_\text{eff}(f) = \min(s \cdot B(f, \ell), \text{cap})$. No level below the reference ($\ell \ge 0$) and no
//! strength ($s = 0$) mean no compensation: all section gains are exactly zero.
//!
//! # The realisation
//!
//! Five peaking sections ([`BANK_FREQ_HZ`], [`BANK_Q`], RBJ analog prototypes as every EQ section) with fixed F and
//! Q; only their gains move. The gains are the linearised least-squares fit of the cascade to $B_\text{eff}$ at 31
//! control points (the ISO 266 third-octave centres, 20 Hz to 20 kHz), the same procedure as the graphic-EQ
//! interaction compensation: each section is linearised at its current gain, a fixed number of normal-equation
//! solves, gains pinned at [`SECTION_GAIN_MIN_DB`]..[`SECTION_GAIN_MAX_DB`] (this stage's own limits, wider than
//! the EQ filter limits). Section gains are not rounded: they move continuously with the volume.
//!
//! The cap clips the *target*, so the realised peak can exceed it by a fraction of a dB at the knee. The solver
//! therefore checks the realised peak (analog, over a fixed grid from 1 Hz to 96 kHz, i.e. including below 20 Hz) and,
//! if it exceeds the cap, lowers the target cap by the excess and fits once more (starting from the first result).
//! The realised peak ends within 0.15 dB of the cap.
//!
//! The bank, its fit and its accuracy (worst and RMS deviation from $B_\text{eff}$ per strength and cap over the
//! whole level range) are produced offline by `tools/design/design_loudness.py` and committed as
//! `tools/design/loudness_design.json`; unit tests check the exported tables, the fit and the reported accuracy
//! against that file.
//!
//! # Headroom
//!
//! The boost must not clip downstream: [`peak_boost_db`] is the realised maximum of the cascade and
//! [`preamp_db`] the attenuation that keeps it from raising the signal above where a digital volume already
//! lowers it.
//!
//! # Warm starts
//!
//! [`LoudnessSolver::solve_cold`] runs the full iteration count; [`LoudnessSolver::update`] starts from the gains
//! of the previous call and runs two iterations, which follows a level that changes by up to about 0.5 dB per call
//! to within 0.01 dB of a cold solve. A larger step of the target falls back to the full count (still from the
//! previous gains).

mod tables;

use crate::eq::{EqFilter, EqFilterType, SvfSection, section_unchecked};
use crate::rates::PcmRateHz;

/// Number of peaking sections in the bank.
pub const BANDS: usize = 5;
/// Number of control points the gains are fitted at.
pub const CONTROL_POINTS: usize = 31;
/// Number of ISO 226:2023 contour frequencies (Table 1, 20 Hz to 12.5 kHz).
pub const CONTOUR_POINTS: usize = 29;

/// Reference loudness level $P_\text{ref}$, phon: the level the listener's reference volume stands for.
pub const REFERENCE_PHON: f64 = 80.0;
/// Lowest contour used, phon (the lowest normative ISO 226 contour); $P$ holds here.
pub const FLOOR_PHON: f64 = 20.0;
/// The level offset at which the floor binds: below it the compensation does not grow.
pub const LEVEL_FLOOR_DB: f64 = FLOOR_PHON - REFERENCE_PHON;
/// Lowest section gain of the bank, dB (this stage's own limit, not the EQ filter limit).
pub const SECTION_GAIN_MIN_DB: f64 = -30.0;
/// Highest section gain of the bank, dB (this stage's own limit, not the EQ filter limit).
pub const SECTION_GAIN_MAX_DB: f64 = 40.0;

/// The curve's own maximum boost, dB, and the default of [`LoudnessParams::cap_db`]: the realised peak of the
/// shipped bank at full strength with no cap at the 20-phon floor, rounded up to a whole dB.
pub const MAX_BOOST_DB: f64 = tables::MAX_BOOST_DB;
/// Centre frequencies of the bank's peaking sections, Hz.
pub const BANK_FREQ_HZ: [f64; BANDS] = tables::BANK_FREQ_HZ;
/// Q of the bank's peaking sections (RBJ cookbook convention).
pub const BANK_Q: [f64; BANDS] = tables::BANK_Q;
/// The frequencies the gains are fitted at, Hz.
pub const CONTROL_POINTS_HZ: [f64; CONTROL_POINTS] = tables::CONTROL_POINTS_HZ;

/// Section gains of the bank, dB, in the order of [`BANK_FREQ_HZ`].
pub type Gains = [f64; BANDS];

/// Iterations of a warm update.
const WARM_ITERATIONS: usize = 2;
/// A warm update whose target moved by more than this (dB, at any control point) runs the full count instead.
const WARM_MAX_TARGET_STEP_DB: f64 = 2.0;
/// A section whose current gain is smaller than this (dB) is linearised at 1 dB.
const UNIT_GAIN_BELOW_DB: f64 = 1e-3;
/// Realised-peak grid: [`PEAK_GRID_POINTS`] log-spaced frequencies from [`PEAK_GRID_LO_HZ`] to
/// [`PEAK_GRID_HI_HZ`] (below 20 Hz and above 20 kHz included: the bank's response outside the audio band counts
/// for headroom).
const PEAK_GRID_LO_HZ: f64 = 1.0;
const PEAK_GRID_HI_HZ: f64 = 96_000.0;
const PEAK_GRID_POINTS: usize = 256;
/// Index of 1 kHz among the contour frequencies (where $B$ is normalised to 0).
const I_1K: usize = 17;

/// What the listener asks for: plain values, no configuration types.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessParams {
    /// Listening level relative to the reference, dB ($\ell$). At or above 0 there is no compensation; the
    /// boost stops growing at [`LEVEL_FLOOR_DB`].
    pub level_db: f64,
    /// Strength $s$, scaling the compensation in dB; clamped to 0..=1. 0 means no compensation. A non-finite
    /// `level_db` or `strength` (NaN, infinite) is inactive: zero gains.
    pub strength: f64,
    /// Cap on the target boost, dB, per frequency; values below 0 and NaN count as 0 (0 means no boost, not
    /// unlimited; use [`f64::INFINITY`] for no cap). Defaults to [`MAX_BOOST_DB`]. The realised peak ends within
    /// 0.15 dB of the cap (the cap clips the target; one corrective re-fit follows).
    pub cap_db: f64,
}

impl LoudnessParams {
    /// Parameters with the given level, full strength and the default cap.
    pub const fn at_level(level_db: f64) -> Self {
        Self {
            level_db,
            strength: 1.0,
            cap_db: MAX_BOOST_DB,
        }
    }

    /// True when the parameters ask for any compensation (`level_db < 0` and `strength > 0`); otherwise every
    /// section gain is exactly zero.
    pub fn is_active(&self) -> bool {
        self.level_db < 0.0
            && self.level_db.is_finite()
            && self.strength > 0.0
            && self.strength.is_finite()
    }

    fn strength(&self) -> f64 {
        self.strength.clamp(0.0, 1.0)
    }

    fn cap(&self) -> f64 {
        if self.cap_db.is_nan() {
            0.0
        } else {
            self.cap_db.max(0.0)
        }
    }

    /// $\min(s B, \text{cap})$.
    fn shaped(&self, b: f64) -> f64 {
        (self.strength() * b).min(self.cap())
    }
}

impl Default for LoudnessParams {
    /// No level offset (no compensation), full strength, default cap.
    fn default() -> Self {
        Self::at_level(0.0)
    }
}

// --- The contour -----------------------------------------------------------------------------------------------

/// SPL (dB) of the contour of loudness level `phon` at contour frequency `i` (ISO 226:2023 Formula (1)).
/// `phon_term` is `10^(0.03 phon) - 10^0.072`.
fn contour_spl_db(i: usize, phon_term: f64) -> f64 {
    let a = tables::ISO_ALPHA_F[i];
    let l_u = tables::ISO_L_U[i];
    let inner =
        4e-10f64.powf(0.3 - a) * phon_term + 10f64.powf(a * (tables::ISO_T_F[i] + l_u) / 10.0);
    10.0 / a * inner.log10() - l_u
}

fn phon_term(phon: f64) -> f64 {
    10f64.powf(0.03 * phon) - 10f64.powf(0.072)
}

/// $B(f, \ell)$ in dB at the 29 contour frequencies, normalised to 0 at 1 kHz.
///
/// `level_db` is $\ell$; $P = \max(P_\text{ref} + \ell, [FLOOR_PHON])$. For $\ell \ge 0$ this is not zero: the
/// function is the contour difference itself (a boost needs $\ell < 0$; above it $B$ would be a cut), which
/// [`LoudnessParams`] excludes before it is used.
pub fn contour_boost_nodes_db(level_db: f64) -> [f64; CONTOUR_POINTS] {
    let p = (REFERENCE_PHON + level_db).max(FLOOR_PHON);
    let (t_ref, t_p) = (phon_term(REFERENCE_PHON), phon_term(p));
    let mut b = [0.0; CONTOUR_POINTS];
    for (i, v) in b.iter_mut().enumerate() {
        *v = (REFERENCE_PHON - p) - (contour_spl_db(i, t_ref) - contour_spl_db(i, t_p));
    }
    let b1k = b[I_1K];
    for v in &mut b {
        *v -= b1k;
    }
    b
}

/// $B(f, \ell)$ in dB at any frequency: the nodes of [`contour_boost_nodes_db`] interpolated monotonically
/// (PCHIP over log-frequency), held at the 20 Hz and 12.5 kHz values outside that range.
pub fn contour_boost_db(freq_hz: f64, level_db: f64) -> f64 {
    Pchip::new(&contour_boost_nodes_db(level_db)).eval(freq_hz.ln())
}

/// The target $B_\text{eff}(f) = \min(s B(f, \ell), \text{cap})$ in dB at any frequency; exactly 0 where the
/// parameters are inactive.
pub fn target_db(params: &LoudnessParams, freq_hz: f64) -> f64 {
    if !params.is_active() {
        return 0.0;
    }
    params.shaped(contour_boost_db(freq_hz, params.level_db))
}

/// The target at the control points: the 29 contour nodes, with 16 kHz and 20 kHz held at the 12.5 kHz value.
fn control_targets(params: &LoudnessParams) -> [f64; CONTROL_POINTS] {
    let b = contour_boost_nodes_db(params.level_db);
    let mut t = [0.0; CONTROL_POINTS];
    for (i, v) in t.iter_mut().enumerate() {
        *v = params.shaped(b[i.min(CONTOUR_POINTS - 1)]);
    }
    t
}

/// Monotone piecewise-cubic Hermite interpolation of the contour nodes over $\ln f$ with scipy's
/// `PchipInterpolator` derivatives (weighted harmonic mean inside, the one-sided three-point estimate at the
/// ends), constant beyond the end nodes. (The same interpolation as the graphic EQ target, on fixed arrays.)
struct Pchip<'a> {
    y: &'a [f64; CONTOUR_POINTS],
    x: [f64; CONTOUR_POINTS],
    d: [f64; CONTOUR_POINTS],
}

impl<'a> Pchip<'a> {
    fn new(y: &'a [f64; CONTOUR_POINTS]) -> Self {
        const N: usize = CONTOUR_POINTS;
        let mut x = [0.0; N];
        for (v, f) in x.iter_mut().zip(tables::ISO_FREQ_HZ) {
            *v = f.ln();
        }
        let mut h = [0.0; N - 1];
        let mut m = [0.0; N - 1];
        for k in 0..N - 1 {
            h[k] = x[k + 1] - x[k];
            m[k] = (y[k + 1] - y[k]) / h[k];
        }
        let mut d = [0.0; N];
        for k in 1..N - 1 {
            let (ml, mr) = (m[k - 1], m[k]);
            if sign(ml) != sign(mr) || ml == 0.0 || mr == 0.0 {
                continue;
            }
            let w1 = 2.0 * h[k] + h[k - 1];
            let w2 = h[k] + 2.0 * h[k - 1];
            d[k] = (w1 + w2) / (w1 / ml + w2 / mr);
        }
        d[0] = Self::edge(h[0], h[1], m[0], m[1]);
        d[N - 1] = Self::edge(h[N - 2], h[N - 3], m[N - 2], m[N - 3]);
        Self { y, x, d }
    }

    fn edge(h0: f64, h1: f64, m0: f64, m1: f64) -> f64 {
        let d = ((2.0 * h0 + h1) * m0 - h0 * m1) / (h0 + h1);
        if sign(d) != sign(m0) {
            0.0
        } else if sign(m0) != sign(m1) && d.abs() > 3.0 * m0.abs() {
            3.0 * m0
        } else {
            d
        }
    }

    fn eval(&self, at: f64) -> f64 {
        const N: usize = CONTOUR_POINTS;
        let at = at.clamp(self.x[0], self.x[N - 1]);
        let k = self.x[1..N - 1].partition_point(|&k| k <= at);
        let h = self.x[k + 1] - self.x[k];
        let m = (self.y[k + 1] - self.y[k]) / h;
        let (d0, d1) = (self.d[k], self.d[k + 1]);
        let c2 = (3.0 * m - 2.0 * d0 - d1) / h;
        let c3 = (d0 + d1 - 2.0 * m) / (h * h);
        let t = at - self.x[k];
        ((c3 * t + c2) * t + d0) * t + self.y[k]
    }
}

/// numpy's `sign`: -1, 0 or 1 (`f64::signum` gives ±1 for ±0).
fn sign(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x.signum() }
}

// --- The bank --------------------------------------------------------------------------------------------------

/// The bank's realised sections at `rate` (the matched design of `docs/processing/ParametricEq.md` §4, as every EQ
/// section) with the given gains. The EQ filter limits do not apply: the stage's own gain limits are
/// [`SECTION_GAIN_MIN_DB`]..[`SECTION_GAIN_MAX_DB`], and gains from [`solve`] / [`LoudnessSolver`] are within them.
/// No allocation.
///
/// # Panics
/// If `rate` is below [`crate::eq::EQ_MIN_RATE_HZ`] (as [`EqFilter::section`]).
pub fn sections(gains: &Gains, rate: PcmRateHz) -> [SvfSection; BANDS] {
    std::array::from_fn(|i| {
        section_unchecked(
            &EqFilter {
                filter_type: EqFilterType::Peaking,
                freq_hz: BANK_FREQ_HZ[i],
                q: BANK_Q[i],
                gain_db: Some(gains[i]),
                channels: None,
            },
            rate,
        )
    })
}

/// Analog RBJ peaking magnitude in dB (`docs/processing/ParametricEq.md` §3) of section `i` at gain `gain_db`.
fn section_db(i: usize, gain_db: f64, freq_hz: f64) -> f64 {
    let a = 10f64.powf(gain_db / 40.0);
    section_db_with(i, a, freq_hz)
}

/// As [`section_db`] with the amplitude `a = 10^(gain/40)` already computed.
fn section_db_with(i: usize, a: f64, freq_hz: f64) -> f64 {
    let w = freq_hz / BANK_FREQ_HZ[i];
    let q = BANK_Q[i];
    let x = (1.0 - w * w) * (1.0 - w * w);
    let (num, den) = (w * a / q, w / (a * q));
    10.0 * ((x + num * num) / (x + den * den)).log10()
}

/// The bank's analog response in dB at `freq_hz` for the section gains.
pub fn response_db(gains: &Gains, freq_hz: f64) -> f64 {
    (0..BANDS).map(|i| section_db(i, gains[i], freq_hz)).sum()
}

/// The realised maximum boost $b$ in dB: the largest response of the bank over a fixed grid of 256 log-spaced
/// frequencies from 1 Hz to 96 kHz (a bell bank peaks smoothly, so the grid value is within a few thousandths of
/// a dB of the true maximum). 0 for all-zero gains.
pub fn peak_boost_db(gains: &Gains) -> f64 {
    let a: [f64; BANDS] = std::array::from_fn(|i| 10f64.powf(gains[i] / 40.0));
    let step = (PEAK_GRID_HI_HZ / PEAK_GRID_LO_HZ).powf(1.0 / (PEAK_GRID_POINTS - 1) as f64);
    let mut f = PEAK_GRID_LO_HZ;
    let mut peak = f64::NEG_INFINITY;
    for _ in 0..PEAK_GRID_POINTS {
        let r: f64 = (0..BANDS).map(|i| section_db_with(i, a[i], f)).sum();
        peak = peak.max(r);
        f *= step;
    }
    peak
}

/// The loudness preamp in dB, always $\le 0$: $-\max(0, b + v_d)$ with `peak_boost_db` the realised boost $b$
/// ([`peak_boost_db`]) and `digital_volume_db` the volume applied digitally before the bank, $v_d$ (software
/// volume: its dB value, 0 when the volume is applied elsewhere). A digital volume that attenuates absorbs the
/// boost; otherwise the preamp tracks it.
pub fn preamp_db(peak_boost_db: f64, digital_volume_db: f64) -> f64 {
    -(peak_boost_db + digital_volume_db).max(0.0)
}

// --- The fit ---------------------------------------------------------------------------------------------------

type Basis = [[f64; BANDS]; CONTROL_POINTS];

/// Section `i`'s dB response at each control point at its current gain (clamped to the stage limits; unit gain
/// below [`UNIT_GAIN_BELOW_DB`]), per dB of that gain.
fn fill_basis(gains: &Gains) -> Basis {
    let mut basis = [[0.0; BANDS]; CONTROL_POINTS];
    for i in 0..BANDS {
        let u = gains[i].clamp(SECTION_GAIN_MIN_DB, SECTION_GAIN_MAX_DB);
        let u = if u.abs() < UNIT_GAIN_BELOW_DB { 1.0 } else { u };
        let a = 10f64.powf(u / 40.0);
        for (p, &f) in CONTROL_POINTS_HZ.iter().enumerate() {
            basis[p][i] = section_db_with(i, a, f) / u;
        }
    }
    basis
}

/// Least squares over the free gains with the others held at `gains`, through the normal equations: the free
/// entries of the result solve `Bf^T Bf x = Bf^T (t - Bp gp)`; the held entries are copied from `gains`.
fn solve_free(
    basis: &Basis,
    target: &[f64; CONTROL_POINTS],
    free: &[bool; BANDS],
    gains: &Gains,
) -> Gains {
    let mut idx = [0usize; BANDS];
    let mut m = 0;
    for (i, &f) in free.iter().enumerate() {
        if f {
            idx[m] = i;
            m += 1;
        }
    }
    let mut out = *gains;
    if m == 0 {
        return out;
    }
    let mut a = [[0.0; BANDS]; BANDS];
    let mut rhs = [0.0; BANDS];
    for (row, &t) in basis.iter().zip(target) {
        let held: f64 = (0..BANDS)
            .filter(|&i| !free[i])
            .map(|i| row[i] * gains[i])
            .sum();
        let r = t - held;
        for j in 0..m {
            rhs[j] += row[idx[j]] * r;
            for k in 0..m {
                a[j][k] += row[idx[j]] * row[idx[k]];
            }
        }
    }
    let x = solve_linear(&mut a, &mut rhs, m);
    for j in 0..m {
        out[idx[j]] = x[j];
    }
    out
}

/// Gaussian elimination with partial pivoting of the `m`×`m` system `a x = b` (consumes both).
fn solve_linear(a: &mut [[f64; BANDS]; BANDS], b: &mut [f64; BANDS], m: usize) -> [f64; BANDS] {
    for col in 0..m {
        let pivot = (col..m)
            .max_by(|&r, &s| a[r][col].abs().total_cmp(&a[s][col].abs()))
            .unwrap_or(col);
        if pivot != col {
            a.swap(col, pivot);
            b.swap(col, pivot);
        }
        let d = a[col][col];
        for r in col + 1..m {
            let l = a[r][col] / d;
            if l != 0.0 {
                for k in col..m {
                    a[r][k] -= l * a[col][k];
                }
                b[r] -= l * b[col];
            }
        }
    }
    let mut x = [0.0; BANDS];
    for r in (0..m).rev() {
        let s: f64 = (r + 1..m).map(|k| a[r][k] * x[k]).sum();
        x[r] = (b[r] - s) / a[r][r];
    }
    x
}

/// Pins gains outside the stage limits at the limit and re-solves the others, until none is outside.
fn clamp(basis: &Basis, target: &[f64; CONTROL_POINTS], mut gains: Gains) -> Gains {
    let mut free = [true; BANDS];
    loop {
        let mut pinned_any = false;
        for i in 0..BANDS {
            if free[i] && !(SECTION_GAIN_MIN_DB..=SECTION_GAIN_MAX_DB).contains(&gains[i]) {
                gains[i] = gains[i].clamp(SECTION_GAIN_MIN_DB, SECTION_GAIN_MAX_DB);
                free[i] = false;
                pinned_any = true;
            }
        }
        if !pinned_any {
            return gains;
        }
        gains = solve_free(basis, target, &free, &gains);
    }
}

/// Cold start: the target at each section's centre, log-linear between control points.
fn initial_gains(target: &[f64; CONTROL_POINTS]) -> Gains {
    let lcp = |j: usize| CONTROL_POINTS_HZ[j].ln();
    std::array::from_fn(|i| {
        let x = BANK_FREQ_HZ[i].ln().clamp(lcp(0), lcp(CONTROL_POINTS - 1));
        let j = CONTROL_POINTS_HZ
            .partition_point(|&f| f.ln() < x)
            .clamp(1, CONTROL_POINTS - 1);
        let w = (x - lcp(j - 1)) / (lcp(j) - lcp(j - 1));
        (1.0 - w) * target[j - 1] + w * target[j]
    })
}

/// Fixed-count linearised least squares from `start`, then the stage-limit clamp.
fn fit(target: &[f64; CONTROL_POINTS], start: Gains, iterations: usize) -> Gains {
    let mut gains = start;
    let mut basis = fill_basis(&gains);
    for k in 0..iterations {
        if k > 0 {
            basis = fill_basis(&gains);
        }
        gains = solve_free(&basis, target, &[true; BANDS], &gains);
    }
    clamp(&basis, target, gains)
}

/// Where a solve starts.
#[derive(Clone, Copy)]
enum Start {
    /// From the target at the sections, full iteration count.
    Cold,
    /// From these gains, the given count.
    From(Gains, usize),
}

/// The whole solve for active parameters: fit, realised-peak check against the cap, one corrective re-fit.
/// Returns the gains, whether the correction ran and the first-pass target.
fn solve_active(params: &LoudnessParams, start: Start) -> (Gains, bool, [f64; CONTROL_POINTS]) {
    let target = control_targets(params);
    let (g0, iterations) = match start {
        Start::Cold => (initial_gains(&target), tables::COMPENSATION_ITERATIONS),
        Start::From(g, n) => (g, n),
    };
    let gains = fit(&target, g0, iterations);
    let cap = params.cap();
    let excess = peak_boost_db(&gains) - cap;
    if excess > 0.0 {
        // The lowered cap can go below 0, which `shaped` would clamp: build the target directly.
        let b = contour_boost_nodes_db(params.level_db);
        let s = params.strength();
        let lowered = cap - excess;
        let mut t = [0.0; CONTROL_POINTS];
        for (i, v) in t.iter_mut().enumerate() {
            *v = (s * b[i.min(CONTOUR_POINTS - 1)]).min(lowered);
        }
        return (fit(&t, gains, iterations), true, target);
    }
    (gains, false, target)
}

/// Section gains for `params`, a cold solve (full iteration count, no state). All zero when the parameters are
/// inactive ([`LoudnessParams::is_active`]).
pub fn solve(params: &LoudnessParams) -> Gains {
    if !params.is_active() {
        return [0.0; BANDS];
    }
    solve_active(params, Start::Cold).0
}

/// Section gains following a changing volume: keeps the previous gains for warm starts.
///
/// The solver is plain data (no allocation); one per processing chain. Inactive parameters
/// ([`LoudnessParams::is_active`]) give exactly zero gains and forget the history, so the next active call
/// is a cold solve.
#[derive(Debug, Clone, PartialEq)]
pub struct LoudnessSolver {
    gains: Gains,
    /// The control-point target of the last active solve; `None` when the last result was inactive.
    target: Option<[f64; CONTROL_POINTS]>,
}

impl LoudnessSolver {
    /// A solver with no history (all gains zero); the first active call is a cold solve.
    pub const fn new() -> Self {
        Self {
            gains: [0.0; BANDS],
            target: None,
        }
    }

    /// Forgets the history: the next call is a cold solve.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// The gains of the last solve (zero before the first, after [`Self::reset`] and after an inactive call).
    pub fn gains(&self) -> &Gains {
        &self.gains
    }

    /// Cold solve (full iteration count), regardless of history. Same result as [`solve`], and it becomes the
    /// warm-start state.
    pub fn solve_cold(&mut self, params: &LoudnessParams) -> &Gains {
        self.run(params, false)
    }

    /// Warm update: starts from the previous gains with two iterations when the target moved by at most about
    /// 2 dB since the previous call (the usual case for a level slewed at the audio-tile rate), the full count
    /// from the previous gains when it moved more, and cold without history.
    pub fn update(&mut self, params: &LoudnessParams) -> &Gains {
        self.run(params, true)
    }

    fn run(&mut self, params: &LoudnessParams, warm: bool) -> &Gains {
        if !params.is_active() {
            self.reset();
            return &self.gains;
        }
        let start = match (warm, self.target) {
            (true, Some(prev)) => {
                let t = control_targets(params);
                let step = t
                    .iter()
                    .zip(&prev)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0, f64::max);
                let n = if step <= WARM_MAX_TARGET_STEP_DB {
                    WARM_ITERATIONS
                } else {
                    tables::COMPENSATION_ITERATIONS
                };
                Start::From(self.gains, n)
            }
            _ => Start::Cold,
        };
        let (gains, _, target) = solve_active(params, start);
        self.gains = gains;
        self.target = Some(target);
        &self.gains
    }
}

impl Default for LoudnessSolver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
