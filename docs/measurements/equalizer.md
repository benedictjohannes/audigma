# audigma — Parametric EQ Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Parametric EQ sections as realised (`CompiledEq`, impulse through the processing path) against the analog prototype at the six cascade input rates; method check; auto-preamp.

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
