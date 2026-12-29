//! The options to the left of `=>`.

use guarden::{defer, guard, guarded};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use super::poll_once;

#[test]
fn defer_alias_behaves_like_guarded_statement() {
    let called = Arc::new(AtomicUsize::new(0));

    {
        defer!([n = 42usize, called = called.clone()] {
            called.store(n, Ordering::SeqCst);
        });
    }

    assert_eq!(called.load(Ordering::SeqCst), 42);
}

#[test]
fn names_of_options_are_not_reserved() {
    let calls = AtomicUsize::new(0);
    let count = |n: usize| {
        calls.fetch_add(n, Ordering::SeqCst);
    };
    let (sync, export, spawner) = (count, count, count);
    macro_rules! sync {
        ($n:expr) => {
            sync($n)
        };
    }

    guard!(sync(1)).trigger();
    guard!(sync!(10)).trigger();
    let all = 100;
    guard!(export(all)).trigger();
    guard!([n = 1000] spawner(n)).trigger();
    assert_eq!(calls.load(Ordering::SeqCst), 1111);

    {
        guarded!(export(all) export => [mut n = 0] count(n));
        *n += 10_000;
        export.trigger();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 11_111);
}

#[test]
fn macro_spawner_replaces_the_default_spawner() {
    let mut queued = None;
    {
        // `Rc` makes the future `!Send`, which Tokio's spawner would not accept.
        let text = Rc::new("ab");
        defer!(spawner(|task| queued = Some(task)) => [text] async move { text.len() });
        assert_eq!(**text, "ab");
    }

    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(2));
}

#[test]
fn macro_spawner_works_with_everything_else() {
    let suffix = Rc::new(1usize);
    let mut guard = guard!(
        spawner(drop) => move struct [mut n = 1usize] async move { n + *suffix }
    );
    guard.n += 40;

    let mut task = guard.trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));

    // Options can be in any order.
    let suffix = Rc::new(2usize);
    guarded!(
        spawner(drop) export(all) mut guard => move [mut n = 1usize] async move { n + *suffix }
    );
    *n += 39;

    let mut task = guard.trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));
}
