"""Parametric EQ on the production DSD chain: the quality anchors (`Design.md §8.6`) with a boosting preset at its auto-preamp.

Harness mode `dsd-chain` builds the chain as `OfflinePipeline` does for a DSD target (`TileProcessor`, the workers' input
stage), with the EQ passed in `InputTileControls.eq`, compiled for FL/FR at the cascade input rate with the auto-preamp
(`PreampMode::Auto`). Two sources:

- PCM at the family's base rate (`--source pcm`, the EQ runs at 44.1/48 kHz): signal.md's production stimuli (dither on,
  DC blocker on) plus a low-frequency tone at the chain's peak gain, each with and without the EQ. The anchors are judged
  on this source: a DSD source carries its own modulator's noise into the band (remodulation.md), which is not the EQ's.
- DSD at the target rate (`--source sine:max`, the hottest shipped L, M = 0; the EQ runs at the 176.4-384 kHz
  intermediate rate on the decimated stream with its ultrasonic noise): overload and level check only.

Tone levels are held to the requested PCM level plus the realised chain's gain at the tone (`CompiledEq::magnitude`,
preamp included, per channel, written by the harness), with signal.md's tolerance.
"""

import os
from concurrent.futures import ThreadPoolExecutor

import numpy as np
from dsm_analysis import analyze_components

from .common import (
    CHAIN_FLATNESS_DB,
    DIRECT_RATES,
    N_SAMPLES,
    NTF_PRESET,
    ORDERS,
    TIER_EXCEPTIONS,
    TMP_DIR,
    Section,
    quality_tier,
    run_harness,
)
from .signal import (
    DC_DBFS,
    IMD_STIMULI,
    LEVEL_CHECK_MAX_HZ,
    LEVEL_TOL_DB,
    PRODUCTION_MARGIN_DB,
    RATE_MULT,
    SWEEP_DBFS,
    TIER_ANCHORS,
    _fmt_level,
    _fmt_ratio,
    _level_tolerance_db,
    _tones_arg,
    analysis_floor_dbfs,
    anchor_misses,
    quality_metrics,
)

# The boosting preset (eq-impulse syntax): a +6 dB bass shelf sets the peak gain (+6 dB towards DC, so the auto-preamp
# is -6 dB), a +4 dB presence peak on FR only, and a +4 dB treble shelf whose plateau runs up to Nyquist.
EQ_PRESET = "low-shelf:100:0.707:6,peaking:1000:1.4:4@FR,high-shelf:8000:0.707:4"
POSITIONS = ["FL", "FR"]
# DSD64 (tier A, with the documented 5th-order 44.1k exception), DSD128 and DSD256 (tier B), both families. DSD512 is
# left out: the EQ runs at the same 44.1/48 kHz base rate for every DSD rate of a PCM source, and DSD512 has the most
# margin to both anchors (signal.md) at the highest cost per record.
RATES = [r for r in DIRECT_RATES if r[0].split("_")[0] != "dsd512"]
# The input-limit stimulus at the chain's peak gain: a 0 dBFS tone at M = 0 low on the bass shelf reaches the modulator
# within a few hundredths of a dB of L (the shelf is +6 dB at DC). Long records keep its lobe clear of DC and 20 Hz.
LF_HZ = 30.0
M = PRODUCTION_MARGIN_DB


def _stimuli():
    """(id, tones, margin, long record) of the PCM records: signal.md's production set plus the peak-gain input limit."""
    out = [("1k_L", [(1000.0, 0.0)], 0.0, False), ("lf_L", [(LF_HZ, 0.0)], 0.0, True)]
    out += [(f"1k_{db:g}", [(1000.0, db)], M, False) for db in SWEEP_DBFS]
    out += [("silence", [], M, False)]
    out += [(f"dc_{db:g}", [(0.0, db)], M, False) for db in DC_DBFS]
    out += [(sid, tones, M, True) for sid, (_, tones) in IMD_STIMULI.items()]
    return out


def _channels(bin_out, n):
    bits = np.unpackbits(np.fromfile(bin_out, dtype=np.uint8))
    bin_out.unlink()
    return [np.where(bits[ch * n : (ch + 1) * n] == 1, 1.0, -1.0) for ch in range(len(POSITIONS))]


def _levels(meta, m, ch, flat_tol):
    """Tone frequencies, expected levels (requested + EQ gain of channel `ch`), deviations and tolerances."""
    tones = [t for t in meta["tones"] if t["f_hz"] > 0]
    hz = [t["f_hz"] for t in tones]
    expected = [t["level_dbfs"] + t["eq_gain_db"][ch] for t in tones]
    devs = [a - b for a, b in zip(m["tone_levels_db"], expected)]
    tols = [
        _level_tolerance_db(x, lv, LEVEL_TOL_DB if f <= LEVEL_CHECK_MAX_HZ else flat_tol)
        for f, x, lv in zip(hz, m["tone_lobe_snr_db"], expected)
    ]
    return hz, expected, devs, tols


def _run_pcm(harness_bin, order, rate, sid, tones, margin, long, eq):
    n = N_SAMPLES * (RATE_MULT[rate.split("_")[0]] if long else 1)
    stem = f"eqa_{rate}_ord{order}_{sid}_m{margin:g}_{'eq' if eq else 'flat'}"
    args = ["--mode", "dsd-chain", "--rate", rate, "--order", str(order), "--samples", str(n), "--source", "pcm"]
    args += ["--tones", _tones_arg(tones), "--margin-db", f"{margin:g}", "--positions", ",".join(POSITIONS)]
    if eq:
        args += ["--eq", EQ_PRESET]
    meta, bin_out = run_harness(harness_bin, stem, args, with_bin=True, ntf=NTF_PRESET)
    flat_tol = CHAIN_FLATNESS_DB[quality_tier(rate)]
    rows = []
    for ch, v in enumerate(_channels(bin_out, n)):
        m = analyze_components(
            v, meta["f_bit_hz"], [t["k_bin"] for t in meta["tones"] if t["f_hz"] > 0], meta["gain_db"]
        )
        hz, expected, devs, tols = _levels(meta, m, ch, flat_tol)
        rows.append(
            {
                "order": order,
                "rate": rate,
                "id": sid,
                "eq": eq,
                "ch": POSITIONS[ch],
                "margin": margin,
                "meta": meta,
                "overloads": meta["overload_count"],
                "tone_hz": hz,
                "expected_db": expected,
                "level_dev_db": devs,
                "level_tol_db": tols,
                **m,
            }
        )
    return rows


def _run_dsd(harness_bin, order, rate):
    stem = f"eqa_{rate}_ord{order}_dsd_max"
    args = ["--mode", "dsd-chain", "--rate", rate, "--order", str(order), "--samples", str(N_SAMPLES)]
    args += ["--source", "sine:max", "--margin-db", "0", "--positions", ",".join(POSITIONS), "--eq", EQ_PRESET]
    meta, bin_out = run_harness(harness_bin, stem, args, with_bin=True, ntf=NTF_PRESET)
    out = {"order": order, "rate": rate, "meta": meta, "channels": []}
    for ch, v in enumerate(_channels(bin_out, N_SAMPLES)):
        m = analyze_components(v, meta["f_bit_hz"], [meta["source"]["k_bin"]], meta["gain_db"])
        _, expected, devs, tols = _levels(meta, m, ch, CHAIN_FLATNESS_DB[quality_tier(rate)])
        out["channels"].append({"expected_db": expected[0], "dev_db": devs[0], "tol_db": tols[0]})
    return out


def run(harness_bin, oracle_results):
    print("\n=== Parametric EQ on the production DSD chain (harness mode `dsd-chain`, quality anchors) ===")
    TMP_DIR.mkdir(parents=True, exist_ok=True)
    jobs = [(o, r, *s, eq) for o in ORDERS for r, _, _ in RATES for s in _stimuli() for eq in (True, False)]
    workers = max(1, (os.cpu_count() or 2) // 2)
    with ThreadPoolExecutor(workers) as ex:
        rows = [row for rs in ex.map(lambda j: _run_pcm(harness_bin, *j), jobs) for row in rs]
        dsd = list(ex.map(lambda j: _run_dsd(harness_bin, *j), [(o, r) for o in ORDERS for r, _, _ in RATES]))
    res = {(r["order"], r["rate"], r["id"], r["eq"], r["ch"]): r for r in rows}
    floors = {}
    for order in ORDERS:
        for rate, f_bit, _ in RATES:
            gain = res[(order, rate, "silence", True, "FL")]["meta"]["gain_db"]
            floors[(order, rate)] = analysis_floor_dbfs(oracle_results[order][rate]["synth"], f_bit, gain)
    for order in ORDERS:
        for rate, _, _ in RATES:
            dr = min(-res[(order, rate, "1k_-60", True, ch)]["thdn_a_db"] for ch in POSITIONS)
            over = sum(r["overloads"] for r in rows if r["order"] == order and r["rate"] == rate)
            print(f"  [Order {order}] {rate.upper():10s}: DR(A) with EQ {dr:6.1f} dB, overloads {over}")
    return {"rows": res, "floors": floors, "dsd": dsd}


# --- rendering -------------------------------------------------------------------------------------------------


def _worst(recs, *keys):
    """The stimulus and channel of the record with the highest value of any of `keys` (e.g. "1k_L FR")."""
    _, rec = max(((r[k], r) for r in recs for k in keys if r.get(k) is not None), key=lambda t: t[0])
    return f"{rec['id']} {rec['ch']}"


def _verdict(order, rate, q, failures, eq):
    tier = quality_tier(rate)
    misses = anchor_misses(q, TIER_ANCHORS[tier])
    if not misses:
        return "**PASS**"
    if TIER_EXCEPTIONS.get((order, rate)) and all(x.startswith("DR (A)") for x in misses):
        return f"**EXCEPTION** ({misses[0]}; documented)"
    failures.append(
        f"EQ anchors: quality requirement at order {order} {rate} ({'EQ' if eq else 'no EQ'}): " + "; ".join(misses)
    )
    return "**FAIL** (" + "; ".join(misses) + ")"


def render(res):
    rows, floors, dsd = res["rows"], res["floors"], res["dsd"]
    failures = []
    for r in rows.values():
        where = (
            f"order {r['order']} {r['rate']} {r['id']} {r['ch']} ({'EQ' if r['eq'] else 'no EQ'}, M={r['margin']:g})"
        )
        if r["overloads"]:
            failures.append(f"EQ anchors: {r['overloads']} overload(s) at {where}")
        for f, d, tol in zip(r["tone_hz"], r["level_dev_db"], r["level_tol_db"]):
            if abs(d) > tol:
                failures.append(
                    f"EQ anchors: level error {d:+.4f} dB at {f / 1e3:.3f} kHz (tolerance {tol:.4f}) at {where}"
                )
    for d in dsd:
        meta = d["meta"]
        where = f"order {d['order']} {d['rate']} DSD sine:max (EQ, M=0)"
        if meta["overload_count"] or meta["source"]["overload_count"]:
            failures.append(f"EQ anchors: overload at {where}")
        for ch, c in zip(POSITIONS, d["channels"]):
            if abs(c["dev_db"]) > c["tol_db"]:
                failures.append(f"EQ anchors: level error {c['dev_db']:+.4f} dB at {where} {ch}")

    any_eq = next(r for r in rows.values() if r["eq"])["meta"]["eq"]
    eq48 = next(r for r in rows.values() if r["eq"] and r["rate"].endswith("_48"))["meta"]["eq"]
    lf = next(r for r in rows.values() if r["eq"] and r["id"] == "lf_L")
    k1 = next(r for r in rows.values() if r["eq"] and r["id"] == "1k_-60")
    gains_1k = [t["eq_gain_db"] for t in k1["meta"]["tones"]][0]
    gains_lf = [t["eq_gain_db"] for t in lf["meta"]["tones"]][0]
    worst_dev = max(
        (
            abs(d)
            for r in rows.values()
            if r["eq"]
            for f, d in zip(r["tone_hz"], r["level_dev_db"])
            if f <= LEVEL_CHECK_MAX_HZ
        ),
        default=0.0,
    )
    text = f"""
---

## The EQ on the production DSD chain: quality anchors

Does a boosting preset at its auto-preamp keep the production DSD chain within `Design.md §8.6`? Harness mode
`dsd-chain` builds the chain as `OfflinePipeline` builds it for a DSD target (`TileProcessor::new_with_input`, the
workers' input stage; FL and FR, inline): input -> profile gain `L - M` -> **parametric EQ** (`InputTileControls.eq`,
compiled by `CompiledEq::compile` for FL/FR at the cascade input rate with `PreampMode::Auto`, as the offline pipeline
compiles the configured slots) -> `DcBlocker` -> `HalfBandCascade` (linear, apodization `off`) -> `Modulator` (`{NTF_PRESET}`
preset, TPDF dither, channel seeds `seed_base + channel`). Every record is checked bit for bit against a per-sample
modulator per channel.

**Preset** (`eq-impulse` syntax): `{EQ_PRESET}`. Peak gain {any_eq["peak_gain_db"]:+.4f} dB (towards DC, the bass shelf),
auto-preamp {any_eq["preamp_db"]:+.4f} dB at {any_eq["rate_hz"] / 1e3:g} kHz ({eq48["preamp_db"]:+.4f} dB at {eq48["rate_hz"] / 1e3:g} kHz). FL/FR gain with the preamp: 1 kHz
{gains_1k[0]:+.3f} / {gains_1k[1]:+.3f} dB, {lf["tone_hz"][0]:.1f} Hz {gains_lf[0]:+.3f} / {gains_lf[1]:+.3f} dB (44.1k family).

**Source.** PCM at the family's base rate (44.1/48 kHz; the EQ runs at that rate for every DSD rate). The anchors are not
judged on a DSD source: its own modulator's in-band noise survives decimation (remodulation.md, "Source noise") and would
be counted against the chain. Stimuli (dither on, DC blocker on, settled for 30 DC-blocker time constants): signal.md's
production set (1 kHz at 0 dBFS with `M = 0`, the 1 kHz level sweep 0 to -120 dBFS, silence, DC -40/-80 dBFS, SMPTE, CCIF)
plus the **input limit at the EQ's peak gain**: a {LF_HZ:g} Hz tone at 0 dBFS with `M = 0` (long record, ~2.7 Hz bins), which reaches
the modulator within {-max(gains_lf):.2f} dB of `L`. Every stimulus runs with and without the EQ.

**Tiers.** DSD64 (tier A: audibility; the 5th-order 44.1k DR (A) exception of §8.6 applies), DSD128 and DSD256 (tier B:
audibility and 24-bit transparency), both families, both orders. DSD512 is left out: a PCM source runs the EQ at the same
base rate for every DSD rate, and DSD512 has the most margin to both anchors (signal.md) at the highest cost per record.
The DSD64 5th-order exception (signal.md: DR (A) 118.1 dB at 44.1k) does not show here, with or without the EQ: at
-60 dBFS this modulator's in-band noise depends on its trajectory, and these records (the whole chain settled for 30
DC-blocker time constants) sit 6-8 dB below the `chain` mode's (256-tile warm-up) at -59/-60/-61 dBFS, about where
both paths are at -70 dBFS; at -20 and -50 dBFS the two paths agree within 2.5 dB in every sub-band. The exception
stays documented from signal.md.

**Levels.** dBFS re the PCM input's full scale, as in signal.md (DR (A) = full scale minus the A-weighted THD+N of the
-60 dBFS tone; an EQ that cuts the 1 kHz tone lowers the tone, not the reference). A tone is held to the **requested PCM
level plus the realised EQ gain at its frequency** on that channel (`CompiledEq::magnitude`, preamp included, written by the
harness), within signal.md's tolerance ({LEVEL_TOL_DB} dB up to {LEVEL_CHECK_MAX_HZ / 1e3:g} kHz, the tier's flatness above, plus the tone-bin reading
error). Worst error up to {LEVEL_CHECK_MAX_HZ / 1e3:g} kHz with the EQ: {worst_dev:.4f} dB. Quality figures are the worst over both channels and every
production record (the input-limit records and the long records included).

### Quality requirements with and without the EQ

| Order | Rate | Tier | EQ | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Max level error > {LEVEL_CHECK_MAX_HZ / 1e3:g} kHz (dB) | Verdict |
|---:|---|:---:|:---:|---:|---:|---:|---:|---:|---|
"""
    for order in ORDERS:
        for rate, _, _ in RATES:
            fl = floors[(order, rate)]
            for eq in (True, False):
                recs = [r for r in rows.values() if r["order"] == order and r["rate"] == rate and r["eq"] == eq]
                q = min(
                    (quality_metrics(recs, rows[(order, rate, "1k_-60", eq, ch)], fl) for ch in POSITIONS),
                    key=lambda x: x["dr"],
                )
                verdict = _verdict(order, rate, q, failures, eq)
                text += (
                    f"| {order} | `{rate.upper()}` | {quality_tier(rate)} | {'on' if eq else 'off'} | {_fmt_ratio(0.0, -q['dr'], fl)} | "
                    f"{q['spur']:.1f} ({_worst(recs, 'spur_db')}) | {_fmt_level(q['noise'], fl)} | {_fmt_level(q['dist'], fl)} "
                    f"({_worst(recs, 'harm_db', 'imd_level_db')}) | {max(q['hf']):.4f} | {verdict} |\n"
                )

    text += """
### Input limit and overloads

Every record of both channels, with and without the EQ: overloads (any fails the run), the largest integrator state
(bound {bound:g}), and the modulator input peak re `L` for the two input-limit stimuli (0 dBFS at `M = 0`). "EQ gain" is the
realised gain at the tone, FL / FR.

| Order | Rate | Overloads, EQ / no EQ | Max state, EQ / no EQ | 1 kHz at L: EQ gain (dB) | 1 kHz at L: mod. input re L, EQ / no EQ (dB) | {lf:g} Hz at L: EQ gain (dB) | {lf:g} Hz at L: mod. input re L, EQ / no EQ (dB) |
|---:|---|---:|---:|---:|---:|---:|---:|
""".format(bound=lf["meta"]["overload_bound"], lf=LF_HZ)
    for order in ORDERS:
        for rate, _, _ in RATES:
            cell = {}
            for eq in (True, False):
                recs = [r for r in rows.values() if r["order"] == order and r["rate"] == rate and r["eq"] == eq]
                cell[eq] = (
                    sum(r["overloads"] for r in recs if r["ch"] == "FL"),
                    max(r["meta"]["max_state_overall"] for r in recs),
                )

            def at_l(sid, eq, order=order, rate=rate):
                meta = rows[(order, rate, sid, eq, "FL")]["meta"]
                return meta["mod_input_peak_record_dbfs"] - meta["limit_dbfs"], meta["tones"][0]["eq_gain_db"]

            (k_eq, k_g), (k_off, _) = at_l("1k_L", True), at_l("1k_L", False)
            (l_eq, l_g), (l_off, _) = at_l("lf_L", True), at_l("lf_L", False)
            text += (
                f"| {order} | `{rate.upper()}` | {cell[True][0]} / {cell[False][0]} | {cell[True][1]:.3f} / {cell[False][1]:.3f} | "
                f"{k_g[0]:+.3f} / {k_g[1]:+.3f} | {k_eq:+.3f} / {k_off:+.3f} | {l_g[0]:+.3f} / {l_g[1]:+.3f} | {l_eq:+.3f} / {l_off:+.3f} |\n"
            )

    text += """
### DSD source with the EQ (overload and level check)

The hottest same-rate DSD source (`--source sine:max`, the highest shipped `L` at that rate, through a production modulator)
at `M = 0` with the EQ, which here runs at the intermediate rate on the decimated stream, ultrasonic source noise included
(the treble shelf lifts it by up to +4 dB before the preamp). Gated: no overload in the chain or the source modulator, and
the 1 kHz level within signal.md's tolerance of the requested level plus the EQ gain. Not an anchor record (see "Source").

| Order | Rate | EQ rate (kHz) | Preamp (dB) | Source level (dBFS) | Overloads | Max state | Mod. input peak re L (dB) | Level error FL / FR (dB) |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
"""
    for d in dsd:
        meta = d["meta"]
        fl_c, fr_c = d["channels"]
        text += (
            f"| {d['order']} | `{d['rate'].upper()}` | {meta['eq']['rate_hz'] / 1e3:g} | {meta['eq']['preamp_db']:+.4f} | "
            f"{meta['source']['level_dbfs']:.2f} | {meta['overload_count'] + meta['source']['overload_count']} | "
            f"{meta['max_state_overall']:.3f} | {meta['mod_input_peak_record_dbfs'] - meta['limit_dbfs']:+.3f} | "
            f"{fl_c['dev_db']:+.4f} / {fr_c['dev_db']:+.4f} |\n"
        )
    text += "\n**Failing checks:** " + (
        "none.\n" if not failures else f"{len(failures)}:\n\n" + "".join(f"- {f}\n" for f in failures)
    )
    return Section(text, failures)


def headline(failures):
    anchors = [f for f in failures if "quality requirement" in f]
    return f"DSD anchors with a +6 dB boosting preset at its auto-preamp {'met' if not anchors else 'NOT met'} (DSD64-DSD256)"
