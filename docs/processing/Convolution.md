# Convolution

A per-channel FIR convolution after the EQ, for impulse responses (IRs) such as a room correction from REW or DRC-FIR, or a headphone correction from rePhase, delivered as WAV or FLAC files. The stage is linear convolution with the IR's taps, one IR per channel, with no mixing between channels. It works on every source, PCM and DSD, and at every running rate: the IR is converted to the running rate once, ahead of playback. It never raises the level at any frequency: an automatic preamp keeps the magnitude response at or below 0 dB. It delays the signal by one processing block plus a small lead, and the daemon reports that delay.

This document holds the configuration and what is loaded and checked, the conversion of the IR to the running rate, the latency, the preamp, the edge behaviour, the surfaces and the cost. Its position in the pipeline is listed in `Design.md §3.4`, the headroom contract in `Design.md §4.4`, the configuration table in `Design.md §6` (*Convolution*), and the commands in `Design.md §7`. The status fields and log events are in [Telemetry.md](../Telemetry.md). The SRC prototype the IR conversion reuses is in `Design.md §4.2`.

---

## 1. Position and running rate

- The stage runs **per channel on the DSP workers** (on the calling thread with `dsp_threads = "inline"`), **after the EQ and before the loudness compensation and the DC blocker**, at the **cascade input rate**: the rate the half-band cascade starts from (`Design.md §3.4`). That is the source rate for same-family PCM, the target tier after PCM decimation or SRC, and the decimated rate for DSD input. This is the *running rate*.
- It is strictly **1×1 per channel**: channel $c$ is convolved with its own IR and nothing else. A cross-channel matrix is not part of the stage.
- With the stage off there is no stage at all (§7).

## 2. Configuration (`[convolution]`)

```toml
[convolution]
enabled = true          # default true; false bypasses the stage and keeps the presets
preset = "room"         # a preset name or "off"; a missing key is off

[convolution.presets.room]
description = "Living room, REW"    # optional, one line; the tray shows it
file = "ir/room.wav"                # mono (every channel) or one channel per input channel
sha256 = "…"                        # optional pin of the file's bytes

[convolution.presets.hp]
channels = { FL = "ir/hp-l.wav", FR = { file = "ir/hp-r.wav", sha256 = "…" } }
```

- **`enabled`** (default `true`) and **`preset`** (a preset name, or `off`; a missing key is off). A stage exists when `enabled` is true and a preset is selected; `enabled = false` bypasses it and keeps the preset and the presets.
- **`presets.<name>`**, with an optional one-line `description` and exactly one of:
  - **`file`**: a mono file, applied to every channel, or a file with exactly one channel per input channel in `[input] channel_positions` order. Any other channel count is an error naming both counts.
  - **`channels`**: a table from channel position to path, or to `{ file, sha256 }` to pin that file. Every key must be one of `input.channel_positions`; at least one is required. A position the table leaves out **passes through unfiltered at the same delay** as the filtered ones, so the channels stay time-aligned. Each file of a `channels` preset must be mono.
  - **`sha256`**: 64 hexadecimal digits (either case), the pin of a `file` preset. With `channels` the pin sits in the entry instead; `sha256` beside `channels` is an error.
- **Names**: 1 to 32 characters of `A-Z`, `a-z`, `0-9`, `_` and `-`. `off` is reserved: as the `preset` value it turns the stage off, so no preset can be named like it.
- **Paths.** A relative path resolves against the **directory of the config file** (`.` for a bare file name); an absolute path is used as given. Nothing is expanded (no `~`). Offline commands resolve against the `-c` file's directory; without `-c` a relative path is an error, since nothing says where it is.
- **One source rate per preset.** Every file of a preset must have the same sample rate; a preset with files at different rates is refused, naming both. The rate is the file's own, any rate: it need not match the stream.
- **Length.** At most **2 s at the IR's own rate** (for example 88 200 taps at 44.1 kHz, 768 000 at 384 kHz). A longer file is refused. The few samples that resampling adds (§4) are not counted against the limit.
- **Formats.** The decoder reads WAV (integer and floating-point PCM, including `WAVE_FORMAT_EXTENSIBLE`) and FLAC; the container is detected from the content. Samples are scaled to $\pm 1$ for integers and taken as they are for floats. A file must be non-empty and finite (a NaN or infinity is refused); a corrupt packet is an error, never a silently shortened IR. A file larger than 256 MiB is not read.
- Every key is tier `rebuild` (§7). Presets that are not the running one can be added, edited and removed without any action.

## 3. Loading and validation

One loader serves `config check`, daemon startup, `config apply` and the configurator's import and plot, so a file is accepted or refused identically everywhere.

- **Syntax is checked without files.** Validation of the configuration checks names, the `file`/`channels` shape, positions, pin format and that `preset` names a defined preset. Reading files is a separate step.
- **When files are read.**
  - `config check` reads every preset's files. A failure of the preset that runs (selected, with `enabled` true) is an error; a failure of any other preset is a warning, since it is not what runs.
  - The daemon reads the selected preset at **startup** and refuses to start if it fails, as for an invalid configuration.
  - `config apply` and `SIGHUP` (an apply of the file) **re-read the selected preset's files** every time. A change from `audigma set convolution`, the tray or a live editor reads them when the selection or the preset's text changed.
  - A change of the source rate while playing reads no file: the IR is decoded once per apply and converted for every reachable running rate in advance (§4).
  - A failed read, decode or check at an apply refuses the whole apply; the running audio and configuration are untouched.
- **Content hash and pins.** A hash of the files' bytes (and the positions they serve) is kept with the loaded preset. An apply of the file compares it: an IR **overwritten in place** (a REW or rePhase working file saved over the old one) with unchanged configuration text is a changed filter and rebuilds, reported as the rebuild reason `convolution_files_changed` ([Telemetry.md](../Telemetry.md)). A `sha256` pin is separate: it is verified on every load (`config check`, startup, every apply), and a mismatch is an error naming the actual and the pinned digest. A pin turns "the file changed" into a refusal instead of a new sound.
- **Editing a preset that is not running does nothing.** Adding, editing or removing a preset other than the running one (not selected, or `enabled = false`) changes nothing that runs and takes no action. Changing the running preset's content, or the selection, rebuilds.
- **The daemon never writes the config directory.** `run`, `play` and `convert` only read. Copying IR files next to the config (`<config dir>/ir/`) is an explicit action of the configurator's import (§8), which also writes the `sha256` pins.

## 4. Resampling the IR

The IR is converted once, off the real-time threads, from its own rate $f_{in}$ to each running rate $f_{out}$ it can meet. Equal rates are an exact copy.

- **Method.** The SRC prototype of `Design.md §4.2` (the Kaiser-windowed sinc, band edges on the **lower** of the two rates, taps growing as the ratio falls) is **evaluated at the exact output instants**: output index $j$ samples the prototype at $(j - \text{lead})\, f_{in}/f_{out}$ input samples. Input tap $n$ therefore lands at output position $\text{lead} + n f_{out}/f_{in}$ exactly, with no fractional delay. Every distinct fractional position gets its own row, $f_{out}/\gcd(f_{in}, f_{out})$ of them (1280 for 44.1 kHz to 384 kHz, more than the streaming SRC allows, which is why this path does not reuse it). A ratio needing more than 4096 rows is refused.
- **Gain.** Each row has unity DC gain and the result is scaled by $f_{in}/f_{out}$. A filter's DC gain is $\sum h$, and a tap count that grows with the rate would otherwise multiply it: with the scale a unit impulse at 44.1 kHz stays 0.0 dB at 384 kHz, and a response keeps its level.
- **The lead.** Output index 0 is placed
  $$\text{lead} = \Big\lceil \text{half} \cdot \frac{f_{out}}{f_{in}} \Big\rceil$$
  output samples **before** input tap 0, with half the kernel's support in input samples (the prototype's tap count over two: 55 when upsampling, 60 for 48 kHz to 44.1 kHz). **Why:** the kernel rings before the instant it is centred on. A minimum-phase IR has its energy at tap 0, so a converter that starts at tap 0 would cut off that pre-ringing and bend the response (a unit impulse at tap 0 measured −5.1 dB at 44.1 kHz to 384 kHz that way). The lead keeps it, at the price of a fixed delay audigma adds and reports (§5). Examples: 479 samples (1.25 ms) for 44.1 kHz to 384 kHz, 203 for 96 kHz to 352.8 kHz, 56 for 48 kHz to 44.1 kHz, 0 for equal rates. All channels of a preset share one lead, so they stay aligned.
- **Tail.** The output runs until the kernel no longer overlaps the last input tap; nothing is cut off. The few added samples at both ends are the reason the compiled length may exceed the source's by a little.
- **Fidelity.** The resampled response matches the source's (the lead removed) within $3\cdot10^{-6}$ dB in magnitude and $10^{-4}$ samples in group delay, over 20 Hz to the passband edge, at the pairs measured (`docs/measurements/convolution.md`). The passband is flat to 0.4535 times the **lower** of the two rates (20 kHz, or 19.999 kHz at 44.1 kHz); from there to the lower Nyquist the prototype's transition band rolls off, and content above the lower Nyquist is removed when the IR is downsampled.
- **Every reachable running rate is prepared in advance.** At startup and at every apply the daemon converts and compiles the IR for the running rate of every stream it can meet, so a rate switch only picks an entry: it reads no file, resamples nothing and plans no FFT. The set is the running rates of every rate in `[input] allowed_rates`, of `[input] rate_hz`, and, with `allow_dsd`, of every standard DSD input rate, resolved through the target as a stream would be; plus the running rate of the stream playing now. Narrowing `allowed_rates` (or changing the target) therefore never strands a stream that keeps its rate. A change of the set is itself a rebuild (§7).

## 5. Realisation and latency

- **Response.** The stage output is the **linear convolution** of the input with the compiled taps (the resampled IR times the preamp of §6), delayed by the block size $B$. There is no circular wrap-around, no windowing and no approximation of the taps; the impulse response measured through the stage equals the compiled taps to $2\cdot10^{-16}$ (`docs/measurements/convolution.md`).
- **Latency.** The stage delays the signal by
  $$B + \text{lead}$$
  samples at the running rate. $B$ is a function of the running rate only, chosen so the block lasts about 11 ms at every rate:

  | Running rate | $B$ (samples) | $B$ in time |
  |---|---:|---:|
  | 44.1, 48 kHz | 512 | 11.6, 10.7 ms |
  | 88.2, 96 kHz | 1024 | 11.6, 10.7 ms |
  | 176.4, 192 kHz | 2048 | 11.6, 10.7 ms |
  | 352.8, 384 kHz | 4096 | 11.6, 10.7 ms |

  $B$ is not a configuration key. An IR that itself has a delay (a linear-phase correction delays by half its length) adds that delay on top; it is part of the IR, not of the stage.
- **Partitioning.** The stage is uniformly partitioned frequency-domain convolution (overlap-save), with the work of the tail partitions spread over the samples of each block so no call carries the whole IR.
- **Total latency.** The delay of a pipeline is the sum of the input stage (decimation and SRC), the convolution and the cascade, reported by `status` and `config explain` (§9; `Design.md §3.4`). The DC blocker and the loudness bank are IIR and count as zero.

## 6. Headroom

The stage carries its own preamp, so it never raises the level at any frequency:

$$\text{preamp} = -\max\Big(0,\ \max_{c}\ \max_\omega 20\log_{10}|H_c(\omega)|\Big)$$

with $H_c$ the response of channel $c$'s taps at the running rate, over every channel, from DC to Nyquist. One preamp is shared by all channels, so the level difference between channels (a balance correction) is kept. An IR that only cuts gets 0 dB.

- **The peak is searched on a dense grid** (a zero-padded FFT of at least 8 times the IR length). A grid can miss a peak lying between two points, so a **proven guard** is added: for an IR of $N$ taps, Szegő's inequality for trigonometric polynomials bounds the response between the points of an $M$-point grid by $\max|H| \le \text{grid peak}/\cos\big(\pi (N-1) / (2M)\big)$. With $M \ge 8N$ the factor is below $1/\cos(\pi/16)$, at most **0.169 dB**. The preamp uses the guarded peak (plus $10^{-9}$ dB for floating-point round-off), so the true response after the preamp is at or below 0 dB for any IR, not only the sampled one. A unit impulse therefore gets $-10^{-9}$ dB.
- **Per running rate.** The preamp is computed for the filter at each running rate, from the resampled taps. An IR with content above the lower Nyquist of a conversion has a different peak at each rate, so a rate switch can move the level by a fraction of a dB. `status` shows the value applied to the running stream.
- **What the guarantee covers.** The magnitude response, so any sinusoid. A broadband signal can still have a larger peak than its parts (phase alignment), as with any filter; the two-pass analysis of `convert` measures it (§7) and the live overload guard is the backstop (`Design.md §4.4`).
- The preamp is in addition to the EQ's auto-preamp ([ParametricEq.md](ParametricEq.md) §5) and the crossfeed's, which do not know about the stage: the sum is conservative by design (the peaks need not coincide).
- **`Fixed` mode** exists at the layer of §10 only: an embedder may pass a fixed preamp in dB (finite, applied verbatim) instead of `Auto`. The daemon, `convert` and `play` always use `Auto`.
- The configurator plots the peak and the preamp at the IR's own rate; the daemon's value at a running rate can differ slightly.

## 7. Changes and edge behaviour

- **Every change is tier `rebuild`.** Switching the preset, `enabled`, or editing the running preset rebuilds the pipeline at the current input rate, as a rate switch does, with a **short gap**. Nothing crossfades or glides: the stage's state is a block of history, not a coefficient set. Unlike the EQ, a change is never heard without a gap. The apply report's `rebuild_reasons` carries the facts that rebuild although no configuration key changed: `convolution_files_changed` (the running preset's files changed on disk) and `convolution_rates_changed` (the set of prepared rates changed). They are reported only when the changed keys do not already rebuild.
- **Off is bit-identical.** With no preset selected, `enabled = false`, or no section, there is no stage: no latency, no RAM, and the output is bit-identical to a configuration without `[convolution]`.
- **Drain.** A stop or a rate switch ramps the input to zero and runs the pipeline until the faded signal has reached the output. With the stage that drain is longer by the stage's $B + \text{lead}$ (converted to the decimated input rate), not by the IR's length: the IR's own ringing after the fade, up to 2 s, is cut when the pipeline is rebuilt, since it has been fading and decaying already and waiting for it would delay every stop.
- **Reset.** The stage's state (the history of recent input) is cleared when the pipeline restarts its output after an idle period and at every rebuild, so ringing from before an idle gap does not appear in what follows. The clearing is independent of the IR's length, so it cannot make a late tile.
- **Narrowing `[input] allowed_rates`** (or changing the target) while a stream plays keeps the running rate's filter: the stream keeps its rate until the next rate change, and the filter for it is held (§4).
- **Errors** (an apply is refused and nothing changes; at startup the daemon does not start): an unknown preset; a file that cannot be read, is not WAV or FLAC, has a corrupt packet, is longer than 2 s, is empty or non-finite; files of different sample rates in one preset; a channel count that does not fit (§2); a position not in `input.channel_positions`; a `sha256` pin that does not match (naming both digests) or is not 64 hex digits; a relative path with no config directory to resolve against; a source rate whose ratio to a running rate is not supported (§4). An engine with no filter for the running rate (an embedder's bank that lacks it) fails the build of the pipeline; it never falls back to no filtering.
- **Two-pass.** The stage is LTI, so two-pass peak analysis (`Design.md §4.4`) stays valid; pass 1 runs it, and its (at most 0 dB) preamp is seen by the calibrated gain.

## 8. Offline

- `convert` and `play` take `--convolution PRESET|off` (§9), which overrides `[convolution] preset` for the run. They compile the preset once, for offline stereo `FL`/`FR` at the one running rate of the conversion, and print it in their report.
- **The output is aligned with the input.** The pipeline's whole latency (input stage, convolution and cascade) is discarded from the start of the output and flushed at the end with digital silence, so the output has the length and timing it has without the stage: a click at input sample $n$ is at output time $n$ (with a linear-phase IR, its own delay remains in the IR). The flush covers $B + \text{lead}$, not the IR's ringing: the part of the IR's response that extends past the end of the input is not rendered.
- Two-pass peak analysis runs the stage in pass 1 (§7), so the calibrated gain includes the stage and its preamp.

## 9. Surfaces

- **`audigma status`** reports `convolution` and `latency`; see [Telemetry.md](../Telemetry.md). It prints a `Convolution:` line (the selection and, while a stream runs it, the source and running rates, the preamp, the peak and the lead; `not running`, `disabled (room)` or `switched off, still running …` otherwise) and a `Latency:` line, `11.7 ms (input 0.9, convolution 10.7, cascade 0.1)`.
- **`audigma config explain`** prints a `Convolution:` line (`none`, or the preset, its description, `source Hz -> running Hz`, block, lead, peak and preamp) with a `file:` line per file, and a `Latency:` line, both at the `--input-rate`. JSON carries `convolution` (`null` when off; otherwise `preset`, `description`, `files`, `source_rate_hz`, `running_rate_hz`, `block_size`, `lead_samples`, `peak_gain_db`, `preamp_db`) and `latency` (`input_ms`, `convolution_ms`, `cascade_ms`, `total_ms`, `total_output_samples`). `convert` and `play` print the same lines, and `convert --json` carries the same objects.
- **`audigma config check`** reads every preset's files (§3).
- **`audigma set convolution PRESET|off`** and the tray's *Convolution* submenu (present when the configuration defines presets, after *Crossfeed*: a radio of *Off* and every preset, labelled by description when set, else by name; `Convolution: Living room`, with `(disabled)` while `enabled = false`; read from the running configuration when the menu opens) change `convolution.preset` on the running daemon. They are applied like `config apply` (tier `rebuild`, with a short gap), leave the state `unsaved` and do not write the file (`Design.md §7`).
- **`config apply --dry-run`** reads and checks the files but does not compile the filters, and says so.
- **The configurator** shows convolution in its form: `preset` is a picker (off or a preset) with the chosen preset's magnitude plotted under it, and each preset is a row with its files and `sha256` pins read-only (only the description is editable; changing a file means importing again), a lazy plot of each channel's IR (one curve when the channels are identical; the peak and the auto preamp marked), the source rate, the loader's error if any, and delete. The plot loads on explicit actions (open, preset change, refresh) since a large IR takes a moment to read, and reads the host's saved files, not unsaved draft paths. Its **import** takes uploaded files in the web UI, or typed file paths in the terminal UI (`FL=left.wav; FR=right.wav`, or one path; offered as the last item of the `preset` picker), one per channel position or one for a `file` preset, and validates them with the loader of §3 from the bytes (so an IR longer than the length cap is refused before anything is written), and only then writes them to `<config dir>/ir/<name>-<hash>.<ext>` (or `<name>-<POS>-<hash>.<ext>`), `<hash>` the first 8 hex digits of the file's SHA-256, and adds the preset with relative paths and `sha256` pins. It refuses to replace a preset of the same name, or a file of the same name with other content, unless asked; a file of the same name and content is reused. Since the name follows the content, re-importing a preset never changes a file that the saved configuration or another preset pins: until the draft is saved, the saved configuration (and a daemon started from it) still finds the files it pinned. Files a re-import supersedes stay in `ir/`. The config file must exist; the import never changes `preset` or `enabled`. Import is the only place audigma writes IR files.

## 10. Layer surface for embedders

- `audigma_dsp::convolution` (pure, no paths, no config): `validate_ir`, `max_ir_len` and `MAX_IR_SECONDS` (the length contract), `resample_ir(channels, in_hz, out_hz)` returning the channels and the shared `lead_samples`, `CompiledConvolution::compile(rate_hz, channels, lead_samples, PreampMode)` (per-channel prepared filters, `peak_gain_db`, `preamp_db`, `latency_samples() = B + lead`), `block_size_for_rate`, and `Convolver` (the per-channel real-time stage over a shared filter; `process` never allocates). `magnitude_db` gives an IR's magnitude for plots. `PreampMode::Auto` is §6; `PreampMode::Fixed(db)` is verbatim.
- `audigma_engine::ConvolutionBank`: running rate to compiled filters. `ConvolutionBank::prepare(source_rate_hz, channels, rates, preamp)` resamples and compiles for every rate in `rates`, at most two rates at a time (a rate transiently holds about 130 MB for a 2 s IR at 384 kHz), off the loop thread. `TileProcessor::new_with_input(.., Some(&bank))` (and `reconfigure`) builds the stage into the pool from the bank's entry for the pool's running rate; `None` is no stage and no extra latency or allocation. `TileProcessor::latency(raw_dsd)` returns the `PipelineLatency` (input, convolution, cascade, total: seconds and output samples). `OfflinePipeline::with_convolution(&bank)` is the offline entry.
- The embedder supplies **taps or bytes, not paths**: the engine and DSP layers read no file. Decoding bytes and the shared checks are `audigma_settings::load_convolution_bytes`, behind the non-default `ir-files` feature (which also pulls in the hashing the path loader uses); `load_convolution` adds path resolution, the size cap and pins, and is what the daemon calls.

An embedder that rebuilds its pools builds the bank once, off its real-time threads, for the running rates it can meet (`PipelineTopology::reachable_intermediate_rates(&settings)` lists them for a configuration), and shares it by `Arc`.

## 11. Cost

Measured on the reference machine (AMD Ryzen AI 7 350, x86-64; the setup of [docs/benchmarks](../benchmarks/benchmark.reference.md)), pinned to one core, with `measure_harness --mode benchmark-convolution --pin` for the stage alone and `--mode benchmark-pipeline --input I --output O --phase minimum --apodization 20000 --order 7 --pin --convolution SECONDS` for the whole pipeline (one channel, `dsp_threads = "inline"`). The machine carried a background load (load average 2.0 to 2.3), so maxima and p99.9 values are good to a few percent only.

**Per unit.** About **1.0 ns per partition per sample**, that is about $1/B$ ns per tap per sample: 0.0019 ns (B 512), 0.0010 ns (1024), 0.0005 ns (2048), 0.0003 ns (4096). Beside it a fixed cost of about **6.6 to 8.7 ns per sample** (the copies and one forward and one inverse FFT per block).

**One channel, 2 s IR** (stage alone):

| Running rate | Share of a core | Memory (filter + state) | Prepare (one rate, off-thread) |
|---|---:|---:|---:|
| 44.1 kHz | 0.8 % | 2.7 MB | 51 ms |
| 96 kHz | 1.8 % | 5.9 MB | 97 ms |
| 192 kHz | 4.1 % | 11.9 MB | 193 ms |
| 352.8 kHz | 7.7 % | 22 MB | 389 ms |
| 384 kHz | 9.0 % | 24 MB | 403 ms |

- The worst p99.9 of a 256-sample tile at the running rate was 31 to 40 % of its budget for a 2 s IR at 352.8 and 384 kHz, and at most 16 % up to 192 kHz; a 1 s IR was 15 to 24 % at 352.8 and 384 kHz.
- **Memory.** About **16 bytes per tap** in the shared filter (spectra of the zero-padded blocks, twice the 8 bytes of the taps themselves) and about **16 bytes per tap** of state per channel, plus about 72 bytes per sample of the block. The filter is built for every reachable rate and shared by the pools; for a 2 s IR it is about half of the figures above per rate, so about 43 MB per channel over all eight PCM rates (an estimate from the per-rate figures). Channels with identical taps (such as a mono file) share one prepared filter, so the filter memory is paid once (each channel still keeps its own state).
- **Prepare.** Resampling from 48 kHz plus compiling, single-threaded per rate; all eight rates take about 1.5 s per channel, at most two rates at once. The peak search transiently holds about 130 MB for a 2 s IR at 384 kHz (one channel at a time).

**Whole pipeline, one channel inline** (heavy configuration: minimum phase, apodization 20 kHz, order 7). p99.9 of the tile budget with no IR, a 1 s IR and a 2 s IR:

| Input → output | No IR | 1 s | 2 s |
|---|---:|---:|---:|
| PCM 44.1 kHz → DSD256 | 16.6 % | 13.2 % | 14.8 % |
| PCM 96 kHz → DSD256 | 15.7 % | 15.5 % | 19.7 % |
| DSD64 → DSD256 | 14.5 % | 22.6 % | 24.0 % |
| PCM 44.1 kHz → DSD512 | 29.6 % | 26.6 % | 29.1 % |
| PCM 96 kHz → DSD512 | 27.3 % | 29.0 % | 31.8 % |
| DSD64 → DSD512 | 29.7 % | 32.1 % | 38.0 % |
| PCM 44.1 kHz → PCM 384 kHz | 0.9 % | 1.5 % | 1.9 % |
| PCM 96 kHz → PCM 384 kHz | 0.2 % | 1.9 % | 3.9 % |
| DSD64 → PCM 384 kHz | 2.2 % | 6.0 % | 10.5 % |

DSD64 → DSD256 falls from 10.1 to 7.5 times real time with a 2 s IR, and DSD64 → DSD512 from 5.3 to 4.5 (both run the stage at 176.4 kHz).

- **With workers** (one per channel) each worker carries one channel's figures: the worst of the table, 38 %, is within the 70 % p99.9 goal.
- **Stereo inline** carries both channels on one thread, which costs less than twice a row because their modulators run as a pair. Measured in stereo (`--channels 2`, a different IR per channel, same heavy configuration, on a quiet machine), p99.9 of the tile budget and throughput:

  | Input → output | No IR | 1 s | 2 s |
  |---|---:|---:|---:|
  | DSD64 → DSD256 | 21.8 % / 6.6x | 30.8 % / 5.2x | 32.4 % / 4.3x |
  | DSD64 → DSD512 | 37.3 % / 3.5x | 49.1 % / 3.0x | 49.7 % / 2.7x |

  All of them meet the goal for stereo on one core (at least 2x real time, p99.9 at most 70 %). Sources that run the stage above 176.4 kHz cost more and were not measured in stereo.

An embedder budgets its own platform from the per-unit figures above.
