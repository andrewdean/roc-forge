#![forbid(unsafe_code)]
//! `wasm32-unknown-unknown`-clean LSP `WebWorker` & zero-IPC Webview SQL/Lineage bridge.
//!
//! Exposes a single stateful [`WasmLspBridge`] that processes standard LSP 3.17 JSON-RPC
//! messages plus `rocForge/compileSqlPreview` and `rocForge/evalPurePreview` without any OS,
//! filesystem, or native runtime dependencies — ideal for `vscode.dev` and in-Webview previews.

use roc_forge_lsp_core::protocol::{Position, Range};
use roc_forge_lsp_core::{WorkspaceState, server_capabilities_json};
use serde_json::{Value, json};

/// Stateful browser/WebWorker LSP bridge backed purely by [`WorkspaceState`].
#[derive(Debug, Default)]
pub struct WasmLspBridge {
    workspace: WorkspaceState,
}

impl WasmLspBridge {
    /// Creates a new `WasmLspBridge`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            workspace: WorkspaceState::new(),
        }
    }

    /// Processes a single JSON-RPC 2.0 request/notification string and returns a JSON array
    /// of outgoing JSON-RPC messages (responses and/or `publishDiagnostics` notifications).
    #[must_use]
    pub fn handle_jsonrpc(&mut self, raw_json: &str) -> String {
        let Ok(msg) = serde_json::from_str::<Value>(raw_json) else {
            return json!([{
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": "parse error" }
            }])
            .to_string();
        };
        let out = self.handle_value(&msg);
        Value::Array(out).to_string()
    }

    /// Processes a parsed JSON-RPC 2.0 message and returns zero or more outgoing messages.
    #[must_use]
    pub fn handle_value(&mut self, msg: &Value) -> Vec<Value> {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let mut out = Vec::new();

        let ok = |id: Option<Value>, result: Value, out: &mut Vec<Value>| {
            if let Some(i) = id {
                out.push(json!({ "jsonrpc": "2.0", "id": i, "result": result }));
            }
        };

        match method {
            "initialize" => ok(
                id,
                json!({
                    "capabilities": server_capabilities_json(),
                    "serverInfo": {
                        "name": "roc-forge-lsp-wasm",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
                &mut out,
            ),
            "shutdown" => ok(id, Value::Null, &mut out),
            "textDocument/didOpen" => {
                if let Some(td) = params.get("textDocument")
                    && let (Some(uri), Some(text)) = (
                        td.get("uri").and_then(Value::as_str),
                        td.get("text").and_then(Value::as_str),
                    )
                {
                    let diags = self.workspace.upsert_document(uri, text);
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": { "uri": uri, "diagnostics": diags }
                    }));
                }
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
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": { "uri": uri, "diagnostics": diags }
                    }));
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) {
                    self.workspace.remove_document(uri);
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": { "uri": uri, "diagnostics": [] }
                    }));
                }
            }
            "textDocument/hover" => {
                let res = extract_uri_pos(&params)
                    .and_then(|(u, p)| self.workspace.hover(u, p))
                    .map_or(Value::Null, |h| serde_json::to_value(h).unwrap_or(Value::Null));
                ok(id, res, &mut out);
            }
            "textDocument/completion" => {
                let res = extract_uri_pos(&params)
                    .map(|(u, p)| self.workspace.completions(u, p))
                    .unwrap_or_default();
                ok(id, serde_json::to_value(res).unwrap_or(json!([])), &mut out);
            }
            "textDocument/signatureHelp" => {
                let res = extract_uri_pos(&params)
                    .and_then(|(u, p)| self.workspace.signature_help(u, p))
                    .map_or(Value::Null, |s| serde_json::to_value(s).unwrap_or(Value::Null));
                ok(id, res, &mut out);
            }
            "textDocument/definition" => {
                let res = extract_uri_pos(&params)
                    .and_then(|(u, p)| self.workspace.goto_definition(u, p))
                    .map_or(Value::Null, |l| serde_json::to_value(l).unwrap_or(Value::Null));
                ok(id, res, &mut out);
            }
            "textDocument/references" => {
                let res = extract_uri_pos(&params)
                    .map(|(u, p)| self.workspace.references(u, p))
                    .unwrap_or_default();
                ok(id, serde_json::to_value(res).unwrap_or(json!([])), &mut out);
            }
            "textDocument/documentSymbol" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .map(|u| self.workspace.document_symbols(u))
                    .unwrap_or_default();
                ok(id, serde_json::to_value(res).unwrap_or(json!([])), &mut out);
            }
            "textDocument/codeLens" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .map(|u| self.workspace.code_lenses(u))
                    .unwrap_or_default();
                ok(id, serde_json::to_value(res).unwrap_or(json!([])), &mut out);
            }
            "textDocument/codeAction" => {
                let res = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .and_then(|u| {
                        let range: Range =
                            serde_json::from_value(params.get("range")?.clone()).ok()?;
                        Some(self.workspace.code_actions(u, range))
                    })
                    .unwrap_or_default();
                ok(id, serde_json::to_value(res).unwrap_or(json!([])), &mut out);
            }
            "rocForge/compileSqlPreview" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let dialect = params
                    .get("dialect")
                    .and_then(Value::as_str)
                    .unwrap_or("datafusion");
                let preview = self.workspace.compile_sql_preview(uri, dialect);
                ok(id, serde_json::to_value(preview).unwrap_or(Value::Null), &mut out);
            }
            "rocForge/evalPurePreview" => {
                let source = params.get("source").and_then(Value::as_str).unwrap_or("");
                let entry = params
                    .get("entrypoint")
                    .and_then(Value::as_str)
                    .unwrap_or("main");
                let res = self.workspace.eval_pure_preview(source, entry);
                ok(id, serde_json::to_value(res).unwrap_or(Value::Null), &mut out);
            }
            _ => {
                if let Some(i) = id {
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "id": i,
                        "error": { "code": -32601, "message": format!("unsupported method in wasm lsp: {method}") }
                    }));
                }
            }
        }
        out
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
    fn wasm_bridge_handles_lsp_and_zero_ipc_sql_and_pure_eval_previews() {
        let mut bridge = WasmLspBridge::new();
        let init_raw = bridge.handle_jsonrpc(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
        assert!(init_raw.contains("roc-forge-lsp-wasm"));

        let open_msgs = bridge.handle_value(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": "file:///web/Demo.roc",
                    "text": "m = Model.define({ name: \"m1\", materialization: \"table\", sql: \"SELECT 1 AS a\" })\n"
                }
            }
        }));
        assert_eq!(open_msgs.len(), 1);
        assert_eq!(open_msgs[0]["params"]["diagnostics"], json!([]));

        let preview = bridge.handle_value(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "rocForge/compileSqlPreview",
            "params": { "uri": "file:///web/Demo.roc", "dialect": "databricks" }
        }));
        assert_eq!(preview[0]["result"]["dialect"], "databricks");
        assert_eq!(preview[0]["result"]["models_compiled"].as_array().map(Vec::len), Some(1));

        let eval_res = bridge.handle_value(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "rocForge/evalPurePreview",
            "params": { "source": "calc = |_| 6 * 7\n", "entrypoint": "calc" }
        }));
        assert_eq!(eval_res[0]["result"]["ok"], true);
    }
}
