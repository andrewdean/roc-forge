//! Typed error ADT shared across `roc-forge-script`, `roc-forge-eval`, and `roc-forge-wasm`.

use std::fmt;

use roc_forge_hir::HirError;
use roc_forge_syntax::SyntaxError;
use roc_forge_types::SemanticDiagnostic;

/// Exhaustive error taxonomy for Roc script parsing, verification, sandboxing, and execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptError {
    Syntax {
        file: String,
        message: String,
    },
    Hir {
        file: String,
        message: String,
    },
    Semantic {
        file: String,
        diagnostics: Vec<String>,
    },
    CapabilityDenied {
        module: String,
        reason: String,
    },
    Revoked {
        reason: String,
    },
    FuelExhausted {
        limit: u64,
    },
    MemoryLimitExceeded {
        limit_bytes: usize,
        attempted_bytes: usize,
    },
    StackOverflow {
        max_depth: usize,
    },
    Timeout {
        timeout_ms: u64,
    },
    TypeMismatch {
        expected: String,
        found: String,
        context: String,
    },
    UndefinedSymbol {
        name: String,
    },
    DivisionByZero,
    NonExhaustiveMatch {
        scrutinee: String,
    },
    InvalidArity {
        callee: String,
        expected: usize,
        found: usize,
    },
    AssertionFailed {
        message: String,
    },
    HostError {
        module: String,
        function: String,
        message: String,
    },
    WasmError {
        message: String,
    },
    ScriptReturnedErr {
        message: String,
    },
}

impl ScriptError {
    /// Stable machine-readable error code for HTTP/MCP/audit responses.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Syntax { .. } => "ERR_SCRIPT_SYNTAX",
            Self::Hir { .. } => "ERR_SCRIPT_HIR",
            Self::Semantic { .. } => "ERR_SCRIPT_SEMANTIC",
            Self::CapabilityDenied { .. } => "ERR_SCRIPT_CAPABILITY_DENIED",
            Self::Revoked { .. } => "ERR_DELEGATION_REVOKED",
            Self::FuelExhausted { .. } => "ERR_SCRIPT_FUEL_EXHAUSTED",
            Self::MemoryLimitExceeded { .. } => "ERR_SCRIPT_MEMORY_LIMIT",
            Self::StackOverflow { .. } => "ERR_SCRIPT_STACK_OVERFLOW",
            Self::Timeout { .. } => "ERR_SCRIPT_TIMEOUT",
            Self::TypeMismatch { .. } => "ERR_SCRIPT_TYPE_MISMATCH",
            Self::UndefinedSymbol { .. } => "ERR_SCRIPT_UNDEFINED_SYMBOL",
            Self::DivisionByZero => "ERR_SCRIPT_DIV_ZERO",
            Self::NonExhaustiveMatch { .. } => "ERR_SCRIPT_NON_EXHAUSTIVE_MATCH",
            Self::InvalidArity { .. } => "ERR_SCRIPT_ARITY",
            Self::AssertionFailed { .. } => "ERR_SCRIPT_ASSERT_FAILED",
            Self::HostError { .. } => "ERR_SCRIPT_HOST",
            Self::WasmError { .. } => "ERR_SCRIPT_WASM",
            Self::ScriptReturnedErr { .. } => "ERR_SCRIPT_RETURNED_ERR",
        }
    }

    pub fn from_syntax(file: impl Into<String>, err: &SyntaxError) -> Self {
        Self::Syntax {
            file: file.into(),
            message: err.to_string(),
        }
    }

    pub fn from_hir(file: impl Into<String>, err: &HirError) -> Self {
        Self::Hir {
            file: file.into(),
            message: err.to_string(),
        }
    }

    pub fn from_semantics(file: impl Into<String>, diags: &[SemanticDiagnostic]) -> Self {
        Self::Semantic {
            file: file.into(),
            diagnostics: diags
                .iter()
                .map(|d| match &d.hint {
                    Some(hint) => format!("{} (help: {hint})", d.message),
                    None => d.message.clone(),
                })
                .collect(),
        }
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { file, message } => write!(f, "[{file}] syntax error: {message}"),
            Self::Hir { file, message } => write!(f, "[{file}] HIR error: {message}"),
            Self::Semantic { file, diagnostics } => {
                write!(f, "[{file}] semantic error(s): {}", diagnostics.join("; "))
            }
            Self::CapabilityDenied { module, reason } => {
                write!(f, "capability denied for `{module}`: {reason}")
            }
            Self::Revoked { reason } => write!(f, "delegation revoked: {reason}"),
            Self::FuelExhausted { limit } => {
                write!(f, "script exceeded fuel budget ({limit} steps)")
            }
            Self::MemoryLimitExceeded {
                limit_bytes,
                attempted_bytes,
            } => write!(
                f,
                "script exceeded memory budget ({attempted_bytes} > {limit_bytes} bytes)"
            ),
            Self::StackOverflow { max_depth } => {
                write!(f, "script exceeded max call stack depth ({max_depth})")
            }
            Self::Timeout { timeout_ms } => {
                write!(f, "script exceeded wall-clock timeout ({timeout_ms} ms)")
            }
            Self::TypeMismatch {
                expected,
                found,
                context,
            } => write!(f, "type mismatch in {context}: expected {expected}, found {found}"),
            Self::UndefinedSymbol { name } => write!(f, "undefined symbol `{name}`"),
            Self::DivisionByZero => f.write_str("division by zero"),
            Self::NonExhaustiveMatch { scrutinee } => {
                write!(f, "no match arm matched value `{scrutinee}`")
            }
            Self::InvalidArity {
                callee,
                expected,
                found,
            } => write!(
                f,
                "wrong number of arguments for `{callee}`: expected {expected}, found {found}"
            ),
            Self::AssertionFailed { message } => write!(f, "expect failed: {message}"),
            Self::HostError {
                module,
                function,
                message,
            } => write!(f, "host call `{module}.{function}` failed: {message}"),
            Self::WasmError { message } => write!(f, "WASM runtime error: {message}"),
            Self::ScriptReturnedErr { message } => write!(f, "script returned Err: {message}"),
        }
    }
}

impl std::error::Error for ScriptError {}
