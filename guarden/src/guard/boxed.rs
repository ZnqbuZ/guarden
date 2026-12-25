//! Guards with a type that you can write down, as needed in struct fields and return types.
//!
//! The type of a guard contains the closure with its body, and closures have no name. After
//! [`.boxed()`](ContextGuard::boxed) the guard has one of these types:
//!
//! | Guard | Type |
//! | --- | --- |
//! | `guard!(move { ... })` | `BoxSyncGuard<'static>` |
//! | `guard!(async move { ... })` | `BoxAsyncGuard<'static>` |
//! | `guard!({ ... })`, if the body borrows variables | `BoxSyncGuard<'a>` |
//! | `guard!([a] { ... })` | `BoxSyncGuard<'static, A>` |
//! | `guard!([a, b] { ... })` | `BoxSyncGuard<'static, (A, B)>` |
//! | `guard!([a, b] sync { ... })`, if the body returns an `R` | `BoxSyncGuard<'static, (A, B), R>` |
//! | `guard!([a, b] async move { ... })`, if the body returns an `R` | `BoxAsyncGuard<'static, (A, B), R>` |
//!
//! Boxing does not change what the guard does: [`trigger`](ContextGuard::trigger) still
//! returns the result of a sync body, and a task for an async one. Code that takes either
//! kind can use [`BoxGuard`], whose last parameter is what `trigger` returns.
//!
//! The captures in brackets are part of the type because the guard gives access to them. If
//! you do not need that, leave out the brackets and let the body take its variables with
//! `move`: this results in the shortest types.
//!
//! With `struct [a, b]`, the captures have a type without a name as well. Capture a struct
//! of your own instead: `guard!([state = State { a, b }] { ... })` is a
//! `BoxSyncGuard<'static, State>`, and you can access its fields as `guard.a` in the same way.
//!
//! Guards that are not `Send` need [`.boxed_local()`](ContextGuard::boxed_local). The names of
//! their types start with `Local`, as in [`LocalBoxSyncGuard`].

use crate::guard::ContextGuard;
use crate::guard::action::{Action, Exclusive, Spawn};
use crate::task::{BoxTask, DetachableTask, TaskSpawner};
use alloc::boxed::Box;
use core::fmt::{self, Debug};
use core::mem::take;
use core::pin::Pin;
use core::task::{Context as TaskContext, Poll};

impl<Context, A> ContextGuard<Context, A>
where
    A: Action<Context>,
{
    /// Boxes the guard, erasing the closure type.
    ///
    /// For synchronous guards, this produces a [`BoxSyncGuard`] with a single allocation.
    /// For asynchronous guards, this produces a [`BoxAsyncGuard`] that reuses a single
    /// allocation for both the closure and the resulting future.
    /// A guard that is already boxed keeps its box.
    ///
    /// The guard may borrow. If it is asynchronous, this is up to its spawner: Tokio needs
    /// futures that own everything, because they can outlive the scope.
    ///
    /// The closure has to be `Send`, and for asynchronous guards the future and the spawner as
    /// well. If they are not, use [`boxed_local`](Self::boxed_local).
    ///
    /// The spawner of an async guard is handed a [`BoxedSpawn`] instead of the original
    /// future, so it has to accept more than one task type, as all spawners in
    /// [`task`](crate::task) do. A closure only accepts a single type and does not qualify.
    ///
    /// If the action is a type of your own, implement [`BoxedAction`] for it and use
    /// `guard.map(BoxAction::new)`, or turn it into a closure first:
    /// `guard.map(|action| |context| action.fire(context)).boxed()`.
    #[inline]
    pub fn boxed<'a, Output>(self) -> BoxGuard<'a, Context, Output>
    where
        A: Into<BoxAction<'a, Context, Output>>,
    {
        self.map(Into::into)
    }

    /// Boxes the guard like [`boxed`](Self::boxed), but nothing in it has to be `Send`.
    ///
    /// Synchronous guards become a [`LocalBoxSyncGuard`] and asynchronous guards a
    /// [`LocalBoxAsyncGuard`]. Neither these guards nor their tasks are `Send`.
    ///
    /// Guards that are already boxed can become local, too. A [`BoxSyncGuard`] keeps its box. A
    /// [`BoxAsyncGuard`] needs another small one, and the type of the result has to be known,
    /// for example from a struct field: it could also be a
    /// `LocalBoxGuard<'a, Context, BoxDetachableTask<'a, Output>>`, whose task is still `Send`.
    ///
    /// The spawner of an async guard has to accept more than one task type here as well. With
    /// Tokio, use `TokioLocal` instead of `spawn_local`:
    ///
    /// ```rust
    /// # #[cfg(feature = "tokio")]
    /// # {
    /// use guarden::guard;
    /// use guarden::guard::boxed::LocalBoxAsyncGuard;
    /// use guarden::task::tokio::TokioLocal;
    /// # use std::{cell::Cell, rc::Rc};
    /// # use tokio::task::{LocalSet, yield_now};
    ///
    /// struct Session {
    ///     cleanup: LocalBoxAsyncGuard<'static, Rc<Cell<bool>>>,
    /// }
    ///
    /// # tokio_test::block_on(LocalSet::new().run_until(async {
    /// let closed = Rc::new(Cell::new(false));
    /// let cleanup = guard!(spawner(TokioLocal) => [closed = closed.clone()] async move {
    ///     closed.set(true);
    /// });
    ///
    /// drop(Session {
    ///     cleanup: cleanup.boxed_local(),
    /// });
    /// yield_now().await;
    /// assert!(closed.get());
    /// # }))
    /// # }
    /// ```
    #[inline]
    pub fn boxed_local<'a, Output>(self) -> LocalBoxGuard<'a, Context, Output>
    where
        A: Into<LocalBoxAction<'a, Context, Output>>,
    {
        self.map(Into::into)
    }
}

/// Object-safe interface for a type-erased guard action.
///
/// For synchronous guards, the boxed value holds the closure.
/// For asynchronous guards, the boxed value transitions in place from holding the closure
/// to holding the produced future when fired. This in-place transition is what keeps
/// [`ContextGuard::boxed`] on the async path down to a single heap allocation.
///
/// `fire` receives the box, so a type of your own can use it again in the same way.
pub trait BoxedAction<Context, Output> {
    /// Executes the action using the provided context, like [`Action::fire`].
    fn fire(self: Box<Self>, context: Context) -> Output;
}

/// A boxed, type-erased action.
pub struct BoxAction<'a, Context, Output>(
    Exclusive<Box<dyn BoxedAction<Context, Output> + Send + 'a>>,
);

impl<'a, Context, Output> BoxAction<'a, Context, Output> {
    /// Boxes a closure or another [`BoxedAction`].
    #[inline]
    pub fn new(action: impl BoxedAction<Context, Output> + Send + 'a) -> Self {
        Self(Exclusive::new(Box::new(action)))
    }
}

impl<Context, Output> Debug for BoxAction<'_, Context, Output> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxAction").finish_non_exhaustive()
    }
}

impl<Context, Output> Action<Context> for BoxAction<'_, Context, Output> {
    type Output = Output;

    #[inline]
    fn fire(self, context: Context) -> Self::Output {
        self.0.take().fire(context)
    }
}

/// A boxed, type-erased guard, synchronous or asynchronous.
///
/// It may borrow for `'a`, `Context` is the type of its captures, and `Output` is what
/// [`trigger`](ContextGuard::trigger) returns. [`BoxSyncGuard`] and [`BoxAsyncGuard`] are short
/// for the two cases.
pub type BoxGuard<'a, Context = (), Output = ()> =
    ContextGuard<Context, BoxAction<'a, Context, Output>>;

// region Sync

impl<Context, F, Output> BoxedAction<Context, Output> for F
where
    F: FnOnce(Context) -> Output,
{
    #[inline]
    fn fire(self: Box<Self>, context: Context) -> Output {
        (*self)(context)
    }
}

impl<'a, Context, F, Output> From<F> for BoxAction<'a, Context, Output>
where
    F: FnOnce(Context) -> Output + Send + 'a,
{
    #[inline]
    fn from(action: F) -> Self {
        Self::new(action)
    }
}

/// A boxed, type-erased synchronous guard, whose body returns `Output`.
///
/// Boxing erases the closure type, allowing guards to be stored in structs
/// and collections. Use [`ContextGuard::boxed`] on a sync guard to obtain
/// this type.
///
/// The lifetime is `'static` if the guard owns everything, and a shorter one if it borrows:
///
/// ```rust
/// use guarden::guard;
/// use guarden::guard::boxed::BoxSyncGuard;
/// use std::sync::atomic::{AtomicUsize, Ordering};
///
/// #[derive(Default)]
/// struct Gate {
///     visitors: AtomicUsize,
/// }
///
/// impl Gate {
///     fn enter(&self) -> BoxSyncGuard<'_> {
///         self.visitors.fetch_add(1, Ordering::SeqCst);
///         guard!({
///             self.visitors.fetch_sub(1, Ordering::SeqCst);
///         })
///         .boxed()
///     }
/// }
///
/// let gate = Gate::default();
/// let visit = gate.enter();
/// assert_eq!(gate.visitors.load(Ordering::SeqCst), 1);
/// drop(visit);
/// assert_eq!(gate.visitors.load(Ordering::SeqCst), 0);
/// ```
pub type BoxSyncGuard<'a, Context = (), Output = ()> = BoxGuard<'a, Context, Output>;

// endregion

// region Async

/// An object-safe interface for a type-erased pinned task that can be spawned.
pub trait BoxedTask: Future {
    /// Hands the task to the spawner that it contains.
    fn spawn(self: BoxTask<Self>);
}

#[derive(Default)]
enum ActionState<A, Task> {
    #[default]
    Empty,
    Armed(A),
    Fired(Task),
}

/// The boxed form of [`Spawn`].
pub struct BoxedSpawn<Spawner, A, Task> {
    spawner: Option<Spawner>,
    state: ActionState<A, Task>,
}

impl<Spawner, A, Task> BoxedSpawn<Spawner, A, Task> {
    fn new(Spawn { spawner, action }: Spawn<Spawner, A>) -> Self {
        Self {
            spawner: Some(spawner),
            state: ActionState::Armed(action),
        }
    }

    /// Replaces the action with the task it produces, in the same box.
    fn ignite<Context>(mut self: Box<Self>, context: Context) -> BoxTask<Self>
    where
        A: Action<Context, Output: IntoFuture<IntoFuture = Task>>,
    {
        let ActionState::Armed(action) = take(&mut self.state) else {
            unreachable!("action evaluated multiple times");
        };
        self.state = ActionState::Fired(action.fire(context).into_future());
        Pin::from(self)
    }
}

impl<Spawner, A, Task> Debug for BoxedSpawn<Spawner, A, Task> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxedSpawn").finish_non_exhaustive()
    }
}

impl<Spawner, A, Task: Future> Future for BoxedSpawn<Spawner, A, Task> {
    type Output = Task::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        // SAFETY: the future in `Fired` is structurally pinned. It is never moved out of
        // `state`, only dropped in place.
        match unsafe { &mut self.get_unchecked_mut().state } {
            ActionState::Fired(task) => unsafe { Pin::new_unchecked(task) }.poll(cx),
            _ => unreachable!("only a fired action is exposed as a task"),
        }
    }
}

impl<Spawner, A, Task: Future> BoxedTask for BoxedSpawn<Spawner, A, Task>
where
    Spawner: TaskSpawner<BoxTask<Self>>,
{
    fn spawn(mut self: BoxTask<Self>) {
        // SAFETY: this only takes out the spawner, which is not structurally pinned.
        unsafe { self.as_mut().get_unchecked_mut() }
            .spawner
            .take()
            .expect("task spawned multiple times")
            .accept(self);
    }
}

/// A zero-sized type that dispatches spawn calls to a dynamically erased task.
#[derive(Debug, Default, Clone, Copy)]
pub struct BoxedSpawner;

impl<Task: ?Sized + BoxedTask> TaskSpawner<Pin<Box<Task>>> for BoxedSpawner {
    #[inline]
    fn accept(self, task: Pin<Box<Task>>) {
        task.spawn()
    }
}

/// The task of a triggered [`BoxAsyncGuard`].
pub type BoxDetachableTask<'a, Output = ()> =
    DetachableTask<BoxedSpawner, Pin<Box<dyn BoxedTask<Output = Output> + Send + 'a>>>;

impl<'a, Context, Spawner, A, Task> BoxedAction<Context, BoxDetachableTask<'a, Task::Output>>
    for BoxedSpawn<Spawner, A, Task>
where
    A: Action<Context, Output: IntoFuture<IntoFuture = Task>>,
    Task: Future,
    Spawner: TaskSpawner<BoxTask<Self>>,
    Self: Send + 'a,
{
    fn fire(self: Box<Self>, context: Context) -> BoxDetachableTask<'a, Task::Output> {
        DetachableTask::assemble(BoxedSpawner, self.ignite(context))
    }
}

impl<'a, Context, Spawner, A, Task> From<Spawn<Spawner, A>>
    for BoxAction<'a, Context, BoxDetachableTask<'a, <Task::IntoFuture as Future>::Output>>
where
    A: Action<Context, Output = Task> + Send + 'a,
    Task: IntoFuture<IntoFuture: Send + 'a>,
    Spawner: TaskSpawner<BoxTask<BoxedSpawn<Spawner, A, Task::IntoFuture>>> + Send + 'a,
{
    #[inline]
    fn from(action: Spawn<Spawner, A>) -> Self {
        Self::new(BoxedSpawn::new(action))
    }
}

/// A boxed, type-erased asynchronous guard, whose body returns `Output`.
///
/// The guard body and the future it produces share a single heap allocation:
/// the boxed value transitions in place from holding the body to holding the
/// future when fired. Use [`ContextGuard::boxed`] on an async guard to obtain
/// this type.
pub type BoxAsyncGuard<'a, Context = (), Output = ()> =
    BoxGuard<'a, Context, BoxDetachableTask<'a, Output>>;

// endregion

// region Local

/// Like [`BoxAction`], without having to be `Send`.
pub struct LocalBoxAction<'a, Context, Output>(
    Exclusive<Box<dyn BoxedAction<Context, Output> + 'a>>,
);

impl<'a, Context, Output> LocalBoxAction<'a, Context, Output> {
    /// Boxes a closure or another [`BoxedAction`].
    #[inline]
    pub fn new(action: impl BoxedAction<Context, Output> + 'a) -> Self {
        Self(Exclusive::new(Box::new(action)))
    }
}

impl<Context, Output> Debug for LocalBoxAction<'_, Context, Output> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalBoxAction").finish_non_exhaustive()
    }
}

impl<Context, Output> Action<Context> for LocalBoxAction<'_, Context, Output> {
    type Output = Output;

    #[inline]
    fn fire(self, context: Context) -> Self::Output {
        self.0.take().fire(context)
    }
}

/// Like [`BoxGuard`], without having to be `Send`.
///
/// Use [`ContextGuard::boxed_local`] to obtain this type.
pub type LocalBoxGuard<'a, Context = (), Output = ()> =
    ContextGuard<Context, LocalBoxAction<'a, Context, Output>>;

impl<'a, Context, F, Output> From<F> for LocalBoxAction<'a, Context, Output>
where
    F: FnOnce(Context) -> Output + 'a,
{
    #[inline]
    fn from(action: F) -> Self {
        Self::new(action)
    }
}

/// Keeps the box, and only forgets that it is `Send`.
impl<'a, Context, Output> From<BoxAction<'a, Context, Output>>
    for LocalBoxAction<'a, Context, Output>
{
    #[inline]
    fn from(action: BoxAction<'a, Context, Output>) -> Self {
        Self(Exclusive::new(action.0.take()))
    }
}

/// Like [`BoxSyncGuard`], without having to be `Send`.
pub type LocalBoxSyncGuard<'a, Context = (), Output = ()> = LocalBoxGuard<'a, Context, Output>;

/// Like [`BoxDetachableTask`], without having to be `Send`.
pub type LocalBoxDetachableTask<'a, Output = ()> =
    DetachableTask<BoxedSpawner, Pin<Box<dyn BoxedTask<Output = Output> + 'a>>>;

impl<'a, Context, Spawner, A, Task> BoxedAction<Context, LocalBoxDetachableTask<'a, Task::Output>>
    for BoxedSpawn<Spawner, A, Task>
where
    A: Action<Context, Output: IntoFuture<IntoFuture = Task>>,
    Task: Future,
    Spawner: TaskSpawner<BoxTask<Self>>,
    Self: 'a,
{
    fn fire(self: Box<Self>, context: Context) -> LocalBoxDetachableTask<'a, Task::Output> {
        DetachableTask::assemble(BoxedSpawner, self.ignite(context))
    }
}

impl<'a, Context, Spawner, A, Task> From<Spawn<Spawner, A>>
    for LocalBoxAction<
        'a,
        Context,
        LocalBoxDetachableTask<'a, <Task::IntoFuture as Future>::Output>,
    >
where
    A: Action<Context, Output = Task> + 'a,
    Task: IntoFuture<IntoFuture: 'a>,
    Spawner: TaskSpawner<BoxTask<BoxedSpawn<Spawner, A, Task::IntoFuture>>> + 'a,
{
    #[inline]
    fn from(action: Spawn<Spawner, A>) -> Self {
        Self::new(BoxedSpawn::new(action))
    }
}

/// Adds another box, because the action now returns a task of another type.
impl<'a, 'task, Context, Output> From<BoxAction<'a, Context, BoxDetachableTask<'task, Output>>>
    for LocalBoxAction<'a, Context, LocalBoxDetachableTask<'a, Output>>
where
    'task: 'a,
    Context: 'a,
    Output: 'a,
{
    #[inline]
    fn from(action: BoxAction<'a, Context, BoxDetachableTask<'task, Output>>) -> Self {
        Self::new(|context| {
            let task = action.fire(context).reclaim();
            LocalBoxDetachableTask::assemble(BoxedSpawner, task.expect("task has not finished"))
        })
    }
}

/// Like [`BoxAsyncGuard`], without having to be `Send`.
pub type LocalBoxAsyncGuard<'a, Context = (), Output = ()> =
    LocalBoxGuard<'a, Context, LocalBoxDetachableTask<'a, Output>>;

// endregion

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use super::*;
    use crate::guard;
    use crate::task::tokio::TokioLocal;
    use alloc::rc::Rc;
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::cell::Cell;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use core::time::Duration;

    #[test]
    fn sync_boxed_drop() {
        let fired = Arc::new(AtomicUsize::new(0));
        {
            let guard = guard!([f = fired.clone()] sync {
                f.store(1, Ordering::SeqCst);
            });
            let _boxed = guard.boxed();
            assert_eq!(fired.load(Ordering::SeqCst), 0);
        } // Boxed guard dropped
        assert_eq!(fired.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sync_boxed_trigger() {
        let fired = Arc::new(AtomicUsize::new(0));
        let guard = guard!([f = fired.clone()] sync {
            f.store(2, Ordering::SeqCst);
            42
        });
        let boxed = guard.boxed();

        let result = boxed.trigger();
        assert_eq!(fired.load(Ordering::SeqCst), 2);
        assert_eq!(result, 42);
    }

    #[test]
    fn sync_boxed_defuse() {
        let fired = Arc::new(AtomicUsize::new(0));
        let guard = guard!([f = fired.clone(), _val = 100usize] sync {
            f.store(3, Ordering::SeqCst);
        });
        let boxed = guard.boxed();

        let ctx = boxed.defuse();
        assert_eq!(fired.load(Ordering::SeqCst), 0); // Never executed
        assert_eq!(ctx.1, 100); // Context recovered
    }

    #[test]
    fn sync_boxed_deref_mut() {
        let guard = guard!([mut a = 5usize, b = 10usize] sync {
            assert_eq!(a, 100);
            assert_eq!(b, 10);
        });
        let mut boxed = guard.boxed();

        // Test Deref and DerefMut (modifying the inner context of the boxed guard)
        boxed.0 = 100;

        boxed.trigger(); // Consumes and asserts internally
    }

    #[test]
    fn sync_boxed_accepts_non_sync_closure() {
        let fired = Arc::new(AtomicUsize::new(0));
        let value = Cell::new(1);
        // `move` puts `value` into the closure instead of the context.
        let boxed = guard!(move [f = fired.clone()] {
            f.store(value.replace(0), Ordering::SeqCst);
        })
        .boxed();

        boxed.trigger();
        assert_eq!(fired.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sync_boxed_can_borrow() {
        struct Undo<'a> {
            steps: Vec<BoxSyncGuard<'a>>,
        }

        let (sum, count) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let step = 40;
        let mut undo = Undo { steps: Vec::new() };
        undo.steps.push(
            guard!({
                sum.fetch_add(step, Ordering::SeqCst);
            })
            .boxed(),
        );
        undo.steps.push(
            guard!({
                count.fetch_add(1, Ordering::SeqCst);
            })
            .boxed(),
        );
        // A guard that owns everything fits in as well.
        let name = String::from("owned");
        let owned: BoxSyncGuard<'static> = guard!(move { drop(name) }).boxed();
        undo.steps.push(owned);

        assert_eq!(sum.load(Ordering::SeqCst), 0);
        drop(undo);
        assert_eq!((sum.into_inner(), count.into_inner()), (40, 1));
    }

    #[tokio::test]
    async fn boxed_types_do_not_need_a_context() {
        struct Server {
            closed: BoxSyncGuard<'static>,
            stopped: BoxAsyncGuard<'static>,
        }

        let fired = Arc::new(AtomicUsize::new(0));
        let (closed, stopped) = (fired.clone(), fired.clone());
        let server = Server {
            closed: guard!(move {
                closed.fetch_add(1, Ordering::SeqCst);
            })
            .boxed(),
            stopped: guard!(async move {
                stopped.fetch_add(2, Ordering::SeqCst);
            })
            .boxed(),
        };

        server.stopped.trigger().await;
        assert_eq!(fired.load(Ordering::SeqCst), 2);
        server.closed.trigger();
        assert_eq!(fired.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn async_guard_does_not_reserve_space_for_its_future() {
        let guard = guard!([seed = 1u8] async move {
            let buffer = [seed; 4096];
            tokio::task::yield_now().await;
            assert_eq!(buffer.len(), 4096);
        });

        assert!(size_of_val(&guard) < 256);
        guard.trigger().await;
    }

    #[tokio::test]
    async fn async_boxed_drop() {
        let fired = Arc::new(AtomicUsize::new(0));
        {
            let guard = guard!([f = fired.clone()] async move {
                f.store(1, Ordering::SeqCst);
            });
            let _boxed = guard.boxed();
        } // Boxed guard dropped, spawning background task

        // Wait for the background task to finish
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fired.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn async_boxed_trigger() {
        let fired = Arc::new(AtomicUsize::new(0));
        let guard = guard!([f = fired.clone()] async move {
            f.store(2, Ordering::SeqCst);
            42
        });
        let boxed = guard.boxed();

        let result = boxed.trigger().await; // boxed.trigger() returns a DetachableTask, which implements Future
        assert_eq!(fired.load(Ordering::SeqCst), 2);
        assert_eq!(result, 42);
    }

    #[tokio::test]
    async fn async_boxed_trigger_inside_spawned_task() {
        let boxed = guard!([n = 41usize] async move { n + 1 }).boxed();

        // `tokio::spawn` only accepts this if the triggered task is `Send`.
        let result = tokio::spawn(async move { boxed.trigger().await }).await;
        assert_eq!(result.unwrap(), 42);
    }

    #[tokio::test]
    async fn async_boxed_accepts_non_sync_future() {
        // `Send` but not `Sync`, like the futures behind `BoxFuture` or `#[async_trait]`.
        let inner: BoxTask<dyn Future<Output = usize> + Send> = Box::pin(async { 41 });
        let boxed = guard!([inner] async move { inner.await + 1 }).boxed();

        assert_eq!(boxed.trigger().await, 42);
    }

    #[tokio::test]
    async fn async_boxed_accepts_non_sync_closure() {
        let inner: BoxTask<dyn Future<Output = usize> + Send> = Box::pin(async { 41 });
        // Without brackets, `inner` belongs to the closure instead of the context.
        let boxed = guard!(async move { inner.await + 1 }).boxed();

        assert_eq!(boxed.trigger().await, 42);
    }

    #[tokio::test]
    async fn async_boxed_can_borrow_if_its_spawner_allows_it() {
        let name = String::from("ab");
        let boxed: BoxAsyncGuard<'_, (), usize> =
            ContextGuard::with_spawner((), (), |()| async { name.len() }).boxed();

        assert_eq!(boxed.trigger().await, 2);
    }

    #[tokio::test]
    async fn async_boxed_panic_drops_the_future_instead_of_detaching_it() {
        struct CountDrop(Arc<AtomicUsize>);
        impl Drop for CountDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let boxed = guard!([counter = CountDrop(dropped.clone())] async move {
            tokio::task::yield_now().await;
            let _counter = &counter;
            panic!("panic during inline poll");
        })
        .boxed();

        let result = tokio::spawn(async move { boxed.trigger().await }).await;
        assert!(result.unwrap_err().is_panic());
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn async_boxed_defuse() {
        let fired = Arc::new(AtomicUsize::new(0));
        let guard = guard!([f = fired.clone(), _val = 99usize] async move {
            f.store(3, Ordering::SeqCst);
        });
        let boxed = guard.boxed();

        let ctx = boxed.defuse();
        assert_eq!(fired.load(Ordering::SeqCst), 0); // Never executed
        assert_eq!(ctx.1, 99); // Context recovered

        // Ensure no ghost tasks were spawned
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fired.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn async_boxed_deref_mut() {
        let fired = Arc::new(AtomicUsize::new(0));
        let guard = guard!([f = fired.clone(), mut val = 0usize] async move {
            f.store(val, Ordering::SeqCst);
        });
        let mut boxed = guard.boxed();

        // Test DerefMut on async boxed guard
        boxed.1 = 999;

        boxed.trigger().await;
        assert_eq!(fired.load(Ordering::SeqCst), 999);
    }

    #[test]
    fn sync_boxed_local_accepts_non_send_closure() {
        let sum = Rc::new(Cell::new(0));
        let guard = |n: usize| -> LocalBoxSyncGuard<'static, usize> {
            let sum = sum.clone();
            // `move` puts `sum` into the closure instead of the context.
            guard!(move [n] { sum.set(sum.get() + n) }).boxed_local()
        };

        guard(1).trigger();
        assert_eq!(sum.get(), 1);
        drop(guard(2));
        assert_eq!(sum.get(), 3);
        assert_eq!(guard(4).defuse(), 4);
        assert_eq!(sum.get(), 3);
    }

    #[test]
    fn sync_boxed_local_can_borrow() {
        let sum = Cell::new(0);
        let guard: LocalBoxSyncGuard<'_> = guard!({ sum.set(42) }).boxed_local();

        assert_eq!(sum.get(), 0);
        drop(guard);
        assert_eq!(sum.get(), 42);
    }

    #[tokio::test]
    async fn async_boxed_local_accepts_non_send_future() {
        let sum = Rc::new(Cell::new(0));
        let guard = |n: usize| -> LocalBoxAsyncGuard<'static, (Rc<Cell<usize>>, usize), usize> {
            guard!(spawner(TokioLocal) => [sum = sum.clone(), n] async move {
                tokio::task::yield_now().await;
                sum.set(sum.get() + n);
                sum.get()
            })
            .boxed_local()
        };

        let local = tokio::task::LocalSet::new();
        let test = async {
            assert_eq!(guard(1).trigger().await, 1);

            // Neither of these futures has finished, so both move to the `LocalSet`.
            drop(guard(2));
            let mut task = tokio_test::task::spawn(guard(4).trigger());
            tokio_test::assert_pending!(task.poll());
            drop(task);
            assert_eq!(sum.get(), 1);
        };
        local.run_until(test).await;

        // Completes once all tasks of the `LocalSet` have.
        local.await;
        assert_eq!(sum.get(), 7);
    }

    #[tokio::test]
    async fn async_boxed_local_can_borrow_if_its_spawner_allows_it() {
        let sum = Cell::new(0);
        let guard: LocalBoxAsyncGuard<'_> =
            guard!(spawner(()) => async { sum.set(42) }).boxed_local();

        assert_eq!(sum.get(), 0);
        guard.trigger().await;
        assert_eq!(sum.get(), 42);
    }
}
