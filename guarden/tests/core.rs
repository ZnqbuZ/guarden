use guarden::guard::ContextGuard;
use guarden::guard::action::{Action, Spawn};
use guarden::task::{BoxTask, DetachableTask};
use std::cell::Cell;
use std::future::{Ready, poll_fn, ready};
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
    let guard = ContextGuard::with_spawner(
        String::from("ab"),
        |task| queued = Some(task),
        |text| async move { text.len() },
    );
    drop(guard);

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

#[test]
fn spawners_can_take_tasks_that_are_not_futures() {
    struct Job(u32);

    let mut queue = Vec::new();
    let spawner = |job: BoxTask<Job>| queue.push(job.0);
    drop(ContextGuard::assemble(7, Spawn::new(spawner, Job)));

    assert_eq!(queue, [7]);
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
fn macro_spawner_works_with_the_other_options() {
    let suffix = Rc::new(1usize);
    let mut guard = guarden::guard!(
        export(wrapped) spawner(drop) => move [mut n = 1usize] async move { n + *suffix }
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
fn macro_spawner_treats_wrapped_captures_like_others() {
    // It is evaluated before they move, and all temporaries outlive an immediate trigger.
    let text = String::from("ab");
    let len = poll_once(Pin::new(
        &mut guarden::guard!(
            export(wrapped) spawner({ assert_eq!(text, "ab"); drop }) => [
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
        ($($options:tt)*) => {
            // `Rc` is not `Send`, but it is gone before there is anything to wait for.
            pin!(send(async {
                guarden::guard!($($options)* [n = Rc::new(41)] {
                    let n = *n;
                    async move { n + 1 }
                })
                .trigger()
                .await
            }))
        };
    }

    let done = Poll::Ready(42);
    assert_eq!(poll_once(future!()), done);
    assert_eq!(poll_once(future!(spawner(()) =>)), done);
    assert_eq!(poll_once(future!(export(wrapped) =>)), done);
    assert_eq!(poll_once(future!(export(wrapped) spawner(()) =>)), done);
}

#[cfg(not(feature = "tokio"))]
#[test]
fn default_async_apis_work_without_tokio() {
    use guarden::task::DefaultSpawner;

    let _: () = DefaultSpawner::default();

    let mut task = Box::pin(DetachableTask::from(async { 42 }));
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(42));
    let mut task = Box::pin(guarden::guard!(async { 42 }).trigger());
    assert_eq!(poll_once(task.as_mut()), Poll::Ready(42));

    let completed = Cell::new(false);
    let token = Rc::new(());
    {
        guarden::defer!([token = token.clone(), completed = &completed] async move {
            drop(token);
            completed.set(true);
        });
    }
    assert!(!completed.get());
    assert_eq!(Rc::strong_count(&token), 1);
}
