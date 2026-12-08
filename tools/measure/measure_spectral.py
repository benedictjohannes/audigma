#!/usr/bin/env -S uv run
# /// script
# requires-python = ">=3.10"
# dependencies = [
#     "numpy",
#     "scipy",
# ]
# ///
"""Spectral verification and measurement harness for audigma-dsp (Design.md §8).

Writes one report per measurement family to docs/measurements/ plus an index (README.md):

- modulator.md: windowed coherent-FFT verification of the CRFB modulators against the synthesis oracle
  (tools/design/design_crfb.py, tools/design/dsm_analysis.py) and the stability envelope.
- cascade.md: the half-band cascade as implemented (impulse response, tone cross-check, against design_halfband.py)
  and cascade + modulator end to end.
- resampler.md: compiled SRC banks vs design_src.py, polyphase rational SRC and ASRC through PolyphaseResampler.
- signal.md: the production DSD chain (gain L - M, DC blocker, cascade, dithered modulator) with signal-dependent stimuli:
  level sweep, dither on/off, DC blocker on/off, two-tone IMD, ultrasonic noise, 44.1k vs 48k family; the quality tiers
  (Design.md §8.6).
- presets.md: every `[resampler] modulator_ntf` preset (the other reports use the default): bit-exact against
  tools/design/crfb_designs.json, stability at its L, production-chain quality against the preset's target anchors.
- remodulation.md: same-rate DSD -> DSD through the production chain (DSD decode, gain L - M, DC blocker, cascade,
  modulator) with DSD sources from 50% modulation up to 100% (all ones, square wave): overloads, modulator input peak
  re L, remodulated tone level against the requested level and the PCM chain.
- equalizer.md: the parametric EQ's realised sections (CompiledEq, impulse through the processing path) against the scipy analog
  prototype at the six cascade input rates, the method check against the library's |H|, the auto-preamp, and the quality
  anchors (Design.md §8.6) of the production DSD chain with a boosting preset at its auto-preamp (harness mode dsd-chain).
- convolution.md: per-channel FIR convolution (Convolver, IR resampling, DC gain, auto-preamp) through the harness mode
  convolution-impulse, against time-domain and DTFT references.
- equalizer_linear.md: the linear-phase EQ's rendered FIRs (harness mode eq-impulse --eq-phase linear) against the scipy analog
  prototype at 44.1 and 48 kHz with the stated bounds, Type I symmetry and the auto-preamp.
Usage:
    uv run tools/measure/measure_spectral.py                       # all spectral families + index
    uv run tools/measure/measure_spectral.py --only resampler      # one family; the index is not updated

Layout: this file only orchestrates; each family lives in tools/measure/spectral/ (modules with run() for measurement
and render() for markdown). Always use `uv run` (scipy is required).
"""

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "design"))

from spectral import (  # noqa: E402
    cascade,
    cascade_filters,
    compliance,
    convolution,
    direct,
    eq_anchors,
    linear_eq,
    oracle,
    parametric_eq,
    presets,
    remodulation,
    report,
    resampler,
    signal,
    stability,
    summary,
)
from spectral.common import TMP_DIR, ensure_harness_binary  # noqa: E402
from spectral.environment import get_system_environment  # noqa: E402

SPECTRAL_FAMILIES = [
    "modulator",
    "cascade",
    "resampler",
    "signal",
    "presets",
    "remodulation",
    "equalizer",
    "equalizer_linear",
    "convolution",
]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--only", nargs="+", choices=SPECTRAL_FAMILIES, help="run only these families")
    args = ap.parse_args()
    families = set(args.only or SPECTRAL_FAMILIES)
    full = set(SPECTRAL_FAMILIES) <= families

    harness_bin = ensure_harness_binary()
    TMP_DIR.mkdir(parents=True, exist_ok=True)

    print("\n=== Inspecting Host Runtime Environment ===")
    env_info = get_system_environment(harness_bin)
    print(f"Host CPU:       {env_info['cpu']}")
    print(f"Host OS:        {env_info['os']}")
    print(f"Rust Compiler:  {env_info['rustc']}")
    print(f"HW FTZ/DAZ:     {env_info['ftz_daz_status']}")

    need_oracle = bool(families & {"modulator", "cascade", "signal", "equalizer"}) or full
    oracle_results = oracle.synthesize_oracle() if need_oracle else None
    design = oracle.load_halfband_design() if "cascade" in families or full else None

    results = {}
    failures = {}
    headlines = {}
    stability_ok = True

    if "modulator" in families or full:
        direct_results = direct.run(harness_bin, oracle_results)
        stability_results = stability.run(harness_bin)
        d_sec, s_sec = direct.render(direct_results), stability.render(stability_results)
        stability_ok = not s_sec.failures
        matrix = summary.matrix(direct_results, oracle_results, stability_results)
        report.write_family(
            "modulator", [d_sec, s_sec], preamble=f"\n## Modulator Architecture & Selection Matrix\n\n{matrix}\n"
        )
        failures["modulator"] = d_sec.failures + s_sec.failures
        results["modulator"] = (direct_results, stability_results)
        d64_5 = next(r for r in direct_results[5] if r["rate"] == "DSD64")
        d64_7 = next(r for r in direct_results[7] if r["rate"] == "DSD64")
        headlines["modulator"] = (
            f"Stable in all stress cases; DSD64 in-band SNR {d64_5['snr_db']:.0f} dB (5th) / {d64_7['snr_db']:.0f} dB (7th); "
            f"{len(failures['modulator'])} failing check(s)"
        )

    if "cascade" in families or full:
        filt = cascade_filters.run(harness_bin, design)
        casc = cascade.run(harness_bin, oracle_results)
        f_sec, c_sec = cascade_filters.render(filt), cascade.render(casc)
        report.write_family("cascade", [f_sec, c_sec])
        failures["cascade"] = f_sec.failures + c_sec.failures
        results["cascade"] = filt
        imp = [*filt["impulse"].values(), *filt["impulse48"].values()]
        headlines["cascade"] = (
            f"Worst image rejection {min(m['worst_image_db'] for m in imp):.1f} dB over {len(imp)} filter/stage combinations; "
            f"{len(failures['cascade'])} failing check(s)"
        )

    if "resampler" in families or full:
        res = resampler.run(harness_bin)
        r_sec = resampler.render(res)
        report.write_family("resampler", [r_sec])
        failures["resampler"] = r_sec.failures
        up = next(c for c in res["rational"] if c["label"] == "44.1k -> 48k" and c["mult"] == 1)
        down = next(c for c in res["rational"] if c["label"] == "48k -> 44.1k" and c["mult"] == 1)
        drift = next(c for c in res["asrc"] if c["ppm"] == 50.0 and c["label"] == "44.1k -> 44.1k")

        def worst_spur(case):
            return max(r["spur_dbc"] for b, r in zip(case["tones_base"], case["rows"]) if b <= 18000)

        inband = max(
            r["inband_error_db"] for c in res["rational"] + res["rational_extra"] + res["asrc"] for r in c["rows"]
        )
        headlines["resampler"] = (
            f"Worst spur on 1-18 kHz tones: 44.1k->48k {worst_spur(up):.0f} dBc, 48k->44.1k {worst_spur(down):.0f} dBc, "
            f"ASRC at +50 ppm {worst_spur(drift):.0f} dBc; worst in-band error {inband:.1f} dB re input (requirement <= -141); "
            f"{len(failures['resampler'])} failing check(s)"
        )

    if "signal" in families or full:
        sig = signal.run(harness_bin, oracle_results)
        sig_sec = signal.render(sig)
        report.write_family("signal", [sig_sec])
        failures["signal"] = sig_sec.failures
        r = sig["rows"]

        def dsd64_dr(order):
            # As signal.md prints it: a lower bound when the noise is within FLOOR_MARGIN_DB of the analysis floor.
            thdn = r[(order, "dsd64", "1k_-60", "tpdf", signal.PRODUCTION_MARGIN_DB)]["thdn_a_db"]
            bound = -(sig["floors"][(order, "dsd64")] + signal.FLOOR_MARGIN_DB)
            return f">= {bound:.0f}" if -thdn > bound else f"{-thdn:.0f}"

        headlines["signal"] = (
            f"Production chain: DSD64 DR (A) {dsd64_dr(5)} dB (5th) / {dsd64_dr(7)} dB (7th); quality tiers (§8.6) "
            f"{'met' if not any('quality requirement' in f for f in failures['signal']) else 'NOT met'}; "
            f"{len(failures['signal'])} failing check(s)"
        )

    if "presets" in families or full:
        pre = presets.run(harness_bin)
        p_sec = presets.render(pre)
        report.write_family("presets", [p_sec])
        failures["presets"] = p_sec.failures
        shortfalls = presets.shortfall_count(pre)
        headlines["presets"] = (
            f"{len(pre)} preset cells: bit-exact against the pinned designs, stable at L; {shortfalls} documented target "
            f"shortfall(s) (Design.md §8.6); {len(failures['presets'])} failing check(s)"
        )

    if "remodulation" in families or full:
        rem = remodulation.run(harness_bin)
        rem_sec = remodulation.render(rem)
        report.write_family("remodulation", [rem_sec])
        failures["remodulation"] = rem_sec.failures
        real_over, ext_over, ext_n, worst = remodulation.overload_summary(rem)
        headlines["remodulation"] = (
            f"Same-rate DSD at L - M: {real_over} realistic source record(s) overload (worst modulator input "
            f"{worst:+.2f} dB re L); 100% sources overload in {ext_over} of {ext_n} records; "
            f"{len(failures['remodulation'])} failing check(s)"
        )

    if "equalizer" in families or full:
        eq = parametric_eq.run(harness_bin)
        anchors = eq_anchors.run(harness_bin, oracle_results)
        eq_sec, a_sec = parametric_eq.render(eq), eq_anchors.render(anchors)
        report.write_family("equalizer", [eq_sec, a_sec])
        failures["equalizer"] = eq_sec.failures + a_sec.failures
        headlines["equalizer"] = (
            f"{eq_anchors.headline(a_sec.failures)}; {parametric_eq.headline(eq, failures['equalizer'])}"
        )

    if "equalizer_linear" in families or full:
        lin = linear_eq.run(harness_bin)
        lin_sec = linear_eq.render(lin)
        report.write_family("equalizer_linear", [lin_sec])
        failures["equalizer_linear"] = lin_sec.failures
        headlines["equalizer_linear"] = linear_eq.headline(lin, lin_sec.failures)

    if "convolution" in families or full:
        conv = convolution.run(harness_bin)
        conv_sec = convolution.render(conv)
        report.write_family("convolution", [conv_sec])
        failures["convolution"] = conv_sec.failures
        headlines["convolution"] = convolution.headline(conv, conv_sec.failures)

    # Benchmark orchestration moved to tools/benchmark/benchmark.py
    if full:
        direct_results, stability_results = results["modulator"]
        text, all_failed = compliance.render(
            env_info,
            direct_results,
            stability_results,
            results["cascade"],
            [f for fam in failures.values() for f in fam],
            stability_ok,
        )
        path = report.write_index(headlines, text)
        print(f"\nWrote {path} and the family reports.")
    else:
        print("\nFamily report(s) written; README.md (index) is only updated by a full run.")


if __name__ == "__main__":
    main()
