# audigma — Linear-phase EQ Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Linear-phase EQ FIRs as rendered (`eq-impulse --eq-phase linear`, impulse through the engine's convolver state) against the analog prototype at 44.1 and 48 kHz, by bandwidth class; Type I symmetry; auto-preamp.

---

## Linear-phase EQ against the analog prototype

Measured through the engine's linear EQ state (harness mode `eq-impulse --eq-phase linear`): a unit impulse through one
rendered FIR in 1024-frame blocks, FFT zero padded to <= 0.5 Hz bins, against `scipy.signal.freqs` of the RBJ analog prototype
on 3000 log-spaced bins from 20 Hz to 20 kHz plus 800 within +-2 octaves of f_c.
Points where the prototype is below -60 dB are excluded. Matrix per rate (260 filters): the parametric EQ's,
without all-pass. Error = |measured - prototype| in dB.

### Bounds

| Rate | Class | Worst (dB) | Bound (dB) | Worst case | Pass |
|---|---|---:|---:|---|:---:|
| 44.1 kHz | bw >= 40 Hz | 0.053 | 0.1 | peaking 25 Hz, Q 0.1, -12 dB; at 21 Hz | yes |
| 44.1 kHz | 20 <= bw < 40 Hz | 0.106 | 0.3 | peaking 25 Hz, Q 0.707, -12 dB; at 23 Hz | yes |
| 44.1 kHz | high/low-pass, bw >= 20 Hz | 0.137 | 0.3 | low-pass 25 Hz, Q 0.1; at 768 Hz | yes |
| 44.1 kHz | bw < 20 Hz (no bound) | 55.474 | - | low-pass 25 Hz, Q 20; at 610 Hz | yes |
| 44.1 kHz | notch (no bound) | 20.879 | - | notch 25 Hz, Q 0.3; at 25 Hz | yes |
| 48 kHz | bw >= 40 Hz | 0.058 | 0.1 | peaking 25 Hz, Q 0.1, -12 dB; at 22 Hz | yes |
| 48 kHz | 20 <= bw < 40 Hz | 0.125 | 0.35 | peaking 25 Hz, Q 0.707, -12 dB; at 22 Hz | yes |
| 48 kHz | high/low-pass, bw >= 20 Hz | 0.179 | 0.35 | low-pass 25 Hz, Q 0.1; at 754 Hz | yes |
| 48 kHz | bw < 20 Hz (no bound) | 36.656 | - | high-shelf 25 Hz, Q 20, -12 dB; at 33 Hz | yes |
| 48 kHz | notch (no bound) | 22.021 | - | notch 25 Hz, Q 0.3; at 25 Hz | yes |

### Type I symmetry

The recorded response is symmetric about its delay `D` (one of [8703] samples: `(N - 1) / 2` of the taps plus the block): largest
|h[D + k] - h[D - k]| relative to the peak **8.4e-16** (tolerance 1e-09): yes.

### Analytic target

The harness's `CompiledEq::magnitude` (the target the FIR is rendered from) against the scipy prototype at 512 log-spaced bins,
relative to the peak: **6.6e-15** (tolerance 1e-09): yes.

### Auto-preamp

Stereo chains: primary `peaking:60:0.7:6,peaking:3150:4:4@FL,high-shelf:10000:0.707:6@FR,low-pass:18000:2` with overlay `low-shelf:100:0.707:3,peaking:8000:2:-4` (`boost`) and the cut-only `peaking:200:1:-6,high-shelf:8000:0.707:-3` (`cut`), preamp
`auto` (the guarded realised-FIR peak). Measured peak = largest |FFT| over both channels and every bin up to Nyquist. It may not
exceed 0 dB (by more than 1e-06 dB) and stays within 0.25 dB below it.

| Rate | Chain | Preamp (dB) | Measured peak (dB) | Pass |
|---|---|---:|---:|:---:|
| 44.1 kHz | boost | -11.4613 | -0.168480 | yes |
| 44.1 kHz | cut | -0.1682 | -0.168480 | yes |
| 48 kHz | boost | -11.4613 | -0.168480 | yes |
| 48 kHz | cut | -0.1681 | -0.168480 | yes |
