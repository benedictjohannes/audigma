# Telemetry & Log Events

What a running daemon reports through `audigma status` and which named log events it emits. Event names are an interface: scripts and users grep for them, so a rename is a breaking change to this document.

## 1. `audigma status [--watch] [--json]`

Bare `status` lists all live instances (Design.md §7). Per instance it reports:

- Input negotiated format/rate, PipeWire graph rate, and active channel positions.
- Output bit/sample/transport rate and active physical device/endpoint.
- Daemon and device state (`Running`, `WaitingForDevice`, `Paused`, ...) and `disconnect_duration_ms`. While paused only the state, uptime and volume are shown, with `pause_reason` (`Requested` or `DeviceWaitExpired`).
- EQ: `eq` (`enabled`, `primary`, `overlay`, `overlay_active`, `preamp_db`: the auto-preamp of the chain running now, absent when none runs); absent until the configuration is published.
- Loudness: `loudness` (`enabled`: false while the stage glides out after being switched off; `reference_db`: the reference volume resolved in dB on the active volume curve; `level_db`: the current level offset, user volume minus reference, at most 0; `peak_boost_db`: the realised peak boost of the applied compensation; `preamp_db`: the attenuation applied to pay for the boost, at most 0); absent while the stage is off and has glided out. `audigma status` prints it as a `Loudness:` line.
- Crossfeed: `crossfeed` (`enabled`: the stage is switched on, false while it glides out after being switched off; `active`: the stage ran or glided in the most recent dispatch; `variant`: `bauer` or `meier`; `cutoff_hz`; `feed_db`; `preamp_db`: the preamp of the realised design, at most 0). `variant`, `cutoff_hz` and `feed_db` are those of the target and are absent while the stage glides out. The object is absent while the stage is off and has glided out (present, with `active` false, while it is on but no stream runs). `audigma status` prints it as a `Crossfeed:` line: `on, Bauer, cutoff 700 Hz, feed 4.5 dB, preamp -1.8 dB`, or `off (gliding out), preamp -0.9 dB` while it glides out.
- Configuration: `config_path`, `revision` (bumped by every change of the running configuration, whatever its source), `config_state` (`saved` or `unsaved`: the running configuration differs from the config file) and `pending_restart` (keys whose new value waits for a restart; Design.md §7). `status` lists no keys for `unsaved`.
- Active volume mode (`hardware`, `software`, `none`) and current volume attenuation levels.
- Active filter (phase and apodization), profile hash, and configured gain breakdown (`preamp_db`, user volume, profile headroom). The filter names what stage 0 runs for the current stream (Design.md §4.2), e.g. `linear, apodization off` or `minimum, apodization 19000 Hz`. When that differs from the configured apodization, the configured edge follows in brackets:
  - `linear, apodization 20000 Hz (18000 Hz configured; 48 kHz uses 20000 Hz)`: a 48 kHz stage 0 runs its one apodizing design.
  - `linear, apodization off (19000 Hz not applied at 96 kHz)`: stage 0 runs at 88.2 kHz or above.
  - `linear, apodization off (19000 Hz not applied: no upsampling)`: the stream has no interpolation stage.
- Measured true peaks and modulator integrator operating envelope.
- Latency breakdown (graph + queue + filter group delay + backend buffer).
- Input queue fill percentage, ASRC mode, applied correction and estimated clock drift ($\delta_{\text{ppm}}$).
- Hardware xrun counters, fault/recovery event counts, and per-worker execution and dispatch timing (mean, p50, p99, max, cumulative p99.9) with the stall cause.

## 2. Real-Time Health Events

The feed loop and DSP workers are timed continuously. *Worker execution* is the time a worker spends processing its tile (excluding wake-up and barrier wait); *dispatch* is the loop's view of the whole tile (wake-up plus barrier). Neither includes the input decimation and the crossfeed, which run on the loop thread ahead of the dispatch (Design.md §3.4). In `dsp_threads = "inline"` mode there is a single timing entry. `[logging] rt_report_interval_ms` sets the cadence of the windowed events below.

- **`loop_health`:** per window (10 s by default), mean, p50, p99 and max per worker (`worker_exec_*`, `worker_p99_us`) and for dispatch (`dispatch_*`), plus cumulative p99.9.
- **`late_start` / `late_slice` / `late_end`:** a run of tiles whose dispatch exceeded the tile budget. `late_slice` carries the same timing fields plus `headroom_min_us` and `buffer_peak_us` (device-buffer headroom over the slice). It is logged at WARN only when headroom fell below half of the peak queued audio (or is unknown), otherwise at INFO; `late_start` is DEBUG.
- **`loop_stall`:** a stall of the feed loop, with `cause` one of `input_empty`, `dsp_slow`, `emit_slow`, `read_slow`, `prep_slow`, `unknown`.

## 3. Other Events

- **`rt_priority`:** outcome of a real-time scheduling request per thread at startup, and failures when PipeWire threads re-request RT on reconnect (Design.md §3.4).
- **`output_loop` / `output_loop_cleared`:** the PipeWire output stream is (no longer) linked into audigma's own virtual sink ([PipeWire.md](backends/PipeWire.md) §3).
- **`volume_persist`:** the volume state file could not be read, parsed or written (Design.md §6.3).
- **`config_apply`:** a configuration was applied (`config apply`, `SIGHUP` or a live editor), with `applied` (the deepest rebuild it needed), `deferred` (stored while paused, applied at `resume`), `changes`, `pending_restart` and `revision`. **`config_apply_failed`** is a refused apply (validation, a stale editor revision, a different build) and carries the error. Dry runs log nothing.
- **`eq_apply`:** an EQ chain was published to the running pipeline or the pipeline started with one, with `enabled`, `primary` and `overlay` (preset name or `off`), `overlay_active`, `chain` (false: bypassed), `preamp_db` and `peak_gain_db` (0 without a chain) and `running_rate_hz`.
- **`config_pending_restart`:** a WARN listing `keys` that were applied to the running configuration but take effect only after a restart.
- **`config_save`:** the running configuration was written to the config file (`path`, `backup`, `unchanged`, `revision`).
- **`session_restart`** and **`pipeline_rebuilt`:** an applied change restarted the pipeline session (output released and reacquired) or rebuilt the pipeline in place at the current rate (output reopened only if its format changed).
- **`input_sink_kept`:** a session restart kept the registered PipeWire input sink ([PipeWire.md](backends/PipeWire.md) §1).
- **`tray_action_failed`:** a tray menu action failed, with `action` (`Pause`, `Resume`, `Configure`, `SaveConfig`, `OverwriteConfig`, `ReloadConfig`, ...) and `error`; for example a save refused because the config file changed on disk, or the web editor failing to start.

This is not yet a complete catalog: other events exist in the code (daemon lifecycle, device, volume, rate switch, tray) without documented fields.
