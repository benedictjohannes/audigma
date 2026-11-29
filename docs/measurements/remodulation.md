# audigma — Remodulation Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Same-rate DSD -> DSD through the production chain (DSD decode, gain L - M, DC blocker, cascade, modulator): DSD sources from 50% to 100% modulation, overloads, modulator input peak re L, tone level against PCM.

---

## Same-rate DSD -> DSD remodulation

Production chain with the default settings, harness mode `dsd-chain`, built as `OfflinePipeline` builds it for a raw DSD
input at the target's rate (`TileProcessor::new_with_input`, one channel inline): raw DSD -> DSD decode/decimation to the
intermediate rate (176.4/192 kHz for DSD64, 352.8/384 kHz above; `[input.dsd] gain_db` = 0) -> profile gain
`L - M` (`M` = 0.25 dB default, and `M = 0` for the hottest sine) -> `DcBlocker` -> `HalfBandCascade` (linear,
apodization `off`) -> `Modulator` (`reference` preset, TPDF dither, overload policy `MuteRecover`). A 100% modulation
stream decimates to 0 dBFS PCM (`Design.md §1.6`), so a source at `S` dBFS reaches the modulator at `S + L - M`.

**Sources** (generated in the harness at the target rate, the same rate the chain remodulates to):
- *Realistic:* a coherent 1 kHz sine through a production modulator at the source rate with TPDF dither (seed
  54321, independent of the target's): -6 dBFS (Scarlet Book 0 dB SACD, 50% modulation), -3 dBFS (SACD +3 dB maximum)
  and the highest `L` of any shipped order and NTF preset at that rate (§4.3 table). The source modulator is the target's
  order with the `reference` preset where its `L` covers the level, otherwise the shipped modulator with the highest `L`
  (column "Source"). Records: N = 2^20 bits after the chain settled (the DC blocker for 30 time constants,
  4.77-4.78 s of source stream); the source sine is continuous over settling and record.
- *Extreme, 100% modulation:* all ones (+1.0 DC after decimation; the DC blocker removes it, so the stress is the stream
  onset) and a square wave of alternating all-ones / all-zeros byte runs (176 bytes per half period at DSD64,
  1002.3 Hz). Both start cold (as a stream does), N = 2^20 bits from the first source bit, so the onset is
  in the record.

**Columns.** Peaks and overloads cover the whole run (settling included). "Decimated peak": the decoded PCM before the
profile gain (dBFS; above 0 is the decimator's overshoot on 100% transitions). "Mod. input peak": the cascade output
entering the modulator, dBFS and re `L`. "Max state": the largest integrator magnitude (per-sample shadow of the
production modulator, bit-exact with it until the first overload) against the overload bound 50. "Level":
the remodulated 1 kHz tone (Nuttall, coherent; dBFS re PCM full scale, i.e. minus `L - M`) re the requested source
level, and re the same sine as PCM through the PCM chain (signal.md's `chain` mode, same order, rate, `M`, dither).

Gates: no overload at any realistic source (and none in the source modulator), and both level differences within
signal.md's tolerance (0.01 dB plus the tone-bin reading error; against the PCM chain the lower lobe SNR of the two
records). Worst level error: 0.0001 dB re requested, 0.0000 dB re PCM chain. The 100% sources are
reported, not gated.

### Order 5

| Rate | Family | Stimulus | M | Source | L (dBFS) | Overloads | Max state | Decimated peak (dBFS) | Mod. input peak (dBFS) | re L (dB) | Level re requested (dB) | Level re PCM chain (dB) |
|---|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
| DSD64 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -4.25) | -4.25 | 0 | 0.90 | -5.154 | -9.615 | -5.365 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 7th `comfortable` (L -3.00) | -4.25 | 0 | 0.95 | -1.818 | -6.318 | -2.068 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | 1 kHz sine at highest shipped L (-3.00 dBFS) | 0.25 | 7th `comfortable` (L -3.00) | -4.25 | 0 | 0.95 | -1.818 | -6.318 | -2.068 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | 1 kHz sine at highest shipped L (-3.00 dBFS) | 0 | 7th `comfortable` (L -3.00) | -4.25 | 0 | 0.97 | -1.818 | -6.068 | -1.818 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -4.25 | 0 | 1.02 | +0.581 | -3.790 | +0.460 | — | — |
| DSD64 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -4.25 | **1** | 47.31 | +1.126 | -3.010 | +1.240 | — | — |
| DSD128 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -3.50) | -3.50 | 0 | 0.81 | -4.978 | -8.605 | -5.105 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 7th `comfortable` (L -2.00) | -3.50 | 0 | 0.87 | -2.477 | -6.168 | -2.668 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | 1 kHz sine at highest shipped L (-2.00 dBFS) | 0.25 | 7th `comfortable` (L -2.00) | -3.50 | 0 | 0.89 | -1.470 | -5.213 | -1.713 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | 1 kHz sine at highest shipped L (-2.00 dBFS) | 0 | 7th `comfortable` (L -2.00) | -3.50 | 0 | 0.89 | -1.470 | -4.963 | -1.463 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -3.50 | 0 | 0.92 | +0.581 | -3.040 | +0.460 | — | — |
| DSD128 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -3.50 | **17** | 49.95 | +1.126 | -2.240 | +1.260 | — | — |
| DSD256 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -2.00) | -2.00 | 0 | 0.52 | -5.777 | -8.021 | -6.021 | -0.0000 | +0.0000 |
| DSD256 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 5th `reference` (L -2.00) | -2.00 | 0 | 0.57 | -2.878 | -5.126 | -3.126 | -0.0000 | +0.0000 |
| DSD256 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.60 | -1.576 | -3.823 | -1.823 | -0.0000 | +0.0000 |
| DSD256 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.61 | -1.576 | -3.573 | -1.573 | -0.0000 | +0.0000 |
| DSD256 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -2.00 | 0 | 0.63 | +0.734 | -1.515 | +0.485 | — | — |
| DSD256 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.00 | **106** | 49.99 | +1.411 | -0.784 | +1.216 | — | — |
| DSD512 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.41 | -5.989 | -7.985 | -6.235 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.45 | -2.993 | -4.987 | -3.237 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.47 | -1.745 | -3.739 | -1.989 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.48 | -1.745 | -3.489 | -1.739 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -1.75 | 0 | 0.50 | +0.736 | -1.247 | +0.503 | — | — |
| DSD512 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -1.75 | 0 | 1.62 | +1.415 | -0.495 | +1.255 | — | — |
| DSD64_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -4.25) | -4.25 | 0 | 0.91 | -5.152 | -9.638 | -5.388 | +0.0000 | +0.0000 |
| DSD64_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 7th `comfortable` (L -2.75) | -4.25 | 0 | 0.96 | -1.898 | -6.366 | -2.116 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | 1 kHz sine at highest shipped L (-2.75 dBFS) | 0.25 | 7th `comfortable` (L -2.75) | -4.25 | 0 | 0.96 | -1.532 | -6.027 | -1.777 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | 1 kHz sine at highest shipped L (-2.75 dBFS) | 0 | 7th `comfortable` (L -2.75) | -4.25 | 0 | 0.97 | -1.532 | -5.777 | -1.527 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -4.25 | 0 | 1.02 | +0.581 | -3.790 | +0.460 | — | — |
| DSD64_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -4.25 | 0 | 1.78 | +1.126 | -3.010 | +1.240 | — | — |
| DSD128_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -3.25) | -3.25 | 0 | 0.77 | -4.956 | -8.397 | -5.147 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 5th `comfortable` (L -1.75) | -3.25 | 0 | 0.83 | -2.328 | -5.818 | -2.568 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `comfortable` (L -1.75) | -3.25 | 0 | 0.85 | -1.025 | -4.500 | -1.250 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `comfortable` (L -1.75) | -3.25 | 0 | 0.86 | -1.025 | -4.250 | -1.000 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -3.25 | 0 | 0.89 | +0.581 | -2.790 | +0.460 | — | — |
| DSD128_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -3.25 | **39** | 49.84 | +1.126 | -2.011 | +1.239 | — | — |
| DSD256_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -2.00) | -2.00 | 0 | 0.52 | -5.786 | -8.035 | -6.035 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 5th `reference` (L -2.00) | -2.00 | 0 | 0.57 | -2.859 | -5.102 | -3.102 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.60 | -1.576 | -3.813 | -1.813 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.60 | -1.576 | -3.563 | -1.563 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -2.00 | 0 | 0.63 | +0.734 | -1.515 | +0.485 | — | — |
| DSD256_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.00 | **93** | 49.99 | +1.411 | -0.801 | +1.199 | — | — |
| DSD512_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.46 | -5.994 | -7.989 | -6.239 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.50 | -2.995 | -4.989 | -3.239 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.53 | -1.746 | -3.739 | -1.989 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `reference` (L -1.75) | -1.75 | 0 | 0.53 | -1.746 | -3.489 | -1.739 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -1.75 | 0 | 0.56 | +0.736 | -1.247 | +0.503 | — | — |
| DSD512_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -1.75 | 0 | 1.55 | +1.415 | -0.531 | +1.219 | — | — |

### Order 7

| Rate | Family | Stimulus | M | Source | L (dBFS) | Overloads | Max state | Decimated peak (dBFS) | Mod. input peak (dBFS) | re L (dB) | Level re requested (dB) | Level re PCM chain (dB) |
|---|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
| DSD64 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -4.50) | -4.50 | 0 | 0.92 | -4.165 | -8.685 | -4.185 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 7th `comfortable` (L -3.00) | -4.50 | 0 | 0.97 | -1.818 | -6.568 | -2.068 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | 1 kHz sine at highest shipped L (-3.00 dBFS) | 0.25 | 7th `comfortable` (L -3.00) | -4.50 | 0 | 0.97 | -1.818 | -6.568 | -2.068 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | 1 kHz sine at highest shipped L (-3.00 dBFS) | 0 | 7th `comfortable` (L -3.00) | -4.50 | 0 | 0.97 | -1.818 | -6.318 | -1.818 | +0.0001 | +0.0000 |
| DSD64 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -4.50 | 0 | 1.05 | +0.581 | -4.040 | +0.460 | — | — |
| DSD64 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -4.50 | **30** | 49.71 | +1.126 | -3.260 | +1.240 | — | — |
| DSD128 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -2.50) | -2.50 | 0 | 0.62 | -4.427 | -7.175 | -4.675 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 7th `reference` (L -2.50) | -2.50 | 0 | 0.67 | -1.902 | -4.642 | -2.142 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | 1 kHz sine at highest shipped L (-2.00 dBFS) | 0.25 | 7th `comfortable` (L -2.00) | -2.50 | 0 | 0.68 | -1.470 | -4.213 | -1.713 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | 1 kHz sine at highest shipped L (-2.00 dBFS) | 0 | 7th `comfortable` (L -2.00) | -2.50 | 0 | 0.69 | -1.470 | -3.963 | -1.463 | +0.0000 | +0.0000 |
| DSD128 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -2.50 | 0 | 0.74 | +0.581 | -2.040 | +0.460 | — | — |
| DSD128 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.50 | **310** | 49.99 | +1.126 | -1.240 | +1.260 | — | — |
| DSD256 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.36 | -5.465 | -7.703 | -5.703 | +0.0000 | +0.0000 |
| DSD256 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.40 | -2.687 | -4.856 | -2.856 | +0.0000 | +0.0000 |
| DSD256 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.42 | -1.576 | -3.823 | -1.823 | +0.0000 | +0.0000 |
| DSD256 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.42 | -1.576 | -3.573 | -1.573 | +0.0000 | +0.0000 |
| DSD256 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -2.00 | 0 | 0.44 | +0.734 | -1.515 | +0.485 | — | — |
| DSD256 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.00 | **174** | 50.00 | +1.411 | -0.784 | +1.216 | — | — |
| DSD512 | 44.1k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.29 | -5.687 | -7.919 | -5.919 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | 1 kHz sine -3 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.32 | -2.859 | -5.107 | -3.107 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `reference` (L -1.75) | -2.00 | 0 | 0.33 | -1.745 | -3.989 | -1.989 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `reference` (L -1.75) | -2.00 | 0 | 0.34 | -1.745 | -3.739 | -1.739 | -0.0000 | +0.0000 |
| DSD512 | 44.1k | all ones (100%, DC) | 0.25 | bit pattern | -2.00 | 0 | 0.36 | +0.736 | -1.497 | +0.503 | — | — |
| DSD512 | 44.1k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.00 | **77** | 49.99 | +1.415 | -0.745 | +1.255 | — | — |
| DSD64_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -5.00) | -5.00 | 0 | 0.91 | -3.993 | -9.205 | -4.205 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 7th `comfortable` (L -2.75) | -5.00 | 0 | 0.96 | -1.898 | -7.116 | -2.116 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | 1 kHz sine at highest shipped L (-2.75 dBFS) | 0.25 | 7th `comfortable` (L -2.75) | -5.00 | 0 | 0.98 | -1.532 | -6.777 | -1.777 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | 1 kHz sine at highest shipped L (-2.75 dBFS) | 0 | 7th `comfortable` (L -2.75) | -5.00 | 0 | 0.96 | -1.532 | -6.527 | -1.527 | +0.0001 | +0.0000 |
| DSD64_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -5.00 | 0 | 1.00 | +0.581 | -4.540 | +0.460 | — | — |
| DSD64_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -5.00 | 0 | 2.23 | +1.126 | -3.760 | +1.240 | — | — |
| DSD128_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -2.25) | -2.25 | 0 | 0.48 | -4.922 | -7.404 | -5.154 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 7th `reference` (L -2.25) | -2.25 | 0 | 0.52 | -2.180 | -4.680 | -2.430 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `comfortable` (L -1.75) | -2.25 | 0 | 0.54 | -1.025 | -3.500 | -1.250 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `comfortable` (L -1.75) | -2.25 | 0 | 0.55 | -1.025 | -3.250 | -1.000 | +0.0000 | +0.0000 |
| DSD128_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -2.25 | 0 | 0.57 | +0.581 | -1.790 | +0.460 | — | — |
| DSD128_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.25 | **306** | 49.99 | +1.126 | -1.011 | +1.239 | — | — |
| DSD256_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.29 | -5.577 | -7.812 | -5.812 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.32 | -2.762 | -5.009 | -3.009 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.33 | -1.576 | -3.813 | -1.813 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `comfortable` (L -1.75) | -2.00 | 0 | 0.34 | -1.576 | -3.563 | -1.563 | -0.0000 | +0.0000 |
| DSD256_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -2.00 | 0 | 0.37 | +0.734 | -1.515 | +0.485 | — | — |
| DSD256_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.00 | **149** | 49.99 | +1.411 | -0.801 | +1.199 | — | — |
| DSD512_48 | 48k | 1 kHz sine -6 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.34 | -5.824 | -8.072 | -6.072 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | 1 kHz sine -3 dBFS | 0.25 | 7th `reference` (L -2.00) | -2.00 | 0 | 0.37 | -2.931 | -5.181 | -3.181 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0.25 | 5th `reference` (L -1.75) | -2.00 | 0 | 0.39 | -1.746 | -3.989 | -1.989 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | 1 kHz sine at highest shipped L (-1.75 dBFS) | 0 | 5th `reference` (L -1.75) | -2.00 | 0 | 0.39 | -1.746 | -3.739 | -1.739 | -0.0000 | +0.0000 |
| DSD512_48 | 48k | all ones (100%, DC) | 0.25 | bit pattern | -2.00 | 0 | 0.43 | +0.736 | -1.497 | +0.503 | — | — |
| DSD512_48 | 48k | square 100% (~1 kHz) | 0.25 | bit pattern | -2.00 | **9** | 49.93 | +1.415 | -0.781 | +1.219 | — | — |

### Source noise at the intermediate rate

A DSD source carries its own noise-shaped quantization noise. Above 20 kHz it is large, and the part below the
intermediate rate's Nyquist frequency survives decimation, passes the gain and cascade, and adds to the modulator input
peak. Per sine record (M = 0.25; the M = 0 record uses the same source stream), from the decimated PCM before the profile
gain: the fitted 1 kHz tone, the peak of the record over the tone amplitude, and the residual (record minus tone): its
peak, total RMS and the in-band (20 Hz-20 kHz) and ultrasonic (above 20 kHz) RMS (Nuttall-windowed band split).

| Order | Rate | Intermediate rate (kHz) | Stimulus | Source | Tone (dBFS) | Peak over tone (dB) | Residual peak (dBFS) | Residual RMS (dBFS) | In-band RMS (dBFS) | Ultrasonic RMS (dBFS) |
|---:|---|---:|---|---|---:|---:|---:|---:|---:|---:|
| 5 | DSD64 | 176.4 | 1 kHz sine -6 dBFS | 5th `reference` (L -4.25) | -6.000 | +0.844 | -24.9 | -37.6 | -123.6 | -37.6 |
| 5 | DSD64 | 176.4 | 1 kHz sine -3 dBFS | 7th `comfortable` (L -3.00) | -3.000 | +1.081 | -19.3 | -32.6 | -123.8 | -32.5 |
| 5 | DSD64 | 176.4 | 1 kHz sine -3.00 dBFS (max) | 7th `comfortable` (L -3.00) | -3.000 | +1.081 | -19.3 | -32.6 | -123.8 | -32.5 |
| 5 | DSD128 | 352.8 | 1 kHz sine -6 dBFS | 5th `reference` (L -3.50) | -6.000 | +1.022 | -22.7 | -36.1 | -134.6 | -36.2 |
| 5 | DSD128 | 352.8 | 1 kHz sine -3 dBFS | 7th `comfortable` (L -2.00) | -3.000 | +0.449 | -23.7 | -37.7 | -131.5 | -37.8 |
| 5 | DSD128 | 352.8 | 1 kHz sine -2.00 dBFS (max) | 7th `comfortable` (L -2.00) | -2.000 | +0.407 | -24.5 | -37.8 | -131.4 | -37.8 |
| 5 | DSD256 | 352.8 | 1 kHz sine -6 dBFS | 5th `reference` (L -2.00) | -6.000 | +0.147 | -37.3 | -50.6 | -140.8 | -50.6 |
| 5 | DSD256 | 352.8 | 1 kHz sine -3 dBFS | 5th `reference` (L -2.00) | -3.000 | +0.098 | -36.7 | -50.9 | -139.8 | -50.9 |
| 5 | DSD256 | 352.8 | 1 kHz sine -1.75 dBFS (max) | 5th `comfortable` (L -1.75) | -1.750 | +0.128 | -34.5 | -47.2 | -141.3 | -47.2 |
| 5 | DSD512 | 352.8 | 1 kHz sine -6 dBFS | 5th `reference` (L -1.75) | -6.000 | +0.005 | -59.9 | -74.9 | -169.5 | -74.9 |
| 5 | DSD512 | 352.8 | 1 kHz sine -3 dBFS | 5th `reference` (L -1.75) | -3.000 | +0.006 | -61.9 | -75.5 | -169.9 | -75.4 |
| 5 | DSD512 | 352.8 | 1 kHz sine -1.75 dBFS (max) | 5th `reference` (L -1.75) | -1.750 | +0.003 | -62.0 | -75.8 | -162.3 | -76.0 |
| 5 | DSD64_48 | 192 | 1 kHz sine -6 dBFS | 5th `reference` (L -4.25) | -6.000 | +0.662 | -25.3 | -37.5 | -127.0 | -37.5 |
| 5 | DSD64_48 | 192 | 1 kHz sine -3 dBFS | 7th `comfortable` (L -2.75) | -3.000 | +0.915 | -19.8 | -33.1 | -130.6 | -33.0 |
| 5 | DSD64_48 | 192 | 1 kHz sine -2.75 dBFS (max) | 7th `comfortable` (L -2.75) | -2.750 | +0.912 | -19.1 | -32.9 | -128.1 | -32.8 |
| 5 | DSD128_48 | 384 | 1 kHz sine -6 dBFS | 5th `reference` (L -3.25) | -6.000 | +0.829 | -23.3 | -35.8 | -144.1 | -35.7 |
| 5 | DSD128_48 | 384 | 1 kHz sine -3 dBFS | 5th `comfortable` (L -1.75) | -3.000 | +0.534 | -23.9 | -37.0 | -134.8 | -37.0 |
| 5 | DSD128_48 | 384 | 1 kHz sine -1.75 dBFS (max) | 5th `comfortable` (L -1.75) | -1.750 | +0.600 | -23.9 | -36.6 | -134.4 | -36.6 |
| 5 | DSD256_48 | 384 | 1 kHz sine -6 dBFS | 5th `reference` (L -2.00) | -6.000 | +0.127 | -37.4 | -50.6 | -163.7 | -50.6 |
| 5 | DSD256_48 | 384 | 1 kHz sine -3 dBFS | 5th `reference` (L -2.00) | -3.000 | +0.098 | -38.6 | -50.8 | -148.8 | -51.0 |
| 5 | DSD256_48 | 384 | 1 kHz sine -1.75 dBFS (max) | 5th `comfortable` (L -1.75) | -1.750 | +0.132 | -34.3 | -47.3 | -134.1 | -47.3 |
| 5 | DSD512_48 | 384 | 1 kHz sine -6 dBFS | 5th `reference` (L -1.75) | -6.000 | +0.004 | -67.0 | -79.0 | -159.9 | -79.1 |
| 5 | DSD512_48 | 384 | 1 kHz sine -3 dBFS | 5th `reference` (L -1.75) | -3.000 | +0.003 | -66.8 | -79.3 | -160.3 | -79.2 |
| 5 | DSD512_48 | 384 | 1 kHz sine -1.75 dBFS (max) | 5th `reference` (L -1.75) | -1.750 | +0.003 | -65.1 | -79.2 | -162.4 | -79.4 |
| 7 | DSD64 | 176.4 | 1 kHz sine -6 dBFS | 7th `reference` (L -4.50) | -6.000 | +1.681 | -18.6 | -30.4 | -131.0 | -30.4 |
| 7 | DSD64 | 176.4 | 1 kHz sine -3 dBFS | 7th `comfortable` (L -3.00) | -3.000 | +1.081 | -19.3 | -32.6 | -123.8 | -32.5 |
| 7 | DSD64 | 176.4 | 1 kHz sine -3.00 dBFS (max) | 7th `comfortable` (L -3.00) | -3.000 | +1.081 | -19.3 | -32.6 | -123.8 | -32.5 |
| 7 | DSD128 | 352.8 | 1 kHz sine -6 dBFS | 7th `reference` (L -2.50) | -6.000 | +1.248 | -19.8 | -33.2 | -125.1 | -33.2 |
| 7 | DSD128 | 352.8 | 1 kHz sine -3 dBFS | 7th `reference` (L -2.50) | -3.000 | +0.946 | -21.0 | -33.2 | -130.2 | -33.3 |
| 7 | DSD128 | 352.8 | 1 kHz sine -2.00 dBFS (max) | 7th `comfortable` (L -2.00) | -2.000 | +0.407 | -24.5 | -37.8 | -131.4 | -37.8 |
| 7 | DSD256 | 352.8 | 1 kHz sine -6 dBFS | 7th `reference` (L -2.00) | -6.000 | +0.381 | -27.1 | -42.5 | -140.7 | -42.6 |
| 7 | DSD256 | 352.8 | 1 kHz sine -3 dBFS | 7th `reference` (L -2.00) | -3.000 | +0.263 | -28.8 | -42.8 | -137.9 | -42.8 |
| 7 | DSD256 | 352.8 | 1 kHz sine -1.75 dBFS (max) | 5th `comfortable` (L -1.75) | -1.750 | +0.128 | -34.5 | -47.2 | -141.3 | -47.2 |
| 7 | DSD512 | 352.8 | 1 kHz sine -6 dBFS | 7th `reference` (L -2.00) | -6.000 | +0.232 | -32.1 | -49.0 | -151.7 | -49.0 |
| 7 | DSD512 | 352.8 | 1 kHz sine -3 dBFS | 7th `reference` (L -2.00) | -3.000 | +0.079 | -36.2 | -50.6 | -150.7 | -50.7 |
| 7 | DSD512 | 352.8 | 1 kHz sine -1.75 dBFS (max) | 5th `reference` (L -1.75) | -1.750 | +0.003 | -62.0 | -75.8 | -162.3 | -76.0 |
| 7 | DSD64_48 | 192 | 1 kHz sine -6 dBFS | 7th `reference` (L -5.00) | -6.000 | +1.991 | -16.6 | -30.1 | -140.4 | -30.1 |
| 7 | DSD64_48 | 192 | 1 kHz sine -3 dBFS | 7th `comfortable` (L -2.75) | -3.000 | +0.915 | -19.8 | -33.1 | -130.6 | -33.0 |
| 7 | DSD64_48 | 192 | 1 kHz sine -2.75 dBFS (max) | 7th `comfortable` (L -2.75) | -2.750 | +0.912 | -19.1 | -32.9 | -128.1 | -32.8 |
| 7 | DSD128_48 | 384 | 1 kHz sine -6 dBFS | 7th `reference` (L -2.25) | -6.000 | +0.811 | -22.6 | -35.5 | -122.3 | -35.5 |
| 7 | DSD128_48 | 384 | 1 kHz sine -3 dBFS | 7th `reference` (L -2.25) | -3.000 | +0.602 | -21.7 | -35.5 | -123.8 | -35.5 |
| 7 | DSD128_48 | 384 | 1 kHz sine -1.75 dBFS (max) | 5th `comfortable` (L -1.75) | -1.750 | +0.600 | -23.9 | -36.6 | -134.4 | -36.6 |
| 7 | DSD256_48 | 384 | 1 kHz sine -6 dBFS | 7th `reference` (L -2.00) | -6.000 | +0.287 | -30.2 | -44.6 | -141.8 | -44.6 |
| 7 | DSD256_48 | 384 | 1 kHz sine -3 dBFS | 7th `reference` (L -2.00) | -3.000 | +0.184 | -30.6 | -44.7 | -130.2 | -44.7 |
| 7 | DSD256_48 | 384 | 1 kHz sine -1.75 dBFS (max) | 5th `comfortable` (L -1.75) | -1.750 | +0.132 | -34.3 | -47.3 | -134.1 | -47.3 |
| 7 | DSD512_48 | 384 | 1 kHz sine -6 dBFS | 7th `reference` (L -2.00) | -6.000 | +0.154 | -40.4 | -54.7 | -167.5 | -54.4 |
| 7 | DSD512_48 | 384 | 1 kHz sine -3 dBFS | 7th `reference` (L -2.00) | -3.000 | +0.047 | -43.7 | -56.7 | -145.1 | -56.8 |
| 7 | DSD512_48 | 384 | 1 kHz sine -1.75 dBFS (max) | 5th `reference` (L -1.75) | -1.750 | +0.003 | -65.1 | -79.2 | -162.4 | -79.4 |

### Conclusion

No realistic DSD source overloads the modulator at `L - M` (every rate, both orders, sines up to the hottest shipped `L` at that rate, also at `M = 0`; worst
modulator input peak -1.00 dB re `L`). The 100% sources: after decimation the square wave overshoots 0 dBFS
by 1.13-1.42 dB and reaches the modulator at up to +1.26 dB re `L` (DSD128, 7th), the
all-ones onset 0.58-0.74 dB over 0 dBFS and up to +0.50 dB re `L`. The
**square wave overloads in 12 of 16 records** (overload events: 5th DSD64 (1), 5th DSD128 (17), 5th DSD256 (106), 5th DSD128_48 (39), 5th DSD256_48 (93), 7th DSD64 (30), 7th DSD128 (310), 7th DSD256 (174), 7th DSD512 (77), 7th DSD128_48 (306), 7th DSD256_48 (149), 7th DSD512_48 (9)); the all-ones stream overloads in none of its 16 records.
