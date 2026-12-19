//! Validated Arrow ↔ Roc type mappings, UDF registration specs, and Arrow/ScriptValue codecs.

use std::collections::BTreeMap;
use std::sync::Arc;

use arrow_array::builder::{
    BinaryBuilder, BooleanBuilder, Date32Builder, Decimal128Builder, Float64Builder, Int64Builder,
    ListBuilder, StringBuilder, StructBuilder, TimestampMicrosecondBuilder,
};
use arrow_array::cast::AsArray;
use arrow_array::types::{
    Date32Type, Decimal128Type, Float64Type, Int32Type, Int64Type, TimestampMicrosecondType,
};
use arrow_array::{Array, ArrayRef, BooleanArray, Float64Array, Int64Array};
use arrow_buffer::NullBuffer;
use arrow_schema::{DataType, Field, Fields, TimeUnit};
use datafusion::common::{DataFusionError, Result as DfResult, ScalarValue};
use datafusion::logical_expr::Volatility;
use roc_forge_script::{EvalBudget, ScriptValue};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Domain errors raised while validating, compiling, or executing Roc DataFusion UDFs.
#[derive(Debug, Error)]
pub enum RocUdfError {
    #[error("Roc script verification/authorization error: {0}")]
    Script(#[from] roc_forge_script::ScriptError),

    #[error("invalid UDF registration `{udf_name}`: {reason}")]
    InvalidSpec { udf_name: String, reason: String },

    #[error("monoid algebraic law violation in UDAF `{udf_name}`: {reason}")]
    MonoidLawViolation { udf_name: String, reason: String },

    #[error("Arrow/Roc type conversion error: {0}")]
    TypeConversion(String),

    #[error("DataFusion SQL execution error: {0}")]
    Execution(String),
}

/// Supported Arrow column types mapped cleanly to Roc 0.1.0 values.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UdfArrowType {
    Int64,
    Float64,
    Boolean,
    Utf8,
    Date32,
    TimestampMicrosUtc,
    Decimal128 { precision: u8, scale: i8 },
    Binary,
    Struct { fields: Vec<(String, Self)> },
    List { element: Box<Self> },
}

impl UdfArrowType {
    /// Converts to the canonical Arrow `DataType`.
    #[must_use]
    pub fn to_arrow(&self) -> DataType {
        match self {
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::Boolean => DataType::Boolean,
            Self::Utf8 => DataType::Utf8,
            Self::Date32 => DataType::Date32,
            Self::TimestampMicrosUtc => {
                DataType::Timestamp(TimeUnit::Microsecond, Some(Arc::from("UTC")))
            }
            Self::Decimal128 { precision, scale } => DataType::Decimal128(*precision, *scale),
            Self::Binary => DataType::Binary,
            Self::Struct { fields } => DataType::Struct(
                fields
                    .iter()
                    .map(|(name, ty)| Arc::new(Field::new(name, ty.to_arrow(), true)))
                    .collect::<Fields>(),
            ),
            Self::List { element } => {
                DataType::List(Arc::new(Field::new("item", element.to_arrow(), true)))
            }
        }
    }

    /// True if this Arrow type can flow through Tier 1 `DirectWasm` 8-byte primitive columnar ABI.
    #[must_use]
    pub const fn is_direct_wasm_primitive(&self) -> bool {
        matches!(
            self,
            Self::Int64
                | Self::Float64
                | Self::Boolean
                | Self::Date32
                | Self::TimestampMicrosUtc
        )
    }
}

/// Controls how NULL inputs are presented to a Roc Scalar UDF.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NullBehavior {
    /// Default strict propagation: if any argument is NULL, output is NULL without invoking Roc.
    #[default]
    NullPropagating,
    /// Null-aware: passes `Some(v)` / `None` tag values into Roc so the function can handle NULLs.
    NullAware,
}

/// DataFusion optimizer volatility classification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UdfVolatility {
    /// Pure deterministic function (enables constant folding & predicate pushdown).
    #[default]
    Immutable,
    /// Constant within a single query execution.
    Stable,
}

impl UdfVolatility {
    #[must_use]
    pub const fn to_df(self) -> Volatility {
        match self {
            Self::Immutable => Volatility::Immutable,
            Self::Stable => Volatility::Stable,
        }
    }
}

/// Algebraic kind of a Roc DataFusion UDF.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UdfKind {
    Scalar {
        entry_fn: String,
        params: Vec<UdfArrowType>,
        return_type: UdfArrowType,
        #[serde(default)]
        null_behavior: NullBehavior,
        #[serde(default)]
        volatility: UdfVolatility,
    },
    MonoidalAggregate {
        init_fn: String,
        update_fn: String,
        merge_fn: String,
        evaluate_fn: String,
        params: Vec<UdfArrowType>,
        return_type: UdfArrowType,
    },
    Window {
        eval_partition_fn: String,
        params: Vec<UdfArrowType>,
        return_type: UdfArrowType,
    },
    Table {
        generate_fn: String,
        params: Vec<UdfArrowType>,
        output_schema: Vec<(String, UdfArrowType)>,
    },
}

/// Execution engine tier selected for a Roc UDF.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UdfEnginePreference {
    /// Automatically choose Tier 1 `DirectWasm` when signature is primitive, else `Eval`/`ComponentWasm`.
    #[default]
    Auto,
    /// Require Tier 1 `DirectWasm` (fails if signature uses strings/records/lists).
    DirectWasm,
    /// Force `roc-forge-eval` interpreter (ideal for Draft debugging & equivalence testing).
    Eval,
}

/// Complete registration specification for a Roc DataFusion UDF.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RocUdfSpec {
    /// SQL-callable name (e.g. `roc_risk_adjusted_notional`).
    pub sql_name: String,
    /// Roc module identifier for diagnostics.
    pub module_name: String,
    /// Roc 0.1.0 source code.
    pub source: String,
    /// Algebraic UDF kind & Arrow signature.
    pub kind: UdfKind,
    /// Execution tier preference.
    #[serde(default)]
    pub engine_preference: UdfEnginePreference,
    /// Resource budget enforced per DataFusion `RecordBatch`.
    #[serde(default = "EvalBudget::data_udf_default")]
    pub budget: EvalBudget,
}

/// Computes the combined Arrow validity bitmap across all input arrays (bitwise AND).
#[must_use]
pub fn intersect_null_buffers(arrays: &[ArrayRef]) -> Option<NullBuffer> {
    arrays
        .iter()
        .fold(None, |acc, arr| NullBuffer::union(acc.as_ref(), arr.nulls()))
}

/// Extracts a single element at `row` from an Arrow array into a [`ScriptValue`].
/// Returns `Ok(None)` when the cell is SQL NULL.
pub fn arrow_cell_to_script_value(
    array: &dyn Array,
    expected: &UdfArrowType,
    row: usize,
) -> DfResult<Option<ScriptValue>> {
    if array.is_null(row) {
        return Ok(None);
    }
    let val = match expected {
        UdfArrowType::Int64 => {
            if let Some(a) = array.as_primitive_opt::<Int64Type>() {
                ScriptValue::I64(a.value(row))
            } else if let Some(a) = array.as_primitive_opt::<Int32Type>() {
                ScriptValue::I64(i64::from(a.value(row)))
            } else {
                return Err(DataFusionError::Execution(format!(
                    "expected Int64/Int32 column, got {:?}",
                    array.data_type()
                )));
            }
        }
        UdfArrowType::Float64 => {
            if let Some(a) = array.as_primitive_opt::<Float64Type>() {
                ScriptValue::F64(a.value(row))
            } else if let Some(a) = array.as_primitive_opt::<Int64Type>() {
                #[allow(clippy::cast_precision_loss)]
                ScriptValue::F64(a.value(row) as f64)
            } else {
                return Err(DataFusionError::Execution(format!(
                    "expected Float64 column, got {:?}",
                    array.data_type()
                )));
            }
        }
        UdfArrowType::Boolean => {
            let a = array
                .as_boolean_opt()
                .ok_or_else(|| DataFusionError::Execution("expected Boolean column".to_owned()))?;
            ScriptValue::Bool(a.value(row))
        }
        UdfArrowType::Utf8 => {
            if let Some(a) = array.as_string_opt::<i32>() {
                ScriptValue::str(a.value(row))
            } else if let Some(a) = array.as_string_opt::<i64>() {
                ScriptValue::str(a.value(row))
            } else if let Some(a) = array.as_string_view_opt() {
                ScriptValue::str(a.value(row))
            } else {
                return Err(DataFusionError::Execution(format!(
                    "expected Utf8/LargeUtf8/Utf8View column, got {:?}",
                    array.data_type()
                )));
            }
        }
        UdfArrowType::Date32 => {
            let a = array
                .as_primitive_opt::<Date32Type>()
                .ok_or_else(|| DataFusionError::Execution("expected Date32 column".to_owned()))?;
            ScriptValue::I64(i64::from(a.value(row)))
        }
        UdfArrowType::TimestampMicrosUtc => {
            let a = array
                .as_primitive_opt::<TimestampMicrosecondType>()
                .ok_or_else(|| {
                    DataFusionError::Execution("expected Timestamp(Microsecond) column".to_owned())
                })?;
            ScriptValue::I64(a.value(row))
        }
        UdfArrowType::Decimal128 { scale, .. } => {
            let a = array
                .as_primitive_opt::<Decimal128Type>()
                .ok_or_else(|| {
                    DataFusionError::Execution("expected Decimal128 column".to_owned())
                })?;
            let raw = a.value(row);
            #[allow(clippy::cast_precision_loss)]
            let scaled = (raw as f64) / 10f64.powi(i32::from(*scale));
            ScriptValue::F64(scaled)
        }
        UdfArrowType::Binary => {
            if let Some(a) = array.as_binary_opt::<i32>() {
                ScriptValue::Bytes(Arc::from(a.value(row)))
            } else if let Some(a) = array.as_binary_opt::<i64>() {
                ScriptValue::Bytes(Arc::from(a.value(row)))
            } else {
                return Err(DataFusionError::Execution(format!(
                    "expected Binary column, got {:?}",
                    array.data_type()
                )));
            }
        }
        UdfArrowType::Struct { fields } => {
            let sa = array
                .as_struct_opt()
                .ok_or_else(|| DataFusionError::Execution("expected Struct column".to_owned()))?;
            let mut map = BTreeMap::new();
            for (idx, (fname, fty)) in fields.iter().enumerate() {
                let child = sa.column(idx);
                let cell = arrow_cell_to_script_value(child.as_ref(), fty, row)?
                    .unwrap_or(ScriptValue::Unit);
                map.insert(Arc::from(fname.as_str()), cell);
            }
            ScriptValue::record(map)
        }
        UdfArrowType::List { element } => {
            let la = array
                .as_list_opt::<i32>()
                .ok_or_else(|| DataFusionError::Execution("expected List column".to_owned()))?;
            let slice = la.value(row);
            let mut items = Vec::with_capacity(slice.len());
            for i in 0..slice.len() {
                let item = arrow_cell_to_script_value(slice.as_ref(), element, i)?
                    .unwrap_or(ScriptValue::Unit);
                items.push(item);
            }
            ScriptValue::list(items)
        }
    };
    Ok(Some(val))
}

/// Converts a slice of optional [`ScriptValue`] outputs into a typed Arrow [`ArrayRef`].
pub fn script_values_to_arrow_array(
    values: &[Option<ScriptValue>],
    ty: &UdfArrowType,
) -> DfResult<ArrayRef> {
    match ty {
        UdfArrowType::Int64 => {
            let mut b = Int64Builder::with_capacity(values.len());
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(sv) => {
                        let n = sv.as_i64().ok_or_else(|| {
                            DataFusionError::Execution(format!(
                                "Roc UDF returned {} where Int64 was expected",
                                sv.type_name()
                            ))
                        })?;
                        b.append_value(n);
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Float64 => {
            let mut b = Float64Builder::with_capacity(values.len());
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(sv) => {
                        let n = sv.as_f64().ok_or_else(|| {
                            DataFusionError::Execution(format!(
                                "Roc UDF returned {} where Float64 was expected",
                                sv.type_name()
                            ))
                        })?;
                        b.append_value(n);
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Boolean => {
            let mut b = BooleanBuilder::with_capacity(values.len());
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(ScriptValue::Bool(flag)) => b.append_value(*flag),
                    Some(ScriptValue::I64(n)) => b.append_value(*n != 0),
                    Some(sv) => {
                        return Err(DataFusionError::Execution(format!(
                            "Roc UDF returned {} where Boolean was expected",
                            sv.type_name()
                        )));
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Utf8 => {
            let mut b = StringBuilder::with_capacity(values.len(), values.len() * 16);
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(ScriptValue::Str(s)) => b.append_value(s.as_ref()),
                    Some(sv) => b.append_value(sv.to_string()),
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Date32 => {
            let mut b = Date32Builder::with_capacity(values.len());
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(sv) => {
                        let d = sv.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(
                            || {
                                DataFusionError::Execution(format!(
                                    "Roc UDF returned {} where Date32 (i32 days) was expected",
                                    sv.type_name()
                                ))
                            },
                        )?;
                        b.append_value(d);
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::TimestampMicrosUtc => {
            let mut b = TimestampMicrosecondBuilder::with_capacity(values.len())
                .with_timezone("UTC");
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(sv) => {
                        let us = sv.as_i64().ok_or_else(|| {
                            DataFusionError::Execution(format!(
                                "Roc UDF returned {} where Timestamp(us) was expected",
                                sv.type_name()
                            ))
                        })?;
                        b.append_value(us);
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Decimal128 { precision, scale } => {
            let mut b = Decimal128Builder::with_capacity(values.len())
                .with_precision_and_scale(*precision, *scale)
                .map_err(|e| DataFusionError::Execution(e.to_string()))?;
            let factor = 10f64.powi(i32::from(*scale));
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(sv) => {
                        let f = sv.as_f64().ok_or_else(|| {
                            DataFusionError::Execution(format!(
                                "Roc UDF returned {} where Decimal128 was expected",
                                sv.type_name()
                            ))
                        })?;
                        #[allow(clippy::cast_possible_truncation)]
                        let unscaled = (f * factor).round() as i128;
                        b.append_value(unscaled);
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Binary => {
            let mut b = BinaryBuilder::with_capacity(values.len(), values.len() * 16);
            for v in values {
                match v {
                    None => b.append_null(),
                    Some(ScriptValue::Bytes(bytes)) => b.append_value(bytes.as_ref()),
                    Some(ScriptValue::Str(s)) => b.append_value(s.as_bytes()),
                    Some(sv) => {
                        return Err(DataFusionError::Execution(format!(
                            "Roc UDF returned {} where Binary was expected",
                            sv.type_name()
                        )));
                    }
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::Struct { fields } => {
            let arrow_fields: Fields = fields
                .iter()
                .map(|(name, fty)| Arc::new(Field::new(name, fty.to_arrow(), true)))
                .collect();
            let mut sb = StructBuilder::from_fields(arrow_fields.clone(), values.len());
            for row_val in values {
                match row_val {
                    None => sb.append_null(),
                    Some(ScriptValue::Record(map)) => {
                        for (idx, (fname, fty)) in fields.iter().enumerate() {
                            let fv = map.get(fname.as_str());
                            append_struct_field(&mut sb, idx, fty, fv)?;
                        }
                        sb.append(true);
                    }
                    Some(sv) => {
                        return Err(DataFusionError::Execution(format!(
                            "Roc UDF returned {} where Struct/Record was expected",
                            sv.type_name()
                        )));
                    }
                }
            }
            Ok(Arc::new(sb.finish()))
        }
        UdfArrowType::List { element } => match element.as_ref() {
            UdfArrowType::Float64 => {
                let mut lb = ListBuilder::new(Float64Builder::new());
                for v in values {
                    match v {
                        None => lb.append_null(),
                        Some(ScriptValue::List(items)) => {
                            for item in items.iter() {
                                lb.values().append_value(item.as_f64().unwrap_or(0.0));
                            }
                            lb.append(true);
                        }
                        Some(sv) => {
                            return Err(DataFusionError::Execution(format!(
                                "Roc UDF returned {} where List<F64> was expected",
                                sv.type_name()
                            )));
                        }
                    }
                }
                Ok(Arc::new(lb.finish()))
            }
            UdfArrowType::Int64 => {
                let mut lb = ListBuilder::new(Int64Builder::new());
                for v in values {
                    match v {
                        None => lb.append_null(),
                        Some(ScriptValue::List(items)) => {
                            for item in items.iter() {
                                lb.values().append_value(item.as_i64().unwrap_or(0));
                            }
                            lb.append(true);
                        }
                        Some(sv) => {
                            return Err(DataFusionError::Execution(format!(
                                "Roc UDF returned {} where List<I64> was expected",
                                sv.type_name()
                            )));
                        }
                    }
                }
                Ok(Arc::new(lb.finish()))
            }
            UdfArrowType::Utf8 => {
                let mut lb = ListBuilder::new(StringBuilder::new());
                for v in values {
                    match v {
                        None => lb.append_null(),
                        Some(ScriptValue::List(items)) => {
                            for item in items.iter() {
                                lb.values().append_value(item.to_string());
                            }
                            lb.append(true);
                        }
                        Some(sv) => {
                            return Err(DataFusionError::Execution(format!(
                                "Roc UDF returned {} where List<Utf8> was expected",
                                sv.type_name()
                            )));
                        }
                    }
                }
                Ok(Arc::new(lb.finish()))
            }
            other => Err(DataFusionError::Execution(format!(
                "unsupported List element return type in Roc UDF: {other:?}"
            ))),
        },
    }
}

fn append_struct_field(
    sb: &mut StructBuilder,
    idx: usize,
    fty: &UdfArrowType,
    val: Option<&ScriptValue>,
) -> DfResult<()> {
    match fty {
        UdfArrowType::Float64 => {
            let b = sb.field_builder::<Float64Builder>(idx).ok_or_else(|| {
                DataFusionError::Execution("struct Float64Builder mismatch".to_owned())
            })?;
            match val.and_then(ScriptValue::as_f64) {
                Some(v) => b.append_value(v),
                None => b.append_null(),
            }
        }
        UdfArrowType::Int64 => {
            let b = sb.field_builder::<Int64Builder>(idx).ok_or_else(|| {
                DataFusionError::Execution("struct Int64Builder mismatch".to_owned())
            })?;
            match val.and_then(ScriptValue::as_i64) {
                Some(v) => b.append_value(v),
                None => b.append_null(),
            }
        }
        UdfArrowType::Boolean => {
            let b = sb.field_builder::<BooleanBuilder>(idx).ok_or_else(|| {
                DataFusionError::Execution("struct BooleanBuilder mismatch".to_owned())
            })?;
            match val.and_then(ScriptValue::as_bool) {
                Some(v) => b.append_value(v),
                None => b.append_null(),
            }
        }
        UdfArrowType::Utf8 => {
            let b = sb.field_builder::<StringBuilder>(idx).ok_or_else(|| {
                DataFusionError::Execution("struct StringBuilder mismatch".to_owned())
            })?;
            match val {
                Some(ScriptValue::Str(s)) => b.append_value(s.as_ref()),
                Some(other) => b.append_value(other.to_string()),
                None => b.append_null(),
            }
        }
        other => {
            return Err(DataFusionError::Execution(format!(
                "unsupported nested struct field return type: {other:?}"
            )));
        }
    }
    Ok(())
}

/// Converts a single [`ScriptValue`] into a DataFusion [`ScalarValue`].
pub fn script_value_to_scalar(val: Option<&ScriptValue>, ty: &UdfArrowType) -> DfResult<ScalarValue> {
    let Some(sv) = val else {
        return ScalarValue::try_from(&ty.to_arrow());
    };
    match ty {
        UdfArrowType::Int64 => Ok(ScalarValue::Int64(sv.as_i64())),
        UdfArrowType::Float64 => Ok(ScalarValue::Float64(sv.as_f64())),
        UdfArrowType::Boolean => Ok(ScalarValue::Boolean(sv.as_bool())),
        UdfArrowType::Utf8 => Ok(ScalarValue::Utf8(Some(
            sv.as_str().map_or_else(|| sv.to_string(), ToOwned::to_owned),
        ))),
        UdfArrowType::Date32 => Ok(ScalarValue::Date32(
            sv.as_i64().and_then(|n| i32::try_from(n).ok()),
        )),
        UdfArrowType::TimestampMicrosUtc => {
            Ok(ScalarValue::TimestampMicrosecond(sv.as_i64(), Some(Arc::from("UTC"))))
        }
        UdfArrowType::Binary => match sv {
            ScriptValue::Bytes(b) => Ok(ScalarValue::Binary(Some(b.to_vec()))),
            other => Ok(ScalarValue::Binary(Some(other.to_string().into_bytes()))),
        },
        other => {
            let arr = script_values_to_arrow_array(&[Some(sv.clone())], other)?;
            ScalarValue::try_from_array(&arr, 0)
        }
    }
}

/// Converts a DataFusion [`ScalarValue`] into a [`ScriptValue`].
pub fn scalar_to_script_value(sv: &ScalarValue) -> DfResult<ScriptValue> {
    match sv {
        ScalarValue::Int64(Some(n)) => Ok(ScriptValue::I64(*n)),
        ScalarValue::Int32(Some(n)) => Ok(ScriptValue::I64(i64::from(*n))),
        ScalarValue::Float64(Some(f)) => Ok(ScriptValue::F64(*f)),
        ScalarValue::Boolean(Some(b)) => Ok(ScriptValue::Bool(*b)),
        ScalarValue::Utf8(Some(s)) | ScalarValue::LargeUtf8(Some(s)) | ScalarValue::Utf8View(Some(s)) => {
            Ok(ScriptValue::str(s.as_str()))
        }
        ScalarValue::Date32(Some(d)) => Ok(ScriptValue::I64(i64::from(*d))),
        ScalarValue::TimestampMicrosecond(Some(us), _) => Ok(ScriptValue::I64(*us)),
        ScalarValue::Binary(Some(b)) => Ok(ScriptValue::Bytes(Arc::from(b.as_slice()))),
        other if other.is_null() => Ok(ScriptValue::none()),
        other => Err(DataFusionError::Execution(format!(
            "unsupported ScalarValue argument for Roc UDF/UDTF: {other:?}"
        ))),
    }
}

/// Extracts primitive `f64` vector from an Arrow array (filling NULLs with `0.0` for strict masking).
pub fn extract_f64_vec(arr: &dyn Array) -> DfResult<Vec<f64>> {
    if let Some(a) = arr.as_primitive_opt::<Float64Type>() {
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0.0 } else { a.value(i) }).collect())
    } else if let Some(a) = arr.as_primitive_opt::<Int64Type>() {
        #[allow(clippy::cast_precision_loss)]
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0.0 } else { a.value(i) as f64 }).collect())
    } else {
        Err(DataFusionError::Execution(format!(
            "expected Float64 array for DirectWasm batch, got {:?}",
            arr.data_type()
        )))
    }
}

/// Extracts primitive `i64` vector from an Arrow Int64/Int32/Bool/Date32/Timestamp array.
pub fn extract_i64_vec(arr: &dyn Array) -> DfResult<Vec<i64>> {
    if let Some(a) = arr.as_primitive_opt::<Int64Type>() {
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0 } else { a.value(i) }).collect())
    } else if let Some(a) = arr.as_primitive_opt::<Int32Type>() {
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0 } else { i64::from(a.value(i)) }).collect())
    } else if let Some(a) = arr.as_boolean_opt() {
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0 } else { i64::from(a.value(i)) }).collect())
    } else if let Some(a) = arr.as_primitive_opt::<Date32Type>() {
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0 } else { i64::from(a.value(i)) }).collect())
    } else if let Some(a) = arr.as_primitive_opt::<TimestampMicrosecondType>() {
        Ok((0..a.len()).map(|i| if a.is_null(i) { 0 } else { a.value(i) }).collect())
    } else {
        Err(DataFusionError::Execution(format!(
            "expected Int64/Bool/Date32/Timestamp array for DirectWasm batch, got {:?}",
            arr.data_type()
        )))
    }
}

/// Builds a typed primitive Arrow array from raw `f64` or `i64` outputs plus a combined NULL mask.
pub fn build_primitive_arrow_output(
    ret_ty: &UdfArrowType,
    raw_f64: Option<Vec<f64>>,
    raw_i64: Option<Vec<i64>>,
    nulls: Option<NullBuffer>,
) -> DfResult<ArrayRef> {
    match ret_ty {
        UdfArrowType::Float64 => {
            let vals = raw_f64.ok_or_else(|| {
                DataFusionError::Execution("missing f64 buffer for Float64 return".to_owned())
            })?;
            Ok(Arc::new(Float64Array::new(vals.into(), nulls)))
        }
        UdfArrowType::Int64 => {
            let vals = raw_i64.ok_or_else(|| {
                DataFusionError::Execution("missing i64 buffer for Int64 return".to_owned())
            })?;
            Ok(Arc::new(Int64Array::new(vals.into(), nulls)))
        }
        UdfArrowType::Boolean => {
            let vals = raw_i64.ok_or_else(|| {
                DataFusionError::Execution("missing i64 buffer for Boolean return".to_owned())
            })?;
            let bools: Vec<Option<bool>> = vals
                .into_iter()
                .enumerate()
                .map(|(i, v)| {
                    if nulls.as_ref().is_some_and(|nb| nb.is_null(i)) {
                        None
                    } else {
                        Some(v != 0)
                    }
                })
                .collect();
            Ok(Arc::new(BooleanArray::from(bools)))
        }
        UdfArrowType::Date32 => {
            let vals = raw_i64.ok_or_else(|| {
                DataFusionError::Execution("missing i64 buffer for Date32 return".to_owned())
            })?;
            let mut b = Date32Builder::with_capacity(vals.len());
            for (i, v) in vals.into_iter().enumerate() {
                if nulls.as_ref().is_some_and(|nb| nb.is_null(i)) {
                    b.append_null();
                } else {
                    b.append_value(i32::try_from(v).unwrap_or(0));
                }
            }
            Ok(Arc::new(b.finish()))
        }
        UdfArrowType::TimestampMicrosUtc => {
            let vals = raw_i64.ok_or_else(|| {
                DataFusionError::Execution("missing i64 buffer for Timestamp return".to_owned())
            })?;
            let mut b = TimestampMicrosecondBuilder::with_capacity(vals.len())
                .with_timezone("UTC");
            for (i, v) in vals.into_iter().enumerate() {
                if nulls.as_ref().is_some_and(|nb| nb.is_null(i)) {
                    b.append_null();
                } else {
                    b.append_value(v);
                }
            }
            Ok(Arc::new(b.finish()))
        }
        other => Err(DataFusionError::Execution(format!(
            "DirectWasm primitive output cannot build Arrow type {other:?}"
        ))),
    }
}
