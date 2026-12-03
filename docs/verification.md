# Verification record

What was run where, for 0.1.0 (2026-12-04). Hosted CI covers the Okkama modules and the Rust
core on Linux x86_64; everything that needs the native library was run locally, because the
Rust SDK is not published (Okkama-lang/okkama#1238).

Toolchain: released Okkama/Blade 0.7.2 (archives checked against their `.sha256`), Rust 1.97.1,
SDK `okkama-ext` 0.1.0 at d79ec7cc4 (with #1257), tonic 0.14.9. Servers: the package's test
server (`testserver/`, tonic, generated from `tests/proto/echo.proto`) with plaintext, TLS and
mutual-TLS listeners; grpcbin (grpc-go, `moul/grpcbin` pinned by digest in
`scripts/grpcbin-up.sh`, linux/amd64 under Docker emulation on the Mac).

## macOS arm64 (native)

| Check | Result |
|---|---|
| `okkama fmt --check`, `okkama lint`, `okkama check` of `src/` and `tests/` | clean |
| `okkama run -t src/proto.ok` | 4 tests and 2 doc examples pass |
| `okkama run -t src/grpc.ok` | 6 tests pass |
| core unit tests (`cargo test --lib`) | 16 pass |
| core live tests (`--test live`, in-process test server) | 13 pass |
| core interop tests (`--test interop`, grpcbin) | 2 pass |
| `okkama ext declare` of the library | matches `src/native.ok` (20 functions, 3 native objects) |
| `okkama run -t --ext LIB tests/live.ok` | 13 pass, with the library built directly and with the one `blade build` built |
| `okkama run -t --ext LIB tests/interop.ok` | 5 pass |
| `scripts/consumer-smoke.sh` for both README examples | clean external project from `git archive HEAD`: `blade sync`, `okkama check`, `blade build` (release, `--locked`, about 21 s), `blade run` output equal to `tests/readme/*.out`, `blade run --no-native` refused |

What the end-to-end tests establish, through the released toolchain and the native library:

- Unary round trip of every protobuf field type (negative int64, sint64, uint64 and fixed64 at
  2^64-1, double, float, bool, packed and repeated fields, nested and repeated messages,
  non-ASCII strings), encoded by `grpc/proto`, decoded and re-encoded by prost, decoded again.
- Request metadata (text, `-bin`, concealed `authorization`) reaches the server; response
  headers and `-bin` values come back decoded; the server sees `grpc-timeout` of the deadline.
- Statuses: typed `GrpcError.status` with code, message and outcome; details decode to
  google.rpc.RetryInfo and ErrorInfo; trailers; UNIMPLEMENTED for an unknown method.
- Deadline: a 200 ms deadline on a 3 s call ends in under 1.5 s with DEADLINE_EXCEEDED and
  outcome unknown; on a stream it ends both sides.
- Cancellation: `Within` on a unary call returns in under 1 s; the server counts the call
  cancelled; no call task is left (`workers() == 0`); the channel takes the next call.
- Streams: 200 messages in order then OK; a non-OK end after 3 messages; a trailers-only refusal;
  a stream going out of scope is cancelled on the server.
- Slow reader: with `stream_buffer` 4 and a 64 KiB window, the server stopped at a constant
  number of produced 1 KiB ticks (66 in the core test) while the reader took 3; `cancel()` ends
  it on the server (cancelled 1, active 0), frees the task, and the channel works on.
- A `next()` ended by `Within` loses nothing: the following `next()` returns the next message.
- TLS: trusted CA works; an untrusted CA is UNAVAILABLE, not sent, with a certificate message;
  mutual TLS works with a client certificate and is refused without one.
- 16 unary calls, 4 streams of 300 messages and a 300 ms call from concurrent Okkama tasks on one
  channel, while a ticker task keeps running.
- Invalid metadata names and reserved headers are refused before sending; a closed channel
  refuses calls.
- grpc-go (grpcbin): unary echo of all field types, a 10-message stream, status codes with
  messages, request metadata seen by the server, a self-signed certificate refused.

Memory: an Okkama program reading 50 000 ticks of 4 KiB (205 MB) through one stream ran in
0.9 s with a maximum resident set of 43 MB; reading 1 000 ticks took 42 MB.

## Linux x86_64

The core's unit, live and interop tests run natively in hosted CI (ubuntu-24.04). The native
library, the Okkama end-to-end tests and Blade on Linux were **not run**: the CI job for them is
blocked on the SDK, and they were not repeated under emulation for this package.

## Not verified

- The native library and the Okkama end-to-end tests on Linux, Linux arm64 and macOS x86_64.
- gRPC servers other than tonic 0.14 and grpcbin's grpc-go; proxies and load balancers.
- The system root store (`GrpcTls()` without a file) against a public server.
- HTTP/2 keepalive (`GrpcOptions.keepalive`) beyond option validation.
