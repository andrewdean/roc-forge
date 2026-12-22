//! Unified Axum + Tonic multi-protocol server (`RocServiceHost`) and multi-slice host
//! (`MultiServiceHost`) with pluggable fail-closed authentication and instant revocation.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts as _, Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::broadcast;

use crate::engine::ServiceEngine;
use crate::flight::RocFlightService;
use crate::grpc::dispatch_grpc_http;
use crate::spec::{
    HttpRequestData, ServiceError, ServiceIdentity, SseDirective, SseEventInput, WsDirective,
    WsEventInput,
};

/// Pluggable fail-closed request authentication & identity extraction hook.
///
/// Standalone `roc-forge serve` uses [`DevOpenAuthHook`] (or bearer token auth);
/// external BFF hosts can install a fail-closed HMAC signature verifier.
pub trait RequestAuthHook: Send + Sync + 'static {
    fn verify_request(
        &self,
        method: &str,
        path_and_query: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<ServiceIdentity, ServiceError>;
}

/// Permissive development auth hook reading optional `x-dev-*` headers for local `roc-forge serve`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DevOpenAuthHook;

impl RequestAuthHook for DevOpenAuthHook {
    fn verify_request(
        &self,
        _method: &str,
        _path_and_query: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<ServiceIdentity, ServiceError> {
        let principal = headers
            .get("x-dev-principal")
            .cloned()
            .unwrap_or_else(|| "dev".to_owned());
        let display_name = headers
            .get("x-dev-display-name")
            .cloned()
            .unwrap_or_else(|| principal.clone());
        let role = headers
            .get("x-dev-role")
            .cloned()
            .unwrap_or_else(|| "developer".to_owned());
        let rls_venue = headers
            .get("x-dev-rls-venue")
            .cloned()
            .unwrap_or_default();
        let can_write = headers
            .get("x-dev-can-write")
            .is_none_or(|v| v != "false");
        let cls_drop = headers
            .get("x-dev-cls-drop")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let delegation_id = headers
            .get("x-dev-delegation")
            .cloned()
            .unwrap_or_default();
        let traceparent = headers.get("traceparent").cloned().unwrap_or_default();

        Ok(ServiceIdentity {
            principal,
            display_name,
            role,
            rls_venue,
            cls_drop,
            can_write,
            tenant_id: headers
                .get("x-dev-tenant")
                .cloned()
                .unwrap_or_else(|| "default".to_owned()),
            platform_stage: "dev".to_owned(),
            data_env: "dev".to_owned(),
            actor_id: String::new(),
            subject_id: String::new(),
            delegation_id,
            traceparent,
        })
    }
}

/// Broadcast + set-backed instant delegation revocation hub terminating open SSE/WS/Flight streams.
#[derive(Debug, Clone)]
pub struct RevocationHub {
    revoked: Arc<RwLock<BTreeSet<String>>>,
    tx: broadcast::Sender<String>,
}

impl Default for RevocationHub {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(128);
        Self {
            revoked: Arc::new(RwLock::new(BTreeSet::new())),
            tx,
        }
    }
}

impl RevocationHub {
    pub fn revoke(&self, delegation_id: impl Into<String>) {
        let id = delegation_id.into();
        if let Ok(mut guard) = self.revoked.write() {
            guard.insert(id.clone());
        }
        let _ = self.tx.send(id);
    }

    pub fn is_revoked(&self, delegation_id: &str) -> bool {
        if delegation_id.is_empty() {
            return false;
        }
        self.revoked
            .read()
            .ok()
            .is_some_and(|g| g.contains(delegation_id))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.tx.subscribe()
    }
}

/// Single-service host state backing Axum HTTP/SSE/WS/gRPC + Tonic Arrow Flight.
#[derive(Clone)]
pub struct RocServiceHost {
    engine: Arc<RwLock<Arc<dyn ServiceEngine>>>,
    auth: Arc<dyn RequestAuthHook>,
    revocations: RevocationHub,
    sse_patch_event: Arc<str>,
    fragment_header_prefix: Arc<str>,
}

impl RocServiceHost {
    pub fn new(engine: Arc<dyn ServiceEngine>, auth: Arc<dyn RequestAuthHook>) -> Self {
        Self {
            engine: Arc::new(RwLock::new(engine)),
            auth,
            revocations: RevocationHub::default(),
            sse_patch_event: Arc::from("roc-patch-elements"),
            fragment_header_prefix: Arc::from("x-roc-"),
        }
    }

    #[must_use]
    pub fn with_revocations(mut self, revocations: RevocationHub) -> Self {
        self.revocations = revocations;
        self
    }

    /// Customizes the JSON-envelope SSE element patch event name (e.g. for external BFF hosts).
    #[must_use]
    pub fn with_sse_patch_event(mut self, event_name: impl Into<Arc<str>>) -> Self {
        self.sse_patch_event = event_name.into();
        self
    }

    /// Customizes the HTTP fragment metadata header prefix (default `"x-roc-"`).
    #[must_use]
    pub fn with_fragment_header_prefix(mut self, prefix: impl Into<Arc<str>>) -> Self {
        self.fragment_header_prefix = prefix.into();
        self
    }

    /// Atomically swaps the underlying `ServiceEngine` (e.g. zero-downtime `.wasm` bundle upgrade!).
    pub fn swap_engine(&self, next: Arc<dyn ServiceEngine>) {
        if let Ok(mut guard) = self.engine.write() {
            *guard = next;
        }
    }

    pub fn current_engine(&self) -> Arc<dyn ServiceEngine> {
        self.engine
            .read()
            .expect("RocServiceHost engine lock poisoned")
            .clone()
    }

    pub fn revocations(&self) -> &RevocationHub {
        &self.revocations
    }

    /// Builds an Axum `Router` serving `/healthz`, `/readyz`, dynamic HTTP/HTML routes,
    /// DataStar/hypermedia SSE, WebSockets, and ConnectRPC/gRPC.
    pub fn into_axum_router(self) -> Router {
        Router::new()
            .route("/healthz", get(healthz_handler))
            .route("/readyz", get(healthz_handler))
            .route("/internal/revocations/{id}", axum::routing::post(revoke_handler))
            .fallback(any(dispatch_request))
            .with_state(self)
    }

    /// Builds a Tonic Arrow Flight gRPC service bound to the current engine and auth hook.
    pub fn arrow_flight_service(&self) -> arrow_flight::flight_service_server::FlightServiceServer<RocFlightService> {
        RocFlightService::new(self.current_engine(), Arc::clone(&self.auth)).into_server()
    }
}

/// Multi-slice host running N isolated `RocServiceHost` engines inside a single process
/// under `/slices/{slice_id}/{*tail}` with zero-downtime per-slice hot-swapping!
#[derive(Clone, Default)]
pub struct MultiServiceHost {
    slices: Arc<RwLock<BTreeMap<String, RocServiceHost>>>,
}

impl MultiServiceHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mount(&self, slice_id: impl Into<String>, host: RocServiceHost) {
        if let Ok(mut guard) = self.slices.write() {
            guard.insert(slice_id.into(), host);
        }
    }

    pub fn swap_slice_engine(&self, slice_id: &str, next: Arc<dyn ServiceEngine>) -> bool {
        if let Ok(guard) = self.slices.read()
            && let Some(host) = guard.get(slice_id)
        {
            host.swap_engine(next);
            return true;
        }
        false
    }

    pub fn list_slices(&self) -> Vec<String> {
        self.slices
            .read()
            .ok()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Builds an Axum `Router` serving `/healthz` and `/slices/{slice_id}/{*tail}`.
    pub fn into_axum_router(self) -> Router {
        Router::new()
            .route("/healthz", get(multi_healthz_handler))
            .route("/slices/{slice_id}/{*tail}", any(dispatch_multi_slice))
            .with_state(self)
    }
}

async fn multi_healthz_handler(State(multi): State<MultiServiceHost>) -> impl IntoResponse {
    let slices: Vec<serde_json::Value> = multi
        .slices
        .read()
        .ok()
        .map(|g| {
            g.iter()
                .map(|(id, host)| {
                    let eng = host.current_engine();
                    serde_json::json!({
                        "slice_id": id,
                        "engine": eng.engine_name(),
                        "sha256": eng.bundle_sha256(),
                        "service": eng.service_spec().name,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    axum::Json(serde_json::json!({
        "ok": true,
        "mode": "multi-slice",
        "slices": slices,
    }))
}

async fn dispatch_multi_slice(
    State(multi): State<MultiServiceHost>,
    Path((slice_id, tail)): Path<(String, String)>,
    req: Request,
) -> Response {
    let host = {
        multi
            .slices
            .read()
            .ok()
            .and_then(|g| g.get(&slice_id).cloned())
    };
    let Some(host) = host else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "ok": false,
                "error_code": "ERR_SLICE_NOT_MOUNTED",
                "error": format!("slice `{slice_id}` is not mounted in MultiServiceHost"),
            })),
        )
            .into_response();
    };
    let (mut parts, body_stream) = req.into_parts();
    let method = parts.method.clone();
    let headers = parts.headers.clone();
    let query_opt = parts.uri.query().map(ToOwned::to_owned);
    let sub_path = format!("/{}", tail.trim_start_matches('/'));
    let path_and_query = match query_opt.as_deref() {
        Some(q) if !q.is_empty() => format!("{sub_path}?{q}"),
        _ => sub_path.clone(),
    };
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &()).await.ok();
    let body = if ws.is_some() {
        Bytes::new()
    } else {
        axum::body::to_bytes(body_stream, 16 * 1024 * 1024)
            .await
            .unwrap_or_default()
    };
    dispatch_to_host(
        &host,
        method,
        &sub_path,
        &path_and_query,
        query_opt.as_deref(),
        headers,
        ws,
        body,
    )
    .await
}

async fn healthz_handler(State(host): State<RocServiceHost>) -> impl IntoResponse {
    let engine = host.current_engine();
    let spec = engine.service_spec();
    axum::Json(serde_json::json!({
        "ok": true,
        "service": spec.name,
        "engine": engine.engine_name(),
        "sha256": engine.bundle_sha256(),
        "routes": spec.routes.len(),
        "sse": spec.sse.len(),
        "websockets": spec.websockets.len(),
        "grpc": spec.grpc.len(),
        "flight_datasets": spec.flight.datasets,
    }))
}

async fn revoke_handler(
    State(host): State<RocServiceHost>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    host.revocations.revoke(id.clone());
    axum::Json(serde_json::json!({ "ok": true, "revoked": id }))
}

async fn dispatch_request(State(host): State<RocServiceHost>, req: Request) -> Response {
    let (mut parts, body_stream) = req.into_parts();
    let method = parts.method.clone();
    let headers = parts.headers.clone();
    let path = parts.uri.path().to_owned();
    let query_opt = parts.uri.query().map(ToOwned::to_owned);
    let path_and_query = match query_opt.as_deref() {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.clone(),
    };
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &()).await.ok();
    let body = if ws.is_some() {
        Bytes::new()
    } else {
        axum::body::to_bytes(body_stream, 16 * 1024 * 1024)
            .await
            .unwrap_or_default()
    };
    dispatch_to_host(
        &host,
        method,
        &path,
        &path_and_query,
        query_opt.as_deref(),
        headers,
        ws,
        body,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_to_host(
    host: &RocServiceHost,
    method: Method,
    path: &str,
    path_and_query: &str,
    query_str: Option<&str>,
    headers: HeaderMap,
    ws: Option<WebSocketUpgrade>,
    body: Bytes,
) -> Response {
    let header_map = extract_headers_map(&headers);
    let identity = match host.auth.verify_request(method.as_str(), path_and_query, &header_map) {
        Ok(id) => id,
        Err(err) => {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({
                    "ok": false,
                    "error_code": "ERR_UNAUTHORIZED",
                    "error": err.to_string(),
                })),
            )
                .into_response();
        }
    };

    if host.revocations.is_revoked(&identity.delegation_id) {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "ok": false,
                "error_code": "ERR_DELEGATION_REVOKED",
                "error": "OBO delegation has been revoked.",
            })),
        )
            .into_response();
    }

    let engine = host.current_engine();
    let spec = engine.service_spec();
    let query = parse_query_map(query_str);

    // 1. WebSocket upgrade check
    if let Some(ws_upgrade) = ws
        && let Some(ws_spec) = spec.websockets.iter().find(|w| w.path == path).cloned()
    {
        let req_data = HttpRequestData {
            method: method.as_str().to_owned(),
            path: path.to_owned(),
            params: BTreeMap::new(),
            query,
            headers: header_map,
            body: String::new(),
        };
        let revocations = host.revocations.clone();
        return ws_upgrade.on_upgrade(move |socket| {
            handle_ws_connection(socket, engine, ws_spec, req_data, identity, revocations)
        });
    }

    // 2. SSE endpoint check
    if method == Method::GET
        && let Some(sse_spec) = spec.sse.iter().find(|s| s.path == path).cloned()
    {
        return handle_sse_stream(
            engine,
            sse_spec,
            query,
            identity,
            host.revocations.clone(),
            Arc::clone(&host.sse_patch_event),
        );
    }

    // 3. ConnectRPC / gRPC (`POST /<package>.<Service>/<Method>`)
    if method == Method::POST {
        let trimmed = path.trim_start_matches('/');
        if let Some((svc_name, method_name)) = trimmed.split_once('/')
            && !method_name.contains('/')
            && spec.grpc.iter().any(|g| g.service == svc_name)
        {
            return dispatch_grpc_http(
                engine.as_ref(),
                svc_name,
                method_name,
                &headers,
                body,
                &identity,
            )
            .await;
        }
    }

    // 4. Declarative HTTP / HTML fragment / REST routes
    let Some((route, params)) = spec.match_route(method.as_str(), path) else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "ok": false,
                "error_code": "ERR_ROUTE_NOT_FOUND",
                "error": format!("no Roc route matched {} {path}", method.as_str()),
            })),
        )
            .into_response();
    };

    let req_data = HttpRequestData {
        method: method.as_str().to_owned(),
        path: path.to_owned(),
        params,
        query,
        headers: header_map,
        body: String::from_utf8_lossy(&body).into_owned(),
    };

    match engine.handle_http(&route.handler, req_data, &identity).await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::OK);
            let mut builder = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, resp.content_type)
                .header(header::CACHE_CONTROL, "no-store");
            for (k, v) in resp.headers {
                let effective_key = if let Some(rest) = k.strip_prefix("x-roc-") {
                    format!("{}{rest}", host.fragment_header_prefix)
                } else {
                    k
                };
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(effective_key.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    builder = builder.header(hn, hv);
                }
            }
            builder
                .body(axum::body::Body::from(resp.body))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({
                "ok": false,
                "error_code": "ERR_ROC_HANDLER",
                "error": err.to_string(),
            })),
        )
            .into_response(),
    }
}

fn handle_sse_stream(
    engine: Arc<dyn ServiceEngine>,
    spec: crate::spec::SseSpec,
    query: BTreeMap<String, String>,
    identity: ServiceIdentity,
    revocations: RevocationHub,
    sse_patch_event: Arc<str>,
) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(32);

    tokio::spawn(async move {
        // 1. Initial OnConnect frame
        if let Ok(dir) = engine
            .handle_sse_event(&spec.handler, SseEventInput::OnConnect { query }, &identity)
            .await
            && !emit_sse_directive(&tx, dir, &sse_patch_event).await
        {
            return;
        }

        let mut pubsub_rx = engine.resources().pubsub.subscribe();
        let mut rev_rx = revocations.subscribe();
        let tick_ms = spec.tick_ms.max(250);
        let mut ticker = tokio::time::interval(Duration::from_millis(tick_ms));
        ticker.tick().await; // consume immediate first tick

        loop {
            tokio::select! {
                Ok(revoked_id) = rev_rx.recv() => {
                    if !identity.delegation_id.is_empty() && revoked_id == identity.delegation_id {
                        let payload = serde_json::json!({
                            "selector": "host",
                            "mode": "innerHTML",
                            "html": "<div class=\"card\"><strong>Access Revoked</strong>: Delegation terminated.</div>",
                        }).to_string();
                        let _ = tx.send(Ok(Event::default().event(sse_patch_event.as_ref()).data(payload))).await;
                        break;
                    }
                }
                Ok(msg) = pubsub_rx.recv() => {
                    if !spec.topics.is_empty() && !spec.topics.iter().any(|t| t == &msg.topic) {
                        continue;
                    }
                    if let Ok(dir) = engine.handle_sse_event(
                        &spec.handler,
                        SseEventInput::OnTopic { topic: msg.topic, payload_json: msg.payload_json },
                        &identity,
                    ).await
                        && !emit_sse_directive(&tx, dir, &sse_patch_event).await
                    {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
                    if let Ok(dir) = engine.handle_sse_event(
                        &spec.handler,
                        SseEventInput::OnTick { now_ms },
                        &identity,
                    ).await
                        && !emit_sse_directive(&tx, dir, &sse_patch_event).await
                    {
                        break;
                    }
                }
            }
        }
    });

    Sse::new(tokio_stream::wrappers::ReceiverStream::new(rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

async fn emit_sse_directive(
    tx: &tokio::sync::mpsc::Sender<Result<Event, Infallible>>,
    dir: SseDirective,
    default_patch_event: &str,
) -> bool {
    match dir {
        SseDirective::Noop => true,
        SseDirective::Close => false,
        SseDirective::Event { event, data } => {
            tx.send(Ok(Event::default().event(event).data(data)))
                .await
                .is_ok()
        }
        SseDirective::Patch {
            event,
            selector,
            mode,
            html,
        } => {
            let effective_event = if event == "roc-patch-elements" {
                default_patch_event.to_owned()
            } else {
                event
            };
            let data = if effective_event == "datastar-patch-elements" {
                let mut lines = Vec::new();
                if !selector.is_empty() {
                    lines.push(format!("selector {selector}"));
                }
                if !mode.is_empty() {
                    lines.push(format!("mode {mode}"));
                }
                for line in html.lines() {
                    lines.push(format!("elements {line}"));
                }
                lines.join("\n")
            } else {
                serde_json::json!({
                    "selector": selector,
                    "mode": mode,
                    "html": html,
                })
                .to_string()
            };
            tx.send(Ok(Event::default().event(effective_event).data(data)))
                .await
                .is_ok()
        }
    }
}

async fn handle_ws_connection(
    socket: WebSocket,
    engine: Arc<dyn ServiceEngine>,
    spec: crate::spec::WsSpec,
    req: HttpRequestData,
    identity: ServiceIdentity,
    revocations: RevocationHub,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    let Ok(initial) = engine
        .handle_ws_connect(&spec.on_connect, req, &identity)
        .await
    else {
        let _ = ws_tx
            .send(Message::Close(Some(CloseFrame {
                code: 1011,
                reason: "ws on_connect failed".into(),
            })))
            .await;
        return;
    };

    let mut conn_state = initial.state;
    if !send_ws_directives(&mut ws_tx, &engine, initial.emit).await {
        return;
    }

    let mut pubsub_rx = engine.resources().pubsub.subscribe();
    let mut rev_rx = revocations.subscribe();

    loop {
        tokio::select! {
            Ok(revoked_id) = rev_rx.recv() => {
                if !identity.delegation_id.is_empty() && revoked_id == identity.delegation_id {
                    if let Ok(step) = engine.handle_ws_message(
                        &spec.on_message,
                        WsEventInput::Revoked("OBO delegation revoked".to_owned()),
                        conn_state.clone(),
                        &identity,
                    ).await {
                        let _ = send_ws_directives(&mut ws_tx, &engine, step.emit).await;
                    }
                    let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                        code: 4003,
                        reason: "OBO delegation revoked".into(),
                    }))).await;
                    break;
                }
            }
            Ok(msg) = pubsub_rx.recv() => {
                if !spec.topics.is_empty() && !spec.topics.iter().any(|t| t == &msg.topic) {
                    continue;
                }
                if let Ok(step) = engine.handle_ws_message(
                    &spec.on_message,
                    WsEventInput::Topic { topic: msg.topic, payload_json: msg.payload_json },
                    conn_state.clone(),
                    &identity,
                ).await {
                    conn_state = step.state;
                    if !send_ws_directives(&mut ws_tx, &engine, step.emit).await {
                        break;
                    }
                }
            }
            maybe_frame = ws_rx.next() => {
                let Some(Ok(frame)) = maybe_frame else { break; };
                let ev = match frame {
                    Message::Text(txt) => WsEventInput::Text(txt.to_string()),
                    Message::Binary(bin) => WsEventInput::Binary(bin.to_vec()),
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => continue,
                };
                match engine.handle_ws_message(&spec.on_message, ev, conn_state.clone(), &identity).await {
                    Ok(step) => {
                        conn_state = step.state;
                        if !send_ws_directives(&mut ws_tx, &engine, step.emit).await {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = ws_tx.send(Message::Text(
                            serde_json::json!({ "error": err.to_string() }).to_string().into(),
                        )).await;
                    }
                }
            }
        }
    }
}

async fn send_ws_directives(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    engine: &Arc<dyn ServiceEngine>,
    directives: Vec<WsDirective>,
) -> bool {
    for dir in directives {
        match dir {
            WsDirective::Noop => {}
            WsDirective::SendText(t) => {
                if ws_tx.send(Message::Text(t.into())).await.is_err() {
                    return false;
                }
            }
            WsDirective::SendBinary(b) => {
                if ws_tx.send(Message::Binary(b.into())).await.is_err() {
                    return false;
                }
            }
            WsDirective::SendArrowIpc(handle) => {
                if let Ok(bytes) = engine.resources().batches.to_ipc_stream_bytes(handle)
                    && ws_tx.send(Message::Binary(bytes.into())).await.is_err()
                {
                    return false;
                }
            }
            WsDirective::Close { code, reason } => {
                let _ = ws_tx
                    .send(Message::Close(Some(CloseFrame {
                        code,
                        reason: reason.into(),
                    })))
                    .await;
                return false;
            }
        }
    }
    true
}

fn extract_headers_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in headers {
        if let Ok(s) = v.to_str() {
            out.insert(k.as_str().to_ascii_lowercase(), s.to_owned());
        }
    }
    out
}

fn parse_query_map(query: Option<&str>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(q) = query else {
        return out;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
