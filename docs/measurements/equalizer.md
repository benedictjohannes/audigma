# audigma — Parametric EQ Measurements

> **Specification:** `Design.md §8`, [`docs/processing/ParametricEq.md`](../processing/ParametricEq.md) (`§4` fidelity, `§5` auto-preamp).  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Parametric EQ sections as realised (`CompiledEq`, impulse through the processing path) against the analog prototype at the six cascade input rates; method check; auto-preamp; the production DSD chain's quality anchors with a boosting preset.

---

## Parametric EQ against the analog prototype

Measured through `CompiledEq::process` (harness mode `eq-impulse`): a unit impulse through one filter at the running rate, processed
in 1024-frame blocks, recorded until it decays below 1e-15 (up to the next power of two), FFT zero padded to <= 0.5 Hz bins.
Compared with `scipy.signal.freqs` of the RBJ analog prototype (`audigma_dsp::eq`, `EqFilter::prototype_magnitude`) on
3000 log-spaced bins from 20 Hz to Nyquist plus 800 within +-2 octaves of f_c. Points where the prototype is below
-60 dB (stopbands, the notch null) are excluded. A filter above 0.45 fs (20 kHz at 44.1 kHz) is designed at 19 845 Hz and
compared with the prototype at that clamped f_c (marked "clamped").

Matrix per rate (280 filters): peaking, low-shelf, high-shelf, low-pass, high-pass, notch, all-pass x f_c 25, 1000, 10000, 15000, 20000 Hz x Q
0.1, 0.707, 4, 20 (high-pass and notch also 0.3, 0.5) x gain -12, +6, +12 dB (gain types only). Error = |measured - prototype| in dB.

### Tolerances

| Rate | 20 Hz-10 kHz: worst / tolerance (dB) | 20 Hz-20 kHz: worst / tolerance (dB) | 20 kHz-Nyquist: worst / tolerance (dB) | Pass |
|---|---:|---:|---:|:---:|
| 44.1 kHz | 3.179 / 3.5 | 9.245 / 9.5 | 14.491 / 15 | yes |
| 48 kHz | 1.138 / 1.25 | 5.435 / 5.5 | 10.538 / 11 | yes |
| 88.2 kHz | 0.076 / 0.1 | 0.325 / 0.35 | 2.742 / 3 | yes |
| 176.4 kHz | - | 0.058 / 0.07 | 1.315 / 1.5 | yes |
| 352.8 kHz | - | 0.017 / 0.02 | 1.377 / 1.5 | yes |
| 384 kHz | - | 0.015 / 0.02 | 1.223 / 1.5 | yes |

**Escalation** (any matrix filter erring by >= 0.5 dB between 20 Hz and 20 kHz at >= 88.2 kHz):
none.

### Worst error per type and rate, 20 Hz-20 kHz

| Type | 44.1 kHz | 48 kHz | 88.2 kHz | 176.4 kHz | 352.8 kHz | 384 kHz |
|---|---:|---:|---:|---:|---:|---:|
| peaking | 0.435 | 0.225 | 0.089 | 0.042 | 0.013 | 0.011 |
| low-shelf | 2.549 | 2.120 | 0.238 | 0.025 | 0.008 | 0.007 |
| high-shelf | 2.549 | 2.120 | 0.238 | 0.025 | 0.008 | 0.007 |
| low-pass | 0.278 | 0.216 | 0.041 | 0.021 | 0.017 | 0.015 |
| high-pass | 4.046 | 2.669 | 0.149 | 0.048 | 0.014 | 0.012 |
| notch | 9.245 | 5.435 | 0.325 | 0.058 | 0.016 | 0.014 |
| all-pass | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 |

Where (the filter and frequency of each worst case):

| Type | Rate | Error (dB) | Filter |
|---|---|---:|---|
| peaking | 44.1 kHz | 0.435 | 15000 Hz, Q 0.707, +12 dB; at 19.99 kHz |
| peaking | 48 kHz | 0.225 | 10000 Hz, Q 0.707, +12 dB; at 19.97 kHz |
| peaking | 88.2 kHz | 0.089 | 20000 Hz, Q 0.707, -12 dB; at 19.96 kHz |
| peaking | 176.4 kHz | 0.042 | 10000 Hz, Q 0.1, -12 dB; at 19.98 kHz |
| peaking | 352.8 kHz | 0.013 | 10000 Hz, Q 0.1, -12 dB; at 19.98 kHz |
| peaking | 384 kHz | 0.011 | 15000 Hz, Q 0.1, -12 dB; at 19.98 kHz |
| low-shelf | 44.1 kHz | 2.549 | 15000 Hz, Q 20, +6 dB; at 19.99 kHz |
| low-shelf | 48 kHz | 2.120 | 15000 Hz, Q 20, +12 dB; at 18.20 kHz |
| low-shelf | 88.2 kHz | 0.238 | 20000 Hz, Q 20, +12 dB; at 19.96 kHz |
| low-shelf | 176.4 kHz | 0.025 | 10000 Hz, Q 0.1, +12 dB; at 19.98 kHz |
| low-shelf | 352.8 kHz | 0.008 | 10000 Hz, Q 0.1, -12 dB; at 19.98 kHz |
| low-shelf | 384 kHz | 0.007 | 10000 Hz, Q 0.1, -12 dB; at 19.98 kHz |
| high-shelf | 44.1 kHz | 2.549 | 15000 Hz, Q 20, +6 dB; at 19.99 kHz |
| high-shelf | 48 kHz | 2.120 | 15000 Hz, Q 20, -12 dB; at 18.20 kHz |
| high-shelf | 88.2 kHz | 0.238 | 20000 Hz, Q 20, -12 dB; at 19.96 kHz |
| high-shelf | 176.4 kHz | 0.025 | 10000 Hz, Q 0.1, +12 dB; at 19.98 kHz |
| high-shelf | 352.8 kHz | 0.008 | 10000 Hz, Q 0.1, -12 dB; at 19.98 kHz |
| high-shelf | 384 kHz | 0.007 | 10000 Hz, Q 0.1, +12 dB; at 19.98 kHz |
| low-pass | 44.1 kHz | 0.278 | 10000 Hz, Q 20; at 17.38 kHz |
| low-pass | 48 kHz | 0.216 | 15000 Hz, Q 20; at 19.26 kHz |
| low-pass | 88.2 kHz | 0.041 | 10000 Hz, Q 20; at 19.98 kHz |
| low-pass | 176.4 kHz | 0.021 | 1000 Hz, Q 20; at 19.96 kHz |
| low-pass | 352.8 kHz | 0.017 | 1000 Hz, Q 20; at 19.98 kHz |
| low-pass | 384 kHz | 0.015 | 1000 Hz, Q 20; at 19.98 kHz |
| high-pass | 44.1 kHz | 4.046 | 20000 Hz (clamped to 19845), Q 4; at 19.99 kHz |
| high-pass | 48 kHz | 2.669 | 20000 Hz, Q 4; at 19.99 kHz |
| high-pass | 88.2 kHz | 0.149 | 20000 Hz, Q 20; at 19.96 kHz |
| high-pass | 176.4 kHz | 0.048 | 20000 Hz, Q 0.1; at 19.97 kHz |
| high-pass | 352.8 kHz | 0.014 | 20000 Hz, Q 0.1; at 19.98 kHz |
| high-pass | 384 kHz | 0.012 | 20000 Hz, Q 0.1; at 19.98 kHz |
| notch | 44.1 kHz | 9.245 | 20000 Hz (clamped to 19845), Q 0.5; at 19.99 kHz |
| notch | 48 kHz | 5.435 | 20000 Hz, Q 0.5; at 19.96 kHz |
| notch | 88.2 kHz | 0.325 | 20000 Hz, Q 0.5; at 19.96 kHz |
| notch | 176.4 kHz | 0.058 | 20000 Hz, Q 0.1; at 19.90 kHz |
| notch | 352.8 kHz | 0.016 | 20000 Hz, Q 0.1; at 19.90 kHz |
| notch | 384 kHz | 0.014 | 20000 Hz, Q 0.1; at 19.90 kHz |
| all-pass | 44.1 kHz | 0.000 | 25 Hz, Q 4; at 0.03 kHz |
| all-pass | 48 kHz | 0.000 | 25 Hz, Q 20; at 0.02 kHz |
| all-pass | 88.2 kHz | 0.000 | 25 Hz, Q 20; at 0.02 kHz |
| all-pass | 176.4 kHz | 0.000 | 25 Hz, Q 4; at 0.03 kHz |
| all-pass | 352.8 kHz | 0.000 | 25 Hz, Q 20; at 0.02 kHz |
| all-pass | 384 kHz | 0.000 | 25 Hz, Q 4; at 0.03 kHz |

### Worst error per type and rate, 20 kHz-Nyquist

| Type | 44.1 kHz | 48 kHz | 88.2 kHz | 176.4 kHz | 352.8 kHz | 384 kHz |
|---|---:|---:|---:|---:|---:|---:|
| peaking | 2.348 | 1.942 | 1.290 | 0.840 | 0.703 | 0.700 |
| low-shelf | 6.021 | 6.021 | 2.742 | 0.502 | 0.429 | 0.432 |
| high-shelf | 6.021 | 6.021 | 2.742 | 0.502 | 0.429 | 0.432 |
| low-pass | 3.081 | 2.742 | 1.161 | 1.035 | 0.888 | 0.869 |
| high-pass | 8.159 | 6.686 | 1.725 | 1.208 | 1.335 | 1.187 |
| notch | 14.491 | 10.538 | 2.429 | 1.315 | 1.377 | 1.223 |
| all-pass | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 |

Where (the filter and frequency of each worst case):

| Type | Rate | Error (dB) | Filter |
|---|---|---:|---|
| peaking | 44.1 kHz | 2.348 | 20000 Hz (clamped to 19845), Q 4, -12 dB; at 22.05 kHz |
| peaking | 48 kHz | 1.942 | 20000 Hz, Q 4, +12 dB; at 24.00 kHz |
| peaking | 88.2 kHz | 1.290 | 20000 Hz, Q 0.707, -12 dB; at 44.10 kHz |
| peaking | 176.4 kHz | 0.840 | 10000 Hz, Q 0.1, -12 dB; at 88.20 kHz |
| peaking | 352.8 kHz | 0.703 | 20000 Hz, Q 0.1, -12 dB; at 176.40 kHz |
| peaking | 384 kHz | 0.700 | 20000 Hz, Q 0.1, +12 dB; at 192.00 kHz |
| low-shelf | 44.1 kHz | 6.021 | 15000 Hz, Q 20, +12 dB; at 22.05 kHz |
| low-shelf | 48 kHz | 6.021 | 20000 Hz, Q 20, +6 dB; at 24.00 kHz |
| low-shelf | 88.2 kHz | 2.742 | 20000 Hz, Q 20, +12 dB; at 44.10 kHz |
| low-shelf | 176.4 kHz | 0.502 | 10000 Hz, Q 0.1, -12 dB; at 88.20 kHz |
| low-shelf | 352.8 kHz | 0.429 | 20000 Hz, Q 0.1, -12 dB; at 176.40 kHz |
| low-shelf | 384 kHz | 0.432 | 20000 Hz, Q 0.1, +12 dB; at 192.00 kHz |
| high-shelf | 44.1 kHz | 6.021 | 15000 Hz, Q 20, +12 dB; at 22.05 kHz |
| high-shelf | 48 kHz | 6.021 | 15000 Hz, Q 20, +12 dB; at 24.00 kHz |
| high-shelf | 88.2 kHz | 2.742 | 20000 Hz, Q 20, +12 dB; at 44.10 kHz |
| high-shelf | 176.4 kHz | 0.502 | 10000 Hz, Q 0.1, -12 dB; at 88.20 kHz |
| high-shelf | 352.8 kHz | 0.429 | 20000 Hz, Q 0.1, +12 dB; at 176.40 kHz |
| high-shelf | 384 kHz | 0.432 | 20000 Hz, Q 0.1, -12 dB; at 192.00 kHz |
| low-pass | 44.1 kHz | 3.081 | 20000 Hz (clamped to 19845), Q 20; at 22.05 kHz |
| low-pass | 48 kHz | 2.742 | 20000 Hz, Q 20; at 24.00 kHz |
| low-pass | 88.2 kHz | 1.161 | 20000 Hz, Q 4; at 44.10 kHz |
| low-pass | 176.4 kHz | 1.035 | 20000 Hz, Q 0.707; at 88.20 kHz |
| low-pass | 352.8 kHz | 0.888 | 20000 Hz, Q 20; at 176.40 kHz |
| low-pass | 384 kHz | 0.869 | 20000 Hz, Q 20; at 192.00 kHz |
| high-pass | 44.1 kHz | 8.159 | 20000 Hz (clamped to 19845), Q 20; at 22.05 kHz |
| high-pass | 48 kHz | 6.686 | 20000 Hz, Q 20; at 24.00 kHz |
| high-pass | 88.2 kHz | 1.725 | 20000 Hz, Q 0.1; at 44.10 kHz |
| high-pass | 176.4 kHz | 1.208 | 20000 Hz, Q 0.1; at 88.20 kHz |
| high-pass | 352.8 kHz | 1.335 | 15000 Hz, Q 0.1; at 176.40 kHz |
| high-pass | 384 kHz | 1.187 | 15000 Hz, Q 0.1; at 192.00 kHz |
| notch | 44.1 kHz | 14.491 | 20000 Hz (clamped to 19845), Q 0.5; at 22.05 kHz |
| notch | 48 kHz | 10.538 | 20000 Hz, Q 0.5; at 24.00 kHz |
| notch | 88.2 kHz | 2.429 | 20000 Hz, Q 0.1; at 44.10 kHz |
| notch | 176.4 kHz | 1.315 | 20000 Hz, Q 0.1; at 88.20 kHz |
| notch | 352.8 kHz | 1.377 | 15000 Hz, Q 0.1; at 176.40 kHz |
| notch | 384 kHz | 1.223 | 15000 Hz, Q 0.1; at 192.00 kHz |
| all-pass | 44.1 kHz | 0.000 | 20000 Hz (clamped to 19845), Q 20; at 20.01 kHz |
| all-pass | 48 kHz | 0.000 | 20000 Hz, Q 4; at 20.39 kHz |
| all-pass | 88.2 kHz | 0.000 | 20000 Hz, Q 20; at 20.01 kHz |
| all-pass | 176.4 kHz | 0.000 | 20000 Hz, Q 20; at 20.13 kHz |
| all-pass | 352.8 kHz | 0.000 | 20000 Hz, Q 20; at 20.03 kHz |
| all-pass | 384 kHz | 0.000 | 20000 Hz, Q 20; at 20.04 kHz |

### Method check: processing path against the library's |H|

The FFT of every measured impulse response (all 1680 records, at 512 log-spaced bins) against `CompiledEq::magnitude` at the
same bins: largest |difference| relative to the record's peak gain **2.1e-11** (tolerance 1e-09):
yes. The SVF processing in blocks, the state carry and the magnitude function agree, so the prototype
comparison above measures the design, not the method. Longest record: 8388608 frames.

### Auto-preamp

Stereo chains through the same path: primary `peaking:60:0.7:6,peaking:3150:4:4@FL,high-shelf:10000:0.707:6@FR,low-pass:18000:2` with overlay `low-shelf:100:0.707:3,peaking:8000:2:-4` (`boost`, preamp `auto`; `fixed`,
preamp -2.5 dB), and the cut-only `peaking:200:1:-6,high-shelf:8000:0.707:-3` (`cut`, auto). Measured peak = largest |FFT| over both channels and every
bin up to Nyquist, preamp included. `auto` must put it at 0 dB (at most 1e-06 dB above, at most
0.01 dB below); `fixed` must apply the preamp verbatim (peak = peak gain + preamp); a cut-only chain gets no preamp.

| Rate | Chain | Peak gain (dB) | Preamp (dB) | Measured peak (dB) | Method dev. | Pass |
|---|---|---:|---:|---:|---:|:---:|
| 44.1 kHz | boost | +11.0833 | -11.0833 | -0.000000 | 6.9e-15 | yes |
| 44.1 kHz | fixed | +11.0833 | -2.5000 | +8.583266 | 7.0e-15 | yes |
| 44.1 kHz | cut | +0.0000 | +0.0000 | -0.000000 | 2.1e-15 | yes |
| 48 kHz | boost | +11.1651 | -11.1651 | -0.000000 | 2.5e-15 | yes |
| 48 kHz | fixed | +11.1651 | -2.5000 | +8.665148 | 2.6e-15 | yes |
| 48 kHz | cut | +0.0000 | +0.0000 | -0.000000 | 8.9e-16 | yes |
| 88.2 kHz | boost | +11.2934 | -11.2934 | -0.000000 | 6.6e-15 | yes |
| 88.2 kHz | fixed | +11.2934 | -2.5000 | +8.793442 | 6.6e-15 | yes |
| 88.2 kHz | cut | +0.0000 | +0.0000 | -0.000000 | 6.2e-15 | yes |
| 176.4 kHz | boost | +11.3040 | -11.3040 | -0.000000 | 3.4e-14 | yes |
| 176.4 kHz | fixed | +11.3040 | -2.5000 | +8.804006 | 3.4e-14 | yes |
| 176.4 kHz | cut | +0.0000 | +0.0000 | +0.000000 | 1.2e-14 | yes |
| 352.8 kHz | boost | +11.3039 | -11.3039 | -0.000000 | 1.3e-13 | yes |
| 352.8 kHz | fixed | +11.3039 | -2.5000 | +8.803930 | 1.3e-13 | yes |
| 352.8 kHz | cut | +0.0000 | +0.0000 | +0.000000 | 2.0e-14 | yes |
| 384 kHz | boost | +11.3030 | -11.3030 | -0.000000 | 3.0e-14 | yes |
| 384 kHz | fixed | +11.3030 | -2.5000 | +8.803031 | 3.0e-14 | yes |
| 384 kHz | cut | +0.0000 | +0.0000 | -0.000000 | 9.0e-16 | yes |

---

## The EQ on the production DSD chain: quality anchors

Does a boosting preset at its auto-preamp keep the production DSD chain within `Design.md §8.6`? Harness mode
`dsd-chain` builds the chain as `OfflinePipeline` builds it for a DSD target (`TileProcessor::new_with_input`, the
workers' input stage; FL and FR, inline): input -> profile gain `L - M` -> **parametric EQ** (`InputTileControls.eq`,
compiled by `CompiledEq::compile` for FL/FR at the cascade input rate with `PreampMode::Auto`, as the offline pipeline
compiles the configured slots) -> `DcBlocker` -> `HalfBandCascade` (linear, apodization `off`) -> `Modulator` (`reference`
preset, TPDF dither, channel seeds `seed_base + channel`). Every record is checked bit for bit against a per-sample
modulator per channel.

**Preset** (`eq-impulse` syntax): `low-shelf:100:0.707:6,peaking:1000:1.4:4@FR,high-shelf:8000:0.707:4`. Peak gain +6.0000 dB (towards DC, the bass shelf),
auto-preamp -6.0000 dB at 44.1 kHz (-6.0000 dB at 48 kHz). FL/FR gain with the preamp: 1 kHz
-5.999 / -1.999 dB, 29.6 Hz -0.050 / -0.048 dB (44.1k family).

**Source.** PCM at the family's base rate (44.1/48 kHz; the EQ runs at that rate for every DSD rate). The anchors are not
judged on a DSD source: its own modulator's in-band noise survives decimation (remodulation.md, "Source noise") and would
be counted against the chain. Stimuli (dither on, DC blocker on, settled for 30 DC-blocker time constants): signal.md's
production set (1 kHz at 0 dBFS with `M = 0`, the 1 kHz level sweep 0 to -120 dBFS, silence, DC -40/-80 dBFS, SMPTE, CCIF)
plus the **input limit at the EQ's peak gain**: a 30 Hz tone at 0 dBFS with `M = 0` (long record, ~2.7 Hz bins), which reaches
the modulator within 0.05 dB of `L`. Every stimulus runs with and without the EQ.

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
harness), within signal.md's tolerance (0.01 dB up to 10 kHz, the tier's flatness above, plus the tone-bin reading
error). Worst error up to 10 kHz with the EQ: 0.0382 dB. Quality figures are the worst over both channels and every
production record (the input-limit records and the long records included).

### Quality requirements with and without the EQ

| Order | Rate | Tier | EQ | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Max level error > 10 kHz (dB) | Verdict |
|---:|---|:---:|:---:|---:|---:|---:|---:|---:|---|
| 5 | `DSD64` | A | on | >= 124 | -130.7 (1k_-6 FR) | -115.7 | -116.0 (1k_-40 FL) | 0.0110 | **PASS** |
| 5 | `DSD64` | A | off | >= 124 | -128.7 (ccif FR) | -115.7 | -115.8 (1k_-40 FR) | 0.0110 | **PASS** |
| 5 | `DSD128` | B | on | 142.1 | -157.2 (1k_-6 FR) | -146.2 | -141.3 (1k_-40 FL) | 0.0027 | **PASS** |
| 5 | `DSD128` | B | off | 141.5 | -156.9 (1k_-60 FL) | -144.2 | -143.2 (1k_-60 FR) | 0.0027 | **PASS** |
| 5 | `DSD256` | B | on | 150.6 | -170.4 (ccif FR) | -161.8 | -151.5 (1k_-60 FL) | 0.0007 | **PASS** |
| 5 | `DSD256` | B | off | 152.4 | -172.1 (smpte FR) | -162.7 | -152.6 (1k_-60 FR) | 0.0007 | **PASS** |
| 5 | `DSD64_48` | A | on | 130.2 | -134.1 (1k_-1 FL) | -120.2 | -120.2 (1k_-40 FR) | 0.0092 | **PASS** |
| 5 | `DSD64_48` | A | off | 128.1 | -137.3 (smpte FL) | -120.2 | -120.5 (1k_-40 FR) | 0.0092 | **PASS** |
| 5 | `DSD128_48` | B | on | 143.5 | -162.6 (1k_-6 FR) | -148.2 | -141.7 (1k_-40 FL) | 0.0023 | **PASS** |
| 5 | `DSD128_48` | B | off | 141.9 | -161.8 (1k_-60 FR) | -148.5 | -143.4 (1k_-60 FL) | 0.0023 | **PASS** |
| 5 | `DSD256_48` | B | on | 154.5 | -174.1 (ccif FR) | -166.3 | -155.3 (1k_-60 FL) | 0.0006 | **PASS** |
| 5 | `DSD256_48` | B | off | 156.6 | -176.7 (ccif FR) | -167.7 | -156.2 (1k_-60 FL) | 0.0006 | **PASS** |
| 7 | `DSD64` | A | on | >= 141 | -149.8 (smpte FL) | -134.5 | -136.0 (lf_L FR) | 0.0150 | **PASS** |
| 7 | `DSD64` | A | off | 139.1 | -148.2 (1k_-6 FR) | -134.5 | -136.0 (lf_L FR) | 0.0150 | **PASS** |
| 7 | `DSD128` | B | on | 154.6 | -171.2 (1k_-20 FR) | -159.4 | -155.1 (1k_-40 FL) | 0.0038 | **PASS** |
| 7 | `DSD128` | B | off | 156.1 | -173.2 (dc_-40 FL) | -160.5 | -157.4 (1k_-60 FR) | 0.0038 | **PASS** |
| 7 | `DSD256` | B | on | 168.4 | -188.2 (1k_-6 FR) | -174.6 | -169.3 (1k_-60 FR) | 0.0009 | **PASS** |
| 7 | `DSD256` | B | off | 165.8 | -188.6 (ccif FR) | -173.3 | -167.2 (1k_-60 FR) | 0.0009 | **PASS** |
| 7 | `DSD64_48` | A | on | 148.3 | -154.8 (1k_-6 FR) | -138.3 | -140.8 (lf_L FR) | 0.0127 | **PASS** |
| 7 | `DSD64_48` | A | off | 143.0 | -155.4 (1k_-3 FR) | -138.3 | -140.7 (lf_L FL) | 0.0127 | **PASS** |
| 7 | `DSD128_48` | B | on | 146.4 | -165.1 (smpte FR) | -150.7 | -147.4 (1k_-60 FR) | 0.0032 | **PASS** |
| 7 | `DSD128_48` | B | off | 147.1 | -164.4 (smpte FL) | -151.5 | -148.6 (1k_-40 FR) | 0.0032 | **PASS** |
| 7 | `DSD256_48` | B | on | 160.8 | -175.4 (smpte FL) | -166.3 | -162.6 (1k_-60 FR) | 0.0008 | **PASS** |
| 7 | `DSD256_48` | B | off | 162.1 | -177.3 (smpte FR) | -164.8 | -163.3 (1k_-20 FR) | 0.0008 | **PASS** |

### Input limit and overloads

Every record of both channels, with and without the EQ: overloads (any fails the run), the largest integrator state
(bound 50), and the modulator input peak re `L` for the two input-limit stimuli (0 dBFS at `M = 0`). "EQ gain" is the
realised gain at the tone, FL / FR.

| Order | Rate | Overloads, EQ / no EQ | Max state, EQ / no EQ | 1 kHz at L: EQ gain (dB) | 1 kHz at L: mod. input re L, EQ / no EQ (dB) | 30 Hz at L: EQ gain (dB) | 30 Hz at L: mod. input re L, EQ / no EQ (dB) |
|---:|---|---:|---:|---:|---:|---:|---:|
| 5 | `DSD64` | 0 / 0 | 1.103 / 1.126 | -5.999 / -1.999 | -1.999 / -0.000 | -0.050 / -0.048 | -0.053 / -0.005 |
| 5 | `DSD128` | 0 / 0 | 1.028 / 1.075 | -5.999 / -1.999 | -1.999 / -0.000 | -0.050 / -0.048 | -0.053 / -0.005 |
| 5 | `DSD256` | 0 / 0 | 0.657 / 0.666 | -5.999 / -1.999 | -1.999 / -0.000 | -0.050 / -0.048 | -0.053 / -0.005 |
| 5 | `DSD64_48` | 0 / 0 | 1.162 / 1.139 | -5.998 / -1.998 | -1.998 / -0.000 | -0.048 / -0.046 | -0.051 / -0.005 |
| 5 | `DSD128_48` | 0 / 0 | 0.958 / 0.996 | -5.998 / -1.999 | -1.999 / -0.000 | -0.048 / -0.046 | -0.051 / -0.005 |
| 5 | `DSD256_48` | 0 / 0 | 0.649 / 0.656 | -5.998 / -1.999 | -1.999 / -0.000 | -0.048 / -0.046 | -0.051 / -0.005 |
| 7 | `DSD64` | 0 / 0 | 1.179 / 1.227 | -5.999 / -1.999 | -1.999 / -0.000 | -0.050 / -0.048 | -0.053 / -0.005 |
| 7 | `DSD128` | 0 / 0 | 0.760 / 0.764 | -5.999 / -1.999 | -1.999 / -0.000 | -0.050 / -0.048 | -0.053 / -0.005 |
| 7 | `DSD256` | 0 / 0 | 0.453 / 0.454 | -5.999 / -1.999 | -1.999 / -0.000 | -0.050 / -0.048 | -0.053 / -0.005 |
| 7 | `DSD64_48` | 0 / 0 | 1.112 / 1.125 | -5.998 / -1.998 | -1.998 / -0.000 | -0.048 / -0.046 | -0.051 / -0.005 |
| 7 | `DSD128_48` | 0 / 0 | 0.584 / 0.588 | -5.998 / -1.999 | -1.999 / -0.000 | -0.048 / -0.046 | -0.051 / -0.005 |
| 7 | `DSD256_48` | 0 / 0 | 0.364 / 0.365 | -5.998 / -1.999 | -1.999 / -0.000 | -0.048 / -0.046 | -0.051 / -0.005 |

### DSD source with the EQ (overload and level check)

The hottest same-rate DSD source (`--source sine:max`, the highest shipped `L` at that rate, through a production modulator)
at `M = 0` with the EQ, which here runs at the intermediate rate on the decimated stream, ultrasonic source noise included
(the treble shelf lifts it by up to +4 dB before the preamp). Gated: no overload in the chain or the source modulator, and
the 1 kHz level within signal.md's tolerance of the requested level plus the EQ gain. Not an anchor record (see "Source").

| Order | Rate | EQ rate (kHz) | Preamp (dB) | Source level (dBFS) | Overloads | Max state | Mod. input peak re L (dB) | Level error FL / FR (dB) |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 5 | `DSD64` | 176.4 | -6.0000 | -3.00 | 0 | 0.921 | -3.884 | +0.0001 / +0.0001 |
| 5 | `DSD128` | 352.8 | -6.0000 | -2.00 | 0 | 0.847 | -3.571 | +0.0000 / +0.0000 |
| 5 | `DSD256` | 352.8 | -6.0000 | -1.75 | 0 | 0.564 | -3.608 | -0.0000 / -0.0000 |
| 5 | `DSD64_48` | 192 | -6.0000 | -2.75 | 0 | 0.927 | -3.611 | +0.0001 / +0.0001 |
| 5 | `DSD128_48` | 384 | -6.0000 | -1.75 | 0 | 0.820 | -3.112 | +0.0000 / +0.0000 |
| 5 | `DSD256_48` | 384 | -6.0000 | -1.75 | 0 | 0.565 | -3.604 | -0.0000 / -0.0000 |
| 7 | `DSD64` | 176.4 | -6.0000 | -3.00 | 0 | 0.939 | -3.884 | +0.0001 / +0.0001 |
| 7 | `DSD128` | 352.8 | -6.0000 | -2.00 | 0 | 0.652 | -3.571 | +0.0000 / +0.0000 |
| 7 | `DSD256` | 352.8 | -6.0000 | -1.75 | 0 | 0.393 | -3.608 | +0.0000 / +0.0000 |
| 7 | `DSD64_48` | 192 | -6.0000 | -2.75 | 0 | 0.945 | -3.611 | +0.0001 / +0.0001 |
| 7 | `DSD128_48` | 384 | -6.0000 | -1.75 | 0 | 0.515 | -3.112 | +0.0000 / +0.0000 |
| 7 | `DSD256_48` | 384 | -6.0000 | -1.75 | 0 | 0.314 | -3.604 | -0.0000 / -0.0000 |

**Failing checks:** none.
