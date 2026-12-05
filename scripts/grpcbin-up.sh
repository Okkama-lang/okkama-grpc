#!/usr/bin/env bash
# Starts grpcbin (github.com/moul/grpcbin, a grpc-go server: an independent
# implementation for interoperability checks) in Docker, pinned by digest:
#   plaintext 127.0.0.1:59000, TLS (self-signed) 127.0.0.1:59001.
# The image is linux/amd64 only; elsewhere Docker emulates it.
# GRPCBIN_NAME names the container (default okkama-grpc-grpcbin),
# GRPCBIN_PORTS="PLAIN TLS" picks other host ports (default "59000 59001");
# scripts/grpcbin-down.sh removes it.
set -euo pipefail
IMAGE="moul/grpcbin@sha256:bd8f2ffdd02d0849fad2d1c754eff4402c867e7a3e0552b8992f4590f5687d20"
NAME="${GRPCBIN_NAME:-okkama-grpc-grpcbin}"
read -r PLAIN TLS <<< "${GRPCBIN_PORTS:-59000 59001}"
if docker ps --format '{{.Names}}' | grep -qx "$NAME"; then
    echo "grpcbin is already running"
    exit 0
fi
docker run -d --name "$NAME" --platform linux/amd64 \
    -p "127.0.0.1:$PLAIN:9000" -p "127.0.0.1:$TLS:9001" "$IMAGE" >/dev/null
for _ in $(seq 1 100); do
    if docker logs "$NAME" 2>&1 | grep -q "listening on :9000"; then
        echo "grpcbin running on 127.0.0.1:$PLAIN (plaintext) and 127.0.0.1:$TLS (TLS)"
        exit 0
    fi
    sleep 0.2
done
docker logs "$NAME" >&2 || true
echo "grpcbin did not start" >&2
exit 1
