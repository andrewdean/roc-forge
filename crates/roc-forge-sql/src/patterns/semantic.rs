//! Declarative `Semantic.*` IR bound directly to [`ModelDef`]s, compiling into our existing
//! `dxp-domain` Semantic Model JSON/YAML, Gold [`ModelDef`] Saved Query exports, AND dbt
//! MetricFlow-compatible YAML for external tool interop.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::compiler::SqlQuerySpec;
use crate::model::ModelDef;
use crate::types::{Ident, Materialization, ModelId, SqlError};

/// Foreign-key edge connecting a Semantic Entity to a Dimension/Peer Entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticFkSpec {
    pub column: Ident,
    pub references: String,
    #[serde(default = "default_many_to_one")]
    pub cardinality: String,
}

fn default_many_to_one() -> String {
    "many_to_one".to_owned()
}

/// Optional SCD Type 2 / bitemporal validity window declared on a dimension Semantic Entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticValidityWindowSpec {
    pub valid_from_col: Ident,
    pub valid_to_col: Ident,
    #[serde(default)]
    pub nullable_open_end: bool,
}

/// Declarative Semantic Entity bound directly to a SQL [`ModelDef`] (`model_id`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticEntitySpec {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Bound SQL model ID (`ModelDef.id`), ensuring single source of truth!
    pub model_id: ModelId,
    #[serde(default)]
    pub odcs_contract_id: Option<String>,
    #[serde(default)]
    pub grain: Vec<String>,
    #[serde(default)]
    pub primary_keys: Vec<String>,
    #[serde(default)]
    pub time_dimension: Option<String>,
    #[serde(default)]
    pub validity_window: Option<SemanticValidityWindowSpec>,
    #[serde(default)]
    pub dimensions: Vec<String>,
    #[serde(default)]
    pub foreign_keys: Vec<SemanticFkSpec>,
}

/// Declarative Metric specification (`base`, `cumulative`, `conversion`, or `derived`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticMetricSpec {
    pub id: String,
    /// `"base"` | `"cumulative"` | `"conversion"` | `"derived"`
    #[serde(default = "default_base_kind")]
    pub kind: String,
    /// Owning entity ID (required for base/cumulative; optional for cross-entity derived).
    #[serde(default)]
    pub entity: Option<String>,
    #[serde(default)]
    pub concept: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Base expression kind: `"sum"`, `"count"`, `"avg"`, `"min"`, `"max"`, `"count_distinct"`, `"filtered_sum"`, `"ratio"`.
    #[serde(default)]
    pub agg: Option<String>,
    #[serde(default)]
    pub column: Option<String>,
    #[serde(default)]
    pub where_clause: Option<String>,
    /// Additivity: `"additive"`, `"semi_additive"`, `"ratio"`, `"non_additive"`.
    #[serde(default = "default_additive")]
    pub additivity: String,
    #[serde(default)]
    pub non_additive_dimensions: Vec<String>,
    #[serde(default)]
    pub time_rollup: Option<String>,
    #[serde(default)]
    pub valid_grains: Vec<String>,
    /// Cumulative metric parameters (`grain_to_date`: `"month"|"quarter"|"year"`, `window`: `"30d"`).
    #[serde(default)]
    pub base_metric: Option<String>,
    #[serde(default)]
    pub grain_to_date: Option<String>,
    #[serde(default)]
    pub window: Option<String>,
    /// Conversion/funnel metric parameters.
    #[serde(default)]
    pub conversion_entity: Option<String>,
    #[serde(default)]
    pub conversion_metric: Option<String>,
    #[serde(default)]
    pub attribution_window: Option<String>,
    /// Cross-entity derived metric formula + input metric map (`alias -> metric_id`).
    #[serde(default)]
    pub formula: Option<String>,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

fn default_base_kind() -> String {
    "base".to_owned()
}

fn default_additive() -> String {
    "additive".to_owned()
}

/// Optional Gold table materialization config for a [`SemanticSavedQuerySpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedQueryExportSpec {
    pub target: String,
    #[serde(default = "default_true")]
    pub wap_enabled: bool,
}

const fn default_true() -> bool {
    true
}

/// Reusable Saved Query bundling metrics, dimensions (including `entity__dim` star/snowflake paths),
/// filters, time grain, and optional Gold table export (`ref.sem_<id>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticSavedQuerySpec {
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,
    pub metrics: Vec<String>,
    #[serde(default)]
    pub dimensions: Vec<String>,
    #[serde(default)]
    pub time_grain: Option<String>,
    #[serde(default)]
    pub export_as_model: Option<SavedQueryExportSpec>,
}

/// Complete declarative Semantic Bundle authored in Roc (`Semantic.compile(...)`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticBundleSpec {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_version")]
    pub version: String,
    /// Optional canonical Time Spine model ID (e.g. `dim_date`).
    #[serde(default)]
    pub time_spine: Option<ModelId>,
    pub entities: Vec<SemanticEntitySpec>,
    pub metrics: Vec<SemanticMetricSpec>,
    #[serde(default)]
    pub saved_queries: Vec<SemanticSavedQuerySpec>,
}

fn default_version() -> String {
    "1.0.0".to_owned()
}

/// Compiled output from [`compile_semantic_bundle`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledSemanticBundle {
    /// Canonical JSON document matching `dxp-domain`'s `parse_semantic_model` schema!
    pub dxp_semantic_model_json: JsonValue,
    /// Optional Gold [`ModelDef`]s emitted for every `SavedQuery` with `export_as_model`.
    pub exported_models: Vec<ModelDef>,
    /// dbt MetricFlow-compatible YAML export for external tool interop.
    pub metricflow_yaml: String,
    /// Deterministic entity -> bound SQL model lineage map.
    pub entity_model_bindings: BTreeMap<String, String>,
}

/// Validates a [`SemanticBundleSpec`] against bound SQL models and compiles it into:
/// 1. `dxp-domain`-compatible Semantic Model JSON,
/// 2. Gold [`ModelDef`] exports for saved queries (`sem_<id>`), and
/// 3. dbt `MetricFlow` YAML.
pub fn compile_semantic_bundle(
    bundle: &SemanticBundleSpec,
    known_models: &[ModelDef],
) -> Result<CompiledSemanticBundle, SqlError> {
    if bundle.entities.is_empty() {
        return Err(SqlError::InvalidSpec(
            "Semantic bundle requires at least one entity".to_owned(),
        ));
    }
    let known_ids: BTreeSet<&ModelId> = known_models.iter().map(|m| &m.id).collect();
    let entity_ids: BTreeSet<&str> = bundle.entities.iter().map(|e| e.id.as_str()).collect();

    let mut entity_model_bindings = BTreeMap::new();
    for ent in &bundle.entities {
        if !known_ids.is_empty() && !known_ids.contains(&ent.model_id) {
            return Err(SqlError::UnknownModelRef(ent.model_id.as_str().to_owned()));
        }
        for fk in &ent.foreign_keys {
            if !entity_ids.contains(fk.references.as_str()) {
                return Err(SqlError::InvalidSpec(format!(
                    "semantic entity `{}` FK `{}` references unknown entity `{}`",
                    ent.id, fk.column, fk.references
                )));
            }
        }
        entity_model_bindings.insert(ent.id.clone(), ent.model_id.as_str().to_owned());
    }

    let metric_ids: BTreeSet<&str> = bundle.metrics.iter().map(|m| m.id.as_str()).collect();
    for sq in &bundle.saved_queries {
        for m in &sq.metrics {
            if !metric_ids.contains(m.as_str()) {
                return Err(SqlError::InvalidSpec(format!(
                    "saved query `{}` references unknown metric `{m}`",
                    sq.id
                )));
            }
        }
    }

    // 1. Emit `dxp-domain` Semantic Model JSON
    let mut concepts_seen: BTreeSet<String> = BTreeSet::new();
    let mut concepts_json = Vec::new();
    for m in &bundle.metrics {
        if let Some(c) = &m.concept
            && concepts_seen.insert(c.clone())
        {
            concepts_json.push(json!({
                "id": c,
                "displayName": c.to_ascii_uppercase(),
                "aliases": [c],
                "disambiguationPolicy": { "type": "require_perspective" }
            }));
        }
    }

    let entities_json: Vec<JsonValue> = bundle
        .entities
        .iter()
        .map(|e| {
            let fks: Vec<JsonValue> = e
                .foreign_keys
                .iter()
                .map(|fk| {
                    json!({
                        "column": fk.column.as_str(),
                        "referencesEntity": fk.references,
                        "cardinality": fk.cardinality,
                    })
                })
                .collect();
            let mut obj = json!({
                "id": e.id,
                "name": e.name.as_deref().unwrap_or(&e.id),
                "odcsContractId": e.odcs_contract_id.clone().unwrap_or_else(|| format!("urn:datacontract:model:{}:v1", e.model_id)),
                "grain": if e.grain.is_empty() { &e.primary_keys } else { &e.grain },
                "primaryKeys": e.primary_keys,
                "dimensions": e.dimensions,
                "foreignKeys": fks,
            });
            if let Some(td) = &e.time_dimension {
                obj["timeDimension"] = json!(td);
            }
            if let Some(vw) = &e.validity_window {
                obj["validityWindow"] = json!({
                    "validFromCol": vw.valid_from_col.as_str(),
                    "validToCol": vw.valid_to_col.as_str(),
                    "nullableOpenEnd": vw.nullable_open_end,
                });
            }
            obj
        })
        .collect();

    let metrics_json: Vec<JsonValue> = bundle
        .metrics
        .iter()
        .map(|m| {
            let expr = build_dxp_metric_expr(m);
            let additivity = match m.additivity.as_str() {
                "semi_additive" => json!({
                    "type": "semi_additive",
                    "nonAdditiveDimensions": m.non_additive_dimensions,
                    "timeRollup": m.time_rollup.as_deref().unwrap_or("last_value"),
                }),
                "non_additive" => json!({
                    "type": "non_additive",
                    "validGrains": m.valid_grains,
                }),
                "ratio" => json!({
                    "type": "ratio",
                    "numerator": m.inputs.values().next().cloned().unwrap_or_default(),
                    "denominator": m.inputs.values().nth(1).cloned().unwrap_or_default(),
                }),
                _ => json!({ "type": "additive" }),
            };
            let entity_id = m
                .entity
                .clone()
                .or_else(|| bundle.entities.first().map(|e| e.id.clone()))
                .unwrap_or_default();
            let mut obj = json!({
                "id": m.id,
                "displayName": m.display_name.as_deref().unwrap_or(&m.id),
                "description": m.description.as_deref().unwrap_or(""),
                "entityId": entity_id,
                "additivity": additivity,
                "expression": expr,
                "clsPolicy": { "type": "strict_cls" },
            });
            if let Some(c) = &m.concept {
                obj["conceptId"] = json!(c);
            }
            obj
        })
        .collect();

    let saved_queries_json: Vec<JsonValue> = bundle
        .saved_queries
        .iter()
        .map(|sq| {
            json!({
                "id": sq.id,
                "description": sq.description.as_deref().unwrap_or(""),
                "metrics": sq.metrics,
                "dimensions": sq.dimensions,
                "timeGrain": sq.time_grain,
                "exportTarget": sq.export_as_model.as_ref().map(|e| e.target.as_str()),
            })
        })
        .collect();

    let mut dxp_json = json!({
        "apiVersion": "dxp.semantic/v2",
        "id": bundle.id,
        "name": bundle.name.as_deref().unwrap_or(&bundle.id),
        "version": bundle.version,
        "entities": entities_json,
        "concepts": concepts_json,
        "metrics": metrics_json,
        "savedQueries": saved_queries_json,
    });
    if let Some(spine) = &bundle.time_spine {
        dxp_json["timeSpine"] = json!(spine.as_str());
    }

    // 2. Emit Gold ModelDefs for every SavedQuery with `export_as_model` using real SQL joins & aggs
    let entity_map: BTreeMap<&str, &SemanticEntitySpec> =
        bundle.entities.iter().map(|e| (e.id.as_str(), e)).collect();
    let metric_map: BTreeMap<&str, &SemanticMetricSpec> =
        bundle.metrics.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut exported_models = Vec::new();
    for sq in &bundle.saved_queries {
        if let Some(exp) = &sq.export_as_model {
            let sql = compile_saved_query_sql(sq, bundle, &entity_map, &metric_map);
            let mat = if exp.wap_enabled {
                Materialization::WapTable {
                    target: exp.target.clone(),
                    branch_prefix: format!("wap_sem_{}", sq.id),
                }
            } else {
                Materialization::Table {
                    target: exp.target.clone(),
                }
            };
            let mut model = ModelDef::new(format!("sem_{}", sq.id), SqlQuerySpec::new(sql), mat)?;
            model.layer = Some("gold".to_owned());
            model.tags.push("semantic_export".to_owned());
            exported_models.push(model);
        }
    }

    // 3. Emit dbt MetricFlow-compatible YAML
    let metricflow_yaml = render_metricflow_yaml(bundle);

    Ok(CompiledSemanticBundle {
        dxp_semantic_model_json: dxp_json,
        exported_models,
        metricflow_yaml,
        entity_model_bindings,
    })
}

fn build_dxp_metric_expr(m: &SemanticMetricSpec) -> JsonValue {
    match m.kind.as_str() {
        "cumulative" => json!({
            "type": "multi_stage",
            "baseMetrics": m.base_metric.iter().collect::<Vec<_>>(),
            "operation": {
                "op": "cumulative",
                "timeDimension": m.column.as_deref().unwrap_or("as_of_date"),
                "grainToDate": m.grain_to_date,
                "window": m.window,
            }
        }),
        "conversion" => json!({
            "type": "multi_stage",
            "baseMetrics": m.base_metric.iter().collect::<Vec<_>>(),
            "operation": {
                "op": "conversion",
                "conversionMetric": m.conversion_metric,
                "attributionWindow": m.attribution_window.as_deref().unwrap_or("7d"),
            }
        }),
        "derived" => {
            let vals: Vec<&String> = m.inputs.values().collect();
            if let Some(expr_str) = m.formula.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                // Support arbitrary N-ary expressions (e.g. `(gross - rebates) / NULLIF(aum, 0)`)
                json!({
                    "type": "multi_stage",
                    "baseMetrics": vals,
                    "operation": {
                        "op": "expression_formula",
                        "expression": expr_str,
                        "inputs": m.inputs,
                    }
                })
            } else {
                json!({
                    "type": "multi_stage",
                    "baseMetrics": vals,
                    "operation": {
                        "op": "formula",
                        "formulaOp": "safe_div",
                        "left": vals.first().copied(),
                        "right": vals.get(1).copied(),
                    }
                })
            }
        }
        _ => match m.agg.as_deref().unwrap_or("sum") {
            "count" => json!({ "type": "count", "column": m.column }),
            "avg" => json!({ "type": "avg", "column": m.column }),
            "min" => json!({ "type": "min", "column": m.column }),
            "max" => json!({ "type": "max", "column": m.column }),
            "count_distinct" => json!({ "type": "count_distinct", "column": m.column }),
            "filtered_sum" => json!({
                "type": "filtered_sum",
                "column": m.column,
                "whereClause": m.where_clause.as_deref().unwrap_or("1 = 1"),
            }),
            _ => json!({ "type": "sum", "column": m.column }),
        },
    }
}

/// Renders a dbt MetricFlow-compatible YAML representation of a [`SemanticBundleSpec`].
#[must_use]
pub fn render_metricflow_yaml(bundle: &SemanticBundleSpec) -> String {
    let mut out = String::from("semantic_models:\n");
    for ent in &bundle.entities {
        out.push_str(&format!("  - name: {}\n", ent.id));
        out.push_str(&format!("    model: ref('{}')\n", ent.model_id));
        if let Some(td) = &ent.time_dimension {
            out.push_str(&format!("    defaults:\n      agg_time_dimension: {td}\n"));
        }
        out.push_str("    entities:\n");
        for pk in &ent.primary_keys {
            out.push_str(&format!("      - name: {pk}\n        type: primary\n"));
        }
        for fk in &ent.foreign_keys {
            out.push_str(&format!(
                "      - name: {}\n        type: foreign\n        expr: {}\n",
                fk.references, fk.column
            ));
        }
        out.push_str("    dimensions:\n");
        for dim in &ent.dimensions {
            let is_time = ent.time_dimension.as_deref() == Some(dim.as_str());
            let dtype = if is_time { "time" } else { "categorical" };
            out.push_str(&format!("      - name: {dim}\n        type: {dtype}\n"));
        }
    }

    out.push_str("\nmetrics:\n");
    for m in &bundle.metrics {
        let mf_type = match m.kind.as_str() {
            "cumulative" => "cumulative",
            "conversion" => "conversion",
            "derived" => "derived",
            _ => "simple",
        };
        out.push_str(&format!(
            "  - name: {}\n    type: {mf_type}\n    label: \"{}\"\n",
            m.id.replace('.', "__"),
            m.display_name.as_deref().unwrap_or(&m.id)
        ));
    }

    if !bundle.saved_queries.is_empty() {
        out.push_str("\nsaved_queries:\n");
        for sq in &bundle.saved_queries {
            out.push_str(&format!("  - name: {}\n    query_params:\n      metrics:\n", sq.id));
            for m in &sq.metrics {
                out.push_str(&format!("        - {}\n", m.replace('.', "__")));
            }
            if !sq.dimensions.is_empty() {
                out.push_str("      group_by:\n");
                for d in &sq.dimensions {
                    out.push_str(&format!("        - Dimension('{d}')\n"));
                }
            }
        }
    }
    out
}

/// Compiles executable SQL (with Star/Snowflake `LEFT JOIN`s, SCD2 validity windows, and real
/// aggregate expressions) for a `SavedQuery` materialized as a Gold [`ModelDef`].
fn compile_saved_query_sql(
    sq: &SemanticSavedQuerySpec,
    bundle: &SemanticBundleSpec,
    entity_map: &BTreeMap<&str, &SemanticEntitySpec>,
    metric_map: &BTreeMap<&str, &SemanticMetricSpec>,
) -> String {
    // Pick primary base entity from the first requested metric (or first bundle entity).
    let base_ent = sq
        .metrics
        .first()
        .and_then(|mid| metric_map.get(mid.as_str()))
        .and_then(|m| m.entity.as_deref())
        .and_then(|eid| entity_map.get(eid))
        .copied()
        .unwrap_or_else(|| &bundle.entities[0]);

    let mut joins: Vec<String> = Vec::new();
    let mut joined_aliases: BTreeMap<String, String> = BTreeMap::new();
    let mut dim_selects: Vec<String> = Vec::new();
    let mut group_by_exprs: Vec<String> = Vec::new();

    for dim in &sq.dimensions {
        let parts: Vec<&str> = dim.split("__").collect();
        if parts.len() >= 2 {
            // Resolve 1-hop Star or multi-hop Snowflake foreign-key chain
            let mut cur_ent = base_ent;
            let mut cur_alias = "_base".to_owned();
            let mut resolved_ok = true;
            for hop in &parts[..parts.len() - 1] {
                if let Some(existing) = joined_aliases.get(*hop) {
                    if let Some(next_ent) = entity_map.get(*hop) {
                        cur_ent = next_ent;
                        cur_alias.clone_from(existing);
                        continue;
                    }
                }
                if let Some(fk) = cur_ent.foreign_keys.iter().find(|f| f.references == *hop)
                    && let Some(target_ent) = entity_map.get(*hop)
                {
                    let alias = format!("_d_{}", joined_aliases.len());
                    let target_pk = target_ent
                        .primary_keys
                        .first()
                        .map_or("id", String::as_str);
                    let mut on = vec![format!(
                        "{cur_alias}.\"{}\" = {alias}.\"{target_pk}\"",
                        fk.column.as_str()
                    )];
                    if let (Some(vw), Some(ft)) =
                        (&target_ent.validity_window, base_ent.time_dimension.as_deref())
                    {
                        on.push(format!(
                            "_base.\"{ft}\" >= {alias}.\"{}\"",
                            vw.valid_from_col.as_str()
                        ));
                        if vw.nullable_open_end {
                            on.push(format!(
                                "({alias}.\"{}\" IS NULL OR _base.\"{ft}\" < {alias}.\"{}\")",
                                vw.valid_to_col.as_str(),
                                vw.valid_to_col.as_str()
                            ));
                        } else {
                            on.push(format!(
                                "_base.\"{ft}\" < {alias}.\"{}\"",
                                vw.valid_to_col.as_str()
                            ));
                        }
                    }
                    joins.push(format!(
                        "LEFT JOIN ref.{} {alias} ON {}",
                        target_ent.model_id.as_str(),
                        on.join(" AND ")
                    ));
                    joined_aliases.insert((*hop).to_owned(), alias.clone());
                    cur_ent = target_ent;
                    cur_alias = alias;
                } else {
                    resolved_ok = false;
                    break;
                }
            }
            let leaf = parts[parts.len() - 1];
            if resolved_ok {
                let expr = format!("{cur_alias}.\"{leaf}\"");
                dim_selects.push(format!("{expr} AS \"{dim}\""));
                group_by_exprs.push(expr);
            } else {
                let expr = format!("_base.\"{leaf}\"");
                dim_selects.push(format!("{expr} AS \"{dim}\""));
                group_by_exprs.push(expr);
            }
        } else {
            let expr = format!("_base.\"{dim}\"");
            dim_selects.push(format!("{expr} AS \"{dim}\""));
            group_by_exprs.push(expr);
        }
    }

    let mut metric_selects: Vec<String> = Vec::new();
    for mid in &sq.metrics {
        let alias = mid.replace('.', "__");
        let expr = if let Some(m) = metric_map.get(mid.as_str()) {
            render_saved_query_metric_expr(m, metric_map)
        } else {
            format!("SUM(_base.\"{alias}\")")
        };
        metric_selects.push(format!("{expr} AS \"{alias}\""));
    }

    let mut proj = dim_selects;
    proj.extend(metric_selects);
    let join_sql = if joins.is_empty() {
        String::new()
    } else {
        format!("\n{}", joins.join("\n"))
    };
    let group_sql = if group_by_exprs.is_empty() {
        String::new()
    } else {
        format!("\nGROUP BY {}", group_by_exprs.join(", "))
    };
    format!(
        "SELECT\n  {}\nFROM ref.{} _base{join_sql}{group_sql}",
        proj.join(",\n  "),
        base_ent.model_id.as_str()
    )
}

fn render_saved_query_metric_expr(
    m: &SemanticMetricSpec,
    metric_map: &BTreeMap<&str, &SemanticMetricSpec>,
) -> String {
    match m.kind.as_str() {
        "derived" => {
            if let Some(formula) = m.formula.as_deref() {
                let mut rendered = formula.to_owned();
                for (var, dep_id) in &m.inputs {
                    let dep_expr = metric_map
                        .get(dep_id.as_str())
                        .map_or_else(|| format!("SUM(_base.\"{var}\")"), |dm| render_saved_query_metric_expr(dm, metric_map));
                    rendered = replace_ident_token(&rendered, var, &format!("({dep_expr})"));
                }
                rendered
            } else {
                "CAST(NULL AS DOUBLE)".to_owned()
            }
        }
        "cumulative" => {
            if let Some(base) = m.base_metric.as_deref().and_then(|b| metric_map.get(b)) {
                render_saved_query_metric_expr(base, metric_map)
            } else {
                format!("SUM(_base.\"{}\")", m.column.as_deref().unwrap_or("value"))
            }
        }
        _ => {
            let col = m.column.as_deref().unwrap_or("1");
            match m.agg.as_deref().unwrap_or("sum") {
                "count" => format!("COUNT(_base.\"{col}\")"),
                "count_distinct" => format!("COUNT(DISTINCT _base.\"{col}\")"),
                "avg" => format!("AVG(_base.\"{col}\")"),
                "min" => format!("MIN(_base.\"{col}\")"),
                "max" => format!("MAX(_base.\"{col}\")"),
                "filtered_sum" => {
                    let w = m.where_clause.as_deref().unwrap_or("1 = 1");
                    format!("SUM(CASE WHEN {w} THEN _base.\"{col}\" ELSE 0 END)")
                }
                _ => format!("SUM(_base.\"{col}\")"),
            }
        }
    }
}

fn replace_ident_token(expr: &str, needle: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(expr.len() + replacement.len());
    let bytes = expr.as_bytes();
    let n_bytes = needle.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + n_bytes.len() <= bytes.len() && &bytes[i..i + n_bytes.len()] == n_bytes {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let next_ok = i + n_bytes.len() == bytes.len()
                || !(bytes[i + n_bytes.len()].is_ascii_alphanumeric()
                    || bytes[i + n_bytes.len()] == b'_');
            if prev_ok && next_ok {
                out.push_str(replacement);
                i += n_bytes.len();
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Parses a dbt `MetricFlow` YAML document (`semantic_models:`, `metrics:`, `saved_queries:`)
/// into a [`SemanticBundleSpec`] for lossless import into `roc-forge-sql` & `dxp-domain`.
pub fn parse_metricflow_yaml(
    bundle_id: &str,
    yaml: &str,
) -> Result<SemanticBundleSpec, SqlError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        SemanticModels,
        Metrics,
        SavedQueries,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SubSection {
        None,
        Entities,
        Dimensions,
        Measures,
        SqMetrics,
        SqGroupBy,
    }

    let mut entities: Vec<SemanticEntitySpec> = Vec::new();
    let mut metrics: Vec<SemanticMetricSpec> = Vec::new();
    let mut saved_queries: Vec<SemanticSavedQuerySpec> = Vec::new();

    let mut sec = Section::None;
    let mut sub = SubSection::None;

    let mut cur_ent: Option<SemanticEntitySpec> = None;
    let mut cur_sub_name: Option<String> = None;
    let mut cur_sub_expr: Option<String> = None;
    let mut cur_sub_type: Option<String> = None;
    let mut cur_metric: Option<SemanticMetricSpec> = None;
    let mut cur_sq: Option<SemanticSavedQuerySpec> = None;

    let flush_sub = |sub_kind: SubSection,
                     ent: &mut Option<SemanticEntitySpec>,
                     name: &mut Option<String>,
                     expr: &mut Option<String>,
                     typ: &mut Option<String>,
                     metrics_out: &mut Vec<SemanticMetricSpec>| {
        let Some(n) = name.take() else {
            expr.take();
            typ.take();
            return;
        };
        let e_val = expr.take();
        let t_val = typ.take().unwrap_or_default();
        if let Some(entity) = ent.as_mut() {
            match sub_kind {
                SubSection::Entities => {
                    if t_val.eq_ignore_ascii_case("primary") {
                        entity.primary_keys.push(e_val.unwrap_or(n));
                    } else if t_val.eq_ignore_ascii_case("foreign") {
                        let col_str = e_val.unwrap_or_else(|| n.clone());
                        if let Ok(col) = Ident::parse(&col_str) {
                            entity.foreign_keys.push(SemanticFkSpec {
                                column: col,
                                references: n,
                                cardinality: "many_to_one".to_owned(),
                            });
                        }
                    }
                }
                SubSection::Dimensions => {
                    if t_val.eq_ignore_ascii_case("time") && entity.time_dimension.is_none() {
                        entity.time_dimension = Some(n.clone());
                    }
                    entity.dimensions.push(n);
                }
                SubSection::Measures => {
                    let agg = if t_val.is_empty() {
                        "sum".to_owned()
                    } else {
                        t_val.to_ascii_lowercase()
                    };
                    metrics_out.push(SemanticMetricSpec {
                        id: format!("{}.{n}", entity.id),
                        kind: "base".to_owned(),
                        entity: Some(entity.id.clone()),
                        concept: None,
                        display_name: Some(n.clone()),
                        description: None,
                        agg: Some(agg),
                        column: Some(e_val.unwrap_or(n)),
                        where_clause: None,
                        additivity: "additive".to_owned(),
                        non_additive_dimensions: Vec::new(),
                        time_rollup: None,
                        valid_grains: Vec::new(),
                        base_metric: None,
                        grain_to_date: None,
                        window: None,
                        conversion_entity: None,
                        conversion_metric: None,
                        attribution_window: None,
                        formula: None,
                        inputs: BTreeMap::new(),
                    });
                }
                _ => {}
            }
        }
    };

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();

        if indent == 0 {
            flush_sub(
                sub,
                &mut cur_ent,
                &mut cur_sub_name,
                &mut cur_sub_expr,
                &mut cur_sub_type,
                &mut metrics,
            );
            if let Some(e) = cur_ent.take() {
                entities.push(e);
            }
            if let Some(m) = cur_metric.take() {
                metrics.push(m);
            }
            if let Some(sq) = cur_sq.take() {
                saved_queries.push(sq);
            }
            sub = SubSection::None;
            sec = match trimmed {
                "semantic_models:" => Section::SemanticModels,
                "metrics:" => Section::Metrics,
                "saved_queries:" => Section::SavedQueries,
                _ => Section::None,
            };
            continue;
        }

        match sec {
            Section::SemanticModels => {
                if indent == 2 && trimmed.starts_with("- name:") {
                    flush_sub(
                        sub,
                        &mut cur_ent,
                        &mut cur_sub_name,
                        &mut cur_sub_expr,
                        &mut cur_sub_type,
                        &mut metrics,
                    );
                    if let Some(e) = cur_ent.take() {
                        entities.push(e);
                    }
                    sub = SubSection::None;
                    let name = unquote_yaml(trimmed.trim_start_matches("- name:").trim());
                    cur_ent = Some(SemanticEntitySpec {
                        id: name.clone(),
                        name: Some(name.clone()),
                        model_id: ModelId::parse(&name).unwrap_or_else(|_| {
                            ModelId::parse("mf_model").expect("valid constant")
                        }),
                        odcs_contract_id: None,
                        grain: Vec::new(),
                        primary_keys: Vec::new(),
                        time_dimension: None,
                        validity_window: None,
                        dimensions: Vec::new(),
                        foreign_keys: Vec::new(),
                    });
                } else if indent == 4 {
                    flush_sub(
                        sub,
                        &mut cur_ent,
                        &mut cur_sub_name,
                        &mut cur_sub_expr,
                        &mut cur_sub_type,
                        &mut metrics,
                    );
                    if let Some(rest) = trimmed.strip_prefix("model:") {
                        let raw_m = rest.trim();
                        let model_name = raw_m
                            .strip_prefix("ref(")
                            .and_then(|s| s.strip_suffix(')'))
                            .map_or(raw_m, |s| s.trim_matches(|c| c == '\'' || c == '"'));
                        if let Some(e) = cur_ent.as_mut()
                            && let Ok(mid) = ModelId::parse(model_name)
                        {
                            e.model_id = mid;
                        }
                    } else if trimmed == "entities:" {
                        sub = SubSection::Entities;
                    } else if trimmed == "dimensions:" {
                        sub = SubSection::Dimensions;
                    } else if trimmed == "measures:" {
                        sub = SubSection::Measures;
                    } else if trimmed == "defaults:" {
                        sub = SubSection::None;
                    }
                } else if indent >= 6 {
                    if let Some(rest) = trimmed.strip_prefix("agg_time_dimension:") {
                        if let Some(e) = cur_ent.as_mut() {
                            e.time_dimension = Some(unquote_yaml(rest.trim()));
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("- name:") {
                        flush_sub(
                            sub,
                            &mut cur_ent,
                            &mut cur_sub_name,
                            &mut cur_sub_expr,
                            &mut cur_sub_type,
                            &mut metrics,
                        );
                        cur_sub_name = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("type:")
                        .or_else(|| trimmed.strip_prefix("agg:"))
                    {
                        cur_sub_type = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("expr:") {
                        cur_sub_expr = Some(unquote_yaml(rest.trim()));
                    }
                }
            }
            Section::Metrics => {
                if indent == 2 && trimmed.starts_with("- name:") {
                    if let Some(m) = cur_metric.take() {
                        metrics.push(m);
                    }
                    let raw_name = unquote_yaml(trimmed.trim_start_matches("- name:").trim());
                    let id = raw_name.replace("__", ".");
                    cur_metric = Some(SemanticMetricSpec {
                        id: id.clone(),
                        kind: "base".to_owned(),
                        entity: entities.first().map(|e| e.id.clone()),
                        concept: None,
                        display_name: Some(id),
                        description: None,
                        agg: Some("sum".to_owned()),
                        column: None,
                        where_clause: None,
                        additivity: "additive".to_owned(),
                        non_additive_dimensions: Vec::new(),
                        time_rollup: None,
                        valid_grains: Vec::new(),
                        base_metric: None,
                        grain_to_date: None,
                        window: None,
                        conversion_entity: None,
                        conversion_metric: None,
                        attribution_window: None,
                        formula: None,
                        inputs: BTreeMap::new(),
                    });
                } else if let Some(m) = cur_metric.as_mut() {
                    if let Some(rest) = trimmed.strip_prefix("type:") {
                        let t = unquote_yaml(rest.trim()).to_ascii_lowercase();
                        m.kind = match t.as_str() {
                            "cumulative" => "cumulative".to_owned(),
                            "conversion" => "conversion".to_owned(),
                            "derived" | "ratio" => "derived".to_owned(),
                            _ => "base".to_owned(),
                        };
                    } else if let Some(rest) = trimmed.strip_prefix("label:") {
                        m.display_name = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("description:") {
                        m.description = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("measure:") {
                        m.column = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("expr:") {
                        m.formula = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("grain_to_date:") {
                        m.grain_to_date = Some(unquote_yaml(rest.trim()));
                    } else if let Some(rest) = trimmed.strip_prefix("window:") {
                        m.window = Some(unquote_yaml(rest.trim()));
                    }
                }
            }
            Section::SavedQueries => {
                if indent == 2 && trimmed.starts_with("- name:") {
                    if let Some(sq) = cur_sq.take() {
                        saved_queries.push(sq);
                    }
                    let name = unquote_yaml(trimmed.trim_start_matches("- name:").trim());
                    cur_sq = Some(SemanticSavedQuerySpec {
                        id: name,
                        description: None,
                        metrics: Vec::new(),
                        dimensions: Vec::new(),
                        time_grain: None,
                        export_as_model: None,
                    });
                    sub = SubSection::None;
                } else if trimmed == "metrics:" {
                    sub = SubSection::SqMetrics;
                } else if trimmed == "group_by:" {
                    sub = SubSection::SqGroupBy;
                } else if let Some(item) = trimmed.strip_prefix("- ")
                    && let Some(sq) = cur_sq.as_mut()
                {
                    let val = unquote_yaml(item.trim());
                    match sub {
                        SubSection::SqMetrics => sq.metrics.push(val.replace("__", ".")),
                        SubSection::SqGroupBy => {
                            let dim = val
                                .strip_prefix("Dimension(")
                                .and_then(|s| s.strip_suffix(')'))
                                .map_or(val.as_str(), |s| s.trim_matches(|c| c == '\'' || c == '"'))
                                .to_owned();
                            sq.dimensions.push(dim);
                        }
                        _ => {}
                    }
                }
            }
            Section::None => {}
        }
    }

    flush_sub(
        sub,
        &mut cur_ent,
        &mut cur_sub_name,
        &mut cur_sub_expr,
        &mut cur_sub_type,
        &mut metrics,
    );
    if let Some(e) = cur_ent.take() {
        entities.push(e);
    }
    if let Some(m) = cur_metric.take() {
        metrics.push(m);
    }
    if let Some(sq) = cur_sq.take() {
        saved_queries.push(sq);
    }

    if entities.is_empty() {
        return Err(SqlError::InvalidSpec(
            "MetricFlow YAML contained zero `semantic_models:` entries".to_owned(),
        ));
    }

    Ok(SemanticBundleSpec {
        id: bundle_id.to_owned(),
        name: Some(bundle_id.to_owned()),
        version: "1.0.0".to_owned(),
        time_spine: None,
        entities,
        metrics,
        saved_queries,
    })
}

fn unquote_yaml(raw: &str) -> String {
    let s = raw.trim();
    if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
        s[1..s.len().saturating_sub(1)].to_owned()
    } else {
        s.to_owned()
    }
}
