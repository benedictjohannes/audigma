//! Separate test binary so allocation accounting cannot include concurrent tests.
//!
//! The streaming loop must neither allocate nor free for EQ changes: every chain the resolver lets
//! go of goes into the return queue, and the apply thread frees it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use audigma_dsp::{CompiledEq, EqFilter, EqFilterType, PcmRateHz, PreampMode, eq_fade_samples};
use audigma_engine::eq_resolver::{EqResolver, EqSlot};
use rtrb::RingBuffer;

struct CountingAllocator;
static ENABLED: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static DEALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

fn count(counter: &AtomicUsize) {
    if ENABLED.load(Ordering::Relaxed) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(&ALLOCATIONS);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(&ALLOCATIONS);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(&ALLOCATIONS);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(&DEALLOCATIONS);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn chain(rate: PcmRateHz, channels: usize, gain_db: f64) -> Arc<CompiledEq> {
    let mut peak = EqFilter::new(EqFilterType::Peaking, 1000.0);
    peak.gain_db = Some(gain_db);
    let positions = &["FL", "FR", "FC", "LFE"][..channels];
    Arc::new(
        CompiledEq::compile(
            &[peak],
            None,
            positions,
            rate,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap(),
    )
}

#[test]
fn resolver_neither_allocates_nor_frees() {
    let rate = PcmRateHz::PCM_44100;
    let fade = eq_fade_samples(rate);
    let c0 = chain(rate, 2, 3.0);
    let c1 = chain(rate, 2, -4.0);
    let c2 = chain(rate, 2, 2.0);
    let c3 = chain(rate, 2, 1.0);
    let wrong = chain(PcmRateHz::PCM_48000, 2, 1.0);
    let same = Arc::clone(&c3);
    let slot: EqSlot = Mutex::new(None);
    let generation = AtomicU64::new(0);
    let (mut tx, mut rx) = RingBuffer::<Arc<CompiledEq>>::new(16);
    let mut resolver = EqResolver::new(Some(c0), rate, audigma_dsp::FilterPhase::Minimum, 2, fade);

    // The apply thread's publishes, in order: the loop thread must see exactly these chains.
    let publish = |chain: Option<Arc<CompiledEq>>| {
        *slot.lock().unwrap() = Some(chain);
        generation.fetch_add(1, Ordering::Release);
    };

    ALLOCATIONS.store(0, Ordering::SeqCst);
    DEALLOCATIONS.store(0, Ordering::SeqCst);

    // Publishing happens on the apply thread, so it stays outside the counted window: the window is
    // opened around the loop-thread calls only.
    let mut step = |resolver: &mut EqResolver, n: usize| {
        ENABLED.store(true, Ordering::SeqCst);
        let _ = resolver.begin(&slot, &generation, &mut tx);
        resolver.advance(n, &mut tx);
        ENABLED.store(false, Ordering::SeqCst);
    };

    publish(Some(c1));
    step(&mut resolver, fade / 4); // fade c0 -> c1 starts
    publish(Some(c2));
    step(&mut resolver, fade / 4); // c2 pending
    publish(Some(c3));
    step(&mut resolver, fade / 4); // c3 displaces c2
    publish(Some(wrong));
    step(&mut resolver, fade); // rejected; c1 promoted
    step(&mut resolver, fade); // fade c1 -> c3 runs and promotes
    publish(Some(same));
    step(&mut resolver, 1); // same as current: retired
    publish(None);
    step(&mut resolver, fade); // bypass fade
    step(&mut resolver, 1);

    assert_eq!(
        ALLOCATIONS.load(Ordering::SeqCst),
        0,
        "loop thread allocated"
    );
    assert_eq!(DEALLOCATIONS.load(Ordering::SeqCst), 0, "loop thread freed");
    // c0, c2, wrong, c1, the duplicate of c3, c3 (promoted away by the bypass) were all retired.
    let mut returned = 0;
    while rx.pop().is_ok() {
        returned += 1;
    }
    assert_eq!(returned, 6);
}
