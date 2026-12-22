//! `roc-forge-sql`: Jinja-free, pure-Rust typed SQL AST compiler, CTE & Relational DSL (`Rel.*`),
//! dbt-free Model DAG validator, fused SQL DQ check compiler, and first-class Bitemporal engine.

#![forbid(unsafe_code)]

pub mod calendar;
pub mod compiler;
pub mod connector;
pub mod env_ops;
pub mod lifecycle;
pub mod lineage;
pub mod maintenance;
pub mod model;
pub mod orchestrate;
pub mod patterns;
pub mod projection;
pub mod rel;
pub mod rights;
pub mod temporal;
pub mod types;
pub mod unit_test;
pub mod unstructured;

pub use calendar::{
    BuiltInCalendar, CalendarDefinition, CalendarExpr, CalendarOverride, CalendarOverrideAction,
    CalendarRegistry, CalendarScope, ClosureType, CompositeDayStatus, DayStatusSource,
    MarketDayStatus, MarketSessionKind, RollConvention, SecurityDayContext, SecurityHalt,
    SecurityHaltType, SecurityIdKind, SimpleDate,
};
pub use compiler::{
    CompiledSqlPlan, CompiledTableProvenance, CteSpec, ExtractedSqlRefs, SqlCompileContext,
    SqlQuerySpec, compile_sql_query, extract_sql_refs, parse_single_statement,
};
pub use connector::{
    AirflowToPorticoMigrationPlan, ConnectorSpec, ContractDriftFinding, ContractDriftKind,
    ContractProposalStage, ExternalProvider, ExternalRateProfile, OperationalTwinPolicy, SyncMode,
    WatermarkStrategy, WebhookVerifySpec, validate_secret_ref,
};
pub use env_ops::{
    CloneEngine, EnvProfile, EnvSandboxPlan, GdprPurgePlan, MaintenanceEngine, ProfilesConfig,
    TableMaintenancePlan, compile_env_clone_ddl, compile_gdpr_purge_plan,
    compile_table_maintenance_plan, parse_profiles_toml,
};
pub use unit_test::{
    CompiledUnitTestSql, SqlMockFixture, SqlRowMismatch, SqlUnitTestOutcome, SqlUnitTestSpec,
    compile_unit_test_sql, diff_expected_rows,
};
pub use lifecycle::{
    CompiledSeedModel, DagSelectionOptions, FreshnessReport, FreshnessStatus, ModelSelector,
    SeedColumnSpec, SeedDef, SelectedDagPlan, SourceFreshnessSpec, compile_seed_model,
    compile_source_freshness_sql, evaluate_freshness_sla, export_model_to_odcs_json,
    select_dag_subset,
};
pub use lineage::{
    ColumnLineageEdge, ColumnRef, DagColumnLineage, ImpactAnalysisReport, ImpactedColumn,
    ModelColumnLineage, analyze_column_impact, extract_dag_column_lineage,
    extract_spec_column_lineage, extract_sql_column_lineage,
};
pub use maintenance::{
    CompiledGdprErasurePlan, CompiledMaintenancePlan, GdprErasureStrategy, MIN_SAFE_VACUUM_HOURS,
    MaintenanceSpec, compile_gdpr_erasure_plan, compile_maintenance_plan,
};
pub use model::{
    ModelDef, SqlCheckSeverity, SqlCheckSpec, ValidatedModelDag, compile_bitemporal_invariants_sql,
    compile_fused_dq_sql,
};
pub use orchestrate::{
    ArrivalProcessingMode, AssetKind, AssetSpec, DependencyExpr, DqExecutionMode, EagerSubsetStage,
    ExpectedArrivalSpec, LateCarryForwardReconcile, LateDataPolicy, ModelUnitTestSpec,
    OobCompensationStrategy, PartitionKey, PartitionMapping, PartitionScheme, RestatementPolicy,
    StreamPipelineSpec, StreamWindowSpec, TriggerSpec, ValidatedAssetGraph, validate_asset_graph,
};
pub use projection::{
    AccelerationPolicy, BloomFilterColumnSpec, ClusteringStrategy, CoverageSpec, HedgeDelay,
    ParquetLayoutSpec, ParquetProjectionSpec, ProjectionId, ProjectionSecuritySpec,
    RaceWinnerCriterion, ReadThroughSpec, RollingWindowSpec, SidecarIndexSpec, WindowCompleteness,
};
pub use rel::{RelAgg, RelAsOfJoin, RelBinOp, RelExpr, RelOrder, RelPlan, RelSource};
pub use rights::{
    ApprovalGate, AttributionSurface, CommercialEconomics, ComposedDerivedPolicy, CostTier,
    DeprecationNotifyChannel, DerivedWorksPolicy, GrantMode, KmsCmkStrategy, LegalHoldAccessMode,
    LegalHoldScope, LegalHoldSpec, LicenseBasis, MigrationOption, MigrationTopology,
    NonRenewalNotice, PepTarget, PolicyLifecycleStatus, PolicyObligation, ProvenanceEnvelope,
    RetentionAndShreddingPolicy, RightsPolicyIr, TerminationAction, UsageRightsMatrix,
    bloomberg_dlplus_template, compose_policy_lattice, lseg_ticks_template,
    morningstar_research_template, sec_edgar_public_template,
};
pub use unstructured::{
    BudgetGuard, CatalogProductSpec, ChunkingPolicy, DeliveryChannel, DetonationProfile,
    DistributionSpec, LatencyTier, SecurityDomain, UnstructuredIngestSpec, UnstructuredSourceKind,
};
pub use temporal::{
    BITEMPORAL_INFINITY_TS, BitemporalDiffKind, BitemporalRow, BitemporalSchema, BitemporalSlice,
    BitemporalSplitOutcome, BitemporalWriteMode, IncomingBitemporalAssertion, SystemTimeSpec,
    ValidTimeSpec, apply_bitemporal_writes, compile_align_join_sql, compile_as_of_join_condition,
    compile_audit_log_sql, compile_bitemporal_predicate, compile_diff_belief_sql,
    compile_diff_valid_sql, compile_postgres_bitemporal_exclusion_ddl, compute_payload_hash,
    verify_active_non_overlapping,
};
pub use types::{
    ExecutionPolicy, Ident, IncrementalStrategy, LogicalTableRef, Materialization,
    MicrobatchGranularity, ModelId, ParamName, SchemaEvolutionPolicy, SqlDialect, SqlError,
    SqlMutationSafety, SqlParam, escape_sql_string,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    #[test]
    fn parameterized_sql_cte_and_injection_guard_compile_cleanly() {
        let cte_sec = SqlQuerySpec::new(
            "SELECT cusip, sector FROM src.pg_ref.master.security_master WHERE effective_from <= :as_of",
        )
        .bind("as_of", SqlParam::Date("2026-12-18".to_owned()))
        .expect("bind");

        // Untrusted string containing SQL injection attempt gets safely escaped!
        let main_q = SqlQuerySpec::new(
            "SELECT t.desk, SUM(t.notional) AS total_usd \
             FROM ref.stg_trades t \
             JOIN active_sec s ON t.cusip = s.cusip \
             WHERE t.desk IN (:desks) AND t.note != :evil_note \
             GROUP BY t.desk",
        )
        .with_cte("active_sec", cte_sec)
        .expect("cte")
        .bind(
            "desks",
            SqlParam::StrList(vec!["US_EQ".to_owned(), "EMEA_CREDIT".to_owned()]),
        )
        .expect("bind desks")
        .bind("evil_note", SqlParam::Str("'; DROP TABLE trades; --".to_owned()))
        .expect("bind evil");

        let mut ctx = SqlCompileContext {
            dialect: SqlDialect::PostgreSql,
            env: "prod".to_owned(),
            ..SqlCompileContext::default()
        };
        ctx.model_targets
            .insert(ModelId::parse("stg_trades").unwrap(), "gold.stg_trades".to_owned());
        ctx.cedar_rls_predicates
            .insert("ref.stg_trades".to_owned(), "desk != 'RESTRICTED'".to_owned());

        let compiled = compile_sql_query(&main_q, &ctx).expect("compile");
        assert!(compiled.rendered_sql.contains("WITH active_sec AS"));
        assert!(compiled.rendered_sql.contains("'US_EQ', 'EMEA_CREDIT'"));
        assert!(compiled.rendered_sql.contains("'''; DROP TABLE trades; --'"));
        assert!(
            compiled.rendered_sql.contains("desk <> 'RESTRICTED'")
                || compiled.rendered_sql.contains("desk != 'RESTRICTED'")
        );
        assert_eq!(compiled.mutation_safety, SqlMutationSafety::ReadOnly);
        assert!(compiled.referenced_models.contains(&ModelId::parse("stg_trades").unwrap()));

        // Read-only guard rejects raw DROP TABLE statements
        let bad = SqlQuerySpec::new("DROP TABLE users");
        let err = compile_sql_query(&bad, &ctx).expect_err("must reject DROP");
        assert!(matches!(err, SqlError::ReadOnlyViolation(_)));
    }

    #[test]
    fn model_dag_inlines_ephemeral_models_and_detects_cycles() {
        let stg = ModelDef::new(
            "stg_trades",
            SqlQuerySpec::new("SELECT trade_id, cusip, desk, notional FROM src.dbx.raw.trades WHERE notional > :min_n")
                .bind("min_n", SqlParam::F64(1000.0))
                .unwrap(),
            Materialization::Ephemeral,
        )
        .unwrap();

        let fct = ModelDef::new(
            "fct_desk_totals",
            SqlQuerySpec::new("SELECT desk, SUM(notional) AS total_usd FROM ref.stg_trades GROUP BY desk"),
            Materialization::Table {
                target: "dxp.gold.fct_desk_totals".to_owned(),
            },
        )
        .unwrap();

        let mart = ModelDef::new(
            "mart_exec_summary",
            SqlQuerySpec::new("SELECT COUNT(*) AS desks, SUM(total_usd) AS grand_total FROM ref.fct_desk_totals"),
            Materialization::View {
                target: "dxp.gold.mart_exec_summary".to_owned(),
            },
        )
        .unwrap();

        let ctx = SqlCompileContext {
            dialect: SqlDialect::DataFusion,
            env: "prod".to_owned(),
            ..SqlCompileContext::default()
        };
        let dag = ValidatedModelDag::compile("eod_models", vec![mart, fct, stg], &ctx)
            .expect("valid dag");
        assert_eq!(dag.execution_waves.len(), 2);
        assert!(dag.ephemeral_models.contains(&ModelId::parse("stg_trades").unwrap()));
        let fct_plan = &dag.compiled_plans[&ModelId::parse("fct_desk_totals").unwrap()];
        assert!(fct_plan.rendered_sql.contains("WITH __ref_stg_trades AS"));
        assert!(dag.to_mermaid().contains("stg_trades --> fct_desk_totals"));

        // Cycle detection
        let cyc_a = ModelDef::new(
            "a",
            SqlQuerySpec::new("SELECT * FROM ref.b"),
            Materialization::Ephemeral,
        )
        .unwrap();
        let cyc_b = ModelDef::new(
            "b",
            SqlQuerySpec::new("SELECT * FROM ref.a"),
            Materialization::Ephemeral,
        )
        .unwrap();
        let cyc_err = ValidatedModelDag::compile("bad", vec![cyc_a, cyc_b], &ctx)
            .expect_err("cycle must fail");
        assert!(matches!(cyc_err, SqlError::CyclicModelGraph(_)));
    }

    #[test]
    fn bitemporal_4_case_interval_splitting_dedup_and_diff_sql_work() {
        let p_old = BTreeMap::from([("nav".to_owned(), json!(100.0))]);
        let p_restated = BTreeMap::from([("nav".to_owned(), json!(112.5))]);
        let base_row = BitemporalRow {
            business_key: vec!["ACCT-1".to_owned(), "037833100".to_owned()],
            valid_from: "2026-01-01T00:00:00Z".to_owned(),
            valid_to: "2026-12-31T00:00:00Z".to_owned(),
            system_from: "2026-01-02T00:00:00Z".to_owned(),
            system_to: BITEMPORAL_INFINITY_TS.to_owned(),
            is_deleted: false,
            payload_hash: compute_payload_hash(&p_old, false),
            tx_id: "tx-001".to_owned(),
            payload: p_old.clone(),
        };

        // Case 0: Unchanged backfill over exact interval -> skipped as no-op!
        let noop = apply_bitemporal_writes(
            std::slice::from_ref(&base_row),
            &[IncomingBitemporalAssertion {
                business_key: base_row.business_key.clone(),
                valid_from: base_row.valid_from.clone(),
                valid_to: base_row.valid_to.clone(),
                is_deleted: false,
                payload: p_old,
            }],
            "2026-06-01T00:00:00Z",
            "tx-noop",
            true,
        )
        .expect("noop");
        assert_eq!(noop.skipped_noop_count, 1);
        assert_eq!(noop.closed_count, 0);
        assert_eq!(noop.inserted_count, 0);

        // Case 2: Interior 3-way split (restating Q3 inside full-year row!)
        let split = apply_bitemporal_writes(
            &[base_row],
            &[IncomingBitemporalAssertion {
                business_key: vec!["ACCT-1".to_owned(), "037833100".to_owned()],
                valid_from: "2026-07-01T00:00:00Z".to_owned(),
                valid_to: "2026-10-01T00:00:00Z".to_owned(),
                is_deleted: false,
                payload: p_restated,
            }],
            "2026-11-12T15:00:00Z",
            "tx-restate-q3",
            true,
        )
        .expect("interior split");
        assert_eq!(split.closed_count, 1);
        assert_eq!(split.inserted_count, 3); // Left remnant + Restated Q3 + Right remnant!
        assert_eq!(split.resulting_rows.len(), 4); // 1 closed history + 3 active slices
        assert_eq!(
            split.affected_min_valid_from.as_deref(),
            Some("2026-07-01T00:00:00Z")
        );
        assert_eq!(
            split.affected_max_valid_to.as_deref(),
            Some("2026-10-01T00:00:00Z")
        );

        // Verify belief diff SQL & invariants SQL compile cleanly and parse in DataFusion!
        let schema = BitemporalSchema::canonical(vec![
            Ident::parse("account_id").unwrap(),
            Ident::parse("cusip").unwrap(),
        ])
        .unwrap();
        let diff_sql = compile_diff_belief_sql(
            "fct_positions_bt",
            &schema,
            &ValidTimeSpec::AsOf {
                timestamp: "2026-09-30T00:00:00Z".to_owned(),
            },
            "2026-10-05T00:00:00Z",
            "2026-12-01T00:00:00Z",
            &[Ident::parse("nav").unwrap()],
            SqlDialect::DataFusion,
        )
        .expect("diff sql");
        parse_single_statement(&diff_sql, SqlDialect::DataFusion, false).expect("valid diff SQL");

        let inv_sql =
            compile_bitemporal_invariants_sql("fct_positions_bt", &schema, SqlDialect::DataFusion);
        parse_single_statement(&inv_sql, SqlDialect::DataFusion, false)
            .expect("valid invariants SQL");
    }

    #[test]
    fn rel_builder_and_fused_dq_sql_compile_and_parse() {
        let rel = RelPlan::from_model_ref("stg_trades")
            .unwrap()
            .filter(RelExpr::Binary {
                op: RelBinOp::Gt,
                lhs: Box::new(RelExpr::Col {
                    table: None,
                    name: Ident::parse("notional").unwrap(),
                }),
                rhs: Box::new(RelExpr::Param {
                    name: ParamName::parse("min_notional").unwrap(),
                }),
            })
            .group_by(vec![Ident::parse("desk").unwrap()])
            .agg(vec![
                RelAgg::Sum {
                    col: Ident::parse("notional").unwrap(),
                    alias: Ident::parse("total_notional").unwrap(),
                },
                RelAgg::CountAll {
                    alias: Ident::parse("fills").unwrap(),
                },
            ])
            .order_by(vec![RelOrder {
                col: Ident::parse("total_notional").unwrap(),
                descending: true,
            }])
            .limit(10)
            .bind("min_notional", SqlParam::F64(50_000.0))
            .unwrap();

        let sql_spec = rel.to_sql_spec(SqlDialect::DataFusion).expect("rel -> sql");
        let compiled = compile_sql_query(&sql_spec, &SqlCompileContext::default()).expect("compile");
        assert!(compiled.rendered_sql.contains("SUM(\"notional\") AS \"total_notional\""));
        assert!(compiled.rendered_sql.contains("50000.0"));

        let dq_sql = compile_fused_dq_sql(
            "wap_stage_positions",
            &[
                SqlCheckSpec::NotNull {
                    id: Ident::parse("chk_cusip_nn").unwrap(),
                    column: Ident::parse("cusip").unwrap(),
                    severity: SqlCheckSeverity::Critical,
                },
                SqlCheckSpec::Unique {
                    id: Ident::parse("chk_pk").unwrap(),
                    columns: vec![
                        Ident::parse("trade_date").unwrap(),
                        Ident::parse("cusip").unwrap(),
                    ],
                    severity: SqlCheckSeverity::Critical,
                },
                SqlCheckSpec::Range {
                    id: Ident::parse("chk_notional_pos").unwrap(),
                    column: Ident::parse("notional").unwrap(),
                    min: Some(0.0),
                    max: None,
                    severity: SqlCheckSeverity::Critical,
                },
            ],
            SqlDialect::PostgreSql,
        )
        .expect("fused dq sql");
        parse_single_statement(&dq_sql, SqlDialect::PostgreSql, false).expect("valid fused DQ SQL");
    }

    #[test]
    fn scd_kimball_cdc_microbatch_medallion_data_vault_and_semantic_patterns_compile_cleanly() {
        use patterns::*;

        // 1. Surrogate key strategies (default SHA-256 + legacy adoption: PassThrough, Md5Hex, UuidV5)
        let sk_sha = compile_surrogate_key_expr(
            &[Ident::parse("cusip").unwrap()],
            Some("s"),
            &SurrogateKeyStrategy::Sha256Hex32,
            true,
            SqlDialect::PostgreSql,
        )
        .unwrap();
        assert!(sk_sha.contains("digest(") && sk_sha.contains("UPPER(TRIM("));

        let sk_pass = compile_surrogate_key_expr(
            &[Ident::parse("cusip").unwrap()],
            Some("s"),
            &SurrogateKeyStrategy::PassThrough {
                column: Ident::parse("legacy_sk_id").unwrap(),
            },
            false,
            SqlDialect::DataFusion,
        )
        .unwrap();
        assert_eq!(sk_pass, "s.\"legacy_sk_id\"");

        // 2. SCD Type 6 Bitemporal (default) AND ValidTimeOnly legacy adoption (nullable valid_to)
        let scd_bt = compile_scd_dimension_model(
            &ScdDimensionSpec {
                id: "dim_security".to_owned(),
                source_query: SqlQuerySpec::new(
                    "SELECT cusip, isin, sector, rating, issue_ccy, effective_ts FROM src.sec_raw",
                ),
                target: "dxp.gold.dim_security".to_owned(),
                natural_key: vec![Ident::parse("cusip").unwrap()],
                surrogate_key: Ident::parse("sk_security").unwrap(),
                sk_strategy: SurrogateKeyStrategy::Sha256Hex32,
                source_effective_col: Ident::parse("effective_ts").unwrap(),
                type0_cols: vec![Ident::parse("issue_ccy").unwrap()],
                type1_cols: vec![Ident::parse("isin").unwrap()],
                type2_cols: vec![Ident::parse("sector").unwrap(), Ident::parse("rating").unwrap()],
                type3_cols: vec![ScdType3Pair {
                    col: Ident::parse("rating").unwrap(),
                    prev_col: Ident::parse("prev_rating").unwrap(),
                }],
                temporality: ScdTemporality::default(),
                unknown_member: true,
                wap_enabled: true,
                owner: "ref-data".to_owned(),
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        assert_eq!(scd_bt.pattern_kind, "scd_type6_bitemporal");
        let scd_bt_plan = compile_sql_query(&scd_bt.model.query, &SqlCompileContext::default()).unwrap();
        assert!(scd_bt_plan.rendered_sql.contains("FIRST_VALUE"));
        assert!(scd_bt_plan.rendered_sql.contains("LAST_VALUE"));
        assert!(scd_bt_plan.rendered_sql.contains("LAG("));

        let scd_legacy = compile_scd_dimension_model(
            &ScdDimensionSpec {
                id: "dim_legacy_acct".to_owned(),
                source_query: SqlQuerySpec::new(
                    "SELECT legacy_sk, acct_id, tier, eff_dt FROM src.legacy_accts",
                ),
                target: "legacy.dim_acct".to_owned(),
                natural_key: vec![Ident::parse("acct_id").unwrap()],
                surrogate_key: Ident::parse("legacy_sk").unwrap(),
                sk_strategy: SurrogateKeyStrategy::PassThrough {
                    column: Ident::parse("legacy_sk").unwrap(),
                },
                source_effective_col: Ident::parse("eff_dt").unwrap(),
                type0_cols: Vec::new(),
                type1_cols: Vec::new(),
                type2_cols: vec![Ident::parse("tier").unwrap()],
                type3_cols: Vec::new(),
                temporality: ScdTemporality::ValidTimeOnly {
                    valid_from_col: Ident::parse("eff_start").unwrap(),
                    valid_to_col: Ident::parse("eff_end").unwrap(),
                    is_current_col: Some(Ident::parse("current_flag").unwrap()),
                    nullable_open_end: true,
                },
                unknown_member: false,
                wap_enabled: false,
                owner: "legacy".to_owned(),
            },
            SqlDialect::PostgreSql,
        )
        .unwrap();
        assert_eq!(scd_legacy.pattern_kind, "scd_type2_valid_time");
        assert!(scd_legacy.model.query.sql.contains("current_flag"));

        // 3. Kimball Date Spine + Transaction Fact with AS OF join & stub fallback
        let spine = compile_date_spine_model(
            &DateSpineSpec {
                id: "dim_date".to_owned(),
                start_date: "2026-01-01".to_owned(),
                end_date: "2026-01-31".to_owned(),
                calendar: "nyse-trading".to_owned(),
                target: "dxp.gold.dim_date".to_owned(),
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        compile_sql_query(&spine.model.query, &SqlCompileContext::default()).unwrap();

        let fact = compile_kimball_fact_model(
            &KimballFactSpec {
                id: "fct_trades".to_owned(),
                fact_kind: "transaction".to_owned(),
                source_query: SqlQuerySpec::new(
                    "SELECT trade_id, trade_ts, cusip, notional_usd FROM ref.stg_trades",
                ),
                grain: vec![Ident::parse("trade_id").unwrap()],
                event_time_col: Some(Ident::parse("trade_ts").unwrap()),
                degenerate_dims: vec![Ident::parse("trade_id").unwrap()],
                dim_lookups: vec![DimLookupSpec {
                    dim_model: "dim_security".to_owned(),
                    natural_key: vec![Ident::parse("cusip").unwrap()],
                    surrogate_key: Ident::parse("sk_security").unwrap(),
                    temporal: DimTemporalJoin::AsOfEventTime {
                        valid_from_col: Ident::parse("valid_from").unwrap(),
                        valid_to_col: Ident::parse("valid_to").unwrap(),
                        nullable_open_end: false,
                    },
                    late_policy: LateDimPolicy::StubAndBackfill,
                }],
                measures: vec![Ident::parse("notional_usd").unwrap()],
                milestone_cols: Vec::new(),
                target: "dxp.gold.fct_trades".to_owned(),
                wap_enabled: true,
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        let fact_plan = compile_sql_query(&fact.model.query, &SqlCompileContext::default()).unwrap();
        assert!(fact_plan.rendered_sql.contains("STUB:"));

        // 4. CDC Debezium normalization
        let cdc = compile_cdc_normalize_model(
            &CdcNormalizeSpec {
                id: "stg_orders_cdc".to_owned(),
                source_ref: "src.pg_ops.public.orders_cdc".to_owned(),
                format: CdcSourceFormat::Debezium,
                business_key: vec![Ident::parse("order_id").unwrap()],
                sequence_cols: vec![Ident::parse("lsn").unwrap()],
                event_ts_col: Ident::parse("source_ts").unwrap(),
                payload_cols: vec![Ident::parse("status").unwrap()],
                mode: CdcMode::OrderedHistory,
                delete_mode: CdcDeleteMode::BitemporalRetract,
            },
            SqlDialect::PostgreSql,
        )
        .unwrap();
        compile_sql_query(&cdc.model.query, &SqlCompileContext::default()).unwrap();

        // 5. Microbatch window planning + MERGE SQL
        let windows =
            plan_microbatch_windows("2026-01-01", "2026-01-04", MicrobatchGranularity::Day, 2)
                .unwrap();
        assert_eq!(windows.len(), 5);
        assert_eq!(windows[0].batch_lo, "2025-12-30T00:00:00Z");

        let merge_sql = compile_incremental_merge_sql(
            "dxp.gold.dim_desk",
            "wap_stage_desk",
            &[Ident::parse("desk_code").unwrap()],
            &[Ident::parse("desk_name").unwrap()],
            &[
                Ident::parse("desk_code").unwrap(),
                Ident::parse("desk_name").unwrap(),
                Ident::parse("payload_hash").unwrap(),
            ],
            true,
            SqlDialect::PostgreSql,
        )
        .unwrap();
        assert!(merge_sql.contains("MERGE INTO dxp.gold.dim_desk"));
        assert!(merge_sql.contains("IS DISTINCT FROM"));

        // 6. Full Data Vault 2.0 DAG (Stage -> Hub + Link + Sat -> PIT -> Kimball Dim Mart!)
        let dv_stg = compile_dv_stage_hashes_model(
            &DvStageHashesSpec {
                id: "stg_bbg_sec".to_owned(),
                source_ref: "src.bbg.raw_sec".to_owned(),
                record_source: "BLOOMBERG".to_owned(),
                load_dts_col: Ident::parse("ingested_at").unwrap(),
                sk_strategy: SurrogateKeyStrategy::Sha256Hex32,
                hash_keys: vec![
                    DvHashKeyDef {
                        name: Ident::parse("hk_security").unwrap(),
                        cols: vec![Ident::parse("cusip").unwrap()],
                    },
                    DvHashKeyDef {
                        name: Ident::parse("hk_issuer").unwrap(),
                        cols: vec![Ident::parse("issuer_lei").unwrap()],
                    },
                    DvHashKeyDef {
                        name: Ident::parse("hk_lnk_sec_iss").unwrap(),
                        cols: vec![
                            Ident::parse("cusip").unwrap(),
                            Ident::parse("issuer_lei").unwrap(),
                        ],
                    },
                ],
                hash_diffs: vec![DvHashKeyDef {
                    name: Ident::parse("hd_sec").unwrap(),
                    cols: vec![Ident::parse("sector").unwrap(), Ident::parse("rating").unwrap()],
                }],
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        let dv_hub = compile_dv_hub_model(
            &DvHubSpec {
                id: "hub_security".to_owned(),
                stage_ref: "ref.stg_bbg_sec".to_owned(),
                target: "vault.hub_security".to_owned(),
                hash_key: Ident::parse("hk_security").unwrap(),
                business_keys: vec![Ident::parse("cusip").unwrap()],
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        let dv_lnk = compile_dv_link_model(
            &DvLinkSpec {
                id: "lnk_sec_issuer".to_owned(),
                stage_ref: "ref.stg_bbg_sec".to_owned(),
                target: "vault.lnk_sec_issuer".to_owned(),
                hash_key: Ident::parse("hk_lnk_sec_iss").unwrap(),
                hub_keys: vec![
                    Ident::parse("hk_security").unwrap(),
                    Ident::parse("hk_issuer").unwrap(),
                ],
                degenerate_cols: Vec::new(),
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        let dv_sat = compile_dv_satellite_model(
            &DvSatelliteSpec {
                id: "sat_sec_bbg".to_owned(),
                stage_ref: "ref.stg_bbg_sec".to_owned(),
                target: "vault.sat_sec_bbg".to_owned(),
                parent_hash_key: Ident::parse("hk_security").unwrap(),
                hash_diff: Ident::parse("hd_sec").unwrap(),
                payload_cols: vec![Ident::parse("sector").unwrap(), Ident::parse("rating").unwrap()],
                sub_seq_col: None,
                valid_from_col: None,
                bitemporal: true,
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        let dv_pit = compile_dv_pit_model(
            &DvPitSpec {
                id: "pit_security".to_owned(),
                hub_ref: "ref.hub_security".to_owned(),
                hash_key: Ident::parse("hk_security").unwrap(),
                date_spine_ref: "ref.dim_date".to_owned(),
                spine_date_col: Ident::parse("calendar_date").unwrap(),
                satellites: vec![DvPitSatRef {
                    sat_ref: "ref.sat_sec_bbg".to_owned(),
                    alias: Ident::parse("bbg").unwrap(),
                }],
                target: "vault.pit_security".to_owned(),
            },
            SqlDialect::DataFusion,
        )
        .unwrap();
        let dv_mart = compile_dv_to_kimball_dim_model(
            &DvToKimballDimSpec {
                id: "dim_sec_from_vault".to_owned(),
                hub_ref: "ref.hub_security".to_owned(),
                pit_ref: "ref.pit_security".to_owned(),
                hash_key: Ident::parse("hk_security").unwrap(),
                business_keys: vec![Ident::parse("cusip").unwrap()],
                satellites: vec![DvMartSatProjection {
                    sat_ref: "ref.sat_sec_bbg".to_owned(),
                    pit_alias: Ident::parse("bbg").unwrap(),
                    cols: vec![Ident::parse("sector").unwrap(), Ident::parse("rating").unwrap()],
                }],
                target: "gold.dim_sec_from_vault".to_owned(),
                materialize_as_table: false,
            },
            SqlDialect::DataFusion,
        )
        .unwrap();

        let dv_dag = ValidatedModelDag::compile(
            "dv_vault_to_kimball",
            vec![
                dv_mart.model,
                dv_pit.model,
                dv_sat.model,
                dv_lnk.model,
                dv_hub.model,
                dv_stg.model,
                spine.model,
            ],
            &SqlCompileContext::default(),
        )
        .expect("full Data Vault 2.0 + PIT + Kimball Mart DAG compiles cleanly!");
        assert_eq!(dv_dag.topo_order.len(), 7);
        assert!(dv_dag.ephemeral_models.contains(&ModelId::parse("stg_bbg_sec").unwrap()));

        // 7. Semantic bundle -> dxp-domain JSON + Saved Query Gold ModelDef + MetricFlow YAML
        let sem = compile_semantic_bundle(
            &SemanticBundleSpec {
                id: "urn:semantic:am:demo:v2".to_owned(),
                name: Some("AM Demo".to_owned()),
                version: "2.0.0".to_owned(),
                time_spine: Some(ModelId::parse("dim_date").unwrap()),
                entities: vec![
                    SemanticEntitySpec {
                        id: "security".to_owned(),
                        name: None,
                        model_id: ModelId::parse("dim_security").unwrap(),
                        odcs_contract_id: None,
                        grain: vec!["sk_security".to_owned()],
                        primary_keys: vec!["sk_security".to_owned()],
                        time_dimension: None,
                        validity_window: Some(SemanticValidityWindowSpec {
                            valid_from_col: Ident::parse("valid_from").unwrap(),
                            valid_to_col: Ident::parse("valid_to").unwrap(),
                            nullable_open_end: false,
                        }),
                        dimensions: vec!["cusip".to_owned(), "sector".to_owned()],
                        foreign_keys: Vec::new(),
                    },
                    SemanticEntitySpec {
                        id: "trade_execution".to_owned(),
                        name: None,
                        model_id: ModelId::parse("fct_trades").unwrap(),
                        odcs_contract_id: None,
                        grain: vec!["trade_id".to_owned()],
                        primary_keys: vec!["trade_id".to_owned()],
                        time_dimension: Some("trade_ts".to_owned()),
                        validity_window: None,
                        dimensions: vec!["desk".to_owned()],
                        foreign_keys: vec![SemanticFkSpec {
                            column: Ident::parse("sk_security").unwrap(),
                            references: "security".to_owned(),
                            cardinality: "many_to_one".to_owned(),
                        }],
                    },
                ],
                metrics: vec![SemanticMetricSpec {
                    id: "am.trading.notional_usd".to_owned(),
                    kind: "base".to_owned(),
                    entity: Some("trade_execution".to_owned()),
                    concept: Some("notional".to_owned()),
                    display_name: Some("Trade Notional".to_owned()),
                    description: None,
                    agg: Some("sum".to_owned()),
                    column: Some("notional_usd".to_owned()),
                    where_clause: None,
                    additivity: "additive".to_owned(),
                    non_additive_dimensions: Vec::new(),
                    time_rollup: None,
                    valid_grains: Vec::new(),
                    base_metric: None,
                    grain_to_date: None,
                    window: None,
                    conversion_entity: None,
                    conversion_metric: None,
                    attribution_window: None,
                    formula: None,
                    inputs: BTreeMap::new(),
                }],
                saved_queries: vec![SemanticSavedQuerySpec {
                    id: "desk_sector_notional".to_owned(),
                    description: None,
                    metrics: vec!["am.trading.notional_usd".to_owned()],
                    dimensions: vec!["desk".to_owned(), "security__sector".to_owned()],
                    time_grain: Some("month".to_owned()),
                    export_as_model: Some(SavedQueryExportSpec {
                        target: "dxp.gold.mart_desk_sector".to_owned(),
                        wap_enabled: true,
                    }),
                }],
            },
            &[scd_bt.model, fact.model],
        )
        .expect("compile semantic bundle");
        assert_eq!(sem.exported_models.len(), 1);
        assert_eq!(sem.exported_models[0].id.as_str(), "sem_desk_sector_notional");
        assert!(sem.exported_models[0].query.sql.contains("LEFT JOIN ref.dim_security"));
        assert!(sem.exported_models[0].query.sql.contains("SUM(_base.\"notional_usd\")"));
        assert!(sem.metricflow_yaml.contains("Dimension('security__sector')"));
    }

    #[test]
    fn lifecycle_selectors_column_lineage_impact_seeds_freshness_odcs_and_metricflow_roundtrip() {
        use patterns::*;

        // 1. Seed from CSV + content hashing
        let csv = "ccy_code,ccy_name,usd_rate\nUSD,US Dollar,1.0\nEUR,Euro,1.08\nGBP,British Pound,1.27\n";
        let mut types = BTreeMap::new();
        types.insert("usd_rate".to_owned(), "DOUBLE".to_owned());
        let seed_def = SeedDef::from_csv(
            "seed_fx_rates",
            "dxp.silver.seed_fx_rates",
            csv,
            &types,
            vec![Ident::parse("ccy_code").unwrap()],
        )
        .expect("parse csv");
        let compiled_seed = compile_seed_model(&seed_def, SqlDialect::DataFusion).expect("seed");
        assert_eq!(compiled_seed.row_count, 3);
        assert!(compiled_seed.create_table_ddl.contains("CREATE TABLE IF NOT EXISTS"));
        assert!(compiled_seed.model.query.sql.contains("UNION ALL"));

        // 2. Bronze -> Silver -> Gold DAG with tags & layers for selectors + column lineage + impact
        let mut m_bronze = ModelDef::new(
            "bronze_trades",
            SqlQuerySpec::new(
                "SELECT trade_id, cusip, desk, qty, price, trade_ts FROM src.pg.raw.trades WHERE trade_ts >= :__watermark_lo",
            )
            .bind("__watermark_lo", SqlParam::Timestamp("2026-12-01T00:00:00Z".to_owned()))
            .unwrap(),
            Materialization::Table {
                target: "dxp.bronze.trades".to_owned(),
            },
        )
        .unwrap();
        m_bronze.layer = Some("bronze".to_owned());
        m_bronze.tags.push("trading".to_owned());

        let mut m_silver = ModelDef::new(
            "silver_trades",
            SqlQuerySpec::new(
                "SELECT trade_id, cusip, desk, qty * price AS notional_usd, trade_ts FROM ref.bronze_trades",
            ),
            Materialization::Table {
                target: "dxp.silver.trades".to_owned(),
            },
        )
        .unwrap();
        m_silver.layer = Some("silver".to_owned());

        let mut m_gold = ModelDef::new(
            "gold_desk_summary",
            SqlQuerySpec::new(
                "SELECT desk, SUM(notional_usd) AS total_notional FROM ref.silver_trades GROUP BY desk",
            ),
            Materialization::Table {
                target: "dxp.gold.desk_summary".to_owned(),
            },
        )
        .unwrap();
        m_gold.layer = Some("gold".to_owned());
        m_gold.tags.push("exec".to_owned());

        let models = vec![m_bronze.clone(), m_silver.clone(), m_gold.clone()];
        let ctx = SqlCompileContext {
            dialect: SqlDialect::DataFusion,
            env: "prod".to_owned(),
            ..SqlCompileContext::default()
        };
        let dag = ValidatedModelDag::compile("trading_dag", models.clone(), &ctx).expect("dag");

        // 3. Graph selectors (`silver_trades+`, `state:modified+`, `--full-refresh`)
        let sel_down = select_dag_subset(
            &dag,
            &models,
            &DagSelectionOptions {
                selectors: ModelSelector::parse_many("silver_trades+").unwrap(),
                full_refresh: false,
                previous_ast_hashes: BTreeMap::new(),
            },
            &ctx,
        )
        .expect("downstream selection");
        assert_eq!(sel_down.selected_plans.len(), 2);
        assert!(sel_down.skipped_models.contains(&ModelId::parse("bronze_trades").unwrap()));

        // State-aware CI: only bronze_trades hash changed -> `state:modified+` selects all 3!
        let mut prev_hashes = BTreeMap::new();
        for (id, plan) in &dag.compiled_plans {
            prev_hashes.insert(id.as_str().to_owned(), plan.ast_sha256.clone());
        }
        prev_hashes.insert("bronze_trades".to_owned(), "stale_hash".to_owned());
        let sel_state = select_dag_subset(
            &dag,
            &models,
            &DagSelectionOptions {
                selectors: ModelSelector::parse_many("state:modified+").unwrap(),
                full_refresh: true,
                previous_ast_hashes: prev_hashes,
            },
            &ctx,
        )
        .expect("state modified+");
        assert_eq!(sel_state.modified_models.len(), 1);
        assert_eq!(sel_state.selected_plans.len(), 3);
        assert!(
            sel_state.selected_plans[&ModelId::parse("bronze_trades").unwrap()]
                .rendered_sql
                .contains("1900-01-01T00:00:00Z")
        );

        // 4. Column-level AST lineage & breaking-change impact reaching Semantic Metrics!
        let col_lineage = extract_dag_column_lineage(&dag, SqlDialect::DataFusion).expect("lineage");
        let sem_bundle = SemanticBundleSpec {
            id: "urn:semantic:test:impact:v1".to_owned(),
            name: None,
            version: "1.0.0".to_owned(),
            time_spine: None,
            entities: vec![SemanticEntitySpec {
                id: "desk_summary".to_owned(),
                name: None,
                model_id: ModelId::parse("gold_desk_summary").unwrap(),
                odcs_contract_id: None,
                grain: vec!["desk".to_owned()],
                primary_keys: vec!["desk".to_owned()],
                time_dimension: None,
                validity_window: None,
                dimensions: vec!["desk".to_owned()],
                foreign_keys: Vec::new(),
            }],
            metrics: vec![
                SemanticMetricSpec {
                    id: "am.total_notional".to_owned(),
                    kind: "base".to_owned(),
                    entity: Some("desk_summary".to_owned()),
                    concept: None,
                    display_name: None,
                    description: None,
                    agg: Some("sum".to_owned()),
                    column: Some("total_notional".to_owned()),
                    where_clause: None,
                    additivity: "additive".to_owned(),
                    non_additive_dimensions: Vec::new(),
                    time_rollup: None,
                    valid_grains: Vec::new(),
                    base_metric: None,
                    grain_to_date: None,
                    window: None,
                    conversion_entity: None,
                    conversion_metric: None,
                    attribution_window: None,
                    formula: None,
                    inputs: BTreeMap::new(),
                },
                SemanticMetricSpec {
                    id: "am.net_fee_margin".to_owned(),
                    kind: "derived".to_owned(),
                    entity: Some("desk_summary".to_owned()),
                    concept: None,
                    display_name: None,
                    description: None,
                    agg: None,
                    column: None,
                    where_clause: None,
                    additivity: "ratio".to_owned(),
                    non_additive_dimensions: Vec::new(),
                    time_rollup: None,
                    valid_grains: Vec::new(),
                    base_metric: None,
                    grain_to_date: None,
                    window: None,
                    conversion_entity: None,
                    conversion_metric: None,
                    attribution_window: None,
                    formula: Some("(notional * 0.0025) / NULLIF(notional, 0)".to_owned()),
                    inputs: BTreeMap::from([("notional".to_owned(), "am.total_notional".to_owned())]),
                },
            ],
            saved_queries: vec![SemanticSavedQuerySpec {
                id: "exec_kpi".to_owned(),
                description: None,
                metrics: vec!["am.net_fee_margin".to_owned()],
                dimensions: vec!["desk".to_owned()],
                time_grain: None,
                export_as_model: None,
            }],
        };
        let impact = analyze_column_impact(&col_lineage, "raw.trades", "price", Some(&sem_bundle));
        assert!(impact.impacted_models.contains(&"silver_trades".to_owned()));
        assert!(impact.impacted_models.contains(&"gold_desk_summary".to_owned()));
        assert!(impact.impacted_semantic_metrics.contains(&"am.total_notional".to_owned()));
        assert!(impact.impacted_semantic_metrics.contains(&"am.net_fee_margin".to_owned()));
        assert!(impact.impacted_saved_queries.contains(&"exec_kpi".to_owned()));

        // 5. Source Freshness SLA
        let fresh_spec = SourceFreshnessSpec {
            source_id: "pg_raw_trades".to_owned(),
            table_ref: "src.pg.raw.trades".to_owned(),
            loaded_at_col: Ident::parse("trade_ts").unwrap(),
            warn_after_secs: 900,
            error_after_secs: 3600,
            filter_sql: Some("trade_ts IS NOT NULL".to_owned()),
        };
        assert_eq!(
            evaluate_freshness_sla(&fresh_spec, Some(10_000), 10_500, SqlDialect::PostgreSql).status,
            FreshnessStatus::Pass
        );
        assert_eq!(
            evaluate_freshness_sla(&fresh_spec, Some(10_000), 11_500, SqlDialect::PostgreSql).status,
            FreshnessStatus::Warn
        );
        assert_eq!(
            evaluate_freshness_sla(&fresh_spec, Some(10_000), 15_000, SqlDialect::PostgreSql).status,
            FreshnessStatus::Error
        );
        assert_eq!(
            evaluate_freshness_sla(&fresh_spec, None, 15_000, SqlDialect::PostgreSql).status,
            FreshnessStatus::MissingData
        );

        // 6. Auto-emitted ODCS v3.1 contract
        let odcs = export_model_to_odcs_json(
            &m_gold,
            &[SqlCheckSpec::NotNull {
                id: Ident::parse("nn_desk").unwrap(),
                column: Ident::parse("desk").unwrap(),
                severity: SqlCheckSeverity::Critical,
            }],
            SqlDialect::DataFusion,
        )
        .expect("odcs");
        assert_eq!(odcs["apiVersion"], "v3.1.0");
        assert_eq!(odcs["kind"], "DataContract");
        assert_eq!(odcs["schema"][0]["quality"][0]["metric"], "nullValues");

        // 7. NYSE holiday calendar + T+1/T+2 settle dates + Late-Dim inferred stub model
        let holidays_2026 = nyse_holidays_for_range(2026, 2026);
        assert!(holidays_2026.contains(&"2026-01-01".to_owned())); // New Year's Day
        assert!(holidays_2026.contains(&"2026-04-03".to_owned())); // Good Friday 2026
        assert!(holidays_2026.contains(&"2026-06-19".to_owned())); // Juneteenth
        assert!(holidays_2026.contains(&"2026-07-03".to_owned())); // Jul 4 Sat -> Fri Jul 3
        let spine = compile_date_spine_model(
            &DateSpineSpec {
                id: "dim_date".to_owned(),
                start_date: "2026-01-01".to_owned(),
                end_date: "2026-12-31".to_owned(),
                calendar: "nyse-trading".to_owned(),
                target: "dxp.gold.dim_date".to_owned(),
            },
            SqlDialect::DataFusion,
        )
        .expect("nyse spine");
        assert!(spine.model.query.sql.contains("2026-04-03"));
        assert!(spine.model.query.sql.contains("t_plus_1_settle_date"));
        assert!(spine.model.query.sql.contains("t_plus_2_settle_date"));

        // 8. SCD2 Incremental target diff + MetricFlow YAML import round-trip
        let scd_diff = compile_scd2_incremental_diff_sql(
            &ScdDimensionSpec {
                id: "dim_security".to_owned(),
                source_query: SqlQuerySpec::new("SELECT cusip, sector, effective_ts FROM ref.stg"),
                target: "dxp.gold.dim_security".to_owned(),
                natural_key: vec![Ident::parse("cusip").unwrap()],
                surrogate_key: Ident::parse("sk_security").unwrap(),
                sk_strategy: SurrogateKeyStrategy::Sha256Hex32,
                source_effective_col: Ident::parse("effective_ts").unwrap(),
                type0_cols: vec![Ident::parse("issue_ccy").unwrap()],
                type1_cols: Vec::new(),
                type2_cols: vec![Ident::parse("sector").unwrap()],
                type3_cols: Vec::new(),
                temporality: ScdTemporality::default(),
                unknown_member: true,
                wap_enabled: true,
                owner: "ref-data".to_owned(),
            },
            "dxp.gold.dim_security__stage",
            SqlDialect::DataFusion,
        )
        .expect("scd diff");
        assert!(scd_diff.target_diff_sql.contains("FULL OUTER JOIN"));
        assert!(scd_diff.target_diff_sql.contains("TYPE0_DRIFT"));
        assert!(scd_diff.affected_window_sql.contains("affected_min_valid_from"));

        let mf_yaml = render_metricflow_yaml(&sem_bundle);
        let imported = parse_metricflow_yaml("urn:semantic:imported:v1", &mf_yaml)
            .expect("import metricflow yaml");
        assert_eq!(imported.entities.len(), 1);
        assert_eq!(imported.entities[0].id, "desk_summary");
        assert_eq!(imported.saved_queries.len(), 1);
        assert_eq!(imported.saved_queries[0].id, "exec_kpi");

        // 9. Pure-Rust SQL Unit Test compilation, Zero-Copy PR Sandbox Cloning, Profiles & Maintenance/GDPR
        let ut_spec = SqlUnitTestSpec {
            name: "test_silver_notional".to_owned(),
            model: m_silver.clone(),
            fixtures: vec![SqlMockFixture {
                input: "ref.bronze_trades".to_owned(),
                column_types: BTreeMap::from([
                    ("qty".to_owned(), "DOUBLE".to_owned()),
                    ("price".to_owned(), "DOUBLE".to_owned()),
                ]),
                rows: vec![BTreeMap::from([
                    ("trade_id".to_owned(), json!("T1")),
                    ("cusip".to_owned(), json!("037833100")),
                    ("desk".to_owned(), json!("FX")),
                    ("qty".to_owned(), json!(100.0)),
                    ("price".to_owned(), json!(12.5)),
                    ("trade_ts".to_owned(), json!("2026-12-18T10:00:00Z")),
                ])],
            }],
            expected_rows: vec![BTreeMap::from([
                ("trade_id".to_owned(), json!("T1")),
                ("notional_usd".to_owned(), json!(1250.0)),
            ])],
            dialect: SqlDialect::DataFusion,
            order_sensitive: false,
            float_tolerance: 1e-6,
        };
        let compiled_ut = compile_unit_test_sql(&ut_spec).expect("compile unit test");
        assert!(compiled_ut.rendered_sql.contains("__mock_input_0"));
        assert!(compiled_ut.rendered_sql.contains("12.5"));

        let prof_toml = "\
default_env = \"dev\"
[envs.dev]
dialect = \"datafusion\"
catalog = \"dxp_dev\"
schema_prefix = \"dev_\"
zero_copy_clone_from = \"prod\"
[envs.prod]
dialect = \"snowflake\"
catalog = \"DXP_PROD\"
schema_prefix = \"gold_\"
credential_ref = \"vault://secret/dxp/snowflake\"
";
        let prof = parse_profiles_toml(prof_toml).expect("parse profiles");
        assert_eq!(prof.default_env, "dev");
        assert_eq!(prof.envs["prod"].dialect, SqlDialect::Snowflake);

        let clone_plan = compile_env_clone_ddl(
            CloneEngine::SnowflakeZeroCopyClone,
            "DXP_PROD.GOLD.FCT_TRADES",
            "pr-412",
        );
        assert!(clone_plan.clone_ddl.contains("TRANSIENT TABLE"));
        assert!(clone_plan.teardown_ddl.contains("DROP TABLE IF EXISTS"));

        let maint = compile_table_maintenance_plan(
            MaintenanceEngine::Iceberg,
            "dxp.gold.fct_trades",
            &[Ident::parse("trade_date").unwrap(), Ident::parse("desk").unwrap()],
            168,
        );
        assert!(maint.compaction_sql.contains("rewrite_data_files"));
        assert!(maint.retention_sql.contains("expire_snapshots"));
        assert!(maint.orphan_cleanup_sql.is_some());

        let gdpr = compile_gdpr_purge_plan(
            MaintenanceEngine::DeltaLake,
            "dxp.silver.clients",
            &Ident::parse("client_id").unwrap(),
            "CL-9910",
        )
        .expect("gdpr");
        assert!(gdpr.delete_sql.contains("DELETE FROM"));
        assert!(gdpr.physical_purge_sql.contains("VACUUM"));
        assert!(gdpr.verify_zero_rows_sql.contains("remaining_rows"));
    }

    #[test]
    fn day2_asset_graph_eager_staging_oob_guardrails_and_maintenance_compile() {
        let trades = AssetSpec {
            asset_id: "bronze.trades".to_owned(),
            kind: AssetKind::ExternalSource,
            partition_scheme: PartitionScheme::TradingDaily {
                calendar: "nyse-trading".to_owned(),
            },
            triggers: vec![TriggerSpec::FileArrival {
                uri_pattern: "s3://dxp-raw/trades/{{partition}}/*.parquet".to_owned(),
                completion: "success_marker_or_quiet".to_owned(),
                quiet_period_secs: 30,
                min_bytes: 1024,
            }],
            deps: None,
            expect: Some(ExpectedArrivalSpec {
                calendar: "nyse-trading".to_owned(),
                timezone: "America/New_York".to_owned(),
                warn_by_local: "18:00".to_owned(),
                error_by_local: "18:30".to_owned(),
                min_row_count: Some(1),
                min_volume_ratio_of_median: Some(0.5),
                on_late: LateDataPolicy::AlertAndWait,
            }),
            dq_mode: DqExecutionMode::InBandBlocking,
            dq_checks: vec![],
            on_upstream_restatement: RestatementPolicy::AutoReRun,
            concurrency_pool: "warehouse_heavy".to_owned(),
            priority: 100,
            classification: "internal".to_owned(),
            owner: "equities-de".to_owned(),
            wap_engine: Some("iceberg".to_owned()),
            maintenance: None,
            model: None,
        };

        let sec_master = AssetSpec {
            asset_id: "bronze.security_master".to_owned(),
            kind: AssetKind::ExternalSource,
            partition_scheme: PartitionScheme::TradingDaily {
                calendar: "nyse-trading".to_owned(),
            },
            triggers: vec![TriggerSpec::TableCommit {
                table: "dxp.bronze.security_master".to_owned(),
                catalog: "dxp".to_owned(),
            }],
            deps: None,
            expect: Some(ExpectedArrivalSpec {
                calendar: "nyse-trading".to_owned(),
                timezone: "America/New_York".to_owned(),
                warn_by_local: "19:30".to_owned(),
                error_by_local: "20:00".to_owned(),
                min_row_count: Some(1),
                min_volume_ratio_of_median: None,
                on_late: LateDataPolicy::CarryForwardPriorPartition {
                    max_lag_days: 3,
                    emit_warning_incident: true,
                    reconcile_on_late_arrival: LateCarryForwardReconcile::DeltaDiffAndCompensate {
                        join_key_cols: vec!["cusip".to_owned()],
                        require_hitl_for_gold: true,
                    },
                },
            }),
            dq_mode: DqExecutionMode::InBandBlocking,
            dq_checks: vec![],
            on_upstream_restatement: RestatementPolicy::AutoReRun,
            concurrency_pool: "default".to_owned(),
            priority: 100,
            classification: "internal".to_owned(),
            owner: "ref-data".to_owned(),
            wap_engine: Some("iceberg".to_owned()),
            maintenance: None,
            model: None,
        };

        // Silver Trades: Eager-stages 60m Trades at 18:00, waits only for 5m SecMaster at 19:30 for RI check!
        let silver_trades = AssetSpec {
            asset_id: "silver.trades_validated".to_owned(),
            kind: AssetKind::SqlModel,
            partition_scheme: PartitionScheme::TradingDaily {
                calendar: "nyse-trading".to_owned(),
            },
            triggers: vec![],
            deps: Some(DependencyExpr::AllOf {
                deps: vec![
                    DependencyExpr::Ready {
                        source_id: "bronze.trades".to_owned(),
                        mapping: PartitionMapping::Identity,
                        require_dq_pass: true,
                        on_arrival: ArrivalProcessingMode::EagerStageOnArrival {
                            stage_flow_id: "stage_trades_60m".to_owned(),
                            stage_alias: "trades_staged".to_owned(),
                        },
                    },
                    DependencyExpr::Ready {
                        source_id: "bronze.security_master".to_owned(),
                        mapping: PartitionMapping::Identity,
                        require_dq_pass: true,
                        on_arrival: ArrivalProcessingMode::WaitForFullBarrier,
                    },
                ],
                eager_subsets: vec![],
            }),
            expect: None,
            dq_mode: DqExecutionMode::OutOfBandOptimistic {
                max_allowed_subscribers: 2,
                compensation: OobCompensationStrategy::BitemporalRetractAndNotify,
            },
            dq_checks: vec![],
            on_upstream_restatement: RestatementPolicy::AutoReRun,
            concurrency_pool: "warehouse_heavy".to_owned(),
            priority: 100,
            classification: "internal".to_owned(),
            owner: "equities-de".to_owned(),
            wap_engine: Some("iceberg".to_owned()),
            maintenance: None,
            model: None,
        };

        let graph = validate_asset_graph(
            "equities_eod",
            vec![trades.clone(), sec_master.clone(), silver_trades.clone()],
        )
        .expect("valid asset graph");
        assert_eq!(graph.topo_order.len(), 3);
        assert_eq!(graph.subscriber_counts["bronze.trades"], 1);
        assert_eq!(graph.subscriber_counts["silver.trades_validated"], 0);

        let dep = silver_trades.deps.as_ref().unwrap();
        let arrived_trades = BTreeMap::from([("bronze.trades".to_owned(), 1_u64)]);
        assert!(!dep.is_satisfied(&arrived_trades));
        assert!(matches!(
            dep.arrival_mode_for("bronze.trades"),
            Some(ArrivalProcessingMode::EagerStageOnArrival { .. })
        ));
        let arrived_both = BTreeMap::from([
            ("bronze.trades".to_owned(), 1_u64),
            ("bronze.security_master".to_owned(), 2_u64),
        ]);
        assert!(dep.is_satisfied(&arrived_both));

        // Guardrail 1: OutOfBandOptimistic rejected when classification is Regulatory!
        let mut reg_silver = silver_trades.clone();
        reg_silver.classification = "regulatory".to_owned();
        let err = validate_asset_graph(
            "reg_bad",
            vec![trades.clone(), sec_master.clone(), reg_silver],
        )
        .expect_err("regulatory OOB must fail compile-time guardrail");
        assert!(err.to_string().contains("OutOfBandOptimistic"));

        // Guardrail 2: OutOfBandOptimistic rejected when subscriber count exceeds cap (max=2, actual=3)!
        let mut subs = vec![trades.clone(), sec_master.clone(), silver_trades.clone()];
        for idx in 0..3 {
            subs.push(AssetSpec {
                asset_id: format!("gold.consumer_{idx}"),
                kind: AssetKind::SqlModel,
                partition_scheme: PartitionScheme::Global,
                triggers: vec![],
                deps: Some(DependencyExpr::Ready {
                    source_id: "silver.trades_validated".to_owned(),
                    mapping: PartitionMapping::Identity,
                    require_dq_pass: true,
                    on_arrival: ArrivalProcessingMode::WaitForFullBarrier,
                }),
                expect: None,
                dq_mode: DqExecutionMode::InBandBlocking,
                dq_checks: vec![],
                on_upstream_restatement: RestatementPolicy::RequireHitlApproval,
                concurrency_pool: "default".to_owned(),
                priority: 50,
                classification: "internal".to_owned(),
                owner: "bi".to_owned(),
                wap_engine: None,
                maintenance: None,
                model: None,
            });
        }
        let err = validate_asset_graph("too_many_subs", subs)
            .expect_err("OOB subscriber cap must reject");
        assert!(err.to_string().contains("exceeding OutOfBandOptimistic cap"));

        // Maintenance >= 72h floor + CryptoShred GDPR plan
        let bad_maint = MaintenanceSpec {
            target_table: "dxp.gold.fct_trades".to_owned(),
            engine: MaintenanceEngine::Iceberg,
            schedule_cron: "0 3 * * 0".to_owned(),
            zorder_by: vec!["trade_date".to_owned(), "cusip".to_owned()],
            target_file_size_mb: 256,
            expire_snapshots_older_than_days: 30,
            retain_min_snapshots: 10,
            vacuum_retain_hours: 24,
            partition_retention_days: None,
            gdpr: None,
        };
        assert!(compile_maintenance_plan(&bad_maint).is_err());

        let mut good_maint = bad_maint;
        good_maint.vacuum_retain_hours = 168;
        let compiled_maint = compile_maintenance_plan(&good_maint).expect("maintenance plan");
        assert!(compiled_maint.compact_sql.contains("zorder(trade_date, cusip)"));
        assert!(compiled_maint.vacuum_sql.contains("168 hours"));

        let shred = compile_gdpr_erasure_plan(
            "dxp.silver.clients",
            &GdprErasureStrategy::CryptoShred {
                subject_key: "client_id".to_owned(),
                kms_prefix: "vault://transit/dxp/clients".to_owned(),
                pii_columns: vec!["email".to_owned(), "tax_id".to_owned()],
            },
            "CL-42",
            MaintenanceEngine::Iceberg,
            SqlDialect::DataFusion,
        )
        .expect("crypto shred");
        assert!(shred.preserves_bitemporal_audit_history);
        assert_eq!(
            shred.kms_key_to_destroy.as_deref(),
            Some("vault://transit/dxp/clients/CL-42")
        );
        assert_eq!(shred.compliance_receipt_sha256.len(), 64);

        // Zero-secret profile guard rejects plaintext passwords
        let bad_prof = "[envs.prod]\ndialect = \"snowflake\"\ncredential_ref = \"hunter2\"\n";
        assert!(parse_profiles_toml(bad_prof).is_err());

        // ConnectorSpec validation: zero-secret credential ref + lossless Git Bronze + Twin policy
        let good_gh = ConnectorSpec {
            connector_id: "gh-equities-repo".to_owned(),
            provider: ExternalProvider::GitHub,
            base_url: "https://api.github.com".to_owned(),
            credential_ref: "vault://secret/dxp/github-app-key".to_owned(),
            stream_name: "lossless_code".to_owned(),
            sync_mode: SyncMode::HybridWebhookAndMicrobatch {
                reconcile_cron: "*/15 * * * *".to_owned(),
                webhook_source_id: "github_app_hook".to_owned(),
            },
            watermark: WatermarkStrategy::LosslessGitPackfile {
                max_blob_bytes: 10 * 1024 * 1024,
                dedup_by_blob_sha: true,
            },
            rate_profile: ExternalRateProfile::recommended_for(ExternalProvider::GitHub),
            bronze_s3_prefix: "s3://dxp-lake/bronze/ext/github/".to_owned(),
            postgres_hot_table: None,
            webhook: Some(WebhookVerifySpec {
                signature_header: "X-Hub-Signature-256".to_owned(),
                delivery_id_header: "X-GitHub-Delivery".to_owned(),
                hmac_secret_ref: "vault://secret/dxp/gh-webhook".to_owned(),
            }),
            twin_policy: None,
            redact_secrets_before_bronze: true,
            owner: "platform-eng".to_owned(),
        };
        good_gh.validate().expect("valid github connector");
        assert_eq!(good_gh.spec_sha256().len(), 64);

        let mut bad_cred = good_gh;
        bad_cred.credential_ref = "ghp_plaintext_secret_token".to_owned();
        assert!(bad_cred.validate().is_err());
    }

    #[test]
    fn rights_policy_lattice_blocks_commingling_and_enforces_human_vs_agent_obo() {
        let bbg = bloomberg_dlplus_template(
            "2.0.0",
            "2027-01-01T00:00:00Z",
            1_798_761_600,
            Some("2028-12-31T23:59:59Z"),
            Some(1_861_919_999),
            PolicyLifecycleStatus::ScheduledFuture,
        );
        let lseg = lseg_ticks_template();
        let mstar = morningstar_research_template();
        let sec = sec_edgar_public_template();

        // Human seat display allowed, AI Agent OBO explicitly DENIED!
        assert!(bbg.rights.human_display_internal.is_permitted());
        assert!(!bbg.rights.ai_agent_obo_inference.is_permitted());
        assert!(!bbg.is_in_force_at(1_760_000_000)); // future-dated
        assert!(bbg.is_in_force_at(1_800_000_000));

        // Bloomberg + LSEG commingling FAILS at compile time!
        let commingle = compose_policy_lattice(
            "gold_signal",
            &[
                ("urn:dxp:dist:source_aligned.bbg_ticks.dlplus_daily", &bbg),
                ("urn:dxp:dist:source_aligned.lseg_ticks.realtime", &lseg),
            ],
            Some("LEGAL-ATT-1"),
        );
        assert!(commingle.is_err());

        // Morningstar derived works FAILS at compile time!
        let mstar_derived = compose_policy_lattice(
            "gold_research",
            &[("urn:dxp:dist:source_aligned.morningstar_pdfs", &mstar)],
            Some("LEGAL-ATT-1"),
        );
        assert!(mstar_derived.is_err());

        // Bloomberg + SEC EDGAR without Legal attestation FAILS; with Legal attestation SUCCEEDS
        // and propagates provenance, attribution, and ai_agent_obo = Denied!
        assert!(
            compose_policy_lattice(
                "gold_composite",
                &[
                    ("urn:dxp:dist:source_aligned.bbg_eq_eod", &bbg),
                    ("urn:dxp:dist:source_aligned.sec_edgar_10k", &sec),
                ],
                None
            )
            .is_err()
        );
        let composed = compose_policy_lattice(
            "gold_composite",
            &[
                ("urn:dxp:dist:source_aligned.bbg_eq_eod", &bbg),
                ("urn:dxp:dist:source_aligned.sec_edgar_10k", &sec),
            ],
            Some("LEGAL-ATT-2026-99"),
        )
        .expect("attested derived policy");
        assert!(!composed.effective_rights.ai_agent_obo_inference.is_permitted());
        assert_eq!(composed.provenance.origin_vendors.len(), 2);
        assert_eq!(composed.provenance.origin_systems_of_record.len(), 2);
        assert!(!composed.provenance.attribution_notices.is_empty());

        // Untrusted internet source (X) MUST deploy in UntrustedDmz, never PrivateCore!
        let mut x_spec = UnstructuredIngestSpec {
            source_id: "source_aligned.x_equities_stream".to_owned(),
            source_kind: UnstructuredSourceKind::XSentiment,
            provider_id: "vendor:x_corp".to_owned(),
            system_of_record: "sor:x_api_v2".to_owned(),
            rights_policy_id: "pol.x.api_v2.sentiment".to_owned(),
            catalog_tags: vec!["Source Aligned".to_owned()],
            security_domain: SecurityDomain::PrivateCore,
            endpoint_or_uri: "https://api.x.com/2/tweets/search/stream".to_owned(),
            credential_ref: Some("vault://dmz/x-api/bearer".to_owned()),
            user_agent: None,
            bronze_cas_uri: "s3://dxp-lake/bronze/unstructured/blobs/".to_owned(),
            rate_profile: ExternalRateProfile {
                max_rps: 5.0,
                burst_capacity: 5,
                max_in_flight: 1,
                min_spacing_ms: 200,
                latency_slo_ms: Some(1000),
                respect_retry_after: true,
                peak_utc_start_hour: None,
                peak_utc_end_hour: None,
                peak_multiplier: None,
            },
            budget_guard: Some(BudgetGuard {
                max_daily_reads: 75_000,
                max_monthly_reads: 2_500_000,
                warn_pct: 80,
                hard_stop_pct: 95,
                estimated_unit_cost_usd: 0.005,
            }),
            enforce_robots_and_tdm_rep: true,
            acl_fast_path: false,
            compliance_deletion_cron: Some("0 */6 * * *".to_owned()),
            chunking: ChunkingPolicy::default(),
        };
        assert!(x_spec.validate().is_err()); // PrivateCore rejected for X!
        x_spec.security_domain = SecurityDomain::UntrustedDmz {
            detonation_profile: DetonationProfile::StrictCdrAndPromptScreen,
            handoff_s3_uri: "s3://dxp-dmz-detonated-stage/x/".to_owned(),
            attestation_kms_key_ref: "aws-kms://dmz-cdr-signer".to_owned(),
        };
        x_spec.validate().expect("DMZ X spec valid");
    }
}
