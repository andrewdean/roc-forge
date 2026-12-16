//! Built-in Date, Time, Calendar, and IANA Timezone operations powered by `jiff`
//! under `#![forbid(unsafe_code)]`.

use jiff::civil::{Date, DateTime as CivilDateTime, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _, Zoned};

/// Decomposed calendar & timezone components for a date/timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateComponents {
    pub year: i64,
    pub month: u64,
    pub day: u64,
    pub hour: u64,
    pub minute: u64,
    pub second: u64,
    pub weekday: String,
    pub weekday_num: u64,
    pub day_of_year: u64,
    pub quarter: u64,
    pub is_leap_year: bool,
    pub offset_secs: i64,
    pub tz: String,
    pub iso: String,
}

fn resolve_tz(tz_name: &str) -> Result<TimeZone, String> {
    let trimmed = tz_name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("UTC") || trimmed == "Z" {
        return Ok(TimeZone::UTC);
    }
    if trimmed.eq_ignore_ascii_case("local") || trimmed.eq_ignore_ascii_case("system") {
        return Ok(TimeZone::system());
    }
    TimeZone::get(trimmed).map_err(|e| format!("unknown timezone `{trimmed}`: {e}"))
}

fn parse_zoned_or_ts(raw: &str, tz_override: &str) -> Result<Zoned, String> {
    let trimmed = raw.trim();
    let base = if let Ok(z) = trimmed.parse::<Zoned>() {
        z
    } else if let Ok(ts) = trimmed.parse::<Timestamp>() {
        ts.to_zoned(TimeZone::UTC)
    } else if let Ok(dt) = trimmed.parse::<CivilDateTime>() {
        let tz = resolve_tz(tz_override)?;
        dt.to_zoned(tz)
            .map_err(|e| format!("invalid datetime `{trimmed}`: {e}"))?
    } else if let Ok(d) = trimmed.parse::<Date>() {
        let tz = resolve_tz(tz_override)?;
        d.at(0, 0, 0, 0)
            .to_zoned(tz)
            .map_err(|e| format!("invalid date `{trimmed}`: {e}"))?
    } else {
        return Err(format!(
            "invalid ISO-8601 / RFC-3339 date or timestamp `{trimmed}`"
        ));
    };

    if tz_override.trim().is_empty() {
        Ok(base)
    } else {
        let tz = resolve_tz(tz_override)?;
        Ok(base.with_time_zone(tz))
    }
}

fn parse_civil_date(raw: &str) -> Result<Date, String> {
    let trimmed = raw.trim();
    if let Ok(d) = trimmed.parse::<Date>() {
        return Ok(d);
    }
    if let Ok(z) = parse_zoned_or_ts(trimmed, "") {
        return Ok(z.date());
    }
    Err(format!("invalid calendar date `{trimmed}` (expected YYYY-MM-DD)"))
}

fn weekday_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    }
}

/// Returns current UTC timestamp in RFC-3339 / ISO-8601 format.
pub fn now_utc(_unit: ()) -> String {
    Timestamp::now().to_string()
}

/// Returns current zoned timestamp in an IANA timezone (e.g. `"America/New_York"`, `"UTC"`, `"local"`).
pub fn now_in(tz_name: String) -> Result<String, String> {
    let tz = resolve_tz(&tz_name)?;
    Ok(Timestamp::now().to_zoned(tz).to_string())
}

/// Returns today's calendar date (`YYYY-MM-DD`) in `tz_name` (defaults to UTC if empty).
pub fn today(tz_name: String) -> Result<String, String> {
    let tz = resolve_tz(&tz_name)?;
    Ok(Timestamp::now().to_zoned(tz).date().to_string())
}

/// Parses an ISO-8601 / RFC-3339 timestamp or date and returns normalized RFC-3339 UTC string.
pub fn parse(raw: String) -> Result<String, String> {
    let z = parse_zoned_or_ts(&raw, "")?;
    Ok(z.timestamp().to_string())
}

/// Parses a timestamp using a custom `strftime`/`strptime` format string (e.g. `"%Y-%m-%d %H:%M:%S"`).
pub fn parse_fmt(fmt: String, input: String) -> Result<String, String> {
    if let Ok(z) = Zoned::strptime(&fmt, &input) {
        return Ok(z.to_string());
    }
    if let Ok(dt) = CivilDateTime::strptime(&fmt, &input) {
        return Ok(dt.to_string());
    }
    if let Ok(d) = Date::strptime(&fmt, &input) {
        return Ok(d.to_string());
    }
    Err(format!(
        "failed to parse `{input}` with format `{fmt}`"
    ))
}

/// Converts a timestamp into `tz_name` (e.g. `"America/New_York"`, `"Europe/London"`, `"UTC"`).
pub fn in_tz(raw: String, tz_name: String) -> Result<String, String> {
    let z = parse_zoned_or_ts(&raw, &tz_name)?;
    Ok(z.to_string())
}

/// Formats an ISO-8601/RFC-3339 date or timestamp with a `strftime` format string.
pub fn format(raw: String, fmt: String) -> Result<String, String> {
    let z = parse_zoned_or_ts(&raw, "")?;
    Ok(z.strftime(&fmt).to_string())
}

/// Extracts full calendar, quarter, leap-year, weekday, and timezone components.
pub fn components(raw: String, tz_name: String) -> Result<DateComponents, String> {
    let z = parse_zoned_or_ts(&raw, &tz_name)?;
    let d = z.date();
    let t = z.time();
    let month = u64::try_from(d.month()).unwrap_or(1);
    let quarter = (month - 1) / 3 + 1;
    Ok(DateComponents {
        year: i64::from(d.year()),
        month,
        day: u64::try_from(d.day()).unwrap_or(1),
        hour: u64::try_from(t.hour()).unwrap_or(0),
        minute: u64::try_from(t.minute()).unwrap_or(0),
        second: u64::try_from(t.second()).unwrap_or(0),
        weekday: weekday_name(d.weekday()).to_owned(),
        weekday_num: u64::try_from(d.weekday().to_monday_one_offset()).unwrap_or(1),
        day_of_year: u64::try_from(d.day_of_year()).unwrap_or(1),
        quarter,
        is_leap_year: d.in_leap_year(),
        offset_secs: i64::from(z.offset().seconds()),
        tz: z.time_zone().iana_name().unwrap_or("UTC").to_owned(),
        iso: z.to_string(),
    })
}

/// Adds `days` (positive or negative) to a calendar date (`YYYY-MM-DD`) or timestamp.
pub fn add_days(raw: String, days: i64) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    let out = d
        .checked_add(days.days())
        .map_err(|e| format!("add_days({raw}, {days}): {e}"))?;
    Ok(out.to_string())
}

/// Adds `months` (calendar-aware clamping, e.g. Jan 31 + 1 month = Feb 28/29).
pub fn add_months(raw: String, months: i64) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    let out = d
        .checked_add(months.months())
        .map_err(|e| format!("add_months({raw}, {months}): {e}"))?;
    Ok(out.to_string())
}

/// Adds `years` (calendar-aware) to a date.
pub fn add_years(raw: String, years: i64) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    let out = d
        .checked_add(years.years())
        .map_err(|e| format!("add_years({raw}, {years}): {e}"))?;
    Ok(out.to_string())
}

/// Adds `seconds` to a timestamp and returns the new RFC-3339 string.
pub fn add_seconds(raw: String, seconds: i64) -> Result<String, String> {
    let z = parse_zoned_or_ts(&raw, "")?;
    let out = z
        .checked_add(seconds.seconds())
        .map_err(|e| format!("add_seconds({raw}, {seconds}): {e}"))?;
    Ok(out.to_string())
}

/// Returns signed whole calendar days between `a` and `b` (`b - a`).
pub fn diff_days(a: String, b: String) -> Result<i64, String> {
    let da = parse_civil_date(&a)?;
    let db = parse_civil_date(&b)?;
    let span = da
        .until(db)
        .map_err(|e| format!("diff_days({a}, {b}): {e}"))?;
    Ok(i64::from(span.get_days()))
}

/// Returns signed seconds between `a` and `b` (`b - a`).
pub fn diff_seconds(a: String, b: String) -> Result<i64, String> {
    let za = parse_zoned_or_ts(&a, "")?;
    let zb = parse_zoned_or_ts(&b, "")?;
    Ok(zb.timestamp().as_second() - za.timestamp().as_second())
}

/// Returns the first day (`YYYY-MM-01`) of the month containing `raw`.
pub fn start_of_month(raw: String) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    Ok(d.first_of_month().to_string())
}

/// Returns the last day of the month containing `raw` (handles 28/29/30/31 automatically).
pub fn end_of_month(raw: String) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    Ok(d.last_of_month().to_string())
}

/// Returns the first calendar day of the quarter containing `raw`.
pub fn start_of_quarter(raw: String) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    let q_month = ((d.month() - 1) / 3) * 3 + 1;
    Date::new(d.year(), q_month, 1)
        .map(|x| x.to_string())
        .map_err(|e| format!("start_of_quarter({raw}): {e}"))
}

/// Returns the last calendar day of the quarter containing `raw`.
pub fn end_of_quarter(raw: String) -> Result<String, String> {
    let d = parse_civil_date(&raw)?;
    let q_end_month = ((d.month() - 1) / 3) * 3 + 3;
    Date::new(d.year(), q_end_month, 1)
        .map(|x| x.last_of_month().to_string())
        .map_err(|e| format!("end_of_quarter({raw}): {e}"))
}

/// Returns `true` if `raw` falls on Saturday or Sunday.
pub fn is_weekend(raw: String) -> Result<bool, String> {
    let d = parse_civil_date(&raw)?;
    Ok(matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday))
}

/// Adds `n` business days (skipping Saturdays & Sundays) to a calendar date.
pub fn add_business_days(raw: String, n: i64) -> Result<String, String> {
    let mut cur = parse_civil_date(&raw)?;
    let step = if n >= 0 { 1i64 } else { -1i64 };
    let mut remaining = n.unsigned_abs();
    while remaining > 0 {
        cur = cur
            .checked_add(step.days())
            .map_err(|e| format!("add_business_days: {e}"))?;
        if !matches!(cur.weekday(), Weekday::Saturday | Weekday::Sunday) {
            remaining -= 1;
        }
    }
    Ok(cur.to_string())
}

/// Returns number of days in `(year, month)` (`28..=31`).
pub fn days_in_month(year: i64, month: i64) -> Result<u64, String> {
    let y = i16::try_from(year).map_err(|_| format!("year `{year}` out of range"))?;
    let m = i8::try_from(month).map_err(|_| format!("month `{month}` out of range"))?;
    let d = Date::new(y, m, 1).map_err(|e| format!("invalid year/month ({year}, {month}): {e}"))?;
    Ok(u64::try_from(d.days_in_month()).unwrap_or(30))
}

/// Returns `true` if `year` is a Gregorian leap year.
pub fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_arithmetic_timezones_and_business_days_work() {
        assert_eq!(add_months("2024-01-31".into(), 1).unwrap(), "2024-02-29");
        assert_eq!(add_months("2025-01-31".into(), 1).unwrap(), "2025-02-28");
        assert_eq!(start_of_quarter("2026-08-19".into()).unwrap(), "2026-07-01");
        assert_eq!(end_of_quarter("2026-08-19".into()).unwrap(), "2026-09-30");
        assert_eq!(days_in_month(2024, 2).unwrap(), 29);
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2025));

        // 2026-01-02 is Friday -> +1 business day = Monday 2026-01-05
        assert_eq!(
            add_business_days("2026-01-02".into(), 1).unwrap(),
            "2026-01-05"
        );
        assert!(is_weekend("2026-01-03".into()).unwrap());
        assert!(!is_weekend("2026-01-05".into()).unwrap());

        let ny = components("2026-07-04T16:30:00Z".into(), "America/New_York".into()).unwrap();
        assert_eq!(ny.year, 2026);
        assert_eq!(ny.month, 7);
        assert_eq!(ny.day, 4);
        assert_eq!(ny.hour, 12);
        assert_eq!(ny.quarter, 3);
        assert_eq!(ny.weekday, "Saturday");
        assert_eq!(ny.tz, "America/New_York");
    }
}
