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
pub use pipeline::{Authorized, ScriptPipeline, Unverified, Verified};
pub use value::ScriptValue;
