//! The memory of boxes.

use alloc::alloc::dealloc;
use core::alloc::Layout;

/// Frees the memory of a `Box<T>` without dropping the value.
///
/// # Safety
///
/// The memory must be that of a box, and must not be used again.
#[inline]
pub unsafe fn free<T>(memory: *mut T) {
    let layout = Layout::new::<T>();
    if layout.size() != 0 {
        // SAFETY: this is how boxes allocate, unless their value has no size.
        unsafe { dealloc(memory.cast(), layout) }
    }
}
