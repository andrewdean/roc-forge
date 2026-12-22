//! Safe (`#![forbid(unsafe_code)]`) feature-gated native Rust stdlib for Roc 0.1.0 CLI apps
//! transpiled via `roc-forge build --emit=rs`.
//!
//! Binds `nix` (safe POSIX signals/process groups, `Flock` RAII locks, `isatty`, `statvfs`),
//! Rayon (direct parallel execution of compiled Roc closures), and optional Tokio HTTP/WS,
//! Arrow/Parquet data synthesis, Cedar policy engine, Kubernetes API, and AWS SDK modules
//! with zero FFI and zero wire serialization.
#![forbid(unsafe_code)]
#![allow(clippy::needless_pass_by_value)]

#[cfg(feature = "http")]
use std::sync::OnceLock;
#[cfg(feature = "http")]
use tokio::runtime::Runtime;

pub mod args;
#[cfg(feature = "arrow-ipc")]
pub mod arrow_ipc;
pub mod assert;
#[cfg(feature = "aws")]
pub mod aws;
#[cfg(all(feature = "script-host", feature = "aws"))]
pub mod aws_ext;
#[cfg(feature = "script-host")]
pub mod basic_cli;
#[cfg(feature = "http")]
pub mod bench;
#[cfg(feature = "cedar")]
pub mod cedar;
#[cfg(all(feature = "script-host", feature = "cedar"))]
pub mod cedar_ext;
pub mod csv_doc;
#[cfg(feature = "data")]
pub mod datagen;
#[cfg(feature = "data")]
pub mod datagen_advanced;
#[cfg(all(feature = "script-host", feature = "data"))]
pub mod data_ext;
pub mod datetime;
pub mod env;
#[cfg(all(feature = "script-host", feature = "flight"))]
pub mod flight_ext;
pub mod fs;
pub mod hash;
#[cfg(feature = "script-host")]
pub mod helm_ext;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "script-host")]
pub mod iac_ext;
pub mod json_doc;
#[cfg(feature = "k8s")]
pub mod k8s;
#[cfg(all(feature = "script-host", feature = "k8s"))]
pub mod k8s_ext;
#[cfg(all(feature = "script-host", feature = "kafka"))]
pub mod kafka_ext;
#[cfg(feature = "lakehouse")]
pub mod lakehouse;
#[cfg(feature = "http")]
pub mod net;
#[cfg(feature = "script-host")]
pub mod nix_ext;
pub mod nix_pkg;
#[cfg(feature = "script-host")]
pub mod nu_ext;
#[cfg(feature = "script-host")]
pub mod oci_ext;
pub mod par;
pub mod path;
#[cfg(all(feature = "script-host", feature = "http"))]
pub mod perf_ext;
pub mod posix;
#[cfg(all(feature = "script-host", feature = "postgres"))]
pub mod postgres_ext;
pub mod proc;
#[cfg(all(feature = "script-host", feature = "qdrant"))]
pub mod qdrant_ext;
pub mod regex;
#[cfg(feature = "script-host")]
pub mod script_host;
#[cfg(all(feature = "script-host", feature = "sqlite"))]
pub mod sqlite_ext;
#[cfg(feature = "http")]
pub mod supervisor;
pub mod temp;
pub mod term;
pub mod test_runner;
#[cfg(feature = "script-host")]
pub mod unix_ext;
#[cfg(all(feature = "script-host", feature = "valkey"))]
pub mod valkey_ext;
pub mod wire;
#[cfg(feature = "http")]
pub mod ws;
pub mod yaml;

#[cfg(feature = "http")]
pub(crate) fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to initialize Tokio multi-thread runtime")
    })
}

#[cfg(test)]
mod tests {
    use super::{hash, json_doc, par, posix, temp};

    #[test]
    fn rayon_try_map_runs_closures_in_parallel_and_preserves_order() {
        let inputs: Vec<u64> = (1..=64).collect();
        let doubled = par::try_map(inputs, |n| Ok::<u64, String>(n * 2)).expect("try_map ok");
        assert_eq!(doubled.len(), 64);
        assert_eq!(doubled[0], 2);
        assert_eq!(doubled[63], 128);

        let failed = par::try_map(vec![1u64, 2, 3, 4], |n| {
            if n == 3 {
                Err("boom at 3".to_string())
            } else {
                Ok(n)
            }
        });
        assert_eq!(failed, Err("boom at 3".to_string()));
    }

    #[test]
    fn nix_flock_prevents_concurrent_reacquire_and_releases_on_drop() {
        let lock_path = format!("/tmp/roc-cli-std-test-{}.lock", posix::pid(()));
        let inner = posix::with_exclusive_lock(lock_path.clone(), |()| {
            let nested = posix::with_exclusive_lock(lock_path.clone(), |()| Ok::<(), String>(()));
            assert!(nested.is_err(), "nested non-blocking flock must fail while held");
            Ok::<&str, String>("acquired")
        });
        assert_eq!(inner, Ok("acquired"));

        let reacquired = posix::with_exclusive_lock(lock_path.clone(), |()| Ok::<&str, String>("ok"));
        assert_eq!(reacquired, Ok("ok"));
        let _ = std::fs::remove_file(lock_path);
    }

    #[test]
    fn nix_statvfs_reports_nonzero_disk_space() {
        let mb = posix::statvfs_avail_mb("/tmp".to_string()).expect("statvfs /tmp");
        assert!(mb > 0);
    }

    #[test]
    fn temp_with_dir_cleans_up_automatically_on_drop() {
        let mut captured = String::new();
        let res = temp::with_dir("roc-cli-std-raii-".into(), |dir| {
            captured.clone_from(&dir);
            assert!(std::path::Path::new(&dir).is_dir());
            Ok::<(), String>(())
        });
        assert!(res.is_ok());
        assert!(!std::path::Path::new(&captured).exists());
    }

    #[test]
    fn json_doc_supports_json_pointer_and_dot_path_and_crypto_hash_works() {
        let raw = r#"{"imports":{"@app/shell":"/static/shared/shell.js"},"plan":[{"kind":"Artifact"}]}"#.to_string();
        assert_eq!(
            json_doc::get_str(raw.clone(), "/imports/@app~1shell".into()),
            Ok("/static/shared/shell.js".into())
        );
        assert_eq!(
            json_doc::get_str(raw, "plan.0.kind".into()),
            Ok("Artifact".into())
        );
        assert!(hash::sri_sha256(b"hello".to_vec()).starts_with("sha256-"));
        assert_eq!(
            hash::hmac_sha256_hex("secret".into(), "msg".into()).expect("hmac").len(),
            64
        );
    }

    #[cfg(feature = "data")]
    #[test]
    fn rayon_datagen_synthesizes_valid_media_corpus_and_parquet() {
        use super::datagen;

        temp::with_dir("roc-cli-std-media-".into(), |dir| {
            let assets = datagen::generate_media_corpus(dir)?;
            assert_eq!(assets.len(), 8);
            assert!(assets.iter().all(|a| a.bytes > 0));
            Ok(())
        })
        .expect("media corpus");

        temp::with_dir("roc-cli-std-pq-".into(), |dir| {
            let p1 = format!("{dir}/t1.parquet");
            let p2 = format!("{dir}/t2.parquet");
            let schema = vec![
                ("event_id".into(), "seq_id:EVT-".into()),
                ("symbol".into(), "cat:AAPL|NVDA|MSFT".into()),
                ("price".into(), "float64:100.0:900.0".into()),
                ("quantity".into(), "int64:10:5000".into()),
                ("ts".into(), "timestamp_ms:1735689600000:5".into()),
            ];
            let r1 = datagen::generate_parquet(p1.clone(), 5_000, 2_500, 42, "zstd".into(), schema.clone())?;
            let r2 = datagen::generate_parquet(p2.clone(), 5_000, 2_500, 42, "zstd".into(), schema)?;
            assert_eq!(r1.rows, 5_000);
            assert_eq!(r1.row_groups, 2);
            assert_eq!(r1.bytes, r2.bytes);
            assert_eq!(std::fs::read(&p1).expect("read p1"), std::fs::read(&p2).expect("read p2"));
            Ok(())
        })
        .expect("parquet gen");
    }

    #[cfg(feature = "cedar")]
    #[test]
    fn cedar_parses_validates_evaluates_diffs_and_audits_role_shorthand() {
        use super::cedar;

        let schema = r#"
            entity Role in [Role];
            entity User in [Role];
            entity Row = { namespace: String, venue: String };
            action "Read", "Export" appliesTo { principal: [User, Role], resource: [Row] };
        "#;
        let good_policy = r#"
            @id("rows-rls-iex")
            permit(
                principal in [Role::"reader", Role::"steward"],
                action in [Action::"Read"],
                resource is Row
            ) when {
                resource.namespace == "orders" && resource.venue == "IEX"
            };
        "#;
        let report = cedar::audit_with_schema(good_policy.into(), schema.into())
            .expect("audit good policy");
        assert!(report.passed, "expected schema audit to pass: {report:?}");
        assert_eq!(report.policy_count, 1);

        let bad_report = cedar::audit_with_schema("permit(principal, action, resource);".into(), schema.into())
            .expect("audit bad policy");
        assert!(!bad_report.passed);
        assert!(!bad_report.unrestricted_permits.is_empty());

        let entities = r#"[
            {"uid":{"type":"Role","id":"reader"},"attrs":{},"parents":[]},
            {"uid":{"type":"User","id":"bob"},"attrs":{},"parents":[{"type":"Role","id":"reader"}]},
            {"uid":{"type":"Row","id":"r1"},"attrs":{"namespace":"orders","venue":"IEX"},"parents":[]},
            {"uid":{"type":"Row","id":"r2"},"attrs":{"namespace":"orders","venue":"NASDAQ"},"parents":[]}
        ]"#;
        let batch = cedar::evaluate_batch(
            good_policy.into(),
            entities.into(),
            vec![
                (r#"User::"bob""#.into(), r#"Action::"Read""#.into(), r#"Row::"r1""#.into(), "{}".into()),
                (r#"User::"bob""#.into(), r#"Action::"Read""#.into(), r#"Row::"r2""#.into(), "{}".into()),
            ],
        )
        .expect("batch eval");
        assert!(batch[0].allowed);
        assert!(!batch[1].allowed);
    }

    #[cfg(feature = "k8s")]
    #[test]
    fn k8s_parses_multidoc_manifest_kubeconfig_and_queries_mock_apiserver() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;
        use super::{k8s, runtime};

        let yaml = r"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web-app
  namespace: apps
---
apiVersion: v1
kind: Service
metadata:
  name: web-app-svc
  namespace: apps
";
        let resources = k8s::parse_manifest(yaml.into()).expect("parse manifest");
        assert_eq!(resources.len(), 2);
        assert_eq!(resources[0].kind, "Deployment");
        assert_eq!(resources[1].name, "web-app-svc");

        let addr = runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let local = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"major":"1","minor":"32","gitVersion":"v1.32.2","gitCommit":"abc","gitTreeState":"clean","buildDate":"2026-01-01T00:00:00Z","goVersion":"go1.23","compiler":"gc","platform":"linux/arm64"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
            local
        });
        let info = k8s::cluster_version(format!("http://{addr}")).expect("k8s /version");
        assert_eq!(info.git_version, "v1.32.2");
    }

    #[cfg(feature = "aws")]
    #[test]
    fn aws_parses_arns_and_queries_mock_s3_endpoint() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;
        use super::{aws, runtime};

        let arn = aws::parse_arn("arn:aws:s3:::acme-bucket/data/a.parquet".into()).expect("arn");
        assert_eq!(arn.service, "s3");
        assert_eq!(arn.resource, "acme-bucket/data/a.parquet");
        assert!(aws::parse_arn("not-an-arn".into()).is_err());

        let addr = runtime().block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let local = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?><ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Buckets><Bucket><Name>bucket-b</Name></Bucket><Bucket><Name>bucket-a</Name></Bucket></Buckets></ListAllMyBucketsResult>"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                        xml.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
            local
        });
        let cfg = aws::with_static_creds(
            aws::config("us-east-1".into(), format!("http://{addr}"), String::new()),
            "testkey".into(),
            "testsecret".into(),
        );
        let buckets = aws::s3_list_buckets(cfg).expect("mock s3 list_buckets");
        assert_eq!(buckets, vec!["bucket-a", "bucket-b"]);
    }
}
