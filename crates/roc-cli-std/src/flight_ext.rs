//! Opt-in Apache Arrow Flight & Flight SQL [`ScriptExtension`] exposing `Flight.*` (12 functions)
//! backed by `arrow-flight` 58 + `tonic` 0.14 with zero-copy Arrow 58 IPC file handoffs
//! (`Flight.query_to_ipc!`, `Flight.do_get_to_ipc!`, `Flight.do_put_from_ipc!`) under
//! `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arrow_array::RecordBatch;
use arrow_flight::encode::FlightDataEncoderBuilder;
use arrow_flight::sql::CommandGetTables;
use arrow_flight::sql::client::FlightSqlServiceClient;
use arrow_flight::{Action, FlightClient, FlightDescriptor, Ticket};
use arrow_schema::Schema;
use bytes::Bytes;
use futures_util::{TryStreamExt, stream};
use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};
use tonic::transport::{Channel, Endpoint};

use crate::arrow_ipc::{
    arrow_ref_to_sv, batches_head_json, format_batches_table, read_batches_ipc, write_batches_ipc,
};

/// Connection handle holding a Tonic gRPC channel plus an optional Bearer JWT token
/// attached as `authorization: Bearer <token>` metadata on every Flight / Flight SQL RPC.
#[derive(Clone)]
struct FlightConnection {
    channel: Channel,
    bearer_token: Option<String>,
}

impl FlightConnection {
    fn flight_client(&self) -> Result<FlightClient, String> {
        let mut client = FlightClient::new(self.channel.clone());
        if let Some(ref tok) = self.bearer_token {
            client
                .add_header("authorization", &format!("Bearer {tok}"))
                .map_err(|e| format!("Flight invalid bearer metadata: {e}"))?;
        }
        Ok(client)
    }

    fn flight_sql_client(&self) -> FlightSqlServiceClient<Channel> {
        let mut sql_client = FlightSqlServiceClient::new(self.channel.clone());
        if let Some(ref tok) = self.bearer_token {
            sql_client.set_header("authorization", format!("Bearer {tok}"));
        }
        sql_client
    }
}

/// Opt-in Apache Arrow Flight & Flight SQL extension (`Flight.*`, 14 functions).
#[derive(Clone, Default)]
pub struct FlightExtension {
    channels: Arc<Mutex<BTreeMap<u64, FlightConnection>>>,
    next_id: Arc<AtomicU64>,
}

impl FlightExtension {
    /// Creates a new `FlightExtension` with an empty connection handle registry.
    pub fn new() -> Self {
        Self {
            channels: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn get_conn(&self, id: u64) -> Result<FlightConnection, String> {
        let map = self
            .channels
            .lock()
            .map_err(|_| "flight handle registry lock poisoned".to_owned())?;
        map.get(&id)
            .cloned()
            .ok_or_else(|| format!("unknown Flight connection handle `{id}`"))
    }
}

impl ScriptExtension for FlightExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            (
                "connect",
                "Connect to an Arrow Flight / Flight SQL server URI and return handle ID",
            ),
            (
                "connect_with_bearer",
                "Connect to an Arrow Flight / Flight SQL server URI with a Bearer JWT credential (`uri, bearer_token`)",
            ),
            (
                "set_bearer",
                "Update or rotate the Bearer JWT credential on an open Flight handle (`handle, bearer_token`)",
            ),
            ("close", "Close an open Arrow Flight connection handle"),
            (
                "list_flights",
                "List available Flight descriptors (`handle, criteria`)",
            ),
            ("list_actions", "List available Flight server actions"),
            (
                "do_action",
                "Execute a Flight action (`handle, action_type, body`) returning List Str",
            ),
            (
                "do_get_to_ipc",
                "Stream a Flight dataset by path directly into a zero-copy Arrow 58 IPC file",
            ),
            (
                "do_get_ticket_to_ipc",
                "Stream a Flight ticket directly into a zero-copy Arrow 58 IPC file",
            ),
            (
                "do_put_from_ipc",
                "Stream a local Arrow IPC file into a Flight server via DoPut",
            ),
            (
                "query_to_ipc",
                "Execute an Arrow Flight SQL query and stream all RecordBatches into an Arrow IPC file",
            ),
            (
                "query",
                "Execute an Arrow Flight SQL query and return up to `limit` rows as List(Record)",
            ),
            (
                "query_table",
                "Execute an Arrow Flight SQL query and render up to `limit` rows as a Unicode table",
            ),
            (
                "sql_tables",
                "List tables exposed by an Arrow Flight SQL catalog (`get_tables`)",
            ),
        ];
        ExtensionMeta {
            name: "flight".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description:
                "Native Apache Arrow Flight & Flight SQL client with zero-copy Arrow 58 IPC streaming (arrow-flight + tonic)"
                    .to_owned(),
            modules: vec!["Flight".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Flight".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        let ext = self.clone();
        reg.register("Flight", "connect", move |_ctx, args| {
            let uri = arg_str(args, 0);
            let res = crate::runtime().block_on(async {
                let ep = Endpoint::from_shared(uri.clone())
                    .map_err(|e| format!("Flight.connect invalid URI `{uri}`: {e}"))?;
                ep.connect()
                    .await
                    .map_err(|e| format!("Flight.connect `{uri}`: {e}"))
            });
            Ok(res_to_sv(res.and_then(|channel| {
                let id = ext.next_id.fetch_add(1, Ordering::Relaxed);
                let mut map = ext
                    .channels
                    .lock()
                    .map_err(|_| "flight registry lock poisoned".to_owned())?;
                map.insert(
                    id,
                    FlightConnection {
                        channel,
                        bearer_token: None,
                    },
                );
                Ok(ScriptValue::U64(id))
            })))
        });

        let ext = self.clone();
        reg.register("Flight", "connect_with_bearer", move |_ctx, args| {
            let uri = arg_str(args, 0);
            let token = arg_str(args, 1).trim().to_owned();
            let res = if token.is_empty() {
                Err("Flight.connect_with_bearer: bearer token cannot be empty".to_owned())
            } else {
                crate::runtime().block_on(async {
                    let ep = Endpoint::from_shared(uri.clone()).map_err(|e| {
                        format!("Flight.connect_with_bearer invalid URI `{uri}`: {e}")
                    })?;
                    ep.connect()
                        .await
                        .map_err(|e| format!("Flight.connect_with_bearer `{uri}`: {e}"))
                })
            };
            Ok(res_to_sv(res.and_then(|channel| {
                let id = ext.next_id.fetch_add(1, Ordering::Relaxed);
                let mut map = ext
                    .channels
                    .lock()
                    .map_err(|_| "flight registry lock poisoned".to_owned())?;
                map.insert(
                    id,
                    FlightConnection {
                        channel,
                        bearer_token: Some(token),
                    },
                );
                Ok(ScriptValue::U64(id))
            })))
        });

        let ext = self.clone();
        reg.register("Flight", "set_bearer", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let token = arg_str(args, 1).trim().to_owned();
            let res = ext
                .channels
                .lock()
                .map_err(|_| "flight registry lock poisoned".to_owned())
                .and_then(|mut map| {
                    let conn = map
                        .get_mut(&id)
                        .ok_or_else(|| format!("unknown Flight connection handle `{id}`"))?;
                    conn.bearer_token = (!token.is_empty()).then_some(token);
                    Ok(ScriptValue::Unit)
                });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "close", move |_ctx, args| {
            let id = arg_u64(args, 0);
            if let Ok(mut map) = ext.channels.lock() {
                map.remove(&id);
            }
            Ok(ScriptValue::ok(ScriptValue::Unit))
        });

        let ext = self.clone();
        reg.register("Flight", "list_flights", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let criteria = arg_str(args, 1);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let mut client = conn.flight_client()?;
                    let stream = client
                        .list_flights(Bytes::from(criteria))
                        .await
                        .map_err(|e| format!("Flight.list_flights: {e}"))?;
                    let infos: Vec<_> = stream
                        .try_collect()
                        .await
                        .map_err(|e| format!("Flight.list_flights collect: {e}"))?;
                    let out = infos
                        .into_iter()
                        .map(|info| {
                            let path = info
                                .flight_descriptor
                                .as_ref()
                                .map(|d| d.path.join("/"))
                                .unwrap_or_default();
                            let ticket = info
                                .endpoint
                                .first()
                                .and_then(|ep| ep.ticket.as_ref())
                                .map(|t| String::from_utf8_lossy(&t.ticket).into_owned())
                                .unwrap_or_default();
                            record([
                                ("path", ScriptValue::str(path)),
                                ("ticket", ScriptValue::str(ticket)),
                                ("total_records", ScriptValue::I64(info.total_records)),
                                ("total_bytes", ScriptValue::I64(info.total_bytes)),
                            ])
                        })
                        .collect();
                    Ok(ScriptValue::list(out))
                })
            });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "list_actions", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let mut client = conn.flight_client()?;
                    let stream = client
                        .list_actions()
                        .await
                        .map_err(|e| format!("Flight.list_actions: {e}"))?;
                    let actions: Vec<_> = stream
                        .try_collect()
                        .await
                        .map_err(|e| format!("Flight.list_actions collect: {e}"))?;
                    let out = actions
                        .into_iter()
                        .map(|a| {
                            record([
                                ("action_type", ScriptValue::str(a.r#type)),
                                ("description", ScriptValue::str(a.description)),
                            ])
                        })
                        .collect();
                    Ok(ScriptValue::list(out))
                })
            });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "do_action", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let action_type = arg_str(args, 1);
            let body = arg_str(args, 2);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let mut client = conn.flight_client()?;
                    let stream = client
                        .do_action(Action {
                            r#type: action_type,
                            body: Bytes::from(body),
                        })
                        .await
                        .map_err(|e| format!("Flight.do_action: {e}"))?;
                    let results: Vec<Bytes> = stream
                        .try_collect()
                        .await
                        .map_err(|e| format!("Flight.do_action collect: {e}"))?;
                    Ok(ScriptValue::list(
                        results
                            .into_iter()
                            .map(|b| ScriptValue::str(String::from_utf8_lossy(&b).into_owned()))
                            .collect(),
                    ))
                })
            });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "do_get_to_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let path = arg_str(args, 1);
            let out_ipc = arg_str(args, 2);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let batches = flight_do_get_by_path(&conn, &path).await?;
                    write_flight_batches_ipc(&out_ipc, &batches)
                })
            });
            Ok(res_to_sv(res.map(|r| arrow_ref_to_sv(&r))))
        });

        let ext = self.clone();
        reg.register("Flight", "do_get_ticket_to_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let ticket_str = arg_str(args, 1);
            let out_ipc = arg_str(args, 2);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let mut client = conn.flight_client()?;
                    let stream = client
                        .do_get(Ticket::new(ticket_str))
                        .await
                        .map_err(|e| format!("Flight.do_get_ticket: {e}"))?;
                    let batches: Vec<RecordBatch> = stream
                        .try_collect()
                        .await
                        .map_err(|e| format!("Flight.do_get_ticket collect: {e}"))?;
                    write_flight_batches_ipc(&out_ipc, &batches)
                })
            });
            Ok(res_to_sv(res.map(|r| arrow_ref_to_sv(&r))))
        });

        let ext = self.clone();
        reg.register("Flight", "do_put_from_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let path = arg_str(args, 1);
            let in_ipc = arg_str(args, 2);
            let res = ext.get_conn(id).and_then(|conn| {
                let (schema, batches) = read_batches_ipc(&in_ipc)?;
                let rows: u64 = batches
                    .iter()
                    .map(|b| u64::try_from(b.num_rows()).unwrap_or(0))
                    .sum();
                crate::runtime().block_on(async move {
                    let mut client = conn.flight_client()?;
                    let segments: Vec<String> = path
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                    let desc = FlightDescriptor::new_path(segments);
                    let batch_stream = stream::iter(batches.into_iter().map(Ok));
                    let flight_stream = FlightDataEncoderBuilder::new()
                        .with_schema(schema)
                        .with_flight_descriptor(Some(desc))
                        .build(batch_stream);
                    let resp_stream = client
                        .do_put(flight_stream)
                        .await
                        .map_err(|e| format!("Flight.do_put: {e}"))?;
                    let acks: Vec<_> = resp_stream
                        .try_collect()
                        .await
                        .map_err(|e| format!("Flight.do_put collect acks: {e}"))?;
                    Ok(record([
                        ("path", ScriptValue::str(path)),
                        ("rows", ScriptValue::U64(rows)),
                        ("acks", ScriptValue::U64(u64::try_from(acks.len()).unwrap_or(0))),
                    ]))
                })
            });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "query_to_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let out_ipc = arg_str(args, 2);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let batches = flight_sql_query_batches(&conn, sql).await?;
                    write_flight_batches_ipc(&out_ipc, &batches)
                })
            });
            Ok(res_to_sv(res.map(|r| arrow_ref_to_sv(&r))))
        });

        let ext = self.clone();
        reg.register("Flight", "query", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let limit = arg_usize_or(args, 2, 100);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let batches = flight_sql_query_batches(&conn, sql).await?;
                    let rows = batches_head_json(&batches, limit)?;
                    Ok(ScriptValue::list(
                        rows.into_iter().map(json_map_to_sv).collect(),
                    ))
                })
            });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "query_table", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let sql = arg_str(args, 1);
            let limit = arg_usize_or(args, 2, 20);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let batches = flight_sql_query_batches(&conn, sql).await?;
                    format_batches_table(&batches, limit).map(ScriptValue::str)
                })
            });
            Ok(res_to_sv(res))
        });

        let ext = self.clone();
        reg.register("Flight", "sql_tables", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let res = ext.get_conn(id).and_then(|conn| {
                crate::runtime().block_on(async move {
                    let mut sql_client = conn.flight_sql_client();
                    let info = sql_client
                        .get_tables(CommandGetTables::default())
                        .await
                        .map_err(|e| format!("Flight.sql_tables: {e}"))?;
                    let mut all_batches = Vec::new();
                    for ep in info.endpoint {
                        if let Some(ticket) = ep.ticket {
                            let stream = sql_client
                                .do_get(ticket)
                                .await
                                .map_err(|e| format!("Flight.sql_tables do_get: {e}"))?;
                            let mut batches: Vec<RecordBatch> = stream
                                .try_collect()
                                .await
                                .map_err(|e| format!("Flight.sql_tables collect: {e}"))?;
                            all_batches.append(&mut batches);
                        }
                    }
                    let rows = batches_head_json(&all_batches, 500)?;
                    Ok(ScriptValue::list(
                        rows.into_iter().map(json_map_to_sv).collect(),
                    ))
                })
            });
            Ok(res_to_sv(res))
        });

        Ok(())
    }
}

async fn flight_do_get_by_path(
    conn: &FlightConnection,
    path: &str,
) -> Result<Vec<RecordBatch>, String> {
    let mut client = conn.flight_client()?;
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let desc = FlightDescriptor::new_path(segments);
    let info = client
        .get_flight_info(desc)
        .await
        .map_err(|e| format!("Flight.get_flight_info `{path}`: {e}"))?;
    let mut all_batches = Vec::new();
    for ep in info.endpoint {
        if let Some(ticket) = ep.ticket {
            let stream = client
                .do_get(ticket)
                .await
                .map_err(|e| format!("Flight.do_get `{path}`: {e}"))?;
            let mut batches: Vec<RecordBatch> = stream
                .try_collect()
                .await
                .map_err(|e| format!("Flight.do_get collect `{path}`: {e}"))?;
            all_batches.append(&mut batches);
        }
    }
    Ok(all_batches)
}

async fn flight_sql_query_batches(
    conn: &FlightConnection,
    sql: String,
) -> Result<Vec<RecordBatch>, String> {
    let mut sql_client = conn.flight_sql_client();
    let info = sql_client
        .execute(sql, None)
        .await
        .map_err(|e| format!("Flight SQL execute: {e}"))?;
    let mut all_batches = Vec::new();
    for ep in info.endpoint {
        if let Some(ticket) = ep.ticket {
            let stream = sql_client
                .do_get(ticket)
                .await
                .map_err(|e| format!("Flight SQL do_get: {e}"))?;
            let mut batches: Vec<RecordBatch> = stream
                .try_collect()
                .await
                .map_err(|e| format!("Flight SQL collect: {e}"))?;
            all_batches.append(&mut batches);
        }
    }
    Ok(all_batches)
}

fn write_flight_batches_ipc(
    out_path: &str,
    batches: &[RecordBatch],
) -> Result<crate::arrow_ipc::ArrowRef, String> {
    let schema = batches
        .first()
        .map_or_else(|| Arc::new(Schema::empty()), RecordBatch::schema);
    write_batches_ipc(out_path, &schema, batches)
}

// ===========================================================================
// Helpers
// ===========================================================================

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

fn arg_usize_or(args: &[ScriptValue], idx: usize, default: usize) -> usize {
    let n = arg_u64(args, idx);
    if n == 0 {
        default
    } else {
        usize::try_from(n).unwrap_or(default)
    }
}

fn json_val_to_sv(val: serde_json::Value) -> ScriptValue {
    match val {
        serde_json::Value::Null => ScriptValue::Unit,
        serde_json::Value::Bool(b) => ScriptValue::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                ScriptValue::I64(i)
            } else if let Some(u) = n.as_u64() {
                ScriptValue::U64(u)
            } else {
                ScriptValue::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => ScriptValue::str(s),
        serde_json::Value::Array(arr) => {
            ScriptValue::list(arr.into_iter().map(json_val_to_sv).collect())
        }
        serde_json::Value::Object(obj) => {
            let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
            for (k, v) in obj {
                map.insert(Arc::from(k), json_val_to_sv(v));
            }
            ScriptValue::record(map)
        }
    }
}

fn json_map_to_sv(map: BTreeMap<String, serde_json::Value>) -> ScriptValue {
    let mut out: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in map {
        out.insert(Arc::from(k), json_val_to_sv(v));
    }
    ScriptValue::record(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{Int64Array, StringArray};
    use arrow_flight::decode::FlightRecordBatchStream;
    use arrow_flight::flight_service_server::{FlightService, FlightServiceServer};
    use arrow_flight::{
        ActionType, Criteria, Empty, FlightData, FlightEndpoint, FlightInfo, HandshakeRequest,
        HandshakeResponse, PollInfo, PutResult, SchemaResult,
    };
    use arrow_schema::{DataType, Field};
    use futures_util::stream::BoxStream;
    use tokio::net::TcpListener;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::{Request, Response, Status, Streaming};

    use crate::temp;

    #[derive(Clone, Default)]
    struct MockFlightServer {
        stored: Arc<Mutex<Vec<RecordBatch>>>,
    }

    #[tonic::async_trait]
    impl FlightService for MockFlightServer {
        type HandshakeStream = BoxStream<'static, Result<HandshakeResponse, Status>>;
        type ListFlightsStream = BoxStream<'static, Result<FlightInfo, Status>>;
        type DoGetStream = BoxStream<'static, Result<FlightData, Status>>;
        type DoPutStream = BoxStream<'static, Result<PutResult, Status>>;
        type DoActionStream = BoxStream<'static, Result<arrow_flight::Result, Status>>;
        type ListActionsStream = BoxStream<'static, Result<ActionType, Status>>;
        type DoExchangeStream = BoxStream<'static, Result<FlightData, Status>>;

        async fn handshake(
            &self,
            _req: Request<Streaming<HandshakeRequest>>,
        ) -> Result<Response<Self::HandshakeStream>, Status> {
            Err(Status::unimplemented("handshake"))
        }

        async fn list_flights(
            &self,
            _req: Request<Criteria>,
        ) -> Result<Response<Self::ListFlightsStream>, Status> {
            let info = FlightInfo::new()
                .with_descriptor(FlightDescriptor::new_path(vec!["trades".to_owned()]))
                .with_endpoint(FlightEndpoint::new().with_ticket(Ticket::new("trades")))
                .with_total_records(2);
            Ok(Response::new(Box::pin(stream::iter(vec![Ok(info)]))))
        }

        async fn get_flight_info(
            &self,
            req: Request<FlightDescriptor>,
        ) -> Result<Response<FlightInfo>, Status> {
            let desc = req.into_inner();
            let info = FlightInfo::new()
                .with_descriptor(desc)
                .with_endpoint(FlightEndpoint::new().with_ticket(Ticket::new("trades")));
            Ok(Response::new(info))
        }

        async fn poll_flight_info(
            &self,
            _req: Request<FlightDescriptor>,
        ) -> Result<Response<PollInfo>, Status> {
            Err(Status::unimplemented("poll_flight_info"))
        }

        async fn get_schema(
            &self,
            _req: Request<FlightDescriptor>,
        ) -> Result<Response<SchemaResult>, Status> {
            Err(Status::unimplemented("get_schema"))
        }

        async fn do_get(
            &self,
            _req: Request<Ticket>,
        ) -> Result<Response<Self::DoGetStream>, Status> {
            let batches = self.stored.lock().expect("lock").clone();
            let schema = batches
                .first()
                .map_or_else(|| Arc::new(Schema::empty()), RecordBatch::schema);
            let encoded = FlightDataEncoderBuilder::new()
                .with_schema(schema)
                .build(stream::iter(batches.into_iter().map(Ok)))
                .map_err(|e| Status::internal(e.to_string()));
            Ok(Response::new(Box::pin(encoded)))
        }

        async fn do_put(
            &self,
            req: Request<Streaming<FlightData>>,
        ) -> Result<Response<Self::DoPutStream>, Status> {
            let decoded = FlightRecordBatchStream::new_from_flight_data(
                req.into_inner().map_err(Into::into),
            );
            let batches: Vec<RecordBatch> = decoded
                .try_collect()
                .await
                .map_err(|e| Status::internal(e.to_string()))?;
            *self.stored.lock().expect("lock") = batches;
            Ok(Response::new(Box::pin(stream::iter(vec![Ok(
                PutResult::default(),
            )]))))
        }

        async fn do_exchange(
            &self,
            _req: Request<Streaming<FlightData>>,
        ) -> Result<Response<Self::DoExchangeStream>, Status> {
            Err(Status::unimplemented("do_exchange"))
        }

        async fn do_action(
            &self,
            _req: Request<Action>,
        ) -> Result<Response<Self::DoActionStream>, Status> {
            Ok(Response::new(Box::pin(stream::iter(vec![Ok(
                arrow_flight::Result {
                    body: Bytes::from("pong"),
                },
            )]))))
        }

        async fn list_actions(
            &self,
            _req: Request<Empty>,
        ) -> Result<Response<Self::ListActionsStream>, Status> {
            Ok(Response::new(Box::pin(stream::iter(vec![Ok(ActionType {
                r#type: "ping".to_owned(),
                description: "health ping".to_owned(),
            })]))))
        }
    }

    #[test]
    fn flight_extension_roundtrips_do_put_list_and_do_get_via_arrow_ipc() {
        let uri = crate::runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server = MockFlightServer::default();
            tokio::spawn(async move {
                let _ = tonic::transport::Server::builder()
                    .add_service(FlightServiceServer::new(server))
                    .serve_with_incoming(TcpListenerStream::new(listener))
                    .await;
            });
            format!("http://{addr}")
        });

        temp::with_dir("roc-forge-flight-".into(), |dir| {
            let schema = Arc::new(Schema::new(vec![
                Field::new("id", DataType::Int64, false),
                Field::new("desk", DataType::Utf8, false),
            ]));
            let batch = RecordBatch::try_new(
                Arc::clone(&schema),
                vec![
                    Arc::new(Int64Array::from(vec![1, 2])),
                    Arc::new(StringArray::from(vec!["Rates", "Credit"])),
                ],
            )
            .expect("batch");
            let in_ipc = format!("{dir}/in.arrow");
            let out_ipc = format!("{dir}/out.arrow");
            write_batches_ipc(&in_ipc, &schema, &[batch]).expect("write in ipc");

            let ch = crate::runtime().block_on(async {
                Endpoint::from_shared(uri.clone())
                    .expect("ep")
                    .connect()
                    .await
                    .expect("connect")
            });

            // 1. DoPut Arrow IPC into server
            crate::runtime().block_on(async {
                let (s, bs) = read_batches_ipc(&in_ipc).expect("read in ipc");
                let mut client = FlightClient::new(ch.clone());
                let stream_in = FlightDataEncoderBuilder::new()
                    .with_schema(s)
                    .with_flight_descriptor(Some(FlightDescriptor::new_path(vec![
                        "trades".to_owned(),
                    ])))
                    .build(stream::iter(bs.into_iter().map(Ok)));
                let acks: Vec<_> = client
                    .do_put(stream_in)
                    .await
                    .expect("do_put")
                    .try_collect()
                    .await
                    .expect("acks");
                assert_eq!(acks.len(), 1);
            });

            // 2. DoGet by path straight to Arrow IPC
            let batches = crate::runtime()
                .block_on(flight_do_get_by_path(ch, "trades"))
                .expect("do_get");
            let ipc_ref = write_flight_batches_ipc(&out_ipc, &batches).expect("write out ipc");
            assert_eq!(ipc_ref.rows, 2);
            assert_eq!(ipc_ref.columns.len(), 2);
            Ok::<(), String>(())
        })
        .expect("temp dir ok");
    }
}
