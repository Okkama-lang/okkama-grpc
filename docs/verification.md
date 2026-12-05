# Verification record

## SDK 0.7.4 candidate, host Okkama 0.7.3 (2026-12-05)

ABI validation #2 (Okkama-lang/okkama#1283): the package on the Rust SDK of the 0.7.4 candidate,
packed the way a release packs it, with released Okkama/Blade 0.7.3 as the host.

| | |
|---|---|
| SDK | Okkama `release/074` at 9b0bcf240c627178a4bf8d73dddc51ddbcb3778c, packed by the packaging stage of its `tools/sdk/check.py` (`scripts/sdk-candidate.sh`) |
| `okkama-ext-0.1.0.crate` | sha256 `9e49cb9811a5aaa7b0c90f9327e1a89a329f5f5eee8a140f9456833c62abdd5e` |
| `okkama-ext-abi-0.1.0.crate` | sha256 `a5fb8bc8f2e295e4bb9d3f6795da7155efbf4d2ed528c8ee33ecd0e2b0fd3695` |
| `okkama-ext-macros-0.1.0.crate` | sha256 `e65445c9c1783f88dd60447ab2a0a6ded6cd943ba7e922a129d6b41ec8262970` |
| Host | Okkama/Blade 0.7.3 release archives, checked against their `.sha256` (Linux x86_64 `e93a96fc…`, macOS arm64 `4a59e1f3…`) |
| Rust | 1.97.1 |
| Client | tonic 0.14.9 |

What the SDK changes are used for:

- **Cancellation watcher (#1289).** `unary`, `open` and `next` race the call against
  `cancel.wait()` with `block_on` instead of polling `cancel.requested()` every 10 ms. Measured on
  macOS arm64: a 100 ms `Within` around a 10 s unary call, and around a `next()` with no message
  coming, returns after 102–107 ms (10 runs each); the server counts the call cancelled.
- **`Taken<T>` (#1290).** `next` returns `Taken<Option<Reply>>`; a result the host discards goes
  back to the front of the stream's queue. With `Within` limits of 1 to 3 ms directly around the
  native `next` and a tick every millisecond, every tick arrived once, in order: 20 runs of the
  Okkama test plus 18 streams of 300 in a probe, with 24–49 give-backs per stream.
- **`#[state(bytes = held)]` (#1301)** on `Reply`: the message, status details and metadata.
- Macros by full path, no `okk_*` re-export: no change needed.

Found, and settled as a contract question (Okkama-lang/okkama#1335, a decision for the Okkama
owner):

- With `Within` around `GrpcStream.next()` (an Okkama frame over the native call), a limit can
  pass after the frame's last `await` finished. The frame then produces its message and `Within`
  throws `TimedOut`; the message stays in the origin future. A caller that does not keep the
  origin loses it: 6 of 12 000 ticks with limits of 1 to 3 ms (2 470 limits passed). The same
  without any extension: an origin that waits 2 ms under a 1 ms limit produced its value in
  about 990 of 1 000 timeouts.
- The package's answer, right whichever way #1335 is decided: keep the origin and await it
  after `TimedOut` (README). `tests/cancel-race.ok` reads streams that way, in CI: on macOS
  arm64 0 of 12 000 ticks lost in 40 streams (2 099 limits passed, 13 of them after `next()`
  had finished, 1 631 messages retaken through `Taken` or `seen`), then 15 runs of the test
  (75 streams) and one with `OKKAMA_EXT_CHECK=1`, all passing.

Linux x86_64: CI [run 47497967388](https://github.com/Okkama-lang/okkama-grpc/actions/runs/47497967388) on commit 4f85209, GitHub `ubuntu-24.04` runner (native x86_64, no
emulation), Rust 1.97.1.

| Check | macOS arm64 | Linux x86_64 (CI) |
|---|---|---|
| `.crate` sha256 equal to check.py's for 9b0bcf240 | yes | yes |
| Directory source: 89 crates.io packages checked against `native/Cargo.lock`, 3 packed | pass | pass |
| `cargo build --release --locked --offline` of `native/` with an empty `CARGO_HOME`, lock unchanged | pass | clippy `-D warnings`, lock unchanged |
| `env -i`, empty `HOME` and `CARGO_HOME`: `blade new`, `blade sync`, `okkama check`, `blade build` (`--locked`), `blade run` of both README examples, output equal to `tests/readme/*.out`, `blade run --no-native` refused (exit 1, native symbol not registered); nothing downloaded into `CARGO_HOME` | pass | pass (`env -i`) |
| `okkama ext declare` of the library Blade built | matches `src/native.ok` (22 functions, 3 native objects) | matches; ELF 64-bit x86-64 |
| `tests/live.ok` through that library, plain and `OKKAMA_EXT_CHECK=1` | 14/14, 14/14 | pass, pass |
| `tests/interop.ok` (grpcbin), plain and `OKKAMA_EXT_CHECK=1` | 5/5, 5/5 (amd64 under emulation) | pass, pass (native) |
| `tests/cancel-race.ok` (keep-the-origin pattern), plain and `OKKAMA_EXT_CHECK=1` | 15/15 runs, pass | see the run below |
| `okkama fmt --check`, `lint` (no errors or warnings), `check`; `src/grpc.ok` and `src/proto.ok` module tests | pass | pass |
| core: rustfmt, clippy, unit tests, `--test live` 14/14, `--test interop` 2/2 | unit tests of stream and channel, live, interop | all |

Targets: Linux x86_64 (GitHub runner, native) and macOS arm64 (local). Linux arm64 and macOS
x86_64 were not run for 0.7.4; the ticket does not require them.

## 0.1.0 on SDK d79ec7cc4 and Okkama 0.7.2 (2026-12-04)

What was run where, for 0.1.0 (2026-12-04). Hosted CI covers the Okkama modules and the Rust
core on Linux x86_64; everything that needs the native library was run locally, because the
Rust SDK is not published (Okkama-lang/okkama#1238).

Toolchain: released Okkama/Blade 0.7.2 (archives checked against their `.sha256`), Rust 1.97.1,
SDK `okkama-ext` 0.1.0 at d79ec7cc4 (with #1257), tonic 0.14.9. Servers: the package's test
server (`testserver/`, tonic, generated from `tests/proto/echo.proto`) with plaintext, TLS and
mutual-TLS listeners; grpcbin (grpc-go, `moul/grpcbin` pinned by digest in
`scripts/grpcbin-up.sh`, linux/amd64 under Docker emulation on the Mac).

### macOS arm64 (native)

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

### Linux x86_64

The core's unit, live and interop tests run natively in hosted CI (ubuntu-24.04). The native
library, the Okkama end-to-end tests and Blade on Linux were **not run**: the CI job for them is
blocked on the SDK, and they were not repeated under emulation for this package.

### Not verified

- The native library and the Okkama end-to-end tests on Linux, Linux arm64 and macOS x86_64.
- gRPC servers other than tonic 0.14 and grpcbin's grpc-go; proxies and load balancers.
- The system root store (`GrpcTls()` without a file) against a public server.
- HTTP/2 keepalive (`GrpcOptions.keepalive`) beyond option validation.
