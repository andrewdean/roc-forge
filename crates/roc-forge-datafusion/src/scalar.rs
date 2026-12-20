//! Vectorized DataFusion 56 `ScalarUDFImpl` backed by pooled Direct WASM or `roc-forge-eval`.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use arrow_array::ArrayRef;
use arrow_schema::DataType;
use datafusion::common::{DataFusionError, Result as DfResult};
use datafusion::logical_expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature,
};
use roc_forge_eval::Evaluator;
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, FlowObserver, HostRegistry, ScriptContext,
    ScriptPipeline, ScriptValue,
};
use roc_forge_wasm::{
    CoreBatchOutput, CoreBatchReturn, CoreColumnSlice, WasmScriptEngine, compile_direct_wasm,
};

use crate::types::{
    NullBehavior, RocUdfError, UdfArrowType, UdfEnginePreference, UdfVolatility,
    arrow_cell_to_script_value, build_primitive_arrow_output, extract_f64_vec, extract_i64_vec,
    intersect_null_buffers, script_values_to_arrow_array,
};

/// Compiled backend for a [`RocScalarUdf`].
pub enum ScalarBackend {
    /// Tier 1 pooled Direct WASM multi-column batch engine (`<fn>_batch_cols`).
    DirectWasm {
        wasm_bytes: Arc<[u8]>,
        wasm_sha256: String,
        batch_cols_export: String,
        engine: Arc<WasmScriptEngine>,
    },
    /// Tier 3 / Draft `roc-forge-eval` interpreter supporting full Arrow types (Utf8, Struct, List, Decimal, NullAware).
    Eval {
        authorized: Arc<ScriptPipeline<Authorized>>,
        entry_fn: String,
    },
}

impl fmt::Debug for ScalarBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DirectWasm {
                wasm_sha256,
                batch_cols_export,
                ..
            } => f
                .debug_struct("DirectWasm")
                .field("wasm_sha256", wasm_sha256)
                .field("batch_cols_export", batch_cols_export)
                .finish(),
            Self::Eval { entry_fn, .. } => {
                f.debug_struct("Eval").field("entry_fn", entry_fn).finish()
            }
        }
    }
}

/// Multi-argument, type-safe DataFusion 56 Scalar UDF backed by Roc 0.1.0.
pub struct RocScalarUdf {
    sql_name: String,
    signature: Signature,
    params: Vec<UdfArrowType>,
    return_type: UdfArrowType,
    null_behavior: NullBehavior,
    budget: EvalBudget,
    backend: ScalarBackend,
    observer: Option<Arc<dyn FlowObserver>>,
}

impl fmt::Debug for RocScalarUdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RocScalarUdf")
            .field("sql_name", &self.sql_name)
            .field("params", &self.params)
            .field("return_type", &self.return_type)
            .field("null_behavior", &self.null_behavior)
            .field("backend", &self.backend)
            .finish()
    }
}

impl PartialEq for RocScalarUdf {
    fn eq(&self, other: &Self) -> bool {
        self.sql_name == other.sql_name
            && self.params == other.params
            && self.return_type == other.return_type
            && self.null_behavior == other.null_behavior
    }
}

impl Eq for RocScalarUdf {}

impl Hash for RocScalarUdf {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.sql_name.hash(state);
        self.params.hash(state);
        self.return_type.hash(state);
        self.null_behavior.hash(state);
    }
}

impl RocScalarUdf {
    /// Compiles and validates a Roc 0.1.0 module into a [`RocScalarUdf`].
    #[allow(clippy::too_many_arguments)]
    pub fn compile(
        sql_name: impl Into<String>,
        module_name: &str,
        source: &str,
        entry_fn: impl Into<String>,
        params: Vec<UdfArrowType>,
        return_type: UdfArrowType,
        null_behavior: NullBehavior,
        volatility: UdfVolatility,
        engine_pref: UdfEnginePreference,
        budget: EvalBudget,
        wasm_engine: Arc<WasmScriptEngine>,
    ) -> Result<Self, RocUdfError> {
        let sql_name = sql_name.into();
        let entry_fn = entry_fn.into();
        if params.is_empty() {
            return Err(RocUdfError::InvalidSpec {
                udf_name: sql_name,
                reason: "scalar UDF requires at least one parameter".to_owned(),
            });
        }

        let authorized = ScriptPipeline::from_source(module_name, source)
            .verify(&ProjectConfig::default(), Int64Mode::Number)?
            .authorize(CapabilityProfile::Pure)?;

        let all_primitive = params.iter().all(UdfArrowType::is_direct_wasm_primitive)
            && return_type.is_direct_wasm_primitive()
            && null_behavior == NullBehavior::NullPropagating
            && (1..=8).contains(&params.len());

        let use_direct_wasm = match engine_pref {
            UdfEnginePreference::DirectWasm => {
                if !all_primitive {
                    return Err(RocUdfError::InvalidSpec {
                        udf_name: sql_name,
                        reason: "DirectWasm requires 1..=8 primitive arguments, primitive return type, and NullPropagating semantics".to_owned(),
                    });
                }
                true
            }
            UdfEnginePreference::Auto => all_primitive,
            UdfEnginePreference::Eval => false,
        };

        let backend = if use_direct_wasm {
            match compile_direct_wasm(&authorized) {
                Ok(artifact) => ScalarBackend::DirectWasm {
                    wasm_bytes: Arc::from(artifact.bytes),
                    wasm_sha256: artifact.sha256,
                    batch_cols_export: format!("{entry_fn}_batch_cols"),
                    engine: wasm_engine,
                },
                Err(err) if engine_pref == UdfEnginePreference::DirectWasm => {
                    return Err(err.into());
                }
                Err(_) => ScalarBackend::Eval {
                    authorized: Arc::new(authorized),
                    entry_fn,
                },
            }
        } else {
            ScalarBackend::Eval {
                authorized: Arc::new(authorized),
                entry_fn,
            }
        };

        // Use exact Arrow types when no Utf8/numeric widening ambiguity exists, or `Any(arity)`
        // for seamless Int32->Int64 / Utf8View->Utf8 / Float64 coercion in SQL.
        let signature = if params
            .iter()
            .any(|p| matches!(p, UdfArrowType::Utf8 | UdfArrowType::Float64 | UdfArrowType::Int64))
        {
            Signature::new(TypeSignature::Any(params.len()), volatility.to_df())
        } else {
            let arrow_params: Vec<DataType> = params.iter().map(UdfArrowType::to_arrow).collect();
            Signature::exact(arrow_params, volatility.to_df())
        };

        Ok(Self {
            sql_name,
            signature,
            params,
            return_type,
            null_behavior,
            budget,
            backend,
            observer: None,
        })
    }

    /// Attaches a per-UDF [`FlowObserver`] for `PROBE_UDF_BATCH` telemetry.
    #[must_use]
    pub fn with_observer(mut self, observer: Arc<dyn FlowObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Returns whether this UDF is executing on pooled Direct WASM (`"direct_wasm"`) or `"eval"`.
    #[must_use]
    pub const fn engine_label(&self) -> &'static str {
        match self.backend {
            ScalarBackend::DirectWasm { .. } => "direct_wasm",
            ScalarBackend::Eval { .. } => "eval",
        }
    }

    /// Returns the SHA-256 digest of the compiled WASM artifact if compiled via Direct WASM.
    #[must_use]
    pub fn wasm_sha256(&self) -> Option<&str> {
        match &self.backend {
            ScalarBackend::DirectWasm { wasm_sha256, .. } => Some(wasm_sha256.as_str()),
            ScalarBackend::Eval { .. } => None,
        }
    }

    fn eval_direct_wasm(&self, arrays: &[ArrayRef]) -> DfResult<ArrayRef> {
        let ScalarBackend::DirectWasm {
            wasm_bytes,
            batch_cols_export,
            engine,
            ..
        } = &self.backend
        else {
            unreachable!();
        };

        let nulls = intersect_null_buffers(arrays);
        let mut owned_cols: Vec<OwnedPrimitiveCol> = Vec::with_capacity(arrays.len());
        for (arr, pty) in arrays.iter().zip(&self.params) {
            match pty {
                UdfArrowType::Float64 => {
                    owned_cols.push(OwnedPrimitiveCol::F64(extract_f64_vec(arr.as_ref())?));
                }
                _ => {
                    owned_cols.push(OwnedPrimitiveCol::I64(extract_i64_vec(arr.as_ref())?));
                }
            }
        }
        let slices: Vec<CoreColumnSlice<'_>> = owned_cols
            .iter()
            .map(|c| match c {
                OwnedPrimitiveCol::F64(v) => CoreColumnSlice::F64(v.as_slice()),
                OwnedPrimitiveCol::I64(v) => CoreColumnSlice::I64(v.as_slice()),
            })
            .collect();

        let ret_kind = match self.return_type {
            UdfArrowType::Float64 => CoreBatchReturn::F64,
            _ => CoreBatchReturn::I64,
        };

        let (output, _fuel) = engine
            .call_core_batch_cols(wasm_bytes, batch_cols_export, &slices, ret_kind, self.budget)
            .map_err(|err| DataFusionError::Execution(format!("Roc WASM UDF `{}` failed: {err}", self.sql_name)))?;

        match output {
            CoreBatchOutput::F64(v) => {
                build_primitive_arrow_output(&self.return_type, Some(v), None, nulls)
            }
            CoreBatchOutput::I64(v) => {
                build_primitive_arrow_output(&self.return_type, None, Some(v), nulls)
            }
        }
    }

    fn eval_interpreter(&self, arrays: &[ArrayRef], num_rows: usize) -> DfResult<ArrayRef> {
        let ScalarBackend::Eval {
            authorized,
            entry_fn,
        } = &self.backend
        else {
            unreachable!();
        };

        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDF `{}` load error: {err}", self.sql_name))
        })?;

        let mut results: Vec<Option<ScriptValue>> = Vec::with_capacity(num_rows);
        let mut row_args: Vec<ScriptValue> = Vec::with_capacity(arrays.len());

        for row in 0..num_rows {
            row_args.clear();
            let mut has_null = false;
            for (arr, pty) in arrays.iter().zip(&self.params) {
                match arrow_cell_to_script_value(arr.as_ref(), pty, row)? {
                    Some(v) => match self.null_behavior {
                        NullBehavior::NullPropagating => row_args.push(v),
                        NullBehavior::NullAware => row_args.push(ScriptValue::some(v)),
                    },
                    None => match self.null_behavior {
                        NullBehavior::NullPropagating => {
                            has_null = true;
                            break;
                        }
                        NullBehavior::NullAware => row_args.push(ScriptValue::none()),
                    },
                }
            }
            if has_null {
                results.push(None);
                continue;
            }
            let out = eval.call_function(&env, entry_fn, &row_args).map_err(|err| {
                DataFusionError::Execution(format!(
                    "Roc UDF `{}` failed at row {row}: {err}",
                    self.sql_name
                ))
            })?;
            match &out.value {
                ScriptValue::Tag { name, payload } if name.as_ref() == "None" && payload.is_empty() => {
                    results.push(None);
                }
                ScriptValue::Tag { name, payload } if name.as_ref() == "Some" && payload.len() == 1 => {
                    results.push(Some(payload[0].clone()));
                }
                val => results.push(Some(val.clone())),
            }
        }

        script_values_to_arrow_array(&results, &self.return_type)
    }
}

enum OwnedPrimitiveCol {
    F64(Vec<f64>),
    I64(Vec<i64>),
}

impl ScalarUDFImpl for RocScalarUdf {
    fn name(&self) -> &str {
        &self.sql_name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DfResult<DataType> {
        Ok(self.return_type.to_arrow())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> DfResult<ColumnarValue> {
        if args.args.len() != self.params.len() {
            return Err(DataFusionError::Execution(format!(
                "Roc UDF `{}` expects {} argument(s), got {}",
                self.sql_name,
                self.params.len(),
                args.args.len()
            )));
        }

        let all_scalar = args
            .args
            .iter()
            .all(|a| matches!(a, ColumnarValue::Scalar(_)));
        let num_rows = if all_scalar { 1 } else { args.number_rows };

        let arrays: Vec<ArrayRef> = args
            .args
            .iter()
            .map(|cv| cv.to_array(num_rows))
            .collect::<DfResult<Vec<_>>>()?;

        let out_array = if let Some(obs) = crate::active_udf_batch_observer(self.observer.as_ref()) {
            let started = Instant::now();
            let input_bytes: u64 = arrays
                .iter()
                .map(|a| u64::try_from(a.get_buffer_memory_size()).unwrap_or(0))
                .sum();
            let res = match self.backend {
                ScalarBackend::DirectWasm { .. } => self.eval_direct_wasm(&arrays),
                ScalarBackend::Eval { .. } => self.eval_interpreter(&arrays, num_rows),
            };
            let dur_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            crate::emit_udf_batch_probe(
                obs.as_ref(),
                &self.sql_name,
                self.engine_label(),
                num_rows,
                dur_ns,
                0,
                input_bytes,
                res.is_ok(),
            );
            res?
        } else {
            match self.backend {
                ScalarBackend::DirectWasm { .. } => self.eval_direct_wasm(&arrays)?,
                ScalarBackend::Eval { .. } => self.eval_interpreter(&arrays, num_rows)?,
            }
        };

        if all_scalar {
            let scalar = datafusion::common::ScalarValue::try_from_array(&out_array, 0)?;
            Ok(ColumnarValue::Scalar(scalar))
        } else {
            Ok(ColumnarValue::Array(out_array))
        }
    }
}
