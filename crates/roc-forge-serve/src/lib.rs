#![forbid(unsafe_code)]
#![allow(clippy::doc_markdown)]
//! `roc-forge-serve`: Safe, concurrent, multi-protocol microservice host for pure-Roc services.
//!
//! Zero portal or domain coupling — hosts any pure-Roc service across:
//! - HTTP / REST / SSR HTML fragments (`Html` / `Attr`)
//! - Server-Sent Events (DataStar / element-patch frames + live PubSub fan-out)
//! - Bidirectional WebSockets (Elmish state machines + zero-copy Arrow IPC binary frames)
//! - ConnectRPC / gRPC (unary & streaming)
//! - Apache Arrow Flight (`GetFlightInfo`, `DoGet`, `DoPut`, `DoAction` with CLS projection)
//! - Capability-scoped async outbound service-to-service fan-out (`Http`, `Rest`, `GraphQl`, `Grpc`, `Flight`)

pub mod engine;
pub mod flight;
pub mod grpc;
pub mod outbound;
pub mod server;
pub mod spec;
pub mod state;
pub mod wasm_engine;

pub use engine::{
    EvalServiceConfig, EvalServiceEngine, FsModuleLoader, NativeServiceDispatch,
    NativeServiceEngine, ServiceEngine, build_record_batch_from_json,
    build_service_host_registry,
};
pub use wasm_engine::{WasmServiceConfig, WasmServiceEngine};
pub use flight::RocFlightService;
pub use outbound::{
    FanOutMode, OutboundCallSpec, OutboundHeaderHook, OutboundProtocol, OutboundRegistry,
    OutboundServiceConfig, record_batch_to_script_rows,
};
pub use server::{
    DevOpenAuthHook, MultiServiceHost, RequestAuthHook, RevocationHub, RocServiceHost,
};
pub use spec::{
    FlightColumnDef, FlightDirective, FlightOp, FlightSpec, GrpcDirective, GrpcServiceSpec,
    HttpRequestData, RocHttpResponse, RouteSpec, ServiceError, ServiceIdentity, ServiceSpec,
    SseDirective, SseEventInput, SseSpec, WsDirective, WsEventInput, WsSpec, WsStepOutput,
    match_path_pattern,
};
pub use state::{ArrowBatchStore, PubSubMessage, ServicePubSub, ServiceRuntimeResources, ServiceStateStore};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_flight::decode::FlightRecordBatchStream;
    use arrow_flight::flight_service_client::FlightServiceClient;
    use arrow_flight::{FlightDescriptor, Ticket};
    use axum::Router;
    use axum::routing::{get, post};
    use futures_util::{SinkExt as _, StreamExt as _, TryStreamExt as _};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    use super::*;

    const FULL_TEST_SERVICE_ROC: &str = r##"
module [
    service,
    render_fragment,
    ack_alert,
    enriched_brief,
    sse_stream,
    ws_on_connect,
    ws_on_message,
    grpc_handler,
    flight_get_info,
    flight_do_get
]

service = {
    name: "signal_watch",
    routes: [
        { method: "GET",  path: "/fragment",       handler: "render_fragment" },
        { method: "POST", path: "/alerts/:id/ack", handler: "ack_alert" },
        { method: "GET",  path: "/api/enriched",   handler: "enriched_brief" },
    ],
    sse: [
        { path: "/sse", topics: ["alerts.updated"], tick_ms: 5000, handler: "sse_stream" },
    ],
    websockets: [
        { path: "/ws/tape", topics: ["alerts.updated"], on_connect: "ws_on_connect", on_message: "ws_on_message" },
    ],
    grpc: [
        { service: "signal_watch.v1.AlertService", methods: ["ListAlerts", "AckAlert"], handler: "grpc_handler" },
    ],
    flight: {
        datasets: ["live_alerts"],
        actions: [],
        get_flight_info: "flight_get_info",
        do_get: "flight_do_get",
    },
}

render_fragment = |req, id| {
    sym = req.query.symbol
    node = Html.div(
        [Attr.id("sw-root"), Attr.class("portlet")],
        [
            Html.h3([], [Html.text("Signal Watch: ${sym}")]),
            Html.span([Attr.class("principal")], [Html.text(id.display_name)]),
            Html.span([Attr.class("venue")], [Html.text(id.rls_venue)]),
        ],
    )
    Ok(Response.html_fragment(node, { swap: "morph", target: "#sw-root" }))
}

ack_alert = |req, id| {
    if !id.can_write {
        return Ok(Response.forbidden("write access required"))
    }
    alert_id = req.params.id
    _ = State.put!("ack:${alert_id}", id.principal)
    _ = PubSub.publish!("alerts.updated", { alert_id: alert_id, by: id.principal })
    Ok(Response.json({ ok: Bool.true, alert_id: alert_id, acked_by: id.principal }))
}

enriched_brief = |_req, _id| {
    fetched = Async.all!({
        quote: Call.rest_get("market_rest", "/v1/quotes/AAPL"),
        lineage: Call.graphql("lineage_gql", "{ asset { slaTier } }", {}),
    })?
    Ok(Response.json({
        price: fetched.quote.price,
        sla_tier: fetched.lineage.data.asset.slaTier,
    }))
}

sse_stream = |ev, id| match ev {
    OnConnect(_) => Ok(Sse.patch_elements("#sw-list", "innerHTML", Html.p([], [Html.text("connected:${id.principal}")])))
    OnTopic(_, payload) => Ok(Sse.patch_elements("#sw-list", "innerHTML", Html.p([], [Html.text("acked:${payload.alert_id}")])))
    OnTick(ts) => Ok(Sse.heartbeat(ts))
}

ws_on_connect = |_req, id| {
    Ok({
        state: { count: 0, venue: id.rls_venue },
        emit: [Ws.send_json({ kind: "welcome", venue: id.rls_venue })],
    })
}

ws_on_message = |ev, state, _id| match ev {
    Text(msg) => {
        if msg == "arrow" {
            handle = Data.store_batch!(
                [{ name: "symbol", type: "utf8" }, { name: "px", type: "f64" }],
                [{ symbol: "AAPL", px: 192.5 }]
            )?
            Ok({ state: state, emit: [Ws.send_arrow_ipc(handle)] })
        } else {
            next = { count: state.count + 1, venue: state.venue }
            Ok({ state: next, emit: [Ws.send_json({ echo: msg, count: next.count })] })
        }
    }
    Topic(_, payload) => Ok({ state: state, emit: [Ws.send_json({ topic_alert: payload.alert_id })] })
    _ => Ok({ state: state, emit: [] })
}

grpc_handler = |method, req, id| match method {
    "ListAlerts" => Ok(Grpc.unary({ venue: id.rls_venue, items: [{ id: "a-1", symbol: "AAPL" }] }))
    "AckAlert" => {
        if !id.can_write {
            Err(Grpc.permission_denied("write required"))
        } else {
            Ok(Grpc.unary({ ok: Bool.true, id: req.id }))
        }
    }
    _ => Err(Grpc.unimplemented(method))
}

flight_get_info = |desc, id| {
    Ok(Flight.info({
        dataset: "live_alerts",
        ticket: { dataset: "live_alerts", venue: id.rls_venue },
        total_records: 2,
    }))
}

flight_do_get = |_ticket, id| {
    rows = if id.rls_venue == "NY4" {
        [{ symbol: "AAPL", venue: "NY4", notional: 125000.0, secret_pnl: 999.0 }]
    } else {
        [
            { symbol: "AAPL", venue: "NY4", notional: 125000.0, secret_pnl: 999.0 },
            { symbol: "MSFT", venue: "LD4", notional: 88000.0, secret_pnl: 555.0 },
        ]
    }
    Ok(Flight.records(
        [
            { name: "symbol", type: "utf8" },
            { name: "venue", type: "utf8" },
            { name: "notional", type: "f64" },
            { name: "secret_pnl", type: "f64" },
        ],
        rows
    ))
}
"##;

    #[tokio::test]
    async fn full_multi_protocol_pure_roc_service_end_to_end() {
        // 1. Spin up mock downstream REST + GraphQL server to test Async.all! concurrent fan-out
        let downstream_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind downstream");
        let downstream_addr = downstream_listener.local_addr().expect("downstream addr");
        let downstream_app = Router::new()
            .route(
                "/v1/quotes/AAPL",
                get(|| async { axum::Json(serde_json::json!({ "symbol": "AAPL", "price": 193.25 })) }),
            )
            .route(
                "/graphql",
                post(|| async {
                    axum::Json(serde_json::json!({ "data": { "asset": { "slaTier": "GOLD" } } }))
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(downstream_listener, downstream_app).await;
        });

        let outbound = OutboundRegistry::new(vec![
            OutboundServiceConfig {
                name: "market_rest".to_owned(),
                base_url: format!("http://{downstream_addr}"),
                protocols: vec![OutboundProtocol::Rest],
                allowed_path_prefixes: vec!["/v1/".to_owned()],
                timeout_ms: 2_000,
                propagate_identity: true,
                default_headers: std::collections::BTreeMap::new(),
            },
            OutboundServiceConfig {
                name: "lineage_gql".to_owned(),
                base_url: format!("http://{downstream_addr}"),
                protocols: vec![OutboundProtocol::Graphql],
                allowed_path_prefixes: vec!["/graphql".to_owned()],
                timeout_ms: 2_000,
                propagate_identity: false,
                default_headers: std::collections::BTreeMap::new(),
            },
        ]);

        let engine = Arc::new(
            EvalServiceEngine::from_source(
                "SignalWatch",
                FULL_TEST_SERVICE_ROC,
                EvalServiceConfig {
                    outbound,
                    ..EvalServiceConfig::default()
                },
            )
            .expect("eval engine init"),
        );

        let host = RocServiceHost::new(engine.clone(), Arc::new(DevOpenAuthHook));

        // 2. Start HTTP/SSE/WS/ConnectRPC server
        let http_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
        let http_addr = http_listener.local_addr().expect("http addr");
        let router = host.clone().into_axum_router();
        tokio::spawn(async move {
            let _ = axum::serve(http_listener, router).await;
        });

        // 3. Start Arrow Flight gRPC server
        let flight_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind flight");
        let flight_addr = flight_listener.local_addr().expect("flight addr");
        let flight_svc = host.arrow_flight_service();
        let incoming = tokio_stream::wrappers::TcpListenerStream::new(flight_listener);
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(flight_svc)
                .serve_with_incoming(incoming)
                .await;
        });

        let client = reqwest::Client::new();

        // A. HTTP SSR HTML fragment
        let html_resp = client
            .get(format!("http://{http_addr}/fragment?symbol=AAPL"))
            .header("x-dev-display-name", "Alice Chen")
            .header("x-dev-rls-venue", "NY4")
            .send()
            .await
            .expect("GET /fragment");
        assert_eq!(html_resp.status(), 200);
        assert_eq!(
            html_resp.headers().get("x-roc-swap").and_then(|v| v.to_str().ok()),
            Some("morph")
        );
        let html_body = html_resp.text().await.expect("html text");
        assert!(html_body.contains("Signal Watch: AAPL"));
        assert!(html_body.contains("Alice Chen"));
        assert!(html_body.contains("NY4"));

        // B. Async.all! concurrent outbound REST + GraphQL fan-out
        let enriched = client
            .get(format!("http://{http_addr}/api/enriched"))
            .send()
            .await
            .expect("GET /api/enriched")
            .json::<serde_json::Value>()
            .await
            .expect("enriched json");
        assert_eq!(enriched["price"], 193.25);
        assert_eq!(enriched["sla_tier"], "GOLD");

        // C. ConnectRPC unary + RBAC denial
        let grpc_ok = client
            .post(format!("http://{http_addr}/signal_watch.v1.AlertService/ListAlerts"))
            .header("x-dev-rls-venue", "NY4")
            .json(&serde_json::json!({}))
            .send()
            .await
            .expect("ConnectRPC ListAlerts")
            .json::<serde_json::Value>()
            .await
            .expect("grpc json");
        assert_eq!(grpc_ok["venue"], "NY4");

        let grpc_denied = client
            .post(format!("http://{http_addr}/signal_watch.v1.AlertService/AckAlert"))
            .header("x-dev-can-write", "false")
            .json(&serde_json::json!({ "id": "a-1" }))
            .send()
            .await
            .expect("ConnectRPC AckAlert denied");
        assert_eq!(grpc_denied.status(), 403);

        // D. WebSocket Elmish state machine + zero-copy Arrow IPC binary frame + PubSub topic!
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(format!("ws://{http_addr}/ws/tape"))
            .await
            .expect("ws connect");
        let welcome = ws_stream.next().await.expect("welcome").expect("ws ok");
        assert!(welcome.to_text().unwrap_or("").contains("\"welcome\""));

        ws_stream
            .send(WsMsg::Text("ping-1".into()))
            .await
            .expect("ws send text");
        let echo1 = ws_stream.next().await.expect("echo1").expect("ws ok");
        assert!(echo1.to_text().unwrap_or("").contains("\"count\":1"));

        // Request binary Arrow IPC frame!
        ws_stream
            .send(WsMsg::Text("arrow".into()))
            .await
            .expect("ws send arrow");
        let arrow_frame = ws_stream.next().await.expect("arrow frame").expect("ws ok");
        let WsMsg::Binary(ipc_bytes) = arrow_frame else {
            panic!("expected Arrow IPC binary frame");
        };
        let mut reader = arrow_ipc::reader::StreamReader::try_new(std::io::Cursor::new(ipc_bytes), None)
            .expect("valid Arrow IPC stream");
        let ws_batch = reader.next().expect("batch").expect("ok batch");
        assert_eq!(ws_batch.num_rows(), 1);

        // Trigger REST mutation -> State + PubSub broadcast -> received live on WS!
        let ack_resp = client
            .post(format!("http://{http_addr}/alerts/al-99/ack"))
            .header("x-dev-principal", "alice")
            .send()
            .await
            .expect("POST ack")
            .json::<serde_json::Value>()
            .await
            .expect("ack json");
        assert_eq!(ack_resp["alert_id"], "al-99");
        let topic_frame = ws_stream.next().await.expect("topic frame").expect("ws ok");
        assert!(topic_frame.to_text().unwrap_or("").contains("al-99"));

        // E. Apache Arrow Flight GetFlightInfo + DoGet with RLS venue + CLS column drop!
        let channel = tonic::transport::Endpoint::from_shared(format!("http://{flight_addr}"))
            .expect("endpoint")
            .connect()
            .await
            .expect("flight connect");
        let mut flight_client = FlightServiceClient::new(channel);
        let mut info_req = tonic::Request::new(FlightDescriptor::new_path(vec!["live_alerts".to_owned()]));
        info_req.metadata_mut().insert("x-dev-rls-venue", "NY4".parse().unwrap());
        let info = flight_client
            .get_flight_info(info_req)
            .await
            .expect("GetFlightInfo")
            .into_inner();
        let ticket_bytes = info.endpoint[0].ticket.as_ref().expect("ticket").ticket.clone();

        let mut get_req = tonic::Request::new(Ticket::new(ticket_bytes));
        get_req.metadata_mut().insert("x-dev-rls-venue", "NY4".parse().unwrap());
        get_req.metadata_mut().insert("x-dev-cls-drop", "secret_pnl".parse().unwrap());
        let stream = flight_client.do_get(get_req).await.expect("DoGet").into_inner();
        let mut batch_stream = FlightRecordBatchStream::new_from_flight_data(
            stream.map_err(|s| arrow_flight::error::FlightError::Tonic(Box::new(s))),
        );
        let flight_batch = batch_stream
            .try_next()
            .await
            .expect("batch ok")
            .expect("some batch");
        assert_eq!(flight_batch.num_rows(), 1, "RLS NY4 filter returns 1 row");
        assert!(
            flight_batch.schema().field_with_name("secret_pnl").is_err(),
            "CLS must drop secret_pnl column"
        );
        assert!(flight_batch.schema().field_with_name("notional").is_ok());
    }

    #[tokio::test]
    async fn eval_and_wasm_engines_achieve_byte_identical_parity_and_multi_slice_hosting() {
        // Mock downstream REST + GraphQL service for Async.all! parity across Eval & WASM
        let ds_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ds");
        let ds_addr = ds_listener.local_addr().expect("ds addr");
        let ds_app = Router::new()
            .route(
                "/v1/quotes/AAPL",
                get(|| async { axum::Json(serde_json::json!({ "symbol": "AAPL", "price": 201.5 })) }),
            )
            .route(
                "/graphql",
                post(|| async {
                    axum::Json(serde_json::json!({ "data": { "asset": { "slaTier": "PLATINUM" } } }))
                }),
            );
        tokio::spawn(async move {
            let _ = axum::serve(ds_listener, ds_app).await;
        });

        let outbound = OutboundRegistry::new(vec![
            OutboundServiceConfig {
                name: "market_rest".to_owned(),
                base_url: format!("http://{ds_addr}"),
                protocols: vec![OutboundProtocol::Rest],
                allowed_path_prefixes: vec!["/v1/".to_owned()],
                timeout_ms: 2_000,
                propagate_identity: true,
                default_headers: std::collections::BTreeMap::new(),
            },
            OutboundServiceConfig {
                name: "lineage_gql".to_owned(),
                base_url: format!("http://{ds_addr}"),
                protocols: vec![OutboundProtocol::Graphql],
                allowed_path_prefixes: vec!["/graphql".to_owned()],
                timeout_ms: 2_000,
                propagate_identity: false,
                default_headers: std::collections::BTreeMap::new(),
            },
        ]);

        let eval_engine: Arc<dyn ServiceEngine> = Arc::new(
            EvalServiceEngine::from_source(
                "SignalWatch",
                FULL_TEST_SERVICE_ROC,
                EvalServiceConfig {
                    outbound: outbound.clone(),
                    ..EvalServiceConfig::default()
                },
            )
            .expect("eval engine"),
        );

        let wasm_engine: Arc<dyn ServiceEngine> = Arc::new(
            WasmServiceEngine::compile_from_source(
                "SignalWatch",
                FULL_TEST_SERVICE_ROC,
                &roc_forge_hir::ProjectConfig::default(),
                WasmServiceConfig {
                    outbound: outbound.clone(),
                    ..WasmServiceConfig::default()
                },
            )
            .expect("wasm32-wasip2 service engine"),
        );
        assert_eq!(wasm_engine.engine_name(), "wasm");

        // Mount BOTH engines in a single MultiServiceHost (validating multi-slice WASM hosting!)
        let multi = MultiServiceHost::new();
        multi.mount(
            "eval_slice",
            RocServiceHost::new(eval_engine.clone(), Arc::new(DevOpenAuthHook)),
        );
        multi.mount(
            "wasm_slice",
            RocServiceHost::new(wasm_engine.clone(), Arc::new(DevOpenAuthHook)),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind multi");
        let addr = listener.local_addr().expect("multi addr");
        let router = multi.clone().into_axum_router();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();

        // 1. Differential parity on SSR HTML fragment
        let eval_html = client
            .get(format!("http://{addr}/slices/eval_slice/fragment?symbol=MSFT"))
            .header("x-dev-display-name", "Bob Trader")
            .header("x-dev-rls-venue", "LD4")
            .send()
            .await
            .expect("eval fragment")
            .text()
            .await
            .expect("eval text");
        let wasm_html = client
            .get(format!("http://{addr}/slices/wasm_slice/fragment?symbol=MSFT"))
            .header("x-dev-display-name", "Bob Trader")
            .header("x-dev-rls-venue", "LD4")
            .send()
            .await
            .expect("wasm fragment")
            .text()
            .await
            .expect("wasm text");
        assert_eq!(eval_html, wasm_html, "Eval and WASI P2 WASM must render byte-identical HTML!");

        // 2. Differential parity on concurrent Async.all! (REST + GraphQL) through WASI P2 effect bridge!
        let eval_enriched = client
            .get(format!("http://{addr}/slices/eval_slice/api/enriched"))
            .send()
            .await
            .expect("eval enriched")
            .json::<serde_json::Value>()
            .await
            .expect("eval json");
        let wasm_enriched = client
            .get(format!("http://{addr}/slices/wasm_slice/api/enriched"))
            .send()
            .await
            .expect("wasm enriched")
            .json::<serde_json::Value>()
            .await
            .expect("wasm json");
        assert_eq!(eval_enriched, wasm_enriched, "Eval and WASM Async.all! must match!");
        assert_eq!(wasm_enriched["price"], 201.5);
        assert_eq!(wasm_enriched["sla_tier"], "PLATINUM");

        // 3. Differential parity on State + PubSub mutation in WASM sandbox
        let wasm_ack = client
            .post(format!("http://{addr}/slices/wasm_slice/alerts/w-7/ack"))
            .header("x-dev-principal", "alice")
            .send()
            .await
            .expect("wasm ack")
            .json::<serde_json::Value>()
            .await
            .expect("wasm ack json");
        assert_eq!(wasm_ack["alert_id"], "w-7");
        assert_eq!(wasm_ack["acked_by"], "alice");

        // 4. Multi-slice health endpoint lists both mounted slices
        let health = client
            .get(format!("http://{addr}/healthz"))
            .send()
            .await
            .expect("multi health")
            .json::<serde_json::Value>()
            .await
            .expect("health json");
        assert_eq!(health["mode"], "multi-slice");
        assert_eq!(health["slices"].as_array().map(Vec::len), Some(2));
    }
}
