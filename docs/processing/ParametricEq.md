# Parametric EQ

A per-channel parametric EQ ahead of the interpolation cascade, for headphone or speaker correction and tone adjustments. It works on every source, DSD included, and it never reduces the modulator's headroom: an automatic preamp keeps the chain from adding gain at any frequency. Presets are defined in the config and selected through two slots, live from the CLI or the tray, and offline in `convert` and `play`.

This document holds the EQ's transfer functions, configuration semantics and edge behavior. Its position in the pipeline is listed in `Design.md §3.4`, and its place in the headroom budget in `Design.md §4.4`. The measured fidelity is in [measurements/equalizer.md](../measurements/equalizer.md).

---

## 1. Position and running rate

- The EQ runs per channel in 64-bit float, after the user volume, gains and low-rate SRC/ASRC, and before the DC blocker (`Design.md §3.4`).
- It runs at the **cascade input rate** (the *running rate*): the rate the half-band cascade starts from. That rate depends on the source and the target, for example:
  - 44.1 kHz for a 44.1 kHz FLAC played to DSD256: the source rate, because no decimation or SRC runs;
  - 176.4 kHz for a DSD64 source, after DSD decimation.

  `audigma config explain --input-rate HZ` prints the running rate for a given input rate.
- Every chain is compiled for its running rate. A rate switch recompiles it.
- With no slot set, with `enabled = false`, or with only flat filters, there is no EQ stage at all. The output is then bit-identical to a configuration without `[eq]`.

## 2. Configuration (`[eq]`)

```toml
[eq]
enabled = true          # default true; false bypasses the EQ and keeps the slots
primary = "hd650"       # a preset name or "off"; a missing key is off
overlay = "warm"        # a preset name or "off"; a missing key is off

[eq.presets.hd650]
description = "Sennheiser HD 650"   # optional, one line; the tray shows it

[[eq.presets.hd650.filters]]
type = "low-shelf"      # see §3
freq_hz = 105
gain_db = 5.5
q = 0.7                 # optional, default 1/√2

[[eq.presets.hd650.filters]]
type = "peaking"
freq_hz = 2000
gain_db = -2
channels = ["FL"]       # optional, default every channel
```

- **Presets** live inline in the config, as a table keyed by name. A name is 1 to 32 characters of `A-Z a-z 0-9 _ -`. `off` is reserved, because as a slot value it means the slot is off.
- **Slots.** `primary` (for example a transducer correction) and `overlay` (for example a content or taste EQ) each name a preset or `off`. A missing key and `"off"` mean the same, and switching between the two is no change.
  - An overlay that names the primary's preset is ignored, with a warning.
  - A slot naming an undefined preset is an error, and the message lists the defined presets.
- **Filter keys and limits:**

  | Key | Values |
  |---|---|
  | `type` | `peaking`, `low-shelf`, `high-shelf`, `low-pass`, `high-pass`, `notch`, `all-pass` |
  | `freq_hz` | 10 to 20 000 |
  | `q` | 0.1 to 20, default $1/\sqrt{2}$ |
  | `gain_db` | −30 to +20; required for `peaking` and the shelves, rejected for the other types |
  | `channels` | position tokens of `input.channel_positions`; default every channel; an empty list is rejected |

  A preset holds at most 32 filters, so a channel's chain (primary plus overlay) holds at most 64 sections. A preset with no filters is valid and flat.
- **Channels follow the label, not the slot.** `channels = ["FL"]` applies to the channel whose position is `FL`, wherever it sits in `input.channel_positions`. A remapped `["FR", "FL"]` therefore keeps a left-ear correction on the left ear.
  - Every token of every preset, selected or not, must be one of `input.channel_positions`. A preset can be selected at runtime, so a bad token fails `config check`, not a later selection.
  - Offline is stereo `FL`/`FR` (`Design.md §3.4`).
- **Tier.** Every key is `live`: edits, slot changes and `enabled` apply while playing, through the crossfade (§6).
- **Selection surfaces:**
  - `audigma set eq PRESET|off` and `audigma set eq-overlay PRESET|off` change the running configuration (`Design.md §7`). The change is applied like `config apply`, leaves the state `unsaved`, and does not write the file.
  - The tray's *EQ* and *EQ overlay* submenus do the same.
  - `audigma configure tui` (with or without `--live`) picks a slot's preset from a list of the defined presets and `off`; with `--live` the change is applied like any other edit.
  - `convert` and `play` read the slots, and `--eq PRESET|off` / `--eq-overlay PRESET|off` override them. Both commands check the names before any file or device is opened.
  - `audigma configure web` picks the slots the same way, in its form and on its EQ page (see *Editing*).
- **Editing.** The EQ page of `audigma configure web` edits presets: it creates, duplicates, renames and deletes them, and edits each filter's type, frequency, gain, $Q$ and channels.
  - A rename also renames the slots that name the preset, in one change. A preset in a slot cannot be deleted.
  - Numbers step with buttons, the arrow keys or the mouse wheel: frequency and $Q$ in fractions of an octave, gain in 0.1 dB; Alt makes the step finer, Shift coarser.
  - A filter's channel buttons show where it applies: `All`, or the lit positions. From `All`, a position makes the filter apply to it alone; another position adds it, and clicking a lit one removes it. A filter that covers every position, or none any more, applies to all channels again. Plots and buttons name channels by their `input.channel_positions` tokens (`FL`, `FR`).
  - Two plots show the analog prototype magnitude (§3) without the preamp: the selected preset on its own, and the slots as selected now (primary dashed, overlay dotted, the combined chain solid), per channel or for all. Each shows its auto-preamp (§5), computed at 384 kHz, so it does not change with the source; the daemon's value can differ slightly at lower running rates. A filter the configuration would refuse is left out of the curves and marked.
  - On the preset's plot, each filter has a numbered handle at its frequency and gain (at 0 dB for types without gain), colored by its channel when it applies to one channel; a filter left out of the curve has a hollow handle. Selecting a handle selects its row in the table, and the other way round.
  - Dragging a handle changes frequency and gain, the mouse wheel over it changes $Q$, the arrow keys move the selected filter (Alt finer, Shift coarser, as above) and Delete removes it. A click on a handle opens a panel with every field of the filter. A double-click on the empty plot adds a `peaking` filter there with $Q = 1/\sqrt{2}$, for the channel shown or for all channels.
  - With `--live`, edits are applied like the other keys, about 200 ms after a change; while edits keep coming (quick steps, a drag), about every 200 ms.
- **Reporting:**
  - `config explain` prints the running rate, the presets that run, the peak gain, the auto-preamp, and a warning per clamped filter (§4) naming its key. JSON output has an `eq` object, `null` when there is no chain.
  - `status` and the `eq_apply` event are in [Telemetry.md](../Telemetry.md).

## 3. Filter types and the Q convention

Every type is the RBJ *Audio EQ Cookbook* analog prototype, with $s$ normalised to $\omega_0 = 2\pi f_c$ and $A = 10^{\text{gain\_db}/40}$. $Q$ is the cookbook's $Q$ for **every** type, the shelves included. APO/AutoEQ `LSC`/`HSC` filters carry this $Q$, so they map 1:1. The default $Q = 1/\sqrt{2}$ is the cookbook's shelf slope $S = 1$, and Butterworth for the passes. With $D(s) = s^2 + s/Q + 1$:

| Type | $H(s)$ |
|---|---|
| `peaking` | $\dfrac{s^2 + s\,A/Q + 1}{s^2 + s/(AQ) + 1}$ |
| `low-shelf` | $A\,\dfrac{s^2 + s\sqrt{A}/Q + A}{A s^2 + s\sqrt{A}/Q + 1}$ |
| `high-shelf` | $A\,\dfrac{A s^2 + s\sqrt{A}/Q + 1}{s^2 + s\sqrt{A}/Q + A}$ |
| `low-pass` | $1/D(s)$ |
| `high-pass` | $s^2/D(s)$ |
| `notch` | $(s^2 + 1)/D(s)$ |
| `all-pass` | $(s^2 - s/Q + 1)/D(s)$ |

A `peaking` or shelf filter at 0 dB has no effect and is dropped when the chain is compiled. A chain with nothing left is no chain (§1).

## 4. Fidelity: the analog magnitude at every running rate

- **Target.** Each realised section reproduces the **magnitude of its analog prototype** at the running rate, up to the tolerances below. It does not use the bilinear transform: the EQ often runs at the source rate, and with the bilinear transform the same preset would sound different above about 10 kHz on a 44.1 kHz FLAC than on a DSD64 file (whose EQ runs at 176.4 kHz). The phase is not specified, except that `all-pass` has a magnitude of exactly 1 and `notch` has zeros exactly at $f_c$ (an infinitely deep null).
- **Difference from APO.** Equalizer APO and most PC EQs use the bilinear transform at the source rate. Near the source Nyquist, audigma therefore deliberately differs from them: a 44.1 kHz high shelf follows the analog curve here, while APO's is compressed towards 22.05 kHz.
- **Corner clamp.** At the running rate $f_s$, a corner above $0.45\,f_s$ is designed at $0.45\,f_s$, for example above 19 845 Hz at 44.1 kHz. `config explain` warns for each filter this affects, by key path. At 48 kHz and above, the 20 kHz maximum is below the clamp.
- **Measured tolerance.** The worst error against the prototype over a matrix of every type, $f_c$ from 25 Hz to 20 kHz, $Q$ from 0.1 to 20 and gains of −12, +6 and +12 dB, with points where the prototype is below −60 dB excluded:

  | Running rate | 20 Hz–10 kHz | 20 Hz–20 kHz | 20 kHz–Nyquist |
  |---|---:|---:|---:|
  | 44.1 kHz | 3.5 dB | 9.5 dB | 15 dB |
  | 48 kHz | 1.25 dB | 5.5 dB | 11 dB |
  | 88.2 kHz | 0.1 dB | 0.35 dB | 3 dB |
  | 176.4 kHz | – | 0.07 dB | 1.5 dB |
  | 352.8 / 384 kHz | – | 0.02 dB | 1.5 dB |

  The large figures at 44.1 and 48 kHz all come from corners of 10 to 20 kHz, close to Nyquist, where a second-order section cannot follow the prototype closely. A `peaking` filter stays within 0.44 dB in 20 Hz–20 kHz even at 44.1 kHz. [measurements/equalizer.md](../measurements/equalizer.md) has the per-type figures and reruns them.

## 5. Slots, chain and auto-preamp

- **One chain per channel.** The primary's and the overlay's filters that apply to a channel run as one chain. LTI sections commute, so the order is irrelevant; "primary" and "overlay" are labels.
- **Auto-preamp.** Each compiled chain carries one gain, applied inside the stage:
  $$\text{preamp\_db} = \min\Big(0,\; -\max_{c,\,f}\, 20\log_{10}\lvert H_c(f)\rvert\Big)$$
  The maximum is taken over every channel $c$ and over $f$ from DC to the running Nyquist, on the realised digital chain.
  - The search starts at DC because a low shelf boosted near 10 Hz keeps rising below it.
  - It runs up to Nyquist because a high shelf's ultrasonic plateau counts too: the modulator sees it.
  - A cut-only chain gets 0 dB. A chain that boosts somewhere plays quieter overall by its peak boost, which is expected and makes for an honest A/B.
- **Combined, not per slot.** Primary and overlay share one preamp, which is never larger than the sum of separate ones: a correction cut and an overlay boost at the same frequency cancel instead of costing headroom twice.
- **Headroom.** Because the stage never adds gain, the EQ needs no term in the headroom inequality of `Design.md §4.4`. A user who wants a different level uses `[gain]`. There is no preamp key.
- **Library preamp mode.** An embedder can compile a chain with a fixed preamp instead of the automatic one, for example to fold the EQ peak into a ReplayGain budget. The compiled chain reports both its peak gain and the preamp it applies. With a fixed preamp, headroom is the embedder's responsibility, and the overload policy remains the backstop. The daemon and the offline commands always use the automatic preamp.

## 6. Live changes

- **Crossfade.** Every change of the running chain (a preset edit, a slot change, `enabled`) crossfades over **20 ms** from the old compensated chain to the new one. The two run in parallel and are mixed linearly in amplitude: $y = (1-w)\,y_\text{old} + w\,y_\text{new}$, with $w$ rising from 0 to 1.
  - A mix of two compensated chains never exceeds the louder of them, so a live boost cannot overload the modulator during the fade.
  - The new chain starts from zero state, so its transient settles under the fade-in while the old chain carries the signal. A 40 Hz, $Q$ 10, +10 dB switch has no audible thump.
- **Bypass.** `enabled = false`, and a change to or from no chain, fade between the chain and the unprocessed signal the same way.
- **Daemon policy.**
  - A change starts its fade at the next block.
  - A newer change arriving during a fade waits for that fade to finish, and only the newest waiting change runs: intermediate ones are skipped.
  - Selecting the chain that already runs does nothing.
  - A rate switch or rebuild starts the new pipeline with the chain compiled for its rate, without a fade, because the pipeline is drained and silent then.
- **Embedders** drive the same mechanism themselves. A fade can start at any sample of a block and continue across blocks. When it starts is the caller's choice: for example, a player can make it end exactly at a gapless track boundary. `TileProcessor` reports the delay of its input stage (decimation, rational SRC) in running-rate samples, so a caller can place a change relative to an input frame. It also reports the fade length in samples. Under ASRC only the nominal delay is known.

## 7. Offline

- `convert` and `play` compile the chain once, for offline stereo `FL`/`FR` at the running rate, with the automatic preamp, and print it in their report.
- Two-pass peak analysis (`Design.md §4.4`) runs the EQ in pass 1, so the measured peak includes it.
- The DSD quality anchors (`Design.md §8` item 6) hold with a boosting preset at its auto-preamp at DSD64/128/256, both families and both modulator orders, with no overload. A 0 dBFS tone at the EQ's peak frequency is included.

## 8. Cost

A section costs about **5.0 ns per sample** on the reference machine (x86-64, `docs/benchmarks`), the same whether it runs alone or as half of a crossfade.
- A full chain of 64 sections therefore costs about 0.32 µs per sample at the running rate, and twice that during a fade.
- Measured with a full fade at running rates up to 192 kHz, the worst p99.9 block time was 36 % of the tile budget (DSD64 source to DSD512, running at 176.4 kHz). Extrapolated from the per-section cost, a full fade at a 384 kHz running rate adds about 25 % of the tile budget, for about 48 % in total at DSD512.
- An embedder can budget its own platform from the per-section figure.
