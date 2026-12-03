#!/usr/bin/env bash
# Builds and starts the independent test server (testserver/, the Echo
# service of tests/proto/echo.proto) in the background:
#   plaintext  127.0.0.1:50061
#   TLS        127.0.0.1:50062   (server certificate from scripts/test-certs.sh)
#   mutual TLS 127.0.0.1:50063   (client certificates signed by .test/certs/ca.pem)
# GRPC_TEST_PORTS="P1 P2 P3" picks other ports. scripts/testserver-down.sh stops it.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
read -r PLAIN TLS MTLS <<< "${GRPC_TEST_PORTS:-50061 50062 50063}"
"$ROOT/scripts/test-certs.sh" >/dev/null
cargo build --release --locked --quiet --manifest-path "$ROOT/testserver/Cargo.toml"
mkdir -p "$ROOT/.test"
if [[ -f "$ROOT/.test/testserver.pid" ]] && kill -0 "$(cat "$ROOT/.test/testserver.pid")" 2>/dev/null; then
    echo "the test server is already running (pid $(cat "$ROOT/.test/testserver.pid"))"
    exit 0
fi
"$ROOT/testserver/target/release/okkama-grpc-testserver" \
    --plain "127.0.0.1:$PLAIN" --tls "127.0.0.1:$TLS" --mtls "127.0.0.1:$MTLS" --certs "$ROOT/.test/certs" \
    > "$ROOT/.test/testserver.log" 2>&1 &
echo $! > "$ROOT/.test/testserver.pid"
for _ in $(seq 1 50); do
    if grep -q listening "$ROOT/.test/testserver.log"; then
        echo "test server running (pid $(cat "$ROOT/.test/testserver.pid")) on ports $PLAIN $TLS $MTLS"
        exit 0
    fi
    sleep 0.1
done
cat "$ROOT/.test/testserver.log" >&2
echo "the test server did not start" >&2
exit 1
