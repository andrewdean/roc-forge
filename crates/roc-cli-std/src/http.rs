//! Async HTTP client + Tokio parallel batch fetcher powered by `reqwest`.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub error: String,
}

pub type Request = HttpRequest;
pub type Response = HttpResponse;

pub fn req(method: String, url: String) -> HttpRequest {
    HttpRequest {
        method,
        url,
        headers: Vec::new(),
        body: String::new(),
        timeout_ms: 15_000,
    }
}

pub fn with_headers(mut r: HttpRequest, headers: Vec<(String, String)>) -> HttpRequest {
    r.headers.extend(headers);
    r
}

pub fn with_body(mut r: HttpRequest, body: String) -> HttpRequest {
    r.body = body;
    r
}

pub fn header(resp: HttpResponse, name: String) -> Result<String, String> {
    let target = name.to_ascii_lowercase();
    resp.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(&target))
        .map(|(_, v)| v.clone())
        .ok_or_else(|| format!("missing header `{name}`"))
}

pub fn headers_all(resp: HttpResponse, name: String) -> Vec<String> {
    let target = name.to_ascii_lowercase();
    resp.headers
        .into_iter()
        .filter_map(|(k, v)| k.eq_ignore_ascii_case(&target).then_some(v))
        .collect()
}

pub fn request(r: HttpRequest) -> Result<HttpResponse, String> {
    send(r)
}

pub fn get(url: String) -> Result<HttpResponse, String> {
    send(req("GET".into(), url))
}

pub fn get_headers(url: String, headers: Vec<(String, String)>) -> Result<HttpResponse, String> {
    send(with_headers(req("GET".into(), url), headers))
}

pub fn post_json(
    url: String,
    headers: Vec<(String, String)>,
    body: String,
) -> Result<HttpResponse, String> {
    let mut hdrs = vec![("content-type".to_string(), "application/json".to_string())];
    hdrs.extend(headers);
    send(with_body(with_headers(req("POST".into(), url), hdrs), body))
}

pub fn send(r: HttpRequest) -> Result<HttpResponse, String> {
    runtime().block_on(send_async(r))
}

pub fn batch(requests: Vec<HttpRequest>, max_concurrency: u64) -> Result<Vec<HttpResponse>, String> {
    let limit = usize::try_from(max_concurrency.max(1)).unwrap_or(8);
    runtime().block_on(async move {
        let sem = Arc::new(Semaphore::new(limit));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        let mut handles = Vec::with_capacity(requests.len());
        for item in requests {
            let sem = Arc::clone(&sem);
            let client = client.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await;
                match send_with_client(&client, &item).await {
                    Ok(resp) => resp,
                    Err(err) => HttpResponse {
                        status: 0,
                        headers: Vec::new(),
                        body: String::new(),
                        error: err,
                    },
                }
            }));
        }
        let mut out = Vec::with_capacity(handles.len());
        for handle in handles {
            let resp = handle
                .await
                .map_err(|e| format!("http batch task panicked: {e}"))?;
            out.push(resp);
        }
        Ok(out)
    })
}

async fn send_async(r: HttpRequest) -> Result<HttpResponse, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(r.timeout_ms.max(500)))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    send_with_client(&client, &r).await
}

async fn send_with_client(
    client: &reqwest::Client,
    r: &HttpRequest,
) -> Result<HttpResponse, String> {
    let method = reqwest::Method::from_bytes(r.method.as_bytes())
        .map_err(|e| format!("invalid HTTP method `{}`: {e}", r.method))?;
    let mut builder = client.request(method, &r.url);
    for (k, v) in &r.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if !r.body.is_empty() {
        builder = builder.body(r.body.clone());
    }
    let resp = builder
        .send()
        .await
        .map_err(|e| format!("{} {}: {e}", r.method, r.url))?;
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                v.to_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("read response body `{}`: {e}", r.url))?;
    Ok(HttpResponse {
        status,
        headers,
        body,
        error: String::new(),
    })
}
