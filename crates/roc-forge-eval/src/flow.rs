//! Roc-native Directed Acyclic Graph (DAG) Flow & Railway-Oriented Programming (ROP) + Saga engine.
//!
//! Enables composing multi-step workflows natively in Roc using `|>` pipe-forward chains:
//! ```roc
//! Flow.start("eod_settlement")
//! |> Flow.step("load_trades", load_trades)
//! |> Flow.fan_out([
//!     Flow.branch("dq_checks", run_dq),
//!     Flow.branch("risk_agg", run_risk),
//! ])
//! |> Flow.join("merge", |b| merge(b.dq_checks, b.risk_agg))
//! |> Flow.step_with_comp("publish_wap", publish, rollback)
//! |> Flow.recover("fallback", recover_fn)
//! |> Flow.on_err("dead_letter", dlq_fn)
//! |> Flow.run!(initial_input)
//! ```

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use roc_forge_script::{
    EvalBudget, PROBE_FLOW_CUSTOM, PROBE_FLOW_RUN, PROBE_FLOW_STEP, PROBE_FLOW_WAVE, ProbeEvent,
    ProbePhase, ProbeTrack, ScriptError, SpanLink, W3cTraceContext, sha256_hex,
};

use crate::env::Val;
use crate::eval::Evaluator;

/// Fan-out failure strategy for parallel waves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FanOutErrorMode {
    /// Stop on the first branch error and transition onto the failure track.
    #[default]
    FailFast,
    /// Wait for all branches in the wave and collect every failure into `kind: "aggregate"`.
    CollectAllErrors,
}

/// Retry policy applied strictly to `kind == "transient"` errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowRetryPolicy {
    pub max_attempts: u32,
    pub backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for FlowRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 1,
            backoff_ms: 0,
            max_backoff_ms: 5_000,
        }
    }
}

/// Semantic role of a node inside a [`RocFlowGraph`].
#[derive(Debug, Clone)]
pub enum FlowNodeKind {
    /// Fallible step on the `Ok` track (`Ok(v) | Err(e)`, plain values auto-wrap in `Ok`).
    Step { handler: Val },
    /// Pure infallible transform on the `Ok` track.
    Map { handler: Val },
    /// Side-effect tap on the `Ok` track; passes upstream value through unchanged.
    Tap { handler: Val },
    /// Fan-in join receiving `{ <parent_id>: output, ... }`.
    Join { handler: Val },
    /// Governance / HITL gate (`Proceed` / `Ok(_)` continues; `RequireApproval(reason)` pauses).
    Gate { predicate: Val },
    /// Runs only on the `Err` track; returning `Ok(v)` switches execution back to the `Ok` track.
    Recover { handler: Val },
    /// Runs only on the `Err` track; enriches/transforms the error without recovering.
    MapErr { handler: Val },
    /// Lazy declarative observability probe on the `Ok` track.
    /// The pure `extractor` closure is ONLY evaluated when an active probe/trace subscriber
    /// matches `probe_name`; otherwise zero fuel/allocations are spent and input passes through.
    Probe { probe_name: String, extractor: Val },
    /// Parameterized SQL transformation step (`Flow.sql_step` / `Flow.after_sql`).
    /// Invokes `builder(input)` -> `SqlQuery`, compiles & validates via `roc-forge-sql`,
    /// and executes via registered `Sql.exec` host capability (or returns the compiled plan).
    SqlStep { builder: Val },
    /// Pre-compiled declarative SQL model node emitted by `Model.to_flow`.
    CompiledModel { plan: Val },
}

/// Single node inside a [`RocFlowGraph`].
#[derive(Debug, Clone)]
pub struct FlowNode {
    pub id: String,
    pub deps: Vec<String>,
    pub kind: FlowNodeKind,
    pub retry: FlowRetryPolicy,
    pub compensator: Option<Val>,
    pub compensate_before_recover: bool,
    pub wave_error_mode: FanOutErrorMode,
    /// True if node receives `{ <dep_id>: output, ... }` map rather than single upstream value.
    pub multi_input: bool,
}

/// Terminal dead-letter / alert handler executed when a flow terminates on the `Err` track.
#[derive(Debug, Clone)]
pub struct OnErrHandler {
    pub id: String,
    pub handler: Val,
}

/// Immutable DAG builder value exposed to Roc as `Val::Flow(Arc<RocFlowGraph>)`.
#[derive(Debug, Clone)]
pub struct RocFlowGraph {
    pub name: String,
    pub nodes: Vec<FlowNode>,
    /// Current tip node IDs for structured `|>` chaining (`step`, `fan_out`, `join`, etc.).
    pub frontier: Vec<String>,
    pub on_err_handlers: Vec<OnErrHandler>,
    /// Declarative static attributes attached via `Flow.attr(key, val)`.
    pub attributes: BTreeMap<String, String>,
}

/// Validated, topologically layered DAG produced by Kahn's algorithm.
#[derive(Debug, Clone)]
pub struct ValidatedRocFlow {
    pub name: String,
    pub dag_sha256: String,
    pub waves: Vec<Vec<usize>>,
}

impl RocFlowGraph {
    pub fn start(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            nodes: Vec::new(),
            frontier: Vec::new(),
            on_err_handlers: Vec::new(),
            attributes: BTreeMap::new(),
        }
    }

    fn push_node(&mut self, node: FlowNode, new_frontier: Vec<String>) {
        self.nodes.push(node);
        self.frontier = new_frontier;
    }

    /// Validates acyclicity, unique node IDs, and resolvable edges via Kahn's algorithm.
    pub fn validate(&self) -> Result<ValidatedRocFlow, String> {
        if self.nodes.is_empty() {
            return Err(format!("flow `{}` has no steps", self.name));
        }

        let mut index_by_id: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, n) in self.nodes.iter().enumerate() {
            if n.id.trim().is_empty() {
                return Err(format!("flow `{}` contains an empty node id", self.name));
            }
            if index_by_id.insert(n.id.as_str(), idx).is_some() {
                return Err(format!(
                    "duplicate node id `{}` in flow `{}`",
                    n.id, self.name
                ));
            }
        }

        let n = self.nodes.len();
        let mut indegree = vec![0usize; n];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

        for (idx, node) in self.nodes.iter().enumerate() {
            let mut seen_deps = BTreeSet::new();
            for dep in &node.deps {
                let Some(&dep_idx) = index_by_id.get(dep.as_str()) else {
                    return Err(format!(
                        "node `{}` depends on unknown node `{dep}` in flow `{}`",
                        node.id, self.name
                    ));
                };
                if dep_idx == idx {
                    return Err(format!(
                        "cycle detected: node `{}` depends on itself",
                        node.id
                    ));
                }
                if seen_deps.insert(dep_idx) {
                    indegree[idx] += 1;
                    dependents[dep_idx].push(idx);
                }
            }
        }

        let mut ready: VecDeque<usize> = indegree
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d == 0).then_some(i))
            .collect();

        let mut waves: Vec<Vec<usize>> = Vec::new();
        let mut visited = 0usize;

        while !ready.is_empty() {
            let wave: Vec<usize> = ready.drain(..).collect();
            visited += wave.len();
            let mut next_ready = Vec::new();
            for &u in &wave {
                for &v in &dependents[u] {
                    indegree[v] -= 1;
                    if indegree[v] == 0 {
                        next_ready.push(v);
                    }
                }
            }
            next_ready.sort_unstable();
            for v in next_ready {
                ready.push_back(v);
            }
            waves.push(wave);
        }

        if visited != n {
            let stuck: Vec<&str> = indegree
                .iter()
                .enumerate()
                .filter_map(|(i, &d)| (d > 0).then_some(self.nodes[i].id.as_str()))
                .collect();
            return Err(format!(
                "cycle detected in flow `{}` involving nodes: [{}]",
                self.name,
                stuck.join(", ")
            ));
        }

        let mut canonical = String::new();
        canonical.push_str(&self.name);
        for node in &self.nodes {
            canonical.push('|');
            canonical.push_str(&node.id);
            canonical.push(':');
            canonical.push_str(&node.deps.join(","));
            canonical.push(':');
            canonical.push_str(node_kind_label(&node.kind));
        }
        for handler in &self.on_err_handlers {
            canonical.push_str("|on_err:");
            canonical.push_str(&handler.id);
        }
        let dag_sha256 = sha256_hex(canonical.as_bytes());

        Ok(ValidatedRocFlow {
            name: self.name.clone(),
            dag_sha256,
            waves,
        })
    }

    /// Exports a Mermaid `flowchart LR` representation of the validated DAG.
    pub fn to_mermaid(&self) -> Result<String, String> {
        let _ = self.validate()?;
        let mut out = String::from("flowchart LR\n");
        for node in &self.nodes {
            let safe = sanitize_mermaid_id(&node.id);
            let label = format!("{} ({})", node.id, node_kind_label(&node.kind));
            out.push_str(&format!("    {safe}[\"{label}\"]\n"));
            for dep in &node.deps {
                let safe_dep = sanitize_mermaid_id(dep);
                out.push_str(&format!("    {safe_dep} --> {safe}\n"));
            }
        }
        for dlq in &self.on_err_handlers {
            let safe = sanitize_mermaid_id(&dlq.id);
            out.push_str(&format!("    {safe}[\"{} (on_err)\"]\n", dlq.id));
        }
        Ok(out)
    }
}

fn node_kind_label(kind: &FlowNodeKind) -> &'static str {
    match kind {
        FlowNodeKind::Step { .. } => "step",
        FlowNodeKind::Map { .. } => "map",
        FlowNodeKind::Tap { .. } => "tap",
        FlowNodeKind::Join { .. } => "join",
        FlowNodeKind::Gate { .. } => "gate",
        FlowNodeKind::Recover { .. } => "recover",
        FlowNodeKind::MapErr { .. } => "map_err",
        FlowNodeKind::Probe { .. } => "probe",
        FlowNodeKind::SqlStep { .. } => "sql_step",
        FlowNodeKind::CompiledModel { .. } => "sql_model",
    }
}

/// Converts a statically validated [`roc_forge_sql::ValidatedModelDag`] into a composable
/// [`RocFlowGraph`] ready for `Flow.run`, `Flow.gate`, `Flow.step`, `Flow.on_err`, and Mermaid export.
///
/// `Ephemeral` models (already inlined as CTEs) are folded out while preserving transitive
/// dependencies between materialized models.
pub fn flow_from_model_dag(dag: &roc_forge_sql::ValidatedModelDag) -> RocFlowGraph {
    fn collect_materialized_deps(
        model_id: &roc_forge_sql::ModelId,
        dag: &roc_forge_sql::ValidatedModelDag,
        out: &mut BTreeSet<String>,
    ) {
        if let Some(parents) = dag.deps.get(model_id) {
            for parent in parents {
                if dag.ephemeral_models.contains(parent) {
                    collect_materialized_deps(parent, dag, out);
                } else {
                    out.insert(parent.as_str().to_owned());
                }
            }
        }
    }

    let mut graph = RocFlowGraph::start(dag.name.clone());
    graph
        .attributes
        .insert("model_dag_sha256".to_owned(), dag.dag_sha256.clone());
    graph
        .attributes
        .insert("model_env".to_owned(), dag.env.clone());

    let mut depended_upon: BTreeSet<String> = BTreeSet::new();
    let mut all_materialized: Vec<String> = Vec::new();

    for wave in &dag.execution_waves {
        for model_id in wave {
            let mut dep_set = BTreeSet::new();
            collect_materialized_deps(model_id, dag, &mut dep_set);
            for d in &dep_set {
                depended_upon.insert(d.clone());
            }
            let deps: Vec<String> = dep_set.into_iter().collect();
            let multi_input = deps.len() > 1;

            let plan_json = dag.compiled_plans.get(model_id).map_or_else(
                || serde_json::json!({ "model_id": model_id.as_str() }),
                |plan| {
                    let mut v = serde_json::to_value(plan).unwrap_or_default();
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert(
                            "model_id".to_owned(),
                            serde_json::Value::String(model_id.as_str().to_owned()),
                        );
                    }
                    v
                },
            );
            let plan_val = Val::from_script_value(&roc_forge_script::ScriptValue::from_json(&plan_json));
            let id = model_id.as_str().to_owned();
            all_materialized.push(id.clone());

            graph.nodes.push(FlowNode {
                id,
                deps,
                kind: FlowNodeKind::CompiledModel { plan: plan_val },
                retry: FlowRetryPolicy::default(),
                compensator: None,
                compensate_before_recover: false,
                wave_error_mode: FanOutErrorMode::FailFast,
                multi_input,
            });
        }
    }

    graph.frontier = all_materialized
        .into_iter()
        .filter(|id| !depended_upon.contains(id))
        .collect();
    graph
}

fn sanitize_mermaid_id(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn expect_arity(name: &str, args: &[Val], expected: usize) -> Result<(), ScriptError> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(ScriptError::InvalidArity {
            callee: name.to_owned(),
            expected,
            found: args.len(),
        })
    }
}

fn as_flow(val: &Val, ctx: &str) -> Result<RocFlowGraph, ScriptError> {
    match val {
        Val::Flow(f) => Ok((**f).clone()),
        other => Err(ScriptError::TypeMismatch {
            context: ctx.to_owned(),
            expected: "Flow".to_owned(),
            found: other.type_name().to_owned(),
        }),
    }
}

fn make_flow_error_val(
    kind: &str,
    step_id: &str,
    code: &str,
    message: &str,
    attempt: u32,
    extra_errors: Option<Vec<Val>>,
) -> Val {
    let mut map = BTreeMap::new();
    map.insert(Arc::from("kind"), Val::str(kind));
    map.insert(Arc::from("step_id"), Val::str(step_id));
    map.insert(Arc::from("code"), Val::str(code));
    map.insert(Arc::from("message"), Val::str(message));
    map.insert(Arc::from("attempt"), Val::I64(i64::from(attempt)));
    if let Some(errs) = extra_errors {
        map.insert(Arc::from("errors"), Val::list(errs));
    }
    Val::Record(Arc::new(map))
}

/// Normalizes any Roc `Err(payload)` into a structured `FlowError` record.
fn normalize_flow_err(step_id: &str, payload: &Val, attempt: u32) -> Val {
    if let Val::Record(rec) = payload
        && let Some(kind_val) = rec.get("kind")
        && let Ok(kind_str) = kind_val.as_str("FlowError.kind")
    {
        let mut cloned = (**rec).clone();
        let existing_step = cloned
            .get("step_id")
            .and_then(|v| v.as_str("step_id").ok())
            .unwrap_or("");
        if existing_step.is_empty() {
            cloned.insert(Arc::from("step_id"), Val::str(step_id));
        }
        cloned.insert(Arc::from("attempt"), Val::I64(i64::from(attempt)));
        cloned
            .entry(Arc::from("code"))
            .or_insert_with(|| Val::str(kind_str.to_ascii_uppercase()));
        cloned
            .entry(Arc::from("message"))
            .or_insert_with(|| Val::str(format!("{payload}")));
        return Val::Record(Arc::new(cloned));
    }
    let msg = match payload {
        Val::Str(s) => s.to_string(),
        other => format!("{other}"),
    };
    make_flow_error_val("domain", step_id, "DOMAIN_ERROR", &msg, attempt, None)
}

fn is_transient_err(err_val: &Val) -> bool {
    match err_val {
        Val::Record(rec) => rec
            .get("kind")
            .and_then(|v| v.as_str("kind").ok())
            .is_some_and(|k| k == "transient"),
        _ => false,
    }
}

fn parse_error_mode(opts: &Val) -> FanOutErrorMode {
    if let Val::Record(rec) = opts
        && let Some(mode) = rec.get("error_mode").and_then(|v| v.as_str("error_mode").ok())
        && matches!(mode, "collect_all" | "collect_all_errors")
    {
        return FanOutErrorMode::CollectAllErrors;
    }
    FanOutErrorMode::FailFast
}

/// Dispatches all `Flow.*` module calls inside `roc-forge-eval`.
pub fn call_flow(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    let clean = func.trim_end_matches('!');
    match clean {
        "start" => {
            expect_arity("Flow.start", args, 1)?;
            let name = args[0].as_str("Flow.start")?;
            Ok(Val::Flow(Arc::new(RocFlowGraph::start(name))))
        }
        "transient_err" => {
            expect_arity("Flow.transient_err", args, 2)?;
            let code = args[0].as_str("Flow.transient_err")?;
            let msg = args[1].as_str("Flow.transient_err")?;
            Ok(make_flow_error_val("transient", "", code, msg, 1, None))
        }
        "domain_err" => {
            expect_arity("Flow.domain_err", args, 2)?;
            let code = args[0].as_str("Flow.domain_err")?;
            let msg = args[1].as_str("Flow.domain_err")?;
            Ok(make_flow_error_val("domain", "", code, msg, 1, None))
        }
        "policy_err" => {
            expect_arity("Flow.policy_err", args, 2)?;
            let policy_id = args[0].as_str("Flow.policy_err")?;
            let msg = args[1].as_str("Flow.policy_err")?;
            Ok(make_flow_error_val(
                "policy_denied",
                "",
                policy_id,
                msg,
                1,
                None,
            ))
        }
        "step" => {
            expect_arity("Flow.step", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.step")?;
            let id = args[1].as_str("Flow.step")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Step {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "step_with_comp" => {
            expect_arity("Flow.step_with_comp", args, 4)?;
            let mut flow = as_flow(&args[0], "Flow.step_with_comp")?;
            let id = args[1].as_str("Flow.step_with_comp")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Step {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: Some(args[3].clone()),
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "sql_step" => {
            expect_arity("Flow.sql_step", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.sql_step")?;
            let id = args[1].as_str("Flow.sql_step")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::SqlStep {
                        builder: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "sql_step_with_comp" => {
            expect_arity("Flow.sql_step_with_comp", args, 4)?;
            let mut flow = as_flow(&args[0], "Flow.sql_step_with_comp")?;
            let id = args[1].as_str("Flow.sql_step_with_comp")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::SqlStep {
                        builder: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: Some(args[3].clone()),
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "after_sql" => {
            expect_arity("Flow.after_sql", args, 4)?;
            let mut flow = as_flow(&args[0], "Flow.after_sql")?;
            let id = args[1].as_str("Flow.after_sql")?.to_owned();
            let dep_vals = args[2].as_list("Flow.after_sql deps")?;
            let deps: Vec<String> = dep_vals
                .iter()
                .map(|v| Ok(v.as_str("Flow.after_sql dep")?.to_owned()))
                .collect::<Result<_, ScriptError>>()?;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::SqlStep {
                        builder: args[3].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: true,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "map" => {
            expect_arity("Flow.map", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.map")?;
            let id = args[1].as_str("Flow.map")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Map {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "tap" => {
            expect_arity("Flow.tap", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.tap")?;
            let id = args[1].as_str("Flow.tap")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Tap {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "attr" => {
            expect_arity("Flow.attr", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.attr")?;
            let key = args[1].as_str("Flow.attr")?.to_owned();
            let val = match &args[2] {
                Val::Str(s) => s.to_string(),
                other => other.to_string(),
            };
            flow.attributes.insert(key, val);
            Ok(Val::Flow(Arc::new(flow)))
        }
        "probe" => {
            expect_arity("Flow.probe", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.probe")?;
            let probe_name = args[1].as_str("Flow.probe")?.to_owned();
            let id = format!("probe_{}_{}", probe_name, flow.nodes.len());
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Probe {
                        probe_name,
                        extractor: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "branch" => {
            expect_arity("Flow.branch", args, 2)?;
            let id = args[0].as_str("Flow.branch")?;
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("id"), Val::str(id));
            rec.insert(Arc::from("handler"), args[1].clone());
            Ok(Val::Record(Arc::new(rec)))
        }
        "branch_with_comp" => {
            expect_arity("Flow.branch_with_comp", args, 3)?;
            let id = args[0].as_str("Flow.branch_with_comp")?;
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("id"), Val::str(id));
            rec.insert(Arc::from("handler"), args[1].clone());
            rec.insert(Arc::from("compensator"), args[2].clone());
            Ok(Val::Record(Arc::new(rec)))
        }
        "fan_out" => {
            expect_arity("Flow.fan_out", args, 2)?;
            add_fan_out(&args[0], FanOutErrorMode::FailFast, &args[1])
        }
        "fan_out_with" => {
            expect_arity("Flow.fan_out_with", args, 3)?;
            let mode = parse_error_mode(&args[1]);
            add_fan_out(&args[0], mode, &args[2])
        }
        "join" => {
            expect_arity("Flow.join", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.join")?;
            let id = args[1].as_str("Flow.join")?.to_owned();
            let deps = flow.frontier.clone();
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Join {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: true,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "node" | "after" => {
            expect_arity("Flow.after", args, 4)?;
            let mut flow = as_flow(&args[0], "Flow.after")?;
            let id = args[1].as_str("Flow.after")?.to_owned();
            let dep_vals = args[2].as_list("Flow.after")?;
            let mut deps = Vec::with_capacity(dep_vals.len());
            for d in dep_vals {
                deps.push(d.as_str("Flow.after deps")?.to_owned());
            }
            let multi = !deps.is_empty();
            let mut new_frontier = flow.frontier.clone();
            new_frontier.retain(|f| !deps.contains(f));
            new_frontier.push(id.clone());
            flow.push_node(
                FlowNode {
                    id,
                    deps,
                    kind: FlowNodeKind::Step {
                        handler: args[3].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                new_frontier,
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "with_retry" => {
            expect_arity("Flow.with_retry", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.with_retry")?;
            let target = args[1].as_str("Flow.with_retry")?;
            let policy = parse_retry_policy(&args[2])?;
            let Some(node) = flow.nodes.iter_mut().find(|n| n.id == target) else {
                return Err(ScriptError::HostError {
                    module: "Flow".to_owned(),
                    function: "with_retry".to_owned(),
                    message: format!("unknown step `{target}` in flow `{}`", flow.name),
                });
            };
            node.retry = policy;
            Ok(Val::Flow(Arc::new(flow)))
        }
        "with_compensation" => {
            expect_arity("Flow.with_compensation", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.with_compensation")?;
            let target = args[1].as_str("Flow.with_compensation")?;
            let Some(node) = flow.nodes.iter_mut().find(|n| n.id == target) else {
                return Err(ScriptError::HostError {
                    module: "Flow".to_owned(),
                    function: "with_compensation".to_owned(),
                    message: format!("unknown step `{target}` in flow `{}`", flow.name),
                });
            };
            node.compensator = Some(args[2].clone());
            Ok(Val::Flow(Arc::new(flow)))
        }
        "gate" => {
            expect_arity("Flow.gate", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.gate")?;
            let id = args[1].as_str("Flow.gate")?.to_owned();
            let deps = flow.frontier.clone();
            let multi = deps.len() > 1;
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Gate {
                        predicate: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: multi,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "recover" => {
            expect_arity("Flow.recover", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.recover")?;
            let id = args[1].as_str("Flow.recover")?.to_owned();
            let deps = flow.frontier.clone();
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::Recover {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: false,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "map_err" => {
            expect_arity("Flow.map_err", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.map_err")?;
            let id = args[1].as_str("Flow.map_err")?.to_owned();
            let deps = flow.frontier.clone();
            flow.push_node(
                FlowNode {
                    id: id.clone(),
                    deps,
                    kind: FlowNodeKind::MapErr {
                        handler: args[2].clone(),
                    },
                    retry: FlowRetryPolicy::default(),
                    compensator: None,
                    compensate_before_recover: false,
                    wave_error_mode: FanOutErrorMode::FailFast,
                    multi_input: false,
                },
                vec![id],
            );
            Ok(Val::Flow(Arc::new(flow)))
        }
        "on_err" => {
            expect_arity("Flow.on_err", args, 3)?;
            let mut flow = as_flow(&args[0], "Flow.on_err")?;
            let id = args[1].as_str("Flow.on_err")?.to_owned();
            flow.on_err_handlers.push(OnErrHandler {
                id,
                handler: args[2].clone(),
            });
            Ok(Val::Flow(Arc::new(flow)))
        }
        "validate" => {
            expect_arity("Flow.validate", args, 1)?;
            let flow = as_flow(&args[0], "Flow.validate")?;
            match flow.validate() {
                Ok(valid) => {
                    let waves_val: Vec<Val> = valid
                        .waves
                        .iter()
                        .map(|w| {
                            Val::list(
                                w.iter()
                                    .map(|&idx| Val::str(flow.nodes[idx].id.as_str()))
                                    .collect(),
                            )
                        })
                        .collect();
                    let mut rec = BTreeMap::new();
                    rec.insert(Arc::from("name"), Val::str(valid.name.as_str()));
                    rec.insert(Arc::from("dag_sha256"), Val::str(valid.dag_sha256.as_str()));
                    rec.insert(
                        Arc::from("node_count"),
                        Val::I64(i64::try_from(flow.nodes.len()).unwrap_or(0)),
                    );
                    rec.insert(Arc::from("waves"), Val::list(waves_val));
                    Ok(Val::ok(Val::Record(Arc::new(rec))))
                }
                Err(msg) => Ok(Val::err(Val::str(msg))),
            }
        }
        "to_mermaid" => {
            expect_arity("Flow.to_mermaid", args, 1)?;
            let flow = as_flow(&args[0], "Flow.to_mermaid")?;
            match flow.to_mermaid() {
                Ok(m) => Ok(Val::ok(Val::str(m))),
                Err(e) => Ok(Val::err(Val::str(e))),
            }
        }
        "run" => {
            expect_arity("Flow.run", args, 2)?;
            let flow = as_flow(&args[0], "Flow.run")?;
            execute_flow(eval, &flow, &args[1], BTreeMap::new(), &BTreeSet::new())
        }
        "resume" => {
            expect_arity("Flow.resume", args, 4)?;
            let flow = as_flow(&args[0], "Flow.resume")?;
            let checkpoint = match &args[2] {
                Val::Record(rec) => rec
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
                _ => BTreeMap::new(),
            };
            let approved_list = args[3].as_list("Flow.resume approved_gates")?;
            let mut approved = BTreeSet::new();
            for item in approved_list {
                approved.insert(item.as_str("Flow.resume approved_gates")?.to_owned());
            }
            execute_flow(eval, &flow, &args[1], checkpoint, &approved)
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Flow.{func}"),
        }),
    }
}

fn add_fan_out(
    flow_val: &Val,
    error_mode: FanOutErrorMode,
    branches_val: &Val,
) -> Result<Val, ScriptError> {
    let mut flow = as_flow(flow_val, "Flow.fan_out")?;
    let branches = branches_val.as_list("Flow.fan_out")?;
    let parent_deps = flow.frontier.clone();
    let multi = parent_deps.len() > 1;
    let mut new_frontier = Vec::with_capacity(branches.len());

    for b in branches {
        let Val::Record(rec) = b else {
            return Err(ScriptError::TypeMismatch {
                context: "Flow.fan_out branch".to_owned(),
                expected: "Flow.branch record".to_owned(),
                found: b.type_name().to_owned(),
            });
        };
        let id = rec
            .get("id")
            .ok_or_else(|| ScriptError::HostError {
                module: "Flow".to_owned(),
                function: "fan_out".to_owned(),
                message: "branch record missing `id` field".to_owned(),
            })?
            .as_str("Flow.branch.id")?
            .to_owned();
        let handler = rec
            .get("handler")
            .ok_or_else(|| ScriptError::HostError {
                module: "Flow".to_owned(),
                function: "fan_out".to_owned(),
                message: "branch record missing `handler` field".to_owned(),
            })?
            .clone();
        let compensator = rec.get("compensator").cloned();
        new_frontier.push(id.clone());
        flow.nodes.push(FlowNode {
            id,
            deps: parent_deps.clone(),
            kind: FlowNodeKind::Step { handler },
            retry: FlowRetryPolicy::default(),
            compensator,
            compensate_before_recover: false,
            wave_error_mode: error_mode,
            multi_input: multi,
        });
    }
    flow.frontier = new_frontier;
    Ok(Val::Flow(Arc::new(flow)))
}

fn parse_retry_policy(val: &Val) -> Result<FlowRetryPolicy, ScriptError> {
    let Val::Record(rec) = val else {
        return Err(ScriptError::TypeMismatch {
            context: "Flow.with_retry".to_owned(),
            expected: "Record { max_attempts, backoff_ms }".to_owned(),
            found: val.type_name().to_owned(),
        });
    };
    let max_attempts = rec
        .get("max_attempts")
        .and_then(|v| v.as_i64("max_attempts").ok())
        .and_then(|n| u32::try_from(n.max(1)).ok())
        .unwrap_or(1);
    let backoff_ms = rec
        .get("backoff_ms")
        .and_then(|v| v.as_i64("backoff_ms").ok())
        .and_then(|n| u64::try_from(n.max(0)).ok())
        .unwrap_or(0);
    let max_backoff_ms = rec
        .get("max_backoff_ms")
        .and_then(|v| v.as_i64("max_backoff_ms").ok())
        .and_then(|n| u64::try_from(n.max(0)).ok())
        .unwrap_or(5_000);
    Ok(FlowRetryPolicy {
        max_attempts,
        backoff_ms,
        max_backoff_ms,
    })
}

enum NodeOutcome {
    Succeeded { output: Val, attempts: u32 },
    Failed { error: Val, attempts: u32 },
    HitlPaused { reason: String },
}

fn build_node_input(node: &FlowNode, initial_input: &Val, outputs: &BTreeMap<String, Val>) -> Val {
    if node.deps.is_empty() {
        return initial_input.clone();
    }
    if node.multi_input || node.deps.len() > 1 {
        let mut map = BTreeMap::new();
        for dep in &node.deps {
            if let Some(v) = outputs.get(dep) {
                map.insert(Arc::from(dep.as_str()), v.clone());
            }
        }
        Val::Record(Arc::new(map))
    } else {
        outputs
            .get(&node.deps[0])
            .cloned()
            .unwrap_or_else(|| initial_input.clone())
    }
}

struct WaveNodeResult {
    node_idx: usize,
    outcome: NodeOutcome,
    span: W3cTraceContext,
}

struct ParallelThreadResult {
    node_idx: usize,
    outcome: NodeOutcome,
    span: W3cTraceContext,
    steps: u64,
    bytes: usize,
}

fn eval_single_node(
    eval: &mut Evaluator<'_>,
    node: &FlowNode,
    input: &Val,
    approved_gates: &BTreeSet<String>,
) -> Result<NodeOutcome, ScriptError> {
    let max_attempts = node.retry.max_attempts.max(1);
    let mut attempt = 0u32;

    loop {
        attempt += 1;
        eval.charge_step()?;
        match &node.kind {
            FlowNodeKind::Step { handler } | FlowNodeKind::Join { handler } => {
                let raw = eval.apply_value(handler, std::slice::from_ref(input))?;
                match raw {
                    Val::Tag { name, payload } if name.as_ref() == "Ok" => {
                        let out = payload.first().cloned().unwrap_or(Val::Unit);
                        return Ok(NodeOutcome::Succeeded {
                            output: out,
                            attempts: attempt,
                        });
                    }
                    Val::Tag { name, payload } if name.as_ref() == "Err" => {
                        let raw_err = payload.first().cloned().unwrap_or(Val::Unit);
                        let norm = normalize_flow_err(&node.id, &raw_err, attempt);
                        if attempt < max_attempts && is_transient_err(&norm) {
                            let delay = node
                                .retry
                                .backoff_ms
                                .saturating_mul(1u64 << (attempt - 1).min(6))
                                .min(node.retry.max_backoff_ms);
                            #[cfg(not(target_arch = "wasm32"))]
                            if delay > 0 {
                                std::thread::sleep(Duration::from_millis(delay));
                            }
                            continue;
                        }
                        return Ok(NodeOutcome::Failed {
                            error: norm,
                            attempts: attempt,
                        });
                    }
                    plain => {
                        return Ok(NodeOutcome::Succeeded {
                            output: plain,
                            attempts: attempt,
                        });
                    }
                }
            }
            FlowNodeKind::Map { handler } => {
                let out = eval.apply_value(handler, std::slice::from_ref(input))?;
                return Ok(NodeOutcome::Succeeded {
                    output: out,
                    attempts: attempt,
                });
            }
            FlowNodeKind::Tap { handler } => {
                let _ = eval.apply_value(handler, std::slice::from_ref(input))?;
                return Ok(NodeOutcome::Succeeded {
                    output: input.clone(),
                    attempts: attempt,
                });
            }
            FlowNodeKind::SqlStep { builder } => {
                let raw = eval.apply_value(builder, std::slice::from_ref(input))?;
                let query_val = match raw {
                    Val::Tag { name, payload } if name.as_ref() == "Ok" => {
                        payload.first().cloned().unwrap_or(Val::Unit)
                    }
                    Val::Tag { name, payload } if name.as_ref() == "Err" => {
                        let raw_err = payload.first().cloned().unwrap_or(Val::Unit);
                        let norm = normalize_flow_err(&node.id, &raw_err, attempt);
                        return Ok(NodeOutcome::Failed {
                            error: norm,
                            attempts: attempt,
                        });
                    }
                    plain => plain,
                };
                let spec_json = query_val.to_script_value()?.to_json();
                let spec: roc_forge_sql::SqlQuerySpec = match serde_json::from_value(spec_json) {
                    Ok(s) => s,
                    Err(e) => {
                        let norm = make_flow_error_val(
                            "domain",
                            &node.id,
                            "INVALID_SQL_SPEC",
                            &format!("Flow.sql_step builder must return Sql.query(...): {e}"),
                            attempt,
                            None,
                        );
                        return Ok(NodeOutcome::Failed {
                            error: norm,
                            attempts: attempt,
                        });
                    }
                };
                let compile_ctx = roc_forge_sql::SqlCompileContext::default();
                let compiled = match roc_forge_sql::compile_sql_query(&spec, &compile_ctx) {
                    Ok(c) => c,
                    Err(e) => {
                        let norm = make_flow_error_val(
                            "domain",
                            &node.id,
                            "SQL_COMPILE_ERROR",
                            &e.to_string(),
                            attempt,
                            None,
                        );
                        return Ok(NodeOutcome::Failed {
                            error: norm,
                            attempts: attempt,
                        });
                    }
                };
                let plan_val = Val::from_script_value(&roc_forge_script::ScriptValue::from_json(
                    &serde_json::to_value(&compiled).unwrap_or_default(),
                ));
                return Ok(NodeOutcome::Succeeded {
                    output: plan_val,
                    attempts: attempt,
                });
            }
            FlowNodeKind::CompiledModel { plan } => {
                return Ok(NodeOutcome::Succeeded {
                    output: plan.clone(),
                    attempts: attempt,
                });
            }
            FlowNodeKind::Gate { predicate } => {
                if approved_gates.contains(&node.id) {
                    return Ok(NodeOutcome::Succeeded {
                        output: input.clone(),
                        attempts: attempt,
                    });
                }
                let decision = eval.apply_value(predicate, std::slice::from_ref(input))?;
                match decision {
                    Val::Tag { name, payload } if name.as_ref() == "RequireApproval" => {
                        let reason = payload.first().map_or_else(
                            || format!("approval required at gate `{}`", node.id),
                            |v| match v {
                                Val::Str(s) => s.to_string(),
                                other => format!("{other}"),
                            },
                        );
                        return Ok(NodeOutcome::HitlPaused { reason });
                    }
                    Val::Tag { name, payload } if name.as_ref() == "Err" => {
                        let raw_err = payload.first().cloned().unwrap_or(Val::Unit);
                        return Ok(NodeOutcome::Failed {
                            error: normalize_flow_err(&node.id, &raw_err, attempt),
                            attempts: attempt,
                        });
                    }
                    _ => {
                        return Ok(NodeOutcome::Succeeded {
                            output: input.clone(),
                            attempts: attempt,
                        });
                    }
                }
            }
            FlowNodeKind::Recover { .. } | FlowNodeKind::MapErr { .. } => {
                return Ok(NodeOutcome::Succeeded {
                    output: input.clone(),
                    attempts: attempt,
                });
            }
            FlowNodeKind::Probe {
                probe_name,
                extractor,
            } => {
                // Lazy zero-cost evaluation: ONLY evaluate extractor if a probe/trace subscriber is attached.
                if let Some(obs) = &eval.ctx.observer
                    && (obs.active_mask() & PROBE_FLOW_CUSTOM) != 0
                    && obs.should_eval_custom_probe(probe_name)
                {
                    let extracted = eval.apply_value(extractor, std::slice::from_ref(input))?;
                    let mut attrs = BTreeMap::new();
                    match extracted {
                        Val::Record(rec) => {
                            for (k, v) in rec.as_ref() {
                                let mut s = match v {
                                    Val::Str(st) => st.to_string(),
                                    other => other.to_string(),
                                };
                                if s.len() > 128 {
                                    s.truncate(128);
                                }
                                attrs.insert(k.to_string(), s);
                            }
                        }
                        other => {
                            let mut s = other.to_string();
                            if s.len() > 128 {
                                s.truncate(128);
                            }
                            attrs.insert("value".to_owned(), s);
                        }
                    }
                    obs.emit(
                        ProbeEvent::new(
                            "roc_flow",
                            "custom",
                            ProbePhase::Point,
                            eval.ctx.effective_trace_ctx(),
                            probe_name.clone(),
                        )
                        .with_attrs(attrs),
                    );
                }
                return Ok(NodeOutcome::Succeeded {
                    output: input.clone(),
                    attempts: attempt,
                });
            }
        }
    }
}

fn trace_entry(node_id: &str, wave: usize, status: &str, attempts: u32) -> Val {
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("node_id"), Val::str(node_id));
    rec.insert(
        Arc::from("wave"),
        Val::I64(i64::try_from(wave).unwrap_or(0)),
    );
    rec.insert(Arc::from("status"), Val::str(status));
    rec.insert(Arc::from("attempts"), Val::I64(i64::from(attempts)));
    Val::Record(Arc::new(rec))
}

fn execute_flow(
    eval: &mut Evaluator<'_>,
    flow: &RocFlowGraph,
    initial_input: &Val,
    mut outputs: BTreeMap<String, Val>,
    approved_gates: &BTreeSet<String>,
) -> Result<Val, ScriptError> {
    let valid = match flow.validate() {
        Ok(v) => v,
        Err(msg) => {
            let err_val = make_flow_error_val("domain", "", "DAG_INVALID", &msg, 0, None);
            return Ok(build_report(
                &flow.name,
                "",
                "failed",
                Val::err(err_val),
                Vec::new(),
                Vec::new(),
                &outputs,
                None,
            ));
        }
    };

    let mut track: Result<Val, Val> = Ok(initial_input.clone());
    let mut completed_reversible: Vec<(String, Val, Val)> = Vec::new();
    let mut node_trace: Vec<Val> = Vec::new();

    let active_mask = eval.ctx.active_probe_mask();
    let emit_run = (active_mask & PROBE_FLOW_RUN) != 0;
    let emit_wave = (active_mask & PROBE_FLOW_WAVE) != 0;
    let emit_step = (active_mask & PROBE_FLOW_STEP) != 0;
    let flow_span = eval.ctx.effective_trace_ctx().child();
    let flow_steps_start = eval.steps;
    #[cfg(not(target_arch = "wasm32"))]
    let flow_started = std::time::Instant::now();
    let mut node_spans: BTreeMap<String, W3cTraceContext> = BTreeMap::new();
    let mut failing_span: Option<W3cTraceContext> = None;

    if emit_run && let Some(obs) = &eval.ctx.observer {
        obs.emit(
            ProbeEvent::new(
                "roc_flow",
                "run",
                ProbePhase::Start,
                flow_span,
                valid.name.clone(),
            )
            .with_attr("dag_sha256", valid.dag_sha256.clone())
            .with_attr("wave_count", valid.waves.len().to_string())
            .with_attrs(flow.attributes.clone()),
        );
    }

    for (wave_idx, wave) in valid.waves.iter().enumerate() {
        let wave_span = flow_span.child();
        let wave_u32 = u32::try_from(wave_idx).unwrap_or(u32::MAX);
        #[cfg(not(target_arch = "wasm32"))]
        let wave_started = std::time::Instant::now();
        if emit_wave && let Some(obs) = &eval.ctx.observer {
            obs.emit(
                ProbeEvent::new(
                    "roc_flow",
                    "wave",
                    ProbePhase::Start,
                    wave_span,
                    format!("{}.wave_{wave_idx}", valid.name),
                )
                .with_wave(wave_u32)
                .with_attr("branch_count", wave.len().to_string()),
            );
        }
        // Handle error-track operators sequentially when already on the failure track.
        if let Err(curr_err) = &track {
            let mut active_err = curr_err.clone();
            let mut recovered_val: Option<(String, Val)> = None;
            for &node_idx in wave {
                let node = &flow.nodes[node_idx];
                match &node.kind {
                    FlowNodeKind::MapErr { handler } => {
                        let mapped = eval.apply_value(handler, &[active_err.clone()])?;
                        active_err = normalize_flow_err(&node.id, &mapped, 1);
                        node_trace.push(trace_entry(&node.id, wave_idx, "map_err", 1));
                    }
                    FlowNodeKind::Recover { handler } => {
                        let res = eval.apply_value(handler, &[active_err.clone()])?;
                        match res {
                            Val::Tag { name, payload } if name.as_ref() == "Ok" => {
                                let v = payload.first().cloned().unwrap_or(Val::Unit);
                                outputs.insert(node.id.clone(), v.clone());
                                node_trace.push(trace_entry(&node.id, wave_idx, "recovered", 1));
                                recovered_val = Some((node.id.clone(), v));
                                break;
                            }
                            Val::Tag { name, payload } if name.as_ref() == "Err" => {
                                let e = payload.first().cloned().unwrap_or(Val::Unit);
                                active_err = normalize_flow_err(&node.id, &e, 1);
                                node_trace.push(trace_entry(
                                    &node.id,
                                    wave_idx,
                                    "recover_declined",
                                    1,
                                ));
                            }
                            other => {
                                outputs.insert(node.id.clone(), other.clone());
                                node_trace.push(trace_entry(&node.id, wave_idx, "recovered", 1));
                                recovered_val = Some((node.id.clone(), other));
                                break;
                            }
                        }
                    }
                    _ => {
                        node_trace.push(trace_entry(&node.id, wave_idx, "skipped", 0));
                    }
                }
            }
            track = match recovered_val {
                Some((_, v)) => Ok(v),
                None => Err(active_err),
            };
            continue;
        }

        // On the Ok track: execute wave nodes (concurrently via OS threads when wave.len() > 1).
        let wave_mode = wave
            .iter()
            .map(|&idx| flow.nodes[idx].wave_error_mode)
            .find(|&m| m == FanOutErrorMode::CollectAllErrors)
            .unwrap_or(FanOutErrorMode::FailFast);

        // Separate checkpoint-hydrated nodes from nodes that need live execution.
        let mut to_run: Vec<(usize, Val)> = Vec::new();
        for &node_idx in wave {
            let node = &flow.nodes[node_idx];
            if let Some(cached) = outputs.get(&node.id).cloned() {
                node_trace.push(trace_entry(&node.id, wave_idx, "cached", 0));
                if let Some(comp) = &node.compensator {
                    completed_reversible.push((node.id.clone(), cached.clone(), comp.clone()));
                }
                track = Ok(cached);
                continue;
            }
            let input = build_node_input(node, initial_input, &outputs);
            to_run.push((node_idx, input));
        }

        if to_run.is_empty() {
            continue;
        }

        let wave_outcomes: Vec<WaveNodeResult> = if to_run.len() == 1 {
            let (node_idx, input) = &to_run[0];
            let node = &flow.nodes[*node_idx];
            let step_span = wave_span.child();
            let join_links: Vec<SpanLink> = if matches!(node.kind, FlowNodeKind::Join { .. }) {
                node.deps
                    .iter()
                    .filter_map(|dep| {
                        node_spans.get(dep).map(|sp| SpanLink {
                            trace_id: sp.trace_id,
                            span_id: sp.span_id,
                            kind: "fan_in_branch".to_owned(),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            if emit_step && let Some(obs) = &eval.ctx.observer {
                obs.emit(
                    ProbeEvent::new(
                        "roc_flow",
                        "step",
                        ProbePhase::Start,
                        step_span,
                        node.id.clone(),
                    )
                    .with_wave(wave_u32)
                    .with_attr("flow", valid.name.clone())
                    .with_attr("kind", node_kind_label(&node.kind))
                    .with_links(join_links.clone()),
                );
            }
            let steps_before = eval.steps;
            #[cfg(not(target_arch = "wasm32"))]
            let step_started = std::time::Instant::now();
            let outcome = eval_single_node(eval, node, input, approved_gates)?;
            #[cfg(not(target_arch = "wasm32"))]
            let dur_ns = u64::try_from(step_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            #[cfg(target_arch = "wasm32")]
            let dur_ns = 0u64;
            let fuel_delta = eval.steps.saturating_sub(steps_before);
            if emit_step && let Some(obs) = &eval.ctx.observer {
                let (tr, att) = match &outcome {
                    NodeOutcome::Succeeded { attempts, .. } => (ProbeTrack::Ok, *attempts),
                    NodeOutcome::Failed { attempts, .. } => (ProbeTrack::Err, *attempts),
                    NodeOutcome::HitlPaused { .. } => (ProbeTrack::Paused, 1),
                };
                obs.emit(
                    ProbeEvent::new(
                        "roc_flow",
                        "step",
                        ProbePhase::End,
                        step_span,
                        node.id.clone(),
                    )
                    .with_wave(wave_u32)
                    .with_attempt(att)
                    .with_track(tr)
                    .with_duration_ns(dur_ns)
                    .with_fuel(fuel_delta)
                    .with_attr("flow", valid.name.clone())
                    .with_links(join_links),
                );
            }
            vec![WaveNodeResult {
                node_idx: *node_idx,
                outcome,
                span: step_span,
            }]
        } else {
            run_wave_parallel(
                eval,
                flow,
                &to_run,
                approved_gates,
                wave_span,
                wave_u32,
                emit_step,
            )?
        };

        let mut wave_errors: Vec<Val> = Vec::new();
        let mut paused: Option<(String, String)> = None;

        for WaveNodeResult {
            node_idx,
            outcome,
            span: step_span,
        } in wave_outcomes
        {
            let node = &flow.nodes[node_idx];
            node_spans.insert(node.id.clone(), step_span);
            match outcome {
                NodeOutcome::Succeeded { output, attempts } => {
                    outputs.insert(node.id.clone(), output.clone());
                    node_trace.push(trace_entry(&node.id, wave_idx, "succeeded", attempts));
                    if let Some(comp) = &node.compensator {
                        completed_reversible.push((node.id.clone(), output.clone(), comp.clone()));
                    }
                    track = Ok(output);
                }
                NodeOutcome::Failed { error, attempts } => {
                    failing_span = Some(step_span);
                    node_trace.push(trace_entry(&node.id, wave_idx, "failed", attempts));
                    wave_errors.push(error);
                }
                NodeOutcome::HitlPaused { reason } => {
                    node_trace.push(trace_entry(&node.id, wave_idx, "hitl_paused", 1));
                    paused = Some((node.id.clone(), reason));
                }
            }
        }

        if emit_wave && let Some(obs) = &eval.ctx.observer {
            #[cfg(not(target_arch = "wasm32"))]
            let wave_dur_ns =
                u64::try_from(wave_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            #[cfg(target_arch = "wasm32")]
            let wave_dur_ns = 0u64;
            let wave_track = if paused.is_some() {
                ProbeTrack::Paused
            } else if !wave_errors.is_empty() {
                ProbeTrack::Err
            } else {
                ProbeTrack::Ok
            };
            obs.emit(
                ProbeEvent::new(
                    "roc_flow",
                    "wave",
                    ProbePhase::End,
                    wave_span,
                    format!("{}.wave_{wave_idx}", valid.name),
                )
                .with_wave(wave_u32)
                .with_track(wave_track)
                .with_duration_ns(wave_dur_ns)
                .with_attr("branch_count", wave.len().to_string()),
            );
        }

        if let Some((paused_node, reason)) = paused {
            let pause_err = make_flow_error_val(
                "hitl_paused",
                &paused_node,
                "HITL_APPROVAL_REQUIRED",
                &reason,
                1,
                None,
            );
            return Ok(build_report(
                &valid.name,
                &valid.dag_sha256,
                "hitl_paused",
                Val::err(pause_err),
                node_trace,
                Vec::new(),
                &outputs,
                Some((paused_node, reason)),
            ));
        }

        if !wave_errors.is_empty() {
            let combined = if wave_mode == FanOutErrorMode::CollectAllErrors && wave_errors.len() > 1
            {
                let msg = format!("{} parallel branches failed", wave_errors.len());
                make_flow_error_val(
                    "aggregate",
                    &format!("wave_{wave_idx}"),
                    "FAN_OUT_AGGREGATE_FAILURE",
                    &msg,
                    1,
                    Some(wave_errors),
                )
            } else {
                wave_errors.into_iter().next().unwrap_or(Val::Unit)
            };
            track = Err(combined);
        }
    }

    // Terminal phase: if on Err track, run reverse-order Saga compensations then on_err handlers.
    let mut compensations: Vec<Val> = Vec::new();
    match track {
        Ok(final_val) => {
            if emit_run && let Some(obs) = &eval.ctx.observer {
                #[cfg(not(target_arch = "wasm32"))]
                let dur_ns =
                    u64::try_from(flow_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                #[cfg(target_arch = "wasm32")]
                let dur_ns = 0u64;
                obs.emit(
                    ProbeEvent::new(
                        "roc_flow",
                        "run",
                        ProbePhase::End,
                        flow_span,
                        valid.name.clone(),
                    )
                    .with_track(ProbeTrack::Ok)
                    .with_duration_ns(dur_ns)
                    .with_fuel(eval.steps.saturating_sub(flow_steps_start))
                    .with_attr("status", "completed")
                    .with_attrs(flow.attributes.clone()),
                );
            }
            Ok(build_report(
                &valid.name,
                &valid.dag_sha256,
                "completed",
                Val::ok(final_val),
                node_trace,
                compensations,
                &outputs,
                None,
            ))
        }
        Err(final_err) => {
            for (step_id, step_output, comp_fn) in completed_reversible.into_iter().rev() {
                let comp_span = flow_span.child();
                let mut links = Vec::new();
                if let Some(orig) = node_spans.get(&step_id) {
                    links.push(SpanLink {
                        trace_id: orig.trace_id,
                        span_id: orig.span_id,
                        kind: "saga_compensates_step".to_owned(),
                    });
                }
                if let Some(fail_sp) = failing_span {
                    links.push(SpanLink {
                        trace_id: fail_sp.trace_id,
                        span_id: fail_sp.span_id,
                        kind: "saga_triggered_by".to_owned(),
                    });
                }
                #[cfg(not(target_arch = "wasm32"))]
                let comp_started = std::time::Instant::now();
                let comp_res = eval.apply_value(&comp_fn, &[step_output, final_err.clone()]);
                #[cfg(not(target_arch = "wasm32"))]
                let comp_dur_ns =
                    u64::try_from(comp_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                #[cfg(target_arch = "wasm32")]
                let comp_dur_ns = 0u64;
                let mut rec = BTreeMap::new();
                rec.insert(Arc::from("step_id"), Val::str(step_id.as_str()));
                let mut comp_failed = false;
                match comp_res {
                    Ok(Val::Tag { name, payload }) if name.as_ref() == "Err" => {
                        comp_failed = true;
                        let e = payload.first().cloned().unwrap_or(Val::Unit);
                        rec.insert(Arc::from("status"), Val::str("compensation_failed"));
                        rec.insert(Arc::from("detail"), Val::str(format!("{e}")));
                    }
                    Ok(Val::Tag { name, payload }) if name.as_ref() == "Ok" => {
                        let v = payload.first().cloned().unwrap_or(Val::Unit);
                        rec.insert(Arc::from("status"), Val::str("compensated"));
                        rec.insert(Arc::from("detail"), v);
                    }
                    Ok(other) => {
                        rec.insert(Arc::from("status"), Val::str("compensated"));
                        rec.insert(Arc::from("detail"), other);
                    }
                    Err(e) => {
                        comp_failed = true;
                        rec.insert(Arc::from("status"), Val::str("compensation_failed"));
                        rec.insert(Arc::from("detail"), Val::str(e.to_string()));
                    }
                }
                if emit_step && let Some(obs) = &eval.ctx.observer {
                    obs.emit(
                        ProbeEvent::new(
                            "roc_flow",
                            "step",
                            ProbePhase::End,
                            comp_span,
                            format!("compensate:{step_id}"),
                        )
                        .with_track(if comp_failed {
                            ProbeTrack::Err
                        } else {
                            ProbeTrack::Compensating
                        })
                        .with_duration_ns(comp_dur_ns)
                        .with_attr("flow", valid.name.clone())
                        .with_links(links),
                    );
                }
                compensations.push(Val::Record(Arc::new(rec)));
            }

            let mut dlq_ctx = BTreeMap::new();
            dlq_ctx.insert(Arc::from("error"), final_err.clone());
            dlq_ctx.insert(Arc::from("compensations"), Val::list(compensations.clone()));
            dlq_ctx.insert(Arc::from("dag_sha256"), Val::str(valid.dag_sha256.as_str()));
            let dlq_payload = Val::Record(Arc::new(dlq_ctx));

            for dlq in &flow.on_err_handlers {
                let _ = eval.apply_value(&dlq.handler, std::slice::from_ref(&dlq_payload))?;
                node_trace.push(trace_entry(&dlq.id, valid.waves.len(), "on_err", 1));
            }

            let status = if compensations.is_empty() {
                "failed"
            } else {
                "compensated"
            };
            if emit_run && let Some(obs) = &eval.ctx.observer {
                #[cfg(not(target_arch = "wasm32"))]
                let dur_ns =
                    u64::try_from(flow_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                #[cfg(target_arch = "wasm32")]
                let dur_ns = 0u64;
                obs.emit(
                    ProbeEvent::new(
                        "roc_flow",
                        "run",
                        ProbePhase::End,
                        flow_span,
                        valid.name.clone(),
                    )
                    .with_track(if compensations.is_empty() {
                        ProbeTrack::Err
                    } else {
                        ProbeTrack::Compensating
                    })
                    .with_duration_ns(dur_ns)
                    .with_fuel(eval.steps.saturating_sub(flow_steps_start))
                    .with_attr("status", status)
                    .with_attrs(flow.attributes.clone()),
                );
            }
            Ok(build_report(
                &valid.name,
                &valid.dag_sha256,
                status,
                Val::err(final_err),
                node_trace,
                compensations,
                &outputs,
                None,
            ))
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_wave_parallel(
    eval: &mut Evaluator<'_>,
    flow: &RocFlowGraph,
    to_run: &[(usize, Val)],
    approved_gates: &BTreeSet<String>,
    wave_span: W3cTraceContext,
    wave_idx: u32,
    emit_step: bool,
) -> Result<Vec<WaveNodeResult>, ScriptError> {
    let remaining_steps = eval.budget.max_steps.saturating_sub(eval.steps);
    let remaining_bytes = eval
        .budget
        .max_memory_bytes
        .saturating_sub(eval.bytes_allocated);
    let child_budget = EvalBudget {
        max_steps: remaining_steps,
        max_memory_bytes: remaining_bytes,
        ..eval.budget
    };
    let host = eval.host;
    let ctx = eval.ctx;
    let module_loader = eval.module_loader;
    let project_config = eval.project_config.clone();
    let base_depth = eval.call_depth + 1;

    let thread_results: Vec<Result<ParallelThreadResult, ScriptError>> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = to_run
                .iter()
                .map(|(node_idx, input)| {
                    let node = &flow.nodes[*node_idx];
                    let inp = input.clone();
                    let cfg = project_config.clone();
                    let idx = *node_idx;
                    let step_span = wave_span.child();
                    let branch_ctx = ctx.with_child_span(step_span);
                    let flow_name = flow.name.clone();
                    scope.spawn(move || {
                        if emit_step && let Some(obs) = &branch_ctx.observer {
                            obs.emit(
                                ProbeEvent::new(
                                    "roc_flow",
                                    "step",
                                    ProbePhase::Start,
                                    step_span,
                                    node.id.clone(),
                                )
                                .with_wave(wave_idx)
                                .with_attr("flow", flow_name.clone())
                                .with_attr("kind", node_kind_label(&node.kind)),
                            );
                        }
                        let started = std::time::Instant::now();
                        let mut child = Evaluator {
                            host,
                            ctx: &branch_ctx,
                            budget: child_budget,
                            steps: 0,
                            bytes_allocated: 0,
                            call_depth: base_depth,
                            module_loader,
                            project_config: cfg,
                        };
                        let outcome = eval_single_node(&mut child, node, &inp, approved_gates)?;
                        let dur_ns =
                            u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                        if emit_step && let Some(obs) = &branch_ctx.observer {
                            let (tr, att) = match &outcome {
                                NodeOutcome::Succeeded { attempts, .. } => {
                                    (ProbeTrack::Ok, *attempts)
                                }
                                NodeOutcome::Failed { attempts, .. } => {
                                    (ProbeTrack::Err, *attempts)
                                }
                                NodeOutcome::HitlPaused { .. } => (ProbeTrack::Paused, 1),
                            };
                            obs.emit(
                                ProbeEvent::new(
                                    "roc_flow",
                                    "step",
                                    ProbePhase::End,
                                    step_span,
                                    node.id.clone(),
                                )
                                .with_wave(wave_idx)
                                .with_attempt(att)
                                .with_track(tr)
                                .with_duration_ns(dur_ns)
                                .with_fuel(child.steps)
                                .with_attr("flow", flow_name),
                            );
                        }
                        Ok(ParallelThreadResult {
                            node_idx: idx,
                            outcome,
                            span: step_span,
                            steps: child.steps,
                            bytes: child.bytes_allocated,
                        })
                    })
                })
                .collect();

            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(ScriptError::HostError {
                            module: "Flow".to_owned(),
                            function: "run".to_owned(),
                            message: "parallel DAG worker thread panicked".to_owned(),
                        })
                    })
                })
                .collect()
        });

    let mut out = Vec::with_capacity(to_run.len());
    for res in thread_results {
        let r = res?;
        eval.steps = eval.steps.saturating_add(r.steps);
        eval.bytes_allocated = eval.bytes_allocated.saturating_add(r.bytes);
        if eval.steps > eval.budget.max_steps {
            return Err(ScriptError::FuelExhausted {
                limit: eval.budget.max_steps,
            });
        }
        if eval.bytes_allocated > eval.budget.max_memory_bytes {
            return Err(ScriptError::MemoryLimitExceeded {
                limit_bytes: eval.budget.max_memory_bytes,
                attempted_bytes: eval.bytes_allocated,
            });
        }
        out.push(WaveNodeResult {
            node_idx: r.node_idx,
            outcome: r.outcome,
            span: r.span,
        });
    }
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
fn run_wave_parallel(
    eval: &mut Evaluator<'_>,
    flow: &RocFlowGraph,
    to_run: &[(usize, Val)],
    approved_gates: &BTreeSet<String>,
    wave_span: W3cTraceContext,
    _wave_idx: u32,
    _emit_step: bool,
) -> Result<Vec<WaveNodeResult>, ScriptError> {
    let mut out = Vec::with_capacity(to_run.len());
    for (node_idx, input) in to_run {
        let outcome = eval_single_node(eval, &flow.nodes[*node_idx], input, approved_gates)?;
        out.push(WaveNodeResult {
            node_idx: *node_idx,
            outcome,
            span: wave_span.child(),
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    name: &str,
    dag_sha256: &str,
    status: &str,
    result: Val,
    node_trace: Vec<Val>,
    compensations: Vec<Val>,
    outputs: &BTreeMap<String, Val>,
    paused: Option<(String, String)>,
) -> Val {
    let checkpoint: BTreeMap<Arc<str>, Val> = outputs
        .iter()
        .map(|(k, v)| (Arc::from(k.as_str()), v.clone()))
        .collect();
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("name"), Val::str(name));
    rec.insert(Arc::from("dag_sha256"), Val::str(dag_sha256));
    rec.insert(Arc::from("status"), Val::str(status));
    rec.insert(Arc::from("result"), result);
    rec.insert(Arc::from("node_trace"), Val::list(node_trace));
    rec.insert(Arc::from("compensations"), Val::list(compensations));
    rec.insert(Arc::from("checkpoint"), Val::Record(Arc::new(checkpoint)));
    if let Some((paused_node, reason)) = paused {
        rec.insert(Arc::from("paused_node"), Val::str(paused_node));
        rec.insert(Arc::from("pause_reason"), Val::str(reason));
    }
    Val::Record(Arc::new(rec))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};

    use roc_forge_script::{
        CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptValue,
    };

    use crate::run_script_main;

    #[test]
    fn pipe_try_sugar_and_result_rop_combinators_work_end_to_end() {
        let src = r#"
app [main!] { pf: platform "std" }

parse_pos = |n| if n > 0 { Ok(n) } else { Err("non_positive") }
add_k = |n, k| Ok(n + k)
cap_at = |n, max_v| if n <= max_v { Ok(n) } else { Err("over_cap") }

main! = |_args| {
    ok_res =
        Ok(10)
        |?> parse_pos
        |?> add_k(5)
        |?> cap_at(20)
        |> Result.map(|v| v * 2)

    err_recovered =
        Ok(50)
        |?> parse_pos
        |?> cap_at(20)
        |> Result.map_err(|e| "err:${e}")
        |> Result.or_else(|_e| Ok(999))

    all_errs = Result.all([Ok(1), Err("a"), Ok(2), Err("b")])
    { ok_res, err_recovered, all_errs }
}
"#;
        let out = run_script_main(
            "rop_sugar",
            src,
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::pure_default(),
            None,
        )
        .expect("rop sugar succeeds");
        let rec = out.value.as_record().expect("record");
        assert_eq!(rec.get("ok_res"), Some(&ScriptValue::ok(ScriptValue::I64(30))));
        assert_eq!(
            rec.get("err_recovered"),
            Some(&ScriptValue::ok(ScriptValue::I64(999)))
        );
        assert_eq!(
            rec.get("all_errs"),
            Some(&ScriptValue::err(ScriptValue::list(vec![
                ScriptValue::str("a"),
                ScriptValue::str("b"),
            ])))
        );
    }

    #[test]
    fn flow_fan_out_runs_branches_concurrently_and_joins_results() {
        let barrier = Arc::new(Barrier::new(2));
        let b = Arc::clone(&barrier);
        let mut host = HostRegistry::empty();
        host.register("Sync", "meet", move |_ctx, args| {
            b.wait();
            Ok(args.first().cloned().unwrap_or(ScriptValue::Unit))
        });

        let src = r#"
app [main!] { pf: platform "std" }
import pf.Sync

main! = |_args| {
    dag =
        Flow.start("parallel_diamond")
        |> Flow.step("seed", |x| Ok(x * 10))
        |> Flow.fan_out([
            Flow.branch("left", |v| Ok(Sync.meet!(v) + 1)),
            Flow.branch("right", |v| Ok(Sync.meet!(v) + 2)),
        ])
        |> Flow.join("combine", |b| Ok(b.left + b.right))

    Flow.run!(dag, 5)
}
"#;
        let out = run_script_main(
            "flow_parallel",
            src,
            CapabilityProfile::Unrestricted,
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
            None,
        )
        .expect("flow_parallel succeeds");
        let rec = out.value.as_record().expect("report");
        assert_eq!(rec.get("status").and_then(ScriptValue::as_str), Some("completed"));
        assert_eq!(rec.get("result"), Some(&ScriptValue::ok(ScriptValue::I64(103))));
    }

    #[test]
    fn flow_retry_transient_saga_compensation_recover_and_hitl_resume() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::<String>::new()));

        let mut host = HostRegistry::empty();
        let a_clone = Arc::clone(&attempts);
        host.register("Test", "flaky_once", move |_ctx, _args| {
            let n = a_clone.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(ScriptValue::I64(i64::try_from(n).unwrap_or(0)))
        });
        let l_clone = Arc::clone(&log);
        host.register("Test", "log", move |_ctx, args| {
            let s = args
                .first()
                .map(ScriptValue::to_interp_string)
                .unwrap_or_default();
            l_clone.lock().expect("lock").push(s);
            Ok(ScriptValue::Unit)
        });

        let src = r#"
app [main!] { pf: platform "std" }
import pf.Test

main! = |_args| {
    # 1. Retry Transient error + Reverse-Order Saga Compensation + Dead-Letter
    saga_dag =
        Flow.start("saga_demo")
        |> Flow.step_with_comp(
            "flaky_stage",
            |x| {
                n = Test.flaky_once!({})
                if n == 1 {
                    Err(Flow.transient_err("NET_BLIP", "temporary socket reset"))
                } else {
                    Ok(x + 10)
                }
            },
            |out, _err| {
                Test.log!("comp:flaky_stage:${out}")
                Ok("rolled_back_stage")
            },
        )
        |> Flow.with_retry("flaky_stage", { max_attempts: 3, backoff_ms: 0 })
        |> Flow.step_with_comp(
            "reserve_quota",
            |v| Ok(v * 2),
            |out, _err| {
                Test.log!("comp:reserve_quota:${out}")
                Ok("released_quota")
            },
        )
        |> Flow.step("commit_fail", |_v| Err(Flow.domain_err("DQ_BREACH", "negative price")))
        |> Flow.on_err("dlq", |ctx| {
            Test.log!("dlq:${ctx.error.code}")
            Ok({})
        })

    saga_report = Flow.run!(saga_dag, 5)

    # 2. CollectAllErrors fan-out + recover switching back onto Ok track
    collect_dag =
        Flow.start("collect_and_recover")
        |> Flow.fan_out_with({ error_mode: "collect_all" }, [
            Flow.branch("b1", |_x| Err(Flow.domain_err("E1", "bad col 1"))),
            Flow.branch("b2", |_x| Err(Flow.domain_err("E2", "bad col 2"))),
        ])
        |> Flow.join("never_runs", |b| Ok(b))
        |> Flow.recover("fallback", |e| Ok(List.len(e.errors)))

    collect_report = Flow.run!(collect_dag, 0)

    # 3. HITL Gate pause + Resume without re-running cached step
    hitl_dag =
        Flow.start("hitl_flow")
        |> Flow.step("expensive_prep", |x| {
            Test.log!("prep_ran")
            Ok(x + 100)
        })
        |> Flow.gate("cfo_gate", |v|
            if v > 50 { RequireApproval("exceeds 50") } else { Proceed }
        )
        |> Flow.step("finalize", |v| Ok(v + 1))

    paused = Flow.run!(hitl_dag, 5)
    resumed = Flow.resume!(hitl_dag, 5, paused.checkpoint, ["cfo_gate"])

    # 4. Static cycle detection
    cyclic =
        Flow.start("cyclic")
        |> Flow.after("a", ["b"], |d| Ok(d))
        |> Flow.after("b", ["a"], |d| Ok(d))
    cycle_valid = Flow.validate(cyclic)

    {
        saga_status: saga_report.status,
        collect_status: collect_report.status,
        collect_result: collect_report.result,
        paused_status: paused.status,
        resumed_status: resumed.status,
        resumed_result: resumed.result,
        cycle_is_err: Result.is_err(cycle_valid),
    }
}
"#;
        let out = run_script_main(
            "flow_full_rop",
            src,
            CapabilityProfile::Unrestricted,
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
            None,
        )
        .expect("flow_full_rop succeeds");

        let rec = out.value.as_record().expect("record");
        assert_eq!(
            rec.get("saga_status").and_then(ScriptValue::as_str),
            Some("compensated")
        );
        assert_eq!(
            rec.get("collect_status").and_then(ScriptValue::as_str),
            Some("completed")
        );
        assert_eq!(
            rec.get("collect_result"),
            Some(&ScriptValue::ok(ScriptValue::I64(2)))
        );
        assert_eq!(
            rec.get("paused_status").and_then(ScriptValue::as_str),
            Some("hitl_paused")
        );
        assert_eq!(
            rec.get("resumed_status").and_then(ScriptValue::as_str),
            Some("completed")
        );
        assert_eq!(
            rec.get("resumed_result"),
            Some(&ScriptValue::ok(ScriptValue::I64(106)))
        );
        assert_eq!(rec.get("cycle_is_err"), Some(&ScriptValue::Bool(true)));

        // Verify strict reverse-order Saga compensation, DLQ firing, and `prep_ran` only ONCE across pause+resume!
        let events = log.lock().expect("lock").clone();
        assert_eq!(
            events,
            vec![
                "comp:reserve_quota:30",
                "comp:flaky_stage:15",
                "dlq:DQ_BREACH",
                "prep_ran",
            ]
        );
    }

    #[test]
    fn flow_observability_propagates_w3c_trace_links_and_evaluates_probe_lazily() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU64, Ordering};

        use roc_forge_script::{
            FlowObserver, HostRegistry, PROBE_ALL, PROBE_NONE, ProbeEvent, ProbePhase,
            ScriptContext, ScriptValue, W3cTraceContext,
        };

        struct RecordingObserver {
            mask: AtomicU64,
            events: Mutex<Vec<ProbeEvent>>,
        }

        impl FlowObserver for RecordingObserver {
            fn active_mask(&self) -> u64 {
                self.mask.load(Ordering::Relaxed)
            }

            fn emit(&self, event: ProbeEvent) {
                self.events.lock().expect("lock").push(event);
            }
        }

        let probe_calls = Arc::new(AtomicU64::new(0));
        let mut host = HostRegistry::empty();
        {
            let pc = Arc::clone(&probe_calls);
            host.register("ProbeAudit", "mark", move |_ctx, args| {
                pc.fetch_add(1, Ordering::Relaxed);
                Ok(args.first().cloned().unwrap_or(ScriptValue::Unit))
            });
        }

        let src = r#"
app [main!] { pf: platform "std" }
import pf.ProbeAudit

main! = |_args| {
    f =
        Flow.start("media_asset_dq")
        |> Flow.attr("dq.modality", "video")
        |> Flow.step("sniff", |x| Ok({ bytes: x * 1024, codec: "h265" }))
        |> Flow.probe("video_decoded", |meta| {
            _ = ProbeAudit.mark!(meta.bytes)
            { codec: meta.codec, bytes: meta.bytes }
        })
        |> Flow.fan_out([
            Flow.branch("roc_score", |m| Ok(m.bytes + 1)),
            Flow.branch("cas_preview", |m| Ok(m.bytes + 2)),
        ])
        |> Flow.join("commit", |b| Ok(b.roc_score + b.cas_preview))
    Flow.run!(f, 4)
}
"#;

        // 1. Disabled observer -> lazy Flow.probe extractor MUST NOT run (zero cost!)
        let obs_off = Arc::new(RecordingObserver {
            mask: AtomicU64::new(PROBE_NONE),
            events: Mutex::new(Vec::new()),
        });
        let ctx_off = ScriptContext::default().with_observer(obs_off.clone());
        let out_off = run_script_main(
            "LazyProbeOff",
            src,
            CapabilityProfile::Unrestricted,
            &host,
            &ctx_off,
            EvalBudget::cli_default(),
            None,
        )
        .expect("run with observer off");
        assert_eq!(probe_calls.load(Ordering::Relaxed), 0);
        assert!(obs_off.events.lock().expect("lock").is_empty());
        assert_eq!(
            out_off
                .value
                .as_record()
                .and_then(|r| r.get("status"))
                .and_then(ScriptValue::as_str),
            Some("completed")
        );

        // 2. Active observer -> W3C trace_id propagates to parallel threads, join has 2 SpanLinks,
        //    and lazy Flow.probe extractor evaluates once with structured attributes!
        let root_trace = W3cTraceContext::new_root(true);
        let obs_on = Arc::new(RecordingObserver {
            mask: AtomicU64::new(PROBE_ALL),
            events: Mutex::new(Vec::new()),
        });
        let ctx_on = ScriptContext::default()
            .with_trace_ctx(root_trace)
            .with_observer(obs_on.clone());
        let _out_on = run_script_main(
            "LazyProbeOn",
            src,
            CapabilityProfile::Unrestricted,
            &host,
            &ctx_on,
            EvalBudget::cli_default(),
            None,
        )
        .expect("run with observer on");

        assert_eq!(probe_calls.load(Ordering::Relaxed), 1);
        let evs = obs_on.events.lock().expect("lock").clone();
        assert!(!evs.is_empty());
        // Every emitted event shares the exact same 128-bit W3C trace_id!
        assert!(evs.iter().all(|e| e.trace.trace_id == root_trace.trace_id));

        // Custom lazy probe emitted codec & bytes
        let custom = evs
            .iter()
            .find(|e| e.provider == "roc_flow" && e.probe == "custom" && e.name == "video_decoded")
            .expect("custom probe event");
        assert_eq!(custom.attributes.get("codec").map(String::as_str), Some("h265"));
        assert_eq!(custom.attributes.get("bytes").map(String::as_str), Some("4096"));

        // Flow.join step has 2 fan-in SpanLinks referencing both parallel branches!
        let join_ev = evs
            .iter()
            .find(|e| e.probe == "step" && e.phase == ProbePhase::End && e.name == "commit")
            .expect("join step end");
        assert_eq!(join_ev.links.len(), 2);
        assert!(join_ev.links.iter().all(|l| l.kind == "fan_in_branch"));

        // Flow.attr("dq.modality", "video") appears on roc_flow:run
        let run_ev = evs
            .iter()
            .find(|e| e.probe == "run" && e.phase == ProbePhase::End)
            .expect("run end");
        assert_eq!(
            run_ev.attributes.get("dq.modality").map(String::as_str),
            Some("video")
        );
    }
}
