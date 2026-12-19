//! Pure-Rust SQL AST parser, logical reference extractor (`ref.*`/`src.*`/`step.*`),
//! CTE alpha-renamer & ephemeral model inliner, typed parameter binder (zero SQL injection),
//! bitemporal slice & Cedar RLS injector, and multi-dialect emitter.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    Cte, CteAsMaterialized, Expr, ObjectName, ObjectNamePart, Query, SetExpr, Statement,
    TableAlias, TableFactor, Value, Visit, Visitor, With,
};
use sqlparser::dialect::{DatabricksDialect, GenericDialect, PostgreSqlDialect, SnowflakeDialect};
use sqlparser::parser::Parser;

use crate::temporal::{BitemporalSchema, BitemporalSlice, compile_bitemporal_predicate};
use crate::types::{
    ExecutionPolicy, Ident, LogicalTableRef, Materialization, ModelId, ParamName, SqlDialect,
    SqlError, SqlMutationSafety, SqlParam,
};

/// A named CTE attached programmatically via `Sql.with_cte` (with its own scoped parameter bindings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CteSpec {
    pub name: Ident,
    pub query: SqlQuerySpec,
}

/// Pure, immutable SQL query value constructed in Roc (`Sql.query` / `Rel.to_sql`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlQuerySpec {
    /// Raw ANSI SQL containing optional `ref.*`, `src.*`, `step.*` tables and `:param` placeholders.
    pub sql: String,
    /// Scoped named CTEs prepended before any inline `WITH` clauses in `sql`.
    #[serde(default)]
    pub ctes: Vec<CteSpec>,
    /// Strictly typed parameter bindings (`param_name -> SqlParam`).
    #[serde(default)]
    pub params: BTreeMap<ParamName, SqlParam>,
    /// Execution routing hint (`AutoPushdown`, `ForceDataFusion`, `ForceRemote`, `DistributedFlight`).
    #[serde(default)]
    pub execution_policy: ExecutionPolicy,
    /// Optional query-wide bitemporal slice applied to every registered bitemporal table in this query.
    #[serde(default)]
    pub bitemporal_slice: Option<BitemporalSlice>,
    /// Per-table bitemporal slice overrides keyed by canonical logical ref (`ref.foo`, `src.cat.sch.tbl`).
    #[serde(default)]
    pub table_slices: BTreeMap<String, BitemporalSlice>,
    /// Optional materialization target (default `Ephemeral` = read-only query).
    #[serde(default)]
    pub materialization: Materialization,
    /// Explicit DML opt-in (must be `false` for `ReadOnlySql` queries).
    #[serde(default)]
    pub allow_dml: bool,
}

impl SqlQuerySpec {
    #[must_use]
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            ctes: Vec::new(),
            params: BTreeMap::new(),
            execution_policy: ExecutionPolicy::AutoPushdown,
            bitemporal_slice: None,
            table_slices: BTreeMap::new(),
            materialization: Materialization::Ephemeral,
            allow_dml: false,
        }
    }

    pub fn bind(mut self, name: impl AsRef<str>, value: SqlParam) -> Result<Self, SqlError> {
        let key = ParamName::parse(name)?;
        self.params.insert(key, value);
        Ok(self)
    }

    pub fn with_cte(mut self, name: impl Into<String>, query: Self) -> Result<Self, SqlError> {
        let ident = Ident::parse(name)?;
        self.ctes.push(CteSpec { name: ident, query });
        Ok(self)
    }

    #[must_use]
    pub fn with_bitemporal_slice(mut self, slice: BitemporalSlice) -> Self {
        self.bitemporal_slice = Some(slice);
        self
    }

    #[must_use]
    pub fn with_execution_policy(mut self, policy: ExecutionPolicy) -> Self {
        self.execution_policy = policy;
        self
    }

    #[must_use]
    pub fn with_materialization(mut self, mat: Materialization) -> Self {
        self.materialization = mat;
        self
    }
}

/// Environment, catalog, bitemporal schema, and Cedar RLS context supplied at SQL compilation time.
#[derive(Debug, Clone, Default)]
pub struct SqlCompileContext {
    pub dialect: SqlDialect,
    /// Logical environment / branch name (`prod`, `dev_alice`, `wap_stage_42`).
    pub env: String,
    /// Physical table mappings for `ref.<model_id>` (`model_id -> physical table name`).
    pub model_targets: BTreeMap<ModelId, String>,
    /// Ephemeral upstream model SQL definitions automatically inlined as top-level CTEs.
    pub ephemeral_models: BTreeMap<ModelId, SqlQuerySpec>,
    /// Physical table mappings for `src.<cat>.<sch>.<table>` (`canonical_key -> physical sql ref`).
    pub source_targets: BTreeMap<String, String>,
    /// Physical/MemTable aliases for upstream `step.<node_id>` Flow outputs (`step_id -> table name`).
    pub step_targets: BTreeMap<String, String>,
    /// Registered bitemporal schemas keyed by canonical logical ref (`ref.foo` or `src.cat.sch.tbl`).
    pub bitemporal_schemas: BTreeMap<String, BitemporalSchema>,
    /// Optional default bitemporal slice applied when a bitemporal table is queried without an explicit slice.
    pub default_bitemporal_slice: Option<BitemporalSlice>,
    /// Cedar Row-Level Security (RLS) predicates keyed by canonical logical ref (`ref.foo` / `src.*`).
    pub cedar_rls_predicates: BTreeMap<String, String>,
}

/// Extracted provenance & lineage trace for a single logical table reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledTableProvenance {
    pub logical_ref: LogicalTableRef,
    pub canonical_key: String,
    pub resolved_sql_target: String,
    pub bitemporal_sliced: bool,
    pub cedar_rls_applied: bool,
}

/// Fully compiled, injection-free, dialect-normalized SQL plan ready for `DataFusion`,
/// remote warehouse pushdown, or Arrow Flight worker dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledSqlPlan {
    pub dialect: SqlDialect,
    pub rendered_sql: String,
    pub ast_sha256: String,
    pub mutation_safety: SqlMutationSafety,
    pub execution_policy: ExecutionPolicy,
    pub table_provenance: Vec<CompiledTableProvenance>,
    pub referenced_models: Vec<ModelId>,
    pub referenced_steps: Vec<String>,
    pub referenced_sources: Vec<String>,
    pub local_roc_udfs: Vec<String>,
}

/// Lightweight AST inspection result (used by `ModelGraph` before full compilation).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedSqlRefs {
    pub model_refs: BTreeSet<ModelId>,
    pub step_refs: BTreeSet<String>,
    pub source_refs: BTreeSet<String>,
    pub param_names: BTreeSet<ParamName>,
    pub local_roc_udfs: BTreeSet<String>,
}

/// Parses a single SQL statement using the target dialect parser and enforces read-only rules when `!allow_dml`.
pub fn parse_single_statement(
    sql: &str,
    dialect: SqlDialect,
    allow_dml: bool,
) -> Result<Statement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err(SqlError::InvalidSpec("SQL query cannot be empty".to_owned()));
    }
    let stmts = match dialect {
        SqlDialect::PostgreSql => Parser::parse_sql(&PostgreSqlDialect {}, trimmed),
        SqlDialect::Databricks => Parser::parse_sql(&DatabricksDialect {}, trimmed),
        SqlDialect::Snowflake => Parser::parse_sql(&SnowflakeDialect {}, trimmed),
        SqlDialect::DataFusion => Parser::parse_sql(&GenericDialect {}, trimmed),
    }
    .map_err(|e| SqlError::Parse {
        dialect: dialect.as_str().to_owned(),
        message: e.to_string(),
    })?;

    if stmts.len() != 1 {
        return Err(SqlError::InvalidSpec(format!(
            "expected exactly 1 SQL statement, found {}",
            stmts.len()
        )));
    }
    let stmt = stmts.into_iter().next().expect("checked len == 1");
    if !allow_dml && !matches!(stmt, Statement::Query(_) | Statement::Explain { .. }) {
        let kind = stmt.to_string().split_whitespace().next().unwrap_or("UNKNOWN").to_owned();
        return Err(SqlError::ReadOnlyViolation(kind));
    }
    Ok(stmt)
}

struct RefExtractor {
    refs: ExtractedSqlRefs,
}

impl Visitor for RefExtractor {
    type Break = ();

    fn pre_visit_table_factor(&mut self, table_factor: &TableFactor) -> ControlFlow<Self::Break> {
        if let TableFactor::Table { name, .. } = table_factor {
            let parts: Vec<String> = name.0.iter().map(ToString::to_string).collect();
            match LogicalTableRef::from_object_parts(&parts) {
                LogicalTableRef::ModelRef { model_id } => {
                    self.refs.model_refs.insert(model_id);
                }
                LogicalTableRef::FlowStepRef { step_id } => {
                    self.refs.step_refs.insert(step_id);
                }
                LogicalTableRef::SourceRef { .. } => {
                    self.refs
                        .source_refs
                        .insert(LogicalTableRef::from_object_parts(&parts).canonical_key());
                }
                LogicalTableRef::Direct { .. } => {}
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        match expr {
            Expr::Value(v) => {
                if let Value::Placeholder(raw) = &v.value
                    && let Ok(pname) = ParamName::parse(raw)
                {
                    self.refs.param_names.insert(pname);
                }
            }
            Expr::Function(func) => {
                let fname = func.name.to_string().to_ascii_lowercase();
                if fname.starts_with("roc_") {
                    self.refs.local_roc_udfs.insert(fname);
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Statically extracts all `ref.*`, `src.*`, `step.*`, `:param`, and `roc_*` UDF references
/// from a [`SqlQuerySpec`] (including all nested `with_cte` CTEs).
pub fn extract_sql_refs(spec: &SqlQuerySpec, dialect: SqlDialect) -> Result<ExtractedSqlRefs, SqlError> {
    let mut combined = ExtractedSqlRefs::default();
    for cte in &spec.ctes {
        let sub = extract_sql_refs(&cte.query, dialect)?;
        combined.model_refs.extend(sub.model_refs);
        combined.step_refs.extend(sub.step_refs);
        combined.source_refs.extend(sub.source_refs);
        combined.local_roc_udfs.extend(sub.local_roc_udfs);
    }
    let stmt = parse_single_statement(&spec.sql, dialect, spec.allow_dml)?;
    let mut visitor = RefExtractor {
        refs: ExtractedSqlRefs::default(),
    };
    let _ = stmt.visit(&mut visitor);
    combined.model_refs.extend(visitor.refs.model_refs);
    combined.step_refs.extend(visitor.refs.step_refs);
    combined.source_refs.extend(visitor.refs.source_refs);
    combined.param_names.extend(visitor.refs.param_names);
    combined.local_roc_udfs.extend(visitor.refs.local_roc_udfs);
    Ok(combined)
}

/// Compiles a [`SqlQuerySpec`] under a [`SqlCompileContext`] into a validated, injection-free
/// [`CompiledSqlPlan`] with:
/// - recursive CTE compilation & parameter scoping (zero parameter collisions),
/// - automatic `Ephemeral` model CTE inlining,
/// - `ref.*`, `src.*`, and `step.*` rewriting,
/// - bitemporal slice & Cedar RLS pushdown predicate injection, and
/// - safe typed parameter & list expansion (`IN (:list)`).
pub fn compile_sql_query(
    spec: &SqlQuerySpec,
    ctx: &SqlCompileContext,
) -> Result<CompiledSqlPlan, SqlError> {
    let mut provenance_map: BTreeMap<String, CompiledTableProvenance> = BTreeMap::new();
    let mut all_models: BTreeSet<ModelId> = BTreeSet::new();
    let mut all_steps: BTreeSet<String> = BTreeSet::new();
    let mut all_sources: BTreeSet<String> = BTreeSet::new();
    let mut all_udfs: BTreeSet<String> = BTreeSet::new();
    let mut inlined_ephemerals: BTreeSet<ModelId> = BTreeSet::new();
    let mut hoisted_ctes: Vec<Cte> = Vec::new();

    let rendered_stmt = compile_query_recursive(
        spec,
        ctx,
        &mut hoisted_ctes,
        &mut inlined_ephemerals,
        &mut provenance_map,
        &mut all_models,
        &mut all_steps,
        &mut all_sources,
        &mut all_udfs,
        0,
    )?;

    let final_stmt = attach_hoisted_ctes(rendered_stmt, hoisted_ctes)?;
    let rendered_sql = final_stmt.to_string();
    let ast_sha256 = sha256_hex(format!("{}:{rendered_sql}", ctx.dialect.as_str()).as_bytes());

    Ok(CompiledSqlPlan {
        dialect: ctx.dialect,
        rendered_sql,
        ast_sha256,
        mutation_safety: spec.materialization.mutation_safety(),
        execution_policy: spec.execution_policy,
        table_provenance: provenance_map.into_values().collect(),
        referenced_models: all_models.into_iter().collect(),
        referenced_steps: all_steps.into_iter().collect(),
        referenced_sources: all_sources.into_iter().collect(),
        local_roc_udfs: all_udfs.into_iter().collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_query_recursive(
    spec: &SqlQuerySpec,
    ctx: &SqlCompileContext,
    hoisted_ctes: &mut Vec<Cte>,
    inlined_ephemerals: &mut BTreeSet<ModelId>,
    provenance_map: &mut BTreeMap<String, CompiledTableProvenance>,
    all_models: &mut BTreeSet<ModelId>,
    all_steps: &mut BTreeSet<String>,
    all_sources: &mut BTreeSet<String>,
    all_udfs: &mut BTreeSet<String>,
    depth: usize,
) -> Result<Statement, SqlError> {
    if depth > 24 {
        return Err(SqlError::CyclicModelGraph(
            "maximum CTE/ephemeral model nesting depth (24) exceeded".to_owned(),
        ));
    }

    // 1. Compile explicitly attached CTEs first (each with its own scoped parameter bindings!)
    for cte_spec in &spec.ctes {
        let cte_stmt = compile_query_recursive(
            &cte_spec.query,
            ctx,
            hoisted_ctes,
            inlined_ephemerals,
            provenance_map,
            all_models,
            all_steps,
            all_sources,
            all_udfs,
            depth + 1,
        )?;
        let Statement::Query(cte_query) = cte_stmt else {
            return Err(SqlError::InvalidSpec(format!(
                "CTE `{}` must be a SELECT query",
                cte_spec.name
            )));
        };
        hoisted_ctes.push(build_cte(&cte_spec.name, *cte_query));
    }

    // 2. Inspect refs in this query and inline any referenced `Ephemeral` models as top-level CTEs
    let extracted = extract_sql_refs(spec, ctx.dialect)?;
    all_udfs.extend(extracted.local_roc_udfs);
    for m_id in &extracted.model_refs {
        all_models.insert(m_id.clone());
        if let Some(ephem_spec) = ctx.ephemeral_models.get(m_id)
            && inlined_ephemerals.insert(m_id.clone())
        {
            let ephem_stmt = compile_query_recursive(
                ephem_spec,
                ctx,
                hoisted_ctes,
                inlined_ephemerals,
                provenance_map,
                all_models,
                all_steps,
                all_sources,
                all_udfs,
                depth + 1,
            )?;
            let Statement::Query(ephem_query) = ephem_stmt else {
                return Err(SqlError::InvalidSpec(format!(
                    "ephemeral model `{m_id}` must be a SELECT query"
                )));
            };
            let cte_name = Ident::parse(format!("__ref_{}", m_id.as_str()))?;
            hoisted_ctes.push(build_cte(&cte_name, *ephem_query));
        }
    }
    all_steps.extend(extracted.step_refs);
    all_sources.extend(extracted.source_refs);

    // 3. Parse AST, substitute typed parameters (zero injection), and rewrite table factors
    let mut stmt = parse_single_statement(&spec.sql, ctx.dialect, spec.allow_dml)?;
    let rewritten_sql = substitute_and_rewrite_statement(
        &mut stmt,
        spec,
        ctx,
        provenance_map,
    )?;

    parse_single_statement(&rewritten_sql, ctx.dialect, spec.allow_dml)
}

fn build_cte(name: &Ident, query: Query) -> Cte {
    Cte {
        alias: TableAlias {
            explicit: false,
            name: sqlparser::ast::Ident::new(name.as_str()),
            columns: Vec::new(),
            at: None,
        },
        query: Box::new(query),
        from: None,
        materialized: None::<CteAsMaterialized>,
        closing_paren_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
    }
}

fn attach_hoisted_ctes(mut stmt: Statement, hoisted: Vec<Cte>) -> Result<Statement, SqlError> {
    if hoisted.is_empty() {
        return Ok(stmt);
    }
    if let Statement::Query(ref mut q) = stmt {
        if let Some(existing_with) = &mut q.with {
            let mut merged = hoisted;
            merged.append(&mut existing_with.cte_tables);
            existing_with.cte_tables = merged;
        } else {
            q.with = Some(With {
                with_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
                recursive: false,
                cte_tables: hoisted,
            });
        }
        return Ok(stmt);
    }
    Err(SqlError::InvalidSpec(
        "CTEs can only be attached to SELECT queries".to_owned(),
    ))
}

fn substitute_and_rewrite_statement(
    stmt: &mut Statement,
    spec: &SqlQuerySpec,
    ctx: &SqlCompileContext,
    provenance_map: &mut BTreeMap<String, CompiledTableProvenance>,
) -> Result<String, SqlError> {
    // Step A: Rewrite logical table factors (`ref.*`, `src.*`, `step.*`) and inject
    // bitemporal + Cedar RLS subqueries directly into the AST!
    if let Statement::Query(q) = stmt {
        rewrite_query_tables(q, spec, ctx, provenance_map)?;
    }

    // Step B: Verify every `:param` placeholder in the AST has a bound typed `SqlParam`
    let mut param_check = RefExtractor {
        refs: ExtractedSqlRefs::default(),
    };
    let _ = stmt.visit(&mut param_check);
    for pname in &param_check.refs.param_names {
        if !spec.params.contains_key(pname) {
            return Err(SqlError::UnboundParameter(pname.as_str().to_owned()));
        }
    }

    // Step C: Safely replace `:param` tokens outside string literals with dialect-escaped literals
    let raw = stmt.to_string();
    replace_named_params_safely(&raw, &spec.params, ctx.dialect)
}

fn rewrite_query_tables(
    q: &mut Query,
    spec: &SqlQuerySpec,
    ctx: &SqlCompileContext,
    provenance_map: &mut BTreeMap<String, CompiledTableProvenance>,
) -> Result<(), SqlError> {
    if let Some(with) = &mut q.with {
        for cte in &mut with.cte_tables {
            rewrite_query_tables(&mut cte.query, spec, ctx, provenance_map)?;
        }
    }
    rewrite_set_expr(&mut q.body, spec, ctx, provenance_map)
}

fn rewrite_set_expr(
    body: &mut SetExpr,
    spec: &SqlQuerySpec,
    ctx: &SqlCompileContext,
    provenance_map: &mut BTreeMap<String, CompiledTableProvenance>,
) -> Result<(), SqlError> {
    match body {
        SetExpr::Select(sel) => {
            for twj in &mut sel.from {
                rewrite_table_factor(&mut twj.relation, spec, ctx, provenance_map)?;
                for join in &mut twj.joins {
                    rewrite_table_factor(&mut join.relation, spec, ctx, provenance_map)?;
                }
            }
            Ok(())
        }
        SetExpr::Query(sub) => rewrite_query_tables(sub, spec, ctx, provenance_map),
        SetExpr::SetOperation { left, right, .. } => {
            rewrite_set_expr(left, spec, ctx, provenance_map)?;
            rewrite_set_expr(right, spec, ctx, provenance_map)
        }
        _ => Ok(()),
    }
}

fn rewrite_table_factor(
    tf: &mut TableFactor,
    spec: &SqlQuerySpec,
    ctx: &SqlCompileContext,
    provenance_map: &mut BTreeMap<String, CompiledTableProvenance>,
) -> Result<(), SqlError> {
    match tf {
        TableFactor::Derived { subquery, .. } => {
            rewrite_query_tables(subquery, spec, ctx, provenance_map)
        }
        TableFactor::NestedJoin { table_with_joins, .. } => {
            rewrite_table_factor(&mut table_with_joins.relation, spec, ctx, provenance_map)?;
            for join in &mut table_with_joins.joins {
                rewrite_table_factor(&mut join.relation, spec, ctx, provenance_map)?;
            }
            Ok(())
        }
        TableFactor::Table { name, alias, .. } => {
            let parts: Vec<String> = name.0.iter().map(ToString::to_string).collect();
            let logical = LogicalTableRef::from_object_parts(&parts);
            let canonical_key = logical.canonical_key();

            let resolved_target = match &logical {
                LogicalTableRef::ModelRef { model_id } => {
                    if ctx.ephemeral_models.contains_key(model_id) {
                        format!("__ref_{}", model_id.as_str())
                    } else if let Some(target) = ctx.model_targets.get(model_id) {
                        target.clone()
                    } else if !ctx.env.is_empty() && ctx.env != "prod" {
                        format!("{}.{}", ctx.env, model_id.as_str())
                    } else {
                        model_id.as_str().to_owned()
                    }
                }
                LogicalTableRef::FlowStepRef { step_id } => ctx
                    .step_targets
                    .get(step_id)
                    .cloned()
                    .unwrap_or_else(|| format!("__step_{step_id}")),
                LogicalTableRef::SourceRef {
                    catalog,
                    schema,
                    table,
                } => ctx.source_targets.get(&canonical_key).cloned().unwrap_or_else(|| match schema {
                    Some(s) => format!("{catalog}.{s}.{table}"),
                    None => format!("{catalog}.{table}"),
                }),
                LogicalTableRef::Direct { .. } => return Ok(()),
            };

            // Determine any bitemporal slice & Cedar RLS predicate to push down onto this scan
            let mut guard_preds = Vec::new();
            let mut bitemporal_sliced = false;
            if let Some(bt_schema) = ctx.bitemporal_schemas.get(&canonical_key) {
                let active_slice = spec
                    .table_slices
                    .get(&canonical_key)
                    .or(spec.bitemporal_slice.as_ref())
                    .or(ctx.default_bitemporal_slice.as_ref());
                if let Some(slice) = active_slice {
                    let pred = compile_bitemporal_predicate(bt_schema, slice, None, ctx.dialect)?;
                    guard_preds.push(format!("({pred})"));
                    bitemporal_sliced = true;
                }
            }

            let mut cedar_rls_applied = false;
            if let Some(rls) = ctx.cedar_rls_predicates.get(&canonical_key)
                && !rls.trim().is_empty()
            {
                guard_preds.push(format!("({rls})"));
                cedar_rls_applied = true;
            }

            provenance_map.insert(
                canonical_key.clone(),
                CompiledTableProvenance {
                    logical_ref: logical.clone(),
                    canonical_key,
                    resolved_sql_target: resolved_target.clone(),
                    bitemporal_sliced,
                    cedar_rls_applied,
                },
            );

            if guard_preds.is_empty() {
                // Simple in-place ObjectName rewrite
                let new_parts: Vec<ObjectNamePart> = resolved_target
                    .split('.')
                    .map(|p| ObjectNamePart::Identifier(sqlparser::ast::Ident::new(p)))
                    .collect();
                *name = ObjectName(new_parts);
            } else {
                // Wrap into a pushed-down filtered derived subquery preserving the outer alias!
                let default_alias = match &logical {
                    LogicalTableRef::ModelRef { model_id } => model_id.as_str().to_owned(),
                    LogicalTableRef::FlowStepRef { step_id } => step_id.clone(),
                    LogicalTableRef::SourceRef { table, .. } => table.clone(),
                    LogicalTableRef::Direct { parts } => {
                        parts.last().cloned().unwrap_or_else(|| "t".to_owned())
                    }
                };
                let preserved_alias = alias.clone().or_else(|| {
                    Some(TableAlias {
                        explicit: false,
                        name: sqlparser::ast::Ident::new(default_alias),
                        columns: Vec::new(),
                        at: None,
                    })
                });
                let sub_sql = format!(
                    "SELECT * FROM {resolved_target} WHERE {}",
                    guard_preds.join(" AND ")
                );
                let Statement::Query(subq) = parse_single_statement(&sub_sql, ctx.dialect, false)?
                else {
                    return Err(SqlError::InvalidSpec(
                        "failed to build filtered subquery".to_owned(),
                    ));
                };
                *tf = TableFactor::Derived {
                    lateral: false,
                    subquery: subq,
                    alias: preserved_alias,
                    sample: None,
                };
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Replaces `:param_name` placeholders outside SQL string literals and comments with safely
/// escaped, dialect-valid literals.
fn replace_named_params_safely(
    sql: &str,
    params: &BTreeMap<ParamName, SqlParam>,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 64);
    let mut i = 0;
    let mut in_single_quote = false;
    let mut in_double_quote = false;

    while i < len {
        let b = bytes[i];
        if in_single_quote {
            out.push(b as char);
            if b == b'\'' {
                if i + 1 < len && bytes[i + 1] == b'\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_single_quote = false;
            }
            i += 1;
            continue;
        }
        if in_double_quote {
            out.push(b as char);
            if b == b'"' {
                in_double_quote = false;
            }
            i += 1;
            continue;
        }

        if b == b'\'' {
            in_single_quote = true;
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double_quote = true;
            out.push('"');
            i += 1;
            continue;
        }

        // Preserve PostgreSQL `::type` casts! Only substitute single `:` followed by ident start.
        if b == b':' {
            if i + 1 < len && bytes[i + 1] == b':' {
                out.push_str("::");
                i += 2;
                continue;
            }
            if i + 1 < len && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') {
                let start = i + 1;
                let mut end = start + 1;
                while end < len && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                let raw_name = &sql[start..end];
                let pname = ParamName::parse(raw_name)?;
                let param = params
                    .get(&pname)
                    .ok_or_else(|| SqlError::UnboundParameter(raw_name.to_owned()))?;
                let lit = param.to_sql_literal(dialect, raw_name)?;
                out.push_str(&lit);
                i = end;
                continue;
            }
        }

        out.push(b as char);
        i += 1;
    }

    Ok(out)
}
