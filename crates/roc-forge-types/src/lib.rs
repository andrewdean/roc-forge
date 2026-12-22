pub mod diagnostics;
pub mod infer;
pub mod ty;

pub use diagnostics::{SemanticDiagnostic, check_semantics};
pub use infer::{
    ModuleInterface, TypeEnv, TypedModule, bind_pattern_types, typecheck_module,
    typecheck_module_with_imports,
};
pub use ty::{AliasInfo, MethodDomain, NominalInfo, PrimTy, Ty};
