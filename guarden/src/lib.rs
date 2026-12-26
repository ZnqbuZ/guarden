//! Cleanup that runs when its scope ends, and async work that goes on when nobody waits for it
//! any more.
//!
//! ```rust
//! # #[cfg(feature = "tokio")]
//! # {
//! # tokio_test::block_on(async {
//! # tokio::time::pause();
//! use guarden::{defer, guard};
//! use std::time::Duration;
//! use tokio::sync::oneshot;
//! use tokio::time::{sleep, timeout};
//!
//! // Runs at the end of the scope, also after `return`, `?`, or a panic. Until then, you can still
//! // use what it has captured.
//! let mut log = vec!["begin"];
//! {
//!     defer!([&mut log] { log.push("end") });
//!     log.push("work");
//! }
//! assert_eq!(log, ["begin", "work", "end"]);
//!
//! // As a value, a guard can also run early, with `trigger()`, or not at all, with `defuse()`.
//! let mut rollback = guard!(struct [steps = vec!["create the user"]] {
//!     for step in steps {
//!         println!("undo: {step}");
//!     }
//! });
//! rollback.steps.push("send the invitation");
//! let done = rollback.defuse(); // Nothing went wrong, so keep it all.
//! assert_eq!(done.steps.len(), 2);
//!
//! // An async guard runs where you await it. If you stop waiting, the rest runs in the background.
//! let (tx, rx) = oneshot::channel();
//! let save = guard!([tx] async move {
//!     sleep(Duration::from_secs(5)).await;
//!     tx.send("saved").ok();
//! });
//! let waited = timeout(Duration::from_secs(1), save.trigger()).await;
//! assert!(waited.is_err());
//! assert_eq!(rx.await, Ok("saved"));
//! # })
//! # }
//! ```
//!
//! ## Where to find what
//!
//! - [`guarded!`] binds a guard to the scope, and explains the captures and all options.
//!   [`defer!`] is another name for it.
//! - [`guard!`] is an expression, for guards that you want to trigger, pass on, or store.
//! - [`guard::boxed`] lists the types to write for guards in struct fields and return types.
//! - [`ContextGuard`](guard::ContextGuard) is what the macros create, with all that a guard can do.
//! - [`DetachableTask`](task::DetachableTask) runs any future like the body of an async guard.
//!
//! ## Runtime support
//!
//! With the default `tokio` feature, async macro bodies and
//! `DetachableTask::from(future)` use Tokio for background detachment.
//! Without it, the library uses `no_std` + `alloc`, and async guards and tasks have to
//! name their spawner, because there is no default.
//!
//! Choose a [`task::TaskSpawner`] through the option `spawner(...)` of the macros,
//! [`task::DetachableTask::new`], or [`guard::ContextGuard::with_spawner`]. It can hand
//! detached tasks to another executor. The `()` spawner drops them, which is enough if you
//! always await your tasks: awaiting polls them inline.

#![no_std]

extern crate alloc;
#[cfg(test)]
#[macro_use]
extern crate std;

pub mod guard;
mod memory;
pub mod task;

/// Creates a [`ContextGuard`](guard::ContextGuard) object, binding it to a variable within the local scope.
///
/// ### Examples
///
/// ```rust
/// # use guarden::guarded;
/// let v1 = "1".to_string();
/// let v2 = "2".to_string();
/// let mut v4 = "4".to_string();
/// {
///     let v5 = "5".to_string();
///     guarded! {
///         export(all) guard => move [
///             v1,
///             mut v2,
///             v3 = "3".to_string(),
///             mut v4 = &mut v4
///         ] sync {
///             v2 += &v1;
///             *v4 += &v2;
///             *v4 += &v3;
///             *v4 += &v5;
///             assert_eq!(v2, "2.1");
///         }
///     }
///     *v2 += ".";
///     **v4 += ".";
///     assert_eq!(v1, "1");
///     assert_eq!(v2, "2.");
///     assert_eq!(v3, "3");
///     assert_eq!(*v4, "4.");
/// }
/// assert_eq!(v4, "4.2.135");
/// ```
///
/// #### Options
///
/// > **Syntax Order:** `export(...) spawner(...) mut guard => move struct [ ... captures ... ] body`.
/// > Options go to the left of `=>`, in any order, followed by the name of the guard. Without options and
/// > name, leave out the `=>` as well.
///
/// * `export(all)` | `export(none)` (**Optional**): Controls which captured variables are re-exported (made accessible) to the surrounding scope after the macro invocation.
///   * `export(all)`: Re-exports all captured variables, including explicitly initialized ones (e.g., `a = a.clone()`). **Note: This may shadow existing local variables in the outer scope.**
///   * `export(none)`: Re-exports nothing. The captured variables can still be accessed via `Deref`/`DerefMut` of a named guard.
///   * **Default** (when omitted): Only shorthand captures (those without `= expr`) are re-exported.
///
///   > **⚠️ WARNING on Implicit Export Shadowing:**
///   > By default, or when using `export(all)`, captured variables are physically *moved* into the guard
///   > and then re-exported back to the outer scope as **references** (e.g., `&mut T` or `&T`) that shadow
///   > the original bindings. This alters their type and ownership semantics. If you need to preserve
///   > original ownership, capture by reference (`&a` or `&mut a`): the name is shadowed in the same way, but
///   > the value itself is only borrowed. To avoid the shadowing, initialize the capture explicitly
///   > (`a = &mut a`) or use `export(none)`.
///
/// * `spawner(expr)` (**Optional**): Detaches an async guard to this [`TaskSpawner`](task::TaskSpawner) instead of the default one. Required if the `tokio` feature is off, which leaves no default. It can be a closure that takes the pinned future. The future only has to meet the bounds of the given spawner: with `tokio::task::spawn_local`, for example, it does not have to be `Send`. Cannot be combined with a `sync` block.
/// * `[mut] guard` (**Optional**): The name of the variable to which the guard will be bound. Can be prefixed with `mut` to allow mutable access to the guard. If omitted, a default hidden variable is used, and the guard will be automatically triggered at the end of the current scope.
/// * `move` (**Optional**): Forces the underlying closure to take ownership of the captured variables. Implied by a body that is an `async move` or `sync move` block.
/// * `struct` (**Optional**): Makes the captured variables the fields of a local struct instead of a tuple. With `struct [a, b]`, they can be accessed as `guard.a` and `guard.b` via `Deref`/`DerefMut` of the guard.
/// * `[ ... captures ... ]` (**Optional**): A comma-separated list of context variables to capture and make available within the guard. Supports:
///   * `mut arg = expr` (Mutable initialization)
///   * `arg = expr` (Immutable initialization)
///   * `mut arg` (Mutable shorthand capture)
///   * `arg` (Immutable shorthand capture)
///   * `&mut arg` or `&arg` (Shorthand capture by reference)
/// * `{ ... }` or `expr` (**Required**): The body of the guard to be executed when triggered. The guard is async if the body evaluates to a `Future`, like an `async` block does, or to anything else that implements `IntoFuture`.
///   * `sync { ... }` or `sync move { ... }`: Forces the guard to be evaluated synchronously, whatever the block evaluates to. Needed to return a value from `trigger()`, or if the block [never returns](guarded!#bodies-that-never-return).
///
/// #### Named binding + mut arg visible outside + explicit drop
/// ```rust
/// # use guarden::guarded;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// {
///     let mut value = 6usize;
///     let delta = 1usize;
///     guarded!(guard => [mut value, delta, sink = sink.clone()] {
///         sink.store(value + delta, Ordering::SeqCst);
///     });
///
///     *value += 10;
///     assert_eq!(*value, 16);
///     assert_eq!(*delta, 1);
///     drop(guard);
/// }
/// assert_eq!(sink.load(Ordering::SeqCst), 17);
/// ```
///
/// #### Unnamed statement + expression body + implicit drop at scope end
/// ```rust
/// # use guarden::guarded;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// {
///     guarded!([n = 7usize, sink = sink.clone()] sink.store(n, Ordering::SeqCst));
/// }
/// assert_eq!(sink.load(Ordering::SeqCst), 7);
/// ```
///
/// #### Bodies that never return
/// Whether a guard is sync or async depends on what its body evaluates to. A `panic!`, `todo!`, or endless
/// `loop` would fit both, so the compiler asks you to decide:
/// ```rust,compile_fail,E0277
/// # use guarden::guarded;
/// guarded!({ panic!("boom") });
/// ```
/// A `sync` block does:
/// ```rust
/// # use guarden::guarded;
/// let dropped = std::panic::catch_unwind(|| {
///     guarded! {
///         sync {
///             panic!("boom");
///         }
///     }
/// });
/// assert!(dropped.is_err());
/// ```
///
/// #### Capture by reference + continued use outside
/// ```rust
/// # use guarden::guarded;
/// let mut log = vec!["start"];
/// {
///     guarded!([&mut log] {
///         log.push("cleanup");
///     });
///     log.push("work"); // Goes through the borrow held by the guard.
/// }
/// assert_eq!(log, ["start", "work", "cleanup"]);
/// ```
///
/// #### Async inference + detaches and executes on drop
/// ```rust
/// # #[cfg(feature = "tokio")]
/// # {
/// # tokio_test::block_on(async {
/// # use guarden::guarded;
/// let (tx, rx) = tokio::sync::oneshot::channel();
/// {
///     let tx = Some(tx);
///     guarded!([mut tx] {
///         let tx = tx.take();
///         async move {
///             if let Some(tx) = tx {
///                 let _ = tx.send(9usize);
///             }
///         }
///     });
/// }
/// let detached = tokio::time::timeout(std::time::Duration::from_secs(1), rx)
///     .await
///     .expect("detached task should complete")
///     .expect("detached task should send value");
/// assert_eq!(detached, 9);
/// # })
/// # }
/// ```
///
/// #### Init captures stay private and do not shadow outer locals
/// ```rust
/// # use guarden::guarded;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// {
///     let mut total = 100usize;
///     let step = 200usize;
///
///     guarded!(guard => [mut total = 10usize, step = 3usize, sink = sink.clone()] {
///         sink.store(total + step, Ordering::SeqCst);
///     });
///
///     total += 2;
///     assert_eq!(total, 102);
///     assert_eq!(step, 200);
///     drop(guard);
/// }
/// assert_eq!(sink.load(Ordering::SeqCst), 13);
/// ```
///
/// #### Async inference + init captures
/// ```rust
/// # #[cfg(feature = "tokio")]
/// # {
/// # tokio_test::block_on(async {
/// # use guarden::guarded;
/// let (tx, rx) = tokio::sync::oneshot::channel();
/// {
///     guarded!([mut tx = Some(tx), value = 13usize] {
///         let tx = tx.take();
///         async move {
///             if let Some(tx) = tx {
///                 let _ = tx.send(value);
///             }
///         }
///     });
/// }
/// let detached = tokio::time::timeout(std::time::Duration::from_secs(1), rx)
///     .await
///     .expect("detached init-capture task should complete")
///     .expect("detached init-capture task should send value");
/// assert_eq!(detached, 13);
/// # })
/// # }
/// ```
///
/// #### Custom spawner + captures that are not `Send`
/// ```rust
/// # #[cfg(feature = "tokio")]
/// # {
/// # use guarden::guarded;
/// # use std::{cell::Cell, rc::Rc};
/// # use tokio::task::{LocalSet, spawn_local, yield_now};
/// # tokio_test::block_on(LocalSet::new().run_until(async {
/// let closed = Rc::new(Cell::new(false));
/// {
///     guarded!(spawner(spawn_local) => [closed = closed.clone()] async move {
///         closed.set(true);
///     });
/// }
/// yield_now().await;
/// assert!(closed.get());
/// # }))
/// # }
/// ```
///
/// #### Export all captured variables
/// ```rust
/// # use guarden::guarded;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// {
///     guarded! {
///         export(all) guard => [
///             mut a = 5usize,
///             b = 4usize,
///             sink = sink.clone()
///         ] {
///             sink.store(a + b, Ordering::SeqCst);
///         }
///     }
///
///     // Both `a` and `b` are exported because of export(all)
///     *a += 5;
///     assert_eq!(*a, 10);
///     assert_eq!(*b, 4);
/// }
/// assert_eq!(sink.load(Ordering::SeqCst), 14); // 10 + 4
/// ```
///
/// #### Captures as the fields of a mutable guard
/// ```rust
/// # use guarden::guarded;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// {
///     guarded! {
///         mut guard => struct [
///             mut a = 5usize,
///             b = 4usize,
///             sink = sink.clone()
///         ] {
///             sink.store(a + b, Ordering::SeqCst);
///         }
///     }
///
///     // Modify 'a' through the guard's DerefMut
///     guard.a += 5;
///     assert_eq!(guard.a, 10);
///     assert_eq!(guard.b, 4);
/// }
/// assert_eq!(sink.load(Ordering::SeqCst), 14); // 10 + 4
/// ```
#[macro_export]
macro_rules! guarded {
    ($($tt:tt)*) => {
        $crate::__private::guarded!(
            @$crate stmt;
            $($tt)*
        )
    };
}

/// Creates a [`ContextGuard`](guard::ContextGuard) object, without binding it to a variable.
/// The macro evaluates to an expression returning the guard.
///
/// To store the guard in a struct or to return it from a function, call `.boxed()` on it. The
/// module [`guard::boxed`] lists the types that you can write then.
///
/// If the body never returns, as with `panic!`, it has to be a `sync` block: see
/// [`guarded!`](guarded!#bodies-that-never-return).
///
/// ### Examples
///
/// ```rust
/// # use guarden::guard;
/// let v1 = "1".to_string();
/// let v2 = "2".to_string();
/// let mut v4 = "4".to_string();
/// {
///     let v5 = "5".to_string();
///     struct Ctx<'s> {
///         v1: String,
///         v2: String,
///         v3: String,
///         v4: &'s mut String,
///     }
///     let mut guard = guard! {
///         move [
///             ctx = Ctx {
///                 v1,
///                 v2,
///                 v3: "3".to_string(),
///                 v4: &mut v4,
///             }
///         ] sync {
///             let Ctx { v1, mut v2, v3, v4 } = ctx;
///             v2 += &v1;
///             *v4 += &v2;
///             *v4 += &v3;
///             *v4 += &v5;
///             assert_eq!(v2, "2.1");
///         }
///     };
///     let Ctx { v1, v2, v3, v4 } = &mut *guard;
///     *v2 += ".";
///     **v4 += ".";
///     assert_eq!(v1, "1");
///     assert_eq!(v2, "2.");
///     assert_eq!(v3, "3");
///     assert_eq!(*v4, "4.");
/// }
/// assert_eq!(v4, "4.2.135");
/// ```
///
/// #### Options
///
/// > **Syntax Order:** `spawner(...) => move struct [ ... captures ... ] body`.
/// > Without a spawner, leave out the `=>` as well.
///
/// * `spawner(expr)` (**Optional**): Detaches an async guard to this [`TaskSpawner`](task::TaskSpawner) instead of the default one. Required if the `tokio` feature is off, which leaves no default. It can be a closure that takes the pinned future. The future only has to meet the bounds of the given spawner: with `tokio::task::spawn_local`, for example, it does not have to be `Send`. Cannot be combined with a `sync` block.
/// * `move` (**Optional**): Forces the underlying closure to take ownership of the captured variables. Implied by a body that is an `async move` or `sync move` block.
/// * `struct` (**Optional**): Makes the captured variables the fields of a local struct instead of a tuple. With `struct [a, b]`, they can be accessed as `guard.a` and `guard.b` via `Deref`/`DerefMut` of the guard.
/// * `[ ... captures ... ]` (**Optional**): A comma-separated list of context variables to capture and make available within the guard. Supports:
///   * `mut arg = expr` (Mutable initialization)
///   * `arg = expr` (Immutable initialization)
///   * `mut arg` (Mutable shorthand capture)
///   * `arg` (Immutable shorthand capture)
///   * `&mut arg` or `&arg` (Shorthand capture by reference)
/// * `{ ... }` or `expr` (**Required**): The body of the guard to be executed when triggered. The guard is async if the body evaluates to a `Future`, like an `async` block does, or to anything else that implements `IntoFuture`.
///   * `sync { ... }` or `sync move { ... }`: Forces the guard to be evaluated synchronously, whatever the block evaluates to. Needed to return a value from `trigger()`, or if the block [never returns](guarded!#bodies-that-never-return).
///
/// #### Block body + trailing comma inits + trigger()
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([v = 1usize, sink = sink.clone(),] {
///     sink.store(v, Ordering::SeqCst);
/// });
/// guard.trigger();
/// assert_eq!(sink.load(Ordering::SeqCst), 1);
/// ```
///
/// #### Expression body (no braces)
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([v = 2usize, sink = sink.clone()] sink.store(v, Ordering::SeqCst));
/// guard.trigger();
/// assert_eq!(sink.load(Ordering::SeqCst), 2);
/// ```
///
/// #### Explicit sync + loop
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([sink = sink.clone()] sync {
///     loop {
///         sink.store(3, Ordering::SeqCst);
///         break;
///     }
/// });
/// guard.trigger();
/// assert_eq!(sink.load(Ordering::SeqCst), 3);
/// ```
///
/// #### Move capture + defuse() prevents execution
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([
///     owned = String::from("owned"),
///     sink = sink.clone()
/// ] {
///     if owned == "owned" {
///         sink.store(4, Ordering::SeqCst);
///     }
/// });
/// let (owned, _) = guard.defuse();
/// assert_eq!(owned, "owned");
/// assert_eq!(sink.load(Ordering::SeqCst), 0);
/// ```
///
/// #### Async block inference + trigger() returns task
/// ```rust
/// # #[cfg(feature = "tokio")]
/// # {
/// # tokio_test::block_on(async {
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([n = 5usize, sink = sink.clone()] async move {
///     sink.fetch_add(n, Ordering::SeqCst);
/// });
/// guard.trigger().await;
/// assert_eq!(sink.load(Ordering::SeqCst), 5);
/// # })
/// # }
/// ```
///
/// #### Init capture (immutable) + trigger()
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([value = 10usize, sink = sink.clone()] {
///     sink.store(value, Ordering::SeqCst);
/// });
/// guard.trigger();
/// assert_eq!(sink.load(Ordering::SeqCst), 10);
/// ```
///
/// #### Init capture (mutable) + trigger()
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let guard = guard!([mut text = String::from("a"), sink = sink.clone()] {
///     text.push_str("b");
///     sink.store(text.len(), Ordering::SeqCst);
/// });
/// guard.trigger();
/// assert_eq!(sink.load(Ordering::SeqCst), 2);
/// ```
///
/// #### Captures as the fields of the guard
/// ```rust
/// # use guarden::guard;
/// # use std::sync::atomic::{AtomicUsize, Ordering};
/// # use std::sync::Arc;
/// let sink = Arc::new(AtomicUsize::new(0));
/// let mut guard = guard!(struct [
///     mut text = String::from("a"),
///     sink = sink.clone()
/// ] {
///     text.push_str("b");
///     sink.store(text.len(), Ordering::SeqCst);
/// });
///
/// guard.text.push_str("x");
/// guard.trigger();
/// assert_eq!(sink.load(Ordering::SeqCst), 3); // "ax" + "b" = "axb"
/// ```
#[macro_export]
macro_rules! guard {
    ($($tt:tt)*) => {
        $crate::__private::guarded!(
            @$crate expr;
            $($tt)*
        )
    };
}

/// Alias for [`guarded!`].
#[macro_export]
macro_rules! defer {
    ( $($tt:tt)* ) => {
        $crate::guarded! { $($tt)* }
    };
}

#[doc(hidden)]
pub mod __private {
    pub use guarden_macros::guarded;
}

#[cfg(all(test, feature = "tokio"))]
mod tests {

    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::cell::{Cell, RefCell};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use core::time::Duration;

    #[test]
    fn init_capture_sync_evaluates_initializer_once() {
        let init_calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(AtomicUsize::new(0));

        let guard = crate::guard!([
            observed = observed.clone(),
            value = {
                init_calls.fetch_add(1, Ordering::SeqCst);
                7usize
            }
        ] {
            observed.store(value, Ordering::SeqCst);
        });

        guard.trigger();

        assert_eq!(init_calls.load(Ordering::SeqCst), 1);
        assert_eq!(observed.load(Ordering::SeqCst), 7);
    }

    #[test]
    fn defer_alias_behaves_like_guarded_statement() {
        let called = Arc::new(AtomicUsize::new(0));

        {
            crate::defer!([n = 42usize, called = called.clone()] {
                called.store(n, Ordering::SeqCst);
            });
        }

        assert_eq!(called.load(Ordering::SeqCst), 42);
    }

    #[test]
    fn explicit_sync_can_return_value() {
        let mut executed = false;
        let ret = crate::guard! {
            [executed = &mut executed] sync {
                *executed = true;
                42 // explicitly returning an integer
            }
        }
        .trigger();
        assert!(executed);
        assert_eq!(ret, 42);
    }

    #[test]
    fn explicit_sync_infers_the_types_of_fields() {
        let mut guard = crate::guard!(struct [mut text = String::from("a")] sync {
            text.push('c');
            text
        });

        guard.text.push('b');
        assert_eq!(guard.trigger(), "abc");
    }

    #[test]
    fn captures_by_reference_are_exported_as_plain_references() {
        let prefix = String::from("a");
        let mut log = Vec::new();
        {
            crate::guarded!([&prefix, &mut log, suffix = 'z'] {
                log.push(format!("{prefix}{suffix}"));
            });

            let _: &String = prefix;
            let log: &mut Vec<String> = log;
            log.push(format!("{prefix}b"));
        }
        // Both were only borrowed, so they are still owned here.
        assert_eq!(log, ["ab", "az"]);
        drop((prefix, log));
    }

    #[test]
    fn captures_by_reference_work_with_every_export_mode() {
        let step = 10;
        let mut total = 0;
        {
            crate::guarded!(export(all) => [&step, &mut total, mut extra = 0] {
                *total += step + extra;
            });
            *total += 1;
            *extra += 100;
        }
        assert_eq!(total, 111);
        {
            crate::guarded!(export(none) mut guard => struct [&step, &mut total] {
                *total += *step;
            });
            *guard.total = *guard.step;
        }
        assert_eq!(total, 20);
        crate::guard!([&step, &mut total] { *total -= step; }).trigger();
        assert_eq!(total, 10);
        {
            crate::guarded!([&mut total] { *total += 1; });
            *total += 1;
        }
        assert_eq!(total, 12);
        {
            crate::guarded!([&total] { assert_eq!(*total, 12); });
            assert_eq!(*total, 12);
        }
    }

    #[test]
    fn fields_are_exported_like_other_captures() {
        let step = 10;
        let mut total = 0;
        let name = String::from("a");
        {
            crate::guarded!(guard => struct [&step, &mut total, name, mut extra = 5] {
                assert_eq!(name, "a");
                *total += step + extra;
            });
            // Plain references, as from a tuple. `extra` is private to the guard.
            let _: &i32 = step;
            let _: &mut i32 = total;
            let _: &String = name;
            *total += 1;
            guard.extra += 100;
        }
        assert_eq!(total, 116);
        {
            crate::guarded!(export(all) struct_guard => struct [&mut total, mut extra = 5, last = 7] {
                *total += extra + last;
            });
            *extra += *last;
            *total = 0;
            assert_eq!(*struct_guard.total, 0);
        }
        assert_eq!(total, 19);
    }

    #[test]
    fn export_none_leaves_the_names_alone() {
        let mut total = 1;
        let step = 2;
        {
            crate::guarded!(export(none) guard => [total = &mut total, step] *total += step);
            // Still the `i32` from outside.
            assert_eq!(step + 1, 3);
            assert_eq!(*guard.0, 1);
        }
        {
            crate::defer!(export(none) => struct [&mut total, step] *total += step);
            assert_eq!(step + 1, 3);
        }
        assert_eq!(total, 5);
    }

    #[test]
    fn temporaries_in_initializers_outlive_an_immediate_trigger() {
        let len = crate::guard!([items = &mut vec![1, 2]] sync {
            items.push(3);
            items.len()
        })
        .trigger();
        assert_eq!(len, 3);

        let len = crate::guard!(struct [items = &mut vec![1, 2]] sync {
            items.push(3);
            items.len()
        })
        .trigger();
        assert_eq!(len, 3);
    }

    #[test]
    #[deny(unused_mut)]
    fn mut_fields_do_not_warn() {
        // `mut` marks a capture as editable from outside; a body that only reads it is fine.
        let mut guard = crate::guard!(struct [mut n = 1usize] { assert_eq!(n, 2); });
        guard.n += 1;
        guard.trigger();

        crate::guarded!(mut guard => struct [mut n = 1usize] { assert_eq!(n, 2); });
        guard.n += 1;
    }

    #[test]
    #[deny(clippy::redundant_field_names)]
    fn shorthand_fields_do_not_warn() {
        let n = 1usize;
        crate::guard!(struct [n] { assert_eq!(n, 1); }).trigger();
    }

    #[test]
    #[deny(unused_braces)]
    fn single_expression_block_does_not_warn() {
        assert_eq!(crate::guard!([n = 1usize] sync { n + 1 }).trigger(), 2);
        assert_eq!(
            crate::guard!(struct [n = 1usize] sync { n + 1 }).trigger(),
            2
        );
    }

    #[test]
    #[deny(unused_braces)]
    fn forwarded_block_does_not_warn() {
        macro_rules! block {
            ($captures:tt $body:block) => {
                crate::guard!($captures sync $body)
            };
        }
        macro_rules! expr {
            ($captures:tt $body:expr) => {
                crate::guard!($captures $body)
            };
        }

        assert_eq!(block!([n = 1usize] { n + 1 }).trigger(), 2);
        expr!([text = String::new()] { drop(text) }).trigger();
    }

    #[test]
    #[deny(unused_variables)]
    fn body_may_start_with_inner_attributes() {
        let guard = crate::guard!([n = 1usize] sync {
            #![allow(unused_variables)]
            let unused = 0;
            n + 1
        });
        assert_eq!(guard.trigger(), 2);
    }

    #[test]
    fn body_may_be_several_statements_without_braces() {
        let calls = AtomicUsize::new(0);
        {
            crate::defer! {
                calls.fetch_add(1, Ordering::SeqCst);
                calls.fetch_add(10, Ordering::SeqCst);
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 11);
    }

    #[test]
    fn sync_move_blocks_own_their_variables() {
        // The guards outlive `n`, so they must not borrow it.
        let (block, closure) = {
            let n = 1usize;
            (
                crate::guard!([m = 1usize] sync move { n + m }),
                crate::guard!(move [m = 2usize] sync { n + m }),
            )
        };
        assert_eq!(block.trigger(), 2);
        assert_eq!(closure.trigger(), 3);
    }

    #[tokio::test]
    async fn async_move_blocks_own_their_variables() {
        macro_rules! expr {
            ($body:expr) => {
                crate::guard!($body)
            };
        }

        // The guards outlive `n`, so they must not borrow it, even though it is `Copy`.
        let (guard, forwarded) = {
            let n = 1usize;
            (
                crate::guard!(async move { n + 1 }),
                expr!(async move { n + 2 }),
            )
        };
        assert_eq!(guard.trigger().await, 2);
        assert_eq!(forwarded.trigger().await, 3);
    }

    #[tokio::test]
    async fn bodies_that_only_start_with_async_move_may_borrow() {
        trait Tap: Sized {
            fn tap(self, tap: impl FnOnce()) -> Self {
                tap();
                self
            }
        }
        impl<T> Tap for T {}

        let taps = Cell::new(0);
        crate::guard!(async move {}.tap(|| taps.set(taps.get() + 1)))
            .trigger()
            .await;
        assert_eq!(taps.get(), 1);
    }

    #[test]
    fn names_of_options_are_not_reserved() {
        let calls = AtomicUsize::new(0);
        let count = |n: usize| {
            calls.fetch_add(n, Ordering::SeqCst);
        };
        let (sync, export, spawner) = (count, count, count);
        macro_rules! sync {
            ($n:expr) => {
                sync($n)
            };
        }

        crate::guard!(sync(1)).trigger();
        crate::guard!(sync!(10)).trigger();
        let all = 100;
        crate::guard!(export(all)).trigger();
        crate::guard!([n = 1000] spawner(n)).trigger();
        assert_eq!(calls.load(Ordering::SeqCst), 1111);

        {
            crate::guarded!(export(all) export => [mut n = 0] count(n));
            *n += 10_000;
            export.trigger();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 11_111);
    }

    #[tokio::test]
    async fn defuse_async_does_not_execute() {
        let called = Arc::new(AtomicUsize::new(0));

        let guard = crate::guard!([
            called = called.clone(),
            value = 11usize
        ] async move {
            called.fetch_add(value, Ordering::SeqCst);
        });

        let (_, value) = guard.defuse();
        assert_eq!(value, 11);

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_macro_hygiene() {
        let guard = 1;
        let context = 2;
        let action = 3;
        let state = 4;
        let inner = 5;

        crate::guarded! {
            [guard, mut context, action = action * 2, state, inner] sync {
                context += guard + action + state + inner;
                // guard = 1, action = 6, state = 4, inner = 5. Sum = 16. Original context = 2. Total = 18.
                assert_eq!(context, 18);
            }
        }
    }

    #[test]
    fn test_thread_safety() {
        use crate::guard::ContextGuard;
        use crate::guard::boxed::{
            BoxAsyncGuard, BoxSyncGuard, LocalBoxAsyncGuard, LocalBoxSyncGuard,
        };
        use alloc::rc::Rc;

        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}

        // Basic Guard
        assert_send::<ContextGuard<String, fn(String)>>();
        assert_sync::<ContextGuard<String, fn(String)>>();

        // Boxed Sync
        assert_send::<BoxSyncGuard<'static, String, ()>>();
        assert_sync::<BoxSyncGuard<'static, String, ()>>();

        // Boxed Async
        assert_send::<BoxAsyncGuard<'static, String, ()>>();
        assert_sync::<BoxAsyncGuard<'static, String, ()>>();

        // Local guards stay on their thread, but others may look at the context.
        assert_sync::<LocalBoxSyncGuard<'static, String, Rc<()>>>();
        assert_sync::<LocalBoxAsyncGuard<'static, String, Rc<()>>>();
    }

    #[test]
    fn guards_can_be_shared_whatever_their_bodies_own() {
        let log = RefCell::new(Vec::new());
        let guard = crate::guard!(move [name = String::from("db")] sync {
            log.borrow_mut().push(name);
            log
        });

        let share = |name: &(dyn Sync + Fn() -> usize)| {
            std::thread::scope(|scope| scope.spawn(name).join().unwrap())
        };
        assert_eq!(share(&|| guard.len()), 2);
        let guard = guard.boxed();
        assert_eq!(share(&|| guard.len()), 2);
        let guard = guard.boxed_local();
        assert_eq!(share(&|| guard.len()), 2);
        assert_eq!(guard.trigger().into_inner(), ["db"]);
    }
}

// The examples run on Tokio.
#[cfg(all(doctest, feature = "tokio"))]
#[doc = include_str!("../../README.md")]
struct ReadmeExamples;
