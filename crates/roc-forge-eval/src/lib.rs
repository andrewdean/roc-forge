#![forbid(unsafe_code)]
//! `roc-forge-eval`: Safe, deterministic, `wasm32-unknown-unknown`-compatible embedded Roc 0.1.0
//! interpreter with cooperative fuel metering, memory budgeting, stack-depth guards, and
//! capability-scoped host function dispatch.

pub mod connector_dsl;
pub mod datagen_dsl;
pub mod rights_unstructured_dsl;
pub mod env;
pub mod eval;
pub mod flow;
pub mod html_dsl;
pub mod orchestrate_dsl;
pub mod pattern;
pub mod patterns_dsl;
pub mod repl;
pub mod service_dsl;
pub mod sql_dsl;
pub mod stdlib;

pub use eval::{
    EvalOutcome, Evaluator, ExpectReport, ExpectResult, FlowEvalOutcome, ModuleLoader,
    NoopModuleLoader, eval_expression, eval_module_flow_or_procedure, eval_module_function,
    run_script_main,
};
pub use html_dsl::{escape_html, format_datastar_sse_frame, render_script_vnode_to_html};
pub use repl::ReplSession;
pub use sql_dsl::{SqlUnitTestExecutorFn, register_global_sql_unit_test_executor};
pub use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError,
    ScriptPipeline, ScriptValue,
};
