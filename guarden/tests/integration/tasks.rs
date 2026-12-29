//! Tasks without a guard, and the box that a spawner is handed.

use guarden::defer;
use guarden::task::pinned::Pinned;
use guarden::task::{BoxTask, DetachableTask};
use std::cell::Cell;
use std::future::{Ready, poll_fn, ready};
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;

use super::poll_once;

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
fn the_unit_spawner_drops_detached_tasks() {
    let completed = Cell::new(false);
    let token = Rc::new(());
    {
        defer!(spawner(()) => [token = token.clone(), completed = &completed] async move {
            drop(token);
            completed.set(true);
        });
    }
    assert!(!completed.get());
    assert_eq!(Rc::strong_count(&token), 1);
}
