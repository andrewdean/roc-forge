//! Zero-Copy Multi-Environment Promotion (`dev` / `pr_<id>` ← `prod`), `profiles.toml` parsing,
//! and Table Maintenance / Compaction / Retention / GDPR Purge SQL compilers across `DataFusion`,
//! Iceberg, Delta Lake, Databricks, Snowflake, and `PostgreSQL`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{Ident, SqlDialect, SqlError, escape_sql_string};

// ---------------------------------------------------------------------------
// 1. Multi-Env Connection Profiles (`profiles.toml`) & Zero-Copy PR Sandboxes
// ---------------------------------------------------------------------------

/// One named environment profile (`dev`, `staging`, `prod`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvProfile {
    pub name: String,
    pub dialect: SqlDialect,
    pub catalog: String,
    pub schema_prefix: String,
    /// Optional secret reference (e.g. `env:SNOWFLAKE_TOKEN` or `vault://secret/dxp/prod`).
    #[serde(default)]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub zero_copy_clone_from: Option<String>,
}

/// Complete multi-environment profiles configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilesConfig {
    pub default_env: String,
    pub envs: BTreeMap<String, EnvProfile>,
}

/// Parses a lightweight `profiles.toml` file (zero external TOML dependency).
pub fn parse_profiles_toml(toml_text: &str) -> Result<ProfilesConfig, SqlError> {
    let mut default_env = "dev".to_owned();
    let mut envs: BTreeMap<String, EnvProfile> = BTreeMap::new();
    let mut current_env: Option<String> = None;

    for raw in toml_text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            if let Some(env_name) = section.strip_prefix("envs.") {
                let name = env_name.trim().to_owned();
                envs.entry(name.clone()).or_insert_with(|| EnvProfile {
                    name: name.clone(),
                    dialect: SqlDialect::DataFusion,
                    catalog: "dxp".to_owned(),
                    schema_prefix: format!("{name}_"),
                    credential_ref: None,
                    zero_copy_clone_from: None,
                });
                current_env = Some(name);
            } else {
                current_env = None;
            }
            continue;
        }
        if let Some((k_raw, v_raw)) = line.split_once('=') {
            let k = k_raw.trim();
            let v = v_raw.trim().trim_matches(|c| c == '"' || c == '\'');
            if let Some(env_name) = &current_env {
                if let Some(prof) = envs.get_mut(env_name) {
                    match k {
                        "dialect" => prof.dialect = SqlDialect::parse(v)?,
                        "catalog" => v.clone_into(&mut prof.catalog),
                        "schema_prefix" => v.clone_into(&mut prof.schema_prefix),
                        "credential_ref" => prof.credential_ref = Some(v.to_owned()),
                        "zero_copy_clone_from" => prof.zero_copy_clone_from = Some(v.to_owned()),
                        _ => {}
                    }
                }
            } else if k == "default_env" {
                v.clone_into(&mut default_env);
            }
        }
    }

    if envs.is_empty() {
        return Err(SqlError::InvalidSpec(
            "profiles.toml must declare at least one `[envs.<name>]` section".to_owned(),
        ));
    }
    for (env_name, prof) in &envs {
        if let Some(cred) = &prof.credential_ref {
            let valid_scheme = cred.starts_with("env:")
                || cred.starts_with("env://")
                || cred.starts_with("vault://")
                || cred.starts_with("aws-sm://")
                || cred.starts_with("gcp-sm://")
                || cred.starts_with("k8s-secret://");
            if !valid_scheme {
                return Err(SqlError::InvalidSpec(format!(
                    "profile `{env_name}` credential_ref must use a secret reference scheme (`env://`, `vault://`, `aws-sm://`, `gcp-sm://`, `k8s-secret://`) — plaintext credentials are forbidden"
                )));
            }
        }
    }
    Ok(ProfilesConfig { default_env, envs })
}

/// Target engine for zero-copy PR / dev environment cloning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloneEngine {
    IcebergBranch,
    DeltaShallowClone,
    DatabricksShallowClone,
    SnowflakeZeroCopyClone,
    PostgresSchemaCopy,
}

/// Zero-copy PR sandbox clone & teardown DDL plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSandboxPlan {
    pub engine: CloneEngine,
    pub source_table: String,
    pub sandbox_table: String,
    pub clone_ddl: String,
    pub teardown_ddl: String,
}

/// Compiles zero-copy PR/dev sandbox clone + cleanup DDL from a production table.
#[must_use]
pub fn compile_env_clone_ddl(
    engine: CloneEngine,
    source_table: &str,
    sandbox_id: &str,
) -> EnvSandboxPlan {
    let safe_id: String = sandbox_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    match engine {
        CloneEngine::IcebergBranch => {
            let branch = format!("sandbox_{safe_id}");
            EnvSandboxPlan {
                engine,
                source_table: source_table.to_owned(),
                sandbox_table: format!("{source_table}.branch_{branch}"),
                clone_ddl: format!(
                    "ALTER TABLE {source_table} CREATE OR REPLACE BRANCH {branch} RETAIN 3 DAYS;"
                ),
                teardown_ddl: format!(
                    "ALTER TABLE {source_table} DROP BRANCH IF EXISTS {branch};"
                ),
            }
        }
        CloneEngine::DeltaShallowClone | CloneEngine::DatabricksShallowClone => {
            let dst = format!("{source_table}__sandbox_{safe_id}");
            EnvSandboxPlan {
                engine,
                source_table: source_table.to_owned(),
                sandbox_table: dst.clone(),
                clone_ddl: format!(
                    "CREATE OR REPLACE TABLE {dst} SHALLOW CLONE {source_table};"
                ),
                teardown_ddl: format!("DROP TABLE IF EXISTS {dst};"),
            }
        }
        CloneEngine::SnowflakeZeroCopyClone => {
            let dst = format!("{source_table}__sandbox_{safe_id}");
            EnvSandboxPlan {
                engine,
                source_table: source_table.to_owned(),
                sandbox_table: dst.clone(),
                clone_ddl: format!(
                    "CREATE OR REPLACE TRANSIENT TABLE {dst} CLONE {source_table};"
                ),
                teardown_ddl: format!("DROP TABLE IF EXISTS {dst};"),
            }
        }
        CloneEngine::PostgresSchemaCopy => {
            let dst = format!("{source_table}__sandbox_{safe_id}");
            EnvSandboxPlan {
                engine,
                source_table: source_table.to_owned(),
                sandbox_table: dst.clone(),
                clone_ddl: format!(
                    "CREATE TABLE IF NOT EXISTS {dst} (LIKE {source_table} INCLUDING ALL);"
                ),
                teardown_ddl: format!("DROP TABLE IF EXISTS {dst};"),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Table Maintenance: Compaction, Snapshot Retention & GDPR Right-to-Erasure
// ---------------------------------------------------------------------------

/// Target storage engine for table maintenance & GDPR lifecycle DDL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceEngine {
    #[default]
    Iceberg,
    DeltaLake,
    Databricks,
    Snowflake,
    PostgreSql,
}

impl MaintenanceEngine {
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "iceberg" | "iceberg_branch" => Ok(Self::Iceberg),
            "delta" | "delta_lake" | "delta_lake_swap" => Ok(Self::DeltaLake),
            "databricks" | "databricks_clone_swap" => Ok(Self::Databricks),
            "postgres" | "postgresql" | "postgres_shadow_swap" => Ok(Self::PostgreSql),
            "snowflake" | "snowflake_table_swap" => Ok(Self::Snowflake),
            other => Err(SqlError::InvalidSpec(format!(
                "unknown maintenance engine `{other}`"
            ))),
        }
    }
}

/// Generated table compaction, clustering/Z-order, and snapshot/orphan cleanup SQL bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableMaintenancePlan {
    pub engine: MaintenanceEngine,
    pub table: String,
    pub compaction_sql: String,
    pub retention_sql: String,
    pub orphan_cleanup_sql: Option<String>,
}

/// Compiles dialect-native compaction (`OPTIMIZE`/`ZORDER`, Iceberg `rewrite_data_files`,
/// Snowflake clustering, Postgres `VACUUM ANALYZE`) + snapshot expiration / orphan cleanup SQL.
#[must_use]
pub fn compile_table_maintenance_plan(
    engine: MaintenanceEngine,
    table: &str,
    cluster_cols: &[Ident],
    retain_hours: u32,
) -> TableMaintenancePlan {
    let cols_csv = cluster_cols
        .iter()
        .map(Ident::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match engine {
        MaintenanceEngine::Iceberg => {
            let sort_arg = if cols_csv.is_empty() {
                String::new()
            } else {
                format!(", strategy => 'sort', sort_order => '{cols_csv}'")
            };
            TableMaintenancePlan {
                engine,
                table: table.to_owned(),
                compaction_sql: format!(
                    "CALL system.rewrite_data_files(table => '{table}'{sort_arg});"
                ),
                retention_sql: format!(
                    "CALL system.expire_snapshots(table => '{table}', older_than => TIMESTAMPADD(HOUR, -{retain_hours}, CURRENT_TIMESTAMP), retain_last => 5);"
                ),
                orphan_cleanup_sql: Some(format!(
                    "CALL system.remove_orphan_files(table => '{table}', older_than => TIMESTAMPADD(HOUR, -{retain_hours}, CURRENT_TIMESTAMP));"
                )),
            }
        }
        MaintenanceEngine::DeltaLake | MaintenanceEngine::Databricks => {
            let z_clause = if cols_csv.is_empty() {
                String::new()
            } else {
                format!(" ZORDER BY ({cols_csv})")
            };
            TableMaintenancePlan {
                engine,
                table: table.to_owned(),
                compaction_sql: format!("OPTIMIZE {table}{z_clause};"),
                retention_sql: format!("VACUUM {table} RETAIN {retain_hours} HOURS;"),
                orphan_cleanup_sql: None,
            }
        }
        MaintenanceEngine::Snowflake => {
            let comp = if cols_csv.is_empty() {
                format!("ALTER TABLE {table} RESUME RECLUSTER;")
            } else {
                format!("ALTER TABLE {table} CLUSTER BY ({cols_csv});")
            };
            let days = (retain_hours / 24).max(1);
            TableMaintenancePlan {
                engine,
                table: table.to_owned(),
                compaction_sql: comp,
                retention_sql: format!(
                    "ALTER TABLE {table} SET DATA_RETENTION_TIME_IN_DAYS = {days};"
                ),
                orphan_cleanup_sql: None,
            }
        }
        MaintenanceEngine::PostgreSql => TableMaintenancePlan {
            engine,
            table: table.to_owned(),
            compaction_sql: format!("VACUUM (ANALYZE) {table};"),
            retention_sql: format!("ANALYZE {table};"),
            orphan_cleanup_sql: None,
        },
    }
}

/// Generated GDPR Right-to-Erasure / Partition Purge plan with physical rewrite & verification SQL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GdprPurgePlan {
    pub engine: MaintenanceEngine,
    pub table: String,
    pub subject_column: String,
    pub delete_sql: String,
    pub physical_purge_sql: String,
    pub verify_zero_rows_sql: String,
}

/// Compiles a deterministic GDPR erasure / subject purge workflow across all 5 engines:
/// 1. Logical deletion (`DELETE FROM <table> WHERE <subject_col> = '<id>'`),
/// 2. Physical rewrite / vacuum removing purged rows from old snapshots/files,
/// 3. Verification query confirming `remaining_rows == 0`.
pub fn compile_gdpr_purge_plan(
    engine: MaintenanceEngine,
    table: &str,
    subject_col: &Ident,
    subject_id: &str,
) -> Result<GdprPurgePlan, SqlError> {
    if subject_id.trim().is_empty() {
        return Err(SqlError::InvalidSpec(
            "GDPR subject_id cannot be empty".to_owned(),
        ));
    }
    let lit = escape_sql_string(subject_id);
    let col = subject_col.as_str();
    let delete_sql = format!("DELETE FROM {table} WHERE \"{col}\" = {lit};");
    let physical_purge_sql = match engine {
        MaintenanceEngine::Iceberg => format!(
            "CALL system.rewrite_data_files(table => '{table}');\n\
             CALL system.expire_snapshots(table => '{table}', retain_last => 1);"
        ),
        MaintenanceEngine::DeltaLake | MaintenanceEngine::Databricks => {
            format!("OPTIMIZE {table};\nVACUUM {table} RETAIN 0 HOURS;")
        }
        MaintenanceEngine::Snowflake => {
            format!("ALTER TABLE {table} SET DATA_RETENTION_TIME_IN_DAYS = 0;")
        }
        MaintenanceEngine::PostgreSql => format!("VACUUM (FULL, ANALYZE) {table};"),
    };
    let verify_zero_rows_sql =
        format!("SELECT COUNT(*) AS remaining_rows FROM {table} WHERE \"{col}\" = {lit};");

    Ok(GdprPurgePlan {
        engine,
        table: table.to_owned(),
        subject_column: col.to_owned(),
        delete_sql,
        physical_purge_sql,
        verify_zero_rows_sql,
    })
}
