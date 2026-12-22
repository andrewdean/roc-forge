#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
EX_DIR="$ROOT_DIR/examples/roc-service"
PORT="${PORT:-3059}"
MOCK_PORT="${MOCK_PORT:-4199}"

# Ensure roc-forge binary is built
ROC_FORGE="$ROOT_DIR/target/debug/roc-forge"
if [ ! -x "$ROC_FORGE" ]; then
  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p roc-forge-cli --quiet
fi

# 1. Start tiny Python mock downstream REST + GraphQL server for Async.all!
python3 - "$MOCK_PORT" <<'PY' &
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        body = json.dumps({"station": "SFO-01", "high_c": 16.5}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length: self.rfile.read(length)
        body = json.dumps({"data": {"advisory": {"level": "ADVISORY", "source": "NOAA"}}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PY
MOCK_PID=$!

# 2. Start standalone pure-Roc service
"$ROC_FORGE" serve "$EX_DIR/src/Service.roc" \
  --engine eval \
  --port "$PORT" \
  --outbound "$EX_DIR/outbound.json" &
SVC_PID=$!

cleanup() {
  kill "$SVC_PID" "$MOCK_PID" 2>/dev/null || true
}
trap cleanup EXIT

for _ in $(seq 1 120); do
  if curl -sf "http://127.0.0.1:$PORT/healthz" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

echo "==> 1. /healthz"
HEALTH=$(curl -sf "http://127.0.0.1:$PORT/healthz")
echo "$HEALTH" | grep -q '"weather_pulse"'

echo "==> 2. HTML fragment (/fragment?region=WEST)"
HTML=$(curl -sf -H "x-dev-display-name: Alice" "http://127.0.0.1:$PORT/fragment?region=WEST")
echo "$HTML" | grep -q "SFO-01"
if echo "$HTML" | grep -q "JFK-04"; then
  echo "FAIL: EAST station JFK-04 leaked into WEST filter" >&2
  exit 1
fi

echo "==> 3. REST mutation (/readings/st-01/ack)"
ACK=$(curl -sf -X POST -H "x-dev-principal: alice" "http://127.0.0.1:$PORT/readings/st-01/ack")
echo "$ACK" | grep -q '"st-01"'

echo "==> 4. Concurrent Async.all! REST + GraphQL fan-out (/api/enriched)"
ENRICHED=$(curl -sf "http://127.0.0.1:$PORT/api/enriched")
echo "$ENRICHED" | grep -q '"NOAA"'
echo "$ENRICHED" | grep -q '16.5'

echo "==> 5. ConnectRPC (/weather_pulse.v1.PulseService/ListReadings)"
RPC=$(curl -sf -X POST -H "content-type: application/json" -d '{}' \
  "http://127.0.0.1:$PORT/weather_pulse.v1.PulseService/ListReadings")
echo "$RPC" | grep -q '"JFK-04"'

echo "==> Standalone roc-service smoke test PASSED!"
