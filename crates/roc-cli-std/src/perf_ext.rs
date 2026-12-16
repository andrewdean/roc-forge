//! Opt-in Performance Testing & Statistical Benchmarking [`ScriptExtension`] exposing `Perf.*`
//! (13 functions) under `#![forbid(unsafe_code)]`.
//!
//! Combines:
//! - Criterion-grade statistical analysis (1,000-resample bootstrap 95% confidence intervals,
//!   Tukey IQR outlier classification, MAD, Welch's two-sample t-test, saved JSON baselines)
//! - Micro-benchmarking of Roc expressions (`Perf.bench_roc!`, `Perf.compare_roc!`)
//! - Hyperfine-style CLI command benchmarking (`Perf.bench_cmd!`, `Perf.compare_cmds!`)
//! - Async concurrent HTTP load generation (`Perf.load_http!`) with RPS & p50/p90/p95/p99/p99.9
//! - Real Rust `cargo bench` / Criterion runner and `target/criterion/**/estimates.json` parser
//!   (`Perf.criterion_run!`, `Perf.criterion_read!`)
//! - SLA assertions (`Perf.assert_sla!`) and Unicode table reporting (`Perf.report_table!`)

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use roc_forge_eval::{EvalBudget, Evaluator};
use roc_forge_hir::ProjectConfig;
use roc_forge_script::{
    CapabilityProfile, ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptContext, ScriptError,
    ScriptExtension, ScriptPipeline, ScriptValue,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::term::format_box_table;

/// Opt-in performance testing & Criterion benchmarking extension (`Perf.*`, 13 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct PerfExtension;

impl ScriptExtension for PerfExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            (
                "bench_roc",
                "Benchmark a Roc expression with warmup, bootstrap 95% CI, percentiles, and Tukey outliers",
            ),
            (
                "compare_roc",
                "Benchmark two Roc expressions and run Welch's t-test with speedup and verdict",
            ),
            (
                "bench_cmd",
                "Benchmark an external CLI command (hyperfine-style) with statistical summary",
            ),
            (
                "compare_cmds",
                "Benchmark two CLI commands side-by-side with Welch's t-test and speedup ratio",
            ),
            (
                "load_http",
                "Run a concurrent async Tokio HTTP load test returning RPS, throughput, status counts, and p50..p99.9",
            ),
            (
                "analyze",
                "Compute Criterion-grade statistics (mean, median, stddev, MAD, 95% CI, outliers) on raw nanosecond samples",
            ),
            (
                "compare_samples",
                "Run Welch's two-sample t-test comparing two Perf benchmark result records or sample lists",
            ),
            (
                "save_baseline",
                "Save a list of Perf benchmark results to a JSON baseline file",
            ),
            (
                "compare_baseline",
                "Compare current benchmark results against a saved baseline JSON file with regression threshold",
            ),
            (
                "assert_sla",
                "Assert latency/RPS/error-rate SLA thresholds against a Perf benchmark or HTTP load result",
            ),
            (
                "report_table",
                "Render Perf benchmark or baseline-comparison records as a formatted Unicode box table",
            ),
            (
                "criterion_run",
                "Run `cargo bench` (Criterion) in a Rust workspace and parse resulting estimates.json files",
            ),
            (
                "criterion_read",
                "Parse Criterion `target/criterion/**/new/estimates.json` (and `change/estimates.json`) into structured records",
            ),
        ];
        ExtensionMeta {
            name: "perf".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Criterion-grade statistical benchmarking (Roc, CLI commands, Cargo Criterion) and concurrent Tokio HTTP load testing"
                .to_owned(),
            modules: vec!["Perf".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Perf".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Perf", "bench_roc", |_ctx, args| {
            let name = arg_str(args, 0);
            let expr = arg_str(args, 1);
            let (warmup, samples, iters) = parse_bench_opts(args.get(2), 5, 30, 0);
            Ok(res_to_sv(
                bench_roc_expr(&name, &expr, warmup, samples, iters).map(bench_stats_to_sv),
            ))
        });

        reg.register("Perf", "compare_roc", |_ctx, args| {
            let name_a = arg_str(args, 0);
            let expr_a = arg_str(args, 1);
            let name_b = arg_str(args, 2);
            let expr_b = arg_str(args, 3);
            let (warmup, samples, iters) = parse_bench_opts(args.get(4), 5, 30, 0);
            let res = bench_roc_expr(&name_a, &expr_a, warmup, samples, iters).and_then(|a| {
                let b = bench_roc_expr(&name_b, &expr_b, warmup, samples, iters)?;
                let cmp = welch_compare(&a, &b, 5.0);
                Ok(compare_result_to_sv(&a, &b, &cmp))
            });
            Ok(res_to_sv(res))
        });

        reg.register("Perf", "bench_cmd", |_ctx, args| {
            let name = arg_str(args, 0);
            let cmd = arg_str(args, 1);
            let cmd_args = parse_str_list(args.get(2));
            let (warmup, samples, _) = parse_bench_opts(args.get(3), 2, 10, 1);
            Ok(res_to_sv(
                bench_command(&name, &cmd, &cmd_args, warmup, samples).map(bench_stats_to_sv),
            ))
        });

        reg.register("Perf", "compare_cmds", |_ctx, args| {
            let name_a = arg_str(args, 0);
            let cmd_a = arg_str(args, 1);
            let args_a = parse_str_list(args.get(2));
            let name_b = arg_str(args, 3);
            let cmd_b = arg_str(args, 4);
            let args_b = parse_str_list(args.get(5));
            let (warmup, samples, _) = parse_bench_opts(args.get(6), 2, 10, 1);
            let res = bench_command(&name_a, &cmd_a, &args_a, warmup, samples).and_then(|a| {
                let b = bench_command(&name_b, &cmd_b, &args_b, warmup, samples)?;
                let cmp = welch_compare(&a, &b, 5.0);
                Ok(compare_result_to_sv(&a, &b, &cmp))
            });
            Ok(res_to_sv(res))
        });

        reg.register("Perf", "load_http", |_ctx, args| {
            let res = parse_http_load_spec(args.first())
                .and_then(|spec| run_http_load(&spec))
                .map(http_load_to_sv);
            Ok(res_to_sv(res))
        });

        reg.register("Perf", "analyze", |_ctx, args| {
            let name = arg_str(args, 0);
            let samples = parse_f64_list(args.get(1));
            Ok(res_to_sv(
                compute_bench_stats(&name, &samples, 1, 0).map(bench_stats_to_sv),
            ))
        });

        reg.register("Perf", "compare_samples", |_ctx, args| {
            let res = extract_bench_stats(args.first(), "a").and_then(|a| {
                let b = extract_bench_stats(args.get(1), "b")?;
                let threshold = args.get(2).and_then(sv_f64).unwrap_or(5.0);
                let cmp = welch_compare(&a, &b, threshold);
                Ok(compare_result_to_sv(&a, &b, &cmp))
            });
            Ok(res_to_sv(res))
        });

        reg.register("Perf", "save_baseline", |_ctx, args| {
            let path = arg_str(args, 0);
            let items = extract_bench_list(args.get(1));
            Ok(res_to_sv(save_baseline_file(&path, &items).map(|count| {
                record([
                    ("path", ScriptValue::str(path)),
                    ("benchmarks", ScriptValue::U64(count)),
                ])
            })))
        });

        reg.register("Perf", "compare_baseline", |_ctx, args| {
            let path = arg_str(args, 0);
            let current = extract_bench_list(args.get(1));
            let max_reg_pct = args.get(2).and_then(sv_f64).unwrap_or(10.0);
            Ok(res_to_sv(
                compare_against_baseline(&path, &current, max_reg_pct).map(|rows| {
                    ScriptValue::list(rows.into_iter().map(baseline_row_to_sv).collect())
                }),
            ))
        });

        reg.register("Perf", "assert_sla", |_ctx, args| {
            let res = check_sla(args.first(), args.get(1));
            Ok(res_to_sv(res))
        });

        reg.register("Perf", "report_table", |_ctx, args| {
            let rendered = render_perf_report(args.first());
            Ok(ScriptValue::ok(ScriptValue::str(rendered)))
        });

        reg.register("Perf", "criterion_run", |_ctx, args| {
            let dir = arg_str(args, 0);
            let filter = arg_str(args, 1);
            let extra = parse_str_list(args.get(2));
            Ok(res_to_sv(
                run_cargo_criterion(&dir, &filter, &extra).map(|rows| {
                    ScriptValue::list(rows.into_iter().map(criterion_entry_to_sv).collect())
                }),
            ))
        });

        reg.register("Perf", "criterion_read", |_ctx, args| {
            let dir = arg_str(args, 0);
            Ok(res_to_sv(read_criterion_dir(Path::new(&dir)).map(|rows| {
                ScriptValue::list(rows.into_iter().map(criterion_entry_to_sv).collect())
            })))
        });

        Ok(())
    }
}

// ===========================================================================
// Criterion-Grade Statistical Core
// ===========================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchStats {
    pub name: String,
    pub samples: usize,
    pub iters_per_sample: u64,
    pub mean_ns: f64,
    pub median_ns: f64,
    pub std_dev_ns: f64,
    pub mad_ns: f64,
    pub min_ns: f64,
    pub max_ns: f64,
    pub p95_ns: f64,
    pub p99_ns: f64,
    pub ci_low_ns: f64,
    pub ci_high_ns: f64,
    pub outliers_low: u64,
    pub outliers_high: u64,
    pub throughput_ops_sec: f64,
    pub failures: u64,
    pub samples_ns: Vec<f64>,
}

#[derive(Debug, Clone)]
struct WelchComparison {
    change_pct: f64,
    speedup: f64,
    t_stat: f64,
    significant: bool,
    verdict: String,
}

#[derive(Debug, Clone)]
struct BaselineCompareRow {
    name: String,
    baseline_mean_ns: f64,
    current_mean_ns: f64,
    change_pct: f64,
    speedup: f64,
    verdict: String,
    passed: bool,
}

#[derive(Debug, Clone)]
struct CriterionEntry {
    benchmark: String,
    mean_ns: f64,
    median_ns: f64,
    std_dev_ns: f64,
    ci_low_ns: f64,
    ci_high_ns: f64,
    change_pct: f64,
    verdict: String,
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let idx = ((q * (sorted.len().saturating_sub(1) as f64)).round() as usize)
        .min(sorted.len() - 1);
    sorted[idx]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Computes Criterion-grade statistical metrics on raw per-iteration nanosecond samples.
pub fn compute_bench_stats(
    name: &str,
    samples_ns: &[f64],
    iters_per_sample: u64,
    failures: u64,
) -> Result<BenchStats, String> {
    if samples_ns.is_empty() {
        return Err(format!("Perf.analyze `{name}`: samples list is empty"));
    }
    let mut sorted = samples_ns.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    #[allow(clippy::cast_precision_loss)]
    let n_f = n as f64;

    let mean = sorted.iter().sum::<f64>() / n_f;
    let variance = if n > 1 {
        #[allow(clippy::cast_precision_loss)]
        let denom = (n - 1) as f64;
        sorted
            .iter()
            .map(|x| {
                let d = x - mean;
                d * d
            })
            .sum::<f64>()
            / denom
    } else {
        0.0
    };
    let std_dev = variance.sqrt();
    let median = percentile(&sorted, 0.50);
    let p25 = percentile(&sorted, 0.25);
    let p75 = percentile(&sorted, 0.75);
    let p95 = percentile(&sorted, 0.95);
    let p99 = percentile(&sorted, 0.99);

    // Median Absolute Deviation (MAD, scaled by 1.4826 for normal consistency)
    let mut abs_devs: Vec<f64> = sorted.iter().map(|x| (x - median).abs()).collect();
    abs_devs.sort_by(f64::total_cmp);
    let mad = percentile(&abs_devs, 0.50) * 1.4826;

    // Tukey IQR outlier fences (1.5 * IQR)
    let iqr = (p75 - p25).max(0.0);
    let low_fence = p25 - 1.5 * iqr;
    let high_fence = p75 + 1.5 * iqr;
    let outliers_low = u64::try_from(sorted.iter().filter(|&&x| x < low_fence).count()).unwrap_or(0);
    let outliers_high =
        u64::try_from(sorted.iter().filter(|&&x| x > high_fence).count()).unwrap_or(0);

    // Deterministic 1,000-resample bootstrap 95% confidence interval for the mean
    let (ci_low, ci_high) = if n > 1 {
        let mut rng = SplitMix64(0xC717_E710_BEEF_CAFE);
        let resamples = 1000usize;
        let mut boot_means = Vec::with_capacity(resamples);
        let n_u64 = u64::try_from(n).unwrap_or(1);
        for _ in 0..resamples {
            let mut sum = 0.0;
            for _ in 0..n {
                let idx = usize::try_from(rng.next_u64() % n_u64).unwrap_or(0);
                sum += sorted[idx];
            }
            boot_means.push(sum / n_f);
        }
        boot_means.sort_by(f64::total_cmp);
        (percentile(&boot_means, 0.025), percentile(&boot_means, 0.975))
    } else {
        (mean, mean)
    };

    let throughput_ops_sec = if mean > 0.0 { 1e9 / mean } else { 0.0 };

    Ok(BenchStats {
        name: name.to_owned(),
        samples: n,
        iters_per_sample: iters_per_sample.max(1),
        mean_ns: round2(mean),
        median_ns: round2(median),
        std_dev_ns: round2(std_dev),
        mad_ns: round2(mad),
        min_ns: round2(sorted[0]),
        max_ns: round2(sorted[n - 1]),
        p95_ns: round2(p95),
        p99_ns: round2(p99),
        ci_low_ns: round2(ci_low),
        ci_high_ns: round2(ci_high),
        outliers_low,
        outliers_high,
        throughput_ops_sec: round2(throughput_ops_sec),
        failures,
        samples_ns: samples_ns.iter().map(|v| round2(*v)).collect(),
    })
}

fn welch_compare(a: &BenchStats, b: &BenchStats, threshold_pct: f64) -> WelchComparison {
    let change_pct = if a.mean_ns.abs() > 1e-9 {
        ((b.mean_ns - a.mean_ns) / a.mean_ns) * 100.0
    } else {
        0.0
    };
    let speedup = if b.mean_ns.abs() > 1e-9 {
        a.mean_ns / b.mean_ns
    } else {
        1.0
    };
    #[allow(clippy::cast_precision_loss)]
    let na = a.samples.max(1) as f64;
    #[allow(clippy::cast_precision_loss)]
    let nb = b.samples.max(1) as f64;
    let se = ((a.std_dev_ns * a.std_dev_ns) / na + (b.std_dev_ns * b.std_dev_ns) / nb).sqrt();
    let t_stat = if se > 1e-9 {
        (b.mean_ns - a.mean_ns) / se
    } else {
        0.0
    };
    // |t| >= 2.04 approximates two-tailed alpha = 0.05 for df >= 25
    let significant = t_stat.abs() >= 2.04 && change_pct.abs() >= threshold_pct;
    let verdict = if !significant {
        "no_change"
    } else if change_pct < 0.0 {
        "improved"
    } else {
        "regressed"
    };
    WelchComparison {
        change_pct: round2(change_pct),
        speedup: round2(speedup),
        t_stat: round2(t_stat),
        significant,
        verdict: verdict.to_owned(),
    }
}

// ===========================================================================
// 1. Roc Expression Micro-Benchmarking (`Perf.bench_roc!`)
// ===========================================================================

fn bench_roc_expr(
    name: &str,
    expr_src: &str,
    warmup: usize,
    samples: usize,
    explicit_iters: u64,
) -> Result<BenchStats, String> {
    let wrapped = format!(
        "module [__bench]\n__bench = || {{\n{}\n}}\n",
        expr_src
            .lines()
            .map(|l| format!("    {l}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let cfg = ProjectConfig::default();
    let pipeline = ScriptPipeline::from_source("<perf>", &wrapped)
        .verify(&cfg, cfg.int64)
        .map_err(|e| format!("Perf.bench_roc `{name}` verify: {e}"))?
        .authorize(CapabilityProfile::Pure)
        .map_err(|e| format!("Perf.bench_roc `{name}` authorize: {e}"))?;
    let host = HostRegistry::empty();
    let ctx = ScriptContext::default();
    let mut eval = Evaluator::new(&host, &ctx, EvalBudget::cli_default());
    let env = eval
        .load_module(&pipeline)
        .map_err(|e| format!("Perf.bench_roc `{name}` load: {e}"))?;

    // Warmup & auto-calibrate iterations per sample (target >= 2 ms per sample)
    let t0 = Instant::now();
    for _ in 0..warmup.max(1) {
        let _ = eval
            .call_function(&env, "__bench", &[])
            .map_err(|e| format!("Perf.bench_roc `{name}` warmup: {e}"))?;
    }
    let warm_ns = t0.elapsed().as_nanos().max(1);
    let avg_warm_ns = u64::try_from(warm_ns).unwrap_or(1_000_000) / u64::try_from(warmup.max(1)).unwrap_or(1);
    let iters = if explicit_iters > 0 {
        explicit_iters
    } else {
        (2_000_000 / avg_warm_ns.max(1)).clamp(1, 50_000)
    };

    let mut timings = Vec::with_capacity(samples.max(1));
    for _ in 0..samples.max(1) {
        let start = Instant::now();
        for _ in 0..iters {
            let _ = eval
                .call_function(&env, "__bench", &[])
                .map_err(|e| format!("Perf.bench_roc `{name}` exec: {e}"))?;
        }
        let elapsed_ns = start.elapsed().as_nanos();
        #[allow(clippy::cast_precision_loss)]
        let per_iter = (elapsed_ns as f64) / (iters as f64);
        timings.push(per_iter);
    }

    compute_bench_stats(name, &timings, iters, 0)
}

// ===========================================================================
// 2. CLI Command Benchmarking (`Perf.bench_cmd!`)
// ===========================================================================

fn bench_command(
    name: &str,
    cmd: &str,
    args: &[String],
    warmup: usize,
    samples: usize,
) -> Result<BenchStats, String> {
    if cmd.trim().is_empty() {
        return Err("Perf.bench_cmd: command must not be empty".to_owned());
    }
    for _ in 0..warmup {
        let _ = Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Perf.bench_cmd spawn `{cmd}`: {e}"))?;
    }

    let mut timings = Vec::with_capacity(samples.max(1));
    let mut failures = 0u64;
    for _ in 0..samples.max(1) {
        let start = Instant::now();
        let status = Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("Perf.bench_cmd spawn `{cmd}`: {e}"))?;
        #[allow(clippy::cast_precision_loss)]
        let ns = start.elapsed().as_nanos() as f64;
        if !status.success() {
            failures += 1;
        }
        timings.push(ns);
    }

    compute_bench_stats(name, &timings, 1, failures)
}

// ===========================================================================
// 3. Concurrent Tokio HTTP Load Generator (`Perf.load_http!`)
// ===========================================================================

struct HttpLoadSpec {
    url: String,
    method: String,
    concurrency: usize,
    requests: u64,
    duration_secs: Option<f64>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    timeout_ms: u64,
}

struct HttpLoadReport {
    url: String,
    total_requests: u64,
    ok_requests: u64,
    failed_requests: u64,
    status_2xx: u64,
    status_4xx: u64,
    status_5xx: u64,
    duration_secs: f64,
    rps: f64,
    bytes_per_sec: f64,
    mean_ms: f64,
    median_ms: f64,
    p90_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    p999_ms: f64,
    min_ms: f64,
    max_ms: f64,
}

fn run_http_load(spec: &HttpLoadSpec) -> Result<HttpLoadReport, String> {
    let method = reqwest::Method::from_bytes(spec.method.to_ascii_uppercase().as_bytes())
        .map_err(|e| format!("Perf.load_http invalid method `{}`: {e}", spec.method))?;
    let concurrency = spec.concurrency.clamp(1, 512);
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(concurrency)
        .timeout(Duration::from_millis(spec.timeout_ms.max(100)))
        .build()
        .map_err(|e| format!("Perf.load_http client init: {e}"))?;

    crate::runtime().block_on(async move {
        let started = Instant::now();
        let deadline = spec
            .duration_secs
            .filter(|&d| d > 0.0)
            .map(|d| started + Duration::from_secs_f64(d));
        let remaining = Arc::new(AtomicU64::new(spec.requests));
        let ok_cnt = Arc::new(AtomicU64::new(0));
        let fail_cnt = Arc::new(AtomicU64::new(0));
        let s2xx = Arc::new(AtomicU64::new(0));
        let s4xx = Arc::new(AtomicU64::new(0));
        let s5xx = Arc::new(AtomicU64::new(0));
        let total_bytes = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::with_capacity(concurrency);
        for _ in 0..concurrency {
            let cli = client.clone();
            let url = spec.url.clone();
            let m = method.clone();
            let hdrs = spec.headers.clone();
            let body = spec.body.clone();
            let rem = Arc::clone(&remaining);
            let ok_c = Arc::clone(&ok_cnt);
            let fail_c = Arc::clone(&fail_cnt);
            let c2 = Arc::clone(&s2xx);
            let c4 = Arc::clone(&s4xx);
            let c5 = Arc::clone(&s5xx);
            let bytes_c = Arc::clone(&total_bytes);

            handles.push(tokio::spawn(async move {
                let mut local_ms = Vec::new();
                loop {
                    if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            break;
                        }
                    } else {
                        let prev = rem.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                            v.checked_sub(1)
                        });
                        if prev.is_err() {
                            break;
                        }
                    }

                    let mut req = cli.request(m.clone(), &url);
                    for (k, v) in &hdrs {
                        req = req.header(k.as_str(), v.as_str());
                    }
                    if let Some(ref b) = body {
                        req = req.body(b.clone());
                    }

                    let t0 = Instant::now();
                    if let Ok(resp) = req.send().await {
                        let code = resp.status().as_u16();
                        let body_len = resp
                            .bytes()
                            .await
                            .map_or(0, |b| u64::try_from(b.len()).unwrap_or(0));
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        local_ms.push(ms);
                        bytes_c.fetch_add(body_len, Ordering::Relaxed);
                        if (200..300).contains(&code) {
                            ok_c.fetch_add(1, Ordering::Relaxed);
                            c2.fetch_add(1, Ordering::Relaxed);
                        } else if (400..500).contains(&code) {
                            fail_c.fetch_add(1, Ordering::Relaxed);
                            c4.fetch_add(1, Ordering::Relaxed);
                        } else if code >= 500 {
                            fail_c.fetch_add(1, Ordering::Relaxed);
                            c5.fetch_add(1, Ordering::Relaxed);
                        } else {
                            ok_c.fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        local_ms.push(ms);
                        fail_c.fetch_add(1, Ordering::Relaxed);
                    }
                }
                local_ms
            }));
        }

        let mut all_ms = Vec::new();
        for h in handles {
            if let Ok(mut part) = h.await {
                all_ms.append(&mut part);
            }
        }
        let elapsed_secs = started.elapsed().as_secs_f64().max(1e-6);
        all_ms.sort_by(f64::total_cmp);

        let ok_r = ok_cnt.load(Ordering::Relaxed);
        let fail_r = fail_cnt.load(Ordering::Relaxed);
        let total_r = ok_r + fail_r;
        #[allow(clippy::cast_precision_loss)]
        let rps = (total_r as f64) / elapsed_secs;
        #[allow(clippy::cast_precision_loss)]
        let bps = (total_bytes.load(Ordering::Relaxed) as f64) / elapsed_secs;
        #[allow(clippy::cast_precision_loss)]
        let mean_ms = if all_ms.is_empty() {
            0.0
        } else {
            all_ms.iter().sum::<f64>() / (all_ms.len() as f64)
        };

        Ok(HttpLoadReport {
            url: spec.url.clone(),
            total_requests: total_r,
            ok_requests: ok_r,
            failed_requests: fail_r,
            status_2xx: s2xx.load(Ordering::Relaxed),
            status_4xx: s4xx.load(Ordering::Relaxed),
            status_5xx: s5xx.load(Ordering::Relaxed),
            duration_secs: round2(elapsed_secs),
            rps: round2(rps),
            bytes_per_sec: round2(bps),
            mean_ms: round2(mean_ms),
            median_ms: round2(percentile(&all_ms, 0.50)),
            p90_ms: round2(percentile(&all_ms, 0.90)),
            p95_ms: round2(percentile(&all_ms, 0.95)),
            p99_ms: round2(percentile(&all_ms, 0.99)),
            p999_ms: round2(percentile(&all_ms, 0.999)),
            min_ms: round2(all_ms.first().copied().unwrap_or(0.0)),
            max_ms: round2(all_ms.last().copied().unwrap_or(0.0)),
        })
    })
}

// ===========================================================================
// 4. Baselines, SLA Gates, Criterion Runner/Parser & Table Reporting
// ===========================================================================

fn save_baseline_file(path: &str, items: &[BenchStats]) -> Result<u64, String> {
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("save_baseline mkdir `{}`: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(items)
        .map_err(|e| format!("save_baseline serialize: {e}"))?;
    fs::write(path, json).map_err(|e| format!("save_baseline write `{path}`: {e}"))?;
    Ok(u64::try_from(items.len()).unwrap_or(0))
}

fn compare_against_baseline(
    path: &str,
    current: &[BenchStats],
    max_regression_pct: f64,
) -> Result<Vec<BaselineCompareRow>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read baseline `{path}`: {e}"))?;
    let baseline: Vec<BenchStats> =
        serde_json::from_str(&raw).map_err(|e| format!("parse baseline `{path}`: {e}"))?;
    let base_map: BTreeMap<String, BenchStats> =
        baseline.into_iter().map(|b| (b.name.clone(), b)).collect();

    let mut rows = Vec::with_capacity(current.len());
    for cur in current {
        if let Some(base) = base_map.get(&cur.name) {
            let cmp = welch_compare(base, cur, max_regression_pct);
            let passed = !(cmp.verdict == "regressed" && cmp.change_pct > max_regression_pct);
            rows.push(BaselineCompareRow {
                name: cur.name.clone(),
                baseline_mean_ns: base.mean_ns,
                current_mean_ns: cur.mean_ns,
                change_pct: cmp.change_pct,
                speedup: cmp.speedup,
                verdict: cmp.verdict,
                passed,
            });
        } else {
            rows.push(BaselineCompareRow {
                name: cur.name.clone(),
                baseline_mean_ns: 0.0,
                current_mean_ns: cur.mean_ns,
                change_pct: 0.0,
                speedup: 1.0,
                verdict: "new".to_owned(),
                passed: true,
            });
        }
    }
    Ok(rows)
}

fn check_sla(
    result_arg: Option<&ScriptValue>,
    thresholds_arg: Option<&ScriptValue>,
) -> Result<ScriptValue, String> {
    let Some(ScriptValue::Record(res_map)) = result_arg else {
        return Err("Perf.assert_sla! expects a benchmark/load result record".to_owned());
    };
    let Some(ScriptValue::Record(thr_map)) = thresholds_arg else {
        return Err("Perf.assert_sla! expects a thresholds record".to_owned());
    };

    let mut violations = Vec::new();
    let mut checks = Vec::new();

    let metric_ms = |ms_key: &str, ns_key: &str| -> Option<f64> {
        res_map
            .get(ms_key)
            .and_then(sv_f64)
            .or_else(|| res_map.get(ns_key).and_then(sv_f64).map(|ns| ns / 1_000_000.0))
    };

    if let Some(limit) = thr_map.get("max_mean_ms").and_then(sv_f64)
        && let Some(actual) = metric_ms("mean_ms", "mean_ns")
    {
        checks.push(format!("mean_ms={actual:.2} <= {limit:.2}"));
        if actual > limit {
            violations.push(format!("mean_ms {actual:.2} exceeded limit {limit:.2}"));
        }
    }
    if let Some(limit) = thr_map.get("max_p95_ms").and_then(sv_f64)
        && let Some(actual) = metric_ms("p95_ms", "p95_ns")
    {
        checks.push(format!("p95_ms={actual:.2} <= {limit:.2}"));
        if actual > limit {
            violations.push(format!("p95_ms {actual:.2} exceeded limit {limit:.2}"));
        }
    }
    if let Some(limit) = thr_map.get("max_p99_ms").and_then(sv_f64)
        && let Some(actual) = metric_ms("p99_ms", "p99_ns")
    {
        checks.push(format!("p99_ms={actual:.2} <= {limit:.2}"));
        if actual > limit {
            violations.push(format!("p99_ms {actual:.2} exceeded limit {limit:.2}"));
        }
    }
    if let Some(min_rps) = thr_map.get("min_rps").and_then(sv_f64)
        && let Some(actual) = res_map
            .get("rps")
            .and_then(sv_f64)
            .or_else(|| res_map.get("throughput_ops_sec").and_then(sv_f64))
    {
        checks.push(format!("rps={actual:.2} >= {min_rps:.2}"));
        if actual < min_rps {
            violations.push(format!("rps {actual:.2} below minimum {min_rps:.2}"));
        }
    }
    if let Some(max_err) = thr_map.get("max_error_rate").and_then(sv_f64)
        && let (Some(total), Some(failed)) = (
            res_map.get("total_requests").and_then(sv_f64),
            res_map.get("failed_requests").and_then(sv_f64),
        )
        && total > 0.0
    {
        let err_rate = failed / total;
        checks.push(format!("error_rate={err_rate:.4} <= {max_err:.4}"));
        if err_rate > max_err {
            violations.push(format!("error_rate {err_rate:.4} exceeded {max_err:.4}"));
        }
    }

    if !violations.is_empty() {
        return Err(format!("SLA violation: {}", violations.join("; ")));
    }
    Ok(record([
        ("passed", ScriptValue::Bool(true)),
        (
            "checks",
            ScriptValue::list(checks.into_iter().map(ScriptValue::str).collect()),
        ),
    ]))
}

fn run_cargo_criterion(
    dir: &str,
    filter: &str,
    extra_args: &[String],
) -> Result<Vec<CriterionEntry>, String> {
    let work_dir = if dir.is_empty() { "." } else { dir };
    let mut cmd = Command::new("cargo");
    cmd.current_dir(work_dir).arg("bench");
    if !filter.is_empty() {
        cmd.arg("--").arg(filter);
        cmd.args(extra_args);
    } else if !extra_args.is_empty() {
        cmd.arg("--").args(extra_args);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("Perf.criterion_run spawn `cargo bench`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cargo bench exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    let crit_dir = Path::new(work_dir).join("target/criterion");
    read_criterion_dir(&crit_dir)
}

fn read_criterion_dir(root: &Path) -> Result<Vec<CriterionEntry>, String> {
    if !root.exists() {
        return Err(format!(
            "Criterion output directory `{}` not found",
            root.display()
        ));
    }
    let mut estimate_files = Vec::new();
    collect_criterion_estimates(root, &mut estimate_files)?;
    estimate_files.sort();

    let mut entries = Vec::with_capacity(estimate_files.len());
    for est_path in estimate_files {
        let raw = fs::read_to_string(&est_path)
            .map_err(|e| format!("read `{}`: {e}", est_path.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("parse `{}`: {e}", est_path.display()))?;

        // Benchmark name is relative path before `/new/estimates.json`
        let bench_dir = est_path
            .parent()
            .and_then(Path::parent)
            .unwrap_or(root);
        let benchmark = bench_dir
            .strip_prefix(root)
            .unwrap_or(bench_dir)
            .to_string_lossy()
            .into_owned();

        let mean_ns = val
            .pointer("/mean/point_estimate")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let median_ns = val
            .pointer("/median/point_estimate")
            .and_then(Value::as_f64)
            .unwrap_or(mean_ns);
        let std_dev_ns = val
            .pointer("/std_dev/point_estimate")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let ci_low_ns = val
            .pointer("/mean/confidence_interval/lower_bound")
            .and_then(Value::as_f64)
            .unwrap_or(mean_ns);
        let ci_high_ns = val
            .pointer("/mean/confidence_interval/upper_bound")
            .and_then(Value::as_f64)
            .unwrap_or(mean_ns);

        // Optional Criterion change/estimates.json
        let change_path = bench_dir.join("change/estimates.json");
        let (change_pct, verdict) = if let Ok(ch_raw) = fs::read_to_string(&change_path)
            && let Ok(ch_val) = serde_json::from_str::<Value>(&ch_raw)
        {
            let pct = ch_val
                .pointer("/mean/point_estimate")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                * 100.0;
            let lo = ch_val
                .pointer("/mean/confidence_interval/lower_bound")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let hi = ch_val
                .pointer("/mean/confidence_interval/upper_bound")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let v = if hi < 0.0 {
                "improved"
            } else if lo > 0.0 {
                "regressed"
            } else {
                "no_change"
            };
            (round2(pct), v.to_owned())
        } else {
            (0.0, "baseline".to_owned())
        };

        entries.push(CriterionEntry {
            benchmark,
            mean_ns: round2(mean_ns),
            median_ns: round2(median_ns),
            std_dev_ns: round2(std_dev_ns),
            ci_low_ns: round2(ci_low_ns),
            ci_high_ns: round2(ci_high_ns),
            change_pct,
            verdict,
        });
    }
    Ok(entries)
}

fn collect_criterion_estimates(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir `{}`: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|s| s.to_str()) == Some("new") {
                let est = path.join("estimates.json");
                if est.is_file() {
                    out.push(est);
                }
            } else if path.file_name().and_then(|s| s.to_str()) != Some("report") {
                collect_criterion_estimates(&path, out)?;
            }
        }
    }
    Ok(())
}

fn format_duration_ns(ns: f64) -> String {
    if ns >= 1_000_000_000.0 {
        format!("{:.3} s", ns / 1_000_000_000.0)
    } else if ns >= 1_000_000.0 {
        format!("{:.2} ms", ns / 1_000_000.0)
    } else if ns >= 1_000.0 {
        format!("{:.2} us", ns / 1_000.0)
    } else {
        format!("{ns:.1} ns")
    }
}

fn render_perf_report(arg: Option<&ScriptValue>) -> String {
    let items: Vec<&ScriptValue> = match arg {
        Some(ScriptValue::List(list)) => list.iter().collect(),
        Some(single @ ScriptValue::Record(_)) => vec![single],
        _ => return "(no benchmark results)".to_owned(),
    };
    if items.is_empty() {
        return "(no benchmark results)".to_owned();
    }
    let headers = vec![
        "benchmark".to_owned(),
        "mean".to_owned(),
        "median".to_owned(),
        "p95".to_owned(),
        "95% CI".to_owned(),
        "ops/s".to_owned(),
        "status".to_owned(),
    ];
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let ScriptValue::Record(map) = item else {
            continue;
        };
        let name = map
            .get("name")
            .or_else(|| map.get("benchmark"))
            .or_else(|| map.get("url"))
            .map_or_else(String::new, sv_str);
        if let Some(mean_ns) = map.get("mean_ns").and_then(sv_f64) {
            let med_ns = map.get("median_ns").and_then(sv_f64).unwrap_or(mean_ns);
            let p95_ns = map.get("p95_ns").and_then(sv_f64).unwrap_or(mean_ns);
            let ci_lo = map.get("ci_low_ns").and_then(sv_f64).unwrap_or(mean_ns);
            let ci_hi = map.get("ci_high_ns").and_then(sv_f64).unwrap_or(mean_ns);
            let ops = map
                .get("throughput_ops_sec")
                .and_then(sv_f64)
                .unwrap_or_else(|| if mean_ns > 0.0 { 1e9 / mean_ns } else { 0.0 });
            let status = map
                .get("verdict")
                .map_or_else(|| "ok".to_owned(), sv_str);
            rows.push(vec![
                name,
                format_duration_ns(mean_ns),
                format_duration_ns(med_ns),
                format_duration_ns(p95_ns),
                format!("[{}, {}]", format_duration_ns(ci_lo), format_duration_ns(ci_hi)),
                format!("{ops:.1}"),
                status,
            ]);
        } else if let Some(cur_ns) = map.get("current_mean_ns").and_then(sv_f64) {
            let base_ns = map.get("baseline_mean_ns").and_then(sv_f64).unwrap_or(0.0);
            let ch = map.get("change_pct").and_then(sv_f64).unwrap_or(0.0);
            let verdict = map.get("verdict").map_or_else(String::new, sv_str);
            rows.push(vec![
                name,
                format_duration_ns(cur_ns),
                format_duration_ns(base_ns),
                format!("{ch:+.2}%"),
                String::new(),
                String::new(),
                verdict,
            ]);
        } else if let Some(mean_ms) = map.get("mean_ms").and_then(sv_f64) {
            let med_ms = map.get("median_ms").and_then(sv_f64).unwrap_or(mean_ms);
            let p95_ms = map.get("p95_ms").and_then(sv_f64).unwrap_or(mean_ms);
            let p99_ms = map.get("p99_ms").and_then(sv_f64).unwrap_or(mean_ms);
            let rps = map.get("rps").and_then(sv_f64).unwrap_or(0.0);
            let fails = map.get("failed_requests").and_then(sv_u64).unwrap_or(0);
            rows.push(vec![
                name,
                format!("{mean_ms:.2} ms"),
                format!("{med_ms:.2} ms"),
                format!("{p95_ms:.2} ms"),
                format!("p99={p99_ms:.2} ms"),
                format!("{rps:.1} rps"),
                if fails == 0 {
                    "ok".to_owned()
                } else {
                    format!("{fails} failed")
                },
            ]);
        }
    }
    format_box_table(&headers, &rows)
}

// ===========================================================================
// ScriptValue Marshaling Helpers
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

fn sv_str(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    args.get(idx).map_or_else(String::new, sv_str)
}

fn sv_f64(v: &ScriptValue) -> Option<f64> {
    match v {
        ScriptValue::F64(f) => Some(*f),
        #[allow(clippy::cast_precision_loss)]
        ScriptValue::I64(i) => Some(*i as f64),
        #[allow(clippy::cast_precision_loss)]
        ScriptValue::U64(u) => Some(*u as f64),
        _ => None,
    }
}

fn sv_u64(v: &ScriptValue) -> Option<u64> {
    match v {
        ScriptValue::U64(u) => Some(*u),
        ScriptValue::I64(i) => u64::try_from(*i).ok(),
        _ => None,
    }
}

fn parse_str_list(arg: Option<&ScriptValue>) -> Vec<String> {
    match arg {
        Some(ScriptValue::List(items)) => items.iter().map(sv_str).collect(),
        _ => Vec::new(),
    }
}

fn parse_f64_list(arg: Option<&ScriptValue>) -> Vec<f64> {
    match arg {
        Some(ScriptValue::List(items)) => items.iter().filter_map(sv_f64).collect(),
        _ => Vec::new(),
    }
}

fn parse_bench_opts(
    arg: Option<&ScriptValue>,
    def_warmup: usize,
    def_samples: usize,
    def_iters: u64,
) -> (usize, usize, u64) {
    let Some(ScriptValue::Record(map)) = arg else {
        return (def_warmup, def_samples, def_iters);
    };
    let warmup = map
        .get("warmup")
        .and_then(sv_u64)
        .and_then(|u| usize::try_from(u).ok())
        .unwrap_or(def_warmup);
    let samples = map
        .get("samples")
        .and_then(sv_u64)
        .and_then(|u| usize::try_from(u).ok())
        .unwrap_or(def_samples);
    let iters = map.get("iters").and_then(sv_u64).unwrap_or(def_iters);
    (warmup, samples, iters)
}

fn parse_http_load_spec(arg: Option<&ScriptValue>) -> Result<HttpLoadSpec, String> {
    let Some(ScriptValue::Record(map)) = arg else {
        return Err("Perf.load_http! expects a spec record { url, ... }".to_owned());
    };
    let url = map
        .get("url")
        .map(sv_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Perf.load_http!: missing `url`".to_owned())?;
    let method = map
        .get("method")
        .map_or_else(|| "GET".to_owned(), sv_str);
    let concurrency = map
        .get("concurrency")
        .and_then(sv_u64)
        .and_then(|u| usize::try_from(u).ok())
        .unwrap_or(8);
    let requests = map.get("requests").and_then(sv_u64).unwrap_or(100);
    let duration_secs = map.get("duration_secs").and_then(sv_f64);
    let timeout_ms = map.get("timeout_ms").and_then(sv_u64).unwrap_or(10_000);
    let body = map.get("body").map(sv_str);
    let headers: Vec<(String, String)> = match map.get("headers") {
        Some(ScriptValue::Record(hmap)) => hmap
            .iter()
            .map(|(k, v)| (k.to_string(), sv_str(v)))
            .collect(),
        Some(ScriptValue::List(items)) => items
            .iter()
            .filter_map(|item| match item {
                ScriptValue::Tuple(pair) if pair.len() == 2 => {
                    Some((sv_str(&pair[0]), sv_str(&pair[1])))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };

    Ok(HttpLoadSpec {
        url,
        method,
        concurrency,
        requests,
        duration_secs,
        headers,
        body,
        timeout_ms,
    })
}

fn extract_bench_stats(arg: Option<&ScriptValue>, fallback_name: &str) -> Result<BenchStats, String> {
    match arg {
        Some(ScriptValue::Record(map)) => {
            let name = map
                .get("name")
                .map_or_else(|| fallback_name.to_owned(), sv_str);
            let samples_ns = parse_f64_list(map.get("samples_ns"));
            if !samples_ns.is_empty() {
                let iters = map.get("iters_per_sample").and_then(sv_u64).unwrap_or(1);
                let failures = map.get("failures").and_then(sv_u64).unwrap_or(0);
                return compute_bench_stats(&name, &samples_ns, iters, failures);
            }
            let mean_ns = map
                .get("mean_ns")
                .and_then(sv_f64)
                .ok_or_else(|| format!("missing `samples_ns` or `mean_ns` in `{name}`"))?;
            Ok(BenchStats {
                name,
                samples: map
                    .get("samples")
                    .and_then(sv_u64)
                    .and_then(|u| usize::try_from(u).ok())
                    .unwrap_or(1),
                iters_per_sample: map.get("iters_per_sample").and_then(sv_u64).unwrap_or(1),
                mean_ns,
                median_ns: map.get("median_ns").and_then(sv_f64).unwrap_or(mean_ns),
                std_dev_ns: map.get("std_dev_ns").and_then(sv_f64).unwrap_or(0.0),
                mad_ns: map.get("mad_ns").and_then(sv_f64).unwrap_or(0.0),
                min_ns: map.get("min_ns").and_then(sv_f64).unwrap_or(mean_ns),
                max_ns: map.get("max_ns").and_then(sv_f64).unwrap_or(mean_ns),
                p95_ns: map.get("p95_ns").and_then(sv_f64).unwrap_or(mean_ns),
                p99_ns: map.get("p99_ns").and_then(sv_f64).unwrap_or(mean_ns),
                ci_low_ns: map.get("ci_low_ns").and_then(sv_f64).unwrap_or(mean_ns),
                ci_high_ns: map.get("ci_high_ns").and_then(sv_f64).unwrap_or(mean_ns),
                outliers_low: map.get("outliers_low").and_then(sv_u64).unwrap_or(0),
                outliers_high: map.get("outliers_high").and_then(sv_u64).unwrap_or(0),
                throughput_ops_sec: map
                    .get("throughput_ops_sec")
                    .and_then(sv_f64)
                    .unwrap_or(0.0),
                failures: map.get("failures").and_then(sv_u64).unwrap_or(0),
                samples_ns: vec![mean_ns],
            })
        }
        Some(ScriptValue::List(items)) => {
            let samples: Vec<f64> = items.iter().filter_map(sv_f64).collect();
            compute_bench_stats(fallback_name, &samples, 1, 0)
        }
        _ => Err(format!("expected Perf result record or sample list for `{fallback_name}`")),
    }
}

fn extract_bench_list(arg: Option<&ScriptValue>) -> Vec<BenchStats> {
    match arg {
        Some(ScriptValue::List(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                if let Ok(stats) = extract_bench_stats(Some(item), &format!("bench_{idx}")) {
                    out.push(stats);
                }
            }
            out
        }
        Some(single @ ScriptValue::Record(_)) => {
            let mut out = Vec::new();
            if let Ok(stats) = extract_bench_stats(Some(single), "bench_0") {
                out.push(stats);
            }
            out
        }
        _ => Vec::new(),
    }
}

fn bench_stats_to_sv(s: BenchStats) -> ScriptValue {
    record([
        ("name", ScriptValue::str(s.name)),
        ("samples", ScriptValue::U64(u64::try_from(s.samples).unwrap_or(0))),
        ("iters_per_sample", ScriptValue::U64(s.iters_per_sample)),
        ("mean_ns", ScriptValue::F64(s.mean_ns)),
        ("mean_ms", ScriptValue::F64(round2(s.mean_ns / 1_000_000.0))),
        ("median_ns", ScriptValue::F64(s.median_ns)),
        ("std_dev_ns", ScriptValue::F64(s.std_dev_ns)),
        ("mad_ns", ScriptValue::F64(s.mad_ns)),
        ("min_ns", ScriptValue::F64(s.min_ns)),
        ("max_ns", ScriptValue::F64(s.max_ns)),
        ("p95_ns", ScriptValue::F64(s.p95_ns)),
        ("p99_ns", ScriptValue::F64(s.p99_ns)),
        ("ci_low_ns", ScriptValue::F64(s.ci_low_ns)),
        ("ci_high_ns", ScriptValue::F64(s.ci_high_ns)),
        ("outliers_low", ScriptValue::U64(s.outliers_low)),
        ("outliers_high", ScriptValue::U64(s.outliers_high)),
        ("throughput_ops_sec", ScriptValue::F64(s.throughput_ops_sec)),
        ("failures", ScriptValue::U64(s.failures)),
        (
            "samples_ns",
            ScriptValue::list(s.samples_ns.into_iter().map(ScriptValue::F64).collect()),
        ),
    ])
}

fn compare_result_to_sv(a: &BenchStats, b: &BenchStats, cmp: &WelchComparison) -> ScriptValue {
    record([
        ("baseline", ScriptValue::str(a.name.clone())),
        ("candidate", ScriptValue::str(b.name.clone())),
        ("baseline_mean_ns", ScriptValue::F64(a.mean_ns)),
        ("candidate_mean_ns", ScriptValue::F64(b.mean_ns)),
        ("change_pct", ScriptValue::F64(cmp.change_pct)),
        ("speedup", ScriptValue::F64(cmp.speedup)),
        ("t_stat", ScriptValue::F64(cmp.t_stat)),
        ("significant", ScriptValue::Bool(cmp.significant)),
        ("verdict", ScriptValue::str(cmp.verdict.clone())),
    ])
}

fn baseline_row_to_sv(r: BaselineCompareRow) -> ScriptValue {
    record([
        ("name", ScriptValue::str(r.name)),
        ("baseline_mean_ns", ScriptValue::F64(r.baseline_mean_ns)),
        ("current_mean_ns", ScriptValue::F64(r.current_mean_ns)),
        ("change_pct", ScriptValue::F64(r.change_pct)),
        ("speedup", ScriptValue::F64(r.speedup)),
        ("verdict", ScriptValue::str(r.verdict)),
        ("passed", ScriptValue::Bool(r.passed)),
    ])
}

fn criterion_entry_to_sv(c: CriterionEntry) -> ScriptValue {
    record([
        ("benchmark", ScriptValue::str(c.benchmark)),
        ("mean_ns", ScriptValue::F64(c.mean_ns)),
        ("median_ns", ScriptValue::F64(c.median_ns)),
        ("std_dev_ns", ScriptValue::F64(c.std_dev_ns)),
        ("ci_low_ns", ScriptValue::F64(c.ci_low_ns)),
        ("ci_high_ns", ScriptValue::F64(c.ci_high_ns)),
        ("change_pct", ScriptValue::F64(c.change_pct)),
        ("verdict", ScriptValue::str(c.verdict)),
    ])
}

fn http_load_to_sv(r: HttpLoadReport) -> ScriptValue {
    record([
        ("url", ScriptValue::str(r.url)),
        ("total_requests", ScriptValue::U64(r.total_requests)),
        ("ok_requests", ScriptValue::U64(r.ok_requests)),
        ("failed_requests", ScriptValue::U64(r.failed_requests)),
        ("status_2xx", ScriptValue::U64(r.status_2xx)),
        ("status_4xx", ScriptValue::U64(r.status_4xx)),
        ("status_5xx", ScriptValue::U64(r.status_5xx)),
        ("duration_secs", ScriptValue::F64(r.duration_secs)),
        ("rps", ScriptValue::F64(r.rps)),
        ("bytes_per_sec", ScriptValue::F64(r.bytes_per_sec)),
        ("mean_ms", ScriptValue::F64(r.mean_ms)),
        ("median_ms", ScriptValue::F64(r.median_ms)),
        ("p90_ms", ScriptValue::F64(r.p90_ms)),
        ("p95_ms", ScriptValue::F64(r.p95_ms)),
        ("p99_ms", ScriptValue::F64(r.p99_ms)),
        ("p999_ms", ScriptValue::F64(r.p999_ms)),
        ("min_ms", ScriptValue::F64(r.min_ms)),
        ("max_ms", ScriptValue::F64(r.max_ms)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn perf_benchmarks_roc_baselines_http_load_and_criterion_estimates() {
        // 1. Roc expression micro-benchmark + baseline save/compare
        let fast = bench_roc_expr("sum_10", "1 + 2 + 3 + 4 + 5", 3, 15, 200).expect("bench_roc");
        assert_eq!(fast.samples, 15);
        assert!(fast.mean_ns > 0.0);
        assert!(fast.ci_low_ns <= fast.ci_high_ns);

        temp::with_dir("roc-forge-perf-".into(), |dir| {
            let base_path = format!("{dir}/baseline.json");
            save_baseline_file(&base_path, std::slice::from_ref(&fast)).expect("save baseline");
            let compared = compare_against_baseline(&base_path, std::slice::from_ref(&fast), 10.0)
                .expect("compare baseline");
            assert_eq!(compared.len(), 1);
            assert!(compared[0].passed);

            // 2. Parse Criterion target/criterion/**/new/estimates.json + change/estimates.json
            let new_dir = format!("{dir}/criterion/arrow_sum/new");
            let ch_dir = format!("{dir}/criterion/arrow_sum/change");
            fs::create_dir_all(&new_dir).expect("mkdir new");
            fs::create_dir_all(&ch_dir).expect("mkdir change");
            fs::write(
                format!("{new_dir}/estimates.json"),
                r#"{"mean":{"point_estimate":12500.0,"confidence_interval":{"lower_bound":12100.0,"upper_bound":12900.0}},"median":{"point_estimate":12400.0},"std_dev":{"point_estimate":350.0}}"#,
            )
            .expect("write new est");
            fs::write(
                format!("{ch_dir}/estimates.json"),
                r#"{"mean":{"point_estimate":-0.12,"confidence_interval":{"lower_bound":-0.15,"upper_bound":-0.08}}}"#,
            )
            .expect("write change est");
            let crit = read_criterion_dir(Path::new(&format!("{dir}/criterion")))
                .expect("read criterion");
            assert_eq!(crit.len(), 1);
            assert_eq!(crit[0].benchmark, "arrow_sum");
            assert_eq!(crit[0].verdict, "improved");
            Ok::<(), String>(())
        })
        .expect("temp dir");

        // 3. Concurrent Tokio HTTP load test against a loopback server
        let url = crate::runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                for _ in 0..40 {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf).await;
                        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });
            format!("http://{addr}/health")
        });

        let report = run_http_load(&HttpLoadSpec {
            url,
            method: "GET".to_owned(),
            concurrency: 4,
            requests: 20,
            duration_secs: None,
            headers: Vec::new(),
            body: None,
            timeout_ms: 5_000,
        })
        .expect("load_http");
        assert_eq!(report.total_requests, 20);
        assert_eq!(report.status_2xx, 20);
        assert!(report.rps > 0.0);
    }
}
