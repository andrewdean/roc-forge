//! Change Data Capture (CDC) Normalization, Deduplication & Materialization Compilers.
//!
//! Normalizes Debezium/Kafka, Delta Lake Change Data Feed (`_change_type`), and Snowflake
//! Streams (`METADATA$ACTION`) into one canonical envelope (`_cdc_op`, `_cdc_event_ts`,
//! `_cdc_is_deleted`), supporting both latest-state collapse (SCD Type 1) and full ordered
//! intra-batch history (SCD Type 2 / Bitemporal).

use serde::{Deserialize, Serialize};

use crate::compiler::SqlQuerySpec;
use crate::model::{ModelDef, SqlCheckSeverity, SqlCheckSpec};
use crate::patterns::scd::CompiledPatternModel;
use crate::types::{Ident, Materialization, SqlDialect, SqlError};

/// Upstream CDC envelope format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcSourceFormat {
    #[default]
    Debezium,
    DeltaCdf,
    SnowflakeStream,
}

/// Intra-batch CDC deduplication mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcMode {
    /// Keep only the single latest event per business key (feeds SCD Type 1 / current mirror).
    CollapseLatest,
    /// Dedup exact duplicate deliveries `(business_key, sequence_cols)` while preserving
    /// every distinct state transition (feeds SCD Type 2 / Bitemporal).
    #[default]
    OrderedHistory,
}

/// Delete handling policy for downstream CDC materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcDeleteMode {
    SoftDelete,
    HardDelete,
    Scd2CloseOut,
    #[default]
    BitemporalRetract,
}

/// Specification for normalizing & deduplicating a raw CDC table/stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdcNormalizeSpec {
    pub id: String,
    /// Logical source table reference (e.g. `src.pg_ref.public.orders_cdc` or `ref.bronze_orders_cdc`).
    pub source_ref: String,
    #[serde(default)]
    pub format: CdcSourceFormat,
    pub business_key: Vec<Ident>,
    pub sequence_cols: Vec<Ident>,
    pub event_ts_col: Ident,
    pub payload_cols: Vec<Ident>,
    #[serde(default)]
    pub mode: CdcMode,
    #[serde(default)]
    pub delete_mode: CdcDeleteMode,
}

/// Compiles a normalized, deduplicated CDC staging model (`Ephemeral` by default so downstream
/// SCD1 / SCD2 / Bitemporal models inline it cleanly as a CTE).
pub fn compile_cdc_normalize_model(
    spec: &CdcNormalizeSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.business_key.is_empty() {
        return Err(SqlError::InvalidSpec(
            "CDC spec requires at least one business_key column".to_owned(),
        ));
    }
    if spec.sequence_cols.is_empty() {
        return Err(SqlError::InvalidSpec(
            "CDC spec requires at least one sequence_cols column for deterministic ordering"
                .to_owned(),
        ));
    }

    let (op_expr, del_expr) = match spec.format {
        CdcSourceFormat::Debezium => (
            "CASE LOWER(CAST(op AS VARCHAR)) \
               WHEN 'c' THEN 'I' WHEN 'r' THEN 'S' WHEN 'u' THEN 'U' WHEN 'd' THEN 'D' \
               ELSE UPPER(CAST(op AS VARCHAR)) END",
            "CASE WHEN LOWER(CAST(op AS VARCHAR)) = 'd' THEN TRUE ELSE FALSE END",
        ),
        CdcSourceFormat::DeltaCdf => (
            "CASE LOWER(CAST(_change_type AS VARCHAR)) \
               WHEN 'insert' THEN 'I' WHEN 'update_postimage' THEN 'U' WHEN 'delete' THEN 'D' \
               ELSE 'S' END",
            "CASE WHEN LOWER(CAST(_change_type AS VARCHAR)) = 'delete' THEN TRUE ELSE FALSE END",
        ),
        CdcSourceFormat::SnowflakeStream => (
            "CASE WHEN METADATA$ACTION = 'DELETE' AND NOT METADATA$ISUPDATE THEN 'D' \
                  WHEN METADATA$ISUPDATE THEN 'U' ELSE 'I' END",
            "CASE WHEN METADATA$ACTION = 'DELETE' AND NOT METADATA$ISUPDATE THEN TRUE ELSE FALSE END",
        ),
    };

    let bk_list = spec
        .business_key
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let seq_list = spec
        .sequence_cols
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let seq_desc = spec
        .sequence_cols
        .iter()
        .map(|c| format!("{} DESC", dialect.quote_ident(c)))
        .collect::<Vec<_>>()
        .join(", ");
    let ev_q = dialect.quote_ident(&spec.event_ts_col);

    let mut cols: Vec<String> = Vec::new();
    let mut seen: Vec<&Ident> = Vec::new();
    for c in spec
        .business_key
        .iter()
        .chain(spec.payload_cols.iter())
        .chain(spec.sequence_cols.iter())
        .chain(std::iter::once(&spec.event_ts_col))
    {
        if !seen.contains(&c) {
            cols.push(dialect.quote_ident(c));
            seen.push(c);
        }
    }

    let partition_by = match spec.mode {
        CdcMode::CollapseLatest => bk_list,
        CdcMode::OrderedHistory => format!("{bk_list}, {seq_list}"),
    };

    let delta_filter = if spec.format == CdcSourceFormat::DeltaCdf {
        "\n  WHERE LOWER(CAST(_change_type AS VARCHAR)) <> 'update_preimage'"
    } else {
        ""
    };

    let delete_filter = if spec.delete_mode == CdcDeleteMode::HardDelete {
        "\n  AND NOT _cdc_is_deleted"
    } else {
        ""
    };

    let sql = format!(
        "WITH __cdc_ranked AS (\n  \
           SELECT\n    {},\n    \
           {op_expr} AS \"_cdc_op\",\n    \
           {del_expr} AS \"_cdc_is_deleted\",\n    \
           {ev_q} AS \"_cdc_event_ts\",\n    \
           ROW_NUMBER() OVER (PARTITION BY {partition_by} ORDER BY {seq_desc}) AS \"__cdc_rn\"\n  \
           FROM {}{delta_filter}\n\
         )\n\
         SELECT\n  {},\n  \"_cdc_op\",\n  \"_cdc_is_deleted\",\n  \"_cdc_event_ts\"\n\
         FROM __cdc_ranked\n\
         WHERE \"__cdc_rn\" = 1{delete_filter}",
        cols.join(",\n    "),
        spec.source_ref,
        cols.join(",\n  "),
    );

    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Ephemeral,
    )?;

    let checks = vec![SqlCheckSpec::NotNull {
        id: Ident::parse(format!("nn_{}_event_ts", spec.id))?,
        column: Ident::parse("_cdc_event_ts")?,
        severity: SqlCheckSeverity::Critical,
    }];

    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: format!("cdc_{:?}", spec.format).to_ascii_lowercase(),
    })
}
