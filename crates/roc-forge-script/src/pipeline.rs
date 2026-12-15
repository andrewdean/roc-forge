//! Compile-time Typestate Script Verification Pipeline:
//! `ScriptPipeline<Unverified>` -> `ScriptPipeline<Verified>` -> `ScriptPipeline<Authorized>`.
//!
//! Engines (`roc-forge-eval`, `roc-forge-wasm`) accept only `ScriptPipeline<Authorized>`,
//! making it impossible at compile time to run an unparsed or capability-unchecked script.

use std::marker::PhantomData;

use roc_forge_hir::{HirModule, Int64Mode, ProjectConfig, lower_module};
use roc_forge_syntax::parse_module;
use roc_forge_types::{TypedModule, check_semantics, typecheck_module};

use crate::capability::{CapabilityProfile, verify_module_capabilities};
use crate::error::ScriptError;
use crate::hash::sha256_hex;

/// Typestate marker: raw source not yet parsed or typechecked.
#[derive(Debug, Clone, Copy)]
pub struct Unverified;

/// Typestate marker: parsed, lowered to HIR, and semantically typechecked.
#[derive(Debug, Clone, Copy)]
pub struct Verified;

/// Typestate marker: statically verified against a `CapabilityProfile` and ready to execute.
#[derive(Debug, Clone, Copy)]
pub struct Authorized;

/// Typestate-enforced Roc script compilation & capability verification pipeline.
#[derive(Debug, Clone)]
pub struct ScriptPipeline<State> {
    module_name: String,
    source: String,
    sha256: String,
    typed: Option<TypedModule>,
    profile: Option<CapabilityProfile>,
    _state: PhantomData<State>,
}

impl ScriptPipeline<Unverified> {
    /// Creates an unverified pipeline from raw Roc 0.1.0 source text.
    pub fn from_source(module_name: impl Into<String>, source: impl Into<String>) -> Self {
        let source = source.into();
        let sha256 = sha256_hex(source.as_bytes());
        Self {
            module_name: module_name.into(),
            source,
            sha256,
            typed: None,
            profile: None,
            _state: PhantomData,
        }
    }

    /// Parses, lowers to HIR, and typechecks the script.
    pub fn verify(
        self,
        config: &ProjectConfig,
        int64: Int64Mode,
    ) -> Result<ScriptPipeline<Verified>, ScriptError> {
        let ast = parse_module(&self.source)
            .map_err(|err| ScriptError::from_syntax(&self.module_name, &err))?;
        let hir = lower_module(self.module_name.clone(), &ast, config)
            .map_err(|err| ScriptError::from_hir(&self.module_name, &err))?;
        let typed = typecheck_module(hir, int64);
        let diags = check_semantics(&typed);
        if !diags.is_empty() {
            return Err(ScriptError::from_semantics(&self.module_name, &diags));
        }
        Ok(ScriptPipeline {
            module_name: self.module_name,
            source: self.source,
            sha256: self.sha256,
            typed: Some(typed),
            profile: None,
            _state: PhantomData,
        })
    }
}

impl ScriptPipeline<Verified> {
    /// Content-addressed SHA-256 hex digest of the script source.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Reference to the lowered HIR module.
    pub fn hir(&self) -> &HirModule {
        &self.typed.as_ref().expect("Verified invariant").hir
    }

    /// Reference to the typechecked module.
    pub fn typed_module(&self) -> &TypedModule {
        self.typed.as_ref().expect("Verified invariant")
    }

    /// Statically verifies that all module imports comply with `profile`.
    pub fn authorize(
        self,
        profile: CapabilityProfile,
    ) -> Result<ScriptPipeline<Authorized>, ScriptError> {
        let typed = self.typed.expect("Verified invariant");
        verify_module_capabilities(&typed.hir, &profile)?;
        Ok(ScriptPipeline {
            module_name: self.module_name,
            source: self.source,
            sha256: self.sha256,
            typed: Some(typed),
            profile: Some(profile),
            _state: PhantomData,
        })
    }
}

impl ScriptPipeline<Authorized> {
    /// Module name.
    pub fn module_name(&self) -> &str {
        &self.module_name
    }

    /// Original Roc source text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Content-addressed SHA-256 hex digest of the script source.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Reference to the authorized `TypedModule`.
    pub fn typed_module(&self) -> &TypedModule {
        self.typed.as_ref().expect("Authorized invariant")
    }

    /// Reference to the authorized `HirModule`.
    pub fn hir(&self) -> &HirModule {
        &self.typed.as_ref().expect("Authorized invariant").hir
    }

    /// Capability profile that authorized this script.
    pub fn capability_profile(&self) -> &CapabilityProfile {
        self.profile.as_ref().expect("Authorized invariant")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{HostRegistry, ScriptContext};
    use crate::value::ScriptValue;

    #[test]
    fn pure_profile_accepts_pure_script_and_rejects_host_import() {
        let cfg = ProjectConfig::default();
        let pure_src = r"
#!/usr/bin/env -S roc-forge run
module [score]

score = |x| x * 2 + 1
";
        let auth = ScriptPipeline::from_source("PureScript", pure_src)
            .verify(&cfg, Int64Mode::Number)
            .expect("pure script verifies")
            .authorize(CapabilityProfile::Pure)
            .expect("pure script authorized");
        assert_eq!(auth.sha256().len(), 64);

        let impure_src = r#"
app [main!] { cli: platform "roc-cli-std" }
import cli.Fs

main! = |_argv| Fs.read_utf8!("/etc/passwd")
"#;
        let err = ScriptPipeline::from_source("ImpureScript", impure_src)
            .verify(&cfg, Int64Mode::Number)
            .expect("syntax/typecheck passes")
            .authorize(CapabilityProfile::Pure)
            .expect_err("Pure profile MUST reject cli.Fs import");
        assert_eq!(err.code(), "ERR_SCRIPT_CAPABILITY_DENIED");
    }

    #[test]
    fn host_registry_enforces_revocation_check_before_invocation() {
        let mut reg = HostRegistry::empty();
        reg.register("Time", "now", |_ctx, _args| Ok(ScriptValue::I64(1234)));
        let reg = reg.with_revocation_check(|| {
            Err(ScriptError::Revoked {
                reason: "delegation del-1 revoked".to_owned(),
            })
        });
        let err = reg
            .invoke(&ScriptContext::default(), "Time", "now!", &[])
            .expect_err("revoked check must fail closed");
        assert_eq!(err.code(), "ERR_DELEGATION_REVOKED");
    }
}
