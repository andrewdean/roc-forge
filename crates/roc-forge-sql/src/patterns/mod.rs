//! Reusable Data Engineering Pattern Compilers for `roc-forge-sql`:
//! - [`surrogate_key`]: Pluggable deterministic & legacy-adoption surrogate keys (`Sha256Hex32`, `PassThrough`, `DeterministicInt64`, `UuidV5`, `Md5Hex`)
//! - [`scd`]: SCD Types 0, 1, 2 (Bitemporal default + `ValidTimeOnly` legacy adoption), 3 & 6 hybrid
//! - [`kimball`]: Date/Trading Spine, Role-Playing Views, Junk Dims, Star/Snowflake Facts, Bridge Tables
//! - [`cdc`]: Debezium, Delta CDF, and Snowflake Stream normalization & deduplication
//! - [`incremental`]: Microbatch window planner & dialect-native `MERGE INTO`
//! - [`medallion`]: Bronze / Silver / Gold builders & compile-time layer boundary enforcement
//! - [`data_vault`]: Full Data Vault 2.0 suite (Stage Hashes, Hub, Link, Satellite, PIT, Bridge, Kimball Mart projection)
//! - [`semantic`]: Declarative Roc `Semantic.*` IR bound to `ModelDef` -> `dxp-domain` JSON + `MetricFlow` YAML

pub mod cdc;
pub mod data_vault;
pub mod incremental;
pub mod kimball;
pub mod medallion;
pub mod scd;
pub mod semantic;
pub mod surrogate_key;

pub use cdc::{
    CdcDeleteMode, CdcMode, CdcNormalizeSpec, CdcSourceFormat, compile_cdc_normalize_model,
};
pub use data_vault::{
    DvBridgeHop, DvBridgeSpec, DvHashKeyDef, DvHubSpec, DvLinkSpec, DvMartSatProjection,
    DvPitSatRef, DvPitSpec, DvSatelliteSpec, DvStageHashesSpec, DvToKimballDimSpec,
    compile_dv_bridge_model, compile_dv_hub_model, compile_dv_link_model, compile_dv_pit_model,
    compile_dv_satellite_model, compile_dv_stage_hashes_model, compile_dv_to_kimball_dim_model,
};
pub use incremental::{MicrobatchWindow, compile_incremental_merge_sql, plan_microbatch_windows};
pub use kimball::{
    BridgeTableSpec, DateSpineSpec, DimLookupSpec, DimTemporalJoin, JunkDimSpec, KimballFactSpec,
    LateDimPolicy, compile_bridge_table_model, compile_date_spine_model, compile_junk_dim_model,
    compile_kimball_fact_model, compile_late_dim_stub_models, compile_role_playing_view,
    nyse_holidays_for_range,
};
pub use medallion::{
    BronzeModelSpec, CuratedLayerSpec, MedallionLayer, compile_bronze_model,
    compile_curated_medallion_model, validate_medallion_boundaries,
};
pub use scd::{
    CompiledPatternModel, ScdDimensionSpec, ScdIncrementalDiffPlan, ScdTemporality, ScdType1Spec,
    ScdType3Pair, compile_scd_dimension_model, compile_scd_type1_model,
    compile_scd2_incremental_diff_sql,
};
pub use semantic::{
    CompiledSemanticBundle, SavedQueryExportSpec, SemanticBundleSpec, SemanticEntitySpec,
    SemanticFkSpec, SemanticMetricSpec, SemanticSavedQuerySpec, SemanticValidityWindowSpec,
    compile_semantic_bundle, parse_metricflow_yaml, render_metricflow_yaml,
};
pub use surrogate_key::{
    SurrogateKeyStrategy, compile_payload_hash_expr, compile_surrogate_key_expr,
};
