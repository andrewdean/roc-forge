//! Zero-copy Arrow IPC data-plane foundation shared by all tabular `roc-forge` extensions
//! (`roc-forge-ext-data`, `roc-forge-ext-postgres`, `roc-forge-ext-sqlite`, `roc-forge-ext-kafka`).
//!
//! Instead of pushing millions of rows over NDJSON stdio, extensions stream Arrow `RecordBatch`es
//! into Arrow IPC files/streams and exchange compact [`ArrowRef`] handles across NDJSON.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arrow_array::RecordBatch;
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_ipc::reader::FileReader;
use arrow_ipc::writer::FileWriter;
use arrow_schema::SchemaRef;

use crate::term::format_box_table;

static IPC_SEQ: AtomicU64 = AtomicU64::new(1);

/// Compact control-plane handle pointing to an Arrow IPC file on the data plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrowRef {
    pub path: String,
    pub rows: u64,
    pub columns: Vec<(String, String)>,
    pub bytes: u64,
}

/// Allocates a unique scratch Arrow IPC path under `$TMPDIR/roc-forge-ipc/`.
pub fn next_ipc_path(prefix: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("roc-forge-ipc");
    fs::create_dir_all(&dir).map_err(|e| format!("create ipc dir `{}`: {e}", dir.display()))?;
    let seq = IPC_SEQ.fetch_add(1, Ordering::Relaxed);
    Ok(dir.join(format!("{prefix}-{}-{seq}.arrow", std::process::id())))
}

/// Extracts `(column_name, arrow_data_type)` pairs from an Arrow [`SchemaRef`].
pub fn schema_columns(schema: &SchemaRef) -> Vec<(String, String)> {
    schema
        .fields()
        .iter()
        .map(|f| (f.name().clone(), f.data_type().to_string()))
        .collect()
}

/// Writes Arrow `RecordBatch`es to an Arrow IPC file at `path` (or auto-allocated temp path
/// when `path` is empty) and returns a compact [`ArrowRef`].
pub fn write_batches_ipc(
    path: &str,
    schema: &SchemaRef,
    batches: &[RecordBatch],
) -> Result<ArrowRef, String> {
    let target = if path.trim().is_empty() {
        next_ipc_path("batch")?
    } else {
        let p = PathBuf::from(path);
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
        }
        p
    };

    let file = File::create(&target)
        .map_err(|e| format!("create Arrow IPC `{}`: {e}", target.display()))?;
    let mut writer = FileWriter::try_new(file, schema.as_ref())
        .map_err(|e| format!("init Arrow IPC writer: {e}"))?;

    let mut total_rows = 0u64;
    for batch in batches {
        writer
            .write(batch)
            .map_err(|e| format!("write Arrow IPC batch: {e}"))?;
        total_rows = total_rows.saturating_add(batch.num_rows() as u64);
    }
    writer
        .finish()
        .map_err(|e| format!("finish Arrow IPC writer: {e}"))?;

    let bytes = fs::metadata(&target).map_or(0, |m| m.len());
    Ok(ArrowRef {
        path: target.to_string_lossy().into_owned(),
        rows: total_rows,
        columns: schema_columns(schema),
        bytes,
    })
}

/// Reads all `RecordBatch`es and the [`SchemaRef`] from an Arrow IPC file.
pub fn read_batches_ipc(path: &str) -> Result<(SchemaRef, Vec<RecordBatch>), String> {
    let file = File::open(Path::new(path))
        .map_err(|e| format!("open Arrow IPC `{path}`: {e}"))?;
    let reader = FileReader::try_new(file, None)
        .map_err(|e| format!("read Arrow IPC `{path}`: {e}"))?;
    let schema = reader.schema();
    let mut batches = Vec::new();
    for batch_res in reader {
        let batch = batch_res.map_err(|e| format!("decode Arrow IPC batch `{path}`: {e}"))?;
        batches.push(batch);
    }
    Ok((schema, batches))
}

/// Renders up to `limit` rows from Arrow `RecordBatch`es as a NuShell-style Unicode box table.
pub fn format_batches_table(batches: &[RecordBatch], limit: usize) -> Result<String, String> {
    let Some(first) = batches.first() else {
        return Ok("(empty table)".to_owned());
    };
    let schema = first.schema();
    let headers: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let opts = FormatOptions::default().with_null("null");

    for batch in batches {
        if rows.len() >= limit {
            break;
        }
        let formatters: Vec<ArrayFormatter<'_>> = (0..batch.num_columns())
            .map(|c| {
                ArrayFormatter::try_new(batch.column(c).as_ref(), &opts)
                    .map_err(|e| format!("arrow format col {c}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let take = (limit - rows.len()).min(batch.num_rows());
        for r in 0..take {
            let mut row = Vec::with_capacity(formatters.len());
            for fmt in &formatters {
                row.push(fmt.value(r).to_string());
            }
            rows.push(row);
        }
    }

    Ok(format_box_table(&headers, &rows))
}

/// Converts up to `limit` rows from Arrow `RecordBatch`es into `Vec<BTreeMap<String, serde_json::Value>>`.
pub fn batches_head_json(
    batches: &[RecordBatch],
    limit: usize,
) -> Result<Vec<BTreeMap<String, serde_json::Value>>, String> {
    let Some(first) = batches.first() else {
        return Ok(Vec::new());
    };
    let schema = first.schema();
    let col_names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    let mut out = Vec::new();
    let opts = FormatOptions::default().with_null("");

    for batch in batches {
        if out.len() >= limit {
            break;
        }
        let formatters: Vec<ArrayFormatter<'_>> = (0..batch.num_columns())
            .map(|c| {
                ArrayFormatter::try_new(batch.column(c).as_ref(), &opts)
                    .map_err(|e| format!("arrow format col {c}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let take = (limit - out.len()).min(batch.num_rows());
        for r in 0..take {
            let mut map = BTreeMap::new();
            for (c, col_name) in col_names.iter().enumerate() {
                let col = batch.column(c);
                let val = if col.is_null(r) {
                    serde_json::Value::Null
                } else {
                    arrow_cell_to_json(col.as_ref(), r, &formatters[c])
                };
                map.insert(col_name.clone(), val);
            }
            out.push(map);
        }
    }
    Ok(out)
}

fn arrow_cell_to_json(
    col: &dyn arrow_array::Array,
    row: usize,
    fmt: &ArrayFormatter<'_>,
) -> serde_json::Value {
    use arrow_array::{
        BooleanArray, Float32Array, Float64Array, Int8Array, Int16Array, Int32Array, Int64Array,
        UInt8Array, UInt16Array, UInt32Array, UInt64Array,
    };

    if let Some(a) = col.as_any().downcast_ref::<BooleanArray>() {
        return serde_json::Value::Bool(a.value(row));
    }
    if let Some(a) = col.as_any().downcast_ref::<Int64Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<Int32Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<Int16Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<Int8Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt64Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt32Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt16Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt8Array>() {
        return serde_json::Value::Number(a.value(row).into());
    }
    if let Some(a) = col.as_any().downcast_ref::<Float64Array>() {
        return serde_json::Number::from_f64(a.value(row))
            .map_or(serde_json::Value::Null, serde_json::Value::Number);
    }
    if let Some(a) = col.as_any().downcast_ref::<Float32Array>() {
        return serde_json::Number::from_f64(f64::from(a.value(row)))
            .map_or(serde_json::Value::Null, serde_json::Value::Number);
    }
    serde_json::Value::String(fmt.value(row).to_string())
}

/// Converts an [`ArrowRef`] into a `roc-forge-script` `ScriptValue` record.
#[cfg(feature = "script-host")]
pub fn arrow_ref_to_sv(r: &ArrowRef) -> roc_forge_script::ScriptValue {
    use roc_forge_script::ScriptValue;
    let cols = r
        .columns
        .iter()
        .map(|(n, ty)| {
            ScriptValue::tuple(vec![ScriptValue::str(n.clone()), ScriptValue::str(ty.clone())])
        })
        .collect();
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    map.insert(Arc::from("path"), ScriptValue::str(r.path.clone()));
    map.insert(Arc::from("rows"), ScriptValue::U64(r.rows));
    map.insert(Arc::from("columns"), ScriptValue::list(cols));
    map.insert(Arc::from("bytes"), ScriptValue::U64(r.bytes));
    ScriptValue::record(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{Int64Array, StringArray};
    use arrow_schema::{DataType, Field, Schema};

    #[test]
    fn arrow_ipc_roundtrip_and_table_preview_work() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("symbol", DataType::Utf8, false),
            Field::new("qty", DataType::Int64, false),
        ]));
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(StringArray::from(vec!["AAPL", "NVDA"])),
                Arc::new(Int64Array::from(vec![100, 250])),
            ],
        )
        .expect("batch");

        let ipc_ref = write_batches_ipc("", &schema, &[batch]).expect("write ipc");
        assert_eq!(ipc_ref.rows, 2);
        assert!(ipc_ref.bytes > 0);

        let (read_schema, read_batches) = read_batches_ipc(&ipc_ref.path).expect("read ipc");
        assert_eq!(read_schema.fields().len(), 2);
        assert_eq!(read_batches[0].num_rows(), 2);

        let table = format_batches_table(&read_batches, 10).expect("table");
        assert!(table.contains("AAPL"));
        assert!(table.contains("250"));

        let head = batches_head_json(&read_batches, 1).expect("head");
        assert_eq!(head.len(), 1);
        assert_eq!(head[0]["symbol"], "AAPL");
        assert_eq!(head[0]["qty"], 100);

        let _ = fs::remove_file(&ipc_ref.path);
    }
}
