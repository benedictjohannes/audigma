"""Convolution family: per-channel FIR convolution (`audigma_dsp::convolution`) through harness mode `convolution-impulse`.

The harness builds a deterministic test IR at the source rate, resamples it to the running rate (`resample_ir`), compiles
it (`Auto` and `Fixed(0 dB)`) and runs a unit impulse through `Convolver::process` in alternating 37- and 256-sample calls
until the IR has rung out. Four checks, each with a stated tolerance:

1. Convolver exactness: the output equals the compiled (scaled) taps delayed by exactly B, in the time domain.
2. Resampling fidelity: magnitude and group delay of the resampled IR (lead removed) against the source IR, both
   evaluated at the same frequencies by a chirp-z transform (an exact DTFT, no zero-padding interpolation).
3. DC gain of the resampled IR against the source.
4. Auto preamp: the post-preamp peak on a 64x zero-padded grid (the library searches 8x) never exceeds 0 dB.
"""

import os
from concurrent.futures import ThreadPoolExecutor

import numpy as np
from scipy import signal

from .common import Section, run_harness
from .linear import load_f64

# (source Hz, running Hz)
PAIRS = [(44_100, 44_100), (44_100, 384_000), (48_000, 44_100), (96_000, 352_800), (48_000, 192_000)]
# kind -> description
KINDS = {
    "minimum": "minimum-phase-like: damped resonances and a tap-0 impulse, energy at tap 0, cut-only",
    "linear": "linear-phase-like: symmetric about 20 ms (delayed peak), 16 kHz low-pass plus a 1 kHz bump, cut-only",
    "boost": "boosting: impulse plus resonances, peak about +5.5 dB",
}
IMPULSE_CALLS = (37, 256)

# Check 1: |output - delayed scaled taps| (absolute; the taps are below 3 in magnitude).
EXACT_TOL = 1e-12
# Check 2: the band is up to 20 kHz (0.4535 of the lower rate at 44.1 kHz); points where the source response is below
# FLOOR_DB (the linear IR's stopband) are not compared.
BAND_LO_HZ = 20.0
BAND_HI_HZ = 20_000.0
BAND_HI_FRACTION = 0.4535
GRID_STEP_HZ = 5.0
FLOOR_DB = -60.0
MAG_TOL_DB = 0.01
# Group delay difference in samples of the running rate (after the lead is removed).
DELAY_TOL_SAMPLES = 0.01
# Check 3.
DC_TOL_DB = 1e-3
# Check 4: dense grid oversampling, and how close to 0 dB a boosting IR's auto preamp must land. A response whose
# guarded peak is at or below 0 dB gets no preamp; the library guard is at most 0.169 dB, so below this peak gain a
# cut-only IR must get exactly 0 dB.
DENSE_OVERSAMPLING = 64
BOOST_UNDER_TOL_DB = 0.2
CUT_ONLY_PEAK_DB = -0.2


def _dtft(x, fs, freqs):
    """DTFT of x at the linearly spaced `freqs` (Hz) by a chirp-z transform."""
    df = freqs[1] - freqs[0]
    w = np.exp(-2j * np.pi * df / fs)
    a = np.exp(2j * np.pi * freqs[0] / fs)
    return signal.czt(x, len(freqs), w, a)


def _peak_db(x, oversampling):
    """Largest |FFT(x)| in dB on a grid zero padded to at least `oversampling` times len(x)."""
    n = 1 << int(np.ceil(np.log2(oversampling * len(x))))
    return float(20 * np.log10(np.max(np.abs(np.fft.rfft(x, n)))))


def _measure_one(harness_bin, kind, in_hz, out_hz):
    stem = f"conv_{kind}_{in_hz}_{out_hz}"
    meta, bin_out = run_harness(
        harness_bin,
        stem,
        ["--mode", "convolution-impulse", "--ir-kind", kind, "--in-hz", str(in_hz), "--out-hz", str(out_hz)],
        with_bin=True,
    )
    data = load_f64(bin_out)
    bin_out.unlink()
    n_src, n_res, total, block, lead = (
        meta[k] for k in ("source_len", "resampled_len", "total", "block", "lead_samples")
    )
    src = data[:n_src]
    res = data[n_src : n_src + n_res]
    out_auto = data[n_src + n_res : n_src + n_res + total]
    out_fixed = data[n_src + n_res + total :]
    assert len(out_fixed) == total

    # 1. Convolver exactness (taps delayed by exactly B; zero before and after).
    exact = {}
    for label, out, preamp_db in (("auto", out_auto, meta["preamp_db"]), ("fixed", out_fixed, meta["fixed_preamp_db"])):
        expected = np.zeros(total)
        expected[block : block + n_res] = res * 10 ** (preamp_db / 20)
        exact[label] = float(np.max(np.abs(out - expected)))

    # 2. Resampling fidelity on a linear grid, the same frequencies for both responses.
    f_hi = min(BAND_HI_HZ, BAND_HI_FRACTION * min(in_hz, out_hz))
    freqs = np.arange(BAND_LO_HZ, f_hi, GRID_STEP_HZ)
    h_src = _dtft(src, in_hz, freqs)
    h_res = _dtft(res, out_hz, freqs) * np.exp(2j * np.pi * freqs * lead / out_hz)
    ratio = h_res / h_src
    src_db = 20 * np.log10(np.abs(h_src))
    mag_err = np.abs(20 * np.log10(np.abs(ratio)))
    above = src_db > FLOOR_DB
    i = int(np.argmax(np.where(above, mag_err, -1.0)))
    # Group delay difference (samples of the running rate): -d arg(ratio) / d omega, between neighbouring points.
    d_phase = np.angle(ratio[1:] / ratio[:-1])
    delay = -d_phase / (2 * np.pi * GRID_STEP_HZ / out_hz)
    both = above[1:] & above[:-1]
    j = int(np.argmax(np.where(both, np.abs(delay), -1.0)))

    # 3. DC gain.
    dc_db = float(20 * np.log10(np.sum(res) / np.sum(src)))
    src_dc_db = float(20 * np.log10(abs(np.sum(src))))

    # 4. Auto preamp, measured on the convolver's own output (the preamp folded into the filter).
    return {
        "kind": kind,
        "in_hz": in_hz,
        "out_hz": out_hz,
        "block": block,
        "lead": lead,
        "latency": meta["latency_samples"],
        "n_src": n_src,
        "n_res": n_res,
        "peak_gain_db": meta["peak_gain_db"],
        "preamp_db": meta["preamp_db"],
        "fixed_preamp_db": meta["fixed_preamp_db"],
        "fixed_peak_gain_db": meta["fixed_peak_gain_db"],
        "exact": exact,
        "f_hi": f_hi,
        "mag_err": (float(mag_err[i]), float(freqs[i])),
        "points": int(above.sum()),
        "delay_err": (float(abs(delay[j])), float(freqs[j])),
        "dc_db": dc_db,
        "src_dc_db": src_dc_db,
        "dense_peak_db": _peak_db(out_auto, DENSE_OVERSAMPLING),
        "dense_peak_pre_db": _peak_db(res, DENSE_OVERSAMPLING),
    }


def run(harness_bin):
    print("\n=== Convolution: Convolver, IR resampling, DC gain, auto preamp ===")
    cases = [(k, i, o) for (i, o) in PAIRS for k in KINDS]
    with ThreadPoolExecutor(max_workers=min(4, os.cpu_count() or 4)) as pool:
        records = list(pool.map(lambda c: _measure_one(harness_bin, *c), cases))
    for r in records:
        print(
            f"  {r['kind']:8s} {r['in_hz'] / 1000:g}k -> {r['out_hz'] / 1000:g}k: exact {max(r['exact'].values()):.1e}, "
            f"mag {r['mag_err'][0]:.1e} dB, delay {r['delay_err'][0]:.1e} smp, dc {r['dc_db']:+.1e} dB, "
            f"peak {r['dense_peak_db']:+.6f} dB"
        )
    return {"records": records}


def _pair(r):
    return f"{r['in_hz'] / 1000:g}k -> {r['out_hz'] / 1000:g}k"


def _preamp_ok(r):
    peak = r["dense_peak_db"]
    if not peak <= 0.0:
        return False
    if r["peak_gain_db"] <= CUT_ONLY_PEAK_DB:
        return r["preamp_db"] == 0.0
    if r["kind"] == "boost":
        return peak >= -BOOST_UNDER_TOL_DB
    return True


def render(res):
    failures = []
    records = res["records"]
    n_cases = len(records)
    text = f"""
---

## Per-channel FIR convolution

Measured through the production path (harness mode `convolution-impulse`): a test IR built deterministically at the source
rate, `resample_ir` to the running rate, `CompiledConvolution::compile` (`Auto`, and `Fixed(0 dB)` for the exactness
check), and a unit impulse through `Convolver::process` in alternating {IMPULSE_CALLS[0]}- and {IMPULSE_CALLS[1]}-sample calls until the
IR has rung out. {n_cases} cases: every test IR at every rate pair.

Test IRs (all 0.25 s at the source rate, except the linear-phase one):

""" + "".join(f"- `{k}`: {d}.\n" for k, d in KINDS.items())
    text += (
        """
Rate pairs (source -> running): """
        + ", ".join(f"{i / 1000:g}k -> {o / 1000:g}k" for i, o in PAIRS)
        + ".\n"
    )

    text += """
### Latency

`latency_samples()` = block size B (a function of the running rate) + lead of the resampled IR (0 for equal rates).

| Pair | B (samples) | Lead (samples) | Latency (samples) | Latency (ms) | Taps source -> running |
|---|---:|---:|---:|---:|---|
"""
    seen = set()
    for r in records:
        if (r["in_hz"], r["out_hz"]) in seen:
            continue
        seen.add((r["in_hz"], r["out_hz"]))
        ok = r["latency"] == r["block"] + r["lead"]
        if not ok:
            failures.append(f"Convolution latency: {_pair(r)} reports {r['latency']} != B + lead")
        text += (
            f"| {_pair(r)} | {r['block']} | {r['lead']} | {r['latency']} | {1000 * r['latency'] / r['out_hz']:.2f} | "
            f"{r['n_src']} -> {r['n_res']} |\n"
        )

    text += f"""
### Convolver exactness

The impulse response out of the convolver against the compiled taps (the resampled IR times the preamp) delayed by exactly
B, over the whole record (zero before B and after the last tap): largest absolute difference, tolerance {EXACT_TOL:g}. `Auto`
applies the compiled preamp, `Fixed(0 dB)` is the bare taps.

| IR | Pair | `Auto` | `Fixed(0 dB)` | Pass |
|---|---|---:|---:|:---:|
"""
    for r in records:
        ok = max(r["exact"].values()) <= EXACT_TOL
        if not ok:
            failures.append(f"Convolution exactness: {r['kind']} {_pair(r)}")
        text += (
            f"| {r['kind']} | {_pair(r)} | {r['exact']['auto']:.1e} | {r['exact']['fixed']:.1e} | "
            f"{'yes' if ok else '**NO**'} |\n"
        )

    text += f"""
### Resampling fidelity

The resampled IR (lead removed: multiplied by `exp(+j w lead)`) against the source IR, both evaluated by a chirp-z DTFT at the
same frequencies, {GRID_STEP_HZ:g} Hz apart from {BAND_LO_HZ:g} Hz to the band edge (20 kHz; {BAND_HI_FRACTION} of the lower rate where that is
lower: {BAND_HI_FRACTION * 44_100:.0f} Hz at 44.1 kHz). Points where the source response is below {FLOOR_DB:.0f} dB are not compared.
Magnitude error = |20 log10 |H_resampled / H_source||, tolerance {MAG_TOL_DB:g} dB. Group delay error = |-d arg(H_resampled / H_source) / d w|
in samples of the running rate, tolerance {DELAY_TOL_SAMPLES:g}; a timing error of the resampler would show as a constant offset,
the lead as removed here.

| IR | Pair | Band edge (Hz) | Points | Worst magnitude error (dB) at | Worst group delay error (samples) at | Pass |
|---|---|---:|---:|---|---|:---:|
"""
    for r in records:
        mag, mf = r["mag_err"]
        dly, df = r["delay_err"]
        ok = mag <= MAG_TOL_DB and dly <= DELAY_TOL_SAMPLES
        if not ok:
            failures.append(f"Convolution resampling fidelity: {r['kind']} {_pair(r)}")
        text += (
            f"| {r['kind']} | {_pair(r)} | {r['f_hi']:.0f} | {r['points']} | {mag:.2e} at {mf:.0f} Hz | "
            f"{dly:.2e} at {df:.0f} Hz | {'yes' if ok else '**NO**'} |\n"
        )

    text += f"""
### DC gain

`sum(resampled) / sum(source)` in dB (the resampler scales by `in / out` so that the DC gain of a filter, `sum(h)`, is
preserved), tolerance {DC_TOL_DB:g} dB.

| IR | Pair | Source DC gain (dB) | Ratio (dB) | Pass |
|---|---|---:|---:|:---:|
"""
    for r in records:
        ok = abs(r["dc_db"]) <= DC_TOL_DB
        if not ok:
            failures.append(f"Convolution DC gain: {r['kind']} {_pair(r)}")
        text += (
            f"| {r['kind']} | {_pair(r)} | {r['src_dc_db']:+.3f} | {r['dc_db']:+.2e} | {'yes' if ok else '**NO**'} |\n"
        )

    text += f"""
### Auto preamp

Peak of the convolver's own `Auto` output on an independent grid: the FFT zero padded to at least {DENSE_OVERSAMPLING}x the record length
(the library searches 8x and adds a proven guard of at most 0.169 dB). Must be at most 0 dB for every IR; a boosting IR must land
within {BOOST_UNDER_TOL_DB:g} dB of 0; an IR whose peak gain is at most {CUT_ONLY_PEAK_DB:g} dB (below the guard) gets a preamp of exactly 0.
"Dense pre-preamp" is the same grid on the bare taps, against the library's 8x estimate `Peak gain`.

| IR | Pair | Peak gain (dB) | Dense pre-preamp (dB) | Preamp (dB) | Post-preamp peak (dB) | Pass |
|---|---|---:|---:|---:|---:|:---:|
"""
    for r in records:
        ok = _preamp_ok(r)
        if not ok:
            failures.append(f"Convolution auto preamp: {r['kind']} {_pair(r)}")
        text += (
            f"| {r['kind']} | {_pair(r)} | {r['peak_gain_db']:+.4f} | {r['dense_peak_pre_db']:+.4f} | {r['preamp_db']:+.4f} | "
            f"{r['dense_peak_db']:+.6f} | {'yes' if ok else '**NO**'} |\n"
        )
    return Section(text, failures)


def headline(res, failures):
    records = res["records"]
    exact = max(max(r["exact"].values()) for r in records)
    mag = max(r["mag_err"][0] for r in records)
    dly = max(r["delay_err"][0] for r in records)
    dc = max(abs(r["dc_db"]) for r in records)
    return (
        f"{len(records)} IR/rate cases: convolver output equals the delayed taps to {exact:.0e}; resampled IR within {mag:.1e} dB and "
        f"{dly:.1e} samples group delay of the source up to 20 kHz; DC gain within {dc:.0e} dB; "
        f"{len(failures)} failing check(s)"
    )
