//! Schema / Catalog / ODCS Data Contract -> Pure Roc 0.1.0 Synthetic Generator Synthesizer.
//!
//! Heuristically maps real table schemas (from `dxp.system.catalog_columns`, PostgreSQL,
//! Databricks Unity Catalog, or Open Data Contract Standard YAML/JSON) into idiomatic,
//! zero-PII, correlated pure Roc 0.1.0 `SynthTable.define(...)` generator modules!

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// One input column from a catalog asset, SQL table, or ODCS data contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaColInput {
    pub name: String,
    pub data_type: String,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub description: String,
}

/// Synthesizes a complete, valid, self-tested pure Roc 0.1.0 generator module from a table schema.
///
/// Automatically detects correlated column pairs (`state_code` -> `zip_code` & `city`,
/// `gender` -> `first_name`, `cusip` -> `isin`, `trade_date` -> `settle_date`,
/// `qty` & `price` -> `notional`) and zero-PII Asset Management / ISO static corpora!
#[must_use]
pub fn synthesize_roc_from_schema(
    raw_table_name: &str,
    description: &str,
    default_rows: u64,
    default_seed: u64,
    columns: &[SchemaColInput],
) -> String {
    let table_name = sanitize_ident(raw_table_name);
    let col_names_lower: Vec<String> = columns
        .iter()
        .map(|c| c.name.trim().to_ascii_lowercase())
        .collect();

    let state_col = col_names_lower
        .iter()
        .find(|n| matches!(n.as_str(), "state" | "state_code" | "us_state"))
        .cloned();
    let gender_col = col_names_lower
        .iter()
        .find(|n| matches!(n.as_str(), "gender" | "sex"))
        .cloned();
    let cusip_col = col_names_lower
        .iter()
        .find(|n| n.contains("cusip"))
        .cloned();
    let country_col = col_names_lower
        .iter()
        .find(|n| matches!(n.as_str(), "country" | "country_code" | "domicile_country" | "iso_country"))
        .cloned();
    let trade_date_col = col_names_lower
        .iter()
        .find(|n| matches!(n.as_str(), "trade_date" | "as_of_date" | "exec_date"))
        .cloned();
    let qty_col = col_names_lower
        .iter()
        .find(|n| matches!(n.as_str(), "qty" | "quantity" | "shares" | "units"))
        .cloned();
    let price_col = col_names_lower
        .iter()
        .find(|n| matches!(n.as_str(), "price" | "exec_price" | "ref_price" | "close_price" | "nav"))
        .cloned();
    let first_name_col = col_names_lower
        .iter()
        .find(|n| n.contains("first_name"))
        .cloned();
    let last_name_col = col_names_lower
        .iter()
        .find(|n| n.contains("last_name") || n.contains("surname"))
        .cloned();
    let tenor_col = col_names_lower
        .iter()
        .find(|n| n.contains("tenor") || n.contains("maturity_bucket"))
        .cloned();

    let mut needs_cusip_guard = false;
    let mut col_lines = Vec::with_capacity(columns.len());

    for col in columns {
        let cname = col.name.trim();
        let low = cname.to_ascii_lowercase();
        let ty = col.data_type.trim().to_ascii_lowercase();

        let base_expr = if low == "id" || low.ends_with("_id") {
            if is_int_type(&ty) {
                "Gen.seq_int(1, 1)".to_owned()
            } else {
                let prefix = low
                    .strip_suffix("_id")
                    .unwrap_or("ROW")
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(4)
                    .collect::<String>()
                    .to_ascii_uppercase();
                format!("Gen.seq_id(\"{prefix}-\", 7)")
            }
        } else if low.contains("cusip") {
            needs_cusip_guard = true;
            "Gen.cusip() |> Gen.with_guard(Guard.roc_fn(validate_cusip_no_private), 32)".to_owned()
        } else if low.contains("isin") {
            match (&country_col, &cusip_col) {
                (Some(cc), Some(cu)) => format!("Gen.isin(\"{cc}\", \"{cu}\")"),
                (Some(cc), None) => format!("Gen.isin(\"{cc}\")"),
                _ => "Gen.isin()".to_owned(),
            }
        } else if low.contains("sedol") {
            "Gen.sedol()".to_owned()
        } else if low.contains("lei") {
            "Gen.lei()".to_owned()
        } else if low.contains("uuid") || low.contains("guid") {
            "Gen.uuid()".to_owned()
        } else if matches!(low.as_str(), "state" | "state_code" | "us_state") {
            "Corpus.us_states(\"code\", \"addr\")".to_owned()
        } else if low == "state_name" {
            "Corpus.us_states(\"name\", \"addr\")".to_owned()
        } else if low == "city" || low.ends_with("_city") {
            if let Some(sc) = &state_col {
                format!(
                    "Gen.corpus({{ name: \"us_cities\", field: \"city\", weighted: True, filter_col: \"{sc}\", filter_field: \"state_code\" }})"
                )
            } else {
                "Corpus.us_cities(\"city\")".to_owned()
            }
        } else if low.contains("zip") || low.contains("postal") {
            if let Some(sc) = &state_col {
                format!("Gen.us_zip_for_state(\"{sc}\")")
            } else {
                "Gen.us_zip()".to_owned()
            }
        } else if matches!(low.as_str(), "gender" | "sex") {
            "Gen.weighted_cat([(\"F\", 50.0), (\"M\", 50.0)])".to_owned()
        } else if low.contains("first_name") {
            if let Some(gc) = &gender_col {
                format!(
                    "Gen.switch(\"{gc}\", [(\"F\", Corpus.female_first_names()), (\"M\", Corpus.male_first_names())])"
                )
            } else {
                "Corpus.female_first_names()".to_owned()
            }
        } else if low.contains("last_name") || low.contains("surname") {
            "Corpus.surnames()".to_owned()
        } else if low.contains("email") {
            match (&first_name_col, &last_name_col) {
                (Some(f), Some(l)) => {
                    format!("Gen.template(\"{{{f}:lower}}.{{{l}:lower}}.{{row_id}}@meridian.example\")")
                }
                _ => "Gen.template(\"user{row_id}@meridian.example\")".to_owned(),
            }
        } else if low.contains("country") {
            "Corpus.iso_countries(\"alpha2\", \"cty\")".to_owned()
        } else if low.contains("currency") || low == "ccy" || low.ends_with("_ccy") {
            "Corpus.iso_currencies(\"code\")".to_owned()
        } else if low == "mic" || low.ends_with("_mic") || low.contains("exchange") || low == "venue" {
            "Corpus.iso_mics(\"mic\")".to_owned()
        } else if low.contains("cfi") {
            "Corpus.iso_cfi_codes(\"code\")".to_owned()
        } else if low.contains("sector") || low.contains("gics") {
            "Corpus.gics_sectors(\"name\")".to_owned()
        } else if low.contains("ticker") || low == "symbol" {
            "Corpus.securities(\"ticker\", \"sec\")".to_owned()
        } else if low.contains("asset_class") {
            "Corpus.securities(\"asset_class\", \"sec\")".to_owned()
        } else if low.contains("company") || low.contains("issuer") {
            "Corpus.companies(\"name\")".to_owned()
        } else if low.contains("benchmark") || low.contains("index") {
            "Corpus.market_indexes(\"code\")".to_owned()
        } else if low.contains("rating") {
            "Corpus.credit_ratings(\"sp\")".to_owned()
        } else if low.contains("broker") || low.contains("custodian") {
            "Corpus.custodians_brokers(\"name\")".to_owned()
        } else if low.contains("strategy") || low.contains("mandate") {
            "Corpus.fund_strategies(\"name\")".to_owned()
        } else if low.contains("holiday") {
            if is_date_type(&ty) {
                "Gen.calendar_holiday(\"NYSE\", \"2024-01-01\", \"2026-12-31\", \"date\")".to_owned()
            } else {
                "Gen.calendar_holiday(\"NYSE\", \"2024-01-01\", \"2026-12-31\", \"name\")".to_owned()
            }
        } else if low.contains("settle_date") {
            if let Some(td) = &trade_date_col {
                format!("Gen.add_trading_days(\"NYSE\", \"{td}\", 1)")
            } else {
                "Gen.trading_day(\"NYSE\", \"2025-01-01\", \"2026-12-31\")".to_owned()
            }
        } else if low.contains("date") || is_date_type(&ty) {
            "Gen.trading_day(\"NYSE\", \"2025-01-01\", \"2026-12-31\")".to_owned()
        } else if low == "side" || low == "buy_sell" {
            "Gen.weighted_cat([(\"BUY\", 52.0), (\"SELL\", 48.0)])".to_owned()
        } else if low.contains("notional") || low.contains("market_value") {
            match (&qty_col, &price_col) {
                (Some(q), Some(p)) if q != &low && p != &low => {
                    format!("Gen.derived_mul(\"{q}\", \"{p}\", 2)")
                }
                _ => "Gen.lognormal(11.5, 1.2, 2)".to_owned(),
            }
        } else if low.contains("yield") || low.contains("coupon_rate") {
            if let Some(tc) = &tenor_col {
                format!("Gen.yield_curve(\"{tc}\", 4.25, 4.65, 0.35, 15.0, 3)")
            } else {
                "Gen.yield_curve(\"\", 4.25, 4.65, 0.35, 15.0, 3)".to_owned()
            }
        } else if low.contains("price") || low == "nav" {
            "Gen.gbm_price(100.0, 0.08, 0.22, 1.0, 2)".to_owned()
        } else if low.contains("qty") || low.contains("quantity") || low.contains("shares") {
            "Gen.int_range(10, 25000)".to_owned()
        } else if low.contains("aum") || low.contains("amount") || low.contains("balance") {
            "Gen.lognormal(14.0, 1.4, 2)".to_owned()
        } else if low.contains("bps") || low.contains("spread") {
            "Gen.normal(85.0, 25.0, 1)".to_owned()
        } else if low.contains("tenor") {
            "Gen.one_of([\"3M\", \"6M\", \"1Y\", \"2Y\", \"5Y\", \"10Y\", \"30Y\"])".to_owned()
        } else if is_bool_type(&ty) || low.starts_with("is_") || low.starts_with("has_") {
            "Gen.bool(0.5)".to_owned()
        } else if is_int_type(&ty) {
            "Gen.int_range(1, 10000)".to_owned()
        } else if is_float_type(&ty) {
            "Gen.float_range(1.0, 1000.0, 2)".to_owned()
        } else if ty.contains("timestamp") {
            "Gen.timestamp_ms(1735689600000, 1000, 250)".to_owned()
        } else {
            format!("Gen.pattern(\"[A-Z]{{3}}-[0-9]{{5}}\")")
        };

        let final_expr = if col.nullable && !base_expr.starts_with("Gen.nullable(") && !low.ends_with("_id") {
            format!("Gen.nullable(0.05, {base_expr})")
        } else {
            base_expr
        };
        col_lines.push(format!("            SynthTable.col(\"{cname}\", {final_expr}),"));
    }

    let desc_escaped = description.replace('"', "'");
    let mut out = String::new();
    if needs_cusip_guard {
        out.push_str(&format!(
            "module [validate_cusip_no_private, {table_name}]\n\n\
             validate_cusip_no_private = |s|\n\
                 Str.len(s) == 9 and !Str.starts_with(s, \"999\")\n\n"
        ));
    } else {
        out.push_str(&format!("module [{table_name}]\n\n"));
    }

    out.push_str(&format!(
        "{table_name} =\n\
             SynthTable.define({{\n\
                 name: \"{table_name}\",\n\
                 description: \"{desc_escaped}\",\n\
                 default_rows: {default_rows},\n\
                 default_seed: {default_seed},\n\
                 columns: [\n{}\n\
                 ],\n\
             }})\n",
        col_lines.join("\n")
    ));
    out
}

/// Parses column specs from an ODCS JSON/YAML contract or compact `name:type,name:type` string.
pub fn parse_odcs_or_compact_schema(raw: &str) -> Result<(String, Vec<SchemaColInput>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("schema input is empty".to_owned());
    }
    if trimmed.starts_with('{') {
        let v: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON schema: {e}"))?;
        let table = v
            .get("name")
            .or_else(|| v.get("datasetName"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("synth_twin")
            .to_owned();
        let arr = v
            .get("columns")
            .or_else(|| v.get("properties"))
            .or_else(|| {
                v.get("schema")
                    .and_then(|s| s.as_array().and_then(|a| a.first()))
                    .and_then(|s| s.get("properties"))
            })
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "JSON schema missing `columns` or `properties` array".to_owned())?;
        let mut cols = Vec::with_capacity(arr.len());
        for item in arr {
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "column missing `name`".to_owned())?
                .to_owned();
            let data_type = item
                .get("data_type")
                .or_else(|| item.get("logicalType"))
                .or_else(|| item.get("physicalType"))
                .or_else(|| item.get("type"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("utf8")
                .to_owned();
            let nullable = item
                .get("nullable")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let description = item
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            cols.push(SchemaColInput {
                name,
                data_type,
                nullable,
                description,
            });
        }
        return Ok((table, cols));
    }

    // Compact CLI format: `col1:type1,col2:type2,...`
    let mut cols = Vec::new();
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let (name, dt) = p.split_once(':').unwrap_or((p, "utf8"));
        cols.push(SchemaColInput {
            name: name.trim().to_owned(),
            data_type: dt.trim().to_owned(),
            nullable: false,
            description: String::new(),
        });
    }
    if cols.is_empty() {
        return Err("no columns parsed from schema".to_owned());
    }
    Ok(("synth_twin".to_owned(), cols))
}

fn sanitize_ident(raw: &str) -> String {
    let mut out: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() || trimmed.as_bytes()[0].is_ascii_digit() {
        format!("synth_{trimmed}")
    } else {
        trimmed
    }
}

fn is_int_type(ty: &str) -> bool {
    matches!(ty, "int" | "int32" | "int64" | "i64" | "bigint" | "integer" | "smallint")
}

fn is_float_type(ty: &str) -> bool {
    ty.contains("float")
        || ty.contains("double")
        || ty.contains("decimal")
        || ty.contains("numeric")
        || ty == "f64"
}

fn is_bool_type(ty: &str) -> bool {
    matches!(ty, "bool" | "boolean")
}

fn is_date_type(ty: &str) -> bool {
    matches!(ty, "date" | "date32" | "date64")
}
