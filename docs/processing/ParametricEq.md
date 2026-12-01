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
    - The list's last item, *Import APO / AutoEQ file…*, creates a preset from a file (§9) and selects it in that slot. It asks for the file's path (`~` is the home folder, a relative path starts at the current directory), then for the name, suggested from the file name, with the filter count, the dropped preamp and the first note shown above it. The description is taken from the file name. A file that cannot be read or imported keeps the path open, with the first line it cannot import and the count of the others. A name that exists asks first: *Replace* gives the preset the new filters and description and keeps it in its slots; *Choose another name* goes back to the name. The preset and the slot change as one edit.
  - `convert` and `play` read the slots, and `--eq PRESET|off` / `--eq-overlay PRESET|off` override them. Both commands check the names before any file or device is opened.
  - `audigma configure web` picks the slots the same way, in its form and on its EQ page (see *Editing*).
- **Editing.** The EQ page of `audigma configure web` edits presets: it creates, duplicates, renames and deletes them, and edits each filter's type, frequency, gain, $Q$ and channels.
  - The page's address names the selected preset (`#/eq/<name>`), so a reload keeps it; without a name, or with one that no longer exists, the page selects the primary's preset, then the overlay's, then the first.
  - The preset's name and description show as text; their pencil buttons edit them, Enter or the check button saves, Escape or the cross cancels. A rename also renames the slots that name the preset, in one change. A preset in a slot cannot be deleted.
  - *Import…* creates a preset from an Equalizer APO / AutoEQ file, uploaded, dropped or pasted (§9). The dialog lists the lines it cannot import, or shows the filter count, the dropped preamp and the notes, with an editable name and description. A name that exists is offered as a replace: the preset takes the new filters and description and stays in its slots.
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

Every type is the RBJ *Audio EQ Cookbook* analog prototype, with $s$ normalised to $\omega_0 = 2\pi f_c$ and $A = 10^{\text{gain\_db}/40}$. $Q$ is the cookbook's $Q$ for **every** type, the shelves included. APO/AutoEQ `LSC`/`HSC` filters with a $Q$ carry this $Q$, so they map 1:1; APO's corner-frequency `LS`/`HS` are converted (§9). The default $Q = 1/\sqrt{2}$ is the cookbook's shelf slope $S = 1$, and Butterworth for the passes. With $D(s) = s^2 + s/Q + 1$:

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

## 9. Import from Equalizer APO / AutoEQ

An Equalizer APO configuration text, such as an AutoEQ `ParametricEQ.txt` or a squig.link `Filters.txt` export, can be turned into a preset. The import writes an ordinary inline preset; nothing refers to the file afterwards. The rules follow Equalizer APO's [configuration reference](https://sourceforge.net/p/equalizerapo/wiki/Configuration%20reference/) and, where it is silent (defaults, corner shelves), its filter parser (`filters/BiQuadFilterFactory.cpp`, `BiQuadFilter.cpp`).

- **All or nothing.** Every line that cannot be imported is reported with its line number, and nothing is imported.
- **Accepted lines:**
  - blank lines and `#` comments;
  - `Preamp: <x> dB`: reported with the channels it applied to, and dropped, because the auto-preamp (§5) replaces it;
  - `Filter[ n]: ON|OFF <type> … Fc <f> Hz [Gain <g> dB] [Q <q> | BW Oct <n>]`, the number `n` optional and not interpreted. An `OFF` filter, and REW's `ON None` placeholder, are skipped with a note;
  - `Channel: <names>`.

  Every other command (`Include`, `Device`, `GraphicEQ`, `Convolution`, `Copy`, `Delay`, `Stage`, `Eval`, `If`, …) and any other line is rejected. Keywords are case-insensitive. On `Filter` lines a decimal comma is read as a point, and, as in APO, an `Fc` of five or more characters whose fourth-last is a point is read with that point as a thousands separator (`1.000` is 1000 Hz; Room EQ Wizard writes it in some locales).
- **Types:**

  | APO | Preset type | Without $Q$ |
  |---|---|---|
  | `PK`, `PEQ`, `Modal` | `peaking` | rejected |
  | `LSC`, `HSC` | `low-shelf`, `high-shelf` | slope $S = 0.9$ |
  | `LS`, `HS` | `low-shelf`, `high-shelf`, converted from a corner frequency | slope $S = 0.9$ |
  | `LP`, `LPQ`, `HP`, `HPQ` | `low-pass`, `high-pass` | $1/\sqrt2$ |
  | `NO` | `notch` | 20 (APO's default is 30, above the maximum; a note says so) |
  | `AP` | `all-pass` | rejected |

  `BP` (APO's band-pass), `IIR` and unknown types are rejected. A `Gain` on a type without gain is dropped with a note, as APO ignores it.
- **Bandwidth.** `BW Oct n` (peaking, passes, notch, all-pass) becomes $Q = 1 / \big(2\sinh(\tfrac{\ln 2}{2}\,n)\big)$, the analog relation between bandwidth and $Q$.
- **Shelf slope.** A shelf may give its slope instead of $Q$, in dB per octave right after the type (`LSC 10.8 dB`, `LS 6dB`): $S = \text{slope}/12$. With $A = 10^{g/40}$ the cookbook converts the two as
  $$Q = \frac{1}{\sqrt{(A + 1/A)(1/S - 1) + 2}}, \qquad S = \frac{1}{(1/Q^2 - 2)/(A + 1/A) + 1}.$$
  A slope too steep for the gain (no real $Q$) is rejected. A slope together with $Q$ is rejected too, as ambiguous.
- **Corner-frequency shelves.** APO's `LS`/`HS` without `C` take $f_c$ as a corner frequency (the Behringer DCX2496 convention), while audigma's shelves, like `LSC`/`HSC`, are centred at $f_c$. The import moves the frequency as APO does: with $S$ from the slope, from the given $Q$, or 0.9,
  $$f_\text{centre} = f_c \cdot 10^{|g|/(80 S)} \;\text{(LS)}, \qquad f_\text{centre} = f_c / 10^{|g|/(80 S)} \;\text{(HS)}.$$
  For example, `ON LS Fc 300 Hz Gain 5.0 dB` becomes a `low-shelf` at 352.019 Hz with $Q = 0.669426$. Converted values are rounded to 6 significant digits; values copied from the file are kept as written.
- **Channels.** `Channel:` applies to the following filters until the next `Channel:`. The names map to position tokens: `L`→`FL`, `R`→`FR`, `C`→`FC`, and `LFE`, `RL`, `RR`, `RC`, `SL`, `SR` unchanged; `all` selects every channel again. A selection that covers every position of `input.channel_positions` gives no `channels` key. Rejected: a name whose token is not in `input.channel_positions`, channel numbers (`Channel: 2`), unknown names.
- **Limits.** Every filter is checked against the limits of §2; a value outside them is rejected with its line. More than 32 `ON` filters are rejected with the count.
- **Naming.** From a file name, the preset name is suggested as the stem in lowercase, with a trailing `ParametricEQ` or `Filters` removed (after a space, `_` or `-`, or capitalised in a CamelCase name: `HD650ParametricEQ`), runs of other characters as `-`, cut to 32 characters (`Sennheiser HD 650 ParametricEQ.txt` → `sennheiser-hd-650`; `preset` when nothing is left), and the description as the same stem as written (`Sennheiser HD 650`). Pasted text gets no suggestion.
- **Where.** The EQ page of `audigma configure web` imports an uploaded, dropped or pasted file (§2 *Editing*); `audigma configure tui` imports a file by its path, from a slot's preset list (§2 *Selection surfaces*), and reads UTF-8 text files of at most 1 MiB.
