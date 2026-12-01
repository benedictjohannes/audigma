# audigma — Signal Measurements

> **Specification:** `Design.md §4` and `§8`.  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/measure/measure_spectral.py`.  
> **Index:** [README.md](README.md)

Production DSD chain (gain L - M, DC blocker, cascade, dithered modulator): quality tiers, level sweep, dither, DC, IMD, ultrasonic noise, rate families.

---

## Signal-dependent measurements

Production chain with the default settings, harness mode `chain`: baseband PCM stimulus -> profile gain `L - M`
(`M` = 0.25 dB, `[gain] dsd_safety_margin_db` default) -> `DcBlocker` (first-order high-pass, 1 Hz) -> `HalfBandCascade`
(linear phase, apodization `off`) -> `Modulator` (TPDF dither 0.005, seed 12345). Blocker, cascade and modulator start cold
together, as in production, and settle for 30 blocker time constants (at the baseband rate) before the record; a blocker
settled alone first would leave the modulator's integrators an offset (production's blocker onset transient cancels it).
Every record is checked bit for bit against the per-sample modulator path (`PeakTracker`).

**Levels.** dBFS is relative to the PCM input's full scale: a 0 dBFS PCM sine reaches the modulator at `L - M`
(-4.25 to -5.0 dB re the DSD bitstream's full scale; add the "Gain" column to convert). Noise is in-band (20 Hz-20 kHz),
excluding the tone, harmonic and intermodulation lobes. "DR (A)" follows AES17: full scale minus the A-weighted THD+N
of a -60 dBFS 1 kHz tone. Levels within 10 dB of the analysis floor (Session 1 method) print as upper bounds,
ratios against them as lower bounds.

**Spur prominence.** The 9-bin group (one tone lobe) of noise bins with the highest power over its local noise floor (running
median of 81 noise bins x 9). White Gaussian noise of the same length gives 8.3 dB (median of 8 seeds, max
9.1 dB), so values near that mean "no tone above the noise"; an idle tone or residual image stands out above it.

Records: N = 2^20 bits (2^20 x 2/4/8 at DSD128/256/512 for the two-tone tests, so the bin width stays ~2.7-2.9 Hz).
Invariant checks: no overload at any stimulus (including 0 dBFS at `M = 0`, i.e. a sine peak exactly at `L`), and every
measured tone level (tones up to 10 kHz) within 0.01 dB of the requested PCM level (plus the
reading error the tone bin allows: 3 sigma of the noise inside the tone lobe, and a coherent in-bin component up to
-141 dBFS, the transparency spur limit; both matter only at the lowest levels; worst error over the checked records:
0.0426 dB).
Tones above 10 kHz (CCIF 19/20 kHz) are held to the chain flatness requirement instead (§8.6).

### Quality requirements (`Design.md` §8.6)

Two anchors. **Audibility:** with 0 dBFS at ~120 dB SPL peak, noise and every discrete product stay below the threshold of
hearing: DR (A) >= 120 dB and every in-band spur <= -120 dBFS. **24-bit transparency:** the chain is not the
bottleneck for 24-bit sources (TPDF-dithered 24-bit noise is -141.5 dBFS): in-band noise, harmonic and IMD levels and every spur
<= -141 dBFS at every stimulus. Tier A (DSD64, both families) must meet audibility, tier B (DSD128 and above) both. Tones
above 10 kHz must be within 0.02 dB (A) / 0.01 dB (B) of the requested level. Spurs are gated in absolute
dBFS (a spur's audibility does not depend on the test tone, and silence and DC have no tone to refer to); THD and IMD are
ratios and stay in dBc in the tables below. Worst values are over every production record (dither on, DC blocker on: the
level sweep, silence, DC, SMPTE, CCIF); levels within 10 dB of the analysis floor count as that bound.

| Order | Rate | Tier | DR (A) (dB) | Worst spur (dBFS) | Max noise (dBFS) | Max harmonic / IMD level (dBFS) | Max level error > 10 kHz (dB) | Verdict |
|---:|---|:---:|---:|---:|---:|---:|---:|---|
| 5 | `DSD64` | A | >= 124 | -137.9 | -116.1 | -115.7 | 0.0110 | **PASS** |
| 5 | `DSD128` | B | 141.5 | -159.9 | -144.2 | -143.2 | 0.0027 | **PASS** |
| 5 | `DSD256` | B | 152.4 | -173.8 | -162.6 | -152.6 | 0.0007 | **PASS** |
| 5 | `DSD512` | B | 176.2 | -196.2 | -184.4 | -172.2 | 0.0002 | **PASS** |
| 5 | `DSD64_48` | A | 128.3 | -134.9 | -120.3 | -120.5 | 0.0092 | **PASS** |
| 5 | `DSD128_48` | B | 142.0 | -162.2 | -148.5 | -143.5 | 0.0023 | **PASS** |
| 5 | `DSD256_48` | B | 156.7 | -177.5 | -167.8 | -156.2 | 0.0006 | **PASS** |
| 5 | `DSD512_48` | B | 185.6 | -203.2 | -194.6 | -180.7 | 0.0001 | **PASS** |
| 7 | `DSD64` | A | 139.3 | -150.0 | -134.5 | -139.3 | 0.0150 | **PASS** |
| 7 | `DSD128` | B | 156.3 | -173.2 | -160.5 | -157.7 | 0.0038 | **PASS** |
| 7 | `DSD256` | B | 165.9 | -187.7 | -173.4 | -167.5 | 0.0009 | **PASS** |
| 7 | `DSD512` | B | 203.1 | -217.5 | -203.0 | -200.0 | 0.0002 | **PASS** |
| 7 | `DSD64_48` | A | 143.0 | -156.7 | -138.7 | -143.5 | 0.0127 | **PASS** |
| 7 | `DSD128_48` | B | 147.4 | -168.7 | -151.5 | -148.6 | 0.0032 | **PASS** |
| 7 | `DSD256_48` | B | 162.1 | -179.9 | -165.6 | -163.2 | 0.0008 | **PASS** |
| 7 | `DSD512_48` | B | 215.5 | -229.9 | -216.7 | -214.3 | 0.0002 | **PASS** |

### Summary per rate and order (dither on)

| Order | Rate | Family | L (dBFS) | Gain L - M (dB) | Noise, silence (dBFS) | Noise A-wtd, silence (dBFS) | SNR @ 0 dBFS (dB) | THD @ 0 dBFS (dBc) | THD @ 0 dBFS, M = 0 (dBc) | DR (A) (dB) | Ultrasonic 20-100 kHz, silence (dBFS) | Ultrasonic 20-100 kHz @ 0 dBFS (dBFS) |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 5 | `DSD64` | 44.1k | -4.25 | -4.50 | <= -124 | <= -124 | 116.8 | -123.4 | -123.1 | >= 124 | -45.8 | -26.4 |
| 5 | `DSD128` | 44.1k | -3.50 | -3.75 | -153.8 | -156.7 | 146.7 | -149.0 | -148.5 | 141.5 | -57.4 | -52.0 |
| 5 | `DSD256` | 44.1k | -2.00 | -2.25 | <= -169 | <= -169 | 167.8 | -161.4 | -160.7 | 152.4 | -75.1 | -72.2 |
| 5 | `DSD512` | 44.1k | -1.75 | -2.00 | <= -193 | <= -193 | >= 193 | -183.4 | -183.0 | 176.2 | -109.1 | -97.6 |
| 5 | `DSD64_48` | 48k | -4.25 | -4.50 | <= -145 | <= -145 | 120.5 | -127.0 | -126.4 | 128.3 | -41.5 | -28.3 |
| 5 | `DSD128_48` | 48k | -3.25 | -3.50 | <= -155 | <= -155 | 150.1 | -150.8 | -150.2 | 142.0 | -229.9 | -54.9 |
| 5 | `DSD256_48` | 48k | -2.00 | -2.25 | -175.5 | -177.0 | 171.2 | -165.3 | -164.5 | 156.7 | -79.9 | -76.3 |
| 5 | `DSD512_48` | 48k | -1.75 | -2.00 | -209.0 | <= -210 | 201.0 | -190.3 | -189.7 | 185.6 | -115.5 | -105.1 |
| 7 | `DSD64` | 44.1k | -4.50 | -4.75 | <= -141 | <= -141 | 135.4 | -141.3 | -141.5 | 139.3 | -34.8 | -21.0 |
| 7 | `DSD128` | 44.1k | -2.50 | -2.75 | <= -169 | <= -169 | 162.0 | -160.4 | -159.5 | 156.3 | -49.3 | -32.6 |
| 7 | `DSD256` | 44.1k | -2.00 | -2.25 | <= -178 | <= -178 | >= 178 | -176.1 | -175.6 | 165.9 | -60.5 | -46.6 |
| 7 | `DSD512` | 44.1k | -2.00 | -2.25 | <= -211 | <= -211 | >= 211 | -207.6 | -207.3 | 203.1 | -94.3 | -80.6 |
| 7 | `DSD64_48` | 48k | -5.00 | -5.25 | -148.2 | -151.1 | 140.6 | -146.5 | -146.9 | 143.0 | -35.3 | -21.4 |
| 7 | `DSD128_48` | 48k | -2.25 | -2.50 | <= -155 | <= -155 | >= 155 | -152.8 | -152.5 | 147.4 | -53.7 | -35.1 |
| 7 | `DSD256_48` | 48k | -2.00 | -2.25 | <= -175 | <= -175 | >= 175 | -170.7 | -170.1 | 162.1 | -64.1 | -44.3 |
| 7 | `DSD512_48` | 48k | -2.00 | -2.25 | <= -234 | <= -234 | 229.3 | -220.0 | -219.6 | 215.5 | -115.1 | -94.2 |

### Level sweep, 5th order (1 kHz, dither on)

SINAD (dB) per PCM level. The first row is 0 dBFS with `M = 0` (sine peak at `L`). Constant noise with falling level shows
up as SINAD falling 1:1; a level-dependent noise floor or distortion would bend it.

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 115.9 | 144.9 | 160.0 | 182.7 | 120.0 | 147.2 | 163.7 | 189.4 |
| 0 | 116.0 | 144.7 | 160.5 | 183.0 | 119.6 | 147.4 | 164.3 | 189.9 |
| -1 | 115.1 | 144.2 | 161.1 | 183.5 | 118.9 | 146.6 | 164.8 | 191.0 |
| -3 | 113.1 | 142.1 | 159.1 | 182.0 | 117.2 | 144.6 | 163.1 | 188.8 |
| -6 | 110.1 | 139.4 | 153.3 | 174.5 | 114.0 | 141.3 | 157.0 | 182.0 |
| -10 | 105.9 | 134.9 | 148.8 | 170.2 | 109.9 | 137.2 | 152.6 | 177.7 |
| -20 | 96.8 | 126.0 | 140.2 | 160.1 | 101.2 | 128.7 | 144.3 | 168.3 |
| -40 | 73.3 | 102.8 | 120.2 | 141.9 | 78.5 | 106.3 | 124.6 | 149.7 |
| -60 | 63.0 | 81.4 | 92.5 | 112.1 | 66.1 | 82.3 | 96.0 | 120.7 |
| -80 | 44.0 | 74.5 | >= 89 | >= 113 | 48.2 | >= 75 | 98.6 | 128.5 |
| -100 | 23.5 | 55.2 | >= 69 | >= 93 | 28.0 | >= 55 | 78.2 | 108.1 |
| -120 | 2.7 | 33.7 | 48.4 | >= 73 | 6.6 | >= 35 | 52.6 | 83.7 |

Worst spur per level (5th order, dither on): prominence above the local noise (dB) / absolute level (dBFS).

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 10.7 / -139.1 | 9.0 / -167.0 | 8.7 / -195.5 | 9.6 / -213.0 | 7.6 / -150.0 | 8.2 / -167.3 | 8.4 / -199.3 | 10.2 / -251.1 |
| 0 | 8.3 / -141.1 | 12.3 / -163.0 | 9.9 / -178.6 | 7.6 / -211.5 | 7.5 / -143.3 | 13.5 / -209.2 | 9.8 / -203.2 | 11.2 / -211.4 |
| -1 | 9.3 / -138.4 | 9.3 / -196.0 | 11.1 / -202.7 | 9.1 / -201.9 | 9.8 / -159.9 | 9.6 / -192.5 | 8.5 / -194.1 | 8.5 / -222.8 |
| -3 | 8.8 / -137.9 | 9.5 / -159.9 | 15.6 / -178.6 | 8.0 / -210.8 | 10.1 / -175.1 | 8.5 / -193.3 | 9.1 / -191.9 | 15.3 / -206.6 |
| -6 | 8.0 / -164.3 | 10.1 / -207.4 | 8.0 / -184.7 | 9.7 / -237.1 | 8.7 / -134.9 | 8.7 / -188.7 | 8.9 / -188.0 | 8.1 / -212.8 |
| -10 | 9.9 / -180.3 | 9.0 / -189.2 | 9.0 / -209.5 | 7.7 / -237.0 | 7.8 / -151.3 | 8.0 / -204.6 | 9.0 / -184.8 | 7.3 / -242.5 |
| -20 | 10.1 / -175.2 | 10.6 / -164.4 | 8.0 / -178.8 | 9.0 / -242.3 | 10.4 / -142.4 | 8.1 / -169.0 | 8.1 / -197.2 | 10.6 / -231.9 |
| -40 | 8.2 / -139.1 | 9.3 / -196.2 | 8.9 / -212.3 | 7.7 / -212.1 | 10.0 / -143.8 | 8.5 / -189.4 | 11.6 / -190.5 | 9.5 / -244.1 |
| -60 | 7.9 / -146.4 | 8.8 / -164.8 | 9.5 / -180.3 | 13.3 / -238.6 | 8.8 / -174.4 | 11.6 / -162.2 | 7.2 / -196.9 | 7.9 / -225.6 |
| -80 | 8.2 / -146.6 | 11.3 / -208.6 | 7.6 / -196.2 | 7.3 / -219.3 | 8.2 / -150.0 | 12.9 / -213.5 | 8.1 / -201.4 | 7.9 / -239.2 |
| -100 | 8.4 / -149.7 | 9.0 / -217.0 | 10.7 / -230.6 | 7.9 / -226.4 | 9.0 / -152.3 | 7.4 / -196.3 | 11.7 / -193.9 | 8.2 / -228.9 |
| -120 | 10.0 / -175.7 | 9.8 / -210.7 | 8.8 / -200.7 | 6.6 / -224.5 | 8.7 / -143.3 | 8.1 / -206.0 | 8.0 / -200.9 | 7.7 / -243.5 |
| silence | 2.4 / -325.3 | 11.0 / -212.7 | 8.7 / -191.9 | 8.2 / -233.2 | 1.6 / -324.8 | 1.3 / -327.8 | 7.2 / -200.5 | 11.0 / -252.4 |
| DC -40 | 0.2 / -317.3 | 8.6 / -164.6 | 8.3 / -195.8 | 7.8 / -226.9 | 8.8 / -162.5 | 9.2 / -201.2 | 8.2 / -233.3 | 7.6 / -242.7 |
| DC -80 | 8.5 / -146.3 | 9.5 / -167.8 | 12.8 / -186.8 | 6.6 / -223.1 | 9.1 / -167.9 | 7.7 / -192.7 | 8.4 / -217.4 | 8.3 / -225.4 |

### Level sweep, 7th order (1 kHz, dither on)

SINAD (dB) per PCM level. The first row is 0 dBFS with `M = 0` (sine peak at `L`). Constant noise with falling level shows
up as SINAD falling 1:1; a level-dependent noise floor or distortion would bend it.

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 134.3 | 157.8 | 174.8 | 206.7 | 139.6 | 150.9 | 169.0 | 219.1 |
| 0 | 134.4 | 158.1 | 175.0 | 207.1 | 139.6 | 151.1 | 169.6 | 219.5 |
| -1 | 133.5 | 158.1 | 175.1 | 207.1 | 138.8 | 151.0 | 169.0 | 219.7 |
| -3 | 131.6 | 156.9 | 170.6 | 202.1 | 136.8 | 148.4 | 164.1 | 214.7 |
| -6 | 128.6 | 152.5 | 165.6 | 196.0 | 133.8 | 143.2 | 158.7 | 209.4 |
| -10 | 124.4 | 147.0 | 161.9 | 192.6 | 129.2 | 138.8 | 155.7 | 206.1 |
| -20 | 115.5 | 138.5 | 150.2 | 179.8 | 120.2 | 129.4 | 142.8 | 194.0 |
| -40 | 94.5 | 118.8 | 132.6 | 160.9 | 99.7 | 107.2 | 122.6 | 176.4 |
| -60 | 78.0 | 96.1 | 106.5 | 141.0 | 82.1 | 87.3 | 101.4 | 153.4 |
| -80 | >= 61 | >= 89 | >= 98 | >= 131 | 67.3 | >= 75 | >= 95 | >= 154 |
| -100 | >= 41 | >= 69 | >= 78 | >= 111 | 48.0 | >= 55 | >= 75 | >= 134 |
| -120 | >= 21 | >= 49 | >= 58 | >= 91 | 28.9 | >= 35 | >= 55 | >= 114 |

Worst spur per level (7th order, dither on): prominence above the local noise (dB) / absolute level (dBFS).

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 10.4 / -151.4 | 9.4 / -177.9 | 12.3 / -198.5 | 6.3 / -233.0 | 8.6 / -202.1 | 7.9 / -182.0 | 10.0 / -197.5 | 7.6 / -243.6 |
| 0 | 8.1 / -178.0 | 11.7 / -220.3 | 7.7 / -198.3 | 8.8 / -236.4 | 8.3 / -180.1 | 9.2 / -195.3 | 11.1 / -222.3 | 6.8 / -261.4 |
| -1 | 8.1 / -162.9 | 8.5 / -206.1 | 7.9 / -232.2 | 7.9 / -239.9 | 8.1 / -171.5 | 8.9 / -201.0 | 8.0 / -192.8 | 10.2 / -267.6 |
| -3 | 9.3 / -185.2 | 8.1 / -213.6 | 13.5 / -192.9 | 10.4 / -231.2 | 8.5 / -182.0 | 8.7 / -196.5 | 9.0 / -222.5 | 9.9 / -238.1 |
| -6 | 9.7 / -150.0 | 8.3 / -197.0 | 9.7 / -201.5 | 13.4 / -225.4 | 10.5 / -156.7 | 8.1 / -191.4 | 9.0 / -196.3 | 9.0 / -267.7 |
| -10 | 11.1 / -192.0 | 11.5 / -216.4 | 11.1 / -195.3 | 11.4 / -224.3 | 8.6 / -184.8 | 9.7 / -169.3 | 6.7 / -207.6 | 8.6 / -246.8 |
| -20 | 9.8 / -150.7 | 12.0 / -217.4 | 10.6 / -189.4 | 9.0 / -221.5 | 9.3 / -161.2 | 7.4 / -178.0 | 7.1 / -203.5 | 12.0 / -236.4 |
| -40 | 9.0 / -158.5 | 8.3 / -178.2 | 8.0 / -203.8 | 9.4 / -238.1 | 8.1 / -163.9 | 8.2 / -197.6 | 8.1 / -191.2 | 8.5 / -236.0 |
| -60 | 10.6 / -154.8 | 7.7 / -180.1 | 7.9 / -202.6 | 8.1 / -217.5 | 9.4 / -189.8 | 7.7 / -201.2 | 8.1 / -179.9 | 8.0 / -229.9 |
| -80 | 7.5 / -188.1 | 7.9 / -214.0 | 7.6 / -228.0 | 6.2 / -240.8 | 8.5 / -189.0 | 7.4 / -193.2 | 6.7 / -207.9 | 11.6 / -281.7 |
| -100 | 8.6 / -170.8 | 8.3 / -199.8 | 8.1 / -214.5 | 7.6 / -246.7 | 10.7 / -208.3 | 9.2 / -190.5 | 8.5 / -213.2 | 6.3 / -258.0 |
| -120 | 7.8 / -174.1 | 10.1 / -229.2 | 8.9 / -206.1 | 7.1 / -241.9 | 8.4 / -197.0 | 8.8 / -181.4 | 9.4 / -218.8 | 8.7 / -257.0 |
| silence | 7.9 / -181.9 | 7.4 / -197.7 | 7.3 / -211.9 | 8.2 / -244.9 | 10.1 / -169.8 | 8.0 / -184.3 | 9.2 / -223.6 | 7.2 / -263.1 |
| DC -40 | 8.2 / -165.3 | 9.1 / -173.2 | 7.7 / -191.1 | 6.8 / -243.5 | 8.5 / -191.3 | 13.8 / -181.4 | 8.0 / -240.9 | 7.4 / -269.7 |
| DC -80 | 7.6 / -172.1 | 8.1 / -196.3 | 7.8 / -213.5 | 9.3 / -242.8 | 10.3 / -156.9 | 14.6 / -185.1 | 7.8 / -223.3 | 7.7 / -262.3 |

### Dither (TPDF 0.005) on vs off

Low-level stimuli with and without the production dither. "Noise delta" is the in-band noise with dither minus without at
-6 dBFS (the dither is added at the quantizer, so the loop shapes it like quantization noise). The spur columns give the
highest prominence over the stimuli -120/-100/-60 dBFS 1 kHz, silence and DC -40/-80 dBFS, with the stimulus and frequency.

| Order | Rate | Noise delta @ -6 dBFS (dB) | Worst spur, no dither | Worst spur, TPDF |
|---:|---|---:|---|---|
| 5 | `DSD64` | -0.07 | 9.6 dB (1 kHz -60, 15.18 kHz, -143.3 dBFS) | 10.0 dB (1 kHz -120, 0.10 kHz, -175.7 dBFS) |
| 5 | `DSD128` | -0.01 | 17.2 dB (silence, 2.75 kHz, -344.6 dBFS) | 11.0 dB (silence, 0.05 kHz, -212.7 dBFS) |
| 5 | `DSD256` | -1.04 | 8.7 dB (DC -80, 1.95 kHz, -201.8 dBFS) | 12.8 dB (DC -80, 19.92 kHz, -186.8 dBFS) |
| 5 | `DSD512` | +0.62 | 9.1 dB (1 kHz -60, 19.66 kHz, -202.6 dBFS) | 13.3 dB (1 kHz -60, 0.13 kHz, -238.6 dBFS) |
| 5 | `DSD64_48` | +0.46 | 18.3 dB (silence, 7.50 kHz, -343.3 dBFS) | 9.1 dB (DC -80, 18.01 kHz, -167.9 dBFS) |
| 5 | `DSD128_48` | -0.04 | 8.8 dB (1 kHz -100, 0.12 kHz, -207.6 dBFS) | 11.6 dB (1 kHz -60, 19.95 kHz, -162.2 dBFS) |
| 5 | `DSD256_48` | -0.20 | 9.0 dB (1 kHz -60, 19.77 kHz, -180.2 dBFS) | 11.7 dB (1 kHz -100, 19.83 kHz, -193.9 dBFS) |
| 5 | `DSD512_48` | +0.99 | 10.4 dB (1 kHz -60, 19.80 kHz, -212.4 dBFS) | 11.0 dB (silence, 0.14 kHz, -252.4 dBFS) |
| 7 | `DSD64` | +0.00 | 10.4 dB (1 kHz -120, 0.03 kHz, -206.0 dBFS) | 10.6 dB (1 kHz -60, 19.99 kHz, -154.8 dBFS) |
| 7 | `DSD128` | -0.13 | 11.3 dB (1 kHz -120, 19.92 kHz, -184.4 dBFS) | 10.1 dB (1 kHz -120, 0.06 kHz, -229.2 dBFS) |
| 7 | `DSD256` | at floor | 15.0 dB (DC -40, 19.92 kHz, -190.8 dBFS) | 8.9 dB (1 kHz -120, 17.81 kHz, -206.1 dBFS) |
| 7 | `DSD512` | at floor | 9.8 dB (1 kHz -60, 8.79 kHz, -227.3 dBFS) | 9.3 dB (DC -80, 18.09 kHz, -242.8 dBFS) |
| 7 | `DSD64_48` | -0.27 | 9.4 dB (1 kHz -100, 18.21 kHz, -169.8 dBFS) | 10.7 dB (1 kHz -100, 0.06 kHz, -208.3 dBFS) |
| 7 | `DSD128_48` | at floor | 8.7 dB (DC -40, 15.01 kHz, -207.5 dBFS) | 14.6 dB (DC -80, 19.97 kHz, -185.1 dBFS) |
| 7 | `DSD256_48` | at floor | 10.6 dB (DC -40, 0.13 kHz, -233.6 dBFS) | 9.4 dB (1 kHz -120, 7.72 kHz, -218.8 dBFS) |
| 7 | `DSD512_48` | -0.18 | 9.8 dB (1 kHz -100, 17.88 kHz, -253.5 dBFS) | 8.7 dB (1 kHz -120, 13.57 kHz, -257.0 dBFS) |

### DC offsets: DC blocker off vs on (dither on)

A DC offset `u` at the modulator input gives an idle tone near `u * f_bit` that the dither does not remove (F9). The
production chain removes source DC with a first-order 1 Hz high-pass ahead of the cascade (`Design.md` §4.1). "Off" is the
chain without it (before O7). Residual DC is the record's windowed mean (dBFS). Prominence near 8.3 dB (white-noise
median, max 9.1 dB) means no tone above the noise.

| Order | Rate | DC (dBFS) | Off: worst spur (prominence, kHz, dBFS) | Off: residual DC (dBFS) | On: worst spur (prominence, kHz, dBFS) | On: residual DC (dBFS) |
|---:|---|---:|---|---:|---|---:|
| 5 | `DSD64` | -40 | 32.6 dB, 16.82 kHz, -116.0 | -40.0 | 0.2 dB, 13.77 kHz, -317.3 | -331.6 |
| 5 | `DSD64` | -80 | 35.0 dB, 0.16 kHz, -141.2 | -80.0 | 8.5 dB, 7.23 kHz, -146.3 | -225.8 |
| 5 | `DSD128` | -40 | 9.7 dB, 16.25 kHz, -165.8 | -40.0 | 8.6 dB, 16.76 kHz, -164.6 | -245.9 |
| 5 | `DSD128` | -80 | 34.3 dB, 0.35 kHz, -159.2 | -80.0 | 9.5 dB, 7.95 kHz, -167.8 | -233.1 |
| 5 | `DSD256` | -40 | 11.4 dB, 19.91 kHz, -176.6 | -40.0 | 8.3 dB, 9.54 kHz, -195.8 | -275.9 |
| 5 | `DSD256` | -80 | 35.5 dB, 0.84 kHz, -162.7 | -80.0 | 12.8 dB, 19.92 kHz, -186.8 | -261.7 |
| 5 | `DSD512` | -40 | 9.1 dB, 11.26 kHz, -221.4 | -40.0 | 7.8 dB, 1.61 kHz, -226.9 | -282.3 |
| 5 | `DSD512` | -80 | 40.5 dB, 1.79 kHz, -177.1 | -80.0 | 6.6 dB, 11.41 kHz, -223.1 | -260.6 |
| 5 | `DSD64_48` | -40 | 33.9 dB, 18.29 kHz, -133.6 | -40.0 | 8.8 dB, 0.87 kHz, -162.5 | -225.0 |
| 5 | `DSD64_48` | -80 | 34.8 dB, 0.18 kHz, -144.3 | -80.0 | 9.1 dB, 18.01 kHz, -167.9 | -238.6 |
| 5 | `DSD128_48` | -40 | 7.2 dB, 1.39 kHz, -179.2 | -40.0 | 9.2 dB, 10.56 kHz, -201.2 | -260.0 |
| 5 | `DSD128_48` | -80 | 36.8 dB, 0.39 kHz, -159.5 | -80.0 | 7.7 dB, 0.24 kHz, -192.7 | -244.6 |
| 5 | `DSD256_48` | -40 | 11.6 dB, 0.08 kHz, -224.5 | -40.0 | 8.2 dB, 0.11 kHz, -233.3 | -265.1 |
| 5 | `DSD256_48` | -80 | 34.7 dB, 0.94 kHz, -165.7 | -80.0 | 8.4 dB, 11.16 kHz, -217.4 | -275.9 |
| 5 | `DSD512_48` | -40 | 9.0 dB, 19.88 kHz, -209.8 | -40.0 | 7.6 dB, 10.12 kHz, -242.7 | -295.1 |
| 5 | `DSD512_48` | -80 | 37.3 dB, 1.88 kHz, -184.6 | -80.0 | 8.3 dB, 19.20 kHz, -225.4 | -287.5 |
| 7 | `DSD64` | -40 | 25.9 dB, 16.33 kHz, -138.6 | -40.0 | 8.2 dB, 14.28 kHz, -165.3 | -263.9 |
| 7 | `DSD64` | -80 | 25.5 dB, 0.16 kHz, -161.4 | -80.0 | 7.6 dB, 9.24 kHz, -172.1 | -240.9 |
| 7 | `DSD128` | -40 | 7.3 dB, 0.19 kHz, -207.6 | -40.0 | 9.1 dB, 19.95 kHz, -173.2 | -256.5 |
| 7 | `DSD128` | -80 | 29.8 dB, 0.40 kHz, -169.9 | -80.0 | 8.1 dB, 8.72 kHz, -196.3 | -258.3 |
| 7 | `DSD256` | -40 | 8.8 dB, 0.57 kHz, -206.0 | -40.0 | 7.7 dB, 19.92 kHz, -191.1 | -264.1 |
| 7 | `DSD256` | -80 | 31.8 dB, 0.85 kHz, -176.7 | -80.0 | 7.8 dB, 0.51 kHz, -213.5 | -262.6 |
| 7 | `DSD512` | -40 | 8.4 dB, 17.76 kHz, -222.3 | -40.0 | 6.8 dB, 16.71 kHz, -243.5 | -295.9 |
| 7 | `DSD512` | -80 | 14.7 dB, 5.28 kHz, -210.0 | -80.0 | 9.3 dB, 18.09 kHz, -242.8 | -307.0 |
| 7 | `DSD64_48` | -40 | 25.0 dB, 16.79 kHz, -141.4 | -40.0 | 8.5 dB, 8.01 kHz, -191.3 | -235.0 |
| 7 | `DSD64_48` | -80 | 28.5 dB, 0.16 kHz, -165.4 | -80.0 | 10.3 dB, 19.97 kHz, -156.9 | -245.0 |
| 7 | `DSD128_48` | -40 | 9.8 dB, 0.18 kHz, -193.6 | -40.0 | 13.8 dB, 19.96 kHz, -181.4 | -262.8 |
| 7 | `DSD128_48` | -80 | 30.2 dB, 0.45 kHz, -160.0 | -80.0 | 14.6 dB, 19.97 kHz, -185.1 | -272.5 |
| 7 | `DSD256_48` | -40 | 7.4 dB, 0.08 kHz, -225.0 | -40.0 | 8.0 dB, 0.08 kHz, -240.9 | -271.2 |
| 7 | `DSD256_48` | -80 | 20.4 dB, 2.86 kHz, -169.2 | -80.0 | 7.8 dB, 7.75 kHz, -223.3 | -270.0 |
| 7 | `DSD512_48` | -40 | 7.5 dB, 19.88 kHz, -238.0 | -40.0 | 7.4 dB, 8.74 kHz, -269.7 | -301.2 |
| 7 | `DSD512_48` | -80 | 18.5 dB, 5.74 kHz, -221.0 | -80.0 | 7.7 dB, 1.24 kHz, -262.3 | -320.5 |

### Two-tone intermodulation (0 dBFS peak, dither on)

IMD = power of the products `m*f1 + n*f2` (both non-zero, `|m| + |n| <= 7`) inside 20 Hz-20 kHz relative to the total tone
power; THD counts the harmonics of either tone. CCIF products: 1 kHz (d2), 18 kHz (d3); 21 kHz and above are out of band.

Tone level error is measured minus requested level of each tone (the cascade is flat to 1e-6 dB, so at 19/20 kHz this
is the modulator's signal transfer function).

| Order | Rate | Stimulus | IMD (dBc) | IMD level (dBFS) | THD (dBc) | Noise (dBFS) | Worst spur (prominence / dBFS) | Tone level error f1 / f2 (dB) | Peak abs state |
|---:|---|---|---:|---:|---:|---:|---|---:|---:|
| 5 | `DSD64` | SMPTE 60 Hz + 7 kHz (4:1) | -124.0 | -125.6 | -118.7 | -119.0 | 9.1 / -140.1 | -0.0012 / +0.0013 | 1.030 |
| 5 | `DSD64` | CCIF 19 kHz + 20 kHz (1:1) | -130.1 | -133.1 | — | -116.1 | 10.3 / -161.8 | +0.0098 / +0.0110 | 1.015 |
| 5 | `DSD128` | SMPTE 60 Hz + 7 kHz (4:1) | -150.3 | -152.0 | -148.0 | -148.3 | 13.6 / -163.6 | -0.0012 / +0.0003 | 0.946 |
| 5 | `DSD128` | CCIF 19 kHz + 20 kHz (1:1) | -156.2 | -159.2 | — | -146.4 | 12.2 / -161.3 | +0.0024 / +0.0027 | 0.923 |
| 5 | `DSD256` | SMPTE 60 Hz + 7 kHz (4:1) | -165.9 | -167.5 | -165.9 | -162.6 | 22.0 / -174.5 | -0.0012 / +0.0001 | 0.631 |
| 5 | `DSD256` | CCIF 19 kHz + 20 kHz (1:1) | -170.2 | -173.2 | — | -163.9 | 21.4 / -173.8 | +0.0006 / +0.0007 | 0.632 |
| 5 | `DSD512` | SMPTE 60 Hz + 7 kHz (4:1) | -188.4 | -190.1 | -189.5 | -184.4 | 25.5 / -196.2 | -0.0012 / +0.0000 | 0.504 |
| 5 | `DSD512` | CCIF 19 kHz + 20 kHz (1:1) | -192.0 | -195.0 | — | -186.7 | 24.6 / -203.2 | +0.0002 / +0.0002 | 0.506 |
| 5 | `DSD64_48` | SMPTE 60 Hz + 7 kHz (4:1) | -127.0 | -128.7 | -122.2 | -123.2 | 7.0 / -143.6 | -0.0013 / +0.0011 | 1.028 |
| 5 | `DSD64_48` | CCIF 19 kHz + 20 kHz (1:1) | -135.1 | -138.1 | — | -120.4 | 9.7 / -140.8 | +0.0082 / +0.0092 | 1.039 |
| 5 | `DSD128_48` | SMPTE 60 Hz + 7 kHz (4:1) | -152.4 | -154.1 | -150.5 | -151.2 | 14.5 / -162.9 | -0.0013 / +0.0003 | 0.901 |
| 5 | `DSD128_48` | CCIF 19 kHz + 20 kHz (1:1) | -156.9 | -159.9 | — | -148.7 | 12.6 / -163.2 | +0.0021 / +0.0023 | 0.909 |
| 5 | `DSD256_48` | SMPTE 60 Hz + 7 kHz (4:1) | -169.7 | -171.4 | -166.7 | -168.8 | 21.6 / -179.0 | -0.0013 / +0.0001 | 0.632 |
| 5 | `DSD256_48` | CCIF 19 kHz + 20 kHz (1:1) | -173.1 | -176.1 | — | -167.8 | 21.7 / -177.5 | +0.0005 / +0.0006 | 0.631 |
| 5 | `DSD512_48` | SMPTE 60 Hz + 7 kHz (4:1) | -194.9 | -196.6 | -192.1 | -194.6 | 24.5 / -203.2 | -0.0013 / +0.0000 | 0.559 |
| 5 | `DSD512_48` | CCIF 19 kHz + 20 kHz (1:1) | -199.5 | -202.5 | — | -194.6 | 24.1 / -205.5 | +0.0001 / +0.0001 | 0.560 |
| 7 | `DSD64` | SMPTE 60 Hz + 7 kHz (4:1) | -149.6 | -151.3 | -137.6 | -137.4 | 9.6 / -163.8 | -0.0012 / +0.0018 | 1.053 |
| 7 | `DSD64` | CCIF 19 kHz + 20 kHz (1:1) | -141.9 | -144.9 | — | -134.8 | 9.0 / -189.0 | +0.0136 / +0.0150 | 1.063 |
| 7 | `DSD128` | SMPTE 60 Hz + 7 kHz (4:1) | -170.6 | -172.3 | -163.7 | -162.8 | 19.8 / -177.0 | -0.0012 / +0.0005 | 0.723 |
| 7 | `DSD128` | CCIF 19 kHz + 20 kHz (1:1) | -161.8 | -164.8 | — | -161.1 | 18.3 / -192.0 | +0.0034 / +0.0038 | 0.723 |
| 7 | `DSD256` | SMPTE 60 Hz + 7 kHz (4:1) | -188.7 | -190.3 | -181.5 | -177.9 | 25.8 / -205.7 | -0.0012 / +0.0001 | 0.443 |
| 7 | `DSD256` | CCIF 19 kHz + 20 kHz (1:1) | -178.6 | -181.6 | — | -177.6 | 22.2 / -187.7 | +0.0009 / +0.0009 | 0.444 |
| 7 | `DSD512` | SMPTE 60 Hz + 7 kHz (4:1) | -220.8 | -222.5 | -214.0 | -208.3 | 25.3 / -220.0 | -0.0012 / +0.0000 | 0.357 |
| 7 | `DSD512` | CCIF 19 kHz + 20 kHz (1:1) | -210.3 | -213.3 | — | -209.2 | 24.7 / -219.0 | +0.0002 / +0.0002 | 0.359 |
| 7 | `DSD64_48` | SMPTE 60 Hz + 7 kHz (4:1) | -155.3 | -157.0 | -141.9 | -142.7 | 9.1 / -196.1 | -0.0013 / +0.0016 | 0.989 |
| 7 | `DSD64_48` | CCIF 19 kHz + 20 kHz (1:1) | -146.5 | -149.5 | — | -139.8 | 7.0 / -161.4 | +0.0115 / +0.0127 | 0.995 |
| 7 | `DSD128_48` | SMPTE 60 Hz + 7 kHz (4:1) | -164.7 | -166.3 | -155.2 | <= -155 | 20.7 / -168.7 | -0.0013 / +0.0004 | 0.575 |
| 7 | `DSD128_48` | CCIF 19 kHz + 20 kHz (1:1) | -155.6 | -158.6 | — | -153.4 | 21.2 / -183.8 | +0.0029 / +0.0032 | 0.576 |
| 7 | `DSD256_48` | SMPTE 60 Hz + 7 kHz (4:1) | -183.6 | -185.2 | -172.5 | -171.3 | 21.1 / -187.4 | -0.0013 / +0.0001 | 0.357 |
| 7 | `DSD256_48` | CCIF 19 kHz + 20 kHz (1:1) | -173.3 | -176.3 | — | -170.6 | 22.5 / -201.0 | +0.0007 / +0.0008 | 0.357 |
| 7 | `DSD512_48` | SMPTE 60 Hz + 7 kHz (4:1) | -232.6 | -234.3 | -224.1 | -222.6 | 24.0 / -245.1 | -0.0013 / +0.0000 | 0.415 |
| 7 | `DSD512_48` | CCIF 19 kHz + 20 kHz (1:1) | -222.8 | -225.8 | — | -223.0 | 26.1 / -251.5 | +0.0002 / +0.0002 | 0.415 |

### Ultrasonic noise (digital domain noise analysis)

Out-of-band power per band, dBFS (PCM full scale). This is mathematical noise analysis of audigma's output per band that would enter the receiving device, not a DAC analog output noise measurement. "dBc @ -6" is relative to a
-6 dBFS tone, for comparison with earlier reports.

| Order | Rate | Silence 20-50 kHz | Silence 50-100 kHz | Silence 20-100 kHz | 0 dBFS 20-50 kHz | 0 dBFS 50-100 kHz | 0 dBFS 20-100 kHz | 20-100 kHz, dBc @ -6 dBFS |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 5 | `DSD64` | -277.5 | -45.8 | -45.8 | -56.7 | -26.4 | -26.4 | -20.3 |
| 5 | `DSD128` | -93.9 | -57.4 | -57.4 | -87.0 | -52.0 | -52.0 | -45.9 |
| 5 | `DSD256` | -114.2 | -75.1 | -75.1 | -106.8 | -72.2 | -72.2 | -65.9 |
| 5 | `DSD512` | -145.3 | -109.1 | -109.1 | -130.1 | -97.6 | -97.6 | -90.8 |
| 5 | `DSD64_48` | -97.4 | -41.5 | -41.5 | -60.6 | -28.3 | -28.3 | -22.4 |
| 5 | `DSD128_48` | -296.1 | -229.9 | -229.9 | -89.5 | -54.9 | -54.9 | -49.0 |
| 5 | `DSD256_48` | -119.2 | -79.9 | -79.9 | -111.1 | -76.3 | -76.3 | -69.8 |
| 5 | `DSD512_48` | -150.5 | -115.5 | -115.5 | -137.3 | -105.1 | -105.1 | -98.8 |
| 7 | `DSD64` | -55.6 | -34.9 | -34.8 | -49.8 | -21.0 | -21.0 | -15.1 |
| 7 | `DSD128` | -84.9 | -49.3 | -49.3 | -76.5 | -32.6 | -32.6 | -25.6 |
| 7 | `DSD256` | -107.9 | -60.5 | -60.5 | -94.3 | -46.6 | -46.6 | -39.6 |
| 7 | `DSD512` | -143.5 | -94.3 | -94.3 | -126.1 | -80.6 | -80.6 | -74.3 |
| 7 | `DSD64_48` | -61.7 | -35.3 | -35.3 | -54.9 | -21.4 | -21.4 | -15.1 |
| 7 | `DSD128_48` | -77.0 | -53.7 | -53.7 | -69.4 | -35.1 | -35.1 | -28.0 |
| 7 | `DSD256_48` | -103.2 | -64.1 | -64.1 | -88.1 | -44.3 | -44.3 | -38.5 |
| 7 | `DSD512_48` | -162.9 | -115.1 | -115.1 | -139.1 | -94.2 | -94.2 | -88.3 |

### Rate family: 44.1 kHz vs 48 kHz

Same DSD multiple, 48 kHz family minus 44.1 kHz family (the 48k family runs at an 8.8% higher bit rate, so a higher OSR).
Positive SNR/DR deltas favour 48k; "at floor" means one side is within 10 dB of the analysis floor.

| Order | DSD multiple | SNR @ 0 dBFS delta (dB) | DR (A) delta (dB) | THD @ 0 dBFS delta (dB) | Ultrasonic 20-100 kHz @ 0 dBFS delta (dB) |
|---:|---|---:|---:|---:|---:|
| 5 | DSD64 | +3.7 | at floor | -3.6 | -1.9 |
| 5 | DSD128 | +3.3 | +0.5 | -1.8 | -2.9 |
| 5 | DSD256 | +3.4 | +4.3 | -3.8 | -4.1 |
| 5 | DSD512 | at floor | +9.4 | -6.8 | -7.5 |
| 7 | DSD64 | +5.1 | +3.7 | -5.2 | -0.5 |
| 7 | DSD128 | at floor | -8.8 | +7.5 | -2.5 |
| 7 | DSD256 | at floor | -3.8 | +5.5 | +2.3 |
| 7 | DSD512 | at floor | +12.3 | -12.4 | -13.6 |
