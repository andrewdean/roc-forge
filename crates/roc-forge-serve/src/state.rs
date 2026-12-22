//! Host-managed concurrent StateStore, PubSub broker, and zero-copy Arrow RecordBatch handle registry.
//!
//! Gives pure-Roc services concurrency-safe state, topic fan-out across SSE/WebSockets/gRPC,
//! and zero-copy Arrow IPC binary framing without exposing locks or threads to Roc authors.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use arrow_array::RecordBatch;
use arrow_ipc::writer::StreamWriter;
use roc_forge_script::ScriptValue;
use tokio::sync::broadcast;

/// Broadcast message published on a service PubSub topic.
#[derive(Debug, Clone)]
pub struct PubSubMessage {
    pub topic: String,
    pub payload_json: serde_json::Value,
    pub published_at_ms: i64,
}

/// Thread-safe, optionally namespace-prefixed key-value store backing Roc `State.*!` calls.
#[derive(Debug, Clone)]
pub struct ServiceStateStore {
    prefix: String,
    inner: Arc<RwLock<BTreeMap<String, ScriptValue>>>,
}

impl Default for ServiceStateStore {
    fn default() -> Self {
        Self::new("")
    }
}

impl ServiceStateStore {
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            inner: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    fn scoped_key(&self, key: &str) -> String {
        if self.prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{}{key}", self.prefix)
        }
    }

    pub fn get(&self, key: &str) -> Option<ScriptValue> {
        let full = self.scoped_key(key);
        self.inner
            .read()
            .ok()
            .and_then(|guard| guard.get(&full).cloned())
    }

    pub fn put(&self, key: &str, value: ScriptValue) {
        let full = self.scoped_key(key);
        if let Ok(mut guard) = self.inner.write() {
            guard.insert(full, value);
        }
    }

    pub fn delete(&self, key: &str) -> bool {
        let full = self.scoped_key(key);
        self.inner
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(&full))
            .is_some()
    }

    pub fn keys(&self) -> Vec<String> {
        self.inner
            .read()
            .ok()
            .map(|guard| {
                guard
                    .keys()
                    .map(|k| k.strip_prefix(&self.prefix).unwrap_or(k).to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Host-managed in-process PubSub broadcast hub driving SSE, WebSockets, and gRPC streams.
#[derive(Debug, Clone)]
pub struct ServicePubSub {
    tx: broadcast::Sender<PubSubMessage>,
}

impl Default for ServicePubSub {
    fn default() -> Self {
        Self::new(512)
    }
}

impl ServicePubSub {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self { tx }
    }

    pub fn publish(&self, topic: impl Into<String>, payload_json: serde_json::Value) -> usize {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        self.tx
            .send(PubSubMessage {
                topic: topic.into(),
                payload_json,
                published_at_ms: now_ms,
            })
            .unwrap_or(0)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<PubSubMessage> {
        self.tx.subscribe()
    }
}

/// Thread-safe handle registry keeping Arrow `RecordBatch` buffers in native Rust memory
/// so Roc handlers can pass opaque `u64` handles across WebSocket IPC frames & Arrow Flight.
#[derive(Debug, Clone, Default)]
pub struct ArrowBatchStore {
    next_id: Arc<AtomicU64>,
    batches: Arc<RwLock<BTreeMap<u64, Arc<RecordBatch>>>>,
}

impl ArrowBatchStore {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            batches: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn insert(&self, batch: RecordBatch) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.batches.write() {
            guard.insert(id, Arc::new(batch));
        }
        id
    }

    pub fn get(&self, id: u64) -> Option<Arc<RecordBatch>> {
        self.batches
            .read()
            .ok()
            .and_then(|guard| guard.get(&id).cloned())
    }

    /// Serializes a stored `RecordBatch` to an Arrow IPC Stream byte buffer (zero-copy friendly for WS/HTTP).
    pub fn to_ipc_stream_bytes(&self, id: u64) -> Result<Vec<u8>, String> {
        let batch = self
            .get(id)
            .ok_or_else(|| format!("unknown Arrow batch handle {id}"))?;
        let mut buf = Vec::new();
        let mut writer = StreamWriter::try_new(&mut buf, batch.schema_ref())
            .map_err(|e| format!("Arrow IPC StreamWriter init failed: {e}"))?;
        writer
            .write(&batch)
            .map_err(|e| format!("Arrow IPC StreamWriter write failed: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("Arrow IPC StreamWriter finish failed: {e}"))?;
        Ok(buf)
    }
}

/// Shared host runtime resources attached to a Roc service instance.
#[derive(Debug, Clone, Default)]
pub struct ServiceRuntimeResources {
    pub state: ServiceStateStore,
    pub pubsub: ServicePubSub,
    pub batches: ArrowBatchStore,
}
