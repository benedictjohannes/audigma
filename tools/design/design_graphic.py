#!/usr/bin/env -S uv run
# /// script
# requires-python = ">=3.10"
# dependencies = [
#     "numpy",
#     "scipy",
# ]
# ///
"""Graphical-EQ band layouts for audigma-dsp (`docs/processing/ParametricEq.md` §10).

A graphical EQ is a parametric preset whose filter types, frequencies and Qs are fixed by a named band layout; the
user only moves sliders. This script designs those layouts: ten of them, `4`-`8` (low-shelf, peaking bands,
high-shelf), `10`/`15`/`31` (ISO 266 centres, one shared Q), `10_winamp` (Winamp's band frequencies, a Q per band) and
`6_spotify` (Spotify's frequencies with fixed Qs, never solved).

Target. The sliders are interpolated (PCHIP over log-frequency, through the slider values at the band centres) into
the curve the user expects. Shelf sliders mean the plateau: for layouts with shelf ends the end knots sit half an
octave outward of the shelves' F, and the target is held flat beyond them.

Compensation. Every layout but `6_spotify` is interaction-compensated: the section gains are not the sliders but the
least-squares fit of the cascade to the target at the control points (the knots, the log midpoints between them, and
20 Hz / 20 kHz for layouts with shelves). The fit is linearised per band (dB response at the current gain divided by
that gain), iterated a fixed number of times from the sliders, and solved through the normal equations; a gain
outside the filter limits is pinned there and the rest re-solved; the result is rounded to 0.01 dB. `audigma-dsp`
implements the same procedure (`GraphicLayout::section_gains`), checked against golden vectors stored in the JSON.
`6_spotify` stays plain (slider = section gain): AutoEQ's Spotify presets assume exactly that.

Objective. The Q (and, for `4`-`8`, interior F) is chosen so the analog RBJ cascade (`ParametricEq.md` §3
magnitudes), with compensated gains, follows the target on a set of test vectors at +-6 and +-12 dB: all bands equal
(weight 2), every other band (both phases, both signs), each band alone, and 60 seeded smooth random curves quantised
to 0/+-6/+-12 dB. The error is minimised as a p-norm (p = 12, a smooth minimax) of the per-vector error plus 0.05 x
its RMS, subject to every (unclamped) section gain of the test vectors staying within +-20 dB. Neighbouring sliders
alternating at +-12 dB are not constrained: no bell sum follows a 24 dB swing between neighbours, a cap over them
cost 1.5-2 dB of accuracy on every other setting, and the clamp keeps them valid. They are reported (`alternating`).
Peaking-only layouts are evaluated from the first to the last band centre, layouts with shelf ends over 20 Hz-20 kHz.

Two subcommands:
- `solve [--out PATH]` designs every layout, prints a per-layout report (worst/RMS error per vector class, Q-bound
  hits, largest test section gain, compensation convergence, F and Q) and writes `graphic_designs.json`.
- `export [--designs PATH] [--out PATH]` reads that JSON only and writes `crates/audigma-dsp/src/eq/graphic_tables.rs`.

The solved values are committed in the JSON so that a numpy/scipy upgrade cannot change the shipped Qs silently; Rust
unit tests check the generated tables and the compensation against the JSON.
"""

import argparse
import json
import platform
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
DESIGNS_PATH = HERE / "graphic_designs.json"
TABLES_PATH = HERE.parent.parent / "crates" / "audigma-dsp" / "src" / "eq" / "graphic_tables.rs"
DESIGNS_SCHEMA = 2

# Layout names, in canonical order (JSON keys and Rust constants follow it).
LAYOUTS = ("4", "5", "6", "7", "8", "10", "15", "31", "10_winamp", "6_spotify")
SHELF_LAYOUTS = {"4": 4, "5": 5, "6": 6, "7": 7, "8": 8}
PLAIN_LAYOUTS = {"6_spotify"}  # slider = section gain, no compensation

# ISO 266 preferred 1/3-octave centres, 20 Hz-20 kHz; the octave and 2/3-octave sets are subsets.
ISO31 = [
    20.0,
    25.0,
    31.5,
    40.0,
    50.0,
    63.0,
    80.0,
    100.0,
    125.0,
    160.0,
    200.0,
    250.0,
    315.0,
    400.0,
    500.0,
    630.0,
    800.0,
    1000.0,
    1250.0,
    1600.0,
    2000.0,
    2500.0,
    3150.0,
    4000.0,
    5000.0,
    6300.0,
    8000.0,
    10000.0,
    12500.0,
    16000.0,
    20000.0,
]
ISO15 = ISO31[1:30:2]  # 25 Hz ... 16 kHz, every second third-octave centre
ISO10 = [31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0]  # ISO 266 octave centres
# Winamp's real band frequencies (Winamp's documentation); the skin labels 60/170/310 are wrong.
WINAMP = [70.0, 180.0, 320.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0]
# Spotify's band frequencies and the Qs of AutoEq's fit to Spotify's measured output (AutoEq wiki, "Custom
# Parametric EQ").
SPOTIFY = [60.0, 150.0, 400.0, 1000.0, 2400.0, 15000.0]
SPOTIFY_Q = [1.06, 1.01, 1.01, 1.08, 1.07, 0.48]

END_F = (80.0, 10000.0)  # fixed low-shelf / high-shelf F of layouts 4-8, Hz (a design choice, not solved)
PEAK_Q = (0.5, 12.0)  # peaking Q bounds
SHELF_Q = (0.3, 0.9)  # shelf Q bounds
WINAMP_Q0 = 1.5  # per-band Q start of 10_winamp
MIN_RATIO = 1.25  # neighbouring F ratio lower bound (layouts 4-8)
MAX_GAP = 1.5  # neighbouring log-F gap upper bound, relative to the mean log gap (layouts 4-8)
START_Q = {"p": 1.0, "l": 0.7, "h": 0.7}  # SLSQP start Q per type
SLSQP_OPTIONS = {"maxiter": 300, "ftol": 1e-8}
P_NORM = 12
RMS_WEIGHT = 0.05
GAINS = (-12.0, -6.0, 6.0, 12.0)  # slider values of the test vectors, dB (0 is implicit)
SMOOTH_CURVES = 60
SMOOTH_PEAKS = (6.0, 9.0, 12.0)
SMOOTH_SIGMA = 2.0  # band spacings, of the Gaussian smoothing kernel
VECTOR_SEED = 3
GRID_POINTS = 1500
SHELF_BAND_HZ = (20.0, 20000.0)  # evaluation range of layouts with shelf ends; also their extra control points
BOUND_TOL = 1e-3  # a Q within this of a bound counts as a bound hit
CLASSES = ("all", "every-other", "single", "smooth")
TYPE_NAME = {"p": "peaking", "l": "low-shelf", "h": "high-shelf"}
RUST_TYPE = {"peaking": "Peaking", "low-shelf": "LowShelf", "high-shelf": "HighShelf"}

# Compensation (mirrored by `audigma-dsp` `eq/graphic.rs`).
COMP_ITERATIONS = 6
UNIT_GAIN_BELOW_DB = 1e-3  # a band whose current gain is smaller is linearised at 1 dB
SECTION_GAIN_LIMITS = (-30.0, 20.0)  # the filter limits (`ParametricEq.md` §2); the clamp pins gains there
GAIN_STEPS_PER_DB = 100  # section gains are rounded to 1/100 dB
GAIN_CAP_DB = 20.0  # design constraint: |unclamped section gain| over the test vectors


def parameters():
    return {
        "p_norm": P_NORM,
        "rms_weight": RMS_WEIGHT,
        "test_gains_db": list(GAINS),
        "smooth_curves": SMOOTH_CURVES,
        "smooth_peaks_db": list(SMOOTH_PEAKS),
        "smooth_sigma_bands": SMOOTH_SIGMA,
        "vector_seed": VECTOR_SEED,
        "grid_points": GRID_POINTS,
        "shelf_eval_range_hz": list(SHELF_BAND_HZ),
        "end_freq_hz": list(END_F),
        "peaking_q_bounds": list(PEAK_Q),
        "shelf_q_bounds": list(SHELF_Q),
        "winamp_q_start": WINAMP_Q0,
        "min_freq_ratio": MIN_RATIO,
        "max_gap_vs_mean": MAX_GAP,
        "start_q": {"peaking": START_Q["p"], "shelf": START_Q["l"]},
        "slsqp_options": SLSQP_OPTIONS,
        "q_bound_tolerance": BOUND_TOL,
        "freq_rounding": "0.1 Hz below 100 Hz, 1 Hz from 100 Hz up",
        "compensation": {
            "iterations": COMP_ITERATIONS,
            "unit_gain_below_db": UNIT_GAIN_BELOW_DB,
            "section_gain_limits_db": list(SECTION_GAIN_LIMITS),
            "gain_steps_per_db": GAIN_STEPS_PER_DB,
            "shelf_extra_points_hz": list(SHELF_BAND_HZ),
            "gain_cap_db": GAIN_CAP_DB,
        },
    }


# ---------------------------------------------------------------------------------------------------------------
# Solver (numpy/scipy are imported lazily so that `export` needs neither)
# ---------------------------------------------------------------------------------------------------------------


def solve_all():
    import numpy as np
    import scipy
    from scipy.interpolate import PchipInterpolator
    from scipy.optimize import brentq, minimize, minimize_scalar

    # Analog prototype magnitudes in dB (`ParametricEq.md` §3), from |H|^2 in real arithmetic. `g` broadcasts
    # against `f` (e.g. gains of shape (V, 1) against frequencies of shape (P,)).
    def peak_db(f, f0, q, g):
        a = 10 ** (g / 40)
        w = f / f0
        x = (1 - w * w) ** 2
        return 10 * np.log10((x + (w * a / q) ** 2) / (x + (w / (a * q)) ** 2))

    def low_shelf_db(f, f0, q, g):
        a = 10 ** (g / 40)
        w = f / f0
        c = w * w * a / (q * q)
        return 10 * np.log10(a * a * ((a - w * w) ** 2 + c) / ((1 - a * w * w) ** 2 + c))

    def high_shelf_db(f, f0, q, g):
        a = 10 ** (g / 40)
        w = f / f0
        c = w * w * a / (q * q)
        return 10 * np.log10(a * a * ((1 - a * w * w) ** 2 + c) / ((a - w * w) ** 2 + c))

    mag = {"p": peak_db, "l": low_shelf_db, "h": high_shelf_db}

    def vectors(n):
        """Test slider vectors, weights and class labels."""
        rng = np.random.default_rng(VECTOR_SEED)
        v, w, c = [], [], []
        for a in (6.0, 12.0):
            for s in (1, -1):
                v.append([s * a] * n)
                w.append(2.0)
                c.append("all")
            for phase in (0, 1):
                for s in (1, -1):
                    v.append([s * a if i % 2 == phase else 0.0 for i in range(n)])
                    w.append(1.0)
                    c.append("every-other")
            for b in range(n):
                x = [0.0] * n
                x[b] = a
                v.append(x)
                w.append(1.0)
                c.append("single")
        half = 6
        kernel = np.exp(-0.5 * (np.arange(-half, half + 1) / SMOOTH_SIGMA) ** 2)
        for _ in range(SMOOTH_CURVES):
            x = np.convolve(rng.standard_normal(n + 2 * half), kernel, "same")[half : half + n]
            x = x / np.abs(x).max() * rng.choice(SMOOTH_PEAKS)
            v.append(list(np.clip(np.round(x / 6) * 6, -12, 12)))
            w.append(1.0)
            c.append("smooth")
        return np.array(v), np.array(w), np.array(c)

    def alternating(n, amplitudes=(6.0, 12.0)):
        """Neighbouring bands alternating at +-`amplitudes` dB."""
        return np.array([[s * a * (1 if i % 2 else -1) for i in range(n)] for a in amplitudes for s in (1, -1)])

    def response(types, freqs, q, f, g):
        """Cascade in dB on `f` for section gains `g` (V, N)."""
        out = np.zeros((g.shape[0], len(f)))
        for i, t in enumerate(types):
            out += mag[t](f, freqs[i], q[i], g[:, i : i + 1])
        return out

    def target(v, knots, f):
        lk = np.log(knots)
        lf = np.clip(np.log(f), lk[0], lk[-1])
        return PchipInterpolator(lk, v, axis=1)(lf)

    def shelf_knots(freqs):
        k = np.array(freqs, dtype=float)
        k[0] /= 2**0.5
        k[-1] *= 2**0.5
        return k

    def control_points(knots, shelf):
        k = np.asarray(knots, dtype=float)
        p = np.concatenate([k, np.sqrt(k[1:] * k[:-1])])
        if shelf:
            p = np.concatenate([p, SHELF_BAND_HZ])
        return np.sort(p)

    def basis(types, freqs, q, cp, g):
        """Linearised interaction matrices (V, P, N): band dB response at its current gain (within the section
        limits, so a diverging iterate cannot overflow), per dB."""
        u = np.clip(g, *SECTION_GAIN_LIMITS)
        u = np.where(np.abs(u) < UNIT_GAIN_BELOW_DB, 1.0, u)
        return np.stack([mag[t](cp, freqs[i], q[i], u[:, i : i + 1]) / u[:, i : i + 1] for i, t in enumerate(types)], 2)

    def clamp(b, t, g):
        """Pins gains outside the limits and re-solves the rest (normal equations), for one vector."""
        lo, hi = SECTION_GAIN_LIMITS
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

    def compensate(types, freqs, q, knots, shelf, v, with_clamp=True, iterations=COMP_ITERATIONS):
        """Section gains (V, N), unrounded, for slider vectors `v` (V, N)."""
        cp = control_points(knots, shelf)
        t = target(v, knots, cp)
        g = np.array(v, dtype=float)
        for _ in range(iterations):
            b = basis(types, freqs, q, cp, g)
            a = np.einsum("vpi,vpj->vij", b, b)
            rhs = np.einsum("vpi,vp->vi", b, t)
            g = np.linalg.solve(a, rhs[..., None])[..., 0]
        if with_clamp:
            lo, hi = SECTION_GAIN_LIMITS
            for k in np.nonzero(((g < lo) | (g > hi)).any(axis=1))[0]:
                g[k] = clamp(b[k], t[k], g[k])
        return g

    def round_gain(g):
        # Half away from zero, like Rust's `f64::round`.
        return np.sign(g) * np.floor(np.abs(g) * GAIN_STEPS_PER_DB + 0.5) / GAIN_STEPS_PER_DB

    class Problem:
        """One layout's evaluation: bands, knots, grid and test vectors."""

        def __init__(self, types, compensated, shelf, knots_of):
            self.types = types
            self.n = len(types)
            self.compensated = compensated
            self.shelf = shelf
            self.knots_of = knots_of
            self.v, self.w, self.c = vectors(self.n)
            self.alternating = alternating(self.n)

        def grid(self, freqs):
            if self.shelf:
                return np.geomspace(*SHELF_BAND_HZ, GRID_POINTS)
            return np.geomspace(freqs[0], freqs[-1], GRID_POINTS)

        def gains(self, freqs, q, v, with_clamp=True):
            if not self.compensated:
                return np.array(v, dtype=float)
            return compensate(self.types, freqs, q, self.knots_of(freqs), self.shelf, v, with_clamp)

        def errors(self, freqs, q, v, rounded=False):
            f = self.grid(freqs)
            g = self.gains(freqs, q, v)
            if rounded:
                g = round_gain(g)
            return response(self.types, freqs, q, f, g) - target(v, self.knots_of(freqs), f)

        def objective(self, freqs, q):
            e = self.errors(freqs, q, self.v)
            pn = (((np.abs(e) ** P_NORM).mean(axis=1) * self.w).sum() / self.w.sum()) ** (1 / P_NORM)
            return pn + RMS_WEIGHT * np.sqrt((e**2).mean())

        def slack(self, freqs, q):
            """Cap minus |unclamped section gain|, every test vector and band (>= 0 is feasible)."""
            if not self.compensated:
                return np.array([GAIN_CAP_DB])
            return GAIN_CAP_DB - np.abs(self.gains(freqs, q, self.v, with_clamp=False)).ravel()

        def report(self, freqs, q):
            """Worst/RMS per test class, plus `alternating` (informational, not in the objective), with the
            gains as they ship (clamped, rounded)."""

            def stats(e):
                return {"worst_db": float(np.abs(e).max()), "rms_db": float(np.sqrt((e**2).mean()))}

            e = self.errors(freqs, q, self.v, rounded=True)
            out = {k: stats(e[self.c == k]) for k in CLASSES}
            out["alternating"] = stats(self.errors(freqs, q, self.alternating, rounded=True))
            return out

        def max_section_gain(self, freqs, q):
            return float(np.abs(self.gains(freqs, q, self.v, with_clamp=False)).max())

        def convergence(self, freqs, q):
            """Largest change of an unclamped section gain (test and alternating vectors) from one more iteration:
            the fixed count is enough."""
            v = np.concatenate([self.v, self.alternating])
            args = (self.types, freqs, q, self.knots_of(freqs), self.shelf, v, False)
            last = compensate(*args, iterations=COMP_ITERATIONS + 1)
            return float(np.abs(last - compensate(*args)).max())

        def golden(self, freqs, q):
            """Slider vectors and their unrounded section gains, for the Rust test."""
            picks = [self.v[self.c == k][j] for k, j in (("all", 0), ("every-other", 0), ("single", 0))]
            picks += [self.v[self.c == "smooth"][j] for j in range(3)]
            picks.append(self.alternating[-1])
            sl = np.array(picks)
            g = self.gains(freqs, q, sl)
            return [{"sliders": [float(x) for x in s], "gains_db": [float(x) for x in r]} for s, r in zip(sl, g)]

    def bound_hits(types, q):
        hits = []
        for i, t in enumerate(types):
            lo, hi = PEAK_Q if t == "p" else SHELF_Q
            if abs(q[i] - lo) < BOUND_TOL or abs(q[i] - hi) < BOUND_TOL:
                hits.append(i)
        return hits

    def round_f(x):
        return round(float(x), 1) if x < 100 else float(round(x))

    def entry(method, prob, freqs, q):
        out = {
            "method": method,
            "compensated": prob.compensated,
            "bands": [
                {"type": TYPE_NAME[t], "freq_hz": float(freqs[i]), "q": float(q[i])} for i, t in enumerate(prob.types)
            ],
            "report": prob.report(freqs, q),
            "q_bound_hits": bound_hits(prob.types, q),
        }
        if prob.compensated:
            out["max_section_gain_db"] = prob.max_section_gain(freqs, q)
            out["convergence_db"] = prob.convergence(freqs, q)
            out["golden"] = prob.golden(freqs, q)
        return out

    def peaking(n, compensated=True):
        return Problem(["p"] * n, compensated, False, lambda freqs: np.asarray(freqs, dtype=float))

    def shared_q(centres):
        freqs = np.array(centres)
        prob = peaking(len(centres))
        n = prob.n

        def slack(q):
            return prob.slack(freqs, np.full(n, q)).min()

        # The smallest Q above which the gain cap holds everywhere on a log grid, refined by bisection.
        grid = np.geomspace(*PEAK_Q, 200)
        bad = [i for i, q in enumerate(grid) if slack(q) < 0]
        if bad and bad[-1] == len(grid) - 1:
            sys.exit(f"no Q in {PEAK_Q} keeps the section gains within {GAIN_CAP_DB} dB")
        lo = brentq(slack, grid[bad[-1]], grid[bad[-1] + 1], xtol=1e-10) if bad else PEAK_Q[0]
        res = minimize_scalar(lambda q: prob.objective(freqs, np.full(n, q)), bounds=(lo, PEAK_Q[1]), method="bounded")
        return entry("shared-q", prob, freqs, np.full(n, float(res.x)))

    def per_band_q(centres):
        freqs = np.array(centres)
        prob = peaking(len(centres))
        n = prob.n
        res = minimize(
            lambda q: prob.objective(freqs, q),
            np.full(n, WINAMP_Q0),
            bounds=[PEAK_Q] * n,
            constraints=[{"type": "ineq", "fun": lambda q: prob.slack(freqs, q)}],
            method="SLSQP",
            options=SLSQP_OPTIONS,
        )
        return entry("per-band-q", prob, freqs, res.x)

    def fixed(centres, qs):
        # Informational only: PCHIP through the sliders is not a meaningful target across Spotify's 2.4-15 kHz gap,
        # so this report must not be used as a gate.
        prob = peaking(len(centres), compensated=False)
        return entry("fixed", prob, np.array(centres), np.array(qs))

    def shelf_layout(n):
        types = ["l"] + ["p"] * (n - 2) + ["h"]
        prob = Problem(types, True, True, shelf_knots)
        lo, hi = np.log(END_F[0]), np.log(END_F[1])

        def logs(x):
            return np.concatenate([[lo], x[: n - 2], [hi]])

        def unpack(x):
            # SLSQP may probe points that violate the spacing constraints; hold the knots at least MIN_RATIO apart
            # there (ordered, and never so close that the compensation is singular). Feasible points are unchanged.
            lf = logs(x)
            for i in range(1, n):
                lf[i] = max(lf[i], lf[i - 1] + np.log(MIN_RATIO))
            return np.exp(lf), x[n - 2 :]

        mean_gap = (hi - lo) / (n - 1)
        x0 = np.concatenate([np.linspace(lo, hi, n)[1:-1], [START_Q[t] for t in types]])
        q_bounds = [PEAK_Q if t == "p" else SHELF_Q for t in types]
        bounds = [(lo, hi)] * (n - 2) + q_bounds
        cons = [
            {"type": "ineq", "fun": lambda x: np.diff(logs(x)) - np.log(MIN_RATIO)},
            {"type": "ineq", "fun": lambda x: MAX_GAP * mean_gap - np.diff(logs(x))},
            {"type": "ineq", "fun": lambda x: prob.slack(*unpack(x))},
        ]
        r = minimize(
            lambda x: prob.objective(*unpack(x)),
            x0,
            bounds=bounds,
            constraints=cons,
            method="SLSQP",
            options=SLSQP_OPTIONS,
        )
        freqs, q = unpack(r.x)
        fr = np.array([round_f(x) for x in freqs])
        q = minimize(
            lambda q_: prob.objective(fr, q_),
            q,
            bounds=q_bounds,
            constraints=[{"type": "ineq", "fun": lambda q_: prob.slack(fr, q_)}],
            method="SLSQP",
            options=SLSQP_OPTIONS,
        ).x
        return entry("f-and-q", prob, fr, q)

    layouts = {}
    for name in LAYOUTS:
        t0 = time.time()
        if name in SHELF_LAYOUTS:
            layouts[name] = shelf_layout(SHELF_LAYOUTS[name])
        elif name == "10":
            layouts[name] = shared_q(ISO10)
        elif name == "15":
            layouts[name] = shared_q(ISO15)
        elif name == "31":
            layouts[name] = shared_q(ISO31)
        elif name == "10_winamp":
            layouts[name] = per_band_q(WINAMP)
        else:
            layouts[name] = fixed(SPOTIFY, SPOTIFY_Q)
        print_layout(name, layouts[name], time.time() - t0)

    versions = {"python": platform.python_version(), "numpy": np.__version__, "scipy": scipy.__version__}
    return {
        "schema": DESIGNS_SCHEMA,
        "generated_by": "tools/design/design_graphic.py",
        "versions": versions,
        "parameters": parameters(),
        "layouts": layouts,
    }


def print_layout(name, d, seconds):
    bands = d["bands"]
    kind = "compensated" if d["compensated"] else "plain"
    print(f"\nlayout {name} ({d['method']}, {kind}, {len(bands)} bands)  [{seconds:.0f}s]  (class: worst/rms dB)")
    print("  " + "  ".join(f"{k}={v['worst_db']:.2f}/{v['rms_db']:.2f}" for k, v in d["report"].items()))
    hits = d["q_bound_hits"]
    gain = (
        f"  max section gain {d['max_section_gain_db']:.1f} dB, convergence {d['convergence_db']:.1e} dB"
        if d["compensated"]
        else ""
    )
    print(f"  Q-bound hits: {hits if hits else 'none'}{gain}")
    print(f"  F={[b['freq_hz'] for b in bands]}")
    print(f"  Q={[round(b['q'], 3) for b in bands]}")


# ---------------------------------------------------------------------------------------------------------------
# Rust export
# ---------------------------------------------------------------------------------------------------------------

HEADER = """\
//! Graphical EQ band layouts (`docs/processing/ParametricEq.md` §10).
//! Generated by `tools/design/design_graphic.py export` from `tools/design/graphic_designs.json`; do not edit.

use super::EqFilterType;
use super::graphic::GraphicBand;
"""


def rust_tables(data):
    out = [HEADER]
    for name in LAYOUTS:
        rows = []
        for b in data["layouts"][name]["bands"]:
            ty = RUST_TYPE[b["type"]]
            rows.append(
                f"    GraphicBand {{ filter_type: EqFilterType::{ty}, "
                f"freq_hz: {float(b['freq_hz'])!r}, q: {float(b['q'])!r} }},\n"
            )
        out.append(f"pub(super) const LAYOUT_{name.upper()}: &[GraphicBand] = &[\n{''.join(rows)}];\n")
    return "\n".join(out)


def export(designs, out):
    data = json.loads(designs.read_text())
    if list(data["layouts"]) != list(LAYOUTS):
        sys.exit(f"{designs}: layouts {list(data['layouts'])} are not {list(LAYOUTS)}")
    out.write_text(rust_tables(data))
    print(f"Wrote {out}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="command", required=True)
    p_solve = sub.add_parser("solve", help="design every layout and write the JSON")
    p_solve.add_argument("--out", type=Path, default=DESIGNS_PATH)
    p_export = sub.add_parser("export", help="write the Rust tables from the JSON")
    p_export.add_argument("--designs", type=Path, default=DESIGNS_PATH)
    p_export.add_argument("--out", type=Path, default=TABLES_PATH)
    args = ap.parse_args()

    if args.command == "solve":
        data = solve_all()
        args.out.write_text(json.dumps(data, indent=1) + "\n")
        print(f"\nWrote {args.out}")
    else:
        export(args.designs, args.out)


if __name__ == "__main__":
    main()
