//! Apache Arrow 60 & DataFusion 56 UDF runtime for Roc 0.1.0.
//!
//! Provides four type-safe, sandboxed extension points:
//! - [`RocScalarUdf`]: multi-argument vectorized Scalar UDFs (pooled Direct WASM `<fn>_batch_cols`
//!   for primitive columns + `roc-forge-eval` for strings, records, lists, decimals, and null-aware logic)
//! - [`RocMonoidalUdaf`]: associative Monoidal UDAFs (`init` / `update` / `merge` / `evaluate`)
//!   with binary state serialization & automatic monoid-law oracle verification
//! - [`RocWindowUdwf`]: partition-parallel Window UDWFs (`eval_partition`)
//! - [`RocTableFunction`]: Table-Valued Functions (`SELECT * FROM roc_table_fn(...)`)

#![forbid(unsafe_code)]

pub mod aggregate;
pub mod calendar_udtf;
pub mod scalar;
pub mod sql_runner;
pub mod synth_udtf;
pub mod table;
pub mod types;
pub mod window;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use datafusion::execution::context::SessionContext;
use datafusion::logical_expr::{AggregateUDF, ScalarUDF, WindowUDF};
use roc_forge_script::{FlowObserver, PROBE_UDF_BATCH, ProbeEvent, ProbePhase, ProbeTrack, W3cTraceContext};
use roc_forge_wasm::WasmScriptEngine;

static UDF_PROBE_FAST_FLAG: AtomicBool = AtomicBool::new(false);
static GLOBAL_UDF_OBSERVER: RwLock<Option<Arc<dyn FlowObserver>>> = RwLock::new(None);

/// Installs (or clears) a process-wide [`FlowObserver`] for `PROBE_UDF_BATCH` telemetry on
/// DataFusion Roc UDF invocations. When unset, the hot path performs a single relaxed atomic load.
pub fn set_global_udf_observer(observer: Option<Arc<dyn FlowObserver>>) {
    UDF_PROBE_FAST_FLAG.store(observer.is_some(), Ordering::Relaxed);
    if let Ok(mut guard) = GLOBAL_UDF_OBSERVER.write() {
        *guard = observer;
    }
}

/// Returns the active [`FlowObserver`] if `PROBE_UDF_BATCH` is enabled (zero-lock fast path when unset).
pub(crate) fn active_udf_batch_observer(
    local: Option<&Arc<dyn FlowObserver>>,
) -> Option<Arc<dyn FlowObserver>> {
    if let Some(obs) = local {
        if (obs.active_mask() & PROBE_UDF_BATCH) != 0 {
            return Some(Arc::clone(obs));
        }
    }
    if !UDF_PROBE_FAST_FLAG.load(Ordering::Relaxed) {
        return None;
    }
    let guard = GLOBAL_UDF_OBSERVER.read().ok()?;
    let obs = guard.as_ref()?;
    if (obs.active_mask() & PROBE_UDF_BATCH) != 0 {
        Some(Arc::clone(obs))
    } else {
        None
    }
}

/// Emits a `roc_udf::batch_eval` [`ProbeEvent`] linked to the active trace context.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_udf_batch_probe(
    obs: &dyn FlowObserver,
    udf_name: &str,
    backend: &str,
    num_rows: usize,
    duration_ns: u64,
    fuel_consumed: u64,
    bytes_processed: u64,
    ok: bool,
) {
    let ev = ProbeEvent::new(
        "roc_udf",
        "batch_eval",
        ProbePhase::End,
        W3cTraceContext::new_root(true),
        udf_name,
    )
    .with_track(if ok { ProbeTrack::Ok } else { ProbeTrack::Err })
    .with_duration_ns(duration_ns)
    .with_fuel(fuel_consumed)
    .with_bytes(bytes_processed)
    .with_attr("backend", backend)
    .with_attr("num_rows", num_rows.to_string());
    obs.emit(ev);
}

pub use aggregate::{MonoidLawReport, RocMonoidalUdaf};
pub use calendar_udtf::{
    CALENDAR_SQL_FUNCTION_NAMES, CalendarOverridesUdtf, CalendarTableMode, MAX_CALENDAR_SPAN_DAYS,
    SecurityHaltsUdtf, TradingCalendarUdtf, VersionedCalendarRegistry, epoch_days_to_simple_date,
    register_calendar_functions, simple_date_to_epoch_days,
};
pub use scalar::RocScalarUdf;
pub use sql_runner::{
    ModelDagExecutionReport, SqlExecutionOutput, apply_and_register_bitemporal_writes,
    batches_to_bounded_json, execute_model_dag_in_datafusion, execute_sql_plan,
    register_and_verify_bitemporal_table, run_sql_unit_test_in_datafusion,
};
pub use synth_udtf::{
    DEFAULT_MAX_SYNTH_ROWS, DEFAULT_SYNTH_BATCH_SIZE, SYNTH_SQL_FUNCTION_NAMES,
    SynthCorporaUdtf, SynthRegistrySnapshot, SynthTableProvider, SynthTableUdtf, SynthValuesUdtf,
    VersionedSynthRegistry, preview_value_gen, register_synth_functions, synth_type_to_arrow,
    table_spec_to_arrow_schema,
};
pub use table::RocTableFunction;
pub use types::{
    NullBehavior, RocUdfError, RocUdfSpec, UdfArrowType, UdfEnginePreference, UdfKind,
    UdfVolatility,
};
pub use window::RocWindowUdwf;

/// Summary returned after compiling and registering a Roc UDF into a DataFusion [`SessionContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredUdfHandle {
    pub sql_name: String,
    pub kind_label: &'static str,
    pub engine_label: &'static str,
    pub wasm_sha256: Option<String>,
}

/// Compiles, verifies, and registers a [`RocUdfSpec`] into a DataFusion 56 [`SessionContext`].
pub fn register_roc_udf(
    ctx: &SessionContext,
    spec: &RocUdfSpec,
    wasm_engine: Arc<WasmScriptEngine>,
) -> Result<RegisteredUdfHandle, RocUdfError> {
    match &spec.kind {
        UdfKind::Scalar {
            entry_fn,
            params,
            return_type,
            null_behavior,
            volatility,
        } => {
            let udf = RocScalarUdf::compile(
                &spec.sql_name,
                &spec.module_name,
                &spec.source,
                entry_fn,
                params.clone(),
                return_type.clone(),
                *null_behavior,
                *volatility,
                spec.engine_preference,
                spec.budget,
                wasm_engine,
            )?;
            let engine_label = udf.engine_label();
            let wasm_sha256 = udf.wasm_sha256().map(ToOwned::to_owned);
            ctx.register_udf(ScalarUDF::from(udf));
            Ok(RegisteredUdfHandle {
                sql_name: spec.sql_name.clone(),
                kind_label: "scalar",
                engine_label,
                wasm_sha256,
            })
        }
        UdfKind::MonoidalAggregate {
            init_fn,
            update_fn,
            merge_fn,
            evaluate_fn,
            params,
            return_type,
        } => {
            let udaf = RocMonoidalUdaf::compile(
                &spec.sql_name,
                &spec.module_name,
                &spec.source,
                init_fn,
                update_fn,
                merge_fn,
                evaluate_fn,
                params.clone(),
                return_type.clone(),
                spec.budget,
            )?;
            ctx.register_udaf(AggregateUDF::from(udaf));
            Ok(RegisteredUdfHandle {
                sql_name: spec.sql_name.clone(),
                kind_label: "monoidal_aggregate",
                engine_label: "eval",
                wasm_sha256: None,
            })
        }
        UdfKind::Window {
            eval_partition_fn,
            params,
            return_type,
        } => {
            let udwf = RocWindowUdwf::compile(
                &spec.sql_name,
                &spec.module_name,
                &spec.source,
                eval_partition_fn,
                params.clone(),
                return_type.clone(),
                spec.budget,
            )?;
            ctx.register_udwf(WindowUDF::from(udwf));
            Ok(RegisteredUdfHandle {
                sql_name: spec.sql_name.clone(),
                kind_label: "window",
                engine_label: "eval",
                wasm_sha256: None,
            })
        }
        UdfKind::Table {
            generate_fn,
            params,
            output_schema,
        } => {
            let udtf = RocTableFunction::compile(
                &spec.sql_name,
                &spec.module_name,
                &spec.source,
                generate_fn,
                params.clone(),
                output_schema.clone(),
                spec.budget,
            )?;
            ctx.register_udtf(&spec.sql_name, Arc::new(udtf));
            Ok(RegisteredUdfHandle {
                sql_name: spec.sql_name.clone(),
                kind_label: "table",
                engine_label: "eval",
                wasm_sha256: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Float64Type, Int64Type};
    use arrow_array::{Array, Float64Array, Int64Array, RecordBatch, StringArray};
    use arrow_schema::{DataType, Field, Schema};
    use datafusion::datasource::MemTable;
    use roc_forge_script::{EvalBudget, ScriptValue};

    use super::*;

    fn sample_trades_ctx() -> SessionContext {
        let ctx = SessionContext::new();
        let schema = Arc::new(Schema::new(vec![
            Field::new("desk", DataType::Utf8, false),
            Field::new("notional", DataType::Float64, true),
            Field::new("rating_tier", DataType::Int64, true),
            Field::new("spread_bps", DataType::Float64, true),
            Field::new("port_ret", DataType::Float64, true),
            Field::new("bench_ret", DataType::Float64, true),
        ]));
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(StringArray::from(vec!["EMEA", "EMEA", "US", "US"])),
                Arc::new(Float64Array::from(vec![
                    Some(100_000.0),
                    Some(200_000.0),
                    None,
                    Some(500_000.0),
                ])),
                Arc::new(Int64Array::from(vec![Some(1), Some(2), Some(3), Some(3)])),
                Arc::new(Float64Array::from(vec![
                    Some(20.0),
                    Some(60.0),
                    Some(80.0),
                    Some(90.0),
                ])),
                Arc::new(Float64Array::from(vec![
                    Some(0.08),
                    Some(0.10),
                    Some(0.05),
                    Some(0.12),
                ])),
                Arc::new(Float64Array::from(vec![
                    Some(0.06),
                    Some(0.07),
                    Some(0.05),
                    Some(0.08),
                ])),
            ],
        )
        .expect("batch");
        let tbl = MemTable::try_new(schema, vec![vec![batch]]).expect("memtable");
        ctx.register_table("trades", Arc::new(tbl)).expect("register");
        ctx
    }

    #[tokio::test]
    async fn multi_arg_direct_wasm_scalar_udf_with_null_propagation() {
        let ctx = sample_trades_ctx();
        let engine = Arc::new(WasmScriptEngine::new().expect("wasm engine"));

        let spec = RocUdfSpec {
            sql_name: "roc_risk_adjusted_notional".to_owned(),
            module_name: "RiskAdjusted".to_owned(),
            source: r"
module [risk_adjusted_notional]

risk_adjusted_notional : F64, I64, F64 -> F64
risk_adjusted_notional = |notional, rating_tier, spread_bps| {
    haircut = match rating_tier {
        1 => 0.02
        2 => 0.05
        3 => 0.12
        _ => 0.25
    }
    liq_penalty = if spread_bps > 50.0 { (spread_bps - 50.0) * 0.0005 } else { 0.0 }
    effective = 1.0 - haircut - liq_penalty
    if effective < 0.0 { 0.0 } else { notional * effective }
}
"
            .to_owned(),
            kind: UdfKind::Scalar {
                entry_fn: "risk_adjusted_notional".to_owned(),
                params: vec![
                    UdfArrowType::Float64,
                    UdfArrowType::Int64,
                    UdfArrowType::Float64,
                ],
                return_type: UdfArrowType::Float64,
                null_behavior: NullBehavior::NullPropagating,
                volatility: UdfVolatility::Immutable,
            },
            engine_preference: UdfEnginePreference::Auto,
            budget: EvalBudget::data_udf_default(),
        };

        let handle = register_roc_udf(&ctx, &spec, Arc::clone(&engine)).expect("register");
        assert_eq!(handle.engine_label, "direct_wasm");
        assert!(handle.wasm_sha256.is_some());

        let batches = ctx
            .sql("SELECT desk, roc_risk_adjusted_notional(notional, rating_tier, spread_bps) AS adj FROM trades ORDER BY desk, rating_tier")
            .await
            .expect("plan")
            .collect()
            .await
            .expect("collect");

        let adj = batches[0].column(1).as_primitive::<Float64Type>();
        assert!((adj.value(0) - 98_000.0).abs() < 1e-6); // EMEA tier 1: 100k * 0.98
        assert!((adj.value(1) - 189_000.0).abs() < 1e-6); // EMEA tier 2: 200k * (1 - 0.05 - 0.005)
        // One of the two US rows has NULL notional -> NULL output!
        let null_count = (0..adj.len()).filter(|&i| adj.is_null(i)).count();
        assert_eq!(null_count, 1);
    }

    #[tokio::test]
    async fn utf8_scalar_udf_and_monoidal_udaf_with_law_verification() {
        let ctx = sample_trades_ctx();
        let engine = Arc::new(WasmScriptEngine::new().expect("wasm engine"));

        // 1. String scalar UDF (auto-routes to Eval)
        let str_spec = RocUdfSpec {
            sql_name: "roc_desk_bucket".to_owned(),
            module_name: "DeskBucket".to_owned(),
            source: r#"
module [bucket]

bucket : Str, I64 -> Str
bucket = |desk, tier|
    if tier <= 2 { "${desk}_IG" } else { "${desk}_HY" }
"#
            .to_owned(),
            kind: UdfKind::Scalar {
                entry_fn: "bucket".to_owned(),
                params: vec![UdfArrowType::Utf8, UdfArrowType::Int64],
                return_type: UdfArrowType::Utf8,
                null_behavior: NullBehavior::NullPropagating,
                volatility: UdfVolatility::Immutable,
            },
            engine_preference: UdfEnginePreference::Auto,
            budget: EvalBudget::data_udf_default(),
        };
        let str_handle = register_roc_udf(&ctx, &str_spec, Arc::clone(&engine)).expect("register");
        assert_eq!(str_handle.engine_label, "eval");

        // 2. Associative Monoidal UDAF (weighted excess return)
        let udaf_src = r"
module [init, update, merge, evaluate]

init = |{}| { sum_w: 0.0, sum_w_excess: 0.0 }

update = |st, port_ret, bench_ret, weight|
    if weight <= 0.0 {
        st
    } else {
        {
            sum_w: st.sum_w + weight,
            sum_w_excess: st.sum_w_excess + (weight * (port_ret - bench_ret)),
        }
    }

merge = |a, b| {
    sum_w: a.sum_w + b.sum_w,
    sum_w_excess: a.sum_w_excess + b.sum_w_excess,
}

evaluate = |st|
    if st.sum_w == 0.0 { 0.0 } else { st.sum_w_excess / st.sum_w }
";
        let udaf = RocMonoidalUdaf::compile(
            "roc_weighted_excess_return",
            "WeightedExcess",
            udaf_src,
            "init",
            "update",
            "merge",
            "evaluate",
            vec![
                UdfArrowType::Float64,
                UdfArrowType::Float64,
                UdfArrowType::Float64,
            ],
            UdfArrowType::Float64,
            EvalBudget::data_udf_default(),
        )
        .expect("compile udaf");

        // Verify algebraic monoid laws (identity + split-merge associativity)!
        let law_report = udaf
            .verify_monoid_laws(
                &[
                    vec![ScriptValue::F64(0.08), ScriptValue::F64(0.06), ScriptValue::F64(100.0)],
                    vec![ScriptValue::F64(0.10), ScriptValue::F64(0.07), ScriptValue::F64(200.0)],
                    vec![ScriptValue::F64(0.12), ScriptValue::F64(0.08), ScriptValue::F64(500.0)],
                ],
                1e-9,
            )
            .expect("monoid laws hold");
        assert!(law_report.identity_law_passed);
        assert!(law_report.split_merge_passed);

        ctx.register_udaf(AggregateUDF::from(udaf));

        let batches = ctx
            .sql("SELECT desk, roc_weighted_excess_return(port_ret, bench_ret, notional) AS alpha FROM trades GROUP BY desk ORDER BY desk")
            .await
            .expect("plan")
            .collect()
            .await
            .expect("collect");

        let desks = batches[0].column(0).as_string::<i32>();
        let alphas = batches[0].column(1).as_primitive::<Float64Type>();
        assert_eq!(desks.value(0), "EMEA");
        // EMEA: (100k*0.02 + 200k*0.03) / 300k = 8000 / 300000 = 0.0266666667
        assert!((alphas.value(0) - (8_000.0 / 300_000.0)).abs() < 1e-6);
        assert_eq!(desks.value(1), "US");
        // US: 500k*0.04 / 500k = 0.04 (NULL row skipped)
        assert!((alphas.value(1) - 0.04).abs() < 1e-6);

        // Verify string scalar UDF query too
        let b2 = ctx
            .sql("SELECT roc_desk_bucket(desk, rating_tier) AS b FROM trades ORDER BY rating_tier LIMIT 2")
            .await
            .expect("plan str")
            .collect()
            .await
            .expect("collect str");
        assert_eq!(b2[0].column(0).as_string::<i32>().value(0), "EMEA_IG");
    }

    #[tokio::test]
    async fn window_udwf_and_table_udtf_execute_in_datafusion_sql() {
        let ctx = sample_trades_ctx();
        let engine = Arc::new(WasmScriptEngine::new().expect("wasm engine"));

        // 1. Window UDWF: cumulative sum across partition
        let win_spec = RocUdfSpec {
            sql_name: "roc_cum_notional".to_owned(),
            module_name: "CumNotional".to_owned(),
            source: r"
module [eval_partition]

eval_partition = |vals| {
    var $acc = 0.0
    var $out = []
    for v in vals {
        $acc = $acc + v
        $out = List.append($out, $acc)
    }
    $out
}
"
            .to_owned(),
            kind: UdfKind::Window {
                eval_partition_fn: "eval_partition".to_owned(),
                params: vec![UdfArrowType::Float64],
                return_type: UdfArrowType::Float64,
            },
            engine_preference: UdfEnginePreference::Eval,
            budget: EvalBudget::data_udf_default(),
        };
        register_roc_udf(&ctx, &win_spec, Arc::clone(&engine)).expect("register window");

        let win_batches = ctx
            .sql("SELECT desk, roc_cum_notional(notional) OVER (PARTITION BY desk ORDER BY rating_tier) AS cum FROM trades WHERE notional IS NOT NULL ORDER BY desk, rating_tier")
            .await
            .expect("win plan")
            .collect()
            .await
            .expect("win collect");
        let cum = win_batches[0].column(1).as_primitive::<Float64Type>();
        assert!((cum.value(0) - 100_000.0).abs() < 1e-6);
        assert!((cum.value(1) - 300_000.0).abs() < 1e-6);

        // 2. Table Function (UDTF): generate synthetic benchmark tiers and JOIN against trades!
        let udtf_spec = RocUdfSpec {
            sql_name: "roc_rating_tiers".to_owned(),
            module_name: "RatingTiers".to_owned(),
            source: r#"
module [generate]

generate = |max_tier| {
    var $i = 1
    var $rows = []
    while $i <= max_tier {
        label = if $i == 1 { "AAA" } else if $i == 2 { "AA" } else { "BB" }
        $rows = List.append($rows, { tier_id: $i, rating_label: label })
        $i = $i + 1
    }
    $rows
}
"#
            .to_owned(),
            kind: UdfKind::Table {
                generate_fn: "generate".to_owned(),
                params: vec![UdfArrowType::Int64],
                output_schema: vec![
                    ("tier_id".to_owned(), UdfArrowType::Int64),
                    ("rating_label".to_owned(), UdfArrowType::Utf8),
                ],
            },
            engine_preference: UdfEnginePreference::Eval,
            budget: EvalBudget::data_udf_default(),
        };
        register_roc_udf(&ctx, &udtf_spec, engine).expect("register udtf");

        let join_batches = ctx
            .sql("SELECT t.desk, r.rating_label, r.tier_id FROM trades t JOIN roc_rating_tiers(3) r ON t.rating_tier = r.tier_id WHERE t.desk = 'EMEA' ORDER BY r.tier_id")
            .await
            .expect("udtf join plan")
            .collect()
            .await
            .expect("udtf join collect");
        assert_eq!(join_batches[0].num_rows(), 2);
        assert_eq!(join_batches[0].column(1).as_string::<i32>().value(0), "AAA");
        assert_eq!(join_batches[0].column(1).as_string::<i32>().value(1), "AA");
        assert_eq!(join_batches[0].column(2).as_primitive::<Int64Type>().value(0), 1);
    }

    #[tokio::test]
    async fn scalar_udf_emits_probe_udf_batch_only_when_bit_enabled() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct RecordingObserver {
            mask: AtomicU64,
            events: Mutex<Vec<ProbeEvent>>,
        }
        impl FlowObserver for RecordingObserver {
            fn active_mask(&self) -> u64 {
                self.mask.load(Ordering::Relaxed)
            }
            fn emit(&self, event: ProbeEvent) {
                self.events.lock().unwrap().push(event);
            }
        }

        let obs = Arc::new(RecordingObserver {
            mask: AtomicU64::new(0),
            events: Mutex::new(Vec::new()),
        });
        let engine = Arc::new(WasmScriptEngine::new().expect("wasm engine"));
        let udf = RocScalarUdf::compile(
            "roc_double_px",
            "DoublePx",
            "module [run]\nrun = |x| x * 2.0\n",
            "run",
            vec![UdfArrowType::Float64],
            UdfArrowType::Float64,
            NullBehavior::NullPropagating,
            UdfVolatility::Immutable,
            UdfEnginePreference::Eval,
            EvalBudget::data_udf_default(),
            engine,
        )
        .expect("compile udf")
        .with_observer(obs.clone());

        let ctx = SessionContext::new();
        ctx.register_udf(ScalarUDF::from(udf));

        // 1. Mask == 0 -> zero probes emitted!
        let _ = ctx.sql("SELECT roc_double_px(21.0)").await.unwrap().collect().await.unwrap();
        assert!(obs.events.lock().unwrap().is_empty());

        // 2. Enable PROBE_UDF_BATCH -> emits roc_udf::batch_eval with backend & num_rows!
        obs.mask.store(PROBE_UDF_BATCH, Ordering::Relaxed);
        let batches = ctx
            .sql("SELECT roc_double_px(21.0) AS v")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let val = batches[0]
            .column(0)
            .as_primitive::<arrow_array::types::Float64Type>()
            .value(0);
        assert!((val - 42.0).abs() < 1e-6);

        let captured = obs.events.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].provider, "roc_udf");
        assert_eq!(captured[0].probe, "batch_eval");
        assert_eq!(captured[0].name, "roc_double_px");
        assert_eq!(captured[0].attributes.get("backend").map(String::as_str), Some("eval"));
        assert_eq!(captured[0].attributes.get("num_rows").map(String::as_str), Some("1"));
    }
}
