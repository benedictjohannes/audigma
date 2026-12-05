//! The steady-state `Convolver::process` path must not allocate. This test binary installs a counting global
//! allocator (per-thread counters, so other test threads cannot disturb the count).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use audigma_dsp::PreampMode;
use audigma_dsp::convolution::{CompiledConvolution, Convolver};

struct Counting;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn bump() {
    // `try_with`: the slot may be gone during thread teardown.
    let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn allocations() -> usize {
    ALLOCS.with(Cell::get)
}

#[test]
fn process_does_not_allocate() {
    let taps: Vec<f64> = (0..5000)
        .map(|i| ((i * 7 % 13) as f64 - 6.0) * 1e-3)
        .collect();
    let c = CompiledConvolution::compile(48_000, &[&taps[..]], 0, PreampMode::Auto).unwrap();
    let mut conv = Convolver::new(Arc::clone(&c.filters[0]));
    let input: Vec<f64> = (0..256).map(|i| (i as f64 * 0.05).sin()).collect();
    let mut output = vec![0.0; 256];
    let mut buf = input.clone();

    let before = allocations();
    for round in 0..200 {
        // Odd, zero and block-straddling sizes.
        for n in [256, 0, 1, 255, 97, 256] {
            conv.process(&input[..n], &mut output[..n]);
            conv.process_in_place(&mut buf[..n]);
        }
        if round == 100 {
            conv.reset();
        }
    }
    assert_eq!(allocations() - before, 0, "process allocated");
}
