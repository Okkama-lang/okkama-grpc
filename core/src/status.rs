//! A call's status, and what is known about whether the server ran it.
use crate::metadata::Metadata;
use std::error::Error;
use tokio::time::Instant;
use tonic::{Code, ConnectError, Status, TimeoutExpired};

/// Whether the server may have run the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The server answered: the status is its own, or tonic's verdict on its
    /// response (for example a message over the size limit).
    Answered,
    /// The request never left: no connection could be made (TCP, TLS). The
    /// server certainly did not run it.
    NotSent,
    /// The call may or may not have run, partly or fully: its deadline
    /// passed, the caller cancelled it, or the connection failed after the
    /// request was sent.
    Unknown,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Answered => "answered",
            Outcome::NotSent => "not_sent",
            Outcome::Unknown => "unknown",
        }
    }
}

/// A gRPC status as the Okkama side sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusInfo {
    /// The gRPC code, 0 (OK) to 16.
    pub code: i32,
    /// The status message (the server's, or a description of a local failure).
    pub message: String,
    /// The `grpc-status-details-bin` bytes: an encoded google.rpc.Status, or empty.
    pub details: Vec<u8>,
    pub outcome: Outcome,
    /// Metadata that came with the status (trailers, or the headers of a
    /// trailers-only response).
    pub metadata: Metadata,
}

impl StatusInfo {
    pub fn ok(metadata: Metadata) -> Self {
        Self { code: 0, message: String::new(), details: Vec::new(), outcome: Outcome::Answered, metadata }
    }

    /// A status the client made up itself.
    pub fn local(code: Code, message: impl Into<String>, outcome: Outcome) -> Self {
        Self { code: code as i32, message: message.into(), details: Vec::new(), outcome, metadata: Metadata::default() }
    }

    pub fn deadline_exceeded() -> Self {
        Self::local(Code::DeadlineExceeded, "the deadline passed before the call completed", Outcome::Unknown)
    }

    pub fn cancelled() -> Self {
        Self::local(Code::Cancelled, "the client cancelled the call", Outcome::Unknown)
    }

    /// From a tonic status. `deadline` is the call's; once it has passed, a
    /// cancellation or timeout counts as DEADLINE_EXCEEDED, as in other gRPC
    /// clients (tonic reports its own timeouts as CANCELLED).
    pub fn from_tonic(status: &Status, deadline: Option<Instant>) -> Self {
        let passed = deadline.is_some_and(|deadline| Instant::now() >= deadline);
        let timed_out = in_chain::<TimeoutExpired>(status);
        if (passed || timed_out) && matches!(status.code(), Code::Cancelled | Code::DeadlineExceeded) {
            return Self::deadline_exceeded();
        }
        let outcome = if in_chain::<ConnectError>(status) {
            Outcome::NotSent
        } else if status.source().is_some() {
            Outcome::Unknown
        } else {
            Outcome::Answered
        };
        Self {
            code: status.code() as i32,
            message: status.message().to_owned(),
            details: status.details().to_vec(),
            outcome,
            metadata: Metadata::from_map(status.metadata()),
        }
    }
}

fn in_chain<E: Error + 'static>(status: &Status) -> bool {
    let mut next: Option<&(dyn Error + 'static)> = status.source();
    while let Some(error) = next {
        if error.is::<E>() {
            return true;
        }
        next = error.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_server_status_is_answered_with_its_details() {
        let status = Status::with_details(Code::NotFound, "no such user", bytes::Bytes::from_static(&[8, 5]));
        let info = StatusInfo::from_tonic(&status, None);
        assert_eq!((info.code, info.outcome), (5, Outcome::Answered));
        assert_eq!(info.message, "no such user");
        assert_eq!(info.details, [8, 5]);
    }

    #[test]
    fn a_connect_failure_was_not_sent() {
        let status = Status::from_error(Box::new(ConnectError(Box::new(std::io::Error::other("refused")))));
        let info = StatusInfo::from_tonic(&status, None);
        assert_eq!((info.code, info.outcome), (Code::Unavailable as i32, Outcome::NotSent));
    }

    #[test]
    fn a_timeout_is_deadline_exceeded() {
        let status = Status::from_error(Box::new(TimeoutExpired(())));
        assert_eq!(StatusInfo::from_tonic(&status, None), StatusInfo::deadline_exceeded());
        let past = Instant::now() - Duration::from_millis(1);
        let cancelled = StatusInfo::from_tonic(&Status::cancelled("Timeout expired"), Some(past));
        assert_eq!(cancelled.code, Code::DeadlineExceeded as i32);
        let future = Instant::now() + Duration::from_secs(60);
        assert_eq!(StatusInfo::from_tonic(&Status::cancelled("x"), Some(future)).code, Code::Cancelled as i32);
    }

    #[test]
    fn a_transport_failure_after_sending_is_unknown() {
        let status = Status::from_error(Box::new(std::io::Error::other("connection reset")));
        assert_eq!(StatusInfo::from_tonic(&status, None).outcome, Outcome::Unknown);
    }
}
