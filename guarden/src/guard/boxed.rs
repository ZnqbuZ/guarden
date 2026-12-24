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
//! With `export(wrapped)`, the captures have a type without a name as well. Capture a struct
//! of your own instead: `guard!([state = State { a, b }] { ... })` is a
//! `BoxSyncGuard<'static, State>`, and you can access its fields as `guard.a` in the same way.

use crate::guard::ContextGuard;
use crate::guard::action::{Action, ActionState, Spawn};
use crate::task::{BoxTask, DetachableTask, TaskSpawner};
use alloc::boxed::Box;
use core::fmt::{self, Debug};
use core::pin::Pin;

impl<Context, A> ContextGuard<Context, A>
where
    A: Action<Context>,
{
    /// Boxes the guard, erasing the closure type.
    ///
    /// For synchronous guards, this produces a [`BoxSyncGuard`] with a single allocation.
    /// For asynchronous guards, this produces a [`BoxAsyncGuard`] that reuses a single
    /// allocation for both the closure and the resulting future.
    ///
    /// The guard may borrow. If it is asynchronous, this is up to its spawner: Tokio needs
    /// futures that own everything, because they can outlive the scope.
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
pub struct BoxAction<'a, Context, Output>(Box<dyn BoxedAction<Context, Output> + Send + 'a>);

// SAFETY: `&BoxAction` gives no access to the action, which is only reached by value, so
// sharing a `BoxAction` between threads never shares its contents.
unsafe impl<Context, Output> Sync for BoxAction<'_, Context, Output> {}

impl<'a, Context, Output> BoxAction<'a, Context, Output> {
    /// Boxes a closure or another [`BoxedAction`].
    #[inline]
    pub fn new(action: impl BoxedAction<Context, Output> + Send + 'a) -> Self {
        Self(Box::new(action))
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
        self.0.fire(context)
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

impl<Spawner: TaskSpawner<Self>, A, Task: Future> BoxedTask for Spawn<Spawner, A, Task> {
    fn spawn(mut self: BoxTask<Self>) {
        unsafe { self.as_mut().get_unchecked_mut() }
            .spawner
            .take()
            .expect("task spawned multiple times")
            .spawn(self);
    }
}

/// A zero-sized type that dispatches spawn calls to a dynamically erased task.
#[derive(Debug, Default, Clone, Copy)]
pub struct BoxedSpawner;

impl<Task: ?Sized + BoxedTask> TaskSpawner<Task> for BoxedSpawner {
    #[inline]
    fn spawn(self, task: BoxTask<Task>) {
        task.spawn()
    }
}

/// The task of a triggered [`BoxAsyncGuard`].
pub type BoxDetachableTask<'a, Output = ()> =
    DetachableTask<BoxedSpawner, dyn BoxedTask<Output = Output> + Send + 'a>;

impl<'a, Context, Spawner, A, Task> BoxedAction<Context, BoxDetachableTask<'a, Task::Output>>
    for Spawn<Spawner, A, Task>
where
    A: Action<Context, Output = Task>,
    Task: Future,
    Spawner: TaskSpawner<Self>,
    Self: Send + 'a,
{
    fn fire(mut self: Box<Self>, context: Context) -> BoxDetachableTask<'a, Task::Output> {
        self.state = ActionState::Fired(self.ignite(context));
        DetachableTask::assemble(BoxedSpawner, Pin::from(self))
    }
}

impl<'a, Context, Spawner, A, Task> From<Spawn<Spawner, A, Task>>
    for BoxAction<'a, Context, BoxDetachableTask<'a, Task::Output>>
where
    A: Action<Context, Output = Task> + Send + 'a,
    Task: Future + Send + 'a,
    Spawner: TaskSpawner<Spawn<Spawner, A, Task>> + Send + 'a,
{
    #[inline]
    fn from(action: Spawn<Spawner, A, Task>) -> Self {
        Self::new(action)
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

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use super::*;
    use crate::guard;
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
}
