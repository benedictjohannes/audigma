"""Parametric EQ family: the realised sections against the analog prototype (harness mode `eq-impulse`).

A unit impulse runs through `CompiledEq::process` (the production processing path, in blocks, per channel) for one
filter at a time; the FFT of the response is compared with `scipy.signal.freqs` of the RBJ analog prototype, the
response the realised chain is held to at every running rate (`audigma_dsp::eq`). Matrix: every type x f_c x Q x gain
at the six cascade input rates. Two method checks raise failures: the measured response must equal the library's own
realised |H| (`CompiledEq::magnitude`, written by the harness at FFT bins), and the auto-preamp must bring the measured
peak of a boosting chain to 0 dB (never above). The prototype tolerances below are stated from the results.
"""

import os
from concurrent.futures import ThreadPoolExecutor

import numpy as np
from scipy import signal

from .common import Section, run_harness
from .linear import load_f64

RATES = [44_100, 48_000, 88_200, 176_400, 352_800, 384_000]
TYPES = ["peaking", "low-shelf", "high-shelf", "low-pass", "high-pass", "notch", "all-pass"]
GAIN_TYPES = {"peaking", "low-shelf", "high-shelf"}
# Low, mid and high f_c; 20 kHz is clamped to 0.45 fs = 19 845 Hz at 44.1 kHz (at 48 kHz the clamp starts at 21.6 kHz,
# above the highest accepted freq_hz).
FREQS_HZ = [25, 1_000, 10_000, 15_000, 20_000]
QS = [0.1, 0.707, 4, 20]
# High-pass and notch add the transition into the overdamped range (Q < 0.5), where the upper real pole of a high
# f_c lies above Nyquist and is fitted rather than matched.
QS_EXTRA = {"high-pass": [0.3, 0.5], "notch": [0.3, 0.5]}
GAINS_DB = [-12, 6, 12]
BAND_LO_HZ = 20.0
BAND_HI_HZ = 20_000.0
# 44.1/48 kHz only: the part of the band away from Nyquist, stated separately.
MID_HI_HZ = 10_000.0
# Exclusion rule: points where the prototype is below -60 dB (stopbands, notch nulls) are not compared; there the dB
# error measures nothing audible and the notch null is -inf in both.
FLOOR_DB = -60.0
# Comparison points per record: log-spaced over 20 Hz..Nyquist plus a dense stretch of +-2 octaves around f_c.
GRID_POINTS = 3000
REFINE_POINTS = 800
# FFT zero padding: bin spacing at most this (Hz), so the low end and narrow resonances are resolved.
MAX_BIN_HZ = 0.5

# Prototype tolerances (dB, worst |measured - prototype| over the matrix) per rate and band, stated from the results of
# this report (2026-11-30, with the fitted real pole above Nyquist). At 44.1/48 kHz the error grows towards Nyquist
# (the band edge is 0.91/0.83 of Nyquist), so 20 Hz-10 kHz is stated too.
TOL_DB = {
    44_100: {"mid": 3.5, "band": 9.5, "above": 15.0},
    48_000: {"mid": 1.25, "band": 5.5, "above": 11.0},
    88_200: {"mid": 0.1, "band": 0.35, "above": 3.0},
    176_400: {"mid": None, "band": 0.07, "above": 1.5},
    352_800: {"mid": None, "band": 0.02, "above": 1.5},
    384_000: {"mid": None, "band": 0.02, "above": 1.5},
}
# A matrix filter erring by this much in 20 Hz-20 kHz at >= 88.2 kHz is listed for a decision (not hidden in TOL_DB).
ESCALATION_DB = 0.5
# Method checks: measured impulse FFT vs the library's realised |H| (relative to the record's peak gain), and the
# auto-preamp result.
METHOD_TOL = 1e-9
PREAMP_OVER_TOL_DB = 1e-6
PREAMP_UNDER_TOL_DB = 0.01

# Auto-preamp chains (stereo FL/FR): primary boosts that differ per channel, one resonant, one ultrasonic plateau, plus
# an overlay; and a cut-only chain (preamp 0).
PREAMP_PRIMARY = "peaking:60:0.7:6,peaking:3150:4:4@FL,high-shelf:10000:0.707:6@FR,low-pass:18000:2"
PREAMP_OVERLAY = "low-shelf:100:0.707:3,peaking:8000:2:-4"
PREAMP_CUT = "peaking:200:1:-6,high-shelf:8000:0.707:-3"
FIXED_PREAMP_DB = -2.5


def _matrix():
    cases = []
    for t in TYPES:
        gains = GAINS_DB if t in GAIN_TYPES else [None]
        for f in FREQS_HZ:
            for q in sorted(QS + QS_EXTRA.get(t, [])):
                for g in gains:
                    cases.append((t, f, q, g))
    return cases


def _spec(t, f, q, g):
    return f"{t}:{f}:{q}" + ("" if g is None else f":{g}")


def prototype_ba(t, f0, q, g):
    """RBJ analog prototype (b, a) in s (rad/s), w0 = 2 pi f0 (the library's `EqFilter::prototype_magnitude`)."""
    a_lin = 10 ** ((g or 0.0) / 40)
    sa = np.sqrt(a_lin)
    n, d = {
        "peaking": ([1, a_lin / q, 1], [1, 1 / (a_lin * q), 1]),
        "low-shelf": ([a_lin, a_lin * sa / q, a_lin * a_lin], [a_lin, sa / q, 1]),
        "high-shelf": ([a_lin * a_lin, a_lin * sa / q, a_lin], [1, sa / q, a_lin]),
        "low-pass": ([0, 0, 1], [1, 1 / q, 1]),
        "high-pass": ([1, 0, 0], [1, 1 / q, 1]),
        "notch": ([1, 0, 1], [1, 1 / q, 1]),
        "all-pass": ([1, -1 / q, 1], [1, 1 / q, 1]),
    }[t]
    w0 = 2 * np.pi * f0
    scale = np.array([1 / w0**2, 1 / w0, 1.0])
    return np.array(n, float) * scale, np.array(d, float) * scale


def prototype_db(t, f0, q, g, freqs):
    b, a = prototype_ba(t, f0, q, g)
    _, h = signal.freqs(b, a, worN=2 * np.pi * np.asarray(freqs, float))
    with np.errstate(divide="ignore"):
        return 20 * np.log10(np.abs(h))


def _spectrum(h, fs):
    """|FFT| of a real impulse response zero padded to <= MAX_BIN_HZ bins: (freqs, magnitude)."""
    n = 1 << int(np.ceil(np.log2(max(len(h), fs / MAX_BIN_HZ))))
    return np.fft.rfftfreq(n, 1 / fs), np.abs(np.fft.rfft(h, n))


def _method_dev(h, meta, ch=0):
    """Largest |FFT(h) - library |H|| at the harness's check bins, relative to the largest library |H|."""
    spec = np.abs(np.fft.rfft(h, meta["frames"]))
    bins = np.asarray(meta["check_bins"])
    lib = np.asarray(meta["check_mag"][ch])
    return float(np.max(np.abs(spec[bins] - lib)) / max(np.max(lib), 1e-300))


def _measure_one(harness_bin, case, fs):
    t, f, q, g = case
    stem = f"eq_{fs}_{t}_{f}_{q}_{g}"
    meta, bin_out = run_harness(
        harness_bin,
        stem,
        # Preamp 0 dB: the section alone (the preamp is checked separately below).
        ["--mode", "eq-impulse", "--rate-hz", str(fs), "--filters", _spec(t, f, q, g), "--preamp", "0"],
        with_bin=True,
    )
    h = load_f64(bin_out)
    bin_out.unlink()
    method = _method_dev(h, meta)
    flt = meta["filters"][0]
    fc = flt["design_freq_hz"]
    freqs, mag = _spectrum(h, fs)
    nyq = fs / 2
    grid = np.geomspace(BAND_LO_HZ, nyq, GRID_POINTS)
    refine = np.geomspace(max(BAND_LO_HZ, fc / 4), min(nyq, fc * 4), REFINE_POINTS)
    idx = np.unique(
        np.clip(np.rint(np.concatenate([grid, refine]) / (freqs[1] - freqs[0])).astype(int), 1, len(freqs) - 1)
    )
    fr = freqs[idx]
    with np.errstate(divide="ignore"):
        meas_db = 20 * np.log10(mag[idx])
    proto = prototype_db(t, fc, q, g, fr)
    err = np.abs(meas_db - proto)
    err[proto < FLOOR_DB] = np.nan
    res = {"case": case, "fs": fs, "fc": fc, "clamped": flt["clamped"], "method": method, "frames": meta["frames"]}
    for region, mask in (("mid", fr <= MID_HI_HZ), ("band", fr <= BAND_HI_HZ), ("above", fr > BAND_HI_HZ)):
        e = err[mask]
        if mask.any() and np.isfinite(e).any():
            i = int(np.nanargmax(e))
            res[region] = (float(e[i]), float(fr[mask][i]))
        else:
            res[region] = None
    return res


def _preamp_check(harness_bin, fs, label, args, fixed=None):
    stem = f"eq_preamp_{label}_{fs}"
    cmd = ["--mode", "eq-impulse", "--rate-hz", str(fs), "--positions", "FL,FR", *args]
    if fixed is not None:
        cmd += ["--preamp", str(fixed)]
    meta, bin_out = run_harness(harness_bin, stem, cmd, with_bin=True)
    h = load_f64(bin_out).reshape(2, meta["frames"])
    bin_out.unlink()
    peak = max(20 * np.log10(np.max(_spectrum(h[ch], fs)[1])) for ch in range(2))
    method = max(_method_dev(h[ch], meta, ch) for ch in range(2))
    return {
        "fs": fs,
        "label": label,
        "preamp_db": meta["preamp_db"],
        "peak_gain_db": meta["peak_gain_db"],
        "overlay_active": meta["overlay_active"],
        "measured_peak_db": float(peak),
        "method": method,
        "fixed": fixed,
    }


def run(harness_bin):
    print("\n=== Parametric EQ: realised sections vs analog prototype (CompiledEq) ===")
    cases = [(c, fs) for fs in RATES for c in _matrix()]
    with ThreadPoolExecutor(max_workers=os.cpu_count() or 4) as pool:
        records = list(pool.map(lambda cf: _measure_one(harness_bin, *cf), cases))
    for fs in RATES:
        band = max((r["band"][0] for r in records if r["fs"] == fs and r["band"]), default=0.0)
        print(f"  {fs / 1000:g} kHz: worst 20 Hz-20 kHz error {band:.3f} dB over {len(_matrix())} filters")
    preamp = []
    for fs in RATES:
        both = ["--filters", PREAMP_PRIMARY, "--overlay", PREAMP_OVERLAY]
        preamp.append(_preamp_check(harness_bin, fs, "boost", both))
        preamp.append(_preamp_check(harness_bin, fs, "fixed", both, fixed=FIXED_PREAMP_DB))
        preamp.append(_preamp_check(harness_bin, fs, "cut", ["--filters", PREAMP_CUT]))
    return {"records": records, "preamp": preamp}


def _fmt_case(r, region):
    t, f, q, g = r["case"]
    err, at = r[region]
    fc = f"{f:g} Hz" + (f" (clamped to {r['fc']:g})" if r["clamped"] else "")
    gain = "" if g is None else f", {g:+g} dB"
    return f"{err:.3f}", f"{fc}, Q {q:g}{gain}; at {at / 1000:.2f} kHz"


def worst_by(records, region):
    """{(type, fs): record with the largest error in `region`}."""
    out = {}
    for r in records:
        if r[region] is None:
            continue
        key = (r["case"][0], r["fs"])
        if key not in out or r[region][0] > out[key][region][0]:
            out[key] = r
    return out


def escalations(records):
    return [r for r in records if r["fs"] >= 88_200 and r["band"] is not None and r["band"][0] >= ESCALATION_DB]


def render(res):
    failures = []
    records, preamp = res["records"], res["preamp"]
    n_filters = len(_matrix())
    text = f"""
---

## Parametric EQ against the analog prototype

Measured through `CompiledEq::process` (harness mode `eq-impulse`): a unit impulse through one filter at the running rate, processed
in 1024-frame blocks, recorded until it decays below 1e-15 (up to the next power of two), FFT zero padded to <= {MAX_BIN_HZ} Hz bins.
Compared with `scipy.signal.freqs` of the RBJ analog prototype (`audigma_dsp::eq`, `EqFilter::prototype_magnitude`) on
{GRID_POINTS} log-spaced bins from 20 Hz to Nyquist plus {REFINE_POINTS} within +-2 octaves of f_c. Points where the prototype is below
{FLOOR_DB:.0f} dB (stopbands, the notch null) are excluded. A filter above 0.45 fs (20 kHz at 44.1 kHz) is designed at 19 845 Hz and
compared with the prototype at that clamped f_c (marked "clamped").

Matrix per rate ({n_filters} filters): {", ".join(TYPES)} x f_c {", ".join(f"{f:g}" for f in FREQS_HZ)} Hz x Q
{", ".join(f"{q:g}" for q in QS)} (high-pass and notch also {", ".join(f"{q:g}" for q in QS_EXTRA["notch"])}) x gain {", ".join(f"{g:+g}" for g in GAINS_DB)} dB (gain types only). Error = |measured - prototype| in dB.

### Tolerances

| Rate | 20 Hz-10 kHz: worst / tolerance (dB) | 20 Hz-20 kHz: worst / tolerance (dB) | 20 kHz-Nyquist: worst / tolerance (dB) | Pass |
|---|---:|---:|---:|:---:|
"""
    for fs in RATES:
        recs = [r for r in records if r["fs"] == fs]
        cells, ok = [], True
        for reg in ("mid", "band", "above"):
            worst = max((r[reg][0] for r in recs if r[reg]), default=0.0)
            tol = TOL_DB[fs][reg]
            if tol is None:
                cells.append("-")
                continue
            ok = ok and worst <= tol
            cells.append(f"{worst:.3f} / {tol:g}")
        if not ok:
            failures.append(f"Parametric EQ vs prototype: {fs / 1000:g} kHz exceeds its tolerance")
        text += f"| {fs / 1000:g} kHz | " + " | ".join(cells) + f" | {'yes' if ok else '**NO**'} |\n"

    esc = escalations(records)
    text += f"""
**Escalation** (any matrix filter erring by >= {ESCALATION_DB} dB between 20 Hz and 20 kHz at >= 88.2 kHz):
{"none." if not esc else f"{len(esc)} filter(s), listed for a decision (the tolerance above is not widened to hide them):"}
"""
    if esc:
        text += "\n| Rate | Type | Filter | Error (dB) |\n|---|---|---|---:|\n"
        for r in sorted(esc, key=lambda r: -r["band"][0]):
            err, where = _fmt_case(r, "band")
            text += f"| {r['fs'] / 1000:g} kHz | {r['case'][0]} | {where} | {err} |\n"

    for region, title in (("band", "20 Hz-20 kHz"), ("above", "20 kHz-Nyquist")):
        worst = worst_by(records, region)
        text += (
            f"""
### Worst error per type and rate, {title}

| Type | """
            + " | ".join(f"{fs / 1000:g} kHz" for fs in RATES)
            + " |\n|---|"
            + "---:|" * len(RATES)
            + "\n"
        )
        for t in TYPES:
            cells = []
            for fs in RATES:
                r = worst.get((t, fs))
                cells.append("n/a" if r is None else f"{r[region][0]:.3f}")
            text += f"| {t} | " + " | ".join(cells) + " |\n"
        text += "\nWhere (the filter and frequency of each worst case):\n\n| Type | Rate | Error (dB) | Filter |\n|---|---|---:|---|\n"
        for t in TYPES:
            for fs in RATES:
                r = worst.get((t, fs))
                if r is not None:
                    err, where = _fmt_case(r, region)
                    text += f"| {t} | {fs / 1000:g} kHz | {err} | {where} |\n"

    method = max(r["method"] for r in records)
    ok = method <= METHOD_TOL
    if not ok:
        failures.append(f"Parametric EQ: impulse FFT vs library |H| deviates by {method:.1e}")
    longest = max(r["frames"] for r in records)
    text += f"""
### Method check: processing path against the library's |H|

The FFT of every measured impulse response (all {len(records)} records, at {512} log-spaced bins) against `CompiledEq::magnitude` at the
same bins: largest |difference| relative to the record's peak gain **{method:.1e}** (tolerance {METHOD_TOL:g}):
{"yes" if ok else "**NO**"}. The SVF processing in blocks, the state carry and the magnitude function agree, so the prototype
comparison above measures the design, not the method. Longest record: {longest} frames.
"""

    text += f"""
### Auto-preamp

Stereo chains through the same path: primary `{PREAMP_PRIMARY}` with overlay `{PREAMP_OVERLAY}` (`boost`, preamp `auto`; `fixed`,
preamp {FIXED_PREAMP_DB} dB), and the cut-only `{PREAMP_CUT}` (`cut`, auto). Measured peak = largest |FFT| over both channels and every
bin up to Nyquist, preamp included. `auto` must put it at 0 dB (at most {PREAMP_OVER_TOL_DB:g} dB above, at most
{PREAMP_UNDER_TOL_DB} dB below); `fixed` must apply the preamp verbatim (peak = peak gain + preamp); a cut-only chain gets no preamp.

| Rate | Chain | Peak gain (dB) | Preamp (dB) | Measured peak (dB) | Method dev. | Pass |
|---|---|---:|---:|---:|---:|:---:|
"""
    for p in preamp:
        if p["label"] == "boost":
            ok = (
                -PREAMP_UNDER_TOL_DB <= p["measured_peak_db"] <= PREAMP_OVER_TOL_DB
                and p["preamp_db"] == -p["peak_gain_db"]
            )
        elif p["label"] == "fixed":
            target = p["peak_gain_db"] + FIXED_PREAMP_DB
            ok = p["preamp_db"] == FIXED_PREAMP_DB and abs(p["measured_peak_db"] - target) <= PREAMP_UNDER_TOL_DB
        else:
            ok = p["preamp_db"] == 0.0 and p["measured_peak_db"] <= PREAMP_OVER_TOL_DB
        ok = ok and p["method"] <= METHOD_TOL and p["overlay_active"] == (p["label"] != "cut")
        if not ok:
            failures.append(f"Parametric EQ auto-preamp: {p['label']} at {p['fs']} Hz")
        text += (
            f"| {p['fs'] / 1000:g} kHz | {p['label']} | {p['peak_gain_db']:+.4f} | {p['preamp_db']:+.4f} | "
            f"{p['measured_peak_db']:+.6f} | {p['method']:.1e} | {'yes' if ok else '**NO**'} |\n"
        )
    return Section(text, failures)


def headline(res, failures):
    records = res["records"]
    hi = max((r["band"][0] for r in records if r["fs"] >= 176_400 and r["band"]), default=0.0)
    lo = max((r["band"][0] for r in records if r["fs"] == 44_100 and r["band"]), default=0.0)
    return (
        f"Worst 20 Hz-20 kHz error vs the analog prototype: {hi:.2f} dB at >= 176.4 kHz, {lo:.2f} dB at 44.1 kHz; "
        f"{len(escalations(records))} escalation(s); {len(failures)} failing check(s)"
    )
