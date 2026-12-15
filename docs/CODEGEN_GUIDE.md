# `roc-forge` Codegen & Configuration Guide

`roc-forge` compiles pure **Roc 0.1.0** modules into either **JavaScript/TypeScript + Web Components** or **`#![forbid(unsafe_code)]` Rust** with zero external compiler dependencies.

## `roc-forge.toml` Schema

```toml
[emit]
format = "js+dts"                    # ts | js | js+dts | test | rs
int64 = "number"                     # number | bigint
sourcemap = true
out_dir = "dist"
include = ["../shared"]
runtime = "@roc-forge/runtime"       # or "./roc-runtime.js"
web_component_runtime = "@roc-forge/wc"

# Configurable HTML SSR hypermedia attributes (`Attr.hm_*` and keyed nodes):
[emit.html]
hypermedia_prefix = "data-hx-"       # e.g. "data-pt-" for portico or "hx-" for HTMX
key_attr = "data-key"                # e.g. "data-pt-key"

# JS/TS external module bindings (eliminates hand-written glue wrappers):
[extern.HostApi]
from = "@app/host-api"

[extern.HostApi.symbols]
post_json = "postJson"

# Rust external module bindings for `--emit=rs`:
[rust.extern.Fs]
path = "roc_cli_std::fs"

# Direct Web Component registration:
[component.metric-card]
module = "MetricCard"
dom = "shadow"                       # light | shadow
mount = "self"                       # self | first-child
stylesheets = ["app-base"]
observed_attributes = ["label"]
properties = ["label"]
```

## Targets & Workflows

- **Web Components / ESM**: `roc-forge build src/ --emit=js+dts --out dist/`
- **Safe Rust modules (domain / SSR views)**: `roc-forge build src/Domain.roc --emit=rs --out src/generated/`
- **Standalone Rust CLI binaries**: `roc-forge build roc/main.roc --emit=rs --bin --release --out target/my-cli`
- **Fast-path execution**: `roc-forge run roc/main.roc -- --help`
- **Diagnostics & native `expect` tests**: `roc-forge check roc/` and `roc-forge test roc/`
- **Roc 0.1.0 LSP & `roc check` stubs**: `roc-forge stubs .` (or `roc-forge stubs . --rust`)
