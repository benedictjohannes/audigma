# Crossfeed

A stereo crossfeed for headphones, ahead of the gain, the SRC and the EQ. Over headphones each ear hears one channel only, so a hard-panned source sits inside one ear. The stage mixes a low-passed, attenuated copy of each channel into the other, as a loudspeaker's sound reaches the far ear around the head. It has no preset and nothing to edit: a variant (two published designs), a cutoff and a feed level. It works on every source, PCM and DSD, and it never raises the level: an automatic preamp keeps the stage at or below 0 dB for any pair of sinusoids.

This document holds the structure and both variants, the parameters, the realisation and its fidelity, the preamp, the smoothing contract, the sanitising rule and the configuration semantics. Its position in the pipeline is listed in `Design.md §3.4`, the headroom contract in `Design.md §4.4`, the configuration table in `Design.md §6` (*Crossfeed*), and the commands in `Design.md §7`. The status fields are in [Telemetry.md](../Telemetry.md). The EQ's matched design, whose idea the realisation reuses for first-order paths, is in [ParametricEq.md](ParametricEq.md) §3–§4.

---

## 1. Position and running rate

- The stage runs on the **calling thread** (`audigma-loop` in the daemon, the caller of `convert` and `play`), **after input decimation and the non-finite sanitising of §7, and before the hand-off to the DSP workers**. The workers then apply the lifecycle gain, the volume and `preamp_db`, the SRC, the EQ and the rest of the chain (`Design.md §3.4`).
- Its **running rate** is the decimated input rate: the rate the SRC starts from when there is one, and otherwise the cascade input rate. That is the source rate for PCM that is not decimated, the decimated rate for DSD input and for PCM above the target tier. The stage is designed for that rate and nothing else; the pool refuses controls designed for another rate.
- **Why before the EQ.** The EQ's headphone correction belongs to the transducer, one per driver, so it must act on what each driver receives: the crossfed signal. Applied before the crossfeed, a correction would be mixed into the other channel and no longer be per driver.
- **Why on the calling thread.** The stage mixes the two channels, which the per-channel workers cannot do; the decimation moved to the same thread so that the stage can run after it (`Design.md §3.4`).
- The stage has **no latency** and is **LTI**, so the two-pass peak analysis of `Design.md §4.4` stays valid; pass 1 runs it.
- With the stage off, once any glide has ended (§6), there is no stage at all and the output is bit-identical to a configuration without `[crossfeed]`.

## 2. Structure and variants

The stage is the symmetric 2×2 matrix

$$\begin{pmatrix} L' \\ R' \end{pmatrix} = \begin{pmatrix} H_d & H_c \\ H_c & H_d \end{pmatrix} \begin{pmatrix} L \\ R \end{pmatrix}$$

with $H_d$ the direct path and $H_c$ the cross path. Both paths are first order:

$$H(s) = \frac{h_\infty\, s/\omega_p + h_0}{1 + s/\omega_p}$$

The cross path is a low-pass ($h_\infty = 0$); the direct path is a shelf rising from $h_0 < 1$ to $h_\infty = 1$, which gives back the low-frequency level the cross path took from it. A variant chooses how the two pairs $(h_0, \omega_p)$ follow from the cutoff $f_c$ (the cross path's pole) and the feed level $F$.

Both variants define $F$ alike, the direct-to-cross level ratio at low frequencies: $F = 20 \log_{10}\big(H_d(0)/H_c(0)\big)$. A larger $F$ is a weaker crossfeed.

### 2.1 Bauer (`variant = "bauer"`)

The filter of libbs2b (Boris Mikhaylov's "Bauer stereophonic-to-binaural"), which models Siegfried Linkwitz's 1971 headphone circuit, itself a refinement of Benjamin Bauer's 1961 network. With $F$ in dB:

$$GB_\text{lo} = -\tfrac56 F - 3, \qquad GB_\text{hi} = \tfrac16 F - 3, \qquad G_\text{lo} = 10^{GB_\text{lo}/20}, \qquad G_\text{hi} = 1 - 10^{GB_\text{hi}/20}$$

- Cross path: $H_c = G_\text{lo} / (1 + s/\omega_c)$.
- Direct path: $H_d = \big((1 - G_\text{hi}) + s/\omega_h\big) / (1 + s/\omega_h)$ with its own pole $f_h = f_c \cdot 2^{(GB_\text{lo} - 20 \log_{10} G_\text{hi}) / 12}$.
- libbs2b also scales both paths by $1/(1 - G_\text{hi} + G_\text{lo})$ "against overloading". That scale is not part of the shape here: the preamp of §5 supplies it, and finds the same value for Bauer (the peak is at DC).

The published presets are plain Bauer-structure values: libbs2b's default 700 Hz / 4.5 dB, Chu Moy's 1998 revision 700 Hz / 6 dB (`CrossfeedParams::CHU_MOY`), and libbs2b's "Jan Meier" preset 650 Hz / 9.5 dB (`CrossfeedParams::JAN_MEIER_BS2B`).

### 2.2 Meier (`variant = "meier"`)

Jan Meier's "natural crossfeed" network (Meier Audio Corda; HeadWize, 1999):

$$H_c = \frac{a}{1 + s/\omega_c}, \qquad H_d = 1 - H_c, \qquad a = \frac{1}{1 + 10^{F/20}}$$

The network is a resistive bridge, so $H_d + H_c = 1$ at every frequency, in magnitude and phase: a mono signal passes unchanged and there is no comb filtering, which is the design's point. Both paths share one pole. The published component values (1 kΩ, 470 nF, 2.2 kΩ) give $f_c$ = 650 Hz and $F$ = 10.1 dB.

This is **not** libbs2b's "Jan Meier" preset: that is the Bauer structure at 650 Hz / 9.5 dB and only borrows the numbers.

## 3. Parameters

| Parameter | Range | Bauer default | Meier default |
|---|---|---:|---:|
| `cutoff_hz` $f_c$ | 300 to 2000 Hz | 700 | 650 |
| `feed_db` $F$ | 1 to 15 dB | 4.5 | 10 |

- The ranges are libbs2b's (`BS2B_MINFCUT`/`MAXFCUT`, `BS2B_MINFEED`/`MAXFEED`); NaN and infinities are out of range.
- The defaults are per variant: a key left unset takes the variant's default, so switching the variant moves unset values with it. Meier's default rounds the published circuit (646.5 Hz, 10.1 dB) to 650 Hz / 10 dB.
- Lower $f_c$ confines the crossfeed to the bass; higher $f_c$ reaches into the mid-range. Lower $F$ mixes in more of the opposite channel.

## 4. Realisation and fidelity

Each path is realised as a trapezoidal (TPT) one-pole low-pass with unity DC gain, mixed with its input: $y = m_0 x + m_1\,\text{lp}(x)$, in 64-bit float, per path per channel (four integrators for the stereo pair).

**Fidelity target.** As the EQ, each realised path reproduces its *analog prototype's* magnitude at every running rate, so the same setting sounds the same on a 44.1 kHz and a 352.8 kHz stream. The first-order counterpart of the EQ's matched design ([ParametricEq.md](ParametricEq.md) §3–§4):

- The **pole** is the analog pole mapped by $z = e^{sT}$ (exact position): $g = \tanh(\pi f_p / f_s)$ in the TPT form.
- The **zero** is chosen so that the gain at DC and the magnitude at Nyquist equal the prototype's (the endpoint matching of Vicanek's matched filters, for one pole): $m_0$ = the prototype's magnitude at Nyquist, $m_1 = h_0 - m_0$.
- For **Meier** the direct path's Nyquist magnitude is $1 - |H_c(\text{Nyq})|$, so the realised $H_d + H_c = 1$ holds exactly, not only in magnitude.

**Error against the prototype** (tested at 44.1, 96 and 352.8 kHz for the four named presets, preamp excluded): $|H_d|$ within 0.12 dB everywhere; $|H_c|$ within 0.05 dB up to 2 kHz and, in its stopband above 5 kHz (more than 25 dB down), within 1 dB near Nyquist. The realised Meier mid path is exactly flat (the preamp's gain, to $10^{-12}$).

The minimum running rate is 8 kHz (the EQ's, `CROSSFEED_MIN_RATE_HZ`); below it the stage is refused (§8).

## 5. Headroom

The stage must not add level at any frequency. The preamp folds $-\max(0, \text{peak})$ into both paths, with

$$\text{peak} = \max_f 20\log_{10}\big(|H_d(f)| + |H_c(f)|\big)$$

of the **realised** sections from DC to Nyquist, preamp excluded.

- **Why this norm.** $|H_d| + |H_c|$ is the exact worst case on one output channel for two sinusoids each at full scale with any inter-channel phase (the sup-norm of the matrix row). The 2-norm of the matrix, $\max_f \max(|H_d + H_c|, |H_d - H_c|)$ (mid/side gains; the matrix is circulant), is smaller whenever $H_d$ and $H_c$ are not in phase, but it bounds the energy, not the peak. For Bauer the two norms agree (the DC gain $1 - G_\text{hi} + G_\text{lo}$); for Meier the 2-norm is exactly 1 and the per-channel norm peaks near 1 kHz.
- **Preamp values** (peak of the analog prototype; the realised value is within 0.05 dB of it, and at 44.1 kHz the Meier realised preamp is −0.51 dB):

  | Setting | Preamp |
  |---|---:|
  | Bauer default, 700 Hz / 4.5 dB (libbs2b's own gain) | −1.81 dB |
  | Chu Moy, 700 Hz / 6 dB | −1.53 dB |
  | libbs2b "Jan Meier", 650 Hz / 9.5 dB | −1.09 dB |
  | Meier, 650 Hz / 10 dB | −0.56 dB |

- **Search.** The peak is the maximum over DC and 192 log-spaced frequencies from 1 Hz to Nyquist, refined by a golden-section search around the best point (40 iterations; both paths are first order, so the sum has one maximum in that bracket). About 240 response evaluations, a few microseconds at any rate, no allocation.
- With the preamp the stage needs no term of its own in the headroom inequality of `Design.md §4.4`.
- The preamp is in addition to the EQ's auto-preamp ([ParametricEq.md](ParametricEq.md) §5), which does not know about the stage: the sum is slightly conservative by design (the two peaks need not coincide).

## 6. Live changes: smoothing contract

Nothing crossfades; the stage glides.

- **Glide.** A changed target (`enabled`, `variant`, `cutoff_hz`, `feed_db`, `audigma set crossfeed`, the tray) glides from the current design to the new one over **20 ms** (`CROSSFEED_GLIDE_SECS`, the EQ's fade length), whatever changed: cutoff, feed level or variant.
  - Both designs are first-order pairs of the same form, so a linear blend of their pole and mixing coefficients (`Crossfeed::lerp`, before any preamp) is a stable, valid design at every point.
  - **The preamp is exact per blend.** A blend is not the response of a blended parameter set, so the preamp is the realised peak of that blend (§5), not a blend of the two end preambs (which would leave the peak up to 0.1 dB high across the extreme corners).
  - The blend is stepped once per sub-block of a fixed duration, **32 samples at 44.1 kHz (0.73 ms) at every rate** (scaled with the rate, at least 16 samples), at the midpoint of the sub-block's position in the dispatch; a 20 ms glide has about 28 steps. The staircase against a per-sample blend is −50 dB re the signal's rms on full-band noise, for the widest glide the parameters allow (corner to corner across both variants).
  - A retarget in mid-glide starts from the blend reached so far.
- **On and off go through the bypass.** Switching on glides from the bypass (direct path unity, no cross path); switching off glides to it. Once the glide has ended with the stage off, nothing runs, its state is zeroed and the output is bit-identical (§7). A glide started from the bypass with zero state is exact: the cross path has weight 0 at its start.
- **Headroom while gliding.** The stage never adds level at any steady blend. The **measured** transient above 0 dB, the staircase plus the start-up of the integrators, is at most **+0.05 dB per channel** for full-scale tones (30 Hz to 9 kHz, in phase and anti-phase, Bauer ↔ Meier and the extreme corners). That is covered by the default safety margin of `Design.md §4.4` (0.25 dB on DSD targets); with the margin at 0 (and on PCM targets, which have none) the overload policy is the backstop.
- **A new stream** (first tile, rate switch, rebuild, offline conversion) starts at its target without a glide: the pipeline is silent or the stage static then.

## 7. Edge behaviour

- **Sanitising.** While the stage runs, every non-finite sample (NaN, infinity) of **both** channels is replaced by 0 before the mix. Decimation is per channel, so a bad sample cannot cross channels before the stage, but the crossfeed mixes channels and keeps recursive state: one bad sample would reach the other channel and stay in the integrators. The lifecycle's silence discards non-finite input only later, and a preserving or multiplying gain not at all, so this is the one place that protects the state. While the stage does not run nothing is touched, and non-finite input behaves as it always did.
- **Stereo only.** `[input] channels` other than 2 is a validation error while `[crossfeed] enabled` (key `crossfeed.enabled`: *crossfeed needs stereo input; [input] channels is N*); the section may stay present with `enabled = false`. The pool refuses controls for any other channel count. Offline is always stereo.
- **Bypass is bit-identical.** Off (after the glide), the stage is skipped entirely and its integrators stay zero; the output equals a configuration without `[crossfeed]`.
- **No latency, LTI.** The paths are IIR with no look-ahead; the two-pass analysis of `convert` includes the stage in pass 1, so its (at most 0 dB) preamp is seen by the calibrated gain.
- **Offline.** `convert` and `play` apply the stage statically from the configuration (§8); a glide never happens offline.

## 8. Configuration and surfaces

`[crossfeed]`, every key `live` (the authoritative table is in `Design.md §6`; the configurator's text is in `crates/audigma-settings/meta/crossfeed.toml`):

| Key | Default | Semantics |
|---|---|---|
| `enabled` | `false` | Apply the crossfeed (opt-in: it changes the sound stage). |
| `variant` | `"bauer"` | `"bauer"` or `"meier"` (§2). |
| `cutoff_hz` | variant default (700 / 650) | Cutoff of the cross path, 300 to 2000 Hz (§3). |
| `feed_db` | variant default (4.5 / 10) | Feed level, 1 to 15 dB (§3). |

An absent `cutoff_hz` or `feed_db` follows the variant; the apply walk compares them as written, so a change of the variant is one change.

- **Live commands.** `audigma set crossfeed off|on|bauer|meier` and the tray's *Crossfeed* submenu (a radio of *Off*, *Bauer*, *Meier*, labelled `Crossfeed (off)`, `Crossfeed (Bauer)` or `Crossfeed (Meier)`) change `enabled`, and with `bauer` or `meier` the `variant`, on the running daemon; `on` keeps the configured variant. They are applied like `config apply`, leave the state `unsaved` and do not write the file (`Design.md §7`). Cutoff and feed are not touched by them.
- **Offline.** `convert` and `play` take `--crossfeed off|on|bauer|meier`, overriding `[crossfeed]` for the run (same meaning as `set crossfeed`; the cutoff and feed of the configuration stay). The stage needs a decimated input rate of at least 8 kHz and two channels; a lower rate is an error naming the rate.
- **`config explain`** prints a `Crossfeed:` line, `off` or the variant, the resolved cutoff and feed (each marked `(default)` when the variant supplies it) and the realised preamp at the running rate; with a rate below 8 kHz it says so instead of a preamp. JSON output has the same under `crossfeed` (`{"enabled": false}` when off; otherwise `enabled`, `variant`, `cutoff_hz`, `cutoff_is_default`, `feed_db`, `feed_is_default`, `running_rate_hz`, `preamp_db`). `convert` prints the line (stderr, in the human report) when the stage is on and its `--json` report carries the same object under `crossfeed`; `play` prints the line in its banner when the stage is on.
- **`status`** reports `crossfeed` (absent while the stage is off and has glided out) and a `Crossfeed:` line; see [Telemetry.md](../Telemetry.md).

## 9. Layer surface for embedders

- `audigma_dsp::crossfeed`: pure, config-free design maths with plain values. `CrossfeedParams` (variant, cutoff, feed; validation, per-variant defaults), `Crossfeed::shape` / `realise` / `auto_preamp` / `lerp` / `peak_gain_db`, the realised `response`, and `Crossfeed::process` over a `CrossfeedState` for two in-place channel slices; `Crossfeed::BYPASS` is the stage off. No I/O, no allocation on the per-update path.
- `audigma_engine`: `CrossfeedSlew` (the per-tile controller: target in, glide state out) and `CrossfeedControls` (what one dispatch runs: a static design or a glide, plus the rate), handed to the pool with the other tile controls; `TileProcessor::crossfeed_rate()` is the rate to design at.
- `OfflinePipeline::with_crossfeed(params)` is the offline entry: static, validated, refused below the minimum rate.

An embedder that drives the converter itself calls `CrossfeedSlew::next` once per tile, as the daemon does, beside the other slews; the pool runs the stage on the caller's thread after its input decimation.

## 10. Cost

Measured with `measure_harness --mode benchmark-decimation --crossfeed static|glide` on the reference machine (AMD Ryzen AI 7 350, x86-64; the setup of [docs/benchmarks](../benchmarks/benchmark.reference.md)), per unit:

- **Static:** about **1.4 µs** per 256-frame stereo tile, at any rate (two one-pole paths per channel per sample, plus the sanitising pass).
- **During a glide:** about **9 µs per blend**, one blend per 0.73 ms of audio (the peak search of §5 plus the blend), only while a glide runs (a 20 ms glide has about 28 blends).
- The stage runs on the loop thread, once per tile for both channels, so its cost adds to the loop's work, not to the workers'. An embedder can budget its own platform from these per-unit figures.
