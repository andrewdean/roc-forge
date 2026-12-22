#![forbid(unsafe_code)]
//! Native Rust LSP Server (`roc-forge lsp --stdio`) wrapping [`roc_forge_lsp_core::WorkspaceState`]
//! and native `DataFusion` 56 / Direct-WASM / Flow execution handlers.

pub mod flight_client;
pub mod runner;
pub mod transport;

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use roc_forge_lsp_core::protocol::{Position, Range};
use roc_forge_lsp_core::{WorkspaceState, server_capabilities_json};
use serde_json::{Value, json};

use crate::flight_client::{
    ExecuteFlightSqlRequest, FlightDoActionRequest, execute_flight_do_action, execute_flight_sql,
};
use crate::runner::{
    RunUdfRequest, ensure_datafusion_unit_test_hook, execute_local_sql, inspect_entrypoint_params,
    run_document_tests, run_local_flow, run_udf_in_datafusion,
};
use crate::transport::{
    jsonrpc_err, jsonrpc_notification, jsonrpc_ok, read_lsp_message, write_lsp_message,
};

/// Stateful native LSP server handling standard LSP 3.17 + custom `rocForge/*` RPCs.
pub struct LspServer {
    workspace: WorkspaceState,
    shutdown_requested: bool,
    rt: tokio::runtime::Runtime,
}

impl LspServer {
    /// Creates a new native LSP server instance with live `DataFusion` unit-test hooks active.
    pub fn new() -> io::Result<Self> {
        ensure_datafusion_unit_test_hook();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        Ok(Self {
            workspace: WorkspaceState::new(),
            shutdown_requested: false,
            rt,
        })
    }

    /// Runs the blocking Content-Length JSON-RPC 2.0 loop over `stdin` / `stdout`.
    pub fn run_stdio(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = io::BufReader::new(stdin.lock());
        let mut writer = stdout.lock();
        self.run_io(&mut reader, &mut writer)
    }

    /// Runs the JSON-RPC loop over arbitrary `BufRead` / `Write` streams (ideal for E2E tests).
    pub fn run_io<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> io::Result<()> {
        while let Some(msg) = read_lsp_message(reader)? {
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let id = msg.get("id");
            let params = msg.get("params").cloned().unwrap_or(Value::Null);

            if method == "exit" {
                break;
            }

            let (response, notifications) = self.handle_message(method, id, params);
            for notif in notifications {
                write_lsp_message(writer, &notif)?;
            }
            if let Some(resp) = response {
                write_lsp_message(writer, &resp)?;
            }
        }
        Ok(())
    }

    /// Dispatches a single JSON-RPC request or notification and returns `(optional_response, notifications)`.
    pub fn handle_message(
        &mut self,
        method: &str,
        id: Option<&Value>,
        params: Value,
    ) -> (Option<Value>, Vec<Value>) {
        let mut notifications = Vec::new();

        match method {
            "initialize" => {
                let result = json!({
                    "capabilities": server_capabilities_json(),
                    "serverInfo": {
                        "name": "roc-forge-lsp",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                });
                return (id.as_ref().map(|i| jsonrpc_ok(i, &result)), notifications);
            }
            "initialized" => return (None, notifications),
            "shutdown" => {
                self.shutdown_requested = true;
                return (id.as_ref().map(|i| jsonrpc_ok(i, &Value::Null)), notifications);
            }
            "textDocument/didOpen" => {
                if let Some(td) = params.get("textDocument")
                    && let (Some(uri), Some(text)) = (
                        td.get("uri").and_then(Value::as_str),
                        td.get("text").and_then(Value::as_str),
                    )
                {
                    let diags = self.workspace.upsert_document(uri, text);
                    notifications.push(jsonrpc_notification(
                        "textDocument/publishDiagnostics",
                        &json!({ "uri": uri, "diagnostics": diags }),
                    ));
                }
                return (None, notifications);
            }
            "textDocument/didChange" => {
                if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str)
                    && let Some(text) = params
                        .get("contentChanges")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.last())
                        .and_then(|c| c.get("text"))
                        .and_then(Value::as_str)
                {
                    let diags = self.workspace.upsert_document(uri, text);
                    notifications.push(jsonrpc_notification(
                        "textDocument/publishDiagnostics",
                        &json!({ "uri": uri, "diagnostics": diags }),
                    ));
                }
                return (None, notifications);
            }
            "textDocument/didClose" => {
                if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) {
                    self.workspace.remove_document(uri);
                    notifications.push(jsonrpc_notification(
                        "textDocument/publishDiagnostics",
                        &json!({ "uri": uri, "diagnostics": [] }),
                    ));
                }
                return (None, notifications);
            }
            "textDocument/hover" => {
                let res = extract_uri_pos(&params)
                    .and_then(|(uri, pos)| self.workspace.hover(uri, pos))
                    .map_or(Value::Null, |h| serde_json::to_value(h).unwrap_or(Value::Null));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &res)), notifications);
            }
            "textDocument/completion" => {
                let res = extract_uri_pos(&params)
                    .map(|(uri, pos)| self.workspace.completions(uri, pos))
                    .unwrap_or_default();
                let val = serde_json::to_value(res).unwrap_or(json!([]));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "textDocument/signatureHelp" => {
                let res = extract_uri_pos(&params)
                    .and_then(|(uri, pos)| self.workspace.signature_help(uri, pos))
                    .map_or(Value::Null, |s| serde_json::to_value(s).unwrap_or(Value::Null));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &res)), notifications);
            }
            "textDocument/definition" => {
                let res = extract_uri_pos(&params)
                    .and_then(|(uri, pos)| self.workspace.goto_definition(uri, pos))
                    .map_or(Value::Null, |loc| serde_json::to_value(loc).unwrap_or(Value::Null));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &res)), notifications);
            }
            "textDocument/references" => {
                let res = extract_uri_pos(&params)
                    .map(|(uri, pos)| self.workspace.references(uri, pos))
                    .unwrap_or_default();
                let val = serde_json::to_value(res).unwrap_or(json!([]));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "textDocument/documentSymbol" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .map(|uri| self.workspace.document_symbols(uri))
                    .unwrap_or_default();
                let val = serde_json::to_value(res).unwrap_or(json!([]));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "textDocument/codeLens" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .map(|uri| self.workspace.code_lenses(uri))
                    .unwrap_or_default();
                let val = serde_json::to_value(res).unwrap_or(json!([]));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "textDocument/codeAction" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .and_then(|uri| {
                        let range: Range =
                            serde_json::from_value(params.get("range")?.clone()).ok()?;
                        Some(self.workspace.code_actions(uri, range))
                    })
                    .unwrap_or_default();
                let val = serde_json::to_value(res).unwrap_or(json!([]));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "textDocument/inlayHint" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .and_then(|uri| {
                        let range: Range =
                            serde_json::from_value(params.get("range")?.clone()).ok()?;
                        Some(self.workspace.inlay_hints(uri, range))
                    })
                    .unwrap_or_default();
                let val = serde_json::to_value(res).unwrap_or(json!([]));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "textDocument/semanticTokens/full" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .map_or(
                        roc_forge_lsp_core::protocol::SemanticTokens { data: Vec::new() },
                        |uri| self.workspace.semantic_tokens(uri),
                    );
                let val = serde_json::to_value(res).unwrap_or(json!({ "data": [] }));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }

            // --- Custom `rocForge/*` IDE Execution & Preview RPCs ---
            "rocForge/runTests" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("file:///untitled.roc");
                let source = params
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.workspace.document(uri).map(|d| d.text.clone()))
                    .unwrap_or_default();
                let report = run_document_tests(uri, &source);
                let val = serde_json::to_value(report).unwrap_or(Value::Null);
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "rocForge/runUdf" => {
                let resp = match serde_json::from_value::<RunUdfRequest>(params) {
                    Ok(req) => self.rt.block_on(run_udf_in_datafusion(&req)),
                    Err(e) => json!({ "ok": false, "error": format!("invalid runUdf request: {e}") }),
                };
                return (id.as_ref().map(|i| jsonrpc_ok(i, &resp)), notifications);
            }
            "rocForge/compileSqlPreview" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let dialect = params
                    .get("dialect")
                    .and_then(Value::as_str)
                    .unwrap_or("datafusion");
                let preview = self.workspace.compile_sql_preview(uri, dialect);
                let val = serde_json::to_value(preview).unwrap_or(Value::Null);
                return (id.as_ref().map(|i| jsonrpc_ok(i, &val)), notifications);
            }
            "rocForge/executeSql" => {
                let sql = params.get("sql").and_then(Value::as_str).unwrap_or("");
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(500);
                let parquet_tables: BTreeMap<String, String> = params
                    .get("tables")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let resp = self
                    .rt
                    .block_on(execute_local_sql(sql, &parquet_tables, limit));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &resp)), notifications);
            }
            "rocForge/runFlow" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let source = params
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.workspace.document(uri).map(|d| d.text.clone()))
                    .unwrap_or_default();
                let entrypoint = params
                    .get("entrypoint")
                    .and_then(Value::as_str)
                    .unwrap_or("main");
                let env = params.get("env").and_then(Value::as_str).unwrap_or("dev");
                let principal = params
                    .get("principal")
                    .and_then(Value::as_str)
                    .unwrap_or("dev_user");
                notifications.push(jsonrpc_notification(
                    "rocForge/flowEvent",
                    &json!({
                        "phase": "started",
                        "entrypoint": entrypoint,
                        "env": env,
                        "principal": principal,
                    }),
                ));
                let raw_params = params.get("params_json").or_else(|| params.get("params"));
                let raw_flow_input = params
                    .get("flow_input_json")
                    .or_else(|| params.get("flow_input"));
                let result = run_local_flow(
                    &source,
                    entrypoint,
                    env,
                    principal,
                    raw_params,
                    raw_flow_input,
                );
                notifications.push(jsonrpc_notification(
                    "rocForge/flowEvent",
                    &json!({
                        "phase": if result.get("ok").and_then(Value::as_bool).unwrap_or(false) { "completed" } else { "failed" },
                        "entrypoint": entrypoint,
                        "result": result,
                    }),
                ));
                return (id.as_ref().map(|i| jsonrpc_ok(i, &result)), notifications);
            }
            "rocForge/registerCatalogSchema" => {
                if let Some(schemas) = params.get("schemas").and_then(Value::as_object) {
                    for (table, cols) in schemas {
                        let col_vec: Vec<String> = cols
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect();
                        self.workspace.register_catalog_schema(table.clone(), col_vec);
                    }
                }
                let ok_val = json!({ "ok": true });
                return (id.as_ref().map(|i| jsonrpc_ok(i, &ok_val)), notifications);
            }
            "rocForge/executeFlightSql" => {
                let resp = match serde_json::from_value::<ExecuteFlightSqlRequest>(params) {
                    Ok(req) => self.rt.block_on(execute_flight_sql(&req)),
                    Err(e) => json!({ "ok": false, "error": format!("invalid executeFlightSql request: {e}") }),
                };
                return (id.as_ref().map(|i| jsonrpc_ok(i, &resp)), notifications);
            }
            "rocForge/flightDoAction" => {
                let resp = match serde_json::from_value::<FlightDoActionRequest>(params) {
                    Ok(req) => self.rt.block_on(execute_flight_do_action(&req)),
                    Err(e) => json!({ "ok": false, "error": format!("invalid flightDoAction request: {e}") }),
                };
                return (id.as_ref().map(|i| jsonrpc_ok(i, &resp)), notifications);
            }
            "rocForge/listCapabilities" => {
                let res = json!({
                    "server": "roc-forge-lsp",
                    "version": env!("CARGO_PKG_VERSION"),
                    "datafusion": true,
                    "direct_wasm": true,
                    "flight_client": true,
                    "extensions": self.workspace.extensions(),
                });
                return (id.as_ref().map(|i| jsonrpc_ok(i, &res)), notifications);
            }
            "rocForge/inspectArtifacts" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                if let Some(text) = params.get("source").and_then(Value::as_str) {
                    let _ = self.workspace.upsert_document(uri, text);
                }
                let res = self.workspace.document(uri).map_or_else(
                    || json!({ "models": [], "udfs": [], "flows": [], "unit_tests": [], "expect_count": 0 }),
                    |doc| {
                        let idx = &doc.parsed.line_index;
                        let models: Vec<Value> = doc
                            .domain
                            .models
                            .iter()
                            .map(|m| {
                                let p = idx.position(&doc.text, m.span.start);
                                json!({
                                    "name": m.name,
                                    "materialization": m.materialization.as_deref().unwrap_or("view"),
                                    "line": p.line,
                                    "refs": m.refs,
                                })
                            })
                            .collect();
                        let udfs: Vec<Value> = doc
                            .domain
                            .udfs
                            .iter()
                            .map(|u| {
                                let p = idx.position(&doc.text, u.span.start);
                                json!({ "name": u.name, "kind": u.kind, "line": p.line })
                            })
                            .collect();
                        let flows: Vec<Value> = doc
                            .domain
                            .flows
                            .iter()
                            .map(|f| {
                                let p = idx.position(&doc.text, f.span.start);
                                json!({
                                    "name": f.binding_name,
                                    "steps": f.step_names.len(),
                                    "has_hitl": f.has_hitl_gate,
                                    "line": p.line,
                                })
                            })
                            .collect();
                        let unit_tests: Vec<Value> = doc
                            .domain
                            .unit_tests
                            .iter()
                            .map(|t| {
                                let p = idx.position(&doc.text, t.span.start);
                                json!({ "name": t.test_name, "line": p.line })
                            })
                            .collect();
                        let entrypoints = inspect_entrypoint_params(&doc.text);
                        json!({
                            "uri": uri,
                            "models": models,
                            "udfs": udfs,
                            "flows": flows,
                            "unit_tests": unit_tests,
                            "entrypoints": entrypoints,
                            "expect_count": doc.domain.expect_spans.len(),
                        })
                    },
                );
                return (id.as_ref().map(|i| jsonrpc_ok(i, &res)), notifications);
            }
            _ => {
                if let Some(req_id) = id.as_ref() {
                    return (
                        Some(jsonrpc_err(req_id, -32601, format!("method not found: {method}"))),
                        notifications,
                    );
                }
            }
        }
        (None, notifications)
    }
}

fn extract_uri_pos(params: &Value) -> Option<(&str, Position)> {
    let uri = params.pointer("/textDocument/uri").and_then(Value::as_str)?;
    let pos: Position = serde_json::from_value(params.get("position")?.clone()).ok()?;
    Some((uri, pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_server_handles_initialize_diagnostics_udf_parity_and_live_datafusion_sql_unit_tests() {
        let mut server = LspServer::new().expect("server");

        // 1. Initialize handshake.
        let (resp, _) = server.handle_message("initialize", Some(&json!(1)), json!({}));
        let init = resp.expect("init response");
        assert_eq!(init["result"]["serverInfo"]["name"], "roc-forge-lsp");

        // 2. Open document with live DataFusion Model.unit_test expect!
        let src = r#"
expect {
    m = Model.define("stg_pnl", {
        query: Sql.query("SELECT desk, SUM(pnl) AS total_pnl FROM ref.raw_pnl GROUP BY desk"),
        materialization: "table",
        target: "stg_pnl",
    })
    res = Model.unit_test(m, {
        name: "sums_by_desk",
        fixtures: [
            {
                input: "ref.raw_pnl",
                column_types: { pnl: "DOUBLE" },
                rows: [
                    { desk: "rates", pnl: 10.0 },
                    { desk: "rates", pnl: 15.0 },
                ],
            },
        ],
        expected: [
            { desk: "rates", total_pnl: 25.0 },
        ],
    })
    match res {
        Ok(out) => out.passed
        Err(_) => False
    }
}
"#;
        let (_, notifs) = server.handle_message(
            "textDocument/didOpen",
            None,
            json!({ "textDocument": { "uri": "file:///ws/Pnl.roc", "text": src } }),
        );
        assert_eq!(notifs.len(), 1);
        assert_eq!(notifs[0]["method"], "textDocument/publishDiagnostics");

        // 3. Execute rocForge/runTests live in DataFusion 56!
        let (test_resp, _) = server.handle_message(
            "rocForge/runTests",
            Some(&json!(2)),
            json!({ "uri": "file:///ws/Pnl.roc" }),
        );
        let test_res = &test_resp.expect("runTests")["result"];
        assert_eq!(test_res["passed"], 1, "expected DataFusion unit test to pass: {test_res}");
        assert_eq!(test_res["failed"], 0);

        // 4. Execute rocForge/runUdf comparing Eval vs DirectWasm in DataFusion 56!
        let udf_src = "fee : F64 -> F64\nfee = |x| x * 0.005\n";
        let (udf_resp, _) = server.handle_message(
            "rocForge/runUdf",
            Some(&json!(3)),
            json!({
                "sql_name": "roc_ide_fee",
                "roc_fn": "fee",
                "source": udf_src,
                "engine": "CompareAll",
                "params": ["Float64"],
                "return_type": "Float64",
                "sample_sql": "SELECT roc_ide_fee(200.0) AS fee_usd",
            }),
        );
        let udf_res = &udf_resp.expect("runUdf")["result"];
        assert_eq!(udf_res["ok"], true, "expected Eval vs DirectWasm parity: {udf_res}");
        assert_eq!(udf_res["results"].as_array().map(Vec::len), Some(2));
    }
}
