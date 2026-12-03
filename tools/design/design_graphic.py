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
user only moves gains. This script designs those layouts: ten of them, `4`-`8` (low-shelf, peaking bands, high-shelf),
`10`/`15`/`31` (ISO 266 centres, one shared Q), `10_winamp` (Winamp's band frequencies, a Q per band) and
`6_spotify` (Spotify's frequencies with fixed Qs, never solved).

Objective. The slider gains are interpolated (PCHIP over log-frequency, through the gains at the band centres) into
the curve the user expects; the layout's Q (and, for `4`-`8`, interior F) is chosen so the analog RBJ cascade
(`ParametricEq.md` §3 magnitudes) follows that curve on a set of test vectors at +-6 and +-12 dB: all bands equal
(weight 2), every other band (both phases, both signs), each band alone, and 60 seeded smooth random curves quantised
to 0/+-6/+-12 dB. The error is minimised as a p-norm (p = 12, a smooth minimax) of the per-vector error plus 0.05 x
its RMS. Peaking-only layouts are evaluated from the first to the last band centre. Layouts with shelf ends are
evaluated over 20 Hz-20 kHz with the target held flat beyond the end knots, and the end knots sit half an octave
outward of the shelves' F: a shelf's slider means its plateau gain.

Two subcommands:
- `solve [--out PATH]` designs every layout, prints a per-layout report (worst/RMS error per vector class, Q-bound
  hits, F and Q) and writes `graphic_designs.json`.
- `export [--designs PATH] [--out PATH]` reads that JSON only and writes `crates/audigma-dsp/src/eq/graphic_tables.rs`.

The solved values are committed in the JSON so that a numpy/scipy upgrade cannot change the shipped Qs silently; a
Rust unit test checks the generated tables against the JSON.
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
DESIGNS_SCHEMA = 1

# Layout names, in canonical order (JSON keys and Rust constants follow it).
LAYOUTS = ("4", "5", "6", "7", "8", "10", "15", "31", "10_winamp", "6_spotify")
SHELF_LAYOUTS = {"4": 4, "5": 5, "6": 6, "7": 7, "8": 8}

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
GAINS = (-12.0, -6.0, 6.0, 12.0)  # slider gains of the test vectors, dB (0 is implicit)
SMOOTH_CURVES = 60
SMOOTH_PEAKS = (6.0, 9.0, 12.0)
SMOOTH_SIGMA = 2.0  # band spacings, of the Gaussian smoothing kernel
VECTOR_SEED = 3
GRID_POINTS = 1500
SHELF_BAND_HZ = (20.0, 20000.0)  # evaluation range of layouts with shelf ends
BOUND_TOL = 1e-3  # a Q within this of a bound counts as a bound hit
CLASSES = ("all", "every-other", "single", "smooth")
TYPE_NAME = {"p": "peaking", "l": "low-shelf", "h": "high-shelf"}
RUST_TYPE = {"peaking": "Peaking", "low-shelf": "LowShelf", "high-shelf": "HighShelf"}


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
    }


# ---------------------------------------------------------------------------------------------------------------
# Solver (numpy/scipy are imported lazily so that `export` needs neither)
# ---------------------------------------------------------------------------------------------------------------


def solve_all():
    import numpy as np
    import scipy
    from scipy.interpolate import PchipInterpolator
    from scipy.optimize import minimize, minimize_scalar

    def peak_db(f, f0, q, g):
        a = 10 ** (g / 40)
        s = 1j * f / f0
        return 20 * np.log10(np.abs((s * s + s * a / q + 1) / (s * s + s / (a * q) + 1)))

    def low_shelf_db(f, f0, q, g):
        a = 10 ** (g / 40)
        s = 1j * f / f0
        r = np.sqrt(a)
        return 20 * np.log10(np.abs(a * (s * s + s * r / q + a) / (a * s * s + s * r / q + 1)))

    def high_shelf_db(f, f0, q, g):
        a = 10 ** (g / 40)
        s = 1j * f / f0
        r = np.sqrt(a)
        return 20 * np.log10(np.abs(a * (a * s * s + s * r / q + 1) / (s * s + s * r / q + a)))

    mag = {"p": peak_db, "l": low_shelf_db, "h": high_shelf_db}

    def vectors(n):
        """Test gain vectors, weights and class labels."""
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

    def response(types, freqs, q, f, v):
        out = np.zeros((v.shape[0], len(f)))
        for g in GAINS:
            table = np.array([mag[t](f, freqs[i], q[i], g) for i, t in enumerate(types)])
            out += (v == g).astype(float) @ table
        return out

    def target(v, knots, f):
        lk = np.log(knots)
        lf = np.clip(np.log(f), lk[0], lk[-1])
        return np.array([PchipInterpolator(lk, row)(lf) for row in v])

    def shelf_knots(freqs):
        k = np.array(freqs, dtype=float)
        k[0] /= 2**0.5
        k[-1] *= 2**0.5
        return k

    def objective(types, freqs, q, f, v, w, tgt):
        e = response(types, freqs, q, f, v) - tgt
        pn = (((np.abs(e) ** P_NORM).mean(axis=1) * w).sum() / w.sum()) ** (1 / P_NORM)
        return pn + RMS_WEIGHT * np.sqrt((e**2).mean())

    def report(types, freqs, q, f, v, c, tgt):
        e = response(types, freqs, q, f, v) - tgt
        return {
            k: {"worst_db": float(np.abs(e[c == k]).max()), "rms_db": float(np.sqrt((e[c == k] ** 2).mean()))}
            for k in CLASSES
        }

    def bound_hits(types, q):
        hits = []
        for i, t in enumerate(types):
            lo, hi = PEAK_Q if t == "p" else SHELF_Q
            if abs(q[i] - lo) < BOUND_TOL or abs(q[i] - hi) < BOUND_TOL:
                hits.append(i)
        return hits

    def reach_db(types, freqs, q):
        f = np.geomspace(*SHELF_BAND_HZ, GRID_POINTS)
        best = np.array([mag[t](f, freqs[i], q[i], 12.0) for i, t in enumerate(types)]).max(axis=0)
        return float(best.min())

    def round_f(x):
        return round(float(x), 1) if x < 100 else float(round(x))

    def entry(method, types, freqs, q, f, v, c, tgt, **extra):
        return {
            "method": method,
            "bands": [
                {"type": TYPE_NAME[t], "freq_hz": float(freqs[i]), "q": float(q[i])} for i, t in enumerate(types)
            ],
            "report": report(types, freqs, q, f, v, c, tgt),
            "q_bound_hits": bound_hits(types, q),
            **extra,
        }

    def peaking_grid(centres):
        return np.geomspace(centres[0], centres[-1], GRID_POINTS)

    def shared_q(centres):
        n = len(centres)
        types = ["p"] * n
        f = peaking_grid(centres)
        v, w, c = vectors(n)
        tgt = target(v, centres, f)
        res = minimize_scalar(
            lambda q: objective(types, centres, np.full(n, q), f, v, w, tgt), bounds=PEAK_Q, method="bounded"
        )
        return entry("shared-q", types, centres, np.full(n, float(res.x)), f, v, c, tgt)

    def per_band_q(centres):
        n = len(centres)
        types = ["p"] * n
        f = peaking_grid(centres)
        v, w, c = vectors(n)
        tgt = target(v, centres, f)
        res = minimize(
            lambda q: objective(types, centres, q, f, v, w, tgt),
            np.full(n, WINAMP_Q0),
            bounds=[PEAK_Q] * n,
            method="L-BFGS-B",
        )
        return entry("per-band-q", types, centres, res.x, f, v, c, tgt)

    def fixed(centres, qs):
        # Informational only: PCHIP through the slider gains is not a meaningful target across Spotify's 2.4-15 kHz
        # gap, so this report must not be used as a gate.
        n = len(centres)
        types = ["p"] * n
        f = peaking_grid(centres)
        v, w, c = vectors(n)
        tgt = target(v, centres, f)
        return entry("fixed", types, centres, np.array(qs), f, v, c, tgt)

    def shelf_layout(n):
        types = ["l"] + ["p"] * (n - 2) + ["h"]
        f = np.geomspace(*SHELF_BAND_HZ, GRID_POINTS)
        v, w, c = vectors(n)
        lo, hi = np.log(END_F[0]), np.log(END_F[1])

        def logs(x):
            return np.concatenate([[lo], x[: n - 2], [hi]])

        def unpack(x):
            return np.exp(logs(x)), x[n - 2 :]

        def obj(x):
            freqs, q = unpack(x)
            return objective(types, freqs, q, f, v, w, target(v, shelf_knots(freqs), f))

        mean_gap = (hi - lo) / (n - 1)
        x0 = np.concatenate([np.linspace(lo, hi, n)[1:-1], [START_Q[t] for t in types]])
        q_bounds = [PEAK_Q if t == "p" else SHELF_Q for t in types]
        bounds = [(lo, hi)] * (n - 2) + q_bounds
        cons = [
            {"type": "ineq", "fun": lambda x: np.diff(logs(x)) - np.log(MIN_RATIO)},
            {"type": "ineq", "fun": lambda x: MAX_GAP * mean_gap - np.diff(logs(x))},
        ]
        r = minimize(obj, x0, bounds=bounds, constraints=cons, method="SLSQP", options=SLSQP_OPTIONS)
        freqs, q = unpack(r.x)
        fr = np.array([round_f(x) for x in freqs])
        tgt = target(v, shelf_knots(fr), f)
        q = minimize(lambda q_: objective(types, fr, q_, f, v, w, tgt), q, bounds=q_bounds, method="L-BFGS-B").x
        return entry("f-and-q", types, fr, q, f, v, c, tgt, reach_db=reach_db(types, fr, q))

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
    print(f"\nlayout {name} ({d['method']}, {len(bands)} bands)  [{seconds:.0f}s]  (class: worst/rms dB)")
    print("  " + "  ".join(f"{k}={d['report'][k]['worst_db']:.2f}/{d['report'][k]['rms_db']:.2f}" for k in CLASSES))
    hits = d["q_bound_hits"]
    print(
        f"  Q-bound hits: {hits if hits else 'none'}" + (f"  reach {d['reach_db']:.1f} dB" if "reach_db" in d else "")
    )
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
