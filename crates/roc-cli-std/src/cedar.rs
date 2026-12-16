//! Safe (`#![forbid(unsafe_code)]`) Cedar policy parsing, schema validation, live authorization
//! evaluation, AST diffing, and canonical formatting backed by `cedar-policy`.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr as _;

use cedar_policy::{
    Authorizer, Context, Decision, Effect, Entities, EntityUid, PolicySet, Request, Schema,
    ValidationMode, Validator,
};
use cedar_policy_formatter::{Config as FormatConfig, policies_str_to_pretty};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyInfo {
    pub id: String,
    pub effect: String,
    pub is_template: bool,
    pub principal_scope: String,
    pub action_scope: String,
    pub resource_scope: String,
    pub annotations: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicySummary {
    pub policy_count: u64,
    pub permit_count: u64,
    pub forbid_count: u64,
    pub template_count: u64,
    pub policy_ids: Vec<String>,
    pub policies: Vec<PolicyInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaSummary {
    pub entity_types: Vec<String>,
    pub actions: Vec<String>,
    pub namespaces: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthDecision {
    pub allowed: bool,
    pub decision: String,
    pub determining_policies: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub modified: Vec<String>,
    pub effect_flips: Vec<String>,
    pub unchanged_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyAuditReport {
    pub policy_count: u64,
    pub permit_count: u64,
    pub forbid_count: u64,
    pub unrestricted_permits: Vec<String>,
    pub missing_id_annotations: Vec<String>,
    pub schema_errors: Vec<String>,
    pub schema_warnings: Vec<String>,
    pub passed: bool,
}

fn effect_name(effect: Effect) -> &'static str {
    match effect {
        Effect::Permit => "permit",
        Effect::Forbid => "forbid",
    }
}

fn parse_schema_auto(src: &str) -> Result<Schema, String> {
    let trimmed = src.trim_start();
    if trimmed.starts_with('{') {
        Schema::from_json_str(src).map_err(|e| format!("invalid Cedar JSON schema: {e}"))
    } else {
        Schema::from_cedarschema_str(src)
            .map(|(schema, _warnings)| schema)
            .map_err(|e| format!("invalid Cedar schema: {e}"))
    }
}

/// Parse one or more Cedar policies into a structured AST summary (`PolicySummary`).
pub fn parse_policies(src: String) -> Result<PolicySummary, String> {
    let policy_set =
        PolicySet::from_str(&src).map_err(|e| format!("invalid Cedar policy syntax: {e}"))?;

    let mut permit_count: u64 = 0;
    let mut forbid_count: u64 = 0;
    let mut policies = Vec::new();

    for p in policy_set.policies() {
        match p.effect() {
            Effect::Permit => permit_count += 1,
            Effect::Forbid => forbid_count += 1,
        }
        let mut annotations: Vec<(String, String)> = p
            .annotations()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        annotations.sort();
        policies.push(PolicyInfo {
            id: p.id().to_string(),
            effect: effect_name(p.effect()).to_owned(),
            is_template: false,
            principal_scope: format!("{:?}", p.principal_constraint()),
            action_scope: format!("{:?}", p.action_constraint()),
            resource_scope: format!("{:?}", p.resource_constraint()),
            annotations,
        });
    }

    let mut template_count: u64 = 0;
    for t in policy_set.templates() {
        template_count += 1;
        let mut annotations: Vec<(String, String)> = t
            .annotations()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        annotations.sort();
        policies.push(PolicyInfo {
            id: t.id().to_string(),
            effect: effect_name(t.effect()).to_owned(),
            is_template: true,
            principal_scope: format!("{:?}", t.principal_constraint()),
            action_scope: format!("{:?}", t.action_constraint()),
            resource_scope: format!("{:?}", t.resource_constraint()),
            annotations,
        });
    }

    policies.sort_by(|a, b| a.id.cmp(&b.id));
    let policy_ids = policies.iter().map(|p| p.id.clone()).collect();

    Ok(PolicySummary {
        policy_count: permit_count + forbid_count,
        permit_count,
        forbid_count,
        template_count,
        policy_ids,
        policies,
    })
}

/// Parse a Cedar schema (human-readable `.cedarschema` or JSON) and list its entities, actions,
/// and namespaces.
pub fn parse_schema(src: String) -> Result<SchemaSummary, String> {
    let schema = parse_schema_auto(&src)?;
    let mut entity_types: Vec<String> = schema
        .principals()
        .chain(schema.resources())
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    entity_types.sort();

    let mut actions: Vec<String> = schema
        .actions()
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    actions.sort();

    let namespaces: Vec<String> = entity_types
        .iter()
        .chain(actions.iter())
        .filter_map(|item| item.rsplit_once("::").map(|(ns, _)| ns.to_owned()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    Ok(SchemaSummary {
        entity_types,
        actions,
        namespaces,
    })
}

/// Statically validate Cedar policies against a Cedar schema in strict mode.
pub fn validate(policies_src: String, schema_src: String) -> Result<ValidationReport, String> {
    let policy_set =
        PolicySet::from_str(&policies_src).map_err(|e| format!("invalid Cedar policy: {e}"))?;
    let schema = parse_schema_auto(&schema_src)?;
    let validator = Validator::new(schema);
    let result = validator.validate(&policy_set, ValidationMode::Strict);

    let errors: Vec<String> = result.validation_errors().map(ToString::to_string).collect();
    let warnings: Vec<String> = result
        .validation_warnings()
        .map(ToString::to_string)
        .collect();

    Ok(ValidationReport {
        valid: result.validation_passed(),
        errors,
        warnings,
    })
}

/// Evaluate a live Cedar authorization request against a policy set and JSON entity store.
pub fn evaluate(
    policies_src: String,
    entities_json: String,
    principal: String,
    action: String,
    resource: String,
    context_json: String,
) -> Result<AuthDecision, String> {
    let policy_set =
        PolicySet::from_str(&policies_src).map_err(|e| format!("invalid Cedar policy: {e}"))?;
    let entities = if entities_json.trim().is_empty() {
        Entities::empty()
    } else {
        Entities::from_json_str(&entities_json, None)
            .map_err(|e| format!("invalid Cedar entities JSON: {e}"))?
    };

    let principal_uid =
        EntityUid::from_str(&principal).map_err(|e| format!("invalid principal `{principal}`: {e}"))?;
    let action_uid =
        EntityUid::from_str(&action).map_err(|e| format!("invalid action `{action}`: {e}"))?;
    let resource_uid =
        EntityUid::from_str(&resource).map_err(|e| format!("invalid resource `{resource}`: {e}"))?;

    let context = if context_json.trim().is_empty() || context_json.trim() == "{}" {
        Context::empty()
    } else {
        Context::from_json_str(&context_json, None)
            .map_err(|e| format!("invalid Cedar context JSON: {e}"))?
    };

    let request = Request::new(principal_uid, action_uid, resource_uid, context, None)
        .map_err(|e| format!("invalid Cedar request: {e}"))?;

    let authorizer = Authorizer::new();
    let response = authorizer.is_authorized(&request, &policy_set, &entities);
    let allowed = response.decision() == Decision::Allow;
    let decision = if allowed { "Allow" } else { "Deny" }.to_owned();
    let mut determining_policies: Vec<String> = response
        .diagnostics()
        .reason()
        .map(ToString::to_string)
        .collect();
    determining_policies.sort();
    let errors: Vec<String> = response
        .diagnostics()
        .errors()
        .map(ToString::to_string)
        .collect();

    Ok(AuthDecision {
        allowed,
        decision,
        determining_policies,
        errors,
    })
}

/// Compute a structured AST-level diff between two Cedar policy sets, flagging effect flips
/// (`permit -> forbid` or `forbid -> permit`) explicitly.
pub fn diff_policies(old_src: String, new_src: String) -> Result<PolicyDiff, String> {
    let old_set =
        PolicySet::from_str(&old_src).map_err(|e| format!("invalid old Cedar policy: {e}"))?;
    let new_set =
        PolicySet::from_str(&new_src).map_err(|e| format!("invalid new Cedar policy: {e}"))?;

    let old_map: BTreeMap<String, (Effect, String)> = old_set
        .policies()
        .map(|p| (p.id().to_string(), (p.effect(), p.to_string())))
        .collect();
    let new_map: BTreeMap<String, (Effect, String)> = new_set
        .policies()
        .map(|p| (p.id().to_string(), (p.effect(), p.to_string())))
        .collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let mut effect_flips = Vec::new();
    let mut unchanged_count: u64 = 0;

    for (id, (new_eff, new_body)) in &new_map {
        match old_map.get(id) {
            None => added.push(id.clone()),
            Some((old_eff, old_body)) => {
                if old_eff != new_eff {
                    effect_flips.push(format!(
                        "{id}: {} -> {}",
                        effect_name(*old_eff),
                        effect_name(*new_eff)
                    ));
                    modified.push(id.clone());
                } else if old_body != new_body {
                    modified.push(id.clone());
                } else {
                    unchanged_count += 1;
                }
            }
        }
    }
    for id in old_map.keys() {
        if !new_map.contains_key(id) {
            removed.push(id.clone());
        }
    }

    Ok(PolicyDiff {
        added,
        removed,
        modified,
        effect_flips,
        unchanged_count,
    })
}

/// Lower vertical-slice Cedar shorthand (`principal in [Role::"a", Role::"b"]`) into
/// 100% standard Cedar 4.x (`principal,` + `when { (principal in Role::"a" || ...) }`) so
/// every slice policy can be parsed, validated, evaluated, and formatted by `cedar-policy`.
pub fn normalize_role_list_shorthand(src: String) -> String {
    let mut out = String::with_capacity(src.len() + 128);
    let mut rest = src.as_str();

    while let Some(idx) = rest.find("principal in [") {
        out.push_str(&rest[..idx]);
        let after_marker = &rest[idx + "principal in [".len()..];
        let Some(close_bracket) = after_marker.find(']') else {
            out.push_str(&rest[idx..]);
            return out;
        };
        let list_body = &after_marker[..close_bracket];
        let uids: Vec<&str> = list_body
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let after_bracket = &after_marker[close_bracket + 1..];

        if uids.is_empty() {
            out.push_str("principal");
            rest = after_bracket;
            continue;
        }
        if uids.len() == 1 {
            out.push_str("principal in ");
            out.push_str(uids[0]);
            rest = after_bracket;
            continue;
        }

        // Replace `principal in [...]` with `principal` and inject `(principal in U1 || ...)`
        // into the policy's `when { ... }` block (creating one before `;` if absent).
        out.push_str("principal");
        let cond = uids
            .iter()
            .map(|u| format!("principal in {u}"))
            .collect::<Vec<_>>()
            .join(" || ");

        // Find end of this policy statement (`;`) and whether a `when {` exists before it.
        if let Some(semi_pos) = after_bracket.find(';') {
            let stmt_tail = &after_bracket[..semi_pos];
            if let Some(when_pos) = stmt_tail.find("when")
                && let Some(brace_rel) = stmt_tail[when_pos..].find('{')
            {
                let brace_pos = when_pos + brace_rel + 1;
                out.push_str(&stmt_tail[..brace_pos]);
                out.push_str("\n    (");
                out.push_str(&cond);
                out.push_str(") && (");
                // Insert closing `)` before the matching `}` of the `when` block.
                if let Some(close_brace_rel) = stmt_tail[brace_pos..].rfind('}') {
                    let close_brace = brace_pos + close_brace_rel;
                    out.push_str(stmt_tail[brace_pos..close_brace].trim());
                    out.push_str(")\n");
                    out.push_str(&stmt_tail[close_brace..]);
                } else {
                    out.push_str(&stmt_tail[brace_pos..]);
                    out.push(')');
                }
                out.push(';');
                rest = &after_bracket[semi_pos + 1..];
            } else {
                out.push_str(stmt_tail);
                out.push_str(" when { ");
                out.push_str(&cond);
                out.push_str(" };");
                rest = &after_bracket[semi_pos + 1..];
            }
        } else {
            rest = after_bracket;
        }
    }
    out.push_str(rest);
    out
}

/// Format Cedar policy source canonically using `cedar-policy-formatter`.
pub fn format_policies(src: String) -> Result<String, String> {
    let config = FormatConfig {
        line_width: 80,
        indent_width: 2,
    };
    policies_str_to_pretty(&src, &config).map_err(|e| format!("Cedar format error: {e}"))
}

/// Schema-backed CI policy gate: normalizes role-list shorthand, parses policies, validates every
/// statement strictly against `schema_src`, and enforces guardrails (no overly-broad unrestricted
/// `permit(principal, action, resource)` without `when` clause; `@id(...)` present on every policy).
pub fn audit_with_schema(
    policy_src: String,
    schema_src: String,
) -> Result<PolicyAuditReport, String> {
    let normalized = normalize_role_list_shorthand(policy_src);
    let policy_set =
        PolicySet::from_str(&normalized).map_err(|e| format!("invalid Cedar policy syntax: {e}"))?;
    let schema = parse_schema_auto(&schema_src)?;

    let mut permit_count: u64 = 0;
    let mut forbid_count: u64 = 0;
    let mut unrestricted_permits = Vec::new();
    let mut missing_id_annotations = Vec::new();

    for p in policy_set.policies() {
        let id = p.id().to_string();
        match p.effect() {
            Effect::Permit => {
                permit_count += 1;
                let p_any = format!("{:?}", p.principal_constraint()) == "Any";
                let a_any = format!("{:?}", p.action_constraint()) == "Any";
                let r_any = format!("{:?}", p.resource_constraint()) == "Any";
                let rendered = p.to_string();
                let has_cond = rendered.contains("when {") || rendered.contains("unless {");
                if p_any && a_any && r_any && !has_cond {
                    unrestricted_permits.push(id.clone());
                }
            }
            Effect::Forbid => forbid_count += 1,
        }
        if p.annotation("id").is_none() {
            missing_id_annotations.push(id);
        }
    }

    let validator = Validator::new(schema);
    let result = validator.validate(&policy_set, ValidationMode::Strict);
    let schema_errors: Vec<String> = result
        .validation_errors()
        .map(ToString::to_string)
        .collect();
    let schema_warnings: Vec<String> = result
        .validation_warnings()
        .map(ToString::to_string)
        .collect();

    let passed = schema_errors.is_empty()
        && unrestricted_permits.is_empty()
        && missing_id_annotations.is_empty();

    Ok(PolicyAuditReport {
        policy_count: permit_count + forbid_count,
        permit_count,
        forbid_count,
        unrestricted_permits,
        missing_id_annotations,
        schema_errors,
        schema_warnings,
        passed,
    })
}

/// Evaluate a batch of `(principal, action, resource, context_json)` requests against a single
/// compiled Cedar policy set and entity hierarchy JSON (supports `in` role inheritance).
pub fn evaluate_batch(
    policy_src: String,
    entities_json: String,
    requests: Vec<(String, String, String, String)>,
) -> Result<Vec<AuthDecision>, String> {
    let normalized = normalize_role_list_shorthand(policy_src);
    let policy_set =
        PolicySet::from_str(&normalized).map_err(|e| format!("invalid Cedar policy: {e}"))?;
    let entities = if entities_json.trim().is_empty() {
        Entities::empty()
    } else {
        Entities::from_json_str(&entities_json, None)
            .map_err(|e| format!("invalid Cedar entities JSON: {e}"))?
    };
    let authorizer = Authorizer::new();
    let mut results = Vec::with_capacity(requests.len());

    for (principal_str, action_str, resource_str, context_json) in requests {
        let principal = EntityUid::from_str(&principal_str)
            .map_err(|e| format!("invalid principal `{principal_str}`: {e}"))?;
        let action = EntityUid::from_str(&action_str)
            .map_err(|e| format!("invalid action `{action_str}`: {e}"))?;
        let resource = EntityUid::from_str(&resource_str)
            .map_err(|e| format!("invalid resource `{resource_str}`: {e}"))?;
        let context = if context_json.trim().is_empty() {
            Context::empty()
        } else {
            Context::from_json_str(&context_json, None)
                .map_err(|e| format!("invalid Cedar context JSON: {e}"))?
        };
        let req = Request::new(principal, action, resource, context, None)
            .map_err(|e| format!("invalid Cedar request: {e}"))?;
        let resp = authorizer.is_authorized(&req, &policy_set, &entities);
        let allowed = resp.decision() == Decision::Allow;
        let decision = match resp.decision() {
            Decision::Allow => "Allow".to_owned(),
            Decision::Deny => "Deny".to_owned(),
        };
        let mut determining_policies: Vec<String> =
            resp.diagnostics().reason().map(ToString::to_string).collect();
        determining_policies.sort();
        let errors: Vec<String> = resp
            .diagnostics()
            .errors()
            .map(ToString::to_string)
            .collect();
        results.push(AuthDecision {
            allowed,
            decision,
            determining_policies,
            errors,
        });
    }

    Ok(results)
}
