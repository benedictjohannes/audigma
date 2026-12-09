# Safety Limiter

An optional look-ahead peak limiter at the interpolation cascade output, right before the 1-bit modulator (DSD targets) or the PCM quantizer (PCM targets). It keeps playback out of modulator overload and out of PCM overs where the headroom plan of `Design.md §4.4` cannot be proven ahead of time: broadband peaks above the per-sinusoid bounds of the EQ, crossfeed and convolution preamps, an embedder's nonlinear hook whose bound underestimates its peak, positive gain (`[gain] preamp_db`, software volume, `[input.dsd] gain_db`), `dsd_safety_margin_db = 0`, and `run` and `play`, which have no peak analysis.

It is a safety stage, not an effect: the ceiling is derived (there is no user ceiling), there is no makeup gain, every engagement is counted and reported, and while no peak reaches the ceiling it leaves the samples untouched.

This document holds the position and site, the ceilings, the detector and envelope, the channel linking, the latency, the edge behaviour, the PCM over counter, the configuration, the embedder surface and the cost. Its position in the pipeline is listed in `Design.md §3.4`, the headroom contract in `Design.md §4.4`, the configuration key in `Design.md §6`, and the status fields in [Telemetry.md](../Telemetry.md).

---

## 1. Position and site

- The stage runs per channel on the channel's worker, on the **cascade output**: after the half-band interpolation cascade and before the modulator or the quantizer. Everything that can raise the level (gain, EQ, convolution, loudness, hooks, crossfeed and the cascade's own overshoot) runs before it.
- That is exactly the signal the modulator's input limit $L$ and PCM full scale describe, so detection is exact: there is no oversampled detector and no inter-sample error to bound.
- `Design.md §1` invariant 2 holds: the gain is a PCM gain before modulation; nothing touches the signal after the modulator.
- **Why not before the cascade.** Detecting there needs an oversampled detector with a per-tier, per-phase and per-apodization error bound (decimation alone overshoots 1.1–1.4 dB on square waves), and its detector FIR costs more than a peak scan at the output. The cache cost of the output-rate delay line was measured instead (§10) and is small.
- `[gain] overload_policy` is unchanged and stays the backstop behind the limiter for DSD targets: the modulator trips on its integrator states, not on an input threshold, so the limiter catches nearly every overload, not provably all.

## 2. Ceiling

The ceiling $c$ is derived from the target; there is no key for it.

- **DSD targets:**
  $$c = \min\big(L,\; L - M + 0.01\text{ dB}\big)$$
  with $L$ the modulator's input limit (`Design.md §4.3`) and $M$ the safety margin `[gain] dsd_safety_margin_db`. The 0.01 dB is the two-pass acceptance bound (`Design.md §3.4`), so a converged two-pass `convert` with $M > 0$ never engages the limiter. The limiter never lets the signal above $L$, so with $M = 0$ a converged two-pass run with a nonlinear hook can engage by up to 0.01 dB (reported).
- $M$ applies live, so the ceiling follows a live margin change from the next dispatch on (the key stays live; no rebuild).
- **PCM targets:** exactly full scale, $c = 1.0$ (0 dBFS), with no tolerance: a 0.01 dB overshoot is a real over. The TPDF dither peak (about ±1 LSB) is not included.

## 3. Detection and envelope

The limiter works on **blocks**: one block is the $m$ output samples one cascade-input sample becomes ($m$ the cascade's rate multiplier, e.g. 256 for 44.1 kHz into DSD256, 32 for 352.8 kHz into DSD256). The envelope runs at the cascade input rate; only the peak scan and the gain run per output sample.

1. **Ratio.** Each block's absolute peak $p$ gives $r = \min(1, c/p)$, rounded down until $\text{fl}(p \cdot r) \le c$, so any sample of the block times $r$ stays at or under the ceiling in floating point.
2. **Linking.** Per block, the minimum ratio over all channels (§4).
3. **Attack.** $w[i]$ = the minimum of the linked ratios over blocks $[i - A - 1, i]$, with $A = \lceil 1\text{ ms} \cdot f_{\text{in}} \rceil$ blocks (`LIMITER_ATTACK_S`), $f_{\text{in}}$ the cascade input rate.
4. **Release.** A one-pole return towards unity, time constant 0.1 s (`LIMITER_RELEASE_S`), never above the attack target:
   $$e[i] = \min\big(w[i],\; e[i-1] + (1 - e[i-1])\,\alpha\big),\qquad \alpha = 1 - e^{-1/(0.1\text{ s}\cdot f_{\text{in}})}$$
   The release is fixed and does not adapt to the programme.
5. **Smoothing.** The block gain is the mean $g[j] = \frac{1}{A+1}\sum_{k=j}^{j+A} e[k]$, so the attack is a linear ramp over $A + 1$ blocks (about 1 ms) that completes before the peak: no gain step, no click.
6. **Gain.** The gain is interpolated linearly across each block from $g[j]$ to $g[j+1]$ at the output rate. Every term of the mean covers blocks $j - 1$ and $j$, so both ends are at most $r[j]$ and no interpolated gain on block $j$ exceeds what its peak allows.

The gain is at most 1.0 always, and the multiply runs only while it is below 1.0.

## 4. Channel linking

All channels get the same gain, so the stereo image never shifts while the limiter acts.

- Each channel publishes its block ratios; every channel reads the minimum over all channels across the exact window it applies, and runs the same deterministic envelope on it.
- A channel sees the other channels' ratios only from earlier dispatches (the dispatches end at a barrier for all channels; no extra barrier is added). The window a dispatch consumes is therefore at least one dispatch old, which sets the latency (§5).
- Dispatch sizes vary (SRC and ASRC alternate frame counts; end of stream and flushes are short). The windows are addressed by block position, not by dispatch, so the envelope stays aligned with the delayed audio whatever the sizes.

## 5. Latency

The audio is delayed by

$$D = K + A + 1 \text{ blocks} \quad (D \cdot m \text{ output samples})$$

with $K$ the largest dispatch in cascade-input frames: about 256 frames live (slightly more with SRC), 512 offline. $D$ is a whole number of cascade-input samples.

| Cascade input rate | Live (`run`, `play`) | Offline (`convert`) |
|---|---:|---:|
| 44.1 kHz (same-family PCM) | 6.85 ms | 12.65 ms |
| 352.8 kHz | 1.73 ms | 2.45 ms |

- The delay is part of the reported pipeline latency (`limiter` in `status`, `config explain`, `convert` and `play`; [Telemetry.md](../Telemetry.md)) and of the end-to-end delay the PipeWire sink reports to its sources.
- A planned stop drains it with the cascade and the other block-delayed stages, so the tail is not cut.
- `convert` discards the whole latency at the start and flushes it at the end, so the output keeps the input's length and alignment.
- Live and offline tiles differ, so their delays differ: a limited passage is not bit-identical between `run` and `convert`.
- Switching the limiter on or off rebuilds the pipeline at the current rate (a short gap), like `[eq] phase`.

## 6. Edge behaviour

- **Idle is transparent.** With no block over the ceiling the gain is exactly 1.0 and the multiply is skipped, so the limiter is a pure delay: the samples reaching the modulator or quantizer are the input samples, delayed by $D$. This holds after an engagement too: the release snaps to exactly 1.0 once $1 - e < 10^{-9}$ (about 20 time constants, ~2 s), and the smoothing is drift-free (the running sum is recomputed exactly every $A + 1$ blocks).
- **PCM targets** are therefore bit-identical to the limiter off, delayed and (in `convert`) trimmed, while it does not engage.
- **DSD targets** are not bit-identical between on and off even when it does not engage: the modulator first sees the delay line's $D \cdot m$ samples of silence, so its dither and states differ once the music starts. Level, length and alignment are the same.
- **Non-finite samples** never enter the envelope or the reported figures; the limiter keeps its state finite and passes the sample on unchanged. The modulator treats NaN as an overload, so the overload guard handles it as without the limiter.
- **Two-pass analysis.** Pass 1 measures the cascade output ahead of the limiter, so the measured peak $P$ is never flattened; pass 2 runs the limiter as configured.
- **Reset.** The limiter resets with the cascade and the modulator (a stream start, a rate switch, an idle reset): delay line zeroed, gain 1.0, linking cleared. Its cumulative figures are kept.
- **Overload policy `error`.** After a modulator overload stops the modulator, the cascade and the limiter keep advancing as before.

## 7. PCM over counter

Independent of the limiter and always on: per channel, the quantizer counts samples with $|x| > 1.0$ before dither, for every PCM format, live and offline.

- Integer formats are clamped, so each counted sample is a clipped sample.
- Float formats (`f32`, `f64`) are written verbatim, also above full scale (a float stream above 0 dBFS is legal and downstream may have headroom); the count says how many.
- `[gain] overload_policy` stays DSD-only: a PCM over is a clipped sample, and muting would be worse.
- With the limiter on, a PCM target's over count stays 0: the limited samples are at most full scale, and the count is taken before dither.

## 8. Configuration and surfaces

`[gain] limiter`, applied by rebuilding the pipeline (the authoritative table is in `Design.md §6`; the configurator's text is in `crates/audigma-settings/meta/gain.toml`):

| Key | Default | Semantics |
|---|---|---|
| `limiter` | `"off"` | `"off"`: no stage, no delay. `"on"`: limit the cascade output to the derived ceiling (§2). The same key applies to `run`, `play` and `convert`. |

- **`status`** reports `limiter` (engagements, frames limited, largest reduction, and per channel the overs it triggered), `pcm_overs` for PCM targets, and `limiter_ms` in `latency`; see [Telemetry.md](../Telemetry.md).
- **`config explain`** includes the limiter's delay in its `Latency:` line and `latency` object.
- **`convert` and `play`** print a `Limiter:` line when it is on and a `PCM Overs:` line for PCM targets, and the `Latency:` line whenever the limiter or a convolution delays the signal; their `--json` reports carry `limiter` and `pcm_overs` in the shape `status` uses (`null` when absent).
- **`audigma benchmark`** runs the limiter in its end-to-end and worker-pool stages when the key is on (the sequential baseline does not), and says so.

## 9. Layer surface for embedders

- `audigma_dsp::limiter`: the pure stage. `Limiter` (block detection, envelope, delay line, `process`, `reset`, `stats`), `LimiterConfig` (`latency_blocks`, `latency_samples`), `LinkHistory` (one channel's published ratios, shared with the other channels' threads), `LimiterStats`, and the ceilings `dsd_limiter_ceiling(L, M)` and `PCM_LIMITER_CEILING`. No I/O, no allocation after construction.
- `audigma_engine`: `TileProcessorExtras::limiter` builds the stage into the pool (a build option with latency, like `eq_phase`); `InputTileControls::dsd_safety_margin_db` carries $M$ with every dispatch, from which the pool derives the ceiling. `ChannelWorkerPool::has_limiter`, `channel_limiter_stats(ch)`, `PipelineLatency::limiter`; `OfflinePipeline::with_limiter(bool)` overrides `[gain] limiter` offline, and `OfflineReport::{limiter, pcm_over_counts}` carry the figures. `PcmQuantizer::over_counts()` is the over counter.

## 10. Cost

Measured with a standalone harness of the stage on the reference machine (AMD Ryzen AI 7 350, one channel pinned to one core, order-5 modulator, linear phase, live tile of 256 cascade-input frames), mean time per tile against the same path without the limiter, 3 rounds of 10 s each, consistent within 1 %:

| Cascade input → target | Tile budget | Off | Idle | Engaged (6 dB over) |
|---|---:|---:|---:|---:|
| 352.8 kHz → DSD256 ($m = 32$) | 726 µs | 64.4 µs | 68.0 µs (+3.6 µs, +0.5 % of the budget) | 75.1 µs (+10.7 µs, +1.5 %) |
| 352.8 kHz → DSD512 ($m = 64$) | 726 µs | 127.3 µs | 132.5 µs (+5.2 µs, +0.7 %) | 141.5 µs (+14.2 µs, +2.0 %) |
| 44.1 kHz → DSD256 ($m = 256$) | 5805 µs | 498.6 µs | 515.0 µs (+16.4 µs, +0.3 %) | 535.0 µs (+36.4 µs, +0.6 %) |
| 44.1 kHz → DSD512 ($m = 512$) | 5805 µs | 996.8 µs | 1026.8 µs (+30.0 µs, +0.5 %) | 1063.8 µs (+67.0 µs, +1.2 %) |

- Idle costs 0.23–0.44 ns per output sample per channel: the peak scan and the delay line. Engaged adds the gain multiply and, at high cascade input rates, the per-block envelope.
- There is no cache cliff: the 1.2 MB delay line of 44.1 kHz → DSD512 costs relatively less than the 312 KB one of 352.8 kHz → DSD512.
- PCM targets were not measured separately; they copy the delayed block instead of modulating it, at output rates of at most 768 kHz.
- The cost is per channel on that channel's worker. `audigma benchmark` with `[gain] limiter = "on"` measures it in the real pipeline of a configuration.
