//! Zero-trust, SSRF-allowlisted async outbound service-to-service client & concurrent fan-out.
//!
//! Enables pure-Roc services to call downstream HTTP, REST, GraphQL, gRPC/ConnectRPC, and
//! Apache Arrow Flight services asynchronously and concurrently (`Async.all!`, `Async.race!`,
//! `Async.settled!`) with automatic W3C `traceparent` forwarding and optional identity propagation.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{join_all, select_all};
use reqwest::Method;
use roc_forge_script::ScriptValue;
use serde::{Deserialize, Serialize};

use crate::spec::{ServiceError, ServiceIdentity};

/// Allowed outbound transport protocols for a registered downstream logical service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutboundProtocol {
    Http,
    Rest,
    Graphql,
    Grpc,
    ArrowFlight,
}

/// Allowlist configuration for a logical downstream service (eliminating arbitrary-URL SSRF).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundServiceConfig {
    pub name: String,
    pub base_url: String,
    pub protocols: Vec<OutboundProtocol>,
    #[serde(default)]
    pub allowed_path_prefixes: Vec<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub propagate_identity: bool,
    #[serde(default)]
    pub default_headers: BTreeMap<String, String>,
}

const fn default_timeout_ms() -> u64 {
    5_000
}

/// Normalized outbound service call descriptor parsed from Roc `Call.*` values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboundCallSpec {
    pub protocol: OutboundProtocol,
    pub service: String,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub variables: Option<serde_json::Value>,
    pub payload: Option<serde_json::Value>,
    pub sql: Option<String>,
    pub params: Vec<serde_json::Value>,
    pub headers: BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
}

impl OutboundCallSpec {
    /// Parses a `Call.*` `ScriptValue` (`OutboundCall` / `OutboundHttp` or plain record).
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let rec = match val {
            ScriptValue::Tag { name, payload }
                if matches!(name.as_ref(), "OutboundCall" | "OutboundHttp") =>
            {
                payload.first().and_then(ScriptValue::as_record)
            }
            ScriptValue::Record(r) => Some(r.as_ref()),
            _ => None,
        }
        .ok_or_else(|| {
            ServiceError::HandlerError("expected Call.* outbound call descriptor".to_owned())
        })?;

        let proto_str = rec
            .get("protocol")
            .and_then(ScriptValue::as_str)
            .unwrap_or("http");
        let protocol = match proto_str {
            "http" => OutboundProtocol::Http,
            "rest" => OutboundProtocol::Rest,
            "graphql" => OutboundProtocol::Graphql,
            "grpc" | "connect" => OutboundProtocol::Grpc,
            "flight" | "arrow-flight" => OutboundProtocol::ArrowFlight,
            other => {
                return Err(ServiceError::OutboundDenied(format!(
                    "unsupported outbound protocol `{other}`"
                )));
            }
        };

        let service = rec
            .get("service")
            .and_then(ScriptValue::as_str)
            .ok_or_else(|| {
                ServiceError::OutboundDenied("outbound call missing logical `service` name".to_owned())
            })?
            .to_owned();

        let method = rec
            .get("method")
            .and_then(ScriptValue::as_str)
            .unwrap_or(match protocol {
                OutboundProtocol::Graphql | OutboundProtocol::Grpc => "POST",
                _ => "GET",
            })
            .to_owned();

        let path = rec
            .get("path")
            .and_then(ScriptValue::as_str)
            .unwrap_or(match protocol {
                OutboundProtocol::Graphql => "/graphql",
                _ => "/",
            })
            .to_owned();

        let query = rec
            .get("query")
            .and_then(ScriptValue::as_str)
            .map(ToOwned::to_owned);
        let variables = rec.get("variables").map(ScriptValue::to_json);
        let payload = rec
            .get("payload")
            .or_else(|| rec.get("body"))
            .map(ScriptValue::to_json);
        let sql = rec
            .get("sql")
            .and_then(ScriptValue::as_str)
            .map(ToOwned::to_owned);
        let params = rec
            .get("params")
            .and_then(ScriptValue::as_list)
            .map(|items| items.iter().map(ScriptValue::to_json).collect())
            .unwrap_or_default();

        let mut headers = BTreeMap::new();
        if let Some(ScriptValue::Record(hmap)) = rec.get("headers") {
            for (k, v) in hmap.iter() {
                if let Some(s) = v.as_str() {
                    headers.insert(k.to_string(), s.to_owned());
                }
            }
        }

        let timeout_ms = rec.get("timeout_ms").and_then(|v| match v {
            ScriptValue::I64(n) => u64::try_from(*n).ok(),
            ScriptValue::U64(n) => Some(*n),
            _ => None,
        });

        Ok(Self {
            protocol,
            service,
            method,
            path,
            query,
            variables,
            payload,
            sql,
            params,
            headers,
            timeout_ms,
        })
    }
}

/// Fan-out concurrency mode for `Async.all!`, `Async.race!`, and `Async.settled!`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanOutMode {
    All,
    Race,
    Settled,
}

/// Optional signer hook allowing a higher-level host (e.g. a portal runtime) to inject
/// cryptographically signed identity headers on outbound calls when `propagate_identity` is enabled.
pub type OutboundHeaderHook =
    Arc<dyn Fn(&OutboundServiceConfig, &str, &str, &ServiceIdentity) -> Vec<(String, String)> + Send + Sync>;

/// Capability-scoped, SSRF-enforced outbound service registry.
#[derive(Clone)]
pub struct OutboundRegistry {
    services: Arc<BTreeMap<String, OutboundServiceConfig>>,
    client: reqwest::Client,
    header_hook: Option<OutboundHeaderHook>,
}

impl std::fmt::Debug for OutboundRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundRegistry")
            .field("services", &self.services.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Default for OutboundRegistry {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl OutboundRegistry {
    pub fn new(configs: Vec<OutboundServiceConfig>) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let mut map = BTreeMap::new();
        for cfg in configs {
            map.insert(cfg.name.clone(), cfg);
        }
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(16)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            services: Arc::new(map),
            client,
            header_hook: None,
        }
    }

    #[must_use]
    pub fn with_header_hook(mut self, hook: OutboundHeaderHook) -> Self {
        self.header_hook = Some(hook);
        self
    }

    /// Executes a single capability-verified outbound call asynchronously on Tokio.
    pub async fn execute_one(
        &self,
        call: &OutboundCallSpec,
        identity: &ServiceIdentity,
    ) -> Result<ScriptValue, ServiceError> {
        let cfg = self.services.get(&call.service).ok_or_else(|| {
            ServiceError::OutboundDenied(format!(
                "outbound service `{}` is not declared in manifest allowlist",
                call.service
            ))
        })?;

        if !cfg.protocols.contains(&call.protocol) {
            return Err(ServiceError::OutboundDenied(format!(
                "protocol {:?} is not permitted for outbound service `{}`",
                call.protocol, call.service
            )));
        }

        let target_path = match call.protocol {
            OutboundProtocol::Grpc => {
                let m = call.method.trim_start_matches('/');
                format!("/{m}")
            }
            OutboundProtocol::ArrowFlight => {
                if call.path.is_empty() || call.path == "/" {
                    "/flight/query".to_owned()
                } else {
                    call.path.clone()
                }
            }
            _ => call.path.clone(),
        };

        if !cfg.allowed_path_prefixes.is_empty()
            && !cfg
                .allowed_path_prefixes
                .iter()
                .any(|prefix| target_path.starts_with(prefix))
        {
            return Err(ServiceError::OutboundDenied(format!(
                "path `{target_path}` is outside allowed prefixes for `{}`",
                call.service
            )));
        }

        let timeout = Duration::from_millis(call.timeout_ms.unwrap_or(cfg.timeout_ms).max(50));
        let base = cfg.base_url.trim_end_matches('/');

        match call.protocol {
            OutboundProtocol::ArrowFlight if base.starts_with("grpc://") || base.starts_with("http://") && call.sql.is_some() => {
                // Support both real Arrow Flight gRPC (`flight` ticket query) and HTTP JSON Flight bridge.
                if base.starts_with("grpc://") {
                    return self
                        .execute_arrow_flight_grpc(base, call, identity, timeout)
                        .await;
                }
                let url = format!("{base}{target_path}");
                let body = serde_json::json!({
                    "sql": call.sql,
                    "params": call.params,
                });
                self.send_http_json(cfg, "POST", &target_path, &url, Some(body), &call.headers, identity, timeout)
                    .await
            }
            OutboundProtocol::Graphql => {
                let url = format!("{base}{target_path}");
                let body = serde_json::json!({
                    "query": call.query.as_deref().unwrap_or(""),
                    "variables": call.variables.clone().unwrap_or(serde_json::Value::Object(serde_json::Map::new())),
                });
                self.send_http_json(cfg, "POST", &target_path, &url, Some(body), &call.headers, identity, timeout)
                    .await
            }
            OutboundProtocol::Grpc => {
                // ConnectRPC / JSON-over-HTTP gRPC invocation (works over HTTP/1.1 & HTTP/2 with full status mapping).
                let url = format!("{base}{target_path}");
                let body = call
                    .payload
                    .clone()
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
                self.send_http_json(cfg, "POST", &target_path, &url, Some(body), &call.headers, identity, timeout)
                    .await
            }
            OutboundProtocol::Rest | OutboundProtocol::Http | OutboundProtocol::ArrowFlight => {
                let url = format!("{base}{target_path}");
                self.send_http_json(
                    cfg,
                    &call.method,
                    &target_path,
                    &url,
                    call.payload.clone(),
                    &call.headers,
                    identity,
                    timeout,
                )
                .await
            }
        }
    }

    /// Executes a record or list of outbound calls **concurrently** on Tokio.
    pub async fn execute_batch(
        &self,
        mode: FanOutMode,
        calls: &ScriptValue,
        identity: &ServiceIdentity,
    ) -> Result<ScriptValue, ServiceError> {
        match calls {
            ScriptValue::Record(map) => {
                let mut entries: Vec<(Arc<str>, OutboundCallSpec)> = Vec::with_capacity(map.len());
                for (k, v) in map.iter() {
                    entries.push((k.clone(), OutboundCallSpec::from_script_value(v)?));
                }
                match mode {
                    FanOutMode::All => {
                        let futs = entries.iter().map(|(k, spec)| async move {
                            let res = self.execute_one(spec, identity).await;
                            (k.clone(), res)
                        });
                        let results = join_all(futs).await;
                        let mut out = BTreeMap::new();
                        for (k, res) in results {
                            out.insert(k, res?);
                        }
                        Ok(ScriptValue::record(out))
                    }
                    FanOutMode::Settled => {
                        let futs = entries.iter().map(|(k, spec)| async move {
                            let res = self.execute_one(spec, identity).await;
                            (k.clone(), res)
                        });
                        let results = join_all(futs).await;
                        let mut out = BTreeMap::new();
                        for (k, res) in results {
                            let val = match res {
                                Ok(v) => ScriptValue::ok(v),
                                Err(e) => ScriptValue::err(ScriptValue::str(e.to_string())),
                            };
                            out.insert(k, val);
                        }
                        Ok(ScriptValue::record(out))
                    }
                    FanOutMode::Race => {
                        if entries.is_empty() {
                            return Err(ServiceError::OutboundFailed("Async.race! requires at least one call".to_owned()));
                        }
                        let futs: Vec<_> = entries
                            .into_iter()
                            .map(|(k, spec)| {
                                Box::pin(async move {
                                    let res = self.execute_one(&spec, identity).await;
                                    (k, res)
                                })
                            })
                            .collect();
                        let ((winner_key, winner_res), _, _) = select_all(futs).await;
                        let val = winner_res?;
                        let mut out = BTreeMap::new();
                        out.insert(Arc::from("key"), ScriptValue::str(winner_key));
                        out.insert(Arc::from("value"), val);
                        Ok(ScriptValue::record(out))
                    }
                }
            }
            ScriptValue::List(items) => {
                let mut specs = Vec::with_capacity(items.len());
                for item in items.iter() {
                    specs.push(OutboundCallSpec::from_script_value(item)?);
                }
                match mode {
                    FanOutMode::All => {
                        let futs = specs.iter().map(|spec| self.execute_one(spec, identity));
                        let results = join_all(futs).await;
                        let mut out = Vec::with_capacity(results.len());
                        for res in results {
                            out.push(res?);
                        }
                        Ok(ScriptValue::list(out))
                    }
                    FanOutMode::Settled => {
                        let futs = specs.iter().map(|spec| self.execute_one(spec, identity));
                        let results = join_all(futs).await;
                        let out = results
                            .into_iter()
                            .map(|r| match r {
                                Ok(v) => ScriptValue::ok(v),
                                Err(e) => ScriptValue::err(ScriptValue::str(e.to_string())),
                            })
                            .collect();
                        Ok(ScriptValue::list(out))
                    }
                    FanOutMode::Race => {
                        if specs.is_empty() {
                            return Err(ServiceError::OutboundFailed("Async.race! requires at least one call".to_owned()));
                        }
                        let futs: Vec<_> = specs
                            .into_iter()
                            .map(|spec| Box::pin(async move { self.execute_one(&spec, identity).await }))
                            .collect();
                        let (winner, _, _) = select_all(futs).await;
                        winner
                    }
                }
            }
            _ => Err(ServiceError::HandlerError(
                "Async.all!/race!/settled! expects a record or list of Call.* descriptors".to_owned(),
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_http_json(
        &self,
        cfg: &OutboundServiceConfig,
        method_str: &str,
        target_path: &str,
        url: &str,
        body: Option<serde_json::Value>,
        extra_headers: &BTreeMap<String, String>,
        identity: &ServiceIdentity,
        timeout: Duration,
    ) -> Result<ScriptValue, ServiceError> {
        let method = Method::from_bytes(method_str.as_bytes()).unwrap_or(Method::GET);
        let mut req = self.client.request(method, url).timeout(timeout);

        for (k, v) in &cfg.default_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if !identity.traceparent.is_empty() {
            req = req.header("traceparent", identity.traceparent.as_str());
        }
        if cfg.propagate_identity {
            if let Some(hook) = &self.header_hook {
                for (k, v) in hook(cfg, method_str, target_path, identity) {
                    req = req.header(k, v);
                }
            } else if !identity.principal.is_empty() {
                req = req.header("x-forwarded-principal", identity.principal.as_str());
            }
        }
        for (k, v) in extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(payload) = body {
            req = req.json(&payload);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| ServiceError::OutboundFailed(format!("{} {url} failed: {e}", cfg.name)))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| ServiceError::OutboundFailed(format!("reading body from {url}: {e}")))?;
        if status >= 400 {
            return Err(ServiceError::OutboundFailed(format!(
                "outbound `{}` returned HTTP {status}: {text}",
                cfg.name
            )));
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) {
            Ok(ScriptValue::from_json(&parsed))
        } else {
            Ok(ScriptValue::str(text))
        }
    }

    async fn execute_arrow_flight_grpc(
        &self,
        base: &str,
        call: &OutboundCallSpec,
        identity: &ServiceIdentity,
        timeout: Duration,
    ) -> Result<ScriptValue, ServiceError> {
        use arrow_flight::decode::FlightRecordBatchStream;
        use arrow_flight::flight_service_client::FlightServiceClient;
        use arrow_flight::Ticket;
        use futures_util::TryStreamExt as _;

        let endpoint_url = base.replacen("grpc://", "http://", 1);
        let channel = tonic::transport::Endpoint::from_shared(endpoint_url.clone())
            .map_err(|e| ServiceError::OutboundFailed(format!("invalid Flight endpoint {endpoint_url}: {e}")))?
            .timeout(timeout)
            .connect()
            .await
            .map_err(|e| ServiceError::OutboundFailed(format!("Flight connect {endpoint_url}: {e}")))?;

        let mut client = FlightServiceClient::new(channel);
        let ticket_json = serde_json::json!({
            "sql": call.sql,
            "params": call.params,
            "rls_venue": identity.rls_venue,
        });
        let ticket = Ticket::new(ticket_json.to_string().into_bytes());
        let response = client
            .do_get(ticket)
            .await
            .map_err(|e| ServiceError::OutboundFailed(format!("Flight DoGet failed: {e}")))?;

        let mut batch_stream = FlightRecordBatchStream::new_from_flight_data(
            response
                .into_inner()
                .map_err(|s| arrow_flight::error::FlightError::Tonic(Box::new(s))),
        );
        let mut rows: Vec<ScriptValue> = Vec::new();
        while let Some(batch) = batch_stream
            .try_next()
            .await
            .map_err(|e| ServiceError::OutboundFailed(format!("Flight batch decode failed: {e}")))?
        {
            rows.extend(record_batch_to_script_rows(&batch));
        }
        Ok(ScriptValue::list(rows))
    }
}

/// Converts an Arrow `RecordBatch` into a vector of Roc record `ScriptValue`s.
pub fn record_batch_to_script_rows(batch: &arrow_array::RecordBatch) -> Vec<ScriptValue> {
    use arrow_array::cast::AsArray as _;
    use arrow_schema::DataType;

    let schema = batch.schema();
    let mut rows = Vec::with_capacity(batch.num_rows());
    for row_idx in 0..batch.num_rows() {
        let mut fields = BTreeMap::new();
        for (col_idx, field) in schema.fields().iter().enumerate() {
            let col = batch.column(col_idx);
            let val = if col.is_null(row_idx) {
                ScriptValue::none()
            } else {
                match field.data_type() {
                    DataType::Utf8 => ScriptValue::str(col.as_string::<i32>().value(row_idx)),
                    DataType::LargeUtf8 => ScriptValue::str(col.as_string::<i64>().value(row_idx)),
                    DataType::Int64 => ScriptValue::I64(
                        col.as_primitive::<arrow_array::types::Int64Type>().value(row_idx),
                    ),
                    DataType::UInt64 => ScriptValue::U64(
                        col.as_primitive::<arrow_array::types::UInt64Type>().value(row_idx),
                    ),
                    DataType::Float64 => ScriptValue::F64(
                        col.as_primitive::<arrow_array::types::Float64Type>().value(row_idx),
                    ),
                    DataType::Boolean => ScriptValue::Bool(col.as_boolean().value(row_idx)),
                    _ => ScriptValue::str(format!("{:?}", field.data_type())),
                }
            };
            fields.insert(Arc::from(field.name().as_str()), val);
        }
        rows.push(ScriptValue::record(fields));
    }
    rows
}
