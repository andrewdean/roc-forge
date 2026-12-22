//! Coordinate-addressed evaluation engine for [`TableGenSpec`] and [`ValueGen`].
//!
//! Pre-compiles regex patterns, Vose alias tables, and calendar date ranges once per table
//! blueprint, then evaluates arbitrary row ranges `[start_row..end_row)` deterministically with
//! projection pruning, dependency closure, O(1)-memory FK synthesis, and Tier 2 Roc hooks.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use regex::Regex;
use roc_forge_sql::{CalendarExpr, CalendarRegistry, SimpleDate};

use crate::corpora::{CorpusEntry, get_builtin_corpus};
use crate::ir::{
    DerivedOp, FaultConfig, GenError, GuardSpec, SynthArrowType, SynthValue, TableGenSpec,
    ValueGen, format_epoch_days, simple_date_to_epoch_days,
};
use crate::pattern::{
    PatternProgram, generate_cusip, generate_isin, generate_lei, generate_luhn, generate_sedol,
    validate_us_zip,
};
use crate::prng::{
    CellRng, VoseAliasTable, attempt_seed, combine_seed, named_seed, row_seed, table_seed,
};

/// Tier 2 hook allowing `roc-forge-eval` / `roc-forge-datafusion` to execute pure Roc
/// generator functions, check-digit calculators, and validation guards.
pub trait CustomRocHook {
    /// Calls a custom Roc value generator `fn_name(seed: I64, row_id: I64) -> SynthValue`.
    fn call_generator(
        &mut self,
        fn_name: &str,
        seed: i64,
        row_id: i64,
        expected_type: SynthArrowType,
    ) -> Result<SynthValue, GenError>;

    /// Calls a custom Roc check-digit function `fn_name(base: Str) -> Str`.
    fn call_check_digit(&mut self, fn_name: &str, base: &str) -> Result<String, GenError>;

    /// Calls a custom Roc validation guard predicate `fn_name(value) -> Bool`.
    fn call_guard(&mut self, fn_name: &str, value: &SynthValue) -> Result<bool, GenError>;
}

/// No-op hook used when a generator runs purely on Tier 1 native Arrow IR.
#[derive(Debug, Default)]
pub struct NoopRocHook;

impl CustomRocHook for NoopRocHook {
    fn call_generator(
        &mut self,
        fn_name: &str,
        _seed: i64,
        _row_id: i64,
        _expected_type: SynthArrowType,
    ) -> Result<SynthValue, GenError> {
        Err(GenError::CustomRocFailed {
            fn_name: fn_name.to_owned(),
            reason: "no Roc runtime attached for Tier 2 custom generator".to_owned(),
        })
    }

    fn call_check_digit(&mut self, fn_name: &str, _base: &str) -> Result<String, GenError> {
        Err(GenError::CustomRocFailed {
            fn_name: fn_name.to_owned(),
            reason: "no Roc runtime attached for Tier 2 custom check digit".to_owned(),
        })
    }

    fn call_guard(&mut self, fn_name: &str, _value: &SynthValue) -> Result<bool, GenError> {
        Err(GenError::CustomRocFailed {
            fn_name: fn_name.to_owned(),
            reason: "no Roc runtime attached for Tier 2 custom guard".to_owned(),
        })
    }
}

/// Cached holiday entry derived from [`CalendarRegistry`].
#[derive(Debug, Clone)]
pub struct CachedHoliday {
    pub date_days: i32,
    pub name: String,
    pub closure_type: String,
    pub is_half_day: bool,
}

/// Runtime context shared across all rows of a scan partition.
pub struct EvalContext<'a> {
    pub master_seed: u64,
    pub calendars: &'a CalendarRegistry,
    pub fk_tables: &'a BTreeMap<String, TableGenSpec>,
    pub faults: &'a FaultConfig,
    /// Pre-compiled regex cache keyed by pattern string.
    regex_cache: BTreeMap<String, Regex>,
    /// Pre-compiled constructive pattern cache.
    pattern_cache: BTreeMap<String, PatternProgram>,
    /// Pre-computed Vose Alias tables for inline `WeightedCat` specs.
    alias_cache: BTreeMap<String, VoseAliasTable>,
    /// Pre-computed trading day lists keyed by `"venue|start|end"`.
    trading_days_cache: BTreeMap<String, Vec<i32>>,
    /// Pre-computed holiday lists keyed by `"venue|start|end"`.
    holidays_cache: BTreeMap<String, Vec<CachedHoliday>>,
}

impl<'a> EvalContext<'a> {
    /// Creates a new evaluation context with empty caches (lazily populated once per scan).
    #[must_use]
    pub fn new(
        master_seed: u64,
        calendars: &'a CalendarRegistry,
        fk_tables: &'a BTreeMap<String, TableGenSpec>,
        faults: &'a FaultConfig,
    ) -> Self {
        Self {
            master_seed,
            calendars,
            fk_tables,
            faults,
            regex_cache: BTreeMap::new(),
            pattern_cache: BTreeMap::new(),
            alias_cache: BTreeMap::new(),
            trading_days_cache: BTreeMap::new(),
            holidays_cache: BTreeMap::new(),
        }
    }

    fn compiled_pattern(&mut self, pat: &str) -> Result<&PatternProgram, GenError> {
        if !self.pattern_cache.contains_key(pat) {
            let compiled = PatternProgram::compile(pat).map_err(GenError::InvalidSpec)?;
            self.pattern_cache.insert(pat.to_owned(), compiled);
        }
        Ok(&self.pattern_cache[pat])
    }

    fn compiled_regex(&mut self, pat: &str) -> Result<&Regex, GenError> {
        if !self.regex_cache.contains_key(pat) {
            let compiled = Regex::new(pat)
                .map_err(|e| GenError::InvalidSpec(format!("invalid regex `{pat}`: {e}")))?;
            self.regex_cache.insert(pat.to_owned(), compiled);
        }
        Ok(&self.regex_cache[pat])
    }

    fn cached_alias(&mut self, key: &str, items: &[(String, f64)]) -> &VoseAliasTable {
        if !self.alias_cache.contains_key(key) {
            let weights: Vec<f64> = items.iter().map(|(_, w)| *w).collect();
            self.alias_cache
                .insert(key.to_owned(), VoseAliasTable::from_weights(&weights));
        }
        &self.alias_cache[key]
    }

    fn cached_trading_days(
        &mut self,
        venue: &str,
        start: &str,
        end: &str,
    ) -> Result<&[i32], GenError> {
        let key = format!("{venue}|{start}|{end}");
        if !self.trading_days_cache.contains_key(&key) {
            let expr = CalendarExpr::parse(venue)
                .map_err(|e| GenError::InvalidSpec(format!("invalid calendar `{venue}`: {e}")))?;
            let s = SimpleDate::parse(start)
                .map_err(|e| GenError::InvalidSpec(format!("invalid start_date `{start}`: {e}")))?;
            let e = SimpleDate::parse(end)
                .map_err(|e| GenError::InvalidSpec(format!("invalid end_date `{end}`: {e}")))?;
            let s_days = simple_date_to_epoch_days(s);
            let e_days = simple_date_to_epoch_days(e);
            let mut days = Vec::new();
            for d_num in s_days..=e_days.min(s_days.saturating_add(36_600)) {
                let ymd = format_epoch_days(d_num);
                if self
                    .calendars
                    .is_trading_day(&expr, &ymd)
                    .map_err(|err| GenError::InvalidSpec(err.to_string()))?
                {
                    days.push(d_num);
                }
            }
            self.trading_days_cache.insert(key.clone(), days);
        }
        Ok(&self.trading_days_cache[&key])
    }

    fn cached_holidays(
        &mut self,
        venue: &str,
        start: &str,
        end: &str,
    ) -> Result<&[CachedHoliday], GenError> {
        let key = format!("{venue}|{start}|{end}");
        if !self.holidays_cache.contains_key(&key) {
            let expr = CalendarExpr::parse(venue)
                .map_err(|e| GenError::InvalidSpec(format!("invalid calendar `{venue}`: {e}")))?;
            let s = SimpleDate::parse(start)
                .map_err(|e| GenError::InvalidSpec(format!("invalid start_date `{start}`: {e}")))?;
            let e = SimpleDate::parse(end)
                .map_err(|e| GenError::InvalidSpec(format!("invalid end_date `{end}`: {e}")))?;
            let s_days = simple_date_to_epoch_days(s);
            let e_days = simple_date_to_epoch_days(e);
            let mut holidays = Vec::new();
            for d_num in s_days..=e_days.min(s_days.saturating_add(36_600)) {
                let ymd = format_epoch_days(d_num);
                let dt = SimpleDate::parse(&ymd)
                    .map_err(|err| GenError::InvalidSpec(err.to_string()))?;
                if dt.is_weekend() {
                    continue;
                }
                let status = self
                    .calendars
                    .evaluate_date(&expr, &ymd)
                    .map_err(|err| GenError::InvalidSpec(err.to_string()))?;
                if !status.is_trading_day || status.is_half_day {
                    let first_reg = status.per_region.values().next();
                    let name = first_reg
                        .and_then(|r| r.rationale.clone())
                        .unwrap_or_else(|| "Market Holiday".to_owned());
                    let closure_type = first_reg
                        .and_then(|r| r.closure_type)
                        .map_or_else(|| "scheduled_holiday".to_owned(), |ct| format!("{ct:?}"));
                    holidays.push(CachedHoliday {
                        date_days: d_num,
                        name,
                        closure_type,
                        is_half_day: status.is_half_day,
                    });
                }
            }
            self.holidays_cache.insert(key.clone(), holidays);
        }
        Ok(&self.holidays_cache[&key])
    }
}

/// Evaluates one complete row (only the dependency-closed `eval_order` columns) at `row_index`.
pub fn evaluate_row(
    spec: &TableGenSpec,
    eval_order: &[usize],
    row_index: u64,
    ctx: &mut EvalContext<'_>,
    roc_hook: &mut dyn CustomRocHook,
) -> Result<Vec<Option<SynthValue>>, GenError> {
    let tbl_seed = table_seed(ctx.master_seed, &spec.name, spec.spec_version);
    let r_seed = row_seed(tbl_seed, row_index);

    let mut row_vals: Vec<Option<SynthValue>> = vec![None; spec.columns.len()];
    let mut name_map: BTreeMap<&str, SynthValue> = BTreeMap::new();
    let mut group_cache: BTreeMap<String, CorpusEntry> = BTreeMap::new();

    for &col_idx in eval_order {
        let col = &spec.columns[col_idx];
        let c_seed = named_seed(r_seed, &col.name);
        let mut val = evaluate_value_gen(
            &col.name,
            &col.generator,
            r_seed,
            c_seed,
            row_index,
            &name_map,
            &mut group_cache,
            ctx,
            roc_hook,
            0,
        )?;
        val = apply_fault_overlay(&col.name, val, c_seed, ctx.faults);
        name_map.insert(col.name.as_str(), val.clone());
        row_vals[col_idx] = Some(val);
    }

    Ok(row_vals)
}

/// Evaluates a standalone [`ValueGen`] (used by `synth_values(type_name, rows, seed)` & `Gen.sample_one`).
pub fn sample_standalone_value(
    type_name: &str,
    gen_spec: &ValueGen,
    master_seed: u64,
    row_index: u64,
    ctx: &mut EvalContext<'_>,
    roc_hook: &mut dyn CustomRocHook,
) -> Result<SynthValue, GenError> {
    let t_seed = table_seed(master_seed, type_name, 1);
    let r_seed = row_seed(t_seed, row_index);
    let c_seed = named_seed(r_seed, "value");
    let empty_row = BTreeMap::new();
    let mut group_cache = BTreeMap::new();
    evaluate_value_gen(
        type_name,
        gen_spec,
        r_seed,
        c_seed,
        row_index,
        &empty_row,
        &mut group_cache,
        ctx,
        roc_hook,
        0,
    )
}

#[allow(clippy::too_many_arguments)]
fn evaluate_value_gen(
    col_name: &str,
    gen_spec: &ValueGen,
    r_seed: u64,
    c_seed: u64,
    row_index: u64,
    row_values: &BTreeMap<&str, SynthValue>,
    group_cache: &mut BTreeMap<String, CorpusEntry>,
    ctx: &mut EvalContext<'_>,
    roc_hook: &mut dyn CustomRocHook,
    attempt: u32,
) -> Result<SynthValue, GenError> {
    let eff_seed = attempt_seed(c_seed, attempt);
    let mut rng = CellRng::from_seed(eff_seed);

    match gen_spec {
        ValueGen::Constant { value, .. } => Ok(value.clone()),
        ValueGen::SeqId {
            prefix,
            width,
            start,
        } => {
            let n = start.saturating_add(row_index);
            Ok(SynthValue::Str(format!("{prefix}{n:0width$}")))
        }
        ValueGen::SeqInt { start, step } => {
            let offset = i64::try_from(row_index).unwrap_or(i64::MAX);
            Ok(SynthValue::Int64(
                start.saturating_add(offset.saturating_mul(*step)),
            ))
        }
        ValueGen::IntRange { min, max } => Ok(SynthValue::Int64(rng.next_i64_inclusive(*min, *max))),
        ValueGen::FloatRange { min, max, decimals } => {
            let v = round_opt(rng.next_f64_range(*min, *max), *decimals);
            Ok(SynthValue::Float64(v))
        }
        ValueGen::Normal {
            mean,
            stddev,
            decimals,
        } => {
            let v = round_opt(rng.next_normal(*mean, *stddev), *decimals);
            Ok(SynthValue::Float64(v))
        }
        ValueGen::LogNormal {
            mu,
            sigma,
            decimals,
        } => {
            let v = round_opt(rng.next_lognormal(*mu, *sigma), *decimals);
            Ok(SynthValue::Float64(v))
        }
        ValueGen::GbmPrice {
            start_price,
            annual_drift,
            annual_vol,
            dt_days,
            decimals,
        } => {
            // Coordinate-addressed deterministic GBM path:
            // W(t) is summed via hierarchical dyadic/chunked Gaussian increments keyed by (col_name, step)
            // capped cleanly at 2520 trading days (~10y) per cycle for O(1) bounded evaluation.
            let dt = (dt_days.max(0.01)) / 252.0;
            let step_count = (row_index % 2520) + 1;
            let path_key = combine_seed(ctx.master_seed, crate::prng::fnv1a_64(col_name.as_bytes()));
            // Coarse-block (32-step) + fine-step sum for fast O(steps/32 + 32) exact Brownian increments!
            let coarse_blocks = step_count / 32;
            let fine_steps = step_count % 32;
            let sqrt_block_dt = (32.0 * dt).sqrt();
            let sqrt_dt = dt.sqrt();
            let mut w_t = 0.0_f64;
            for blk in 0..coarse_blocks {
                let mut b_rng = CellRng::from_seed(combine_seed(path_key, blk.wrapping_add(0xB10C_0000)));
                w_t += b_rng.next_normal(0.0, 1.0) * sqrt_block_dt;
            }
            for s in 0..fine_steps {
                let step_id = coarse_blocks * 32 + s;
                let mut s_rng = CellRng::from_seed(combine_seed(path_key, step_id.wrapping_add(0xF1AE_0000)));
                w_t += s_rng.next_normal(0.0, 1.0) * sqrt_dt;
            }
            #[allow(clippy::cast_precision_loss)]
            let t = (step_count as f64) * dt;
            let exponent = (annual_drift - 0.5 * annual_vol * annual_vol) * t + annual_vol * w_t;
            let price = (start_price.max(0.01) * exponent.exp()).max(0.01);
            Ok(SynthValue::Float64(round_opt(price, *decimals)))
        }
        ValueGen::YieldCurve {
            tenor_col,
            short_rate,
            long_rate,
            curvature,
            spread_bps_vol,
            decimals,
        } => {
            let tenor_years = tenor_col
                .as_deref()
                .and_then(|c| row_values.get(c))
                .and_then(|v| parse_tenor_years(&v.to_display_string()))
                .unwrap_or_else(|| {
                    const DEFAULT_TENORS: &[f64] = &[0.25, 0.5, 1.0, 2.0, 5.0, 7.0, 10.0, 20.0, 30.0];
                    DEFAULT_TENORS[rng.next_usize(DEFAULT_TENORS.len())]
                });
            // Nelson-Siegel parametric yield curve: y(tau) = b0 + b1 * ((1-e^-x)/x) + b2 * ((1-e^-x)/x - e^-x)
            let lambda = 0.65_f64;
            let x = (lambda * tenor_years).max(1e-4);
            let factor1 = (1.0 - (-x).exp()) / x;
            let factor2 = factor1 - (-x).exp();
            let b0 = *long_rate;
            let b1 = short_rate - long_rate;
            let b2 = *curvature;
            let base_yield = b0 + b1 * factor1 + b2 * factor2;
            let noise_pct = if *spread_bps_vol > 0.0 {
                rng.next_normal(0.0, *spread_bps_vol) / 100.0
            } else {
                0.0
            };
            let y = (base_yield + noise_pct).max(0.0);
            Ok(SynthValue::Float64(round_opt(y, *decimals)))
        }
        ValueGen::Bool { true_prob } => Ok(SynthValue::Bool(rng.next_bool_prob(*true_prob))),
        ValueGen::UuidV4 => Ok(SynthValue::Str(rng.next_uuid_v4())),
        ValueGen::TimestampMs {
            base_ms,
            step_ms,
            jitter_ms,
        } => {
            let step = i64::try_from(row_index)
                .unwrap_or(0)
                .saturating_mul(*step_ms);
            let jitter = if *jitter_ms > 0 {
                rng.next_i64_inclusive(-*jitter_ms, *jitter_ms)
            } else {
                0
            };
            Ok(SynthValue::TimestampMs(
                base_ms.saturating_add(step).saturating_add(jitter),
            ))
        }
        ValueGen::DateRange {
            start_date,
            end_date,
        } => {
            let s = simple_date_to_epoch_days(
                SimpleDate::parse(start_date)
                    .map_err(|e| GenError::InvalidSpec(format!("invalid start_date: {e}")))?,
            );
            let e = simple_date_to_epoch_days(
                SimpleDate::parse(end_date)
                    .map_err(|e| GenError::InvalidSpec(format!("invalid end_date: {e}")))?,
            );
            let chosen = rng.next_i64_inclusive(i64::from(s), i64::from(e));
            Ok(SynthValue::Date32(i32::try_from(chosen).unwrap_or(s)))
        }
        ValueGen::TradingDay {
            venue,
            start_date,
            end_date,
        } => {
            let days = ctx.cached_trading_days(venue, start_date, end_date)?;
            if days.is_empty() {
                return Err(GenError::InvalidSpec(format!(
                    "no trading days for `{venue}` between {start_date} and {end_date}"
                )));
            }
            let idx = rng.next_usize(days.len());
            Ok(SynthValue::Date32(days[idx]))
        }
        ValueGen::CalendarHoliday {
            venue,
            start_date,
            end_date,
            field,
        } => {
            let holidays = ctx.cached_holidays(venue, start_date, end_date)?;
            if holidays.is_empty() {
                return Err(GenError::InvalidSpec(format!(
                    "no holidays for `{venue}` between {start_date} and {end_date}"
                )));
            }
            // Share a deterministic holiday selection across sibling columns referencing same range
            let grp_seed = attempt_seed(named_seed(r_seed, &format!("cal_hol:{venue}:{start_date}:{end_date}")), attempt);
            let mut h_rng = CellRng::from_seed(grp_seed);
            let chosen = &holidays[h_rng.next_usize(holidays.len())];
            Ok(match field.as_str() {
                "date" => SynthValue::Date32(chosen.date_days),
                "closure_type" => SynthValue::Str(chosen.closure_type.clone()),
                "is_half_day" => SynthValue::Bool(chosen.is_half_day),
                _ => SynthValue::Str(chosen.name.clone()),
            })
        }
        ValueGen::AddTradingDays {
            venue,
            date_col,
            offset_days,
        } => {
            let base_days = match row_values.get(date_col.as_str()) {
                Some(SynthValue::Date32(d)) => *d,
                _ => {
                    return Err(GenError::UnknownReferencedColumn {
                        column: col_name.to_owned(),
                        referenced: date_col.clone(),
                    });
                }
            };
            let expr = CalendarExpr::parse(venue)
                .map_err(|e| GenError::InvalidSpec(format!("invalid calendar `{venue}`: {e}")))?;
            let base_ymd = format_epoch_days(base_days);
            let shifted_ymd = ctx
                .calendars
                .add_trading_days(&expr, &base_ymd, *offset_days)
                .map_err(|e| GenError::InvalidSpec(e.to_string()))?;
            let shifted_dt = SimpleDate::parse(&shifted_ymd)
                .map_err(|e| GenError::InvalidSpec(e.to_string()))?;
            Ok(SynthValue::Date32(simple_date_to_epoch_days(shifted_dt)))
        }
        ValueGen::OneOf { values } => {
            let idx = rng.next_usize(values.len());
            Ok(SynthValue::Str(values[idx].clone()))
        }
        ValueGen::WeightedCat { items } => {
            let cache_key = format!("wcat:{col_name}:{}", items.len());
            let alias = ctx.cached_alias(&cache_key, items);
            let idx = alias.sample(&mut rng);
            Ok(SynthValue::Str(items[idx].0.clone()))
        }
        ValueGen::CorpusField {
            corpus,
            field,
            weighted,
            group,
            filter_col,
            filter_field,
        } => {
            let Some(static_corpus) = get_builtin_corpus(corpus) else {
                return Err(GenError::UnknownCorpus {
                    corpus: corpus.clone(),
                });
            };
            let chosen_entry = if let Some(grp_name) = group {
                let cache_key = format!("{corpus}::{grp_name}::{attempt}");
                if !group_cache.contains_key(&cache_key) {
                    let g_seed = attempt_seed(named_seed(r_seed, &format!("grp:{grp_name}")), attempt);
                    let mut g_rng = CellRng::from_seed(g_seed);
                    let sampled = sample_corpus_entry(
                        static_corpus,
                        &mut g_rng,
                        *weighted,
                        filter_col.as_deref(),
                        filter_field.as_deref(),
                        row_values,
                    )
                    .ok_or_else(|| GenError::UnknownCorpus {
                        corpus: corpus.clone(),
                    })?;
                    group_cache.insert(cache_key.clone(), sampled.clone());
                }
                &group_cache[&cache_key]
            } else {
                sample_corpus_entry(
                    static_corpus,
                    &mut rng,
                    *weighted,
                    filter_col.as_deref(),
                    filter_field.as_deref(),
                    row_values,
                )
                .ok_or_else(|| GenError::UnknownCorpus {
                    corpus: corpus.clone(),
                })?
            };

            let val_str = match field {
                Some(f) => chosen_entry
                    .fields
                    .get(f.as_str())
                    .map_or_else(|| static_corpus.primary_value(chosen_entry), String::as_str),
                None => static_corpus.primary_value(chosen_entry),
            };
            Ok(SynthValue::Str(val_str.to_owned()))
        }
        ValueGen::Pattern { pattern } => {
            let prog = ctx.compiled_pattern(pattern)?;
            Ok(SynthValue::Str(prog.generate(&mut rng)))
        }
        ValueGen::WithCheckDigit { base, alg } => {
            let base_val = evaluate_value_gen(
                col_name,
                base,
                r_seed,
                c_seed,
                row_index,
                row_values,
                group_cache,
                ctx,
                roc_hook,
                attempt,
            )?;
            let base_s = base_val.to_display_string();
            let with_cd = alg.append_check_digit(&base_s).map_err(GenError::InvalidSpec)?;
            Ok(SynthValue::Str(with_cd))
        }
        ValueGen::WithRocCheckDigit { base, fn_name } => {
            let base_val = evaluate_value_gen(
                col_name,
                base,
                r_seed,
                c_seed,
                row_index,
                row_values,
                group_cache,
                ctx,
                roc_hook,
                attempt,
            )?;
            let base_s = base_val.to_display_string();
            let suffix = roc_hook.call_check_digit(fn_name, &base_s)?;
            Ok(SynthValue::Str(format!("{base_s}{suffix}")))
        }
        ValueGen::UsZip { state_col, plus4 } => {
            let zip5 = if let Some(sc) = state_col
                && let Some(state_val) = row_values.get(sc.as_str())
                && let Some(states) = get_builtin_corpus("us_states")
                && let Some(st_entry) = states.find_by("code", &state_val.to_display_string())
                && let (Some(zmin), Some(zmax)) = (
                    st_entry.fields.get("zip_min").and_then(|s| s.parse::<i64>().ok()),
                    st_entry.fields.get("zip_max").and_then(|s| s.parse::<i64>().ok()),
                ) {
                let n = rng.next_i64_inclusive(zmin, zmax);
                format!("{n:05}")
            } else {
                let n = rng.next_i64_inclusive(1001, 99950);
                format!("{n:05}")
            };
            if *plus4 {
                let ext = rng.next_i64_inclusive(1, 9999);
                Ok(SynthValue::Str(format!("{zip5}-{ext:04}")))
            } else {
                Ok(SynthValue::Str(zip5))
            }
        }
        ValueGen::Cusip { issuer_col } => {
            let prefix = issuer_col
                .as_deref()
                .and_then(|c| row_values.get(c))
                .map(SynthValue::to_display_string);
            Ok(SynthValue::Str(generate_cusip(&mut rng, prefix.as_deref())))
        }
        ValueGen::Isin {
            country_col,
            cusip_col,
        } => {
            let cc = country_col
                .as_deref()
                .and_then(|c| row_values.get(c))
                .map(SynthValue::to_display_string)
                .unwrap_or_else(|| "US".to_owned());
            let cusip = cusip_col
                .as_deref()
                .and_then(|c| row_values.get(c))
                .map(SynthValue::to_display_string);
            Ok(SynthValue::Str(generate_isin(
                &mut rng,
                &cc,
                cusip.as_deref(),
            )))
        }
        ValueGen::Sedol => Ok(SynthValue::Str(generate_sedol(&mut rng))),
        ValueGen::Lei => Ok(SynthValue::Str(generate_lei(&mut rng))),
        ValueGen::Luhn { prefix, total_len } => {
            Ok(SynthValue::Str(generate_luhn(&mut rng, prefix, *total_len)))
        }
        ValueGen::Template { template } => {
            Ok(SynthValue::Str(render_template(template, row_index, row_values)))
        }
        ValueGen::Switch {
            source_col,
            cases,
            default_gen,
        } => {
            let key = row_values
                .get(source_col.as_str())
                .map(SynthValue::to_display_string)
                .unwrap_or_default();
            let chosen = cases
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&key))
                .map_or(default_gen.as_ref(), |(_, g)| g);
            evaluate_value_gen(
                col_name,
                chosen,
                r_seed,
                c_seed,
                row_index,
                row_values,
                group_cache,
                ctx,
                roc_hook,
                attempt,
            )
        }
        ValueGen::Derived {
            op,
            col_a,
            col_b,
            const_b,
            decimals,
        } => {
            let va = row_values.get(col_a.as_str()).ok_or_else(|| {
                GenError::UnknownReferencedColumn {
                    column: col_name.to_owned(),
                    referenced: col_a.clone(),
                }
            })?;
            if *op == DerivedOp::Concat {
                let sb = col_b
                    .as_deref()
                    .and_then(|b| row_values.get(b))
                    .map(SynthValue::to_display_string)
                    .unwrap_or_default();
                return Ok(SynthValue::Str(format!("{}{sb}", va.to_display_string())));
            }
            if va.is_null() {
                return Ok(SynthValue::Null);
            }
            let a = va.as_f64().unwrap_or(0.0);
            let b = if let Some(cb) = col_b {
                match row_values.get(cb.as_str()) {
                    Some(v) if v.is_null() => return Ok(SynthValue::Null),
                    Some(v) => v.as_f64().unwrap_or(0.0),
                    None => {
                        return Err(GenError::UnknownReferencedColumn {
                            column: col_name.to_owned(),
                            referenced: cb.clone(),
                        });
                    }
                }
            } else {
                const_b.unwrap_or(0.0)
            };
            let raw = match op {
                DerivedOp::Mul => a * b,
                DerivedOp::Add => a + b,
                DerivedOp::Sub => a - b,
                DerivedOp::Div => {
                    if b.abs() < f64::EPSILON {
                        0.0
                    } else {
                        a / b
                    }
                }
                DerivedOp::Bps => a * (b / 10_000.0),
                DerivedOp::Concat => unreachable!(),
            };
            Ok(SynthValue::Float64(round_opt(raw, *decimals)))
        }
        ValueGen::ForeignKey {
            parent_table,
            parent_col,
            zipf_alpha,
        } => {
            // O(1)-memory referential integrity: sample parent_row_id and synthesize parent PK!
            let parent_spec = ctx.fk_tables.get(parent_table).cloned().ok_or_else(|| {
                GenError::UnknownForeignKeyTarget {
                    table: parent_table.clone(),
                    column: parent_col.clone(),
                }
            })?;
            let parent_rows = parent_spec.default_rows.max(1);
            let parent_row_id = match zipf_alpha {
                Some(alpha) => rng.next_zipf_index(parent_rows, *alpha),
                None => rng.next_u64_bound(parent_rows),
            };
            let Some(p_col_idx) = parent_spec
                .columns
                .iter()
                .position(|c| c.name == *parent_col)
            else {
                return Err(GenError::UnknownForeignKeyTarget {
                    table: parent_table.clone(),
                    column: parent_col.clone(),
                });
            };
            let order = parent_spec.projected_evaluation_order(&[p_col_idx])?;
            let parent_vals = evaluate_row(&parent_spec, &order, parent_row_id, ctx, roc_hook)?;
            Ok(parent_vals[p_col_idx].clone().unwrap_or(SynthValue::Null))
        }
        ValueGen::Nullable { null_prob, inner } => {
            // Dedicated null coin flip forked from eff_seed so inner values stay uncorrelated
            let mut null_rng = CellRng::from_seed(combine_seed(eff_seed, 0x4E55_4C4C));
            if null_rng.next_bool_prob(*null_prob) {
                Ok(SynthValue::Null)
            } else {
                evaluate_value_gen(
                    col_name,
                    inner,
                    r_seed,
                    c_seed,
                    row_index,
                    row_values,
                    group_cache,
                    ctx,
                    roc_hook,
                    attempt,
                )
            }
        }
        ValueGen::Guarded {
            inner,
            guard,
            max_attempts,
        } => {
            let limit = (*max_attempts).max(1);
            for try_idx in 0..limit {
                let candidate = evaluate_value_gen(
                    col_name,
                    inner,
                    r_seed,
                    c_seed,
                    row_index,
                    row_values,
                    group_cache,
                    ctx,
                    roc_hook,
                    attempt.saturating_add(try_idx),
                )?;
                if evaluate_guard(guard, &candidate, ctx, roc_hook)? {
                    return Ok(candidate);
                }
            }
            Err(GenError::GuardExhausted {
                column: col_name.to_owned(),
                row_index,
                attempts: limit,
            })
        }
        ValueGen::CustomRocFn {
            fn_name,
            arrow_type,
        } => {
            let seed_i64 = i64::from_ne_bytes(eff_seed.to_ne_bytes());
            let row_i64 = i64::try_from(row_index).unwrap_or(i64::MAX);
            roc_hook.call_generator(fn_name, seed_i64, row_i64, *arrow_type)
        }
    }
}

fn evaluate_guard(
    guard: &GuardSpec,
    val: &SynthValue,
    ctx: &mut EvalContext<'_>,
    roc_hook: &mut dyn CustomRocHook,
) -> Result<bool, GenError> {
    match guard {
        GuardSpec::Regex { pattern } => {
            let re = ctx.compiled_regex(pattern)?;
            Ok(re.is_match(&val.to_display_string()))
        }
        GuardSpec::NotIn { disallowed } => {
            let s = val.to_display_string();
            Ok(!disallowed.iter().any(|d| d == &s))
        }
        GuardSpec::Range { min, max } => Ok(val.as_f64().is_some_and(|v| v >= *min && v <= *max)),
        GuardSpec::CheckDigit { alg } => Ok(alg.validate(&val.to_display_string())),
        GuardSpec::UsZipValid => Ok(validate_us_zip(&val.to_display_string())),
        GuardSpec::IsTradingDay { venue } => {
            let SynthValue::Date32(days) = val else {
                return Ok(false);
            };
            let expr = CalendarExpr::parse(venue)
                .map_err(|e| GenError::InvalidSpec(format!("invalid calendar `{venue}`: {e}")))?;
            let ymd = format_epoch_days(*days);
            ctx.calendars
                .is_trading_day(&expr, &ymd)
                .map_err(|e| GenError::InvalidSpec(e.to_string()))
        }
        GuardSpec::Prefix { prefixes, negate } => {
            let s = val.to_display_string();
            let matched = prefixes.iter().any(|p| s.starts_with(p.as_str()));
            Ok(if *negate { !matched } else { matched })
        }
        GuardSpec::All { guards } => {
            for g in guards {
                if !evaluate_guard(g, val, ctx, roc_hook)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        GuardSpec::Any { guards } => {
            for g in guards {
                if evaluate_guard(g, val, ctx, roc_hook)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        GuardSpec::RocFn { fn_name } => roc_hook.call_guard(fn_name, val),
    }
}

fn sample_corpus_entry<'a>(
    corpus: &'a crate::corpora::StaticCorpus,
    rng: &mut CellRng,
    weighted: bool,
    filter_col: Option<&str>,
    filter_field: Option<&str>,
    row_values: &BTreeMap<&str, SynthValue>,
) -> Option<&'a CorpusEntry> {
    if let (Some(fc), Some(ff)) = (filter_col, filter_field)
        && let Some(filter_val) = row_values.get(fc)
    {
        return corpus.sample_filtered(rng, ff, &filter_val.to_display_string(), weighted);
    }
    corpus.sample(rng, weighted)
}

fn render_template(
    template: &str,
    row_index: u64,
    row_values: &BTreeMap<&str, SynthValue>,
) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(end_rel) = template[i + 1..].find('}')
        {
            let token = &template[i + 1..i + 1 + end_rel];
            let (col_raw, transform) = token
                .split_once(':')
                .map_or((token.trim(), ""), |(c, t)| (c.trim(), t.trim()));
            let raw_val = if col_raw == "row_id" {
                (row_index + 1).to_string()
            } else {
                row_values
                    .get(col_raw)
                    .map(SynthValue::to_display_string)
                    .unwrap_or_default()
            };
            match transform {
                "lower" => out.push_str(&raw_val.to_ascii_lowercase()),
                "upper" => out.push_str(&raw_val.to_ascii_uppercase()),
                "slug" => {
                    for ch in raw_val.chars() {
                        if ch.is_ascii_alphanumeric() {
                            out.push(ch.to_ascii_lowercase());
                        }
                    }
                }
                _ => out.push_str(&raw_val),
            }
            i = i + 2 + end_rel;
            continue;
        }
        if let Some(ch) = template[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn apply_fault_overlay(
    col_name: &str,
    val: SynthValue,
    c_seed: u64,
    faults: &FaultConfig,
) -> SynthValue {
    let mut rng = CellRng::from_seed(combine_seed(c_seed, 0x4641_554C));
    if let Some(&pct) = faults.null_pct.get(col_name)
        && rng.next_bool_prob(pct / 100.0)
    {
        return SynthValue::Null;
    }
    if let Some(&pct) = faults.corrupt_pct.get(col_name)
        && rng.next_bool_prob(pct / 100.0)
        && let SynthValue::Str(mut s) = val
    {
        // Flip the final character to intentionally break check digits / patterns for DQ testing
        if let Some(last) = s.pop() {
            let flipped = if last == '9' { '0' } else { '9' };
            s.push(flipped);
        } else {
            s.push_str("INVALID");
        }
        return SynthValue::Str(s);
    }
    if let Some(&pct) = faults.outlier_pct.get(col_name)
        && rng.next_bool_prob(pct / 100.0)
    {
        return match val {
            SynthValue::Float64(v) => SynthValue::Float64(v * 10.0),
            SynthValue::Int64(v) => SynthValue::Int64(v.saturating_mul(10)),
            other => other,
        };
    }
    val
}

fn parse_tenor_years(raw: &str) -> Option<f64> {
    let up = raw.trim().to_ascii_uppercase();
    if let Some(m) = up.strip_suffix('M') {
        return m.trim().parse::<f64>().ok().map(|v| (v / 12.0).max(0.05));
    }
    if let Some(y) = up.strip_suffix('Y') {
        return y.trim().parse::<f64>().ok().map(|v| v.max(0.05));
    }
    if let Some(w) = up.strip_suffix('W') {
        return w.trim().parse::<f64>().ok().map(|v| (v / 52.0).max(0.01));
    }
    up.parse::<f64>().ok().map(|v| v.max(0.05))
}

fn round_opt(v: f64, decimals: Option<u32>) -> f64 {
    match decimals {
        Some(d) => {
            let scale = 10f64.powi(i32::try_from(d.min(10)).unwrap_or(2));
            (v * scale).round() / scale
        }
        None => v,
    }
}
