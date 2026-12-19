//! First-class Bitemporal ADTs, pushdown predicate compilers, 4-case interval splitting engine,
//! and time-travel / belief differencing SQL compilers.

use std::collections::BTreeMap;

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::types::{Ident, SqlDialect, SqlError, escape_sql_string, validate_iso_temporal};

/// Open-ended sentinel timestamp representing "currently valid / currently believed" (`[from, INFINITY)`).
pub const BITEMPORAL_INFINITY_TS: &str = "9999-12-31T00:00:00Z";

/// Valid-time (business-time) slice specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValidTimeSpec {
    /// Point-in-time: `valid_from <= t AND t < valid_to`.
    AsOf { timestamp: String },
    /// Interval overlap: `valid_from < hi AND valid_to > lo`.
    Between { lo: String, hi: String },
    /// No valid-time filter (full business-time history).
    AllValidHistory,
}

/// System-time (transaction / belief-time) slice specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SystemTimeSpec {
    /// Current belief: `system_to = '9999-12-31T00:00:00Z'`.
    LatestKnown,
    /// Point-in-time historical belief: `system_from <= t AND t < system_to`.
    AsKnownAt { timestamp: String },
    /// Audit window of beliefs recorded in `[lo, hi)`.
    RecordedBetween { lo: String, hi: String },
    /// Full 2D bitemporal audit plane.
    AllSystemHistory,
}

/// Complete bitemporal read slice across both orthogonal timelines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitemporalSlice {
    pub valid: ValidTimeSpec,
    pub system: SystemTimeSpec,
    #[serde(default)]
    pub include_retractions: bool,
}

impl BitemporalSlice {
    /// Safe default point-in-time slice: valid as of `valid_as_of`, latest known belief, excluding retractions.
    pub fn as_of_latest(valid_as_of: impl Into<String>) -> Result<Self, SqlError> {
        let ts = valid_as_of.into();
        validate_iso_temporal(&ts, "timestamp")?;
        Ok(Self {
            valid: ValidTimeSpec::AsOf { timestamp: ts },
            system: SystemTimeSpec::LatestKnown,
            include_retractions: false,
        })
    }

    /// Exact 2D bitemporal point-in-time slice (`valid_as_of` as known at `system_as_of`).
    pub fn point_in_time(
        valid_as_of: impl Into<String>,
        system_as_of: impl Into<String>,
    ) -> Result<Self, SqlError> {
        let vt = valid_as_of.into();
        let st = system_as_of.into();
        validate_iso_temporal(&vt, "timestamp")?;
        validate_iso_temporal(&st, "timestamp")?;
        Ok(Self {
            valid: ValidTimeSpec::AsOf { timestamp: vt },
            system: SystemTimeSpec::AsKnownAt { timestamp: st },
            include_retractions: false,
        })
    }
}

/// Write mode for bitemporal materializations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BitemporalWriteMode {
    /// Full 4-case interval splitting (exact overwrite, interior 3-way split, partial trim, late insert).
    #[default]
    RestateAndSplit,
    /// Retracts matching business keys over the incoming valid window (`is_deleted = true`).
    RetractByKey,
    /// Point-event valid timeline (`valid_to = INFINITY` until superseded by a later `valid_from`).
    PointEventAsOf,
}

/// Schema metadata for a bitemporal table (supports custom column names without renaming existing tables).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitemporalSchema {
    pub business_key: Vec<Ident>,
    pub valid_from_col: Ident,
    pub valid_to_col: Ident,
    pub system_from_col: Ident,
    pub system_to_col: Ident,
    pub is_deleted_col: Option<Ident>,
    pub payload_hash_col: Option<Ident>,
    pub tx_id_col: Option<Ident>,
    #[serde(default)]
    pub write_mode: BitemporalWriteMode,
    #[serde(default = "default_true")]
    pub dedup_unchanged_payload: bool,
}

const fn default_true() -> bool {
    true
}

impl BitemporalSchema {
    /// Constructs a canonical bitemporal schema (`valid_from`, `valid_to`, `system_from`, `system_to`,
    /// `is_deleted`, `payload_hash`, `tx_id`) for the given business key columns.
    pub fn canonical(business_key: Vec<Ident>) -> Result<Self, SqlError> {
        if business_key.is_empty() {
            return Err(SqlError::BitemporalInvariant(
                "bitemporal schema requires at least one business_key column".to_owned(),
            ));
        }
        Ok(Self {
            business_key,
            valid_from_col: Ident::parse("valid_from")?,
            valid_to_col: Ident::parse("valid_to")?,
            system_from_col: Ident::parse("system_from")?,
            system_to_col: Ident::parse("system_to")?,
            is_deleted_col: Some(Ident::parse("is_deleted")?),
            payload_hash_col: Some(Ident::parse("payload_hash")?),
            tx_id_col: Some(Ident::parse("tx_id")?),
            write_mode: BitemporalWriteMode::RestateAndSplit,
            dedup_unchanged_payload: true,
        })
    }
}

fn ts_lit(ts: &str, dialect: SqlDialect) -> Result<String, SqlError> {
    validate_iso_temporal(ts, "timestamp")?;
    let kw = match dialect {
        SqlDialect::PostgreSql => "TIMESTAMPTZ",
        SqlDialect::DataFusion | SqlDialect::Databricks | SqlDialect::Snowflake => "TIMESTAMP",
    };
    Ok(format!("{kw} {}", escape_sql_string(ts)))
}

fn qualified_col(alias: Option<&str>, col: &Ident, dialect: SqlDialect) -> String {
    let q = dialect.quote_ident(col);
    match alias {
        Some(a) if !a.is_empty() => format!("{a}.{q}"),
        _ => q,
    }
}

/// Compiles a pushdown-preserving SQL `WHERE` predicate for a [`BitemporalSlice`] over half-open intervals.
pub fn compile_bitemporal_predicate(
    schema: &BitemporalSchema,
    slice: &BitemporalSlice,
    table_alias: Option<&str>,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let vf = qualified_col(table_alias, &schema.valid_from_col, dialect);
    let vt = qualified_col(table_alias, &schema.valid_to_col, dialect);
    let sf = qualified_col(table_alias, &schema.system_from_col, dialect);
    let st = qualified_col(table_alias, &schema.system_to_col, dialect);

    let mut clauses = Vec::new();
    match &slice.valid {
        ValidTimeSpec::AsOf { timestamp } => {
            let t = ts_lit(timestamp, dialect)?;
            clauses.push(format!("{vf} <= {t} AND {t} < {vt}"));
        }
        ValidTimeSpec::Between { lo, hi } => {
            let t_lo = ts_lit(lo, dialect)?;
            let t_hi = ts_lit(hi, dialect)?;
            clauses.push(format!("{vf} < {t_hi} AND {vt} > {t_lo}"));
        }
        ValidTimeSpec::AllValidHistory => {}
    }

    match &slice.system {
        SystemTimeSpec::LatestKnown => {
            let inf = ts_lit(BITEMPORAL_INFINITY_TS, dialect)?;
            clauses.push(format!("{st} = {inf}"));
        }
        SystemTimeSpec::AsKnownAt { timestamp } => {
            let t = ts_lit(timestamp, dialect)?;
            clauses.push(format!("{sf} <= {t} AND {t} < {st}"));
        }
        SystemTimeSpec::RecordedBetween { lo, hi } => {
            let t_lo = ts_lit(lo, dialect)?;
            let t_hi = ts_lit(hi, dialect)?;
            clauses.push(format!("{sf} >= {t_lo} AND {sf} < {t_hi}"));
        }
        SystemTimeSpec::AllSystemHistory => {}
    }

    if !slice.include_retractions
        && let Some(del_col) = &schema.is_deleted_col
    {
        let del = qualified_col(table_alias, del_col, dialect);
        clauses.push(format!("NOT COALESCE({del}, FALSE)"));
    }

    if clauses.is_empty() {
        Ok("TRUE".to_owned())
    } else {
        Ok(clauses.join(" AND "))
    }
}

/// Compiles a look-ahead-free point-in-time `as_of_join` predicate linking an event timestamp
/// column (`lhs_alias.event_ts`) to a bitemporal dimension (`rhs_alias`).
pub fn compile_as_of_join_condition(
    lhs_alias: &str,
    event_ts_col: &Ident,
    rhs_alias: &str,
    rhs_schema: &BitemporalSchema,
    system_spec: &SystemTimeSpec,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let ev = qualified_col(Some(lhs_alias), event_ts_col, dialect);
    let vf = qualified_col(Some(rhs_alias), &rhs_schema.valid_from_col, dialect);
    let vt = qualified_col(Some(rhs_alias), &rhs_schema.valid_to_col, dialect);
    let sys_slice = BitemporalSlice {
        valid: ValidTimeSpec::AllValidHistory,
        system: system_spec.clone(),
        include_retractions: false,
    };
    let sys_pred = compile_bitemporal_predicate(rhs_schema, &sys_slice, Some(rhs_alias), dialect)?;
    Ok(format!("{ev} >= {vf} AND {ev} < {vt} AND {sys_pred}"))
}

/// Compiles an Allen interval-intersection join SQL query aligning two bitemporal state tables
/// into a non-overlapping intersected timeline `[GREATEST(a.vf, b.vf), LEAST(a.vt, b.vt))`.
pub fn compile_align_join_sql(
    lhs_table: &str,
    rhs_table: &str,
    join_keys: &[Ident],
    lhs_schema: &BitemporalSchema,
    rhs_schema: &BitemporalSchema,
    system_spec: &SystemTimeSpec,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    if join_keys.is_empty() {
        return Err(SqlError::InvalidSpec(
            "align_join requires at least one join key".to_owned(),
        ));
    }
    let key_conds = join_keys
        .iter()
        .map(|k| format!("a.{} = b.{}", dialect.quote_ident(k), dialect.quote_ident(k)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let lhs_start = qualified_col(Some("a"), &lhs_schema.valid_from_col, dialect);
    let lhs_end = qualified_col(Some("a"), &lhs_schema.valid_to_col, dialect);
    let rhs_start = qualified_col(Some("b"), &rhs_schema.valid_from_col, dialect);
    let rhs_end = qualified_col(Some("b"), &rhs_schema.valid_to_col, dialect);

    let slice = BitemporalSlice {
        valid: ValidTimeSpec::AllValidHistory,
        system: system_spec.clone(),
        include_retractions: false,
    };
    let lhs_sys_pred = compile_bitemporal_predicate(lhs_schema, &slice, Some("a"), dialect)?;
    let rhs_sys_pred = compile_bitemporal_predicate(rhs_schema, &slice, Some("b"), dialect)?;

    Ok(format!(
        "SELECT\n  GREATEST({lhs_start}, {rhs_start}) AS aligned_valid_from,\n  LEAST({lhs_end}, {rhs_end}) AS aligned_valid_to,\n  a.*,\n  b.*\nFROM {lhs_table} a\nJOIN {rhs_table} b\n  ON {key_conds}\n AND {lhs_start} < {rhs_end}\n AND {rhs_start} < {lhs_end}\nWHERE ({lhs_sys_pred})\n  AND ({rhs_sys_pred})"
    ))
}

/// Classification of row-level changes between two temporal slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BitemporalDiffKind {
    AddedLate,
    Restated,
    Retracted,
    ResizedInterval,
    Unchanged,
}

/// Compiles a bitemporal **belief diff** (`Temporal.diff_belief`) comparing what the system believed
/// about `valid_spec` at `system_ts_1` vs `system_ts_2` (e.g., original regulatory filing vs restated truth).
pub fn compile_diff_belief_sql(
    table_ref: &str,
    schema: &BitemporalSchema,
    valid_spec: &ValidTimeSpec,
    system_ts_1: &str,
    system_ts_2: &str,
    compare_cols: &[Ident],
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let s1 = BitemporalSlice {
        valid: valid_spec.clone(),
        system: SystemTimeSpec::AsKnownAt {
            timestamp: system_ts_1.to_owned(),
        },
        include_retractions: false,
    };
    let s2 = BitemporalSlice {
        valid: valid_spec.clone(),
        system: SystemTimeSpec::AsKnownAt {
            timestamp: system_ts_2.to_owned(),
        },
        include_retractions: false,
    };
    compile_temporal_diff_pair(table_ref, schema, &s1, &s2, compare_cols, "added_late", "retracted", "restated", dialect)
}

/// Compiles a **valid-time evolution diff** (`Temporal.diff_valid`) comparing business state at
/// `valid_ts_1` vs `valid_ts_2` under a single system-time belief `system_spec`.
pub fn compile_diff_valid_sql(
    table_ref: &str,
    schema: &BitemporalSchema,
    system_spec: &SystemTimeSpec,
    valid_ts_1: &str,
    valid_ts_2: &str,
    compare_cols: &[Ident],
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let s1 = BitemporalSlice {
        valid: ValidTimeSpec::AsOf {
            timestamp: valid_ts_1.to_owned(),
        },
        system: system_spec.clone(),
        include_retractions: false,
    };
    let s2 = BitemporalSlice {
        valid: ValidTimeSpec::AsOf {
            timestamp: valid_ts_2.to_owned(),
        },
        system: system_spec.clone(),
        include_retractions: false,
    };
    compile_temporal_diff_pair(table_ref, schema, &s1, &s2, compare_cols, "added", "removed", "changed", dialect)
}

#[allow(clippy::too_many_arguments)]
fn compile_temporal_diff_pair(
    table_ref: &str,
    schema: &BitemporalSchema,
    s1: &BitemporalSlice,
    s2: &BitemporalSlice,
    compare_cols: &[Ident],
    added_label: &str,
    removed_label: &str,
    changed_label: &str,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let pred1 = compile_bitemporal_predicate(schema, s1, None, dialect)?;
    let pred2 = compile_bitemporal_predicate(schema, s2, None, dialect)?;

    let key_select = schema
        .business_key
        .iter()
        .map(|k| {
            let q = dialect.quote_ident(k);
            format!("COALESCE(s1.{q}, s2.{q}) AS {q}")
        })
        .collect::<Vec<_>>()
        .join(", ");

    let key_join = schema
        .business_key
        .iter()
        .map(|k| {
            let q = dialect.quote_ident(k);
            format!("s1.{q} = s2.{q}")
        })
        .collect::<Vec<_>>()
        .join(" AND ");

    let first_key = dialect.quote_ident(&schema.business_key[0]);

    let changed_expr = if let Some(hash_col) = &schema.payload_hash_col {
        let h = dialect.quote_ident(hash_col);
        format!("s1.{h} IS DISTINCT FROM s2.{h}")
    } else if !compare_cols.is_empty() {
        compare_cols
            .iter()
            .map(|c| {
                let q = dialect.quote_ident(c);
                format!("s1.{q} IS DISTINCT FROM s2.{q}")
            })
            .collect::<Vec<_>>()
            .join(" OR ")
    } else {
        "FALSE".to_owned()
    };

    let mut compare_projections = Vec::new();
    for c in compare_cols {
        let q = dialect.quote_ident(c);
        compare_projections.push(format!("s1.{q} AS old_{}", c.as_str()));
        compare_projections.push(format!("s2.{q} AS new_{}", c.as_str()));
    }
    let extra_cols = if compare_projections.is_empty() {
        String::new()
    } else {
        format!(",\n  {}", compare_projections.join(",\n  "))
    };

    Ok(format!(
        "WITH __bt_s1 AS (\n  SELECT * FROM {table_ref} WHERE {pred1}\n),\n__bt_s2 AS (\n  SELECT * FROM {table_ref} WHERE {pred2}\n)\nSELECT\n  {key_select},\n  CASE\n    WHEN s1.{first_key} IS NULL THEN '{added_label}'\n    WHEN s2.{first_key} IS NULL THEN '{removed_label}'\n    WHEN ({changed_expr}) THEN '{changed_label}'\n    ELSE 'unchanged'\n  END AS diff_kind{extra_cols}\nFROM __bt_s1 s1\nFULL OUTER JOIN __bt_s2 s2\n  ON {key_join}\nWHERE s1.{first_key} IS NULL\n   OR s2.{first_key} IS NULL\n   OR ({changed_expr})"
    ))
}

/// Compiles a 2D bitemporal restatement audit log query over `system_from ∈ [s_lo, s_hi)`.
pub fn compile_audit_log_sql(
    table_ref: &str,
    schema: &BitemporalSchema,
    s_lo: &str,
    s_hi: &str,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    let slice = BitemporalSlice {
        valid: ValidTimeSpec::AllValidHistory,
        system: SystemTimeSpec::RecordedBetween {
            lo: s_lo.to_owned(),
            hi: s_hi.to_owned(),
        },
        include_retractions: true,
    };
    let pred = compile_bitemporal_predicate(schema, &slice, None, dialect)?;
    let sf = dialect.quote_ident(&schema.system_from_col);
    let vf = dialect.quote_ident(&schema.valid_from_col);
    let vt = dialect.quote_ident(&schema.valid_to_col);
    let tx_expr = schema
        .tx_id_col
        .as_ref()
        .map_or_else(|| "'unknown'".to_owned(), |c| dialect.quote_ident(c));

    Ok(format!(
        "SELECT\n  {tx_expr} AS tx_id,\n  {sf} AS recorded_at,\n  COUNT(*) AS affected_rows,\n  MIN({vf}) AS min_valid_from,\n  MAX({vt}) AS max_valid_to\nFROM {table_ref}\nWHERE {pred}\nGROUP BY {tx_expr}, {sf}\nORDER BY {sf} DESC"
    ))
}

/// Compiles `PostgreSQL` DDL adding a native `GiST` exclusion constraint forbidding overlapping
/// valid-time intervals among active rows (`system_to = '9999-12-31T00:00:00Z'`).
pub fn compile_postgres_bitemporal_exclusion_ddl(
    table_name: &str,
    schema: &BitemporalSchema,
) -> String {
    let key_terms = schema
        .business_key
        .iter()
        .map(|k| format!("\"{}\" WITH =", k.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "ALTER TABLE {table_name}\n  ADD CONSTRAINT excl_{}_bt_no_overlap\n  EXCLUDE USING gist (\n    {key_terms},\n    tstzrange(\"{}\", \"{}\", '[)') WITH &&\n  )\n  WHERE (\"{}\" = TIMESTAMPTZ '{BITEMPORAL_INFINITY_TS}');",
        table_name.replace('.', "_"),
        schema.valid_from_col.as_str(),
        schema.valid_to_col.as_str(),
        schema.system_to_col.as_str(),
    )
}

// ---------------------------------------------------------------------------
// Pure-Rust 4-Case Bitemporal Interval Splitting Engine
// ---------------------------------------------------------------------------

/// Canonical in-memory bitemporal row used by the 4-case interval splitting engine & tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitemporalRow {
    /// Composite business key values (ordered matching `BitemporalSchema::business_key`).
    pub business_key: Vec<String>,
    /// Inclusive start of valid time (ISO-8601 UTC string, lexicographically comparable).
    pub valid_from: String,
    /// Exclusive end of valid time (ISO-8601 UTC string).
    pub valid_to: String,
    /// Inclusive start of system time (when recorded).
    pub system_from: String,
    /// Exclusive end of system time (`BITEMPORAL_INFINITY_TS` when currently believed).
    pub system_to: String,
    /// Logical retraction tombstone.
    pub is_deleted: bool,
    /// Deterministic SHA-256 hash of non-temporal payload columns.
    pub payload_hash: String,
    /// Transaction / DAG run identifier.
    pub tx_id: String,
    /// Non-temporal payload attributes.
    pub payload: BTreeMap<String, JsonValue>,
}

/// Incoming assertion/restatement/retraction row to merge into a bitemporal table at `tx_time`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingBitemporalAssertion {
    pub business_key: Vec<String>,
    pub valid_from: String,
    pub valid_to: String,
    pub is_deleted: bool,
    pub payload: BTreeMap<String, JsonValue>,
}

/// Result of applying a batch of bitemporal assertions against existing active rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitemporalSplitOutcome {
    /// Complete resulting bitemporal table rows (including closed historical beliefs + new active rows).
    pub resulting_rows: Vec<BitemporalRow>,
    /// Number of existing active rows whose `system_to` was closed out (`= tx_time`).
    pub closed_count: usize,
    /// Number of new active rows inserted (including split remnants).
    pub inserted_count: usize,
    /// Number of incoming assertions skipped because `payload_hash` was unchanged over the exact interval.
    pub skipped_noop_count: usize,
    /// Earliest `valid_from` touched by any non-noop write (for cascading downstream restatement propagation!).
    pub affected_min_valid_from: Option<String>,
    /// Latest `valid_to` touched by any non-noop write.
    pub affected_max_valid_to: Option<String>,
}

/// Computes a deterministic SHA-256 payload hash over sorted non-temporal attributes + deletion flag.
#[must_use]
pub fn compute_payload_hash(payload: &BTreeMap<String, JsonValue>, is_deleted: bool) -> String {
    let serialized = serde_json::to_string(&(is_deleted, payload)).unwrap_or_default();
    sha256_hex(serialized.as_bytes())
}

/// Applies a batch of late/restated/backfilled assertions at transaction timestamp `tx_time`,
/// resolving all 4 geometric interval cases cleanly with `payload_hash` no-op deduplication:
/// 1. Exact / superset overwrite (`existing ⊆ incoming`)
/// 2. Interior 3-way split (`incoming ⊂ existing` → left remnant + restated middle + right remnant)
/// 3. Partial left or right overlap (trim remnant + insert incoming)
/// 4. Disjoint / late insert (insert new active slice)
pub fn apply_bitemporal_writes(
    existing: &[BitemporalRow],
    incoming: &[IncomingBitemporalAssertion],
    tx_time: &str,
    tx_id: &str,
    dedup_unchanged_payload: bool,
) -> Result<BitemporalSplitOutcome, SqlError> {
    validate_iso_temporal(tx_time, "timestamp")?;

    // Check monotonicity of system_from against all existing rows
    if let Some(max_sys) = existing.iter().map(|r| r.system_from.as_str()).max()
        && tx_time < max_sys
    {
        return Err(SqlError::BitemporalInvariant(format!(
            "system_from `{tx_time}` precedes existing max system_from `{max_sys}`"
        )));
    }

    let mut rows: Vec<BitemporalRow> = existing.to_vec();
    let mut closed_count = 0usize;
    let mut inserted_count = 0usize;
    let mut skipped_noop_count = 0usize;
    let mut min_vf: Option<String> = None;
    let mut max_vt: Option<String> = None;

    for inc in incoming {
        validate_iso_temporal(&inc.valid_from, "timestamp")?;
        validate_iso_temporal(&inc.valid_to, "timestamp")?;
        if inc.valid_from >= inc.valid_to {
            return Err(SqlError::BitemporalInvariant(format!(
                "valid_from `{}` must be strictly less than valid_to `{}`",
                inc.valid_from, inc.valid_to
            )));
        }

        let inc_hash = compute_payload_hash(&inc.payload, inc.is_deleted);

        // Find all currently active rows for this business_key whose valid interval overlaps [inc.valid_from, inc.valid_to)
        let overlapping_indices: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.system_to == BITEMPORAL_INFINITY_TS
                    && r.business_key == inc.business_key
                    && r.valid_from < inc.valid_to
                    && inc.valid_from < r.valid_to
            })
            .map(|(i, _)| i)
            .collect();

        // No-op check: single exact-matching active interval with identical payload_hash
        if dedup_unchanged_payload
            && overlapping_indices.len() == 1
            && let Some(only) = rows.get(overlapping_indices[0])
            && only.valid_from == inc.valid_from
            && only.valid_to == inc.valid_to
            && only.payload_hash == inc_hash
            && only.is_deleted == inc.is_deleted
        {
            skipped_noop_count += 1;
            continue;
        }

        // Update affected valid window bounds for downstream propagation
        min_vf = Some(match min_vf {
            Some(cur) if cur <= inc.valid_from => cur,
            _ => inc.valid_from.clone(),
        });
        max_vt = Some(match max_vt {
            Some(cur) if cur >= inc.valid_to => cur,
            _ => inc.valid_to.clone(),
        });

        let mut remnants = Vec::new();
        for idx in overlapping_indices {
            let old = &mut rows[idx];
            // Close out the superseded belief without mutating historical facts
            tx_time.clone_into(&mut old.system_to);
            closed_count += 1;

            // Left remnant: [old.valid_from, inc.valid_from)
            if old.valid_from < inc.valid_from {
                remnants.push(BitemporalRow {
                    business_key: old.business_key.clone(),
                    valid_from: old.valid_from.clone(),
                    valid_to: inc.valid_from.clone(),
                    system_from: tx_time.to_owned(),
                    system_to: BITEMPORAL_INFINITY_TS.to_owned(),
                    is_deleted: old.is_deleted,
                    payload_hash: old.payload_hash.clone(),
                    tx_id: tx_id.to_owned(),
                    payload: old.payload.clone(),
                });
            }
            // Right remnant: [inc.valid_to, old.valid_to)
            if inc.valid_to < old.valid_to {
                remnants.push(BitemporalRow {
                    business_key: old.business_key.clone(),
                    valid_from: inc.valid_to.clone(),
                    valid_to: old.valid_to.clone(),
                    system_from: tx_time.to_owned(),
                    system_to: BITEMPORAL_INFINITY_TS.to_owned(),
                    is_deleted: old.is_deleted,
                    payload_hash: old.payload_hash.clone(),
                    tx_id: tx_id.to_owned(),
                    payload: old.payload.clone(),
                });
            }
        }

        // Insert the incoming slice stamped at [tx_time, INFINITY)
        rows.push(BitemporalRow {
            business_key: inc.business_key.clone(),
            valid_from: inc.valid_from.clone(),
            valid_to: inc.valid_to.clone(),
            system_from: tx_time.to_owned(),
            system_to: BITEMPORAL_INFINITY_TS.to_owned(),
            is_deleted: inc.is_deleted,
            payload_hash: inc_hash,
            tx_id: tx_id.to_owned(),
            payload: inc.payload.clone(),
        });
        inserted_count += 1;

        inserted_count += remnants.len();
        rows.extend(remnants);
    }

    // Verify zero active valid-time overlaps across all keys before returning
    verify_active_non_overlapping(&rows)?;

    Ok(BitemporalSplitOutcome {
        resulting_rows: rows,
        closed_count,
        inserted_count,
        skipped_noop_count,
        affected_min_valid_from: min_vf,
        affected_max_valid_to: max_vt,
    })
}

/// Verifies that no `business_key` has overlapping `[valid_from, valid_to)` intervals among
/// currently active (`system_to == INFINITY`) rows.
pub fn verify_active_non_overlapping(rows: &[BitemporalRow]) -> Result<(), SqlError> {
    let mut by_key: BTreeMap<&[String], Vec<(&str, &str)>> = BTreeMap::new();
    for r in rows {
        if r.valid_from >= r.valid_to {
            return Err(SqlError::BitemporalInvariant(format!(
                "row has valid_from `{}` >= valid_to `{}`",
                r.valid_from, r.valid_to
            )));
        }
        if r.system_from >= r.system_to {
            return Err(SqlError::BitemporalInvariant(format!(
                "row has system_from `{}` >= system_to `{}`",
                r.system_from, r.system_to
            )));
        }
        if r.system_to == BITEMPORAL_INFINITY_TS {
            by_key
                .entry(r.business_key.as_slice())
                .or_default()
                .push((r.valid_from.as_str(), r.valid_to.as_str()));
        }
    }
    for (key, mut intervals) in by_key {
        intervals.sort_unstable();
        for win in intervals.windows(2) {
            if win[0].1 > win[1].0 {
                return Err(SqlError::BitemporalInvariant(format!(
                    "overlapping active valid intervals for key {key:?}: [{}, {}) overlaps [{}, {})",
                    win[0].0, win[0].1, win[1].0, win[1].1
                )));
            }
        }
    }
    Ok(())
}
