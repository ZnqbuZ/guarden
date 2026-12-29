//! Tests of everything that only needs the public interface. They work without the feature `tokio`,
//! except for those that are about the default spawner.

mod bodies;
mod boxed;
mod captures;
mod guards;
mod hygiene;
mod lints;
mod options;
mod tasks;

use std::pin::Pin;
use std::task::{Context, Poll, Waker};

/// Polls a future that nobody wakes up.
fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}
