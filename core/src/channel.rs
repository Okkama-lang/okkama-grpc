//! A channel to one server, and unary calls on it.
use crate::codec::RawCodec;
use crate::failure::Failure;
use crate::metadata::{Metadata, RequestMetadata};
use crate::options::ChannelOptions;
use crate::runtime::{Worker, runtime};
use crate::status::{Outcome, StatusInfo};
use crate::stream::Stream;
use crate::wait::block;
use bytes::Bytes;
use http::uri::PathAndQuery;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::Instant;
use tonic::Request;
use tonic::client::Grpc;
use tonic::{Code, Status};

/// One call: the method's path, the encoded request message, metadata and
/// an optional deadline (sent as grpc-timeout and enforced locally).
#[derive(Debug, Clone)]
pub struct Call {
    /// `/package.Service/Method`.
    pub method: String,
    pub message: Bytes,
    pub metadata: RequestMetadata,
    pub deadline: Option<Duration>,
}

impl Call {
    pub fn new(method: impl Into<String>, message: impl Into<Bytes>) -> Self {
        Self { method: method.into(), message: message.into(), metadata: RequestMetadata::new(), deadline: None }
    }

    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }

    pub fn metadata(mut self, name: &str, value: &[u8], sensitive: bool) -> Self {
        self.metadata.add(name, value, sensitive);
        self
    }

    /// The request, its path and its deadline as an instant.
    pub(crate) fn prepare(&self) -> Result<(Request<Bytes>, PathAndQuery, Option<Instant>), Failure> {
        let segments: Vec<&str> = self.method.split('/').collect();
        if segments.len() != 3
            || !segments[0].is_empty()
            || segments[1].is_empty()
            || segments[2].is_empty()
            || !self.method.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_'))
        {
            return Err(Failure::invalid("a method is /package.Service/Method"));
        }
        let path = PathAndQuery::try_from(self.method.as_str()).map_err(|_| Failure::invalid("invalid method path"))?;
        if let Some(deadline) = self.deadline
            && (deadline.is_zero() || deadline > Duration::from_secs(86_400 * 365))
        {
            return Err(Failure::invalid("a deadline must be positive and at most a year"));
        }
        let mut request = Request::new(self.message.clone());
        self.metadata.apply(request.metadata_mut())?;
        if let Some(deadline) = self.deadline {
            request.set_timeout(deadline);
        }
        Ok((request, path, self.deadline.map(|deadline| Instant::now() + deadline)))
    }
}

/// A completed unary call: the response message when the status is OK, the
/// status, and all metadata the server sent (headers and trailers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub message: Option<Bytes>,
    pub status: StatusInfo,
    pub metadata: Metadata,
}

/// A channel: one HTTP/2 connection (made lazily, made again after a
/// failure) that any number of calls and streams share.
#[derive(Debug)]
pub struct Channel {
    client: Mutex<Option<tonic::transport::Channel>>,
    max_message_bytes: usize,
    stream_buffer: usize,
}

/// Runs future to completion within an optional deadline.
pub(crate) async fn within<F: Future>(deadline: Option<Instant>, future: F) -> Option<F::Output> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future).await.ok(),
        None => Some(future.await),
    }
}

impl Channel {
    /// A channel with options; connects on the first call.
    pub fn new(options: &ChannelOptions) -> Result<Self, Failure> {
        let endpoint = options.endpoint()?;
        let _context = runtime().enter();
        Ok(Self {
            client: Mutex::new(Some(endpoint.connect_lazy())),
            max_message_bytes: options.max_message_bytes,
            stream_buffer: options.stream_buffer,
        })
    }

    pub(crate) fn grpc(&self) -> Result<Grpc<tonic::transport::Channel>, Failure> {
        let client = self.client.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
        let client = client.ok_or_else(Failure::closed)?;
        Ok(Grpc::new(client)
            .max_decoding_message_size(self.max_message_bytes)
            .max_encoding_message_size(self.max_message_bytes))
    }

    pub(crate) fn stream_buffer(&self) -> usize {
        self.stream_buffer
    }

    /// Stops taking calls. Calls and streams already running go on; the
    /// connection closes when the last of them ends.
    pub fn close(&self) {
        self.client.lock().unwrap_or_else(|poison| poison.into_inner()).take();
    }

    pub fn closed(&self) -> bool {
        self.client.lock().unwrap_or_else(|poison| poison.into_inner()).is_none()
    }

    /// Makes a unary call and waits for its reply. A status other than OK is
    /// a reply, not a failure. When `abandoned` resolves first (the caller
    /// gave up), the call is cancelled (RST_STREAM to the server) and this
    /// returns `cancelled`.
    pub fn unary(&self, call: &Call, abandoned: impl Future<Output = ()>) -> Result<Reply, Failure> {
        let mut grpc = self.grpc()?;
        let (request, path, deadline) = call.prepare()?;
        let task = runtime().spawn(async move {
            let _worker = Worker::new();
            let result = within(deadline, async {
                grpc.ready().await.map_err(|error| Status::from_error(error.into()))?;
                grpc.unary(request, path, RawCodec).await
            })
            .await;
            match result {
                None => Reply { message: None, status: StatusInfo::deadline_exceeded(), metadata: Metadata::default() },
                Some(Ok(response)) => {
                    let metadata = Metadata::from_map(response.metadata());
                    Reply { message: Some(response.into_inner()), status: StatusInfo::ok(metadata.clone()), metadata }
                }
                Some(Err(status)) => {
                    let status = StatusInfo::from_tonic(&status, deadline);
                    Reply { message: None, metadata: status.metadata.clone(), status }
                }
            }
        });
        let abort = task.abort_handle();
        match block(task, abandoned) {
            Some(Ok(reply)) => Ok(reply),
            // The task panicked (tonic can, on a malformed status header).
            Some(Err(_)) => Ok(Reply {
                message: None,
                status: StatusInfo::local(Code::Internal, "the call's task failed", Outcome::Unknown),
                metadata: Metadata::default(),
            }),
            None => {
                abort.abort();
                Err(Failure::cancelled())
            }
        }
    }

    /// Opens a server stream and waits for the response headers (or the
    /// status, when the server answers without messages).
    /// When `abandoned` resolves first, the stream is cancelled and this
    /// returns `cancelled`.
    pub fn open(&self, call: &Call, abandoned: impl Future<Output = ()>) -> Result<Stream, Failure> {
        Stream::open(self, call, abandoned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_and_deadlines_are_checked() {
        for bad in ["Say", "/Say", "/pkg.Echo/", "//Say", "/pkg.Echo/Say/x", "/pkg.Echo/Say?x=1", "/p kg/Say"] {
            assert_eq!(Call::new(bad, Bytes::new()).prepare().expect_err(bad).kind, "invalid_options", "{bad}");
        }
        assert!(Call::new("/okkama.grpc.test.v1.Echo/Say", Bytes::new()).prepare().is_ok());
        let zero = Call::new("/a.B/C", Bytes::new()).deadline(Duration::ZERO);
        assert!(zero.prepare().is_err());
        let (request, _, deadline) =
            Call::new("/a.B/C", Bytes::new()).deadline(Duration::from_millis(1500)).prepare().unwrap();
        assert!(deadline.is_some());
        assert_eq!(request.metadata().get("grpc-timeout").unwrap(), "1500000u");
    }

    #[test]
    fn a_closed_channel_refuses_calls() {
        let channel = Channel::new(&ChannelOptions::new("http://127.0.0.1:9")).unwrap();
        channel.close();
        assert!(channel.closed());
        let failure = channel.unary(&Call::new("/a.B/C", Bytes::new()), crate::wait::never()).unwrap_err();
        assert_eq!(failure, Failure::closed());
    }

    #[test]
    fn a_caller_that_gives_up_cancels_a_waiting_call() {
        // A server that accepts the connection and never answers: the call waits until the caller gives up.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let channel = Channel::new(&ChannelOptions::new(format!("http://{}", silent.local_addr().unwrap()))).unwrap();
        let start = std::time::Instant::now();
        let gives_up = async { tokio::time::sleep(Duration::from_millis(50)).await };
        let failure = channel.unary(&Call::new("/a.B/C", Bytes::new()), gives_up).unwrap_err();
        assert_eq!(failure, Failure::cancelled());
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        let stream = channel.open(&Call::new("/a.B/C", Bytes::new()), async {}).unwrap_err();
        assert_eq!(stream, Failure::cancelled());
    }
}
