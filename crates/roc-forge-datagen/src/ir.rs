//! Algebraic Data Types (IR) for Roc-authored synthetic value generators, validation guards,
//! correlated column groups, and streaming virtual table blueprints.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::pattern::CheckDigitAlg;

/// Default maximum guard retry attempts per cell before failing cleanly.
pub const DEFAULT_MAX_GUARD_ATTEMPTS: u32 = 64;

/// Hard safety cap on guard retry attempts to prevent infinite rejection loops.
pub const HARD_MAX_GUARD_ATTEMPTS: u32 = 1024;

/// Canonical Arrow logical type emitted by a [`ValueGen`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynthArrowType {
    Int64,
    Float64,
    Boolean,
    Utf8,
    Date32,
    TimestampMs,
}

/// Scalar runtime value produced by evaluating one cell of a [`ValueGen`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SynthValue {
    Null,
    Int64(i64),
    Float64(f64),
    Bool(bool),
    Str(String),
    /// Days since Unix epoch (`1970-01-01`), matching Arrow `Date32`.
    Date32(i32),
    /// Milliseconds since Unix epoch, matching Arrow `Timestamp(Millisecond, None)`.
    TimestampMs(i64),
}

/// Converts a civil [`roc_forge_sql::SimpleDate`] to days since `1970-01-01` (Arrow `Date32`).
#[must_use]
#[allow(clippy::cast_possible_wrap)]
pub const fn simple_date_to_epoch_days(d: roc_forge_sql::SimpleDate) -> i32 {
    let y = if d.month <= 2 { d.year - 1 } else { d.year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = d.month as i32;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (d.day as i32) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Converts days since `1970-01-01` (Arrow `Date32`) to `(year, month, day)`.
#[must_use]
#[allow(clippy::cast_sign_loss)]
pub const fn epoch_days_to_ymd(days: i32) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Formats Arrow `Date32` epoch days as `YYYY-MM-DD`.
#[must_use]
pub fn format_epoch_days(days: i32) -> String {
    let (y, m, d) = epoch_days_to_ymd(days);
    format!("{y:04}-{m:02}-{d:02}")
}

impl SynthValue {
    /// Renders a human-readable string representation for template interpolation and switches.
    #[must_use]
    pub fn to_display_string(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Int64(v) => v.to_string(),
            Self::Float64(v) => format!("{v}"),
            Self::Bool(b) => b.to_string(),
            Self::Str(s) => s.clone(),
            Self::Date32(days) => format_epoch_days(*days),
            Self::TimestampMs(ms) => ms.to_string(),
        }
    }

    /// Returns `Some(f64)` if numeric (`Int64` or `Float64`).
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub const fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int64(v) => Some(*v as f64),
            Self::Float64(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns `true` if `Null`.
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// Binary arithmetic / string combination operators for correlated derived columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedOp {
    Mul,
    Add,
    Sub,
    Div,
    /// `col_a * (col_b / 10_000.0)` (basis points notional / spread fee).
    Bps,
    Concat,
}

/// Validation guard predicate evaluated on each candidate value before emission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardSpec {
    /// String must match regular expression `pattern`.
    Regex { pattern: String },
    /// String value must NOT appear in `disallowed`.
    NotIn { disallowed: Vec<String> },
    /// Numeric value must lie in `[min, max]` (inclusive).
    Range { min: f64, max: f64 },
    /// Built-in financial identifier checksum validator (CUSIP, ISIN, SEDOL, LEI, Luhn).
    CheckDigit { alg: CheckDigitAlg },
    /// Built-in USPS 5-digit or ZIP+4 validator (excludes `00000`, `99999`, invalid ranges).
    UsZipValid,
    /// Date32 must be an open trading day on `venue` in the active `CalendarRegistry`.
    IsTradingDay { venue: String },
    /// String must start with one of `prefixes` (or NOT start with them if `negate == true`).
    Prefix { prefixes: Vec<String>, negate: bool },
    /// All child guards must hold.
    All { guards: Vec<GuardSpec> },
    /// At least one child guard must hold.
    Any { guards: Vec<GuardSpec> },
    /// Tier 2 custom pure-Roc predicate function `(val -> Bool)` defined in the generator's Roc module.
    RocFn { fn_name: String },
}

/// Composable per-type value generator IR (authored via Roc `Gen.*` / `Corpus.*` DSL).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValueGen {
    /// Constant literal value.
    Constant { value: SynthValue, arrow_type: SynthArrowType },
    /// Zero-padded sequential ID: `"{prefix}{row_index + start:0width}"`.
    SeqId { prefix: String, width: usize, start: u64 },
    /// Monotonic integer sequence `start + row_index * step`.
    SeqInt { start: i64, step: i64 },
    /// Uniform inclusive integer in `[min, max]`.
    IntRange { min: i64, max: i64 },
    /// Uniform float in `[min, max]`, optionally rounded to `decimals`.
    FloatRange { min: f64, max: f64, decimals: Option<u32> },
    /// Gaussian distribution `Normal(mean, stddev)`, optionally rounded.
    Normal { mean: f64, stddev: f64, decimals: Option<u32> },
    /// Log-normal distribution `exp(Normal(mu, sigma))`, optionally rounded.
    LogNormal { mu: f64, sigma: f64, decimals: Option<u32> },
    /// Deterministic Geometric Brownian Motion (GBM) equity/FX price path:
    /// `S_t = start_price * exp((annual_drift - 0.5*vol^2)*t + vol*W_t)`.
    GbmPrice {
        start_price: f64,
        annual_drift: f64,
        annual_vol: f64,
        dt_days: f64,
        decimals: Option<u32>,
    },
    /// Nelson-Siegel institutional interest-rate yield curve (%) conditioned on optional `tenor_col`.
    YieldCurve {
        tenor_col: Option<String>,
        short_rate: f64,
        long_rate: f64,
        curvature: f64,
        spread_bps_vol: f64,
        decimals: Option<u32>,
    },
    /// Bernoulli boolean with probability `true_prob`.
    Bool { true_prob: f64 },
    /// Deterministic RFC-4122 v4 UUID string.
    UuidV4,
    /// Monotonic or jittered millisecond timestamp.
    TimestampMs { base_ms: i64, step_ms: i64, jitter_ms: i64 },
    /// Uniform calendar date in `[start_date, end_date]` (`YYYY-MM-DD`).
    DateRange { start_date: String, end_date: String },
    /// Uniform or weighted trading day drawn from `CalendarRegistry` for `venue` in `[start_date, end_date]`.
    TradingDay { venue: String, start_date: String, end_date: String },
    /// Market holiday / closure drawn from `CalendarRegistry` for `venue` in `[start_date, end_date]`.
    /// Extracts `field`: `"date"` (Date32), `"name"` (Utf8), `"closure_type"` (Utf8), or `"is_half_day"` (Boolean).
    CalendarHoliday {
        venue: String,
        start_date: String,
        end_date: String,
        field: String,
    },
    /// Shifts a referenced Date32 column by `offset_days` trading days on `venue`.
    AddTradingDays {
        venue: String,
        date_col: String,
        offset_days: i32,
    },
    /// Uniform categorical selection from inline values.
    OneOf { values: Vec<String> },
    /// Weighted categorical selection (O(1) Vose Alias).
    WeightedCat { items: Vec<(String, f64)> },
    /// Static reference corpus sample (optionally grouped via `group_key` so multiple columns
    /// read coherent fields from the exact same sampled corpus row, and optionally filtered by
    /// another column `filter_col` matching `filter_field`!).
    CorpusField {
        corpus: String,
        field: Option<String>,
        weighted: bool,
        /// Optional correlated tuple group key (same group key -> same row sampled per row_index).
        group: Option<String>,
        /// Optional conditional filter: match `corpus[filter_field] == row[filter_col]`.
        filter_col: Option<String>,
        filter_field: Option<String>,
    },
    /// Constructive regex/template pattern generator (`[0-9]{5}`, `[A-Z]{3}-[0-9]{4}`, etc.).
    Pattern { pattern: String },
    /// Constructive check-digit wrapper: generates `base` string, appends `alg` check digit(s).
    WithCheckDigit {
        base: Box<ValueGen>,
        alg: CheckDigitAlg,
    },
    /// Tier 2 custom Roc check-digit wrapper: generates `base` string, calls `fn_name(base) -> Str`, appends result.
    WithRocCheckDigit {
        base: Box<ValueGen>,
        fn_name: String,
    },
    /// Built-in constructive US ZIP code (optionally aligned to `state_col`'s USPS ZIP range!).
    UsZip {
        state_col: Option<String>,
        plus4: bool,
    },
    /// Built-in constructive 9-character CUSIP (optionally prefixed from `issuer_col`!).
    Cusip { issuer_col: Option<String> },
    /// Built-in constructive 12-character ISIN (optionally derived from `country_col` and `cusip_col`!).
    Isin {
        country_col: Option<String>,
        cusip_col: Option<String>,
    },
    /// Built-in constructive 7-character UK SEDOL.
    Sedol,
    /// Built-in constructive 20-character ISO 17442 LEI.
    Lei,
    /// Built-in constructive Luhn-valid numeric identifier.
    Luhn { prefix: String, total_len: usize },
    /// Interpolates `{col}`, `{col:lower}`, `{col:upper}`, `{row_id}` from current row columns.
    Template { template: String },
    /// Conditional branch selecting a child generator based on `source_col`'s value.
    Switch {
        source_col: String,
        cases: Vec<(String, ValueGen)>,
        default_gen: Box<ValueGen>,
    },
    /// Derived arithmetic/string expression over two columns in the same row (or a literal `const_b`).
    Derived {
        op: DerivedOp,
        col_a: String,
        col_b: Option<String>,
        const_b: Option<f64>,
        decimals: Option<u32>,
    },
    /// O(1)-memory Foreign Key referencing `parent_table.parent_col` (uniform or Zipfian power-law).
    ForeignKey {
        parent_table: String,
        parent_col: String,
        zipf_alpha: Option<f64>,
    },
    /// Wraps any generator and injects real Arrow `NULL` with probability `null_prob ∈ [0.0, 1.0]`.
    Nullable {
        null_prob: f64,
        inner: Box<ValueGen>,
    },
    /// Validation guard wrapper with bounded retry attempts (`max_attempts`).
    Guarded {
        inner: Box<ValueGen>,
        guard: GuardSpec,
        max_attempts: u32,
    },
    /// Tier 2 custom pure-Roc value generator function `(seed_i64, row_id_i64 -> value)` in module.
    CustomRocFn {
        fn_name: String,
        arrow_type: SynthArrowType,
    },
}

impl ValueGen {
    /// Infers the Arrow logical type produced by this value generator.
    #[must_use]
    pub fn arrow_type(&self) -> SynthArrowType {
        match self {
            Self::Constant { arrow_type, .. } | Self::CustomRocFn { arrow_type, .. } => *arrow_type,
            Self::SeqInt { .. } | Self::IntRange { .. } => SynthArrowType::Int64,
            Self::FloatRange { .. }
            | Self::Normal { .. }
            | Self::LogNormal { .. }
            | Self::GbmPrice { .. }
            | Self::YieldCurve { .. } => SynthArrowType::Float64,
            Self::Bool { .. } => SynthArrowType::Boolean,
            Self::TimestampMs { .. } => SynthArrowType::TimestampMs,
            Self::DateRange { .. }
            | Self::TradingDay { .. }
            | Self::AddTradingDays { .. } => SynthArrowType::Date32,
            Self::CalendarHoliday { field, .. } => match field.as_str() {
                "date" => SynthArrowType::Date32,
                "is_half_day" => SynthArrowType::Boolean,
                _ => SynthArrowType::Utf8,
            },
            Self::Derived { op, .. } => match op {
                DerivedOp::Concat => SynthArrowType::Utf8,
                _ => SynthArrowType::Float64,
            },
            Self::Switch { default_gen, .. }
            | Self::Nullable { inner: default_gen, .. }
            | Self::Guarded { inner: default_gen, .. } => default_gen.arrow_type(),
            Self::SeqId { .. }
            | Self::UuidV4
            | Self::OneOf { .. }
            | Self::WeightedCat { .. }
            | Self::CorpusField { .. }
            | Self::Pattern { .. }
            | Self::WithCheckDigit { .. }
            | Self::WithRocCheckDigit { .. }
            | Self::UsZip { .. }
            | Self::Cusip { .. }
            | Self::Isin { .. }
            | Self::Sedol
            | Self::Lei
            | Self::Luhn { .. }
            | Self::Template { .. }
            | Self::ForeignKey { .. } => SynthArrowType::Utf8,
        }
    }

    /// Returns `true` if this generator can emit `NULL`.
    #[must_use]
    pub fn is_nullable(&self) -> bool {
        match self {
            Self::Nullable { .. } => true,
            Self::Guarded { inner, .. } => inner.is_nullable(),
            Self::Switch { cases, default_gen, .. } => {
                default_gen.is_nullable() || cases.iter().any(|(_, g)| g.is_nullable())
            }
            _ => false,
        }
    }

    /// Returns `true` if evaluating this generator requires Tier 2 Roc interpreter callbacks.
    #[must_use]
    pub fn uses_custom_roc(&self) -> bool {
        match self {
            Self::CustomRocFn { .. } | Self::WithRocCheckDigit { .. } => true,
            Self::WithCheckDigit { base, .. } => base.uses_custom_roc(),
            Self::Nullable { inner, .. } => inner.uses_custom_roc(),
            Self::Guarded { inner, guard, .. } => {
                inner.uses_custom_roc() || guard.uses_custom_roc()
            }
            Self::Switch { cases, default_gen, .. } => {
                default_gen.uses_custom_roc() || cases.iter().any(|(_, g)| g.uses_custom_roc())
            }
            _ => false,
        }
    }

    /// Collects all intra-row column dependencies referenced by this generator.
    pub fn referenced_columns(&self, out: &mut Vec<String>) {
        match self {
            Self::AddTradingDays { date_col, .. } => out.push(date_col.clone()),
            Self::YieldCurve {
                tenor_col: Some(c), ..
            } => out.push(c.clone()),
            Self::CorpusField {
                filter_col: Some(c),
                ..
            } => out.push(c.clone()),
            Self::UsZip {
                state_col: Some(c), ..
            } => out.push(c.clone()),
            Self::Cusip {
                issuer_col: Some(c),
            } => out.push(c.clone()),
            Self::Isin {
                country_col,
                cusip_col,
            } => {
                if let Some(c) = country_col {
                    out.push(c.clone());
                }
                if let Some(c) = cusip_col {
                    out.push(c.clone());
                }
            }
            Self::Template { template } => {
                for name in extract_template_placeholders(template) {
                    if name != "row_id" {
                        out.push(name);
                    }
                }
            }
            Self::Switch {
                source_col,
                cases,
                default_gen,
            } => {
                out.push(source_col.clone());
                for (_, g) in cases {
                    g.referenced_columns(out);
                }
                default_gen.referenced_columns(out);
            }
            Self::Derived { col_a, col_b, .. } => {
                out.push(col_a.clone());
                if let Some(b) = col_b {
                    out.push(b.clone());
                }
            }
            Self::Nullable { inner, .. } | Self::Guarded { inner, .. } => {
                inner.referenced_columns(out);
            }
            Self::WithCheckDigit { base, .. } | Self::WithRocCheckDigit { base, .. } => {
                base.referenced_columns(out);
            }
            _ => {}
        }
    }
}

impl GuardSpec {
    /// Returns `true` if this guard invokes a Tier 2 custom Roc predicate.
    #[must_use]
    pub fn uses_custom_roc(&self) -> bool {
        match self {
            Self::RocFn { .. } => true,
            Self::All { guards } | Self::Any { guards } => {
                guards.iter().any(Self::uses_custom_roc)
            }
            _ => false,
        }
    }
}

/// Extracts `{col}` / `{col:lower}` / `{col:upper}` placeholder column names from a template string.
#[must_use]
pub fn extract_template_placeholders(template: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(end_rel) = template[i + 1..].find('}')
        {
            let token = &template[i + 1..i + 1 + end_rel];
            let col = token.split(':').next().unwrap_or("").trim();
            if !col.is_empty() {
                out.push(col.to_owned());
            }
            i = i + 2 + end_rel;
            continue;
        }
        i += 1;
    }
    out
}

/// One column specification inside a [`TableGenSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnGen {
    pub name: String,
    pub generator: ValueGen,
    /// Optional explicit type override (e.g., when referencing an `Int64` FK parent column).
    #[serde(default)]
    pub arrow_type_override: Option<SynthArrowType>,
}

impl ColumnGen {
    /// Resolved Arrow logical type for this column.
    #[must_use]
    pub fn arrow_type(&self) -> SynthArrowType {
        self.arrow_type_override
            .unwrap_or_else(|| self.generator.arrow_type())
    }
}

/// Optional per-query Data-Quality fault injection overlay (for negative testing via `synth_table(..., options_json)`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FaultConfig {
    /// Map of `column_name -> null_injection_pct (0.0..=100.0)`.
    #[serde(default)]
    pub null_pct: BTreeMap<String, f64>,
    /// Map of `column_name -> corrupt_string_pct (0.0..=100.0)` (mutates check digit / format).
    #[serde(default)]
    pub corrupt_pct: BTreeMap<String, f64>,
    /// Map of `column_name -> outlier_multiplier_pct (0.0..=100.0)` (10x numeric spike).
    #[serde(default)]
    pub outlier_pct: BTreeMap<String, f64>,
}

/// Complete virtual table generator blueprint registered under `dxp.synth.<name>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableGenSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub default_rows: u64,
    pub default_seed: u64,
    #[serde(default = "default_spec_version")]
    pub spec_version: u64,
    pub columns: Vec<ColumnGen>,
    /// Optional provenance: originating `.roc` module name & source (needed for Tier 2 Roc hooks).
    #[serde(default)]
    pub roc_module: Option<String>,
    #[serde(default)]
    pub roc_source: Option<String>,
}

const fn default_spec_version() -> u64 {
    1
}

impl TableGenSpec {
    /// Validates column uniqueness, identifier hygiene, pattern syntax, and intra-row DAG acyclicity.
    pub fn validate(&self) -> Result<(), GenError> {
        if self.name.trim().is_empty()
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(GenError::InvalidSpec(format!(
                "invalid synth table name `{}` (must be non-empty ASCII alphanumeric/underscore)",
                self.name
            )));
        }
        if self.columns.is_empty() {
            return Err(GenError::InvalidSpec(format!(
                "synth table `{}` must declare at least one column",
                self.name
            )));
        }

        let mut seen = std::collections::BTreeSet::new();
        for col in &self.columns {
            if col.name.trim().is_empty() {
                return Err(GenError::InvalidSpec(format!(
                    "synth table `{}` contains an empty column name",
                    self.name
                )));
            }
            if !seen.insert(col.name.as_str()) {
                return Err(GenError::InvalidSpec(format!(
                    "synth table `{}` has duplicate column `{}`",
                    self.name, col.name
                )));
            }
            validate_value_gen(&col.name, &col.generator)?;
        }

        // Verify all intra-row dependencies exist and form an acyclic DAG
        let _ = self.topological_column_order()?;
        Ok(())
    }

    /// Computes topological evaluation order for all columns (ensuring referenced columns evaluate first).
    pub fn topological_column_order(&self) -> Result<Vec<usize>, GenError> {
        let name_to_idx: BTreeMap<&str, usize> = self
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| (c.name.as_str(), i))
            .collect();

        // 0 = unvisited, 1 = visiting, 2 = visited
        let mut state = vec![0u8; self.columns.len()];
        let mut order = Vec::with_capacity(self.columns.len());

        fn dfs(
            idx: usize,
            cols: &[ColumnGen],
            name_to_idx: &BTreeMap<&str, usize>,
            state: &mut [u8],
            order: &mut Vec<usize>,
        ) -> Result<(), GenError> {
            match state[idx] {
                2 => return Ok(()),
                1 => {
                    return Err(GenError::CyclicDependency {
                        column: cols[idx].name.clone(),
                    });
                }
                _ => {}
            }
            state[idx] = 1;
            let mut deps = Vec::new();
            cols[idx].generator.referenced_columns(&mut deps);
            for dep in deps {
                let Some(&dep_idx) = name_to_idx.get(dep.as_str()) else {
                    return Err(GenError::UnknownReferencedColumn {
                        column: cols[idx].name.clone(),
                        referenced: dep,
                    });
                };
                dfs(dep_idx, cols, name_to_idx, state, order)?;
            }
            state[idx] = 2;
            order.push(idx);
            Ok(())
        }

        for i in 0..self.columns.len() {
            dfs(i, &self.columns, &name_to_idx, &mut state, &mut order)?;
        }
        Ok(order)
    }

    /// Computes minimal dependency-closed evaluation order for a projected subset of column indices.
    pub fn projected_evaluation_order(&self, projected_indices: &[usize]) -> Result<Vec<usize>, GenError> {
        let name_to_idx: BTreeMap<&str, usize> = self
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| (c.name.as_str(), i))
            .collect();
        let mut needed = vec![false; self.columns.len()];
        let mut stack: Vec<usize> = projected_indices
            .iter()
            .copied()
            .filter(|&i| i < self.columns.len())
            .collect();

        while let Some(idx) = stack.pop() {
            if needed[idx] {
                continue;
            }
            needed[idx] = true;
            let mut deps = Vec::new();
            self.columns[idx].generator.referenced_columns(&mut deps);
            for dep in deps {
                if let Some(&dep_idx) = name_to_idx.get(dep.as_str())
                    && !needed[dep_idx]
                {
                    stack.push(dep_idx);
                }
            }
        }

        let full = self.topological_column_order()?;
        Ok(full.into_iter().filter(|&i| needed[i]).collect())
    }

    /// Returns `true` if any column requires Tier 2 custom Roc callbacks.
    #[must_use]
    pub fn uses_custom_roc(&self) -> bool {
        self.columns.iter().any(|c| c.generator.uses_custom_roc())
    }

    /// Execution tier summary label (`"tier1_native_arrow"` vs `"tier2_hybrid_roc"`).
    #[must_use]
    pub fn execution_tier(&self) -> &'static str {
        if self.uses_custom_roc() {
            "tier2_hybrid_roc"
        } else {
            "tier1_native_arrow"
        }
    }
}

fn validate_value_gen(col_name: &str, gen_spec: &ValueGen) -> Result<(), GenError> {
    match gen_spec {
        ValueGen::Pattern { pattern } => {
            crate::pattern::PatternProgram::compile(pattern).map_err(|e| {
                GenError::InvalidSpec(format!("column `{col_name}` invalid pattern: {e}"))
            })?;
        }
        ValueGen::OneOf { values } if values.is_empty() => {
            return Err(GenError::InvalidSpec(format!(
                "column `{col_name}`: OneOf requires at least one item"
            )));
        }
        ValueGen::WeightedCat { items } if items.is_empty() => {
            return Err(GenError::InvalidSpec(format!(
                "column `{col_name}`: WeightedCat requires at least one item"
            )));
        }
        ValueGen::CorpusField { corpus, .. } => {
            if crate::corpora::get_builtin_corpus(corpus).is_none() {
                return Err(GenError::UnknownCorpus {
                    corpus: corpus.clone(),
                });
            }
        }
        ValueGen::Guarded {
            inner,
            guard,
            max_attempts,
        } => {
            if *max_attempts == 0 || *max_attempts > HARD_MAX_GUARD_ATTEMPTS {
                return Err(GenError::InvalidSpec(format!(
                    "column `{col_name}`: max_attempts must be in 1..={HARD_MAX_GUARD_ATTEMPTS}"
                )));
            }
            validate_guard(col_name, guard)?;
            validate_value_gen(col_name, inner)?;
        }
        ValueGen::Nullable { inner, .. } => validate_value_gen(col_name, inner)?,
        ValueGen::WithCheckDigit { base, .. } | ValueGen::WithRocCheckDigit { base, .. } => {
            validate_value_gen(col_name, base)?;
        }
        ValueGen::Switch {
            cases, default_gen, ..
        } => {
            for (_, g) in cases {
                validate_value_gen(col_name, g)?;
            }
            validate_value_gen(col_name, default_gen)?;
        }
        _ => {}
    }
    Ok(())
}

fn validate_guard(col_name: &str, guard: &GuardSpec) -> Result<(), GenError> {
    match guard {
        GuardSpec::Regex { pattern } => {
            regex::Regex::new(pattern).map_err(|e| {
                GenError::InvalidSpec(format!("column `{col_name}` invalid guard regex: {e}"))
            })?;
        }
        GuardSpec::All { guards } | GuardSpec::Any { guards } => {
            for g in guards {
                validate_guard(col_name, g)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Errors returned while validating or executing a synthetic data generator.
#[derive(Debug, Error)]
pub enum GenError {
    #[error("invalid generator specification: {0}")]
    InvalidSpec(String),
    #[error("unknown static corpus `{corpus}`")]
    UnknownCorpus { corpus: String },
    #[error("cyclic column dependency detected involving `{column}`")]
    CyclicDependency { column: String },
    #[error("column `{column}` references unknown column `{referenced}`")]
    UnknownReferencedColumn { column: String, referenced: String },
    #[error("foreign key target `{table}.{column}` not found in synth registry")]
    UnknownForeignKeyTarget { table: String, column: String },
    #[error("validation guard exhausted after {attempts} attempts on column `{column}` at row {row_index}")]
    GuardExhausted {
        column: String,
        row_index: u64,
        attempts: u32,
    },
    #[error("custom Roc callback `{fn_name}` failed: {reason}")]
    CustomRocFailed { fn_name: String, reason: String },
}
