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
| 5 | `DSD128_48` | B | 148.6 | -165.1 | -151.8 | -150.1 | 0.0023 | **PASS** |
| 5 | `DSD256_48` | B | 156.7 | -177.5 | -167.8 | -156.2 | 0.0006 | **PASS** |
| 5 | `DSD512_48` | B | 193.1 | -210.3 | -202.2 | -188.7 | 0.0001 | **PASS** |
| 7 | `DSD64` | A | 139.3 | -150.0 | -134.5 | -139.3 | 0.0150 | **PASS** |
| 7 | `DSD128` | B | 156.3 | -173.2 | -160.5 | -157.7 | 0.0038 | **PASS** |
| 7 | `DSD256` | B | 199.7 | -221.7 | -209.2 | -200.5 | 0.0009 | **PASS** |
| 7 | `DSD512` | B | 225.7 | -243.3 | -228.0 | -223.8 | 0.0002 | **PASS** |
| 7 | `DSD64_48` | A | 143.0 | -156.7 | -138.7 | -143.5 | 0.0127 | **PASS** |
| 7 | `DSD128_48` | B | 161.1 | -181.5 | -164.3 | -163.4 | 0.0032 | **PASS** |
| 7 | `DSD256_48` | B | 208.7 | -222.2 | -214.2 | -208.4 | 0.0008 | **PASS** |
| 7 | `DSD512_48` | B | 227.1 | -247.9 | -233.7 | -225.7 | 0.0002 | **PASS** |

### Summary per rate and order (dither on)

| Order | Rate | Family | L (dBFS) | Gain L - M (dB) | Noise, silence (dBFS) | Noise A-wtd, silence (dBFS) | SNR @ 0 dBFS (dB) | THD @ 0 dBFS (dBc) | THD @ 0 dBFS, M = 0 (dBc) | DR (A) (dB) | Ultrasonic 20-100 kHz, silence (dBFS) | Ultrasonic 20-100 kHz @ 0 dBFS (dBFS) |
|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 5 | `DSD64` | 44.1k | -4.25 | -4.50 | <= -124 | <= -124 | 116.8 | -123.4 | -123.1 | >= 124 | -45.8 | -26.4 |
| 5 | `DSD128` | 44.1k | -3.50 | -3.75 | -153.8 | -156.7 | 146.7 | -149.0 | -148.5 | 141.5 | -57.4 | -52.0 |
| 5 | `DSD256` | 44.1k | -2.00 | -2.25 | <= -169 | <= -169 | 167.8 | -161.4 | -160.7 | 152.4 | -75.1 | -72.2 |
| 5 | `DSD512` | 44.1k | -1.75 | -2.00 | <= -193 | <= -193 | >= 193 | -183.4 | -183.0 | 176.2 | -109.1 | -97.6 |
| 5 | `DSD64_48` | 48k | -4.25 | -4.50 | <= -145 | <= -145 | 120.5 | -127.0 | -126.4 | 128.3 | -41.5 | -28.3 |
| 5 | `DSD128_48` | 48k | -3.75 | -4.00 | <= -160 | <= -160 | 153.1 | -155.1 | -154.7 | 148.6 | -279.9 | -58.3 |
| 5 | `DSD256_48` | 48k | -2.00 | -2.25 | -175.5 | -177.0 | 171.2 | -165.3 | -164.5 | 156.7 | -79.9 | -76.3 |
| 5 | `DSD512_48` | 48k | -2.25 | -2.50 | -212.1 | -214.3 | 207.2 | -198.4 | -198.0 | 193.1 | -118.9 | -112.1 |
| 7 | `DSD64` | 44.1k | -4.50 | -4.75 | <= -141 | <= -141 | 135.4 | -141.3 | -141.5 | 139.3 | -34.8 | -21.0 |
| 7 | `DSD128` | 44.1k | -2.50 | -2.75 | <= -169 | <= -169 | 162.0 | -160.4 | -159.5 | 156.3 | -49.3 | -32.6 |
| 7 | `DSD256` | 44.1k | -2.75 | -3.00 | <= -214 | <= -214 | 210.4 | -206.4 | -206.1 | 199.7 | -92.9 | -77.6 |
| 7 | `DSD512` | 44.1k | -2.25 | -2.50 | <= -236 | <= -236 | >= 236 | -227.0 | -226.5 | 225.7 | -122.3 | -102.0 |
| 7 | `DSD64_48` | 48k | -5.00 | -5.25 | -148.2 | -151.1 | 140.6 | -146.5 | -146.9 | 143.0 | -35.3 | -21.4 |
| 7 | `DSD128_48` | 48k | -2.50 | -2.75 | <= -169 | <= -169 | 168.5 | -165.4 | -165.1 | 161.1 | -49.8 | -34.6 |
| 7 | `DSD256_48` | 48k | -2.75 | -3.00 | <= -225 | <= -225 | 216.4 | -211.5 | -211.0 | 208.7 | -99.0 | -83.5 |
| 7 | `DSD512_48` | 48k | -2.25 | -2.50 | <= -249 | <= -249 | 240.8 | -232.2 | -232.0 | 227.1 | -128.3 | -106.8 |

### Level sweep, 5th order (1 kHz, dither on)

SINAD (dB) per PCM level. The first row is 0 dBFS with `M = 0` (sine peak at `L`). Constant noise with falling level shows
up as SINAD falling 1:1; a level-dependent noise floor or distortion would bend it.

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 115.9 | 144.9 | 160.0 | 182.7 | 120.0 | 150.9 | 163.7 | 197.6 |
| 0 | 116.0 | 144.7 | 160.5 | 183.0 | 119.6 | 151.0 | 164.3 | 197.8 |
| -1 | 115.1 | 144.2 | 161.1 | 183.5 | 118.9 | 150.9 | 164.8 | 198.6 |
| -3 | 113.1 | 142.1 | 159.1 | 182.0 | 117.2 | 148.4 | 163.1 | 196.3 |
| -6 | 110.1 | 139.4 | 153.3 | 174.5 | 114.0 | 146.1 | 157.0 | 190.5 |
| -10 | 105.9 | 134.9 | 148.8 | 170.2 | 109.9 | 141.8 | 152.6 | 186.2 |
| -20 | 96.8 | 126.0 | 140.2 | 160.1 | 101.2 | 133.2 | 144.3 | 178.8 |
| -40 | 73.3 | 102.8 | 120.2 | 141.9 | 78.5 | 111.0 | 124.6 | 162.1 |
| -60 | 63.0 | 81.4 | 92.5 | 112.1 | 66.1 | 88.4 | 96.0 | 128.6 |
| -80 | 44.0 | 74.5 | >= 89 | >= 113 | 48.2 | 79.9 | 98.6 | 134.2 |
| -100 | 23.5 | 55.2 | >= 69 | >= 93 | 28.0 | >= 60 | 78.2 | 115.5 |
| -120 | 2.7 | 33.7 | 48.4 | >= 73 | 6.6 | 39.6 | 52.6 | 91.4 |

Worst spur per level (5th order, dither on): prominence above the local noise (dB) / absolute level (dBFS).

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 10.7 / -139.1 | 9.0 / -167.0 | 8.7 / -195.5 | 9.6 / -213.0 | 7.6 / -150.0 | 11.5 / -171.4 | 8.4 / -199.3 | 7.7 / -219.1 |
| 0 | 8.3 / -141.1 | 12.3 / -163.0 | 9.9 / -178.6 | 7.6 / -211.5 | 7.5 / -143.3 | 15.7 / -165.1 | 9.8 / -203.2 | 15.5 / -258.9 |
| -1 | 9.3 / -138.4 | 9.3 / -196.0 | 11.1 / -202.7 | 9.1 / -201.9 | 9.8 / -159.9 | 7.3 / -171.5 | 8.5 / -194.1 | 9.3 / -250.9 |
| -3 | 8.8 / -137.9 | 9.5 / -159.9 | 15.6 / -178.6 | 8.0 / -210.8 | 10.1 / -175.1 | 8.2 / -200.9 | 9.1 / -191.9 | 8.3 / -232.3 |
| -6 | 8.0 / -164.3 | 10.1 / -207.4 | 8.0 / -184.7 | 9.7 / -237.1 | 8.7 / -134.9 | 9.7 / -170.4 | 8.9 / -188.0 | 8.6 / -233.4 |
| -10 | 9.9 / -180.3 | 9.0 / -189.2 | 9.0 / -209.5 | 7.7 / -237.0 | 7.8 / -151.3 | 8.0 / -182.0 | 9.0 / -184.8 | 8.0 / -228.0 |
| -20 | 10.1 / -175.2 | 10.6 / -164.4 | 8.0 / -178.8 | 9.0 / -242.3 | 10.4 / -142.4 | 8.8 / -176.2 | 8.1 / -197.2 | 7.9 / -226.6 |
| -40 | 8.2 / -139.1 | 9.3 / -196.2 | 8.9 / -212.3 | 7.7 / -212.1 | 10.0 / -143.8 | 9.3 / -172.2 | 11.6 / -190.5 | 6.8 / -220.5 |
| -60 | 7.9 / -146.4 | 8.8 / -164.8 | 9.5 / -180.3 | 13.3 / -238.6 | 8.8 / -174.4 | 8.0 / -181.6 | 7.2 / -196.9 | 8.5 / -232.5 |
| -80 | 8.2 / -146.6 | 11.3 / -208.6 | 7.6 / -196.2 | 7.3 / -219.3 | 8.2 / -150.0 | 6.9 / -199.4 | 8.1 / -201.4 | 8.5 / -233.3 |
| -100 | 8.4 / -149.7 | 9.0 / -217.0 | 10.7 / -230.6 | 7.9 / -226.4 | 9.0 / -152.3 | 7.1 / -203.6 | 11.7 / -193.9 | 12.2 / -260.4 |
| -120 | 10.0 / -175.7 | 9.8 / -210.7 | 8.8 / -200.7 | 6.6 / -224.5 | 8.7 / -143.3 | 8.6 / -200.0 | 8.0 / -200.9 | 7.1 / -233.7 |
| silence | 2.4 / -325.3 | 11.0 / -212.7 | 8.7 / -191.9 | 8.2 / -233.2 | 1.6 / -324.8 | 1.9 / -328.0 | 7.2 / -200.5 | 8.2 / -233.9 |
| DC -40 | 0.2 / -317.3 | 8.6 / -164.6 | 8.3 / -195.8 | 7.8 / -226.9 | 8.8 / -162.5 | 8.8 / -188.6 | 8.2 / -233.3 | 8.0 / -256.8 |
| DC -80 | 8.5 / -146.3 | 9.5 / -167.8 | 12.8 / -186.8 | 6.6 / -223.1 | 9.1 / -167.9 | 9.0 / -198.8 | 8.4 / -217.4 | 7.8 / -259.4 |

### Level sweep, 7th order (1 kHz, dither on)

SINAD (dB) per PCM level. The first row is 0 dBFS with `M = 0` (sine peak at `L`). Constant noise with falling level shows
up as SINAD falling 1:1; a level-dependent noise floor or distortion would bend it.

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 134.3 | 157.8 | 204.9 | 226.1 | 139.6 | 163.2 | 209.9 | 231.5 |
| 0 | 134.4 | 158.1 | 204.9 | 226.5 | 139.6 | 163.6 | 210.3 | 231.6 |
| -1 | 133.5 | 158.1 | 205.4 | 226.7 | 138.8 | 163.2 | 210.4 | 231.7 |
| -3 | 131.6 | 156.9 | 204.5 | 223.8 | 136.8 | 161.9 | 209.9 | 228.6 |
| -6 | 128.6 | 152.5 | 199.2 | 217.5 | 133.8 | 157.2 | 204.6 | 222.5 |
| -10 | 124.4 | 147.0 | 194.2 | 213.7 | 129.2 | 152.4 | 199.8 | 219.1 |
| -20 | 115.5 | 138.5 | 187.5 | 204.0 | 120.2 | 145.2 | 192.6 | 209.4 |
| -40 | 94.5 | 118.8 | 168.0 | 186.2 | 99.7 | 123.9 | 171.3 | 192.4 |
| -60 | 78.0 | 96.1 | 140.1 | 162.8 | 82.1 | 100.8 | 147.4 | 165.0 |
| -80 | >= 61 | >= 89 | >= 134 | >= 156 | 67.3 | >= 89 | 144.2 | >= 169 |
| -100 | >= 41 | >= 69 | >= 114 | >= 136 | 48.0 | >= 69 | >= 125 | >= 149 |
| -120 | >= 21 | >= 49 | >= 94 | >= 116 | 28.9 | >= 49 | 102.0 | 127.1 |

Worst spur per level (7th order, dither on): prominence above the local noise (dB) / absolute level (dBFS).

| Level (dBFS) | `DSD64` | `DSD128` | `DSD256` | `DSD512` | `DSD64_48` | `DSD128_48` | `DSD256_48` | `DSD512_48` |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 (M = 0) | 10.4 / -151.4 | 9.4 / -177.9 | 8.1 / -234.1 | 7.5 / -258.0 | 8.6 / -202.1 | 7.8 / -190.2 | 7.4 / -233.2 | 11.0 / -251.9 |
| 0 | 8.1 / -178.0 | 11.7 / -220.3 | 8.3 / -244.0 | 10.6 / -243.3 | 8.3 / -180.1 | 9.9 / -186.7 | 9.3 / -246.4 | 7.6 / -261.1 |
| -1 | 8.1 / -162.9 | 8.5 / -206.1 | 11.2 / -221.7 | 10.4 / -273.3 | 8.1 / -171.5 | 9.9 / -192.5 | 8.2 / -231.4 | 6.0 / -256.9 |
| -3 | 9.3 / -185.2 | 8.1 / -213.6 | 7.2 / -229.2 | 7.1 / -247.1 | 8.5 / -182.0 | 9.4 / -208.4 | 11.1 / -249.1 | 9.5 / -276.9 |
| -6 | 9.7 / -150.0 | 8.3 / -197.0 | 9.2 / -228.3 | 8.9 / -268.6 | 10.5 / -156.7 | 7.8 / -207.4 | 8.2 / -235.7 | 9.0 / -261.0 |
| -10 | 11.1 / -192.0 | 11.5 / -216.4 | 8.9 / -248.1 | 8.0 / -257.7 | 8.6 / -184.8 | 8.2 / -190.2 | 9.0 / -232.7 | 13.4 / -280.9 |
| -20 | 9.8 / -150.7 | 12.0 / -217.4 | 9.4 / -230.1 | 6.7 / -253.4 | 9.3 / -161.2 | 7.3 / -191.8 | 14.0 / -258.9 | 8.3 / -251.8 |
| -40 | 9.0 / -158.5 | 8.3 / -178.2 | 9.9 / -226.2 | 9.1 / -250.7 | 8.1 / -163.9 | 7.6 / -203.3 | 8.9 / -258.1 | 7.9 / -254.5 |
| -60 | 10.6 / -154.8 | 7.7 / -180.1 | 14.0 / -222.6 | 7.8 / -271.2 | 9.4 / -189.8 | 8.9 / -188.5 | 8.0 / -242.3 | 6.8 / -259.5 |
| -80 | 7.5 / -188.1 | 7.9 / -214.0 | 9.1 / -261.9 | 8.4 / -286.8 | 8.5 / -189.0 | 9.6 / -231.6 | 8.7 / -275.0 | 9.0 / -283.6 |
| -100 | 8.6 / -170.8 | 8.3 / -199.8 | 9.4 / -231.1 | 8.1 / -259.9 | 10.7 / -208.3 | 14.1 / -189.3 | 7.8 / -265.0 | 7.1 / -271.9 |
| -120 | 7.8 / -174.1 | 10.1 / -229.2 | 7.5 / -252.1 | 8.2 / -261.9 | 8.4 / -197.0 | 8.9 / -189.1 | 7.4 / -242.2 | 9.4 / -262.2 |
| silence | 7.9 / -181.9 | 7.4 / -197.7 | 9.7 / -277.3 | 9.1 / -288.5 | 10.1 / -169.8 | 9.3 / -215.2 | 7.6 / -263.7 | 8.6 / -279.1 |
| DC -40 | 8.2 / -165.3 | 9.1 / -173.2 | 9.2 / -241.5 | 15.6 / -257.2 | 8.5 / -191.3 | 8.3 / -218.2 | 11.3 / -257.8 | 7.2 / -252.2 |
| DC -80 | 7.6 / -172.1 | 8.1 / -196.3 | 8.1 / -241.2 | 8.8 / -249.3 | 10.3 / -156.9 | 8.2 / -224.0 | 8.7 / -222.2 | 8.0 / -269.9 |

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
| 5 | `DSD128_48` | -0.89 | 15.6 dB (silence, 5.99 kHz, -345.2 dBFS) | 9.0 dB (DC -80, 10.57 kHz, -198.8 dBFS) |
| 5 | `DSD256_48` | -0.20 | 9.0 dB (1 kHz -60, 19.77 kHz, -180.2 dBFS) | 11.7 dB (1 kHz -100, 19.83 kHz, -193.9 dBFS) |
| 5 | `DSD512_48` | +0.04 | 17.2 dB (silence, 11.95 kHz, -345.8 dBFS) | 12.2 dB (1 kHz -100, 0.14 kHz, -260.4 dBFS) |
| 7 | `DSD64` | +0.00 | 10.4 dB (1 kHz -120, 0.03 kHz, -206.0 dBFS) | 10.6 dB (1 kHz -60, 19.99 kHz, -154.8 dBFS) |
| 7 | `DSD128` | -0.13 | 11.3 dB (1 kHz -120, 19.92 kHz, -184.4 dBFS) | 10.1 dB (1 kHz -120, 0.06 kHz, -229.2 dBFS) |
| 7 | `DSD256` | +0.72 | 10.4 dB (1 kHz -120, 10.53 kHz, -235.7 dBFS) | 14.0 dB (1 kHz -60, 19.94 kHz, -222.6 dBFS) |
| 7 | `DSD512` | +0.28 | 12.6 dB (silence, 0.13 kHz, -306.5 dBFS) | 15.6 dB (DC -40, 19.83 kHz, -257.2 dBFS) |
| 7 | `DSD64_48` | -0.27 | 9.4 dB (1 kHz -100, 18.21 kHz, -169.8 dBFS) | 10.7 dB (1 kHz -100, 0.06 kHz, -208.3 dBFS) |
| 7 | `DSD128_48` | +0.06 | 12.2 dB (1 kHz -120, 0.06 kHz, -228.8 dBFS) | 14.1 dB (1 kHz -100, 19.97 kHz, -189.3 dBFS) |
| 7 | `DSD256_48` | +0.09 | 9.3 dB (DC -40, 7.73 kHz, -246.7 dBFS) | 11.3 dB (DC -40, 0.16 kHz, -257.8 dBFS) |
| 7 | `DSD512_48` | -0.48 | 27.0 dB (silence, 8.62 kHz, -269.3 dBFS) | 9.4 dB (1 kHz -120, 4.59 kHz, -262.2 dBFS) |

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
| 5 | `DSD128_48` | -40 | 8.2 dB, 15.14 kHz, -172.6 | -40.0 | 8.8 dB, 18.28 kHz, -188.6 | -250.3 |
| 5 | `DSD128_48` | -80 | 35.3 dB, 0.37 kHz, -166.0 | -80.0 | 9.0 dB, 10.57 kHz, -198.8 | -246.3 |
| 5 | `DSD256_48` | -40 | 11.6 dB, 0.08 kHz, -224.5 | -40.0 | 8.2 dB, 0.11 kHz, -233.3 | -265.1 |
| 5 | `DSD256_48` | -80 | 34.7 dB, 0.94 kHz, -165.7 | -80.0 | 8.4 dB, 11.16 kHz, -217.4 | -275.9 |
| 5 | `DSD512_48` | -40 | 9.2 dB, 12.28 kHz, -226.1 | -40.0 | 8.0 dB, 0.21 kHz, -256.8 | -287.6 |
| 5 | `DSD512_48` | -80 | 36.9 dB, 1.80 kHz, -193.4 | -80.0 | 7.8 dB, 0.16 kHz, -259.4 | -295.1 |
| 7 | `DSD64` | -40 | 25.9 dB, 16.33 kHz, -138.6 | -40.0 | 8.2 dB, 14.28 kHz, -165.3 | -263.9 |
| 7 | `DSD64` | -80 | 25.5 dB, 0.16 kHz, -161.4 | -80.0 | 7.6 dB, 9.24 kHz, -172.1 | -240.9 |
| 7 | `DSD128` | -40 | 7.3 dB, 0.19 kHz, -207.6 | -40.0 | 9.1 dB, 19.95 kHz, -173.2 | -256.5 |
| 7 | `DSD128` | -80 | 29.8 dB, 0.40 kHz, -169.9 | -80.0 | 8.1 dB, 8.72 kHz, -196.3 | -258.3 |
| 7 | `DSD256` | -40 | 8.6 dB, 19.26 kHz, -231.7 | -40.0 | 9.2 dB, 15.15 kHz, -241.5 | -302.5 |
| 7 | `DSD256` | -80 | 25.7 dB, 0.79 kHz, -210.8 | -80.0 | 8.1 dB, 1.51 kHz, -241.2 | -346.6 |
| 7 | `DSD512` | -40 | 10.1 dB, 8.79 kHz, -255.9 | -40.0 | 15.6 dB, 19.83 kHz, -257.2 | -302.4 |
| 7 | `DSD512` | -80 | 32.4 dB, 1.66 kHz, -223.6 | -80.0 | 8.8 dB, 18.09 kHz, -249.3 | -306.2 |
| 7 | `DSD64_48` | -40 | 25.0 dB, 16.79 kHz, -141.4 | -40.0 | 8.5 dB, 8.01 kHz, -191.3 | -235.0 |
| 7 | `DSD64_48` | -80 | 28.5 dB, 0.16 kHz, -165.4 | -80.0 | 10.3 dB, 19.97 kHz, -156.9 | -245.0 |
| 7 | `DSD128_48` | -40 | 9.7 dB, 14.99 kHz, -207.3 | -40.0 | 8.3 dB, 14.67 kHz, -218.2 | -270.7 |
| 7 | `DSD128_48` | -80 | 27.6 dB, 0.43 kHz, -174.5 | -80.0 | 8.2 dB, 0.17 kHz, -224.0 | -275.3 |
| 7 | `DSD256_48` | -40 | 11.5 dB, 7.85 kHz, -248.5 | -40.0 | 11.3 dB, 0.16 kHz, -257.8 | -311.4 |
| 7 | `DSD256_48` | -80 | 27.5 dB, 0.84 kHz, -215.2 | -80.0 | 8.7 dB, 19.92 kHz, -222.2 | -307.6 |
| 7 | `DSD512_48` | -40 | 7.1 dB, 19.88 kHz, -243.6 | -40.0 | 7.2 dB, 17.39 kHz, -252.2 | -302.0 |
| 7 | `DSD512_48` | -80 | 27.9 dB, 1.80 kHz, -228.1 | -80.0 | 8.0 dB, 15.94 kHz, -269.9 | -334.4 |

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
| 5 | `DSD128_48` | SMPTE 60 Hz + 7 kHz (4:1) | -156.5 | -158.2 | -153.9 | -155.2 | 10.5 / -171.9 | -0.0013 / +0.0003 | 1.018 |
| 5 | `DSD128_48` | CCIF 19 kHz + 20 kHz (1:1) | -163.0 | -166.1 | — | -152.6 | 9.5 / -199.9 | +0.0021 / +0.0023 | 1.006 |
| 5 | `DSD256_48` | SMPTE 60 Hz + 7 kHz (4:1) | -169.7 | -171.4 | -166.7 | -168.8 | 21.6 / -179.0 | -0.0013 / +0.0001 | 0.632 |
| 5 | `DSD256_48` | CCIF 19 kHz + 20 kHz (1:1) | -173.1 | -176.1 | — | -167.8 | 21.7 / -177.5 | +0.0005 / +0.0006 | 0.631 |
| 5 | `DSD512_48` | SMPTE 60 Hz + 7 kHz (4:1) | -202.5 | -204.2 | -200.6 | -202.2 | 24.3 / -211.2 | -0.0013 / +0.0000 | 0.676 |
| 5 | `DSD512_48` | CCIF 19 kHz + 20 kHz (1:1) | -206.0 | -209.0 | — | -202.2 | 24.3 / -210.3 | +0.0001 / +0.0001 | 0.678 |
| 7 | `DSD64` | SMPTE 60 Hz + 7 kHz (4:1) | -149.6 | -151.3 | -137.6 | -137.4 | 9.6 / -163.8 | -0.0012 / +0.0018 | 1.053 |
| 7 | `DSD64` | CCIF 19 kHz + 20 kHz (1:1) | -141.9 | -144.9 | — | -134.8 | 9.0 / -189.0 | +0.0136 / +0.0150 | 1.063 |
| 7 | `DSD128` | SMPTE 60 Hz + 7 kHz (4:1) | -170.6 | -172.3 | -163.7 | -162.8 | 19.8 / -177.0 | -0.0012 / +0.0005 | 0.723 |
| 7 | `DSD128` | CCIF 19 kHz + 20 kHz (1:1) | -161.8 | -164.8 | — | -161.1 | 18.3 / -192.0 | +0.0034 / +0.0038 | 0.723 |
| 7 | `DSD256` | SMPTE 60 Hz + 7 kHz (4:1) | -216.8 | -218.5 | -211.3 | -210.7 | 21.0 / -234.2 | -0.0012 / +0.0001 | 0.775 |
| 7 | `DSD256` | CCIF 19 kHz + 20 kHz (1:1) | -207.8 | -210.8 | — | -209.2 | 20.3 / -238.6 | +0.0009 / +0.0009 | 0.767 |
| 7 | `DSD512` | SMPTE 60 Hz + 7 kHz (4:1) | -239.9 | -241.5 | -234.7 | -230.1 | 26.3 / -256.4 | -0.0012 / +0.0000 | 0.521 |
| 7 | `DSD512` | CCIF 19 kHz + 20 kHz (1:1) | -229.4 | -232.4 | — | -230.7 | 23.7 / -244.5 | +0.0002 / +0.0002 | 0.523 |
| 7 | `DSD64_48` | SMPTE 60 Hz + 7 kHz (4:1) | -155.3 | -157.0 | -141.9 | -142.7 | 9.1 / -196.1 | -0.0013 / +0.0016 | 0.989 |
| 7 | `DSD64_48` | CCIF 19 kHz + 20 kHz (1:1) | -146.5 | -149.5 | — | -139.8 | 7.0 / -161.4 | +0.0115 / +0.0127 | 0.995 |
| 7 | `DSD128_48` | SMPTE 60 Hz + 7 kHz (4:1) | -176.0 | -177.7 | -168.1 | -168.8 | 19.0 / -181.5 | -0.0013 / +0.0004 | 0.724 |
| 7 | `DSD128_48` | CCIF 19 kHz + 20 kHz (1:1) | -167.1 | -170.1 | — | -166.2 | 20.0 / -198.3 | +0.0029 / +0.0032 | 0.717 |
| 7 | `DSD256_48` | SMPTE 60 Hz + 7 kHz (4:1) | -221.4 | -223.1 | -216.1 | -216.9 | 21.7 / -227.6 | -0.0013 / +0.0001 | 0.762 |
| 7 | `DSD256_48` | CCIF 19 kHz + 20 kHz (1:1) | -212.8 | -215.8 | — | -214.6 | 19.8 / -230.7 | +0.0007 / +0.0008 | 0.767 |
| 7 | `DSD512_48` | SMPTE 60 Hz + 7 kHz (4:1) | -244.9 | -246.6 | -237.2 | -236.2 | 26.3 / -247.9 | -0.0013 / +0.0000 | 0.521 |
| 7 | `DSD512_48` | CCIF 19 kHz + 20 kHz (1:1) | -234.4 | -237.4 | — | -235.4 | 24.5 / -259.8 | +0.0002 / +0.0002 | 0.522 |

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
| 5 | `DSD128_48` | -298.7 | -279.9 | -279.9 | -92.9 | -58.3 | -58.3 | -52.3 |
| 5 | `DSD256_48` | -119.2 | -79.9 | -79.9 | -111.1 | -76.3 | -76.3 | -69.8 |
| 5 | `DSD512_48` | -154.5 | -118.9 | -118.9 | -144.7 | -112.1 | -112.1 | -105.3 |
| 7 | `DSD64` | -55.6 | -34.9 | -34.8 | -49.8 | -21.0 | -21.0 | -15.1 |
| 7 | `DSD128` | -84.9 | -49.3 | -49.3 | -76.5 | -32.6 | -32.6 | -25.6 |
| 7 | `DSD256` | -141.4 | -92.9 | -92.9 | -124.5 | -77.6 | -77.6 | -71.3 |
| 7 | `DSD512` | -170.2 | -122.3 | -122.3 | -148.3 | -102.0 | -102.0 | -95.6 |
| 7 | `DSD64_48` | -61.7 | -35.3 | -35.3 | -54.9 | -21.4 | -21.4 | -15.1 |
| 7 | `DSD128_48` | -90.7 | -49.8 | -49.8 | -82.2 | -34.6 | -34.6 | -27.7 |
| 7 | `DSD256_48` | -146.7 | -99.0 | -99.0 | -130.1 | -83.5 | -83.5 | -76.4 |
| 7 | `DSD512_48` | -175.9 | -128.3 | -128.3 | -148.7 | -106.8 | -106.8 | -101.0 |

### Rate family: 44.1 kHz vs 48 kHz

Same DSD multiple, 48 kHz family minus 44.1 kHz family (the 48k family runs at an 8.8% higher bit rate, so a higher OSR).
Positive SNR/DR deltas favour 48k; "at floor" means one side is within 10 dB of the analysis floor.

| Order | DSD multiple | SNR @ 0 dBFS delta (dB) | DR (A) delta (dB) | THD @ 0 dBFS delta (dB) | Ultrasonic 20-100 kHz @ 0 dBFS delta (dB) |
|---:|---|---:|---:|---:|---:|
| 5 | DSD64 | +3.7 | at floor | -3.6 | -1.9 |
| 5 | DSD128 | +6.4 | +7.0 | -6.0 | -6.3 |
| 5 | DSD256 | +3.4 | +4.3 | -3.8 | -4.1 |
| 5 | DSD512 | at floor | +16.9 | -14.9 | -14.5 |
| 7 | DSD64 | +5.1 | +3.7 | -5.2 | -0.5 |
| 7 | DSD128 | +6.5 | +4.8 | -5.0 | -2.1 |
| 7 | DSD256 | +6.1 | +9.0 | -5.1 | -5.9 |
| 7 | DSD512 | at floor | +1.5 | -5.2 | -4.9 |
