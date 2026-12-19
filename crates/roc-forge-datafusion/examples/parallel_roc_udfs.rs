//! Runnable Example: Intra-Node Parallel DataFusion 56 Roc UDFs, Pooled Direct WASM,
//! Associative Monoidal UDAFs (with Law Verification), Window UDWFs & Table UDTFs.
//!
//! Run with:
//!   cargo run --manifest-path /Users/andrew/dev/trusted/roc-forge/Cargo.toml \
//!     -p roc-forge-datafusion --example parallel_roc_udfs --release

use std::sync::Arc;
use std::time::Instant;

use arrow_array::cast::AsArray;
use arrow_array::types::{Float64Type, Int64Type};
use arrow_array::{Float64Array, Int64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use datafusion::datasource::MemTable;
use datafusion::execution::context::SessionContext;
use datafusion::logical_expr::AggregateUDF;
use datafusion::prelude::SessionConfig;
use roc_forge_datafusion::{
    NullBehavior, RocMonoidalUdaf, RocUdfSpec, UdfArrowType, UdfEnginePreference, UdfKind,
    UdfVolatility, register_roc_udf,
};
use roc_forge_script::{EvalBudget, ScriptValue};
use roc_forge_wasm::WasmScriptEngine;

const NUM_PARTITIONS: usize = 8;
const ROWS_PER_PARTITION: usize = 10_000; // 80,000 rows across 8 parallel DataFusion partitions!

const RISK_ADJUSTED_SRC: &str = include_str!("roc/RiskAdjusted.roc");
const WEIGHTED_EXCESS_UDAF_SRC: &str = include_str!("roc/WeightedExcess.roc");
const CUM_NOTIONAL_WINDOW_SRC: &str = include_str!("roc/CumNotional.roc");
const RATING_TIERS_UDTF_SRC: &str = include_str!("roc/RatingTiers.roc");

fn build_partitioned_trades_table(partitions: usize, rows_per_part: usize) -> Arc<MemTable> {
    let schema = Arc::new(Schema::new(vec![
        Field::new("desk", DataType::Utf8, false),
        Field::new("trade_seq", DataType::Int64, false),
        Field::new("notional", DataType::Float64, true),
        Field::new("rating_tier", DataType::Int64, false),
        Field::new("spread_bps", DataType::Float64, false),
        Field::new("port_ret", DataType::Float64, false),
        Field::new("bench_ret", DataType::Float64, false),
    ]));
    let desks = ["EMEA_CREDIT", "US_RATES", "APAC_EQ", "GLOBAL_MACRO"];
    let mut part_batches = Vec::with_capacity(partitions);

    for p in 0..partitions {
        let mut desk_col = Vec::with_capacity(rows_per_part);
        let mut seq_col = Vec::with_capacity(rows_per_part);
        let mut not_col = Vec::with_capacity(rows_per_part);
        let mut tier_col = Vec::with_capacity(rows_per_part);
        let mut spread_col = Vec::with_capacity(rows_per_part);
        let mut pret_col = Vec::with_capacity(rows_per_part);
        let mut bret_col = Vec::with_capacity(rows_per_part);

        for r in 0..rows_per_part {
            let gid = p * rows_per_part + r;
            desk_col.push(desks[gid % desks.len()]);
            seq_col.push(i64::try_from(gid).unwrap_or(0));
            // Inject 1% NULL notionals to verify Arrow validity-bitmap propagation
            if gid % 100 == 0 {
                not_col.push(None);
            } else {
                not_col.push(Some(50_000.0 + ((gid % 20) as f64) * 25_000.0));
            }
            let tier = i64::try_from((gid % 4) + 1).unwrap_or(1);
            tier_col.push(tier);
            spread_col.push(15.0 + ((gid % 12) as f64) * 10.0);
            pret_col.push(0.05 + ((gid % 5) as f64) * 0.01);
            bret_col.push(0.04 + ((gid % 3) as f64) * 0.005);
        }

        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(StringArray::from(desk_col)),
                Arc::new(Int64Array::from(seq_col)),
                Arc::new(Float64Array::from(not_col)),
                Arc::new(Int64Array::from(tier_col)),
                Arc::new(Float64Array::from(spread_col)),
                Arc::new(Float64Array::from(pret_col)),
                Arc::new(Float64Array::from(bret_col)),
            ],
        )
        .expect("valid batch");
        part_batches.push(vec![batch]);
    }

    Arc::new(MemTable::try_new(schema, part_batches).expect("memtable"))
}

#[tokio::main]
async fn main() {
    println!("==========================================================================");
    println!("  roc-forge-datafusion: Parallel DataFusion 56 Roc UDF & UDAF Showcase");
    println!("==========================================================================\n");

    let config = SessionConfig::new().with_target_partitions(NUM_PARTITIONS);
    let ctx = SessionContext::new_with_config(config);
    let wasm_engine = Arc::new(WasmScriptEngine::new().expect("wasmtime engine"));

    // Register 8-partition 80,000-row table
    let trades = build_partitioned_trades_table(NUM_PARTITIONS, ROWS_PER_PARTITION);
    ctx.register_table("trades_parallel", trades)
        .expect("register trades_parallel");

    // -------------------------------------------------------------------------
    // 1. Multi-Arg Direct WASM Scalar UDF across 8 Parallel Partitions (Pooled!)
    // -------------------------------------------------------------------------
    let t_compile = Instant::now();
    let scalar_spec = RocUdfSpec {
        sql_name: "roc_risk_adjusted_notional".to_owned(),
        module_name: "RiskAdjusted".to_owned(),
        source: RISK_ADJUSTED_SRC.to_owned(),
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
        budget: EvalBudget {
            max_steps: 50_000_000,
            ..EvalBudget::data_udf_default()
        },
    };
    let handle = register_roc_udf(&ctx, &scalar_spec, Arc::clone(&wasm_engine))
        .expect("register multi-arg direct wasm udf");
    let compile_us = t_compile.elapsed().as_micros();

    let total_rows = NUM_PARTITIONS * ROWS_PER_PARTITION;
    println!(
        "[1] Multi-Arg DirectWasm Scalar UDF (`{}`)\n    engine={} · compile_time={} µs · sha256={}",
        handle.sql_name,
        handle.engine_label,
        compile_us,
        &handle.wasm_sha256.as_deref().unwrap_or("none")[..12]
    );

    let t_run = Instant::now();
    let batches = ctx
        .sql(
            "SELECT desk,
                    COUNT(*) AS rows,
                    COUNT(roc_risk_adjusted_notional(notional, rating_tier, spread_bps)) AS non_null_rows,
                    SUM(roc_risk_adjusted_notional(notional, rating_tier, spread_bps)) AS total_adj_notional
             FROM trades_parallel
             GROUP BY desk
             ORDER BY desk",
        )
        .await
        .expect("plan")
        .collect()
        .await
        .expect("collect");
    let elapsed = t_run.elapsed();
    let rows_per_sec = (total_rows as f64) / elapsed.as_secs_f64().max(1e-6);

    println!(
        "    Scanned {total_rows} rows across {NUM_PARTITIONS} parallel DataFusion partitions in {:.2} ms ({:.0} rows/sec)",
        elapsed.as_secs_f64() * 1000.0,
        rows_per_sec
    );
    println!(
        "    Warm WasmInstancePool instances retained after parallel fan-out: {}",
        wasm_engine.instance_pool().idle_instances()
    );
    for b in &batches {
        let desks = b.column(0).as_string::<i32>();
        let cnts = b.column(1).as_primitive::<Int64Type>();
        let nn = b.column(2).as_primitive::<Int64Type>();
        let totals = b.column(3).as_primitive::<Float64Type>();
        for i in 0..b.num_rows() {
            println!(
                "      desk={:<14} rows={:<6} non_null={:<6} risk_adj_notional=${:.2}",
                desks.value(i),
                cnts.value(i),
                nn.value(i),
                totals.value(i)
            );
        }
    }

    // -------------------------------------------------------------------------
    // 2. Associative Monoidal UDAF + Automatic Monoid Law Verification
    // -------------------------------------------------------------------------
    println!("\n[2] Associative Monoidal UDAF (`roc_weighted_excess_return`) + Law Oracle");
    let udaf = RocMonoidalUdaf::compile(
        "roc_weighted_excess_return",
        "WeightedExcess",
        WEIGHTED_EXCESS_UDAF_SRC,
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
        EvalBudget {
            max_steps: 50_000_000,
            ..EvalBudget::data_udf_default()
        },
    )
    .expect("compile udaf");

    let law_report = udaf
        .verify_monoid_laws(
            &[
                vec![ScriptValue::F64(0.08), ScriptValue::F64(0.05), ScriptValue::F64(100_000.0)],
                vec![ScriptValue::F64(0.11), ScriptValue::F64(0.06), ScriptValue::F64(250_000.0)],
                vec![ScriptValue::F64(0.06), ScriptValue::F64(0.055), ScriptValue::F64(150_000.0)],
                vec![ScriptValue::F64(0.09), ScriptValue::F64(0.045), ScriptValue::F64(500_000.0)],
            ],
            1e-9,
        )
        .expect("monoid laws passed");
    println!(
        "    Monoid law verification: identity_ok={} · split_merge_ok={} · single_pass={} == split_merged={}",
        law_report.identity_law_passed,
        law_report.split_merge_passed,
        law_report.single_pass_result,
        law_report.split_merged_result
    );

    // Register a compact 4-partition table for quick UDAF + Window + UDTF demo
    let small_trades = build_partitioned_trades_table(4, 250);
    ctx.register_table("trades_sample", small_trades)
        .expect("register trades_sample");
    ctx.register_udaf(AggregateUDF::from(udaf));

    let udaf_batches = ctx
        .sql(
            "SELECT desk, roc_weighted_excess_return(port_ret, bench_ret, notional) AS alpha
             FROM trades_sample
             GROUP BY desk
             ORDER BY desk",
        )
        .await
        .expect("udaf sql")
        .collect()
        .await
        .expect("udaf collect");
    for b in &udaf_batches {
        let desks = b.column(0).as_string::<i32>();
        let alphas = b.column(1).as_primitive::<Float64Type>();
        for i in 0..b.num_rows() {
            println!(
                "      desk={:<14} weighted_excess_return={:+.4}%",
                desks.value(i),
                alphas.value(i) * 100.0
            );
        }
    }

    // -------------------------------------------------------------------------
    // 3. Window UDWF + Table Function (UDTF) JOIN
    // -------------------------------------------------------------------------
    println!("\n[3] Partition-Parallel Window UDWF (`roc_cum_notional`) + Table UDTF (`roc_rating_tiers`)");
    register_roc_udf(
        &ctx,
        &RocUdfSpec {
            sql_name: "roc_cum_notional".to_owned(),
            module_name: "CumNotional".to_owned(),
            source: CUM_NOTIONAL_WINDOW_SRC.to_owned(),
            kind: UdfKind::Window {
                eval_partition_fn: "eval_partition".to_owned(),
                params: vec![UdfArrowType::Float64],
                return_type: UdfArrowType::Float64,
            },
            engine_preference: UdfEnginePreference::Eval,
            budget: EvalBudget::data_udf_default(),
        },
        Arc::clone(&wasm_engine),
    )
    .expect("register window");

    register_roc_udf(
        &ctx,
        &RocUdfSpec {
            sql_name: "roc_rating_tiers".to_owned(),
            module_name: "RatingTiers".to_owned(),
            source: RATING_TIERS_UDTF_SRC.to_owned(),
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
        },
        wasm_engine,
    )
    .expect("register udtf");

    let win_batches = ctx
        .sql(
            "SELECT t.desk, r.rating_label, t.notional,
                    roc_cum_notional(t.notional) OVER (PARTITION BY t.desk ORDER BY t.trade_seq) AS running_total
             FROM trades_sample t
             JOIN roc_rating_tiers(4) r ON t.rating_tier = r.tier_id
             WHERE t.desk = 'EMEA_CREDIT' AND t.notional IS NOT NULL
             ORDER BY t.trade_seq
             LIMIT 5",
        )
        .await
        .expect("window+udtf sql")
        .collect()
        .await
        .expect("window+udtf collect");

    for b in &win_batches {
        let desks = b.column(0).as_string::<i32>();
        let labels = b.column(1).as_string::<i32>();
        let nots = b.column(2).as_primitive::<Float64Type>();
        let run = b.column(3).as_primitive::<Float64Type>();
        for i in 0..b.num_rows() {
            println!(
                "      desk={} rating={:<3} notional=${:<10.2} running_total=${:.2}",
                desks.value(i),
                labels.value(i),
                nots.value(i),
                run.value(i)
            );
        }
    }

    println!("\nAll parallel Roc DataFusion UDF/UDAF/UDWF/UDTF examples completed cleanly!");
}
