//! Tasks, which are polled inline and go to a spawner if they are dropped before they finish.

pub mod pinned;

use crate::guard::ContextGuard;
use crate::guard::action::Action;
use alloc::boxed::Box;
use core::fmt::{self, Debug};
use core::pin::Pin;
use core::task::{Context, Poll};
use futures_core::future::FusedFuture;
use pinned::Pinned;

/// A pinned, heap-allocated task, as guards hand it to their spawner.
///
/// **Why Box?** Heap allocation is required because if the task detaches,
/// it outlives the current stack frame. `Pin<Box<_>>` ensures its memory address
/// remains completely stable during and after the transfer.
///
/// It is a real `Pin<Box<_>>`, so it turns into a trait object without another allocation, for
/// example into a `Pin<Box<dyn Future<Output = ()> + Send>>`. What is inside of the box, however,
/// is [`Pinned`] instead of the task itself, because the task of a
/// [boxed guard](crate::guard::boxed) shares its memory with other things. [`Pinned::pin`] creates
/// such a task, and [`Pinned::take`] takes it out again.
pub type BoxTask<Task> = Pin<Box<Pinned<Task>>>;

// region DetachableTask

/// What a task needs until it has finished.
struct DetachableTaskContext<Spawner, Task> {
    task: Task,
    spawner: Spawner,
}

struct DetachableTaskGuard;

impl<Spawner: TaskSpawner<Task>, Task> Action<Option<DetachableTaskContext<Spawner, Task>>>
    for DetachableTaskGuard
{
    type Output = ();

    #[inline]
    fn fire(self, context: Option<DetachableTaskContext<Spawner, Task>>) {
        if let Some(DetachableTaskContext { task, spawner }) = context {
            spawner.accept(task);
        }
    }
}

/// A task wrapper that polls inline and hands unfinished work to its configured
/// spawner when dropped.
///
/// If the outer future is dropped (e.g., due to a timeout or a `select!` branch
/// losing), the unfinished task is handed to the configured [`TaskSpawner`].
/// Completion depends on that spawner's policy and its executor remaining available.
///
/// With the `tokio` feature, [`From`] uses the `DefaultSpawner`, which hands the task to Tokio.
/// Use [`new`](Self::new) or [`assemble`](Self::assemble) to choose a spawner explicitly.
///
/// The task can also be polled by reference, for example as `&mut task` in `select!`,
/// and be awaited, [detached](Self::detach), or [reclaimed](Self::reclaim) afterwards.
///
/// `Task` is exactly what the spawner is handed. It is a [`BoxTask`] unless you choose something
/// else with [`assemble`](Self::assemble).
///
/// # Advantages over `tokio::spawn` + `.await JoinHandle`
///
/// 1. **Zero Initial Scheduling Overhead**: Prioritizes inline execution. If the task
///    completes before being interrupted, it entirely bypasses the runtime's scheduling queue,
///    eliminating queuing latency and context-switching CPU costs. Spawning is strictly a fallback.
///
/// 2. **Context Locality**: Before detachment, the task is polled directly by the caller's thread.
///    This implicitly preserves the current execution context, including thread-local storage (TLS),
///    which would otherwise be lost or require explicit propagation across task boundaries.
///
///    > **⚠️ WARNING on Detachment & Local State:**
///    > While the local state is preserved *during inline execution*, if the task yields (e.g. `await`)
///    > and is subsequently detached (via Drop), the remaining execution will be transferred to a
///    > newly spawned background task. At this point, **the caller's `task_local!` and TLS state
///    > will be silently lost**. Do not rely on implicit local state across `.await` points inside
///    > the guarded future.
#[must_use = "tasks do nothing unless awaited or polled; dropping this task invokes its configured spawner"]
pub struct DetachableTask<Spawner: TaskSpawner<Task>, Task> {
    /// `None` once the task has completed or panicked.
    guard: ContextGuard<Option<DetachableTaskContext<Spawner, Task>>, DetachableTaskGuard>,
}

// The task is only polled if it is `Unpin`, and the spawner is only ever moved out by value.
// Neither depends on this struct staying in place.
impl<Spawner: TaskSpawner<Task>, Task> Unpin for DetachableTask<Spawner, Task> {}

impl<Spawner: TaskSpawner<Task>, Task> Debug for DetachableTask<Spawner, Task> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DetachableTask").finish_non_exhaustive()
    }
}

impl<Spawner: TaskSpawner<BoxTask<Task>>, Task> DetachableTask<Spawner, BoxTask<Task>> {
    /// Creates a detachable task with an explicit spawner, with or without Tokio.
    ///
    /// The task starts in inline polling mode and only moves to `spawner`
    /// when detached (explicitly or by drop before completion).
    ///
    /// With the `()` spawner, detachment drops the task without scheduling it.
    pub fn new(spawner: Spawner, task: Task) -> Self {
        Self::assemble(spawner, Pinned::pin(task))
    }
}

impl<Spawner: TaskSpawner<Task>, Task> DetachableTask<Spawner, Task> {
    /// Creates a detachable task from anything that the spawner accepts.
    ///
    /// Unlike [`new`](Self::new), this does **not** allocate, and hands `task` to the spawner
    /// as it is. Awaiting it requires a future that is [`Unpin`], because it may still move after
    /// it has been polled. That is the case for futures in a `Pin<Box<_>>`, and for some others,
    /// such as the receivers of channels.
    pub fn assemble(spawner: Spawner, task: Task) -> Self {
        DetachableTask {
            guard: ContextGuard::assemble(
                Some(DetachableTaskContext { task, spawner }),
                DetachableTaskGuard,
            ),
        }
    }

    /// Forces detachment immediately.
    ///
    /// If the inner task has not completed yet, it is handed to the configured
    /// [`TaskSpawner`].
    #[inline]
    pub fn detach(self) {
        self.guard.trigger()
    }

    /// Cancels detachment and returns the task back to the caller.
    ///
    /// This is useful when you need to move execution ownership elsewhere
    /// manually. Returns `None` if the task has already completed.
    #[inline]
    pub fn reclaim(self) -> Option<Task> {
        self.guard.defuse().map(|context| context.task)
    }
}

/// Handles a detached task produced by [`DetachableTask`].
///
/// Implement this trait to integrate with a runtime or custom executor.
///
/// Nothing is returned, because nobody waits for a detached task. To preserve execution,
/// transfer the task to an executor or queue that retains it. If you need a handle for it,
/// spawn the [reclaimed](DetachableTask::reclaim) task yourself.
///
/// Functions and closures that take the task are spawners as well, and what they return is
/// dropped. That is fine for Tokio's `JoinHandle`, but a handle that cancels its task on drop
/// has to be detached first, as in `|task| smol::spawn(task).detach()`.
///
/// A spawner of your own does not have to know how a task is stored:
///
/// ```rust
/// use guarden::guard;
/// use guarden::task::TaskSpawner;
/// use std::thread;
///
/// struct Thread;
///
/// impl<Task: Future + Send + 'static> TaskSpawner<Task> for Thread {
///     fn accept(self, task: Task) {
///         thread::spawn(|| {
///             # let block_on = tokio_test::block_on::<Task>;
///             block_on(task);
///         });
///     }
/// }
///
/// drop(guard!(spawner(Thread) => async move { println!("closed") }));
/// ```
///
/// But if it puts tasks into boxes anyway, it can take them as `Pin<Box<_>>`. This is the form that
/// guards hand over, and it turns into a trait object without another allocation:
///
/// ```rust
/// use guarden::guard;
/// use guarden::task::TaskSpawner;
/// use std::pin::Pin;
/// use std::sync::mpsc::{Sender, channel};
///
/// struct Queue(Sender<Pin<Box<dyn Future<Output = ()> + Send>>>);
///
/// impl<Task: Future<Output = ()> + Send + 'static> TaskSpawner<Pin<Box<Task>>> for Queue {
///     fn accept(self, task: Pin<Box<Task>>) {
///         self.0.send(task).ok();
///     }
/// }
///
/// let (tx, rx) = channel();
/// drop(guard!(spawner(Queue(tx)) => async move { println!("closed") }));
/// # tokio_test::block_on(async {
/// for task in rx {
///     task.await;
/// }
/// # });
/// ```
pub trait TaskSpawner<Task> {
    /// Consumes `self` and handles `task` according to the spawner's policy.
    fn accept(self, task: Task);
}

impl<F, Output, Task> TaskSpawner<Task> for F
where
    F: FnOnce(Task) -> Output,
{
    #[inline]
    fn accept(self, task: Task) {
        self(task);
    }
}

/// Drops the task, without polling or scheduling it.
impl<Task> TaskSpawner<Task> for () {
    #[inline]
    fn accept(self, task: Task) {
        drop(task);
    }
}

/// Hands detached tasks to [Tokio](https://tokio.rs).
#[cfg(feature = "tokio")]
pub mod tokio {
    use super::TaskSpawner;
    use tokio::runtime::Handle;

    /// Spawns detached tasks onto the runtime of the handle, whatever the current one is.
    ///
    /// ```rust
    /// use guarden::guard;
    /// # use tokio::sync::oneshot;
    ///
    /// let runtime = tokio::runtime::Runtime::new().unwrap();
    /// let handle = runtime.handle().clone();
    /// let (tx, rx) = oneshot::channel();
    ///
    /// // This code runs outside of the runtime.
    /// drop(guard!(spawner(handle) => [tx] async move { tx.send("closed") }));
    /// assert_eq!(rx.blocking_recv(), Ok("closed"));
    /// ```
    impl<Task> TaskSpawner<Task> for Handle
    where
        Task: Future + Send + 'static,
        Task::Output: Send + 'static,
    {
        #[inline]
        fn accept(self, task: Task) {
            self.spawn(task);
        }
    }

    /// Tokio-backed spawner that spawns detached tasks onto the current Tokio runtime. For any
    /// other runtime, use its [`Handle`] as the spawner.
    ///
    /// If a handle was captured when the spawner was constructed, that handle is used.
    /// Otherwise, it falls back to [`tokio::spawn`] at detachment time.
    /// Detaching a task outside a Tokio runtime will panic only if no handle
    /// was captured and the current thread has no active Tokio runtime.
    ///
    /// Capturing the handle costs a little for each guard or task, even if it is never detached:
    /// it changes a counter that all threads of the runtime share. If yours are always dropped
    /// inside of the runtime, use [`tokio::spawn`] as the spawner instead. It looks for the
    /// runtime only when there is a task to detach, and panics if there is none.
    ///
    /// ```rust
    /// use guarden::guard;
    /// # use tokio::sync::oneshot;
    ///
    /// # tokio_test::block_on(async {
    /// let (tx, rx) = oneshot::channel();
    /// drop(guard!(spawner(tokio::spawn) => [tx] async move { tx.send("closed") }));
    /// assert_eq!(rx.await, Ok("closed"));
    /// # });
    /// ```
    #[derive(Debug, Clone)]
    pub struct TokioHandle {
        handle: Option<Handle>,
    }

    impl Default for TokioHandle {
        #[inline]
        fn default() -> Self {
            Self {
                handle: Handle::try_current().ok(),
            }
        }
    }

    impl<Task> TaskSpawner<Task> for TokioHandle
    where
        Task: Future + Send + 'static,
        Task::Output: Send + 'static,
    {
        #[inline]
        fn accept(self, task: Task) {
            match self.handle {
                Some(handle) => handle.accept(task),
                None => drop(tokio::spawn(task)),
            }
        }
    }
}

/// The spawner of async guards and tasks that do not name one: it spawns detached tasks on the
/// current runtime. Without Tokio, there is no default.
#[cfg(feature = "tokio")]
pub type DefaultSpawner = tokio::TokioHandle;

/// Creates a task with [`DefaultSpawner`]. Awaiting it polls inline.
#[cfg(feature = "tokio")]
impl<Task> From<Task> for DetachableTask<DefaultSpawner, BoxTask<Task::IntoFuture>>
where
    Task: IntoFuture,
    Task::IntoFuture: Send + 'static,
    <Task::IntoFuture as Future>::Output: Send + 'static,
{
    #[inline]
    fn from(value: Task) -> Self {
        DetachableTask::new(DefaultSpawner::default(), value.into_future())
    }
}

impl<Spawner: TaskSpawner<Task>, Task: Future + Unpin> Future for DetachableTask<Spawner, Task> {
    type Output = Task::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // Unless the task is pending, it has to go. A panicking `poll()`, too, must not leave a
        // potentially inconsistent future behind.
        let mut context = ContextGuard::sync(&mut *self.guard, |context| *context = None);
        let task = &mut context.as_mut().expect("task polled after completion").task;
        let poll = Pin::new(task).poll(cx);
        if poll.is_pending() {
            context.defuse();
        }
        poll
    }
}

impl<Spawner: TaskSpawner<Task>, Task: Future + Unpin> FusedFuture
    for DetachableTask<Spawner, Task>
{
    #[inline]
    fn is_terminated(&self) -> bool {
        self.guard.is_none()
    }
}

// endregion

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use super::DetachableTask;
    use alloc::rc::Rc;
    use alloc::sync::Arc;
    use core::cell::Cell;
    use core::pin::Pin;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use core::task::{Context, Poll};
    use core::time::Duration;
    use futures_core::future::FusedFuture;
    use tokio::sync::{mpsc, oneshot};

    #[tokio::test]
    async fn spawn_when_dropped() {
        let spawned = Arc::new(AtomicBool::new(false));
        {
            let spawned = spawned.clone();
            let _task = DetachableTask::from(async move {
                spawned.store(true, Ordering::SeqCst);
            });
        }

        tokio::time::timeout(Duration::from_secs(1), async {
            while !spawned.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("task should be spawned on drop");
    }

    #[tokio::test]
    async fn spawn_when_dropped_from_external_thread() {
        let spawned = Arc::new(AtomicBool::new(false));
        let task = {
            let spawned = spawned.clone();
            DetachableTask::from(async move {
                spawned.store(true, Ordering::SeqCst);
            })
        };

        let spawned_clone = spawned.clone();
        let handle = std::thread::spawn(move || {
            drop(task);
        });
        handle.join().expect("thread join should succeed");

        tokio::time::timeout(Duration::from_secs(1), async {
            while !spawned_clone.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("task should be spawned on drop from thread without runtime context");
    }

    #[test]
    fn guards_can_be_dropped_outside_of_the_runtime_they_were_made_in() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (value_tx, mut value_rx) = mpsc::unbounded_channel();
        let guard = |value: u32| {
            let _context = runtime.enter();
            crate::guard!([value_tx = value_tx.clone()] async move { value_tx.send(value) })
        };
        let (plain, boxed, local) = (guard(1), guard(2).boxed(), guard(3).boxed_local());
        assert!(tokio::runtime::Handle::try_current().is_err());

        drop(plain);
        assert_eq!(value_rx.blocking_recv(), Some(1));
        drop(boxed);
        assert_eq!(value_rx.blocking_recv(), Some(2));
        drop(local);
        assert_eq!(value_rx.blocking_recv(), Some(3));
    }

    #[test]
    fn tasks_made_outside_of_a_runtime_detach_into_the_current_one() {
        let (value_tx, value_rx) = oneshot::channel();
        let task = DetachableTask::from(async move { value_tx.send(42) });

        let value = tokio_test::block_on(async {
            task.detach();
            value_rx.await
        });
        assert_eq!(value, Ok(42));
    }

    #[test]
    fn tokio_handles_spawn_on_their_own_runtime() {
        // It must not hide `Handle::spawn` below.
        #[allow(unused_imports)]
        use crate::task::TaskSpawner;
        use tokio::runtime::{Builder, Handle};

        let other = Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap();
        let handle = other.handle().clone();
        let (id_tx, id_rx) = oneshot::channel();
        let guard = crate::guard!(spawner(handle.clone()) => [id_tx] async move {
            id_tx.send(Handle::current().id())
        })
        .boxed();

        let ids = tokio_test::block_on(async {
            drop(guard);
            let id = handle.spawn(async { Handle::current().id() });
            (id_rx.await.unwrap(), id.await.unwrap())
        });
        assert_eq!(ids, (other.handle().id(), other.handle().id()));
    }

    #[tokio::test]
    async fn await_completed_task_does_not_detach() {
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let result = {
            let spawn_count = spawn_count.clone();
            DetachableTask::new(
                move |_| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                },
                async { 7usize },
            )
            .await
        };

        assert_eq!(result, 7);
        assert_eq!(spawn_count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn drop_without_await_and_runs_once() {
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = oneshot::channel();

        {
            let spawn_count = spawn_count.clone();
            let _task = DetachableTask::new(
                move |f| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let result = f.await;
                        let _ = done_tx.send(result);
                    });
                },
                async { 42usize },
            );
        }

        let detached_result = tokio::time::timeout(Duration::from_secs(1), done_rx)
            .await
            .expect("detached task should finish")
            .expect("detached task should send result");

        assert_eq!(detached_result, 42);
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn drop_after_await_still_detaches() {
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let (value_tx, mut value_rx) = mpsc::channel(4);
        let (done_tx, done_rx) = oneshot::channel();

        let handle = {
            let future = async move {
                let mut sum = 0;
                while let Some(value) = value_rx.recv().await {
                    sum += value;
                }
                sum
            };

            let spawn_count = spawn_count.clone();
            let task = DetachableTask::new(
                move |f| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let result = f.await;
                        let _ = done_tx.send(result);
                    });
                },
                future,
            );

            tokio::spawn(task)
        };

        value_tx
            .send(10)
            .await
            .expect("value receiver should still exist");
        handle.abort();
        value_tx
            .send(11)
            .await
            .expect("value receiver should still exist");
        drop(value_tx);

        let detached_result = tokio::time::timeout(Duration::from_secs(1), done_rx)
            .await
            .expect("detached polled task should finish")
            .expect("detached polled task should send result");

        assert_eq!(detached_result, 21);
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn detach_spawns_the_task_unless_it_is_finished() {
        let (value_tx, value_rx) = oneshot::channel::<usize>();
        let (done_tx, done_rx) = oneshot::channel();
        let future = async move {
            let value = value_rx.await.expect("value sender should still exist");
            let _ = done_tx.send(value + 1);
        };

        // The `JoinHandle` that `tokio::spawn` returns is dropped.
        DetachableTask::new(tokio::spawn, future).detach();
        value_tx
            .send(41)
            .expect("detached task should own the receiver");
        assert_eq!(done_rx.await, Ok(42));

        let mut task = DetachableTask::new(|_| panic!("nothing is left to spawn"), async { 7 });
        assert_eq!((&mut task).await, 7);
        task.detach();
    }

    #[tokio::test]
    async fn tasks_that_are_not_send_can_be_spawned_locally() {
        let done = Rc::new(Cell::new(false));
        let task = {
            let done = done.clone();
            DetachableTask::new(tokio::task::spawn_local, async move {
                tokio::task::yield_now().await;
                done.set(true);
            })
        };

        let local = tokio::task::LocalSet::new();
        local.run_until(async { task.detach() }).await;
        // Completes once all tasks of the `LocalSet` have.
        local.await;
        assert!(done.get());
    }

    #[tokio::test]
    async fn poll_by_reference_then_reclaim() {
        let (value_tx, value_rx) = oneshot::channel();
        let mut task = DetachableTask::from(async move { value_rx.await.unwrap() });

        tokio::select! {
            biased;
            _ = &mut task => unreachable!("no value was sent yet"),
            _ = async {} => {}
        }

        let task = task.reclaim().expect("task is still pending");
        value_tx.send(7).expect("task still owns the receiver");
        assert_eq!(task.await, 7);

        let mut task = DetachableTask::from(async { 7 });
        assert_eq!((&mut task).await, 7);
        assert!(task.reclaim().is_none());
    }

    #[tokio::test]
    async fn tasks_are_terminated_once_they_are_finished() {
        let mut task = DetachableTask::from(async { 7 });
        assert!(!task.is_terminated());
        assert_eq!((&mut task).await, 7);
        assert!(task.is_terminated());
    }

    #[tokio::test]
    async fn panic_during_inline_poll_does_not_detach_on_drop() {
        struct PanicOnPollFuture {
            poll_count: Arc<AtomicUsize>,
        }

        impl Future for PanicOnPollFuture {
            type Output = ();

            fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
                self.poll_count.fetch_add(1, Ordering::SeqCst);
                panic!("panic during inline poll")
            }
        }

        let poll_count = Arc::new(AtomicUsize::new(0));
        let detach_count = Arc::new(AtomicUsize::new(0));

        let task = {
            let detach_count = detach_count.clone();
            DetachableTask::new(
                move |_| {
                    detach_count.fetch_add(1, Ordering::SeqCst);
                },
                PanicOnPollFuture {
                    poll_count: poll_count.clone(),
                },
            )
        };

        let err = tokio::spawn(task)
            .await
            .expect_err("inline poll panic should propagate");

        assert!(err.is_panic());
        assert_eq!(poll_count.load(Ordering::SeqCst), 1);
        assert_eq!(detach_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    #[should_panic(expected = "task polled after completion")]
    fn double_poll_panics() {
        let task = crate::guard!([val = 1] async move { val }).trigger();
        let mut task = tokio_test::task::spawn(task);
        assert_eq!(task.poll(), Poll::Ready(1));
        let _ = task.poll();
    }

    #[test]
    fn custom_spawner() {
        #[derive(Clone)]
        struct MockSpawner(Arc<AtomicUsize>);
        impl<T> crate::task::TaskSpawner<T> for MockSpawner {
            fn accept(self, _task: T) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let spawner = MockSpawner(spawn_count.clone());

        {
            // We use with_spawner to test custom spawning
            let _guard =
                crate::guard::ContextGuard::with_spawner((), spawner, |_: ()| async move {});
        } // guard drops here and spawns

        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    }
}
