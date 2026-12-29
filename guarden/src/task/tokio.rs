//! Hands detached tasks to [Tokio](https://tokio.rs).

use super::{BoxTask, DefaultSpawner, DetachableTask, TaskSpawner};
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

/// Creates a task with [`DefaultSpawner`]. Awaiting it polls inline.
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
