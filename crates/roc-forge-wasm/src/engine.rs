//! Wasmtime sandbox engine with fuel metering, RAM limits, epoch interruption,
//! SHA-256 artifact caching, core WASM linear-memory ABI, and WASI P2 Component execution.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use roc_forge_script::{
    EvalBudget, HostRegistry, ScriptContext, ScriptError, ScriptValue, sha256_hex,
};
use wasmtime::component::{Component, Linker as ComponentLinker};
use wasmtime::{
    Caller, Config, Engine, Linker as CoreLinker, Module, ResourceLimiter, Store,
    StoreLimits, StoreLimitsBuilder, Trap,
};
use wasmtime_wasi::bindings::sync::Command;
use wasmtime_wasi::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{IoView, ResourceTable, WasiCtx, WasiCtxBuilder, WasiView};

/// Compiled WebAssembly artifact cached in memory by SHA-256 digest.
#[derive(Clone)]
pub enum CompiledWasm {
    /// Core MVP WebAssembly 1.0 module (emitted by Path B2 `wasm-encoder` or core Rust guests).
    Core(Module),
    /// WebAssembly Component Model binary (emitted by Path B1 `wasm32-wasip2`).
    Component(Component),
}

/// Execution result returned from [`WasmScriptEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct WasmExecOutcome {
    pub value: ScriptValue,
    pub fuel_consumed: u64,
    pub wasm_sha256: String,
}

/// Borrowed columnar input slice passed to `<fn>_batch_cols` in linear WASM memory.
#[derive(Debug, Clone, Copy)]
pub enum CoreColumnSlice<'a> {
    F64(&'a [f64]),
    I64(&'a [i64]),
}

impl CoreColumnSlice<'_> {
    #[must_use]
    pub const fn len(&self) -> usize {
        match self {
            Self::F64(s) => s.len(),
            Self::I64(s) => s.len(),
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Expected scalar return element type for `<fn>_batch_cols`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreBatchReturn {
    F64,
    I64,
}

/// Vectorized output column returned by `<fn>_batch_cols`.
#[derive(Debug, Clone, PartialEq)]
pub enum CoreBatchOutput {
    F64(Vec<f64>),
    I64(Vec<i64>),
}

/// Pre-instantiated pure core WASM instance checked out from [`WasmInstancePool`] for
/// partition-local DataFusion batch execution with O(1) `roc_reset()` reuse.
struct PooledCoreInstance {
    store: Store<CoreStoreState>,
    instance: wasmtime::Instance,
    max_memory_bytes: usize,
}

/// Bounded thread-safe pool of pre-instantiated pure core WASM stores keyed by SHA-256 digest.
///
/// Reuses `Store` + `Instance` across DataFusion `RecordBatch`es, calling `roc_reset()` and
/// refreshing fuel on every checkout so per-batch overhead drops from ~200 µs to sub-microsecond.
pub struct WasmInstancePool {
    max_idle_per_module: usize,
    pools: Mutex<HashMap<String, Vec<PooledCoreInstance>>>,
}

impl WasmInstancePool {
    /// Creates a new pool retaining up to `max_idle_per_module` warm instances per SHA-256 module.
    #[must_use]
    pub fn new(max_idle_per_module: usize) -> Self {
        Self {
            max_idle_per_module: max_idle_per_module.max(1),
            pools: Mutex::new(HashMap::new()),
        }
    }

    fn checkout(&self, digest: &str, min_memory_bytes: usize) -> Option<PooledCoreInstance> {
        let mut guard = self.pools.lock().ok()?;
        let entries = guard.get_mut(digest)?;
        let pos = entries
            .iter()
            .position(|inst| inst.max_memory_bytes >= min_memory_bytes)?;
        Some(entries.swap_remove(pos))
    }

    fn checkin(&self, digest: String, inst: PooledCoreInstance) {
        if let Ok(mut guard) = self.pools.lock() {
            let entries = guard.entry(digest).or_default();
            if entries.len() < self.max_idle_per_module {
                entries.push(inst);
            }
        }
    }

    /// Returns total number of warm pooled instances across all cached modules.
    #[must_use]
    pub fn idle_instances(&self) -> usize {
        self.pools
            .lock()
            .map_or(0, |g| g.values().map(Vec::len).sum())
    }
}

struct CoreStoreState {
    limits: StoreLimits,
    host: HostRegistry,
    ctx: ScriptContext,
    last_host_error: Option<ScriptError>,
}

struct WasiComponentState {
    limits: StoreLimits,
    table: ResourceTable,
    wasi: WasiCtx,
}

impl IoView for WasiComponentState {
    fn table(&mut self) -> &mut ResourceTable {
        &mut self.table
    }
}

impl WasiView for WasiComponentState {
    fn ctx(&mut self) -> &mut WasiCtx {
        &mut self.wasi
    }
}

/// Shared, thread-safe Wasmtime engine with compiled artifact cache and reusable instance pool.
pub struct WasmScriptEngine {
    engine: Engine,
    cache: RwLock<HashMap<String, Arc<CompiledWasm>>>,
    pool: WasmInstancePool,
}

impl WasmScriptEngine {
    /// Creates a new sandboxed Wasmtime engine with fuel metering, epoch interruption,
    /// and Component Model support enabled.
    pub fn new() -> Result<Self, ScriptError> {
        let mut cfg = Config::new();
        cfg.consume_fuel(true);
        cfg.epoch_interruption(true);
        cfg.wasm_component_model(true);
        let engine = Engine::new(&cfg).map_err(|err| ScriptError::WasmError {
            message: format!("failed to initialize Wasmtime engine: {err}"),
        })?;
        Ok(Self {
            engine,
            cache: RwLock::new(HashMap::new()),
            pool: WasmInstancePool::new(16),
        })
    }

    /// Returns a reference to the warm core WASM instance pool.
    #[must_use]
    pub fn instance_pool(&self) -> &WasmInstancePool {
        &self.pool
    }

    /// Returns a reference to the underlying Wasmtime `Engine` (e.g. to increment epochs).
    #[must_use]
    pub fn raw_engine(&self) -> &Engine {
        &self.engine
    }

    /// Returns how many compiled artifacts are currently cached by SHA-256.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.cache.read().map_or(0, |c| c.len())
    }

    /// Compiles (or retrieves from SHA-256 cache) a core WASM module or WASI P2 Component.
    pub fn compile_cached(&self, wasm_bytes: &[u8]) -> Result<(String, Arc<CompiledWasm>), ScriptError> {
        let digest = sha256_hex(wasm_bytes);
        if let Ok(guard) = self.cache.read()
            && let Some(hit) = guard.get(&digest)
        {
            return Ok((digest, Arc::clone(hit)));
        }

        let compiled = if is_wasm_component(wasm_bytes) {
            let comp = Component::new(&self.engine, wasm_bytes).map_err(|err| {
                ScriptError::WasmError {
                    message: format!("failed to compile WASM component: {err}"),
                }
            })?;
            Arc::new(CompiledWasm::Component(comp))
        } else {
            let module = Module::new(&self.engine, wasm_bytes).map_err(|err| {
                ScriptError::WasmError {
                    message: format!("failed to compile core WASM module: {err}"),
                }
            })?;
            Arc::new(CompiledWasm::Core(module))
        };

        if let Ok(mut guard) = self.cache.write() {
            guard.insert(digest.clone(), Arc::clone(&compiled));
        }
        Ok((digest, compiled))
    }

    /// Executes a `wasm32-wasip2` Component binary by passing JSON `{ "func": ..., "args": ... }`
    /// over an in-memory virtual stdin pipe and reading JSON output from virtual stdout.
    ///
    /// The guest has ZERO filesystem, ZERO network, ZERO environment variables, and strict
    /// fuel + linear memory limits.
    pub fn call_component_json(
        &self,
        wasm_bytes: &[u8],
        func_name: &str,
        args: &[ScriptValue],
        budget: EvalBudget,
    ) -> Result<WasmExecOutcome, ScriptError> {
        let (digest, compiled) = self.compile_cached(wasm_bytes)?;
        let CompiledWasm::Component(component) = compiled.as_ref() else {
            return Err(ScriptError::WasmError {
                message: "expected a WASM Component binary, got a core WASM module".to_owned(),
            });
        };

        let request = serde_json::json!({
            "func": func_name,
            "args": args.iter().map(ScriptValue::to_json).collect::<Vec<_>>(),
        })
        .to_string();

        let stdin_pipe = MemoryInputPipe::new(request.into_bytes());
        let stdout_pipe = MemoryOutputPipe::new(budget.max_memory_bytes.min(4 * 1024 * 1024));
        let stderr_pipe = MemoryOutputPipe::new(64 * 1024);

        let wasi = WasiCtxBuilder::new()
            .stdin(stdin_pipe)
            .stdout(stdout_pipe.clone())
            .stderr(stderr_pipe.clone())
            .build();

        let limits = StoreLimitsBuilder::new()
            .memory_size(budget.max_memory_bytes)
            .instances(16)
            .tables(16)
            .build();

        let state = WasiComponentState {
            limits,
            table: ResourceTable::new(),
            wasi,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits as &mut dyn ResourceLimiter);
        store.set_fuel(budget.max_steps).map_err(|err| ScriptError::WasmError {
            message: format!("failed to configure fuel: {err}"),
        })?;
        store.set_epoch_deadline(u64::MAX / 2);

        let mut linker: ComponentLinker<WasiComponentState> = ComponentLinker::new(&self.engine);
        wasmtime_wasi::add_to_linker_sync(&mut linker).map_err(|err| ScriptError::WasmError {
            message: format!("failed to link WASI P2 host: {err}"),
        })?;

        let command = Command::instantiate(&mut store, component, &linker)
            .map_err(|err| map_wasmtime_error(&err, budget))?;

        let run_res = command.wasi_cli_run().call_run(&mut store);
        let remaining_fuel = store.get_fuel().unwrap_or(0);
        let fuel_consumed = budget.max_steps.saturating_sub(remaining_fuel);

        match run_res {
            Ok(Ok(())) => {}
            Ok(Err(())) => {
                let stderr_bytes = stderr_pipe.contents();
                let stderr_txt = String::from_utf8_lossy(&stderr_bytes);
                return Err(ScriptError::WasmError {
                    message: format!("WASI P2 guest exited with error: {}", stderr_txt.trim()),
                });
            }
            Err(err) => return Err(map_wasmtime_error(&err, budget)),
        }

        let stdout_bytes = stdout_pipe.contents();
        let stdout_str = String::from_utf8_lossy(&stdout_bytes);
        let parsed: serde_json::Value =
            serde_json::from_str(stdout_str.trim()).map_err(|err| ScriptError::WasmError {
                message: format!(
                    "invalid JSON from WASI P2 guest: {err} (raw=`{}`)",
                    stdout_str.trim()
                ),
            })?;

        if let Some(err_msg) = parsed.get("error").and_then(serde_json::Value::as_str) {
            return Err(ScriptError::WasmError {
                message: err_msg.to_owned(),
            });
        }
        let val_json = parsed.get("ok").unwrap_or(&parsed);
        Ok(WasmExecOutcome {
            value: ScriptValue::from_json(val_json),
            fuel_consumed,
            wasm_sha256: digest,
        })
    }

    /// Calls a scalar `i64` export (`(i64, ...) -> i64`) on a core WASM module with fuel + RAM caps.
    pub fn call_core_i64(
        &self,
        wasm_bytes: &[u8],
        func_name: &str,
        args: &[i64],
        host: HostRegistry,
        ctx: ScriptContext,
        budget: EvalBudget,
    ) -> Result<(i64, u64), ScriptError> {
        let (_digest, compiled) = self.compile_cached(wasm_bytes)?;
        let CompiledWasm::Core(module) = compiled.as_ref() else {
            return Err(ScriptError::WasmError {
                message: "expected core WASM module, got Component".to_owned(),
            });
        };

        let mut store = self.build_core_store(host, ctx, budget)?;
        let linker = self.build_core_linker()?;
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let func = instance
            .get_func(&mut store, func_name)
            .ok_or_else(|| ScriptError::UndefinedSymbol {
                name: func_name.to_owned(),
            })?;

        let wasm_args: Vec<wasmtime::Val> = args.iter().copied().map(wasmtime::Val::I64).collect();
        let mut results = [wasmtime::Val::I64(0)];
        func.call(&mut store, &wasm_args, &mut results)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let fuel_consumed = budget.max_steps.saturating_sub(store.get_fuel().unwrap_or(0));
        let out = results[0].i64().ok_or_else(|| ScriptError::TypeMismatch {
            expected: "i64".to_owned(),
            found: format!("{:?}", results[0]),
            context: format!("WASM export `{func_name}`"),
        })?;
        Ok((out, fuel_consumed))
    }

    /// Calls a scalar `f64` export (`(f64, ...) -> f64`) on a core WASM module with fuel + RAM caps.
    pub fn call_core_f64(
        &self,
        wasm_bytes: &[u8],
        func_name: &str,
        args: &[f64],
        host: HostRegistry,
        ctx: ScriptContext,
        budget: EvalBudget,
    ) -> Result<(f64, u64), ScriptError> {
        let (_digest, compiled) = self.compile_cached(wasm_bytes)?;
        let CompiledWasm::Core(module) = compiled.as_ref() else {
            return Err(ScriptError::WasmError {
                message: "expected core WASM module, got Component".to_owned(),
            });
        };

        let mut store = self.build_core_store(host, ctx, budget)?;
        let linker = self.build_core_linker()?;
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let func = instance
            .get_func(&mut store, func_name)
            .ok_or_else(|| ScriptError::UndefinedSymbol {
                name: func_name.to_owned(),
            })?;

        let wasm_args: Vec<wasmtime::Val> =
            args.iter().copied().map(|v| wasmtime::Val::F64(v.to_bits())).collect();
        let mut results = [wasmtime::Val::F64(0)];
        func.call(&mut store, &wasm_args, &mut results)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let fuel_consumed = budget.max_steps.saturating_sub(store.get_fuel().unwrap_or(0));
        let out = results[0].f64().ok_or_else(|| ScriptError::TypeMismatch {
            expected: "f64".to_owned(),
            found: format!("{:?}", results[0]),
            context: format!("WASM export `{func_name}`"),
        })?;
        Ok((out, fuel_consumed))
    }

    /// Vectorized zero-copy linear-memory batch evaluation of `f64` Arrow columns:
    /// writes `inputs` into guest linear memory via `roc_alloc`, invokes `batch_fn(in_ptr, out_ptr, len)`,
    /// and reads back `outputs` in a single WASM call!
    pub fn call_core_batch_f64(
        &self,
        wasm_bytes: &[u8],
        batch_fn: &str,
        inputs: &[f64],
        budget: EvalBudget,
    ) -> Result<(Vec<f64>, u64), ScriptError> {
        let (_digest, compiled) = self.compile_cached(wasm_bytes)?;
        let CompiledWasm::Core(module) = compiled.as_ref() else {
            return Err(ScriptError::WasmError {
                message: "expected core WASM module for batch f64".to_owned(),
            });
        };
        let mut store = self.build_core_store(HostRegistry::empty(), ScriptContext::default(), budget)?;
        let linker = self.build_core_linker()?;
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| ScriptError::WasmError {
                message: "core WASM module missing exported `memory`".to_owned(),
            })?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "roc_alloc")
            .map_err(|err| ScriptError::WasmError {
                message: format!("core WASM module missing `roc_alloc`: {err}"),
            })?;
        let batch = instance
            .get_typed_func::<(i32, i32, i32), ()>(&mut store, batch_fn)
            .map_err(|err| ScriptError::UndefinedSymbol {
                name: format!("{batch_fn} ({err})"),
            })?;

        let byte_len = inputs.len().checked_mul(8).ok_or(ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: usize::MAX,
        })?;
        let byte_len_i32 = i32::try_from(byte_len).map_err(|_| ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: byte_len,
        })?;
        let count_i32 = i32::try_from(inputs.len()).map_err(|_| ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: byte_len,
        })?;

        let in_ptr = alloc
            .call(&mut store, byte_len_i32)
            .map_err(|err| map_core_error(&err, &store, budget))?;
        let out_ptr = alloc
            .call(&mut store, byte_len_i32)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let mut raw_in = Vec::with_capacity(byte_len);
        for &v in inputs {
            raw_in.extend_from_slice(&v.to_le_bytes());
        }
        let in_offset = usize::try_from(in_ptr).map_err(|_| ScriptError::WasmError {
            message: "negative in_ptr from roc_alloc".to_owned(),
        })?;
        memory
            .write(&mut store, in_offset, &raw_in)
            .map_err(|_| ScriptError::MemoryLimitExceeded {
                limit_bytes: budget.max_memory_bytes,
                attempted_bytes: in_offset.saturating_add(byte_len),
            })?;

        batch
            .call(&mut store, (in_ptr, out_ptr, count_i32))
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let out_offset = usize::try_from(out_ptr).map_err(|_| ScriptError::WasmError {
            message: "negative out_ptr from roc_alloc".to_owned(),
        })?;
        let mut raw_out = vec![0u8; byte_len];
        memory
            .read(&store, out_offset, &mut raw_out)
            .map_err(|err| ScriptError::WasmError {
                message: format!("failed to read batch output from WASM memory: {err}"),
            })?;

        let outputs: Vec<f64> = raw_out
            .chunks_exact(8)
            .map(|chunk| f64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]))
            .collect();
        let fuel_consumed = budget.max_steps.saturating_sub(store.get_fuel().unwrap_or(0));
        Ok((outputs, fuel_consumed))
    }

    /// Vectorized zero-copy linear-memory batch evaluation of `i64` Arrow columns.
    pub fn call_core_batch_i64(
        &self,
        wasm_bytes: &[u8],
        batch_fn: &str,
        inputs: &[i64],
        budget: EvalBudget,
    ) -> Result<(Vec<i64>, u64), ScriptError> {
        let (_digest, compiled) = self.compile_cached(wasm_bytes)?;
        let CompiledWasm::Core(module) = compiled.as_ref() else {
            return Err(ScriptError::WasmError {
                message: "expected core WASM module for batch i64".to_owned(),
            });
        };
        let mut store = self.build_core_store(HostRegistry::empty(), ScriptContext::default(), budget)?;
        let linker = self.build_core_linker()?;
        let instance = linker
            .instantiate(&mut store, module)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| ScriptError::WasmError {
                message: "core WASM module missing exported `memory`".to_owned(),
            })?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "roc_alloc")
            .map_err(|err| ScriptError::WasmError {
                message: format!("core WASM module missing `roc_alloc`: {err}"),
            })?;
        let batch = instance
            .get_typed_func::<(i32, i32, i32), ()>(&mut store, batch_fn)
            .map_err(|err| ScriptError::UndefinedSymbol {
                name: format!("{batch_fn} ({err})"),
            })?;

        let byte_len = inputs.len().checked_mul(8).ok_or(ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: usize::MAX,
        })?;
        let byte_len_i32 = i32::try_from(byte_len).map_err(|_| ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: byte_len,
        })?;
        let count_i32 = i32::try_from(inputs.len()).map_err(|_| ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: byte_len,
        })?;

        let in_ptr = alloc
            .call(&mut store, byte_len_i32)
            .map_err(|err| map_core_error(&err, &store, budget))?;
        let out_ptr = alloc
            .call(&mut store, byte_len_i32)
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let mut raw_in = Vec::with_capacity(byte_len);
        for &v in inputs {
            raw_in.extend_from_slice(&v.to_le_bytes());
        }
        let in_offset = usize::try_from(in_ptr).map_err(|_| ScriptError::WasmError {
            message: "negative in_ptr from roc_alloc".to_owned(),
        })?;
        memory
            .write(&mut store, in_offset, &raw_in)
            .map_err(|_| ScriptError::MemoryLimitExceeded {
                limit_bytes: budget.max_memory_bytes,
                attempted_bytes: in_offset.saturating_add(byte_len),
            })?;

        batch
            .call(&mut store, (in_ptr, out_ptr, count_i32))
            .map_err(|err| map_core_error(&err, &store, budget))?;

        let out_offset = usize::try_from(out_ptr).map_err(|_| ScriptError::WasmError {
            message: "negative out_ptr from roc_alloc".to_owned(),
        })?;
        let mut raw_out = vec![0u8; byte_len];
        memory
            .read(&store, out_offset, &mut raw_out)
            .map_err(|err| ScriptError::WasmError {
                message: format!("failed to read batch output from WASM memory: {err}"),
            })?;

        let outputs: Vec<i64> = raw_out
            .chunks_exact(8)
            .map(|chunk| i64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]))
            .collect();
        let fuel_consumed = budget.max_steps.saturating_sub(store.get_fuel().unwrap_or(0));
        Ok((outputs, fuel_consumed))
    }

    /// Pooled, vectorized multi-column batch evaluation (`<fn>_batch_cols(desc_ptr, out_ptr, len)`).
    ///
    /// Reuses a warm pre-instantiated [`Store`] from [`WasmInstancePool`], resets the bump arena
    /// via `roc_reset()`, writes all input columns + pointer table into linear memory, executes
    /// the entire batch in a single WASM call, zeroes scratch regions on completion, and returns
    /// the warm instance to the pool.
    pub fn call_core_batch_cols(
        &self,
        wasm_bytes: &[u8],
        batch_cols_fn: &str,
        columns: &[CoreColumnSlice<'_>],
        ret_kind: CoreBatchReturn,
        budget: EvalBudget,
    ) -> Result<(CoreBatchOutput, u64), ScriptError> {
        if columns.is_empty() {
            return Err(ScriptError::WasmError {
                message: "call_core_batch_cols requires at least one input column".to_owned(),
            });
        }
        let num_rows = columns[0].len();
        if columns.iter().any(|c| c.len() != num_rows) {
            return Err(ScriptError::WasmError {
                message: "all input columns in call_core_batch_cols must have identical length"
                    .to_owned(),
            });
        }
        if num_rows == 0 {
            let empty = match ret_kind {
                CoreBatchReturn::F64 => CoreBatchOutput::F64(Vec::new()),
                CoreBatchReturn::I64 => CoreBatchOutput::I64(Vec::new()),
            };
            return Ok((empty, 0));
        }

        let (digest, compiled) = self.compile_cached(wasm_bytes)?;
        let CompiledWasm::Core(module) = compiled.as_ref() else {
            return Err(ScriptError::WasmError {
                message: "expected core WASM module for call_core_batch_cols".to_owned(),
            });
        };

        let mut pooled = if let Some(inst) = self.pool.checkout(&digest, budget.max_memory_bytes) {
            inst
        } else {
            let mut store =
                self.build_core_store(HostRegistry::empty(), ScriptContext::default(), budget)?;
            let linker = self.build_core_linker()?;
            let instance = linker
                .instantiate(&mut store, module)
                .map_err(|err| map_core_error(&err, &store, budget))?;
            PooledCoreInstance {
                store,
                instance,
                max_memory_bytes: budget.max_memory_bytes,
            }
        };

        // Reset fuel, epoch deadline, and bump arena before executing this batch.
        pooled
            .store
            .set_fuel(budget.max_steps)
            .map_err(|err| ScriptError::WasmError {
                message: format!("failed to reset fuel on pooled store: {err}"),
            })?;
        pooled.store.set_epoch_deadline(u64::MAX / 2);
        pooled.store.data_mut().last_host_error = None;

        let reset = pooled
            .instance
            .get_typed_func::<(), ()>(&mut pooled.store, "roc_reset")
            .map_err(|err| ScriptError::WasmError {
                message: format!("core WASM module missing `roc_reset`: {err}"),
            })?;
        reset
            .call(&mut pooled.store, ())
            .map_err(|err| map_core_error(&err, &pooled.store, budget))?;

        let memory = pooled
            .instance
            .get_memory(&mut pooled.store, "memory")
            .ok_or_else(|| ScriptError::WasmError {
                message: "core WASM module missing exported `memory`".to_owned(),
            })?;
        let alloc = pooled
            .instance
            .get_typed_func::<i32, i32>(&mut pooled.store, "roc_alloc")
            .map_err(|err| ScriptError::WasmError {
                message: format!("core WASM module missing `roc_alloc`: {err}"),
            })?;
        let batch = pooled
            .instance
            .get_typed_func::<(i32, i32, i32), ()>(&mut pooled.store, batch_cols_fn)
            .map_err(|err| ScriptError::UndefinedSymbol {
                name: format!("{batch_cols_fn} ({err})"),
            })?;

        let col_byte_len = num_rows.checked_mul(8).ok_or(ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: usize::MAX,
        })?;
        let col_byte_len_i32 =
            i32::try_from(col_byte_len).map_err(|_| ScriptError::MemoryLimitExceeded {
                limit_bytes: budget.max_memory_bytes,
                attempted_bytes: col_byte_len,
            })?;
        let desc_byte_len =
            columns.len().checked_mul(4).ok_or(ScriptError::MemoryLimitExceeded {
                limit_bytes: budget.max_memory_bytes,
                attempted_bytes: usize::MAX,
            })?;
        let desc_byte_len_i32 =
            i32::try_from(desc_byte_len).map_err(|_| ScriptError::MemoryLimitExceeded {
                limit_bytes: budget.max_memory_bytes,
                attempted_bytes: desc_byte_len,
            })?;
        let count_i32 = i32::try_from(num_rows).map_err(|_| ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: col_byte_len,
        })?;

        let desc_ptr = alloc
            .call(&mut pooled.store, desc_byte_len_i32)
            .map_err(|err| map_core_error(&err, &pooled.store, budget))?;
        let out_ptr = alloc
            .call(&mut pooled.store, col_byte_len_i32)
            .map_err(|err| map_core_error(&err, &pooled.store, budget))?;

        let mut col_ptrs: Vec<i32> = Vec::with_capacity(columns.len());
        let mut scratch_ranges: Vec<(usize, usize)> = Vec::with_capacity(columns.len() + 2);
        let desc_offset = usize::try_from(desc_ptr).map_err(|_| ScriptError::WasmError {
            message: "negative desc_ptr from roc_alloc".to_owned(),
        })?;
        let out_offset = usize::try_from(out_ptr).map_err(|_| ScriptError::WasmError {
            message: "negative out_ptr from roc_alloc".to_owned(),
        })?;
        scratch_ranges.push((desc_offset, desc_byte_len));
        scratch_ranges.push((out_offset, col_byte_len));

        for col in columns {
            let ptr = alloc
                .call(&mut pooled.store, col_byte_len_i32)
                .map_err(|err| map_core_error(&err, &pooled.store, budget))?;
            let offset = usize::try_from(ptr).map_err(|_| ScriptError::WasmError {
                message: "negative col_ptr from roc_alloc".to_owned(),
            })?;
            let mut raw = Vec::with_capacity(col_byte_len);
            match col {
                CoreColumnSlice::F64(slice) => {
                    for &v in *slice {
                        raw.extend_from_slice(&v.to_le_bytes());
                    }
                }
                CoreColumnSlice::I64(slice) => {
                    for &v in *slice {
                        raw.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            memory
                .write(&mut pooled.store, offset, &raw)
                .map_err(|_| ScriptError::MemoryLimitExceeded {
                    limit_bytes: budget.max_memory_bytes,
                    attempted_bytes: offset.saturating_add(col_byte_len),
                })?;
            col_ptrs.push(ptr);
            scratch_ranges.push((offset, col_byte_len));
        }

        let mut desc_raw = Vec::with_capacity(desc_byte_len);
        for &ptr in &col_ptrs {
            desc_raw.extend_from_slice(&ptr.to_le_bytes());
        }
        memory
            .write(&mut pooled.store, desc_offset, &desc_raw)
            .map_err(|_| ScriptError::MemoryLimitExceeded {
                limit_bytes: budget.max_memory_bytes,
                attempted_bytes: desc_offset.saturating_add(desc_byte_len),
            })?;

        batch
            .call(&mut pooled.store, (desc_ptr, out_ptr, count_i32))
            .map_err(|err| map_core_error(&err, &pooled.store, budget))?;

        let mut raw_out = vec![0u8; col_byte_len];
        memory
            .read(&pooled.store, out_offset, &mut raw_out)
            .map_err(|err| ScriptError::WasmError {
                message: format!("failed to read multi-batch output from WASM memory: {err}"),
            })?;

        let fuel_consumed = budget
            .max_steps
            .saturating_sub(pooled.store.get_fuel().unwrap_or(0));

        // Zero scratch buffers and reset arena before returning the warm instance to the pool
        // so zero residual query data can ever leak across callers or tenants.
        let zeros = vec![0u8; col_byte_len.max(desc_byte_len)];
        for (offset, len) in scratch_ranges {
            let _ = memory.write(&mut pooled.store, offset, &zeros[..len]);
        }
        let _ = pooled.store.set_fuel(1_000);
        if reset.call(&mut pooled.store, ()).is_ok() {
            self.pool.checkin(digest, pooled);
        }

        let output = match ret_kind {
            CoreBatchReturn::F64 => CoreBatchOutput::F64(
                raw_out
                    .chunks_exact(8)
                    .map(|c| f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
                    .collect(),
            ),
            CoreBatchReturn::I64 => CoreBatchOutput::I64(
                raw_out
                    .chunks_exact(8)
                    .map(|c| i64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
                    .collect(),
            ),
        };
        Ok((output, fuel_consumed))
    }

    fn build_core_store(
        &self,
        host: HostRegistry,
        ctx: ScriptContext,
        budget: EvalBudget,
    ) -> Result<Store<CoreStoreState>, ScriptError> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(budget.max_memory_bytes)
            .instances(8)
            .tables(8)
            .build();
        let state = CoreStoreState {
            limits,
            host,
            ctx,
            last_host_error: None,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits as &mut dyn ResourceLimiter);
        store.set_fuel(budget.max_steps).map_err(|err| ScriptError::WasmError {
            message: format!("failed to configure fuel: {err}"),
        })?;
        store.set_epoch_deadline(u64::MAX / 2);
        Ok(store)
    }

    fn build_core_linker(&self) -> Result<CoreLinker<CoreStoreState>, ScriptError> {
        let mut linker: CoreLinker<CoreStoreState> = CoreLinker::new(&self.engine);
        linker
            .func_wrap(
                "env",
                "host_call_i64",
                |mut caller: Caller<'_, CoreStoreState>,
                 mod_ptr: i32,
                 mod_len: i32,
                 fn_ptr: i32,
                 fn_len: i32,
                 arg0: i64|
                 -> Result<i64, wasmtime::Error> {
                    let Some(mem) = caller
                        .get_export("memory")
                        .and_then(wasmtime::Extern::into_memory)
                    else {
                        return Err(wasmtime::Error::msg("missing guest memory"));
                    };
                    let mod_name = read_guest_str(&mem, &caller, mod_ptr, mod_len)?;
                    let fn_name = read_guest_str(&mem, &caller, fn_ptr, fn_len)?;
                    let res = {
                        let data = caller.data();
                        data.host.invoke(
                            &data.ctx,
                            &mod_name,
                            &fn_name,
                            &[ScriptValue::I64(arg0)],
                        )
                    };
                    match res {
                        Ok(ScriptValue::I64(n)) => Ok(n),
                        Ok(ScriptValue::Bool(b)) => Ok(i64::from(b)),
                        Ok(ScriptValue::Unit) => Ok(0),
                        Ok(other) => {
                            let err = ScriptError::TypeMismatch {
                                expected: "I64".to_owned(),
                                found: other.to_string(),
                                context: format!("host_call_i64({mod_name}.{fn_name})"),
                            };
                            caller.data_mut().last_host_error = Some(err.clone());
                            Err(wasmtime::Error::msg(err.to_string()))
                        }
                        Err(err) => {
                            caller.data_mut().last_host_error = Some(err.clone());
                            Err(wasmtime::Error::msg(err.to_string()))
                        }
                    }
                },
            )
            .map_err(|err| ScriptError::WasmError {
                message: format!("failed to wire env::host_call_i64: {err}"),
            })?;
        Ok(linker)
    }
}

fn read_guest_str(
    mem: &wasmtime::Memory,
    caller: &Caller<'_, CoreStoreState>,
    ptr: i32,
    len: i32,
) -> Result<String, wasmtime::Error> {
    let start = usize::try_from(ptr).map_err(|_| wasmtime::Error::msg("negative guest ptr"))?;
    let n = usize::try_from(len).map_err(|_| wasmtime::Error::msg("negative guest len"))?;
    let mut buf = vec![0u8; n];
    mem.read(caller, start, &mut buf)
        .map_err(|e| wasmtime::Error::msg(format!("guest memory read OOB: {e}")))?;
    String::from_utf8(buf).map_err(|e| wasmtime::Error::msg(format!("invalid UTF-8: {e}")))
}

/// Detects the WebAssembly Component Model magic header (`\0asm\x0d\x00\x01\x00`).
#[must_use]
pub fn is_wasm_component(bytes: &[u8]) -> bool {
    bytes.len() >= 8
        && bytes[0..4] == [0x00, 0x61, 0x73, 0x6d]
        && bytes[4..8] == [0x0d, 0x00, 0x01, 0x00]
}

fn map_core_error(
    err: &wasmtime::Error,
    store: &Store<CoreStoreState>,
    budget: EvalBudget,
) -> ScriptError {
    if let Some(host_err) = &store.data().last_host_error {
        return host_err.clone();
    }
    map_wasmtime_error(err, budget)
}

fn map_wasmtime_error(err: &wasmtime::Error, budget: EvalBudget) -> ScriptError {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        match trap {
            Trap::OutOfFuel => {
                return ScriptError::FuelExhausted {
                    limit: budget.max_steps,
                };
            }
            Trap::Interrupt => {
                return ScriptError::Timeout {
                    timeout_ms: budget.timeout_ms,
                };
            }
            Trap::StackOverflow => {
                return ScriptError::StackOverflow {
                    max_depth: budget.max_call_depth,
                };
            }
            Trap::IntegerDivisionByZero => {
                return ScriptError::DivisionByZero;
            }
            _ => {}
        }
    }
    let msg = err.to_string();
    if msg.contains("memory") && (msg.contains("limit") || msg.contains("grow") || msg.contains("allocation")) {
        return ScriptError::MemoryLimitExceeded {
            limit_bytes: budget.max_memory_bytes,
            attempted_bytes: budget.max_memory_bytes.saturating_add(65_536),
        };
    }
    ScriptError::WasmError { message: msg }
}
