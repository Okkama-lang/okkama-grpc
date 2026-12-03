#!/usr/bin/env bash
# Stops the test server started by scripts/testserver-up.sh.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [[ -f "$ROOT/.test/testserver.pid" ]]; then
    kill "$(cat "$ROOT/.test/testserver.pid")" 2>/dev/null || true
    rm -f "$ROOT/.test/testserver.pid"
    echo "test server stopped"
fi
