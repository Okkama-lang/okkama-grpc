//! Waiting on another thread's work in short slices.
use std::time::Duration;

/// Whether the caller gave up (an Okkama cancellation or `Within` limit).
pub type Stop<'a> = &'a (dyn Fn() -> bool + Sync);

/// How long one wait lasts before the stop predicate is asked again.
pub const SLICE: Duration = Duration::from_millis(10);

/// A predicate that never stops (tests and tools).
pub fn never() -> bool {
    false
}
