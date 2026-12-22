//! Pure Roc 0.1.0 DSL modules for deterministic synthetic test data generation:
//! `Gen.*`, `Corpus.*`, `Guard.*`, `SynthTable.*`, and `Rng.*`, plus the module compiler
//! [`compile_roc_synth_module`] and Tier 2 [`RocEvalHook`] runtime bridge.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_datagen::{
    CellRng, CheckDigitAlg, ColumnGen, CustomRocHook, DEFAULT_MAX_GUARD_ATTEMPTS, DerivedOp,
    EvalContext, FaultConfig, GenError, GuardSpec, NoopRocHook, SynthArrowType, SynthValue,
    TableGenSpec, ValueGen, combine_seed, evaluate_row, get_builtin_corpus, list_builtin_corpora,
    sample_standalone_value,
};
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError,
    ScriptPipeline, ScriptValue,
};
use roc_forge_sql::CalendarRegistry;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::env::{Env, Val};
use crate::eval::{Evaluator, ExpectReport};

const KIND_KEY: &str = "__dxp_synth_kind";
const PAYLOAD_KEY: &str = "spec";

/// Compiled output of evaluating a `.roc` synthetic data generator module.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledRocSynthBundle {
    pub module_name: String,
    pub source: String,
    pub tables: Vec<TableGenSpec>,
    pub value_gens: BTreeMap<String, ValueGen>,
    pub expects_passed: usize,
    pub expects_failed: usize,
}

/// Evaluates and validates a pure Roc 0.1.0 synthetic data generator module, extracting all
/// exported [`TableGenSpec`] virtual tables and named [`ValueGen`] value generators.
pub fn compile_roc_synth_module(
    module_name: &str,
    source: &str,
    budget: EvalBudget,
) -> Result<CompiledRocSynthBundle, String> {
    let authorized = ScriptPipeline::from_source(module_name, source)
        .verify(&ProjectConfig::default(), Int64Mode::Number)
        .map_err(|e| format!("Roc verification failed for `{module_name}`: {e}"))?
        .authorize(CapabilityProfile::Pure)
        .map_err(|e| format!("Roc capability authorization failed for `{module_name}`: {e}"))?;

    let host = HostRegistry::empty();
    let ctx = ScriptContext::default();
    let mut eval = Evaluator::new(&host, &ctx, budget);
    let env = eval
        .load_module(&authorized)
        .map_err(|e| format!("Roc module load failed for `{module_name}`: {e}"))?;

    let mut tables = Vec::new();
    let mut value_gens = BTreeMap::new();

    for (name, val) in env.root_bindings() {
        if let Some(mut tbl) = try_decode_table_spec(&val) {
            tbl.roc_module = Some(module_name.to_owned());
            tbl.roc_source = Some(source.to_owned());
            tbl.validate()
                .map_err(|e| format!("invalid SynthTable `{}`: {e}", tbl.name))?;
            tables.push(tbl);
        } else if let Some(vg) = try_decode_value_gen(&val) {
            value_gens.insert(name, vg);
        }
    }

    let expect_report: ExpectReport = eval
        .run_expects(&authorized)
        .map_err(|e| format!("Roc expect execution failed for `{module_name}`: {e}"))?;
    if !expect_report.is_ok() {
        let failed_msgs: Vec<String> = expect_report
            .results
            .iter()
            .filter(|r| !r.passed)
            .map(|r| {
                format!(
                    "expect #{}: {}",
                    r.index + 1,
                    r.detail.as_deref().unwrap_or("assertion failed")
                )
            })
            .collect();
        return Err(format!(
            "Roc expect assertion(s) failed in `{module_name}`: {}",
            failed_msgs.join("; ")
        ));
    }

    Ok(CompiledRocSynthBundle {
        module_name: module_name.to_owned(),
        source: source.to_owned(),
        tables,
        value_gens,
        expects_passed: expect_report.passed_count(),
        expects_failed: expect_report.failed_count(),
    })
}

/// Tier 2 [`CustomRocHook`] backed by a pre-loaded pure Roc module inside `roc-forge-eval`.
pub struct RocEvalHook<'a> {
    eval: Evaluator<'a>,
    env: Env,
}

impl<'a> RocEvalHook<'a> {
    /// Compiles and pre-loads `authorized` once per scan partition for fast Tier 2 callbacks.
    pub fn from_authorized(
        authorized: &ScriptPipeline<Authorized>,
        host: &'a HostRegistry,
        ctx: &'a ScriptContext,
        budget: EvalBudget,
    ) -> Result<Self, GenError> {
        let mut eval = Evaluator::new(host, ctx, budget);
        let env = eval
            .load_module(authorized)
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: "<module>".to_owned(),
                reason: e.to_string(),
            })?;
        Ok(Self { eval, env })
    }
}

impl CustomRocHook for RocEvalHook<'_> {
    fn call_generator(
        &mut self,
        fn_name: &str,
        seed: i64,
        row_id: i64,
        expected_type: SynthArrowType,
    ) -> Result<SynthValue, GenError> {
        let out = self
            .eval
            .call_function(
                &self.env,
                fn_name,
                &[ScriptValue::I64(seed), ScriptValue::I64(row_id)],
            )
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: e.to_string(),
            })?
            .value;
        script_value_to_synth(&out, expected_type)
    }

    fn call_check_digit(&mut self, fn_name: &str, base: &str) -> Result<String, GenError> {
        let out = self
            .eval
            .call_function(&self.env, fn_name, &[ScriptValue::str(base)])
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: e.to_string(),
            })?
            .value;
        Ok(match out {
            ScriptValue::Str(s) => s.to_string(),
            ScriptValue::I64(n) => n.to_string(),
            other => other.to_string(),
        })
    }

    fn call_guard(&mut self, fn_name: &str, value: &SynthValue) -> Result<bool, GenError> {
        let arg = synth_to_script_value(value);
        let out = self
            .eval
            .call_function(&self.env, fn_name, &[arg])
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: e.to_string(),
            })?
            .value;
        match out {
            ScriptValue::Bool(b) => Ok(b),
            other => Err(GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: format!("guard must return Bool, got {}", other.type_name()),
            }),
        }
    }
}

/// Inline [`CustomRocHook`] used during `Gen.sample_one` / `SynthTable.preview` inside `eval`.
struct ActiveEvalHook<'e, 'a> {
    eval: &'e mut Evaluator<'a>,
    fn_lookup: BTreeMap<String, Val>,
}

impl CustomRocHook for ActiveEvalHook<'_, '_> {
    fn call_generator(
        &mut self,
        fn_name: &str,
        seed: i64,
        row_id: i64,
        expected_type: SynthArrowType,
    ) -> Result<SynthValue, GenError> {
        let callee = self
            .fn_lookup
            .get(fn_name)
            .cloned()
            .ok_or_else(|| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: "function not in active scope (pass closure directly or register in module)".to_owned(),
            })?;
        let out = self
            .eval
            .apply_value(&callee, &[Val::I64(seed), Val::I64(row_id)])
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: e.to_string(),
            })?;
        let sv = out.to_script_value().map_err(|e| GenError::CustomRocFailed {
            fn_name: fn_name.to_owned(),
            reason: e.to_string(),
        })?;
        script_value_to_synth(&sv, expected_type)
    }

    fn call_check_digit(&mut self, fn_name: &str, base: &str) -> Result<String, GenError> {
        let callee = self
            .fn_lookup
            .get(fn_name)
            .cloned()
            .ok_or_else(|| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: "check-digit function not found in active scope".to_owned(),
            })?;
        let out = self
            .eval
            .apply_value(&callee, &[Val::str(base)])
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: e.to_string(),
            })?;
        Ok(out.to_interp_string())
    }

    fn call_guard(&mut self, fn_name: &str, value: &SynthValue) -> Result<bool, GenError> {
        let callee = self
            .fn_lookup
            .get(fn_name)
            .cloned()
            .ok_or_else(|| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: "guard function not found in active scope".to_owned(),
            })?;
        let arg = Val::from_script_value(&synth_to_script_value(value));
        let out = self
            .eval
            .apply_value(&callee, &[arg])
            .map_err(|e| GenError::CustomRocFailed {
                fn_name: fn_name.to_owned(),
                reason: e.to_string(),
            })?;
        out.as_bool(fn_name).map_err(|e| GenError::CustomRocFailed {
            fn_name: fn_name.to_owned(),
            reason: e.to_string(),
        })
    }
}

// ===========================================================================
// Helpers for Encoding/Decoding Generator IR in Roc `Val`
// ===========================================================================

fn err_host(module: &str, func: &str, msg: impl Into<String>) -> ScriptError {
    ScriptError::HostError {
        module: module.to_owned(),
        function: func.to_owned(),
        message: msg.into(),
    }
}

fn expect_arity(callee: &str, args: &[Val], expected: usize) -> Result<(), ScriptError> {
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

fn val_to_json(val: &Val) -> Result<JsonValue, ScriptError> {
    Ok(val.to_script_value()?.to_json())
}

fn json_to_val(j: &JsonValue) -> Val {
    match j {
        JsonValue::Null => Val::Unit,
        JsonValue::Bool(b) => Val::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Val::I64(i)
            } else if let Some(u) = n.as_u64() {
                Val::U64(u)
            } else {
                Val::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        JsonValue::String(s) => Val::str(s.as_str()),
        JsonValue::Array(arr) => Val::list(arr.iter().map(json_to_val).collect()),
        JsonValue::Object(map) => {
            let fields = map
                .iter()
                .map(|(k, v)| (Arc::from(k.as_str()), json_to_val(v)))
                .collect();
            Val::record(fields)
        }
    }
}

fn wrap_ir<T: Serialize>(kind: &str, spec: &T, module: &str, func: &str) -> Result<Val, ScriptError> {
    let payload_json = serde_json::to_string(spec)
        .map_err(|e| err_host(module, func, format!("serialize {kind}: {e}")))?;
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from(KIND_KEY), Val::str(kind));
    rec.insert(Arc::from(PAYLOAD_KEY), Val::str(payload_json));
    Ok(Val::record(rec))
}

fn decode_ir<T: for<'de> Deserialize<'de>>(
    val: &Val,
    expected_kind: &str,
    ctx: &str,
) -> Result<T, ScriptError> {
    let Val::Record(rec) = val else {
        return Err(ScriptError::TypeMismatch {
            expected: expected_kind.to_owned(),
            found: val.type_name().to_owned(),
            context: ctx.to_owned(),
        });
    };
    let kind = rec
        .get(KIND_KEY)
        .and_then(|v| v.as_str(ctx).ok())
        .unwrap_or("");
    if kind != expected_kind {
        return Err(ScriptError::TypeMismatch {
            expected: expected_kind.to_owned(),
            found: format!("Record({kind})"),
            context: ctx.to_owned(),
        });
    }
    let payload = rec
        .get(PAYLOAD_KEY)
        .ok_or_else(|| err_host("Gen", ctx, "missing IR payload"))?
        .as_str(ctx)?;
    serde_json::from_str(payload).map_err(|e| err_host("Gen", ctx, format!("decode {expected_kind}: {e}")))
}

fn try_decode_value_gen(val: &Val) -> Option<ValueGen> {
    decode_ir::<ValueGen>(val, "value_gen", "decode").ok()
}

fn try_decode_table_spec(val: &Val) -> Option<TableGenSpec> {
    decode_ir::<TableGenSpec>(val, "synth_table", "decode").ok()
}

fn extract_fn_name(val: &Val, ctx: &str) -> Result<String, ScriptError> {
    match val {
        Val::Str(s) => Ok(s.to_string()),
        Val::Closure(c) => c.name.clone().ok_or_else(|| {
            err_host(
                "Gen",
                ctx,
                "anonymous closure passed without name; define a top-level Roc function or pass its name as Str",
            )
        }),
        other => Err(ScriptError::TypeMismatch {
            expected: "Function or Str".to_owned(),
            found: other.type_name().to_owned(),
            context: ctx.to_owned(),
        }),
    }
}

fn parse_arrow_type(raw: &str) -> Result<SynthArrowType, ScriptError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "i64" | "int64" | "int" => Ok(SynthArrowType::Int64),
        "f64" | "float64" | "float" => Ok(SynthArrowType::Float64),
        "bool" | "boolean" => Ok(SynthArrowType::Boolean),
        "str" | "utf8" | "string" => Ok(SynthArrowType::Utf8),
        "date" | "date32" => Ok(SynthArrowType::Date32),
        "timestamp" | "timestamp_ms" => Ok(SynthArrowType::TimestampMs),
        other => Err(err_host(
            "Gen",
            "arrow_type",
            format!("unsupported Arrow type `{other}` (expected i64, f64, bool, str, date, timestamp_ms)"),
        )),
    }
}

fn synth_to_script_value(val: &SynthValue) -> ScriptValue {
    match val {
        SynthValue::Null => ScriptValue::Unit,
        SynthValue::Int64(n) => ScriptValue::I64(*n),
        SynthValue::Float64(f) => ScriptValue::F64(*f),
        SynthValue::Bool(b) => ScriptValue::Bool(*b),
        SynthValue::Str(s) => ScriptValue::str(s.as_str()),
        SynthValue::Date32(d) => ScriptValue::str(roc_forge_datagen::ir::format_epoch_days(*d)),
        SynthValue::TimestampMs(ms) => ScriptValue::I64(*ms),
    }
}

fn script_value_to_synth(sv: &ScriptValue, expected: SynthArrowType) -> Result<SynthValue, GenError> {
    match (expected, sv) {
        (_, ScriptValue::Unit) => Ok(SynthValue::Null),
        (SynthArrowType::Int64, ScriptValue::I64(n)) => Ok(SynthValue::Int64(*n)),
        (SynthArrowType::Int64, ScriptValue::U64(n)) => {
            Ok(SynthValue::Int64(i64::try_from(*n).unwrap_or(i64::MAX)))
        }
        (SynthArrowType::Float64, ScriptValue::F64(f)) => Ok(SynthValue::Float64(*f)),
        #[allow(clippy::cast_precision_loss)]
        (SynthArrowType::Float64, ScriptValue::I64(n)) => Ok(SynthValue::Float64(*n as f64)),
        (SynthArrowType::Boolean, ScriptValue::Bool(b)) => Ok(SynthValue::Bool(*b)),
        (SynthArrowType::Utf8, ScriptValue::Str(s)) => Ok(SynthValue::Str(s.to_string())),
        (SynthArrowType::Utf8, other) => Ok(SynthValue::Str(other.to_string())),
        (SynthArrowType::Date32, ScriptValue::Str(s)) => {
            let dt = roc_forge_sql::SimpleDate::parse(s)
                .map_err(|e| GenError::InvalidSpec(e.to_string()))?;
            Ok(SynthValue::Date32(
                roc_forge_datagen::ir::simple_date_to_epoch_days(dt),
            ))
        }
        (SynthArrowType::Date32, ScriptValue::I64(d)) => {
            Ok(SynthValue::Date32(i32::try_from(*d).unwrap_or(0)))
        }
        (SynthArrowType::TimestampMs, ScriptValue::I64(ms)) => Ok(SynthValue::TimestampMs(*ms)),
        (ty, other) => Err(GenError::CustomRocFailed {
            fn_name: "custom_fn".to_owned(),
            reason: format!("expected {ty:?}, got {}", other.type_name()),
        }),
    }
}

fn val_to_synth_val(v: &Val) -> (SynthValue, SynthArrowType) {
    match v {
        Val::I64(n) => (SynthValue::Int64(*n), SynthArrowType::Int64),
        Val::U64(n) => (
            SynthValue::Int64(i64::try_from(*n).unwrap_or(i64::MAX)),
            SynthArrowType::Int64,
        ),
        Val::F64(f) => (SynthValue::Float64(*f), SynthArrowType::Float64),
        Val::Bool(b) => (SynthValue::Bool(*b), SynthArrowType::Boolean),
        Val::Str(s) => (SynthValue::Str(s.to_string()), SynthArrowType::Utf8),
        _ => (SynthValue::Null, SynthArrowType::Utf8),
    }
}

fn as_u64_seed(v: &Val, ctx: &str) -> Result<u64, ScriptError> {
    match v {
        Val::U64(u) => Ok(*u),
        Val::I64(i) => Ok(u64::from_ne_bytes(i.to_ne_bytes())),
        other => Err(ScriptError::TypeMismatch {
            expected: "Int (seed)".to_owned(),
            found: other.type_name().to_owned(),
            context: ctx.to_owned(),
        }),
    }
}

fn parse_optional_decimals(args: &[Val], idx: usize, ctx: &str) -> Result<Option<u32>, ScriptError> {
    match args.get(idx) {
        None => Ok(None),
        Some(v) => Ok(Some(
            u32::try_from(v.as_i64(ctx)?.clamp(0, 10)).unwrap_or(2),
        )),
    }
}

// ===========================================================================
// 1. `Gen.*` Value Generator Combinator DSL
// ===========================================================================

/// Dispatches `Gen.<func>(...)` calls in pure Roc 0.1.0.
pub fn call_gen(eval: &mut Evaluator<'_>, func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    let wrap = |vg: ValueGen| wrap_ir("value_gen", &vg, "Gen", func);
    match func {
        "constant" => {
            expect_arity("Gen.constant", args, 1)?;
            let (value, arrow_type) = val_to_synth_val(&args[0]);
            wrap(ValueGen::Constant { value, arrow_type })
        }
        "seq_id" => {
            if !(1..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (prefix [, width [, start]])"));
            }
            let prefix = args[0].as_str("Gen.seq_id prefix")?.to_owned();
            let width = args
                .get(1)
                .map(|v| v.as_i64("Gen.seq_id width"))
                .transpose()?
                .map_or(8, |w| usize::try_from(w.clamp(1, 32)).unwrap_or(8));
            let start = args
                .get(2)
                .map(|v| v.as_i64("Gen.seq_id start"))
                .transpose()?
                .map_or(1, |s| u64::try_from(s.max(0)).unwrap_or(1));
            wrap(ValueGen::SeqId {
                prefix,
                width,
                start,
            })
        }
        "seq_int" => {
            expect_arity("Gen.seq_int", args, 2)?;
            wrap(ValueGen::SeqInt {
                start: args[0].as_i64("Gen.seq_int start")?,
                step: args[1].as_i64("Gen.seq_int step")?,
            })
        }
        "int_range" => {
            expect_arity("Gen.int_range", args, 2)?;
            wrap(ValueGen::IntRange {
                min: args[0].as_i64("Gen.int_range min")?,
                max: args[1].as_i64("Gen.int_range max")?,
            })
        }
        "float_range" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (min, max [, decimals])"));
            }
            wrap(ValueGen::FloatRange {
                min: args[0].as_f64("Gen.float_range min")?,
                max: args[1].as_f64("Gen.float_range max")?,
                decimals: parse_optional_decimals(args, 2, "Gen.float_range decimals")?,
            })
        }
        "normal" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (mean, stddev [, decimals])"));
            }
            wrap(ValueGen::Normal {
                mean: args[0].as_f64("Gen.normal mean")?,
                stddev: args[1].as_f64("Gen.normal stddev")?,
                decimals: parse_optional_decimals(args, 2, "Gen.normal decimals")?,
            })
        }
        "lognormal" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (mu, sigma [, decimals])"));
            }
            wrap(ValueGen::LogNormal {
                mu: args[0].as_f64("Gen.lognormal mu")?,
                sigma: args[1].as_f64("Gen.lognormal sigma")?,
                decimals: parse_optional_decimals(args, 2, "Gen.lognormal decimals")?,
            })
        }
        "gbm_price" => {
            if !(3..=5).contains(&args.len()) {
                return Err(err_host(
                    "Gen",
                    func,
                    "expects (start_price, annual_drift, annual_vol [, dt_days [, decimals]])",
                ));
            }
            let dt_days = args
                .get(3)
                .map(|v| v.as_f64("Gen.gbm_price dt_days"))
                .transpose()?
                .unwrap_or(1.0);
            wrap(ValueGen::GbmPrice {
                start_price: args[0].as_f64("Gen.gbm_price start_price")?,
                annual_drift: args[1].as_f64("Gen.gbm_price annual_drift")?,
                annual_vol: args[2].as_f64("Gen.gbm_price annual_vol")?,
                dt_days,
                decimals: parse_optional_decimals(args, 4, "Gen.gbm_price decimals")?,
            })
        }
        "yield_curve" => {
            if !(3..=6).contains(&args.len()) {
                return Err(err_host(
                    "Gen",
                    func,
                    "expects (tenor_col, short_rate, long_rate [, curvature [, spread_bps_vol [, decimals]]])",
                ));
            }
            let tc_raw = args[0].as_str("Gen.yield_curve tenor_col")?.trim();
            let tenor_col = if tc_raw.is_empty() {
                None
            } else {
                Some(tc_raw.to_owned())
            };
            let curvature = args
                .get(3)
                .map(|v| v.as_f64("Gen.yield_curve curvature"))
                .transpose()?
                .unwrap_or(0.35);
            let spread_bps_vol = args
                .get(4)
                .map(|v| v.as_f64("Gen.yield_curve spread_bps_vol"))
                .transpose()?
                .unwrap_or(12.0);
            wrap(ValueGen::YieldCurve {
                tenor_col,
                short_rate: args[1].as_f64("Gen.yield_curve short_rate")?,
                long_rate: args[2].as_f64("Gen.yield_curve long_rate")?,
                curvature,
                spread_bps_vol,
                decimals: parse_optional_decimals(args, 5, "Gen.yield_curve decimals")?,
            })
        }
        "round" => {
            expect_arity("Gen.round", args, 2)?;
            let mut inner: ValueGen = decode_ir(&args[0], "value_gen", "Gen.round")?;
            let dec = u32::try_from(args[1].as_i64("Gen.round decimals")?.clamp(0, 10)).unwrap_or(2);
            match &mut inner {
                ValueGen::FloatRange { decimals, .. }
                | ValueGen::Normal { decimals, .. }
                | ValueGen::LogNormal { decimals, .. }
                | ValueGen::GbmPrice { decimals, .. }
                | ValueGen::YieldCurve { decimals, .. }
                | ValueGen::Derived { decimals, .. } => *decimals = Some(dec),
                _ => {}
            }
            wrap(inner)
        }
        "bool" => {
            let p = if args.is_empty() {
                0.5
            } else {
                args[0].as_f64("Gen.bool prob")?
            };
            wrap(ValueGen::Bool { true_prob: p })
        }
        "uuid" => {
            expect_arity("Gen.uuid", args, 0)?;
            wrap(ValueGen::UuidV4)
        }
        "timestamp_ms" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (base_ms, step_ms [, jitter_ms])"));
            }
            wrap(ValueGen::TimestampMs {
                base_ms: args[0].as_i64("Gen.timestamp_ms base_ms")?,
                step_ms: args[1].as_i64("Gen.timestamp_ms step_ms")?,
                jitter_ms: args
                    .get(2)
                    .map(|v| v.as_i64("Gen.timestamp_ms jitter_ms"))
                    .transpose()?
                    .unwrap_or(0),
            })
        }
        "date_range" => {
            expect_arity("Gen.date_range", args, 2)?;
            wrap(ValueGen::DateRange {
                start_date: args[0].as_str("Gen.date_range start")?.to_owned(),
                end_date: args[1].as_str("Gen.date_range end")?.to_owned(),
            })
        }
        "trading_day" => {
            expect_arity("Gen.trading_day", args, 3)?;
            wrap(ValueGen::TradingDay {
                venue: args[0].as_str("Gen.trading_day venue")?.to_owned(),
                start_date: args[1].as_str("Gen.trading_day start")?.to_owned(),
                end_date: args[2].as_str("Gen.trading_day end")?.to_owned(),
            })
        }
        "calendar_holiday" => {
            if !(3..=4).contains(&args.len()) {
                return Err(err_host(
                    "Gen",
                    func,
                    "expects (venue, start_date, end_date [, field])",
                ));
            }
            let field = args
                .get(3)
                .map(|v| v.as_str("Gen.calendar_holiday field"))
                .transpose()?
                .unwrap_or("name")
                .to_owned();
            wrap(ValueGen::CalendarHoliday {
                venue: args[0].as_str("Gen.calendar_holiday venue")?.to_owned(),
                start_date: args[1].as_str("Gen.calendar_holiday start")?.to_owned(),
                end_date: args[2].as_str("Gen.calendar_holiday end")?.to_owned(),
                field,
            })
        }
        "add_trading_days" => {
            expect_arity("Gen.add_trading_days", args, 3)?;
            let off = i32::try_from(args[2].as_i64("Gen.add_trading_days offset")?)
                .map_err(|_| err_host("Gen", func, "offset out of i32 range"))?;
            wrap(ValueGen::AddTradingDays {
                venue: args[0].as_str("Gen.add_trading_days venue")?.to_owned(),
                date_col: args[1].as_str("Gen.add_trading_days date_col")?.to_owned(),
                offset_days: off,
            })
        }
        "one_of" | "cat" => {
            expect_arity("Gen.one_of", args, 1)?;
            let xs = args[0].as_list("Gen.one_of list")?;
            let values = xs
                .iter()
                .map(|v| v.as_str("Gen.one_of item").map(str::to_owned))
                .collect::<Result<Vec<_>, _>>()?;
            wrap(ValueGen::OneOf { values })
        }
        "weighted_cat" => {
            expect_arity("Gen.weighted_cat", args, 1)?;
            let xs = args[0].as_list("Gen.weighted_cat list")?;
            let mut items = Vec::with_capacity(xs.len());
            for item in xs {
                match item {
                    Val::Tuple(t) if t.len() == 2 => {
                        items.push((
                            t[0].as_str("Gen.weighted_cat label")?.to_owned(),
                            t[1].as_f64("Gen.weighted_cat weight")?,
                        ));
                    }
                    Val::Record(rec) => {
                        let label = rec
                            .get("value")
                            .or_else(|| rec.get("label"))
                            .ok_or_else(|| err_host("Gen", func, "item missing `value` field"))?
                            .as_str("Gen.weighted_cat value")?
                            .to_owned();
                        let weight = rec
                            .get("weight")
                            .ok_or_else(|| err_host("Gen", func, "item missing `weight` field"))?
                            .as_f64("Gen.weighted_cat weight")?;
                        items.push((label, weight));
                    }
                    other => {
                        return Err(ScriptError::TypeMismatch {
                            expected: "(Str, Num) tuple".to_owned(),
                            found: other.type_name().to_owned(),
                            context: "Gen.weighted_cat".to_owned(),
                        });
                    }
                }
            }
            wrap(ValueGen::WeightedCat { items })
        }
        "corpus" => {
            if args.len() == 1 {
                if let Val::Str(name) = &args[0] {
                    return wrap(ValueGen::CorpusField {
                        corpus: name.to_string(),
                        field: None,
                        weighted: true,
                        group: None,
                        filter_col: None,
                        filter_field: None,
                    });
                }
                let Val::Record(rec) = &args[0] else {
                    return Err(err_host("Gen", func, "expects corpus name Str or config Record"));
                };
                let corpus = rec
                    .get("name")
                    .ok_or_else(|| err_host("Gen", func, "missing `name`"))?
                    .as_str("Gen.corpus name")?
                    .to_owned();
                let field = rec
                    .get("field")
                    .map(|v| v.as_str("Gen.corpus field").map(str::to_owned))
                    .transpose()?;
                let weighted = rec
                    .get("weighted")
                    .map(|v| v.as_bool("Gen.corpus weighted"))
                    .transpose()?
                    .unwrap_or(true);
                let group = rec
                    .get("group")
                    .map(|v| v.as_str("Gen.corpus group").map(str::to_owned))
                    .transpose()?;
                let filter_col = rec
                    .get("filter_col")
                    .map(|v| v.as_str("Gen.corpus filter_col").map(str::to_owned))
                    .transpose()?;
                let filter_field = rec
                    .get("filter_field")
                    .map(|v| v.as_str("Gen.corpus filter_field").map(str::to_owned))
                    .transpose()?;
                return wrap(ValueGen::CorpusField {
                    corpus,
                    field,
                    weighted,
                    group,
                    filter_col,
                    filter_field,
                });
            }
            if args.len() == 2 {
                return wrap(ValueGen::CorpusField {
                    corpus: args[0].as_str("Gen.corpus name")?.to_owned(),
                    field: Some(args[1].as_str("Gen.corpus field")?.to_owned()),
                    weighted: true,
                    group: None,
                    filter_col: None,
                    filter_field: None,
                });
            }
            Err(err_host("Gen", func, "expects (name [, field]) or (config_record)"))
        }
        "field" => {
            expect_arity("Gen.field", args, 2)?;
            let mut vg: ValueGen = decode_ir(&args[0], "value_gen", "Gen.field")?;
            let fld = args[1].as_str("Gen.field name")?.to_owned();
            match &mut vg {
                ValueGen::CorpusField { field, .. } => *field = Some(fld),
                ValueGen::CalendarHoliday { field, .. } => *field = fld,
                _ => {
                    return Err(err_host(
                        "Gen",
                        func,
                        "Gen.field only applies to Corpus or CalendarHoliday generators",
                    ));
                }
            }
            wrap(vg)
        }
        "in_group" => {
            expect_arity("Gen.in_group", args, 2)?;
            let mut vg: ValueGen = decode_ir(&args[0], "value_gen", "Gen.in_group")?;
            let grp = args[1].as_str("Gen.in_group group")?.to_owned();
            if let ValueGen::CorpusField { group, .. } = &mut vg {
                *group = Some(grp);
            }
            wrap(vg)
        }
        "pattern" => {
            expect_arity("Gen.pattern", args, 1)?;
            wrap(ValueGen::Pattern {
                pattern: args[0].as_str("Gen.pattern")?.to_owned(),
            })
        }
        "with_check_digit" => {
            expect_arity("Gen.with_check_digit", args, 2)?;
            let base: ValueGen = decode_ir(&args[0], "value_gen", "Gen.with_check_digit")?;
            match &args[1] {
                Val::Str(s) if CheckDigitAlg::parse(s).is_some() => wrap(ValueGen::WithCheckDigit {
                    base: Box::new(base),
                    alg: CheckDigitAlg::parse(s).unwrap(),
                }),
                other => {
                    let fn_name = extract_fn_name(other, "Gen.with_check_digit")?;
                    wrap(ValueGen::WithRocCheckDigit {
                        base: Box::new(base),
                        fn_name,
                    })
                }
            }
        }
        "us_zip" => {
            let plus4 = args
                .first()
                .map(|v| v.as_bool("Gen.us_zip plus4"))
                .transpose()?
                .unwrap_or(false);
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::UsZip {
                    state_col: None,
                    plus4,
                }),
                guard: GuardSpec::UsZipValid,
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "us_zip_for_state" => {
            if !(1..=2).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (state_col [, plus4])"));
            }
            let state_col = args[0].as_str("Gen.us_zip_for_state state_col")?.to_owned();
            let plus4 = args
                .get(1)
                .map(|v| v.as_bool("Gen.us_zip_for_state plus4"))
                .transpose()?
                .unwrap_or(false);
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::UsZip {
                    state_col: Some(state_col),
                    plus4,
                }),
                guard: GuardSpec::UsZipValid,
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "cusip" => {
            let issuer_col = args
                .first()
                .map(|v| v.as_str("Gen.cusip issuer_col").map(str::to_owned))
                .transpose()?;
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::Cusip { issuer_col }),
                guard: GuardSpec::CheckDigit {
                    alg: CheckDigitAlg::CusipMod10,
                },
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "isin" => {
            let country_col = args
                .first()
                .map(|v| v.as_str("Gen.isin country_col").map(str::to_owned))
                .transpose()?;
            let cusip_col = args
                .get(1)
                .map(|v| v.as_str("Gen.isin cusip_col").map(str::to_owned))
                .transpose()?;
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::Isin {
                    country_col,
                    cusip_col,
                }),
                guard: GuardSpec::CheckDigit {
                    alg: CheckDigitAlg::IsinMod10,
                },
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "sedol" => {
            expect_arity("Gen.sedol", args, 0)?;
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::Sedol),
                guard: GuardSpec::CheckDigit {
                    alg: CheckDigitAlg::SedolMod10,
                },
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "lei" => {
            expect_arity("Gen.lei", args, 0)?;
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::Lei),
                guard: GuardSpec::CheckDigit {
                    alg: CheckDigitAlg::LeiMod97,
                },
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "luhn" => {
            expect_arity("Gen.luhn", args, 2)?;
            let prefix = args[0].as_str("Gen.luhn prefix")?.to_owned();
            let total_len = usize::try_from(args[1].as_i64("Gen.luhn total_len")?.clamp(2, 32))
                .unwrap_or(16);
            wrap(ValueGen::Guarded {
                inner: Box::new(ValueGen::Luhn { prefix, total_len }),
                guard: GuardSpec::CheckDigit {
                    alg: CheckDigitAlg::LuhnMod10,
                },
                max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
            })
        }
        "template" => {
            expect_arity("Gen.template", args, 1)?;
            wrap(ValueGen::Template {
                template: args[0].as_str("Gen.template")?.to_owned(),
            })
        }
        "switch" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host(
                    "Gen",
                    func,
                    "expects (source_col, [(key, gen), ...] [, default_gen])",
                ));
            }
            let source_col = args[0].as_str("Gen.switch source_col")?.to_owned();
            let list = args[1].as_list("Gen.switch cases")?;
            let mut cases = Vec::with_capacity(list.len());
            for item in list {
                let Val::Tuple(t) = item else {
                    return Err(err_host("Gen", func, "each switch case must be a (key, gen) tuple"));
                };
                if t.len() != 2 {
                    return Err(err_host("Gen", func, "each switch case must have 2 elements"));
                }
                let k = t[0].as_str("Gen.switch case key")?.to_owned();
                let g: ValueGen = decode_ir(&t[1], "value_gen", "Gen.switch case gen")?;
                cases.push((k, g));
            }
            let default_gen = if let Some(def_v) = args.get(2) {
                decode_ir::<ValueGen>(def_v, "value_gen", "Gen.switch default")?
            } else {
                cases
                    .first()
                    .map(|(_, g)| g.clone())
                    .ok_or_else(|| err_host("Gen", func, "switch needs at least one case or default"))?
            };
            wrap(ValueGen::Switch {
                source_col,
                cases,
                default_gen: Box::new(default_gen),
            })
        }
        "derived_mul" | "derived_add" | "derived_sub" | "derived_div" | "derived_bps"
        | "derived_concat" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (col_a, col_b [, decimals])"));
            }
            let op = match func {
                "derived_mul" => DerivedOp::Mul,
                "derived_add" => DerivedOp::Add,
                "derived_sub" => DerivedOp::Sub,
                "derived_div" => DerivedOp::Div,
                "derived_bps" => DerivedOp::Bps,
                _ => DerivedOp::Concat,
            };
            let col_a = args[0].as_str("Gen.derived col_a")?.to_owned();
            let (col_b, const_b) = match &args[1] {
                Val::Str(s) => (Some(s.to_string()), None),
                other => (None, Some(other.as_f64("Gen.derived const_b")?)),
            };
            let decimals = parse_optional_decimals(args, 2, "Gen.derived decimals")?;
            wrap(ValueGen::Derived {
                op,
                col_a,
                col_b,
                const_b,
                decimals,
            })
        }
        "fk" => {
            expect_arity("Gen.fk", args, 1)?;
            let target = args[0].as_str("Gen.fk target")?;
            let (pt, pc) = target
                .split_once('.')
                .ok_or_else(|| err_host("Gen", func, "fk target must be `parent_table.parent_col`"))?;
            wrap(ValueGen::ForeignKey {
                parent_table: pt.to_owned(),
                parent_col: pc.to_owned(),
                zipf_alpha: None,
            })
        }
        "fk_zipf" => {
            expect_arity("Gen.fk_zipf", args, 2)?;
            let target = args[0].as_str("Gen.fk_zipf target")?;
            let (pt, pc) = target
                .split_once('.')
                .ok_or_else(|| err_host("Gen", func, "fk_zipf target must be `parent_table.parent_col`"))?;
            let alpha = args[1].as_f64("Gen.fk_zipf alpha")?;
            wrap(ValueGen::ForeignKey {
                parent_table: pt.to_owned(),
                parent_col: pc.to_owned(),
                zipf_alpha: Some(alpha),
            })
        }
        "nullable" => {
            expect_arity("Gen.nullable", args, 2)?;
            let null_prob = args[0].as_f64("Gen.nullable prob")?;
            let inner: ValueGen = decode_ir(&args[1], "value_gen", "Gen.nullable inner")?;
            wrap(ValueGen::Nullable {
                null_prob,
                inner: Box::new(inner),
            })
        }
        "with_guard" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host(
                    "Gen",
                    func,
                    "expects (gen, guard_spec [, max_attempts])",
                ));
            }
            let inner: ValueGen = decode_ir(&args[0], "value_gen", "Gen.with_guard inner")?;
            let guard: GuardSpec = match &args[1] {
                Val::Closure(_) => GuardSpec::RocFn {
                    fn_name: extract_fn_name(&args[1], "Gen.with_guard")?,
                },
                other => decode_ir(other, "guard_spec", "Gen.with_guard guard")?,
            };
            let max_attempts = args
                .get(2)
                .map(|v| v.as_i64("Gen.with_guard max_attempts"))
                .transpose()?
                .map_or(DEFAULT_MAX_GUARD_ATTEMPTS, |n| {
                    u32::try_from(n.clamp(1, 1024)).unwrap_or(DEFAULT_MAX_GUARD_ATTEMPTS)
                });
            wrap(ValueGen::Guarded {
                inner: Box::new(inner),
                guard,
                max_attempts,
            })
        }
        "custom_fn" => {
            expect_arity("Gen.custom_fn", args, 2)?;
            let fn_name = extract_fn_name(&args[0], "Gen.custom_fn")?;
            let arrow_type = parse_arrow_type(args[1].as_str("Gen.custom_fn arrow_type")?)?;
            wrap(ValueGen::CustomRocFn {
                fn_name,
                arrow_type,
            })
        }
        "sample_one" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("Gen", func, "expects (gen, seed [, row_index])"));
            }
            let vg: ValueGen = decode_ir(&args[0], "value_gen", "Gen.sample_one")?;
            let seed = as_u64_seed(&args[1], "Gen.sample_one seed")?;
            let row_idx = args
                .get(2)
                .map(|v| v.as_i64("Gen.sample_one row_index"))
                .transpose()?
                .map_or(0, |i| u64::try_from(i.max(0)).unwrap_or(0));
            let cals = CalendarRegistry::with_standard_markets();
            let fk = BTreeMap::new();
            let faults = FaultConfig::default();
            let mut ctx = EvalContext::new(seed, &cals, &fk, &faults);
            let val = if vg.uses_custom_roc() {
                let mut hook = ActiveEvalHook {
                    eval,
                    fn_lookup: BTreeMap::new(),
                };
                sample_standalone_value("sample", &vg, seed, row_idx, &mut ctx, &mut hook)
            } else {
                let mut hook = NoopRocHook;
                sample_standalone_value("sample", &vg, seed, row_idx, &mut ctx, &mut hook)
            }
            .map_err(|e| err_host("Gen", func, e.to_string()))?;
            Ok(Val::from_script_value(&synth_to_script_value(&val)))
        }
        "sample_many" => {
            expect_arity("Gen.sample_many", args, 3)?;
            let vg: ValueGen = decode_ir(&args[0], "value_gen", "Gen.sample_many")?;
            let count = usize::try_from(args[1].as_i64("Gen.sample_many count")?.clamp(0, 10_000))
                .unwrap_or(0);
            let seed = as_u64_seed(&args[2], "Gen.sample_many seed")?;
            let cals = CalendarRegistry::with_standard_markets();
            let fk = BTreeMap::new();
            let faults = FaultConfig::default();
            let mut ctx = EvalContext::new(seed, &cals, &fk, &faults);
            let mut hook = NoopRocHook;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let val = sample_standalone_value(
                    "sample",
                    &vg,
                    seed,
                    u64::try_from(i).unwrap_or(0),
                    &mut ctx,
                    &mut hook,
                )
                .map_err(|e| err_host("Gen", func, e.to_string()))?;
                out.push(Val::from_script_value(&synth_to_script_value(&val)));
            }
            Ok(Val::list(out))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Gen.{func}"),
        }),
    }
}

// ===========================================================================
// 2. `Corpus.*` Static Reference Data Helpers
// ===========================================================================

/// Dispatches `Corpus.<func>(...)` calls in pure Roc 0.1.0.
pub fn call_corpus(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "list" => {
            expect_arity("Corpus.list", args, 0)?;
            let info = list_builtin_corpora();
            let j = serde_json::to_value(&info)
                .map_err(|e| err_host("Corpus", func, e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "info" => {
            expect_arity("Corpus.info", args, 1)?;
            let name = args[0].as_str("Corpus.info name")?;
            let corpus = get_builtin_corpus(name)
                .ok_or_else(|| err_host("Corpus", func, format!("unknown corpus `{name}`")))?;
            let j = serde_json::to_value(&corpus.info)
                .map_err(|e| err_host("Corpus", func, e.to_string()))?;
            Ok(json_to_val(&j))
        }
        other => {
            // Convenience shorthand: `Corpus.us_states()` or `Corpus.securities("ticker", "sec_grp")`
            if get_builtin_corpus(other).is_none() {
                return Err(ScriptError::UndefinedSymbol {
                    name: format!("Corpus.{other}"),
                });
            }
            let field = args
                .first()
                .map(|v| v.as_str("Corpus field").map(str::to_owned))
                .transpose()?;
            let group = args
                .get(1)
                .map(|v| v.as_str("Corpus group").map(str::to_owned))
                .transpose()?;
            let vg = ValueGen::CorpusField {
                corpus: other.to_owned(),
                field,
                weighted: true,
                group,
                filter_col: None,
                filter_field: None,
            };
            wrap_ir("value_gen", &vg, "Corpus", other)
        }
    }
}

// ===========================================================================
// 3. `Guard.*` Validation Guard Combinators
// ===========================================================================

/// Dispatches `Guard.<func>(...)` calls in pure Roc 0.1.0.
pub fn call_guard(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    let wrap = |g: GuardSpec| wrap_ir("guard_spec", &g, "Guard", func);
    match func {
        "regex" => {
            expect_arity("Guard.regex", args, 1)?;
            wrap(GuardSpec::Regex {
                pattern: args[0].as_str("Guard.regex")?.to_owned(),
            })
        }
        "not_in" => {
            expect_arity("Guard.not_in", args, 1)?;
            let xs = args[0].as_list("Guard.not_in list")?;
            let disallowed = xs
                .iter()
                .map(|v| v.as_str("Guard.not_in item").map(str::to_owned))
                .collect::<Result<Vec<_>, _>>()?;
            wrap(GuardSpec::NotIn { disallowed })
        }
        "range" => {
            expect_arity("Guard.range", args, 2)?;
            wrap(GuardSpec::Range {
                min: args[0].as_f64("Guard.range min")?,
                max: args[1].as_f64("Guard.range max")?,
            })
        }
        "cusip" => {
            expect_arity("Guard.cusip", args, 0)?;
            wrap(GuardSpec::CheckDigit {
                alg: CheckDigitAlg::CusipMod10,
            })
        }
        "isin" => {
            expect_arity("Guard.isin", args, 0)?;
            wrap(GuardSpec::CheckDigit {
                alg: CheckDigitAlg::IsinMod10,
            })
        }
        "sedol" => {
            expect_arity("Guard.sedol", args, 0)?;
            wrap(GuardSpec::CheckDigit {
                alg: CheckDigitAlg::SedolMod10,
            })
        }
        "lei" => {
            expect_arity("Guard.lei", args, 0)?;
            wrap(GuardSpec::CheckDigit {
                alg: CheckDigitAlg::LeiMod97,
            })
        }
        "luhn" => {
            expect_arity("Guard.luhn", args, 0)?;
            wrap(GuardSpec::CheckDigit {
                alg: CheckDigitAlg::LuhnMod10,
            })
        }
        "us_zip" => {
            expect_arity("Guard.us_zip", args, 0)?;
            wrap(GuardSpec::UsZipValid)
        }
        "is_trading_day" => {
            expect_arity("Guard.is_trading_day", args, 1)?;
            wrap(GuardSpec::IsTradingDay {
                venue: args[0].as_str("Guard.is_trading_day venue")?.to_owned(),
            })
        }
        "prefix" | "not_prefix" => {
            expect_arity("Guard.prefix", args, 1)?;
            let xs = args[0].as_list("Guard.prefix list")?;
            let prefixes = xs
                .iter()
                .map(|v| v.as_str("Guard.prefix item").map(str::to_owned))
                .collect::<Result<Vec<_>, _>>()?;
            wrap(GuardSpec::Prefix {
                prefixes,
                negate: func == "not_prefix",
            })
        }
        "all" | "any" => {
            expect_arity("Guard.all/any", args, 1)?;
            let xs = args[0].as_list("Guard list")?;
            let guards = xs
                .iter()
                .map(|v| decode_ir::<GuardSpec>(v, "guard_spec", "Guard.all/any"))
                .collect::<Result<Vec<_>, _>>()?;
            if func == "all" {
                wrap(GuardSpec::All { guards })
            } else {
                wrap(GuardSpec::Any { guards })
            }
        }
        "roc_fn" => {
            expect_arity("Guard.roc_fn", args, 1)?;
            let fn_name = extract_fn_name(&args[0], "Guard.roc_fn")?;
            wrap(GuardSpec::RocFn { fn_name })
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Guard.{func}"),
        }),
    }
}

// ===========================================================================
// 4. `SynthTable.*` Virtual Table Blueprint DSL
// ===========================================================================

/// Dispatches `SynthTable.<func>(...)` calls in pure Roc 0.1.0.
pub fn call_synth_table(
    _eval: &mut Evaluator<'_>,
    func: &str,
    args: &[Val],
) -> Result<Val, ScriptError> {
    match func {
        "col" => {
            expect_arity("SynthTable.col", args, 2)?;
            let col = ColumnGen {
                name: args[0].as_str("SynthTable.col name")?.to_owned(),
                generator: decode_ir(&args[1], "value_gen", "SynthTable.col generator")?,
                arrow_type_override: None,
            };
            wrap_ir("column_gen", &col, "SynthTable", func)
        }
        "col_typed" => {
            expect_arity("SynthTable.col_typed", args, 3)?;
            let col = ColumnGen {
                name: args[0].as_str("SynthTable.col_typed name")?.to_owned(),
                generator: decode_ir(&args[1], "value_gen", "SynthTable.col_typed generator")?,
                arrow_type_override: Some(parse_arrow_type(
                    args[2].as_str("SynthTable.col_typed type")?,
                )?),
            };
            wrap_ir("column_gen", &col, "SynthTable", func)
        }
        "define" => {
            expect_arity("SynthTable.define", args, 1)?;
            let Val::Record(rec) = &args[0] else {
                return Err(err_host("SynthTable", func, "expects a table config Record"));
            };
            let name = rec
                .get("name")
                .ok_or_else(|| err_host("SynthTable", func, "missing `name`"))?
                .as_str("SynthTable.define name")?
                .to_owned();
            let description = rec
                .get("description")
                .map(|v| v.as_str("SynthTable.define description").map(str::to_owned))
                .transpose()?
                .unwrap_or_default();
            let default_rows = rec
                .get("default_rows")
                .map(|v| v.as_i64("SynthTable.define default_rows"))
                .transpose()?
                .map_or(1_000, |r| u64::try_from(r.max(0)).unwrap_or(1_000));
            let default_seed = rec
                .get("default_seed")
                .map(|v| as_u64_seed(v, "SynthTable.define default_seed"))
                .transpose()?
                .unwrap_or(42);
            let spec_version = rec
                .get("spec_version")
                .map(|v| v.as_i64("SynthTable.define spec_version"))
                .transpose()?
                .map_or(1, |v| u64::try_from(v.max(1)).unwrap_or(1));
            let col_vals = rec
                .get("columns")
                .ok_or_else(|| err_host("SynthTable", func, "missing `columns`"))?
                .as_list("SynthTable.define columns")?;
            let columns = col_vals
                .iter()
                .map(|c| decode_ir::<ColumnGen>(c, "column_gen", "SynthTable.define column"))
                .collect::<Result<Vec<_>, _>>()?;

            let spec = TableGenSpec {
                name,
                description,
                default_rows,
                default_seed,
                spec_version,
                columns,
                roc_module: None,
                roc_source: None,
            };
            spec.validate()
                .map_err(|e| err_host("SynthTable", func, e.to_string()))?;
            wrap_ir("synth_table", &spec, "SynthTable", func)
        }
        "preview" => {
            if !(2..=3).contains(&args.len()) {
                return Err(err_host("SynthTable", func, "expects (table_spec, rows [, seed])"));
            }
            let spec: TableGenSpec = decode_ir(&args[0], "synth_table", "SynthTable.preview")?;
            let rows = usize::try_from(args[1].as_i64("SynthTable.preview rows")?.clamp(0, 500))
                .unwrap_or(5);
            let seed = args
                .get(2)
                .map(|v| as_u64_seed(v, "SynthTable.preview seed"))
                .transpose()?
                .unwrap_or(spec.default_seed);
            let cals = CalendarRegistry::with_standard_markets();
            let fk = BTreeMap::new();
            let faults = FaultConfig::default();
            let mut ctx = EvalContext::new(seed, &cals, &fk, &faults);
            let mut hook = NoopRocHook;
            let order = spec
                .topological_column_order()
                .map_err(|e| err_host("SynthTable", func, e.to_string()))?;
            let mut out_rows = Vec::with_capacity(rows);
            for r in 0..rows {
                let vals = evaluate_row(
                    &spec,
                    &order,
                    u64::try_from(r).unwrap_or(0),
                    &mut ctx,
                    &mut hook,
                )
                .map_err(|e| err_host("SynthTable", func, e.to_string()))?;
                let mut map = BTreeMap::new();
                for (col, val_opt) in spec.columns.iter().zip(vals.into_iter()) {
                    let sv = val_opt.map_or(ScriptValue::Unit, |v| synth_to_script_value(&v));
                    map.insert(Arc::from(col.name.as_str()), Val::from_script_value(&sv));
                }
                out_rows.push(Val::record(map));
            }
            Ok(Val::list(out_rows))
        }
        "to_json" => {
            expect_arity("SynthTable.to_json", args, 1)?;
            let j = val_to_json(&args[0])?;
            Ok(Val::str(j.to_string()))
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("SynthTable.{func}"),
        }),
    }
}

// ===========================================================================
// 5. `Rng.*` Pure Functional Seeded PRNG Helpers for Tier 2 Custom Roc Functions
// ===========================================================================

/// Dispatches `Rng.<func>(...)` deterministic Philox/SplitMix64 helpers for pure Roc functions.
pub fn call_rng(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "mix" => {
            expect_arity("Rng.mix", args, 2)?;
            let a = as_u64_seed(&args[0], "Rng.mix a")?;
            let b = as_u64_seed(&args[1], "Rng.mix b")?;
            let mixed = combine_seed(a, b);
            Ok(Val::I64(i64::from_ne_bytes(mixed.to_ne_bytes())))
        }
        "int_range" => {
            expect_arity("Rng.int_range", args, 3)?;
            let seed = as_u64_seed(&args[0], "Rng.int_range seed")?;
            let lo = args[1].as_i64("Rng.int_range min")?;
            let hi = args[2].as_i64("Rng.int_range max")?;
            let mut rng = CellRng::from_seed(seed);
            Ok(Val::I64(rng.next_i64_inclusive(lo, hi)))
        }
        "float_range" => {
            expect_arity("Rng.float_range", args, 3)?;
            let seed = as_u64_seed(&args[0], "Rng.float_range seed")?;
            let lo = args[1].as_f64("Rng.float_range min")?;
            let hi = args[2].as_f64("Rng.float_range max")?;
            let mut rng = CellRng::from_seed(seed);
            Ok(Val::F64(rng.next_f64_range(lo, hi)))
        }
        "one_of" => {
            expect_arity("Rng.one_of", args, 2)?;
            let seed = as_u64_seed(&args[0], "Rng.one_of seed")?;
            let xs = args[1].as_list("Rng.one_of list")?;
            if xs.is_empty() {
                return Err(err_host("Rng", func, "list must be non-empty"));
            }
            let mut rng = CellRng::from_seed(seed);
            Ok(xs[rng.next_usize(xs.len())].clone())
        }
        _ => Err(ScriptError::UndefinedSymbol {
            name: format!("Rng.{func}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roc_module_compiles_asset_manager_tables_and_custom_roc_guard_runs() {
        let src = r#"
module [cusip_check_digit, validate_cusip, custom_cusip, customers_table]

cusip_char_value = |ch| {
    if ch == "0" { 0 } else if ch == "1" { 1 } else if ch == "2" { 2 }
    else if ch == "3" { 3 } else if ch == "4" { 4 } else if ch == "5" { 5 }
    else if ch == "6" { 6 } else if ch == "7" { 7 } else if ch == "8" { 8 }
    else if ch == "9" { 9 } else { 10 }
}

cusip_check_digit = |base8| {
    chars = Str.graphemes(base8)
    var $sum = 0
    var $i = 0
    for ch in chars {
        v = cusip_char_value(ch)
        d = if ($i % 2) == 1 { v * 2 } else { v }
        $sum = $sum + (d // 10) + (d % 10)
        $i = $i + 1
    }
    Num.to_str((10 - ($sum % 10)) % 10)
}

validate_cusip = |s|
    Str.len(s) == 9 and Regex.is_match("^[0-9]{9}$", s) and !Str.starts_with(s, "999")

custom_cusip =
    Gen.pattern("[0-9]{8}")
    |> Gen.with_check_digit(cusip_check_digit)
    |> Gen.with_guard(Guard.roc_fn(validate_cusip), 32)

customers_table =
    SynthTable.define({
        name: "customers",
        description: "US Asset Management client directory",
        default_rows: 1000,
        default_seed: 42,
        columns: [
            SynthTable.col("customer_id", Gen.seq_id("CUST-", 6)),
            SynthTable.col("gender", Gen.weighted_cat([("F", 50.0), ("M", 50.0)])),
            SynthTable.col("first_name", Gen.switch("gender", [
                ("F", Corpus.female_first_names()),
                ("M", Corpus.male_first_names()),
            ])),
            SynthTable.col("last_name", Corpus.surnames()),
            SynthTable.col("state_code", Corpus.us_states("code", "addr")),
            SynthTable.col("state_name", Corpus.us_states("name", "addr")),
            SynthTable.col("zip_code", Gen.us_zip_for_state("state_code")),
            SynthTable.col("cusip", custom_cusip),
            SynthTable.col("benchmark_index", Corpus.market_indexes("code")),
        ],
    })

expect {
    preview = SynthTable.preview(
        SynthTable.define({
            name: "smoke",
            default_rows: 10,
            default_seed: 7,
            columns: [
                SynthTable.col("id", Gen.seq_id("ID-", 4)),
                SynthTable.col("state", Corpus.us_states("code")),
                SynthTable.col("zip", Gen.us_zip_for_state("state")),
                SynthTable.col("cusip", Gen.cusip()),
            ],
        }),
        3,
        7,
    )
    List.len(preview) == 3
}
"#;

        let bundle =
            compile_roc_synth_module("TestSynth", src, EvalBudget::data_udf_default())
                .expect("compile roc synth module");
        assert_eq!(bundle.tables.len(), 1);
        assert_eq!(bundle.tables[0].name, "customers");
        assert_eq!(bundle.tables[0].execution_tier(), "tier2_hybrid_roc");
        assert_eq!(bundle.expects_passed, 1);
        assert!(bundle.value_gens.contains_key("custom_cusip"));

        // Execute Tier 2 custom Roc check digit & guard via RocEvalHook!
        let authorized = ScriptPipeline::from_source("TestSynth", src)
            .verify(&ProjectConfig::default(), Int64Mode::Number)
            .unwrap()
            .authorize(CapabilityProfile::Pure)
            .unwrap();
        let host = HostRegistry::empty();
        let sc = ScriptContext::default();
        let mut hook = RocEvalHook::from_authorized(
            &authorized,
            &host,
            &sc,
            EvalBudget::data_udf_default(),
        )
        .unwrap();
        let cals = CalendarRegistry::with_standard_markets();
        let fk = BTreeMap::new();
        let faults = FaultConfig::default();
        let mut ctx = EvalContext::new(42, &cals, &fk, &faults);
        let order = bundle.tables[0].topological_column_order().unwrap();
        let row = evaluate_row(&bundle.tables[0], &order, 0, &mut ctx, &mut hook).unwrap();
        let cusip = row[7].as_ref().unwrap().to_display_string();
        assert_eq!(cusip.len(), 9);
        assert!(roc_forge_datagen::validate_cusip(&cusip), "Tier 2 Roc CUSIP failed Mod-10: {cusip}");
    }
}
