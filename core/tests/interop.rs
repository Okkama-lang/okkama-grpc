//! The client against grpcbin (scripts/grpcbin-up.sh), a grpc-go server.
//! GRPCBIN_PLAIN (default 127.0.0.1:59000) says where it is; the tests fail,
//! not skip, when it is not running. Messages follow grpcbin.proto.

use grpc_core::{Call, Channel, ChannelOptions, Item, Outcome};
use prost::Message;
use std::time::Duration;
use tonic::Code;

#[derive(Clone, PartialEq, Message)]
struct Sub {
    #[prost(string, tag = "1")]
    f_string: String,
}

#[derive(Clone, PartialEq, Message)]
struct DummyMessage {
    #[prost(string, tag = "1")]
    f_string: String,
    #[prost(string, repeated, tag = "2")]
    f_strings: Vec<String>,
    #[prost(int32, tag = "3")]
    f_int32: i32,
    #[prost(message, optional, tag = "7")]
    f_sub: Option<Sub>,
    #[prost(bool, tag = "9")]
    f_bool: bool,
    #[prost(int64, tag = "11")]
    f_int64: i64,
    #[prost(bytes = "vec", tag = "13")]
    f_bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct SpecificErrorRequest {
    #[prost(uint32, tag = "1")]
    code: u32,
    #[prost(string, tag = "2")]
    reason: String,
}

fn channel() -> Channel {
    let address = std::env::var("GRPCBIN_PLAIN").unwrap_or_else(|_| "127.0.0.1:59000".to_owned());
    Channel::new(&ChannelOptions::new(format!("http://{address}"))).unwrap()
}

fn never() -> bool {
    false
}

#[test]
fn grpc_go_echoes_a_unary_message() {
    let request = DummyMessage {
        f_string: "tonic".into(),
        f_strings: vec!["a".into(), "b".into()],
        f_int32: -42,
        f_sub: Some(Sub { f_string: "sub".into() }),
        f_bool: true,
        f_int64: -9_000_000_000,
        f_bytes: vec![0, 255],
    };
    let call = Call::new("/grpcbin.GRPCBin/DummyUnary", request.encode_to_vec()).deadline(Duration::from_secs(10));
    let reply = channel().unary(&call, &never).unwrap();
    assert_eq!(reply.status.code, 0, "{:?} (is grpcbin running? scripts/grpcbin-up.sh)", reply.status);
    assert_eq!(DummyMessage::decode(reply.message.unwrap()).unwrap(), request);
}

#[test]
fn grpc_go_streams_and_fails_with_its_status() {
    let channel = channel();
    let call = Call::new(
        "/grpcbin.GRPCBin/DummyServerStream",
        DummyMessage { f_string: "x".into(), ..Default::default() }.encode_to_vec(),
    );
    let stream = channel.open(&call, &never).unwrap();
    let mut seen = 0;
    let mut messages = 0;
    loop {
        match stream.next(seen, Duration::from_secs(10), &never).expect("an item within 10 s") {
            Item::Message { sequence, .. } => {
                seen = sequence;
                messages += 1;
            }
            Item::End { status, .. } => {
                assert_eq!(status.code, 0, "{status:?}");
                break;
            }
        }
    }
    assert_eq!(messages, 10);
    let failing = Call::new(
        "/grpcbin.GRPCBin/SpecificError",
        SpecificErrorRequest { code: 5, reason: "because".into() }.encode_to_vec(),
    );
    let reply = channel.unary(&failing, &never).unwrap();
    assert_eq!((reply.status.code, reply.status.message.as_str()), (Code::NotFound as i32, "because"));
    assert_eq!(reply.status.outcome, Outcome::Answered);
}
