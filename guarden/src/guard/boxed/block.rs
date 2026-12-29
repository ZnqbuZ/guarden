//! The box of an async guard, which first holds a [`Spawn`](crate::guard::action::Spawn), and later
//! its task.
//!
//! The action and the task never exist at the same time. So the box only has as much memory as the
//! larger of the two needs, next to the spawner, and nothing is allocated when the guard fires. When
//! the task is detached, it stays where it is as well: the spawner is handed a pointer into this
//! memory, a [`BoxTask`].

use super::BoxedTask;
use crate::guard::ContextGuard;
use crate::guard::action::Action;
use crate::memory::{self, Own};
use crate::task::pinned::{Even, Pinned};
use crate::task::{BoxTask, TaskSpawner};
use alloc::boxed::Box;
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, MaybeUninit, offset_of};
use core::pin::Pin;
use core::ptr;
use core::task::{Context as TaskContext, Poll};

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

/// As much memory as a boxed guard needs, before and after it fires.
#[repr(C)]
union Memory<Spawner, A, Task> {
    _armed: ManuallyDrop<Behind<Spawner, A>>,
    _fired: ManuallyDrop<Behind<Head<Spawner>, Even<Task>>>,
}

/// A spawner and a value in the memory of a boxed guard. The value is first the action, and
/// later the task.
#[repr(transparent)]
pub struct Block<T, Spawner, A, Task> {
    memory: MaybeUninit<Memory<Spawner, A, Task>>,
    value: PhantomData<T>,
}

/// The memory before the action fires.
pub type ArmedSpawn<Spawner, A, Task> = Block<A, Spawner, A, Task>;
/// The memory while it holds the task.
pub type FiredSpawn<Spawner, A, Task> = Block<Even<Task>, Spawner, A, Task>;

impl<T, Spawner, A, Task> Block<T, Spawner, A, Task> {
    /// How many bytes there are in front of the value.
    ///
    /// A task is always behind a [`Head`]. An action is there as well if the memory is large enough
    /// for that, and right behind the spawner otherwise. Most tasks contain what their action has
    /// captured. If both are in the same place, nothing has to move.
    const OFFSET: usize = {
        let offset = {
            // The compiler sorts what is in a task by alignment. The state of the task is a single
            // byte, so it comes last, unless the action has only captured bytes. These leave room
            // for it in front.
            let state = (align_of::<T>() == 1 && size_of::<T>() < size_of::<Task>()) as usize;
            offset_of!(Behind<Head<Spawner>, T>, value) + state
        };
        if offset + size_of::<T>() <= size_of::<Self>() {
            offset
        } else {
            offset_of!(Behind<Spawner, T>, value)
        }
    };

    /// Moves both into a new box.
    #[inline]
    pub fn new(spawner: Spawner, value: T) -> Box<Self> {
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
            assert!(Self::OFFSET + size_of::<T>() <= size_of::<Self>());
            assert!(align_of::<T>() <= align_of::<Self>());
        }
        // SAFETY: the offset is within the block.
        unsafe { this.byte_add(Self::OFFSET).cast() }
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
    pub fn ignite<Context>(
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
        unsafe { memory::free(task.byte_sub(Self::OFFSET).cast::<Self>()) }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_needs_no_more_memory_than_its_parts() {
        type Words<const N: usize> = [usize; N];

        /// Returns the size, and where the action and the task are, in words.
        fn measure<Spawner, A, Task>() -> [usize; 3] {
            [
                size_of::<ArmedSpawn<Spawner, A, Task>>(),
                ArmedSpawn::<Spawner, A, Task>::OFFSET,
                FiredSpawn::<Spawner, A, Task>::OFFSET,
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
        let task = FiredSpawn::<(), Bytes<5>, Bytes<6>>::OFFSET;
        assert_eq!(ArmedSpawn::<(), Bytes<5>, Bytes<6>>::OFFSET, task + 1);
        assert_eq!(ArmedSpawn::<(), Bytes<6>, Bytes<6>>::OFFSET, task);
    }
}
