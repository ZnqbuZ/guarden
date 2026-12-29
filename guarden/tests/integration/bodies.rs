//! Which bodies a guard can have, and which variables they own.

use guarden::guard::ContextGuard;
use guarden::guard::action::Spawn;
use guarden::task::BoxTask;
use guarden::{defer, guard};
use std::cell::Cell;
use std::future::{Ready, ready};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use super::poll_once;

#[test]
fn explicit_sync_can_return_value() {
    let mut executed = false;
    let ret = guard! {
        [executed = &mut executed] sync {
            *executed = true;
            42 // explicitly returning an integer
        }
    }
    .trigger();
    assert!(executed);
    assert_eq!(ret, 42);
}

#[test]
#[deny(unused_variables)]
fn body_may_start_with_inner_attributes() {
    let guard = guard!([n = 1usize] sync {
        #![allow(unused_variables)]
        let unused = 0;
        n + 1
    });
    assert_eq!(guard.trigger(), 2);
}

#[test]
fn body_may_be_several_statements_without_braces() {
    let calls = AtomicUsize::new(0);
    {
        defer! {
            calls.fetch_add(1, Ordering::SeqCst);
            calls.fetch_add(10, Ordering::SeqCst);
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 11);
}

#[test]
fn sync_move_blocks_own_their_variables() {
    // The guards outlive `n`, so they must not borrow it.
    let (block, closure) = {
        let n = 1usize;
        (
            guard!([m = 1usize] sync move { n + m }),
            guard!(move [m = 2usize] sync { n + m }),
        )
    };
    assert_eq!(block.trigger(), 2);
    assert_eq!(closure.trigger(), 3);
}

#[test]
fn async_move_blocks_own_their_variables() {
    macro_rules! expr {
        ($body:expr) => {
            guard!(spawner(()) => $body)
        };
    }

    // The guards outlive `n`, so they must not borrow it, even though it is `Copy`.
    let (guard, forwarded) = {
        let n = 1usize;
        (
            guard!(spawner(()) => async move { n + 1 }),
            expr!(async move { n + 2 }),
        )
    };
    assert_eq!(poll_once(pin!(guard.trigger())), Poll::Ready(2));
    assert_eq!(poll_once(pin!(forwarded.trigger())), Poll::Ready(3));
}

#[test]
fn bodies_that_only_start_with_async_move_may_borrow() {
    trait Tap: Sized {
        fn tap(self, tap: impl FnOnce()) -> Self {
            tap();
            self
        }
    }
    impl<T> Tap for T {}

    let taps = Cell::new(0);
    let guard = guard!(spawner(()) => async move {}.tap(|| taps.set(taps.get() + 1)));
    assert_eq!(poll_once(pin!(guard.trigger())), Poll::Ready(()));
    assert_eq!(taps.get(), 1);
}

/// Not a future, but something to `.await`, like the requests of many HTTP clients.
struct Request(usize);

impl IntoFuture for Request {
    type Output = usize;
    type IntoFuture = Ready<usize>;

    fn into_future(self) -> Self::IntoFuture {
        ready(self.0)
    }
}

#[test]
fn bodies_can_evaluate_to_anything_to_await() {
    let mut queued = None;
    drop(guard!(
        spawner(|task: BoxTask<Ready<usize>>| queued = Some(task)) => [n = 41] Request(n + 1)
    ));
    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(42));

    let boxed = guard!(spawner(()) => [n = 41] Request(n + 1)).boxed();
    assert_eq!(poll_once(Pin::new(&mut boxed.trigger())), Poll::Ready(42));

    let mut task = ContextGuard::assemble(42, Spawn::new((), Request)).trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));

    #[cfg(feature = "tokio")]
    {
        let mut task = guard!([n = 41] Request(n + 1)).trigger();
        assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));
    }
}

#[test]
fn macros_keep_the_surrounding_future_send() {
    fn send<T: Send>(value: T) -> T {
        value
    }

    macro_rules! future {
        ($($prefix:tt)*) => {
            // `Rc` is not `Send`, but it is gone before there is anything to wait for.
            pin!(send(async {
                guard!($($prefix)* [n = Rc::new(41)] {
                    let n = *n;
                    async move { n + 1 }
                })
                .trigger()
                .await
            }))
        };
    }

    let done = Poll::Ready(42);
    assert_eq!(poll_once(future!(spawner(()) =>)), done);
    assert_eq!(poll_once(future!(spawner(()) => struct)), done);
    #[cfg(feature = "tokio")]
    {
        assert_eq!(poll_once(future!()), done);
        assert_eq!(poll_once(future!(struct)), done);
    }
}
