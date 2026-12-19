//! Slowly Changing Dimension (SCD Types 0, 1, 2, 3, 4 & 6) SQL AST & Model Compilers.
//!
//! Defaults to full **Bitemporal** SCD Type 2 (`[valid_from, valid_to) × [system_from, system_to)`)
//! while also supporting **non-bitemporal valid-time-only** tables (including legacy `valid_to IS NULL`
//! conventions) so teams can adopt existing datasets without rewriting storage.

use serde::{Deserialize, Serialize};

use crate::compiler::SqlQuerySpec;
use crate::model::{ModelDef, SqlCheckSeverity, SqlCheckSpec};
use crate::patterns::surrogate_key::{
    SurrogateKeyStrategy, compile_payload_hash_expr, compile_surrogate_key_expr,
};
use crate::temporal::{BITEMPORAL_INFINITY_TS, BitemporalSchema};
use crate::types::{Ident, IncrementalStrategy, Materialization, SqlDialect, SqlError};

/// Temporal tracking mode for SCD Type 2 / Type 6 dimensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ScdTemporality {
    /// **Default**: Full bitemporality (`[valid_from, valid_to) × [system_from, system_to)`)
    /// supporting late-arriving restatements, retractions, and `as_known_at` reproducibility.
    Bitemporal {
        #[serde(default = "default_valid_from")]
        valid_from_col: Ident,
        #[serde(default = "default_valid_to")]
        valid_to_col: Ident,
        #[serde(default = "default_system_from")]
        system_from_col: Ident,
        #[serde(default = "default_system_to")]
        system_to_col: Ident,
    },
    /// Non-bitemporal valid-time-only SCD Type 2 (supports adopting existing legacy tables,
    /// including `nullable_open_end: true` for `valid_to IS NULL` tables).
    ValidTimeOnly {
        #[serde(default = "default_valid_from")]
        valid_from_col: Ident,
        #[serde(default = "default_valid_to")]
        valid_to_col: Ident,
        #[serde(default = "default_is_current")]
        is_current_col: Option<Ident>,
        #[serde(default)]
        nullable_open_end: bool,
    },
}

fn default_valid_from() -> Ident {
    Ident::parse("valid_from").expect("valid constant")
}

fn default_valid_to() -> Ident {
    Ident::parse("valid_to").expect("valid constant")
}

fn default_system_from() -> Ident {
    Ident::parse("system_from").expect("valid constant")
}

fn default_system_to() -> Ident {
    Ident::parse("system_to").expect("valid constant")
}

#[allow(clippy::unnecessary_wraps)]
fn default_is_current() -> Option<Ident> {
    Some(Ident::parse("is_current").expect("valid constant"))
}

impl Default for ScdTemporality {
    fn default() -> Self {
        Self::Bitemporal {
            valid_from_col: default_valid_from(),
            valid_to_col: default_valid_to(),
            system_from_col: default_system_from(),
            system_to_col: default_system_to(),
        }
    }
}

/// Type 3 prior-value column pairing (`col` + `prev_col`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScdType3Pair {
    pub col: Ident,
    pub prev_col: Ident,
}

/// Specification for a pure SCD Type 1 (overwrite-in-place) dimension.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScdType1Spec {
    pub id: String,
    pub source_query: SqlQuerySpec,
    pub target: String,
    pub natural_key: Vec<Ident>,
    pub surrogate_key: Ident,
    #[serde(default)]
    pub sk_strategy: SurrogateKeyStrategy,
    pub tracked_cols: Vec<Ident>,
    #[serde(default = "default_true")]
    pub unknown_member: bool,
    #[serde(default)]
    pub owner: String,
}

/// Specification for an SCD Type 2 / Type 6 (hybrid 0+1+2+3) dimension.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScdDimensionSpec {
    pub id: String,
    pub source_query: SqlQuerySpec,
    pub target: String,
    pub natural_key: Vec<Ident>,
    pub surrogate_key: Ident,
    #[serde(default)]
    pub sk_strategy: SurrogateKeyStrategy,
    /// Source column representing when the dimension attribute change took effect.
    #[serde(default = "default_valid_from")]
    pub source_effective_col: Ident,
    /// Type 0 immutable columns (changes flagged by DQ checks).
    #[serde(default)]
    pub type0_cols: Vec<Ident>,
    /// Type 1 overwrite columns (current value stamped across all versions in Type 6 hybrid).
    #[serde(default)]
    pub type1_cols: Vec<Ident>,
    /// Type 2 historically tracked columns (changes open a new version interval).
    #[serde(default)]
    pub type2_cols: Vec<Ident>,
    /// Type 3 prior-value pairs (`LAG(col)` carried alongside current value).
    #[serde(default)]
    pub type3_cols: Vec<ScdType3Pair>,
    /// Bitemporal (default) vs `ValidTimeOnly` (legacy adoption).
    #[serde(default)]
    pub temporality: ScdTemporality,
    #[serde(default = "default_true")]
    pub unknown_member: bool,
    #[serde(default = "default_true")]
    pub wap_enabled: bool,
    #[serde(default)]
    pub owner: String,
}

const fn default_true() -> bool {
    true
}

/// Compiled SCD model output bundling the [`ModelDef`] and auto-generated `DqSql` checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledPatternModel {
    pub model: ModelDef,
    pub recommended_checks: Vec<SqlCheckSpec>,
    pub pattern_kind: String,
}

/// Compiles a pure SCD Type 1 (`MERGE` on `natural_key` + `payload_hash` change detection) model.
pub fn compile_scd_type1_model(
    spec: &ScdType1Spec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.natural_key.is_empty() {
        return Err(SqlError::InvalidSpec(
            "SCD Type 1 requires at least one natural_key column".to_owned(),
        ));
    }
    let sk_expr = compile_surrogate_key_expr(
        &spec.natural_key,
        Some("src"),
        &spec.sk_strategy,
        true,
        dialect,
    )?;
    let hash_cols = if spec.tracked_cols.is_empty() {
        spec.natural_key.clone()
    } else {
        spec.tracked_cols.clone()
    };
    let hash_expr = compile_payload_hash_expr(&hash_cols, Some("src"), dialect)?;

    let mut select_items = vec![format!("{sk_expr} AS {}", dialect.quote_ident(&spec.surrogate_key))];
    for nk in &spec.natural_key {
        let q = dialect.quote_ident(nk);
        select_items.push(format!("src.{q}"));
    }
    for col in &spec.tracked_cols {
        if !spec.natural_key.contains(col) {
            let q = dialect.quote_ident(col);
            select_items.push(format!("src.{q}"));
        }
    }
    select_items.push(format!("{hash_expr} AS \"payload_hash\""));

    let unknown_union = if spec.unknown_member {
        let mut unk_cols = vec![format!("'-1' AS {}", dialect.quote_ident(&spec.surrogate_key))];
        for nk in &spec.natural_key {
            unk_cols.push(format!("'__UNKNOWN__' AS {}", dialect.quote_ident(nk)));
        }
        for col in &spec.tracked_cols {
            if !spec.natural_key.contains(col) {
                unk_cols.push(format!("NULL AS {}", dialect.quote_ident(col)));
            }
        }
        unk_cols.push("'__UNKNOWN_HASH__' AS \"payload_hash\"".to_owned());
        format!("\nUNION ALL\nSELECT {}", unk_cols.join(", "))
    } else {
        String::new()
    };

    let sql = format!(
        "SELECT\n  {}\nFROM __scd_src src{unknown_union}",
        select_items.join(",\n  ")
    );
    let query = SqlQuerySpec::new(sql).with_cte("__scd_src", spec.source_query.clone())?;
    let mut model = ModelDef::new(
        spec.id.clone(),
        query,
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Merge {
                unique_key: spec.natural_key.clone(),
                watermark_col: None,
                update_cols: Some(spec.tracked_cols.clone()),
            },
        },
    )?;
    model.owner.clone_from(&spec.owner);

    let checks = vec![
        SqlCheckSpec::NotNull {
            id: Ident::parse(format!("nn_{}", spec.surrogate_key.as_str()))?,
            column: spec.surrogate_key.clone(),
            severity: SqlCheckSeverity::Critical,
        },
        SqlCheckSpec::Unique {
            id: Ident::parse(format!("uq_{}_nk", spec.id))?,
            columns: spec.natural_key.clone(),
            severity: SqlCheckSeverity::Critical,
        },
    ];

    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "scd_type1".to_owned(),
    })
}

/// Compiles an SCD Type 2 / Type 6 (hybrid 0+1+2+3) dimension model supporting both
/// full **Bitemporal** storage (default) and **`ValidTimeOnly`** (non-bitemporal legacy adoption).
pub fn compile_scd_dimension_model(
    spec: &ScdDimensionSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.natural_key.is_empty() {
        return Err(SqlError::InvalidSpec(
            "SCD dimension requires at least one natural_key column".to_owned(),
        ));
    }

    // Surrogate key includes natural_key + effective timestamp so each historical version is unique.
    let mut sk_cols = spec.natural_key.clone();
    sk_cols.push(spec.source_effective_col.clone());
    let sk_expr =
        compile_surrogate_key_expr(&sk_cols, Some("o"), &spec.sk_strategy, true, dialect)?;

    let mut hash_cols: Vec<Ident> = Vec::new();
    for c in spec
        .type0_cols
        .iter()
        .chain(spec.type2_cols.iter())
        .chain(spec.type1_cols.iter())
    {
        if !hash_cols.contains(c) {
            hash_cols.push(c.clone());
        }
    }
    if hash_cols.is_empty() {
        hash_cols.clone_from(&spec.natural_key);
    }
    let hash_expr = compile_payload_hash_expr(&hash_cols, Some("o"), dialect)?;

    let part_by = spec
        .natural_key
        .iter()
        .map(|k| format!("o.{}", dialect.quote_ident(k)))
        .collect::<Vec<_>>()
        .join(", ");
    let eff_q = dialect.quote_ident(&spec.source_effective_col);

    let (start_col, end_col, is_bitemporal, is_current_col, nullable_open_end) = match &spec.temporality
    {
        ScdTemporality::Bitemporal {
            valid_from_col,
            valid_to_col,
            ..
        } => (valid_from_col, valid_to_col, true, None, false),
        ScdTemporality::ValidTimeOnly {
            valid_from_col,
            valid_to_col,
            is_current_col,
            nullable_open_end,
        } => (
            valid_from_col,
            valid_to_col,
            false,
            is_current_col.as_ref(),
            *nullable_open_end,
        ),
    };

    let open_end_lit = if nullable_open_end {
        "NULL".to_owned()
    } else {
        match dialect {
            SqlDialect::PostgreSql => format!("TIMESTAMPTZ '{BITEMPORAL_INFINITY_TS}'"),
            SqlDialect::DataFusion | SqlDialect::Databricks | SqlDialect::Snowflake => {
                format!("TIMESTAMP '{BITEMPORAL_INFINITY_TS}'")
            }
        }
    };

    let mut projections = vec![format!("{sk_expr} AS {}", dialect.quote_ident(&spec.surrogate_key))];
    let mut emitted = vec![spec.surrogate_key.clone()];
    for nk in &spec.natural_key {
        let q = dialect.quote_ident(nk);
        projections.push(format!("o.{q}"));
        emitted.push(nk.clone());
    }
    for c in &spec.type0_cols {
        if !emitted.contains(c) {
            let q = dialect.quote_ident(c);
            projections.push(format!("FIRST_VALUE(o.{q}) OVER (PARTITION BY {part_by} ORDER BY o.{eff_q}) AS {q}"));
            emitted.push(c.clone());
        }
    }
    for c in &spec.type1_cols {
        if !emitted.contains(c) {
            let q = dialect.quote_ident(c);
            // Type 1 / Type 6 hybrid: stamp latest known value across all historical versions!
            projections.push(format!(
                "LAST_VALUE(o.{q}) OVER (PARTITION BY {part_by} ORDER BY o.{eff_q} ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS {q}"
            ));
            emitted.push(c.clone());
        }
    }
    for c in &spec.type2_cols {
        if !emitted.contains(c) {
            let q = dialect.quote_ident(c);
            projections.push(format!("o.{q}"));
            emitted.push(c.clone());
        }
    }
    for pair in &spec.type3_cols {
        let q_src = dialect.quote_ident(&pair.col);
        let q_prev = dialect.quote_ident(&pair.prev_col);
        projections.push(format!(
            "LAG(o.{q_src}) OVER (PARTITION BY {part_by} ORDER BY o.{eff_q}) AS {q_prev}"
        ));
    }

    let lead_expr = format!("LEAD(o.{eff_q}) OVER (PARTITION BY {part_by} ORDER BY o.{eff_q})");
    projections.push(format!("o.{eff_q} AS {}", dialect.quote_ident(start_col)));
    projections.push(format!(
        "COALESCE({lead_expr}, {open_end_lit}) AS {}",
        dialect.quote_ident(end_col)
    ));
    if let Some(cur_col) = is_current_col {
        projections.push(format!(
            "CASE WHEN {lead_expr} IS NULL THEN TRUE ELSE FALSE END AS {}",
            dialect.quote_ident(cur_col)
        ));
    }
    if is_bitemporal {
        projections.push("CURRENT_TIMESTAMP AS \"system_from\"".to_owned());
        projections.push(format!("{open_end_lit} AS \"system_to\""));
        projections.push("FALSE AS \"is_deleted\"".to_owned());
    }
    projections.push(format!("{hash_expr} AS \"payload_hash\""));

    let sql = format!(
        "SELECT\n  {}\nFROM __scd_ordered o",
        projections.join(",\n  ")
    );
    let query = SqlQuerySpec::new(sql).with_cte("__scd_ordered", spec.source_query.clone())?;

    let materialization = if is_bitemporal {
        let schema = BitemporalSchema::canonical(spec.natural_key.clone())?;
        Materialization::Bitemporal {
            target: spec.target.clone(),
            schema,
            wap_enabled: spec.wap_enabled,
        }
    } else if spec.wap_enabled {
        Materialization::WapTable {
            target: spec.target.clone(),
            branch_prefix: format!("wap_{}", spec.id),
        }
    } else {
        Materialization::Table {
            target: spec.target.clone(),
        }
    };

    let mut model = ModelDef::new(spec.id.clone(), query, materialization)?;
    model.owner.clone_from(&spec.owner);

    let pattern_kind = match (
        is_bitemporal,
        !spec.type1_cols.is_empty(),
        !spec.type3_cols.is_empty(),
    ) {
        (true, true, _) | (true, _, true) => "scd_type6_bitemporal",
        (false, true, _) | (false, _, true) => "scd_type6_valid_time",
        (true, false, false) => "scd_type2_bitemporal",
        (false, false, false) => "scd_type2_valid_time",
    };

    let mut checks = vec![
        SqlCheckSpec::NotNull {
            id: Ident::parse(format!("nn_{}", spec.surrogate_key.as_str()))?,
            column: spec.surrogate_key.clone(),
            severity: SqlCheckSeverity::Critical,
        },
        SqlCheckSpec::Unique {
            id: Ident::parse(format!("uq_{}", spec.surrogate_key.as_str()))?,
            columns: vec![spec.surrogate_key.clone()],
            severity: SqlCheckSeverity::Critical,
        },
    ];
    if !nullable_open_end {
        checks.push(SqlCheckSpec::RowPredicate {
            id: Ident::parse(format!("valid_interval_{}", spec.id))?,
            predicate_sql: format!(
                "{} < {}",
                dialect.quote_ident(start_col),
                dialect.quote_ident(end_col)
            ),
            severity: SqlCheckSeverity::Critical,
        });
    }

    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: pattern_kind.to_owned(),
    })
}

/// Generated incremental SCD Type 2 / Bitemporal target-table diff plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScdIncrementalDiffPlan {
    pub model_id: String,
    pub target_table: String,
    /// Staging query joining incoming rows against open target rows via `FULL OUTER JOIN`
    /// to classify `INSERT`, `EXPIRE_AND_INSERT`, `TYPE1_OVERWRITE`, `TYPE0_DRIFT`, or `NOOP`.
    pub target_diff_sql: String,
    /// Dialect-aware `MERGE INTO` closing superseded open intervals on the target table.
    pub close_superseded_sql: String,
    /// Query computing `[affected_min_valid_from, affected_max_valid_to)` for downstream
    /// restatement propagation in `portico_model_watermarks`.
    pub affected_window_sql: String,
}

/// Compiles an incremental target-table diff & interval-closeout SQL plan for an existing
/// SCD Type 2 / Type 6 / Bitemporal dimension table.
pub fn compile_scd2_incremental_diff_sql(
    spec: &ScdDimensionSpec,
    stage_table: &str,
    dialect: SqlDialect,
) -> Result<ScdIncrementalDiffPlan, SqlError> {
    if spec.natural_key.is_empty() {
        return Err(SqlError::InvalidSpec(
            "SCD incremental diff requires at least one natural_key column".to_owned(),
        ));
    }
    let (start_col, end_col, is_bitemporal, nullable_open_end) = match &spec.temporality {
        ScdTemporality::Bitemporal {
            valid_from_col,
            valid_to_col,
            ..
        } => (valid_from_col, valid_to_col, true, false),
        ScdTemporality::ValidTimeOnly {
            valid_from_col,
            valid_to_col,
            nullable_open_end,
            ..
        } => (valid_from_col, valid_to_col, false, *nullable_open_end),
    };
    let start_q = dialect.quote_ident(start_col);
    let end_q = dialect.quote_ident(end_col);
    let sk_q = dialect.quote_ident(&spec.surrogate_key);
    let nk_join = spec
        .natural_key
        .iter()
        .map(|k| {
            let q = dialect.quote_ident(k);
            format!("s.{q} = t.{q}")
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let nk_select = spec
        .natural_key
        .iter()
        .map(|k| {
            let q = dialect.quote_ident(k);
            format!("COALESCE(s.{q}, t.{q}) AS {q}")
        })
        .collect::<Vec<_>>()
        .join(",\n  ");
    let open_filter = if is_bitemporal {
        format!(
            "\"system_to\" = TIMESTAMP '{BITEMPORAL_INFINITY_TS}' AND {end_q} = TIMESTAMP '{BITEMPORAL_INFINITY_TS}'"
        )
    } else if nullable_open_end {
        format!("{end_q} IS NULL")
    } else {
        format!("{end_q} = TIMESTAMP '{BITEMPORAL_INFINITY_TS}'")
    };

    let type0_drift_expr = if spec.type0_cols.is_empty() {
        "FALSE".to_owned()
    } else {
        spec.type0_cols
            .iter()
            .map(|c| {
                let q = dialect.quote_ident(c);
                format!("(t.{q} IS NOT NULL AND s.{q} IS NOT NULL AND t.{q} <> s.{q})")
            })
            .collect::<Vec<_>>()
            .join(" OR ")
    };

    let target_diff_sql = format!(
        "WITH __open_target AS (\n  SELECT * FROM {} WHERE {open_filter}\n)\n\
         SELECT\n  {nk_select},\n  s.{sk_q} AS incoming_sk,\n  t.{sk_q} AS existing_sk,\n  \
         s.{start_q} AS incoming_valid_from,\n  t.{start_q} AS existing_valid_from,\n  \
         CASE\n    \
         WHEN t.{sk_q} IS NULL THEN 'INSERT'\n    \
         WHEN s.{sk_q} IS NULL THEN 'UNCHANGED'\n    \
         WHEN ({type0_drift_expr}) THEN 'TYPE0_DRIFT'\n    \
         WHEN COALESCE(s.\"payload_hash\", '') <> COALESCE(t.\"payload_hash\", '') THEN 'EXPIRE_AND_INSERT'\n    \
         ELSE 'NOOP'\n  END AS scd_action\n\
         FROM {stage_table} s\n\
         FULL OUTER JOIN __open_target t ON {nk_join}",
        spec.target
    );

    let close_set = if is_bitemporal {
        format!(
            "{end_q} = src.{start_q}, \"system_to\" = CURRENT_TIMESTAMP"
        )
    } else {
        format!("{end_q} = src.{start_q}")
    };
    let close_superseded_sql = format!(
        "MERGE INTO {} AS tgt\nUSING {stage_table} AS src\nON {}\n\
         WHEN MATCHED AND tgt.{open_filter} AND COALESCE(tgt.\"payload_hash\", '') <> COALESCE(src.\"payload_hash\", '') THEN\n  \
         UPDATE SET {close_set}",
        spec.target,
        spec.natural_key
            .iter()
            .map(|k| {
                let q = dialect.quote_ident(k);
                format!("tgt.{q} = src.{q}")
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    );

    let affected_window_sql = format!(
        "SELECT\n  MIN(incoming_valid_from) AS affected_min_valid_from,\n  \
         MAX(COALESCE(incoming_valid_from, existing_valid_from)) AS affected_max_valid_to,\n  \
         COUNT(*) AS affected_row_count\n\
         FROM ({target_diff_sql}) __diff\n\
         WHERE scd_action IN ('INSERT', 'EXPIRE_AND_INSERT')"
    );

    Ok(ScdIncrementalDiffPlan {
        model_id: spec.id.clone(),
        target_table: spec.target.clone(),
        target_diff_sql,
        close_superseded_sql,
        affected_window_sql,
    })
}
