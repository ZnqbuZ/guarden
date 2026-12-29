//! Counts how often guards copy what they own, because they should be as cheap as code that is
//! written by hand.
//!
//! Only optimized code is, so this needs `cargo test --release --test copies`. It also needs a
//! current compiler, because an older one may copy more. Rust 1.88, for example, moves a future once
//! more if a boxed guard has captured it.

use guarden::guard;
use guarden::guard::ContextGuard;
use guarden::guard::action::{Action, Detach, Spawn};
use guarden::guard::boxed::{BoxAction, LocalBoxAction};
use guarden::task::{BoxTask, DetachableTask};
use std::cell::Cell;
use std::future::ready;
use std::hint::black_box;
use std::marker::PhantomPinned;
use std::mem::ManuallyDrop;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

/// So large that the compiler calls a function to copy it, and no other copy is that large.
const SIZE: usize = 1 << 14;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

/// Takes the place of the functions that the compiler calls to move large values.
#[cfg(not(any(debug_assertions, miri)))]
mod memory {
    use super::{COUNT, SIZE};
    use std::ffi::c_void;

    #[unsafe(no_mangle)]
    unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, size: usize) -> *mut c_void {
        if size >= SIZE {
            COUNT.set(COUNT.get() + 1);
        }
        let step = |i| {
            // SAFETY: the caller promises that both are that large. As the accesses are volatile,
            // the compiler does not turn them into a call of the function that they are in.
            unsafe {
                let byte = from.cast::<u8>().add(i).read_volatile();
                to.cast::<u8>().add(i).write_volatile(byte);
            }
        };
        if to.cast_const() <= from {
            (0..size).for_each(step);
        } else {
            (0..size).rev().for_each(step);
        }
        to
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, size: usize) -> *mut c_void {
        // SAFETY: the caller promises even more.
        unsafe { memmove(to, from, size) }
    }
}

/// Something large to own.
struct Part([u64; SIZE / 8]);

impl Part {
    /// Makes a part right where it is needed, and does not let the compiler know what is in it.
    #[inline(never)]
    fn new() -> Self {
        Self([0; SIZE / 8])
    }

    /// Uses the part where it is. Even `drop` would copy it, to its parameter.
    fn touch(&self) {
        black_box(&self.0);
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.touch();
    }
}

/// Returns how many parts are copied while a value is made, and while it is dropped where it is.
#[inline(never)]
fn copies<T>(make: impl FnOnce() -> T) -> [usize; 2] {
    #[inline(never)]
    fn start<T>(make: impl FnOnce() -> T) -> ManuallyDrop<T> {
        ManuallyDrop::new(make())
    }

    #[inline(never)]
    fn finish<T>(value: &mut ManuallyDrop<T>) {
        // SAFETY: nobody uses the value after this.
        unsafe { ManuallyDrop::drop(value) }
    }

    let before = COUNT.get();
    let value = start(make);
    let made = COUNT.get() - before;

    // The compiler must not know what is in a box.
    let mut value = black_box(value);
    let before = COUNT.get();
    finish(&mut value);
    [made, COUNT.get() - before]
}

/// Drops the tasks it is handed, and owns something itself.
fn spawner<Task: Send>(part: Part) -> impl FnOnce(BoxTask<Task>) + Send {
    move |_| part.touch()
}

#[test]
#[cfg_attr(any(debug_assertions, miri), ignore = "only optimized code is fast")]
fn sync_guards_copy_their_parts_at_most_once() {
    let context = || ContextGuard::sync(Part::new(), |part| part.touch());
    let body = || {
        let part = Part::new();
        guard!(sync move { part.touch() })
    };
    let both = || {
        let (context, part) = (Part::new(), Part::new());
        ContextGuard::sync(context, move |context| {
            context.touch();
            part.touch();
        })
    };

    assert_eq!(copies(context), [0, 1]);
    assert_eq!(copies(body), [0, 1]);

    // The body moves into the box, and stays there.
    assert_eq!(copies(|| context().boxed()), [0, 1]);
    assert_eq!(copies(|| context().boxed_local()), [0, 1]);
    assert_eq!(copies(|| body().boxed()), [1, 0]);
    assert_eq!(copies(|| body().boxed_local()), [1, 0]);
    assert_eq!(copies(|| both().boxed()), [2, 1]);
    assert_eq!(copies(|| both().boxed_local()), [2, 1]);
}

#[test]
#[cfg_attr(any(debug_assertions, miri), ignore = "only optimized code is fast")]
fn async_guards_copy_their_parts_only_into_the_box_of_the_task() {
    let context = || {
        let part = Part::new();
        guard!(spawner(()) => [part] async move { part.touch() })
    };
    let body = || {
        let part = Part::new();
        guard!(spawner(()) => async move { part.touch() })
    };

    assert_eq!(copies(context), [0, 1]);
    assert_eq!(copies(body), [0, 1]);

    let task = || {
        let part = Part::new();
        DetachableTask::new((), async move { part.touch() })
    };
    assert_eq!(copies(task), [1, 0]);

    // The body moves into the box, which becomes that of the task. The context has to wait outside
    // until there is a box, and moves into it later.
    assert_eq!(copies(|| context().boxed()), [1, 1]);
    assert_eq!(copies(|| context().boxed_local()), [1, 1]);
    assert_eq!(copies(|| body().boxed()), [1, 0]);
    assert_eq!(copies(|| body().boxed_local()), [1, 0]);
}

/// Work that has yet to be done, as a future that must not move once it has started.
fn work() -> impl Future<Output = ()> + Send {
    let part = Part::new();
    async move {
        std::future::ready(()).await;
        part.touch();
    }
}

#[test]
#[cfg_attr(any(debug_assertions, miri), ignore = "only optimized code is fast")]
fn futures_are_no_more_expensive_to_capture() {
    let context = || {
        let work = work();
        guard!(spawner(()) => [work] async move { work.await; })
    };
    let body = || {
        let work = work();
        guard!(spawner(()) => async move { work.await; })
    };
    let pinned = || {
        let pinned = (Part::new(), PhantomPinned);
        guard!(spawner(()) => [pinned] async move { pinned.0.touch() })
    };

    assert_eq!(copies(context), [0, 1]);
    assert_eq!(copies(|| context().boxed()), [1, 1]);
    assert_eq!(copies(body), [0, 1]);
    assert_eq!(copies(|| body().boxed()), [1, 0]);
    assert_eq!(copies(pinned), [0, 1]);
    assert_eq!(copies(|| pinned().boxed()), [1, 1]);
}

#[test]
#[cfg_attr(any(debug_assertions, miri), ignore = "only optimized code is fast")]
fn bytes_are_no_more_expensive_to_capture() {
    /// Has no alignment, unlike a [`Part`]. This changes where it is in a task.
    struct Bytes([u8; SIZE]);

    impl Bytes {
        #[inline(never)]
        fn new() -> Self {
            Self([0; SIZE])
        }
    }

    impl Drop for Bytes {
        fn drop(&mut self) {
            black_box(&self.0);
        }
    }

    let context = || {
        let bytes = Bytes::new();
        guard!(spawner(()) => [bytes] async move { _ = black_box(&bytes) })
    };
    let pinned = || {
        let pinned = (Bytes::new(), PhantomPinned);
        guard!(spawner(()) => [pinned] async move { _ = black_box(&pinned) })
    };
    let body = || {
        let bytes = Bytes::new();
        guard!(spawner(()) => async move { _ = black_box(&bytes) })
    };

    assert_eq!(copies(context), [0, 1]);
    assert_eq!(copies(|| context().boxed()), [1, 1]);
    assert_eq!(copies(pinned), [0, 1]);
    assert_eq!(copies(|| pinned().boxed()), [1, 1]);
    // A boxed body may have to move, because where a task keeps its bytes is up to the compiler.
    assert_eq!(copies(body), [0, 1]);
}

#[test]
#[cfg_attr(any(debug_assertions, miri), ignore = "only optimized code is fast")]
fn spawners_are_only_copied_to_be_used() {
    let guard = || guard!(spawner(spawner(Part::new())) => async {});

    assert_eq!(copies(guard), [0, 1]);
    assert_eq!(copies(|| guard().boxed()), [1, 1]);

    // This one has nothing to do.
    let finished = || {
        let mut task = guard().trigger();
        let poll = Pin::new(&mut task).poll(&mut Context::from_waker(Waker::noop()));
        assert_eq!(poll, Poll::Ready(()));
        task
    };
    let [_, dropped] = copies(finished);
    assert_eq!(dropped, 0);
}

#[test]
#[cfg_attr(any(debug_assertions, miri), ignore = "only optimized code is fast")]
fn actions_hand_on_the_context_without_copying_it() {
    #[track_caller]
    fn check<A: Action<Part>>(action: impl Fn() -> A) {
        let guard = || ContextGuard::assemble(Part::new(), action());
        assert_eq!(copies(guard), [0, 1]);
    }

    let body = |part: Part| {
        part.touch();
        ready(())
    };
    check(|| Spawn::new((), body));
    check(|| Spawn::new((), BoxAction::new(body)));
    check(|| Spawn::new((), LocalBoxAction::new(body)));
    check(|| Detach::new((), body));
    check(|| Detach::new((), BoxAction::new(body)));
    check(|| Detach::new((), LocalBoxAction::new(body)));
}
