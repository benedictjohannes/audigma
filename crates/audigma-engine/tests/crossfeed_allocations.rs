//! Separate test binary so allocation accounting cannot include concurrent tests.
//!
//! The crossfeed stage must neither allocate nor free in the streaming loop: neither the loop-side
//! controller (glide bookkeeping, the preamp's peak search) nor the pool's stage (sanitising, the
//! per-sub-block blend and its peak search), static or gliding.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use audigma_dsp::crossfeed::CrossfeedParams;
use audigma_dsp::{AppliedApodization, FilterPhase, PcmRateHz};
use audigma_engine::TileProcessorExtras;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
};
use audigma_engine::{CrossfeedSlew, GainRamp};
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
fn crossfeed_allocates_nothing_in_steady_state() {
    const TILE: usize = 256;
    let rate = PcmRateHz::PCM_44100;
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        0,
        rate,
        TILE,
        None,
        Some(InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        }),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let mut left: Vec<f64> = (0..TILE).map(|n| 0.2 * (n as f64 * 0.05).sin()).collect();
    let right: Vec<f64> = (0..TILE).map(|n| 0.2 * (n as f64 * 0.07).cos()).collect();
    left[5] = f64::NAN; // sanitised every tile
    let gains = [FrameGain::Preserve; TILE];
    let mut slew = CrossfeedSlew::new(rate);
    let mut tile = |slew: &mut CrossfeedSlew, target: Option<CrossfeedParams>| {
        let crossfeed = slew.next(target.as_ref(), TILE);
        pool.process_input_pcm(
            &[&left, &right],
            InputTileControls {
                frame_gains: &gains,
                gain: GainRamp::constant(1.0),
                drift_ppm: 0.0,
                eq: EqControls::none(),
                loudness: None,
                crossfeed,
                hook: audigma_engine::HookControls::none(),
                dsd_safety_margin_db: 0.0,
            },
        )
        .unwrap();
        crossfeed.is_some()
    };
    for _ in 0..4 {
        tile(&mut slew, Some(CrossfeedParams::BAUER_DEFAULT));
    }
    ALLOCATIONS.store(0, Ordering::Relaxed);
    ENABLED.store(true, Ordering::Relaxed);
    let mut active = 0;
    // Static, then glides on a retarget (variant and values), mid-glide retargets, off to the dropout and on.
    for _ in 0..20 {
        active += tile(&mut slew, Some(CrossfeedParams::BAUER_DEFAULT)) as usize;
    }
    for target in [
        CrossfeedParams::MEIER,
        CrossfeedParams::bauer(300.0, 1.0),
        CrossfeedParams::meier(2000.0, 15.0),
    ] {
        for _ in 0..2 {
            active += tile(&mut slew, Some(target)) as usize;
        }
    }
    for _ in 0..20 {
        active += tile(&mut slew, Some(CrossfeedParams::CHU_MOY)) as usize;
    }
    for _ in 0..20 {
        active += tile(&mut slew, None) as usize;
    }
    for _ in 0..20 {
        active += tile(&mut slew, Some(CrossfeedParams::MEIER)) as usize;
    }
    ENABLED.store(false, Ordering::Relaxed);
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);
    assert!(active > 60, "the stage ran ({active} tiles)");
}
