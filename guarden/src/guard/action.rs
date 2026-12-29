//! Actions, which define what a guard does when it is triggered or dropped.

use crate::guard::ContextGuard;
use crate::memory::Own;
#[cfg(feature = "tokio")]
use crate::task::DefaultSpawner;
use crate::task::pinned::Pinned;
use crate::task::{BoxTask, DetachableTask, TaskSpawner};
use core::fmt::{self, Debug};

/// The first parameter of [`Infer`], which says whether a closure makes a sync or an async guard.
///
/// Without it, all closures would have two implementations of the same trait, and rustc would not
/// accept that. With it, they are different traits, and rustc finds out which one a closure meets.
#[doc(hidden)]
pub mod mode {
    /// The closure returns `()`.
    pub struct Sync;

    /// The closure returns something to `.await`.
    pub struct Async;
}

/// What a guard does with its context when it is triggered or dropped.
pub trait Action<Context> {
    /// The return type produced when the action is executed.
    type Output;
    /// Executes the action using the provided context.
    fn fire(self, context: Context) -> Self::Output;

    /// Does the same with a context that is still in its guard. Only this crate can use [`Own`], so
    /// all other actions leave this as it is.
    #[doc(hidden)]
    #[inline]
    fn consume(self, context: Own<'_, Context>) -> Self::Output
    where
        Self: Sized,
    {
        self.fire(context.take())
    }
}

/// Every closure that takes the context is an action. The guard is sync, whatever the closure
/// returns. For an async one, put the closure into [`Spawn`] or [`Detach`].
impl<Context, F, Output> Action<Context> for F
where
    F: FnOnce(Context) -> Output,
{
    type Output = Output;

    #[inline]
    fn fire(self, context: Context) -> Self::Output {
        self(context)
    }
}

/// Holds a value that is out of reach for everybody who only has a shared reference.
///
/// Once Rust 1.101 is the oldest version we support, `core::sync::SyncView` can take the place of
/// this type. It has the same names.
pub(crate) struct SyncView<T>(T);

// SAFETY: `&SyncView<T>` gives no access to the `T`, so sharing it between threads never shares
// what is inside.
unsafe impl<T> Sync for SyncView<T> {}

impl<T> SyncView<T> {
    #[inline]
    pub fn new(value: T) -> Self {
        Self(value)
    }

    #[inline]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> AsMut<T> for SyncView<T> {
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// The action of an async guard: it fires another action, puts the resulting future on the heap,
/// and wraps it in a [`DetachableTask`] with a spawner.
///
/// The result can be anything that implements [`IntoFuture`]. To hand something else to the
/// spawner, or a future that is not in a [`BoxTask`], use [`Detach`].
pub struct Spawn<Spawner, A> {
    /// Receives the task if it is detached.
    pub spawner: Spawner,
    /// Makes the task out of the context.
    pub action: A,
}

impl<Spawner, A> Spawn<Spawner, A> {
    /// Wraps `action`, whose unfinished task goes to `spawner` when it is detached.
    ///
    /// Together with [`ContextGuard::assemble`](crate::guard::ContextGuard::assemble), this
    /// creates async guards from your own [`Action`] types. For a closure,
    /// [`ContextGuard::with_spawner`](crate::guard::ContextGuard::with_spawner) does both and
    /// infers the type of its parameter.
    ///
    /// ```rust
    /// use guarden::guard::ContextGuard;
    /// use guarden::guard::action::{Action, Spawn};
    /// use std::future::{Ready, ready};
    ///
    /// struct Close;
    ///
    /// impl Action<&'static str> for Close {
    ///     type Output = Ready<String>;
    ///
    ///     fn fire(self, name: &'static str) -> Self::Output {
    ///         ready(format!("closed {name}"))
    ///     }
    /// }
    ///
    /// // `Close` has a name, unlike a closure, so the guard can be a field without boxing it.
    /// struct Connection {
    ///     cleanup: ContextGuard<&'static str, Spawn<(), Close>>,
    /// }
    ///
    /// let connection = Connection {
    ///     cleanup: ContextGuard::assemble("db", Spawn::new((), Close)),
    /// };
    /// # tokio_test::block_on(async {
    /// assert_eq!(connection.cleanup.trigger().await, "closed db");
    /// # });
    /// ```
    #[inline]
    pub fn new(spawner: Spawner, action: A) -> Self {
        Self { spawner, action }
    }
}

impl<Spawner, A> Debug for Spawn<Spawner, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spawn").finish_non_exhaustive()
    }
}

impl<Context, Spawner, A, Task: IntoFuture> Action<Context> for Spawn<Spawner, A>
where
    A: Action<Context, Output = Task>,
    Spawner: TaskSpawner<BoxTask<Task::IntoFuture>>,
{
    type Output = DetachableTask<Spawner, BoxTask<Task::IntoFuture>>;

    #[inline]
    fn fire(self, context: Context) -> Self::Output {
        ContextGuard::assemble(context, self).trigger()
    }

    #[inline]
    fn consume(self, context: Own<'_, Context>) -> Self::Output {
        DetachableTask::assemble(
            self.spawner,
            Pinned::make(|| self.action.consume(context).into_future()),
        )
    }
}

/// Like [`Spawn`], but wraps what the action returns as it is, without allocating.
///
/// The action decides what the spawner is handed: a value that is not a future at all, a future
/// that does not need a box, or one in a box of your own. The latter can turn into any trait
/// object:
///
/// ```rust
/// use guarden::guard::ContextGuard;
/// use guarden::guard::action::Detach;
///
/// trait Job {
///     fn run(self: Box<Self>) -> String;
/// }
///
/// struct Close(&'static str);
///
/// impl Job for Close {
///     fn run(self: Box<Self>) -> String {
///         format!("closed {}", self.0)
///     }
/// }
///
/// let mut queue: Vec<Box<dyn Job>> = Vec::new();
/// let spawner = |job: Box<Close>| queue.push(job);
/// drop(ContextGuard::assemble(
///     "db",
///     Detach::new(spawner, |name| Box::new(Close(name))),
/// ));
///
/// assert_eq!(queue.remove(0).run(), "closed db");
/// ```
///
/// If the result is a future and [`Unpin`], as every `Pin<Box<_>>` is, the task that
/// [`trigger`](crate::guard::ContextGuard::trigger) returns can be awaited.
pub struct Detach<Spawner, A> {
    /// Receives the task if it is detached.
    pub spawner: Spawner,
    /// Makes the task out of the context.
    pub action: A,
}

impl<Spawner, A> Detach<Spawner, A> {
    /// Wraps `action`, whose result goes to `spawner` when it is detached.
    #[inline]
    pub fn new(spawner: Spawner, action: A) -> Self {
        Self { spawner, action }
    }
}

impl<Spawner, A> Debug for Detach<Spawner, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Detach").finish_non_exhaustive()
    }
}

impl<Context, Spawner, A, Task> Action<Context> for Detach<Spawner, A>
where
    A: Action<Context, Output = Task>,
    Spawner: TaskSpawner<Task>,
{
    type Output = DetachableTask<Spawner, Task>;

    #[inline]
    fn fire(self, context: Context) -> Self::Output {
        ContextGuard::assemble(context, self).trigger()
    }

    #[inline]
    fn consume(self, context: Own<'_, Context>) -> Self::Output {
        DetachableTask::assemble(self.spawner, self.action.consume(context))
    }
}

/// Finds the action for a closure by what the closure returns, for
/// [`ContextGuard::new`](crate::guard::ContextGuard::new).
///
/// If it returns `()`, the action is the closure itself. If it returns something to `.await`, the
/// action is a [`Spawn`] with the default spawner. Nobody has to name the `Mode`: rustc takes the
/// one whose implementation fits.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "cannot infer whether this guard is sync or async",
    label = "the body must evaluate to `()`, or to a `Future` or something else to `.await`",
    note = "to discard the value of the body, end it with `;`",
    note = "to return the value from `trigger()`, or if the body never returns, use a `sync` block or `ContextGuard::sync`"
)]
#[cfg_attr(
    not(feature = "tokio"),
    diagnostic::on_unimplemented(
        note = "without the feature `tokio`, an async guard needs a spawner: use the option `spawner(...)` or `ContextGuard::with_spawner`"
    )
)]
pub trait Infer<Mode, Context> {
    /// The action that the guard gets.
    type Action: Action<Context>;
    /// Turns the closure into the action.
    fn infer(self) -> Self::Action;
}

impl<Context, F> Infer<mode::Sync, Context> for F
where
    F: FnOnce(Context),
{
    type Action = F;

    #[inline]
    fn infer(self) -> Self::Action {
        self
    }
}

#[cfg(feature = "tokio")]
impl<Context, F, Task: IntoFuture> Infer<mode::Async, Context> for F
where
    F: FnOnce(Context) -> Task,
    DefaultSpawner: TaskSpawner<BoxTask<Task::IntoFuture>>,
{
    type Action = Spawn<DefaultSpawner, F>;

    #[inline]
    fn infer(self) -> Self::Action {
        Spawn::new(DefaultSpawner::default(), self)
    }
}

#[cfg(not(feature = "tokio"))]
mod private {
    /// Nothing implements this, so an async guard has to name its spawner:
    ///
    /// ```compile_fail,E0277
    /// guarden::guard!(async {});
    /// ```
    pub trait Never {}
}

// Without a default spawner, no guard is inferred to be async, so this impl never applies. But if
// the sync one were alone, rustc would choose it for a body that always diverges, and the same
// code would stop compiling as soon as another crate enables `tokio`.
#[cfg(not(feature = "tokio"))]
impl<Context, F, Task: private::Never> Infer<mode::Async, Context> for F
where
    F: FnOnce(Context) -> Task,
{
    type Action = F;

    #[inline]
    fn infer(self) -> Self::Action {
        self
    }
}
