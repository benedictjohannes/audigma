# audigma — DSP Quality Report

> **Authoritative specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`) analysed by `tools/measure/measure_spectral.py`.

This index lists the per-family reports and the invariant check. Filter and resampler quality figures are reported
**without pass/fail thresholds**; thresholds are derived from stated requirements in the DSP quality audit's threshold step.

## Reports

| Report | Contents | Headline |
|---|---|---|
| [Modulator](modulator.md) | CRFB modulators: direct-sine verification against the synthesis oracle, stability envelope. | Stable in all stress cases; DSD64 in-band SNR 115 dB (5th) / 134 dB (7th); 0 failing check(s) |
| [Cascade](cascade.md) | Half-band interpolation cascade as implemented (impulse response, tones) and cascade + modulator end to end. | Worst image rejection 145.8 dB over 84 filter/stage combinations; 0 failing check(s) |
| [Resampler](resampler.md) | Polyphase rational SRC (44.1k <-> 48k families) and ASRC (clock-drift tracking). | Worst spur on 1-18 kHz tones: 44.1k->48k -146 dBc, 48k->44.1k -157 dBc, ASRC at +50 ppm -146 dBc; worst in-band error -141.4 dB re input (requirement <= -141); 0 failing check(s) |
| [Signal](signal.md) | Production DSD chain (gain L - M, DC blocker, cascade, dithered modulator): quality tiers, level sweep, dither, DC, IMD, ultrasonic noise, rate families. | Production chain: DSD64 DR (A) >= 124 dB (5th) / 139 dB (7th); quality tiers (§8.6) met; 0 failing check(s) |
| [NTF presets](presets.md) | `[resampler] modulator_ntf` presets: per preset, order and rate, bit-exact against the pinned design, stability at L, quality against the preset's target. | 64 preset cells: bit-exact against the pinned designs, stable at L; 4 documented target shortfall(s) (Design.md §8.6); 0 failing check(s) |
| [Remodulation](remodulation.md) | Same-rate DSD -> DSD through the production chain (DSD decode, gain L - M, DC blocker, cascade, modulator): DSD sources from 50% to 100% modulation, overloads, modulator input peak re L, tone level against PCM. | Same-rate DSD at L - M: 0 realistic source record(s) overload (worst modulator input -1.17 dB re L); 100% sources overload in 10 of 32 records; 0 failing check(s) |
| [Parametric EQ](equalizer.md) | Parametric EQ sections as realised (`CompiledEq`, impulse through the processing path) against the analog prototype at the six cascade input rates; method check; auto-preamp; the production DSD chain's quality anchors with a boosting preset. | DSD anchors with a +6 dB boosting preset at its auto-preamp met (DSD64-DSD256); Worst 20 Hz-20 kHz error vs the analog prototype: 0.06 dB at >= 176.4 kHz, 9.25 dB at 44.1 kHz; 0 escalation(s); 0 failing check(s) |
| [Linear-phase EQ](equalizer_linear.md) | Linear-phase EQ FIRs as rendered (`eq-impulse --eq-phase linear`, impulse through the engine's convolver state) against the analog prototype at 44.1 and 48 kHz, by bandwidth class; Type I symmetry; auto-preamp. | Worst 20 Hz-20 kHz error vs the analog prototype for fc/Q >= 40 Hz: 0.05 dB at 44.1 kHz, 0.06 dB at 48 kHz; 0 failing check(s) |
| [Convolution](convolution.md) | Per-channel FIR convolution (`audigma_dsp::convolution`): Convolver output against the delayed taps, IR resampling (magnitude, group delay, DC gain) against the source IR, auto-preamp on a dense grid. | 15 IR/rate cases: convolver output equals the delayed taps to 2e-16; resampled IR within 2.8e-06 dB and 1.0e-04 samples group delay of the source up to 20 kHz; DC gain within 1e-07 dB; 0 failing check(s) |

## Invariants & Compliance Audit

| Requirement / Invariant | Canonical Reference | Measured / Verified Value | Status |
|---|---|---|:---:|
| **Baseband OSR Calculation** | `Design.md §4.1` | 44.1k: 70.56, 141.12, 282.24, 564.48 | 48k: 76.80, 153.60, 307.20, 614.40 (f_bit / 40 kHz) | Compliant |
| **Cascade Image Rejection & Passband (implemented, all settings, all K)** | `Design.md §4.2`, `§8.6` | 145.8 dB worst over all phases, apodizations and K (requirement >= 120 dB, design goal >= 140 dB); passband deviation with `off` 2.0e-06 dB (requirement <= 0.01 dB) | Compliant |
| **Modulator Stability Envelope** | `Design.md §4.3` | Bounded states across silence, DC (+0.5), multitone, step overload recovery | Compliant |
| **DSD Silence Byte Invariant** | `Design.md §1.3` | 0x69 idle pattern confirmed (1,840 clamp bytes); 0 rail-lock bytes (0x00/0xFF) across 16,777,216 silence bits | Compliant |
| **Hardware FTZ/DAZ** | `Design.md §4.1` | Active (hardware-verified) | Compliant |

## Conclusion

5 of 5 invariants verified on the compiled code. Method checks (cascade reproduces the design response, tones agree with the impulse response, resampler tables equal the generator output) are part of the family reports and listed below if any failed.

Quality requirements (`Design.md` §8.6: audibility for DSD64, plus 24-bit transparency for DSD128 and above and for the resampler) are checked in [signal.md](signal.md), [resampler.md](resampler.md) and the cascade row above; a miss is listed as a non-compliant check.
