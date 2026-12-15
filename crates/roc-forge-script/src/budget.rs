//! Deterministic resource sandboxing limits shared by `roc-forge-eval` and `roc-forge-wasm`.

use serde::{Deserialize, Serialize};

/// Resource limits governing a single Roc script invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalBudget {
    /// Maximum AST/VM/WASM fuel steps before trapping with `ScriptError::FuelExhausted`.
    pub max_steps: u64,
    /// Maximum approximate memory allocation in bytes before trapping with `ScriptError::MemoryLimitExceeded`.
    pub max_memory_bytes: usize,
    /// Maximum function call stack depth before trapping with `ScriptError::StackOverflow`.
    pub max_call_depth: usize,
    /// Optional wall-clock execution timeout in milliseconds (`0` = disabled / rely on fuel).
    pub timeout_ms: u64,
}

impl EvalBudget {
    /// Tight sandbox preset for pure workflow guard predicates and form expressions.
    pub const fn pure_default() -> Self {
        Self {
            max_steps: 50_000,
            max_memory_bytes: 2 * 1024 * 1024,
            max_call_depth: 64,
            timeout_ms: 25,
        }
    }

    /// Balanced sandbox preset for portal-hosted scripts, alert routing, and governance validators.
    pub const fn portal_default() -> Self {
        Self {
            max_steps: 500_000,
            max_memory_bytes: 16 * 1024 * 1024,
            max_call_depth: 128,
            timeout_ms: 250,
        }
    }

    /// High-throughput preset for vectorized Arrow/DataFusion UDF batches (data quality & semantic engines).
    pub const fn data_udf_default() -> Self {
        Self {
            max_steps: 5_000_000,
            max_memory_bytes: 64 * 1024 * 1024,
            max_call_depth: 128,
            timeout_ms: 1_000,
        }
    }

    /// Generous budget for interactive CLI scripts (`roc-forge run`) and `roc-forge repl`.
    pub const fn cli_default() -> Self {
        Self {
            max_steps: 50_000_000,
            max_memory_bytes: 256 * 1024 * 1024,
            max_call_depth: 512,
            timeout_ms: 0,
        }
    }
}

impl Default for EvalBudget {
    fn default() -> Self {
        Self::portal_default()
    }
}
