//! A box that holds an action of any type.
//!
//! It does the same as a `Box<dyn Erased<Context, Output> + 'a>`, and has the same parts. But the
//! parameters of a trait object always have to be the same, lifetimes included, and the `Output` of
//! an async guard is a task that may borrow for `'a`. So a `BoxAsyncGuard<'static>` would not be
//! accepted as a `BoxAsyncGuard<'a>`, unlike a `BoxSyncGuard` or the `BoxFuture` of the futures
//! crate. Here, `Output` is only what a function returns, and that may live longer than necessary.

use crate::guard::ContextGuard;
use crate::memory::Own;
use alloc::alloc::{Layout, dealloc};
use alloc::boxed::Box;
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, needs_drop};
use core::ptr::NonNull;

/// What boxed guards have in their box: an action that is handed a context that is still in its
/// guard, like [`Action::consume`](crate::guard::action::Action::consume).
pub trait Erased<Context, Output> {
    fn consume(self: Box<Self>, context: Own<'_, Context>) -> Output;
}

/// A box with an [`Erased`] action.
pub struct ErasedBox<'a, Context, Output> {
    action: NonNull<()>,
    // A reference would demand that `Context` and `Output` live for `'a` as well.
    table: NonNull<Table<Context, Output>>,
    // Like a trait object, this is neither `Send` nor `UnwindSafe`.
    _action: PhantomData<&'a mut ()>,
}

/// What a trait object knows about the type of an action.
struct Table<Context, Output> {
    /// Fires the action and frees its box.
    consume: unsafe fn(NonNull<()>, Own<'_, Context>) -> Output,
    /// Drops the action, but does not free its box. If there is nothing to drop, this is `None`,
    /// which saves the call.
    drop: Option<unsafe fn(NonNull<()>)>,
    layout: Layout,
}

impl<'a, Context, Output> ErasedBox<'a, Context, Output> {
    /// Forgets which type the action has.
    #[inline]
    pub fn new<A: Erased<Context, Output> + 'a>(action: Box<A>) -> Self {
        Self {
            action: NonNull::from(Box::leak(action)).cast(),
            table: NonNull::from(
                const {
                    &Table::<Context, Output> {
                        // SAFETY: this is the box from above, and nobody else uses it any more.
                        consume: |action, context| unsafe {
                            Box::from_raw(action.cast::<A>().as_ptr()).consume(context)
                        },
                        drop: if needs_drop::<A>() {
                            // SAFETY: this is the action from above, and nobody uses it after this.
                            Some(|action| unsafe { action.cast::<A>().drop_in_place() })
                        } else {
                            None
                        },
                        layout: Layout::new::<A>(),
                    }
                },
            ),
            _action: PhantomData,
        }
    }

    /// Fires the action, like [`Erased::consume`].
    #[inline]
    pub fn consume(self, context: Own<'_, Context>) -> Output {
        let this = ManuallyDrop::new(self);
        // SAFETY: the table lives forever, and nobody uses the action after this.
        unsafe { (this.table.as_ref().consume)(this.action, context) }
    }
}

impl<Context, Output> Drop for ErasedBox<'_, Context, Output> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: the table lives forever, and nobody uses the action after this. Boxes of something
        // without a size have no memory.
        unsafe {
            let table = self.table.as_ref();
            // Frees the box even if the action panics.
            let action = ContextGuard::sync(self.action, |action| {
                if table.layout.size() != 0 {
                    dealloc(action.as_ptr().cast(), table.layout);
                }
            });
            if let Some(drop) = table.drop {
                drop(*action);
            }
        }
    }
}
