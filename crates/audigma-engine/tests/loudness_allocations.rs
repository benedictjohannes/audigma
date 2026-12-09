//! Separate test binary so allocation accounting cannot include concurrent tests.
//!
//! The loudness stage must neither allocate nor free in the streaming loop: neither the loop-side
//! controller (solve, peak, section design, every tile while the level, strength or cap moves) nor
//! the workers' stage (blend, preamp, scratch).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use audigma_dsp::{
    AppliedApodization, DitherType, DsdBitRateHz, FilterPhase, ModulatorNtf, OverloadPolicy,
    PcmRateHz,
};
use audigma_engine::TileProcessorExtras;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
    TargetDsdConfig,
};
use audigma_engine::{GainRamp, LoudnessSlew, LoudnessTarget};

struct CountingAllocator;
static ENABLED: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

fn count() {
    if ENABLED.load(Ordering::Relaxed) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn moving_loudness_allocates_nothing_in_steady_state() {
    const TILE: usize = 256;
    let rate = PcmRateHz::PCM_44100;
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        9,
        rate,
        TILE,
        Some(TargetDsdConfig {
            bit_rate: DsdBitRateHz::DSD512,
            modulator_order: 5,
            modulator_ntf: ModulatorNtf::Reference,
            dither: DitherType::Tpdf,
            overload_policy: OverloadPolicy::MuteRecover,
            seed_base: 1,
        }),
        Some(InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        }),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let input: Vec<f64> = (0..TILE).map(|n| 0.2 * (n as f64 * 0.05).sin()).collect();
    let gains = [FrameGain::Preserve; TILE];
    let mut slew = LoudnessSlew::new(rate);
    let target = |level_db: f64, enabled: bool, strength: f64, cap_db: f64| LoudnessTarget {
        enabled,
        level_db,
        strength,
        cap_db,
        digital_volume_db: 0.0,
    };
    let mut tile = |slew: &mut LoudnessSlew, t: LoudnessTarget| {
        let loudness = slew.next(&t, TILE, 44_100.0);
        pool.process_input_pcm(
            &[&input, &input],
            InputTileControls {
                frame_gains: &gains,
                gain: GainRamp::constant(1.0),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness,
                crossfeed: None,
                hook: audigma_engine::HookControls::none(),
                dsd_safety_margin_db: 0.0,
            },
        )
        .unwrap();
        loudness.is_some()
    };
    // Warm up: the stage is running and the controller has solved cold once.
    for _ in 0..4 {
        tile(&mut slew, target(-20.0, true, 1.0, 30.0));
    }
    ALLOCATIONS.store(0, Ordering::Relaxed);
    ENABLED.store(true, Ordering::Relaxed);
    let mut active = 0;
    // A level sweep down and up, a strength and a cap move, a switch off to the dropout and back on.
    for _ in 0..150 {
        active += tile(&mut slew, target(-60.0, true, 1.0, 30.0)) as usize;
    }
    for _ in 0..150 {
        active += tile(&mut slew, target(-5.0, true, 0.5, 12.0)) as usize;
    }
    for _ in 0..80 {
        active += tile(&mut slew, target(-5.0, false, 0.5, 12.0)) as usize;
    }
    for _ in 0..80 {
        active += tile(&mut slew, target(-30.0, true, 1.0, 30.0)) as usize;
    }
    ENABLED.store(false, Ordering::Relaxed);
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);
    assert!(active > 300, "the stage ran ({active} tiles)");
}
