use guarden::guard;
use guarden::guard::ContextGuard;
use guarden::guard::action::Action;
use guarden::guard::boxed::{
    BoxAction, BoxAsyncGuard, BoxDetachableTask, BoxGuard, BoxSyncGuard, BoxedAction,
    LocalBoxAsyncGuard, LocalBoxGuard, LocalBoxSyncGuard,
};
use guarden::task::{DetachableTask, TaskSpawner};
use std::cell::Cell;
use std::fmt::Debug;
use std::future::poll_fn;
use std::mem::{replace, take};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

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
        guard!(move [mut n = 1usize] sync {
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

        let mut task = new("trigger, poll and detach").trigger();
        poll(&mut task);
        task.detach();

        let task = new("trigger and reclaim").trigger().reclaim();
        let poll = poll_once(pin!(task.expect("task has not finished")));
        log.add(format!("{poll:?}"));

        let context = new("defuse").defuse();
        log.add(format!("recovered {context}"));
        log.take()
    }

    let guard = |log: Log| {
        let spawner = Finish(log.clone());
        ContextGuard::with_spawner(1, spawner, move |n: usize| async move {
            log.add(format!("started with {n}"));
            let mut polled = false;
            poll_fn(|_| match replace(&mut polled, true) {
                false => Poll::Pending,
                true => Poll::Ready(()),
            })
            .await;
            log.add("finished");
            n * 10
        })
    };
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
            "trigger, poll and detach",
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
fn every_kind_of_guard_can_be_boxed_by_generic_code() {
    fn erase<'a, C, A, O>(guard: ContextGuard<C, A>) -> BoxGuard<'a, C, O>
    where
        A: Action<C> + Into<BoxAction<'a, C, O>>,
    {
        guard.boxed()
    }

    let sync = guard!([n = 2] sync { n + 1 });
    assert_eq!(erase(sync).trigger(), 3);

    let mut task = erase(guard!(spawner(()) => [n = 2] async move { n + 1 })).trigger();
    assert_eq!(poll_once(Pin::new(&mut task)), Poll::Ready(3));

    let custom = ContextGuard::assemble(2, Double);
    assert_eq!(erase(custom).trigger(), 4);
}

#[test]
fn guards_with_custom_actions_can_be_boxed() {
    let guard = || ContextGuard::assemble(2, Double);
    let boxed: BoxSyncGuard<'static, u32, u32> = guard().map(BoxAction::new);
    assert_eq!(boxed.trigger(), 4);

    let as_closure = guard().map(|action| |context| action.fire(context));
    let boxed: BoxSyncGuard<'static, u32, u32> = as_closure.boxed();
    assert_eq!(boxed.trigger(), 4);
}

#[test]
fn custom_actions_can_reuse_their_box() {
    let guard = ContextGuard::assemble(2, BoxAction::new(Tally(40)));
    let tally: Box<Tally> = guard.trigger();
    assert_eq!(tally.0, 42);
}
