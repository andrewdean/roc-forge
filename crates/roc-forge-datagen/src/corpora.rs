//! Built-in curated, zero-PII static reference corpora tailored for US demographics,
//! international ISO standards, and Institutional Asset Management.
//!
//! All built-in corpora are statically allocated (`&'static [...]`), support O(1) Vose Alias
//! weighted sampling, field extraction (for correlated multi-column tuple groups), and
//! parent-field filtering (e.g., sampling `us_cities` conditioned on `state_code`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::prng::{CellRng, VoseAliasTable};

/// Metadata descriptor for a registered static corpus (exposed via `dxp.system.synth_corpora`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusCatalogInfo {
    pub name: String,
    pub category: String,
    pub description: String,
    pub row_count: usize,
    pub fields: Vec<String>,
    pub source_standard: String,
}

/// One typed static corpus row represented as field-name -> string value pairs + weight.
#[derive(Debug, Clone)]
pub struct CorpusEntry {
    pub fields: BTreeMap<String, String>,
    pub weight: f64,
}

/// Indexed static corpus with precomputed O(1) Vose Alias weighted sampler.
#[derive(Debug, Clone)]
pub struct StaticCorpus {
    pub info: CorpusCatalogInfo,
    pub entries: Vec<CorpusEntry>,
    alias: VoseAliasTable,
}

impl StaticCorpus {
    fn new(
        name: &str,
        category: &str,
        description: &str,
        source_standard: &str,
        fields: &[&str],
        entries: Vec<CorpusEntry>,
    ) -> Self {
        let weights: Vec<f64> = entries.iter().map(|e| e.weight).collect();
        let alias = VoseAliasTable::from_weights(&weights);
        Self {
            info: CorpusCatalogInfo {
                name: name.to_owned(),
                category: category.to_owned(),
                description: description.to_owned(),
                row_count: entries.len(),
                fields: fields.iter().map(|s| (*s).to_owned()).collect(),
                source_standard: source_standard.to_owned(),
            },
            entries,
            alias,
        }
    }

    /// Samples an entry uniformly or weighted in O(1).
    #[must_use]
    pub fn sample(&self, rng: &mut CellRng, weighted: bool) -> Option<&CorpusEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let idx = if weighted {
            self.alias.sample(rng)
        } else {
            rng.next_usize(self.entries.len())
        };
        self.entries.get(idx)
    }

    /// Samples an entry matching `filter_field == filter_value` (falling back to full corpus if none match).
    #[must_use]
    pub fn sample_filtered(
        &self,
        rng: &mut CellRng,
        filter_field: &str,
        filter_value: &str,
        weighted: bool,
    ) -> Option<&CorpusEntry> {
        let matching: Vec<&CorpusEntry> = self
            .entries
            .iter()
            .filter(|e| {
                e.fields
                    .get(filter_field)
                    .is_some_and(|v| v.eq_ignore_ascii_case(filter_value))
            })
            .collect();
        if matching.is_empty() {
            return self.sample(rng, weighted);
        }
        if !weighted || matching.len() == 1 {
            return Some(matching[rng.next_usize(matching.len())]);
        }
        let total: f64 = matching.iter().map(|e| e.weight.max(0.0)).sum();
        if total <= 0.0 {
            return Some(matching[rng.next_usize(matching.len())]);
        }
        let mut target = rng.next_f64_unit() * total;
        for entry in &matching {
            target -= entry.weight.max(0.0);
            if target <= 0.0 {
                return Some(entry);
            }
        }
        matching.last().copied()
    }

    /// Looks up the first entry matching `key_field == key_value` (case-insensitive).
    #[must_use]
    pub fn find_by(&self, key_field: &str, key_value: &str) -> Option<&CorpusEntry> {
        self.entries.iter().find(|e| {
            e.fields
                .get(key_field)
                .is_some_and(|v| v.eq_ignore_ascii_case(key_value))
        })
    }

    /// Default primary value of an entry (field `value`, or first declared field).
    #[must_use]
    pub fn primary_value<'a>(&self, entry: &'a CorpusEntry) -> &'a str {
        if let Some(v) = entry.fields.get("value") {
            return v.as_str();
        }
        if let Some(first_field) = self.info.fields.first()
            && let Some(v) = entry.fields.get(first_field)
        {
            return v.as_str();
        }
        ""
    }
}

fn entry(pairs: &[(&str, &str)], weight: f64) -> CorpusEntry {
    let fields = pairs
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    CorpusEntry { fields, weight }
}

fn weighted_list_corpus(
    name: &str,
    category: &str,
    description: &str,
    source_standard: &str,
    items: &[(&str, f64)],
) -> StaticCorpus {
    let entries = items
        .iter()
        .map(|&(val, w)| entry(&[("value", val)], w))
        .collect();
    StaticCorpus::new(name, category, description, source_standard, &["value"], entries)
}

/// Process-wide immutable registry of all built-in static corpora.
#[must_use]
pub fn builtin_corpora() -> &'static BTreeMap<String, StaticCorpus> {
    static REGISTRY: OnceLock<BTreeMap<String, StaticCorpus>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut map = BTreeMap::new();
        for c in [
            build_us_states(),
            build_us_cities(),
            build_male_first_names(),
            build_female_first_names(),
            build_surnames(),
            build_iso_countries(),
            build_iso_currencies(),
            build_iso_mics(),
            build_iso_cfi_codes(),
            build_iso_languages(),
            build_gics_sectors(),
            build_companies(),
            build_securities(),
            build_market_indexes(),
            build_credit_ratings(),
            build_custodians_brokers(),
            build_fund_strategies(),
        ] {
            map.insert(c.info.name.clone(), c);
        }
        map
    })
}

/// Looks up a built-in corpus by canonical name (case-insensitive).
#[must_use]
pub fn get_builtin_corpus(name: &str) -> Option<&'static StaticCorpus> {
    builtin_corpora().get(&name.trim().to_ascii_lowercase())
}

/// Lists metadata for every built-in static corpus.
#[must_use]
pub fn list_builtin_corpora() -> Vec<CorpusCatalogInfo> {
    builtin_corpora().values().map(|c| c.info.clone()).collect()
}

// ===========================================================================
// 1. US Geography & Demographics (Public US Census / USPS Standards)
// ===========================================================================

fn build_us_states() -> StaticCorpus {
    // (code, name, region, zip_min, zip_max, timezone, pop_weight_millions)
    const ROWS: &[(&str, &str, &str, &str, &str, &str, f64)] = &[
        ("AL", "Alabama", "South", "35004", "36925", "America/Chicago", 5.1),
        ("AK", "Alaska", "West", "99501", "99950", "America/Anchorage", 0.7),
        ("AZ", "Arizona", "West", "85001", "86556", "America/Phoenix", 7.4),
        ("AR", "Arkansas", "South", "71601", "72959", "America/Chicago", 3.1),
        ("CA", "California", "West", "90001", "96162", "America/Los_Angeles", 39.0),
        ("CO", "Colorado", "West", "80001", "81658", "America/Denver", 5.9),
        ("CT", "Connecticut", "Northeast", "06001", "06928", "America/New_York", 3.6),
        ("DE", "Delaware", "South", "19701", "19980", "America/New_York", 1.0),
        ("DC", "District of Columbia", "South", "20001", "20599", "America/New_York", 0.7),
        ("FL", "Florida", "South", "32004", "34997", "America/New_York", 22.6),
        ("GA", "Georgia", "South", "30001", "31999", "America/New_York", 11.0),
        ("HI", "Hawaii", "West", "96701", "96898", "Pacific/Honolulu", 1.4),
        ("ID", "Idaho", "West", "83201", "83876", "America/Boise", 2.0),
        ("IL", "Illinois", "Midwest", "60001", "62999", "America/Chicago", 12.6),
        ("IN", "Indiana", "Midwest", "46001", "47997", "America/Indiana/Indianapolis", 6.9),
        ("IA", "Iowa", "Midwest", "50001", "52809", "America/Chicago", 3.2),
        ("KS", "Kansas", "Midwest", "66002", "67954", "America/Chicago", 2.9),
        ("KY", "Kentucky", "South", "40003", "42788", "America/New_York", 4.5),
        ("LA", "Louisiana", "South", "70001", "71497", "America/Chicago", 4.6),
        ("ME", "Maine", "Northeast", "03901", "04992", "America/New_York", 1.4),
        ("MD", "Maryland", "South", "20601", "21930", "America/New_York", 6.2),
        ("MA", "Massachusetts", "Northeast", "01001", "02791", "America/New_York", 7.0),
        ("MI", "Michigan", "Midwest", "48001", "49971", "America/Detroit", 10.0),
        ("MN", "Minnesota", "Midwest", "55001", "56763", "America/Chicago", 5.7),
        ("MS", "Mississippi", "South", "38601", "39776", "America/Chicago", 2.9),
        ("MO", "Missouri", "Midwest", "63001", "65899", "America/Chicago", 6.2),
        ("MT", "Montana", "West", "59001", "59937", "America/Denver", 1.1),
        ("NE", "Nebraska", "Midwest", "68001", "69367", "America/Chicago", 2.0),
        ("NV", "Nevada", "West", "88901", "89883", "America/Los_Angeles", 3.2),
        ("NH", "New Hampshire", "Northeast", "03031", "03897", "America/New_York", 1.4),
        ("NJ", "New Jersey", "Northeast", "07001", "08989", "America/New_York", 9.3),
        ("NM", "New Mexico", "West", "87001", "88441", "America/Denver", 2.1),
        ("NY", "New York", "Northeast", "10001", "14975", "America/New_York", 19.6),
        ("NC", "North Carolina", "South", "27006", "28909", "America/New_York", 10.8),
        ("ND", "North Dakota", "Midwest", "58001", "58856", "America/Chicago", 0.8),
        ("OH", "Ohio", "Midwest", "43001", "45999", "America/New_York", 11.8),
        ("OK", "Oklahoma", "South", "73001", "74966", "America/Chicago", 4.1),
        ("OR", "Oregon", "West", "97001", "97920", "America/Los_Angeles", 4.2),
        ("PA", "Pennsylvania", "Northeast", "15001", "19640", "America/New_York", 13.0),
        ("RI", "Rhode Island", "Northeast", "02801", "02940", "America/New_York", 1.1),
        ("SC", "South Carolina", "South", "29001", "29948", "America/New_York", 5.4),
        ("SD", "South Dakota", "Midwest", "57001", "57799", "America/Chicago", 0.9),
        ("TN", "Tennessee", "South", "37010", "38589", "America/Chicago", 7.1),
        ("TX", "Texas", "South", "75001", "79999", "America/Chicago", 30.5),
        ("UT", "Utah", "West", "84001", "84791", "America/Denver", 3.4),
        ("VT", "Vermont", "Northeast", "05001", "05907", "America/New_York", 0.6),
        ("VA", "Virginia", "South", "22001", "24658", "America/New_York", 8.7),
        ("WA", "Washington", "West", "98001", "99403", "America/Los_Angeles", 7.8),
        ("WV", "West Virginia", "South", "24701", "26886", "America/New_York", 1.8),
        ("WI", "Wisconsin", "Midwest", "53001", "54990", "America/Chicago", 5.9),
        ("WY", "Wyoming", "West", "82001", "83128", "America/Denver", 0.6),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, name, region, zmin, zmax, tz, w)| {
            entry(
                &[
                    ("code", code),
                    ("name", name),
                    ("region", region),
                    ("zip_min", zmin),
                    ("zip_max", zmax),
                    ("timezone", tz),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "us_states",
        "geography",
        "All 50 US states plus DC with USPS ZIP code ranges, regions, timezones, and US Census population weights.",
        "USPS / US Census Bureau",
        &["code", "name", "region", "zip_min", "zip_max", "timezone"],
        entries,
    )
}

fn build_us_cities() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, f64)] = &[
        ("New York", "NY", "100", 8.3),
        ("Buffalo", "NY", "142", 1.1),
        ("Rochester", "NY", "146", 1.0),
        ("Los Angeles", "CA", "900", 3.9),
        ("San Francisco", "CA", "941", 2.4),
        ("San Diego", "CA", "921", 1.4),
        ("San Jose", "CA", "951", 1.0),
        ("Chicago", "IL", "606", 2.7),
        ("Houston", "TX", "770", 2.3),
        ("Dallas", "TX", "752", 1.4),
        ("Austin", "TX", "787", 1.0),
        ("San Antonio", "TX", "782", 1.5),
        ("Phoenix", "AZ", "850", 1.6),
        ("Philadelphia", "PA", "191", 1.6),
        ("Pittsburgh", "PA", "152", 0.9),
        ("Miami", "FL", "331", 1.8),
        ("Tampa", "FL", "336", 1.1),
        ("Orlando", "FL", "328", 1.0),
        ("Jacksonville", "FL", "322", 1.0),
        ("Atlanta", "GA", "303", 1.7),
        ("Boston", "MA", "021", 2.2),
        ("Seattle", "WA", "981", 1.6),
        ("Denver", "CO", "802", 1.3),
        ("Charlotte", "NC", "282", 1.4),
        ("Raleigh", "NC", "276", 0.9),
        ("Detroit", "MI", "482", 1.1),
        ("Minneapolis", "MN", "554", 1.1),
        ("Newark", "NJ", "071", 1.0),
        ("Jersey City", "NJ", "073", 1.1),
        ("Stamford", "CT", "069", 1.2),
        ("Greenwich", "CT", "068", 1.0),
        ("Hartford", "CT", "061", 0.8),
        ("Washington", "DC", "200", 1.5),
        ("Baltimore", "MD", "212", 1.0),
        ("Columbus", "OH", "432", 1.1),
        ("Cleveland", "OH", "441", 0.9),
        ("Cincinnati", "OH", "452", 0.9),
        ("Indianapolis", "IN", "462", 1.0),
        ("Nashville", "TN", "372", 1.1),
        ("Portland", "OR", "972", 1.0),
        ("Las Vegas", "NV", "891", 1.1),
        ("Salt Lake City", "UT", "841", 0.9),
        ("Richmond", "VA", "232", 0.9),
        ("Arlington", "VA", "222", 1.0),
        ("Wilmington", "DE", "198", 1.0),
        ("Kansas City", "MO", "641", 0.9),
        ("St. Louis", "MO", "631", 0.9),
        ("Milwaukee", "WI", "532", 0.8),
        ("New Orleans", "LA", "701", 0.8),
        ("Honolulu", "HI", "968", 0.7),
    ];
    let entries = ROWS
        .iter()
        .map(|&(city, state, zip_prefix, w)| {
            entry(
                &[
                    ("city", city),
                    ("state_code", state),
                    ("zip_prefix", zip_prefix),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "us_cities",
        "geography",
        "Major US metropolitan & financial centers keyed by state_code and 3-digit USPS ZIP prefix.",
        "US Census / USPS",
        &["city", "state_code", "zip_prefix"],
        entries,
    )
}

fn build_male_first_names() -> StaticCorpus {
    const NAMES: &[(&str, f64)] = &[
        ("James", 4.8), ("Michael", 4.6), ("Robert", 4.4), ("John", 4.3), ("David", 4.1),
        ("William", 3.9), ("Richard", 3.4), ("Joseph", 3.3), ("Thomas", 3.2), ("Christopher", 3.1),
        ("Charles", 2.9), ("Daniel", 2.9), ("Matthew", 2.8), ("Anthony", 2.6), ("Mark", 2.5),
        ("Steven", 2.4), ("Andrew", 2.4), ("Paul", 2.3), ("Joshua", 2.2), ("Kenneth", 2.1),
        ("Kevin", 2.1), ("Brian", 2.0), ("George", 1.9), ("Timothy", 1.9), ("Ronald", 1.8),
        ("Jason", 1.8), ("Edward", 1.7), ("Jeffrey", 1.7), ("Ryan", 1.7), ("Jacob", 1.6),
        ("Nicholas", 1.6), ("Eric", 1.5), ("Jonathan", 1.5), ("Stephen", 1.5), ("Larry", 1.4),
        ("Justin", 1.4), ("Scott", 1.4), ("Brandon", 1.3), ("Benjamin", 1.3), ("Samuel", 1.3),
        ("Gregory", 1.2), ("Alexander", 1.2), ("Patrick", 1.2), ("Frank", 1.1), ("Raymond", 1.1),
        ("Jack", 1.1), ("Dennis", 1.0), ("Jerry", 1.0), ("Tyler", 1.0), ("Aaron", 1.0),
        ("Henry", 0.9), ("Douglas", 0.9), ("Peter", 0.9), ("Nathan", 0.9), ("Zachary", 0.9),
        ("Adam", 0.8), ("Liam", 0.8), ("Noah", 0.8), ("Oliver", 0.8), ("Ethan", 0.8),
        ("Lucas", 0.8), ("Owen", 0.7), ("Caleb", 0.7), ("Devon", 0.7),
    ];
    weighted_list_corpus(
        "male_first_names",
        "demographics",
        "Frequency-weighted US SSA / Census male given names.",
        "US SSA Public Name Frequencies",
        NAMES,
    )
}

fn build_female_first_names() -> StaticCorpus {
    const NAMES: &[(&str, f64)] = &[
        ("Mary", 4.5), ("Patricia", 3.8), ("Jennifer", 3.7), ("Linda", 3.6), ("Elizabeth", 3.5),
        ("Barbara", 3.3), ("Susan", 3.2), ("Jessica", 3.1), ("Sarah", 3.0), ("Karen", 2.9),
        ("Lisa", 2.8), ("Nancy", 2.7), ("Betty", 2.6), ("Sandra", 2.5), ("Margaret", 2.4),
        ("Ashley", 2.4), ("Kimberly", 2.3), ("Emily", 2.3), ("Donna", 2.2), ("Michelle", 2.2),
        ("Carol", 2.1), ("Amanda", 2.1), ("Melissa", 2.0), ("Deborah", 1.9), ("Stephanie", 1.9),
        ("Rebecca", 1.8), ("Sharon", 1.8), ("Laura", 1.8), ("Cynthia", 1.7), ("Dorothy", 1.7),
        ("Amy", 1.6), ("Kathleen", 1.6), ("Angela", 1.6), ("Shirley", 1.5), ("Emma", 1.5),
        ("Brenda", 1.4), ("Pamela", 1.4), ("Nicole", 1.4), ("Anna", 1.4), ("Samantha", 1.3),
        ("Katherine", 1.3), ("Christine", 1.3), ("Debra", 1.2), ("Rachel", 1.2), ("Carolyn", 1.2),
        ("Janet", 1.1), ("Maria", 1.1), ("Olivia", 1.1), ("Heather", 1.1), ("Helen", 1.0),
        ("Catherine", 1.0), ("Diane", 1.0), ("Julie", 1.0), ("Victoria", 1.0), ("Evelyn", 0.9),
        ("Lauren", 0.9), ("Hannah", 0.9), ("Sophia", 0.9), ("Claire", 0.9), ("Grace", 0.9),
        ("Alice", 0.8), ("Chloe", 0.8), ("Maya", 0.8), ("Priya", 0.8),
    ];
    weighted_list_corpus(
        "female_first_names",
        "demographics",
        "Frequency-weighted US SSA / Census female given names.",
        "US SSA Public Name Frequencies",
        NAMES,
    )
}

fn build_surnames() -> StaticCorpus {
    const NAMES: &[(&str, f64)] = &[
        ("Smith", 4.5), ("Johnson", 3.8), ("Williams", 3.5), ("Brown", 3.3), ("Jones", 3.2),
        ("Garcia", 3.0), ("Miller", 2.9), ("Davis", 2.8), ("Rodriguez", 2.7), ("Martinez", 2.6),
        ("Hernandez", 2.5), ("Lopez", 2.4), ("Gonzalez", 2.3), ("Wilson", 2.2), ("Anderson", 2.2),
        ("Thomas", 2.1), ("Taylor", 2.1), ("Moore", 2.0), ("Jackson", 2.0), ("Martin", 1.9),
        ("Lee", 1.9), ("Perez", 1.8), ("Thompson", 1.8), ("White", 1.8), ("Harris", 1.7),
        ("Sanchez", 1.7), ("Clark", 1.6), ("Ramirez", 1.6), ("Lewis", 1.6), ("Robinson", 1.5),
        ("Walker", 1.5), ("Young", 1.5), ("Allen", 1.4), ("King", 1.4), ("Wright", 1.4),
        ("Scott", 1.3), ("Torres", 1.3), ("Nguyen", 1.3), ("Hill", 1.3), ("Flores", 1.2),
        ("Green", 1.2), ("Adams", 1.2), ("Nelson", 1.2), ("Baker", 1.1), ("Hall", 1.1),
        ("Rivera", 1.1), ("Campbell", 1.1), ("Mitchell", 1.0), ("Carter", 1.0), ("Roberts", 1.0),
        ("Patel", 1.0), ("Kim", 1.0), ("Chen", 1.0), ("Wang", 0.9), ("Singh", 0.9),
        ("Murphy", 0.9), ("Sullivan", 0.9), ("Bennett", 0.9), ("Morgan", 0.9), ("Cooper", 0.8),
        ("Reed", 0.8), ("Bailey", 0.8), ("Bell", 0.8), ("Howard", 0.8), ("Ward", 0.8),
        ("Brooks", 0.8), ("Kelly", 0.8), ("Sanders", 0.7), ("Price", 0.7), ("Ross", 0.7),
    ];
    weighted_list_corpus(
        "surnames",
        "demographics",
        "Frequency-weighted US Census Bureau surnames.",
        "US Census Bureau Surname Table",
        NAMES,
    )
}

// ===========================================================================
// 2. International ISO Standards (3166, 4217, 10383 MIC, 10962 CFI, 639-1)
// ===========================================================================

fn build_iso_countries() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, &str, &str, &str, f64)] = &[
        ("US", "USA", "840", "United States", "Americas", "Developed", "USD", 28.0),
        ("GB", "GBR", "826", "United Kingdom", "EMEA", "Developed", "GBP", 7.5),
        ("JP", "JPN", "392", "Japan", "APAC", "Developed", "JPY", 6.8),
        ("DE", "DEU", "276", "Germany", "EMEA", "Developed", "EUR", 5.5),
        ("FR", "FRA", "250", "France", "EMEA", "Developed", "EUR", 4.6),
        ("CH", "CHE", "756", "Switzerland", "EMEA", "Developed", "CHF", 3.8),
        ("CA", "CAN", "124", "Canada", "Americas", "Developed", "CAD", 3.6),
        ("AU", "AUS", "036", "Australia", "APAC", "Developed", "AUD", 3.0),
        ("NL", "NLD", "528", "Netherlands", "EMEA", "Developed", "EUR", 2.2),
        ("SE", "SWE", "752", "Sweden", "EMEA", "Developed", "SEK", 1.5),
        ("DK", "DNK", "208", "Denmark", "EMEA", "Developed", "DKK", 1.2),
        ("NO", "NOR", "578", "Norway", "EMEA", "Developed", "NOK", 1.0),
        ("IT", "ITA", "380", "Italy", "EMEA", "Developed", "EUR", 2.4),
        ("ES", "ESP", "724", "Spain", "EMEA", "Developed", "EUR", 2.0),
        ("IE", "IRL", "372", "Ireland", "EMEA", "Developed", "EUR", 1.4),
        ("LU", "LUX", "442", "Luxembourg", "EMEA", "Developed", "EUR", 1.3),
        ("SG", "SGP", "702", "Singapore", "APAC", "Developed", "SGD", 2.1),
        ("HK", "HKG", "344", "Hong Kong", "APAC", "Developed", "HKD", 2.5),
        ("NZ", "NZL", "554", "New Zealand", "APAC", "Developed", "NZD", 0.6),
        ("IL", "ISR", "376", "Israel", "EMEA", "Developed", "ILS", 0.8),
        ("CN", "CHN", "156", "China", "APAC", "Emerging", "CNY", 6.5),
        ("IN", "IND", "356", "India", "APAC", "Emerging", "INR", 4.2),
        ("KR", "KOR", "410", "South Korea", "APAC", "Emerging", "KRW", 2.6),
        ("TW", "TWN", "158", "Taiwan", "APAC", "Emerging", "TWD", 2.4),
        ("BR", "BRA", "076", "Brazil", "Americas", "Emerging", "BRL", 2.0),
        ("MX", "MEX", "484", "Mexico", "Americas", "Emerging", "MXN", 1.4),
        ("ZA", "ZAF", "710", "South Africa", "EMEA", "Emerging", "ZAR", 1.0),
        ("SA", "SAU", "682", "Saudi Arabia", "EMEA", "Emerging", "SAR", 1.2),
        ("AE", "ARE", "784", "United Arab Emirates", "EMEA", "Emerging", "AED", 1.0),
        ("ID", "IDN", "360", "Indonesia", "APAC", "Emerging", "IDR", 1.1),
        ("PL", "POL", "616", "Poland", "EMEA", "Emerging", "PLN", 0.9),
        ("CL", "CHL", "152", "Chile", "Americas", "Emerging", "CLP", 0.6),
        ("MY", "MYS", "458", "Malaysia", "APAC", "Emerging", "MYR", 0.7),
        ("TH", "THA", "764", "Thailand", "APAC", "Emerging", "THB", 0.7),
        ("TR", "TUR", "792", "Turkey", "EMEA", "Emerging", "TRY", 0.8),
        ("VN", "VNM", "704", "Vietnam", "APAC", "Frontier", "VND", 0.5),
        ("RO", "ROU", "642", "Romania", "EMEA", "Frontier", "RON", 0.4),
        ("MA", "MAR", "504", "Morocco", "EMEA", "Frontier", "MAD", 0.3),
        ("KE", "KEN", "404", "Kenya", "EMEA", "Frontier", "KES", 0.3),
        ("KY", "CYM", "136", "Cayman Islands", "Americas", "Developed", "USD", 1.1),
    ];
    let entries = ROWS
        .iter()
        .map(|&(a2, a3, num, name, region, tier, ccy, w)| {
            entry(
                &[
                    ("alpha2", a2),
                    ("alpha3", a3),
                    ("numeric", num),
                    ("name", name),
                    ("region", region),
                    ("market_tier", tier),
                    ("currency", ccy),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "iso_countries",
        "iso_standards",
        "ISO 3166-1 investable countries with alpha-2/alpha-3/numeric codes, region, MSCI market tier, and local currency.",
        "ISO 3166-1",
        &["alpha2", "alpha3", "numeric", "name", "region", "market_tier", "currency"],
        entries,
    )
}

fn build_iso_currencies() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, f64)] = &[
        ("USD", "US Dollar", "2", "G10", 44.0),
        ("EUR", "Euro", "2", "G10", 16.0),
        ("JPY", "Japanese Yen", "0", "G10", 8.5),
        ("GBP", "British Pound Sterling", "2", "G10", 6.5),
        ("CHF", "Swiss Franc", "2", "G10", 3.2),
        ("CAD", "Canadian Dollar", "2", "G10", 3.1),
        ("AUD", "Australian Dollar", "2", "G10", 3.2),
        ("NZD", "New Zealand Dollar", "2", "G10", 1.0),
        ("SEK", "Swedish Krona", "2", "G10", 1.1),
        ("NOK", "Norwegian Krone", "2", "G10", 0.9),
        ("CNY", "Chinese Yuan Renminbi", "2", "EM", 3.5),
        ("HKD", "Hong Kong Dollar", "2", "Developed", 1.5),
        ("SGD", "Singapore Dollar", "2", "Developed", 1.2),
        ("KRW", "South Korean Won", "0", "EM", 1.0),
        ("INR", "Indian Rupee", "2", "EM", 1.1),
        ("BRL", "Brazilian Real", "2", "EM", 0.8),
        ("MXN", "Mexican Peso", "2", "EM", 0.9),
        ("ZAR", "South African Rand", "2", "EM", 0.6),
        ("TWD", "New Taiwan Dollar", "2", "EM", 0.7),
        ("DKK", "Danish Krone", "2", "Developed", 0.5),
        ("PLN", "Polish Zloty", "2", "EM", 0.5),
        ("ILS", "Israeli New Shekel", "2", "Developed", 0.4),
        ("SAR", "Saudi Riyal", "2", "EM", 0.4),
        ("AED", "UAE Dirham", "2", "EM", 0.4),
        ("IDR", "Indonesian Rupiah", "2", "EM", 0.3),
        ("TRY", "Turkish Lira", "2", "EM", 0.3),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, name, minor, tier, w)| {
            entry(
                &[
                    ("code", code),
                    ("name", name),
                    ("minor_units", minor),
                    ("tier", tier),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "iso_currencies",
        "iso_standards",
        "ISO 4217 currencies with minor units, G10/EM tier, and BIS FX turnover weights.",
        "ISO 4217 / BIS Triennial Survey",
        &["code", "name", "minor_units", "tier"],
        entries,
    )
}

fn build_iso_mics() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, &str, &str, f64)] = &[
        ("XNYS", "New York Stock Exchange", "US", "USD", "NYSE", "Equities", 24.0),
        ("XNAS", "Nasdaq All Markets", "US", "USD", "NYSE", "Equities", 22.0),
        ("ARCX", "NYSE Arca", "US", "USD", "NYSE", "ETFs & Equities", 8.0),
        ("BATS", "Cboe BZX Exchange", "US", "USD", "NYSE", "Equities & Options", 5.0),
        ("XCME", "Chicago Mercantile Exchange", "US", "USD", "NYSE", "Futures & Rates", 7.0),
        ("XCBO", "Cboe Options Exchange", "US", "USD", "NYSE", "Options", 4.0),
        ("XLON", "London Stock Exchange", "GB", "GBP", "LSE", "Equities & Bonds", 9.0),
        ("IFEU", "ICE Futures Europe", "GB", "USD", "LSE", "Derivatives", 3.0),
        ("XETR", "Xetra (Deutsche Boerse)", "DE", "EUR", "EUREX", "Equities", 5.5),
        ("XEUR", "Eurex Deutschland", "DE", "EUR", "EUREX", "Futures & Options", 4.0),
        ("XPAR", "Euronext Paris", "FR", "EUR", "EUREX", "Equities", 3.5),
        ("XAMS", "Euronext Amsterdam", "NL", "EUR", "EUREX", "Equities", 2.0),
        ("XSWX", "SIX Swiss Exchange", "CH", "CHF", "EUREX", "Equities", 3.0),
        ("XTKS", "Tokyo Stock Exchange", "JP", "JPY", "TSE", "Equities", 7.0),
        ("XHKG", "Hong Kong Exchanges", "HK", "HKD", "TSE", "Equities", 4.5),
        ("XSES", "Singapore Exchange", "SG", "SGD", "TSE", "Equities & Futures", 2.0),
        ("XASX", "Australian Securities Exchange", "AU", "AUD", "TSE", "Equities", 2.5),
        ("XTSE", "Toronto Stock Exchange", "CA", "CAD", "NYSE", "Equities", 3.0),
        ("XSHG", "Shanghai Stock Exchange", "CN", "CNY", "TSE", "Equities", 3.0),
        ("XKRX", "Korea Exchange", "KR", "KRW", "TSE", "Equities", 2.0),
        ("XNSE", "National Stock Exchange of India", "IN", "INR", "TSE", "Equities", 2.5),
        ("BVMF", "B3 - Brasil Bolsa Balcao", "BR", "BRL", "NYSE", "Equities & Derivatives", 1.5),
        ("XOFF", "Off-Exchange / OTC", "US", "USD", "NYSE", "Fixed Income & FX", 10.0),
    ];
    let entries = ROWS
        .iter()
        .map(|&(mic, name, country, ccy, cal, focus, w)| {
            entry(
                &[
                    ("mic", mic),
                    ("name", name),
                    ("country", country),
                    ("currency", ccy),
                    ("calendar_id", cal),
                    ("asset_focus", focus),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "iso_mics",
        "iso_standards",
        "ISO 10383 Market Identifier Codes (MICs) mapped to country, currency, and CalendarRegistry venue.",
        "ISO 10383",
        &["mic", "name", "country", "currency", "calendar_id", "asset_focus"],
        entries,
    )
}

fn build_iso_cfi_codes() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, f64)] = &[
        ("ESVUFR", "Equities", "Equity", "Common / Ordinary voting shares, fully paid, registered", 32.0),
        ("EPNNFR", "Equities", "Equity", "Preferred / Preference non-voting shares", 4.0),
        ("EDSXFR", "Equities", "Equity", "Depository Receipts (ADR / GDR)", 5.0),
        ("CEOGEU", "Collective Investment", "ETF", "Exchange-Traded Fund (Open-End)", 14.0),
        ("CIOGEU", "Collective Investment", "Fund", "Standard Mutual Fund (Open-End)", 8.0),
        ("DBFTFR", "Debt", "Fixed Income", "Corporate Bond - Fixed Rate, Unsecured", 12.0),
        ("DBVTFR", "Debt", "Fixed Income", "Corporate Bond - Floating Rate Note (FRN)", 5.0),
        ("DTVUFR", "Debt", "Government Bond", "Sovereign / Treasury Bond - Fixed Rate", 12.0),
        ("DYZTXR", "Debt", "Money Market", "Treasury Bill / Zero-Coupon Commercial Paper", 6.0),
        ("DCFTFR", "Debt", "Fixed Income", "Convertible Corporate Bond", 2.0),
        ("FFICSX", "Futures", "Derivatives", "Financial Equity Index Future", 5.0),
        ("FFRCSX", "Futures", "Derivatives", "Interest Rate / Treasury Future", 5.0),
        ("OCASPS", "Options", "Derivatives", "Listed Call Option on Equity", 4.0),
        ("OPASPS", "Options", "Derivatives", "Listed Put Option on Equity", 4.0),
        ("SRCCSC", "Swaps", "Derivatives", "Interest Rate Swap (Fixed-to-Floating)", 3.0),
        ("IFXXXX", "Spot FX", "FX", "Foreign Exchange Spot / Forward Contract", 6.0),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, cat, ac, desc, w)| {
            entry(
                &[
                    ("code", code),
                    ("category", cat),
                    ("asset_class", ac),
                    ("description", desc),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "iso_cfi_codes",
        "iso_standards",
        "ISO 10962 Classification of Financial Instruments (CFI) 6-letter codes mapped to asset class.",
        "ISO 10962",
        &["code", "category", "asset_class", "description"],
        entries,
    )
}

fn build_iso_languages() -> StaticCorpus {
    const ROWS: &[(&str, &str, f64)] = &[
        ("en", "English", 42.0), ("zh", "Chinese", 10.0), ("es", "Spanish", 8.0),
        ("fr", "French", 6.5), ("de", "German", 6.5), ("ja", "Japanese", 6.0),
        ("pt", "Portuguese", 3.5), ("it", "Italian", 3.0), ("ko", "Korean", 2.5),
        ("nl", "Dutch", 2.0), ("sv", "Swedish", 1.5), ("hi", "Hindi", 2.5),
        ("ar", "Arabic", 2.5), ("pl", "Polish", 1.0), ("tr", "Turkish", 1.0),
        ("da", "Danish", 0.8), ("no", "Norwegian", 0.7), ("he", "Hebrew", 0.6),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, name, w)| entry(&[("code", code), ("name", name)], w))
        .collect();
    StaticCorpus::new(
        "iso_languages",
        "iso_standards",
        "ISO 639-1 language codes and names.",
        "ISO 639-1",
        &["code", "name"],
        entries,
    )
}

// ===========================================================================
// 3. Institutional Asset Management Reference Corpora (Public Market Data)
// ===========================================================================

fn build_gics_sectors() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, f64)] = &[
        ("45", "Information Technology", "Software & Semiconductors", 31.0),
        ("40", "Financials", "Banks, Asset Managers & Insurance", 13.5),
        ("35", "Health Care", "Pharmaceuticals & Biotech", 11.5),
        ("25", "Consumer Discretionary", "Retail, Autos & Media", 10.5),
        ("50", "Communication Services", "Interactive Media & Telecom", 9.0),
        ("20", "Industrials", "Aerospace, Machinery & Logistics", 8.5),
        ("30", "Consumer Staples", "Food, Beverage & Household", 6.0),
        ("10", "Energy", "Integrated Oil, Gas & Refining", 3.5),
        ("55", "Utilities", "Electric & Multi-Utilities", 2.4),
        ("60", "Real Estate", "REITs & Real Estate Management", 2.2),
        ("15", "Materials", "Chemicals, Metals & Mining", 2.0),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, name, group, w)| {
            entry(
                &[
                    ("code", code),
                    ("name", name),
                    ("industry_group", group),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "gics_sectors",
        "asset_management",
        "All 11 Global Industry Classification Standard (GICS) sectors with S&P 500 benchmark weights.",
        "GICS / S&P & MSCI Public Taxonomy",
        &["code", "name", "industry_group"],
        entries,
    )
}

fn build_companies() -> StaticCorpus {
    // (name, ticker, gics_sector, country, mic, currency, cusip6, market_cap_tier, weight)
    const ROWS: &[(&str, &str, &str, &str, &str, &str, &str, &str, f64)] = &[
        ("Apple Inc.", "AAPL", "Information Technology", "US", "XNAS", "USD", "037833", "Mega", 7.0),
        ("Microsoft Corporation", "MSFT", "Information Technology", "US", "XNAS", "USD", "594918", "Mega", 6.8),
        ("NVIDIA Corporation", "NVDA", "Information Technology", "US", "XNAS", "USD", "67066G", "Mega", 6.5),
        ("Alphabet Inc.", "GOOGL", "Communication Services", "US", "XNAS", "USD", "02079K", "Mega", 4.5),
        ("Amazon.com Inc.", "AMZN", "Consumer Discretionary", "US", "XNAS", "USD", "023135", "Mega", 4.2),
        ("Meta Platforms Inc.", "META", "Communication Services", "US", "XNAS", "USD", "30303M", "Mega", 2.8),
        ("Berkshire Hathaway Inc.", "BRK.B", "Financials", "US", "XNYS", "USD", "084670", "Mega", 2.2),
        ("Broadcom Inc.", "AVGO", "Information Technology", "US", "XNAS", "USD", "11135F", "Mega", 2.1),
        ("Eli Lilly and Company", "LLY", "Health Care", "US", "XNYS", "USD", "532457", "Mega", 2.0),
        ("JPMorgan Chase & Co.", "JPM", "Financials", "US", "XNYS", "USD", "46625H", "Mega", 2.2),
        ("Visa Inc.", "V", "Financials", "US", "XNYS", "USD", "92826C", "Large", 1.8),
        ("UnitedHealth Group Inc.", "UNH", "Health Care", "US", "XNYS", "USD", "91324P", "Large", 1.7),
        ("Exxon Mobil Corporation", "XOM", "Energy", "US", "XNYS", "USD", "30231G", "Large", 1.6),
        ("Mastercard Incorporated", "MA", "Financials", "US", "XNYS", "USD", "57636Q", "Large", 1.5),
        ("Costco Wholesale Corp.", "COST", "Consumer Staples", "US", "XNAS", "USD", "22160K", "Large", 1.4),
        ("Procter & Gamble Co.", "PG", "Consumer Staples", "US", "XNYS", "USD", "742718", "Large", 1.4),
        ("Johnson & Johnson", "JNJ", "Health Care", "US", "XNYS", "USD", "478160", "Large", 1.4),
        ("Home Depot Inc.", "HD", "Consumer Discretionary", "US", "XNYS", "USD", "437076", "Large", 1.4),
        ("Goldman Sachs Group Inc.", "GS", "Financials", "US", "XNYS", "USD", "38141G", "Large", 1.3),
        ("BlackRock Inc.", "BLK", "Financials", "US", "XNYS", "USD", "09247X", "Large", 1.3),
        ("Morgan Stanley", "MS", "Financials", "US", "XNYS", "USD", "617446", "Large", 1.2),
        ("Bank of America Corp.", "BAC", "Financials", "US", "XNYS", "USD", "060505", "Large", 1.4),
        ("Chevron Corporation", "CVX", "Energy", "US", "XNYS", "USD", "166764", "Large", 1.2),
        ("Caterpillar Inc.", "CAT", "Industrials", "US", "XNYS", "USD", "149123", "Large", 1.1),
        ("Salesforce Inc.", "CRM", "Information Technology", "US", "XNYS", "USD", "79466L", "Large", 1.1),
        ("Oracle Corporation", "ORCL", "Information Technology", "US", "XNYS", "USD", "68389X", "Large", 1.2),
        ("NextEra Energy Inc.", "NEE", "Utilities", "US", "XNYS", "USD", "65339F", "Large", 0.9),
        ("Prologis Inc.", "PLD", "Real Estate", "US", "XNYS", "USD", "74340W", "Large", 0.9),
        ("Linde plc", "LIN", "Materials", "IE", "XNAS", "USD", "G54950", "Large", 1.0),
        ("ASML Holding N.V.", "ASML", "Information Technology", "NL", "XAMS", "EUR", "N07059", "Mega", 1.6),
        ("LVMH Moet Hennessy", "MC", "Consumer Discretionary", "FR", "XPAR", "EUR", "F58485", "Mega", 1.4),
        ("SAP SE", "SAP", "Information Technology", "DE", "XETR", "EUR", "D66992", "Large", 1.3),
        ("Novo Nordisk A/S", "NOVO-B", "Health Care", "DK", "XETR", "DKK", "K72807", "Mega", 1.5),
        ("Nestle S.A.", "NESN", "Consumer Staples", "CH", "XSWX", "CHF", "H57312", "Large", 1.3),
        ("AstraZeneca PLC", "AZN", "Health Care", "GB", "XLON", "GBP", "G0593M", "Large", 1.3),
        ("HSBC Holdings plc", "HSBA", "Financials", "GB", "XLON", "GBP", "G4634U", "Large", 1.2),
        ("Shell plc", "SHEL", "Energy", "GB", "XLON", "GBP", "G80827", "Large", 1.2),
        ("Toyota Motor Corp.", "7203", "Consumer Discretionary", "JP", "XTKS", "JPY", "J92676", "Large", 1.4),
        ("Sony Group Corp.", "6758", "Consumer Discretionary", "JP", "XTKS", "JPY", "J76379", "Large", 1.1),
        ("Taiwan Semiconductor", "TSM", "Information Technology", "TW", "XNYS", "USD", "874039", "Mega", 2.0),
    ];
    let entries = ROWS
        .iter()
        .map(|&(name, ticker, sector, country, mic, ccy, cusip6, tier, w)| {
            entry(
                &[
                    ("name", name),
                    ("ticker", ticker),
                    ("gics_sector", sector),
                    ("country", country),
                    ("mic", mic),
                    ("currency", ccy),
                    ("issuer_cusip6", cusip6),
                    ("market_cap_tier", tier),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "companies",
        "asset_management",
        "Global public corporations across GICS sectors with primary ticker, MIC, ISO country/currency, and 6-char CUSIP issuer prefix.",
        "Public SEC / Exchange Listings",
        &[
            "name",
            "ticker",
            "gics_sector",
            "country",
            "mic",
            "currency",
            "issuer_cusip6",
            "market_cap_tier",
        ],
        entries,
    )
}

fn build_securities() -> StaticCorpus {
    // (ticker, name, asset_class, gics_sector, mic, currency, cfi_code, cusip_base8, isin_country, rating, ref_price, weight)
    const ROWS: &[(&str, &str, &str, &str, &str, &str, &str, &str, &str, &str, &str, f64)] = &[
        ("AAPL", "Apple Inc. Common Stock", "Equity", "Information Technology", "XNAS", "USD", "ESVUFR", "03783310", "US", "AA+", "225.00", 6.5),
        ("MSFT", "Microsoft Corp. Common Stock", "Equity", "Information Technology", "XNAS", "USD", "ESVUFR", "59491810", "US", "AAA", "430.00", 6.2),
        ("NVDA", "NVIDIA Corp. Common Stock", "Equity", "Information Technology", "XNAS", "USD", "ESVUFR", "67066G10", "US", "AA-", "135.00", 6.0),
        ("GOOGL", "Alphabet Inc. Class A", "Equity", "Communication Services", "XNAS", "USD", "ESVUFR", "02079K30", "US", "AA+", "178.00", 4.5),
        ("AMZN", "Amazon.com Inc. Common Stock", "Equity", "Consumer Discretionary", "XNAS", "USD", "ESVUFR", "02313510", "US", "AA", "205.00", 4.3),
        ("JPM", "JPMorgan Chase & Co. Common", "Equity", "Financials", "XNYS", "USD", "ESVUFR", "46625H10", "US", "A-", "235.00", 3.2),
        ("BLK", "BlackRock Inc. Common Stock", "Equity", "Financials", "XNYS", "USD", "ESVUFR", "09247X10", "US", "AA-", "980.00", 2.2),
        ("LLY", "Eli Lilly & Co. Common Stock", "Equity", "Health Care", "XNYS", "USD", "ESVUFR", "53245710", "US", "A+", "840.00", 2.4),
        ("XOM", "Exxon Mobil Corp. Common", "Equity", "Energy", "XNYS", "USD", "ESVUFR", "30231G10", "US", "AA-", "118.00", 2.0),
        ("BRK.B", "Berkshire Hathaway Class B", "Equity", "Financials", "XNYS", "USD", "ESVUFR", "08467070", "US", "AA", "460.00", 2.2),
        ("ASML", "ASML Holding N.V. Ordinary", "Equity", "Information Technology", "XAMS", "EUR", "ESVUFR", "N0705921", "NL", "A+", "710.00", 1.8),
        ("AZN", "AstraZeneca PLC Ordinary", "Equity", "Health Care", "XLON", "GBP", "ESVUFR", "G0593M10", "GB", "A", "112.00", 1.5),
        ("7203.T", "Toyota Motor Corp. Ordinary", "Equity", "Consumer Discretionary", "XTKS", "JPY", "ESVUFR", "J9267611", "JP", "A+", "2750.00", 1.6),
        ("SPY", "SPDR S&P 500 ETF Trust", "ETF", "Multi-Sector", "ARCX", "USD", "CEOGEU", "78462F10", "US", "NR", "590.00", 5.5),
        ("QQQ", "Invesco QQQ Trust Series 1", "ETF", "Information Technology", "XNAS", "USD", "CEOGEU", "46090E10", "US", "NR", "510.00", 4.0),
        ("AGG", "iShares Core US Aggregate Bond ETF", "ETF", "Fixed Income", "ARCX", "USD", "CEOGEU", "46428722", "US", "AA", "98.50", 3.5),
        ("HYG", "iShares iBoxx High Yield Corp ETF", "ETF", "Fixed Income", "ARCX", "USD", "CEOGEU", "46428851", "US", "BB-", "79.20", 2.5),
        ("EFA", "iShares MSCI EAFE ETF", "ETF", "Multi-Sector", "ARCX", "USD", "CEOGEU", "46428746", "US", "NR", "81.00", 2.2),
        ("EEM", "iShares MSCI Emerging Markets ETF", "ETF", "Multi-Sector", "ARCX", "USD", "CEOGEU", "46428723", "US", "NR", "44.50", 2.0),
        ("UST-2Y", "US Treasury Note 4.25% 2028", "Government Bond", "Sovereign", "XOFF", "USD", "DTVUFR", "91282C10", "US", "AA+", "99.85", 4.5),
        ("UST-5Y", "US Treasury Note 4.125% 2031", "Government Bond", "Sovereign", "XOFF", "USD", "DTVUFR", "91282C20", "US", "AA+", "99.40", 4.0),
        ("UST-10Y", "US Treasury Note 4.375% 2036", "Government Bond", "Sovereign", "XOFF", "USD", "DTVUFR", "91282C30", "US", "AA+", "100.25", 5.0),
        ("UST-30Y", "US Treasury Bond 4.625% 2056", "Government Bond", "Sovereign", "XOFF", "USD", "DTVUFR", "91281040", "US", "AA+", "98.90", 3.0),
        ("BUND-10Y", "Federal Republic of Germany 2.50% 2036", "Government Bond", "Sovereign", "XOFF", "EUR", "DTVUFR", "D2065810", "DE", "AAA", "101.10", 2.2),
        ("GILT-10Y", "UK Treasury Gilt 4.25% 2036", "Government Bond", "Sovereign", "XLON", "GBP", "DTVUFR", "G4521010", "GB", "AA", "99.15", 1.8),
        ("AAPL-5.1-33", "Apple Inc. 5.10% Senior Note 2033", "Fixed Income", "Information Technology", "XOFF", "USD", "DBFTFR", "037833EA", "US", "AA+", "102.40", 2.0),
        ("JPM-5.3-34", "JPMorgan Chase 5.35% Senior Note 2034", "Fixed Income", "Financials", "XOFF", "USD", "DBFTFR", "46647PDA", "US", "A-", "101.80", 2.2),
        ("GS-5.8-35", "Goldman Sachs 5.80% Sub Note 2035", "Fixed Income", "Financials", "XOFF", "USD", "DBFTFR", "38141GZA", "US", "BBB+", "100.60", 1.8),
        ("F-6.8-32", "Ford Motor Credit 6.80% Note 2032", "Fixed Income", "Consumer Discretionary", "XOFF", "USD", "DBFTFR", "345397CA", "US", "BB+", "101.20", 1.5),
        ("CCL-7.2-31", "Carnival Corp. 7.25% HY Note 2031", "Fixed Income", "Consumer Discretionary", "XOFF", "USD", "DBFTFR", "143658BA", "US", "B+", "103.10", 1.2),
        ("ESZ6", "E-mini S&P 500 Index Future", "Derivatives", "Multi-Sector", "XCME", "USD", "FFICSX", "12572Q10", "US", "NR", "5950.00", 3.5),
        ("TYZ6", "CBOT 10-Year US Treasury Note Future", "Derivatives", "Sovereign", "XCME", "USD", "FFRCSX", "12572Q20", "US", "NR", "110.50", 3.0),
        ("EURUSD", "EUR/USD Spot Foreign Exchange", "FX", "Currency", "XOFF", "USD", "IFXXXX", "99000110", "EU", "NR", "1.0850", 2.5),
        ("USDJPY", "USD/JPY Spot Foreign Exchange", "FX", "Currency", "XOFF", "JPY", "IFXXXX", "99000210", "JP", "NR", "152.40", 2.0),
        ("GBPUSD", "GBP/USD Spot Foreign Exchange", "FX", "Currency", "XOFF", "USD", "IFXXXX", "99000310", "GB", "NR", "1.2720", 1.8),
    ];
    let entries = ROWS
        .iter()
        .map(
            |&(ticker, name, ac, sector, mic, ccy, cfi, cusip8, isin_cc, rating, ref_price, w)| {
                let cusip = crate::pattern::CheckDigitAlg::CusipMod10
                    .append_check_digit(cusip8)
                    .unwrap_or_else(|_| format!("{cusip8}0"));
                let isin = crate::pattern::generate_isin(
                    &mut CellRng::from_seed(1),
                    isin_cc,
                    Some(&cusip),
                );
                entry(
                    &[
                        ("ticker", ticker),
                        ("name", name),
                        ("asset_class", ac),
                        ("gics_sector", sector),
                        ("mic", mic),
                        ("currency", ccy),
                        ("cfi_code", cfi),
                        ("cusip", &cusip),
                        ("isin", &isin),
                        ("rating", rating),
                        ("ref_price", ref_price),
                    ],
                    w,
                )
            },
        )
        .collect();
    StaticCorpus::new(
        "securities",
        "asset_management",
        "Multi-asset benchmark securities (Equities, ETFs, US Treasuries, Bunds, Gilts, IG/HY Corporate Bonds, Futures, FX) with valid CUSIP, ISIN, ISO CFI, MIC, and credit ratings.",
        "Public Benchmark Reference Data (CUSIP/ISIN/ISO 10962/10383)",
        &[
            "ticker",
            "name",
            "asset_class",
            "gics_sector",
            "mic",
            "currency",
            "cfi_code",
            "cusip",
            "isin",
            "rating",
            "ref_price",
        ],
        entries,
    )
}

fn build_market_indexes() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, &str, &str, &str, &str, f64)] = &[
        ("SPX", "S&P 500 Index", "S&P Dow Jones", "Equity", "US", "USD", "500", "5900.0", 18.0),
        ("NDX", "Nasdaq-100 Index", "Nasdaq", "Equity", "US", "USD", "100", "20800.0", 10.0),
        ("RUT", "Russell 2000 Index", "FTSE Russell", "Equity", "US", "USD", "2000", "2250.0", 7.0),
        ("RUI", "Russell 1000 Index", "FTSE Russell", "Equity", "US", "USD", "1000", "3240.0", 6.0),
        ("DJI", "Dow Jones Industrial Average", "S&P Dow Jones", "Equity", "US", "USD", "30", "43200.0", 5.0),
        ("SP400", "S&P MidCap 400 Index", "S&P Dow Jones", "Equity", "US", "USD", "400", "3180.0", 3.5),
        ("MSCI_WORLD", "MSCI World Index", "MSCI", "Equity", "Global DM", "USD", "1400", "3720.0", 9.0),
        ("MSCI_ACWI", "MSCI All Country World Index", "MSCI", "Equity", "Global", "USD", "2700", "855.0", 8.0),
        ("MSCI_EAFE", "MSCI EAFE Index", "MSCI", "Equity", "Developed ex-US", "USD", "750", "2410.0", 6.5),
        ("MSCI_EM", "MSCI Emerging Markets Index", "MSCI", "Equity", "Emerging", "USD", "1300", "1120.0", 6.0),
        ("SX5E", "EURO STOXX 50 Index", "STOXX", "Equity", "Eurozone", "EUR", "50", "4950.0", 4.5),
        ("UKX", "FTSE 100 Index", "FTSE Russell", "Equity", "UK", "GBP", "100", "8280.0", 4.0),
        ("NKY", "Nikkei 225 Index", "Nikkei", "Equity", "Japan", "JPY", "225", "39100.0", 4.0),
        ("HSI", "Hang Seng Index", "Hang Seng", "Equity", "Hong Kong", "HKD", "82", "20200.0", 2.5),
        ("LBUSTRUU", "Bloomberg US Aggregate Bond Index", "Bloomberg", "Fixed Income", "US", "USD", "13500", "2210.0", 12.0),
        ("LF98TRUU", "Bloomberg US Corporate High Yield", "Bloomberg", "Fixed Income", "US", "USD", "1950", "2680.0", 6.0),
        ("LEGATRUU", "Bloomberg Global Aggregate Bond", "Bloomberg", "Fixed Income", "Global", "USD", "30000", "475.0", 7.0),
        ("FTSE_WGBI", "FTSE World Government Bond Index", "FTSE Russell", "Fixed Income", "Global", "USD", "1250", "910.0", 4.5),
        ("JP_EMBI", "J.P. Morgan EMBI Global Diversified", "J.P. Morgan", "Fixed Income", "Emerging", "USD", "950", "980.0", 3.5),
        ("VIX", "Cboe Volatility Index", "Cboe", "Volatility", "US", "USD", "1", "16.5", 4.0),
        ("SPGSCI", "S&P GSCI Commodity Index", "S&P Dow Jones", "Commodities", "Global", "USD", "24", "550.0", 2.5),
        ("SOFR_3M", "CME Term SOFR 3-Month Reference", "CME", "Rates", "US", "USD", "1", "4.35", 4.5),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, name, provider, ac, region, ccy, count, level, w)| {
            entry(
                &[
                    ("code", code),
                    ("name", name),
                    ("provider", provider),
                    ("asset_class", ac),
                    ("region", region),
                    ("currency", ccy),
                    ("constituent_count", count),
                    ("base_level", level),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "market_indexes",
        "asset_management",
        "Major global equity, fixed income, rates, volatility, and commodity benchmarks (S&P 500, MSCI, FTSE Russell, Bloomberg Agg, VIX).",
        "Public Benchmark Index Identifiers",
        &[
            "code",
            "name",
            "provider",
            "asset_class",
            "region",
            "currency",
            "constituent_count",
            "base_level",
        ],
        entries,
    )
}

fn build_credit_ratings() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, &str, &str, f64)] = &[
        ("AAA", "Aaa", "AAA", "IG", "1", "25", 4.0),
        ("AA+", "Aa1", "AA+", "IG", "2", "35", 4.5),
        ("AA", "Aa2", "AA", "IG", "3", "45", 5.5),
        ("AA-", "Aa3", "AA-", "IG", "4", "55", 6.5),
        ("A+", "A1", "A+", "IG", "5", "70", 9.0),
        ("A", "A2", "A", "IG", "6", "85", 11.0),
        ("A-", "A3", "A-", "IG", "7", "100", 12.0),
        ("BBB+", "Baa1", "BBB+", "IG", "8", "125", 13.0),
        ("BBB", "Baa2", "BBB", "IG", "9", "145", 13.5),
        ("BBB-", "Baa3", "BBB-", "IG", "10", "175", 10.0),
        ("BB+", "Ba1", "BB+", "HY", "11", "235", 5.0),
        ("BB", "Ba2", "BB", "HY", "12", "275", 4.5),
        ("BB-", "Ba3", "BB-", "HY", "13", "320", 4.0),
        ("B+", "B1", "B+", "HY", "14", "390", 3.5),
        ("B", "B2", "B", "HY", "15", "450", 3.0),
        ("B-", "B3", "B-", "HY", "16", "540", 2.0),
        ("CCC+", "Caa1", "CCC+", "HY", "17", "750", 1.2),
        ("CCC", "Caa2", "CCC", "HY", "18", "950", 0.8),
        ("CC", "Ca", "CC", "Distressed", "20", "1400", 0.3),
        ("D", "C", "D", "Default", "22", "2500", 0.2),
    ];
    let entries = ROWS
        .iter()
        .map(|&(sp, moodys, fitch, tier, score, bps, w)| {
            entry(
                &[
                    ("sp", sp),
                    ("moodys", moodys),
                    ("fitch", fitch),
                    ("tier", tier),
                    ("score", score),
                    ("spread_bps", bps),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "credit_ratings",
        "asset_management",
        "Aligned S&P, Moody's, and Fitch credit rating scale with IG/HY tier, numeric score, and indicative OAS spread bps.",
        "S&P / Moody's / Fitch Public Scale",
        &["sp", "moodys", "fitch", "tier", "score", "spread_bps"],
        entries,
    )
}

fn build_custodians_brokers() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, f64)] = &[
        ("BNY Mellon", "IRVTUS3N", "Custodian", "US", 14.0),
        ("State Street Bank", "SBOSUS33", "Custodian", "US", 14.0),
        ("JPMorgan Securities Services", "CHASUS33", "Custodian", "US", 13.0),
        ("Citibank Custody", "CITIUS33", "Custodian", "US", 10.0),
        ("Northern Trust", "CNORUS44", "Custodian", "US", 9.0),
        ("Goldman Sachs Execution", "GSCMUS33", "Executing Broker", "US", 10.0),
        ("Morgan Stanley Prime", "MSNYUS33", "Prime Broker", "US", 10.0),
        ("BofA Securities", "BOFAUS3N", "Executing Broker", "US", 8.0),
        ("UBS Investment Bank", "UBSWCHZH", "Prime Broker", "CH", 7.0),
        ("Barclays Capital", "BARCGB22", "Executing Broker", "GB", 7.0),
        ("BNP Paribas Securities Services", "PARBFRPP", "Custodian", "FR", 6.0),
        ("HSBC Securities Services", "MIDLGB22", "Custodian", "GB", 6.0),
        ("Deutsche Bank Global Custody", "DEUTDEFF", "Custodian", "DE", 5.0),
        ("Nomura Securities", "NMRSJPJT", "Executing Broker", "JP", 5.0),
        ("DTCC / NSCC", "DTCYUS33", "Clearing House", "US", 6.0),
        ("Euroclear Bank", "MGTCBEBE", "ICSD", "BE", 5.0),
        ("Clearstream Banking", "CEDELULL", "ICSD", "LU", 4.0),
        ("LCH Limited", "LCHLGB2L", "CCP", "GB", 4.0),
    ];
    let entries = ROWS
        .iter()
        .map(|&(name, bic, role, country, w)| {
            entry(
                &[
                    ("name", name),
                    ("bic", bic),
                    ("role", role),
                    ("country", country),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "custodians_brokers",
        "asset_management",
        "Global custodians, executing/prime brokers, ICSDs, and CCPs with ISO 9362 BIC codes.",
        "ISO 9362 BIC / Public Market Infrastructure",
        &["name", "bic", "role", "country"],
        entries,
    )
}

fn build_fund_strategies() -> StaticCorpus {
    const ROWS: &[(&str, &str, &str, &str, &str, &str, f64)] = &[
        ("US_LC_CORE", "US Large Cap Core Equity", "Equity", "SPX", "35", "Daily", 16.0),
        ("US_LC_GROWTH", "US Large Cap Growth", "Equity", "NDX", "45", "Daily", 12.0),
        ("US_SC_VALUE", "US Small Cap Value", "Equity", "RUT", "65", "Daily", 8.0),
        ("GLB_EQ_ACTIVE", "Global Active Equity", "Equity", "MSCI_ACWI", "55", "Daily", 11.0),
        ("INTL_EAFE", "International Developed Equity", "Equity", "MSCI_EAFE", "50", "Daily", 9.0),
        ("EM_EQUITY", "Emerging Markets Equity", "Equity", "MSCI_EM", "75", "Daily", 7.0),
        ("CORE_FI", "US Core Fixed Income", "Fixed Income", "LBUSTRUU", "28", "Daily", 14.0),
        ("CORE_PLUS_FI", "Core Plus Multi-Sector Credit", "Fixed Income", "LBUSTRUU", "38", "Daily", 10.0),
        ("US_HY_CREDIT", "US High Yield Credit", "Fixed Income", "LF98TRUU", "52", "Daily", 8.0),
        ("GLB_AGG_FI", "Global Aggregate Fixed Income", "Fixed Income", "LEGATRUU", "32", "Daily", 7.0),
        ("MULTI_ASSET_6040", "Multi-Asset 60/40 Balanced", "Multi-Asset", "SPX", "42", "Daily", 10.0),
        ("LDI_DURATION", "Liability-Driven Investing (LDI)", "Fixed Income", "LBUSTRUU", "25", "Weekly", 6.0),
        ("QUANT_STATARB", "Quantitative Equity Market Neutral", "Alternatives", "SOFR_3M", "125", "Monthly", 5.0),
        ("PRIV_CREDIT", "Direct Lending & Private Credit", "Private Markets", "SOFR_3M", "150", "Quarterly", 6.0),
    ];
    let entries = ROWS
        .iter()
        .map(|&(code, name, ac, bench, fee, liq, w)| {
            entry(
                &[
                    ("code", code),
                    ("name", name),
                    ("asset_class", ac),
                    ("benchmark_index", bench),
                    ("fee_bps", fee),
                    ("liquidity", liq),
                ],
                w,
            )
        })
        .collect();
    StaticCorpus::new(
        "fund_strategies",
        "asset_management",
        "Institutional asset management mandate strategies mapped to asset class, benchmark index, fee schedule, and liquidity.",
        "Institutional Asset Management Taxonomy",
        &["code", "name", "asset_class", "benchmark_index", "fee_bps", "liquidity"],
        entries,
    )
}
