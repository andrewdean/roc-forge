//! Core fuel/memory/depth-bounded Roc 0.1.0 HIR evaluator.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_hir::{HirModule, HirTypeModule, Int64Mode, ProjectConfig, ResolvedImport};
use roc_forge_script::{
    Authorized, BUILTIN_PURE_MODULES, CapabilityProfile, EvalBudget, HostRegistry, PROBE_EVAL_FN,
    PROBE_EVAL_PAR, PROBE_EVAL_ROP, ProbeEvent, ProbePhase, ProbeTrack, ScriptContext, ScriptError,
    ScriptPipeline, ScriptValue,
};
use roc_forge_syntax::ast::{BinaryOp, Block, Expr, Stmt, StringPart, UnaryOp};
use roc_forge_syntax::span::{Span, Spanned};

use crate::env::{ClosureVal, Env, Val};
use crate::pattern::match_pattern;
use crate::stdlib::{call_std_module, call_value_method};

/// Trait allowing multi-module Roc script imports to resolve sibling `.roc` files and
/// embedded pure-Roc platform shims (such as Roc `basic-cli`).
pub trait ModuleLoader: Sync {
    /// Loads source text for a local module import path (e.g. `"Domain/Utils"`).
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError>;

    /// Optionally loads an embedded package module (e.g. `package = "pf"`, `module = "File"`).
    /// Returning `None` falls through to `Val::HostModule`.
    fn load_package_source(&self, _package: &str, _module: &str) -> Option<String> {
        None
    }
}

/// Default no-op module loader (used for single-file / embedded scripts).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopModuleLoader;

impl ModuleLoader for NoopModuleLoader {
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError> {
        Err(ScriptError::UndefinedSymbol {
            name: format!("module `{import_path}` (no ModuleLoader configured)"),
        })
    }
}

/// Result of evaluating a script or function, including resource telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalOutcome {
    pub value: ScriptValue,
    pub steps_consumed: u64,
    pub approx_bytes_allocated: usize,
}

/// Single `expect` assertion outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectResult {
    pub index: usize,
    pub span: Span,
    pub passed: bool,
    pub detail: Option<String>,
}

/// Aggregated report for all `expect` assertions in a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectReport {
    pub module_name: String,
    pub results: Vec<ExpectResult>,
    pub steps_consumed: u64,
}

impl ExpectReport {
    pub fn passed_count(&self) -> usize {
        self.results.iter().filter(|r| r.passed).count()
    }

    pub fn failed_count(&self) -> usize {
        self.results.iter().filter(|r| !r.passed).count()
    }

    pub fn is_ok(&self) -> bool {
        self.results.iter().all(|r| r.passed)
    }
}

/// Internal non-local control flow signal for `return`, `break`, and `?` (`Try`).
enum Flow {
    Return(Val),
    Break,
    Err(ScriptError),
}

impl From<ScriptError> for Flow {
    fn from(e: ScriptError) -> Self {
        Self::Err(e)
    }
}

type FlowResult<T> = Result<T, Flow>;

/// Safe, fuel-metered, memory-capped Roc 0.1.0 HIR evaluator.
pub struct Evaluator<'a> {
    pub(crate) host: &'a HostRegistry,
    pub(crate) ctx: &'a ScriptContext,
    pub(crate) budget: EvalBudget,
    pub(crate) steps: u64,
    pub(crate) bytes_allocated: usize,
    pub(crate) call_depth: usize,
    pub(crate) module_loader: Option<&'a dyn ModuleLoader>,
    pub(crate) project_config: ProjectConfig,
}

impl<'a> Evaluator<'a> {
    /// Creates a new evaluator bound to a capability-scoped `HostRegistry`, `ScriptContext`, and `EvalBudget`.
    pub fn new(host: &'a HostRegistry, ctx: &'a ScriptContext, budget: EvalBudget) -> Self {
        Self {
            host,
            ctx,
            budget,
            steps: 0,
            bytes_allocated: 0,
            call_depth: 0,
            module_loader: None,
            project_config: ProjectConfig::default(),
        }
    }

    /// Attaches a `ModuleLoader` to resolve sibling `.roc` imports.
    #[must_use]
    pub fn with_module_loader(mut self, loader: &'a dyn ModuleLoader) -> Self {
        self.module_loader = Some(loader);
        self
    }

    /// Configures project settings (such as `HtmlEmitConfig` key attributes & hypermedia prefix).
    #[must_use]
    pub fn with_project_config(mut self, config: ProjectConfig) -> Self {
        self.project_config = config;
        self
    }

    /// Returns total fuel steps consumed so far.
    pub const fn steps_consumed(&self) -> u64 {
        self.steps
    }

    /// Returns approximate heap bytes allocated so far.
    pub const fn approx_bytes_allocated(&self) -> usize {
        self.bytes_allocated
    }

    /// Charges one execution step against `EvalBudget::max_steps`.
    pub fn charge_step(&mut self) -> Result<(), ScriptError> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.budget.max_steps {
            return Err(ScriptError::FuelExhausted {
                limit: self.budget.max_steps,
            });
        }
        Ok(())
    }

    /// Charges approximate allocated bytes against `EvalBudget::max_memory_bytes`.
    pub fn charge_bytes(&mut self, bytes: usize) -> Result<(), ScriptError> {
        let next = self.bytes_allocated.saturating_add(bytes);
        if next > self.budget.max_memory_bytes {
            return Err(ScriptError::MemoryLimitExceeded {
                limit_bytes: self.budget.max_memory_bytes,
                attempted_bytes: next,
            });
        }
        self.bytes_allocated = next;
        Ok(())
    }

    /// Loads an authorized `ScriptPipeline<Authorized>` into a live module `Env`.
    pub fn load_module(&mut self, pipeline: &ScriptPipeline<Authorized>) -> Result<Env, ScriptError> {
        self.load_hir(pipeline.hir(), pipeline.capability_profile())
    }

    /// Loads a lowered `HirModule` into an initialized `Env`.
    pub fn load_hir(
        &mut self,
        module: &HirModule,
        profile: &CapabilityProfile,
    ) -> Result<Env, ScriptError> {
        let mut env = Env::new();

        // 1. Seed pure built-in stdlib namespaces.
        for &std_mod in BUILTIN_PURE_MODULES {
            env.define(std_mod, Val::StdModule(Arc::from(std_mod)));
        }

        // 1b. Seed capability-permitted host modules already registered in `self.host`.
        // Fail-closed: under `CapabilityProfile::Pure`, `permits_host_module` is false for all
        // non-pure modules, so zero host capabilities leak into pure scripts.
        for host_mod in self.host.module_names() {
            if !BUILTIN_PURE_MODULES.contains(&host_mod) && profile.permits_host_module(host_mod) {
                env.define(host_mod, Val::HostModule(Arc::from(host_mod)));
            }
        }

        // 2. Wire resolved imports (host capability modules, stdlib, or sibling Roc modules).
        for imp in &module.imports {
            match imp {
                ResolvedImport::BuiltinRuntime { alias } => {
                    env.define(alias.clone(), Val::StdModule(Arc::from(alias.as_str())));
                }
                ResolvedImport::ExternJs { alias, .. } | ResolvedImport::ExternRust { alias, .. } => {
                    env.define(alias.clone(), Val::HostModule(Arc::from(alias.as_str())));
                }
                ResolvedImport::RocModule {
                    alias,
                    import_path,
                    package,
                    exposing,
                } => {
                    let clean_path = import_path
                        .trim_start_matches("./")
                        .trim_end_matches(".js");
                    let loaded_src = match package.as_deref() {
                        Some("host") => None,
                        Some(pkg) => self
                            .module_loader
                            .and_then(|loader| loader.load_package_source(pkg, clean_path)),
                        None => self
                            .module_loader
                            .and_then(|loader| loader.load_source(clean_path).ok()),
                    };
                    if let Some(dep_src) = loaded_src {
                        let dep_pipe = ScriptPipeline::from_source(alias.clone(), dep_src)
                            .verify(&self.project_config, Int64Mode::Number)?
                            .authorize(profile.clone())?;
                        let dep_env = self.load_module(&dep_pipe)?;
                        let mut dep_map = dep_env.root_bindings();
                        // Roc 0.1.0 type-module files (`Foo :: [].{ ... }` or `Spec := ... .{ ... }`)
                        // bind associated methods under `Val::TypeNs { methods }` — flatten them into
                        // the imported module namespace so `Module.fn_name(...)` resolves cleanly.
                        let type_ns_methods: Vec<(String, Val)> = dep_map
                            .values()
                            .filter_map(|v| match v {
                                Val::TypeNs { methods, .. } => Some(
                                    methods
                                        .iter()
                                        .map(|(k, mv)| (k.clone(), mv.clone()))
                                        .collect::<Vec<_>>(),
                                ),
                                _ => None,
                            })
                            .flatten()
                            .collect();
                        for (k, v) in type_ns_methods {
                            dep_map.entry(k).or_insert(v);
                        }
                        let dep_bindings = Arc::new(dep_map);
                        env.define(
                            alias.clone(),
                            Val::ModuleNs {
                                alias: Arc::from(alias.as_str()),
                                bindings: Arc::clone(&dep_bindings),
                            },
                        );
                        for exp in exposing {
                            if let Some(v) = dep_bindings.get(exp) {
                                env.define(exp.clone(), v.clone());
                            }
                        }
                    } else {
                        // Package capability import (`cli.Fs`, `ops.Term`, `host.Fs`) or registered host module.
                        env.define(alias.clone(), Val::HostModule(Arc::from(alias.as_str())));
                    }
                }
            }
        }

        // 3. Evaluate nominal `HirTypeModule` namespaces (`TypeName.{ ... }`).
        for tm in &module.type_modules {
            let type_ns = self.eval_type_module(tm, &env)?;
            env.define(tm.name.clone(), type_ns);
        }

        // 4. First pass: bind all top-level lambdas so mutual & direct recursion works.
        let mut globals_map = env.root_bindings();
        for binding in &module.bindings {
            if let Expr::Lambda { params, body } = &binding.value.node {
                let closure = Val::Closure(Arc::new(ClosureVal {
                    name: Some(binding.name.clone()),
                    params: params.clone(),
                    body: (**body).clone(),
                    captured: env.clone(),
                    module_env: None,
                }));
                globals_map.insert(binding.name.clone(), closure);
            }
        }

        // 5. Second pass: evaluate non-lambda top-level constants in declaration order.
        let provisional_globals = Arc::new(globals_map.clone());
        env.module_globals = Some(provisional_globals);
        for binding in &module.bindings {
            if !matches!(&binding.value.node, Expr::Lambda { .. }) {
                let val = self.eval_expr_top(&binding.value, &mut env)?;
                globals_map.insert(binding.name.clone(), val.clone());
                env.define(binding.name.clone(), val);
            }
        }

        // 6. Finalize shared `module_globals` with all constants, closures, and type-module
        // methods patched in so associated methods can call module-level helpers seamlessly.
        let final_globals = Arc::new(globals_map.clone());
        let mut patched_globals = BTreeMap::new();
        for (name, val) in globals_map {
            let patched = Self::patch_val_module_globals(val, &final_globals);
            patched_globals.insert(name, patched);
        }
        let shared = Arc::new(patched_globals);
        for (name, val) in shared.as_ref() {
            env.define(name.clone(), val.clone());
        }
        env.module_globals = Some(shared);

        Ok(env)
    }

    fn patch_val_module_globals(val: Val, final_globals: &Arc<BTreeMap<String, Val>>) -> Val {
        match val {
            Val::Closure(c) => {
                let mut next_env = c.captured.clone();
                next_env.module_globals = Some(Arc::clone(final_globals));
                Val::Closure(Arc::new(ClosureVal {
                    name: c.name.clone(),
                    params: c.params.clone(),
                    body: c.body.clone(),
                    captured: next_env,
                    module_env: Some(Arc::clone(final_globals)),
                }))
            }
            Val::TypeNs { type_name, methods } => {
                let patched_methods: BTreeMap<String, Val> = methods
                    .iter()
                    .map(|(k, v)| (k.clone(), Self::patch_val_module_globals(v.clone(), final_globals)))
                    .collect();
                Val::TypeNs {
                    type_name,
                    methods: Arc::new(patched_methods),
                }
            }
            other => other,
        }
    }

    fn eval_type_module(&mut self, tm: &HirTypeModule, parent_env: &Env) -> Result<Val, ScriptError> {
        let mut methods = BTreeMap::new();
        let mut local_env = parent_env.clone();
        for nested in &tm.nested_modules {
            let ns = self.eval_type_module(nested, &local_env)?;
            methods.insert(nested.name.clone(), ns.clone());
            local_env.define(nested.name.clone(), ns);
        }
        for binding in &tm.bindings {
            let val = self.eval_expr_top(&binding.value, &mut local_env)?;
            methods.insert(binding.name.clone(), val.clone());
            local_env.define(binding.name.clone(), val);
        }
        Ok(Val::TypeNs {
            type_name: Arc::from(tm.name.as_str()),
            methods: Arc::new(methods),
        })
    }

    /// Invokes a named top-level function in a loaded module `Env`.
    pub fn call_function(
        &mut self,
        env: &Env,
        func_name: &str,
        args: &[ScriptValue],
    ) -> Result<EvalOutcome, ScriptError> {
        let callee = env
            .get(func_name)
            .ok_or_else(|| ScriptError::UndefinedSymbol {
                name: func_name.to_owned(),
            })?;
        let val_args: Vec<Val> = args.iter().map(Val::from_script_value).collect();
        let res = self.apply_value(&callee, &val_args)?;
        Ok(EvalOutcome {
            value: res.to_script_value()?,
            steps_consumed: self.steps,
            approx_bytes_allocated: self.bytes_allocated,
        })
    }

    /// Evaluates every top-level `expect` block in an authorized module.
    pub fn run_expects(
        &mut self,
        pipeline: &ScriptPipeline<Authorized>,
    ) -> Result<ExpectReport, ScriptError> {
        let mut env = self.load_module(pipeline)?;
        let mut results = Vec::new();
        for (index, expr) in pipeline.hir().expects.iter().enumerate() {
            match self.eval_expr_top(expr, &mut env) {
                Ok(Val::Bool(true)) => results.push(ExpectResult {
                    index,
                    span: expr.span,
                    passed: true,
                    detail: None,
                }),
                Ok(other) => results.push(ExpectResult {
                    index,
                    span: expr.span,
                    passed: false,
                    detail: Some(format!("expected True, got {other}")),
                }),
                Err(err) => results.push(ExpectResult {
                    index,
                    span: expr.span,
                    passed: false,
                    detail: Some(err.to_string()),
                }),
            }
        }
        Ok(ExpectReport {
            module_name: pipeline.module_name().to_owned(),
            results,
            steps_consumed: self.steps,
        })
    }

    /// Evaluates a top-level expression (converting `Flow::Return` into a normal value).
    pub fn eval_expr_top(&mut self, expr: &Spanned<Expr>, env: &mut Env) -> Result<Val, ScriptError> {
        match self.eval_expr(expr, env) {
            Ok(v) | Err(Flow::Return(v)) => Ok(v),
            Err(Flow::Break) => Err(ScriptError::Syntax {
                file: "<eval>".to_owned(),
                message: "`break` used outside of a loop".to_owned(),
            }),
            Err(Flow::Err(e)) => Err(e),
        }
    }

    /// Calls a closure, tag constructor, or nominal wrapper with evaluated arguments.
    pub fn apply_value(&mut self, callee: &Val, args: &[Val]) -> Result<Val, ScriptError> {
        self.charge_step()?;
        match callee {
            Val::Closure(c) => {
                if args.len() != c.params.len() {
                    return Err(ScriptError::InvalidArity {
                        callee: c.name.clone().unwrap_or_else(|| "<lambda>".to_owned()),
                        expected: c.params.len(),
                        found: args.len(),
                    });
                }
                if self.call_depth >= self.budget.max_call_depth {
                    return Err(ScriptError::StackOverflow {
                        max_depth: self.budget.max_call_depth,
                    });
                }
                self.call_depth += 1;
                let mut call_env = c.captured.clone();
                if let Some(globals) = &c.module_env {
                    call_env.module_globals = Some(Arc::clone(globals));
                }
                call_env.push_scope();
                for (pat, arg) in c.params.iter().zip(args.iter()) {
                    let Some(bound) = match_pattern(pat, arg) else {
                        self.call_depth -= 1;
                        return Err(ScriptError::TypeMismatch {
                            expected: format!("{:?}", pat.node),
                            found: arg.to_string(),
                            context: format!(
                                "argument binding in `{}`",
                                c.name.as_deref().unwrap_or("<lambda>")
                            ),
                        });
                    };
                    for (k, v) in bound {
                        call_env.define(k, v);
                    }
                }
                let trace_fn = if let Some(obs) = &self.ctx.observer
                    && (obs.active_mask() & PROBE_EVAL_FN) != 0
                    && let Some(fn_name) = c.name.as_deref()
                    && obs.should_trace_fn(fn_name)
                {
                    let fn_span = self.ctx.effective_trace_ctx().child();
                    obs.emit(ProbeEvent::new(
                        "roc_eval",
                        "fn",
                        ProbePhase::Start,
                        fn_span,
                        fn_name,
                    ));
                    #[cfg(not(target_arch = "wasm32"))]
                    let started = std::time::Instant::now();
                    #[cfg(target_arch = "wasm32")]
                    let started = ();
                    Some((fn_name.to_owned(), fn_span, self.steps, started))
                } else {
                    None
                };
                let result = self.eval_expr_top(&c.body, &mut call_env);
                self.call_depth -= 1;
                if let Some((fn_name, fn_span, steps_before, started)) = trace_fn
                    && let Some(obs) = &self.ctx.observer
                {
                    #[cfg(not(target_arch = "wasm32"))]
                    let dur_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                    #[cfg(target_arch = "wasm32")]
                    let dur_ns = {
                        let _ = started;
                        0u64
                    };
                    let track = match &result {
                        Ok(Val::Tag { name, .. }) if name.as_ref() == "Err" => ProbeTrack::Err,
                        Ok(_) => ProbeTrack::Ok,
                        Err(_) => ProbeTrack::Err,
                    };
                    obs.emit(
                        ProbeEvent::new("roc_eval", "fn", ProbePhase::End, fn_span, fn_name)
                            .with_track(track)
                            .with_duration_ns(dur_ns)
                            .with_fuel(self.steps.saturating_sub(steps_before)),
                    );
                }
                result
            }
            Val::Tag { name, payload } if payload.is_empty() => {
                self.charge_bytes(32 + args.len() * 32)?;
                Ok(Val::Tag {
                    name: Arc::clone(name),
                    payload: Arc::from(args.to_vec()),
                })
            }
            Val::TypeNs { type_name, .. } => {
                let inner = match args {
                    [single] => single.clone(),
                    many => Val::tuple(many.to_vec()),
                };
                Ok(Val::Nominal {
                    type_name: Arc::clone(type_name),
                    inner: Box::new(inner),
                })
            }
            other => Err(ScriptError::TypeMismatch {
                expected: "callable function or tag constructor".to_owned(),
                found: other.type_name().to_owned(),
                context: "function call".to_owned(),
            }),
        }
    }

    fn eval_expr(&mut self, expr: &Spanned<Expr>, env: &mut Env) -> FlowResult<Val> {
        self.charge_step()?;
        match &expr.node {
            Expr::Int { raw, .. } => {
                let cleaned = raw.replace('_', "");
                let val = if let Some(hex) = cleaned.strip_prefix("0x").or_else(|| cleaned.strip_prefix("0X")) {
                    i64::from_str_radix(hex, 16)
                } else if let Some(bin) = cleaned.strip_prefix("0b").or_else(|| cleaned.strip_prefix("0B")) {
                    i64::from_str_radix(bin, 2)
                } else {
                    cleaned.parse::<i64>()
                }
                .map_err(|e| ScriptError::Syntax {
                    file: "<eval>".to_owned(),
                    message: format!("invalid integer literal `{raw}`: {e}"),
                })?;
                Ok(Val::I64(val))
            }
            Expr::Float { raw, .. } => {
                let cleaned = raw.replace('_', "");
                let val = cleaned.parse::<f64>().map_err(|e| ScriptError::Syntax {
                    file: "<eval>".to_owned(),
                    message: format!("invalid float literal `{raw}`: {e}"),
                })?;
                Ok(Val::F64(val))
            }
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::String(parts) => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        StringPart::Literal(s) => out.push_str(s),
                        StringPart::Interp(sub) => {
                            let val = self.eval_expr(sub, env)?;
                            out.push_str(&val.to_interp_string());
                        }
                    }
                }
                self.charge_bytes(out.len())?;
                Ok(Val::str(out))
            }
            Expr::Ident(name) | Expr::VarIdent(name) => {
                if name == "True" {
                    return Ok(Val::Bool(true));
                }
                if name == "False" {
                    return Ok(Val::Bool(false));
                }
                env.get(name).ok_or_else(|| {
                    Flow::Err(ScriptError::UndefinedSymbol { name: name.clone() })
                })
            }
            Expr::Tag(name) => {
                if name == "True" {
                    return Ok(Val::Bool(true));
                }
                if name == "False" {
                    return Ok(Val::Bool(false));
                }
                if let Some(ns @ (Val::TypeNs { .. } | Val::ModuleNs { .. } | Val::HostModule(_) | Val::StdModule(_))) =
                    env.get(name)
                {
                    return Ok(ns);
                }
                Ok(Val::tag(name.as_str(), Vec::new()))
            }
            Expr::Qualified { path, member } => Self::resolve_qualified(path, member, env),
            Expr::NominalWrap { path, inner } => {
                let type_name = path.last().map_or("Nominal", String::as_str);
                let inner_val = self.eval_expr(inner, env)?;
                Ok(Val::Nominal {
                    type_name: Arc::from(type_name),
                    inner: Box::new(inner_val),
                })
            }
            Expr::List(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item, env)?);
                }
                self.charge_bytes(vals.len() * 32)?;
                Ok(Val::list(vals))
            }
            Expr::Tuple(items) => {
                if items.is_empty() {
                    return Ok(Val::Unit);
                }
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item, env)?);
                }
                self.charge_bytes(vals.len() * 32)?;
                Ok(Val::tuple(vals))
            }
            Expr::Record { spread, fields } => {
                if spread.is_none() && fields.is_empty() {
                    return Ok(Val::Unit);
                }
                let mut map = if let Some(base_expr) = spread {
                    let base = self.eval_expr(base_expr, env)?;
                    match base {
                        Val::Record(m) => m.as_ref().clone(),
                        Val::Unit => BTreeMap::new(),
                        other => {
                            return Err(Flow::Err(ScriptError::TypeMismatch {
                                expected: "Record".to_owned(),
                                found: other.type_name().to_owned(),
                                context: "record spread update".to_owned(),
                            }));
                        }
                    }
                } else {
                    BTreeMap::new()
                };
                for field in fields {
                    let val = self.eval_expr(&field.value, env)?;
                    map.insert(Arc::from(field.name.as_str()), val);
                }
                self.charge_bytes(map.len() * 48)?;
                Ok(Val::record(map))
            }
            Expr::Lambda { params, body } => Ok(Val::Closure(Arc::new(ClosureVal {
                name: None,
                params: params.clone(),
                body: (**body).clone(),
                captured: env.clone(),
                module_env: env.module_globals.clone(),
            }))),
            Expr::Call { callee, args } => self.eval_call(callee, args, env),
            Expr::FieldAccess { target, field } => {
                let val = self.eval_expr(target, env)?;
                Self::eval_field_access(&val, field)
            }
            Expr::TupleIndex { target, index } => {
                let val = self.eval_expr(target, env)?;
                match val {
                    Val::Tuple(items) => items.get(*index).cloned().ok_or_else(|| {
                        Flow::Err(ScriptError::TypeMismatch {
                            expected: format!("tuple with at least {} elements", index + 1),
                            found: format!("tuple of len {}", items.len()),
                            context: format!("tuple index .{index}"),
                        })
                    }),
                    other => Err(Flow::Err(ScriptError::TypeMismatch {
                        expected: "Tuple".to_owned(),
                        found: other.type_name().to_owned(),
                        context: format!("tuple index .{index}"),
                    })),
                }
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => self.eval_method_call(receiver, method, args, env),
            Expr::Unary { op, expr: inner } => {
                let val = self.eval_expr(inner, env)?;
                match op {
                    UnaryOp::Not => Ok(Val::Bool(!val.as_bool("unary `!`")?)),
                    UnaryOp::Neg => match val {
                        Val::I64(n) => Ok(Val::I64(n.wrapping_neg())),
                        Val::F64(n) => Ok(Val::F64(-n)),
                        other => Err(Flow::Err(ScriptError::TypeMismatch {
                            expected: "Num".to_owned(),
                            found: other.type_name().to_owned(),
                            context: "unary `-`".to_owned(),
                        })),
                    },
                }
            }
            Expr::Binary { op, lhs, rhs } => self.eval_binary(*op, lhs, rhs, env),
            Expr::Try(inner) => {
                let val = self.eval_expr(inner, env)?;
                match val {
                    Val::Tag { name, payload } if name.as_ref() == "Ok" && payload.len() == 1 => {
                        Ok(payload[0].clone())
                    }
                    err @ Val::Tag { .. } => {
                        if let Some(obs) = &self.ctx.observer
                            && (obs.active_mask() & PROBE_EVAL_ROP) != 0
                        {
                            obs.emit(
                                ProbeEvent::new(
                                    "roc_eval",
                                    "rop_short_circuit",
                                    ProbePhase::Point,
                                    self.ctx.effective_trace_ctx(),
                                    "try_err",
                                )
                                .with_track(ProbeTrack::Err),
                            );
                        }
                        Err(Flow::Return(err))
                    }
                    other => Err(Flow::Err(ScriptError::TypeMismatch {
                        expected: "Try(Ok/Err)".to_owned(),
                        found: other.type_name().to_owned(),
                        context: "`?` try propagation".to_owned(),
                    })),
                }
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_val = self.eval_expr(cond, env)?.as_bool("if condition")?;
                if cond_val {
                    self.eval_expr(then_branch, env)
                } else if let Some(else_e) = else_branch {
                    self.eval_expr(else_e, env)
                } else {
                    Ok(Val::Unit)
                }
            }
            Expr::Match { scrutinee, arms } => {
                let target = self.eval_expr(scrutinee, env)?;
                for arm in arms {
                    if let Some(bound) = match_pattern(&arm.pattern, &target) {
                        env.push_scope();
                        for (k, v) in bound {
                            env.define(k, v);
                        }
                        let res = self.eval_expr(&arm.body, env);
                        env.pop_scope();
                        return res;
                    }
                }
                Err(Flow::Err(ScriptError::NonExhaustiveMatch {
                    scrutinee: target.to_string(),
                }))
            }
            Expr::Block(block) => self.eval_block(block, env),
            Expr::Return(inner) => {
                let val = self.eval_expr(inner, env)?;
                Err(Flow::Return(val))
            }
            Expr::Break => Err(Flow::Break),
        }
    }

    fn eval_block(&mut self, block: &Block, env: &mut Env) -> FlowResult<Val> {
        env.push_scope();
        let res = (|| -> FlowResult<Val> {
            for stmt in &block.stmts {
                self.charge_step()?;
                match &stmt.node {
                    Stmt::Let { pattern, value } => {
                        let val = self.eval_expr(value, env)?;
                        let Some(bound) = match_pattern(pattern, &val) else {
                            return Err(Flow::Err(ScriptError::TypeMismatch {
                                expected: format!("{:?}", pattern.node),
                                found: val.to_string(),
                                context: "let destructuring".to_owned(),
                            }));
                        };
                        for (k, v) in bound {
                            env.define(k, v);
                        }
                    }
                    Stmt::VarDecl { name, value } => {
                        let val = self.eval_expr(value, env)?;
                        env.define(name.clone(), val);
                    }
                    Stmt::VarAssign { name, value } => {
                        let val = self.eval_expr(value, env)?;
                        env.assign_var(name, val)?;
                    }
                    Stmt::For {
                        pattern,
                        iter,
                        body,
                    } => {
                        let items: Vec<Val> = match self.eval_expr(iter, env)? {
                            Val::List(xs) => xs.to_vec(),
                            Val::Bytes(bs) => bs.iter().map(|&b| Val::U64(u64::from(b))).collect(),
                            other => {
                                return Err(Flow::Err(ScriptError::TypeMismatch {
                                    expected: "List or Bytes".to_owned(),
                                    found: other.type_name().to_owned(),
                                    context: "for loop".to_owned(),
                                }));
                            }
                        };
                        for item in items {
                            self.charge_step()?;
                            env.push_scope();
                            if let Some(bound) = match_pattern(pattern, &item) {
                                for (k, v) in bound {
                                    env.define(k, v);
                                }
                            }
                            let body_res = self.eval_block(body, env);
                            env.pop_scope();
                            match body_res {
                                Ok(_) => {}
                                Err(Flow::Break) => break,
                                Err(other) => return Err(other),
                            }
                        }
                    }
                    Stmt::While { cond, body } => loop {
                        self.charge_step()?;
                        if !self.eval_expr(cond, env)?.as_bool("while condition")? {
                            break;
                        }
                        match self.eval_block(body, env) {
                            Ok(_) => {}
                            Err(Flow::Break) => break,
                            Err(other) => return Err(other),
                        }
                    },
                    Stmt::Break => return Err(Flow::Break),
                    Stmt::Return(expr) => {
                        let val = self.eval_expr(expr, env)?;
                        return Err(Flow::Return(val));
                    }
                    Stmt::Expr(expr) => {
                        let _ = self.eval_expr(expr, env)?;
                    }
                }
            }
            match &block.tail {
                Some(tail) => self.eval_expr(tail, env),
                None => Ok(Val::Unit),
            }
        })();
        env.pop_scope();
        res
    }

    fn eval_call(
        &mut self,
        callee: &Spanned<Expr>,
        args: &[Spanned<Expr>],
        env: &mut Env,
    ) -> FlowResult<Val> {
        let mut eval_args = Vec::with_capacity(args.len());
        for arg in args {
            eval_args.push(self.eval_expr(arg, env)?);
        }

        // Fast-path qualified calls: `Str.trim(x)`, `Fs.read_utf8!(p)`, `MyMod.helper(x)`.
        if let Expr::Qualified { path, member } = &callee.node {
            return self.call_qualified(path, member, &eval_args, env);
        }

        // Built-in unqualified Roc 0.1.0 functions (`echo!`, `dbg`, `inspect`, `crash`) when not shadowed.
        if let Expr::Ident(name) = &callee.node
            && env.get(name).is_none()
        {
            match name.as_str() {
                "echo!" => {
                    let msg = eval_args
                        .first()
                        .map_or_else(String::new, Val::to_interp_string);
                    let res = self.host.invoke(
                        self.ctx,
                        "Term",
                        "println",
                        &[ScriptValue::str(msg)],
                    )?;
                    return Ok(Val::from_script_value(&res));
                }
                "dbg" => {
                    let val = eval_args.into_iter().next().unwrap_or(Val::Unit);
                    let _ = self.host.invoke(
                        self.ctx,
                        "Term",
                        "eprintln",
                        &[ScriptValue::str(format!("[dbg] {val}"))],
                    );
                    return Ok(val);
                }
                "inspect" => {
                    let text = eval_args
                        .first()
                        .map_or_else(|| "()".to_owned(), ToString::to_string);
                    self.charge_bytes(text.len())?;
                    return Ok(Val::str(text));
                }
                "crash" => {
                    let msg = eval_args
                        .first()
                        .map_or_else(|| "roc crash".to_owned(), Val::to_interp_string);
                    return Err(Flow::Err(ScriptError::AssertionFailed { message: msg }));
                }
                _ => {}
            }
        }

        let callee_val = self.eval_expr(callee, env)?;
        Ok(self.apply_value(&callee_val, &eval_args)?)
    }

    fn eval_method_call(
        &mut self,
        receiver: &Spanned<Expr>,
        method: &str,
        args: &[Spanned<Expr>],
        env: &mut Env,
    ) -> FlowResult<Val> {
        let recv_val = self.eval_expr(receiver, env)?;
        let mut eval_args = Vec::with_capacity(args.len());
        for arg in args {
            eval_args.push(self.eval_expr(arg, env)?);
        }

        match &recv_val {
            Val::StdModule(mod_name) => {
                match call_std_module(self, mod_name.as_ref(), method, &eval_args) {
                    Ok(v) => Ok(v),
                    Err(ScriptError::UndefinedSymbol { .. }) if method.ends_with('!') => {
                        let mod_str = mod_name.clone();
                        self.call_host_module(mod_str.as_ref(), method, &eval_args)
                    }
                    Err(err) => Err(Flow::Err(err)),
                }
            }
            Val::HostModule(mod_name) => {
                let mod_str = mod_name.clone();
                self.call_host_module(mod_str.as_ref(), method, &eval_args)
            }
            Val::ModuleNs { bindings, .. } => {
                let target = bindings.get(method).ok_or_else(|| {
                    Flow::Err(ScriptError::UndefinedSymbol {
                        name: method.to_owned(),
                    })
                })?;
                Ok(self.apply_value(target, &eval_args)?)
            }
            Val::TypeNs {
                type_name, methods, ..
            } => {
                let target = methods.get(method).ok_or_else(|| {
                    Flow::Err(ScriptError::UndefinedSymbol {
                        name: format!("{type_name}.{method}"),
                    })
                })?;
                Ok(self.apply_value(target, &eval_args)?)
            }
            Val::Nominal { type_name, .. } => {
                if let Some(Val::TypeNs { methods, .. }) = env.get(type_name.as_ref())
                    && let Some(func) = methods.get(method)
                {
                    let mut full_args = Vec::with_capacity(eval_args.len() + 1);
                    full_args.push(recv_val.clone());
                    full_args.extend(eval_args);
                    return Ok(self.apply_value(func, &full_args)?);
                }
                Ok(call_value_method(self, &recv_val, method, &eval_args)?)
            }
            _ => Ok(call_value_method(self, &recv_val, method, &eval_args)?),
        }
    }

    fn resolve_qualified(path: &[String], member: &str, env: &Env) -> FlowResult<Val> {
        let head = path.first().map_or("", String::as_str);
        if let Some(ns) = env.get(head) {
            return Self::walk_namespace(ns, &path[1..], member);
        }
        if BUILTIN_PURE_MODULES.contains(&head) {
            return Ok(Val::StdModule(Arc::from(head)));
        }
        Err(Flow::Err(ScriptError::UndefinedSymbol {
            name: format!("{}.{member}", path.join(".")),
        }))
    }

    fn walk_namespace(mut current: Val, rest: &[String], member: &str) -> FlowResult<Val> {
        for seg in rest {
            current = Self::eval_field_access(&current, seg)?;
        }
        Self::eval_field_access(&current, member)
    }

    fn call_qualified(
        &mut self,
        path: &[String],
        member: &str,
        args: &[Val],
        env: &Env,
    ) -> FlowResult<Val> {
        let head = path.first().map_or("", String::as_str);
        if path.len() == 1 {
            if let Some(Val::HostModule(mod_name)) = env.get(head) {
                let mod_str = mod_name.clone();
                return self.call_host_module(mod_str.as_ref(), member, args);
            }
            if BUILTIN_PURE_MODULES.contains(&head) {
                match call_std_module(self, head, member, args) {
                    Ok(v) => return Ok(v),
                    Err(ScriptError::UndefinedSymbol { .. }) if member.ends_with('!') => {
                        return self.call_host_module(head, member, args);
                    }
                    Err(err) => return Err(Flow::Err(err)),
                }
            }
        }
        let target = Self::resolve_qualified(path, member, env)?;
        Ok(self.apply_value(&target, args)?)
    }

    /// Evaluates `func` across `items` in parallel using scoped OS threads while preserving
    /// exact input order and enforcing the parent evaluator's step & memory budgets.
    fn eval_par_items(&mut self, items: &[Val], func: &Val) -> FlowResult<Vec<Val>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if items.len() == 1 {
            self.charge_step()?;
            return Ok(vec![self.apply_value(func, &[items[0].clone()])?]);
        }

        let max_workers = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .clamp(1, 16)
            .min(items.len());
        let chunk_size = items.len().div_ceil(max_workers);
        let remaining_steps = self.budget.max_steps.saturating_sub(self.steps);
        let remaining_bytes = self
            .budget
            .max_memory_bytes
            .saturating_sub(self.bytes_allocated);
        let child_budget = EvalBudget {
            max_steps: remaining_steps,
            max_memory_bytes: remaining_bytes,
            ..self.budget
        };
        let host = self.host;
        let ctx = self.ctx;
        let parent_trace = ctx.effective_trace_ctx();
        let emit_par = (ctx.active_probe_mask() & PROBE_EVAL_PAR) != 0;
        let module_loader = self.module_loader;
        let project_config = self.project_config.clone();
        let base_depth = self.call_depth + 1;

        let chunk_results: Vec<FlowResult<(Vec<Val>, u64, usize)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = items
                .chunks(chunk_size)
                .enumerate()
                .map(|(shard_idx, chunk)| {
                    let cfg = project_config.clone();
                    let shard_span = parent_trace.child();
                    let shard_ctx = ctx.with_child_span(shard_span);
                    scope.spawn(move || {
                        let started = std::time::Instant::now();
                        if emit_par && let Some(obs) = &shard_ctx.observer {
                            obs.emit(
                                ProbeEvent::new(
                                    "roc_eval",
                                    "par_shard",
                                    ProbePhase::Start,
                                    shard_span,
                                    format!("par_shard_{shard_idx}"),
                                )
                                .with_attr("shard_idx", shard_idx.to_string())
                                .with_attr("items", chunk.len().to_string()),
                            );
                        }
                        let mut child = Evaluator {
                            host,
                            ctx: &shard_ctx,
                            budget: child_budget,
                            steps: 0,
                            bytes_allocated: 0,
                            call_depth: base_depth,
                            module_loader,
                            project_config: cfg,
                        };
                        let mut local_out = Vec::with_capacity(chunk.len());
                        for item in chunk {
                            child.charge_step()?;
                            match child.apply_value(func, std::slice::from_ref(item)) {
                                Ok(v) => local_out.push(v),
                                Err(e) => {
                                    if emit_par && let Some(obs) = &shard_ctx.observer {
                                        let dur_ns = u64::try_from(started.elapsed().as_nanos())
                                            .unwrap_or(u64::MAX);
                                        obs.emit(
                                            ProbeEvent::new(
                                                "roc_eval",
                                                "par_shard",
                                                ProbePhase::End,
                                                shard_span,
                                                format!("par_shard_{shard_idx}"),
                                            )
                                            .with_track(ProbeTrack::Err)
                                            .with_duration_ns(dur_ns)
                                            .with_fuel(child.steps)
                                            .with_attr("shard_idx", shard_idx.to_string())
                                            .with_attr("items", chunk.len().to_string()),
                                        );
                                    }
                                    return Err(e.into());
                                }
                            }
                        }
                        if emit_par && let Some(obs) = &shard_ctx.observer {
                            let dur_ns =
                                u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                            obs.emit(
                                ProbeEvent::new(
                                    "roc_eval",
                                    "par_shard",
                                    ProbePhase::End,
                                    shard_span,
                                    format!("par_shard_{shard_idx}"),
                                )
                                .with_track(ProbeTrack::Ok)
                                .with_duration_ns(dur_ns)
                                .with_fuel(child.steps)
                                .with_attr("shard_idx", shard_idx.to_string())
                                .with_attr("items", chunk.len().to_string()),
                            );
                        }
                        Ok((local_out, child.steps, child.bytes_allocated))
                    })
                })
                .collect();

            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(Flow::Err(ScriptError::HostError {
                            module: "Par".to_owned(),
                            function: "map".to_owned(),
                            message: "parallel worker thread panicked".to_owned(),
                        }))
                    })
                })
                .collect()
        });

        let mut out = Vec::with_capacity(items.len());
        for res in chunk_results {
            let (chunk_vals, child_steps, child_bytes) = res?;
            self.steps = self.steps.saturating_add(child_steps);
            self.bytes_allocated = self.bytes_allocated.saturating_add(child_bytes);
            if self.steps > self.budget.max_steps {
                return Err(Flow::Err(ScriptError::FuelExhausted {
                    limit: self.budget.max_steps,
                }));
            }
            if self.bytes_allocated > self.budget.max_memory_bytes {
                return Err(Flow::Err(ScriptError::MemoryLimitExceeded {
                    limit_bytes: self.budget.max_memory_bytes,
                    attempted_bytes: self.bytes_allocated,
                }));
            }
            out.extend(chunk_vals);
        }
        Ok(out)
    }

    /// Dispatches a call into a `HostModule`, supporting evaluator-native higher-order closure
    /// combinators (`Par.try_map!`, `Par.map!`, `Temp.with_dir!`, `Posix.with_exclusive_lock!`,
    /// `Supervisor.with_services!`, `Test.run_case!`) while delegating OS effects to `HostRegistry`.
    fn call_host_module(&mut self, module: &str, func: &str, args: &[Val]) -> FlowResult<Val> {
        let clean_fn = func.trim_end_matches('!');
        match (module, clean_fn) {
            ("Par", "try_map") if args.len() == 2 => {
                let items = args[0].as_list("Par.try_map")?.to_vec();
                let mapped = self.eval_par_items(&items, &args[1])?;
                let mut out = Vec::with_capacity(mapped.len());
                for val in mapped {
                    match val {
                        Val::Tag { name, payload } if name.as_ref() == "Ok" => {
                            out.push(payload.first().cloned().unwrap_or(Val::Unit));
                        }
                        err @ Val::Tag { .. } => return Ok(err),
                        other => out.push(other),
                    }
                }
                return Ok(Val::ok(Val::list(out)));
            }
            ("Par", "map") if args.len() == 2 => {
                let items = args[0].as_list("Par.map")?.to_vec();
                let out = self.eval_par_items(&items, &args[1])?;
                return Ok(Val::list(out));
            }
            ("Temp", "with_dir") if args.len() == 2 => {
                let prefix = args[0].to_script_value()?;
                let created = self.host.invoke(self.ctx, "Temp", "create_dir", &[prefix])?;
                let dir_sv = match created {
                    ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => {
                        payload.first().cloned().unwrap_or(ScriptValue::Unit)
                    }
                    other => return Ok(Val::from_script_value(&other)),
                };
                let body_res = self.apply_value(&args[1], &[Val::from_script_value(&dir_sv)]);
                let _ = self.host.invoke(self.ctx, "Temp", "remove_dir", &[dir_sv]);
                return Ok(body_res?);
            }
            ("Posix", "with_exclusive_lock") if args.len() == 2 => {
                let lock_path = args[0].to_script_value()?;
                let acquired =
                    self.host
                        .invoke(self.ctx, "Posix", "acquire_lock", &[lock_path])?;
                let handle_sv = match acquired {
                    ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => {
                        payload.first().cloned().unwrap_or(ScriptValue::Unit)
                    }
                    other => return Ok(Val::from_script_value(&other)),
                };
                let body_res = self.apply_value(&args[1], &[Val::Unit]);
                let _ = self
                    .host
                    .invoke(self.ctx, "Posix", "release_lock", &[handle_sv]);
                return Ok(body_res?);
            }
            ("Supervisor", "with_services") if args.len() == 2 => {
                let services_sv = args[0].to_script_value()?;
                let started =
                    self.host
                        .invoke(self.ctx, "Supervisor", "start_services", &[services_sv])?;
                let handle_sv = match started {
                    ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => {
                        payload.first().cloned().unwrap_or(ScriptValue::Unit)
                    }
                    other => return Ok(Val::from_script_value(&other)),
                };
                let body_res = self.apply_value(&args[1], &[Val::Unit]);
                let _ = self
                    .host
                    .invoke(self.ctx, "Supervisor", "stop_services", &[handle_sv]);
                return Ok(body_res?);
            }
            ("Test", "run_case") if args.len() == 4 => {
                let case_name_sv = args[0].to_script_value()?;
                let filter_sv = args[1].to_script_value()?;
                let summary_sv = args[3].to_script_value()?;
                let should_run = self.host.invoke(
                    self.ctx,
                    "Test",
                    "should_run_case",
                    &[case_name_sv.clone(), filter_sv],
                )?;
                if matches!(should_run, ScriptValue::Bool(false)) {
                    let updated = self
                        .host
                        .invoke(self.ctx, "Test", "record_skipped", &[summary_sv])?;
                    return Ok(Val::from_script_value(&updated));
                }
                let start_ms = self
                    .host
                    .invoke(self.ctx, "Term", "now_ms", &[])
                    .unwrap_or(ScriptValue::U64(0));
                let body_val = self.apply_value(&args[2], &[Val::Unit])?;
                let end_ms = self
                    .host
                    .invoke(self.ctx, "Term", "now_ms", &[])
                    .unwrap_or(ScriptValue::U64(0));
                let body_sv = body_val.to_script_value()?;
                let updated = self.host.invoke(
                    self.ctx,
                    "Test",
                    "record_case",
                    &[summary_sv, case_name_sv, start_ms, end_ms, body_sv],
                )?;
                return Ok(Val::from_script_value(&updated));
            }
            _ => {}
        }

        let sv_args = args
            .iter()
            .map(Val::to_script_value)
            .collect::<Result<Vec<_>, _>>()?;
        let res = self.host.invoke(self.ctx, module, func, &sv_args)?;
        Ok(Val::from_script_value(&res))
    }

    fn eval_field_access(target: &Val, field: &str) -> FlowResult<Val> {
        match target {
            Val::Record(map) => map.get(field).cloned().ok_or_else(|| {
                Flow::Err(ScriptError::UndefinedSymbol {
                    name: format!("record field `.{field}`"),
                })
            }),
            Val::ModuleNs { bindings, alias } => bindings.get(field).cloned().ok_or_else(|| {
                Flow::Err(ScriptError::UndefinedSymbol {
                    name: format!("{alias}.{field}"),
                })
            }),
            Val::TypeNs {
                type_name, methods, ..
            } => methods.get(field).cloned().ok_or_else(|| {
                Flow::Err(ScriptError::UndefinedSymbol {
                    name: format!("{type_name}.{field}"),
                })
            }),
            Val::Nominal { inner, .. } => Self::eval_field_access(inner, field),
            Val::StdModule(mod_name) => match (mod_name.as_ref(), field) {
                ("Bool", "true") => Ok(Val::Bool(true)),
                ("Bool", "false") => Ok(Val::Bool(false)),
                ("Html", "none") => Ok(Val::tag("HtmlFragment", vec![Val::list(Vec::new())])),
                ("Attr", "none") => Ok(Val::tag("AttrNone", Vec::new())),
                ("Sse", "noop") => Ok(Val::tag("SseNoop", Vec::new())),
                ("Ws", "noop") => Ok(Val::tag("WsNoop", Vec::new())),
                (m, f) => Err(Flow::Err(ScriptError::UndefinedSymbol {
                    name: format!("{m}.{f}"),
                })),
            },
            other => Err(Flow::Err(ScriptError::TypeMismatch {
                expected: "Record or Module".to_owned(),
                found: other.type_name().to_owned(),
                context: format!("field access `.{field}`"),
            })),
        }
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Spanned<Expr>,
        rhs: &Spanned<Expr>,
        env: &mut Env,
    ) -> FlowResult<Val> {
        // Short-circuit boolean operators first.
        match op {
            BinaryOp::And => {
                let l = self.eval_expr(lhs, env)?.as_bool("`and` lhs")?;
                return if l {
                    Ok(Val::Bool(self.eval_expr(rhs, env)?.as_bool("`and` rhs")?))
                } else {
                    Ok(Val::Bool(false))
                };
            }
            BinaryOp::Or => {
                let l = self.eval_expr(lhs, env)?.as_bool("`or` lhs")?;
                return if l {
                    Ok(Val::Bool(true))
                } else {
                    Ok(Val::Bool(self.eval_expr(rhs, env)?.as_bool("`or` rhs")?))
                };
            }
            _ => {}
        }

        let lv = self.eval_expr(lhs, env)?;
        let rv = self.eval_expr(rhs, env)?;

        match op {
            BinaryOp::Eq => Ok(Val::Bool(lv == rv)),
            BinaryOp::Neq => Ok(Val::Bool(lv != rv)),
            BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                let ord = compare_vals(&lv, &rv)?;
                let b = match op {
                    BinaryOp::Lt => ord.is_lt(),
                    BinaryOp::LtEq => ord.is_le(),
                    BinaryOp::Gt => ord.is_gt(),
                    BinaryOp::GtEq => ord.is_ge(),
                    _ => unreachable!(),
                };
                Ok(Val::Bool(b))
            }
            BinaryOp::Add => match (&lv, &rv) {
                (Val::Str(a), Val::Str(b)) => {
                    self.charge_bytes(a.len() + b.len())?;
                    Ok(Val::str(format!("{a}{b}")))
                }
                (Val::F64(_), _) | (_, Val::F64(_)) => {
                    Ok(Val::F64(lv.as_f64("+")? + rv.as_f64("+")?))
                }
                _ => Ok(Val::I64(lv.as_i64("+")?.wrapping_add(rv.as_i64("+")?))),
            },
            BinaryOp::Sub => {
                if matches!((&lv, &rv), (Val::F64(_), _) | (_, Val::F64(_))) {
                    Ok(Val::F64(lv.as_f64("-")? - rv.as_f64("-")?))
                } else {
                    Ok(Val::I64(lv.as_i64("-")?.wrapping_sub(rv.as_i64("-")?)))
                }
            }
            BinaryOp::Mul => {
                if matches!((&lv, &rv), (Val::F64(_), _) | (_, Val::F64(_))) {
                    Ok(Val::F64(lv.as_f64("*")? * rv.as_f64("*")?))
                } else {
                    Ok(Val::I64(lv.as_i64("*")?.wrapping_mul(rv.as_i64("*")?)))
                }
            }
            BinaryOp::Div => {
                let r = rv.as_f64("/")?;
                if r == 0.0 {
                    return Err(Flow::Err(ScriptError::DivisionByZero));
                }
                Ok(Val::F64(lv.as_f64("/")? / r))
            }
            BinaryOp::IntDiv => {
                let r = rv.as_i64("//")?;
                if r == 0 {
                    return Err(Flow::Err(ScriptError::DivisionByZero));
                }
                Ok(Val::I64(lv.as_i64("//")?.wrapping_div(r)))
            }
            BinaryOp::Rem => {
                let r = rv.as_i64("%")?;
                if r == 0 {
                    return Err(Flow::Err(ScriptError::DivisionByZero));
                }
                Ok(Val::I64(lv.as_i64("%")?.wrapping_rem(r)))
            }
            BinaryOp::And | BinaryOp::Or => unreachable!(),
        }
    }
}

fn compare_vals(lv: &Val, rv: &Val) -> Result<std::cmp::Ordering, ScriptError> {
    match (lv, rv) {
        (Val::I64(a), Val::I64(b)) => Ok(a.cmp(b)),
        (Val::U64(a), Val::U64(b)) => Ok(a.cmp(b)),
        (Val::I64(a), Val::U64(b)) => Ok(i128::from(*a).cmp(&i128::from(*b))),
        (Val::U64(a), Val::I64(b)) => Ok(i128::from(*a).cmp(&i128::from(*b))),
        (Val::Str(a), Val::Str(b)) => Ok(a.cmp(b)),
        (Val::Bool(a), Val::Bool(b)) => Ok(a.cmp(b)),
        (Val::F64(_), _) | (_, Val::F64(_)) => {
            let a = lv.as_f64("comparison")?;
            let b = rv.as_f64("comparison")?;
            a.partial_cmp(&b).ok_or_else(|| ScriptError::TypeMismatch {
                expected: "non-NaN float".to_owned(),
                found: "NaN".to_owned(),
                context: "float comparison".to_owned(),
            })
        }
        _ => Err(ScriptError::TypeMismatch {
            expected: "comparable values of matching type".to_owned(),
            found: format!("{} and {}", lv.type_name(), rv.type_name()),
            context: "ordering comparison".to_owned(),
        }),
    }
}

/// Convenience helper: evaluates a standalone pure Roc expression string (e.g. a workflow predicate).
pub fn eval_expression(
    expr_src: &str,
    bindings: &BTreeMap<String, ScriptValue>,
    budget: EvalBudget,
) -> Result<EvalOutcome, ScriptError> {
    let wrapped = if bindings.is_empty() {
        format!("module [__eval]\n\n__eval = |_| {expr_src}\n")
    } else {
        let params: Vec<&str> = bindings.keys().map(String::as_str).collect();
        format!(
            "module [__eval]\n\n__eval = |{}| {expr_src}\n",
            params.join(", ")
        )
    };
    let pipeline = ScriptPipeline::from_source("Expr", wrapped)
        .verify(&ProjectConfig::default(), Int64Mode::Number)?
        .authorize(CapabilityProfile::Pure)?;
    let host = HostRegistry::empty();
    let ctx = ScriptContext::default();
    let mut eval = Evaluator::new(&host, &ctx, budget);
    let env = eval.load_module(&pipeline)?;
    let args: Vec<ScriptValue> = if bindings.is_empty() {
        vec![ScriptValue::Unit]
    } else {
        bindings.values().cloned().collect()
    };
    eval.call_function(&env, "__eval", &args)
}

/// Outcome of evaluating a Roc Flow/Procedure entrypoint (supporting both plain values and `Flow` DAG builders).
#[derive(Debug, Clone)]
pub struct FlowEvalOutcome {
    pub value: ScriptValue,
    pub mode: &'static str,
    pub mermaid: Option<String>,
    pub steps_consumed: u64,
    pub approx_bytes_allocated: usize,
}

/// Evaluates a Roc entrypoint and, when it produces a `Val::Flow`, validates its DAG, renders
/// Mermaid, and optionally executes `Flow.run(flow, flow_input)` if `flow_input` is supplied.
#[allow(clippy::too_many_arguments)]
pub fn eval_module_flow_or_procedure(
    module_name: &str,
    source: &str,
    func_name: &str,
    args: &[ScriptValue],
    flow_input: Option<&ScriptValue>,
    profile: CapabilityProfile,
    host: &HostRegistry,
    ctx: &ScriptContext,
    budget: EvalBudget,
) -> Result<FlowEvalOutcome, ScriptError> {
    let pipeline = ScriptPipeline::from_source(module_name, source)
        .verify(&ProjectConfig::default(), Int64Mode::Number)?
        .authorize(profile)?;
    let mut eval = Evaluator::new(host, ctx, budget);
    let env = eval.load_module(&pipeline)?;
    let callee = env
        .get(func_name)
        .ok_or_else(|| ScriptError::UndefinedSymbol {
            name: func_name.to_owned(),
        })?;
    let val_args: Vec<Val> = args.iter().map(Val::from_script_value).collect();
    let raw_res = if matches!(callee, Val::Closure(_)) {
        eval.apply_value(&callee, &val_args)?
    } else {
        callee
    };

    // Unwrap `Val::Flow` (or `Ok(Val::Flow)`).
    let flow_opt = match &raw_res {
        Val::Flow(f) => Some(Arc::clone(f)),
        Val::Tag { name, payload } if name.as_ref() == "Ok" => match payload.first() {
            Some(Val::Flow(f)) => Some(Arc::clone(f)),
            _ => None,
        },
        _ => None,
    };

    if let Some(flow) = flow_opt {
        let mermaid = flow.to_mermaid().ok();
        if let Some(inp) = flow_input {
            let inp_val = Val::from_script_value(inp);
            let run_val = crate::flow::call_flow(&mut eval, "run", &[Val::Flow(flow), inp_val])?;
            return Ok(FlowEvalOutcome {
                value: run_val.to_script_value()?,
                mode: "flow_run",
                mermaid,
                steps_consumed: eval.steps,
                approx_bytes_allocated: eval.bytes_allocated,
            });
        }
        return Ok(FlowEvalOutcome {
            value: raw_res.to_script_value()?,
            mode: "flow_dag",
            mermaid,
            steps_consumed: eval.steps,
            approx_bytes_allocated: eval.bytes_allocated,
        });
    }

    Ok(FlowEvalOutcome {
        value: raw_res.to_script_value()?,
        mode: "procedure",
        mermaid: None,
        steps_consumed: eval.steps,
        approx_bytes_allocated: eval.bytes_allocated,
    })
}

/// Convenience helper: parses, verifies, authorizes, and calls a single function in a Roc module.
#[allow(clippy::too_many_arguments)]
pub fn eval_module_function(
    module_name: &str,
    source: &str,
    func_name: &str,
    args: &[ScriptValue],
    profile: CapabilityProfile,
    host: &HostRegistry,
    ctx: &ScriptContext,
    budget: EvalBudget,
) -> Result<EvalOutcome, ScriptError> {
    let pipeline = ScriptPipeline::from_source(module_name, source)
        .verify(&ProjectConfig::default(), Int64Mode::Number)?
        .authorize(profile)?;
    let mut eval = Evaluator::new(host, ctx, budget);
    let env = eval.load_module(&pipeline)?;
    eval.call_function(&env, func_name, args)
}

/// Convenience helper: runs a Roc CLI script's `main!` (or `main`) entrypoint with `argv`.
pub fn run_script_main(
    module_name: &str,
    source: &str,
    profile: CapabilityProfile,
    host: &HostRegistry,
    ctx: &ScriptContext,
    budget: EvalBudget,
    loader: Option<&dyn ModuleLoader>,
) -> Result<EvalOutcome, ScriptError> {
    let pipeline = ScriptPipeline::from_source(module_name, source)
        .verify(&ProjectConfig::default(), Int64Mode::Number)?
        .authorize(profile)?;
    let mut eval = Evaluator::new(host, ctx, budget);
    if let Some(l) = loader {
        eval = eval.with_module_loader(l);
    }
    let env = eval.load_module(&pipeline)?;
    let entry = if env.get("main!").is_some() {
        "main!"
    } else if env.get("main").is_some() {
        "main"
    } else {
        return Err(ScriptError::UndefinedSymbol {
            name: "main! or main".to_owned(),
        });
    };
    let argv_val = ScriptValue::list(ctx.argv.iter().map(|s| ScriptValue::str(s.as_str())).collect());
    eval.call_function(&env, entry, &[argv_val])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_recursion_closures_records_tags_loops_and_stdlib() {
        let src = r#"
module [run_demo]

fact = |n|
    if n <= 1 {
        1
    } else {
        n * fact(n - 1)
    }

classify = |x|
    match x {
        Ok(v) => if v >= 100 { High(v) } else { Low(v) }
        Err(msg) => Failed(msg)
    }

run_demo = |nums| {
    var $total = 0
    for n in nums {
        $total = $total + n
    }
    doubled = List.map(nums, |x| x * 2)
    f5 = fact(5)
    tag = classify(Ok(f5))
    { sum: $total, doubled: doubled, fact5: f5, tag: tag }
}

expect fact(5) == 120
expect List.sum([1, 2, 3, 4]) == 10
expect Str.join_with(["a", "b", "c"], "-") == "a-b-c"
"#;
        let pipeline = ScriptPipeline::from_source("Demo", src)
            .verify(&ProjectConfig::default(), Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::Pure)
            .expect("authorize");

        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, EvalBudget::pure_default());
        let report = eval.run_expects(&pipeline).expect("expects run");
        assert!(report.is_ok(), "{report:?}");
        assert_eq!(report.passed_count(), 3);

        let out = eval_module_function(
            "Demo",
            src,
            "run_demo",
            &[ScriptValue::list(vec![
                ScriptValue::I64(1),
                ScriptValue::I64(2),
                ScriptValue::I64(3),
            ])],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget::pure_default(),
        )
        .expect("run_demo");
        let rec = out.value.as_record().expect("record");
        assert_eq!(rec.get("sum"), Some(&ScriptValue::I64(6)));
        assert_eq!(rec.get("fact5"), Some(&ScriptValue::I64(120)));
        assert_eq!(
            rec.get("tag"),
            Some(&ScriptValue::tag("High", vec![ScriptValue::I64(120)]))
        );
    }

    #[test]
    fn enforces_fuel_memory_and_stack_depth_sandboxing() {
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();

        // 1. Infinite loop -> FuelExhausted
        let loop_src = r"
module [spin]
spin = |_| {
    var $i = 0
    while True {
        $i = $i + 1
    }
    $i
}
";
        let err = eval_module_function(
            "Spin",
            loop_src,
            "spin",
            &[ScriptValue::Unit],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget {
                max_steps: 500,
                ..EvalBudget::pure_default()
            },
        )
        .expect_err("infinite loop must trap on fuel");
        assert_eq!(err.code(), "ERR_SCRIPT_FUEL_EXHAUSTED");

        // 2. Deep recursion -> StackOverflow
        let rec_src = r"
module [deep]
deep = |n| deep(n + 1)
";
        let err = eval_module_function(
            "Deep",
            rec_src,
            "deep",
            &[ScriptValue::I64(0)],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget {
                max_call_depth: 16,
                ..EvalBudget::pure_default()
            },
        )
        .expect_err("deep recursion must trap on stack depth");
        assert_eq!(err.code(), "ERR_SCRIPT_STACK_OVERFLOW");

        // 3. Memory bomb -> MemoryLimitExceeded
        let mem_src = r#"
module [bomb]
bomb = |_| List.repeat("0123456789abcdef", 100000)
"#;
        let err = eval_module_function(
            "Bomb",
            mem_src,
            "bomb",
            &[ScriptValue::Unit],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget {
                max_memory_bytes: 4096,
                ..EvalBudget::pure_default()
            },
        )
        .expect_err("memory bomb must trap");
        assert_eq!(err.code(), "ERR_SCRIPT_MEMORY_LIMIT");
    }

    #[test]
    fn shebang_cli_script_runs_with_capability_bound_host() {
        let src = r#"#!/usr/bin/env -S roc-forge run
app [main!] { cli: platform "roc-cli-std" }
import cli.Term

main! = |argv| {
    msg = Str.join_with(argv, " ")
    _ = Term.println!(msg)
    Ok(msg)
}
"#;
        let printed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&printed);
        let mut host = HostRegistry::empty();
        host.register("Term", "println", move |_ctx, args| {
            let s = args
                .first()
                .map(ScriptValue::to_interp_string)
                .unwrap_or_default();
            sink.lock().expect("lock").push(s);
            Ok(ScriptValue::Unit)
        });
        let ctx = ScriptContext {
            argv: vec!["hello".to_owned(), "roc".to_owned()],
            ..ScriptContext::default()
        };
        let out = run_script_main(
            "ShebangDemo",
            src,
            CapabilityProfile::allow_list(["Term"]),
            &host,
            &ctx,
            EvalBudget::cli_default(),
            None,
        )
        .expect("shebang script succeeds");
        assert_eq!(out.value, ScriptValue::ok(ScriptValue::str("hello roc")));
        assert_eq!(printed.lock().expect("lock").as_slice(), &["hello roc"]);
    }

    #[test]
    fn evaluates_workflow_predicate_expression() {
        let mut bindings = BTreeMap::new();
        bindings.insert("risk_score".to_owned(), ScriptValue::I64(82));
        bindings.insert("tier".to_owned(), ScriptValue::str("confidential"));
        let res = eval_expression(
            "risk_score >= 80 and tier == \"confidential\"",
            &bindings,
            EvalBudget::pure_default(),
        )
        .expect("predicate evaluates");
        assert_eq!(res.value, ScriptValue::Bool(true));
    }

    #[test]
    fn roc_tutorial_echo_builtin_runs_with_host_and_denies_pure_sandbox() {
        let src = r#"
app [main!] { pf: platform "std" }

main! = |_args| {
    echo!("Hi there, from inside a Roc app. 🎉\n")
    Ok({})
}
"#;
        let printed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&printed);
        let mut host = HostRegistry::empty();
        host.register("Term", "println", move |_ctx, args| {
            let s = args
                .first()
                .map(ScriptValue::to_interp_string)
                .unwrap_or_default();
            sink.lock().expect("lock").push(s);
            Ok(ScriptValue::Unit)
        });
        let out = run_script_main(
            "main",
            src,
            CapabilityProfile::Unrestricted,
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
            None,
        )
        .expect("tutorial echo! succeeds");
        assert!(matches!(out.value, ScriptValue::Tag { ref name, .. } if name.as_ref() == "Ok"));
        assert_eq!(
            printed.lock().expect("lock").as_slice(),
            &["Hi there, from inside a Roc app. 🎉\n"]
        );

        // Pure sandbox with empty host MUST still deny `echo!`.
        let err = run_script_main(
            "main",
            src,
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::pure_default(),
            None,
        )
        .expect_err("pure sandbox must deny echo!");
        assert_eq!(err.code(), "ERR_SCRIPT_CAPABILITY_DENIED");
    }

    #[test]
    fn par_map_runs_concurrently_across_os_threads_and_preserves_order() {
        let workers = std::thread::available_parallelism()
            .map_or(2, usize::from)
            .clamp(1, 4);
        let barrier = Arc::new(std::sync::Barrier::new(workers));
        let mut host = HostRegistry::empty();
        let b = Arc::clone(&barrier);
        host.register("Sync", "meet", move |_ctx, args| {
            b.wait();
            Ok(args.first().cloned().unwrap_or(ScriptValue::Unit))
        });

        let items: String = (1..=workers)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let src = format!(
            "app [main!] {{ pf: platform \"std\" }}\nimport pf.Par\nimport pf.Sync\n\nmain! = |_args| Par.map!([{items}], |x| Sync.meet!(x) * 10)\n"
        );
        let out = run_script_main(
            "par_test",
            &src,
            CapabilityProfile::Unrestricted,
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
            None,
        )
        .expect("par_map runs concurrently");
        let expected: Vec<ScriptValue> = (1..=workers)
            .map(|n| ScriptValue::I64(i64::try_from(n * 10).expect("i64")))
            .collect();
        assert_eq!(out.value, ScriptValue::list(expected));
    }
}
