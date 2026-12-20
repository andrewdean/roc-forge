//! Pure-Roc 0.1.0 built-in modules for Computable Usage Rights (`Rights.*`), Legal Holds,
//! 1-to-Many Economic Deprecation Plans, and Multi-Domain Unstructured Ingestion (`Unstructured.*`).

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{ScriptError, ScriptValue};
use roc_forge_sql::{
    ApprovalGate, BudgetGuard, ChunkingPolicy, CommercialEconomics, CostTier,
    DeprecationNotifyChannel, DetonationProfile, ExternalRateProfile, LegalHoldAccessMode,
    LegalHoldScope, LegalHoldSpec, MigrationOption, MigrationTopology, NonRenewalNotice,
    PolicyLifecycleStatus, RightsPolicyIr, SecurityDomain, UnstructuredIngestSpec,
    UnstructuredSourceKind, bloomberg_dlplus_template, compose_policy_lattice,
    lseg_ticks_template, morningstar_research_template, sec_edgar_public_template,
};
use serde_json::Value as JsonValue;

use crate::env::Val;

fn err_host(module: &str, msg: impl Into<String>) -> ScriptError {
    ScriptError::HostError {
        module: module.to_owned(),
        function: "dsl".to_owned(),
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

fn json_to_val(j: &JsonValue) -> Val {
    Val::from_script_value(&ScriptValue::from_json(j))
}

fn val_to_json(v: &Val) -> Result<JsonValue, ScriptError> {
    Ok(v.to_script_value()?.to_json())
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

fn get_bool(rec: &BTreeMap<Arc<str>, Val>, key: &str, default: bool) -> bool {
    rec.get(key)
        .and_then(|v| v.as_bool(key).ok())
        .unwrap_or(default)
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

/// Dispatches `Rights.*` constructors & policy lattice evaluators.
pub fn call_rights(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "bloomberg_dlplus_template" => {
            check_arity("Rights.bloomberg_dlplus_template", args, 1)?;
            let rec = as_rec(&args[0], "Rights.bloomberg_dlplus_template")?;
            let ver = get_str(rec, "version").unwrap_or("2.0.0");
            let eff_from = get_str(rec, "effective_from").unwrap_or("2027-01-01T00:00:00Z");
            let eff_from_unix = i64::try_from(get_u64(rec, "effective_from_unix", 1_798_761_600))
                .unwrap_or(1_798_761_600);
            let status = if get_bool(rec, "scheduled_future", true) {
                PolicyLifecycleStatus::ScheduledFuture
            } else {
                PolicyLifecycleStatus::Active
            };
            let pol = bloomberg_dlplus_template(
                ver,
                eff_from,
                eff_from_unix,
                Some("2028-12-31T23:59:59Z"),
                Some(1_861_919_999),
                status,
            );
            pol.validate().map_err(|e| err_host("Rights", e.to_string()))?;
            let j = serde_json::to_value(&pol).map_err(|e| err_host("Rights", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "sec_edgar_public" => {
            check_arity("Rights.sec_edgar_public", args, 0)?;
            let pol = sec_edgar_public_template();
            let j = serde_json::to_value(&pol).map_err(|e| err_host("Rights", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "morningstar_research" => {
            check_arity("Rights.morningstar_research", args, 0)?;
            let pol = morningstar_research_template();
            let j = serde_json::to_value(&pol).map_err(|e| err_host("Rights", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "lseg_ticks_template" => {
            check_arity("Rights.lseg_ticks_template", args, 0)?;
            let pol = lseg_ticks_template();
            let j = serde_json::to_value(&pol).map_err(|e| err_host("Rights", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "compose_lattice" => {
            check_arity("Rights.compose_lattice", args, 1)?;
            let rec = as_rec(&args[0], "Rights.compose_lattice")?;
            let layer = get_str(rec, "catalog_layer").unwrap_or("gold_consumer_aligned");
            let att = get_str(rec, "legal_attestation_id").filter(|s| !s.trim().is_empty());
            let inputs_val = rec
                .get("inputs")
                .ok_or_else(|| err_host("Rights", "missing `inputs` list"))?;
            let inputs_list = inputs_val.as_list("inputs")?;
            let mut decoded: Vec<(String, RightsPolicyIr)> = Vec::with_capacity(inputs_list.len());
            for item in inputs_list {
                let item_rec = as_rec(item, "Rights.compose_lattice.input")?;
                let urn = req_str("Rights", item_rec, "urn")?.to_owned();
                let pol_val = item_rec
                    .get("policy")
                    .ok_or_else(|| err_host("Rights", "missing `policy` in input"))?;
                let pol_json = val_to_json(pol_val)?;
                let pol: RightsPolicyIr = serde_json::from_value(pol_json)
                    .map_err(|e| err_host("Rights", format!("invalid policy JSON: {e}")))?;
                decoded.push((urn, pol));
            }
            let refs: Vec<(&str, &RightsPolicyIr)> =
                decoded.iter().map(|(u, p)| (u.as_str(), p)).collect();
            match compose_policy_lattice(layer, &refs, att) {
                Ok(composed) => {
                    let j = serde_json::to_value(&composed)
                        .map_err(|e| err_host("Rights", e.to_string()))?;
                    Ok(json_to_val(&serde_json::json!({ "ok": true, "composed": j })))
                }
                Err(e) => Ok(json_to_val(
                    &serde_json::json!({ "ok": false, "error": e.to_string() }),
                )),
            }
        }
        "legal_hold" => {
            check_arity("Rights.legal_hold", args, 1)?;
            let rec = as_rec(&args[0], "Rights.legal_hold")?;
            let access_mode = match get_str(rec, "access_mode").unwrap_or("preserve_normal_access") {
                "freeze_and_restrict_to_legal_only" | "legal_only" => {
                    LegalHoldAccessMode::FreezeAndRestrictToLegalOnly
                }
                "read_only_no_transform" => LegalHoldAccessMode::ReadOnlyNoTransform,
                _ => LegalHoldAccessMode::PreserveNormalAccess,
            };
            let hold = LegalHoldSpec {
                hold_id: req_str("Rights", rec, "hold_id")?.to_owned(),
                matter_id: req_str("Rights", rec, "matter_id")?.to_owned(),
                placed_by_principal: get_str(rec, "placed_by")
                    .unwrap_or("legal.counsel@meridian.example")
                    .to_owned(),
                placed_at: get_str(rec, "placed_at")
                    .unwrap_or("2026-12-20T00:00:00Z")
                    .to_owned(),
                scope: LegalHoldScope {
                    dataset_urns: parse_strings(rec, "dataset_urns")?,
                    vendor_ids: parse_strings(rec, "vendor_ids")?,
                    entity_ids: parse_strings(rec, "entity_ids")?,
                    custodians: parse_strings(rec, "custodians")?,
                    valid_from: get_str(rec, "valid_from").map(str::to_owned),
                    valid_to: get_str(rec, "valid_to").map(str::to_owned),
                },
                suspend_all_deletions_and_shredding: true,
                access_mode,
                dual_control_release: get_bool(rec, "dual_control_release", true),
                released_at: None,
                release_disposition: None,
            };
            hold.validate()
                .map_err(|e| err_host("Rights", e.to_string()))?;
            let j = serde_json::to_value(&hold).map_err(|e| err_host("Rights", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        "declare_non_renewal_bloomberg_3tier" => {
            check_arity("Rights.declare_non_renewal_bloomberg_3tier", args, 1)?;
            let rec = as_rec(&args[0], "Rights.declare_non_renewal_bloomberg_3tier")?;
            let notice = NonRenewalNotice {
                retiring_urn: req_str("Rights", rec, "retiring_urn")?.to_owned(),
                status: PolicyLifecycleStatus::NonRenewalDeclared,
                declared_at: get_str(rec, "declared_at")
                    .unwrap_or("2026-09-01T00:00:00Z")
                    .to_owned(),
                sunset_at: get_str(rec, "sunset_at")
                    .unwrap_or("2027-03-31T23:59:59Z")
                    .to_owned(),
                sunset_unix: i64::try_from(get_u64(rec, "sunset_unix", 1_806_537_599))
                    .unwrap_or(1_806_537_599),
                reason: get_str(rec, "reason")
                    .unwrap_or("Consolidating expensive monolithic LSEG ticks into 3 tiered Bloomberg distributions")
                    .to_owned(),
                block_new_subscriptions: true,
                ci_build_break_days_before_sunset: 30,
                replacement_product_urn: Some(
                    "urn:dxp:product:source_aligned.bloomberg_equity_ticks".to_owned(),
                ),
                topology: MigrationTopology::OneToMany,
                options: vec![
                    MigrationOption {
                        target_distribution_urn:
                            "urn:dxp:dist:source_aligned.bbg_ticks.dlplus_daily".to_owned(),
                        display_name: "Bloomberg DL+ Daily Tick File (Default)".to_owned(),
                        is_recommended_default: true,
                        recommended_for: vec![
                            "Quant backtesting".to_owned(),
                            "Alpha research".to_owned(),
                            "Daily NAV & attribution".to_owned(),
                        ],
                        not_recommended_for: vec!["Live execution algos".to_owned()],
                        schema_crosswalk_note: "Map LSEG RIC -> OpenFIGI + CUSIP; daily Iceberg partition"
                            .to_owned(),
                        economics: CommercialEconomics {
                            cost_tier: CostTier::Low,
                            relative_cost_index: 0.08,
                            fee_drivers: "Flat enterprise DL+ file license; zero exchange RT fees"
                                .to_owned(),
                            economic_guidance_note: "Saves ~90% vs LSEG Real-Time; recommended default"
                                .to_owned(),
                            approval_gate: ApprovalGate::AutoApproved,
                        },
                    },
                    MigrationOption {
                        target_distribution_urn:
                            "urn:dxp:dist:source_aligned.bbg_ticks.bpipe_dly20m".to_owned(),
                        display_name: "Bloomberg B-PIPE 20m Delayed Stream".to_owned(),
                        is_recommended_default: false,
                        recommended_for: vec![
                            "Intraday risk dashboards".to_owned(),
                            "Middle-office surveillance".to_owned(),
                        ],
                        not_recommended_for: vec!["Sub-second TCA / execution".to_owned()],
                        schema_crosswalk_note: "B-PIPE stream with 20m delayed event_time".to_owned(),
                        economics: CommercialEconomics {
                            cost_tier: CostTier::Medium,
                            relative_cost_index: 0.25,
                            fee_drivers: "Waives real-time exchange fees; lower non-display tier"
                                .to_owned(),
                            economic_guidance_note: "Saves ~75% vs Real-Time B-PIPE".to_owned(),
                            approval_gate: ApprovalGate::DataStewardRequired,
                        },
                    },
                    MigrationOption {
                        target_distribution_urn:
                            "urn:dxp:dist:source_aligned.bbg_ticks.bpipe_rt".to_owned(),
                        display_name: "Bloomberg B-PIPE Real-Time Stream".to_owned(),
                        is_recommended_default: false,
                        recommended_for: vec![
                            "Live execution algos".to_owned(),
                            "Real-time trading desk TCA".to_owned(),
                        ],
                        not_recommended_for: vec!["Batch research & EOD reporting".to_owned()],
                        schema_crosswalk_note: "Map LSEG RIC -> Bloomberg FIGI / B-PIPE ticker"
                            .to_owned(),
                        economics: CommercialEconomics {
                            cost_tier: CostTier::Premium,
                            relative_cost_index: 1.0,
                            fee_drivers: "Full exchange real-time + per-seat + non-display fees"
                                .to_owned(),
                            economic_guidance_note: "Highest cost tier; requires FinOps + Desk Head approval"
                                .to_owned(),
                            approval_gate: ApprovalGate::FinOpsAndDeskHeadRequired,
                        },
                    },
                ],
                notify_channels: vec![
                    DeprecationNotifyChannel::DataCatalogBanner,
                    DeprecationNotifyChannel::Rfc8594HttpHeaders,
                    DeprecationNotifyChannel::ArrowFlightMetadata,
                    DeprecationNotifyChannel::McpStructuredWarning,
                    DeprecationNotifyChannel::CiGateDiagnostic,
                    DeprecationNotifyChannel::KafkaCloudEvent,
                    DeprecationNotifyChannel::SlackOrTeamsOwners,
                    DeprecationNotifyChannel::AutoJiraOrServiceNowTicket,
                ],
            };
            notice
                .validate()
                .map_err(|e| err_host("Rights", e.to_string()))?;
            let j = serde_json::to_value(&notice).map_err(|e| err_host("Rights", e.to_string()))?;
            Ok(json_to_val(&j))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Rights.{other}"),
        }),
    }
}

/// Dispatches `Unstructured.*` source constructors enforcing `UntrustedDmz` vs. `PrivateCore` and
/// mandatory `Source Aligned` tagging.
pub fn call_unstructured(func: &str, args: &[Val]) -> Result<Val, ScriptError> {
    match func {
        "source" => {
            check_arity("Unstructured.source", args, 1)?;
            let rec = as_rec(&args[0], "Unstructured.source")?;
            let kind_str = req_str("Unstructured", rec, "kind")?;
            let source_kind = UnstructuredSourceKind::parse(kind_str)
                .map_err(|e| err_host("Unstructured", e.to_string()))?;
            let domain_str = get_str(rec, "security_domain").unwrap_or(
                if source_kind.requires_untrusted_dmz() {
                    "untrusted_dmz"
                } else {
                    "private_core"
                },
            );
            let security_domain = if domain_str.eq_ignore_ascii_case("untrusted_dmz") {
                SecurityDomain::UntrustedDmz {
                    detonation_profile: if source_kind == UnstructuredSourceKind::SecEdgarOpenGov {
                        DetonationProfile::StrictCdrHtmlAndIxbrl
                    } else {
                        DetonationProfile::StrictCdrAndPromptScreen
                    },
                    handoff_s3_uri: get_str(rec, "handoff_s3_uri")
                        .unwrap_or("s3://dxp-dmz-detonated-stage/")
                        .to_owned(),
                    attestation_kms_key_ref: get_str(rec, "attestation_kms_key_ref")
                        .unwrap_or("aws-kms://dmz-cdr-signer")
                        .to_owned(),
                }
            } else {
                SecurityDomain::PrivateCore
            };
            let mut tags = parse_strings(rec, "catalog_tags")?;
            if tags.is_empty() {
                tags.push("Source Aligned".to_owned());
            }
            let budget_guard = if source_kind == UnstructuredSourceKind::XSentiment {
                Some(BudgetGuard {
                    max_daily_reads: get_u64(rec, "max_daily_reads", 75_000),
                    max_monthly_reads: get_u64(rec, "max_monthly_reads", 2_500_000),
                    warn_pct: 80,
                    hard_stop_pct: 95,
                    estimated_unit_cost_usd: 0.005,
                })
            } else {
                None
            };
            let max_rps = if source_kind == UnstructuredSourceKind::SecEdgarOpenGov {
                8.0
            } else if source_kind == UnstructuredSourceKind::Substack {
                0.5
            } else {
                5.0
            };
            let spec = UnstructuredIngestSpec {
                source_id: req_str("Unstructured", rec, "source_id")?.to_owned(),
                source_kind,
                provider_id: req_str("Unstructured", rec, "provider_id")?.to_owned(),
                system_of_record: req_str("Unstructured", rec, "system_of_record")?.to_owned(),
                rights_policy_id: req_str("Unstructured", rec, "rights_policy_id")?.to_owned(),
                catalog_tags: tags,
                security_domain,
                endpoint_or_uri: req_str("Unstructured", rec, "endpoint_or_uri")?.to_owned(),
                credential_ref: get_str(rec, "credential_ref").map(str::to_owned),
                user_agent: get_str(rec, "user_agent").map(str::to_owned),
                bronze_cas_uri: get_str(rec, "bronze_cas_uri")
                    .unwrap_or("s3://dxp-lake/bronze/unstructured/blobs/")
                    .to_owned(),
                rate_profile: ExternalRateProfile {
                    max_rps,
                    burst_capacity: 8,
                    max_in_flight: 6,
                    min_spacing_ms: 125,
                    latency_slo_ms: Some(1500),
                    respect_retry_after: true,
                    peak_utc_start_hour: None,
                    peak_utc_end_hour: None,
                    peak_multiplier: None,
                },
                budget_guard,
                enforce_robots_and_tdm_rep: source_kind.requires_untrusted_dmz(),
                acl_fast_path: matches!(
                    source_kind,
                    UnstructuredSourceKind::SharePointOnline
                        | UnstructuredSourceKind::ConfluenceCloud
                ),
                compliance_deletion_cron: if source_kind == UnstructuredSourceKind::XSentiment {
                    Some("0 */6 * * *".to_owned())
                } else {
                    None
                },
                chunking: ChunkingPolicy::default(),
            };
            match spec.validate() {
                Ok(()) => {
                    let j = serde_json::to_value(&spec)
                        .map_err(|e| err_host("Unstructured", e.to_string()))?;
                    Ok(json_to_val(&serde_json::json!({ "ok": true, "spec": j })))
                }
                Err(e) => Ok(json_to_val(
                    &serde_json::json!({ "ok": false, "error": e.to_string() }),
                )),
            }
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Unstructured.{other}"),
        }),
    }
}
