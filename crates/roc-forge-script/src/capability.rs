//! Static capability profiles and import verification for sandboxed Roc scripts.

use std::collections::BTreeSet;

use roc_forge_hir::{HirModule, ResolvedImport};
use serde::{Deserialize, Serialize};

use crate::error::ScriptError;

/// Pure standard library modules that never perform ambient I/O and are always permitted.
pub const BUILTIN_PURE_MODULES: &[&str] = &[
    "Asset", "Attr", "Bool", "Calendar", "Call", "Cdc", "Connect", "ContractVerify", "Corpus",
    "Datastar", "DataVault", "Deps", "Dict", "DqMode", "DqSql", "Expect", "F64", "Flight", "Flow",
    "Gen", "Grpc", "Guard", "Html", "I64", "Incremental", "Intl", "Json", "Kimball", "LatePolicy",
    "List", "Maintain", "Maintenance", "Math", "Medallion", "Model", "Num", "Partition",
    "Projection", "Regex", "Rel", "Response", "Result", "Rights", "Rng", "Scd", "Semantic", "Set",
    "Sql", "Sse", "Str", "Stream", "SynthTable", "Temporal", "Trigger", "Try", "U64", "U8",
    "Unstructured", "Ws",
];

/// Governance classification tier for a Roc script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptTier {
    /// Zero ambient I/O: workflow predicates, form validators, derived calculations.
    Pure,
    /// Portal-hosted script bound to Cedar-authorized capability interfaces.
    PortalHosted,
    /// Vectorized Arrow/DataFusion UDF (data quality rules, semantic expressions).
    DataUdf,
    /// Capability-secured server-side Roc Stored Procedure (multi-step SQL/WAP/DQ/Parallel).
    StoredProcedure,
    /// Local developer / operational CLI script (`roc-forge run` + `roc-cli-std`).
    CliOps,
    /// Out-of-process pure-Roc concurrent microservice (`roc-forge-serve`).
    Service,
}

/// Static capability allowlist enforced at script verification time (before execution!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityProfile {
    /// Only built-in pure modules (zero external host imports permitted).
    Pure,
    /// Built-in pure modules plus an explicit allowlist of host module aliases (e.g. `["Time", "CatalogRead"]`).
    AllowList(BTreeSet<String>),
    /// Trusted CLI / local development mode permitting any registered host module.
    Unrestricted,
}

impl CapabilityProfile {
    /// Constructs an allowlist profile from module names.
    pub fn allow_list(modules: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::AllowList(modules.into_iter().map(Into::into).collect())
    }

    /// Returns true if importing host module `alias` is permitted by this profile.
    pub fn permits_host_module(&self, alias: &str) -> bool {
        if BUILTIN_PURE_MODULES.contains(&alias) {
            return true;
        }
        match self {
            Self::Pure => false,
            Self::AllowList(allowed) => allowed.contains(alias),
            Self::Unrestricted => true,
        }
    }
}

/// Statically inspects every import declared in `module` against `profile`.
///
/// Fails closed with `ScriptError::CapabilityDenied` if any import is outside the allowed profile.
pub fn verify_module_capabilities(
    module: &HirModule,
    profile: &CapabilityProfile,
) -> Result<(), ScriptError> {
    for imp in &module.imports {
        match imp {
            ResolvedImport::BuiltinRuntime { alias } => {
                if !profile.permits_host_module(alias) {
                    return Err(ScriptError::CapabilityDenied {
                        module: alias.clone(),
                        reason: format!(
                            "builtin module `{alias}` is not permitted under capability profile {profile:?}"
                        ),
                    });
                }
            }
            ResolvedImport::ExternJs { alias, .. } | ResolvedImport::ExternRust { alias, .. } => {
                if !profile.permits_host_module(alias) {
                    return Err(ScriptError::CapabilityDenied {
                        module: alias.clone(),
                        reason: format!(
                            "host capability module `{alias}` is forbidden under capability profile {profile:?}"
                        ),
                    });
                }
            }
            ResolvedImport::RocModule {
                alias,
                import_path,
                package,
                ..
            } => {
                // Package imports (`pf.File`, `cli.Http`, `host.Fs`) arrive as `RocModule` when not
                // explicitly mapped in `roc-forge.toml`; enforce capability checks on any package import.
                if package.is_some() && !profile.permits_host_module(alias) {
                    return Err(ScriptError::CapabilityDenied {
                        module: alias.clone(),
                        reason: format!(
                            "package capability `{import_path}` (`{alias}`) is forbidden under capability profile {profile:?}"
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_pure_module_is_in_roc_forge_catalog() {
        for &module_name in BUILTIN_PURE_MODULES {
            assert!(
                roc_forge_catalog::lookup_module(module_name).is_some(),
                "BUILTIN_PURE_MODULES entry `{module_name}` missing from roc_forge_catalog::BUILTIN_CATALOG"
            );
        }
    }
}
