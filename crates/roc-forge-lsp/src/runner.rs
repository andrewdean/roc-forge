#![forbid(unsafe_code)]
//! Native `DataFusion` 56, Direct-WASM/WASI-P2 UDF parity, SQL execution, and local Flow runner
//! powering the `rocForge/*` custom LSP RPC methods.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use datafusion::prelude::{CsvReadOptions, ParquetReadOptions, SessionContext};
use roc_forge_datafusion::{
    NullBehavior, RocUdfSpec, UdfArrowType, UdfEnginePreference, UdfKind, UdfVolatility,
    register_roc_udf, run_sql_unit_test_in_datafusion,
};
use roc_forge_eval::{
    CapabilityProfile, EvalBudget, Evaluator, HostRegistry, ScriptContext, ScriptPipeline,
    ScriptValue, register_global_sql_unit_test_executor,
};
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_sql::{SqlCompileContext, SqlDialect, SqlQuerySpec};
use roc_forge_wasm::WasmScriptEngine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Ensures the global `DataFusion` 56 `Model.unit_test` executor is registered once.
pub fn ensure_datafusion_unit_test_hook() {
    register_global_sql_unit_test_executor(Arc::new(|spec| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build tokio runtime: {e}"))?;
        rt.block_on(run_sql_unit_test_in_datafusion(spec))
            .map_err(|e| e.to_string())
    }));
}

/// Single test case outcome returned by `rocForge/runTests`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdeTestCaseResult {
    pub index: usize,
    pub label: String,
    pub passed: bool,
    pub detail: String,
    pub elapsed_us: u64,
}

/// Aggregate response returned by `rocForge/runTests`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdeTestRunReport {
    pub uri: String,
    pub passed: usize,
    pub failed: usize,
    pub cases: Vec<IdeTestCaseResult>,
    pub compile_error: Option<String>,
}

/// Executes all `expect` blocks (including live `DataFusion` 56 `Model.unit_test`s) in `source`.
#[must_use]
pub fn run_document_tests(uri: &str, source: &str) -> IdeTestRunReport {
    ensure_datafusion_unit_test_hook();
    let module_name = uri
        .rsplit('/')
        .next()
        .unwrap_or("Test")
        .trim_end_matches(".roc");

    let pipeline = match ScriptPipeline::from_source(module_name, source)
        .verify(&ProjectConfig::default(), Int64Mode::Number)
        .and_then(|p| p.authorize(CapabilityProfile::Unrestricted))
    {
        Ok(p) => p,
        Err(e) => {
            return IdeTestRunReport {
                uri: uri.to_owned(),
                passed: 0,
                failed: 1,
                cases: Vec::new(),
                compile_error: Some(e.to_string()),
            };
        }
    };

    let host = HostRegistry::default();
    let ctx = ScriptContext::default();
    let mut evaluator = Evaluator::new(&host, &ctx, EvalBudget::default());
    let start = Instant::now();
    match evaluator.run_expects(&pipeline) {
        Ok(report) => {
            let elapsed_each = u64::try_from(start.elapsed().as_micros()).unwrap_or(0)
                / u64::try_from(report.results.len().max(1)).unwrap_or(1);
            let mut cases = Vec::with_capacity(report.results.len());
            let mut passed = 0usize;
            let mut failed = 0usize;
            for (idx, item) in report.results.iter().enumerate() {
                if item.passed {
                    passed += 1;
                } else {
                    failed += 1;
                }
                cases.push(IdeTestCaseResult {
                    index: idx,
                    label: format!("expect #{}", idx + 1),
                    passed: item.passed,
                    detail: item.detail.clone().unwrap_or_default(),
                    elapsed_us: elapsed_each,
                });
            }
            IdeTestRunReport {
                uri: uri.to_owned(),
                passed,
                failed,
                cases,
                compile_error: None,
            }
        }
        Err(e) => IdeTestRunReport {
            uri: uri.to_owned(),
            passed: 0,
            failed: 1,
            cases: Vec::new(),
            compile_error: Some(e.to_string()),
        },
    }
}

/// Request payload for `rocForge/runUdf`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunUdfRequest {
    pub sql_name: String,
    #[serde(default)]
    pub roc_fn: String,
    pub source: String,
    #[serde(default = "default_udf_kind")]
    pub kind: String,
    #[serde(default = "default_engine_mode")]
    pub engine: String,
    #[serde(default)]
    pub sample_sql: Option<String>,
    #[serde(default)]
    pub params: Vec<String>,
    #[serde(default = "default_return_type")]
    pub return_type: String,
}

fn default_udf_kind() -> String {
    "Scalar".to_owned()
}
fn default_engine_mode() -> String {
    "CompareAll".to_owned()
}
fn default_return_type() -> String {
    "Float64".to_owned()
}

/// Per-engine benchmark & parity result returned by `rocForge/runUdf`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UdfEngineRunResult {
    pub engine: String,
    pub ok: bool,
    pub rows_json: Vec<Value>,
    pub elapsed_us: u64,
    pub parity_match: bool,
    pub error: Option<String>,
}

/// Executes a Roc UDF live in `DataFusion` 56 across Eval and/or `DirectWasm` for side-by-side parity & speed!
pub async fn run_udf_in_datafusion(req: &RunUdfRequest) -> Value {
    let parse_ty = |s: &str| match s.to_ascii_lowercase().as_str() {
        "int64" | "i64" => UdfArrowType::Int64,
        "utf8" | "str" | "string" => UdfArrowType::Utf8,
        "boolean" | "bool" => UdfArrowType::Boolean,
        _ => UdfArrowType::Float64,
    };
    let param_tys: Vec<UdfArrowType> = if req.params.is_empty() {
        vec![UdfArrowType::Float64]
    } else {
        req.params.iter().map(|s| parse_ty(s)).collect()
    };
    let ret_ty = parse_ty(&req.return_type);

    let resolved_entry_fn = if req.roc_fn.trim().is_empty() {
        detect_udf_entry_fn(&req.source, &req.sql_name)
    } else {
        req.roc_fn.clone()
    };
    let udf_kind = match req.kind.to_ascii_lowercase().as_str() {
        "monoidalaggregate" | "udaf" => UdfKind::MonoidalAggregate {
            init_fn: "init".to_owned(),
            update_fn: "update".to_owned(),
            merge_fn: "merge".to_owned(),
            evaluate_fn: "evaluate".to_owned(),
            params: param_tys,
            return_type: ret_ty,
        },
        _ => UdfKind::Scalar {
            entry_fn: resolved_entry_fn,
            params: param_tys,
            return_type: ret_ty,
            null_behavior: NullBehavior::NullPropagating,
            volatility: UdfVolatility::Immutable,
        },
    };

    let engines: Vec<(&str, UdfEnginePreference)> = match req.engine.to_ascii_lowercase().as_str() {
        "eval" => vec![("Eval", UdfEnginePreference::Eval)],
        "directwasm" | "wasm" => vec![("DirectWasm", UdfEnginePreference::DirectWasm)],
        _ => vec![
            ("Eval", UdfEnginePreference::Eval),
            ("DirectWasm", UdfEnginePreference::DirectWasm),
        ],
    };

    let sample_sql = req.sample_sql.clone().unwrap_or_else(|| {
        format!("SELECT {}(100.0) AS result", req.sql_name)
    });

    let mut runs: Vec<UdfEngineRunResult> = Vec::new();
    let wasm_engine = match WasmScriptEngine::new() {
        Ok(e) => Arc::new(e),
        Err(err) => {
            return json!({
                "ok": false,
                "error": format!("failed to initialize WasmScriptEngine: {err}"),
                "results": [],
            });
        }
    };

    for (label, pref) in engines {
        let t0 = Instant::now();
        let ctx = SessionContext::new();
        let spec = RocUdfSpec {
            sql_name: req.sql_name.clone(),
            module_name: "ide_udf".to_owned(),
            source: req.source.clone(),
            kind: udf_kind.clone(),
            engine_preference: pref,
            budget: EvalBudget::default(),
        };
        match register_roc_udf(&ctx, &spec, Arc::clone(&wasm_engine)) {
            Ok(_summary) => match execute_sql_to_json_rows(&ctx, &sample_sql).await {
                Ok(rows) => {
                    runs.push(UdfEngineRunResult {
                        engine: label.to_owned(),
                        ok: true,
                        rows_json: rows,
                        elapsed_us: u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                        parity_match: true,
                        error: None,
                    });
                }
                Err(err) => {
                    runs.push(UdfEngineRunResult {
                        engine: label.to_owned(),
                        ok: false,
                        rows_json: Vec::new(),
                        elapsed_us: u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                        parity_match: false,
                        error: Some(err),
                    });
                }
            },
            Err(err) => {
                runs.push(UdfEngineRunResult {
                    engine: label.to_owned(),
                    ok: false,
                    rows_json: Vec::new(),
                    elapsed_us: u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                    parity_match: false,
                    error: Some(err.to_string()),
                });
            }
        }
    }

    // Verify parity across engines when multiple ran.
    if runs.len() >= 2 && runs[0].ok {
        let baseline = runs[0].rows_json.clone();
        for r in &mut runs[1..] {
            r.parity_match = r.ok && r.rows_json == baseline;
        }
    }

    let all_ok = runs.iter().all(|r| r.ok && r.parity_match);
    json!({
        "ok": all_ok,
        "sql": sample_sql,
        "results": runs,
    })
}

/// Executes ad-hoc SQL locally in `DataFusion` 56 (optionally loading local Parquet/CSV tables).
pub async fn execute_local_sql(
    sql: &str,
    parquet_tables: &BTreeMap<String, String>,
    limit: usize,
) -> Value {
    let t0 = Instant::now();
    let ctx = SessionContext::new();
    for (table, path) in parquet_tables {
        let res = if std::path::Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        {
            ctx.register_csv(table, path, CsvReadOptions::default()).await
        } else {
            ctx.register_parquet(table, path, ParquetReadOptions::default())
                .await
        };
        if let Err(err) = res {
            return json!({
                "ok": false,
                "error": format!("failed to register table `{table}` from `{path}`: {err}"),
            });
        }
    }

    let spec = SqlQuerySpec::new(sql);
    let compile_ctx = SqlCompileContext {
        dialect: SqlDialect::DataFusion,
        env: "local".to_owned(),
        ..SqlCompileContext::default()
    };
    let compiled = match roc_forge_sql::compile_sql_query(&spec, &compile_ctx) {
        Ok(p) => p.rendered_sql,
        Err(_) => sql.to_owned(),
    };

    match execute_sql_to_json_rows(&ctx, &compiled).await {
        Ok(mut rows) => {
            let total_rows = rows.len();
            rows.truncate(limit.max(1));
            json!({
                "ok": true,
                "compiled_sql": compiled,
                "row_count": total_rows,
                "elapsed_us": u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                "rows": rows,
            })
        }
        Err(err) => json!({
            "ok": false,
            "compiled_sql": compiled,
            "error": err,
        }),
    }
}

/// Discovered top-level entrypoint signature for Flow / Procedure parameter binding.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntrypointSignature {
    pub name: String,
    pub params: Vec<String>,
    pub param_types: Vec<String>,
    pub default_json: Value,
    pub is_flow_builder: bool,
    pub default_flow_input: Option<Value>,
}

/// Inspects a Roc module's top-level bindings and extracts parameter signatures + structural JSON templates.
#[must_use]
pub fn inspect_entrypoint_params(source: &str) -> Vec<EntrypointSignature> {
    let parsed = roc_forge_syntax::parse_module_lossy(source);
    roc_forge_lsp_core::scope::infer_all_entrypoints(&parsed.module)
        .into_iter()
        .map(|(name, inferred)| {
            let params: Vec<String> = inferred.iter().map(|p| p.name.clone()).collect();
            let param_types: Vec<String> = inferred.iter().map(|p| p.ty_display.clone()).collect();
            let default_json = build_default_params_json(&inferred);
            let (is_flow_builder, flow_input_fields) =
                roc_forge_lsp_core::scope::infer_flow_input_fields(&parsed.module, &name);
            let default_flow_input = if is_flow_builder {
                let map: serde_json::Map<String, Value> = flow_input_fields
                    .iter()
                    .map(|(k, ty)| (k.clone(), default_json_for_type(ty)))
                    .collect();
                Some(Value::Object(map))
            } else {
                None
            };
            EntrypointSignature {
                name,
                params,
                param_types,
                default_json,
                is_flow_builder,
                default_flow_input,
            }
        })
        .collect()
}

fn default_json_for_type(ty: &str) -> Value {
    if ty.starts_with("List") {
        Value::Array(Vec::new())
    } else if ty == "Bool" {
        Value::Bool(false)
    } else if ty == "F64" {
        json!(0.0)
    } else if matches!(ty, "I64" | "U64" | "Num") {
        json!(0)
    } else if ty == "{}" {
        json!({})
    } else {
        Value::String(String::new())
    }
}

fn build_default_params_json(params: &[roc_forge_lsp_core::scope::InferredParam]) -> Value {
    match params {
        [] => Value::Null,
        [single] => {
            if !single.fields.is_empty() {
                let map: serde_json::Map<String, Value> = single
                    .fields
                    .iter()
                    .map(|(k, ty)| (k.clone(), default_json_for_type(ty)))
                    .collect();
                Value::Object(map)
            } else if single.is_list_like {
                Value::Array(Vec::new())
            } else if matches!(single.name.as_str(), "_" | "{}") {
                json!({})
            } else {
                let v = default_json_for_type(&single.ty_display);
                if v == Value::String(String::new()) && single.ty_display == "_" {
                    json!({})
                } else {
                    v
                }
            }
        }
        many => {
            let map: serde_json::Map<String, Value> = many
                .iter()
                .map(|p| {
                    let val = if !p.fields.is_empty() {
                        let inner: serde_json::Map<String, Value> = p
                            .fields
                            .iter()
                            .map(|(k, ty)| (k.clone(), default_json_for_type(ty)))
                            .collect();
                        Value::Object(inner)
                    } else if p.is_list_like {
                        Value::Array(Vec::new())
                    } else {
                        default_json_for_type(&p.ty_display)
                    };
                    (p.name.clone(), val)
                })
                .collect();
            Value::Object(map)
        }
    }
}

fn parse_flow_args(
    source: &str,
    entrypoint: &str,
    raw_params: Option<&Value>,
) -> Result<Vec<ScriptValue>, String> {
    let parsed_val: Option<Value> = match raw_params {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(
                    serde_json::from_str::<Value>(trimmed)
                        .map_err(|e| format!("invalid parameters JSON: {e}"))?,
                )
            }
        }
        Some(other) => Some(other.clone()),
    };

    let sig = inspect_entrypoint_params(source)
        .into_iter()
        .find(|s| s.name == entrypoint);
    let param_names = sig.map(|s| s.params).unwrap_or_default();

    match (param_names.as_slice(), parsed_val) {
        ([], None) => Ok(Vec::new()),
        ([], Some(Value::Array(items))) => Ok(items.iter().map(ScriptValue::from_json).collect()),
        ([only], None) => {
            if matches!(only.as_str(), "args" | "_args" | "argv" | "_argv")
                || matches!(entrypoint, "main" | "main!")
            {
                Ok(vec![ScriptValue::list(Vec::new())])
            } else {
                Ok(vec![ScriptValue::Unit])
            }
        }
        (many, None) => Ok(vec![ScriptValue::Unit; many.len()]),
        (many, Some(Value::Array(items))) if many.len() > 1 => {
            let mut out: Vec<ScriptValue> = items.iter().map(ScriptValue::from_json).collect();
            out.resize(many.len(), ScriptValue::Unit);
            Ok(out)
        }
        (many, Some(Value::Object(map))) if many.len() > 1 => Ok(many
            .iter()
            .map(|name| {
                map.get(name)
                    .map_or(ScriptValue::Unit, ScriptValue::from_json)
            })
            .collect()),
        (_, Some(val)) => Ok(vec![ScriptValue::from_json(&val)]),
    }
}

fn parse_optional_json_value(raw: Option<&Value>, label: &str) -> Result<Option<ScriptValue>, String> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                let parsed = serde_json::from_str::<Value>(trimmed)
                    .map_err(|e| format!("invalid {label} JSON: {e}"))?;
                Ok(Some(ScriptValue::from_json(&parsed)))
            }
        }
        Some(other) => Ok(Some(ScriptValue::from_json(other))),
    }
}

/// Runs a local Roc Flow or Procedure binding with optional JSON parameters and optional
/// `flow_input` (automatically executing `Flow.run` when the entrypoint returns a `Flow` DAG).
#[must_use]
pub fn run_local_flow(
    source: &str,
    entrypoint: &str,
    profile_env: &str,
    principal: &str,
    raw_params: Option<&Value>,
    raw_flow_input: Option<&Value>,
) -> Value {
    ensure_datafusion_unit_test_hook();
    let t0 = Instant::now();
    let args = match parse_flow_args(source, entrypoint, raw_params) {
        Ok(a) => a,
        Err(err) => {
            return json!({
                "ok": false,
                "entrypoint": entrypoint,
                "profile_env": profile_env,
                "principal": principal,
                "elapsed_us": u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                "error": err,
            });
        }
    };
    let flow_input = match parse_optional_json_value(raw_flow_input, "flow_input") {
        Ok(inp) => inp,
        Err(err) => {
            return json!({
                "ok": false,
                "entrypoint": entrypoint,
                "profile_env": profile_env,
                "principal": principal,
                "elapsed_us": u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                "error": err,
            });
        }
    };
    let cli_argv: Vec<String> = args
        .first()
        .and_then(ScriptValue::as_list)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let params_applied: Vec<Value> = args.iter().map(ScriptValue::to_json).collect();
    let flow_input_applied = flow_input.as_ref().map(ScriptValue::to_json);

    let host = HostRegistry::default();
    let ctx = ScriptContext {
        principal_id: principal.to_owned(),
        tenant_id: profile_env.to_owned(),
        argv: cli_argv,
        ..ScriptContext::default()
    };

    match roc_forge_eval::eval_module_flow_or_procedure(
        "ide_flow",
        source,
        entrypoint,
        &args,
        flow_input.as_ref(),
        CapabilityProfile::Unrestricted,
        &host,
        &ctx,
        EvalBudget::default(),
    ) {
        Ok(outcome) => {
            let result_json = outcome.value.to_json();
            let flow_status = result_json
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("");
            let hitl_gate_id = if flow_status == "paused" {
                result_json
                    .get("paused_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
            } else {
                ""
            };
            let ok = flow_status != "failed";
            json!({
                "ok": ok,
                "mode": outcome.mode,
                "entrypoint": entrypoint,
                "profile_env": profile_env,
                "principal": principal,
                "params_applied": params_applied,
                "flow_input_applied": flow_input_applied,
                "mermaid_dag": outcome.mermaid.unwrap_or_default(),
                "hitl_gate_id": hitl_gate_id,
                "elapsed_us": u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
                "steps_consumed": outcome.steps_consumed,
                "result": result_json,
            })
        }
        Err(err) => json!({
            "ok": false,
            "entrypoint": entrypoint,
            "profile_env": profile_env,
            "principal": principal,
            "params_applied": params_applied,
            "flow_input_applied": flow_input_applied,
            "elapsed_us": u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
            "error": err.to_string(),
        }),
    }
}

fn detect_udf_entry_fn(source: &str, sql_name: &str) -> String {
    if let Ok(module) = roc_forge_syntax::parse_module(source) {
        let lambda_names: Vec<&str> = module
            .items
            .iter()
            .filter_map(|item| match &item.node {
                roc_forge_syntax::ast::TopLevelItem::ValueDef { name, value, .. }
                    if matches!(value.node, roc_forge_syntax::ast::Expr::Lambda { .. }) =>
                {
                    Some(name.as_str())
                }
                _ => None,
            })
            .collect();
        if let Some(exact) = lambda_names
            .iter()
            .copied()
            .find(|&name| name == sql_name || sql_name.strip_prefix("roc_") == Some(name))
        {
            return exact.to_owned();
        }
        if let Some(&first) = lambda_names.first() {
            return first.to_owned();
        }
    }
    sql_name
        .strip_prefix("roc_")
        .unwrap_or(sql_name)
        .to_owned()
}

async fn execute_sql_to_json_rows(ctx: &SessionContext, sql: &str) -> Result<Vec<Value>, String> {
    let df = ctx.sql(sql).await.map_err(|e| e.to_string())?;
    let batches = df.collect().await.map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    {
        let mut writer = arrow_json::ArrayWriter::new(&mut buf);
        for batch in &batches {
            writer.write(batch).map_err(|e| e.to_string())?;
        }
        writer.finish().map_err(|e| e.to_string())?;
    }
    if buf.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&buf).map_err(|e| e.to_string())
}
