//! Medallion Architecture (`Bronze` / `Silver` / `Gold`) builders & compile-time layer
//! boundary governance.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::compiler::{SqlQuerySpec, extract_sql_refs};
use crate::model::{ModelDef, SqlCheckSpec, ValidatedModelDag};
use crate::patterns::scd::CompiledPatternModel;
use crate::types::{
    Ident, IncrementalStrategy, Materialization, MicrobatchGranularity, ModelId,
    SchemaEvolutionPolicy, SqlDialect, SqlError,
};

/// Canonical Medallion architecture layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MedallionLayer {
    Bronze,
    Silver,
    Gold,
}

impl MedallionLayer {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bronze => "bronze",
            Self::Silver => "silver",
            Self::Gold => "gold",
        }
    }
}

/// Specification for an immutable Bronze ingestion model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BronzeModelSpec {
    pub id: String,
    /// Raw governed source (`src.<cat>.<sch>.<table>`).
    pub source_ref: String,
    pub target: String,
    pub event_time_col: Ident,
    #[serde(default)]
    pub quarantine_uri: Option<String>,
    #[serde(default)]
    pub owner: String,
}

/// Compiles an immutable Bronze landing model stamping ingestion provenance metadata
/// (`_ingested_at`, `_source_ref`) with `AppendNewColumns` schema evolution.
pub fn compile_bronze_model(
    spec: &BronzeModelSpec,
    _dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let sql = format!(
        "SELECT\n  raw.*,\n  CURRENT_TIMESTAMP AS \"_ingested_at\",\n  '{}' AS \"_source_ref\"\nFROM {} raw",
        spec.source_ref.replace('\'', "''"),
        spec.source_ref
    );
    let mut model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Microbatch {
                event_time_col: spec.event_time_col.clone(),
                batch_size: MicrobatchGranularity::Day,
                lookback_days: 0,
                unique_key: Vec::new(),
                on_schema_change: SchemaEvolutionPolicy::AppendNewColumns,
            },
        },
    )?;
    model.owner.clone_from(&spec.owner);
    "raw_internal".clone_into(&mut model.classification);
    model.layer = Some("bronze".to_owned());
    model.tags.push("bronze".to_owned());
    if let Some(q) = &spec.quarantine_uri {
        model.description = format!("bronze_quarantine_uri={q}");
    }
    Ok(CompiledPatternModel {
        model,
        recommended_checks: Vec::new(),
        pattern_kind: "medallion_bronze".to_owned(),
    })
}

/// Specification for a conformed Silver or curated Gold model with WAP & ODCS/ODPS metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuratedLayerSpec {
    pub id: String,
    pub layer: MedallionLayer,
    pub query: SqlQuerySpec,
    pub target: String,
    #[serde(default)]
    pub unique_key: Vec<Ident>,
    #[serde(default)]
    pub odcs_contract: Option<String>,
    #[serde(default)]
    pub owner: String,
    #[serde(default = "default_true")]
    pub wap_enabled: bool,
    #[serde(default)]
    pub checks: Vec<SqlCheckSpec>,
}

const fn default_true() -> bool {
    true
}

/// Compiles a Silver or Gold Medallion model with WAP isolation and strict classification tags.
pub fn compile_curated_medallion_model(
    spec: &CuratedLayerSpec,
) -> Result<CompiledPatternModel, SqlError> {
    let materialization = if spec.wap_enabled {
        Materialization::WapTable {
            target: spec.target.clone(),
            branch_prefix: format!("wap_{}_{}", spec.layer.as_str(), spec.id),
        }
    } else if !spec.unique_key.is_empty() {
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Merge {
                unique_key: spec.unique_key.clone(),
                watermark_col: None,
                update_cols: None,
            },
        }
    } else {
        Materialization::Table {
            target: spec.target.clone(),
        }
    };

    let mut model = ModelDef::new(spec.id.clone(), spec.query.clone(), materialization)?;
    model.owner.clone_from(&spec.owner);
    model.layer = Some(spec.layer.as_str().to_owned());
    model.tags.push(spec.layer.as_str().to_owned());
    model.classification = match spec.layer {
        MedallionLayer::Bronze => "raw_internal".to_owned(),
        MedallionLayer::Silver => "conformed_internal".to_owned(),
        MedallionLayer::Gold => "governed_data_product".to_owned(),
    };
    if let Some(c) = &spec.odcs_contract {
        model.description = format!("odcs_contract={c}");
    }
    Ok(CompiledPatternModel {
        model,
        recommended_checks: spec.checks.clone(),
        pattern_kind: format!("medallion_{}", spec.layer.as_str()),
    })
}

/// Enforces Medallion architectural boundaries statically over a [`ValidatedModelDag`]:
/// - **Bronze** models may NOT reference `Silver` or `Gold` models.
/// - **Silver** models may NOT reference `Gold` models.
/// - **Gold** models may NOT bypass `Silver` by directly reading raw `src.*` tables.
pub fn validate_medallion_boundaries(
    layers: &BTreeMap<ModelId, MedallionLayer>,
    dag: &ValidatedModelDag,
    models: &[ModelDef],
    dialect: SqlDialect,
) -> Result<(), SqlError> {
    let by_id: BTreeMap<&ModelId, &ModelDef> = models.iter().map(|m| (&m.id, m)).collect();

    for (model_id, &layer) in layers {
        if let Some(deps) = dag.deps.get(model_id) {
            for dep in deps {
                if let Some(&dep_layer) = layers.get(dep) {
                    if dep_layer > layer {
                        return Err(SqlError::InvalidSpec(format!(
                            "medallion layer violation: {} model `{model_id}` cannot depend on {} model `{dep}`",
                            layer.as_str(),
                            dep_layer.as_str()
                        )));
                    }
                }
            }
        }
        if layer == MedallionLayer::Gold
            && let Some(m) = by_id.get(model_id)
        {
            let refs = extract_sql_refs(&m.query, dialect)?;
            if !refs.source_refs.is_empty() {
                return Err(SqlError::InvalidSpec(format!(
                    "medallion layer violation: gold model `{model_id}` cannot bypass silver and read raw sources directly ({})",
                    refs.source_refs
                        .into_iter()
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
    }
    Ok(())
}
