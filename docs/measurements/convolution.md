# audigma — Convolution Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Per-channel FIR convolution (`audigma_dsp::convolution`): Convolver output against the delayed taps, IR resampling (magnitude, group delay, DC gain) against the source IR, auto-preamp on a dense grid.

---

## Per-channel FIR convolution

Measured through the production path (harness mode `convolution-impulse`): a test IR built deterministically at the source
rate, `resample_ir` to the running rate, `CompiledConvolution::compile` (`Auto`, and `Fixed(0 dB)` for the exactness
check), and a unit impulse through `Convolver::process` in alternating 37- and 256-sample calls until the
IR has rung out. 15 cases: every test IR at every rate pair.

Test IRs (all 0.25 s at the source rate, except the linear-phase one):

- `minimum`: minimum-phase-like: damped resonances and a tap-0 impulse, energy at tap 0, cut-only.
- `linear`: linear-phase-like: symmetric about 20 ms (delayed peak), 16 kHz low-pass plus a 1 kHz bump, cut-only.
- `boost`: boosting: impulse plus resonances, peak about +5.5 dB.

Rate pairs (source -> running): 44.1k -> 44.1k, 44.1k -> 384k, 48k -> 44.1k, 96k -> 352.8k, 48k -> 192k.

### Latency

`latency_samples()` = block size B (a function of the running rate) + lead of the resampled IR (0 for equal rates).

| Pair | B (samples) | Lead (samples) | Latency (samples) | Latency (ms) | Taps source -> running |
|---|---:|---:|---:|---:|---|
| 44.1k -> 44.1k | 512 | 0 | 512 | 11.61 | 11025 -> 11025 |
| 44.1k -> 384k | 4096 | 479 | 4575 | 11.91 | 11025 -> 96950 |
| 48k -> 44.1k | 512 | 56 | 568 | 12.88 | 12000 -> 11136 |
| 96k -> 352.8k | 4096 | 203 | 4299 | 12.19 | 24000 -> 88602 |
| 48k -> 192k | 2048 | 220 | 2268 | 11.81 | 12000 -> 48437 |

### Convolver exactness

The impulse response out of the convolver against the compiled taps (the resampled IR times the preamp) delayed by exactly
B, over the whole record (zero before B and after the last tap): largest absolute difference, tolerance 1e-12. `Auto`
applies the compiled preamp, `Fixed(0 dB)` is the bare taps.

| IR | Pair | `Auto` | `Fixed(0 dB)` | Pass |
|---|---|---:|---:|:---:|
| minimum | 44.1k -> 44.1k | 2.5e-17 | 2.5e-17 | yes |
| linear | 44.1k -> 44.1k | 3.8e-17 | 3.8e-17 | yes |
| boost | 44.1k -> 44.1k | 4.6e-17 | 7.6e-17 | yes |
| minimum | 44.1k -> 384k | 6.9e-18 | 6.9e-18 | yes |
| linear | 44.1k -> 384k | 2.1e-17 | 2.1e-17 | yes |
| boost | 44.1k -> 384k | 1.0e-17 | 2.8e-17 | yes |
| minimum | 48k -> 44.1k | 3.4e-17 | 3.4e-17 | yes |
| linear | 48k -> 44.1k | 5.6e-17 | 5.6e-17 | yes |
| boost | 48k -> 44.1k | 5.2e-17 | 2.2e-16 | yes |
| minimum | 96k -> 352.8k | 1.4e-17 | 1.4e-17 | yes |
| linear | 96k -> 352.8k | 1.4e-17 | 1.4e-17 | yes |
| boost | 96k -> 352.8k | 2.8e-17 | 5.6e-17 | yes |
| minimum | 48k -> 192k | 1.4e-17 | 1.4e-17 | yes |
| linear | 48k -> 192k | 2.1e-17 | 2.1e-17 | yes |
| boost | 48k -> 192k | 2.8e-17 | 5.6e-17 | yes |

### Resampling fidelity

The resampled IR (lead removed: multiplied by `exp(+j w lead)`) against the source IR, both evaluated by a chirp-z DTFT at the
same frequencies, 5 Hz apart from 20 Hz to the band edge (20 kHz; 0.4535 of the lower rate where that is
lower: 19999 Hz at 44.1 kHz). Points where the source response is below -60 dB are not compared.
Magnitude error = |20 log10 |H_resampled / H_source||, tolerance 0.01 dB. Group delay error = |-d arg(H_resampled / H_source) / d w|
in samples of the running rate, tolerance 0.01; a timing error of the resampler would show as a constant offset,
the lead as removed here.

| IR | Pair | Band edge (Hz) | Points | Worst magnitude error (dB) at | Worst group delay error (samples) at | Pass |
|---|---|---:|---:|---|---|:---:|
| minimum | 44.1k -> 44.1k | 19999 | 3996 | 9.64e-16 at 105 Hz | 1.50e-13 at 1795 Hz | yes |
| linear | 44.1k -> 44.1k | 19999 | 3209 | 9.64e-16 at 55 Hz | 7.87e-14 at 16000 Hz | yes |
| boost | 44.1k -> 44.1k | 19999 | 3996 | 9.64e-16 at 80 Hz | 1.08e-13 at 13975 Hz | yes |
| minimum | 44.1k -> 384k | 19999 | 3996 | 8.69e-07 at 19605 Hz | 6.07e-07 at 450 Hz | yes |
| linear | 44.1k -> 384k | 19999 | 3209 | 6.40e-07 at 16060 Hz | 1.03e-04 at 16040 Hz | yes |
| boost | 44.1k -> 384k | 19999 | 3996 | 8.69e-07 at 19605 Hz | 6.05e-07 at 450 Hz | yes |
| minimum | 48k -> 44.1k | 19999 | 3996 | 1.90e-07 at 450 Hz | 4.71e-06 at 450 Hz | yes |
| linear | 48k -> 44.1k | 19999 | 3209 | 2.81e-06 at 16060 Hz | 4.67e-06 at 16040 Hz | yes |
| boost | 48k -> 44.1k | 19999 | 3996 | 1.89e-07 at 450 Hz | 4.70e-06 at 450 Hz | yes |
| minimum | 96k -> 352.8k | 20000 | 3996 | 2.64e-07 at 19880 Hz | 1.69e-06 at 450 Hz | yes |
| linear | 96k -> 352.8k | 20000 | 3209 | 1.79e-06 at 16060 Hz | 5.58e-05 at 16040 Hz | yes |
| boost | 96k -> 352.8k | 20000 | 3996 | 2.64e-07 at 19880 Hz | 1.68e-06 at 450 Hz | yes |
| minimum | 48k -> 192k | 20000 | 3996 | 5.75e-07 at 19965 Hz | 1.99e-09 at 18515 Hz | yes |
| linear | 48k -> 192k | 20000 | 3209 | 3.30e-07 at 15910 Hz | 6.46e-07 at 16040 Hz | yes |
| boost | 48k -> 192k | 20000 | 3996 | 5.75e-07 at 19965 Hz | 1.99e-09 at 18515 Hz | yes |

### DC gain

`sum(resampled) / sum(source)` in dB (the resampler scales by `in / out` so that the DC gain of a filter, `sum(h)`, is
preserved), tolerance 0.001 dB.

| IR | Pair | Source DC gain (dB) | Ratio (dB) | Pass |
|---|---|---:|---:|:---:|
| minimum | 44.1k -> 44.1k | -10.365 | +0.00e+00 | yes |
| linear | 44.1k -> 44.1k | -6.021 | +0.00e+00 | yes |
| boost | 44.1k -> 44.1k | +0.092 | +0.00e+00 | yes |
| minimum | 44.1k -> 384k | -10.365 | +8.40e-10 | yes |
| linear | 44.1k -> 384k | -6.021 | +5.44e-10 | yes |
| boost | 44.1k -> 384k | +0.092 | +8.40e-10 | yes |
| minimum | 48k -> 44.1k | -10.371 | -9.19e-08 | yes |
| linear | 48k -> 44.1k | -6.021 | -1.17e-07 | yes |
| boost | 48k -> 44.1k | +0.086 | -9.19e-08 | yes |
| minimum | 96k -> 352.8k | -10.420 | +4.73e-09 | yes |
| linear | 96k -> 352.8k | -6.021 | +1.47e-09 | yes |
| boost | 96k -> 352.8k | +0.037 | +4.73e-09 | yes |
| minimum | 48k -> 192k | -10.371 | -4.82e-15 | yes |
| linear | 48k -> 192k | -6.021 | +1.93e-15 | yes |
| boost | 48k -> 192k | +0.086 | -1.93e-15 | yes |

### Auto preamp

Peak of the convolver's own `Auto` output on an independent grid: the FFT zero padded to at least 64x the record length
(the library searches 8x and adds a proven guard of at most 0.169 dB). Must be at most 0 dB for every IR; a boosting IR must land
within 0.2 dB of 0; an IR whose peak gain is at most -0.2 dB (below the guard) gets a preamp of exactly 0.
"Dense pre-preamp" is the same grid on the bare taps, against the library's 8x estimate `Peak gain`.

| IR | Pair | Peak gain (dB) | Dense pre-preamp (dB) | Preamp (dB) | Post-preamp peak (dB) | Pass |
|---|---|---:|---:|---:|---:|:---:|
| minimum | 44.1k -> 44.1k | -4.8615 | -4.8615 | +0.0000 | -4.861484 | yes |
| linear | 44.1k -> 44.1k | -3.7420 | -3.7417 | +0.0000 | -3.741733 | yes |
| boost | 44.1k -> 44.1k | +5.5530 | +5.5531 | -5.6291 | -0.075996 | yes |
| minimum | 44.1k -> 384k | -4.8615 | -4.8615 | +0.0000 | -4.861481 | yes |
| linear | 44.1k -> 384k | -3.7419 | -3.7417 | +0.0000 | -3.741734 | yes |
| boost | 44.1k -> 384k | +5.5531 | +5.5531 | -5.6450 | -0.091918 | yes |
| minimum | 48k -> 44.1k | -4.8648 | -4.8648 | +0.0000 | -4.864832 | yes |
| linear | 48k -> 44.1k | -3.7420 | -3.7417 | +0.0000 | -3.741733 | yes |
| boost | 48k -> 44.1k | +5.5497 | +5.5497 | -5.6273 | -0.077542 | yes |
| minimum | 96k -> 352.8k | -4.8895 | -4.8895 | +0.0000 | -4.889493 | yes |
| linear | 96k -> 352.8k | -3.7420 | -3.7417 | +0.0000 | -3.741734 | yes |
| boost | 96k -> 352.8k | +5.5252 | +5.5252 | -5.6019 | -0.076722 | yes |
| minimum | 48k -> 192k | -4.8648 | -4.8648 | +0.0000 | -4.864828 | yes |
| linear | 48k -> 192k | -3.7419 | -3.7417 | +0.0000 | -3.741734 | yes |
| boost | 48k -> 192k | +5.5497 | +5.5497 | -5.6415 | -0.091774 | yes |
