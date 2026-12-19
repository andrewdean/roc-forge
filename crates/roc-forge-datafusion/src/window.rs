//! Partition-parallel DataFusion 56 `WindowUDFImpl` (UDWF) backed by Roc 0.1.0.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use arrow_array::ArrayRef;
use arrow_schema::{Field, FieldRef};
use datafusion::common::{DataFusionError, Result as DfResult};
use datafusion::logical_expr::function::{PartitionEvaluatorArgs, WindowUDFFieldArgs};
use datafusion::logical_expr::{
    PartitionEvaluator, Signature, TypeSignature, Volatility, WindowUDFImpl,
};
use roc_forge_eval::Evaluator;
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptPipeline,
    ScriptValue,
};

use crate::types::{
    RocUdfError, UdfArrowType, arrow_cell_to_script_value, script_values_to_arrow_array,
};

/// DataFusion 56 Window UDF evaluating a sorted partition in a single Roc call:
/// `eval_partition : List Arg -> List Out` (for 1-arg) or `List (Tuple Args) -> List Out` (multi-arg).
pub struct RocWindowUdwf {
    sql_name: String,
    signature: Signature,
    authorized: Arc<ScriptPipeline<Authorized>>,
    eval_partition_fn: String,
    params: Vec<UdfArrowType>,
    return_type: UdfArrowType,
    budget: EvalBudget,
}

impl fmt::Debug for RocWindowUdwf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RocWindowUdwf")
            .field("sql_name", &self.sql_name)
            .field("params", &self.params)
            .field("return_type", &self.return_type)
            .finish()
    }
}

impl PartialEq for RocWindowUdwf {
    fn eq(&self, other: &Self) -> bool {
        self.sql_name == other.sql_name
            && self.params == other.params
            && self.return_type == other.return_type
    }
}

impl Eq for RocWindowUdwf {}

impl Hash for RocWindowUdwf {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.sql_name.hash(state);
        self.params.hash(state);
        self.return_type.hash(state);
    }
}

impl RocWindowUdwf {
    /// Verifies and constructs a [`RocWindowUdwf`].
    #[allow(clippy::too_many_arguments)]
    pub fn compile(
        sql_name: impl Into<String>,
        module_name: &str,
        source: &str,
        eval_partition_fn: impl Into<String>,
        params: Vec<UdfArrowType>,
        return_type: UdfArrowType,
        budget: EvalBudget,
    ) -> Result<Self, RocUdfError> {
        let sql_name = sql_name.into();
        if params.is_empty() {
            return Err(RocUdfError::InvalidSpec {
                udf_name: sql_name,
                reason: "window UDWF requires at least one parameter".to_owned(),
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
            eval_partition_fn: eval_partition_fn.into(),
            params,
            return_type,
            budget,
        })
    }
}

impl WindowUDFImpl for RocWindowUdwf {
    fn name(&self) -> &str {
        &self.sql_name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn field(&self, field_args: WindowUDFFieldArgs) -> DfResult<FieldRef> {
        Ok(Arc::new(Field::new(
            field_args.name(),
            self.return_type.to_arrow(),
            true,
        )))
    }

    fn partition_evaluator(
        &self,
        _partition_evaluator_args: PartitionEvaluatorArgs,
    ) -> DfResult<Box<dyn PartitionEvaluator>> {
        Ok(Box::new(RocPartitionEvaluator {
            sql_name: self.sql_name.clone(),
            authorized: Arc::clone(&self.authorized),
            eval_partition_fn: self.eval_partition_fn.clone(),
            params: self.params.clone(),
            return_type: self.return_type.clone(),
            budget: self.budget,
        }))
    }
}

struct RocPartitionEvaluator {
    sql_name: String,
    authorized: Arc<ScriptPipeline<Authorized>>,
    eval_partition_fn: String,
    params: Vec<UdfArrowType>,
    return_type: UdfArrowType,
    budget: EvalBudget,
}

impl fmt::Debug for RocPartitionEvaluator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RocPartitionEvaluator")
            .field("sql_name", &self.sql_name)
            .finish()
    }
}

impl PartitionEvaluator for RocPartitionEvaluator {
    fn evaluate_all(&mut self, values: &[ArrayRef], num_rows: usize) -> DfResult<ArrayRef> {
        let mut partition_items = Vec::with_capacity(num_rows);
        for row in 0..num_rows {
            if self.params.len() == 1 {
                let v = arrow_cell_to_script_value(values[0].as_ref(), &self.params[0], row)?
                    .unwrap_or(ScriptValue::Unit);
                partition_items.push(v);
            } else {
                let mut tuple = Vec::with_capacity(self.params.len());
                for (arr, pty) in values.iter().zip(&self.params) {
                    let v = arrow_cell_to_script_value(arr.as_ref(), pty, row)?
                        .unwrap_or(ScriptValue::Unit);
                    tuple.push(v);
                }
                partition_items.push(ScriptValue::tuple(tuple));
            }
        }

        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDWF `{}` load error: {err}", self.sql_name))
        })?;
        let out = eval
            .call_function(
                &env,
                &self.eval_partition_fn,
                &[ScriptValue::list(partition_items)],
            )
            .map_err(|err| {
                DataFusionError::Execution(format!(
                    "Roc UDWF `{}` evaluate_all error: {err}",
                    self.sql_name
                ))
            })?
            .value;

        let items = out.as_list().ok_or_else(|| {
            DataFusionError::Execution(format!(
                "Roc UDWF `{}` must return List of length {num_rows}, got {}",
                self.sql_name,
                out.type_name()
            ))
        })?;
        if items.len() != num_rows {
            return Err(DataFusionError::Execution(format!(
                "Roc UDWF `{}` returned {} rows for partition of length {num_rows}",
                self.sql_name,
                items.len()
            )));
        }

        let opt_vals: Vec<Option<ScriptValue>> = items.iter().cloned().map(Some).collect();
        script_values_to_arrow_array(&opt_vals, &self.return_type)
    }
}
