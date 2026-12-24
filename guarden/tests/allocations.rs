//! Counts how often guards allocate, because the documentation makes promises about it.

use guarden::guard;
use guarden::guard::boxed::LocalBoxAsyncGuard;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

struct Counter;

#[global_allocator]
static COUNTER: Counter = Counter;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.set(COUNT.get() + 1);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        unsafe { System.dealloc(memory, layout) }
    }
}

fn allocations(run: impl FnOnce()) -> usize {
    let before = COUNT.get();
    run();
    COUNT.get() - before
}

/// Awaits a task that does not have to wait for anything.
fn finish(task: impl Future) {
    let poll = pin!(task).poll(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(poll, Poll::Ready(_)));
}

#[test]
fn sync_guards_only_allocate_for_their_box() {
    let guard = |n: u64| guard!(sync move { assert_eq!(n, 1) });

    assert_eq!(allocations(|| guard(1).trigger()), 0);
    assert_eq!(allocations(|| guard(1).boxed().trigger()), 1);
    assert_eq!(allocations(|| guard(1).boxed_local().trigger()), 1);

    // Boxing again keeps the box.
    assert_eq!(allocations(|| guard(1).boxed().boxed().trigger()), 1);
    let local = || guard(1).boxed_local().boxed_local();
    assert_eq!(allocations(|| local().trigger()), 1);
    let local = || guard(1).boxed().boxed_local();
    assert_eq!(allocations(|| local().trigger()), 1);
}

#[test]
fn async_guards_allocate_once_boxed_or_not() {
    let guard = |n: u64| guard!(spawner(()) => async move { assert_eq!(n, 1) });

    assert_eq!(allocations(|| finish(guard(1).trigger())), 1);
    assert_eq!(allocations(|| finish(guard(1).boxed().trigger())), 1);
    assert_eq!(allocations(|| finish(guard(1).boxed_local().trigger())), 1);

    // Boxing again keeps the box.
    let boxed = || guard(1).boxed().boxed();
    assert_eq!(allocations(|| finish(boxed().trigger())), 1);
    let local = || guard(1).boxed_local().boxed_local();
    assert_eq!(allocations(|| finish(local().trigger())), 1);

    // Unless its task changes from one type to another.
    let local = || -> LocalBoxAsyncGuard<'_> { guard(1).boxed().boxed_local() };
    assert_eq!(allocations(|| finish(local().trigger())), 2);
}
