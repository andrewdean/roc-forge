//! Kimball Dimensional Modeling compilers (Star & Snowflake Schemas):
//! - Date & Financial Trading Calendar Spine (`compile_date_spine_model`, `compile_role_playing_view`)
//! - Junk Dimensions (`compile_junk_dim_model`) & Snowflake-to-Star Flattening
//! - Transaction, Periodic Snapshot, Accumulating Snapshot, Factless Facts & Bridge Tables
//! - Point-in-time SCD2 / Bitemporal dimension SK lookups & Late-Arriving Dimension policies

use serde::{Deserialize, Serialize};

use crate::compiler::SqlQuerySpec;
use crate::model::{ModelDef, SqlCheckSeverity, SqlCheckSpec};
use crate::patterns::scd::CompiledPatternModel;
use crate::patterns::surrogate_key::{SurrogateKeyStrategy, compile_surrogate_key_expr};
use crate::types::{Ident, IncrementalStrategy, Materialization, SqlDialect, SqlError};

/// Temporal join mode when resolving a dimension surrogate key from a fact table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DimTemporalJoin {
    /// Join against current / Type 1 dimension row on natural key equality.
    #[default]
    Current,
    /// Point-in-time SCD Type 2 join: `event_time >= d.valid_from AND event_time < d.valid_to`
    /// (or `d.valid_to IS NULL` when adopting legacy nullable-end tables).
    AsOfEventTime {
        #[serde(default = "default_vf")]
        valid_from_col: Ident,
        #[serde(default = "default_vt")]
        valid_to_col: Ident,
        #[serde(default)]
        nullable_open_end: bool,
    },
}

fn default_vf() -> Ident {
    Ident::parse("valid_from").expect("valid constant")
}

fn default_vt() -> Ident {
    Ident::parse("valid_to").expect("valid constant")
}

/// Policy for resolving early-arriving facts whose natural key is not yet in the dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LateDimPolicy {
    /// Map unmatched rows to sentinel `'-1'` (`__UNKNOWN__`) via `COALESCE(..., '-1')`.
    #[default]
    UnknownMember,
    /// Assign a deterministic stub SK (`__STUB__`) for retroactive bitemporal backfill.
    StubAndBackfill,
    /// Strict `INNER JOIN` (rejects / drops unmatched facts).
    StrictInner,
}

/// Dimension foreign-key lookup specification inside a Kimball Fact builder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DimLookupSpec {
    /// Logical model name of the target dimension (resolved as `ref.<dim>`).
    pub dim_model: String,
    /// Natural key columns on the fact & dimension used to join.
    pub natural_key: Vec<Ident>,
    /// Surrogate key column name on the dimension (projected onto the fact).
    pub surrogate_key: Ident,
    #[serde(default)]
    pub temporal: DimTemporalJoin,
    #[serde(default)]
    pub late_policy: LateDimPolicy,
}

/// Specification for a Kimball Date & Financial Calendar Spine (`dim_date`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DateSpineSpec {
    pub id: String,
    pub start_date: String,
    pub end_date: String,
    #[serde(default = "default_calendar")]
    pub calendar: String,
    pub target: String,
}

fn default_calendar() -> String {
    "standard".to_owned()
}

/// Computes exact NYSE market holiday calendar dates (`YYYY-MM-DD`) across `[start_year, end_year]`
/// including New Year's Day, MLK Day, Presidents' Day, Good Friday, Memorial Day, Juneteenth (2022+),
/// Independence Day, Labor Day, Thanksgiving Day, and Christmas Day (with weekend observation rules).
#[must_use]
pub fn nyse_holidays_for_range(start_year: i32, end_year: i32) -> Vec<String> {
    let mut holidays = Vec::new();
    for year in start_year..=end_year {
        // Fixed-date holidays with NYSE Saturday->Friday / Sunday->Monday observation
        for (m, d) in [(1, 1), (7, 4), (12, 25)] {
            holidays.push(observed_us_holiday(year, m, d));
        }
        if year >= 2022 {
            holidays.push(observed_us_holiday(year, 6, 19)); // Juneteenth
        }
        // Floating weekday holidays
        holidays.push(format_ymd(year, 1, nth_weekday_of_month(year, 1, 1, 3))); // MLK Day (3rd Mon Jan)
        holidays.push(format_ymd(year, 2, nth_weekday_of_month(year, 2, 1, 3))); // Presidents' Day (3rd Mon Feb)
        let (gf_y, gf_m, gf_d) = good_friday(year);
        holidays.push(format_ymd(gf_y, gf_m, gf_d));
        holidays.push(format_ymd(year, 5, last_weekday_of_month(year, 5, 1))); // Memorial Day (last Mon May)
        holidays.push(format_ymd(year, 9, nth_weekday_of_month(year, 9, 1, 1))); // Labor Day (1st Mon Sep)
        holidays.push(format_ymd(year, 11, nth_weekday_of_month(year, 11, 4, 4))); // Thanksgiving (4th Thu Nov)
    }
    holidays.sort();
    holidays.dedup();
    holidays
}

/// Sakamoto's algorithm: day of week (`0 = Sunday .. 6 = Saturday`).
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
fn day_of_week(year: i32, month: u32, day: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let dow = (y + y / 4 - y / 100 + y / 400 + T[(month - 1) as usize] + day as i32) % 7;
    ((dow + 7) % 7) as u32
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        2 => if is_leap_year(year) { 29 } else { 28 },
        _ => 30,
    }
}

#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
fn add_days(year: i32, month: u32, day: u32, delta: i32) -> (i32, u32, u32) {
    let mut y = year;
    let mut m = month;
    let mut d = day as i32 + delta;
    while d < 1 {
        if m == 1 {
            y -= 1;
            m = 12;
        } else {
            m -= 1;
        }
        d += days_in_month(y, m) as i32;
    }
    while d > days_in_month(y, m) as i32 {
        d -= days_in_month(y, m) as i32;
        if m == 12 {
            y += 1;
            m = 1;
        } else {
            m += 1;
        }
    }
    (y, m, d as u32)
}

fn observed_us_holiday(year: i32, month: u32, day: u32) -> String {
    let (y, m, d) = match day_of_week(year, month, day) {
        6 => add_days(year, month, day, -1), // Saturday -> Friday
        0 => add_days(year, month, day, 1),  // Sunday -> Monday
        _ => (year, month, day),
    };
    format_ymd(y, m, d)
}

fn nth_weekday_of_month(year: i32, month: u32, weekday: u32, nth: u32) -> u32 {
    let first_dow = day_of_week(year, month, 1);
    let offset = (weekday + 7 - first_dow) % 7;
    1 + offset + (nth - 1) * 7
}

fn last_weekday_of_month(year: i32, month: u32, weekday: u32) -> u32 {
    let dim = days_in_month(year, month);
    let last_dow = day_of_week(year, month, dim);
    let back = (last_dow + 7 - weekday) % 7;
    dim - back
}

/// Meeus/Jones/Butcher Gregorian Easter algorithm minus 2 days = Good Friday.
#[allow(clippy::many_single_char_names, clippy::cast_sign_loss)]
fn good_friday(year: i32) -> (i32, u32, u32) {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = ((h + l - 7 * m + 114) / 31) as u32;
    let day = (((h + l - 7 * m + 114) % 31) + 1) as u32;
    add_days(year, month, day, -2)
}

fn format_ymd(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Compiles a dialect-native Kimball `dim_date` + Semantic Layer Time Spine model with exact
/// NYSE market holidays, `prev_trading_date`, `next_trading_date`, `t_plus_1_settle_date`,
/// and `t_plus_2_settle_date`.
pub fn compile_date_spine_model(
    spec: &DateSpineSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let generator_sql = match dialect {
        SqlDialect::PostgreSql => format!(
            "SELECT CAST(d AS DATE) AS calendar_date \
             FROM generate_series(DATE '{}', DATE '{}', INTERVAL '1 day') AS t(d)",
            spec.start_date, spec.end_date
        ),
        SqlDialect::DataFusion => format!(
            "SELECT CAST(d AS DATE) AS calendar_date \
             FROM UNNEST(generate_series(DATE '{}', DATE '{}', INTERVAL '1 day')) AS t(d)",
            spec.start_date, spec.end_date
        ),
        SqlDialect::Databricks => format!(
            "SELECT d AS calendar_date \
             FROM (SELECT EXPLODE(SEQUENCE(DATE '{}', DATE '{}', INTERVAL 1 DAY)) AS d) t",
            spec.start_date, spec.end_date
        ),
        SqlDialect::Snowflake => format!(
            "SELECT DATEADD(DAY, SEQ4(), DATE '{}') AS calendar_date \
             FROM TABLE(GENERATOR(ROWCOUNT => 4000)) \
             WHERE DATEADD(DAY, SEQ4(), DATE '{}') <= DATE '{}'",
            spec.start_date, spec.start_date, spec.end_date
        ),
    };

    let start_year = spec
        .start_date
        .get(..4)
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(2020);
    let end_year = spec
        .end_date
        .get(..4)
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(start_year)
        .min(start_year + 25);

    let cal_reg = crate::calendar::CalendarRegistry::with_standard_markets();
    let cal_expr = crate::calendar::CalendarExpr::parse(&spec.calendar).ok();
    let use_cal = cal_expr.is_some() && !spec.calendar.eq_ignore_ascii_case("standard");
    let (trading_expr, half_day_expr) = if let (true, Some(expr)) = (use_cal, cal_expr) {
        let holidays = cal_reg
            .closed_weekdays_in_years(&expr, start_year, end_year)
            .unwrap_or_default();
        let half_days = cal_reg
            .half_days_in_years(&expr, start_year, end_year)
            .unwrap_or_default();
        let t_expr = if holidays.is_empty() {
            "CASE WHEN EXTRACT(DOW FROM calendar_date) IN (0, 6) THEN FALSE ELSE TRUE END"
                .to_owned()
        } else {
            let hol_list = holidays
                .iter()
                .map(|h| format!("DATE '{h}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "CASE WHEN EXTRACT(DOW FROM calendar_date) IN (0, 6) OR calendar_date IN ({hol_list}) THEN FALSE ELSE TRUE END"
            )
        };
        let hd_expr = if half_days.is_empty() {
            "FALSE".to_owned()
        } else {
            let hd_list = half_days
                .iter()
                .map(|h| format!("DATE '{h}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("CASE WHEN calendar_date IN ({hd_list}) THEN TRUE ELSE FALSE END")
        };
        (t_expr, hd_expr)
    } else {
        ("TRUE".to_owned(), "FALSE".to_owned())
    };

    let sql = format!(
        "WITH __spine AS ({generator_sql}),\n\
         __cal AS (\n  \
         SELECT\n    \
           CAST(EXTRACT(YEAR FROM calendar_date) AS BIGINT) * 10000 \
             + CAST(EXTRACT(MONTH FROM calendar_date) AS BIGINT) * 100 \
             + CAST(EXTRACT(DAY FROM calendar_date) AS BIGINT) AS date_key,\n    \
           calendar_date,\n    \
           EXTRACT(YEAR FROM calendar_date) AS calendar_year,\n    \
           EXTRACT(QUARTER FROM calendar_date) AS calendar_quarter,\n    \
           EXTRACT(MONTH FROM calendar_date) AS calendar_month,\n    \
           EXTRACT(DAY FROM calendar_date) AS day_of_month,\n    \
           CASE WHEN EXTRACT(DOW FROM calendar_date) IN (0, 6) THEN TRUE ELSE FALSE END AS is_weekend,\n    \
           {trading_expr} AS is_trading_day,\n    \
           {half_day_expr} AS is_half_day\n  \
         FROM __spine\n),\n\
         __trading_seq AS (\n  \
         SELECT\n    \
           calendar_date AS t_date,\n    \
           LAG(calendar_date, 1) OVER (ORDER BY calendar_date) AS prev_t_date,\n    \
           LEAD(calendar_date, 1) OVER (ORDER BY calendar_date) AS t_plus_1_date,\n    \
           LEAD(calendar_date, 2) OVER (ORDER BY calendar_date) AS t_plus_2_date\n  \
         FROM __cal\n  \
         WHERE is_trading_day = TRUE\n)\n\
         SELECT\n  \
           c.date_key,\n  \
           c.calendar_date,\n  \
           c.calendar_year,\n  \
           c.calendar_quarter,\n  \
           c.calendar_month,\n  \
           c.day_of_month,\n  \
           c.is_weekend,\n  \
           c.is_trading_day,\n  \
           c.is_half_day,\n  \
           COALESCE(ts.prev_t_date, MAX(CASE WHEN c.is_trading_day THEN c.calendar_date END) OVER (ORDER BY c.calendar_date ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING)) AS prev_trading_date,\n  \
           COALESCE(ts.t_plus_1_date, MIN(CASE WHEN c.is_trading_day THEN c.calendar_date END) OVER (ORDER BY c.calendar_date ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING)) AS next_trading_date,\n  \
           ts.t_plus_1_date AS t_plus_1_settle_date,\n  \
           ts.t_plus_2_date AS t_plus_2_settle_date\n\
         FROM __cal c\n\
         LEFT JOIN __trading_seq ts ON c.calendar_date = ts.t_date"
    );

    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Table {
            target: spec.target.clone(),
        },
    )?;

    let checks = vec![
        SqlCheckSpec::NotNull {
            id: Ident::parse("nn_date_key")?,
            column: Ident::parse("date_key")?,
            severity: SqlCheckSeverity::Critical,
        },
        SqlCheckSpec::Unique {
            id: Ident::parse("uq_calendar_date")?,
            columns: vec![Ident::parse("calendar_date")?],
            severity: SqlCheckSeverity::Critical,
        },
    ];

    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "kimball_date_spine".to_owned(),
    })
}

/// Compiles a zero-copy Role-Playing Dimension view aliasing a base dimension (e.g. `dim_date` -> `dim_trade_date`).
pub fn compile_role_playing_view(
    view_id: &str,
    base_dim_model: &str,
    prefix: &str,
    columns: &[Ident],
    target: &str,
    dialect: SqlDialect,
) -> Result<ModelDef, SqlError> {
    let prefix_ident = Ident::parse(prefix)?;
    let cols = columns
        .iter()
        .map(|c| {
            let src = dialect.quote_ident(c);
            let aliased = Ident::parse(format!("{}_{}", prefix_ident.as_str(), c.as_str()))?;
            Ok(format!("{src} AS {}", dialect.quote_ident(&aliased)))
        })
        .collect::<Result<Vec<_>, SqlError>>()?;
    let sql = format!(
        "SELECT\n  {}\nFROM ref.{base_dim_model}",
        cols.join(",\n  ")
    );
    ModelDef::new(
        view_id,
        SqlQuerySpec::new(sql),
        Materialization::View {
            target: target.to_owned(),
        },
    )
}

/// Specification for a Kimball Junk Dimension collapsing low-cardinality flags.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JunkDimSpec {
    pub id: String,
    pub source_model: String,
    pub surrogate_key: Ident,
    #[serde(default)]
    pub sk_strategy: SurrogateKeyStrategy,
    pub flag_cols: Vec<Ident>,
    pub target: String,
}

/// Compiles a Kimball Junk Dimension (`SELECT DISTINCT <flags>` + deterministic SK).
pub fn compile_junk_dim_model(
    spec: &JunkDimSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.flag_cols.is_empty() {
        return Err(SqlError::InvalidSpec(
            "Junk dimension requires at least one flag column".to_owned(),
        ));
    }
    let sk_expr = compile_surrogate_key_expr(
        &spec.flag_cols,
        Some("f"),
        &spec.sk_strategy,
        true,
        dialect,
    )?;
    let flag_list = spec
        .flag_cols
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let flag_proj = spec
        .flag_cols
        .iter()
        .map(|c| format!("f.{}", dialect.quote_ident(c)))
        .collect::<Vec<_>>()
        .join(", ");

    let sql = format!(
        "WITH __flags AS (\n  SELECT DISTINCT {flag_list}\n  FROM ref.{}\n)\n\
         SELECT\n  {sk_expr} AS {},\n  {flag_proj}\nFROM __flags f",
        spec.source_model,
        dialect.quote_ident(&spec.surrogate_key)
    );
    let model = ModelDef::new(
        spec.id.clone(),
        SqlQuerySpec::new(sql),
        Materialization::Table {
            target: spec.target.clone(),
        },
    )?;
    let checks = vec![SqlCheckSpec::Unique {
        id: Ident::parse(format!("uq_{}", spec.surrogate_key.as_str()))?,
        columns: vec![spec.surrogate_key.clone()],
        severity: SqlCheckSeverity::Critical,
    }];
    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "kimball_junk_dim".to_owned(),
    })
}

/// Specification for a Kimball Fact Table (Transaction, Periodic Snapshot, Accumulating Snapshot, or Factless).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KimballFactSpec {
    pub id: String,
    pub fact_kind: String,
    pub source_query: SqlQuerySpec,
    pub grain: Vec<Ident>,
    #[serde(default)]
    pub event_time_col: Option<Ident>,
    #[serde(default)]
    pub degenerate_dims: Vec<Ident>,
    #[serde(default)]
    pub dim_lookups: Vec<DimLookupSpec>,
    #[serde(default)]
    pub measures: Vec<Ident>,
    /// Milestone timestamp columns (for `accumulating_snapshot` facts).
    #[serde(default)]
    pub milestone_cols: Vec<Ident>,
    pub target: String,
    #[serde(default)]
    pub wap_enabled: bool,
}

/// Compiles a Kimball Fact Table with automatic point-in-time / current dimension SK lookups
/// and late-arriving dimension fallback policies.
pub fn compile_kimball_fact_model(
    spec: &KimballFactSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    if spec.grain.is_empty() {
        return Err(SqlError::InvalidSpec(
            "Kimball fact requires at least one grain column".to_owned(),
        ));
    }

    let mut select_items: Vec<String> = Vec::new();
    let mut joins: Vec<String> = Vec::new();
    let mut emitted_cols: Vec<Ident> = Vec::new();

    for col in spec
        .grain
        .iter()
        .chain(spec.degenerate_dims.iter())
        .chain(spec.event_time_col.iter())
    {
        if !emitted_cols.contains(col) {
            select_items.push(format!("f.{}", dialect.quote_ident(col)));
            emitted_cols.push(col.clone());
        }
    }

    for (idx, lookup) in spec.dim_lookups.iter().enumerate() {
        let alias = format!("d{idx}");
        let sk_q = dialect.quote_ident(&lookup.surrogate_key);
        let join_kw = match lookup.late_policy {
            LateDimPolicy::StrictInner => "INNER JOIN",
            LateDimPolicy::UnknownMember | LateDimPolicy::StubAndBackfill => "LEFT JOIN",
        };
        let mut on_clauses: Vec<String> = lookup
            .natural_key
            .iter()
            .map(|nk| {
                let q = dialect.quote_ident(nk);
                format!("f.{q} = {alias}.{q}")
            })
            .collect();

        if let DimTemporalJoin::AsOfEventTime {
            valid_from_col,
            valid_to_col,
            nullable_open_end,
        } = &lookup.temporal
        {
            let ev_col = spec.event_time_col.as_ref().ok_or_else(|| {
                SqlError::InvalidSpec(format!(
                    "dim_lookup `{}` uses AsOfEventTime but fact `{}` has no event_time_col",
                    lookup.dim_model, spec.id
                ))
            })?;
            let ev_q = dialect.quote_ident(ev_col);
            let start_q = dialect.quote_ident(valid_from_col);
            let end_q = dialect.quote_ident(valid_to_col);
            on_clauses.push(format!("f.{ev_q} >= {alias}.{start_q}"));
            if *nullable_open_end {
                on_clauses.push(format!("({alias}.{end_q} IS NULL OR f.{ev_q} < {alias}.{end_q})"));
            } else {
                on_clauses.push(format!("f.{ev_q} < {alias}.{end_q}"));
            }
        }

        joins.push(format!(
            "{join_kw} ref.{} {alias} ON {}",
            lookup.dim_model,
            on_clauses.join(" AND ")
        ));

        let sk_proj = match lookup.late_policy {
            LateDimPolicy::StrictInner => format!("{alias}.{sk_q} AS {sk_q}"),
            LateDimPolicy::UnknownMember => format!("COALESCE({alias}.{sk_q}, '-1') AS {sk_q}"),
            LateDimPolicy::StubAndBackfill => {
                let stub = compile_surrogate_key_expr(
                    &lookup.natural_key,
                    Some("f"),
                    &SurrogateKeyStrategy::Sha256Hex32,
                    true,
                    dialect,
                )?;
                format!("COALESCE({alias}.{sk_q}, CONCAT('STUB:', {stub})) AS {sk_q}")
            }
        };
        select_items.push(sk_proj);
    }

    for m in &spec.measures {
        if !emitted_cols.contains(m) {
            select_items.push(format!("f.{}", dialect.quote_ident(m)));
            emitted_cols.push(m.clone());
        }
    }
    for ms in &spec.milestone_cols {
        if !emitted_cols.contains(ms) {
            select_items.push(format!("f.{}", dialect.quote_ident(ms)));
            emitted_cols.push(ms.clone());
        }
    }
    if spec.fact_kind.eq_ignore_ascii_case("factless") {
        select_items.push("1 AS \"event_count\"".to_owned());
    }

    let join_sql = if joins.is_empty() {
        String::new()
    } else {
        format!("\n{}", joins.join("\n"))
    };
    let sql = format!(
        "SELECT\n  {}\nFROM __fact_src f{join_sql}",
        select_items.join(",\n  ")
    );
    let query = SqlQuerySpec::new(sql).with_cte("__fact_src", spec.source_query.clone())?;

    let materialization = if spec.fact_kind.eq_ignore_ascii_case("accumulating_snapshot") {
        Materialization::Incremental {
            target: spec.target.clone(),
            strategy: IncrementalStrategy::Merge {
                unique_key: spec.grain.clone(),
                watermark_col: spec.event_time_col.clone(),
                update_cols: None,
            },
        }
    } else if spec.wap_enabled {
        Materialization::WapTable {
            target: spec.target.clone(),
            branch_prefix: format!("wap_{}", spec.id),
        }
    } else {
        Materialization::Table {
            target: spec.target.clone(),
        }
    };

    let model = ModelDef::new(spec.id.clone(), query, materialization)?;

    let mut checks = vec![SqlCheckSpec::Unique {
        id: Ident::parse(format!("uq_{}_grain", spec.id))?,
        columns: spec.grain.clone(),
        severity: SqlCheckSeverity::Critical,
    }];
    for lookup in &spec.dim_lookups {
        checks.push(SqlCheckSpec::NotNull {
            id: Ident::parse(format!("nn_{}", lookup.surrogate_key.as_str()))?,
            column: lookup.surrogate_key.clone(),
            severity: SqlCheckSeverity::Critical,
        });
    }

    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: format!("kimball_{}_fact", spec.fact_kind),
    })
}

/// Specification for a Kimball Many-to-Many Bridge Table with weight normalization invariants.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeTableSpec {
    pub id: String,
    pub source_query: SqlQuerySpec,
    pub left_key: Ident,
    pub right_key: Ident,
    pub weight_col: Ident,
    pub target: String,
}

/// Compiles a Kimball Bridge Table + weight range invariant check (`weight_col BETWEEN 0.0 AND 1.0`).
pub fn compile_bridge_table_model(
    spec: &BridgeTableSpec,
    dialect: SqlDialect,
) -> Result<CompiledPatternModel, SqlError> {
    let lq = dialect.quote_ident(&spec.left_key);
    let rq = dialect.quote_ident(&spec.right_key);
    let wq = dialect.quote_ident(&spec.weight_col);
    let sql = format!("SELECT\n  b.{lq},\n  b.{rq},\n  b.{wq}\nFROM __bridge_src b");
    let query = SqlQuerySpec::new(sql).with_cte("__bridge_src", spec.source_query.clone())?;
    let model = ModelDef::new(
        spec.id.clone(),
        query,
        Materialization::Table {
            target: spec.target.clone(),
        },
    )?;
    let checks = vec![
        SqlCheckSpec::Unique {
            id: Ident::parse(format!("uq_{}_pair", spec.id))?,
            columns: vec![spec.left_key.clone(), spec.right_key.clone()],
            severity: SqlCheckSeverity::Critical,
        },
        SqlCheckSpec::Range {
            id: Ident::parse(format!("rng_{}", spec.weight_col.as_str()))?,
            column: spec.weight_col.clone(),
            min: Some(0.0),
            max: Some(1.0),
            severity: SqlCheckSeverity::Critical,
        },
    ];
    Ok(CompiledPatternModel {
        model,
        recommended_checks: checks,
        pattern_kind: "kimball_bridge_table".to_owned(),
    })
}

/// Auto-emits companion inferred-stub dimension [`ModelDef`]s for every [`DimLookupSpec`]
/// using [`LateDimPolicy::StubAndBackfill`] on a [`KimballFactSpec`].
///
/// Unmatched natural keys (`d.<sk> IS NULL`) produce deterministic `STUB:` dimension rows
/// (`is_inferred_stub = TRUE`, `valid_from = '1900-01-01T00:00:00Z'`) ready for retroactive
/// bitemporal superseding once the authoritative dimension feed arrives.
pub fn compile_late_dim_stub_models(
    spec: &KimballFactSpec,
    dialect: SqlDialect,
) -> Result<Vec<ModelDef>, SqlError> {
    let mut stubs = Vec::new();
    for lookup in &spec.dim_lookups {
        if lookup.late_policy != LateDimPolicy::StubAndBackfill {
            continue;
        }
        let sk_q = dialect.quote_ident(&lookup.surrogate_key);
        let stub_expr = compile_surrogate_key_expr(
            &lookup.natural_key,
            Some("f"),
            &SurrogateKeyStrategy::Sha256Hex32,
            true,
            dialect,
        )?;
        let nk_proj = lookup
            .natural_key
            .iter()
            .map(|k| format!("f.{}", dialect.quote_ident(k)))
            .collect::<Vec<_>>()
            .join(", ");
        let nk_join = lookup
            .natural_key
            .iter()
            .map(|k| {
                let q = dialect.quote_ident(k);
                format!("f.{q} = d.{q}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!(
            "SELECT DISTINCT\n  CONCAT('STUB:', {stub_expr}) AS {sk_q},\n  {nk_proj},\n  \
             TRUE AS \"is_inferred_stub\",\n  \
             TIMESTAMP '1900-01-01T00:00:00Z' AS \"valid_from\",\n  \
             TIMESTAMP '9999-12-31T00:00:00Z' AS \"valid_to\"\n\
             FROM __fact_src f\n\
             LEFT JOIN ref.{} d ON {nk_join}\n\
             WHERE d.{sk_q} IS NULL",
            lookup.dim_model
        );
        let query = SqlQuerySpec::new(sql).with_cte("__fact_src", spec.source_query.clone())?;
        let stub_id = format!("stub_{}_from_{}", lookup.dim_model, spec.id);
        let mut model = ModelDef::new(
            stub_id,
            query,
            Materialization::Incremental {
                target: format!("{}_stubs", lookup.dim_model),
                strategy: IncrementalStrategy::Merge {
                    unique_key: lookup.natural_key.clone(),
                    watermark_col: None,
                    update_cols: None,
                },
            },
        )?;
        model.tags.push("inferred_stub".to_owned());
        stubs.push(model);
    }
    Ok(stubs)
}
