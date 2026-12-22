//! Pure ADTs for declarative pure-Roc service specifications, verified request identities,
//! multi-protocol directives (HTTP, SSE, WebSocket, gRPC/ConnectRPC, Arrow Flight), and errors.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use roc_forge_script::{ScriptError, ScriptValue};
use serde::{Deserialize, Serialize};

/// Verified caller identity passed by the host auth layer into every Roc service handler.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServiceIdentity {
    pub principal: String,
    pub display_name: String,
    pub role: String,
    pub rls_venue: String,
    pub cls_drop: Vec<String>,
    pub can_write: bool,
    pub tenant_id: String,
    pub platform_stage: String,
    pub data_env: String,
    pub actor_id: String,
    pub subject_id: String,
    pub delegation_id: String,
    pub traceparent: String,
}

impl ServiceIdentity {
    /// Converts this host-verified identity into an immutable Roc record `ScriptValue`.
    pub fn to_script_value(&self) -> ScriptValue {
        let mut fields = BTreeMap::new();
        fields.insert(Arc::from("principal"), ScriptValue::str(self.principal.as_str()));
        fields.insert(
            Arc::from("display_name"),
            ScriptValue::str(self.display_name.as_str()),
        );
        fields.insert(Arc::from("role"), ScriptValue::str(self.role.as_str()));
        fields.insert(Arc::from("rls_venue"), ScriptValue::str(self.rls_venue.as_str()));
        fields.insert(
            Arc::from("cls_drop"),
            ScriptValue::list(
                self.cls_drop
                    .iter()
                    .map(|c| ScriptValue::str(c.as_str()))
                    .collect(),
            ),
        );
        fields.insert(Arc::from("can_write"), ScriptValue::Bool(self.can_write));
        fields.insert(Arc::from("tenant_id"), ScriptValue::str(self.tenant_id.as_str()));
        fields.insert(
            Arc::from("platform_stage"),
            ScriptValue::str(self.platform_stage.as_str()),
        );
        fields.insert(Arc::from("data_env"), ScriptValue::str(self.data_env.as_str()));
        fields.insert(Arc::from("actor_id"), ScriptValue::str(self.actor_id.as_str()));
        fields.insert(Arc::from("subject_id"), ScriptValue::str(self.subject_id.as_str()));
        fields.insert(
            Arc::from("delegation_id"),
            ScriptValue::str(self.delegation_id.as_str()),
        );
        fields.insert(
            Arc::from("traceparent"),
            ScriptValue::str(self.traceparent.as_str()),
        );
        ScriptValue::record(fields)
    }

    /// Parses a `ServiceIdentity` from JSON (used across WASM / host boundaries).
    pub fn from_json_str(raw: &str) -> Result<Self, ServiceError> {
        serde_json::from_str(raw).map_err(|e| ServiceError::InvalidSpec(format!("invalid identity JSON: {e}")))
    }
}

/// Declarative HTTP / hypermedia route entry from Roc `service.routes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteSpec {
    pub method: String,
    pub path: String,
    pub handler: String,
}

/// Declarative Server-Sent Events endpoint from Roc `service.sse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseSpec {
    pub path: String,
    pub topics: Vec<String>,
    pub tick_ms: u64,
    pub handler: String,
}

/// Declarative WebSocket Elmish state-machine endpoint from Roc `service.websockets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsSpec {
    pub path: String,
    pub topics: Vec<String>,
    pub on_connect: String,
    pub on_message: String,
}

/// Declarative gRPC / ConnectRPC service registration from Roc `service.grpc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrpcServiceSpec {
    pub service: String,
    pub methods: Vec<String>,
    pub handler: String,
}

/// Declarative Apache Arrow Flight dataset & action registration from Roc `service.flight`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FlightSpec {
    pub datasets: Vec<String>,
    pub actions: Vec<String>,
    pub get_flight_info: Option<String>,
    pub do_get: Option<String>,
    pub do_put: Option<String>,
    pub do_action: Option<String>,
}

/// Full declarative specification evaluated from a pure-Roc service's `service` binding.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub name: String,
    pub routes: Vec<RouteSpec>,
    pub sse: Vec<SseSpec>,
    pub websockets: Vec<WsSpec>,
    pub grpc: Vec<GrpcServiceSpec>,
    pub flight: FlightSpec,
}

impl ServiceSpec {
    /// Parses a `ServiceSpec` from the evaluated Roc `service` record.
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let rec = val
            .as_record()
            .ok_or_else(|| ServiceError::InvalidSpec("`service` export must be a Roc record".to_owned()))?;

        let name = rec
            .get("name")
            .and_then(ScriptValue::as_str)
            .unwrap_or("roc-service")
            .to_owned();

        let routes = rec
            .get("routes")
            .and_then(ScriptValue::as_list)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let r = item.as_record()?;
                        Some(RouteSpec {
                            method: r.get("method").and_then(ScriptValue::as_str)?.to_ascii_uppercase(),
                            path: r.get("path").and_then(ScriptValue::as_str)?.to_owned(),
                            handler: r.get("handler").and_then(ScriptValue::as_str)?.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let sse = rec
            .get("sse")
            .and_then(ScriptValue::as_list)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let r = item.as_record()?;
                        let topics = r
                            .get("topics")
                            .and_then(ScriptValue::as_list)
                            .map(|ts| {
                                ts.iter()
                                    .filter_map(|t| t.as_str().map(ToOwned::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let tick_ms = r
                            .get("tick_ms")
                            .and_then(|v| match v {
                                ScriptValue::I64(n) => u64::try_from(*n).ok(),
                                ScriptValue::U64(n) => Some(*n),
                                _ => None,
                            })
                            .unwrap_or(15_000);
                        Some(SseSpec {
                            path: r.get("path").and_then(ScriptValue::as_str)?.to_owned(),
                            topics,
                            tick_ms,
                            handler: r.get("handler").and_then(ScriptValue::as_str)?.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let websockets = rec
            .get("websockets")
            .and_then(ScriptValue::as_list)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let r = item.as_record()?;
                        let topics = r
                            .get("topics")
                            .and_then(ScriptValue::as_list)
                            .map(|ts| {
                                ts.iter()
                                    .filter_map(|t| t.as_str().map(ToOwned::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let default_handler = r.get("handler").and_then(ScriptValue::as_str);
                        let on_connect = r
                            .get("on_connect")
                            .and_then(ScriptValue::as_str)
                            .map(ToOwned::to_owned)
                            .or_else(|| default_handler.map(|h| format!("{h}_connect")))
                            .unwrap_or_else(|| "ws_on_connect".to_owned());
                        let on_message = r
                            .get("on_message")
                            .and_then(ScriptValue::as_str)
                            .map(ToOwned::to_owned)
                            .or_else(|| default_handler.map(|h| format!("{h}_message")))
                            .unwrap_or_else(|| "ws_on_message".to_owned());
                        Some(WsSpec {
                            path: r.get("path").and_then(ScriptValue::as_str)?.to_owned(),
                            topics,
                            on_connect,
                            on_message,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let grpc = rec
            .get("grpc")
            .and_then(ScriptValue::as_list)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let r = item.as_record()?;
                        let methods = r
                            .get("methods")
                            .and_then(ScriptValue::as_list)
                            .map(|ms| {
                                ms.iter()
                                    .filter_map(|m| m.as_str().map(ToOwned::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(GrpcServiceSpec {
                            service: r.get("service").and_then(ScriptValue::as_str)?.to_owned(),
                            methods,
                            handler: r
                                .get("handler")
                                .and_then(ScriptValue::as_str)
                                .unwrap_or("grpc_handler")
                                .to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let flight = rec
            .get("flight")
            .and_then(ScriptValue::as_record)
            .map(|r| {
                let datasets = r
                    .get("datasets")
                    .and_then(ScriptValue::as_list)
                    .map(|ds| {
                        ds.iter()
                            .filter_map(|d| d.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let actions = r
                    .get("actions")
                    .and_then(ScriptValue::as_list)
                    .map(|acts| {
                        acts.iter()
                            .filter_map(|a| a.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                FlightSpec {
                    datasets,
                    actions,
                    get_flight_info: r
                        .get("get_flight_info")
                        .and_then(ScriptValue::as_str)
                        .map(ToOwned::to_owned)
                        .or_else(|| Some("flight_get_info".to_owned())),
                    do_get: r
                        .get("do_get")
                        .and_then(ScriptValue::as_str)
                        .map(ToOwned::to_owned)
                        .or_else(|| Some("flight_do_get".to_owned())),
                    do_put: r
                        .get("do_put")
                        .and_then(ScriptValue::as_str)
                        .map(ToOwned::to_owned),
                    do_action: r
                        .get("do_action")
                        .and_then(ScriptValue::as_str)
                        .map(ToOwned::to_owned),
                }
            })
            .unwrap_or_default();

        Ok(Self {
            name,
            routes,
            sse,
            websockets,
            grpc,
            flight,
        })
    }

    /// Matches an incoming HTTP method and path against declared routes, extracting `:param` segments.
    pub fn match_route(&self, method: &str, path: &str) -> Option<(&RouteSpec, BTreeMap<String, String>)> {
        let method_upper = method.to_ascii_uppercase();
        for route in &self.routes {
            if route.method != method_upper && route.method != "*" {
                continue;
            }
            if let Some(params) = match_path_pattern(&route.path, path) {
                return Some((route, params));
            }
        }
        None
    }
}

/// Matches a route pattern like `/alerts/:id/ack` against `/alerts/a-1/ack`.
pub fn match_path_pattern(pattern: &str, actual: &str) -> Option<BTreeMap<String, String>> {
    let p_segs: Vec<&str> = pattern.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let a_segs: Vec<&str> = actual.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    if p_segs.len() != a_segs.len() {
        return None;
    }
    let mut params = BTreeMap::new();
    for (p, a) in p_segs.into_iter().zip(a_segs) {
        if let Some(name) = p.strip_prefix(':') {
            params.insert(name.to_owned(), a.to_owned());
        } else if p != "*" && p != a {
            return None;
        }
    }
    Some(params)
}

/// Incoming HTTP request payload normalized for Roc handlers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HttpRequestData {
    pub method: String,
    pub path: String,
    pub params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl HttpRequestData {
    pub fn to_script_value(&self) -> ScriptValue {
        let mut fields = BTreeMap::new();
        fields.insert(Arc::from("method"), ScriptValue::str(self.method.as_str()));
        fields.insert(Arc::from("path"), ScriptValue::str(self.path.as_str()));
        fields.insert(Arc::from("params"), string_map_to_record(&self.params));
        fields.insert(Arc::from("query"), string_map_to_record(&self.query));
        fields.insert(Arc::from("headers"), string_map_to_record(&self.headers));
        fields.insert(Arc::from("body"), ScriptValue::str(self.body.as_str()));
        if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&self.body) {
            fields.insert(Arc::from("json"), ScriptValue::from_json(&json_val));
        } else {
            fields.insert(Arc::from("json"), ScriptValue::none());
        }
        ScriptValue::record(fields)
    }
}

fn string_map_to_record(map: &BTreeMap<String, String>) -> ScriptValue {
    let mut out = BTreeMap::new();
    for (k, v) in map {
        out.insert(Arc::from(k.as_str()), ScriptValue::str(v.as_str()));
    }
    ScriptValue::record(out)
}

/// Normalized HTTP response returned by a Roc handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RocHttpResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub headers: BTreeMap<String, String>,
}

impl RocHttpResponse {
    /// Decodes a `Response.*` `ScriptValue` (or `Ok(Response.*)`) into a concrete HTTP response.
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let unwrapped = unwrap_ok_result(val)?;
        match unwrapped {
            ScriptValue::Tag { name, payload } if name.as_ref() == "HttpResponse" => {
                let rec = payload
                    .first()
                    .and_then(ScriptValue::as_record)
                    .ok_or_else(|| ServiceError::HandlerError("malformed HttpResponse".to_owned()))?;
                let status = rec
                    .get("status")
                    .and_then(|v| match v {
                        ScriptValue::I64(n) => u16::try_from(*n).ok(),
                        ScriptValue::U64(n) => u16::try_from(*n).ok(),
                        _ => None,
                    })
                    .unwrap_or(200);
                let content_type = rec
                    .get("content_type")
                    .and_then(ScriptValue::as_str)
                    .unwrap_or("text/html; charset=utf-8")
                    .to_owned();
                let body = match rec.get("body") {
                    Some(ScriptValue::Bytes(b)) => b.to_vec(),
                    Some(ScriptValue::Str(s)) => s.as_bytes().to_vec(),
                    Some(other) => other.to_json().to_string().into_bytes(),
                    None => Vec::new(),
                };
                let mut headers = BTreeMap::new();
                if let Some(ScriptValue::Record(hdr_map)) = rec.get("headers") {
                    for (k, v) in hdr_map.iter() {
                        if let Some(s) = v.as_str() {
                            headers.insert(k.to_string(), s.to_owned());
                        }
                    }
                }
                Ok(Self {
                    status,
                    content_type,
                    body,
                    headers,
                })
            }
            // Allow returning a bare VNode or String directly for ergonomic HTML handlers.
            ScriptValue::Tag { name, .. }
                if matches!(name.as_ref(), "HtmlElement" | "HtmlFragment" | "HtmlText") =>
            {
                let html = roc_forge_eval::render_script_vnode_to_html(unwrapped, "data-key")
                    .map_err(ServiceError::Script)?;
                Ok(Self {
                    status: 200,
                    content_type: "text/html; charset=utf-8".to_owned(),
                    body: html.into_bytes(),
                    headers: BTreeMap::new(),
                })
            }
            ScriptValue::Str(s) => Ok(Self {
                status: 200,
                content_type: "text/html; charset=utf-8".to_owned(),
                body: s.as_bytes().to_vec(),
                headers: BTreeMap::new(),
            }),
            other => Ok(Self {
                status: 200,
                content_type: "application/json".to_owned(),
                body: other.to_json().to_string().into_bytes(),
                headers: BTreeMap::new(),
            }),
        }
    }
}

/// Lifecycle input delivered to a Roc SSE stream handler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SseEventInput {
    OnConnect { query: BTreeMap<String, String> },
    OnTopic { topic: String, payload_json: serde_json::Value },
    OnTick { now_ms: i64 },
}

impl SseEventInput {
    pub fn to_script_value(&self) -> ScriptValue {
        match self {
            Self::OnConnect { query } => {
                ScriptValue::tag("OnConnect", vec![string_map_to_record(query)])
            }
            Self::OnTopic {
                topic,
                payload_json,
            } => ScriptValue::tag(
                "OnTopic",
                vec![
                    ScriptValue::str(topic.as_str()),
                    ScriptValue::from_json(payload_json),
                ],
            ),
            Self::OnTick { now_ms } => ScriptValue::tag("OnTick", vec![ScriptValue::I64(*now_ms)]),
        }
    }
}

/// Directive returned by a Roc SSE handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SseDirective {
    Noop,
    Close,
    Event {
        event: String,
        data: String,
    },
    Patch {
        event: String,
        selector: String,
        mode: String,
        html: String,
    },
}

impl SseDirective {
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let unwrapped = unwrap_ok_result(val)?;
        match unwrapped {
            ScriptValue::Tag { name, payload } => match name.as_ref() {
                "SseNoop" => Ok(Self::Noop),
                "SseClose" => Ok(Self::Close),
                "SseEvent" => {
                    let rec = payload
                        .first()
                        .and_then(ScriptValue::as_record)
                        .ok_or_else(|| ServiceError::HandlerError("malformed SseEvent".to_owned()))?;
                    Ok(Self::Event {
                        event: rec
                            .get("event")
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("message")
                            .to_owned(),
                        data: rec
                            .get("data")
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    })
                }
                "SsePatch" => {
                    let rec = payload
                        .first()
                        .and_then(ScriptValue::as_record)
                        .ok_or_else(|| ServiceError::HandlerError("malformed SsePatch".to_owned()))?;
                    Ok(Self::Patch {
                        event: rec
                            .get("event")
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("roc-patch-elements")
                            .to_owned(),
                        selector: rec
                            .get("selector")
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("host")
                            .to_owned(),
                        mode: rec
                            .get("mode")
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("innerHTML")
                            .to_owned(),
                        html: rec
                            .get("html")
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    })
                }
                other => Err(ServiceError::HandlerError(format!(
                    "unexpected SSE directive tag `{other}`"
                ))),
            },
            _ => Ok(Self::Noop),
        }
    }
}

/// Event delivered to a per-connection WebSocket Elmish state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WsEventInput {
    Text(String),
    Binary(Vec<u8>),
    Topic {
        topic: String,
        payload_json: serde_json::Value,
    },
    Revoked(String),
}

impl WsEventInput {
    pub fn to_script_value(&self) -> ScriptValue {
        match self {
            Self::Text(t) => ScriptValue::tag("Text", vec![ScriptValue::str(t.as_str())]),
            Self::Binary(b) => ScriptValue::tag("Binary", vec![ScriptValue::Bytes(Arc::from(b.as_slice()))]),
            Self::Topic {
                topic,
                payload_json,
            } => ScriptValue::tag(
                "Topic",
                vec![
                    ScriptValue::str(topic.as_str()),
                    ScriptValue::from_json(payload_json),
                ],
            ),
            Self::Revoked(reason) => {
                ScriptValue::tag("Revoked", vec![ScriptValue::str(reason.as_str())])
            }
        }
    }
}

/// Single WebSocket outbound directive emitted by a Roc handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WsDirective {
    Noop,
    SendText(String),
    SendBinary(Vec<u8>),
    SendArrowIpc(u64),
    Close { code: u16, reason: String },
}

/// Output of one WebSocket connect or message step: updated per-connection state + frames to emit.
#[derive(Debug, Clone)]
pub struct WsStepOutput {
    pub state: ScriptValue,
    pub emit: Vec<WsDirective>,
}

impl WsStepOutput {
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let unwrapped = unwrap_ok_result(val)?;
        let rec = unwrapped
            .as_record()
            .ok_or_else(|| ServiceError::HandlerError("WebSocket handler must return `{ state, emit }`".to_owned()))?;
        let state = rec.get("state").cloned().unwrap_or(ScriptValue::Unit);
        let mut emit = Vec::new();
        if let Some(ScriptValue::List(items)) = rec.get("emit") {
            for item in items.iter() {
                if let ScriptValue::Tag { name, payload } = item {
                    match name.as_ref() {
                        "WsSendText" => {
                            let text = payload
                                .first()
                                .and_then(ScriptValue::as_str)
                                .unwrap_or("")
                                .to_owned();
                            emit.push(WsDirective::SendText(text));
                        }
                        "WsSendBinary" => {
                            let bytes = match payload.first() {
                                Some(ScriptValue::Bytes(b)) => b.to_vec(),
                                Some(ScriptValue::Str(s)) => s.as_bytes().to_vec(),
                                _ => Vec::new(),
                            };
                            emit.push(WsDirective::SendBinary(bytes));
                        }
                        "WsSendArrowIpc" => {
                            let handle = payload
                                .first()
                                .and_then(|v| match v {
                                    ScriptValue::I64(n) => u64::try_from(*n).ok(),
                                    ScriptValue::U64(n) => Some(*n),
                                    _ => None,
                                })
                                .unwrap_or(0);
                            emit.push(WsDirective::SendArrowIpc(handle));
                        }
                        "WsClose" => {
                            let code = payload
                                .first()
                                .and_then(|v| match v {
                                    ScriptValue::I64(n) => u16::try_from(*n).ok(),
                                    ScriptValue::U64(n) => u16::try_from(*n).ok(),
                                    _ => None,
                                })
                                .unwrap_or(1000);
                            let reason = payload
                                .get(1)
                                .and_then(ScriptValue::as_str)
                                .unwrap_or("")
                                .to_owned();
                            emit.push(WsDirective::Close { code, reason });
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(Self { state, emit })
    }
}

/// Directive returned by a Roc gRPC / ConnectRPC handler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GrpcDirective {
    Unary(serde_json::Value),
    StreamItems(Vec<serde_json::Value>),
    SubscribeTopic { topic: String },
    Error { code: i32, message: String },
}

impl GrpcDirective {
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let unwrapped = match val {
            ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => {
                payload.first().unwrap_or(&ScriptValue::Unit)
            }
            ScriptValue::Tag { name, payload } if name.as_ref() == "Err" => {
                if let Some(inner) = payload.first() {
                    return Self::from_script_value(inner);
                }
                return Ok(Self::Error {
                    code: 13,
                    message: "handler returned Err".to_owned(),
                });
            }
            other => other,
        };
        match unwrapped {
            ScriptValue::Tag { name, payload } => match name.as_ref() {
                "GrpcUnary" => Ok(Self::Unary(
                    payload
                        .first()
                        .map_or(serde_json::Value::Null, ScriptValue::to_json),
                )),
                "GrpcStreamItems" => {
                    let items = payload
                        .first()
                        .and_then(ScriptValue::as_list)
                        .map(|list| list.iter().map(ScriptValue::to_json).collect())
                        .unwrap_or_default();
                    Ok(Self::StreamItems(items))
                }
                "GrpcSubscribeTopic" => {
                    let topic = payload
                        .first()
                        .and_then(ScriptValue::as_record)
                        .and_then(|r| r.get("topic"))
                        .and_then(ScriptValue::as_str)
                        .unwrap_or("")
                        .to_owned();
                    Ok(Self::SubscribeTopic { topic })
                }
                "GrpcError" => {
                    let rec = payload.first().and_then(ScriptValue::as_record);
                    let code = rec
                        .and_then(|r| r.get("code"))
                        .and_then(|v| match v {
                            ScriptValue::I64(n) => i32::try_from(*n).ok(),
                            _ => None,
                        })
                        .unwrap_or(13);
                    let message = rec
                        .and_then(|r| r.get("message"))
                        .and_then(ScriptValue::as_str)
                        .unwrap_or("gRPC error")
                        .to_owned();
                    Ok(Self::Error { code, message })
                }
                _ => Ok(Self::Unary(unwrapped.to_json())),
            },
            other => Ok(Self::Unary(other.to_json())),
        }
    }
}

/// Incoming Arrow Flight operation dispatched to a Roc service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlightOp {
    GetFlightInfo { path: Vec<String>, cmd: String },
    DoGet { ticket_json: serde_json::Value },
    DoPut { path: Vec<String>, batch_handle: u64 },
    DoAction { action_type: String, body_json: serde_json::Value },
}

/// Column schema entry used by `Flight.records(schema, rows)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlightColumnDef {
    pub name: String,
    pub data_type: String,
}

/// Directive returned by a Roc Arrow Flight handler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FlightDirective {
    Info {
        dataset: String,
        ticket: serde_json::Value,
        total_records: i64,
    },
    BatchHandle(u64),
    Records {
        schema: Vec<FlightColumnDef>,
        rows: Vec<serde_json::Value>,
    },
    PutAck(serde_json::Value),
    ActionResult(serde_json::Value),
    Error {
        code: String,
        message: String,
    },
}

impl FlightDirective {
    pub fn from_script_value(val: &ScriptValue) -> Result<Self, ServiceError> {
        let unwrapped = match val {
            ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => {
                payload.first().unwrap_or(&ScriptValue::Unit)
            }
            ScriptValue::Tag { name, payload } if name.as_ref() == "Err" => {
                if let Some(inner) = payload.first() {
                    return Self::from_script_value(inner);
                }
                return Ok(Self::Error {
                    code: "INTERNAL".to_owned(),
                    message: "flight handler returned Err".to_owned(),
                });
            }
            other => other,
        };
        match unwrapped {
            ScriptValue::Tag { name, payload } => match name.as_ref() {
                "FlightInfo" => {
                    let rec = payload.first().and_then(ScriptValue::as_record);
                    let dataset = rec
                        .and_then(|r| r.get("dataset"))
                        .and_then(ScriptValue::as_str)
                        .unwrap_or("default")
                        .to_owned();
                    let ticket = rec
                        .and_then(|r| r.get("ticket"))
                        .map_or_else(|| serde_json::json!({ "dataset": dataset }), ScriptValue::to_json);
                    let total_records = rec
                        .and_then(|r| r.get("total_records"))
                        .and_then(|v| match v {
                            ScriptValue::I64(n) => Some(*n),
                            _ => None,
                        })
                        .unwrap_or(-1);
                    Ok(Self::Info {
                        dataset,
                        ticket,
                        total_records,
                    })
                }
                "FlightStreamBatches" => {
                    let handle = payload
                        .first()
                        .and_then(|v| match v {
                            ScriptValue::I64(n) => u64::try_from(*n).ok(),
                            ScriptValue::U64(n) => Some(*n),
                            _ => None,
                        })
                        .ok_or_else(|| {
                            ServiceError::HandlerError(
                                "Flight.stream_batches expects a numeric BatchHandle".to_owned(),
                            )
                        })?;
                    Ok(Self::BatchHandle(handle))
                }
                "FlightRecords" => {
                    let rec = payload
                        .first()
                        .and_then(ScriptValue::as_record)
                        .ok_or_else(|| ServiceError::HandlerError("malformed FlightRecords".to_owned()))?;
                    let schema = rec
                        .get("schema")
                        .and_then(ScriptValue::as_list)
                        .map(|cols| {
                            cols.iter()
                                .filter_map(|c| {
                                    let cr = c.as_record()?;
                                    Some(FlightColumnDef {
                                        name: cr.get("name")?.as_str()?.to_owned(),
                                        data_type: cr
                                            .get("type")
                                            .or_else(|| cr.get("data_type"))
                                            .and_then(ScriptValue::as_str)
                                            .unwrap_or("utf8")
                                            .to_owned(),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let rows = rec
                        .get("rows")
                        .and_then(ScriptValue::as_list)
                        .map(|rs| rs.iter().map(ScriptValue::to_json).collect())
                        .unwrap_or_default();
                    Ok(Self::Records { schema, rows })
                }
                "FlightPutAck" => Ok(Self::PutAck(
                    payload
                        .first()
                        .map_or(serde_json::Value::Null, ScriptValue::to_json),
                )),
                "FlightActionResult" => Ok(Self::ActionResult(
                    payload
                        .first()
                        .map_or(serde_json::Value::Null, ScriptValue::to_json),
                )),
                "FlightError" => {
                    let rec = payload.first().and_then(ScriptValue::as_record);
                    Ok(Self::Error {
                        code: rec
                            .and_then(|r| r.get("code"))
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("INTERNAL")
                            .to_owned(),
                        message: rec
                            .and_then(|r| r.get("message"))
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("Arrow Flight error")
                            .to_owned(),
                    })
                }
                other => Err(ServiceError::HandlerError(format!(
                    "unexpected Flight directive `{other}`"
                ))),
            },
            other => Err(ServiceError::HandlerError(format!(
                "expected Flight directive tag, got {}",
                other.type_name()
            ))),
        }
    }
}

fn unwrap_ok_result(val: &ScriptValue) -> Result<&ScriptValue, ServiceError> {
    match val {
        ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => {
            Ok(payload.first().unwrap_or(&ScriptValue::Unit))
        }
        ScriptValue::Tag { name, payload } if name.as_ref() == "Err" => {
            let msg = payload
                .first()
                .map_or_else(|| "handler returned Err".to_owned(), ToString::to_string);
            Err(ServiceError::HandlerError(msg))
        }
        other => Ok(other),
    }
}

/// Typed error ADT for `roc-forge-serve`.
#[derive(Debug)]
pub enum ServiceError {
    Io(String),
    InvalidSpec(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    OutboundDenied(String),
    OutboundFailed(String),
    HandlerError(String),
    Script(ScriptError),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => write!(f, "service I/O error: {m}"),
            Self::InvalidSpec(m) => write!(f, "invalid service spec: {m}"),
            Self::Unauthorized(m) => write!(f, "unauthorized: {m}"),
            Self::Forbidden(m) => write!(f, "forbidden: {m}"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::OutboundDenied(m) => write!(f, "outbound call denied by policy: {m}"),
            Self::OutboundFailed(m) => write!(f, "outbound service call failed: {m}"),
            Self::HandlerError(m) => write!(f, "handler error: {m}"),
            Self::Script(e) => write!(f, "script error: {e}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<ScriptError> for ServiceError {
    fn from(err: ScriptError) -> Self {
        Self::Script(err)
    }
}
