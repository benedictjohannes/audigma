# Loudness compensation

A volume-dependent equal-loudness compensation ahead of the interpolation cascade. When the listener plays below their reference level, the ear loses bass (and, less, the top treble) relative to the mid-range; the stage gives it back in proportion to how far below the reference the volume is, following the ISO 226 equal-loudness contours. It has nothing to edit: one input (the listening level relative to a reference), one curve family, a strength and a cap. It works on every source, DSD included, and it never reduces the modulator's headroom: a dynamic preamp keeps the boost from raising the signal above where the volume already lowers it.

This document holds the curve, its realisation, the input and reference semantics, the preamp, the smoothing contract and the configuration semantics. Its position in the pipeline is listed in `Design.md §3.4`, the volume model in `Design.md §1.8`, the configuration table in `Design.md §6` (*Loudness compensation*), the volume modes' persistence in `Design.md §6.3` and the commands in `Design.md §7`. The status fields are in [Telemetry.md](../Telemetry.md). The EQ's section design and fidelity, which the stage reuses, are in [ParametricEq.md](ParametricEq.md).

---

## 1. Position and running rate

- The stage runs per channel in 64-bit float at the EQ's site (`Design.md §3.4`): at the **cascade input rate** (the *running rate*, as in [ParametricEq.md](ParametricEq.md) §1), after the user volume (software gain) and the low-rate SRC/ASRC, after the EQ chain, and before the DC blocker. The DC blocker therefore also removes any DC the bank's low end adds on DSD targets.
- Every channel gets the same gains: the compensation depends on the volume, not on the channel.
- It is **not part of the EQ chain**: it has no slot and no preset, the EQ's auto-preamp search does not include it (§6), and it does not crossfade (§7).
- With `enabled = false`, once the stage has glided out (§7), there is no stage at all and the output is bit-identical to a configuration without `[loudness]`.

## 2. The curve

### 2.1 Equal-loudness contours

The source is ISO 226:2023, *Acoustics — Normal equal-loudness-level contours* (Table 1: $\alpha_f$, $L_U$, $T_f$ at 29 frequencies from 20 Hz to 12.5 kHz, and Formula (1)). Let $L(f, P)$ be the sound pressure level of the $P$-phon contour at frequency $f$. The compensation at level offset $\ell$ (§4) is the difference between how much the ear needs at the reference loudness $P_\text{ref}$ and at the actual loudness $P$, relative to 1 kHz:

$$P = \max\big(P_\text{ref} + \ell,\; P_\text{floor}\big), \qquad B(f, \ell) = (P_\text{ref} - P) - \big(L(f, P_\text{ref}) - L(f, P)\big)$$

and then $B(f, \ell) \leftarrow B(f, \ell) - B(1\text{ kHz}, \ell)$, so that 1 kHz is exactly 0 dB. $B$ is positive where the ear loses more than at 1 kHz when the level falls from $P_\text{ref}$ to $P$.

- **Reference loudness.** $P_\text{ref} = 80$ phon. This is a design constant, not a key: a relative calibration only (§4). There is no SPL entry and no amplifier or sensitivity input.
- **Lowest contour.** $P_\text{floor} = 20$ phon, the lowest contour ISO 226 normatively defines. Below it $P$ holds, so the compensation stops growing at $\ell = P_\text{floor} - P_\text{ref} = -60$ dB.
- **Exact at any level.** The contour table ships and $B$ is evaluated from Formula (1) at the 29 frequencies for the exact $\ell$ (no table over $\ell$). Between the 29 frequencies the curve is interpolated with a monotone cubic over $\ln f$ (PCHIP); above 12.5 kHz, where the contours end, it holds its 12.5 kHz value, below 20 Hz its 20 Hz value.
- **Negative $B$: cut.** Where the ear loses less than at 1 kHz, $B < 0$ and the stage **cuts**, following the contours (no switch, no clamp at 0). That is from about 1 kHz to about 8 kHz, deepest near 4 kHz.
- **Values.** $B_\text{eff}$ in dB at full strength and the default cap, at the frequencies where it is largest and smallest:

  | $\ell$ | $B$ at 20 Hz | $B$ at 100 Hz | $B$ at 4 kHz | $B$ at 12.5 kHz and above |
  |---|---:|---:|---:|---:|
  | −10 dB | +5.3 | +3.0 | −0.4 | +1.5 |
  | −20 dB | +10.5 | +6.0 | −0.8 | +3.0 |
  | −40 dB | +20.9 | +11.8 | −1.7 | +5.7 |
  | −60 dB (floor) | +30.0 | +16.1 | −3.2 | +7.4 |

  The boost is about 0.5 dB per dB of level at 20 Hz for moderate levels.

## 3. Realisation

The curve is realised by a fixed bank of **five peaking sections** whose frequencies and $Q$s are constants and whose gains move with the target. Every section is an RBJ analog peaking prototype designed like every EQ section (the matched design and fidelity of [ParametricEq.md](ParametricEq.md) §3–§4, in the state-variable form, so that its coefficients can move without a transient).

| Section | Frequency | $Q$ |
|---|---:|---:|
| 1 | 22 Hz | 0.2635 |
| 2 | 114 Hz | 0.3929 |
| 3 | 203 Hz | 0.5666 |
| 4 | 7527 Hz | 0.3095 |
| 5 | 14 585 Hz | 0.6764 |

(The exact values are `BANK_FREQ_HZ` and `BANK_Q` in `audigma_dsp::loudness`.) Wide low-$Q$ bells reach down to DC where a low shelf could not follow the 20 Hz slope; the two upper sections shape the cut around 4 kHz and the treble.

- **Gains.** The section gains $g$ (dB) are the linearised least-squares fit of the cascade's analog magnitude to the target $B_\text{eff}$ (§5) at 31 control points, the ISO 266 third-octave centres from 20 Hz to 20 kHz (the target is held at its 12.5 kHz value for 16 kHz and 20 kHz). It is the procedure of the graphical EQ's interaction compensation ([ParametricEq.md](ParametricEq.md) §10.2): each section is linearised at its current gain (1 dB below $10^{-3}$ dB), the normal equations $B^\top B\,g = B^\top t$ are solved, and a gain outside the stage's own limits $-30\ldots+40$ dB is pinned and the others re-solved. The gains are **not rounded**: they move continuously with the volume.
- **At runtime.** The daemon solves the gains for the current $(\ell, s, \text{cap})$ itself, with fixed-size arrays and no allocation. A cold solve (a new stream, or after the compensation was zero) runs 6 iterations. While the target moves, a warm solve starts from the previous gains and runs 2 iterations, which follows a level moving by up to about 0.5 dB per solve to within 0.01 dB of a cold solve; a target step of more than 2 dB at any control point falls back to the full 6 iterations, still from the previous gains. No table is used: strength is not separable ($s\,B(\ell) \ne B(s\ell)$, by up to 1.2 dB), so $(\ell, s, \text{cap})$ cannot be tabulated on $\ell$ alone.
- **Fitted error.** The deviation of the realised response from $B_\text{eff}$ over $\ell \in [-60, 0]$ dB (every 1 dB), full procedure including the cap correction (§5), worst / RMS in dB over 20 Hz to 20 kHz:

  | Strength | no cap | cap 18 dB | cap 12 dB | cap 6 dB |
  |---|---|---|---|---|
  | 100 % | 1.13 / 0.25 | 1.35 / 0.28 | 1.29 / 0.28 | 1.66 / 0.35 |
  | 50 % | at most 0.95 / 0.16 | | | |
  | 25 % | at most 0.54 / 0.09 | | | |

  The worst deviations sit at the 20 Hz edge and at the cap's knee. The response outside the audio band (below 20 Hz, above 20 kHz) never exceeds the in-band peak by design.
- **Maximum boost.** `MAX_BOOST_DB` = 30 dB: the realised peak of the bank at full strength with no cap at the floor, 29.958 dB at about 22 Hz, rounded up to a whole dB. It is exported by the bank's generator (`tools/design/design_loudness.py`, committed as `tools/design/loudness_design.json`; `CONTRIBUTING.md` has the regeneration commands), so it cannot go stale against a re-fitted bank. With the default cap of 30 dB the realised peak at the floor is 29.7 dB.
- **Fidelity at the running rate.** The bank follows its analog prototypes as every EQ section does ([ParametricEq.md](ParametricEq.md) §4). The 14.6 kHz section sits near Nyquist at 44.1 kHz; the realised digital peak is within 0.05 dB of the analog peak used for headroom at 44.1, 48, 96 and 384 kHz.

## 4. Input: the listening level

$$\ell = v - v_\text{ref} \quad [\text{dB}]$$

with $v$ the **user volume** and $v_\text{ref}$ the reference volume, both in dB. The compensation is for $\ell < 0$; at or above the reference ($\ell \ge 0$) it is exactly zero, with **no cut above the reference**. Mute is irrelevant.

- **Only the user volume counts** (`Design.md §1.8`). Excluded, because they are calibration and not listening level: `[gain] preamp_db`, the profile headroom, `[input.dsd] gain_db`, and the EQ's auto-preamp.
- **Every volume mode.** In software mode the user volume is the digital gain; with a hardware mixer it is the mixer's setting; with `volume_control = "none"` it is the *kept* volume, which is never applied as gain (the signal stays at unity, `Design.md §1.8`) and only feeds the compensation.
- **The reference.** `reference_volume` takes a dB number or a percentage string, the syntax of `audigma set volume`.
  - A dB reference is used as given.
  - A **percentage** resolves to dB through the *same volume curve as the current volume*: the mixer range of the DAC in hardware mode, the software range ($-60$ dB at 0 %) otherwise, then $v_\text{ref}$ is subtracted from $v$. Within one setup this is consistent. The same `"70%"` is a different dB on another DAC or in another volume mode (default `"70%"` is $-8.2$ dB on the software curve and $-7.7$ dB on a $-50$ dB mixer). A dB reference is the same everywhere; `audigma config explain` reports the resolved dB (§8).
- **Relative calibration only.** The reference stands for the fixed loudness $P_\text{ref}$ (§2.1), whatever the actual playback SPL is. The compensation is right when the user chose the reference where the system sounds balanced; it does not know the amplifier gain or the headphones' sensitivity.
- **Offline.** `play` applies the stage statically from its `-v` volume ($0$ dB without it) when `[loudness]` is enabled. `convert` has no listening volume, so $\ell = 0$ and nothing runs; its report says loudness is not applied. The two-pass peak analysis of `Design.md §4.4` includes the stage in pass 1 of `play`.
- **Embedders** feed their own level instead of the daemon's volume: an Android stream volume, a DAP's hardware volume, or a listening level for an external DAC knob. The curve, the solve and the preamp are plain functions of $(\ell, s, \text{cap}, v_d)$, and the engine's per-tile controller takes the same values and applies the smoothing contract of §7.

## 5. Strength and cap

The target the bank is fitted to is

$$B_\text{eff}(f) = \min\big(s \cdot B(f, \ell),\; \text{cap}\big)$$

- **Strength** $s \in [0, 1]$ (`strength`, `"0%"` to `"100%"`) scales the whole curve in dB, the cut as well as the boost. $s = 0$ means no compensation.
- **Cap** (`max_boost_db`) clips the boost **per frequency**; it does not clip the cut. It limits the extreme end (the 20 Hz region) and leaves the rest of the curve alone.
  - Absent: the curve's own maximum, `MAX_BOOST_DB` (30 dB), which the schema and configurator show as the default. A larger value is accepted and never reached.
  - `0` means **no boost** (only the cut remains), not unlimited.
- **Cap on the realised response.** The cap clips the *target*, so the fitted response can exceed it by a fraction of a dB at the knee. The solver therefore checks the realised peak (analog magnitude over a fixed grid of 256 log-spaced frequencies from 1 Hz to 96 kHz, including below 20 Hz) and, if it exceeds the cap, lowers the target cap by the excess and fits once more from the first result. The realised peak ends within 0.15 dB of the cap (at most 0.11 dB in the fitted-error runs of §3).

## 6. Dynamic preamp

The boost must not raise the signal above where the volume already lowers it. With $b(\ell)$ the realised peak boost of the bank (§5, the maximum of the realised response in dB) and $v_d$ the volume applied digitally ahead of the stage:

$$\text{loudness\_preamp\_db} = -\max\big(0,\; b(\ell) + v_d\big)$$

- $v_d$ is the software volume in dB in software mode, and 0 when the volume is applied in hardware or not applied at all (`"none"`). The engine counts a digital volume above 0 dB as 0: a positive volume is the user's own gain and the preamp does not cancel it, only the boost beyond what an attenuating volume absorbs.
- **Software volume absorbs the boost.** With a reference at or below 0 dB the volume falls faster than the boost grows ($b$ is about $0.5\,\lvert\ell\rvert$ and at most 29.7 dB), so the preamp stays at 0 dB. **Hardware and `"none"`** modes do not lower the digital signal: the preamp tracks the boost and the output is that much quieter at low volumes. This is what the equivalent PEQ would do; the SNR change at low levels is not treated as a cost.
- **Adds to the EQ auto-preamp.** The loudness preamp is applied in the stage itself, in addition to the EQ's auto-preamp ([ParametricEq.md](ParametricEq.md) §5), which does not know about the bank. The sum is slightly conservative (the EQ's peak and the bank's need not coincide), by design.
- **Peak boost** at full strength and the default cap ($b$ in dB, from `audigma config explain`, which prints it at these levels):

  | $\ell$ | −10 dB | −20 dB | −30 dB | −40 dB |
  |---|---:|---:|---:|---:|
  | $b(\ell)$ | +5.0 | +10.0 | +15.0 | +20.1 |

  At the floor ($\ell \le -60$ dB) it is +29.7 dB. A live example: with `volume_control = "none"` and the volume at $\ell = -15.3$ dB, `status` reported a peak boost of +7.6 dB and a preamp of $-7.6$ dB.
- **The preamp leads** a rising boost (§7).
- With the preamp the stage needs no term of its own in the headroom inequality of `Design.md §4.4`.

## 7. Live changes: smoothing contract

Nothing crossfades; the stage glides.

- **$\ell$ follows the volume at the gain slew rate**, 100 dB/s (`GAIN_SLEW_DB_PER_SEC`). In software mode this is the same ramp the software gain uses; in hardware and `"none"` modes the volume is not in the software gain, so the stage slews $\ell$ itself at that rate. The section gains and the preamp are computed from the same slewed $\ell$.
  - $\ell$ is clamped to $[-60, 0]$ dB and the cap to $[0, 30]$ dB before slewing: the curve is constant beyond them, so a volume far below the floor changes nothing and the glide does not spend time travelling there. A non-finite input counts as 0 (no compensation).
  - The first tile of a stream starts at its targets.
- **`strength`, `max_boost_db`, `reference_volume` and `enabled` glide too.**
  - The cap moves at 100 dB/s and the strength at $100/30$ per second, the rate at which a full-strength boost of at most `MAX_BOOST_DB` would change by 100 dB/s (0 to 1 in 0.3 s).
  - A change of the reference is a step in the target $\ell$, so it glides at the same rate.
  - `enabled = true` is a strength glide from 0, `false` a glide to 0.
- **Dropping out.** Once the gains are exactly zero and the preamp has released, the stage is no stage at all: nothing runs and the output is bit-identical to a pipeline without it (PCM and DSD). A new start begins from silent states.
- **Smooth coefficient updates.** The bank's coefficients are blended inside every tile, from the bank at the tile's start to the bank at its end, once per sub-block of a fixed **duration** of about 0.18 ms: 8 samples at 44.1/48 kHz, 16 at 88.2/96 kHz, 32 at 176.4/192 kHz, 64 at 352.8/384 kHz. The state-variable form carries its state through a coefficient change without a transient to speak of, and every blended step is a stable section. A volume sweep follows a per-sample re-solved reference with the worst sample at least 51 dB below the test noise's rms (44.1 kHz, 256-frame tiles) and at least 67 dB below at 176.4 kHz and above; typical tiles are about 83 dB below.
- **The preamp leads a rising boost.** The bank runs one tile behind the controller that solved it, so the next tile's boost is known; the preamp reaches the attenuation for the tile's end before the boost does (a ramp linear in dB), so the modulator never sees the boost before the attenuation. A falling need is released only after a **20 ms hold**, because the low sections' memory keeps the older, louder signal for a few milliseconds (a 0 dBFS 22 Hz tone under a falling software volume otherwise overshot by 0.45 dB). A 0 dBFS multitone or peak tone under a rising or falling level, in hardware and software volume, never exceeds 1.0009 times the input peak at the stage's output (the residual is the peak grid's error, §5).
- **A rate switch or rebuild** builds the stage for the new running rate; the pipeline is drained and silent then, so the stage starts at its targets without a glide.

## 8. Configuration and live surfaces

`[loudness]`, every key `live` (the authoritative table, defaults and ranges are in `Design.md §6`; the configurator's text is in `crates/audigma-settings/meta/loudness.toml`):

| Key | Default | Semantics |
|---|---|---|
| `enabled` | `false` | Apply the compensation (opt-in: it changes the tone). |
| `reference_volume` | `"70%"` | The volume $v_\text{ref}$ at which nothing is added; a dB number (−120 to +12) or `"N%"` (§4). |
| `strength` | `"100%"` | $s$, `"0%"` to `"100%"` (§5). A bare number is rejected: it could mean a percent or a fraction. |
| `max_boost_db` | `30` (curve maximum) | The cap, $\ge 0$ (§5). |

There is one reference per configuration file: a user with several setups uses several configs or instances.

- **Live commands.** `audigma set loudness on|off` and `audigma set loudness-reference current|VOLUME`, and the tray's *Loudness* submenu, change `enabled` and `reference_volume` on the running daemon; they are applied like `config apply`, leave the state `unsaved`, and do not write the file (`Design.md §7`). `current` stores the live volume in the unit it is held in. The tray also adjusts the kept volume with `volume_control = "none"` and marks it *Volume (loudness only)*.
- **`config explain`** prints the resolved reference in dB for the volume mode (with a hardware or fallback mode and a percentage reference, an example for a $-50$ dB mixer, because the DAC's range is known only at runtime), the strength, the cap with the curve maximum, and the peak boost at $\ell = -10, -20, -30, -40$ dB. JSON output has the same under a `loudness` object (`reference_volume`, `reference_db`, `reference_db_basis`, `strength_percent`, `max_boost_db`, `curve_max_boost_db`, and `peak_boost_db` as a list of `below_reference_db` and `peak_boost_db`).
- **`status`** reports `loudness` (`enabled`, `reference_db`, `level_db`, `peak_boost_db`, `preamp_db`; absent while the stage is off and has glided out) and a `Loudness:` line; see [Telemetry.md](../Telemetry.md).

## 9. Cost

Measured with `measure_harness --mode benchmark-pipeline --loudness static|sweep` on the reference machine (AMD Ryzen AI 7 350, x86-64; one channel on one core, pinned like a DSP worker, 20 000 timed 256-frame tiles per run; the setup of [docs/benchmarks](../benchmarks/benchmark.reference.md)). `static` holds $\ell = -35$ dB; `sweep` moves $\ell$ between $-60$ and $-5$ dB every 90 tiles at the slew rate, so the controller solves and the workers blend on **every** tile: the worst case. The block time includes the loop-side controller step, reported separately.

| Run | Average block | p99 % of budget | p99.9 % of budget | Controller step avg / p99 / max |
|---|---:|---:|---:|---:|
| 44.1 kHz PCM → DSD512, no stage | 1023 µs | 19.9 | 21.7 | – |
| 44.1 kHz PCM → DSD512, static | 1033 µs | 19.3 | 21.5 | 0.2 / 0.8 / 26 µs |
| 44.1 kHz PCM → DSD512, sweep | 1106 µs | 20.7 | 23.1 | 76 / 97 / 230 µs |
| DSD64 → DSD512, no stage | 262 µs | 19.8 | 23.1 | – |
| DSD64 → DSD512, sweep with a static EQ chain | 426 µs | 32.5 | 38.6 | 73 / 92 / 316 µs |

- **Worker side.** About 10 µs per 256-sample tile at 44.1 kHz while static and about 6 µs more while blending, consistent with the EQ's per-section figure (about 5 ns per section per sample, [ParametricEq.md](ParametricEq.md) §8) for five sections. At the worst case, DSD512 from a 44.1 kHz source, the stage costs about 1.4 percentage points of the tile budget at p99.9 while the level moves.
- **Loop side.** The controller step, a warm solve plus the realised-peak search and the section design, costs about 75 µs per tile **and only while the level, strength or cap moves**; a static stage pays 0.2 µs on average. That is about 1.3 % of the 5.8 ms tile at 44.1 kHz and about 5 % of the 1.45 ms tile of a DSD64 source. It runs on the loop thread, once per tile for all channels.
- The DSD64 → DSD512 sweep run also had a static EQ chain; without a separate run of the EQ alone, its 38.6 % p99.9 cannot be split between the EQ and the loudness stage (the EQ's own full-fade figure at that case is in [ParametricEq.md](ParametricEq.md) §8).
- An embedder can budget its own platform from these per-tile figures.
