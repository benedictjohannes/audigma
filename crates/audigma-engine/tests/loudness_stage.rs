//! The loudness stage at `TileProcessor` level (`Design.md §3.4`): the volume-dependent bank the workers
//! run at the EQ site, its coefficient smoothing, the preamp that leads the boost, and the guarantees
//! of an off stage.
//!
//! Observation. A PCM target at the input rate has no interpolation stage and no DC blocker, so
//! `channel_pcm` of an `_interpolated` dispatch is the EQ-site signal after the stage: the signal can
//! be compared with a sequential reference built from the layer-1 design (`audigma_dsp::loudness`)
//! with no notion of dispatch or subtile. The DSD-target rigs add the DC blocker and the cascade, and
//! are compared against a serial chain built from the same parts.

use audigma_dsp::fir::HalfBandCascade;
use audigma_dsp::loudness::{
    BANDS, LoudnessParams, LoudnessSolver, MAX_BOOST_DB, peak_boost_db, response_db, sections,
};
use audigma_dsp::{
    Apodization, AppliedApodization, DcBlocker, DitherType, DsdBitRateHz, FilterPhase,
    ModulatorNtf, OverloadPolicy, PcmRateHz, SampleFormat, SvfSection, SvfState, TargetRateSpec,
};
use audigma_engine::TileProcessorExtras;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::worker::{
    EqControls, InputDspConfig, InputResampling, InputTileControls, TargetDsdConfig,
};
use audigma_engine::{GainRamp, GainSlew, LoudnessControls, LoudnessSlew, LoudnessTarget};

const SEED: u64 = 7;
/// The realised boost ([`peak_boost_db`]) is the maximum over a 256-point grid, within about 0.012 dB of
/// the true maximum (measured on these banks), i.e. 0.14 % in amplitude; the peak checks allow 0.5 %.
const PEAK_TOLERANCE: f64 = 5e-3;

// ---------------------------------------------------------------------------------------------
// Rigs and signals.
// ---------------------------------------------------------------------------------------------

/// A PCM-target processor at `rate` (no cascade, no blocker): `channel_pcm` is the EQ-site signal.
fn pcm_rig(rate: PcmRateHz, tile: usize) -> TileProcessor {
    let topology = PipelineTopology::resolve(
        rate,
        TargetRateSpec::Pcm {
            rate,
            sample_format: SampleFormat::F64,
        },
    )
    .unwrap();
    assert_eq!(topology.cascade_stages, 0);
    TileProcessor::new_with_input(
        1,
        FilterPhase::Minimum,
        Apodization::Off,
        topology,
        tile,
        None,
        false,
        InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        },
        None,
        TileProcessorExtras::default(),
    )
    .unwrap()
}

/// Runs `x` through `processor` in dispatches of `tile` frames with the controls from `controls`
/// (called once per dispatch with its index); returns the output.
fn run(
    processor: &mut TileProcessor,
    x: &[f64],
    tile: usize,
    mut controls: impl FnMut(usize) -> Option<LoudnessControls>,
) -> Vec<f64> {
    run_with_gain(processor, x, tile, |d| {
        (GainRamp::constant(1.0), controls(d))
    })
}

/// [`run`] with the software gain of each dispatch too.
fn run_with_gain(
    processor: &mut TileProcessor,
    x: &[f64],
    tile: usize,
    mut controls: impl FnMut(usize) -> (GainRamp, Option<LoudnessControls>),
) -> Vec<f64> {
    let gains = vec![FrameGain::Preserve; tile];
    let mut out = Vec::new();
    for (index, block) in x.chunks(tile).enumerate() {
        let (gain, loudness) = controls(index);
        let controls = InputTileControls {
            frame_gains: &gains[..block.len()],
            gain,
            drift_ppm: 0.0,
            eq: EqControls::none(),
            loudness,
            crossfeed: None,
            hook: audigma_engine::HookControls::none(),
            dsd_safety_margin_db: 0.0,
        };
        processor
            .process_input_pcm_interpolated(&[block], controls)
            .unwrap();
        out.extend_from_slice(processor.channel_pcm(0));
    }
    out
}

fn noise(len: usize, seed: u64, amplitude: f64) -> Vec<f64> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            amplitude * ((state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0)
        })
        .collect()
}

/// Sum of sines at `freqs` (Hz), equal amplitudes, cosine phase, peak exactly `peak` at sample 0.
fn multitone(freqs: &[f64], rate: f64, len: usize, peak: f64) -> Vec<f64> {
    let a = peak / freqs.len() as f64;
    (0..len)
        .map(|n| {
            freqs
                .iter()
                .map(|f| a * (2.0 * std::f64::consts::PI * f * n as f64 / rate).cos())
                .sum()
        })
        .collect()
}

fn target(level_db: f64) -> LoudnessTarget {
    LoudnessTarget {
        enabled: true,
        level_db,
        strength: 1.0,
        cap_db: MAX_BOOST_DB,
        digital_volume_db: 0.0,
    }
}

fn max_abs(x: &[f64]) -> f64 {
    x.iter().fold(0.0, |m, v| m.max(v.abs()))
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

fn bits_equal(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

// ---------------------------------------------------------------------------------------------
// 1. A static level matches the layer-1 response.
// ---------------------------------------------------------------------------------------------

/// Layer-1 reference: the bank's sections run one after the other over the whole signal, then the
/// preamp.
fn static_reference(x: &[f64], controls: &LoudnessControls) -> Vec<f64> {
    let mut y = x.to_vec();
    for section in &controls.start {
        section.process(&mut SvfState::default(), &mut y);
    }
    for v in &mut y {
        *v *= controls.preamp_start;
    }
    y
}

fn static_controls(rate: PcmRateHz, level_db: f64) -> (LoudnessControls, f64) {
    let mut slew = LoudnessSlew::new(rate);
    let controls = slew
        .next(&target(level_db), 441, f64::from(rate.get()))
        .expect("boost at this level");
    assert_eq!(controls.start, controls.end);
    assert_eq!(controls.preamp_start, controls.preamp_end);
    // The controller's bank is the layer-1 bank at the cold-solved gains.
    let gains = audigma_dsp::loudness::solve(&LoudnessParams::at_level(level_db));
    assert_eq!(controls.start, sections(&gains, rate));
    (controls, peak_boost_db(&gains))
}

#[test]
fn static_level_matches_the_layer_one_response_at_pcm_rates() {
    for rate in [PcmRateHz::PCM_44100, PcmRateHz::PCM_352800] {
        for level in [-10.0, -35.0, -80.0] {
            let (controls, peak) = static_controls(rate, level);
            let x = noise(5000, 1, 0.3);
            let mut processor = pcm_rig(rate, 1000);
            let y = run(&mut processor, &x, 1000, |_| Some(controls));
            let expected = static_reference(&x, &controls);
            assert!(
                bits_equal(&y, &expected),
                "{rate:?} level {level}: static stage differs from the sequential sections"
            );
            // And the preamp is -peak (hardware volume), so the stage never raises the signal.
            assert!((db(controls.preamp_start) + peak).abs() < 1e-9);
        }
    }
}

/// A DSD-target pool: PCM 176.4 kHz to DSD256 (EQ site at 176.4 kHz, 256 frames per subtile, 2048 per
/// dispatch).
struct DsdRig {
    processor: TileProcessor,
    stages: usize,
    subtile: usize,
    rate: PcmRateHz,
}

const DSD_TILE: usize = 2048;

fn dsd_rig() -> DsdRig {
    let rate = PcmRateHz::PCM_176400;
    let topology = PipelineTopology::resolve(
        rate,
        TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD256,
        },
    )
    .unwrap();
    let stages = topology.cascade_stages;
    let processor = TileProcessor::new_with_input(
        1,
        FilterPhase::Minimum,
        Apodization::Off,
        topology,
        DSD_TILE,
        Some(TargetDsdConfig {
            bit_rate: DsdBitRateHz::DSD256,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::MuteRecover,
            seed_base: SEED,
        }),
        false,
        InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        },
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    DsdRig {
        processor,
        stages,
        subtile: (16_384usize >> stages).max(1),
        rate: topology.intermediate_rate,
    }
}

/// Everything after the EQ site, serially: the DC blocker, then the cascade, over subtile pieces.
fn after_site(rig: &DsdRig, site: &[f64]) -> Vec<f64> {
    let mut blocker = DcBlocker::production(f64::from(rig.rate.get()));
    let mut cascade = HalfBandCascade::new(
        FilterPhase::Minimum,
        AppliedApodization::Off,
        rig.stages,
        rig.subtile,
    );
    let mut blocked = vec![0.0; site.len()];
    blocker.process(site, &mut blocked);
    let mult = 1usize << rig.stages;
    let mut out = vec![0.0; site.len() * mult];
    for (tile, out) in blocked
        .chunks(rig.subtile)
        .zip(out.chunks_mut(rig.subtile * mult))
    {
        cascade.process_tile(tile, out).unwrap();
    }
    out
}

#[test]
fn static_level_matches_the_layer_one_response_at_a_dsd_target_rate() {
    let mut rig = dsd_rig();
    assert!(DSD_TILE > rig.subtile, "dispatches span several subtiles");
    let (controls, _) = static_controls(rig.rate, -35.0);
    let x = noise(3 * DSD_TILE, 2, 0.3);
    let site = static_reference(&x, &controls);
    let expected = after_site(&rig, &site);
    let y = run(&mut rig.processor, &x, DSD_TILE, |_| Some(controls));
    assert!(bits_equal(&y, &expected));
}

// ---------------------------------------------------------------------------------------------
// 6. A moving bank follows the dispatch positions, subtile by subtile.
// ---------------------------------------------------------------------------------------------

/// The stage's blend, written out per sample from its definition: sub-blocks of 32 samples (the duration of 8 samples at 44.1 kHz, at this 176.4 kHz) from the
/// start of each subtile, sections blended at the sub-block midpoint's position in the dispatch, the
/// preamp ramp `start * (end / start)^(p / total)` evaluated directly at every sample.
fn moving_reference(
    x: &[f64],
    dispatch: usize,
    subtile: usize,
    controls: &[LoudnessControls],
) -> Vec<f64> {
    let mut states = [SvfState::ZERO; BANDS];
    let mut out = x.to_vec();
    for (d, c) in controls.iter().enumerate() {
        let lo = d * dispatch;
        let hi = (lo + dispatch).min(x.len());
        let total = (hi - lo) as f64;
        for tile_start in (lo..hi).step_by(subtile) {
            let tile_end = (tile_start + subtile).min(hi);
            for block_start in (tile_start..tile_end).step_by(32) {
                let block_end = (block_start + 32).min(tile_end);
                let mid =
                    ((block_start - lo) as f64 + 0.5 * (block_end - block_start) as f64) / total;
                for band in 0..BANDS {
                    SvfSection::lerp(&c.start[band], &c.end[band], mid)
                        .process(&mut states[band], &mut out[block_start..block_end]);
                }
            }
            for (n, v) in out.iter_mut().enumerate().take(tile_end).skip(tile_start) {
                let p = (n - lo) as f64 / total;
                *v *= c.preamp_start * (c.preamp_end / c.preamp_start).powf(p);
            }
        }
    }
    out
}

#[test]
fn moving_bank_follows_the_dispatch_through_subtiles() {
    let mut rig = dsd_rig();
    let mut slew = LoudnessSlew::new(rig.rate);
    // A level sweep in dispatches of 2048 frames at 176.4 kHz: 11.6 ms, 1.16 dB per dispatch.
    let controls: Vec<LoudnessControls> = (0..6)
        .map(|i| {
            slew.next(
                &target(if i == 0 { -5.0 } else { -30.0 }),
                DSD_TILE,
                176_400.0,
            )
            .expect("boost at these levels")
        })
        .collect();
    assert!(controls.iter().any(|c| c.start != c.end));
    let x = noise(DSD_TILE * controls.len(), 3, 0.25);
    let site = moving_reference(&x, DSD_TILE, rig.subtile, &controls);
    let expected = after_site(&rig, &site);
    let y = run(&mut rig.processor, &x, DSD_TILE, |d| Some(controls[d]));
    let worst = y
        .iter()
        .zip(&expected)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    // Same sections, same blend positions: only the preamp's recurrence against `powf` differs.
    assert!(worst < 1e-10, "worst difference {worst}");
}

// ---------------------------------------------------------------------------------------------
// 2. A volume sweep matches a fine-grained sequential reference.
// ---------------------------------------------------------------------------------------------

/// The engine's own timeline of a controller driven with `targets`, per tile: its controls, and the
/// level offsets at the start and end of the bank blend the tile applies (the boost lags the slew
/// state by one tile, see `loudness_slew`).
struct Timeline {
    controls: Vec<Option<LoudnessControls>>,
    /// Level at the end of each tile's slew state.
    levels: Vec<f64>,
}

fn timeline(rate: PcmRateHz, tile: usize, targets: &[LoudnessTarget]) -> Timeline {
    let mut slew = LoudnessSlew::new(rate);
    let mut controls = Vec::new();
    let mut levels = Vec::new();
    for t in targets {
        controls.push(slew.next(t, tile, f64::from(rate.get())));
        levels.push(slew.level_db().unwrap());
    }
    Timeline { controls, levels }
}

/// Sequential reference at a step of `step` samples: the bank re-solved (warm) and designed at the level
/// interpolated linearly across the tile's blend, sections run on the pieces with carried states.
fn fine_reference(
    x: &[f64],
    rate: PcmRateHz,
    tile: usize,
    step: usize,
    timeline: &Timeline,
) -> Vec<f64> {
    let mut solver = LoudnessSolver::new();
    let mut states = [SvfState::ZERO; BANDS];
    let mut out = x.to_vec();
    for (d, controls) in timeline.controls.iter().enumerate() {
        let lo = d * tile;
        let hi = (lo + tile).min(x.len());
        let Some(c) = controls else {
            states = [SvfState::ZERO; BANDS];
            continue;
        };
        let l0 = timeline.levels[d.saturating_sub(2)];
        let l1 = timeline.levels[d.saturating_sub(1)];
        for start in (lo..hi).step_by(step) {
            let end = (start + step).min(hi);
            let mid = ((start - lo) as f64 + 0.5 * (end - start) as f64) / (hi - lo) as f64;
            let level = l0 + (l1 - l0) * mid;
            let gains = *solver.update(&LoudnessParams::at_level(level));
            for (section, state) in sections(&gains, rate).iter().zip(&mut states) {
                section.process(state, &mut out[start..end]);
            }
        }
        for (n, v) in out.iter_mut().enumerate().take(hi).skip(lo) {
            let p = (n - lo) as f64 / (hi - lo) as f64;
            *v *= c.preamp_start * (c.preamp_end / c.preamp_start).powf(p);
        }
    }
    out
}

fn sweep_error(rate: PcmRateHz, tile: usize, from_db: f64, to_db: f64) -> (f64, f64) {
    // Start at `from_db` (settled) and ask for `to_db`: the controller then slews at 100 dB/s.
    let tiles =
        ((from_db - to_db).abs() / 100.0 * f64::from(rate.get()) / tile as f64).ceil() as usize + 8;
    let targets: Vec<LoudnessTarget> = (0..tiles)
        .map(|i| target(if i == 0 { from_db } else { to_db }))
        .collect();
    let tl = timeline(rate, tile, &targets);
    let x = noise(tiles * tile, 4, 0.25);
    let mut processor = pcm_rig(rate, tile);
    let y = run(&mut processor, &x, tile, |d| tl.controls[d]);
    let reference = fine_reference(&x, rate, tile, 8, &tl);
    let worst = y
        .iter()
        .zip(&reference)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    let rms = (reference.iter().map(|v| v * v).sum::<f64>() / reference.len() as f64).sqrt();
    (worst, rms)
}

/// Zipper bound: the largest deviation of the engine's output from a bank re-solved and re-designed
/// every 8 samples stays below `bound_db` re the signal's rms (white noise at 0.25). Measured worst
/// sample: -52 to -55 dB at 44.1 kHz (tile 256; -51 dB at tile 441), -66 to -69 dB at 176.4 kHz, -69 dB
/// at 352.8 kHz. Those worst samples are isolated tiles (where a bank section's gain starts to bind its
/// limit and the fit changes faster than a linear blend between tile ends follows); typical tiles are at
/// about 5e-6, -83 dB (a per-sample reference gives the same numbers, so they are not the 8-sample
/// staircase of the sub-blocks).
#[test]
fn volume_sweep_follows_a_fine_grained_reference() {
    // The live loop's tile is 256 baseband frames (5.8 ms at 44.1 kHz); the same duration at the higher
    // EQ-site rates of an upsampled or DSD target, and a longer tile for comparison.
    for (rate, tile, bound_db) in [
        (PcmRateHz::PCM_44100, 256, -48.0),
        (PcmRateHz::PCM_44100, 441, -47.0),
        (PcmRateHz::PCM_176400, 1024, -62.0),
        (PcmRateHz::PCM_352800, 2048, -64.0),
    ] {
        for (from, to) in [(0.0, -40.0), (-40.0, -5.0)] {
            let (worst, rms) = sweep_error(rate, tile, from, to);
            println!(
                "sweep {from} -> {to} dB at {rate:?}, tile {tile}: worst {worst:.3e} ({:.1} dB re rms {rms:.3e})",
                db(worst / rms)
            );
            assert!(
                db(worst / rms) < bound_db,
                "{rate:?} tile {tile}: {worst} vs rms {rms}"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// 3. The preamp leads the boost.
// ---------------------------------------------------------------------------------------------

/// The frequency where the bank's response peaks at level `level_db`.
fn peak_frequency(level_db: f64) -> f64 {
    let gains = audigma_dsp::loudness::solve(&LoudnessParams::at_level(level_db));
    (0..4000)
        .map(|i| 1.0 * 96_000f64.powf(i as f64 / 3999.0))
        .max_by(|a, b| {
            response_db(&gains, *a)
                .partial_cmp(&response_db(&gains, *b))
                .unwrap()
        })
        .unwrap()
}

#[test]
fn preamp_leads_the_boost() {
    let rate = PcmRateHz::PCM_44100;
    let tile = 441;
    let hz = f64::from(rate.get());
    let peak_hz = peak_frequency(-40.0);
    // 0 dBFS: a multitone of the bank's peak frequency and others, and the peak frequency alone.
    let signals = [
        multitone(
            &[peak_hz, 60.0, 120.0, 1000.0, 5000.0, 10_000.0],
            hz,
            40_000,
            1.0,
        ),
        multitone(&[peak_hz], hz, 40_000, 1.0),
    ];
    // Rising boost (volume down) and falling boost (volume up), the second starting settled.
    for (from, to) in [(0.0, -40.0), (-40.0, 0.0), (-8.0, -40.0)] {
        let tiles = 40_000 / tile + 1;
        let targets: Vec<_> = (0..tiles)
            .map(|i| target(if i == 0 { from } else { to }))
            .collect();
        let tl = timeline(rate, tile, &targets);
        for x in &signals {
            let mut processor = pcm_rig(rate, tile);
            let y = run(&mut processor, x, tile, |d| tl.controls[d]);
            let (x_peak, y_peak) = (max_abs(x), max_abs(&y));
            println!("{from} -> {to}: peak in {x_peak:.6}, out {y_peak:.6}");
            assert!(
                y_peak <= x_peak * (1.0 + PEAK_TOLERANCE),
                "{from} -> {to}: output peak {y_peak} exceeds input peak {x_peak}"
            );
        }
    }
}

/// Software volume: the volume ramp runs in the input stage ahead of the bank, as in the live loop
/// (`GainSlew`), with a reference level above the volume's range so that the boost needs a preamp.
#[test]
fn preamp_leads_the_boost_in_software_volume_mode() {
    let rate = PcmRateHz::PCM_44100;
    let tile = 256;
    let hz = f64::from(rate.get());
    let reference_db = 30.0;
    let peak_hz = peak_frequency(-35.0);
    let x = multitone(&[peak_hz], hz, 60 * tile, 1.0);
    // Volume up (boost falls, volume rises) and down (boost rises, volume falls).
    for (from, to) in [(-40.0, -5.0), (-5.0, -40.0), (-20.0, 0.0)] {
        let mut gain_slew = GainSlew::new();
        let mut loudness = LoudnessSlew::new(rate);
        let mut peak_ratio: f64 = 0.0;
        let mut processor = pcm_rig(rate, tile);
        let y = run_with_gain(&mut processor, &x, tile, |d| {
            let volume = if d == 0 { from } else { to };
            let ramp = gain_slew.next(volume, false, tile, hz);
            let controls = loudness.next(
                &LoudnessTarget {
                    digital_volume_db: volume,
                    ..target(volume - reference_db)
                },
                tile,
                hz,
            );
            (ramp, controls)
        });
        peak_ratio = peak_ratio.max(max_abs(&y));
        println!("software {from} -> {to}: out peak {peak_ratio:.6} (0 dBFS in)");
        assert!(peak_ratio <= 1.0 + PEAK_TOLERANCE);
    }
}

// ---------------------------------------------------------------------------------------------
// 4. Off is bit-identical to a pipeline without the stage.
// ---------------------------------------------------------------------------------------------

#[test]
fn off_stage_is_bit_identical_to_no_stage_pcm_and_dsd() {
    // The controller with the stage disabled (or at the reference level) hands out no controls.
    let off = LoudnessTarget {
        enabled: false,
        ..target(-40.0)
    };
    let mut disabled = LoudnessSlew::new(PcmRateHz::PCM_176400);
    let mut at_reference = LoudnessSlew::new(PcmRateHz::PCM_176400);
    for _ in 0..5 {
        assert!(disabled.next(&off, DSD_TILE, 176_400.0).is_none());
        assert!(
            at_reference
                .next(&target(0.0), DSD_TILE, 176_400.0)
                .is_none()
        );
    }

    // DSD target: the pool output equals the serial blocker + cascade over the input itself.
    let mut rig = dsd_rig();
    let x = noise(3 * DSD_TILE, 5, 0.3);
    let expected = after_site(&rig, &x);
    let y = run(&mut rig.processor, &x, DSD_TILE, |_| None);
    assert!(bits_equal(&y, &expected));

    // PCM target with a cascade (no blocker): copy the cascade reference.
    let rate = PcmRateHz::PCM_44100;
    let topology = PipelineTopology::resolve(
        rate,
        TargetRateSpec::Pcm {
            rate: PcmRateHz::PCM_176400,
            sample_format: SampleFormat::F64,
        },
    )
    .unwrap();
    assert!(topology.cascade_stages > 0);
    let mut processor = TileProcessor::new_with_input(
        1,
        FilterPhase::Minimum,
        Apodization::Off,
        topology,
        1000,
        None,
        false,
        InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        },
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let x = noise(4000, 6, 0.3);
    let y = run(&mut processor, &x, 1000, |_| None);
    let mut cascade = HalfBandCascade::new(
        FilterPhase::Minimum,
        AppliedApodization::Off,
        topology.cascade_stages,
        1000,
    );
    let mut expected = vec![0.0; y.len()];
    for (tile, out) in x
        .chunks(1000)
        .zip(expected.chunks_mut(1000 << topology.cascade_stages))
    {
        cascade.process_tile(tile, out).unwrap();
    }
    assert!(bits_equal(&y, &expected));
}

/// After a glide to off the stage drops out: later dispatches are the plain pass-through again, bit for
/// bit, and the controller keeps the stage off without solving.
#[test]
fn a_glide_to_off_ends_in_the_untouched_signal() {
    let rate = PcmRateHz::PCM_44100;
    let tile = 441;
    let on = target(-40.0);
    let off = LoudnessTarget {
        enabled: false,
        ..on
    };
    let tiles = 120;
    let targets: Vec<_> = (0..tiles).map(|i| if i < 10 { on } else { off }).collect();
    let tl = timeline(rate, tile, &targets);
    let last_some = tl.controls.iter().rposition(Option::is_some).unwrap();
    assert!(last_some < tiles - 10, "the stage drops out");
    let x = noise(tiles * tile, 7, 0.3);
    let mut processor = pcm_rig(rate, tile);
    let y = run(&mut processor, &x, tile, |d| tl.controls[d]);
    let from = (last_some + 1) * tile;
    assert!(bits_equal(&y[from..], &x[from..]));
}

// ---------------------------------------------------------------------------------------------
// 5. Enabling and disabling glide.
// ---------------------------------------------------------------------------------------------

#[test]
fn enable_toggle_glides_without_a_step() {
    let rate = PcmRateHz::PCM_44100;
    let tile = 441;
    let hz = f64::from(rate.get());
    let on = target(-40.0);
    let off = LoudnessTarget {
        enabled: false,
        ..on
    };
    // Off, then on at tile 10, off again at tile 80 (after the glide up has settled).
    let tiles = 200;
    let targets: Vec<_> = (0..tiles)
        .map(|i| if (10..80).contains(&i) { on } else { off })
        .collect();
    let tl = timeline(rate, tile, &targets);
    let x: Vec<f64> = (0..tiles * tile)
        .map(|n| 0.5 * (2.0 * std::f64::consts::PI * 150.0 * n as f64 / hz).sin())
        .collect();
    let mut processor = pcm_rig(rate, tile);
    let y = run(&mut processor, &x, tile, |d| tl.controls[d]);

    // A step shows as a sample-to-sample jump well above what the tone itself moves by. The dry tone
    // moves by at most `0.5 * 2 pi 150 / fs` per sample; with the preamp the stage never has more than
    // unity gain at 150 Hz, so a glide adds only its (slow) modulation to that.
    let dry_jump = 0.5 * 2.0 * std::f64::consts::PI * 150.0 / hz;
    let limit = 1.5 * dry_jump;
    let worst = y
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f64::max);
    println!("enable toggle: worst jump {worst:.3e}, dry {dry_jump:.3e}, bound {limit:.3e}");
    assert!(worst <= limit);
    // The stage was active in the middle (the output is not the dry signal) ...
    assert!(!bits_equal(
        &y[70 * tile..80 * tile],
        &x[70 * tile..80 * tile]
    ));
    // The stage ends untouched again.
    let last_some = tl.controls.iter().rposition(Option::is_some).unwrap();
    assert!(last_some >= 80, "the glide down is not instantaneous");
    let from = (last_some + 1) * tile;
    assert!(bits_equal(&y[from..], &x[from..]));
    // And the dropout step (the stage resets its states at the end of the glide) is small.
    let step = (y[from] - x[from]).abs();
    println!("drop-out sample differs from the dry one by {step:.3e}");
    assert!(step < 1e-3);
}
