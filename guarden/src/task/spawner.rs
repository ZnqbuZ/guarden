//! Spawners, which decide what happens to a detached task.

#[cfg(feature = "tokio")]
use super::tokio::TokioHandle;

/// Handles a detached task produced by [`DetachableTask`](super::DetachableTask).
///
/// Implement this trait to integrate with a runtime or custom executor.
///
/// Nothing is returned, because nobody waits for a detached task. To preserve execution,
/// transfer the task to an executor or queue that retains it. If you need a handle for it,
/// spawn the [reclaimed](super::DetachableTask::reclaim) task yourself.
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

/// The spawner of async guards and tasks that do not name one: it spawns detached tasks on the
/// current runtime. Without Tokio, there is no default.
#[cfg(feature = "tokio")]
pub type DefaultSpawner = TokioHandle;
