# okkama-grpc

A gRPC client for [Okkama](https://github.com/Okkama-lang/okkama): unary calls and server
streams over HTTP/2, with metadata, deadlines, cancellation, TLS (with mutual TLS) and typed
status errors. It is a Blade package: the Okkama modules `grpc` and `grpc/proto` in `src/` and a
native extension (C ABI 1, built with the Okkama Rust SDK) that wraps the Rust gRPC client
[tonic](https://github.com/hyperium/tonic).

Messages are bytes. `grpc/proto` writes and reads the Protocol Buffers wire format field by
field (`ProtoWriter`, `ProtoMessage`); there is no code generator. Client streaming,
bidirectional streaming, compression and a server are not part of 0.1.0.

Status: 0.1.0, work in progress (branches `work/grpc-package`, `work/grpc-074`). CI:
[Actions](https://github.com/Okkama-lang/okkama-grpc/actions/workflows/ci.yml). The Okkama Rust
SDK is not published yet; CI packs the pinned SDK candidate from the Okkama repository the way a
release would and builds against it (see [CI](#ci)). The pinned candidate, Okkama `31325422a`
(the SDK under MIT OR Apache-2.0, [Okkama-lang/okkama#1342](https://github.com/Okkama-lang/okkama/pull/1342)),
is public; the SDK is not merged or published yet.

## Requirements and compatibility

| Component | Version | Notes |
|---|---|---|
| Okkama / Blade | 0.7.3 (release archives) | Native extensions need ABI 1, which loads on Unix only. Verified on Linux x86_64 (CI) and macOS arm64; see [docs/verification.md](docs/verification.md). |
| Native ABI | 1 (`OKKAMA_EXT_ABI`) | Matched exactly by the host. |
| Okkama Rust SDK | `okkama-ext` 0.1.0, MIT OR Apache-2.0 (each crate carries LICENSE-MIT and LICENSE-APACHE), Okkama `31325422a` (branch `license/sdk-mit-apache-074` on `release/074`, PR #1342; Okkama-lang/okkama#1238); built and tested before on `release/074` at 183536218 | **Not on crates.io yet.** Uses the cancellation watcher `cancel.wait()` (#1289), `Taken<T>` (#1290) and `#[state(bytes = ...)]` (#1301). |
| Rust | 1.97 or newer, edition 2024 | Blade runs `cargo build --release --locked`. No C toolchain beyond the system linker. |
| Client | tonic 0.14.9 (hyper 1, h2), rustls with ring | TLS roots: a PEM file, or the system's (rustls-native-certs). |
| Servers tested | the package's own tonic test server (`testserver/`); grpc-go via [grpcbin](https://github.com/moul/grpcbin) | Any gRPC-over-HTTP/2 server should work. |

## Installation

The SDK is not on crates.io yet. The package's `native/Cargo.toml` asks for it as it will be
published (`okkama-ext = "0.1.0"`), its `native/Cargo.lock` records the SDK crates as crates.io
packages, and it ships no SDK code. Until the SDK is published, the SDK crates are packed locally
the way a release packs them, and the *application* replaces crates.io with a local directory
that holds them (Cargo source replacement; no `[patch]`, `path` or `git` anywhere). From a clean
checkout:

1. Install Okkama 0.7.3 from the [release page](https://github.com/Okkama-lang/okkama/releases/tag/v0.7.3):
   check the `.sha256`, run `./install.sh --prefix DIR`, put `DIR/bin` on `PATH`
   (`scripts/install-okkama.sh DIR` does all three).
2. Pack the SDK: in a git checkout of `Okkama-lang/okkama` with the SDK revision at `HEAD`
   (shallow and sparse is enough: `okkama-rs/` and `tools/sdk/`), run this package's
   `scripts/sdk-candidate.sh /PATH/TO/okkama /PATH/TO/sdk`. It packs `okkama-ext-abi`,
   `okkama-ext-macros` and `okkama-ext` with the packaging stage of Okkama's own
   `tools/sdk/check.py`, so the `.crate` files are byte for byte the ones a release would
   publish, and prints their sha256 (extra `NAME-VERSION.crate=SHA256` arguments must match).
   It writes `/PATH/TO/sdk/crates`, a directory with the packed SDK and every crates.io package
   of `native/Cargo.lock` (checked against the lock's checksums), and `/PATH/TO/sdk/config.toml`.
3. In your project, depend on this package with a pinned version, allow its native code and
   point Cargo at the packed SDK:

   ```toml
   # blade.toml
   [dependencies]
   grpc = { path = "../okkama-grpc", version = "0.1.0" }   # or a git URL once tagged

   [native]
   allow = ["grpc"]
   ```

   Copy `/PATH/TO/sdk/config.toml` to `.cargo/config.toml` in the project root (keep it out of
   version control). It reads:

   ```toml
   [source.crates-io]
   replace-with = "okkama-sdk-candidate"

   [source.okkama-sdk-candidate]
   directory = "/PATH/TO/sdk/crates"
   ```

4. `blade sync` copies the package into `pkg/grpc` and records it in `blade.lock`; it runs no
   Cargo. `blade build` builds the native library with `cargo build --release --locked` into
   `target/native/grpc`, and `blade run` loads it. Import the modules as
   `import "pkg/grpc/src/grpc" take ...;` and `import "pkg/grpc/src/proto" take ...;`.

`scripts/consumer-smoke.sh` does exactly this in a temporary directory from `git archive HEAD`
(with `OKKAMA_SDK_CANDIDATE=/PATH/TO/sdk`); CI runs it with an empty `HOME` and `CARGO_HOME`.

## Quickstart

A server for trying it: `scripts/testserver-up.sh` builds and starts the package's test server
(the `Echo` service of [tests/proto/echo.proto](tests/proto/echo.proto)) on `127.0.0.1:50061`,
with TLS on `localhost:50062` and mutual TLS on `localhost:50063`.
`scripts/testserver-down.sh` stops it.

<!-- example: quickstart -->
```okkama
module app;

import "pkg/grpc/src/grpc" take GrpcTarget, GrpcCall;
import "pkg/grpc/src/proto" take ProtoWriter, ProtoMessage;
import "os/environment" take Environment;
import "time/duration" take Duration;
import "io/stdout" take Stdout;

async main() is int {
    let out = Stdout();
    let address = Environment().maybe("GRPC_ADDRESS").text() else "127.0.0.1:50061";
    let channel = await GrpcTarget("http://" + address).channel();

    // Unary: Say(SayRequest{text = 1}) returns SayReply{text = 1}.
    let reply = await channel.call(
        GrpcCall("/okkama.grpc.test.v1.Echo/Say", ProtoWriter().string(1, "Okkama"))
            .headed("x-request-id", "quickstart-1")
            .limited(Duration(seconds: 5.rat()))
    );
    out.writeln(ProtoMessage(reply).string(1));

    // Server stream: Count(CountRequest{count = 1}) streams Tick{index = 1}.
    let stream = await channel.stream(
        GrpcCall("/okkama.grpc.test.v1.Echo/Count", ProtoWriter().int(1, 3))
    );
    for await stream -> tick {
        out.writeln("tick ", ProtoMessage(tick).int(1));
    }
    out.writeln("served by ", stream.headers().text("x-served-by") else "?");
    0;
}
```

Output:

```text
hello, Okkama
tick 0
tick 1
tick 2
served by okkama-grpc-testserver
```

### Statuses, details and deadlines

<!-- example: statuses -->
```okkama
module app;

import "pkg/grpc/src/grpc" take GrpcTarget, GrpcCall, GrpcError, GrpcCode, GrpcOutcome;
import "pkg/grpc/src/proto" take ProtoWriter;
import "os/environment" take Environment;
import "time/duration" take Duration;
import "io/stdout" take Stdout;

async main() is int {
    let out = Stdout();
    let address = Environment().maybe("GRPC_ADDRESS").text() else "127.0.0.1:50061";
    let channel = await GrpcTarget("http://" + address).channel();

    // Fail(FailRequest{code = 1, message = 2, details = 3}) answers with that status.
    let failing = GrpcCall(
        "/okkama.grpc.test.v1.Echo/Fail",
        ProtoWriter().int(1, 5).string(2, "no such order").bool(3, true)
    );
    let thrown = try {
        await channel.call(failing);
        "answered";
    }
    catch GrpcError.status(code, message, _) {
        if code == GrpcCode.not_found: "not found: " + message else: "another status";
    };
    out.writeln(thrown);

    // unary() returns any status, with its details and trailers.
    let status = (await channel.unary(failing)).status();
    for status.detail_items() -> item {
        out.writeln("detail ", item.kind());
    }
    out.writeln("trailer x-failure-id ", status.metadata().text("x-failure-id") else "?");

    // A deadline goes to the server as grpc-timeout and ends the call here.
    let late = try {
        await channel.call(
            GrpcCall("/okkama.grpc.test.v1.Echo/Sleep", ProtoWriter().int(1, 2000))
                .limited(Duration(seconds: 1 / 5))
        );
        "answered";
    }
    catch GrpcError.status(code, _, outcome) {
        if code == GrpcCode.deadline_exceeded
            && outcome == GrpcOutcome.unknown: "deadline exceeded, outcome unknown" else: "other";
    };
    out.writeln(late);
    0;
}
```

Output:

```text
not found: no such order
detail type.googleapis.com/google.rpc.RetryInfo
detail type.googleapis.com/google.rpc.ErrorInfo
trailer x-failure-id 42
deadline exceeded, outcome unknown
```

### TLS

```okkama,ignore
// Verified against the PEM roots in ca.pem; https:// with GrpcTls() uses the system's roots.
let secure = await GrpcTarget("https://localhost:50062", GrpcTls(".test/certs/ca.pem")).channel();
// Mutual TLS: a client certificate chain and key (PEM files).
let mutual = await GrpcTarget(
    "https://localhost:50063",
    GrpcTls(".test/certs/ca.pem", ".test/certs/client.pem", ".test/certs/client-key.pem")
).channel();
// A secret header: sent never-indexed (HPACK), never shown in errors.
let call = GrpcCall(method, message).concealed("authorization", SecretBytes("Bearer ..."));
```

## Guarantees and limits

- **Statuses.** Every call ends with a status: the server's, or the client's own (no
  connection, deadline passed, cancelled, message too large). `GrpcChannel.call` and
  `GrpcStream.next` throw `GrpcError.status(code, message, outcome)` for anything but OK;
  `GrpcChannel.unary` returns every status. `GrpcStatus` carries the code, the message, the
  raw `grpc-status-details-bin` (a google.rpc.Status) decoded into `detail_items()`, and the
  trailers. Error texts never hold metadata values, message bytes or key material.
- **Outcome and retries.** `GrpcOutcome` says whether the server may have run the call:
  `answered` (the server answered), `not_sent` (no connection was made; the server did not run
  it) or `unknown` (deadline, cancellation, or a connection lost after sending; it may have
  run, partly or fully). The package never retries; calling again after `unknown` can run a
  call twice.
- **Deadlines.** `GrpcCall.limited(d)` sends `grpc-timeout` and ends the call locally when `d`
  passes, with `deadline_exceeded` and outcome `unknown`; the client resets the HTTP/2 stream,
  so the server sees the call cancelled. For a stream the deadline covers the whole stream.
- **Cancellation.** `Within`, `Before` and task cancellation end a waiting call within a few
  milliseconds (the SDK's cancellation watcher; a 100 ms `Within` returns after 102–107 ms)
  and reset the HTTP/2 stream (RST_STREAM CANCEL), which the server sees as CANCELLED. The
  outcome of a cancelled unary call is unknown. A cancelled `next()` that took a message gives
  it back: when the host discards the result, the SDK's `Taken` puts the message back at the
  front of the stream, and when the result reached `GrpcStream` but not its caller, the stream's
  `seen` confirmation hands it out again. `GrpcStream.retaken()` counts both.
- **Bounding one `next()` with `Within` or `Before`.** A limit can pass just after `next()`'s
  last `await` finished; `next()` then still produces its message (Okkama-lang/okkama#1335).
  From Okkama 0.7.4 on, `Within` and `Before` return that message and throw `TimedOut` only
  when the cancellation really stopped `next()`; a plain `catch failure is TimedOut` loses
  nothing, and the message a stopped `next()` had taken comes with the following `next()`.
  On Okkama 0.7.3, `Within` throws `TimedOut` and the message stays in the origin future, so
  keep the future and await it after `TimedOut`: it gives the message, or throws `Cancelled`.
  That pattern stays correct on 0.7.4 (the `catch` is then reached only when `next()` was
  stopped), so code that must run on both hosts can keep it.

  ```okkama,ignore
  let origin = stream.next();
  let tick = try {
      await Within(origin: origin, limit: limit, clock: clock).outcome();
  }
  catch failure is TimedOut {
      // The message of a next() that had already finished, or Cancelled: nothing was
      // taken this time, and a message it had taken comes with the following next().
      await origin;
  };
  ```

  `tests/cancel-race.ok` reads streams this way with limits of 1 to 3 ms against a tick every
  millisecond and checks every tick arrives once, in order (in CI, host 0.7.3);
  `tests/cancel-race-plain.ok` does the same with a plain `catch` and needs 0.7.4. Measured,
  12 000 ticks each: on 0.7.3 keeping the origin lost 0 (13 messages came from the origin
  future), a plain `catch` lost 6 and 10 in two runs; on 0.7.4 both lost 0, and no message had
  to come from the origin future. Deadlines (`GrpcCall.limited`), task cancellation of a waiting
  `next()` and `GrpcStream.cancel()` need nothing extra.
- **Streams and memory.** A stream holds at most `GrpcOptions.stream_buffer` received messages
  (16 by default), plus the one handed out last until the following `next()` confirms it, each
  at most `max_message_bytes` (4 MiB). A reader that falls behind stops
  the transfer: HTTP/2 flow control holds the server back once the stream window
  (`stream_window`, 1 MiB) is full. `GrpcStream.cancel()`, or the stream going out of scope,
  cancels the call and frees its task. Many stalled streams on one channel can fill the
  connection window (`connection_window`, 4 MiB) and slow the others: read or cancel them.
- **Channels.** A channel connects on the first call, again after a failure, and is shared by
  any number of tasks. `close()` refuses new calls; running ones finish.
- **Metadata.** Names are lowercase; `-bin` names carry bytes, others visible ASCII. Transport
  headers (`grpc-*`, `content-type`, `te`, `user-agent`, ...) are refused on requests and left
  out of responses. For a unary call `GrpcReply.metadata()` holds headers and trailers
  together; a stream has `headers()` and `trailers()`.
- **TLS.** Always verified (chain and host name, or `GrpcTls.named`); there is no insecure
  mode. Plaintext needs an explicit `http://` target.
- **Not supported:** client and bidirectional streaming, compression, retries and hedging,
  service config, name resolution beyond DNS, load balancing, server reflection, a code
  generator.

How the pieces fit and why: [docs/design.md](docs/design.md). What was run where:
[docs/verification.md](docs/verification.md).

## Development

```sh
scripts/test-certs.sh                       # test-only TLS material in .test/certs
scripts/testserver-up.sh                    # the Echo test server on 50061-50063
scripts/grpcbin-up.sh                       # grpc-go (grpcbin) in Docker on 59000-59001
cargo test --locked --manifest-path core/Cargo.toml --lib
cargo test --locked --manifest-path core/Cargo.toml --test live
cargo test --locked --manifest-path core/Cargo.toml --test interop
okkama run -t src/proto.ok && okkama run -t src/grpc.ok
okkama run -t --ext native/target/release/libokkama_grpc.dylib tests/live.ok
okkama run -t --ext native/target/release/libokkama_grpc.dylib tests/interop.ok
okkama run -t --ext native/target/release/libokkama_grpc.dylib tests/cancel-race.ok
okkama run -t --ext native/target/release/libokkama_grpc.dylib tests/cancel-race-plain.ok  # Okkama 0.7.4+
```

Building `native/` needs the packed SDK: copy `/PATH/TO/sdk/config.toml` from
`scripts/sdk-candidate.sh` to `$CARGO_HOME/config.toml` or to `.cargo/config.toml` here.

`core/` is the tonic adapter without SDK dependency, `native/` the SDK glue, `testserver/` the
independent test server generated from `tests/proto/echo.proto` (with protox, no `protoc`).

## CI

| Job | Runs |
|---|---|
| Which Okkama host | released Okkama 0.7.3 (`OKKAMA_VERSION`, sha256 pinned) while 0.7.4 is not published (today: only the candidate `release/074` 54f9821b4); once `v0.7.4` is published it fails until `OKKAMA_NEXT_SHA256` pins that release's `linux-x86_64` sha256, then every job uses 0.7.4 and the native job also runs `tests/cancel-race-plain.ok` |
| Okkama modules | the host above (sha256 pinned): `okkama fmt --check`, `lint`, `check`, module tests, README examples compiled in an independent Blade project |
| Rust core | rustfmt, clippy, unit tests, live tests against the test server, interop tests against grpcbin (grpc-go) |
| Where the Rust SDK comes from | picks the SDK: the pinned candidate `OKKAMA_SDK_COMMIT` with the sha256 of its three `.crate` files `OKKAMA_SDK_SHA256` (or both inputs `sdk_candidate` and `sdk_crate_sha256` of a manual run), else crates.io; a commit without the sha256 of all three crates, or sha256 without a commit, fails |
| Native library, Okkama end to end, Blade smoke (Linux x86_64) | packs the SDK candidate with Okkama's `tools/sdk/check.py` packaging and checks the `.crate` sha256; clippy of `native/`; both README examples through `blade sync`/`build`/`run` in an independent project with empty `HOME` and `CARGO_HOME`, output compared, `--no-native` refused; the library's exports against `src/native.ok`; `tests/live.ok`, `tests/interop.ok` and `tests/cancel-race.ok` through the library Blade built, plain and with `OKKAMA_EXT_CHECK=1` |

With no candidate and no SDK on crates.io the native job fails with `BLOCKED` instead of
skipping.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this package by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.

The native library is built from `native/` and `core/` together with the Rust crates pinned in
`native/Cargo.lock` and the Okkama Rust SDK. Those keep their own licenses, and whoever
distributes a built library has to follow them too. The SDK crates (`okkama-ext`,
`okkama-ext-abi`, `okkama-ext-macros`) are MIT OR Apache-2.0 from the SDK revision this package
pins (Okkama `31325422a`, #1238) on; SDK revisions before it, such as 183536218, were
GPL-3.0-only.
