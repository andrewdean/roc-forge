//! ConnectRPC & gRPC HTTP/1.1 + HTTP/2 dispatcher for pure-Roc services.
//!
//! Supports:
//! - ConnectRPC JSON (`POST /<package>.<Service>/<Method>`, `Content-Type: application/json`)
//! - gRPC length-prefixed framing (`Content-Type: application/grpc+json` or `application/grpc`,
//!   with standard 5-byte `[compressed_flag: u8, len: u32_be]` framing & `grpc-status` headers)
//! - Unary responses (`Grpc.unary`), finite streams (`Grpc.stream_items`), and live topic
//!   streaming (`Grpc.subscribe_topic`)

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::engine::ServiceEngine;
use crate::spec::{GrpcDirective, ServiceIdentity};

/// Dispatches an incoming ConnectRPC or gRPC request to the matching pure-Roc `grpc` handler.
pub async fn dispatch_grpc_http(
    engine: &dyn ServiceEngine,
    service_name: &str,
    method_name: &str,
    headers: &HeaderMap,
    body: Bytes,
    identity: &ServiceIdentity,
) -> Response {
    let spec = engine.service_spec();
    let Some(svc_spec) = spec
        .grpc
        .iter()
        .find(|s| s.service == service_name && (s.methods.is_empty() || s.methods.iter().any(|m| m == method_name)))
    else {
        return grpc_error_response(
            is_grpc_wire(headers),
            12,
            &format!("unknown gRPC/ConnectRPC method `{service_name}/{method_name}`"),
        );
    };

    let grpc_wire = is_grpc_wire(headers);
    let raw_json_bytes = if grpc_wire && body.len() >= 5 {
        let frame_len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if body.len() >= 5 + frame_len {
            &body[5..5 + frame_len]
        } else {
            &body[5..]
        }
    } else {
        body.as_ref()
    };

    let payload: serde_json::Value = if raw_json_bytes.is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        match serde_json::from_slice(raw_json_bytes) {
            Ok(v) => v,
            Err(err) => {
                return grpc_error_response(
                    grpc_wire,
                    3,
                    &format!("invalid RPC JSON payload: {err}"),
                );
            }
        }
    };

    match engine
        .handle_grpc(&svc_spec.handler, method_name, payload, identity)
        .await
    {
        Ok(GrpcDirective::Unary(val)) => {
            let encoded = serde_json::to_vec(&val).unwrap_or_default();
            if grpc_wire {
                let framed = encode_grpc_frame(&encoded);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/grpc+json")
                    .header("grpc-status", "0")
                    .body(axum::body::Body::from(framed))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            } else {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("connect-protocol-version", "1")
                    .body(axum::body::Body::from(encoded))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
        }
        Ok(GrpcDirective::StreamItems(items)) => {
            if grpc_wire {
                let mut framed = Vec::new();
                for item in items {
                    let bytes = serde_json::to_vec(&item).unwrap_or_default();
                    framed.extend_from_slice(&encode_grpc_frame(&bytes));
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/grpc+json")
                    .header("grpc-status", "0")
                    .body(axum::body::Body::from(framed))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            } else {
                // ConnectRPC NDJSON streaming / JSON array fallback
                let ndjson: String = items.into_iter().fold(String::new(), |mut acc, item| {
                    use std::fmt::Write as _;
                    let _ = writeln!(acc, "{item}");
                    acc
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                    .body(axum::body::Body::from(ndjson))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
        }
        Ok(GrpcDirective::SubscribeTopic { topic }) => {
            // Stream live topic events as newline-delimited JSON frames over HTTP streaming body.
            let mut rx = engine.resources().pubsub.subscribe();
            let (tx, stream_rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
            tokio::spawn(async move {
                while let Ok(msg) = rx.recv().await {
                    if topic.is_empty() || msg.topic == topic {
                        let line = format!("{}\n", msg.payload_json);
                        if tx.send(Ok(Bytes::from(line))).await.is_err() {
                            break;
                        }
                    }
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/x-ndjson")
                .body(axum::body::Body::from_stream(
                    tokio_stream::wrappers::ReceiverStream::new(stream_rx),
                ))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Ok(GrpcDirective::Error { code, message }) => grpc_error_response(grpc_wire, code, &message),
        Err(err) => grpc_error_response(grpc_wire, 13, &err.to_string()),
    }
}

fn is_grpc_wire(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/grpc"))
}

fn encode_grpc_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0u8); // uncompressed
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn grpc_error_response(grpc_wire: bool, code: i32, message: &str) -> Response {
    if grpc_wire {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/grpc+json")
            .header("grpc-status", code.to_string())
            .header("grpc-message", message)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let (http_status, connect_code) = match code {
        3 => (StatusCode::BAD_REQUEST, "invalid_argument"),
        5 => (StatusCode::NOT_FOUND, "not_found"),
        7 => (StatusCode::FORBIDDEN, "permission_denied"),
        12 => (StatusCode::NOT_IMPLEMENTED, "unimplemented"),
        16 => (StatusCode::UNAUTHORIZED, "unauthenticated"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    let body = serde_json::json!({
        "code": connect_code,
        "message": message,
    })
    .to_string();
    Response::builder()
        .status(http_status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
