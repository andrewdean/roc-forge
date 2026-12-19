//! Incremental Load, Watermarking & Microbatch Window Planner + Dialect `MERGE INTO` compiler.

use serde::{Deserialize, Serialize};

use crate::types::{Ident, MicrobatchGranularity, SqlDialect, SqlError};

/// A single idempotent microbatch execution window `[batch_lo, batch_hi)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrobatchWindow {
    pub index: usize,
    /// Inclusive lower bound ISO-8601 UTC timestamp (includes any lookback shift on window 0).
    pub batch_lo: String,
    /// Exclusive upper bound ISO-8601 UTC timestamp.
    pub batch_hi: String,
    /// Logical watermark timestamp to commit once this contiguous window succeeds.
    pub watermark_commit: String,
}

/// Pure-Rust civil date parser (`YYYY-MM-DD` prefix) -> days since 1970-01-01 (Howard Hinnant algorithm).
fn parse_ymd_days(iso: &str) -> Result<i64, SqlError> {
    let date_part = iso.get(..10).ok_or_else(|| {
        SqlError::InvalidSpec(format!("expected YYYY-MM-DD date prefix, got `{iso}`"))
    })?;
    let mut parts = date_part.split('-');
    let y: i64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| SqlError::InvalidSpec(format!("invalid year in `{iso}`")))?;
    let m: i64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| SqlError::InvalidSpec(format!("invalid month in `{iso}`")))?;
    let d: i64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| SqlError::InvalidSpec(format!("invalid day in `{iso}`")))?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(SqlError::InvalidSpec(format!("out-of-range date `{iso}`")));
    }
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok(era * 146_097 + doe - 719_468)
}

/// Converts days since 1970-01-01 back to `(year, month, day)`.
fn days_to_ymd(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn format_day_ts(days: i64, hour: u32) -> String {
    let (y, m, d) = days_to_ymd(days);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:00:00Z")
}

/// Splits `[start_iso, end_iso)` (shifted backward by `lookback_days`) into deterministic,
/// independently resumable [`MicrobatchWindow`] chunks.
pub fn plan_microbatch_windows(
    start_iso: &str,
    end_iso: &str,
    granularity: MicrobatchGranularity,
    lookback_days: u32,
) -> Result<Vec<MicrobatchWindow>, SqlError> {
    let start_day = parse_ymd_days(start_iso)? - i64::from(lookback_days);
    let end_day = parse_ymd_days(end_iso)?;
    if end_day <= start_day {
        return Err(SqlError::InvalidSpec(format!(
            "microbatch end `{end_iso}` must be strictly after effective start `{start_iso}`"
        )));
    }

    let mut windows = Vec::new();
    match granularity {
        MicrobatchGranularity::Day => {
            let mut cur = start_day;
            let mut idx = 0usize;
            while cur < end_day {
                let next = cur + 1;
                let hi = format_day_ts(next, 0);
                windows.push(MicrobatchWindow {
                    index: idx,
                    batch_lo: format_day_ts(cur, 0),
                    batch_hi: hi.clone(),
                    watermark_commit: hi,
                });
                cur = next;
                idx += 1;
            }
        }
        MicrobatchGranularity::Hour => {
            let total_hours = (end_day - start_day) * 24;
            if total_hours > 24 * 366 {
                return Err(SqlError::InvalidSpec(
                    "hourly microbatch span exceeds 366 days; use Day or Month granularity"
                        .to_owned(),
                ));
            }
            for idx in 0..usize::try_from(total_hours).unwrap_or(0) {
                let h_lo = i64::try_from(idx).unwrap_or(0);
                let h_hi = h_lo + 1;
                let lo = format_day_ts(
                    start_day + h_lo.div_euclid(24),
                    u32::try_from(h_lo.rem_euclid(24)).unwrap_or(0),
                );
                let hi = format_day_ts(
                    start_day + h_hi.div_euclid(24),
                    u32::try_from(h_hi.rem_euclid(24)).unwrap_or(0),
                );
                windows.push(MicrobatchWindow {
                    index: idx,
                    batch_lo: lo,
                    batch_hi: hi.clone(),
                    watermark_commit: hi,
                });
            }
        }
        MicrobatchGranularity::Month => {
            let mut cur = start_day;
            let mut idx = 0usize;
            while cur < end_day {
                let (y, m, _) = days_to_ymd(cur);
                let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                let next_month = parse_ymd_days(&format!("{ny:04}-{nm:02}-01"))?;
                let next = next_month.min(end_day);
                let hi = format_day_ts(next, 0);
                windows.push(MicrobatchWindow {
                    index: idx,
                    batch_lo: format_day_ts(cur, 0),
                    batch_hi: hi.clone(),
                    watermark_commit: hi,
                });
                cur = next;
                idx += 1;
            }
        }
    }
    Ok(windows)
}

/// Compiles a dialect-native idempotent `MERGE INTO` statement guarded by optional `payload_hash`
/// change detection (zero-write no-op on unchanged rows!).
pub fn compile_incremental_merge_sql(
    target_table: &str,
    stage_table: &str,
    unique_key: &[Ident],
    update_cols: &[Ident],
    all_insert_cols: &[Ident],
    check_payload_hash: bool,
    dialect: SqlDialect,
) -> Result<String, SqlError> {
    if unique_key.is_empty() {
        return Err(SqlError::InvalidSpec(
            "MERGE requires at least one unique_key column".to_owned(),
        ));
    }
    if all_insert_cols.is_empty() {
        return Err(SqlError::InvalidSpec(
            "MERGE requires at least one insert column".to_owned(),
        ));
    }

    let on_cond = unique_key
        .iter()
        .map(|k| {
            let q = dialect.quote_ident(k);
            format!("t.{q} = s.{q}")
        })
        .collect::<Vec<_>>()
        .join(" AND ");

    let matched_guard = if check_payload_hash {
        let ph = dialect.quote_ident(&Ident::parse("payload_hash")?);
        format!(" AND t.{ph} IS DISTINCT FROM s.{ph}")
    } else {
        String::new()
    };

    let set_clause = if update_cols.is_empty() {
        all_insert_cols
            .iter()
            .filter(|c| !unique_key.contains(c))
            .map(|c| {
                let q = dialect.quote_ident(c);
                format!("{q} = s.{q}")
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        update_cols
            .iter()
            .map(|c| {
                let q = dialect.quote_ident(c);
                format!("{q} = s.{q}")
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    let ins_cols = all_insert_cols
        .iter()
        .map(|c| dialect.quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let ins_vals = all_insert_cols
        .iter()
        .map(|c| format!("s.{}", dialect.quote_ident(c)))
        .collect::<Vec<_>>()
        .join(", ");

    let update_branch = if set_clause.is_empty() {
        String::new()
    } else {
        format!("\nWHEN MATCHED{matched_guard} THEN\n  UPDATE SET {set_clause}")
    };

    Ok(format!(
        "MERGE INTO {target_table} AS t\n\
         USING {stage_table} AS s\n\
         ON {on_cond}{update_branch}\n\
         WHEN NOT MATCHED THEN\n  \
           INSERT ({ins_cols})\n  \
           VALUES ({ins_vals})"
    ))
}
