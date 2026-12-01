# audigma — NTF presets Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

`[resampler] modulator_ntf` presets: per preset, order and rate, bit-exact against the pinned design, stability at L, quality against the preset's target.

---

## NTF presets

Each `[resampler] modulator_ntf` preset (`Design.md §4.3`) for every order and rate, measured on the compiled code with the
table it selects (harness `--ntf`). Per cell:

- **Bit-exact:** a direct sine (no dither, -6 dBFS or 1 dB below `L` where that is lower) equals, bit for bit,
  the Python reference loop with the pinned coefficients of that preset (`crfb_designs.json`).
- **Overloads at L:** the production modulator (TPDF dither) at exactly the table's `L`, DC and 50 Hz-20 kHz sines, 2^21 bits
  each (as in the modulator report), with 9 dither streams (seeds 12345, 1, 2, 3, 4, 5, 6, 7, 8; 12345 is the
  production default); per stimulus, the overloads summed over the streams. Any overload fails the run.
- **Above L:** the same check 0.25 dB above `L` (one guard step), reported only: the streams that overload
  there and at which stimuli. Overloads here mean `L` has no measured headroom in that cell.
- **Quality:** the production chain records of the signal report (dither on, DC blocker on: level sweep incl. 0 dBFS at
  `M = 0`, silence, DC, SMPTE, CCIF), reduced the same way. The verdict is against the preset's target anchors
  (`Design.md §8.6`): `reference` audibility and 24-bit transparency at every rate, `comfortable` audibility; the fixed
  presets have no target. A **SHORTFALL** is a cell the design marks as missing its target (`meets_target` false in
  `crfb_designs.json`: no H_inf meets it throughout its window; listed in `Design.md §8.6`); it keeps H_inf 1.40 and is
  reported, not failed.
- A cell whose coefficients equal an earlier preset's is measured once; its H_inf is marked with the preset it shares.

### `reference`

| Order | Rate | H_inf | L (dBFS) | Bit-exact | Overloads at L (DC, 50 Hz, 1k, 5k, 10k, 15k, 20k) | Streams overloading at L + 0.25 | Chain overloads | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Verdict |
|---:|---|---:|---:|:---:|---|---|---:|---:|---:|---:|---:|---|
| 5 | `DSD64` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | >= 124 | -137.9 | -116.1 | -115.7 | **SHORTFALL** (spur -137.9 dBFS > -141; noise -116.1 dBFS > -141; distortion -115.7 dBFS > -141; documented, H_inf 1.40 kept) |
| 5 | `DSD128` | 1.35 | -3.50 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 141.5 | -159.9 | -144.2 | -143.2 | **PASS** |
| 5 | `DSD256` | 1.21 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 152.4 | -173.8 | -162.6 | -152.6 | **PASS** |
| 5 | `DSD512` | 1.16 | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 176.2 | -196.2 | -184.4 | -172.2 | **PASS** |
| 5 | `DSD64_48` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 128.3 | -134.9 | -120.3 | -120.5 | **SHORTFALL** (spur -134.9 dBFS > -141; noise -120.3 dBFS > -141; distortion -120.5 dBFS > -141; documented, H_inf 1.40 kept) |
| 5 | `DSD128_48` | 1.33 | -3.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 142.0 | -162.2 | -148.5 | -143.5 | **PASS** |
| 5 | `DSD256_48` | 1.21 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 156.7 | -177.5 | -167.8 | -156.2 | **PASS** |
| 5 | `DSD512_48` | 1.18 | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 185.6 | -203.2 | -194.6 | -180.7 | **PASS** |
| 7 | `DSD64` | 1.40 | -4.50 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 139.3 | -150.0 | -134.5 | -139.3 | **SHORTFALL** (noise -134.5 dBFS > -141; distortion -139.3 dBFS > -141; documented, H_inf 1.40 kept) |
| 7 | `DSD128` | 1.25 | -2.50 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 156.3 | -173.2 | -160.5 | -157.7 | **PASS** |
| 7 | `DSD256` | 1.14 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 165.9 | -187.7 | -173.4 | -167.5 | **PASS** |
| 7 | `DSD512` | 1.11 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 203.1 | -217.5 | -203.0 | -200.0 | **PASS** |
| 7 | `DSD64_48` | 1.40 | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 143.0 | -156.7 | -138.7 | -143.5 | **SHORTFALL** (noise -138.7 dBFS > -141; documented, H_inf 1.40 kept) |
| 7 | `DSD128_48` | 1.19 | -2.25 | yes | 0, 0, 0, 0, 0, 0, 0 | **4/9** (DC) | 0 | 147.4 | -168.7 | -151.5 | -148.6 | **PASS** |
| 7 | `DSD256_48` | 1.11 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 162.1 | -179.9 | -165.6 | -163.2 | **PASS** |
| 7 | `DSD512_48` | 1.13 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | **1/9** (DC) | 0 | 215.5 | -229.9 | -216.7 | -214.3 | **PASS** |

### `comfortable`

| Order | Rate | H_inf | L (dBFS) | Bit-exact | Overloads at L (DC, 50 Hz, 1k, 5k, 10k, 15k, 20k) | Streams overloading at L + 0.25 | Chain overloads | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Verdict |
|---:|---|---:|---:|:---:|---|---|---:|---:|---:|---:|---:|---|
| 5 | `DSD64` | 1.40 (= `reference`) | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | >= 124 | -137.9 | -116.1 | -115.7 | **SHORTFALL** (met on this chain, not throughout the design window; documented, H_inf 1.40 kept) |
| 5 | `DSD128` | 1.23 | -2.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 123.7 | -144.5 | -128.8 | -124.9 | **PASS** |
| 5 | `DSD256` | 1.13 | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 135.5 | -157.0 | -147.1 | -135.3 | **PASS** |
| 5 | `DSD512` | 1.16 (= `reference`) | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 176.2 | -196.2 | -184.4 | -172.2 | **PASS** |
| 5 | `DSD64_48` | 1.40 (= `reference`) | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 128.3 | -134.9 | -120.3 | -120.5 | **PASS** |
| 5 | `DSD128_48` | 1.19 | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 121.0 | -144.5 | -132.8 | -121.9 | **PASS** |
| 5 | `DSD256_48` | 1.13 | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 139.4 | -163.1 | -151.1 | -138.9 | **PASS** |
| 5 | `DSD512_48` | 1.18 (= `reference`) | -1.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 185.6 | -203.2 | -194.6 | -180.7 | **PASS** |
| 7 | `DSD64` | 1.30 | -3.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | >= 128 | -143.2 | -121.5 | -121.9 | **PASS** |
| 7 | `DSD128` | 1.14 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 126.2 | -150.6 | -131.3 | -127.0 | **PASS** |
| 7 | `DSD256` | 1.14 (= `reference`) | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 165.9 | -187.7 | -173.4 | -167.5 | **PASS** |
| 7 | `DSD512` | 1.11 (= `reference`) | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 203.1 | -217.5 | -203.0 | -200.0 | **PASS** |
| 7 | `DSD64_48` | 1.28 | -2.75 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 130.3 | -144.4 | -126.1 | -127.5 | **PASS** |
| 7 | `DSD128_48` | 1.14 | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 131.0 | -153.3 | -135.4 | -132.4 | **PASS** |
| 7 | `DSD256_48` | 1.11 (= `reference`) | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 162.1 | -179.9 | -165.6 | -163.2 | **PASS** |
| 7 | `DSD512_48` | 1.13 (= `reference`) | -2.00 | yes | 0, 0, 0, 0, 0, 0, 0 | **1/9** (DC) | 0 | 215.5 | -229.9 | -216.7 | -214.3 | **PASS** |

### `fixed_h_inf_1_4`

| Order | Rate | H_inf | L (dBFS) | Bit-exact | Overloads at L (DC, 50 Hz, 1k, 5k, 10k, 15k, 20k) | Streams overloading at L + 0.25 | Chain overloads | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Verdict |
|---:|---|---:|---:|:---:|---|---|---:|---:|---:|---:|---:|---|
| 5 | `DSD64` | 1.40 (= `reference`) | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | >= 124 | -137.9 | -116.1 | -115.7 | — |
| 5 | `DSD128` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 146.7 | -163.6 | -149.2 | -148.7 | — |
| 5 | `DSD256` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 175.8 | -196.9 | -182.4 | -176.3 | — |
| 5 | `DSD512` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 208.1 | -224.7 | -215.7 | -207.6 | — |
| 5 | `DSD64_48` | 1.40 (= `reference`) | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 128.3 | -134.9 | -120.3 | -120.5 | — |
| 5 | `DSD128_48` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 150.7 | -167.2 | -153.4 | -152.6 | — |
| 5 | `DSD256_48` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 179.0 | -198.4 | -186.3 | -179.4 | — |
| 5 | `DSD512_48` | 1.40 | -4.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 211.5 | -229.5 | -219.7 | -210.3 | — |
| 7 | `DSD64` | 1.40 (= `reference`) | -4.50 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 139.3 | -150.0 | -134.5 | -139.3 | — |
| 7 | `DSD128` | 1.40 | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 178.2 | -190.8 | -179.2 | -180.6 | — |
| 7 | `DSD256` | 1.40 | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 222.1 | -235.3 | -221.3 | -222.7 | — |
| 7 | `DSD512` | 1.40 | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 267.5 | -262.6 | -243.8 | -265.3 | — |
| 7 | `DSD64_48` | 1.40 (= `reference`) | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 143.0 | -156.7 | -138.7 | -143.5 | — |
| 7 | `DSD128_48` | 1.40 | -4.75 | yes | 0, 0, 0, 0, 0, 0, 0 | **2/9** (DC) | 0 | 184.1 | -196.9 | -184.6 | -186.5 | — |
| 7 | `DSD256_48` | 1.40 | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 226.3 | -243.0 | -229.8 | -226.7 | — |
| 7 | `DSD512_48` | 1.40 | -5.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 271.1 | -262.8 | -243.4 | -268.0 | — |

### `fixed_h_inf_1_5`

| Order | Rate | H_inf | L (dBFS) | Bit-exact | Overloads at L (DC, 50 Hz, 1k, 5k, 10k, 15k, 20k) | Streams overloading at L + 0.25 | Chain overloads | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Verdict |
|---:|---|---:|---:|:---:|---|---|---:|---:|---:|---:|---:|---|
| 5 | `DSD64` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 127.9 | -138.3 | -120.0 | -124.5 | — |
| 5 | `DSD128` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 155.2 | -170.0 | -153.7 | -157.6 | — |
| 5 | `DSD256` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 187.8 | -196.9 | -186.6 | -190.2 | — |
| 5 | `DSD512` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 220.6 | -233.9 | -219.6 | -220.8 | — |
| 5 | `DSD64_48` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 131.0 | -142.5 | -124.5 | -127.9 | — |
| 5 | `DSD128_48` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 159.5 | -174.4 | -157.3 | -161.2 | — |
| 5 | `DSD256_48` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 191.8 | -205.0 | -191.1 | -193.7 | — |
| 5 | `DSD512_48` | 1.50 | -6.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 223.2 | -228.6 | -223.8 | -223.4 | — |
| 7 | `DSD64` | 1.50 | -7.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 146.9 | -158.1 | -141.5 | -145.8 | — |
| 7 | `DSD128` | 1.50 | -7.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 189.9 | -201.5 | -186.3 | -190.4 | — |
| 7 | `DSD256` | 1.50 | -7.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 234.6 | -243.7 | -231.6 | -235.4 | — |
| 7 | `DSD512` | 1.50 | -7.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | >= 276 | -262.6 | -243.8 | -266.0 | — |
| 7 | `DSD64_48` | 1.50 | -7.00 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 152.0 | -164.6 | -147.4 | -150.7 | — |
| 7 | `DSD128_48` | 1.50 | -7.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 194.9 | -203.6 | -191.9 | -195.4 | — |
| 7 | `DSD256_48` | 1.50 | -7.25 | yes | 0, 0, 0, 0, 0, 0, 0 | 0/9 | 0 | 239.9 | -251.8 | -236.5 | -240.5 | — |
| 7 | `DSD512_48` | 1.50 | -7.25 | yes | 0, 0, 0, 0, 0, 0, 0 | **1/9** (DC) | 0 | >= 276 | -262.8 | -243.4 | -268.2 | — |

Levels within 10 dB of the analysis floor are printed as bounds. Tone levels up to 10 kHz are
checked as in the signal report (a level error fails the run).
