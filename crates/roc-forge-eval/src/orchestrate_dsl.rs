//! Pure-Roc 0.1.0 built-in modules for Day-2 Event-First Asset Orchestration,
//! Two-Phase Progressive Eager Staging, Late-Data Watchdogs, Out-of-Band Optimistic DQ,
//! Lakehouse Maintenance & GDPR Crypto-Shredding, and Continuous Monoidal Streaming:
//! `Asset.*`, `Partition.*`, `Trigger.*`, `Deps.*`, `Expect.*`, `LatePolicy.*`,
//! `DqMode.*`, `Maintain.*`, and `Stream.*`.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{ScriptError, ScriptValue};
use roc_forge_sql::{
    ArrivalProcessingMode, AssetKind, AssetSpec, CalendarExpr, CalendarOverride,
    CalendarOverrideAction, CalendarRegistry, CalendarScope, ClosureType, DependencyExpr,
    DqExecutionMode, EagerSubsetStage, ExpectedArrivalSpec, GdprErasureStrategy,
    LateCarryForwardReconcile, LateDataPolicy, MaintenanceEngine, MaintenanceSpec, ModelDef,
    OobCompensationStrategy, PartitionKey, PartitionMapping, PartitionScheme, RestatementPolicy,
    SecurityHalt, SecurityHaltType, SecurityIdKind, SqlCheckSpec, SqlDialect, StreamPipelineSpec,
    StreamWindowSpec, TriggerSpec, compile_gdpr_erasure_plan, compile_maintenance_plan,
    validate_asset_graph,
};
use serde_json::Value as JsonValue;

use crate::env::Val;

fn err_host(module: &str, msg: impl Into<String>) -> ScriptError {
    ScriptError::HostError {
        module: module.to_owned(),
        function: "orchestrate".to_owned(),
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

fn req_str<'a>(
    module: &str,
    rec: &'a BTreeMap<Arc<str>, Val>,
    key: &str,
) -> Result<&'a str, ScriptError> {
    get_str(rec, key).ok_or_else(|| err_host(module, format!("missing string field `{key}`")))
}

fn get_u64(rec: &BTreeMap<Arc<str>, Val>, key: &str, default: u64) -> u64 {
    rec.get(key)
        .and_then(|v| v.as_i64(key).ok())
        .map_or(default, |n| u64::try_from(n.max(0)).unwrap_or(default))
}

fn get_u32(rec: &BTreeMap<Arc<str>, Val>, key: &str, default: u32) -> u32 {
    u32::try_from(get_u64(rec, key, u64::from(default))).unwrap_or(default)
}

fn get_bool(rec: &BTreeMap<Arc<str>, Val>, key: &str, default: bool) -> bool {
    rec.get(key)
        .and_then(|v| v.as_bool(key).ok())
        .unwrap_or(default)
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

/// Dispatches `Partition.*` constructors and canonical partition key helpers.
pub fn call_partition(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "global" => {
            check_arity("Partition.global", args, 0)?;
            to_val!("Partition", &PartitionScheme::Global)
        }
        "daily" => {
            check_arity("Partition.daily", args, 0)?;
            to_val!("Partition", &PartitionScheme::Daily)
        }
        "trading_daily" => {
            check_arity("Partition.trading_daily", args, 1)?;
            let cal = args[0].as_str("calendar")?.to_owned();
            to_val!("Partition", &PartitionScheme::TradingDaily { calendar: cal })
        }
        "hourly" => {
            check_arity("Partition.hourly", args, 0)?;
            to_val!("Partition", &PartitionScheme::Hourly)
        }
        "windowed" => {
            check_arity("Partition.windowed", args, 1)?;
            let gran = args[0].as_str("granularity")?.to_owned();
            to_val!(
                "Partition",
                &PartitionScheme::Windowed { granularity: gran }
            )
        }
        "composite" => {
            check_arity("Partition.composite", args, 1)?;
            let dims: Vec<String> = args[0]
                .as_list("dim_names")?
                .iter()
                .map(|v| Ok(v.as_str("dim")?.to_owned()))
                .collect::<Result<_, ScriptError>>()?;
            to_val!("Partition", &PartitionScheme::Composite { dim_names: dims })
        }
        "key_date" => {
            check_arity("Partition.key_date", args, 1)?;
            let date = args[0].as_str("date")?.to_owned();
            to_val!("Partition", &PartitionKey::Date { date })
        }
        "key_trading_date" => {
            check_arity("Partition.key_trading_date", args, 2)?;
            let calendar = args[0].as_str("calendar")?.to_owned();
            let date = args[1].as_str("date")?.to_owned();
            to_val!("Partition", &PartitionKey::TradingDate { calendar, date })
        }
        "canonical_key" => {
            check_arity("Partition.canonical_key", args, 1)?;
            let key: PartitionKey = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Partition", e.to_string()))?;
            Ok(Val::str(key.canonical_key()))
        }
        "map_identity" => {
            check_arity("Partition.map_identity", args, 0)?;
            to_val!("Partition", &PartitionMapping::Identity)
        }
        "map_trading_offset" => {
            check_arity("Partition.map_trading_offset", args, 1)?;
            let offset_days = i32::try_from(args[0].as_i64("offset_days")?)
                .map_err(|_| err_host("Partition", "offset_days out of i32 range"))?;
            to_val!(
                "Partition",
                &PartitionMapping::TradingDayOffset { offset_days }
            )
        }
        "map_sub_partition_quorum" => {
            check_arity("Partition.map_sub_partition_quorum", args, 2)?;
            let expected_count = usize::try_from(args[0].as_i64("expected_count")?.max(1))
                .unwrap_or(1);
            let granularity = args[1].as_str("granularity")?.to_owned();
            to_val!(
                "Partition",
                &PartitionMapping::SubPartitionQuorum {
                    expected_count,
                    granularity
                }
            )
        }
        "map_latest_within_sla" => {
            check_arity("Partition.map_latest_within_sla", args, 1)?;
            let max_age_secs = u64::try_from(args[0].as_i64("max_age_secs")?.max(0)).unwrap_or(0);
            to_val!(
                "Partition",
                &PartitionMapping::LatestWithinSla { max_age_secs }
            )
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Partition.{other}"),
        }),
    }
}

/// Dispatches `Trigger.*` event/schedule trigger constructors.
pub fn call_trigger(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "file_arrival" => {
            check_arity("Trigger.file_arrival", args, 1)?;
            let rec = as_rec(&args[0], "Trigger.file_arrival")?;
            let spec = TriggerSpec::FileArrival {
                uri_pattern: req_str("Trigger", rec, "uri_pattern")?.to_owned(),
                completion: get_str(rec, "completion")
                    .unwrap_or("success_marker_or_quiet")
                    .to_owned(),
                quiet_period_secs: get_u64(rec, "quiet_period_secs", 30),
                min_bytes: get_u64(rec, "min_bytes", 1),
            };
            to_val!("Trigger", &spec)
        }
        "table_commit" => {
            check_arity("Trigger.table_commit", args, 2)?;
            let spec = TriggerSpec::TableCommit {
                table: args[0].as_str("table")?.to_owned(),
                catalog: args[1].as_str("catalog")?.to_owned(),
            };
            to_val!("Trigger", &spec)
        }
        "wap_published" => {
            check_arity("Trigger.wap_published", args, 1)?;
            let spec = TriggerSpec::WapPublished {
                upstream_asset_id: args[0].as_str("upstream_asset_id")?.to_owned(),
            };
            to_val!("Trigger", &spec)
        }
        "stream_watermark" => {
            check_arity("Trigger.stream_watermark", args, 2)?;
            let stream_id = args[0].as_str("stream_id")?.to_owned();
            let cutoff_local = args[1]
                .as_str("cutoff_local")
                .ok()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let spec = TriggerSpec::StreamWatermark {
                stream_id,
                cutoff_local,
            };
            to_val!("Trigger", &spec)
        }
        "schedule" => {
            check_arity("Trigger.schedule", args, 1)?;
            let rec = as_rec(&args[0], "Trigger.schedule")?;
            let spec = TriggerSpec::Schedule {
                cron_expr: req_str("Trigger", rec, "cron")?.to_owned(),
                timezone: get_str(rec, "timezone").unwrap_or("UTC").to_owned(),
                calendar: get_str(rec, "calendar").map(ToOwned::to_owned),
            };
            to_val!("Trigger", &spec)
        }
        "restatement" => {
            check_arity("Trigger.restatement", args, 1)?;
            to_val!(
                "Trigger",
                &TriggerSpec::Restatement {
                    upstream_asset_id: args[0].as_str("upstream_asset_id")?.to_owned(),
                }
            )
        }
        "webhook" => {
            check_arity("Trigger.webhook", args, 1)?;
            to_val!(
                "Trigger",
                &TriggerSpec::Webhook {
                    source_id: args[0].as_str("source_id")?.to_owned(),
                }
            )
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Trigger.{other}"),
        }),
    }
}

/// Dispatches `Deps.*` algebraic dependency set & per-member eager-staging constructors.
pub fn call_deps(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "ready" => {
            check_arity("Deps.ready", args, 1)?;
            let source_id = args[0].as_str("source_id")?.to_owned();
            let expr = DependencyExpr::Ready {
                source_id,
                mapping: PartitionMapping::Identity,
                require_dq_pass: true,
                on_arrival: ArrivalProcessingMode::WaitForFullBarrier,
            };
            to_val!("Deps", &expr)
        }
        "ready_eager_stage" => {
            check_arity("Deps.ready_eager_stage", args, 3)?;
            let expr = DependencyExpr::Ready {
                source_id: args[0].as_str("source_id")?.to_owned(),
                mapping: PartitionMapping::Identity,
                require_dq_pass: true,
                on_arrival: ArrivalProcessingMode::EagerStageOnArrival {
                    stage_flow_id: args[1].as_str("stage_flow_id")?.to_owned(),
                    stage_alias: args[2].as_str("stage_alias")?.to_owned(),
                },
            };
            to_val!("Deps", &expr)
        }
        "ready_notify" => {
            check_arity("Deps.ready_notify", args, 1)?;
            let expr = DependencyExpr::Ready {
                source_id: args[0].as_str("source_id")?.to_owned(),
                mapping: PartitionMapping::Identity,
                require_dq_pass: true,
                on_arrival: ArrivalProcessingMode::NotifyOnArrival,
            };
            to_val!("Deps", &expr)
        }
        "eager_subset" => {
            check_arity("Deps.eager_subset", args, 3)?;
            let required_sources: Vec<String> = args[0]
                .as_list("required_sources")?
                .iter()
                .map(|v| Ok(v.as_str("source")?.to_owned()))
                .collect::<Result<_, ScriptError>>()?;
            let sub = EagerSubsetStage {
                required_sources,
                stage_flow_id: args[1].as_str("stage_flow_id")?.to_owned(),
                stage_alias: args[2].as_str("stage_alias")?.to_owned(),
            };
            to_val!("Deps", &sub)
        }
        "all_of" => {
            check_arity("Deps.all_of", args, 1)?;
            let deps: Vec<DependencyExpr> = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Deps", format!("invalid deps list: {e}")))?;
            to_val!(
                "Deps",
                &DependencyExpr::AllOf {
                    deps,
                    eager_subsets: Vec::new(),
                }
            )
        }
        "all_of_with_subsets" => {
            check_arity("Deps.all_of_with_subsets", args, 2)?;
            let deps: Vec<DependencyExpr> = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Deps", format!("invalid deps list: {e}")))?;
            let eager_subsets: Vec<EagerSubsetStage> =
                serde_json::from_value(val_to_json(&args[1])?)
                    .map_err(|e| err_host("Deps", format!("invalid eager_subsets list: {e}")))?;
            to_val!(
                "Deps",
                &DependencyExpr::AllOf {
                    deps,
                    eager_subsets,
                }
            )
        }
        "any_of" => {
            check_arity("Deps.any_of", args, 2)?;
            let deps: Vec<DependencyExpr> = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Deps", format!("invalid deps list: {e}")))?;
            let coalesce_window_secs =
                u64::try_from(args[1].as_i64("coalesce_window_secs")?.max(0)).unwrap_or(0);
            to_val!(
                "Deps",
                &DependencyExpr::AnyOf {
                    deps,
                    coalesce_window_secs,
                }
            )
        }
        "at_least" => {
            check_arity("Deps.at_least", args, 2)?;
            let min_ready = usize::try_from(args[0].as_i64("min_ready")?.max(1)).unwrap_or(1);
            let deps: Vec<DependencyExpr> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("Deps", format!("invalid deps list: {e}")))?;
            to_val!("Deps", &DependencyExpr::AtLeast { min_ready, deps })
        }
        "ordered" => {
            check_arity("Deps.ordered", args, 2)?;
            let first: DependencyExpr = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Deps", e.to_string()))?;
            let then: DependencyExpr = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("Deps", e.to_string()))?;
            to_val!(
                "Deps",
                &DependencyExpr::Ordered {
                    first: Box::new(first),
                    then: Box::new(then),
                }
            )
        }
        "fresh_within" => {
            check_arity("Deps.fresh_within", args, 2)?;
            let source_id = args[0].as_str("source_id")?.to_owned();
            let max_age_secs = u64::try_from(args[1].as_i64("max_age_secs")?.max(0)).unwrap_or(0);
            to_val!(
                "Deps",
                &DependencyExpr::FreshWithin {
                    source_id,
                    max_age_secs,
                }
            )
        }
        "is_satisfied" => {
            check_arity("Deps.is_satisfied", args, 2)?;
            let expr: DependencyExpr = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Deps", e.to_string()))?;
            let ready_list: Vec<String> = args[1]
                .as_list("arrived_sources")?
                .iter()
                .map(|v| Ok(v.as_str("source")?.to_owned()))
                .collect::<Result<_, ScriptError>>()?;
            let seq_map: BTreeMap<String, u64> = ready_list
                .into_iter()
                .enumerate()
                .map(|(i, s)| (s, (i as u64) + 1))
                .collect();
            Ok(Val::Bool(expr.is_satisfied(&seq_map)))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Deps.{other}"),
        }),
    }
}

/// Dispatches `LatePolicy.*` late-data remediation and carry-forward reconciliation constructors.
pub fn call_late_policy(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "alert_and_wait" => {
            check_arity("LatePolicy.alert_and_wait", args, 0)?;
            to_val!("LatePolicy", &LateDataPolicy::AlertAndWait)
        }
        "probe_then_escalate" => {
            check_arity("LatePolicy.probe_then_escalate", args, 2)?;
            let max_probes = u32::try_from(args[0].as_i64("max_probes")?.max(1)).unwrap_or(3);
            let interval_secs =
                u64::try_from(args[1].as_i64("interval_secs")?.max(1)).unwrap_or(60);
            to_val!(
                "LatePolicy",
                &LateDataPolicy::ProbeThenEscalate {
                    max_probes,
                    interval_secs,
                }
            )
        }
        "escalate_to_hitl" => {
            check_arity("LatePolicy.escalate_to_hitl", args, 1)?;
            let steward_role = args[0].as_str("steward_role")?.to_owned();
            to_val!(
                "LatePolicy",
                &LateDataPolicy::EscalateToHitl { steward_role }
            )
        }
        "carry_forward" => {
            check_arity("LatePolicy.carry_forward", args, 1)?;
            let rec = as_rec(&args[0], "LatePolicy.carry_forward")?;
            let max_lag_days = get_u32(rec, "max_lag_days", 2);
            let emit_warning_incident = get_bool(rec, "emit_warning_incident", true);
            let mode = get_str(rec, "reconcile_mode").unwrap_or("delta_diff_and_compensate");
            let reconcile_on_late_arrival = match mode {
                "always_reprocess" => LateCarryForwardReconcile::AlwaysReprocess,
                "notify_only" => LateCarryForwardReconcile::NotifyOnly,
                _ => LateCarryForwardReconcile::DeltaDiffAndCompensate {
                    join_key_cols: parse_strings(rec, "join_key_cols")?,
                    require_hitl_for_gold: get_bool(rec, "require_hitl_for_gold", true),
                },
            };
            to_val!(
                "LatePolicy",
                &LateDataPolicy::CarryForwardPriorPartition {
                    max_lag_days,
                    emit_warning_incident,
                    reconcile_on_late_arrival,
                }
            )
        }
        "trigger_recovery_flow" => {
            check_arity("LatePolicy.trigger_recovery_flow", args, 1)?;
            to_val!(
                "LatePolicy",
                &LateDataPolicy::TriggerRecoveryFlow {
                    flow_id: args[0].as_str("flow_id")?.to_owned(),
                }
            )
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("LatePolicy.{other}"),
        }),
    }
}

/// Dispatches `Expect.*` calendar-aware expected-arrival SLA contracts.
pub fn call_expect(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "arrival" => {
            check_arity("Expect.arrival", args, 1)?;
            let rec = as_rec(&args[0], "Expect.arrival")?;
            let on_late: LateDataPolicy = match rec.get("on_late") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Expect", format!("invalid on_late policy: {e}")))?,
                None => LateDataPolicy::AlertAndWait,
            };
            let min_row_count = rec
                .get("min_row_count")
                .and_then(|v| v.as_i64("min_row_count").ok())
                .map(|n| u64::try_from(n.max(0)).unwrap_or(0));
            let min_volume_ratio_of_median = rec
                .get("min_volume_ratio_of_median")
                .and_then(|v| v.as_f64("min_volume_ratio_of_median").ok());
            let spec = ExpectedArrivalSpec {
                calendar: get_str(rec, "calendar").unwrap_or("daily").to_owned(),
                timezone: get_str(rec, "timezone").unwrap_or("UTC").to_owned(),
                warn_by_local: req_str("Expect", rec, "warn_by_local")?.to_owned(),
                error_by_local: req_str("Expect", rec, "error_by_local")?.to_owned(),
                min_row_count,
                min_volume_ratio_of_median,
                on_late,
            };
            to_val!("Expect", &spec)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Expect.{other}"),
        }),
    }
}

/// Dispatches `DqMode.*` in-band blocking & out-of-band optimistic DQ execution policies.
pub fn call_dq_mode(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "in_band_blocking" => {
            check_arity("DqMode.in_band_blocking", args, 0)?;
            to_val!("DqMode", &DqExecutionMode::InBandBlocking)
        }
        "out_of_band_optimistic" => {
            check_arity("DqMode.out_of_band_optimistic", args, 1)?;
            let rec = as_rec(&args[0], "DqMode.out_of_band_optimistic")?;
            let max_allowed_subscribers = get_u32(rec, "max_allowed_subscribers", 3);
            let comp_kind = get_str(rec, "compensation").unwrap_or("rollback_snapshot_and_notify");
            let compensation = match comp_kind {
                "bitemporal_retract_and_notify" => {
                    OobCompensationStrategy::BitemporalRetractAndNotify
                }
                "quarantine_and_trigger_reversal_flow" => {
                    OobCompensationStrategy::QuarantineAndTriggerReversalFlow {
                        reversal_flow_id: req_str("DqMode", rec, "reversal_flow_id")?.to_owned(),
                    }
                }
                _ => OobCompensationStrategy::RollbackSnapshotAndNotify,
            };
            to_val!(
                "DqMode",
                &DqExecutionMode::OutOfBandOptimistic {
                    max_allowed_subscribers,
                    compensation,
                }
            )
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("DqMode.{other}"),
        }),
    }
}

/// Dispatches `Maintain.*` lakehouse maintenance & GDPR erasure (`CryptoShred` / `PhysicalRewriteVacuum`).
pub fn call_maintain(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "lakehouse" => {
            check_arity("Maintain.lakehouse", args, 1)?;
            let rec = as_rec(&args[0], "Maintain.lakehouse")?;
            let engine = MaintenanceEngine::parse(get_str(rec, "engine").unwrap_or("iceberg"))
                .map_err(|e| err_host("Maintain", e.to_string()))?;
            let gdpr: Option<GdprErasureStrategy> = match rec.get("gdpr") {
                Some(v) => Some(
                    serde_json::from_value(val_to_json(v)?)
                        .map_err(|e| err_host("Maintain", format!("invalid gdpr strategy: {e}")))?,
                ),
                None => None,
            };
            let spec = MaintenanceSpec {
                target_table: req_str("Maintain", rec, "target_table")?.to_owned(),
                engine,
                schedule_cron: get_str(rec, "schedule_cron")
                    .unwrap_or("0 3 * * 0")
                    .to_owned(),
                zorder_by: parse_strings(rec, "zorder_by")?,
                target_file_size_mb: get_u32(rec, "target_file_size_mb", 256),
                expire_snapshots_older_than_days: get_u32(
                    rec,
                    "expire_snapshots_older_than_days",
                    30,
                ),
                retain_min_snapshots: get_u32(rec, "retain_min_snapshots", 10),
                vacuum_retain_hours: get_u32(rec, "vacuum_retain_hours", 168),
                partition_retention_days: rec
                    .get("partition_retention_days")
                    .and_then(|v| v.as_i64("partition_retention_days").ok())
                    .map(|n| u32::try_from(n.max(1)).unwrap_or(1)),
                gdpr,
            };
            to_val!("Maintain", &spec)
        }
        "compile_plan" => {
            check_arity("Maintain.compile_plan", args, 1)?;
            let spec: MaintenanceSpec = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Maintain", e.to_string()))?;
            match compile_maintenance_plan(&spec) {
                Ok(plan) => {
                    let j = serde_json::to_value(&plan)
                        .map_err(|e| err_host("Maintain", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "crypto_shred" => {
            check_arity("Maintain.crypto_shred", args, 1)?;
            let rec = as_rec(&args[0], "Maintain.crypto_shred")?;
            let strategy = GdprErasureStrategy::CryptoShred {
                subject_key: req_str("Maintain", rec, "subject_key")?.to_owned(),
                kms_prefix: req_str("Maintain", rec, "kms_prefix")?.to_owned(),
                pii_columns: parse_strings(rec, "pii_columns")?,
            };
            to_val!("Maintain", &strategy)
        }
        "physical_rewrite" => {
            check_arity("Maintain.physical_rewrite", args, 1)?;
            let rec = as_rec(&args[0], "Maintain.physical_rewrite")?;
            let strategy = GdprErasureStrategy::PhysicalRewriteVacuum {
                subject_key: req_str("Maintain", rec, "subject_key")?.to_owned(),
                mask_instead_of_delete_cols: parse_strings(rec, "mask_cols")?,
            };
            to_val!("Maintain", &strategy)
        }
        "compile_gdpr_plan" => {
            check_arity("Maintain.compile_gdpr_plan", args, 5)?;
            let target_table = args[0].as_str("target_table")?;
            let strategy: GdprErasureStrategy = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("Maintain", e.to_string()))?;
            let subject_id = args[2].as_str("subject_id")?;
            let engine = MaintenanceEngine::parse(args[3].as_str("engine")?)
                .map_err(|e| err_host("Maintain", e.to_string()))?;
            let dialect = SqlDialect::parse(args[4].as_str("dialect")?)
                .map_err(|e| err_host("Maintain", e.to_string()))?;
            match compile_gdpr_erasure_plan(target_table, &strategy, subject_id, engine, dialect) {
                Ok(plan) => {
                    let j = serde_json::to_value(&plan)
                        .map_err(|e| err_host("Maintain", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Maintain.{other}"),
        }),
    }
}

/// Dispatches `Stream.*` continuous monoidal streaming pipeline specs.
pub fn call_stream(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "tumbling" => {
            check_arity("Stream.tumbling", args, 1)?;
            let duration_secs =
                u64::try_from(args[0].as_i64("duration_secs")?.max(1)).unwrap_or(60);
            to_val!("Stream", &StreamWindowSpec::Tumbling { duration_secs })
        }
        "sliding" => {
            check_arity("Stream.sliding", args, 2)?;
            let duration_secs =
                u64::try_from(args[0].as_i64("duration_secs")?.max(1)).unwrap_or(60);
            let slide_secs = u64::try_from(args[1].as_i64("slide_secs")?.max(1)).unwrap_or(10);
            to_val!(
                "Stream",
                &StreamWindowSpec::Sliding {
                    duration_secs,
                    slide_secs,
                }
            )
        }
        "session" => {
            check_arity("Stream.session", args, 1)?;
            let gap_secs = u64::try_from(args[0].as_i64("gap_secs")?.max(1)).unwrap_or(300);
            to_val!("Stream", &StreamWindowSpec::Session { gap_secs })
        }
        "pipeline" => {
            check_arity("Stream.pipeline", args, 1)?;
            let rec = as_rec(&args[0], "Stream.pipeline")?;
            let window: StreamWindowSpec = match rec.get("window") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Stream", format!("invalid window: {e}")))?,
                None => StreamWindowSpec::Tumbling { duration_secs: 60 },
            };
            let spec = StreamPipelineSpec {
                stream_id: req_str("Stream", rec, "stream_id")?.to_owned(),
                source_topic: req_str("Stream", rec, "source_topic")?.to_owned(),
                consumer_group: get_str(rec, "consumer_group")
                    .unwrap_or("portico-stream")
                    .to_owned(),
                event_time_col: get_str(rec, "event_time_col")
                    .unwrap_or("event_ts")
                    .to_owned(),
                allowed_lateness_secs: get_u64(rec, "allowed_lateness_secs", 300),
                key_by: parse_strings(rec, "key_by")?,
                window,
                checkpoint_interval_secs: get_u64(rec, "checkpoint_interval_secs", 30),
                sink_target: req_str("Stream", rec, "sink_target")?.to_owned(),
                emit_watermark_asset: req_str("Stream", rec, "emit_watermark_asset")?.to_owned(),
                late_event_sink: get_str(rec, "late_event_sink").map(ToOwned::to_owned),
            };
            to_val!("Stream", &spec)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Stream.{other}"),
        }),
    }
}

/// Dispatches `Asset.*` declarative asset definition & static graph validation.
pub fn call_asset(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "define" => {
            check_arity("Asset.define", args, 1)?;
            let rec = as_rec(&args[0], "Asset.define")?;
            let asset_id = req_str("Asset", rec, "id")?.to_owned();
            let kind = match get_str(rec, "kind").unwrap_or("sql_model") {
                "external_source" => AssetKind::ExternalSource,
                "flow_dag" => AssetKind::FlowDag,
                "stored_procedure" => AssetKind::StoredProcedure,
                "stream_pipeline" => AssetKind::StreamPipeline,
                "maintenance_job" => AssetKind::MaintenanceJob,
                _ => AssetKind::SqlModel,
            };
            let partition_scheme: PartitionScheme = match rec.get("partition") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Asset", format!("invalid partition: {e}")))?,
                None => PartitionScheme::Global,
            };
            let triggers: Vec<TriggerSpec> = match rec.get("triggers") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Asset", format!("invalid triggers: {e}")))?,
                None => Vec::new(),
            };
            let deps: Option<DependencyExpr> = match rec.get("deps") {
                Some(v) => Some(
                    serde_json::from_value(val_to_json(v)?)
                        .map_err(|e| err_host("Asset", format!("invalid deps: {e}")))?,
                ),
                None => None,
            };
            let expect: Option<ExpectedArrivalSpec> = match rec
                .get("expected")
                .or_else(|| rec.get("expect_arrival"))
                .or_else(|| rec.get("expect"))
            {
                Some(v) => Some(
                    serde_json::from_value(val_to_json(v)?)
                        .map_err(|e| err_host("Asset", format!("invalid expected arrival: {e}")))?,
                ),
                None => None,
            };
            let dq_mode: DqExecutionMode = match rec.get("dq_mode") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Asset", format!("invalid dq_mode: {e}")))?,
                None => DqExecutionMode::InBandBlocking,
            };
            let dq_checks: Vec<SqlCheckSpec> = match rec.get("dq_checks") {
                Some(v) => serde_json::from_value(val_to_json(v)?)
                    .map_err(|e| err_host("Asset", format!("invalid dq_checks: {e}")))?,
                None => Vec::new(),
            };
            let on_upstream_restatement =
                match get_str(rec, "on_upstream_restatement").unwrap_or("auto_re_run") {
                    "require_hitl_approval" | "hitl" => RestatementPolicy::RequireHitlApproval,
                    "ignore" => RestatementPolicy::Ignore,
                    _ => RestatementPolicy::AutoReRun,
                };
            let maintenance: Option<MaintenanceSpec> = match rec.get("maintenance") {
                Some(v) => Some(
                    serde_json::from_value(val_to_json(v)?)
                        .map_err(|e| err_host("Asset", format!("invalid maintenance: {e}")))?,
                ),
                None => None,
            };
            let model: Option<ModelDef> = match rec.get("model") {
                Some(v) => Some(
                    serde_json::from_value(val_to_json(v)?)
                        .map_err(|e| err_host("Asset", format!("invalid model: {e}")))?,
                ),
                None => None,
            };
            let spec = AssetSpec {
                asset_id,
                kind,
                partition_scheme,
                triggers,
                deps,
                expect,
                dq_mode,
                dq_checks,
                on_upstream_restatement,
                concurrency_pool: get_str(rec, "concurrency_pool")
                    .unwrap_or("default")
                    .to_owned(),
                priority: i32::try_from(get_u64(rec, "priority", 100)).unwrap_or(100),
                classification: get_str(rec, "classification")
                    .unwrap_or("internal")
                    .to_owned(),
                owner: get_str(rec, "owner").unwrap_or("data-eng").to_owned(),
                wap_engine: get_str(rec, "wap_engine").map(ToOwned::to_owned),
                maintenance,
                model,
            };
            to_val!("Asset", &spec)
        }
        "validate_graph" => {
            check_arity("Asset.validate_graph", args, 2)?;
            let name = args[0].as_str("graph_name")?;
            let assets: Vec<AssetSpec> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host("Asset", format!("invalid Asset list: {e}")))?;
            match validate_asset_graph(name, assets) {
                Ok(graph) => {
                    let j = serde_json::to_value(&graph)
                        .map_err(|e| err_host("Asset", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Asset.{other}"),
        }),
    }
}

fn parse_closure_type(raw: &str) -> ClosureType {
    match raw.trim().to_ascii_lowercase().as_str() {
        "weekend" => ClosureType::Weekend,
        "scheduled_holiday" | "holiday" => ClosureType::ScheduledHoliday,
        "early_close" | "half_day" => ClosureType::EarlyClose,
        "national_mourning" | "mourning" => ClosureType::NationalMourning,
        "emergency_closure" | "emergency" => ClosureType::EmergencyClosure,
        "weather_disaster" | "weather" => ClosureType::WeatherDisaster,
        "market_halt" | "halt" => ClosureType::MarketHalt,
        "exchange_outage" | "outage" => ClosureType::ExchangeOutage,
        "royal_proclamation" | "royal" => ClosureType::RoyalProclamation,
        "firm_holiday" | "firm" => ClosureType::FirmHoliday,
        _ => ClosureType::Custom,
    }
}

fn parse_halt_type(raw: &str) -> SecurityHaltType {
    match raw.trim().to_ascii_lowercase().as_str() {
        "news_pending" => SecurityHaltType::NewsPending,
        "regulatory_luld" | "luld" => SecurityHaltType::RegulatoryLuld,
        "circuit_breaker" => SecurityHaltType::CircuitBreaker,
        "exchange_suspension" | "suspension" => SecurityHaltType::ExchangeSuspension,
        "corporate_action" => SecurityHaltType::CorporateAction,
        _ => SecurityHaltType::Emergency,
    }
}

fn parse_security_id_kind(raw: &str) -> SecurityIdKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "isin" => SecurityIdKind::Isin,
        "sedol" => SecurityIdKind::Sedol,
        "ticker" => SecurityIdKind::Ticker,
        "figi" => SecurityIdKind::Figi,
        _ => SecurityIdKind::Cusip,
    }
}

/// Dispatches pure-Roc `Calendar.*` multi-jurisdiction calculator, data overrides, and
/// fine-grained security halt operations (`NYSE`, `LSE`, `TSE`, `EUREX`, `Global`, unions/intersections).
pub fn call_calendar(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "standard" => {
            check_arity("Calendar.standard", args, 0)?;
            to_val!("Calendar", &CalendarRegistry::with_standard_markets())
        }
        "with_override" => {
            check_arity("Calendar.with_override", args, 2)?;
            let mut reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", format!("invalid CalendarRegistry: {e}")))?;
            let rec = as_rec(&args[1], "Calendar.with_override")?;
            let scope = match get_str(rec, "scope").unwrap_or("region") {
                "global" => CalendarScope::Global,
                _ => CalendarScope::Region {
                    calendar_id: req_str("Calendar", rec, "calendar_id")?.to_owned(),
                },
            };
            let start_date = req_str("Calendar", rec, "start_date")?.to_owned();
            let end_date = get_str(rec, "end_date")
                .map_or_else(|| start_date.clone(), ToOwned::to_owned);
            let closure_type = parse_closure_type(
                get_str(rec, "closure_type").unwrap_or("custom"),
            );
            let vol = rec
                .get("expected_volume_factor")
                .and_then(|v| v.as_f64("expected_volume_factor").ok())
                .unwrap_or(0.5);
            let action = match get_str(rec, "action").unwrap_or("full_day_closed") {
                "half_day_early_close" | "half_day" => CalendarOverrideAction::HalfDayEarlyClose {
                    closure_type,
                    close_time_local: get_str(rec, "close_time_local")
                        .unwrap_or("13:00")
                        .to_owned(),
                    expected_volume_factor: vol,
                },
                "delayed_open" => CalendarOverrideAction::DelayedOpen {
                    open_time_local: get_str(rec, "open_time_local")
                        .unwrap_or("11:00")
                        .to_owned(),
                    expected_volume_factor: vol,
                },
                "force_open" => CalendarOverrideAction::ForceOpen {
                    close_time_local: get_str(rec, "close_time_local").map(ToOwned::to_owned),
                    expected_volume_factor: rec
                        .get("expected_volume_factor")
                        .and_then(|v| v.as_f64("expected_volume_factor").ok())
                        .unwrap_or(1.0),
                },
                _ => CalendarOverrideAction::FullDayClosed { closure_type },
            };
            let ov = CalendarOverride {
                override_id: req_str("Calendar", rec, "override_id")?.to_owned(),
                scope,
                start_date,
                end_date,
                action,
                rationale: req_str("Calendar", rec, "rationale")?.to_owned(),
                authority: get_str(rec, "authority").unwrap_or("Ops").to_owned(),
                recorded_by: get_str(rec, "recorded_by").unwrap_or("roc-script").to_owned(),
            };
            match reg.add_override(ov) {
                Ok(()) => {
                    let j = serde_json::to_value(&reg)
                        .map_err(|e| err_host("Calendar", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "with_security_halt" => {
            check_arity("Calendar.with_security_halt", args, 2)?;
            let mut reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", format!("invalid CalendarRegistry: {e}")))?;
            let rec = as_rec(&args[1], "Calendar.with_security_halt")?;
            let start_date = req_str("Calendar", rec, "start_date")?.to_owned();
            let end_date = get_str(rec, "end_date")
                .map_or_else(|| start_date.clone(), ToOwned::to_owned);
            let full_day = get_bool(rec, "full_day", true);
            let halt = SecurityHalt {
                halt_id: req_str("Calendar", rec, "halt_id")?.to_owned(),
                security_id_kind: parse_security_id_kind(
                    get_str(rec, "security_id_kind").unwrap_or("cusip"),
                ),
                security_id: req_str("Calendar", rec, "security_id")?.to_owned(),
                calendar_id: get_str(rec, "calendar_id").unwrap_or("nyse").to_owned(),
                start_date,
                end_date,
                full_day,
                halt_start_utc: get_str(rec, "halt_start_utc").map(ToOwned::to_owned),
                halt_end_utc: get_str(rec, "halt_end_utc").map(ToOwned::to_owned),
                halt_type: parse_halt_type(get_str(rec, "halt_type").unwrap_or("news_pending")),
                expected_volume_factor: rec
                    .get("expected_volume_factor")
                    .and_then(|v| v.as_f64("expected_volume_factor").ok())
                    .unwrap_or(if full_day { 0.0 } else { 0.5 }),
                rationale: req_str("Calendar", rec, "rationale")?.to_owned(),
                authority: get_str(rec, "authority").unwrap_or("Exchange").to_owned(),
                recorded_by: get_str(rec, "recorded_by").unwrap_or("roc-script").to_owned(),
            };
            match reg.add_security_halt(halt) {
                Ok(()) => {
                    let j = serde_json::to_value(&reg)
                        .map_err(|e| err_host("Calendar", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "status" => {
            check_arity("Calendar.status", args, 3)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let date_ymd = args[2].as_str("date_ymd")?;
            match reg.evaluate_date(&expr, date_ymd) {
                Ok(st) => {
                    let j = serde_json::to_value(&st)
                        .map_err(|e| err_host("Calendar", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "is_trading_day" => {
            check_arity("Calendar.is_trading_day", args, 3)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let date_ymd = args[2].as_str("date_ymd")?;
            match reg.is_trading_day(&expr, date_ymd) {
                Ok(b) => Ok(Val::ok(Val::Bool(b))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "add_trading_days" => {
            check_arity("Calendar.add_trading_days", args, 4)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let date_ymd = args[2].as_str("date_ymd")?;
            let offset = i32::try_from(args[3].as_i64("offset")?)
                .map_err(|_| err_host("Calendar", "offset out of i32 range"))?;
            match reg.add_trading_days(&expr, date_ymd, offset) {
                Ok(d) => Ok(Val::ok(Val::str(d))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "prev_trading_day" => {
            check_arity("Calendar.prev_trading_day", args, 3)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let date_ymd = args[2].as_str("date_ymd")?;
            match reg.prev_trading_day(&expr, date_ymd) {
                Ok(d) => Ok(Val::ok(Val::str(d))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "next_trading_day" => {
            check_arity("Calendar.next_trading_day", args, 3)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let date_ymd = args[2].as_str("date_ymd")?;
            match reg.next_trading_day(&expr, date_ymd) {
                Ok(d) => Ok(Val::ok(Val::str(d))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "trading_days_between" => {
            check_arity("Calendar.trading_days_between", args, 4)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let start_ymd = args[2].as_str("start_ymd")?;
            let end_ymd = args[3].as_str("end_ymd")?;
            match reg.trading_days_between(&expr, start_ymd, end_ymd) {
                Ok(n) => Ok(Val::ok(Val::I64(n))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "security_day" => {
            check_arity("Calendar.security_day", args, 4)?;
            let reg: CalendarRegistry = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let expr = CalendarExpr::parse(args[1].as_str("calendar_expr")?)
                .map_err(|e| err_host("Calendar", e.to_string()))?;
            let date_ymd = args[2].as_str("date_ymd")?;
            let security_id = args[3].as_str("security_id")?;
            match reg.evaluate_security_day(&expr, date_ymd, security_id) {
                Ok(ctx) => {
                    let j = serde_json::to_value(&ctx)
                        .map_err(|e| err_host("Calendar", e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Calendar.{other}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use roc_forge_script::{CapabilityProfile, EvalBudget, HostRegistry, ScriptContext};

    use crate::eval_module_function;

    #[test]
    fn pure_roc_day2_orchestrate_dsl_compiles_and_validates_graph() {
        let src = r#"
module [run]

run = |_| {
    trades_src = Asset.define({
        id: "bronze.trades",
        kind: "external_source",
        partition: Partition.trading_daily("nyse-trading"),
        triggers: [Trigger.file_arrival({ uri_pattern: "s3://dxp/trades/{{partition}}/*.parquet" })],
        expected: Expect.arrival({
            calendar: "nyse-trading",
            timezone: "America/New_York",
            warn_by_local: "18:00",
            error_by_local: "18:30",
            min_row_count: 100,
            on_late: LatePolicy.alert_and_wait(),
        }),
        classification: "internal",
        owner: "equities-de",
    })

    sec_master = Asset.define({
        id: "bronze.security_master",
        kind: "external_source",
        partition: Partition.trading_daily("nyse-trading"),
        triggers: [Trigger.table_commit("dxp.bronze.security_master", "dxp")],
        expected: Expect.arrival({
            calendar: "nyse-trading",
            timezone: "America/New_York",
            warn_by_local: "19:30",
            error_by_local: "20:00",
            on_late: LatePolicy.carry_forward({
                max_lag_days: 3,
                join_key_cols: ["cusip"],
                require_hitl_for_gold: True,
            }),
        }),
        classification: "internal",
        owner: "ref-data",
    })

    silver_deps = Deps.all_of([
        Deps.ready_eager_stage("bronze.trades", "stage_trades_60m", "trades_staged"),
        Deps.ready("bronze.security_master"),
    ])

    maint = Maintain.lakehouse({
        target_table: "dxp.silver.trades_validated",
        engine: "iceberg",
        zorder_by: ["trade_date", "cusip"],
        vacuum_retain_hours: 168,
        gdpr: Maintain.crypto_shred({
            subject_key: "client_id",
            kms_prefix: "vault://transit/dxp/clients",
            pii_columns: ["email"],
        }),
    })

    silver = Asset.define({
        id: "silver.trades_validated",
        kind: "sql_model",
        partition: Partition.trading_daily("nyse-trading"),
        deps: silver_deps,
        dq_mode: DqMode.out_of_band_optimistic({
            max_allowed_subscribers: 2,
            compensation: "bitemporal_retract_and_notify",
        }),
        maintenance: maint,
        classification: "internal",
        owner: "equities-de",
    })

    graph = Asset.validate_graph("equities_eod", [trades_src, sec_master, silver])
    maint_plan = Maintain.compile_plan(maint)
    stream = Stream.pipeline({
        stream_id: "ticks_1m",
        source_topic: "equities.ticks.v1",
        window: Stream.tumbling(60),
        sink_target: "dxp.silver.tick_bars_1m",
        emit_watermark_asset: "silver.tick_bars_1m",
    })

    sat_partial = Deps.is_satisfied(silver_deps, ["bronze.trades"])
    sat_both = Deps.is_satisfied(silver_deps, ["bronze.trades", "bronze.security_master"])

    {
        graph_ok: Result.is_ok(graph),
        maint_ok: Result.is_ok(maint_plan),
        stream_id: stream.stream_id,
        sat_partial: sat_partial,
        sat_both: sat_both,
    }
}
"#;
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let out = eval_module_function(
            "Day2Test",
            src,
            "run",
            &[roc_forge_script::ScriptValue::Unit],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget::default(),
        )
        .expect("eval Day2Test");
        let j = out.value.to_json();
        assert_eq!(j["graph_ok"], serde_json::json!(true));
        assert_eq!(j["maint_ok"], serde_json::json!(true));
        assert_eq!(j["stream_id"], serde_json::json!("ticks_1m"));
        assert_eq!(j["sat_partial"], serde_json::json!(false));
        assert_eq!(j["sat_both"], serde_json::json!(true));
    }

    #[test]
    fn pure_roc_calendar_multi_jurisdiction_overrides_and_security_halts() {
        let src = r#"
module [run]

run = |_| {
    reg0 = Calendar.standard()
    reg1 = Result.with_default(
        Calendar.with_override(reg0, {
            override_id: "nyse-half-day-ops",
            scope: "region",
            calendar_id: "nyse",
            start_date: "2026-06-15",
            action: "half_day",
            closure_type: "market_halt",
            close_time_local: "13:00",
            expected_volume_factor: 0.45,
            rationale: "Ad-hoc afternoon market halt",
            authority: "NYSE",
        }),
        reg0,
    )
    reg2 = Result.with_default(
        Calendar.with_security_halt(reg1, {
            halt_id: "halt-aapl",
            security_id_kind: "cusip",
            security_id: "037833100",
            calendar_id: "nyse",
            start_date: "2026-06-16",
            full_day: True,
            halt_type: "news_pending",
            rationale: "SEC Rule 12k-2 news-pending halt",
            authority: "SEC",
        }),
        reg1,
    )

    prev_after_911 = Result.with_default(Calendar.prev_trading_day(reg2, "nyse", "2001-09-17"), "")
    lse_jul4 = Result.with_default(Calendar.is_trading_day(reg2, "lse", "2025-07-04"), False)
    nyse_boxing = Result.with_default(Calendar.is_trading_day(reg2, "nyse", "2025-12-26"), False)
    lse_boxing = Result.with_default(Calendar.is_trading_day(reg2, "lse", "2025-12-26"), True)
    tse_xmas = Result.with_default(Calendar.is_trading_day(reg2, "tse", "2025-12-25"), False)
    union_jul4 = Result.with_default(Calendar.is_trading_day(reg2, "union(nyse,lse,tse)", "2025-07-04"), False)
    all_jul4 = Result.with_default(Calendar.is_trading_day(reg2, "all(nyse,lse)", "2025-07-04"), True)
    sec_halt_ok = match Calendar.security_day(reg2, "nyse", "2026-06-16", "037833100") {
        Ok(ctx) => ctx.suppress_missing_volume_dq
        Err(_) => False
    }
    half_day_ok = match Calendar.status(reg2, "nyse", "2026-06-15") {
        Ok(st) => st.is_half_day
        Err(_) => False
    }

    {
        prev_after_911: prev_after_911,
        lse_jul4: lse_jul4,
        nyse_boxing: nyse_boxing,
        lse_boxing: lse_boxing,
        tse_xmas: tse_xmas,
        union_jul4: union_jul4,
        all_jul4: all_jul4,
        sec_halt_ok: sec_halt_ok,
        half_day_ok: half_day_ok,
    }
}
"#;
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let out = eval_module_function(
            "CalTest",
            src,
            "run",
            &[roc_forge_script::ScriptValue::Unit],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget::default(),
        )
        .expect("eval CalTest");
        let j = out.value.to_json();
        assert_eq!(j["prev_after_911"], serde_json::json!("2001-09-10"));
        assert_eq!(j["lse_jul4"], serde_json::json!(true));
        assert_eq!(j["nyse_boxing"], serde_json::json!(true));
        assert_eq!(j["lse_boxing"], serde_json::json!(false));
        assert_eq!(j["tse_xmas"], serde_json::json!(true));
        assert_eq!(j["union_jul4"], serde_json::json!(true));
        assert_eq!(j["all_jul4"], serde_json::json!(false));
        assert_eq!(j["sec_halt_ok"], serde_json::json!(true));
        assert_eq!(j["half_day_ok"], serde_json::json!(true));
    }
}

