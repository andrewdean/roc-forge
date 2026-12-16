//! Opt-in pure-Rust Kafka [`ScriptExtension`] exposing `Kafka.*` (10 functions) backed by
//! `rskafka` + Arrow 58 IPC streaming (`Kafka.consume_to_ipc!`, `Kafka.produce_from_ipc!`)
//! under `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arrow_array::{ArrayRef, Int32Array, Int64Array, RecordBatch, StringArray};
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_schema::{DataType, Field, Schema};
use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};
use rskafka::client::partition::{Compression, OffsetAt, UnknownTopicHandling};
use rskafka::client::{Client, ClientBuilder};
use rskafka::record::Record;

use crate::arrow_ipc::{arrow_ref_to_sv, read_batches_ipc, write_batches_ipc};
use crate::runtime;

/// Opt-in pure-Rust Kafka extension (`Kafka.*`, 10 functions) powered by `rskafka` + Arrow IPC.
#[derive(Clone, Default)]
pub struct KafkaExtension {
    clients: Arc<Mutex<BTreeMap<u64, Arc<Client>>>>,
    next_id: Arc<AtomicU64>,
}

impl KafkaExtension {
    pub fn new() -> Self {
        Self {
            clients: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl ScriptExtension for KafkaExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("connect", "Connect to Kafka bootstrap brokers (comma-separated, e.g. 127.0.0.1:9092)"),
            ("close", "Close a Kafka client handle"),
            ("list_topics", "List Kafka topics and their partition counts"),
            ("create_topic", "Create a Kafka topic (name, partitions, replication_factor)"),
            ("delete_topic", "Delete a Kafka topic"),
            ("partition_offsets", "Query earliest and latest offsets for a topic partition"),
            ("produce", "Produce a single record (topic, partition, key, value) returning offset"),
            ("produce_batch", "Produce a batch of `{ key, value }` records returning List(offset)"),
            ("consume", "Fetch records from (topic, partition, start_offset, max_bytes)"),
            ("consume_to_ipc", "Fetch Kafka records and write directly to an Arrow IPC file"),
            ("produce_from_ipc", "Read an Arrow IPC file and batch-produce records to a Kafka topic"),
        ];
        ExtensionMeta {
            name: "kafka".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Pure-Rust Apache Kafka / Redpanda scripting with Arrow IPC streaming (rskafka)"
                .to_owned(),
            modules: vec!["Kafka".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Kafka".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        let clients = Arc::clone(&self.clients);
        let seq = Arc::clone(&self.next_id);
        reg.register("Kafka", "connect", move |_ctx, args| {
            let raw = arg_str(args, 0);
            let brokers: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            let brokers = if brokers.is_empty() {
                vec!["127.0.0.1:9092".to_owned()]
            } else {
                brokers
            };
            let res = runtime().block_on(async move {
                ClientBuilder::new(brokers)
                    .build()
                    .await
                    .map(Arc::new)
                    .map_err(|e| format!("kafka connect: {e}"))
            });
            match res {
                Ok(client) => {
                    let id = seq.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut map) = clients.lock() {
                        map.insert(id, client);
                    }
                    Ok(ScriptValue::ok(ScriptValue::U64(id)))
                }
                Err(msg) => Ok(ScriptValue::err(ScriptValue::str(msg))),
            }
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "close", move |_ctx, args| {
            let id = arg_u64(args, 0);
            if let Ok(mut map) = clients.lock() {
                map.remove(&id);
            }
            Ok(ScriptValue::ok(ScriptValue::Unit))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "list_topics", move |_ctx, args| {
            let id = arg_u64(args, 0);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let topics = client
                        .list_topics()
                        .await
                        .map_err(|e| format!("kafka list_topics: {e}"))?;
                    let items = topics
                        .into_iter()
                        .map(|t| {
                            record([
                                ("name", ScriptValue::str(t.name)),
                                (
                                    "partitions",
                                    ScriptValue::U64(t.partitions.len() as u64),
                                ),
                            ])
                        })
                        .collect();
                    Ok(ScriptValue::list(items))
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "create_topic", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partitions = i32::try_from(arg_i64(args, 2).max(1)).unwrap_or(1);
            let replication = i16::try_from(arg_i64(args, 3).max(1)).unwrap_or(1);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let ctrl = client
                        .controller_client()
                        .map_err(|e| format!("kafka controller: {e}"))?;
                    ctrl.create_topic(topic, partitions, replication, 5_000)
                        .await
                        .map_err(|e| format!("kafka create_topic: {e}"))?;
                    Ok(ScriptValue::Unit)
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "delete_topic", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let ctrl = client
                        .controller_client()
                        .map_err(|e| format!("kafka controller: {e}"))?;
                    ctrl.delete_topic(topic, 5_000)
                        .await
                        .map_err(|e| format!("kafka delete_topic: {e}"))?;
                    Ok(ScriptValue::Unit)
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "partition_offsets", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partition = i32::try_from(arg_i64(args, 2).max(0)).unwrap_or(0);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let pclient = client
                        .partition_client(&topic, partition, UnknownTopicHandling::Error)
                        .await
                        .map_err(|e| format!("kafka partition `{topic}[{partition}]`: {e}"))?;
                    let earliest = pclient
                        .get_offset(OffsetAt::Earliest)
                        .await
                        .map_err(|e| format!("kafka earliest offset: {e}"))?;
                    let latest = pclient
                        .get_offset(OffsetAt::Latest)
                        .await
                        .map_err(|e| format!("kafka latest offset: {e}"))?;
                    Ok(record([
                        ("earliest", ScriptValue::I64(earliest)),
                        ("latest", ScriptValue::I64(latest)),
                    ]))
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "produce", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partition = i32::try_from(arg_i64(args, 2).max(0)).unwrap_or(0);
            let key = arg_str(args, 3);
            let value = arg_str(args, 4);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let pclient = client
                        .partition_client(&topic, partition, UnknownTopicHandling::Retry)
                        .await
                        .map_err(|e| format!("kafka partition `{topic}[{partition}]`: {e}"))?;
                    let rec = Record {
                        key: (!key.is_empty()).then(|| key.into_bytes()),
                        value: Some(value.into_bytes()),
                        headers: BTreeMap::new(),
                        timestamp: rskafka::chrono::Utc::now(),
                    };
                    let offsets = pclient
                        .produce(vec![rec], Compression::NoCompression)
                        .await
                        .map_err(|e| format!("kafka produce: {e}"))?;
                    Ok(ScriptValue::I64(offsets.first().copied().unwrap_or(0)))
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "produce_batch", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partition = i32::try_from(arg_i64(args, 2).max(0)).unwrap_or(0);
            let records = extract_kafka_records(args.get(3));
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let pclient = client
                        .partition_client(&topic, partition, UnknownTopicHandling::Retry)
                        .await
                        .map_err(|e| format!("kafka partition `{topic}[{partition}]`: {e}"))?;
                    let offsets = pclient
                        .produce(records, Compression::NoCompression)
                        .await
                        .map_err(|e| format!("kafka produce_batch: {e}"))?;
                    Ok(ScriptValue::list(
                        offsets.into_iter().map(ScriptValue::I64).collect(),
                    ))
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "consume", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partition = i32::try_from(arg_i64(args, 2).max(0)).unwrap_or(0);
            let start_offset = arg_i64(args, 3).max(0);
            let max_bytes = i32::try_from(arg_i64(args, 4)).unwrap_or(1_048_576).max(1024);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                runtime().block_on(async move {
                    let pclient = client
                        .partition_client(&topic, partition, UnknownTopicHandling::Error)
                        .await
                        .map_err(|e| format!("kafka partition `{topic}[{partition}]`: {e}"))?;
                    let (records, _high_watermark) = pclient
                        .fetch_records(start_offset, 1..max_bytes, 2_000)
                        .await
                        .map_err(|e| format!("kafka consume: {e}"))?;
                    let items = records
                        .into_iter()
                        .map(|r| {
                            let key = r
                                .record
                                .key
                                .map(|b| String::from_utf8_lossy(&b).into_owned())
                                .unwrap_or_default();
                            let value = r
                                .record
                                .value
                                .map(|b| String::from_utf8_lossy(&b).into_owned())
                                .unwrap_or_default();
                            record([
                                ("offset", ScriptValue::I64(r.offset)),
                                ("timestamp_ms", ScriptValue::I64(r.record.timestamp.timestamp_millis())),
                                ("key", ScriptValue::str(key)),
                                ("value", ScriptValue::str(value)),
                            ])
                        })
                        .collect();
                    Ok(ScriptValue::list(items))
                })
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "consume_to_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partition = i32::try_from(arg_i64(args, 2).max(0)).unwrap_or(0);
            let start_offset = arg_i64(args, 3).max(0);
            let max_bytes = i32::try_from(arg_i64(args, 4)).unwrap_or(4_194_304).max(1024);
            let out_path = arg_str(args, 5);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                let (schema, batch) = runtime().block_on(async move {
                    let pclient = client
                        .partition_client(&topic, partition, UnknownTopicHandling::Error)
                        .await
                        .map_err(|e| format!("kafka partition `{topic}[{partition}]`: {e}"))?;
                    let (records, _hwm) = pclient
                        .fetch_records(start_offset, 1..max_bytes, 2_000)
                        .await
                        .map_err(|e| format!("kafka consume_to_ipc: {e}"))?;
                    kafka_records_to_arrow(partition, &records)
                })?;
                let ipc_ref = write_batches_ipc(&out_path, &schema, &[batch])?;
                Ok(arrow_ref_to_sv(&ipc_ref))
            })))
        });

        let clients = Arc::clone(&self.clients);
        reg.register("Kafka", "produce_from_ipc", move |_ctx, args| {
            let id = arg_u64(args, 0);
            let topic = arg_str(args, 1);
            let partition = i32::try_from(arg_i64(args, 2).max(0)).unwrap_or(0);
            let ipc_path = arg_str(args, 3);
            let key_col = arg_str(args, 4);
            Ok(res_to_sv(with_client(&clients, id, |client| {
                let (_schema, batches) = read_batches_ipc(&ipc_path)?;
                let records = arrow_batches_to_kafka_records(&batches, &key_col)?;
                let count = records.len() as u64;
                runtime().block_on(async move {
                    let pclient = client
                        .partition_client(&topic, partition, UnknownTopicHandling::Retry)
                        .await
                        .map_err(|e| format!("kafka partition `{topic}[{partition}]`: {e}"))?;
                    for chunk in records.chunks(500) {
                        let _ = pclient
                            .produce(chunk.to_vec(), Compression::NoCompression)
                            .await
                            .map_err(|e| format!("kafka produce_from_ipc: {e}"))?;
                    }
                    Ok(ScriptValue::U64(count))
                })
            })))
        });

        Ok(())
    }
}

fn with_client<T>(
    clients: &Arc<Mutex<BTreeMap<u64, Arc<Client>>>>,
    id: u64,
    f: impl FnOnce(Arc<Client>) -> Result<T, String>,
) -> Result<T, String> {
    let client = {
        let map = clients
            .lock()
            .map_err(|_| "kafka client map poisoned".to_owned())?;
        map.get(&id)
            .cloned()
            .ok_or_else(|| format!("kafka handle `{id}` not found"))?
    };
    f(client)
}

fn extract_kafka_records(val: Option<&ScriptValue>) -> Vec<Record> {
    let Some(ScriptValue::List(items)) = val else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| match item {
            ScriptValue::Record(map) => {
                let key = map
                    .get("key")
                    .map(sv_str)
                    .filter(|s| !s.is_empty())
                    .map(String::into_bytes);
                let value = map.get("value").map(|v| sv_str(v).into_bytes());
                Record {
                    key,
                    value,
                    headers: BTreeMap::new(),
                    timestamp: rskafka::chrono::Utc::now(),
                }
            }
            other => Record {
                key: None,
                value: Some(sv_str(other).into_bytes()),
                headers: BTreeMap::new(),
                timestamp: rskafka::chrono::Utc::now(),
            },
        })
        .collect()
}

fn kafka_records_to_arrow(
    partition: i32,
    records: &[rskafka::record::RecordAndOffset],
) -> Result<(Arc<Schema>, RecordBatch), String> {
    let schema = Arc::new(Schema::new(vec![
        Field::new("partition", DataType::Int32, false),
        Field::new("offset", DataType::Int64, false),
        Field::new("timestamp_ms", DataType::Int64, false),
        Field::new("key", DataType::Utf8, true),
        Field::new("value", DataType::Utf8, true),
    ]));
    let parts: Vec<i32> = vec![partition; records.len()];
    let offsets: Vec<i64> = records.iter().map(|r| r.offset).collect();
    let ts: Vec<i64> = records
        .iter()
        .map(|r| r.record.timestamp.timestamp_millis())
        .collect();
    let keys: Vec<Option<String>> = records
        .iter()
        .map(|r| {
            r.record
                .key
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
        })
        .collect();
    let vals: Vec<Option<String>> = records
        .iter()
        .map(|r| {
            r.record
                .value
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
        })
        .collect();
    let cols: Vec<ArrayRef> = vec![
        Arc::new(Int32Array::from(parts)),
        Arc::new(Int64Array::from(offsets)),
        Arc::new(Int64Array::from(ts)),
        Arc::new(StringArray::from(keys)),
        Arc::new(StringArray::from(vals)),
    ];
    let batch = RecordBatch::try_new(Arc::clone(&schema), cols)
        .map_err(|e| format!("build Arrow batch from Kafka: {e}"))?;
    Ok((schema, batch))
}

fn arrow_batches_to_kafka_records(
    batches: &[RecordBatch],
    key_col: &str,
) -> Result<Vec<Record>, String> {
    let mut out = Vec::new();
    let opts = FormatOptions::default().with_null("");
    for batch in batches {
        let schema = batch.schema();
        let col_names: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
        let key_idx = if key_col.is_empty() {
            None
        } else {
            col_names.iter().position(|n| n == key_col)
        };
        let formatters: Vec<ArrayFormatter<'_>> = (0..batch.num_columns())
            .map(|c| {
                ArrayFormatter::try_new(batch.column(c).as_ref(), &opts)
                    .map_err(|e| format!("arrow format col {c}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        for r in 0..batch.num_rows() {
            let key = key_idx.and_then(|idx| {
                (!batch.column(idx).is_null(r))
                    .then(|| formatters[idx].value(r).to_string().into_bytes())
            });
            let mut obj = serde_json::Map::with_capacity(col_names.len());
            for (c, name) in col_names.iter().enumerate() {
                let val = if batch.column(c).is_null(r) {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(formatters[c].value(r).to_string())
                };
                obj.insert(name.clone(), val);
            }
            let payload = serde_json::to_vec(&serde_json::Value::Object(obj))
                .map_err(|e| format!("serialize Kafka record: {e}"))?;
            out.push(Record {
                key,
                value: Some(payload),
                headers: BTreeMap::new(),
                timestamp: rskafka::chrono::Utc::now(),
            });
        }
    }
    Ok(out)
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

fn sv_str(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    args.get(idx).map_or_else(String::new, sv_str)
}

fn arg_u64(args: &[ScriptValue], idx: usize) -> u64 {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn arg_i64(args: &[ScriptValue], idx: usize) -> i64 {
    match args.get(idx) {
        Some(ScriptValue::I64(n)) => *n,
        Some(ScriptValue::U64(n)) => i64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}
