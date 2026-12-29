//! Tools that keep large values from being copied more often than necessary.
//!
//! [`Own`] hands on a value without moving it. The functions put values into memory on the heap, and
//! free such memory.

use alloc::alloc::dealloc;
use alloc::boxed::Box;
use core::alloc::Layout;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::slice;

/// Owns a value that somebody else has the memory of, such as the context of a guard.
///
/// It can be handed on without moving the value, which only moves once: to where it is needed.
///
/// Nobody else can name this type. So only this crate can call or implement the methods that take
/// it, even if they belong to a public trait:
///
/// ```compile_fail,E0603
/// use guarden::memory::Own;
/// ```
pub struct Own<'t, T>(&'t mut ManuallyDrop<T>);

impl<'t, T> Own<'t, T> {
    /// Takes the value, but leaves it where it is.
    ///
    /// # Safety
    ///
    /// As after [`ManuallyDrop::take`], nobody else may use the value again.
    #[inline]
    pub unsafe fn new(value: &'t mut ManuallyDrop<T>) -> Self {
        Self(value)
    }

    /// Moves the value out.
    #[inline]
    pub fn take(self) -> T {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: we own the value, and nobody can use `self` after this.
        unsafe { ManuallyDrop::take(this.0) }
    }
}

impl<T> Drop for Own<'_, T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: we own the value, and nobody can use `self` after this.
        unsafe { ManuallyDrop::drop(self.0) }
    }
}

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

/// Writes what `value` returns to `place`, without dropping what was there.
///
/// # Safety
///
/// `place` must be valid for writes of a `T`, and `value` must not access it.
#[inline]
pub unsafe fn fill<T, F: FnOnce() -> T>(place: *mut T, value: F) {
    /// Unlike a pointer or a reference to a `T`, a slice of bytes always tells the compiler that
    /// `value` does not access it. If it had to expect that, it would make the value elsewhere.
    #[inline]
    fn write<T, F: FnOnce() -> T>(place: &mut [MaybeUninit<u8>], value: F) {
        let value = value();
        // SAFETY: the slice is as large as a `T`, and in the right place for one.
        unsafe { place.as_mut_ptr().cast::<T>().write(value) }
    }

    // This only gets through to LLVM as a function, which rustc would inline before. LLVM does that
    // in the end, so nothing is called, however small the value is.
    let write = write as fn(_, _);
    // SAFETY: the caller guarantees this.
    write(
        unsafe { slice::from_raw_parts_mut(place.cast(), size_of::<T>()) },
        value,
    );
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
