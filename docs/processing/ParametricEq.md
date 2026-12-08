# Parametric EQ

A per-channel parametric EQ ahead of the interpolation cascade, for headphone or speaker correction and tone adjustments. It works on every source, DSD included, and it never reduces the modulator's headroom: an automatic preamp keeps the chain from adding gain at any frequency. Presets are defined in the config and selected through two slots, live from the CLI or the tray, and offline in `convert` and `play`.

The EQ runs in one of two phases, set by `[eq] phase`. **Minimum phase** (the default) realises each filter as an IIR section: no added delay, and the phase shifts around each filter as in an analog equalizer (§3 to §8). **Linear phase** realises the same magnitude as a symmetric FIR: no phase shift and no group-delay distortion, at the price of about 0.2 s of delay and pre-ringing before transients (§11). The two differ in phase only; a preset sounds the same in level.

This document holds the EQ's transfer functions, configuration semantics and edge behavior. Its position in the pipeline is listed in `Design.md §3.4`, and its place in the headroom budget in `Design.md §4.4`. The measured fidelity is in [measurements/equalizer.md](../measurements/equalizer.md) (minimum phase) and [measurements/equalizer_linear.md](../measurements/equalizer_linear.md) (linear phase).

---

## 1. Position and running rate

- The EQ runs per channel in 64-bit float, after the user volume, gains and low-rate SRC/ASRC, and before the DC blocker (`Design.md §3.4`).
- It runs at the **cascade input rate** (the *running rate*): the rate the half-band cascade starts from. That rate depends on the source and the target, for example:
  - 44.1 kHz for a 44.1 kHz FLAC played to DSD256: the source rate, because no decimation or SRC runs;
  - 176.4 kHz for a DSD64 source, after DSD decimation.

  `audigma config explain --input-rate HZ` prints the running rate for a given input rate.
- Every chain is compiled for its running rate. A rate switch recompiles it.
- With no slot set, with `enabled = false`, or with only flat filters, there is no EQ chain. In minimum phase there is then no EQ stage at all, and the output is bit-identical to a configuration without `[eq]`. In linear phase the stage remains as a pure delay (§11.4).

## 2. Configuration (`[eq]`)

```toml
[eq]
enabled = true          # default true; false bypasses the EQ and keeps the slots
phase = "minimum"       # "minimum" (default) or "linear" (§11); applies to every preset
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
- **Graphical presets.** `graphical = <layout>` fixes a preset's filter types, frequencies and $Q$s to a band layout, so only the gains are set (§10).
- **Channels follow the label, not the slot.** `channels = ["FL"]` applies to the channel whose position is `FL`, wherever it sits in `input.channel_positions`. A remapped `["FR", "FL"]` therefore keeps a left-ear correction on the left ear.
  - Every token of every preset, selected or not, must be one of `input.channel_positions`. A preset can be selected at runtime, so a bad token fails `config check`, not a later selection.
  - Offline is stereo `FL`/`FR` (`Design.md §3.4`).
- **Tier.** Every key is `live` except `phase`: edits, slot changes and `enabled` apply while playing, through the crossfade (§6). `phase` rebuilds the pipeline at the current input rate (a short gap).
- **Selection surfaces:**
  - `audigma set eq PRESET|off` and `audigma set eq-overlay PRESET|off` change the running configuration (`Design.md §7`). The change is applied like `config apply`, leaves the state `unsaved`, and does not write the file.
  - The tray's *EQ* and *EQ overlay* submenus do the same.
  - `audigma configure tui` (with or without `--live`) picks a slot's preset from a list of the defined presets and `off`; with `--live` the change is applied like any other edit.
    - The list's last item, *Import APO / AutoEQ file…*, creates a preset from a file (§9) and selects it in that slot. It asks for the file's path (`~` is the home folder, a relative path starts at the current directory), then for the name, suggested from the file name, with the filter count, the dropped preamp and the first note shown above it. The description is taken from the file name. A file that cannot be read or imported keeps the path open, with the first line it cannot import and the count of the others. A name that exists asks first: *Replace* gives the preset the new filters and description and keeps it in its slots; *Choose another name* goes back to the name. The preset and the slot change as one edit.
  - `convert` and `play` read the slots, and `--eq PRESET|off` / `--eq-overlay PRESET|off` override them. Both commands check the names before any file or device is opened.
  - `audigma configure web` picks the slots the same way, in its form and on its EQ page (see *Editing*).
- **Editing.** The EQ page of `audigma configure web` edits presets: it creates, duplicates, renames and deletes them, and edits each filter's type, frequency, gain, $Q$ and channels. A graphical preset (§10) shows a slider bank instead (below).
  - The page's address names the selected preset (`#/eq/<name>`), so a reload keeps it; without a name, or with one that no longer exists, the page selects the primary's preset, then the overlay's, then the first.
  - The preset's name and description show as text; their pencil buttons edit them, Enter or the check button saves, Escape or the cross cancels. A rename also renames the slots that name the preset, in one change. A preset in a slot cannot be deleted. *Duplicate* copies the preset as it is, `graphical` included.
  - *Add…* asks for the new preset's name (a unique one is suggested and refused names are explained as it is typed), an optional description and its kind: *Parametric* (no filters) or *Graphical*, with a list of the layouts, each with its band count and range. A graphical preset starts with every band at 0 dB. The dialog's *Import…* opens the import dialog instead. The layout of an existing preset cannot be changed; a new preset is made instead.
  - *Import…* creates a preset from an Equalizer APO / AutoEQ file, uploaded, dropped or pasted (§9). The dialog lists the lines it cannot import, or shows the filter count, the dropped preamp and the notes, with an editable name and description. A name that exists is offered as a replace: the preset takes the new filters and description and stays in its slots.
  - Numbers step with buttons, the arrow keys or the mouse wheel: frequency and $Q$ in fractions of an octave, gain in 0.1 dB; Alt makes the step finer, Shift coarser.
  - A filter's channel buttons show where it applies: `All`, or the lit positions. From `All`, a position makes the filter apply to it alone; another position adds it, and clicking a lit one removes it. A filter that covers every position, or none any more, applies to all channels again. Plots and buttons name channels by their `input.channel_positions` tokens (`FL`, `FR`).
  - Two plots show the analog prototype magnitude (§3) without the preamp: the selected preset on its own, and the slots as selected now (primary dashed, overlay dotted, the combined chain solid), per channel or for all. Each shows its auto-preamp (§5), computed at 384 kHz (at 48 kHz with `phase = "linear"`, §11.3), so it does not change with the source; the daemon's value can differ slightly at lower running rates. A filter the configuration would refuse is left out of the curves and marked.
  - On the preset's plot, each filter has a numbered handle at its frequency and gain (at 0 dB for types without gain), colored by its channel when it applies to one channel; a filter left out of the curve has a hollow handle. Selecting a handle selects its row in the table, and the other way round.
  - Dragging a handle changes frequency and gain, the mouse wheel over it changes $Q$, the arrow keys move the selected filter (Alt finer, Shift coarser, as above) and Delete removes it. A click on a handle opens a panel with every field of the filter. A double-click on the empty plot adds a `peaking` filter there with $Q = 1/\sqrt{2}$, for the channel shown or for all channels.
  - With `--live`, edits are applied like the other keys, about 200 ms after a change; while edits keep coming (quick steps, a drag), about every 200 ms.
- **Graphical presets in the editor.** A graphical preset shows one vertical slider per band, evenly spaced in band order, labelled with its frequency (`31.5`, `1.25k`; shelves marked `LS`/`HS`), its gain above it. The bank is centred and spaced more tightly the more bands it has; when it is wider than the page, it scrolls sideways.
  - A slider spans ±12 dB, which is also the limit of a graphical `gain_db` (§10). A preset with a gain beyond it is a broken one (below).
  - A press on the track sets the gain there, and dragging moves it; a press on the slider's knob grabs it without moving it. The arrow keys and the mouse wheel step it by 0.1 dB, Alt finer, Shift coarser; a step never leaves the ±12 dB range. A double-click or the button under the slider returns it to 0 dB.
  - The first change writes the complete preset: every band of the layout, 0 dB ones included, with `type`, `freq_hz`, `gain_db` (the slider) and its exact `q` (§10 *Writers*). Opening a preset writes nothing.
  - Above the bank, the preset's auto-preamp (§5) and *Show curve*, which shows the plot of the realised curve under the bank (without handles); the page remembers the choice. The curve is the realised response of the compensated sections (§10.2), which follows the sliders only to the accuracy of the layout's table.
  - *Convert to parametric*, after a confirmation, replaces the sliders by the sections that run: the compensated gains rounded to 0.01 dB (§10.2), each with its band's exact $Q$, sections at 0 dB left out, and removes `graphical`. The server computes them, so the sound does not change. The preset then shows the parametric editor.
  - A preset whose filters do not match its layout, or with a slider beyond ±12 dB, shows no sliders: it lists the errors and offers *Convert to parametric*, which keeps its filters as written (each gaining its band's $Q$ where omitted). (The page cannot load a configuration with such a preset; it can only arise in an edited draft.)
- **Reporting:**
  - `config explain` prints the running rate, the presets that run, each with its layout when it is graphical (`primary tone (graphical 10)`, §10), the peak gain, the auto-preamp, the phase (`EQ Phase:`; `phase` in JSON), and a warning per clamped filter (§4) or, in linear phase, per filter with a caveat (§11.2), naming its key. JSON output has an `eq` object, `null` when there is no chain; its `primary_graphical` and `overlay_graphical` hold the layout as written in the config, or `null`.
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

- **Target.** (Minimum phase; the linear-phase accuracy is in §11.2.) Each realised section reproduces the **magnitude of its analog prototype** at the running rate, up to the tolerances below. It does not use the bilinear transform: the EQ often runs at the source rate, and with the bilinear transform the same preset would sound different above about 10 kHz on a 44.1 kHz FLAC than on a DSD64 file (whose EQ runs at 176.4 kHz). The phase is not specified, except that `all-pass` has a magnitude of exactly 1 and `notch` has zeros exactly at $f_c$ (an infinitely deep null).
- **Difference from APO.** Equalizer APO and most PC EQs use the bilinear transform at the source rate. Near the source Nyquist, audigma therefore deliberately differs from them: a 44.1 kHz high shelf follows the analog curve here, while APO's is compressed towards 22.05 kHz.
- **Corner clamp** (minimum phase; linear phase has none, §11.1). At the running rate $f_s$, a corner above $0.45\,f_s$ is designed at $0.45\,f_s$, for example above 19 845 Hz at 44.1 kHz. `config explain` warns for each filter this affects, by key path. At 48 kHz and above, the 20 kHz maximum is below the clamp.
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
  The maximum is taken over every channel $c$ and over $f$ from DC to the running Nyquist, on the realised digital chain (in linear phase, on the realised FIR, §11.3).
  - The search starts at DC because a low shelf boosted near 10 Hz keeps rising below it.
  - It runs up to Nyquist because a high shelf's ultrasonic plateau counts too: the modulator sees it.
  - A cut-only chain gets 0 dB. A chain that boosts somewhere plays quieter overall by its peak boost, which is expected and makes for an honest A/B.
- **Combined, not per slot.** Primary and overlay share one preamp, which is never larger than the sum of separate ones: a correction cut and an overlay boost at the same frequency cancel instead of costing headroom twice.
- **Headroom.** Because the stage never adds gain, the EQ needs no term in the headroom inequality of `Design.md §4.4`. A user who wants a different level uses `[gain]`. There is no preamp key.
- **Library preamp mode.** An embedder can compile a chain with a fixed preamp instead of the automatic one, for example to fold the EQ peak into a ReplayGain budget. The compiled chain reports both its peak gain and the preamp it applies. With a fixed preamp, headroom is the embedder's responsibility, and the overload policy remains the backstop. The daemon and the offline commands always use the automatic preamp.

## 6. Live changes

- **Crossfade.** Every change of the running chain (a preset edit, a slot change, `enabled`) crossfades over **20 ms** from the old compensated chain to the new one. The two run in parallel and are mixed linearly in amplitude: $y = (1-w)\,y_\text{old} + w\,y_\text{new}$, with $w$ rising from 0 to 1.
  - A mix of two compensated chains never exceeds the louder of them, so a live boost cannot overload the modulator during the fade.
  - In minimum phase the new chain starts from zero state, so its transient settles under the fade-in while the old chain carries the signal. A 40 Hz, $Q$ 10, +10 dB switch has no audible thump. Linear phase differs (§11.5).
- **Bypass.** `enabled = false`, and a change to or from no chain, fade between the chain and the unprocessed signal the same way.
- **Daemon policy.**
  - A change starts its fade at the next block.
  - A newer change arriving during a fade waits for that fade to finish, and only the newest waiting change runs: intermediate ones are skipped.
  - Selecting the chain that already runs does nothing.
  - A rate switch or rebuild starts the new pipeline with the chain compiled for its rate, without a fade, because the pipeline is drained and silent then.
- **Embedders** drive the same mechanism themselves. A fade can start at any sample of a block and continue across blocks. When it starts is the caller's choice: for example, a player can make it end exactly at a gapless track boundary. `TileProcessor` reports the delay of its input stage (decimation, rational SRC) in running-rate samples, so a caller can place a change relative to an input frame. It also reports the fade length in samples. Under ASRC only the nominal delay is known.

## 7. Offline

- `convert` and `play` compile the chain once, for offline stereo `FL`/`FR` at the running rate, with the automatic preamp, and print it in their report. With `phase = "linear"` the output keeps its length and alignment: the stage's delay is discarded at the start and flushed at the end.
- Two-pass peak analysis (`Design.md §4.4`) runs the EQ in pass 1, so the measured peak includes it.
- The DSD quality anchors (`Design.md §8` item 6) hold with a boosting preset at its auto-preamp at DSD64/128/256, both families and both modulator orders, with no overload. A 0 dBFS tone at the EQ's peak frequency is included.

## 8. Cost

This is the minimum-phase cost; linear phase is in §11.6.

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

## 10. Graphical presets

A graphical preset is a preset whose filter types, frequencies and $Q$s are fixed by a named **band layout**; only the gains are free. The gains it writes are **sliders**, and the sections that run are derived from all sliders together (§10.2). Once derived, it compiles, preamps, crossfades and costs exactly like any other preset (§3–§8).

```toml
[eq.presets.tone]
graphical = 10

[[eq.presets.tone.filters]]
type = "peaking"
freq_hz = 63
gain_db = 3

[[eq.presets.tone.filters]]
type = "peaking"
freq_hz = 8000
gain_db = -2
```

- **Key.** `graphical` takes a layout name: `4`, `5`, `6`, `7`, `8`, `10`, `15`, `31`, `"10_winamp"` or `"6_spotify"`. A number and its string (`5` and `"5"`) are the same; the number is the written form. Any other value is an error that lists the valid ones. Without the key a preset is parametric.
- **Filters.** Each filter sets one band of the layout:
  - `freq_hz` names the band and must equal its frequency exactly.
  - `type` is still required and must be the band's type, so removing `graphical` leaves a valid parametric preset.
  - `q` may be omitted, which means the band's $Q$ (not $1/\sqrt2$). When present, it must equal the band's $Q$ exactly, to the last digit.
  - `gain_db` is the slider: required, within ±12 dB (error with the key path otherwise). It is the value the response should have at the band; for a shelf, its plateau.
  - `channels` is rejected: a graphical preset applies to every channel.
  - Two filters on the same band are an error. A band without a filter is at 0 dB, and the order of the filters does not matter.

  Errors carry the filter's key path, like every other `[eq]` error. The 32-filter limit holds (layout `31` fits).
- **Writers.** `audigma configure web` keeps `graphical` when it edits a preset, and writes it before `filters`. Its slider bank writes every band of the layout, 0 dB ones included, with the exact $Q$, on creation and on the first change, so converting to parametric never changes the sound (§2 *Graphical presets in the editor*); a hand-written preset that omits bands or `q` is completed at that first change. An APO/AutoEQ import (§9) never produces `graphical`; replacing a graphical preset by an import makes it parametric.
- **Removing `graphical` by hand changes the sound** (the sliders become section gains); *Convert to parametric* is the way that keeps it.
- **`6_spotify` is plain**: its sliders are its section gains, since AutoEQ's Spotify presets assume plain filters with exactly AutoEQ's $Q$s. Every other layout is compensated.
- **Reporting.** `config explain` names the layout next to each preset that runs (§2 *Reporting*); a clamped-filter warning of a graphical preset names `eq.presets.<name>.graphical`. `status` and the `eq_apply` event are unchanged.

### 10.1 Layouts

Peaking bands are `P`, shelves `LS`/`HS`; $Q$ is shown to three decimals here. The exact values are in `tools/design/graphic_designs.json`; an explicit `q` must use them.

| Layout | Bands (type, Hz, $Q$) |
|---|---|
| `4` | LS 80 0.475, P 311 0.5, P 2472 0.5, HS 10000 0.487 |
| `5` | LS 80 0.87, P 167 0.649, P 741 0.5, P 3897 0.5, HS 10000 0.596 |
| `6` | LS 80 0.9, P 161 0.688, P 626 0.624, P 1838 0.784, P 5330 0.561, HS 10000 0.9 |
| `7` | LS 80 0.9, P 157 0.718, P 525 0.697, P 1079 0.969, P 1949 0.707, P 5382 0.57, HS 10000 0.9 |
| `8` | LS 80 0.9, P 159 0.681, P 448 0.841, P 846 1.364, P 1279 1.64, P 1958 0.807, P 5332 0.558, HS 10000 0.9 |
| `10` | P at the ISO 266 octave centres 31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000; $Q$ 0.840 |
| `15` | P at every other ISO 266 third-octave centre: 25, 40, 63, 100, 160, 250, 400, 630, 1000, 1600, 2500, 4000, 6300, 10000, 16000; $Q$ 1.232 |
| `31` | P at the ISO 266 third-octave centres from 20 Hz to 20 kHz; $Q$ 2.481 |
| `10_winamp` | P at 70 1.687, 180 0.5, 320 1.077, 600 1.318, 1000 0.68, 3000 0.57, 6000 0.717, 12000 1.576, 14000 4.446, 16000 10.577 |
| `6_spotify` | P at 60 1.06, 150 1.01, 400 1.01, 1000 1.08, 2400 1.07, 15000 0.48 |

- **Names describe band layouts only.** `10_winamp` uses Winamp's band frequencies (70, 180, 320 Hz…, from Winamp's documentation; its skin labels 60/170/310 are not the real centres) with $Q$s designed here, since Winamp's EQ is proprietary. `6_spotify` uses Spotify's frequencies with the $Q$s of AutoEQ's fit to Spotify's measured output (AutoEq wiki, *Custom Parametric EQ*), the values AutoEQ's Spotify presets assume. Neither claims to sound identical to the app.
- **Shelf layouts.** `4`–`8` put a low shelf at 80 Hz and a high shelf at 10 kHz around peaking bands. A shelf's slider sets its plateau: at its frequency a shelf has half its gain (§3). The 20 kHz band of `31` is above the corner clamp at 44.1 kHz (§4), so `config explain` warns for it at that rate.

### 10.2 Compensation and design

Neighbouring bands overlap, so a section's gain does not set the response at its band: with every slider at +6 dB, plain sections at +6 dB would give far more. A compensated layout therefore treats the sliders as a target curve and fits the sections to it.

- **Target.** The curve $t(f)$ through the sliders: a monotone cubic (PCHIP, scipy `PchipInterpolator` semantics, end derivatives included) over log-frequency through the slider values at the knots, flat beyond the end knots. The knots are the band frequencies; for layouts with shelves, the shelf knots sit half an octave outward (on the plateau).
- **Control points.** The knots, the log midpoints between neighbouring knots, and, for layouts with shelves, 20 Hz and 20 kHz.
- **Fit.** The section gains $g$ (dB) minimise $\lVert B(g)\,g - t\rVert_2$ over the control points. Column $i$ of $B$ is band $i$'s analog prototype magnitude in dB (§3, real arithmetic) at its current gain divided by that gain, taken as 1 dB where the gain is below $10^{-3}$ dB. The iteration starts at $g$ = the sliders and runs a fixed 6 times, each time solving the normal equations $B^\top B\,g = B^\top t$. Every section is linearised at its current gain, so the fit follows the true, nonlinear interaction. A gain outside −30…+20 dB is pinned at the limit and the others are re-solved.
- **Rounding.** The resulting gains are rounded to 0.01 dB (half away from zero) before they are compiled. A section that rounds to 0 dB is flat and costs nothing. All sliders at 0 give no section.
- **Not compensated.** `6_spotify`: gains are the sliders.
- **Live.** One slider moves every section; the change crossfades like any other (§6).
- **Headroom.** The auto-preamp (§5) counts the realised sections. A high shelf's ultrasonic plateau is its section gain, not its slider.

The fit is the same definition in `tools/design/design_graphic.py` and in `audigma-dsp` (`GraphicLayout::section_gains`), so results agree to round-off; a unit test checks seven golden slider vectors against the committed JSON.

**Design of the layouts.** The $Q$s (and the inner frequencies of `4`–`8`) are chosen numerically by `tools/design/design_graphic.py`, against the *compensated* cascade of analog prototypes (§3), so a layout does not depend on the running rate.
- **Test settings,** at ±6 and ±12 dB: all bands equal, every other band, each band alone, and 60 smooth random slider curves. The deviation $e_v(f)$ is realised minus target in dB.
- **Objective.** Minimise $\big(\sum_v w_v\,\overline{|e_v|^{12}} \,/\, \sum_v w_v\big)^{1/12} + 0.05\,\mathrm{RMS}(e)$ (a smooth worst case; all-bands-equal weighted 2). Peaking $Q$ is bounded to 0.5–12, shelf $Q$ to 0.3–0.9 (above $1/\sqrt2$ a shelf starts to overshoot). `10`, `15` and `31` share one $Q$ per layout (the lowest feasible one, then refined); `10_winamp` and `4`–`8` have one per band. `6_spotify` is not designed.
- **Constraint.** Every unclamped section gain of the test settings stays within ±20 dB, which bounds how low a $Q$ can go. Settings with neighbouring sliders alternating at ±12 dB are not under it: they would cost 1.5–2 dB of accuracy on every other setting, and instead hit the −30…+20 dB clamp, still giving valid filters. They are reported as an informational *alternating* class, outside the objective.
- **Rounding.** Inner frequencies of `4`–`8` are rounded (0.1 Hz below 100 Hz, 1 Hz above) and the $Q$s re-solved for the rounded frequencies.
- **Result.** The solution is reproducible and locally optimal, not provably optimal. The shared $Q$s of `10`, `15` and `31` are about 0.5 of the textbook bandwidth-based $Q$ of their band spacing (1.414, 2.145, 4.318): with compensation, wider bells overlap more and the fit fills the gaps. Several $Q$s sit on the 0.5 bound (peaking in `4`, `5` and `10_winamp`) and the shelves of `6`–`8` on 0.9. Worst / RMS deviation from the target, in dB:

  | Setting | `4` | `5` | `6` | `7` | `8` | `10` | `15` | `31` | `10_winamp` | `6_spotify` |
  |---|---|---|---|---|---|---|---|---|---|---|
  | smooth curves | 2.4 / 0.9 | 1.5 / 0.4 | 1.5 / 0.4 | 1.5 / 0.4 | 1.6 / 0.3 | 0.9 / 0.2 | 0.9 / 0.2 | 1.0 / 0.2 | 1.6 / 0.4 | 5.9 / 1.7 |
  | all bands equal | 2.1 / 1.0 | 1.3 / 0.5 | 1.2 / 0.5 | 1.2 / 0.4 | 1.2 / 0.4 | 0.3 / 0.1 | 0.3 / 0.1 | 0.3 / 0.1 | 1.3 / 0.4 | 5.7 / 2.4 |
  | single band | 2.5 / 0.6 | 1.8 / 0.3 | 1.8 / 0.3 | 1.8 / 0.3 | 1.9 / 0.3 | 2.3 / 0.3 | 2.4 / 0.2 | 2.3 / 0.1 | 1.8 / 0.3 | 8.2 / 1.4 |
  | alternating ±12 | 4.2 / 1.2 | 3.6 / 1.0 | 4.1 / 1.3 | 7.8 / 2.1 | 6.4 / 2.0 | 8.2 / 2.9 | 8.8 / 2.8 | 12.5 / 3.4 | 13.9 / 4.3 | 13.0 / 5.1 |

  A single slider stays about 2 dB off at best: its target is a triangle over log-frequency, which no sum of bells follows. `6_spotify`'s figures are against a target that has little meaning across its 2.4–15 kHz gap. The largest section gain of a test setting is 14.7–20 dB.

## 11. Linear phase (`[eq] phase = "linear"`)

The same presets, slots and chains as in minimum phase, realised as one symmetric FIR per channel instead of IIR sections. Level responses match to the accuracy in §11.2; the phase is linear, so every frequency is delayed by the same time.

### 11.1 Design

- **Target.** The product of the filters' analog prototype magnitudes (§3), the same target the IIR is measured against (§4). For a graphical preset (§10) the sections used are its compensated ones (§10.2), so the two modes differ only in phase.
- **FIR.** A Type I (odd length, symmetric) FIR of $N = 16384\,k - 1$ taps, with $k = 1, 2, 4, 8$ by rate tier (44.1/48, 88.2/96, 176.4/192 and 352.8/384 kHz running rates). The resolution in Hz and the delay in seconds are the same at every rate of a clock family.
- **Rendering.** Frequency sampling of the target on a grid of $\text{next\_pow2}(8N)$ points from DC to Nyquist, a zero-phase inverse FFT, and a Kaiser window with $\beta = 3$.
- **No corner clamp.** The prototype is sampled exactly up to Nyquist, so a corner above $0.45\,f_s$ is not moved (§4).

### 11.2 Accuracy and warnings

The contract is the worst $\lvert$error$\rvert$ against the analog prototype over 20 Hz to 20 kHz, with target levels below −60 dB excluded. It depends on the filter's bandwidth $f_c/Q$, which a band narrower than the window's main lobe cannot resolve:

| Filter | Bound, 44.1 kHz family | Bound, 48 kHz family |
|---|---:|---:|
| $f_c/Q \ge 40$ Hz | 0.1 dB | 0.1 dB |
| $20 \le f_c/Q < 40$ Hz | 0.3 dB | 0.35 dB |
| `high-pass` / `low-pass` with $f_c/Q \ge 20$ Hz | 0.3 dB | 0.35 dB |

The 48 kHz family resolves about 9 % coarser. For a high-pass or low-pass the residual error sits at the window's ripple floor in a deep stopband, for example a 20 Hz low-pass at $Q$ 0.1. Measured worst cases over the full matrix (every type, $f_c$, $Q$ and gain of §4):

| Class | 44.1 kHz family | 48 kHz family |
|---|---:|---:|
| $f_c/Q \ge 40$ Hz | 0.080 dB | 0.095 dB |
| $f_c/Q$ 20 to 40 Hz | 0.276 dB | 0.324 dB |
| high-pass / low-pass | 0.254 dB | 0.299 dB |

[measurements/equalizer_linear.md](../measurements/equalizer_linear.md) reruns the check on a smaller matrix, adds the filters without a bound, and verifies the symmetry and the preamp.

Filters outside the contract get a warning by key path (`eq.presets.NAME.filters[i]`; for a graphical preset `eq.presets.NAME.graphical`):

- **`fc/Q < 20 Hz`:** realised with an error that grows as the band narrows: up to about 1.0 dB for 10 to 20 Hz, and up to 2.7 dB below 10 Hz (a lower bound there, as the filter is essentially unresolved).
- **`all-pass`:** has no effect, because its magnitude is exactly 1.
- **Notch depth is limited:** the null is realised only as deep as the window allows, for example −53 dB at $Q$ 1 and −41 dB at $Q$ 4 (1 kHz, 44.1 kHz).

Validation (`config check`) warns for every preset in the file, selected or not, because any can be selected live. `config explain` warns only for the presets that run.

### 11.3 Preamp

The auto-preamp (§5) is taken from the **guarded realised-FIR peak**, the largest magnitude of the rendered FIR over every channel (max over channels), with a guard so the realised peak does not exceed 0 dB. A chain that boosts still plays quieter by its peak; a cut-only chain gets close to 0 dB.

The web configurator previews a linear-phase preamp at 48 kHz, the base rate of the highest rate's family, instead of 384 kHz: the FIR resolves the same bandwidth in Hz across a family, so the value is essentially the same, at a fraction of the compile time.

### 11.4 Latency

The stage delays by $D = (N-1)/2 + B$ EQ-site samples, with $B$ the convolution block size at the running rate (512 to 4096 samples). That is about **197 ms** in the 44.1 kHz family and about **181 ms** in the 48 kHz family, at every rate of the family.

- The delay is present whether or not a preset is selected, so selecting, changing or removing a preset never changes the latency. With no chain ("No EQ") the stage is a pure delay of $D$ samples.
- Changing `phase` rebuilds the pipeline.
- `status` and `config explain` report it as `eq_ms` ([Telemetry.md](../Telemetry.md)).

### 11.5 Live changes

- **Crossfade.** 20 ms, mixed linearly in amplitude as in §6, between the old and the new filter (or the delay).
- **Exact from the first sample.** The incoming filter has the full input history, so its output is exact from its first sample, unlike the IIR's zero-state ring-up (§6).
- **Placement by output sample index.** The fade weight is applied by the index of the stage's *output* sample, and output sample $p$ carries the input of EQ-site sample $p - D$. An embedder that wants a switch on a content boundary at EQ-site sample $n$ therefore sets the fade start to $n + D$; `ChannelWorkerPool::eq_stage_delay()` returns $D$ (0 in minimum phase).
- **Daemon policy.** The queueing rules of §6 apply. The daemon starts a linear fade $2B$ samples (about 23 ms at every tier) after the next tile, so that the incoming filter is prepared without a burst. A change thus reaches the ear about $D + 2B$ after it is applied.
- **Cost of a short lead.** An embedder that schedules a fade start less than one block ahead pays a one-time extra cost in that call.

### 11.6 Cost

On the reference machine (`docs/benchmarks`), one channel on one pinned core, the p99.9 tile time of the whole pipeline (input stage, EQ, cascade and, for DSD, the modulator) as a share of the tile deadline. The pipelines are PCM 96 and 192 kHz to PCM 384 kHz, DSD128 to DSD256 (EQ at 352.8 kHz) and PCM 384 to PCM 384 kHz, so rows differ in more than the EQ. The minimum-phase load is a 32-section chain.

| EQ rate | Static, minimum → linear | Steady fade, minimum → linear | Preset change, linear |
|---|---|---|---|
| 96 kHz | 4.5 % → 1.1 % | 9.0 % → 1.9 % | 1.9 % |
| 192 kHz | 9.4 % → 2.5 % | 17.7 % → 4.9 % | 3.9 % |
| 352.8 kHz | 30.9 % → 24.7 % | 45.3 % → 33.6 % | 33.2 % |
| 384 kHz | 18 % → 9 % | 33.8 % → 12.3 % | 12.3 % |

In linear mode, "no preset" costs up to about 3 % at 384 kHz: the delay and the input transforms always run.

Compiling is off the real-time path. In a release build, a chain of 10 filters on two distinct channels takes 38 ms (44.1 kHz), 70 ms (88.2 kHz), 140 ms (176.4 kHz), 324 ms (352.8 kHz) and 288 ms (384 kHz). An apply compiles once.
