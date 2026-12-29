//! What the captures in brackets evaluate to, and what is accessible by their names later.

use guarden::{defer, guard, guarded};
use std::cell::Cell;
use std::future::ready;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use super::poll_once;

#[test]
fn init_capture_sync_evaluates_initializer_once() {
    let init_calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(AtomicUsize::new(0));

    let guard = guard!([
        observed = observed.clone(),
        value = {
            init_calls.fetch_add(1, Ordering::SeqCst);
            7usize
        }
    ] {
        observed.store(value, Ordering::SeqCst);
    });

    guard.trigger();

    assert_eq!(init_calls.load(Ordering::SeqCst), 1);
    assert_eq!(observed.load(Ordering::SeqCst), 7);
}

#[test]
fn explicit_sync_infers_the_types_of_fields() {
    let mut guard = guard!(struct [mut text = String::from("a")] sync {
        text.push('c');
        text
    });

    guard.text.push('b');
    assert_eq!(guard.trigger(), "abc");
}

#[test]
fn captures_by_reference_are_exported_as_plain_references() {
    let prefix = String::from("a");
    let mut log = Vec::new();
    {
        guarded!([&prefix, &mut log, suffix = 'z'] {
            log.push(format!("{prefix}{suffix}"));
        });

        let _: &String = prefix;
        let log: &mut Vec<String> = log;
        log.push(format!("{prefix}b"));
    }
    // Both were only borrowed, so they are still owned here.
    assert_eq!(log, ["ab", "az"]);
    drop((prefix, log));
}

#[test]
fn captures_by_reference_work_with_every_export_mode() {
    let step = 10;
    let mut total = 0;
    {
        guarded!(export(all) => [&step, &mut total, mut extra = 0] {
            *total += step + extra;
        });
        *total += 1;
        *extra += 100;
    }
    assert_eq!(total, 111);
    {
        guarded!(export(none) mut guard => struct [&step, &mut total] {
            *total += *step;
        });
        *guard.total = *guard.step;
    }
    assert_eq!(total, 20);
    guard!([&step, &mut total] { *total -= step; }).trigger();
    assert_eq!(total, 10);
    {
        guarded!([&mut total] { *total += 1; });
        *total += 1;
    }
    assert_eq!(total, 12);
    {
        guarded!([&total] { assert_eq!(*total, 12); });
        assert_eq!(*total, 12);
    }
}

#[test]
fn fields_are_exported_like_other_captures() {
    let step = 10;
    let mut total = 0;
    let name = String::from("a");
    {
        guarded!(guard => struct [&step, &mut total, name, extra = 5] {
            assert_eq!(name, "a");
            *total += step + extra;
        });
        // Plain references, as from a tuple. `extra` is private to the guard.
        let _: &i32 = step;
        let _: &mut i32 = total;
        let _: &String = name;
        *total += 1;
        guard.extra += 100;
    }
    assert_eq!(total, 116);
    {
        guarded!(export(all) struct_guard => struct [&mut total, mut extra = 5, last = 7] {
            *total += extra + last;
        });
        *extra += *last;
        *total = 0;
        assert_eq!(*struct_guard.total, 0);
    }
    assert_eq!(total, 19);
}

#[test]
fn export_none_leaves_the_names_alone() {
    let mut total = 1;
    let step = 2;
    {
        guarded!(export(none) guard => [total = &mut total, step] *total += step);
        // Still the `i32` from outside.
        assert_eq!(step + 1, 3);
        assert_eq!(*guard.0, 1);
    }
    {
        defer!(export(none) => struct [&mut total, step] *total += step);
        assert_eq!(step + 1, 3);
    }
    assert_eq!(total, 5);
}

#[test]
fn exported_names_keep_the_surrounding_future_send() {
    fn send<T: Send>(value: T) -> T {
        value
    }

    let future = async {
        let (a, b) = (Cell::new(1), Cell::new(2));
        defer!([a] a.set(0));
        defer!(struct [b] b.set(0));
        // References to a `Cell` are not `Send`, but these are not used any more after this.
        a.set(b.get());
        ready(()).await;
    };
    assert_eq!(poll_once(pin!(send(future))), Poll::Ready(()));
}

#[test]
fn temporaries_in_initializers_outlive_an_immediate_trigger() {
    let len = guard!([items = &mut vec![1, 2]] sync {
        items.push(3);
        items.len()
    })
    .trigger();
    assert_eq!(len, 3);

    let len = guard!(struct [items = &mut vec![1, 2]] sync {
        items.push(3);
        items.len()
    })
    .trigger();
    assert_eq!(len, 3);
}

#[test]
fn macro_spawner_lets_temporaries_outlive_an_immediate_trigger() {
    let len = poll_once(Pin::new(
        &mut guard!(spawner(()) => [items = &mut vec![1, 2]] async move { items.len() }).trigger(),
    ));
    assert_eq!(len, Poll::Ready(2));
}

#[test]
fn macro_spawner_is_evaluated_before_captures_move() {
    let text = String::from("ab");
    let guard = guard!(
        spawner({ assert_eq!(text, "ab"); drop }) => [text] async move { text.len() }
    );

    let mut task = guard.trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(2));
}

#[test]
fn macro_spawner_treats_the_fields_of_a_struct_like_other_captures() {
    // It is evaluated before they move, and all temporaries outlive an immediate trigger.
    let text = String::from("ab");
    let len = poll_once(Pin::new(
        &mut guard!(
            spawner({ assert_eq!(text, "ab"); drop }) => struct [
                text,
                items = &mut vec![1, 2]
            ] async move { text.len() + items.len() }
        )
        .trigger(),
    ));
    assert_eq!(len, Poll::Ready(4));
}
