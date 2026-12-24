use crate::guard::ContextGuard;
use crate::guard::action::{Action, ActionState, Spawn};
use crate::task::{BoxTask, DetachableTask, TaskSpawner};
use alloc::boxed::Box;
use core::pin::Pin;
use derive_more::{Debug, Deref, DerefMut};

/// A trait for guards that can be boxed into a type-erased form.
pub trait ActionBoxExt<Context> {
    type Boxed: Action<Context>;
    fn boxed(self) -> Self::Boxed;
}

impl<Context, A> ContextGuard<Context, A>
where
    A: Action<Context>,
{
    /// Boxes the guard, erasing the closure type.
    ///
    /// For synchronous guards, this produces a [`BoxSyncGuard`] with a single allocation.
    /// For asynchronous guards, this produces a [`BoxAsyncGuard`] that reuses a single
    /// allocation for both the closure and the resulting future.
    #[inline]
    pub fn boxed<Output>(self) -> BoxContextGuard<Context, Output>
    where
        A: ActionBoxExt<Context, Boxed = BoxAction<Context, Output>>,
    {
        BoxContextGuard {
            guard: self.map(ActionBoxExt::boxed),
        }
    }
}

/// Object-safe interface for a type-erased guard action.
///
/// For synchronous guards, the boxed value holds the closure.
/// For asynchronous guards, the boxed value transitions in place from holding the closure
/// to holding the produced future when fired. This in-place transition is what keeps
/// [`ContextGuard::boxed`] on the async path down to a single heap allocation.
pub trait BoxedAction<Context> {
    type Output;
    fn fire(self: Box<Self>, context: Context) -> Self::Output;
}

// Blanket Boxing for any type that implements BoxAction
impl<Context, A> ActionBoxExt<Context> for A
where
    A: BoxedAction<Context> + Send + 'static,
{
    type Boxed = BoxAction<Context, A::Output>;

    #[inline]
    fn boxed(self) -> Self::Boxed {
        BoxAction(Box::new(self))
    }
}

/// A boxed, type-erased action.
pub struct BoxAction<Context, Output>(Box<dyn BoxedAction<Context, Output = Output> + Send>);

// SAFETY: `&BoxAction` gives no access to the action, which is only reached by value, so
// sharing a `BoxAction` between threads never shares its contents.
unsafe impl<Context, Output> Sync for BoxAction<Context, Output> {}

impl<Context, Output> Action<Context> for BoxAction<Context, Output> {
    type Output = Output;
    #[inline]
    fn fire(self, context: Context) -> Self::Output {
        self.0.fire(context)
    }
}

#[must_use = "if you don't bind a guard to a variable, its action executes immediately (e.g., `let _g = guard!(...);`)"]
#[repr(transparent)]
#[derive(Debug, Deref, DerefMut)]
pub struct BoxContextGuard<Context, Output> {
    guard: ContextGuard<Context, BoxAction<Context, Output>>,
}

impl<Context, Output> BoxContextGuard<Context, Output> {
    #[inline]
    pub fn disassemble(self) -> (Context, BoxAction<Context, Output>) {
        self.guard.disassemble()
    }

    #[inline]
    pub fn trigger(self) -> Output {
        self.guard.trigger()
    }

    #[inline]
    pub fn defuse(self) -> Context {
        self.guard.defuse()
    }
}

// region Sync

impl<Context, F, Output> BoxedAction<Context> for F
where
    F: FnOnce(Context) -> Output,
{
    type Output = Output;

    #[inline]
    fn fire(self: Box<Self>, context: Context) -> Self::Output {
        (*self)(context)
    }
}

/// A boxed, type-erased synchronous guard.
///
/// Boxing erases the closure type, allowing guards to be stored in structs
/// and collections. Use [`ContextGuard::boxed`] on a sync guard to obtain
/// this type.
pub type BoxSyncGuard<Context, Output = ()> = BoxContextGuard<Context, Output>;

// endregion

// region Async

/// An object-safe interface for a type-erased pinned task that can be spawned.
pub trait BoxedTask: Future {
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
    type Output = ();

    #[inline]
    fn spawn(self, task: BoxTask<Task>) -> Self::Output {
        task.spawn()
    }
}

impl<Context, Spawner, A, Task> BoxedAction<Context> for Spawn<Spawner, A, Task>
where
    A: Action<Context, Output = Task> + 'static,
    Task: Future + 'static,
    Spawner: TaskSpawner<Self> + 'static,
    Self: Send,
{
    type Output = DetachableTask<BoxedSpawner, dyn BoxedTask<Output = Task::Output> + Send>;

    fn fire(mut self: Box<Self>, context: Context) -> Self::Output {
        self.state = ActionState::Fired(self.ignite(context));
        DetachableTask::from_boxed(BoxedSpawner, Pin::from(self))
    }
}

/// A boxed, type-erased asynchronous guard.
///
/// The guard body and the future it produces share a single heap allocation:
/// the boxed value transitions in place from holding the body to holding the
/// future when fired. Use [`ContextGuard::boxed`] on an async guard to obtain
/// this type.
pub type BoxAsyncGuard<Context, Output = ()> =
    BoxContextGuard<Context, DetachableTask<BoxedSpawner, dyn BoxedTask<Output = Output> + Send>>;

// endregion

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use super::*;
    use crate::guard;
    use alloc::sync::Arc;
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
