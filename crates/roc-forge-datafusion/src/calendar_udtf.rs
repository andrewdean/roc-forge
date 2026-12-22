//! DataFusion 56 Multi-Jurisdiction Financial Calendar Table Functions (UDTFs) & Scalar UDFs.
//!
//! Powered by [`roc_forge_sql::CalendarRegistry`] (NYSE, LSE, TSE/JPX, EUREX, Global, Weekday,
//! custom calendars, audited single/multi-day closures, half-days, delayed opens, force-opens,
//! and fine-grained security trading halts):
//!
//! - **Table Functions (UDTFs — joinable as ordinary SQL tables):**
//!   - `trading_calendar(venue_expr, start_date, end_date [, mode [, inline_overrides_json]])`
//!   - `calendar_overrides([venue])`
//!   - `security_halts([security_id [, start_date [, end_date]]])`
//! - **Row-Level Vectorized Scalar UDFs:**
//!   - `add_trading_days(venue_expr, date, offset_days) -> Date32`
//!   - `is_trading_day(venue_expr, date) -> Boolean`
//!   - `trading_days_between(venue_expr, start_date, end_date) -> Int64`

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, Int32Builder, Int64Builder, StringBuilder,
    UInt8Builder,
};
use arrow_array::{Array, Date32Array, Int32Array, Int64Array, RecordBatch, StringArray, StringViewArray};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use datafusion::catalog::TableFunctionImpl;
use datafusion::common::{DataFusionError, Result as DfResult, ScalarValue};
use datafusion::datasource::{MemTable, TableProvider};
use datafusion::execution::context::SessionContext;
use datafusion::logical_expr::{
    ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};
use roc_forge_sql::{
    BuiltInCalendar, CalendarDefinition, CalendarExpr, CalendarOverride, CalendarOverrideAction,
    CalendarRegistry, CalendarScope, ClosureType, DayStatusSource, MarketSessionKind,
    SecurityHalt, SecurityHaltType, SecurityIdKind, SimpleDate, SqlError,
};

/// Maximum date span permitted in a single `trading_calendar(...)` invocation (~100 years).
pub const MAX_CALENDAR_SPAN_DAYS: i64 = 36_600;

/// Canonical SQL names registered by [`register_calendar_functions`] (exported for federated routers).
pub const CALENDAR_SQL_FUNCTION_NAMES: &[&str] = &[
    "trading_calendar",
    "calendar_overrides",
    "security_halts",
    "add_trading_days",
    "is_trading_day",
    "trading_days_between",
];

/// Thread-safe, epoch-versioned wrapper around [`CalendarRegistry`] shared across DataFusion
/// sessions, HTTP/MCP control planes, and cache invalidation keys.
#[derive(Debug)]
pub struct VersionedCalendarRegistry {
    inner: RwLock<CalendarRegistry>,
    epoch: AtomicU64,
}

impl Default for VersionedCalendarRegistry {
    fn default() -> Self {
        Self::new(CalendarRegistry::with_standard_markets())
    }
}

impl VersionedCalendarRegistry {
    #[must_use]
    pub fn new(registry: CalendarRegistry) -> Self {
        Self {
            inner: RwLock::new(registry),
            epoch: AtomicU64::new(1),
        }
    }

    /// Monotonic generation counter bumped on every calendar/override/halt mutation.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Returns a cloned snapshot of the current [`CalendarRegistry`].
    #[must_use]
    pub fn snapshot(&self) -> CalendarRegistry {
        self.inner
            .read()
            .map_or_else(|_| CalendarRegistry::with_standard_markets(), |g| g.clone())
    }

    /// Replaces the entire registry (e.g., on startup PG hydration or peer sync) and bumps epoch.
    pub fn replace(&self, registry: CalendarRegistry) -> u64 {
        if let Ok(mut g) = self.inner.write() {
            *g = registry;
        }
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Registers a custom calendar definition and bumps epoch.
    pub fn register_calendar(&self, def: CalendarDefinition) -> u64 {
        if let Ok(mut g) = self.inner.write() {
            g.register_calendar(def);
        }
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Adds or updates a validated [`CalendarOverride`] and bumps epoch.
    pub fn add_override(&self, ov: CalendarOverride) -> Result<u64, SqlError> {
        let mut g = self
            .inner
            .write()
            .map_err(|_| SqlError::InvalidSpec("calendar registry lock poisoned".to_owned()))?;
        g.add_override(ov)?;
        drop(g);
        Ok(self.epoch.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Removes a [`CalendarOverride`] by ID and bumps epoch if present.
    pub fn remove_override(&self, override_id: &str) -> Result<(bool, u64), SqlError> {
        let mut g = self
            .inner
            .write()
            .map_err(|_| SqlError::InvalidSpec("calendar registry lock poisoned".to_owned()))?;
        let removed = g.remove_override(override_id);
        drop(g);
        let ep = if removed {
            self.epoch.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.epoch()
        };
        Ok((removed, ep))
    }

    /// Adds or updates a validated [`SecurityHalt`] and bumps epoch.
    pub fn add_security_halt(&self, halt: SecurityHalt) -> Result<u64, SqlError> {
        let mut g = self
            .inner
            .write()
            .map_err(|_| SqlError::InvalidSpec("calendar registry lock poisoned".to_owned()))?;
        g.add_security_halt(halt)?;
        drop(g);
        Ok(self.epoch.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Removes a [`SecurityHalt`] by ID and bumps epoch if present.
    pub fn remove_security_halt(&self, halt_id: &str) -> Result<(bool, u64), SqlError> {
        let mut g = self
            .inner
            .write()
            .map_err(|_| SqlError::InvalidSpec("calendar registry lock poisoned".to_owned()))?;
        let removed = g.remove_security_halt(halt_id);
        drop(g);
        let ep = if removed {
            self.epoch.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.epoch()
        };
        Ok((removed, ep))
    }
}

/// Filter mode controlling which dates `trading_calendar(...)` emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarTableMode {
    /// Open trading days (both full regular sessions and half-days).
    #[default]
    Trading,
    /// Full regular trading sessions only (excludes half-days).
    FullTrading,
    /// Shortened half-day or delayed-open sessions only.
    HalfDays,
    /// Inverse: non-trading days (weekends + holidays + manual closures).
    NonTrading,
    /// Non-weekend closures only (scheduled holidays + manual emergency/mourning closures).
    Closures,
    /// Only dates modified by manual or seeded global/regional overrides.
    Overrides,
    /// Complete continuous daily calendar spine.
    All,
}

impl CalendarTableMode {
    pub fn parse(raw: &str) -> DfResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trading" | "open" => Ok(Self::Trading),
            "full_trading" | "full" => Ok(Self::FullTrading),
            "half_days" | "half_day" | "early_close" => Ok(Self::HalfDays),
            "non_trading" | "closed" | "inverse" => Ok(Self::NonTrading),
            "closures" | "holidays" => Ok(Self::Closures),
            "overrides" | "events" => Ok(Self::Overrides),
            "all" | "spine" => Ok(Self::All),
            other => Err(DataFusionError::Plan(format!(
                "invalid trading_calendar mode `{other}` (expected: trading, full_trading, half_days, non_trading, closures, overrides, all)"
            ))),
        }
    }
}

/// Registers all 3 Calendar UDTFs (`trading_calendar`, `calendar_overrides`, `security_halts`)
/// and 3 Calendar Scalar UDFs (`add_trading_days`, `is_trading_day`, `trading_days_between`)
/// into a DataFusion 56 [`SessionContext`].
pub fn register_calendar_functions(
    ctx: &SessionContext,
    registry: Arc<VersionedCalendarRegistry>,
) {
    ctx.register_udtf(
        "trading_calendar",
        Arc::new(TradingCalendarUdtf {
            registry: Arc::clone(&registry),
        }),
    );
    ctx.register_udtf(
        "calendar_overrides",
        Arc::new(CalendarOverridesUdtf {
            registry: Arc::clone(&registry),
        }),
    );
    ctx.register_udtf(
        "security_halts",
        Arc::new(SecurityHaltsUdtf {
            registry: Arc::clone(&registry),
        }),
    );

    ctx.register_udf(ScalarUDF::from(AddTradingDaysUdf::new(Arc::clone(&registry))));
    ctx.register_udf(ScalarUDF::from(IsTradingDayUdf::new(Arc::clone(&registry))));
    ctx.register_udf(ScalarUDF::from(TradingDaysBetweenUdf::new(registry)));
}

// ---------------------------------------------------------------------------
// 1. UDTF: `trading_calendar(venue_expr, start_date, end_date [, mode [, inline_overrides_json]])`
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct TradingCalendarUdtf {
    registry: Arc<VersionedCalendarRegistry>,
}

impl TradingCalendarUdtf {
    #[must_use]
    pub fn new(registry: Arc<VersionedCalendarRegistry>) -> Self {
        Self { registry }
    }

    #[must_use]
    pub fn output_schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("calendar_date", DataType::Date32, false),
            Field::new("venue", DataType::Utf8, false),
            Field::new("is_trading_day", DataType::Boolean, false),
            Field::new("is_half_day", DataType::Boolean, false),
            Field::new("is_weekend", DataType::Boolean, false),
            Field::new("session_kind", DataType::Utf8, false),
            Field::new("close_time_local", DataType::Utf8, true),
            Field::new("expected_volume_factor", DataType::Float64, false),
            Field::new("closure_type", DataType::Utf8, true),
            Field::new("rationale", DataType::Utf8, true),
            Field::new("authority", DataType::Utf8, true),
            Field::new("provenance", DataType::Utf8, false),
            Field::new("override_id", DataType::Utf8, true),
            Field::new("day_of_week", DataType::UInt8, false),
            Field::new("prev_trading_day", DataType::Date32, false),
            Field::new("next_trading_day", DataType::Date32, false),
            Field::new("trading_day_seq", DataType::Int32, true),
        ]))
    }
}

impl TableFunctionImpl for TradingCalendarUdtf {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if !(3..=5).contains(&args.len()) {
            return Err(DataFusionError::Plan(format!(
                "trading_calendar expects 3 to 5 arguments (venue, start_date, end_date [, mode [, inline_overrides_json]]), got {}",
                args.len()
            )));
        }

        let venue_raw = extract_str_expr(&args[0], "venue")?;
        let start_date = extract_simple_date_expr(&args[1], "start_date")?;
        let end_date = extract_simple_date_expr(&args[2], "end_date")?;
        if end_date < start_date {
            return Err(DataFusionError::Plan(format!(
                "trading_calendar end_date ({end_date}) precedes start_date ({start_date})"
            )));
        }

        let start_days = simple_date_to_epoch_days(start_date);
        let end_days = simple_date_to_epoch_days(end_date);
        let span_days = i64::from(end_days) - i64::from(start_days) + 1;
        if span_days > MAX_CALENDAR_SPAN_DAYS {
            return Err(DataFusionError::Plan(format!(
                "trading_calendar span ({span_days} days) exceeds safety cap of {MAX_CALENDAR_SPAN_DAYS} days"
            )));
        }

        let mode = if let Some(m_expr) = args.get(3) {
            CalendarTableMode::parse(&extract_str_expr(m_expr, "mode")?)?
        } else {
            CalendarTableMode::Trading
        };

        let mut reg = self.registry.snapshot();
        if let Some(ov_expr) = args.get(4) {
            let raw_json = extract_str_expr(ov_expr, "inline_overrides_json")?;
            if !raw_json.trim().is_empty() {
                let inline: Vec<CalendarOverride> = serde_json::from_str(&raw_json).map_err(|e| {
                    DataFusionError::Plan(format!(
                        "trading_calendar invalid inline_overrides_json: {e}"
                    ))
                })?;
                for ov in inline {
                    reg.add_override(ov).map_err(|e| {
                        DataFusionError::Plan(format!("invalid inline calendar override: {e}"))
                    })?;
                }
            }
        }

        let cal_expr = CalendarExpr::parse(&venue_raw)
            .map_err(|e| DataFusionError::Plan(format!("invalid venue expression `{venue_raw}`: {e}")))?;

        let n = usize::try_from(span_days).unwrap_or(0);
        let mut evaluated = Vec::with_capacity(n);
        let mut cur = start_date;
        for _ in 0..n {
            let date_str = cur.to_string();
            let comp = reg.evaluate_date(&cal_expr, &date_str).map_err(|e| {
                DataFusionError::Execution(format!("calendar evaluation failed on {date_str}: {e}"))
            })?;
            evaluated.push((cur, comp));
            cur = cur.add_days(1);
        }

        // O(N) prev_trading_day & next_trading_day computation (only 2 boundary lookups!)
        let before_start = reg
            .prev_trading_day(&cal_expr, &start_date.to_string())
            .ok()
            .and_then(|s| SimpleDate::parse(&s).ok())
            .map_or(start_days - 1, simple_date_to_epoch_days);
        let after_end = reg
            .next_trading_day(&cal_expr, &end_date.to_string())
            .ok()
            .and_then(|s| SimpleDate::parse(&s).ok())
            .map_or(end_days + 1, simple_date_to_epoch_days);

        let mut prev_td = vec![before_start; n];
        let mut last_open = before_start;
        for (i, (dt, comp)) in evaluated.iter().enumerate() {
            prev_td[i] = last_open;
            if comp.is_trading_day {
                last_open = simple_date_to_epoch_days(*dt);
            }
        }

        let mut next_td = vec![after_end; n];
        let mut upcoming_open = after_end;
        for i in (0..n).rev() {
            next_td[i] = upcoming_open;
            if evaluated[i].1.is_trading_day {
                upcoming_open = simple_date_to_epoch_days(evaluated[i].0);
            }
        }

        let mut seq_counter = 0i32;
        let mut b_date = Date32Builder::new();
        let mut b_venue = StringBuilder::new();
        let mut b_trading = BooleanBuilder::new();
        let mut b_half = BooleanBuilder::new();
        let mut b_weekend = BooleanBuilder::new();
        let mut b_session = StringBuilder::new();
        let mut b_close = StringBuilder::new();
        let mut b_vol = Float64Builder::new();
        let mut b_closure = StringBuilder::new();
        let mut b_rationale = StringBuilder::new();
        let mut b_authority = StringBuilder::new();
        let mut b_provenance = StringBuilder::new();
        let mut b_ov_id = StringBuilder::new();
        let mut b_dow = UInt8Builder::new();
        let mut b_prev_td = Date32Builder::new();
        let mut b_next_td = Date32Builder::new();
        let mut b_seq = Int32Builder::new();

        for (i, (dt, comp)) in evaluated.iter().enumerate() {
            let td_seq = if comp.is_trading_day {
                seq_counter += 1;
                Some(seq_counter)
            } else {
                None
            };

            let single_detail = if comp.per_region.len() == 1 {
                comp.per_region.values().next()
            } else {
                None
            };

            let (session_str, close_time, closure_type, rationale, authority, prov_str, ov_id) =
                if let Some(st) = single_detail {
                    let (p_str, oid) = format_provenance(&st.provenance);
                    (
                        session_kind_str(st.session),
                        st.close_time_local.as_deref(),
                        st.closure_type.map(closure_type_str),
                        st.rationale.as_deref(),
                        st.authority.as_deref(),
                        p_str,
                        oid,
                    )
                } else {
                    let any_override = comp.per_region.values().find_map(|st| match &st.provenance {
                        DayStatusSource::GlobalOverride { override_id } => {
                            Some(("global_override", Some(override_id.as_str())))
                        }
                        DayStatusSource::RegionOverride { override_id } => {
                            Some(("region_override", Some(override_id.as_str())))
                        }
                        DayStatusSource::CalculatedRule => None,
                    });
                    let (p_str, oid) = any_override.unwrap_or(("calculated_rule", None));
                    let sess = if !comp.is_trading_day {
                        "closed"
                    } else if comp.is_half_day {
                        "half_day"
                    } else {
                        "open"
                    };
                    let first_closed = comp.per_region.values().find(|s| !s.is_trading_day);
                    (
                        sess,
                        None,
                        first_closed.and_then(|s| s.closure_type.map(closure_type_str)),
                        first_closed.and_then(|s| s.rationale.as_deref()),
                        first_closed.and_then(|s| s.authority.as_deref()),
                        p_str,
                        oid,
                    )
                };

            let is_weekend = dt.is_weekend();
            let is_override = ov_id.is_some();
            let include = match mode {
                CalendarTableMode::Trading => comp.is_trading_day,
                CalendarTableMode::FullTrading => comp.is_trading_day && !comp.is_half_day,
                CalendarTableMode::HalfDays => {
                    comp.is_half_day || session_str == "delayed_open"
                }
                CalendarTableMode::NonTrading => !comp.is_trading_day,
                CalendarTableMode::Closures => !comp.is_trading_day && !is_weekend,
                CalendarTableMode::Overrides => is_override,
                CalendarTableMode::All => true,
            };

            if !include {
                continue;
            }

            b_date.append_value(simple_date_to_epoch_days(*dt));
            b_venue.append_value(&venue_raw);
            b_trading.append_value(comp.is_trading_day);
            b_half.append_value(comp.is_half_day);
            b_weekend.append_value(is_weekend);
            b_session.append_value(session_str);
            b_close.append_option(close_time);
            b_vol.append_value(comp.expected_volume_factor);
            b_closure.append_option(closure_type);
            b_rationale.append_option(rationale);
            b_authority.append_option(authority);
            b_provenance.append_value(prov_str);
            b_ov_id.append_option(ov_id);
            b_dow.append_value(u8::try_from(dt.day_of_week()).unwrap_or(0));
            b_prev_td.append_value(prev_td[i]);
            b_next_td.append_value(next_td[i]);
            b_seq.append_option(td_seq);
        }

        let schema = Self::output_schema();
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(b_date.finish()),
                Arc::new(b_venue.finish()),
                Arc::new(b_trading.finish()),
                Arc::new(b_half.finish()),
                Arc::new(b_weekend.finish()),
                Arc::new(b_session.finish()),
                Arc::new(b_close.finish()),
                Arc::new(b_vol.finish()),
                Arc::new(b_closure.finish()),
                Arc::new(b_rationale.finish()),
                Arc::new(b_authority.finish()),
                Arc::new(b_provenance.finish()),
                Arc::new(b_ov_id.finish()),
                Arc::new(b_dow.finish()),
                Arc::new(b_prev_td.finish()),
                Arc::new(b_next_td.finish()),
                Arc::new(b_seq.finish()),
            ],
        )?;

        let partitions = if batch.num_rows() == 0 {
            vec![vec![]]
        } else {
            vec![vec![batch]]
        };
        Ok(Arc::new(MemTable::try_new(schema, partitions)?))
    }
}

// ---------------------------------------------------------------------------
// 2. UDTF: `calendar_overrides([venue])`
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct CalendarOverridesUdtf {
    registry: Arc<VersionedCalendarRegistry>,
}

impl CalendarOverridesUdtf {
    #[must_use]
    pub fn new(registry: Arc<VersionedCalendarRegistry>) -> Self {
        Self { registry }
    }

    /// Materializes a [`TableProvider`] containing active calendar overrides (optionally filtered by venue).
    pub fn build_table_provider(
        &self,
        venue_filter: Option<&str>,
    ) -> DfResult<Arc<dyn TableProvider>> {
        let normalized_filter = venue_filter.map(|v| {
            BuiltInCalendar::from_alias(v)
                .map_or_else(|| v.trim().to_ascii_lowercase(), |b| b.canonical_id().to_owned())
        });
        let reg = self.registry.snapshot();
        let mut b_id = StringBuilder::new();
        let mut b_scope = StringBuilder::new();
        let mut b_cal = StringBuilder::new();
        let mut b_start = Date32Builder::new();
        let mut b_end = Date32Builder::new();
        let mut b_action = StringBuilder::new();
        let mut b_ctype = StringBuilder::new();
        let mut b_time = StringBuilder::new();
        let mut b_vol = Float64Builder::new();
        let mut b_rat = StringBuilder::new();
        let mut b_auth = StringBuilder::new();
        let mut b_rec = StringBuilder::new();

        for ov in &reg.overrides {
            let (scope_str, cal_opt) = match &ov.scope {
                CalendarScope::Global => ("global", None),
                CalendarScope::Region { calendar_id } => ("region", Some(calendar_id.as_str())),
            };
            if let Some(ref vf) = normalized_filter
                && let Some(cid) = cal_opt
                && !cid.eq_ignore_ascii_case(vf)
            {
                continue;
            }
            let Ok(sd) = SimpleDate::parse(&ov.start_date) else {
                continue;
            };
            let Ok(ed) = SimpleDate::parse(&ov.end_date) else {
                continue;
            };
            let (action_str, ctype, time_opt, vol) = match &ov.action {
                CalendarOverrideAction::FullDayClosed { closure_type } => {
                    ("full_day_closed", Some(closure_type_str(*closure_type)), None, 0.0)
                }
                CalendarOverrideAction::HalfDayEarlyClose {
                    closure_type,
                    close_time_local,
                    expected_volume_factor,
                } => (
                    "half_day_early_close",
                    Some(closure_type_str(*closure_type)),
                    Some(close_time_local.as_str()),
                    *expected_volume_factor,
                ),
                CalendarOverrideAction::DelayedOpen {
                    open_time_local,
                    expected_volume_factor,
                } => (
                    "delayed_open",
                    None,
                    Some(open_time_local.as_str()),
                    *expected_volume_factor,
                ),
                CalendarOverrideAction::ForceOpen {
                    close_time_local,
                    expected_volume_factor,
                } => (
                    "force_open",
                    None,
                    close_time_local.as_deref(),
                    *expected_volume_factor,
                ),
            };

            b_id.append_value(&ov.override_id);
            b_scope.append_value(scope_str);
            b_cal.append_option(cal_opt);
            b_start.append_value(simple_date_to_epoch_days(sd));
            b_end.append_value(simple_date_to_epoch_days(ed));
            b_action.append_value(action_str);
            b_ctype.append_option(ctype);
            b_time.append_option(time_opt);
            b_vol.append_value(vol);
            b_rat.append_value(&ov.rationale);
            b_auth.append_value(&ov.authority);
            b_rec.append_value(&ov.recorded_by);
        }

        let schema = Self::output_schema();
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(b_id.finish()),
                Arc::new(b_scope.finish()),
                Arc::new(b_cal.finish()),
                Arc::new(b_start.finish()),
                Arc::new(b_end.finish()),
                Arc::new(b_action.finish()),
                Arc::new(b_ctype.finish()),
                Arc::new(b_time.finish()),
                Arc::new(b_vol.finish()),
                Arc::new(b_rat.finish()),
                Arc::new(b_auth.finish()),
                Arc::new(b_rec.finish()),
            ],
        )?;
        let partitions = if batch.num_rows() == 0 {
            vec![vec![]]
        } else {
            vec![vec![batch]]
        };
        Ok(Arc::new(MemTable::try_new(schema, partitions)?))
    }

    #[must_use]
    pub fn output_schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("override_id", DataType::Utf8, false),
            Field::new("scope", DataType::Utf8, false),
            Field::new("calendar_id", DataType::Utf8, true),
            Field::new("start_date", DataType::Date32, false),
            Field::new("end_date", DataType::Date32, false),
            Field::new("action_kind", DataType::Utf8, false),
            Field::new("closure_type", DataType::Utf8, true),
            Field::new("session_time_local", DataType::Utf8, true),
            Field::new("expected_volume_factor", DataType::Float64, false),
            Field::new("rationale", DataType::Utf8, false),
            Field::new("authority", DataType::Utf8, false),
            Field::new("recorded_by", DataType::Utf8, false),
        ]))
    }
}

impl TableFunctionImpl for CalendarOverridesUdtf {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if args.len() > 1 {
            return Err(DataFusionError::Plan(format!(
                "calendar_overrides expects 0 or 1 argument ([venue]), got {}",
                args.len()
            )));
        }
        let venue_filter = args
            .first()
            .map(|e| extract_str_expr(e, "venue"))
            .transpose()?;
        self.build_table_provider(venue_filter.as_deref())
    }
}

// ---------------------------------------------------------------------------
// 3. UDTF: `security_halts([security_id [, start_date [, end_date]]])`
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SecurityHaltsUdtf {
    registry: Arc<VersionedCalendarRegistry>,
}

impl SecurityHaltsUdtf {
    #[must_use]
    pub fn new(registry: Arc<VersionedCalendarRegistry>) -> Self {
        Self { registry }
    }

    /// Materializes a [`TableProvider`] containing active security halts (optionally filtered).
    pub fn build_table_provider(
        &self,
        sec_filter: Option<&str>,
        start_filter: Option<SimpleDate>,
        end_filter: Option<SimpleDate>,
    ) -> DfResult<Arc<dyn TableProvider>> {
        let sec_filter = sec_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*");
        let reg = self.registry.snapshot();
        let mut b_id = StringBuilder::new();
        let mut b_kind = StringBuilder::new();
        let mut b_sec = StringBuilder::new();
        let mut b_cal = StringBuilder::new();
        let mut b_start = Date32Builder::new();
        let mut b_end = Date32Builder::new();
        let mut b_full = BooleanBuilder::new();
        let mut b_halt_start = StringBuilder::new();
        let mut b_halt_end = StringBuilder::new();
        let mut b_halt_type = StringBuilder::new();
        let mut b_vol = Float64Builder::new();
        let mut b_rat = StringBuilder::new();
        let mut b_auth = StringBuilder::new();
        let mut b_recorded_by = StringBuilder::new();

        for h in &reg.security_halts {
            if let Some(sf) = sec_filter
                && !h.security_id.eq_ignore_ascii_case(sf)
            {
                continue;
            }
            let Ok(sd) = SimpleDate::parse(&h.start_date) else {
                continue;
            };
            let Ok(ed) = SimpleDate::parse(&h.end_date) else {
                continue;
            };
            if let Some(sf) = start_filter
                && ed < sf
            {
                continue;
            }
            if let Some(ef) = end_filter
                && sd > ef
            {
                continue;
            }
            b_id.append_value(&h.halt_id);
            b_kind.append_value(security_id_kind_str(h.security_id_kind));
            b_sec.append_value(&h.security_id);
            b_cal.append_value(&h.calendar_id);
            b_start.append_value(simple_date_to_epoch_days(sd));
            b_end.append_value(simple_date_to_epoch_days(ed));
            b_full.append_value(h.full_day);
            b_halt_start.append_option(h.halt_start_utc.as_deref());
            b_halt_end.append_option(h.halt_end_utc.as_deref());
            b_halt_type.append_value(security_halt_type_str(h.halt_type));
            b_vol.append_value(h.expected_volume_factor);
            b_rat.append_value(&h.rationale);
            b_auth.append_value(&h.authority);
            b_recorded_by.append_value(&h.recorded_by);
        }

        let schema = Self::output_schema();
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(b_id.finish()),
                Arc::new(b_kind.finish()),
                Arc::new(b_sec.finish()),
                Arc::new(b_cal.finish()),
                Arc::new(b_start.finish()),
                Arc::new(b_end.finish()),
                Arc::new(b_full.finish()),
                Arc::new(b_halt_start.finish()),
                Arc::new(b_halt_end.finish()),
                Arc::new(b_halt_type.finish()),
                Arc::new(b_vol.finish()),
                Arc::new(b_rat.finish()),
                Arc::new(b_auth.finish()),
                Arc::new(b_recorded_by.finish()),
            ],
        )?;
        let partitions = if batch.num_rows() == 0 {
            vec![vec![]]
        } else {
            vec![vec![batch]]
        };
        Ok(Arc::new(MemTable::try_new(schema, partitions)?))
    }

    #[must_use]
    pub fn output_schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("halt_id", DataType::Utf8, false),
            Field::new("security_id_kind", DataType::Utf8, false),
            Field::new("security_id", DataType::Utf8, false),
            Field::new("calendar_id", DataType::Utf8, false),
            Field::new("start_date", DataType::Date32, false),
            Field::new("end_date", DataType::Date32, false),
            Field::new("full_day", DataType::Boolean, false),
            Field::new("halt_start_utc", DataType::Utf8, true),
            Field::new("halt_end_utc", DataType::Utf8, true),
            Field::new("halt_type", DataType::Utf8, false),
            Field::new("expected_volume_factor", DataType::Float64, false),
            Field::new("rationale", DataType::Utf8, false),
            Field::new("authority", DataType::Utf8, false),
            Field::new("recorded_by", DataType::Utf8, false),
        ]))
    }
}

impl TableFunctionImpl for SecurityHaltsUdtf {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if args.len() > 3 {
            return Err(DataFusionError::Plan(format!(
                "security_halts expects 0 to 3 arguments ([security_id [, start_date [, end_date]]]), got {}",
                args.len()
            )));
        }
        let sec_filter = args
            .first()
            .map(|e| extract_str_expr(e, "security_id"))
            .transpose()?;
        let start_filter = args
            .get(1)
            .map(|e| extract_simple_date_expr(e, "start_date"))
            .transpose()?;
        let end_filter = args
            .get(2)
            .map(|e| extract_simple_date_expr(e, "end_date"))
            .transpose()?;
        self.build_table_provider(sec_filter.as_deref(), start_filter, end_filter)
    }
}

// ---------------------------------------------------------------------------
// 4. Row-Level Scalar UDFs: `add_trading_days`, `is_trading_day`, `trading_days_between`
// ---------------------------------------------------------------------------

struct AddTradingDaysUdf {
    registry: Arc<VersionedCalendarRegistry>,
    signature: Signature,
}

impl fmt::Debug for AddTradingDaysUdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddTradingDaysUdf").finish()
    }
}

impl PartialEq for AddTradingDaysUdf {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}
impl Eq for AddTradingDaysUdf {}
impl std::hash::Hash for AddTradingDaysUdf {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "add_trading_days".hash(state);
    }
}

impl AddTradingDaysUdf {
    fn new(registry: Arc<VersionedCalendarRegistry>) -> Self {
        Self {
            registry,
            signature: Signature::any(3, Volatility::Volatile),
        }
    }
}

impl ScalarUDFImpl for AddTradingDaysUdf {
    fn name(&self) -> &'static str {
        "add_trading_days"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DfResult<DataType> {
        Ok(DataType::Date32)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> DfResult<ColumnarValue> {
        let len = args.number_rows;
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let reg = self.registry.snapshot();
        let mut out = Date32Builder::with_capacity(len);

        for row in 0..len {
            let venue_opt = array_str_at(arrays[0].as_ref(), row);
            let date_opt = array_simple_date_at(arrays[1].as_ref(), row);
            let offset_opt = array_i32_at(arrays[2].as_ref(), row);
            match (venue_opt, date_opt, offset_opt) {
                (Some(v), Some(dt), Some(off)) => {
                    let expr = CalendarExpr::parse(&v).map_err(|e| {
                        DataFusionError::Execution(format!("add_trading_days venue error: {e}"))
                    })?;
                    let shifted = reg
                        .add_trading_days(&expr, &dt.to_string(), off)
                        .map_err(|e| {
                            DataFusionError::Execution(format!("add_trading_days error: {e}"))
                        })?;
                    let shifted_dt = SimpleDate::parse(&shifted).map_err(|e| {
                        DataFusionError::Execution(format!("add_trading_days parse error: {e}"))
                    })?;
                    out.append_value(simple_date_to_epoch_days(shifted_dt));
                }
                _ => out.append_null(),
            }
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}

struct IsTradingDayUdf {
    registry: Arc<VersionedCalendarRegistry>,
    signature: Signature,
}

impl fmt::Debug for IsTradingDayUdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IsTradingDayUdf").finish()
    }
}

impl PartialEq for IsTradingDayUdf {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}
impl Eq for IsTradingDayUdf {}
impl std::hash::Hash for IsTradingDayUdf {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "is_trading_day".hash(state);
    }
}

impl IsTradingDayUdf {
    fn new(registry: Arc<VersionedCalendarRegistry>) -> Self {
        Self {
            registry,
            signature: Signature::any(2, Volatility::Volatile),
        }
    }
}

impl ScalarUDFImpl for IsTradingDayUdf {
    fn name(&self) -> &'static str {
        "is_trading_day"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DfResult<DataType> {
        Ok(DataType::Boolean)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> DfResult<ColumnarValue> {
        let len = args.number_rows;
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let reg = self.registry.snapshot();
        let mut out = BooleanBuilder::with_capacity(len);

        for row in 0..len {
            match (
                array_str_at(arrays[0].as_ref(), row),
                array_simple_date_at(arrays[1].as_ref(), row),
            ) {
                (Some(v), Some(dt)) => {
                    let expr = CalendarExpr::parse(&v).map_err(|e| {
                        DataFusionError::Execution(format!("is_trading_day venue error: {e}"))
                    })?;
                    let is_td = reg.is_trading_day(&expr, &dt.to_string()).map_err(|e| {
                        DataFusionError::Execution(format!("is_trading_day error: {e}"))
                    })?;
                    out.append_value(is_td);
                }
                _ => out.append_null(),
            }
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}

struct TradingDaysBetweenUdf {
    registry: Arc<VersionedCalendarRegistry>,
    signature: Signature,
}

impl fmt::Debug for TradingDaysBetweenUdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TradingDaysBetweenUdf").finish()
    }
}

impl PartialEq for TradingDaysBetweenUdf {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}
impl Eq for TradingDaysBetweenUdf {}
impl std::hash::Hash for TradingDaysBetweenUdf {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "trading_days_between".hash(state);
    }
}

impl TradingDaysBetweenUdf {
    fn new(registry: Arc<VersionedCalendarRegistry>) -> Self {
        Self {
            registry,
            signature: Signature::any(3, Volatility::Volatile),
        }
    }
}

impl ScalarUDFImpl for TradingDaysBetweenUdf {
    fn name(&self) -> &'static str {
        "trading_days_between"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DfResult<DataType> {
        Ok(DataType::Int64)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> DfResult<ColumnarValue> {
        let len = args.number_rows;
        let arrays = ColumnarValue::values_to_arrays(&args.args)?;
        let reg = self.registry.snapshot();
        let mut out = Int64Builder::with_capacity(len);

        for row in 0..len {
            match (
                array_str_at(arrays[0].as_ref(), row),
                array_simple_date_at(arrays[1].as_ref(), row),
                array_simple_date_at(arrays[2].as_ref(), row),
            ) {
                (Some(v), Some(d1), Some(d2)) => {
                    let expr = CalendarExpr::parse(&v).map_err(|e| {
                        DataFusionError::Execution(format!("trading_days_between venue error: {e}"))
                    })?;
                    let cnt = reg
                        .trading_days_between(&expr, &d1.to_string(), &d2.to_string())
                        .map_err(|e| {
                            DataFusionError::Execution(format!("trading_days_between error: {e}"))
                        })?;
                    out.append_value(cnt);
                }
                _ => out.append_null(),
            }
        }
        Ok(ColumnarValue::Array(Arc::new(out.finish())))
    }
}

// ---------------------------------------------------------------------------
// Helpers: Date conversions, Expr literal extraction, enum formatting
// ---------------------------------------------------------------------------

/// Converts [`SimpleDate`] to Arrow `Date32` epoch days (days since 1970-01-01).
#[must_use]
pub fn simple_date_to_epoch_days(dt: SimpleDate) -> i32 {
    let y_adj = i64::from(dt.year) - i64::from(dt.month <= 2);
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let m_adj = i64::from(dt.month) + if dt.month > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(dt.day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    i32::try_from(days).unwrap_or(0)
}

/// Converts Arrow `Date32` epoch days back to [`SimpleDate`].
#[must_use]
pub fn epoch_days_to_simple_date(days: i32) -> SimpleDate {
    let z = i64::from(days) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y_final = y + i64::from(m <= 2);
    SimpleDate {
        year: i32::try_from(y_final).unwrap_or(1970),
        month: u32::try_from(m).unwrap_or(1),
        day: u32::try_from(d).unwrap_or(1),
    }
}

fn extract_str_expr(expr: &Expr, name: &str) -> DfResult<String> {
    match expr {
        Expr::Literal(ScalarValue::Utf8(Some(s)) | ScalarValue::LargeUtf8(Some(s)) | ScalarValue::Utf8View(Some(s)), _) => {
            Ok(s.clone())
        }
        Expr::Cast(c) => extract_str_expr(&c.expr, name),
        other => Err(DataFusionError::Plan(format!(
            "calendar function argument `{name}` must be a string literal, got `{other}`"
        ))),
    }
}

fn extract_simple_date_expr(expr: &Expr, name: &str) -> DfResult<SimpleDate> {
    match expr {
        Expr::Literal(ScalarValue::Date32(Some(days)), _) => Ok(epoch_days_to_simple_date(*days)),
        Expr::Literal(
            ScalarValue::Utf8(Some(s))
            | ScalarValue::LargeUtf8(Some(s))
            | ScalarValue::Utf8View(Some(s)),
            _,
        ) => SimpleDate::parse(s)
            .map_err(|e| DataFusionError::Plan(format!("invalid `{name}` date `{s}`: {e}"))),
        Expr::Cast(c) => extract_simple_date_expr(&c.expr, name),
        other => Err(DataFusionError::Plan(format!(
            "calendar function argument `{name}` must be a DATE or 'YYYY-MM-DD' literal, got `{other}`"
        ))),
    }
}

fn array_str_at(arr: &dyn Array, row: usize) -> Option<String> {
    if arr.is_null(row) {
        return None;
    }
    if let Some(a) = arr.as_any().downcast_ref::<StringArray>() {
        return Some(a.value(row).to_owned());
    }
    if let Some(a) = arr.as_any().downcast_ref::<StringViewArray>() {
        return Some(a.value(row).to_owned());
    }
    if let Some(a) = arr.as_any().downcast_ref::<arrow_array::LargeStringArray>() {
        return Some(a.value(row).to_owned());
    }
    None
}

fn array_simple_date_at(arr: &dyn Array, row: usize) -> Option<SimpleDate> {
    if arr.is_null(row) {
        return None;
    }
    if let Some(a) = arr.as_any().downcast_ref::<Date32Array>() {
        return Some(epoch_days_to_simple_date(a.value(row)));
    }
    if let Some(s) = array_str_at(arr, row) {
        return SimpleDate::parse(&s).ok();
    }
    None
}

fn array_i32_at(arr: &dyn Array, row: usize) -> Option<i32> {
    if arr.is_null(row) {
        return None;
    }
    if let Some(a) = arr.as_any().downcast_ref::<Int64Array>() {
        return i32::try_from(a.value(row)).ok();
    }
    if let Some(a) = arr.as_any().downcast_ref::<Int32Array>() {
        return Some(a.value(row));
    }
    None
}

const fn session_kind_str(kind: MarketSessionKind) -> &'static str {
    match kind {
        MarketSessionKind::Open => "open",
        MarketSessionKind::HalfDay => "half_day",
        MarketSessionKind::DelayedOpen => "delayed_open",
        MarketSessionKind::Closed => "closed",
    }
}

const fn closure_type_str(ct: ClosureType) -> &'static str {
    match ct {
        ClosureType::Weekend => "weekend",
        ClosureType::ScheduledHoliday => "scheduled_holiday",
        ClosureType::EarlyClose => "early_close",
        ClosureType::NationalMourning => "national_mourning",
        ClosureType::EmergencyClosure => "emergency_closure",
        ClosureType::WeatherDisaster => "weather_disaster",
        ClosureType::MarketHalt => "market_halt",
        ClosureType::ExchangeOutage => "exchange_outage",
        ClosureType::RoyalProclamation => "royal_proclamation",
        ClosureType::FirmHoliday => "firm_holiday",
        ClosureType::Custom => "custom",
    }
}

fn format_provenance(src: &DayStatusSource) -> (&'static str, Option<&str>) {
    match src {
        DayStatusSource::CalculatedRule => ("calculated_rule", None),
        DayStatusSource::GlobalOverride { override_id } => ("global_override", Some(override_id.as_str())),
        DayStatusSource::RegionOverride { override_id } => ("region_override", Some(override_id.as_str())),
    }
}

const fn security_id_kind_str(k: SecurityIdKind) -> &'static str {
    match k {
        SecurityIdKind::Cusip => "cusip",
        SecurityIdKind::Isin => "isin",
        SecurityIdKind::Sedol => "sedol",
        SecurityIdKind::Ticker => "ticker",
        SecurityIdKind::Figi => "figi",
    }
}

const fn security_halt_type_str(t: SecurityHaltType) -> &'static str {
    match t {
        SecurityHaltType::NewsPending => "news_pending",
        SecurityHaltType::RegulatoryLuld => "regulatory_luld",
        SecurityHaltType::CircuitBreaker => "circuit_breaker",
        SecurityHaltType::ExchangeSuspension => "exchange_suspension",
        SecurityHaltType::CorporateAction => "corporate_action",
        SecurityHaltType::Emergency => "emergency",
    }
}

#[cfg(test)]
mod tests {
    use arrow_array::cast::AsArray;
    use arrow_array::types::{Date32Type, Int64Type};

    use super::*;

    #[tokio::test]
    async fn trading_calendar_udtf_supports_venues_inverse_manual_overrides_and_joins() {
        let reg = Arc::new(VersionedCalendarRegistry::default());
        // Add a manual significant-event half-day closure on NYSE 2026-06-10
        reg.add_override(CalendarOverride {
            override_id: "nyse-2026-06-10-halfday".to_owned(),
            scope: CalendarScope::Region {
                calendar_id: "nyse".to_owned(),
            },
            start_date: "2026-06-10".to_owned(),
            end_date: "2026-06-10".to_owned(),
            action: CalendarOverrideAction::HalfDayEarlyClose {
                closure_type: ClosureType::EarlyClose,
                close_time_local: "13:00".to_owned(),
                expected_volume_factor: 0.55,
            },
            rationale: "Special early close for market-wide infrastructure drill".to_owned(),
            authority: "NYSE".to_owned(),
            recorded_by: "platform-eng".to_owned(),
        })
        .unwrap();

        // Add a fine-grained security halt
        reg.add_security_halt(SecurityHalt {
            halt_id: "halt-aapl-2026-06-11".to_owned(),
            security_id_kind: SecurityIdKind::Ticker,
            security_id: "AAPL".to_owned(),
            calendar_id: "nyse".to_owned(),
            start_date: "2026-06-11".to_owned(),
            end_date: "2026-06-11".to_owned(),
            full_day: true,
            halt_start_utc: None,
            halt_end_utc: None,
            halt_type: SecurityHaltType::NewsPending,
            expected_volume_factor: 0.0,
            rationale: "Pending material M&A announcement".to_owned(),
            authority: "NASDAQ/NYSE".to_owned(),
            recorded_by: "platform-eng".to_owned(),
        })
        .unwrap();

        let ctx = SessionContext::new();
        register_calendar_functions(&ctx, Arc::clone(&reg));

        // 1. NYSE trading days over 9/11/2001 week (Sept 10..17, 2001) -> only Sept 10 and Sept 17 open!
        let batches = ctx
            .sql("SELECT calendar_date, session_kind FROM trading_calendar('NYSE', '2001-09-10', '2001-09-17', 'trading')")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
        assert_eq!(rows, 2);

        // 2. Inverse mode ('closures') catches 9/11 emergency closure with audit rationale!
        let closed_batches = ctx
            .sql("SELECT calendar_date, closure_type, override_id FROM trading_calendar('NYSE', '2001-09-10', '2001-09-17', 'closures')")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let closed_rows: usize = closed_batches.iter().map(RecordBatch::num_rows).sum();
        assert_eq!(closed_rows, 4);

        // 3. Manual half-day override appears immediately in 'half_days' mode AND calendar_overrides()!
        let half_batches = ctx
            .sql("SELECT close_time_local, expected_volume_factor, override_id FROM trading_calendar('NYSE', '2026-06-08', '2026-06-12', 'half_days')")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(half_batches[0].num_rows(), 1);
        assert_eq!(half_batches[0].column(0).as_string::<i32>().value(0), "13:00");

        let ov_batches = ctx
            .sql("SELECT override_id FROM calendar_overrides('NYSE') WHERE override_id = 'nyse-2026-06-10-halfday'")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(ov_batches[0].num_rows(), 1);

        // 4. security_halts() UDTF returns AAPL halt
        let halt_batches = ctx
            .sql("SELECT security_id, halt_type FROM security_halts('AAPL', '2026-06-01', '2026-06-30')")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(halt_batches[0].num_rows(), 1);

        // 5. Row-level scalar UDFs: add_trading_days, is_trading_day, trading_days_between
        let scalar_batches = ctx
            .sql(
                "SELECT \
                   add_trading_days('NYSE', DATE '2001-09-10', 1) AS next_after_911, \
                   is_trading_day('NYSE', DATE '2001-09-12') AS was_912_open, \
                   trading_days_between('NYSE', DATE '2001-09-10', DATE '2001-09-17') AS td_count",
            )
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let next_d = scalar_batches[0].column(0).as_primitive::<Date32Type>().value(0);
        assert_eq!(epoch_days_to_simple_date(next_d).to_string(), "2001-09-17");
        assert!(!scalar_batches[0].column(1).as_boolean().value(0));
        assert_eq!(scalar_batches[0].column(2).as_primitive::<Int64Type>().value(0), 1);
    }
}
