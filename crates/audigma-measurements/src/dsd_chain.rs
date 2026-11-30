//! `dsd-chain` mode of `measure_harness`: same-rate DSD -> DSD remodulation through the production
//! worker input stage, built as `OfflinePipeline::prepare_with_dsd_input` builds it with the default
//! settings for a raw DSD input whose bit rate equals the target's.
//!
//! Chain: raw DSD bytes -> DSD decode/decimation to the intermediate rate (`[input.dsd] gain_db`) ->
//! profile gain `L - M` (the offline single-pass gain, `GainRamp::constant`) -> DC blocker ->
//! half-band cascade -> modulator (production TPDF dither, `seed_base` of channel 0) -> 1-bit output.
//! One channel, executed inline on the calling thread (every channel runs the same per-channel path).
//!
//! The DSD source is generated here: a coherent 1 kHz sine through a production modulator at the source
//! rate (`--source sine:<dBFS>` or `sine:max`, the highest `L` of any shipped order and NTF preset at that
//! rate), all ones (`ones`, +1.0 DC after decimation) or a 100%-modulation square wave of whole-byte
//! runs near 1 kHz (`square`). Sine sources settle the chain (DC blocker: 30 time constants) before the
//! `--samples`-bit record; the 100% sources start cold, so the record holds the stream onset.
//!
//! Telemetry covers the whole run: overloads, true per-sample modulator state peaks (shadow per-sample
//! path, bit-exact against the worker's tile output until an overload), the modulator input peak (the
//! cascade output) and the decimated PCM peak before the profile gain (a second production
//! `HalfBandDecimationCascade` fed the same bytes).

use std::f64::consts::PI;
use std::fs::File;
use std::io::Write;
use std::time::Instant;

use audigma_dsp::{
    DC_BLOCKER_CORNER_HZ, DitherType, DsdBitRateHz, DspConfiguration, HalfBandDecimationCascade,
    Modulator, ModulatorNtf, OverloadPolicy, STABILITY_THRESHOLD, TargetRateSpec,
    max_stable_input_dbfs, select_dsd_intermediate_rate,
};
use audigma_engine::{
    DsdDecodeConfig, EqControls, FrameGain, GainRamp, InputDspConfig, InputResampling,
    InputTileControls, PipelineTopology, TileProcessor, WorkerSetup,
};
use audigma_settings::Settings;

use crate::PeakTracker;

/// Modes handled by this module.
pub const MODES: &[&str] = &["dsd-chain"];

/// Baseband tile of `OfflinePipeline::prepare_with_dsd_input`.
const TILE_BASEBAND_FRAMES: usize = 512;
/// Frequency of the sine and square sources.
const SOURCE_HZ: f64 = 1000.0;
/// Dither seed of the source modulator (independent of the target modulator's production seed).
const SOURCE_SEED: u64 = 54_321;
/// DC blocker settling before the record of a sine source, in time constants (as the `chain` mode).
const SETTLE_TIME_CONSTANTS: f64 = 30.0;

#[derive(Clone, Copy)]
enum SourceKind {
    /// Peak level in dBFS; `None`: the highest shipped `L` at the source rate.
    Sine(Option<f64>),
    Ones,
    Square,
}

struct Args {
    rate: String,
    order: u8,
    ntf: ModulatorNtf,
    margin_db: f64,
    source: SourceKind,
    samples: usize,
    out_bin: Option<String>,
    out_pcm: Option<String>,
    out_json: Option<String>,
}

fn parse(args: &[String]) -> Args {
    let mut a = Args {
        rate: "dsd64".to_string(),
        order: 5,
        ntf: ModulatorNtf::Reference,
        margin_db: audigma_dsp::DEFAULT_SAFETY_MARGIN_DB,
        source: SourceKind::Sine(Some(-6.0)),
        samples: 1_048_576,
        out_bin: None,
        out_pcm: None,
        out_json: None,
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => i += 1,
            "--rate" => {
                i += 1;
                a.rate = args[i].clone();
            }
            "--order" => {
                i += 1;
                a.order = args[i].parse().expect("Invalid order");
            }
            "--ntf" => {
                i += 1;
                a.ntf = ModulatorNtf::from_name(&args[i])
                    .unwrap_or_else(|| panic!("Unknown modulator NTF preset: {}", args[i]));
            }
            "--margin-db" => {
                i += 1;
                a.margin_db = args[i].parse().expect("Invalid margin-db");
            }
            "--source" => {
                i += 1;
                a.source = match args[i].as_str() {
                    "ones" => SourceKind::Ones,
                    "square" => SourceKind::Square,
                    "sine:max" => SourceKind::Sine(None),
                    other => {
                        let db = other
                            .strip_prefix("sine:")
                            .unwrap_or_else(|| panic!("Unknown source: {other}"));
                        SourceKind::Sine(Some(db.parse().expect("Invalid sine level")))
                    }
                };
            }
            "--samples" => {
                i += 1;
                a.samples = args[i].parse().expect("Invalid samples");
            }
            "--out-bin" => {
                i += 1;
                a.out_bin = Some(args[i].clone());
            }
            "--out-pcm" => {
                i += 1;
                a.out_pcm = Some(args[i].clone());
            }
            "--out-json" => {
                i += 1;
                a.out_json = Some(args[i].clone());
            }
            other => panic!("Unknown argument: {other}"),
        }
        i += 1;
    }
    a
}

pub fn dispatch(args: &[String]) -> bool {
    let is_mine = args
        .windows(2)
        .any(|w| w[0] == "--mode" && MODES.contains(&w[1].as_str()));
    if !is_mine {
        return false;
    }
    run(&parse(args));
    true
}

/// Every shipped modulator (order, NTF preset) at `bit_rate` with its input limit `L`, as the tables carry them.
fn shipped_limits(bit_rate: DsdBitRateHz) -> Vec<(u8, ModulatorNtf, f64)> {
    (1..=u8::MAX)
        .flat_map(|order| {
            ModulatorNtf::ALL.into_iter().filter_map(move |ntf| {
                max_stable_input_dbfs(order, bit_rate, ntf)
                    .ok()
                    .map(|l| (order, ntf, l))
            })
        })
        .collect()
}

/// The source modulator for a sine at `level` (`None`: the hottest shipped `L`): the target's order with the
/// default preset where it is stable at `level`, otherwise the shipped modulator with the highest `L` (ties: the
/// target's order first, then the preset order of `ModulatorNtf::ALL`). Returns (order, preset, its `L`, level).
fn select_source_modulator(
    bit_rate: DsdBitRateHz,
    target_order: u8,
    level: Option<f64>,
) -> (u8, ModulatorNtf, f64, f64) {
    let all = shipped_limits(bit_rate);
    let mut hottest = all
        .iter()
        .copied()
        .filter(|&(o, _, _)| o == target_order)
        .chain(all.iter().copied().filter(|&(o, _, _)| o != target_order));
    let first = hottest.next().expect("no shipped modulator at this rate");
    let (h_order, h_ntf, h_limit) =
        hottest.fold(first, |best, c| if c.2 > best.2 { c } else { best });
    match level {
        None => (h_order, h_ntf, h_limit, h_limit),
        Some(db) => {
            let default_limit =
                max_stable_input_dbfs(target_order, bit_rate, ModulatorNtf::Reference)
                    .expect("no default modulator for this order and rate");
            if db <= default_limit {
                (target_order, ModulatorNtf::Reference, default_limit, db)
            } else if db <= h_limit {
                (h_order, h_ntf, h_limit, db)
            } else {
                panic!(
                    "no shipped modulator at {bit_rate} is stable at {db} dBFS (highest L {h_limit})"
                )
            }
        }
    }
}

/// Generator of the source DSD stream (MSB-first bytes), continuous over the whole run.
struct Source {
    kind: SourceKind,
    /// Sine: production modulator at the source rate, its peak amplitude and k cycles per `n` bits.
    modulator: Option<Modulator>,
    amp: f64,
    k: u64,
    n: usize,
    /// Square: bytes per half period.
    half_period_bytes: usize,
    scratch: Vec<f64>,
}

impl Source {
    fn fill(&mut self, offset_bits: usize, out: &mut [u8]) {
        match self.kind {
            SourceKind::Sine(_) => {
                let scratch = &mut self.scratch[..out.len() * 8];
                for (i, s) in scratch.iter_mut().enumerate() {
                    let pos = ((offset_bits + i) % self.n) as f64;
                    *s = self.amp * (2.0 * PI * self.k as f64 * pos / self.n as f64).sin();
                }
                self.modulator
                    .as_mut()
                    .unwrap()
                    .process_tile_bytes(scratch, out)
                    .unwrap();
            }
            SourceKind::Ones => out.fill(0xFF),
            SourceKind::Square => {
                let first = offset_bits / 8;
                for (j, b) in out.iter_mut().enumerate() {
                    let half = (first + j) / self.half_period_bytes;
                    *b = if half.is_multiple_of(2) { 0xFF } else { 0x00 };
                }
            }
        }
    }
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-300).log10()
}

fn run(a: &Args) {
    let (bit_rate, f_bit_hz, _, _) = crate::parse_rate(&a.rate);
    let multiplier = a.rate.split('_').next().unwrap();

    // Default settings for a same-rate DSD target; only order, preset and `M` are set.
    let settings = Settings::from_toml_str(&format!(
        "schema_version = 1\n[target]\nformat = \"dsd\"\ndsd_rate = \"{multiplier}\"\n\
         [resampler]\nmodulator_order = {}\nmodulator_ntf = \"{}\"\n\
         [gain]\ndsd_safety_margin_db = {}\n",
        a.order,
        a.ntf.name(),
        a.margin_db
    ))
    .unwrap_or_else(|e| panic!("invalid settings: {e}"));

    // The raw DSD input as `FileAudioInput` opens it (`convert`/`play`): intermediate rate and decode gain.
    let dsd_gain_db = settings
        .input
        .as_ref()
        .map(|i| i.dsd_gain_db())
        .unwrap_or(0.0);
    let input_rate = select_dsd_intermediate_rate(
        bit_rate,
        None,
        settings.resolved_dsd_max_intermediate_rate_hz(),
    );
    let dsd_stages = bit_rate
        .power_of_two_decimation_stages_to(input_rate)
        .expect("DSD rate decimates to the intermediate rate") as usize;
    let dsd_input = DsdDecodeConfig {
        decimation_stages: dsd_stages,
        gain_db: dsd_gain_db,
    };

    // `OfflinePipeline::prepare_with_dsd_input`.
    let plan = settings
        .explain_for_input_rate(input_rate)
        .unwrap_or_else(|e| panic!("no pipeline plan: {e}"));
    assert_eq!(
        plan.stream_spec.target,
        TargetRateSpec::Dsd { bit_rate },
        "the target must be the source's DSD rate"
    );
    let topology = PipelineTopology::resolve(input_rate, plan.stream_spec.target)
        .unwrap_or_else(|e| panic!("no topology: {e}"));
    let intermediate_rate = topology.intermediate_rate;
    let resampling = if topology.requires_rational_src {
        InputResampling::Rational {
            input_rate,
            output_rate: intermediate_rate,
        }
    } else {
        InputResampling::None
    };
    let input_config = InputDspConfig {
        pcm_decimation_stages: topology.decimation_stages,
        dsd: Some(dsd_input),
        resampling,
    };
    let target_dsd = topology
        .target_dsd_config(&plan.dsp_config)
        .expect("DSD target");
    let mut processor = TileProcessor::new_with_input(
        1,
        plan.dsp_config.phase,
        plan.dsp_config.apodization,
        topology,
        TILE_BASEBAND_FRAMES,
        Some(target_dsd.clone()),
        false,
        input_config,
        Some(WorkerSetup {
            workers: Some(0),
            ..Default::default()
        }),
    )
    .unwrap_or_else(|e| panic!("Failed to build the processor: {e}"));

    // `OfflinePipeline::run`, single-pass gain staging.
    let gain_db = plan.dsp_config.total_configured_gain_db();
    let linear_gain = DspConfiguration::compute_linear_gain(gain_db, false);
    let limit_dbfs = plan.dsp_config.max_stable_input_dbfs;
    let margin_db = plan.dsp_config.safety_margin_db;

    // Shadow of the worker's modulator (channel 0: `seed_base + 0`) for the true per-sample state peaks.
    let mut shadow = Modulator::new(
        target_dsd.modulator_order,
        target_dsd.modulator_ntf,
        target_dsd.bit_rate,
        target_dsd.dither,
        target_dsd.overload_policy,
    )
    .unwrap_or_else(|e| panic!("Failed to initialize modulator: {e}"));
    shadow.set_dither_seed(target_dsd.seed_base);
    let mut tracker = PeakTracker::new(&shadow);

    let tile_bytes = processor.input_dsd_byte_capacity();
    let tile_bits = tile_bytes * 8;
    let n = a.samples;
    assert!(
        n.is_multiple_of(tile_bits),
        "--samples must be a multiple of {tile_bits} at this rate"
    );
    let n_dec = n >> dsd_stages;

    // Source stream.
    let mut source = Source {
        kind: a.source,
        modulator: None,
        amp: 0.0,
        k: ((SOURCE_HZ * n as f64) / f_bit_hz as f64).round() as u64,
        n,
        half_period_bytes: (f_bit_hz as f64 / (2.0 * SOURCE_HZ * 8.0)).round() as usize,
        scratch: vec![0.0; tile_bits],
    };
    let (settle_bits, source_json) = match a.source {
        SourceKind::Sine(level) => {
            let (s_order, s_ntf, s_limit, s_level) =
                select_source_modulator(bit_rate, a.order, level);
            let mut m = Modulator::new(
                s_order,
                s_ntf,
                bit_rate,
                DitherType::Tpdf,
                OverloadPolicy::MuteRecover,
            )
            .unwrap();
            m.set_dither_seed(SOURCE_SEED);
            source.modulator = Some(m);
            source.amp = 10.0_f64.powf(s_level / 20.0);
            let f_hz = source.k as f64 * f_bit_hz as f64 / n as f64;
            let json = format!(
                r#""kind": "sine", "level_dbfs": {s_level}, "f_hz": {f_hz:.6}, "k_bin": {}, "modulator_order": {s_order}, "modulator_ntf": "{}", "modulator_limit_dbfs": {s_limit}, "dither_seed": {SOURCE_SEED}"#,
                source.k,
                s_ntf.name()
            );
            let tau = 1.0 / (2.0 * PI * DC_BLOCKER_CORNER_HZ);
            let settle = ((SETTLE_TIME_CONSTANTS * tau * f_bit_hz as f64) as usize)
                .div_ceil(tile_bits)
                * tile_bits;
            (settle, json)
        }
        SourceKind::Ones => (0, r#""kind": "ones""#.to_string()),
        SourceKind::Square => {
            let hp = source.half_period_bytes;
            let f_hz = f_bit_hz as f64 / (16.0 * hp as f64);
            (
                0,
                format!(r#""kind": "square", "half_period_bytes": {hp}, "f_hz": {f_hz:.6}"#),
            )
        }
    };

    let mut decoder =
        HalfBandDecimationCascade::new(dsd_stages, tile_bits).with_gain_db(dsd_gain_db);
    let mut decoded = vec![0.0f64; tile_bits >> dsd_stages];
    let mut decoded_record = Vec::with_capacity(n_dec);
    let gains = vec![FrameGain::Preserve; processor.tile_baseband_frames()];
    let mut in_bytes = vec![0u8; tile_bytes];
    let mut out_bits: Vec<u8> = Vec::with_capacity((settle_bits + n) / 8);

    let (mut dec_peak, mut dec_peak_record) = (0.0f64, 0.0f64);
    let (mut x_peak, mut x_peak_record) = (0.0f64, 0.0f64);
    let start = Instant::now();
    let mut offset = 0;
    while offset < settle_bits + n {
        let in_record = offset >= settle_bits;
        source.fill(offset, &mut in_bytes);

        let frames = decoder.process_dsd_bytes(&in_bytes, &mut decoded).unwrap();
        let d = decoded[..frames].iter().fold(0.0f64, |p, x| p.max(x.abs()));
        dec_peak = dec_peak.max(d);
        if in_record {
            dec_peak_record = dec_peak_record.max(d);
            decoded_record.extend_from_slice(&decoded[..frames]);
        }

        let baseband = processor.dsd_baseband_frames(tile_bytes).unwrap();
        let overloads_before = processor.total_overload_count();
        processor
            .process_input_dsd(
                &[&in_bytes],
                InputTileControls {
                    frame_gains: &gains[..baseband],
                    gain: GainRamp::constant(linear_gain),
                    drift_ppm: 0.0,
                    eq: EqControls::none(),
                },
            )
            .unwrap();
        let x = processor.channel_pcm(0);
        let bytes = processor.channel_dsd(0);
        tracker.track(
            x,
            bytes,
            processor.total_overload_count() != overloads_before,
        );
        let p = x.iter().fold(0.0f64, |p, v| p.max(v.abs()));
        x_peak = x_peak.max(p);
        if in_record {
            x_peak_record = x_peak_record.max(p);
        }
        out_bits.extend_from_slice(bytes);
        offset += tile_bits;
    }
    let elapsed = start.elapsed();
    let record = &out_bits[out_bits.len() - n / 8..];

    if let Some(path) = &a.out_bin {
        File::create(path).unwrap().write_all(record).unwrap();
    }
    if let Some(path) = &a.out_pcm {
        let raw: Vec<u8> = decoded_record
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        File::create(path).unwrap().write_all(&raw).unwrap();
    }
    if let Some(path) = &a.out_json {
        let source_overloads = source.modulator.as_ref().map_or(0, |m| m.overload_count());
        let json = format!(
            r#"{{
  "mode": "dsd-chain",
  "rate": "{}",
  "f_bit_hz": {f_bit_hz},
  "order": {},
  "ntf": "{}",
  "dither": "{:?}",
  "dither_seed": {},
  "overload_policy": "{:?}",
  "intermediate_rate_hz": {},
  "dsd_decimation_stages": {dsd_stages},
  "cascade_stages": {},
  "dsd_gain_db": {dsd_gain_db},
  "limit_dbfs": {limit_dbfs},
  "margin_db": {margin_db},
  "gain_db": {gain_db},
  "source": {{{source_json}, "overload_count": {source_overloads}}},
  "samples": {n},
  "settle_bits": {settle_bits},
  "decimated_samples": {},
  "elapsed_seconds": {:.6},
  "overload_count": {},
  "overload_bound": {STABILITY_THRESHOLD},
  "max_state": {},
  "max_state_overall": {},
  "shadow_bit_exact": {},
  "mod_input_peak": {x_peak:e},
  "mod_input_peak_dbfs": {:.6},
  "mod_input_peak_record_dbfs": {:.6},
  "decimated_peak": {dec_peak:e},
  "decimated_peak_dbfs": {:.6},
  "decimated_peak_record_dbfs": {:.6}
}}"#,
            a.rate,
            a.order,
            target_dsd.modulator_ntf.name(),
            target_dsd.dither,
            target_dsd.seed_base,
            target_dsd.overload_policy,
            intermediate_rate.get(),
            topology.cascade_stages,
            decoded_record.len(),
            elapsed.as_secs_f64(),
            processor.total_overload_count(),
            crate::format_state_json(&tracker.peak),
            tracker.overall(),
            tracker.compare,
            db(x_peak),
            db(x_peak_record),
            db(dec_peak),
            db(dec_peak_record),
        );
        File::create(path)
            .unwrap()
            .write_all(json.as_bytes())
            .unwrap();
    }
}
