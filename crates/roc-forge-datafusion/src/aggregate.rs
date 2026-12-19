//! Associative Monoidal DataFusion 56 `AggregateUDFImpl` (UDAF) backed by Roc 0.1.0,
//! aligned with `dxp-dq`'s `MergeableMonoid` (`Binary` serialized state) so every Roc UDAF
//! runs identically in single-node DataFusion `GROUP BY` and distributed Path-A tree-reduction.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use arrow_array::ArrayRef;
use arrow_array::cast::AsArray;
use arrow_schema::{DataType, Field, FieldRef};
use datafusion::common::{DataFusionError, Result as DfResult, ScalarValue};
use datafusion::logical_expr::function::{AccumulatorArgs, StateFieldsArgs};
use datafusion::logical_expr::{Accumulator, AggregateUDFImpl, Signature, TypeSignature, Volatility};
use roc_forge_eval::Evaluator;
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptPipeline,
    ScriptValue,
};
use serde::{Deserialize, Serialize};

use crate::types::{
    RocUdfError, UdfArrowType, arrow_cell_to_script_value, script_value_to_scalar,
};

/// Verification report emitted by [`verify_monoid_laws`] during `Draft -> Active` promotion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonoidLawReport {
    pub udf_name: String,
    pub identity_law_passed: bool,
    pub split_merge_passed: bool,
    pub sample_rows_checked: usize,
    pub single_pass_result: serde_json::Value,
    pub split_merged_result: serde_json::Value,
}

/// Associative Monoidal UDAF (`init`, `update`, `merge`, `evaluate`) backed by Roc 0.1.0.
pub struct RocMonoidalUdaf {
    sql_name: String,
    signature: Signature,
    authorized: Arc<ScriptPipeline<Authorized>>,
    init_fn: String,
    update_fn: String,
    merge_fn: String,
    evaluate_fn: String,
    params: Vec<UdfArrowType>,
    return_type: UdfArrowType,
    budget: EvalBudget,
}

impl fmt::Debug for RocMonoidalUdaf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RocMonoidalUdaf")
            .field("sql_name", &self.sql_name)
            .field("params", &self.params)
            .field("return_type", &self.return_type)
            .finish()
    }
}

impl PartialEq for RocMonoidalUdaf {
    fn eq(&self, other: &Self) -> bool {
        self.sql_name == other.sql_name
            && self.params == other.params
            && self.return_type == other.return_type
    }
}

impl Eq for RocMonoidalUdaf {}

impl Hash for RocMonoidalUdaf {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.sql_name.hash(state);
        self.params.hash(state);
        self.return_type.hash(state);
    }
}

impl RocMonoidalUdaf {
    /// Verifies and constructs a [`RocMonoidalUdaf`].
    #[allow(clippy::too_many_arguments)]
    pub fn compile(
        sql_name: impl Into<String>,
        module_name: &str,
        source: &str,
        init_fn: impl Into<String>,
        update_fn: impl Into<String>,
        merge_fn: impl Into<String>,
        evaluate_fn: impl Into<String>,
        params: Vec<UdfArrowType>,
        return_type: UdfArrowType,
        budget: EvalBudget,
    ) -> Result<Self, RocUdfError> {
        let sql_name = sql_name.into();
        if params.is_empty() {
            return Err(RocUdfError::InvalidSpec {
                udf_name: sql_name,
                reason: "monoidal UDAF requires at least one input column".to_owned(),
            });
        }
        let authorized = ScriptPipeline::from_source(module_name, source)
            .verify(&ProjectConfig::default(), Int64Mode::Number)?
            .authorize(CapabilityProfile::Pure)?;

        let signature = Signature::new(TypeSignature::Any(params.len()), Volatility::Immutable);

        Ok(Self {
            sql_name,
            signature,
            authorized: Arc::new(authorized),
            init_fn: init_fn.into(),
            update_fn: update_fn.into(),
            merge_fn: merge_fn.into(),
            evaluate_fn: evaluate_fn.into(),
            params,
            return_type,
            budget,
        })
    }

    /// Evaluates identity and split-merge associativity laws on `sample_rows` before promoting
    /// a UDAF to `Active` or enabling distributed Path-A tree-reduction.
    pub fn verify_monoid_laws(
        &self,
        sample_rows: &[Vec<ScriptValue>],
        float_tolerance: f64,
    ) -> Result<MonoidLawReport, RocUdfError> {
        if sample_rows.len() < 2 {
            return Err(RocUdfError::InvalidSpec {
                udf_name: self.sql_name.clone(),
                reason: "verify_monoid_laws requires at least 2 sample rows".to_owned(),
            });
        }
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized)?;

        let identity = eval
            .call_function(&env, &self.init_fn, &[ScriptValue::Unit])?
            .value;

        // 1. Single-pass fold over all sample rows
        let mut single = identity.clone();
        for row in sample_rows {
            let mut call_args = Vec::with_capacity(row.len() + 1);
            call_args.push(single);
            call_args.extend(row.iter().cloned());
            single = eval.call_function(&env, &self.update_fn, &call_args)?.value;
        }
        let single_out = eval
            .call_function(&env, &self.evaluate_fn, &[single.clone()])?
            .value;

        // 2. Identity law: merge(e, s) == s and merge(s, e) == s (evaluated)
        let left_id = eval
            .call_function(&env, &self.merge_fn, &[identity.clone(), single.clone()])?
            .value;
        let right_id = eval
            .call_function(&env, &self.merge_fn, &[single, identity.clone()])?
            .value;
        let left_eval = eval
            .call_function(&env, &self.evaluate_fn, &[left_id])?
            .value;
        let right_eval = eval
            .call_function(&env, &self.evaluate_fn, &[right_id])?
            .value;
        let identity_ok = values_approx_eq(&single_out, &left_eval, float_tolerance)
            && values_approx_eq(&single_out, &right_eval, float_tolerance);

        // 3. Split-merge equivalence: fold first half & second half independently, serialize round-trip, merge
        let mid = sample_rows.len() / 2;
        let mut left_acc = identity.clone();
        for row in &sample_rows[..mid] {
            let mut call_args = Vec::with_capacity(row.len() + 1);
            call_args.push(left_acc);
            call_args.extend(row.iter().cloned());
            left_acc = eval.call_function(&env, &self.update_fn, &call_args)?.value;
        }
        let mut right_acc = identity;
        for row in &sample_rows[mid..] {
            let mut call_args = Vec::with_capacity(row.len() + 1);
            call_args.push(right_acc);
            call_args.extend(row.iter().cloned());
            right_acc = eval.call_function(&env, &self.update_fn, &call_args)?.value;
        }
        // Round-trip through canonical JSON bytes exactly as distributed Path-A Flight workers do
        let right_bytes = serde_json::to_vec(&right_acc.to_json()).map_err(|e| {
            RocUdfError::TypeConversion(format!("failed to serialize monoid state: {e}"))
        })?;
        let right_json: serde_json::Value = serde_json::from_slice(&right_bytes).map_err(|e| {
            RocUdfError::TypeConversion(format!("failed to deserialize monoid state: {e}"))
        })?;
        let right_roundtripped = ScriptValue::from_json(&right_json);

        let merged = eval
            .call_function(&env, &self.merge_fn, &[left_acc, right_roundtripped])?
            .value;
        let merged_out = eval
            .call_function(&env, &self.evaluate_fn, &[merged])?
            .value;
        let split_merge_ok = values_approx_eq(&single_out, &merged_out, float_tolerance);

        if !identity_ok || !split_merge_ok {
            return Err(RocUdfError::MonoidLawViolation {
                udf_name: self.sql_name.clone(),
                reason: format!(
                    "identity_ok={identity_ok}, split_merge_ok={split_merge_ok} (single={} vs merged={})",
                    single_out.to_json(),
                    merged_out.to_json()
                ),
            });
        }

        Ok(MonoidLawReport {
            udf_name: self.sql_name.clone(),
            identity_law_passed: identity_ok,
            split_merge_passed: split_merge_ok,
            sample_rows_checked: sample_rows.len(),
            single_pass_result: single_out.to_json(),
            split_merged_result: merged_out.to_json(),
        })
    }

    /// Directly folds a single serialized monoid state with another (used by `portico-compute`
    /// Path-A associative tree-reduction across Arrow Flight workers!).
    pub fn merge_serialized_states(
        &self,
        left_bytes: &[u8],
        right_bytes: &[u8],
    ) -> Result<Vec<u8>, RocUdfError> {
        let left_val: serde_json::Value = serde_json::from_slice(left_bytes)
            .map_err(|e| RocUdfError::TypeConversion(e.to_string()))?;
        let right_val: serde_json::Value = serde_json::from_slice(right_bytes)
            .map_err(|e| RocUdfError::TypeConversion(e.to_string()))?;
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized)?;
        let merged = eval
            .call_function(
                &env,
                &self.merge_fn,
                &[
                    ScriptValue::from_json(&left_val),
                    ScriptValue::from_json(&right_val),
                ],
            )?
            .value;
        serde_json::to_vec(&merged.to_json())
            .map_err(|e| RocUdfError::TypeConversion(e.to_string()))
    }

    /// Evaluates a finalized serialized monoid state into a [`ScriptValue`].
    pub fn evaluate_serialized_state(&self, state_bytes: &[u8]) -> Result<ScriptValue, RocUdfError> {
        let state_json: serde_json::Value = serde_json::from_slice(state_bytes)
            .map_err(|e| RocUdfError::TypeConversion(e.to_string()))?;
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized)?;
        let out = eval
            .call_function(&env, &self.evaluate_fn, &[ScriptValue::from_json(&state_json)])?
            .value;
        Ok(out)
    }
}

fn values_approx_eq(a: &ScriptValue, b: &ScriptValue, tol: f64) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(fa), Some(fb)) => (fa - fb).abs() <= tol,
        _ => a == b,
    }
}

impl AggregateUDFImpl for RocMonoidalUdaf {
    fn name(&self) -> &str {
        &self.sql_name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DfResult<DataType> {
        Ok(self.return_type.to_arrow())
    }

    fn state_fields(&self, _args: StateFieldsArgs) -> DfResult<Vec<FieldRef>> {
        Ok(vec![Arc::new(Field::new("state", DataType::Binary, false))])
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> DfResult<Box<dyn Accumulator>> {
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDAF `{}` load error: {err}", self.sql_name))
        })?;
        let init_state = eval
            .call_function(&env, &self.init_fn, &[ScriptValue::Unit])
            .map_err(|err| {
                DataFusionError::Execution(format!(
                    "Roc UDAF `{}` init error: {err}",
                    self.sql_name
                ))
            })?
            .value;

        Ok(Box::new(RocMonoidAccumulator {
            sql_name: self.sql_name.clone(),
            authorized: Arc::clone(&self.authorized),
            update_fn: self.update_fn.clone(),
            merge_fn: self.merge_fn.clone(),
            evaluate_fn: self.evaluate_fn.clone(),
            params: self.params.clone(),
            return_type: self.return_type.clone(),
            budget: self.budget,
            state: init_state,
        }))
    }
}

struct RocMonoidAccumulator {
    sql_name: String,
    authorized: Arc<ScriptPipeline<Authorized>>,
    update_fn: String,
    merge_fn: String,
    evaluate_fn: String,
    params: Vec<UdfArrowType>,
    return_type: UdfArrowType,
    budget: EvalBudget,
    state: ScriptValue,
}

impl fmt::Debug for RocMonoidAccumulator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RocMonoidAccumulator")
            .field("sql_name", &self.sql_name)
            .finish()
    }
}

impl Accumulator for RocMonoidAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> DfResult<()> {
        if values.is_empty() {
            return Ok(());
        }
        let num_rows = values[0].len();
        if num_rows == 0 {
            return Ok(());
        }
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDAF `{}` load error: {err}", self.sql_name))
        })?;

        let mut call_args = Vec::with_capacity(values.len() + 1);
        for row in 0..num_rows {
            call_args.clear();
            call_args.push(self.state.clone());
            let mut skip_row = false;
            for (col, pty) in values.iter().zip(&self.params) {
                match arrow_cell_to_script_value(col.as_ref(), pty, row)? {
                    Some(v) => call_args.push(v),
                    None => {
                        skip_row = true;
                        break;
                    }
                }
            }
            if skip_row {
                continue;
            }
            self.state = eval
                .call_function(&env, &self.update_fn, &call_args)
                .map_err(|err| {
                    DataFusionError::Execution(format!(
                        "Roc UDAF `{}` update error at row {row}: {err}",
                        self.sql_name
                    ))
                })?
                .value;
        }
        Ok(())
    }

    fn evaluate(&mut self) -> DfResult<ScalarValue> {
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDAF `{}` load error: {err}", self.sql_name))
        })?;
        let out = eval
            .call_function(&env, &self.evaluate_fn, &[self.state.clone()])
            .map_err(|err| {
                DataFusionError::Execution(format!(
                    "Roc UDAF `{}` evaluate error: {err}",
                    self.sql_name
                ))
            })?
            .value;
        script_value_to_scalar(Some(&out), &self.return_type)
    }

    fn size(&self) -> usize {
        std::mem::size_of::<Self>() + self.state.approx_bytes()
    }

    fn state(&mut self) -> DfResult<Vec<ScalarValue>> {
        let bytes = serde_json::to_vec(&self.state.to_json())
            .map_err(|e| DataFusionError::Execution(e.to_string()))?;
        Ok(vec![ScalarValue::Binary(Some(bytes))])
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> DfResult<()> {
        let arr = states[0].as_binary::<i32>();
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDAF `{}` load error: {err}", self.sql_name))
        })?;
        for raw in arr.iter().flatten() {
            let parsed: serde_json::Value = serde_json::from_slice(raw)
                .map_err(|e| DataFusionError::Execution(e.to_string()))?;
            let other = ScriptValue::from_json(&parsed);
            self.state = eval
                .call_function(&env, &self.merge_fn, &[self.state.clone(), other])
                .map_err(|err| {
                    DataFusionError::Execution(format!(
                        "Roc UDAF `{}` merge error: {err}",
                        self.sql_name
                    ))
                })?
                .value;
        }
        Ok(())
    }
}
