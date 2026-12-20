//! Declarative External Enterprise Systems Connectors (`Connect.*`), Lossless Bronze Git
//! Capture, Operational Twin Governance Policies, and Automated ODCS/ODPS Contract
//! Verification & Two-Stage (`DataProductCreator` -> `DataSteward`) Synthesis ADTs.
//!
//! 100% pure Rust (`#![forbid(unsafe_code)]`, `wasm32`-clean).

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::types::SqlError;

// ---------------------------------------------------------------------------
// 1. External Provider, Sync Modes, Watermarks & Zero-Secret Credential Refs
// ---------------------------------------------------------------------------

/// Supported external enterprise system providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalProvider {
    ServiceNow,
    JiraCloud,
    GitHub,
    Astronomer,
}

impl ExternalProvider {
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "servicenow" | "sn" | "snow" => Ok(Self::ServiceNow),
            "jira" | "jira_cloud" | "jiracloud" => Ok(Self::JiraCloud),
            "github" | "gh" | "ghes" => Ok(Self::GitHub),
            "astronomer" | "astro" | "airflow" => Ok(Self::Astronomer),
            other => Err(SqlError::InvalidSpec(format!(
                "unknown external provider `{other}`; expected servicenow|jira_cloud|github|astronomer"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ServiceNow => "servicenow",
            Self::JiraCloud => "jira_cloud",
            Self::GitHub => "github",
            Self::Astronomer => "astronomer",
        }
    }
}

/// Validates that a credential reference uses an approved secret-manager URI scheme
/// (`vault://`, `aws-sm://`, `gcp-sm://`, `k8s-secret://`, `env://`, `env:`, or `mock://` for local dev).
pub fn validate_secret_ref(field: &str, raw: &str) -> Result<(), SqlError> {
    let trimmed = raw.trim();
    let valid = trimmed.starts_with("vault://")
        || trimmed.starts_with("aws-sm://")
        || trimmed.starts_with("gcp-sm://")
        || trimmed.starts_with("k8s-secret://")
        || trimmed.starts_with("env://")
        || trimmed.starts_with("env:")
        || trimmed.starts_with("mock://");
    if !valid {
        return Err(SqlError::InvalidSpec(format!(
            "`{field}` must use a secret reference scheme (`vault://`, `aws-sm://`, `gcp-sm://`, `k8s-secret://`, `env://`, or `mock://`); plaintext credentials are forbidden"
        )));
    }
    Ok(())
}

/// Ingestion synchronization cadence / transport mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SyncMode {
    /// Hybrid (Recommended): near-realtime webhook/push + periodic watermarked micro-batch reconciliation.
    HybridWebhookAndMicrobatch {
        reconcile_cron: String,
        webhook_source_id: String,
    },
    /// Watermarked micro-batch polling only (e.g. CMDB nightly or Airflow metadata reconciliation).
    MicrobatchOnly { schedule_cron: String },
    /// Push-only event stream (e.g. `OpenLineage` HTTP push or `ServiceNow` Stream Connect Kafka).
    EventStreamOnly { stream_source_id: String },
}

/// Incremental watermarking strategy preventing re-fetching unchanged upstream records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum WatermarkStrategy {
    /// Indexed composite keyset pagination `(updated_col, tie_breaker_col)` — e.g. `ServiceNow` `(sys_updated_on, sys_id)`.
    CompositeKeyset {
        updated_col: String,
        tie_breaker_col: String,
        #[serde(default = "default_lookback_secs")]
        lookback_overlap_secs: u32,
        #[serde(default = "default_page_size")]
        page_size: u32,
    },
    /// Cursor-based enhanced search with lookback overlap — e.g. Jira Cloud `POST /rest/api/3/search/jql` (`nextPageToken`).
    JqlCursorToken {
        jql_filter: String,
        #[serde(default = "default_lookback_secs")]
        lookback_overlap_secs: u32,
        #[serde(default = "default_jira_page_size")]
        max_results: u32,
    },
    /// GraphQL `orderBy: UPDATED_AT DESC` stopping immediately at `watermark_ts - overlap`, plus token-epoch-aware REST `ETags`.
    GraphQlUpdatedAtStop {
        #[serde(default = "default_lookback_secs")]
        lookback_overlap_secs: u32,
        #[serde(default = "default_jira_page_size")]
        page_size: u32,
    },
    /// Lossless Git packfile delta (`git fetch --filter=blob:limit=...`) keyed on `default_branch.head_sha` + S3 `blob_sha` CAS.
    /// **Zero path pre-filtering in Bronze** so downstream Silver parsers never need to re-crawl GitHub!
    LosslessGitPackfile {
        /// Safety ceiling for gigantic binary blobs (default 10 MiB); oversized binaries are recorded as metadata pointers.
        #[serde(default = "default_max_blob_bytes")]
        max_blob_bytes: u64,
        #[serde(default = "default_true")]
        dedup_by_blob_sha: bool,
    },
    /// `OpenLineage` run/event deduplication + Airflow `updated_at_gte` incremental reconciliation.
    OpenLineageAndAirflowDelta {
        #[serde(default = "default_lookback_secs")]
        lookback_overlap_secs: u32,
    },
}

const fn default_lookback_secs() -> u32 {
    120
}
const fn default_page_size() -> u32 {
    500
}
const fn default_jira_page_size() -> u32 {
    100
}
const fn default_max_blob_bytes() -> u64 {
    10 * 1024 * 1024
}
const fn default_true() -> bool {
    true
}

/// Fail-closed webhook signature verification spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookVerifySpec {
    pub signature_header: String,
    pub delivery_id_header: String,
    pub hmac_secret_ref: String,
}

/// Rate-limit / throttling profile bound to `portico-compute::FlowThrottleController`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalRateProfile {
    pub max_rps: f64,
    pub burst_capacity: u32,
    pub max_in_flight: usize,
    pub min_spacing_ms: u64,
    #[serde(default)]
    pub latency_slo_ms: Option<u64>,
    #[serde(default = "default_true")]
    pub respect_retry_after: bool,
    #[serde(default)]
    pub peak_utc_start_hour: Option<u8>,
    #[serde(default)]
    pub peak_utc_end_hour: Option<u8>,
    #[serde(default)]
    pub peak_multiplier: Option<f64>,
}

impl ExternalRateProfile {
    /// Recommended safe production defaults per external provider.
    #[must_use]
    pub const fn recommended_for(provider: ExternalProvider) -> Self {
        match provider {
            ExternalProvider::ServiceNow => Self {
                max_rps: 4.0,
                burst_capacity: 5,
                max_in_flight: 3,
                min_spacing_ms: 100,
                latency_slo_ms: Some(1_200),
                respect_retry_after: true,
                peak_utc_start_hour: Some(13),
                peak_utc_end_hour: Some(22),
                peak_multiplier: Some(0.4),
            },
            ExternalProvider::JiraCloud => Self {
                max_rps: 8.0,
                burst_capacity: 10,
                max_in_flight: 4,
                min_spacing_ms: 80,
                latency_slo_ms: Some(1_500),
                respect_retry_after: true,
                peak_utc_start_hour: None,
                peak_utc_end_hour: None,
                peak_multiplier: None,
            },
            ExternalProvider::GitHub => Self {
                max_rps: 12.0,
                burst_capacity: 20,
                max_in_flight: 16,
                min_spacing_ms: 50,
                latency_slo_ms: Some(1_500),
                respect_retry_after: true,
                peak_utc_start_hour: None,
                peak_utc_end_hour: None,
                peak_multiplier: None,
            },
            ExternalProvider::Astronomer => Self {
                max_rps: 4.0,
                burst_capacity: 6,
                max_in_flight: 2,
                min_spacing_ms: 150,
                latency_slo_ms: Some(800),
                respect_retry_after: true,
                peak_utc_start_hour: None,
                peak_utc_end_hour: None,
                peak_multiplier: None,
            },
        }
    }
}

/// Governance policy for live bidirectional `ServiceNow` Operational Twin writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationalTwinPolicy {
    /// Always enforce Cedar OBO (On-Behalf-Of) authorization before mutating external state.
    #[serde(default = "default_true")]
    pub require_cedar_obo: bool,
    /// Allow automated P3/P4 incident creation & work-note appends from approved DQ/Orchestrator rules.
    #[serde(default = "default_true")]
    pub auto_allow_low_severity_writes: bool,
    /// Require Steward/SRE HITL approval before resolving/closing P1 or P2 incidents.
    #[serde(default = "default_true")]
    pub require_hitl_for_p1_p2_resolve: bool,
    /// Require HITL approval + CMDB IRE API (never raw Table API) for any CMDB write.
    #[serde(default = "default_true")]
    pub require_hitl_and_ire_for_cmdb_writes: bool,
    /// Enforce optimistic locking via `sys_mod_count` on every update.
    #[serde(default = "default_true")]
    pub enforce_sys_mod_count_optimistic_lock: bool,
    /// Suppress webhook bounce-back loops using `(u_dxp_tx_id, sys_mod_count)`.
    #[serde(default = "default_true")]
    pub suppress_webhook_echo_loops: bool,
}

impl Default for OperationalTwinPolicy {
    fn default() -> Self {
        Self {
            require_cedar_obo: true,
            auto_allow_low_severity_writes: true,
            require_hitl_for_p1_p2_resolve: true,
            require_hitl_and_ire_for_cmdb_writes: true,
            enforce_sys_mod_count_optimistic_lock: true,
            suppress_webhook_echo_loops: true,
        }
    }
}

/// Complete declarative external system connector specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorSpec {
    pub connector_id: String,
    pub provider: ExternalProvider,
    pub base_url: String,
    pub credential_ref: String,
    pub stream_name: String,
    pub sync_mode: SyncMode,
    pub watermark: WatermarkStrategy,
    pub rate_profile: ExternalRateProfile,
    pub bronze_s3_prefix: String,
    #[serde(default)]
    pub postgres_hot_table: Option<String>,
    #[serde(default)]
    pub webhook: Option<WebhookVerifySpec>,
    #[serde(default)]
    pub twin_policy: Option<OperationalTwinPolicy>,
    #[serde(default = "default_true")]
    pub redact_secrets_before_bronze: bool,
    #[serde(default)]
    pub owner: String,
}

impl ConnectorSpec {
    /// Statically validates a [`ConnectorSpec`] (zero plaintext secrets, positive rate limits,
    /// non-empty Bronze S3 prefix, fail-closed webhook secret refs).
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.connector_id.trim().is_empty() {
            return Err(SqlError::InvalidSpec(
                "connector_id cannot be empty".to_owned(),
            ));
        }
        if self.base_url.trim().is_empty() {
            return Err(SqlError::InvalidSpec(format!(
                "connector `{}` base_url cannot be empty",
                self.connector_id
            )));
        }
        validate_secret_ref("credential_ref", &self.credential_ref)?;
        if let Some(wh) = &self.webhook {
            validate_secret_ref("webhook.hmac_secret_ref", &wh.hmac_secret_ref)?;
        }
        if !self.rate_profile.max_rps.is_finite() || self.rate_profile.max_rps <= 0.0 {
            return Err(SqlError::InvalidSpec(format!(
                "connector `{}` rate_profile.max_rps must be > 0",
                self.connector_id
            )));
        }
        if self.rate_profile.max_in_flight == 0 {
            return Err(SqlError::InvalidSpec(format!(
                "connector `{}` rate_profile.max_in_flight must be >= 1",
                self.connector_id
            )));
        }
        if self.bronze_s3_prefix.trim().is_empty() {
            return Err(SqlError::InvalidSpec(format!(
                "connector `{}` bronze_s3_prefix cannot be empty",
                self.connector_id
            )));
        }
        Ok(())
    }

    /// Deterministic SHA-256 fingerprint of this connector spec for audit provenance.
    #[must_use]
    pub fn spec_sha256(&self) -> String {
        let s = serde_json::to_string(self).unwrap_or_default();
        sha256_hex(s.as_bytes())
    }
}

// ---------------------------------------------------------------------------
// 2. Contract Verification & Two-Stage (DataProductCreator -> DataSteward) ADTs
// ---------------------------------------------------------------------------

/// The 7 continuous automated ODCS v3.1 / ODPS v1.1 contract verification drift checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractDriftKind {
    /// Declared team/support differs from `ServiceNow` `sys_user_group`/`cmn_rota` or GitHub `CODEOWNERS`.
    OwnershipAndEscalationDrift,
    /// Producer Airflow DAG P95 completion exceeds declared ODCS `slaProperties` or DAG is paused.
    SlaRealityDrift,
    /// `OpenLineage` / GitHub SQL AST reads/writes physical tables absent from ODCS/ODPS lineage.
    UndocumentedLineageDrift,
    /// Open GitHub PR drops/renames/narrows a contracted column without a contract version bump.
    PreMergeBreakingSchemaChange,
    /// Data Product lacks a registered `ServiceNow` CMDB CI or has mismatched criticality tier.
    CmdbAlignmentDrift,
    /// Active P1/P2 `ServiceNow` incident on an upstream CI/DAG impacts downstream Data Products.
    ActiveIncidentBlastRadius,
    /// Production Astronomer DAG writes to a shared table with zero ODCS/ODPS contract!
    UncontractedShadowPipeline,
}

/// Two-stage governance routing stage for auto-generated contracts & remediation proposals.
/// Enforces approved Decision 5: drafts ALWAYS route to the **Data Product Creator** first
/// for authoring/refinement, and ONLY THEN to the **Data Steward** HITL gate for certification!
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractProposalStage {
    /// Stage 1: Assigned to the resolved Data Product Creator (`CODEOWNERS` / CMDB owner / DAG owner).
    DataProductCreatorReview,
    /// Stage 2: Submitted by the Data Product Creator to the Data Steward HITL certification gate.
    DataStewardCertification,
    /// Certified & published as `Active` (with optional GitHub PR merged).
    PublishedActive,
    /// Rejected or superseded.
    Rejected,
}

/// One deterministic contract verification finding produced by correlating Astronomer,
/// GitHub, `ServiceNow`, and Jira against DXP ODCS/ODPS contracts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractDriftFinding {
    pub finding_id: String,
    pub kind: ContractDriftKind,
    pub severity: String,
    pub dataset_urn: String,
    #[serde(default)]
    pub contract_id: Option<String>,
    #[serde(default)]
    pub producer_dag_id: Option<String>,
    #[serde(default)]
    pub github_repo: Option<String>,
    #[serde(default)]
    pub cmdb_ci_sys_id: Option<String>,
    #[serde(default)]
    pub active_incident_number: Option<String>,
    pub summary: String,
    pub recommended_action: String,
    /// Initial governance routing target (`DataProductCreatorReview` for auto-gen/authoring!).
    pub routed_stage: ContractProposalStage,
    #[serde(default)]
    pub assigned_creator: Option<String>,
}

/// Draft migration plan synthesizing a pure-Roc `Asset.define(...)` + `Deps.all_of(...)` spec
/// from a discovered Astronomer Airflow DAG + `OpenLineage` dataset edges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AirflowToPorticoMigrationPlan {
    pub dag_id: String,
    pub deployment_id: String,
    pub target_asset_id: String,
    pub upstream_dataset_urns: Vec<String>,
    pub output_dataset_urns: Vec<String>,
    pub generated_roc_source: String,
    pub routed_stage: ContractProposalStage,
    pub assigned_creator: Option<String>,
}
