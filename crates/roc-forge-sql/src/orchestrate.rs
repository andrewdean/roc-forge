//! Native Event-First Asset Orchestration, Partition-Aligned Join-Barriers, Per-Member
//! Progressive Eager Staging, Late-Data Watchdogs, Out-of-Band Optimistic DQ Compensation,
//! Continuous Streaming Specs, and Pure-Roc SQL Unit Testing Specs (`roc-forge-sql`).
//!
//! 100% pure Rust (`#![forbid(unsafe_code)]`, `wasm32`-clean). Compiles declarative Roc
//! `Asset.*`, `Partition.*`, `Trigger.*`, `Deps.*`, `Expect.*`, `LatePolicy.*`, `DqMode.*`,
//! `Stream.*`, and `Model.unit_test` specs into statically validated orchestration graphs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::maintenance::MaintenanceSpec;
use crate::model::{ModelDef, SqlCheckSpec};
use crate::types::{SqlError, SqlParam};

// ---------------------------------------------------------------------------
// 1. Canonical Partition Keys & Partition Alignment Mappings
// ---------------------------------------------------------------------------

/// Strongly-typed partition & correlation key ensuring multi-upstream join barriers align
/// exact business dates / windows rather than firing on mis-aligned events.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartitionKey {
    /// Unpartitioned global asset (e.g., current currency lookup or Type 1 desk dim).
    Global,
    /// Calendar date (`YYYY-MM-DD`).
    Date { date: String },
    /// Financial trading date bound to a named calendar (e.g., `"nyse-trading"`).
    TradingDate { calendar: String, date: String },
    /// Hourly UTC partition (`YYYY-MM-DDTHH:00:00Z`).
    Hour { hour_utc: String },
    /// Arbitrary half-open time window `[start_utc, end_utc)`.
    Window { start_utc: String, end_utc: String },
    /// Multi-dimensional partition (e.g., `[("region", "EMEA"), ("date", "2026-12-19")]`).
    Composite { dims: BTreeMap<String, String> },
}

impl PartitionKey {
    /// Canonical deterministic wire string used as the primary key in `partition_barriers`.
    #[must_use]
    pub fn canonical_key(&self) -> String {
        match self {
            Self::Global => "global".to_owned(),
            Self::Date { date } => format!("date:{date}"),
            Self::TradingDate { calendar, date } => format!("trading:{calendar}:{date}"),
            Self::Hour { hour_utc } => format!("hour:{hour_utc}"),
            Self::Window { start_utc, end_utc } => format!("window:{start_utc}..{end_utc}"),
            Self::Composite { dims } => {
                let pairs: Vec<String> = dims.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!("composite:{}", pairs.join(","))
            }
        }
    }
}

/// Partition scheme declared on an [`AssetSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartitionScheme {
    #[default]
    Global,
    Daily,
    TradingDaily { calendar: String },
    Hourly,
    Windowed { granularity: String },
    Composite { dim_names: Vec<String> },
}

/// Partition alignment mapping between an upstream dependency and a downstream asset.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartitionMapping {
    /// Exact same partition key (`T` -> `T`).
    #[default]
    Identity,
    /// Offset by N trading/calendar days (e.g. `T` depends on `T-1`).
    TradingDayOffset { offset_days: i32 },
    /// Daily downstream waits for `expected_count` sub-partitions (e.g. 24 hourly drops).
    SubPartitionQuorum {
        expected_count: usize,
        granularity: String,
    },
    /// Unpartitioned reference dimension refreshed within `max_age_secs`.
    LatestWithinSla { max_age_secs: u64 },
    /// Project out dimensions (e.g. regional `(region, date)` -> global `date`).
    CompositeProject { drop_dims: Vec<String> },
}

// ---------------------------------------------------------------------------
// 2. Per-Member Progressive Eager Staging & Algebraic Dependency Sets
// ---------------------------------------------------------------------------

/// How a downstream asset reacts when THIS specific member in a dependency set arrives
/// before the entire barrier is satisfied.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ArrivalProcessingMode {
    /// Wait until the enclosing barrier (`AllOf` / `AtLeast`) is completely satisfied.
    #[default]
    WaitForFullBarrier,
    /// Immediately notify the downstream asset as soon as this member arrives and execute a
    /// speculative staging flow/model into an isolated WAP branch (`wap_<partition>_<stage_alias>`).
    /// Consumers NEVER see staged data until the full barrier resolves and `finalize` publishes!
    EagerStageOnArrival {
        stage_flow_id: String,
        stage_alias: String,
    },
    /// Emit a lightweight `PartialArrivalNotification` to downstream hooks without blocking.
    NotifyOnArrival,
}

/// Group-level eager stage triggered once a named subset of members inside `AllOf` is ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EagerSubsetStage {
    pub required_sources: Vec<String>,
    pub stage_flow_id: String,
    #[serde(default = "default_subset_alias")]
    pub stage_alias: String,
}

fn default_subset_alias() -> String {
    "subset_stage".to_owned()
}

const fn default_true() -> bool {
    true
}

/// Composable boolean + cardinality dependency algebra evaluated per `PartitionKey`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DependencyExpr {
    /// Single upstream asset or external source readiness requirement.
    Ready {
        source_id: String,
        #[serde(default)]
        mapping: PartitionMapping,
        #[serde(default = "default_true")]
        require_dq_pass: bool,
        #[serde(default)]
        on_arrival: ArrivalProcessingMode,
    },
    /// Logical AND join-barrier: ALL children must be satisfied for the correlated partition.
    AllOf {
        deps: Vec<DependencyExpr>,
        #[serde(default)]
        eager_subsets: Vec<EagerSubsetStage>,
    },
    /// Logical OR trigger: fires when ANY child is satisfied.
    AnyOf {
        deps: Vec<DependencyExpr>,
        #[serde(default)]
        coalesce_window_secs: u64,
    },
    /// Quorum barrier: fires once at least `min_ready` of `deps` are satisfied.
    AtLeast {
        min_ready: usize,
        deps: Vec<DependencyExpr>,
    },
    /// Strict temporal ordering: `then` must arrive after `first`.
    Ordered {
        first: Box<DependencyExpr>,
        then: Box<DependencyExpr>,
    },
    /// Freshness-bounded unpartitioned reference dependency.
    FreshWithin { source_id: String, max_age_secs: u64 },
}

impl DependencyExpr {
    /// Collects all unique upstream `source_id`s referenced anywhere in this expression.
    pub fn collect_source_ids(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Ready { source_id, .. } | Self::FreshWithin { source_id, .. } => {
                out.insert(source_id.clone());
            }
            Self::AllOf { deps, .. }
            | Self::AnyOf { deps, .. }
            | Self::AtLeast { deps, .. } => {
                for d in deps {
                    d.collect_source_ids(out);
                }
            }
            Self::Ordered { first, then } => {
                first.collect_source_ids(out);
                then.collect_source_ids(out);
            }
        }
    }

    /// Returns the `ArrivalProcessingMode` for a given `source_id`, if declared via `Ready`.
    #[must_use]
    pub fn arrival_mode_for(&self, target_source: &str) -> Option<&ArrivalProcessingMode> {
        match self {
            Self::Ready {
                source_id,
                on_arrival,
                ..
            } if source_id == target_source => Some(on_arrival),
            Self::AllOf { deps, .. }
            | Self::AnyOf { deps, .. }
            | Self::AtLeast { deps, .. } => deps
                .iter()
                .find_map(|d| d.arrival_mode_for(target_source)),
            Self::Ordered { first, then } => first
                .arrival_mode_for(target_source)
                .or_else(|| then.arrival_mode_for(target_source)),
            _ => None,
        }
    }

    /// Evaluates whether this dependency expression is satisfied given the set of ready sources
    /// (mapping `source_id -> arrival_order_seq`).
    #[must_use]
    pub fn is_satisfied(&self, satisfied_seq: &BTreeMap<String, u64>) -> bool {
        match self {
            Self::Ready { source_id, .. } | Self::FreshWithin { source_id, .. } => {
                satisfied_seq.contains_key(source_id)
            }
            Self::AllOf { deps, .. } => deps.iter().all(|d| d.is_satisfied(satisfied_seq)),
            Self::AnyOf { deps, .. } => deps.iter().any(|d| d.is_satisfied(satisfied_seq)),
            Self::AtLeast { min_ready, deps } => {
                deps.iter().filter(|d| d.is_satisfied(satisfied_seq)).count() >= *min_ready
            }
            Self::Ordered { first, then } => {
                if !first.is_satisfied(satisfied_seq) || !then.is_satisfied(satisfied_seq) {
                    return false;
                }
                let mut f_ids = BTreeSet::new();
                first.collect_source_ids(&mut f_ids);
                let mut t_ids = BTreeSet::new();
                then.collect_source_ids(&mut t_ids);
                let max_first = f_ids
                    .iter()
                    .filter_map(|id| satisfied_seq.get(id))
                    .max()
                    .copied()
                    .unwrap_or(0);
                let min_then = t_ids
                    .iter()
                    .filter_map(|id| satisfied_seq.get(id))
                    .min()
                    .copied()
                    .unwrap_or(0);
                min_then >= max_first
            }
        }
    }

    /// Lists all `source_id`s that are still missing for this dependency expression.
    #[must_use]
    pub fn missing_sources(&self, satisfied_seq: &BTreeMap<String, u64>) -> Vec<String> {
        let mut all = BTreeSet::new();
        self.collect_source_ids(&mut all);
        all.into_iter()
            .filter(|id| !satisfied_seq.contains_key(id))
            .collect()
    }

    /// Collects all `EagerSubsetStage` definitions whose `required_sources` are all satisfied.
    #[must_use]
    pub fn ready_eager_subsets(
        &self,
        satisfied_seq: &BTreeMap<String, u64>,
    ) -> Vec<EagerSubsetStage> {
        let mut out = Vec::new();
        if let Self::AllOf {
            deps,
            eager_subsets,
        } = self
        {
            for sub in eager_subsets {
                if !sub.required_sources.is_empty()
                    && sub
                        .required_sources
                        .iter()
                        .all(|s| satisfied_seq.contains_key(s))
                {
                    out.push(sub.clone());
                }
            }
            for d in deps {
                out.extend(d.ready_eager_subsets(satisfied_seq));
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// 3. Triggers, Late-Data Watchdogs, Carry-Forward & Out-of-Band Optimistic DQ
// ---------------------------------------------------------------------------

/// Event or schedule trigger feeding an asset or external source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerSpec {
    FileArrival {
        uri_pattern: String,
        #[serde(default = "default_completion")]
        completion: String,
        #[serde(default)]
        quiet_period_secs: u64,
        #[serde(default)]
        min_bytes: u64,
    },
    TableCommit {
        table: String,
        #[serde(default)]
        catalog: String,
    },
    WapPublished {
        upstream_asset_id: String,
    },
    StreamWatermark {
        stream_id: String,
        #[serde(default)]
        cutoff_local: Option<String>,
    },
    Schedule {
        cron_expr: String,
        #[serde(default = "default_utc")]
        timezone: String,
        #[serde(default)]
        calendar: Option<String>,
    },
    Restatement {
        upstream_asset_id: String,
    },
    Webhook {
        source_id: String,
    },
}

fn default_completion() -> String {
    "success_marker_or_quiet".to_owned()
}
fn default_utc() -> String {
    "UTC".to_owned()
}

/// Strategy for reconciling a carried-forward reference partition once the real late partition arrives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum LateCarryForwardReconcile {
    /// Compute SCD2 key delta `ΔK` between carried-forward and newly arrived partition:
    /// zero-cost NOOP if no traded/referenced keys changed; targeted compensation if any did!
    DeltaDiffAndCompensate {
        join_key_cols: Vec<String>,
        #[serde(default = "default_true")]
        require_hitl_for_gold: bool,
    },
    AlwaysReprocess,
    NotifyOnly,
}

/// Automated remediation policy when expected data fails to arrive by `error_by_local`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "policy", rename_all = "snake_case")]
pub enum LateDataPolicy {
    /// Fail-closed default: open deduplicated SLA incident and keep barrier waiting.
    #[default]
    AlertAndWait,
    /// Probe storage/catalog with backoff before escalating.
    ProbeThenEscalate {
        max_probes: u32,
        interval_secs: u64,
    },
    /// Pause downstream barrier in `awaiting_hitl` for Data Steward disposition.
    EscalateToHitl { steward_role: String },
    /// Controlled degradation for slow-changing reference feeds (e.g. `dim_security`, `fx_rates`):
    /// use prior valid partition up to `max_lag_days`, then reconcile automatically on late arrival!
    CarryForwardPriorPartition {
        max_lag_days: u32,
        #[serde(default = "default_true")]
        emit_warning_incident: bool,
        reconcile_on_late_arrival: LateCarryForwardReconcile,
    },
    /// Launch a fallback recovery Flow (e.g. switch to secondary vendor feed).
    TriggerRecoveryFlow { flow_id: String },
}

/// Expected-Arrival Calendar SLA Contract powering our 5 automatic late/missing-data detectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpectedArrivalSpec {
    pub calendar: String,
    #[serde(default = "default_utc")]
    pub timezone: String,
    pub warn_by_local: String,
    pub error_by_local: String,
    #[serde(default)]
    pub min_row_count: Option<u64>,
    #[serde(default)]
    pub min_volume_ratio_of_median: Option<f64>,
    #[serde(default)]
    pub on_late: LateDataPolicy,
}

/// Mandatory reversal/compensation strategy when an Out-of-Band Optimistic DQ check fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum OobCompensationStrategy {
    RollbackSnapshotAndNotify,
    BitemporalRetractAndNotify,
    QuarantineAndTriggerReversalFlow { reversal_flow_id: String },
}

/// Controls whether DQ checks block publish (`InBandBlocking`) or run asynchronously with
/// mandatory reversal compensation (`OutOfBandOptimistic`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DqExecutionMode {
    /// Fail-closed default: DQ & RI checks must pass inside isolated WAP stage before publish.
    #[default]
    InBandBlocking,
    /// Opt-in timeliness accelerator for stable, low-subscriber datasets.
    OutOfBandOptimistic {
        max_allowed_subscribers: u32,
        compensation: OobCompensationStrategy,
    },
}

/// How a downstream asset responds when an already-published upstream partition is restated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestatementPolicy {
    #[default]
    AutoReRun,
    RequireHitlApproval,
    Ignore,
}

/// Kind of managed orchestrator asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    #[default]
    SqlModel,
    ExternalSource,
    FlowDag,
    StoredProcedure,
    StreamPipeline,
    MaintenanceJob,
}

/// Declarative orchestrated Asset combining model, partition scheme, triggers, two-phase
/// dependency sets, expected-arrival watchdogs, DQ execution mode, and lakehouse maintenance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetSpec {
    pub asset_id: String,
    #[serde(default)]
    pub kind: AssetKind,
    #[serde(default)]
    pub partition_scheme: PartitionScheme,
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    #[serde(default)]
    pub deps: Option<DependencyExpr>,
    #[serde(default)]
    pub expect: Option<ExpectedArrivalSpec>,
    #[serde(default)]
    pub dq_mode: DqExecutionMode,
    #[serde(default)]
    pub dq_checks: Vec<SqlCheckSpec>,
    #[serde(default)]
    pub on_upstream_restatement: RestatementPolicy,
    #[serde(default = "default_pool")]
    pub concurrency_pool: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default)]
    pub classification: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub wap_engine: Option<String>,
    #[serde(default)]
    pub maintenance: Option<MaintenanceSpec>,
    #[serde(default)]
    pub model: Option<ModelDef>,
}

fn default_pool() -> String {
    "default".to_owned()
}
const fn default_priority() -> i32 {
    100
}

// ---------------------------------------------------------------------------
// 4. Static Asset Graph Validator (Cycles, Missing Deps, OOB Subscriber Guard!)
// ---------------------------------------------------------------------------

/// Statically validated multi-asset orchestration graph ready for runtime deployment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidatedAssetGraph {
    pub name: String,
    pub graph_sha256: String,
    pub topo_order: Vec<String>,
    pub upstream_deps: BTreeMap<String, Vec<String>>,
    /// Direct downstream subscriber count per asset (used to enforce `max_allowed_subscribers`
    /// on `DqExecutionMode::OutOfBandOptimistic`!).
    pub subscriber_counts: BTreeMap<String, u32>,
    pub assets: BTreeMap<String, AssetSpec>,
}

/// Validates an asset collection: checks duplicate IDs, missing dependencies, dependency cycles,
/// AND enforces compile-time `OutOfBandOptimistic` blast-radius guardrails (forbids OOB DQ on
/// regulatory assets or assets exceeding `max_allowed_subscribers`)!
pub fn validate_asset_graph(
    name: impl Into<String>,
    assets_list: Vec<AssetSpec>,
) -> Result<ValidatedAssetGraph, SqlError> {
    let name = name.into();
    if assets_list.is_empty() {
        return Err(SqlError::InvalidSpec(format!(
            "asset graph `{name}` cannot be empty"
        )));
    }

    let mut assets: BTreeMap<String, AssetSpec> = BTreeMap::new();
    for a in assets_list {
        if assets.contains_key(&a.asset_id) {
            return Err(SqlError::DuplicateModel(a.asset_id));
        }
        assets.insert(a.asset_id.clone(), a);
    }

    let mut upstream_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut downstream_edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();

    for (id, asset) in &assets {
        let mut ups = BTreeSet::new();
        if let Some(dep_expr) = &asset.deps {
            dep_expr.collect_source_ids(&mut ups);
        }
        for u in &ups {
            if !assets.contains_key(u) {
                return Err(SqlError::UnknownModelRef(format!(
                    "asset `{id}` depends on unknown upstream asset/source `{u}`"
                )));
            }
            downstream_edges
                .entry(u.clone())
                .or_default()
                .push(id.clone());
        }
        indegree.insert(id.clone(), ups.len());
        upstream_deps.insert(id.clone(), ups.into_iter().collect());
    }

    // Compute subscriber counts & enforce OutOfBandOptimistic blast-radius guardrails!
    let mut subscriber_counts: BTreeMap<String, u32> = BTreeMap::new();
    for (id, asset) in &assets {
        let subs = u32::try_from(downstream_edges.get(id).map_or(0, Vec::len)).unwrap_or(u32::MAX);
        subscriber_counts.insert(id.clone(), subs);

        if let DqExecutionMode::OutOfBandOptimistic {
            max_allowed_subscribers,
            ..
        } = &asset.dq_mode
        {
            if asset.classification.eq_ignore_ascii_case("regulatory")
                || asset.classification.eq_ignore_ascii_case("restricted_pii")
            {
                return Err(SqlError::InvalidSpec(format!(
                    "asset `{id}` cannot use OutOfBandOptimistic DQ with classification `{}`",
                    asset.classification
                )));
            }
            if subs > *max_allowed_subscribers {
                return Err(SqlError::InvalidSpec(format!(
                    "asset `{id}` has {subs} downstream subscribers, exceeding OutOfBandOptimistic cap ({max_allowed_subscribers})"
                )));
            }
        }
    }

    // Kahn's topological sort for static cycle detection
    let mut queue: VecDeque<String> = indegree
        .iter()
        .filter(|&(_, &d)| d == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut topo_order = Vec::with_capacity(assets.len());
    while let Some(cur) = queue.pop_front() {
        topo_order.push(cur.clone());
        if let Some(children) = downstream_edges.get(&cur) {
            for c in children {
                if let Some(d) = indegree.get_mut(c) {
                    *d -= 1;
                    if *d == 0 {
                        queue.push_back(c.clone());
                    }
                }
            }
        }
    }
    if topo_order.len() != assets.len() {
        let remaining: Vec<String> = assets
            .keys()
            .filter(|k| !topo_order.contains(*k))
            .cloned()
            .collect();
        return Err(SqlError::CyclicModelGraph(remaining.join(", ")));
    }

    let hash_src = serde_json::to_string(&topo_order).unwrap_or_default();
    Ok(ValidatedAssetGraph {
        name,
        graph_sha256: sha256_hex(hash_src.as_bytes()),
        topo_order,
        upstream_deps,
        subscriber_counts,
        assets,
    })
}

// ---------------------------------------------------------------------------
// 5. Continuous Monoidal Streaming Spec (`Stream.*`) & SQL Unit Test Spec
// ---------------------------------------------------------------------------

/// Streaming window geometry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamWindowSpec {
    Tumbling { duration_secs: u64 },
    Sliding { duration_secs: u64, slide_secs: u64 },
    Session { gap_secs: u64 },
}

/// Declarative continuous streaming pipeline (`Stream.*`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamPipelineSpec {
    pub stream_id: String,
    pub source_topic: String,
    pub consumer_group: String,
    pub event_time_col: String,
    pub allowed_lateness_secs: u64,
    pub key_by: Vec<String>,
    pub window: StreamWindowSpec,
    pub checkpoint_interval_secs: u64,
    pub sink_target: String,
    pub emit_watermark_asset: String,
    #[serde(default)]
    pub late_event_sink: Option<String>,
}

/// Declarative Pure-Roc SQL Unit Test (`Model.unit_test`) executed live in `DataFusion` 56!
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUnitTestSpec {
    pub name: String,
    pub model: ModelDef,
    /// Inline mock fixtures mapping logical table ref (e.g. `"ref.bronze_trades"` or
    /// `"src.raw_trades"`) -> list of JSON row objects.
    pub given: BTreeMap<String, Vec<BTreeMap<String, JsonValue>>>,
    /// Optional parameter overrides (`param_name -> SqlParam`).
    #[serde(default)]
    pub params: BTreeMap<String, SqlParam>,
    /// Expected output rows (unordered match by default unless `ordered == true`).
    pub expect_rows: Vec<BTreeMap<String, JsonValue>>,
    #[serde(default)]
    pub ordered: bool,
    #[serde(default = "default_float_tol")]
    pub float_tolerance: f64,
    #[serde(default)]
    pub ignore_cols: Vec<String>,
    /// Optional fused `DqSql` checks that must pass (0 critical violations) on the output.
    #[serde(default)]
    pub expect_dq_checks: Vec<SqlCheckSpec>,
}

const fn default_float_tol() -> f64 {
    1e-6
}
