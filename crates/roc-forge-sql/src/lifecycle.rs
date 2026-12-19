//! dbt-Grade Data Engineering Lifecycle Primitives:
//! - **Graph Selectors & State-Aware CI**: `--select` (`+model`, `model+`, `+model+`, `tag:foo`,
//!   `layer:gold`, `state:modified`, `state:modified+`) + `--full-refresh` watermark override
//! - **Versioned Seeds (`SeedDef`)**: CSV / inline reference tables with content hashing & dialect SQL
//! - **Source Freshness SLAs (`SourceFreshnessSpec`)**: `warn_after` / `error_after` SQL probes
//! - **Auto-Emitted ODCS v3.1 Contracts**: generates `dxp-domain`-compatible ODCS JSON from `ModelDef`

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::compiler::{CompiledSqlPlan, SqlCompileContext, SqlQuerySpec, compile_sql_query};
use crate::lineage::extract_sql_column_lineage;
use crate::model::{ModelDef, SqlCheckSpec, ValidatedModelDag};
use crate::types::{
    Ident, Materialization, ModelId, ParamName, SqlDialect, SqlError, SqlParam, escape_sql_string,
};

// ---------------------------------------------------------------------------
// 1. Graph Selectors (`--select`) & State-Aware CI (`state:modified+`)
// ---------------------------------------------------------------------------

/// Typed model graph selector (`parse, don't validate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelSelector {
    /// Select all materialized models (`*`).
    All,
    /// Select one exact model (`fct_trades`).
    Exact { model: ModelId },
    /// Select model and all transitive ancestors (`+fct_trades`).
    Upstream { model: ModelId },
    /// Select model and all transitive descendants (`dim_security+`).
    Downstream { model: ModelId },
    /// Select model, all ancestors, and all descendants (`+dim_security+`).
    UpstreamAndDownstream { model: ModelId },
    /// Select all models carrying `tag` (`tag:finance`).
    Tag { tag: String },
    /// Select all models in a Medallion / architectural layer (`layer:gold`).
    Layer { layer: String },
    /// Select models whose `ast_sha256` differs from prior state (`state:modified` or `state:modified+`).
    StateModified { include_downstream: bool },
}

impl ModelSelector {
    /// Parses a single dbt-style selector token (e.g., `+fct_trades`, `dim_sec+`, `tag:gold`,
    /// `layer:silver`, `state:modified+`, `*`).
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(SqlError::InvalidSpec("empty model selector".to_owned()));
        }
        if s == "*" || s.eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        if s.eq_ignore_ascii_case("state:modified") {
            return Ok(Self::StateModified {
                include_downstream: false,
            });
        }
        if s.eq_ignore_ascii_case("state:modified+") {
            return Ok(Self::StateModified {
                include_downstream: true,
            });
        }
        if let Some(tag) = s.strip_prefix("tag:") {
            if tag.trim().is_empty() {
                return Err(SqlError::InvalidSpec("tag: selector requires a value".to_owned()));
            }
            return Ok(Self::Tag {
                tag: tag.trim().to_ascii_lowercase(),
            });
        }
        if let Some(layer) = s.strip_prefix("layer:") {
            if layer.trim().is_empty() {
                return Err(SqlError::InvalidSpec("layer: selector requires a value".to_owned()));
            }
            return Ok(Self::Layer {
                layer: layer.trim().to_ascii_lowercase(),
            });
        }

        let has_up = s.starts_with('+');
        let has_down = s.ends_with('+');
        let core = s.trim_start_matches('+').trim_end_matches('+');
        let model = ModelId::parse(core)?;
        match (has_up, has_down) {
            (true, true) => Ok(Self::UpstreamAndDownstream { model }),
            (true, false) => Ok(Self::Upstream { model }),
            (false, true) => Ok(Self::Downstream { model }),
            (false, false) => Ok(Self::Exact { model }),
        }
    }

    /// Parses a comma- or whitespace-separated list of union selectors.
    pub fn parse_many(expr: &str) -> Result<Vec<Self>, SqlError> {
        let tokens: Vec<&str> = expr
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Ok(vec![Self::All]);
        }
        tokens.into_iter().map(Self::parse).collect()
    }
}

/// Options for selective DAG execution, state-aware CI, and `--full-refresh`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DagSelectionOptions {
    #[serde(default)]
    pub selectors: Vec<ModelSelector>,
    /// When `true`, forces full refresh by resetting watermark params (`:__watermark_lo`, `:__batch_lo`)
    /// to `1900-01-01T00:00:00Z` and marking every selected model for full rebuild.
    #[serde(default)]
    pub full_refresh: bool,
    /// Previous `model_id -> ast_sha256` state snapshot (from `portico_model_watermarks`) used by
    /// `state:modified` / `state:modified+`.
    #[serde(default)]
    pub previous_ast_hashes: BTreeMap<String, String>,
}

/// Result of applying [`DagSelectionOptions`] to a [`ValidatedModelDag`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectedDagPlan {
    pub dag_name: String,
    pub full_refresh: bool,
    /// Selected materialized models organized into topological execution waves.
    pub selected_waves: Vec<Vec<ModelId>>,
    /// Materialized models skipped because they were outside the selector or unchanged.
    pub skipped_models: Vec<ModelId>,
    /// Models whose `ast_sha256` changed relative to `previous_ast_hashes`.
    pub modified_models: Vec<ModelId>,
    /// Compiled SQL plans for selected models (with `--full-refresh` overrides applied if enabled).
    pub selected_plans: BTreeMap<ModelId, CompiledSqlPlan>,
}

/// Evaluates [`ModelSelector`]s and `--full-refresh` against a compiled [`ValidatedModelDag`].
pub fn select_dag_subset(
    dag: &ValidatedModelDag,
    models: &[ModelDef],
    opts: &DagSelectionOptions,
    base_ctx: &SqlCompileContext,
) -> Result<SelectedDagPlan, SqlError> {
    let model_meta: BTreeMap<&ModelId, &ModelDef> = models.iter().map(|m| (&m.id, m)).collect();

    // Build reverse adjacency map (`parent -> children`) for downstream traversal
    let mut children_map: BTreeMap<ModelId, Vec<ModelId>> = BTreeMap::new();
    for (child, parents) in &dag.deps {
        for p in parents {
            children_map.entry(p.clone()).or_default().push(child.clone());
        }
    }

    // Identify modified models compared against `previous_ast_hashes`
    let mut modified_set: BTreeSet<ModelId> = BTreeSet::new();
    for (id, plan) in &dag.compiled_plans {
        let prev = opts.previous_ast_hashes.get(id.as_str());
        if prev.map(String::as_str) != Some(plan.ast_sha256.as_str()) {
            modified_set.insert(id.clone());
        }
    }

    let selectors = if opts.selectors.is_empty() {
        vec![ModelSelector::All]
    } else {
        opts.selectors.clone()
    };

    let mut selected: BTreeSet<ModelId> = BTreeSet::new();
    for sel in &selectors {
        match sel {
            ModelSelector::All => {
                selected.extend(dag.compiled_plans.keys().cloned());
            }
            ModelSelector::Exact { model } => {
                ensure_known_model(dag, model)?;
                selected.insert(model.clone());
            }
            ModelSelector::Upstream { model } => {
                ensure_known_model(dag, model)?;
                collect_ancestors(model, &dag.deps, &mut selected);
            }
            ModelSelector::Downstream { model } => {
                ensure_known_model(dag, model)?;
                collect_descendants(model, &children_map, &mut selected);
            }
            ModelSelector::UpstreamAndDownstream { model } => {
                ensure_known_model(dag, model)?;
                collect_ancestors(model, &dag.deps, &mut selected);
                collect_descendants(model, &children_map, &mut selected);
            }
            ModelSelector::Tag { tag } => {
                for (id, def) in &model_meta {
                    if def.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                        selected.insert((*id).clone());
                    }
                }
            }
            ModelSelector::Layer { layer } => {
                for (id, def) in &model_meta {
                    if def
                        .layer
                        .as_deref()
                        .is_some_and(|l| l.eq_ignore_ascii_case(layer))
                        || def.tags.iter().any(|t| t.eq_ignore_ascii_case(layer))
                    {
                        selected.insert((*id).clone());
                    }
                }
            }
            ModelSelector::StateModified { include_downstream } => {
                for m in &modified_set {
                    if *include_downstream {
                        collect_descendants(m, &children_map, &mut selected);
                    } else {
                        selected.insert(m.clone());
                    }
                }
            }
        }
    }

    // Filter out ephemeral models from runnable selection
    selected.retain(|id| !dag.ephemeral_models.contains(id));

    let selected_waves: Vec<Vec<ModelId>> = dag
        .execution_waves
        .iter()
        .map(|w| {
            w.iter()
                .filter(|id| selected.contains(*id))
                .cloned()
                .collect::<Vec<_>>()
        })
        .filter(|w| !w.is_empty())
        .collect();

    let skipped_models: Vec<ModelId> = dag
        .compiled_plans
        .keys()
        .filter(|id| !selected.contains(*id))
        .cloned()
        .collect();

    // Apply `--full-refresh` override by re-binding watermark/batch lower bounds to epoch
    let mut selected_plans: BTreeMap<ModelId, CompiledSqlPlan> = BTreeMap::new();
    for id in &selected {
        if opts.full_refresh
            && let Some(def) = model_meta.get(id)
        {
            let mut q = def.query.clone();
            q.materialization = def.materialization.clone();
            q.execution_policy = def.execution_policy;
            if q.sql.contains(":__watermark_lo") {
                q = q.bind(
                    "__watermark_lo",
                    SqlParam::Timestamp("1900-01-01T00:00:00Z".to_owned()),
                )?;
            }
            if q.sql.contains(":__batch_lo") {
                q = q.bind(
                    "__batch_lo",
                    SqlParam::Timestamp("1900-01-01T00:00:00Z".to_owned()),
                )?;
            }
            let batch_hi_key = ParamName::parse("__batch_hi")?;
            if q.sql.contains(":__batch_hi") && !q.params.contains_key(&batch_hi_key) {
                q = q.bind(
                    "__batch_hi",
                    SqlParam::Timestamp("9999-12-31T00:00:00Z".to_owned()),
                )?;
            }
            // Build enriched ctx with targets from full DAG
            let mut ctx = base_ctx.clone();
            for m in models {
                match &m.materialization {
                    Materialization::Ephemeral => {
                        ctx.ephemeral_models.insert(m.id.clone(), m.query.clone());
                    }
                    other => {
                        if let Some(t) = other.target_table() {
                            ctx.model_targets.insert(m.id.clone(), t.to_owned());
                        }
                    }
                }
            }
            selected_plans.insert(id.clone(), compile_sql_query(&q, &ctx)?);
        } else if let Some(plan) = dag.compiled_plans.get(id) {
            selected_plans.insert(id.clone(), plan.clone());
        }
    }

    Ok(SelectedDagPlan {
        dag_name: dag.name.clone(),
        full_refresh: opts.full_refresh,
        selected_waves,
        skipped_models,
        modified_models: modified_set.into_iter().collect(),
        selected_plans,
    })
}

fn ensure_known_model(dag: &ValidatedModelDag, model: &ModelId) -> Result<(), SqlError> {
    if !dag.topo_order.contains(model) {
        return Err(SqlError::UnknownModelRef(model.as_str().to_owned()));
    }
    Ok(())
}

fn collect_ancestors(
    start: &ModelId,
    deps: &BTreeMap<ModelId, Vec<ModelId>>,
    out: &mut BTreeSet<ModelId>,
) {
    let mut q = VecDeque::new();
    q.push_back(start.clone());
    while let Some(cur) = q.pop_front() {
        if out.insert(cur.clone())
            && let Some(parents) = deps.get(&cur)
        {
            for p in parents {
                q.push_back(p.clone());
            }
        }
    }
}

fn collect_descendants(
    start: &ModelId,
    children_map: &BTreeMap<ModelId, Vec<ModelId>>,
    out: &mut BTreeSet<ModelId>,
) {
    let mut q = VecDeque::new();
    q.push_back(start.clone());
    while let Some(cur) = q.pop_front() {
        if out.insert(cur.clone())
            && let Some(children) = children_map.get(&cur)
        {
            for c in children {
                q.push_back(c.clone());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Versioned Seeds (`Model.seed`)
// ---------------------------------------------------------------------------

/// Typed column definition for a version-controlled reference seed table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedColumnSpec {
    pub name: Ident,
    /// Logical SQL type (`VARCHAR`, `BIGINT`, `DOUBLE`, `BOOLEAN`, `DATE`).
    #[serde(default = "default_varchar")]
    pub data_type: String,
}

fn default_varchar() -> String {
    "VARCHAR".to_owned()
}

/// Declarative version-controlled reference seed (replaces `dbt seed` with content hashing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedDef {
    pub id: String,
    pub target: String,
    pub columns: Vec<SeedColumnSpec>,
    pub rows: Vec<Vec<String>>,
    #[serde(default)]
    pub unique_key: Vec<Ident>,
    #[serde(default)]
    pub owner: String,
}

/// Compiled Seed model + content hash + DDL for idempotent reference-table materialization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledSeedModel {
    pub model: ModelDef,
    pub content_sha256: String,
    pub create_table_ddl: String,
    pub row_count: usize,
}

impl SeedDef {
    /// Parses a simple RFC-4180 CSV string (header row + data rows) into a [`SeedDef`].
    pub fn from_csv(
        id: impl Into<String>,
        target: impl Into<String>,
        csv_text: &str,
        column_types: &BTreeMap<String, String>,
        unique_key: Vec<Ident>,
    ) -> Result<Self, SqlError> {
        let mut lines = csv_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty());
        let header_line = lines.next().ok_or_else(|| {
            SqlError::InvalidSpec("seed CSV requires a header line".to_owned())
        })?;
        let headers = parse_csv_row(header_line);
        if headers.is_empty() {
            return Err(SqlError::InvalidSpec(
                "seed CSV header has zero columns".to_owned(),
            ));
        }
        let columns: Vec<SeedColumnSpec> = headers
            .iter()
            .map(|h| {
                let name = Ident::parse(h)?;
                let data_type = column_types
                    .get(h)
                    .cloned()
                    .unwrap_or_else(|| "VARCHAR".to_owned());
                Ok(SeedColumnSpec { name, data_type })
            })
            .collect::<Result<Vec<_>, SqlError>>()?;

        let mut rows = Vec::new();
        for (line_idx, line) in lines.enumerate() {
            let cells = parse_csv_row(line);
            if cells.len() != columns.len() {
                return Err(SqlError::InvalidSpec(format!(
                    "seed CSV row {} has {} cells, expected {}",
                    line_idx + 2,
                    cells.len(),
                    columns.len()
                )));
            }
            rows.push(cells);
        }

        Ok(Self {
            id: id.into(),
            target: target.into(),
            columns,
            rows,
            unique_key,
            owner: String::new(),
        })
    }
}

/// Compiles a [`SeedDef`] into a content-hashed [`ModelDef`] (`SELECT ... UNION ALL`) + DDL.
pub fn compile_seed_model(
    seed: &SeedDef,
    dialect: SqlDialect,
) -> Result<CompiledSeedModel, SqlError> {
    if seed.columns.is_empty() {
        return Err(SqlError::InvalidSpec(
            "seed requires at least one column".to_owned(),
        ));
    }
    if seed.rows.is_empty() {
        return Err(SqlError::InvalidSpec(
            "seed requires at least one row".to_owned(),
        ));
    }

    let mut hash_input = format!("seed:{}:{}:", seed.id, seed.target);
    for col in &seed.columns {
        hash_input.push_str(col.name.as_str());
        hash_input.push(':');
        hash_input.push_str(&col.data_type);
        hash_input.push(',');
    }

    let mut row_selects = Vec::with_capacity(seed.rows.len());
    for (r_idx, row) in seed.rows.iter().enumerate() {
        if row.len() != seed.columns.len() {
            return Err(SqlError::InvalidSpec(format!(
                "seed row {r_idx} has {} values, expected {}",
                row.len(),
                seed.columns.len()
            )));
        }
        let mut exprs = Vec::with_capacity(seed.columns.len());
        for (col, val) in seed.columns.iter().zip(row.iter()) {
            hash_input.push_str(val);
            hash_input.push('\x1F');
            let literal = format_seed_literal(val, &col.data_type);
            if r_idx == 0 {
                exprs.push(format!("{literal} AS {}", dialect.quote_ident(&col.name)));
            } else {
                exprs.push(literal);
            }
        }
        hash_input.push('\n');
        row_selects.push(format!("SELECT {}", exprs.join(", ")));
    }

    let sql = row_selects.join("\nUNION ALL\n");
    let mut model = ModelDef::new(
        seed.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Table {
            target: seed.target.clone(),
        },
    )?;
    model.owner.clone_from(&seed.owner);
    model.tags.push("seed".to_owned());

    let ddl_cols: Vec<String> = seed
        .columns
        .iter()
        .map(|c| format!("{} {}", dialect.quote_ident(&c.name), c.data_type))
        .collect();
    let create_table_ddl = format!(
        "CREATE TABLE IF NOT EXISTS {} (\n  {}\n);",
        seed.target,
        ddl_cols.join(",\n  ")
    );

    Ok(CompiledSeedModel {
        model,
        content_sha256: sha256_hex(hash_input.as_bytes()),
        create_table_ddl,
        row_count: seed.rows.len(),
    })
}

fn format_seed_literal(raw: &str, data_type: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return format!("CAST(NULL AS {data_type})");
    }
    match data_type.to_ascii_uppercase().as_str() {
        "BIGINT" | "INT" | "INTEGER" | "SMALLINT" => {
            if trimmed.parse::<i64>().is_ok() {
                trimmed.to_owned()
            } else {
                format!("CAST({} AS {data_type})", escape_sql_string(trimmed))
            }
        }
        "DOUBLE" | "FLOAT" | "NUMERIC" | "DECIMAL" => {
            if trimmed.parse::<f64>().is_ok() {
                trimmed.to_owned()
            } else {
                format!("CAST({} AS {data_type})", escape_sql_string(trimmed))
            }
        }
        "BOOLEAN" | "BOOL" => {
            if trimmed.eq_ignore_ascii_case("true") || trimmed == "1" {
                "TRUE".to_owned()
            } else {
                "FALSE".to_owned()
            }
        }
        "DATE" => format!("DATE {}", escape_sql_string(trimmed)),
        "TIMESTAMP" | "TIMESTAMPTZ" => format!("TIMESTAMP {}", escape_sql_string(trimmed)),
        _ => escape_sql_string(trimmed),
    }
}

fn parse_csv_row(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                cells.push(cur.trim().to_owned());
                cur.clear();
            }
            other => cur.push(other),
        }
    }
    cells.push(cur.trim().to_owned());
    cells
}

// ---------------------------------------------------------------------------
// 3. Source Freshness SLAs (`Model.freshness_probe`)
// ---------------------------------------------------------------------------

/// Source freshness SLA specification (`warn_after` / `error_after`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFreshnessSpec {
    pub source_id: String,
    pub table_ref: String,
    pub loaded_at_col: Ident,
    pub warn_after_secs: u64,
    pub error_after_secs: u64,
    #[serde(default)]
    pub filter_sql: Option<String>,
}

/// Freshness SLA evaluation status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessStatus {
    Pass,
    Warn,
    Error,
    MissingData,
}

/// Evaluation report for one source freshness check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshnessReport {
    pub source_id: String,
    pub table_ref: String,
    pub status: FreshnessStatus,
    pub lag_secs: Option<u64>,
    pub warn_after_secs: u64,
    pub error_after_secs: u64,
    pub probe_sql: String,
}

/// Compiles a lightweight metadata freshness probe query returning `max_loaded_at` and `row_count`.
#[must_use]
pub fn compile_source_freshness_sql(spec: &SourceFreshnessSpec, dialect: SqlDialect) -> String {
    let col = dialect.quote_ident(&spec.loaded_at_col);
    let where_sql = spec
        .filter_sql
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|f| format!("\nWHERE {f}"))
        .unwrap_or_default();
    format!(
        "SELECT\n  MAX({col}) AS max_loaded_at,\n  COUNT(*) AS row_count\nFROM {}{where_sql}",
        spec.table_ref
    )
}

/// Evaluates observed `max_loaded_at_unix` against the source's SLA thresholds.
#[must_use]
pub fn evaluate_freshness_sla(
    spec: &SourceFreshnessSpec,
    max_loaded_at_unix: Option<u64>,
    now_unix: u64,
    dialect: SqlDialect,
) -> FreshnessReport {
    let probe_sql = compile_source_freshness_sql(spec, dialect);
    let Some(max_ts) = max_loaded_at_unix else {
        return FreshnessReport {
            source_id: spec.source_id.clone(),
            table_ref: spec.table_ref.clone(),
            status: FreshnessStatus::MissingData,
            lag_secs: None,
            warn_after_secs: spec.warn_after_secs,
            error_after_secs: spec.error_after_secs,
            probe_sql,
        };
    };
    let lag = now_unix.saturating_sub(max_ts);
    let status = if lag >= spec.error_after_secs {
        FreshnessStatus::Error
    } else if lag >= spec.warn_after_secs {
        FreshnessStatus::Warn
    } else {
        FreshnessStatus::Pass
    };
    FreshnessReport {
        source_id: spec.source_id.clone(),
        table_ref: spec.table_ref.clone(),
        status,
        lag_secs: Some(lag),
        warn_after_secs: spec.warn_after_secs,
        error_after_secs: spec.error_after_secs,
        probe_sql,
    }
}

// ---------------------------------------------------------------------------
// 4. Auto-Emitted ODCS v3.1 Contract JSON (`Model.to_odcs`)
// ---------------------------------------------------------------------------

/// Automatically generates an Open Data Contract Standard (ODCS v3.1.0) JSON document directly
/// from a compiled [`ModelDef`] and its associated [`SqlCheckSpec`]s.
pub fn export_model_to_odcs_json(
    model: &ModelDef,
    checks: &[SqlCheckSpec],
    dialect: SqlDialect,
) -> Result<JsonValue, SqlError> {
    let lineage = extract_sql_column_lineage(&model.id, &model.query.sql, dialect)
        .unwrap_or_else(|_| crate::lineage::ModelColumnLineage {
            model_id: model.id.clone(),
            columns: Vec::new(),
        });

    let properties: Vec<JsonValue> = lineage
        .columns
        .iter()
        .filter(|c| c.output_column != "*")
        .map(|c| {
            let mut props = json!({
                "name": c.output_column,
                "logicalType": "string",
                "classification": model.classification,
            });
            if !c.upstream.is_empty() {
                props["description"] = json!(format!(
                    "Derived from {}",
                    c.upstream
                        .iter()
                        .map(|u| format!("{}.{}", u.table, u.column))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            props
        })
        .collect();

    let quality_rules: Vec<JsonValue> = checks
        .iter()
        .map(|chk| match chk {
            SqlCheckSpec::NotNull {
                id,
                column,
                severity,
            } => json!({
                "rule": id.as_str(),
                "type": "library",
                "metric": "nullValues",
                "column": column.as_str(),
                "mustBe": 0,
                "severity": severity,
            }),
            SqlCheckSpec::Unique {
                id,
                columns,
                severity,
            } => json!({
                "rule": id.as_str(),
                "type": "library",
                "metric": "duplicateValues",
                "columns": columns.iter().map(Ident::as_str).collect::<Vec<_>>(),
                "mustBe": 0,
                "severity": severity,
            }),
            SqlCheckSpec::Range {
                id,
                column,
                min,
                max,
                severity,
            } => json!({
                "rule": id.as_str(),
                "type": "library",
                "metric": "rangeCheck",
                "column": column.as_str(),
                "min": min,
                "max": max,
                "severity": severity,
            }),
            SqlCheckSpec::AcceptedValues {
                id,
                column,
                values,
                severity,
            } => json!({
                "rule": id.as_str(),
                "type": "library",
                "metric": "invalidValues",
                "column": column.as_str(),
                "validValues": values,
                "severity": severity,
            }),
            SqlCheckSpec::RowPredicate {
                id,
                predicate_sql,
                severity,
            } => json!({
                "rule": id.as_str(),
                "type": "sql",
                "query": predicate_sql,
                "mustBe": 0,
                "severity": severity,
            }),
        })
        .collect();

    let target_table = model
        .materialization
        .target_table()
        .unwrap_or(model.id.as_str());
    let server_type = match dialect {
        SqlDialect::PostgreSql => "postgres",
        SqlDialect::Databricks => "databricks",
        SqlDialect::Snowflake => "snowflake",
        SqlDialect::DataFusion => "datafusion",
    };

    Ok(json!({
        "apiVersion": "v3.1.0",
        "kind": "DataContract",
        "id": format!("urn:datacontract:model:{}:v1", model.id.as_str()),
        "name": model.id.as_str(),
        "version": "1.0.0",
        "status": "active",
        "domain": model.layer.as_deref().unwrap_or("analytics"),
        "description": {
            "purpose": if model.description.is_empty() {
                format!("Auto-generated ODCS contract for SQL model {}", model.id.as_str())
            } else {
                model.description.clone()
            }
        },
        "team": [{
            "username": if model.owner.is_empty() { "data-engineering" } else { &model.owner },
            "role": "owner"
        }],
        "servers": [{
            "server": server_type,
            "type": server_type,
            "dataset": target_table,
        }],
        "schema": [{
            "name": model.id.as_str(),
            "physicalName": target_table,
            "properties": properties,
            "quality": quality_rules,
        }],
        "tags": model.tags,
    }))
}
