//! Pure Roc 0.1.0 built-in modules for Jinja-free typed SQL (`Sql.*`), algebraic relational
//! combinators (`Rel.*`), first-class Bitemporality (`Temporal.*`), dbt-free Model DAGs (`Model.*`),
//! and single-pass fused SQL DQ checks (`DqSql.*`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use roc_forge_script::{ScriptError, ScriptValue};
use roc_forge_sql::{
    AccelerationPolicy, BitemporalRow, BitemporalSchema, BitemporalSlice, BloomFilterColumnSpec,
    CloneEngine, ClusteringStrategy, CoverageSpec, DagSelectionOptions, ExecutionPolicy,
    HedgeDelay, Ident, IncomingBitemporalAssertion, IncrementalStrategy, MaintenanceEngine,
    Materialization, ModelDef, ModelId, ModelSelector, ParamName, ParquetLayoutSpec,
    ParquetProjectionSpec, ProjectionId, ProjectionSecuritySpec, RaceWinnerCriterion,
    ReadThroughSpec, RelAgg, RelBinOp, RelExpr, RelOrder, RelPlan, RollingWindowSpec, SeedDef,
    SidecarIndexSpec, SourceFreshnessSpec, SqlCheckSeverity, SqlCheckSpec, SqlCompileContext,
    SqlDialect, SqlMockFixture, SqlParam, SqlQuerySpec, SqlUnitTestOutcome, SqlUnitTestSpec,
    SystemTimeSpec, ValidTimeSpec, ValidatedModelDag, WindowCompleteness, analyze_column_impact,
    apply_bitemporal_writes, compile_audit_log_sql, compile_bitemporal_invariants_sql,
    compile_diff_belief_sql, compile_diff_valid_sql, compile_env_clone_ddl, compile_fused_dq_sql,
    compile_gdpr_purge_plan, compile_seed_model, compile_source_freshness_sql, compile_sql_query,
    compile_table_maintenance_plan, compile_unit_test_sql, evaluate_freshness_sla,
    export_model_to_odcs_json, extract_dag_column_lineage, extract_sql_refs, parse_profiles_toml,
    select_dag_subset,
};

/// Pluggable live SQL unit-test execution hook (injected by `roc-forge-cli` via `roc-forge-datafusion`
/// so `roc-forge-eval` stays 100% `wasm32`-clean with zero DataFusion dependency!).
pub type SqlUnitTestExecutorFn =
    Arc<dyn Fn(&SqlUnitTestSpec) -> Result<SqlUnitTestOutcome, String> + Send + Sync>;

static GLOBAL_SQL_UNIT_TEST_EXECUTOR: OnceLock<SqlUnitTestExecutorFn> = OnceLock::new();

/// Registers the process-wide live SQL unit-test executor (e.g. DataFusion 56) powering
/// `Model.unit_test(...)` inside `roc-forge test --engine=eval`.
pub fn register_global_sql_unit_test_executor(exec: SqlUnitTestExecutorFn) {
    let _ = GLOBAL_SQL_UNIT_TEST_EXECUTOR.set(exec);
}

use crate::env::Val;
use crate::flow::flow_from_model_dag;

fn err_host(msg: impl Into<String>) -> ScriptError {
    ScriptError::HostError {
        module: "Sql".to_owned(),
        function: "dsl".to_owned(),
        message: msg.into(),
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

fn val_to_json(val: &Val) -> Result<serde_json::Value, ScriptError> {
    Ok(val.to_script_value()?.to_json())
}

fn json_to_val(j: &serde_json::Value) -> Val {
    Val::from_script_value(&ScriptValue::from_json(j))
}

fn spec_to_val(spec: &SqlQuerySpec) -> Result<Val, ScriptError> {
    let j = serde_json::to_value(spec).map_err(|e| err_host(e.to_string()))?;
    Ok(json_to_val(&j))
}

fn val_to_spec(val: &Val) -> Result<SqlQuerySpec, ScriptError> {
    let j = val_to_json(val)?;
    serde_json::from_value(j).map_err(|e| err_host(format!("invalid SqlQuery value: {e}")))
}

fn parse_dialect_arg(val: &Val) -> Result<SqlDialect, ScriptError> {
    let s = val.as_str("SqlDialect")?;
    SqlDialect::parse(s).map_err(|e| err_host(e.to_string()))
}

fn parse_ident_list(val: &Val, ctx: &str) -> Result<Vec<Ident>, ScriptError> {
    let items = val.as_list(ctx)?;
    items
        .iter()
        .map(|v| Ident::parse(v.as_str(ctx)?).map_err(|e| err_host(e.to_string())))
        .collect()
}

fn parse_slice_val(val: &Val) -> Result<BitemporalSlice, ScriptError> {
    let j = val_to_json(val)?;
    serde_json::from_value(j).map_err(|e| err_host(format!("invalid BitemporalSlice: {e}")))
}

fn parse_compile_context(opts: &Val) -> Result<SqlCompileContext, ScriptError> {
    let mut ctx = SqlCompileContext::default();
    let rec = as_rec(opts, "Sql.compile options")?;
    if let Some(d) = rec.get("dialect") {
        ctx.dialect = parse_dialect_arg(d)?;
    }
    if let Some(e) = rec.get("env") {
        e.as_str("env")?.clone_into(&mut ctx.env);
    }
    if let Some(mt) = rec.get("model_targets")
        && let Ok(mrec) = as_rec(mt, "model_targets")
    {
        for (k, v) in mrec {
            let mid = ModelId::parse(k.as_ref()).map_err(|e| err_host(e.to_string()))?;
            ctx.model_targets.insert(mid, v.as_str("target")?.to_owned());
        }
    }
    if let Some(st) = rec.get("source_targets")
        && let Ok(srec) = as_rec(st, "source_targets")
    {
        for (k, v) in srec {
            ctx.source_targets
                .insert(k.to_string(), v.as_str("source_target")?.to_owned());
        }
    }
    if let Some(steps) = rec.get("step_targets")
        && let Ok(srec) = as_rec(steps, "step_targets")
    {
        for (k, v) in srec {
            ctx.step_targets
                .insert(k.to_string(), v.as_str("step_target")?.to_owned());
        }
    }
    if let Some(rls) = rec.get("cedar_rls")
        && let Ok(rrec) = as_rec(rls, "cedar_rls")
    {
        for (k, v) in rrec {
            ctx.cedar_rls_predicates
                .insert(k.to_string(), v.as_str("rls")?.to_owned());
        }
    }
    if let Some(def_bt) = rec.get("default_bitemporal_slice") {
        ctx.default_bitemporal_slice = Some(parse_slice_val(def_bt)?);
    }
    if let Some(bts) = rec.get("bitemporal_schemas")
        && let Ok(brec) = as_rec(bts, "bitemporal_schemas")
    {
        for (k, v) in brec {
            let keys = parse_ident_list(v, "bitemporal_schemas")?;
            let schema = BitemporalSchema::canonical(keys).map_err(|e| err_host(e.to_string()))?;
            ctx.bitemporal_schemas.insert(k.to_string(), schema);
        }
    }
    Ok(ctx)
}

/// Dispatches `Sql.*` calls.
pub fn call_sql(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "query" => {
            check_arity("Sql.query", args, 1)?;
            let sql = args[0].as_str("Sql.query")?;
            spec_to_val(&SqlQuerySpec::new(sql))
        }
        "null" => Ok(Val::tag("SqlNull", Vec::new())),
        "bool" => {
            check_arity("Sql.bool", args, 1)?;
            Ok(Val::tag("SqlBool", vec![Val::Bool(args[0].as_bool("Sql.bool")?)]))
        }
        "i64" => {
            check_arity("Sql.i64", args, 1)?;
            Ok(Val::tag("SqlI64", vec![Val::I64(args[0].as_i64("Sql.i64")?)]))
        }
        "f64" => {
            check_arity("Sql.f64", args, 1)?;
            Ok(Val::tag("SqlF64", vec![Val::F64(args[0].as_f64("Sql.f64")?)]))
        }
        "str" => {
            check_arity("Sql.str", args, 1)?;
            Ok(Val::tag("SqlStr", vec![Val::str(args[0].as_str("Sql.str")?)]))
        }
        "date" => {
            check_arity("Sql.date", args, 1)?;
            Ok(Val::tag("SqlDate", vec![Val::str(args[0].as_str("Sql.date")?)]))
        }
        "timestamp" => {
            check_arity("Sql.timestamp", args, 1)?;
            Ok(Val::tag(
                "SqlTimestamp",
                vec![Val::str(args[0].as_str("Sql.timestamp")?)],
            ))
        }
        "opt_timestamp" => {
            check_arity("Sql.opt_timestamp", args, 1)?;
            match &args[0] {
                Val::Tag { name, payload } if name.as_ref() == "Some" && !payload.is_empty() => {
                    Ok(Val::tag(
                        "SqlTimestamp",
                        vec![Val::str(payload[0].as_str("Sql.opt_timestamp")?)],
                    ))
                }
                _ => Ok(Val::tag("SqlNull", Vec::new())),
            }
        }
        "decimal" => {
            check_arity("Sql.decimal", args, 1)?;
            Ok(Val::tag(
                "SqlDecimal",
                vec![Val::str(args[0].as_str("Sql.decimal")?)],
            ))
        }
        "str_list" => {
            check_arity("Sql.str_list", args, 1)?;
            Ok(Val::tag("SqlStrList", vec![args[0].clone()]))
        }
        "i64_list" => {
            check_arity("Sql.i64_list", args, 1)?;
            Ok(Val::tag("SqlI64List", vec![args[0].clone()]))
        }
        "bind" => {
            check_arity("Sql.bind", args, 3)?;
            let mut spec = val_to_spec(&args[0])?;
            let name = args[1].as_str("Sql.bind")?;
            let sv = args[2].to_script_value()?;
            let param = SqlParam::from_script_value(&sv).map_err(|e| err_host(e.to_string()))?;
            spec = spec.bind(name, param).map_err(|e| err_host(e.to_string()))?;
            spec_to_val(&spec)
        }
        "bind_record" => {
            check_arity("Sql.bind_record", args, 2)?;
            let mut spec = val_to_spec(&args[0])?;
            let rec = as_rec(&args[1], "Sql.bind_record")?;
            for (k, v) in rec {
                let sv = v.to_script_value()?;
                let param =
                    SqlParam::from_script_value(&sv).map_err(|e| err_host(e.to_string()))?;
                spec = spec
                    .bind(k.as_ref(), param)
                    .map_err(|e| err_host(e.to_string()))?;
            }
            spec_to_val(&spec)
        }
        "with_cte" => {
            check_arity("Sql.with_cte", args, 3)?;
            let mut spec = val_to_spec(&args[0])?;
            let cte_name = args[1].as_str("Sql.with_cte")?;
            let cte_q = val_to_spec(&args[2])?;
            spec = spec
                .with_cte(cte_name, cte_q)
                .map_err(|e| err_host(e.to_string()))?;
            spec_to_val(&spec)
        }
        "with_target" => {
            check_arity("Sql.with_target", args, 2)?;
            let mut spec = val_to_spec(&args[0])?;
            let pol = match args[1].as_str("Sql.with_target")? {
                "auto_pushdown" | "auto" => ExecutionPolicy::AutoPushdown,
                "force_datafusion" | "datafusion" => ExecutionPolicy::ForceDataFusion,
                "distributed_flight" | "flight" => ExecutionPolicy::DistributedFlight,
                "postgresql" | "postgres" => ExecutionPolicy::ForceRemote(SqlDialect::PostgreSql),
                "databricks" => ExecutionPolicy::ForceRemote(SqlDialect::Databricks),
                "snowflake" => ExecutionPolicy::ForceRemote(SqlDialect::Snowflake),
                other => {
                    return Err(err_host(format!("unknown Sql.with_target policy `{other}`")));
                }
            };
            spec = spec.with_execution_policy(pol);
            spec_to_val(&spec)
        }
        "refs" => {
            check_arity("Sql.refs", args, 1)?;
            let spec = val_to_spec(&args[0])?;
            match extract_sql_refs(&spec, SqlDialect::DataFusion) {
                Ok(r) => {
                    let mut fields = BTreeMap::new();
                    fields.insert(
                        Arc::from("model_refs"),
                        Val::list(r.model_refs.into_iter().map(|m| Val::str(m.as_str())).collect()),
                    );
                    fields.insert(
                        Arc::from("step_refs"),
                        Val::list(r.step_refs.into_iter().map(Val::str).collect()),
                    );
                    fields.insert(
                        Arc::from("source_refs"),
                        Val::list(r.source_refs.into_iter().map(Val::str).collect()),
                    );
                    fields.insert(
                        Arc::from("param_names"),
                        Val::list(r.param_names.into_iter().map(|p| Val::str(p.as_str())).collect()),
                    );
                    fields.insert(
                        Arc::from("local_roc_udfs"),
                        Val::list(r.local_roc_udfs.into_iter().map(Val::str).collect()),
                    );
                    Ok(Val::ok(Val::record(fields)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "compile" => {
            check_arity("Sql.compile", args, 2)?;
            let spec = val_to_spec(&args[0])?;
            let ctx = parse_compile_context(&args[1])?;
            match compile_sql_query(&spec, &ctx) {
                Ok(plan) => {
                    let j = serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Sql.{other}"),
        }),
    }
}

/// Dispatches Layer B fluent relational combinators (`Rel.*`).
pub fn call_rel(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "ref" => {
            check_arity("Rel.ref", args, 1)?;
            let p = RelPlan::from_model_ref(args[0].as_str("Rel.ref")?)
                .map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(
                &serde_json::to_value(&p).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "source" => {
            check_arity("Rel.source", args, 1)?;
            let p = RelPlan::from_source(args[0].as_str("Rel.source")?);
            Ok(json_to_val(
                &serde_json::to_value(&p).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "step" => {
            check_arity("Rel.step", args, 1)?;
            let p = RelPlan::from_step(args[0].as_str("Rel.step")?);
            Ok(json_to_val(
                &serde_json::to_value(&p).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "from_sql" => {
            check_arity("Rel.from_sql", args, 2)?;
            let alias = args[0].as_str("Rel.from_sql")?;
            let q = val_to_spec(&args[1])?;
            let p = RelPlan::from_sql(alias, q).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(
                &serde_json::to_value(&p).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "filter_cmp" => {
            // Rel.filter_cmp(plan, col, op, param_name)
            check_arity("Rel.filter_cmp", args, 4)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let col = Ident::parse(args[1].as_str("Rel.filter_cmp")?)
                .map_err(|e| err_host(e.to_string()))?;
            let op = match args[2].as_str("Rel.filter_cmp")? {
                "=" | "==" | "eq" => RelBinOp::Eq,
                "!=" | "<>" | "neq" => RelBinOp::Neq,
                "<" | "lt" => RelBinOp::Lt,
                "<=" | "lte" => RelBinOp::Lte,
                ">" | "gt" => RelBinOp::Gt,
                ">=" | "gte" => RelBinOp::Gte,
                other => return Err(err_host(format!("unsupported Rel.filter_cmp op `{other}`"))),
            };
            let pname = ParamName::parse(args[3].as_str("Rel.filter_cmp")?)
                .map_err(|e| err_host(e.to_string()))?;
            plan = plan.filter(RelExpr::Binary {
                op,
                lhs: Box::new(RelExpr::Col { table: None, name: col }),
                rhs: Box::new(RelExpr::Param { name: pname }),
            });
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "group_by" => {
            check_arity("Rel.group_by", args, 2)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let cols = parse_ident_list(&args[1], "Rel.group_by")?;
            plan = plan.group_by(cols);
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "agg_sum" | "agg_avg" | "agg_min" | "agg_max" | "agg_count_distinct" => {
            check_arity("Rel.agg_*", args, 3)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let col = Ident::parse(args[1].as_str("col")?).map_err(|e| err_host(e.to_string()))?;
            let alias =
                Ident::parse(args[2].as_str("alias")?).map_err(|e| err_host(e.to_string()))?;
            let agg = match func {
                "agg_sum" => RelAgg::Sum { col, alias },
                "agg_avg" => RelAgg::Avg { col, alias },
                "agg_min" => RelAgg::Min { col, alias },
                "agg_max" => RelAgg::Max { col, alias },
                _ => RelAgg::CountDistinct { col, alias },
            };
            plan = plan.agg(vec![agg]);
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "agg_count_all" => {
            check_arity("Rel.agg_count_all", args, 2)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let alias =
                Ident::parse(args[1].as_str("alias")?).map_err(|e| err_host(e.to_string()))?;
            plan = plan.agg(vec![RelAgg::CountAll { alias }]);
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "agg_roc_udaf" => {
            check_arity("Rel.agg_roc_udaf", args, 4)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let udf_name =
                Ident::parse(args[1].as_str("udf_name")?).map_err(|e| err_host(e.to_string()))?;
            let cols = parse_ident_list(&args[2], "Rel.agg_roc_udaf")?;
            let alias =
                Ident::parse(args[3].as_str("alias")?).map_err(|e| err_host(e.to_string()))?;
            plan = plan.agg(vec![RelAgg::RocUdaf {
                udf_name,
                args: cols,
                alias,
            }]);
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "order_by" => {
            check_arity("Rel.order_by", args, 3)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let col = Ident::parse(args[1].as_str("col")?).map_err(|e| err_host(e.to_string()))?;
            let desc = args[2].as_bool("descending")?;
            plan.order_by.push(RelOrder {
                col,
                descending: desc,
            });
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "limit" => {
            check_arity("Rel.limit", args, 2)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let n = u64::try_from(args[1].as_i64("Rel.limit")?.max(0)).unwrap_or(0);
            plan = plan.limit(n);
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "bind" => {
            check_arity("Rel.bind", args, 3)?;
            let mut plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let name = args[1].as_str("Rel.bind")?;
            let sv = args[2].to_script_value()?;
            let param = SqlParam::from_script_value(&sv).map_err(|e| err_host(e.to_string()))?;
            plan = plan.bind(name, param).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(
                &serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "to_sql" => {
            check_arity("Rel.to_sql", args, 2)?;
            let plan: RelPlan = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(e.to_string()))?;
            let dialect = parse_dialect_arg(&args[1])?;
            let spec = plan.to_sql_spec(dialect).map_err(|e| err_host(e.to_string()))?;
            spec_to_val(&spec)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Rel.{other}"),
        }),
    }
}

/// Dispatches first-class Bitemporal operations (`Temporal.*`).
pub fn call_temporal(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "slice_all" => {
            check_arity("Temporal.slice_all", args, 2)?;
            let mut spec = val_to_spec(&args[0])?;
            let slice = parse_slice_val(&args[1])?;
            spec = spec.with_bitemporal_slice(slice);
            spec_to_val(&spec)
        }
        "slice_table" => {
            check_arity("Temporal.slice_table", args, 3)?;
            let mut spec = val_to_spec(&args[0])?;
            let table_key = args[1].as_str("Temporal.slice_table")?.to_owned();
            let slice = parse_slice_val(&args[2])?;
            spec.table_slices.insert(table_key, slice);
            spec_to_val(&spec)
        }
        "point_in_time" => {
            check_arity("Temporal.point_in_time", args, 2)?;
            let vt = args[0].as_str("valid_as_of")?;
            let st = args[1].as_str("system_as_of")?;
            let slice =
                BitemporalSlice::point_in_time(vt, st).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(
                &serde_json::to_value(&slice).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "as_of_latest" => {
            check_arity("Temporal.as_of_latest", args, 1)?;
            let vt = args[0].as_str("valid_as_of")?;
            let slice = BitemporalSlice::as_of_latest(vt).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(
                &serde_json::to_value(&slice).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "diff_belief" => {
            // Temporal.diff_belief(table_ref, key_cols, valid_as_of, s1, s2, compare_cols, dialect)
            check_arity("Temporal.diff_belief", args, 7)?;
            let table_ref = args[0].as_str("table_ref")?;
            let keys = parse_ident_list(&args[1], "key_cols")?;
            let schema = BitemporalSchema::canonical(keys).map_err(|e| err_host(e.to_string()))?;
            let valid_as_of = args[2].as_str("valid_as_of")?.to_owned();
            let s1 = args[3].as_str("s1")?;
            let s2 = args[4].as_str("s2")?;
            let cmp = parse_ident_list(&args[5], "compare_cols")?;
            let dialect = parse_dialect_arg(&args[6])?;
            let sql = compile_diff_belief_sql(
                table_ref,
                &schema,
                &ValidTimeSpec::AsOf {
                    timestamp: valid_as_of,
                },
                s1,
                s2,
                &cmp,
                dialect,
            )
            .map_err(|e| err_host(e.to_string()))?;
            spec_to_val(&SqlQuerySpec::new(sql))
        }
        "diff_valid" => {
            // Temporal.diff_valid(table_ref, key_cols, v1, v2, compare_cols, dialect)
            check_arity("Temporal.diff_valid", args, 6)?;
            let table_ref = args[0].as_str("table_ref")?;
            let keys = parse_ident_list(&args[1], "key_cols")?;
            let schema = BitemporalSchema::canonical(keys).map_err(|e| err_host(e.to_string()))?;
            let v1 = args[2].as_str("v1")?;
            let v2 = args[3].as_str("v2")?;
            let cmp = parse_ident_list(&args[4], "compare_cols")?;
            let dialect = parse_dialect_arg(&args[5])?;
            let sql = compile_diff_valid_sql(
                table_ref,
                &schema,
                &SystemTimeSpec::LatestKnown,
                v1,
                v2,
                &cmp,
                dialect,
            )
            .map_err(|e| err_host(e.to_string()))?;
            spec_to_val(&SqlQuerySpec::new(sql))
        }
        "audit_log" => {
            check_arity("Temporal.audit_log", args, 5)?;
            let table_ref = args[0].as_str("table_ref")?;
            let keys = parse_ident_list(&args[1], "key_cols")?;
            let schema = BitemporalSchema::canonical(keys).map_err(|e| err_host(e.to_string()))?;
            let s_lo = args[2].as_str("s_lo")?;
            let s_hi = args[3].as_str("s_hi")?;
            let dialect = parse_dialect_arg(&args[4])?;
            let sql = compile_audit_log_sql(table_ref, &schema, s_lo, s_hi, dialect)
                .map_err(|e| err_host(e.to_string()))?;
            spec_to_val(&SqlQuerySpec::new(sql))
        }
        "apply_writes" => {
            // Temporal.apply_writes(existing_rows, incoming_rows, tx_time, tx_id, dedup)
            check_arity("Temporal.apply_writes", args, 5)?;
            let existing: Vec<BitemporalRow> = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(format!("invalid existing bitemporal rows: {e}")))?;
            let incoming: Vec<IncomingBitemporalAssertion> =
                serde_json::from_value(val_to_json(&args[1])?)
                    .map_err(|e| err_host(format!("invalid incoming bitemporal assertions: {e}")))?;
            let tx_time = args[2].as_str("tx_time")?;
            let tx_id = args[3].as_str("tx_id")?;
            let dedup = args[4].as_bool("dedup")?;
            match apply_bitemporal_writes(&existing, &incoming, tx_time, tx_id, dedup) {
                Ok(out) => Ok(Val::ok(json_to_val(
                    &serde_json::to_value(&out).map_err(|e| err_host(e.to_string()))?,
                ))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Temporal.{other}"),
        }),
    }
}

/// Dispatches dbt-free declarative Model DAG operations (`Model.*`).
pub fn call_model(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "define" => {
            check_arity("Model.define", args, 2)?;
            let id = args[0].as_str("Model.define")?;
            let cfg = as_rec(&args[1], "Model.define config")?;
            let q_val = cfg
                .get("query")
                .ok_or_else(|| err_host("Model.define config missing `query`"))?;
            let query = val_to_spec(q_val)?;

            let mat_kind = cfg
                .get("materialization")
                .and_then(|v| v.as_str("materialization").ok())
                .unwrap_or("ephemeral");
            let target = cfg
                .get("target")
                .and_then(|v| v.as_str("target").ok())
                .unwrap_or(id)
                .to_owned();
            let materialization = match mat_kind {
                "ephemeral" => Materialization::Ephemeral,
                "view" => Materialization::View { target },
                "table" => Materialization::Table { target },
                "wap" | "wap_table" => Materialization::WapTable {
                    target,
                    branch_prefix: format!("wap_{id}"),
                },
                "incremental_merge" => {
                    let uks = cfg
                        .get("unique_key")
                        .map(|v| parse_ident_list(v, "unique_key"))
                        .transpose()?
                        .unwrap_or_default();
                    Materialization::Incremental {
                        target,
                        strategy: IncrementalStrategy::Merge {
                            unique_key: uks,
                            watermark_col: None,
                            update_cols: None,
                        },
                    }
                }
                "bitemporal" => {
                    let bks = cfg
                        .get("business_key")
                        .map(|v| parse_ident_list(v, "business_key"))
                        .transpose()?
                        .unwrap_or_default();
                    let schema =
                        BitemporalSchema::canonical(bks).map_err(|e| err_host(e.to_string()))?;
                    Materialization::Bitemporal {
                        target,
                        schema,
                        wap_enabled: true,
                    }
                }
                "parquet_projection" => {
                    let proj_val = cfg.get("projection").ok_or_else(|| {
                        err_host("materialization `parquet_projection` requires a `projection` spec")
                    })?;
                    let spec: ParquetProjectionSpec =
                        serde_json::from_value(val_to_json(proj_val)?).map_err(|e| {
                            err_host(format!("invalid ParquetProjectionSpec: {e}"))
                        })?;
                    spec.validate().map_err(|e| err_host(e.to_string()))?;
                    Materialization::ParquetProjection(Box::new(spec))
                }
                other => {
                    return Err(err_host(format!("unsupported materialization `{other}`")));
                }
            };

            let mut model =
                ModelDef::new(id, query, materialization).map_err(|e| err_host(e.to_string()))?;
            if let Some(o) = cfg.get("owner") {
                o.as_str("owner")?.clone_into(&mut model.owner);
            }
            if let Some(c) = cfg.get("classification") {
                c.as_str("classification")?
                    .clone_into(&mut model.classification);
            }
            if let Some(l) = cfg.get("layer") {
                model.layer = Some(l.as_str("layer")?.to_owned());
            }
            if let Some(t) = cfg.get("tags") {
                model.tags = t
                    .as_list("tags")?
                    .iter()
                    .map(|v| Ok(v.as_str("tag")?.to_owned()))
                    .collect::<Result<Vec<_>, ScriptError>>()?;
            }
            Ok(json_to_val(
                &serde_json::to_value(&model).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "compile_dag" => {
            check_arity("Model.compile_dag", args, 3)?;
            let name = args[0].as_str("Model.compile_dag")?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host(format!("invalid Model list: {e}")))?;
            let ctx = parse_compile_context(&args[2])?;
            match ValidatedModelDag::compile(name, models, &ctx) {
                Ok(dag) => {
                    let mermaid = dag.to_mermaid();
                    let mut j = serde_json::to_value(&dag).map_err(|e| err_host(e.to_string()))?;
                    if let Some(obj) = j.as_object_mut() {
                        obj.insert("mermaid".to_owned(), serde_json::Value::String(mermaid));
                    }
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "select" => {
            check_arity("Model.select", args, 4)?;
            let name = args[0].as_str("Model.select")?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host(format!("invalid Model list: {e}")))?;
            let opt_rec = as_rec(&args[2], "Model.select options")?;
            let ctx = parse_compile_context(&args[3])?;

            let selector_str = opt_rec
                .get("select")
                .and_then(|v| v.as_str("select").ok())
                .unwrap_or("*");
            let selectors =
                ModelSelector::parse_many(selector_str).map_err(|e| err_host(e.to_string()))?;
            let full_refresh = opt_rec
                .get("full_refresh")
                .and_then(|v| v.as_bool("full_refresh").ok())
                .unwrap_or(false);
            let mut previous_ast_hashes = BTreeMap::new();
            if let Some(prev) = opt_rec.get("previous_ast_hashes") {
                for (k, v) in as_rec(prev, "previous_ast_hashes")? {
                    previous_ast_hashes.insert(k.to_string(), v.as_str("hash")?.to_owned());
                }
            }
            let dag = match ValidatedModelDag::compile(name, models.clone(), &ctx) {
                Ok(d) => d,
                Err(e) => return Ok(Val::err(Val::str(e.to_string()))),
            };
            let opts = DagSelectionOptions {
                selectors,
                full_refresh,
                previous_ast_hashes,
            };
            match select_dag_subset(&dag, &models, &opts, &ctx) {
                Ok(sel) => {
                    let j = serde_json::to_value(&sel).map_err(|e| err_host(e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "column_lineage" => {
            check_arity("Model.column_lineage", args, 3)?;
            let name = args[0].as_str("Model.column_lineage")?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host(format!("invalid Model list: {e}")))?;
            let ctx = parse_compile_context(&args[2])?;
            let dag = match ValidatedModelDag::compile(name, models, &ctx) {
                Ok(d) => d,
                Err(e) => return Ok(Val::err(Val::str(e.to_string()))),
            };
            match extract_dag_column_lineage(&dag, ctx.dialect) {
                Ok(lin) => {
                    let j = serde_json::to_value(&lin).map_err(|e| err_host(e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "impact_analysis" => {
            check_arity("Model.impact_analysis", args, 4)?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(format!("invalid Model list: {e}")))?;
            let source_table = args[1].as_str("source_table")?;
            let source_col = args[2].as_str("source_column")?;
            let ctx = parse_compile_context(&args[3])?;
            let dag = match ValidatedModelDag::compile("impact_dag", models, &ctx) {
                Ok(d) => d,
                Err(e) => return Ok(Val::err(Val::str(e.to_string()))),
            };
            match extract_dag_column_lineage(&dag, ctx.dialect) {
                Ok(lin) => {
                    let report = analyze_column_impact(&lin, source_table, source_col, None);
                    let j = serde_json::to_value(&report).map_err(|e| err_host(e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "seed_csv" => {
            check_arity("Model.seed_csv", args, 4)?;
            let id = args[0].as_str("Model.seed_csv id")?;
            let target = args[1].as_str("Model.seed_csv target")?;
            let csv = args[2].as_str("Model.seed_csv csv")?;
            let cfg = as_rec(&args[3], "Model.seed_csv config")?;
            let dialect = cfg
                .get("dialect")
                .and_then(|v| v.as_str("dialect").ok())
                .map(SqlDialect::parse)
                .transpose()
                .map_err(|e| err_host(e.to_string()))?
                .unwrap_or(SqlDialect::DataFusion);
            let mut col_types = BTreeMap::new();
            if let Some(ct) = cfg.get("column_types") {
                for (k, v) in as_rec(ct, "column_types")? {
                    col_types.insert(k.to_string(), v.as_str("type")?.to_owned());
                }
            }
            let unique_key = cfg
                .get("unique_key")
                .map(|v| parse_ident_list(v, "unique_key"))
                .transpose()?
                .unwrap_or_default();
            let seed = SeedDef::from_csv(id, target, csv, &col_types, unique_key)
                .map_err(|e| err_host(e.to_string()))?;
            let compiled = compile_seed_model(&seed, dialect)
                .map_err(|e| err_host(e.to_string()))?;
            let j = serde_json::to_value(&compiled).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "freshness_probe" => {
            check_arity("Model.freshness_probe", args, 1)?;
            let cfg = as_rec(&args[0], "Model.freshness_probe config")?;
            let dialect = cfg
                .get("dialect")
                .and_then(|v| v.as_str("dialect").ok())
                .map(SqlDialect::parse)
                .transpose()
                .map_err(|e| err_host(e.to_string()))?
                .unwrap_or(SqlDialect::DataFusion);
            let spec = SourceFreshnessSpec {
                source_id: cfg
                    .get("source_id")
                    .and_then(|v| v.as_str("source_id").ok())
                    .unwrap_or("source")
                    .to_owned(),
                table_ref: cfg
                    .get("table_ref")
                    .and_then(|v| v.as_str("table_ref").ok())
                    .ok_or_else(|| err_host("freshness_probe requires table_ref"))?
                    .to_owned(),
                loaded_at_col: Ident::parse(
                    cfg.get("loaded_at_col")
                        .and_then(|v| v.as_str("loaded_at_col").ok())
                        .unwrap_or("loaded_at"),
                )
                .map_err(|e| err_host(e.to_string()))?,
                warn_after_secs: cfg
                    .get("warn_after_secs")
                    .and_then(|v| v.as_i64("warn_after_secs").ok())
                    .unwrap_or(900)
                    .max(0) as u64,
                error_after_secs: cfg
                    .get("error_after_secs")
                    .and_then(|v| v.as_i64("error_after_secs").ok())
                    .unwrap_or(3600)
                    .max(0) as u64,
                filter_sql: cfg
                    .get("filter_sql")
                    .and_then(|v| v.as_str("filter_sql").ok())
                    .map(str::to_owned),
            };
            if let (Some(max_ts), Some(now_ts)) = (
                cfg.get("observed_max_unix").and_then(|v| v.as_i64("observed_max_unix").ok()),
                cfg.get("now_unix").and_then(|v| v.as_i64("now_unix").ok()),
            ) {
                let report = evaluate_freshness_sla(
                    &spec,
                    if max_ts < 0 { None } else { Some(max_ts as u64) },
                    now_ts.max(0) as u64,
                    dialect,
                );
                let j = serde_json::to_value(&report).map_err(|e| err_host(e.to_string()))?;
                Ok(json_to_val(&j))
            } else {
                Ok(Val::str(compile_source_freshness_sql(&spec, dialect)))
            }
        }
        "to_odcs" => {
            check_arity("Model.to_odcs", args, 3)?;
            let model: ModelDef = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(format!("invalid ModelDef: {e}")))?;
            let checks: Vec<SqlCheckSpec> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host(format!("invalid SqlCheckSpec list: {e}")))?;
            let dialect = SqlDialect::parse(args[2].as_str("dialect")?)
                .map_err(|e| err_host(e.to_string()))?;
            let odcs = export_model_to_odcs_json(&model, &checks, dialect)
                .map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(&odcs))
        }
        "unit_test_sql" => {
            check_arity("Model.unit_test_sql", args, 2)?;
            let spec = parse_unit_test_spec(&args[0], &args[1])?;
            match compile_unit_test_sql(&spec) {
                Ok(compiled) => {
                    let j = serde_json::to_value(&compiled).map_err(|e| err_host(e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "unit_test" => {
            check_arity("Model.unit_test", args, 2)?;
            let spec = parse_unit_test_spec(&args[0], &args[1])?;
            if let Some(exec) = GLOBAL_SQL_UNIT_TEST_EXECUTOR.get() {
                match exec(&spec) {
                    Ok(outcome) => {
                        let j =
                            serde_json::to_value(&outcome).map_err(|e| err_host(e.to_string()))?;
                        Ok(Val::ok(json_to_val(&j)))
                    }
                    Err(e) => Ok(Val::err(Val::str(e))),
                }
            } else {
                // Pure sandbox fallback (e.g. wasm32 without DataFusion): still validates & compiles SQL AST
                match compile_unit_test_sql(&spec) {
                    Ok(compiled) => {
                        let outcome = SqlUnitTestOutcome {
                            test_name: compiled.test_name,
                            model_id: compiled.model_id,
                            passed: false,
                            rendered_sql: compiled.rendered_sql,
                            expected_row_count: spec.expected_rows.len(),
                            actual_row_count: 0,
                            actual_rows: Vec::new(),
                            mismatches: vec![roc_forge_sql::SqlRowMismatch {
                                row_index: 0,
                                column: None,
                                expected: serde_json::Value::Null,
                                actual: serde_json::Value::Null,
                                message: "live SQL unit-test executor not registered in this pure sandbox"
                                    .to_owned(),
                            }],
                        };
                        let j =
                            serde_json::to_value(&outcome).map_err(|e| err_host(e.to_string()))?;
                        Ok(Val::ok(json_to_val(&j)))
                    }
                    Err(e) => Ok(Val::err(Val::str(e.to_string()))),
                }
            }
        }
        "clone_env" => {
            check_arity("Model.clone_env", args, 3)?;
            let engine_raw = args[0].as_str("engine")?;
            let engine = match engine_raw {
                "iceberg" | "iceberg_branch" => CloneEngine::IcebergBranch,
                "delta" | "delta_shallow_clone" => CloneEngine::DeltaShallowClone,
                "databricks" | "databricks_shallow_clone" => CloneEngine::DatabricksShallowClone,
                "snowflake" | "snowflake_zero_copy_clone" => CloneEngine::SnowflakeZeroCopyClone,
                "postgres" | "postgresql" | "postgres_schema_copy" => CloneEngine::PostgresSchemaCopy,
                other => {
                    return Err(err_host(format!("unknown CloneEngine `{other}`")));
                }
            };
            let source_table = args[1].as_str("source_table")?;
            let sandbox_id = args[2].as_str("sandbox_id")?;
            let plan = compile_env_clone_ddl(engine, source_table, sandbox_id);
            let j = serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "parse_profiles" => {
            check_arity("Model.parse_profiles", args, 1)?;
            let toml = args[0].as_str("profiles_toml")?;
            match parse_profiles_toml(toml) {
                Ok(cfg) => {
                    let j = serde_json::to_value(&cfg).map_err(|e| err_host(e.to_string()))?;
                    Ok(Val::ok(json_to_val(&j)))
                }
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "to_flow" => {
            check_arity("Model.to_flow", args, 3)?;
            let name = args[0].as_str("Model.to_flow")?;
            let models: Vec<ModelDef> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host(format!("invalid Model list: {e}")))?;
            let ctx = parse_compile_context(&args[2])?;
            match ValidatedModelDag::compile(name, models, &ctx) {
                Ok(dag) => Ok(Val::ok(Val::Flow(Arc::new(flow_from_model_dag(&dag))))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Model.{other}"),
        }),
    }
}

fn parse_unit_test_spec(model_val: &Val, cfg_val: &Val) -> Result<SqlUnitTestSpec, ScriptError> {
    let model: ModelDef = serde_json::from_value(val_to_json(model_val)?)
        .map_err(|e| err_host(format!("invalid ModelDef in Model.unit_test: {e}")))?;
    let cfg = as_rec(cfg_val, "Model.unit_test config")?;
    let name = cfg
        .get("name")
        .and_then(|v| v.as_str("name").ok())
        .unwrap_or("sql_unit_test")
        .to_owned();
    let dialect = cfg
        .get("dialect")
        .and_then(|v| v.as_str("dialect").ok())
        .map(SqlDialect::parse)
        .transpose()
        .map_err(|e| err_host(e.to_string()))?
        .unwrap_or(SqlDialect::DataFusion);
    let order_sensitive = cfg
        .get("order_sensitive")
        .and_then(|v| v.as_bool("order_sensitive").ok())
        .unwrap_or(false);
    let float_tolerance = cfg
        .get("float_tolerance")
        .and_then(|v| v.as_f64("float_tolerance").ok())
        .unwrap_or(1e-6);

    let fixtures: Vec<SqlMockFixture> = match cfg.get("fixtures") {
        Some(v) => serde_json::from_value(val_to_json(v)?)
            .map_err(|e| err_host(format!("invalid fixtures list: {e}")))?,
        None => Vec::new(),
    };
    let expected_rows: Vec<BTreeMap<String, serde_json::Value>> = match cfg.get("expected") {
        Some(v) => serde_json::from_value(val_to_json(v)?)
            .map_err(|e| err_host(format!("invalid expected rows list: {e}")))?,
        None => Vec::new(),
    };

    Ok(SqlUnitTestSpec {
        name,
        model,
        fixtures,
        expected_rows,
        dialect,
        order_sensitive,
        float_tolerance,
    })
}

fn parse_maintenance_engine(raw: &str) -> Result<MaintenanceEngine, ScriptError> {
    match raw {
        "iceberg" => Ok(MaintenanceEngine::Iceberg),
        "delta" | "delta_lake" => Ok(MaintenanceEngine::DeltaLake),
        "databricks" => Ok(MaintenanceEngine::Databricks),
        "snowflake" => Ok(MaintenanceEngine::Snowflake),
        "postgres" | "postgresql" => Ok(MaintenanceEngine::PostgreSql),
        other => Err(err_host(format!("unknown MaintenanceEngine `{other}`"))),
    }
}

/// Dispatches Table Maintenance, Compaction, Snapshot Retention & GDPR Erasure (`Maintenance.*`).
pub fn call_maintenance(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "compaction" => {
            check_arity("Maintenance.compaction", args, 2)?;
            let table = args[0].as_str("table")?;
            let cfg = as_rec(&args[1], "Maintenance.compaction config")?;
            let engine = parse_maintenance_engine(
                cfg.get("engine")
                    .and_then(|v| v.as_str("engine").ok())
                    .unwrap_or("iceberg"),
            )?;
            let cluster_cols = cfg
                .get("cluster_cols")
                .map(|v| parse_ident_list(v, "cluster_cols"))
                .transpose()?
                .unwrap_or_default();
            let retain_hours = cfg
                .get("retain_hours")
                .and_then(|v| v.as_i64("retain_hours").ok())
                .unwrap_or(168)
                .max(1) as u32;
            let plan = compile_table_maintenance_plan(engine, table, &cluster_cols, retain_hours);
            let j = serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "gdpr_purge" => {
            check_arity("Maintenance.gdpr_purge", args, 2)?;
            let table = args[0].as_str("table")?;
            let cfg = as_rec(&args[1], "Maintenance.gdpr_purge config")?;
            let engine = parse_maintenance_engine(
                cfg.get("engine")
                    .and_then(|v| v.as_str("engine").ok())
                    .unwrap_or("iceberg"),
            )?;
            let subject_col = Ident::parse(
                cfg.get("subject_col")
                    .and_then(|v| v.as_str("subject_col").ok())
                    .ok_or_else(|| err_host("gdpr_purge requires subject_col"))?,
            )
            .map_err(|e| err_host(e.to_string()))?;
            let subject_id = cfg
                .get("subject_id")
                .and_then(|v| v.as_str("subject_id").ok())
                .ok_or_else(|| err_host("gdpr_purge requires subject_id"))?;
            let plan = compile_gdpr_purge_plan(engine, table, &subject_col, subject_id)
                .map_err(|e| err_host(e.to_string()))?;
            let j = serde_json::to_value(&plan).map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(&j))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Maintenance.{other}"),
        }),
    }
}

fn parse_severity(val: &Val) -> SqlCheckSeverity {
    match val.as_str("severity").unwrap_or("critical") {
        "warn" | "warning" => SqlCheckSeverity::Warn,
        _ => SqlCheckSeverity::Critical,
    }
}

/// Dispatches single-pass fused SQL DQ check operations (`DqSql.*`).
#[allow(clippy::cast_precision_loss)]
pub fn call_dq_sql(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "not_null" => {
            check_arity("DqSql.not_null", args, 3)?;
            let spec = SqlCheckSpec::NotNull {
                id: Ident::parse(args[0].as_str("id")?).map_err(|e| err_host(e.to_string()))?,
                column: Ident::parse(args[1].as_str("column")?)
                    .map_err(|e| err_host(e.to_string()))?,
                severity: parse_severity(&args[2]),
            };
            Ok(json_to_val(
                &serde_json::to_value(&spec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "unique" => {
            check_arity("DqSql.unique", args, 3)?;
            let spec = SqlCheckSpec::Unique {
                id: Ident::parse(args[0].as_str("id")?).map_err(|e| err_host(e.to_string()))?,
                columns: parse_ident_list(&args[1], "columns")?,
                severity: parse_severity(&args[2]),
            };
            Ok(json_to_val(
                &serde_json::to_value(&spec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "range" => {
            check_arity("DqSql.range", args, 5)?;
            let min = match &args[2] {
                Val::Tag { name, payload } if name.as_ref() == "Some" && !payload.is_empty() => {
                    Some(payload[0].as_f64("min")?)
                }
                Val::F64(f) => Some(*f),
                Val::I64(i) => Some(*i as f64),
                _ => None,
            };
            let max = match &args[3] {
                Val::Tag { name, payload } if name.as_ref() == "Some" && !payload.is_empty() => {
                    Some(payload[0].as_f64("max")?)
                }
                Val::F64(f) => Some(*f),
                Val::I64(i) => Some(*i as f64),
                _ => None,
            };
            let spec = SqlCheckSpec::Range {
                id: Ident::parse(args[0].as_str("id")?).map_err(|e| err_host(e.to_string()))?,
                column: Ident::parse(args[1].as_str("column")?)
                    .map_err(|e| err_host(e.to_string()))?,
                min,
                max,
                severity: parse_severity(&args[4]),
            };
            Ok(json_to_val(
                &serde_json::to_value(&spec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "accepted_values" => {
            check_arity("DqSql.accepted_values", args, 4)?;
            let vals: Vec<String> = args[2]
                .as_list("values")?
                .iter()
                .map(|v| Ok(v.as_str("value")?.to_owned()))
                .collect::<Result<_, ScriptError>>()?;
            let spec = SqlCheckSpec::AcceptedValues {
                id: Ident::parse(args[0].as_str("id")?).map_err(|e| err_host(e.to_string()))?,
                column: Ident::parse(args[1].as_str("column")?)
                    .map_err(|e| err_host(e.to_string()))?,
                values: vals,
                severity: parse_severity(&args[3]),
            };
            Ok(json_to_val(
                &serde_json::to_value(&spec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "row_predicate" => {
            check_arity("DqSql.row_predicate", args, 3)?;
            let spec = SqlCheckSpec::RowPredicate {
                id: Ident::parse(args[0].as_str("id")?).map_err(|e| err_host(e.to_string()))?,
                predicate_sql: args[1].as_str("predicate_sql")?.to_owned(),
                severity: parse_severity(&args[2]),
            };
            Ok(json_to_val(
                &serde_json::to_value(&spec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "compile_fused" => {
            check_arity("DqSql.compile_fused", args, 3)?;
            let table_ref = args[0].as_str("table_ref")?;
            let checks: Vec<SqlCheckSpec> = serde_json::from_value(val_to_json(&args[1])?)
                .map_err(|e| err_host(format!("invalid SqlCheckSpec list: {e}")))?;
            let dialect = parse_dialect_arg(&args[2])?;
            match compile_fused_dq_sql(table_ref, &checks, dialect) {
                Ok(sql) => Ok(Val::ok(Val::str(sql))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        "bitemporal_invariants" => {
            check_arity("DqSql.bitemporal_invariants", args, 3)?;
            let table_ref = args[0].as_str("table_ref")?;
            let keys = parse_ident_list(&args[1], "key_cols")?;
            let schema = BitemporalSchema::canonical(keys).map_err(|e| err_host(e.to_string()))?;
            let dialect = parse_dialect_arg(&args[2])?;
            Ok(Val::str(compile_bitemporal_invariants_sql(
                table_ref, &schema, dialect,
            )))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("DqSql.{other}"),
        }),
    }
}

/// Pure-Roc `Projection.*` DSL for declaring offloaded Parquet Materialized Views.
pub fn call_projection(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "rolling_window" => {
            check_arity("Projection.rolling_window", args, 2)?;
            let time_column =
                Ident::parse(args[0].as_str("time_column")?).map_err(|e| err_host(e.to_string()))?;
            let lookback_days =
                u32::try_from(args[1].as_i64("lookback_days")?).map_err(|_| {
                    err_host("Projection.rolling_window lookback_days must be a positive integer")
                })?;
            let w = RollingWindowSpec {
                time_column,
                lookback_days,
                max_staleness_secs: 300,
                completeness: WindowCompleteness::ClosedDaysPlusIntradayWatermark,
            };
            Ok(json_to_val(
                &serde_json::to_value(&w).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "bloom" => {
            check_arity("Projection.bloom", args, 3)?;
            let column =
                Ident::parse(args[0].as_str("column")?).map_err(|e| err_host(e.to_string()))?;
            let fpp_bps = u16::try_from(args[1].as_i64("fpp_bps")?)
                .map_err(|_| err_host("Projection.bloom fpp_bps must fit in u16"))?;
            let ndv = u64::try_from(args[2].as_i64("ndv")?)
                .map_err(|_| err_host("Projection.bloom ndv must be non-negative"))?;
            let bf = BloomFilterColumnSpec {
                column,
                fpp_bps,
                ndv,
            };
            Ok(json_to_val(
                &serde_json::to_value(&bf).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "layout" => {
            check_arity("Projection.layout", args, 1)?;
            let rec = as_rec(&args[0], "Projection.layout")?;
            let sort_keys = rec
                .get("sort_keys")
                .map(|v| parse_ident_list(v, "sort_keys"))
                .transpose()?
                .unwrap_or_default();
            let row_group_rows = rec
                .get("row_group_rows")
                .map(|v| {
                    u32::try_from(v.as_i64("row_group_rows")?)
                        .map_err(|_| err_host("row_group_rows must be positive u32"))
                })
                .transpose()?
                .unwrap_or(32_768);
            let page_index = rec
                .get("page_index")
                .and_then(|v| v.as_bool("page_index").ok())
                .unwrap_or(true);
            let bloom_filters = rec
                .get("bloom_filters")
                .map(|v| {
                    serde_json::from_value::<Vec<BloomFilterColumnSpec>>(val_to_json(v)?)
                        .map_err(|e| err_host(format!("invalid bloom_filters: {e}")))
                })
                .transpose()?
                .unwrap_or_default();
            let clustering = match rec.get("hilbert_columns") {
                Some(v) => ClusteringStrategy::Hilbert {
                    columns: parse_ident_list(v, "hilbert_columns")?,
                },
                None => ClusteringStrategy::Lexicographic,
            };
            let sidecar_point_index = match rec.get("sidecar_key_columns") {
                Some(v) => SidecarIndexSpec::MmapSidecarSst {
                    key_columns: parse_ident_list(v, "sidecar_key_columns")?,
                },
                None => SidecarIndexSpec::None,
            };
            let layout = ParquetLayoutSpec {
                sort_keys,
                clustering,
                row_group_rows,
                page_index,
                bloom_filters,
                sidecar_point_index,
            };
            Ok(json_to_val(
                &serde_json::to_value(&layout).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "jittered_ms" => {
            check_arity("Projection.jittered_ms", args, 2)?;
            let min_ms = u64::try_from(args[0].as_i64("min_ms")?)
                .map_err(|_| err_host("min_ms must be non-negative"))?;
            let max_ms = u64::try_from(args[1].as_i64("max_ms")?)
                .map_err(|_| err_host("max_ms must be non-negative"))?;
            let d = HedgeDelay::JitteredRange { min_ms, max_ms };
            Ok(json_to_val(
                &serde_json::to_value(&d).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "race_both" => {
            check_arity("Projection.race_both", args, 2)?;
            let hedge_delay: HedgeDelay = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(format!("invalid HedgeDelay: {e}")))?;
            let cancel_loser = args[1].as_bool("cancel_loser")?;
            let policy = AccelerationPolicy::RaceBoth {
                hedge_delay,
                cancel_loser,
                winner_criterion: RaceWinnerCriterion::FirstBatchReady,
            };
            Ok(json_to_val(
                &serde_json::to_value(&policy).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "cedar_enforced_shared" => {
            check_arity("Projection.cedar_enforced_shared", args, 2)?;
            let rls_columns = parse_ident_list(&args[0], "rls_columns")?;
            let cls_masked_columns = parse_ident_list(&args[1], "cls_masked_columns")?;
            let sec = ProjectionSecuritySpec::CedarEnforcedShared {
                rls_columns,
                cls_masked_columns,
                require_verified_sync: true,
            };
            Ok(json_to_val(
                &serde_json::to_value(&sec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "spec" => {
            check_arity("Projection.spec", args, 1)?;
            let rec = as_rec(&args[0], "Projection.spec")?;
            let projection_id = ProjectionId::parse(
                rec.get("id")
                    .ok_or_else(|| err_host("Projection.spec requires `id`"))?
                    .as_str("id")?,
            )
            .map_err(|e| err_host(e.to_string()))?;
            let target_namespace = rec
                .get("target")
                .and_then(|v| v.as_str("target").ok())
                .map_or_else(|| format!("dxp_projections.{projection_id}"), str::to_owned);
            let origin_tables: Vec<String> = rec
                .get("origin_tables")
                .ok_or_else(|| err_host("Projection.spec requires `origin_tables`"))?
                .as_list("origin_tables")?
                .iter()
                .map(|v| Ok(v.as_str("origin_table")?.to_owned()))
                .collect::<Result<_, ScriptError>>()?;
            let projected_columns = rec
                .get("projected_columns")
                .map(|v| parse_ident_list(v, "projected_columns"))
                .transpose()?
                .unwrap_or_default();
            let rolling_window = rec
                .get("rolling_window")
                .map(|v| {
                    serde_json::from_value::<RollingWindowSpec>(val_to_json(v)?)
                        .map_err(|e| err_host(format!("invalid rolling_window: {e}")))
                })
                .transpose()?;
            let static_predicates = rec
                .get("static_predicates")
                .map(|v| {
                    v.as_list("static_predicates")?
                        .iter()
                        .map(|item| Ok(item.as_str("static_predicate")?.to_owned()))
                        .collect::<Result<Vec<_>, ScriptError>>()
                })
                .transpose()?
                .unwrap_or_default();
            let physical_layout = rec
                .get("layout")
                .map(|v| {
                    serde_json::from_value::<ParquetLayoutSpec>(val_to_json(v)?)
                        .map_err(|e| err_host(format!("invalid layout: {e}")))
                })
                .transpose()?
                .unwrap_or_default();
            let acceleration = rec
                .get("acceleration")
                .map(|v| {
                    serde_json::from_value::<AccelerationPolicy>(val_to_json(v)?)
                        .map_err(|e| err_host(format!("invalid acceleration policy: {e}")))
                })
                .transpose()?
                .unwrap_or_default();
            let security = rec
                .get("security")
                .map(|v| {
                    serde_json::from_value::<ProjectionSecuritySpec>(val_to_json(v)?)
                        .map_err(|e| err_host(format!("invalid security spec: {e}")))
                })
                .transpose()?
                .unwrap_or_default();
            let read_through = rec
                .get("read_through")
                .map(|v| {
                    serde_json::from_value::<ReadThroughSpec>(val_to_json(v)?)
                        .map_err(|e| err_host(format!("invalid read_through spec: {e}")))
                })
                .transpose()?
                .unwrap_or_default();
            let allow_split_stitch = rec
                .get("allow_split_stitch")
                .and_then(|v| v.as_bool("allow_split_stitch").ok())
                .unwrap_or(false);

            let spec = ParquetProjectionSpec {
                projection_id,
                target_namespace,
                coverage: CoverageSpec {
                    origin_tables,
                    projected_columns,
                    rolling_window,
                    static_predicates,
                },
                physical_layout,
                acceleration,
                security,
                read_through,
                allow_split_stitch,
            };
            spec.validate().map_err(|e| err_host(e.to_string()))?;
            Ok(json_to_val(
                &serde_json::to_value(&spec).map_err(|e| err_host(e.to_string()))?,
            ))
        }
        "validate" => {
            check_arity("Projection.validate", args, 1)?;
            let spec: ParquetProjectionSpec = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host(format!("invalid ParquetProjectionSpec: {e}")))?;
            match spec.validate() {
                Ok(()) => Ok(Val::ok(Val::str(spec.projection_id.as_str()))),
                Err(e) => Ok(Val::err(Val::str(e.to_string()))),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Projection.{other}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use roc_forge_script::{CapabilityProfile, EvalBudget, HostRegistry, ScriptContext};

    use crate::run_script_main;

    #[test]
    fn roc_sql_rel_temporal_model_and_flow_sql_step_execute_natively() {
        let src = r#"
app [main!] { pf: platform "std" }

main! = |_args| {
    as_of = "2026-12-18"
    sec_cte =
        Sql.query("SELECT cusip, sector FROM src.pg_ref.master.security_master WHERE eff <= :d")
        |> Sql.bind("d", Sql.date(as_of))

    flow =
        Flow.start("sql_and_models_demo")
        |> Flow.step("cutoffs", |r| Ok({ as_of: r.as_of, desks: ["US_EQ", "US_RATES"] }))
        |> Flow.sql_step("positions_q", |c|
            Sql.query("SELECT t.desk, SUM(t.notional) AS total_usd FROM ref.stg_trades t JOIN sec s ON t.cusip = s.cusip WHERE t.desk IN (:desks) GROUP BY t.desk")
            |> Sql.with_cte("sec", sec_cte)
            |> Sql.bind("desks", Sql.str_list(c.desks))
        )

    res = Flow.run!(flow, { as_of: as_of })

    has_cte = match res.result {
        Ok(p) => Str.contains(p.rendered_sql, "WITH sec AS")
        Err(_) => False
    }

    rel_q =
        Rel.ref("stg_trades")
        |> Rel.filter_cmp("notional", ">", "min_n")
        |> Rel.group_by(["desk"])
        |> Rel.agg_sum("notional", "total_usd")
        |> Rel.bind("min_n", Sql.f64(1000.0))
        |> Rel.to_sql("datafusion")

    rel_compiled = Sql.compile(rel_q, { dialect: "datafusion" })

    dq_sql = DqSql.compile_fused(
        "wap_stage",
        [
            DqSql.not_null("nn_cusip", "cusip", "critical"),
            DqSql.range("pos_notional", "notional", Some(0.0), None, "critical"),
        ],
        "postgresql",
    )

    {
        flow_status: res.status,
        has_cte: has_cte,
        rel_ok: match rel_compiled { Ok(p) => Str.contains(p.rendered_sql, "SUM"), Err(_) => False },
        dq_ok: match dq_sql { Ok(s) => Str.contains(s, "nn_cusip"), Err(_) => False },
    }
}
"#;
        let out = run_script_main(
            "sql_dsl_demo",
            src,
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::default(),
            None,
        )
        .expect("run_script_main")
        .value
        .to_json();
        assert_eq!(out["flow_status"], "completed");
        assert_eq!(out["has_cte"], true);
        assert_eq!(out["rel_ok"], true);
        assert_eq!(out["dq_ok"], true);
    }

    #[test]
    fn roc_projection_dsl_builds_and_validates_parquet_projection_model() {
        let src = r#"
app [main!] { pf: platform "std" }

main! = |_args| {
    q = Sql.query("SELECT trade_id, as_of_date, symbol, desk, notional_usd FROM src.caspian.trading.trades_10m WHERE status = 'SETTLED'")
    proj = Projection.spec({
        id: "trades_rolling_1y",
        origin_tables: ["caspian.trading.trades_10m"],
        rolling_window: Projection.rolling_window("as_of_date", 365),
        static_predicates: ["status = 'SETTLED'"],
        layout: Projection.layout({
            sort_keys: ["symbol", "as_of_date"],
            row_group_rows: 32768,
            page_index: True,
            bloom_filters: [Projection.bloom("trade_id", 100, 10000000)],
            sidecar_key_columns: ["trade_id"],
        }),
        acceleration: Projection.race_both(Projection.jittered_ms(25, 75), True),
        security: Projection.cedar_enforced_shared(["desk"], []),
    })
    m = Model.define("trades_rolling_1y", {
        query: q,
        materialization: "parquet_projection",
        projection: proj,
    })
    valid = Projection.validate(proj)
    {
        model_id: m.id,
        valid_id: match valid { Ok(id) => id, Err(e) => e },
    }
}
"#;
        let out = run_script_main(
            "projection_dsl_test",
            src,
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::default(),
            None,
        )
        .expect("run_script_main")
        .value
        .to_json();
        assert_eq!(out["model_id"], "trades_rolling_1y");
        assert_eq!(out["valid_id"], "trades_rolling_1y");
    }
}
