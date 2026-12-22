//! `benchmark-pipeline` mode of `measure_harness`: the production worker input stage
//! (`TileProcessor::process_input_*`) timed per tile for one input/output combination.
//!
//! `--channels 1|2` (default 1), executed inline on the calling thread (`WorkerSetup { workers:
//! Some(0) }`): no worker hand-off, one core. Two channels get different tones and run as one worker
//! runs them, with their modulators paired. Per tile this covers what the live loop runs in its workers:
//! raw-DSD unpack and decimation, the pre-modulator gain, rational SRC, the half-band cascade
//! and, for DSD targets, the modulator. Reading the input and writing the output (DoP packing,
//! sample-format conversion, transport) is outside the timed region.
//!
//! `--loudness static|sweep` adds the loudness stage (workers' five-section bank per sample, and with
//! `sweep` the per-dispatch blend) and reports the loop-side controller step per tile
//! (`loudness_update_*_micros`: slews, warm solve, peak, section design) separately from the tile time.
//!
//! `--convolution <seconds>` adds the per-channel FIR convolution stage (a pseudo-random decaying IR of
//! that length at the cascade input rate, after the EQ) and reports its latency in samples.
//!
//! `--eq none|static|fade|fade-start` selects the EQ load and `--eq-phase minimum|linear` the phase of the
//! chains and of the pool's EQ stage (default `minimum`). `fade` is the steady crossfade; `fade-start`
//! drives the production `EqResolver`: a new chain (three cycled, each unseen by the stage) is published
//! every `eq_fade_period_tiles` tiles, long enough for the fade to start (the resolver's lead
//! `eq_fade_lead_samples`: 0 in minimum phase, `2B` in linear), complete and be promoted, and every tile
//! is timed, so p99.9 and the maximum are the worst fade-related tiles. The JSON records `eq_phase` and
//! `eq_stage_delay_samples`. The EQ runs at the cascade
//! input rate (`eq_rate_hz`), which the input and output together fix: a same-family input at or below the
//! output keeps its rate, a cross-family one is matched to the target family's tier, and DSD is decoded to
//! its intermediate rate first.
//!
//! The topology, input stage and tile size are the ones `OfflinePipeline` / `LivePipeline` build;
//! only the stimulus is synthetic (one tone per channel at -6 dBFS, periodic over a short loop).

use std::f64::consts::TAU;
use std::fs::File;
use std::hint::black_box;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use audigma_dsp::convolution::{CompiledConvolution, Convolver, MAX_IR_SECONDS};
use audigma_dsp::crossfeed::{CrossfeedParams, CrossfeedState};
use audigma_dsp::{
    Apodization, CompiledEq, DitherType, DsdBitRateHz, EQ_MAX_FILTERS_PER_PRESET,
    EQ_MAX_SECTIONS_PER_CHANNEL, EqFilter, EqFilterType, FilterPhase, ModulatorNtf, OverloadPolicy,
    PcmRateHz, PreampMode, SampleFormat, ScopedFtzDaz, TargetRateSpec,
};
use audigma_engine::ConvolutionBank;
use audigma_engine::CrossfeedSlew;
use audigma_engine::TileProcessorExtras;
use audigma_engine::eq_resolver::{EqResolver, EqSlot};
use audigma_engine::{
    ChannelInputDecimator, DsdDecodeConfig, EqControls, FrameGain, GainRamp, InputDspConfig,
    InputResampling, InputTileControls, LoudnessSlew, LoudnessTarget, PipelineTopology,
    TargetDsdConfig, TileProcessor, WorkerSetup,
};
use rtrb::RingBuffer;

/// Modes handled by this module.
pub const MODES: &[&str] = &[
    "benchmark-pipeline",
    "benchmark-decimation",
    "benchmark-convolution",
];

/// Baseband tile of the live loop (`live_pipeline.rs`, `TILE_BASEBAND_FRAMES`).
pub const TILE_BASEBAND_FRAMES: usize = 256;
/// Distinct input tiles in the stimulus loop; the tone is periodic over the whole loop.
const LOOP_TILES: usize = 64;
const WARMUP_TILES: usize = 200;
/// Tiles added to a fade's lead plus length before the next `fade-start` publish.
const FADE_PERIOD_MARGIN_TILES: u64 = 4;
const TONE_AMPLITUDE: f64 = 0.5;
/// Tone of each channel.
const TONES_HZ: [f64; 2] = [1000.0, 1700.0];

/// The `--convolution <seconds>` load: a deterministic pseudo-random IR (splitmix64 noise, decaying to
/// -60 dB at the last tap) of that length at `rate`, compiled with an `Auto` preamp, off the timed
/// path. Every channel gets a different IR, so none share a prepared filter.
fn load_compiled(rate: PcmRateHz, seconds: f64, channels: usize) -> CompiledConvolution {
    let len = ((seconds * f64::from(rate.get())).round() as usize).max(1);
    let decay = 10f64.ln() * 3.0 / len as f64;
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut ir = || -> Vec<f64> {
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
    };
    let irs: Vec<Vec<f64>> = (0..channels).map(|_| ir()).collect();
    CompiledConvolution::compile(rate.get(), &irs, 0, PreampMode::Auto)
        .unwrap_or_else(|e| panic!("Cannot compile a {seconds} s IR at {rate} Hz: {e}"))
}

/// Parses `--convolution`: seconds in `(0, MAX_IR_SECONDS]`, or `0` for off.
fn parse_convolution_seconds(value: &str) -> f64 {
    let seconds: f64 = value.parse().expect("Invalid convolution seconds");
    assert!(
        (0.0..=MAX_IR_SECONDS).contains(&seconds),
        "--convolution must be within 0..={MAX_IR_SECONDS} seconds"
    );
    seconds
}

struct Args {
    input: String,
    output: String,
    channels: usize,
    order: u8,
    phase: FilterPhase,
    apodization: Apodization,
    blocks: usize,
    pin: bool,
    out_json: Option<String>,
    eq: EqLoad,
    /// Phase of the EQ chains and of the pool's EQ stage (`--eq-phase`).
    eq_phase: FilterPhase,
    loudness: LoudnessLoad,
    /// Convolution IR length in seconds (`--convolution`); 0 is off.
    convolution: f64,
}

/// Loudness load of the timed tiles (`--loudness`).
#[derive(Clone, Copy, PartialEq)]
enum LoudnessLoad {
    /// No stage: the production path without loudness.
    None,
    /// A static stage at level -35 dB (full strength): five sections per sample, no per-tile solve.
    Static,
    /// The volume sweeps continuously between -5 and -60 dB (the level offset reverses before it
    /// settles), so the loop-side controller solves every tile and the workers blend the sections
    /// inside every dispatch: the worst case.
    Sweep,
}

impl LoudnessLoad {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Static => "static",
            Self::Sweep => "sweep",
        }
    }

    /// The target of loudness tile `tile`.
    fn target(self, tile: usize) -> LoudnessTarget {
        // 90 tiles of 5.8 ms (256 frames at 44.1 kHz) move the level 52 dB at the slew rate: the
        // sweep reverses before it arrives, at every input rate the level moves at least 20 dB.
        let level_db = match self {
            Self::Sweep if (tile / 90) % 2 == 1 => -5.0,
            Self::Sweep => -60.0,
            _ => -35.0,
        };
        LoudnessTarget {
            enabled: true,
            level_db,
            strength: 1.0,
            cap_db: audigma_dsp::loudness::MAX_BOOST_DB,
            digital_volume_db: 0.0,
        }
    }
}

/// EQ load of the timed tiles (`--eq`).
#[derive(Clone, Copy, PartialEq)]
enum EqLoad {
    /// No chain: the production path without EQ.
    None,
    /// One chain of [`EQ_MAX_SECTIONS_PER_CHANNEL`] sections (a full primary and overlay).
    Static,
    /// Two such chains crossfading on every sample of every tile: the steady fade, twice the
    /// sections plus the mix (linear phase: two MAC passes and two inverse FFTs per block).
    Fade,
    /// A new chain, one the stage has not seen, is published every few tiles and faded in by the
    /// production `EqResolver` (IIR: a zeroed bank, from the next tile; linear phase: the incoming
    /// filter first seen `2B` samples ahead of its start, so it is deferred or spread, see
    /// `ConvolverState::process_fade`).
    FadeStart,
}

impl EqLoad {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Static => "static",
            Self::Fade => "fade",
            Self::FadeStart => "fade-start",
        }
    }
}

/// A full chain (32 primary + 32 overlay peaking sections, none flat) at `rate`. `shift` moves the
/// gains so two chains differ.
fn full_chain(rate: PcmRateHz, shift: f64, phase: FilterPhase, channels: usize) -> CompiledEq {
    let filters = |gain: f64, offset: f64| -> Vec<EqFilter> {
        (0..EQ_MAX_FILTERS_PER_PRESET)
            .map(|k| {
                let freq = 30.0 * (16_000.0f64 / 30.0).powf((k as f64 + offset) / 32.0);
                let mut f = EqFilter::new(EqFilterType::Peaking, freq);
                f.gain_db = Some(if k % 2 == 0 { gain } else { -gain });
                f.q = 1.0;
                f
            })
            .collect()
    };
    let chain = CompiledEq::compile(
        &filters(2.0 + shift, 0.0),
        Some(&filters(1.5 + shift, 0.5)),
        &["FL", "FR"][..channels],
        rate,
        PreampMode::Auto,
        phase,
    )
    .expect("benchmark chain compiles")
    .expect("benchmark chain is not flat");
    if let Some(sections) = chain.chain(0) {
        assert_eq!(sections.sections().len(), EQ_MAX_SECTIONS_PER_CHANNEL);
    }
    chain
}

fn parse(args: &[String]) -> Args {
    let mut a = Args {
        input: "pcm44".to_string(),
        output: "dsd256".to_string(),
        channels: 1,
        order: 5,
        phase: FilterPhase::Linear,
        apodization: Apodization::Off,
        blocks: crate::DEFAULT_BENCH_BLOCKS,
        pin: false,
        out_json: None,
        eq: EqLoad::None,
        eq_phase: FilterPhase::Minimum,
        loudness: LoudnessLoad::None,
        convolution: 0.0,
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => i += 1,
            "--input" => {
                i += 1;
                a.input = args[i].clone();
            }
            "--output" => {
                i += 1;
                a.output = args[i].clone();
            }
            "--channels" => {
                i += 1;
                a.channels = args[i].parse().expect("Invalid channels");
                assert!(
                    (1..=TONES_HZ.len()).contains(&a.channels),
                    "--channels must be 1 or 2"
                );
            }
            "--order" => {
                i += 1;
                a.order = args[i].parse().expect("Invalid order");
            }
            "--phase" => {
                i += 1;
                a.phase = match args[i].as_str() {
                    "linear" => FilterPhase::Linear,
                    "minimum" => FilterPhase::Minimum,
                    other => panic!("Unknown phase: {other}"),
                };
            }
            "--apodization" => {
                i += 1;
                a.apodization = Apodization::from_name(&args[i])
                    .unwrap_or_else(|| panic!("Unknown apodization: {}", args[i]));
            }
            "--blocks" => {
                i += 1;
                a.blocks = args[i].parse().expect("Invalid blocks");
                assert!(a.blocks > 0, "--blocks must be positive");
            }
            "--pin" => a.pin = true,
            "--eq" => {
                i += 1;
                a.eq = match args[i].as_str() {
                    "none" => EqLoad::None,
                    "static" => EqLoad::Static,
                    "fade" => EqLoad::Fade,
                    "fade-start" => EqLoad::FadeStart,
                    other => panic!("Unknown eq load: {other} (none|static|fade|fade-start)"),
                };
            }
            "--eq-phase" => {
                i += 1;
                a.eq_phase = match args[i].as_str() {
                    "linear" => FilterPhase::Linear,
                    "minimum" => FilterPhase::Minimum,
                    other => panic!("Unknown eq-phase: {other} (minimum|linear)"),
                };
            }
            "--loudness" => {
                i += 1;
                a.loudness = match args[i].as_str() {
                    "none" => LoudnessLoad::None,
                    "static" => LoudnessLoad::Static,
                    "sweep" => LoudnessLoad::Sweep,
                    other => panic!("Unknown loudness load: {other} (none|static|sweep)"),
                };
            }
            "--convolution" => {
                i += 1;
                a.convolution = parse_convolution_seconds(&args[i]);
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
    let mode = args
        .windows(2)
        .find(|w| w[0] == "--mode")
        .map(|w| w[1].as_str());
    match mode {
        Some("benchmark-decimation") => run_decimation(&parse_decimation(args)),
        Some("benchmark-convolution") => crate::convolution_benchmark::run_cli(args),
        _ => run(&parse(args)),
    }
    true
}

/// Looped, tile-aligned stimulus of every channel in the input's native form.
enum Stimulus {
    Pcm(Vec<Vec<f64>>),
    /// MSB-first packed DSD bytes.
    Dsd {
        bytes: Vec<Vec<u8>>,
        tile_bytes: usize,
    },
}

fn pcm_stimulus(rate: PcmRateHz, tone_hz: f64) -> Vec<f64> {
    let frames = LOOP_TILES * TILE_BASEBAND_FRAMES;
    // Whole number of cycles over the loop, so the wrap is seamless.
    let cycles = (tone_hz * frames as f64 / rate.get() as f64).round();
    (0..frames)
        .map(|n| TONE_AMPLITUDE * (TAU * cycles * n as f64 / frames as f64).sin())
        .collect()
}

/// First-order delta-sigma encoding of the tone. Only the decode cost matters here, not the
/// encoder's noise shaping.
fn dsd_stimulus(bit_rate: DsdBitRateHz, tile_bytes: usize, tone_hz: f64) -> Vec<u8> {
    let bits = LOOP_TILES * tile_bytes * 8;
    let cycles = (tone_hz * bits as f64 / bit_rate.get() as f64).round();
    let mut bytes = vec![0u8; bits / 8];
    let mut integrator = 0.0f64;
    for n in 0..bits {
        let x = TONE_AMPLITUDE * (TAU * cycles * n as f64 / bits as f64).sin();
        let y = if integrator >= 0.0 { 1.0 } else { -1.0 };
        integrator += x - y;
        if y > 0.0 {
            bytes[n / 8] |= 0x80 >> (n % 8);
        }
    }
    bytes
}

/// Tile `tile` of every channel; the last channel fills the unused entries.
fn tile_of_each<T>(channels: &[Vec<T>], tile: usize, len: usize) -> [&[T]; TONES_HZ.len()] {
    std::array::from_fn(|ch| &channels[ch.min(channels.len() - 1)][tile * len..][..len])
}

fn run(a: &Args) {
    let pin_desc = if a.pin {
        crate::pin_like_runtime()
    } else {
        "unpinned (not requested)".to_string()
    };

    // DSD input is decoded to the intermediate rate `AudioStreamInfo::new_dsd` advertises.
    let (input_rate, dsd_input) = match a.input.as_str() {
        "pcm44" => (PcmRateHz::PCM_44100, None),
        "pcm48" => (PcmRateHz::PCM_48000, None),
        "pcm88" => (PcmRateHz::PCM_88200, None),
        "pcm96" => (PcmRateHz::PCM_96000, None),
        "pcm176" => (PcmRateHz::PCM_176400, None),
        "pcm192" => (PcmRateHz::PCM_192000, None),
        "pcm352" => (PcmRateHz::PCM_352800, None),
        "pcm384" => (PcmRateHz::PCM_384000, None),
        "dsd64" => (PcmRateHz::PCM_176400, Some(DsdBitRateHz::DSD64)),
        "dsd128" => (PcmRateHz::PCM_352800, Some(DsdBitRateHz::DSD128)),
        other => panic!(
            "Unknown input: {other} (pcm44|pcm48|pcm88|pcm96|pcm176|pcm192|pcm352|pcm384|dsd64|dsd128)"
        ),
    };
    let target = match a.output.as_str() {
        "pcm384" => TargetRateSpec::Pcm {
            rate: PcmRateHz::PCM_384000,
            sample_format: SampleFormat::S32Le,
        },
        "dsd256" => TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD256,
        },
        "dsd512" => TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD512,
        },
        other => panic!("Unknown output: {other} (pcm384|dsd256|dsd512)"),
    };

    let topology = PipelineTopology::resolve(input_rate, target)
        .unwrap_or_else(|e| panic!("Unsupported {} -> {}: {e}", a.input, a.output));
    // Same derivation as `OfflinePipeline::prepare_with_dsd_input`.
    let resampling = if topology.requires_rational_src {
        InputResampling::Rational {
            input_rate,
            output_rate: topology.intermediate_rate,
        }
    } else {
        InputResampling::None
    };
    let dsd = dsd_input.map(|bit_rate| DsdDecodeConfig {
        decimation_stages: bit_rate
            .power_of_two_decimation_stages_to(input_rate)
            .expect("DSD rate decimates to the intermediate rate")
            as usize,
        gain_db: 0.0,
    });
    let is_dsd_output = matches!(target, TargetRateSpec::Dsd { .. });
    let target_dsd = match target {
        TargetRateSpec::Dsd { bit_rate } => Some(TargetDsdConfig {
            bit_rate,
            modulator_order: a.order,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            // A silently muted modulator would be timed as a fast one: fail instead.
            overload_policy: OverloadPolicy::Error,
            seed_base: 12345,
        }),
        TargetRateSpec::Pcm { .. } => None,
    };
    // The IR is built at the cascade input rate, where the stage runs.
    let bank = (a.convolution > 0.0).then(|| {
        let rate = topology.intermediate_rate;
        let mut bank = ConvolutionBank::new();
        bank.insert(
            rate.get(),
            Arc::new(load_compiled(rate, a.convolution, a.channels)),
        )
        .expect("one compiled entry for the running rate");
        bank
    });
    let mut processor = TileProcessor::new_with_input(
        a.channels,
        a.phase,
        a.apodization,
        topology,
        TILE_BASEBAND_FRAMES,
        target_dsd,
        false,
        InputDspConfig {
            pcm_decimation_stages: topology.decimation_stages,
            dsd,
            resampling,
        },
        Some(WorkerSetup {
            workers: Some(0),
            ..Default::default()
        }),
        TileProcessorExtras {
            convolution: bank.as_ref(),
            eq_phase: a.eq_phase,
            hooks: None,
            limiter: false,
        },
    )
    .unwrap_or_else(|e| panic!("Failed to build the processor: {e}"));
    let convolution_latency_samples = processor.convolution_latency_samples();

    assert_eq!(processor.input_frame_capacity(), TILE_BASEBAND_FRAMES);
    let tones = &TONES_HZ[..a.channels];
    let stimulus = match dsd_input {
        None => Stimulus::Pcm(
            tones
                .iter()
                .map(|&hz| pcm_stimulus(input_rate, hz))
                .collect(),
        ),
        Some(bit_rate) => {
            let tile_bytes = processor.input_dsd_byte_capacity();
            Stimulus::Dsd {
                bytes: tones
                    .iter()
                    .map(|&hz| dsd_stimulus(bit_rate, tile_bytes, hz))
                    .collect(),
                tile_bytes,
            }
        }
    };
    let gains = vec![FrameGain::Preserve; TILE_BASEBAND_FRAMES];
    let eq_rate = processor.cascade_input_rate();
    let (eq_a, eq_b) = match a.eq {
        EqLoad::None | EqLoad::FadeStart => (None, None),
        EqLoad::Static => (Some(full_chain(eq_rate, 0.0, a.eq_phase, a.channels)), None),
        EqLoad::Fade => (
            Some(full_chain(eq_rate, 0.0, a.eq_phase, a.channels)),
            Some(full_chain(eq_rate, 0.5, a.eq_phase, a.channels)),
        ),
    };
    // `fade-start`: the production `EqResolver` schedules the fades. A new chain is published every
    // `fade_period_tiles` tiles, cycling three distinct ones, so each fade is to a chain the stage has
    // not seen (the first-seen cost of a preset change) and the previous fade's incoming chain is
    // promoted. The period covers the resolver's lead, the fade and a margin, so every fade starts,
    // completes and is promoted before the next publish; every tile is timed, so the high percentiles
    // and the maximum are the worst fade-related tiles.
    let fade_start = a.eq == EqLoad::FadeStart;
    let fade_chains: Vec<Arc<CompiledEq>> = if fade_start {
        (0..3)
            .map(|k| Arc::new(full_chain(eq_rate, 0.5 * k as f64, a.eq_phase, a.channels)))
            .collect()
    } else {
        Vec::new()
    };
    let eq_samples_per_tile = (TILE_BASEBAND_FRAMES as u64 * u64::from(eq_rate.get()))
        .div_ceil(u64::from(input_rate.get()));
    let mut resolver = EqResolver::new(
        fade_chains.first().cloned(),
        eq_rate,
        a.eq_phase,
        processor.channels(),
        processor.eq_fade_samples(),
    );
    let eq_fade_lead_samples = resolver.fade_lead_samples();
    let fade_period_tiles = ((eq_fade_lead_samples as u64 + processor.eq_fade_samples() as u64)
        .div_ceil(eq_samples_per_tile)
        + FADE_PERIOD_MARGIN_TILES) as usize;
    let eq_slot: EqSlot = Mutex::new(None);
    let eq_generation = AtomicU64::new(0);
    let (mut eq_returns_tx, mut eq_returns_rx) = RingBuffer::<Arc<CompiledEq>>::new(16);
    // A fade that started one sample before every tile: `0 < p < F` for every sample as long as
    // a tile holds fewer than `F - 1` EQ samples, so both chains run and mix everywhere.
    if a.eq == EqLoad::Fade {
        assert!(eq_samples_per_tile + 1 < processor.eq_fade_samples() as u64);
    }
    let steady = match (&eq_a, &eq_b) {
        (Some(chain), None) => EqControls::current(Some(chain)),
        (Some(from), Some(to)) => EqControls::fading(Some(from), Some(to), -1),
        _ => EqControls::none(),
    };
    let mut eq_tile = 0usize;

    // The loop side of the stage: one controller step per tile (slews, warm solve, peak, section
    // design, preamp), timed on its own because it runs on the loop thread, not in the workers.
    let mut loudness_slew = LoudnessSlew::new(eq_rate);
    let mut loudness_tile = 0usize;
    let mut update_ns: Vec<u64> = Vec::with_capacity(a.blocks);
    let mut process_tile = |tile: usize, update_ns: &mut Vec<u64>| {
        let tile = tile % LOOP_TILES;
        let loudness = if a.loudness == LoudnessLoad::None {
            None
        } else {
            let target = a.loudness.target(loudness_tile);
            loudness_tile += 1;
            let started = Instant::now();
            let controls = loudness_slew.next(
                black_box(&target),
                TILE_BASEBAND_FRAMES,
                f64::from(input_rate.get()),
            );
            update_ns.push(started.elapsed().as_nanos() as u64);
            black_box(controls)
        };
        let eq = if fade_start {
            // The apply thread's side: a new chain every `fade_period_tiles` tiles, cycling the three.
            if eq_tile.is_multiple_of(fade_period_tiles) {
                let next = &fade_chains[(eq_tile / fade_period_tiles + 1) % 3];
                *eq_slot.lock().unwrap() = Some(Some(Arc::clone(next)));
                eq_generation.fetch_add(1, Ordering::Release);
            }
            while eq_returns_rx.pop().is_ok() {}
            resolver.begin(&eq_slot, &eq_generation, &mut eq_returns_tx)
        } else {
            steady
        };
        let eq_samples = match &stimulus {
            Stimulus::Pcm(samples) => {
                let blocks = tile_of_each(samples, tile, TILE_BASEBAND_FRAMES);
                let baseband = processor.pcm_baseband_frames(TILE_BASEBAND_FRAMES).unwrap();
                let controls = InputTileControls {
                    frame_gains: &gains[..baseband],
                    gain: GainRamp::constant(1.0),
                    drift_ppm: 0.0,
                    eq,
                    loudness,
                    crossfeed: None,
                    hook: audigma_engine::HookControls::none(),
                    dsd_safety_margin_db: 0.0,
                };
                processor
                    .process_input_pcm(black_box(&blocks[..a.channels]), controls)
                    .unwrap()
            }
            Stimulus::Dsd { bytes, tile_bytes } => {
                let blocks = tile_of_each(bytes, tile, *tile_bytes);
                let baseband = processor.dsd_baseband_frames(*tile_bytes).unwrap();
                let controls = InputTileControls {
                    frame_gains: &gains[..baseband],
                    gain: GainRamp::constant(1.0),
                    drift_ppm: 0.0,
                    eq,
                    loudness,
                    crossfeed: None,
                    hook: audigma_engine::HookControls::none(),
                    dsd_safety_margin_db: 0.0,
                };
                processor
                    .process_input_dsd(black_box(&blocks[..a.channels]), controls)
                    .unwrap()
            }
        };
        if fade_start {
            resolver.advance(eq_samples, &mut eq_returns_tx);
        }
        for ch in 0..a.channels {
            if is_dsd_output {
                black_box(processor.channel_dsd(ch));
            } else {
                black_box(processor.channel_pcm(ch));
            }
        }
        eq_tile += 1;
    };

    for tile in 0..WARMUP_TILES {
        process_tile(tile, &mut update_ns);
    }

    update_ns.clear();
    let mut block_times_ns = Vec::with_capacity(a.blocks);
    let total_start = Instant::now();
    for tile in 0..a.blocks {
        let block_start = Instant::now();
        process_tile(tile, &mut update_ns);
        block_times_ns.push(block_start.elapsed().as_nanos() as u64);
    }
    let total_elapsed = total_start.elapsed();

    update_ns.sort_unstable();
    let update_micros = |q: usize| {
        if update_ns.is_empty() {
            0.0
        } else {
            update_ns[(update_ns.len() * q / 1000).min(update_ns.len() - 1)] as f64 / 1000.0
        }
    };
    let update_avg_micros = if update_ns.is_empty() {
        0.0
    } else {
        update_ns.iter().sum::<u64>() as f64 / update_ns.len() as f64 / 1000.0
    };
    block_times_ns.sort_unstable();
    let blocks = a.blocks;
    let min_ns = block_times_ns[0];
    let max_ns = block_times_ns[blocks - 1];
    let p50_ns = block_times_ns[blocks * 50 / 100];
    let p90_ns = block_times_ns[blocks * 90 / 100];
    let p99_ns = block_times_ns[blocks * 99 / 100];
    let p999_ns = block_times_ns[blocks * 999 / 1000];
    let avg_ns = block_times_ns.iter().sum::<u64>() / blocks as u64;

    // Budget: the input time one tile spans (the live loop's per-tile deadline).
    let audio_block_duration_sec = TILE_BASEBAND_FRAMES as f64 / input_rate.get() as f64;
    let audio_block_duration_micros = audio_block_duration_sec * 1_000_000.0;
    let throughput_x_realtime =
        blocks as f64 * audio_block_duration_sec / total_elapsed.as_secs_f64();
    let percent_of_budget = |ns: u64| ns as f64 / 1_000.0 / audio_block_duration_micros * 100.0;

    if let Some(path) = &a.out_json {
        let json = format!(
            r#"{{
  "mode": "benchmark-pipeline",
  "input": "{}",
  "output": "{}",
  "channels": {},
  "order": {},
  "phase": "{}",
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
  "p99_percent_of_budget": {:.2},
  "p999_percent_of_budget": {:.2},
  "placement": "{}",
  "eq": "{}",
  "eq_phase": "{}",
  "eq_stage_delay_samples": {},
  "eq_rate_hz": {},
  "eq_samples_per_tile": {},
  "eq_fade_lead_samples": {},
  "eq_fade_period_tiles": {},
  "loudness": "{}",
  "loudness_update_avg_micros": {:.3},
  "loudness_update_p50_micros": {:.3},
  "loudness_update_p99_micros": {:.3},
  "loudness_update_max_micros": {:.3},
  "convolution_seconds": {},
  "convolution_latency_samples": {}
}}"#,
            a.input,
            a.output,
            a.channels,
            a.order,
            if a.phase == FilterPhase::Minimum {
                "minimum"
            } else {
                "linear"
            },
            a.apodization,
            blocks,
            TILE_BASEBAND_FRAMES,
            audio_block_duration_micros,
            throughput_x_realtime,
            min_ns as f64 / 1000.0,
            avg_ns as f64 / 1000.0,
            p50_ns as f64 / 1000.0,
            p90_ns as f64 / 1000.0,
            p99_ns as f64 / 1000.0,
            p999_ns as f64 / 1000.0,
            max_ns as f64 / 1000.0,
            percent_of_budget(p99_ns),
            percent_of_budget(p999_ns),
            pin_desc,
            a.eq.name(),
            if a.eq_phase == FilterPhase::Minimum {
                "minimum"
            } else {
                "linear"
            },
            processor.eq_stage_delay(),
            eq_rate.get(),
            eq_samples_per_tile,
            eq_fade_lead_samples,
            fade_period_tiles,
            a.loudness.name(),
            update_avg_micros,
            update_micros(500),
            update_micros(990),
            update_micros(1000),
            a.convolution,
            convolution_latency_samples,
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
    }
}

/// Crossfeed load of the timed `benchmark-decimation` tiles (`--crossfeed`): the controller and the
/// stereo stage the pool runs after decimation, timed apart from the decimation.
#[derive(Clone, Copy, PartialEq)]
enum CrossfeedLoad {
    /// No stage: the production path without crossfeed.
    Off,
    /// A settled static stage (Bauer, 700 Hz, 4.5 dB): two one-pole paths per channel per sample.
    Static,
    /// The target flips every two tiles between the widest designs (Bauer 300 Hz / 1 dB and Meier
    /// 2 kHz / 15 dB), so the stage glides in every tile: the worst case, one blend and one peak
    /// search per sub-block on top of the static stage.
    Glide,
}

impl CrossfeedLoad {
    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Static => "static",
            Self::Glide => "glide",
        }
    }

    /// The target of tile `tile`.
    fn target(self, tile: usize) -> CrossfeedParams {
        match self {
            Self::Glide if (tile / 2) % 2 == 1 => CrossfeedParams::meier(2000.0, 15.0),
            Self::Glide => CrossfeedParams::bauer(300.0, 1.0),
            _ => CrossfeedParams::BAUER_DEFAULT,
        }
    }
}

struct DecimationArgs {
    input: String,
    blocks: usize,
    pin: bool,
    out_json: Option<String>,
    crossfeed: CrossfeedLoad,
    /// Convolution IR length in seconds (`--convolution`); 0 is off.
    convolution: f64,
}

fn parse_decimation(args: &[String]) -> DecimationArgs {
    let mut a = DecimationArgs {
        input: "dsd64".to_string(),
        blocks: crate::DEFAULT_BENCH_BLOCKS,
        pin: false,
        out_json: None,
        crossfeed: CrossfeedLoad::Off,
        convolution: 0.0,
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => i += 1,
            "--input" => {
                i += 1;
                a.input = args[i].clone();
            }
            "--blocks" => {
                i += 1;
                a.blocks = args[i].parse().expect("Invalid blocks");
                assert!(a.blocks > 0, "--blocks must be positive");
            }
            "--pin" => a.pin = true,
            "--crossfeed" => {
                i += 1;
                a.crossfeed = match args[i].as_str() {
                    "off" => CrossfeedLoad::Off,
                    "static" => CrossfeedLoad::Static,
                    "glide" => CrossfeedLoad::Glide,
                    other => panic!("Unknown crossfeed load: {other} (off|static|glide)"),
                };
            }
            "--convolution" => {
                i += 1;
                a.convolution = parse_convolution_seconds(&args[i]);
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

/// `benchmark-decimation`: the caller-side input decimation of one channel
/// (`ChannelInputDecimator`) timed per tile, with nothing else of the pipeline.
///
/// A tile is `TILE_BASEBAND_FRAMES` frames after decimation, the live loop's tile. DSD inputs run
/// the decoder to the rate `AudioStreamInfo::new_dsd` advertises (176.4 kHz for DSD64, 352.8 kHz
/// above); `pcm192` runs the PCM decimator from 192 kHz to the 48 kHz tier (2 stages). The budget
/// is the input time one tile spans.
///
/// `--crossfeed static|glide` adds the stereo crossfeed stage after the decimation (the controller and
/// [`audigma_engine::CrossfeedControls::process`] on two copies of the tile, at the baseband rate) and
/// reports its own time apart (`crossfeed_*_micros`); the block times then cover both.
///
/// `--convolution <seconds>` adds one channel's FIR convolution of that IR length on the decimated tile
/// (an [`audigma_dsp::convolution::Convolver`] at the baseband rate, the cascade input rate here),
/// timed apart (`convolution_*_micros`) like the crossfeed.
fn run_decimation(a: &DecimationArgs) {
    let pin_desc = if a.pin {
        crate::pin_like_runtime()
    } else {
        "unpinned (not requested)".to_string()
    };
    // (DSD bit rate, decoded PCM rate, PCM decimation stages after the decode, input rate)
    let (dsd_bit_rate, input_rate, pcm_stages) = match a.input.as_str() {
        "pcm192" => (None, PcmRateHz::PCM_192000, 2usize),
        "dsd64" => (Some(DsdBitRateHz::DSD64), PcmRateHz::PCM_176400, 0),
        "dsd128" => (Some(DsdBitRateHz::DSD128), PcmRateHz::PCM_352800, 0),
        "dsd256" => (Some(DsdBitRateHz::DSD256), PcmRateHz::PCM_352800, 0),
        "dsd512" => (Some(DsdBitRateHz::DSD512), PcmRateHz::PCM_352800, 0),
        other => panic!("Unknown input: {other} (pcm192|dsd64|dsd128|dsd256|dsd512)"),
    };
    let pcm_frames = TILE_BASEBAND_FRAMES << pcm_stages;
    let dsd = dsd_bit_rate.map(|bit_rate| DsdDecodeConfig {
        decimation_stages: bit_rate
            .power_of_two_decimation_stages_to(input_rate)
            .expect("DSD rate decimates to the decoded rate") as usize,
        gain_db: 0.0,
    });
    let dsd_bytes = dsd.map_or(0, |dsd| (pcm_frames << dsd.decimation_stages) / 8);
    let mut decimator = ChannelInputDecimator::new(pcm_stages, dsd, pcm_frames, dsd_bytes)
        .unwrap_or_else(|e| panic!("Failed to build the decimator: {e}"));

    let (pcm_in, dsd_in) = match dsd_bit_rate {
        None => {
            let frames = LOOP_TILES * pcm_frames;
            let cycles = (TONES_HZ[0] * frames as f64 / input_rate.get() as f64).round();
            let tone: Vec<f64> = (0..frames)
                .map(|n| TONE_AMPLITUDE * (TAU * cycles * n as f64 / frames as f64).sin())
                .collect();
            (tone, Vec::new())
        }
        Some(bit_rate) => (Vec::new(), dsd_stimulus(bit_rate, dsd_bytes, TONES_HZ[0])),
    };
    let baseband_rate = PcmRateHz::new(input_rate.get() >> pcm_stages).expect("baseband rate");
    let mut crossfeed_slew = CrossfeedSlew::new(baseband_rate);
    let mut crossfeed_state = CrossfeedState::ZERO;
    let mut out = vec![0.0f64; TILE_BASEBAND_FRAMES];
    let mut out_right = vec![0.0f64; TILE_BASEBAND_FRAMES];
    // One channel's convolution on the decimated tile, at the baseband rate (no EQ or SRC in this
    // benchmark, so that is the cascade input rate).
    let mut convolver = (a.convolution > 0.0).then(|| {
        Convolver::new(Arc::clone(
            &load_compiled(baseband_rate, a.convolution, 1).filters[0],
        ))
    });
    // Returns the nanoseconds the crossfeed controller and stage, and the convolution, took (0 each
    // without one).
    let mut process_tile = |tile_index: usize| -> [u64; 2] {
        let tile = tile_index % LOOP_TILES;
        let produced = if dsd.is_some() {
            let block = &dsd_in[tile * dsd_bytes..][..dsd_bytes];
            decimator.process_dsd(black_box(block), &mut out)
        } else {
            let block = &pcm_in[tile * pcm_frames..][..pcm_frames];
            decimator.process_pcm(black_box(block), &mut out)
        }
        .unwrap();
        assert_eq!(produced, TILE_BASEBAND_FRAMES);
        let stage_ns = if a.crossfeed == CrossfeedLoad::Off {
            0
        } else {
            // The second channel carries the same decimated tile.
            out_right.copy_from_slice(&out);
            let start = Instant::now();
            let target = a.crossfeed.target(tile_index);
            if let Some(controls) = crossfeed_slew.next(Some(&target), TILE_BASEBAND_FRAMES) {
                controls.process(&mut crossfeed_state, &mut out, &mut out_right);
            }
            start.elapsed().as_nanos() as u64
        };
        let conv_ns = match &mut convolver {
            None => 0,
            Some(convolver) => {
                let start = Instant::now();
                convolver.process_in_place(&mut out);
                start.elapsed().as_nanos() as u64
            }
        };
        black_box(&out);
        black_box(&out_right);
        [stage_ns, conv_ns]
    };

    // The live loop's thread runs with flush-to-zero while it decimates.
    let _ftz = ScopedFtzDaz::new();
    for tile in 0..WARMUP_TILES {
        process_tile(tile);
    }
    let mut block_times_ns = Vec::with_capacity(a.blocks);
    let mut stage_times_ns = Vec::with_capacity(a.blocks);
    let mut conv_times_ns = Vec::with_capacity(a.blocks);
    let total_start = Instant::now();
    for tile in 0..a.blocks {
        let block_start = Instant::now();
        let [stage_ns, conv_ns] = process_tile(WARMUP_TILES + tile);
        block_times_ns.push(block_start.elapsed().as_nanos() as u64);
        stage_times_ns.push(stage_ns);
        conv_times_ns.push(conv_ns);
    }
    let total_elapsed = total_start.elapsed();

    block_times_ns.sort_unstable();
    let blocks = a.blocks;
    let min_ns = block_times_ns[0];
    let max_ns = block_times_ns[blocks - 1];
    let p50_ns = block_times_ns[blocks * 50 / 100];
    let p90_ns = block_times_ns[blocks * 90 / 100];
    let p99_ns = block_times_ns[blocks * 99 / 100];
    let p999_ns = block_times_ns[blocks * 999 / 1000];
    let avg_ns = block_times_ns.iter().sum::<u64>() / blocks as u64;
    stage_times_ns.sort_unstable();
    let stage_avg_ns = stage_times_ns.iter().sum::<u64>() / blocks as u64;
    let stage_p99_ns = stage_times_ns[blocks * 99 / 100];
    let stage_p999_ns = stage_times_ns[blocks * 999 / 1000];
    let stage_max_ns = stage_times_ns[blocks - 1];
    conv_times_ns.sort_unstable();
    let conv_avg_ns = conv_times_ns.iter().sum::<u64>() / blocks as u64;
    let conv_p99_ns = conv_times_ns[blocks * 99 / 100];
    let conv_p999_ns = conv_times_ns[blocks * 999 / 1000];
    let conv_max_ns = conv_times_ns[blocks - 1];

    // Budget: the input time one tile spans.
    let audio_block_duration_sec = match dsd_bit_rate {
        Some(bit_rate) => (dsd_bytes * 8) as f64 / bit_rate.get() as f64,
        None => pcm_frames as f64 / input_rate.get() as f64,
    };
    let audio_block_duration_micros = audio_block_duration_sec * 1_000_000.0;
    let throughput_x_realtime =
        blocks as f64 * audio_block_duration_sec / total_elapsed.as_secs_f64();
    let percent_of_budget = |ns: u64| ns as f64 / 1_000.0 / audio_block_duration_micros * 100.0;

    if let Some(path) = &a.out_json {
        let json = format!(
            r#"{{
  "mode": "benchmark-decimation",
  "input": "{}",
  "pcm_decimation_stages": {},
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
  "p99_percent_of_budget": {:.2},
  "p999_percent_of_budget": {:.2},
  "crossfeed": "{}",
  "crossfeed_avg_micros": {:.3},
  "crossfeed_p99_micros": {:.3},
  "crossfeed_p999_micros": {:.3},
  "crossfeed_max_micros": {:.3},
  "convolution_seconds": {},
  "convolution_avg_micros": {:.3},
  "convolution_p99_micros": {:.3},
  "convolution_p999_micros": {:.3},
  "convolution_max_micros": {:.3},
  "placement": "{}"
}}"#,
            a.input,
            pcm_stages,
            blocks,
            TILE_BASEBAND_FRAMES,
            audio_block_duration_micros,
            throughput_x_realtime,
            min_ns as f64 / 1000.0,
            avg_ns as f64 / 1000.0,
            p50_ns as f64 / 1000.0,
            p90_ns as f64 / 1000.0,
            p99_ns as f64 / 1000.0,
            p999_ns as f64 / 1000.0,
            max_ns as f64 / 1000.0,
            percent_of_budget(p99_ns),
            percent_of_budget(p999_ns),
            a.crossfeed.name(),
            stage_avg_ns as f64 / 1000.0,
            stage_p99_ns as f64 / 1000.0,
            stage_p999_ns as f64 / 1000.0,
            stage_max_ns as f64 / 1000.0,
            a.convolution,
            conv_avg_ns as f64 / 1000.0,
            conv_p99_ns as f64 / 1000.0,
            conv_p999_ns as f64 / 1000.0,
            conv_max_ns as f64 / 1000.0,
            pin_desc,
        );
        let mut f = File::create(path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
    }
}
