#![forbid(unsafe_code)]
//! Unified typed catalog of `roc-forge` built-in pure modules, SQL/Flow/Pattern/HTML DSLs,
//! CLI host modules, and extension signature parsing.
//!
//! Shared by:
//! - `roc-forge-types::diagnostics` (single source of truth for built-in identifiers),
//! - `roc-forge-lsp-core` (completions, hover docs, signature help, inlay hints),
//! - `roc-forge-lsp-wasm` (100% `wasm32-unknown-unknown` clean).

use serde::{Deserialize, Serialize};

/// High-level functional group for a built-in module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleCategory {
    CoreStd,
    HtmlDsl,
    SqlDsl,
    DataPatterns,
    FlowRop,
    Orchestration,
    ServiceProtocol,
    CliHost,
}

/// Typed parameter documentation for signature help and hover rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ParamDoc {
    pub name: &'static str,
    pub ty: &'static str,
    pub doc: &'static str,
}

/// Typed function documentation for a built-in module member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FnDoc {
    pub name: &'static str,
    pub signature: &'static str,
    pub params: &'static [ParamDoc],
    pub returns: &'static str,
    pub doc: &'static str,
    pub snippet: Option<&'static str>,
    pub is_effectful: bool,
}

/// Complete metadata for one built-in module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ModuleDoc {
    pub name: &'static str,
    pub category: ModuleCategory,
    pub doc: &'static str,
    pub capability: Option<&'static str>,
    pub functions: &'static [FnDoc],
}

/// Parsed signature extracted from a dynamic `ExtensionFnMeta::doc` string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedExtensionSignature {
    pub params: Vec<(String, String)>,
    pub returns: Option<String>,
    pub summary: String,
}

/// Parses optional structured signature prefixes such as
/// `"(sql: Str, params: Record) -> Try(List(Row), Str) — Execute query"` from free-text extension docs.
#[must_use]
pub fn parse_extension_doc_signature(doc: &str) -> ParsedExtensionSignature {
    let trimmed = doc.trim();
    if let Some(rest) = trimmed.strip_prefix('(')
        && let Some((param_str, after_paren)) = rest.split_once(')')
    {
        let params = param_str
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|part| match part.split_once(':') {
                Some((n, t)) => (n.trim().to_owned(), t.trim().to_owned()),
                None => (part.to_owned(), "Any".to_owned()),
            })
            .collect::<Vec<_>>();

        let after = after_paren.trim();
        let (returns, summary) = if let Some(ret_rest) = after.strip_prefix("->") {
            let ret_rest = ret_rest.trim();
            if let Some((ret, desc)) = ret_rest
                .split_once(" — ")
                .or_else(|| ret_rest.split_once(" - "))
                .or_else(|| ret_rest.split_once(": "))
            {
                (Some(ret.trim().to_owned()), desc.trim().to_owned())
            } else {
                (Some(ret_rest.to_owned()), String::new())
            }
        } else {
            let desc = after
                .strip_prefix('—')
                .or_else(|| after.strip_prefix('-'))
                .map_or(after, str::trim);
            (None, desc.to_owned())
        };

        return ParsedExtensionSignature {
            params,
            returns,
            summary,
        };
    }

    ParsedExtensionSignature {
        params: Vec::new(),
        returns: None,
        summary: trimmed.to_owned(),
    }
}

const fn p(name: &'static str, ty: &'static str, doc: &'static str) -> ParamDoc {
    ParamDoc { name, ty, doc }
}

const fn f(
    name: &'static str,
    signature: &'static str,
    params: &'static [ParamDoc],
    returns: &'static str,
    doc: &'static str,
    snippet: Option<&'static str>,
) -> FnDoc {
    FnDoc {
        name,
        signature,
        params,
        returns,
        doc,
        snippet,
        is_effectful: false,
    }
}

const fn f_eff(
    name: &'static str,
    signature: &'static str,
    params: &'static [ParamDoc],
    returns: &'static str,
    doc: &'static str,
    snippet: Option<&'static str>,
) -> FnDoc {
    FnDoc {
        name,
        signature,
        params,
        returns,
        doc,
        snippet,
        is_effectful: true,
    }
}

/// Complete catalog of built-in `roc-forge` modules (pure + web + service + CLI).
pub const BUILTIN_CATALOG: &[ModuleDoc] = &[
    // --- SQL DSL & Data Engineering ---
    ModuleDoc {
        name: "Sql",
        category: ModuleCategory::SqlDsl,
        doc: "Parameterized, injection-safe SQL query and CTE builder targeting DataFusion, Databricks, Snowflake, PostgreSQL, and DuckDB.",
        capability: None,
        functions: &[
            f(
                "query",
                "Sql.query : Str, Record -> SqlQuerySpec",
                &[
                    p("sql", "Str", "SQL statement with `:param` placeholders"),
                    p("params", "Record", "Bound parameter values record"),
                ],
                "SqlQuerySpec",
                "Builds a parameterized SQL query spec validated against `:param` bindings.",
                Some("Sql.query(\"SELECT * FROM ${1:table} WHERE ${2:col} = :val\", { val: ${3:value} })"),
            ),
            f(
                "raw",
                "Sql.raw : Str -> SqlQuerySpec",
                &[p("sql", "Str", "SQL statement without bind parameters")],
                "SqlQuerySpec",
                "Builds an unparameterized SQL query spec.",
                Some("Sql.raw(\"SELECT ${1:* }FROM ${2:table}\")"),
            ),
            f(
                "with_cte",
                "Sql.with_cte : SqlQuerySpec, Str, Str -> SqlQuerySpec",
                &[
                    p("spec", "SqlQuerySpec", "Base query spec"),
                    p("name", "Str", "CTE name"),
                    p("cte_sql", "Str", "CTE SELECT body"),
                ],
                "SqlQuerySpec",
                "Prepends a named Common Table Expression (CTE) to a SQL query spec.",
                Some("Sql.with_cte(${1:name}, \"SELECT ${2:* }FROM ${3:src}\")"),
            ),
            f(
                "compile",
                "Sql.compile : SqlQuerySpec, Str -> Try(CompiledSql, Str)",
                &[
                    p("spec", "SqlQuerySpec", "SQL query spec"),
                    p("dialect", "Str", "Target dialect: datafusion | databricks | snowflake | postgres | duckdb"),
                ],
                "Try(CompiledSql, Str)",
                "Compiles a SQL query spec for the chosen dialect and validates syntax via sqlparser.",
                Some("Sql.compile(${1:spec}, \"${2|datafusion,databricks,snowflake,postgres,duckdb|}\")"),
            ),
        ],
    },
    ModuleDoc {
        name: "Rel",
        category: ModuleCategory::SqlDsl,
        doc: "Composable relational algebra builder that compiles cleanly to SQL ASTs.",
        capability: None,
        functions: &[
            f("scan", "Rel.scan : Str -> RelPlan", &[p("table", "Str", "Source table or ref name")], "RelPlan", "Starts a relational plan scanning `table`.", Some("Rel.scan(\"${1:table}\")")),
            f("filter", "Rel.filter : RelPlan, Str -> RelPlan", &[p("plan", "RelPlan", "Upstream plan"), p("predicate", "Str", "SQL WHERE predicate")], "RelPlan", "Filters rows matching a SQL predicate.", Some("Rel.filter(\"${1:col > 0}\")")),
            f("project", "Rel.project : RelPlan, List(Str) -> RelPlan", &[p("plan", "RelPlan", "Upstream plan"), p("exprs", "List(Str)", "Projected SQL expressions")], "RelPlan", "Projects selected columns and expressions.", Some("Rel.project([\"${1:id}\", \"${2:amount}\"])")),
            f("aggregate", "Rel.aggregate : RelPlan, List(Str), List(Str) -> RelPlan", &[p("plan", "RelPlan", "Upstream plan"), p("group_by", "List(Str)", "Grouping columns"), p("aggs", "List(Str)", "Aggregate expressions")], "RelPlan", "Groups and aggregates rows.", Some("Rel.aggregate([\"${1:desk}\"], [\"SUM(notional) AS total\"])")),
            f("join", "Rel.join : RelPlan, Str, Str, Str -> RelPlan", &[p("plan", "RelPlan", "Left plan"), p("right", "Str", "Right table"), p("on", "Str", "Join condition"), p("kind", "Str", "INNER | LEFT | RIGHT | FULL")], "RelPlan", "Joins with another table or CTE.", None),
            f("to_sql", "Rel.to_sql : RelPlan -> Str", &[p("plan", "RelPlan", "Relational plan")], "Str", "Compiles the relational plan into SQL.", None),
        ],
    },
    ModuleDoc {
        name: "Model",
        category: ModuleCategory::SqlDsl,
        doc: "dbt-style declarative SQL models, DAG compilation, selectors, lineage, zero-copy cloning, profiles.toml parsing, and live DataFusion 56 unit testing.",
        capability: None,
        functions: &[
            f("define", "Model.define : Record -> ModelDef", &[p("spec", "Record", "{ name, sql, materialization, tags, deps, ... }")], "ModelDef", "Declares a reusable SQL transformation model.", Some("Model.define({\n    name: \"${1:stg_trades}\",\n    materialization: \"table\",\n    sql: \"SELECT * FROM ${2:raw_trades}\",\n})")),
            f("ref", "Model.ref : Str -> Str", &[p("name", "Str", "Upstream model name")], "Str", "Resolves a dependency reference to another Model in the DAG.", Some("Model.ref(\"${1:stg_trades}\")")),
            f("compile_dag", "Model.compile_dag : List(ModelDef), Record -> Try(CompiledDag, Str)", &[p("models", "List(ModelDef)", "Models in the DAG"), p("opts", "Record", "{ dialect, env, select, full_refresh }")], "Try(CompiledDag, Str)", "Validates cycles, topological order, and compiles all models to target dialect SQL + Mermaid.", None),
            f("unit_test", "Model.unit_test : ModelDef, Record -> Try(UnitTestOutcome, Str)", &[p("model", "ModelDef", "Model under test"), p("spec", "Record", "{ name, fixtures, expected, tolerance }")], "Try(UnitTestOutcome, Str)", "Executes a SQL model live in an isolated DataFusion 56 SessionContext against inline mock fixtures and diffs expected rows.", Some("Model.unit_test(${1:model}, {\n    name: \"${2:test_case}\",\n    fixtures: { ${3:src}: [${4:{ id: 1 }}] },\n    expected: [${5:{ id: 1 }}],\n})")),
            f("unit_test_sql", "Model.unit_test_sql : ModelDef, Record -> Try(Str, Str)", &[p("model", "ModelDef", "Model under test"), p("spec", "Record", "{ name, fixtures, expected }")], "Try(Str, Str)", "Compiles the SQL CTE fixture harness for a unit test without executing.", None),
            f("clone_env", "Model.clone_env : Record -> Try(CloneDdlPlan, Str)", &[p("spec", "Record", "{ engine, source_schema, target_schema, tables }")], "Try(CloneDdlPlan, Str)", "Generates zero-copy PR sandbox clone DDL for Delta, Iceberg, Snowflake, or DuckDB.", None),
            f("parse_profiles", "Model.parse_profiles : Str -> Try(ProfilesConfig, Str)", &[p("toml_str", "Str", "Contents of profiles.toml")], "Try(ProfilesConfig, Str)", "Parses a multi-environment `profiles.toml` target configuration.", None),
            f("lineage", "Model.lineage : List(ModelDef) -> Try(LineageGraph, Str)", &[p("models", "List(ModelDef)", "Models in the DAG")], "Try(LineageGraph, Str)", "Computes AST-level column lineage and downstream impact graph.", None),
        ],
    },
    ModuleDoc {
        name: "Temporal",
        category: ModuleCategory::SqlDsl,
        doc: "First-class bitemporal (`valid_time` + `system_time`) queries, 4-case interval splitting, and belief/valid differencing.",
        capability: None,
        functions: &[
            f("as_of", "Temporal.as_of : Str, Record -> Str", &[p("table", "Str", "Bitemporal table"), p("point", "Record", "{ valid_at, system_at }")], "Str", "Compiles a bitemporal point-in-time `AS OF` query.", Some("Temporal.as_of(\"${1:positions}\", { valid_at: \"${2:2026-12-01}\", system_at: \"${3:2026-12-19T00:00:00Z}\" })")),
            f("diff_belief", "Temporal.diff_belief : Record -> Str", &[p("spec", "Record", "{ table, keys, valid_at, t1, t2 }")], "Str", "Compiles SQL comparing what was believed at `t1` vs `t2` for a given `valid_at`.", None),
            f("diff_valid", "Temporal.diff_valid : Record -> Str", &[p("spec", "Record", "{ table, keys, system_at, v1, v2 }")], "Str", "Compiles SQL comparing state across two valid-time points `v1` and `v2`.", None),
            f("upsert_bitemporal", "Temporal.upsert_bitemporal : Record -> Str", &[p("spec", "Record", "Bitemporal 4-case interval-splitting merge spec")], "Str", "Compiles 4-case interval-splitting bitemporal upsert DDL/DML.", None),
            f("invariants", "Temporal.invariants : Record -> Str", &[p("spec", "Record", "{ table, keys }")], "Str", "Compiles SQL verifying zero overlapping active valid-time intervals.", None),
        ],
    },
    ModuleDoc {
        name: "Maintenance",
        category: ModuleCategory::SqlDsl,
        doc: "Table maintenance (compaction, vacuum, snapshot retention) and GDPR right-to-erasure DDL/DML compilers.",
        capability: None,
        functions: &[
            f("compaction", "Maintenance.compaction : Record -> Try(MaintenancePlan, Str)", &[p("spec", "Record", "{ engine, table, retain_hours, z_order_cols }")], "Try(MaintenancePlan, Str)", "Generates Delta/Iceberg/Snowflake/Postgres compaction, optimize, and vacuum statements.", Some("Maintenance.compaction({ engine: \"${1|delta,iceberg,snowflake,postgres|}\", table: \"${2:gold.fct_trades}\", retain_hours: 168 })")),
            f("gdpr_purge", "Maintenance.gdpr_purge : Record -> Try(GdprPurgePlan, Str)", &[p("spec", "Record", "{ engine, table, subject_col, subject_id }")], "Try(GdprPurgePlan, Str)", "Generates GDPR erasure + vacuum + audit proof statements.", None),
        ],
    },
    ModuleDoc {
        name: "Maintain",
        category: ModuleCategory::SqlDsl,
        doc: "Alias module for table maintenance and retention policy specifications.",
        capability: None,
        functions: &[],
    },
    ModuleDoc {
        name: "DqSql",
        category: ModuleCategory::SqlDsl,
        doc: "Fused SQL data quality checks, reconciliation templates, and WAP audit gates.",
        capability: None,
        functions: &[
            f("not_null", "DqSql.not_null : Str, Str -> DqRule", &[p("table", "Str", "Table"), p("col", "Str", "Column")], "DqRule", "Asserts zero NULL values in `col`.", None),
            f("unique", "DqSql.unique : Str, List(Str) -> DqRule", &[p("table", "Str", "Table"), p("cols", "List(Str)", "Key columns")], "DqRule", "Asserts composite uniqueness across `cols`.", None),
            f("reconcile", "DqSql.reconcile : Record -> SqlQuerySpec", &[p("spec", "Record", "Source vs target reconciliation spec")], "SqlQuerySpec", "Generates source-to-target row count and metric tolerance reconciliation SQL.", None),
        ],
    },
    ModuleDoc {
        name: "DqMode",
        category: ModuleCategory::SqlDsl,
        doc: "Data quality severity & failure modes (`Fail`, `Warn`, `Quarantine`).",
        capability: None,
        functions: &[],
    },
    ModuleDoc {
        name: "Projection",
        category: ModuleCategory::SqlDsl,
        doc: "Declarative offloaded Parquet Materialized Views with rolling-window coverage, Page Indexes, Split-Block Bloom Filters, sidecar SSTs, jittered smart-hedged racing, and Cedar-verified UC parity.",
        capability: None,
        functions: &[
            f("spec", "Projection.spec : Record -> ProjectionSpec", &[p("cfg", "Record", "{ id, origin_tables, rolling_window, layout, acceleration, security }")], "ProjectionSpec", "Builds and validates a ParquetProjectionSpec.", None),
            f("rolling_window", "Projection.rolling_window : Str, I64 -> RollingWindowSpec", &[p("time_col", "Str", "Window date/time column"), p("lookback_days", "I64", "Rolling lookback days")], "RollingWindowSpec", "Declares a rolling time-window coverage contract.", None),
            f("bloom", "Projection.bloom : Str, I64, I64 -> BloomFilterColumnSpec", &[p("col", "Str", "Column name"), p("fpp_bps", "I64", "False positive probability in bps"), p("ndv", "I64", "Expected distinct values")], "BloomFilterColumnSpec", "Configures a Parquet Split-Block Bloom Filter column.", None),
            f("layout", "Projection.layout : Record -> ParquetLayoutSpec", &[p("cfg", "Record", "{ sort_keys, row_group_rows, page_index, bloom_filters, sidecar_key_columns }")], "ParquetLayoutSpec", "Configures physical Parquet sort/clustering, row-group sizing, Page Index, Bloom filters, and sidecar SST.", None),
            f("jittered_ms", "Projection.jittered_ms : I64, I64 -> HedgeDelay", &[p("min_ms", "I64", "Minimum hedge delay (ms)"), p("max_ms", "I64", "Maximum hedge delay (ms)")], "HedgeDelay", "Constructs a randomized jittered hedge delay (default 25..75 ms).", None),
            f("race_both", "Projection.race_both : HedgeDelay, Bool -> AccelerationPolicy", &[p("hedge_delay", "HedgeDelay", "Hedge delay"), p("cancel_loser", "Bool", "Cancel losing branch")], "AccelerationPolicy", "Configures hedged async racing between Parquet projection cache and origin.", None),
            f("cedar_enforced_shared", "Projection.cedar_enforced_shared : List(Str), List(Str) -> ProjectionSecuritySpec", &[p("rls_cols", "List(Str)", "RLS predicate columns"), p("cls_cols", "List(Str)", "CLS masked columns")], "ProjectionSecuritySpec", "Allows shared Parquet projection only when Cedar-generated UC policies are verified in-sync.", None),
            f("validate", "Projection.validate : ProjectionSpec -> Try(Str, Str)", &[p("spec", "ProjectionSpec", "Projection spec to validate")], "Try(Str, Str)", "Validates a ParquetProjectionSpec.", None),
        ],
    },

    // --- Data Engineering Patterns ---
    ModuleDoc {
        name: "Scd",
        category: ModuleCategory::DataPatterns,
        doc: "Slowly Changing Dimensions (Type 1, Type 2, and Bitemporal Type 2) SQL pattern compilers.",
        capability: None,
        functions: &[
            f("type1", "Scd.type1 : Record -> ModelDef", &[p("spec", "Record", "{ target, source, keys, tracked_cols }")], "ModelDef", "Compiles an SCD Type 1 merge model.", None),
            f("type2", "Scd.type2 : Record -> ModelDef", &[p("spec", "Record", "{ target, source, keys, tracked_cols, valid_from_col }")], "ModelDef", "Compiles an SCD Type 2 valid-time history model.", None),
            f("bitemporal", "Scd.bitemporal : Record -> ModelDef", &[p("spec", "Record", "Bitemporal SCD Type 2 specification")], "ModelDef", "Compiles a full bitemporal SCD Type 2 model.", None),
        ],
    },
    ModuleDoc {
        name: "Kimball",
        category: ModuleCategory::DataPatterns,
        doc: "Kimball star/snowflake schema Fact, Dimension, and Conformed Date/Time-Spine builders.",
        capability: None,
        functions: &[
            f("dimension", "Kimball.dimension : Record -> ModelDef", &[p("spec", "Record", "Dimension spec")], "ModelDef", "Builds a Kimball dimension table model with surrogate key hashing.", None),
            f("fact", "Kimball.fact : Record -> ModelDef", &[p("spec", "Record", "Fact spec")], "ModelDef", "Builds a Kimball fact table joining conformed dimensions.", None),
        ],
    },
    ModuleDoc {
        name: "Cdc",
        category: ModuleCategory::DataPatterns,
        doc: "Change Data Capture (Debezium/Iceberg/Delta CDC) deduplication and merge compilers.",
        capability: None,
        functions: &[
            f("apply", "Cdc.apply : Record -> ModelDef", &[p("spec", "Record", "CDC apply spec")], "ModelDef", "Compiles CDC insert/update/delete replay into a target table.", None),
        ],
    },
    ModuleDoc {
        name: "DataVault",
        category: ModuleCategory::DataPatterns,
        doc: "Data Vault 2.0 Hub, Link, Satellite, and Point-In-Time (PIT) builders.",
        capability: None,
        functions: &[
            f("hub", "DataVault.hub : Record -> ModelDef", &[p("spec", "Record", "Hub spec")], "ModelDef", "Builds a Data Vault 2.0 Hub model.", None),
            f("link", "DataVault.link : Record -> ModelDef", &[p("spec", "Record", "Link spec")], "ModelDef", "Builds a Data Vault 2.0 Link model.", None),
            f("satellite", "DataVault.satellite : Record -> ModelDef", &[p("spec", "Record", "Satellite spec")], "ModelDef", "Builds a Data Vault 2.0 Satellite model.", None),
        ],
    },
    ModuleDoc {
        name: "Medallion",
        category: ModuleCategory::DataPatterns,
        doc: "Bronze / Silver / Gold Medallion pipeline blueprint helpers.",
        capability: None,
        functions: &[],
    },
    ModuleDoc {
        name: "Incremental",
        category: ModuleCategory::DataPatterns,
        doc: "Incremental load strategies (Append, Merge, DeleteInsert, Microbatch) and watermarking.",
        capability: None,
        functions: &[],
    },
    ModuleDoc {
        name: "Semantic",
        category: ModuleCategory::DataPatterns,
        doc: "Semantic layer entities, dimensions, measures, derived metrics, SavedQueries, and dbt MetricFlow YAML interoperability.",
        capability: None,
        functions: &[
            f("bundle", "Semantic.bundle : Record -> SemanticBundleSpec", &[p("spec", "Record", "{ id, entities, metrics, saved_queries }")], "SemanticBundleSpec", "Declares a governable Semantic Layer bundle compatible with dxp-domain & MetricFlow.", None),
            f("to_metricflow_yaml", "Semantic.to_metricflow_yaml : SemanticBundleSpec -> Str", &[p("bundle", "SemanticBundleSpec", "Semantic bundle")], "Str", "Exports a Roc SemanticBundleSpec to dbt MetricFlow YAML.", None),
        ],
    },

    // --- Flow & Railway-Oriented Programming ---
    ModuleDoc {
        name: "Flow",
        category: ModuleCategory::FlowRop,
        doc: "Native DAG workflow and Railway-Oriented Programming (ROP) combinators with transient retry, fan-out, SQL steps, Saga compensation, and HITL gates.",
        capability: None,
        functions: &[
            f("start", "Flow.start : a -> Flow(a, e)", &[p("input", "a", "Initial pipeline input value")], "Flow(a, e)", "Starts a railway Flow on the `Ok` track.", Some("Flow.start(${1:input})")),
            f("step", "Flow.step : Flow(a, e), Str, (a -> Try(b, e)) -> Flow(b, e)", &[p("flow", "Flow(a, e)", "Upstream flow"), p("name", "Str", "Step identifier"), p("f", "a -> Try(b, e)", "Step function")], "Flow(b, e)", "Executes a named step when on the `Ok` track; bypasses on `Err`.", Some("Flow.step(\"${1:step_name}\", |ctx| Ok(${2:ctx}))")),
            f("sql_step", "Flow.sql_step : Flow(a, e), Str, SqlQuerySpec -> Flow(SqlResult, e)", &[p("flow", "Flow(a, e)", "Upstream flow"), p("name", "Str", "SQL step name"), p("spec", "SqlQuerySpec", "SQL query or Model spec")], "Flow(SqlResult, e)", "Compiles and executes an independently schedulable DataFusion / remote SQL step.", Some("Flow.sql_step(\"${1:transform}\", ${2:sql_spec})")),
            f("fan_out", "Flow.fan_out : Flow(a, e), List((Str, (a -> Try(b, e)))) -> Flow(List(b), e)", &[p("flow", "Flow(a, e)", "Upstream flow"), p("branches", "List((Str, Fn))", "Parallel branch list")], "Flow(List(b), e)", "Runs independent branches concurrently and joins results.", None),
            f("with_retry", "Flow.with_retry : Flow(a, e), Record -> Flow(a, e)", &[p("flow", "Flow(a, e)", "Flow"), p("policy", "Record", "{ max_attempts, base_ms, jitter }")], "Flow(a, e)", "Configures exponential backoff retries for transient errors.", Some("Flow.with_retry({ max_attempts: 3, base_ms: 250 })")),
            f("with_saga", "Flow.with_saga : Flow(a, e), Str, (a -> Try({}, e)) -> Flow(a, e)", &[p("flow", "Flow(a, e)", "Flow"), p("name", "Str", "Compensator name"), p("undo", "a -> Try({}, e)", "Reverse compensation handler")], "Flow(a, e)", "Registers a reverse-order Saga compensator run automatically if a downstream step fails.", None),
            f("hitl_gate", "Flow.hitl_gate : Flow(a, e), Str, Record -> Flow(a, e)", &[p("flow", "Flow(a, e)", "Flow"), p("gate_id", "Str", "Approval gate identifier"), p("meta", "Record", "Prompt & approver metadata")], "Flow(a, e)", "Checkpoints execution and pauses for Human-In-The-Loop approval before resuming.", None),
            f("recover", "Flow.recover : Flow(a, e), (e -> Try(a, e2)) -> Flow(a, e2)", &[p("flow", "Flow(a, e)", "Flow"), p("handler", "e -> Try(a, e2)", "Error recovery handler")], "Flow(a, e2)", "Handles an `Err` track value and optionally switches back to `Ok`.", None),
            f("tap", "Flow.tap : Flow(a, e), (a -> {}) -> Flow(a, e)", &[p("flow", "Flow(a, e)", "Flow"), p("observer", "a -> {}", "Side-effect-free telemetry/logging tap")], "Flow(a, e)", "Observes the `Ok` value without altering it.", None),
            f_eff("run!", "Flow.run! : Flow(a, e) -> Try(a, FlowError)", &[p("flow", "Flow(a, e)", "Flow to execute")], "Try(a, FlowError)", "Executes the composed Flow DAG and returns the final railway result.", Some("Flow.run!")),
        ],
    },

    // --- Event Orchestration, Calendars & Connectors ---
    ModuleDoc { name: "Asset", category: ModuleCategory::Orchestration, doc: "Declarative data asset definitions and WAP staging specifications.", capability: None, functions: &[] },
    ModuleDoc { name: "Calendar", category: ModuleCategory::Orchestration, doc: "Multi-jurisdiction trading calendars, holidays, and security halt rules.", capability: None, functions: &[] },
    ModuleDoc { name: "Connect", category: ModuleCategory::Orchestration, doc: "Declarative connector sync and webhook ingestion specs.", capability: None, functions: &[] },
    ModuleDoc { name: "ContractVerify", category: ModuleCategory::Orchestration, doc: "ODCS data contract verification and drift proposal rules.", capability: None, functions: &[] },
    ModuleDoc { name: "Rights", category: ModuleCategory::Orchestration, doc: "Computable ODRL/SPDX usage rights, restrictions, obligations, Legal Holds, and 1-to-Many economic deprecation plans.", capability: None, functions: &[] },
    ModuleDoc { name: "Unstructured", category: ModuleCategory::Orchestration, doc: "Multi-domain internal and external unstructured source ingestion specs (UntrustedDmz CDR detonation and PrivateCore).", capability: None, functions: &[] },
    ModuleDoc { name: "Deps", category: ModuleCategory::Orchestration, doc: "Asset dependency barriers and freshness SLAs.", capability: None, functions: &[] },
    ModuleDoc { name: "LatePolicy", category: ModuleCategory::Orchestration, doc: "Late-arriving event quarantine and watermark lateness policies.", capability: None, functions: &[] },
    ModuleDoc { name: "Partition", category: ModuleCategory::Orchestration, doc: "Partitioning schemes (time, hash, range, key-space).", capability: None, functions: &[] },
    ModuleDoc { name: "Stream", category: ModuleCategory::Orchestration, doc: "Event-time tumbling, sliding, and session streaming window specifications.", capability: None, functions: &[] },
    ModuleDoc { name: "Trigger", category: ModuleCategory::Orchestration, doc: "Declarative Cron, UpstreamWapCommit, and TopicWatermark triggers.", capability: None, functions: &[] },

    // --- HTML DSL & Web Components ---
    ModuleDoc {
        name: "Html",
        category: ModuleCategory::HtmlDsl,
        doc: "Type-safe HTML5 & SVG Virtual DOM DSL targeting both SSR (`--emit=rs`) and browser/VS Code Webview `RocElement` Web Components (`--emit=js`).",
        capability: None,
        functions: &[
            f("div", "Html.div : List(Attr(msg)), List(Node(msg)) -> Node(msg)", &[p("attrs", "List(Attr(msg))", "HTML attributes"), p("children", "List(Node(msg))", "Child nodes")], "Node(msg)", "Creates a `<div>` element.", Some("Html.div([${1}], [\n    ${2}\n])")),
            f("span", "Html.span : List(Attr(msg)), List(Node(msg)) -> Node(msg)", &[p("attrs", "List(Attr(msg))", "Attributes"), p("children", "List(Node(msg))", "Children")], "Node(msg)", "Creates a `<span>` element.", None),
            f("button", "Html.button : List(Attr(msg)), List(Node(msg)) -> Node(msg)", &[p("attrs", "List(Attr(msg))", "Attributes"), p("children", "List(Node(msg))", "Children")], "Node(msg)", "Creates a `<button>` element.", Some("Html.button([Attr.on_click(${1:Msg})], [Html.text(\"${2:Label}\")])")),
            f("text", "Html.text : Str -> Node(msg)", &[p("content", "Str", "Escaped text content")], "Node(msg)", "Creates an XSS-escaped text node.", Some("Html.text(\"${1}\")")),
            f("table", "Html.table : List(Attr(msg)), List(Node(msg)) -> Node(msg)", &[p("attrs", "List(Attr(msg))", "Attributes"), p("children", "List(Node(msg))", "Children")], "Node(msg)", "Creates a `<table>` element.", None),
            f("textarea", "Html.textarea : List(Attr(msg)), List(Node(msg)) -> Node(msg)", &[p("attrs", "List(Attr(msg))", "Attributes"), p("children", "List(Node(msg))", "Children")], "Node(msg)", "Creates a `<textarea>` element.", None),
            f("mount", "Html.mount : Str, List(Attr(msg)) -> Node(msg)", &[p("id", "Str", "Mount island key"), p("attrs", "List(Attr(msg))", "Attributes")], "Node(msg)", "Declares a `data-ignore-morph` mount island for third-party canvas/SVG charts (ECharts, Mermaid).", None),
        ],
    },
    ModuleDoc {
        name: "Attr",
        category: ModuleCategory::HtmlDsl,
        doc: "Typed HTML attributes and TEA event handlers (`on_click`, `on_input`, `class`, `style`, `data-*`).",
        capability: None,
        functions: &[
            f("class", "Attr.class : Str -> Attr(msg)", &[p("name", "Str", "CSS class list")], "Attr(msg)", "Sets the `class` attribute.", Some("Attr.class(\"${1}\")")),
            f("id", "Attr.id : Str -> Attr(msg)", &[p("value", "Str", "DOM element id")], "Attr(msg)", "Sets the `id` attribute.", None),
            f("value", "Attr.value : Str -> Attr(msg)", &[p("val", "Str", "Controlled input value")], "Attr(msg)", "Sets input/textarea value.", None),
            f("disabled", "Attr.disabled : Bool -> Attr(msg)", &[p("flag", "Bool", "Disabled state")], "Attr(msg)", "Toggles the boolean `disabled` attribute.", None),
            f("on_click", "Attr.on_click : msg -> Attr(msg)", &[p("msg", "msg", "Message dispatched on click")], "Attr(msg)", "Dispatches `msg` on DOM click.", Some("Attr.on_click(${1:Clicked})")),
            f("on_input", "Attr.on_input : (Str -> msg) -> Attr(msg)", &[p("to_msg", "Str -> msg", "Value-to-message mapper")], "Attr(msg)", "Dispatches `to_msg(event.target.value)` on input.", Some("Attr.on_input(${1:SetInput})")),
        ],
    },
    ModuleDoc {
        name: "Ui",
        category: ModuleCategory::HtmlDsl,
        doc: "The Elm Architecture (TEA) commands & subscriptions for `RocElement` Web Components and VS Code Webviews.",
        capability: None,
        functions: &[
            f("none", "Ui.none : Cmd(msg)", &[], "Cmd(msg)", "No-op command.", None),
            f("batch", "Ui.batch : List(Cmd(msg)) -> Cmd(msg)", &[p("cmds", "List(Cmd(msg))", "Commands to batch")], "Cmd(msg)", "Batches multiple TEA commands.", None),
            f("sub_none", "Ui.sub_none : Sub(msg)", &[], "Sub(msg)", "Empty subscription.", None),
            f("post_vscode_message", "Ui.post_vscode_message : Str -> Cmd(msg)", &[p("json_payload", "Str", "JSON message sent to VS Code Extension Host")], "Cmd(msg)", "Posts a message from a Roc Webview to the VS Code Extension Host (`vscode.postMessage`).", Some("Ui.post_vscode_message(${1:payload})")),
            f("on_vscode_message", "Ui.on_vscode_message : (Str -> msg) -> Sub(msg)", &[p("decode", "Str -> msg", "Decoder receiving JSON stringified `MessageEvent.data`")], "Sub(msg)", "Subscribes to messages sent from the VS Code Extension Host (`window` `message` event).", Some("Ui.on_vscode_message(${1:HostMessage})")),
            f("save_vscode_state", "Ui.save_vscode_state : Str -> Cmd(msg)", &[p("state_json", "Str", "Serialized Webview state")], "Cmd(msg)", "Persists Webview state via `vscode.setState` across tab hides.", None),
            f("dispatch_event", "Ui.dispatch_event : Str, Str -> Cmd(msg)", &[p("name", "Str", "CustomEvent name"), p("detail_json", "Str", "JSON detail")], "Cmd(msg)", "Dispatches a bubbling CustomEvent from the Web Component.", None),
        ],
    },
    ModuleDoc { name: "Datastar", category: ModuleCategory::HtmlDsl, doc: "Datastar hypermedia attribute and SSE patch helpers.", capability: None, functions: &[] },

    // --- Service & Protocol Modules ---
    ModuleDoc { name: "Flight", category: ModuleCategory::ServiceProtocol, doc: "Apache Arrow Flight & Flight SQL protocol helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Grpc", category: ModuleCategory::ServiceProtocol, doc: "gRPC service and metadata helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Ws", category: ModuleCategory::ServiceProtocol, doc: "WebSocket handler helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Sse", category: ModuleCategory::ServiceProtocol, doc: "Server-Sent Events helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Response", category: ModuleCategory::ServiceProtocol, doc: "HTTP response constructors for `roc-forge-serve`.", capability: None, functions: &[] },
    ModuleDoc { name: "Call", category: ModuleCategory::ServiceProtocol, doc: "Service call & RPC dispatch helpers.", capability: None, functions: &[] },

    // --- Core Standard Library ---
    ModuleDoc {
        name: "Str",
        category: ModuleCategory::CoreStd,
        doc: "UTF-8 string manipulation functions.",
        capability: None,
        functions: &[
            f("is_empty", "Str.is_empty : Str -> Bool", &[p("s", "Str", "String")], "Bool", "Returns `True` if string length is 0.", None),
            f("concat", "Str.concat : Str, Str -> Str", &[p("a", "Str", "First"), p("b", "Str", "Second")], "Str", "Concatenates two strings.", None),
            f("join_with", "Str.join_with : List(Str), Str -> Str", &[p("items", "List(Str)", "Strings"), p("sep", "Str", "Separator")], "Str", "Joins strings with a separator.", None),
            f("split_on", "Str.split_on : Str, Str -> List(Str)", &[p("s", "Str", "Input"), p("sep", "Str", "Delimiter")], "List(Str)", "Splits string on delimiter.", None),
            f("trim", "Str.trim : Str -> Str", &[p("s", "Str", "Input")], "Str", "Trims leading and trailing whitespace.", None),
            f("contains", "Str.contains : Str, Str -> Bool", &[p("s", "Str", "Haystack"), p("needle", "Str", "Needle")], "Bool", "Checks substring containment.", None),
            f("replace_each", "Str.replace_each : Str, Str, Str -> Str", &[p("s", "Str", "Input"), p("from", "Str", "Pattern"), p("to", "Str", "Replacement")], "Str", "Replaces all occurrences.", None),
            f("to_i64", "Str.to_i64 : Str -> Try(I64, [InvalidNumStr])", &[p("s", "Str", "Numeric string")], "Try(I64, [InvalidNumStr])", "Parses a 64-bit signed integer.", None),
            f("to_f64", "Str.to_f64 : Str -> Try(F64, [InvalidNumStr])", &[p("s", "Str", "Numeric string")], "Try(F64, [InvalidNumStr])", "Parses a 64-bit float.", None),
        ],
    },
    ModuleDoc {
        name: "List",
        category: ModuleCategory::CoreStd,
        doc: "Immutable sequence combinators (`map`, `keep_if`, `fold`, `len`, `sort_with`, `par_map`).",
        capability: None,
        functions: &[
            f("len", "List.len : List(a) -> U64", &[p("list", "List(a)", "Input list")], "U64", "Returns the number of elements.", None),
            f("map", "List.map : List(a), (a -> b) -> List(b)", &[p("list", "List(a)", "Input list"), p("f", "a -> b", "Transform function")], "List(b)", "Transforms each element.", Some("List.map(|x| ${1:x})")),
            f("par_map", "List.par_map : List(a), (a -> b) -> List(b)", &[p("list", "List(a)", "Input list"), p("f", "a -> b", "Pure transform")], "List(b)", "Maps elements concurrently across worker threads preserving order.", None),
            f("keep_if", "List.keep_if : List(a), (a -> Bool) -> List(a)", &[p("list", "List(a)", "Input list"), p("pred", "a -> Bool", "Predicate")], "List(a)", "Keeps elements matching `pred`.", None),
            f("fold", "List.fold : List(a), s, (s, a -> s) -> s", &[p("list", "List(a)", "Input list"), p("init", "s", "Initial accumulator"), p("step", "s, a -> s", "Folder function")], "s", "Left-folds a list into a single value.", None),
            f("append", "List.append : List(a), a -> List(a)", &[p("list", "List(a)", "List"), p("item", "a", "Element")], "List(a)", "Appends one element.", None),
            f("concat", "List.concat : List(a), List(a) -> List(a)", &[p("a", "List(a)", "First"), p("b", "List(a)", "Second")], "List(a)", "Concatenates two lists.", None),
            f("get", "List.get : List(a), U64 -> Try(a, [OutOfBounds])", &[p("list", "List(a)", "List"), p("idx", "U64", "Index")], "Try(a, [OutOfBounds])", "Safely indexes an element.", None),
        ],
    },
    ModuleDoc {
        name: "Dict",
        category: ModuleCategory::CoreStd,
        doc: "Immutable key-value maps.",
        capability: None,
        functions: &[
            f("empty", "Dict.empty : {} -> Dict(k, v)", &[], "Dict(k, v)", "Creates an empty dictionary.", None),
            f("insert", "Dict.insert : Dict(k, v), k, v -> Dict(k, v)", &[p("dict", "Dict(k, v)", "Dictionary"), p("k", "k", "Key"), p("v", "v", "Value")], "Dict(k, v)", "Inserts or overwrites a key.", None),
            f("get", "Dict.get : Dict(k, v), k -> Try(v, [KeyNotFound])", &[p("dict", "Dict(k, v)", "Dictionary"), p("k", "k", "Key")], "Try(v, [KeyNotFound])", "Looks up a key.", None),
        ],
    },
    ModuleDoc { name: "Set", category: ModuleCategory::CoreStd, doc: "Immutable unique-value sets.", capability: None, functions: &[] },
    ModuleDoc { name: "Bool", category: ModuleCategory::CoreStd, doc: "Boolean constants (`Bool.true`, `Bool.false`) and logic helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Num", category: ModuleCategory::CoreStd, doc: "Numeric conversions and arithmetic utilities.", capability: None, functions: &[] },
    ModuleDoc { name: "I64", category: ModuleCategory::CoreStd, doc: "Signed 64-bit integer utilities.", capability: None, functions: &[] },
    ModuleDoc { name: "U64", category: ModuleCategory::CoreStd, doc: "Unsigned 64-bit integer utilities.", capability: None, functions: &[] },
    ModuleDoc { name: "U8", category: ModuleCategory::CoreStd, doc: "Unsigned 8-bit integer utilities.", capability: None, functions: &[] },
    ModuleDoc { name: "F64", category: ModuleCategory::CoreStd, doc: "IEEE-754 64-bit floating-point utilities.", capability: None, functions: &[] },
    ModuleDoc { name: "Math", category: ModuleCategory::CoreStd, doc: "Mathematical functions (`sqrt`, `pow`, `log`, `abs`, `round`, `floor`, `ceil`).", capability: None, functions: &[] },
    ModuleDoc {
        name: "Result",
        category: ModuleCategory::CoreStd,
        doc: "Railway `Ok(a) | Err(e)` combinators (`map_ok`, `map_err`, `try`, `with_default`).",
        capability: None,
        functions: &[
            f("map_ok", "Result.map_ok : Try(a, e), (a -> b) -> Try(b, e)", &[p("res", "Try(a, e)", "Result"), p("f", "a -> b", "Mapper")], "Try(b, e)", "Transforms the `Ok` value.", None),
            f("map_err", "Result.map_err : Try(a, e), (e -> e2) -> Try(a, e2)", &[p("res", "Try(a, e)", "Result"), p("f", "e -> e2", "Error mapper")], "Try(a, e2)", "Transforms the `Err` value.", None),
            f("try", "Result.try : Try(a, e), (a -> Try(b, e)) -> Try(b, e)", &[p("res", "Try(a, e)", "Result"), p("f", "a -> Try(b, e)", "Chained fallible step")], "Try(b, e)", "Chains a fallible operation.", None),
            f("with_default", "Result.with_default : Try(a, e), a -> a", &[p("res", "Try(a, e)", "Result"), p("default", "a", "Fallback")], "a", "Unwraps `Ok` or returns `default`.", None),
        ],
    },
    ModuleDoc { name: "Try", category: ModuleCategory::CoreStd, doc: "Roc 0.1.0 `Try(ok, err)` result combinator module.", capability: None, functions: &[] },
    ModuleDoc {
        name: "Json",
        category: ModuleCategory::CoreStd,
        doc: "JSON encoding and decoding for Roc values.",
        capability: None,
        functions: &[
            f("encode", "Json.encode : a -> Str", &[p("val", "a", "Value to serialize")], "Str", "Serializes a Roc value to a JSON string.", Some("Json.encode(${1:val})")),
            f("decode", "Json.decode : Str -> Try(a, Str)", &[p("json", "Str", "JSON text")], "Try(a, Str)", "Parses a JSON string into a Roc value.", Some("Json.decode(${1:raw})")),
        ],
    },
    ModuleDoc { name: "Regex", category: ModuleCategory::CoreStd, doc: "Regular expression matching and capture helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Intl", category: ModuleCategory::CoreStd, doc: "Internationalization and locale formatting helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Expect", category: ModuleCategory::CoreStd, doc: "Inline test assertion helpers for `roc-forge test`.", capability: None, functions: &[] },

    // --- JS / Browser Interop & Async ---
    ModuleDoc {
        name: "Js",
        category: ModuleCategory::HtmlDsl,
        doc: "JavaScript interop intrinsics (`Js.await`, `Js.promise`, `Js.console_log`).",
        capability: None,
        functions: &[
            f_eff("await!", "Js.await! : Promise(a) -> a", &[p("promise", "Promise(a)", "JavaScript Promise / Thenable")], "a", "Awaits a JavaScript Promise inside an `async` Roc function.", Some("Js.await!(${1:promise})")),
        ],
    },
    ModuleDoc { name: "JsJson", category: ModuleCategory::HtmlDsl, doc: "Zero-copy JS JSON interop.", capability: None, functions: &[] },
    ModuleDoc { name: "JsDict", category: ModuleCategory::HtmlDsl, doc: "JavaScript object dictionary interop.", capability: None, functions: &[] },
    ModuleDoc { name: "Async", category: ModuleCategory::ServiceProtocol, doc: "Async task and concurrency primitives.", capability: None, functions: &[] },
    ModuleDoc { name: "State", category: ModuleCategory::ServiceProtocol, doc: "Stateful service actor helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "PubSub", category: ModuleCategory::ServiceProtocol, doc: "Publish/subscribe messaging helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Http", category: ModuleCategory::CliHost, doc: "HTTP client/server helpers.", capability: Some("Http"), functions: &[] },
    ModuleDoc { name: "Rest", category: ModuleCategory::ServiceProtocol, doc: "REST route helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "GraphQl", category: ModuleCategory::ServiceProtocol, doc: "GraphQL query helpers.", capability: None, functions: &[] },
    ModuleDoc { name: "Data", category: ModuleCategory::CliHost, doc: "Arrow-accelerated Parquet, Delta, Iceberg, CSV, JSON, YAML & data-gen extension.", capability: Some("Data"), functions: &[] },
];

/// Returns all built-in module names registered in the catalog.
pub fn all_builtin_module_names() -> impl Iterator<Item = &'static str> {
    BUILTIN_CATALOG.iter().map(|m| m.name)
}

/// Looks up a built-in module by exact name.
#[must_use]
pub fn lookup_module(name: &str) -> Option<&'static ModuleDoc> {
    BUILTIN_CATALOG.iter().find(|m| m.name == name)
}

/// Looks up a built-in function by `(module, function)` name.
#[must_use]
pub fn lookup_function(module: &str, function: &str) -> Option<&'static FnDoc> {
    lookup_module(module)?
        .functions
        .iter()
        .find(|f| f.name == function)
}

/// Returns modules whose names start with `prefix` (case-insensitive).
pub fn search_modules(prefix: &str) -> impl Iterator<Item = &'static ModuleDoc> + '_ {
    let lower = prefix.to_ascii_lowercase();
    BUILTIN_CATALOG
        .iter()
        .filter(move |m| m.name.to_ascii_lowercase().starts_with(&lower))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_contains_core_sql_flow_html_and_pattern_modules() {
        for name in [
            "Sql",
            "Rel",
            "Model",
            "Temporal",
            "Maintenance",
            "Flow",
            "Scd",
            "Kimball",
            "Cdc",
            "DataVault",
            "Semantic",
            "Html",
            "Attr",
            "Ui",
            "Asset",
            "Calendar",
            "Connect",
            "Stream",
            "Trigger",
        ] {
            assert!(
                lookup_module(name).is_some(),
                "expected module `{name}` in BUILTIN_CATALOG"
            );
        }
        assert!(lookup_function("Model", "unit_test").is_some());
        assert!(lookup_function("Ui", "post_vscode_message").is_some());
        assert!(lookup_function("Flow", "sql_step").is_some());
    }

    #[test]
    fn parses_structured_extension_doc_signatures() {
        let parsed = parse_extension_doc_signature(
            "(sql: Str, params: Record) -> Try(List(Row), Str) — Execute SQL query",
        );
        assert_eq!(
            parsed.params,
            vec![
                ("sql".to_owned(), "Str".to_owned()),
                ("params".to_owned(), "Record".to_owned()),
            ]
        );
        assert_eq!(parsed.returns.as_deref(), Some("Try(List(Row), Str)"));
        assert_eq!(parsed.summary, "Execute SQL query");

        let plain = parse_extension_doc_signature("Lists pods in namespace");
        assert!(plain.params.is_empty());
        assert_eq!(plain.returns, None);
        assert_eq!(plain.summary, "Lists pods in namespace");
    }
}
