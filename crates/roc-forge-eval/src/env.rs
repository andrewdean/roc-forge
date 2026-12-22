//! Runtime values (extending `ScriptValue` with closures & module namespaces) and lexical environments.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use roc_forge_hir::HirModule;
use roc_forge_syntax::ast::{Expr, Pattern};
use roc_forge_syntax::span::Spanned;
use roc_forge_script::{ScriptError, ScriptValue};

/// Internal evaluator value (superset of `ScriptValue` adding lexical closures and module handles).
#[derive(Debug, Clone)]
pub enum Val {
    Unit,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(Arc<str>),
    Bytes(Arc<[u8]>),
    List(Arc<[Val]>),
    Tuple(Arc<[Val]>),
    Record(Arc<BTreeMap<Arc<str>, Val>>),
    Dict(Arc<BTreeMap<String, (Val, Val)>>),
    Tag {
        name: Arc<str>,
        payload: Arc<[Val]>,
    },
    Nominal {
        type_name: Arc<str>,
        inner: Box<Val>,
    },
    Closure(Arc<ClosureVal>),
    ModuleNs {
        alias: Arc<str>,
        bindings: Arc<BTreeMap<String, Val>>,
    },
    HostModule(Arc<str>),
    StdModule(Arc<str>),
    /// Partially referenced nominal type constructor (`MyType` used for `MyType.wrap(...)` or method calls).
    TypeNs {
        type_name: Arc<str>,
        methods: Arc<BTreeMap<String, Val>>,
    },
    /// First-class immutable Directed Acyclic Graph (DAG) workflow builder (`Flow.*`).
    Flow(Arc<crate::flow::RocFlowGraph>),
}

#[derive(Debug, Clone)]
pub struct ClosureVal {
    pub name: Option<String>,
    pub params: Vec<Spanned<Pattern>>,
    pub body: Spanned<Expr>,
    pub captured: Env,
    /// Reference to the defining module so top-level recursive calls resolve cleanly.
    pub module_env: Option<Arc<BTreeMap<String, Val>>>,
}

impl PartialEq for Val {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Unit, Self::Unit) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::I64(a), Self::I64(b)) => a == b,
            (Self::U64(a), Self::U64(b)) => a == b,
            (Self::I64(a), Self::U64(b)) => u64::try_from(*a).is_ok_and(|x| x == *b),
            (Self::U64(a), Self::I64(b)) => u64::try_from(*b).is_ok_and(|x| *a == x),
            (Self::F64(a), Self::F64(b)) => a == b,
            #[allow(clippy::cast_precision_loss)]
            (Self::F64(a), Self::I64(b)) => *a == (*b as f64),
            #[allow(clippy::cast_precision_loss)]
            (Self::I64(a), Self::F64(b)) => (*a as f64) == *b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            (Self::List(a), Self::List(b)) | (Self::Tuple(a), Self::Tuple(b)) => a == b,
            (Self::Record(a), Self::Record(b)) => a == b,
            (Self::Dict(a), Self::Dict(b)) => a == b,
            (
                Self::Tag {
                    name: n1,
                    payload: p1,
                },
                Self::Tag {
                    name: n2,
                    payload: p2,
                },
            ) => n1 == n2 && p1 == p2,
            (
                Self::Nominal {
                    type_name: t1,
                    inner: i1,
                },
                Self::Nominal {
                    type_name: t2,
                    inner: i2,
                },
            ) => t1 == t2 && i1 == i2,
            _ => false,
        }
    }
}

impl Val {
    pub fn str(s: impl Into<Arc<str>>) -> Self {
        Self::Str(s.into())
    }

    pub fn list(items: Vec<Self>) -> Self {
        Self::List(items.into())
    }

    pub fn tuple(items: Vec<Self>) -> Self {
        Self::Tuple(items.into())
    }

    pub fn record(fields: BTreeMap<Arc<str>, Self>) -> Self {
        Self::Record(Arc::new(fields))
    }

    pub fn tag(name: impl Into<Arc<str>>, payload: Vec<Self>) -> Self {
        Self::Tag {
            name: name.into(),
            payload: payload.into(),
        }
    }

    pub fn ok(v: Self) -> Self {
        Self::tag("Ok", vec![v])
    }

    pub fn err(v: Self) -> Self {
        Self::tag("Err", vec![v])
    }

    pub fn some(v: Self) -> Self {
        Self::tag("Some", vec![v])
    }

    pub fn none() -> Self {
        Self::tag("None", Vec::new())
    }

    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Unit => "{}",
            Self::Bool(_) => "Bool",
            Self::I64(_) => "I64",
            Self::U64(_) => "U64",
            Self::F64(_) => "F64",
            Self::Str(_) => "Str",
            Self::Bytes(_) => "Bytes",
            Self::List(_) => "List",
            Self::Tuple(_) => "Tuple",
            Self::Record(_) => "Record",
            Self::Dict(_) => "Dict",
            Self::Tag { .. } => "Tag",
            Self::Nominal { .. } => "Nominal",
            Self::Closure(_) => "Fn",
            Self::ModuleNs { .. } | Self::HostModule(_) | Self::StdModule(_) => "Module",
            Self::TypeNs { .. } => "Type",
            Self::Flow(_) => "Flow",
        }
    }

    pub fn as_bool(&self, ctx: &str) -> Result<bool, ScriptError> {
        match self {
            Self::Bool(b) => Ok(*b),
            other => Err(ScriptError::TypeMismatch {
                expected: "Bool".to_owned(),
                found: other.type_name().to_owned(),
                context: ctx.to_owned(),
            }),
        }
    }

    pub fn as_i64(&self, ctx: &str) -> Result<i64, ScriptError> {
        match self {
            Self::I64(n) => Ok(*n),
            Self::U64(n) => i64::try_from(*n).map_err(|_| ScriptError::TypeMismatch {
                expected: "I64".to_owned(),
                found: "U64(overflow)".to_owned(),
                context: ctx.to_owned(),
            }),
            other => Err(ScriptError::TypeMismatch {
                expected: "I64".to_owned(),
                found: other.type_name().to_owned(),
                context: ctx.to_owned(),
            }),
        }
    }

    #[allow(clippy::cast_precision_loss)]
    pub fn as_f64(&self, ctx: &str) -> Result<f64, ScriptError> {
        match self {
            Self::F64(n) => Ok(*n),
            Self::I64(n) => Ok(*n as f64),
            Self::U64(n) => Ok(*n as f64),
            other => Err(ScriptError::TypeMismatch {
                expected: "F64".to_owned(),
                found: other.type_name().to_owned(),
                context: ctx.to_owned(),
            }),
        }
    }

    pub fn as_str(&self, ctx: &str) -> Result<&str, ScriptError> {
        match self {
            Self::Str(s) => Ok(s.as_ref()),
            other => Err(ScriptError::TypeMismatch {
                expected: "Str".to_owned(),
                found: other.type_name().to_owned(),
                context: ctx.to_owned(),
            }),
        }
    }

    pub fn as_list(&self, ctx: &str) -> Result<&[Self], ScriptError> {
        match self {
            Self::List(items) => Ok(items.as_ref()),
            other => Err(ScriptError::TypeMismatch {
                expected: "List".to_owned(),
                found: other.type_name().to_owned(),
                context: ctx.to_owned(),
            }),
        }
    }

    /// Canonical string key used for `Dict` storage and string interpolation.
    pub fn to_interp_string(&self) -> String {
        match self {
            Self::Str(s) => s.to_string(),
            other => other.to_string(),
        }
    }

    /// Approximate heap allocation footprint in bytes for cooperative memory accounting.
    pub fn approx_bytes(&self) -> usize {
        const BASE: usize = 32;
        match self {
            Self::Unit
            | Self::Bool(_)
            | Self::I64(_)
            | Self::U64(_)
            | Self::F64(_)
            | Self::Closure(_)
            | Self::ModuleNs { .. }
            | Self::HostModule(_)
            | Self::StdModule(_)
            | Self::TypeNs { .. }
            | Self::Flow(_) => BASE,
            Self::Str(s) => BASE + s.len(),
            Self::Bytes(b) => BASE + b.len(),
            Self::List(xs) | Self::Tuple(xs) => BASE + xs.len() * BASE,
            Self::Record(m) => BASE + m.len() * (BASE + 16),
            Self::Dict(m) => BASE + m.len() * (BASE + 32),
            Self::Tag { name, payload } => BASE + name.len() + payload.len() * BASE,
            Self::Nominal { type_name, .. } => BASE + type_name.len(),
        }
    }

    /// Converts from a boundary `ScriptValue` into an evaluator `Val`.
    pub fn from_script_value(v: &ScriptValue) -> Self {
        match v {
            ScriptValue::Unit => Self::Unit,
            ScriptValue::Bool(b) => Self::Bool(*b),
            ScriptValue::I64(n) => Self::I64(*n),
            ScriptValue::U64(n) => Self::U64(*n),
            ScriptValue::F64(n) => Self::F64(*n),
            ScriptValue::Str(s) => Self::Str(Arc::clone(s)),
            ScriptValue::Bytes(b) => Self::Bytes(Arc::clone(b)),
            ScriptValue::List(xs) => {
                Self::list(xs.iter().map(Self::from_script_value).collect())
            }
            ScriptValue::Tuple(xs) => {
                Self::tuple(xs.iter().map(Self::from_script_value).collect())
            }
            ScriptValue::Record(map) => {
                let mut out = BTreeMap::new();
                for (k, val) in map.as_ref() {
                    out.insert(Arc::clone(k), Self::from_script_value(val));
                }
                Self::record(out)
            }
            ScriptValue::Tag { name, payload } => Self::Tag {
                name: Arc::clone(name),
                payload: payload.iter().map(Self::from_script_value).collect(),
            },
            ScriptValue::Nominal { type_name, inner } => Self::Nominal {
                type_name: Arc::clone(type_name),
                inner: Box::new(Self::from_script_value(inner)),
            },
        }
    }

    /// Converts an evaluator `Val` back to a boundary `ScriptValue`.
    pub fn to_script_value(&self) -> Result<ScriptValue, ScriptError> {
        match self {
            Self::Unit => Ok(ScriptValue::Unit),
            Self::Bool(b) => Ok(ScriptValue::Bool(*b)),
            Self::I64(n) => Ok(ScriptValue::I64(*n)),
            Self::U64(n) => Ok(ScriptValue::U64(*n)),
            Self::F64(n) => Ok(ScriptValue::F64(*n)),
            Self::Str(s) => Ok(ScriptValue::Str(Arc::clone(s))),
            Self::Bytes(b) => Ok(ScriptValue::Bytes(Arc::clone(b))),
            Self::List(xs) => {
                let mut out = Vec::with_capacity(xs.len());
                for x in xs.as_ref() {
                    out.push(x.to_script_value()?);
                }
                Ok(ScriptValue::list(out))
            }
            Self::Tuple(xs) => {
                let mut out = Vec::with_capacity(xs.len());
                for x in xs.as_ref() {
                    out.push(x.to_script_value()?);
                }
                Ok(ScriptValue::tuple(out))
            }
            Self::Record(map) => {
                let mut out = BTreeMap::new();
                for (k, v) in map.as_ref() {
                    out.insert(Arc::clone(k), v.to_script_value()?);
                }
                Ok(ScriptValue::record(out))
            }
            Self::Dict(map) => {
                let mut out = BTreeMap::new();
                for (k, (_kv, v)) in map.as_ref() {
                    out.insert(Arc::from(k.as_str()), v.to_script_value()?);
                }
                Ok(ScriptValue::record(out))
            }
            Self::Tag { name, payload } => {
                let mut out = Vec::with_capacity(payload.len());
                for x in payload.as_ref() {
                    out.push(x.to_script_value()?);
                }
                Ok(ScriptValue::Tag {
                    name: Arc::clone(name),
                    payload: out.into(),
                })
            }
            Self::Nominal { type_name, inner } => Ok(ScriptValue::Nominal {
                type_name: Arc::clone(type_name),
                inner: Box::new(inner.to_script_value()?),
            }),
            Self::Flow(flow) => {
                let mut rec = BTreeMap::new();
                rec.insert(Arc::from("kind"), ScriptValue::str("Flow"));
                rec.insert(Arc::from("name"), ScriptValue::str(flow.name.as_str()));
                rec.insert(
                    Arc::from("node_count"),
                    ScriptValue::U64(u64::try_from(flow.nodes.len()).unwrap_or(0)),
                );
                let nodes: Vec<ScriptValue> = flow
                    .nodes
                    .iter()
                    .map(|n| {
                        let mut nr = BTreeMap::new();
                        nr.insert(Arc::from("id"), ScriptValue::str(n.id.as_str()));
                        nr.insert(
                            Arc::from("deps"),
                            ScriptValue::list(
                                n.deps
                                    .iter()
                                    .map(|d| ScriptValue::str(d.as_str()))
                                    .collect(),
                            ),
                        );
                        nr.insert(
                            Arc::from("has_compensator"),
                            ScriptValue::Bool(n.compensator.is_some()),
                        );
                        ScriptValue::record(nr)
                    })
                    .collect();
                rec.insert(Arc::from("nodes"), ScriptValue::list(nodes));
                if let Ok(valid) = flow.validate() {
                    rec.insert(
                        Arc::from("dag_sha256"),
                        ScriptValue::str(valid.dag_sha256.as_str()),
                    );
                    let waves: Vec<ScriptValue> = valid
                        .waves
                        .iter()
                        .map(|w| {
                            ScriptValue::list(
                                w.iter()
                                    .map(|&idx| ScriptValue::str(flow.nodes[idx].id.as_str()))
                                    .collect(),
                            )
                        })
                        .collect();
                    rec.insert(Arc::from("waves"), ScriptValue::list(waves));
                }
                if let Ok(mermaid) = flow.to_mermaid() {
                    rec.insert(Arc::from("mermaid"), ScriptValue::str(mermaid.as_str()));
                }
                Ok(ScriptValue::record(rec))
            }
            other => Err(ScriptError::TypeMismatch {
                expected: "serializable ScriptValue".to_owned(),
                found: other.type_name().to_owned(),
                context: "script boundary conversion".to_owned(),
            }),
        }
    }
}

impl fmt::Display for Val {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => f.write_str("{}"),
            Self::Bool(true) => f.write_str("True"),
            Self::Bool(false) => f.write_str("False"),
            Self::I64(n) => write!(f, "{n}"),
            Self::U64(n) => write!(f, "{n}"),
            Self::F64(n) => write!(f, "{n}"),
            Self::Str(s) => write!(f, "\"{s}\""),
            Self::Bytes(b) => write!(f, "<bytes:{}>", b.len()),
            Self::List(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Self::Tuple(items) => {
                f.write_str("(")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str(")")
            }
            Self::Record(map) => {
                f.write_str("{ ")?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                f.write_str(" }")
            }
            Self::Dict(map) => {
                f.write_str("Dict { ")?;
                for (i, (_k, (kv, v))) in map.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{kv}: {v}")?;
                }
                f.write_str(" }")
            }
            Self::Tag { name, payload } => {
                f.write_str(name)?;
                if !payload.is_empty() {
                    f.write_str("(")?;
                    for (i, item) in payload.iter().enumerate() {
                        if i > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{item}")?;
                    }
                    f.write_str(")")?;
                }
                Ok(())
            }
            Self::Nominal { type_name, inner } => write!(f, "{type_name}({inner})"),
            Self::Closure(c) => write!(f, "<fn {}>", c.name.as_deref().unwrap_or("anon")),
            Self::ModuleNs { alias, .. } | Self::HostModule(alias) | Self::StdModule(alias) => {
                write!(f, "<module {alias}>")
            }
            Self::TypeNs { type_name, .. } => write!(f, "<type {type_name}>"),
            Self::Flow(f_graph) => write!(f, "<flow {} ({} nodes)>", f_graph.name, f_graph.nodes.len()),
        }
    }
}

/// Lexical scope stack supporting immutable `let` bindings and block-local `var` mutations.
#[derive(Debug, Clone, Default)]
pub struct Env {
    scopes: Vec<BTreeMap<String, Val>>,
    /// Top-level module bindings shared across recursive closures.
    pub module_globals: Option<Arc<BTreeMap<String, Val>>>,
}

impl Env {
    pub fn new() -> Self {
        Self {
            scopes: vec![BTreeMap::new()],
            module_globals: None,
        }
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(BTreeMap::new());
    }

    pub fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }

    pub fn define(&mut self, name: impl Into<String>, val: Val) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name.into(), val);
        }
    }

    /// Updates an existing `var` binding in the innermost enclosing scope where it was declared.
    pub fn assign_var(&mut self, name: &str, val: Val) -> Result<(), ScriptError> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(slot) = scope.get_mut(name) {
                *slot = val;
                return Ok(());
            }
        }
        Err(ScriptError::UndefinedSymbol {
            name: format!("${name}"),
        })
    }

    pub fn get(&self, name: &str) -> Option<Val> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v.clone());
            }
        }
        if let Some(globals) = &self.module_globals
            && let Some(v) = globals.get(name)
        {
            return Some(match v {
                Val::Closure(c) if c.module_env.is_none() => Val::Closure(Arc::new(ClosureVal {
                    name: c.name.clone(),
                    params: c.params.clone(),
                    body: c.body.clone(),
                    captured: c.captured.clone(),
                    module_env: Some(Arc::clone(globals)),
                })),
                other => other.clone(),
            });
        }
        None
    }

    /// Collects all visible top-level bindings in the outermost scope (used for REPL inspection).
    pub fn root_bindings(&self) -> BTreeMap<String, Val> {
        self.scopes.first().cloned().unwrap_or_default()
    }
}

/// Helper for indexing nominal type methods declared in a `HirModule`.
pub fn collect_type_module_names(module: &HirModule) -> Vec<String> {
    module.type_modules.iter().map(|tm| tm.name.clone()).collect()
}
