#!/usr/bin/env bash
# Stops and removes the grpcbin container of scripts/grpcbin-up.sh.
docker rm -f "${GRPCBIN_NAME:-okkama-grpc-grpcbin}" >/dev/null 2>&1 || true
echo "grpcbin removed"
