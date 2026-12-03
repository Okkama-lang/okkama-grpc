# okkama-grpc

A gRPC client for [Okkama](https://github.com/Okkama-lang/okkama): unary calls and server
streams over HTTP/2, with metadata, deadlines, cancellation, TLS (with mutual TLS) and typed
status errors. It is a Blade package: the Okkama modules `grpc` and `grpc/proto` in `src/` and a
native extension (C ABI 1, built with the Okkama Rust SDK) that wraps the Rust gRPC client
[tonic](https://github.com/hyperium/tonic).

Messages are bytes. `grpc/proto` writes and reads the Protocol Buffers wire format field by
field (`ProtoWriter`, `ProtoMessage`); there is no code generator. Client streaming,
bidirectional streaming, compression and a server are not part of 0.1.0.

Status: 0.1.0, work in progress on branch `work/grpc-package`. CI:
[Actions](https://github.com/Okkama-lang/okkama-grpc/actions/workflows/ci.yml). Building the
native library needs the unpublished Okkama Rust SDK, so CI cannot build or run it yet; see
[What CI can and cannot check](#what-ci-can-and-cannot-check).

## Requirements and compatibility

| Component | Version | Notes |
|---|---|---|
| Okkama / Blade | 0.7.2 (release archives) | Native extensions need ABI 1, which loads on Unix only. Verified on macOS arm64; see [docs/verification.md](docs/verification.md). |
| Native ABI | 1 (`OKKAMA_EXT_ABI`) | Matched exactly by the host. |
| Okkama Rust SDK | `okkama-ext` 0.1.0 at revision d79ec7cc4 or later (Okkama-lang/okkama#1238, #1257) | **Not published** (not on crates.io, not in a public repository). Needs `#[native(blocking)]` with `cancel: &Cancel` (#1257). |
| Rust | 1.97 or newer, edition 2024 | Blade runs `cargo build --release --locked`. No C toolchain beyond the system linker. |
| Client | tonic 0.14.9 (hyper 1, h2), rustls with ring | TLS roots: a PEM file, or the system's (rustls-native-certs). |
| Servers tested | the package's own tonic test server (`testserver/`); grpc-go via [grpcbin](https://github.com/moul/grpcbin) | Any gRPC-over-HTTP/2 server should work. |

## Installation

The SDK is not on crates.io yet. The package's `native/Cargo.toml` asks for it as it will be
published (`okkama-ext = "0.1.0"`) and ships no SDK code. Until it is published, the
*application* tells Cargo where an SDK copy is. From a clean checkout:

1. Install Okkama 0.7.2 from the [release page](https://github.com/Okkama-lang/okkama/releases/tag/v0.7.2):
   check the `.sha256`, run `./install.sh --prefix DIR`, put `DIR/bin` on `PATH`
   (`scripts/install-okkama.sh DIR` does all three).
2. Get an SDK copy: the crates `okkama-ext`, `okkama-ext-macros` and `okkama-ext-abi` of
   Okkama's `okkama-rs/crates` at a revision that has #1257. In a standalone copy, give each
   `Cargo.toml` explicit `edition = "2024"`, `rust-version = "1.97"` and
   `license = "GPL-3.0-only"` instead of the workspace settings.
3. In your project, depend on this package with a pinned version, allow its native code and
   point Cargo at the SDK:

   ```toml
   # blade.toml
   [dependencies]
   grpc = { path = "../okkama-grpc", version = "0.1.0" }   # or a git URL once tagged

   [native]
   allow = ["grpc"]
   ```

   ```toml
   # .cargo/config.toml in the project root (keep it out of version control)
   [patch.crates-io]
   okkama-ext = { path = "/ABSOLUTE/PATH/TO/SDK/okkama-ext" }
   ```

4. `blade sync` copies the package into `pkg/grpc` and records it in `blade.lock`; it runs no
   Cargo. `blade build` builds the native library with `cargo build --release --locked` into
   `target/native/grpc`, and `blade run` loads it. Import the modules as
   `import "pkg/grpc/src/grpc" take ...;` and `import "pkg/grpc/src/proto" take ...;`.

`scripts/consumer-smoke.sh` does exactly this in a temporary directory from `git archive HEAD`.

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
- **Cancellation.** `Within`, `Before` and task cancellation end a waiting call within about
  10 ms and reset the HTTP/2 stream (RST_STREAM CANCEL), which the server sees as CANCELLED.
  The outcome of a cancelled unary call is unknown. A cancelled `next()` loses nothing: a
  message it may have taken is handed out by the following `next()`.
- **Streams and memory.** A stream holds at most `GrpcOptions.stream_buffer` received messages
  (16 by default), each at most `max_message_bytes` (4 MiB). A reader that falls behind stops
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
```

`core/` is the tonic adapter without SDK dependency, `native/` the SDK glue, `testserver/` the
independent test server generated from `tests/proto/echo.proto` (with protox, no `protoc`).

## What CI can and cannot check

| Job | Runs | State |
|---|---|---|
| Okkama modules | `okkama fmt`, `lint`, `check`, module tests, README examples compiled in an independent Blade project | green |
| Rust core | rustfmt, clippy, unit tests, live tests against the test server, interop tests against grpcbin (grpc-go) | green |
| Native library and end to end | building `native/`, `okkama run -t --ext` of `tests/live.ok` and `tests/interop.ok`, the README examples through `blade build`/`blade run` | **BLOCKED**: fails on purpose while the SDK is unpublished (Okkama-lang/okkama#1238) |

The blocked job was run locally instead; see [docs/verification.md](docs/verification.md).

## License

No license has been chosen for this repository yet.
