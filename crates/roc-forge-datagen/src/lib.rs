//! `roc-forge-datagen`: Pure-Rust, `#![forbid(unsafe_code)]`, `wasm32`-clean deterministic
//! synthetic test data generator engine for Roc 0.1.0 & Apache DataFusion 56.
//!
//! Features:
//! - Coordinate-addressed **SplitMix64 + Philox4x32-10** counter-based PRNG (identical results
//!   across parallel partitions, projection pruning, `LIMIT`/`OFFSET`, and schema additions)
//! - Curated zero-PII **Asset Management & US Reference Corpora** (`us_states`, `us_cities`,
//!   `male_first_names`, `female_first_names`, `surnames`, `iso_countries`, `iso_currencies`,
//!   `iso_mics`, `iso_cfi_codes`, `iso_languages`, `gics_sectors`, `companies`, `securities`,
//!   `market_indexes`, `credit_ratings`, `custodians_brokers`, `fund_strategies`) with O(1) Vose Alias sampling
//! - Constructive regex/template pattern engine + financial check-digit algorithms & validators
//!   (`CUSIP`, `ISIN`, `SEDOL`, `LEI`, `Luhn`, `US ZIP`)
//! - Bounded validation guards (`GuardSpec`) + live `CalendarRegistry` trading day / holiday bridge
//! - O(1)-memory multi-table Foreign Key synthesis (uniform & Zipfian) + DQ fault overlays

#![forbid(unsafe_code)]

pub mod corpora;
pub mod engine;
pub mod ir;
pub mod pattern;
pub mod prng;

pub use corpora::{
    CorpusCatalogInfo, CorpusEntry, StaticCorpus, builtin_corpora, get_builtin_corpus,
    list_builtin_corpora,
};
pub use engine::{
    CachedHoliday, CustomRocHook, EvalContext, NoopRocHook, evaluate_row, sample_standalone_value,
};
pub use ir::{
    ColumnGen, DEFAULT_MAX_GUARD_ATTEMPTS, DerivedOp, FaultConfig, GenError, GuardSpec,
    HARD_MAX_GUARD_ATTEMPTS, SynthArrowType, SynthValue, TableGenSpec, ValueGen,
    extract_template_placeholders,
};
pub use pattern::{
    CheckDigitAlg, PatternOp, PatternProgram, compute_cusip_check_digit, compute_isin_check_digit,
    compute_lei_check_digits, compute_luhn_check_digit, compute_sedol_check_digit, generate_cusip,
    generate_isin, generate_lei, generate_luhn, generate_sedol, validate_cusip, validate_isin,
    validate_lei, validate_luhn, validate_sedol, validate_us_zip,
};
pub use prng::{
    CellRng, VoseAliasTable, attempt_seed, combine_seed, fnv1a_64, mix64, named_seed, row_seed,
    table_seed,
};

/// Resolves a built-in named value generator type (used by `synth_values('<type>', rows, seed)`).
#[must_use]
pub fn builtin_value_generator(type_name: &str) -> Option<ValueGen> {
    match type_name.trim().to_ascii_lowercase().as_str() {
        "us_state" | "us_state_code" => Some(ValueGen::CorpusField {
            corpus: "us_states".to_owned(),
            field: Some("code".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "us_state_name" => Some(ValueGen::CorpusField {
            corpus: "us_states".to_owned(),
            field: Some("name".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "us_city" => Some(ValueGen::CorpusField {
            corpus: "us_cities".to_owned(),
            field: Some("city".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "us_zip" | "zip_code" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::UsZip {
                state_col: None,
                plus4: false,
            }),
            guard: GuardSpec::UsZipValid,
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "us_zip_plus4" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::UsZip {
                state_col: None,
                plus4: true,
            }),
            guard: GuardSpec::UsZipValid,
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "male_first_name" => Some(ValueGen::CorpusField {
            corpus: "male_first_names".to_owned(),
            field: None,
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "female_first_name" => Some(ValueGen::CorpusField {
            corpus: "female_first_names".to_owned(),
            field: None,
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "surname" | "last_name" => Some(ValueGen::CorpusField {
            corpus: "surnames".to_owned(),
            field: None,
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "cusip" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::Cusip { issuer_col: None }),
            guard: GuardSpec::CheckDigit {
                alg: CheckDigitAlg::CusipMod10,
            },
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "isin" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::Isin {
                country_col: None,
                cusip_col: None,
            }),
            guard: GuardSpec::CheckDigit {
                alg: CheckDigitAlg::IsinMod10,
            },
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "sedol" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::Sedol),
            guard: GuardSpec::CheckDigit {
                alg: CheckDigitAlg::SedolMod10,
            },
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "lei" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::Lei),
            guard: GuardSpec::CheckDigit {
                alg: CheckDigitAlg::LeiMod97,
            },
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "luhn" | "account_number" => Some(ValueGen::Guarded {
            inner: Box::new(ValueGen::Luhn {
                prefix: "4000".to_owned(),
                total_len: 16,
            }),
            guard: GuardSpec::CheckDigit {
                alg: CheckDigitAlg::LuhnMod10,
            },
            max_attempts: DEFAULT_MAX_GUARD_ATTEMPTS,
        }),
        "uuid" => Some(ValueGen::UuidV4),
        "company" | "company_name" => Some(ValueGen::CorpusField {
            corpus: "companies".to_owned(),
            field: Some("name".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "security_ticker" | "ticker" => Some(ValueGen::CorpusField {
            corpus: "securities".to_owned(),
            field: Some("ticker".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "market_index" | "index_code" => Some(ValueGen::CorpusField {
            corpus: "market_indexes".to_owned(),
            field: Some("code".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "iso_country" | "country_code" => Some(ValueGen::CorpusField {
            corpus: "iso_countries".to_owned(),
            field: Some("alpha2".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "iso_currency" | "currency" => Some(ValueGen::CorpusField {
            corpus: "iso_currencies".to_owned(),
            field: Some("code".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "iso_mic" | "mic" => Some(ValueGen::CorpusField {
            corpus: "iso_mics".to_owned(),
            field: Some("mic".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "iso_cfi" | "cfi_code" => Some(ValueGen::CorpusField {
            corpus: "iso_cfi_codes".to_owned(),
            field: Some("code".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "gics_sector" => Some(ValueGen::CorpusField {
            corpus: "gics_sectors".to_owned(),
            field: Some("name".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "credit_rating" => Some(ValueGen::CorpusField {
            corpus: "credit_ratings".to_owned(),
            field: Some("sp".to_owned()),
            weighted: true,
            group: None,
            filter_col: None,
            filter_field: None,
        }),
        "nyse_holiday" | "holiday" => Some(ValueGen::CalendarHoliday {
            venue: "NYSE".to_owned(),
            start_date: "2020-01-01".to_owned(),
            end_date: "2026-12-31".to_owned(),
            field: "name".to_owned(),
        }),
        "nyse_trading_day" => Some(ValueGen::TradingDay {
            venue: "NYSE".to_owned(),
            start_date: "2025-01-01".to_owned(),
            end_date: "2026-12-31".to_owned(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use roc_forge_sql::CalendarRegistry;

    use super::*;

    #[test]
    fn projection_pruning_preserves_exact_cell_values_and_state_zip_coherence() {
        let customers = TableGenSpec {
            name: "customers".to_owned(),
            description: "Correlated US customer test table".to_owned(),
            default_rows: 1_000,
            default_seed: 2026,
            spec_version: 1,
            columns: vec![
                ColumnGen {
                    name: "customer_id".to_owned(),
                    generator: ValueGen::SeqId {
                        prefix: "CUST-".to_owned(),
                        width: 6,
                        start: 1,
                    },
                    arrow_type_override: None,
                },
                ColumnGen {
                    name: "state_code".to_owned(),
                    generator: ValueGen::CorpusField {
                        corpus: "us_states".to_owned(),
                        field: Some("code".to_owned()),
                        weighted: true,
                        group: Some("addr".to_owned()),
                        filter_col: None,
                        filter_field: None,
                    },
                    arrow_type_override: None,
                },
                ColumnGen {
                    name: "zip_code".to_owned(),
                    generator: ValueGen::Guarded {
                        inner: Box::new(ValueGen::UsZip {
                            state_col: Some("state_code".to_owned()),
                            plus4: false,
                        }),
                        guard: GuardSpec::UsZipValid,
                        max_attempts: 32,
                    },
                    arrow_type_override: None,
                },
                ColumnGen {
                    name: "cusip".to_owned(),
                    generator: ValueGen::Guarded {
                        inner: Box::new(ValueGen::Cusip { issuer_col: None }),
                        guard: GuardSpec::CheckDigit {
                            alg: CheckDigitAlg::CusipMod10,
                        },
                        max_attempts: 32,
                    },
                    arrow_type_override: None,
                },
            ],
            roc_module: None,
            roc_source: None,
        };
        customers.validate().expect("valid customer table");

        let calendars = CalendarRegistry::with_standard_markets();
        let fk_tables = BTreeMap::new();
        let faults = FaultConfig::default();
        let mut ctx = EvalContext::new(2026, &calendars, &fk_tables, &faults);
        let mut hook = NoopRocHook;

        let full_order = customers.topological_column_order().unwrap();
        let proj_order = customers.projected_evaluation_order(&[2, 3]).unwrap(); // zip_code + cusip only!

        for row_idx in 0..25 {
            let full = evaluate_row(&customers, &full_order, row_idx, &mut ctx, &mut hook).unwrap();
            let proj = evaluate_row(&customers, &proj_order, row_idx, &mut ctx, &mut hook).unwrap();
            // Exact cell determinism under projection pruning!
            assert_eq!(full[2], proj[2]);
            assert_eq!(full[3], proj[3]);
            // Verify ZIP falls inside the generated state's USPS range & CUSIP validates
            let state = full[1].as_ref().unwrap().to_display_string();
            let zip = full[2].as_ref().unwrap().to_display_string();
            let cusip = full[3].as_ref().unwrap().to_display_string();
            assert!(validate_us_zip(&zip), "invalid zip {zip}");
            assert!(validate_cusip(&cusip), "invalid cusip {cusip}");
            let st_entry = get_builtin_corpus("us_states")
                .unwrap()
                .find_by("code", &state)
                .unwrap();
            let zmin: u32 = st_entry.fields["zip_min"].parse().unwrap();
            let zmax: u32 = st_entry.fields["zip_max"].parse().unwrap();
            let zval: u32 = zip.parse().unwrap();
            assert!((zmin..=zmax).contains(&zval), "zip {zip} out of {state} range {zmin}..={zmax}");
        }
    }

    #[test]
    fn o1_foreign_key_synthesis_matches_parent_primary_key_deterministically() {
        let parent = TableGenSpec {
            name: "customers".to_owned(),
            description: String::new(),
            default_rows: 50,
            default_seed: 42,
            spec_version: 1,
            columns: vec![ColumnGen {
                name: "customer_id".to_owned(),
                generator: ValueGen::SeqId {
                    prefix: "CUST-".to_owned(),
                    width: 5,
                    start: 1,
                },
                arrow_type_override: None,
            }],
            roc_module: None,
            roc_source: None,
        };
        let child = TableGenSpec {
            name: "trades".to_owned(),
            description: String::new(),
            default_rows: 500,
            default_seed: 42,
            spec_version: 1,
            columns: vec![
                ColumnGen {
                    name: "customer_id".to_owned(),
                    generator: ValueGen::ForeignKey {
                        parent_table: "customers".to_owned(),
                        parent_col: "customer_id".to_owned(),
                        zipf_alpha: Some(1.25),
                    },
                    arrow_type_override: None,
                },
                ColumnGen {
                    name: "trade_date".to_owned(),
                    generator: ValueGen::TradingDay {
                        venue: "NYSE".to_owned(),
                        start_date: "2025-01-01".to_owned(),
                        end_date: "2025-12-31".to_owned(),
                    },
                    arrow_type_override: None,
                },
                ColumnGen {
                    name: "settle_date".to_owned(),
                    generator: ValueGen::AddTradingDays {
                        venue: "NYSE".to_owned(),
                        date_col: "trade_date".to_owned(),
                        offset_days: 1,
                    },
                    arrow_type_override: None,
                },
            ],
            roc_module: None,
            roc_source: None,
        };
        let mut fk_tables = BTreeMap::new();
        fk_tables.insert("customers".to_owned(), parent);
        let calendars = CalendarRegistry::with_standard_markets();
        let faults = FaultConfig::default();
        let mut ctx = EvalContext::new(42, &calendars, &fk_tables, &faults);
        let mut hook = NoopRocHook;
        let order = child.topological_column_order().unwrap();

        for row_idx in 0..30 {
            let row = evaluate_row(&child, &order, row_idx, &mut ctx, &mut hook).unwrap();
            let cid = row[0].as_ref().unwrap().to_display_string();
            assert!(cid.starts_with("CUST-"), "bad fk {cid}");
            let num: u64 = cid.strip_prefix("CUST-").unwrap().parse().unwrap();
            assert!((1..=50).contains(&num), "fk {cid} out of parent domain 1..=50");
            let td = match row[1] {
                Some(SynthValue::Date32(d)) => d,
                _ => panic!("expected trade_date"),
            };
            let sd = match row[2] {
                Some(SynthValue::Date32(d)) => d,
                _ => panic!("expected settle_date"),
            };
            assert!(sd > td, "settle_date {sd} must be after trade_date {td}");
        }
    }

    #[test]
    fn all_17_builtin_asset_manager_corpora_populate_and_validate() {
        let list = list_builtin_corpora();
        assert_eq!(list.len(), 17);
        let sec = get_builtin_corpus("securities").unwrap();
        for entry in &sec.entries {
            assert!(
                validate_cusip(&entry.fields["cusip"]),
                "bad builtin security cusip: {}",
                entry.fields["cusip"]
            );
            assert!(
                validate_isin(&entry.fields["isin"]),
                "bad builtin security isin: {}",
                entry.fields["isin"]
            );
        }
    }
}
