# `roc-forge`

Zero-dependency multi-target **Roc 0.1.0** transpiler, instant scripting host, synthetic data & lakehouse toolkit, and performance benchmarking engine written in pure, `#![forbid(unsafe_code)]` Rust.

`roc-forge` lets you write pure Roc 0.1.0 once and either **run it instantaneously** via the dual-engine scripting runtime (`eval` interpreter or `wasm` sandbox) or **compile it** to:
- **JavaScript / TypeScript + `.d.ts`** (`--emit=js`, `--emit=ts`, `--emit=js+dts`)
- **Standards-based Web Components** (`[component.<tag>]` with Shadow DOM, observed attributes, Elmish `init`/`update`/`view`)
- **Safe `#![forbid(unsafe_code)]` Rust** (`--emit=rs`, `--emit=rs --bin`) for backend domain logic, SSR HTML views, and native CLI applications
- **Typed Roc 0.1.0 interface stubs** (`roc-forge stubs`) driven directly from `[extern.*]` and `[rust.extern.*]` declarations in `roc-forge.toml`

---

## Workspace Crates (`v0.4.2`)

| Crate | Purpose |
| :--- | :--- |
| `roc-forge-syntax` | Zero-dependency Roc 0.1.0 lexer & parser |
| `roc-forge-hir` | High-level IR lowering & `roc-forge.toml` project configuration (`[emit]`, `[emit.html]`, `[extern.*]`, `[rust.extern.*]`, `[component.*]`, `[script]`) |
| `roc-forge-types` | Type inference, exhaustiveness & Roc-remapped diagnostics |
| `roc-forge-bindgen` | TypeScript `.d.ts` & Rust extern binding generation |
| `roc-forge-codegen` | JS/TS/Web Component emitter, safe Rust emitter, HTML SSR DSL codegen, and embedded browser runtime (`roc-runtime`, `roc-web-component`) |
| `roc-forge-script` | Capability-scoped `#![forbid(unsafe_code)]` scripting host, `ScriptExtension` trait, `roc-forge-ext-*` IPC protocol, and `basic-cli` compatibility layer |
| `roc-forge-eval` | Instant tree-walking Roc 0.1.0 interpreter (`--engine=eval`, zero compile latency, WASM-targetable) |
| `roc-forge-wasm` | Direct Roc → WebAssembly compiler & Wasmtime Component Model sandbox (`--engine=wasm`) |
| `roc-cli-std` | `#![forbid(unsafe_code)]` Rust CLI stdlib + 14 built-in opt-in scripting extensions (`data`/`DataGen`, `perf`, `flight`, `qdrant`, `postgres`, `valkey`, `kafka`, `sqlite`, `cedar`, `k8s`, `aws`, `unix`, `nix`, `nu`) |
| `roc-forge-cli` | `roc-forge` binary (`run`, `eval`, `repl`, `test`, `build`, `check`, `watch`, `stubs`, `init`, `ext`) |

---

## Instant Scripting, One-Liners & REPL

No compilation step is required to run Roc scripts, `expect` tests, or inline expressions:

```bash
# Run a Roc 0.1.0 script instantaneously (default: --engine=eval)
roc-forge run script.roc -- --flag value

# Run via the Wasmtime sandbox or compiled native Rust fast-path
roc-forge run script.roc --engine=wasm
roc-forge run script.roc --engine=native

# Run inline one-liners with structured output formats: roc | json | yaml | csv | table
roc-forge eval 'DateTime.now_iso!()'
roc-forge eval '[{ name: "a", score: 99 }, { name: "b", score: 87 }]' --output=table
roc-forge eval 'Yaml.parse!("env: prod\nreplicas: 3")' --output=json

# Interactive REPL
roc-forge repl

# Instant expect tests via interpreter
roc-forge test my_module.roc --engine=eval
```

### Always-On Built-In Modules

Available in every script without loading extensions:
- **Core & `basic-cli` compatibility**: `Stdout`, `Stderr`, `Stdin`, `echo!`, `Env`, `File`, `Dir`, `Path`, `Cmd`, `Arg`, `Utc`, `Sleep`, `Http`, `Json`, `Regex`, `Hash`, `Term` (including `Term.table!`), `Test`, `Assert`
- **Structured formats & calendar**: `DateTime.*` (`jiff` timezone-aware ISO-8601, arithmetic, business days), `Yaml.*`, `Csv.*`

---

## Opt-In Extension Architecture

Heavy infrastructure, database, lakehouse, and benchmarking capabilities live in **opt-in out-of-process extensions** (`roc-forge-ext-<name>` binaries speaking JSON-RPC over stdio with zero-copy Arrow IPC file handoff).

Load them explicitly (`--ext=data,perf`), auto-discover from `import ext.*`, or pin them in `roc-forge.toml`:

```toml
[script]
extensions = ["data", "perf", "postgres", "kafka", "qdrant"]
```

Manage extensions via `roc-forge ext`:

```bash
roc-forge ext list                        # List installed extensions & exported modules
roc-forge ext new my-ext                  # Scaffold a new `#![forbid(unsafe_code)]` extension crate
roc-forge ext build ./my-ext --install    # Build & install roc-forge-ext-my-ext into ~/.cargo/bin
```

### Standard Extensions Included in `roc-cli-std`

| Extension | Roc Module(s) | Capabilities |
| :--- | :--- | :--- |
| `data` | `Data.*`, `DataGen.*` | Apache Arrow 58, DataFusion 53.1 SQL, Parquet, Delta Lake 0.32, Apache Iceberg 0.10, Arrow IPC, plus full synthetic data generation, ODCS v2/v3 synthesis, statistical twins & DQ chaos injection |
| `perf` | `Perf.*` | Criterion-grade micro-benchmarks (warmup, bootstrap 95% CI, Tukey outliers, Welch's t-test), Roc/CLI bench, Tokio HTTP load generator, JSON baselines, SLA assertions, and `cargo bench` Criterion runner/reader |
| `flight` | `Flight.*` | Arrow Flight & Arrow Flight SQL client (`sql_query!`, `sql_tables!`, `do_get!`, `do_put_from_ipc!`, `list_flights!`) |
| `postgres` | `Pg.*` | Pure-Rust PostgreSQL queries, transactions, and zero-copy `Pg.copy_from_ipc!` / `Pg.query_to_ipc!` |
| `kafka` | `Kafka.*` | Pure-Rust Apache Kafka / Redpanda (`rskafka`) admin, produce/consume, and `Kafka.produce_from_ipc!` / `Kafka.consume_to_ipc!` |
| `valkey` | `Valkey.*` | Valkey / Redis KV, hashes, pub/sub, streams, TTLs |
| `qdrant` | `Qdrant.*` | Qdrant vector collections, L2-normalized batch upsert, similarity search, payload filters |
| `sqlite` | `Sqlite.*` | Embedded SQLite with Arrow IPC export/import |
| `cedar` | `Cedar.*` | `cedar-policy` 4.15 policy parsing, schema validation, batch evaluation, and AST diffing |
| `k8s` | `K8s.*` | `kube` 3.1 / `k8s-openapi` manifest parsing, SSA apply, diff, rollout status, logs |
| `aws` | `Aws.*` | AWS SDK (S3, STS, EKS, IAM, SecretsManager, CloudWatch Logs) + ARN parsing |
| `unix` | `Unix.*` | Safe POSIX syscalls (`nix`: uid/gid, signals, rlimits, uname, sysinfo, permissions) |
| `nix` | `Nix.*` | Nix flake evaluation, builds, store paths, and derivation inspection |
| `nu` | `Nu.*` | NuShell structured pipeline execution with automatic Roc/JSON/Arrow conversion |

---

## Synthetic Data Generation, Statistical Twins & DQ Chaos (`DataGen.*`)

The `data` extension ships a deterministic, SplitMix64-seeded Arrow 58 synthetic data engine:

- **Rich distributions & columns**: `seq_int`, `seq_id`, `int64`, `float64`, `normal`, `lognormal`, `pareto`, `poisson`, `exponential`, `beta`, `cat`, `weighted_cat`, `bool`, `date`, `timestamp_ms`, `uuid`, `email`, `name`, `ip`
- **Correlated relational schemas**: `DataGen.generate_relational!` with uniform/Zipf foreign keys (`fk`, `fk_zipf`), conditional columns (`conditional`), and derived arithmetic (`derived:mul`, `derived:bps`, etc.)
- **Time-series with regimes & ground-truth anomalies**: `DataGen.generate_timeseries!` supporting drift, volatility, seasonality, regime shifts, and labeled spikes/dropouts/flatlines
- **ODCS v2/v3 contract synthesis**: `DataGen.from_odcs!` parses Open Data Contract Standard YAML directly into compliant Arrow batches
- **Privacy-safe statistical twins (zero PII)**: `DataGen.profile!`, `DataGen.clone_stats!`, and `DataGen.diff_profiles!` preserve column distributions and cardinality while masking high-cardinality identifiers
- **DQ chaos fault injection**: `DataGen.inject_anomalies!` injects null spikes, corrupt enum/domain values, and duplicate rows to test data-quality gates
- **Chunked streaming & vector synthesis**: `DataGen.generate_stream_chunks!` (streaming Arrow IPC chunks to Postgres/Kafka/Flight) and `DataGen.generate_vectors!` (L2-normalized embeddings for Qdrant)

```bash
roc-forge eval --ext=data '
  t = DataGen.generate_table!(1000, 42, [
    ("id", "seq_id:ORD-"),
    ("desk", "weighted_cat:Rates=55|Credit=30|FX=15"),
    ("notional", "lognormal:10.0:1.0"),
  ])?
  Data.show!(t, 5)
'
```

---

## Performance Benchmarking & Criterion Integration (`Perf.*`)

The `perf` extension wraps statistical benchmarking, concurrent HTTP load testing, and Rust `criterion` 0.7 artifacts into a unified Roc API:

```bash
# Run native Rust Criterion benchmarks in roc-cli-std
cargo bench -p roc-cli-std --features data,script-host --bench datagen_and_eval

# Inspect Criterion estimates from Roc and enforce SLA / regression gates
roc-forge eval --ext=perf '
  rows = Perf.criterion_read!("target/criterion")?
  Perf.format_table!(rows)
'
```

Available `Perf.*` functions: `bench_roc!`, `bench_cmd!`, `http_load!`, `stats!`, `compare!`, `save_baseline!`, `load_baseline!`, `diff_baseline!`, `assert_sla!`, `format_table!`, `criterion_run!`, `criterion_read!`, `criterion_diff!`.

---

## Quickstart & Transpilation

```bash
# Check, lint, and test the workspace
mise run lint
mise run test

# Install `roc-forge` CLI globally (and optionally all 14 standard extensions)
mise run install
mise run install-extensions   # or `mise run install-all`

# Transpile a Roc module to JS + TypeScript declarations
roc-forge build src/Counter.roc --emit=js+dts --out dist/

# Transpile a Roc module to safe Rust
roc-forge build src/Domain.roc --emit=rs --out src/generated/

# Generate native Roc 0.1.0 stdlib & extern stubs from roc-forge.toml
roc-forge stubs .
```
