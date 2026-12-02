"""Same-rate DSD -> DSD remodulation through the production chain (harness mode `dsd-chain`).

Every record runs the chain the offline pipeline builds with the default settings for a raw DSD input whose rate equals
the DSD target's: DSD decode/decimation to the intermediate rate (`[input.dsd] gain_db`, default 0) -> profile gain
L - M -> `DcBlocker` -> `HalfBandCascade` -> `Modulator` with the production TPDF dither. The question: does a full-scale
DSD source overload the modulator at L - M?

Sources (generated in the harness at the target's rate): a coherent 1 kHz sine through a production modulator at
-6 dBFS (Scarlet Book 0 dB SACD, 50% modulation), -3 dBFS (SACD +3 dB maximum) and the highest L of any shipped order and
NTF preset at that rate (also at M = 0); all-ones (100% modulation, +1.0 DC after decimation) and a 100%-modulation square
wave of whole-byte runs near 1 kHz. Gates: the realistic (sine) sources never overload, their sources never overload, and
the remodulated tone level equals the requested source level and the PCM chain's level for the same sine (signal.py's
`chain` mode) within signal.py's level tolerance. The 100% sources are reported, not gated.
"""

import os
from concurrent.futures import ThreadPoolExecutor

import numpy as np
from dsm_analysis import B_AUDIO_HZ, analysis_window, analyze_components, level_tolerance_db

from .common import DIRECT_RATES, N_SAMPLES, ORDERS, TMP_DIR, Section, run_harness
from .signal import PRODUCTION_MARGIN_DB, _run_one

# (id, harness --source, margin M, realistic). The hottest sine runs at the default M and at M = 0.
STIMULI = [
    ("sine_-6", "sine:-6", PRODUCTION_MARGIN_DB, True),
    ("sine_-3", "sine:-3", PRODUCTION_MARGIN_DB, True),
    ("sine_max", "sine:max", PRODUCTION_MARGIN_DB, True),
    ("sine_max", "sine:max", 0.0, True),
    ("ones", "ones", PRODUCTION_MARGIN_DB, False),
    ("square", "square", PRODUCTION_MARGIN_DB, False),
]
LABELS = {
    "sine_-6": "1 kHz sine -6 dBFS",
    "sine_-3": "1 kHz sine -3 dBFS",
    "ones": "all ones (100%, DC)",
    "square": "square 100% (~1 kHz)",
}


def _db(x):
    return 20.0 * np.log10(max(float(x), 1e-300))


def _label(r):
    """Stimulus label; a sine shows its level where the harness clamped it to the highest shipped `L`."""
    if r["id"] == "sine_max":
        return f"1 kHz sine at highest shipped L ({r['src']['level_dbfs']:.2f} dBFS)"
    if r["id"] == "sine_-3" and r["src"]["level_dbfs"] != -3.0:
        return f"1 kHz sine -3 dBFS, clamped to highest shipped L ({r['src']['level_dbfs']:.2f} dBFS)"
    return LABELS[r["id"]]


def _source_noise(x, k, fs):
    """The decimated source record `x` (PCM before the profile gain) split into its coherent tone (bin k) and the rest:
    tone amplitude, peak of x over the tone amplitude, and the residual's peak, RMS, in-band and ultrasonic RMS."""
    n = len(x)
    spec = np.fft.rfft(x)
    tone_spec = np.zeros_like(spec)
    tone_spec[k] = spec[k]
    tone = np.fft.irfft(tone_spec, n)
    amp = 2.0 * abs(spec[k]) / n
    r = x - tone
    # Band split of the residual with the analysis window (noise power: sum |R_w|^2 over one side, x2, over n * sum w^2).
    w = analysis_window(n)
    p = np.abs(np.fft.rfft(r * w)) ** 2
    norm = n * float(np.sum(w**2)) / 2.0
    f = np.fft.rfftfreq(n, 1.0 / fs)
    in_band = (f >= 20.0) & (f <= B_AUDIO_HZ)
    return {
        "tone_dbfs": _db(amp),
        "peak_over_tone_db": _db(np.max(np.abs(x))) - _db(amp),
        "noise_peak_dbfs": _db(np.max(np.abs(r))),
        "noise_rms_dbfs": _db(np.sqrt(np.mean(r**2))),
        "noise_inband_rms_dbfs": 10.0 * np.log10(max(float(np.sum(p[in_band])) / norm, 1e-300)),
        "noise_ultrasonic_rms_dbfs": 10.0 * np.log10(max(float(np.sum(p[f > B_AUDIO_HZ])) / norm, 1e-300)),
    }


def _run_dsd(harness_bin, order, rate_str, sid, source, margin, realistic):
    stem = f"remod_{rate_str}_ord{order}_{sid}_m{margin:g}"
    pcm_out = TMP_DIR / f"{stem}.pcm"
    meta, bin_out = run_harness(
        harness_bin,
        stem,
        [
            "--mode",
            "dsd-chain",
            "--rate",
            rate_str,
            "--order",
            str(order),
            "--samples",
            str(N_SAMPLES),
            "--source",
            source,
            "--margin-db",
            f"{margin:g}",
            "--out-pcm",
            str(pcm_out),
        ],
        with_bin=realistic,
    )
    row = {
        "order": order,
        "rate": rate_str,
        "id": sid,
        "margin": margin,
        "realistic": realistic,
        "meta": meta,
        "src": meta["source"],
        "limit": meta["limit_dbfs"],
        "gain_db": meta["gain_db"],
        "overloads": meta["overload_count"],
        "max_state": meta["max_state_overall"],
        "bound": meta["overload_bound"],
        "dec_peak_dbfs": meta["decimated_peak_dbfs"],
        "x_peak_dbfs": meta["mod_input_peak_dbfs"],
        "x_re_limit_db": meta["mod_input_peak_dbfs"] - meta["limit_dbfs"],
    }
    if realistic:
        x = np.fromfile(pcm_out, dtype="<f8")
        row["source_noise"] = _source_noise(x, meta["source"]["k_bin"], meta["intermediate_rate_hz"])
        bits = np.unpackbits(np.fromfile(bin_out, dtype=np.uint8))[:N_SAMPLES]
        bin_out.unlink()
        m = analyze_components(
            np.where(bits == 1, 1.0, -1.0), meta["f_bit_hz"], [meta["source"]["k_bin"]], ref_db=meta["gain_db"]
        )
        row["level_dbfs"] = m["tone_levels_db"][0]
        row["lobe_snr_db"] = m["tone_lobe_snr_db"][0]
        row["noise_db"] = m["noise_db"]
        row["level_dev_db"] = row["level_dbfs"] - meta["source"]["level_dbfs"]
        row["level_tol_db"] = level_tolerance_db(row["lobe_snr_db"], meta["source"]["level_dbfs"])
    pcm_out.unlink()
    return row


def _run_pcm(harness_bin, order, rate_str, level, margin):
    """The same sine as PCM through the production PCM chain (signal.py's `chain` mode)."""
    return _run_one(harness_bin, order, rate_str, f"remod_1k_{level:g}", [(1000.0, level)], margin, "tpdf", False, True)


def run(harness_bin):
    print("\n=== Same-rate DSD remodulation (production chain, harness mode `dsd-chain`) ===")
    TMP_DIR.mkdir(parents=True, exist_ok=True)
    workers = max(1, (os.cpu_count() or 2) // 2)
    jobs = [(order, rate_str, *s) for order in ORDERS for rate_str, _, _ in DIRECT_RATES for s in STIMULI]
    with ThreadPoolExecutor(workers) as ex:
        rows = list(ex.map(lambda j: _run_dsd(harness_bin, *j), jobs))
    res = {(r["order"], r["rate"], r["id"], r["margin"]): r for r in rows}

    # PCM reference: the requested source level of each sine record, same order, rate and M.
    pcm_jobs = sorted(
        {(r["order"], r["rate"], r["src"]["level_dbfs"], r["margin"]) for r in rows if r["realistic"]},
        key=lambda j: (j[0], j[1], j[2], j[3]),
    )
    with ThreadPoolExecutor(workers) as ex:
        pcm = dict(zip(pcm_jobs, ex.map(lambda j: _run_pcm(harness_bin, *j), pcm_jobs)))
    for r in rows:
        if r["realistic"]:
            p = pcm[(r["order"], r["rate"], r["src"]["level_dbfs"], r["margin"])]
            r["pcm_level_dbfs"] = p["tone_levels_db"][0]
            r["pcm_overloads"] = p["overloads"]
            r["pcm_noise_db"] = p["noise_db"]
            r["vs_pcm_db"] = r["level_dbfs"] - r["pcm_level_dbfs"]
            r["vs_pcm_tol_db"] = level_tolerance_db(
                min(r["lobe_snr_db"], p["tone_lobe_snr_db"][0]), r["src"]["level_dbfs"]
            )

    for order in ORDERS:
        for rate_str, _, _ in DIRECT_RATES:
            ext = [res[(order, rate_str, sid, PRODUCTION_MARGIN_DB)] for sid in ("ones", "square")]
            real = [r for r in rows if r["order"] == order and r["rate"] == rate_str and r["realistic"]]
            print(
                f"  [Order {order}] {rate_str.upper():10s}: realistic overloads {sum(r['overloads'] for r in real)}, "
                f"worst x {max(r['x_re_limit_db'] for r in real):+.2f} dB re L; "
                f"ones {ext[0]['overloads']} ov ({ext[0]['x_re_limit_db']:+.2f} dB re L), "
                f"square {ext[1]['overloads']} ov ({ext[1]['x_re_limit_db']:+.2f} dB re L)"
            )
    return res


# --- rendering -------------------------------------------------------------------------------------------------


def _family(rate_str):
    return "48k" if rate_str.endswith("_48") else "44.1k"


def _source_name(src):
    if src["kind"] != "sine":
        return "bit pattern"
    return f"{src['modulator_order']}th `{src['modulator_ntf']}` (L {src['modulator_limit_dbfs']:.2f})"


def failures_of(res):
    failures = []
    for r in res.values():
        if not r["realistic"]:
            continue
        where = f"order {r['order']} {r['rate']} {r['id']} (M={r['margin']:g})"
        if r["overloads"]:
            failures.append(f"Remodulation: {r['overloads']} overload(s) at {where}")
        if r["src"]["overload_count"]:
            failures.append(f"Remodulation: source modulator overloaded at {where}")
        if abs(r["level_dev_db"]) > r["level_tol_db"]:
            failures.append(
                f"Remodulation: level {r['level_dev_db']:+.4f} dB re requested (tolerance {r['level_tol_db']:.4f}) at {where}"
            )
        if abs(r["vs_pcm_db"]) > r["vs_pcm_tol_db"]:
            failures.append(
                f"Remodulation: level {r['vs_pcm_db']:+.4f} dB re the PCM chain (tolerance {r['vs_pcm_tol_db']:.4f}) at {where}"
            )
    return failures


def overload_summary(res):
    """(realistic records overloading, extreme records overloading, extreme record count, worst realistic x re L)."""
    real = [r for r in res.values() if r["realistic"]]
    ext = [r for r in res.values() if not r["realistic"]]
    return (
        sum(1 for r in real if r["overloads"]),
        sum(1 for r in ext if r["overloads"]),
        len(ext),
        max(r["x_re_limit_db"] for r in real),
    )


def render(res):
    failures = failures_of(res)
    rows = sorted(
        res.values(),
        key=lambda r: (
            r["order"],
            [d[0] for d in DIRECT_RATES].index(r["rate"]),
            [s[0] for s in STIMULI].index(r["id"]),
            -r["margin"],
        ),
    )
    any_meta = rows[0]["meta"]
    n_real_over, _, _, worst_real = overload_summary(res)
    sq = [r for r in rows if r["id"] == "square"]
    ones = [r for r in rows if r["id"] == "ones"]
    sines = [r for r in rows if r["realistic"]]
    settle_s = {r["rate"]: r["meta"]["settle_bits"] / r["meta"]["f_bit_hz"] for r in sines}

    text = f"""
---

## Same-rate DSD -> DSD remodulation

Production chain with the default settings, harness mode `dsd-chain`, built as `OfflinePipeline` builds it for a raw DSD
input at the target's rate (`TileProcessor::new_with_input`, one channel inline): raw DSD -> DSD decode/decimation to the
intermediate rate (176.4/192 kHz for DSD64, 352.8/384 kHz above; `[input.dsd] gain_db` = {any_meta["dsd_gain_db"]:g}) -> profile gain
`L - M` (`M` = {PRODUCTION_MARGIN_DB:g} dB default, and `M = 0` for the hottest sine) -> `DcBlocker` -> `HalfBandCascade` (linear,
apodization `off`) -> `Modulator` (`reference` preset, TPDF dither, overload policy `{any_meta["overload_policy"]}`). A 100% modulation
stream decimates to 0 dBFS PCM (`Design.md §1.6`), so a source at `S` dBFS reaches the modulator at `S + L - M`.

**Sources** (generated in the harness at the target rate, the same rate the chain remodulates to):
- *Realistic:* a coherent 1 kHz sine through a production modulator at the source rate with TPDF dither (seed
  {sines[0]["src"]["dither_seed"]}, independent of the target's): -6 dBFS (Scarlet Book 0 dB SACD, 50% modulation), -3 dBFS (SACD +3 dB maximum;
  where no shipped modulator at the rate is stable at -3 dBFS, the highest shipped `L` instead, marked in the Stimulus column)
  and the highest `L` of any shipped order and NTF preset at that rate (§4.3 table). The source modulator is the target's
  order with the `reference` preset where its `L` covers the level, otherwise the shipped modulator with the highest `L`
  (column "Source"). Records: N = 2^20 bits after the chain settled (the DC blocker for 30 time constants,
  {min(settle_s.values()):.2f}-{max(settle_s.values()):.2f} s of source stream); the source sine is continuous over settling and record.
- *Extreme, 100% modulation:* all ones (+1.0 DC after decimation; the DC blocker removes it, so the stress is the stream
  onset) and a square wave of alternating all-ones / all-zeros byte runs ({sq[0]["src"]["half_period_bytes"]} bytes per half period at DSD64,
  {sq[0]["src"]["f_hz"]:.1f} Hz). Both start cold (as a stream does), N = 2^20 bits from the first source bit, so the onset is
  in the record.

**Columns.** Peaks and overloads cover the whole run (settling included). "Decimated peak": the decoded PCM before the
profile gain (dBFS; above 0 is the decimator's overshoot on 100% transitions). "Mod. input peak": the cascade output
entering the modulator, dBFS and re `L`. "Max state": the largest integrator magnitude (per-sample shadow of the
production modulator, bit-exact with it until the first overload) against the overload bound {any_meta["overload_bound"]:g}. "Level":
the remodulated 1 kHz tone (Nuttall, coherent; dBFS re PCM full scale, i.e. minus `L - M`) re the requested source
level, and re the same sine as PCM through the PCM chain (signal.md's `chain` mode, same order, rate, `M`, dither).

Gates: no overload at any realistic source (and none in the source modulator), and both level differences within
signal.md's tolerance (0.01 dB plus the tone-bin reading error; against the PCM chain the lower lobe SNR of the two
records). Worst level error: {max(abs(r["level_dev_db"]) for r in sines):.4f} dB re requested, {max(abs(r["vs_pcm_db"]) for r in sines):.4f} dB re PCM chain. The 100% sources are
reported, not gated.
"""

    for order in ORDERS:
        text += f"""
### Order {order}

| Rate | Family | Stimulus | M | Source | L (dBFS) | Overloads | Max state | Decimated peak (dBFS) | Mod. input peak (dBFS) | re L (dB) | Level re requested (dB) | Level re PCM chain (dB) |
|---|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
"""
        for r in rows:
            if r["order"] != order:
                continue
            label = _label(r)
            lv = f"{r['level_dev_db']:+.4f}" if r["realistic"] else "—"
            vp = f"{r['vs_pcm_db']:+.4f}" if r["realistic"] else "—"
            text += (
                f"| {r['rate'].upper()} | {_family(r['rate'])} | {label} | {r['margin']:g} | {_source_name(r['src'])} | "
                f"{r['limit']:.2f} | {'**' + str(r['overloads']) + '**' if r['overloads'] else 0} | {r['max_state']:.2f} | "
                f"{r['dec_peak_dbfs']:+.3f} | {r['x_peak_dbfs']:+.3f} | {r['x_re_limit_db']:+.3f} | {lv} | {vp} |\n"
            )

    text += """
### Source noise at the intermediate rate

A DSD source carries its own noise-shaped quantization noise. Above 20 kHz it is large, and the part below the
intermediate rate's Nyquist frequency survives decimation, passes the gain and cascade, and adds to the modulator input
peak. Per sine record (M = 0.25; the M = 0 record uses the same source stream), from the decimated PCM before the profile
gain: the fitted 1 kHz tone, the peak of the record over the tone amplitude, and the residual (record minus tone): its
peak, total RMS and the in-band (20 Hz-20 kHz) and ultrasonic (above 20 kHz) RMS (Nuttall-windowed band split).

| Order | Rate | Intermediate rate (kHz) | Stimulus | Source | Tone (dBFS) | Peak over tone (dB) | Residual peak (dBFS) | Residual RMS (dBFS) | In-band RMS (dBFS) | Ultrasonic RMS (dBFS) |
|---:|---|---:|---|---|---:|---:|---:|---:|---:|---:|
"""
    for r in rows:
        if not r["realistic"] or r["margin"] != PRODUCTION_MARGIN_DB:
            continue
        s = r["source_noise"]
        label = _label(r) if r["id"] != "sine_max" else f"1 kHz sine {r['src']['level_dbfs']:.2f} dBFS (max)"
        text += (
            f"| {r['order']} | {r['rate'].upper()} | {r['meta']['intermediate_rate_hz'] / 1e3:g} | {label} | {_source_name(r['src'])} | "
            f"{s['tone_dbfs']:.3f} | {s['peak_over_tone_db']:+.3f} | {s['noise_peak_dbfs']:.1f} | {s['noise_rms_dbfs']:.1f} | "
            f"{s['noise_inband_rms_dbfs']:.1f} | {s['noise_ultrasonic_rms_dbfs']:.1f} |\n"
        )

    worst_sq = max(sq, key=lambda r: r["x_re_limit_db"])
    worst_ones = max(ones, key=lambda r: r["x_re_limit_db"])

    def ext_verdict(recs, name):
        over = [r for r in recs if r["overloads"]]
        if not over:
            return f"{name} overloads in none of its {len(recs)} records"
        cells = ", ".join(f"{r['order']}th {r['rate'].upper()} ({r['overloads']})" for r in over)
        return f"**{name} overloads in {len(over)} of {len(recs)} records** (overload events: {cells})"

    real_verdict = (
        "No realistic DSD source overloads the modulator at `L - M`"
        if not n_real_over
        else f"**{n_real_over} realistic record(s) overload the modulator at `L - M`**"
    )
    text += f"""
### Conclusion

{real_verdict} (every rate, both orders, sines up to the hottest shipped `L` at that rate, also at `M = 0`; worst
modulator input peak {worst_real:+.2f} dB re `L`). The 100% sources: after decimation the square wave overshoots 0 dBFS
by {min(r["dec_peak_dbfs"] for r in sq):.2f}-{max(r["dec_peak_dbfs"] for r in sq):.2f} dB and reaches the modulator at up to {worst_sq["x_re_limit_db"]:+.2f} dB re `L` ({worst_sq["rate"].upper()}, {worst_sq["order"]}th), the
all-ones onset {min(r["dec_peak_dbfs"] for r in ones):.2f}-{max(r["dec_peak_dbfs"] for r in ones):.2f} dB over 0 dBFS and up to {worst_ones["x_re_limit_db"]:+.2f} dB re `L`. The
{ext_verdict(sq, "square wave")}; the {ext_verdict(ones, "all-ones stream")}.
"""
    return Section(text, failures)
