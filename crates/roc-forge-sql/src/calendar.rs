//! Multi-Jurisdiction Financial & Business Calendar Engine (`roc-forge-sql`).
//!
//! 100% pure Rust (`#![forbid(unsafe_code)]`, `wasm32`-clean), shared across `roc-forge-eval`
//! (`Calendar.*`), Kimball `dim_date` spines, `portico-compute` (`AssetOrchestrator` watchdogs),
//! `dxp-ctl`, `dxp-portal`, and `dxp-dq` trade-volume/anomaly DQ engines.
//!
//! Supports:
//! - Built-in jurisdiction rule calculators: **NYSE** (US), **LSE** (UK), **TSE/JPX** (Tokyo),
//!   **EUREX/TARGET2** (EU), and **Global**
//! - Data-driven single-day & multi-day overrides with full rationale & authority (e.g.,
//!   National Days of Mourning, ad-hoc half-days/market halts, emergency multi-day closures like
//!   September 11, 2001, and region-specific `ForceOpen` exceptions)
//! - Composable calendar expressions (`Single`, `Global`, `UnionAnyOpen`, `IntersectionAllOpen`)
//!   with full per-region day status breakdowns
//! - Override-aware relative date arithmetic (`T+n`, `T-n`, `prev_trading_day`, `next_trading_day`,
//!   `trading_days_between`, and `Following` / `Preceding` / `ModifiedFollowing` roll conventions)
//! - Fine-grained security-level trading halts (`SecurityHalt`) for business processing & DQ volume
//!   expectation scaling.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::types::SqlError;

// ---------------------------------------------------------------------------
// 1. Validated Pure Calendar Date (`SimpleDate`)
// ---------------------------------------------------------------------------

/// Pure Gregorian calendar date (`YYYY-MM-DD`) with zero OS/clock dependency (`wasm32`-clean).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SimpleDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl fmt::Display for SimpleDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl SimpleDate {
    /// Parses a strict `YYYY-MM-DD` date string, rejecting invalid months/days (e.g. Feb 30).
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        let trimmed = raw.trim();
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
            return Err(SqlError::InvalidSpec(format!(
                "invalid calendar date `{trimmed}` (expected YYYY-MM-DD)"
            )));
        }
        let year: i32 = parts[0]
            .parse()
            .map_err(|_| SqlError::InvalidSpec(format!("invalid year in `{trimmed}`")))?;
        let month: u32 = parts[1]
            .parse()
            .map_err(|_| SqlError::InvalidSpec(format!("invalid month in `{trimmed}`")))?;
        let day: u32 = parts[2]
            .parse()
            .map_err(|_| SqlError::InvalidSpec(format!("invalid day in `{trimmed}`")))?;
        if !(1..=12).contains(&month) {
            return Err(SqlError::InvalidSpec(format!(
                "month out of range in `{trimmed}`"
            )));
        }
        let max_d = days_in_month(year, month);
        if day < 1 || day > max_d {
            return Err(SqlError::InvalidSpec(format!(
                "day out of range in `{trimmed}` (max {max_d})"
            )));
        }
        Ok(Self { year, month, day })
    }

    /// Sakamoto's day of week: `0 = Sunday, 1 = Monday .. 6 = Saturday`.
    #[must_use]
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    pub const fn day_of_week(self) -> u32 {
        const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let y = if self.month < 3 {
            self.year - 1
        } else {
            self.year
        };
        let dow = (y + y / 4 - y / 100 + y / 400 + T[(self.month - 1) as usize] + self.day as i32)
            % 7;
        ((dow + 7) % 7) as u32
    }

    /// Returns `true` if Saturday or Sunday.
    #[must_use]
    pub const fn is_weekend(self) -> bool {
        let dow = self.day_of_week();
        dow == 0 || dow == 6
    }

    /// Adds signed calendar days.
    #[must_use]
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    pub fn add_days(self, delta: i32) -> Self {
        let mut y = self.year;
        let mut m = self.month;
        let mut d = self.day as i32 + delta;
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
        Self {
            year: y,
            month: m,
            day: d as u32,
        }
    }

    /// Converts Gregorian date to Howard Hinnant's civil days since 1970-01-01.
    #[must_use]
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    pub const fn to_epoch_days(self) -> i64 {
        let y = self.year as i64 - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let m = self.month as u64;
        let d = self.day as u64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + (doe as i64) - 719_468
    }

    /// Signed calendar days from `self` to `other` (`other - self`).
    #[must_use]
    pub const fn days_until(self, other: Self) -> i64 {
        other.to_epoch_days() - self.to_epoch_days()
    }
}

#[must_use]
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[must_use]
pub const fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Anonymous Gregorian algorithm (Meeus/Jones/Butcher) for Easter Sunday.
#[must_use]
#[allow(clippy::cast_sign_loss, clippy::many_single_char_names)]
fn easter_sunday(year: i32) -> SimpleDate {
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
    SimpleDate { year, month, day }
}

fn nth_weekday_of_month(year: i32, month: u32, target_dow: u32, nth: u32) -> SimpleDate {
    let first_dow = SimpleDate {
        year,
        month,
        day: 1,
    }
    .day_of_week();
    let offset = (target_dow + 7 - first_dow) % 7;
    SimpleDate {
        year,
        month,
        day: 1 + offset + (nth - 1) * 7,
    }
}

fn last_weekday_of_month(year: i32, month: u32, target_dow: u32) -> SimpleDate {
    let last_day = days_in_month(year, month);
    let last_dow = SimpleDate {
        year,
        month,
        day: last_day,
    }
    .day_of_week();
    let back = (last_dow + 7 - target_dow) % 7;
    SimpleDate {
        year,
        month,
        day: last_day - back,
    }
}

// ---------------------------------------------------------------------------
// 2. Domain ADTs: Jurisdictions, Overrides, Security Halts & Composition
// ---------------------------------------------------------------------------

/// Built-in exchange / regional calendar rule engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltInCalendar {
    Nyse,
    Lse,
    Tse,
    Eurex,
    Global,
    WeekdayOnly,
}

impl BuiltInCalendar {
    #[must_use]
    pub const fn canonical_id(self) -> &'static str {
        match self {
            Self::Nyse => "nyse",
            Self::Lse => "lse",
            Self::Tse => "tse",
            Self::Eurex => "eurex",
            Self::Global => "global",
            Self::WeekdayOnly => "weekday",
        }
    }

    #[must_use]
    pub const fn timezone(self) -> &'static str {
        match self {
            Self::Nyse => "America/New_York",
            Self::Lse => "Europe/London",
            Self::Tse => "Asia/Tokyo",
            Self::Eurex => "Europe/Berlin",
            Self::Global | Self::WeekdayOnly => "UTC",
        }
    }

    #[must_use]
    pub const fn regular_close_local(self) -> &'static str {
        match self {
            Self::Nyse => "16:00",
            Self::Lse => "16:30",
            Self::Tse => "15:30",
            Self::Eurex => "17:30",
            Self::Global | Self::WeekdayOnly => "17:00",
        }
    }

    /// Normalizes common aliases (`"nyse-trading"`, `"jpx"`, `"uk-lse"`, `"target2"`, etc.).
    #[must_use]
    pub fn from_alias(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "nyse" | "nyse-trading" | "us-nyse" | "us" | "nasdaq" | "trading" => Some(Self::Nyse),
            "lse" | "uk-lse" | "uk" | "london" => Some(Self::Lse),
            "tse" | "jpx" | "tokyo" | "jp" | "jp-tse" => Some(Self::Tse),
            "eurex" | "target2" | "eu-eurex" | "eu" | "frankfurt" => Some(Self::Eurex),
            "global" => Some(Self::Global),
            "weekday" | "standard" | "business" => Some(Self::WeekdayOnly),
            _ => None,
        }
    }
}

/// Classification of a calendar closure or shortened session (preserved for audit & DQ).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureType {
    Weekend,
    ScheduledHoliday,
    EarlyClose,
    NationalMourning,
    EmergencyClosure,
    WeatherDisaster,
    MarketHalt,
    ExchangeOutage,
    RoyalProclamation,
    FirmHoliday,
    Custom,
}

/// Scope of a data-driven calendar override: either Global (cascading to subscribed regions)
/// or targeted to one specific regional/exchange calendar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum CalendarScope {
    Global,
    Region { calendar_id: String },
}

/// Action taken by a data-driven calendar override on `[start_date, end_date]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CalendarOverrideAction {
    FullDayClosed {
        closure_type: ClosureType,
    },
    HalfDayEarlyClose {
        closure_type: ClosureType,
        close_time_local: String,
        expected_volume_factor: f64,
    },
    DelayedOpen {
        open_time_local: String,
        expected_volume_factor: f64,
    },
    /// Explicitly opens a day that would otherwise be closed (e.g., overriding a global holiday
    /// for a region that remains open, or a special weekend settlement session).
    ForceOpen {
        #[serde(default)]
        close_time_local: Option<String>,
        #[serde(default = "default_full_vol")]
        expected_volume_factor: f64,
    },
}

const fn default_full_vol() -> f64 {
    1.0
}

/// Audited data-driven calendar override covering 1 day or a multi-day range (e.g. 9/11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalendarOverride {
    pub override_id: String,
    pub scope: CalendarScope,
    /// Inclusive start date (`YYYY-MM-DD`).
    pub start_date: String,
    /// Inclusive end date (`YYYY-MM-DD`).
    pub end_date: String,
    pub action: CalendarOverrideAction,
    /// Human-readable rationale (e.g., "National Day of Mourning for President Jimmy Carter").
    pub rationale: String,
    /// Issuing authority or reference (e.g., `"NYSE"`, `"LSE/HM Treasury"`, `"SEC"`).
    pub authority: String,
    #[serde(default = "default_system")]
    pub recorded_by: String,
}

fn default_system() -> String {
    "system".to_owned()
}

/// Identifier taxonomy for fine-grained security-level trading halts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityIdKind {
    #[default]
    Cusip,
    Isin,
    Sedol,
    Ticker,
    Figi,
}

/// Cause of a fine-grained single-security or basket trading halt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityHaltType {
    NewsPending,
    RegulatoryLuld,
    CircuitBreaker,
    ExchangeSuspension,
    CorporateAction,
    Emergency,
}

/// Fine-grained trading halt affecting a single security on a market (or `"*"` globally).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecurityHalt {
    pub halt_id: String,
    #[serde(default)]
    pub security_id_kind: SecurityIdKind,
    pub security_id: String,
    /// Market calendar ID (`"nyse"`, `"lse"`, `"tse"`) or `"*"` for cross-listed global halt.
    pub calendar_id: String,
    pub start_date: String,
    pub end_date: String,
    pub full_day: bool,
    #[serde(default)]
    pub halt_start_utc: Option<String>,
    #[serde(default)]
    pub halt_end_utc: Option<String>,
    pub halt_type: SecurityHaltType,
    /// Expected volume ratio relative to normal trading day (`0.0` for full-day halt).
    pub expected_volume_factor: f64,
    pub rationale: String,
    pub authority: String,
    #[serde(default = "default_system")]
    pub recorded_by: String,
}

/// Custom calendar registration inheriting from a built-in rule set (or weekday-only) plus
/// explicit global-override inheritance toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarDefinition {
    pub calendar_id: String,
    pub base_rules: BuiltInCalendar,
    pub timezone: String,
    pub regular_close_local: String,
    /// Whether `CalendarScope::Global` data overrides automatically cascade into this calendar.
    pub inherit_global_overrides: bool,
}

/// Composable calendar selector passed by jobs, flows, watchdogs, Kimball spines, and DQ rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CalendarExpr {
    /// One specific regional or custom calendar (e.g. `"nyse"`, `"lse"`, `"tse"`).
    Single { calendar_id: String },
    /// The shared global calendar layer.
    Global,
    /// **Union of trading days** (open if ANY constituent market is open — e.g. global trade blotter).
    UnionAnyOpen { calendars: Vec<CalendarExpr> },
    /// **Intersection of trading days** (open only if ALL constituent markets are open — e.g. FX settlement).
    IntersectionAllOpen { calendars: Vec<CalendarExpr> },
}

impl CalendarExpr {
    /// Parses compact calendar expressions such as:
    /// - `"nyse"`, `"nyse-trading"`, `"lse"`, `"tse"`, `"eurex"`, `"global"`
    /// - `"union(nyse,lse,tse)"` / `"any(nyse,lse,tse)"` / `"nyse+lse+tse"`
    /// - `"all(nyse,lse)"` / `"intersect(nyse,lse)"` / `"nyse&lse"`
    pub fn parse(raw: &str) -> Result<Self, SqlError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(SqlError::InvalidSpec("calendar expression cannot be empty".to_owned()));
        }
        let lower = s.to_ascii_lowercase();
        if lower == "global" {
            return Ok(Self::Global);
        }
        if let Some(inner) = lower
            .strip_prefix("union(")
            .or_else(|| lower.strip_prefix("any("))
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let parts = inner
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(Self::parse)
                .collect::<Result<Vec<_>, _>>()?;
            if parts.is_empty() {
                return Err(SqlError::InvalidSpec("union(...) requires at least one calendar".to_owned()));
            }
            return Ok(Self::UnionAnyOpen { calendars: parts });
        }
        if let Some(inner) = lower
            .strip_prefix("all(")
            .or_else(|| lower.strip_prefix("intersect("))
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let parts = inner
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(Self::parse)
                .collect::<Result<Vec<_>, _>>()?;
            if parts.is_empty() {
                return Err(SqlError::InvalidSpec("all(...) requires at least one calendar".to_owned()));
            }
            return Ok(Self::IntersectionAllOpen { calendars: parts });
        }
        if lower.contains('+') || lower.contains('|') {
            let parts = lower
                .split(['+', '|'])
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(Self::parse)
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Self::UnionAnyOpen { calendars: parts });
        }
        if lower.contains('&') {
            let parts = lower
                .split('&')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(Self::parse)
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Self::IntersectionAllOpen { calendars: parts });
        }
        let canonical = BuiltInCalendar::from_alias(&lower)
            .map_or_else(|| lower, |b| b.canonical_id().to_owned());
        Ok(Self::Single {
            calendar_id: canonical,
        })
    }

    /// Collects all unique leaf calendar IDs referenced by this expression.
    pub fn collect_calendar_ids(&self, out: &mut Vec<String>) {
        match self {
            Self::Single { calendar_id } => {
                if !out.contains(calendar_id) {
                    out.push(calendar_id.clone());
                }
            }
            Self::Global => {
                if !out.iter().any(|c| c == "global") {
                    out.push("global".to_owned());
                }
            }
            Self::UnionAnyOpen { calendars } | Self::IntersectionAllOpen { calendars } => {
                for c in calendars {
                    c.collect_calendar_ids(out);
                }
            }
        }
    }
}

/// Business day roll convention for adjusting non-trading dates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollConvention {
    Following,
    Preceding,
    ModifiedFollowing,
}

/// Provenance of a resolved day status (calculated rule vs audited data override).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum DayStatusSource {
    CalculatedRule,
    GlobalOverride { override_id: String },
    RegionOverride { override_id: String },
}

/// High-level trading status of one market on one date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketSessionKind {
    Open,
    HalfDay,
    DelayedOpen,
    Closed,
}

/// Complete resolved status for a single jurisdiction calendar on a specific date.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketDayStatus {
    pub calendar_id: String,
    pub date: String,
    pub session: MarketSessionKind,
    pub is_trading_day: bool,
    pub is_half_day: bool,
    pub timezone: String,
    pub close_time_local: Option<String>,
    pub closure_type: Option<ClosureType>,
    pub rationale: Option<String>,
    pub authority: Option<String>,
    /// Expected relative trading volume factor (`1.0` full day, `0.55` half day, `0.0` closed).
    pub expected_volume_factor: f64,
    pub provenance: DayStatusSource,
}

/// Resolved composite evaluation across single, global, union, or intersection calendars,
/// always including the per-region breakdown!
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositeDayStatus {
    pub date: String,
    pub expr: CalendarExpr,
    pub is_trading_day: bool,
    pub is_half_day: bool,
    pub open_regions: Vec<String>,
    pub closed_regions: Vec<String>,
    /// Aggregate expected trade volume multiplier across active regions (for DQ baselines!).
    pub expected_volume_factor: f64,
    /// Exact status, closure type, close time, and rationale for every evaluated region.
    pub per_region: BTreeMap<String, MarketDayStatus>,
}

/// Combined market + security-level evaluation used by pricing, business logic, and DQ checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecurityDayContext {
    pub date: String,
    pub security_id: String,
    pub market_status: CompositeDayStatus,
    pub active_halts: Vec<SecurityHalt>,
    pub is_halted_full_day: bool,
    pub effective_volume_factor: f64,
    /// `true` when DQ engines should suppress missing-tick / zero-volume false-positive alerts.
    pub suppress_missing_volume_dq: bool,
    pub dq_rationale: String,
}

// ---------------------------------------------------------------------------
// 3. Built-In Jurisdiction Rule Calculators (NYSE, LSE, TSE/JPX, EUREX, Global)
// ---------------------------------------------------------------------------

struct RuleDay {
    session: MarketSessionKind,
    closure_type: Option<ClosureType>,
    close_time_local: Option<&'static str>,
    rationale: Option<&'static str>,
    expected_volume_factor: f64,
}

impl RuleDay {
    const fn open(close: &'static str) -> Self {
        Self {
            session: MarketSessionKind::Open,
            closure_type: None,
            close_time_local: Some(close),
            rationale: None,
            expected_volume_factor: 1.0,
        }
    }

    const fn closed(closure_type: ClosureType, rationale: &'static str) -> Self {
        Self {
            session: MarketSessionKind::Closed,
            closure_type: Some(closure_type),
            close_time_local: None,
            rationale: Some(rationale),
            expected_volume_factor: 0.0,
        }
    }

    const fn half_day(close: &'static str, rationale: &'static str, vol_factor: f64) -> Self {
        Self {
            session: MarketSessionKind::HalfDay,
            closure_type: Some(ClosureType::EarlyClose),
            close_time_local: Some(close),
            rationale: Some(rationale),
            expected_volume_factor: vol_factor,
        }
    }
}

fn observed_us_date(year: i32, month: u32, day: u32) -> SimpleDate {
    let dt = SimpleDate { year, month, day };
    match dt.day_of_week() {
        6 => dt.add_days(-1), // Saturday -> Friday
        0 => dt.add_days(1),  // Sunday -> Monday
        _ => dt,
    }
}

fn eval_nyse_rule(dt: SimpleDate) -> RuleDay {
    if dt.is_weekend() {
        return RuleDay::closed(ClosureType::Weekend, "Weekend");
    }
    let y = dt.year;
    // Check fixed + observed holidays (including Dec 31 observing next year's Jan 1 if Jan 1 is Sat!)
    if dt == observed_us_date(y, 1, 1) || dt == observed_us_date(y + 1, 1, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "New Year's Day");
    }
    if dt == nth_weekday_of_month(y, 1, 1, 3) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Martin Luther King Jr. Day");
    }
    if dt == nth_weekday_of_month(y, 2, 1, 3) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Washington's Birthday (Presidents' Day)");
    }
    if dt == easter_sunday(y).add_days(-2) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Good Friday");
    }
    if dt == last_weekday_of_month(y, 5, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Memorial Day");
    }
    if y >= 2022 && dt == observed_us_date(y, 6, 19) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Juneteenth National Independence Day");
    }
    if dt == observed_us_date(y, 7, 4) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Independence Day");
    }
    if dt == nth_weekday_of_month(y, 9, 1, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Labor Day");
    }
    let thanksgiving = nth_weekday_of_month(y, 11, 4, 4);
    if dt == thanksgiving {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Thanksgiving Day");
    }
    if dt == observed_us_date(y, 12, 25) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Christmas Day");
    }

    // Calculated NYSE Early Closes (13:00 ET)
    if dt == thanksgiving.add_days(1) {
        return RuleDay::half_day("13:00", "Day After Thanksgiving Early Close", 0.55);
    }
    if dt.month == 7 && dt.day == 3 && dt.day_of_week() != 5 {
        return RuleDay::half_day("13:00", "Pre-Independence Day Early Close", 0.60);
    }
    if dt.month == 12 && dt.day == 24 {
        return RuleDay::half_day("13:00", "Christmas Eve Early Close", 0.50);
    }

    RuleDay::open("16:00")
}

fn observed_uk_single(year: i32, month: u32, day: u32) -> SimpleDate {
    let dt = SimpleDate { year, month, day };
    match dt.day_of_week() {
        6 => dt.add_days(2), // Sat -> Mon
        0 => dt.add_days(1), // Sun -> Mon
        _ => dt,
    }
}

fn uk_christmas_and_boxing_days(year: i32) -> (SimpleDate, SimpleDate) {
    let xmas = SimpleDate {
        year,
        month: 12,
        day: 25,
    };
    let boxing = SimpleDate {
        year,
        month: 12,
        day: 26,
    };
    match xmas.day_of_week() {
        5 => (xmas, SimpleDate { year, month: 12, day: 28 }), // Fri Dec 25, Sat Dec 26 -> Mon Dec 28
        6 => (
            SimpleDate { year, month: 12, day: 27 }, // Sat Dec 25 -> Mon Dec 27
            SimpleDate { year, month: 12, day: 28 }, // Sun Dec 26 -> Tue Dec 28
        ),
        0 => (
            SimpleDate { year, month: 12, day: 27 }, // Sun Dec 25 -> Tue Dec 27
            boxing,                                   // Mon Dec 26 stays Boxing Day
        ),
        _ => (xmas, boxing),
    }
}

fn eval_lse_rule(dt: SimpleDate) -> RuleDay {
    if dt.is_weekend() {
        return RuleDay::closed(ClosureType::Weekend, "Weekend");
    }
    let y = dt.year;
    if dt == observed_uk_single(y, 1, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "New Year's Day (UK)");
    }
    let easter = easter_sunday(y);
    if dt == easter.add_days(-2) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Good Friday (UK)");
    }
    if dt == easter.add_days(1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Easter Monday (UK)");
    }
    if dt == nth_weekday_of_month(y, 5, 1, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Early May Bank Holiday");
    }
    if dt == last_weekday_of_month(y, 5, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Spring Bank Holiday");
    }
    if dt == last_weekday_of_month(y, 8, 1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Summer Bank Holiday (UK)");
    }
    let (xmas_obs, boxing_obs) = uk_christmas_and_boxing_days(y);
    if dt == xmas_obs {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Christmas Day (UK)");
    }
    if dt == boxing_obs {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Boxing Day (UK)");
    }
    if dt.month == 12 && dt.day == 24 {
        return RuleDay::half_day("12:30", "Christmas Eve Half-Day (LSE)", 0.50);
    }
    if dt.month == 12 && dt.day == 31 {
        return RuleDay::half_day("12:30", "New Year's Eve Half-Day (LSE)", 0.50);
    }
    RuleDay::open("16:30")
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn jp_vernal_equinox_day(year: i32) -> u32 {
    let dy = f64::from(year - 1980);
    ((20.8431 + 0.242_194 * dy).floor() as i32 - (year - 1980) / 4) as u32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn jp_autumnal_equinox_day(year: i32) -> u32 {
    let dy = f64::from(year - 1980);
    ((23.2488 + 0.242_194 * dy).floor() as i32 - (year - 1980) / 4) as u32
}

fn jp_with_sunday_substitute(dt: SimpleDate, base: SimpleDate) -> bool {
    dt == base || (base.day_of_week() == 0 && dt == base.add_days(1))
}

fn eval_tse_rule(dt: SimpleDate) -> RuleDay {
    if dt.is_weekend() {
        return RuleDay::closed(ClosureType::Weekend, "Weekend");
    }
    let y = dt.year;
    // TSE Exchange New Year Closure (Dec 31, Jan 1-3)
    if (dt.month == 1 && (1..=3).contains(&dt.day)) || (dt.month == 12 && dt.day == 31) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "TSE New Year Market Holiday");
    }
    if dt == nth_weekday_of_month(y, 1, 1, 2) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Coming of Age Day (Seijin no Hi)");
    }
    if jp_with_sunday_substitute(dt, SimpleDate { year: y, month: 2, day: 11 }) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "National Foundation Day (Japan)");
    }
    if y >= 2020 && jp_with_sunday_substitute(dt, SimpleDate { year: y, month: 2, day: 23 }) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Emperor's Birthday (Japan)");
    }
    let vernal = SimpleDate {
        year: y,
        month: 3,
        day: jp_vernal_equinox_day(y),
    };
    if jp_with_sunday_substitute(dt, vernal) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Vernal Equinox Day (Japan)");
    }
    if jp_with_sunday_substitute(dt, SimpleDate { year: y, month: 4, day: 29 }) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Showa Day (Golden Week)");
    }
    // Golden Week: May 3, 4, 5 + substitute May 6 if any of May 3..=5 falls on Sunday
    let may3 = SimpleDate { year: y, month: 5, day: 3 };
    let may4 = SimpleDate { year: y, month: 5, day: 4 };
    let may5 = SimpleDate { year: y, month: 5, day: 5 };
    let may6 = SimpleDate { year: y, month: 5, day: 6 };
    if dt == may3 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Constitution Memorial Day (Golden Week)");
    }
    if dt == may4 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Greenery Day (Golden Week)");
    }
    if dt == may5 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Children's Day (Golden Week)");
    }
    if dt == may6 && (may3.day_of_week() == 0 || may4.day_of_week() == 0 || may5.day_of_week() == 0)
    {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Golden Week Substitute Holiday (Furikae Kyujitsu)");
    }
    if dt == nth_weekday_of_month(y, 7, 1, 3) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Marine Day (Umi no Hi)");
    }
    if y >= 2016 && jp_with_sunday_substitute(dt, SimpleDate { year: y, month: 8, day: 11 }) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Mountain Day (Yama no Hi)");
    }
    if dt == nth_weekday_of_month(y, 9, 1, 3) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Respect for the Aged Day (Japan)");
    }
    let autumnal = SimpleDate {
        year: y,
        month: 9,
        day: jp_autumnal_equinox_day(y),
    };
    if jp_with_sunday_substitute(dt, autumnal) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Autumnal Equinox Day (Japan)");
    }
    if dt == nth_weekday_of_month(y, 10, 1, 2) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Sports Day (Japan)");
    }
    if jp_with_sunday_substitute(dt, SimpleDate { year: y, month: 11, day: 3 }) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Culture Day (Japan)");
    }
    if jp_with_sunday_substitute(dt, SimpleDate { year: y, month: 11, day: 23 }) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Labor Thanksgiving Day (Japan)");
    }
    // Note: Tokyo (TSE/JPX) is OPEN on July 4th, Thanksgiving, Christmas Day (Dec 25), and Boxing Day!
    RuleDay::open("15:30")
}

fn eval_eurex_rule(dt: SimpleDate) -> RuleDay {
    if dt.is_weekend() {
        return RuleDay::closed(ClosureType::Weekend, "Weekend");
    }
    let y = dt.year;
    if dt.month == 1 && dt.day == 1 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "New Year's Day (EUREX/TARGET2)");
    }
    let easter = easter_sunday(y);
    if dt == easter.add_days(-2) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Good Friday (EUREX/TARGET2)");
    }
    if dt == easter.add_days(1) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Easter Monday (EUREX/TARGET2)");
    }
    if dt.month == 5 && dt.day == 1 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Labour Day (EUREX/TARGET2)");
    }
    if dt.month == 12 && (24..=26).contains(&dt.day) {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Christmas Holiday (EUREX)");
    }
    if dt.month == 12 && dt.day == 31 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "New Year's Eve (EUREX)");
    }
    RuleDay::open("17:30")
}

fn eval_global_rule(dt: SimpleDate) -> RuleDay {
    if dt.is_weekend() {
        return RuleDay::closed(ClosureType::Weekend, "Weekend");
    }
    if dt.month == 1 && dt.day == 1 {
        return RuleDay::closed(ClosureType::ScheduledHoliday, "Global New Year's Day");
    }
    RuleDay::open("17:00")
}

fn eval_builtin_rule(cal: BuiltInCalendar, dt: SimpleDate) -> RuleDay {
    match cal {
        BuiltInCalendar::Nyse => eval_nyse_rule(dt),
        BuiltInCalendar::Lse => eval_lse_rule(dt),
        BuiltInCalendar::Tse => eval_tse_rule(dt),
        BuiltInCalendar::Eurex => eval_eurex_rule(dt),
        BuiltInCalendar::Global => eval_global_rule(dt),
        BuiltInCalendar::WeekdayOnly => {
            if dt.is_weekend() {
                RuleDay::closed(ClosureType::Weekend, "Weekend")
            } else {
                RuleDay::open("17:00")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. CalendarRegistry (Rules + Data Overrides + Security Halts + Algebra)
// ---------------------------------------------------------------------------

/// Enterprise Multi-Jurisdiction Calendar Registry holding built-in & custom calendars,
/// audited data-driven overrides (global & regional), and fine-grained security trading halts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarRegistry {
    pub calendars: BTreeMap<String, CalendarDefinition>,
    pub overrides: Vec<CalendarOverride>,
    pub security_halts: Vec<SecurityHalt>,
}

impl Default for CalendarRegistry {
    fn default() -> Self {
        Self::with_standard_markets()
    }
}

impl CalendarRegistry {
    /// Creates a registry pre-loaded with **NYSE**, **LSE**, **TSE/JPX**, **EUREX**, **Global**,
    /// and **Weekday** calendars PLUS historical landmark overrides (September 11, 2001,
    /// Hurricane Sandy 2012, George H.W. Bush 2018, Queen Elizabeth II 2022, King Charles III 2023,
    /// Jimmy Carter 2025).
    #[must_use]
    pub fn with_standard_markets() -> Self {
        let mut calendars = BTreeMap::new();
        for built_in in [
            BuiltInCalendar::Nyse,
            BuiltInCalendar::Lse,
            BuiltInCalendar::Tse,
            BuiltInCalendar::Eurex,
            BuiltInCalendar::Global,
            BuiltInCalendar::WeekdayOnly,
        ] {
            let id = built_in.canonical_id().to_owned();
            calendars.insert(
                id.clone(),
                CalendarDefinition {
                    calendar_id: id,
                    base_rules: built_in,
                    timezone: built_in.timezone().to_owned(),
                    regular_close_local: built_in.regular_close_local().to_owned(),
                    inherit_global_overrides: true,
                },
            );
        }

        let overrides = vec![
            CalendarOverride {
                override_id: "nyse-2001-09-11-emergency".to_owned(),
                scope: CalendarScope::Region {
                    calendar_id: "nyse".to_owned(),
                },
                start_date: "2001-09-11".to_owned(),
                end_date: "2001-09-14".to_owned(),
                action: CalendarOverrideAction::FullDayClosed {
                    closure_type: ClosureType::EmergencyClosure,
                },
                rationale: "September 11 attacks — US equity markets closed 4 consecutive sessions"
                    .to_owned(),
                authority: "NYSE/SEC".to_owned(),
                recorded_by: "system-seed".to_owned(),
            },
            CalendarOverride {
                override_id: "nyse-2012-10-29-sandy".to_owned(),
                scope: CalendarScope::Region {
                    calendar_id: "nyse".to_owned(),
                },
                start_date: "2012-10-29".to_owned(),
                end_date: "2012-10-30".to_owned(),
                action: CalendarOverrideAction::FullDayClosed {
                    closure_type: ClosureType::WeatherDisaster,
                },
                rationale: "Hurricane Sandy — NYSE closed for severe weather".to_owned(),
                authority: "NYSE".to_owned(),
                recorded_by: "system-seed".to_owned(),
            },
            CalendarOverride {
                override_id: "nyse-2018-12-05-bush".to_owned(),
                scope: CalendarScope::Region {
                    calendar_id: "nyse".to_owned(),
                },
                start_date: "2018-12-05".to_owned(),
                end_date: "2018-12-05".to_owned(),
                action: CalendarOverrideAction::FullDayClosed {
                    closure_type: ClosureType::NationalMourning,
                },
                rationale: "National Day of Mourning for President George H.W. Bush".to_owned(),
                authority: "NYSE".to_owned(),
                recorded_by: "system-seed".to_owned(),
            },
            CalendarOverride {
                override_id: "lse-2022-09-19-elizabeth".to_owned(),
                scope: CalendarScope::Region {
                    calendar_id: "lse".to_owned(),
                },
                start_date: "2022-09-19".to_owned(),
                end_date: "2022-09-19".to_owned(),
                action: CalendarOverrideAction::FullDayClosed {
                    closure_type: ClosureType::NationalMourning,
                },
                rationale: "State Funeral of Her Majesty Queen Elizabeth II".to_owned(),
                authority: "LSE/HM Treasury".to_owned(),
                recorded_by: "system-seed".to_owned(),
            },
            CalendarOverride {
                override_id: "lse-2023-05-08-coronation".to_owned(),
                scope: CalendarScope::Region {
                    calendar_id: "lse".to_owned(),
                },
                start_date: "2023-05-08".to_owned(),
                end_date: "2023-05-08".to_owned(),
                action: CalendarOverrideAction::FullDayClosed {
                    closure_type: ClosureType::RoyalProclamation,
                },
                rationale: "Bank Holiday for the Coronation of King Charles III".to_owned(),
                authority: "LSE/HM Treasury".to_owned(),
                recorded_by: "system-seed".to_owned(),
            },
            CalendarOverride {
                override_id: "nyse-2025-01-09-carter".to_owned(),
                scope: CalendarScope::Region {
                    calendar_id: "nyse".to_owned(),
                },
                start_date: "2025-01-09".to_owned(),
                end_date: "2025-01-09".to_owned(),
                action: CalendarOverrideAction::FullDayClosed {
                    closure_type: ClosureType::NationalMourning,
                },
                rationale: "National Day of Mourning for President Jimmy Carter".to_owned(),
                authority: "NYSE".to_owned(),
                recorded_by: "system-seed".to_owned(),
            },
        ];

        Self {
            calendars,
            overrides,
            security_halts: Vec::new(),
        }
    }

    /// Registers a custom calendar definition (e.g., firm-specific or regional exchange).
    pub fn register_calendar(&mut self, def: CalendarDefinition) {
        self.calendars.insert(def.calendar_id.clone(), def);
    }

    /// Adds a validated data-driven override (rejecting empty rationale or inverted date ranges).
    pub fn add_override(&mut self, ov: CalendarOverride) -> Result<(), SqlError> {
        let start = SimpleDate::parse(&ov.start_date)?;
        let end = SimpleDate::parse(&ov.end_date)?;
        if end < start {
            return Err(SqlError::InvalidSpec(format!(
                "calendar override `{}` end_date ({}) precedes start_date ({})",
                ov.override_id, ov.end_date, ov.start_date
            )));
        }
        if ov.rationale.trim().is_empty() {
            return Err(SqlError::InvalidSpec(format!(
                "calendar override `{}` requires a non-empty audit rationale",
                ov.override_id
            )));
        }
        self.overrides.retain(|existing| existing.override_id != ov.override_id);
        self.overrides.push(ov);
        Ok(())
    }

    /// Removes a manual override by `override_id`, returning `true` if one was removed.
    pub fn remove_override(&mut self, override_id: &str) -> bool {
        let before = self.overrides.len();
        self.overrides.retain(|existing| existing.override_id != override_id);
        self.overrides.len() != before
    }

    /// Adds a validated fine-grained security trading halt.
    pub fn add_security_halt(&mut self, halt: SecurityHalt) -> Result<(), SqlError> {
        let start = SimpleDate::parse(&halt.start_date)?;
        let end = SimpleDate::parse(&halt.end_date)?;
        if end < start {
            return Err(SqlError::InvalidSpec(format!(
                "security halt `{}` end_date precedes start_date",
                halt.halt_id
            )));
        }
        if halt.security_id.trim().is_empty() || halt.rationale.trim().is_empty() {
            return Err(SqlError::InvalidSpec(
                "security halt requires non-empty security_id and rationale".to_owned(),
            ));
        }
        self.security_halts.retain(|existing| existing.halt_id != halt.halt_id);
        self.security_halts.push(halt);
        Ok(())
    }

    /// Removes a security trading halt by `halt_id`, returning `true` if one was removed.
    pub fn remove_security_halt(&mut self, halt_id: &str) -> bool {
        let before = self.security_halts.len();
        self.security_halts.retain(|existing| existing.halt_id != halt_id);
        self.security_halts.len() != before
    }

    /// Resolves the exact day status for ONE named calendar (`"nyse"`, `"lse"`, `"tse"`, etc.),
    /// layering: Built-in rules -> Global overrides (if inherited) -> Region overrides (highest precedence!).
    pub fn evaluate_single(
        &self,
        calendar_id_raw: &str,
        date_ymd: &str,
    ) -> Result<MarketDayStatus, SqlError> {
        let dt = SimpleDate::parse(date_ymd)?;
        let canonical = BuiltInCalendar::from_alias(calendar_id_raw).map_or_else(
            || calendar_id_raw.trim().to_ascii_lowercase(),
            |b| b.canonical_id().to_owned(),
        );
        let def = self.calendars.get(&canonical).ok_or_else(|| {
            SqlError::InvalidSpec(format!("unknown calendar `{calendar_id_raw}`"))
        })?;

        let rule = eval_builtin_rule(def.base_rules, dt);
        let mut status = MarketDayStatus {
            calendar_id: def.calendar_id.clone(),
            date: dt.to_string(),
            session: rule.session,
            is_trading_day: rule.session != MarketSessionKind::Closed,
            is_half_day: rule.session == MarketSessionKind::HalfDay,
            timezone: def.timezone.clone(),
            close_time_local: rule.close_time_local.map(ToOwned::to_owned),
            closure_type: rule.closure_type,
            rationale: rule.rationale.map(ToOwned::to_owned),
            authority: None,
            expected_volume_factor: rule.expected_volume_factor,
            provenance: DayStatusSource::CalculatedRule,
        };

        // Layer 2: Global overrides (applied only if this calendar inherits global overrides)
        if def.inherit_global_overrides {
            for ov in &self.overrides {
                if matches!(ov.scope, CalendarScope::Global) && override_covers(ov, dt) {
                    apply_override(
                        &mut status,
                        ov,
                        DayStatusSource::GlobalOverride {
                            override_id: ov.override_id.clone(),
                        },
                        &def.regular_close_local,
                    );
                }
            }
        }

        // Layer 3: Region-specific overrides (highest precedence — can even ForceOpen over a Global holiday!)
        for ov in &self.overrides {
            if let CalendarScope::Region { calendar_id } = &ov.scope {
                let ov_canon = BuiltInCalendar::from_alias(calendar_id)
                    .map_or_else(|| calendar_id.to_ascii_lowercase(), |b| b.canonical_id().to_owned());
                if ov_canon == canonical && override_covers(ov, dt) {
                    apply_override(
                        &mut status,
                        ov,
                        DayStatusSource::RegionOverride {
                            override_id: ov.override_id.clone(),
                        },
                        &def.regular_close_local,
                    );
                }
            }
        }

        Ok(status)
    }

    /// Evaluates any composable [`CalendarExpr`] (`Single`, `Global`, `UnionAnyOpen`, `IntersectionAllOpen`)
    /// and returns both the composite decision and the complete per-region breakdown!
    pub fn evaluate_date(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
    ) -> Result<CompositeDayStatus, SqlError> {
        let dt = SimpleDate::parse(date_ymd)?;
        let date_str = dt.to_string();
        let mut per_region = BTreeMap::new();
        let is_trading_day = self.eval_expr_recursive(expr, &date_str, &mut per_region)?;

        let mut open_regions = Vec::new();
        let mut closed_regions = Vec::new();
        let mut open_vol_sum = 0.0_f64;
        let mut any_open_half_day = false;
        let mut all_open_half_day = true;

        for (cid, st) in &per_region {
            if st.is_trading_day {
                open_regions.push(cid.clone());
                open_vol_sum += st.expected_volume_factor;
                if st.is_half_day {
                    any_open_half_day = true;
                } else {
                    all_open_half_day = false;
                }
            } else {
                closed_regions.push(cid.clone());
            }
        }

        let expected_volume_factor = if !is_trading_day || open_regions.is_empty() {
            0.0
        } else {
            #[allow(clippy::cast_precision_loss)]
            let denom = per_region.len().max(1) as f64;
            (open_vol_sum / denom).clamp(0.0, 1.0)
        };

        let is_half_day = is_trading_day
            && !open_regions.is_empty()
            && (all_open_half_day || (per_region.len() == 1 && any_open_half_day));

        Ok(CompositeDayStatus {
            date: date_str,
            expr: expr.clone(),
            is_trading_day,
            is_half_day,
            open_regions,
            closed_regions,
            expected_volume_factor,
            per_region,
        })
    }

    fn eval_expr_recursive(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
        per_region: &mut BTreeMap<String, MarketDayStatus>,
    ) -> Result<bool, SqlError> {
        match expr {
            CalendarExpr::Single { calendar_id } => {
                let st = self.evaluate_single(calendar_id, date_ymd)?;
                let open = st.is_trading_day;
                per_region.insert(st.calendar_id.clone(), st);
                Ok(open)
            }
            CalendarExpr::Global => {
                let st = self.evaluate_single("global", date_ymd)?;
                let open = st.is_trading_day;
                per_region.insert(st.calendar_id.clone(), st);
                Ok(open)
            }
            CalendarExpr::UnionAnyOpen { calendars } => {
                let mut any_open = false;
                for c in calendars {
                    if self.eval_expr_recursive(c, date_ymd, per_region)? {
                        any_open = true;
                    }
                }
                Ok(any_open)
            }
            CalendarExpr::IntersectionAllOpen { calendars } => {
                let mut all_open = !calendars.is_empty();
                for c in calendars {
                    if !self.eval_expr_recursive(c, date_ymd, per_region)? {
                        all_open = false;
                    }
                }
                Ok(all_open)
            }
        }
    }

    /// Returns `true` if `date_ymd` is a trading/business day under `expr` (honoring all overrides!).
    pub fn is_trading_day(&self, expr: &CalendarExpr, date_ymd: &str) -> Result<bool, SqlError> {
        Ok(self.evaluate_date(expr, date_ymd)?.is_trading_day)
    }

    /// Computes relative trading date `T + n` (or `T - |n|` for negative `n`), honoring ALL
    /// calculated jurisdiction holidays AND data-driven overrides (e.g. 9/11 multi-day closures).
    pub fn add_trading_days(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
        offset_days: i32,
    ) -> Result<String, SqlError> {
        let mut cur = SimpleDate::parse(date_ymd)?;
        if offset_days == 0 {
            return Ok(cur.to_string());
        }
        let step = if offset_days > 0 { 1 } else { -1 };
        let mut remaining = offset_days.unsigned_abs();
        let mut guard = 0_u32;
        while remaining > 0 {
            guard += 1;
            if guard > 4_000 {
                return Err(SqlError::InvalidSpec(
                    "calendar add_trading_days exceeded 4000-day safety bound (all days closed?)"
                        .to_owned(),
                ));
            }
            cur = cur.add_days(step);
            if self.is_trading_day(expr, &cur.to_string())? {
                remaining -= 1;
            }
        }
        Ok(cur.to_string())
    }

    /// Returns the strictly preceding trading day (`T - 1`).
    pub fn prev_trading_day(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
    ) -> Result<String, SqlError> {
        self.add_trading_days(expr, date_ymd, -1)
    }

    /// Returns the strictly following trading day (`T + 1`).
    pub fn next_trading_day(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
    ) -> Result<String, SqlError> {
        self.add_trading_days(expr, date_ymd, 1)
    }

    /// Adjusts `date_ymd` onto a valid trading day using `Following`, `Preceding`, or `ModifiedFollowing`.
    pub fn adjust_date(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
        convention: RollConvention,
    ) -> Result<String, SqlError> {
        let dt = SimpleDate::parse(date_ymd)?;
        if self.is_trading_day(expr, &dt.to_string())? {
            return Ok(dt.to_string());
        }
        match convention {
            RollConvention::Following => self.next_trading_day(expr, &dt.to_string()),
            RollConvention::Preceding => self.prev_trading_day(expr, &dt.to_string()),
            RollConvention::ModifiedFollowing => {
                let fwd = self.next_trading_day(expr, &dt.to_string())?;
                let fwd_dt = SimpleDate::parse(&fwd)?;
                if fwd_dt.month == dt.month {
                    Ok(fwd)
                } else {
                    self.prev_trading_day(expr, &dt.to_string())
                }
            }
        }
    }

    /// Counts signed trading days in `(start_ymd, end_ymd]` (or negative if `end_ymd < start_ymd`).
    pub fn trading_days_between(
        &self,
        expr: &CalendarExpr,
        start_ymd: &str,
        end_ymd: &str,
    ) -> Result<i64, SqlError> {
        let s = SimpleDate::parse(start_ymd)?;
        let e = SimpleDate::parse(end_ymd)?;
        if s == e {
            return Ok(0);
        }
        let (lo, hi, sign) = if s < e { (s, e, 1_i64) } else { (e, s, -1_i64) };
        let mut cur = lo;
        let mut count = 0_i64;
        while cur < hi {
            cur = cur.add_days(1);
            if self.is_trading_day(expr, &cur.to_string())? {
                count += 1;
            }
        }
        Ok(count * sign)
    }

    /// Evaluates a single security's trading & DQ context on `date_ymd` across `expr`, combining
    /// market calendar status (full/half-day/closed) with fine-grained [`SecurityHalt`] records!
    pub fn evaluate_security_day(
        &self,
        expr: &CalendarExpr,
        date_ymd: &str,
        security_id: &str,
    ) -> Result<SecurityDayContext, SqlError> {
        let dt = SimpleDate::parse(date_ymd)?;
        let market_status = self.evaluate_date(expr, date_ymd)?;
        let mut cal_ids = Vec::new();
        expr.collect_calendar_ids(&mut cal_ids);

        let active_halts: Vec<SecurityHalt> = self
            .security_halts
            .iter()
            .filter(|h| {
                h.security_id.eq_ignore_ascii_case(security_id)
                    && (h.calendar_id == "*" || cal_ids.iter().any(|c| c == &h.calendar_id))
                    && halt_covers(h, dt)
            })
            .cloned()
            .collect();

        let is_halted_full_day = active_halts.iter().any(|h| h.full_day);
        let halt_min_vol = active_halts
            .iter()
            .map(|h| h.expected_volume_factor)
            .fold(1.0_f64, f64::min);

        let effective_volume_factor = if !market_status.is_trading_day || is_halted_full_day {
            0.0
        } else {
            (market_status.expected_volume_factor * halt_min_vol).clamp(0.0, 1.0)
        };

        let suppress_missing_volume_dq = !market_status.is_trading_day || is_halted_full_day;
        let dq_rationale = if !market_status.is_trading_day {
            format!("Market closed under {expr:?} on {date_ymd}")
        } else if is_halted_full_day {
            let reasons: Vec<&str> = active_halts.iter().map(|h| h.rationale.as_str()).collect();
            format!(
                "Security `{security_id}` halted full day: {}",
                reasons.join("; ")
            )
        } else if !active_halts.is_empty() {
            let reasons: Vec<&str> = active_halts.iter().map(|h| h.rationale.as_str()).collect();
            format!(
                "Security `{security_id}` partially halted (expected volume factor {effective_volume_factor:.2}): {}",
                reasons.join("; ")
            )
        } else if market_status.is_half_day {
            format!(
                "Half-day early close session (expected volume factor {effective_volume_factor:.2})"
            )
        } else {
            "Normal full trading session".to_owned()
        };

        Ok(SecurityDayContext {
            date: dt.to_string(),
            security_id: security_id.to_owned(),
            market_status,
            active_halts,
            is_halted_full_day,
            effective_volume_factor,
            suppress_missing_volume_dq,
            dq_rationale,
        })
    }

    /// Enumerates every holiday/closure date in `[start_year, end_year]` for a [`CalendarExpr`]
    /// (used by `Kimball.date_spine` so `dim_date` reflects LSE, TSE, EUREX, NYSE, unions, and overrides!).
    pub fn closed_weekdays_in_years(
        &self,
        expr: &CalendarExpr,
        start_year: i32,
        end_year: i32,
    ) -> Result<Vec<String>, SqlError> {
        let mut cur = SimpleDate {
            year: start_year,
            month: 1,
            day: 1,
        };
        let end = SimpleDate {
            year: end_year,
            month: 12,
            day: 31,
        };
        let mut out = Vec::new();
        while cur <= end {
            if !cur.is_weekend() && !self.is_trading_day(expr, &cur.to_string())? {
                out.push(cur.to_string());
            }
            cur = cur.add_days(1);
        }
        Ok(out)
    }

    /// Enumerates every half-day / early-close date in `[start_year, end_year]` for a [`CalendarExpr`].
    pub fn half_days_in_years(
        &self,
        expr: &CalendarExpr,
        start_year: i32,
        end_year: i32,
    ) -> Result<Vec<String>, SqlError> {
        let mut cur = SimpleDate {
            year: start_year,
            month: 1,
            day: 1,
        };
        let end = SimpleDate {
            year: end_year,
            month: 12,
            day: 31,
        };
        let mut out = Vec::new();
        while cur <= end {
            let st = self.evaluate_date(expr, &cur.to_string())?;
            if st.is_half_day {
                out.push(cur.to_string());
            }
            cur = cur.add_days(1);
        }
        Ok(out)
    }
}

fn override_covers(ov: &CalendarOverride, dt: SimpleDate) -> bool {
    let Ok(s) = SimpleDate::parse(&ov.start_date) else {
        return false;
    };
    let Ok(e) = SimpleDate::parse(&ov.end_date) else {
        return false;
    };
    dt >= s && dt <= e
}

fn halt_covers(h: &SecurityHalt, dt: SimpleDate) -> bool {
    let Ok(s) = SimpleDate::parse(&h.start_date) else {
        return false;
    };
    let Ok(e) = SimpleDate::parse(&h.end_date) else {
        return false;
    };
    dt >= s && dt <= e
}

fn apply_override(
    status: &mut MarketDayStatus,
    ov: &CalendarOverride,
    provenance: DayStatusSource,
    default_close: &str,
) {
    status.rationale = Some(ov.rationale.clone());
    status.authority = Some(ov.authority.clone());
    status.provenance = provenance;
    match &ov.action {
        CalendarOverrideAction::FullDayClosed { closure_type } => {
            status.session = MarketSessionKind::Closed;
            status.is_trading_day = false;
            status.is_half_day = false;
            status.close_time_local = None;
            status.closure_type = Some(*closure_type);
            status.expected_volume_factor = 0.0;
        }
        CalendarOverrideAction::HalfDayEarlyClose {
            closure_type,
            close_time_local,
            expected_volume_factor,
        } => {
            status.session = MarketSessionKind::HalfDay;
            status.is_trading_day = true;
            status.is_half_day = true;
            status.close_time_local = Some(close_time_local.clone());
            status.closure_type = Some(*closure_type);
            status.expected_volume_factor = expected_volume_factor.clamp(0.0, 1.0);
        }
        CalendarOverrideAction::DelayedOpen {
            expected_volume_factor,
            ..
        } => {
            status.session = MarketSessionKind::DelayedOpen;
            status.is_trading_day = true;
            status.is_half_day = false;
            status.close_time_local = Some(default_close.to_owned());
            status.closure_type = Some(ClosureType::MarketHalt);
            status.expected_volume_factor = expected_volume_factor.clamp(0.0, 1.0);
        }
        CalendarOverrideAction::ForceOpen {
            close_time_local,
            expected_volume_factor,
        } => {
            status.session = MarketSessionKind::Open;
            status.is_trading_day = true;
            status.is_half_day = false;
            status.close_time_local = Some(
                close_time_local
                    .clone()
                    .unwrap_or_else(|| default_close.to_owned()),
            );
            status.closure_type = None;
            status.expected_volume_factor = expected_volume_factor.clamp(0.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_jurisdiction_nyse_lse_tse_holidays_and_union_vs_intersection() {
        let reg = CalendarRegistry::with_standard_markets();

        // July 4, 2025 (Friday): NYSE closed, LSE & TSE OPEN!
        assert!(!reg.is_trading_day(&CalendarExpr::parse("nyse").unwrap(), "2025-07-04").unwrap());
        assert!(reg.is_trading_day(&CalendarExpr::parse("lse").unwrap(), "2025-07-04").unwrap());
        assert!(reg.is_trading_day(&CalendarExpr::parse("tse").unwrap(), "2025-07-04").unwrap());

        // Boxing Day Dec 26, 2025 (Friday): LSE closed, NYSE & TSE OPEN!
        assert!(reg.is_trading_day(&CalendarExpr::parse("nyse").unwrap(), "2025-12-26").unwrap());
        assert!(!reg.is_trading_day(&CalendarExpr::parse("lse").unwrap(), "2025-12-26").unwrap());
        assert!(reg.is_trading_day(&CalendarExpr::parse("tse").unwrap(), "2025-12-26").unwrap());

        // Christmas Day Dec 25, 2025 (Thursday): NYSE & LSE closed, TSE (Tokyo) OPEN!
        assert!(!reg.is_trading_day(&CalendarExpr::parse("nyse").unwrap(), "2025-12-25").unwrap());
        assert!(!reg.is_trading_day(&CalendarExpr::parse("lse").unwrap(), "2025-12-25").unwrap());
        assert!(reg.is_trading_day(&CalendarExpr::parse("tse").unwrap(), "2025-12-25").unwrap());

        // Golden Week May 5, 2025 (Children's Day, Mon) + UK Early May Bank Holiday -> NYSE OPEN, LSE & TSE closed!
        assert!(reg.is_trading_day(&CalendarExpr::parse("nyse").unwrap(), "2025-05-05").unwrap());
        assert!(!reg.is_trading_day(&CalendarExpr::parse("lse").unwrap(), "2025-05-05").unwrap());
        assert!(!reg.is_trading_day(&CalendarExpr::parse("tse").unwrap(), "2025-05-05").unwrap());

        // Union (AnyOpen): Global blotter runs on Jul 4 because LSE & TSE are open, with per-region status!
        let union_expr = CalendarExpr::parse("union(nyse,lse,tse)").unwrap();
        let jul4_union = reg.evaluate_date(&union_expr, "2025-07-04").unwrap();
        assert!(jul4_union.is_trading_day);
        assert_eq!(jul4_union.closed_regions, vec!["nyse"]);
        assert_eq!(jul4_union.open_regions, vec!["lse", "tse"]);
        assert_eq!(
            jul4_union.per_region["nyse"].rationale.as_deref(),
            Some("Independence Day")
        );

        // Intersection (AllOpen): USD/GBP settlement skips BOTH Jul 4 AND Boxing Day!
        let fx_expr = CalendarExpr::parse("all(nyse,lse)").unwrap();
        assert!(!reg.is_trading_day(&fx_expr, "2025-07-04").unwrap());
        assert!(!reg.is_trading_day(&fx_expr, "2025-12-26").unwrap());
        assert!(reg.is_trading_day(&fx_expr, "2025-07-07").unwrap());
    }

    #[test]
    fn emergency_911_presidential_mourning_half_days_global_force_open_and_security_halts() {
        let mut reg = CalendarRegistry::with_standard_markets();
        let nyse = CalendarExpr::parse("nyse").unwrap();

        // 1. September 11, 2001 multi-day closure: prev_trading_day(2001-09-17) == 2001-09-10!
        assert!(!reg.is_trading_day(&nyse, "2001-09-11").unwrap());
        assert!(!reg.is_trading_day(&nyse, "2001-09-14").unwrap());
        assert_eq!(reg.prev_trading_day(&nyse, "2001-09-17").unwrap(), "2001-09-10");
        assert_eq!(reg.add_trading_days(&nyse, "2001-09-10", 1).unwrap(), "2001-09-17");

        // 2. President Jimmy Carter National Day of Mourning (2025-01-09): T+1 from Jan 8 -> Jan 10!
        assert_eq!(reg.add_trading_days(&nyse, "2025-01-08", 1).unwrap(), "2025-01-10");
        let carter = reg.evaluate_single("nyse", "2025-01-09").unwrap();
        assert_eq!(carter.closure_type, Some(ClosureType::NationalMourning));
        assert!(carter.rationale.unwrap().contains("Jimmy Carter"));

        // 3. Ad-hoc Half-Day Market Halt override & calculated Black Friday half-day volume factor
        let bf = reg.evaluate_single("nyse", "2026-11-27").unwrap();
        assert!(bf.is_trading_day);
        assert!(bf.is_half_day);
        assert_eq!(bf.close_time_local.as_deref(), Some("13:00"));
        assert!((bf.expected_volume_factor - 0.55).abs() < 1e-6);

        // 4. Global override with Region ForceOpen exception (e.g. Global firm holiday on Dec 25,
        //    but Tokyo desk explicitly ForceOpen!)
        reg.add_override(CalendarOverride {
            override_id: "global-xmas-2026".to_owned(),
            scope: CalendarScope::Global,
            start_date: "2026-12-25".to_owned(),
            end_date: "2026-12-25".to_owned(),
            action: CalendarOverrideAction::FullDayClosed {
                closure_type: ClosureType::FirmHoliday,
            },
            rationale: "Global Christmas Closure".to_owned(),
            authority: "FirmOps".to_owned(),
            recorded_by: "ops".to_owned(),
        })
        .unwrap();
        assert!(!reg.is_trading_day(&CalendarExpr::parse("tse").unwrap(), "2026-12-25").unwrap());

        reg.add_override(CalendarOverride {
            override_id: "tse-xmas-open-2026".to_owned(),
            scope: CalendarScope::Region {
                calendar_id: "tse".to_owned(),
            },
            start_date: "2026-12-25".to_owned(),
            end_date: "2026-12-25".to_owned(),
            action: CalendarOverrideAction::ForceOpen {
                close_time_local: Some("15:30".to_owned()),
                expected_volume_factor: 0.70,
            },
            rationale: "Tokyo Exchange remains open on Dec 25".to_owned(),
            authority: "JPX".to_owned(),
            recorded_by: "tokyo-desk".to_owned(),
        })
        .unwrap();
        let tse_xmas = reg.evaluate_single("tse", "2026-12-25").unwrap();
        assert!(tse_xmas.is_trading_day);
        assert!((tse_xmas.expected_volume_factor - 0.70).abs() < 1e-6);

        // 5. Fine-grained Security-Level Trading Halt suppresses missing-volume DQ false positives!
        reg.add_security_halt(SecurityHalt {
            halt_id: "halt-aapl-2026-06-10".to_owned(),
            security_id_kind: SecurityIdKind::Cusip,
            security_id: "037833100".to_owned(),
            calendar_id: "nyse".to_owned(),
            start_date: "2026-06-10".to_owned(),
            end_date: "2026-06-10".to_owned(),
            full_day: true,
            halt_start_utc: None,
            halt_end_utc: None,
            halt_type: SecurityHaltType::NewsPending,
            expected_volume_factor: 0.0,
            rationale: "SEC Rule 12k-2 news-pending halt".to_owned(),
            authority: "NYSE/SEC".to_owned(),
            recorded_by: "surveillance".to_owned(),
        })
        .unwrap();
        let sec_ctx = reg
            .evaluate_security_day(&nyse, "2026-06-10", "037833100")
            .unwrap();
        assert!(sec_ctx.is_halted_full_day);
        assert!(sec_ctx.suppress_missing_volume_dq);
        assert!((sec_ctx.effective_volume_factor - 0.0).abs() < 1e-6);
        assert!(sec_ctx.dq_rationale.contains("news-pending"));
    }
}
