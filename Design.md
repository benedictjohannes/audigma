# audigma — Technical Specification

`audigma` is an open-source Rust audio engine, CLI, and Linux audio service for high-precision PCM resampling and PCM-to-1-bit Delta-Sigma Modulation (DSD), with headroom-safe pre-modulator correction (parametric EQ). Inspired by foobar2000's `foo_dsd_processor`, it integrates with PipeWire and ALSA so Linux desktop applications and dedicated music players (such as MPD) can output high-rate PCM (back into PipeWire or directly to ALSA) or 1-bit DSD (Native or DoP via exclusive ALSA) without manual device switching.

This file describes audio behavior, formulas and configuration. Backend-specific behavior is in [docs/backends/PipeWire.md](docs/backends/PipeWire.md) and [docs/backends/ALSA.md](docs/backends/ALSA.md), the internals of optional processing stages in `docs/processing/` ([ParametricEq.md](docs/processing/ParametricEq.md)), `status` and log events in [docs/Telemetry.md](docs/Telemetry.md), and planned features in [docs/Roadmap.md](docs/Roadmap.md).

---

## 1. Core Invariants

1. **Rate domains:**
   - PCM sample rates (e.g. `44_100`), DSD bit rates per channel (e.g. `11_289_600` for DSD256) and transport frame rates (e.g. `176_400` for DoP64 frames, `88_200` for ALSA `DSD_U32` frames) are distinct quantities, converted only explicitly (§5.1).
   - PipeWire's SPA `audio/dsd` format expresses rate in **bytes per second per channel** ($f_{\text{bit}} / 8$, e.g. `1_411_200` for DSD256), with separate bit-order and signed byte-interleave fields [1].
   - 44.1 kHz-family DSD (`DSD64 = 2.8224 MHz`) and 48 kHz-family DSD (`DSD64/48 = 3.072 MHz`) are kept apart; a DAC that supports conventional DSD256 is never assumed to accept 48 kHz-family DSD rates.

2. **Never Touch Packed DSD/DoP as PCM:**
   - All volume adjustments, `preamp_db` attenuation, headroom scaling, channel mixing, and fade ramps occur in floating-point PCM **before** the 1-bit modulator.
   - Once modulated into 1-bit DSD or packed into DoP frames, samples never pass through PCM gain, crossfaders, limiters, or sample-rate converters.

3. **DSD Silence is Never `0x00`:**
   - In 1-bit DSD, all-zero bytes (`0x00`) represent full-scale negative DC, which causes loud analog pops on start/stop.
   - Planned transitions (stop, mute, rate change) ramp PCM to zero before modulation, wait for the filter group delay to drain, and then emit a balanced DSD idle pattern (`0x69`) while keeping DoP `0x05`/`0xFA` markers alternating.

4. **Output Paths & Device Ownership:**
   - **High-rate PCM (`[target] format = "pcm"`)** either returns into the **PipeWire graph** (`[output] backend = "pipewire"`; PipeWire keeps the DAC under a single shared clock, see [PipeWire.md](docs/backends/PipeWire.md) for how the graph rate is requested) or drives an **exclusive ALSA endpoint** (`[output] backend = "alsa"`, e.g. `705.6/768 kHz` `s32le` with TPDF dither for NOS modes).
   - **DSD (`[target] format = "dsd"`)** always drives an **exclusive ALSA endpoint** (`[output] backend = "alsa"`, `transport = "native" | "dop"`). Normal PipeWire PCM links cannot carry DoP safely because software volume or resampling corrupts the `0x05`/`0xFA` marker bits.
   - Taking an ALSA DAC exclusively does not require reconfiguring the desktop sound server: by default (`[output] reserve_device = true`) audigma acquires the device through D-Bus device reservation and releases it on stop ([ALSA.md](docs/backends/ALSA.md)).

5. **Clock Domains & Low-Rate Baseband ASRC:**
   - **ASRC corrects a rate difference between two independent clocks, nothing else.** Every input has a clock: *demand-driven* (the producer is paced by audigma's consumption, so it shares the output clock) or *free-running* (the producer runs on its own clock). The PipeWire virtual sink is demand-driven ([PipeWire.md](docs/backends/PipeWire.md)): the producer follows the DAC by construction and the queue is held by backpressure.
   - **Mode per stream (`[resampler] drift_correction = "auto" | "on" | "off"`):** `off` → no ASRC. `auto` → *correct* for a free-running input with `[output] backend = "alsa"` (the DAC clock is master), otherwise off. `on` → *correct* for a free-running input; for a demand-driven input *observe*: the drift estimator runs and is reported, 0 ppm is applied and the audio path is the normal one. Applying an estimate to a demand-driven producer is circular (the producer echoes the applied ratio) and is never done. `on` with PipeWire output emits a validation warning (the output stream is rate-matched by the graph).
   - **Ratio factorisation (*correct*):** the hardware DAC is the master clock and the total conversion ratio is
     $$R_{\text{total}}(t) = R_{\text{asrc}}(t) \times R_{\text{rational}} \times 2^K$$
   - The continuously variable fractional-phase stage ($R_{\text{asrc}}(t)$) **always executes at the low baseband/intermediate PCM rate ($1\times$ or $2\times$)** *before* the fixed-coefficient $2\times$ half-band FIR cascade—never at the final MHz DSD bit rate, and never by dropping/duplicating DSD bits.
   - **Drift estimator plus fill trim:** the queue obeys $\dot{f} = D - c$ (fill $f$ in seconds of input, true clock offset $D$, applied correction $c$), so $D = \dot{f} + \bar{c}$ is measured feed-forward, independent of any setpoint: fill and applied correction are averaged into 0.5 s blocks and a least-squares slope over the last 64 blocks (32 s) gives $\dot{f}$. Fill samples from the first 2 s after a stream start or idle exit are ignored (warm-up), so the estimate is valid 10 s in. A free-running input reports its fill continuously (queued frames plus producer progress since the last chunk at the nominal rate, capped at one chunk). A proportional trim with no integrator (5 ppm/ms beyond a ±5 ms dead band, ≤ ±100 ppm) returns the fill to the level latched at stream start. The applied correction moves towards `estimate + trim` at ≤ 10 ppm/s and is clamped to `[resampler] max_clock_drift_ppm` (default `500`).
   - **Rails & recovery:** a fill below 10 ms or above max(250 ms, 2 × setpoint) is acted on only after a 50 ms debounce (an end-of-stream drain does not move the correction); a confirmed rail counts a starvation/overrun fault, applies the full correction in the restoring direction and clears the estimator window. Rails are not checked during the 2 s warm-up. Each stream (and each rate switch) starts a fresh controller; on idle entry the warm-up restarts and the window, trim, setpoint and rails reset while the estimate is kept.

6. **DSD Ingestion & Bounded Decimation Remodulation:**
   - A DSD input (SPA `audio/dsd`, Sony `.dsf` file, or auto-detected DoP) is always remodulated, also when its bit rate equals the target DSD rate:
     $$\text{DSD}_{\text{in}} \xrightarrow{\text{decimate}} \text{PCM}_{\text{intermediate}} \xrightarrow{\text{gain / ASRC / EQ}} \text{PCM}_{\text{intermediate}} \xrightarrow{2^K \text{ FIR cascade}} \text{DSM} \xrightarrow{} \text{DSD}_{\text{out}}$$
   - There is no bit-exact passthrough. A copied stream could not carry the profile headroom $L - M$ (§4.4) or `[input.dsd] gain_db`, so it would play at a different level from the remodulated path, with a step wherever the two meet (e.g. reaching $0\text{ dB}$ volume).
   - **Intermediate Rate Formula:**
     $$\text{Rate}_{\text{intermediate}} = \min\Big(\text{Rate}_{\text{in\_useful}},\; \text{Rate}_{\text{out\_useful}},\; \text{max\_intermediate\_rate\_hz}\Big)$$
     Defaulting to $352.8\text{ kHz}$ ($8\times 44.1\text{k}$) / $384\text{ kHz}$ ($8\times 48\text{k}$) for reference tier, and $176.4\text{ kHz}$ for DSD64 or low-power profiles.
   - **DSD Decimation Level (`[input.dsd] gain_db`):** Unpacking DSD bits $\pm 1.0$ through the unity-gain half-band decimation cascade maps a $100\%$ modulation stream to $0\text{ dBFS}$ PCM, the same level direct DSD playback (e.g. MPD to a DAC) uses. Audigma therefore applies no level alignment by default: `[input.dsd] gain_db` defaults to `0.0` and exists only to deliberately boost or attenuate DSD relative to PCM. The Scarlet Book $0\text{ dB}$ SACD reference (50% modulation) peaks around $-6\text{ dBFS}$ at this default.
   - **Remodulation headroom:** a DSD source is itself a modulator output, so its level is bounded by that modulator's stability (SACD peaks at about $-3\text{ dBFS}$; audigma's own hottest modulator is stable to $-1.75\text{ dBFS}$, §4.3), but its shaped ultrasonic noise survives decimation and raises the decimated peak above the tone (up to about $2\text{ dB}$ at DSD64/128). Measured, no such source overloads the modulator at $L - M$ (`docs/measurements/remodulation.md`). Synthetic $100\%$-modulation streams can: decimation overshoots $0\text{ dBFS}$ at their transitions (a $100\%$ square wave by $1.1$–$1.4\text{ dB}$), which $M$ does not cover; they are handled by the overload policy (§4.4), not by extra default headroom.

7. **Device Loss Never Ends the Process:**
   - USB DAC disconnects, power-cycles, or undocking never make the daemon crash or exit abruptly (unless explicitly configured to fail fast with `device_wait_ms = 0`, and then only with `device_wait_expiry = "exit"`).
   - The **process lifecycle** (`[output] device_wait_ms`, default `-1` = wait indefinitely for the device) is decoupled from the **input sink lifecycle** (`[output] keep_audio_sink_ms`, default `5000` ms grace period).
   - While waiting for the device within the `keep_audio_sink_ms` window, the input sink keeps accepting audio and discards it at the nominal stream clock, so playing applications do not stall while the DAC settles or reconnects.
   - The output device is the ALSA `output.device`, or, with `output.backend = "pipewire"`, the sink named by `output.target_node`; both follow the same wait rules. A PipeWire output without `target_node` plays into the default sink and has nothing to wait for. How loss and arrival are detected is backend-specific ([ALSA.md](docs/backends/ALSA.md), [PipeWire.md](docs/backends/PipeWire.md)); the transition sequence is in §4.5.

8. **Unified Volume Control:**
   - Controlled by `[output] volume_control = "hardware-software-fallback" | "software" | "hardware" | "none"` (default: `"hardware-software-fallback"`).
   - **`"hardware-software-fallback"` (Default):** uses the DAC's hardware mixer when one exists ([ALSA.md](docs/backends/ALSA.md)), keeping the digital stream at full scale ($0\text{ dBFS}$). Without a mixer, or for PipeWire/file output, falls back to pre-modulator floating-point PCM software attenuation.
   - **`"software"`:** Strictly scales linear floating-point PCM before the FIR cascade and DSM loop. Universally compatible across all DACs; preserves 1-bit DSD and DoP marker integrity.
   - **`"hardware"`:** Exclusively uses the DAC's hardware mixer; logs an error/warning and refuses digital scaling if the device lacks a mixer.
   - **`"none"`:** Unity-gain line-out: the signal is bit-exact at $0\text{ dB}$ and the volume is never applied as gain (no PCM scaling, no mixer). The volume is still kept, adjustable (IPC, tray) and persisted; it only drives loudness compensation (§6), and it is not synchronised with desktop sliders.
   - **audigma owns the user volume.** Desktop volume sliders and mute act on the virtual sink and are synchronised both ways with the daemon's volume (IPC, tray, persisted state); see [PipeWire.md](docs/backends/PipeWire.md). With `volume_control = "none"` nothing is synchronised.

---

## 2. Code Map

*Portable* crates have no OS or audio-library dependency; *OS-specific* code is where another platform would add its backend.

- `crates/`: the Rust workspace, layered without cycles.
  - `audigma-dsp` — *portable*. Pure audio maths: rate domains, filter and modulator coefficient tables (`tables.rs`, generated by `tools/design/export_tables.py`), FIR/ASRC, CRFB modulators, dither, DC blocker, subnormal flushing.
  - `audigma-format` — *portable*. Containers (WAV, FLAC, DSF; DSDIFF read-only) and bit-packers (`DSD_U32`, DoP words).
  - `audigma-settings` — *portable*. The Schema v1 configuration, validation, `config explain` resolution, and the per-key metadata catalog (`meta/*.toml`) the configurator displays.
  - `audigma-log` — *portable*. Structured logging, real-time-safe event queue, event names.
  - `audigma-engine` — *portable*. Pipeline planning, real-time queues, ASRC drift controller, lifecycle, worker pool, CPU placement resolution, and the abstract input/output traits backends implement.
  - `audigma-io` — *OS-specific*. Concrete backends (ALSA, PipeWire, D-Bus device reservation, file, stdio), device probing, CPU topology reading, thread scheduling, and the worker pool's blocking wake-up (Linux futex). On non-Linux platforms topology discovery reports nothing, threads stay unpinned at normal priority, and blocked workers poll instead of sleeping.
  - `audigma-configurator` — *portable core* (draft, guided setup, assists, config writer) with two frontends: a terminal UI and a one-shot localhost web UI.
    - `web/` — the web frontend (TypeScript); its schema types are generated from the Rust types.
  - `audigma` — the CLI package and `audigma` binary: subcommands, control socket (platform code isolated in `ipc/platform.rs`), runtime placement wiring, *Linux-only* system tray.
  - `audigma-measurements` — *dev-only, not shipped*. Harness that drives the production DSP types for `tools/measure` and `tools/benchmark`.
- `tools/`: Python tooling.
  - `design/` — offline filter and NTF coefficient synthesis, table export.
  - `measure/` — spectral verification and report generator (§8).
  - `benchmark/` — real-time throughput and deadline benchmark and report generator.
- `docs/`
  - `backends/` — PipeWire and ALSA behavior and interfaces.
  - `measurements/` — generated spectral verification reports.
  - `benchmarks/` — benchmark reports and reference baselines.
  - `hardware-references/` — notes on DACs audigma is tested and listened on.

---

## 3. Execution Modes, Rate Policies & Output Paths

### 3.1 Two Execution Modes

1. **Live Streaming Daemon (`audigma run`):**
   - Bridges a live `[input]` (the PipeWire virtual sink) through the real-time DSP pipeline to a live `[output]` (PipeWire node or exclusive ALSA device).
   - Desktop applications (browsers, YouTube Music) and dedicated players (MPD) play through the same pipeline without `Device or resource busy` lockouts.

2. **Offline File / Stream Converter (`audigma convert`):**
   - Reads a file (`WAV`/`FLAC`/`DSF`/`DFF`) or `stdin` (`raw`), runs the DSP without hardware clock tracking, and writes `.dsf`, high-rate `.wav`/`.flac`, or raw DoP/PCM to `stdout`. `audigma play` reads the same file formats. A `.dsf` or `.dff` input (chosen by extension, case-insensitive) must be stereo.
   - Supports deterministic seeding, two-pass true-peak headroom analysis, and exact sample-count duration trimming.

### 3.2 Clock Family Policies (`[target] rate_family`) & Rate Switching

Output clock switching is controlled purely by `[target] rate_family`:

1. **`rate_family = "44100"` or `"48000"` (Zero-Relock / Pinned Clock Policy):**
   - Keeps the DAC hardware clock permanently locked at that family (e.g. `11.2896 MHz` for `dsd256` under `"44100"`, or `12.288 MHz` under `"48000"`; for PCM, locked to `pcm_rate_hz`).
   - Any input rate from the other clock family is bridged into that single target clock via polyphase rational SRC + $2\times$ FIR cascade.
   - Ideal for general desktop listening to eliminate DAC relay clicks or relock delays when switching between browser, Spotify, and videos.

2. **`rate_family = "source"` (Family-Preserving Dynamic Policy - Default):**
   - Switches the output rate between its `44.1 kHz`-family target (e.g. `705.6 kHz` / `DSD256-44.1`) and `48 kHz`-family target (e.g. `768 kHz` / `DSD256-48`) whenever the input stream changes rate family.
   - For DSD targets, symbolic `dsd_rate = "dsd256"` resolves to `11.2896 MHz` for 44.1 kHz-family inputs and `12.288 MHz` for 48 kHz-family inputs.
   - For PCM targets, `pcm_rate_hz` matches the oversampling tier (e.g. `768000` for 48k matches to `705600` for 44.1k).
   - Avoids cross-family rational SRC, so upsampling uses pure $2^K$ half-band FIR stages (plus low-rate ASRC drift tracking when driving an independent ALSA clock).

3. **Live rate switching (`[input] rate_mode = "dynamic"`):** the virtual sink accepts any rate in `[input] allowed_rates` ([PipeWire.md](docs/backends/PipeWire.md)). When an application starts playback in a different input format (another PCM rate, PCM↔DSD, or another DSD bit rate, even one that decimates to the current intermediate rate), the daemon mutes, drains the filter tails, rebuilds the pipeline for the new format and resumes, without restarting the process. Audio of the old format never reaches the reconfigured output.

### 3.3 Three Supported Live Output Paths

| Live Output Path | `[output]` Config | `[target]` Config | Clock Domain & Device Ownership |
|---|---|---|---|
| **1. PipeWire High-Rate PCM Upsampler** | `backend = "pipewire"`<br>`target_node = "alsa_output..."` | `format = "pcm"` (stream is always `f32`) | **PipeWire-rate-matched output** (no ASRC); PipeWire retains ownership of the DAC. |
| **2. Direct Exclusive ALSA PCM (NOS / High-Rate)** | `backend = "alsa"`<br>`device = "hw:CARD=K17,DEV=0"` | `format = "pcm"`<br>`sample_format = "s32le"` + `dither = "tpdf"` | DAC is master clock. With the demand-driven PipeWire sink no ASRC (`auto` → off); a free-running input gets drift-correcting ASRC (`auto` → *correct*). `audigma` owns the ALSA DAC exclusively. |
| **3. Direct Exclusive ALSA DSD (Native / DoP)** | `backend = "alsa"`<br>`device = "hw:CARD=K17,DEV=0"`<br>`transport = "native" \| "dop"` | `format = "dsd"`<br>`dsd_rate = "dsd256"` | DAC is master clock. With the demand-driven PipeWire sink no ASRC (`auto` → off); a free-running input gets drift-correcting ASRC (`auto` → *correct*). `audigma` owns the ALSA DAC exclusively. |

### 3.4 Pipeline Stages & Threading

Every active pipeline executes the following ordered stages:

```text
decode / unpack / DSD decimation + PCM decimation above the target tier (on the calling thread: `audigma-loop` in the daemon, hand-off to the workers follows)
  → crossfeed (`[crossfeed]`, stereo only, at the decimated input rate, auto-preamp; optional; calling thread)
  → external S1 frame hook (embedder-only, all channels at the decimated input rate; optional; calling thread)
  → channel validation & ordering (explicit channel_positions, order strictly preserved)
  → volume control (software PCM scale if active) + preamp_db + profile headroom gain (f64 PCM)
  → low-rate adaptive/rational polyphase SRC (R_asrc × R_rational)
  → parametric EQ (`[eq]`, per channel at the cascade input rate, auto-preamp; optional)
  → FIR convolution (`[convolution]`, per channel at the cascade input rate, auto-preamp, latency $B$ + lead; optional)
  → external S2 channel hook (embedder-only, per channel at the cascade input rate; optional)
  → loudness compensation (`[loudness]`, same site and rate, dynamic preamp; optional)
  → DC blocker (first-order 1 Hz high-pass; DSD targets only)
  → staged 2× half-band FIR interpolation cascade (2^K)
  → safety limiter (`[gain] limiter`, look-ahead, linked across channels, at the cascade output; optional)
  → modulator-input peak meter & overload guard
  → PCM quantizer (+ TPDF dither for integer PCM)  OR  1-bit Delta-Sigma Modulator (CRFB)
  → transport packer (Native DSD_U32_BE / DoP s32le|s24le|s24_3le / DSF / PCM)
  → backend output (hardware mixer volume if active)
```

- **Optional processing stages** (internals in `docs/processing/`). The EQ, the FIR convolution and the loudness compensation run at the cascade input rate, the rate the half-band cascade starts from: the source rate for same-family PCM, the target tier after PCM decimation or SRC, and the decimated rate for DSD input. The crossfeed runs earlier, at the decimated input rate (below).
  - **Parametric EQ** (`[eq]`, [ParametricEq.md](docs/processing/ParametricEq.md)), per channel on the channel's worker:
    - It never adds gain at any frequency (automatic preamp), so it needs no term in the headroom inequality (§4.4).
    - It is LTI, so two-pass analysis stays valid; pass 1 runs it.
    - Every live change of the presets or slots crossfades (20 ms).
    - Its phase is `[eq] phase`: `minimum` (default; IIR sections, no latency) or `linear` (a symmetric FIR of the same magnitude, no phase shift). The magnitude target is the same in both; only the timing differs. A change of `phase` rebuilds the pipeline.
    - With no preset selected or `enabled = false`, the output is bit-identical to a pipeline without it in minimum phase. In linear phase it is the same signal delayed by the stage's latency.
    - Minimum phase has no latency. Linear phase delays by about 0.2 s (197 ms in the 44.1 kHz family, 181 ms in the 48 kHz family), with or without a preset selected, so selecting or changing a preset never changes the latency. It is still LTI and still never adds gain. Accuracy bounds, live-change timing and cost: [ParametricEq.md](docs/processing/ParametricEq.md) §11.
    - Presets are selected through the slots `eq.primary` and `eq.overlay`, also live through `audigma set eq` and the tray (§7).
    - A graphical EQ is a preset whose filter types, frequencies and $Q$s are fixed by a named band layout (`graphical`, [ParametricEq.md](docs/processing/ParametricEq.md) §10). Its gains are sliders (±12 dB): the sections that run are fitted from all sliders together, so the response follows the slider curve.
  - **FIR convolution** (`[convolution]`, [Convolution.md](docs/processing/Convolution.md)), per channel on the channel's worker, after the EQ chain and before the loudness compensation, at the same rate:
    - It convolves each channel with its own impulse response (WAV or FLAC, at most 2 s at the file's own rate), converted to the running rate ahead of playback; strictly one IR per channel, no mixing between channels.
    - It never adds gain at any frequency (preamp on the guarded peak of the response), so it needs no term in the headroom inequality (§4.4).
    - It is LTI, so two-pass analysis stays valid; pass 1 runs it.
    - It delays the signal by a processing block (512 to 4096 samples by rate, about 11 ms) plus a lead from the IR's rate conversion (about 1 ms for common rates); the delay is part of the latency reported below.
    - Every change rebuilds the pipeline (a short gap); nothing crossfades. Its files are read when the configuration is loaded or applied, never on a rate switch.
    - With no preset selected or `enabled = false`, the output is bit-identical to a pipeline without it.
  - **Loudness compensation** (`[loudness]`, [Loudness.md](docs/processing/Loudness.md)), per channel on the channel's worker, after the EQ chain and before the DC blocker, at the same rate:
    - It is a volume-dependent bank of five peaking sections (equal-loudness contours) driven by the listening level $\ell = v - v_\text{ref}$ (§1.8, §6); the same gains apply to every channel. It is not part of the EQ chain: no slot and no crossfade.
    - Its boost is headroom-safe through a dynamic preamp, $-\max(0, b(\ell) + v_d)$ with $b$ the realised peak boost and $v_d$ the volume applied digitally, which leads a rising boost and adds to the EQ's auto-preamp.
    - Every live change (volume, `enabled`, `strength`, `max_boost_db`, `reference_volume`) glides at the gain slew rate; nothing crossfades.
    - With `enabled = false`, once the glide ends, the output is bit-identical to a pipeline without it.
  - **Crossfeed** (`[crossfeed]`, [Crossfeed.md](docs/processing/Crossfeed.md)), stereo only, on the calling thread (`audigma-loop` in the daemon) right after input decimation and before the hand-off to the workers, so ahead of the lifecycle and volume gains, the SRC and the EQ, at the decimated input rate (the SRC's input rate, else the cascade input rate):
    - It mixes a low-passed, attenuated copy of each channel into the other (Bauer's or Meier's published network, `variant`); the EQ follows it because a headphone correction is per transducer and must act on what each driver receives.
    - It never adds gain at any frequency (preamp on the realised per-channel peak $\max_f(|H_d| + |H_c|)$), so it needs no term in the headroom inequality (§4.4).
    - It is LTI with no latency, so two-pass analysis stays valid; pass 1 runs it.
    - Every live change glides (20 ms); nothing crossfades. Switching it on or off glides through the bypass.
    - While it runs, non-finite samples of both channels become 0 before the mix.
    - `[input] channels` other than 2 is a validation error while it is enabled.
    - With `enabled = false`, once the glide ends, the output is bit-identical to a pipeline without it.
  - **External DSP hooks** (engine embedder API only; the daemon and CLI always run without hooks, so there is no configuration, IPC or UI surface):
    - Two tap points on the input-processing paths (`process_input_*`, including `*_interpolated`; skipped by output-only paths): **S1** on the calling thread after crossfeed at the decimated input rate (all channels together, ahead of software gain and SRC; non-finite samples become 0 before S1 runs), and **S2** per channel on the worker between FIR convolution and loudness at the cascade input rate.
    - Each hook declares its constant latency (folded into the input stage for S1, reported as `hooks` for S2), peak gain bound $B$ in dB (when $B > 0$, the engine trims the hook's output by $10^{-B/20}$ so headroom holds), and linearity (`Lti` or `NonLinear`).
    - Two-pass offline peak analysis keeps a single pass for LTI-only pipelines; with any `NonLinear` hook it runs Pass 1 at unity gain followed by up to 3 gain-verified passes using the calibrated gain (skipping verification when unity already satisfies the ceiling at $0\text{ dB}$) until $P_\text{abs}(G) \le L - M + 0.01\text{ dB}$.
    - S2 resets on both full reset and output-only reset; S1 resets only on full reset (preserved across idle resume). With no hooks attached, or a factory returning none, output is bit-identical.
  - **Safety limiter** (`[gain] limiter`, [Limiter.md](docs/processing/Limiter.md)), per channel on the channel's worker, on the cascade output, right before the modulator or the PCM quantizer:
    - A look-ahead peak limiter against a derived ceiling (§4.4): the modulator's input limit for DSD targets, full scale for PCM targets. There is no user ceiling and no makeup gain.
    - All channels get the same gain (linked), so the image never shifts. The attack is a 1 ms ramp that completes before the peak; the release has a 0.1 s time constant.
    - It delays the signal by its look-ahead plus one dispatch (about 7 ms live at a 44.1 kHz cascade input, 2 ms at 352.8 kHz); the delay is part of the latency below. Switching it on or off rebuilds the pipeline.
    - While no block exceeds the ceiling the gain is exactly 1.0 and the samples are only delayed. For PCM targets the output is then bit-identical to the limiter off, delayed; for DSD targets the modulator first runs on the delay line's silence, so its dither and states differ from the limiter off once the music starts (same level, length and alignment).
    - Pass 1 of the two-pass analysis measures ahead of it. Every engagement is counted (`status`, the `convert` and `play` reports).

- **Latency.** A stage that delays the signal reports it. The DSP latency of a running pipeline is the input stage (decimation, any S1 external hook, and the rational SRC) + the linear-phase EQ's delay + the FIR convolution ($B$ + lead) + any S2 external hooks' delay + the half-band cascade's group delay + the safety limiter's delay; the IIR stages (the minimum-phase EQ, loudness, crossfeed, DC blocker) count as zero. `status` reports the latency of the running pipeline and `config explain` that of a configuration at an input rate ([Telemetry.md](docs/Telemetry.md)). It is the DSP's own delay, not the graph, queue or device buffers.
  - **Reported to the sources.** A live input whose sources can compensate for delay (the PipeWire sink) is told the end-to-end delay of the running stream, so a video player keeps picture and sound in sync. That delay is the input buffer + the DSP latency + the output buffer + the device's own reported delay, all taken from nominal (configured or negotiated) sizes. It is published at the start of every streaming run (so a rate switch, a rebuild, a convolution preset change or an EQ `phase` change republishes it) and again whenever a part changes. `status` shows it as `reported_latency`. Interface details: [PipeWire.md](docs/backends/PipeWire.md) §5.

- **Channels & `channel_positions`:**
  - Configured via `[input] channels = N` and `channel_positions = [ ... ]` (e.g. `[ "FL", "FR" ]`).
  - **Strict order preservation:** if `channel_positions` is declared, its length must equal `channels` and every entry must be a valid channel token, but the declared order is **never** reordered, normalized, or overridden. This preserves intentional channel remapping (e.g. reversed stereo: `[ "FR", "FL" ]`).
  - **Default layouts** when omitted:
    - `1` $\to$ `[ "MONO" ]`
    - `2` $\to$ `[ "FL", "FR" ]`
    - `4` $\to$ `[ "FL", "FR", "RL", "RR" ]`
    - `6` $\to$ `[ "FL", "FR", "FC", "LFE", "RL", "RR" ]` (5.1 surround)
    - `8` $\to$ `[ "FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR" ]` (7.1 surround)
  - **Offline file input:** WAV/FLAC decoding conditions input to stereo in floating-point PCM before any gain or resampling: mono is duplicated to both channels at unity gain, stereo passes through, and more than two channels are folded down per ITU-R BS.775.
  - The virtual sink's channel count and positions are those resolved here.

- **DSP worker pool (`[runtime] dsp_threads`):**
  - The pool is created once per daemon and survives rate switches, format changes and device reconnects; thread count, placement and real-time priority do not change. The channel count is fixed for the daemon's life.
  - **Worker count is decoupled from channel count.** Channel `c` runs on worker `c % workers`; a worker processes its channels sequentially. `dsp_threads = "auto"` (default) uses `min(channels, max(1, usable physical cores - 1))`, i.e. one worker per channel for stereo on 4+ cores. An integer fixes the count (capped at the channel count). `"inline"` creates no worker threads: all channels run sequentially on the `audigma-loop` thread (bit-identical output). `auto` never chooses inline or a single worker because PCM load is unmeasured. A single worker or inline needs roughly twice the time of a stereo pair of workers, so it suits small CPUs and light targets only (on the reference machine, up to about DSD256).
  - **Threads and priorities.** The main thread owns startup, IPC and shutdown. `audigma-loop` runs the feed loop; `audigma-dsp-N` are the workers; `audigma-pw-in`/`audigma-pw-out` are the PipeWire threads. With `realtime_priority = p` (default 20, range 3-99): loop `p`, `pw-in`/`pw-out` `p-1`, workers `p-2`; every other thread (IPC, logging, health, D-Bus) stays at normal priority. RT is `SCHED_FIFO`, not inherited by child processes; when only RTKit can grant it, the same ladder lands as `SCHED_RR`. PipeWire's own data loop is not audigma's (RTKit assigns it).
  - **Calling-thread input stage.** Input decimation (DSD decoding and PCM decimation above the target tier, per channel) and the crossfeed run on the thread that feeds the pool (`audigma-loop` in the daemon, the calling thread offline), not on the workers: a stage mixing channels cannot run on per-channel workers. The workers receive PCM already at the decimated rate. Output is bit-identical for every `dsp_threads`; the loop thread carries this work in addition to its own, and worker timing excludes it.
  - **Affinity.** DSP workers get one exclusive core each, chosen by `core_selection` (`performance` fast cores first, `efficient` slow first, `os` no automatic pinning) and `smt_siblings` (`avoid` uses SMT siblings only after all physical cores; `never` fails at startup instead). Cores are ranked by the first metric every allowed core exposes (`highest_perf`, `cpuinfo_max_freq`, `cpu_capacity`) and clustered into performance classes; if no metric exists the workers are left unpinned. Everything else runs in the *housekeeping set*: the allowed CPUs minus the DSP cores and their SMT siblings. `loop_cpu` and `dsp_cpus` override the automatic choice.
  - **Startup.** With `realtime = "required"` any placement or RT failure at startup aborts; with `"auto"` it logs an `rt_priority` event and continues at normal priority; `"off"` never requests RT. PipeWire threads re-created on reconnect request RT again; a failure there is never fatal.
  - **Real-time requirement:** in steady state the audio path performs no heap allocation, lock contention or I/O; everything is prepared before streaming starts. Worker timing is reported in telemetry ([Telemetry.md](docs/Telemetry.md)).
- **Offline commands** (`convert`, `play`, `benchmark`) use the same DSP path and the same `dsp_threads`, `core_selection`, `smt_siblings` and `dsp_cpus` settings, resolved for two channels (offline is stereo). They never request RT, regardless of `realtime`. `convert` applies a constant gain and no drift correction. Its output is aligned with the input: the pipeline's whole latency, plus the delay of a decoder inside the input reader when the pipeline is fed its decoded PCM (DSD read as PCM instead of decoded by the workers), is discarded from the start of the output and flushed at the end with digital silence, so the output has the input's length and timing and the SRC tail is rendered. Both ways of decoding DSD give the same output.

---

## 4. DSP Design: Resampling, Modulation, and Transitions

### 4.1 Reference Levels, Baseband OSR & Subnormal Handling
- Internal PCM uses normalized `f64` samples where `1.0` equals `0 dBFS`.
- The 1-bit quantizer emits `-1.0` or `+1.0`, mapped to `0` and `1` bits during packing.
- **Baseband Over-Sampling Ratio ($\text{OSR}$):**
  $$\text{OSR} = \frac{f_{\text{bit}}}{2 \cdot B}$$
  where $B$ is the design audio baseband ($20\text{ kHz}$). DSD's rate multiplier ($64, 128, 256, 512$) is relative to $44.1\text{ kHz}$, **not** $2 \cdot B = 40\text{ kHz}$. Thus, conventional `DSD256` at $11.2896\text{ MHz}$ with $B = 20\text{ kHz}$ has $\text{OSR} = 282.24$, `DSD512` at $22.5792\text{ MHz}$ has $\text{OSR} = 564.48$ (and `DSD64` has $\text{OSR} = 70.56$). NTF synthesis always uses this exact OSR.
- **DC Blocker (DSD targets only):** A DC offset $u$ at the modulator input produces idle tones near $u \cdot f_{\text{bit}}$ that the TPDF dither does not remove (e.g. -80 dBFS DC: 164 Hz at DSD64, 25-36 dB above the local noise; `docs/measurements/signal.md`). Every DSD-target channel therefore runs a DC blocker on the baseband PCM right before the cascade: $y[n] = g\,(x[n] - x[n-1]) + R\,y[n-1]$, $R = 1 - 2\pi f_c / f_s$, $g = (1 + R)/2$ (unity gain at Nyquist, below unity elsewhere), $f_c = 1\text{ Hz}$ at the cascade input rate, `f64`, per channel. Response: $-0.011\text{ dB}$ and $+2.9°$ at 20 Hz, $< 10^{-5}\text{ dB}$ from 1 kHz up; time constant 159 ms (a DC step at stream start decays within ~1 s). It is reset together with the cascade. It runs after volume and headroom gain (it is LTI, so order does not matter for steady gain), on the live, offline and DSD-input re-modulation paths and in two-pass pass 1. PCM targets do not run it. A high-pass can raise the peak of infrasonic-heavy material (e.g. a 0 dBFS 20 Hz square wave by about 0.7 dB, besides the cascade's own Gibbs overshoot); two-pass pass 1 measures that, live paths rely on the overload policy (§4.4). There is no setting.
- **Subnormals:** every DSP thread flushes subnormal floats to zero (FTZ/DAZ), so PCM filter states decaying in digital silence never reach subnormal values.

### 4.2 Multistage Resampling & Filters
1. **Polyphase Windowed-Sinc & ASRC:** Handles cross-family rational ratios (`44.1 kHz ↔ 48 kHz` at any tier, and PCM targets below the matched tier such as `96 kHz → 44.1 kHz`) and smooth fractional-phase clock drift compensation ($R_{\text{asrc}}(t)$) at the baseband rate.
   - One closed-form Kaiser-windowed-sinc prototype (`tools/design/design_src.py`); every resampler's filter bank is built from it.
   - Band edges are relative to the **lower** of the two rates (scale $\min(1, f_{\text{out}}/f_{\text{in}})$, taps grow as $1/\text{scale}$), so a downsampler is its own anti-alias filter: passband to 20 kHz, stopband from 24.1 kHz (at 44.1 kHz, scaled with the rate), $\ge 140\text{ dB}$ rejection, passband deviation $< 10^{-6}\text{ dB}$. Transition-band images/aliases land in 20–24.1 kHz, outside the audio band (same convention as the half-band cascade).
   - Rational mode: exact output phases (one bank row per reduced output phase, e.g. 160 rows for 44.1k → 48k, 147 for 48k → 44.1k). ASRC: 256 rows, 4-point Lagrange interpolation between rows (interpolation error far below the prototype stopband).
2. **Staged $2\times$ Half-Band FIR Cascade:** Power-of-two upsampling ($2^K$) cascades $2\times$ half-band FIR stages (zero even taps, 0.5 centre tap). There is no quality preset: every filter is designed for $\ge 140\text{ dB}$ image rejection (`tools/design/design_halfband.py`).
   - **Construction:** exact half-band (Vaidyanathan-Nguyen): a one-band minimax filter of length $(N+1)/2$ is interleaved with the 0.5 centre tap, with DC pinned inside the minimax (a narrow, heavily weighted band at DC), so unity DC costs no rejection. A half-band has equal pass and stop ripple, so the rejection fixes the passband deviation ($\approx 10^{-6}\text{ dB}$); there is no separate ripple goal.
   - **Per-stage designs:** stage $k$ outputs at $88.2\text{ kHz} \cdot 2^k$ (44.1 kHz family; the 48 kHz family runs the same half-band tables, so every edge scales by 48/44.1). Passband 20 kHz at every stage, stopband at the mirror $f_s/2 - 20\text{ kHz}$. Stage 0 has 199 taps (145.7 dB), stage 1 31 taps; stages 2+ use the shortest length that reaches the target (19/15/11/11/7/7/7 taps for stages 2..8).
   - **Decimation** (DSD inputs, and PCM inputs above the target tier) runs the same designs from its output backwards: its last stage (into the output rate) is stage 0, the one before it stage 1, and so on, so each stage rejects exactly what would alias into the output passband. Decimation is always linear phase.
3. **Filter Controls (`[resampler]`):**
   - `phase = "linear" | "minimum"`: minimum phase is the homomorphic minimum-phase equivalent of each linear-phase design (same magnitude, causal energy).
   - `apodization = "off" | 18000 | 18500 | 19000 | 20000` (default `"off"`; `"gentle"` is an alias for `19000`; any other value fails validation). `"off"` uses the half-band stage 0 (stopband 24.1 kHz). Any other value replaces stage 0 with a Kaiser-windowed apodizing low-pass whose stopband is the source Nyquist (which is what makes it apodizing), $\ge 140\text{ dB}$, linear or minimum phase. Apodization affects stage 0 only, and the rate stage 0 interpolates from (the source rate, or the rate a cross-family source is converted to) decides the filter:
     - **44.1 kHz:** the value is the pass edge in Hz; stopband 22.05 kHz.
     - **48 kHz:** every value runs one design, pass edge 20 kHz, stopband 24 kHz. The 4 kHz transition is as wide as the 18 kHz edge's at 44.1 kHz, so it is flat to 20 kHz and rings as briefly.
     - **88.2 kHz and above, or no interpolation stage** (a PCM target at or below the source rate): the half-band, as with `"off"`. An apodizing filter there would act only above 40 kHz.

| Stage 0 | Taps | -3 dB point | Gain @ 19 kHz | Gain @ 20 kHz | Gain @ source Nyquist |
|---|---:|---:|---:|---:|---:|
| 44.1 kHz, `off` | 199 | 21.8 kHz | 0.0 dB | 0.0 dB | -6.0 dB |
| 44.1 kHz, `18000` | 209 | 19.7 kHz | -0.2 dB | -5.7 dB | $\le -140$ dB |
| 44.1 kHz, `18500` | 237 | 20.0 kHz | 0.0 dB | -2.8 dB | $\le -140$ dB |
| 44.1 kHz, `19000` | 277 | 20.3 kHz | 0.0 dB | -0.8 dB | $\le -140$ dB |
| 44.1 kHz, `20000` | 409 | 20.9 kHz | 0.0 dB | 0.0 dB | $\le -140$ dB |
| 48 kHz, any value but `off` | 229 | 21.7 kHz | 0.0 dB | 0.0 dB | $\le -140$ dB |

### 4.3 1-Bit Delta-Sigma Modulator (CRFB)
- **Topology:** `f64` 5th-order Cascade of Resonators with Feedback (**CRFB**) as the baseline modulator for `DSD64`, `DSD128`, `DSD256`, and `DSD512` (`[resampler] modulator_order = 7` optional).
- **NTF Synthesis:** Offline Schreier-style NTF synthesis (`tools/design/`) using $\text{OSR} = f_{\text{bit}} / (2 \cdot B)$ with optimized resonator zeros in the 0–20 kHz audio band (roots of the Legendre polynomial of the loop order, which minimise integrated in-band noise), Butterworth-prototype poles tuned to an out-of-band gain $H_\infty$ chosen per order, rate and NTF preset, unscaled (all `c = 1`; `f64` states need no dynamic-range scaling) and verified against maximum stable input amplitude ($L\text{ dBFS}$) across DC, coherent tones, multitone bursts, and silence.
- **NTF presets (`[resampler] modulator_ntf`):** a lower $H_\infty$ gives up in-band noise shaping for a higher input limit $L$ (1.30 instead of 1.40 buys 1.25–2 dB of $L$ for about 17 dB of in-band SNR; 1.50 lowers $L$ to -6 to -7.25 dBFS). Every order, rate and preset has its own measured design:
  - `reference` (default): over $H_\infty$ from 1.40 down to 1.10 in 0.01 steps, the designs that meet anchors 1 and 2 (§8.6) and the tone level check of the signal report (§8.6, tones up to 10 kHz) throughout their window (every design within $\pm 0.01$ of their $H_\infty$ meets them too: one anchor record set is one dither sequence, and DR (A) moves by up to ~7 dB between neighbouring designs) and keep $L$ at least that of $H_\infty = 1.40$ pass. Each passing $L$ (measured on a 0.25 dB grid) offers its highest $H_\infty$, which keeps the most noise shaping for that $L$. Starting from the highest passing $L$, the pick moves to the next lower passing $L$ as long as that buys at least 3 dB of DR (A) per 0.25 dB of $L$ given up: one grid step of $L$ buys about 1 dB of DR (A) at DSD64 but up to ~20 dB at DSD128 and above, and the highest $L$ of a sweep is partly a lucky climb.
  - `comfortable`: the same with anchor 1 only, and never more than 0.5 dB of $L$ below its highest passing $L$, whatever DR (A) that would buy: the preset exists for headroom.
  - When no design meets a preset's anchors (`reference` at DSD64), the preset uses $H_\infty = 1.40$; the shortfall is listed in §8.6. The targeted presets never use $H_\infty$ above 1.40, so they never lower $L$.
  - `fixed_h_inf_1_4`, `fixed_h_inf_1_5`: $H_\infty$ fixed at 1.40 / 1.50, no anchor check. Both are swept with $\pm 0.01$ neighbours on both sides (1.41 above the targeted grid, 1.49 and 1.51 around 1.50) so their $L$ gets the same two-sided window; the targeted presets never use the points above 1.40.
  - $L$ of every swept design is robust, not one climb: the lowest climb result (§4.3 input limit) within $\pm 0.01$ of its $H_\infty$ (neighbouring climbs differ by up to 0.5 dB, so the best single climb is biased upwards), then confirmed at that level for every input-limit stimulus with 8 further TPDF dither sequences and in every anchor record; it is lowered in 0.25 dB steps until it holds. The anchors are measured at the final $L$.
  - The anchors are checked on the modulator alone with the production stimuli of the signal report (§8.3, dither on: the 1 kHz level sweep at the default $M$ plus 0 dBFS at $M = 0$, silence, SMPTE, CCIF), with the same reductions and analysis-floor rule. DC offsets are left out: the DC blocker (§4.1) removes them ahead of the modulator. Each record starts with a 10 ms raised-cosine fade-in: an abrupt start at some tone phases leaves a DC offset in the integrators of a modulator alone that persists through the record (about 6 dB lower DR (A) at DSD64), which the production chain does not show (its DC blocker starts cold with the modulator).
- **Comparator:** the decision is the sign bit of the quantizer input $y$ (state plus dither): $v = \operatorname{copysign}(1, y)$, so $y = -0.0$ decides $-1$. The loop's floating-point operation order is fixed so the output is bit-exact with the Python design reference (§8).
- **PCM quantizer:** one quantizer serves the live loop and the offline WAV, FLAC and raw writers. Integer targets (`s16le`, `s24le`, `s24_3le`, `s32le`) are scaled to the format's positive full scale, dithered iff `target.dither = tpdf` (peak 0.5 LSB, one stream per channel seeded from `dither_tpdf_seed`, default 12345), clamped and rounded; `s24le` words carry 24-bit codes. Float targets are written verbatim. FLAC quantizes as the format's own depth: `s16le` → 16, `s24le` and `s24_3le` → 24, `s32le` → 32 bit; float formats have no FLAC representation.
- **Dither:** Optional TPDF dither (amplitude 0.005) injected prior to the 1-bit quantizer. Measured, it has no effect on in-band noise or spurs at that amplitude (`signal.md`); it is kept as harmless. DC idle tones are removed by the DC blocker (§4.1), not by the dither.
- **Input Limit & Baseline Headroom:** The input limit $L$ belongs to the modulator (order, DSD rate and NTF preset): every coefficient table carries its measured $L$ and its $H_\infty$. $L$ is measured with DC and 50 Hz–20 kHz sines, level raised in 0.25 dB steps from -6 dBFS (lowered in 0.25 dB steps instead when -6 dBFS is already unstable), $2^{21}$ samples each, without dither and with two TPDF dither sequences (production dithers), unstable when any state exceeds the overload bound (50); this climb gives one 0.25 dB guard step below the last level stable in every trial (at the edge itself stability is statistical; DC is the hardest stimulus), and the tables carry the robust $L$ derived from it (NTF presets above). The modulator report runs the production modulator at exactly $L$ for the same stimuli and fails on any overload. Current values (dBFS, `tools/design/crfb_designs.json`):

  | Order | Preset | DSD64 | DSD128 | DSD256 | DSD512 | DSD64_48 | DSD128_48 | DSD256_48 | DSD512_48 |
  |---:|---|---:|---:|---:|---:|---:|---:|---:|---:|
  | 5 | `reference` | -4.25 | -3.50 | -2.00 | -1.75 | -4.25 | -3.75 | -2.00 | -2.25 |
  | 5 | `comfortable` | -3.75 | -2.50 | -2.00 | -1.75 | -3.25 | -2.50 | -2.00 | -2.25 |
  | 5 | `fixed_h_inf_1_4` | -4.25 | -4.25 | -4.25 | -4.25 | -4.25 | -4.25 | -4.25 | -4.25 |
  | 5 | `fixed_h_inf_1_5` | -6.00 | -6.00 | -6.00 | -6.00 | -6.00 | -6.00 | -6.00 | -6.00 |
  | 7 | `reference` | -4.50 | -2.50 | -2.75 | -2.25 | -5.00 | -2.50 | -2.75 | -2.25 |
  | 7 | `comfortable` | -3.25 | -2.50 | -2.50 | -2.25 | -2.50 | -2.50 | -2.50 | -2.25 |
  | 7 | `fixed_h_inf_1_4` | -4.50 | -5.00 | -5.00 | -5.00 | -5.00 | -4.75 | -5.00 | -5.00 |
  | 7 | `fixed_h_inf_1_5` | -7.00 | -7.25 | -7.25 | -7.25 | -7.00 | -7.25 | -7.25 | -7.25 |

  For DSD targets the baseline headroom is $L - M$, so a 0 dBFS PCM peak reaches the modulator at $L - M$; `config explain` reports $L$ for the resolved target and the total attenuation (`preamp_db + volume_db + profile_headroom_db`).

### 4.4 Headroom Inequality, Two-Pass Offline Peak Analysis & Live Overload Protection
- **Required Attenuation Equation:** Given a predicted or measured post-interpolation peak of $P\text{ dBFS}$, the selected modulator's maximum stable input limit $L\text{ dBFS}$ (§4.3, e.g. $-4.25\text{ dBFS}$ for the 5th order at DSD64), and a safety margin $M\text{ dB}$ (`[gain] dsd_safety_margin_db`: exactly `0`, `0.25` or `0.5`; default `0.25`; DSD targets only: sets the profile headroom `L - M` and the two-pass gain; PCM targets use `M = 0`; `0` is proven for the measured stimuli, not arbitrary inter-sample peaks, and overloads fall back to the overload policy), the total applied pre-modulator gain must satisfy:
  $$\text{gain\_db} \le L - M - P$$
- **PCM targets:** The profile attenuation and the input limit $L$ describe the 1-bit modulator, so they apply to DSD targets only. For PCM targets the profile headroom is $0\text{ dB}$ and $L = 0\text{ dBFS}$ (full scale).
- **Parametric EQ (§3.4):** the EQ carries its own preamp, $-\max(0, \max_f |H(f)|_\text{dB})$ of the realised chain over every channel, from DC to the running Nyquist. The stage therefore never raises the level at any frequency, and `gain_db` above needs no EQ term. A live EQ change crossfades between two such compensated chains, and a mix of the two never exceeds the louder one, so an EQ boost cannot overload the modulator even while it fades in ([ParametricEq.md](docs/processing/ParametricEq.md) §5).
- **Crossfeed (§3.4):** the crossfeed carries its own preamp, $-\max(0, \max_f 20\log_{10}(|H_d(f)| + |H_c(f)|))$ of the realised stage from DC to the running Nyquist: the exact worst case on one channel for full-scale sinusoids on both channels with any phase between them (the 2-norm would bound only the energy). The stage therefore never raises the level at any frequency, and `gain_db` above needs no crossfeed term. During a glide the preamp follows the exact peak of every blend; the measured transient above 0 dB is at most $+0.05\text{ dB}$ per channel for full-scale tones, covered by the default safety margin, and with $M = 0$ the overload policy is the backstop ([Crossfeed.md](docs/processing/Crossfeed.md) §5–§6).
- **FIR convolution (§3.4):** the convolution carries its own preamp, $-\max(0, \max_c \max_\omega 20\log_{10}|H_c(\omega)|)$ of the compiled filters at the running rate over every channel, from DC to Nyquist, one value for all channels. The peak is found on a dense grid plus a proven bound on the response between grid points (at most $0.169\text{ dB}$), so the stage never raises the level of any sinusoid, and `gain_db` above needs no convolution term. A broadband signal can still peak above its components, as with any filter; the two-pass analysis measures it and the overload policy is the backstop ([Convolution.md](docs/processing/Convolution.md) §6).
- **Offline Two-Pass Gain (`peak_analysis = "two-pass"`, `convert` only; `run` and `play` ignore it):** Because the crossfeed, the PCM SRC, the parametric EQ, the FIR convolution and the $2\times$ FIR interpolation cascade are Linear and Time-Invariant (LTI), scaling the pre-SRC input by gain $G$ scales the reconstructed peak entering the modulator by exactly $G$. Therefore, **Pass 1 runs only the PCM interpolation cascade** (with the crossfeed, the EQ, the convolution and, for DSD targets, the DC blocker of §4.1 around it, also LTI; skipping the 1-bit DSM loop and bit packing) to measure the true inter-sample peak $P\text{ dBFS}$, solves $\text{gain\_db} = \min(\text{configured\_gain\_db},\; L - M - P)$, and **Pass 2 runs the complete pipeline**.
- **Safety Limiter (`[gain] limiter = "on"`, §3.4, [Limiter.md](docs/processing/Limiter.md)):** where the inequality above cannot be proven ahead of time (`run` and `play` have no peak analysis; broadband peaks above the per-sinusoid preamp bounds; positive `preamp_db`, volume or `[input.dsd] gain_db`; $M = 0$; a nonlinear hook), a look-ahead limiter on the cascade output holds the modulator input at or below the ceiling $c = \min(L,\; L - M + 0.01\text{ dB})$ for DSD targets and $c = 0\text{ dBFS}$ for PCM targets. The 0.01 dB is the two-pass acceptance bound, so a converged two-pass `convert` with $M > 0$ never engages it. The ceiling follows a live change of $M$. It acts ahead of the overload guard below, which stays the backstop: the modulator trips on its integrator states, not on an input threshold.
- **PCM overs:** for PCM targets, samples above full scale ($|x| > 1$, before dither) are counted per channel, with or without the limiter: integer formats clamp them, float formats pass them on verbatim. The overload policy stays DSD-only.
- **Live Overload Guard (`overload_policy = "mute-recover"`):** Monitors the PCM signal entering the modulator and the internal integrator states. If an unexpected transient exceeds the modulator's stable envelope or drives states toward instability:
  1. Immediately bypass the filter tail and switch the output to the verified DSD idle stream at the modulator boundary.
  2. Reset and reprime the modulator state vector to zero.
  3. Resume audio with a smooth pre-SRC PCM fade-in once input levels return to normal.

### 4.5 Lifecycle & Click-Free Transitions
The engine state machine runs through:
`Stopped → Preparing → Priming → Running → Draining/Muting → Reconfiguring` (plus `WaitingForDevice`, `Recovering`, `DeviceLost`).

- **Planned Stop / Rate Switch:** Ramp PCM gain to zero pre-SRC $\to$ run the filter group delay until the FIR tail clears $\to$ emit the balanced DSD idle pattern (`0x69`) while holding DoP marker alternation (`0x05`/`0xFA`) during device settling.
- **Device Disconnect & Reconnect:**
  $$\text{Running} \xrightarrow{\text{device lost}} \text{WaitingForDevice (discarding input)} \xrightarrow{\text{device arrives}} \text{re-acquire \& re-open} \xrightarrow{} \text{Priming} \xrightarrow{\text{cosine ramp}} \text{Running}$$
  1. *Loss:* an output write that reports the device gone moves the daemon to `WaitingForDevice` at once.
  2. *Grace period:* if `keep_audio_sink_ms` is positive or `-1`, the virtual sink stays registered and discards incoming audio at the nominal stream clock. If `keep_audio_sink_ms` expires before the device returns, the sink is removed so desktop audio falls back to other outputs.
  3. *Arrival:* device arrival is event-driven, not polled by scanning. audigma re-acquires the device reservation (ALSA), re-opens the output, re-primes the carrier, re-registers the virtual sink if it was removed, and fades audio in with a cosine ramp.

  Detection per backend: [ALSA.md](docs/backends/ALSA.md), [PipeWire.md](docs/backends/PipeWire.md).

---

## 5. Transport, Bit-Packing & File Containers

### 5.1 DSD Rate & Transport Relationships (44.1 kHz Family)

| Target | DSD Bit Rate / ch | DoP Frame Rate | ALSA `DSD_U32` Frame Rate | SPA DSD Byte Rate / ch |
|---|---:|---:|---:|---:|
| `DSD64` | `2,822,400` | `176,400` | `88,200` | `352,800` |
| `DSD128` | `5,644,800` | `352,800` | `176,400` | `705,600` |
| `DSD256` | `11,289,600` | `705,600` | `352,800` | `1,411,200` |
| `DSD512` | `22,579,200` | `1,411,200` | `705,600` | `2,822,400` |

*(For 48 kHz-family DSD, multiply `48,000` by `64/128/256/512`; e.g., `DSD256/48 = 12,288,000 Hz`, `DSD512/48 = 24,576,000 Hz`).*

### 5.2 Exact Bit-Packing Formats

1. **Native `DSD_U32_BE` / `DSD_U32_LE`:**
   - Packs 32 consecutive 1-bit DSD samples per channel into each 32-bit container word (`f_frame = f_bit / 32`), MSB-first bit ordering (`bitrev=0` unless device quirks specify LSB-first).
2. **DoP (DSD over PCM v1.1) — Three Container Alignments & Auto-Detection:**
   - Carries 16 DSD bits (2 bytes: `HI`, `LO`, oldest bit in MSB) per channel per PCM frame, with an 8-bit marker alternating `0x05` and `0xFA` on consecutive frames (synchronized across stereo channels).
   - DACs expose different 24/32-bit integer formats, so all three alignments are supported. `output.dop_sample_format` picks one or `auto` (the default); each places the marker in the DAC's top 24 bits:
     - **`s32le` (32-bit container, MSB-justified):** 24-bit DoP word shifted left by 8 (`0xMM_HI_LO_00`, written little-endian as `[0x00, LO, HI, MM]`).
     - **`s24le` (32-bit container, LSB-justified):** 24-bit DoP word in the lower 24 bits (`0x00_MM_HI_LO`, written little-endian as `[LO, HI, MM, 0x00]`). Typical of I2S/SoC cards.
     - **`s24_3le` (packed 24-bit container, 3 bytes/sample):** written little-endian as `[LO, HI, MM]`.
   - **`output.dop_sample_format` values:** `auto` (default), `s32le`, `s24le`, `s24_3le`. DoP needs a 24-bit word, so any other sample format (`s16le`, float, native DSD words) is rejected when the settings are parsed. With a device, `auto` negotiates the word when the device opens ([ALSA.md](docs/backends/ALSA.md)); a pinned word is used alone and fails the open if refused.
   - **One DoP word per stream:** the packed bytes are always in the word the device was opened with, re-negotiated on every device reopen. Outputs with no device (files, pipes) use the configured word, and `auto` writes `s32le`. `-o -` needs a pinned word (§5.3).
   - **DoP Ingestion via Auto-Detection (128 Alternating Frames):** incoming DoP inside a PCM carrier is identified by 128 consecutive alternating `0x05`/`0xFA` marker frames across all active channels ($\approx 0.72\text{ ms}$ at DoP64). This gives zero false positives on natural PCM, requires no manual transport declaration, and unpacks the 16-bit DSD payload per channel.
3. **Sony DSF Container (`.dsf`):**
   - Little-endian `DSD `, `fmt `, and `data` chunks; interleaves channels in fixed **4096-byte blocks per channel** (`L[4096], R[4096]`), with declared bit ordering (`1` = LSB-first per Sony DSF v1.01, `8` = MSB-first) and exact per-channel `sample_count` in bits.
   - **Final Block Padding (`dsf_pad_mode`):** Sony DSF v1.01 §4 specifies `0x00` fill for unused trailing bytes in the final 4096-byte block. However, naive players that ignore `sample_count` play those trailing `0x00` bytes as full-negative DC (~11.6 ms pop at DSD64). `audigma` supports:
     - `dsf_pad_mode = "spec-zero"` (default: standard `0x00` padding with exact `sample_count`).
     - `dsf_pad_mode = "dsd-silence"` (fills trailing pad bytes with `0x69` balanced DSD silence to prevent end-of-track pops on broken players).
4. **DSDIFF Container (`.dff`, read-only):**
   - Big-endian `FRM8` form (`DSD `) holding `FVER`, `PROP` (`SND `: `FS  `, `CHNL`, `CMPR`, `ABSS`, `LSCO`) and a `DSD ` sound chunk that interleaves **one byte per channel per frame** in `CHNL` order, MSB-first; any channel count and channel IDs (stereo `SLFT`/`SRGT`, multichannel `MLFT`/`MRGT`/`C`/`LFE`/`LS`/`RS`) and any valid DSD rate are accepted. Samples per channel $= 8 \cdot \lfloor \text{DSD chunk bytes} / \text{channels} \rfloor$.
   - Odd-sized chunks are followed by one pad byte not counted in the chunk size; unknown chunks are skipped; a chunk whose size runs past its container or the end of the file rejects the file.
   - DST compression (`CMPR` = `DST ` or a `DST ` sound chunk) is rejected with its own error; it is not decoded.
   - An `ID3 ` chunk (not part of DSDIFF 1.5), inside `FRM8` or appended after it, supplies tags and pictures like the DSF ID3v2 tag; a malformed tag is ignored.

### 5.3 Stdio Streaming & Container Seekability Constraints
- **Container selection:** there is no config key. `audigma convert` takes the container from the output file extension (`.dsf`, `.wav`, `.flac`, `.raw`; case-insensitive, `.wave` is WAV); `-o -` is a raw stream. A missing or unknown extension is an error, and the target must fit the container (`.dsf` needs `target.format = "dsd"`, `.wav` / `.flac` need `"pcm"`; FLAC also rejects `f32` / `f64`). A `[output] container` key in a config is an unknown-key error. One config can therefore write several containers.
- **Raw Streams (`.raw` or `-o -`):** Require complete format declarations (`sample_format`, `rate_hz`, `channels` on input; `transport` on output; `target.sample_format` for PCM). For DoP, a `.raw` file with `output.dop_sample_format = "auto"` (or unset) is written as `s32le`, as any DoP file without a device to negotiate with (§5.2); `-o -` requires a pinned word (`s32le`, `s24le` or `s24_3le`), since the reader at the other end of the pipe must be told the layout. `stdout` carries audio payload bytes only; all logs and diagnostics go to `stderr`.
- **Header-Finalized Containers (`dsf` / `wav`):** Writing valid `.dsf` or `.wav` headers requires a **seekable output file** (to patch chunk sizes and `sample_count` at EOF). A `-o -` stream is always raw, so a header container can never be requested for a pipe.
- **Pipe Resilience:** Handle pipe backpressure, partial frame reads/writes, clean `EOF` draining, and `EPIPE` (broken pipe) gracefully without panicking.
- **Album-Continuous Processing:** When converting multi-track albums, state (filter ring buffers, modulator integrators, dither state) is preserved across track boundaries, splitting output files at exact rational sample boundaries to guarantee click-free gapless playback.

---

## 6. Configuration Schema (`Schema v1`)

Configuration path resolution, first match wins: `-c` / `--config` (and `--out` for writes), then `$AUDIGMA_CONFIG`, then `$XDG_CONFIG_HOME/audigma/config.toml`, then `~/.config/audigma/config.toml`. Every command that reads a config (`run`, `play`, `convert`, `benchmark`, `config check`, `config explain`) uses this order, and so does `configure` for reads and writes. Unknown keys or invalid cross-field combinations are rejected by `audigma config check`.

**Live-only backends.** `[input] backend` is optional and has one value (`pipewire`); there is no ALSA input backend and no `input.device`. `[output] backend` is `pipewire` or `alsa`, is required by `run`, and `output.device` is required when it is `alsa`. Offline commands choose their input and output from `-i` / `-o`; the non-seekable-stdout rules are enforced by `convert -o -`.

**Key documentation.** Every key carries a summary, description, default, range, when it applies, and per-use-case recommendations; the configurator shows them and the comments it writes come from them. Three named quality starting points (Neutral, Apodizing, Low latency) fill `resampler.phase`, `resampler.apodization` and `resampler.modulator_order`; the starting point's name is never written to the config.

**Loudness compensation (`[loudness]`).** Off by default; with `enabled = false` there is no loudness stage and the output is bit-identical to a configuration without the section. Every key applies live (the compensation glides to the new setting without a gap).

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | Apply the compensation. |
| `reference_volume` | `"70%"` | The volume at which nothing is added. A dB number (e.g. `-18`, within $-120$ to $+12$) or a percentage string. A percentage is a perceptual percent of the active volume curve, the scale of `audigma set volume 70%`: the DAC's mixer range with hardware volume, the software range otherwise (so the same percentage is a different dB on another DAC); a dB number is the same everywhere. |
| `strength` | `"100%"` | Scales the compensation in dB at every frequency, `"0%"` to `"100%"`. A percentage string only: a bare number is rejected. |
| `max_boost_db` | `30` (the curve's maximum) | Cap on the boost at any frequency; `0` allows no boost; larger values are accepted. |

The level offset is $\ell = V - V_\text{ref}$ in dB, with $V$ the user volume in every volume mode (including `"none"`); compensation is zero for $\ell \ge 0$ and grows as the volume falls. `audigma config explain` reports the resolved reference and the peak boost at several levels; offline, `play` applies the stage statically at its `-v` volume (0 dB without it), and `convert`, which has no listening volume, never does.

**Crossfeed (`[crossfeed]`).** Off by default; with `enabled = false` (or no section) there is no crossfeed stage and the output is bit-identical to a configuration without it. Every key applies live (the stage glides to the new setting without a gap). Stereo input only: `[input] channels` other than 2 is an error on `crossfeed.enabled` while it is enabled.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | Apply the crossfeed. |
| `variant` | `"bauer"` | `"bauer"` (libbs2b / Linkwitz: low-passed cross path, shelved direct path) or `"meier"` (Jan Meier's network, direct path $= 1 -$ cross path). |
| `cutoff_hz` | variant default: `700` (Bauer), `650` (Meier) | Cutoff of the cross path, $300$ to $2000$ Hz. |
| `feed_db` | variant default: `4.5` (Bauer), `10` (Meier) | Direct-to-cross level ratio at low frequencies, $1$ to $15$ dB; larger is weaker. |

An absent `cutoff_hz` or `feed_db` follows the variant. `audigma config explain` reports the resolved values and the realised preamp at the running rate; offline, `convert` and `play` apply the stage statically (`--crossfeed`, §7).

**Parametric EQ (`[eq]`).** With no slot set, `enabled = false` or no section, nothing is equalized: in minimum phase there is no stage and the output is bit-identical to a configuration without the section; in linear phase the stage still delays the signal by its latency. Every key applies live (a crossfade), except `phase`, which rebuilds the pipeline at the current input rate (a short gap). Details: [ParametricEq.md](docs/processing/ParametricEq.md) §2 and §11.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Run the selected presets; `false` bypasses the EQ and keeps the slots. |
| `phase` | `"minimum"` | Phase of every EQ chain: `"minimum"` (no added delay) or `"linear"` (no phase shift, about 0.2 s of delay, also with no preset selected). The magnitude response is the same. |
| `primary`, `overlay` | `"off"` | The preset of each slot, or `"off"`. |
| `presets.<name>` | none | One preset: optional `description`, and `filters` (up to 32; `type`, `freq_hz`, `q`, `gain_db`, `channels`); `graphical` fixes the types, frequencies and $Q$s to a band layout. |

**FIR convolution (`[convolution]`).** Off by default (no preset is selected); with `preset` missing or `"off"`, `enabled = false` or no section there is no convolution stage and the output is bit-identical to a configuration without it. Every key is applied by rebuilding the pipeline at the current input rate (a short gap); editing a preset that is not the running one changes nothing that runs. Details: [Convolution.md](docs/processing/Convolution.md) §2.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Run the selected preset; `false` bypasses the stage and keeps the presets. |
| `preset` | `"off"` | Name of a preset in `presets`, or `"off"`. |
| `presets.<name>` | none | One preset (`<name>`: 1 to 32 characters of `A-Z`, `a-z`, `0-9`, `_`, `-`; `off` is reserved): optional one-line `description`, and exactly one of `file` (a WAV or FLAC file with one channel, used for every channel, or with one channel per input channel in `channel_positions` order, plus an optional `sha256` pin) or `channels` (a table from channel position to a path or to `{ file, sha256 }`; a position left out passes through unfiltered at the same delay). |

Every file of a preset has the same sample rate, any rate, and at most 2 s at its own rate. A relative path resolves against the directory of the config file. The files are read, and pins checked, by `config check`, at startup and at every `config apply`, never on a rate switch; the daemon never writes the config directory. `audigma config explain` reports the preset, its rates, the preamp and the latency; offline, `convert` and `play` take `--convolution` (§7).

**Safety limiter (`[gain] limiter`).** Off by default; with `"off"` there is no limiter stage, no delay, and the output is bit-identical to a configuration without the key. A change rebuilds the pipeline at the current input rate (a short gap). The same key applies to `run`, `play` and `convert`. Details: [Limiter.md](docs/processing/Limiter.md) §8.

| Key | Default | Meaning |
|---|---|---|
| `limiter` | `"off"` | `"on"`: limit the cascade output to the derived ceiling of §4.4 (the modulator's input limit for DSD targets, full scale for PCM targets), linked across channels, at the cost of a few milliseconds of latency. |

**Config writer.** `configure` updates an existing file in place (user comments, key order and unknown keys are preserved; a timestamped backup is written first, then the file is replaced atomically) and creates a missing one. Comments are generated at one of three levels, `none`, `brief` or `full`. Every generated line starts with `##` and is regenerated on each save; a line starting with a single `#` belongs to the user and is never touched. The level is chosen in the UI only.

**Errors and warnings name the key** they concern (the absolute dotted key such as `output.device`), so a UI can show them next to the field. `audigma convert` rejects an explicit `f32` or `f64` `target.sample_format` for a `.flac` output (FLAC carries integer PCM only; an unset format resolves to the default `s32le` and is written as 32 bit). A PCM target with `output.backend = "pipewire"` and an explicit `target.sample_format` warns that the format is ignored.

### 6.1 Declarative Target Resolution & `rate_family`
Target resolution evaluates the observed input rate/format and resolves an explicit filter and target configuration. `rate_family = "source"` pairs 44.1 kHz-family and 48 kHz-family rates:

```toml
schema_version = 1

[target]
format = "dsd"
rate_family = "source"
dsd_rate = "dsd256"

[resampler]
apodization = 19000
```

### 6.2 `[runtime]` Threading, Placement & Real-Time Scheduling
Optional; every key has a default and the section may be omitted. It applies to live and offline commands (offline never requests RT).

```toml
[runtime]
dsp_threads = "auto"             # "auto" | "inline" | integer >= 1
realtime = "auto"                # "auto" | "required" | "off"
realtime_priority = 20           # 3-99; loop gets this, pw-* get -1, DSP workers -2
core_selection = "performance"   # "performance" | "efficient" | "os"
smt_siblings = "avoid"           # "avoid" | "never"
# loop_cpu = 4                   # pin audigma-loop (default: housekeeping set)
# dsp_cpus = [0, 2]              # explicit pins, one per worker
systray = "off"                  # "off" | "auto" | "required"; `run` only, fixed at process start
persist_state = true             # remember volume and mute per instance; `run` only, fixed at process start
```

- `dsp_threads`: see §3.4. `dsp_cpus` with `"auto"` sets the worker count to its length (capped at the channel count); with an integer its length must match; `dsp_cpus` cannot be combined with `"inline"`.
- `realtime`: `auto` tries RT and continues at normal priority on failure (with a warning); `required` makes any startup RT failure fatal; `off` never requests RT.
- `systray`: `off` shows no tray icon; `auto` shows one and warns and continues without it when no tray host is available; `required` makes that failure fatal at startup (§7). Like the rest of `[runtime]`, it is read once at process start; a later change is reported as waiting for a restart (§7, `config apply`).
- `persist_state`: with `true` the daemon restores the runtime state of its instance (user volume and mute) at startup and saves it while running (§6.3), whatever `[output] volume_control` is. `false` neither reads nor writes the state file. Read once at process start.
- `core_selection = "os"` disables automatic pinning (explicit `dsp_cpus` still applies). `smt_siblings = "never"` fails at startup if workers exceed the allowed physical cores.
- Validated by `config check`: priority range, non-empty and duplicate-free `dsp_cpus`, count/pin agreement, `loop_cpu` not in `dsp_cpus`. Checks that need the machine (CPU exists and is allowed, pins that are SMT siblings) happen at startup and are errors or warnings as described.
- More than two channels is supported by the placement code but untested.

### 6.3 State Persistence (`[runtime] persist_state`)
Each `run` instance remembers its user volume and mute state across restarts. The state file holds only what the configuration does not; the configuration file is never written.

- **File:** `$XDG_STATE_HOME/audigma/<instance>.state.toml`, else `~/.local/state/audigma/<instance>.state.toml` (directory mode 0700). The instance name is the one validated for the control socket (§7), so instances sharing a configuration file keep separate state.
- **Content:** `volume_source_percent` (required bool), `volume_db` or `volume_percent`, and `muted`. The volume is kept in the unit the user last used, because a percentage maps to dB through a curve that depends on the volume mode and the DAC's mixer range. The flag names the authoritative key, which must be present and valid; the other key is ignored. The daemon writes the flag and that one key. A file without the flag, or whose flagged key is missing or invalid, is rejected as a whole. Unknown keys are ignored.
- **Restore:** once at startup, before the control socket accepts requests, with the same semantics as an IPC volume change (dB is clamped). A missing file is normal; an unreadable or invalid one is logged (`volume_persist`) and ignored, and the next change replaces it.
- **Volume modes:** restore and save do not depend on `[output] volume_control`. The restored volume takes effect as an IPC change would: in software mode as PCM gain, in hardware mode on the DAC mixer, and with `"none"` it is kept and saved but never applied as gain (the output stays at $0\text{ dB}$; it only drives loudness compensation, §6). Mute applies in every mode.
- **Save:** changes are written at most every 250 ms (atomically), so scroll bursts coalesce; a final save runs on clean shutdown, and `SIGKILL` loses at most the last 250 ms. Write failures are logged once per failure streak, retried and never fatal.
- **Not persisted:** `play -v`; `[gain]` (calibration, not user volume).

### 6.4 Reference Configurations

These leave `[input] node_name` unset; the daemon names the sink `audigma_sink_<instance>` (§7).

#### A. PipeWire Virtual Sink $\to$ PipeWire High-Rate PCM Output
```toml
schema_version = 1

[input]
backend = "pipewire"
channels = 2
channel_positions = [ "FL", "FR" ]
rate_mode = "dynamic"
allowed_rates = [ 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000 ]

[output]
backend = "pipewire"
target_node = "alsa_output.usb-FiiO_K17-00.analog-stereo"
transport = "pcm"
volume_control = "hardware-software-fallback"
device_wait_ms = -1
device_wait_expiry = "exit"      # "exit" | "pause"
keep_audio_sink_ms = 5000

[target]
format = "pcm"
rate_family = "48000"
pcm_rate_hz = 192000
sample_format = "f32"            # ignored when output.backend = "pipewire"

[gain]
preamp_db = -3.0
overload_policy = "mute-recover"

[resampler]
phase = "linear"
apodization = "off"

```

#### B. PipeWire Virtual Sink $\to$ Direct Exclusive ALSA Native DSD
```toml
schema_version = 1

[input]
backend = "pipewire"
channels = 2
channel_positions = [ "FL", "FR" ]
rate_mode = "dynamic"
allowed_rates = [ 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000 ]
allow_dsd = true
buffer_ms = 20                   # sink pull cushion; output.buffer_ms protects the DAC
quantum_frames = 512             # 512 | 1024 frames per sink cycle at 44.1/48 kHz, scaled with rate

[output]
backend = "alsa"
device = "hw:CARD=K17,DEV=0"
transport = "native"
reserve_device = true
volume_control = "hardware-software-fallback"
device_wait_ms = -1
device_wait_expiry = "exit"      # "exit" | "pause"
keep_audio_sink_ms = 5000
buffer_ms = 20
period_ms = 5
quantum_frames = 1024            # pipewire output only: 512 | 1024 graph quantum at 44.1/48 kHz, scaled with rate

[target]
format = "dsd"
rate_family = "44100"
dsd_rate = "dsd256"

[gain]
preamp_db = 0.0
overload_policy = "mute-recover"
dsd_safety_margin_db = 0.25   # 0 | 0.25 | 0.5

[resampler]
phase = "minimum"
apodization = "off"
modulator_order = 5
modulator_ntf = "reference"
drift_correction = "auto"   # auto: correct a free-running input on ALSA output; "on": also observe (estimate only) a demand-driven input
max_clock_drift_ppm = 500
```

#### C. Offline WAV/FLAC $\to$ DSF
```toml
schema_version = 1

[input]

[target]
format = "dsd"
rate_family = "44100"
dsd_rate = "dsd256"
dither_tpdf_seed = 12345

[gain]
preamp_db = 0.0
peak_analysis = "two-pass"
overload_policy = "error"

[resampler]
phase = "linear"
apodization = "off"
modulator_order = 5
modulator_ntf = "reference"

[offline]
tail_policy = "trim-to-duration"
write_report = true
dsf_pad_mode = "spec-zero"
```

#### D. Raw PCM stdin $\to$ Raw DoP stdout
```toml
schema_version = 1

[input]
sample_format = "s16le"
rate_hz = 44100
channels = 2

[output]
transport = "dop"
dop_sample_format = "s24_3le"

[target]
format = "dsd"
rate_family = "44100"
dsd_rate = "dsd128"

[gain]
overload_policy = "error"

[resampler]
phase = "linear"
apodization = "off"
modulator_order = 5
modulator_ntf = "reference"
```

---

## 7. CLI, Configurator & Service Interface

```text
audigma run [-c CONFIG]
audigma stop
audigma play -i INPUT [-d DEVICE] [-v VOLUME] [--crossfeed off|on|bauer|meier] [--convolution PRESET|off] [-O KEY=VAL...] [-c CONFIG] [--json]
audigma convert -i INPUT -o OUTPUT [--crossfeed off|on|bauer|meier] [--convolution PRESET|off] [-c CONFIG]
audigma benchmark [-i INPUT] [-c CONFIG] [--json]
audigma probe [--backend alsa|pipewire] [--json]
audigma configure [tui|web] [-c PATH | --live [-i INSTANCE]]
audigma completions SHELL        # bash|zsh|fish|elvish|powershell, script to stdout
audigma man [--out DIR]          # roff manpage to stdout, or one page per command into DIR
audigma config check [-c CONFIG]
audigma config explain [-c CONFIG] [--input-rate HZ] [--json]
audigma config apply [--dry-run] [--json] [-i INSTANCE]
audigma config save [--force] [-i INSTANCE]
audigma status [--watch] [--json]
audigma pause
audigma resume
audigma set volume DB
audigma set eq PRESET|off
audigma set eq-overlay PRESET|off
audigma set loudness on|off
audigma set loudness-reference current|VOLUME
audigma set crossfeed off|on|bauer|meier
audigma set convolution PRESET|off
```

- **`audigma play`:** Direct file/stream playback to the configured live `[output] backend`: exclusive ALSA (default) or the PipeWire graph (`-O output.backend=pipewire`, PCM only; `transport` is fixed to `pcm`, the stream carries unquantized f32, `-d` is rejected in favour of `output.target_node`, and the tail is drained before exit). Supports immediate overrides (`-d device`, `-v volume` in dB or percentage with the same syntax as `audigma set volume`; `-v` is applied as the user-volume component layered on top of `[gain] preamp_db`, not as a preamp replacement) and generic ad-hoc configuration overrides (`-O key=value`, e.g. `-O output.transport=dop -O output.buffer_ms=25`) which take precedence over the specified or default `config.toml`.
- **`audigma probe`:** `--backend alsa` reports cards, devices, formats, rates and DSD/DoP support. `--backend pipewire` lists the PipeWire sinks (`node.name`, description, `device.api`, ALSA card index, name and path), excluding audigma's own sinks. `alsa_card` equals the ALSA report's card index, which joins the two reports. Sink names are session-specific (a `.4`-style suffix can appear or disappear), so a listed name is a current value, not a stable id.
- **`audigma run` & `audigma stop`:** `run` executes the live audio pipeline in the foreground (intended for a `systemd --user` service or direct terminal invocation). `audigma stop` requests an orderly shutdown: ramping PCM gain to zero, draining filter group delays, emitting the balanced DSD idle sequence, releasing the device reservation so PipeWire/WirePlumber immediately reclaims the DAC, and terminating the daemon.
- **`audigma pause` & `audigma resume`:** `pause` tears the whole pipeline down exactly like `stop` (ramp to zero, drain, DSD idle pattern, close the output, release the device reservation, remove the PipeWire sink, stop the DSP and RT threads) but keeps the process, instance lock and control socket alive in state `Paused`; the request returns once the device is released. `resume` rebuilds the pipeline from the running configuration as at startup. User volume and mute persist across a pause. Both commands are idempotent (`pause` when paused and `resume` when running succeed); `stop` works while paused. While paused the PipeWire virtual sink does not exist, so applications fall back to another sink, as after `stop`. `status` shows only the state, uptime and volume while paused, with the reason in telemetry (`pause_reason`: `Requested` or `DeviceWaitExpired`). With `[output] device_wait_expiry = "pause"`, an expired `device_wait_ms` (including `0` with the device absent at start or at a `resume`) enters `Paused` with reason `DeviceWaitExpired` instead of exiting the process; `resume` itself reports success once the request is accepted, so a missing device surfaces as the daemon returning to `Paused`.
- **`audigma config apply` & `audigma config save`:** `apply` re-reads the daemon's config file, validates it as at startup and applies it to the running daemon (also on `SIGHUP`, and while paused, where it takes effect at `resume`). It does no more teardown than the changed keys need: a gain change is heard without a gap, a filter or target change costs a short gap with the devices kept, an output device change reopens the device. An invalid file changes nothing. `[runtime]` (threading, placement, RT) and `input.channels` are fixed at process start: a change is kept as pending, reported by `status`, and applies after a restart. `--dry-run` reports what a change would cost without applying it. The daemon keeps the configuration it was given (the *running configuration*, including pending keys) apart from the file; `status` reports whether the two differ (`unsaved`), and `config save` writes the running configuration to the file with the configurator's writer (§6). `save` is refused when the file changed on disk since the daemon last read or wrote it; `--force` overwrites it, `config apply` loads it instead.
- **`audigma set eq` & `audigma set eq-overlay`:** select the preset of `eq.primary` or `eq.overlay` on the running daemon (`off` turns the slot off). Each is applied exactly like `config apply` of the running configuration with that one key changed: validated, applied live with the EQ crossfade, revision bumped, state `unsaved`; nothing writes the config file until `config save`. Selecting the slot's current preset changes nothing. An unknown preset is refused and the error lists the defined ones.
- **`audigma set loudness` & `audigma set loudness-reference`:** switch `loudness.enabled` (`on` or `off`) or set `loudness.reference_volume` on the running daemon: a dB number, a percentage such as `70%` (the `set volume` syntax), or `current`, which stores the live volume in the unit it is held in (a percentage volume gives a percentage reference, a dB volume a dB reference). A current volume the reference cannot hold (a percentage above 100 %) is refused, not clamped. Each is applied exactly like `config apply` of the running configuration with that one key changed: validated, applied live, revision bumped, state `unsaved`; nothing writes the config file until `config save`. Setting the value already in force changes nothing.
- **`audigma set crossfeed` & `--crossfeed`:** `set crossfeed` switches `crossfeed.enabled` on the running daemon: `off`, `on` (the configured variant), or `bauer` / `meier` (on, with that `crossfeed.variant`); `cutoff_hz` and `feed_db` are not touched. It is applied exactly like `config apply` of the running configuration with those keys changed: validated (a non-stereo input refuses it), applied live with the 20 ms glide, revision bumped, state `unsaved`; nothing writes the config file until `config save`. Setting the state already in force changes nothing. `convert` and `play` take `--crossfeed` with the same values to override `[crossfeed]` for one run (static, §3.4). The system tray has a *Crossfeed* submenu after *Loudness*, a radio of *Off*, *Bauer* and *Meier* labelled with the current choice (`Crossfeed (off)`, `Crossfeed (Bauer)`, `Crossfeed (Meier)`), which behaves like `set crossfeed`; its state is read when the menu opens. `status` reports the stage ([Telemetry.md](docs/Telemetry.md) §1) and `config explain` its resolved parameters and preamp.
- **`audigma set convolution` & `--convolution`:** `set convolution PRESET|off` selects `convolution.preset` on the running daemon (`off` turns the stage off). It is applied exactly like `config apply` of the running configuration with that one key changed: validated, applied by rebuilding the pipeline (a short gap), revision bumped, state `unsaved`; nothing writes the config file until `config save`. Selecting the preset already in force changes nothing; an unknown preset is refused. `convert` and `play` take `--convolution` with the same values to override `convolution.preset` for one run (§3.4; relative IR paths then resolve against the `-c` file's directory). The system tray has a *Convolution* submenu after *Crossfeed* when the configuration defines presets: a radio of *Off* and every preset (its `description` when set, else its name), labelled `Convolution: <current>` (and `(disabled)` while `enabled = false`), which behaves like `set convolution`. `config check` also reads every preset's IR files (a failure of the preset that runs is an error, of another a warning), `config apply` re-reads the selected preset's files (an IR overwritten in place rebuilds), and `config apply --dry-run` reads and checks them without compiling the filters. `status` and `config explain` report the stage and the latency ([Telemetry.md](docs/Telemetry.md) §1, [Convolution.md](docs/processing/Convolution.md) §9).
- **System tray (`[runtime] systray`, Linux only):** with `auto` or `required` the daemon registers a StatusNotifierItem (id `audigma-<instance>`). The menu is a disabled status line (e.g. `k17: Running - 96 kHz -> DSD256 - -12 dB (85%)`, `k17: Paused (device not found)`; with volume mode `none` the volume reads `Volume (loudness only): -20 dB (55%)`; it ends with `- unsaved` while the running configuration differs from the file), Mute or Unmute depending on the mute state, Pause or Resume depending on state, Stop, then, when the running configuration defines EQ presets, the submenus *EQ* and *EQ overlay* (labelled with the current choice, marked `(disabled)` with `eq.enabled = false` and `(inactive)` for an overlay that repeats the primary), each a radio group of *Off* and every preset (its `description` when set, else its name), which select presets like `audigma set eq` and `audigma set eq-overlay`, then the submenu *Loudness* (always present; labelled `Loudness (off)` or `Loudness (on, ref 70%)` with the reference as stored), which holds *Enable* while off, and *Disable* and *Set current volume as reference* while on, like `audigma set loudness` and `audigma set loudness-reference current`, then *Configure (Web)…* (opens the live web editor, §7), *Save configuration* while unsaved, or, when the config file changed on disk, the choice to overwrite it or load it. Middle-clicking the icon toggles mute. Scrolling the mouse wheel over the icon changes the volume by 2 % per notch (clamped to 0-100 %, so never above 0 dBFS; in every volume mode, including `none`, where only loudness compensation hears it; scrolling while muted unmutes). Scroll deltas accumulate per 120 units (the Qt/KDE notch) so touchpads and high-resolution wheels step once per notch of travel, and a direction change drops the remainder; a delta of exactly ±1 is one notch counted by the host itself, in GNOME's sign (GNOME's AppIndicator extension sends +1 per wheel notch down and -1 per notch up, the reverse of Qt's); horizontal scrolls are ignored. Menu actions behave exactly like the matching CLI commands. The status line refreshes at most once per second; the EQ presets and selection and the loudness state are read when the menu opens. The tray outlives pipeline sessions, so it stays up while paused. `auto` registers even when no tray host is running yet (the icon appears when one starts) and only warns if the session bus is unreachable; `required` fails startup when registration fails or no tray host exists.
- **`audigma configure`:** Creates or edits a configuration without hand-editing TOML, exposing every key with its commentary. `audigma configure [tui|web] [-c PATH]` (`--out` is an alias of `-c`; the path follows §6, so `$AUDIGMA_CONFIG` applies to both read and write). The terminal UI is the default; `web` serves a localhost page and JSON API (`127.0.0.1:<random port>` by default, `--bind ADDR[:PORT]`, a one-time token required on every request and handed over as an `HttpOnly; SameSite=Strict` cookie, a same-origin check on writes, `--idle-timeout`, `--no-open`, `--json` for a program that opens the page itself: no text, and JSON lines on stdout, `ready` with the URL and then `ended` with the reason) and exits after a save or an explicit quit.
  - *Live (`--live`, `-l`, `-i INSTANCE`):* edits the running configuration of a daemon instead of a file (`-c` is not combined with it; guided setup and the benchmark are not offered, since they would compete with the running DSP). Edits are applied as they are made, except changes that reopen the output device, which wait for an explicit Apply; each change shows what it costs. Editors are independent: when another editor or `config apply` changed the running configuration first, the conflicting keys are shown and can be merged, overwritten or discarded. An open editor follows the daemon, so it does not wait for its own next apply to find out: a change made elsewhere (the tray, `audigma set`, `config apply`, another editor) replaces a form with no edits of its own, and meets a form with edits as that same conflict. Keys not in the config file are listed, and Save writes them as `config save` does. A live editor ends on quit, on Apply & Save, or when the daemon stops, never on idle unless `--idle-timeout` is given; what was applied keeps running.
  - *Start:* an existing file opens the form directly. A path that does not exist offers *Guided setup* or *Edit configuration*. Guided setup asks a use case (interactive desktop, headless appliance, offline conversion), the output path and device or sink (from a fresh ALSA or PipeWire probe), the format, a quality starting point, the rate policy, optionally a benchmark sweep of the rate tiers ("discover compute capability"), the rate tier and the volume policy, then lands on the form's review page with every value editable. The offline use case asks only the minimum and drops into the form at `[offline]`.
  - *Form:* all sections in canonical order (the advanced `offline`, `runtime`, `logging` folded), each field with its description, default, the recommendation for the chosen use case (highlight only; nothing changes silently) and live validation attributed to the key. The review page can run "validate on this machine", a benchmark of exactly the configured target (an estimate: the offline gate is necessary but not sufficient for live playback).
  - *Convolution:* in the form, `convolution.preset` is a picker (off or a preset) with the chosen preset's impulse response magnitude plotted under it, and each preset is a row showing its files and `sha256` pins read-only (only the description is editable) with a lazy plot, the source rate, the auto preamp or the loader's error, and delete. An import (web: uploaded files; terminal UI: typed file paths, offered in the preset picker) validates the files with the daemon's loader, writes them to `<config dir>/ir/` with `sha256` pins and adds a new preset. It is the only place audigma writes IR files ([Convolution.md](docs/processing/Convolution.md) §9).
  - *Save:* the writer of §6 (update in place, backup, `none | brief | full` comments, optional only-keys-that-differ-from-defaults), then the `audigma play -i <file> -c <path>` and `audigma run -c <path>` commands are printed. No systemd or WirePlumber snippets are written.
  - *Quality starting points* are an assist, not a setting (§6).
- **Instances & control socket:** each daemon instance is named (`-i/--instance` or `AUDIGMA_INSTANCE`, default `default`, names `[A-Za-z0-9_-]{1,32}`) and listens on a local Unix domain socket at `$XDG_RUNTIME_DIR/audigma/<instance>.sock` (fallback `/tmp/audigma-<uid>/`, mode 0700). A second daemon with the same instance name fails fast. Bare `status` lists all live instances; bare `stop`/`set` act on the sole live instance and error when several are running. When `[input].node_name` is unset or empty the PipeWire sink is named `audigma_sink_<instance>`, and the PipeWire output stream is `audigma_pcm_out_<instance>`. What `status [--watch] [--json]` reports is in [Telemetry.md](docs/Telemetry.md). Connections are served concurrently, so a request that blocks (`pause`, an apply waiting for a rebuild, a configurator waiting for a configuration change) never delays another client. A configurator follows the daemon with one blocking request that returns when the desired configuration's revision changes, after at most 30 s, or when the daemon stops; a daemon that dies closes the connection, which the configurator sees at once.

---

## 8. Spectral Verification & Quality Targets (`tools/measure/`)

Every filter setting and modulator order is verified by automated measurements in `tools/measure/`:

1. **Coherent FFT Protocol:**
   - Map 1-bit DSD output to `{-1.0, +1.0}`.
   - Use coherent test frequencies ($f_{\text{tone}} = k \cdot f_{\text{bit}} / N$, $N = 1,048,576$) and one full-record periodic Nuttall window (4-term, continuous first derivative). A noise-shaped record is not periodic, so a rectangular window is invalid, and the window's far-sidelobe decay (not its first sidelobe level) sets the floor: 4-term Blackman-Harris (6 dB/octave) floors at ~145-150 dB. Measure in-band SNR (20 Hz–20 kHz), SINAD/THD+N, THD, worst non-harmonic spur, and ultrasonic noise power (20–100 kHz).
   - **Analysis floor:** for every modulator, analyse a synthetic non-periodic record with the same NTF-shaped out-of-band noise and a known in-band level; results within 10 dB of that floor are reported as lower bounds only.
   - **Bit-exact reference:** the direct-modulator record must equal, bit for bit, a Python run of the designed CRFB loop on the same input.
2. **Linear-Path Measurements:**
   - Measurements drive the production DSP code and never re-implement it; constants the analysis needs (tap and phase counts, resampling ratio) are read back from the implementation, so the analysis cannot drift from it.
   - **Cascade:** the impulse response of the implemented cascade (every phase x apodization at a 44.1 kHz stage 0, `off` and the apodizing design at a 48 kHz stage 0, K in {1, 2, 3, 4, 6, 9}) gives passband ripple, droop, image rejection in the bands $k \cdot f_s \pm 20\text{ kHz}$ and group delay; it must equal, sample by sample, the cascade rebuilt from the `design_halfband.py` taps of every stage, stage 0 must reproduce the design's ripple and rejection, and coherent tones must agree with the impulse-response prediction.
   - **Resampler:** coherent tones through rational resampling (every 44.1k/48k matched tier, both directions) and ASRC (several drifts and ratios) plus multi-tier downsampling (96k → 44.1k, 88.2k → 48k) and stopband tones (alias levels) give gain, worst spur and residual; every filter bank a resampler builds must equal `design_src.py` to 1e-14.
   - **Parametric EQ:** the impulse response of every type, over a matrix of corner frequency, $Q$ and gain, through the compiled chain at the six cascade input rates (44.1 to 384 kHz), is compared with the analog prototype (`scipy.signal.freqs`). The worst error per rate and band is gated against the stated tolerances ([ParametricEq.md](docs/processing/ParametricEq.md) §4). The impulse FFT must equal the chain's own $|H(f)|$ (method check), and a boosting chain's measured peak must be at most 0 dB (auto-preamp). With a boosting preset at its auto-preamp, the production DSD chain must still meet its item 6 anchors with no overload.
   - Quality figures are gated by the requirements of item 6 (image rejection and passband deviation for the cascade, in-band error for the resampler); the method checks (design match, tone vs impulse, tables vs generator) also fail the run.
   - Reports: one file per family in `docs/measurements/` (`modulator.md`, `cascade.md`, `resampler.md`, `signal.md`, `presets.md`, `remodulation.md`, `equalizer.md`) and an index `README.md`. Spectral verification is fully deterministic and machine-independent.
3. **Signal-Dependent Measurements of the Production Chain (`signal.md`):**
   - The chain as `audigma run` builds it with the default settings: baseband PCM -> profile gain $L - M$ -> DC blocker (1 Hz, settled for 30 time constants before the record; can be switched off for comparison) -> half-band cascade (linear, apodization `off`) -> modulator with TPDF dither (0.005), every 44.1k/48k DSD rate, both orders. Levels are relative to PCM full scale (0 dBFS reaches the modulator at $L - M$).
   - Stimuli: 1 kHz level sweep (0 dBFS at $M = 0$ and $M = 0.25$ down to -120 dBFS), digital silence, DC offsets (-40/-80 dBFS), the low-level set without dither, two-tone IMD (SMPTE 60 Hz + 7 kHz 4:1, CCIF 19 + 20 kHz 1:1) at 0 dBFS peak, and the DC offsets again with the DC blocker off (comparison).
   - Reported: SNR, SINAD, THD, IMD, unweighted and A-weighted in-band noise, AES17-style dynamic range (A-weighted THD+N at -60 dBFS), worst spur as *prominence* over the local noise median (pure noise gives ~8 dB), ultrasonic power 20-50/50-100/20-100 kHz, 48k minus 44.1k family deltas. The quality tiers of item 6 are checked here.
   - Checks: no overload at any stimulus (including a sine peak exactly at $L$), the DC blocker leaves at least 60 dB less DC than the offset, and tone levels up to 10 kHz within 0.01 dB of the requested PCM level plus the reading error the tone bin allows: 3σ of the noise in the tone lobe and a coherent in-bin component up to the anchor 2 spur limit ($20\log_{10}(1 + 3\cdot10^{-\text{SNR}_\text{lobe}/20} + 10^{(-141 - L_\text{tone})/20})$; it matters only at the lowest levels).
   - The other reports measure the default NTF preset (`reference`). **`presets.md`** measures every `[resampler] modulator_ntf` preset (§4.3) for every order and rate: the direct-sine record is bit-exact against that preset's pinned design, the production modulator holds at that table's $L$ (the input-limit stimuli) with 9 TPDF dither streams (the production one and 8 more; any overload fails), and the production records of this item (dither on, DC blocker on) meet the preset's target anchors; a cell the design marks as missing its target (the shortfalls of item 6) is reported, not failed (its $H_\infty = 1.40$ fallback may meet the target on these records without meeting it throughout its window). The input-limit check also runs 0.25 dB above $L$ with the same streams and reports which overload there (a headroom reading, not a requirement). Cells with identical coefficients are measured once.
4. **Stability & Envelope Tests:**
   - Verify bounded integrator states across DC offsets, $-6\text{ dBFS}$ coherent tones, high-crest-factor multitone bursts, digital silence, and forced overload recovery.
5. **Real-Time Throughput & Deadline Budget (`tools/benchmark/`):**
   - **Offline gate (`tools/benchmark/benchmark.py` or `audigma benchmark`):** for stereo on one core, sustained average DSP throughput $\ge 2\times$ real-time and **p99.9 worker execution time $\le 70\%$** of the audio-block duration, with zero heap allocations while processing. Stereo costs twice the mono time, so the single-channel benchmarks apply $\ge 4\times$ and $\le 35\%$. One benchmark times the half-band cascade and modulator only; the pipeline benchmark times the whole DSP input stage (DSD decode, SRC, cascade, modulator) on one core for PCM 44.1 kHz / PCM 96 kHz / DSD64 input to PCM 384 kHz / DSD256 / DSD512 output, at the lightest and heaviest filter and modulator configuration. Worker execution time is the time a worker spends processing its tile, excluding wake-up and barrier waits. Results and reference baselines are in `docs/benchmarks/` (`benchmark.reference.md`, `benchmark.reference.json`).
   - **Live health (`audigma run`):** the live daemon additionally pays for input DSP, worker wake-up and synchronisation, so its per-tile dispatch time is reported separately and is not held to the 70% gate. Live criteria: zero xruns, starvations and dropped chunks; tiles whose dispatch time exceeds the tile budget are tolerated only while the device buffer absorbs them, and are counted and logged (`late_slice` events, [Telemetry.md](docs/Telemetry.md)).

6. **Quality Requirements:** thresholds are derived from two anchors, not from hardware (the DACs' own noise is not a reference). Levels are in-band (20 Hz–20 kHz) dBFS relative to a full-scale sine at the PCM input.
   - **Anchor 1, audibility:** assuming 0 dBFS reproduces at ~120 dB SPL peak, noise and every discrete product must stay below the threshold of hearing (~0 dB SPL): DR (A) (AES17, A-weighted THD+N at -60 dBFS) $\ge 120\text{ dB}$, every in-band spur $\le -120\text{ dBFS}$.
   - **Anchor 2, 24-bit transparency:** the DSP must not be the bottleneck for 24-bit sources. A TPDF-dithered 24-bit quantizer has $-141.5\text{ dBFS}$ in-band noise, so in-band noise, harmonic and IMD levels and every spur $\le -141\text{ dBFS}$ at every stimulus.
   - **Production chain tiers (`signal.md`):** tier A = DSD64 (both families), anchor 1; tier B = DSD128 and above, anchors 1 and 2. Chain flatness for tones above 10 kHz: within 0.02 dB (A) / 0.01 dB (B) of the requested level (the modulator's signal transfer function lifts 19–20 kHz by +0.011 dB (5th) / +0.015 dB (7th) at DSD64); tones up to 10 kHz within 0.01 dB (method check). Every order and rate meets its tier. At DSD64 the 5th order, the default, reaches DR (A) $\ge 124$ dB (at the analysis floor; 44.1 kHz family) and ≈ 128 dB (48 kHz family), the 7th order ≈ 139 dB and ≈ 143 dB. These are steady-state figures: the records start with the DC blocker, cascade and modulator cold together, as a stream does. Right after an abrupt onset or a step down in level, the 5th order at DSD64 reads about 118–120 dB DR (A) for up to about 1 s while its integrators settle. Anchor 2 is out of reach at DSD64 for either order (7th order in-band noise ≈ -135 dBFS).
   - **NTF preset shortfalls (§4.3):** `reference` misses anchor 2 at DSD64 (both orders, both families) and keeps $H_\infty = 1.40$ there. Every other order, rate and targeted preset meets its anchors on the production chain (`presets.md`).
   - **Linear stages:** these run ahead of every target, so they are held to the stricter anchor where their errors land in band. Resampler: everything unwanted in 20 Hz–20 kHz (images, aliases, interpolation error; for an input above the output Nyquist also its alias when it lands in band) $\le -141\text{ dB}$ re the input tone, and passband deviation $\le 0.01\text{ dB}$. The margin is small and accepted: the worst case, a full-scale 20 kHz tone through a near-unity ratio (ASRC, 44.1k → 48k), puts its image at the stopband edge, where it folds back to ~20 kHz at -141.4 dB (0.4 dB margin, from the slack of the 140 dB design goal); realistic content has far less energy at 20 kHz (at -6 dBFS the error is -147 dBFS). Interpolation cascade: passband deviation $\le 0.01\text{ dB}$ with apodization `off` (apodizing settings roll off by design), and image rejection $\ge 120\text{ dB}$: its images lie above 24.1 kHz and never in band, so they are held to anchor 1 as if they were audible. The 140 dB filter target of §4.2 is a design goal above that requirement.
   - **Units:** spurs are gated in absolute dBFS (a spur's audibility does not depend on the test tone, and silence and DC offsets have no tone to refer to); THD and IMD stay ratios (dBc). Values within 10 dB of the analysis floor count as that bound.
   - **Not gated:** ultrasonic noise (no DAC or amplifier limit is assumed), modulator-only and cascade + modulator records without gain staging or dither (`modulator.md`, `cascade.md`: stability and bit-exactness only). The TPDF dither (0.005) has no measurable effect on noise or spurs but is kept as harmless.
7. **Same-Rate DSD Remodulation (`remodulation.md`):**
   - The chain the offline pipeline builds with the default settings for a raw DSD input at the target's DSD rate (harness mode `dsd-chain`): DSD decode/decimation to the intermediate rate (`[input.dsd] gain_db`) -> profile gain $L - M$ -> DC blocker -> half-band cascade -> modulator with TPDF dither, every 44.1k/48k DSD rate, both orders, the default NTF preset.
   - Stimuli, generated at the source rate: a coherent 1 kHz sine through a production modulator at -6 dBFS (Scarlet Book 0 dB, 50% modulation), -3 dBFS and the highest $L$ of any shipped order and preset at that rate (also at $M = 0$), recorded after 30 DC-blocker time constants; all ones (100%, DC) and a 100% square wave of whole-byte runs near 1 kHz, from a cold start. Where no shipped modulator at the rate is stable at -3 dBFS (DSD64, 44.1 kHz family: highest $L$ -3.25 dBFS), that sine runs at the highest $L$ instead, so it duplicates the highest-$L$ sine there.
   - Reported: overloads, peak integrator state against the bound, decimated PCM peak before the gain, modulator input peak re $L$, and the source's own noise that survives decimation (peak and RMS of the decimated record minus its tone).
   - Checks: no overload at any sine source (nor in the source modulator), and the remodulated tone level within the item 3 tolerance of the requested source level and of the same sine through the PCM chain (`signal.md`'s chain). The 100% sources are reported, not gated.

---

## 9. Technical References

1. [PipeWire SPA DSD structure and rate/interleave definitions](https://docs.pipewire.org/dsd_8h_source.html).
2. [PipeWire node, adapter, resampling, and ALSA properties](https://docs.pipewire.org/page_man_pipewire-props_7.html).
3. [DoP open standard v1.1](https://dsd-guide.com/dop-open-standard).
4. [Sony DSF specification v1.01](https://dsd-guide.com/sites/default/files/white-papers/DSFFileFormatSpec_E.pdf).
5. [DSDIFF specification v1.5](https://dsd-guide.com/sites/default/files/white-papers/DSDIFF_1.5_Spec.pdf).
6. [Schreier/Caldwell NTF synthesis & delta-sigma design lectures](https://www.individual.utoronto.ca/schreier/lectures/5-6.pdf).
