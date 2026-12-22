//! Sandboxed `wasm32-wasip2` WebAssembly Component compiler & durable-effect executor
//! for pure-Roc microservices (`roc-forge:service@0.4.0`).
//!
//! Compiles a reusable `#![forbid(unsafe_code)]` `wasm32-wasip2` guest runner linked against
//! `roc-forge-eval` (cached once in `$TMPDIR/roc-forge-wasip2-cache`), then embeds any
//! verified pure-Roc service bundle (`Service.roc` + sibling modules) in a standard
//! WebAssembly Custom Section (`roc-forge-service-bundle`) to produce a single,
//! self-contained, cryptographically hashable `.wasm` Component deployable in Wasmtime.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{CapabilityProfile, ScriptError, ScriptPipeline, ScriptValue, sha256_hex};
use serde::{Deserialize, Serialize};
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, ResourceLimiter, Store};
use wasmtime_wasi::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{IoView, WasiCtx, WasiCtxBuilder, WasiView};

use crate::rust_wasip2::{WasmArtifact, WasmCompileMode};

/// Standard WebAssembly Custom Section name storing the embedded pure-Roc service bundle.
pub const SERVICE_BUNDLE_SECTION: &str = "roc-forge-service-bundle";

/// Self-contained pure-Roc service source bundle embedded in a `.wasm` service component.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceSourceBundle {
    pub module_name: String,
    pub entry_source: String,
    pub sibling_modules: BTreeMap<String, String>,
    pub key_attr: String,
    pub hypermedia_prefix: String,
    pub source_sha256: String,
}

impl ServiceSourceBundle {
    /// Verifies and constructs a `ServiceSourceBundle` from in-memory Roc source.
    pub fn from_source(
        module_name: impl Into<String>,
        entry_source: &str,
        sibling_modules: BTreeMap<String, String>,
        config: &ProjectConfig,
    ) -> Result<Self, ScriptError> {
        let module_name = module_name.into();
        // Verify syntax, HIR, and semantics before packaging into WASM!
        let _verified = ScriptPipeline::from_source(&module_name, entry_source)
            .verify(config, Int64Mode::Number)?
            .authorize(CapabilityProfile::Unrestricted)?;

        let mut hash_input = format!("{module_name}\n{entry_source}\n");
        for (k, v) in &sibling_modules {
            hash_input.push_str(k);
            hash_input.push('\n');
            hash_input.push_str(v);
            hash_input.push('\n');
        }
        let source_sha256 = sha256_hex(hash_input.as_bytes());
        Ok(Self {
            module_name,
            entry_source: entry_source.to_owned(),
            sibling_modules,
            key_attr: config.html.key_attr.clone(),
            hypermedia_prefix: config.html.hypermedia_prefix.clone(),
            source_sha256,
        })
    }

    /// Loads an entry `.roc` file and all sibling `.roc` files in its directory into a bundle.
    pub fn from_file(entry_path: &Path, config: &ProjectConfig) -> Result<Self, ScriptError> {
        let entry_source = fs::read_to_string(entry_path).map_err(|e| ScriptError::WasmError {
            message: format!("failed reading {}: {e}", entry_path.display()),
        })?;
        let module_name = entry_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Service")
            .to_owned();
        let mut siblings = BTreeMap::new();
        if let Some(dir) = entry_path.parent()
            && let Ok(entries) = fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if p != entry_path
                    && p.extension().and_then(|e| e.to_str()) == Some("roc")
                    && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                    && let Ok(src) = fs::read_to_string(&p)
                {
                    siblings.insert(stem.to_owned(), src);
                }
            }
        }
        Self::from_source(module_name, &entry_source, siblings, config)
    }
}

/// Request envelope sent into the WASI P2 service guest via stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmServiceRequest {
    pub bundle: ServiceSourceBundle,
    /// `None` evaluates the `service` spec binding; `Some(fn_name)` invokes a handler function.
    pub fn_name: Option<String>,
    pub args_json: Vec<serde_json::Value>,
    pub effect_results: Vec<serde_json::Value>,
    pub max_steps: u64,
    pub max_memory_bytes: usize,
}

/// Result of one WASI P2 guest step.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WasmServiceStep {
    Done {
        value_json: serde_json::Value,
    },
    NeedEffect {
        index: usize,
        module: String,
        function: String,
        args_json: Vec<serde_json::Value>,
    },
    Error {
        message: String,
    },
}

/// Encodes a standard WebAssembly Custom Section (ID `0`) and appends it to `wasm_bytes`.
pub fn append_wasm_custom_section(wasm_bytes: &[u8], name: &str, payload: &[u8]) -> Vec<u8> {
    let mut section_body = Vec::with_capacity(name.len() + payload.len() + 10);
    write_uleb128(name.len() as u64, &mut section_body);
    section_body.extend_from_slice(name.as_bytes());
    section_body.extend_from_slice(payload);

    let mut out = Vec::with_capacity(wasm_bytes.len() + section_body.len() + 10);
    out.extend_from_slice(wasm_bytes);
    out.push(0x00); // Custom section ID
    write_uleb128(section_body.len() as u64, &mut out);
    out.extend_from_slice(&section_body);
    out
}

/// Extracts a named WebAssembly Custom Section from either a Core Module or a Component binary.
pub fn extract_wasm_custom_section(wasm_bytes: &[u8], target_name: &str) -> Option<Vec<u8>> {
    if wasm_bytes.len() < 8 || &wasm_bytes[..4] != b"\0asm" {
        return None;
    }
    let mut pos = 8usize;
    while pos < wasm_bytes.len() {
        let sec_id = wasm_bytes[pos];
        pos += 1;
        let (sec_len, consumed) = read_uleb128(&wasm_bytes[pos..])?;
        pos += consumed;
        let sec_len = usize::try_from(sec_len).ok()?;
        let sec_end = pos.checked_add(sec_len)?;
        if sec_end > wasm_bytes.len() {
            return None;
        }
        if sec_id == 0x00 {
            let sec_slice = &wasm_bytes[pos..sec_end];
            if let Some((name_len, n_consumed)) = read_uleb128(sec_slice) {
                let name_len = usize::try_from(name_len).ok()?;
                let name_start = n_consumed;
                let name_end = name_start.checked_add(name_len)?;
                if name_end <= sec_slice.len()
                    && sec_slice[name_start..name_end] == *target_name.as_bytes()
                {
                    return Some(sec_slice[name_end..].to_vec());
                }
            }
        }
        pos = sec_end;
    }
    None
}

fn write_uleb128(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn read_uleb128(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in bytes.iter().enumerate() {
        if shift >= 64 {
            return None;
        }
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Some((result, idx + 1));
        }
        shift += 7;
    }
    None
}

/// Compiles a pure-Roc service into a self-contained, Wasmtime-runnable `wasm32-wasip2`
/// WebAssembly Component binary with the verified service bundle embedded as a custom section.
pub fn compile_service_wasm_component(
    bundle: &ServiceSourceBundle,
) -> Result<WasmArtifact, ScriptError> {
    let base_component = ensure_wasip2_service_guest_component()?;
    let payload = serde_json::to_vec(bundle).map_err(|e| ScriptError::WasmError {
        message: format!("failed serializing service bundle: {e}"),
    })?;
    let bytes = append_wasm_custom_section(&base_component, SERVICE_BUNDLE_SECTION, &payload);
    let sha256 = sha256_hex(&bytes);
    Ok(WasmArtifact {
        is_component: crate::engine::is_wasm_component(&bytes),
        bytes,
        sha256,
        mode: WasmCompileMode::RustWasiP2,
    })
}

/// Extracts the embedded `ServiceSourceBundle` from a compiled `.wasm` service component.
pub fn read_service_bundle_from_wasm(wasm_bytes: &[u8]) -> Result<ServiceSourceBundle, ScriptError> {
    let payload =
        extract_wasm_custom_section(wasm_bytes, SERVICE_BUNDLE_SECTION).ok_or_else(|| {
            ScriptError::WasmError {
                message: format!(
                    "WASM binary missing `{SERVICE_BUNDLE_SECTION}` custom section"
                ),
            }
        })?;
    serde_json::from_slice(&payload).map_err(|e| ScriptError::WasmError {
        message: format!("invalid embedded service bundle JSON: {e}"),
    })
}

/// Compiled Wasmtime handle for executing a sandboxed WASI P2 pure-Roc service component.
pub struct CompiledServiceWasm {
    engine: Engine,
    component: Component,
    pub bundle: ServiceSourceBundle,
    pub sha256: String,
}

impl CompiledServiceWasm {
    /// Validates and JIT-compiles a self-contained `.wasm` service component into Wasmtime.
    pub fn from_bytes(wasm_bytes: &[u8]) -> Result<Self, ScriptError> {
        let bundle = read_service_bundle_from_wasm(wasm_bytes)?;
        let mut cfg = Config::new();
        cfg.consume_fuel(true);
        cfg.wasm_component_model(true);
        let engine = Engine::new(&cfg).map_err(|e| ScriptError::WasmError {
            message: format!("failed initializing Wasmtime engine: {e}"),
        })?;
        let component = Component::new(&engine, wasm_bytes).map_err(|e| ScriptError::WasmError {
            message: format!("failed validating WASI P2 service component: {e}"),
        })?;
        Ok(Self {
            engine,
            component,
            bundle,
            sha256: sha256_hex(wasm_bytes),
        })
    }

    /// Runs one deterministic, fuel- & memory-capped step inside Wasmtime with ZERO ambient authority.
    pub fn run_step(
        &self,
        req: &WasmServiceRequest,
        wasm_fuel: u64,
        max_linear_mem_bytes: usize,
    ) -> Result<WasmServiceStep, ScriptError> {
        // Run on a clean OS thread outside any active Tokio runtime context because
        // `wasmtime-wasi` sync bindings create an internal Tokio runtime per invocation.
        std::thread::scope(|scope| {
            scope
                .spawn(|| self.run_step_inner(req, wasm_fuel, max_linear_mem_bytes))
                .join()
                .map_err(|_| ScriptError::WasmError {
                    message: "WASM execution thread panicked".to_owned(),
                })?
        })
    }

    fn run_step_inner(
        &self,
        req: &WasmServiceRequest,
        wasm_fuel: u64,
        max_linear_mem_bytes: usize,
    ) -> Result<WasmServiceStep, ScriptError> {
        let stdin_bytes = serde_json::to_vec(req).map_err(|e| ScriptError::WasmError {
            message: format!("failed encoding WASM step request: {e}"),
        })?;
        let stdout_pipe = MemoryOutputPipe::new(4 * 1024 * 1024);
        let stderr_pipe = MemoryOutputPipe::new(256 * 1024);

        // Zero ambient capabilities: NO filesystem, NO network, NO env vars, ONLY stdin/stdout pipes!
        let wasi = WasiCtxBuilder::new()
            .stdin(MemoryInputPipe::new(stdin_bytes))
            .stdout(stdout_pipe.clone())
            .stderr(stderr_pipe.clone())
            .build();

        let state = ServiceWasiState {
            wasi,
            table: wasmtime::component::ResourceTable::new(),
            limiter: ServiceMemLimiter {
                max_bytes: max_linear_mem_bytes,
            },
        };

        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limiter);
        store
            .set_fuel(wasm_fuel)
            .map_err(|e| ScriptError::WasmError {
                message: format!("failed setting WASM fuel: {e}"),
            })?;

        let mut linker: Linker<ServiceWasiState> = Linker::new(&self.engine);
        wasmtime_wasi::add_to_linker_sync(&mut linker).map_err(|e| ScriptError::WasmError {
            message: format!("failed linking WASI P2: {e}"),
        })?;

        let cmd = wasmtime_wasi::bindings::sync::Command::instantiate(
            &mut store,
            &self.component,
            &linker,
        )
        .map_err(|e| ScriptError::WasmError {
            message: format!("failed instantiating WASI P2 service component: {e}"),
        })?;

        let run_res = cmd
            .wasi_cli_run()
            .call_run(&mut store)
            .map_err(|e| ScriptError::WasmError {
                message: format!("WASM service trap (fuel/memory/runtime): {e}"),
            })?;

        let stdout = stdout_pipe.contents();
        let stderr = stderr_pipe.contents();
        if run_res.is_err() && stdout.is_empty() {
            return Err(ScriptError::WasmError {
                message: format!(
                    "WASI P2 guest exited with error: {}",
                    String::from_utf8_lossy(&stderr)
                ),
            });
        }

        serde_json::from_slice(&stdout).map_err(|e| ScriptError::WasmError {
            message: format!(
                "invalid WASI P2 guest stdout JSON: {e} (stdout={}, stderr={})",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            ),
        })
    }
}

struct ServiceMemLimiter {
    max_bytes: usize,
}

impl ResourceLimiter for ServiceMemLimiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= self.max_bytes)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= 100_000)
    }
}

struct ServiceWasiState {
    wasi: WasiCtx,
    table: wasmtime::component::ResourceTable,
    limiter: ServiceMemLimiter,
}

impl IoView for ServiceWasiState {
    fn table(&mut self) -> &mut wasmtime::component::ResourceTable {
        &mut self.table
    }
}

impl WasiView for ServiceWasiState {
    fn ctx(&mut self) -> &mut WasiCtx {
        &mut self.wasi
    }
}

/// Converts a `ScriptValue` to a tagged-preserving JSON representation used across the WASM boundary.
pub fn encode_script_value_wire(val: &ScriptValue) -> serde_json::Value {
    match val {
        ScriptValue::Unit => serde_json::json!({ "$t": "unit" }),
        ScriptValue::Bool(b) => serde_json::json!({ "$t": "bool", "v": b }),
        ScriptValue::I64(n) => serde_json::json!({ "$t": "i64", "v": n }),
        ScriptValue::U64(n) => serde_json::json!({ "$t": "u64", "v": n }),
        ScriptValue::F64(n) => serde_json::json!({ "$t": "f64", "v": n }),
        ScriptValue::Str(s) => serde_json::json!({ "$t": "str", "v": s.as_ref() }),
        ScriptValue::Bytes(b) => serde_json::json!({ "$t": "bytes", "v": b.as_ref() }),
        ScriptValue::List(items) => serde_json::json!({
            "$t": "list",
            "v": items.iter().map(encode_script_value_wire).collect::<Vec<_>>()
        }),
        ScriptValue::Tuple(items) => serde_json::json!({
            "$t": "tuple",
            "v": items.iter().map(encode_script_value_wire).collect::<Vec<_>>()
        }),
        ScriptValue::Record(map) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in map.iter() {
                obj.insert(k.to_string(), encode_script_value_wire(v));
            }
            serde_json::json!({ "$t": "record", "v": obj })
        }
        ScriptValue::Tag { name, payload } => serde_json::json!({
            "$t": "tag",
            "n": name.as_ref(),
            "v": payload.iter().map(encode_script_value_wire).collect::<Vec<_>>()
        }),
        ScriptValue::Nominal { type_name, inner } => serde_json::json!({
            "$t": "nominal",
            "n": type_name.as_ref(),
            "v": encode_script_value_wire(inner)
        }),
    }
}

/// Decodes a tagged-preserving wire JSON value back into a lossless `ScriptValue`.
pub fn decode_script_value_wire(val: &serde_json::Value) -> ScriptValue {
    let Some(obj) = val.as_object() else {
        return ScriptValue::from_json(val);
    };
    let Some(tag) = obj.get("$t").and_then(serde_json::Value::as_str) else {
        return ScriptValue::from_json(val);
    };
    match tag {
        "unit" => ScriptValue::Unit,
        "bool" => ScriptValue::Bool(obj.get("v").and_then(serde_json::Value::as_bool).unwrap_or(false)),
        "i64" => ScriptValue::I64(obj.get("v").and_then(serde_json::Value::as_i64).unwrap_or(0)),
        "u64" => ScriptValue::U64(obj.get("v").and_then(serde_json::Value::as_u64).unwrap_or(0)),
        "f64" => ScriptValue::F64(obj.get("v").and_then(serde_json::Value::as_f64).unwrap_or(0.0)),
        "str" => ScriptValue::str(obj.get("v").and_then(serde_json::Value::as_str).unwrap_or("")),
        "bytes" => {
            let bs: Vec<u8> = obj
                .get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();
            ScriptValue::Bytes(bs.into())
        }
        "list" => {
            let items = obj
                .get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().map(decode_script_value_wire).collect())
                .unwrap_or_default();
            ScriptValue::list(items)
        }
        "tuple" => {
            let items = obj
                .get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().map(decode_script_value_wire).collect())
                .unwrap_or_default();
            ScriptValue::tuple(items)
        }
        "record" => {
            let mut map = BTreeMap::new();
            if let Some(fields) = obj.get("v").and_then(serde_json::Value::as_object) {
                for (k, v) in fields {
                    map.insert(std::sync::Arc::from(k.as_str()), decode_script_value_wire(v));
                }
            }
            ScriptValue::record(map)
        }
        "tag" => {
            let name = obj.get("n").and_then(serde_json::Value::as_str).unwrap_or("");
            let payload = obj
                .get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().map(decode_script_value_wire).collect())
                .unwrap_or_default();
            ScriptValue::tag(name, payload)
        }
        "nominal" => {
            let name = obj.get("n").and_then(serde_json::Value::as_str).unwrap_or("");
            let inner = obj
                .get("v")
                .map(decode_script_value_wire)
                .unwrap_or(ScriptValue::Unit);
            ScriptValue::Nominal {
                type_name: std::sync::Arc::from(name),
                inner: Box::new(inner),
            }
        }
        _ => ScriptValue::from_json(val),
    }
}

fn ensure_wasip2_service_guest_component() -> Result<Vec<u8>, ScriptError> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir
        .parent()
        .ok_or_else(|| ScriptError::WasmError {
            message: "cannot resolve roc-forge crates directory".to_owned(),
        })?;
    let eval_path = crates_dir.join("roc-forge-eval");
    let hir_path = crates_dir.join("roc-forge-hir");
    let script_path = crates_dir.join("roc-forge-script");

    let guest_main_rs = WASIP2_SERVICE_GUEST_MAIN_RS;
    let cache_key = sha256_hex(
        format!(
            "roc-service-guest-v1\n{}\n{guest_main_rs}",
            env!("CARGO_PKG_VERSION")
        )
        .as_bytes(),
    );

    let cache_root = env::temp_dir().join("roc-forge-wasip2-cache");
    fs::create_dir_all(&cache_root).map_err(|e| ScriptError::WasmError {
        message: format!("failed creating WASM cache dir: {e}"),
    })?;
    let cached_wasm = cache_root.join(format!("service-guest-{cache_key}.wasm"));
    if cached_wasm.is_file()
        && let Ok(bytes) = fs::read(&cached_wasm)
    {
        return Ok(bytes);
    }

    let build_dir = cache_root.join(format!("svc-guest-build-{}", &cache_key[..16]));
    let src_dir = build_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| ScriptError::WasmError {
        message: format!("failed creating guest build dir: {e}"),
    })?;

    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "roc_service_guest"
version = "0.1.0"
edition = "2024"

[dependencies]
roc-forge-eval = {{ path = {:?} }}
roc-forge-hir = {{ path = {:?} }}
roc-forge-script = {{ path = {:?} }}
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"

[profile.release]
opt-level = "s"
lto = false
"#,
        eval_path, hir_path, script_path
    );
    fs::write(build_dir.join("Cargo.toml"), cargo_toml).map_err(|e| ScriptError::WasmError {
        message: format!("failed writing guest Cargo.toml: {e}"),
    })?;
    fs::write(src_dir.join("main.rs"), guest_main_rs).map_err(|e| ScriptError::WasmError {
        message: format!("failed writing guest main.rs: {e}"),
    })?;

    let shared_target_dir = cache_root.join("service-guest-target");
    let output = Command::new("cargo")
        .arg("build")
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--release")
        .arg("--manifest-path")
        .arg(build_dir.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &shared_target_dir)
        .output()
        .map_err(|e| ScriptError::WasmError {
            message: format!("failed running cargo for wasm32-wasip2 service guest: {e}"),
        })?;

    if !output.status.success() {
        return Err(ScriptError::WasmError {
            message: format!(
                "wasm32-wasip2 service guest build failed:\n{}",
                String::from_utf8_lossy(&output.stderr)
            ),
        });
    }

    let built = shared_target_dir
        .join("wasm32-wasip2")
        .join("release")
        .join("roc_service_guest.wasm");
    let bytes = fs::read(&built).map_err(|e| ScriptError::WasmError {
        message: format!("failed reading {}: {e}", built.display()),
    })?;
    let tmp = cache_root.join(format!("service-guest-{cache_key}.wasm.tmp"));
    if fs::write(&tmp, &bytes).is_ok() {
        let _ = fs::rename(&tmp, &cached_wasm);
    }
    let _ = fs::remove_dir_all(&build_dir);
    Ok(bytes)
}

const WASIP2_SERVICE_GUEST_MAIN_RS: &str = r#"#![forbid(unsafe_code)]
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex};

use roc_forge_eval::{Evaluator, ModuleLoader};
use roc_forge_hir::{HtmlEmitConfig, Int64Mode, ProjectConfig};
use roc_forge_script::{
    CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError, ScriptPipeline,
    ScriptValue,
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct ServiceSourceBundle {
    module_name: String,
    entry_source: String,
    sibling_modules: BTreeMap<String, String>,
    key_attr: String,
    hypermedia_prefix: String,
}

#[derive(Deserialize)]
struct WasmServiceRequest {
    bundle: ServiceSourceBundle,
    fn_name: Option<String>,
    args_json: Vec<serde_json::Value>,
    effect_results: Vec<serde_json::Value>,
    max_steps: u64,
    max_memory_bytes: usize,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WasmServiceStep {
    Done { value_json: serde_json::Value },
    NeedEffect {
        index: usize,
        module: String,
        function: String,
        args_json: Vec<serde_json::Value>,
    },
    Error { message: String },
}

struct MapLoader(BTreeMap<String, String>);
impl ModuleLoader for MapLoader {
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError> {
        let cleaned = import_path
            .trim_start_matches("./")
            .trim_end_matches(".js")
            .trim_end_matches(".ts")
            .trim_end_matches(".roc");
        self.0
            .get(cleaned)
            .cloned()
            .ok_or_else(|| ScriptError::UndefinedSymbol {
                name: format!("sibling module `{cleaned}`"),
            })
    }
}

fn encode_wire(val: &ScriptValue) -> serde_json::Value {
    match val {
        ScriptValue::Unit => serde_json::json!({ "$t": "unit" }),
        ScriptValue::Bool(b) => serde_json::json!({ "$t": "bool", "v": b }),
        ScriptValue::I64(n) => serde_json::json!({ "$t": "i64", "v": n }),
        ScriptValue::U64(n) => serde_json::json!({ "$t": "u64", "v": n }),
        ScriptValue::F64(n) => serde_json::json!({ "$t": "f64", "v": n }),
        ScriptValue::Str(s) => serde_json::json!({ "$t": "str", "v": s.as_ref() }),
        ScriptValue::Bytes(b) => serde_json::json!({ "$t": "bytes", "v": b.as_ref() }),
        ScriptValue::List(items) => serde_json::json!({
            "$t": "list",
            "v": items.iter().map(encode_wire).collect::<Vec<_>>()
        }),
        ScriptValue::Tuple(items) => serde_json::json!({
            "$t": "tuple",
            "v": items.iter().map(encode_wire).collect::<Vec<_>>()
        }),
        ScriptValue::Record(map) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in map.iter() {
                obj.insert(k.to_string(), encode_wire(v));
            }
            serde_json::json!({ "$t": "record", "v": obj })
        }
        ScriptValue::Tag { name, payload } => serde_json::json!({
            "$t": "tag",
            "n": name.as_ref(),
            "v": payload.iter().map(encode_wire).collect::<Vec<_>>()
        }),
        ScriptValue::Nominal { type_name, inner } => serde_json::json!({
            "$t": "nominal",
            "n": type_name.as_ref(),
            "v": encode_wire(inner)
        }),
    }
}

fn decode_wire(val: &serde_json::Value) -> ScriptValue {
    let Some(obj) = val.as_object() else {
        return ScriptValue::from_json(val);
    };
    let Some(tag) = obj.get("$t").and_then(serde_json::Value::as_str) else {
        return ScriptValue::from_json(val);
    };
    match tag {
        "unit" => ScriptValue::Unit,
        "bool" => ScriptValue::Bool(obj.get("v").and_then(serde_json::Value::as_bool).unwrap_or(false)),
        "i64" => ScriptValue::I64(obj.get("v").and_then(serde_json::Value::as_i64).unwrap_or(0)),
        "u64" => ScriptValue::U64(obj.get("v").and_then(serde_json::Value::as_u64).unwrap_or(0)),
        "f64" => ScriptValue::F64(obj.get("v").and_then(serde_json::Value::as_f64).unwrap_or(0.0)),
        "str" => ScriptValue::str(obj.get("v").and_then(serde_json::Value::as_str).unwrap_or("")),
        "bytes" => {
            let bs: Vec<u8> = obj
                .get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().filter_map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok())).collect())
                .unwrap_or_default();
            ScriptValue::Bytes(bs.into())
        }
        "list" => ScriptValue::list(
            obj.get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().map(decode_wire).collect())
                .unwrap_or_default(),
        ),
        "tuple" => ScriptValue::tuple(
            obj.get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().map(decode_wire).collect())
                .unwrap_or_default(),
        ),
        "record" => {
            let mut map = BTreeMap::new();
            if let Some(fields) = obj.get("v").and_then(serde_json::Value::as_object) {
                for (k, v) in fields {
                    map.insert(Arc::from(k.as_str()), decode_wire(v));
                }
            }
            ScriptValue::record(map)
        }
        "tag" => ScriptValue::tag(
            obj.get("n").and_then(serde_json::Value::as_str).unwrap_or(""),
            obj.get("v")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().map(decode_wire).collect())
                .unwrap_or_default(),
        ),
        "nominal" => ScriptValue::Nominal {
            type_name: Arc::from(obj.get("n").and_then(serde_json::Value::as_str).unwrap_or("")),
            inner: Box::new(obj.get("v").map(decode_wire).unwrap_or(ScriptValue::Unit)),
        },
        _ => ScriptValue::from_json(val),
    }
}

fn main() {
    let mut raw = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut raw);
    let step = match serde_json::from_slice::<WasmServiceRequest>(&raw) {
        Ok(req) => execute_request(req),
        Err(e) => WasmServiceStep::Error {
            message: format!("invalid guest request JSON: {e}"),
        },
    };
    let out = serde_json::to_vec(&step).unwrap_or_else(|_| b"{}".to_vec());
    let _ = std::io::stdout().write_all(&out);
}

fn execute_request(req: WasmServiceRequest) -> WasmServiceStep {
    let mut project_cfg = ProjectConfig::default();
    project_cfg.html = HtmlEmitConfig {
        key_attr: req.bundle.key_attr.clone(),
        hypermedia_prefix: req.bundle.hypermedia_prefix.clone(),
    };

    let pipeline = match ScriptPipeline::from_source(&req.bundle.module_name, &req.bundle.entry_source)
        .verify(&project_cfg, Int64Mode::Number)
        .and_then(|v| v.authorize(CapabilityProfile::Unrestricted))
    {
        Ok(p) => p,
        Err(e) => return WasmServiceStep::Error { message: e.to_string() },
    };

    let pending_effect: Arc<Mutex<Option<WasmServiceStep>>> = Arc::new(Mutex::new(None));
    let effect_cursor = Arc::new(Mutex::new(0usize));
    let cached_results = Arc::new(req.effect_results);

    let mut host = HostRegistry::empty();
    let capability_fns: &[(&str, &str)] = &[
        ("State", "get!"),
        ("State", "put!"),
        ("State", "delete!"),
        ("State", "keys!"),
        ("PubSub", "publish!"),
        ("Data", "store_batch!"),
        ("Data", "to_records!"),
        ("Async", "all!"),
        ("Async", "race!"),
        ("Async", "settled!"),
        ("Http", "request!"),
        ("Rest", "get_json!"),
        ("Rest", "post_json!"),
        ("GraphQl", "query!"),
        ("Grpc", "call!"),
        ("Flight", "query!"),
    ];

    for &(m, f) in capability_fns {
        let pend = Arc::clone(&pending_effect);
        let cur = Arc::clone(&effect_cursor);
        let res_vec = Arc::clone(&cached_results);
        let mod_name = m.to_owned();
        let fn_name = f.to_owned();
        host.register(m, f, move |_ctx, args| {
            let mut idx_guard = cur.lock().unwrap();
            let idx = *idx_guard;
            *idx_guard += 1;
            if let Some(cached) = res_vec.get(idx) {
                return Ok(decode_wire(cached));
            }
            let mut p = pend.lock().unwrap();
            *p = Some(WasmServiceStep::NeedEffect {
                index: idx,
                module: mod_name.clone(),
                function: fn_name.clone(),
                args_json: args.iter().map(encode_wire).collect(),
            });
            Err(ScriptError::HostError {
                module: mod_name.clone(),
                function: fn_name.clone(),
                message: "__YIELD_EFFECT__".to_owned(),
            })
        });
    }

    let ctx = ScriptContext::default();
    let budget = EvalBudget {
        max_steps: req.max_steps,
        max_memory_bytes: req.max_memory_bytes,
        ..EvalBudget::cli_default()
    };
    let loader = MapLoader(req.bundle.sibling_modules);
    let mut eval = Evaluator::new(&host, &ctx, budget)
        .with_project_config(project_cfg)
        .with_module_loader(&loader);

    let env = match eval.load_module(&pipeline) {
        Ok(e) => e,
        Err(e) => return WasmServiceStep::Error { message: e.to_string() },
    };

    let result = if let Some(fn_name) = req.fn_name {
        let args: Vec<ScriptValue> = req.args_json.iter().map(decode_wire).collect();
        eval.call_function(&env, &fn_name, &args).map(|o| o.value)
    } else if let Some(val) = env.get("service") {
        if matches!(val, roc_forge_eval::env::Val::Closure(_)) {
            eval.call_function(&env, "service", &[ScriptValue::Unit]).map(|o| o.value)
        } else {
            val.to_script_value()
        }
    } else {
        Err(ScriptError::UndefinedSymbol {
            name: "service".to_owned(),
        })
    };

    if let Some(effect_req) = pending_effect.lock().unwrap().take() {
        return effect_req;
    }

    match result {
        Ok(val) => WasmServiceStep::Done {
            value_json: encode_wire(&val),
        },
        Err(e) => WasmServiceStep::Error {
            message: e.to_string(),
        },
    }
}
"#;
