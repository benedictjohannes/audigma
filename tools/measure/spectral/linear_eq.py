"""Linear-phase EQ family: the rendered FIR against the analog prototype (harness mode `eq-impulse --eq-phase linear`).

A unit impulse runs through the engine's linear EQ state (`ConvolverState` with the chain's FIR, in blocks) for one filter
at a time; the FFT of the response is compared with `scipy.signal.freqs` of the RBJ analog prototype, the target
`EqFilter::prototype_magnitude` and the FIR are held to. The matrix is the parametric EQ's (every type x f_c x Q x gain) at
the 44.1 and 48 kHz families, the two the bound is stated for; all-pass has `|H| = 1` and renders to nothing, so it is not
in it. No corner clamp applies in linear mode: the prototype is sampled exactly up to Nyquist.

Bounds (worst |measured - prototype| in dB, 20 Hz-20 kHz, points where the prototype is below -60 dB excluded):
0.1 dB for `fc / Q >= 40 Hz`; for `20 <= fc / Q < 40` Hz and for high/low-pass with `fc / Q >= 20` the per-family figure
(0.3 dB at 44.1 kHz, 0.35 dB at 48 kHz). A filter with `fc / Q < 20 Hz` has no bound (it gets a validation warning in the
daemon) and is reported by class, as is the notch, whose null the FIR cannot reach (the -60 dB exclusion does not cover the
finite depth). Further checks: the Type I symmetry of the response about its delay `D`, the harness's analytic target
against this module's prototype (a check of the scipy side), and the auto-preamp.
"""

import os
from concurrent.futures import ThreadPoolExecutor

import numpy as np

from .common import Section, run_harness
from .linear import load_f64
from .parametric_eq import (
    BAND_HI_HZ,
    BAND_LO_HZ,
    FLOOR_DB,
    GRID_POINTS,
    PREAMP_CUT,
    PREAMP_OVERLAY,
    PREAMP_PRIMARY,
    REFINE_POINTS,
    _matrix,
    _spec,
    _spectrum,
    prototype_db,
)

RATES = [44_100, 48_000]
# Per-family bound for 20 <= fc/Q < 40 Hz and for high/low-pass (dB).
FAMILY_TOL_DB = {44_100: 0.3, 48_000: 0.35}
WIDE_TOL_DB = 0.1
WIDE_BANDWIDTH_HZ = 40.0
NARROW_BANDWIDTH_HZ = 20.0
# The FIR is symmetric about its delay D up to FFT round-off, relative to the response's peak.
SYMMETRY_TOL = 1e-9
# Harness analytic target vs this module's scipy prototype at the harness's check bins (relative to the peak).
TARGET_TOL = 1e-9
# Auto-preamp: the realised peak of the FIR may not exceed 0 dB, and the guard keeps it within a fraction of a dB below.
PREAMP_OVER_TOL_DB = 1e-6
PREAMP_UNDER_TOL_DB = 0.25
CLASSES = ["bw >= 40 Hz", "20 <= bw < 40 Hz", "high/low-pass, bw >= 20 Hz", "bw < 20 Hz (no bound)", "notch (no bound)"]


def _matrix_linear():
    return [c for c in _matrix() if c[0] != "all-pass"]


def _class(t, f, q):
    if t == "notch":
        return 4
    bw = f / q
    if bw < NARROW_BANDWIDTH_HZ:
        return 3
    if t in ("low-pass", "high-pass"):
        return 2
    return 0 if bw >= WIDE_BANDWIDTH_HZ else 1


def bound(cls, fs):
    return {0: WIDE_TOL_DB, 1: FAMILY_TOL_DB[fs], 2: FAMILY_TOL_DB[fs], 3: None, 4: None}[cls]


def _symmetry(h, delay):
    """Largest |h[D + k] - h[D - k]| relative to the peak of |h|."""
    k = min(delay, len(h) - 1 - delay)
    left = h[delay - k : delay][::-1]
    right = h[delay + 1 : delay + 1 + k]
    return float(np.max(np.abs(left - right)) / max(np.max(np.abs(h)), 1e-300))


def _target_dev(meta, t, f, q, g, fs):
    """Largest |harness analytic target - scipy prototype| at the harness's check bins, relative to the peak."""
    bins = np.asarray(meta["check_bins"])
    freqs = bins * fs / meta["frames"]
    proto = 10 ** (prototype_db(t, f, q, g, freqs) / 20)
    lib = np.asarray(meta["check_mag"][0])
    return float(np.max(np.abs(proto - lib)) / max(np.max(lib), 1e-300))


def _measure_one(harness_bin, case, fs):
    t, f, q, g = case
    stem = f"eqlin_{fs}_{t}_{f}_{q}_{g}"
    meta, bin_out = run_harness(
        harness_bin,
        stem,
        # Preamp 0 dB: the filter alone (the preamp is checked separately below).
        [
            "--mode",
            "eq-impulse",
            "--eq-phase",
            "linear",
            "--rate-hz",
            str(fs),
            "--filters",
            _spec(t, f, q, g),
            "--preamp",
            "0",
        ],
        with_bin=True,
    )
    h = load_f64(bin_out)
    bin_out.unlink()
    freqs, mag = _spectrum(h, fs)
    grid = np.geomspace(BAND_LO_HZ, BAND_HI_HZ, GRID_POINTS)
    refine = np.geomspace(max(BAND_LO_HZ, f / 4), min(BAND_HI_HZ, f * 4), REFINE_POINTS)
    idx = np.unique(
        np.clip(np.rint(np.concatenate([grid, refine]) / (freqs[1] - freqs[0])).astype(int), 1, len(freqs) - 1)
    )
    fr = freqs[idx]
    with np.errstate(divide="ignore"):
        meas_db = 20 * np.log10(mag[idx])
    proto = prototype_db(t, f, q, g, fr)
    err = np.abs(meas_db - proto)
    err[proto < FLOOR_DB] = np.nan
    i = int(np.nanargmax(err))
    return {
        "case": case,
        "fs": fs,
        "cls": _class(t, f, q),
        "err": float(err[i]),
        "at": float(fr[i]),
        "compiled": meta["compiled"],
        "symmetry": _symmetry(h, meta["delay_samples"]),
        "target": _target_dev(meta, t, f, q, g, fs),
        "delay": meta["delay_samples"],
        "frames": meta["frames"],
    }


def _preamp_check(harness_bin, fs, label, args):
    stem = f"eqlin_preamp_{label}_{fs}"
    meta, bin_out = run_harness(
        harness_bin,
        stem,
        ["--mode", "eq-impulse", "--eq-phase", "linear", "--rate-hz", str(fs), "--positions", "FL,FR", *args],
        with_bin=True,
    )
    h = load_f64(bin_out).reshape(2, meta["frames"])
    bin_out.unlink()
    peak = max(20 * np.log10(np.max(_spectrum(h[ch], fs)[1])) for ch in range(2))
    return {"fs": fs, "label": label, "preamp_db": meta["preamp_db"], "measured_peak_db": float(peak)}


def run(harness_bin):
    print("\n=== Linear-phase EQ: rendered FIR vs analog prototype (eq-impulse --eq-phase linear) ===")
    cases = [(c, fs) for fs in RATES for c in _matrix_linear()]
    with ThreadPoolExecutor(max_workers=os.cpu_count() or 4) as pool:
        records = list(pool.map(lambda cf: _measure_one(harness_bin, *cf), cases))
    for fs in RATES:
        for cls, name in enumerate(CLASSES):
            errs = [r["err"] for r in records if r["fs"] == fs and r["cls"] == cls]
            if errs:
                print(f"  {fs / 1000:g} kHz, {name}: worst {max(errs):.3f} dB over {len(errs)} filters")
    preamp = []
    for fs in RATES:
        both = ["--filters", PREAMP_PRIMARY, "--overlay", PREAMP_OVERLAY]
        preamp.append(_preamp_check(harness_bin, fs, "boost", both))
        preamp.append(_preamp_check(harness_bin, fs, "cut", ["--filters", PREAMP_CUT]))
    return {"records": records, "preamp": preamp}


def _worst(records, fs, cls):
    rs = [r for r in records if r["fs"] == fs and r["cls"] == cls]
    return max(rs, key=lambda r: r["err"]) if rs else None


def _fmt_case(r):
    t, f, q, g = r["case"]
    gain = "" if g is None else f", {g:+g} dB"
    return f"{t} {f:g} Hz, Q {q:g}{gain}; at {r['at']:.0f} Hz"


def render(res):
    failures = []
    records, preamp = res["records"], res["preamp"]
    text = f"""
---

## Linear-phase EQ against the analog prototype

Measured through the engine's linear EQ state (harness mode `eq-impulse --eq-phase linear`): a unit impulse through one
rendered FIR in 1024-frame blocks, FFT zero padded to <= 0.5 Hz bins, against `scipy.signal.freqs` of the RBJ analog prototype
on {GRID_POINTS} log-spaced bins from {BAND_LO_HZ:g} Hz to {BAND_HI_HZ / 1000:g} kHz plus {REFINE_POINTS} within +-2 octaves of f_c.
Points where the prototype is below {FLOOR_DB:.0f} dB are excluded. Matrix per rate ({len(_matrix_linear())} filters): the parametric EQ's,
without all-pass. Error = |measured - prototype| in dB.

### Bounds

| Rate | Class | Worst (dB) | Bound (dB) | Worst case | Pass |
|---|---|---:|---:|---|:---:|
"""
    for fs in RATES:
        for cls, name in enumerate(CLASSES):
            r = _worst(records, fs, cls)
            if r is None:
                continue
            tol = bound(cls, fs)
            ok = tol is None or r["err"] <= tol
            if not ok:
                failures.append(f"Linear EQ vs prototype: {fs / 1000:g} kHz, {name}, {r['err']:.3f} dB > {tol:g} dB")
            text += (
                f"| {fs / 1000:g} kHz | {name} | {r['err']:.3f} | {'-' if tol is None else f'{tol:g}'} | "
                f"{_fmt_case(r)} | {'yes' if ok else '**NO**'} |\n"
            )

    missing = [r for r in records if not r["compiled"]]
    if missing:
        failures.append(f"Linear EQ: {len(missing)} matrix filter(s) compiled to no chain")
    sym = max(r["symmetry"] for r in records)
    ok = sym <= SYMMETRY_TOL
    if not ok:
        failures.append(f"Linear EQ: response asymmetric about D by {sym:.1e}")
    delay = {r["delay"] for r in records if r["fs"] in RATES}
    text += f"""
### Type I symmetry

The recorded response is symmetric about its delay `D` (one of {sorted(delay)} samples: `(N - 1) / 2` of the taps plus the block): largest
|h[D + k] - h[D - k]| relative to the peak **{sym:.1e}** (tolerance {SYMMETRY_TOL:g}): {"yes" if ok else "**NO**"}.
"""
    target = max(r["target"] for r in records)
    ok = target <= TARGET_TOL
    if not ok:
        failures.append(f"Linear EQ: harness target vs scipy prototype deviates by {target:.1e}")
    text += f"""
### Analytic target

The harness's `CompiledEq::magnitude` (the target the FIR is rendered from) against the scipy prototype at {512} log-spaced bins,
relative to the peak: **{target:.1e}** (tolerance {TARGET_TOL:g}): {"yes" if ok else "**NO**"}.
"""

    text += f"""
### Auto-preamp

Stereo chains: primary `{PREAMP_PRIMARY}` with overlay `{PREAMP_OVERLAY}` (`boost`) and the cut-only `{PREAMP_CUT}` (`cut`), preamp
`auto` (the guarded realised-FIR peak). Measured peak = largest |FFT| over both channels and every bin up to Nyquist. It may not
exceed 0 dB (by more than {PREAMP_OVER_TOL_DB:g} dB) and stays within {PREAMP_UNDER_TOL_DB} dB below it.

| Rate | Chain | Preamp (dB) | Measured peak (dB) | Pass |
|---|---|---:|---:|:---:|
"""
    for p in preamp:
        ok = -PREAMP_UNDER_TOL_DB <= p["measured_peak_db"] <= PREAMP_OVER_TOL_DB
        if p["label"] == "cut":
            ok = ok and p["measured_peak_db"] <= PREAMP_OVER_TOL_DB
        if not ok:
            failures.append(
                f"Linear EQ auto-preamp: {p['label']} at {p['fs']} Hz, peak {p['measured_peak_db']:+.4f} dB"
            )
        text += (
            f"| {p['fs'] / 1000:g} kHz | {p['label']} | {p['preamp_db']:+.4f} | {p['measured_peak_db']:+.6f} | "
            f"{'yes' if ok else '**NO**'} |\n"
        )
    return Section(text, failures)


def headline(res, failures):
    records = res["records"]
    worst = {fs: max((r["err"] for r in records if r["fs"] == fs and r["cls"] == 0), default=0.0) for fs in RATES}
    return (
        f"Worst 20 Hz-20 kHz error vs the analog prototype for fc/Q >= 40 Hz: {worst[44_100]:.2f} dB at 44.1 kHz, "
        f"{worst[48_000]:.2f} dB at 48 kHz; {len(failures)} failing check(s)"
    )
