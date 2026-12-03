//! Server streams, read through a bounded queue.
//!
//! One task per stream reads messages from tonic into a queue of at most
//! `stream_buffer` messages. When the queue is full the task stops reading,
//! so HTTP/2 flow control stops the server once the stream window is full:
//! a slow consumer holds the producer back instead of growing memory.
//!
//! A reader takes messages with [`Stream::next`], which hands out the oldest
//! message without removing it. It stays queued until the reader confirms it
//! with `seen` (the sequence number of the last message it received). So a
//! message whose hand-out was lost, because the caller's wait was cancelled
//! just as the message arrived, comes again on the next call
//! (Okkama-lang/okkama#1290). The queue's bound counts unconfirmed messages.
//!
//! Cancelling or dropping the stream aborts the task, which drops the HTTP/2
//! stream: hyper sends RST_STREAM(CANCEL) and the server sees CANCELLED.
use crate::channel::{Channel, within};
use crate::codec::RawCodec;
use crate::failure::Failure;
use crate::metadata::Metadata;
use crate::runtime::{Worker, runtime};
use crate::status::StatusInfo;
use crate::wait::{SLICE, Stop};
use bytes::Bytes;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tonic::Status;

/// What [`Stream::next`] hands out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// A message, numbered from 1 in arrival order.
    Message { sequence: u64, body: Bytes },
    /// The end of the stream with its status and trailers; it comes again
    /// on every later call.
    End { sequence: u64, status: StatusInfo },
}

impl Item {
    pub fn sequence(&self) -> u64 {
        match self {
            Item::Message { sequence, .. } | Item::End { sequence, .. } => *sequence,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    headers: Option<Metadata>,
    messages: VecDeque<(u64, Bytes)>,
    last: u64,
    end: Option<(u64, StatusInfo)>,
}

#[derive(Debug)]
struct Queue {
    state: Mutex<State>,
    changed: Condvar,
    space: Notify,
    capacity: usize,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn headers(&self, headers: Metadata) {
        self.lock().headers.get_or_insert(headers);
        self.changed.notify_all();
    }

    fn push(&self, body: Bytes) {
        let mut state = self.lock();
        if state.end.is_none() {
            state.last += 1;
            let sequence = state.last;
            state.messages.push_back((sequence, body));
        }
        drop(state);
        self.changed.notify_all();
    }

    /// Ends the stream; the first end wins.
    fn finish(&self, status: StatusInfo) {
        let mut state = self.lock();
        if state.end.is_none() {
            state.headers.get_or_insert_with(Metadata::default);
            let sequence = state.last + 1;
            state.end = Some((sequence, status));
        }
        drop(state);
        self.changed.notify_all();
    }

    fn has_space(&self) -> bool {
        self.lock().messages.len() < self.capacity
    }

    /// Waits until a message fits; false when the deadline passed first.
    async fn room(&self, deadline: Option<tokio::time::Instant>) -> bool {
        loop {
            if self.has_space() {
                return true;
            }
            // notify_one stores a permit, so a confirmation between the
            // check and this wait is not lost.
            if within(deadline, self.space.notified()).await.is_none() {
                return false;
            }
        }
    }
}

/// An open server stream. Dropping it cancels the call.
#[derive(Debug)]
pub struct Stream {
    queue: Arc<Queue>,
    task: AbortHandle,
}

impl Stream {
    pub(crate) fn open(channel: &Channel, call: &crate::channel::Call, stop: Stop<'_>) -> Result<Stream, Failure> {
        let mut grpc = channel.grpc()?;
        let (request, path, deadline) = call.prepare()?;
        let queue = Arc::new(Queue {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            space: Notify::new(),
            capacity: channel.stream_buffer(),
        });
        let filled = queue.clone();
        let task = runtime()
            .spawn(async move {
                let _worker = Worker::new();
                let opened = within(deadline, async {
                    grpc.ready().await.map_err(|error| Status::from_error(error.into()))?;
                    grpc.server_streaming(request, path, RawCodec).await
                })
                .await;
                let mut streaming = match opened {
                    None => return filled.finish(StatusInfo::deadline_exceeded()),
                    Some(Err(status)) => return filled.finish(StatusInfo::from_tonic(&status, deadline)),
                    Some(Ok(response)) => {
                        filled.headers(Metadata::from_map(response.metadata()));
                        response.into_inner()
                    }
                };
                loop {
                    if !filled.room(deadline).await {
                        return filled.finish(StatusInfo::deadline_exceeded());
                    }
                    match within(deadline, streaming.message()).await {
                        None => return filled.finish(StatusInfo::deadline_exceeded()),
                        Some(Ok(Some(body))) => filled.push(body),
                        Some(Ok(None)) => {
                            let status = match within(deadline, streaming.trailers()).await {
                                None => StatusInfo::deadline_exceeded(),
                                Some(Ok(trailers)) => {
                                    StatusInfo::ok(trailers.as_ref().map(Metadata::from_map).unwrap_or_default())
                                }
                                Some(Err(status)) => StatusInfo::from_tonic(&status, deadline),
                            };
                            return filled.finish(status);
                        }
                        Some(Err(status)) => return filled.finish(StatusInfo::from_tonic(&status, deadline)),
                    }
                }
            })
            .abort_handle();
        let stream = Stream { queue, task };
        loop {
            let state = stream.queue.lock();
            if state.headers.is_some() {
                drop(state);
                return Ok(stream);
            }
            let (state, _) =
                stream.queue.changed.wait_timeout(state, SLICE).unwrap_or_else(|poison| poison.into_inner());
            let ready = state.headers.is_some();
            drop(state);
            if ready {
                return Ok(stream);
            }
            if stop() {
                stream.cancel();
                return Err(Failure::cancelled());
            }
            if stream.task.is_finished() && stream.queue.lock().headers.is_none() {
                stream.queue.finish(failed_task());
            }
        }
    }

    /// The response headers (empty when the server answered with a status only).
    pub fn headers(&self) -> Metadata {
        self.queue.lock().headers.clone().unwrap_or_default()
    }

    /// The next item within wait, or none. `seen` confirms every message up
    /// to that sequence number; the first unconfirmed message is handed out
    /// (again, if it was handed out before). After the last message comes
    /// the end, on every call.
    pub fn next(&self, seen: u64, wait: Duration, stop: Stop<'_>) -> Option<Item> {
        let limit = std::time::Instant::now() + wait;
        let mut state = self.queue.lock();
        let mut freed = false;
        while state.messages.front().is_some_and(|(sequence, _)| *sequence <= seen) {
            state.messages.pop_front();
            freed = true;
        }
        if freed {
            self.queue.space.notify_one();
        }
        loop {
            if let Some((sequence, body)) = state.messages.front() {
                return Some(Item::Message { sequence: *sequence, body: body.clone() });
            }
            if let Some((sequence, status)) = &state.end {
                return Some(Item::End { sequence: *sequence, status: status.clone() });
            }
            if self.task.is_finished() {
                // The task ended without an end: it panicked (tonic can, on a
                // malformed status header). End the stream instead of waiting forever.
                let sequence = state.last + 1;
                state.end = Some((sequence, failed_task()));
                continue;
            }
            let now = std::time::Instant::now();
            if now >= limit || stop() {
                return None;
            }
            let slice = SLICE.min(limit - now);
            state = self.queue.changed.wait_timeout(state, slice).unwrap_or_else(|poison| poison.into_inner()).0;
        }
    }

    /// Messages held now, confirmed or not (at most the channel's stream_buffer).
    pub fn buffered(&self) -> usize {
        self.queue.lock().messages.len()
    }

    /// Whether the stream has ended (its end may still be unread).
    pub fn ended(&self) -> bool {
        self.queue.lock().end.is_some()
    }

    /// Cancels the call: the server sees RST_STREAM(CANCEL) and the stream
    /// ends with CANCELLED. Messages already queued are dropped. Does
    /// nothing once the stream has ended.
    pub fn cancel(&self) {
        self.task.abort();
        let mut state = self.queue.lock();
        state.messages.clear();
        drop(state);
        self.queue.finish(StatusInfo::cancelled());
    }
}

/// The status of a stream whose task ended without one.
fn failed_task() -> StatusInfo {
    StatusInfo::local(tonic::Code::Internal, "the stream's task failed", crate::status::Outcome::Unknown)
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(capacity: usize) -> Arc<Queue> {
        Arc::new(Queue { state: Mutex::new(State::default()), changed: Condvar::new(), space: Notify::new(), capacity })
    }

    fn stream(queue: Arc<Queue>) -> Stream {
        let task = runtime().spawn(std::future::pending::<()>()).abort_handle();
        Stream { queue, task }
    }

    #[test]
    fn a_task_that_died_ends_the_stream() {
        let queue = queue(2);
        let task = runtime().spawn(async {}).abort_handle();
        let stream = Stream { queue, task };
        std::thread::sleep(Duration::from_millis(20));
        match stream.next(0, Duration::from_secs(5), &crate::wait::never) {
            Some(Item::End { status, .. }) => assert_eq!(status.code, tonic::Code::Internal as i32),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_message_stays_until_confirmed() {
        let queue = queue(4);
        queue.headers(Metadata::default());
        queue.push(Bytes::from_static(b"a"));
        queue.push(Bytes::from_static(b"b"));
        let stream = stream(queue.clone());
        let first = stream.next(0, Duration::from_millis(10), &crate::wait::never).unwrap();
        assert_eq!(first, Item::Message { sequence: 1, body: Bytes::from_static(b"a") });
        // The caller never got it (its wait was cancelled): it asks again with seen = 0.
        assert_eq!(stream.next(0, Duration::from_millis(10), &crate::wait::never).unwrap(), first);
        let second = stream.next(1, Duration::from_millis(10), &crate::wait::never).unwrap();
        assert_eq!(second.sequence(), 2);
        assert_eq!(stream.buffered(), 1);
        queue.finish(StatusInfo::ok(Metadata::default()));
        let end = stream.next(2, Duration::from_millis(10), &crate::wait::never).unwrap();
        assert!(matches!(end, Item::End { sequence: 3, .. }));
        assert_eq!(stream.next(3, Duration::from_millis(10), &crate::wait::never).unwrap(), end);
    }

    #[test]
    fn waiting_ends_at_the_limit_or_when_stopped() {
        let stream = stream(queue(1));
        let start = std::time::Instant::now();
        assert_eq!(stream.next(0, Duration::from_millis(50), &crate::wait::never), None);
        assert!(start.elapsed() >= Duration::from_millis(50));
        let start = std::time::Instant::now();
        assert_eq!(stream.next(0, Duration::from_secs(30), &|| true), None);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_full_queue_makes_the_producer_wait() {
        let queue = queue(2);
        queue.push(Bytes::from_static(b"1"));
        queue.push(Bytes::from_static(b"2"));
        assert!(!queue.has_space());
        let waiting = queue.clone();
        let room = runtime().spawn(async move { waiting.room(None).await });
        std::thread::sleep(Duration::from_millis(30));
        assert!(!room.is_finished());
        let stream = stream(queue.clone());
        stream.next(1, Duration::from_millis(1), &crate::wait::never);
        assert!(runtime().block_on(room).unwrap());
    }

    #[test]
    fn cancel_ends_with_cancelled_and_drops_queued_messages() {
        let queue = queue(4);
        queue.push(Bytes::from_static(b"1"));
        let stream = stream(queue);
        stream.cancel();
        assert_eq!(stream.buffered(), 0);
        match stream.next(0, Duration::from_millis(1), &crate::wait::never) {
            Some(Item::End { status, .. }) => assert_eq!(status.code, tonic::Code::Cancelled as i32),
            other => panic!("{other:?}"),
        }
    }
}
