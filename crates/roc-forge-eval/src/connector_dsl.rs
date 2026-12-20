//! Pure-Roc 0.1.0 built-in modules for External Enterprise System Connectors & Automated
//! ODCS/ODPS Contract Verification (`Connect.*` and `ContractVerify.*`).

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{ScriptError, ScriptValue};
use roc_forge_sql::{
    AirflowToPorticoMigrationPlan, ConnectorSpec, ContractDriftFinding, ContractDriftKind,
    ContractProposalStage, ExternalProvider, ExternalRateProfile, OperationalTwinPolicy, SyncMode,
    WatermarkStrategy, WebhookVerifySpec,
};
use serde_json::Value as JsonValue;

use crate::env::Val;

fn err_host(module: &str, msg: impl Into<String>) -> ScriptError {
    ScriptError::HostError {
        module: module.to_owned(),
        function: "connector".to_owned(),
        message: msg.into(),
    }
}

fn check_arity(callee: &str, args: &[Val], expected: usize) -> Result<(), ScriptError> {
    if args.len() == expected {
        Ok(())
    } else {
        Err(ScriptError::InvalidArity {
            callee: callee.to_owned(),
            expected,
            found: args.len(),
        })
    }
}

fn as_rec<'a>(val: &'a Val, ctx: &str) -> Result<&'a BTreeMap<Arc<str>, Val>, ScriptError> {
    match val {
        Val::Record(rec) => Ok(rec.as_ref()),
        other => Err(ScriptError::TypeMismatch {
            expected: "Record".to_owned(),
            found: other.type_name().to_owned(),
            context: ctx.to_owned(),
        }),
    }
}

fn val_to_json(val: &Val) -> Result<JsonValue, ScriptError> {
    Ok(val.to_script_value()?.to_json())
}

fn json_to_val(j: &JsonValue) -> Val {
    Val::from_script_value(&ScriptValue::from_json(j))
}

fn get_str<'a>(rec: &'a BTreeMap<Arc<str>, Val>, key: &str) -> Option<&'a str> {
    rec.get(key).and_then(|v| v.as_str(key).ok())
}

fn req_str<'a>(
    module: &str,
    rec: &'a BTreeMap<Arc<str>, Val>,
    key: &str,
) -> Result<&'a str, ScriptError> {
    get_str(rec, key).ok_or_else(|| err_host(module, format!("missing string field `{key}`")))
}

fn get_u64(rec: &BTreeMap<Arc<str>, Val>, key: &str, default: u64) -> u64 {
    rec.get(key)
        .and_then(|v| v.as_i64(key).ok())
        .map_or(default, |n| u64::try_from(n.max(0)).unwrap_or(default))
}

fn parse_strings(rec: &BTreeMap<Arc<str>, Val>, key: &str) -> Result<Vec<String>, ScriptError> {
    let Some(v) = rec.get(key) else {
        return Ok(Vec::new());
    };
    let list = v.as_list(key)?;
    list.iter()
        .map(|item| Ok(item.as_str(key)?.to_owned()))
        .collect()
}

fn build_optional_webhook(
    rec: &BTreeMap<Arc<str>, Val>,
    default_sig_hdr: &str,
    default_deliv_hdr: &str,
) -> Option<WebhookVerifySpec> {
    get_str(rec, "webhook_secret_ref").map(|secret| WebhookVerifySpec {
        signature_header: get_str(rec, "signature_header")
            .unwrap_or(default_sig_hdr)
            .to_owned(),
        delivery_id_header: get_str(rec, "delivery_id_header")
            .unwrap_or(default_deliv_hdr)
            .to_owned(),
        hmac_secret_ref: secret.to_owned(),
    })
}

fn finish_connector(spec: &ConnectorSpec) -> Result<Val, ScriptError> {
    match spec.validate() {
        Ok(()) => {
            let j =
                serde_json::to_value(spec).map_err(|e| err_host("Connect", e.to_string()))?;
            Ok(Val::ok(json_to_val(&j)))
        }
        Err(e) => Ok(Val::err(Val::str(e.to_string()))),
    }
}

/// Dispatches `Connect.*` constructors for ServiceNow, Jira Cloud, GitHub (GraphQL + lossless
/// Git packfile Bronze), and Astronomer.
pub fn call_connect(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "servicenow" => {
            check_arity("Connect.servicenow", args, 1)?;
            let rec = as_rec(&args[0], "Connect.servicenow")?;
            let stream = get_str(rec, "table").unwrap_or("incident").to_owned();
            let spec = ConnectorSpec {
                connector_id: req_str("Connect", rec, "id")?.to_owned(),
                provider: ExternalProvider::ServiceNow,
                base_url: req_str("Connect", rec, "base_url")?.to_owned(),
                credential_ref: req_str("Connect", rec, "credential_ref")?.to_owned(),
                stream_name: stream.clone(),
                sync_mode: SyncMode::HybridWebhookAndMicrobatch {
                    reconcile_cron: get_str(rec, "reconcile_cron")
                        .unwrap_or("*/5 * * * *")
                        .to_owned(),
                    webhook_source_id: get_str(rec, "webhook_source_id")
                        .unwrap_or("servicenow_hook")
                        .to_owned(),
                },
                watermark: WatermarkStrategy::CompositeKeyset {
                    updated_col: "sys_updated_on".to_owned(),
                    tie_breaker_col: "sys_id".to_owned(),
                    lookback_overlap_secs: 120,
                    page_size: u32::try_from(get_u64(rec, "page_size", 500)).unwrap_or(500),
                },
                rate_profile: ExternalRateProfile::recommended_for(ExternalProvider::ServiceNow),
                bronze_s3_prefix: get_str(rec, "bronze_s3_prefix")
                    .map_or_else(
                        || format!("s3://dxp-lake/bronze/ext/servicenow/{stream}/"),
                        ToOwned::to_owned,
                    ),
                postgres_hot_table: get_str(rec, "postgres_hot_table").map(ToOwned::to_owned),
                webhook: build_optional_webhook(rec, "X-ServiceNow-Signature", "X-ServiceNow-Event-Id"),
                twin_policy: Some(OperationalTwinPolicy::default()),
                redact_secrets_before_bronze: true,
                owner: get_str(rec, "owner").unwrap_or("platform-sre").to_owned(),
            };
            finish_connector(&spec)
        }
        "jira_cloud" => {
            check_arity("Connect.jira_cloud", args, 1)?;
            let rec = as_rec(&args[0], "Connect.jira_cloud")?;
            let spec = ConnectorSpec {
                connector_id: req_str("Connect", rec, "id")?.to_owned(),
                provider: ExternalProvider::JiraCloud,
                base_url: req_str("Connect", rec, "base_url")?.to_owned(),
                credential_ref: req_str("Connect", rec, "credential_ref")?.to_owned(),
                stream_name: get_str(rec, "stream").unwrap_or("issues").to_owned(),
                sync_mode: SyncMode::HybridWebhookAndMicrobatch {
                    reconcile_cron: get_str(rec, "reconcile_cron")
                        .unwrap_or("*/10 * * * *")
                        .to_owned(),
                    webhook_source_id: get_str(rec, "webhook_source_id")
                        .unwrap_or("jira_cloud_hook")
                        .to_owned(),
                },
                watermark: WatermarkStrategy::JqlCursorToken {
                    jql_filter: get_str(rec, "jql")
                        .unwrap_or("ORDER BY updated ASC, id ASC")
                        .to_owned(),
                    lookback_overlap_secs: 120,
                    max_results: u32::try_from(get_u64(rec, "max_results", 100)).unwrap_or(100),
                },
                rate_profile: ExternalRateProfile::recommended_for(ExternalProvider::JiraCloud),
                bronze_s3_prefix: get_str(rec, "bronze_s3_prefix")
                    .unwrap_or("s3://dxp-lake/bronze/ext/jira_cloud/issues/")
                    .to_owned(),
                postgres_hot_table: get_str(rec, "postgres_hot_table").map(ToOwned::to_owned),
                webhook: build_optional_webhook(rec, "X-Hub-Signature", "X-Atlassian-Webhook-Identifier"),
                twin_policy: None,
                redact_secrets_before_bronze: true,
                owner: get_str(rec, "owner").unwrap_or("data-eng").to_owned(),
            };
            finish_connector(&spec)
        }
        "github_lossless_code" => {
            check_arity("Connect.github_lossless_code", args, 1)?;
            let rec = as_rec(&args[0], "Connect.github_lossless_code")?;
            let spec = ConnectorSpec {
                connector_id: req_str("Connect", rec, "id")?.to_owned(),
                provider: ExternalProvider::GitHub,
                base_url: get_str(rec, "base_url")
                    .unwrap_or("https://api.github.com")
                    .to_owned(),
                credential_ref: req_str("Connect", rec, "credential_ref")?.to_owned(),
                stream_name: "lossless_git_code".to_owned(),
                sync_mode: SyncMode::HybridWebhookAndMicrobatch {
                    reconcile_cron: get_str(rec, "reconcile_cron")
                        .unwrap_or("*/15 * * * *")
                        .to_owned(),
                    webhook_source_id: get_str(rec, "webhook_source_id")
                        .unwrap_or("github_app_hook")
                        .to_owned(),
                },
                watermark: WatermarkStrategy::LosslessGitPackfile {
                    max_blob_bytes: get_u64(rec, "max_blob_bytes", 10 * 1024 * 1024),
                    dedup_by_blob_sha: true,
                },
                rate_profile: ExternalRateProfile::recommended_for(ExternalProvider::GitHub),
                bronze_s3_prefix: get_str(rec, "bronze_s3_prefix")
                    .unwrap_or("s3://dxp-lake/bronze/ext/github/blobs/")
                    .to_owned(),
                postgres_hot_table: None,
                webhook: build_optional_webhook(rec, "X-Hub-Signature-256", "X-GitHub-Delivery"),
                twin_policy: None,
                redact_secrets_before_bronze: true,
                owner: get_str(rec, "owner").unwrap_or("platform-eng").to_owned(),
            };
            finish_connector(&spec)
        }
        "github_prs_graphql" => {
            check_arity("Connect.github_prs_graphql", args, 1)?;
            let rec = as_rec(&args[0], "Connect.github_prs_graphql")?;
            let spec = ConnectorSpec {
                connector_id: req_str("Connect", rec, "id")?.to_owned(),
                provider: ExternalProvider::GitHub,
                base_url: get_str(rec, "base_url")
                    .unwrap_or("https://api.github.com")
                    .to_owned(),
                credential_ref: req_str("Connect", rec, "credential_ref")?.to_owned(),
                stream_name: "prs_and_committers".to_owned(),
                sync_mode: SyncMode::HybridWebhookAndMicrobatch {
                    reconcile_cron: get_str(rec, "reconcile_cron")
                        .unwrap_or("*/10 * * * *")
                        .to_owned(),
                    webhook_source_id: get_str(rec, "webhook_source_id")
                        .unwrap_or("github_app_hook")
                        .to_owned(),
                },
                watermark: WatermarkStrategy::GraphQlUpdatedAtStop {
                    lookback_overlap_secs: 120,
                    page_size: u32::try_from(get_u64(rec, "page_size", 100)).unwrap_or(100),
                },
                rate_profile: ExternalRateProfile::recommended_for(ExternalProvider::GitHub),
                bronze_s3_prefix: get_str(rec, "bronze_s3_prefix")
                    .unwrap_or("s3://dxp-lake/bronze/ext/github/prs/")
                    .to_owned(),
                postgres_hot_table: None,
                webhook: build_optional_webhook(rec, "X-Hub-Signature-256", "X-GitHub-Delivery"),
                twin_policy: None,
                redact_secrets_before_bronze: true,
                owner: get_str(rec, "owner").unwrap_or("platform-eng").to_owned(),
            };
            finish_connector(&spec)
        }
        "astronomer" => {
            check_arity("Connect.astronomer", args, 1)?;
            let rec = as_rec(&args[0], "Connect.astronomer")?;
            let spec = ConnectorSpec {
                connector_id: req_str("Connect", rec, "id")?.to_owned(),
                provider: ExternalProvider::Astronomer,
                base_url: req_str("Connect", rec, "base_url")?.to_owned(),
                credential_ref: req_str("Connect", rec, "credential_ref")?.to_owned(),
                stream_name: get_str(rec, "stream")
                    .unwrap_or("dags_and_openlineage")
                    .to_owned(),
                sync_mode: SyncMode::HybridWebhookAndMicrobatch {
                    reconcile_cron: get_str(rec, "reconcile_cron")
                        .unwrap_or("*/10 * * * *")
                        .to_owned(),
                    webhook_source_id: get_str(rec, "webhook_source_id")
                        .unwrap_or("astro_openlineage_push")
                        .to_owned(),
                },
                watermark: WatermarkStrategy::OpenLineageAndAirflowDelta {
                    lookback_overlap_secs: 120,
                },
                rate_profile: ExternalRateProfile::recommended_for(ExternalProvider::Astronomer),
                bronze_s3_prefix: get_str(rec, "bronze_s3_prefix")
                    .unwrap_or("s3://dxp-lake/bronze/ext/astronomer/")
                    .to_owned(),
                postgres_hot_table: None,
                webhook: build_optional_webhook(rec, "X-Astro-Signature", "X-OpenLineage-Run-Id"),
                twin_policy: None,
                redact_secrets_before_bronze: true,
                owner: get_str(rec, "owner").unwrap_or("data-eng").to_owned(),
            };
            finish_connector(&spec)
        }
        "validate" => {
            check_arity("Connect.validate", args, 1)?;
            let spec: ConnectorSpec = serde_json::from_value(val_to_json(&args[0])?)
                .map_err(|e| err_host("Connect", format!("invalid ConnectorSpec: {e}")))?;
            finish_connector(&spec)
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Connect.{other}"),
        }),
    }
}

/// Dispatches `ContractVerify.*` helpers (two-stage Creator -> Steward contract drift findings &
/// Airflow -> Portico `Asset.*` migration synthesizer).
pub fn call_contract_verify(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "propose_airflow_migration" => {
            check_arity("ContractVerify.propose_airflow_migration", args, 1)?;
            let rec = as_rec(&args[0], "ContractVerify.propose_airflow_migration")?;
            let dag_id = req_str("ContractVerify", rec, "dag_id")?.to_owned();
            let deployment_id = get_str(rec, "deployment_id")
                .unwrap_or("astro-prod")
                .to_owned();
            let target_asset_id = get_str(rec, "target_asset_id")
                .map_or_else(|| format!("migrated.{dag_id}"), ToOwned::to_owned);
            let upstream = parse_strings(rec, "upstream_datasets")?;
            let outputs = parse_strings(rec, "output_datasets")?;
            let assigned_creator = get_str(rec, "assigned_creator").map(ToOwned::to_owned);

            let dep_lines: Vec<String> = upstream
                .iter()
                .map(|u| format!("        Deps.ready(\"{u}\"),"))
                .collect();
            let deps_block = if dep_lines.is_empty() {
                String::new()
            } else {
                format!("    deps: Deps.all_of([\n{}\n    ]),\n", dep_lines.join("\n"))
            };
            let generated_roc_source = format!(
                "Asset.define({{\n    id: \"{target_asset_id}\",\n    kind: \"sql_model\",\n    partition: Partition.daily(),\n{deps_block}    dq_mode: DqMode.in_band_blocking(),\n    owner: \"{}\",\n}})",
                assigned_creator.as_deref().unwrap_or("data-product-creator")
            );
            let plan = AirflowToPorticoMigrationPlan {
                dag_id,
                deployment_id,
                target_asset_id,
                upstream_dataset_urns: upstream,
                output_dataset_urns: outputs,
                generated_roc_source,
                routed_stage: ContractProposalStage::DataProductCreatorReview,
                assigned_creator,
            };
            let j = serde_json::to_value(&plan)
                .map_err(|e| err_host("ContractVerify", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "finding" => {
            check_arity("ContractVerify.finding", args, 1)?;
            let rec = as_rec(&args[0], "ContractVerify.finding")?;
            let kind = match req_str("ContractVerify", rec, "kind")? {
                "ownership_and_escalation_drift" => ContractDriftKind::OwnershipAndEscalationDrift,
                "sla_reality_drift" => ContractDriftKind::SlaRealityDrift,
                "undocumented_lineage_drift" => ContractDriftKind::UndocumentedLineageDrift,
                "pre_merge_breaking_schema_change" => {
                    ContractDriftKind::PreMergeBreakingSchemaChange
                }
                "cmdb_alignment_drift" => ContractDriftKind::CmdbAlignmentDrift,
                "active_incident_blast_radius" => ContractDriftKind::ActiveIncidentBlastRadius,
                _ => ContractDriftKind::UncontractedShadowPipeline,
            };
            let f = ContractDriftFinding {
                finding_id: req_str("ContractVerify", rec, "id")?.to_owned(),
                kind,
                severity: get_str(rec, "severity").unwrap_or("warning").to_owned(),
                dataset_urn: req_str("ContractVerify", rec, "dataset_urn")?.to_owned(),
                contract_id: get_str(rec, "contract_id").map(ToOwned::to_owned),
                producer_dag_id: get_str(rec, "producer_dag_id").map(ToOwned::to_owned),
                github_repo: get_str(rec, "github_repo").map(ToOwned::to_owned),
                cmdb_ci_sys_id: get_str(rec, "cmdb_ci_sys_id").map(ToOwned::to_owned),
                active_incident_number: get_str(rec, "active_incident_number").map(ToOwned::to_owned),
                summary: req_str("ContractVerify", rec, "summary")?.to_owned(),
                recommended_action: get_str(rec, "recommended_action")
                    .unwrap_or("Route to Data Product Creator for review")
                    .to_owned(),
                routed_stage: ContractProposalStage::DataProductCreatorReview,
                assigned_creator: get_str(rec, "assigned_creator").map(ToOwned::to_owned),
            };
            let j = serde_json::to_value(&f)
                .map_err(|e| err_host("ContractVerify", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("ContractVerify.{other}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use roc_forge_script::{CapabilityProfile, EvalBudget, HostRegistry, ScriptContext};

    use crate::eval_module_function;

    #[test]
    fn pure_roc_connect_and_contract_verify_dsl_work() {
        let src = r#"
module [run]

run = |_| {
    sn = Connect.servicenow({
        id: "sn_incidents",
        base_url: "https://acme.service-now.com",
        credential_ref: "vault://secret/dxp/sn-oauth",
        table: "incident",
        webhook_secret_ref: "vault://secret/dxp/sn-hook",
    })
    jira = Connect.jira_cloud({
        id: "jira_eng",
        base_url: "http://127.0.0.1:9090",
        credential_ref: "mock://jira-dev-token",
    })
    gh = Connect.github_lossless_code({
        id: "gh_core",
        credential_ref: "vault://secret/dxp/gh-app-key",
    })
    astro = Connect.astronomer({
        id: "astro_prod",
        base_url: "https://api.astronomer.io/v1",
        credential_ref: "vault://secret/dxp/astro-token",
    })
    bad = Connect.jira_cloud({
        id: "bad_plain",
        base_url: "https://acme.atlassian.net",
        credential_ref: "plaintext_token_forbidden",
    })
    mig = ContractVerify.propose_airflow_migration({
        dag_id: "eod_trades_dag",
        upstream_datasets: ["bronze.trades", "bronze.security_master"],
        output_datasets: ["silver.trades_validated"],
        assigned_creator: "alice.creator",
    })
    {
        sn_ok: Result.is_ok(sn),
        jira_ok: Result.is_ok(jira),
        gh_ok: Result.is_ok(gh),
        astro_ok: Result.is_ok(astro),
        bad_err: Result.is_err(bad),
        mig_stage: mig.routed_stage,
        mig_has_asset: Str.contains(mig.generated_roc_source, "Asset.define"),
    }
}
"#;
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let out = eval_module_function(
            "ConnectorDslTest",
            src,
            "run",
            &[roc_forge_script::ScriptValue::Unit],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget::default(),
        )
        .expect("eval ConnectorDslTest");
        let j = out.value.to_json();
        assert_eq!(j["sn_ok"], serde_json::json!(true));
        assert_eq!(j["jira_ok"], serde_json::json!(true));
        assert_eq!(j["gh_ok"], serde_json::json!(true));
        assert_eq!(j["astro_ok"], serde_json::json!(true));
        assert_eq!(j["bad_err"], serde_json::json!(true));
        assert_eq!(
            j["mig_stage"],
            serde_json::json!("data_product_creator_review")
        );
        assert_eq!(j["mig_has_asset"], serde_json::json!(true));
    }
}
