use guarden::guard::ContextGuard;
use guarden::guard::action::{Action, Spawn};
use guarden::task::{BoxTask, DetachableTask};
use std::cell::Cell;
use std::future::{Ready, poll_fn, ready};
use std::pin::Pin;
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

#[cfg(not(feature = "tokio"))]
#[test]
fn default_async_apis_work_without_tokio() {
    use guarden::task::DefaultSpawner;
    use std::rc::Rc;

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
