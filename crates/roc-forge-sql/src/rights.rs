//! Computable Usage Rights, Restrictions & Obligations Policy IR (`Rights.*`),
//! W3C ODRL 2.2 + SPDX 3.0 + Commercial Market-Data SKU modeling (Bloomberg, LSEG/Refinitiv,
//! Morningstar, S&P Global), Compile-Time Commingling & Derivative-Works Lattice,
//! Legal Hold Overrides, and Advance Non-Renewal / 1-to-Many Economic Migration Plans.
//!
//! 100% pure Rust (`#![forbid(unsafe_code)]`, `wasm32`-clean).

use std::collections::BTreeSet;

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::types::SqlError;

// ---------------------------------------------------------------------------
// 1. Policy Lifecycle, License Basis & Rights Matrix (Human vs. AI OBO)
// ---------------------------------------------------------------------------

/// Lifecycle state of a versioned [`RightsPolicyIr`] or catalog distribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyLifecycleStatus {
    Draft,
    LegalReviewed,
    /// Signed contract with a future `effective_from` timestamp (Time-in-Force).
    ScheduledFuture,
    Active,
    Superseded,
    /// Intent not to renew announced in advance; blocks new subscriptions.
    NonRenewalDeclared,
    /// Active migration period with sunset deadline and replacement options.
    DeprecatedWithSunset,
    ReadOnlyGracePeriod,
    TerminatedPurging,
    PurgedCertified,
}

impl PolicyLifecycleStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::LegalReviewed => "legal_reviewed",
            Self::ScheduledFuture => "scheduled_future",
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::NonRenewalDeclared => "non_renewal_declared",
            Self::DeprecatedWithSunset => "deprecated_with_sunset",
            Self::ReadOnlyGracePeriod => "read_only_grace_period",
            Self::TerminatedPurging => "terminated_purging",
            Self::PurgedCertified => "purged_certified",
        }
    }

    #[must_use]
    pub const fn blocks_new_subscriptions(self) -> bool {
        matches!(
            self,
            Self::NonRenewalDeclared
                | Self::DeprecatedWithSunset
                | Self::ReadOnlyGracePeriod
                | Self::TerminatedPurging
                | Self::PurgedCertified
        )
    }
}

/// Underlying legal basis for an asset's usage rights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
pub enum LicenseBasis {
    /// Paid market-data or enterprise vendor contract / SKU (Bloomberg, LSEG, Morningstar, S&P).
    CommercialContract {
        contract_ref: String,
        product_sku: String,
    },
    /// Open-source or open-content SPDX 3.0 expression (`MIT`, `Apache-2.0`, `CC-BY-4.0`, `CC-BY-NC-4.0`, `CC-BY-SA-4.0`).
    SpdxOpenSource { spdx_expr: String },
    /// Public domain (e.g., `US-Gov-17USC105` for SEC EDGAR, or `CC0-1.0`).
    PublicDomain { statutory_ref: String },
    /// No explicit license found — defaults fail-closed (internal research only, zero AI training/redistribution).
    UnlicensedFailClosed,
}

/// Permission grant level for one capability axis (deny-by-default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GrantMode {
    Denied,
    Allowed,
    SeatGated { entitlement_group: String },
    AllowedInVpcOnly,
    AllowedWithConditions { condition: String },
}

impl GrantMode {
    #[must_use]
    pub const fn is_permitted(&self) -> bool {
        !matches!(self, Self::Denied)
    }

    /// Fail-closed lattice meet (`a ∧ b`): the stricter restriction always dominates.
    #[must_use]
    pub fn meet(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Denied, _) | (_, Self::Denied) => Self::Denied,
            (Self::SeatGated { entitlement_group: a }, Self::SeatGated { entitlement_group: b }) => {
                if a == b {
                    Self::SeatGated {
                        entitlement_group: a.clone(),
                    }
                } else {
                    Self::AllowedWithConditions {
                        condition: format!("requires_both_seats({a},{b})"),
                    }
                }
            }
            (Self::SeatGated { entitlement_group }, _)
            | (_, Self::SeatGated { entitlement_group }) => Self::SeatGated {
                entitlement_group: entitlement_group.clone(),
            },
            (Self::AllowedInVpcOnly, _) | (_, Self::AllowedInVpcOnly) => Self::AllowedInVpcOnly,
            (Self::AllowedWithConditions { condition: a }, Self::AllowedWithConditions { condition: b }) => {
                Self::AllowedWithConditions {
                    condition: format!("{a} AND {b}"),
                }
            }
            (Self::AllowedWithConditions { condition }, Self::Allowed)
            | (Self::Allowed, Self::AllowedWithConditions { condition }) => {
                Self::AllowedWithConditions {
                    condition: condition.clone(),
                }
            }
            (Self::Allowed, Self::Allowed) => Self::Allowed,
        }
    }
}

/// Governs whether upstream data may be transformed or mixed into downstream derived works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "derived_mode", rename_all = "snake_case")]
pub enum DerivedWorksPolicy {
    /// No derivative tables, indices, or databases permitted (e.g., Morningstar Research PDFs).
    Prohibited,
    /// Standard Bloomberg/LSEG/S&P clause: permitted only if source values cannot be reverse-engineered.
    AllowedIfNonReversible {
        requires_legal_attestation: bool,
    },
    /// Permitted, but all upstream restrictions and obligations permanently travel downstream.
    AllowedTainted,
    /// Public domain or permissive SPDX (`CC0-1.0`, `MIT`, `Apache-2.0`); provenance still travels.
    AllowedUntainted,
}

/// Complete capability matrix explicitly decoupling Human Display from AI Agent OBO & Training.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRightsMatrix {
    pub human_display_internal: GrantMode,
    pub internal_redistribution: GrantMode,
    pub external_redistribution: GrantMode,
    pub non_display_risk_and_quant: GrantMode,
    pub non_display_trading_algo: GrantMode,
    pub persistent_storage: GrantMode,
    pub derived_works: DerivedWorksPolicy,
    /// Human-initiated RAG inference (in-VPC vs. external).
    pub ai_rag_inference_human: GrantMode,
    /// Explicitly decoupled from `human_display_internal`: a human may have a seat while an AI agent
    /// acting On-Behalf-Of (`agent_obo`) that same human is FORBIDDEN!
    pub ai_agent_obo_inference: GrantMode,
    pub ai_agent_autonomous_inference: GrantMode,
    /// Whether raw payloads may be embedded into dense vectors (some vendors treat vector DBs as derivative DBs).
    pub ai_embedding_vectorization: GrantMode,
    pub ai_model_fine_tuning: GrantMode,
    pub ai_model_pretraining: GrantMode,
    pub external_llm_egress: GrantMode,
}

impl UsageRightsMatrix {
    /// Strictest fail-closed baseline (used for `UnlicensedFailClosed` or unknown assets).
    #[must_use]
    pub const fn fail_closed_internal_only() -> Self {
        Self {
            human_display_internal: GrantMode::Allowed,
            internal_redistribution: GrantMode::Denied,
            external_redistribution: GrantMode::Denied,
            non_display_risk_and_quant: GrantMode::AllowedInVpcOnly,
            non_display_trading_algo: GrantMode::Denied,
            persistent_storage: GrantMode::AllowedInVpcOnly,
            derived_works: DerivedWorksPolicy::AllowedTainted,
            ai_rag_inference_human: GrantMode::AllowedInVpcOnly,
            ai_agent_obo_inference: GrantMode::Denied,
            ai_agent_autonomous_inference: GrantMode::Denied,
            ai_embedding_vectorization: GrantMode::AllowedInVpcOnly,
            ai_model_fine_tuning: GrantMode::Denied,
            ai_model_pretraining: GrantMode::Denied,
            external_llm_egress: GrantMode::Denied,
        }
    }

    /// Public domain baseline (e.g., SEC EDGAR `17 U.S.C. § 105`, `CC0-1.0`).
    #[must_use]
    pub const fn public_domain() -> Self {
        Self {
            human_display_internal: GrantMode::Allowed,
            internal_redistribution: GrantMode::Allowed,
            external_redistribution: GrantMode::Allowed,
            non_display_risk_and_quant: GrantMode::Allowed,
            non_display_trading_algo: GrantMode::Allowed,
            persistent_storage: GrantMode::Allowed,
            derived_works: DerivedWorksPolicy::AllowedUntainted,
            ai_rag_inference_human: GrantMode::Allowed,
            ai_agent_obo_inference: GrantMode::Allowed,
            ai_agent_autonomous_inference: GrantMode::Allowed,
            ai_embedding_vectorization: GrantMode::Allowed,
            ai_model_fine_tuning: GrantMode::Allowed,
            ai_model_pretraining: GrantMode::Allowed,
            external_llm_egress: GrantMode::Allowed,
        }
    }
}

/// Surfaces where mandatory vendor attribution notices must be displayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionSurface {
    DataCatalog,
    Marketplace,
    PortalUi,
    ExportedPdf,
    PublicMaterials,
    RagCitation,
    McpResponse,
}

/// Machine-tracked obligations (ODRL Duties) compiled into UI, reports, and telemetry jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "obligation", rename_all = "snake_case")]
pub enum PolicyObligation {
    AttributionRequired {
        notice_template: String,
        surfaces: Vec<AttributionSurface>,
    },
    UsageTelemetryReporting {
        cadence: String,
        format: String,
        metrics: Vec<String>,
    },
    TerminationDestructionCert {
        deadline_days: u32,
        crypto_shred_acceptable: bool,
        attest_to_email: String,
    },
    SeatCapEnforcement {
        max_named_users: u32,
        entitlement_group_ref: String,
    },
    CopyleftShareAlike {
        spdx_license: String,
    },
    ProvenancePointerRequired,
}

/// KMS key strategy for cryptographic erasure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KmsCmkStrategy {
    /// Dedicated AWS KMS Customer Managed Key per `(vendor_id, contract_id, retention_cohort)`.
    DedicatedPerContractEpoch,
    SharedDomainCmk,
    PublicUnencryptedAllowed,
}

/// Post-termination / retention expiry action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TerminationAction {
    CryptoShredAndCertify { deadline_days: u32 },
    HardDeleteAndCryptoShred { deadline_days: u32 },
    ImmutableRegulatoryArchive { min_years: u32 },
}

/// Retention and cryptographic erasure policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionAndShreddingPolicy {
    pub max_retention_days: Option<u32>,
    pub kms_cmk_strategy: KmsCmkStrategy,
    pub on_termination: TerminationAction,
    #[serde(default = "default_true")]
    pub block_sse_c_via_scp: bool,
}

const fn default_true() -> bool {
    true
}

/// Downstream Policy Enforcement Points receiving compiled policy updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PepTarget {
    PorticoCedar,
    DxpCedar,
    DatabricksUnityCatalog,
    SnowflakeRls,
    PostgresRls,
    QdrantPayloads,
    AwsKmsLifecycle,
}

/// Canonical machine-readable Usage Rights, Restrictions & Obligations Policy IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RightsPolicyIr {
    pub policy_id: String,
    pub version: String,
    pub status: PolicyLifecycleStatus,
    pub vendor_id: String,
    pub system_of_record: String,
    pub license_basis: LicenseBasis,
    /// RFC 3339 timestamp when policy takes effect (may be future-dated for signed contracts!).
    pub effective_from: String,
    pub effective_until: Option<String>,
    /// Inclusive Unix epoch seconds (derived/validated alongside RFC 3339 for Cedar `context.now_unix`).
    pub effective_from_unix: i64,
    pub effective_until_unix: Option<i64>,
    #[serde(default = "default_notice_days")]
    pub notice_lead_days: u32,
    pub supersedes_version: Option<String>,
    pub rights: UsageRightsMatrix,
    /// Vendors whose feeds may NOT be commingled with this policy's data in a downstream join.
    #[serde(default)]
    pub forbid_commingling_with: Vec<String>,
    #[serde(default)]
    pub obligations: Vec<PolicyObligation>,
    pub retention: RetentionAndShreddingPolicy,
    #[serde(default)]
    pub pep_targets: Vec<PepTarget>,
    pub legal_approved_by: Option<String>,
    #[serde(default)]
    pub content_sha256: String,
}

const fn default_notice_days() -> u32 {
    60
}

impl RightsPolicyIr {
    /// Validates structural invariants and computes deterministic `content_sha256`.
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.policy_id.trim().is_empty() {
            return Err(SqlError::InvalidSpec("`policy_id` must not be empty".to_owned()));
        }
        if self.vendor_id.trim().is_empty() || self.system_of_record.trim().is_empty() {
            return Err(SqlError::InvalidSpec(
                "`vendor_id` and `system_of_record` are required on RightsPolicyIr".to_owned(),
            ));
        }
        if let Some(until) = self.effective_until_unix
            && until <= self.effective_from_unix
        {
            return Err(SqlError::InvalidSpec(format!(
                "policy `{}` `effective_until_unix` ({until}) must be > `effective_from_unix` ({})",
                self.policy_id, self.effective_from_unix
            )));
        }
        if matches!(self.license_basis, LicenseBasis::UnlicensedFailClosed)
            && (self.rights.ai_model_pretraining.is_permitted()
                || self.rights.ai_model_fine_tuning.is_permitted()
                || self.rights.external_redistribution.is_permitted())
        {
            return Err(SqlError::InvalidSpec(format!(
                "Unlicensed policy `{}` must remain fail-closed for AI training and external redistribution",
                self.policy_id
            )));
        }
        Ok(())
    }

    /// Computes a deterministic SHA-256 fingerprint over this policy version.
    #[must_use]
    pub fn compute_fingerprint(&self) -> String {
        let canonical = format!(
            "{}|{}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}",
            self.policy_id,
            self.version,
            self.vendor_id,
            self.system_of_record,
            self.effective_from_unix,
            self.effective_until_unix,
            self.rights,
            self.forbid_commingling_with,
            self.obligations
        );
        sha256_hex(canonical.as_bytes())
    }

    /// Returns true if `now_unix` falls within `[effective_from_unix, effective_until_unix]`.
    #[must_use]
    pub fn is_in_force_at(&self, now_unix: i64) -> bool {
        now_unix >= self.effective_from_unix
            && self
                .effective_until_unix
                .is_none_or(|until| now_unix <= until)
    }

    /// Extracts all required attribution notices from `self.obligations`.
    #[must_use]
    pub fn attribution_notices(&self) -> Vec<String> {
        self.obligations
            .iter()
            .filter_map(|ob| match ob {
                PolicyObligation::AttributionRequired { notice_template, .. } => {
                    Some(notice_template.clone())
                }
                _ => None,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// 2. Downstream Provenance & Compile-Time Policy Lattice (PolicyA ⊗ PolicyB)
// ---------------------------------------------------------------------------

/// Mandatory provenance envelope carried by every downstream Silver/Gold/Vector/Semantic asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceEnvelope {
    pub catalog_layer: String,
    pub origin_systems_of_record: Vec<String>,
    pub origin_vendors: Vec<String>,
    pub source_aligned_datasets: Vec<String>,
    pub effective_policy_versions: Vec<String>,
    pub attribution_notices: Vec<String>,
}

impl ProvenanceEnvelope {
    /// Fail-closed check forbidding publication of downstream assets with stripped provenance.
    pub fn validate_non_empty(&self) -> Result<(), SqlError> {
        if self.origin_systems_of_record.is_empty()
            || self.origin_vendors.is_empty()
            || self.source_aligned_datasets.is_empty()
        {
            return Err(SqlError::InvalidSpec(
                "downstream asset missing mandatory provenance (`origin_systems_of_record`, `origin_vendors`, or `source_aligned_datasets`)"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

/// Output of evaluating the fail-closed Policy Lattice (`PolicyA ⊗ PolicyB ...`) for a transformation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposedDerivedPolicy {
    pub effective_rights: UsageRightsMatrix,
    pub effective_max_retention_days: Option<u32>,
    pub inherited_obligations: Vec<PolicyObligation>,
    pub provenance: ProvenanceEnvelope,
    pub legal_attestation_id: Option<String>,
}

/// Evaluates `PolicyA ⊗ PolicyB ...` across all upstream `Source Aligned` policies for a derived
/// Silver/Gold/Semantic transformation.
///
/// Fails closed with `SqlError::InvalidSpec` if:
/// - Any two upstream vendors forbid commingling with one another (e.g., Bloomberg + LSEG);
/// - Any upstream policy sets `DerivedWorksPolicy::Prohibited` (e.g., Morningstar Research PDFs);
/// - Any upstream policy requires a Legal non-reversibility attestation and none was supplied.
pub fn compose_policy_lattice(
    catalog_layer: &str,
    upstream_inputs: &[(&str, &RightsPolicyIr)],
    legal_non_reversible_attestation_id: Option<&str>,
) -> Result<ComposedDerivedPolicy, SqlError> {
    if upstream_inputs.is_empty() {
        return Err(SqlError::InvalidSpec(
            "compose_policy_lattice requires at least one upstream input policy".to_owned(),
        ));
    }

    // 1. Check pairwise vendor commingling prohibitions
    let present_vendors: BTreeSet<&str> = upstream_inputs
        .iter()
        .map(|(_, p)| p.vendor_id.as_str())
        .collect();
    for (_, pol) in upstream_inputs {
        for forbidden in &pol.forbid_commingling_with {
            if present_vendors.contains(forbidden.as_str()) {
                return Err(SqlError::InvalidSpec(format!(
                    "PROHIBITED_VENDOR_COMMINGLING: policy `{}@{}` ({}) forbids commingling with `{forbidden}`",
                    pol.policy_id, pol.version, pol.vendor_id
                )));
            }
        }
    }

    // 2. Check derived-works eligibility & legal attestation requirement
    let mut requires_attestation = false;
    let mut any_tainted = false;
    for (_, pol) in upstream_inputs {
        match &pol.rights.derived_works {
            DerivedWorksPolicy::Prohibited => {
                return Err(SqlError::InvalidSpec(format!(
                    "DERIVED_WORKS_PROHIBITED: policy `{}@{}` ({}) forbids creating derived tables/products",
                    pol.policy_id, pol.version, pol.vendor_id
                )));
            }
            DerivedWorksPolicy::AllowedIfNonReversible {
                requires_legal_attestation,
            } => {
                if *requires_legal_attestation {
                    requires_attestation = true;
                }
                any_tainted = true;
            }
            DerivedWorksPolicy::AllowedTainted => {
                any_tainted = true;
            }
            DerivedWorksPolicy::AllowedUntainted => {}
        }
    }
    if requires_attestation
        && legal_non_reversible_attestation_id.is_none_or(|id| id.trim().is_empty())
    {
        return Err(SqlError::InvalidSpec(
            "LEGAL_ATTESTATION_REQUIRED: upstream commercial policy requires a signed Legal Non-Reversible Derivative Attestation before publishing derived work"
                .to_owned(),
        ));
    }

    // 3. Meet all rights (most restrictive wins)
    let mut iter = upstream_inputs.iter().map(|(_, p)| &p.rights);
    let first = iter.next().expect("non-empty checked above").clone();
    let mut eff = iter.fold(first, |acc, r| UsageRightsMatrix {
        human_display_internal: acc.human_display_internal.meet(&r.human_display_internal),
        internal_redistribution: acc.internal_redistribution.meet(&r.internal_redistribution),
        external_redistribution: acc.external_redistribution.meet(&r.external_redistribution),
        non_display_risk_and_quant: acc
            .non_display_risk_and_quant
            .meet(&r.non_display_risk_and_quant),
        non_display_trading_algo: acc
            .non_display_trading_algo
            .meet(&r.non_display_trading_algo),
        persistent_storage: acc.persistent_storage.meet(&r.persistent_storage),
        derived_works: if requires_attestation {
            DerivedWorksPolicy::AllowedIfNonReversible {
                requires_legal_attestation: true,
            }
        } else if any_tainted {
            DerivedWorksPolicy::AllowedTainted
        } else {
            DerivedWorksPolicy::AllowedUntainted
        },
        ai_rag_inference_human: acc.ai_rag_inference_human.meet(&r.ai_rag_inference_human),
        ai_agent_obo_inference: acc.ai_agent_obo_inference.meet(&r.ai_agent_obo_inference),
        ai_agent_autonomous_inference: acc
            .ai_agent_autonomous_inference
            .meet(&r.ai_agent_autonomous_inference),
        ai_embedding_vectorization: acc
            .ai_embedding_vectorization
            .meet(&r.ai_embedding_vectorization),
        ai_model_fine_tuning: acc.ai_model_fine_tuning.meet(&r.ai_model_fine_tuning),
        ai_model_pretraining: acc.ai_model_pretraining.meet(&r.ai_model_pretraining),
        external_llm_egress: acc.external_llm_egress.meet(&r.external_llm_egress),
    });
    eff.derived_works = if requires_attestation {
        DerivedWorksPolicy::AllowedIfNonReversible {
            requires_legal_attestation: true,
        }
    } else if any_tainted {
        DerivedWorksPolicy::AllowedTainted
    } else {
        DerivedWorksPolicy::AllowedUntainted
    };

    // 4. Minimum retention days, union of obligations & mandatory provenance envelope
    let min_ret = upstream_inputs
        .iter()
        .filter_map(|(_, p)| p.retention.max_retention_days)
        .min();

    let mut sors = BTreeSet::new();
    let mut vendors = BTreeSet::new();
    let mut datasets = BTreeSet::new();
    let mut pol_vers = BTreeSet::new();
    let mut notices = BTreeSet::new();
    let mut obligations = Vec::new();
    let mut seen_ob_keys = BTreeSet::new();

    for (urn, pol) in upstream_inputs {
        sors.insert(pol.system_of_record.clone());
        vendors.insert(pol.vendor_id.clone());
        datasets.insert((*urn).to_owned());
        pol_vers.insert(format!("{}@{}", pol.policy_id, pol.version));
        for notice in pol.attribution_notices() {
            notices.insert(notice);
        }
        for ob in &pol.obligations {
            let key = serde_json::to_string(ob).unwrap_or_default();
            if seen_ob_keys.insert(key) {
                obligations.push(ob.clone());
            }
        }
    }

    let provenance = ProvenanceEnvelope {
        catalog_layer: catalog_layer.to_owned(),
        origin_systems_of_record: sors.into_iter().collect(),
        origin_vendors: vendors.into_iter().collect(),
        source_aligned_datasets: datasets.into_iter().collect(),
        effective_policy_versions: pol_vers.into_iter().collect(),
        attribution_notices: notices.into_iter().collect(),
    };
    provenance.validate_non_empty()?;

    Ok(ComposedDerivedPolicy {
        effective_rights: eff,
        effective_max_retention_days: min_ret,
        inherited_obligations: obligations,
        provenance,
        legal_attestation_id: legal_non_reversible_attestation_id.map(str::to_owned),
    })
}

// ---------------------------------------------------------------------------
// 3. Legal Hold Specification (Legal Persona Precedence Override)
// ---------------------------------------------------------------------------

/// Access behavior while a Legal Hold is active on matching assets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegalHoldAccessMode {
    /// Silent eDiscovery hold: preserves normal business access to prevent tipping-off/spoliation.
    PreserveNormalAccess,
    /// Regulatory quarantine: Cedar blocks all non-Legal principals immediately.
    FreezeAndRestrictToLegalOnly,
    /// Allows existing human read-only inspection but blocks new transforms, exports, or AI/MCP use.
    ReadOnlyNoTransform,
}

/// Multi-axis scope targeting assets covered by a Legal Hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegalHoldScope {
    #[serde(default)]
    pub dataset_urns: Vec<String>,
    #[serde(default)]
    pub vendor_ids: Vec<String>,
    #[serde(default)]
    pub entity_ids: Vec<String>,
    #[serde(default)]
    pub custodians: Vec<String>,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
}

/// Legal Hold record placed/released exclusively by the `legal_counsel` persona.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegalHoldSpec {
    pub hold_id: String,
    pub matter_id: String,
    pub placed_by_principal: String,
    pub placed_at: String,
    pub scope: LegalHoldScope,
    /// Always true: Legal Hold supersedes S3 TTL, Iceberg compaction, X compliance purge & KMS crypto-shredding!
    #[serde(default = "default_true")]
    pub suspend_all_deletions_and_shredding: bool,
    pub access_mode: LegalHoldAccessMode,
    #[serde(default = "default_true")]
    pub dual_control_release: bool,
    pub released_at: Option<String>,
    pub release_disposition: Option<String>,
}

impl LegalHoldSpec {
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.hold_id.trim().is_empty() || self.matter_id.trim().is_empty() {
            return Err(SqlError::InvalidSpec(
                "`hold_id` and `matter_id` are required on LegalHoldSpec".to_owned(),
            ));
        }
        if self.scope.dataset_urns.is_empty()
            && self.scope.vendor_ids.is_empty()
            && self.scope.entity_ids.is_empty()
            && self.scope.custodians.is_empty()
        {
            return Err(SqlError::InvalidSpec(
                "LegalHoldScope must target at least one dataset, vendor, entity, or custodian"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.released_at.is_none()
    }
}

// ---------------------------------------------------------------------------
// 4. Advance Non-Renewal, Deprecation & 1-to-Many Economic Migration Guidance
// ---------------------------------------------------------------------------

/// Coarse `FinOps` cost tier displayed in Data Catalog, Marketplace & Migration Wizards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostTier {
    FreePublic,
    Low,
    Medium,
    High,
    Premium,
}

impl CostTier {
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::FreePublic => "FREE",
            Self::Low => "$",
            Self::Medium => "$$",
            Self::High => "$$$",
            Self::Premium => "$$$$",
        }
    }
}

/// Governance approval gate required when subscribing to a distribution / replacement tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalGate {
    AutoApproved,
    DataStewardRequired,
    FinOpsAndDeskHeadRequired,
    LegalCounselRequired,
}

/// Commercial economics attached to a Distribution or Migration Option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommercialEconomics {
    pub cost_tier: CostTier,
    /// Relative cost index compared to the highest-cost tier (e.g. `1.0` vs `0.25` vs `0.08`).
    pub relative_cost_index: f64,
    pub fee_drivers: String,
    pub economic_guidance_note: String,
    pub approval_gate: ApprovalGate,
}

/// One replacement target option inside a 1-to-1 or 1-to-Many [`MigrationPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigrationOption {
    pub target_distribution_urn: String,
    pub display_name: String,
    pub is_recommended_default: bool,
    pub recommended_for: Vec<String>,
    pub not_recommended_for: Vec<String>,
    pub schema_crosswalk_note: String,
    pub economics: CommercialEconomics,
}

/// Cardinality of a deprecation replacement plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationTopology {
    OneToOne,
    OneToMany,
    ManyToOne,
    SunsetOnly,
}

/// Channels used to broadcast advance non-renewal / deprecation notices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeprecationNotifyChannel {
    DataCatalogBanner,
    Rfc8594HttpHeaders,
    ArrowFlightMetadata,
    McpStructuredWarning,
    CiGateDiagnostic,
    KafkaCloudEvent,
    SlackOrTeamsOwners,
    AutoJiraOrServiceNowTicket,
}

/// Structured advance deprecation / non-renewal notice with 1-to-Many economic guidance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NonRenewalNotice {
    pub retiring_urn: String,
    pub status: PolicyLifecycleStatus,
    pub declared_at: String,
    pub sunset_at: String,
    pub sunset_unix: i64,
    pub reason: String,
    #[serde(default = "default_true")]
    pub block_new_subscriptions: bool,
    #[serde(default = "default_ci_freeze_days")]
    pub ci_build_break_days_before_sunset: u32,
    pub replacement_product_urn: Option<String>,
    pub topology: MigrationTopology,
    #[serde(default)]
    pub options: Vec<MigrationOption>,
    #[serde(default)]
    pub notify_channels: Vec<DeprecationNotifyChannel>,
}

const fn default_ci_freeze_days() -> u32 {
    30
}

impl NonRenewalNotice {
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.retiring_urn.trim().is_empty() || self.sunset_at.trim().is_empty() {
            return Err(SqlError::InvalidSpec(
                "`retiring_urn` and `sunset_at` are required on NonRenewalNotice".to_owned(),
            ));
        }
        if matches!(
            self.topology,
            MigrationTopology::OneToOne | MigrationTopology::OneToMany
        ) && self.options.is_empty()
        {
            return Err(SqlError::InvalidSpec(
                "OneToOne / OneToMany migration plan must specify at least one MigrationOption"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Returns the recommended default replacement option (lowest cost fit-for-purpose default).
    #[must_use]
    pub fn default_option(&self) -> Option<&MigrationOption> {
        self.options
            .iter()
            .find(|o| o.is_recommended_default)
            .or_else(|| self.options.first())
    }
}

// ---------------------------------------------------------------------------
// 5. Reference Institutional Market Data & Public Policy Templates
// ---------------------------------------------------------------------------

/// Reference Bloomberg Data License Plus (EOD Equity Pricing) policy template —
/// Human seat-gated display allowed, AI Agent OBO & AI Training explicitly DENIED,
/// LSEG commingling forbidden, dedicated KMS CMK crypto-shredding on termination.
#[must_use]
pub fn bloomberg_dlplus_template(
    version: &str,
    effective_from: &str,
    effective_from_unix: i64,
    effective_until: Option<&str>,
    effective_until_unix: Option<i64>,
    status: PolicyLifecycleStatus,
) -> RightsPolicyIr {
    let mut p = RightsPolicyIr {
        policy_id: "pol.bloomberg.dlplus.eq_pricing".to_owned(),
        version: version.to_owned(),
        status,
        vendor_id: "vendor:bloomberg".to_owned(),
        system_of_record: "sor:bloomberg_dlplus".to_owned(),
        license_basis: LicenseBasis::CommercialContract {
            contract_ref: "MSA-2024-BBG / SCH-2026-EQ-09".to_owned(),
            product_sku: "BBG-DLPLUS-EQ-EOD-NONDISPLAY-T2".to_owned(),
        },
        effective_from: effective_from.to_owned(),
        effective_until: effective_until.map(str::to_owned),
        effective_from_unix,
        effective_until_unix,
        notice_lead_days: 60,
        supersedes_version: None,
        rights: UsageRightsMatrix {
            human_display_internal: GrantMode::SeatGated {
                entitlement_group: "entra-group:bbg-dlplus-seats".to_owned(),
            },
            internal_redistribution: GrantMode::AllowedWithConditions {
                condition: "covered_legal_entities_only".to_owned(),
            },
            external_redistribution: GrantMode::Denied,
            non_display_risk_and_quant: GrantMode::Allowed,
            non_display_trading_algo: GrantMode::Denied,
            persistent_storage: GrantMode::AllowedInVpcOnly,
            derived_works: DerivedWorksPolicy::AllowedIfNonReversible {
                requires_legal_attestation: true,
            },
            ai_rag_inference_human: GrantMode::AllowedInVpcOnly,
            ai_agent_obo_inference: GrantMode::Denied,
            ai_agent_autonomous_inference: GrantMode::Denied,
            ai_embedding_vectorization: GrantMode::Denied,
            ai_model_fine_tuning: GrantMode::Denied,
            ai_model_pretraining: GrantMode::Denied,
            external_llm_egress: GrantMode::Denied,
        },
        forbid_commingling_with: vec!["vendor:lseg_refinitiv".to_owned()],
        obligations: vec![
            PolicyObligation::AttributionRequired {
                notice_template: "Source: Bloomberg Finance L.P. (Licensed Equity Data)".to_owned(),
                surfaces: vec![
                    AttributionSurface::DataCatalog,
                    AttributionSurface::Marketplace,
                    AttributionSurface::PortalUi,
                    AttributionSurface::ExportedPdf,
                    AttributionSurface::RagCitation,
                    AttributionSurface::McpResponse,
                ],
            },
            PolicyObligation::UsageTelemetryReporting {
                cadence: "monthly".to_owned(),
                format: "databp".to_owned(),
                metrics: vec!["unique_human_viewers".to_owned(), "non_display_apps".to_owned()],
            },
            PolicyObligation::TerminationDestructionCert {
                deadline_days: 30,
                crypto_shred_acceptable: true,
                attest_to_email: "compliance-certs@bloomberg.example".to_owned(),
            },
        ],
        retention: RetentionAndShreddingPolicy {
            max_retention_days: Some(1825),
            kms_cmk_strategy: KmsCmkStrategy::DedicatedPerContractEpoch,
            on_termination: TerminationAction::CryptoShredAndCertify { deadline_days: 30 },
            block_sse_c_via_scp: true,
        },
        pep_targets: vec![
            PepTarget::PorticoCedar,
            PepTarget::DxpCedar,
            PepTarget::DatabricksUnityCatalog,
            PepTarget::QdrantPayloads,
            PepTarget::AwsKmsLifecycle,
        ],
        legal_approved_by: Some("legal.counsel@meridian.example".to_owned()),
        content_sha256: String::new(),
    };
    p.content_sha256 = p.compute_fingerprint();
    p
}

/// Reference SEC EDGAR Public Domain policy template (`17 U.S.C. § 105`).
#[must_use]
pub fn sec_edgar_public_template() -> RightsPolicyIr {
    let mut p = RightsPolicyIr {
        policy_id: "pol.sec.edgar.public".to_owned(),
        version: "1.0.0".to_owned(),
        status: PolicyLifecycleStatus::Active,
        vendor_id: "vendor:sec_gov".to_owned(),
        system_of_record: "sor:sec_edgar".to_owned(),
        license_basis: LicenseBasis::PublicDomain {
            statutory_ref: "US-Gov-17USC105".to_owned(),
        },
        effective_from: "2020-01-01T00:00:00Z".to_owned(),
        effective_until: None,
        effective_from_unix: 1_577_836_800,
        effective_until_unix: None,
        notice_lead_days: 30,
        supersedes_version: None,
        rights: UsageRightsMatrix::public_domain(),
        forbid_commingling_with: Vec::new(),
        obligations: vec![PolicyObligation::ProvenancePointerRequired],
        retention: RetentionAndShreddingPolicy {
            max_retention_days: None,
            kms_cmk_strategy: KmsCmkStrategy::SharedDomainCmk,
            on_termination: TerminationAction::ImmutableRegulatoryArchive { min_years: 7 },
            block_sse_c_via_scp: true,
        },
        pep_targets: vec![
            PepTarget::PorticoCedar,
            PepTarget::DxpCedar,
            PepTarget::DatabricksUnityCatalog,
            PepTarget::QdrantPayloads,
        ],
        legal_approved_by: Some("legal.counsel@meridian.example".to_owned()),
        content_sha256: String::new(),
    };
    p.content_sha256 = p.compute_fingerprint();
    p
}

/// Reference Morningstar Equity Research PDF policy (derived DBs & AI OBO prohibited).
#[must_use]
pub fn morningstar_research_template() -> RightsPolicyIr {
    let mut p = RightsPolicyIr {
        policy_id: "pol.morningstar.equity_research".to_owned(),
        version: "1.0.0".to_owned(),
        status: PolicyLifecycleStatus::Active,
        vendor_id: "vendor:morningstar".to_owned(),
        system_of_record: "sor:morningstar_direct".to_owned(),
        license_basis: LicenseBasis::CommercialContract {
            contract_ref: "MSA-2025-MSTAR / RESEARCH-PDF".to_owned(),
            product_sku: "MSTAR-EQ-RESEARCH-SEAT".to_owned(),
        },
        effective_from: "2025-01-01T00:00:00Z".to_owned(),
        effective_until: Some("2027-12-31T23:59:59Z".to_owned()),
        effective_from_unix: 1_735_689_600,
        effective_until_unix: Some(1_830_297_599),
        notice_lead_days: 60,
        supersedes_version: None,
        rights: UsageRightsMatrix {
            human_display_internal: GrantMode::SeatGated {
                entitlement_group: "entra-group:morningstar-seats".to_owned(),
            },
            internal_redistribution: GrantMode::Denied,
            external_redistribution: GrantMode::Denied,
            non_display_risk_and_quant: GrantMode::Denied,
            non_display_trading_algo: GrantMode::Denied,
            persistent_storage: GrantMode::AllowedInVpcOnly,
            derived_works: DerivedWorksPolicy::Prohibited,
            ai_rag_inference_human: GrantMode::AllowedInVpcOnly,
            ai_agent_obo_inference: GrantMode::Denied,
            ai_agent_autonomous_inference: GrantMode::Denied,
            ai_embedding_vectorization: GrantMode::AllowedInVpcOnly,
            ai_model_fine_tuning: GrantMode::Denied,
            ai_model_pretraining: GrantMode::Denied,
            external_llm_egress: GrantMode::Denied,
        },
        forbid_commingling_with: Vec::new(),
        obligations: vec![PolicyObligation::AttributionRequired {
            notice_template: "© Morningstar, Inc. All Rights Reserved.".to_owned(),
            surfaces: vec![
                AttributionSurface::DataCatalog,
                AttributionSurface::Marketplace,
                AttributionSurface::PortalUi,
                AttributionSurface::ExportedPdf,
                AttributionSurface::RagCitation,
            ],
        }],
        retention: RetentionAndShreddingPolicy {
            max_retention_days: Some(365),
            kms_cmk_strategy: KmsCmkStrategy::DedicatedPerContractEpoch,
            on_termination: TerminationAction::HardDeleteAndCryptoShred { deadline_days: 15 },
            block_sse_c_via_scp: true,
        },
        pep_targets: vec![
            PepTarget::PorticoCedar,
            PepTarget::DxpCedar,
            PepTarget::QdrantPayloads,
            PepTarget::AwsKmsLifecycle,
        ],
        legal_approved_by: Some("legal.counsel@meridian.example".to_owned()),
        content_sha256: String::new(),
    };
    p.content_sha256 = p.compute_fingerprint();
    p
}

/// Reference LSEG Tick Data policy (used to demonstrate commingling block vs. Bloomberg & 1-to-Many sunset).
#[must_use]
pub fn lseg_ticks_template() -> RightsPolicyIr {
    let mut p = RightsPolicyIr {
        policy_id: "pol.lseg.ticks.realtime".to_owned(),
        version: "1.0.0".to_owned(),
        status: PolicyLifecycleStatus::NonRenewalDeclared,
        vendor_id: "vendor:lseg_refinitiv".to_owned(),
        system_of_record: "sor:lseg_tick_history".to_owned(),
        license_basis: LicenseBasis::CommercialContract {
            contract_ref: "MSA-2023-LSEG / TICK-RT-ENT".to_owned(),
            product_sku: "LSEG-RTH-EQ-RT-GLOBAL".to_owned(),
        },
        effective_from: "2024-04-01T00:00:00Z".to_owned(),
        effective_until: Some("2027-03-31T23:59:59Z".to_owned()),
        effective_from_unix: 1_711_929_600,
        effective_until_unix: Some(1_806_537_599),
        notice_lead_days: 180,
        supersedes_version: None,
        rights: UsageRightsMatrix {
            human_display_internal: GrantMode::Allowed,
            internal_redistribution: GrantMode::AllowedWithConditions {
                condition: "internal_only".to_owned(),
            },
            external_redistribution: GrantMode::Denied,
            non_display_risk_and_quant: GrantMode::Allowed,
            non_display_trading_algo: GrantMode::Allowed,
            persistent_storage: GrantMode::AllowedInVpcOnly,
            derived_works: DerivedWorksPolicy::AllowedIfNonReversible {
                requires_legal_attestation: true,
            },
            ai_rag_inference_human: GrantMode::AllowedInVpcOnly,
            ai_agent_obo_inference: GrantMode::Denied,
            ai_agent_autonomous_inference: GrantMode::Denied,
            ai_embedding_vectorization: GrantMode::Denied,
            ai_model_fine_tuning: GrantMode::Denied,
            ai_model_pretraining: GrantMode::Denied,
            external_llm_egress: GrantMode::Denied,
        },
        forbid_commingling_with: vec!["vendor:bloomberg".to_owned()],
        obligations: vec![PolicyObligation::AttributionRequired {
            notice_template: "Source: LSEG / Refinitiv Market Data".to_owned(),
            surfaces: vec![AttributionSurface::DataCatalog, AttributionSurface::PortalUi],
        }],
        retention: RetentionAndShreddingPolicy {
            max_retention_days: Some(1095),
            kms_cmk_strategy: KmsCmkStrategy::DedicatedPerContractEpoch,
            on_termination: TerminationAction::CryptoShredAndCertify { deadline_days: 30 },
            block_sse_c_via_scp: true,
        },
        pep_targets: vec![
            PepTarget::PorticoCedar,
            PepTarget::DxpCedar,
            PepTarget::DatabricksUnityCatalog,
            PepTarget::AwsKmsLifecycle,
        ],
        legal_approved_by: Some("legal.counsel@meridian.example".to_owned()),
        content_sha256: String::new(),
    };
    p.content_sha256 = p.compute_fingerprint();
    p
}
