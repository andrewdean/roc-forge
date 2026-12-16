//! Tokio concurrent HTTP load-pool benchmark engine + Rayon parallel latency percentiles.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::http::HttpRequest;
use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchStats {
    pub iterations: u64,
    pub ok_count: u64,
    pub err_count: u64,
    pub total_ms: u64,
    pub ops_per_sec_x100: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub avg_bytes: u64,
    pub errors: Vec<String>,
}

pub fn run_http_pool(
    requests: Vec<HttpRequest>,
    concurrency: u64,
    iterations: u64,
    expected_status: u16,
) -> Result<BenchStats, String> {
    if requests.is_empty() || iterations == 0 {
        return Err("run_http_pool requires non-empty requests and iterations > 0".into());
    }
    let workers = usize::try_from(concurrency.max(1)).unwrap_or(1);
    let reqs = Arc::new(requests);
    let next_idx = Arc::new(AtomicU64::new(0));

    let (latencies_us, total_bytes, errors, elapsed) = runtime().block_on(async move {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(workers)
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("bench http client: {e}"))?;
        let t0 = Instant::now();
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let client = client.clone();
            let reqs = Arc::clone(&reqs);
            let next_idx = Arc::clone(&next_idx);
            handles.push(tokio::spawn(async move {
                let mut lats = Vec::new();
                let mut bytes: u64 = 0;
                let mut errs = Vec::new();
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= iterations {
                        break;
                    }
                    let spec = &reqs[usize::try_from(i).unwrap_or(0) % reqs.len()];
                    let req_t0 = Instant::now();
                    let method = reqwest::Method::from_bytes(spec.method.as_bytes())
                        .unwrap_or(reqwest::Method::GET);
                    let mut builder = client.request(method, &spec.url);
                    for (k, v) in &spec.headers {
                        builder = builder.header(k.as_str(), v.as_str());
                    }
                    if !spec.body.is_empty() {
                        builder = builder.body(spec.body.clone());
                    }
                    match builder.send().await {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            match resp.bytes().await {
                                Ok(body) => {
                                    bytes += body.len() as u64;
                                    let us = u64::try_from(req_t0.elapsed().as_micros()).unwrap_or(0);
                                    if expected_status == 0 || status == expected_status {
                                        lats.push(us);
                                    } else if errs.len() < 8 {
                                        errs.push(format!(
                                            "{} returned HTTP {status} (expected {expected_status})",
                                            spec.url
                                        ));
                                    }
                                }
                                Err(e) => {
                                    if errs.len() < 8 {
                                        errs.push(format!("body {}: {e}", spec.url));
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if errs.len() < 8 {
                                errs.push(format!("send {}: {e}", spec.url));
                            }
                        }
                    }
                }
                (lats, bytes, errs)
            }));
        }

        let mut all_lats = Vec::with_capacity(usize::try_from(iterations).unwrap_or(1024));
        let mut sum_bytes: u64 = 0;
        let mut all_errs = Vec::new();
        for h in handles {
            if let Ok((lats, b, errs)) = h.await {
                all_lats.extend(lats);
                sum_bytes += b;
                if all_errs.len() < 16 {
                    all_errs.extend(errs);
                }
            }
        }
        Ok::<_, String>((all_lats, sum_bytes, all_errs, t0.elapsed()))
    })?;

    Ok(summarize_latencies(
        iterations,
        latencies_us,
        total_bytes,
        errors,
        elapsed,
    ))
}

pub fn summarize_latencies(
    iterations: u64,
    mut latencies_us: Vec<u64>,
    total_bytes: u64,
    errors: Vec<String>,
    elapsed: Duration,
) -> BenchStats {
    // Rayon parallel unstable sort for latency percentile aggregation.
    latencies_us.par_sort_unstable();
    let ok_count = latencies_us.len() as u64;
    let err_count = iterations.saturating_sub(ok_count);
    let elapsed_us = u64::try_from(elapsed.as_micros()).unwrap_or(1).max(1);
    let total_ms = u64::try_from(elapsed.as_millis()).unwrap_or(0);
    let ops_per_sec_x100 = ok_count
        .saturating_mul(100_000_000)
        .checked_div(elapsed_us)
        .unwrap_or(0);
    let avg_bytes = total_bytes.checked_div(ok_count.max(1)).unwrap_or(0);

    BenchStats {
        iterations,
        ok_count,
        err_count,
        total_ms,
        ops_per_sec_x100,
        p50_us: pct(&latencies_us, 50),
        p95_us: pct(&latencies_us, 95),
        p99_us: pct(&latencies_us, 99),
        avg_bytes,
        errors,
    }
}

fn pct(sorted: &[u64], p: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len().saturating_sub(1)) * p) / 100;
    sorted[idx.min(sorted.len() - 1)]
}

pub fn fmt_us_as_ms(us: u64) -> String {
    let whole = us / 1000;
    let hundredths = (us % 1000) / 10;
    format!("{whole}.{hundredths:02}")
}

pub fn fmt_rate_x100(rate_x100: u64) -> String {
    let whole = rate_x100 / 100;
    let frac = rate_x100 % 100;
    format!("{whole}.{frac:02}")
}
