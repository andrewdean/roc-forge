//! Deterministic Rayon-parallel synthetic data generators:
//! - Structured Arrow/Parquet/IPC/in-memory datasets (`generate_parquet`, `generate_ipc`,
//!   `generate_batches`) with uniform, normal, log-normal, weighted categorical, UUID, date,
//!   email, and nullable-injection column distributions
//! - L2-normalized embedding vector synthesis (`generate_vectors`) for Qdrant / ANN testing
//! - Unstructured multimodal media corpus (`generate_media_corpus`: WAV, PDF, PNG, SVG, `WebVTT`)

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use arrow_array::{
    ArrayRef, BooleanArray, Date32Array, Float64Array, Int64Array, RecordBatch, StringArray,
    TimestampMillisecondArray,
};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression as ParquetCompression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use rayon::prelude::*;

use crate::arrow_ipc::{ArrowRef, write_batches_ipc};

type SynthFn = fn() -> Vec<u8>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedAsset {
    pub rel_path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParquetGenResult {
    pub path: String,
    pub rows: u64,
    pub row_groups: u64,
    pub bytes: u64,
    pub duration_ms: u64,
}

/// Deterministic L2-normalized embedding vector point suitable for `Qdrant.upsert!`.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorPoint {
    pub id: u64,
    pub vector: Vec<f64>,
    pub label: String,
    pub bucket: String,
}

/// Self-documenting column generator descriptor returned by `DataGen.column_specs!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColSpecDoc {
    pub spec: &'static str,
    pub arrow_type: &'static str,
    pub description: &'static str,
    pub example: &'static str,
}

/// Returns the full catalog of supported synthetic column specs.
pub fn column_specs_catalog() -> Vec<ColSpecDoc> {
    vec![
        ColSpecDoc {
            spec: "int64:min:max",
            arrow_type: "Int64",
            description: "Uniform integer in [min, max]",
            example: "(\"qty\", \"int64:1:10000\")",
        },
        ColSpecDoc {
            spec: "float64:min:max",
            arrow_type: "Float64",
            description: "Uniform float in [min, max] (2 decimal places)",
            example: "(\"price\", \"float64:10.0:500.0\")",
        },
        ColSpecDoc {
            spec: "normal:mean:stddev",
            arrow_type: "Float64",
            description: "Gaussian distribution via Box-Muller transform",
            example: "(\"spread_bps\", \"normal:12.5:3.2\")",
        },
        ColSpecDoc {
            spec: "lognormal:mu:sigma",
            arrow_type: "Float64",
            description: "Log-normal distribution (realistic notionals / AUM / sizes)",
            example: "(\"notional\", \"lognormal:10.0:1.2\")",
        },
        ColSpecDoc {
            spec: "bool",
            arrow_type: "Boolean",
            description: "Uniform 50/50 boolean",
            example: "(\"is_cleared\", \"bool\")",
        },
        ColSpecDoc {
            spec: "timestamp_ms:base_ms:step_ms",
            arrow_type: "Timestamp(Millisecond)",
            description: "Monotonic millisecond timestamps starting at base_ms",
            example: "(\"ts\", \"timestamp_ms:1735689600000:100\")",
        },
        ColSpecDoc {
            spec: "date:YYYY-MM-DD:step_days",
            arrow_type: "Date32",
            description: "Calendar dates incrementing every row or cycling across step_days",
            example: "(\"trade_date\", \"date:2026-01-01:90\")",
        },
        ColSpecDoc {
            spec: "seq_id:PREFIX",
            arrow_type: "Utf8",
            description: "Zero-padded sequential IDs (PREFIX00000001)",
            example: "(\"trade_id\", \"seq_id:TRD-\")",
        },
        ColSpecDoc {
            spec: "seq_int:start:step",
            arrow_type: "Int64",
            description: "Monotonic unique integer sequence (ideal for integer primary keys)",
            example: "(\"id\", \"seq_int:1:1\")",
        },
        ColSpecDoc {
            spec: "uuid",
            arrow_type: "Utf8",
            description: "Deterministic RFC-4122 v4 UUID string",
            example: "(\"event_id\", \"uuid\")",
        },
        ColSpecDoc {
            spec: "cat:A|B|C",
            arrow_type: "Utf8",
            description: "Uniform categorical selection",
            example: "(\"side\", \"cat:BUY|SELL\")",
        },
        ColSpecDoc {
            spec: "weighted_cat:A=70|B=20|C=10",
            arrow_type: "Utf8",
            description: "Weighted categorical distribution (Zipf / desk skew)",
            example: "(\"desk\", \"weighted_cat:Rates=55|Credit=30|FX=15\")",
        },
        ColSpecDoc {
            spec: "utf8:prefix",
            arrow_type: "Utf8",
            description: "Prefixed random hex token string",
            example: "(\"account\", \"utf8:acct\")",
        },
        ColSpecDoc {
            spec: "email:domain",
            arrow_type: "Utf8",
            description: "Synthetic email address (user000001@domain)",
            example: "(\"trader_email\", \"email:meridian.example\")",
        },
        ColSpecDoc {
            spec: "nullable:<pct>:<inner_spec>",
            arrow_type: "Nullable(<inner>)",
            description: "Wraps any column spec above and injects <pct>% real Arrow NULLs",
            example: "(\"lei\", \"nullable:5:utf8:LEI\")",
        },
        ColSpecDoc {
            spec: "fk:parent.col",
            arrow_type: "Same as parent",
            description: "Uniform foreign key sampled from a parent table (generate_relational!)",
            example: "(\"party_id\", \"fk:counterparties.party_id\")",
        },
        ColSpecDoc {
            spec: "fk_zipf:parent.col:alpha",
            arrow_type: "Same as parent",
            description: "Power-law Zipfian foreign key (realistic whale/Pareto skew)",
            example: "(\"party_id\", \"fk_zipf:counterparties.party_id:1.3\")",
        },
        ColSpecDoc {
            spec: "derived:op:colA:colB",
            arrow_type: "Float64 / Utf8",
            description: "Correlated column math (mul, add, sub, bps, concat) in generate_relational!",
            example: "(\"notional\", \"derived:mul:qty:price\")",
        },
        ColSpecDoc {
            spec: "conditional:col:k1=v1|*=def",
            arrow_type: "Utf8",
            description: "Conditional value derived from another column in generate_relational!",
            example: "(\"ccy\", \"conditional:region:US=USD|EU=EUR|UK=GBP|*=USD\")",
        },
    ]
}

pub(crate) const fn item_seed(master_seed: u64, index: u64) -> u64 {
    let mut z = master_seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[derive(Debug, Clone)]
pub(crate) struct FastRng {
    state: u64,
}

impl FastRng {
    pub(crate) const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0xA076_1D64_78BD_642F
            } else {
                seed
            },
        }
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn next_f64_unit(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        #[allow(clippy::cast_precision_loss)]
        let val = (bits as f64) * (1.0 / ((1u64 << 53) as f64));
        val
    }

    pub(crate) fn next_normal(&mut self, mean: f64, stddev: f64) -> f64 {
        let u1 = self.next_f64_unit().max(1e-12);
        let u2 = self.next_f64_unit();
        let z0 = (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos();
        let raw = mean + z0 * stddev;
        (raw * 100.0).round() / 100.0
    }

    fn next_lognormal(&mut self, mu: f64, sigma: f64) -> f64 {
        let u1 = self.next_f64_unit().max(1e-12);
        let u2 = self.next_f64_unit();
        let z0 = (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos();
        let raw = (mu + z0 * sigma).exp();
        (raw * 100.0).round() / 100.0
    }

    fn next_uuid_v4(&mut self) -> String {
        let hi = self.next_u64();
        let lo = self.next_u64();
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&hi.to_be_bytes());
        b[8..].copy_from_slice(&lo.to_be_bytes());
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
            b[14], b[15]
        )
    }

    fn range_i64(&mut self, min: i64, max: i64) -> i64 {
        if max <= min {
            return min;
        }
        let span = max.abs_diff(min).saturating_add(1);
        min.wrapping_add_unsigned(self.next_u64() % span)
    }

    fn range_f64(&mut self, min: f64, max: f64) -> f64 {
        if max <= min {
            return min;
        }
        let raw = min + self.next_f64_unit() * (max - min);
        (raw * 100.0).round() / 100.0
    }

    fn is_null(&mut self, null_pct: u8) -> bool {
        null_pct > 0 && (self.next_u64() % 100) < u64::from(null_pct)
    }
}

#[derive(Debug, Clone)]
enum ColKind {
    Int64 { min: i64, max: i64 },
    Float64 { min: f64, max: f64 },
    Normal { mean: f64, stddev: f64 },
    LogNormal { mu: f64, sigma: f64 },
    Bool,
    TimestampMs { base_ms: i64, step_ms: i64 },
    Date32 { base_days: i32, span_days: i32 },
    SeqId { prefix: String },
    SeqInt { start: i64, step: i64 },
    Uuid,
    Categorical { values: Vec<String> },
    WeightedCategorical { cumulative: Vec<(u64, String)>, total: u64 },
    Utf8 { prefix: String },
    Email { domain: String },
}

#[derive(Debug, Clone)]
struct ColSpec {
    name: String,
    kind: ColKind,
    null_pct: u8,
}

fn parse_iso_date_days(raw: &str) -> Result<i32, String> {
    let date: jiff::civil::Date = raw
        .parse()
        .map_err(|e| format!("invalid date `{raw}` (expected YYYY-MM-DD): {e}"))?;
    let epoch = jiff::civil::date(1970, 1, 1);
    let span = epoch
        .until(date)
        .map_err(|e| format!("date offset `{raw}`: {e}"))?;
    Ok(span.get_days())
}

fn parse_col_kind(name: &str, spec: &str) -> Result<ColKind, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    match parts.first().copied().unwrap_or("") {
        "int64" => Ok(ColKind::Int64 {
            min: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
            max: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(10_000),
        }),
        "float64" => Ok(ColKind::Float64 {
            min: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(1.0),
            max: parts
                .get(2)
                .and_then(|s| s.parse().ok())
                .unwrap_or(1_000.0),
        }),
        "normal" => Ok(ColKind::Normal {
            mean: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0.0),
            stddev: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0),
        }),
        "lognormal" => Ok(ColKind::LogNormal {
            mu: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(6.0),
            sigma: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0),
        }),
        "bool" => Ok(ColKind::Bool),
        "timestamp_ms" => Ok(ColKind::TimestampMs {
            base_ms: parts
                .get(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(1_735_689_600_000),
            step_ms: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(10),
        }),
        "date" => {
            let base_str = parts.get(1).copied().unwrap_or("2026-01-01");
            let base_days = parse_iso_date_days(base_str)?;
            let span_days = parts
                .get(2)
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(365)
                .max(1);
            Ok(ColKind::Date32 {
                base_days,
                span_days,
            })
        }
        "seq_id" => Ok(ColKind::SeqId {
            prefix: parts.get(1).copied().unwrap_or("ID-").to_owned(),
        }),
        "seq_int" => Ok(ColKind::SeqInt {
            start: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(1),
            step: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(1),
        }),
        "uuid" => Ok(ColKind::Uuid),
        "cat" => {
            let values: Vec<String> = parts
                .get(1)
                .copied()
                .unwrap_or("A|B|C")
                .split('|')
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect();
            if values.is_empty() {
                return Err(format!("column `{name}` categorical spec has no values"));
            }
            Ok(ColKind::Categorical { values })
        }
        "weighted_cat" => {
            let mut cumulative = Vec::new();
            let mut total: u64 = 0;
            for item in parts
                .get(1)
                .copied()
                .unwrap_or("A=70|B=20|C=10")
                .split('|')
                .filter(|s| !s.is_empty())
            {
                let (label, weight_str) = item.split_once('=').unwrap_or((item, "1"));
                let weight = weight_str.parse::<u64>().unwrap_or(1).max(1);
                total = total.saturating_add(weight);
                cumulative.push((total, label.to_owned()));
            }
            if cumulative.is_empty() {
                return Err(format!(
                    "column `{name}` weighted_cat spec has no weighted values"
                ));
            }
            Ok(ColKind::WeightedCategorical { cumulative, total })
        }
        "utf8" => Ok(ColKind::Utf8 {
            prefix: parts.get(1).copied().unwrap_or("item").to_owned(),
        }),
        "email" => Ok(ColKind::Email {
            domain: parts.get(1).copied().unwrap_or("example.com").to_owned(),
        }),
        other => Err(format!(
            "unknown column kind `{other}` for column `{name}`"
        )),
    }
}

fn parse_col_specs(pairs: Vec<(String, String)>) -> Result<Vec<ColSpec>, String> {
    if pairs.is_empty() {
        return Err("schema must contain at least 1 column".to_owned());
    }
    pairs
        .into_iter()
        .map(|(name, spec)| {
            if let Some(rest) = spec.strip_prefix("nullable:") {
                let Some((pct_str, inner)) = rest.split_once(':') else {
                    return Err(format!(
                        "column `{name}`: nullable spec must be `nullable:<pct>:<inner_spec>`"
                    ));
                };
                let pct = pct_str
                    .parse::<u8>()
                    .map_err(|_| format!("column `{name}`: invalid null percentage `{pct_str}`"))?
                    .min(100);
                let kind = parse_col_kind(&name, inner)?;
                Ok(ColSpec {
                    name,
                    kind,
                    null_pct: pct,
                })
            } else {
                let kind = parse_col_kind(&name, &spec)?;
                Ok(ColSpec {
                    name,
                    kind,
                    null_pct: 0,
                })
            }
        })
        .collect()
}

fn build_schema(cols: &[ColSpec]) -> SchemaRef {
    let fields: Vec<Field> = cols
        .iter()
        .map(|c| {
            let dt = match c.kind {
                ColKind::Int64 { .. } | ColKind::SeqInt { .. } => DataType::Int64,
                ColKind::Float64 { .. }
                | ColKind::Normal { .. }
                | ColKind::LogNormal { .. } => DataType::Float64,
                ColKind::Bool => DataType::Boolean,
                ColKind::TimestampMs { .. } => DataType::Timestamp(TimeUnit::Millisecond, None),
                ColKind::Date32 { .. } => DataType::Date32,
                ColKind::SeqId { .. }
                | ColKind::Uuid
                | ColKind::Categorical { .. }
                | ColKind::WeightedCategorical { .. }
                | ColKind::Utf8 { .. }
                | ColKind::Email { .. } => DataType::Utf8,
            };
            Field::new(&c.name, dt, c.null_pct > 0)
        })
        .collect();
    Arc::new(Schema::new(fields))
}

#[allow(clippy::too_many_lines)]
fn build_column_array(
    col: &ColSpec,
    row_start: u64,
    rows_in_group: usize,
    rng: &mut FastRng,
) -> ArrayRef {
    let null_pct = col.null_pct;
    match &col.kind {
        ColKind::Int64 { min, max } => {
            if null_pct == 0 {
                let vals: Vec<i64> = (0..rows_in_group)
                    .map(|_| rng.range_i64(*min, *max))
                    .collect();
                Arc::new(Int64Array::from(vals))
            } else {
                let vals: Vec<Option<i64>> = (0..rows_in_group)
                    .map(|_| (!rng.is_null(null_pct)).then(|| rng.range_i64(*min, *max)))
                    .collect();
                Arc::new(Int64Array::from(vals))
            }
        }
        ColKind::Float64 { min, max } => {
            if null_pct == 0 {
                let vals: Vec<f64> = (0..rows_in_group)
                    .map(|_| rng.range_f64(*min, *max))
                    .collect();
                Arc::new(Float64Array::from(vals))
            } else {
                let vals: Vec<Option<f64>> = (0..rows_in_group)
                    .map(|_| (!rng.is_null(null_pct)).then(|| rng.range_f64(*min, *max)))
                    .collect();
                Arc::new(Float64Array::from(vals))
            }
        }
        ColKind::Normal { mean, stddev } => {
            if null_pct == 0 {
                let vals: Vec<f64> = (0..rows_in_group)
                    .map(|_| rng.next_normal(*mean, *stddev))
                    .collect();
                Arc::new(Float64Array::from(vals))
            } else {
                let vals: Vec<Option<f64>> = (0..rows_in_group)
                    .map(|_| (!rng.is_null(null_pct)).then(|| rng.next_normal(*mean, *stddev)))
                    .collect();
                Arc::new(Float64Array::from(vals))
            }
        }
        ColKind::LogNormal { mu, sigma } => {
            if null_pct == 0 {
                let vals: Vec<f64> = (0..rows_in_group)
                    .map(|_| rng.next_lognormal(*mu, *sigma))
                    .collect();
                Arc::new(Float64Array::from(vals))
            } else {
                let vals: Vec<Option<f64>> = (0..rows_in_group)
                    .map(|_| (!rng.is_null(null_pct)).then(|| rng.next_lognormal(*mu, *sigma)))
                    .collect();
                Arc::new(Float64Array::from(vals))
            }
        }
        ColKind::Bool => {
            if null_pct == 0 {
                let vals: Vec<bool> = (0..rows_in_group)
                    .map(|_| (rng.next_u64() & 1) == 1)
                    .collect();
                Arc::new(BooleanArray::from(vals))
            } else {
                let vals: Vec<Option<bool>> = (0..rows_in_group)
                    .map(|_| (!rng.is_null(null_pct)).then(|| (rng.next_u64() & 1) == 1))
                    .collect();
                Arc::new(BooleanArray::from(vals))
            }
        }
        ColKind::TimestampMs { base_ms, step_ms } => {
            if null_pct == 0 {
                let vals: Vec<i64> = (0..rows_in_group)
                    .map(|i| {
                        let global_i = row_start + u64::try_from(i).unwrap_or(0);
                        let delta = i64::try_from(global_i)
                            .unwrap_or(i64::MAX)
                            .saturating_mul(*step_ms);
                        base_ms.saturating_add(delta)
                    })
                    .collect();
                Arc::new(TimestampMillisecondArray::from(vals))
            } else {
                let vals: Vec<Option<i64>> = (0..rows_in_group)
                    .map(|i| {
                        if rng.is_null(null_pct) {
                            None
                        } else {
                            let global_i = row_start + u64::try_from(i).unwrap_or(0);
                            let delta = i64::try_from(global_i)
                                .unwrap_or(i64::MAX)
                                .saturating_mul(*step_ms);
                            Some(base_ms.saturating_add(delta))
                        }
                    })
                    .collect();
                Arc::new(TimestampMillisecondArray::from(vals))
            }
        }
        ColKind::Date32 {
            base_days,
            span_days,
        } => {
            let span = u64::try_from(*span_days).unwrap_or(1).max(1);
            if null_pct == 0 {
                let vals: Vec<i32> = (0..rows_in_group)
                    .map(|_| {
                        let off = i32::try_from(rng.next_u64() % span).unwrap_or(0);
                        base_days.saturating_add(off)
                    })
                    .collect();
                Arc::new(Date32Array::from(vals))
            } else {
                let vals: Vec<Option<i32>> = (0..rows_in_group)
                    .map(|_| {
                        if rng.is_null(null_pct) {
                            None
                        } else {
                            let off = i32::try_from(rng.next_u64() % span).unwrap_or(0);
                            Some(base_days.saturating_add(off))
                        }
                    })
                    .collect();
                Arc::new(Date32Array::from(vals))
            }
        }
        ColKind::SeqId { prefix } => {
            let vals: Vec<Option<String>> = (0..rows_in_group)
                .map(|i| {
                    if rng.is_null(null_pct) {
                        None
                    } else {
                        let id = row_start + u64::try_from(i).unwrap_or(0) + 1;
                        Some(format!("{prefix}{id:08}"))
                    }
                })
                .collect();
            Arc::new(StringArray::from(vals))
        }
        ColKind::SeqInt { start, step } => {
            if null_pct == 0 {
                let vals: Vec<i64> = (0..rows_in_group)
                    .map(|i| {
                        let global_i = row_start + u64::try_from(i).unwrap_or(0);
                        let delta = i64::try_from(global_i)
                            .unwrap_or(i64::MAX)
                            .saturating_mul(*step);
                        start.saturating_add(delta)
                    })
                    .collect();
                Arc::new(Int64Array::from(vals))
            } else {
                let vals: Vec<Option<i64>> = (0..rows_in_group)
                    .map(|i| {
                        if rng.is_null(null_pct) {
                            None
                        } else {
                            let global_i = row_start + u64::try_from(i).unwrap_or(0);
                            let delta = i64::try_from(global_i)
                                .unwrap_or(i64::MAX)
                                .saturating_mul(*step);
                            Some(start.saturating_add(delta))
                        }
                    })
                    .collect();
                Arc::new(Int64Array::from(vals))
            }
        }
        ColKind::Uuid => {
            let vals: Vec<Option<String>> = (0..rows_in_group)
                .map(|_| (!rng.is_null(null_pct)).then(|| rng.next_uuid_v4()))
                .collect();
            Arc::new(StringArray::from(vals))
        }
        ColKind::Categorical { values } => {
            let n = u64::try_from(values.len()).unwrap_or(1);
            let vals: Vec<Option<&str>> = (0..rows_in_group)
                .map(|_| {
                    if rng.is_null(null_pct) {
                        None
                    } else {
                        let idx = usize::try_from(rng.next_u64() % n).unwrap_or(0);
                        Some(values[idx].as_str())
                    }
                })
                .collect();
            Arc::new(StringArray::from(vals))
        }
        ColKind::WeightedCategorical { cumulative, total } => {
            let t = (*total).max(1);
            let vals: Vec<Option<&str>> = (0..rows_in_group)
                .map(|_| {
                    if rng.is_null(null_pct) {
                        None
                    } else {
                        let pick = (rng.next_u64() % t) + 1;
                        let pos = cumulative.partition_point(|(cum, _)| *cum < pick);
                        let idx = pos.min(cumulative.len().saturating_sub(1));
                        Some(cumulative[idx].1.as_str())
                    }
                })
                .collect();
            Arc::new(StringArray::from(vals))
        }
        ColKind::Utf8 { prefix } => {
            let vals: Vec<Option<String>> = (0..rows_in_group)
                .map(|_| {
                    (!rng.is_null(null_pct))
                        .then(|| format!("{prefix}-{:06x}", rng.next_u64() & 0xFF_FFFF))
                })
                .collect();
            Arc::new(StringArray::from(vals))
        }
        ColKind::Email { domain } => {
            let vals: Vec<Option<String>> = (0..rows_in_group)
                .map(|i| {
                    if rng.is_null(null_pct) {
                        None
                    } else {
                        let id = row_start + u64::try_from(i).unwrap_or(0) + 1;
                        Some(format!("user{id:06}@{domain}"))
                    }
                })
                .collect();
            Arc::new(StringArray::from(vals))
        }
    }
}

fn synth_group_batch(
    cols: &[ColSpec],
    schema: &SchemaRef,
    master_seed: u64,
    group_idx: u64,
    rg_size: u64,
    total_rows: u64,
) -> Result<RecordBatch, String> {
    let row_start = group_idx.saturating_mul(rg_size);
    let rows_in_group = usize::try_from((total_rows - row_start).min(rg_size)).unwrap_or(0);
    let mut rng = FastRng::new(item_seed(master_seed, group_idx));
    let arrays: Vec<ArrayRef> = cols
        .iter()
        .map(|col| build_column_array(col, row_start, rows_in_group, &mut rng))
        .collect();
    RecordBatch::try_new(Arc::clone(schema), arrays)
        .map_err(|e| format!("arrow batch build: {e}"))
}

/// Generate deterministic Arrow 58 `RecordBatch`es in parallel across CPU cores via Rayon.
pub fn generate_batches(
    total_rows: u64,
    row_group_size: u64,
    master_seed: u64,
    col_specs: Vec<(String, String)>,
) -> Result<(SchemaRef, Vec<RecordBatch>), String> {
    let cols = parse_col_specs(col_specs)?;
    let rg_size = if row_group_size == 0 {
        250_000
    } else {
        row_group_size
    }
    .max(1);
    let schema = build_schema(&cols);
    let num_groups = total_rows.div_ceil(rg_size);
    let batches: Vec<RecordBatch> = (0..num_groups)
        .into_par_iter()
        .map(|g| synth_group_batch(&cols, &schema, master_seed, g, rg_size, total_rows))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((schema, batches))
}

/// Generate a deterministic Arrow 58 IPC file (`.arrow`) in parallel across CPU cores via Rayon.
pub fn generate_ipc(
    out_path: String,
    total_rows: u64,
    row_group_size: u64,
    master_seed: u64,
    col_specs: Vec<(String, String)>,
) -> Result<ArrowRef, String> {
    let (schema, batches) = generate_batches(total_rows, row_group_size, master_seed, col_specs)?;
    write_batches_ipc(&out_path, &schema, &batches)
}

/// Generate a bounded-RAM sequence of deterministic Arrow 58 IPC chunk files with continuous
/// non-overlapping row offsets (`seq_id`, `seq_int`, `timestamp_ms`), ready to stream into
/// `Kafka.produce_from_ipc!`, `Pg.copy_from_ipc!`, `Flight.do_put_from_ipc!`, or `Data.write_delta!`.
pub fn generate_stream_chunks(
    out_dir: String,
    total_rows: u64,
    chunk_rows: u64,
    master_seed: u64,
    col_specs: Vec<(String, String)>,
) -> Result<Vec<ArrowRef>, String> {
    let cols = parse_col_specs(col_specs)?;
    let step = if chunk_rows == 0 { 50_000 } else { chunk_rows }.max(1);
    let schema = build_schema(&cols);
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("generate_stream_chunks mkdir `{out_dir}`: {e}"))?;
    let num_chunks = total_rows.div_ceil(step);
    let mut refs = Vec::with_capacity(usize::try_from(num_chunks).unwrap_or(0));
    for chunk_idx in 0..num_chunks {
        let batch = synth_group_batch(&cols, &schema, master_seed, chunk_idx, step, total_rows)?;
        let chunk_path = format!("{out_dir}/chunk-{chunk_idx:05}.arrow");
        let r = write_batches_ipc(&chunk_path, &schema, &[batch])?;
        refs.push(r);
    }
    Ok(refs)
}

/// Generate deterministic L2-normalized embedding vectors ready for `Qdrant.upsert!`.
pub fn generate_vectors(
    count: u64,
    dim: usize,
    master_seed: u64,
    prefix: &str,
) -> Result<Vec<VectorPoint>, String> {
    if dim == 0 || dim > 4096 {
        return Err(format!(
            "generate_vectors: dim `{dim}` must be between 1 and 4096"
        ));
    }
    let buckets = ["markets", "risk", "governance", "reference", "analytics"];
    let points: Vec<VectorPoint> = (0..count)
        .into_par_iter()
        .map(|i| {
            let mut rng = FastRng::new(item_seed(master_seed, i));
            let mut raw = Vec::with_capacity(dim);
            let mut norm_sq = 0.0_f64;
            for _ in 0..dim {
                let v = rng.next_normal(0.0, 1.0);
                norm_sq += v * v;
                raw.push(v);
            }
            let norm = norm_sq.sqrt().max(1e-9);
            for v in &mut raw {
                *v = ((*v / norm) * 10_000.0).round() / 10_000.0;
            }
            let id = i + 1;
            let bucket = buckets[usize::try_from(i % 5).unwrap_or(0)].to_owned();
            VectorPoint {
                id,
                vector: raw,
                label: format!("{prefix}-{id:06}"),
                bucket,
            }
        })
        .collect();
    Ok(points)
}

/// Generate a deterministic, schema-driven Parquet dataset in parallel across CPU cores via Rayon.
///
/// Supported column specs: `int64:min:max`, `float64:min:max`, `normal:mean:stddev`,
/// `lognormal:mu:sigma`, `bool`, `timestamp_ms:base:step`, `date:YYYY-MM-DD:span_days`,
/// `seq_id:PREFIX`, `uuid`, `cat:A|B|C`, `weighted_cat:A=70|B=20|C=10`, `utf8:prefix`,
/// `email:domain`, and `nullable:<pct>:<inner_spec>`.
pub fn generate_parquet(
    out_path: String,
    total_rows: u64,
    row_group_size: u64,
    master_seed: u64,
    compression: String,
    col_specs: Vec<(String, String)>,
) -> Result<ParquetGenResult, String> {
    let cols = parse_col_specs(col_specs)?;
    let rg_size = if row_group_size == 0 {
        500_000
    } else {
        row_group_size
    }
    .max(1);
    let started = Instant::now();
    let schema = build_schema(&cols);

    let codec = match compression.to_ascii_lowercase().as_str() {
        "none" | "uncompressed" => ParquetCompression::UNCOMPRESSED,
        "snappy" => ParquetCompression::SNAPPY,
        _ => ParquetCompression::ZSTD(ZstdLevel::default()),
    };

    let target = Path::new(&out_path);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
    }
    let file = fs::File::create(target).map_err(|e| format!("create `{out_path}`: {e}"))?;
    let props = WriterProperties::builder().set_compression(codec).build();
    let mut writer = ArrowWriter::try_new(file, Arc::clone(&schema), Some(props))
        .map_err(|e| format!("parquet writer init: {e}"))?;

    let num_groups = total_rows.div_ceil(rg_size);
    let window_size: u64 = 8;
    let mut group_idx: u64 = 0;

    while group_idx < num_groups {
        let end_group = (group_idx + window_size).min(num_groups);
        let batches: Vec<RecordBatch> = (group_idx..end_group)
            .into_par_iter()
            .map(|g| synth_group_batch(&cols, &schema, master_seed, g, rg_size, total_rows))
            .collect::<Result<Vec<_>, _>>()?;

        for batch in &batches {
            writer
                .write(batch)
                .map_err(|e| format!("parquet write batch: {e}"))?;
        }
        group_idx = end_group;
    }

    writer
        .close()
        .map_err(|e| format!("parquet close `{out_path}`: {e}"))?;
    let bytes = fs::metadata(target).map_or(0, |m| m.len());
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(ParquetGenResult {
        path: out_path,
        rows: total_rows,
        row_groups: num_groups,
        bytes,
        duration_ms,
    })
}

/// Generate a deterministic synthetic unstructured media corpus in parallel on Rayon.
pub fn generate_media_corpus(out_dir: String) -> Result<Vec<GeneratedAsset>, String> {
    let base = Path::new(&out_dir);
    let specs: &[(&str, SynthFn)] = &[
        ("audio/q4-earnings-call-clip.wav", synth_wav),
        ("audio/risk-desk-briefing.wav", synth_wav),
        ("pdf/meridian-q4-10q-filing.pdf", synth_pdf),
        ("pdf/caspian-margin-methodology.pdf", synth_pdf),
        ("images/venue-depth-heatmap.png", synth_png),
        ("images/factor-exposure-chart.png", synth_png),
        ("images/topology-architecture.svg", synth_svg),
        ("transcripts/q4-earnings-call.vtt", synth_vtt),
    ];

    specs
        .par_iter()
        .map(|(rel, gen_fn)| {
            let full = base.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
            }
            let payload = gen_fn();
            fs::write(&full, &payload)
                .map_err(|e| format!("write `{}`: {e}", full.display()))?;
            Ok(GeneratedAsset {
                rel_path: rel.to_string(),
                bytes: payload.len() as u64,
            })
        })
        .collect()
}

fn synth_wav() -> Vec<u8> {
    let sample_rate: u32 = 8_000;
    let num_samples: u32 = 4_000;
    let data_bytes: u32 = num_samples * 2;
    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_samples {
        let phase = (f64::from(i) * 440.0 * std::f64::consts::TAU) / f64::from(sample_rate);
        #[allow(clippy::cast_possible_truncation)]
        let sample = (phase.sin() * 12_000.0) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn synth_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let obj1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let obj2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    let obj3 = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n",
    );
    let stream = b"BT /F1 18 Tf 72 720 Td (Roc CLI Synthetic Filing Corpus) Tj ET";
    let obj4 = pdf.len();
    let _ = write!(
        pdf,
        "4 0 obj\n<< /Length {} >>\nstream\n",
        stream.len()
    );
    pdf.extend_from_slice(stream);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    let obj5 = pdf.len();
    pdf.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );
    let xref = pdf.len();
    let _ = write!(
        pdf,
        "xref\n0 6\n0000000000 65535 f \n{obj1:010} 00000 n \n{obj2:010} 00000 n \n{obj3:010} 00000 n \n{obj4:010} 00000 n \n{obj5:010} 00000 n \ntrailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    );
    pdf
}

fn png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&kind);
    hasher.update(data);
    out.extend_from_slice(&hasher.finalize().to_be_bytes());
    out
}

fn synth_png() -> Vec<u8> {
    let width: u32 = 32;
    let height: u32 = 32;
    let mut raw = Vec::with_capacity((height * (1 + width * 3)) as usize);
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            raw.push(u8::try_from((x * 8) % 256).unwrap_or(0));
            raw.push(u8::try_from((y * 8) % 256).unwrap_or(0));
            raw.push(180);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    let _ = encoder.write_all(&raw);
    let compressed = encoder.finish().unwrap_or_default();

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);

    let mut png = Vec::new();
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    png.extend_from_slice(&png_chunk(*b"IHDR", &ihdr));
    png.extend_from_slice(&png_chunk(*b"IDAT", &compressed));
    png.extend_from_slice(&png_chunk(*b"IEND", &[]));
    png
}

fn synth_svg() -> Vec<u8> {
    b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 240 120\"><rect width=\"240\" height=\"120\" fill=\"#0f172a\"/><text x=\"16\" y=\"66\" fill=\"#38bdf8\" font-family=\"sans-serif\" font-size=\"14\">Synthetic Topology Diagram</text></svg>\n".to_vec()
}

fn synth_vtt() -> Vec<u8> {
    b"WEBVTT\n\n00:00:00.000 --> 00:00:04.000\nWelcome to the Meridian Q4 institutional desk briefing.\n\n00:00:04.000 --> 00:00:08.500\nEquity liquidity and VaR budgets remain within policy limits.\n".to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_rich_distributions_nulls_and_normalized_vectors() {
        let (schema, batches) = generate_batches(
            500,
            250,
            42,
            vec![
                ("trade_id".into(), "seq_id:TRD-".into()),
                ("event_id".into(), "uuid".into()),
                ("trade_date".into(), "date:2026-01-01:90".into()),
                ("desk".into(), "weighted_cat:Rates=60|Credit=30|FX=10".into()),
                ("spread_bps".into(), "normal:12.5:2.5".into()),
                ("notional".into(), "lognormal:10.0:1.0".into()),
                ("email".into(), "email:desk.example".into()),
                ("optional_tag".into(), "nullable:20:utf8:TAG".into()),
            ],
        )
        .expect("generate_batches");
        assert_eq!(schema.fields().len(), 8);
        assert_eq!(batches.len(), 2);
        let total: usize = batches.iter().map(RecordBatch::num_rows).sum();
        assert_eq!(total, 500);
        // Verify nullable column actually injected NULLs
        let null_count: usize = batches.iter().map(|b| b.column(7).null_count()).sum();
        assert!(null_count > 30 && null_count < 180, "null_count={null_count}");

        let vecs = generate_vectors(10, 8, 99, "asset").expect("generate_vectors");
        assert_eq!(vecs.len(), 10);
        assert_eq!(vecs[0].vector.len(), 8);
        let norm: f64 = vecs[0].vector.iter().map(|v| v * v).sum::<f64>().sqrt();
        assert!((norm - 1.0).abs() < 0.01, "norm={norm}");
    }
}
