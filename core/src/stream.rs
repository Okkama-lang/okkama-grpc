//! Server streams, read through a bounded queue.
//!
//! One task per stream reads messages from tonic into a queue of at most
//! `stream_buffer` messages. When the queue is full the task stops reading,
//! so HTTP/2 flow control stops the server once the stream window is full:
//! a slow consumer holds the producer back instead of growing memory.
//!
//! A reader takes messages with [`Stream::take`]: the oldest message leaves
//! the queue and is held, unconfirmed, until the reader's next call confirms
//! it with `seen`, the sequence number of the last message the reader
//! received. Two ways a taken message can fail to reach the program, and
//! what brings it back:
//!
//! - The host discarded the result (its wait was cancelled just as the
//!   message arrived): the native extension returns messages as the SDK's
//!   `Taken<T>` (Okkama-lang/okkama#1290), which calls [`Stream::give_back`],
//!   and the message goes back to the front of the queue.
//! - The host published the result, but the Okkama frame that awaited it
//!   was cancelled before it resumed, so the program never saw it (a host
//!   defect of Okkama 0.7.3, reported from this package). The reader's next
//!   `seen` is older than the message, and the message is handed out again.
//!
//! Cancelling or dropping the stream aborts the task, which drops the HTTP/2
//! stream: hyper sends RST_STREAM(CANCEL) and the server sees CANCELLED.
use crate::channel::{Channel, within};
use crate::codec::RawCodec;
use crate::failure::Failure;
use crate::metadata::Metadata;
use crate::runtime::{Worker, runtime};
use crate::status::StatusInfo;
use crate::wait::block;
use bytes::Bytes;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tonic::Status;

/// What [`Stream::take`] hands out.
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
    /// cancel() was called: queued messages are dropped, and so are messages given back later.
    cancelled: bool,
    /// The message handed out last, until a later take confirms it with `seen`.
    unconfirmed: Option<(u64, Bytes)>,
    /// Messages given back so far.
    returned: u64,
    /// Messages handed out again because the reader's `seen` showed it never got them.
    repeated: u64,
}

#[derive(Debug)]
struct Queue {
    state: Mutex<State>,
    /// Readers wait for headers, a message or the end.
    changed: Notify,
    /// The producer waits for room.
    space: Notify,
    capacity: usize,
}

impl Queue {
    fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Queue { state: Mutex::new(State::default()), changed: Notify::new(), space: Notify::new(), capacity })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn headers(&self, headers: Metadata) {
        self.lock().headers.get_or_insert(headers);
        self.changed.notify_waiters();
    }

    fn push(&self, body: Bytes) {
        let mut state = self.lock();
        if state.end.is_none() {
            state.last += 1;
            let sequence = state.last;
            state.messages.push_back((sequence, body));
        }
        drop(state);
        self.changed.notify_waiters();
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
        self.changed.notify_waiters();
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
            // notify_one stores a permit, so room made between the check and
            // this wait is not lost.
            if within(deadline, self.space.notified()).await.is_none() {
                return false;
            }
        }
    }

    /// Waits until `ready` finds what it wants in the state.
    async fn until<T>(&self, mut ready: impl FnMut(&mut State) -> Option<T>) -> T {
        loop {
            // Registered before the check, so a change between the check and
            // the wait is not missed (notify_waiters stores no permit).
            let changed = self.changed.notified();
            let mut changed = std::pin::pin!(changed);
            changed.as_mut().enable();
            if let Some(value) = ready(&mut self.lock()) {
                return value;
            }
            changed.await;
        }
    }
}

/// Ends the stream when its task ends without having ended it: the task
/// panicked (tonic can, on a malformed status header) or was aborted.
struct Finish(Arc<Queue>);

impl Drop for Finish {
    fn drop(&mut self) {
        self.0.finish(failed_task());
    }
}

/// An open server stream. Dropping it cancels the call.
#[derive(Debug)]
pub struct Stream {
    queue: Arc<Queue>,
    task: AbortHandle,
}

impl Stream {
    pub(crate) fn open(
        channel: &Channel,
        call: &crate::channel::Call,
        abandoned: impl Future<Output = ()>,
    ) -> Result<Stream, Failure> {
        let mut grpc = channel.grpc()?;
        let (request, path, deadline) = call.prepare()?;
        let queue = Queue::new(channel.stream_buffer());
        let filled = queue.clone();
        let task = runtime()
            .spawn(async move {
                let _worker = Worker::new();
                let _finish = Finish(filled.clone());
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
        let headers = stream.queue.until(|state| state.headers.is_some().then_some(()));
        match block(headers, abandoned) {
            Some(()) => Ok(stream),
            None => {
                stream.cancel();
                Err(Failure::cancelled())
            }
        }
    }

    /// The response headers (empty when the server answered with a status only).
    pub fn headers(&self) -> Metadata {
        self.queue.lock().headers.clone().unwrap_or_default()
    }

    /// Takes the next item within `wait`, or none when `wait` passes or
    /// `abandoned` resolves first. `seen` is the sequence number of the last
    /// message the reader received: it confirms the message handed out last,
    /// or, when older, has that message handed out again. Otherwise the
    /// oldest queued message leaves the queue (which makes room for the next
    /// one). The end stays, and comes again on every call. A message whose
    /// result the host discarded goes back with [`give_back`].
    ///
    /// [`give_back`]: Stream::give_back
    pub fn take(&self, seen: u64, wait: Duration, abandoned: impl Future<Output = ()>) -> Option<Item> {
        let item = self.queue.until(|state| {
            if state.unconfirmed.as_ref().is_some_and(|(sequence, _)| *sequence <= seen) {
                state.unconfirmed = None;
            }
            if let Some((sequence, body)) = &state.unconfirmed {
                state.repeated += 1;
                return Some(Item::Message { sequence: *sequence, body: body.clone() });
            }
            if let Some((sequence, body)) = state.messages.pop_front() {
                state.unconfirmed = Some((sequence, body.clone()));
                return Some(Item::Message { sequence, body });
            }
            state.end.as_ref().map(|(sequence, status)| Item::End { sequence: *sequence, status: status.clone() })
        });
        // until() takes a message and returns it in one step, so a wait that
        // ends (the limit, or the caller giving up) drops it only while it
        // holds nothing.
        let taken = block(async { tokio::time::timeout(wait, item).await.ok() }, abandoned).flatten();
        if matches!(taken, Some(Item::Message { .. })) {
            self.queue.space.notify_one();
        }
        taken
    }

    /// Puts back a message that [`take`](Stream::take) handed out and the
    /// host never delivered: it is the next one taken. An end, a message
    /// that is no longer the unconfirmed one, or anything after
    /// [`cancel`](Stream::cancel), is dropped.
    pub fn give_back(&self, item: Item) {
        let Item::Message { sequence, body } = item else { return };
        let mut state = self.queue.lock();
        if state.cancelled || state.unconfirmed.as_ref().is_none_or(|(held, _)| *held != sequence) {
            return;
        }
        state.unconfirmed = None;
        state.messages.push_front((sequence, body));
        state.returned += 1;
        drop(state);
        self.queue.changed.notify_waiters();
    }

    /// How many messages were given back so far.
    pub fn returned(&self) -> u64 {
        self.queue.lock().returned
    }

    /// How many messages were handed out again because `seen` showed that
    /// the reader never received them.
    pub fn repeated(&self) -> u64 {
        self.queue.lock().repeated
    }

    /// Messages held now (at most the channel's stream_buffer, and one more
    /// while a message given back waits for its reader).
    pub fn buffered(&self) -> usize {
        self.queue.lock().messages.len()
    }

    /// Whether the stream has ended (its end may still be unread).
    pub fn ended(&self) -> bool {
        self.queue.lock().end.is_some()
    }

    /// Cancels the call: the server sees RST_STREAM(CANCEL) and the stream
    /// ends with CANCELLED. Messages queued or given back later are dropped.
    /// A stream that has already ended keeps its status.
    pub fn cancel(&self) {
        self.task.abort();
        let mut state = self.queue.lock();
        state.cancelled = true;
        state.messages.clear();
        state.unconfirmed = None;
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
    use crate::wait::never;
    use std::time::Instant;

    fn stream(queue: Arc<Queue>) -> Stream {
        let task = runtime().spawn(std::future::pending::<()>()).abort_handle();
        Stream { queue, task }
    }

    fn message(sequence: u64, body: &'static [u8]) -> Item {
        Item::Message { sequence, body: Bytes::from_static(body) }
    }

    /// Resolves after `ms` on the adapter's runtime: a caller giving up.
    async fn after(ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    #[test]
    fn a_task_that_died_ends_the_stream() {
        let queue = Queue::new(2);
        let filled = queue.clone();
        let task = runtime()
            .spawn(async move {
                let _finish = Finish(filled);
                panic!("tonic panicked");
            })
            .abort_handle();
        let stream = Stream { queue, task };
        match stream.take(0, Duration::from_secs(5), never()) {
            Some(Item::End { status, .. }) => assert_eq!(status.code, tonic::Code::Internal as i32),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_message_given_back_is_taken_next() {
        let queue = Queue::new(4);
        queue.headers(Metadata::default());
        queue.push(Bytes::from_static(b"a"));
        queue.push(Bytes::from_static(b"b"));
        let stream = stream(queue.clone());
        let first = stream.take(0, Duration::from_millis(10), never()).unwrap();
        assert_eq!(first, message(1, b"a"));
        assert_eq!(stream.buffered(), 1);
        // The host discarded it: it goes back, ahead of "b".
        stream.give_back(first.clone());
        assert_eq!((stream.buffered(), stream.returned()), (2, 1));
        assert_eq!(stream.take(0, Duration::from_millis(10), never()).unwrap(), first);
        assert_eq!(stream.take(1, Duration::from_millis(10), never()).unwrap(), message(2, b"b"));
        // "a" was confirmed by seen = 1: giving it back now changes nothing.
        stream.give_back(first);
        queue.finish(StatusInfo::ok(Metadata::default()));
        let end = stream.take(2, Duration::from_millis(10), never()).unwrap();
        assert!(matches!(end, Item::End { sequence: 3, .. }));
        // The end stays; giving it back changes nothing.
        stream.give_back(end.clone());
        assert_eq!(stream.take(2, Duration::from_millis(10), never()).unwrap(), end);
        assert_eq!((stream.returned(), stream.repeated()), (1, 0));
    }

    #[test]
    fn a_message_the_reader_never_saw_comes_again() {
        let queue = Queue::new(4);
        queue.push(Bytes::from_static(b"a"));
        queue.push(Bytes::from_static(b"b"));
        queue.finish(StatusInfo::ok(Metadata::default()));
        let stream = stream(queue);
        assert_eq!(stream.take(0, Duration::from_millis(10), never()).unwrap(), message(1, b"a"));
        // Published, but the reader's seen is still 0: "a" again, not "b".
        assert_eq!(stream.take(0, Duration::from_millis(10), never()).unwrap(), message(1, b"a"));
        assert_eq!(stream.take(1, Duration::from_millis(10), never()).unwrap(), message(2, b"b"));
        // The end comes only once the last message is confirmed.
        assert_eq!(stream.take(1, Duration::from_millis(10), never()).unwrap(), message(2, b"b"));
        assert!(matches!(stream.take(2, Duration::from_millis(10), never()), Some(Item::End { sequence: 3, .. })));
        assert_eq!((stream.returned(), stream.repeated()), (0, 2));
    }

    #[test]
    fn a_message_given_back_before_the_end_comes_before_it() {
        let queue = Queue::new(4);
        queue.push(Bytes::from_static(b"last"));
        queue.finish(StatusInfo::ok(Metadata::default()));
        let stream = stream(queue);
        let last = stream.take(0, Duration::from_millis(10), never()).unwrap();
        stream.give_back(last.clone());
        assert_eq!(stream.take(0, Duration::from_millis(10), never()).unwrap(), last);
        assert!(matches!(stream.take(1, Duration::from_millis(10), never()), Some(Item::End { sequence: 2, .. })));
    }

    #[test]
    fn waiting_ends_at_the_limit_or_when_abandoned() {
        let stream = stream(Queue::new(1));
        let start = Instant::now();
        assert_eq!(stream.take(0, Duration::from_millis(50), never()), None);
        assert!(start.elapsed() >= Duration::from_millis(50));
        let start = Instant::now();
        assert_eq!(stream.take(0, Duration::from_secs(30), after(20)), None);
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        // Already given up: no wait at all.
        let start = Instant::now();
        assert_eq!(stream.take(0, Duration::from_secs(30), async {}), None);
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn a_waiting_reader_wakes_for_a_message() {
        let queue = Queue::new(2);
        let stream = stream(queue.clone());
        let pusher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            queue.push(Bytes::from_static(b"late"));
        });
        let start = Instant::now();
        assert_eq!(stream.take(0, Duration::from_secs(5), never()), Some(message(1, b"late")));
        assert!(start.elapsed() < Duration::from_secs(1));
        pusher.join().unwrap();
    }

    /// A reader that gives up at random moments while messages arrive, and
    /// misses some of the messages it took (given back, as when the host
    /// discards a result, or not received, as when the awaiting frame is
    /// cancelled), receives every message once, in order.
    #[test]
    fn abandoned_and_missed_takes_lose_nothing() {
        let queue = Queue::new(3);
        let stream = Arc::new(stream(queue.clone()));
        let producer = runtime().spawn(async move {
            for n in 0..400u32 {
                while !queue.room(None).await {}
                queue.push(Bytes::from(n.to_be_bytes().to_vec()));
                if n % 7 == 0 {
                    tokio::time::sleep(Duration::from_micros(300)).await;
                }
            }
            queue.finish(StatusInfo::ok(Metadata::default()));
        });
        let (mut received, mut seen, mut abandoned) = (Vec::new(), 0, 0);
        for round in 0u64.. {
            match stream.take(seen, Duration::from_secs(5), after(round % 3)) {
                Some(message @ Item::Message { .. }) if round % 5 == 0 => stream.give_back(message),
                Some(Item::Message { .. }) if round % 7 == 0 => {}
                Some(Item::Message { sequence, body }) => {
                    seen = sequence;
                    received.push(u32::from_be_bytes(body.as_ref().try_into().unwrap()));
                }
                Some(Item::End { .. }) => break,
                None => abandoned += 1,
            }
        }
        runtime().block_on(producer).unwrap();
        assert_eq!(received, (0..400).collect::<Vec<_>>());
        let (returned, repeated) = (stream.returned(), stream.repeated());
        assert!(returned > 0 && repeated > 0 && abandoned > 0, "{returned} {repeated} {abandoned}");
    }

    #[test]
    fn a_full_queue_makes_the_producer_wait() {
        let queue = Queue::new(2);
        queue.push(Bytes::from_static(b"1"));
        queue.push(Bytes::from_static(b"2"));
        assert!(!queue.has_space());
        let waiting = queue.clone();
        let room = runtime().spawn(async move { waiting.room(None).await });
        std::thread::sleep(Duration::from_millis(30));
        assert!(!room.is_finished());
        let stream = stream(queue.clone());
        stream.take(0, Duration::from_millis(1), never()).unwrap();
        assert!(runtime().block_on(room).unwrap());
    }

    #[test]
    fn cancel_ends_with_cancelled_and_drops_queued_and_returned_messages() {
        let queue = Queue::new(4);
        queue.push(Bytes::from_static(b"1"));
        queue.push(Bytes::from_static(b"2"));
        let stream = stream(queue);
        let taken = stream.take(0, Duration::from_millis(1), never()).unwrap();
        stream.cancel();
        assert_eq!(stream.buffered(), 0);
        stream.give_back(taken);
        assert_eq!((stream.buffered(), stream.returned()), (0, 0));
        match stream.take(1, Duration::from_millis(1), never()) {
            Some(Item::End { status, .. }) => assert_eq!(status.code, tonic::Code::Cancelled as i32),
            other => panic!("{other:?}"),
        }
    }
}
