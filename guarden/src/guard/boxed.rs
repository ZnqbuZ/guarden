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
//! returns the result of a sync body, and a task for an async one. Code that takes guards of
//! either mode can use [`BoxGuard`], whose last parameter is what `trigger` returns. The spawner
//! of an async guard is handed the same task as before, a [`BoxTask`].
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
use crate::guard::action::{Action, Detach, Exclusive, Spawn};
use crate::memory::{self, Own};
use crate::task::pinned::{Even, Pinned};
use crate::task::{BoxTask, DetachableTask, TaskSpawner};
use alloc::boxed::Box;
use core::fmt::{self, Debug};
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, MaybeUninit, offset_of};
use core::pin::Pin;
use core::ptr;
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
    /// With Tokio, for example, a task that is not `Send` can go to a `LocalSet`:
    ///
    /// ```rust
    /// # #[cfg(feature = "tokio")]
    /// # {
    /// use guarden::guard;
    /// use guarden::guard::boxed::LocalBoxAsyncGuard;
    /// # use std::{cell::Cell, rc::Rc};
    /// use tokio::task::spawn_local;
    /// # use tokio::task::{LocalSet, yield_now};
    ///
    /// struct Session {
    ///     cleanup: LocalBoxAsyncGuard<'static, Rc<Cell<bool>>>,
    /// }
    ///
    /// # tokio_test::block_on(LocalSet::new().run_until(async {
    /// let closed = Rc::new(Cell::new(false));
    /// let cleanup = guard!(spawner(spawn_local) => [closed = closed.clone()] async move {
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

/// An action that is handed the box it is in when it runs, and not only itself like an [`Action`].
///
/// All closures implement this trait. Implement it for a type of your own to use that in a boxed
/// guard, with [`BoxAction::new`]. The action can use the memory of its box again, for example for
/// what it returns:
///
/// ```rust
/// use guarden::guard::ContextGuard;
/// use guarden::guard::boxed::{BoxAction, BoxedAction};
///
/// struct Tally(u32);
///
/// impl BoxedAction<u32, Box<Tally>> for Tally {
///     fn fire(mut self: Box<Self>, n: u32) -> Box<Tally> {
///         self.0 += n;
///         self
///     }
/// }
///
/// let guard = ContextGuard::assemble(2, BoxAction::new(Tally(40)));
/// assert_eq!(guard.trigger().0, 42);
/// ```
pub trait BoxedAction<Context, Output> {
    /// Executes the action using the provided context, like [`Action::fire`].
    fn fire(self: Box<Self>, context: Context) -> Output;
}

/// What boxed guards have in their box: an action that is handed a context that is still in its
/// guard, like [`Action::consume`].
trait Erased<Context, Output> {
    fn consume(self: Box<Self>, context: Own<'_, Context>) -> Output;
}

/// A [`BoxedAction`], which is handed the context by value.
#[repr(transparent)]
struct Custom<A>(A);

impl<Context, Output, A: BoxedAction<Context, Output>> Erased<Context, Output> for Custom<A> {
    #[inline]
    fn consume(self: Box<Self>, context: Own<'_, Context>) -> Output {
        // SAFETY: both have the same layout.
        unsafe { Box::from_raw(Box::into_raw(self).cast::<A>()) }.fire(context.take())
    }
}

/// A boxed, type-erased action.
pub struct BoxAction<'a, Context, Output>(Exclusive<Box<dyn Erased<Context, Output> + Send + 'a>>);

impl<'a, Context, Output> BoxAction<'a, Context, Output> {
    /// Boxes a closure or another [`BoxedAction`].
    #[inline]
    pub fn new(action: impl BoxedAction<Context, Output> + Send + 'a) -> Self {
        Self(Exclusive::new(memory::store(|| Custom(action))))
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
        ContextGuard::assemble(context, self).trigger()
    }

    #[inline]
    fn consume(self, context: Own<'_, Context>) -> Self::Output {
        self.0.take().consume(context)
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

/// Calls a closure where it is. As an `impl FnOnce`, it would be copied to the stack first.
///
/// All closures share this function. If each of them had a call of its own, the compiler might not
/// inline what is behind it, which would copy the context once more.
#[inline]
fn call<Context, Output>(
    this: Box<dyn FnOnce(Context) -> Output + '_>,
    context: Context,
) -> Output {
    this(context)
}

impl<Context, F, Output> BoxedAction<Context, Output> for F
where
    F: FnOnce(Context) -> Output,
{
    #[inline]
    fn fire(self: Box<Self>, context: Context) -> Output {
        // Moving a closure that fits into registers is free, and calls it directly.
        if size_of::<Self>() <= 2 * size_of::<usize>() {
            (*self)(context)
        } else {
            call(self, context)
        }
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
    /// Hands the task to the spawner that it comes with.
    fn spawn(self: Pin<Box<Self>>);
}

/// A value with something in front of it.
#[repr(C)]
struct Behind<Head, T> {
    head: Head,
    value: T,
}

/// A spawner. Once it is gone, there is room for the function that [`Pinned::share`] puts in front
/// of the task.
#[repr(C)]
union Head<Spawner> {
    _spawner: ManuallyDrop<Spawner>,
    _free: MaybeUninit<fn()>,
}

/// As much memory as a boxed [`Spawn`] needs, before and after it fires.
#[repr(C)]
union Memory<Spawner, A, Task> {
    _armed: ManuallyDrop<Behind<Spawner, A>>,
    _fired: ManuallyDrop<Behind<Head<Spawner>, Even<Task>>>,
}

/// A spawner and a value in the memory of a boxed [`Spawn`]. The value is first the action, and
/// later the task.
#[repr(transparent)]
struct Block<T, Spawner, A, Task> {
    memory: MaybeUninit<Memory<Spawner, A, Task>>,
    value: PhantomData<T>,
}

type ArmedSpawn<Spawner, A, Task> = Block<A, Spawner, A, Task>;
type FiredSpawn<Spawner, A, Task> = Block<Even<Task>, Spawner, A, Task>;

impl<T, Spawner, A, Task> Block<T, Spawner, A, Task> {
    /// Where the value is: behind a [`Head`], which there always is enough room for if it is a task,
    /// or right behind the spawner. Most tasks contain what their action has captured. If both are
    /// in the same place, nothing has to move.
    const VALUE: usize = {
        let place = {
            // The compiler sorts what is in a task by alignment. The state of the task is a single
            // byte, so it comes last, unless the action has only captured bytes. These leave room
            // for it in front.
            let state = (align_of::<T>() == 1 && size_of::<T>() < size_of::<Task>()) as usize;
            offset_of!(Behind<Head<Spawner>, T>, value) + state
        };
        if place + size_of::<T>() <= size_of::<Self>() {
            place
        } else {
            offset_of!(Behind<Spawner, T>, value)
        }
    };

    #[inline]
    fn new(spawner: Spawner, value: T) -> Box<Self> {
        let this = Box::into_raw(memory::allocate::<Self>()).cast::<Self>();
        // SAFETY: this fills all that a block consists of.
        unsafe {
            this.cast::<Spawner>().write(spawner);
            Self::value(this).write(value);
            Box::from_raw(this)
        }
    }

    /// Returns where the value is.
    ///
    /// # Safety
    ///
    /// `this` must point to the memory of a block.
    #[inline]
    unsafe fn value(this: *mut Self) -> *mut T {
        const {
            assert!(Self::VALUE + size_of::<T>() <= size_of::<Self>());
            assert!(align_of::<T>() <= align_of::<Self>());
        }
        // SAFETY: the offset is within the block.
        unsafe { this.byte_add(Self::VALUE).cast() }
    }

    /// Replaces the value with what `next` makes of it, in the same box.
    #[inline]
    fn map<U>(self: Box<Self>, next: impl FnOnce(T) -> U) -> Box<Block<U, Spawner, A, Task>> {
        let this = Box::into_raw(self);
        // SAFETY: all blocks have the same layout, and the spawner is at the start. In between,
        // there is no value, so only the spawner is dropped if `next` panics.
        unsafe {
            let value = Self::value(this).read();
            let mut this = Box::from_raw(this.cast::<Block<(), Spawner, A, Task>>());
            memory::fill(
                Block::<U, Spawner, A, Task>::value((&raw mut *this).cast()),
                || next(value),
            );
            Box::from_raw(Box::into_raw(this).cast())
        }
    }
}

impl<T, Spawner, A, Task> Drop for Block<T, Spawner, A, Task> {
    #[inline]
    fn drop(&mut self) {
        let this = ptr::from_mut(self);
        // SAFETY: a block always has both, and nobody uses them after this.
        unsafe {
            // Drops the value even if the spawner panics.
            let _value = ContextGuard::sync(Self::value(this), |value| value.drop_in_place());
            this.cast::<Spawner>().drop_in_place();
        }
    }
}

impl<Spawner, A, Task> ArmedSpawn<Spawner, A, Task> {
    /// Replaces the action with the task it produces.
    fn ignite<Context>(
        self: Box<Self>,
        context: Own<'_, Context>,
    ) -> Pin<Box<FiredSpawn<Spawner, A, Task>>>
    where
        A: Action<Context, Output: IntoFuture<IntoFuture = Task>>,
    {
        Box::into_pin(self.map(|action| Even(action.consume(context).into_future())))
    }
}

impl<Spawner, A, Task> FiredSpawn<Spawner, A, Task> {
    /// Frees the block around a task.
    ///
    /// # Safety
    ///
    /// `task` must point into a block that nobody uses any more, and be allowed to access all of
    /// it.
    unsafe fn free(task: *mut Even<Task>) {
        // SAFETY: the caller guarantees that this is where the block starts.
        unsafe { memory::free(task.byte_sub(Self::VALUE).cast::<Self>()) }
    }
}

impl<Spawner, A, Task: Future> Future for FiredSpawn<Spawner, A, Task> {
    type Output = Task::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        // SAFETY: the task is structurally pinned: it is dropped in place, or handed over in place.
        unsafe { self.map_unchecked_mut(|this| &mut (*Self::value(this)).0) }.poll(cx)
    }
}

impl<Spawner, A, Task: Future> BoxedTask for FiredSpawn<Spawner, A, Task>
where
    Spawner: TaskSpawner<BoxTask<Task>>,
{
    fn spawn(self: Pin<Box<Self>>) {
        // SAFETY: the task stays pinned where it is, and now owns the block. The spawner has left
        // room in front of it.
        unsafe {
            let this = Box::into_raw(Pin::into_inner_unchecked(self));
            let spawner = this.cast::<Spawner>().read();
            spawner.accept(Pinned::share(Self::value(this), Self::free));
        }
    }
}

/// The spawner of a [`BoxDetachableTask`], which leaves it to the task to find the real one in its
/// box.
#[derive(Debug, Default, Clone, Copy)]
pub struct BoxSpawner;

impl<Task: ?Sized + BoxedTask> TaskSpawner<Pin<Box<Task>>> for BoxSpawner {
    #[inline]
    fn accept(self, task: Pin<Box<Task>>) {
        task.spawn()
    }
}

/// The task of a triggered [`BoxAsyncGuard`].
pub type BoxDetachableTask<'t, Output = ()> =
    DetachableTask<BoxSpawner, Pin<Box<dyn BoxedTask<Output = Output> + Send + 't>>>;

impl<'t, Context, Spawner, A, Task> Erased<Context, BoxDetachableTask<'t, Task::Output>>
    for ArmedSpawn<Spawner, A, Task>
where
    A: Action<Context, Output: IntoFuture<IntoFuture = Task>>,
    Task: Future,
    Spawner: TaskSpawner<BoxTask<Task>>,
    FiredSpawn<Spawner, A, Task>: Send + 't,
{
    fn consume(self: Box<Self>, context: Own<'_, Context>) -> BoxDetachableTask<'t, Task::Output> {
        DetachableTask::assemble(BoxSpawner, self.ignite(context))
    }
}

impl<'a, Context, Spawner, A, Task> From<Spawn<Spawner, A>>
    for BoxAction<'a, Context, BoxDetachableTask<'a, <Task::IntoFuture as Future>::Output>>
where
    A: Action<Context, Output = Task> + Send + 'a,
    Task: IntoFuture<IntoFuture: Send + 'a>,
    Spawner: TaskSpawner<BoxTask<Task::IntoFuture>> + Send + 'a,
{
    #[inline]
    fn from(Spawn { spawner, action }: Spawn<Spawner, A>) -> Self {
        Self(Exclusive::new(ArmedSpawn::new(spawner, action)))
    }
}

impl<'a, Context, Spawner, A, Task> From<Detach<Spawner, A>>
    for BoxAction<'a, Context, BoxDetachableTask<'a, Task::Output>>
where
    A: Action<Context, Output = Task> + Send + 'a,
    Task: Future + Unpin + Send + 'a,
    Spawner: TaskSpawner<Task> + Send + 'a,
{
    #[inline]
    fn from(Detach { spawner, action }: Detach<Spawner, A>) -> Self {
        // The spawner expects the task as it is, and gets it out of the box again.
        Spawn::new(|task| spawner.accept(Pinned::take(task)), action).into()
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
pub struct LocalBoxAction<'a, Context, Output>(Exclusive<Box<dyn Erased<Context, Output> + 'a>>);

impl<'a, Context, Output> LocalBoxAction<'a, Context, Output> {
    /// Boxes a closure or another [`BoxedAction`].
    #[inline]
    pub fn new(action: impl BoxedAction<Context, Output> + 'a) -> Self {
        Self(Exclusive::new(memory::store(|| Custom(action))))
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
        ContextGuard::assemble(context, self).trigger()
    }

    #[inline]
    fn consume(self, context: Own<'_, Context>) -> Self::Output {
        self.0.take().consume(context)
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
pub type LocalBoxDetachableTask<'t, Output = ()> =
    DetachableTask<BoxSpawner, Pin<Box<dyn BoxedTask<Output = Output> + 't>>>;

impl<'t, Context, Spawner, A, Task> Erased<Context, LocalBoxDetachableTask<'t, Task::Output>>
    for ArmedSpawn<Spawner, A, Task>
where
    A: Action<Context, Output: IntoFuture<IntoFuture = Task>>,
    Task: Future,
    Spawner: TaskSpawner<BoxTask<Task>>,
    FiredSpawn<Spawner, A, Task>: 't,
{
    fn consume(
        self: Box<Self>,
        context: Own<'_, Context>,
    ) -> LocalBoxDetachableTask<'t, Task::Output> {
        DetachableTask::assemble(BoxSpawner, self.ignite(context))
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
    Spawner: TaskSpawner<BoxTask<Task::IntoFuture>> + 'a,
{
    #[inline]
    fn from(Spawn { spawner, action }: Spawn<Spawner, A>) -> Self {
        Self(Exclusive::new(ArmedSpawn::new(spawner, action)))
    }
}

impl<'a, Context, Spawner, A, Task> From<Detach<Spawner, A>>
    for LocalBoxAction<'a, Context, LocalBoxDetachableTask<'a, Task::Output>>
where
    A: Action<Context, Output = Task> + 'a,
    Task: Future + Unpin + 'a,
    Spawner: TaskSpawner<Task> + 'a,
{
    #[inline]
    fn from(Detach { spawner, action }: Detach<Spawner, A>) -> Self {
        // The spawner expects the task as it is, and gets it out of the box again.
        Spawn::new(|task| spawner.accept(Pinned::take(task)), action).into()
    }
}

/// Adds another box, because the action now returns a task of another type.
impl<'a, 't, Context, Output> From<BoxAction<'a, Context, BoxDetachableTask<'t, Output>>>
    for LocalBoxAction<'a, Context, LocalBoxDetachableTask<'a, Output>>
where
    't: 'a,
    Context: 'a,
    Output: 'a,
{
    #[inline]
    fn from(action: BoxAction<'a, Context, BoxDetachableTask<'t, Output>>) -> Self {
        Self::new(|context| {
            LocalBoxDetachableTask::assemble(
                BoxSpawner,
                action
                    .fire(context)
                    .reclaim()
                    .expect("task has not finished"),
            )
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
            let _boxed = guard!([f = fired.clone()] sync {
                f.store(1, Ordering::SeqCst);
            })
            .boxed();
            assert_eq!(fired.load(Ordering::SeqCst), 0);
        } // Boxed guard dropped
        assert_eq!(fired.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sync_boxed_trigger() {
        let fired = Arc::new(AtomicUsize::new(0));
        let boxed = guard!([f = fired.clone()] sync {
            f.store(2, Ordering::SeqCst);
            42
        })
        .boxed();

        assert_eq!(boxed.trigger(), 42);
        assert_eq!(fired.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn sync_boxed_defuse() {
        let fired = Arc::new(AtomicUsize::new(0));
        let boxed = guard!([f = fired.clone(), _val = 100usize] sync {
            f.store(3, Ordering::SeqCst);
        })
        .boxed();

        let ctx = boxed.defuse();
        assert_eq!(fired.load(Ordering::SeqCst), 0); // Never executed
        assert_eq!(ctx.1, 100); // Context recovered
    }

    #[test]
    fn sync_boxed_deref_mut() {
        let mut boxed = guard!([a = 5usize, b = 10usize] sync {
            assert_eq!(a, 100);
            assert_eq!(b, 10);
        })
        .boxed();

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

    #[test]
    fn async_boxed_needs_no_more_memory_than_its_parts() {
        type Words<const N: usize> = [usize; N];

        /// Returns the size, and where the action and the task are, in words.
        fn measure<Spawner, A, Task>() -> [usize; 3] {
            [
                size_of::<ArmedSpawn<Spawner, A, Task>>(),
                ArmedSpawn::<Spawner, A, Task>::VALUE,
                FiredSpawn::<Spawner, A, Task>::VALUE,
            ]
            .map(|bytes| bytes / size_of::<usize>())
        }

        // The task contains what the action has captured, and takes its place.
        assert_eq!(measure::<Words<2>, Words<5>, Words<6>>(), [8, 2, 2]);
        assert_eq!(measure::<Words<1>, Words<5>, Words<6>>(), [7, 1, 1]);
        assert_eq!(measure::<(), Words<5>, Words<6>>(), [7, 1, 1]);
        assert_eq!(measure::<u8, Words<5>, Words<6>>(), [7, 1, 1]);

        // The action is larger, and would need more memory in the same place.
        assert_eq!(measure::<Words<2>, Words<6>, Words<1>>(), [8, 2, 2]);
        assert_eq!(measure::<(), Words<6>, Words<1>>(), [6, 0, 1]);

        // If there are only bytes, the state of the task is in front of them, unless it has none.
        type Bytes<const N: usize> = [u8; N];
        let task = FiredSpawn::<(), Bytes<5>, Bytes<6>>::VALUE;
        assert_eq!(ArmedSpawn::<(), Bytes<5>, Bytes<6>>::VALUE, task + 1);
        assert_eq!(ArmedSpawn::<(), Bytes<6>, Bytes<6>>::VALUE, task);
    }

    #[tokio::test]
    async fn async_boxed_drop() {
        let fired = Arc::new(AtomicUsize::new(0));
        {
            let _boxed = guard!([f = fired.clone()] async move {
                f.store(1, Ordering::SeqCst);
            })
            .boxed();
        } // Boxed guard dropped, spawning background task

        // Wait for the background task to finish
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fired.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn async_boxed_trigger() {
        let fired = Arc::new(AtomicUsize::new(0));
        let boxed = guard!([f = fired.clone()] async move {
            f.store(2, Ordering::SeqCst);
            42
        })
        .boxed();

        assert_eq!(boxed.trigger().await, 42); // boxed.trigger() returns a DetachableTask, which implements Future
        assert_eq!(fired.load(Ordering::SeqCst), 2);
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
        let inner: Pin<Box<dyn Future<Output = usize> + Send>> = Box::pin(async { 41 });
        let boxed = guard!([inner] async move { inner.await + 1 }).boxed();

        assert_eq!(boxed.trigger().await, 42);
    }

    #[tokio::test]
    async fn async_boxed_accepts_non_sync_closure() {
        let inner: Pin<Box<dyn Future<Output = usize> + Send>> = Box::pin(async { 41 });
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
        let boxed = guard!([f = fired.clone(), _val = 99usize] async move {
            f.store(3, Ordering::SeqCst);
        })
        .boxed();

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
        let mut boxed = guard!([f = fired.clone(), val = 0usize] async move {
            f.store(val, Ordering::SeqCst);
        })
        .boxed();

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
            guard!(spawner(tokio::task::spawn_local) => [sum = sum.clone(), n] async move {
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
