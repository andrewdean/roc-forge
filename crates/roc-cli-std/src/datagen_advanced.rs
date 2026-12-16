//! Advanced Arrow 58 synthetic data generation engines (`#![forbid(unsafe_code)]`):
//! 1. Correlated multi-table relational datasets with uniform & Zipfian foreign keys,
//!    cross-column derived math, and conditional mappings (`generate_relational_tables`).
//! 2. Multi-series time-series with drift, seasonality, regime shifts, and labeled
//!    ground-truth anomalies (`generate_timeseries_batches`).
//! 3. Non-destructive Data-Quality fault injection (`inject_anomalies_batches`).
//! 4. Schema-driven synthesis directly from Open Data Contract Standard (ODCS v2/v3)
//!    YAML/JSON contracts (`parse_odcs_contract`, `generate_from_odcs_contract`).

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use arrow_array::{
    Array, ArrayRef, BooleanArray, Date32Array, Float64Array, Int64Array, RecordBatch, StringArray,
    TimestampMillisecondArray,
};
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use serde_json::Value;

use crate::datagen::{FastRng, generate_batches, item_seed};

// ===========================================================================
// 1. Correlated Multi-Table Relational Generator
// ===========================================================================

/// Specification of one table inside a correlated multi-table relational dataset.
#[derive(Debug, Clone)]
pub struct RelationalTableDef {
    pub name: String,
    pub rows: u64,
    pub columns: Vec<(String, String)>,
}

/// Generated table batches keyed by table name.
pub type GeneratedTableMap = BTreeMap<String, (SchemaRef, Vec<RecordBatch>)>;

enum RelColPlan {
    Base {
        name: String,
        spec: String,
    },
    FkUniform {
        name: String,
        parent_table: String,
        parent_col: String,
    },
    FkZipf {
        name: String,
        parent_table: String,
        parent_col: String,
        alpha: f64,
    },
    Derived {
        name: String,
        op: String,
        col_a: String,
        arg_b: String,
        arg_c: Option<String>,
    },
    Conditional {
        name: String,
        source_col: String,
        mapping: Vec<(String, String)>,
        default_val: String,
    },
}

/// Generates multiple correlated tables in topological order, resolving `fk:`, `fk_zipf:`,
/// `conditional:`, and `derived:` column specs with 100% referential integrity.
pub fn generate_relational_tables(
    master_seed: u64,
    defs: &[RelationalTableDef],
) -> Result<GeneratedTableMap, String> {
    let mut generated: GeneratedTableMap = BTreeMap::new();

    for (t_idx, def) in defs.iter().enumerate() {
        if def.columns.is_empty() {
            return Err(format!("relational table `{}` has no columns", def.name));
        }
        let table_seed = item_seed(master_seed, u64::try_from(t_idx + 1).unwrap_or(1));
        let plans = parse_relational_plans(&def.columns)?;

        // Phase A: Generate all independent base columns via Rayon `generate_batches`
        let base_specs: Vec<(String, String)> = plans
            .iter()
            .filter_map(|p| match p {
                RelColPlan::Base { name, spec } => Some((name.clone(), spec.clone())),
                _ => None,
            })
            .collect();

        let mut col_map: BTreeMap<String, (Field, ArrayRef)> = BTreeMap::new();
        let row_count = usize::try_from(def.rows).unwrap_or(0);
        if !base_specs.is_empty() && row_count > 0 {
            let (base_schema, base_batches) =
                generate_batches(def.rows, def.rows.max(1), table_seed, base_specs)?;
            let batch = concat_single_batch(&base_schema, &base_batches)?;
            for (idx, field) in base_schema.fields().iter().enumerate() {
                col_map.insert(
                    field.name().clone(),
                    ((**field).clone(), Arc::clone(batch.column(idx))),
                );
            }
        }

        // Phase B: Resolve foreign-key columns (`fk:` and `fk_zipf:`)
        for (c_idx, plan) in plans.iter().enumerate() {
            let col_seed = item_seed(table_seed, u64::try_from(c_idx + 100).unwrap_or(100));
            match plan {
                RelColPlan::FkUniform {
                    name,
                    parent_table,
                    parent_col,
                } => {
                    let (field, arr) = sample_fk_column(
                        &generated,
                        parent_table,
                        parent_col,
                        name,
                        row_count,
                        col_seed,
                        None,
                    )?;
                    col_map.insert(name.clone(), (field, arr));
                }
                RelColPlan::FkZipf {
                    name,
                    parent_table,
                    parent_col,
                    alpha,
                } => {
                    let (field, arr) = sample_fk_column(
                        &generated,
                        parent_table,
                        parent_col,
                        name,
                        row_count,
                        col_seed,
                        Some(*alpha),
                    )?;
                    col_map.insert(name.clone(), (field, arr));
                }
                _ => {}
            }
        }

        // Phase C: Resolve conditional and derived cross-column expressions in declared order
        for plan in &plans {
            match plan {
                RelColPlan::Conditional {
                    name,
                    source_col,
                    mapping,
                    default_val,
                } => {
                    let (field, arr) =
                        eval_conditional_col(&col_map, name, source_col, mapping, default_val)?;
                    col_map.insert(name.clone(), (field, arr));
                }
                RelColPlan::Derived {
                    name,
                    op,
                    col_a,
                    arg_b,
                    arg_c,
                } => {
                    let (field, arr) =
                        eval_derived_col(&col_map, name, op, col_a, arg_b, arg_c.as_deref())?;
                    col_map.insert(name.clone(), (field, arr));
                }
                _ => {}
            }
        }

        // Assemble final RecordBatch preserving exact declared column order
        let mut fields = Vec::with_capacity(def.columns.len());
        let mut arrays = Vec::with_capacity(def.columns.len());
        for (col_name, _) in &def.columns {
            let (field, arr) = col_map
                .get(col_name)
                .ok_or_else(|| format!("table `{}` missing resolved column `{col_name}`", def.name))?;
            fields.push(field.clone());
            arrays.push(Arc::clone(arr));
        }
        let schema = Arc::new(Schema::new(fields));
        let batches = if row_count == 0 {
            Vec::new()
        } else {
            vec![
                RecordBatch::try_new(Arc::clone(&schema), arrays)
                    .map_err(|e| format!("relational table `{}` batch build: {e}", def.name))?,
            ]
        };
        generated.insert(def.name.clone(), (schema, batches));
    }

    Ok(generated)
}

fn parse_relational_plans(columns: &[(String, String)]) -> Result<Vec<RelColPlan>, String> {
    columns
        .iter()
        .map(|(name, spec)| {
            if let Some(rest) = spec.strip_prefix("fk:") {
                let (pt, pc) = rest.split_once('.').ok_or_else(|| {
                    format!("column `{name}`: `fk:` spec must be `fk:<parent_table>.<parent_col>`")
                })?;
                Ok(RelColPlan::FkUniform {
                    name: name.clone(),
                    parent_table: pt.to_owned(),
                    parent_col: pc.to_owned(),
                })
            } else if let Some(rest) = spec.strip_prefix("fk_zipf:") {
                let parts: Vec<&str> = rest.split(':').collect();
                let (pt, pc) = parts
                    .first()
                    .and_then(|p| p.split_once('.'))
                    .ok_or_else(|| {
                        format!(
                            "column `{name}`: `fk_zipf:` must be `fk_zipf:<parent_table>.<parent_col>:<alpha>`"
                        )
                    })?;
                let alpha = parts
                    .get(1)
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(1.2)
                    .max(0.1);
                Ok(RelColPlan::FkZipf {
                    name: name.clone(),
                    parent_table: pt.to_owned(),
                    parent_col: pc.to_owned(),
                    alpha,
                })
            } else if let Some(rest) = spec.strip_prefix("derived:") {
                let parts: Vec<&str> = rest.split(':').collect();
                if parts.len() < 3 {
                    return Err(format!(
                        "column `{name}`: `derived:` must be `derived:<op>:<colA>:<colB>`"
                    ));
                }
                Ok(RelColPlan::Derived {
                    name: name.clone(),
                    op: parts[0].to_owned(),
                    col_a: parts[1].to_owned(),
                    arg_b: parts[2].to_owned(),
                    arg_c: parts.get(3).map(|s| (*s).to_owned()),
                })
            } else if let Some(rest) = spec.strip_prefix("conditional:") {
                let (source_col, rules_str) = rest.split_once(':').ok_or_else(|| {
                    format!(
                        "column `{name}`: `conditional:` must be `conditional:<src_col>:k1=v1|*=default`"
                    )
                })?;
                let mut mapping = Vec::new();
                let mut default_val = String::new();
                for pair in rules_str.split('|').filter(|s| !s.is_empty()) {
                    if let Some((k, v)) = pair.split_once('=') {
                        if k == "*" {
                            v.clone_into(&mut default_val);
                        } else {
                            mapping.push((k.to_owned(), v.to_owned()));
                        }
                    }
                }
                Ok(RelColPlan::Conditional {
                    name: name.clone(),
                    source_col: source_col.to_owned(),
                    mapping,
                    default_val,
                })
            } else {
                Ok(RelColPlan::Base {
                    name: name.clone(),
                    spec: spec.clone(),
                })
            }
        })
        .collect()
}

fn concat_single_batch(schema: &SchemaRef, batches: &[RecordBatch]) -> Result<RecordBatch, String> {
    if batches.len() == 1 {
        return Ok(batches[0].clone());
    }
    arrow_select::concat::concat_batches(schema, batches)
        .map_err(|e| format!("concat arrow batches: {e}"))
}

fn sample_fk_column(
    generated: &GeneratedTableMap,
    parent_table: &str,
    parent_col: &str,
    out_name: &str,
    row_count: usize,
    seed: u64,
    zipf_alpha: Option<f64>,
) -> Result<(Field, ArrayRef), String> {
    let (p_schema, p_batches) = generated.get(parent_table).ok_or_else(|| {
        format!(
            "FK `{out_name}` references unknown or not-yet-generated parent table `{parent_table}`"
        )
    })?;
    let col_idx = p_schema.index_of(parent_col).map_err(|_| {
        format!("FK `{out_name}` references missing column `{parent_col}` on `{parent_table}`")
    })?;
    let p_batch = concat_single_batch(p_schema, p_batches)?;
    let p_arr = p_batch.column(col_idx);
    let p_len = p_arr.len();
    if p_len == 0 {
        return Err(format!(
            "FK `{out_name}` cannot sample from empty parent table `{parent_table}`"
        ));
    }

    let indices = build_sample_indices(p_len, row_count, seed, zipf_alpha);
    let out_field = Field::new(out_name, p_arr.data_type().clone(), false);
    let sampled: ArrayRef = match p_arr.data_type() {
        DataType::Utf8 => {
            let src = p_arr
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| format!("parent column `{parent_col}` not StringArray"))?;
            let vals: Vec<&str> = indices.iter().map(|&i| src.value(i)).collect();
            Arc::new(StringArray::from(vals))
        }
        DataType::Int64 => {
            let src = p_arr
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| format!("parent column `{parent_col}` not Int64Array"))?;
            let vals: Vec<i64> = indices.iter().map(|&i| src.value(i)).collect();
            Arc::new(Int64Array::from(vals))
        }
        DataType::Float64 => {
            let src = p_arr
                .as_any()
                .downcast_ref::<Float64Array>()
                .ok_or_else(|| format!("parent column `{parent_col}` not Float64Array"))?;
            let vals: Vec<f64> = indices.iter().map(|&i| src.value(i)).collect();
            Arc::new(Float64Array::from(vals))
        }
        DataType::Date32 => {
            let src = p_arr
                .as_any()
                .downcast_ref::<Date32Array>()
                .ok_or_else(|| format!("parent column `{parent_col}` not Date32Array"))?;
            let vals: Vec<i32> = indices.iter().map(|&i| src.value(i)).collect();
            Arc::new(Date32Array::from(vals))
        }
        other => {
            return Err(format!(
                "FK `{out_name}` unsupported parent column type `{other:?}`"
            ));
        }
    };
    Ok((out_field, sampled))
}

fn build_sample_indices(
    parent_len: usize,
    row_count: usize,
    seed: u64,
    zipf_alpha: Option<f64>,
) -> Vec<usize> {
    let mut rng = FastRng::new(seed);
    let Some(alpha) = zipf_alpha else {
        let n = u64::try_from(parent_len).unwrap_or(1);
        return (0..row_count)
            .map(|_| usize::try_from(rng.next_u64() % n).unwrap_or(0))
            .collect();
    };

    // Build Zipfian CDF over parent indices 0..parent_len
    let mut cdf = Vec::with_capacity(parent_len);
    let mut total = 0.0_f64;
    for rank in 1..=parent_len {
        #[allow(clippy::cast_precision_loss)]
        let w = 1.0 / (rank as f64).powf(alpha);
        total += w;
        cdf.push(total);
    }
    (0..row_count)
        .map(|_| {
            let target = rng.next_f64_unit() * total;
            let idx = cdf.partition_point(|&c| c < target);
            idx.min(parent_len.saturating_sub(1))
        })
        .collect()
}

fn array_to_f64_vec(arr: &ArrayRef, col_name: &str) -> Result<Vec<f64>, String> {
    match arr.data_type() {
        DataType::Float64 => {
            let a = arr
                .as_any()
                .downcast_ref::<Float64Array>()
                .ok_or_else(|| format!("column `{col_name}` not Float64"))?;
            Ok((0..a.len())
                .map(|i| if a.is_null(i) { 0.0 } else { a.value(i) })
                .collect())
        }
        DataType::Int64 => {
            let a = arr
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| format!("column `{col_name}` not Int64"))?;
            #[allow(clippy::cast_precision_loss)]
            Ok((0..a.len())
                .map(|i| if a.is_null(i) { 0.0 } else { a.value(i) as f64 })
                .collect())
        }
        other => Err(format!(
            "derived numeric column `{col_name}` must be Int64 or Float64, got `{other:?}`"
        )),
    }
}

fn array_to_string_vec(arr: &ArrayRef) -> Result<Vec<String>, String> {
    let fmt = ArrayFormatter::try_new(arr.as_ref(), &FormatOptions::default())
        .map_err(|e| format!("format column values: {e}"))?;
    Ok((0..arr.len()).map(|i| fmt.value(i).to_string()).collect())
}

fn eval_conditional_col(
    col_map: &BTreeMap<String, (Field, ArrayRef)>,
    out_name: &str,
    source_col: &str,
    mapping: &[(String, String)],
    default_val: &str,
) -> Result<(Field, ArrayRef), String> {
    let (_, src_arr) = col_map
        .get(source_col)
        .ok_or_else(|| format!("conditional `{out_name}` references missing column `{source_col}`"))?;
    let src_vals = array_to_string_vec(src_arr)?;
    let out_vals: Vec<&str> = src_vals
        .iter()
        .map(|s| {
            mapping
                .iter()
                .find(|(k, _)| k == s)
                .map_or(default_val, |(_, v)| v.as_str())
        })
        .collect();
    Ok((
        Field::new(out_name, DataType::Utf8, false),
        Arc::new(StringArray::from(out_vals)),
    ))
}

fn eval_derived_col(
    col_map: &BTreeMap<String, (Field, ArrayRef)>,
    out_name: &str,
    op: &str,
    col_a: &str,
    arg_b: &str,
    arg_c: Option<&str>,
) -> Result<(Field, ArrayRef), String> {
    let (_, arr_a) = col_map
        .get(col_a)
        .ok_or_else(|| format!("derived `{out_name}` references missing column `{col_a}`"))?;

    if op == "concat" {
        let sep = arg_b;
        let col_b = arg_c.ok_or_else(|| {
            format!("derived `{out_name}`: concat requires `derived:concat:<colA>:<sep>:<colB>`")
        })?;
        let (_, rhs_arr) = col_map
            .get(col_b)
            .ok_or_else(|| format!("derived `{out_name}` references missing column `{col_b}`"))?;
        let a_vals = array_to_string_vec(arr_a)?;
        let b_vals = array_to_string_vec(rhs_arr)?;
        let out: Vec<String> = a_vals
            .into_iter()
            .zip(b_vals)
            .map(|(a, b)| format!("{a}{sep}{b}"))
            .collect();
        return Ok((
            Field::new(out_name, DataType::Utf8, false),
            Arc::new(StringArray::from(out)),
        ));
    }

    let a_nums = array_to_f64_vec(arr_a, col_a)?;
    let b_nums: Vec<f64> = if let Some((_, arr_b)) = col_map.get(arg_b) {
        array_to_f64_vec(arr_b, arg_b)?
    } else if let Ok(scalar) = arg_b.parse::<f64>() {
        vec![scalar; a_nums.len()]
    } else {
        return Err(format!(
            "derived `{out_name}` second operand `{arg_b}` is neither an existing column nor a number"
        ));
    };

    let out: Vec<f64> = match op {
        "mul" => a_nums
            .iter()
            .zip(b_nums.iter())
            .map(|(a, b)| ((a * b) * 100.0).round() / 100.0)
            .collect(),
        "add" => a_nums
            .iter()
            .zip(b_nums.iter())
            .map(|(a, b)| ((a + b) * 100.0).round() / 100.0)
            .collect(),
        "sub" => a_nums
            .iter()
            .zip(b_nums.iter())
            .map(|(a, b)| ((a - b) * 100.0).round() / 100.0)
            .collect(),
        "bps" => a_nums
            .iter()
            .zip(b_nums.iter())
            .map(|(a, b)| ((a * b / 10_000.0) * 100.0).round() / 100.0)
            .collect(),
        other => {
            return Err(format!(
                "derived `{out_name}`: unsupported op `{other}` (mul, add, sub, bps, concat)"
            ));
        }
    };

    Ok((
        Field::new(out_name, DataType::Float64, false),
        Arc::new(Float64Array::from(out)),
    ))
}

// ===========================================================================
// 2. Time-Series Generator with Seasonality, Regime Shifts & Anomalies
// ===========================================================================

/// A regime shift triggered at a given step index during time-series synthesis.
#[derive(Debug, Clone)]
pub struct RegimeShift {
    pub at_step: u64,
    pub drift_delta: f64,
    pub vol_mult: f64,
    pub level_shift: f64,
}

/// Configuration for `DataGen.generate_timeseries!`.
#[derive(Debug, Clone)]
pub struct TimeSeriesSpec {
    pub series: Vec<String>,
    pub start_ms: i64,
    pub step_ms: i64,
    pub points: u64,
    pub seed: u64,
    pub base_value: f64,
    pub drift: f64,
    pub volatility: f64,
    pub seasonality_amp: f64,
    pub seasonality_period: f64,
    pub regimes: Vec<RegimeShift>,
    pub anomaly_rate: f64,
}

/// Generates a multi-series Arrow table with drift, sinusoidal seasonality, step-triggered
/// regime shifts, and ground-truth anomaly labels (`is_anomaly`, `anomaly_kind`).
pub fn generate_timeseries_batches(
    spec: &TimeSeriesSpec,
) -> Result<(SchemaRef, Vec<RecordBatch>), String> {
    if spec.series.is_empty() {
        return Err("generate_timeseries: `series` list must not be empty".to_owned());
    }
    let points = usize::try_from(spec.points).unwrap_or(0);
    let total = spec.series.len().saturating_mul(points);

    let schema = Arc::new(Schema::new(vec![
        Field::new("series_id", DataType::Utf8, false),
        Field::new("ts", DataType::Timestamp(TimeUnit::Millisecond, None), false),
        Field::new("step", DataType::Int64, false),
        Field::new("value", DataType::Float64, true),
        Field::new("regime", DataType::Int64, false),
        Field::new("is_anomaly", DataType::Boolean, false),
        Field::new("anomaly_kind", DataType::Utf8, false),
    ]));

    let mut series_ids = Vec::with_capacity(total);
    let mut timestamps = Vec::with_capacity(total);
    let mut steps = Vec::with_capacity(total);
    let mut values: Vec<Option<f64>> = Vec::with_capacity(total);
    let mut regimes_col = Vec::with_capacity(total);
    let mut is_anomaly = Vec::with_capacity(total);
    let mut anomaly_kind = Vec::with_capacity(total);

    let mut sorted_regimes = spec.regimes.clone();
    sorted_regimes.sort_by_key(|r| r.at_step);

    for (s_idx, series_name) in spec.series.iter().enumerate() {
        let mut rng = FastRng::new(item_seed(spec.seed, u64::try_from(s_idx + 1).unwrap_or(1)));
        let mut level = spec.base_value;
        let mut cur_drift = spec.drift;
        let mut cur_vol = spec.volatility;
        let mut cur_regime: i64 = 0;
        let mut next_regime_pos = 0usize;
        let mut flatline_rem = 0usize;
        let mut last_value = spec.base_value;

        for step_u in 0..spec.points {
            while next_regime_pos < sorted_regimes.len()
                && sorted_regimes[next_regime_pos].at_step == step_u
            {
                let r = &sorted_regimes[next_regime_pos];
                cur_drift += r.drift_delta;
                if r.vol_mult > 0.0 {
                    cur_vol *= r.vol_mult;
                }
                level += r.level_shift;
                cur_regime += 1;
                next_regime_pos += 1;
            }

            let step_i = i64::try_from(step_u).unwrap_or(i64::MAX);
            let ts = spec.start_ms.saturating_add(step_i.saturating_mul(spec.step_ms));
            #[allow(clippy::cast_precision_loss)]
            let seasonal = if spec.seasonality_period > 0.0 && spec.seasonality_amp != 0.0 {
                spec.seasonality_amp
                    * (std::f64::consts::TAU * (step_u as f64) / spec.seasonality_period).sin()
            } else {
                0.0
            };

            let shock = rng.next_normal(0.0, cur_vol.max(0.0));
            level += cur_drift + shock;
            let raw_val = level + seasonal;

            let (val_opt, anom_flag, anom_label) = if flatline_rem > 0 {
                flatline_rem -= 1;
                (Some(last_value), true, "flatline")
            } else if spec.anomaly_rate > 0.0 && rng.next_f64_unit() < spec.anomaly_rate {
                let kind_pick = rng.next_u64() % 4;
                let sigma = cur_vol.abs().max(1.0);
                match kind_pick {
                    0 => {
                        let spiked = ((raw_val + 6.0 * sigma) * 100.0).round() / 100.0;
                        (Some(spiked), true, "spike_up")
                    }
                    1 => {
                        let spiked = ((raw_val - 6.0 * sigma) * 100.0).round() / 100.0;
                        (Some(spiked), true, "spike_down")
                    }
                    2 => (None, true, "dropout_null"),
                    _ => {
                        flatline_rem = 3;
                        (Some(last_value), true, "flatline")
                    }
                }
            } else {
                let clean = (raw_val * 100.0).round() / 100.0;
                last_value = clean;
                (Some(clean), false, "none")
            };

            series_ids.push(series_name.as_str());
            timestamps.push(ts);
            steps.push(step_i);
            values.push(val_opt);
            regimes_col.push(cur_regime);
            is_anomaly.push(anom_flag);
            anomaly_kind.push(anom_label);
        }
    }

    let batch = RecordBatch::try_new(
        Arc::clone(&schema),
        vec![
            Arc::new(StringArray::from(series_ids)),
            Arc::new(TimestampMillisecondArray::from(timestamps)),
            Arc::new(Int64Array::from(steps)),
            Arc::new(Float64Array::from(values)),
            Arc::new(Int64Array::from(regimes_col)),
            Arc::new(BooleanArray::from(is_anomaly)),
            Arc::new(StringArray::from(anomaly_kind)),
        ],
    )
    .map_err(|e| format!("generate_timeseries batch build: {e}"))?;

    Ok((schema, vec![batch]))
}

// ===========================================================================
// 3. Non-Destructive Data-Quality Fault / Anomaly Injection
// ===========================================================================

/// Data-quality fault injection rule for `DataGen.inject_anomalies!`.
#[derive(Debug, Clone)]
pub enum AnomalyRule {
    NullSpike {
        column: String,
        rate: f64,
    },
    Duplicates {
        rate: f64,
    },
    Outliers {
        column: String,
        rate: f64,
        factor: f64,
    },
    CorruptValues {
        column: String,
        rate: f64,
        bad_value: String,
    },
    LateArrival {
        column: String,
        rate: f64,
        delay_ms: i64,
    },
}

/// Applies one or more DQ fault injection rules non-destructively to Arrow batches.
pub fn inject_anomalies_batches(
    schema: &SchemaRef,
    batches: &[RecordBatch],
    seed: u64,
    rules: &[AnomalyRule],
) -> Result<(SchemaRef, Vec<RecordBatch>), String> {
    if batches.is_empty() {
        return Ok((Arc::clone(schema), Vec::new()));
    }
    let mut batch = concat_single_batch(schema, batches)?;
    let mut cur_schema = Arc::clone(schema);

    for (r_idx, rule) in rules.iter().enumerate() {
        let mut rng = FastRng::new(item_seed(seed, u64::try_from(r_idx + 1).unwrap_or(1)));
        match rule {
            AnomalyRule::NullSpike { column, rate } => {
                let col_idx = cur_schema
                    .index_of(column)
                    .map_err(|_| format!("null_spike: unknown column `{column}`"))?;
                let (new_field, new_arr) =
                    apply_null_spike(cur_schema.field(col_idx), batch.column(col_idx), *rate, &mut rng)?;
                (cur_schema, batch) = replace_batch_column(&cur_schema, &batch, col_idx, new_field, new_arr)?;
            }
            AnomalyRule::Outliers {
                column,
                rate,
                factor,
            } => {
                let col_idx = cur_schema
                    .index_of(column)
                    .map_err(|_| format!("outliers: unknown column `{column}`"))?;
                let new_arr =
                    apply_outliers(batch.column(col_idx), column, *rate, *factor, &mut rng)?;
                let field = cur_schema.field(col_idx).clone();
                (cur_schema, batch) = replace_batch_column(&cur_schema, &batch, col_idx, field, new_arr)?;
            }
            AnomalyRule::CorruptValues {
                column,
                rate,
                bad_value,
            } => {
                let col_idx = cur_schema
                    .index_of(column)
                    .map_err(|_| format!("corrupt_values: unknown column `{column}`"))?;
                let new_arr =
                    apply_corrupt_values(batch.column(col_idx), column, *rate, bad_value, &mut rng)?;
                let field = cur_schema.field(col_idx).clone();
                (cur_schema, batch) = replace_batch_column(&cur_schema, &batch, col_idx, field, new_arr)?;
            }
            AnomalyRule::LateArrival {
                column,
                rate,
                delay_ms,
            } => {
                let col_idx = cur_schema
                    .index_of(column)
                    .map_err(|_| format!("late_arrival: unknown column `{column}`"))?;
                let new_arr =
                    apply_late_arrival(batch.column(col_idx), column, *rate, *delay_ms, &mut rng)?;
                let field = cur_schema.field(col_idx).clone();
                (cur_schema, batch) = replace_batch_column(&cur_schema, &batch, col_idx, field, new_arr)?;
            }
            AnomalyRule::Duplicates { rate } => {
                batch = apply_duplicates(&cur_schema, &batch, *rate, &mut rng)?;
            }
        }
    }

    Ok((cur_schema, vec![batch]))
}

fn replace_batch_column(
    schema: &SchemaRef,
    batch: &RecordBatch,
    col_idx: usize,
    new_field: Field,
    new_arr: ArrayRef,
) -> Result<(SchemaRef, RecordBatch), String> {
    let mut fields: Vec<Field> = schema.fields().iter().map(|f| (**f).clone()).collect();
    fields[col_idx] = new_field;
    let new_schema = Arc::new(Schema::new(fields));
    let mut cols: Vec<ArrayRef> = batch.columns().to_vec();
    cols[col_idx] = new_arr;
    let new_batch = RecordBatch::try_new(Arc::clone(&new_schema), cols)
        .map_err(|e| format!("rebuild batch after anomaly injection: {e}"))?;
    Ok((new_schema, new_batch))
}

fn apply_null_spike(
    field: &Field,
    arr: &ArrayRef,
    rate: f64,
    rng: &mut FastRng,
) -> Result<(Field, ArrayRef), String> {
    let nullable_field = Field::new(field.name(), field.data_type().clone(), true);
    let out: ArrayRef = match arr.data_type() {
        DataType::Utf8 => {
            let a = arr
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| "expected StringArray".to_owned())?;
            let vals: Vec<Option<&str>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) || rng.next_f64_unit() < rate {
                        None
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Arc::new(StringArray::from(vals))
        }
        DataType::Float64 => {
            let a = arr
                .as_any()
                .downcast_ref::<Float64Array>()
                .ok_or_else(|| "expected Float64Array".to_owned())?;
            let vals: Vec<Option<f64>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) || rng.next_f64_unit() < rate {
                        None
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Arc::new(Float64Array::from(vals))
        }
        DataType::Int64 => {
            let a = arr
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| "expected Int64Array".to_owned())?;
            let vals: Vec<Option<i64>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) || rng.next_f64_unit() < rate {
                        None
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Arc::new(Int64Array::from(vals))
        }
        DataType::Boolean => {
            let a = arr
                .as_any()
                .downcast_ref::<BooleanArray>()
                .ok_or_else(|| "expected BooleanArray".to_owned())?;
            let vals: Vec<Option<bool>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) || rng.next_f64_unit() < rate {
                        None
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Arc::new(BooleanArray::from(vals))
        }
        DataType::Timestamp(TimeUnit::Millisecond, None) => {
            let a = arr
                .as_any()
                .downcast_ref::<TimestampMillisecondArray>()
                .ok_or_else(|| "expected TimestampMillisecondArray".to_owned())?;
            let vals: Vec<Option<i64>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) || rng.next_f64_unit() < rate {
                        None
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Arc::new(TimestampMillisecondArray::from(vals))
        }
        other => {
            return Err(format!(
                "null_spike unsupported for column `{}` type `{other:?}`",
                field.name()
            ));
        }
    };
    Ok((nullable_field, out))
}

fn apply_outliers(
    arr: &ArrayRef,
    column: &str,
    rate: f64,
    factor: f64,
    rng: &mut FastRng,
) -> Result<ArrayRef, String> {
    match arr.data_type() {
        DataType::Float64 => {
            let a = arr
                .as_any()
                .downcast_ref::<Float64Array>()
                .ok_or_else(|| "expected Float64Array".to_owned())?;
            let vals: Vec<Option<f64>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) {
                        None
                    } else if rng.next_f64_unit() < rate {
                        Some(((a.value(i) * factor) * 100.0).round() / 100.0)
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Ok(Arc::new(Float64Array::from(vals)))
        }
        DataType::Int64 => {
            let a = arr
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| "expected Int64Array".to_owned())?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
            let vals: Vec<Option<i64>> = (0..a.len())
                .map(|i| {
                    if a.is_null(i) {
                        None
                    } else if rng.next_f64_unit() < rate {
                        Some(((a.value(i) as f64) * factor).round() as i64)
                    } else {
                        Some(a.value(i))
                    }
                })
                .collect();
            Ok(Arc::new(Int64Array::from(vals)))
        }
        other => Err(format!(
            "outliers: column `{column}` must be Float64 or Int64, got `{other:?}`"
        )),
    }
}

fn apply_corrupt_values(
    arr: &ArrayRef,
    column: &str,
    rate: f64,
    bad_value: &str,
    rng: &mut FastRng,
) -> Result<ArrayRef, String> {
    let a = arr
        .as_any()
        .downcast_ref::<StringArray>()
        .ok_or_else(|| format!("corrupt_values: column `{column}` must be Utf8"))?;
    let vals: Vec<Option<&str>> = (0..a.len())
        .map(|i| {
            if a.is_null(i) {
                None
            } else if rng.next_f64_unit() < rate {
                Some(bad_value)
            } else {
                Some(a.value(i))
            }
        })
        .collect();
    Ok(Arc::new(StringArray::from(vals)))
}

fn apply_late_arrival(
    arr: &ArrayRef,
    column: &str,
    rate: f64,
    delay_ms: i64,
    rng: &mut FastRng,
) -> Result<ArrayRef, String> {
    let a = arr
        .as_any()
        .downcast_ref::<TimestampMillisecondArray>()
        .ok_or_else(|| {
            format!("late_arrival: column `{column}` must be Timestamp(Millisecond)")
        })?;
    let vals: Vec<Option<i64>> = (0..a.len())
        .map(|i| {
            if a.is_null(i) {
                None
            } else if rng.next_f64_unit() < rate {
                Some(a.value(i).saturating_sub(delay_ms))
            } else {
                Some(a.value(i))
            }
        })
        .collect();
    Ok(Arc::new(TimestampMillisecondArray::from(vals)))
}

fn apply_duplicates(
    schema: &SchemaRef,
    batch: &RecordBatch,
    rate: f64,
    rng: &mut FastRng,
) -> Result<RecordBatch, String> {
    let n = batch.num_rows();
    if n == 0 || rate <= 0.0 {
        return Ok(batch.clone());
    }
    let mut dup_indices = Vec::new();
    for i in 0..n {
        if rng.next_f64_unit() < rate {
            dup_indices.push(u32::try_from(i).unwrap_or(0));
        }
    }
    if dup_indices.is_empty() {
        return Ok(batch.clone());
    }
    let idx_arr = arrow_array::UInt32Array::from(dup_indices);
    let dup_cols: Result<Vec<ArrayRef>, _> = batch
        .columns()
        .iter()
        .map(|c| {
            arrow_select::take::take(c.as_ref(), &idx_arr, None)
                .map_err(|e| format!("duplicate rows take: {e}"))
        })
        .collect();
    let dup_batch = RecordBatch::try_new(Arc::clone(schema), dup_cols?)
        .map_err(|e| format!("build duplicate batch: {e}"))?;
    arrow_select::concat::concat_batches(schema, &[batch.clone(), dup_batch])
        .map_err(|e| format!("concat duplicate rows: {e}"))
}

// ===========================================================================
// 4. ODCS (Open Data Contract Standard v2/v3) Schema Parser & Generator
// ===========================================================================

/// Inferred table synthesis specification derived from an ODCS YAML/JSON data contract.
#[derive(Debug, Clone)]
pub struct OdcsTableSpec {
    pub table: String,
    pub physical_name: String,
    pub columns: Vec<(String, String)>,
}

/// Parses an ODCS v2/v3 YAML or JSON contract file into synthetic [`OdcsTableSpec`] definitions.
pub fn parse_odcs_contract_file(path: &str) -> Result<Vec<OdcsTableSpec>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read ODCS contract `{path}`: {e}"))?;
    parse_odcs_contract_str(&raw)
}

/// Parses ODCS YAML/JSON text into synthetic [`OdcsTableSpec`] definitions.
pub fn parse_odcs_contract_str(raw: &str) -> Result<Vec<OdcsTableSpec>, String> {
    let doc: Value = serde_yaml::from_str(raw)
        .map_err(|e| format!("parse ODCS YAML/JSON: {e}"))?;
    let schema_entries = doc
        .get("schema")
        .and_then(Value::as_array)
        .ok_or_else(|| "ODCS contract missing top-level `schema` array".to_owned())?;

    let mut tables = Vec::new();
    for entry in schema_entries {
        let table_name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("table")
            .to_owned();
        let physical_name = entry
            .get("physicalName")
            .and_then(Value::as_str)
            .unwrap_or(&table_name)
            .to_owned();
        let Some(props) = entry.get("properties").and_then(Value::as_array) else {
            continue;
        };
        let mut columns = Vec::with_capacity(props.len());
        for prop in props {
            let Some(col_name) = prop.get("name").and_then(Value::as_str) else {
                continue;
            };
            let spec = infer_spec_from_odcs_property(col_name, prop);
            columns.push((col_name.to_owned(), spec));
        }
        if !columns.is_empty() {
            tables.push(OdcsTableSpec {
                table: table_name,
                physical_name,
                columns,
            });
        }
    }
    if tables.is_empty() {
        return Err("ODCS contract contains no schema tables with properties".to_owned());
    }
    Ok(tables)
}

/// Generates Arrow batches for the first table defined in an ODCS YAML/JSON contract file.
pub fn generate_from_odcs_file(
    contract_path: &str,
    rows: u64,
    seed: u64,
) -> Result<(OdcsTableSpec, SchemaRef, Vec<RecordBatch>), String> {
    let mut specs = parse_odcs_contract_file(contract_path)?;
    let first = specs.remove(0);
    let (schema, batches) = generate_batches(rows, rows.clamp(1, 250_000), seed, first.columns.clone())?;
    Ok((first, schema, batches))
}

fn infer_spec_from_odcs_property(col_name: &str, prop: &Value) -> String {
    let lower_name = col_name.to_ascii_lowercase();
    let logical = prop
        .get("logicalType")
        .and_then(Value::as_str)
        .unwrap_or("string")
        .to_ascii_lowercase();
    let physical = prop
        .get("physicalType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    let is_pk = prop.get("primaryKey").and_then(Value::as_bool).unwrap_or(false)
        || prop.get("unique").and_then(Value::as_bool).unwrap_or(false);
    let required = prop.get("required").and_then(Value::as_bool).unwrap_or(true)
        || is_pk
        || physical.contains("NOT NULL");

    let opts = prop.get("logicalTypeOptions");
    let min_opt = opts.and_then(|o| o.get("minimum")).and_then(Value::as_f64);
    let max_opt = opts.and_then(|o| o.get("maximum")).and_then(Value::as_f64);

    // 1. Explicit enum from logicalTypeOptions.enum, examples, or physicalType ENUM(...)
    if let Some(enum_vals) = extract_odcs_enum_values(prop, &physical) {
        let base = format!("cat:{}", enum_vals.join("|"));
        return wrap_optional(base, required);
    }

    // 2. Logical/physical type + domain-aware heuristics
    let base = match logical.as_str() {
        "integer" | "int" | "bigint" | "long" => {
            if is_pk {
                "seq_int:1:1".to_owned()
            } else if let (Some(lo), Some(hi)) = (min_opt, max_opt) {
                #[allow(clippy::cast_possible_truncation)]
                let lo_i = lo as i64;
                #[allow(clippy::cast_possible_truncation)]
                let hi_i = hi as i64;
                format!("int64:{lo_i}:{hi_i}")
            } else if lower_name.contains("qty")
                || lower_name.contains("quantity")
                || lower_name.contains("shares")
            {
                "int64:10:50000".to_owned()
            } else {
                "int64:1:10000".to_owned()
            }
        }
        "number" | "float" | "double" | "decimal" => {
            if let (Some(lo), Some(hi)) = (min_opt, max_opt) {
                format!("float64:{lo}:{hi}")
            } else if lower_name.contains("bps") || lower_name.contains("spread") {
                "normal:12.5:3.5".to_owned()
            } else if lower_name.contains("price") {
                "float64:15.0:450.0".to_owned()
            } else if lower_name.contains("notional")
                || lower_name.contains("amount")
                || lower_name.contains("aum")
            {
                "lognormal:10.5:1.1".to_owned()
            } else {
                "float64:1.0:1000.0".to_owned()
            }
        }
        "boolean" | "bool" => "bool".to_owned(),
        "date" => "date:2026-01-01:90".to_owned(),
        "timestamp" | "datetime" => "timestamp_ms:1735689600000:100".to_owned(),
        _ => {
            if physical.contains("TIMESTAMP") {
                "timestamp_ms:1735689600000:100".to_owned()
            } else if physical == "DATE" {
                "date:2026-01-01:90".to_owned()
            } else if is_pk {
                let pfx = col_name
                    .chars()
                    .filter(char::is_ascii_alphabetic)
                    .take(3)
                    .collect::<String>()
                    .to_ascii_uppercase();
                let pfx = if pfx.is_empty() { "ID".to_owned() } else { pfx };
                format!("seq_id:{pfx}-")
            } else if lower_name.contains("uuid") || lower_name.contains("guid") || physical.contains("UUID") {
                "uuid".to_owned()
            } else if lower_name.contains("email") {
                "email:corp.example".to_owned()
            } else if lower_name == "symbol" || lower_name == "ticker" {
                "cat:AAPL|MSFT|NVDA|GOOGL|AMZN|META|JPM|GS".to_owned()
            } else if lower_name == "side" {
                "cat:BUY|SELL".to_owned()
            } else if lower_name.contains("venue") || lower_name.contains("exchange") {
                "weighted_cat:NASDAQ=35|IEX=30|NYSE=25|BATS=10".to_owned()
            } else if lower_name == "currency" || lower_name == "ccy" {
                "weighted_cat:USD=60|EUR=20|GBP=12|JPY=8".to_owned()
            } else if lower_name == "desk" {
                "weighted_cat:Rates=40|Credit=25|Equities=25|FX=10".to_owned()
            } else {
                let pfx = col_name.split('_').next().unwrap_or("val");
                format!("utf8:{pfx}")
            }
        }
    };

    wrap_optional(base, required)
}

fn wrap_optional(base: String, required: bool) -> String {
    if required {
        base
    } else {
        format!("nullable:5:{base}")
    }
}

fn extract_odcs_enum_values(prop: &Value, physical_upper: &str) -> Option<Vec<String>> {
    if let Some(arr) = prop
        .pointer("/logicalTypeOptions/enum")
        .and_then(Value::as_array)
    {
        let vals: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect();
        if !vals.is_empty() {
            return Some(vals);
        }
    }
    if let Some(start) = physical_upper.find("ENUM(") {
        let rest = &physical_upper[start + 5..];
        if let Some(end) = rest.find(')') {
            let vals: Vec<String> = rest[..end]
                .split(',')
                .map(|s| s.trim().trim_matches('\'').trim_matches('"').to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !vals.is_empty() {
                return Some(vals);
            }
        }
    }
    if let Some(arr) = prop.get("examples").and_then(Value::as_array) {
        let vals: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect();
        if vals.len() >= 2 {
            return Some(vals);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_correlated_relational_tables_with_fk_zipf_derived_and_conditional() {
        let tables = generate_relational_tables(
            42,
            &[
                RelationalTableDef {
                    name: "counterparties".to_owned(),
                    rows: 50,
                    columns: vec![
                        ("party_id".into(), "seq_id:CP-".into()),
                        ("region".into(), "weighted_cat:US=50|EU=30|UK=20".into()),
                        (
                            "ccy".into(),
                            "conditional:region:US=USD|EU=EUR|UK=GBP|*=USD".into(),
                        ),
                    ],
                },
                RelationalTableDef {
                    name: "trades".to_owned(),
                    rows: 500,
                    columns: vec![
                        ("trade_id".into(), "seq_id:TRD-".into()),
                        ("party_id".into(), "fk_zipf:counterparties.party_id:1.3".into()),
                        ("qty".into(), "int64:10:1000".into()),
                        ("price".into(), "float64:50.0:200.0".into()),
                        ("notional".into(), "derived:mul:qty:price".into()),
                        ("spread_bps".into(), "normal:10.0:2.0".into()),
                        ("fee_usd".into(), "derived:bps:notional:spread_bps".into()),
                    ],
                },
            ],
        )
        .expect("generate_relational_tables");

        assert_eq!(tables.len(), 2);
        let (_, cp_batches) = &tables["counterparties"];
        assert_eq!(cp_batches[0].num_rows(), 50);
        let (_, tr_batches) = &tables["trades"];
        assert_eq!(tr_batches[0].num_rows(), 500);

        // Verify 100% referential integrity + Zipfian skew (CP-00000001 appears frequently)
        let cp_ids = cp_batches[0]
            .column(0)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let valid_set: std::collections::HashSet<&str> =
            (0..cp_ids.len()).map(|i| cp_ids.value(i)).collect();
        let fk_ids = tr_batches[0]
            .column(1)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let mut top_hits = 0usize;
        for i in 0..fk_ids.len() {
            let v = fk_ids.value(i);
            assert!(valid_set.contains(v), "orphan FK `{v}`");
            if v == "CP-00000001" {
                top_hits += 1;
            }
        }
        assert!(top_hits > 30, "expected Zipf skew on CP-00000001, got {top_hits}");

        // Verify derived notional == round(qty * price)
        let qty = tr_batches[0].column(2).as_any().downcast_ref::<Int64Array>().unwrap();
        let price = tr_batches[0].column(3).as_any().downcast_ref::<Float64Array>().unwrap();
        let notional = tr_batches[0].column(4).as_any().downcast_ref::<Float64Array>().unwrap();
        #[allow(clippy::cast_precision_loss)]
        let expected = ((qty.value(0) as f64 * price.value(0)) * 100.0).round() / 100.0;
        assert!((notional.value(0) - expected).abs() < 0.02);
    }

    #[test]
    fn generates_timeseries_with_regime_shifts_and_injects_dq_anomalies() {
        let (ts_schema, ts_batches) = generate_timeseries_batches(&TimeSeriesSpec {
            series: vec!["AAPL".into(), "MSFT".into()],
            start_ms: 1_735_689_600_000,
            step_ms: 60_000,
            points: 200,
            seed: 9,
            base_value: 150.0,
            drift: 0.05,
            volatility: 0.5,
            seasonality_amp: 2.0,
            seasonality_period: 24.0,
            regimes: vec![RegimeShift {
                at_step: 100,
                drift_delta: -0.2,
                vol_mult: 3.0,
                level_shift: -15.0,
            }],
            anomaly_rate: 0.05,
        })
        .expect("timeseries");
        assert_eq!(ts_batches[0].num_rows(), 400);
        let anom_col = ts_batches[0]
            .column(5)
            .as_any()
            .downcast_ref::<BooleanArray>()
            .unwrap();
        let anom_count = (0..anom_col.len()).filter(|&i| anom_col.value(i)).count();
        assert!(anom_count > 5, "expected labeled anomalies, got {anom_count}");

        // Inject additional DQ faults non-destructively
        let (_, faulty_batches) = inject_anomalies_batches(
            &ts_schema,
            &ts_batches,
            77,
            &[
                AnomalyRule::NullSpike {
                    column: "value".into(),
                    rate: 0.15,
                },
                AnomalyRule::Duplicates { rate: 0.10 },
                AnomalyRule::LateArrival {
                    column: "ts".into(),
                    rate: 0.10,
                    delay_ms: 3_600_000,
                },
            ],
        )
        .expect("inject_anomalies");
        assert!(faulty_batches[0].num_rows() > 400);
        assert!(faulty_batches[0].column(3).null_count() > 20);
    }

    #[test]
    fn parses_odcs_v3_contract_and_synthesizes_matching_arrow_batches() {
        let yaml = r#"
apiVersion: v3.1.0
kind: DataContract
schema:
  - name: trades
    physicalName: public.trades
    properties:
      - name: trade_id
        logicalType: integer
        physicalType: "INT64 NOT NULL"
        primaryKey: true
        required: true
      - name: side
        logicalType: string
        physicalType: "ENUM(BUY,SELL) NOT NULL"
        required: true
      - name: price
        logicalType: number
        physicalType: "DECIMAL(12,4) NOT NULL"
        required: true
      - name: optional_note
        logicalType: string
        required: false
"#;
        let specs = parse_odcs_contract_str(yaml).expect("parse odcs");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].columns[0], ("trade_id".into(), "seq_int:1:1".into()));
        assert_eq!(specs[0].columns[1], ("side".into(), "cat:BUY|SELL".into()));
        assert_eq!(
            specs[0].columns[2],
            ("price".into(), "float64:15.0:450.0".into())
        );
        assert!(specs[0].columns[3].1.starts_with("nullable:5:"));

        let (schema, batches) =
            generate_batches(100, 100, 1, specs[0].columns.clone()).expect("synth odcs");
        assert_eq!(schema.fields().len(), 4);
        assert_eq!(batches[0].num_rows(), 100);
    }

    #[test]
    fn profiles_clones_privacy_safe_statistical_twin_and_diffs_profiles() {
        let (schema, batches) = generate_batches(
            1000,
            500,
            42,
            vec![
                ("desk".into(), "weighted_cat:Rates=60|Credit=30|FX=10".into()),
                ("spread_bps".into(), "normal:15.0:3.0".into()),
                ("qty".into(), "int64:100:5000".into()),
                ("trader_email".into(), "email:secret-bank.internal".into()),
                ("optional_lei".into(), "nullable:10:utf8:LEI".into()),
            ],
        )
        .expect("seed");

        let prof = profile_batches(&schema, &batches).expect("profile");
        assert_eq!(prof.len(), 5);
        assert_eq!(prof[0].column, "desk");
        assert_eq!(prof[0].distinct, 3);
        assert!((prof[1].mean - 15.0).abs() < 1.0);
        assert!(prof[4].null_pct > 5.0 && prof[4].null_pct < 16.0);

        let (twin_schema, twin_batches) =
            clone_stats_batches(&schema, &batches, 1000, 99).expect("clone_stats");
        assert_eq!(twin_schema.fields().len(), 5);

        // Zero real PII email leakage: no string in twin contains `secret-bank.internal`
        let twin_emails = twin_batches[0]
            .column(3)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        for i in 0..twin_emails.len() {
            assert!(
                !twin_emails.value(i).contains("secret-bank.internal"),
                "PII leaked into twin: {}",
                twin_emails.value(i)
            );
            assert!(twin_emails.value(i).contains("@synthetic.example"));
        }

        let diffs =
            diff_table_profiles(&schema, &batches, &twin_schema, &twin_batches).expect("diff");
        assert_eq!(diffs.len(), 5);
        let spread_diff = diffs.iter().find(|d| d.column == "spread_bps").unwrap();
        assert_eq!(spread_diff.drift_status, "ok");
    }
}

// ===========================================================================
// 5. Statistical Profiler, Privacy-Safe Synthetic Twin & Profile Drift Diff
// ===========================================================================

/// Statistical profile summary of one Arrow column returned by `DataGen.profile!`.
#[derive(Debug, Clone)]
pub struct ColumnProfile {
    pub column: String,
    pub data_type: String,
    pub rows: u64,
    pub nulls: u64,
    pub null_pct: f64,
    pub distinct: u64,
    pub min: String,
    pub max: String,
    pub mean: f64,
    pub stddev: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub top_values: String,
    pub inferred_spec: String,
}

/// Column-by-column drift comparison returned by `DataGen.diff_profiles!`.
#[derive(Debug, Clone)]
pub struct ColumnProfileDiff {
    pub column: String,
    pub rows_a: u64,
    pub rows_b: u64,
    pub null_pct_a: f64,
    pub null_pct_b: f64,
    pub null_pct_delta: f64,
    pub mean_delta_pct: f64,
    pub p95_delta_pct: f64,
    pub distinct_a: u64,
    pub distinct_b: u64,
    pub drift_status: String,
}

/// Profiles every column of an Arrow table (null rates, cardinality, percentiles, top-K weights,
/// and privacy-safe inferred `DataGen` spec).
pub fn profile_batches(
    schema: &SchemaRef,
    batches: &[RecordBatch],
) -> Result<Vec<ColumnProfile>, String> {
    if batches.is_empty() {
        return Ok(schema
            .fields()
            .iter()
            .map(|f| ColumnProfile {
                column: f.name().clone(),
                data_type: f.data_type().to_string(),
                rows: 0,
                nulls: 0,
                null_pct: 0.0,
                distinct: 0,
                min: String::new(),
                max: String::new(),
                mean: 0.0,
                stddev: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                top_values: String::new(),
                inferred_spec: "utf8:syn".to_owned(),
            })
            .collect());
    }
    let batch = concat_single_batch(schema, batches)?;
    let n_rows = batch.num_rows();
    let rows_u64 = u64::try_from(n_rows).unwrap_or(0);
    let mut out = Vec::with_capacity(schema.fields().len());

    for (idx, field) in schema.fields().iter().enumerate() {
        let arr = batch.column(idx);
        let nulls_u64 = u64::try_from(arr.null_count()).unwrap_or(0);
        #[allow(clippy::cast_precision_loss)]
        let null_pct = if rows_u64 == 0 {
            0.0
        } else {
            ((nulls_u64 as f64 / rows_u64 as f64) * 10_000.0).round() / 100.0
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let null_pct_u8 = (null_pct.round() as u8).min(100);

        let profile = profile_single_column(field, arr, rows_u64, nulls_u64, null_pct, null_pct_u8)?;
        out.push(profile);
    }

    Ok(out)
}

/// Synthesizes a privacy-safe statistical twin table matching the source table's schema,
/// distributions, low-cardinality categorical weights, and null rates without copying high-cardinality PII.
pub fn clone_stats_batches(
    schema: &SchemaRef,
    batches: &[RecordBatch],
    rows: u64,
    seed: u64,
) -> Result<(SchemaRef, Vec<RecordBatch>), String> {
    let profiles = profile_batches(schema, batches)?;
    let col_specs: Vec<(String, String)> = profiles
        .into_iter()
        .map(|p| (p.column, p.inferred_spec))
        .collect();
    generate_batches(rows, rows.clamp(1, 250_000), seed, col_specs)
}

/// Compares column profiles of two tables (`a` vs `b`) and flags statistical or completeness drift.
pub fn diff_table_profiles(
    schema_a: &SchemaRef,
    batches_a: &[RecordBatch],
    schema_b: &SchemaRef,
    batches_b: &[RecordBatch],
) -> Result<Vec<ColumnProfileDiff>, String> {
    let prof_a = profile_batches(schema_a, batches_a)?;
    let prof_b = profile_batches(schema_b, batches_b)?;
    let map_b: BTreeMap<String, ColumnProfile> =
        prof_b.into_iter().map(|p| (p.column.clone(), p)).collect();

    let mut out = Vec::with_capacity(prof_a.len());
    for a in prof_a {
        if let Some(b) = map_b.get(&a.column) {
            let null_pct_delta = ((b.null_pct - a.null_pct) * 100.0).round() / 100.0;
            let mean_delta_pct = if a.mean.abs() > 1e-9 {
                (((b.mean - a.mean) / a.mean.abs()) * 10_000.0).round() / 100.0
            } else {
                0.0
            };
            let p95_delta_pct = if a.p95.abs() > 1e-9 {
                (((b.p95 - a.p95) / a.p95.abs()) * 10_000.0).round() / 100.0
            } else {
                0.0
            };
            let drift_status = if null_pct_delta.abs() >= 5.0
                || mean_delta_pct.abs() >= 25.0
                || p95_delta_pct.abs() >= 35.0
            {
                "drift_alert"
            } else if null_pct_delta.abs() >= 2.0
                || mean_delta_pct.abs() >= 10.0
                || p95_delta_pct.abs() >= 15.0
            {
                "drift_warn"
            } else {
                "ok"
            };
            out.push(ColumnProfileDiff {
                column: a.column,
                rows_a: a.rows,
                rows_b: b.rows,
                null_pct_a: a.null_pct,
                null_pct_b: b.null_pct,
                null_pct_delta,
                mean_delta_pct,
                p95_delta_pct,
                distinct_a: a.distinct,
                distinct_b: b.distinct,
                drift_status: drift_status.to_owned(),
            });
        } else {
            out.push(ColumnProfileDiff {
                column: a.column,
                rows_a: a.rows,
                rows_b: 0,
                null_pct_a: a.null_pct,
                null_pct_b: 100.0,
                null_pct_delta: 100.0 - a.null_pct,
                mean_delta_pct: 0.0,
                p95_delta_pct: 0.0,
                distinct_a: a.distinct,
                distinct_b: 0,
                drift_status: "missing_in_b".to_owned(),
            });
        }
    }
    Ok(out)
}

fn wrap_nullable_pct(base: String, null_pct_u8: u8) -> String {
    if null_pct_u8 > 0 {
        format!("nullable:{null_pct_u8}:{base}")
    } else {
        base
    }
}

fn compute_numeric_stats(vals: &mut [f64]) -> (f64, f64, f64, f64, f64, f64, f64) {
    if vals.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    }
    vals.sort_by(f64::total_cmp);
    let n = vals.len();
    #[allow(clippy::cast_precision_loss)]
    let n_f = n as f64;
    let min = vals[0];
    let max = vals[n - 1];
    let mean = vals.iter().sum::<f64>() / n_f;
    let var = vals
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n_f;
    let stddev = var.sqrt();
    let pct = |q: f64| -> f64 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let idx = ((q * (n.saturating_sub(1) as f64)).round() as usize).min(n - 1);
        vals[idx]
    };
    let r2 = |x: f64| (x * 100.0).round() / 100.0;
    (
        r2(min),
        r2(max),
        r2(mean),
        r2(stddev),
        r2(pct(0.50)),
        r2(pct(0.95)),
        r2(pct(0.99)),
    )
}

#[allow(clippy::too_many_lines)]
fn profile_single_column(
    field: &Field,
    arr: &ArrayRef,
    rows: u64,
    nulls: u64,
    null_pct: f64,
    null_pct_u8: u8,
) -> Result<ColumnProfile, String> {
    let col = field.name().clone();
    let dt_str = field.data_type().to_string();
    let non_nulls = rows.saturating_sub(nulls);

    match field.data_type() {
        DataType::Float64 | DataType::Float32 => {
            let casted = if matches!(field.data_type(), DataType::Float64) {
                Arc::clone(arr)
            } else {
                arrow_cast::cast(arr, &DataType::Float64)
                    .map_err(|e| format!("profile cast `{col}`: {e}"))?
            };
            let a = casted
                .as_any()
                .downcast_ref::<Float64Array>()
                .ok_or_else(|| format!("profile `{col}` not Float64"))?;
            let mut vals = Vec::with_capacity(usize::try_from(non_nulls).unwrap_or(0));
            let mut distinct_bits = std::collections::HashSet::new();
            for i in 0..a.len() {
                if !a.is_null(i) {
                    let v = a.value(i);
                    vals.push(v);
                    distinct_bits.insert(v.to_bits());
                }
            }
            let (min, max, mean, stddev, p50, p95, p99) = compute_numeric_stats(&mut vals);
            let base = if min > 0.0 && p50 > 0.0 && p95 > 2.5 * p50 {
                let mu = ((p50.ln()) * 100.0).round() / 100.0;
                let sigma = (((p95 / p50).ln() / 1.645).clamp(0.1, 2.5) * 100.0).round() / 100.0;
                format!("lognormal:{mu}:{sigma}")
            } else if stddev > 0.0 {
                format!("normal:{mean}:{stddev}")
            } else {
                format!("float64:{min}:{max}")
            };
            Ok(ColumnProfile {
                column: col,
                data_type: dt_str,
                rows,
                nulls,
                null_pct,
                distinct: u64::try_from(distinct_bits.len()).unwrap_or(0),
                min: format!("{min}"),
                max: format!("{max}"),
                mean,
                stddev,
                p50,
                p95,
                p99,
                top_values: String::new(),
                inferred_spec: wrap_nullable_pct(base, null_pct_u8),
            })
        }
        DataType::Int64 | DataType::Int32 | DataType::UInt64 | DataType::UInt32 => {
            let casted = if matches!(field.data_type(), DataType::Int64) {
                Arc::clone(arr)
            } else {
                arrow_cast::cast(arr, &DataType::Int64)
                    .map_err(|e| format!("profile cast `{col}`: {e}"))?
            };
            let a = casted
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| format!("profile `{col}` not Int64"))?;
            let mut vals_f = Vec::with_capacity(usize::try_from(non_nulls).unwrap_or(0));
            let mut distinct_i = std::collections::HashSet::new();
            let mut min_i = i64::MAX;
            let mut max_i = i64::MIN;
            for i in 0..a.len() {
                if !a.is_null(i) {
                    let v = a.value(i);
                    min_i = min_i.min(v);
                    max_i = max_i.max(v);
                    distinct_i.insert(v);
                    #[allow(clippy::cast_precision_loss)]
                    vals_f.push(v as f64);
                }
            }
            let (_, _, mean, stddev, p50, p95, p99) = compute_numeric_stats(&mut vals_f);
            let distinct = u64::try_from(distinct_i.len()).unwrap_or(0);
            let base = if non_nulls > 0 && distinct == non_nulls && min_i >= 0 {
                format!("seq_int:{min_i}:1")
            } else if non_nulls > 0 {
                format!("int64:{min_i}:{max_i}")
            } else {
                "int64:0:100".to_owned()
            };
            Ok(ColumnProfile {
                column: col,
                data_type: dt_str,
                rows,
                nulls,
                null_pct,
                distinct,
                min: if non_nulls > 0 { format!("{min_i}") } else { String::new() },
                max: if non_nulls > 0 { format!("{max_i}") } else { String::new() },
                mean,
                stddev,
                p50,
                p95,
                p99,
                top_values: String::new(),
                inferred_spec: wrap_nullable_pct(base, null_pct_u8),
            })
        }
        DataType::Boolean => {
            let a = arr
                .as_any()
                .downcast_ref::<BooleanArray>()
                .ok_or_else(|| format!("profile `{col}` not Boolean"))?;
            let mut trues = 0u64;
            let mut falses = 0u64;
            for i in 0..a.len() {
                if !a.is_null(i) {
                    if a.value(i) {
                        trues += 1;
                    } else {
                        falses += 1;
                    }
                }
            }
            let distinct = u64::from(trues > 0) + u64::from(falses > 0);
            Ok(ColumnProfile {
                column: col,
                data_type: dt_str,
                rows,
                nulls,
                null_pct,
                distinct,
                min: if falses > 0 { "false".to_owned() } else { "true".to_owned() },
                max: if trues > 0 { "true".to_owned() } else { "false".to_owned() },
                mean: 0.0,
                stddev: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                top_values: format!("true={trues}, false={falses}"),
                inferred_spec: wrap_nullable_pct("bool".to_owned(), null_pct_u8),
            })
        }
        DataType::Date32 => {
            let a = arr
                .as_any()
                .downcast_ref::<Date32Array>()
                .ok_or_else(|| format!("profile `{col}` not Date32"))?;
            let mut min_d = i32::MAX;
            let mut max_d = i32::MIN;
            let mut distinct = std::collections::HashSet::new();
            for i in 0..a.len() {
                if !a.is_null(i) {
                    let v = a.value(i);
                    min_d = min_d.min(v);
                    max_d = max_d.max(v);
                    distinct.insert(v);
                }
            }
            let epoch = jiff::civil::date(1970, 1, 1);
            let min_str = if non_nulls > 0 {
                epoch
                    .checked_add(jiff::Span::new().days(min_d))
                    .map_or_else(|_| "2026-01-01".to_owned(), |d| d.to_string())
            } else {
                "2026-01-01".to_owned()
            };
            let max_str = if non_nulls > 0 {
                epoch
                    .checked_add(jiff::Span::new().days(max_d))
                    .map_or_else(|_| min_str.clone(), |d| d.to_string())
            } else {
                min_str.clone()
            };
            let span = if non_nulls > 0 {
                max_d.saturating_sub(min_d).max(1)
            } else {
                30
            };
            Ok(ColumnProfile {
                column: col,
                data_type: dt_str,
                rows,
                nulls,
                null_pct,
                distinct: u64::try_from(distinct.len()).unwrap_or(0),
                min: min_str.clone(),
                max: max_str,
                mean: 0.0,
                stddev: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                top_values: String::new(),
                inferred_spec: wrap_nullable_pct(format!("date:{min_str}:{span}"), null_pct_u8),
            })
        }
        DataType::Timestamp(TimeUnit::Millisecond, _) => {
            let a = arr
                .as_any()
                .downcast_ref::<TimestampMillisecondArray>()
                .ok_or_else(|| format!("profile `{col}` not Timestamp(ms)"))?;
            let mut min_t = i64::MAX;
            let mut max_t = i64::MIN;
            let mut distinct = std::collections::HashSet::new();
            for i in 0..a.len() {
                if !a.is_null(i) {
                    let v = a.value(i);
                    min_t = min_t.min(v);
                    max_t = max_t.max(v);
                    distinct.insert(v);
                }
            }
            let base_ms = if non_nulls > 0 { min_t } else { 1_735_689_600_000 };
            let step_ms = if non_nulls > 1 {
                let n_steps = i64::try_from(non_nulls - 1).unwrap_or(1).max(1);
                (max_t.saturating_sub(min_t) / n_steps).max(1)
            } else {
                1000
            };
            Ok(ColumnProfile {
                column: col,
                data_type: dt_str,
                rows,
                nulls,
                null_pct,
                distinct: u64::try_from(distinct.len()).unwrap_or(0),
                min: if non_nulls > 0 { format!("{min_t}") } else { String::new() },
                max: if non_nulls > 0 { format!("{max_t}") } else { String::new() },
                mean: 0.0,
                stddev: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                top_values: String::new(),
                inferred_spec: wrap_nullable_pct(
                    format!("timestamp_ms:{base_ms}:{step_ms}"),
                    null_pct_u8,
                ),
            })
        }
        _ => {
            // Utf8 / LargeUtf8 / Utf8View / fallback string profiling
            let vals = array_to_string_vec(arr)?;
            let mut freq: BTreeMap<String, u64> = BTreeMap::new();
            let mut email_hits = 0u64;
            let mut uuid_hits = 0u64;
            for (i, v) in vals.into_iter().enumerate() {
                if arr.is_null(i) {
                    continue;
                }
                if v.contains('@') && v.contains('.') {
                    email_hits += 1;
                }
                if v.len() == 36 && v.as_bytes()[8] == b'-' && v.as_bytes()[13] == b'-' {
                    uuid_hits += 1;
                }
                *freq.entry(v).or_insert(0) += 1;
            }
            let distinct = u64::try_from(freq.len()).unwrap_or(0);
            let mut ranked: Vec<(String, u64)> = freq.into_iter().collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            // Privacy guard: ONLY emit real category strings when low-cardinality enum
            let is_low_card_enum = distinct > 0 && distinct <= 32 && distinct.saturating_mul(4) <= non_nulls;
            let top_values = if is_low_card_enum {
                ranked
                    .iter()
                    .take(5)
                    .map(|(k, c)| format!("{k}={c}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                format!("(high-cardinality: {distinct} distinct)")
            };
            let base = if is_low_card_enum {
                let weighted = ranked
                    .iter()
                    .map(|(k, c)| format!("{}={c}", k.replace(['|', '='], "_")))
                    .collect::<Vec<_>>()
                    .join("|");
                format!("weighted_cat:{weighted}")
            } else if non_nulls > 0 && email_hits.saturating_mul(2) >= non_nulls {
                "email:synthetic.example".to_owned()
            } else if non_nulls > 0 && uuid_hits.saturating_mul(2) >= non_nulls {
                "uuid".to_owned()
            } else if non_nulls > 0 && distinct == non_nulls {
                "seq_id:SYN-".to_owned()
            } else {
                "utf8:syn".to_owned()
            };
            Ok(ColumnProfile {
                column: col,
                data_type: dt_str,
                rows,
                nulls,
                null_pct,
                distinct,
                min: String::new(),
                max: String::new(),
                mean: 0.0,
                stddev: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                top_values,
                inferred_spec: wrap_nullable_pct(base, null_pct_u8),
            })
        }
    }
}
