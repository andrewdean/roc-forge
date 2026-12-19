//! Full Data Vault 2.0 Pattern Suite:
//! - Staging Hash Key & Hash Diff generator (`compile_dv_stage_hashes_model`)
//! - Raw Vault: `Hub`, `Link` (Standard / Non-Historized Transactional / Hierarchical),
//!   `Satellite` (Standard / Bitemporal / Effectivity / Multi-Active)
//! - Business Vault: `PIT` (Point-In-Time snapshot table) & `Bridge` (multi-hop Hub-Link-Hub)
//! - Information Mart: `to_kimball_dim` & `to_kimball_fact` Star projections over Vault + PIT!

use serde::{Deserialize, Serialize};

use crate::compiler::SqlQuerySpec;
use crate::model::{ModelDef, SqlCheckSeverity, SqlCheckSpec};
use crate::patterns::scd::CompiledPatternModel;
use crate::patterns::surrogate_key::{
    SurrogateKeyStrategy, compile_payload_hash_expr, compile_surrogate_key_expr,
};
use crate::temporal::{BITEMPORAL_INFINITY_TS, BitemporalSchema};
use crate::types::{Ident, IncrementalStrategy, Materialization, SqlDialect, SqlError};

/// Named hash key declaration inside a Data Vault staging model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvHashKeyDef {
    pub name: Ident,
    pub cols: Vec<Ident>,
}

/// Staging model specification that computes normalized Hub/Link Hash Keys (`UPPER(TRIM(...))`)
/// and Satellite Hash Diffs once in a single `Ephemeral` CTE.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvStageHashesSpec {
    pub id: String,
    pub source_ref: String,
    pub record_source: String,
    #[serde(default = "default_load_dts")]
    pub load_dts_col: Ident,
    #[serde(default)]
    pub sk_strategy: SurrogateKeyStrategy,
    pub hash_keys: Vec<DvHashKeyDef>,
    #[serde(default)]
    pub hash_diffs: Vec<DvHashKeyDef>,
}

fn default_load_dts() -> Ident {
    Ident::parse("load_dts").expect("valid constant")
}

/// Compiles a Data Vault 2.0 staging model computing all Hub/Link hash keys and Satellite hash diffs.
pub fn compile_dv_stage_hashes_model(
    spec: &DvStageHashesSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let mut items = vec!["s.*".to_owned()];
    for hk in &spec.hash_keys {
        let expr = compile_surrogate_key_expr(&hk.cols, Some("s"), &spec.sk_strategy, true, dialect)?;
        items.push(format!("{expr} AS {}", dialect.quote_ident(&hk.name)));
    }
    for hd in &spec.hash_diffs {
        let expr = compile_payload_hash_expr(&hd.cols, Some("s"), dialect)?;
        items.push(format!("{expr} AS {}", dialect.quote_ident(&hd.name)));
    }
    let ldts_q = dialect.quote_ident(&spec.load_dts_col);
    items.push(format!("s.{ldts_q} AS \"load_dts\""));
    items.push(format!(
        "'{}' AS \"record_source\"",
        spec.record_source.replace('\'', "''")
    ));

    let sql = format!("SELECT\n  {}\nFROM {} s", items.join(",\n  "), spec.source_ref);
    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Ephemeral,
    )?;
    Ok(CompiledPatternModel {
        model,
        recommended_checks: Vec::new(),
        pattern_kind: "data_vault_stage_hashes".to_owned(),
    })
}

/// Data Vault 2.0 Hub specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvHubSpec {
    pub id: String,
    pub stage_ref: String,
    pub target: String,
    pub hash_key: Ident,
    pub business_keys: Vec<Ident>,
}

/// Compiles an insert-only deduplicated Data Vault 2.0 Hub (`ROW_NUMBER = 1` by earliest `load_dts`).
pub fn compile_dv_hub_model(
    spec: &DvHubSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.business_keys.is_empty() {
        return Err(SqlError::InvalidSpec(
            "Data Vault Hub requires at least one business key".to_owned(),
        ));
    }
    let hk_q = dialect.quote_ident(&spec.hash_key);
    let bks = spec
        .business_keys
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");

    let sql = format!(
        "WITH __hub_dedup AS (\n  \
           SELECT\n    {hk_q},\n    {bks},\n    \"load_dts\",\n    \"record_source\",\n    \
           ROW_NUMBER() OVER (PARTITION BY {hk_q} ORDER BY \"load_dts\" ASC) AS \"__rn\"\n  \
           FROM {}\n  \
           WHERE {hk_q} IS NOT NULL\n\
         )\n\
         SELECT {hk_q}, {bks}, \"load_dts\", \"record_source\"\n\
         FROM __hub_dedup\n\
         WHERE \"__rn\" = 1",
        spec.stage_ref
    );

    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Merge {
                unique_key: vec![spec.hash_key.clone()],
                watermark_col: Some(Ident::parse("load_dts")?),
                update_cols: Some(Vec::new()), // Insert-only Hub!
            },
        },
    )?;

    let checks = vec![
        SqlCheckSpec::NotNull {
            id: Ident::parse(format!("nn_{}", spec.hash_key.as_str()))?,
            column: spec.hash_key.clone(),
            severity: SqlCheckSeverity::Critical,
        },
        SqlCheckSpec::Unique {
            id: Ident::parse(format!("uq_{}", spec.hash_key.as_str()))?,
            columns: vec![spec.hash_key.clone()],
            severity: SqlCheckSeverity::Critical,
        },
    ];
    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "data_vault_hub".to_owned(),
    })
}

/// Data Vault 2.0 Link specification (standard, non-historized transactional, or hierarchical).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvLinkSpec {
    pub id: String,
    pub stage_ref: String,
    pub target: String,
    pub hash_key: Ident,
    pub hub_keys: Vec<Ident>,
    #[serde(default)]
    pub degenerate_cols: Vec<Ident>,
}

/// Compiles an insert-only Data Vault 2.0 Link model.
pub fn compile_dv_link_model(
    spec: &DvLinkSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.hub_keys.len() < 2 {
        return Err(SqlError::InvalidSpec(
            "Data Vault Link requires at least 2 parent hub_keys".to_owned(),
        ));
    }
    let hk_q = dialect.quote_ident(&spec.hash_key);
    let mut cols: Vec<String> = spec
        .hub_keys
        .iter()
        .chain(spec.degenerate_cols.iter())
        .map(|c| dialect.quote_ident(c))
        .collect();
    cols.push("\"load_dts\"".to_owned());
    cols.push("\"record_source\"".to_owned());
    let col_list = cols.join(", ");

    let sql = format!(
        "WITH __lnk_dedup AS (\n  \
           SELECT\n    {hk_q},\n    {col_list},\n    \
           ROW_NUMBER() OVER (PARTITION BY {hk_q} ORDER BY \"load_dts\" ASC) AS \"__rn\"\n  \
           FROM {}\n  \
           WHERE {hk_q} IS NOT NULL\n\
         )\n\
         SELECT {hk_q}, {col_list}\n\
         FROM __lnk_dedup\n\
         WHERE \"__rn\" = 1",
        spec.stage_ref
    );

    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Merge {
                unique_key: vec![spec.hash_key.clone()],
                watermark_col: Some(Ident::parse("load_dts")?),
                update_cols: Some(Vec::new()),
            },
        },
    )?;
    let checks = vec![SqlCheckSpec::Unique {
        id: Ident::parse(format!("uq_{}", spec.hash_key.as_str()))?,
        columns: vec![spec.hash_key.clone()],
        severity: SqlCheckSeverity::Critical,
    }];
    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "data_vault_link".to_owned(),
    })
}

/// Data Vault 2.0 Satellite specification (standard, bitemporal, effectivity, or multi-active).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvSatelliteSpec {
    pub id: String,
    pub stage_ref: String,
    pub target: String,
    pub parent_hash_key: Ident,
    pub hash_diff: Ident,
    pub payload_cols: Vec<Ident>,
    /// Optional sub-sequence column for Multi-Active Satellites (MA-Sat).
    #[serde(default)]
    pub sub_seq_col: Option<Ident>,
    /// Optional business effective timestamp for Bitemporal / Effectivity Satellites.
    #[serde(default)]
    pub valid_from_col: Option<Ident>,
    #[serde(default)]
    pub bitemporal: bool,
}

/// Compiles a Data Vault 2.0 Satellite with intra-batch `hash_diff` change suppression (`LAG` dedup).
pub fn compile_dv_satellite_model(
    spec: &DvSatelliteSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let pk_q = dialect.quote_ident(&spec.parent_hash_key);
    let hd_q = dialect.quote_ident(&spec.hash_diff);
    let mut part_cols = vec![pk_q.clone()];
    if let Some(sub) = &spec.sub_seq_col {
        part_cols.push(dialect.quote_ident(sub));
    }
    let part_by = part_cols.join(", ");

    let mut payload_list: Vec<String> = spec
        .payload_cols
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect();
    if let Some(sub) = &spec.sub_seq_col {
        payload_list.push(dialect.quote_ident(sub));
    }
    let payload_sql = payload_list.join(", ");

    let inf_lit = match dialect {
        SqlDialect::PostgreSql => format!("TIMESTAMPTZ '{BITEMPORAL_INFINITY_TS}'"),
        SqlDialect::DataFusion | SqlDialect::Databricks | SqlDialect::Snowflake => {
            format!("TIMESTAMP '{BITEMPORAL_INFINITY_TS}'")
        }
    };

    let bt_extra = if spec.bitemporal {
        let vf_src = spec
            .valid_from_col
            .as_ref()
            .map_or_else(|| "\"load_dts\"".to_owned(), |c| dialect.quote_ident(c));
        format!(
            ",\n  {vf_src} AS \"valid_from\",\n  \
             COALESCE(LEAD({vf_src}) OVER (PARTITION BY {part_by} ORDER BY \"load_dts\"), {inf_lit}) AS \"valid_to\",\n  \
             \"load_dts\" AS \"system_from\",\n  \
             {inf_lit} AS \"system_to\",\n  \
             FALSE AS \"is_deleted\""
        )
    } else {
        String::new()
    };

    let sql = format!(
        "WITH __sat_changes AS (\n  \
           SELECT\n    {pk_q},\n    \"load_dts\",\n    \"record_source\",\n    {hd_q},\n    {payload_sql},\n    \
           LAG({hd_q}) OVER (PARTITION BY {part_by} ORDER BY \"load_dts\" ASC) AS \"__prev_hd\"\n  \
           FROM {}\n\
         )\n\
         SELECT\n  {pk_q},\n  \"load_dts\",\n  \"record_source\",\n  {hd_q} AS \"payload_hash\",\n  {payload_sql}{bt_extra}\n\
         FROM __sat_changes\n\
         WHERE \"__prev_hd\" IS NULL OR \"__prev_hd\" <> {hd_q}",
        spec.stage_ref
    );

    let materialization = if spec.bitemporal {
        let mut bk = vec![spec.parent_hash_key.clone()];
        if let Some(sub) = &spec.sub_seq_col {
            bk.push(sub.clone());
        }
        Materialization::Bitemporal {
            target: spec.target.clone(),
            schema: BitemporalSchema::canonical(bk)?,
            wap_enabled: true,
        }
    } else {
        let mut uk = vec![spec.parent_hash_key.clone(), Ident::parse("load_dts")?];
        if let Some(sub) = &spec.sub_seq_col {
            uk.push(sub.clone());
        }
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Merge {
                unique_key: uk,
                watermark_col: Some(Ident::parse("load_dts")?),
                update_cols: Some(Vec::new()),
            },
        }
    };

    let model = ModelDef::new(spec.id.clone(), SqlQuerySpec::new(sql), materialization)?;
    let checks = vec![SqlCheckSpec::NotNull {
        id: Ident::parse(format!("nn_{}_hk", spec.id))?,
        column: spec.parent_hash_key.clone(),
        severity: SqlCheckSeverity::Critical,
    }];
    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: if spec.bitemporal {
            "data_vault_bitemporal_satellite".to_owned()
        } else {
            "data_vault_satellite".to_owned()
        },
    })
}

/// Satellite reference inside a Data Vault Point-In-Time (PIT) table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvPitSatRef {
    pub sat_ref: String,
    pub alias: Ident,
}

/// Data Vault 2.0 Point-In-Time (PIT) snapshot table specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvPitSpec {
    pub id: String,
    pub hub_ref: String,
    pub hash_key: Ident,
    pub date_spine_ref: String,
    #[serde(default = "default_cal_date")]
    pub spine_date_col: Ident,
    pub satellites: Vec<DvPitSatRef>,
    pub target: String,
}

fn default_cal_date() -> Ident {
    Ident::parse("calendar_date").expect("valid constant")
}

/// Compiles a Data Vault 2.0 Point-In-Time (PIT) table pre-resolving each Satellite's
/// effective `load_dts` per `(hash_key, as_of_date)` with deterministic ghost sentinel fallback!
pub fn compile_dv_pit_model(
    spec: &DvPitSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.satellites.is_empty() {
        return Err(SqlError::InvalidSpec(
            "Data Vault PIT requires at least one satellite".to_owned(),
        ));
    }
    let hk_q = dialect.quote_ident(&spec.hash_key);
    let dt_q = dialect.quote_ident(&spec.spine_date_col);
    let ghost_ts = match dialect {
        SqlDialect::PostgreSql => "TIMESTAMPTZ '1900-01-01T00:00:00Z'",
        SqlDialect::DataFusion | SqlDialect::Databricks | SqlDialect::Snowflake => {
            "TIMESTAMP '1900-01-01T00:00:00Z'"
        }
    };

    let mut select_cols = vec![format!("h.{hk_q}"), format!("d.{dt_q} AS \"as_of_date\"")];
    let mut joins = Vec::new();
    for sat in &spec.satellites {
        let a = sat.alias.as_str();
        select_cols.push(format!(
            "COALESCE(MAX({a}.\"load_dts\"), {ghost_ts}) AS \"{a}_load_dts\""
        ));
        joins.push(format!(
            "LEFT JOIN {} {a}\n  ON h.{hk_q} = {a}.{hk_q}\n AND {a}.\"load_dts\" <= d.{dt_q}",
            sat.sat_ref
        ));
    }

    let sql = format!(
        "SELECT\n  {}\nFROM {} h\nCROSS JOIN {} d\n{}\nGROUP BY h.{hk_q}, d.{dt_q}",
        select_cols.join(",\n  "),
        spec.hub_ref,
        spec.date_spine_ref,
        joins.join("\n")
    );

    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Table {
            target: spec.target.clone(),
        },
    )?;
    let checks = vec![SqlCheckSpec::Unique {
        id: Ident::parse(format!("uq_{}_pit", spec.id))?,
        columns: vec![spec.hash_key.clone(), Ident::parse("as_of_date")?],
        severity: SqlCheckSeverity::Critical,
    }];
    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "data_vault_pit".to_owned(),
    })
}

/// Hop step inside a Data Vault 2.0 multi-hop Bridge Table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvBridgeHop {
    pub table_ref: String,
    pub alias: Ident,
    pub join_key_left: Ident,
    pub join_key_right: Ident,
    pub left_alias: Ident,
    #[serde(default)]
    pub select_cols: Vec<Ident>,
}

/// Data Vault 2.0 Bridge table specification flattening multi-hop Hub-Link-Hub paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvBridgeSpec {
    pub id: String,
    pub root_hub_ref: String,
    pub root_alias: Ident,
    pub root_cols: Vec<Ident>,
    pub hops: Vec<DvBridgeHop>,
    pub target: String,
}

/// Compiles a Data Vault 2.0 Bridge table pre-joining multi-hop Hub-Link-Hub keys.
pub fn compile_dv_bridge_model(
    spec: &DvBridgeSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let ra = spec.root_alias.as_str();
    let mut cols: Vec<String> = spec
        .root_cols
        .iter()
        .map(|c| format!("{ra}.{}", dialect.quote_ident(c)))
        .collect();
    let mut joins = Vec::new();
    for hop in &spec.hops {
        let ha = hop.alias.as_str();
        let la = hop.left_alias.as_str();
        joins.push(format!(
            "LEFT JOIN {} {ha} ON {la}.{} = {ha}.{}",
            hop.table_ref,
            dialect.quote_ident(&hop.join_key_left),
            dialect.quote_ident(&hop.join_key_right),
        ));
        for c in &hop.select_cols {
            cols.push(format!("{ha}.{}", dialect.quote_ident(c)));
        }
    }
    let sql = format!(
        "SELECT\n  {}\nFROM {} {ra}\n{}",
        cols.join(",\n  "),
        spec.root_hub_ref,
        joins.join("\n")
    );
    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Table {
            target: spec.target.clone(),
        },
    )?;
    Ok(CompiledPatternModel {
        model,
        recommended_checks: Vec::new(),
        pattern_kind: "data_vault_bridge".to_owned(),
    })
}

/// Satellite column selection when projecting a Data Vault PIT + Hub into a Kimball Star Dimension.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvMartSatProjection {
    pub sat_ref: String,
    pub pit_alias: Ident,
    pub cols: Vec<Ident>,
}

/// Specification for projecting a Kimball Star Dimension over a Data Vault Hub + PIT + Satellites.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DvToKimballDimSpec {
    pub id: String,
    pub hub_ref: String,
    pub pit_ref: String,
    pub hash_key: Ident,
    pub business_keys: Vec<Ident>,
    pub satellites: Vec<DvMartSatProjection>,
    pub target: String,
    #[serde(default)]
    pub materialize_as_table: bool,
}

/// Projects a clean Kimball Star Dimension (`View` or materialized Gold `Table`) directly
/// over a Data Vault 2.0 Hub + PIT + N Satellites using fast equi-joins on `(hash_key, load_dts)`.
pub fn compile_dv_to_kimball_dim_model(
    spec: &DvToKimballDimSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let hk_q = dialect.quote_ident(&spec.hash_key);
    let mut select_cols = vec![format!("p.{hk_q}"), "p.\"as_of_date\"".to_owned()];
    for bk in &spec.business_keys {
        select_cols.push(format!("h.{}", dialect.quote_ident(bk)));
    }
    let mut joins = vec![format!(
        "INNER JOIN {} h ON p.{hk_q} = h.{hk_q}",
        spec.hub_ref
    )];
    for sat in &spec.satellites {
        let a = sat.pit_alias.as_str();
        joins.push(format!(
            "LEFT JOIN {} {a} ON p.{hk_q} = {a}.{hk_q} AND p.\"{a}_load_dts\" = {a}.\"load_dts\"",
            sat.sat_ref
        ));
        for c in &sat.cols {
            select_cols.push(format!("{a}.{}", dialect.quote_ident(c)));
        }
    }

    let sql = format!(
        "SELECT\n  {}\nFROM {} p\n{}",
        select_cols.join(",\n  "),
        spec.pit_ref,
        joins.join("\n")
    );
    let mat = if spec.materialize_as_table {
        Materialization::WapTable {
            target: spec.target.clone(),
            branch_prefix: format!("wap_{}", spec.id),
        }
    } else {
        Materialization::View {
            target: spec.target.clone(),
        }
    };
    let model = ModelDef::new(spec.id.clone(), SqlQuerySpec::new(sql), mat)?;
    Ok(CompiledPatternModel {
        model,
        recommended_checks: Vec::new(),
        pattern_kind: "data_vault_kimball_dim_mart".to_owned(),
    })
}
