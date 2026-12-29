//! What is in a [`BoxTask`], the box that spawners are handed.
//!
//! Spawners need a `Box`, because no type of ours turns into a trait object such as
//! `Pin<Box<dyn Future>>` by itself. But a `Box<Task>` frees exactly the memory of a `Task`, and the
//! task of a boxed guard is part of a larger piece of memory. To hand it over as a `Box<Task>`, we
//! would have to allocate another box and move the task there.
//!
//! So a [`BoxTask`] is a box of a [`Pinned`], which has no size. A box of something without a size
//! has no memory that it could free, and it may have any address but null. We give it the address
//! of the task. This is how [`Pinned`] finds the task: it looks at its own address. When it is
//! dropped, it drops the task and frees the memory around it in the right way.

use super::BoxTask;
use crate::guard::ContextGuard;
use crate::memory;
use alloc::boxed::Box;
use core::fmt::{self, Debug};
use core::marker::{PhantomData, PhantomPinned};
use core::mem::{ManuallyDrop, offset_of};
use core::ops::Deref;
use core::pin::Pin;
use core::task::{Context, Poll};
use futures_core::future::FusedFuture;
use place::Place;

/// A task on the heap, which a [`BoxTask`] points to.
///
/// It is a future if the task is one, and dereferences to it. You hardly ever have to write this
/// type: code that takes a `Pin<Box<Task>>` for any `Task` takes a [`BoxTask`] as well, and a
/// [`BoxTask`] turns into a `Pin<Box<dyn Future<Output = _>>>` where one is expected.
///
/// For a trait of your own, that works after `impl<T: Job> Job for Pinned<T>`, or if the guard
/// hands over a box of yours with [`Detach`](crate::guard::action::Detach).
///
/// Its size says nothing about the size of the task.
pub struct Pinned<Task> {
    place: Place,
    task: PhantomData<Task>,
    // The address has a meaning, so safe code must not be able to move this.
    _pinned: PhantomPinned,
}

/// Set in the address of a task that is [`Shared`].
const SHARED: usize = 1;

/// A task at an even address, which leaves room for [`SHARED`].
#[repr(C, align(2))]
pub(crate) struct Even<Task>(pub Task);

/// A task that is not alone in its memory, with the function that frees all of it.
#[repr(C)]
pub(crate) struct Shared<Task> {
    free: unsafe fn(*mut Even<Task>),
    pub task: Even<Task>,
}

impl<Task> Pinned<Task> {
    /// Moves `task` to the heap.
    #[inline]
    pub fn pin(task: Task) -> BoxTask<Task> {
        Self::make(|| task)
    }

    /// Moves what `task` returns to the heap, where the memory is waiting for it.
    #[inline]
    pub(crate) fn make(task: impl FnOnce() -> Task) -> BoxTask<Task> {
        let task = Box::into_raw(memory::store(|| Even(task())));
        // SAFETY: the box is ours, and even.
        unsafe { Place::at(task.cast()) }
    }

    /// Hands over the memory around a task. Later, `free` is called with the same pointer to free all
    /// of it, without dropping anything.
    ///
    /// # Safety
    ///
    /// The task must be pinned and not be used in any other way from now on. In front of it, there
    /// must be unused memory for the rest of a [`Shared`]. `free` must be safe to call once.
    #[inline]
    pub(crate) unsafe fn share(
        task: *mut Even<Task>,
        free: unsafe fn(*mut Even<Task>),
    ) -> BoxTask<Task> {
        // SAFETY: the caller hands over the memory. The task is even.
        unsafe {
            (&raw mut (*Self::around(task)).free).write(free);
            Place::at(task.cast::<u8>().wrapping_add(SHARED))
        }
    }

    /// Returns the [`Shared`] that a task is part of.
    ///
    /// # Safety
    ///
    /// The task must be part of one.
    #[inline]
    unsafe fn around(task: *mut Even<Task>) -> *mut Shared<Task> {
        // SAFETY: the caller guarantees that this is in the same piece of memory.
        unsafe { task.byte_sub(offset_of!(Shared<Task>, task)).cast() }
    }

    /// Moves the task out of its memory, which is freed.
    #[inline]
    pub fn take(task: BoxTask<Task>) -> Task
    where
        Task: Unpin,
    {
        // SAFETY: only the task has to stay where it is, and it is `Unpin`. Without the destructor
        // of `Self`, nobody else frees its memory.
        unsafe {
            let this = Box::from_raw(
                Box::into_raw(Pin::into_inner_unchecked(task)).cast::<ManuallyDrop<Self>>(),
            );
            this.open().read()
        }
    }

    /// Gives access to the pinned task itself.
    #[inline]
    pub fn project(self: Pin<&mut Self>) -> Pin<&mut Task> {
        // SAFETY: we own the task, which is never moved unless it is `Unpin`.
        unsafe { Pin::new_unchecked(&mut *self.find()) }
    }

    /// Returns where the task is.
    #[inline]
    fn find(&self) -> *mut Task {
        let place = self.place.find();
        place.wrapping_sub(place.addr() & SHARED).cast()
    }

    /// Returns where the task is, in a guard that frees the memory without dropping the task.
    ///
    /// # Safety
    ///
    /// The memory must not be used after the guard.
    #[inline]
    unsafe fn open(&self) -> ContextGuard<*mut Task, impl FnOnce(*mut Task)> {
        let shared = self.place.find().addr() & SHARED != 0;
        // SAFETY: this is how `pin` and `share` got the memory.
        ContextGuard::sync(self.find(), move |task| unsafe {
            let task = task.cast::<Even<Task>>();
            if shared {
                ((*Self::around(task)).free)(task)
            } else {
                memory::free(task);
            }
        })
    }
}

impl<Task> Drop for Pinned<Task> {
    #[inline]
    fn drop(&mut self) {
        // The guard frees the memory even if the task panics.
        // SAFETY: we own the task, it stays where it is, and nobody can use `self` after this.
        unsafe { self.open().drop_in_place() }
    }
}

impl<Task> Deref for Pinned<Task> {
    type Target = Task;

    #[inline]
    fn deref(&self) -> &Task {
        // SAFETY: we own the task.
        unsafe { &*self.find() }
    }
}

impl<Task: Debug> Debug for Pinned<Task> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Debug::fmt(&**self, f)
    }
}

impl<Task: Future> Future for Pinned<Task> {
    type Output = Task::Output;

    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.project().poll(cx)
    }
}

impl<Task: FusedFuture> FusedFuture for Pinned<Task> {
    #[inline]
    fn is_terminated(&self) -> bool {
        (**self).is_terminated()
    }
}

/// The pointer from a [`Pinned`] to its task, which needs no memory: the address of the [`Place`] is
/// the address of the task.
#[cfg(any(not(miri), test))]
mod place {
    use super::*;
    use core::ptr;

    pub struct Place;

    impl Place {
        /// Returns the box for the task at this address.
        ///
        /// # Safety
        ///
        /// `place` must point to a task that [`Pinned`] may own, plus [`SHARED`] if it is.
        #[inline]
        pub unsafe fn at<Task>(place: *mut u8) -> BoxTask<Task> {
            const { assert!(size_of::<Pinned<Task>>() == 0 && align_of::<Pinned<Task>>() == 1) }
            place.expose_provenance();
            // SAFETY: a value without a size may be at any address but null. It never moves.
            unsafe { Pin::new_unchecked(Box::from_raw(place.cast())) }
        }

        /// Returns the address that the box was made for.
        #[inline]
        pub fn find(&self) -> *mut u8 {
            ptr::with_exposed_provenance_mut(ptr::from_ref(self).addr())
        }
    }
}

/// The same for Miri: here, a [`Place`] contains the pointer, so each [`BoxTask`] allocates memory for
/// it.
///
/// Miri cannot trace a pointer that comes from an address. It would warn everyone who tests code
/// that uses this crate, or fail with `-Zmiri-strict-provenance`. Only the unit tests of this crate
/// run the other version in Miri as well.
#[cfg(all(miri, not(test)))]
mod place {
    use super::*;
    use core::sync::atomic::{AtomicPtr, Ordering};

    // Unlike a `*mut u8`, this leaves it to the `Task` whether a `Pinned` is `Send` and `Sync`.
    pub struct Place(AtomicPtr<u8>);

    impl Place {
        pub unsafe fn at<Task>(place: *mut u8) -> BoxTask<Task> {
            Box::pin(Pinned {
                place: Place(AtomicPtr::new(place)),
                task: PhantomData,
                _pinned: PhantomPinned,
            })
        }

        pub fn find(&self) -> *mut u8 {
            self.0.load(Ordering::Relaxed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use core::future::{pending, ready};
    use core::mem::MaybeUninit;
    use core::task::Waker;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::thread;

    fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Puts a task behind something else, as boxed guards do.
    fn share<Task>(task: Task) -> BoxTask<Task> {
        #[repr(C)]
        struct Memory<Task>(u8, MaybeUninit<Shared<Task>>);

        unsafe fn free<Task>(task: *mut Even<Task>) {
            unsafe {
                let place = Pinned::around(task).byte_sub(offset_of!(Memory<Task>, 1));
                memory::free(place.cast::<Memory<Task>>());
            }
        }

        let memory = Box::into_raw(Box::new(Memory::<Task>(0, MaybeUninit::uninit())));
        unsafe {
            let place = &raw mut (*(&raw mut (*memory).1).cast::<Shared<Task>>()).task;
            place.write(Even(task));
            Pinned::share(place, free)
        }
    }

    #[test]
    fn tasks_of_every_shape_can_be_reached() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        #[repr(align(64))]
        struct Wide(u8);

        fn check<T: Copy + Debug + PartialEq + Unpin + Send + 'static>(value: T) {
            for pin in [Pinned::pin, share] {
                let mut task = pin(ready(value));
                assert_eq!(format!("{task:?}"), format!("{:?}", ready(value)));
                assert!((&raw const **task).is_aligned());
                assert_eq!(
                    poll_once(Pinned::project(task.as_mut())),
                    Poll::Ready(value)
                );

                let task = pin(ready(value));
                assert_eq!(
                    poll_once(Pin::new(&mut Pinned::take(task))),
                    Poll::Ready(value)
                );

                // As a trait object, on another thread.
                let mut task = pin(ready(value)) as Pin<Box<dyn Future<Output = T> + Send>>;
                let poll = thread::spawn(move || poll_once(task.as_mut()));
                assert_eq!(poll.join().unwrap(), Poll::Ready(value));
            }
        }

        check(());
        check(1u8);
        check([2u8; 3]);
        check([3usize; 50]);
        check(Wide(4));
    }

    #[test]
    fn tasks_without_a_size_need_no_memory() {
        let mut task = Pinned::pin(pending::<()>());
        assert_eq!(size_of_val(&**task), 0);
        assert!(poll_once(task.as_mut()).is_pending());
        assert!(poll_once(share(pending::<()>()).as_mut()).is_pending());
    }

    #[test]
    fn borrows_inside_of_a_task_stay_valid() {
        for pin in [Pinned::pin, share] {
            let mut task = pin(async {
                let mut items = [1, 2, 3];
                let item = &mut items[1];
                let mut polled = false;
                core::future::poll_fn(|_| match core::mem::replace(&mut polled, true) {
                    false => Poll::Pending,
                    true => Poll::Ready(()),
                })
                .await;
                *item += 40;
                items[1]
            });
            assert!(poll_once(task.as_mut()).is_pending());
            let mut moved = Some(task);
            assert_eq!(poll_once(moved.as_mut().unwrap().as_mut()), Poll::Ready(42));
        }
    }

    #[test]
    fn tasks_are_dropped_once() {
        struct Panic(#[allow(dead_code)] Arc<()>);

        impl Drop for Panic {
            fn drop(&mut self) {
                panic!("panic during drop");
            }
        }

        let token = Arc::new(());
        for pin in [Pinned::pin, share] {
            drop(pin(token.clone()));
            assert_eq!(Arc::strong_count(&token), 1);

            let inner = Pinned::take(pin(token.clone()));
            assert_eq!(Arc::strong_count(&token), 2);
            drop(inner);
            assert_eq!(Arc::strong_count(&token), 1);
        }
        for pin in [Pinned::pin, share] {
            let task = pin(Panic(token.clone()));
            assert!(catch_unwind(AssertUnwindSafe(|| drop(task))).is_err());
            assert_eq!(Arc::strong_count(&token), 1);
        }
    }
}
