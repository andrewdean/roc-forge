//! Core validated newtypes, ADTs, SQL dialects, parameter bindings, and materialization specs
//! for `roc-forge-sql` ("parse, don't validate" & illegal states unrepresentable).

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::temporal::BitemporalSchema;

/// Errors produced by `roc-forge-sql` parsing, AST rewriting, model graph validation, or bitemporal compilation.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum SqlError {
    #[error("invalid SQL identifier `{0}`")]
    InvalidIdentifier(String),

    #[error("invalid model identifier `{0}`")]
    InvalidModelId(String),

    #[error("invalid parameter name `{0}`")]
    InvalidParamName(String),

    #[error("SQL parse error ({dialect}): {message}")]
    Parse { dialect: String, message: String },

    #[error("read-only SQL violation: statement kind `{0}` is not permitted without explicit DML/materialization")]
    ReadOnlyViolation(String),

    #[error("unbound SQL parameter `:{0}`")]
    UnboundParameter(String),

    #[error("empty list parameter `:{0}` is not allowed inside `IN (...)`")]
    EmptyListParameter(String),

    #[error("unknown model reference `ref.{0}`")]
    UnknownModelRef(String),

    #[error("duplicate model identifier `{0}`")]
    DuplicateModel(String),

    #[error("cyclic model dependency involving: {0}")]
    CyclicModelGraph(String),

    #[error("bitemporal invariant violation: {0}")]
    BitemporalInvariant(String),

    #[error("invalid SQL specification: {0}")]
    InvalidSpec(String),
}

/// Target SQL dialect for AST validation, identifier quoting, parameter rendering, and remote pushdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlDialect {
    #[default]
    DataFusion,
    PostgreSql,
    Databricks,
    Snowflake,
}

impl SqlDialect {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DataFusion => "datafusion",
            Self::PostgreSql => "postgresql",
            Self::Databricks => "databricks",
            Self::Snowflake => "snowflake",
        }
    }

    /// Parses a dialect string case-insensitively (`datafusion`, `postgres`/`postgresql`, `databricks`, `snowflake`).
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "datafusion" | "df" | "" => Ok(Self::DataFusion),
            "postgres" | "postgresql" | "pg" => Ok(Self::PostgreSql),
            "databricks" | "dbx" | "spark" => Ok(Self::Databricks),
            "snowflake" | "sf" => Ok(Self::Snowflake),
            other => Err(SqlError::InvalidSpec(format!(
                "unsupported SQL dialect `{other}`"
            ))),
        }
    }

    /// Quotes a validated identifier according to target dialect rules.
    #[must_use]
    pub fn quote_ident(self, ident: &Ident) -> String {
        match self {
            Self::Databricks => format!("`{}`", ident.as_str()),
            Self::DataFusion | Self::PostgreSql | Self::Snowflake => {
                format!("\"{}\"", ident.as_str())
            }
        }
    }
}

impl fmt::Display for SqlDialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated SQL identifier (`[A-Za-z_][A-Za-z0-9_]*`, max 128 chars).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Ident(String);

impl Ident {
    pub fn parse(raw: impl Into<String>) -> Result<Self, SqlError> {
        let s = raw.into();
        let mut bytes = s.bytes();
        let Some(first) = bytes.next() else {
            return Err(SqlError::InvalidIdentifier(s));
        };
        let valid_first = first.is_ascii_alphabetic() || first == b'_';
        let valid_rest = bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_first || !valid_rest || s.len() > 128 {
            return Err(SqlError::InvalidIdentifier(s));
        }
        Ok(Self(s))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Ident {
    type Error = SqlError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<Ident> for String {
    fn from(value: Ident) -> Self {
        value.0
    }
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated model identifier (`[a-zA-Z_][a-zA-Z0-9_]*`, max 96 chars).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelId(String);

impl ModelId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, SqlError> {
        let s = raw.into();
        let mut bytes = s.bytes();
        let Some(first) = bytes.next() else {
            return Err(SqlError::InvalidModelId(s));
        };
        if !(first.is_ascii_alphabetic() || first == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || s.len() > 96
        {
            return Err(SqlError::InvalidModelId(s));
        }
        Ok(Self(s))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ModelId {
    type Error = SqlError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<ModelId> for String {
    fn from(value: ModelId) -> Self {
        value.0
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated SQL parameter name (`[a-zA-Z_][a-zA-Z0-9_]*`, stripped of any leading `:`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ParamName(String);

impl ParamName {
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, SqlError> {
        let trimmed = raw.as_ref().trim().trim_start_matches(':').to_owned();
        let mut bytes = trimmed.bytes();
        let Some(first) = bytes.next() else {
            return Err(SqlError::InvalidParamName(trimmed));
        };
        if !(first.is_ascii_alphabetic() || first == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || trimmed.len() > 96
        {
            return Err(SqlError::InvalidParamName(trimmed));
        }
        Ok(Self(trimmed))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ParamName {
    type Error = SqlError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<ParamName> for String {
    fn from(value: ParamName) -> Self {
        value.0
    }
}

impl fmt::Display for ParamName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Logical table reference extracted directly from a `sqlparser` AST.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogicalTableRef {
    /// Reference to another Roc SQL model (`ref.<model_id>`).
    ModelRef { model_id: ModelId },
    /// Reference to a governed catalog source (`src.<catalog>.<schema>.<table>` or `src.<alias>`).
    SourceRef {
        catalog: String,
        schema: Option<String>,
        table: String,
    },
    /// Reference to an upstream Flow step's Arrow output (`step.<node_id>`).
    FlowStepRef { step_id: String },
    /// Physical or local CTE/table reference.
    Direct { parts: Vec<String> },
}

impl LogicalTableRef {
    /// Classifies an AST `ObjectName` part sequence into a typed [`LogicalTableRef`].
    #[must_use]
    pub fn from_object_parts(parts: &[String]) -> Self {
        let lowered: Vec<String> = parts
            .iter()
            .map(|p| p.trim_matches('"').trim_matches('`').to_owned())
            .collect();
        match lowered.as_slice() {
            [ns, model] if ns.eq_ignore_ascii_case("ref") => ModelId::parse(model.clone())
                .map_or_else(
                    |_| Self::Direct { parts: lowered },
                    |model_id| Self::ModelRef { model_id },
                ),
            [ns, step] if ns.eq_ignore_ascii_case("step") => Self::FlowStepRef {
                step_id: step.clone(),
            },
            [ns, catalog, schema, table] if ns.eq_ignore_ascii_case("src") => Self::SourceRef {
                catalog: catalog.clone(),
                schema: Some(schema.clone()),
                table: table.clone(),
            },
            [ns, catalog, table] if ns.eq_ignore_ascii_case("src") => Self::SourceRef {
                catalog: catalog.clone(),
                schema: None,
                table: table.clone(),
            },
            [ns, table] if ns.eq_ignore_ascii_case("src") => Self::SourceRef {
                catalog: "dxp".to_owned(),
                schema: None,
                table: table.clone(),
            },
            _ => Self::Direct { parts: lowered },
        }
    }

    #[must_use]
    pub fn canonical_key(&self) -> String {
        match self {
            Self::ModelRef { model_id } => format!("ref.{model_id}"),
            Self::FlowStepRef { step_id } => format!("step.{step_id}"),
            Self::SourceRef {
                catalog,
                schema: Some(s),
                table,
            } => format!("src.{catalog}.{s}.{table}"),
            Self::SourceRef {
                catalog,
                schema: None,
                table,
            } => format!("src.{catalog}.{table}"),
            Self::Direct { parts } => parts.join("."),
        }
    }
}

/// Strictly typed SQL parameter value bound at compile time (prevents SQL injection by construction).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum SqlParam {
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Str(String),
    Date(String),
    Timestamp(String),
    Decimal(String),
    StrList(Vec<String>),
    I64List(Vec<i64>),
}

impl SqlParam {
    /// Converts a `roc-forge-script` [`roc_forge_script::ScriptValue`] into a typed [`SqlParam`].
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_wrap)]
    pub fn from_script_value(val: &roc_forge_script::ScriptValue) -> Result<Self, SqlError> {
        use roc_forge_script::ScriptValue;
        match val {
            ScriptValue::Unit => Ok(Self::Null),
            ScriptValue::Bool(b) => Ok(Self::Bool(*b)),
            ScriptValue::I64(i) => Ok(Self::I64(*i)),
            ScriptValue::U64(u) => Ok(Self::I64(*u as i64)),
            ScriptValue::F64(f) => {
                if !f.is_finite() {
                    return Err(SqlError::InvalidSpec(
                        "non-finite float parameter is not allowed in SQL".to_owned(),
                    ));
                }
                Ok(Self::F64(*f))
            }
            ScriptValue::Str(s) => Ok(Self::Str(s.to_string())),
            ScriptValue::Tag { name, payload } => match (name.as_ref(), payload.first()) {
                ("SqlNull" | "None", _) => Ok(Self::Null),
                ("SqlBool", Some(ScriptValue::Bool(b))) => Ok(Self::Bool(*b)),
                ("SqlI64", Some(ScriptValue::I64(i))) => Ok(Self::I64(*i)),
                ("SqlI64", Some(ScriptValue::U64(u))) => Ok(Self::I64(*u as i64)),
                ("SqlF64", Some(ScriptValue::F64(f))) => Ok(Self::F64(*f)),
                ("SqlF64", Some(ScriptValue::I64(i))) => Ok(Self::F64(*i as f64)),
                ("SqlF64", Some(ScriptValue::U64(u))) => Ok(Self::F64(*u as f64)),
                ("SqlStr", Some(ScriptValue::Str(s))) => Ok(Self::Str(s.to_string())),
                ("SqlDate", Some(ScriptValue::Str(s))) => {
                    validate_iso_temporal(s, "date")?;
                    Ok(Self::Date(s.to_string()))
                }
                ("SqlTimestamp", Some(ScriptValue::Str(s))) => {
                    validate_iso_temporal(s, "timestamp")?;
                    Ok(Self::Timestamp(s.to_string()))
                }
                ("SqlDecimal", Some(ScriptValue::Str(s))) => {
                    validate_decimal_literal(s)?;
                    Ok(Self::Decimal(s.to_string()))
                }
                ("SqlStrList", Some(ScriptValue::List(items))) => {
                    let strs = items
                        .iter()
                        .map(|v| match v {
                            ScriptValue::Str(s) => Ok(s.to_string()),
                            other => Err(SqlError::InvalidSpec(format!(
                                "expected Str in SqlStrList, got {other:?}"
                            ))),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Self::StrList(strs))
                }
                ("SqlI64List", Some(ScriptValue::List(items))) => {
                    let ints = items
                        .iter()
                        .map(|v| match v {
                            ScriptValue::I64(i) => Ok(*i),
                            ScriptValue::U64(u) => Ok(*u as i64),
                            other => Err(SqlError::InvalidSpec(format!(
                                "expected Int in SqlI64List, got {other:?}"
                            ))),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Self::I64List(ints))
                }
                ("Some", Some(inner)) => Self::from_script_value(inner),
                _ => Err(SqlError::InvalidSpec(format!(
                    "unsupported tagged SQL parameter `{name}`"
                ))),
            },
            ScriptValue::List(items) => {
                if items.is_empty() {
                    return Ok(Self::StrList(Vec::new()));
                }
                if items
                    .iter()
                    .all(|v| matches!(v, ScriptValue::I64(_) | ScriptValue::U64(_)))
                {
                    let ints = items
                        .iter()
                        .filter_map(|v| match v {
                            ScriptValue::I64(i) => Some(*i),
                            ScriptValue::U64(u) => Some(*u as i64),
                            _ => None,
                        })
                        .collect();
                    Ok(Self::I64List(ints))
                } else {
                    let strs = items
                        .iter()
                        .map(|v| match v {
                            ScriptValue::Str(s) => Ok(s.to_string()),
                            ScriptValue::I64(i) => Ok(i.to_string()),
                            ScriptValue::U64(u) => Ok(u.to_string()),
                            other => Err(SqlError::InvalidSpec(format!(
                                "unsupported list element in SQL param: {other:?}"
                            ))),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Self::StrList(strs))
                }
            }
            other => Err(SqlError::InvalidSpec(format!(
                "unsupported SQL parameter value: {other:?}"
            ))),
        }
    }

    /// Safely renders this typed parameter as a dialect-valid SQL literal (escaping all quotes; zero injection).
    pub fn to_sql_literal(&self, dialect: SqlDialect, param_name: &str) -> Result<String, SqlError> {
        match self {
            Self::Null => Ok("NULL".to_owned()),
            Self::Bool(b) => Ok(if *b { "TRUE" } else { "FALSE" }.to_owned()),
            Self::I64(i) => Ok(i.to_string()),
            Self::F64(f) => {
                if !f.is_finite() {
                    return Err(SqlError::InvalidSpec(format!(
                        "non-finite float in parameter `:{param_name}`"
                    )));
                }
                let s = format!("{f}");
                if s.contains('.') || s.contains('e') || s.contains('E') {
                    Ok(s)
                } else {
                    Ok(format!("{s}.0"))
                }
            }
            Self::Str(s) => Ok(escape_sql_string(s)),
            Self::Date(d) => {
                validate_iso_temporal(d, "date")?;
                Ok(format!("DATE {}", escape_sql_string(d)))
            }
            Self::Timestamp(ts) => {
                validate_iso_temporal(ts, "timestamp")?;
                let kw = match dialect {
                    SqlDialect::PostgreSql => "TIMESTAMPTZ",
                    SqlDialect::DataFusion | SqlDialect::Databricks | SqlDialect::Snowflake => {
                        "TIMESTAMP"
                    }
                };
                Ok(format!("{kw} {}", escape_sql_string(ts)))
            }
            Self::Decimal(dec) => {
                validate_decimal_literal(dec)?;
                Ok(format!("CAST({} AS DECIMAL(38, 10))", escape_sql_string(dec)))
            }
            Self::StrList(items) => {
                if items.is_empty() {
                    return Err(SqlError::EmptyListParameter(param_name.to_owned()));
                }
                let joined = items
                    .iter()
                    .map(|s| escape_sql_string(s))
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(joined)
            }
            Self::I64List(items) => {
                if items.is_empty() {
                    return Err(SqlError::EmptyListParameter(param_name.to_owned()));
                }
                let joined = items
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(joined)
            }
        }
    }
}

/// Escapes a string literal using ANSI SQL doubled single-quotes (`' -> ''`).
#[must_use]
pub fn escape_sql_string(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "''"))
}

pub(crate) fn validate_iso_temporal(raw: &str, kind: &str) -> Result<(), SqlError> {
    let trimmed = raw.trim();
    let ok = !trimmed.is_empty()
        && trimmed.len() <= 40
        && trimmed.bytes().all(|b| {
            b.is_ascii_digit() || matches!(b, b'-' | b':' | b'T' | b' ' | b'.' | b'Z' | b'+')
        });
    if !ok {
        return Err(SqlError::InvalidSpec(format!(
            "invalid ISO {kind} literal `{raw}`"
        )));
    }
    Ok(())
}

fn validate_decimal_literal(raw: &str) -> Result<(), SqlError> {
    let trimmed = raw.trim();
    let ok = !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.'));
    if !ok {
        return Err(SqlError::InvalidSpec(format!(
            "invalid decimal literal `{raw}`"
        )));
    }
    Ok(())
}

/// Write-idempotency classification governing retry safety after network ambiguity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SqlMutationSafety {
    /// Strictly read-only query (`SELECT`/`WITH`/`EXPLAIN`) — always retryable.
    #[default]
    ReadOnly,
    /// Idempotent write (`WAP` branch, `CREATE OR REPLACE`, `MERGE`, `DeleteInsert`, `Bitemporal` WAP).
    IdempotentWrite,
    /// Non-idempotent append (`INSERT INTO` without dedup key) — never blindly retried after dispatch.
    NonIdempotentAppend,
}

impl SqlMutationSafety {
    #[must_use]
    pub const fn safe_to_resubmit_after_network_ambiguity(self) -> bool {
        matches!(self, Self::ReadOnly | Self::IdempotentWrite)
    }
}

/// Execution routing hint for a SQL node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPolicy {
    /// Automatically pushes down to a remote warehouse when all refs share one `ComputeDomainId`
    /// and no local `roc_*` UDFs are invoked; otherwise federates in `DataFusion`.
    #[default]
    AutoPushdown,
    /// Forces execution inside `DataFusion` (e.g., for local `roc_*` UDFs or Arrow output).
    ForceDataFusion,
    /// Forces full remote pushdown in the specified dialect (fails closed if incompatible).
    ForceRemote(SqlDialect),
    /// Dispatches as an independently schedulable partitioned Arrow Flight `DataFusion` task.
    DistributedFlight,
}

/// Schema evolution policy for incremental and medallion models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaEvolutionPolicy {
    /// Fail closed on any schema drift (default for regulated Gold tables).
    #[default]
    FailOnDrift,
    /// Allow additive new columns (typical for Bronze/Silver ingestion).
    AppendNewColumns,
    /// Synchronize target schema to match incoming columns (dev/sandbox convergence).
    SyncAllColumns,
}

/// Time-slice granularity for [`IncrementalStrategy::Microbatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicrobatchGranularity {
    Hour,
    #[default]
    Day,
    Month,
}

/// Incremental update strategy for [`Materialization::Incremental`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum IncrementalStrategy {
    Append,
    Merge {
        unique_key: Vec<Ident>,
        watermark_col: Option<Ident>,
        update_cols: Option<Vec<Ident>>,
    },
    DeleteInsert {
        partition_col: Ident,
    },
    Microbatch {
        event_time_col: Ident,
        batch_size: MicrobatchGranularity,
        #[serde(default)]
        lookback_days: u32,
        #[serde(default)]
        unique_key: Vec<Ident>,
        #[serde(default)]
        on_schema_change: SchemaEvolutionPolicy,
    },
}

/// Model materialization ADT (replaces dbt's string config + Jinja hooks).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Materialization {
    /// Zero-storage CTE inlined automatically into downstream models.
    #[default]
    Ephemeral,
    /// Logical view definition.
    View { target: String },
    /// Full refresh table (`CREATE OR REPLACE TABLE AS SELECT`).
    Table { target: String },
    /// Incremental table update with explicit strategy.
    Incremental {
        target: String,
        strategy: IncrementalStrategy,
    },
    /// Write-Audit-Publish staged table with branch isolation & atomic promotion.
    WapTable {
        target: String,
        branch_prefix: String,
    },
    /// First-class Bitemporal table with 4-case interval splitting & optional WAP.
    Bitemporal {
        target: String,
        schema: BitemporalSchema,
        wap_enabled: bool,
    },
    /// Offloaded indexed Parquet Materialized View served by `semantic-flight-svc`.
    ParquetProjection(Box<crate::projection::ParquetProjectionSpec>),
}

impl Materialization {
    #[must_use]
    pub const fn mutation_safety(&self) -> SqlMutationSafety {
        match self {
            Self::Ephemeral => SqlMutationSafety::ReadOnly,
            Self::Incremental {
                strategy: IncrementalStrategy::Append,
                ..
            } => SqlMutationSafety::NonIdempotentAppend,
            Self::View { .. }
            | Self::Table { .. }
            | Self::Incremental { .. }
            | Self::WapTable { .. }
            | Self::Bitemporal { .. }
            | Self::ParquetProjection(_) => SqlMutationSafety::IdempotentWrite,
        }
    }

    #[must_use]
    pub fn target_table(&self) -> Option<&str> {
        match self {
            Self::Ephemeral => None,
            Self::View { target }
            | Self::Table { target }
            | Self::Incremental { target, .. }
            | Self::WapTable { target, .. }
            | Self::Bitemporal { target, .. } => Some(target.as_str()),
            Self::ParquetProjection(spec) => Some(spec.target_namespace.as_str()),
        }
    }
}
