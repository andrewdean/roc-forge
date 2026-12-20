//! Live Apache DataFusion 56 execution engine for `roc-forge-sql` plans, dbt-free Model DAGs,
//! zero-copy `step.*` Arrow `MemTable` bindings, and 4-case Bitemporal Arrow writes.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use arrow_array::cast::AsArray;
use arrow_array::{Array, ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use datafusion::datasource::MemTable;
use datafusion::prelude::SessionContext;
use roc_forge_sql::{
    BitemporalRow, BitemporalSchema, BitemporalSplitOutcome, CompiledSqlPlan,
    IncomingBitemporalAssertion, ModelId, SqlCompileContext, SqlDialect, SqlQuerySpec,
    SqlUnitTestOutcome, SqlUnitTestSpec, ValidatedModelDag, apply_bitemporal_writes,
    compile_bitemporal_invariants_sql, compile_sql_query, compile_unit_test_sql,
    diff_expected_rows,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::types::RocUdfError;

/// Execution summary + Arrow output returned by [`execute_sql_plan`].
#[derive(Debug, Clone)]
pub struct SqlExecutionOutput {
    pub compiled_plan: CompiledSqlPlan,
    pub batches: Vec<RecordBatch>,
    pub row_count: u64,
    pub column_names: Vec<String>,
    pub duration_ms: u64,
    /// Optional bounded JSON preview (strictly capped by `max_collect_json_rows`).
    pub rows_json: Vec<JsonValue>,
}

/// Summary of executing an entire [`ValidatedModelDag`] wave-by-wave inside DataFusion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDagExecutionReport {
    pub dag_name: String,
    pub dag_sha256: String,
    pub waves_executed: usize,
    pub model_row_counts: BTreeMap<String, u64>,
    pub model_ast_hashes: BTreeMap<String, String>,
    pub total_duration_ms: u64,
}

/// Executes a [`SqlQuerySpec`] inside a DataFusion 56 [`SessionContext`], binding any upstream
/// `step.<node_id>` Arrow batches as zero-copy `MemTable`s and executing with all registered
/// `roc_*` scalar/monoidal/window/table UDFs.
pub async fn execute_sql_plan(
    ctx: &SessionContext,
    spec: &SqlQuerySpec,
    compile_ctx: &SqlCompileContext,
    step_tables: &BTreeMap<String, Vec<RecordBatch>>,
    max_collect_json_rows: usize,
) -> Result<SqlExecutionOutput, RocUdfError> {
    let started = Instant::now();

    let mut eff_ctx = compile_ctx.clone();
    eff_ctx.dialect = SqlDialect::DataFusion;

    // Register upstream `step.*` Arrow batches as zero-copy MemTables
    for (step_id, batches) in step_tables {
        let Some(first) = batches.first() else {
            continue;
        };
        let table_name = format!("__step_{step_id}");
        eff_ctx
            .step_targets
            .insert(step_id.clone(), table_name.clone());
        let mem = MemTable::try_new(first.schema(), vec![batches.clone()])
            .map_err(|e| RocUdfError::Execution(format!("MemTable `{table_name}` error: {e}")))?;
        let _ = ctx.deregister_table(&table_name);
        ctx.register_table(&table_name, Arc::new(mem))
            .map_err(|e| RocUdfError::Execution(format!("register `{table_name}` error: {e}")))?;
    }

    let compiled_plan = compile_sql_query(spec, &eff_ctx)
        .map_err(|e| RocUdfError::Execution(format!("SQL compile failed: {e}")))?;

    let df = ctx
        .sql(&compiled_plan.rendered_sql)
        .await
        .map_err(|e| RocUdfError::Execution(format!("DataFusion plan error: {e}")))?;
    let batches = df
        .collect()
        .await
        .map_err(|e| RocUdfError::Execution(format!("DataFusion collect error: {e}")))?;

    let row_count: u64 = batches.iter().map(|b| b.num_rows() as u64).sum();
    let column_names = batches
        .first()
        .map(|b| {
            b.schema()
                .fields()
                .iter()
                .map(|f| f.name().clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let rows_json = batches_to_bounded_json(&batches, max_collect_json_rows);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);

    Ok(SqlExecutionOutput {
        compiled_plan,
        batches,
        row_count,
        column_names,
        duration_ms,
        rows_json,
    })
}

/// Executes all materialized waves of a [`ValidatedModelDag`] inside DataFusion, registering each
/// materialized model's resulting Arrow batches in `SessionContext` for downstream `ref.*` queries.
pub async fn execute_model_dag_in_datafusion(
    ctx: &SessionContext,
    dag: &ValidatedModelDag,
) -> Result<(ModelDagExecutionReport, BTreeMap<ModelId, Vec<RecordBatch>>), RocUdfError> {
    let started = Instant::now();
    let mut outputs: BTreeMap<ModelId, Vec<RecordBatch>> = BTreeMap::new();
    let mut row_counts = BTreeMap::new();
    let mut ast_hashes = BTreeMap::new();

    for wave in &dag.execution_waves {
        for model_id in wave {
            let plan = dag.compiled_plans.get(model_id).ok_or_else(|| {
                RocUdfError::Execution(format!("missing compiled plan for model `{model_id}`"))
            })?;
            let df = ctx
                .sql(&plan.rendered_sql)
                .await
                .map_err(|e| RocUdfError::Execution(format!("model `{model_id}` plan error: {e}")))?;
            let batches = df.collect().await.map_err(|e| {
                RocUdfError::Execution(format!("model `{model_id}` collect error: {e}"))
            })?;
            let cnt: u64 = batches.iter().map(|b| b.num_rows() as u64).sum();

            // Register materialized result under its target table name AND short model_id
            if let Some(first) = batches.first() {
                let mem = MemTable::try_new(first.schema(), vec![batches.clone()]).map_err(|e| {
                    RocUdfError::Execution(format!("register model `{model_id}` MemTable: {e}"))
                })?;
                let _ = ctx.deregister_table(model_id.as_str());
                ctx.register_table(model_id.as_str(), Arc::new(mem))
                    .map_err(|e| {
                        RocUdfError::Execution(format!("register model `{model_id}`: {e}"))
                    })?;
            }

            row_counts.insert(model_id.as_str().to_owned(), cnt);
            ast_hashes.insert(model_id.as_str().to_owned(), plan.ast_sha256.clone());
            outputs.insert(model_id.clone(), batches);
        }
    }

    let report = ModelDagExecutionReport {
        dag_name: dag.name.clone(),
        dag_sha256: dag.dag_sha256.clone(),
        waves_executed: dag.execution_waves.len(),
        model_row_counts: row_counts,
        model_ast_hashes: ast_hashes,
        total_duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(0),
    };
    Ok((report, outputs))
}

/// Converts a slice of [`BitemporalRow`] into an Arrow [`RecordBatch`] registered inside DataFusion
/// (with business keys, temporal interval columns, `is_deleted`, `payload_hash`, `tx_id`, and
/// typed numeric/string payload columns), then runs [`compile_bitemporal_invariants_sql`] in
/// DataFusion to verify zero active valid-time overlaps!
pub async fn register_and_verify_bitemporal_table(
    ctx: &SessionContext,
    table_name: &str,
    schema_meta: &BitemporalSchema,
    rows: &[BitemporalRow],
    numeric_payload_cols: &[&str],
    string_payload_cols: &[&str],
) -> Result<RecordBatch, RocUdfError> {
    let mut fields: Vec<Field> = schema_meta
        .business_key
        .iter()
        .map(|k| Field::new(k.as_str(), DataType::Utf8, false))
        .collect();
    fields.push(Field::new(
        schema_meta.valid_from_col.as_str(),
        DataType::Utf8,
        false,
    ));
    fields.push(Field::new(
        schema_meta.valid_to_col.as_str(),
        DataType::Utf8,
        false,
    ));
    fields.push(Field::new(
        schema_meta.system_from_col.as_str(),
        DataType::Utf8,
        false,
    ));
    fields.push(Field::new(
        schema_meta.system_to_col.as_str(),
        DataType::Utf8,
        false,
    ));
    if let Some(del) = &schema_meta.is_deleted_col {
        fields.push(Field::new(del.as_str(), DataType::Boolean, false));
    }
    if let Some(ph) = &schema_meta.payload_hash_col {
        fields.push(Field::new(ph.as_str(), DataType::Utf8, false));
    }
    if let Some(tx) = &schema_meta.tx_id_col {
        fields.push(Field::new(tx.as_str(), DataType::Utf8, false));
    }
    for &c in numeric_payload_cols {
        fields.push(Field::new(c, DataType::Float64, true));
    }
    for &c in string_payload_cols {
        fields.push(Field::new(c, DataType::Utf8, true));
    }

    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(fields.len());
    for (k_idx, _) in schema_meta.business_key.iter().enumerate() {
        let vals: Vec<&str> = rows
            .iter()
            .map(|r| r.business_key.get(k_idx).map_or("", String::as_str))
            .collect();
        arrays.push(Arc::new(StringArray::from(vals)));
    }
    arrays.push(Arc::new(StringArray::from(
        rows.iter().map(|r| r.valid_from.as_str()).collect::<Vec<_>>(),
    )));
    arrays.push(Arc::new(StringArray::from(
        rows.iter().map(|r| r.valid_to.as_str()).collect::<Vec<_>>(),
    )));
    arrays.push(Arc::new(StringArray::from(
        rows.iter().map(|r| r.system_from.as_str()).collect::<Vec<_>>(),
    )));
    arrays.push(Arc::new(StringArray::from(
        rows.iter().map(|r| r.system_to.as_str()).collect::<Vec<_>>(),
    )));
    if schema_meta.is_deleted_col.is_some() {
        arrays.push(Arc::new(BooleanArray::from(
            rows.iter().map(|r| r.is_deleted).collect::<Vec<_>>(),
        )));
    }
    if schema_meta.payload_hash_col.is_some() {
        arrays.push(Arc::new(StringArray::from(
            rows.iter().map(|r| r.payload_hash.as_str()).collect::<Vec<_>>(),
        )));
    }
    if schema_meta.tx_id_col.is_some() {
        arrays.push(Arc::new(StringArray::from(
            rows.iter().map(|r| r.tx_id.as_str()).collect::<Vec<_>>(),
        )));
    }
    for &c in numeric_payload_cols {
        let vals: Vec<Option<f64>> = rows
            .iter()
            .map(|r| r.payload.get(c).and_then(JsonValue::as_f64))
            .collect();
        arrays.push(Arc::new(Float64Array::from(vals)));
    }
    for &c in string_payload_cols {
        let vals: Vec<Option<&str>> = rows
            .iter()
            .map(|r| r.payload.get(c).and_then(JsonValue::as_str))
            .collect();
        arrays.push(Arc::new(StringArray::from(vals)));
    }

    let arrow_schema = Arc::new(Schema::new(fields));
    let batch = RecordBatch::try_new(Arc::clone(&arrow_schema), arrays)
        .map_err(|e| RocUdfError::Execution(format!("bitemporal RecordBatch error: {e}")))?;
    let mem = MemTable::try_new(arrow_schema, vec![vec![batch.clone()]])
        .map_err(|e| RocUdfError::Execution(format!("bitemporal MemTable error: {e}")))?;
    let _ = ctx.deregister_table(table_name);
    ctx.register_table(table_name, Arc::new(mem))
        .map_err(|e| RocUdfError::Execution(format!("register `{table_name}` error: {e}")))?;

    // Verify bitemporal invariants inside DataFusion (zero overlaps, valid bounds)
    // Note: since our canonical ISO timestamps are UTF-8 strings here, compare directly as strings
    let inv_sql = compile_bitemporal_invariants_sql(table_name, schema_meta, SqlDialect::DataFusion)
        .replace("TIMESTAMP '", "'");
    let inv_batches = ctx
        .sql(&inv_sql)
        .await
        .map_err(|e| RocUdfError::Execution(format!("bitemporal invariants plan error: {e}")))?
        .collect()
        .await
        .map_err(|e| RocUdfError::Execution(format!("bitemporal invariants collect error: {e}")))?;
    if let Some(b) = inv_batches.first()
        && b.num_rows() > 0
    {
        let bad_v = extract_i64_cell(b, 1);
        let bad_s = extract_i64_cell(b, 2);
        let overlaps = extract_i64_cell(b, 3);
        if bad_v > 0 || bad_s > 0 || overlaps > 0 {
            return Err(RocUdfError::Execution(format!(
                "bitemporal invariant breach on `{table_name}`: bad_valid={bad_v}, bad_system={bad_s}, overlaps={overlaps}"
            )));
        }
    }

    Ok(batch)
}

/// Applies bitemporal writes (4-case interval splitting + `payload_hash` no-op dedup) AND
/// registers + verifies the resulting Arrow table inside DataFusion in one atomic helper.
#[allow(clippy::too_many_arguments)]
pub async fn apply_and_register_bitemporal_writes(
    ctx: &SessionContext,
    table_name: &str,
    schema_meta: &BitemporalSchema,
    existing: &[BitemporalRow],
    incoming: &[IncomingBitemporalAssertion],
    tx_time: &str,
    tx_id: &str,
    numeric_payload_cols: &[&str],
    string_payload_cols: &[&str],
) -> Result<(BitemporalSplitOutcome, RecordBatch), RocUdfError> {
    let outcome = apply_bitemporal_writes(
        existing,
        incoming,
        tx_time,
        tx_id,
        schema_meta.dedup_unchanged_payload,
    )
    .map_err(|e| RocUdfError::Execution(e.to_string()))?;
    let batch = register_and_verify_bitemporal_table(
        ctx,
        table_name,
        schema_meta,
        &outcome.resulting_rows,
        numeric_payload_cols,
        string_payload_cols,
    )
    .await?;
    Ok((outcome, batch))
}

fn extract_i64_cell(batch: &RecordBatch, col_idx: usize) -> i64 {
    let col = batch.column(col_idx);
    if let Some(a) = col.as_primitive_opt::<arrow_array::types::Int64Type>() {
        return a.value(0);
    }
    if let Some(a) = col.as_primitive_opt::<arrow_array::types::UInt64Type>() {
        return i64::try_from(a.value(0)).unwrap_or(i64::MAX);
    }
    0
}

/// Safely converts up to `max_rows` Arrow rows into JSON objects for bounded Roc inspection.
#[must_use]
pub fn batches_to_bounded_json(batches: &[RecordBatch], max_rows: usize) -> Vec<JsonValue> {
    let mut out = Vec::new();
    for batch in batches {
        let schema = batch.schema();
        for row_idx in 0..batch.num_rows() {
            if out.len() >= max_rows {
                return out;
            }
            let mut obj = JsonMap::with_capacity(batch.num_columns());
            for (col_idx, field) in schema.fields().iter().enumerate() {
                let col = batch.column(col_idx);
                let val = if col.is_null(row_idx) {
                    JsonValue::Null
                } else if let Some(a) = col.as_any().downcast_ref::<Float64Array>() {
                    serde_json::Number::from_f64(a.value(row_idx))
                        .map_or(JsonValue::Null, JsonValue::Number)
                } else if let Some(a) = col.as_any().downcast_ref::<Int64Array>() {
                    JsonValue::Number(a.value(row_idx).into())
                } else if let Some(a) = col.as_any().downcast_ref::<BooleanArray>() {
                    JsonValue::Bool(a.value(row_idx))
                } else if let Some(a) = col.as_any().downcast_ref::<StringArray>() {
                    JsonValue::String(a.value(row_idx).to_owned())
                } else {
                    JsonValue::String(
                        datafusion::arrow::util::display::array_value_to_string(col, row_idx)
                            .unwrap_or_default(),
                    )
                };
                obj.insert(field.name().clone(), val);
            }
            out.push(JsonValue::Object(obj));
        }
    }
    out
}

/// Executes a declarative [`SqlUnitTestSpec`] LIVE in an isolated in-process DataFusion 56
/// [`SessionContext`] using its inline mock `WITH` fixtures, then diffs actual Arrow output rows
/// against `spec.expected_rows`!
pub async fn run_sql_unit_test_in_datafusion(
    spec: &SqlUnitTestSpec,
) -> Result<SqlUnitTestOutcome, RocUdfError> {
    let compiled =
        compile_unit_test_sql(spec).map_err(|e| RocUdfError::Execution(e.to_string()))?;
    let ctx = SessionContext::new();
    let df = ctx
        .sql(&compiled.rendered_sql)
        .await
        .map_err(|e| RocUdfError::Execution(format!("unit test SQL plan error: {e}")))?;
    let batches = df
        .collect()
        .await
        .map_err(|e| RocUdfError::Execution(format!("unit test SQL exec error: {e}")))?;

    let json_rows = batches_to_bounded_json(&batches, 10_000);
    let actual_rows: Vec<BTreeMap<String, JsonValue>> = json_rows
        .into_iter()
        .filter_map(|v| match v {
            JsonValue::Object(map) => Some(map.into_iter().collect()),
            _ => None,
        })
        .collect();
    let mismatches = diff_expected_rows(
        &spec.expected_rows,
        &actual_rows,
        spec.order_sensitive,
        spec.float_tolerance,
    );
    Ok(SqlUnitTestOutcome {
        test_name: spec.name.clone(),
        model_id: spec.model.id.as_str().to_owned(),
        passed: mismatches.is_empty(),
        rendered_sql: compiled.rendered_sql,
        expected_row_count: spec.expected_rows.len(),
        actual_row_count: actual_rows.len(),
        actual_rows,
        mismatches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NullBehavior, RocUdfSpec, UdfArrowType, UdfEnginePreference, UdfKind, UdfVolatility,
        register_roc_udf,
    };
    use roc_forge_script::EvalBudget;
    use roc_forge_sql::{
        Ident, Materialization, ModelDef, SqlParam, ValidTimeSpec, compile_diff_belief_sql,
        compute_payload_hash,
    };
    use roc_forge_wasm::WasmScriptEngine;
    use serde_json::json;

    #[tokio::test]
    async fn datafusion_executes_model_dag_step_memtable_roc_udf_and_bitemporal_diff() {
        let ctx = SessionContext::new();

        // 1. Register a pure-Roc scalar UDF `roc_haircut`
        let udf_spec = RocUdfSpec {
            sql_name: "roc_haircut".to_owned(),
            module_name: "Haircut".to_owned(),
            source: "module [apply]\napply = |x| x * 0.95\n".to_owned(),
            kind: UdfKind::Scalar {
                entry_fn: "apply".to_owned(),
                params: vec![UdfArrowType::Float64],
                return_type: UdfArrowType::Float64,
                null_behavior: NullBehavior::NullPropagating,
                volatility: UdfVolatility::Immutable,
            },
            engine_preference: UdfEnginePreference::Eval,
            budget: EvalBudget::data_udf_default(),
        };
        register_roc_udf(&ctx, &udf_spec, Arc::new(WasmScriptEngine::new().expect("wasm")))
            .expect("register udf");

        // 2. Register source `raw_trades` Arrow table
        let trades_schema = Arc::new(Schema::new(vec![
            Field::new("desk", DataType::Utf8, false),
            Field::new("notional", DataType::Float64, false),
        ]));
        let trades_batch = RecordBatch::try_new(
            Arc::clone(&trades_schema),
            vec![
                Arc::new(StringArray::from(vec!["US_EQ", "US_EQ", "EMEA_CREDIT"])),
                Arc::new(Float64Array::from(vec![100_000.0, 200_000.0, 500_000.0])),
            ],
        )
        .expect("batch");
        ctx.register_table(
            "raw_trades",
            Arc::new(MemTable::try_new(trades_schema, vec![vec![trades_batch]]).unwrap()),
        )
        .expect("register");

        // 3. Compile & execute a 2-model DAG (Ephemeral CTE + Materialized Gold with `roc_haircut`)
        let stg = ModelDef::new(
            "stg_trades",
            SqlQuerySpec::new("SELECT desk, notional FROM src.dxp.raw_trades WHERE notional >= :min_n")
                .bind("min_n", SqlParam::F64(50_000.0))
                .unwrap(),
            Materialization::Ephemeral,
        )
        .unwrap();
        let gold = ModelDef::new(
            "fct_desk_net",
            SqlQuerySpec::new(
                "SELECT desk, SUM(roc_haircut(notional)) AS net_usd FROM ref.stg_trades GROUP BY desk ORDER BY desk",
            ),
            Materialization::Table {
                target: "fct_desk_net".to_owned(),
            },
        )
        .unwrap();

        let mut compile_ctx = SqlCompileContext::default();
        compile_ctx
            .source_targets
            .insert("src.dxp.raw_trades".to_owned(), "raw_trades".to_owned());
        let dag = ValidatedModelDag::compile("gold_dag", vec![gold, stg], &compile_ctx)
            .expect("compile dag");
        let (report, outputs) = execute_model_dag_in_datafusion(&ctx, &dag)
            .await
            .expect("exec dag");
        assert_eq!(report.waves_executed, 1);
        assert_eq!(report.model_row_counts["fct_desk_net"], 2);

        // 4. Feed materialized output as `step.desk_net` into a downstream parameterized SQL query!
        let mut step_tables = BTreeMap::new();
        step_tables.insert(
            "desk_net".to_owned(),
            outputs[&roc_forge_sql::ModelId::parse("fct_desk_net").unwrap()].clone(),
        );
        let q_step = SqlQuerySpec::new(
            "SELECT desk, net_usd FROM step.desk_net WHERE desk IN (:desks)",
        )
        .bind("desks", SqlParam::StrList(vec!["US_EQ".to_owned()]))
        .unwrap();
        let step_out = execute_sql_plan(&ctx, &q_step, &SqlCompileContext::default(), &step_tables, 10)
            .await
            .expect("step sql");
        assert_eq!(step_out.row_count, 1);
        assert!((step_out.rows_json[0]["net_usd"].as_f64().unwrap() - 285_000.0).abs() < 1e-6);

        // 5. Bitemporal 4-case interior split + DataFusion invariants check + Belief Diff!
        let bt_schema = BitemporalSchema::canonical(vec![Ident::parse("cusip").unwrap()]).unwrap();
        let p_old = BTreeMap::from([("nav".to_owned(), json!(1_000_000.0))]);
        let p_new = BTreeMap::from([("nav".to_owned(), json!(1_080_000.0))]);
        let initial = vec![BitemporalRow {
            business_key: vec!["037833100".to_owned()],
            valid_from: "2026-01-01T00:00:00Z".to_owned(),
            valid_to: "2026-12-31T00:00:00Z".to_owned(),
            system_from: "2026-01-02T00:00:00Z".to_owned(),
            system_to: roc_forge_sql::BITEMPORAL_INFINITY_TS.to_owned(),
            is_deleted: false,
            payload_hash: compute_payload_hash(&p_old, false),
            tx_id: "tx-1".to_owned(),
            payload: p_old,
        }];
        let incoming = vec![IncomingBitemporalAssertion {
            business_key: vec!["037833100".to_owned()],
            valid_from: "2026-07-01T00:00:00Z".to_owned(),
            valid_to: "2026-10-01T00:00:00Z".to_owned(),
            is_deleted: false,
            payload: p_new,
        }];
        let (split_out, _batch) = apply_and_register_bitemporal_writes(
            &ctx,
            "positions_bt",
            &bt_schema,
            &initial,
            &incoming,
            "2026-11-12T15:00:00Z",
            "tx-restate-q3",
            &["nav"],
            &[],
        )
        .await
        .expect("bitemporal split + invariants");
        assert_eq!(split_out.inserted_count, 3);

        // Query belief diff between Oct 5 (pre-restatement) and Dec 1 (post-restatement) in DataFusion!
        let diff_sql = compile_diff_belief_sql(
            "positions_bt",
            &bt_schema,
            &ValidTimeSpec::AsOf {
                timestamp: "2026-09-30T00:00:00Z".to_owned(),
            },
            "2026-10-05T00:00:00Z",
            "2026-12-01T00:00:00Z",
            &[Ident::parse("nav").unwrap()],
            SqlDialect::DataFusion,
        )
        .unwrap()
        .replace("TIMESTAMP '", "'");
        let diff_batches = ctx.sql(&diff_sql).await.unwrap().collect().await.unwrap();
        let diff_json = batches_to_bounded_json(&diff_batches, 10);
        assert_eq!(diff_json.len(), 1);
        assert_eq!(diff_json[0]["diff_kind"], "restated");
        assert!((diff_json[0]["old_nav"].as_f64().unwrap() - 1_000_000.0).abs() < 1e-6);
        assert!((diff_json[0]["new_nav"].as_f64().unwrap() - 1_080_000.0).abs() < 1e-6);
    }
}
