//! Opt-in `SQLite` [`ScriptExtension`] exposing `Sqlite.*` (11 functions) with zero-copy Arrow 58
//! IPC import/export (`Sqlite.query_to_ipc!`, `Sqlite.load_ipc!`) under `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_schema::{DataType, Field, Schema};
use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};

use crate::arrow_ipc::{
    arrow_ref_to_sv, format_batches_table, read_batches_ipc, write_batches_ipc,
};

/// Opt-in `SQLite` extension (`Sqlite.*`, 11 functions) with bundled `SQLite` and Arrow IPC bridge.
#[derive(Clone, Default)]
pub struct SqliteExtension {
    conns: Arc<Mutex<BTreeMap<u64, Mutex<Connection>>>>,
    next_id: Arc<AtomicU64>,
}

impl SqliteExtension {
    pub fn new() -> Self {
        Self {
            conns: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl ScriptExtension for SqliteExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("open", "Open a SQLite database (`:memory:` or file path) and return handle ID"),
            ("close", "Close an open SQLite database handle"),
            ("execute", "Execute a parameterized SQL statement, returning rows affected"),
            ("execute_batch", "Execute a multi-statement SQL script (DDL/seed)"),
            ("query", "Run a parameterized SELECT query returning List(Record)"),
            ("query_one", "Run a parameterized SELECT query returning the first Record"),
            ("tables", "List user tables in the SQLite database"),
            ("schema", "Inspect columns of a SQLite table via PRAGMA table_info"),
            ("query_to_ipc", "Stream SQLite query results directly into an Arrow IPC file"),
            ("load_ipc", "Bulk-load an Arrow IPC file into a SQLite table inside a transaction"),
            ("query_table", "Run a SQLite query and format up to `limit` rows as a Unicode table"),
        ];
        ExtensionMeta {
            name: "sqlite".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Embedded SQLite scripting with parameterized queries and Arrow IPC bridge (rusqlite)"
                .to_owned(),
            modules: vec!["Sqlite".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Sqlite".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        let conns = Arc::clone(&self.conns);
        let seq = Arc::clone(&self.next_id);
        reg.register("Sqlite", "open", move |_ctx, args| {
            let path = arg_str(args, 0);
            let conn = if path.is_empty() || path == ":memory:" {
                Connection::open_in_memory()
            } else {
                Connection::open(&path)
            }
            .map_err(|e| format!("sqlite open `{path}`: {e}"));
            match conn {
                Ok(c) => {
                    let id = seq.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut map) = conns.lock() {
                        map.insert(id, Mutex::new(c));
                    }
                    Ok(ScriptValue::ok(ScriptValue::U64(id)))
                }
                Err(msg) => Ok(ScriptValue::err(ScriptValue::str(msg))),
            }
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "close", move |_ctx, args| {
            let id = arg_u64(args, 0);
            if let Ok(mut map) = conns.lock() {
                map.remove(&id);
            }
            Ok(ScriptValue::ok(ScriptValue::Unit))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "execute", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_sql_params(args.get(2));
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let n = conn
                    .execute(&sql, params_from_iter(params.iter()))
                    .map_err(|e| format!("sqlite execute: {e}"))?;
                Ok(ScriptValue::U64(n as u64))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "execute_batch", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                conn.execute_batch(&sql)
                    .map_err(|e| format!("sqlite execute_batch: {e}"))?;
                Ok(ScriptValue::Unit)
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "query", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_sql_params(args.get(2));
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let rows = query_rows_sv(conn, &sql, &params)?;
                Ok(ScriptValue::list(rows))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "query_one", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_sql_params(args.get(2));
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let mut rows = query_rows_sv(conn, &sql, &params)?;
                if rows.is_empty() {
                    Err("sqlite query_one returned 0 rows".to_owned())
                } else {
                    Ok(rows.remove(0))
                }
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "tables", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                    )
                    .map_err(|e| format!("sqlite tables: {e}"))?;
                let names = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| format!("sqlite tables: {e}"))?
                    .filter_map(Result::ok)
                    .map(ScriptValue::str)
                    .collect();
                Ok(ScriptValue::list(names))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "schema", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let table = arg_str(args, 1);
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let quoted = table.replace('"', "\"\"");
                let sql = format!("PRAGMA table_info(\"{quoted}\")");
                let mut stmt = conn
                    .prepare(&sql)
                    .map_err(|e| format!("sqlite schema `{table}`: {e}"))?;
                let cols: Vec<ScriptValue> = stmt
                    .query_map([], |row| {
                        Ok(record([
                            ("cid", ScriptValue::I64(row.get::<_, i64>(0)?)),
                            ("name", ScriptValue::str(row.get::<_, String>(1)?)),
                            ("col_type", ScriptValue::str(row.get::<_, String>(2)?)),
                            ("notnull", ScriptValue::Bool(row.get::<_, i64>(3)? != 0)),
                            ("pk", ScriptValue::Bool(row.get::<_, i64>(5)? != 0)),
                        ]))
                    })
                    .map_err(|e| format!("sqlite schema `{table}`: {e}"))?
                    .filter_map(Result::ok)
                    .collect();
                Ok(ScriptValue::list(cols))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "query_to_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_sql_params(args.get(2));
            let out_path = arg_str(args, 3);
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let (schema, batch) = query_to_arrow_batch(conn, &sql, &params)?;
                let ipc_ref = write_batches_ipc(&out_path, &schema, &[batch])?;
                Ok(arrow_ref_to_sv(&ipc_ref))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "load_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let table = arg_str(args, 1);
            let ipc_path = arg_str(args, 2);
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let inserted = load_ipc_into_sqlite(conn, &table, &ipc_path)?;
                Ok(ScriptValue::U64(inserted))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Sqlite", "query_table", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_sql_params(args.get(2));
            let limit = usize::try_from(arg_u64(args, 3)).unwrap_or(50).max(1);
            Ok(res_to_sv(with_conn(&conns, id, |conn| {
                let (_schema, batch) = query_to_arrow_batch(conn, &sql, &params)?;
                let rendered = format_batches_table(&[batch], limit)?;
                Ok(ScriptValue::str(rendered))
            })))
        });

        Ok(())
    }
}

fn with_conn<T>(
    conns: &Arc<Mutex<BTreeMap<u64, Mutex<Connection>>>>,
    id: u64,
    f: impl FnOnce(&mut Connection) -> Result<T, String>,
) -> Result<T, String> {
    let map = conns
        .lock()
        .map_err(|_| "sqlite connection map poisoned".to_owned())?;
    let conn_mtx = map
        .get(&id)
        .ok_or_else(|| format!("sqlite handle `{id}` not found"))?;
    let mut conn = conn_mtx
        .lock()
        .map_err(|_| format!("sqlite handle `{id}` mutex poisoned"))?;
    f(&mut conn)
}

fn query_rows_sv(
    conn: &Connection,
    sql: &str,
    params: &[SqlValue],
) -> Result<Vec<ScriptValue>, String> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("sqlite prepare: {e}"))?;
    let col_names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let mut rows = stmt
        .query(params_from_iter(params.iter()))
        .map_err(|e| format!("sqlite query: {e}"))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|e| format!("sqlite row: {e}"))? {
        let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
        for (i, name) in col_names.iter().enumerate() {
            let val = match row.get_ref(i).map_err(|e| format!("sqlite col `{name}`: {e}"))? {
                ValueRef::Null => ScriptValue::none(),
                ValueRef::Integer(n) => ScriptValue::I64(n),
                ValueRef::Real(f) => ScriptValue::F64(f),
                ValueRef::Text(bytes) => {
                    ScriptValue::str(String::from_utf8_lossy(bytes).into_owned())
                }
                ValueRef::Blob(bytes) => ScriptValue::Bytes(Arc::from(bytes)),
            };
            map.insert(Arc::from(name.as_str()), val);
        }
        out.push(ScriptValue::record(map));
    }
    Ok(out)
}

fn query_to_arrow_batch(
    conn: &Connection,
    sql: &str,
    params: &[SqlValue],
) -> Result<(Arc<Schema>, RecordBatch), String> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("sqlite prepare: {e}"))?;
    let col_names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let col_count = col_names.len();
    let mut columns: Vec<Vec<SqlValue>> = (0..col_count).map(|_| Vec::new()).collect();

    let mut rows = stmt
        .query(params_from_iter(params.iter()))
        .map_err(|e| format!("sqlite query: {e}"))?;
    while let Some(row) = rows.next().map_err(|e| format!("sqlite row: {e}"))? {
        for (i, col_buf) in columns.iter_mut().enumerate() {
            let val = row
                .get_ref(i)
                .map_err(|e| format!("sqlite col {i}: {e}"))?
                .into();
            col_buf.push(val);
        }
    }

    let mut fields = Vec::with_capacity(col_count);
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(col_count);
    for (name, vals) in col_names.into_iter().zip(columns) {
        let inferred = infer_sqlite_arrow_type(&vals);
        fields.push(Field::new(&name, inferred.clone(), true));
        let arr: ArrayRef = match inferred {
            DataType::Int64 => Arc::new(Int64Array::from(
                vals.iter()
                    .map(|v| match v {
                        SqlValue::Integer(n) => Some(*n),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )),
            DataType::Float64 => Arc::new(Float64Array::from(
                vals.iter()
                    .map(|v| match v {
                        SqlValue::Real(f) => Some(*f),
                        #[allow(clippy::cast_precision_loss)]
                        SqlValue::Integer(n) => Some(*n as f64),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )),
            _ => Arc::new(StringArray::from(
                vals.iter()
                    .map(|v| match v {
                        SqlValue::Null => None,
                        SqlValue::Integer(n) => Some(n.to_string()),
                        SqlValue::Real(f) => Some(f.to_string()),
                        SqlValue::Text(s) => Some(s.clone()),
                        SqlValue::Blob(b) => Some(format!("<blob:{}>", b.len())),
                    })
                    .collect::<Vec<_>>(),
            )),
        };
        arrays.push(arr);
    }

    let schema = Arc::new(Schema::new(fields));
    let batch = if arrays.is_empty() {
        RecordBatch::new_empty(Arc::clone(&schema))
    } else {
        RecordBatch::try_new(Arc::clone(&schema), arrays)
            .map_err(|e| format!("build Arrow batch from SQLite: {e}"))?
    };
    Ok((schema, batch))
}

fn infer_sqlite_arrow_type(vals: &[SqlValue]) -> DataType {
    let mut saw_int = false;
    let mut saw_real = false;
    for v in vals {
        match v {
            SqlValue::Null => {}
            SqlValue::Integer(_) => saw_int = true,
            SqlValue::Real(_) => saw_real = true,
            SqlValue::Text(_) | SqlValue::Blob(_) => return DataType::Utf8,
        }
    }
    if saw_real {
        DataType::Float64
    } else if saw_int {
        DataType::Int64
    } else {
        DataType::Utf8
    }
}

fn load_ipc_into_sqlite(conn: &mut Connection, table: &str, ipc_path: &str) -> Result<u64, String> {
    let (schema, batches) = read_batches_ipc(ipc_path)?;
    if schema.fields().is_empty() {
        return Err("Arrow IPC file has 0 columns".to_owned());
    }
    let quoted_table = table.replace('"', "\"\"");
    let col_defs: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| {
            let sql_ty = match f.data_type() {
                DataType::Int8
                | DataType::Int16
                | DataType::Int32
                | DataType::Int64
                | DataType::UInt8
                | DataType::UInt16
                | DataType::UInt32
                | DataType::UInt64
                | DataType::Boolean => "INTEGER",
                DataType::Float16 | DataType::Float32 | DataType::Float64 => "REAL",
                DataType::Binary | DataType::LargeBinary => "BLOB",
                _ => "TEXT",
            };
            format!("\"{}\" {sql_ty}", f.name().replace('"', "\"\""))
        })
        .collect();
    let create_sql = format!(
        "CREATE TABLE IF NOT EXISTS \"{quoted_table}\" ({})",
        col_defs.join(", ")
    );
    conn.execute(&create_sql, [])
        .map_err(|e| format!("create SQLite table `{table}`: {e}"))?;

    let placeholders: Vec<&str> = (0..schema.fields().len()).map(|_| "?").collect();
    let insert_sql = format!(
        "INSERT INTO \"{quoted_table}\" VALUES ({})",
        placeholders.join(", ")
    );

    let tx = conn
        .transaction()
        .map_err(|e| format!("begin SQLite tx: {e}"))?;
    let mut total = 0u64;
    let opts = FormatOptions::default().with_null("");
    {
        let mut stmt = tx
            .prepare(&insert_sql)
            .map_err(|e| format!("prepare SQLite insert: {e}"))?;
        for batch in &batches {
            let formatters: Vec<ArrayFormatter<'_>> = (0..batch.num_columns())
                .map(|c| {
                    ArrayFormatter::try_new(batch.column(c).as_ref(), &opts)
                        .map_err(|e| format!("arrow format col {c}: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            for r in 0..batch.num_rows() {
                let row_params: Vec<SqlValue> = (0..batch.num_columns())
                    .map(|c| arrow_cell_to_sqlite(batch.column(c).as_ref(), r, &formatters[c]))
                    .collect();
                stmt.execute(params_from_iter(row_params.iter()))
                    .map_err(|e| format!("insert SQLite row: {e}"))?;
                total += 1;
            }
        }
    }
    tx.commit().map_err(|e| format!("commit SQLite tx: {e}"))?;
    Ok(total)
}

fn arrow_cell_to_sqlite(
    col: &dyn arrow_array::Array,
    row: usize,
    fmt: &ArrayFormatter<'_>,
) -> SqlValue {
    use arrow_array::{
        BooleanArray, Float32Array, Float64Array, Int8Array, Int16Array, Int32Array, Int64Array,
        UInt8Array, UInt16Array, UInt32Array, UInt64Array,
    };
    if col.is_null(row) {
        return SqlValue::Null;
    }
    if let Some(a) = col.as_any().downcast_ref::<BooleanArray>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<Int64Array>() {
        return SqlValue::Integer(a.value(row));
    }
    if let Some(a) = col.as_any().downcast_ref::<Int32Array>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<Int16Array>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<Int8Array>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt64Array>() {
        return i64::try_from(a.value(row))
            .map_or_else(|_| SqlValue::Text(a.value(row).to_string()), SqlValue::Integer);
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt32Array>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt16Array>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<UInt8Array>() {
        return SqlValue::Integer(i64::from(a.value(row)));
    }
    if let Some(a) = col.as_any().downcast_ref::<Float64Array>() {
        return SqlValue::Real(a.value(row));
    }
    if let Some(a) = col.as_any().downcast_ref::<Float32Array>() {
        return SqlValue::Real(f64::from(a.value(row)));
    }
    SqlValue::Text(fmt.value(row).to_string())
}

fn extract_sql_params(val: Option<&ScriptValue>) -> Vec<SqlValue> {
    let Some(ScriptValue::List(items)) = val else {
        return Vec::new();
    };
    items
        .iter()
        .map(|v| match v {
            ScriptValue::Unit => SqlValue::Null,
            ScriptValue::Bool(b) => SqlValue::Integer(i64::from(*b)),
            ScriptValue::I64(n) => SqlValue::Integer(*n),
            ScriptValue::U64(n) => i64::try_from(*n)
                .map_or_else(|_| SqlValue::Text(n.to_string()), SqlValue::Integer),
            ScriptValue::F64(f) => SqlValue::Real(*f),
            ScriptValue::Str(s) => SqlValue::Text(s.to_string()),
            ScriptValue::Bytes(b) => SqlValue::Blob(b.to_vec()),
            ScriptValue::Tag { name, .. } if name.as_ref() == "None" => SqlValue::Null,
            other => SqlValue::Text(other.to_string()),
        })
        .collect()
}

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    match args.get(idx) {
        Some(ScriptValue::Str(s)) => s.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn arg_u64(args: &[ScriptValue], idx: usize) -> u64 {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roc_forge_script::ScriptContext;

    #[test]
    fn sqlite_extension_queries_exports_arrow_ipc_and_reloads_roundtrip() {
        let ext = SqliteExtension::new();
        let mut host = HostRegistry::empty();
        host.install_extension(&ext).expect("install sqlite ext");
        let ctx = ScriptContext::default();

        let ScriptValue::Tag { payload, .. } = host
            .invoke(&ctx, "Sqlite", "open", &[ScriptValue::str(":memory:")])
            .expect("open")
        else {
            panic!("expected Ok");
        };
        let db = payload[0].clone();

        let _ = host
            .invoke(
                &ctx,
                "Sqlite",
                "execute_batch",
                &[
                    db.clone(),
                    ScriptValue::str(
                        "CREATE TABLE trades (symbol TEXT, qty INTEGER, price REAL); \
                         INSERT INTO trades VALUES ('AAPL', 100, 225.5), ('NVDA', 50, 140.25);",
                    ),
                ],
            )
            .expect("seed");

        let ipc_res = host
            .invoke(
                &ctx,
                "Sqlite",
                "query_to_ipc",
                &[
                    db.clone(),
                    ScriptValue::str("SELECT symbol, qty, price FROM trades ORDER BY symbol"),
                    ScriptValue::list(Vec::new()),
                    ScriptValue::str(""),
                ],
            )
            .expect("query_to_ipc");
        let ScriptValue::Tag { name, payload } = ipc_res else {
            panic!("expected Ok ipc");
        };
        assert_eq!(name.as_ref(), "Ok");
        let ipc_meta = payload[0].as_record().expect("ipc rec");
        assert_eq!(ipc_meta.get("rows"), Some(&ScriptValue::U64(2)));
        let ipc_path = ipc_meta
            .get("path")
            .and_then(ScriptValue::as_str)
            .expect("path")
            .to_owned();

        // Reload Arrow IPC into a brand-new table
        let loaded = host
            .invoke(
                &ctx,
                "Sqlite",
                "load_ipc",
                &[
                    db.clone(),
                    ScriptValue::str("trades_copy"),
                    ScriptValue::str(ipc_path.clone()),
                ],
            )
            .expect("load_ipc");
        assert_eq!(loaded, ScriptValue::ok(ScriptValue::U64(2)));

        let rows = host
            .invoke(
                &ctx,
                "Sqlite",
                "query",
                &[
                    db,
                    ScriptValue::str("SELECT symbol, qty FROM trades_copy ORDER BY symbol"),
                    ScriptValue::list(Vec::new()),
                ],
            )
            .expect("query copy");
        let ScriptValue::Tag { payload, .. } = rows else {
            panic!("expected Ok rows");
        };
        let list = payload[0].as_list().expect("list");
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[0].as_record().and_then(|m| m.get("symbol")).and_then(ScriptValue::as_str),
            Some("AAPL")
        );

        let _ = std::fs::remove_file(ipc_path);
    }
}
