//! Deterministic, null-safe Surrogate Key & Payload Hash generators supporting both
//! greenfield cross-engine SHA-256 keys and legacy dataset adoption (`PassThrough`,
//! `DeterministicInt64`, `UuidV5`, `Md5Hex`).

use serde::{Deserialize, Serialize};

use crate::types::{Ident, SqlDialect, SqlError};

/// Pluggable Surrogate Key generation strategy.
///
/// Defaults to [`Self::Sha256Hex32`] for greenfield cross-engine parity while supporting
/// legacy adoption (`PassThrough`, `DeterministicInt64`, `UuidV5`, `Md5Hex`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "strategy", rename_all = "snake_case")]
pub enum SurrogateKeyStrategy {
    /// **Default**: 32-char lowercase SHA-256 hex digest over null-safe length-tagged inputs.
    #[default]
    Sha256Hex32,
    /// Full 64-char SHA-256 hex digest.
    Sha256Hex64,
    /// 32-char MD5 hex digest (for migrating existing `dbt_utils.generate_surrogate_key` tables).
    Md5Hex,
    /// Deterministic positive 63-bit integer derived from SHA-256 prefix (for legacy `BIGINT` SKs).
    DeterministicInt64,
    /// Deterministic RFC-4122-formatted UUID string derived from SHA-256 prefix.
    UuidV5,
    /// Adopt an existing warehouse surrogate key column untouched (e.g. `IDENTITY` / `SERIAL` / UUID).
    PassThrough { column: Ident },
}

impl SurrogateKeyStrategy {
    /// Parses a compact strategy name (`sha256_hex32`, `sha256_hex64`, `md5_hex`,
    /// `deterministic_int64`, `uuid_v5`, or `passthrough:<col>`).
    pub fn parse_short(raw: &str) -> Result<Self, SqlError> {
        let trimmed = raw.trim();
        if let Some(col) = trimmed.strip_prefix("passthrough:") {
            return Ok(Self::PassThrough {
                column: Ident::parse(col.trim())?,
            });
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "" | "sha256" | "sha256_hex32" | "hex32" => Ok(Self::Sha256Hex32),
            "sha256_hex64" | "hex64" => Ok(Self::Sha256Hex64),
            "md5" | "md5_hex" => Ok(Self::Md5Hex),
            "int64" | "bigint" | "deterministic_int64" => Ok(Self::DeterministicInt64),
            "uuid" | "uuid_v5" => Ok(Self::UuidV5),
            other => Err(SqlError::InvalidSpec(format!(
                "unsupported surrogate key strategy `{other}`"
            ))),
        }
    }
}

/// Builds a null-safe concatenated string expression distinguishing `NULL` (`'N:'`) from `''` (`'V:'`).
fn null_safe_concat_expr(
    cols: &[Ident],
    table_alias: Option<&str>,
    normalize_bk: bool,
    dialect: SqlDialect,
) -> String {
    let parts: Vec<String> = cols
        .iter()
        .map(|col| {
            let q = dialect.quote_ident(col);
            let col_ref = match table_alias {
                Some(a) if !a.is_empty() => format!("{a}.{q}"),
                _ => q,
            };
            let cast_str = match dialect {
                SqlDialect::Databricks => format!("CAST({col_ref} AS STRING)"),
                SqlDialect::DataFusion | SqlDialect::PostgreSql | SqlDialect::Snowflake => {
                    format!("CAST({col_ref} AS VARCHAR)")
                }
            };
            let val_expr = if normalize_bk {
                format!("UPPER(TRIM({cast_str}))")
            } else {
                cast_str
            };
            format!("COALESCE(CONCAT('V:', {val_expr}), 'N:')")
        })
        .collect();

    if parts.len() == 1 {
        parts[0].clone()
    } else {
        format!("CONCAT_WS('|', {})", parts.join(", "))
    }
}

fn sha256_hex_sql(inner_str_expr: &str, dialect: SqlDialect) -> String {
    match dialect {
        SqlDialect::DataFusion => format!("encode(sha256({inner_str_expr}), 'hex')"),
        SqlDialect::PostgreSql => format!("encode(digest({inner_str_expr}, 'sha256'), 'hex')"),
        SqlDialect::Databricks => format!("sha2({inner_str_expr}, 256)"),
        SqlDialect::Snowflake => format!("SHA2_HEX({inner_str_expr}, 256)"),
    }
}

fn md5_hex_sql(inner_str_expr: &str, dialect: SqlDialect) -> String {
    match dialect {
        SqlDialect::DataFusion | SqlDialect::PostgreSql | SqlDialect::Databricks => {
            format!("md5({inner_str_expr})")
        }
        SqlDialect::Snowflake => format!("MD5({inner_str_expr})"),
    }
}

/// Compiles a dialect-native SQL expression generating a surrogate key according to `strategy`.
pub fn compile_surrogate_key_expr(
    cols: &[Ident],
    table_alias: Option<&str>,
    strategy: &SurrogateKeyStrategy,
    normalize_bk: bool,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    if let SurrogateKeyStrategy::PassThrough { column } = strategy {
        let q = dialect.quote_ident(column);
        return Ok(match table_alias {
            Some(a) if !a.is_empty() => format!("{a}.{q}"),
            _ => q,
        });
    }
    if cols.is_empty() {
        return Err(SqlError::InvalidSpec(
            "surrogate key requires at least one column".to_owned(),
        ));
    }

    let concat = null_safe_concat_expr(cols, table_alias, normalize_bk, dialect);
    let expr = match strategy {
        SurrogateKeyStrategy::Sha256Hex32 => {
            format!("SUBSTR({}, 1, 32)", sha256_hex_sql(&concat, dialect))
        }
        SurrogateKeyStrategy::Sha256Hex64 => sha256_hex_sql(&concat, dialect),
        SurrogateKeyStrategy::Md5Hex => md5_hex_sql(&concat, dialect),
        SurrogateKeyStrategy::DeterministicInt64 => {
            let h = sha256_hex_sql(&concat, dialect);
            match dialect {
                SqlDialect::PostgreSql => {
                    format!("ABS(('x' || SUBSTR({h}, 1, 15))::bit(60)::bigint)")
                }
                SqlDialect::Databricks => format!("ABS(CONV(SUBSTR({h}, 1, 15), 16, 10))"),
                SqlDialect::Snowflake => format!("ABS(TO_NUMBER(SUBSTR({h}, 1, 15), 'XXXXXXXXXXXXXXX'))"),
                SqlDialect::DataFusion => {
                    format!("ABS(CAST(arrow_cast(SUBSTR({h}, 1, 15), 'Utf8') AS VARCHAR) IS NOT NULL)")
                }
            }
        }
        SurrogateKeyStrategy::UuidV5 => {
            let h = sha256_hex_sql(&concat, dialect);
            format!(
                "CONCAT(SUBSTR({h}, 1, 8), '-', SUBSTR({h}, 9, 4), '-5', SUBSTR({h}, 14, 3), '-a', SUBSTR({h}, 18, 3), '-', SUBSTR({h}, 21, 12))"
            )
        }
        SurrogateKeyStrategy::PassThrough { .. } => unreachable!(),
    };
    Ok(expr)
}

/// Compiles a dialect-native deterministic SHA-256 `payload_hash` expression over `tracked_cols`.
pub fn compile_payload_hash_expr(
    tracked_cols: &[Ident],
    table_alias: Option<&str>,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    if tracked_cols.is_empty() {
        return Err(SqlError::InvalidSpec(
            "payload_hash requires at least one tracked column".to_owned(),
        ));
    }
    let concat = null_safe_concat_expr(tracked_cols, table_alias, false, dialect);
    Ok(sha256_hex_sql(&concat, dialect))
}
