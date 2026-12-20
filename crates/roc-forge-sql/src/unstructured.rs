//! Declarative Unstructured Data Ingestion (`Unstructured.*`), Multi-Account AWS Security
//! Domains (`UntrustedDmz` CDR Detonation -> `PrivateCore`), 8 Internal & External Source Specs,
//! Metered X PPU `BudgetGuard`, and W3C DCAT 3.0 / ODPS 2-Tier Product-and-Distribution Models.
//!
//! 100% pure Rust (`#![forbid(unsafe_code)]`, `wasm32`-clean).

use serde::{Deserialize, Serialize};

use crate::connector::{ExternalRateProfile, validate_secret_ref};
use crate::rights::{CommercialEconomics, PolicyLifecycleStatus};
use crate::types::SqlError;

// ---------------------------------------------------------------------------
// 1. Security Domain & CDR Detonation Profile
// ---------------------------------------------------------------------------

/// Content Disarm & Reconstruction (CDR) / Detonation sanitization profile in the DMZ account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetonationProfile {
    /// Strict CDR: strip PDF JS/macros/XXE/HTML hidden text + AV/YARA + prompt-injection pre-screen.
    StrictCdrAndPromptScreen,
    /// Specialized for public SEC HTML / Inline XBRL filings (strip active scripts, preserve iXBRL tags).
    StrictCdrHtmlAndIxbrl,
    /// Internal trusted perimeter — runs pure-Rust forensics without DMZ account hop.
    InternalForensicsOnly,
}

/// Execution security boundary enforcing strict public-DMZ vs. private-core AWS account separation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "domain", rename_all = "snake_case")]
pub enum SecurityDomain {
    /// Public-facing untrusted AWS account (`dxp-dmz-untrusted`) with isolated CDR detonation and
    /// asymmetric KMS attestation signing to a staging S3 handoff bucket.
    UntrustedDmz {
        detonation_profile: DetonationProfile,
        handoff_s3_uri: String,
        attestation_kms_key_ref: String,
    },
    /// Private core AWS account (`dxp-core-private`, no public ingress); pulls attested DMZ objects
    /// via PrivateLink/VPC endpoints and runs internal/licensed connectors directly.
    PrivateCore,
}

// ---------------------------------------------------------------------------
// 2. All 8 Internal & External Unstructured Source Kinds
// ---------------------------------------------------------------------------

/// Supported internal repository and external open/content/social unstructured data sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnstructuredSourceKind {
    // Internal Repositories (PrivateCore)
    S3ObjectStore,
    ConfluenceCloud,
    GitHubPages,
    SharePointOnline,
    // External Open, Content & Social Sources (UntrustedDmz -> CDR -> PrivateCore)
    Substack,
    SecEdgarOpenGov,
    NewsContent,
    XSentiment,
}

impl UnstructuredSourceKind {
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "s3" | "s3_object_store" | "object_store" => Ok(Self::S3ObjectStore),
            "confluence" | "confluence_cloud" => Ok(Self::ConfluenceCloud),
            "github_pages" | "gh_pages" => Ok(Self::GitHubPages),
            "sharepoint" | "sharepoint_online" => Ok(Self::SharePointOnline),
            "substack" => Ok(Self::Substack),
            "sec_edgar" | "sec_edgar_open_gov" | "edgar" => Ok(Self::SecEdgarOpenGov),
            "news" | "news_content" | "gdelt" => Ok(Self::NewsContent),
            "x" | "x_sentiment" | "twitter" => Ok(Self::XSentiment),
            other => Err(SqlError::InvalidSpec(format!(
                "unknown unstructured source `{other}`; expected s3|confluence|github_pages|sharepoint|substack|sec_edgar|news|x_sentiment"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::S3ObjectStore => "s3_object_store",
            Self::ConfluenceCloud => "confluence_cloud",
            Self::GitHubPages => "github_pages",
            Self::SharePointOnline => "sharepoint_online",
            Self::Substack => "substack",
            Self::SecEdgarOpenGov => "sec_edgar_open_gov",
            Self::NewsContent => "news_content",
            Self::XSentiment => "x_sentiment",
        }
    }

    #[must_use]
    pub const fn requires_untrusted_dmz(self) -> bool {
        matches!(self, Self::Substack | Self::NewsContent | Self::XSentiment)
    }
}

/// Hard spend & rate ceiling protecting metered pay-per-use APIs (notably X API v2 ~$0.005/post).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetGuard {
    pub max_daily_reads: u64,
    pub max_monthly_reads: u64,
    pub warn_pct: u8,
    pub hard_stop_pct: u8,
    pub estimated_unit_cost_usd: f64,
}

impl BudgetGuard {
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.max_daily_reads == 0 || self.max_monthly_reads == 0 {
            return Err(SqlError::InvalidSpec(
                "BudgetGuard caps must be > 0".to_owned(),
            ));
        }
        if self.warn_pct >= self.hard_stop_pct || self.hard_stop_pct > 100 {
            return Err(SqlError::InvalidSpec(
                "BudgetGuard requires `warn_pct < hard_stop_pct <= 100`".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Boundary-gated hierarchical chunking configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkingPolicy {
    pub child_tokens: u32,
    pub parent_tokens: u32,
    pub preserve_tables: bool,
    pub prepend_context_header: bool,
    pub hybrid_sparse_bm25: bool,
}

impl Default for ChunkingPolicy {
    fn default() -> Self {
        Self {
            child_tokens: 320,
            parent_tokens: 1400,
            preserve_tables: true,
            prepend_context_header: true,
            hybrid_sparse_bm25: true,
        }
    }
}

/// Canonical ingestion specification for an unstructured `Source Aligned` asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnstructuredIngestSpec {
    pub source_id: String,
    pub source_kind: UnstructuredSourceKind,
    pub provider_id: String,
    pub system_of_record: String,
    pub rights_policy_id: String,
    /// Must include `"Source Aligned"` for all raw/Bronze external & internal source registrations.
    pub catalog_tags: Vec<String>,
    pub security_domain: SecurityDomain,
    pub endpoint_or_uri: String,
    pub credential_ref: Option<String>,
    /// Required RFC User-Agent for SEC EDGAR (`OrgName Contact@domain`).
    pub user_agent: Option<String>,
    pub bronze_cas_uri: String,
    pub rate_profile: ExternalRateProfile,
    pub budget_guard: Option<BudgetGuard>,
    #[serde(default)]
    pub enforce_robots_and_tdm_rep: bool,
    #[serde(default)]
    pub acl_fast_path: bool,
    pub compliance_deletion_cron: Option<String>,
    #[serde(default)]
    pub chunking: ChunkingPolicy,
}

impl UnstructuredIngestSpec {
    /// Fail-closed validation of security-domain isolation, zero-secret refs, SEC headers, and
    /// mandatory `Source Aligned` catalog tagging.
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.source_id.trim().is_empty()
            || self.provider_id.trim().is_empty()
            || self.system_of_record.trim().is_empty()
            || self.rights_policy_id.trim().is_empty()
        {
            return Err(SqlError::InvalidSpec(
                "`source_id`, `provider_id`, `system_of_record`, and `rights_policy_id` are required"
                    .to_owned(),
            ));
        }
        if !self
            .catalog_tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("Source Aligned"))
        {
            return Err(SqlError::InvalidSpec(format!(
                "unstructured source `{}` must carry the mandatory `Source Aligned` catalog tag",
                self.source_id
            )));
        }
        if let Some(ref cred) = self.credential_ref {
            validate_secret_ref("credential_ref", cred)?;
        }
        if self.source_kind.requires_untrusted_dmz()
            && matches!(self.security_domain, SecurityDomain::PrivateCore)
        {
            return Err(SqlError::InvalidSpec(format!(
                "untrusted internet source `{}` ({}) MUST deploy in `SecurityDomain::UntrustedDmz` with CDR detonation, never directly in `PrivateCore`",
                self.source_id,
                self.source_kind.as_str()
            )));
        }
        if let SecurityDomain::UntrustedDmz {
            handoff_s3_uri,
            attestation_kms_key_ref,
            ..
        } = &self.security_domain
            && (handoff_s3_uri.trim().is_empty() || attestation_kms_key_ref.trim().is_empty())
        {
            return Err(SqlError::InvalidSpec(
                "UntrustedDmz requires both `handoff_s3_uri` and `attestation_kms_key_ref`"
                    .to_owned(),
            ));
        }
        if self.source_kind == UnstructuredSourceKind::SecEdgarOpenGov {
            let ua = self.user_agent.as_deref().unwrap_or("");
            if !ua.contains('@') || ua.split_whitespace().count() < 2 {
                return Err(SqlError::InvalidSpec(
                    "SEC EDGAR requires RFC User-Agent `CompanyName AdminContact@domain.com`"
                        .to_owned(),
                ));
            }
            if self.rate_profile.max_rps > 10.0 {
                return Err(SqlError::InvalidSpec(
                    "SEC EDGAR `max_rps` must be <= 10.0 (recommended <= 8.0) to comply with SEC WAF limits"
                        .to_owned(),
                ));
            }
        }
        if self.source_kind == UnstructuredSourceKind::XSentiment {
            let Some(ref bg) = self.budget_guard else {
                return Err(SqlError::InvalidSpec(
                    "X (Twitter) API v2 ingestion requires a `BudgetGuard` to prevent runaway PPU spend"
                        .to_owned(),
                ));
            };
            bg.validate()?;
            if self.compliance_deletion_cron.as_deref().unwrap_or("").is_empty() {
                return Err(SqlError::InvalidSpec(
                    "X (Twitter) ingestion requires `compliance_deletion_cron` for deletion compliance"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 3. W3C DCAT 3.0 + ODPS/ODCS 2-Tier Logical Product -> Distribution Model
// ---------------------------------------------------------------------------

/// Physical delivery transport for a Distribution / `OutputPort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryChannel {
    RealtimeStream,
    DelayedStream,
    BatchFile,
    RestApi,
    VectorIndex,
}

/// Latency tier for side-by-side `FinOps` & engineering comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyTier {
    SubSecond,
    Delayed15To20Min,
    Intraday,
    DailyEod,
    Periodic,
}

/// Independently addressable governed Distribution (ODPS `OutputPort` + 1:1 ODCS contract + SKU).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistributionSpec {
    pub distribution_urn: String,
    pub display_name: String,
    pub channel: DeliveryChannel,
    pub latency_tier: LatencyTier,
    pub product_sku: String,
    pub odcs_contract_id: String,
    pub rights_policy_id: String,
    pub status: PolicyLifecycleStatus,
    pub is_recommended_default: bool,
    pub economics: CommercialEconomics,
    pub physical_target: String,
}

/// Logical Data Product (`ODPS v1.1`, 1 primary catalog card) grouping N governed Distributions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogProductSpec {
    pub product_urn: String,
    pub display_name: String,
    pub vendor_id: String,
    pub system_of_record: String,
    pub domain: String,
    pub catalog_tags: Vec<String>,
    pub distributions: Vec<DistributionSpec>,
}

impl CatalogProductSpec {
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.product_urn.trim().is_empty() || self.distributions.is_empty() {
            return Err(SqlError::InvalidSpec(
                "CatalogProductSpec requires a non-empty `product_urn` and at least one Distribution"
                    .to_owned(),
            ));
        }
        let mut seen_urns = std::collections::BTreeSet::new();
        for d in &self.distributions {
            if !seen_urns.insert(d.distribution_urn.as_str()) {
                return Err(SqlError::InvalidSpec(format!(
                    "duplicate distribution URN `{}` inside product `{}`",
                    d.distribution_urn, self.product_urn
                )));
            }
        }
        Ok(())
    }
}
