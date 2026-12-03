//! Local failures: what went wrong before or around a call, as opposed to a
//! gRPC status (a call's result, see [`crate::status`]). Messages never carry
//! metadata values, message bytes or key material.
use std::fmt;

/// A local failure. `kind` is one of `invalid_options`, `closed` or
/// `cancelled` (the caller gave up; its result is discarded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: &'static str,
    pub message: String,
}

impl Failure {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self { kind: "invalid_options", message: message.into() }
    }

    pub fn closed() -> Self {
        Self { kind: "closed", message: "the channel is closed".to_owned() }
    }

    pub fn cancelled() -> Self {
        Self { kind: "cancelled", message: "the caller stopped waiting".to_owned() }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Failure {}
