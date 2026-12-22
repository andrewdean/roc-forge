# Standalone Pure-Roc Multi-Protocol Service (`weather_pulse`)

Zero Rust required. This standalone example demonstrates running a single pure-Roc service across **interpreted (`eval` with `< 50 ms` hot-reload)**, **sandboxed WASI P2 WebAssembly (`wasm`)**, and **compiled native Rust (`rs`)** modes, exposing:

- SSR HTML fragments (`GET /fragment?region=WEST`)
- REST mutations + scoped `State` & `PubSub` (`POST /readings/:id/ack`)
- Concurrent `Async.all!` outbound REST + GraphQL fan-out (`GET /api/enriched`)
- Datastar SSE live patches (`GET /sse`)
- Bidirectional WebSockets + zero-copy Arrow IPC binary frames (`ws://.../ws/stream`)
- ConnectRPC / gRPC (`POST /weather_pulse.v1.PulseService/ListReadings`) with `.proto3` generated from `src/Domain.roc`
- Apache Arrow Flight (`--flight-port 50055`)

## Quick Start

From the `roc-forge` repository root:

```bash
# 1. Generate proto/weather_pulse.proto from pure-Roc types
cargo run -p roc-forge-cli -- proto examples/roc-service/src/Domain.roc \
  --package weather_pulse.v1 \
  --service PulseService \
  --methods ListReadings,AckReading \
  --out examples/roc-service/proto/weather_pulse.proto

# 2. Run in interpreted dev mode with live hot-reload
cargo run -p roc-forge-cli -- serve examples/roc-service/src/Service.roc \
  --engine eval --watch --port 3050 --flight-port 50055 \
  --outbound examples/roc-service/outbound.json

# 3. Probe endpoints
curl -s "http://127.0.0.1:3050/healthz"
curl -s -H "x-dev-display-name: Alice" "http://127.0.0.1:3050/fragment?region=WEST"
curl -s -X POST -H "x-dev-principal: alice" "http://127.0.0.1:3050/readings/st-01/ack"
curl -s -X POST -H "content-type: application/json" -d '{}' \
  "http://127.0.0.1:3050/weather_pulse.v1.PulseService/ListReadings"

# 4. Promote to production (zero code changes!)
cargo run -p roc-forge-cli -- build-service examples/roc-service/src/Service.roc \
  --target wasm --out examples/roc-service/dist/weather_pulse.wasm
cargo run -p roc-forge-cli -- serve examples/roc-service/dist/weather_pulse.wasm --port 3050

# Or compile a standalone native Rust binary:
cargo run -p roc-forge-cli -- build-service examples/roc-service/src/Service.roc \
  --target rs --release --out examples/roc-service/dist/weather_pulse

# 5. Run the automated end-to-end smoke test (starts mock downstream + roc-forge serve)
bash examples/roc-service/smoke_test.sh
```
