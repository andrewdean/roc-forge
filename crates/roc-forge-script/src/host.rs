//! Capability-scoped host function registry and revocation check hook.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::ScriptError;
use crate::observe::{FlowObserver, PROBE_NONE, W3cTraceContext};
use crate::value::ScriptValue;

/// Invocation context passed to host capability functions (mirrors WIT `eval-context`).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ScriptContext {
    pub tenant_id: String,
    pub principal_id: String,
    pub trace_id: String,
    pub now_unix_ms: u64,
    pub argv: Vec<String>,
    /// Optional structured W3C Trace Context propagated across threads, Flight gRPC, and USDT probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_ctx: Option<Box<W3cTraceContext>>,
    /// Optional zero-cost observability sink (`OTel` + USDT/eBPF + Live Flight Recorder).
    #[serde(skip)]
    pub observer: Option<Arc<dyn FlowObserver>>,
}

impl fmt::Debug for ScriptContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptContext")
            .field("tenant_id", &self.tenant_id)
            .field("principal_id", &self.principal_id)
            .field("trace_id", &self.trace_id)
            .field("now_unix_ms", &self.now_unix_ms)
            .field("argv", &self.argv)
            .field("trace_ctx", &self.trace_ctx)
            .field("has_observer", &self.observer.is_some())
            .finish()
    }
}

impl PartialEq for ScriptContext {
    fn eq(&self, other: &Self) -> bool {
        self.tenant_id == other.tenant_id
            && self.principal_id == other.principal_id
            && self.trace_id == other.trace_id
            && self.now_unix_ms == other.now_unix_ms
            && self.argv == other.argv
            && self.trace_ctx == other.trace_ctx
    }
}

impl Eq for ScriptContext {}

impl ScriptContext {
    /// Attaches an observability sink (`OTel` + USDT/eBPF + `FlightRecorder`) to this script context.
    #[must_use]
    pub fn with_observer(mut self, observer: Arc<dyn FlowObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Attaches a W3C Trace Context and synchronizes `trace_id` with its 32-char hex representation.
    #[must_use]
    pub fn with_trace_ctx(mut self, trace_ctx: W3cTraceContext) -> Self {
        self.trace_id = trace_ctx.trace_id_hex();
        self.trace_ctx = Some(Box::new(trace_ctx));
        self
    }

    /// Returns the active probe bitmask (`0` when no observer is attached — `< 1 ns` fast path).
    #[inline]
    #[must_use]
    pub fn active_probe_mask(&self) -> u64 {
        self.observer.as_ref().map_or(PROBE_NONE, |o| o.active_mask())
    }

    /// Resolves the effective W3C Trace Context (explicit `trace_ctx`, parsed `trace_id`, or fresh root).
    #[must_use]
    pub fn effective_trace_ctx(&self) -> W3cTraceContext {
        if let Some(ctx) = &self.trace_ctx {
            return **ctx;
        }
        if let Some(ctx) = W3cTraceContext::from_trace_id_or_parent(&self.trace_id) {
            return ctx;
        }
        W3cTraceContext::new_root(true)
    }

    /// Clones this context with a child W3C span for scoped parallel threads / branches.
    #[must_use]
    pub fn with_child_span(&self, child: W3cTraceContext) -> Self {
        let mut next = self.clone();
        next.trace_id = child.trace_id_hex();
        next.trace_ctx = Some(Box::new(child));
        next
    }
}

/// Host function signature invoked by either `roc-forge-eval` or `roc-forge-wasm` host bindings.
pub type HostFn = Arc<
    dyn Fn(&ScriptContext, &[ScriptValue]) -> Result<ScriptValue, ScriptError> + Send + Sync,
>;

/// Optional revocation check executed before EVERY host capability invocation.
/// Allows `portico` to wire `RevocationStore::check(epoch, delegation)` so revoking an OBO
/// agent immediately halts in-flight scripts.
pub type RevocationCheck = Arc<dyn Fn() -> Result<(), ScriptError> + Send + Sync>;

/// Registry of capability-bound host functions indexed by `(module, function)`.
#[derive(Clone, Default)]
pub struct HostRegistry {
    functions: BTreeMap<(String, String), HostFn>,
    revocation_check: Option<RevocationCheck>,
}

impl fmt::Debug for HostRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<String> = self
            .functions
            .keys()
            .map(|(m, func)| format!("{m}.{func}"))
            .collect();
        f.debug_struct("HostRegistry")
            .field("functions", &keys)
            .field("has_revocation_check", &self.revocation_check.is_some())
            .finish()
    }
}

impl HostRegistry {
    /// Creates an empty host registry (pure execution — zero host capabilities).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Registers a host function under `(module, function)`.
    /// Both `foo` and `foo!` (Roc effectful naming) are matched cleanly at call time.
    pub fn register<F>(&mut self, module: impl Into<String>, function: impl Into<String>, f: F)
    where
        F: Fn(&ScriptContext, &[ScriptValue]) -> Result<ScriptValue, ScriptError>
            + Send
            + Sync
            + 'static,
    {
        let module = module.into();
        let function = function.into().trim_end_matches('!').to_owned();
        self.functions.insert((module, function), Arc::new(f));
    }

    /// Attaches a revocation check evaluated prior to every host function call.
    #[must_use]
    pub fn with_revocation_check<F>(mut self, check: F) -> Self
    where
        F: Fn() -> Result<(), ScriptError> + Send + Sync + 'static,
    {
        self.revocation_check = Some(Arc::new(check));
        self
    }

    /// Returns deduplicated module names registered in this host registry.
    pub fn module_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .functions
            .keys()
            .map(|(m, _)| m.as_str())
            .collect();
        names.dedup();
        names
    }

    /// Returns true if `(module, function)` is registered.
    pub fn contains(&self, module: &str, function: &str) -> bool {
        let normalized = function.trim_end_matches('!');
        self.functions
            .contains_key(&(module.to_owned(), normalized.to_owned()))
    }

    /// Invokes a registered host function after running any configured revocation check.
    pub fn invoke(
        &self,
        ctx: &ScriptContext,
        module: &str,
        function: &str,
        args: &[ScriptValue],
    ) -> Result<ScriptValue, ScriptError> {
        if let Some(check) = &self.revocation_check {
            check()?;
        }
        let normalized = function.trim_end_matches('!');
        let Some(host_fn) = self
            .functions
            .get(&(module.to_owned(), normalized.to_owned()))
        else {
            return Err(ScriptError::CapabilityDenied {
                module: module.to_owned(),
                reason: format!("host function `{module}.{function}` is not registered"),
            });
        };
        host_fn(ctx, args)
    }

    /// Installs an opt-in [`crate::ScriptExtension`], returning its manifest metadata.
    pub fn install_extension(
        &mut self,
        ext: &dyn crate::extension::ScriptExtension,
    ) -> Result<crate::extension::ExtensionMeta, ScriptError> {
        ext.register(self)?;
        Ok(ext.meta())
    }

    /// Lists all registered `(module, function)` pairs.
    pub fn registered_names(&self) -> Vec<(String, String)> {
        self.functions.keys().cloned().collect()
    }
}
