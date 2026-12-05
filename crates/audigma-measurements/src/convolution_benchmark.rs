//! `benchmark-convolution` mode of `measure_harness`: the per-channel FIR convolution stage
//! ([`audigma_dsp::convolution::Convolver`]) timed per call on one thread.
//!
//! Grid: running rate x IR length x per-call size. Per (rate, call size) a one-partition IR (`B` taps)
//! is timed as well; its cost per sample is the fixed per-sample cost (copies, FFT pair, partition 0)
//! that `ns_per_tap_per_sample` subtracts: `(avg_ns_per_sample - baseline_avg_ns_per_sample) / taps`.
//!
//! The IR is deterministic pseudo-random taps with an exponential decay (-60 dB at the last tap) at the
//! running rate; the stimulus is a -6 dBFS 1 kHz sine. Only the `process` call is timed.
//!
//! A tile is 256 samples at the running rate (several calls for call size 64) and its budget is
//! `256 / rate`. That is a stand-in: it is exact for the running rate, but the engine counts the real
//! budget at the baseband rate.
//!
//! The prepare time is the one-off off-thread cost, measured once per (rate, IR length): `resample_ir`
//! of a 48 kHz IR of the same duration to the running rate (plus, on the 44.1 kHz row, of a 44.1 kHz
//! one) and `CompiledConvolution::compile` (which includes the peak grid).

use std::f64::consts::TAU;
use std::fs::File;
use std::hint::black_box;
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use audigma_dsp::PreampMode;
use audigma_dsp::ScopedFtzDaz;
use audigma_dsp::convolution::{
    CompiledConvolution, ConvolutionFilter, Convolver, block_size_for_rate, resample_ir,
};

const WARMUP_TILES: usize = 200;
/// Tile of the engine's stage calls (samples at the running rate).
const TILE: usize = 256;
const TONE_HZ: f64 = 1000.0;
const TONE_AMPLITUDE: f64 = 0.5;
/// Distinct tiles in the stimulus loop.
const LOOP_TILES: usize = 64;
const SOURCE_RATES: [u32; 2] = [48_000, 44_100];

struct Args {
    blocks: usize,
    pin: bool,
    out_json: Option<String>,
    rates: Vec<u32>,
    ir_seconds: Vec<f64>,
    call_sizes: Vec<usize>,
}

fn list<T: std::str::FromStr>(s: &str, what: &str) -> Vec<T> {
    let v: Vec<T> = s
        .split(',')
        .map(|x| {
            x.trim()
                .parse()
                .unwrap_or_else(|_| panic!("Invalid {what}: {x}"))
        })
        .collect();
    assert!(!v.is_empty(), "--{what} must not be empty");
    v
}

fn parse(args: &[String]) -> Args {
    let mut a = Args {
        blocks: crate::DEFAULT_BENCH_BLOCKS,
        pin: false,
        out_json: None,
        rates: vec![44_100, 96_000, 192_000, 384_000, 352_800],
        ir_seconds: vec![0.1, 0.5, 1.0, 2.0],
        call_sizes: vec![64, 256],
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => i += 1,
            "--blocks" => {
                i += 1;
                a.blocks = args[i].parse().expect("Invalid blocks");
                assert!(a.blocks > 0, "--blocks must be positive");
            }
            "--pin" => a.pin = true,
            "--rates" => {
                i += 1;
                a.rates = list(&args[i], "rates");
            }
            "--ir-seconds" => {
                i += 1;
                a.ir_seconds = list(&args[i], "ir-seconds");
            }
            "--call-sizes" => {
                i += 1;
                a.call_sizes = list(&args[i], "call-sizes");
                assert!(
                    a.call_sizes
                        .iter()
                        .all(|&c| c > 0 && TILE.is_multiple_of(c)),
                    "--call-sizes must divide {TILE}"
                );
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

/// Deterministic noise (splitmix64) under an exponential decay reaching -60 dB at the last tap.
fn make_ir(len: usize) -> Vec<f64> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let decay = 10f64.ln() * 3.0 / len as f64;
    (0..len)
        .map(|n| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let noise = (z >> 11) as f64 / (1u64 << 52) as f64 - 1.0;
            noise * (-decay * n as f64).exp()
        })
        .collect()
}

fn tone(rate: u32) -> Vec<f64> {
    let frames = LOOP_TILES * TILE;
    // Whole number of cycles over the loop, so the wrap is seamless.
    let cycles = (TONE_HZ * frames as f64 / f64::from(rate)).round();
    (0..frames)
        .map(|n| TONE_AMPLITUDE * (TAU * cycles * n as f64 / frames as f64).sin())
        .collect()
}

/// `16 * (P - 1) * (B + 1) + 72 * B`, the documented `Convolver` state size.
fn state_bytes(filter: &ConvolutionFilter) -> usize {
    let (b, p) = (filter.block_size(), filter.partitions());
    16 * (p - 1) * (b + 1) + 72 * b
}

fn pct(sorted: &[u64], per_mille: usize) -> u64 {
    sorted[(sorted.len() * per_mille / 1000).min(sorted.len() - 1)]
}

struct Timing {
    avg_ns_per_sample: f64,
    call_p999_ns: u64,
    call_max_ns: u64,
    tile_p999_ns: u64,
    tile_max_ns: u64,
    boundary_avg_ns: f64,
    boundary_max_ns: u64,
}

/// Times `blocks` tiles of `call` samples per call after the warmup.
fn time_filter(
    filter: &Arc<ConvolutionFilter>,
    input: &[f64],
    call: usize,
    blocks: usize,
) -> Timing {
    let block = filter.block_size();
    let mut conv = Convolver::new(filter.clone());
    let mut out = vec![0.0f64; call];
    let warmup_calls = WARMUP_TILES * TILE / call;
    let calls = blocks * TILE / call;
    let mut pos = 0usize;
    let mut done = 0usize;
    let mut run = |conv: &mut Convolver| -> (u64, bool) {
        let chunk = &input[pos..pos + call];
        pos = (pos + call) % input.len();
        done += call;
        let boundary = done.is_multiple_of(block);
        let start = Instant::now();
        conv.process(black_box(chunk), &mut out);
        let ns = start.elapsed().as_nanos() as u64;
        black_box(&out);
        (ns, boundary)
    };
    for _ in 0..warmup_calls {
        run(&mut conv);
    }
    let per_tile = TILE / call;
    let mut call_ns = Vec::with_capacity(calls);
    let mut tile_ns = Vec::with_capacity(calls / per_tile + 1);
    let (mut tile_acc, mut boundary_sum, mut boundary_n, mut boundary_max) =
        (0u64, 0u64, 0u64, 0u64);
    for k in 0..calls {
        let (ns, boundary) = run(&mut conv);
        call_ns.push(ns);
        tile_acc += ns;
        if (k + 1) % per_tile == 0 {
            tile_ns.push(tile_acc);
            tile_acc = 0;
        }
        if boundary {
            boundary_sum += ns;
            boundary_n += 1;
            boundary_max = boundary_max.max(ns);
        }
    }
    let total: u64 = call_ns.iter().sum();
    call_ns.sort_unstable();
    tile_ns.sort_unstable();
    Timing {
        avg_ns_per_sample: total as f64 / (calls * call) as f64,
        call_p999_ns: pct(&call_ns, 999),
        call_max_ns: *call_ns.last().unwrap(),
        tile_p999_ns: pct(&tile_ns, 999),
        tile_max_ns: *tile_ns.last().unwrap(),
        boundary_avg_ns: if boundary_n == 0 {
            f64::NAN
        } else {
            boundary_sum as f64 / boundary_n as f64
        },
        boundary_max_ns: boundary_max,
    }
}

struct Row {
    rate: u32,
    ir_seconds: Option<f64>,
    taps: usize,
    call: usize,
    block: usize,
    partitions: usize,
    timing: Timing,
    /// `None` for the baseline row.
    ns_per_tap_per_sample: Option<f64>,
    tile_budget_ns: f64,
    memory_bytes: usize,
    heap_bytes: usize,
    state_bytes: usize,
    prepare: Option<Prepare>,
}

#[derive(Clone)]
struct Prepare {
    resample_48k_ms: f64,
    resample_44k1_ms: Option<f64>,
    compile_ms: f64,
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e3
}

fn compile(rate: u32, ir: &[f64]) -> Arc<ConvolutionFilter> {
    CompiledConvolution::compile(rate, &[ir], 0, PreampMode::Auto)
        .unwrap_or_else(|e| panic!("compile failed at {rate} Hz, {} taps: {e}", ir.len()))
        .filters
        .remove(0)
}

fn prepare(rate: u32, seconds: f64) -> Prepare {
    let source = |hz: u32| make_ir((seconds * f64::from(hz)).round() as usize);
    let timed_resample = |hz: u32| {
        let ir = source(hz);
        let start = Instant::now();
        let out = resample_ir(&[ir], hz, rate).expect("resample");
        (ms(start), out)
    };
    let (resample_48k_ms, resampled) = timed_resample(SOURCE_RATES[0]);
    let resample_44k1_ms = (rate == SOURCE_RATES[1]).then(|| timed_resample(SOURCE_RATES[1]).0);
    let start = Instant::now();
    let compiled = CompiledConvolution::compile(
        rate,
        &resampled.channels,
        resampled.lead_samples,
        PreampMode::Auto,
    )
    .expect("compile");
    let compile_ms = ms(start);
    black_box(compiled);
    Prepare {
        resample_48k_ms,
        resample_44k1_ms,
        compile_ms,
    }
}

pub fn run_cli(args: &[String]) {
    let a = parse(args);
    let pin_desc = if a.pin {
        crate::pin_like_runtime()
    } else {
        "unpinned (not requested)".to_string()
    };
    let _ftz = ScopedFtzDaz::new();
    let mut rows: Vec<Row> = Vec::new();
    for &rate in &a.rates {
        let block = block_size_for_rate(rate);
        let input = tone(rate);
        let tile_budget_ns = TILE as f64 / f64::from(rate) * 1e9;
        // Baseline: one partition (`B` taps), per call size.
        let base_filter = compile(rate, &make_ir(block));
        let baselines: Vec<Timing> = a
            .call_sizes
            .iter()
            .map(|&call| time_filter(&base_filter, &input, call, a.blocks))
            .collect();
        for (&call, timing) in a.call_sizes.iter().zip(baselines) {
            eprintln!("rate {rate} baseline call {call} done");
            rows.push(Row {
                rate,
                ir_seconds: None,
                taps: block,
                call,
                block,
                partitions: 1,
                timing,
                ns_per_tap_per_sample: None,
                tile_budget_ns,
                memory_bytes: base_filter.heap_bytes() + state_bytes(&base_filter),
                heap_bytes: base_filter.heap_bytes(),
                state_bytes: state_bytes(&base_filter),
                prepare: None,
            });
        }
        for &seconds in &a.ir_seconds {
            let taps = (seconds * f64::from(rate)).round() as usize;
            let prep = prepare(rate, seconds);
            let ir = make_ir(taps);
            let filter = compile(rate, &ir);
            drop(ir);
            for &call in &a.call_sizes {
                let timing = time_filter(&filter, &input, call, a.blocks);
                let base = rows
                    .iter()
                    .find(|r| r.rate == rate && r.ir_seconds.is_none() && r.call == call)
                    .expect("baseline row")
                    .timing
                    .avg_ns_per_sample;
                let per_tap = (timing.avg_ns_per_sample - base) / taps as f64;
                eprintln!("rate {rate} ir {seconds}s call {call} done");
                rows.push(Row {
                    rate,
                    ir_seconds: Some(seconds),
                    taps,
                    call,
                    block,
                    partitions: filter.partitions(),
                    timing,
                    ns_per_tap_per_sample: Some(per_tap),
                    tile_budget_ns,
                    memory_bytes: filter.heap_bytes() + state_bytes(&filter),
                    heap_bytes: filter.heap_bytes(),
                    state_bytes: state_bytes(&filter),
                    prepare: Some(prep.clone()),
                });
            }
        }
    }
    print_table(&rows, &a, &pin_desc);
    if let Some(path) = &a.out_json {
        let mut f = File::create(path).unwrap();
        f.write_all(json(&rows, &a, &pin_desc).as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
    }
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn print_table(rows: &[Row], a: &Args, pin_desc: &str) {
    println!(
        "# benchmark-convolution ({} timed tiles, {WARMUP_TILES} warmup, {pin_desc})\n",
        a.blocks
    );
    println!(
        "Tile = {TILE} samples at the running rate, budget = {TILE} / rate. This is a stand-in: exact for the\n\
         running rate, but the engine counts the real budget at the baseband rate. `ns/tap/sample` is\n\
         (avg ns/sample - baseline avg ns/sample at the same rate and call size) / taps; baseline = 1 partition.\n\
         Prepare = resample_ir from 48 kHz (44.1 kHz row: also from 44.1 kHz) + compile, once per rate and IR length.\n"
    );
    println!(
        "| rate | IR s | taps | B | P | call | avg ns/sample | ns/tap/sample | call p99.9 us | call max us | \
         tile p99.9 % | tile max % | boundary avg us | boundary max us | heap+state MiB | prepare ms (resample 48k / 44.1k / compile) |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for r in rows {
        let t = &r.timing;
        let us = |ns: u64| ns as f64 / 1e3;
        let tile_pct = |ns: u64| ns as f64 / r.tile_budget_ns * 100.0;
        let ir = r
            .ir_seconds
            .map_or("baseline".to_string(), |s| s.to_string());
        let per_tap = r
            .ns_per_tap_per_sample
            .map_or("-".to_string(), |v| format!("{v:.4}"));
        let prep = r.prepare.as_ref().map_or("-".to_string(), |p| {
            format!(
                "{:.1} / {} / {:.1}",
                p.resample_48k_ms,
                p.resample_44k1_ms
                    .map_or("-".to_string(), |v| format!("{v:.1}")),
                p.compile_ms
            )
        });
        println!(
            "| {} | {} | {} | {} | {} | {} | {:.2} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {} |",
            r.rate,
            ir,
            r.taps,
            r.block,
            r.partitions,
            r.call,
            t.avg_ns_per_sample,
            per_tap,
            us(t.call_p999_ns),
            us(t.call_max_ns),
            tile_pct(t.tile_p999_ns),
            tile_pct(t.tile_max_ns),
            t.boundary_avg_ns / 1e3,
            us(t.boundary_max_ns),
            mib(r.memory_bytes),
            prep
        );
    }
}

fn num(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.4}")
    } else {
        "null".to_string()
    }
}

fn json(rows: &[Row], a: &Args, pin_desc: &str) -> String {
    let body: Vec<String> = rows
        .iter()
        .map(|r| {
            let t = &r.timing;
            let tile_pct = |ns: u64| ns as f64 / r.tile_budget_ns * 100.0;
            let opt = |v: Option<f64>| v.map_or("null".to_string(), num);
            let prep = r.prepare.as_ref().map_or("null".to_string(), |p| {
                format!(
                    r#"{{"resample_48k_ms": {}, "resample_44k1_ms": {}, "compile_ms": {}}}"#,
                    num(p.resample_48k_ms),
                    opt(p.resample_44k1_ms),
                    num(p.compile_ms)
                )
            });
            format!(
                r#"    {{"rate_hz": {}, "ir_seconds": {}, "taps": {}, "block": {}, "partitions": {}, "call_samples": {}, "baseline": {}, "avg_ns_per_sample": {}, "ns_per_tap_per_sample": {}, "call_p999_ns": {}, "call_max_ns": {}, "tile_budget_ns": {}, "tile_p999_ns": {}, "tile_max_ns": {}, "tile_p999_percent_of_budget": {}, "tile_max_percent_of_budget": {}, "boundary_avg_ns": {}, "boundary_max_ns": {}, "filter_heap_bytes": {}, "state_bytes": {}, "memory_bytes": {}, "prepare": {}}}"#,
                r.rate,
                opt(r.ir_seconds),
                r.taps,
                r.block,
                r.partitions,
                r.call,
                r.ir_seconds.is_none(),
                num(t.avg_ns_per_sample),
                opt(r.ns_per_tap_per_sample),
                t.call_p999_ns,
                t.call_max_ns,
                num(r.tile_budget_ns),
                t.tile_p999_ns,
                t.tile_max_ns,
                num(tile_pct(t.tile_p999_ns)),
                num(tile_pct(t.tile_max_ns)),
                num(t.boundary_avg_ns),
                t.boundary_max_ns,
                r.heap_bytes,
                r.state_bytes,
                r.memory_bytes,
                prep
            )
        })
        .collect();
    format!(
        "{{\n  \"mode\": \"benchmark-convolution\",\n  \"bench_blocks\": {},\n  \"warmup_tiles\": {WARMUP_TILES},\n  \"tile_samples\": {TILE},\n  \"tile_budget_note\": \"tile = 256 samples at the running rate; stand-in, the engine counts the budget at the baseband rate\",\n  \"placement\": \"{}\",\n  \"rows\": [\n{}\n  ]\n}}",
        a.blocks,
        pin_desc,
        body.join(",\n")
    )
}
