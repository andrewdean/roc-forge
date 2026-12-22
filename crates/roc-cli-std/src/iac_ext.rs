//! Opt-in Infrastructure-as-Code [`ScriptExtension`] exposing `Iac.*` under `#![forbid(unsafe_code)]`.
//!
//! Defaults to **`OpenTofu` (`tofu`)** with **Terraform (`terraform`)** as a first-class selectable
//! engine, returning structured plan summaries and JSON outputs directly to Roc topology compilers.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};
use serde_json::Value;

/// Supported `IaC` CLI engine (`OpenTofu` default, Terraform opt-in).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IacEngine {
    OpenTofu,
    Terraform,
}

impl IacEngine {
    /// Parses `"tofu"` / `"opentofu"` / `""` (default) or `"terraform"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "tofu" | "opentofu" => Ok(Self::OpenTofu),
            "terraform" | "tf" => Ok(Self::Terraform),
            other => Err(format!(
                "unsupported IaC engine `{other}` (expected `opentofu` or `terraform`)"
            )),
        }
    }

    #[must_use]
    pub const fn binary(self) -> &'static str {
        match self {
            Self::OpenTofu => "tofu",
            Self::Terraform => "terraform",
        }
    }
}

/// Structured summary extracted from `tofu show -json <planfile>` / `terraform show -json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IacPlanSummary {
    pub add: u64,
    pub change: u64,
    pub destroy: u64,
    pub replace: u64,
    pub has_destructive_changes: bool,
}

/// Parses a Terraform/OpenTofu JSON plan document into a typed [`IacPlanSummary`].
pub fn summarize_plan_json(raw_json: &str) -> Result<IacPlanSummary, String> {
    let doc: Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid IaC plan JSON: {e}"))?;
    let mut add = 0u64;
    let mut change = 0u64;
    let mut destroy = 0u64;
    let mut replace = 0u64;

    if let Some(changes) = doc.get("resource_changes").and_then(Value::as_array) {
        for rc in changes {
            let actions: Vec<&str> = rc
                .get("change")
                .and_then(|c| c.get("actions"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            match actions.as_slice() {
                ["create"] => add += 1,
                ["update"] => change += 1,
                ["delete"] => destroy += 1,
                ["delete", "create"] | ["create", "delete"] => replace += 1,
                _ => {}
            }
        }
    }
    Ok(IacPlanSummary {
        add,
        change,
        destroy,
        replace,
        has_destructive_changes: destroy > 0 || replace > 0,
    })
}

/// Flattens `{ "<name>": { "value": <v>, "sensitive": <bool> } }` from `tofu output -json`.
pub fn parse_outputs_json(raw_json: &str) -> Result<Value, String> {
    let doc: Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid IaC output JSON: {e}"))?;
    let Some(obj) = doc.as_object() else {
        return Err("expected JSON object from `output -json`".to_owned());
    };
    let mut out = serde_json::Map::new();
    for (k, entry) in obj {
        if let Some(val) = entry.get("value") {
            out.insert(k.clone(), val.clone());
        }
    }
    Ok(Value::Object(out))
}

fn run_iac(engine: IacEngine, workdir: &str, args: &[String]) -> Result<String, String> {
    let mut cmd = Command::new(engine.binary());
    if !workdir.is_empty() {
        cmd.current_dir(workdir);
    }
    let out = cmd
        .args(args)
        .output()
        .map_err(|e| format!("failed to run `{}`: {e}", engine.binary()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "`{} {}` failed ({}): {}",
            engine.binary(),
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Opt-in Infrastructure-as-Code extension (`Iac.*`, 6 functions; `OpenTofu` default + Terraform option).
#[derive(Debug, Default, Clone, Copy)]
pub struct IacExtension;

impl ScriptExtension for IacExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("version", "Return installed OpenTofu (`opentofu`) or Terraform (`terraform`) version"),
            ("init", "Initialize an OpenTofu/Terraform working directory (`init -input=false`)"),
            ("validate", "Validate an OpenTofu/Terraform module (`validate -json`)"),
            ("plan_summary", "Run plan + show -json and return { add, change, destroy, replace, has_destructive_changes }"),
            ("summarize_plan_json", "Pure parser for OpenTofu/Terraform JSON plan documents"),
            ("outputs", "Read flattened JSON outputs (`output -json`) to feed into Roc topology compilers"),
        ];
        ExtensionMeta {
            name: "iac".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "OpenTofu (default) and Terraform IaC planning, validation, and output extraction".to_owned(),
            modules: vec!["Iac".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Iac".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Iac", "version", |_ctx, args| {
            let res = IacEngine::parse(&arg_str(args, 0))
                .and_then(|eng| run_iac(eng, "", &["version".to_owned(), "-json".to_owned()]))
                .and_then(|raw| {
                    serde_json::from_str::<Value>(&raw)
                        .map(|v| ScriptValue::from_json(&v))
                        .map_err(|e| format!("invalid version json: {e}"))
                });
            Ok(res_to_sv(res))
        });

        reg.register("Iac", "init", |_ctx, args| {
            let eng_raw = arg_str(args, 0);
            let workdir = arg_str(args, 1);
            let res = IacEngine::parse(&eng_raw)
                .and_then(|eng| run_iac(eng, &workdir, &["init".to_owned(), "-input=false".to_owned()]))
                .map(ScriptValue::str);
            Ok(res_to_sv(res))
        });

        reg.register("Iac", "validate", |_ctx, args| {
            let eng_raw = arg_str(args, 0);
            let workdir = arg_str(args, 1);
            let res = IacEngine::parse(&eng_raw)
                .and_then(|eng| run_iac(eng, &workdir, &["validate".to_owned(), "-json".to_owned()]))
                .and_then(|raw| {
                    serde_json::from_str::<Value>(&raw)
                        .map(|v| ScriptValue::from_json(&v))
                        .map_err(|e| format!("invalid validate json: {e}"))
                });
            Ok(res_to_sv(res))
        });

        reg.register("Iac", "plan_summary", |_ctx, args| {
            let eng_raw = arg_str(args, 0);
            let workdir = arg_str(args, 1);
            let var_files = arg_str_list(args, 2);
            let res = IacEngine::parse(&eng_raw).and_then(|eng| {
                let plan_file = format!(
                    "{}/roc-iac-{}.tfplan",
                    std::env::temp_dir().display(),
                    std::process::id()
                );
                let mut plan_args = vec![
                    "plan".to_owned(),
                    "-input=false".to_owned(),
                    format!("-out={plan_file}"),
                ];
                for vf in var_files {
                    plan_args.push(format!("-var-file={vf}"));
                }
                let _ = run_iac(eng, &workdir, &plan_args)?;
                let raw_json = run_iac(
                    eng,
                    &workdir,
                    &["show".to_owned(), "-json".to_owned(), plan_file.clone()],
                );
                let _ = std::fs::remove_file(&plan_file);
                summarize_plan_json(&raw_json?).map(plan_summary_to_sv)
            });
            Ok(res_to_sv(res))
        });

        reg.register("Iac", "summarize_plan_json", |_ctx, args| {
            let raw = arg_str(args, 0);
            Ok(res_to_sv(summarize_plan_json(&raw).map(plan_summary_to_sv)))
        });

        reg.register("Iac", "outputs", |_ctx, args| {
            let eng_raw = arg_str(args, 0);
            let workdir = arg_str(args, 1);
            let res = IacEngine::parse(&eng_raw)
                .and_then(|eng| run_iac(eng, &workdir, &["output".to_owned(), "-json".to_owned()]))
                .and_then(|raw| parse_outputs_json(&raw))
                .map(|v| ScriptValue::from_json(&v));
            Ok(res_to_sv(res))
        });

        Ok(())
    }
}

fn plan_summary_to_sv(s: IacPlanSummary) -> ScriptValue {
    rec(vec![
        ("add", ScriptValue::I64(i64::try_from(s.add).unwrap_or(i64::MAX))),
        ("change", ScriptValue::I64(i64::try_from(s.change).unwrap_or(i64::MAX))),
        ("destroy", ScriptValue::I64(i64::try_from(s.destroy).unwrap_or(i64::MAX))),
        ("replace", ScriptValue::I64(i64::try_from(s.replace).unwrap_or(i64::MAX))),
        ("has_destructive_changes", ScriptValue::Bool(s.has_destructive_changes)),
    ])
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

fn rec(fields: Vec<(&str, ScriptValue)>) -> ScriptValue {
    let mut map = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::Record(Arc::new(map))
}

fn res_to_sv(r: Result<ScriptValue, String>) -> ScriptValue {
    match r {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_opentofu_and_terraform_engines_plans_and_outputs() {
        assert_eq!(IacEngine::parse("").expect("default"), IacEngine::OpenTofu);
        assert_eq!(IacEngine::parse("opentofu").expect("tofu"), IacEngine::OpenTofu);
        assert_eq!(IacEngine::parse("terraform").expect("tf"), IacEngine::Terraform);
        assert!(IacEngine::parse("pulumi").is_err());

        let plan_json = r#"{
            "resource_changes": [
                { "change": { "actions": ["create"] } },
                { "change": { "actions": ["update"] } },
                { "change": { "actions": ["delete", "create"] } }
            ]
        }"#;
        let sum = summarize_plan_json(plan_json).expect("sum");
        assert_eq!(sum.add, 1);
        assert_eq!(sum.change, 1);
        assert_eq!(sum.replace, 1);
        assert!(sum.has_destructive_changes);

        let out_json = r#"{
            "eks_endpoint": { "value": "https://eks.us-east-1.amazonaws.com", "sensitive": false },
            "tempo_bucket": { "value": "s3://dxp-tempo-prod", "sensitive": false }
        }"#;
        let flat = parse_outputs_json(out_json).expect("flat");
        assert_eq!(flat["eks_endpoint"], "https://eks.us-east-1.amazonaws.com");
        assert_eq!(flat["tempo_bucket"], "s3://dxp-tempo-prod");
    }
}
