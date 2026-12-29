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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicBool, Ordering};
    use core::time::Duration;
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

        std::thread::spawn(move || drop(task))
            .join()
            .expect("thread join should succeed");

        tokio::time::timeout(Duration::from_secs(1), async {
            while !spawned.load(Ordering::SeqCst) {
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
            guard!([value_tx = value_tx.clone()] async move { value_tx.send(value) })
        };
        let (plain, boxed, local) = (guard(1), guard(2).boxed(), guard(3).boxed_local());
        assert!(Handle::try_current().is_err());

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
        let other = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap();
        let handle = other.handle().clone();
        let (id_tx, id_rx) = oneshot::channel();
        let guard = guard!(spawner(handle.clone()) => [id_tx] async move {
            id_tx.send(Handle::current().id())
        })
        .boxed();

        let ids = tokio_test::block_on(async {
            drop(guard);
            // `TaskSpawner` is in scope as well, and must not hide this method.
            let id = handle.spawn(async { Handle::current().id() });
            (id_rx.await.unwrap(), id.await.unwrap())
        });
        assert_eq!(ids, (other.handle().id(), other.handle().id()));
    }
}
