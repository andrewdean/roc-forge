//! Pure declarative microservice directive constructors for `roc-forge-eval`.
//!
//! Provides `Response`, `Sse`, `Ws`, `Grpc`, `Flight`, and `Call` modules that construct
//! canonical tagged ADTs with zero ambient I/O. The hosting runtime (`roc-forge-serve`)
//! interprets these directives over HTTP/SSE/WebSockets/gRPC/Arrow Flight and executes
//! `Call` descriptors concurrently via capability-scoped outbound clients.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_hir::HtmlEmitConfig;
use roc_forge_script::ScriptError;

use crate::env::Val;
use crate::html_dsl::render_val_or_str;

/// Evaluates `Response.<func>(args...)` HTTP/hypermedia response constructors.
pub fn call_response(
    func: &str,
    args: &[Val],
    html_cfg: &HtmlEmitConfig,
) -> Result<Val, ScriptError> {
    match func {
        "html" => {
            let body = match args.first() {
                Some(v) => render_val_or_str(v, &html_cfg.key_attr)?,
                None => String::new(),
            };
            Ok(make_http_response(
                200,
                "text/html; charset=utf-8",
                Val::str(body),
                BTreeMap::new(),
            ))
        }
        "html_fragment" => {
            let body = match args.first() {
                Some(v) => render_val_or_str(v, &html_cfg.key_attr)?,
                None => String::new(),
            };
            let mut headers = BTreeMap::new();
            headers.insert(Arc::from("x-roc-fragment"), Val::str("roc-html"));
            if let Some(Val::Record(opts)) = args.get(1) {
                if let Some(swap) = opts.get("swap") {
                    headers.insert(Arc::from("x-roc-swap"), Val::str(val_str(swap)));
                }
                if let Some(target) = opts.get("target") {
                    headers.insert(Arc::from("x-roc-target"), Val::str(val_str(target)));
                }
                if let Some(push_url) = opts.get("push_url") {
                    headers.insert(Arc::from("x-roc-push-url"), Val::str(val_str(push_url)));
                }
            }
            Ok(make_http_response(
                200,
                "text/html; charset=utf-8",
                Val::str(body),
                headers,
            ))
        }
        "json" => {
            let payload = args.first().cloned().unwrap_or(Val::Unit);
            let sv = payload.to_script_value()?;
            let encoded = sv.to_json().to_string();
            let status = args
                .get(1)
                .and_then(|v| v.as_i64("Response.json status").ok())
                .unwrap_or(200);
            Ok(make_http_response(
                status,
                "application/json",
                Val::str(encoded),
                BTreeMap::new(),
            ))
        }
        "text" => {
            let body = args.first().map(val_str).unwrap_or_default();
            let status = args
                .get(1)
                .and_then(|v| v.as_i64("Response.text status").ok())
                .unwrap_or(200);
            Ok(make_http_response(
                status,
                "text/plain; charset=utf-8",
                Val::str(body),
                BTreeMap::new(),
            ))
        }
        "bytes" => {
            let ct = args
                .first()
                .map(val_str)
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            let body = args.get(1).cloned().unwrap_or_else(|| Val::Bytes(Arc::from([])));
            Ok(make_http_response(200, &ct, body, BTreeMap::new()))
        }
        "redirect" => {
            let loc = args.first().map(val_str).unwrap_or_else(|| "/".to_owned());
            let status = args
                .get(1)
                .and_then(|v| v.as_i64("Response.redirect status").ok())
                .unwrap_or(302);
            let mut headers = BTreeMap::new();
            headers.insert(Arc::from("location"), Val::str(loc));
            Ok(make_http_response(
                status,
                "text/plain; charset=utf-8",
                Val::str(""),
                headers,
            ))
        }
        "status" => {
            let code = args
                .first()
                .map(|v| v.as_i64("Response.status"))
                .transpose()?
                .unwrap_or(200);
            let body = args.get(1).map(val_str).unwrap_or_default();
            Ok(make_http_response(
                code,
                "text/plain; charset=utf-8",
                Val::str(body),
                BTreeMap::new(),
            ))
        }
        "no_content" => Ok(make_http_response(
            204,
            "text/plain; charset=utf-8",
            Val::str(""),
            BTreeMap::new(),
        )),
        "bad_request" => Ok(make_json_error_response(400, "ERR_BAD_REQUEST", args.first())),
        "unauthorized" => Ok(make_json_error_response(401, "ERR_UNAUTHORIZED", args.first())),
        "forbidden" => Ok(make_json_error_response(403, "ERR_FORBIDDEN", args.first())),
        "not_found" => Ok(make_json_error_response(404, "ERR_NOT_FOUND", args.first())),
        "error" => {
            let code = args
                .first()
                .map(|v| v.as_i64("Response.error status"))
                .transpose()?
                .unwrap_or(500);
            Ok(make_json_error_response(code, "ERR_INTERNAL", args.get(1)))
        }
        "with_header" => {
            let Some(Val::Tag { name, payload }) = args.first() else {
                return Err(ScriptError::TypeMismatch {
                    expected: "HttpResponse".to_owned(),
                    found: args.first().map_or("none", Val::type_name).to_owned(),
                    context: "Response.with_header".to_owned(),
                });
            };
            if name.as_ref() != "HttpResponse" {
                return Err(ScriptError::TypeMismatch {
                    expected: "HttpResponse".to_owned(),
                    found: name.as_ref().to_owned(),
                    context: "Response.with_header".to_owned(),
                });
            }
            let Some(Val::Record(rec)) = payload.first() else {
                return Err(ScriptError::TypeMismatch {
                    expected: "HttpResponse record".to_owned(),
                    found: "malformed HttpResponse".to_owned(),
                    context: "Response.with_header".to_owned(),
                });
            };
            let mut next = rec.as_ref().clone();
            let mut hdrs = match next.get("headers") {
                Some(Val::Record(h)) => h.as_ref().clone(),
                _ => BTreeMap::new(),
            };
            let k = args.get(1).map(val_str).unwrap_or_default().to_ascii_lowercase();
            let v = args.get(2).map(val_str).unwrap_or_default();
            hdrs.insert(Arc::from(k), Val::str(v));
            next.insert(Arc::from("headers"), Val::record(hdrs));
            Ok(Val::tag("HttpResponse", vec![Val::record(next)]))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Response.{other}"),
        }),
    }
}

/// Evaluates `Sse.<func>(args...)` Server-Sent Events directive constructors.
pub fn call_sse(func: &str, args: &[Val], html_cfg: &HtmlEmitConfig) -> Result<Val, ScriptError> {
    match func {
        "noop" => Ok(Val::tag("SseNoop", Vec::new())),
        "close" => Ok(Val::tag("SseClose", Vec::new())),
        "heartbeat" => {
            let ts = args
                .first()
                .and_then(|v| v.as_i64("Sse.heartbeat").ok())
                .unwrap_or(0);
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str("heartbeat"));
            rec.insert(Arc::from("data"), Val::str(format!("{{\"ts\":{ts}}}")));
            Ok(Val::tag("SseEvent", vec![Val::record(rec)]))
        }
        "event" => {
            let ev_name = args
                .first()
                .map(val_str)
                .unwrap_or_else(|| "message".to_owned());
            let data = match args.get(1) {
                Some(Val::Str(s)) => s.as_ref().to_owned(),
                Some(other) => {
                    let sv = other.to_script_value()?;
                    sv.to_json().to_string()
                }
                None => String::new(),
            };
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str(ev_name));
            rec.insert(Arc::from("data"), Val::str(data));
            Ok(Val::tag("SseEvent", vec![Val::record(rec)]))
        }
        "patch_elements" => {
            let selector = args
                .first()
                .map(val_str)
                .unwrap_or_else(|| "host".to_owned());
            let mode = args
                .get(1)
                .map(val_str)
                .unwrap_or_else(|| "innerHTML".to_owned());
            let html = match args.get(2) {
                Some(node) => render_val_or_str(node, &html_cfg.key_attr)?,
                None => String::new(),
            };
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str("roc-patch-elements"));
            rec.insert(Arc::from("selector"), Val::str(selector));
            rec.insert(Arc::from("mode"), Val::str(mode));
            rec.insert(Arc::from("html"), Val::str(html));
            Ok(Val::tag("SsePatch", vec![Val::record(rec)]))
        }
        "patch_event" => {
            let ev_name = args
                .first()
                .map(val_str)
                .unwrap_or_else(|| "roc-patch-elements".to_owned());
            let selector = args
                .get(1)
                .map(val_str)
                .unwrap_or_else(|| "host".to_owned());
            let mode = args
                .get(2)
                .map(val_str)
                .unwrap_or_else(|| "innerHTML".to_owned());
            let html = match args.get(3) {
                Some(node) => render_val_or_str(node, &html_cfg.key_attr)?,
                None => String::new(),
            };
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str(ev_name));
            rec.insert(Arc::from("selector"), Val::str(selector));
            rec.insert(Arc::from("mode"), Val::str(mode));
            rec.insert(Arc::from("html"), Val::str(html));
            Ok(Val::tag("SsePatch", vec![Val::record(rec)]))
        }
        "datastar_patch" => {
            let selector = args.first().map(val_str).unwrap_or_default();
            let mode = args
                .get(1)
                .map(val_str)
                .unwrap_or_else(|| "outer".to_owned());
            let html = match args.get(2) {
                Some(node) => render_val_or_str(node, &html_cfg.key_attr)?,
                None => String::new(),
            };
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str("datastar-patch-elements"));
            rec.insert(Arc::from("selector"), Val::str(selector));
            rec.insert(Arc::from("mode"), Val::str(mode));
            rec.insert(Arc::from("html"), Val::str(html));
            Ok(Val::tag("SsePatch", vec![Val::record(rec)]))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Sse.{other}"),
        }),
    }
}

/// Evaluates `Ws.<func>(args...)` WebSocket frame directive constructors.
pub fn call_ws(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "noop" => Ok(Val::tag("WsNoop", Vec::new())),
        "send_text" => {
            let text = args.first().map(val_str).unwrap_or_default();
            Ok(Val::tag("WsSendText", vec![Val::str(text)]))
        }
        "send_json" => {
            let payload = args.first().cloned().unwrap_or(Val::Unit);
            let sv = payload.to_script_value()?;
            let encoded = sv.to_json().to_string();
            Ok(Val::tag("WsSendText", vec![Val::str(encoded)]))
        }
        "send_binary" => {
            let bytes = match args.first() {
                Some(Val::Bytes(b)) => Val::Bytes(b.clone()),
                Some(Val::Str(s)) => Val::Bytes(Arc::from(s.as_bytes())),
                _ => Val::Bytes(Arc::from([])),
            };
            Ok(Val::tag("WsSendBinary", vec![bytes]))
        }
        "send_arrow_ipc" => {
            let handle = args
                .first()
                .map(|v| v.as_i64("Ws.send_arrow_ipc handle"))
                .transpose()?
                .unwrap_or(0);
            Ok(Val::tag("WsSendArrowIpc", vec![Val::I64(handle)]))
        }
        "close" => {
            let code = args
                .first()
                .and_then(|v| v.as_i64("Ws.close code").ok())
                .unwrap_or(1000);
            let reason = args.get(1).map(val_str).unwrap_or_default();
            Ok(Val::tag("WsClose", vec![Val::I64(code), Val::str(reason)]))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Ws.{other}"),
        }),
    }
}

/// Evaluates pure `Grpc.<func>(args...)` server directive constructors.
pub fn call_grpc(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "unary" => {
            let payload = args.first().cloned().unwrap_or(Val::Unit);
            Ok(Val::tag("GrpcUnary", vec![payload]))
        }
        "stream_items" => {
            let items = args
                .first()
                .cloned()
                .unwrap_or_else(|| Val::list(Vec::new()));
            Ok(Val::tag("GrpcStreamItems", vec![items]))
        }
        "subscribe_topic" => {
            let topic = args.first().map(val_str).unwrap_or_default();
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("topic"), Val::str(topic));
            Ok(Val::tag("GrpcSubscribeTopic", vec![Val::record(rec)]))
        }
        "invalid_argument" => Ok(make_grpc_err(3, args.first())),
        "not_found" => Ok(make_grpc_err(5, args.first())),
        "permission_denied" => Ok(make_grpc_err(7, args.first())),
        "unauthenticated" => Ok(make_grpc_err(16, args.first())),
        "unimplemented" => Ok(make_grpc_err(12, args.first())),
        "internal" => Ok(make_grpc_err(13, args.first())),
        "error" => {
            let code = args
                .first()
                .and_then(|v| v.as_i64("Grpc.error code").ok())
                .unwrap_or(13);
            Ok(make_grpc_err(code, args.get(1)))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Grpc.{other}"),
        }),
    }
}

/// Evaluates pure `Flight.<func>(args...)` Apache Arrow Flight directive constructors.
pub fn call_flight(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "info" => {
            let spec = args.first().cloned().unwrap_or(Val::Unit);
            Ok(Val::tag("FlightInfo", vec![spec]))
        }
        "stream_batches" => {
            let handle_or_rows = args.first().cloned().unwrap_or(Val::Unit);
            Ok(Val::tag("FlightStreamBatches", vec![handle_or_rows]))
        }
        "records" => {
            // Pure-Roc tabular rows -> host builds an Arrow RecordBatch automatically!
            let schema = args.first().cloned().unwrap_or_else(|| Val::list(Vec::new()));
            let rows = args.get(1).cloned().unwrap_or_else(|| Val::list(Vec::new()));
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("schema"), schema);
            rec.insert(Arc::from("rows"), rows);
            Ok(Val::tag("FlightRecords", vec![Val::record(rec)]))
        }
        "put_ack" => {
            let meta = args.first().cloned().unwrap_or(Val::Unit);
            Ok(Val::tag("FlightPutAck", vec![meta]))
        }
        "action_result" => {
            let payload = args.first().cloned().unwrap_or(Val::Unit);
            Ok(Val::tag("FlightActionResult", vec![payload]))
        }
        "not_found" => Ok(make_flight_err("NOT_FOUND", args.first())),
        "permission_denied" => Ok(make_flight_err("PERMISSION_DENIED", args.first())),
        "invalid_argument" => Ok(make_flight_err("INVALID_ARGUMENT", args.first())),
        "error" => {
            let code = args
                .first()
                .map(val_str)
                .unwrap_or_else(|| "INTERNAL".to_owned());
            Ok(make_flight_err(&code, args.get(1)))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Flight.{other}"),
        }),
    }
}

/// Evaluates pure `Call.<func>(args...)` async outbound call descriptor builders.
///
/// Passed to `Async.all!`, `Async.race!`, or `Async.settled!` so the Rust Tokio host
/// executes all outbound HTTP/REST/GraphQL/gRPC/Flight calls concurrently.
pub fn call_outbound_builder(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "http" => {
            let spec = args.first().cloned().unwrap_or(Val::Unit);
            Ok(Val::tag("OutboundHttp", vec![spec]))
        }
        "rest_get" => make_rest_call("GET", args),
        "rest_delete" => make_rest_call("DELETE", args),
        "rest_post" => make_rest_body_call("POST", args),
        "rest_put" => make_rest_body_call("PUT", args),
        "rest_patch" => make_rest_body_call("PATCH", args),
        "graphql" | "graphql_mutate" => {
            let service = args.first().map(val_str).unwrap_or_default();
            let query = args.get(1).map(val_str).unwrap_or_default();
            let variables = args.get(2).cloned().unwrap_or(Val::Unit);
            let opts = args.get(3).cloned().unwrap_or(Val::Unit);
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("protocol"), Val::str("graphql"));
            rec.insert(Arc::from("service"), Val::str(service));
            rec.insert(Arc::from("query"), Val::str(query));
            rec.insert(Arc::from("variables"), variables);
            merge_opts(&mut rec, &opts);
            Ok(Val::tag("OutboundCall", vec![Val::record(rec)]))
        }
        "grpc" => {
            let service = args.first().map(val_str).unwrap_or_default();
            let method = args.get(1).map(val_str).unwrap_or_default();
            let payload = args.get(2).cloned().unwrap_or(Val::Unit);
            let opts = args.get(3).cloned().unwrap_or(Val::Unit);
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("protocol"), Val::str("grpc"));
            rec.insert(Arc::from("service"), Val::str(service));
            rec.insert(Arc::from("method"), Val::str(method));
            rec.insert(Arc::from("payload"), payload);
            merge_opts(&mut rec, &opts);
            Ok(Val::tag("OutboundCall", vec![Val::record(rec)]))
        }
        "flight" => {
            let service = args.first().map(val_str).unwrap_or_default();
            let sql = args.get(1).map(val_str).unwrap_or_default();
            let params = args
                .get(2)
                .cloned()
                .unwrap_or_else(|| Val::list(Vec::new()));
            let opts = args.get(3).cloned().unwrap_or(Val::Unit);
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("protocol"), Val::str("flight"));
            rec.insert(Arc::from("service"), Val::str(service));
            rec.insert(Arc::from("sql"), Val::str(sql));
            rec.insert(Arc::from("params"), params);
            merge_opts(&mut rec, &opts);
            Ok(Val::tag("OutboundCall", vec![Val::record(rec)]))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Call.{other}"),
        }),
    }
}

fn make_rest_call(method: &str, args: &[Val]) -> Result<Val, ScriptError> {
    let service = args.first().map(val_str).unwrap_or_default();
    let path = args.get(1).map(val_str).unwrap_or_else(|| "/".to_owned());
    let opts = args.get(2).cloned().unwrap_or(Val::Unit);
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("protocol"), Val::str("rest"));
    rec.insert(Arc::from("method"), Val::str(method));
    rec.insert(Arc::from("service"), Val::str(service));
    rec.insert(Arc::from("path"), Val::str(path));
    merge_opts(&mut rec, &opts);
    Ok(Val::tag("OutboundCall", vec![Val::record(rec)]))
}

fn make_rest_body_call(method: &str, args: &[Val]) -> Result<Val, ScriptError> {
    let service = args.first().map(val_str).unwrap_or_default();
    let path = args.get(1).map(val_str).unwrap_or_else(|| "/".to_owned());
    let body = args.get(2).cloned().unwrap_or(Val::Unit);
    let opts = args.get(3).cloned().unwrap_or(Val::Unit);
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("protocol"), Val::str("rest"));
    rec.insert(Arc::from("method"), Val::str(method));
    rec.insert(Arc::from("service"), Val::str(service));
    rec.insert(Arc::from("path"), Val::str(path));
    rec.insert(Arc::from("body"), body);
    merge_opts(&mut rec, &opts);
    Ok(Val::tag("OutboundCall", vec![Val::record(rec)]))
}

fn merge_opts(rec: &mut BTreeMap<Arc<str>, Val>, opts: &Val) {
    if let Val::Record(map) = opts {
        for (k, v) in map.iter() {
            rec.insert(k.clone(), v.clone());
        }
    }
}

fn make_http_response(
    status: i64,
    content_type: &str,
    body: Val,
    headers: BTreeMap<Arc<str>, Val>,
) -> Val {
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("status"), Val::I64(status));
    rec.insert(Arc::from("content_type"), Val::str(content_type));
    rec.insert(Arc::from("body"), body);
    rec.insert(Arc::from("headers"), Val::record(headers));
    Val::tag("HttpResponse", vec![Val::record(rec)])
}

fn make_json_error_response(status: i64, code: &str, msg: Option<&Val>) -> Val {
    let message = msg.map(val_str).unwrap_or_else(|| code.to_owned());
    let body = serde_json::json!({
        "ok": false,
        "error_code": code,
        "error": message,
    })
    .to_string();
    make_http_response(status, "application/json", Val::str(body), BTreeMap::new())
}

fn make_grpc_err(code: i64, msg: Option<&Val>) -> Val {
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("code"), Val::I64(code));
    rec.insert(
        Arc::from("message"),
        Val::str(msg.map(val_str).unwrap_or_default()),
    );
    Val::tag("GrpcError", vec![Val::record(rec)])
}

fn make_flight_err(code: &str, msg: Option<&Val>) -> Val {
    let mut rec = BTreeMap::new();
    rec.insert(Arc::from("code"), Val::str(code));
    rec.insert(
        Arc::from("message"),
        Val::str(msg.map(val_str).unwrap_or_default()),
    );
    Val::tag("FlightError", vec![Val::record(rec)])
}

fn val_str(val: &Val) -> String {
    match val {
        Val::Str(s) => s.as_ref().to_owned(),
        Val::I64(n) => n.to_string(),
        Val::U64(n) => n.to_string(),
        Val::F64(n) => n.to_string(),
        Val::Bool(b) => b.to_string(),
        Val::Nominal { inner, .. } => val_str(inner),
        other => format!("{other:?}"),
    }
}
