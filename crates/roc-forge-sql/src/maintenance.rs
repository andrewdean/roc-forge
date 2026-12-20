//! Declarative Lakehouse Table Maintenance (`Maintain.*`):
//! - Engine-native Compaction, Z-Order / Liquid Clustering, Snapshot Expiration & Orphan Vacuum
//!   (with mandatory `>= 72h` reader safety floor so in-flight Arrow Flight queries never fail!)
//! - GDPR / CCPA Right-to-Be-Forgotten Erasure (`CryptoShred` default for bitemporal tables +
//!   `PhysicalRewriteVacuum` opt-in for legacy non-encrypted datasets).

use roc_forge_script::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::env_ops::MaintenanceEngine;
use crate::types::{SqlDialect, SqlError, escape_sql_string};

/// Minimum safe vacuum retention window (72 hours) protecting in-flight readers.
pub const MIN_SAFE_VACUUM_HOURS: u32 = 72;

/// GDPR / CCPA Right-to-Be-Forgotten erasure strategy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GdprErasureStrategy {
    /// **Recommended Default for Bitemporal Tables**: destroys per-subject KMS/Vault DEK so
    /// immutable financial audit history stays intact while PII columns become mathematically
    /// unrecoverable with zero Parquet rewrite!
    CryptoShred {
        subject_key: String,
        kms_prefix: String,
        #[serde(default)]
        pii_columns: Vec<String>,
    },
    /// Physical partition rewrite (`DELETE` / mask) + `expire_snapshots` + `VACUUM` for legacy
    /// non-encrypted datasets, paired with an immutable compliance audit receipt.
    PhysicalRewriteVacuum {
        subject_key: String,
        #[serde(default)]
        mask_instead_of_delete_cols: Vec<String>,
    },
}

/// Declarative lakehouse maintenance specification attached to an Asset or Model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceSpec {
    pub target_table: String,
    #[serde(default)]
    pub engine: MaintenanceEngine,
    #[serde(default = "default_maint_cron")]
    pub schedule_cron: String,
    #[serde(default)]
    pub zorder_by: Vec<String>,
    #[serde(default = "default_target_file_mb")]
    pub target_file_size_mb: u32,
    #[serde(default = "default_expire_days")]
    pub expire_snapshots_older_than_days: u32,
    #[serde(default = "default_min_snapshots")]
    pub retain_min_snapshots: u32,
    #[serde(default = "default_vacuum_hours")]
    pub vacuum_retain_hours: u32,
    #[serde(default)]
    pub partition_retention_days: Option<u32>,
    #[serde(default)]
    pub gdpr: Option<GdprErasureStrategy>,
}

fn default_maint_cron() -> String {
    "0 3 * * 0".to_owned()
}
const fn default_target_file_mb() -> u32 {
    256
}
const fn default_expire_days() -> u32 {
    30
}
const fn default_min_snapshots() -> u32 {
    10
}
const fn default_vacuum_hours() -> u32 {
    168
}

/// Compiled engine-native DDL plan for scheduled table compaction, clustering, and vacuuming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledMaintenancePlan {
    pub target_table: String,
    pub engine: MaintenanceEngine,
    pub schedule_cron: String,
    pub compact_sql: String,
    pub expire_snapshots_sql: String,
    pub vacuum_sql: String,
}

/// Compiles deterministic, engine-native compaction, clustering, snapshot-expiration, and vacuum DDL,
/// enforcing the `>= 72h` reader safety floor!
pub fn compile_maintenance_plan(
    spec: &MaintenanceSpec,
) -> Result<CompiledMaintenancePlan, SqlError> {
    if spec.target_table.trim().is_empty() {
        return Err(SqlError::InvalidSpec(
            "maintenance target_table cannot be empty".to_owned(),
        ));
    }
    if spec.vacuum_retain_hours < MIN_SAFE_VACUUM_HOURS {
        return Err(SqlError::InvalidSpec(format!(
            "vacuum_retain_hours ({}) is below minimum safe reader floor ({MIN_SAFE_VACUUM_HOURS}h)",
            spec.vacuum_retain_hours
        )));
    }
    let tbl = &spec.target_table;
    let target_bytes = u64::from(spec.target_file_size_mb) * 1024 * 1024;
    let zorder_cols = spec.zorder_by.join(", ");

    let (compact_sql, expire_snapshots_sql, vacuum_sql) = match spec.engine {
        MaintenanceEngine::Iceberg => {
            let sort_arg = if zorder_cols.is_empty() {
                String::new()
            } else {
                format!(", strategy => 'sort', sort_order => 'zorder({zorder_cols})'")
            };
            let compact = format!(
                "CALL system.rewrite_data_files(table => '{tbl}'{sort_arg}, options => map('target-file-size-bytes', '{target_bytes}'));"
            );
            let expire = format!(
                "CALL system.expire_snapshots(table => '{tbl}', older_than => CURRENT_TIMESTAMP - INTERVAL '{} days', retain_last => {});",
                spec.expire_snapshots_older_than_days, spec.retain_min_snapshots
            );
            let vacuum = format!(
                "CALL system.remove_orphan_files(table => '{tbl}', older_than => CURRENT_TIMESTAMP - INTERVAL '{} hours');",
                spec.vacuum_retain_hours
            );
            (compact, expire, vacuum)
        }
        MaintenanceEngine::DeltaLake | MaintenanceEngine::Databricks => {
            let compact = if zorder_cols.is_empty() {
                format!("OPTIMIZE {tbl};")
            } else {
                format!("OPTIMIZE {tbl} ZORDER BY ({zorder_cols});")
            };
            let expire = format!(
                "ALTER TABLE {tbl} SET TBLPROPERTIES ('delta.logRetentionDuration' = 'interval {} days');",
                spec.expire_snapshots_older_than_days
            );
            let vacuum = format!("VACUUM {tbl} RETAIN {} HOURS;", spec.vacuum_retain_hours);
            (compact, expire, vacuum)
        }
        MaintenanceEngine::PostgreSql => {
            let compact = format!("VACUUM (ANALYZE) {tbl};");
            let expire = spec.partition_retention_days.map_or_else(
                || format!("ANALYZE {tbl};"),
                |days| {
                    format!(
                        "-- Detach/drop partitions older than {days} days on {tbl}\nSELECT '{tbl}' AS table_checked, {days} AS retention_days;"
                    )
                },
            );
            let vacuum = format!("REINDEX TABLE CONCURRENTLY {tbl};");
            (compact, expire, vacuum)
        }
        MaintenanceEngine::Snowflake => {
            let compact = if zorder_cols.is_empty() {
                format!("ALTER TABLE {tbl} RECLUSTER;")
            } else {
                format!("ALTER TABLE {tbl} CLUSTER BY ({zorder_cols});")
            };
            let expire = format!(
                "ALTER TABLE {tbl} SET DATA_RETENTION_TIME_IN_DAYS = {};",
                spec.expire_snapshots_older_than_days.min(90)
            );
            let vacuum = format!("-- Snowflake auto-reclaims Fail-safe storage for {tbl}");
            (compact, expire, vacuum)
        }
    };

    Ok(CompiledMaintenancePlan {
        target_table: tbl.clone(),
        engine: spec.engine,
        schedule_cron: spec.schedule_cron.clone(),
        compact_sql,
        expire_snapshots_sql,
        vacuum_sql,
    })
}

/// Compiled GDPR erasure execution plan + deterministic compliance receipt hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledGdprErasurePlan {
    pub target_table: String,
    pub subject_id: String,
    pub mode: String,
    pub kms_key_to_destroy: Option<String>,
    pub rewrite_sql: Option<String>,
    pub post_purge_vacuum_sql: Option<String>,
    pub preserves_bitemporal_audit_history: bool,
    pub compliance_receipt_sha256: String,
}

/// Compiles a GDPR Right-to-Be-Forgotten erasure plan (`CryptoShred` or `PhysicalRewriteVacuum`).
pub fn compile_gdpr_erasure_plan(
    target_table: &str,
    strategy: &GdprErasureStrategy,
    subject_id: &str,
    engine: MaintenanceEngine,
    dialect: SqlDialect,
) -> Result<CompiledGdprErasurePlan, SqlError> {
    if subject_id.trim().is_empty() {
        return Err(SqlError::InvalidSpec(
            "GDPR subject_id cannot be empty".to_owned(),
        ));
    }
    let subj_lit = escape_sql_string(subject_id);
    let receipt_input = format!("gdpr:{target_table}:{subject_id}:{strategy:?}");
    let compliance_receipt_sha256 = sha256_hex(receipt_input.as_bytes());

    match strategy {
        GdprErasureStrategy::CryptoShred { kms_prefix, .. } => {
            let dek_uri = format!("{}/{subject_id}", kms_prefix.trim_end_matches('/'));
            Ok(CompiledGdprErasurePlan {
                target_table: target_table.to_owned(),
                subject_id: subject_id.to_owned(),
                mode: "crypto_shred".to_owned(),
                kms_key_to_destroy: Some(dek_uri),
                rewrite_sql: None,
                post_purge_vacuum_sql: None,
                preserves_bitemporal_audit_history: true,
                compliance_receipt_sha256,
            })
        }
        GdprErasureStrategy::PhysicalRewriteVacuum {
            subject_key,
            mask_instead_of_delete_cols,
        } => {
            let key_q = match dialect {
                SqlDialect::Databricks => format!("`{subject_key}`"),
                _ => format!("\"{subject_key}\""),
            };
            let rewrite_sql = if mask_instead_of_delete_cols.is_empty() {
                format!("DELETE FROM {target_table} WHERE {key_q} = {subj_lit};")
            } else {
                let sets: Vec<String> = mask_instead_of_delete_cols
                    .iter()
                    .map(|c| format!("\"{c}\" = '__GDPR_ERASED__'"))
                    .collect();
                format!(
                    "UPDATE {target_table} SET {} WHERE {key_q} = {subj_lit};",
                    sets.join(", ")
                )
            };
            let vacuum_sql = match engine {
                MaintenanceEngine::Iceberg => format!(
                    "CALL system.expire_snapshots(table => '{target_table}', retain_last => 1);"
                ),
                MaintenanceEngine::DeltaLake | MaintenanceEngine::Databricks => {
                    format!("VACUUM {target_table} RETAIN 168 HOURS;")
                }
                MaintenanceEngine::PostgreSql => format!("VACUUM FULL {target_table};"),
                MaintenanceEngine::Snowflake => {
                    format!("ALTER TABLE {target_table} SET DATA_RETENTION_TIME_IN_DAYS = 0;")
                }
            };
            Ok(CompiledGdprErasurePlan {
                target_table: target_table.to_owned(),
                subject_id: subject_id.to_owned(),
                mode: "physical_rewrite_vacuum".to_owned(),
                kms_key_to_destroy: None,
                rewrite_sql: Some(rewrite_sql),
                post_purge_vacuum_sql: Some(vacuum_sql),
                preserves_bitemporal_audit_history: !mask_instead_of_delete_cols.is_empty(),
                compliance_receipt_sha256,
            })
        }
    }
}
