//! Opt-in Cedar Policy [`ScriptExtension`] exposing `Cedar.*` (9 functions) powered by
//! `cedar-policy` under `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::cedar::{
    self, AuthDecision, PolicyAuditReport, PolicyDiff, PolicyInfo, PolicySummary, SchemaSummary,
    ValidationReport,
};

/// Opt-in Cedar policy analysis, validation, evaluation, and formatting extension (`Cedar.*`).
#[derive(Debug, Default, Clone, Copy)]
pub struct CedarExtension;

impl ScriptExtension for CedarExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            ("parse_policies", "Parse Cedar policies into a structured AST summary"),
            ("parse_schema", "Parse a Cedar schema (JSON or human syntax) into entity/action summary"),
            ("validate", "Validate Cedar policies against a Cedar schema"),
            ("evaluate", "Evaluate a single Cedar authorization request against policies and entities"),
            ("evaluate_batch", "Evaluate a batch of Cedar authorization requests"),
            ("diff_policies", "Compute semantic AST diff between two Cedar policy sets"),
            ("normalize_role_list_shorthand", "Normalize `principal in [Role::...]` shorthand into valid Cedar"),
            ("format_policies", "Format Cedar policies canonically via cedar-policy-formatter"),
            ("audit_with_schema", "Run full security & schema audit on Cedar policies"),
        ];
        ExtensionMeta {
            name: "cedar".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Cedar policy parsing, schema validation, auditing, diffing, and evaluation (cedar-policy)"
                .to_owned(),
            modules: vec!["Cedar".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Cedar".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Cedar", "parse_policies", |_ctx, args| {
            Ok(res_to_sv(
                cedar::parse_policies(arg_str(args, 0)).map(policy_summary_to_sv),
            ))
        });
        reg.register("Cedar", "parse_schema", |_ctx, args| {
            Ok(res_to_sv(
                cedar::parse_schema(arg_str(args, 0)).map(schema_summary_to_sv),
            ))
        });
        reg.register("Cedar", "validate", |_ctx, args| {
            Ok(res_to_sv(
                cedar::validate(arg_str(args, 0), arg_str(args, 1)).map(validation_report_to_sv),
            ))
        });
        reg.register("Cedar", "evaluate", |_ctx, args| {
            Ok(res_to_sv(
                cedar::evaluate(
                    arg_str(args, 0),
                    arg_str(args, 1),
                    arg_str(args, 2),
                    arg_str(args, 3),
                    arg_str(args, 4),
                    arg_str(args, 5),
                )
                .map(auth_decision_to_sv),
            ))
        });
        reg.register("Cedar", "evaluate_batch", |_ctx, args| {
            let policies_src = arg_str(args, 0);
            let entities_json = arg_str(args, 1);
            let requests = match args.get(2) {
                Some(ScriptValue::List(items)) => items
                    .iter()
                    .filter_map(|item| match item {
                        ScriptValue::Tuple(t) if t.len() == 4 => Some((
                            sv_str(&t[0]),
                            sv_str(&t[1]),
                            sv_str(&t[2]),
                            sv_str(&t[3]),
                        )),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Ok(res_to_sv(
                cedar::evaluate_batch(policies_src, entities_json, requests)
                    .map(|ds| ScriptValue::list(ds.into_iter().map(auth_decision_to_sv).collect())),
            ))
        });
        reg.register("Cedar", "diff_policies", |_ctx, args| {
            Ok(res_to_sv(
                cedar::diff_policies(arg_str(args, 0), arg_str(args, 1)).map(policy_diff_to_sv),
            ))
        });
        reg.register("Cedar", "normalize_role_list_shorthand", |_ctx, args| {
            Ok(ScriptValue::str(cedar::normalize_role_list_shorthand(
                arg_str(args, 0),
            )))
        });
        reg.register("Cedar", "format_policies", |_ctx, args| {
            Ok(res_to_sv(
                cedar::format_policies(arg_str(args, 0)).map(ScriptValue::str),
            ))
        });
        reg.register("Cedar", "audit_with_schema", |_ctx, args| {
            Ok(res_to_sv(
                cedar::audit_with_schema(arg_str(args, 0), arg_str(args, 1))
                    .map(audit_report_to_sv),
            ))
        });
        Ok(())
    }
}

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

fn str_list(items: Vec<String>) -> ScriptValue {
    ScriptValue::list(items.into_iter().map(ScriptValue::str).collect())
}

fn policy_info_to_sv(p: PolicyInfo) -> ScriptValue {
    let annots = p
        .annotations
        .into_iter()
        .map(|(k, v)| ScriptValue::tuple(vec![ScriptValue::str(k), ScriptValue::str(v)]))
        .collect();
    record([
        ("id", ScriptValue::str(p.id)),
        ("effect", ScriptValue::str(p.effect)),
        ("is_template", ScriptValue::Bool(p.is_template)),
        ("principal_scope", ScriptValue::str(p.principal_scope)),
        ("action_scope", ScriptValue::str(p.action_scope)),
        ("resource_scope", ScriptValue::str(p.resource_scope)),
        ("annotations", ScriptValue::list(annots)),
    ])
}

fn policy_summary_to_sv(s: PolicySummary) -> ScriptValue {
    record([
        ("policy_count", ScriptValue::U64(s.policy_count)),
        ("permit_count", ScriptValue::U64(s.permit_count)),
        ("forbid_count", ScriptValue::U64(s.forbid_count)),
        ("template_count", ScriptValue::U64(s.template_count)),
        ("policy_ids", str_list(s.policy_ids)),
        (
            "policies",
            ScriptValue::list(s.policies.into_iter().map(policy_info_to_sv).collect()),
        ),
    ])
}

fn schema_summary_to_sv(s: SchemaSummary) -> ScriptValue {
    record([
        ("entity_types", str_list(s.entity_types)),
        ("actions", str_list(s.actions)),
        ("namespaces", str_list(s.namespaces)),
    ])
}

fn validation_report_to_sv(r: ValidationReport) -> ScriptValue {
    record([
        ("valid", ScriptValue::Bool(r.valid)),
        ("errors", str_list(r.errors)),
        ("warnings", str_list(r.warnings)),
    ])
}

fn auth_decision_to_sv(d: AuthDecision) -> ScriptValue {
    record([
        ("allowed", ScriptValue::Bool(d.allowed)),
        ("decision", ScriptValue::str(d.decision)),
        ("determining_policies", str_list(d.determining_policies)),
        ("errors", str_list(d.errors)),
    ])
}

fn policy_diff_to_sv(d: PolicyDiff) -> ScriptValue {
    record([
        ("added", str_list(d.added)),
        ("removed", str_list(d.removed)),
        ("modified", str_list(d.modified)),
        ("effect_flips", str_list(d.effect_flips)),
        ("unchanged_count", ScriptValue::U64(d.unchanged_count)),
    ])
}

fn audit_report_to_sv(r: PolicyAuditReport) -> ScriptValue {
    record([
        ("policy_count", ScriptValue::U64(r.policy_count)),
        ("permit_count", ScriptValue::U64(r.permit_count)),
        ("forbid_count", ScriptValue::U64(r.forbid_count)),
        ("unrestricted_permits", str_list(r.unrestricted_permits)),
        ("missing_id_annotations", str_list(r.missing_id_annotations)),
        ("schema_errors", str_list(r.schema_errors)),
        ("schema_warnings", str_list(r.schema_warnings)),
        ("passed", ScriptValue::Bool(r.passed)),
    ])
}
