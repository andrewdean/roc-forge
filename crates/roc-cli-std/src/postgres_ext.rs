//! Opt-in `PostgreSQL` [`ScriptExtension`] exposing `Pg.*` (10 functions) with zero-copy Arrow 58
//! IPC streaming (`Pg.query_to_ipc!`, `Pg.copy_from_ipc!`) under `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arrow_array::{ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_schema::{DataType, Field, Schema};
use futures_util::SinkExt as _;
use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, NoTls, Row};

use crate::arrow_ipc::{arrow_ref_to_sv, read_batches_ipc, write_batches_ipc};
use crate::runtime;

/// Opt-in `PostgreSQL` extension (`Pg.*`, 10 functions) powered by `tokio-postgres` + Arrow IPC.
#[derive(Clone, Default)]
pub struct PostgresExtension {
    conns: Arc<Mutex<BTreeMap<u64, Arc<Client>>>>,
    next_id: Arc<AtomicU64>,
}

impl PostgresExtension {
    pub fn new() -> Self {
        Self {
            conns: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl ScriptExtension for PostgresExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("connect", "Connect to a PostgreSQL URL (e.g. postgres://user:pass@host:5432/db)"),
            ("close", "Close a PostgreSQL connection handle"),
            ("execute", "Execute a parameterized SQL statement, returning rows affected"),
            ("batch_execute", "Execute a multi-statement SQL script"),
            ("query", "Run a parameterized SELECT query returning List(Record)"),
            ("query_one", "Run a parameterized SELECT query returning the first Record"),
            ("tables", "List tables in a PostgreSQL schema (default: public)"),
            ("describe", "Inspect columns of a PostgreSQL table via information_schema"),
            ("query_to_ipc", "Stream PostgreSQL query results directly into an Arrow IPC file"),
            ("copy_from_ipc", "Bulk-load an Arrow IPC file into PostgreSQL via COPY FROM STDIN"),
        ];
        ExtensionMeta {
            name: "postgres".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Async PostgreSQL scripting with parameterized SQL and Arrow IPC COPY bridge (tokio-postgres)"
                .to_owned(),
            modules: vec!["Pg".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Pg".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        let conns = Arc::clone(&self.conns);
        let seq = Arc::clone(&self.next_id);
        reg.register("Pg", "connect", move |_ctx, args| {
            let url = arg_str(args, 0);
            let res = runtime().block_on(async move {
                let (client, connection) = tokio_postgres::connect(&url, NoTls)
                    .await
                    .map_err(|e| format!("pg connect: {e}"))?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                Ok::<_, String>(Arc::new(client))
            });
            match res {
                Ok(client) => {
                    let id = seq.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut map) = conns.lock() {
                        map.insert(id, client);
                    }
                    Ok(ScriptValue::ok(ScriptValue::U64(id)))
                }
                Err(msg) => Ok(ScriptValue::err(ScriptValue::str(msg))),
            }
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "close", move |_ctx, args| {
            let id = arg_u64(args, 0);
            if let Ok(mut map) = conns.lock() {
                map.remove(&id);
            }
            Ok(ScriptValue::ok(ScriptValue::Unit))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "execute", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_pg_params(args.get(2));
            Ok(res_to_sv(with_client(&conns, id, |client| {
                runtime().block_on(async move {
                    let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(PgParam::as_tosql).collect();
                    let n = client
                        .execute(&sql, &refs)
                        .await
                        .map_err(|e| format!("pg execute: {e}"))?;
                    Ok(ScriptValue::U64(n))
                })
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "batch_execute", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            Ok(res_to_sv(with_client(&conns, id, |client| {
                runtime().block_on(async move {
                    client
                        .batch_execute(&sql)
                        .await
                        .map_err(|e| format!("pg batch_execute: {e}"))?;
                    Ok(ScriptValue::Unit)
                })
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "query", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_pg_params(args.get(2));
            Ok(res_to_sv(with_client(&conns, id, |client| {
                runtime().block_on(async move {
                    let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(PgParam::as_tosql).collect();
                    let rows = client
                        .query(&sql, &refs)
                        .await
                        .map_err(|e| format!("pg query: {e}"))?;
                    let list = rows.iter().map(pg_row_to_sv).collect();
                    Ok(ScriptValue::list(list))
                })
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "query_one", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_pg_params(args.get(2));
            Ok(res_to_sv(with_client(&conns, id, |client| {
                runtime().block_on(async move {
                    let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(PgParam::as_tosql).collect();
                    let row = client
                        .query_one(&sql, &refs)
                        .await
                        .map_err(|e| format!("pg query_one: {e}"))?;
                    Ok(pg_row_to_sv(&row))
                })
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "tables", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let schema = {
                let raw = arg_str(args, 1);
                if raw.is_empty() {
                    "public".to_owned()
                } else {
                    raw
                }
            };
            Ok(res_to_sv(with_client(&conns, id, |client| {
                runtime().block_on(async move {
                    let rows = client
                        .query(
                            "SELECT table_name FROM information_schema.tables WHERE table_schema = $1 ORDER BY table_name",
                            &[&schema],
                        )
                        .await
                        .map_err(|e| format!("pg tables: {e}"))?;
                    let names = rows
                        .iter()
                        .map(|r| ScriptValue::str(r.get::<_, String>(0)))
                        .collect();
                    Ok(ScriptValue::list(names))
                })
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "describe", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let schema = {
                let raw = arg_str(args, 1);
                if raw.is_empty() {
                    "public".to_owned()
                } else {
                    raw
                }
            };
            let table = arg_str(args, 2);
            Ok(res_to_sv(with_client(&conns, id, |client| {
                runtime().block_on(async move {
                    let rows = client
                        .query(
                            "SELECT column_name, data_type, is_nullable FROM information_schema.columns WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
                            &[&schema, &table],
                        )
                        .await
                        .map_err(|e| format!("pg describe: {e}"))?;
                    let cols = rows
                        .iter()
                        .map(|r| {
                            record([
                                ("column_name", ScriptValue::str(r.get::<_, String>(0))),
                                ("data_type", ScriptValue::str(r.get::<_, String>(1))),
                                (
                                    "is_nullable",
                                    ScriptValue::Bool(r.get::<_, String>(2) == "YES"),
                                ),
                            ])
                        })
                        .collect();
                    Ok(ScriptValue::list(cols))
                })
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "query_to_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let params = extract_pg_params(args.get(2));
            let out_path = arg_str(args, 3);
            Ok(res_to_sv(with_client(&conns, id, |client| {
                let (schema, batch) = runtime().block_on(async move {
                    let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(PgParam::as_tosql).collect();
                    let rows = client
                        .query(&sql, &refs)
                        .await
                        .map_err(|e| format!("pg query_to_ipc: {e}"))?;
                    pg_rows_to_arrow(&rows)
                })?;
                let ipc_ref = write_batches_ipc(&out_path, &schema, &[batch])?;
                Ok(arrow_ref_to_sv(&ipc_ref))
            })))
        });

        let conns = Arc::clone(&self.conns);
        reg.register("Pg", "copy_from_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let table = arg_str(args, 1);
            let ipc_path = arg_str(args, 2);
            Ok(res_to_sv(with_client(&conns, id, |client| {
                let (schema, batches) = read_batches_ipc(&ipc_path)?;
                let inserted = runtime().block_on(copy_batches_into_pg(&client, &table, &schema, &batches))?;
                Ok(ScriptValue::U64(inserted))
            })))
        });

        Ok(())
    }
}

enum PgParam {
    Null(Option<String>),
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl PgParam {
    fn as_tosql(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Null(n) => n,
            Self::Bool(b) => b,
            Self::Int(i) => i,
            Self::Float(f) => f,
            Self::Text(s) => s,
            Self::Bytes(b) => b,
        }
    }
}

fn extract_pg_params(val: Option<&ScriptValue>) -> Vec<PgParam> {
    let Some(ScriptValue::List(items)) = val else {
        return Vec::new();
    };
    items
        .iter()
        .map(|v| match v {
            ScriptValue::Unit => PgParam::Null(None),
            ScriptValue::Bool(b) => PgParam::Bool(*b),
            ScriptValue::I64(n) => PgParam::Int(*n),
            ScriptValue::U64(n) => {
                i64::try_from(*n).map_or_else(|_| PgParam::Text(n.to_string()), PgParam::Int)
            }
            ScriptValue::F64(f) => PgParam::Float(*f),
            ScriptValue::Str(s) => PgParam::Text(s.to_string()),
            ScriptValue::Bytes(b) => PgParam::Bytes(b.to_vec()),
            ScriptValue::Tag { name, .. } if name.as_ref() == "None" => PgParam::Null(None),
            other => PgParam::Text(other.to_string()),
        })
        .collect()
}

fn with_client<T>(
    conns: &Arc<Mutex<BTreeMap<u64, Arc<Client>>>>,
    id: u64,
    f: impl FnOnce(Arc<Client>) -> Result<T, String>,
) -> Result<T, String> {
    let client = {
        let map = conns
            .lock()
            .map_err(|_| "postgres connection map poisoned".to_owned())?;
        map.get(&id)
            .cloned()
            .ok_or_else(|| format!("postgres handle `{id}` not found"))?
    };
    f(client)
}

fn pg_row_to_sv(row: &Row) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (idx, col) in row.columns().iter().enumerate() {
        let val = pg_cell_to_sv(row, idx, col.type_());
        map.insert(Arc::from(col.name()), val);
    }
    ScriptValue::record(map)
}

fn pg_cell_to_sv(row: &Row, idx: usize, ty: &Type) -> ScriptValue {
    match *ty {
        Type::BOOL => row
            .try_get::<_, Option<bool>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, ScriptValue::Bool),
        Type::INT2 => row
            .try_get::<_, Option<i16>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, |v| ScriptValue::I64(i64::from(v))),
        Type::INT4 => row
            .try_get::<_, Option<i32>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, |v| ScriptValue::I64(i64::from(v))),
        Type::INT8 => row
            .try_get::<_, Option<i64>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, ScriptValue::I64),
        Type::FLOAT4 => row
            .try_get::<_, Option<f32>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, |v| ScriptValue::F64(f64::from(v))),
        Type::FLOAT8 => row
            .try_get::<_, Option<f64>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, ScriptValue::F64),
        Type::BYTEA => row
            .try_get::<_, Option<Vec<u8>>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, |v| ScriptValue::Bytes(Arc::from(v))),
        _ => row
            .try_get::<_, Option<String>>(idx)
            .ok()
            .flatten()
            .map_or_else(ScriptValue::none, ScriptValue::str),
    }
}

fn pg_rows_to_arrow(rows: &[Row]) -> Result<(Arc<Schema>, RecordBatch), String> {
    let Some(first) = rows.first() else {
        let schema = Arc::new(Schema::empty());
        return Ok((Arc::clone(&schema), RecordBatch::new_empty(schema)));
    };
    let cols = first.columns();
    let mut fields = Vec::with_capacity(cols.len());
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(cols.len());

    for (idx, col) in cols.iter().enumerate() {
        let ty = col.type_();
        match *ty {
            Type::BOOL => {
                fields.push(Field::new(col.name(), DataType::Boolean, true));
                let vals: Vec<Option<bool>> = rows
                    .iter()
                    .map(|r| r.try_get::<_, Option<bool>>(idx).ok().flatten())
                    .collect();
                arrays.push(Arc::new(BooleanArray::from(vals)));
            }
            Type::INT2 | Type::INT4 | Type::INT8 => {
                fields.push(Field::new(col.name(), DataType::Int64, true));
                let vals: Vec<Option<i64>> = rows
                    .iter()
                    .map(|r| match *ty {
                        Type::INT2 => r
                            .try_get::<_, Option<i16>>(idx)
                            .ok()
                            .flatten()
                            .map(i64::from),
                        Type::INT4 => r
                            .try_get::<_, Option<i32>>(idx)
                            .ok()
                            .flatten()
                            .map(i64::from),
                        _ => r.try_get::<_, Option<i64>>(idx).ok().flatten(),
                    })
                    .collect();
                arrays.push(Arc::new(Int64Array::from(vals)));
            }
            Type::FLOAT4 | Type::FLOAT8 => {
                fields.push(Field::new(col.name(), DataType::Float64, true));
                let vals: Vec<Option<f64>> = rows
                    .iter()
                    .map(|r| match *ty {
                        Type::FLOAT4 => r
                            .try_get::<_, Option<f32>>(idx)
                            .ok()
                            .flatten()
                            .map(f64::from),
                        _ => r.try_get::<_, Option<f64>>(idx).ok().flatten(),
                    })
                    .collect();
                arrays.push(Arc::new(Float64Array::from(vals)));
            }
            _ => {
                fields.push(Field::new(col.name(), DataType::Utf8, true));
                let vals: Vec<Option<String>> = rows
                    .iter()
                    .map(|r| r.try_get::<_, Option<String>>(idx).ok().flatten())
                    .collect();
                arrays.push(Arc::new(StringArray::from(vals)));
            }
        }
    }

    let schema = Arc::new(Schema::new(fields));
    let batch = RecordBatch::try_new(Arc::clone(&schema), arrays)
        .map_err(|e| format!("build Arrow batch from PostgreSQL: {e}"))?;
    Ok((schema, batch))
}

async fn copy_batches_into_pg(
    client: &Client,
    table: &str,
    schema: &Arc<Schema>,
    batches: &[RecordBatch],
) -> Result<u64, String> {
    let col_list: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| format!("\"{}\"", f.name().replace('"', "\"\"")))
        .collect();
    let copy_sql = format!(
        "COPY {table} ({}) FROM STDIN (FORMAT CSV, NULL '\\N')",
        col_list.join(", ")
    );
    let sink = client
        .copy_in(&copy_sql)
        .await
        .map_err(|e| format!("pg copy_in `{table}`: {e}"))?;
    futures_util::pin_mut!(sink);

    let opts = FormatOptions::default().with_null("\\N");
    let mut total_rows = 0u64;
    for batch in batches {
        let formatters: Vec<ArrayFormatter<'_>> = (0..batch.num_columns())
            .map(|c| {
                ArrayFormatter::try_new(batch.column(c).as_ref(), &opts)
                    .map_err(|e| format!("arrow format col {c}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut chunk = String::new();
        for r in 0..batch.num_rows() {
            for (c, fmt) in formatters.iter().enumerate() {
                if c > 0 {
                    chunk.push(',');
                }
                if batch.column(c).is_null(r) {
                    chunk.push_str("\\N");
                } else {
                    let cell = fmt.value(r).to_string();
                    if cell.contains(',')
                        || cell.contains('"')
                        || cell.contains('\n')
                        || cell.contains('\r')
                    {
                        chunk.push('"');
                        chunk.push_str(&cell.replace('"', "\"\""));
                        chunk.push('"');
                    } else {
                        chunk.push_str(&cell);
                    }
                }
            }
            chunk.push('\n');
            total_rows += 1;
        }
        if !chunk.is_empty() {
            sink.send(bytes::Bytes::from(chunk))
                .await
                .map_err(|e| format!("pg copy chunk: {e}"))?;
        }
    }
    sink.close().await.map_err(|e| format!("pg copy finish: {e}"))?;
    Ok(total_rows)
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
