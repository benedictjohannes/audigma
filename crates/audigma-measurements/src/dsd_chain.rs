//! `dsd-chain` mode of `measure_harness`: the production worker input stage for a DSD target, built as
//! `OfflinePipeline::prepare_with_dsd_input` builds it with the default settings, either for a raw DSD
//! input whose bit rate equals the target's (same-rate remodulation) or for a PCM input at the target
//! family's base rate (44.1/48 kHz, `--source pcm`).
//!
//! Chain: raw DSD bytes -> DSD decode/decimation to the intermediate rate (`[input.dsd] gain_db`), or PCM
//! at the base rate -> profile gain `L - M` (the offline single-pass gain, `GainRamp::constant`) ->
//! parametric EQ (`--eq`, optional) -> DC blocker -> half-band cascade -> modulator (production TPDF
//! dither, `seed_base + channel`) -> 1-bit output. One channel per `--positions` entry (default one,
//! `FL`), every channel fed the same source, executed inline on the calling thread.
//!
//! The source is generated here. DSD: a coherent 1 kHz sine through a production modulator at the source
//! rate (`--source sine:<dBFS>` or `sine:max`, the highest `L` of any shipped order and NTF preset at that
//! rate), all ones (`ones`, +1.0 DC after decimation) or a 100%-modulation square wave of whole-byte
//! runs near 1 kHz (`square`). PCM (`pcm`): the `--tones` stimulus of the `chain` mode (`<hz>:<dBFS>`
//! components coherent with the record, 0 Hz = DC, `none` = digital silence). Sine and PCM sources settle
//! the chain (DC blocker: 30 time constants) before the `--samples`-bit record; the 100% sources start
//! cold, so the record holds the stream onset.
//!
//! EQ: `--eq` (+ `--eq-overlay`) in the `eq-impulse` syntax (`type:freq:q[:gain][@FL+FR]`), compiled by
//! `CompiledEq::compile` for `--positions` at the processor's cascade input rate with the auto-preamp
//! (`PreampMode::Auto`), as `OfflinePipeline` compiles the configured slots, and passed in
//! `InputTileControls.eq`. The JSON gives the realised chain's gain (`CompiledEq::magnitude`, preamp
//! included) at every tone per channel, so the analysis can hold a tone to its requested level plus the
//! EQ gain.
//!
//! Telemetry covers the whole run: overloads (all channels), true per-sample modulator state peaks (a
//! shadow per-sample path per channel, bit-exact against the worker's tile output until an overload), the
//! modulator input peak (the cascade output) and, for DSD sources, the decimated PCM peak before the
//! profile gain (a second production `HalfBandDecimationCascade` fed the same bytes). `--out-bin` holds
//! the record of every channel, one after the other.

use std::f64::consts::PI;
use std::fs::File;
use std::io::Write;
use std::time::Instant;

use audigma_dsp::{
    CompiledEq, DC_BLOCKER_CORNER_HZ, DitherType, DsdBitRateHz, DspConfiguration, EqFilter,
    HalfBandDecimationCascade, Modulator, ModulatorNtf, OverloadPolicy, PcmRateHz, PreampMode,
    STABILITY_THRESHOLD, TargetRateSpec, max_stable_input_dbfs, select_dsd_intermediate_rate,
};
use audigma_engine::TileProcessorExtras;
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
/// DC blocker settling before the record of a sine or PCM source, in time constants (as the `chain` mode).
const SETTLE_TIME_CONSTANTS: f64 = 30.0;

#[derive(Clone, Copy)]
enum SourceKind {
    /// Peak level in dBFS; `None`: the highest shipped `L` at the source rate.
    Sine(Option<f64>),
    Ones,
    Square,
    /// PCM at the base rate: `Args::tones`.
    Pcm,
}

struct Args {
    rate: String,
    order: u8,
    ntf: ModulatorNtf,
    margin_db: f64,
    source: SourceKind,
    /// `--source pcm`: (frequency in Hz, 0 = DC; peak level in dBFS of the PCM input).
    tones: Vec<(f64, f64)>,
    eq_filters: Vec<EqFilter>,
    eq_overlay: Option<Vec<EqFilter>>,
    /// Channel positions: one processed channel each, and the positions the EQ compiles for.
    positions: Vec<String>,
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
        tones: Vec::new(),
        eq_filters: Vec::new(),
        eq_overlay: None,
        positions: vec!["FL".to_string()],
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
                    "pcm" => SourceKind::Pcm,
                    "sine:max" => SourceKind::Sine(None),
                    other => {
                        let db = other
                            .strip_prefix("sine:")
                            .unwrap_or_else(|| panic!("Unknown source: {other}"));
                        SourceKind::Sine(Some(db.parse().expect("Invalid sine level")))
                    }
                };
            }
            "--tones" => {
                i += 1;
                a.tones = crate::parse_tones(&args[i]);
            }
            "--eq" => {
                i += 1;
                a.eq_filters = crate::linear_modes::parse_filters(&args[i]);
            }
            "--eq-overlay" => {
                i += 1;
                a.eq_overlay = Some(crate::linear_modes::parse_filters(&args[i]));
            }
            "--positions" => {
                i += 1;
                a.positions = args[i].split(',').map(str::to_string).collect();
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
/// target's order first, then the preset order of `ModulatorNtf::ALL`). A `level` above every shipped `L` is clamped
/// to the highest `L`: no shipped modulator could produce it. Returns (order, preset, its `L`, level).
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
            } else {
                (h_order, h_ntf, h_limit, db.min(h_limit))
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
            SourceKind::Pcm => unreachable!("a PCM source has no DSD stream"),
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
    let (bit_rate, f_bit_hz, _, base_rate_hz) = crate::parse_rate(&a.rate);
    let multiplier = a.rate.split('_').next().unwrap();
    let pcm_source = matches!(a.source, SourceKind::Pcm);
    let channels = a.positions.len();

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

    // The input as `FileAudioInput` opens it (`convert`/`play`): a raw DSD input at its intermediate rate
    // with the decode gain, or PCM at the family's base rate.
    let dsd_gain_db = settings
        .input
        .as_ref()
        .map(|i| i.dsd_gain_db())
        .unwrap_or(0.0);
    let (input_rate, dsd_input) = if pcm_source {
        let rate = PcmRateHz::new(base_rate_hz).expect("base rate");
        (rate, None)
    } else {
        let rate = select_dsd_intermediate_rate(
            bit_rate,
            None,
            settings.resolved_dsd_max_intermediate_rate_hz(),
        );
        let stages = bit_rate
            .power_of_two_decimation_stages_to(rate)
            .expect("DSD rate decimates to the intermediate rate") as usize;
        let decode = DsdDecodeConfig {
            decimation_stages: stages,
            gain_db: dsd_gain_db,
        };
        (rate, Some(decode))
    };
    let dsd_stages = dsd_input.map_or(0, |d| d.decimation_stages);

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
        dsd: dsd_input,
        resampling,
    };
    let target_dsd = topology
        .target_dsd_config(&plan.dsp_config)
        .expect("DSD target");
    let mut processor = TileProcessor::new_with_input(
        channels,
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
        TileProcessorExtras::default(),
    )
    .unwrap_or_else(|e| panic!("Failed to build the processor: {e}"));

    // The EQ as `OfflinePipeline` compiles the configured slots: at the cascade input rate, auto-preamp.
    let eq_rate = processor.cascade_input_rate();
    let eq = CompiledEq::compile(
        &a.eq_filters,
        a.eq_overlay.as_deref(),
        &a.positions,
        eq_rate,
        PreampMode::Auto,
        audigma_dsp::FilterPhase::Minimum,
    )
    .unwrap_or_else(|e| panic!("the EQ does not compile: {e:?}"));

    // `OfflinePipeline::run`, single-pass gain staging.
    let gain_db = plan.dsp_config.total_configured_gain_db();
    let linear_gain = DspConfiguration::compute_linear_gain(gain_db, false);
    let limit_dbfs = plan.dsp_config.max_stable_input_dbfs;
    let margin_db = plan.dsp_config.safety_margin_db;

    // Shadows of the workers' modulators (channel `ch`: `seed_base + ch`) for the true per-sample state peaks.
    let mut trackers: Vec<PeakTracker> = (0..channels)
        .map(|ch| {
            let mut shadow = Modulator::new(
                target_dsd.modulator_order,
                target_dsd.modulator_ntf,
                target_dsd.bit_rate,
                target_dsd.dither,
                target_dsd.overload_policy,
            )
            .unwrap_or_else(|e| panic!("Failed to initialize modulator: {e}"));
            shadow.set_dither_seed(target_dsd.seed_base.wrapping_add(ch as u64));
            PeakTracker::new(&shadow)
        })
        .collect();

    // Input per tile: PCM frames or DSD bytes; output bits per tile.
    let mult = processor.rate_multiplier();
    let (tile_in, tile_bits) = if pcm_source {
        let frames = processor.input_frame_capacity();
        (frames, frames * mult)
    } else {
        let bytes = processor.input_dsd_byte_capacity();
        (bytes, bytes * 8)
    };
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
    let tau = 1.0 / (2.0 * PI * DC_BLOCKER_CORNER_HZ);
    let settle =
        ((SETTLE_TIME_CONSTANTS * tau * f_bit_hz as f64) as usize).div_ceil(tile_bits) * tile_bits;
    // PCM components: (k cycles per record, peak amplitude of the PCM input); k = 0 is DC.
    let components: Vec<(u64, f64)> = a
        .tones
        .iter()
        .map(|&(f, db)| {
            let k = if f == 0.0 {
                0
            } else {
                ((f * n as f64) / f_bit_hz as f64).round().max(1.0) as u64
            };
            (k, 10.0_f64.powf(db / 20.0))
        })
        .collect();
    // (k, level in dBFS) of every tone the record carries, for the analysis.
    let mut tones: Vec<(u64, f64)> = Vec::new();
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
            tones.push((source.k, s_level));
            let json = format!(
                r#""kind": "sine", "level_dbfs": {s_level}, "f_hz": {f_hz:.6}, "k_bin": {}, "modulator_order": {s_order}, "modulator_ntf": "{}", "modulator_limit_dbfs": {s_limit}, "dither_seed": {SOURCE_SEED}"#,
                source.k,
                s_ntf.name()
            );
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
        SourceKind::Pcm => {
            tones.extend(
                components
                    .iter()
                    .zip(&a.tones)
                    .map(|(&(k, _), &(_, db))| (k, db)),
            );
            (
                settle,
                format!(r#""kind": "pcm", "rate_hz": {base_rate_hz}"#),
            )
        }
    };
    // The PCM stimulus at base-rate frame `idx` (record frame 0 = 0; periodic over the record).
    let n_frames = (n / mult) as i64;
    let pcm_sample = |idx: i64| -> f64 {
        let pos = idx.rem_euclid(n_frames) as f64;
        components
            .iter()
            .map(|&(k, amp)| {
                if k == 0 {
                    amp
                } else {
                    amp * (2.0 * PI * k as f64 * pos / n_frames as f64).sin()
                }
            })
            .sum()
    };

    let mut decoder = (!pcm_source)
        .then(|| HalfBandDecimationCascade::new(dsd_stages, tile_bits).with_gain_db(dsd_gain_db));
    let mut decoded = vec![0.0f64; tile_bits >> dsd_stages];
    let mut decoded_record = Vec::with_capacity(if pcm_source { 0 } else { n_dec });
    let gains = vec![FrameGain::Preserve; processor.tile_baseband_frames()];
    let mut in_bytes = vec![0u8; if pcm_source { 0 } else { tile_in }];
    let mut in_pcm = vec![0.0f64; if pcm_source { tile_in } else { 0 }];
    let mut records: Vec<Vec<u8>> = vec![Vec::with_capacity(n / 8); channels];

    let (mut dec_peak, mut dec_peak_record) = (0.0f64, 0.0f64);
    let (mut x_peak, mut x_peak_record) = (0.0f64, 0.0f64);
    let start = Instant::now();
    let mut offset = 0;
    while offset < settle_bits + n {
        let in_record = offset >= settle_bits;
        let overloads_before = processor.total_overload_count();
        if let Some(decoder) = decoder.as_mut() {
            source.fill(offset, &mut in_bytes);
            let frames = decoder.process_dsd_bytes(&in_bytes, &mut decoded).unwrap();
            let d = decoded[..frames].iter().fold(0.0f64, |p, x| p.max(x.abs()));
            dec_peak = dec_peak.max(d);
            if in_record {
                dec_peak_record = dec_peak_record.max(d);
                decoded_record.extend_from_slice(&decoded[..frames]);
            }
            let baseband = processor.dsd_baseband_frames(tile_in).unwrap();
            processor
                .process_input_dsd(
                    &vec![&in_bytes[..]; channels],
                    InputTileControls {
                        frame_gains: &gains[..baseband],
                        gain: GainRamp::constant(linear_gain),
                        drift_ppm: 0.0,
                        eq: EqControls::current(eq.as_ref()),
                        loudness: None,
                        crossfeed: None,
                        hook: audigma_engine::HookControls::none(),
                        dsd_safety_margin_db: 0.0,
                    },
                )
                .unwrap();
        } else {
            let first = (offset as i64 - settle_bits as i64) / mult as i64;
            for (i, s) in in_pcm.iter_mut().enumerate() {
                *s = pcm_sample(first + i as i64);
            }
            let baseband = processor.pcm_baseband_frames(tile_in).unwrap();
            processor
                .process_input_pcm(
                    &vec![&in_pcm[..]; channels],
                    InputTileControls {
                        frame_gains: &gains[..baseband],
                        gain: GainRamp::constant(linear_gain),
                        drift_ppm: 0.0,
                        eq: EqControls::current(eq.as_ref()),
                        loudness: None,
                        crossfeed: None,
                        hook: audigma_engine::HookControls::none(),
                        dsd_safety_margin_db: 0.0,
                    },
                )
                .unwrap();
        }
        let overloaded = processor.total_overload_count() != overloads_before;
        for (ch, tracker) in trackers.iter_mut().enumerate() {
            let x = processor.channel_pcm(ch);
            let bytes = processor.channel_dsd(ch);
            assert_eq!(bytes.len() * 8, tile_bits, "output bits per tile");
            tracker.track(x, bytes, overloaded);
            let p = x.iter().fold(0.0f64, |p, v| p.max(v.abs()));
            x_peak = x_peak.max(p);
            if in_record {
                x_peak_record = x_peak_record.max(p);
                records[ch].extend_from_slice(bytes);
            }
        }
        offset += tile_bits;
    }
    let elapsed = start.elapsed();

    if let Some(path) = &a.out_bin {
        let mut file = File::create(path).unwrap();
        for record in &records {
            file.write_all(record).unwrap();
        }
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
        // Gain of the realised chain (preamp included) at frequency `f`, per channel, in dB.
        let eq_gain_db = |f: f64| -> String {
            let gains: Vec<String> = (0..channels)
                .map(|ch| {
                    let g = eq.as_ref().map_or(0.0, |eq| db(eq.magnitude(ch, f)));
                    format!("{g:.12}")
                })
                .collect();
            format!("[{}]", gains.join(", "))
        };
        let tones_json: Vec<String> = tones
            .iter()
            .map(|&(k, level)| {
                let f = k as f64 * f_bit_hz as f64 / n as f64;
                format!(
                    r#"{{"f_hz": {f:.6}, "k_bin": {k}, "level_dbfs": {level}, "eq_gain_db": {}}}"#,
                    eq_gain_db(f)
                )
            })
            .collect();
        let eq_json = eq.as_ref().map_or("null".to_string(), |eq| {
            format!(
                r#"{{"rate_hz": {}, "preamp_db": {}, "peak_gain_db": {}, "overlay_active": {}}}"#,
                eq.rate().get(),
                eq.preamp_db(),
                eq.peak_gain_db(),
                eq.overlay_active()
            )
        });
        let positions: Vec<String> = a.positions.iter().map(|p| format!(r#""{p}""#)).collect();
        let max_state: Vec<f64> = (0..trackers[0].peak.len())
            .map(|i| trackers.iter().map(|t| t.peak[i]).fold(0.0, f64::max))
            .collect();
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
  "input_rate_hz": {},
  "intermediate_rate_hz": {},
  "dsd_decimation_stages": {dsd_stages},
  "cascade_stages": {},
  "dsd_gain_db": {dsd_gain_db},
  "limit_dbfs": {limit_dbfs},
  "margin_db": {margin_db},
  "gain_db": {gain_db},
  "positions": [{}],
  "eq": {eq_json},
  "source": {{{source_json}, "overload_count": {source_overloads}}},
  "tones": [{}],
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
            input_rate.get(),
            intermediate_rate.get(),
            topology.cascade_stages,
            positions.join(", "),
            tones_json.join(", "),
            decoded_record.len(),
            elapsed.as_secs_f64(),
            processor.total_overload_count(),
            crate::format_state_json(&max_state),
            trackers
                .iter()
                .map(PeakTracker::overall)
                .fold(0.0, f64::max),
            trackers.iter().all(|t| t.compare),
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
