#![forbid(unsafe_code)]
//! Embedded SQL DSL, Model DAG, UDF, and Flow AST extraction for LSP diagnostics,
//! cross-file `Model.ref` navigation, `CodeLens`, and schema-aware SQL completions.

use std::collections::BTreeSet;

use roc_forge_sql::{SqlDialect, SqlQuerySpec, extract_sql_refs};
use roc_forge_syntax::ast::{Block, Expr, ModuleFile, Stmt, StringPart, TopLevelItem};
use roc_forge_syntax::span::Span;

/// An embedded SQL literal discovered inside `Sql.query`, `Sql.raw`, `Model.define`, or `DqSql.*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedSqlSite {
    pub kind: EmbeddedSqlKind,
    pub sql: String,
    pub sql_span: Span,
    pub call_span: Span,
    pub declared_params: BTreeSet<String>,
    pub referenced_params: BTreeSet<String>,
    pub referenced_models: Vec<String>,
    pub referenced_udfs: Vec<String>,
    pub syntax_error: Option<String>,
    pub unbound_params: Vec<String>,
}

/// Source construct where the embedded SQL was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedSqlKind {
    SqlQuery,
    SqlRaw,
    ModelSql,
    DqSql,
}

/// A `Model.define({ name: "...", sql: "..." })` declaration extracted from a Roc file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDeclInfo {
    pub name: String,
    pub span: Span,
    pub sql: Option<String>,
    pub materialization: Option<String>,
    pub refs: Vec<String>,
}

/// A `Model.ref("upstream")` call site for cross-file Go-to-Definition and impact references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRefSite {
    pub target_model: String,
    pub span: Span,
}

/// A `Model.unit_test(...)` call site for Test Explorer & `CodeLens`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitTestSite {
    pub test_name: String,
    pub span: Span,
}

/// A detected Flow pipeline (`Flow.start |> Flow.step |> ...`) for `CodeLens` & visualizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowSite {
    pub binding_name: String,
    pub span: Span,
    pub step_names: Vec<String>,
    pub has_sql_step: bool,
    pub has_hitl_gate: bool,
}

/// A detected UDF definition (`Scalar`, `MonoidalAggregate`, `Window`, `Table`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdfSite {
    pub name: String,
    pub kind: String,
    pub span: Span,
}

/// All domain-specific IDE artifacts extracted from a single parsed Roc module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentDomainIndex {
    pub sql_sites: Vec<EmbeddedSqlSite>,
    pub models: Vec<ModelDeclInfo>,
    pub model_refs: Vec<ModelRefSite>,
    pub unit_tests: Vec<UnitTestSite>,
    pub flows: Vec<FlowSite>,
    pub udfs: Vec<UdfSite>,
    pub expect_spans: Vec<Span>,
}

/// Extracts all embedded SQL sites, Model declarations/refs, unit tests, Flows, and UDFs from `module`.
#[must_use]
pub fn extract_domain_index(module: &ModuleFile) -> DocumentDomainIndex {
    let mut index = DocumentDomainIndex::default();
    let mut top_bindings: BTreeSet<String> = BTreeSet::new();

    for item in &module.items {
        match &item.node {
            TopLevelItem::ValueDef { name, value, .. } => {
                top_bindings.insert(name.clone());
                let mut flow_steps = Vec::new();
                let mut has_sql_step = false;
                let mut has_hitl_gate = false;
                let mut is_flow = false;
                walk_expr(
                    &value.node,
                    value.span,
                    &mut index,
                    &mut is_flow,
                    &mut flow_steps,
                    &mut has_sql_step,
                    &mut has_hitl_gate,
                );
                if is_flow {
                    index.flows.push(FlowSite {
                        binding_name: name.clone(),
                        span: item.span,
                        step_names: flow_steps,
                        has_sql_step,
                        has_hitl_gate,
                    });
                }
                if is_scalar_udf_candidate(name, &value.node) {
                    index.udfs.push(UdfSite {
                        name: name.clone(),
                        kind: "Scalar".to_owned(),
                        span: item.span,
                    });
                }
            }
            TopLevelItem::TypeModule(tm) => {
                let mut member_names = BTreeSet::new();
                for sub in &tm.members {
                    if let TopLevelItem::ValueDef { name, value, .. } = &sub.node {
                        member_names.insert(name.clone());
                        let mut dummy_flow = false;
                        let mut dummy_steps = Vec::new();
                        let mut dummy_sql = false;
                        let mut dummy_hitl = false;
                        walk_expr(
                            &value.node,
                            value.span,
                            &mut index,
                            &mut dummy_flow,
                            &mut dummy_steps,
                            &mut dummy_sql,
                            &mut dummy_hitl,
                        );
                    } else if let TopLevelItem::Expect(expr) = &sub.node {
                        index.expect_spans.push(sub.span);
                        let mut d1 = false;
                        let mut d2 = Vec::new();
                        let mut d3 = false;
                        let mut d4 = false;
                        walk_expr(&expr.node, expr.span, &mut index, &mut d1, &mut d2, &mut d3, &mut d4);
                    }
                }
                if ["init", "update", "merge", "evaluate"]
                    .iter()
                    .all(|m| member_names.contains(*m))
                {
                    index.udfs.push(UdfSite {
                        name: tm.name.clone(),
                        kind: "MonoidalAggregate".to_owned(),
                        span: item.span,
                    });
                } else if member_names.contains("eval_partition") {
                    index.udfs.push(UdfSite {
                        name: tm.name.clone(),
                        kind: "Window".to_owned(),
                        span: item.span,
                    });
                } else if member_names.contains("generate") {
                    index.udfs.push(UdfSite {
                        name: tm.name.clone(),
                        kind: "Table".to_owned(),
                        span: item.span,
                    });
                }
            }
            TopLevelItem::Expect(expr) => {
                index.expect_spans.push(item.span);
                let mut d1 = false;
                let mut d2 = Vec::new();
                let mut d3 = false;
                let mut d4 = false;
                walk_expr(&expr.node, expr.span, &mut index, &mut d1, &mut d2, &mut d3, &mut d4);
            }
            TopLevelItem::TypeAlias(_) | TopLevelItem::TypeAnnotation { .. } => {}
        }
    }

    // Also recognize top-level UDAF / UDWF / UDTF conventions.
    if ["init", "update", "merge", "evaluate"]
        .iter()
        .all(|m| top_bindings.contains(*m))
    {
        if let Some(first_item) = module.items.first() {
            index.udfs.push(UdfSite {
                name: "module_udaf".to_owned(),
                kind: "MonoidalAggregate".to_owned(),
                span: first_item.span,
            });
        }
    }

    index
}

fn is_scalar_udf_candidate(name: &str, expr: &Expr) -> bool {
    if !matches!(expr, Expr::Lambda { .. }) {
        return false;
    }
    name.starts_with("udf_")
        || name.starts_with("roc_")
        || name == "eval_row"
        || name == "eval_scalar"
}

fn literal_str(expr: &Expr) -> Option<String> {
    if let Expr::String(parts) = expr {
        let mut out = String::new();
        for part in parts {
            match part {
                StringPart::Literal(s) => out.push_str(s),
                StringPart::Interp(_) => return None,
            }
        }
        Some(out)
    } else {
        None
    }
}

fn record_field<'a>(expr: &'a Expr, key: &str) -> Option<(&'a Expr, Span)> {
    if let Expr::Record { fields, .. } = expr {
        fields
            .iter()
            .find(|f| f.name == key)
            .map(|f| (&f.value.node, f.value.span))
    } else {
        None
    }
}

fn record_keys(expr: &Expr) -> BTreeSet<String> {
    if let Expr::Record { fields, .. } = expr {
        fields.iter().map(|f| f.name.clone()).collect()
    } else {
        BTreeSet::new()
    }
}

fn find_first_sql_query_str(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Call { callee, args } => {
            if let Expr::Qualified { path, member } = &callee.node
                && path.last().map(String::as_str) == Some("Sql")
                && matches!(member.as_str(), "query" | "raw")
                && let Some(first) = args.first()
                && let Some(s) = literal_str(&first.node)
            {
                return Some(s);
            }
            for arg in args {
                if let Some(s) = find_first_sql_query_str(&arg.node) {
                    return Some(s);
                }
            }
            find_first_sql_query_str(&callee.node)
        }
        Expr::Binary { lhs, rhs, .. } => {
            find_first_sql_query_str(&lhs.node).or_else(|| find_first_sql_query_str(&rhs.node))
        }
        _ => None,
    }
}

fn inspect_sql_literal(
    kind: EmbeddedSqlKind,
    sql: String,
    sql_span: Span,
    call_span: Span,
    declared_params: BTreeSet<String>,
) -> EmbeddedSqlSite {
    let spec = SqlQuerySpec::new(&sql);
    let (referenced_params, referenced_models, referenced_udfs, syntax_error) =
        match extract_sql_refs(&spec, SqlDialect::DataFusion) {
            Ok(extracted) => (
                extracted
                    .param_names
                    .into_iter()
                    .map(|p| p.as_str().to_owned())
                    .collect::<BTreeSet<_>>(),
                extracted
                    .model_refs
                    .into_iter()
                    .map(|m| m.as_str().to_owned())
                    .collect::<Vec<_>>(),
                extracted.local_roc_udfs.into_iter().collect::<Vec<_>>(),
                None,
            ),
            Err(err) => (BTreeSet::new(), Vec::new(), Vec::new(), Some(err.to_string())),
        };

    let unbound_params: Vec<String> = if matches!(kind, EmbeddedSqlKind::SqlQuery) {
        referenced_params
            .iter()
            .filter(|p| !declared_params.contains(*p))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    EmbeddedSqlSite {
        kind,
        sql,
        sql_span,
        call_span,
        declared_params,
        referenced_params,
        referenced_models,
        referenced_udfs,
        syntax_error,
        unbound_params,
    }
}

fn walk_block(
    block: &Block,
    index: &mut DocumentDomainIndex,
    is_flow: &mut bool,
    flow_steps: &mut Vec<String>,
    has_sql_step: &mut bool,
    has_hitl_gate: &mut bool,
) {
    for stmt in &block.stmts {
        match &stmt.node {
            Stmt::Let { value, .. }
            | Stmt::VarDecl { value, .. }
            | Stmt::VarAssign { value, .. }
            | Stmt::Return(value)
            | Stmt::Expr(value) => {
                walk_expr(
                    &value.node,
                    value.span,
                    index,
                    is_flow,
                    flow_steps,
                    has_sql_step,
                    has_hitl_gate,
                );
            }
            Stmt::For { iter, body, .. } => {
                walk_expr(
                    &iter.node,
                    iter.span,
                    index,
                    is_flow,
                    flow_steps,
                    has_sql_step,
                    has_hitl_gate,
                );
                walk_block(body, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            }
            Stmt::While { cond, body } => {
                walk_expr(
                    &cond.node,
                    cond.span,
                    index,
                    is_flow,
                    flow_steps,
                    has_sql_step,
                    has_hitl_gate,
                );
                walk_block(body, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            }
            Stmt::Break => {}
        }
    }
    if let Some(tail) = &block.tail {
        walk_expr(
            &tail.node,
            tail.span,
            index,
            is_flow,
            flow_steps,
            has_sql_step,
            has_hitl_gate,
        );
    }
}

fn walk_expr(
    expr: &Expr,
    span: Span,
    index: &mut DocumentDomainIndex,
    is_flow: &mut bool,
    flow_steps: &mut Vec<String>,
    has_sql_step: &mut bool,
    has_hitl_gate: &mut bool,
) {
    match expr {
        Expr::Call { callee, args } => {
            if let Expr::Qualified { path, member } = &callee.node {
                let module = path.last().map_or("", String::as_str);
                match (module, member.as_str()) {
                    ("Sql", "query") => {
                        if let Some(sql_arg) = args.first()
                            && let Some(sql) = literal_str(&sql_arg.node)
                        {
                            // Only validate `:param` bindings when an explicit params record is passed as 2nd arg;
                            // piped `Sql.query("...") |> Sql.bind(...)` chains bind params dynamically on outer calls.
                            let (kind, params) = if let Some(p_arg) = args.get(1) {
                                (EmbeddedSqlKind::SqlQuery, record_keys(&p_arg.node))
                            } else {
                                (EmbeddedSqlKind::SqlRaw, BTreeSet::new())
                            };
                            index.sql_sites.push(inspect_sql_literal(
                                kind,
                                sql,
                                sql_arg.span,
                                span,
                                params,
                            ));
                        }
                    }
                    ("Sql", "raw") => {
                        if let Some(sql_arg) = args.first()
                            && let Some(sql) = literal_str(&sql_arg.node)
                        {
                            index.sql_sites.push(inspect_sql_literal(
                                EmbeddedSqlKind::SqlRaw,
                                sql,
                                sql_arg.span,
                                span,
                                BTreeSet::new(),
                            ));
                        }
                    }
                    ("Model", "ref") => {
                        if let Some(arg) = args.first()
                            && let Some(target_model) = literal_str(&arg.node)
                        {
                            index.model_refs.push(ModelRefSite {
                                target_model,
                                span: arg.span,
                            });
                        }
                    }
                    ("Model", "define") => {
                        // Supports both real 2-arg `Model.define("name", { query: Sql.query(...), ... })`
                        // and 1-arg `Model.define({ name: "...", sql: "..." })`.
                        let (name, spec_opt) = if args.len() >= 2 {
                            let n = literal_str(&args[0].node)
                                .unwrap_or_else(|| "unnamed_model".to_owned());
                            (n, args.get(1))
                        } else if let Some(spec_arg) = args.first() {
                            let n = record_field(&spec_arg.node, "name")
                                .and_then(|(e, _)| literal_str(e))
                                .unwrap_or_else(|| "unnamed_model".to_owned());
                            (n, Some(spec_arg))
                        } else {
                            ("unnamed_model".to_owned(), None)
                        };
                        if let Some(spec_arg) = spec_opt {
                            let materialization = record_field(&spec_arg.node, "materialization")
                                .and_then(|(e, _)| literal_str(e));
                            let mut refs = Vec::new();
                            let sql_opt = record_field(&spec_arg.node, "sql")
                                .and_then(|(e, s)| literal_str(e).map(|txt| (txt, s)))
                                .or_else(|| {
                                    record_field(&spec_arg.node, "query")
                                        .and_then(|(e, s)| find_first_sql_query_str(e).map(|txt| (txt, s)))
                                })
                                .map(|(txt, s)| {
                                    let site = inspect_sql_literal(
                                        EmbeddedSqlKind::ModelSql,
                                        txt.clone(),
                                        s,
                                        span,
                                        BTreeSet::new(),
                                    );
                                    refs.extend(site.referenced_models.clone());
                                    index.sql_sites.push(site);
                                    txt
                                });
                            index.models.push(ModelDeclInfo {
                                name,
                                span,
                                sql: sql_opt,
                                materialization,
                                refs,
                            });
                        }
                    }
                    ("Model", "unit_test") => {
                        let test_name = args
                            .get(1)
                            .and_then(|a| record_field(&a.node, "name"))
                            .and_then(|(e, _)| literal_str(e))
                            .unwrap_or_else(|| "unit_test".to_owned());
                        index.unit_tests.push(UnitTestSite { test_name, span });
                    }
                    ("Flow", "start" | "fan_out") => {
                        *is_flow = true;
                    }
                    ("Flow", "step" | "step_with_comp" | "join") => {
                        *is_flow = true;
                        for arg in args {
                            if let Some(s) = literal_str(&arg.node) {
                                flow_steps.push(s);
                                break;
                            }
                        }
                    }
                    ("Flow", "sql_step") => {
                        *is_flow = true;
                        *has_sql_step = true;
                        for arg in args {
                            if let Some(s) = literal_str(&arg.node) {
                                flow_steps.push(s);
                                break;
                            }
                        }
                    }
                    ("Flow", "hitl_gate" | "gate") => {
                        *is_flow = true;
                        *has_hitl_gate = true;
                        for arg in args {
                            if let Some(s) = literal_str(&arg.node) {
                                flow_steps.push(format!("HITL:{s}"));
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            walk_expr(
                &callee.node,
                callee.span,
                index,
                is_flow,
                flow_steps,
                has_sql_step,
                has_hitl_gate,
            );
            for arg in args {
                walk_expr(
                    &arg.node,
                    arg.span,
                    index,
                    is_flow,
                    flow_steps,
                    has_sql_step,
                    has_hitl_gate,
                );
            }
        }
        Expr::Block(block) => {
            walk_block(block, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
        }
        Expr::Lambda { body, .. } => {
            walk_expr(
                &body.node,
                body.span,
                index,
                is_flow,
                flow_steps,
                has_sql_step,
                has_hitl_gate,
            );
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            walk_expr(&cond.node, cond.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            walk_expr(
                &then_branch.node,
                then_branch.span,
                index,
                is_flow,
                flow_steps,
                has_sql_step,
                has_hitl_gate,
            );
            if let Some(eb) = else_branch {
                walk_expr(&eb.node, eb.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            }
        }
        Expr::Match { scrutinee, arms } => {
            walk_expr(
                &scrutinee.node,
                scrutinee.span,
                index,
                is_flow,
                flow_steps,
                has_sql_step,
                has_hitl_gate,
            );
            for arm in arms {
                walk_expr(
                    &arm.body.node,
                    arm.body.span,
                    index,
                    is_flow,
                    flow_steps,
                    has_sql_step,
                    has_hitl_gate,
                );
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            walk_expr(&lhs.node, lhs.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            walk_expr(&rhs.node, rhs.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
        }
        Expr::Unary { expr: inner, .. }
        | Expr::Try(inner)
        | Expr::FieldAccess { target: inner, .. }
        | Expr::TupleIndex { target: inner, .. }
        | Expr::NominalWrap { inner, .. } => {
            walk_expr(&inner.node, inner.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
        }
        Expr::MethodCall { receiver, args, .. } => {
            walk_expr(
                &receiver.node,
                receiver.span,
                index,
                is_flow,
                flow_steps,
                has_sql_step,
                has_hitl_gate,
            );
            for arg in args {
                walk_expr(&arg.node, arg.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            }
        }
        Expr::List(items) | Expr::Tuple(items) => {
            for item in items {
                walk_expr(&item.node, item.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            }
        }
        Expr::Record { spread, fields } => {
            if let Some(s) = spread {
                walk_expr(&s.node, s.span, index, is_flow, flow_steps, has_sql_step, has_hitl_gate);
            }
            for f in fields {
                walk_expr(
                    &f.value.node,
                    f.value.span,
                    index,
                    is_flow,
                    flow_steps,
                    has_sql_step,
                    has_hitl_gate,
                );
            }
        }
        _ => {}
    }
}
