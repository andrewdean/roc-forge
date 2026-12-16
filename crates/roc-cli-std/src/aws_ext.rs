//! Opt-in AWS [`ScriptExtension`] exposing all 23 native `roc-cli-std::aws` APIs
//! (S3/`RustFS`, STS, EKS, Secrets Manager, IAM, `CloudWatch` Logs, ARN parser) to Roc 0.1.0 scripts.
//!
//! Install via `roc-forge ext install crates/roc-cli-std --features script-host,aws --bin roc-forge-ext-aws`,
//! then opt in via `roc-forge run --ext=aws script.roc` or `[extensions] enabled = ["aws"]`.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::aws::{
    self, AwsArn, AwsConfig, CallerIdentity, CwLogEvent, EksClusterInfo, IamEvalResult,
    IamRoleInfo, S3HeadResult, S3Object,
};

/// Opt-in AWS SDK capability extension (`Aws.*`, 23 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct AwsExtension;

impl ScriptExtension for AwsExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("config", "Build AwsConfig(region, endpoint_url, profile)"),
            ("with_static_creds", "Attach static access_key_id and secret_access_key to AwsConfig"),
            ("with_path_style", "Toggle S3 path-style addressing (for RustFS / MinIO)"),
            ("parse_arn", "Parse and validate an AWS ARN into partition/service/region/account/resource"),
            ("s3_list_buckets", "List all S3 / RustFS buckets"),
            ("s3_ensure_bucket", "Create S3 bucket if missing (returns True if newly created)"),
            ("s3_list_objects", "List S3 objects under bucket/prefix up to max_keys"),
            ("s3_head_object", "Fetch S3 object metadata (content_length, etag, content_type)"),
            ("s3_put_utf8", "Upload a UTF-8 string object to S3"),
            ("s3_get_utf8", "Download a UTF-8 string object from S3"),
            ("s3_put_bytes", "Upload raw bytes to S3"),
            ("s3_get_bytes", "Download raw bytes from S3"),
            ("s3_delete_object", "Delete an object from S3"),
            ("sts_caller_identity", "Query STS GetCallerIdentity (account, arn, user_id)"),
            ("eks_list_clusters", "List EKS cluster names in region"),
            ("eks_describe_cluster", "Describe EKS cluster status, version, endpoint, arn"),
            ("eks_kubeconfig_yaml", "Generate kubeconfig YAML for an EKS cluster"),
            ("secrets_get_string", "Read a secret string value from AWS Secrets Manager"),
            ("iam_list_roles", "List IAM roles matching path_prefix"),
            ("iam_list_role_policies", "List inline + attached managed policies on an IAM role"),
            ("iam_simulate_principal_policy", "Simulate IAM actions against resources for a principal ARN"),
            ("cw_list_log_groups", "List CloudWatch Logs log groups matching prefix"),
            ("cw_filter_log_events", "Filter CloudWatch Logs events by pattern up to limit"),
        ];
        ExtensionMeta {
            name: "aws".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Native AWS SDK scripting (S3/RustFS, STS, EKS, Secrets Manager, IAM, CloudWatch)"
                .to_owned(),
            modules: vec!["Aws".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Aws".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Aws", "config", |_ctx, args| {
            let cfg = aws::config(arg_str(args, 0), arg_str(args, 1), arg_str(args, 2));
            Ok(aws_cfg_to_sv(cfg))
        });

        reg.register("Aws", "with_static_creds", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            let next = aws::with_static_creds(cfg, arg_str(args, 1), arg_str(args, 2));
            Ok(aws_cfg_to_sv(next))
        });

        reg.register("Aws", "with_path_style", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            let next = aws::with_path_style(cfg, arg_bool(args, 1));
            Ok(aws_cfg_to_sv(next))
        });

        reg.register("Aws", "parse_arn", |_ctx, args| {
            Ok(res_to_sv(aws::parse_arn(arg_str(args, 0)).map(arn_to_sv)))
        });

        reg.register("Aws", "s3_list_buckets", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(aws::s3_list_buckets(cfg).map(|bs| {
                ScriptValue::list(bs.into_iter().map(ScriptValue::str).collect())
            })))
        });

        reg.register("Aws", "s3_ensure_bucket", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::s3_ensure_bucket(cfg, arg_str(args, 1)).map(ScriptValue::Bool),
            ))
        });

        reg.register("Aws", "s3_list_objects", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            let max_keys = i32::try_from(arg_i64(args, 3)).unwrap_or(1000);
            Ok(res_to_sv(
                aws::s3_list_objects(cfg, arg_str(args, 1), arg_str(args, 2), max_keys).map(
                    |objs| ScriptValue::list(objs.into_iter().map(s3_obj_to_sv).collect()),
                ),
            ))
        });

        reg.register("Aws", "s3_head_object", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::s3_head_object(cfg, arg_str(args, 1), arg_str(args, 2)).map(s3_head_to_sv),
            ))
        });

        reg.register("Aws", "s3_put_utf8", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::s3_put_utf8(
                    cfg,
                    arg_str(args, 1),
                    arg_str(args, 2),
                    arg_str(args, 3),
                    arg_str(args, 4),
                )
                .map(ScriptValue::str),
            ))
        });

        reg.register("Aws", "s3_get_utf8", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::s3_get_utf8(cfg, arg_str(args, 1), arg_str(args, 2)).map(ScriptValue::str),
            ))
        });

        reg.register("Aws", "s3_put_bytes", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            let data = arg_bytes(args, 3);
            Ok(res_to_sv(
                aws::s3_put_bytes(cfg, arg_str(args, 1), arg_str(args, 2), data)
                    .map(ScriptValue::str),
            ))
        });

        reg.register("Aws", "s3_get_bytes", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::s3_get_bytes(cfg, arg_str(args, 1), arg_str(args, 2))
                    .map(|b| ScriptValue::Bytes(Arc::from(b))),
            ))
        });

        reg.register("Aws", "s3_delete_object", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::s3_delete_object(cfg, arg_str(args, 1), arg_str(args, 2))
                    .map(|()| ScriptValue::Unit),
            ))
        });

        reg.register("Aws", "sts_caller_identity", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::sts_caller_identity(cfg).map(caller_id_to_sv),
            ))
        });

        reg.register("Aws", "eks_list_clusters", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(aws::eks_list_clusters(cfg).map(|cs| {
                ScriptValue::list(cs.into_iter().map(ScriptValue::str).collect())
            })))
        });

        reg.register("Aws", "eks_describe_cluster", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::eks_describe_cluster(cfg, arg_str(args, 1)).map(eks_info_to_sv),
            ))
        });

        reg.register("Aws", "eks_kubeconfig_yaml", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::eks_kubeconfig_yaml(cfg, arg_str(args, 1)).map(ScriptValue::str),
            ))
        });

        reg.register("Aws", "secrets_get_string", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::secrets_get_string(cfg, arg_str(args, 1)).map(ScriptValue::str),
            ))
        });

        reg.register("Aws", "iam_list_roles", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(aws::iam_list_roles(cfg, arg_str(args, 1)).map(
                |roles| ScriptValue::list(roles.into_iter().map(iam_role_to_sv).collect()),
            )))
        });

        reg.register("Aws", "iam_list_role_policies", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::iam_list_role_policies(cfg, arg_str(args, 1))
                    .map(|ps| ScriptValue::list(ps.into_iter().map(ScriptValue::str).collect())),
            ))
        });

        reg.register("Aws", "iam_simulate_principal_policy", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(
                aws::iam_simulate_principal_policy(
                    cfg,
                    arg_str(args, 1),
                    arg_str_list(args, 2),
                    arg_str_list(args, 3),
                )
                .map(|rs| ScriptValue::list(rs.into_iter().map(iam_eval_to_sv).collect())),
            ))
        });

        reg.register("Aws", "cw_list_log_groups", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            Ok(res_to_sv(aws::cw_list_log_groups(cfg, arg_str(args, 1)).map(
                |gs| ScriptValue::list(gs.into_iter().map(ScriptValue::str).collect()),
            )))
        });

        reg.register("Aws", "cw_filter_log_events", |_ctx, args| {
            let cfg = sv_to_aws_cfg(args.first());
            let limit = i32::try_from(arg_i64(args, 3)).unwrap_or(50);
            Ok(res_to_sv(
                aws::cw_filter_log_events(cfg, arg_str(args, 1), arg_str(args, 2), limit)
                    .map(|evs| ScriptValue::list(evs.into_iter().map(cw_event_to_sv).collect())),
            ))
        });

        Ok(())
    }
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

fn arg_bool(args: &[ScriptValue], idx: usize) -> bool {
    matches!(args.get(idx), Some(ScriptValue::Bool(true)))
}

fn arg_i64(args: &[ScriptValue], idx: usize) -> i64 {
    match args.get(idx) {
        Some(ScriptValue::I64(n)) => *n,
        Some(ScriptValue::U64(n)) => i64::try_from(*n).unwrap_or(i64::MAX),
        _ => 0,
    }
}

fn arg_bytes(args: &[ScriptValue], idx: usize) -> Vec<u8> {
    match args.get(idx) {
        Some(ScriptValue::Bytes(b)) => b.to_vec(),
        Some(ScriptValue::Str(s)) => s.as_bytes().to_vec(),
        Some(ScriptValue::List(items)) => items
            .iter()
            .filter_map(|v| match v {
                ScriptValue::I64(n) => u8::try_from(*n).ok(),
                ScriptValue::U64(n) => u8::try_from(*n).ok(),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn arg_str_list(args: &[ScriptValue], idx: usize) -> Vec<String> {
    match args.get(idx) {
        Some(ScriptValue::List(items)) => items
            .iter()
            .map(|v| match v {
                ScriptValue::Str(s) => s.to_string(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn rec(entries: Vec<(&str, ScriptValue)>) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in entries {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn get_field_str(map: &BTreeMap<Arc<str>, ScriptValue>, key: &str) -> String {
    match map.get(key) {
        Some(ScriptValue::Str(s)) => s.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn sv_to_aws_cfg(val: Option<&ScriptValue>) -> AwsConfig {
    let Some(ScriptValue::Record(map)) = val else {
        return aws::config(String::new(), String::new(), String::new());
    };
    AwsConfig {
        region: get_field_str(map, "region"),
        endpoint_url: get_field_str(map, "endpoint_url"),
        profile: get_field_str(map, "profile"),
        access_key_id: get_field_str(map, "access_key_id"),
        secret_access_key: get_field_str(map, "secret_access_key"),
        force_path_style: matches!(map.get("force_path_style"), Some(ScriptValue::Bool(true))),
    }
}

fn aws_cfg_to_sv(c: AwsConfig) -> ScriptValue {
    rec(vec![
        ("region", ScriptValue::str(c.region)),
        ("endpoint_url", ScriptValue::str(c.endpoint_url)),
        ("profile", ScriptValue::str(c.profile)),
        ("access_key_id", ScriptValue::str(c.access_key_id)),
        ("secret_access_key", ScriptValue::str(c.secret_access_key)),
        ("force_path_style", ScriptValue::Bool(c.force_path_style)),
    ])
}

fn arn_to_sv(a: AwsArn) -> ScriptValue {
    rec(vec![
        ("raw", ScriptValue::str(a.raw)),
        ("partition", ScriptValue::str(a.partition)),
        ("service", ScriptValue::str(a.service)),
        ("region", ScriptValue::str(a.region)),
        ("account_id", ScriptValue::str(a.account_id)),
        ("resource", ScriptValue::str(a.resource)),
    ])
}

fn s3_obj_to_sv(o: S3Object) -> ScriptValue {
    rec(vec![
        ("key", ScriptValue::str(o.key)),
        ("size", ScriptValue::U64(o.size)),
        ("etag", ScriptValue::str(o.etag)),
        ("last_modified", ScriptValue::str(o.last_modified)),
    ])
}

fn s3_head_to_sv(h: S3HeadResult) -> ScriptValue {
    rec(vec![
        ("bucket", ScriptValue::str(h.bucket)),
        ("key", ScriptValue::str(h.key)),
        ("content_length", ScriptValue::U64(h.content_length)),
        ("etag", ScriptValue::str(h.etag)),
        ("content_type", ScriptValue::str(h.content_type)),
    ])
}

fn caller_id_to_sv(c: CallerIdentity) -> ScriptValue {
    rec(vec![
        ("account", ScriptValue::str(c.account)),
        ("arn", ScriptValue::str(c.arn)),
        ("user_id", ScriptValue::str(c.user_id)),
    ])
}

fn eks_info_to_sv(e: EksClusterInfo) -> ScriptValue {
    rec(vec![
        ("name", ScriptValue::str(e.name)),
        ("status", ScriptValue::str(e.status)),
        ("version", ScriptValue::str(e.version)),
        ("endpoint", ScriptValue::str(e.endpoint)),
        ("arn", ScriptValue::str(e.arn)),
    ])
}

fn iam_role_to_sv(r: IamRoleInfo) -> ScriptValue {
    rec(vec![
        ("role_name", ScriptValue::str(r.role_name)),
        ("arn", ScriptValue::str(r.arn)),
        ("path", ScriptValue::str(r.path)),
        ("description", ScriptValue::str(r.description)),
    ])
}

fn iam_eval_to_sv(e: IamEvalResult) -> ScriptValue {
    rec(vec![
        ("action", ScriptValue::str(e.action)),
        ("resource", ScriptValue::str(e.resource)),
        ("decision", ScriptValue::str(e.decision)),
    ])
}

fn cw_event_to_sv(e: CwLogEvent) -> ScriptValue {
    rec(vec![
        ("timestamp_ms", ScriptValue::I64(e.timestamp_ms)),
        ("log_stream", ScriptValue::str(e.log_stream)),
        ("message", ScriptValue::str(e.message)),
    ])
}

#[cfg(test)]
mod tests {
    use roc_forge_eval::eval_module_function;
    use roc_forge_script::{CapabilityProfile, EvalBudget, ScriptContext};

    use super::*;

    #[test]
    fn aws_extension_is_opt_in_and_parses_arns_in_roc_script() {
        let script = r#"
app [inspect_arn] { cli: platform "roc-cli-std" }
import cli.Aws

inspect_arn = |raw| {
    arn = Aws.parse_arn(raw)?
    Ok("${arn.service}:${arn.resource}")
}
"#;
        let sample = "arn:aws:s3:::acme-lakehouse/positions/daily.parquet";

        // Denied when not opted in
        let err = eval_module_function(
            "AwsInspect",
            script,
            "inspect_arn",
            &[ScriptValue::str(sample)],
            CapabilityProfile::Unrestricted,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::cli_default(),
        )
        .expect_err("Aws must be denied without opt-in");
        assert_eq!(err.code(), "ERR_SCRIPT_CAPABILITY_DENIED");

        // Succeeds after installing AwsExtension
        let mut host = HostRegistry::empty();
        let meta = host.install_extension(&AwsExtension).expect("install aws");
        assert_eq!(meta.name, "aws");
        assert_eq!(meta.functions.len(), 23);

        let out = eval_module_function(
            "AwsInspect",
            script,
            "inspect_arn",
            &[ScriptValue::str(sample)],
            CapabilityProfile::allow_list(["Aws"]),
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
        )
        .expect("aws script succeeds after opt-in");
        assert_eq!(
            out.value,
            ScriptValue::ok(ScriptValue::str("s3:acme-lakehouse/positions/daily.parquet"))
        );
    }
}
