//! The client against the independent test server (testserver/, generated
//! from tests/proto/echo.proto), started in-process on its own runtime:
//! plaintext, TLS and mutual TLS listeners on ephemeral ports.
//!
//! TLS material comes from scripts/test-certs.sh (GRPC_TEST_CERTS, default
//! ../.test/certs); the TLS tests fail, not skip, without it.

use bytes::Bytes;
use grpc_core::{Call, Channel, ChannelOptions, Item, Outcome, Stream, Tls, never, runtime};
use grpc_testserver::proto::{
    CountRequest, FailRequest, Inner, SayReply, SayRequest, SleepRequest, StatsReply, StatsRequest, Tick,
};
use grpc_testserver::{Lab, spawn};
use prost::Message;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};
use tonic::Code;

struct Servers {
    plain: SocketAddr,
    tls: SocketAddr,
    mtls: SocketAddr,
}

fn certs() -> PathBuf {
    std::env::var_os("GRPC_TEST_CERTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.test/certs"))
}

fn pem(name: &str) -> Vec<u8> {
    let path = certs().join(name);
    std::fs::read(&path).unwrap_or_else(|_| panic!("{} is missing: run scripts/test-certs.sh", path.display()))
}

fn servers() -> &'static Servers {
    static SERVERS: OnceLock<Servers> = OnceLock::new();
    SERVERS.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            runtime.block_on(async {
                let lab = Lab::default();
                let tls = grpc_testserver::Tls {
                    certificate: pem("server.pem"),
                    key: pem("server-key.pem"),
                    client_ca: None,
                };
                let mtls = grpc_testserver::Tls { client_ca: Some(pem("ca.pem")), ..tls.clone() };
                let plain = spawn(lab.clone(), None).await;
                let tls = spawn(lab.clone(), Some(tls)).await;
                let mtls = spawn(lab, Some(mtls)).await;
                sender.send(Servers { plain, tls, mtls }).unwrap();
                std::future::pending::<()>().await;
            });
        });
        receiver.recv().expect("the test server started")
    })
}

/// Tests that count the process's live workers run alone; the others share.
static WORKERS: RwLock<()> = RwLock::new(());

fn shared() -> RwLockReadGuard<'static, ()> {
    WORKERS.read().unwrap_or_else(|poison| poison.into_inner())
}

fn alone() -> RwLockWriteGuard<'static, ()> {
    WORKERS.write().unwrap_or_else(|poison| poison.into_inner())
}

fn plain() -> Channel {
    Channel::new(&ChannelOptions::new(format!("http://{}", servers().plain))).unwrap()
}

const ECHO: &str = "/okkama.grpc.test.v1.Echo/";

fn call(method: &str, message: impl Message) -> Call {
    Call::new(format!("{ECHO}{method}"), message.encode_to_vec())
}

/// A caller that gives up after `ms`.
async fn after(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

fn unary(channel: &Channel, call: &Call) -> grpc_core::Reply {
    channel.unary(call, never()).unwrap()
}

fn decode<M: Message + Default>(reply: &grpc_core::Reply) -> M {
    assert_eq!(reply.status.code, 0, "{:?}", reply.status);
    M::decode(reply.message.clone().unwrap()).unwrap()
}

fn stats(channel: &Channel, tag: &str) -> StatsReply {
    decode(&unary(channel, &call("Stats", StatsRequest { tag: tag.to_owned() })))
}

/// Waits up to 5 s for a condition that the server or the runtime reaches asynchronously.
fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(5), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn read_all(stream: &Stream) -> (Vec<Bytes>, grpc_core::StatusInfo) {
    let (mut messages, mut seen) = (Vec::new(), 0);
    loop {
        match stream.take(seen, Duration::from_secs(10), never()).expect("an item within 10 s") {
            Item::Message { sequence, body } => {
                seen = sequence;
                messages.push(body);
            }
            Item::End { status, .. } => return (messages, status),
        }
    }
}

#[test]
fn unary_round_trip_with_metadata_and_deadline() {
    let _guard = shared();
    let channel = plain();
    let request = SayRequest {
        text: "Okkama".into(),
        number: -5,
        signed: -300,
        blob: vec![0, 255],
        inner: Some(Inner { name: "in".into(), deltas: vec![-1, 2] }),
        ..SayRequest::default()
    };
    let reply = unary(
        &channel,
        &call("Say", request.clone())
            .metadata("x-trace", b"t-1", false)
            .metadata("x-raw-bin", &[0, 1, 255], false)
            .metadata("authorization", b"Bearer test-token", true)
            .deadline(Duration::from_secs(3)),
    );
    let answer: SayReply = decode(&reply);
    assert_eq!(answer.text, "hello, Okkama");
    assert_eq!(answer.echo.unwrap(), request);
    assert!((2000..=3000).contains(&answer.timeout_ms), "the server saw grpc-timeout {}", answer.timeout_ms);
    let names: Vec<_> = answer.metadata.iter().map(|h| (h.name.as_str(), h.value.as_slice())).collect();
    assert!(names.contains(&("x-trace", b"t-1".as_slice())));
    assert!(names.contains(&("x-raw-bin", [0u8, 1, 255].as_slice())));
    assert!(names.contains(&("authorization", b"Bearer test-token".as_slice())));
    assert_eq!(reply.metadata.get("x-served-by"), Some(b"okkama-grpc-testserver".as_slice()));
    assert_eq!(reply.metadata.get("x-raw-bin"), Some([0u8, 159, 255].as_slice()));
    assert!(reply.metadata.get("content-type").is_none());
}

#[test]
fn a_status_carries_code_message_details_and_trailers() {
    let _guard = shared();
    let channel = plain();
    let reply = unary(&channel, &call("Fail", FailRequest { code: 8, message: "slow down".into(), details: true }));
    assert_eq!(reply.message, None);
    assert_eq!(reply.status.code, Code::ResourceExhausted as i32);
    assert_eq!(reply.status.message, "slow down");
    assert_eq!(reply.status.outcome, Outcome::Answered);
    assert_eq!(reply.status.metadata.get("x-failure-id"), Some(b"42".as_slice()));
    assert_eq!(reply.status.metadata.get("x-trace-bin"), Some([1u8, 2, 3, 250].as_slice()));
    let details = tonic_types::Status::decode(reply.status.details.as_slice()).unwrap();
    assert_eq!(details.code, 8);
    let types: Vec<_> = details.details.iter().map(|any| any.type_url.as_str()).collect();
    assert_eq!(types, ["type.googleapis.com/google.rpc.RetryInfo", "type.googleapis.com/google.rpc.ErrorInfo"]);
    let plain_failure =
        unary(&channel, &call("Fail", FailRequest { code: 5, message: "no user 7".into(), details: false }));
    assert_eq!((plain_failure.status.code, plain_failure.status.details.len()), (5, 0));
    let missing = unary(&channel, &Call::new("/okkama.grpc.test.v1.Echo/Nope", Bytes::new()));
    assert_eq!(missing.status.code, Code::Unimplemented as i32);
}

#[test]
fn a_deadline_ends_the_call_and_reaches_the_server() {
    let _guard = shared();
    let channel = plain();
    let start = Instant::now();
    let reply = unary(
        &channel,
        &call("Sleep", SleepRequest { delay_ms: 3000, tag: "deadline".into() }).deadline(Duration::from_millis(200)),
    );
    assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
    assert_eq!(reply.status.code, Code::DeadlineExceeded as i32, "{:?}", reply.status);
    assert_eq!(reply.status.outcome, Outcome::Unknown);
    assert_eq!(stats(&channel, "deadline").deadlines, 1);
}

#[test]
fn a_stopped_unary_call_is_cancelled_on_the_server() {
    let _guard = alone();
    let channel = plain();
    let start = Instant::now();
    let failure =
        channel.unary(&call("Sleep", SleepRequest { delay_ms: 10_000, tag: "unary-stop".into() }), after(150));
    assert_eq!(failure.unwrap_err().kind, "cancelled");
    assert!(start.elapsed() < Duration::from_millis(1000));
    eventually("the server saw the cancellation", || stats(&channel, "unary-stop").cancelled == 1);
    eventually("no worker left", || runtime::workers() == 0);
    let after: SayReply =
        decode(&unary(&channel, &call("Say", SayRequest { text: "again".into(), ..Default::default() })));
    assert_eq!(after.text, "hello, again");
}

#[test]
fn a_server_stream_delivers_every_message_then_its_status() {
    let _guard = shared();
    let channel = plain();
    let stream = channel
        .open(&call("Count", CountRequest { count: 200, size: 10, tag: "all".into(), ..Default::default() }), never())
        .unwrap();
    assert_eq!(stream.headers().get("x-served-by"), Some(b"okkama-grpc-testserver".as_slice()));
    let (messages, status) = read_all(&stream);
    assert_eq!(status.code, 0, "{status:?}");
    let indexes: Vec<i64> = messages.iter().map(|m| Tick::decode(m.clone()).unwrap().index).collect();
    assert_eq!(indexes, (0..200).collect::<Vec<_>>());
    eventually("the server completed the stream", || stats(&channel, "all").completed == 1);

    let failing = channel
        .open(
            &call(
                "Count",
                CountRequest { count: 3, final_code: 9, final_message: "stop".into(), ..Default::default() },
            ),
            never(),
        )
        .unwrap();
    let (messages, status) = read_all(&failing);
    assert_eq!((messages.len(), status.code, status.message.as_str()), (3, 9, "stop"));

    let refused =
        channel.open(&call("Count", CountRequest { count: 1, size: -1, ..Default::default() }), never()).unwrap();
    let (messages, status) = read_all(&refused);
    assert_eq!((messages.len(), status.code, status.outcome), (0, Code::InvalidArgument as i32, Outcome::Answered));
}

#[test]
fn a_slow_reader_holds_the_server_back_and_cancel_cleans_up() {
    let _guard = alone();
    let mut options = ChannelOptions::new(format!("http://{}", servers().plain));
    options.stream_buffer = 4;
    options.stream_window = 65535;
    let channel = Channel::new(&options).unwrap();
    let tag = "slow";
    let stream = channel
        .open(
            &call("Count", CountRequest { count: 100_000, size: 1024, tag: tag.into(), ..Default::default() }),
            never(),
        )
        .unwrap();
    for seen in 0..3 {
        stream.take(seen, Duration::from_secs(5), never()).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    let plateau = stats(&channel, tag).produced;
    std::thread::sleep(Duration::from_millis(500));
    let later = stats(&channel, tag).produced;
    assert_eq!(plateau, later, "the server kept producing while nobody read");
    eprintln!("a reader that took 3 ticks held the server at {later} produced ticks");
    // 4 buffered + a 64 KiB stream window of 1 KiB ticks + tonic's and h2's own send buffers.
    assert!(later < 200, "the server produced {later} ticks for a reader that took 3");
    assert!(stream.buffered() <= 4);
    stream.cancel();
    eventually("the server saw the stream cancelled", || {
        let now = stats(&channel, tag);
        now.cancelled == 1 && now.active == 0
    });
    eventually("no worker left", || runtime::workers() == 0);
    let after: SayReply =
        decode(&unary(&channel, &call("Say", SayRequest { text: "next".into(), ..Default::default() })));
    assert_eq!(after.text, "hello, next");
}

#[test]
fn dropping_a_stream_cancels_it() {
    let _guard = alone();
    let channel = plain();
    let stream = channel
        .open(
            &call("Count", CountRequest { count: 1000, interval_ms: 20, tag: "drop".into(), ..Default::default() }),
            never(),
        )
        .unwrap();
    stream.take(0, Duration::from_secs(5), never()).unwrap();
    drop(stream);
    eventually("the server saw the stream cancelled", || stats(&channel, "drop").cancelled == 1);
    eventually("no worker left", || runtime::workers() == 0);
}

#[test]
fn a_stream_deadline_ends_it_on_both_sides() {
    let _guard = shared();
    let channel = plain();
    let start = Instant::now();
    let stream = channel
        .open(
            &call(
                "Count",
                CountRequest { count: 1000, interval_ms: 20, tag: "stream-deadline".into(), ..Default::default() },
            )
            .deadline(Duration::from_millis(300)),
            never(),
        )
        .unwrap();
    let (messages, status) = read_all(&stream);
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert!(!messages.is_empty() && messages.len() < 100, "{}", messages.len());
    assert_eq!((status.code, status.outcome), (Code::DeadlineExceeded as i32, Outcome::Unknown));
    eventually("the server ended the stream", || stats(&channel, "stream-deadline").active == 0);
}

#[test]
fn a_waiting_take_gives_up_when_abandoned_and_loses_nothing() {
    let _guard = shared();
    let channel = plain();
    let stream = channel
        .open(&call("Count", CountRequest { count: 2, interval_ms: 600, ..Default::default() }), never())
        .unwrap();
    let first = stream.take(0, Duration::from_secs(5), never()).unwrap();
    let start = Instant::now();
    assert_eq!(stream.take(1, Duration::from_secs(5), after(100)), None);
    assert!(start.elapsed() < Duration::from_millis(500));
    let second = stream.take(1, Duration::from_secs(5), never()).unwrap();
    assert_eq!((first.sequence(), second.sequence()), (1, 2));
    // Taken, but the host never delivered it: given back, it is taken again.
    stream.give_back(second.clone());
    assert_eq!(stream.take(1, Duration::from_secs(5), never()).unwrap(), second);
    // Delivered, but the reader never saw it: its seen is still 1.
    assert_eq!(stream.take(1, Duration::from_secs(5), never()).unwrap(), second);
    assert!(matches!(stream.take(2, Duration::from_secs(5), never()), Some(Item::End { .. })));
    assert_eq!((stream.returned(), stream.repeated()), (1, 1));
}

/// Takes that give up at limits of 0 to 2 ms while ticks arrive about every
/// millisecond, with every fourth message given back as if the host had
/// discarded it and every seventh never seen by the reader: every tick
/// arrives once, in order, and the server finishes the stream.
#[test]
fn abandoned_takes_in_the_middle_of_a_stream_lose_nothing() {
    let _guard = shared();
    let channel = plain();
    let stream = channel
        .open(
            &call(
                "Count",
                CountRequest { count: 300, size: 16, interval_ms: 1, tag: "midway".into(), ..Default::default() },
            ),
            never(),
        )
        .unwrap();
    let (mut indexes, mut seen, mut abandoned) = (Vec::new(), 0, 0);
    for round in 0u64.. {
        match stream.take(seen, Duration::from_secs(10), after(round % 3)) {
            Some(message @ Item::Message { .. }) if round % 4 == 0 => stream.give_back(message),
            Some(Item::Message { .. }) if round % 7 == 0 => {}
            Some(Item::Message { sequence, body }) => {
                seen = sequence;
                indexes.push(Tick::decode(body).unwrap().index);
            }
            Some(Item::End { status, .. }) => {
                assert_eq!(status.code, 0, "{status:?}");
                break;
            }
            None => abandoned += 1,
        }
    }
    assert_eq!(indexes, (0..300).collect::<Vec<_>>());
    let (returned, repeated) = (stream.returned(), stream.repeated());
    assert!(abandoned > 0 && returned > 0 && repeated > 0, "{abandoned} {returned} {repeated}");
    eventually("the server completed the stream", || stats(&channel, "midway").completed == 1);
}

#[test]
fn an_unreachable_server_was_not_sent_to() {
    let _guard = shared();
    let channel = Channel::new(&ChannelOptions::new("http://127.0.0.1:1")).unwrap();
    let reply = unary(&channel, &call("Say", SayRequest::default()));
    assert_eq!((reply.status.code, reply.status.outcome), (Code::Unavailable as i32, Outcome::NotSent));
    let stream = channel.open(&call("Count", CountRequest::default()), never()).unwrap();
    let (_, status) = read_all(&stream);
    assert_eq!((status.code, status.outcome), (Code::Unavailable as i32, Outcome::NotSent));
}

#[test]
fn a_message_over_the_limit_is_refused() {
    let _guard = shared();
    let mut options = ChannelOptions::new(format!("http://{}", servers().plain));
    options.max_message_bytes = 64 * 1024;
    let channel = Channel::new(&options).unwrap();
    let stream =
        channel.open(&call("Count", CountRequest { count: 1, size: 100_000, ..Default::default() }), never()).unwrap();
    let (messages, status) = read_all(&stream);
    assert!(messages.is_empty());
    assert!([Code::OutOfRange as i32, Code::ResourceExhausted as i32].contains(&status.code), "{status:?}");
    let big = SayRequest { blob: vec![7; 100_000], ..Default::default() };
    let reply = unary(&channel, &call("Say", big));
    assert_ne!(reply.status.code, 0);
}

fn secure(address: SocketAddr, ca: &str, identity: bool, domain: Option<&str>) -> Channel {
    let mut options = ChannelOptions::new(format!("https://localhost:{}", address.port()));
    options.tls = Some(Tls {
        ca: Some(pem(ca)),
        identity: identity.then(|| (pem("client.pem"), pem("client-key.pem"))),
        domain: domain.map(str::to_owned),
    });
    Channel::new(&options).unwrap()
}

#[test]
fn tls_verifies_the_server_and_mutual_tls_the_client() {
    let _guard = shared();
    let servers = servers();
    let hello = || call("Say", SayRequest { text: "tls".into(), ..Default::default() });
    let answer: SayReply = decode(&unary(&secure(servers.tls, "ca.pem", false, None), &hello()));
    assert_eq!((answer.text.as_str(), answer.client.as_str()), ("hello, tls", ""));

    let untrusted = unary(&secure(servers.tls, "other-ca.pem", false, None), &hello());
    assert_eq!((untrusted.status.code, untrusted.status.outcome), (Code::Unavailable as i32, Outcome::NotSent));
    assert!(untrusted.status.message.to_lowercase().contains("certificate"), "{}", untrusted.status.message);

    let renamed = unary(&secure(servers.tls, "ca.pem", false, Some("other.example")), &hello());
    assert_eq!(renamed.status.code, Code::Unavailable as i32, "{:?}", renamed.status);

    let mutual: SayReply = decode(&unary(&secure(servers.mtls, "ca.pem", true, None), &hello()));
    assert_eq!(mutual.client, "verified");
    let anonymous = unary(&secure(servers.mtls, "ca.pem", false, None), &hello());
    assert_ne!(anonymous.status.code, 0, "the server took a client without a certificate");
    let shown = format!("{anonymous:?}");
    assert!(!shown.contains("PRIVATE KEY"), "{shown}");
}

#[test]
fn many_threads_share_one_channel() {
    let _guard = shared();
    let channel = plain();
    std::thread::scope(|scope| {
        let unary_calls: Vec<_> = (0..32)
            .map(|n| {
                let channel = &channel;
                scope.spawn(move || {
                    let answer: SayReply =
                        decode(&unary(channel, &call("Say", SayRequest { text: n.to_string(), ..Default::default() })));
                    assert_eq!(answer.text, format!("hello, {n}"));
                })
            })
            .collect();
        let streams: Vec<_> = (0..4)
            .map(|_| {
                let channel = &channel;
                scope.spawn(move || {
                    let stream = channel
                        .open(&call("Count", CountRequest { count: 50, size: 100, ..Default::default() }), never())
                        .unwrap();
                    let (messages, status) = read_all(&stream);
                    assert_eq!((messages.len(), status.code), (50, 0));
                })
            })
            .collect();
        for handle in unary_calls.into_iter().chain(streams) {
            handle.join().unwrap();
        }
    });
}
