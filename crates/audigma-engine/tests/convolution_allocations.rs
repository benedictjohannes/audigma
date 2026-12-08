//! Separate test binary so allocation accounting cannot include concurrent tests.
//!
//! The convolution stage allocates and writes all its state when the pool is built; in the steady
//! state (any tile length, resets included) neither the stage nor the pool allocates.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use audigma_dsp::convolution::CompiledConvolution;
use audigma_dsp::{
    AppliedApodization, DitherType, DsdBitRateHz, FilterPhase, ModulatorNtf, OverloadPolicy,
    PcmRateHz, PreampMode,
};
use audigma_engine::ConvolutionBank;
use audigma_engine::TileProcessorExtras;
use audigma_engine::worker::{ChannelWorkerPool, TargetDsdConfig};

struct CountingAllocator;
static ENABLED: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

fn record_allocation() {
    if ENABLED.load(Ordering::Relaxed) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_allocation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_allocation();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record_allocation();
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn convolution_stage_allocates_nothing_in_steady_state() {
    let rate = PcmRateHz::PCM_44100;
    let ir: Vec<f64> = (0..4000)
        .map(|i| 0.1 * (i as f64 * 0.37).sin() * (-(i as f64) / 900.0).exp())
        .collect();
    let compiled =
        CompiledConvolution::compile(rate.get(), &[&ir, &ir], 0, PreampMode::Auto).unwrap();
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), Arc::new(compiled)).unwrap();
    let dsd = || TargetDsdConfig {
        bit_rate: DsdBitRateHz::DSD128,
        modulator_order: 5,
        modulator_ntf: ModulatorNtf::Reference,
        dither: DitherType::Tpdf,
        overload_policy: OverloadPolicy::MuteRecover,
        seed_base: 424242,
    };
    // Threaded workers and inline mode, a PCM and a DSD target.
    for (workers, target_dsd, stages) in [
        (None, None, 2),
        (None, Some(dsd()), 7),
        (Some(0), Some(dsd()), 7),
    ] {
        let mut pool = ChannelWorkerPool::new_with_input(
            2,
            FilterPhase::Linear,
            AppliedApodization::Off,
            stages,
            rate,
            512,
            target_dsd.clone(),
            None,
            workers.map(|workers| audigma_engine::WorkerSetup {
                workers: Some(workers),
                ..Default::default()
            }),
            TileProcessorExtras {
                convolution: Some(&bank),
                ..TileProcessorExtras::default()
            },
        )
        .unwrap();
        let input = [0.3; 512];
        let run = |pool: &mut ChannelWorkerPool, frames: usize| {
            let tiles = [&input[..frames], &input[..frames]];
            if target_dsd.is_some() {
                pool.process_tile_dsd(&tiles).unwrap();
            }
            pool.process_tile_pcm(&tiles).unwrap();
        };
        for _ in 0..5 {
            run(&mut pool, 512);
        }
        ALLOCATIONS.store(0, Ordering::Relaxed);
        ENABLED.store(true, Ordering::Relaxed);
        for frames in [0, 1, 31, 32, 33, 255, 256, 257, 511, 512, 512, 512] {
            run(&mut pool, frames);
        }
        pool.reset().unwrap();
        pool.reset_output().unwrap();
        run(&mut pool, 512);
        ENABLED.store(false, Ordering::Relaxed);
        assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);
    }
}
