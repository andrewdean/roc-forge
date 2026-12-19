//! DataFusion 56 `TableFunctionImpl` (UDTF) backed by Roc 0.1.0 returning typed Arrow `RecordBatch`es.

use std::fmt;
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_schema::{Field, Schema, SchemaRef};
use datafusion::catalog::TableFunctionImpl;
use datafusion::common::{DataFusionError, Result as DfResult};
use datafusion::datasource::{MemTable, TableProvider};
use datafusion::logical_expr::Expr;
use roc_forge_eval::Evaluator;
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptPipeline,
    ScriptValue,
};

use crate::types::{
    RocUdfError, UdfArrowType, scalar_to_script_value, script_values_to_arrow_array,
};

/// DataFusion 56 Table-Valued Function (`SELECT * FROM roc_table_fn(...)`).
pub struct RocTableFunction {
    sql_name: String,
    authorized: Arc<ScriptPipeline<Authorized>>,
    generate_fn: String,
    params: Vec<UdfArrowType>,
    output_schema_spec: Vec<(String, UdfArrowType)>,
    schema: SchemaRef,
    budget: EvalBudget,
}

impl fmt::Debug for RocTableFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RocTableFunction")
            .field("sql_name", &self.sql_name)
            .field("params", &self.params)
            .finish()
    }
}

impl RocTableFunction {
    /// Verifies and constructs a [`RocTableFunction`].
    #[allow(clippy::too_many_arguments)]
    pub fn compile(
        sql_name: impl Into<String>,
        module_name: &str,
        source: &str,
        generate_fn: impl Into<String>,
        params: Vec<UdfArrowType>,
        output_schema_spec: Vec<(String, UdfArrowType)>,
        budget: EvalBudget,
    ) -> Result<Self, RocUdfError> {
        let sql_name = sql_name.into();
        if output_schema_spec.is_empty() {
            return Err(RocUdfError::InvalidSpec {
                udf_name: sql_name,
                reason: "table function requires at least one output column".to_owned(),
            });
        }
        let authorized = ScriptPipeline::from_source(module_name, source)
            .verify(&ProjectConfig::default(), Int64Mode::Number)?
            .authorize(CapabilityProfile::Pure)?;

        let fields: Vec<Field> = output_schema_spec
            .iter()
            .map(|(name, ty)| Field::new(name, ty.to_arrow(), true))
            .collect();
        let schema = Arc::new(Schema::new(fields));

        Ok(Self {
            sql_name,
            authorized: Arc::new(authorized),
            generate_fn: generate_fn.into(),
            params,
            output_schema_spec,
            schema,
            budget,
        })
    }

    /// Returns the Arrow output schema produced by this UDTF.
    #[must_use]
    pub fn output_schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }
}

impl TableFunctionImpl for RocTableFunction {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if args.len() != self.params.len() {
            return Err(DataFusionError::Plan(format!(
                "Roc UDTF `{}` expects {} argument(s), got {}",
                self.sql_name,
                self.params.len(),
                args.len()
            )));
        }

        let mut call_args = Vec::with_capacity(args.len());
        for arg in args {
            let Expr::Literal(sv, _) = arg else {
                return Err(DataFusionError::Plan(format!(
                    "Roc UDTF `{}` requires literal scalar arguments, got `{arg}`",
                    self.sql_name
                )));
            };
            call_args.push(scalar_to_script_value(sv)?);
        }

        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, self.budget);
        let env = eval.load_module(&self.authorized).map_err(|err| {
            DataFusionError::Execution(format!("Roc UDTF `{}` load error: {err}", self.sql_name))
        })?;
        let out = eval
            .call_function(&env, &self.generate_fn, &call_args)
            .map_err(|err| {
                DataFusionError::Execution(format!(
                    "Roc UDTF `{}` execution error: {err}",
                    self.sql_name
                ))
            })?
            .value;

        let rows = out.as_list().ok_or_else(|| {
            DataFusionError::Execution(format!(
                "Roc UDTF `{}` must return List Record, got {}",
                self.sql_name,
                out.type_name()
            ))
        })?;

        let mut columns = Vec::with_capacity(self.output_schema_spec.len());
        for (col_name, col_ty) in &self.output_schema_spec {
            let mut col_vals: Vec<Option<ScriptValue>> = Vec::with_capacity(rows.len());
            for row in rows {
                let rec = row.as_record().ok_or_else(|| {
                    DataFusionError::Execution(format!(
                        "Roc UDTF `{}` row must be a Record, got {}",
                        self.sql_name,
                        row.type_name()
                    ))
                })?;
                col_vals.push(rec.get(col_name.as_str()).cloned());
            }
            columns.push(script_values_to_arrow_array(&col_vals, col_ty)?);
        }

        let batch = RecordBatch::try_new(Arc::clone(&self.schema), columns)?;
        let table = MemTable::try_new(Arc::clone(&self.schema), vec![vec![batch]])?;
        Ok(Arc::new(table))
    }
}
