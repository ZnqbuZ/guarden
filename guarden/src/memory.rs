//! The memory of boxes.

use alloc::alloc::dealloc;
use alloc::boxed::Box;
use core::alloc::Layout;
use core::mem::MaybeUninit;

/// Allocates like [`Box::new_uninit`], or aborts if there is no memory left.
///
/// The original may also unwind in that case. Just to be able to drop a value then, the compiler
/// would keep it in another place on the stack until the memory is there.
#[inline]
pub extern "C" fn allocate<T>() -> Box<MaybeUninit<T>> {
    Box::new_uninit()
}

/// Puts what `value` returns into a box.
///
/// The memory is there first, so the value can move right into it. For [`Box::new`], it would have
/// to wait on the stack.
#[inline]
pub fn store<T>(value: impl FnOnce() -> T) -> Box<T> {
    Box::write(allocate(), value())
}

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
