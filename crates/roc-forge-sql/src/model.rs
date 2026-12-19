//! Declarative dbt-free Model DAG validator (typestate Kahn topological sort, static `ref.*`
//! verification, ephemeral CTE inlining, Mermaid lineage) + single-pass fused SQL DQ check
//! & bitemporal invariant SQL compilers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::compiler::{
    CompiledSqlPlan, SqlCompileContext, SqlQuerySpec, compile_sql_query, extract_sql_refs,
};
use crate::temporal::{BITEMPORAL_INFINITY_TS, BitemporalSchema};
use crate::types::{
    ExecutionPolicy, Ident, Materialization, ModelId, SqlDialect, SqlError, escape_sql_string,
};

/// Declarative SQL transformation model (replaces dbt `.sql` + `schema.yml` without Jinja).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelDef {
    pub id: ModelId,
    pub query: SqlQuerySpec,
    pub materialization: Materialization,
    #[serde(default)]
    pub execution_policy: ExecutionPolicy,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub classification: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub layer: Option<String>,
}

impl ModelDef {
    pub fn new(
        id: impl Into<String>,
        query: SqlQuerySpec,
        materialization: Materialization,
    ) -> Result<Self, SqlError> {
        Ok(Self {
            id: ModelId::parse(id)?,
            query,
            materialization,
            execution_policy: ExecutionPolicy::AutoPushdown,
            owner: String::new(),
            classification: "internal".to_owned(),
            description: String::new(),
            tags: Vec::new(),
            layer: None,
        })
    }
}

/// Statically validated, acyclic model execution graph produced via Kahn's topological sort.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidatedModelDag {
    pub name: String,
    pub env: String,
    pub dag_sha256: String,
    /// Parallel topological execution waves (only materialized models; `Ephemeral` models are inlined as CTEs).
    pub execution_waves: Vec<Vec<ModelId>>,
    /// All models in topological order (including `Ephemeral`).
    pub topo_order: Vec<ModelId>,
    /// Upstream `ref.*` dependencies per model.
    pub deps: BTreeMap<ModelId, Vec<ModelId>>,
    /// Fully compiled dialect SQL plans for every non-ephemeral model.
    pub compiled_plans: BTreeMap<ModelId, CompiledSqlPlan>,
    /// Ephemeral model IDs inlined as CTEs into downstream queries.
    pub ephemeral_models: BTreeSet<ModelId>,
    /// Physical target table per materialized model (`model_id -> target_table`).
    #[serde(default)]
    pub model_targets: BTreeMap<ModelId, String>,
}

impl ValidatedModelDag {
    /// Parses all models, validates `ref.*` references and acyclicity, inlines `Ephemeral` models
    /// as CTEs, and compiles every materialized model into a ready-to-run [`CompiledSqlPlan`].
    pub fn compile(
        name: impl Into<String>,
        models: Vec<ModelDef>,
        base_ctx: &SqlCompileContext,
    ) -> Result<Self, SqlError> {
        let name = name.into();
        let mut by_id: BTreeMap<ModelId, ModelDef> = BTreeMap::new();
        for m in models {
            if by_id.contains_key(&m.id) {
                return Err(SqlError::DuplicateModel(m.id.as_str().to_owned()));
            }
            by_id.insert(m.id.clone(), m);
        }

        // Extract `ref.*` edges for every model and verify all targets exist
        let mut deps: BTreeMap<ModelId, Vec<ModelId>> = BTreeMap::new();
        let mut reverse_edges: BTreeMap<ModelId, Vec<ModelId>> = BTreeMap::new();
        let mut indegree: BTreeMap<ModelId, usize> = BTreeMap::new();

        for (id, model) in &by_id {
            let extracted = extract_sql_refs(&model.query, base_ctx.dialect)?;
            let mut m_deps = Vec::new();
            for dep in extracted.model_refs {
                if !by_id.contains_key(&dep) && !base_ctx.model_targets.contains_key(&dep) {
                    return Err(SqlError::UnknownModelRef(dep.as_str().to_owned()));
                }
                if by_id.contains_key(&dep) {
                    m_deps.push(dep.clone());
                    reverse_edges
                        .entry(dep)
                        .or_default()
                        .push(id.clone());
                }
            }
            indegree.insert(id.clone(), m_deps.len());
            deps.insert(id.clone(), m_deps);
        }

        // Kahn's topological sort into parallel waves
        let mut queue: VecDeque<ModelId> = indegree
            .iter()
            .filter(|&(_, &deg)| deg == 0)
            .map(|(k, _)| k.clone())
            .collect();
        let mut topo_order = Vec::with_capacity(by_id.len());
        let mut all_waves: Vec<Vec<ModelId>> = Vec::new();

        while !queue.is_empty() {
            let mut wave: Vec<ModelId> = queue.drain(..).collect();
            wave.sort();
            let mut next_ready = Vec::new();
            for id in &wave {
                topo_order.push(id.clone());
                if let Some(children) = reverse_edges.get(id) {
                    for child in children {
                        if let Some(d) = indegree.get_mut(child) {
                            *d -= 1;
                            if *d == 0 {
                                next_ready.push(child.clone());
                            }
                        }
                    }
                }
            }
            all_waves.push(wave);
            next_ready.sort();
            for r in next_ready {
                queue.push_back(r);
            }
        }

        if topo_order.len() != by_id.len() {
            let remaining: Vec<&str> = by_id
                .keys()
                .filter(|k| !topo_order.contains(k))
                .map(ModelId::as_str)
                .collect();
            return Err(SqlError::CyclicModelGraph(remaining.join(", ")));
        }

        // Build enriched compilation context with model targets, ephemeral CTEs, and bitemporal schemas
        let mut ctx = base_ctx.clone();
        let mut ephemeral_models = BTreeSet::new();
        for (id, model) in &by_id {
            match &model.materialization {
                Materialization::Ephemeral => {
                    ephemeral_models.insert(id.clone());
                    ctx.ephemeral_models.insert(id.clone(), model.query.clone());
                }
                Materialization::Bitemporal { target, schema, .. } => {
                    ctx.model_targets.insert(id.clone(), target.clone());
                    ctx.bitemporal_schemas
                        .insert(format!("ref.{}", id.as_str()), schema.clone());
                }
                other => {
                    if let Some(target) = other.target_table() {
                        ctx.model_targets.insert(id.clone(), target.to_owned());
                    }
                }
            }
        }

        // Compile every materialized model in topological order
        let mut compiled_plans = BTreeMap::new();
        let mut hash_material = format!("model_dag:{name}:env:{}:", ctx.env);
        for id in &topo_order {
            if ephemeral_models.contains(id) {
                continue;
            }
            let model = &by_id[id];
            let mut q = model.query.clone();
            q.materialization = model.materialization.clone();
            q.execution_policy = model.execution_policy;
            let plan = compile_sql_query(&q, &ctx)?;
            hash_material.push_str(id.as_str());
            hash_material.push(':');
            hash_material.push_str(&plan.ast_sha256);
            hash_material.push(';');
            compiled_plans.insert(id.clone(), plan);
        }

        let execution_waves: Vec<Vec<ModelId>> = all_waves
            .into_iter()
            .map(|w| {
                w.into_iter()
                    .filter(|id| !ephemeral_models.contains(id))
                    .collect::<Vec<_>>()
            })
            .filter(|w| !w.is_empty())
            .collect();

        Ok(Self {
            name,
            env: ctx.env,
            dag_sha256: sha256_hex(hash_material.as_bytes()),
            execution_waves,
            topo_order,
            deps,
            compiled_plans,
            ephemeral_models,
            model_targets: ctx.model_targets,
        })
    }

    /// Exports a Mermaid `flowchart LR` lineage diagram of the validated model DAG.
    #[must_use]
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("flowchart LR\n");
        for id in &self.topo_order {
            let tag = if self.ephemeral_models.contains(id) {
                "CTE"
            } else {
                "MODEL"
            };
            out.push_str(&format!("    {}[\"{} ({tag})\"]\n", id.as_str(), id.as_str()));
        }
        for (child, parents) in &self.deps {
            for p in parents {
                out.push_str(&format!("    {} --> {}\n", p.as_str(), child.as_str()));
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Single-Pass Fused SQL DQ Checks & Bitemporal Invariant Audit Compiler
// ---------------------------------------------------------------------------

/// Severity level for a SQL DQ check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlCheckSeverity {
    #[default]
    Critical,
    Warn,
}

/// Composable SQL DQ assertion (`DqSql.*`) that fuses into ONE single-pass projection query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SqlCheckSpec {
    NotNull {
        id: Ident,
        column: Ident,
        severity: SqlCheckSeverity,
    },
    Unique {
        id: Ident,
        columns: Vec<Ident>,
        severity: SqlCheckSeverity,
    },
    Range {
        id: Ident,
        column: Ident,
        min: Option<f64>,
        max: Option<f64>,
        severity: SqlCheckSeverity,
    },
    AcceptedValues {
        id: Ident,
        column: Ident,
        values: Vec<String>,
        severity: SqlCheckSeverity,
    },
    RowPredicate {
        id: Ident,
        predicate_sql: String,
        severity: SqlCheckSeverity,
    },
}

/// Compiles a slice of [`SqlCheckSpec`] assertions into **one single-pass fused SQL query**
/// returning `__total_rows` plus one violation count column per check (zero raw data returned!).
pub fn compile_fused_dq_sql(
    table_ref: &str,
    checks: &[SqlCheckSpec],
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    if checks.is_empty() {
        return Err(SqlError::InvalidSpec(
            "compile_fused_dq_sql requires at least one check".to_owned(),
        ));
    }
    let mut projections = vec!["COUNT(*) AS __total_rows".to_owned()];

    for check in checks {
        match check {
            SqlCheckSpec::NotNull { id, column, .. } => {
                let col = dialect.quote_ident(column);
                projections.push(format!(
                    "SUM(CASE WHEN {col} IS NULL THEN 1 ELSE 0 END) AS {}",
                    dialect.quote_ident(id)
                ));
            }
            SqlCheckSpec::Unique { id, columns, .. } => {
                if columns.is_empty() {
                    return Err(SqlError::InvalidSpec(format!(
                        "unique check `{id}` requires at least one column"
                    )));
                }
                let expr = if columns.len() == 1 {
                    dialect.quote_ident(&columns[0])
                } else {
                    let parts = columns
                        .iter()
                        .map(|c| format!("COALESCE(CAST({} AS VARCHAR), '__NULL__')", dialect.quote_ident(c)))
                        .collect::<Vec<_>>()
                        .join(" || '|' || ");
                    format!("({parts})")
                };
                projections.push(format!(
                    "(COUNT(*) - COUNT(DISTINCT {expr})) AS {}",
                    dialect.quote_ident(id)
                ));
            }
            SqlCheckSpec::Range {
                id,
                column,
                min,
                max,
                ..
            } => {
                let col = dialect.quote_ident(column);
                let mut bounds = Vec::new();
                if let Some(lo) = min {
                    bounds.push(format!("{col} < {lo}"));
                }
                if let Some(hi) = max {
                    bounds.push(format!("{col} > {hi}"));
                }
                if bounds.is_empty() {
                    return Err(SqlError::InvalidSpec(format!(
                        "range check `{id}` requires min and/or max"
                    )));
                }
                projections.push(format!(
                    "SUM(CASE WHEN {col} IS NOT NULL AND ({}) THEN 1 ELSE 0 END) AS {}",
                    bounds.join(" OR "),
                    dialect.quote_ident(id)
                ));
            }
            SqlCheckSpec::AcceptedValues {
                id,
                column,
                values,
                ..
            } => {
                if values.is_empty() {
                    return Err(SqlError::InvalidSpec(format!(
                        "accepted_values check `{id}` cannot be empty"
                    )));
                }
                let col = dialect.quote_ident(column);
                let list = values
                    .iter()
                    .map(|v| escape_sql_string(v))
                    .collect::<Vec<_>>()
                    .join(", ");
                projections.push(format!(
                    "SUM(CASE WHEN {col} IS NOT NULL AND {col} NOT IN ({list}) THEN 1 ELSE 0 END) AS {}",
                    dialect.quote_ident(id)
                ));
            }
            SqlCheckSpec::RowPredicate {
                id, predicate_sql, ..
            } => {
                projections.push(format!(
                    "SUM(CASE WHEN NOT ({predicate_sql}) OR ({predicate_sql}) IS NULL THEN 1 ELSE 0 END) AS {}",
                    dialect.quote_ident(id)
                ));
            }
        }
    }

    Ok(format!(
        "SELECT\n  {}\nFROM {table_ref}",
        projections.join(",\n  ")
    ))
}

/// Compiles a single-pass **Bitemporal Invariants Audit SQL query** verifying:
/// 1. `bad_valid_bounds`: `valid_from >= valid_to`
/// 2. `bad_system_bounds`: `system_from >= system_to`
/// 3. `active_valid_overlaps`: any two active rows (`system_to = INFINITY`) for the same
///    `business_key` with overlapping `[valid_from, valid_to)` intervals!
pub fn compile_bitemporal_invariants_sql(
    table_ref: &str,
    schema: &BitemporalSchema,
    dialect: SqlDialect,
) -> String {
    let vf = dialect.quote_ident(&schema.valid_from_col);
    let vt = dialect.quote_ident(&schema.valid_to_col);
    let sf = dialect.quote_ident(&schema.system_from_col);
    let st = dialect.quote_ident(&schema.system_to_col);
    let part_by = schema
        .business_key
        .iter()
        .map(|k| dialect.quote_ident(k))
        .collect::<Vec<_>>()
        .join(", ");
    let ts_kw = match dialect {
        SqlDialect::PostgreSql => "TIMESTAMPTZ",
        SqlDialect::DataFusion | SqlDialect::Databricks | SqlDialect::Snowflake => "TIMESTAMP",
    };

    format!(
        "WITH __bt_ordered AS (\n  SELECT\n    {vf} AS __vf,\n    {vt} AS __vt,\n    {sf} AS __sf,\n    {st} AS __st,\n    LEAD({vf}) OVER (PARTITION BY {part_by} ORDER BY {vf}, {vt}) AS __next_vf\n  FROM {table_ref}\n  WHERE {st} = {ts_kw} '{BITEMPORAL_INFINITY_TS}'\n),\n__bt_all AS (\n  SELECT\n    COUNT(*) AS total_rows,\n    SUM(CASE WHEN {vf} >= {vt} THEN 1 ELSE 0 END) AS bad_valid_bounds,\n    SUM(CASE WHEN {sf} >= {st} THEN 1 ELSE 0 END) AS bad_system_bounds\n  FROM {table_ref}\n),\n__bt_ov AS (\n  SELECT\n    SUM(CASE WHEN __next_vf IS NOT NULL AND __vt > __next_vf THEN 1 ELSE 0 END) AS active_valid_overlaps\n  FROM __bt_ordered\n)\nSELECT\n  a.total_rows,\n  a.bad_valid_bounds,\n  a.bad_system_bounds,\n  COALESCE(o.active_valid_overlaps, 0) AS active_valid_overlaps\nFROM __bt_all a\nCROSS JOIN __bt_ov o"
    )
}
