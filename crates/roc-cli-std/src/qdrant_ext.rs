//! Opt-in Qdrant vector database [`ScriptExtension`] exposing `Qdrant.*` (11 functions)
//! over Qdrant's official REST API (`:6333`) under `#![forbid(unsafe_code)]`.
//!
//! Reads optional `QDRANT_API_KEY` from the environment for authenticated clusters.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};
use serde_json::{Value, json};

/// Opt-in Qdrant vector search extension (`Qdrant.*`, 11 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct QdrantExtension;

impl ScriptExtension for QdrantExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("health", "Check Qdrant server health (`/healthz`)"),
            ("collections", "List collection names in a Qdrant instance"),
            (
                "collection_info",
                "Inspect collection status, points_count, vector_size, and distance metric",
            ),
            (
                "create_collection",
                "Create a Qdrant vector collection (`base_url, name, vector_size, distance`)",
            ),
            ("delete_collection", "Delete a Qdrant collection by name"),
            (
                "upsert",
                "Upsert vector points `[{ id, vector, payload }]` into a collection (`wait=true`)",
            ),
            (
                "search",
                "Nearest-neighbor vector search returning `[{ id, score, payload }]`",
            ),
            (
                "search_filtered",
                "Payload-filtered nearest-neighbor vector search (`filter_json` is Qdrant filter JSON)",
            ),
            (
                "scroll",
                "Scroll stored points (with payloads) from a Qdrant collection",
            ),
            ("count", "Count exact number of points in a Qdrant collection"),
            (
                "delete_points",
                "Delete points by list of IDs from a Qdrant collection",
            ),
        ];
        ExtensionMeta {
            name: "qdrant".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description:
                "Async Qdrant vector database scripting (collections, upsert, filtered ANN search, scroll, count)"
                    .to_owned(),
            modules: vec!["Qdrant".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Qdrant".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Qdrant", "health", |_ctx, args| {
            let base = arg_str(args, 0);
            Ok(res_to_sv(qdrant_health(&base).map(ScriptValue::Bool)))
        });

        reg.register("Qdrant", "collections", |_ctx, args| {
            let base = arg_str(args, 0);
            Ok(res_to_sv(qdrant_collections(&base).map(|names| {
                ScriptValue::list(names.into_iter().map(ScriptValue::str).collect())
            })))
        });

        reg.register("Qdrant", "collection_info", |_ctx, args| {
            let base = arg_str(args, 0);
            let name = arg_str(args, 1);
            Ok(res_to_sv(qdrant_collection_info(&base, &name)))
        });

        reg.register("Qdrant", "create_collection", |_ctx, args| {
            let base = arg_str(args, 0);
            let name = arg_str(args, 1);
            let vector_size = arg_u64(args, 2);
            let distance = arg_str(args, 3);
            Ok(res_to_sv(
                qdrant_create_collection(&base, &name, vector_size, &distance)
                    .map(ScriptValue::Bool),
            ))
        });

        reg.register("Qdrant", "delete_collection", |_ctx, args| {
            let base = arg_str(args, 0);
            let name = arg_str(args, 1);
            Ok(res_to_sv(
                qdrant_delete_collection(&base, &name).map(ScriptValue::Bool),
            ))
        });

        reg.register("Qdrant", "upsert", |_ctx, args| {
            let base = arg_str(args, 0);
            let collection = arg_str(args, 1);
            let points = args.get(2).cloned().unwrap_or_else(|| ScriptValue::list(vec![]));
            Ok(res_to_sv(
                qdrant_upsert(&base, &collection, &points).map(ScriptValue::U64),
            ))
        });

        reg.register("Qdrant", "search", |_ctx, args| {
            let base = arg_str(args, 0);
            let collection = arg_str(args, 1);
            let vector = parse_f64_vec(args.get(2));
            let limit = arg_u64_or(args, 3, 10);
            Ok(res_to_sv(qdrant_search(
                &base,
                &collection,
                &vector,
                None,
                limit,
            )))
        });

        reg.register("Qdrant", "search_filtered", |_ctx, args| {
            let base = arg_str(args, 0);
            let collection = arg_str(args, 1);
            let vector = parse_f64_vec(args.get(2));
            let filter_raw = arg_str(args, 3);
            let limit = arg_u64_or(args, 4, 10);
            let filter = if filter_raw.trim().is_empty() {
                None
            } else {
                match serde_json::from_str::<Value>(&filter_raw) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        return Ok(ScriptValue::err(ScriptValue::str(format!(
                            "Qdrant.search_filtered invalid filter_json: {e}"
                        ))));
                    }
                }
            };
            Ok(res_to_sv(qdrant_search(
                &base,
                &collection,
                &vector,
                filter,
                limit,
            )))
        });

        reg.register("Qdrant", "scroll", |_ctx, args| {
            let base = arg_str(args, 0);
            let collection = arg_str(args, 1);
            let limit = arg_u64_or(args, 2, 20);
            Ok(res_to_sv(qdrant_scroll(&base, &collection, limit)))
        });

        reg.register("Qdrant", "count", |_ctx, args| {
            let base = arg_str(args, 0);
            let collection = arg_str(args, 1);
            Ok(res_to_sv(
                qdrant_count(&base, &collection).map(ScriptValue::U64),
            ))
        });

        reg.register("Qdrant", "delete_points", |_ctx, args| {
            let base = arg_str(args, 0);
            let collection = arg_str(args, 1);
            let ids = args.get(2).cloned().unwrap_or_else(|| ScriptValue::list(vec![]));
            Ok(res_to_sv(
                qdrant_delete_points(&base, &collection, &ids).map(ScriptValue::Bool),
            ))
        });

        Ok(())
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .build()
        .map_err(|e| format!("qdrant http client: {e}"))
}

fn apply_auth(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    if let Ok(key) = std::env::var("QDRANT_API_KEY")
        && !key.is_empty()
    {
        return req.header("api-key", key);
    }
    req
}

fn clean_base(base: &str) -> &str {
    base.trim_end_matches('/')
}

async fn send_json(req: reqwest::RequestBuilder, label: &str) -> Result<Value, String> {
    let resp = apply_auth(req)
        .send()
        .await
        .map_err(|e| format!("qdrant {label}: {e}"))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("qdrant {label} read body: {e}"))?;
    if !status.is_success() {
        return Err(format!("qdrant {label} HTTP {status}: {text}"));
    }
    serde_json::from_str::<Value>(&text)
        .map_err(|e| format!("qdrant {label} parse JSON: {e} (body: {text})"))
}

fn qdrant_health(base: &str) -> Result<bool, String> {
    let url = format!("{}/healthz", clean_base(base));
    crate::runtime().block_on(async {
        let client = http_client()?;
        let resp = apply_auth(client.get(&url))
            .send()
            .await
            .map_err(|e| format!("qdrant health `{url}`: {e}"))?;
        Ok(resp.status().is_success())
    })
}

fn qdrant_collections(base: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/collections", clean_base(base));
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.get(&url), "collections").await?;
        let names = body
            .pointer("/result/collections")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("name").and_then(Value::as_str).map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        Ok(names)
    })
}

fn qdrant_collection_info(base: &str, name: &str) -> Result<ScriptValue, String> {
    let url = format!("{}/collections/{name}", clean_base(base));
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.get(&url), "collection_info").await?;
        let res = body.get("result").cloned().unwrap_or(Value::Null);
        let status = res
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let points_count = res.get("points_count").and_then(Value::as_u64).unwrap_or(0);
        let vector_size = res
            .pointer("/config/params/vectors/size")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let distance = res
            .pointer("/config/params/vectors/distance")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Ok(record([
            ("name", ScriptValue::str(name)),
            ("status", ScriptValue::str(status)),
            ("points_count", ScriptValue::U64(points_count)),
            ("vector_size", ScriptValue::U64(vector_size)),
            ("distance", ScriptValue::str(distance)),
        ]))
    })
}

fn qdrant_create_collection(
    base: &str,
    name: &str,
    vector_size: u64,
    distance: &str,
) -> Result<bool, String> {
    let dist = match distance.to_ascii_lowercase().as_str() {
        "" | "cosine" => "Cosine",
        "euclid" | "l2" => "Euclid",
        "dot" => "Dot",
        "manhattan" | "l1" => "Manhattan",
        other => {
            return Err(format!(
                "Qdrant.create_collection: unsupported distance `{other}` (Cosine, Euclid, Dot, Manhattan)"
            ));
        }
    };
    let url = format!("{}/collections/{name}", clean_base(base));
    let payload = json!({
        "vectors": {
            "size": vector_size,
            "distance": dist
        }
    });
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.put(&url).json(&payload), "create_collection").await?;
        Ok(body.get("result").and_then(Value::as_bool).unwrap_or(true))
    })
}

fn qdrant_delete_collection(base: &str, name: &str) -> Result<bool, String> {
    let url = format!("{}/collections/{name}", clean_base(base));
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.delete(&url), "delete_collection").await?;
        Ok(body.get("result").and_then(Value::as_bool).unwrap_or(true))
    })
}

fn qdrant_upsert(base: &str, collection: &str, points_sv: &ScriptValue) -> Result<u64, String> {
    let points_json = points_sv.to_json();
    let count = points_json
        .as_array()
        .map_or(0, |a| u64::try_from(a.len()).unwrap_or(0));
    let url = format!("{}/collections/{collection}/points?wait=true", clean_base(base));
    let payload = json!({ "points": points_json });
    crate::runtime().block_on(async {
        let client = http_client()?;
        let _ = send_json(client.put(&url).json(&payload), "upsert").await?;
        Ok(count)
    })
}

fn qdrant_search(
    base: &str,
    collection: &str,
    vector: &[f64],
    filter: Option<Value>,
    limit: u64,
) -> Result<ScriptValue, String> {
    let url = format!(
        "{}/collections/{collection}/points/search",
        clean_base(base)
    );
    let mut payload = json!({
        "vector": vector,
        "limit": limit,
        "with_payload": true
    });
    if let Some(f) = filter
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("filter".to_owned(), f);
    }
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.post(&url).json(&payload), "search").await?;
        let hits = body
            .get("result")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        let id = item.get("id").cloned().map_or(ScriptValue::Unit, json_to_sv);
                        let score = item.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                        let pl = item
                            .get("payload")
                            .cloned()
                            .map_or(ScriptValue::Unit, json_to_sv);
                        record([
                            ("id", id),
                            ("score", ScriptValue::F64(score)),
                            ("payload", pl),
                        ])
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ScriptValue::list(hits))
    })
}

fn qdrant_scroll(base: &str, collection: &str, limit: u64) -> Result<ScriptValue, String> {
    let url = format!(
        "{}/collections/{collection}/points/scroll",
        clean_base(base)
    );
    let payload = json!({
        "limit": limit,
        "with_payload": true,
        "with_vector": false
    });
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.post(&url).json(&payload), "scroll").await?;
        let points = body
            .pointer("/result/points")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        let id = item.get("id").cloned().map_or(ScriptValue::Unit, json_to_sv);
                        let pl = item
                            .get("payload")
                            .cloned()
                            .map_or(ScriptValue::Unit, json_to_sv);
                        record([("id", id), ("payload", pl)])
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ScriptValue::list(points))
    })
}

fn qdrant_count(base: &str, collection: &str) -> Result<u64, String> {
    let url = format!("{}/collections/{collection}/points/count", clean_base(base));
    let payload = json!({ "exact": true });
    crate::runtime().block_on(async {
        let client = http_client()?;
        let body = send_json(client.post(&url).json(&payload), "count").await?;
        Ok(body
            .pointer("/result/count")
            .and_then(Value::as_u64)
            .unwrap_or(0))
    })
}

fn qdrant_delete_points(
    base: &str,
    collection: &str,
    ids_sv: &ScriptValue,
) -> Result<bool, String> {
    let url = format!(
        "{}/collections/{collection}/points/delete?wait=true",
        clean_base(base)
    );
    let payload = json!({ "points": ids_sv.to_json() });
    crate::runtime().block_on(async {
        let client = http_client()?;
        let _ = send_json(client.post(&url).json(&payload), "delete_points").await?;
        Ok(true)
    })
}

// ===========================================================================
// Helpers
// ===========================================================================

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    match args.get(idx) {
        Some(ScriptValue::Str(s)) => s.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn arg_u64(args: &[ScriptValue], idx: usize) -> u64 {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn arg_u64_or(args: &[ScriptValue], idx: usize, default: u64) -> u64 {
    let v = arg_u64(args, idx);
    if v == 0 { default } else { v }
}

fn parse_f64_vec(arg: Option<&ScriptValue>) -> Vec<f64> {
    let Some(ScriptValue::List(items)) = arg else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            ScriptValue::F64(f) => Some(*f),
            #[allow(clippy::cast_precision_loss)]
            ScriptValue::I64(i) => Some(*i as f64),
            #[allow(clippy::cast_precision_loss)]
            ScriptValue::U64(u) => Some(*u as f64),
            _ => None,
        })
        .collect()
}

fn json_to_sv(val: Value) -> ScriptValue {
    match val {
        Value::Null => ScriptValue::Unit,
        Value::Bool(b) => ScriptValue::Bool(b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                ScriptValue::I64(i)
            } else if let Some(u) = n.as_u64() {
                ScriptValue::U64(u)
            } else {
                ScriptValue::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => ScriptValue::str(s),
        Value::Array(arr) => ScriptValue::list(arr.into_iter().map(json_to_sv).collect()),
        Value::Object(obj) => {
            let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
            for (k, v) in obj {
                map.insert(Arc::from(k), json_to_sv(v));
            }
            ScriptValue::record(map)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn qdrant_extension_roundtrips_against_mock_rest_server() {
        let base_url = crate::runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("local addr");
            tokio::spawn(async move {
                for _ in 0..5 {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.contains("/healthz") {
                        r#"{"status":"ok"}"#
                    } else if first_line.starts_with("PUT /collections/assets?")
                        || first_line.starts_with("PUT /collections/assets ")
                    {
                        r#"{"result":true,"status":"ok"}"#
                    } else if first_line.contains("/points/search") {
                        r#"{"result":[{"id":1,"score":0.99,"payload":{"asset":"trades_10m"}}],"status":"ok"}"#
                    } else if first_line.contains("/points/count") {
                        r#"{"result":{"count":1},"status":"ok"}"#
                    } else {
                        r#"{"result":{"collections":[{"name":"assets"}]},"status":"ok"}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });
            format!("http://{addr}")
        });

        assert!(qdrant_health(&base_url).expect("health"));
        assert!(
            qdrant_create_collection(&base_url, "assets", 4, "Cosine").expect("create_collection")
        );
        let cols = qdrant_collections(&base_url).expect("collections");
        assert_eq!(cols, vec!["assets"]);

        let hits = qdrant_search(&base_url, "assets", &[0.5, 0.5, 0.5, 0.5], None, 5)
            .expect("search");
        let ScriptValue::List(list) = hits else {
            panic!("expected hit list");
        };
        assert_eq!(list.len(), 1);
        assert_eq!(qdrant_count(&base_url, "assets").expect("count"), 1);
    }
}
