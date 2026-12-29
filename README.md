# guarden

**Defer cleanup. Await inline. Detach on cancellation.**

[![crates.io](https://img.shields.io/crates/v/guarden.svg)](https://crates.io/crates/guarden)
[![Documentation](https://docs.rs/guarden/badge.svg)](https://docs.rs/guarden)
[![CI](https://github.com/ZnqbuZ/guarden/actions/workflows/rust.yml/badge.svg)](https://github.com/ZnqbuZ/guarden/actions/workflows/rust.yml)
[![no_std](https://img.shields.io/badge/no__std-compatible-blue.svg)](#runtime-support)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

[API documentation](https://docs.rs/guarden)

`guarden` combines scoped cleanup with async work that can outlive the caller
waiting for it. Its guards keep captured state accessible until you choose to
execute the action, let scope exit trigger it, or cancel it and take your values back.

## What makes it useful?

- **Await inline; spawn on cancellation.** Async work runs as part of the caller's
  task. If the caller drops the wait, the unfinished future is transferred to the
  spawner. Work that finishes inline needs no initial background spawn.
- **Edit captured state before cleanup.** Access captures through local references
  or named guard fields. `.defuse()` cancels the action and gives the context back.
- **The same guard lifecycle for sync and async.** Drop it for automatic cleanup,
  or `.trigger()` it explicitly; async triggers return an awaitable task.
- **As cheap as careful handwritten code.** A sync guard costs no more than a type whose
  `Drop` takes its fields by value, and does not allocate. An async guard allocates once,
  and awaiting it does not go through the scheduler, unlike `tokio::spawn(...).await`.
  After `.boxed()`, the action and its future still share this one allocation.
- **Runtime-independent core.** Sync guards and custom-spawner tasks work with
  `no_std` + `alloc`. Tokio supplies the default adapter; other executors plug in
  through `TaskSpawner`. Without Tokio, async guards have to name their spawner, so
  no unfinished work gets lost unnoticed.

For example, change an async guard's state before running it:

```rust
use guarden::guard;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut work = guard!(struct [message = String::from("Hello")] async move {
        tokio::task::yield_now().await;
        println!("{message}");
    });

    work.message.push_str(", world!");
    work.trigger().await; // Poll inline; detach if this wait is cancelled.
}
```

Detached work needs a running executor. See the
[timeout example](#continue-async-work-after-a-timeout) for a complete demonstration.

[API documentation](https://docs.rs/guarden) ·
[Source](https://github.com/ZnqbuZ/guarden) ·
[Issues](https://github.com/ZnqbuZ/guarden/issues)

## Installation

Requires **Rust 1.88 or newer**.

```sh
cargo add guarden
```

Tokio integration is enabled by default. To run the async example below, also add
Tokio with the runtime, macro, timer, and channel features used in this README:

```sh
cargo add tokio --features rt,macros,time,sync
```

## Choose a macro

| Macro | What it creates | Typical use |
| --- | --- | --- |
| `defer!` | A guard bound to the current scope; alias for `guarded!` | Run cleanup at scope exit |
| `guarded!` | A scope-bound guard, optionally named with `name =>` | Access captures or trigger cleanup early |
| `guard!` | A guard value returned as an expression | Store, pass, trigger, or defuse a guard |

All three run their action when the guard is dropped, unless it has already been
consumed by `.trigger()` or `.defuse()`. For async actions, dropping the guard
creates the future and hands it to the spawner; it does not wait for completion.

`guarded!` and `defer!` are statements. To obtain a value, write
`let cleanup = guard!(...);`. Keep the binding: `let _ = guard!(...);` drops the
guard immediately.

### Cleanup at scope exit

```rust
use guarden::defer;

let mut events = Vec::new();
{
    defer!([&mut events] {
        events.push("scope exited");
    });
    events.push("working"); // The guard only borrows `events`, and you can still use it.
    // Cleanup also runs on early return or a `?` error.
}
assert_eq!(events, ["working", "scope exited"]);
```

## Control cleanup and captured values

Write `struct` in front of the captures to access them as fields of the guard:

```rust
use guarden::guard;

let mut cleanup = guard!(struct [
    mut message = String::from("Hello")
] {
    message.push_str(" world!");
    assert_eq!(message, "Hello, world!");
    println!("{message}");
});

cleanup.message.push(',');
cleanup.trigger(); // Runs now and consumes the guard.
```

When cleanup is no longer needed, `.defuse()` skips the action and returns the
captured context. With one capture and no `struct`, this is the value itself:

```rust
use guarden::guard;

let cleanup = guard!([buffer = String::from("ready to keep")] {
    println!("Discarding: {buffer}");
});

let buffer = cleanup.defuse(); // The action above does not run.
assert_eq!(buffer, "ready to keep");
```

### Store a guard in a struct

The type of a guard contains a closure, so you cannot write it in a struct field or as a
return type. After `.boxed()` you can:

```rust
use guarden::guard;
use guarden::guard::boxed::BoxSyncGuard;
use std::path::{Path, PathBuf};
use std::{fs, io};

struct TempFile {
    path: BoxSyncGuard<'static, PathBuf>,
}

impl TempFile {
    fn create(path: PathBuf) -> io::Result<Self> {
        fs::File::create(&path)?;
        let path = guard!([path] {
            fs::remove_file(path).ok();
        });
        Ok(Self { path: path.boxed() })
    }

    fn path(&self) -> &Path {
        &self.path // The guard gives access to its capture.
    }

    fn keep(self) -> PathBuf {
        self.path.defuse()
    }
}
```

`'static` says that the guard does not borrow anything, and `PathBuf` is the type of its
capture. A guard without captures in brackets is just a `BoxSyncGuard<'static>`.

Async guards become a `BoxAsyncGuard`, which takes the same parameters. Boxing does not
change what a guard does: `.trigger()` still returns the result of a sync body, and a task
for an async one. The
[`boxed` module](https://docs.rs/guarden/latest/guarden/guard/boxed/index.html) lists what
to write for which guard.

## Continue async work after a timeout

An ordinary future is cancelled when it is dropped. With `guarden`,
`guard.trigger().await` polls the work inline, and dropping that wait before
completion hands the remaining work to Tokio.

This example holds an operation open with a channel so that the timeout happens
before it can finish. It then lets the detached operation complete and observes
its result:

```rust
use guarden::guard;
use tokio::sync::oneshot;
use tokio::time::{timeout, Duration};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = oneshot::channel();

    let operation = guard!([release_rx, done_tx] async move {
        // Stand in for an async operation that is not ready yet.
        release_rx.await.expect("operation released");
        done_tx.send("finished").ok();
    });

    let result = timeout(Duration::from_millis(10), operation.trigger()).await;
    assert!(result.is_err()); // The caller stopped waiting; work was detached.

    release_tx.send(()).expect("operation still alive");
    assert_eq!(done_rx.await.unwrap(), "finished");
}
```

The example waits for the completion signal to keep the runtime alive. Detachment
protects against the caller dropping the future; it does **not** guarantee
completion after runtime shutdown, process exit, or a panic in the operation.
[Tokio drops outstanding tasks when its runtime shuts down.](https://docs.rs/tokio/latest/tokio/task/fn.spawn.html)

### Async lifecycle

| Action | Behavior |
| --- | --- |
| Create an async guard | Store its context and action; no task is spawned |
| Call `.trigger()` | Create a `DetachableTask`; no task is spawned yet |
| Await that task | Poll the future inline and return its output |
| Poll `&mut task`, e.g. in `select!` | Poll the future inline and keep the task, to await, detach, or reclaim it later |
| Drop an untriggered guard | Create the future and hand it to the spawner |
| Drop a triggered task, or its pending wait | Hand the unfinished future to the spawner |
| Call `.defuse()` on the guard | Recover the context without creating the future |

With the default Tokio spawner, the future and its output must be `Send + 'static`.
If a handle was captured when the spawner was created, detachment can occur from any
thread; otherwise, detachment must happen inside a Tokio runtime context. Capturing the
handle costs a little for each guard, which `spawner(tokio::spawn)` avoids if your guards
are always dropped inside of the runtime.

Pass owned data into async work, and handle errors inside the operation if its result may
be discarded. Task-local or thread-local state is not automatically carried into the
detached task.

## Runtime support

| API | Without `tokio` | With `tokio` (default) |
| --- | --- | --- |
| Synchronous guards and macros | Available | Available |
| `DetachableTask::new(spawner, future)` / `assemble(spawner, task)` | Explicit spawner | Explicit spawner |
| `ContextGuard::with_spawner(context, spawner, closure)` | Explicit spawner | Explicit spawner |
| Async macro bodies with `spawner(expr)` | Explicit spawner | Explicit spawner |
| Async macro bodies without `spawner(expr)` / `DetachableTask::from(future)` | Not available | `DefaultSpawner` |
| `DefaultSpawner` | Not available | Use `TokioHandle` |
| Explicit `()` spawner | Available | Available |

For the `no_std` + `alloc` core:

```sh
cargo add guarden --no-default-features
```

Async guards and tasks still execute inline while awaited, but there is no default for
unfinished work, so an async guard without a spawner is a compile error. If you always
await your guards, write `guard!(spawner(()) => [captures] async move { ... })`. The `()`
spawner drops a detached task without polling or scheduling it, which cancels its
unfinished work.

To continue detached work on another executor, implement
[`TaskSpawner`](https://docs.rs/guarden/latest/guarden/task/trait.TaskSpawner.html)
or pass a closure that transfers the pinned future to your executor or task queue.
The macros take a spawner with `spawner(...)`. Here a `LocalSet` finishes a future
that is not `Send`, which the default spawner would not accept:

```rust
use guarden::defer;
use std::{cell::Cell, rc::Rc};
use tokio::task::{LocalSet, spawn_local, yield_now};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let session = async {
        let closed = Rc::new(Cell::new(false));
        {
            defer!(spawner(spawn_local) => [closed = closed.clone()] async move {
                closed.set(true);
            });
        } // The guard is dropped here and hands its future to `spawn_local`.
        yield_now().await;
        assert!(closed.get());
    };
    LocalSet::new().run_until(session).await;
}
```

To use a Tokio runtime other than the current one, give its `Handle` as the spawner.

Explicit spawners do not impose Tokio's `Send + 'static` bounds; your spawner
determines those requirements.

The `()` spawner is available in both configurations. A spawner that continues
execution after guard detachment must hand the task to something that retains it;
what a closure returns is dropped. To take a future back without invoking the
spawner, call `.reclaim()`.

## Capture syntax

Captures support
`[value, mut state, &config, &mut log, alias = expression, mut buffer = expression]`.
Initializers run when the guard is created; the body runs when it is triggered or dropped.
With `mut`, the body can change the variable, and so can the code after the macro if the name
is exported. You do not need it for access through a named guard, as in `guard.state = 1`:
there, the guard has to be `mut`.

For `guarded!` and `defer!`, export modes control access from the surrounding scope:

| Mode | Access after the macro |
| --- | --- |
| Default | Shorthand captures such as `[value, mut state, &config, &mut log]` shadow the original names with `&T` or `&mut T`; initialized captures stay private |
| `export(all)` | All captures, including initialized ones, are exposed as references under their capture names |
| `export(none)` | No local names are exported; access the captures through a named guard |

Captures in the brackets are moved into the guard, except for `&value` and `&mut value`,
which borrow: you own the value again once the guard is gone. Write `[state = &mut state]`
to borrow without shadowing the name.

The body can also use variables that are not in the brackets. As in any closure, it borrows
them if it can. Write `move`, or an `async move` or `sync move` block, to move them into the
guard.

The guard keeps its captures in a tuple, in the order in which they are written. With
`struct [a, b]`, they are the fields of a struct instead: `guard.a` and `guard.b`.

Options go to the left of `=>`, in any order, followed by the name of the guard:

```text
guarded!(export(...) spawner(...) [mut] name => move struct [captures] body);
guard!(spawner(...) => move struct [captures] body)
```

Everything before `body` is optional. Without options and name, leave out the `=>` as
well. The brackets around `mut` above denote optional syntax; `[captures]` is the
literal capture list. `guard!` returns a value, so it takes no name and exports nothing.

The body is sync if it evaluates to `()`, and async if it evaluates to a future, such
as an `async { ... }` block, or to anything else that you can `.await`. Write a
`sync { ... }` block to return any other value synchronously, or to resolve type
inference when the body only contains a diverging expression such as `panic!` or
`loop {}`.
See the [macro reference](https://docs.rs/guarden/latest/guarden/macro.guarded.html)
for named bindings and more examples.

## Costs and execution boundaries

Synchronous guards store their context and action directly, without an allocation
by the guard itself. Async tasks use a pinned heap allocation so they can outlive
the caller's stack frame. Inline polling avoids an initial background spawn; it
does not make the async path allocation-free. Opting into `.boxed()` adds type
erasure; boxed async guards share one allocation between the action and its future.

Cleanup follows Rust's `Drop` semantics: it runs on normal scope exit, early
return, and panic **unwinding**. It does not run when destructors are skipped, such
as with `panic = "abort"` or process exit.

## More APIs

- [ContextGuard](https://docs.rs/guarden/latest/guarden/guard/struct.ContextGuard.html):
  construct guards directly, recover their parts, or provide a custom spawner with
  `ContextGuard::with_spawner`.
- [Action](https://docs.rs/guarden/latest/guarden/guard/action/trait.Action.html):
  write a guard's action as your own type, for example to name it in a struct field.
- [DetachableTask](https://docs.rs/guarden/latest/guarden/task/struct.DetachableTask.html):
  wrap an existing future, detach it explicitly, or reclaim the pinned future.
- [Boxed guards](https://docs.rs/guarden/latest/guarden/guard/boxed/index.html):
  erase action types to store guards in structs or collections, with `.boxed()` or, if
  they are not `Send`, with `.boxed_local()`.
- [TaskSpawner](https://docs.rs/guarden/latest/guarden/task/trait.TaskSpawner.html):
  integrate a custom executor.

## Feedback and contributions

Bug reports, API feedback, and examples of real-world usage are welcome in
[GitHub issues](https://github.com/ZnqbuZ/guarden/issues). For bugs, include a minimal
reproduction, your Rust version, and the enabled features.

To run the workspace tests, including documentation examples:

```sh
cargo test --workspace
cargo test -p guarden --no-default-features
```

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
