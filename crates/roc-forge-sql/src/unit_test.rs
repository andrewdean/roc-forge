//! Pure-Rust, dialect-aware SQL Model Unit Testing (`Model.unit_test`) compiler & row-diff engine.
//!
//! Replaces `dbt unit tests` without YAML boilerplate: engineers declare inline mock rows for any
//! `ref.<model>` or `src.<source>` input, and [`compile_unit_test_sql`] rewrites the model's SQL
//! AST to read from deterministic inline `WITH` fixture CTEs so the query executes in milliseconds
//! inside in-process `DataFusion` 56 (or any SQL engine) with zero external warehouse access.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::compiler::{SqlCompileContext, SqlQuerySpec, compile_sql_query};
use crate::model::ModelDef;
use crate::types::{ModelId, SqlDialect, SqlError, escape_sql_string};

/// Inline mock table fixture supplying synthetic rows for one `ref.*` or `src.*` dependency.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlMockFixture {
    /// Logical reference key: either a model ID (`"bronze_trades"` / `"ref.bronze_trades"`)
    /// or a governed source (`"src.pg.raw.trades"` / `"raw_trades"`).
    pub input: String,
    /// Optional explicit SQL column type overrides (`col -> "DOUBLE"|"BIGINT"|"VARCHAR"|"BOOLEAN"|"DATE"|"TIMESTAMP"`).
    #[serde(default)]
    pub column_types: BTreeMap<String, String>,
    /// Mock rows as JSON objects (`{"trade_id": "T1", "qty": 10.0, "price": 50.0}`).
    pub rows: Vec<BTreeMap<String, JsonValue>>,
}

/// Complete declarative unit test specification for a SQL [`ModelDef`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlUnitTestSpec {
    pub name: String,
    pub model: ModelDef,
    pub fixtures: Vec<SqlMockFixture>,
    pub expected_rows: Vec<BTreeMap<String, JsonValue>>,
    #[serde(default = "default_dialect")]
    pub dialect: SqlDialect,
    #[serde(default)]
    pub order_sensitive: bool,
    #[serde(default = "default_float_tol")]
    pub float_tolerance: f64,
}

const fn default_dialect() -> SqlDialect {
    SqlDialect::DataFusion
}

const fn default_float_tol() -> f64 {
    1e-6
}

/// One structured mismatch between expected and actual unit-test output rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlRowMismatch {
    pub row_index: usize,
    pub column: Option<String>,
    pub expected: JsonValue,
    pub actual: JsonValue,
    pub message: String,
}

/// Compiled unit-test SQL ready for execution in `DataFusion` or any SQL engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledUnitTestSql {
    pub test_name: String,
    pub model_id: String,
    pub rendered_sql: String,
    pub mocked_inputs: Vec<String>,
}

/// Final outcome of executing a [`SqlUnitTestSpec`] and comparing actual vs expected rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlUnitTestOutcome {
    pub test_name: String,
    pub model_id: String,
    pub passed: bool,
    pub rendered_sql: String,
    pub expected_row_count: usize,
    pub actual_row_count: usize,
    pub actual_rows: Vec<BTreeMap<String, JsonValue>>,
    pub mismatches: Vec<SqlRowMismatch>,
}

/// Compiles a [`SqlUnitTestSpec`] into a self-contained SQL query whose `ref.*` and `src.*`
/// inputs are replaced by inline fixture CTEs (`SELECT ... UNION ALL SELECT ...`).
pub fn compile_unit_test_sql(spec: &SqlUnitTestSpec) -> Result<CompiledUnitTestSql, SqlError> {
    let mut ctx = SqlCompileContext {
        dialect: spec.dialect,
        env: "unit_test".to_owned(),
        ..SqlCompileContext::default()
    };
    let mut fixture_ctes: Vec<(String, SqlQuerySpec)> = Vec::new();
    let mut mocked_inputs: Vec<String> = Vec::new();

    for (idx, fix) in spec.fixtures.iter().enumerate() {
        let cte_name = format!("__mock_input_{idx}");
        let fixture_sql = render_fixture_select_sql(fix, spec.dialect)?;
        fixture_ctes.push((cte_name.clone(), SqlQuerySpec::new(fixture_sql)));
        mocked_inputs.push(fix.input.clone());

        let trimmed = fix.input.trim();
        if let Some(mid_raw) = trimmed.strip_prefix("ref.") {
            let mid = ModelId::parse(mid_raw)?;
            ctx.model_targets.insert(mid, cte_name);
        } else if trimmed.starts_with("src.") {
            ctx.source_targets.insert(trimmed.to_owned(), cte_name);
        } else {
            // Bind both as a model ref (`ref.<name>`) AND as a source target (`src.<name>`)
            if let Ok(mid) = ModelId::parse(trimmed) {
                ctx.model_targets.insert(mid, cte_name.clone());
            }
            ctx.source_targets
                .insert(format!("src.{trimmed}"), cte_name.clone());
            ctx.source_targets.insert(trimmed.to_owned(), cte_name);
        }
    }

    // Attach fixture CTEs before any existing CTEs on the model's query
    let mut test_query = spec.model.query.clone();
    test_query.materialization = crate::types::Materialization::Ephemeral;
    let existing_ctes = std::mem::take(&mut test_query.ctes);
    for (cte_name, cte_q) in fixture_ctes {
        test_query = test_query.with_cte(cte_name, cte_q)?;
    }
    for c in existing_ctes {
        test_query.ctes.push(c);
    }

    let compiled = compile_sql_query(&test_query, &ctx)?;
    Ok(CompiledUnitTestSql {
        test_name: spec.name.clone(),
        model_id: spec.model.id.as_str().to_owned(),
        rendered_sql: compiled.rendered_sql,
        mocked_inputs,
    })
}

fn render_fixture_select_sql(
    fix: &SqlMockFixture,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    // Collect deterministic ordered column union across column_types and rows
    let mut col_names: Vec<String> = Vec::new();
    for k in fix.column_types.keys() {
        if !col_names.contains(k) {
            col_names.push(k.clone());
        }
    }
    for row in &fix.rows {
        for k in row.keys() {
            if !col_names.contains(k) {
                col_names.push(k.clone());
            }
        }
    }
    if col_names.is_empty() {
        return Err(SqlError::InvalidSpec(format!(
            "mock fixture `{}` must define at least one row or column_types entry",
            fix.input
        )));
    }

    let quote_col = |c: &str| match dialect {
        SqlDialect::Databricks => format!("`{}`", c.replace('`', "``")),
        _ => format!("\"{}\"", c.replace('"', "\"\"")),
    };

    if fix.rows.is_empty() {
        // Empty typed relation (`WHERE 1 = 0`)
        let exprs: Vec<String> = col_names
            .iter()
            .map(|c| {
                let ty = fix
                    .column_types
                    .get(c)
                    .map_or("VARCHAR", String::as_str);
                format!("CAST(NULL AS {ty}) AS {}", quote_col(c))
            })
            .collect();
        return Ok(format!("SELECT {} WHERE 1 = 0", exprs.join(", ")));
    }

    let mut selects = Vec::with_capacity(fix.rows.len());
    for (r_idx, row) in fix.rows.iter().enumerate() {
        let exprs: Vec<String> = col_names
            .iter()
            .map(|c| {
                let val = row.get(c).unwrap_or(&JsonValue::Null);
                let ty_hint = fix.column_types.get(c).map(String::as_str);
                let lit = json_to_sql_literal(val, ty_hint);
                if r_idx == 0 {
                    format!("{lit} AS {}", quote_col(c))
                } else {
                    lit
                }
            })
            .collect();
        selects.push(format!("SELECT {}", exprs.join(", ")));
    }
    Ok(selects.join("\nUNION ALL\n"))
}

fn json_to_sql_literal(val: &JsonValue, ty_hint: Option<&str>) -> String {
    match val {
        JsonValue::Null => {
            let ty = ty_hint.unwrap_or("VARCHAR");
            format!("CAST(NULL AS {ty})")
        }
        JsonValue::Bool(b) => {
            if *b {
                "TRUE".to_owned()
            } else {
                "FALSE".to_owned()
            }
        }
        JsonValue::Number(n) => {
            let raw = n.to_string();
            match ty_hint.map(str::to_ascii_uppercase).as_deref() {
                Some("DOUBLE" | "FLOAT" | "FLOAT64") => format!("CAST({raw} AS DOUBLE)"),
                Some("BIGINT" | "INT" | "INT64") => format!("CAST({raw} AS BIGINT)"),
                _ => raw,
            }
        }
        JsonValue::String(s) => match ty_hint.map(str::to_ascii_uppercase).as_deref() {
            Some("DATE") => format!("DATE {}", escape_sql_string(s)),
            Some("TIMESTAMP" | "TIMESTAMPTZ") => format!("TIMESTAMP {}", escape_sql_string(s)),
            _ => escape_sql_string(s),
        },
        other => escape_sql_string(&other.to_string()),
    }
}

/// Compares actual output rows against expected rows with configurable order sensitivity and
/// floating-point tolerance (`float_tolerance`).
#[must_use]
pub fn diff_expected_rows(
    expected: &[BTreeMap<String, JsonValue>],
    actual: &[BTreeMap<String, JsonValue>],
    order_sensitive: bool,
    float_tolerance: f64,
) -> Vec<SqlRowMismatch> {
    let mut mismatches = Vec::new();
    if expected.len() != actual.len() {
        mismatches.push(SqlRowMismatch {
            row_index: 0,
            column: None,
            expected: JsonValue::from(expected.len()),
            actual: JsonValue::from(actual.len()),
            message: format!(
                "row count mismatch: expected {} row(s), got {} row(s)",
                expected.len(),
                actual.len()
            ),
        });
        return mismatches;
    }

    let mut exp_rows: Vec<&BTreeMap<String, JsonValue>> = expected.iter().collect();
    let mut act_rows: Vec<&BTreeMap<String, JsonValue>> = actual.iter().collect();

    if !order_sensitive {
        exp_rows.sort_by_key(|r| canonical_row_sort_key(r));
        act_rows.sort_by_key(|r| canonical_row_sort_key(r));
    }

    for (idx, (exp, act)) in exp_rows.iter().zip(act_rows.iter()).enumerate() {
        for (col, exp_val) in *exp {
            let act_val = act
                .get(col)
                .or_else(|| {
                    act.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(col))
                        .map(|(_, v)| v)
                })
                .unwrap_or(&JsonValue::Null);
            if !json_values_match(exp_val, act_val, float_tolerance) {
                mismatches.push(SqlRowMismatch {
                    row_index: idx,
                    column: Some(col.clone()),
                    expected: exp_val.clone(),
                    actual: act_val.clone(),
                    message: format!(
                        "row {idx} column `{col}` mismatch: expected {exp_val}, got {act_val}"
                    ),
                });
            }
        }
    }
    mismatches
}

fn canonical_row_sort_key(row: &BTreeMap<String, JsonValue>) -> String {
    row.iter()
        .map(|(k, v)| format!("{}={}", k.to_ascii_lowercase(), v))
        .collect::<Vec<_>>()
        .join("|")
}

fn json_values_match(exp: &JsonValue, act: &JsonValue, tol: f64) -> bool {
    if exp == act {
        return true;
    }
    if let (Some(ef), Some(af)) = (exp.as_f64(), act.as_f64()) {
        return (ef - af).abs() <= tol;
    }
    false
}
