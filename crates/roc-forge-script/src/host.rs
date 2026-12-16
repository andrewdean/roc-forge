//! Capability-scoped host function registry and revocation check hook.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::ScriptError;
use crate::value::ScriptValue;

/// Invocation context passed to host capability functions (mirrors WIT `eval-context`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptContext {
    pub tenant_id: String,
    pub principal_id: String,
    pub trace_id: String,
    pub now_unix_ms: u64,
    pub argv: Vec<String>,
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
