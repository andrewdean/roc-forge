pub mod diagnostics;
pub mod infer;
pub mod ty;

pub use diagnostics::{SemanticDiagnostic, check_semantics};
pub use infer::{TypeEnv, TypedModule, bind_pattern_types, typecheck_module};
pub use ty::{MethodDomain, NominalInfo, PrimTy, Ty};
