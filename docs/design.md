# Design

## Choosing the client

gRPC is HTTP/2 framing, flow control, HPACK, the gRPC message envelope, status trailers and
deadline headers. None of that is worth writing again in Okkama or in a thin adapter, so the
package wraps an existing Rust client. Candidates, compared on 2026-12-04 with `cargo info`:

| | tonic 0.14.9 | grpcio 0.13.0 | grpc 0.9.0 (grpc/grpc-rust) |
|---|---|---|---|
| Implementation | pure Rust over hyper 1 and h2, Tokio | bindings to gRPC C core (C++) | pure Rust, the newer official implementation |
| Unary and server streaming | yes | yes | yes |
| Raw-bytes messages | yes: a custom `Codec` | yes | young API |
| Deadlines | `grpc-timeout` header; client timeout only for the response headers | yes | yes |
| TLS | rustls (ring or aws-lc), PEM roots, client identity | BoringSSL/OpenSSL | rustls |
| Build | Rust only | CMake, a C++ compiler, several minutes | Rust only |
| License | MIT | Apache-2.0 | MIT |

The ticket names tonic, and it fits: the most used Rust gRPC stack, pure Rust (no C toolchain
in a Blade build), a codec trait that passes messages through as bytes, and rustls. grpcio
would add a C++ build to every consumer's `blade build`. The `grpc` crate is newer and its API
still moves.

tonic's gaps are covered in `core`: its client enforces a deadline only until the response
headers arrive, and it reports its own timeout as CANCELLED. `core` enforces the deadline over
the whole call or stream and reports DEADLINE_EXCEEDED, as grpc-go and grpc-java do.

## Messages across the ABI: bytes and an Okkama protobuf codec

Two ways were weighed:

1. **Bytes, with the protobuf wire format written and read in Okkama** (`grpc/proto`). The
   native side never parses a message; the Okkama side names each field by number and type.
2. **Dynamic messages** with prost-reflect: the extension loads a descriptor set (compiled from
   `.proto` at run time with protox) and converts between messages and something ABI 1 can
   carry.

The package takes 1. ABI 1 has no nested values (arrays and maps of scalars only), so 2 would
have to flatten every message into JSON text or parallel arrays and back, losing types (64-bit
integers, bytes) or adding a second encoding. It would also put a protobuf compiler and
descriptor handling into the native library, while the ticket keeps a code generator out of
this slice. Bytes keep the extension a transport: what it moves is exactly what goes on the
wire, and `grpc/proto` stays testable with `okkama run -t` and no native code. The cost is that
the caller writes field numbers by hand; a code generator can later produce `ProtoWriter` and
`ProtoMessage` calls without any change to the native side.

`grpc/proto` covers all scalar types (varint with two's-complement negatives, zigzag, fixed32,
fixed64, float, double), strings, bytes, nested and repeated messages, packed and unpacked
repeated scalars, and the reading rules of the protobuf spec (absent scalars read as defaults,
last value wins, repeated message occurrences merge). Groups are refused. The end-to-end tests
send every field type of `SayRequest` and compare what the prost-generated server decoded and
re-encoded; the interop tests do the same against grpcbin's grpc-go encoder.

## Layers

```
src/grpc.ok         Okkama: targets, options, calls, channels, streams, statuses, typed errors (module grpc)
src/proto.ok        Okkama: protobuf wire format (module grpc/proto)
src/native.ok       Okkama: native declarations (module grpc/native)
native/src/lib.rs   SDK glue: settings maps in, states and flat values out
core/               tonic adapter: Channel, Call, Reply, Stream, StatusInfo; no SDK dependency
testserver/         independent tonic server generated from tests/proto/echo.proto (tests only)
```

`core` builds and tests on its own: unit tests, live tests against the test server started
in-process, interop tests against grpcbin. `native` needs the SDK; CI packs the SDK candidate
(Okkama-lang/okkama#1238) and builds it through Cargo source replacement.

## Waiting, cancellation and cleanup

Every call runs as a task on the adapter's own Tokio runtime (two worker threads for the
process): Okkama's reactor is not shared with extensions. The `#[native(blocking)]` function
that started it waits with `block_on` on the host's pool thread, racing the call against
`cancel.wait()`, the SDK's future for the host's cancellation request (#1289). The SDK's one
cancellation watcher thread wakes it within about 2 ms of the request, so a 100 ms `Within`
returns after 102–107 ms (it was up to one 10 ms polling slice more with 0.7.3's poll-only
`Cancel`). The registration ends when the wait returns; no thread outlives the call. Readers
wait on a `tokio::sync::Notify` registered before each check, so no change is missed.

| Operation | When the caller is cancelled (task, `Within`, `Before`) | Server side |
|---|---|---|
| unary | the task is aborted, which drops the HTTP/2 stream | RST_STREAM(CANCEL): the handler is dropped; the test server counts it. Outcome unknown. |
| stream open | the same | the same |
| `next()` | the wait ends; the stream stays usable; a message it took comes again | nothing; the stream goes on |
| `GrpcStream.cancel()`, stream out of scope | the reader task is aborted, queued messages dropped | RST_STREAM(CANCEL) |
| deadline passed | the call or stream ends with DEADLINE_EXCEEDED | RST_STREAM(CANCEL); the server also had `grpc-timeout` |

`grpc/native.workers()` counts live call and stream tasks in the process. The tests check it
returns to 0 after cancellation and after a stream goes out of scope, and that the server's
count of running streams does too.

## Server streams: a bounded queue and lossless pulls

One reader task per stream moves messages from tonic into a queue of at most `stream_buffer`
messages (16 by default). When the queue is full the task stops polling tonic, hyper stops
releasing HTTP/2 flow-control capacity, and the server blocks once the stream window
(`stream_window`, 1 MiB by default) is full. Memory per stream is therefore bounded by about
`stream_buffer × max_message_bytes + stream_window`. Measured: a reader that took 3 of
100 000 ticks of 1 KiB, with `stream_buffer` 4 and a 64 KiB window, held the server at 66
produced ticks, and that number stayed constant while it did not read. A full read of 50 000
ticks of 4 KiB (205 MB) ran with a maximum resident set of 43 MB, the same as for 1 000 ticks.

A message can be taken by a `next()` and still not reach the program in two ways, and each has
its own remedy:

1. **The host discards the result.** A blocking call that is cancelled has its result dropped
   by the host, also when the cancellation arrives just after the function returned. The native
   `next` returns `Taken<Option<Reply>>` (#1290): when the result is not published, the SDK
   calls the give-back with the message, which puts it back at the front of the queue, before
   the cancelled future settles. Counted by `stream_returned`.
2. **The result reached the wrapper frame but not its caller.** A message can be published to a
   `GrpcStream.next()` frame whose caller is being cancelled; the frame may or may not get to
   record it before it stops. So `next(seen)` also passes `seen`, the sequence number of the last
   message the wrapper received: the message handed out last stays held, unconfirmed, until a
   later call confirms it, and a `seen` older than it hands it out again. Counted by
   `stream_repeated`. (This is the okkama-kafka pattern; `Taken` alone was meant to make it
   unnecessary.)

A third case is the caller's: the limit passes after `next()`'s last `await` finished. The
cancellation request then waits for a next `await` that never comes, `next()` produces the
message, and `Within` throws `TimedOut`; the message is in the origin future, not lost
(Okkama's current contract, Okkama-lang/okkama#1335, a decision for the Okkama owner). Two
patterns are right whatever that decision is:

1. Put the native call itself under `Within` and parse outside. An unpublished native result is
   protected by #1302 and `Taken`. But that means handing callers `grpc/native` values instead
   of `GrpcStream.next()`.
2. Keep the origin future and `await` it after `TimedOut`: it gives the message, or throws
   `Cancelled` when `next()` was stopped, and then `Taken` or `seen` has the message for the
   following `next()`.

The package takes 2: it works with `GrpcStream.next()` as it is, needs no second API, and stays
correct if #1335 makes the value win (then the `catch` is never reached). Okkama 0.7.4 did make
the value win: there a plain `catch` around `Within` loses nothing for this one-frame wrapper
(`tests/cancel-race-plain.ok`: 0 of 12 000), and the pattern matters only for code that must
also run on 0.7.3. README shows it and
`tests/cancel-race.ok` checks it in CI: 0 of 12 000 ticks lost with `Within` limits of 1 to
3 ms around each `next()`, where 13 limits passed after `next()` had finished; without keeping
the origin, 6 of 12 000 were lost. With `Within` directly around the native `next` (pattern 1),
nothing was lost either (tests/live.ok).

The queue's bound counts queued messages; the unconfirmed one is held besides them, so a stream
holds at most `stream_buffer + 1` messages.

A stream's end (status and trailers) is sticky: every later `next()` returns it again.

## Statuses, outcomes and errors

A call's status is a value (`Reply`, `Item::End`), not a failure: the native side reports
code, message, `grpc-status-details-bin` and metadata, and the Okkama wrapper decides what to
throw. Okkama error payloads hold only scalars and enums, so `GrpcError.status` carries code,
message and outcome; the details and trailers are on `GrpcStatus`, reachable through
`GrpcChannel.unary` and `GrpcStream.status`.

The outcome tells whether the server may have run the call:

- `not_sent`: the failure is a tonic `ConnectError` (TCP connect, TLS handshake). Nothing left
  the client.
- `unknown`: the deadline passed, the call was cancelled, or a transport error came after the
  request left (a tonic status with a source error).
- `answered`: a status the server sent, or tonic's verdict on the server's response (a message
  over the size limit, a protocol error).

The package never retries and never hedges. tonic's own errors are mapped by tonic; a
TIMEOUT is rewritten to DEADLINE_EXCEEDED. tonic panics on a `grpc-status-details-bin` header
that is not base64 (`Status::from_header_map`); the panic stays inside the call's task, and the
call ends with INTERNAL and outcome unknown instead of hanging.

Errors never contain metadata values, message bytes or key material: request metadata is
validated with messages that name the entry but not its value, `Debug` of request metadata
and TLS settings shows names only, and secret entries (`GrpcCall.concealed`) are sent with
HPACK's never-indexed flag. Status messages are the server's text and are passed on as they
are.

## TLS

rustls with the ring provider, through tonic. Roots are a PEM file (`GrpcTls(authority)`) or
the system's (rustls-native-certs). The certificate chain and the host name (or
`GrpcTls.named`) are always verified; there is no option to turn verification off. Mutual TLS
takes PEM files for the chain and the key. Tested: a trusted CA, an untrusted CA (UNAVAILABLE,
not sent), a wrong name, a server that requires a client certificate with and without one, and
grpcbin's self-signed certificate (refused).

## Metadata

Request names must be lowercase `a-z 0-9 - _ .`; `grpc-*`, `:`-pseudo headers and HTTP/2
connection headers are refused. A name ending in `-bin` carries bytes (base64 on the wire,
decoded on receipt); others visible ASCII. Response metadata leaves out `content-type` and the
`grpc-status`/`grpc-message`/`grpc-status-details-bin` headers. tonic merges a unary call's
trailers into its response metadata, so `GrpcReply.metadata()` holds both; streams keep headers
(`GrpcStream.headers`) and trailers (`GrpcStream.trailers`) apart.
