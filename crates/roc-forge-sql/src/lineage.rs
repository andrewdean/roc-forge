//! Column-level SQL AST lineage extraction and transitive breaking-change impact analysis.
//!
//! Parses each model's SQL AST with `sqlparser` to map every projected output column to its
//! upstream `(table_or_model, column)` dependencies, then traverses a [`ValidatedModelDag`]
//! (and optional [`SemanticBundleSpec`]) to calculate exact downstream impact when a source
//! column is renamed, removed, or changes type.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    Expr, Query, Select, SelectItem, SetExpr, Statement, TableFactor, TableWithJoins,
};

use crate::compiler::{SqlQuerySpec, parse_single_statement};
use crate::model::ValidatedModelDag;
use crate::patterns::semantic::SemanticBundleSpec;
use crate::types::{ModelId, SqlDialect, SqlError};

/// Reference to a single upstream table/model column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ColumnRef {
    pub table: String,
    pub column: String,
}

/// Lineage edge for one projected output column in a SQL model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnLineageEdge {
    pub output_column: String,
    pub expression_sql: String,
    pub upstream: Vec<ColumnRef>,
    /// `true` when the output column is a direct pass-through of a single upstream column.
    pub is_passthrough: bool,
}

/// Column-level lineage for a single model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelColumnLineage {
    pub model_id: ModelId,
    pub columns: Vec<ColumnLineageEdge>,
}

/// Complete column-level lineage across an entire [`ValidatedModelDag`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagColumnLineage {
    pub dag_name: String,
    pub models: BTreeMap<ModelId, ModelColumnLineage>,
    /// Physical target table per model (`model_id -> target_table`) so compiled downstream
    /// references (`dxp.bronze.trades`) link seamlessly back to upstream `model_id`s (`bronze_trades`).
    #[serde(default)]
    pub model_targets: BTreeMap<ModelId, String>,
}

/// One downstream model column impacted by a source column change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactedColumn {
    pub model_id: String,
    pub column: String,
    pub hops: usize,
    pub is_passthrough: bool,
    pub lineage_path: Vec<String>,
}

/// Transitive breaking-change impact analysis report for a source `(table, column)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactAnalysisReport {
    pub source_table: String,
    pub source_column: String,
    pub impacted_columns: Vec<ImpactedColumn>,
    pub impacted_models: Vec<String>,
    pub impacted_semantic_metrics: Vec<String>,
    pub impacted_saved_queries: Vec<String>,
}

/// Extracts column-level lineage for a single SQL query string.
pub fn extract_sql_column_lineage(
    model_id: &ModelId,
    sql: &str,
    dialect: SqlDialect,
) -> Result<ModelColumnLineage, SqlError> {
    let stmt = parse_single_statement(sql, dialect, true)?;
    let Statement::Query(query) = stmt else {
        return Ok(ModelColumnLineage {
            model_id: model_id.clone(),
            columns: Vec::new(),
        });
    };

    // Map CTE names to their extracted column lineage so outer projections resolve through CTEs!
    let mut cte_lineages: BTreeMap<String, BTreeMap<String, Vec<ColumnRef>>> = BTreeMap::new();
    if let Some(with) = &query.with {
        for cte in &with.cte_tables {
            let cte_name = cte.alias.name.value.to_ascii_lowercase();
            let edges = extract_query_edges(&cte.query, &cte_lineages);
            let mut map = BTreeMap::new();
            for edge in edges {
                map.insert(edge.output_column.to_ascii_lowercase(), edge.upstream);
            }
            cte_lineages.insert(cte_name, map);
        }
    }

    let columns = extract_query_edges(&query, &cte_lineages);
    Ok(ModelColumnLineage {
        model_id: model_id.clone(),
        columns,
    })
}

/// Extracts column-level lineage for a [`SqlQuerySpec`] (including any hoisted CTEs).
pub fn extract_spec_column_lineage(
    model_id: &ModelId,
    spec: &SqlQuerySpec,
    dialect: SqlDialect,
) -> Result<ModelColumnLineage, SqlError> {
    // Hoist spec.ctes as WITH clauses so the parser sees the full query graph.
    let full_sql = if spec.ctes.is_empty() {
        spec.sql.clone()
    } else {
        let cte_defs: Vec<String> = spec
            .ctes
            .iter()
            .map(|c| format!("{} AS ({})", c.name.as_str(), c.query.sql))
            .collect();
        format!("WITH {} {}", cte_defs.join(", "), spec.sql)
    };
    extract_sql_column_lineage(model_id, &full_sql, dialect)
}

/// Extracts complete column-level lineage across all compiled models in a [`ValidatedModelDag`].
pub fn extract_dag_column_lineage(
    dag: &ValidatedModelDag,
    dialect: SqlDialect,
) -> Result<DagColumnLineage, SqlError> {
    let mut models = BTreeMap::new();
    for (id, plan) in &dag.compiled_plans {
        let lineage = extract_sql_column_lineage(id, &plan.rendered_sql, dialect)?;
        models.insert(id.clone(), lineage);
    }
    Ok(DagColumnLineage {
        dag_name: dag.name.clone(),
        models,
        model_targets: dag.model_targets.clone(),
    })
}

/// Computes transitive downstream impact across all models, columns, semantic metrics, and saved
/// queries when `(source_table, source_column)` is modified or dropped.
#[must_use]
pub fn analyze_column_impact(
    lineage: &DagColumnLineage,
    source_table: &str,
    source_column: &str,
    semantic: Option<&SemanticBundleSpec>,
) -> ImpactAnalysisReport {
    let norm_src_table = normalize_table_key(source_table);
    let norm_src_col = source_column.trim().to_ascii_lowercase();

    // Queue entries: (normalized_table_key, normalized_col, hops, path)
    let mut queue: VecDeque<(String, String, usize, Vec<String>)> = VecDeque::new();
    let mut visited: BTreeSet<(String, String)> = BTreeSet::new();

    let start_label = format!("{source_table}.{source_column}");
    queue.push_back((
        norm_src_table.clone(),
        norm_src_col.clone(),
        0,
        vec![start_label],
    ));
    visited.insert((norm_src_table, norm_src_col));

    let mut impacted_columns: Vec<ImpactedColumn> = Vec::new();
    let mut impacted_models_set: BTreeSet<String> = BTreeSet::new();
    // Track impacted (model_id, output_col) for semantic impact propagation
    let mut impacted_model_cols: BTreeSet<(String, String)> = BTreeSet::new();

    while let Some((cur_table, cur_col, hops, path)) = queue.pop_front() {
        for (model_id, m_lin) in &lineage.models {
            for edge in &m_lin.columns {
                let matches = edge.upstream.iter().any(|u| {
                    table_matches(&u.table, &cur_table)
                        && (u.column == "*" || u.column.eq_ignore_ascii_case(&cur_col))
                });
                if !matches {
                    continue;
                }
                let out_col_lc = edge.output_column.to_ascii_lowercase();
                let model_key = model_id.as_str().to_ascii_lowercase();
                let visit_key = (model_key.clone(), out_col_lc.clone());
                if !visited.insert(visit_key) {
                    continue;
                }

                let mut next_path = path.clone();
                next_path.push(format!("{}.{}", model_id.as_str(), edge.output_column));

                impacted_models_set.insert(model_id.as_str().to_owned());
                impacted_model_cols.insert((model_key.clone(), out_col_lc.clone()));
                impacted_columns.push(ImpactedColumn {
                    model_id: model_id.as_str().to_owned(),
                    column: edge.output_column.clone(),
                    hops: hops + 1,
                    is_passthrough: edge.is_passthrough,
                    lineage_path: next_path.clone(),
                });

                // Propagate downstream under both `model_id` and its compiled physical target table!
                queue.push_back((model_key, out_col_lc.clone(), hops + 1, next_path.clone()));
                if let Some(target_tbl) = lineage.model_targets.get(model_id) {
                    let norm_target = normalize_table_key(target_tbl);
                    if visited.insert((norm_target.clone(), out_col_lc.clone())) {
                        queue.push_back((norm_target, out_col_lc, hops + 1, next_path));
                    }
                }
            }
        }
    }

    // Propagate impact to Semantic Entities, Metrics, Derived Metrics, and Saved Queries!
    let mut impacted_metrics_set: BTreeSet<String> = BTreeSet::new();
    let mut impacted_sq_set: BTreeSet<String> = BTreeSet::new();

    if let Some(bundle) = semantic {
        let mut entity_to_model: BTreeMap<&str, String> = BTreeMap::new();
        for ent in &bundle.entities {
            entity_to_model.insert(ent.id.as_str(), ent.model_id.as_str().to_ascii_lowercase());
        }

        // Direct base metric impact
        for m in &bundle.metrics {
            let ent_model = m
                .entity
                .as_deref()
                .and_then(|e| entity_to_model.get(e))
                .cloned();
            let col_hit = match (&ent_model, &m.column) {
                (Some(mid), Some(col)) => {
                    impacted_model_cols.contains(&(mid.clone(), col.to_ascii_lowercase()))
                        || (table_matches(mid, &normalize_table_key(source_table))
                            && col.eq_ignore_ascii_case(source_column))
                }
                _ => false,
            };
            if col_hit {
                impacted_metrics_set.insert(m.id.clone());
            }
        }

        // Fixed-point transitive propagation across cumulative / conversion / derived metrics
        let mut changed = true;
        while changed {
            changed = false;
            for m in &bundle.metrics {
                if impacted_metrics_set.contains(&m.id) {
                    continue;
                }
                let dep_hit = m
                    .base_metric
                    .as_ref()
                    .is_some_and(|b| impacted_metrics_set.contains(b))
                    || m.conversion_metric
                        .as_ref()
                        .is_some_and(|c| impacted_metrics_set.contains(c))
                    || m.inputs.values().any(|inp| impacted_metrics_set.contains(inp));
                if dep_hit {
                    impacted_metrics_set.insert(m.id.clone());
                    changed = true;
                }
            }
        }

        // Saved queries referencing any impacted metric or impacted dimension
        for sq in &bundle.saved_queries {
            let metric_hit = sq.metrics.iter().any(|m| impacted_metrics_set.contains(m));
            let dim_hit = sq.dimensions.iter().any(|d| {
                let leaf = d.rsplit("__").next().unwrap_or(d).to_ascii_lowercase();
                impacted_model_cols.iter().any(|(_, c)| c == &leaf)
            });
            if metric_hit || dim_hit {
                impacted_sq_set.insert(sq.id.clone());
            }
        }
    }

    impacted_columns.sort_by(|a, b| {
        a.hops
            .cmp(&b.hops)
            .then_with(|| a.model_id.cmp(&b.model_id))
            .then_with(|| a.column.cmp(&b.column))
    });

    ImpactAnalysisReport {
        source_table: source_table.to_owned(),
        source_column: source_column.to_owned(),
        impacted_columns,
        impacted_models: impacted_models_set.into_iter().collect(),
        impacted_semantic_metrics: impacted_metrics_set.into_iter().collect(),
        impacted_saved_queries: impacted_sq_set.into_iter().collect(),
    }
}

fn normalize_table_key(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .replace(['"', '`'], "")
        .to_ascii_lowercase();
    trimmed
        .strip_prefix("__ref_")
        .or_else(|| trimmed.strip_prefix("ref."))
        .unwrap_or(&trimmed)
        .to_owned()
}

fn table_matches(upstream_table: &str, needle: &str) -> bool {
    let norm_up = normalize_table_key(upstream_table);
    if norm_up == needle {
        return true;
    }
    // Match dot-delimited table suffix (e.g. `pg.raw.trades` matches `raw.trades` or `trades`)
    if norm_up.ends_with(&format!(".{needle}")) || needle.ends_with(&format!(".{norm_up}")) {
        return true;
    }
    norm_up
        .rsplit('.')
        .next()
        .is_some_and(|leaf| leaf == needle)
        || needle
            .rsplit('.')
            .next()
            .is_some_and(|leaf| leaf == norm_up)
}

fn extract_query_edges(
    query: &Query,
    cte_lineages: &BTreeMap<String, BTreeMap<String, Vec<ColumnRef>>>,
) -> Vec<ColumnLineageEdge> {
    match query.body.as_ref() {
        SetExpr::Select(select) => extract_select_edges(select, cte_lineages),
        SetExpr::SetOperation { left, right, .. } => {
            let mut edges = extract_set_expr_edges(left, cte_lineages);
            let right_edges = extract_set_expr_edges(right, cte_lineages);
            for (idx, r_edge) in right_edges.into_iter().enumerate() {
                if let Some(l_edge) = edges.get_mut(idx) {
                    let mut merged: BTreeSet<ColumnRef> =
                        l_edge.upstream.iter().cloned().collect();
                    merged.extend(r_edge.upstream);
                    l_edge.upstream = merged.into_iter().collect();
                }
            }
            edges
        }
        SetExpr::Query(inner) => extract_query_edges(inner, cte_lineages),
        _ => Vec::new(),
    }
}

fn extract_set_expr_edges(
    expr: &SetExpr,
    cte_lineages: &BTreeMap<String, BTreeMap<String, Vec<ColumnRef>>>,
) -> Vec<ColumnLineageEdge> {
    match expr {
        SetExpr::Select(s) => extract_select_edges(s, cte_lineages),
        SetExpr::Query(q) => extract_query_edges(q, cte_lineages),
        SetExpr::SetOperation { left, .. } => extract_set_expr_edges(left, cte_lineages),
        _ => Vec::new(),
    }
}

fn extract_select_edges(
    select: &Select,
    cte_lineages: &BTreeMap<String, BTreeMap<String, Vec<ColumnRef>>>,
) -> Vec<ColumnLineageEdge> {
    let mut alias_to_table: BTreeMap<String, String> = BTreeMap::new();
    let mut ordered_tables: Vec<String> = Vec::new();

    for twj in &select.from {
        collect_table_aliases(twj, &mut alias_to_table, &mut ordered_tables);
    }

    let default_table = ordered_tables
        .first()
        .cloned()
        .unwrap_or_else(|| "<unknown>".to_owned());

    let mut edges = Vec::new();
    for (idx, item) in select.projection.iter().enumerate() {
        match item {
            SelectItem::UnnamedExpr(expr) => {
                let out_name = infer_expr_column_name(expr)
                    .unwrap_or_else(|| format!("col_{idx}"));
                let is_pt = matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_));
                let upstream = resolve_expr_refs(expr, &alias_to_table, &default_table, cte_lineages);
                edges.push(ColumnLineageEdge {
                    output_column: out_name,
                    expression_sql: expr.to_string(),
                    upstream,
                    is_passthrough: is_pt,
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                let is_pt = matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_));
                let upstream = resolve_expr_refs(expr, &alias_to_table, &default_table, cte_lineages);
                edges.push(ColumnLineageEdge {
                    output_column: alias.value.clone(),
                    expression_sql: expr.to_string(),
                    upstream,
                    is_passthrough: is_pt,
                });
            }
            SelectItem::ExprWithAliases { expr, aliases } => {
                let upstream =
                    resolve_expr_refs(expr, &alias_to_table, &default_table, cte_lineages);
                for alias in aliases {
                    edges.push(ColumnLineageEdge {
                        output_column: alias.value.clone(),
                        expression_sql: expr.to_string(),
                        upstream: upstream.clone(),
                        is_passthrough: false,
                    });
                }
            }
            SelectItem::QualifiedWildcard(name, _) => {
                let raw_alias = name.to_string().replace(['"', '`'], "");
                let resolved_tbl = alias_to_table
                    .get(&raw_alias.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or(raw_alias);
                if let Some(cte_cols) = cte_lineages.get(&resolved_tbl.to_ascii_lowercase()) {
                    for (col, up) in cte_cols {
                        edges.push(ColumnLineageEdge {
                            output_column: col.clone(),
                            expression_sql: format!("{resolved_tbl}.{col}"),
                            upstream: up.clone(),
                            is_passthrough: true,
                        });
                    }
                } else {
                    edges.push(ColumnLineageEdge {
                        output_column: "*".to_owned(),
                        expression_sql: format!("{resolved_tbl}.*"),
                        upstream: vec![ColumnRef {
                            table: resolved_tbl,
                            column: "*".to_owned(),
                        }],
                        is_passthrough: true,
                    });
                }
            }
            SelectItem::Wildcard(_) => {
                for tbl in &ordered_tables {
                    if let Some(cte_cols) = cte_lineages.get(&tbl.to_ascii_lowercase()) {
                        for (col, up) in cte_cols {
                            edges.push(ColumnLineageEdge {
                                output_column: col.clone(),
                                expression_sql: format!("{tbl}.{col}"),
                                upstream: up.clone(),
                                is_passthrough: true,
                            });
                        }
                    } else {
                        edges.push(ColumnLineageEdge {
                            output_column: "*".to_owned(),
                            expression_sql: "*".to_owned(),
                            upstream: vec![ColumnRef {
                                table: tbl.clone(),
                                column: "*".to_owned(),
                            }],
                            is_passthrough: true,
                        });
                    }
                }
            }
        }
    }
    edges
}

fn collect_table_aliases(
    twj: &TableWithJoins,
    alias_to_table: &mut BTreeMap<String, String>,
    ordered_tables: &mut Vec<String>,
) {
    register_table_factor(&twj.relation, alias_to_table, ordered_tables);
    for join in &twj.joins {
        register_table_factor(&join.relation, alias_to_table, ordered_tables);
    }
}

fn register_table_factor(
    tf: &TableFactor,
    alias_to_table: &mut BTreeMap<String, String>,
    ordered_tables: &mut Vec<String>,
) {
    match tf {
        TableFactor::Table { name, alias, .. } => {
            let full_name = name.to_string().replace(['"', '`'], "");
            let norm_name = full_name.to_ascii_lowercase();
            ordered_tables.push(full_name.clone());
            alias_to_table.insert(norm_name.clone(), full_name.clone());
            if let Some(leaf) = norm_name.rsplit('.').next() {
                alias_to_table.insert(leaf.to_owned(), full_name.clone());
            }
            if let Some(a) = alias {
                alias_to_table.insert(a.name.value.to_ascii_lowercase(), full_name);
            }
        }
        TableFactor::Derived {
            alias: Some(a), ..
        } => {
            let name = a.name.value.clone();
            ordered_tables.push(name.clone());
            alias_to_table.insert(name.to_ascii_lowercase(), name);
        }
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => {
            collect_table_aliases(table_with_joins, alias_to_table, ordered_tables);
        }
        _ => {}
    }
}

fn infer_expr_column_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(id) => Some(id.value.clone()),
        Expr::CompoundIdentifier(parts) => parts.last().map(|p| p.value.clone()),
        _ => None,
    }
}

fn resolve_expr_refs(
    expr: &Expr,
    alias_to_table: &BTreeMap<String, String>,
    default_table: &str,
    cte_lineages: &BTreeMap<String, BTreeMap<String, Vec<ColumnRef>>>,
) -> Vec<ColumnRef> {
    let mut raw_refs: BTreeSet<ColumnRef> = BTreeSet::new();
    walk_expr_refs(expr, alias_to_table, default_table, &mut raw_refs);

    // Resolve any references pointing at a local CTE through to the CTE's upstream columns!
    let mut resolved: BTreeSet<ColumnRef> = BTreeSet::new();
    for r in raw_refs {
        let tbl_lc = r.table.to_ascii_lowercase();
        if let Some(cte_map) = cte_lineages.get(&tbl_lc) {
            if let Some(cte_up) = cte_map.get(&r.column.to_ascii_lowercase()) {
                resolved.extend(cte_up.iter().cloned());
                continue;
            }
        }
        resolved.insert(r);
    }
    resolved.into_iter().collect()
}

fn walk_expr_refs(
    expr: &Expr,
    alias_to_table: &BTreeMap<String, String>,
    default_table: &str,
    out: &mut BTreeSet<ColumnRef>,
) {
    match expr {
        Expr::Identifier(id) => {
            out.insert(ColumnRef {
                table: default_table.to_owned(),
                column: id.value.clone(),
            });
        }
        Expr::CompoundIdentifier(parts) if parts.len() >= 2 => {
            let col = parts[parts.len() - 1].value.clone();
            let qualifier = parts[..parts.len() - 1]
                .iter()
                .map(|p| p.value.as_str())
                .collect::<Vec<_>>()
                .join(".");
            let table = alias_to_table
                .get(&qualifier.to_ascii_lowercase())
                .cloned()
                .unwrap_or(qualifier);
            out.insert(ColumnRef { table, column: col });
        }
        Expr::BinaryOp { left, right, .. } => {
            walk_expr_refs(left, alias_to_table, default_table, out);
            walk_expr_refs(right, alias_to_table, default_table, out);
        }
        Expr::UnaryOp { expr: inner, .. }
        | Expr::Nested(inner)
        | Expr::Cast { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::Extract { expr: inner, .. } => {
            walk_expr_refs(inner, alias_to_table, default_table, out);
        }
        Expr::Between {
            expr: inner,
            low,
            high,
            ..
        } => {
            walk_expr_refs(inner, alias_to_table, default_table, out);
            walk_expr_refs(low, alias_to_table, default_table, out);
            walk_expr_refs(high, alias_to_table, default_table, out);
        }
        Expr::InList {
            expr: inner, list, ..
        } => {
            walk_expr_refs(inner, alias_to_table, default_table, out);
            for item in list {
                walk_expr_refs(item, alias_to_table, default_table, out);
            }
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(op) = operand {
                walk_expr_refs(op, alias_to_table, default_table, out);
            }
            for cw in conditions {
                walk_expr_refs(&cw.condition, alias_to_table, default_table, out);
                walk_expr_refs(&cw.result, alias_to_table, default_table, out);
            }
            if let Some(el) = else_result {
                walk_expr_refs(el, alias_to_table, default_table, out);
            }
        }
        Expr::Function(func) => {
            if let sqlparser::ast::FunctionArguments::List(arg_list) = &func.args {
                for arg in &arg_list.args {
                    match arg {
                        sqlparser::ast::FunctionArg::Unnamed(
                            sqlparser::ast::FunctionArgExpr::Expr(e),
                        )
                        | sqlparser::ast::FunctionArg::Named {
                            arg: sqlparser::ast::FunctionArgExpr::Expr(e),
                            ..
                        } => walk_expr_refs(e, alias_to_table, default_table, out),
                        _ => {}
                    }
                }
            }
            if let Some(filter) = &func.filter {
                walk_expr_refs(filter, alias_to_table, default_table, out);
            }
            if let Some(sqlparser::ast::WindowType::WindowSpec(ws)) = &func.over {
                for p in &ws.partition_by {
                    walk_expr_refs(p, alias_to_table, default_table, out);
                }
                for o in &ws.order_by {
                    walk_expr_refs(&o.expr, alias_to_table, default_table, out);
                }
            }
        }
        _ => {}
    }
}
