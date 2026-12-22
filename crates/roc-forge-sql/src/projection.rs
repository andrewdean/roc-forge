//! Declarative Parquet Materialized View / Projection ADTs for `roc-forge-sql`.
//!
//! Enables Pure-Roc `Model.*` + `Projection.*` + `Asset.*` + `Trigger.*` + `Flow.*` specs that
//! materialize offloaded, indexed Zstd Parquet projections (with rolling-window coverage,
//! Bloom filters, Page Indexes, sidecar point-lookup SSTs, jittered smart-hedged racing,
//! opt-in read-through caching, and Cedar->Databricks UC parity provenance).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::types::{Ident, SqlError};

/// Validated projection identifier (`[a-zA-Z_][a-zA-Z0-9_-]*`, max 96 chars).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProjectionId(String);

impl ProjectionId {
    /// Parses and validates a [`ProjectionId`].
    pub fn parse(raw: impl Into<String>) -> Result<Self, SqlError> {
        let s = raw.into();
        let mut bytes = s.bytes();
        let Some(first) = bytes.next() else {
            return Err(SqlError::InvalidSpec("projection id cannot be empty".to_owned()));
        };
        if !(first.is_ascii_alphabetic() || first == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || s.len() > 96
        {
            return Err(SqlError::InvalidSpec(format!(
                "invalid projection id `{s}`: expected `[a-zA-Z_][a-zA-Z0-9_-]*` (<= 96 chars)"
            )));
        }
        Ok(Self(s))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ProjectionId {
    type Error = SqlError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<ProjectionId> for String {
    fn from(value: ProjectionId) -> Self {
        value.0
    }
}

impl fmt::Display for ProjectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Completeness semantics for a rolling-window projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowCompleteness {
    /// Closed trading/calendar days plus intraday watermark updates.
    #[default]
    ClosedDaysPlusIntradayWatermark,
    /// Strictly closed days only (intraday queries fall back to origin).
    ClosedDaysOnly,
    /// Full rolling horizon continuously refreshed up to latest source watermark.
    ContinuousWatermark,
}

/// Rolling temporal window covered by a materialized projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollingWindowSpec {
    pub time_column: Ident,
    pub lookback_days: u32,
    #[serde(default = "default_max_staleness_secs")]
    pub max_staleness_secs: u64,
    #[serde(default)]
    pub completeness: WindowCompleteness,
}

const fn default_max_staleness_secs() -> u64 {
    300
}

/// Declarative subset coverage contract proven by the Flight query planner.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CoverageSpec {
    /// Canonical origin table names (`catalog.schema.table`) substituted by this projection.
    pub origin_tables: Vec<String>,
    /// Columns projected into the Parquet schema (empty = infer from compiled SQL).
    #[serde(default)]
    pub projected_columns: Vec<Ident>,
    /// Optional rolling time window materialized in Parquet.
    #[serde(default)]
    pub rolling_window: Option<RollingWindowSpec>,
    /// Conjunctive static SQL predicates proven true for every row in the projection.
    #[serde(default)]
    pub static_predicates: Vec<String>,
}

/// Per-column Parquet Split-Block Bloom Filter directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloomFilterColumnSpec {
    pub column: Ident,
    /// False positive probability in basis points (`100` = 1.0% FPP, valid `1..=5000`).
    #[serde(default = "default_bloom_fpp_bps")]
    pub fpp_bps: u16,
    /// Expected number of distinct values per row group / partition.
    #[serde(default = "default_bloom_ndv")]
    pub ndv: u64,
}

const fn default_bloom_fpp_bps() -> u16 {
    100
}

const fn default_bloom_ndv() -> u64 {
    65_536
}

impl BloomFilterColumnSpec {
    /// Returns the FPP as `f64` (`0.0001..=0.5`).
    #[must_use]
    pub fn fpp(&self) -> f64 {
        f64::from(self.fpp_bps.clamp(1, 5_000)) / 10_000.0
    }
}

/// Physical row ordering strategy inside materialized Parquet partitions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClusteringStrategy {
    /// Standard lexicographic `ORDER BY sort_keys`.
    #[default]
    Lexicographic,
    /// Multi-dimensional Hilbert space-filling curve over the listed columns.
    Hilbert { columns: Vec<Ident> },
}

/// Optional sidecar point-lookup index generated alongside Parquet partitions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SidecarIndexSpec {
    /// Rely purely on Parquet Zone Maps, Page Index, and Bloom Filters.
    #[default]
    None,
    /// Immutable sorted sidecar SST (`key_hash -> (file_id, row_group_idx)`) stored in S3/NVMe.
    MmapSidecarSst { key_columns: Vec<Ident> },
}

/// Physical Parquet layout & indexing specification tuned for point lookups and small ranges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParquetLayoutSpec {
    #[serde(default)]
    pub sort_keys: Vec<Ident>,
    #[serde(default)]
    pub clustering: ClusteringStrategy,
    /// Target rows per Parquet row group (default `32_768` for fast point/range skipping).
    #[serde(default = "default_projection_row_group_rows")]
    pub row_group_rows: u32,
    /// Emit Parquet `ColumnIndex` + `OffsetIndex` Page Indexes (default `true`).
    #[serde(default = "default_true")]
    pub page_index: bool,
    /// High-cardinality columns receiving Split-Block Bloom Filters.
    #[serde(default)]
    pub bloom_filters: Vec<BloomFilterColumnSpec>,
    /// Optional immutable sidecar point-lookup index.
    #[serde(default)]
    pub sidecar_point_index: SidecarIndexSpec,
}

const fn default_projection_row_group_rows() -> u32 {
    32_768
}

const fn default_true() -> bool {
    true
}

impl Default for ParquetLayoutSpec {
    fn default() -> Self {
        Self {
            sort_keys: Vec::new(),
            clustering: ClusteringStrategy::Lexicographic,
            row_group_rows: default_projection_row_group_rows(),
            page_index: true,
            bloom_filters: Vec::new(),
            sidecar_point_index: SidecarIndexSpec::None,
        }
    }
}

/// Smart hedge delay strategy for [`AccelerationPolicy::RaceBoth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HedgeDelay {
    /// Pure simultaneous race (`0`) or fixed delay in milliseconds.
    FixedMs { delay_ms: u64 },
    /// Per-query randomized jitter across `[min_ms, max_ms]` (default `25..=75 ms`, center `50 ms`).
    JitteredRange { min_ms: u64, max_ms: u64 },
    /// Auto-tuned jittered delay centered around rolling `cache_p90_ttfr_ms` clamped to `[min_ms, max_ms]`.
    AdaptiveP90 { min_ms: u64, max_ms: u64 },
}

impl Default for HedgeDelay {
    fn default() -> Self {
        Self::JitteredRange {
            min_ms: 25,
            max_ms: 75,
        }
    }
}

/// Criterion deciding which branch wins a [`AccelerationPolicy::RaceBoth`] execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaceWinnerCriterion {
    /// First branch returning valid Arrow Schema + first non-empty batch (ideal for streaming Flight).
    #[default]
    FirstBatchReady,
    /// First branch completing the entire bounded result set.
    FullCompletion,
}

/// Declarative cache-vs-origin routing policy per projection (overridable per query / Live Ops).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AccelerationPolicy {
    /// Serve exclusively from Parquet projection (fail if uncovered or stale beyond tolerance).
    CacheOnly {
        #[serde(default)]
        allow_stale_fallback: bool,
    },
    /// Bypass local projections completely and execute directly on Origin.
    OriginOnly,
    /// Prefer local Parquet projection; transparently fall back to Origin on miss or error.
    PreferCache,
    /// Asynchronously race Parquet projection and Origin, canceling the losing branch.
    RaceBoth {
        #[serde(default)]
        hedge_delay: HedgeDelay,
        #[serde(default = "default_true")]
        cancel_loser: bool,
        #[serde(default)]
        winner_criterion: RaceWinnerCriterion,
    },
    /// Dynamically chooses between `PreferCache`, `OriginOnly`, and `RaceBoth` from Valkey HDR percentiles.
    Adaptive {
        #[serde(default = "default_adaptive_min_samples")]
        min_samples: u32,
        #[serde(default = "default_true")]
        target_hedge_percentile_p95: bool,
    },
}

const fn default_adaptive_min_samples() -> u32 {
    20
}

impl Default for AccelerationPolicy {
    fn default() -> Self {
        Self::RaceBoth {
            hedge_delay: HedgeDelay::default(),
            cancel_loser: true,
            winner_criterion: RaceWinnerCriterion::FirstBatchReady,
        }
    }
}

/// Security & Cedar-to-Unity-Catalog parity contract for a materialized projection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProjectionSecuritySpec {
    /// Shared Parquet projection permitted ONLY when origin UC table is verified in-sync with
    /// our Cedar-generated UC RBAC/ABAC policies (`UcParityState::CedarGeneratedVerified`) and
    /// all Cedar RLS columns are materialized for `DataFusion` filter injection.
    CedarEnforcedShared {
        #[serde(default)]
        rls_columns: Vec<Ident>,
        #[serde(default)]
        cls_masked_columns: Vec<Ident>,
        #[serde(default = "default_true")]
        require_verified_sync: bool,
    },
    /// Projection materialized per entitlement/policy group using that group's UC identity.
    PolicyGroupScoped { entitlement_hash: String },
    /// Strictly isolated per caller principal + workspace + RLS/CLS hash (never shared across users).
    #[default]
    PerPrincipalIsolated,
}

/// Opt-in demand-driven read-through Parquet spill configuration (Decision 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadThroughSpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_read_through_min_hits")]
    pub admission_min_hits: u32,
    #[serde(default = "default_read_through_max_bytes")]
    pub max_bytes: u64,
    #[serde(default = "default_read_through_ttl_secs")]
    pub ttl_secs: u64,
}

const fn default_read_through_min_hits() -> u32 {
    2
}

const fn default_read_through_max_bytes() -> u64 {
    256 * 1024 * 1024
}

const fn default_read_through_ttl_secs() -> u64 {
    3_600
}

impl Default for ReadThroughSpec {
    fn default() -> Self {
        Self {
            enabled: false,
            admission_min_hits: default_read_through_min_hits(),
            max_bytes: default_read_through_max_bytes(),
            ttl_secs: default_read_through_ttl_secs(),
        }
    }
}

/// Complete declarative Parquet Materialized View / Projection specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParquetProjectionSpec {
    pub projection_id: ProjectionId,
    /// Logical target namespace (e.g., `dxp_projections.trades_rolling_1y`).
    pub target_namespace: String,
    pub coverage: CoverageSpec,
    #[serde(default)]
    pub physical_layout: ParquetLayoutSpec,
    #[serde(default)]
    pub acceleration: AccelerationPolicy,
    #[serde(default)]
    pub security: ProjectionSecuritySpec,
    #[serde(default)]
    pub read_through: ReadThroughSpec,
    /// Opt-in hybrid `Parquet UNION ALL Origin` split/stitch for partial window overlap (default `false`).
    #[serde(default)]
    pub allow_split_stitch: bool,
}

impl ParquetProjectionSpec {
    /// Validates structural invariants before registration or materialization.
    pub fn validate(&self) -> Result<(), SqlError> {
        if self.target_namespace.trim().is_empty() {
            return Err(SqlError::InvalidSpec(
                "projection target_namespace cannot be empty".to_owned(),
            ));
        }
        if self.coverage.origin_tables.is_empty() {
            return Err(SqlError::InvalidSpec(format!(
                "projection `{}` must declare at least one origin_table",
                self.projection_id
            )));
        }
        if let Some(w) = &self.coverage.rolling_window
            && w.lookback_days == 0
        {
            return Err(SqlError::InvalidSpec(format!(
                "projection `{}` rolling_window.lookback_days must be >= 1",
                self.projection_id
            )));
        }
        if self.physical_layout.row_group_rows < 1_024
            || self.physical_layout.row_group_rows > 1_048_576
        {
            return Err(SqlError::InvalidSpec(format!(
                "projection `{}` row_group_rows must be within 1024..=1048576",
                self.projection_id
            )));
        }
        for bf in &self.physical_layout.bloom_filters {
            if bf.fpp_bps == 0 || bf.fpp_bps > 5_000 {
                return Err(SqlError::InvalidSpec(format!(
                    "projection `{}` bloom filter `{}` fpp_bps must be in 1..=5000",
                    self.projection_id, bf.column
                )));
            }
        }
        if let AccelerationPolicy::RaceBoth {
            hedge_delay:
                HedgeDelay::JitteredRange { min_ms, max_ms }
                | HedgeDelay::AdaptiveP90 { min_ms, max_ms },
            ..
        } = self.acceleration
            && min_ms > max_ms
        {
            return Err(SqlError::InvalidSpec(format!(
                "projection `{}` hedge_delay min_ms ({min_ms}) > max_ms ({max_ms})",
                self.projection_id
            )));
        }
        Ok(())
    }
}
