//! Opt-in Helm v3 [`ScriptExtension`] exposing `Helm.*` under `#![forbid(unsafe_code)]`.
//!
//! Supports offline `Helm.template!` (for static GitOps/policy verification in Roc `expect` tests)
//! as well as live `repo_add`, `upgrade_install`, `status`, `rollback`, and `uninstall`.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

fn run_helm(args: &[String]) -> Result<String, String> {
    let out = Command::new("helm")
        .args(args)
        .output()
        .map_err(|e| format!("failed to execute `helm`: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "`helm {}` failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Builds deterministic CLI arguments for `helm template` or `helm upgrade --install`.
#[must_use]
pub fn build_helm_render_args(
    release: &str,
    chart: &str,
    namespace: &str,
    values_files: &[String],
    set_overrides: &[String],
) -> Vec<String> {
    let mut args = vec![
        "template".to_owned(),
        release.to_owned(),
        chart.to_owned(),
        "--namespace".to_owned(),
        namespace.to_owned(),
    ];
    for vf in values_files {
        args.push("-f".to_owned());
        args.push(vf.clone());
    }
    for ov in set_overrides {
        args.push("--set".to_owned());
        args.push(ov.clone());
    }
    args
}

/// Opt-in Helm v3 capability extension (`Helm.*`, 7 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct HelmExtension;

impl ScriptExtension for HelmExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("version", "Return installed `helm version --short` string"),
            ("repo_add", "Ensure a Helm chart repository is registered and updated"),
            ("template", "Render a Helm chart offline to multi-doc Kubernetes YAML"),
            ("upgrade_install", "Idempotently run `helm upgrade --install --wait` against a kube context"),
            ("status", "Fetch JSON status of a deployed Helm release"),
            ("rollback", "Roll back a Helm release to a previous revision"),
            ("uninstall", "Uninstall a Helm release from a namespace"),
        ];
        ExtensionMeta {
            name: "helm".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Typed Helm v3 chart templating, diffing, upgrades, and rollbacks".to_owned(),
            modules: vec!["Helm".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Helm".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Helm", "version", |_ctx, _args| {
            Ok(res_to_sv(
                run_helm(&["version".to_owned(), "--short".to_owned()])
                    .map(|s| ScriptValue::str(s.trim().to_owned())),
            ))
        });

        reg.register("Helm", "repo_add", |_ctx, args| {
            let name = arg_str(args, 0);
            let url = arg_str(args, 1);
            let res = run_helm(&[
                "repo".to_owned(),
                "add".to_owned(),
                "--force-update".to_owned(),
                name.clone(),
                url,
            ])
            .and_then(|_| run_helm(&["repo".to_owned(), "update".to_owned(), name]))
            .map(ScriptValue::str);
            Ok(res_to_sv(res))
        });

        reg.register("Helm", "template", |_ctx, args| {
            let release = arg_str(args, 0);
            let chart = arg_str(args, 1);
            let namespace = arg_str(args, 2);
            let values_files = arg_str_list(args, 3);
            let set_overrides = arg_str_list(args, 4);
            let cli = build_helm_render_args(&release, &chart, &namespace, &values_files, &set_overrides);
            Ok(res_to_sv(run_helm(&cli).map(ScriptValue::str)))
        });

        reg.register("Helm", "upgrade_install", |_ctx, args| {
            let kube_ctx = arg_str(args, 0);
            let release = arg_str(args, 1);
            let chart = arg_str(args, 2);
            let version = arg_str(args, 3);
            let namespace = arg_str(args, 4);
            let values_files = arg_str_list(args, 5);
            let set_overrides = arg_str_list(args, 6);
            let timeout = arg_str(args, 7);

            let mut cli = vec![
                "upgrade".to_owned(),
                "--install".to_owned(),
                release,
                chart,
                "--namespace".to_owned(),
                namespace,
                "--create-namespace".to_owned(),
                "--wait".to_owned(),
                "--timeout".to_owned(),
                if timeout.is_empty() { "10m".to_owned() } else { timeout },
            ];
            if !kube_ctx.is_empty() {
                cli.push("--kube-context".to_owned());
                cli.push(kube_ctx);
            }
            if !version.is_empty() {
                cli.push("--version".to_owned());
                cli.push(version);
            }
            for vf in values_files {
                cli.push("-f".to_owned());
                cli.push(vf);
            }
            for ov in set_overrides {
                cli.push("--set".to_owned());
                cli.push(ov);
            }
            Ok(res_to_sv(run_helm(&cli).map(ScriptValue::str)))
        });

        reg.register("Helm", "status", |_ctx, args| {
            let kube_ctx = arg_str(args, 0);
            let release = arg_str(args, 1);
            let namespace = arg_str(args, 2);
            let mut cli = vec![
                "status".to_owned(),
                release,
                "--namespace".to_owned(),
                namespace,
                "-o".to_owned(),
                "json".to_owned(),
            ];
            if !kube_ctx.is_empty() {
                cli.push("--kube-context".to_owned());
                cli.push(kube_ctx);
            }
            Ok(res_to_sv(
                run_helm(&cli).and_then(|raw| {
                    serde_json::from_str::<serde_json::Value>(&raw)
                        .map(|v| ScriptValue::from_json(&v))
                        .map_err(|e| format!("invalid helm status json: {e}"))
                }),
            ))
        });

        reg.register("Helm", "rollback", |_ctx, args| {
            let kube_ctx = arg_str(args, 0);
            let release = arg_str(args, 1);
            let namespace = arg_str(args, 2);
            let revision = arg_str(args, 3);
            let mut cli = vec![
                "rollback".to_owned(),
                release,
                revision,
                "--namespace".to_owned(),
                namespace,
                "--wait".to_owned(),
            ];
            if !kube_ctx.is_empty() {
                cli.push("--kube-context".to_owned());
                cli.push(kube_ctx);
            }
            Ok(res_to_sv(run_helm(&cli).map(ScriptValue::str)))
        });

        reg.register("Helm", "uninstall", |_ctx, args| {
            let kube_ctx = arg_str(args, 0);
            let release = arg_str(args, 1);
            let namespace = arg_str(args, 2);
            let mut cli = vec![
                "uninstall".to_owned(),
                release,
                "--namespace".to_owned(),
                namespace,
            ];
            if !kube_ctx.is_empty() {
                cli.push("--kube-context".to_owned());
                cli.push(kube_ctx);
            }
            Ok(res_to_sv(run_helm(&cli).map(ScriptValue::str)))
        });

        Ok(())
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    args.get(idx).map_or_else(String::new, sv_to_str)
}

fn arg_str_list(args: &[ScriptValue], idx: usize) -> Vec<String> {
    match args.get(idx) {
        Some(ScriptValue::List(items)) => items.iter().map(sv_to_str).collect(),
        _ => Vec::new(),
    }
}

fn sv_to_str(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn res_to_sv(r: Result<ScriptValue, String>) -> ScriptValue {
    match r {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

#[allow(dead_code)]
fn rec(fields: Vec<(&str, ScriptValue)>) -> ScriptValue {
    let mut map = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::Record(Arc::new(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helm_extension_registers_and_builds_deterministic_template_args() {
        let mut host = HostRegistry::empty();
        let meta = host.install_extension(&HelmExtension).expect("install helm");
        assert_eq!(meta.name, "helm");
        assert_eq!(meta.functions.len(), 7);

        let args = build_helm_render_args(
            "cilium",
            "cilium/cilium",
            "kube-system",
            &["common.yaml".to_owned(), "eks.yaml".to_owned()],
            &["ipam.mode=eni".to_owned()],
        );
        assert_eq!(
            args,
            vec![
                "template",
                "cilium",
                "cilium/cilium",
                "--namespace",
                "kube-system",
                "-f",
                "common.yaml",
                "-f",
                "eks.yaml",
                "--set",
                "ipam.mode=eni",
            ]
        );
    }
}
