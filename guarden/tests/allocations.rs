//! Counts how often guards allocate, because the documentation makes promises about it.

use guarden::guard;
use guarden::guard::ContextGuard;
use guarden::guard::action::Detach;
use guarden::guard::boxed::LocalBoxAsyncGuard;
use guarden::task::BoxTask;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::future::{Ready, ready};
use std::pin::{Pin, pin};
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

/// In Miri, each `BoxTask` allocates once more, for its pointer. See `src/task/pinned.rs`.
const POINTER: usize = cfg!(miri) as usize;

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

    assert_eq!(allocations(|| finish(guard(1).trigger())), 1 + POINTER);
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

#[test]
fn detaching_a_task_does_not_allocate() {
    // As in many executors, all tasks become the same type.
    type Queue = Vec<Pin<Box<dyn Future<Output = u64> + Send>>>;
    let mut queue = Queue::with_capacity(3);

    fn push(queue: &mut Queue) -> impl FnOnce(BoxTask<Ready<u64>>) + Send {
        |task| queue.push(task)
    }
    assert_eq!(
        allocations(|| drop(guard!(spawner(push(&mut queue)) => ready(1)))),
        1 + POINTER
    );
    assert_eq!(
        allocations(|| drop(guard!(spawner(push(&mut queue)) => ready(2)).boxed())),
        1 + POINTER
    );
    let boxed = guard!(spawner(push(&mut queue)) => ready(3)).boxed_local();
    assert_eq!(allocations(|| drop(boxed)), POINTER);
    assert_eq!(queue.len(), 3);
}

#[test]
fn detach_does_not_allocate() {
    let guard = |n: u64| ContextGuard::assemble(n, Detach::new(|_: Ready<u64>| {}, ready));

    assert_eq!(allocations(|| finish(guard(1).trigger())), 0);
    assert_eq!(allocations(|| drop(guard(1))), 0);
    assert_eq!(allocations(|| drop(guard(1).boxed())), 1 + POINTER);
}
