# `roc-forge`

Zero-dependency multi-target **Roc 0.1.0** transpiler and build toolkit written in pure Rust.

`roc-forge` compiles pure Roc 0.1.0 modules to:
- **JavaScript / TypeScript + `.d.ts`** (`--emit=js`, `--emit=ts`, `--emit=js+dts`)
- **Standards-based Web Components** (`[component.<tag>]` with Shadow DOM, observed attributes, Elmish `init`/`update`/`view`)
- **Safe `#![forbid(unsafe_code)]` Rust** (`--emit=rs`, `--emit=rs --bin`, `roc-forge run`, `roc-forge check`) for backend domain logic, SSR HTML views, and native CLI applications
- **Typed Roc 0.1.0 interface stubs** (`roc-forge stubs`) driven directly from `[extern.*]` and `[rust.extern.*]` declarations in `roc-forge.toml`

## Workspace Crates

| Crate | Purpose |
| :--- | :--- |
| `roc-forge-syntax` | Zero-dependency Roc 0.1.0 lexer & parser |
| `roc-forge-hir` | High-level IR lowering & `roc-forge.toml` project configuration (`[emit]`, `[emit.html]`, `[extern.*]`, `[rust.extern.*]`, `[component.*]`) |
| `roc-forge-types` | Type inference, exhaustiveness & Roc-remapped diagnostics |
| `roc-forge-bindgen` | TypeScript `.d.ts` & Rust extern binding generation |
| `roc-forge-codegen` | JS/TS/Web Component emitter, safe Rust emitter, HTML SSR DSL codegen, and embedded browser runtime (`roc-runtime`, `roc-web-component`) |
| `roc-forge-cli` | `roc-forge` binary (`build`, `check`, `test`, `run`, `watch`, `stubs`, `init`) |

## Quickstart

```bash
# Check, lint, and test the workspace
mise run lint
mise run test

# Install the `roc-forge` CLI globally
mise run install

# Transpile a Roc module to JS + TypeScript declarations
roc-forge build src/Counter.roc --emit=js+dts --out dist/

# Transpile a Roc module to safe Rust
roc-forge build src/Domain.roc --emit=rs --out src/generated/

# Run a Roc CLI script natively via Rust fast-path cache
roc-forge run cli/hello.roc -- --name world

# Generate native Roc 0.1.0 stdlib & extern stubs from roc-forge.toml
roc-forge stubs .
```
