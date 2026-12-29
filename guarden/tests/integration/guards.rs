//! Guards that are made without a macro, their actions, and what they have in common with others.

use guarden::guard;
use guarden::guard::ContextGuard;
use guarden::guard::action::{Action, Detach, Spawn};
use guarden::guard::boxed::{BoxAsyncGuard, BoxSyncGuard, LocalBoxAsyncGuard, LocalBoxSyncGuard};
use guarden::task::{BoxTask, DetachableTask};
use std::cell::RefCell;
use std::future::{Ready, ready};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::task::Poll;
use std::thread;

use super::poll_once;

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

#[test]
fn spawners_can_take_tasks_that_are_not_futures() {
    struct Job(u32);

    let mut queue = Vec::new();
    let spawner = |job: Job| queue.push(job.0);
    drop(ContextGuard::assemble(7, Detach::new(spawner, Job)));

    assert_eq!(queue, [7]);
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
fn defused_async_guards_hand_nothing_to_their_spawner() {
    let spawner = |_| panic!("nothing is left to spawn");
    let guard = guard!(spawner(spawner) => [name = "ab", n = 11] async move { (name, n) });
    assert_eq!(guard.defuse(), ("ab", 11));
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

#[test]
fn guards_can_be_sent_and_shared_like_their_context() {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    // Without a box.
    assert_send::<ContextGuard<String, fn(String)>>();
    assert_sync::<ContextGuard<String, fn(String)>>();

    // With a box, sync.
    assert_send::<BoxSyncGuard<'static, String, ()>>();
    assert_sync::<BoxSyncGuard<'static, String, ()>>();

    // With a box, async.
    assert_send::<BoxAsyncGuard<'static, String, ()>>();
    assert_sync::<BoxAsyncGuard<'static, String, ()>>();

    // Local guards stay on their thread, but others may look at the context.
    assert_sync::<LocalBoxSyncGuard<'static, String, Rc<()>>>();
    assert_sync::<LocalBoxAsyncGuard<'static, String, Rc<()>>>();
}

#[test]
fn guards_can_be_shared_whatever_their_bodies_own() {
    let log = RefCell::new(Vec::new());
    let guard = guard!(move [name = String::from("db")] sync {
        log.borrow_mut().push(name);
        log
    });

    let share = |name: &(dyn Sync + Fn() -> usize)| {
        thread::scope(|scope| scope.spawn(name).join().unwrap())
    };
    assert_eq!(share(&|| guard.len()), 2);
    let guard = guard.boxed();
    assert_eq!(share(&|| guard.len()), 2);
    let guard = guard.boxed_local();
    assert_eq!(share(&|| guard.len()), 2);
    assert_eq!(guard.trigger().into_inner(), ["db"]);
}
