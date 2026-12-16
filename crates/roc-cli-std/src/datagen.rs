//! Deterministic Rayon-parallel synthetic data generators:
//! - Structured Arrow/Parquet datasets (`generate_parquet`)
//! - Unstructured multimodal media corpus (`generate_media_corpus`: WAV, PDF, PNG, SVG, `WebVTT`)

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use arrow_array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray,
    TimestampMillisecondArray,
};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression as ParquetCompression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use rayon::prelude::*;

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

const fn item_seed(master_seed: u64, index: u64) -> u64 {
    let mut z = master_seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[derive(Debug, Clone)]
struct FastRng {
    state: u64,
}

impl FastRng {
    const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0xA076_1D64_78BD_642F
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64_unit(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        #[allow(clippy::cast_precision_loss)]
        let val = (bits as f64) * (1.0 / ((1u64 << 53) as f64));
        val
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
}

#[derive(Debug, Clone)]
enum ColKind {
    Int64 { min: i64, max: i64 },
    Float64 { min: f64, max: f64 },
    Bool,
    TimestampMs { base_ms: i64, step_ms: i64 },
    SeqId { prefix: String },
    Categorical { values: Vec<String> },
    Utf8 { prefix: String },
}

#[derive(Debug, Clone)]
struct ColSpec {
    name: String,
    kind: ColKind,
}

fn parse_col_specs(pairs: Vec<(String, String)>) -> Result<Vec<ColSpec>, String> {
    if pairs.is_empty() {
        return Err("parquet schema must contain at least 1 column".to_owned());
    }
    pairs
        .into_iter()
        .map(|(name, spec)| {
            let parts: Vec<&str> = spec.split(':').collect();
            let kind = match parts.first().copied().unwrap_or("") {
                "int64" => ColKind::Int64 {
                    min: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
                    max: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(10_000),
                },
                "float64" => ColKind::Float64 {
                    min: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(1.0),
                    max: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(1_000.0),
                },
                "bool" => ColKind::Bool,
                "timestamp_ms" => ColKind::TimestampMs {
                    base_ms: parts
                        .get(1)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(1_735_689_600_000),
                    step_ms: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(10),
                },
                "seq_id" => ColKind::SeqId {
                    prefix: parts.get(1).copied().unwrap_or("ID-").to_owned(),
                },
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
                    ColKind::Categorical { values }
                }
                "utf8" => ColKind::Utf8 {
                    prefix: parts.get(1).copied().unwrap_or("item").to_owned(),
                },
                other => {
                    return Err(format!(
                        "unknown column kind `{other}` for column `{name}`"
                    ));
                }
            };
            Ok(ColSpec { name, kind })
        })
        .collect()
}

/// Generate a deterministic, schema-driven Parquet dataset in parallel across CPU cores via Rayon.
///
/// Supported column specs: `int64:min:max`, `float64:min:max`, `bool`, `timestamp_ms:base:step`,
/// `seq_id:PREFIX`, `cat:A|B|C`, `utf8:prefix`.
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

    let fields: Vec<Field> = cols
        .iter()
        .map(|c| {
            let dt = match c.kind {
                ColKind::Int64 { .. } => DataType::Int64,
                ColKind::Float64 { .. } => DataType::Float64,
                ColKind::Bool => DataType::Boolean,
                ColKind::TimestampMs { .. } => DataType::Timestamp(TimeUnit::Millisecond, None),
                ColKind::SeqId { .. } | ColKind::Categorical { .. } | ColKind::Utf8 { .. } => {
                    DataType::Utf8
                }
            };
            Field::new(&c.name, dt, false)
        })
        .collect();
    let schema = Arc::new(Schema::new(fields));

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
            .map(|g| {
                let row_start = g.saturating_mul(rg_size);
                let rows_in_group =
                    usize::try_from((total_rows - row_start).min(rg_size)).unwrap_or(0);
                let mut rng = FastRng::new(item_seed(master_seed, g));
                let arrays: Vec<ArrayRef> = cols
                    .iter()
                    .map(|col| match &col.kind {
                        ColKind::Int64 { min, max } => {
                            let vals: Vec<i64> = (0..rows_in_group)
                                .map(|_| rng.range_i64(*min, *max))
                                .collect();
                            Arc::new(Int64Array::from(vals)) as ArrayRef
                        }
                        ColKind::Float64 { min, max } => {
                            let vals: Vec<f64> = (0..rows_in_group)
                                .map(|_| rng.range_f64(*min, *max))
                                .collect();
                            Arc::new(Float64Array::from(vals)) as ArrayRef
                        }
                        ColKind::Bool => {
                            let vals: Vec<bool> = (0..rows_in_group)
                                .map(|_| (rng.next_u64() & 1) == 1)
                                .collect();
                            Arc::new(BooleanArray::from(vals)) as ArrayRef
                        }
                        ColKind::TimestampMs { base_ms, step_ms } => {
                            let vals: Vec<i64> = (0..rows_in_group)
                                .map(|i| {
                                    let global_i = row_start + u64::try_from(i).unwrap_or(0);
                                    let delta = i64::try_from(global_i)
                                        .unwrap_or(i64::MAX)
                                        .saturating_mul(*step_ms);
                                    base_ms.saturating_add(delta)
                                })
                                .collect();
                            Arc::new(TimestampMillisecondArray::from(vals)) as ArrayRef
                        }
                        ColKind::SeqId { prefix } => {
                            let vals: Vec<String> = (0..rows_in_group)
                                .map(|i| {
                                    let id = row_start + u64::try_from(i).unwrap_or(0) + 1;
                                    format!("{prefix}{id:08}")
                                })
                                .collect();
                            Arc::new(StringArray::from(vals)) as ArrayRef
                        }
                        ColKind::Categorical { values } => {
                            let n = u64::try_from(values.len()).unwrap_or(1);
                            let vals: Vec<&str> = (0..rows_in_group)
                                .map(|_| {
                                    let idx = usize::try_from(rng.next_u64() % n).unwrap_or(0);
                                    values[idx].as_str()
                                })
                                .collect();
                            Arc::new(StringArray::from(vals)) as ArrayRef
                        }
                        ColKind::Utf8 { prefix } => {
                            let vals: Vec<String> = (0..rows_in_group)
                                .map(|_| format!("{prefix}-{:06x}", rng.next_u64() & 0xFF_FFFF))
                                .collect();
                            Arc::new(StringArray::from(vals)) as ArrayRef
                        }
                    })
                    .collect();
                RecordBatch::try_new(Arc::clone(&schema), arrays)
                    .map_err(|e| format!("arrow batch build: {e}"))
            })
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
