//! Waiting, from a caller's thread, for work on the adapter's runtime.
//!
//! A caller passes a future that resolves when it gives up: the Okkama SDK's
//! `cancel.wait()` (Okkama-lang/okkama#1289), which the extension's one
//! cancellation watcher wakes within about 2 ms of the request, or [`never`].
//! The wait runs with `block_on` on the caller's thread and races that future
//! against the work, so nothing polls in slices and no helper thread is left
//! behind when the call returns.
use crate::runtime::runtime;
use std::future::Future;

/// A caller that never gives up (tests and tools).
pub fn never() -> std::future::Pending<()> {
    std::future::pending()
}

/// Runs `future` on the caller's thread with the adapter's runtime (its
/// timers and I/O) until it completes, or until `abandoned` resolves (then
/// none). When both are ready, the work's result wins.
pub(crate) fn block<T>(future: impl Future<Output = T>, abandoned: impl Future<Output = ()>) -> Option<T> {
    runtime().block_on(async {
        tokio::select! {
            biased;
            value = future => Some(value),
            () = abandoned => None,
        }
    })
}
