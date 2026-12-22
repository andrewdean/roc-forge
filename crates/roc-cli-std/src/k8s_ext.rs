//! Opt-in Kubernetes [`ScriptExtension`] exposing all 16 native `roc-cli-std::k8s` APIs
//! (`kube` + `k8s-openapi` + `serde_yaml`) to sandboxed Roc 0.1.0 scripts.
//!
//! Can be installed either in-process via `HostRegistry::install_extension(&K8sExtension)` or
//! out-of-process via the `roc-forge-ext-k8s` plugin binary (`roc-forge run --ext=k8s`).

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::k8s::{
    self, ClusterInfo, DeploymentStatus, K8sApplyResult, K8sExecOutput, K8sResourceMeta,
    K8sWatchEvent, KubeContextInfo, ManifestDiff, RolloutStatus,
};

/// Opt-in Kubernetes capability extension (`K8s.*`, 16 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct K8sExtension;

impl ScriptExtension for K8sExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("parse_manifest", "Parse multi-doc Kubernetes YAML into resource metadata list"),
            ("parse_manifest_dir", "Recursively parse all YAML manifests in a directory"),
            ("current_context", "Inspect current kubeconfig context, cluster, server, namespace"),
            ("cluster_version", "Query live Kubernetes apiserver /version"),
            ("list_resources", "List resources by api_version, kind, namespace, label_selector"),
            ("get_resource", "Fetch a single resource by api_version, kind, namespace, name"),
            ("apply_manifest", "Server-Side Apply a multi-doc YAML manifest (supports dry_run)"),
            ("delete_resource", "Delete a resource by api_version, kind, namespace, name"),
            ("wait_deployment_ready", "Wait for a Deployment to reach ready state"),
            ("pod_logs", "Read pod/container logs with tail line limit"),
            ("rollout_status", "Inspect Deployment rollout generation and replica readiness"),
            ("rollout_restart", "Trigger a rolling restart of a Deployment"),
            ("scale_deployment", "Scale a Deployment to target replicas"),
            ("pod_exec", "Execute a command inside a running Pod container"),
            ("watch_events", "Watch Kubernetes API events up to max_events / timeout_ms"),
            ("diff_manifest", "Compute dry-run Server-Side Apply diff for a YAML manifest"),
            ("render_kustomize", "Render a Kustomize directory offline via `kubectl kustomize`"),
        ];
        ExtensionMeta {
            name: "k8s".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Native Kubernetes API & YAML manifest scripting (kube + k8s-openapi)"
                .to_owned(),
            modules: vec!["K8s".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "K8s".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("K8s", "parse_manifest", |_ctx, args| {
            let yaml_src = arg_str(args, 0);
            Ok(res_to_sv(
                k8s::parse_manifest(yaml_src).map(|items| {
                    ScriptValue::list(items.into_iter().map(resource_meta_to_sv).collect())
                }),
            ))
        });

        reg.register("K8s", "parse_manifest_dir", |_ctx, args| {
            let dir_path = arg_str(args, 0);
            Ok(res_to_sv(
                k8s::parse_manifest_dir(dir_path).map(|items| {
                    ScriptValue::list(items.into_iter().map(resource_meta_to_sv).collect())
                }),
            ))
        });

        reg.register("K8s", "current_context", |_ctx, args| {
            let kc_path = arg_str(args, 0);
            Ok(res_to_sv(k8s::current_context(kc_path).map(kube_ctx_to_sv)))
        });

        reg.register("K8s", "cluster_version", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            Ok(res_to_sv(
                k8s::cluster_version(ctx_name).map(cluster_info_to_sv),
            ))
        });

        reg.register("K8s", "list_resources", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let api_version = arg_str(args, 1);
            let kind = arg_str(args, 2);
            let namespace = arg_str(args, 3);
            let label_selector = arg_str(args, 4);
            Ok(res_to_sv(
                k8s::list_resources(ctx_name, api_version, kind, namespace, label_selector).map(
                    |items| ScriptValue::list(items.into_iter().map(resource_meta_to_sv).collect()),
                ),
            ))
        });

        reg.register("K8s", "get_resource", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let api_version = arg_str(args, 1);
            let kind = arg_str(args, 2);
            let namespace = arg_str(args, 3);
            let name = arg_str(args, 4);
            Ok(res_to_sv(
                k8s::get_resource(ctx_name, api_version, kind, namespace, name)
                    .map(resource_meta_to_sv),
            ))
        });

        reg.register("K8s", "apply_manifest", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let yaml_src = arg_str(args, 1);
            let field_manager = arg_str(args, 2);
            let dry_run = arg_bool(args, 3);
            Ok(res_to_sv(
                k8s::apply_manifest(ctx_name, yaml_src, field_manager, dry_run)
                    .map(|items| ScriptValue::list(items.into_iter().map(apply_res_to_sv).collect())),
            ))
        });

        reg.register("K8s", "delete_resource", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let api_version = arg_str(args, 1);
            let kind = arg_str(args, 2);
            let namespace = arg_str(args, 3);
            let name = arg_str(args, 4);
            Ok(res_to_sv(
                k8s::delete_resource(ctx_name, api_version, kind, namespace, name)
                    .map(ScriptValue::str),
            ))
        });

        reg.register("K8s", "wait_deployment_ready", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let namespace = arg_str(args, 1);
            let name = arg_str(args, 2);
            let timeout_secs = arg_u64(args, 3);
            Ok(res_to_sv(
                k8s::wait_deployment_ready(ctx_name, namespace, name, timeout_secs)
                    .map(deploy_status_to_sv),
            ))
        });

        reg.register("K8s", "pod_logs", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let namespace = arg_str(args, 1);
            let pod_name = arg_str(args, 2);
            let container = arg_str(args, 3);
            let tail_lines = arg_i64(args, 4);
            Ok(res_to_sv(
                k8s::pod_logs(ctx_name, namespace, pod_name, container, tail_lines)
                    .map(ScriptValue::str),
            ))
        });

        reg.register("K8s", "rollout_status", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let namespace = arg_str(args, 1);
            let name = arg_str(args, 2);
            Ok(res_to_sv(
                k8s::rollout_status(ctx_name, namespace, name).map(rollout_status_to_sv),
            ))
        });

        reg.register("K8s", "rollout_restart", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let namespace = arg_str(args, 1);
            let name = arg_str(args, 2);
            Ok(res_to_sv(
                k8s::rollout_restart(ctx_name, namespace, name).map(ScriptValue::str),
            ))
        });

        reg.register("K8s", "scale_deployment", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let namespace = arg_str(args, 1);
            let name = arg_str(args, 2);
            let replicas = i32::try_from(arg_i64(args, 3)).unwrap_or(0);
            Ok(res_to_sv(
                k8s::scale_deployment(ctx_name, namespace, name, replicas)
                    .map(deploy_status_to_sv),
            ))
        });

        reg.register("K8s", "pod_exec", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let namespace = arg_str(args, 1);
            let pod_name = arg_str(args, 2);
            let container = arg_str(args, 3);
            let command = arg_str_list(args, 4);
            Ok(res_to_sv(
                k8s::pod_exec(ctx_name, namespace, pod_name, container, command)
                    .map(exec_output_to_sv),
            ))
        });

        reg.register("K8s", "watch_events", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let api_version = arg_str(args, 1);
            let kind = arg_str(args, 2);
            let namespace = arg_str(args, 3);
            let max_events = arg_u64(args, 4);
            let timeout_ms = arg_u64(args, 5);
            Ok(res_to_sv(
                k8s::watch_events(
                    ctx_name,
                    api_version,
                    kind,
                    namespace,
                    max_events,
                    timeout_ms,
                )
                .map(|evs| ScriptValue::list(evs.into_iter().map(watch_ev_to_sv).collect())),
            ))
        });

        reg.register("K8s", "diff_manifest", |_ctx, args| {
            let ctx_name = arg_str(args, 0);
            let yaml_text = arg_str(args, 1);
            Ok(res_to_sv(
                k8s::diff_manifest(ctx_name, yaml_text)
                    .map(|diffs| ScriptValue::list(diffs.into_iter().map(diff_to_sv).collect())),
            ))
        });

        reg.register("K8s", "render_kustomize", |_ctx, args| {
            let dir = arg_str(args, 0);
            let out = std::process::Command::new("kubectl")
                .args(["kustomize", &dir])
                .output()
                .map_err(|e| format!("failed to run `kubectl kustomize`: {e}"))
                .and_then(|o| {
                    if o.status.success() {
                        Ok(ScriptValue::str(
                            String::from_utf8_lossy(&o.stdout).into_owned(),
                        ))
                    } else {
                        Err(format!(
                            "`kubectl kustomize {dir}` failed: {}",
                            String::from_utf8_lossy(&o.stderr).trim()
                        ))
                    }
                });
            Ok(res_to_sv(out))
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

fn arg_u64(args: &[ScriptValue], idx: usize) -> u64 {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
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

fn kv_pairs_to_sv(pairs: Vec<(String, String)>) -> ScriptValue {
    ScriptValue::list(
        pairs
            .into_iter()
            .map(|(k, v)| ScriptValue::tuple(vec![ScriptValue::str(k), ScriptValue::str(v)]))
            .collect(),
    )
}

fn resource_meta_to_sv(m: K8sResourceMeta) -> ScriptValue {
    rec(vec![
        ("api_version", ScriptValue::str(m.api_version)),
        ("kind", ScriptValue::str(m.kind)),
        ("name", ScriptValue::str(m.name)),
        ("namespace", ScriptValue::str(m.namespace)),
        ("labels", kv_pairs_to_sv(m.labels)),
        ("annotations", kv_pairs_to_sv(m.annotations)),
        ("json_body", ScriptValue::str(m.json_body)),
    ])
}

fn kube_ctx_to_sv(c: KubeContextInfo) -> ScriptValue {
    rec(vec![
        ("current_context", ScriptValue::str(c.current_context)),
        ("cluster_name", ScriptValue::str(c.cluster_name)),
        ("server_url", ScriptValue::str(c.server_url)),
        ("namespace", ScriptValue::str(c.namespace)),
        ("user_name", ScriptValue::str(c.user_name)),
    ])
}

fn cluster_info_to_sv(c: ClusterInfo) -> ScriptValue {
    rec(vec![
        ("git_version", ScriptValue::str(c.git_version)),
        ("major", ScriptValue::str(c.major)),
        ("minor", ScriptValue::str(c.minor)),
        ("platform", ScriptValue::str(c.platform)),
    ])
}

fn apply_res_to_sv(r: K8sApplyResult) -> ScriptValue {
    rec(vec![
        ("api_version", ScriptValue::str(r.api_version)),
        ("kind", ScriptValue::str(r.kind)),
        ("name", ScriptValue::str(r.name)),
        ("namespace", ScriptValue::str(r.namespace)),
        ("dry_run", ScriptValue::Bool(r.dry_run)),
        ("resource_version", ScriptValue::str(r.resource_version)),
    ])
}

fn deploy_status_to_sv(d: DeploymentStatus) -> ScriptValue {
    rec(vec![
        ("name", ScriptValue::str(d.name)),
        ("namespace", ScriptValue::str(d.namespace)),
        ("desired_replicas", ScriptValue::I64(i64::from(d.desired_replicas))),
        ("ready_replicas", ScriptValue::I64(i64::from(d.ready_replicas))),
        ("updated_replicas", ScriptValue::I64(i64::from(d.updated_replicas))),
        ("available_replicas", ScriptValue::I64(i64::from(d.available_replicas))),
        ("ready", ScriptValue::Bool(d.ready)),
    ])
}

fn rollout_status_to_sv(r: RolloutStatus) -> ScriptValue {
    rec(vec![
        ("name", ScriptValue::str(r.name)),
        ("namespace", ScriptValue::str(r.namespace)),
        ("desired_replicas", ScriptValue::I64(i64::from(r.desired_replicas))),
        ("ready_replicas", ScriptValue::I64(i64::from(r.ready_replicas))),
        ("updated_replicas", ScriptValue::I64(i64::from(r.updated_replicas))),
        ("available_replicas", ScriptValue::I64(i64::from(r.available_replicas))),
        ("generation", ScriptValue::I64(r.generation)),
        ("observed_generation", ScriptValue::I64(r.observed_generation)),
        ("ready", ScriptValue::Bool(r.ready)),
    ])
}

fn exec_output_to_sv(o: K8sExecOutput) -> ScriptValue {
    rec(vec![
        ("stdout", ScriptValue::str(o.stdout)),
        ("stderr", ScriptValue::str(o.stderr)),
        ("status", ScriptValue::str(o.status)),
    ])
}

fn watch_ev_to_sv(e: K8sWatchEvent) -> ScriptValue {
    rec(vec![
        ("event_type", ScriptValue::str(e.event_type)),
        ("kind", ScriptValue::str(e.kind)),
        ("name", ScriptValue::str(e.name)),
        ("namespace", ScriptValue::str(e.namespace)),
        ("resource_version", ScriptValue::str(e.resource_version)),
    ])
}

fn diff_to_sv(d: ManifestDiff) -> ScriptValue {
    rec(vec![
        ("api_version", ScriptValue::str(d.api_version)),
        ("kind", ScriptValue::str(d.kind)),
        ("name", ScriptValue::str(d.name)),
        ("namespace", ScriptValue::str(d.namespace)),
        ("status", ScriptValue::str(d.status)),
        ("summary", ScriptValue::str(d.summary)),
    ])
}

#[cfg(test)]
mod tests {
    use roc_forge_eval::eval_module_function;
    use roc_forge_script::{CapabilityProfile, EvalBudget, ScriptContext};

    use super::*;

    #[test]
    fn k8s_extension_is_opt_in_and_parses_manifests_in_roc_script() {
        let script = r#"
app [audit] { cli: platform "roc-cli-std" }
import cli.K8s

audit = |yaml| {
    resources = K8s.parse_manifest!(yaml)?
    Ok(resources.len())
}
"#;
        let yaml = "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: demo\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: api\n  namespace: demo\n";

        // Without installing K8sExtension, calling K8s.* MUST fail closed.
        let empty = HostRegistry::empty();
        let err = eval_module_function(
            "K8sAudit",
            script,
            "audit",
            &[ScriptValue::str(yaml)],
            CapabilityProfile::Unrestricted,
            &empty,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
        )
        .expect_err("K8s must not be available unless opted in");
        assert_eq!(err.code(), "ERR_SCRIPT_CAPABILITY_DENIED");

        // After explicitly installing K8sExtension, K8s.parse_manifest! succeeds!
        let mut host = HostRegistry::empty();
        let meta = host.install_extension(&K8sExtension).expect("install k8s");
        assert_eq!(meta.name, "k8s");
        assert_eq!(meta.functions.len(), 17);

        let out = eval_module_function(
            "K8sAudit",
            script,
            "audit",
            &[ScriptValue::str(yaml)],
            CapabilityProfile::allow_list(["K8s"]),
            &host,
            &ScriptContext::default(),
            EvalBudget::cli_default(),
        )
        .expect("k8s script succeeds after opt-in");
        assert_eq!(out.value, ScriptValue::ok(ScriptValue::I64(2)));
    }
}
