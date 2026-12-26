use guarden::guard::ContextGuard;
use guarden::guard::action::{Action, Detach, Spawn};
use guarden::task::pinned::Pinned;
use guarden::task::{BoxTask, DetachableTask};
use std::cell::Cell;
use std::future::{Ready, poll_fn, ready};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
fn custom_spawner_resumes_pending_work_without_a_runtime() {
    let polled = Cell::new(false);
    let future = async {
        poll_fn(|cx| {
            if polled.replace(true) {
                Poll::Ready(42)
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    };
    let mut queued = None;
    // Also covers constructor inference with an opaque future and a borrowed,
    // non-Send spawner/future, without requiring the caller to name their types.
    let constructor = DetachableTask::new;
    let mut waiting = Box::pin(constructor(|task| queued = Some(task), future));
    assert_eq!(poll_once(waiting.as_mut()), Poll::Pending);
    drop(waiting);

    let mut task = queued.expect("spawner must retain the unfinished future");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(42));
}

#[test]
fn with_spawner_infers_the_closure_parameter() {
    let mut queued = None;
    drop(ContextGuard::with_spawner(
        String::from("ab"),
        |task| queued = Some(task),
        |text| async move { text.len() },
    ));

    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(2));
}

#[test]
fn custom_actions_work_with_a_custom_spawner() {
    struct Measure;

    impl Action<String> for Measure {
        type Output = Ready<usize>;

        fn fire(self, text: String) -> Self::Output {
            ready(text.len())
        }
    }

    let mut queued = None;
    let spawner = |task: BoxTask<Ready<usize>>| queued = Some(task);
    drop(ContextGuard::assemble(
        String::from("ab"),
        Spawn::new(spawner, Measure),
    ));

    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(2));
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
    drop(guarden::guard!(
        spawner(|task: BoxTask<Ready<usize>>| queued = Some(task)) => [n = 41] Request(n + 1)
    ));
    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(42));

    let boxed = guarden::guard!(spawner(()) => [n = 41] Request(n + 1)).boxed();
    assert_eq!(poll_once(Pin::new(&mut boxed.trigger())), Poll::Ready(42));

    let mut task = ContextGuard::assemble(42, Spawn::new((), Request)).trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));

    #[cfg(feature = "tokio")]
    {
        let mut task = guarden::guard!([n = 41] Request(n + 1)).trigger();
        assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));
    }
}

#[test]
fn spawners_can_take_tasks_that_are_not_futures() {
    struct Job(u32);

    let mut queue = Vec::new();
    let spawner = |job: Job| queue.push(job.0);
    drop(ContextGuard::assemble(7, Detach::new(spawner, Job)));

    assert_eq!(queue, [7]);
}

#[test]
fn boxed_tasks_give_access_to_what_is_inside() {
    let token = Rc::new(());
    let count = || Rc::strong_count(&token);

    let task = DetachableTask::new((), ready(token.clone())).reclaim();
    let mut task: BoxTask<_> = task.expect("task has not finished");
    assert_eq!(format!("{task:?}"), format!("{:?}", ready(())));
    assert!(poll_once(Pinned::project(task.as_mut())).is_ready());
    assert_eq!(count(), 1);
    drop(task);

    let task = Pinned::take(Pinned::pin(ready(token.clone())));
    assert_eq!(count(), 2);
    drop(task);
    assert_eq!(count(), 1);

    drop(Pinned::pin(token.clone()));
    assert_eq!(count(), 1);
}

#[test]
fn tasks_do_not_have_to_be_boxed() {
    let mut handed_over = None;
    let mut spawner = |task| handed_over = Some(task);
    let mut task = DetachableTask::assemble(&mut spawner, ready(1));
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(1));
    drop(task);
    drop(DetachableTask::assemble(&mut spawner, ready(2)));

    let mut task: Ready<i32> = handed_over.expect("spawner must receive the second future");
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(2));
}

#[test]
fn guards_can_change_their_spawner() {
    let mut queued = None;
    let guard = ContextGuard::with_spawner(1, (), |n| ready(n + 1));
    drop(guard.map(|Spawn { action, .. }| Spawn::new(|task| queued = Some(task), action)));
    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(2));

    let mut queued = None;
    let guard = ContextGuard::assemble(1, Detach::new((), |n| n + 1));
    drop(guard.map(|Detach { action, .. }| Detach::new(|n| queued = Some(n), action)));
    assert_eq!(queued, Some(2));
}

#[test]
fn macro_spawner_replaces_the_default_spawner() {
    let mut queued = None;
    {
        // `Rc` makes the future `!Send`, which Tokio's spawner would not accept.
        let text = Rc::new("ab");
        guarden::defer!(spawner(|task| queued = Some(task)) => [text] async move { text.len() });
        assert_eq!(**text, "ab");
    }

    let mut task = queued.expect("spawner must receive the future on drop");
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(2));
}

#[test]
fn macro_spawner_works_with_everything_else() {
    let suffix = Rc::new(1usize);
    let mut guard = guarden::guard!(
        spawner(drop) => move struct [mut n = 1usize] async move { n + *suffix }
    );
    guard.n += 40;

    let mut task = guard.trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));

    // Options can be in any order.
    let suffix = Rc::new(2usize);
    guarden::guarded!(
        spawner(drop) export(all) mut guard => move [mut n = 1usize] async move { n + *suffix }
    );
    *n += 39;

    let mut task = guard.trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(42));
}

#[test]
fn macro_spawner_is_evaluated_before_captures_move() {
    let text = String::from("ab");
    let guard = guarden::guard!(
        spawner({ assert_eq!(text, "ab"); drop }) => [text] async move { text.len() }
    );

    let mut task = guard.trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(2));
}

#[test]
fn macro_spawner_lets_temporaries_outlive_an_immediate_trigger() {
    let len = poll_once(Pin::new(
        &mut guarden::guard!(spawner(()) => [items = &mut vec![1, 2]] async move { items.len() })
            .trigger(),
    ));
    assert_eq!(len, Poll::Ready(2));
}

#[test]
fn macro_spawner_treats_the_fields_of_a_struct_like_other_captures() {
    // It is evaluated before they move, and all temporaries outlive an immediate trigger.
    let text = String::from("ab");
    let len = poll_once(Pin::new(
        &mut guarden::guard!(
            spawner({ assert_eq!(text, "ab"); drop }) => struct [
                text,
                items = &mut vec![1, 2]
            ] async move { text.len() + items.len() }
        )
        .trigger(),
    ));
    assert_eq!(len, Poll::Ready(4));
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
                guarden::guard!($($prefix)* [n = Rc::new(41)] {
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

#[test]
fn the_unit_spawner_drops_detached_tasks() {
    let completed = Cell::new(false);
    let token = Rc::new(());
    {
        guarden::defer!(spawner(()) => [token = token.clone(), completed = &completed] async move {
            drop(token);
            completed.set(true);
        });
    }
    assert!(!completed.get());
    assert_eq!(Rc::strong_count(&token), 1);
}

#[test]
fn what_is_taken_back_does_not_leak_if_dropping_the_rest_panics() {
    struct Panic;

    impl Drop for Panic {
        fn drop(&mut self) {
            panic!("panic during drop");
        }
    }

    let token = Rc::new(());

    let action = Panic;
    let guard = ContextGuard::sync(token.clone(), move |_| drop(action));
    assert!(catch_unwind(AssertUnwindSafe(|| guard.defuse())).is_err());
    assert_eq!(Rc::strong_count(&token), 1);

    let spawner = Panic;
    let task = DetachableTask::new(move |_| drop(spawner), ready(token.clone()));
    assert!(catch_unwind(AssertUnwindSafe(|| task.reclaim())).is_err());
    assert_eq!(Rc::strong_count(&token), 1);
}
