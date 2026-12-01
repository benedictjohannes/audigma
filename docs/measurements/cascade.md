# audigma — Cascade Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Half-band interpolation cascade as implemented (impulse response, tones) and cascade + modulator end to end.

---

## Implemented half-band cascade (impulse response)

Measured through `HalfBandCascade` (harness mode `cascade-impulse`): a unit impulse at the 44.1 kHz baseband rate, response
FFT-ed with 512 baseband frames (zero padded x8). The cascade is linear and time-invariant from the baseband
input, so this response describes it completely. The requirement (`Design.md` §8.6: image rejection >= 120 dB, passband
deviation <= 0.01 dB with apodization `off`) is checked in the index's compliance table. "Image rejection" is the worst level inside the bands `k*44.1 kHz +- 20 kHz` (k = 1, 2, ...) that must be removed;
"droop" is the gain at that frequency relative to DC. Every filter is designed for >= 140 dB (`design_halfband.py`); apodization
is `off` (half-band, stopband 24.1 kHz) or the pass edge of an apodizing stage 0 whose stopband is the source Nyquist (22.05 kHz).
A 48 kHz stage 0 runs the same half-band scaled by 48/44.1, or for every apodizing setting one design from 20 kHz to 24 kHz
(rows `48k`, measured with a 48 kHz baseband).

### Stage designs (`design_halfband.py`)

Interpolation stage k outputs at 88.2 kHz x 2^k; pass 20 kHz, stop at the mirror `fs/2 - 20 kHz`. The decimator runs the same
designs from its output backwards (its last stage is stage 0).

| Stage | Output rate | Taps | Stopband from | Design rejection, linear (dB) | Design rejection, minimum (dB) |
|---:|---:|---:|---:|---:|---:|
| 0 | 88.2 kHz | 199 | 24.1 kHz | 145.7 | 145.7 |
| 1 | 176.4 kHz | 31 | 68.2 kHz | 150.9 | 150.9 |
| 2 | 352.8 kHz | 19 | 156.4 kHz | 160.1 | 160.1 |
| 3 | 705.6 kHz | 15 | 332.8 kHz | 177.8 | 177.8 |
| 4 | 1,411.2 kHz | 11 | 685.6 kHz | 170.3 | 170.3 |
| 5 | 2,822.4 kHz | 11 | 1,391.2 kHz | 195.6 | 195.6 |
| 6 | 5,644.8 kHz | 7 | 2,802.4 kHz | 162.0 | 162.0 |
| 7 | 11,289.6 kHz | 7 | 5,624.8 kHz | 186.1 | 186.1 |
| 8 | 22,579.2 kHz | 7 | 11,269.6 kHz | 210.2 | 210.2 |

| Apodizing stage 0 | Taps | Stopband from | Design rejection, linear (dB) | minimum (dB) |
|---|---:|---:|---:|---:|
| 18000 Hz (44.1 kHz) | 209 | 22.05 kHz | 143.0 | 143.0 |
| 18500 Hz (44.1 kHz) | 237 | 22.05 kHz | 143.0 | 143.0 |
| 19000 Hz (44.1 kHz) | 277 | 22.05 kHz | 143.0 | 143.0 |
| 20000 Hz (44.1 kHz) | 409 | 22.05 kHz | 141.8 | 141.8 |
| 20000 Hz (48 kHz) | 229 | 24 kHz | 143.0 | 143.0 |

### Every stage against the design

The design cascade is rebuilt in Python from the `design_halfband.py` taps of each stage (zero-stuff by 2, filter with 2h) and
compared sample by sample with the measured impulse response, after the best integer alignment. Deviation is relative to the
response peak; tolerance 1e-12.

| Phase | Apod. | K = 1 | K = 2 | K = 3 | K = 4 | K = 6 | K = 9 | Match |
|---|---|---:|---:|---:|---:|---:|---:|:---:|
| linear | off | 0.0e+00 | 2.2e-16 | 2.2e-16 | 3.3e-16 | 3.3e-16 | 5.6e-16 | yes |
| linear | 18000 Hz | 0.0e+00 | 2.4e-16 | 3.7e-16 | 3.7e-16 | 4.9e-16 | 6.1e-16 | yes |
| linear | 18500 Hz | 0.0e+00 | 1.2e-16 | 1.2e-16 | 1.8e-16 | 2.4e-16 | 4.8e-16 | yes |
| linear | 19000 Hz | 0.0e+00 | 3.6e-16 | 3.6e-16 | 3.6e-16 | 6.0e-16 | 7.2e-16 | yes |
| linear | 20000 Hz | 0.0e+00 | 2.3e-16 | 3.5e-16 | 3.5e-16 | 4.7e-16 | 8.2e-16 | yes |
| minimum | off | 0.0e+00 | 1.6e-16 | 3.2e-16 | 4.8e-16 | 8.0e-16 | 9.6e-16 | yes |
| minimum | 18000 Hz | 0.0e+00 | 1.8e-16 | 2.7e-16 | 4.5e-16 | 7.1e-16 | 7.1e-16 | yes |
| minimum | 18500 Hz | 0.0e+00 | 1.8e-16 | 3.6e-16 | 5.3e-16 | 5.3e-16 | 1.1e-15 | yes |
| minimum | 19000 Hz | 0.0e+00 | 3.6e-16 | 3.5e-16 | 3.5e-16 | 7.1e-16 | 8.9e-16 | yes |
| minimum | 20000 Hz | 0.0e+00 | 3.5e-16 | 3.5e-16 | 3.5e-16 | 5.3e-16 | 8.8e-16 | yes |
| linear | 48k: off | 0.0e+00 | 2.2e-16 | 2.2e-16 | 3.3e-16 | 3.3e-16 | 5.6e-16 | yes |
| linear | 48k: any edge (20 kHz) | 0.0e+00 | 2.4e-16 | 3.6e-16 | 4.8e-16 | 6.1e-16 | 8.5e-16 | yes |
| minimum | 48k: off | 0.0e+00 | 1.6e-16 | 3.2e-16 | 4.8e-16 | 8.0e-16 | 9.6e-16 | yes |
| minimum | 48k: any edge (20 kHz) | 0.0e+00 | 1.8e-16 | 3.6e-16 | 7.1e-16 | 1.1e-15 | 1.2e-15 | yes |

### Stage 0 (K = 1) against the design

| Phase | Apod. | Design ripple (dB) | Measured ripple (dB) | Design rejection (dB) | Measured rejection (dB) | Match |
|---|---|---:|---:|---:|---:|:---:|
| linear | off | 4.50e-07 | 4.47e-07 | 145.7 | 145.8 | yes |
| linear | 18000 Hz | 6.37e-07 | 6.37e-07 | 143.0 | 143.0 | yes |
| linear | 18500 Hz | 6.25e-07 | 6.23e-07 | 143.0 | 143.2 | yes |
| linear | 19000 Hz | 6.17e-07 | 6.04e-07 | 143.0 | 143.2 | yes |
| linear | 20000 Hz | 7.39e-07 | 5.83e-07 | 141.8 | 141.8 | yes |
| minimum | off | 1.86e-06 | 1.79e-06 | 145.7 | 145.8 | yes |
| minimum | 18000 Hz | 6.38e-07 | 6.38e-07 | 143.0 | 143.0 | yes |
| minimum | 18500 Hz | 2.64e-06 | 2.63e-06 | 143.0 | 143.2 | yes |
| minimum | 19000 Hz | 1.43e-06 | 1.43e-06 | 143.0 | 143.1 | yes |
| minimum | 20000 Hz | 2.51e-06 | 2.31e-06 | 141.8 | 141.8 | yes |
| linear | 48k: off | 4.50e-07 | 4.47e-07 | 145.7 | 145.8 | yes |
| linear | 48k: any edge (20 kHz) | 6.28e-07 | 6.28e-07 | 143.0 | 143.1 | yes |
| minimum | 48k: off | 1.86e-06 | 1.79e-06 | 145.7 | 145.8 | yes |
| minimum | 48k: any edge (20 kHz) | 1.75e-06 | 1.75e-06 | 143.0 | 143.1 | yes |

Bands: `off` passband 0-20 kHz, stopband 24.1 kHz-Nyquist (x 48/44.1 at 48 kHz); apodizing passband 0-edge, stopband from the source Nyquist (the design's own definition). Match = rejection within 1.0 dB and ripple within 0.0001 dB of the design. The tails of all impulse records are below 1e-12 of the energy, so 512 frames capture the full response.

### Full cascade at DSD64 (K = 6, 64x), all filter settings

| Phase | Apod. | Ripple 0-20 kHz (dB) | Gain @ 17.5 kHz (dB) | Gain @ 20 kHz (dB) | Gain @ 22.05 kHz (dB) | Image rejection, band 1 (dB) | Worst image rejection (dB) | Group delay @ 1 kHz (ms) | @ 20 kHz (ms) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| linear | off | 0.000001 | -0.000 | -0.000 | -6.0 | 145.8 | 145.8 | 1.271 | 1.271 |
| linear | 18000 Hz | 5.616201 | -0.000 | -5.698 | -160.3 | 149.8 | 149.8 | 1.316 | 1.316 |
| linear | 18500 Hz | 2.747538 | -0.000 | -2.803 | -145.3 | 149.9 | 149.9 | 1.475 | 1.475 |
| linear | 19000 Hz | 0.785499 | -0.000 | -0.812 | -172.0 | 151.6 | 151.6 | 1.701 | 1.701 |
| linear | 20000 Hz | 0.000001 | -0.000 | -0.000 | -141.8 | 154.4 | 152.1 | 2.450 | 2.450 |
| minimum | off | 0.000002 | -0.000 | -0.000 | -6.0 | 145.8 | 145.8 | 0.086 | 0.298 |
| minimum | 18000 Hz | 5.616201 | -0.000 | -5.698 | -160.2 | 149.8 | 149.8 | 0.100 | 0.703 |
| minimum | 18500 Hz | 2.747541 | -0.000 | -2.803 | -145.3 | 149.9 | 149.9 | 0.100 | 0.719 |
| minimum | 19000 Hz | 0.785502 | -0.000 | -0.812 | -170.8 | 151.6 | 151.6 | 0.100 | 0.708 |
| minimum | 20000 Hz | 0.000002 | -0.000 | -0.000 | -141.8 | 154.4 | 152.1 | 0.100 | 0.589 |

### Rate family: 44.1 kHz vs 48 kHz sources (K = 6, DSD64 / DSD64_48)

The half-band stages are the same normalised filters for both families, so a 48 kHz source sees them scaled by 48/44.1. Every
apodizing setting runs the 48 kHz stage 0 (pass 20 kHz, stop 24 kHz) there, so the 48k column is the same for all of them.
The audio band stays 20 kHz, so the 48k family has a wider first image gap (28 kHz instead of 24.1 kHz). Image bands: `k*fs +- 20 kHz`.

| Phase | Apod. | Gain @ 20 kHz, 44.1k / 48k (dB) | Ripple 0-20 kHz, 44.1k / 48k (dB) | Worst image rejection, 44.1k / 48k (dB) | Group delay @ 1 kHz, 44.1k / 48k (ms) |
|---|---|---:|---:|---:|---:|
| linear | off | -0.000 / 0.000 | 7.54e-07 / 7.54e-07 | 145.8 / 145.8 | 1.271 / 1.167 |
| linear | 18000 Hz | -5.698 / -0.000 | 5.62e+00 / 6.96e-07 | 149.8 / 152.4 | 1.316 / 1.313 |
| linear | 18500 Hz | -2.803 / -0.000 | 2.75e+00 / 6.96e-07 | 149.9 / 152.4 | 1.475 / 1.313 |
| linear | 19000 Hz | -0.812 / -0.000 | 7.85e-01 / 6.96e-07 | 151.6 / 152.4 | 1.701 / 1.313 |
| linear | 20000 Hz | -0.000 / -0.000 | 7.13e-07 / 6.96e-07 | 152.1 / 152.4 | 2.450 / 1.313 |
| minimum | off | -0.000 / -0.000 | 1.95e-06 / 1.51e-06 | 145.8 / 145.8 | 0.086 / 0.079 |
| minimum | 18000 Hz | -5.698 / -0.000 | 5.62e+00 / 1.95e-06 | 149.8 / 152.4 | 0.100 / 0.092 |
| minimum | 18500 Hz | -2.803 / -0.000 | 2.75e+00 / 1.95e-06 | 149.9 / 152.4 | 0.100 / 0.092 |
| minimum | 19000 Hz | -0.812 / -0.000 | 7.86e-01 / 1.95e-06 | 151.6 / 152.4 | 0.100 / 0.092 |
| minimum | 20000 Hz | -0.000 / -0.000 | 2.48e-06 / 1.95e-06 | 152.1 / 152.4 | 0.100 / 0.092 |

Worst image rejection over all 24 combinations, 48k family: **145.8 dB** (44.1k family, 60 combinations: 145.8 dB).

### Stage count (K) scaling, `linear` / `off`

K = 1..4 are the PCM tiers (88.2k..705.6k), K = 6 is DSD64 and K = 9 is DSD512.

| K | Output rate | DC gain (dB) | Ripple 0-20 kHz (dB) | Worst image rejection (dB) | Image rejection per band 1, 2, 3 (dB) | Group delay @ 1 kHz (ms) |
|---:|---:|---:|---:|---:|---|---:|
| 1 | 88.2 kHz | 1.93e-15 | 4.47e-07 | 145.8 | 145.8 | 1.134 |
| 2 | 176.4 kHz | 0.00e+00 | 6.88e-07 | 145.8 | 145.8, 150.9 | 1.224 |
| 3 | 352.8 kHz | 0.00e+00 | 7.42e-07 | 145.8 | 145.8, 152.1, 199.7 | 1.253 |
| 4 | 705.6 kHz | 1.93e-15 | 7.45e-07 | 145.8 | 145.8, 152.1, 200.7 | 1.264 |
| 6 | 2,822.4 kHz | 0.00e+00 | 7.54e-07 | 145.8 | 145.8, 152.1, 200.8 | 1.271 |
| 9 | 22,579.2 kHz | 0.00e+00 | 7.85e-07 | 145.8 | 145.8, 152.1, 200.8 | 1.272 |

Worst image rejection over all 60 combinations (2 phases x 5 apodizations x K in [1, 2, 3, 4, 6, 9]): **145.8 dB**; largest DC-gain deviation 5.79e-15 dB.

---

## Cascade tone cross-check

Coherent tones (1, 10, 18, 20, 21, 22 kHz, -6 dBFS) pushed through the same cascade (harness mode `cascade-tone`, 4096 baseband
frames, Nuttall window). "Predicted" is `|H(f)|` of the impulse response above evaluated at the exact tone frequency. This validates the
impulse method (tile boundaries, state handling, FTZ/DAZ); the spur column is the strongest component outside the tone, so it is the
actual image/alias level seen with a real signal.

| Phase | Apod. | K | Max measured-predicted gain difference (dB) | Gain @ 20 kHz measured (dB) | Gain @ 22 kHz measured (dB) | Worst spur, tones <= 20 kHz (dBc) | Spur frequency (kHz) | Agrees |
|---|---|---:|---:|---:|---:|---:|---:|:---:|
| linear | off | 1 | 2.24e-09 | -0.0000 | -5.349 | -142.1 | 24.08 | yes |
| linear | off | 6 | 2.24e-09 | -0.0000 | -5.349 | -142.1 | 24.08 | yes |
| linear | 18000 Hz | 1 | 5.97e-08 | -5.7526 | -123.116 | -147.9 | 24.08 | yes |
| linear | 18000 Hz | 6 | 5.84e-08 | -5.7526 | -123.116 | -147.9 | 24.08 | yes |
| linear | 18500 Hz | 1 | 5.60e-08 | -2.8413 | -117.871 | -147.0 | 24.08 | yes |
| linear | 18500 Hz | 6 | 5.67e-08 | -2.8413 | -117.871 | -147.0 | 24.08 | yes |
| linear | 19000 Hz | 1 | 6.60e-08 | -0.8292 | -117.674 | -150.5 | 24.08 | yes |
| linear | 19000 Hz | 6 | 6.49e-08 | -0.8292 | -117.674 | -150.5 | 24.08 | yes |
| linear | 20000 Hz | 1 | 4.21e-08 | -0.0000 | -107.223 | -158.9 | 26.09 | yes |
| linear | 20000 Hz | 6 | 7.01e-08 | -0.0000 | -107.223 | -151.8 | 68.18 | yes |
| minimum | off | 1 | 2.24e-09 | -0.0000 | -5.349 | -142.1 | 24.08 | yes |
| minimum | off | 6 | 2.24e-09 | -0.0000 | -5.349 | -142.1 | 24.08 | yes |
| minimum | 18000 Hz | 1 | 5.91e-08 | -5.7526 | -123.115 | -147.9 | 24.08 | yes |
| minimum | 18000 Hz | 6 | 5.87e-08 | -5.7526 | -123.116 | -147.9 | 24.08 | yes |
| minimum | 18500 Hz | 1 | 5.57e-08 | -2.8413 | -117.871 | -147.0 | 24.08 | yes |
| minimum | 18500 Hz | 6 | 5.68e-08 | -2.8413 | -117.871 | -147.0 | 24.08 | yes |
| minimum | 19000 Hz | 1 | 6.54e-08 | -0.8292 | -117.676 | -150.5 | 24.08 | yes |
| minimum | 19000 Hz | 6 | 6.44e-08 | -0.8292 | -117.676 | -150.5 | 24.08 | yes |
| minimum | 20000 Hz | 1 | 7.06e-08 | -0.0000 | -107.224 | -158.9 | 26.09 | yes |
| minimum | 20000 Hz | 6 | 7.07e-08 | -0.0000 | -107.224 | -151.8 | 68.18 | yes |

Agreement tolerance: 0.001 dB.

---

## End-to-End Cascade + Modulator Verification

Test conditions: Baseband PCM 1 kHz coherent tone at -6.0 dBFS through the production `DcBlocker` and `HalfBandCascade` (2^K interpolation; linear or minimum phase, apodization `off` or pass edge 20 kHz) directly into `Modulator`.
Verdict = no overload and bounded states. The quality requirements (`Design.md` §8.6) are checked on the production chain (`signal.md`), which adds the gain staging, DC blocker and dither.

### 5th-Order Modulator Pipeline

| Target Rate | Phase | Apodization | Cascade Stages | In-Band SNR | Analysis floor | SINAD (dB) | THD (dB) | Ultrasonic 20–100 kHz | Worst spur (dBc) | Peak abs state | Verdict |
|---|---|---|:---:|---:|---:|---:|---:|---:|---:|:---:|
| `DSD64` | `linear` | `off` | 6 | **114.98 dB** | 133 dB | 114.29 | -122.61 | -24.96 dB | -131.3 | 0.9884 | **PASS** |
| `DSD64` | `linear` | `20000` | 6 | **115.24 dB** | 133 dB | 114.48 | -122.42 | -24.94 dB | -129.5 | 0.9780 | **PASS** |
| `DSD64` | `minimum` | `off` | 6 | **114.97 dB** | 133 dB | 114.34 | -123.00 | -24.84 dB | -130.0 | 0.9757 | **PASS** |
| `DSD64` | `minimum` | `20000` | 6 | **115.09 dB** | 133 dB | 114.46 | -123.14 | -24.74 dB | -131.4 | 0.9750 | **PASS** |
| `DSD128` | `linear` | `off` | 7 | **144.54 dB** | 166 dB | 143.11 | -148.62 | -49.83 dB | -158.7 | 0.8739 | **PASS** |
| `DSD128` | `linear` | `20000` | 7 | **144.54 dB** | 166 dB | 143.02 | -148.30 | -49.69 dB | -158.0 | 0.8766 | **PASS** |
| `DSD128` | `minimum` | `off` | 7 | **144.64 dB** | 166 dB | 143.25 | -148.89 | -49.74 dB | -158.0 | 0.8715 | **PASS** |
| `DSD128` | `minimum` | `20000` | 7 | **144.87 dB** | 166 dB | 143.25 | -148.33 | -49.67 dB | -159.0 | 0.8678 | **PASS** |
| `DSD256` | `linear` | `off` | 8 | **164.00 dB** | 176 dB | 157.46 | -158.55 | -68.37 dB | -176.4 | 0.5546 | **PASS** |
| `DSD256` | `linear` | `20000` | 8 | **163.53 dB** | 176 dB | 157.27 | -158.44 | -68.02 dB | -173.4 | 0.5546 | **PASS** |
| `DSD256` | `minimum` | `off` | 8 | **164.09 dB** | 176 dB | 157.21 | -158.21 | -68.23 dB | -177.7 | 0.5545 | **PASS** |
| `DSD256` | `minimum` | `20000` | 8 | **163.58 dB** | 176 dB | 157.39 | -158.58 | -68.52 dB | -175.2 | 0.5561 | **PASS** |
| `DSD512` | `linear` | `off` | 9 | **188.34 dB** | 199 dB | 178.27 | -178.72 | -93.41 dB | -195.9 | 0.4321 | **PASS** |
| `DSD512` | `linear` | `20000` | 9 | **187.89 dB** | 199 dB | 178.25 | -178.75 | -93.38 dB | -195.8 | 0.4343 | **PASS** |
| `DSD512` | `minimum` | `off` | 9 | **188.26 dB** | 199 dB | 178.40 | -178.88 | -93.07 dB | -195.1 | 0.4341 | **PASS** |
| `DSD512` | `minimum` | `20000` | 9 | **187.66 dB** | 199 dB | 178.13 | -178.64 | -92.70 dB | -194.7 | 0.4332 | **PASS** |

### 7th-Order Modulator Pipeline

| Target Rate | Phase | Apodization | Cascade Stages | In-Band SNR | Analysis floor | SINAD (dB) | THD (dB) | Ultrasonic 20–100 kHz | Worst spur (dBc) | Peak abs state | Verdict |
|---|---|---|:---:|---:|---:|---:|---:|---:|---:|:---:|
| `DSD64` | `linear` | `off` | 6 | **134.04 dB** | 150 dB | 133.37 | -141.82 | -20.11 dB | -150.3 | 0.9879 | **PASS** |
| `DSD64` | `linear` | `20000` | 6 | **134.06 dB** | 150 dB | 133.40 | -141.93 | -19.84 dB | -149.2 | 1.0086 | **PASS** |
| `DSD64` | `minimum` | `off` | 6 | **133.91 dB** | 150 dB | 133.21 | -141.54 | -19.93 dB | -148.2 | 0.9868 | **PASS** |
| `DSD64` | `minimum` | `20000` | 6 | **133.88 dB** | 150 dB | 133.26 | -141.96 | -20.02 dB | -150.7 | 0.9937 | **PASS** |
| `DSD128` | `linear` | `off` | 7 | **158.92 dB** | 176 dB | 156.81 | -160.97 | -28.69 dB | -171.3 | 0.6500 | **PASS** |
| `DSD128` | `linear` | `20000` | 7 | **158.86 dB** | 176 dB | 156.82 | -161.10 | -28.50 dB | -172.4 | 0.6531 | **PASS** |
| `DSD128` | `minimum` | `off` | 7 | **158.75 dB** | 176 dB | 156.78 | -161.16 | -28.60 dB | -169.4 | 0.6486 | **PASS** |
| `DSD128` | `minimum` | `20000` | 7 | **158.89 dB** | 176 dB | 156.87 | -161.16 | -28.76 dB | -172.0 | 0.6517 | **PASS** |
| `DSD256` | `linear` | `off` | 8 | **>= 175 dB** | 185 dB | 169.54 | -170.26 | -41.01 dB | -188.2 | 0.3853 | **PASS** |
| `DSD256` | `linear` | `20000` | 8 | **>= 175 dB** | 185 dB | 169.75 | -170.61 | -41.13 dB | -187.6 | 0.3851 | **PASS** |
| `DSD256` | `minimum` | `off` | 8 | **>= 175 dB** | 185 dB | 169.60 | -170.35 | -41.30 dB | -188.7 | 0.3845 | **PASS** |
| `DSD256` | `minimum` | `20000` | 8 | **>= 175 dB** | 185 dB | 169.66 | -170.46 | -41.11 dB | -187.1 | 0.3843 | **PASS** |
| `DSD512` | `linear` | `off` | 9 | **>= 207 dB** | 217 dB | 200.20 | -200.53 | -76.93 dB | -220.5 | 0.3075 | **PASS** |
| `DSD512` | `linear` | `20000` | 9 | **>= 207 dB** | 217 dB | 199.97 | -200.29 | -77.16 dB | -222.0 | 0.3079 | **PASS** |
| `DSD512` | `minimum` | `off` | 9 | **>= 207 dB** | 217 dB | 200.17 | -200.58 | -77.19 dB | -220.8 | 0.3078 | **PASS** |
| `DSD512` | `minimum` | `20000` | 9 | **>= 207 dB** | 217 dB | 200.39 | -200.75 | -77.28 dB | -219.7 | 0.3082 | **PASS** |
