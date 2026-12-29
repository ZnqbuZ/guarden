//! Boxed guards, which must do the same as those that are not boxed.

use futures_core::future::FusedFuture;
use guarden::guard;
use guarden::guard::ContextGuard;
use guarden::guard::action::{Action, Detach};
use guarden::guard::boxed::{
    BoxAction, BoxAsyncGuard, BoxDetachableTask, BoxGuard, BoxSyncGuard, BoxedAction,
    LocalBoxAsyncGuard, LocalBoxDetachableTask, LocalBoxGuard, LocalBoxSyncGuard,
};
use guarden::task::{BoxTask, DetachableTask, TaskSpawner};
use std::cell::Cell;
use std::fmt::Debug;
use std::future::{Ready, poll_fn, ready};
use std::mem::{replace, take};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use super::poll_once;

/// Everything that happened to some guards, in order.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn add(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    fn take(&self) -> Vec<String> {
        take(&mut self.0.lock().unwrap())
    }
}

/// An action that is not a closure.
struct Double;

impl Action<u32> for Double {
    type Output = u32;

    fn fire(self, n: u32) -> u32 {
        n * 2
    }
}

impl BoxedAction<u32, u32> for Double {
    fn fire(self: Box<Self>, n: u32) -> u32 {
        Action::fire(*self, n)
    }
}

impl From<Double> for BoxAction<'_, u32, u32> {
    fn from(action: Double) -> Self {
        Self::new(action)
    }
}

/// An action that returns its own box instead of allocating another one.
struct Tally(u32);

impl BoxedAction<u32, Box<Tally>> for Tally {
    fn fire(mut self: Box<Self>, n: u32) -> Box<Tally> {
        self.0 += n;
        self
    }
}

#[test]
fn boxing_does_not_change_what_sync_guards_do() {
    fn observe<A>(guard: impl Fn(Log) -> ContextGuard<usize, A>) -> Vec<String>
    where
        A: Action<usize, Output = Rc<usize>>,
    {
        let log = Log::default();
        let new = |step: &str| {
            log.add(step);
            guard(log.clone())
        };

        let result = new("trigger").trigger();
        log.add(format!("returned {result}"));

        let mut edited = new("edit and drop");
        *edited += 1;
        drop(edited);

        let context = new("defuse").defuse();
        log.add(format!("recovered {context}"));
        log.take()
    }

    // The closure is `Send`, but the `Rc` it returns is not.
    let guard = |log: Log| {
        guard!(move [n = 1usize] sync {
            log.add(format!("ran with {n}"));
            Rc::new(n * 10)
        })
    };
    let steps = observe(guard);
    assert_eq!(
        steps,
        [
            "trigger",
            "ran with 1",
            "returned 10",
            "edit and drop",
            "ran with 2",
            "defuse",
            "recovered 1",
        ]
    );
    assert_eq!(observe(|log| guard(log).boxed()), steps);
    assert_eq!(observe(|log| guard(log).boxed_local()), steps);
    assert_eq!(observe(|log| guard(log).boxed().boxed_local()), steps);
}

#[test]
fn boxing_does_not_change_what_async_guards_do() {
    /// Runs detached tasks to completion.
    struct Finish(Log);

    impl<Task: Future<Output = usize>> TaskSpawner<Task> for Finish {
        fn accept(self, task: Task) {
            self.0.add("spawned");
            let mut task = pin!(task);
            while poll_once(task.as_mut()).is_pending() {}
        }
    }

    fn observe<A, S, T>(guard: impl Fn(Log) -> ContextGuard<usize, A>) -> Vec<String>
    where
        A: Action<usize, Output = DetachableTask<S, T>> + Debug,
        S: TaskSpawner<T>,
        T: Future<Output = usize> + Unpin,
    {
        let log = Log::default();
        let new = |step: &str| {
            log.add(step);
            guard(log.clone())
        };
        let poll = |task: &mut DetachableTask<S, T>| {
            let poll = poll_once(Pin::new(task));
            log.add(format!("{poll:?}"));
        };

        let mut task = new("trigger and await").trigger();
        poll(&mut task);
        poll(&mut task);
        drop(task);

        let mut edited = new("edit and drop");
        *edited += 1;
        drop(edited);

        drop(new("trigger and drop").trigger());

        let mut task = new("trigger, poll and drop").trigger();
        poll(&mut task);
        drop(task);

        let task = new("trigger and reclaim").trigger().reclaim();
        let poll = poll_once(pin!(task.expect("task has not finished")));
        log.add(format!("{poll:?}"));

        let context = new("defuse").defuse();
        log.add(format!("recovered {context}"));
        log.take()
    }

    async fn body(log: Log, n: usize) -> usize {
        log.add(format!("started with {n}"));
        let mut polled = false;
        poll_fn(|_| match replace(&mut polled, true) {
            false => Poll::Pending,
            true => Poll::Ready(()),
        })
        .await;
        log.add("finished");
        n * 10
    }

    let guard =
        |log: Log| ContextGuard::with_spawner(1, Finish(log.clone()), move |n: usize| body(log, n));
    let steps = observe(guard);
    assert_eq!(
        steps,
        [
            "trigger and await",
            "started with 1",
            "Pending",
            "finished",
            "Ready(10)",
            "edit and drop",
            "spawned",
            "started with 2",
            "finished",
            "trigger and drop",
            "spawned",
            "started with 1",
            "finished",
            "trigger, poll and drop",
            "started with 1",
            "Pending",
            "spawned",
            "finished",
            "trigger and reclaim",
            "started with 1",
            "Pending",
            "defuse",
            "recovered 1",
        ]
    );
    assert_eq!(observe(|log| guard(log).boxed()), steps);
    assert_eq!(observe(|log| guard(log).boxed_local()), steps);

    // The task of a boxed guard can become local as well, or stay `Send`.
    let local = |log| -> LocalBoxAsyncGuard<'_, usize, usize> { guard(log).boxed().boxed_local() };
    assert_eq!(observe(local), steps);
    let send = |log| -> LocalBoxGuard<'_, usize, BoxDetachableTask<'_, usize>> {
        guard(log).boxed().boxed_local()
    };
    assert_eq!(observe(send), steps);

    // The same with a task in a box that the action chose.
    let guard = |log: Log| {
        ContextGuard::assemble(
            1,
            Detach::new(Finish(log.clone()), move |n: usize| Box::pin(body(log, n))),
        )
    };
    assert_eq!(observe(guard), steps);
    assert_eq!(observe(|log| guard(log).boxed()), steps);
    assert_eq!(observe(|log| guard(log).boxed_local()), steps);
}

#[test]
fn boxing_does_not_change_what_is_dropped_first() {
    /// Something that belongs to a guard.
    struct Part(Log, &'static str);

    impl Drop for Part {
        fn drop(&mut self) {
            self.0.add(format!("dropped {}", self.1));
        }
    }

    /// Keeps its part until it is dropped itself, even if it has finished.
    struct Work {
        run: fn(),
        _part: Part,
    }

    impl Future for Work {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
            (self.run)();
            Poll::Ready(())
        }
    }

    fn observe<A, S, T>(guard: impl Fn(Part, Part) -> ContextGuard<fn(), A>) -> Vec<String>
    where
        A: Action<fn(), Output = DetachableTask<S, T>>,
        S: TaskSpawner<T>,
        T: Future + Unpin,
    {
        let log = Log::default();
        let new = |step: &str| {
            log.add(step);
            guard(Part(log.clone(), "spawner"), Part(log.clone(), "body"))
        };

        let mut task = new("finish").trigger();
        assert!(poll_once(Pin::new(&mut task)).is_ready());
        log.add("finished");
        drop(task);

        let mut guard = new("panic");
        *guard = || panic!("panic in the task");
        let mut task = guard.trigger();
        let poll = || poll_once(Pin::new(&mut task));
        assert!(catch_unwind(AssertUnwindSafe(poll)).is_err());
        log.add("panicked");
        drop(task);

        drop(new("drop"));
        drop(new("trigger and drop").trigger());
        new("defuse").defuse();
        log.take()
    }

    fn spawner<Task>(part: Part) -> impl FnOnce(Task) + Send {
        move |_| drop(part)
    }

    let guard = |part, body| {
        let action = move |run| Work { run, _part: body };
        ContextGuard::with_spawner((|| {}) as fn(), spawner(part), action)
    };
    let steps = observe(guard);
    assert_eq!(
        steps,
        [
            "finish",
            "dropped spawner",
            "dropped body",
            "finished",
            "panic",
            "dropped spawner",
            "dropped body",
            "panicked",
            "drop",
            "dropped spawner",
            "dropped body",
            "trigger and drop",
            "dropped spawner",
            "dropped body",
            "defuse",
            "dropped spawner",
            "dropped body",
        ]
    );
    assert_eq!(observe(|part, body| guard(part, body).boxed()), steps);
    assert_eq!(observe(|part, body| guard(part, body).boxed_local()), steps);

    let guard = |part, body| {
        let action = move |run| Work { run, _part: body };
        ContextGuard::assemble((|| {}) as fn(), Detach::new(spawner(part), action))
    };
    assert_eq!(observe(guard), steps);
    assert_eq!(observe(|part, body| guard(part, body).boxed()), steps);
    assert_eq!(observe(|part, body| guard(part, body).boxed_local()), steps);
}

#[test]
fn boxing_does_not_change_what_spawners_are_handed() {
    // Closures only accept a single type.
    let queue = Mutex::new(Vec::new());
    let spawner = |task: BoxTask<Ready<usize>>| queue.lock().unwrap().push(task);
    let guard = |n| ContextGuard::with_spawner(n, spawner, ready);
    drop(DetachableTask::new(spawner, ready(0)));
    drop(guard(1));
    drop(guard(2).boxed());
    drop(guard(3).boxed_local());
    drop(guard(4).boxed().trigger().reclaim());

    let poll = |mut task: BoxTask<Ready<_>>| poll_once(task.as_mut());
    let tasks = queue.into_inner().unwrap();
    assert_eq!(
        tasks.into_iter().map(poll).collect::<Vec<_>>(),
        [0, 1, 2, 3].map(Poll::Ready)
    );

    let queue = Mutex::new(Vec::new());
    let spawner = |task: Ready<usize>| queue.lock().unwrap().push(task);
    let guard = |n| ContextGuard::assemble(n, Detach::new(spawner, ready));
    drop(DetachableTask::assemble(spawner, ready(0)));
    drop(guard(1));
    drop(guard(2).boxed());
    drop(guard(3).boxed_local());

    let tasks = queue.into_inner().unwrap();
    assert_eq!(
        tasks.into_iter().map(Ready::into_inner).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
}

#[test]
fn finished_tasks_do_not_keep_their_spawner() {
    fn check<S, T>(mut task: DetachableTask<S, T>, spawner: &Arc<()>)
    where
        S: TaskSpawner<T>,
        T: Future + Unpin,
    {
        assert_eq!(Arc::strong_count(spawner), 2);
        assert!(poll_once(Pin::new(&mut task)).is_ready());
        assert_eq!(Arc::strong_count(spawner), 1);
    }

    let spawner = Arc::new(());
    let guard = || {
        let spawner = spawner.clone();
        ContextGuard::with_spawner(1, move |_| drop(spawner), ready)
    };
    check(guard().trigger(), &spawner);
    check(guard().boxed().trigger(), &spawner);
    check(guard().boxed_local().trigger(), &spawner);
}

#[test]
fn boxed_guards_drop_everything_once() {
    let token = Arc::new(());
    let guard = |action: fn(Arc<()>) -> Ready<Arc<()>>| {
        let (spawner, context) = (token.clone(), token.clone());
        let spawner = move |task: BoxTask<_>| {
            let _spawner = &spawner;
            drop(task as Pin<Box<dyn Future<Output = Arc<()>> + Send>>);
        };
        ContextGuard::with_spawner(context, spawner, action).boxed()
    };
    let count = || Arc::strong_count(&token);

    drop(guard(ready));
    assert_eq!(count(), 1);
    drop(guard(ready).defuse());
    assert_eq!(count(), 1);
    drop(guard(ready).trigger().reclaim());
    assert_eq!(count(), 1);
    let mut task = guard(ready).trigger();
    drop(poll_once(Pin::new(&mut task)));
    drop(task);
    assert_eq!(count(), 1);

    let guard = guard(|_| panic!("panic in the action"));
    assert!(catch_unwind(AssertUnwindSafe(|| guard.trigger())).is_err());
    assert_eq!(count(), 1);
}

/// Miri notices if a box stays behind, or if one is freed that has no memory.
#[test]
fn defusing_a_boxed_guard_frees_its_box() {
    struct Panic;

    impl Drop for Panic {
        fn drop(&mut self) {
            panic!("panic during drop");
        }
    }

    // Without captures, the box of a sync guard has no memory.
    guard!(move {}).boxed().defuse();
    guard!(spawner(()) => async move {}).boxed().defuse();

    let sync = || {
        let value = (1, Panic);
        guard!(move { drop(value) }).boxed()
    };
    assert!(catch_unwind(AssertUnwindSafe(|| sync().defuse())).is_err());

    let task = || {
        let value = (1, Panic);
        guard!(spawner(()) => async move { drop(value) }).boxed()
    };
    assert!(catch_unwind(AssertUnwindSafe(|| task().defuse())).is_err());
}

#[test]
fn boxed_guards_fit_in_with_local_ones() {
    // `Cell` makes the closures `!Send`, and they borrow it.
    let sum = Cell::new(0);
    let add = |n: i32| sum.set(sum.get() + n);

    let sync: BoxSyncGuard<'static> = guard!(move {}).boxed();
    let guards: [LocalBoxSyncGuard<'_>; 2] = [guard!({ add(1) }).boxed_local(), sync.boxed_local()];
    drop(guards);
    assert_eq!(sum.get(), 1);

    let task: BoxAsyncGuard<'static> = guard!(spawner(()) => async move {}).boxed();
    let guards: [LocalBoxAsyncGuard<'_>; 2] = [
        guard!(spawner(()) => async { add(2) }).boxed_local(),
        task.boxed_local(),
    ];
    for guard in guards {
        assert_eq!(poll_once(Pin::new(&mut guard.trigger())), Poll::Ready(()));
    }
    assert_eq!(sum.get(), 3);
}

#[test]
fn boxed_guards_fit_where_shorter_lifetimes_are_expected() {
    type Boxed<'a> = (BoxSyncGuard<'a>, BoxAsyncGuard<'a>, BoxDetachableTask<'a>);
    type Local<'a> = (
        LocalBoxSyncGuard<'a>,
        LocalBoxAsyncGuard<'a>,
        LocalBoxDetachableTask<'a>,
    );
    fn shorten<'a>(boxed: Boxed<'static>, local: Local<'static>) -> (Boxed<'a>, Local<'a>) {
        (boxed, local)
    }

    let sync = || guard!(move {});
    let task = || guard!(spawner(()) => async move {});
    drop(shorten(
        (sync().boxed(), task().boxed(), task().boxed().trigger()),
        (
            sync().boxed_local(),
            task().boxed_local(),
            task().boxed_local().trigger(),
        ),
    ));
}

#[test]
fn results_of_boxed_guards_may_have_shorter_lifetimes() {
    // A function for strings of any lifetime has another type than one for this lifetime only.
    type Results<'a> = (
        BoxSyncGuard<'a, (), &'a str>,
        BoxSyncGuard<'a, (), fn(&'a str) -> usize>,
    );
    fn shorten<'a>(
        text: BoxSyncGuard<'static, (), &'static str>,
        len: BoxSyncGuard<'static, (), fn(&str) -> usize>,
    ) -> Results<'a> {
        (text, len)
    }

    let (text, len) = shorten(
        guard!(sync { "text" }).boxed(),
        guard!(sync { str::len as fn(&str) -> usize }).boxed(),
    );
    assert_eq!(len.trigger()(text.trigger()), 4);
}

#[test]
fn captures_and_results_may_borrow_even_if_the_body_does_not() {
    let name = String::from("name");
    let boxed: BoxSyncGuard<'static, &str, &str> = guard!([name = &*name] sync { name }).boxed();
    assert_eq!(boxed.trigger(), "name");

    let local: LocalBoxSyncGuard<'static, &str, &str> =
        guard!([name = &*name] sync { name }).boxed_local();
    assert_eq!(local.trigger(), "name");
}

#[test]
fn guards_of_finished_tasks_can_become_local() {
    let guard = || -> BoxAsyncGuard<'static> {
        let mut task = guard!(spawner(()) => async move {}).boxed().trigger();
        assert!(poll_once(Pin::new(&mut task)).is_ready());
        guard!(move sync { task }).boxed()
    };

    drop(guard());
    assert!(guard().trigger().is_terminated());

    let local = || -> LocalBoxAsyncGuard<'_> { guard().boxed_local() };
    drop(local());
    assert!(local().trigger().is_terminated());
}

#[test]
fn every_kind_of_guard_can_be_boxed_by_generic_code() {
    fn erase<'a, C, A, O>(guard: ContextGuard<C, A>) -> BoxGuard<'a, C, O>
    where
        A: Action<C> + Into<BoxAction<'a, C, O>>,
    {
        guard.boxed()
    }

    assert_eq!(erase(guard!([n = 2] sync { n + 1 })).trigger(), 3);

    let mut task = erase(guard!(spawner(()) => [n = 2] async move { n + 1 })).trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(3));

    assert_eq!(erase(ContextGuard::assemble(2, Double)).trigger(), 4);
}

#[test]
fn guards_with_custom_actions_can_be_boxed() {
    let guard = || ContextGuard::assemble(2, Double);
    let boxed: BoxSyncGuard<'static, u32, u32> = guard().map(BoxAction::new);
    assert_eq!(boxed.trigger(), 4);

    let boxed: BoxSyncGuard<'static, u32, u32> =
        guard().map(|action| |context| action.fire(context)).boxed();
    assert_eq!(boxed.trigger(), 4);
}

#[test]
fn custom_actions_can_reuse_their_box() {
    let tally: Box<Tally> = ContextGuard::assemble(2, BoxAction::new(Tally(40))).trigger();
    assert_eq!(tally.0, 42);
}

#[test]
fn the_parts_of_boxed_guards_can_have_any_shape() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    #[repr(align(64))]
    struct Wide(u8);

    trait Part: Debug + Copy + PartialEq + Unpin + Send + 'static {}
    impl<T: Debug + Copy + PartialEq + Unpin + Send + 'static> Part for T {}

    fn check(spawner: impl Part, action: impl Part, value: impl Part) {
        let queue = Mutex::new(None);
        let queue = &queue;
        let guard = || {
            let spawner = move |task: BoxTask<_>| *queue.lock().unwrap() = Some((task, spawner));
            let action = move |()| {
                assert_eq!(action, action);
                ready(value)
            };
            ContextGuard::with_spawner((), spawner, action).boxed()
        };

        let mut task = guard().trigger();
        assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(value));

        drop(guard());
        let (mut task, part) = queue.lock().unwrap().take().unwrap();
        assert_eq!(part, spawner);
        assert_eq!(poll_once(task.as_mut()), Poll::Ready(value));
    }

    fn actions(spawner: impl Part, value: impl Part) {
        check(spawner, (), value);
        check(spawner, 1u8, value);
        check(spawner, [2u8; 101], value);
        check(spawner, Wide(3), value);
    }

    fn spawners(value: impl Part) {
        actions((), value);
        actions(4u8, value);
        actions([5u8; 101], value);
        actions(Wide(6), value);
    }

    spawners(());
    spawners(7u8);
    spawners([8u8; 101]);
    spawners(Wide(9));
}
