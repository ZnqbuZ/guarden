//! Guards, which own a context and execute an action on it when they are dropped.

pub mod action;
pub mod boxed;

use crate::memory::Own;
use crate::sync::SyncView;
use crate::task::{BoxTask, TaskSpawner};
use action::{Action, Infer, Spawn};
use core::fmt::{self, Debug};
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};

/// RAII guard that owns a context value and executes a closure on drop.
///
/// You can either:
/// - let `Drop` trigger the guard body automatically,
/// - call [`trigger`](Self::trigger) for eager execution, or
/// - call [`defuse`](Self::defuse) to recover the context without execution.
///
/// Its type contains the closure, so you cannot write it in a struct field or as a return
/// type. The module [`boxed`] shows how to do that.
///
/// A guard is `Sync` if its context is. The action does not matter, because nobody can reach it
/// without owning the guard.
#[must_use = "if you don't bind a guard to a variable, its action executes immediately (e.g., `let _g = guard!(...);`)"]
pub struct ContextGuard<Context, A: Action<Context>> {
    context: ManuallyDrop<Context>,
    action: ManuallyDrop<SyncView<A>>,
}

impl<Context, A: Action<Context>> ContextGuard<Context, A> {
    /// Creates a new `ContextGuard`.
    ///
    /// The compiler will automatically infer whether the guard is synchronous or
    /// asynchronous based on the closure's return type. If the closure returns
    /// `()`, it will be a synchronous guard. If it returns a `Future`, or anything
    /// else that implements [`IntoFuture`], it will be an asynchronous guard using
    /// the `DefaultSpawner`, which hands a detached task to Tokio. Use
    /// [`with_spawner`](Self::with_spawner) to choose a different policy, or if the
    /// `tokio` feature is off, which leaves no default.
    ///
    /// **Note on generics:** The seemingly unused `_Output` generic parameter and the
    /// `F: FnOnce(Context) -> _Output` trait bound are intentionally included.
    /// They act as a hint to help the compiler infer closure types.
    #[inline]
    pub fn new<Mode, F, _Output>(context: Context, f: F) -> Self
    where
        F: FnOnce(Context) -> _Output,
        F: Infer<Mode, Context, Action = A>,
    {
        Self::assemble(context, f.infer())
    }

    /// Creates a guard from a context and any [`Action`].
    ///
    /// This is the most direct constructor, which the other ones build on. Use it for your
    /// own [`Action`] types, with [`Spawn::new`] or [`Detach::new`](action::Detach::new) if
    /// they are async, or to put the parts from [`disassemble`](Self::disassemble) back
    /// together.
    #[inline]
    pub fn assemble(context: Context, action: A) -> Self {
        Self {
            context: ManuallyDrop::new(context),
            action: ManuallyDrop::new(SyncView::new(action)),
        }
    }

    /// Disarms the guard and returns both the context and the guard action.
    ///
    /// Unlike [`defuse`](Self::defuse), which drops the guard action, this
    /// method returns both parts, allowing reuse or re-wrapping.
    #[inline]
    pub fn disassemble(self) -> (Context, A) {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: nobody uses the guard after this.
        unsafe {
            (
                ManuallyDrop::take(&mut this.context),
                ManuallyDrop::take(&mut this.action).into_inner(),
            )
        }
    }

    /// Defuses the guard and returns the owned context without executing it.
    ///
    /// Use this when cleanup should be canceled and captured state should be
    /// recovered by the caller.
    #[inline]
    pub fn defuse(self) -> Context {
        // Drops the action first. As `self.disassemble().0`, the context would leak if that panics.
        let (context, _) = self.disassemble();
        context
    }

    /// Executes the guard body immediately and consumes the guard.
    ///
    /// This bypasses drop-based execution by running the closure eagerly.
    #[inline]
    pub fn trigger(self) -> A::Output {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: nobody uses the guard after this.
        unsafe { this.fire() }
    }

    /// Fires the action with the context that is in the guard.
    ///
    /// # Safety
    ///
    /// The guard must not be used again, and not be dropped either.
    #[inline]
    unsafe fn fire(&mut self) -> A::Output {
        // SAFETY: the caller hands over both.
        unsafe {
            ManuallyDrop::take(&mut self.action)
                .into_inner()
                .consume(Own::new(&mut self.context))
        }
    }

    /// Transforms the guard's action using the provided closure.
    ///
    /// This is useful for wrapping or modifying the guard's execution logic while
    /// preserving the same context.
    #[inline]
    pub fn map<B: Action<Context>>(self, f: impl FnOnce(A) -> B) -> ContextGuard<Context, B> {
        let (context, action) = self.disassemble();
        ContextGuard::assemble(context, f(action))
    }
}

impl<Context, F, Output> ContextGuard<Context, F>
where
    F: FnOnce(Context) -> Output,
{
    /// Creates a synchronous guard, whatever the closure returns.
    ///
    /// Use this instead of [`new`](Self::new) to return a value from
    /// [`trigger`](Self::trigger), or if the closure always diverges and leaves the mode
    /// of the guard ambiguous. The macros do the same for a `sync` block.
    ///
    /// ```rust
    /// # use guarden::guard::ContextGuard;
    /// let guard = ContextGuard::sync(vec![1, 2], |items| items.len());
    /// assert_eq!(guard.trigger(), 2);
    /// ```
    #[inline]
    pub fn sync(context: Context, f: F) -> Self {
        Self::assemble(context, f)
    }
}

impl<Context, Spawner, F, Task> ContextGuard<Context, Spawn<Spawner, F>>
where
    F: FnOnce(Context) -> Task,
    Task: IntoFuture,
    Spawner: TaskSpawner<BoxTask<Task::IntoFuture>>,
{
    /// Creates an async guard with a custom task spawner.
    ///
    /// Works with or without the `tokio` feature. Awaiting the task returned by
    /// [`trigger`](Self::trigger) polls it inline; dropping the guard or its
    /// unfinished task hands the future to `spawner`.
    ///
    /// The action has to be a closure. [`Spawn::new`] accepts any [`Action`].
    #[inline]
    pub fn with_spawner(context: Context, spawner: Spawner, f: F) -> Self {
        Self::assemble(context, Spawn::new(spawner, f))
    }
}

// Both parts are only ever moved out by value. This also tells the compiler that nothing points to
// them, or it would copy a future once more before it moves that to the heap.
impl<Context, A: Action<Context>> Unpin for ContextGuard<Context, A> {}

impl<Context, A: Action<Context>> Drop for ContextGuard<Context, A> {
    /// Executes the guard closure.
    ///
    /// # Panics
    ///
    /// If the guard's closure panics while the current thread is already unwinding from a
    /// previous panic, Rust will trigger a double-panic and immediately **abort the process**.
    /// This is the standard behavior for `Drop` implementations in Rust.
    ///
    /// ```rust
    /// use std::process::Command;
    /// use std::env;
    ///
    /// // We run the abort in a subprocess so it doesn't fail the test suite.
    /// if env::var("RUN_ABORT_TEST").is_ok() {
    ///     struct PanicOnDrop;
    ///     impl Drop for PanicOnDrop {
    ///         fn drop(&mut self) {
    ///             panic!("thread panic"); // 1. Starts unwinding
    ///         }
    ///     }
    ///     let _trigger_unwind = PanicOnDrop;
    ///
    ///     // 2. Guard panics during unwind -> process abort
    ///     let _g = guarden::guard!(sync { panic!("guard panic"); });
    ///     return;
    /// }
    ///
    /// let status = Command::new(env::current_exe().unwrap())
    ///     .env("RUN_ABORT_TEST", "1")
    ///     .status()
    ///     .unwrap();
    ///
    /// // Process should have aborted (non-zero exit status).
    /// assert!(!status.success());
    /// ```
    ///
    /// Since `guarden` is often used for critical cleanup operations, if process aborts are
    /// unacceptable for your server architecture, you must ensure that your guard closures
    /// do not contain diverging operations (like `panic!`, `unwrap()`, or `expect()`) that
    /// could fail.
    #[inline]
    fn drop(&mut self) {
        // SAFETY: nobody can use the guard after this.
        unsafe {
            self.fire();
        }
    }
}

impl<Context, A: Action<Context>> Deref for ContextGuard<Context, A> {
    type Target = Context;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.context
    }
}

impl<Context, A: Action<Context>> DerefMut for ContextGuard<Context, A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.context
    }
}

impl<Context: Debug, A: Action<Context>> Debug for ContextGuard<Context, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextGuard")
            .field("context", &**self)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use core::time::Duration;

    #[test]
    fn sync_disassemble() {
        let state = Arc::new(AtomicUsize::new(0));
        let guard = ContextGuard::new(state.clone(), |s| {
            s.fetch_add(1, Ordering::SeqCst);
        });

        // Disassemble the guard
        let (context, action) = guard.disassemble();

        // State should not have changed
        assert_eq!(state.load(Ordering::SeqCst), 0);

        // We can manually fire the action later
        action.fire(context);
        assert_eq!(state.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sync_defuse() {
        let state = Arc::new(AtomicUsize::new(0));
        let guard = ContextGuard::new(state.clone(), |s| {
            s.fetch_add(1, Ordering::SeqCst);
        });

        let context = guard.defuse();

        // State should not have changed, and action is dropped
        assert_eq!(state.load(Ordering::SeqCst), 0);

        // We successfully recovered the context
        assert_eq!(context.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn sync_trigger() {
        let state = Arc::new(AtomicUsize::new(0));
        let guard = ContextGuard::assemble(state.clone(), |s: Arc<AtomicUsize>| {
            s.fetch_add(1, Ordering::SeqCst);
            "result"
        });

        // Trigger should return the action's output
        assert_eq!(guard.trigger(), "result");
        assert_eq!(state.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sync_map() {
        let state = Arc::new(AtomicUsize::new(0));

        let guard = ContextGuard::new(state.clone(), |s| {
            s.fetch_add(1, Ordering::SeqCst);
        });

        // Map the action to a new closure that does something else
        let mapped_guard = guard.map(|original_action| {
            move |s: Arc<AtomicUsize>| {
                // Do something before
                s.fetch_add(10, Ordering::SeqCst);
                // Execute original
                original_action.fire(s.clone());
                // Do something after
                s.fetch_add(100, Ordering::SeqCst);
            }
        });

        mapped_guard.trigger();

        // 10 + 1 + 100 = 111
        assert_eq!(state.load(Ordering::SeqCst), 111);
    }

    #[test]
    fn debug_shows_only_the_context() {
        let guard = ContextGuard::new(("db", 3), |_| {});
        assert_eq!(
            format!("{guard:?}"),
            r#"ContextGuard { context: ("db", 3), .. }"#
        );
    }

    #[tokio::test]
    async fn async_disassemble() {
        let state = Arc::new(AtomicUsize::new(0));
        let guard = ContextGuard::with_spawner(state.clone(), (), |s| async move {
            s.fetch_add(1, Ordering::SeqCst);
        });

        let (context, action) = guard.disassemble();
        assert_eq!(state.load(Ordering::SeqCst), 0);

        action.fire(context).await;
        assert_eq!(state.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn async_defuse() {
        let state = Arc::new(AtomicUsize::new(0));
        let guard = ContextGuard::with_spawner(state.clone(), tokio::spawn, |s| async move {
            s.fetch_add(1, Ordering::SeqCst);
        });

        let _context = guard.defuse();

        // Sleep to ensure no detached task runs
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(state.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn async_trigger() {
        let state = Arc::new(AtomicUsize::new(0));
        let guard = ContextGuard::with_spawner(state.clone(), (), |s| async move {
            s.fetch_add(1, Ordering::SeqCst);
            "async_result"
        });

        assert_eq!(guard.trigger().await, "async_result");
        assert_eq!(state.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn async_map() {
        let state = Arc::new(AtomicUsize::new(0));

        let guard = ContextGuard::with_spawner(state.clone(), (), |s| async move {
            s.fetch_add(1, Ordering::SeqCst);
        });

        let mapped_guard = guard.map(|original_action| {
            move |s: Arc<AtomicUsize>| async move {
                s.fetch_add(10, Ordering::SeqCst);
                original_action.fire(s.clone()).await;
                s.fetch_add(100, Ordering::SeqCst);
            }
        });

        mapped_guard.trigger().await;
        assert_eq!(state.load(Ordering::SeqCst), 111);
    }

    #[tokio::test]
    async fn deref_mut_pin_future_poll() {
        let mut future = ContextGuard::new(Box::pin(async { 42 }), |f| {
            drop(f);
        });
        let res = core::future::poll_fn(|cx| future.as_mut().poll(cx)).await;
        assert_eq!(res, 42);
    }
}
