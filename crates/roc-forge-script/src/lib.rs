#![forbid(unsafe_code)]
//! `roc-forge-script`: Shared WIT-aligned value model, execution budgets, capability profiles,
//! host registry, and compile-time typestate pipeline shared by `roc-forge-eval` (interpreter)
//! and `roc-forge-wasm` (Wasmtime + direct `wasm-encoder`).
//!
//! 100% OS-independent and `wasm32-unknown-unknown` compatible.

pub mod budget;
pub mod capability;
pub mod error;
pub mod extension;
pub mod hash;
pub mod host;
pub mod observe;
pub mod pipeline;
pub mod value;

pub use budget::EvalBudget;
pub use capability::{
    BUILTIN_PURE_MODULES, CapabilityProfile, ScriptTier, verify_module_capabilities,
};
pub use error::ScriptError;
pub use extension::{
    EXTENSION_PROTOCOL_VERSION, ExtensionFnMeta, ExtensionMeta, ExtensionRequest,
    ExtensionResponse, ScriptExtension, WireValue,
};
#[cfg(feature = "stdio-server")]
pub use extension::serve_extension_stdio;
pub use hash::sha256_hex;
pub use host::{HostFn, HostRegistry, RevocationCheck, ScriptContext};
pub use observe::{
    FlowObserver, NoopObserver, PROBE_ALL, PROBE_ASYNC_POLL, PROBE_COMPUTE_FLIGHT,
    PROBE_COMPUTE_THROTTLE, PROBE_COMPUTE_WASM, PROBE_DQ_MEDIA, PROBE_EVAL_FN, PROBE_EVAL_PAR,
    PROBE_EVAL_ROP, PROBE_FLOW_CUSTOM, PROBE_FLOW_RUN, PROBE_FLOW_STEP, PROBE_FLOW_WAVE,
    PROBE_NONE, PROBE_ORCH_BARRIER, PROBE_ORCH_EVENT, PROBE_ORCH_WATCHDOG, PROBE_PROC,
    PROBE_PROJ_CACHE, PROBE_PROJ_MAT, PROBE_PROJ_RACE, PROBE_PROJ_ROUTE, PROBE_RESOURCE_PRESSURE,
    PROBE_SQL_EXEC, PROBE_STREAM_WINDOW, PROBE_UDF_BATCH, ProbeEvent, ProbePhase, ProbeTrack,
    SpanLink, W3cTraceContext, hash_symbol_u64, next_nonzero_u64, now_unix_ns_approx,
};
pub use pipeline::{Authorized, ScriptPipeline, Unverified, Verified};
pub use value::ScriptValue;
