#![forbid(unsafe_code)]
//! Native Apache Arrow Flight & Flight SQL gRPC client for `roc-forge-lsp`.
//!
//! Enables VS Code (and Coder Remote workspaces) to execute governed SQL queries and
//! `DoAction` RPCs (`meta_catalog.list_routines`, `exec_procedure`, `health`) against
//! `semantic-flight-svc` (`:50051` or internal cluster DNS) using short-lived Ed25519
//! Bearer JWTs minted via MCP — with zero Node.js native gRPC addons!

use std::time::Instant;

use arrow_flight::sql::client::FlightSqlServiceClient;
use arrow_flight::{Action, FlightClient};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tonic::transport::Endpoint;

/// Request payload for `rocForge/executeFlightSql`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteFlightSqlRequest {
    pub endpoint: String,
    pub sql: String,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub principal_header: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

const fn default_limit() -> usize {
    500
}

/// Request payload for `rocForge/flightDoAction`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlightDoActionRequest {
    pub endpoint: String,
    pub action_type: String,
    #[serde(default)]
    pub body_json: Value,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub principal_header: Option<String>,
}

/// Executes a Flight SQL query (`CommandStatementQuery` -> `DoGet`) and returns paginated JSON rows.
pub async fn execute_flight_sql(req: &ExecuteFlightSqlRequest) -> Value {
    let t0 = Instant::now();
    let endpoint_url = normalize_grpc_endpoint(&req.endpoint);
    let channel = match Endpoint::from_shared(endpoint_url.clone())
        .map_err(|e| format!("invalid Flight endpoint `{endpoint_url}`: {e}"))
    {
        Ok(ep) => match ep.connect().await {
            Ok(ch) => ch,
            Err(e) => {
                return json!({
                    "ok": false,
                    "endpoint": endpoint_url,
                    "error": format!("failed to connect to Arrow Flight gRPC endpoint: {e}"),
                });
            }
        },
        Err(msg) => return json!({ "ok": false, "error": msg }),
    };

    let mut sql_client = FlightSqlServiceClient::new(channel);
    if let Some(tok) = req.bearer_token.as_deref().filter(|s| !s.is_empty()) {
        sql_client.set_header("authorization", format!("Bearer {tok}"));
    }
    if let Some(p) = req.principal_header.as_deref().filter(|s| !s.is_empty()) {
        sql_client.set_header("x-portico-principal", p);
    }

    let flight_info = match sql_client.execute(req.sql.clone(), None).await {
        Ok(info) => info,
        Err(e) => {
            return json!({
                "ok": false,
                "endpoint": endpoint_url,
                "error": format!("Flight SQL execute failed: {e}"),
            });
        }
    };

    let mut all_rows: Vec<Value> = Vec::new();
    let max_rows = req.limit.max(1);
    let mut columns: Vec<String> = Vec::new();

    for ep in flight_info.endpoint {
        let Some(ticket) = ep.ticket else {
            continue;
        };
        let stream = match sql_client.do_get(ticket).await {
            Ok(s) => s,
            Err(e) => {
                return json!({
                    "ok": false,
                    "endpoint": endpoint_url,
                    "error": format!("Flight DoGet failed: {e}"),
                });
            }
        };
        let batches = match stream.try_collect::<Vec<_>>().await {
            Ok(b) => b,
            Err(e) => {
                return json!({
                    "ok": false,
                    "endpoint": endpoint_url,
                    "error": format!("Flight stream decode failed: {e}"),
                });
            }
        };
        for batch in batches {
            if columns.is_empty() {
                columns = batch
                    .schema()
                    .fields()
                    .iter()
                    .map(|f| f.name().clone())
                    .collect();
            }
            let mut buf = Vec::new();
            {
                let mut writer = arrow_json_58::ArrayWriter::new(&mut buf);
                if let Err(e) = writer.write(&batch).and_then(|()| writer.finish()) {
                    return json!({
                        "ok": false,
                        "error": format!("Arrow JSON encode failed: {e}"),
                    });
                }
            }
            if !buf.is_empty()
                && let Ok(mut rows) = serde_json::from_slice::<Vec<Value>>(&buf)
            {
                let remaining = max_rows.saturating_sub(all_rows.len());
                rows.truncate(remaining);
                all_rows.extend(rows);
            }
            if all_rows.len() >= max_rows {
                break;
            }
        }
        if all_rows.len() >= max_rows {
            break;
        }
    }

    json!({
        "ok": true,
        "endpoint": endpoint_url,
        "columns": columns,
        "row_count": all_rows.len(),
        "elapsed_us": u64::try_from(t0.elapsed().as_micros()).unwrap_or(0),
        "rows": all_rows,
    })
}

/// Executes an Arrow Flight `DoAction` RPC (e.g. `meta_catalog.list_routines`, `exec_procedure`, `health`).
pub async fn execute_flight_do_action(req: &FlightDoActionRequest) -> Value {
    let endpoint_url = normalize_grpc_endpoint(&req.endpoint);
    let channel = match Endpoint::from_shared(endpoint_url.clone())
        .map_err(|e| format!("invalid Flight endpoint `{endpoint_url}`: {e}"))
    {
        Ok(ep) => match ep.connect().await {
            Ok(ch) => ch,
            Err(e) => {
                return json!({
                    "ok": false,
                    "endpoint": endpoint_url,
                    "error": format!("failed to connect to Arrow Flight gRPC endpoint: {e}"),
                });
            }
        },
        Err(msg) => return json!({ "ok": false, "error": msg }),
    };

    let mut client = FlightClient::new(channel);
    if let Some(tok) = req.bearer_token.as_deref().filter(|s| !s.is_empty()) {
        let _ = client.add_header("authorization", &format!("Bearer {tok}"));
    }
    if let Some(p) = req.principal_header.as_deref().filter(|s| !s.is_empty()) {
        let _ = client.add_header("x-portico-principal", p);
    }

    let body = serde_json::to_vec(&req.body_json).unwrap_or_default();
    let action = Action::new(req.action_type.clone(), body);
    match client.do_action(action).await {
        Ok(stream) => match stream.try_collect::<Vec<_>>().await {
            Ok(results) => {
                let parsed: Vec<Value> = results
                    .into_iter()
                    .map(|bytes| {
                        serde_json::from_slice::<Value>(&bytes)
                            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
                    })
                    .collect();
                json!({
                    "ok": true,
                    "action": req.action_type,
                    "results": parsed,
                })
            }
            Err(e) => json!({ "ok": false, "error": format!("DoAction stream error: {e}") }),
        },
        Err(e) => json!({ "ok": false, "error": format!("DoAction RPC failed: {e}") }),
    }
}

fn normalize_grpc_endpoint(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("grpc://") {
        format!("http://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("grpcs://") {
        format!("https://{rest}")
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_grpc_and_bare_endpoints_cleanly() {
        assert_eq!(
            normalize_grpc_endpoint("grpc://127.0.0.1:50051"),
            "http://127.0.0.1:50051"
        );
        assert_eq!(
            normalize_grpc_endpoint("grpcs://flight.dxp.svc.cluster.local:50051"),
            "https://flight.dxp.svc.cluster.local:50051"
        );
        assert_eq!(
            normalize_grpc_endpoint("127.0.0.1:50051"),
            "http://127.0.0.1:50051"
        );
    }
}
