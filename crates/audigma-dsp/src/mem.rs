//! Allocation helpers for state that a real-time thread touches.

/// A zero-filled vector with a write to every page: an allocator may hand out lazily mapped zero pages
/// (`calloc`), and a plain fill after it can be elided, so the writes are volatile. The first-touch page
/// faults then happen here, not on the real-time thread.
pub(crate) fn zeroed<T: Copy>(zero: T, len: usize) -> Vec<T> {
    const PAGE_BYTES: usize = 4096;
    let mut v = vec![zero; len];
    let step = (PAGE_BYTES / std::mem::size_of::<T>()).max(1);
    for i in (0..len).step_by(step).chain(len.checked_sub(1)) {
        // SAFETY: `i < len`, and the vector is uniquely borrowed.
        unsafe { std::ptr::write_volatile(v.as_mut_ptr().add(i), zero) };
    }
    v
}
