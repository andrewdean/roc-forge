//! Pure-Roc 0.1.0 built-in modules for reusable Data Engineering patterns:
//! `Scd.*`, `Kimball.*`, `Cdc.*`, `Incremental.*`, `Medallion.*`, `DataVault.*`, and `Semantic.*`.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{ScriptError, ScriptValue};
use roc_forge_sql::patterns::{
    BridgeTableSpec, BronzeModelSpec, CdcDeleteMode, CdcMode, CdcNormalizeSpec, CdcSourceFormat,
    CuratedLayerSpec, DateSpineSpec, DimLookupSpec, DimTemporalJoin, DvBridgeSpec, DvHashKeyDef,
    DvHubSpec, DvLinkSpec, DvMartSatProjection, DvPitSatRef, DvPitSpec, DvSatelliteSpec,
    DvStageHashesSpec, DvToKimballDimSpec, JunkDimSpec, KimballFactSpec, LateDimPolicy,
    MedallionLayer, SavedQueryExportSpec, ScdDimensionSpec, ScdTemporality, ScdType1Spec,
    ScdType3Pair, SemanticBundleSpec, SemanticEntitySpec, SemanticFkSpec, SemanticMetricSpec,
    SemanticSavedQuerySpec, SemanticValidityWindowSpec, SurrogateKeyStrategy,
    compile_bridge_table_model, compile_bronze_model, compile_cdc_normalize_model,
    compile_curated_medallion_model, compile_date_spine_model, compile_dv_bridge_model,
    compile_dv_hub_model, compile_dv_link_model, compile_dv_pit_model, compile_dv_satellite_model,
    compile_dv_stage_hashes_model, compile_dv_to_kimball_dim_model, compile_incremental_merge_sql,
    compile_junk_dim_model, compile_kimball_fact_model, compile_late_dim_stub_models,
    compile_role_playing_view, compile_scd_dimension_model, compile_scd_type1_model,
    compile_scd2_incremental_diff_sql, compile_semantic_bundle, compile_surrogate_key_expr,
    parse_metricflow_yaml, plan_microbatch_windows, validate_medallion_boundaries,
};
use roc_forge_sql::{
    Ident, MicrobatchGranularity, ModelDef, ModelId, SqlCheckSpec, SqlDialect, SqlQuerySpec,
    ValidatedModelDag,
};
use serde_json::Value as JsonValue;

use crate::env::Val;

fn err_host(module: &str, msg: impl Into<String>) -> ScriptError {
    ScriptError::HostError {
        module: module.to_owned(),
        function: "pattern".to_owned(),
        message: msg.into(),
    }
}

fn check_arity(callee: &str, args: &[Val], expected: usize) -> Result<(), ScriptError> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(ScriptError::InvalidArity {
            callee: callee.to_owned(),
            expected,
            found: args.len(),
        })
    }
}

fn as_rec<'a>(val: &'a Val, ctx: &str) -> Result<&'a BTreeMap<Arc<str>, Val>, ScriptError> {
    match val {
        Val::Record(rec) => Ok(rec.as_ref()),
        other => Err(ScriptError::TypeMismatch {
            expected: "Record".to_owned(),
            found: other.type_name().to_owned(),
            context: ctx.to_owned(),
        }),
    }
}

fn val_to_json(val: &Val) -> Result<JsonValue, ScriptError> {
    Ok(val.to_script_value()?.to_json())
}

fn json_to_val(j: &JsonValue) -> Val {
    Val::from_script_value(&ScriptValue::from_json(j))
}

macro_rules! to_val {
    ($module:expr, $v:expr) => {{
        let j = serde_json::to_value($v).map_err(|e| err_host($module, e.to_string()))?;
        Ok(json_to_val(&j))
    }};
}

fn get_str<'a>(rec: &'a BTreeMap<Arc<str>, Val>, key: &str) -> Option<&'a str> {
    rec.get(key).and_then(|v| v.as_str(key).ok())
}

fn req_str<'a>(module: &str, rec: &'a BTreeMap<Arc<str>, Val>, key: &str) -> Result<&'a str, ScriptError> {
    get_str(rec, key).ok_or_else(|| err_host(module, format!("missing string field `{key}`")))
}

fn get_bool(rec: &BTreeMap<Arc<str>, Val>, key: &str, default: bool) -> bool {
    rec.get(key)
        .and_then(|v| v.as_bool(key).ok())
        .unwrap_or(default)
}

fn parse_dialect_from_rec(module: &str, rec: &BTreeMap<Arc<str>, Val>) -> Result<SqlDialect, ScriptError> {
    let raw = get_str(rec, "dialect").unwrap_or("datafusion");
    SqlDialect::parse(raw).map_err(|e| err_host(module, e.to_string()))
}

fn parse_idents(module: &str, rec: &BTreeMap<Arc<str>, Val>, key: &str) -> Result<Vec<Ident>, ScriptError> {
    let Some(v) = rec.get(key) else {
        return Ok(Vec::new());
    };
    let list = v.as_list(key)?;
    list.iter()
        .map(|item| Ident::parse(item.as_str(key)?).map_err(|e| err_host(module, e.to_string())))
        .collect()
}

fn parse_strings(rec: &BTreeMap<Arc<str>, Val>, key: &str) -> Result<Vec<String>, ScriptError> {
    let Some(v) = rec.get(key) else {
        return Ok(Vec::new());
    };
    let list = v.as_list(key)?;
    list.iter()
        .map(|item| Ok(item.as_str(key)?.to_owned()))
        .collect()
}

fn parse_sql_query(module: &str, rec: &BTreeMap<Arc<str>, Val>, key: &str) -> Result<SqlQuerySpec, ScriptError> {
    let v = rec
        .get(key)
        .ok_or_else(|| err_host(module, format!("missing `{key}` Sql.query(...) field")))?;
    if let Ok(raw_sql) = v.as_str(key) {
        return Ok(SqlQuerySpec::new(raw_sql));
    }
    serde_json::from_value(val_to_json(v)?)
        .map_err(|e| err_host(module, format!("invalid SqlQuerySpec in `{key}`: {e}")))
}

fn parse_sk_strategy(module: &str, rec: &BTreeMap<Arc<str>, Val>) -> Result<SurrogateKeyStrategy, ScriptError> {
    match get_str(rec, "sk_strategy") {
        Some(raw) => SurrogateKeyStrategy::parse_short(raw).map_err(|e| err_host(module, e.to_string())),
        None => Ok(SurrogateKeyStrategy::Sha256Hex32),
    }
}

/// Dispatches Slowly Changing Dimension builders (`Scd.*`).
pub fn call_scd(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "surrogate_key" => call_kimball("surrogate_key", args),
        "type1" => {
            check_arity("Scd.type1", args, 2)?;
            let id = args[0].as_str("Scd.type1")?.to_owned();
            let cfg = as_rec(&args[1], "Scd.type1 config")?;
            let dialect = parse_dialect_from_rec("Scd", cfg)?;
            let spec = ScdType1Spec {
                id,
                source_query: parse_sql_query("Scd", cfg, "source")?,
                target: req_str("Scd", cfg, "target")?.to_owned(),
                natural_key: parse_idents("Scd", cfg, "natural_key")?,
                surrogate_key: Ident::parse(req_str("Scd", cfg, "surrogate_key")?)
                    .map_err(|e| err_host("Scd", e.to_string()))?,
                sk_strategy: parse_sk_strategy("Scd", cfg)?,
                tracked_cols: parse_idents("Scd", cfg, "tracked_cols")?,
                unknown_member: get_bool(cfg, "unknown_member", true),
                owner: get_str(cfg, "owner").unwrap_or("").to_owned(),
            };
            let out = compile_scd_type1_model(&spec, dialect)
                .map_err(|e| err_host("Scd", e.to_string()))?;
            to_val!("Scd", &out)
        }
        "dimension" | "type2" => {
            check_arity("Scd.dimension", args, 2)?;
            let id = args[0].as_str("Scd.dimension")?.to_owned();
            let cfg = as_rec(&args[1], "Scd.dimension config")?;
            let dialect = parse_dialect_from_rec("Scd", cfg)?;
            let bitemporal = get_bool(cfg, "bitemporal", true);
            let valid_from_col = Ident::parse(get_str(cfg, "valid_from_col").unwrap_or("valid_from"))
                .map_err(|e| err_host("Scd", e.to_string()))?;
            let valid_to_col = Ident::parse(get_str(cfg, "valid_to_col").unwrap_or("valid_to"))
                .map_err(|e| err_host("Scd", e.to_string()))?;
            let temporality = if bitemporal {
                ScdTemporality::Bitemporal {
                    valid_from_col,
                    valid_to_col,
                    system_from_col: Ident::parse("system_from").expect("const"),
                    system_to_col: Ident::parse("system_to").expect("const"),
                }
            } else {
                let cur = get_str(cfg, "is_current_col")
                    .map(Ident::parse)
                    .transpose()
                    .map_err(|e| err_host("Scd", e.to_string()))?
                    .or_else(|| Some(Ident::parse("is_current").expect("const")));
                ScdTemporality::ValidTimeOnly {
                    valid_from_col,
                    valid_to_col,
                    is_current_col: cur,
                    nullable_open_end: get_bool(cfg, "nullable_open_end", false),
                }
            };

            let mut type3_cols = Vec::new();
            if let Some(t3) = cfg.get("type3_cols") {
                for item in t3.as_list("type3_cols")? {
                    let r = as_rec(item, "type3_cols item")?;
                    type3_cols.push(ScdType3Pair {
                        col: Ident::parse(req_str("Scd", r, "col")?)
                            .map_err(|e| err_host("Scd", e.to_string()))?,
                        prev_col: Ident::parse(req_str("Scd", r, "prev_col")?)
                            .map_err(|e| err_host("Scd", e.to_string()))?,
                    });
                }
            }

            let source_effective_col = Ident::parse(
                get_str(cfg, "source_effective_col")
                    .or_else(|| get_str(cfg, "effective_col"))
                    .unwrap_or("effective_ts"),
            )
            .map_err(|e| err_host("Scd", e.to_string()))?;

            let spec = ScdDimensionSpec {
                id,
                source_query: parse_sql_query("Scd", cfg, "source")?,
                target: req_str("Scd", cfg, "target")?.to_owned(),
                natural_key: parse_idents("Scd", cfg, "natural_key")?,
                surrogate_key: Ident::parse(req_str("Scd", cfg, "surrogate_key")?)
                    .map_err(|e| err_host("Scd", e.to_string()))?,
                sk_strategy: parse_sk_strategy("Scd", cfg)?,
                source_effective_col,
                type0_cols: parse_idents("Scd", cfg, "type0_cols")?,
                type1_cols: parse_idents("Scd", cfg, "type1_cols")?,
                type2_cols: parse_idents("Scd", cfg, "type2_cols")?,
                type3_cols,
                temporality,
                unknown_member: get_bool(cfg, "unknown_member", true),
                wap_enabled: get_bool(cfg, "wap_enabled", true),
                owner: get_str(cfg, "owner").unwrap_or("").to_owned(),
            };
            let out = compile_scd_dimension_model(&spec, dialect)
                .map_err(|e| err_host("Scd", e.to_string()))?;
            to_val!("Scd", &out)
        }
        "incremental_diff" => {
            check_arity("Scd.incremental_diff", args, 3)?;
            let id = args[0].as_str("Scd.incremental_diff")?.to_owned();
            let cfg = as_rec(&args[1], "Scd.incremental_diff config")?;
            let stage_table = args[2].as_str("stage_table")?;
            let dialect = parse_dialect_from_rec("Scd", cfg)?;
            let spec = ScdDimensionSpec {
                id,
                source_query: parse_sql_query("Scd", cfg, "source")?,
                target: req_str("Scd", cfg, "target")?.to_owned(),
                natural_key: parse_idents("Scd", cfg, "natural_key")?,
                surrogate_key: Ident::parse(req_str("Scd", cfg, "surrogate_key")?)
                    .map_err(|e| err_host("Scd", e.to_string()))?,
                sk_strategy: parse_sk_strategy("Scd", cfg)?,
                source_effective_col: Ident::parse(
                    get_str(cfg, "source_effective_col").unwrap_or("effective_ts"),
                )
                .map_err(|e| err_host("Scd", e.to_string()))?,
                type0_cols: parse_idents("Scd", cfg, "type0_cols")?,
                type1_cols: parse_idents("Scd", cfg, "type1_cols")?,
                type2_cols: parse_idents("Scd", cfg, "type2_cols")?,
                type3_cols: Vec::new(),
                temporality: if get_bool(cfg, "bitemporal", true) {
                    ScdTemporality::default()
                } else {
                    ScdTemporality::ValidTimeOnly {
                        valid_from_col: Ident::parse("valid_from").expect("const"),
                        valid_to_col: Ident::parse("valid_to").expect("const"),
                        is_current_col: Some(Ident::parse("is_current").expect("const")),
                        nullable_open_end: get_bool(cfg, "nullable_open_end", false),
                    }
                },
                unknown_member: get_bool(cfg, "unknown_member", true),
                wap_enabled: get_bool(cfg, "wap_enabled", true),
                owner: get_str(cfg, "owner").unwrap_or("").to_owned(),
            };
            let plan = compile_scd2_incremental_diff_sql(&spec, stage_table, dialect)
                .map_err(|e| err_host("Scd", e.to_string()))?;
            to_val!("Scd", &plan)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Scd.{other}"),
        }),
    }
}

/// Dispatches Kimball Dimensional Modeling builders (`Kimball.*`).
pub fn call_kimball(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "surrogate_key" => {
            check_arity("Kimball.surrogate_key", args, 3)?;
            let cols: Vec<Ident> = args[0]
                .as_list("cols")?
                .iter()
                .map(|v| Ident::parse(v.as_str("col")?).map_err(|e| err_host("Kimball", e.to_string())))
                .collect::<Result<_, _>>()?;
            let strategy = SurrogateKeyStrategy::parse_short(args[1].as_str("strategy")?)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            let dialect = SqlDialect::parse(args[2].as_str("dialect")?)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            let expr = compile_surrogate_key_expr(&cols, None, &strategy, true, dialect)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            Ok(Val::str(expr))
        }
        "date_spine" => {
            check_arity("Kimball.date_spine", args, 2)?;
            let id = args[0].as_str("Kimball.date_spine")?.to_owned();
            let cfg = as_rec(&args[1], "Kimball.date_spine config")?;
            let dialect = parse_dialect_from_rec("Kimball", cfg)?;
            let spec = DateSpineSpec {
                id,
                start_date: req_str("Kimball", cfg, "start_date")?.to_owned(),
                end_date: req_str("Kimball", cfg, "end_date")?.to_owned(),
                calendar: get_str(cfg, "calendar").unwrap_or("standard").to_owned(),
                target: req_str("Kimball", cfg, "target")?.to_owned(),
            };
            let out = compile_date_spine_model(&spec, dialect)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            to_val!("Kimball", &out)
        }
        "role_playing_view" => {
            check_arity("Kimball.role_playing_view", args, 2)?;
            let id = args[0].as_str("Kimball.role_playing_view")?;
            let cfg = as_rec(&args[1], "Kimball.role_playing_view config")?;
            let dialect = parse_dialect_from_rec("Kimball", cfg)?;
            let cols = parse_idents("Kimball", cfg, "columns")?;
            let model = compile_role_playing_view(
                id,
                req_str("Kimball", cfg, "base_dim")?,
                req_str("Kimball", cfg, "prefix")?,
                &cols,
                req_str("Kimball", cfg, "target")?,
                dialect,
            )
            .map_err(|e| err_host("Kimball", e.to_string()))?;
            to_val!("Kimball", &model)
        }
        "junk_dim" => {
            check_arity("Kimball.junk_dim", args, 2)?;
            let id = args[0].as_str("Kimball.junk_dim")?.to_owned();
            let cfg = as_rec(&args[1], "Kimball.junk_dim config")?;
            let dialect = parse_dialect_from_rec("Kimball", cfg)?;
            let spec = JunkDimSpec {
                id,
                source_model: req_str("Kimball", cfg, "source_model")?.to_owned(),
                surrogate_key: Ident::parse(req_str("Kimball", cfg, "surrogate_key")?)
                    .map_err(|e| err_host("Kimball", e.to_string()))?,
                sk_strategy: parse_sk_strategy("Kimball", cfg)?,
                flag_cols: parse_idents("Kimball", cfg, "flag_cols")?,
                target: req_str("Kimball", cfg, "target")?.to_owned(),
            };
            let out = compile_junk_dim_model(&spec, dialect)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            to_val!("Kimball", &out)
        }
        "transaction_fact"
        | "periodic_snapshot_fact"
        | "accumulating_snapshot_fact"
        | "factless_fact" => {
            check_arity("Kimball.fact", args, 2)?;
            let id = args[0].as_str("Kimball.fact")?.to_owned();
            let cfg = as_rec(&args[1], "Kimball.fact config")?;
            let dialect = parse_dialect_from_rec("Kimball", cfg)?;
            let fact_kind = func.strip_suffix("_fact").unwrap_or("transaction").to_owned();

            let mut dim_lookups = Vec::new();
            if let Some(dls) = cfg.get("dim_lookups") {
                for item in dls.as_list("dim_lookups")? {
                    let r = as_rec(item, "dim_lookup")?;
                    let temporal = match get_str(r, "temporal").unwrap_or("current") {
                        "as_of_event_time" | "as_of" => DimTemporalJoin::AsOfEventTime {
                            valid_from_col: Ident::parse(
                                get_str(r, "valid_from_col").unwrap_or("valid_from"),
                            )
                            .map_err(|e| err_host("Kimball", e.to_string()))?,
                            valid_to_col: Ident::parse(
                                get_str(r, "valid_to_col").unwrap_or("valid_to"),
                            )
                            .map_err(|e| err_host("Kimball", e.to_string()))?,
                            nullable_open_end: get_bool(r, "nullable_open_end", false),
                        },
                        _ => DimTemporalJoin::Current,
                    };
                    let late_policy = match get_str(r, "late_policy").unwrap_or("unknown_member") {
                        "stub_and_backfill" | "stub" => LateDimPolicy::StubAndBackfill,
                        "strict_inner" | "strict" => LateDimPolicy::StrictInner,
                        _ => LateDimPolicy::UnknownMember,
                    };
                    dim_lookups.push(DimLookupSpec {
                        dim_model: req_str("Kimball", r, "dim")?.to_owned(),
                        natural_key: parse_idents("Kimball", r, "nk")?,
                        surrogate_key: Ident::parse(req_str("Kimball", r, "sk")?)
                            .map_err(|e| err_host("Kimball", e.to_string()))?,
                        temporal,
                        late_policy,
                    });
                }
            }

            let event_time_col = get_str(cfg, "event_time_col")
                .or_else(|| get_str(cfg, "time_dimension"))
                .map(Ident::parse)
                .transpose()
                .map_err(|e| err_host("Kimball", e.to_string()))?;

            let spec = KimballFactSpec {
                id,
                fact_kind,
                source_query: parse_sql_query("Kimball", cfg, "source")?,
                grain: parse_idents("Kimball", cfg, "grain")?,
                event_time_col,
                degenerate_dims: parse_idents("Kimball", cfg, "degenerate_dims")?,
                dim_lookups,
                measures: parse_idents("Kimball", cfg, "measures")?,
                milestone_cols: parse_idents("Kimball", cfg, "milestone_cols")?,
                target: req_str("Kimball", cfg, "target")?.to_owned(),
                wap_enabled: get_bool(cfg, "wap_enabled", true),
            };
            let out = compile_kimball_fact_model(&spec, dialect)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            let stubs = compile_late_dim_stub_models(&spec, dialect)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            let mut j = serde_json::to_value(&out).map_err(|e| err_host("Kimball", e.to_string()))?;
            if let Some(obj) = j.as_object_mut() {
                obj.insert(
                    "stub_models".to_owned(),
                    serde_json::to_value(&stubs).map_err(|e| err_host("Kimball", e.to_string()))?,
                );
            }
            Ok(json_to_val(&j))
        }
        "bridge_table" => {
            check_arity("Kimball.bridge_table", args, 2)?;
            let id = args[0].as_str("Kimball.bridge_table")?.to_owned();
            let cfg = as_rec(&args[1], "Kimball.bridge_table config")?;
            let dialect = parse_dialect_from_rec("Kimball", cfg)?;
            let spec = BridgeTableSpec {
                id,
                source_query: parse_sql_query("Kimball", cfg, "source")?,
                left_key: Ident::parse(req_str("Kimball", cfg, "left_key")?)
                    .map_err(|e| err_host("Kimball", e.to_string()))?,
                right_key: Ident::parse(req_str("Kimball", cfg, "right_key")?)
                    .map_err(|e| err_host("Kimball", e.to_string()))?,
                weight_col: Ident::parse(req_str("Kimball", cfg, "weight_col")?)
                    .map_err(|e| err_host("Kimball", e.to_string()))?,
                target: req_str("Kimball", cfg, "target")?.to_owned(),
            };
            let out = compile_bridge_table_model(&spec, dialect)
                .map_err(|e| err_host("Kimball", e.to_string()))?;
            to_val!("Kimball", &out)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Kimball.{other}"),
        }),
    }
}

/// Dispatches Change Data Capture normalization & deduplication (`Cdc.*`).
pub fn call_cdc(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    let default_fmt = match func {
        "from_debezium" | "normalize" => CdcSourceFormat::Debezium,
        "from_delta_cdf" => CdcSourceFormat::DeltaCdf,
        "from_snowflake_stream" => CdcSourceFormat::SnowflakeStream,
        other => {
            return Err(ScriptError::UndefinedSymbol {
                name: format!("Cdc.{other}"),
            });
        }
    };
    check_arity("Cdc.normalize", args, 2)?;
    let id = args[0].as_str("Cdc")?.to_owned();
    let cfg = as_rec(&args[1], "Cdc config")?;
    let dialect = parse_dialect_from_rec("Cdc", cfg)?;
    let format = match get_str(cfg, "format") {
        Some("delta_cdf") => CdcSourceFormat::DeltaCdf,
        Some("snowflake_stream") => CdcSourceFormat::SnowflakeStream,
        Some("debezium") => CdcSourceFormat::Debezium,
        _ => default_fmt,
    };
    let mode = match get_str(cfg, "mode").unwrap_or("ordered_history") {
        "collapse_latest" | "latest" => CdcMode::CollapseLatest,
        _ => CdcMode::OrderedHistory,
    };
    let delete_mode = match get_str(cfg, "delete_mode").unwrap_or("bitemporal_retract") {
        "soft_delete" => CdcDeleteMode::SoftDelete,
        "hard_delete" => CdcDeleteMode::HardDelete,
        "scd2_close_out" => CdcDeleteMode::Scd2CloseOut,
        _ => CdcDeleteMode::BitemporalRetract,
    };
    let spec = CdcNormalizeSpec {
        id,
        source_ref: req_str("Cdc", cfg, "source")?.to_owned(),
        format,
        business_key: parse_idents("Cdc", cfg, "business_key")?,
        sequence_cols: parse_idents("Cdc", cfg, "sequence_cols")?,
        event_ts_col: Ident::parse(req_str("Cdc", cfg, "event_ts_col")?)
            .map_err(|e| err_host("Cdc", e.to_string()))?,
        payload_cols: parse_idents("Cdc", cfg, "payload_cols")?,
        mode,
        delete_mode,
    };
    let out = compile_cdc_normalize_model(&spec, dialect)
        .map_err(|e| err_host("Cdc", e.to_string()))?;
    to_val!("Cdc", &out)
}

/// Dispatches Incremental / Watermarking / Microbatch planners (`Incremental.*`).
pub fn call_incremental(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "plan_microbatches" => {
            check_arity("Incremental.plan_microbatches", args, 4)?;
            let start = args[0].as_str("start")?;
            let end = args[1].as_str("end")?;
            let gran = match args[2].as_str("granularity")? {
                "hour" => MicrobatchGranularity::Hour,
                "month" => MicrobatchGranularity::Month,
                _ => MicrobatchGranularity::Day,
            };
            let lookback = u32::try_from(args[3].as_i64("lookback_days")?.max(0)).unwrap_or(0);
            match plan_microbatch_windows(start, end, gran, lookback) {
                Ok(wins) => Ok(Val::ok(to_val!("Incremental", &wins)?)),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "merge_sql" => {
            check_arity("Incremental.merge_sql", args, 1)?;
            let cfg = as_rec(&args[0], "Incremental.merge_sql config")?;
            let dialect = parse_dialect_from_rec("Incremental", cfg)?;
            let uk = parse_idents("Incremental", cfg, "unique_key")?;
            let upd = parse_idents("Incremental", cfg, "update_cols")?;
            let all_cols = parse_idents("Incremental", cfg, "all_cols")?;
            let check_hash = get_bool(cfg, "check_payload_hash", true);
            match compile_incremental_merge_sql(
                req_str("Incremental", cfg, "target")?,
                req_str("Incremental", cfg, "stage")?,
                &uk,
                &upd,
                &all_cols,
                check_hash,
                dialect,
            ) {
                Ok(sql) => Ok(Val::ok(Val::str(sql))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Incremental.{other}"),
        }),
    }
}

/// Dispatches Medallion Architecture builders & layer validator (`Medallion.*`).
pub fn call_medallion(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "bronze" => {
            check_arity("Medallion.bronze", args, 2)?;
            let id = args[0].as_str("Medallion.bronze")?.to_owned();
            let cfg = as_rec(&args[1], "Medallion.bronze config")?;
            let dialect = parse_dialect_from_rec("Medallion", cfg)?;
            let spec = BronzeModelSpec {
                id,
                source_ref: req_str("Medallion", cfg, "source")?.to_owned(),
                target: req_str("Medallion", cfg, "target")?.to_owned(),
                event_time_col: Ident::parse(
                    get_str(cfg, "event_time_col").unwrap_or("_ingested_at"),
                )
                .map_err(|e| err_host("Medallion", e.to_string()))?,
                quarantine_uri: get_str(cfg, "quarantine_uri").map(str::to_owned),
                owner: get_str(cfg, "owner").unwrap_or("").to_owned(),
            };
            let out = compile_bronze_model(&spec, dialect)
                .map_err(|e| err_host("Medallion", e.to_string()))?;
            to_val!("Medallion", &out)
        }
        "silver" | "gold" => {
            check_arity("Medallion.curated", args, 2)?;
            let id = args[0].as_str("Medallion")?.to_owned();
            let cfg = as_rec(&args[1], "Medallion config")?;
            let layer = if func == "silver" {
                MedallionLayer::Silver
            } else {
                MedallionLayer::Gold
            };
            let checks: Vec<SqlCheckSpec> = match cfg.get("checks") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Medallion", format!("invalid checks: {e}")))?,
                None => Vec::new(),
            };
            let spec = CuratedLayerSpec {
                id,
                layer,
                query: parse_sql_query("Medallion", cfg, "query")?,
                target: req_str("Medallion", cfg, "target")?.to_owned(),
                unique_key: parse_idents("Medallion", cfg, "unique_key")?,
                odcs_contract: get_str(cfg, "odcs_contract").map(str::to_owned),
                owner: get_str(cfg, "owner").unwrap_or("").to_owned(),
                wap_enabled: get_bool(cfg, "wap_enabled", true),
                checks,
            };
            let out = compile_curated_medallion_model(&spec)
                .map_err(|e| err_host("Medallion", e.to_string()))?;
            to_val!("Medallion", &out)
        }
        "validate_boundaries" => {
            check_arity("Medallion.validate_boundaries", args, 4)?;
            let layers_rec = as_rec(&args[0], "layers")?;
            let mut layers = BTreeMap::new();
            for (k, v) in layers_rec {
                let mid = ModelId::parse(k.as_ref()).map_err(|e| err_host("Medallion", e.to_string()))?;
                let layer = match v.as_str("layer")? {
                    "bronze" => MedallionLayer::Bronze,
                    "silver" => MedallionLayer::Silver,
                    _ => MedallionLayer::Gold,
                };
                layers.insert(mid, layer);
            }
            let dag: ValidatedModelDag = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("Medallion", format!("invalid ValidatedModelDag: {e}")))?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[2])?)
                .map_err(|e| err_host("Medallion", format!("invalid models: {e}")))?;
            let dialect = SqlDialect::parse(args[3].as_str("dialect")?)
                .map_err(|e| err_host("Medallion", e.to_string()))?;
            match validate_medallion_boundaries(&layers, &dag, &models, dialect) {
                Ok(()) => Ok(Val::ok(Val::Bool(true))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Medallion.{other}"),
        }),
    }
}

/// Dispatches Full Data Vault 2.0 builders (`DataVault.*`).
pub fn call_data_vault(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "stage_hashes" => {
            check_arity("DataVault.stage_hashes", args, 2)?;
            let id = args[0].as_str("DataVault.stage_hashes")?.to_owned();
            let cfg = as_rec(&args[1], "DataVault.stage_hashes config")?;
            let dialect = parse_dialect_from_rec("DataVault", cfg)?;
            let parse_hk_list = |key: &str| -> Result<Vec<DvHashKeyDef>, ScriptError> {
                let Some(v) = cfg.get(key) else {
                    return Ok(Vec::new());
                };
                let mut out = Vec::new();
                for item in v.as_list(key)? {
                    let r = as_rec(item, key)?;
                    out.push(DvHashKeyDef {
                        name: Ident::parse(req_str("DataVault", r, "name")?)
                            .map_err(|e| err_host("DataVault", e.to_string()))?,
                        cols: parse_idents("DataVault", r, "cols")?,
                    });
                }
                Ok(out)
            };
            let spec = DvStageHashesSpec {
                id,
                source_ref: req_str("DataVault", cfg, "source")?.to_owned(),
                record_source: req_str("DataVault", cfg, "record_source")?.to_owned(),
                load_dts_col: Ident::parse(get_str(cfg, "load_dts_col").unwrap_or("load_dts"))
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                sk_strategy: parse_sk_strategy("DataVault", cfg)?,
                hash_keys: parse_hk_list("hash_keys")?,
                hash_diffs: parse_hk_list("hash_diffs")?,
            };
            let out = compile_dv_stage_hashes_model(&spec, dialect)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        "hub" => {
            check_arity("DataVault.hub", args, 2)?;
            let id = args[0].as_str("DataVault.hub")?.to_owned();
            let cfg = as_rec(&args[1], "DataVault.hub config")?;
            let dialect = parse_dialect_from_rec("DataVault", cfg)?;
            let spec = DvHubSpec {
                id,
                stage_ref: req_str("DataVault", cfg, "stage")?.to_owned(),
                target: req_str("DataVault", cfg, "target")?.to_owned(),
                hash_key: Ident::parse(req_str("DataVault", cfg, "hash_key")?)
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                business_keys: parse_idents("DataVault", cfg, "business_keys")?,
            };
            let out = compile_dv_hub_model(&spec, dialect)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        "link" => {
            check_arity("DataVault.link", args, 2)?;
            let id = args[0].as_str("DataVault.link")?.to_owned();
            let cfg = as_rec(&args[1], "DataVault.link config")?;
            let dialect = parse_dialect_from_rec("DataVault", cfg)?;
            let spec = DvLinkSpec {
                id,
                stage_ref: req_str("DataVault", cfg, "stage")?.to_owned(),
                target: req_str("DataVault", cfg, "target")?.to_owned(),
                hash_key: Ident::parse(req_str("DataVault", cfg, "hash_key")?)
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                hub_keys: parse_idents("DataVault", cfg, "hub_keys")?,
                degenerate_cols: parse_idents("DataVault", cfg, "degenerate_cols")?,
            };
            let out = compile_dv_link_model(&spec, dialect)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        "satellite" => {
            check_arity("DataVault.satellite", args, 2)?;
            let id = args[0].as_str("DataVault.satellite")?.to_owned();
            let cfg = as_rec(&args[1], "DataVault.satellite config")?;
            let dialect = parse_dialect_from_rec("DataVault", cfg)?;
            let spec = DvSatelliteSpec {
                id,
                stage_ref: req_str("DataVault", cfg, "stage")?.to_owned(),
                target: req_str("DataVault", cfg, "target")?.to_owned(),
                parent_hash_key: Ident::parse(req_str("DataVault", cfg, "parent_hash_key")?)
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                hash_diff: Ident::parse(req_str("DataVault", cfg, "hash_diff")?)
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                payload_cols: parse_idents("DataVault", cfg, "payload_cols")?,
                sub_seq_col: get_str(cfg, "sub_seq_col")
                    .map(Ident::parse)
                    .transpose()
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                valid_from_col: get_str(cfg, "valid_from_col")
                    .map(Ident::parse)
                    .transpose()
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                bitemporal: get_bool(cfg, "bitemporal", false),
            };
            let out = compile_dv_satellite_model(&spec, dialect)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        "pit" => {
            check_arity("DataVault.pit", args, 2)?;
            let id = args[0].as_str("DataVault.pit")?.to_owned();
            let cfg = as_rec(&args[1], "DataVault.pit config")?;
            let dialect = parse_dialect_from_rec("DataVault", cfg)?;
            let mut sats = Vec::new();
            if let Some(v) = cfg.get("satellites") {
                for item in v.as_list("satellites")? {
                    let r = as_rec(item, "satellite ref")?;
                    sats.push(DvPitSatRef {
                        sat_ref: req_str("DataVault", r, "sat_ref")?.to_owned(),
                        alias: Ident::parse(req_str("DataVault", r, "alias")?)
                            .map_err(|e| err_host("DataVault", e.to_string()))?,
                    });
                }
            }
            let spec = DvPitSpec {
                id,
                hub_ref: req_str("DataVault", cfg, "hub")?.to_owned(),
                hash_key: Ident::parse(req_str("DataVault", cfg, "hash_key")?)
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                date_spine_ref: req_str("DataVault", cfg, "date_spine")?.to_owned(),
                spine_date_col: Ident::parse(
                    get_str(cfg, "spine_date_col").unwrap_or("calendar_date"),
                )
                .map_err(|e| err_host("DataVault", e.to_string()))?,
                satellites: sats,
                target: req_str("DataVault", cfg, "target")?.to_owned(),
            };
            let out = compile_dv_pit_model(&spec, dialect)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        "bridge" => {
            check_arity("DataVault.bridge", args, 2)?;
            let mut spec: DvBridgeSpec = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("DataVault", format!("invalid DvBridgeSpec: {e}")))?;
            spec.id = args[0].as_str("DataVault.bridge")?.to_owned();
            let out = compile_dv_bridge_model(&spec, SqlDialect::DataFusion)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        "to_kimball_dim" => {
            check_arity("DataVault.to_kimball_dim", args, 2)?;
            let id = args[0].as_str("DataVault.to_kimball_dim")?.to_owned();
            let cfg = as_rec(&args[1], "DataVault.to_kimball_dim config")?;
            let dialect = parse_dialect_from_rec("DataVault", cfg)?;
            let mut sats = Vec::new();
            if let Some(v) = cfg.get("satellites") {
                for item in v.as_list("satellites")? {
                    let r = as_rec(item, "satellite projection")?;
                    sats.push(DvMartSatProjection {
                        sat_ref: req_str("DataVault", r, "sat_ref")?.to_owned(),
                        pit_alias: Ident::parse(req_str("DataVault", r, "pit_alias")?)
                            .map_err(|e| err_host("DataVault", e.to_string()))?,
                        cols: parse_idents("DataVault", r, "cols")?,
                    });
                }
            }
            let spec = DvToKimballDimSpec {
                id,
                hub_ref: req_str("DataVault", cfg, "hub")?.to_owned(),
                pit_ref: req_str("DataVault", cfg, "pit")?.to_owned(),
                hash_key: Ident::parse(req_str("DataVault", cfg, "hash_key")?)
                    .map_err(|e| err_host("DataVault", e.to_string()))?,
                business_keys: parse_idents("DataVault", cfg, "business_keys")?,
                satellites: sats,
                target: req_str("DataVault", cfg, "target")?.to_owned(),
                materialize_as_table: get_bool(cfg, "materialize_as_table", false),
            };
            let out = compile_dv_to_kimball_dim_model(&spec, dialect)
                .map_err(|e| err_host("DataVault", e.to_string()))?;
            to_val!("DataVault", &out)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("DataVault.{other}"),
        }),
    }
}

/// Dispatches Declarative Semantic Layer builders (`Semantic.*`).
pub fn call_semantic(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "entity" => {
            check_arity("Semantic.entity", args, 2)?;
            let id = args[0].as_str("Semantic.entity")?.to_owned();
            let cfg = as_rec(&args[1], "Semantic.entity config")?;
            let model_id_str = if let Some(s) = get_str(cfg, "model_id") {
                s.to_owned()
            } else if let Some(m) = cfg.get("model") {
                let mrec = as_rec(m, "model")?;
                // Accept either a raw ModelDef ({ id }) or a CompiledPatternModel ({ model: { id } })
                if let Some(inner) = mrec.get("model") {
                    req_str("Semantic", as_rec(inner, "model.model")?, "id")?.to_owned()
                } else {
                    req_str("Semantic", mrec, "id")?.to_owned()
                }
            } else {
                return Err(err_host(
                    "Semantic",
                    "Semantic.entity requires `model_id` or `model`",
                ));
            };

            let mut foreign_keys = Vec::new();
            if let Some(fks) = cfg.get("foreign_keys") {
                for item in fks.as_list("foreign_keys")? {
                    let r = as_rec(item, "fk")?;
                    foreign_keys.push(SemanticFkSpec {
                        column: Ident::parse(req_str("Semantic", r, "column")?)
                            .map_err(|e| err_host("Semantic", e.to_string()))?,
                        references: req_str("Semantic", r, "references")?.to_owned(),
                        cardinality: get_str(r, "cardinality")
                            .unwrap_or("many_to_one")
                            .to_owned(),
                    });
                }
            }
            let validity_window = if let Some(vw) = cfg.get("validity_window") {
                let r = as_rec(vw, "validity_window")?;
                Some(SemanticValidityWindowSpec {
                    valid_from_col: Ident::parse(get_str(r, "from").unwrap_or("valid_from"))
                        .map_err(|e| err_host("Semantic", e.to_string()))?,
                    valid_to_col: Ident::parse(get_str(r, "to").unwrap_or("valid_to"))
                        .map_err(|e| err_host("Semantic", e.to_string()))?,
                    nullable_open_end: get_bool(r, "nullable_open_end", false),
                })
            } else {
                None
            };

            let spec = SemanticEntitySpec {
                id,
                name: get_str(cfg, "name").map(str::to_owned),
                model_id: ModelId::parse(model_id_str)
                    .map_err(|e| err_host("Semantic", e.to_string()))?,
                odcs_contract_id: get_str(cfg, "odcs_contract").map(str::to_owned),
                grain: parse_strings(cfg, "grain")?,
                primary_keys: parse_strings(cfg, "primary_keys")?,
                time_dimension: get_str(cfg, "time_dimension").map(str::to_owned),
                validity_window,
                dimensions: parse_strings(cfg, "dimensions")?,
                foreign_keys,
            };
            to_val!("Semantic", &spec)
        }
        "metric" | "cumulative_metric" | "conversion_metric" | "derived_metric" => {
            check_arity("Semantic.metric", args, 2)?;
            let id = args[0].as_str("Semantic.metric")?.to_owned();
            let cfg = as_rec(&args[1], "Semantic.metric config")?;
            let kind = match func {
                "cumulative_metric" => "cumulative",
                "conversion_metric" => "conversion",
                "derived_metric" => "derived",
                _ => "base",
            };
            let mut inputs = BTreeMap::new();
            if let Some(inp) = cfg.get("inputs") {
                for (k, v) in as_rec(inp, "inputs")? {
                    inputs.insert(k.to_string(), v.as_str("input metric")?.to_owned());
                }
            }
            let spec = SemanticMetricSpec {
                id,
                kind: kind.to_owned(),
                entity: get_str(cfg, "entity").map(str::to_owned),
                concept: get_str(cfg, "concept").map(str::to_owned),
                display_name: get_str(cfg, "display_name").map(str::to_owned),
                description: get_str(cfg, "description").map(str::to_owned),
                agg: get_str(cfg, "agg").map(str::to_owned),
                column: get_str(cfg, "column").map(str::to_owned),
                where_clause: get_str(cfg, "where_clause").map(str::to_owned),
                additivity: get_str(cfg, "additivity").unwrap_or("additive").to_owned(),
                non_additive_dimensions: parse_strings(cfg, "non_additive_dimensions")?,
                time_rollup: get_str(cfg, "time_rollup").map(str::to_owned),
                valid_grains: parse_strings(cfg, "valid_grains")?,
                base_metric: get_str(cfg, "base_metric").map(str::to_owned),
                grain_to_date: get_str(cfg, "grain_to_date").map(str::to_owned),
                window: get_str(cfg, "window").map(str::to_owned),
                conversion_entity: get_str(cfg, "conversion_entity").map(str::to_owned),
                conversion_metric: get_str(cfg, "conversion_metric").map(str::to_owned),
                attribution_window: get_str(cfg, "attribution_window").map(str::to_owned),
                formula: get_str(cfg, "formula").map(str::to_owned),
                inputs,
            };
            to_val!("Semantic", &spec)
        }
        "saved_query" => {
            check_arity("Semantic.saved_query", args, 2)?;
            let id = args[0].as_str("Semantic.saved_query")?.to_owned();
            let cfg = as_rec(&args[1], "Semantic.saved_query config")?;
            let export_as_model = match cfg.get("export_as_model") {
                Some(Val::Tag { name, payload }) if name.as_ref() == "Some" && !payload.is_empty() => {
                    let r = as_rec(&payload[0], "export_as_model")?;
                    Some(SavedQueryExportSpec {
                        target: req_str("Semantic", r, "target")?.to_owned(),
                        wap_enabled: get_bool(r, "wap_enabled", true),
                    })
                }
                Some(Val::Record(r)) => Some(SavedQueryExportSpec {
                    target: req_str("Semantic", r.as_ref(), "target")?.to_owned(),
                    wap_enabled: get_bool(r.as_ref(), "wap_enabled", true),
                }),
                _ => None,
            };
            let spec = SemanticSavedQuerySpec {
                id,
                description: get_str(cfg, "description").map(str::to_owned),
                metrics: parse_strings(cfg, "metrics")?,
                dimensions: parse_strings(cfg, "dimensions")?,
                time_grain: get_str(cfg, "time_grain").map(str::to_owned),
                export_as_model,
            };
            to_val!("Semantic", &spec)
        }
        "compile" => {
            check_arity("Semantic.compile", args, 2)?;
            let bundle: SemanticBundleSpec = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Semantic", format!("invalid SemanticBundleSpec: {e}")))?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("Semantic", format!("invalid models list: {e}")))?;
            match compile_semantic_bundle(&bundle, &models) {
                Ok(out) => Ok(Val::ok(to_val!("Semantic", &out)?)),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "import_metricflow" => {
            check_arity("Semantic.import_metricflow", args, 2)?;
            let id = args[0].as_str("Semantic.import_metricflow id")?;
            let yaml = args[1].as_str("Semantic.import_metricflow yaml")?;
            match parse_metricflow_yaml(id, yaml) {
                Ok(spec) => Ok(Val::ok(to_val!("Semantic", &spec)?)),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Semantic.{other}"),
        }),
    }
}
