//! Measurement and benchmark harness for the `audigma-dsp` spectral verification (`Design.md §8`).
//!
//! Generates test signals, runs direct and cascaded DSP chains with FTZ/DAZ active,
//! and writes raw bitstreams and JSON telemetry for analysis by `tools/measure/measure_spectral.py`.

use std::f64::consts::PI;
use std::fs::File;
use std::io::Write;
use std::time::Instant;

mod convolution_benchmark;
mod dsd_chain;
mod linear_modes;
mod pipeline_benchmark;

/// Timed blocks per `benchmark` configuration unless `--blocks` says otherwise.
const DEFAULT_BENCH_BLOCKS: usize = 20_000;

use audigma_dsp::{
    Apodization, AppliedApodization, DC_BLOCKER_CORNER_HZ, DcBlocker, DitherType, DsdBitRateHz,
    FilterPhase, HalfBandCascade, Modulator, ModulatorNtf, OverloadPolicy, PcmRateHz,
    STABILITY_THRESHOLD, ScopedFtzDaz,
};

#[derive(Debug, Clone)]
struct HarnessConfig {
    mode: String,
    rate: String,
    order: u8,
    /// `[resampler] modulator_ntf` preset (`--ntf`, default `reference`).
    ntf: ModulatorNtf,
    phase: FilterPhase,
    apodization: Apodization,
    samples: usize,
    amp_db: f64,
    dither: DitherType,
    overload_policy: OverloadPolicy,
    out_bin: Option<String>,
    out_json: Option<String>,
    /// Pin the process to the best physical core via the runtime placement resolver.
    pin: bool,
    /// `chain` stimulus: (frequency in Hz, 0 = DC; peak level in dBFS). Empty = digital silence.
    tones: Vec<(f64, f64)>,
    /// `chain`: production safety margin `M`; the gain is then `L - M`. `None`: no gain.
    /// `input-limit`: the stimuli run at `L - M` (default `L`; a negative `M` probes above `L`).
    margin_db: Option<f64>,
    /// Dither PRNG seed.
    seed: u64,
    /// `chain`: production DC blocker ahead of the cascade (`--dc-blocker on|off`, default on).
    dc_blocker: bool,
    /// `benchmark`: timed blocks per configuration (`--blocks`).
    bench_blocks: usize,
}

impl HarnessConfig {
    /// The stage-0 filter `--apodization` runs at the baseband rate of `--rate`.
    fn stage0_filter(&self) -> AppliedApodization {
        let (_, _, _, baseband_fs) = parse_rate(&self.rate);
        self.apodization.applied_at(PcmRateHz::new(baseband_fs))
    }
}

fn parse_args() -> HarnessConfig {
    let args: Vec<String> = std::env::args().collect();
    let mut config = HarnessConfig {
        mode: "direct-sine".to_string(),
        rate: "dsd64".to_string(),
        order: 5,
        ntf: ModulatorNtf::Reference,
        phase: FilterPhase::Linear,
        apodization: Apodization::Off,
        samples: 1_048_576,
        amp_db: -6.0,
        dither: DitherType::Tpdf,
        overload_policy: OverloadPolicy::MuteRecover,
        out_bin: None,
        out_json: None,
        pin: false,
        tones: Vec::new(),
        margin_db: None,
        seed: 12345,
        dc_blocker: true,
        bench_blocks: DEFAULT_BENCH_BLOCKS,
    };

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 1;
                config.mode = args[i].clone();
            }
            "--rate" => {
                i += 1;
                config.rate = args[i].clone();
            }
            "--order" => {
                i += 1;
                config.order = args[i].parse().expect("Invalid order");
            }
            "--ntf" => {
                i += 1;
                config.ntf = ModulatorNtf::from_name(&args[i])
                    .unwrap_or_else(|| panic!("Unknown modulator NTF preset: {}", args[i]));
            }
            "--phase" => {
                i += 1;
                config.phase = match args[i].as_str() {
                    "linear" => FilterPhase::Linear,
                    "minimum" => FilterPhase::Minimum,
                    other => panic!("Unknown phase: {other}"),
                };
            }
            "--apodization" => {
                i += 1;
                config.apodization = Apodization::from_name(&args[i])
                    .unwrap_or_else(|| panic!("Unknown apodization: {}", args[i]));
            }
            "--samples" => {
                i += 1;
                config.samples = args[i].parse().expect("Invalid samples");
            }
            "--amp-db" => {
                i += 1;
                config.amp_db = args[i].parse().expect("Invalid amp-db");
            }
            "--dither" => {
                i += 1;
                config.dither = match args[i].as_str() {
                    "tpdf" => DitherType::Tpdf,
                    "none" => DitherType::None,
                    other => panic!("Unknown dither: {other}"),
                };
            }
            "--overload-policy" => {
                i += 1;
                config.overload_policy = match args[i].as_str() {
                    "mute-recover" => OverloadPolicy::MuteRecover,
                    "error" => OverloadPolicy::Error,
                    other => panic!("Unknown overload policy: {other}"),
                };
            }
            "--out-bin" => {
                i += 1;
                config.out_bin = Some(args[i].clone());
            }
            "--out-json" => {
                i += 1;
                config.out_json = Some(args[i].clone());
            }
            "--pin" => {
                config.pin = true;
            }
            "--tones" => {
                i += 1;
                config.tones = parse_tones(&args[i]);
            }
            "--margin-db" => {
                i += 1;
                config.margin_db = Some(args[i].parse().expect("Invalid margin-db"));
            }
            "--dc-blocker" => {
                i += 1;
                config.dc_blocker = match args[i].as_str() {
                    "on" => true,
                    "off" => false,
                    other => panic!("Unknown dc-blocker: {other} (on|off)"),
                };
            }
            "--seed" => {
                i += 1;
                config.seed = args[i].parse().expect("Invalid seed");
            }
            "--blocks" => {
                i += 1;
                config.bench_blocks = args[i].parse().expect("Invalid blocks");
                assert!(config.bench_blocks > 0, "--blocks must be positive");
            }
            other => panic!("Unknown argument: {other}"),
        }
        i += 1;
    }

    config
}

/// Parses `--tones`: `<hz>:<dbfs>` components separated by `,` (0 Hz is DC); `none` or an empty
/// string is digital silence.
fn parse_tones(spec: &str) -> Vec<(f64, f64)> {
    spec.split(',')
        .filter(|t| !t.is_empty() && *t != "none")
        .map(|t| {
            let (f, db) = t.split_once(':').expect("tone is <hz>:<dbfs>");
            (
                f.parse().expect("Invalid tone frequency"),
                db.parse().expect("Invalid tone level"),
            )
        })
        .collect()
}

fn parse_rate(rate_str: &str) -> (DsdBitRateHz, u32, usize, u32) {
    match rate_str {
        "dsd64" => (DsdBitRateHz::DSD64, 2_822_400, 6, 44_100),
        "dsd128" => (DsdBitRateHz::DSD128, 5_644_800, 7, 44_100),
        "dsd256" => (DsdBitRateHz::DSD256, 11_289_600, 8, 44_100),
        "dsd512" => (DsdBitRateHz::DSD512, 22_579_200, 9, 44_100),
        "dsd64_48" => (DsdBitRateHz::DSD64_48, 3_072_000, 6, 48_000),
        "dsd128_48" => (DsdBitRateHz::DSD128_48, 6_144_000, 7, 48_000),
        "dsd256_48" => (DsdBitRateHz::DSD256_48, 12_288_000, 8, 48_000),
        "dsd512_48" => (DsdBitRateHz::DSD512_48, 24_576_000, 9, 48_000),
        other => panic!("Unknown rate: {other}"),
    }
}

/// True per-sample peak of every integrator state.
///
/// `Modulator::state_slice` only exposes the state at tile boundaries, so the production tile path cannot show the
/// peak. A clone of the modulator (same state, same dither stream) runs the per-sample path `step_sample` on the same
/// input; its states give the true peak, and its bits must equal the production tile bytes (a bit-exactness check
/// for free, run on every stimulus). After an overload the two paths legitimately differ (the tile path mutes the
/// whole byte to the idle pattern, the per-sample path only the overloading bit), so the comparison stops there; the
/// caller reports the overload count.
struct PeakTracker {
    shadow: Modulator,
    peak: Vec<f64>,
    compare: bool,
}

impl PeakTracker {
    /// Clones `modulator` at its current state.
    fn new(modulator: &Modulator) -> Self {
        Self {
            shadow: modulator.clone(),
            peak: vec![0.0; modulator.state_slice().len()],
            compare: true,
        }
    }

    /// Runs `input` through the production tile path (`modulator`) and the shadow per-sample path.
    fn process(&mut self, modulator: &mut Modulator, input: &[f64], out_bytes: &mut [u8]) {
        let overloads_before = modulator.overload_count();
        modulator.process_tile_bytes(input, out_bytes).unwrap();
        self.track(
            input,
            out_bytes,
            modulator.overload_count() != overloads_before,
        );
    }

    /// Runs the shadow per-sample path on `input` and compares its bits with `bytes`, the production tile path's
    /// output for the same input (`overloaded`: that tile path overloaded on it).
    fn track(&mut self, input: &[f64], bytes: &[u8], overloaded: bool) {
        self.compare &= !overloaded;
        for (chunk, &expected) in input.chunks(8).zip(bytes) {
            let mut byte = 0u8;
            for &u in chunk {
                byte = (byte << 1) | self.shadow.step_sample(u).unwrap();
                for (p, &x) in self.peak.iter_mut().zip(self.shadow.state_slice()) {
                    *p = p.max(x.abs());
                }
            }
            if self.compare {
                assert_eq!(
                    byte, expected,
                    "shadow per-sample path differs from the production tile path"
                );
            }
        }
    }

    /// Largest peak over all integrators.
    fn overall(&self) -> f64 {
        self.peak.iter().copied().fold(0.0, f64::max)
    }
}

fn format_state_json(state: &[f64]) -> String {
    let elems: Vec<String> = state.iter().map(|s| format!("{s:.6}")).collect();
    format!("[{}]", elems.join(", "))
}

/// Pins the calling thread to the core the runtime would give a single DSP worker
/// (same resolver as `audigma run`; normal scheduling class, no real-time request).
/// Returns a short description for the JSON report.
fn pin_like_runtime() -> String {
    use audigma_settings::{DspThreads, RealtimeMode, RuntimeConfig};
    let cfg = RuntimeConfig {
        dsp_threads: DspThreads::Count(1),
        realtime: RealtimeMode::Off,
        ..RuntimeConfig::default()
    };
    let topo = match audigma_io::read_cpu_topology() {
        Ok(t) => t,
        Err(e) => return format!("unpinned (topology unavailable: {e})"),
    };
    let placement = match audigma_engine::resolve_placement(Some(&topo), &cfg, 1) {
        Ok(p) => p,
        Err(e) => return format!("unpinned (placement failed: {e})"),
    };
    let Some(tp) = placement.dsp.first() else {
        return "unpinned (no worker placement)".to_string();
    };
    match audigma_io::apply(tp) {
        Ok(_) => match &tp.cpus {
            Some(c) => {
                let info = topo.cpus.iter().find(|i| Some(&i.id) == c.first());
                let perf = info
                    .and_then(|i| i.highest_perf)
                    .map(|p| format!(", highest_perf {p}"))
                    .unwrap_or_default();
                format!("cpu {:?}{perf}", c)
            }
            None => "unpinned (resolver returned no cpus)".to_string(),
        },
        Err(e) => format!("unpinned (apply failed: {e})"),
    }
}

fn main() {
    let _ftz = ScopedFtzDaz::new();

    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.iter().any(|a| a == "--probe-env") {
        println!(
            r#"{{"ftz_daz_active": {}, "target_arch": "{}", "target_os": "{}"}}"#,
            ScopedFtzDaz::is_active(),
            std::env::consts::ARCH,
            std::env::consts::OS
        );
        return;
    }

    if linear_modes::dispatch(&raw_args) {
        return;
    }

    if pipeline_benchmark::dispatch(&raw_args) {
        return;
    }

    if dsd_chain::dispatch(&raw_args) {
        return;
    }

    let config = parse_args();
    let pin_desc = if config.pin {
        pin_like_runtime()
    } else {
        "unpinned (not requested)".to_string()
    };
    let (bit_rate, f_bit_hz, cascade_stages, baseband_fs) = parse_rate(&config.rate);

    let mut modulator = Modulator::new(
        config.order,
        config.ntf,
        bit_rate,
        config.dither,
        config.overload_policy,
    )
    .unwrap_or_else(|e| panic!("Failed to initialize modulator: {e}"));
    modulator.set_dither_seed(config.seed);

    match config.mode.as_str() {
        "direct-sine" => {
            run_direct_sine(&config, &mut modulator, f_bit_hz);
        }
        "cascade-sine" => {
            // 1 kHz at `--amp-db` (modulator input level): `chain` with a fixed stimulus and no headroom.
            let mut cfg = config.clone();
            cfg.tones = vec![(1000.0, config.amp_db)];
            cfg.margin_db = None;
            run_chain(&cfg, &mut modulator, bit_rate, f_bit_hz, cascade_stages);
        }
        "chain" => {
            run_chain(&config, &mut modulator, bit_rate, f_bit_hz, cascade_stages);
        }
        "silence" => {
            run_silence(&config, &mut modulator, f_bit_hz);
        }
        "dc" => {
            run_dc(&config, &mut modulator, f_bit_hz);
        }
        "multitone" => {
            run_multitone(
                &config,
                &mut modulator,
                f_bit_hz,
                cascade_stages,
                baseband_fs,
            );
        }
        "overload" => {
            run_overload(&config, &mut modulator, f_bit_hz);
        }
        "input-limit" => {
            run_input_limit(&config, &mut modulator, bit_rate, f_bit_hz);
        }
        "benchmark" => {
            run_benchmark(
                &config,
                &mut modulator,
                cascade_stages,
                baseband_fs,
                &pin_desc,
            );
        }
        other => panic!("Unknown mode: {other}"),
    }
}

fn run_direct_sine(config: &HarnessConfig, modulator: &mut Modulator, f_bit_hz: u32) {
    let n = config.samples;
    let k_bin = ((1000.0 * n as f64) / (f_bit_hz as f64)).round() as u64;
    let f_tone_hz = (k_bin as f64) * (f_bit_hz as f64) / (n as f64);
    let amp = 10.0_f64.powf(config.amp_db / 20.0);

    // Warm-up with continuous periodic phase matching the steady-state buffer
    let n_warmup = 32_768i64;
    for i in -n_warmup..0 {
        let phase = 2.0 * PI * (k_bin as f64) * (i as f64) / (n as f64);
        let s = amp * phase.sin();
        let _ = modulator.step_sample(s);
    }

    let mut raw_bytes = vec![0u8; n / 8];
    const TILE_BITS: usize = 4096;
    let mut pcm_tile = [0.0f64; TILE_BITS];
    let mut tile_bytes = [0u8; TILE_BITS / 8];

    let start = Instant::now();
    let num_tiles = n / TILE_BITS;
    let mut tracker = PeakTracker::new(modulator);

    for t_idx in 0..num_tiles {
        let bit_offset = t_idx * TILE_BITS;
        for (i, pcm) in pcm_tile.iter_mut().enumerate() {
            let sample_idx = bit_offset + i;
            let phase = 2.0 * PI * (k_bin as f64) * (sample_idx as f64) / (n as f64);
            *pcm = amp * phase.sin();
        }

        tracker.process(modulator, &pcm_tile, &mut tile_bytes);
        raw_bytes[t_idx * (TILE_BITS / 8)..(t_idx + 1) * (TILE_BITS / 8)]
            .copy_from_slice(&tile_bytes);
    }
    let elapsed = start.elapsed();

    if let Some(ref path) = config.out_bin {
        let mut f = File::create(path).unwrap();
        f.write_all(&raw_bytes).unwrap();
    }

    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "samples": {},
  "k_bin": {},
  "f_tone_hz": {:.6},
  "amp_db": {:.2},
  "elapsed_seconds": {:.6},
  "overload_count": {},
  "max_state": {}
}}"#,
            config.mode,
            config.rate,
            config.order,
            n,
            k_bin,
            f_tone_hz,
            config.amp_db,
            elapsed.as_secs_f64(),
            modulator.overload_count(),
            format_state_json(&tracker.peak)
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
    }
}

/// Production chain (`Design.md §8.3`): baseband PCM stimulus -> static gain -> `HalfBandCascade` -> `Modulator`.
///
/// The stimulus is a sum of components (`config.tones`: frequency in Hz, 0 = DC, and peak level in dBFS of the
/// PCM input); an empty list is digital silence. Each tone is coherent with the `config.samples`-bit record
/// (k cycles in the record, so also k cycles in its `samples / 2^K` baseband frames). The gain is the
/// production profile headroom `L - M` when `--margin-db M` is given (a 0 dBFS PCM peak reaches the modulator
/// at `L - M`), otherwise 0 dB (levels are then modulator input levels, as for `cascade-sine`).
///
/// Blocker, cascade and modulator settle together from cold (30 blocker time constants), then the record
/// follows without a break; see the settle comment below for why they are not warmed separately.
fn run_chain(
    config: &HarnessConfig,
    modulator: &mut Modulator,
    bit_rate: DsdBitRateHz,
    f_bit_hz: u32,
    cascade_stages: usize,
) {
    const TILE_BASEBAND: usize = 64;
    let multiplier = 1usize << cascade_stages;
    let n = config.samples;
    let tile_expanded = TILE_BASEBAND * multiplier;
    assert!(
        n.is_multiple_of(tile_expanded),
        "--samples must be a multiple of {tile_expanded} at this rate"
    );
    let n_bb = (n / multiplier) as i64;

    let limit_dbfs = audigma_dsp::max_stable_input_dbfs(config.order, bit_rate, config.ntf)
        .unwrap_or_else(|e| panic!("no input limit: {e}"));
    let gain_db = config.margin_db.map_or(0.0, |m| limit_dbfs - m);
    let gain = 10.0_f64.powf(gain_db / 20.0);

    // (k cycles per record, peak amplitude at the modulator input); k = 0 is DC.
    let components: Vec<(u64, f64)> = config
        .tones
        .iter()
        .map(|&(f, db)| {
            let k = if f == 0.0 {
                0
            } else {
                ((f * n as f64) / (f_bit_hz as f64)).round().max(1.0) as u64
            };
            (k, gain * 10.0_f64.powf(db / 20.0))
        })
        .collect();
    let sample = |idx: i64| -> f64 {
        let pos = idx.rem_euclid(n_bb) as f64;
        components
            .iter()
            .map(|&(k, amp)| {
                if k == 0 {
                    amp
                } else {
                    amp * (2.0 * PI * (k as f64) * pos / n_bb as f64).sin()
                }
            })
            .sum()
    };

    let mut cascade = HalfBandCascade::new(
        config.phase,
        config.stage0_filter(),
        cascade_stages,
        TILE_BASEBAND,
    );
    let mut bb_tile = [0.0f64; TILE_BASEBAND];
    let mut dc_tile = [0.0f64; TILE_BASEBAND];
    let mut exp_tile = vec![0.0f64; tile_expanded];
    let mut tile_bytes = vec![0u8; tile_expanded / 8];

    // Production DC blocker at the cascade's input rate. Blocker, cascade and modulator all start cold
    // together, as production does (`TileProcessor`, `PreCascade`; also `dsd-chain`): the blocker's onset
    // transient then cancels the DC offset the abrupt start leaves in the modulator's integrators. A blocker
    // settled alone beforehand has no such transient, and the offset stays for the whole record (DSD64
    // 44.1k 5th order at -60 dBFS: -118.1 instead of -125.7 dB THD+N (A)). The settle is 30 time constants
    // of the blocker (residual of a DC step e^-30 = -261 dB) at the baseband rate, rounded up to whole tiles,
    // far longer than the cascade/modulator need. Without the blocker the same length is kept as a warm-up,
    // so the rows stay like-for-like.
    let baseband_hz = f_bit_hz as f64 / multiplier as f64;
    let mut dc_blocker = config
        .dc_blocker
        .then(|| DcBlocker::production(baseband_hz));
    let tau = 1.0 / (2.0 * PI * DC_BLOCKER_CORNER_HZ);
    let settle_tiles = ((30.0 * tau * baseband_hz) as usize).div_ceil(TILE_BASEBAND);
    let mut cascade_input = |bb: &[f64; TILE_BASEBAND], out: &mut [f64; TILE_BASEBAND]| {
        if let Some(blocker) = dc_blocker.as_mut() {
            blocker.process(bb, out);
        } else {
            out.copy_from_slice(bb);
        }
    };

    // Settle with the same (periodic) stimulus, ending at record frame 0.
    for t in 0..settle_tiles {
        let start = -(((settle_tiles - t) * TILE_BASEBAND) as i64);
        for (i, s) in bb_tile.iter_mut().enumerate() {
            *s = sample(start + i as i64);
        }
        cascade_input(&bb_tile, &mut dc_tile);
        cascade.process_tile(&dc_tile, &mut exp_tile).unwrap();
        modulator
            .process_tile_bytes(&exp_tile, &mut tile_bytes)
            .unwrap();
    }
    let warmup_overloads = modulator.overload_count();

    let mut raw_bytes = vec![0u8; n / 8];
    let start = Instant::now();
    let mut tracker = PeakTracker::new(modulator);
    for t_idx in 0..n / tile_expanded {
        let offset = (t_idx * TILE_BASEBAND) as i64;
        for (i, s) in bb_tile.iter_mut().enumerate() {
            *s = sample(offset + i as i64);
        }
        cascade_input(&bb_tile, &mut dc_tile);
        cascade.process_tile(&dc_tile, &mut exp_tile).unwrap();
        tracker.process(modulator, &exp_tile, &mut tile_bytes);
        let byte_offset = t_idx * (tile_expanded / 8);
        raw_bytes[byte_offset..byte_offset + tile_expanded / 8].copy_from_slice(&tile_bytes);
    }
    let elapsed = start.elapsed();

    if let Some(ref path) = config.out_bin {
        File::create(path).unwrap().write_all(&raw_bytes).unwrap();
    }

    if let Some(ref path) = config.out_json {
        let tones_json: Vec<String> = config
            .tones
            .iter()
            .zip(&components)
            .map(|(&(_, db), &(k, _))| {
                let f_eff = k as f64 * f_bit_hz as f64 / n as f64;
                format!(r#"{{"f_hz":{f_eff:.6},"k_bin":{k},"level_dbfs":{db}}}"#)
            })
            .collect();
        let (k_bin, f_tone_hz) = components.first().map_or((0, 0.0), |&(k, _)| {
            (k, k as f64 * f_bit_hz as f64 / n as f64)
        });
        let margin = config
            .margin_db
            .map_or_else(|| "null".to_string(), |m| m.to_string());
        let dither = match config.dither {
            DitherType::Tpdf => "tpdf",
            DitherType::None => "none",
        };
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "apodization": "{}",
  "phase": "{:?}",
  "dither": "{dither}",
  "dither_seed": {},
  "cascade_stages": {cascade_stages},
  "f_bit_hz": {f_bit_hz},
  "samples": {n},
  "limit_dbfs": {limit_dbfs},
  "margin_db": {margin},
  "dc_blocker": {},
  "gain_db": {gain_db},
  "k_bin": {k_bin},
  "f_tone_hz": {f_tone_hz:.6},
  "amp_db": {:.2},
  "tones": [{}],
  "elapsed_seconds": {:.6},
  "warmup_overloads": {warmup_overloads},
  "overload_count": {},
  "max_state": {}
}}"#,
            config.mode,
            config.rate,
            config.order,
            config.apodization,
            config.phase,
            config.seed,
            config.dc_blocker,
            config.amp_db,
            tones_json.join(", "),
            elapsed.as_secs_f64(),
            modulator.overload_count(),
            format_state_json(&tracker.peak)
        );
        File::create(path)
            .unwrap()
            .write_all(json.as_bytes())
            .unwrap();
    }
}

fn run_silence(config: &HarnessConfig, modulator: &mut Modulator, _f_bit_hz: u32) {
    let n = config.samples;
    const TILE_BITS: usize = 4096;
    let silence_tile = [0.0f64; TILE_BITS];
    let mut tile_bytes = [0u8; TILE_BITS / 8];
    let mut total_ones: u64 = 0;
    let mut zero_byte_count: u64 = 0;
    let mut full_byte_count: u64 = 0;
    let mut raw_bytes = if config.out_bin.is_some() {
        Some(vec![0u8; n / 8])
    } else {
        None
    };

    let start = Instant::now();
    let num_tiles = n / TILE_BITS;
    let mut tracker = PeakTracker::new(modulator);

    for t_idx in 0..num_tiles {
        tracker.process(modulator, &silence_tile, &mut tile_bytes);
        for &b in &tile_bytes {
            total_ones += b.count_ones() as u64;
            if b == 0x00 {
                zero_byte_count += 1;
            } else if b == 0xFF {
                full_byte_count += 1;
            }
        }

        if let Some(ref mut raw) = raw_bytes {
            let offset = t_idx * (TILE_BITS / 8);
            raw[offset..offset + (TILE_BITS / 8)].copy_from_slice(&tile_bytes);
        }
    }
    let elapsed = start.elapsed();
    let ones_ratio = total_ones as f64 / n as f64;

    if let Some(ref path) = config.out_bin
        && let Some(ref raw) = raw_bytes
    {
        let mut f = File::create(path).unwrap();
        f.write_all(raw).unwrap();
    }

    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "samples": {},
  "ones_ratio": {:.6},
  "zero_bytes_count": {},
  "full_bytes_count": {},
  "elapsed_seconds": {:.6},
  "overload_count": {},
  "max_state": {}
}}"#,
            config.mode,
            config.rate,
            config.order,
            n,
            ones_ratio,
            zero_byte_count,
            full_byte_count,
            elapsed.as_secs_f64(),
            modulator.overload_count(),
            format_state_json(&tracker.peak)
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
    }
}

fn run_dc(config: &HarnessConfig, modulator: &mut Modulator, _f_bit_hz: u32) {
    let n = config.samples;
    const TILE_BITS: usize = 4096;
    let dc_tile = [0.5f64; TILE_BITS];
    let mut tile_bytes = [0u8; TILE_BITS / 8];
    let mut total_ones: u64 = 0;

    let start = Instant::now();
    let num_tiles = n / TILE_BITS;
    let mut tracker = PeakTracker::new(modulator);

    for _ in 0..num_tiles {
        tracker.process(modulator, &dc_tile, &mut tile_bytes);
        for &b in &tile_bytes {
            total_ones += b.count_ones() as u64;
        }
    }
    let elapsed = start.elapsed();
    let ones_ratio = total_ones as f64 / n as f64;

    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "dc_val": 0.5,
  "samples": {},
  "ones_ratio": {:.6},
  "elapsed_seconds": {:.6},
  "overload_count": {},
  "max_state": {}
}}"#,
            config.mode,
            config.rate,
            config.order,
            n,
            ones_ratio,
            elapsed.as_secs_f64(),
            modulator.overload_count(),
            format_state_json(&tracker.peak)
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
    }
}

fn run_multitone(
    config: &HarnessConfig,
    modulator: &mut Modulator,
    _f_bit_hz: u32,
    cascade_stages: usize,
    baseband_fs: u32,
) {
    let multiplier = 1usize << cascade_stages;
    let n = config.samples;

    const TILE_BASEBAND: usize = 64;
    let tile_expanded = TILE_BASEBAND * multiplier;

    let mut cascade = HalfBandCascade::new(
        config.phase,
        config.stage0_filter(),
        cascade_stages,
        TILE_BASEBAND,
    );

    // Multitone: 10 tones from 100 Hz to 18 kHz with staggered phases
    let freqs: [f64; 10] = [
        100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 7500.0, 10000.0, 14000.0, 18000.0,
    ];
    // Peak composite multitone amplitude bounded within config.amp_db (-6.0 dBFS)
    let amp_per_tone = 10.0_f64.powf(config.amp_db / 20.0) / (freqs.len() as f64);

    let total_tiles = n / tile_expanded;
    let mut bb_tile = [0.0f64; TILE_BASEBAND];
    let mut exp_tile = vec![0.0f64; tile_expanded];
    let mut tile_bytes = vec![0u8; tile_expanded / 8];

    let start = Instant::now();
    let mut tracker = PeakTracker::new(modulator);

    for t_idx in 0..total_tiles {
        let sample_offset = t_idx * TILE_BASEBAND;
        for (i, s) in bb_tile.iter_mut().enumerate() {
            let sample_idx = sample_offset + i;
            let t_sec = (sample_idx as f64) / (baseband_fs as f64);
            let mut val = 0.0;
            for (f_idx, &f) in freqs.iter().enumerate() {
                val += amp_per_tone * (2.0 * PI * f * t_sec + (f_idx as f64 * 0.785)).sin();
            }
            *s = val;
        }

        cascade.process_tile(&bb_tile, &mut exp_tile).unwrap();
        tracker.process(modulator, &exp_tile, &mut tile_bytes);
    }
    let elapsed = start.elapsed();

    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "samples": {},
  "elapsed_seconds": {:.6},
  "overload_count": {},
  "max_state": {}
}}"#,
            config.mode,
            config.rate,
            config.order,
            n,
            elapsed.as_secs_f64(),
            modulator.overload_count(),
            format_state_json(&tracker.peak)
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
    }
}

/// Stimuli of the input-limit check: DC and sines (Hz), the same set as `design_crfb.MSA_STIMULI_HZ`.
const INPUT_LIMIT_STIMULI_HZ: [f64; 7] = [0.0, 50.0, 1000.0, 5000.0, 10000.0, 15000.0, 20000.0];

/// Runs the production modulator (tile path, configured dither) at its compiled input limit `L` minus
/// `config.margin_db` (default 0) for DC and tones of that peak amplitude, `config.samples` bits each, from a
/// reset state.
fn run_input_limit(
    config: &HarnessConfig,
    modulator: &mut Modulator,
    bit_rate: DsdBitRateHz,
    f_bit_hz: u32,
) {
    const TILE_BITS: usize = 4096;
    let limit = audigma_dsp::max_stable_input_dbfs(config.order, bit_rate, config.ntf)
        .unwrap_or_else(|e| panic!("no input limit: {e}"));
    let level = limit - config.margin_db.unwrap_or(0.0);
    let amp = 10f64.powf(level / 20.0);
    let mut tile = [0.0f64; TILE_BITS];
    let mut bytes = [0u8; TILE_BITS / 8];
    let mut rows = Vec::new();
    for &f in &INPUT_LIMIT_STIMULI_HZ {
        modulator.reset();
        let before = modulator.overload_count();
        let mut tracker = PeakTracker::new(modulator);
        let mut n: u64 = 0;
        for _ in 0..config.samples / TILE_BITS {
            for s in tile.iter_mut() {
                *s = if f == 0.0 {
                    amp
                } else {
                    amp * (2.0 * std::f64::consts::PI * f * n as f64 / f_bit_hz as f64).sin()
                };
                n += 1;
            }
            tracker.process(modulator, &tile, &mut bytes);
        }
        rows.push(format!(
            r#"{{"f_hz":{f},"overloads":{},"max_state":{:.6}}}"#,
            modulator.overload_count() - before,
            tracker.overall()
        ));
    }
    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{"mode":"input-limit","rate":"{}","order":{},"limit_dbfs":{limit},"level_dbfs":{level},"seed":{},"samples":{},"stimuli":[{}]}}"#,
            config.rate,
            config.order,
            config.seed,
            config.samples,
            rows.join(",")
        );
        File::create(path)
            .unwrap()
            .write_all(json.as_bytes())
            .unwrap();
    }
}

/// Tiles of `run_overload`: normal signal, a +5.0 step (two tiles), a settling window, then the checked tail.
const OVERLOAD_PRE_TILES: usize = 8;
const OVERLOAD_STEP_TILES: usize = 2;
const OVERLOAD_SETTLE_TILES: usize = 4;
/// Block length (bits) of the low-pass reconstruction used to compare the tail with a modulator that never overloaded.
const OVERLOAD_BLOCK_BITS: usize = 128;

fn overload_input(tile: &mut [f64], t_idx: usize, f_bit_hz: u32, step: bool) {
    if step {
        // Intentionally drive the integrators far outside the stable envelope.
        tile.fill(5.0);
    } else {
        let len = tile.len();
        for (i, p) in tile.iter_mut().enumerate() {
            *p = 0.1 * (2.0 * PI * 1000.0 * ((t_idx * len + i) as f64 / f_bit_hz as f64)).sin();
        }
    }
}

/// RMS error between the low-passed bitstream (mean of +-1 over blocks) and the mean of the input over the same blocks.
fn block_error_rms(bytes: &[u8], input: &[f64]) -> f64 {
    let mut sum_sq = 0.0;
    let mut blocks = 0usize;
    for (bits_in, byte_idx) in input
        .chunks(OVERLOAD_BLOCK_BITS)
        .zip((0..).step_by(OVERLOAD_BLOCK_BITS / 8))
    {
        let n_bytes = bits_in.len() / 8;
        let ones: u32 = bytes[byte_idx..byte_idx + n_bytes]
            .iter()
            .map(|b| b.count_ones())
            .sum();
        let mean_out = (2.0 * ones as f64 - bits_in.len() as f64) / bits_in.len() as f64;
        let mean_in = bits_in.iter().sum::<f64>() / bits_in.len() as f64;
        sum_sq += (mean_out - mean_in).powi(2);
        blocks += 1;
    }
    (sum_sq / blocks as f64).sqrt()
}

/// Overload and recovery: a +5.0 step on a 1 kHz sine (`OverloadPolicy::MuteRecover`), then checks that the modulator
/// resumes cleanly. The tail (after the settling window) must have no further overloads and no rail-lock bytes, and
/// its reconstruction error must match a reference modulator (same seed, same sine, never overloaded).
fn run_overload(config: &HarnessConfig, modulator: &mut Modulator, f_bit_hz: u32) {
    const TILE_BITS: usize = 4096;
    let n = config.samples;
    let num_tiles = n / TILE_BITS;
    let step_end = OVERLOAD_PRE_TILES + OVERLOAD_STEP_TILES;
    let tail_start = step_end + OVERLOAD_SETTLE_TILES;
    assert!(
        num_tiles > tail_start + 8,
        "--samples too small for the overload test"
    );

    let mut reference = modulator.clone();
    let mut raw_bytes = vec![0u8; n / 8];
    let mut ref_bytes = vec![0u8; n / 8];
    let mut inputs = vec![0.0f64; n];
    let mut pcm_tile = [0.0f64; TILE_BITS];
    let mut ref_tile = [0.0f64; TILE_BITS];
    let mut tile_bytes = [0u8; TILE_BITS / 8];

    let start = Instant::now();
    let mut overloads_at_step_end = 0;
    let mut overloads_at_tail_start = 0;
    for t_idx in 0..num_tiles {
        let step = (OVERLOAD_PRE_TILES..step_end).contains(&t_idx);
        overload_input(&mut pcm_tile, t_idx, f_bit_hz, step);
        overload_input(&mut ref_tile, t_idx, f_bit_hz, false);
        modulator
            .process_tile_bytes(&pcm_tile, &mut tile_bytes)
            .unwrap();
        raw_bytes[t_idx * (TILE_BITS / 8)..(t_idx + 1) * (TILE_BITS / 8)]
            .copy_from_slice(&tile_bytes);
        reference
            .process_tile_bytes(&ref_tile, &mut tile_bytes)
            .unwrap();
        ref_bytes[t_idx * (TILE_BITS / 8)..(t_idx + 1) * (TILE_BITS / 8)]
            .copy_from_slice(&tile_bytes);
        inputs[t_idx * TILE_BITS..(t_idx + 1) * TILE_BITS].copy_from_slice(&ref_tile);
        if t_idx + 1 == step_end {
            overloads_at_step_end = modulator.overload_count();
        }
        if t_idx + 1 == tail_start {
            overloads_at_tail_start = modulator.overload_count();
        }
    }
    let elapsed = start.elapsed();

    let tail_overloads = modulator.overload_count() - overloads_at_tail_start;
    let step_overloads = overloads_at_step_end;
    let max_tail_state = modulator
        .state_slice()
        .iter()
        .fold(0.0f64, |m, &s| m.max(s.abs()));
    let recovered_stable = max_tail_state < STABILITY_THRESHOLD;

    let bytes_per_tile = TILE_BITS / 8;
    let step_slice = &raw_bytes[OVERLOAD_PRE_TILES * bytes_per_tile..step_end * bytes_per_tile];
    let idle_0x69_count = step_slice.iter().filter(|&&b| b == 0x69).count();
    let zero_0x00_count = step_slice.iter().filter(|&&b| b == 0x00).count();

    let tail_bytes = &raw_bytes[tail_start * bytes_per_tile..];
    let tail_input = &inputs[tail_start * TILE_BITS..];
    let tail_rail_bytes = tail_bytes
        .iter()
        .filter(|&&b| b == 0x00 || b == 0xFF)
        .count();
    let tail_idle_bytes = tail_bytes.iter().filter(|&&b| b == 0x69).count();
    let tail_error_rms = block_error_rms(tail_bytes, tail_input);
    let reference_error_rms =
        block_error_rms(&ref_bytes[tail_start * bytes_per_tile..], tail_input);

    if let Some(ref path) = config.out_bin {
        let mut f = File::create(path).unwrap();
        f.write_all(&raw_bytes).unwrap();
    }

    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "samples": {},
  "f_bit_hz": {},
  "overload_count": {},
  "step_overloads": {},
  "tail_overloads": {},
  "recovered_stable": {},
  "overload_idle_0x69_count": {},
  "overload_zero_0x00_count": {},
  "tail_rail_bytes": {},
  "tail_idle_bytes": {},
  "tail_error_rms": {:.6e},
  "reference_error_rms": {:.6e},
  "elapsed_seconds": {:.6},
  "state_after_recovery": {}
}}"#,
            config.mode,
            config.rate,
            config.order,
            n,
            f_bit_hz,
            modulator.overload_count(),
            step_overloads,
            tail_overloads,
            recovered_stable,
            idle_0x69_count,
            zero_0x00_count,
            tail_rail_bytes,
            tail_idle_bytes,
            tail_error_rms,
            reference_error_rms,
            elapsed.as_secs_f64(),
            format_state_json(modulator.state_slice())
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
    }
}

fn run_benchmark(
    config: &HarnessConfig,
    modulator: &mut Modulator,
    cascade_stages: usize,
    baseband_fs: u32,
    pin_desc: &str,
) {
    let multiplier = 1usize << cascade_stages;
    // The production tile, executed as the worker does: in subtiles that keep the expanded PCM
    // cache-hot (`DSD_SUBTILE_SAMPLES` in `audigma-engine/src/worker.rs`).
    const DSD_SUBTILE_SAMPLES: usize = 16_384;
    let tile_baseband = pipeline_benchmark::TILE_BASEBAND_FRAMES;
    let subtile_baseband = tile_baseband.min((DSD_SUBTILE_SAMPLES / multiplier).max(1));
    let tile_expanded = tile_baseband * multiplier;
    let subtile_expanded = subtile_baseband * multiplier;

    let mut cascade = HalfBandCascade::new(
        config.phase,
        config.stage0_filter(),
        cascade_stages,
        subtile_baseband,
    );
    let mut bb_scratch = vec![0.0f64; tile_baseband];
    let mut exp_scratch = vec![0.0f64; tile_expanded];
    let mut out_tile_bytes = vec![0u8; tile_expanded / 8];

    // Pre-populate input with sine tone
    let amp = 10.0_f64.powf(-6.0 / 20.0);
    for (i, s) in bb_scratch.iter_mut().enumerate() {
        let t = i as f64 / baseband_fs as f64;
        *s = amp * (2.0 * PI * 1000.0 * t).sin();
    }

    let mut process_tile = |modulator: &mut Modulator| {
        for ((bb, exp), bytes) in bb_scratch
            .chunks(subtile_baseband)
            .zip(exp_scratch.chunks_mut(subtile_expanded))
            .zip(out_tile_bytes.chunks_mut(subtile_expanded / 8))
        {
            cascade.process_tile(bb, exp).unwrap();
            modulator.process_tile_bytes(exp, bytes).unwrap();
        }
    };

    // Warm up cache and pipelines
    for _ in 0..100 {
        process_tile(modulator);
    }

    // 20k blocks by default: p99.9 is then the 20th-worst block, not the 2nd-worst.
    let bench_blocks = config.bench_blocks;
    let mut block_times_ns = Vec::with_capacity(bench_blocks);

    let total_start = Instant::now();
    for _ in 0..bench_blocks {
        let block_start = Instant::now();
        process_tile(modulator);
        block_times_ns.push(block_start.elapsed().as_nanos() as u64);
    }
    let total_elapsed = total_start.elapsed();

    block_times_ns.sort_unstable();
    let min_ns = block_times_ns[0];
    let max_ns = *block_times_ns.last().unwrap();
    let p50_ns = block_times_ns[bench_blocks * 50 / 100];
    let p90_ns = block_times_ns[bench_blocks * 90 / 100];
    let p99_ns = block_times_ns[bench_blocks * 99 / 100];
    let p999_ns = block_times_ns[bench_blocks * 999 / 1000];
    let avg_ns = block_times_ns.iter().sum::<u64>() / bench_blocks as u64;

    let audio_block_duration_sec = tile_baseband as f64 / baseband_fs as f64;
    let audio_block_duration_micros = audio_block_duration_sec * 1_000_000.0;
    let total_audio_duration_sec = bench_blocks as f64 * audio_block_duration_sec;
    let throughput_x_realtime = total_audio_duration_sec / total_elapsed.as_secs_f64();
    let p999_percent_of_budget = ((p999_ns as f64 / 1_000.0) / audio_block_duration_micros) * 100.0;

    if let Some(ref path) = config.out_json {
        let json = format!(
            r#"{{
  "mode": "{}",
  "rate": "{}",
  "order": {},
  "apodization": "{}",
  "bench_blocks": {},
  "baseband_block_frames": {},
  "audio_block_duration_micros": {:.2},
  "throughput_x_realtime": {:.2},
  "min_micros": {:.3},
  "avg_micros": {:.3},
  "p50_micros": {:.3},
  "p90_micros": {:.3},
  "p99_micros": {:.3},
  "p999_micros": {:.3},
  "max_micros": {:.3},
  "p999_percent_of_budget": {:.2},
  "placement": "{}"
}}"#,
            config.mode,
            config.rate,
            config.order,
            config.apodization,
            bench_blocks,
            tile_baseband,
            audio_block_duration_micros,
            throughput_x_realtime,
            min_ns as f64 / 1000.0,
            avg_ns as f64 / 1000.0,
            p50_ns as f64 / 1000.0,
            p90_ns as f64 / 1000.0,
            p99_ns as f64 / 1000.0,
            p999_ns as f64 / 1000.0,
            max_ns as f64 / 1000.0,
            p999_percent_of_budget,
            pin_desc
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
    }
}
