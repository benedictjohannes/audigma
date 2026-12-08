"""Report files: one markdown file per measurement family plus the index (README.md)."""

from .common import INDEX_PATH, REPORT_DIR, unnumber

FAMILIES = {
    "modulator": (
        "Modulator",
        "CRFB modulators: direct-sine verification against the synthesis oracle, stability envelope.",
    ),
    "cascade": (
        "Cascade",
        "Half-band interpolation cascade as implemented (impulse response, tones) and cascade + modulator end to end.",
    ),
    "resampler": ("Resampler", "Polyphase rational SRC (44.1k <-> 48k families) and ASRC (clock-drift tracking)."),
    "signal": (
        "Signal",
        "Production DSD chain (gain L - M, DC blocker, cascade, dithered modulator): quality tiers, level sweep, dither, DC, IMD, ultrasonic noise, rate families.",
    ),
    "presets": (
        "NTF presets",
        "`[resampler] modulator_ntf` presets: per preset, order and rate, bit-exact against the pinned design, stability at L, quality against the preset's target.",
    ),
    "remodulation": (
        "Remodulation",
        "Same-rate DSD -> DSD through the production chain (DSD decode, gain L - M, DC blocker, cascade, modulator): DSD sources from 50% to 100% modulation, overloads, modulator input peak re L, tone level against PCM.",
    ),
    "equalizer": (
        "Parametric EQ",
        "Parametric EQ sections as realised (`CompiledEq`, impulse through the processing path) against the analog prototype at the six cascade input rates; method check; auto-preamp; the production DSD chain's quality anchors with a boosting preset.",
    ),
    "equalizer_linear": (
        "Linear-phase EQ",
        "Linear-phase EQ FIRs as rendered (`eq-impulse --eq-phase linear`, impulse through the engine's convolver state) against the analog prototype at 44.1 and 48 kHz, by bandwidth class; Type I symmetry; auto-preamp.",
    ),
    "convolution": (
        "Convolution",
        "Per-channel FIR convolution (`audigma_dsp::convolution`): Convolver output against the delayed taps, IR resampling (magnitude, group delay, DC gain) against the source IR, auto-preamp on a dense grid.",
    ),
}

# Specification citations per family; the default is Design.md alone. Links are relative to docs/measurements/.
DESIGN_CITATION = "`Design.md §4` and `§8`"
SPECIFICATIONS = {
    "equalizer": "`Design.md §8`, [`docs/processing/ParametricEq.md`](../processing/ParametricEq.md) (`§4` fidelity, `§5` auto-preamp)",
}


def family_header(key, extra=""):
    title = FAMILIES[key][0]
    return f"""# audigma — {title} Measurements

> **Specification:** {SPECIFICATIONS.get(key, DESIGN_CITATION)}.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
{extra}> **Index:** [README.md](README.md)

{FAMILIES[key][1]}
"""


def write_family(key, sections, extra="", preamble=""):
    """Writes docs/measurements/<key>.md from rendered Sections; returns the path."""
    REPORT_DIR.mkdir(parents=True, exist_ok=True)
    path = REPORT_DIR / f"{key}.md"
    text = family_header(key, extra) + preamble + "".join(unnumber(s.text) for s in sections)
    path.write_text(text)
    return path


def write_index(headlines, compliance_text):
    rows = "".join(f"| [{FAMILIES[k][0]}]({k}.md) | {FAMILIES[k][1]} | {headlines[k]} |\n" for k in FAMILIES)
    text = f"""# audigma — DSP Quality Report

> **Authoritative specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`) analysed by `tools/measure/measure_spectral.py`.

This index lists the per-family reports and the invariant check. Filter and resampler quality figures are reported
**without pass/fail thresholds**; thresholds are derived from stated requirements in the DSP quality audit's threshold step.

## Reports

| Report | Contents | Headline |
|---|---|---|
{rows}{compliance_text}"""
    INDEX_PATH.write_text(text)
    return INDEX_PATH
