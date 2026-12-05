//! `grpc/native`: the ABI-1 surface of okkama-grpc. Thin glue over
//! okkama-grpc-core: settings in, states and flat values out. A gRPC status
//! is a value (a `Reply`), not a failure; failures are local (`Failure` with
//! code `invalid_options` or `closed`).
//!
//! Everything that waits is `#[native(blocking)]` with a trailing
//! `cancel: &Cancel` and races `cancel.wait()` against the call: the SDK's
//! cancellation watcher (#1289) wakes it within about 2 ms of an Okkama
//! cancellation or `Within` limit, and the call is cancelled on the server.
//! Calls run on the core's own Tokio runtime; the wait is `block_on` on the
//! host's pool thread, so no thread outlives a call.
//!
//! `next` takes a message off the stream's queue and returns it as a
//! `Taken` (#1290): when the host discards the result (the caller was
//! cancelled as the message arrived), the SDK gives it back to the front of
//! the queue, so the following `next` returns it. The Okkama wrapper also
//! passes `seen`, the last sequence number it received: Okkama 0.7.3 can
//! publish a result to a frame that is then cancelled before it resumes,
//! and the message is handed out again when `seen` shows it never arrived.

use grpc_core::{Call, ChannelOptions, Item, Outcome, StatusInfo, Tls};
use okkama_ext::{Cancel, Failure, Shared, Taken, extension, native, state};
use std::collections::BTreeMap;
use std::time::Duration;

/// A channel to one server.
#[state(shared)]
struct Channel(grpc_core::Channel);

/// An open server stream.
#[state(shared)]
struct Stream(grpc_core::Stream);

/// A unary call's reply, or one stream item (a message or the end).
#[state(bytes = held)]
struct Reply {
    sequence: u64,
    message: Option<bytes::Bytes>,
    status: Option<StatusInfo>,
    metadata: grpc_core::Metadata,
}

impl Reply {
    fn item(item: Item) -> Self {
        match item {
            Item::Message { sequence, body } => {
                Reply { sequence, message: Some(body), status: None, metadata: grpc_core::Metadata::default() }
            }
            Item::End { sequence, status } => {
                Reply { sequence, message: None, metadata: status.metadata.clone(), status: Some(status) }
            }
        }
    }

    /// The native memory the reply keeps (#1301): message, status details and metadata.
    fn held(&self) -> usize {
        let metadata = |metadata: &grpc_core::Metadata| {
            metadata.entries.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>()
        };
        let status = self
            .status
            .as_ref()
            .map_or(0, |status| status.message.len() + status.details.len() + metadata(&status.metadata));
        self.message.as_ref().map_or(0, bytes::Bytes::len) + status + metadata(&self.metadata)
    }
}

fn fail(failure: grpc_core::Failure) -> Failure {
    Failure::new(failure.kind, failure.message)
}

fn invalid(message: impl Into<String>) -> Failure {
    fail(grpc_core::Failure::invalid(message))
}

fn setting<'a>(settings: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    settings.get(name).map(String::as_str).filter(|value| !value.is_empty())
}

fn number(settings: &BTreeMap<String, String>, name: &str) -> Result<Option<u64>, Failure> {
    setting(settings, name)
        .map(|text| text.parse::<u64>().map_err(|_| invalid(format!("{name} must be a whole number"))))
        .transpose()
}

fn file(settings: &BTreeMap<String, String>, name: &str) -> Result<Option<Vec<u8>>, Failure> {
    match setting(settings, name) {
        None => Ok(None),
        // The path is the caller's; the contents never appear in a message.
        Some(path) => std::fs::read(path).map(Some).map_err(|error| invalid(format!("{name} {path}: {error}"))),
    }
}

fn deadline(ms: i64) -> Result<Option<Duration>, Failure> {
    match ms {
        0 => Ok(None),
        1.. => Ok(Some(Duration::from_millis(ms as u64))),
        _ => Err(invalid("a deadline is 0 (none) or a positive number of milliseconds")),
    }
}

fn call(
    method: &str,
    message: Vec<u8>,
    names: Vec<String>,
    values: Vec<Vec<u8>>,
    sensitive: Vec<bool>,
    deadline_ms: i64,
) -> Result<Call, Failure> {
    if names.len() != values.len() || names.len() != sensitive.len() {
        return Err(invalid("metadata arrays differ in length"));
    }
    let mut call = Call::new(method, message);
    for ((name, value), sensitive) in names.into_iter().zip(values).zip(sensitive) {
        call.metadata.add(name, value, sensitive);
    }
    call.deadline = deadline(deadline_ms)?;
    Ok(call)
}

/// Creates a channel. Settings: target (http://host:port or
/// https://host:port), ca_file, client_certificate, client_key, domain,
/// connect_timeout_ms, max_message_bytes, stream_buffer, stream_window,
/// connection_window, keepalive_ms, user_agent. Connects on the first call.
#[native(blocking)]
fn channel(settings: BTreeMap<String, String>) -> Result<Channel, Failure> {
    let target = setting(&settings, "target").ok_or_else(|| invalid("target is required"))?;
    let mut options = ChannelOptions::new(target);
    let ca = file(&settings, "ca_file")?;
    let identity = match (file(&settings, "client_certificate")?, file(&settings, "client_key")?) {
        (Some(chain), Some(key)) => Some((chain, key)),
        (None, None) => None,
        _ => return Err(invalid("a client certificate needs its key and the other way round")),
    };
    let domain = setting(&settings, "domain").map(str::to_owned);
    if ca.is_some() || identity.is_some() || domain.is_some() {
        options.tls = Some(Tls { ca, identity, domain });
    }
    if let Some(ms) = number(&settings, "connect_timeout_ms")? {
        options.connect_timeout = Duration::from_millis(ms);
    }
    if let Some(bytes) = number(&settings, "max_message_bytes")? {
        options.max_message_bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    }
    if let Some(count) = number(&settings, "stream_buffer")? {
        options.stream_buffer = usize::try_from(count).unwrap_or(usize::MAX);
    }
    if let Some(bytes) = number(&settings, "stream_window")? {
        options.stream_window = u32::try_from(bytes).unwrap_or(u32::MAX);
    }
    if let Some(bytes) = number(&settings, "connection_window")? {
        options.connection_window = u32::try_from(bytes).unwrap_or(u32::MAX);
    }
    if let Some(ms) = number(&settings, "keepalive_ms")? {
        options.keepalive = (ms > 0).then(|| Duration::from_millis(ms));
    }
    if let Some(agent) = setting(&settings, "user_agent") {
        options.user_agent = agent.to_owned();
    }
    grpc_core::Channel::new(&options).map(Channel).map_err(fail)
}

/// Stops taking calls; running calls and streams go on.
#[native]
fn close_channel(channel: &Channel) {
    channel.0.close();
}

/// Whether close_channel was called.
#[native]
fn channel_closed(channel: &Channel) -> bool {
    channel.0.closed()
}

/// Releases the host reference; the connection closes when no call uses it.
#[native(release)]
fn release_channel(channel: Shared<Channel>) {
    drop(channel);
}

/// Makes a unary call and waits for its reply (any status). method is
/// /package.Service/Method, message the encoded request; metadata comes as
/// parallel arrays; deadline_ms 0 for none.
#[allow(clippy::too_many_arguments)]
#[native(blocking)]
fn unary(
    channel: Shared<Channel>,
    method: &str,
    message: Vec<u8>,
    names: Vec<String>,
    values: Vec<Vec<u8>>,
    sensitive: Vec<bool>,
    deadline_ms: i64,
    cancel: &Cancel,
) -> Result<Reply, Failure> {
    let call = call(method, message, names, values, sensitive, deadline_ms)?;
    let reply = channel.0.unary(&call, cancel.wait()).map_err(fail)?;
    Ok(Reply { sequence: 0, message: reply.message, status: Some(reply.status), metadata: reply.metadata })
}

/// Opens a server stream and waits for its response headers (or its
/// status, when the server answers without messages).
#[allow(clippy::too_many_arguments)]
#[native(blocking)]
fn open(
    channel: Shared<Channel>,
    method: &str,
    message: Vec<u8>,
    names: Vec<String>,
    values: Vec<Vec<u8>>,
    sensitive: Vec<bool>,
    deadline_ms: i64,
    cancel: &Cancel,
) -> Result<Stream, Failure> {
    let call = call(method, message, names, values, sensitive, deadline_ms)?;
    channel.0.open(&call, cancel.wait()).map(Stream).map_err(fail)
}

/// Takes the next item within wait_ms, or none. seen is the sequence of the
/// last message the caller received: it confirms the message handed out
/// last, or has it handed out again. A message the host discards after a
/// cancellation goes back to the front of the queue. After the last message
/// comes the end, again on every call.
#[native(blocking)]
fn next(stream: Shared<Stream>, seen: i64, wait_ms: i64, cancel: &Cancel) -> Result<Taken<Option<Reply>>, Failure> {
    let seen = u64::try_from(seen).map_err(|_| invalid("seen must not be negative"))?;
    let wait = match wait_ms {
        1..=86_400_000 => Duration::from_millis(wait_ms as u64),
        _ => return Err(invalid("wait must be 1..86400000 ms")),
    };
    let reply = stream.0.take(seen, wait, cancel.wait()).map(Reply::item);
    let source = stream.clone();
    Ok(Taken::new(reply, move |reply| {
        if let Some(Reply { sequence, message: Some(body), .. }) = reply {
            source.0.give_back(Item::Message { sequence, body });
        }
    }))
}

/// Messages given back to the stream so far: taken by a next whose result
/// the host discarded, and returned by the following one.
#[native]
fn stream_returned(stream: &Stream) -> i64 {
    i64::try_from(stream.0.returned()).unwrap_or(i64::MAX)
}

/// Messages handed out again so far: delivered, but the caller's seen
/// showed that it never received them.
#[native]
fn stream_repeated(stream: &Stream) -> i64 {
    i64::try_from(stream.0.repeated()).unwrap_or(i64::MAX)
}

/// Response header names, in order.
#[native]
fn stream_header_names(stream: &Stream) -> Vec<String> {
    stream.0.headers().entries.into_iter().map(|(name, _)| name).collect()
}

/// Response header values, in the same order.
#[native]
fn stream_header_values(stream: &Stream) -> Vec<Vec<u8>> {
    stream.0.headers().entries.into_iter().map(|(_, value)| value).collect()
}

/// Messages the stream holds now (at most the channel's stream_buffer).
#[native]
fn stream_buffered(stream: &Stream) -> i64 {
    i64::try_from(stream.0.buffered()).unwrap_or(i64::MAX)
}

/// Cancels the call (RST_STREAM to the server); the stream ends with CANCELLED.
#[native]
fn cancel_stream(stream: &Stream) {
    stream.0.cancel();
}

/// Releases the host reference; a stream nobody holds is cancelled.
#[native(release)]
fn release_stream(stream: Shared<Stream>) {
    drop(stream);
}

fn outcome(outcome: Outcome) -> i64 {
    match outcome {
        Outcome::Answered => 0,
        Outcome::NotSent => 1,
        Outcome::Unknown => 2,
    }
}

/// sequence, has status (0/1), code (-1 without status), outcome (0
/// answered, 1 not sent, 2 unknown; -1 without status), has message (0/1).
#[native]
fn reply_numbers(reply: &Reply) -> Vec<i64> {
    let (code, outcome) = match &reply.status {
        Some(status) => (i64::from(status.code), outcome(status.outcome)),
        None => (-1, -1),
    };
    vec![
        i64::try_from(reply.sequence).unwrap_or(i64::MAX),
        i64::from(reply.status.is_some()),
        code,
        outcome,
        i64::from(reply.message.is_some()),
    ]
}

/// The message bytes, or [].
#[native]
fn reply_message(reply: &Reply) -> Vec<u8> {
    reply.message.as_ref().map(|bytes| bytes.to_vec()).unwrap_or_default()
}

/// The status message, or "".
#[native]
fn reply_status_message(reply: &Reply) -> String {
    reply.status.as_ref().map(|status| status.message.clone()).unwrap_or_default()
}

/// The status details (an encoded google.rpc.Status), or [].
#[native]
fn reply_details(reply: &Reply) -> Vec<u8> {
    reply.status.as_ref().map(|status| status.details.clone()).unwrap_or_default()
}

/// Metadata names: all a unary call received, or a stream's trailers.
#[native]
fn reply_metadata_names(reply: &Reply) -> Vec<String> {
    reply.metadata.entries.iter().map(|(name, _)| name.clone()).collect()
}

/// Metadata values in the same order (-bin values decoded).
#[native]
fn reply_metadata_values(reply: &Reply) -> Vec<Vec<u8>> {
    reply.metadata.entries.iter().map(|(_, value)| value.clone()).collect()
}

/// Releases the reply.
#[native(release)]
fn release_reply(reply: &Reply) {
    let _ = reply;
}

/// Call and stream tasks alive in this process (0 once everything ended).
#[native]
fn workers() -> i64 {
    grpc_core::runtime::workers()
}

extension!(
    "grpc/native",
    [
        channel,
        close_channel,
        channel_closed,
        release_channel,
        unary,
        open,
        next,
        stream_header_names,
        stream_header_values,
        stream_buffered,
        stream_returned,
        stream_repeated,
        cancel_stream,
        release_stream,
        reply_numbers,
        reply_message,
        reply_status_message,
        reply_details,
        reply_metadata_names,
        reply_metadata_values,
        release_reply,
        workers
    ],
    states: [Channel, Stream, Reply]
);
