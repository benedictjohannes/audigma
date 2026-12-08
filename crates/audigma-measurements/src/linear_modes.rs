//! Linear-path measurement modes of `measure_harness`: the real half-band cascade, the polyphase
//! resamplers and the parametric EQ, driven through the production types (`Design.md §8`).
//!
//! Nothing here re-implements DSP. The constants that shape the analysis (tap counts, phase
//! counts, resampling ratio) are read back from `audigma_dsp` so the analysis cannot drift from
//! the implementation. Output is raw little-endian `f64` samples plus a JSON description; all
//! analysis happens in `tools/measure/spectral/`.
//!
//! Modes:
//! - `cascade-impulse`: unit impulse through `HalfBandCascade`; the response of the implemented
//!   cascade (phase, apodization, stage count).
//! - `cascade-tone`: coherent tones through the same cascade (cross-check of the impulse response).
//! - `src-tone`: coherent tones through `PolyphaseResampler` (rational or ASRC, optional drift).
//! - `src-tables`: the bank a `PolyphaseResampler` builds for `--src-mode/--in-hz/--out-hz`, row-major.
//! - `eq-impulse`: unit impulse through `CompiledEq::process` (per channel, in blocks) for `--filters`
//!   (+ `--overlay`) at `--rate-hz`; the JSON adds the chain's preamp, peak and its own `|H|` at
//!   log-spaced FFT bins (method check). `--eq-phase linear` renders the FIR and runs it on the
//!   convolver state of the engine's linear EQ stage; the response is then `delay_samples` (`D`) behind
//!   the zero-phase one, and `check_mag` is the analytic target the FIR is held to.
//! - `convolution-impulse`: a deterministic test IR (`--ir-kind minimum|linear|boost`) built at `--in-hz`,
//!   resampled to `--out-hz` (`resample_ir`), compiled (`Auto` and `Fixed(0)`) and a unit impulse run through
//!   `Convolver::process` in alternating 37- and 256-sample calls. The bin holds, in order: the source IR, the
//!   resampled IR, the `Auto` output, the `Fixed(0)` output.

use std::f64::consts::PI;
use std::fs::File;
use std::io::Write;

use audigma_dsp::convolution::{
    CompiledConvolution, Convolver, ConvolverState, Crossfade, FadePath, block_size_for_rate,
    resample_ir,
};
use audigma_dsp::{
    Apodization, CompiledEq, EQ_MAX_SECTIONS_PER_CHANNEL, EqFilter, EqFilterType, FilterPhase,
    HalfBandCascade, PcmRateHz, PolyphaseResampler, PreampMode, SvfState,
    linear_stage_delay_samples, linear_taps,
};

/// Modes handled by this module.
pub const MODES: &[&str] = &[
    "cascade-impulse",
    "cascade-tone",
    "src-tone",
    "src-tables",
    "eq-impulse",
    "convolution-impulse",
];

const TILE_BASEBAND: usize = 64;
/// Baseband frames of steady-state signal fed before recording (well beyond any filter delay).
const WARMUP_BASEBAND: usize = 128 * TILE_BASEBAND;
const TONE_AMPLITUDE: f64 = 0.5;
/// Output frames discarded by `src-tone` before recording (far above the resampler's taps).
const SRC_WARMUP_OUTPUT: usize = 4096;
const SRC_CHUNK_INPUT: usize = 256;
/// `eq-impulse`: frames per `CompiledEq::process` call (an engine subtile is of this order).
const EQ_BLOCK: usize = 1024;
/// `eq-impulse --frames auto`: the response is recorded until a whole block stays below this, then up to
/// the next power of two (FFT size). At most [`EQ_MAX_FRAMES`].
const EQ_TAIL_LEVEL: f64 = 1e-15;
const EQ_MIN_FRAMES: usize = 16_384;
const EQ_MAX_FRAMES: usize = 1 << 23;
/// `eq-impulse`: FFT bins at which the chain's own `|H|` is written for the method check.
const EQ_CHECK_BINS: usize = 512;

struct Args {
    mode: String,
    phase: FilterPhase,
    apodization: Apodization,
    stages: Option<usize>,
    base_hz: f64,
    n_bb: usize,
    tones_hz: Vec<f64>,
    src_asrc: bool,
    in_hz: u32,
    out_hz: u32,
    ppm: f64,
    n_out: usize,
    out_bin: Option<String>,
    out_json: Option<String>,
    eq_rate_hz: u32,
    eq_filters: Vec<EqFilter>,
    eq_overlay: Option<Vec<EqFilter>>,
    eq_positions: Vec<String>,
    eq_preamp: PreampMode,
    /// `None` = auto.
    eq_frames: Option<usize>,
    /// `eq-impulse`: `minimum` (the SVF chain) or `linear` (the FIR on the convolver state).
    eq_phase: FilterPhase,
    ir_kind: String,
}

fn parse(args: &[String]) -> Args {
    let mut a = Args {
        mode: String::new(),
        phase: FilterPhase::Linear,
        apodization: Apodization::Off,
        stages: None,
        base_hz: 44_100.0,
        n_bb: 512,
        tones_hz: Vec::new(),
        src_asrc: false,
        in_hz: 44_100,
        out_hz: 48_000,
        ppm: 0.0,
        n_out: 131_072,
        out_bin: None,
        out_json: None,
        eq_rate_hz: 48_000,
        eq_filters: Vec::new(),
        eq_overlay: None,
        eq_positions: vec!["FL".to_string()],
        eq_preamp: PreampMode::Auto,
        eq_frames: None,
        eq_phase: FilterPhase::Minimum,
        ir_kind: "minimum".to_string(),
    };
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        i += 1;
        let val = args.get(i).cloned().unwrap_or_default();
        match flag {
            "--mode" => a.mode = val,
            "--phase" => {
                a.phase = match val.as_str() {
                    "linear" => FilterPhase::Linear,
                    "minimum" => FilterPhase::Minimum,
                    other => panic!("Unknown phase: {other}"),
                }
            }
            "--apodization" => {
                a.apodization = Apodization::from_name(&val)
                    .unwrap_or_else(|| panic!("Unknown apodization: {val}"))
            }
            "--stages" => a.stages = Some(val.parse().expect("Invalid stages")),
            "--base-hz" => a.base_hz = val.parse().expect("Invalid base-hz"),
            "--n-bb" => a.n_bb = val.parse().expect("Invalid n-bb"),
            "--tones-hz" => {
                a.tones_hz = val
                    .split(',')
                    .map(|t| t.parse().expect("Invalid tone"))
                    .collect()
            }
            "--src-mode" => {
                a.src_asrc = match val.as_str() {
                    "rational" => false,
                    "asrc" => true,
                    other => panic!("Unknown src-mode: {other}"),
                }
            }
            "--in-hz" => a.in_hz = val.parse().expect("Invalid in-hz"),
            "--out-hz" => a.out_hz = val.parse().expect("Invalid out-hz"),
            "--ppm" => a.ppm = val.parse().expect("Invalid ppm"),
            "--n-out" => a.n_out = val.parse().expect("Invalid n-out"),
            "--out-bin" => a.out_bin = Some(val),
            "--out-json" => a.out_json = Some(val),
            "--rate-hz" => a.eq_rate_hz = val.parse().expect("Invalid rate-hz"),
            "--filters" => a.eq_filters = parse_filters(&val),
            "--overlay" => a.eq_overlay = Some(parse_filters(&val)),
            "--positions" => a.eq_positions = val.split(',').map(str::to_string).collect(),
            "--preamp" => {
                a.eq_preamp = match val.as_str() {
                    "auto" => PreampMode::Auto,
                    db => PreampMode::Fixed(db.parse().expect("Invalid preamp")),
                }
            }
            "--eq-phase" => {
                a.eq_phase = match val.as_str() {
                    "linear" => FilterPhase::Linear,
                    "minimum" => FilterPhase::Minimum,
                    other => panic!("Unknown eq-phase: {other}"),
                }
            }
            "--frames" => {
                a.eq_frames = match val.as_str() {
                    "auto" => None,
                    n => Some(n.parse().expect("Invalid frames")),
                }
            }
            "--ir-kind" => a.ir_kind = val,
            other => panic!("Unknown argument: {other}"),
        }
        i += 1;
    }
    a
}

/// Returns `true` and runs the mode when `--mode` names one of [`MODES`].
pub fn dispatch(args: &[String]) -> bool {
    let mode = args
        .windows(2)
        .find(|w| w[0] == "--mode")
        .map(|w| w[1].as_str());
    if !mode.is_some_and(|m| MODES.contains(&m)) {
        return false;
    }
    let a = parse(args);
    match a.mode.as_str() {
        "cascade-impulse" => cascade_impulse(&a),
        "cascade-tone" => cascade_tone(&a),
        "src-tone" => src_tone(&a),
        "src-tables" => src_tables(&a),
        "eq-impulse" => eq_impulse(&a),
        "convolution-impulse" => convolution_impulse(&a),
        _ => unreachable!(),
    }
    true
}

fn write_f64(path: &Option<String>, samples: &[f64]) {
    if let Some(path) = path {
        let mut bytes = Vec::with_capacity(samples.len() * 8);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        File::create(path).unwrap().write_all(&bytes).unwrap();
    }
}

fn write_json(path: &Option<String>, body: &str) {
    if let Some(path) = path {
        File::create(path)
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
    }
}

fn phase_name(p: FilterPhase) -> &'static str {
    match p {
        FilterPhase::Linear => "linear",
        FilterPhase::Minimum => "minimum",
    }
}

fn require_stages(a: &Args) -> usize {
    a.stages.expect("--stages is required for cascade modes")
}

fn new_cascade(a: &Args, stages: usize) -> HalfBandCascade {
    let applied = a.apodization.applied_at(PcmRateHz::new(a.base_hz as u32));
    HalfBandCascade::new(a.phase, applied, stages, TILE_BASEBAND)
}

fn cascade_impulse(a: &Args) {
    let stages = require_stages(a);
    assert!(
        a.n_bb.is_multiple_of(TILE_BASEBAND),
        "--n-bb must be a multiple of 64"
    );
    let mult = 1usize << stages;
    let mut cascade = new_cascade(a, stages);
    let mut out = vec![0.0f64; a.n_bb * mult];
    let mut input = [0.0f64; TILE_BASEBAND];
    for t in 0..a.n_bb / TILE_BASEBAND {
        input.fill(0.0);
        if t == 0 {
            input[0] = 1.0;
        }
        let o = t * TILE_BASEBAND * mult;
        cascade
            .process_tile(&input, &mut out[o..o + TILE_BASEBAND * mult])
            .unwrap();
    }
    write_f64(&a.out_bin, &out);
    write_json(
        &a.out_json,
        &format!(
            r#"{{"mode":"cascade-impulse","phase":"{}","apodization":"{}","stages":{},"mult":{},"n_bb":{},"base_hz":{},"group_delay_output_samples":{}}}"#,
            phase_name(a.phase),
            a.apodization.name(),
            stages,
            mult,
            a.n_bb,
            a.base_hz,
            cascade.total_group_delay_output_samples()
        ),
    );
}

fn cascade_tone(a: &Args) {
    let stages = require_stages(a);
    assert!(
        a.n_bb.is_multiple_of(TILE_BASEBAND),
        "--n-bb must be a multiple of 64"
    );
    let mult = 1usize << stages;
    let mut all = Vec::with_capacity(a.tones_hz.len() * a.n_bb * mult);
    let mut tones_json = Vec::new();
    for &f in &a.tones_hz {
        let k = ((f * a.n_bb as f64 / a.base_hz).round() as usize).max(1);
        let f_eff = k as f64 * a.base_hz / a.n_bb as f64;
        let mut cascade = new_cascade(a, stages);
        let mut input = [0.0f64; TILE_BASEBAND];
        let mut out = vec![0.0f64; TILE_BASEBAND * mult];
        let total = WARMUP_BASEBAND + a.n_bb;
        for t in 0..total / TILE_BASEBAND {
            for (j, s) in input.iter_mut().enumerate() {
                let idx = (t * TILE_BASEBAND + j) as i64 - WARMUP_BASEBAND as i64;
                *s = TONE_AMPLITUDE
                    * (2.0 * PI * (k as f64) * (idx.rem_euclid(a.n_bb as i64) as f64)
                        / a.n_bb as f64)
                        .sin();
            }
            cascade.process_tile(&input, &mut out).unwrap();
            if t * TILE_BASEBAND >= WARMUP_BASEBAND {
                all.extend_from_slice(&out);
            }
        }
        tones_json.push(format!(r#"{{"f_hz":{f_eff:.6},"k":{k}}}"#));
    }
    write_f64(&a.out_bin, &all);
    write_json(
        &a.out_json,
        &format!(
            r#"{{"mode":"cascade-tone","phase":"{}","apodization":"{}","stages":{},"mult":{},"n_bb":{},"base_hz":{},"amplitude":{},"tones":[{}]}}"#,
            phase_name(a.phase),
            a.apodization.name(),
            stages,
            mult,
            a.n_bb,
            a.base_hz,
            TONE_AMPLITUDE,
            tones_json.join(",")
        ),
    );
}

fn src_tone(a: &Args) {
    let mut all = Vec::with_capacity(a.tones_hz.len() * a.n_out);
    let mut tones_json = Vec::new();
    let mut ratio = 0.0;
    let mut table_phases = 0;
    let mut taps = 0;
    for &f in &a.tones_hz {
        let mut src = make_src(a);
        src.set_drift_ppm(a.ppm);
        ratio = src.input_per_output_ratio();
        table_phases = src.table_phases();
        taps = src.taps_per_phase();
        // Coherent over the recorded output: k cycles in n_out output frames.
        let cycles_per_out = f / a.out_hz as f64 * (a.out_hz as f64 / a.in_hz as f64) * ratio;
        let k = ((cycles_per_out * a.n_out as f64).round() as usize).max(1);
        let f_in = k as f64 * a.in_hz as f64 / (a.n_out as f64 * ratio);

        let want = SRC_WARMUP_OUTPUT + a.n_out;
        let mut produced_total = 0usize;
        let mut n_in: u64 = 0;
        let mut pending: Vec<f64> = Vec::new();
        let mut out = vec![0.0f64; SRC_CHUNK_INPUT * 4 + 64];
        while produced_total < want {
            for _ in 0..SRC_CHUNK_INPUT {
                let phase = 2.0 * PI * f_in * (n_in as f64) / a.in_hz as f64;
                pending.push(TONE_AMPLITUDE * phase.sin());
                n_in += 1;
            }
            let (consumed, produced) = src.process(&pending, &mut out);
            pending.drain(..consumed);
            for &s in &out[..produced] {
                if produced_total >= SRC_WARMUP_OUTPUT && produced_total < want {
                    all.push(s);
                }
                produced_total += 1;
            }
        }
        tones_json.push(format!(r#"{{"f_in_hz":{f_in:.6},"k":{k}}}"#));
    }
    write_f64(&a.out_bin, &all);
    write_json(
        &a.out_json,
        &format!(
            r#"{{"mode":"src-tone","src_mode":"{}","in_hz":{},"out_hz":{},"ppm":{},"ratio":{:.12},"table_phases":{},"taps":{},"n_out":{},"amplitude":{},"tones":[{}]}}"#,
            if a.src_asrc { "asrc" } else { "rational" },
            a.in_hz,
            a.out_hz,
            a.ppm,
            ratio,
            table_phases,
            taps,
            a.n_out,
            TONE_AMPLITUDE,
            tones_json.join(",")
        ),
    );
}

fn src_tables(a: &Args) {
    let src = make_src(a);
    write_f64(&a.out_bin, src.bank());
    write_json(
        &a.out_json,
        &format!(
            r#"{{"mode":"src-tables","src_mode":"{}","in_hz":{},"out_hz":{},"phases":{},"taps":{},"rows":{},"first_phase":{},"scale":{:.17e}}}"#,
            if a.src_asrc { "asrc" } else { "rational" },
            a.in_hz,
            a.out_hz,
            src.table_phases(),
            src.taps_per_phase(),
            src.bank().len() / src.taps_per_phase(),
            if a.src_asrc { -1 } else { 0 },
            src.band_limit_scale(),
        ),
    );
}

fn make_src(a: &Args) -> PolyphaseResampler {
    let in_rate = PcmRateHz::new(a.in_hz).expect("unsupported --in-hz");
    let out_rate = PcmRateHz::new(a.out_hz).expect("unsupported --out-hz");
    if a.src_asrc {
        PolyphaseResampler::new_asrc(in_rate, out_rate)
    } else {
        PolyphaseResampler::new_rational(in_rate, out_rate).expect("unsupported ratio")
    }
}

/// Parses `type:freq_hz:q[:gain_db][@POS+POS]`, filters separated by `,` (an empty string is no filter).
pub(crate) fn parse_filters(spec: &str) -> Vec<EqFilter> {
    spec.split(',')
        .filter(|s| !s.is_empty())
        .map(|item| {
            let (params, channels) = match item.split_once('@') {
                Some((p, c)) => (p, Some(c.split('+').map(str::to_string).collect())),
                None => (item, None),
            };
            let fields: Vec<&str> = params.split(':').collect();
            assert!(
                fields.len() == 3 || fields.len() == 4,
                "filter `{item}`: expected type:freq_hz:q[:gain_db]"
            );
            EqFilter {
                filter_type: EqFilterType::from_name(fields[0])
                    .unwrap_or_else(|| panic!("Unknown filter type: {}", fields[0])),
                freq_hz: fields[1].parse().expect("Invalid freq_hz"),
                q: fields[2].parse().expect("Invalid q"),
                gain_db: fields.get(3).map(|g| g.parse().expect("Invalid gain_db")),
                channels,
            }
        })
        .collect()
}

fn eq_impulse(a: &Args) {
    let rate = PcmRateHz::new(a.eq_rate_hz).expect("unsupported --rate-hz");
    let fs = f64::from(rate.get());
    let eq = CompiledEq::compile(
        &a.eq_filters,
        a.eq_overlay.as_deref(),
        &a.eq_positions,
        rate,
        a.eq_preamp,
        a.eq_phase,
    )
    .unwrap_or_else(|e| panic!("EQ compile failed: {e}"));
    let channels = a.eq_positions.len();

    // One response per channel, recorded block by block through the production processing path: the
    // SVF chain for minimum phase, the engine's `ConvolverState` (the linear EQ stage's state, built
    // as the stage builds it) for linear phase, where no chain is the delay path.
    let mut out: Vec<Vec<f64>> = vec![Vec::new(); channels];
    let mut states = vec![[SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL]; channels];
    let mut linear_states: Vec<ConvolverState> = match a.eq_phase {
        FilterPhase::Linear => (0..channels)
            .map(|_| {
                ConvolverState::new(
                    block_size_for_rate(rate.get()),
                    32,
                    linear_stage_delay_samples(rate),
                )
            })
            .collect(),
        FilterPhase::Minimum => Vec::new(),
    };
    let mut block = [0.0f64; EQ_BLOCK];
    let mut dry = [0.0f64; EQ_BLOCK];
    let mut frames = 0;
    loop {
        let mut block_peak = 0.0f64;
        for (ch, response) in out.iter_mut().enumerate() {
            dry.fill(0.0);
            if frames == 0 {
                dry[0] = 1.0;
            }
            match a.eq_phase {
                FilterPhase::Minimum => {
                    block = dry;
                    if let Some(eq) = &eq {
                        let processed = eq.process(ch, &mut states[ch], &mut block);
                        assert!(processed, "minimum-phase chain");
                    }
                }
                FilterPhase::Linear => {
                    let current = match &eq {
                        Some(eq) => FadePath::Filter {
                            filter: eq.fir_filter(ch).expect("linear chain").as_ref(),
                            id: eq.id(),
                        },
                        None => FadePath::Delay,
                    };
                    let plan = Crossfade {
                        current,
                        incoming: None,
                    };
                    linear_states[ch].process_fade(&plan, 0, &dry, &mut block);
                }
            }
            block_peak = block_peak.max(block.iter().fold(0.0, |m, x| m.max(x.abs())));
            response.extend_from_slice(&block);
        }
        frames += EQ_BLOCK;
        let done = match a.eq_frames {
            Some(n) => frames >= n,
            None => {
                frames >= EQ_MAX_FRAMES
                    || (frames >= EQ_MIN_FRAMES
                        && block_peak < EQ_TAIL_LEVEL
                        && frames.is_power_of_two())
            }
        };
        if done {
            break;
        }
    }
    let frames = a.eq_frames.unwrap_or(frames);
    let mut all = Vec::with_capacity(channels * frames);
    for response in &out {
        all.extend_from_slice(&response[..frames]);
    }
    write_f64(&a.out_bin, &all);

    // The chain's own |H| at log-spaced bins of a `frames`-point FFT (exact bin frequencies).
    let half = frames / 2;
    let mut bins: Vec<usize> = (0..EQ_CHECK_BINS)
        .map(|i| {
            (half as f64)
                .powf(i as f64 / (EQ_CHECK_BINS - 1) as f64)
                .round() as usize
        })
        .collect();
    bins.dedup();
    let check_mag: Vec<String> = (0..channels)
        .map(|ch| {
            let mags: Vec<String> = bins
                .iter()
                .map(|&k| {
                    let f = k as f64 * fs / frames as f64;
                    let m = eq.as_ref().map_or(1.0, |eq| eq.magnitude(ch, f));
                    format!("{m:.17e}")
                })
                .collect();
            format!("[{}]", mags.join(","))
        })
        .collect();
    let filter_json = |filters: &[EqFilter]| {
        let items: Vec<String> = filters
            .iter()
            .map(|f| {
                format!(
                    r#"{{"type":"{}","freq_hz":{},"q":{},"gain_db":{},"design_freq_hz":{},"clamped":{}}}"#,
                    f.filter_type,
                    f.freq_hz,
                    f.q,
                    f.gain_db.map_or("null".to_string(), |g| g.to_string()),
                    f.design_freq_hz(rate),
                    f.is_clamped_at(rate)
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    };
    let positions: Vec<String> = a.eq_positions.iter().map(|p| format!(r#""{p}""#)).collect();
    write_json(
        &a.out_json,
        &format!(
            r#"{{"mode":"eq-impulse","rate_hz":{},"eq_phase":"{}","delay_samples":{},"taps":{},"positions":[{}],"frames":{},"compiled":{},"preamp_db":{},"peak_gain_db":{},"overlay_active":{},"filters":{},"overlay":{},"check_bins":[{}],"check_mag":[{}]}}"#,
            rate.get(),
            phase_name(a.eq_phase),
            match a.eq_phase {
                FilterPhase::Linear => linear_stage_delay_samples(rate),
                FilterPhase::Minimum => 0,
            },
            match a.eq_phase {
                FilterPhase::Linear => linear_taps(rate),
                FilterPhase::Minimum => 0,
            },
            positions.join(","),
            frames,
            eq.is_some(),
            eq.as_ref().map_or(0.0, CompiledEq::preamp_db),
            eq.as_ref().map_or(0.0, CompiledEq::peak_gain_db),
            eq.as_ref().is_some_and(CompiledEq::overlay_active),
            filter_json(&a.eq_filters),
            a.eq_overlay
                .as_deref()
                .map_or("null".to_string(), filter_json),
            bins.iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
            check_mag.join(",")
        ),
    );
}

/// `convolution-impulse`: seconds of source IR (the linear kind is symmetric about 20 ms).
const CONV_IR_SECONDS: f64 = 0.25;
const CONV_LINEAR_CENTRE_SECONDS: f64 = 0.02;
/// `convolution-impulse`: call sizes the impulse is fed in, alternating (uneven, one below and one above a block).
const CONV_CALLS: [usize; 2] = [37, 256];
/// Output recorded after the resampled IR's last tap plus the block delay.
const CONV_TAIL: usize = 1024;

/// Damped resonances `(f_hz, tau_s, peak gain)`: tap `n` is `2 g / (tau fs) exp(-n / (tau fs)) cos(2 pi f n / fs +
/// phi)`, whose magnitude peaks at about `g` independent of the rate, with energy at tap 0.
const CONV_RESONANCES: [(f64, f64, f64, f64); 5] = [
    (80.0, 0.040, 0.25, 0.3),
    (450.0, 0.015, 0.30, -0.8),
    (1_800.0, 0.006, 0.25, 1.2),
    (6_000.0, 0.002, 0.20, 0.5),
    (14_000.0, 0.0007, 0.15, -1.0),
];

/// The deterministic test IRs at `fs`:
/// - `minimum`: `0.3 delta` plus the damped resonances; cut-only, energy at tap 0.
/// - `linear`: symmetric about `CONV_LINEAR_CENTRE_SECONDS`, a Hann-windowed 16 kHz low-pass plus a Gaussian-windowed
///   1 kHz bump, scaled by 0.5; cut-only.
/// - `boost`: `delta` plus the resonances at 3.3 times the gain, a peak of about +5.5 dB.
fn convolution_test_ir(kind: &str, fs: f64) -> Vec<f64> {
    let resonances = |h: &mut [f64], gain: f64| {
        for &(f, tau, g, phi) in &CONV_RESONANCES {
            let t = tau * fs;
            for (n, v) in h.iter_mut().enumerate() {
                let n = n as f64;
                *v += gain * 2.0 * g / t * (-n / t).exp() * (2.0 * PI * f * n / fs + phi).cos();
            }
        }
    };
    let sinc = |x: f64| {
        if x == 0.0 {
            1.0
        } else {
            (PI * x).sin() / (PI * x)
        }
    };
    match kind {
        "minimum" => {
            let mut h = vec![0.0; (CONV_IR_SECONDS * fs) as usize];
            h[0] = 0.3;
            resonances(&mut h, 1.0);
            h
        }
        "boost" => {
            let mut h = vec![0.0; (CONV_IR_SECONDS * fs) as usize];
            h[0] = 1.0;
            resonances(&mut h, 3.3);
            h
        }
        "linear" => {
            let c = (CONV_LINEAR_CENTRE_SECONDS * fs).round() as i64;
            let sigma = 0.002 * fs;
            (-c..=c)
                .map(|m| {
                    let m = m as f64;
                    let hann = 0.5 + 0.5 * (PI * m / (c as f64 + 1.0)).cos();
                    let lowpass = 2.0 * 16_000.0 / fs * sinc(2.0 * 16_000.0 * m / fs);
                    // Peak gain 0.3 at 1 kHz: a Gaussian of width sigma has the spectrum peak `sigma sqrt(2 pi) / 2`.
                    let bump = 2.0 * 0.3 / (sigma * (2.0 * PI).sqrt())
                        * (2.0 * PI * 1_000.0 * m / fs).cos()
                        * (-0.5 * (m / sigma) * (m / sigma)).exp();
                    0.5 * (hann * lowpass + bump)
                })
                .collect()
        }
        other => panic!("Unknown ir-kind: {other}"),
    }
}

fn convolution_impulse(a: &Args) {
    let source = convolution_test_ir(&a.ir_kind, f64::from(a.in_hz));
    let resampled = resample_ir(&[source.as_slice()], a.in_hz, a.out_hz)
        .unwrap_or_else(|e| panic!("resample_ir failed: {e}"));
    let taps = &resampled.channels[0];
    let compile = |mode| {
        CompiledConvolution::compile(a.out_hz, &resampled.channels, resampled.lead_samples, mode)
            .unwrap_or_else(|e| panic!("compile failed: {e}"))
    };
    let auto = compile(PreampMode::Auto);
    let fixed = compile(PreampMode::Fixed(0.0));
    let block = auto.filters[0].block_size();
    let total = taps.len() + block + CONV_TAIL;

    let run = |compiled: &CompiledConvolution| {
        let mut convolver = Convolver::new(compiled.filters[0].clone());
        let mut input = vec![0.0; total];
        input[0] = 1.0;
        let mut out = vec![0.0; total];
        let (mut pos, mut call) = (0, 0);
        while pos < total {
            let n = CONV_CALLS[call % CONV_CALLS.len()].min(total - pos);
            convolver.process(&input[pos..pos + n], &mut out[pos..pos + n]);
            pos += n;
            call += 1;
        }
        out
    };
    let out_auto = run(&auto);
    let out_fixed = run(&fixed);

    let mut all = Vec::with_capacity(source.len() + taps.len() + 2 * total);
    for part in [&source, taps, &out_auto, &out_fixed] {
        all.extend_from_slice(part);
    }
    write_f64(&a.out_bin, &all);
    write_json(
        &a.out_json,
        &format!(
            r#"{{"mode":"convolution-impulse","ir_kind":"{}","in_hz":{},"out_hz":{},"source_len":{},"resampled_len":{},"total":{},"block":{},"lead_samples":{},"latency_samples":{},"peak_gain_db":{},"preamp_db":{},"fixed_peak_gain_db":{},"fixed_preamp_db":{}}}"#,
            a.ir_kind,
            a.in_hz,
            a.out_hz,
            source.len(),
            taps.len(),
            total,
            block,
            resampled.lead_samples,
            auto.latency_samples(),
            auto.peak_gain_db,
            auto.preamp_db,
            fixed.peak_gain_db,
            fixed.preamp_db
        ),
    );
}
