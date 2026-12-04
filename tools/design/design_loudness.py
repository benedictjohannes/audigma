#!/usr/bin/env -S uv run
# /// script
# requires-python = ">=3.10"
# dependencies = [
#     "numpy",
#     "scipy",
# ]
# ///
"""Equal-loudness compensation bank for audigma-dsp (`audigma_dsp::loudness`).

Loudness compensation restores the bass (and, less, the top treble) that the ear loses at low listening level. With
$L(f, P)$ the SPL of the $P$-phon ISO 226:2023 contour at $f$, a listener who moves from the reference level $P_{ref}$
(80 phon) to $P = \\max(P_{ref} + \\ell, 20)$ (the level offset $\\ell \\le 0$ dB, the 20-phon floor being the lowest
contour that is normative) needs

    B(f, ell) = (P_ref - P) - (L(f, P_ref) - L(f, P))        (normalised so that B(1 kHz) = 0)

at frequency $f$ ("cut": where the ear loses less than at 1 kHz, between about 1 and 8 kHz, $B$ is negative and the
compensation cuts). Strength $s \\in [0, 1]$ scales it ($s B$) and a cap clips it per frequency
($B_{eff} = \\min(s B, cap)$). $\\ell \\ge 0$ or $s = 0$ means no compensation.

Realisation (specified in `docs/processing/Loudness.md` §3). Five peaking sections (RBJ analog prototypes, `docs/processing/ParametricEq.md` §3) with fixed F and Q;
only the section gains move with $(\\ell, s, cap)$. The gains are the linearised least-squares fit of the cascade to
$B_{eff}$ at 31 control points (the ISO 266 third-octave centres 20 Hz-20 kHz; the target above 12.5 kHz, the end of
the contour data, is held at its 12.5 kHz value), the same procedure as the graphic-EQ interaction compensation
(`design_graphic.py`; each section linearised at its current gain, a fixed number of normal-equation solves, gains
pinned at the stage limits). `audigma_dsp::loudness` implements exactly this at runtime, checked against golden vectors
stored in the JSON. Cap enforcement: the cap clips the *target*; if the realised peak (analog, over a fixed grid
that includes 1 Hz-20 Hz and 20 kHz-96 kHz) exceeds the cap, the target cap is lowered by the excess and the fit is
repeated once, starting from the first result.

Design of F and Q (this script). Objective, as in the exploration that fixed it: over a set of targets (every 2 dB of
$\\ell$ from -60 dB to just below 0, for $s \\in \\{100, 50, 25\\}\\%$ and caps none / 18 / 12 / 6 dB) a p-norm (p = 12,
a smooth minimax) of the deviation of the compensated cascade from the target on a 600-point log grid over 20 Hz-20 kHz,
plus 0.05 x its RMS, plus a heavily weighted penalty for any out-of-band (1-20 Hz, 20-96 kHz) response above the
target's in-band peak (a bell bank may not boost where the target says nothing). The optimiser is SLSQP from a fixed
set of starts (three hand-placed, twelve seeded random; run in parallel, the best result is chosen deterministically).
F is then rounded (0.1 Hz below 100 Hz, 1 Hz from 100 Hz up, as `design_graphic.py`) and Q re-solved with F fixed; Q is
never rounded. The design objective uses the target clip only; the report below runs the full runtime procedure
including the cap correction.

`MAX_BOOST_DB` (the default cap) is the realised peak of the shipped bank at $s = 1$, no cap, at the 20-phon floor,
rounded up to a whole dB.

Two subcommands:
- `solve [--out PATH]` designs the bank, prints a report and writes `loudness_design.json` (ISO table and sources,
  parameters, bank, report, golden vectors).
- `export [--design PATH] [--out PATH]` reads that JSON only and writes
  `crates/audigma-dsp/src/loudness/tables.rs`.

The solved values are committed in the JSON so that a numpy/scipy upgrade cannot change the shipped bank silently;
Rust unit tests check the generated tables, the golden vectors and the reported error against the JSON.

ISO 226:2023 sources (Table 1 and Formula (1); the 2003 edition is withdrawn):
  [ISO23]  ISO 226:2023 preview (iTeh), Table 1 and Formula (1) are in the free sample:
           https://cdn.standards.iteh.ai/samples/83117/6afa5bd94e0e4f32812c28c3b0a7b8ac/ISO-226-2023.pdf
  [GREV]   GrigoryEvko/iso226-2023: https://github.com/GrigoryEvko/iso226-2023 (agrees with [ISO23] digit for digit)
  [SUZ23]  Suzuki, Takeshima, Kurakata, "Revision of ISO 226 'Normal equal-loudness-level contours' from the 2003 to
           the 2023 edition", Acoust. Sci. & Tech. 45(1) (2024): https://www.jstage.jst.go.jp/article/ast/45/1/45_e23.66/_pdf/-char/en
"""

import argparse
import json
import math
import os
import platform
import sys
import time
from pathlib import Path

os.environ.setdefault("OPENBLAS_NUM_THREADS", "1")  # one thread per worker process
os.environ.setdefault("OMP_NUM_THREADS", "1")

import numpy as np  # noqa: E402
import scipy  # noqa: E402
from scipy.interpolate import PchipInterpolator  # noqa: E402
from scipy.optimize import minimize  # noqa: E402

HERE = Path(__file__).resolve().parent
DESIGN_PATH = HERE / "loudness_design.json"
TABLES_PATH = HERE.parent.parent / "crates" / "audigma-dsp" / "src" / "loudness" / "tables.rs"
DESIGN_SCHEMA = 1

# ---------------------------------------------------------------------------------------------------------------
# ISO 226:2023 (Table 1; T_f as ISO 389-7:2019, 20 Hz 78.1)
# ---------------------------------------------------------------------------------------------------------------

ISO_F = [
    20, 25, 31.5, 40, 50, 63, 80, 100, 125, 160, 200, 250, 315, 400, 500, 630, 800,
    1000, 1250, 1600, 2000, 2500, 3150, 4000, 5000, 6300, 8000, 10000, 12500,
]  # fmt: skip
ALPHA = [
    0.635, 0.602, 0.569, 0.537, 0.509, 0.482, 0.456, 0.433, 0.412, 0.391, 0.373, 0.357, 0.343, 0.330, 0.320,
    0.311, 0.303, 0.300, 0.295, 0.292, 0.290, 0.290, 0.289, 0.289, 0.289, 0.293, 0.303, 0.323, 0.354,
]  # fmt: skip
L_U = [
    -31.5, -27.2, -23.1, -19.3, -16.1, -13.1, -10.4, -8.2, -6.3, -4.6, -3.2, -2.1, -1.2, -0.5, 0.0,
    0.4, 0.5, 0.0, -2.7, -4.2, -1.2, 1.4, 2.3, 1.0, -2.3, -7.2, -11.2, -10.9, -3.5,
]  # fmt: skip
T_F = [
    78.1, 68.7, 59.5, 51.1, 44.0, 37.5, 31.5, 26.5, 22.1, 17.9, 14.4, 11.4, 8.6, 6.2, 4.4,
    3.0, 2.2, 2.4, 3.5, 1.7, -1.3, -4.2, -6.0, -5.4, -1.5, 6.0, 12.6, 13.9, 12.3,
]  # fmt: skip
SOURCES = [
    "ISO 226:2023 preview (iTeh), Table 1 and Formula (1): https://cdn.standards.iteh.ai/samples/83117/6afa5bd94e0e4f32812c28c3b0a7b8ac/ISO-226-2023.pdf",
    "GrigoryEvko/iso226-2023 (agrees with the preview digit for digit): https://github.com/GrigoryEvko/iso226-2023",
    "Suzuki, Takeshima, Kurakata, Acoust. Sci. & Tech. 45(1) (2024), 2003 -> 2023 differences: https://www.jstage.jst.go.jp/article/ast/45/1/45_e23.66/_pdf/-char/en",
]
I_1K = ISO_F.index(1000)
P_REF = 80.0  # reference loudness level, phon
MIN_PHON = 20.0  # lowest normative contour; P holds here
LEVEL_FLOOR_DB = MIN_PHON - P_REF  # ell at which the floor binds

# Control points of the compensation: ISO 266 third-octave centres 20 Hz-20 kHz.
CP = [
    20, 25, 31.5, 40, 50, 63, 80, 100, 125, 160, 200, 250, 315, 400, 500, 630, 800, 1000, 1250, 1600, 2000, 2500,
    3150, 4000, 5000, 6300, 8000, 10000, 12500, 16000, 20000,
]  # fmt: skip
N_CP = len(CP)
N_ISO = len(ISO_F)

# ---------------------------------------------------------------------------------------------------------------
# Parameters
# ---------------------------------------------------------------------------------------------------------------

N_BANDS = 5
STRENGTHS = (1.0, 0.5, 0.25)
CAPS = (None, 18.0, 12.0, 6.0)  # None: no cap
CLASSES = [(s, c) for s in STRENGTHS for c in CAPS]
DESIGN_ELL_STEP = 2.0
REPORT_ELL_STEP = 1.0
DESIGN_GRID_POINTS = 600
REPORT_GRID_POINTS = 1500
BAND_HZ = (20.0, 20000.0)  # evaluation range
OOB_RANGE_HZ = (1.0, 96000.0)  # out-of-band check (DC and infinity are 0 dB for peaking sections)
OOB_POINTS = 40
OOB_TOL_DB = 0.05  # out-of-band excess counted as a violation in the report
PEAK_GRID = (1.0, 96000.0, 256)  # runtime cap check: geomspace(lo, hi, n), fixed
GAIN_LIMITS = (-30.0, 40.0)  # this stage's own section-gain limits, dB
COMP_ITERATIONS = 6
WARM_ITERATIONS = 2
UNIT_GAIN_BELOW_DB = 1e-3
PEAK_Q = (0.2, 10.0)
F_BOUNDS = ((10.0, 1000.0), (20.0, 20000.0), (20.0, 20000.0), (20.0, 20000.0), (2000.0, 20000.0))
P_NORM = 12
RMS_WEIGHT = 0.05
OOB_WEIGHT = 10.0
SLSQP_OPTIONS = {"maxiter": 400, "ftol": 1e-9}
RANDOM_STARTS = 12
RANDOM_STARTS_SEED = 5
BOUND_TOL = 1e-3
FINE_PEAK_POINTS = 4000  # realised-peak evaluation for MAX_BOOST_DB and the report
# Golden vectors (ell dB, strength, cap dB or None); the generator checks that at least one needs the cap correction.
GOLDEN_CANDIDATES = [
    (-60.0, 1.0, None),
    (-60.0, 1.0, 12.0),
    (-35.0, 1.0, None),
    (-20.0, 0.5, 12.0),
    (-45.0, 0.75, 18.0),
    (-12.0, 1.0, 6.0),
    (-60.0, 0.4, 6.0),
    (-60.0, 1.0, 18.0),
    (-60.0, 1.0, 24.0),
    (-50.0, 1.0, 18.0),
]


def parameters():
    return {
        "reference_phon": P_REF,
        "min_phon": MIN_PHON,
        "strengths": list(STRENGTHS),
        "caps_db": list(CAPS),
        "design_ell_step_db": DESIGN_ELL_STEP,
        "report_ell_step_db": REPORT_ELL_STEP,
        "design_grid_points": DESIGN_GRID_POINTS,
        "report_grid_points": REPORT_GRID_POINTS,
        "band_hz": list(BAND_HZ),
        "out_of_band_range_hz": list(OOB_RANGE_HZ),
        "out_of_band_points": OOB_POINTS,
        "out_of_band_tolerance_db": OOB_TOL_DB,
        "out_of_band_weight": OOB_WEIGHT,
        "p_norm": P_NORM,
        "rms_weight": RMS_WEIGHT,
        "peaking_q_bounds": list(PEAK_Q),
        "f_bounds_hz": [list(b) for b in F_BOUNDS],
        "slsqp_options": SLSQP_OPTIONS,
        "random_starts": RANDOM_STARTS,
        "random_starts_seed": RANDOM_STARTS_SEED,
        "bound_tolerance": BOUND_TOL,
        "freq_rounding": "0.1 Hz below 100 Hz, 1 Hz from 100 Hz up",
        "fine_peak_points": FINE_PEAK_POINTS,
        "peak_grid": {"lo_hz": PEAK_GRID[0], "hi_hz": PEAK_GRID[1], "points": PEAK_GRID[2]},
        "compensation": {
            "iterations": COMP_ITERATIONS,
            "warm_iterations": WARM_ITERATIONS,
            "unit_gain_below_db": UNIT_GAIN_BELOW_DB,
            "section_gain_limits_db": list(GAIN_LIMITS),
            "section_gains_rounded": False,
        },
    }


# ---------------------------------------------------------------------------------------------------------------
# Target
# ---------------------------------------------------------------------------------------------------------------

ISO_F_A = np.array(ISO_F, dtype=float)
CP_A = np.array(CP, dtype=float)
ALPHA_A = np.array(ALPHA)
L_U_A = np.array(L_U)
T_F_A = np.array(T_F)


def lp_2023(phon):
    """ISO 226:2023 Formula (1), second form: SPL (dB) at the 29 frequencies for loudness level `phon`."""
    a = ALPHA_A
    inner = (4e-10) ** (0.3 - a) * (10.0 ** (0.03 * phon) - 10.0**0.072) + 10.0 ** (a * (T_F_A + L_U_A) / 10.0)
    return 10.0 / a * np.log10(inner) - L_U_A


def b_nodes(ell):
    """B(f, ell) at the 29 ISO frequencies; P = P_ref + ell held at MIN_PHON; B(1 kHz) = 0."""
    p = max(P_REF + ell, MIN_PHON)
    b = (P_REF - p) - (lp_2023(P_REF) - lp_2023(p))
    return b - b[I_1K]


def b_cp(ell):
    """B at the 31 control points: the 29 nodes, 16 kHz and 20 kHz held at the 12.5 kHz value."""
    b = b_nodes(ell)
    return np.concatenate([b, [b[-1], b[-1]]])


def b_curve(ell, f):
    """B at arbitrary f: PCHIP in log10 f through the 29 nodes, held flat outside 20 Hz-12.5 kHz."""
    interp = PchipInterpolator(np.log10(ISO_F_A), b_nodes(ell))
    x = np.clip(np.log10(np.asarray(f, dtype=float)), np.log10(ISO_F_A[0]), np.log10(ISO_F_A[-1]))
    return interp(x)


def shape(b, s, cap):
    """B_eff = min(s B, cap); cap None means no cap."""
    t = s * b
    return t if cap is None else np.minimum(t, cap)


def report_ells(step):
    return np.arange(LEVEL_FLOOR_DB, 0.0, step)


def target_set(step, grid_points):
    """Targets on a log grid and at the control points for every (ell, class); plus labels and class indices."""
    grid = np.geomspace(*BAND_HZ, grid_points)
    tg, tcp, labels, cls = [], [], [], []
    for ell in report_ells(step):
        bg, bc = b_curve(ell, grid), b_cp(ell)
        for ci, (s, cap) in enumerate(CLASSES):
            tg.append(shape(bg, s, cap))
            tcp.append(shape(bc, s, cap))
            labels.append((float(ell), s, cap))
            cls.append(ci)
    return grid, np.array(tg), np.array(tcp), labels, np.array(cls)


# ---------------------------------------------------------------------------------------------------------------
# Cascade and compensation (mirrored by `audigma_dsp::loudness`)
# ---------------------------------------------------------------------------------------------------------------


def peak_db(f, f0, q, g):
    """Analog RBJ peaking magnitude in dB (`ParametricEq.md` §3); `g` broadcasts against `f`."""
    a = 10 ** (g / 40)
    w = f / f0
    x = (1 - w * w) ** 2
    return 10 * np.log10((x + (w * a / q) ** 2) / (x + (w / (a * q)) ** 2))


def response(F, Q, f, g):
    """Cascade dB on `f` for section gains g (K, N) -> (K, len(f))."""
    out = np.zeros((g.shape[0], len(f)))
    for i in range(g.shape[1]):
        out += peak_db(f, F[i], Q[i], g[:, i : i + 1])
    return out


def oob_peak(F, Q, g):
    """Largest realised dB out of band, per target (peaking sections are 0 dB at DC and at infinity)."""
    f = np.concatenate(
        [
            np.geomspace(OOB_RANGE_HZ[0], BAND_HZ[0], OOB_POINTS)[:-1],
            np.geomspace(BAND_HZ[1], OOB_RANGE_HZ[1], OOB_POINTS)[1:],
        ]
    )
    return np.maximum(response(F, Q, f, g).max(axis=1), 0.0)


def basis(F, Q, g):
    """(K, N_CP, N): section i's dB response at the control points at its clamped current gain, per dB."""
    u = np.clip(g, *GAIN_LIMITS)
    u = np.where(np.abs(u) < UNIT_GAIN_BELOW_DB, 1.0, u)
    return np.stack([peak_db(CP_A, F[i], Q[i], u[:, i : i + 1]) / u[:, i : i + 1] for i in range(len(F))], 2)


def clamp_row(b, t, g):
    lo, hi = GAIN_LIMITS
    pinned = np.zeros(len(g), dtype=bool)
    while True:
        out = ~pinned & ((g < lo) | (g > hi))
        if not out.any():
            return g
        g = g.copy()
        g[out] = np.clip(g[out], lo, hi)
        pinned |= out
        free = ~pinned
        if free.any():
            a = b[:, free]
            g[free] = np.linalg.solve(a.T @ a, a.T @ (t - b[:, pinned] @ g[pinned]))


def initial_gains(F, t_cp):
    """Cold start: the target at each section's F (log-linear between control points)."""
    lcp = np.log(CP_A)
    cols = []
    for f0 in F:
        x = np.clip(np.log(f0), lcp[0], lcp[-1])
        j = max(min(int(np.searchsorted(lcp, x)), N_CP - 1), 1)
        w = (x - lcp[j - 1]) / (lcp[j] - lcp[j - 1])
        cols.append((1 - w) * t_cp[:, j - 1] + w * t_cp[:, j])
    return np.stack(cols, 1)


def compensate(F, Q, t_cp, iterations=COMP_ITERATIONS, clamp=True, g0=None):
    """Linearised least-squares section gains (K, N) for targets at the control points t_cp (K, N_CP)."""
    g = initial_gains(F, t_cp) if g0 is None else np.array(g0, dtype=float)
    ridge = 1e-12 * np.eye(len(F))
    b = None
    for _ in range(iterations):
        b = basis(F, Q, g)
        a = np.einsum("kpi,kpj->kij", b, b) + ridge
        rhs = np.einsum("kpi,kp->ki", b, t_cp)
        g = np.linalg.solve(a, rhs[..., None])[..., 0]
    if clamp:
        lo, hi = GAIN_LIMITS
        for k in np.nonzero(((g < lo) | (g > hi)).any(axis=1))[0]:
            g[k] = clamp_row(b[k], t_cp[k], g[k])
    return g


def peak_grid():
    return np.geomspace(PEAK_GRID[0], PEAK_GRID[1], PEAK_GRID[2])


def realise(F, Q, b, s, cap, iterations=COMP_ITERATIONS):
    """The runtime procedure for K targets: (gains (K, N), corrected (K,) bool, realised grid peak (K,) dB).

    `b` (K, N_CP) is B at the control points, `s` (K,) the strengths, `cap` (K,) the caps (inf: none).
    """
    t = np.minimum(s[:, None] * b, cap[:, None])
    g = compensate(F, Q, t, iterations)
    peak = response(F, Q, peak_grid(), g).max(axis=1)
    excess = peak - cap
    corrected = excess > 0.0
    if corrected.any():
        k = np.nonzero(corrected)[0]
        t2 = np.minimum(s[k, None] * b[k], (cap[k] - excess[k])[:, None])
        g[k] = compensate(F, Q, t2, iterations, g0=g[k])
        peak[k] = response(F, Q, peak_grid(), g[k]).max(axis=1)
    return g, corrected, peak


# --- Scalar mirror of the Rust runtime (pure Python; the golden vectors come from here) -------------------------


def _solve_linear(a, b):
    m = len(b)
    for col in range(m):
        pivot = max(range(col, m), key=lambda r: abs(a[r][col]))
        if pivot != col:
            a[col], a[pivot] = a[pivot], a[col]
            b[col], b[pivot] = b[pivot], b[col]
        d = a[col][col]
        for r in range(col + 1, m):
            lf = a[r][col] / d
            if lf != 0.0:
                for k in range(col, m):
                    a[r][k] -= lf * a[col][k]
                b[r] -= lf * b[col]
    x = [0.0] * m
    for r in reversed(range(m)):
        x[r] = (b[r] - sum(a[r][k] * x[k] for k in range(r + 1, m))) / a[r][r]
    return x


def _peak_db_scalar(f, f0, q, g):
    a = 10 ** (g / 40)
    w = f / f0
    x = (1 - w * w) ** 2
    return 10 * math.log10((x + (w * a / q) ** 2) / (x + (w / (a * q)) ** 2))


def _basis_scalar(F, Q, gains):
    rows = [[0.0] * len(F) for _ in CP]
    for i in range(len(F)):
        u = min(max(gains[i], GAIN_LIMITS[0]), GAIN_LIMITS[1])
        u = 1.0 if abs(u) < UNIT_GAIN_BELOW_DB else u
        for p, f in enumerate(CP):
            rows[p][i] = _peak_db_scalar(f, F[i], Q[i], u) / u
    return rows


def _solve_free_scalar(basis, target, free, gains):
    n = len(gains)
    idx = [i for i in range(n) if free[i]]
    m = len(idx)
    out = list(gains)
    if m == 0:
        return out
    a = [[0.0] * m for _ in range(m)]
    rhs = [0.0] * m
    for p, t in enumerate(target):
        row = basis[p]
        held = sum(row[i] * gains[i] for i in range(n) if not free[i])
        r = t - held
        for j, cj in enumerate(idx):
            rhs[j] += row[cj] * r
            for k, ck in enumerate(idx):
                a[j][k] += row[cj] * row[ck]
    x = _solve_linear(a, rhs)
    for j, i in enumerate(idx):
        out[i] = x[j]
    return out


def _compensate_scalar(F, Q, target, iterations, g0):
    n = len(F)
    gains = list(g0)
    basis = None
    for _ in range(iterations):
        basis = _basis_scalar(F, Q, gains)
        gains = _solve_free_scalar(basis, target, [True] * n, gains)
    free = [True] * n
    while True:
        pinned = False
        for i in range(n):
            if free[i] and not (GAIN_LIMITS[0] <= gains[i] <= GAIN_LIMITS[1]):
                gains[i] = min(max(gains[i], GAIN_LIMITS[0]), GAIN_LIMITS[1])
                free[i] = False
                pinned = True
        if not pinned:
            return gains
        gains = _solve_free_scalar(basis, target, free, gains)


def _initial_scalar(F, target):
    lcp = [math.log(f) for f in CP]
    out = []
    for f0 in F:
        x = min(max(math.log(f0), lcp[0]), lcp[-1])
        j = max(min(next((k for k, v in enumerate(lcp) if v >= x), N_CP), N_CP - 1), 1)
        w = (x - lcp[j - 1]) / (lcp[j] - lcp[j - 1])
        out.append((1 - w) * target[j - 1] + w * target[j])
    return out


def solve_scalar(F, Q, ell, s, cap):
    """Cold runtime solve for one (ell, s, cap): (gains, corrected). cap None: no cap."""
    if not (ell < 0.0 and s > 0.0):
        return [0.0] * len(F), False
    b = [float(x) for x in b_cp(ell)]
    cap_v = math.inf if cap is None else cap
    target = [min(s * x, cap_v) for x in b]
    g = _compensate_scalar(F, Q, target, COMP_ITERATIONS, _initial_scalar(F, target))
    pk = max(sum(_peak_db_scalar(f, F[i], Q[i], g[i]) for i in range(len(F))) for f in (float(x) for x in peak_grid()))
    excess = pk - cap_v
    if excess > 0.0:
        target = [min(s * x, cap_v - excess) for x in b]
        g = _compensate_scalar(F, Q, target, COMP_ITERATIONS, g)
        return g, True
    return g, False


# ---------------------------------------------------------------------------------------------------------------
# Design
# ---------------------------------------------------------------------------------------------------------------


def pnorm(x, p=P_NORM):
    return float((np.abs(x) ** p).mean() ** (1 / p))


class Problem:
    """The design objective: set of targets, bounds, starts."""

    def __init__(self):
        self.grid, self.tg, self.tcp, _, _ = target_set(DESIGN_ELL_STEP, DESIGN_GRID_POINTS)
        self.peak_t = self.tg.max(axis=1)
        self.q_bounds = [PEAK_Q] * N_BANDS
        self.bounds = [tuple(np.log(b)) for b in list(F_BOUNDS) + self.q_bounds]

    def objective(self, x, fixed_f=None):
        if fixed_f is None:
            F, Q = np.exp(x[:N_BANDS]), np.exp(x[N_BANDS:])
        else:
            F, Q = fixed_f, np.exp(x)
        g = np.clip(compensate(F, Q, self.tcp, clamp=False), *GAIN_LIMITS)
        e = response(F, Q, self.grid, g) - self.tg
        v = np.maximum(oob_peak(F, Q, g) - self.peak_t, 0.0)
        val = pnorm(e) + RMS_WEIGHT * float(np.sqrt((e**2).mean())) + OOB_WEIGHT * pnorm(v)
        return val if np.isfinite(val) else 1e6

    def starts(self):
        out = []
        for lo, hi, (m0, m1) in (
            (25.0, 12000.0, (80.0, 4000.0)),
            (40.0, 14000.0, (150.0, 6000.0)),
            (20.0, 10000.0, (40.0, 3000.0)),
        ):
            f0 = [lo, *np.geomspace(m0, m1, N_BANDS - 2), hi]
            out.append(np.log(np.concatenate([f0, [0.7] * N_BANDS])))
        rng = np.random.default_rng(RANDOM_STARTS_SEED)
        for _ in range(RANDOM_STARTS):
            f_lo = np.exp(rng.uniform(np.log(15.0), np.log(150.0)))
            f_hi = np.exp(rng.uniform(np.log(6000.0), np.log(16000.0)))
            f_mid = np.sort(np.exp(rng.uniform(np.log(40.0), np.log(12000.0), N_BANDS - 2)))
            q0 = np.exp(rng.uniform(np.log(0.3), np.log(2.0), N_BANDS))
            out.append(np.log(np.concatenate([[f_lo], f_mid, [f_hi], q0])))
        return out


_PROBLEM = None


def _problem():
    global _PROBLEM
    if _PROBLEM is None:
        _PROBLEM = Problem()
    return _PROBLEM


def _run_start(i):
    prob = _problem()
    lo = np.array([b[0] for b in prob.bounds])
    hi = np.array([b[1] for b in prob.bounds])
    x0 = np.clip(prob.starts()[i], lo, hi)
    r = minimize(prob.objective, x0, bounds=prob.bounds, method="SLSQP", options=SLSQP_OPTIONS)
    return float(r.fun), np.exp(r.x)


def design_bank():
    from concurrent.futures import ProcessPoolExecutor

    prob = _problem()
    n_starts = len(prob.starts())
    with ProcessPoolExecutor() as ex:
        results = list(ex.map(_run_start, range(n_starts)))
    best = min(range(n_starts), key=lambda i: (results[i][0], i))  # ties: the lowest start
    fun, x = results[best]
    F, Q = x[:N_BANDS], x[N_BANDS:]
    f_free = F.copy()
    F = np.array([round(float(f), 1) if f < 100.0 else float(round(float(f))) for f in F])
    # Re-solve Q for the rounded F.
    qb = [tuple(np.log(PEAK_Q))] * N_BANDS
    r = minimize(
        lambda lq: prob.objective(lq, fixed_f=F),
        np.log(Q),
        bounds=qb,
        method="SLSQP",
        options=SLSQP_OPTIONS,
    )
    return (
        F,
        np.exp(r.x),
        {"start": best, "objective_free": fun, "objective_rounded": float(r.fun), "f_unrounded": f_free},
    )


def bound_hits(F, Q):
    hits = []
    for i in range(N_BANDS):
        for name, v, (lo, hi) in (("F", F[i], F_BOUNDS[i]), ("Q", Q[i], PEAK_Q)):
            if abs(math.log(v / lo)) < BOUND_TOL or abs(math.log(v / hi)) < BOUND_TOL:
                hits.append(f"{name}{i}")
    return hits


def fine_peak(F, Q, g):
    """Realised peak (dB) of one gain vector on a fine grid, 0.5 Hz-96 kHz."""
    f = np.geomspace(0.5, OOB_RANGE_HZ[1], FINE_PEAK_POINTS)
    r = response(F, Q, f, g[None, :])[0]
    j = int(np.argmax(r))
    return float(r[j]), float(f[j])


def evaluate(F, Q):
    grid, tg, tcp, labels, cls = target_set(REPORT_ELL_STEP, REPORT_GRID_POINTS)
    ells = np.array([lb[0] for lb in labels])
    s = np.array([lb[1] for lb in labels])
    cap = np.array([math.inf if lb[2] is None else lb[2] for lb in labels])
    b = np.array([b_cp(e) for e in ells])
    g, corrected, peak = realise(F, Q, b, s, cap)
    g_more = compensate(F, Q, np.minimum(s[:, None] * b, cap[:, None]), iterations=COMP_ITERATIONS + 1, clamp=False)
    g_free = compensate(F, Q, np.minimum(s[:, None] * b, cap[:, None]), clamp=False)
    e = response(F, Q, grid, g) - tg
    oob = oob_peak(F, Q, g) - tg.max(axis=1)
    classes = []
    for ci, (cs, cc) in enumerate(CLASSES):
        m = cls == ci
        over = (peak - cap)[m] if cc is not None else np.array([0.0])
        classes.append(
            {
                "strength": cs,
                "cap_db": cc,
                "worst_db": float(np.abs(e[m]).max()),
                "rms_db": float(np.sqrt((e[m] ** 2).mean())),
                "cap_corrected": int(corrected[m].sum()),
                "peak_over_cap_max_db": float(over.max()),
                "peak_over_cap_min_db": float(over.min()),
            }
        )
    capped = np.isfinite(cap)
    peak_s1, peak_at = fine_peak(
        F, Q, realise(F, Q, b_cp(LEVEL_FLOOR_DB)[None, :], np.array([1.0]), np.array([math.inf]))[0][0]
    )
    return {
        "n_targets": len(labels),
        "worst_db": float(np.abs(e).max()),
        "rms_db": float(np.sqrt((e**2).mean())),
        "classes": classes,
        "cap_corrected_total": int(corrected.sum()),
        "peak_over_cap_max_db": float((peak - cap)[capped].max()),
        "out_of_band_excess_max_db": float(oob.max()),
        "out_of_band_violations": int((oob > OOB_TOL_DB).sum()),
        "section_gain_min_db": float(g_free.min()),
        "section_gain_max_db": float(g_free.max()),
        "section_gain_pinned_targets": int(((g_free < GAIN_LIMITS[0]) | (g_free > GAIN_LIMITS[1])).any(axis=1).sum()),
        "convergence_db": float(np.abs(g_more - g_free).max()),
        "realised_max_boost_db": peak_s1,
        "realised_max_boost_at_hz": peak_at,
    }


def golden_vectors(F, Q):
    out = []
    for ell, s, cap in GOLDEN_CANDIDATES:
        g, corrected = solve_scalar(list(F), list(Q), ell, s, cap)
        gb, cb, _ = realise(F, Q, b_cp(ell)[None, :], np.array([s]), np.array([math.inf if cap is None else cap]))
        assert corrected == bool(cb[0]) and np.abs(np.array(g) - gb[0]).max() < 1e-6, (ell, s, cap, g, gb[0])
        out.append({"level_db": ell, "strength": s, "cap_db": cap, "cap_corrected": corrected, "gains_db": g})
    if not any(v["cap_corrected"] for v in out):
        sys.exit("no golden vector exercises the cap correction; adjust GOLDEN_CANDIDATES")
    return out


# ---------------------------------------------------------------------------------------------------------------
# solve
# ---------------------------------------------------------------------------------------------------------------


def solve_all():
    t0 = time.time()
    F, Q, info = design_bank()
    t_design = time.time() - t0
    ev = evaluate(F, Q)
    max_boost = math.ceil(ev["realised_max_boost_db"])
    t_total = time.time() - t0
    versions = {"python": platform.python_version(), "numpy": np.__version__, "scipy": scipy.__version__}
    data = {
        "schema": DESIGN_SCHEMA,
        "generated_by": "tools/design/design_loudness.py",
        "versions": versions,
        "parameters": parameters(),
        "iso226_2023": {
            "sources": SOURCES,
            "frequencies_hz": ISO_F,
            "alpha_f": ALPHA,
            "l_u_db": L_U,
            "t_f_db": T_F,
        },
        "control_points_hz": CP,
        "bank": {
            "type": "peaking",
            "sections": [{"freq_hz": float(f), "q": float(q)} for f, q in zip(F, Q)],
            "q_bound_hits": [h for h in bound_hits(F, Q) if h.startswith("Q")],
            "f_bound_hits": [h for h in bound_hits(F, Q) if h.startswith("F")],
            "design": {
                "start": info["start"],
                "objective_free_f": info["objective_free"],
                "objective_rounded_f": info["objective_rounded"],
                "f_unrounded_hz": [float(f) for f in info["f_unrounded"]],
            },
        },
        "iterations": COMP_ITERATIONS,
        "warm_iterations": WARM_ITERATIONS,
        "section_gain_limits_db": list(GAIN_LIMITS),
        "max_boost_db": float(max_boost),
        "report": ev,
        "golden_vectors": golden_vectors(F, Q),
    }
    print_report(data, t_design, t_total)
    return data


def print_report(data, t_design, t_total):
    b = data["bank"]
    r = data["report"]
    print(f"bank: {N_BANDS} peaking sections (solve {t_design:.0f} s design, {t_total:.0f} s total)")
    for sec in b["sections"]:
        print(f"  F {sec['freq_hz']:g} Hz  Q {sec['q']:.4f}")
    print(f"  F bound hits: {b['f_bound_hits'] or 'none'}; Q bound hits: {b['q_bound_hits'] or 'none'}")
    print(f"report ({r['n_targets']} targets): worst {r['worst_db']:.2f} dB, RMS {r['rms_db']:.2f} dB")
    print("  class (strength, cap): worst / RMS | corrected | peak over cap max / min")
    for c in r["classes"]:
        cap = "none" if c["cap_db"] is None else f"{c['cap_db']:g}"
        print(
            f"  s={c['strength'] * 100:3.0f}% cap {cap:>4}: {c['worst_db']:.2f} / {c['rms_db']:.2f} | "
            f"{c['cap_corrected']:2d} | {c['peak_over_cap_max_db']:+.2f} / {c['peak_over_cap_min_db']:+.2f}"
        )
    print(
        f"  out of band: excess {r['out_of_band_excess_max_db']:+.3f} dB, {r['out_of_band_violations']} violations; "
        f"section gains {r['section_gain_min_db']:.1f}..{r['section_gain_max_db']:.1f} dB "
        f"({r['section_gain_pinned_targets']} targets pinned); convergence {r['convergence_db']:.1e} dB"
    )
    print(
        f"  realised max boost (s=100%, no cap, floor): {r['realised_max_boost_db']:.3f} dB at "
        f"{r['realised_max_boost_at_hz']:.1f} Hz -> MAX_BOOST_DB = {data['max_boost_db']:g}"
    )
    print(
        f"  golden vectors: {len(data['golden_vectors'])}, with cap correction: "
        f"{sum(v['cap_corrected'] for v in data['golden_vectors'])}"
    )


# ---------------------------------------------------------------------------------------------------------------
# Rust export
# ---------------------------------------------------------------------------------------------------------------

HEADER = """\
//! Loudness compensation tables: the ISO 226:2023 Table 1 parameters, the control points, the section bank and the
//! default cap. Generated by `tools/design/design_loudness.py export` from `tools/design/loudness_design.json`;
//! do not edit.
//!
//! ISO 226:2023, "Acoustics: Normal equal-loudness-level contours", Table 1 (`alpha_f`, `L_U`, `T_f`).
"""


def _array(name, doc, values):
    body = ", ".join(repr(float(v)) for v in values)
    return f"/// {doc}\npub(super) const {name}: [f64; {len(values)}] = [{body}];\n"


def rust_tables(data):
    iso = data["iso226_2023"]
    secs = data["bank"]["sections"]
    out = [HEADER]
    out.append(_array("ISO_FREQ_HZ", "The 29 contour frequencies of ISO 226:2023 Table 1, Hz.", iso["frequencies_hz"]))
    out.append(_array("ISO_ALPHA_F", "ISO 226:2023 Table 1 exponent `alpha_f`.", iso["alpha_f"]))
    out.append(_array("ISO_L_U", "ISO 226:2023 Table 1 magnitude `L_U`, dB.", iso["l_u_db"]))
    out.append(_array("ISO_T_F", "ISO 226:2023 Table 1 hearing threshold `T_f`, dB.", iso["t_f_db"]))
    out.append(
        _array(
            "CONTROL_POINTS_HZ",
            "Control points of the fit: ISO 266 third-octave centres, Hz.",
            data["control_points_hz"],
        )
    )
    out.append(
        _array("BANK_FREQ_HZ", "Centre frequencies of the five peaking sections, Hz.", [s["freq_hz"] for s in secs])
    )
    out.append(_array("BANK_Q", "Q of the five peaking sections (RBJ).", [s["q"] for s in secs]))
    out.append(
        f"/// Fixed iterations of a cold solve.\npub(super) const COMPENSATION_ITERATIONS: usize = {int(data['iterations'])};\n"
    )
    out.append(
        "/// The curve's own maximum boost, dB: the realised peak of the bank at full strength with no cap at the 20-phon\n"
        "/// floor, rounded up to a whole dB.\n"
        f"pub(super) const MAX_BOOST_DB: f64 = {float(data['max_boost_db'])!r};\n"
    )
    return "\n".join(out)


def export(design, out):
    data = json.loads(design.read_text())
    if data["schema"] != DESIGN_SCHEMA:
        sys.exit(f"{design}: schema {data['schema']} is not {DESIGN_SCHEMA}")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(rust_tables(data))
    print(f"Wrote {out}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="command", required=True)
    p_solve = sub.add_parser("solve", help="design the bank and write the JSON")
    p_solve.add_argument("--out", type=Path, default=DESIGN_PATH)
    p_export = sub.add_parser("export", help="write the Rust tables from the JSON")
    p_export.add_argument("--design", type=Path, default=DESIGN_PATH)
    p_export.add_argument("--out", type=Path, default=TABLES_PATH)
    args = ap.parse_args()

    if args.command == "solve":
        data = solve_all()
        args.out.write_text(json.dumps(data, indent=1) + "\n")
        print(f"\nWrote {args.out}")
    else:
        export(args.design, args.out)


if __name__ == "__main__":
    main()
