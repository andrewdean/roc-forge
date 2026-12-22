//! Constructive regex/template pattern bytecode compiler & financial identifier
//! check-digit algorithms + validators (CUSIP, ISIN, SEDOL, LEI, Luhn, US ZIP).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::prng::CellRng;

/// Supported built-in constructive check-digit algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckDigitAlg {
    /// ANSI X9.6 / CUSIP Mod-10 double-add-double check digit (input: 8 chars -> output: 9 chars).
    CusipMod10,
    /// ISO 6166 ISIN Luhn Mod-10 over expanded digits (input: 11 chars `[A-Z]{2}[0-9A-Z]{9}` -> 12 chars).
    IsinMod10,
    /// UK SEDOL weighted Mod-10 `[1,3,1,7,3,9]` (input: 6 chars -> 7 chars).
    SedolMod10,
    /// ISO 17442 LEI ISO-7064 Mod 97-10 2-digit checksum (input: 18 chars -> 20 chars).
    LeiMod97,
    /// ISO/IEC 7812 Luhn Mod-10 digit (input: N ASCII digits -> N+1 digits).
    LuhnMod10,
}

impl CheckDigitAlg {
    /// Parses a canonical algorithm identifier string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cusip" | "cusip_mod10" | "mod10_cusip" => Some(Self::CusipMod10),
            "isin" | "isin_mod10" | "mod10_isin" => Some(Self::IsinMod10),
            "sedol" | "sedol_mod10" | "mod10_sedol" => Some(Self::SedolMod10),
            "lei" | "lei_mod97" | "mod97_lei" => Some(Self::LeiMod97),
            "luhn" | "luhn_mod10" => Some(Self::LuhnMod10),
            _ => None,
        }
    }

    /// Computes the check digit(s) for `base` and returns `base + check`.
    pub fn append_check_digit(self, base: &str) -> Result<String, String> {
        match self {
            Self::CusipMod10 => Ok(format!("{base}{}", compute_cusip_check_digit(base)?)),
            Self::IsinMod10 => Ok(format!("{base}{}", compute_isin_check_digit(base)?)),
            Self::SedolMod10 => Ok(format!("{base}{}", compute_sedol_check_digit(base)?)),
            Self::LeiMod97 => Ok(format!("{base}{}", compute_lei_check_digits(base)?)),
            Self::LuhnMod10 => Ok(format!("{base}{}", compute_luhn_check_digit(base)?)),
        }
    }

    /// Validates a complete identifier including its check digit(s).
    #[must_use]
    pub fn validate(self, value: &str) -> bool {
        match self {
            Self::CusipMod10 => validate_cusip(value),
            Self::IsinMod10 => validate_isin(value),
            Self::SedolMod10 => validate_sedol(value),
            Self::LeiMod97 => validate_lei(value),
            Self::LuhnMod10 => validate_luhn(value),
        }
    }
}

// ---------------------------------------------------------------------------
// Financial Identifier Check-Digit Algorithms & Validators
// ---------------------------------------------------------------------------

const fn cusip_char_value(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'A'..=b'Z' => Some((b - b'A') as u32 + 10),
        b'*' => Some(36),
        b'@' => Some(37),
        b'#' => Some(38),
        _ => None,
    }
}

/// Computes the 9th CUSIP Mod-10 double-add-double check digit for an 8-character base.
pub fn compute_cusip_check_digit(base8: &str) -> Result<char, String> {
    let bytes = base8.as_bytes();
    if bytes.len() != 8 {
        return Err(format!("CUSIP base must be 8 characters, got {}", bytes.len()));
    }
    let mut sum: u32 = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let mut v = cusip_char_value(b)
            .ok_or_else(|| format!("invalid CUSIP character `{}`", b as char))?;
        if i % 2 == 1 {
            v *= 2;
        }
        sum += (v / 10) + (v % 10);
    }
    let check = (10 - (sum % 10)) % 10;
    Ok(char::from(b'0' + u8::try_from(check).unwrap_or(0)))
}

/// Validates a 9-character CUSIP (charset + Mod-10 check digit).
#[must_use]
pub fn validate_cusip(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 9 || !bytes[8].is_ascii_digit() {
        return false;
    }
    compute_cusip_check_digit(&s[..8]).is_ok_and(|c| c == bytes[8] as char)
}

/// Computes the 12th ISIN check digit (ISO 6166 Luhn Mod-10 over letter-expanded digits).
pub fn compute_isin_check_digit(base11: &str) -> Result<char, String> {
    let bytes = base11.as_bytes();
    if bytes.len() != 11 {
        return Err(format!("ISIN base must be 11 characters, got {}", bytes.len()));
    }
    if !bytes[0].is_ascii_uppercase() || !bytes[1].is_ascii_uppercase() {
        return Err("ISIN must start with 2 uppercase ISO-3166 country letters".to_owned());
    }
    let mut digits = Vec::with_capacity(22);
    for &b in bytes {
        match b {
            b'0'..=b'9' => digits.push(u32::from(b - b'0')),
            b'A'..=b'Z' => {
                let v = u32::from(b - b'A') + 10;
                digits.push(v / 10);
                digits.push(v % 10);
            }
            _ => return Err(format!("invalid ISIN character `{}`", b as char)),
        }
    }
    // Right-to-left doubling starting with the rightmost payload digit (which sits left of check digit)
    let mut sum: u32 = 0;
    for (idx, &d) in digits.iter().rev().enumerate() {
        let mut v = d;
        if idx % 2 == 0 {
            v *= 2;
        }
        sum += (v / 10) + (v % 10);
    }
    let check = (10 - (sum % 10)) % 10;
    Ok(char::from(b'0' + u8::try_from(check).unwrap_or(0)))
}

/// Validates a 12-character ISO 6166 ISIN.
#[must_use]
pub fn validate_isin(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 12 || !bytes[11].is_ascii_digit() {
        return false;
    }
    compute_isin_check_digit(&s[..11]).is_ok_and(|c| c == bytes[11] as char)
}

/// Computes the 7th SEDOL check digit (weights `[1, 3, 1, 7, 3, 9]`, vowels forbidden).
pub fn compute_sedol_check_digit(base6: &str) -> Result<char, String> {
    const WEIGHTS: [u32; 6] = [1, 3, 1, 7, 3, 9];
    let bytes = base6.as_bytes();
    if bytes.len() != 6 {
        return Err(format!("SEDOL base must be 6 characters, got {}", bytes.len()));
    }
    let mut sum: u32 = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b'A' | b'E' | b'I' | b'O' | b'U') {
            return Err(format!("SEDOL forbids vowels, found `{}`", b as char));
        }
        let v = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'B'..=b'Z' => u32::from(b - b'A') + 10,
            _ => return Err(format!("invalid SEDOL character `{}`", b as char)),
        };
        sum += v * WEIGHTS[i];
    }
    let check = (10 - (sum % 10)) % 10;
    Ok(char::from(b'0' + u8::try_from(check).unwrap_or(0)))
}

/// Validates a 7-character UK SEDOL.
#[must_use]
pub fn validate_sedol(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 7 || !bytes[6].is_ascii_digit() {
        return false;
    }
    compute_sedol_check_digit(&s[..6]).is_ok_and(|c| c == bytes[6] as char)
}

/// Computes the 2-digit ISO 7064 Mod 97-10 check digits for an 18-character LEI prefix.
pub fn compute_lei_check_digits(base18: &str) -> Result<String, String> {
    let bytes = base18.as_bytes();
    if bytes.len() != 18 {
        return Err(format!("LEI base must be 18 characters, got {}", bytes.len()));
    }
    let mut rem: u32 = 0;
    for &b in bytes {
        match b {
            b'0'..=b'9' => {
                rem = (rem * 10 + u32::from(b - b'0')) % 97;
            }
            b'A'..=b'Z' => {
                let v = u32::from(b - b'A') + 10;
                rem = (rem * 100 + v) % 97;
            }
            _ => return Err(format!("invalid LEI character `{}`", b as char)),
        }
    }
    // Append "00" -> * 100 mod 97
    rem = (rem * 100) % 97;
    let check = 98 - rem;
    Ok(format!("{check:02}"))
}

/// Validates a 20-character ISO 17442 LEI.
#[must_use]
pub fn validate_lei(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 20 || !bytes[18].is_ascii_digit() || !bytes[19].is_ascii_digit() {
        return false;
    }
    let mut rem: u32 = 0;
    for &b in bytes {
        match b {
            b'0'..=b'9' => rem = (rem * 10 + u32::from(b - b'0')) % 97,
            b'A'..=b'Z' => rem = (rem * 100 + u32::from(b - b'A') + 10) % 97,
            _ => return false,
        }
    }
    rem == 1
}

/// Computes the Luhn Mod-10 check digit for an ASCII digit payload.
pub fn compute_luhn_check_digit(base_digits: &str) -> Result<char, String> {
    if base_digits.is_empty() {
        return Err("Luhn base must be non-empty".to_owned());
    }
    let mut sum: u32 = 0;
    for (idx, &b) in base_digits.as_bytes().iter().rev().enumerate() {
        if !b.is_ascii_digit() {
            return Err(format!("Luhn base requires ASCII digits, found `{}`", b as char));
        }
        let mut d = u32::from(b - b'0');
        if idx % 2 == 0 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    let check = (10 - (sum % 10)) % 10;
    Ok(char::from(b'0' + u8::try_from(check).unwrap_or(0)))
}

/// Validates a Luhn Mod-10 digit string.
#[must_use]
pub fn validate_luhn(s: &str) -> bool {
    if s.len() < 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    compute_luhn_check_digit(&s[..s.len() - 1]).is_ok_and(|c| s.ends_with(c))
}

/// Validates a 5-digit US ZIP code (or 9-digit ZIP+4 `#####-####`) excluding reserved codes.
#[must_use]
pub fn validate_us_zip(s: &str) -> bool {
    let b = s.as_bytes();
    let five = if b.len() == 5 && b.iter().all(u8::is_ascii_digit) {
        s
    } else if b.len() == 10
        && b[5] == b'-'
        && b[..5].iter().all(u8::is_ascii_digit)
        && b[6..].iter().all(u8::is_ascii_digit)
    {
        &s[..5]
    } else {
        return false;
    };
    !matches!(five, "00000" | "99999") && five.parse::<u32>().is_ok_and(|n| (501..=99950).contains(&n))
}

// ---------------------------------------------------------------------------
// Constructive Regex/Template Pattern Bytecode Compiler (Zero Backtracking)
// ---------------------------------------------------------------------------

/// One compiled instruction in a constructive [`PatternProgram`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PatternOp {
    Literal(String),
    CharPool(Vec<char>),
    Repeat {
        inner: Box<PatternOp>,
        min: usize,
        max: usize,
    },
    Alt(Vec<PatternProgram>),
}

/// Compiled constructive pattern program that generates matching strings in O(len) time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternProgram {
    pub ops: Vec<PatternOp>,
}

impl PatternProgram {
    /// Compiles a deterministic regex/template pattern string into bytecode.
    ///
    /// Supported syntax:
    /// - Literals & escapes (`\d`, `\w`, `\u` uppercase, `\l` lowercase, `\x` hex, `\\`, `\[`, `\(`)
    /// - Character classes `[0-9]`, `[A-Z0-9]`, `[B-DF-HJ-NP-TV-Z]`
    /// - Quantifiers `{n}`, `{m,n}`, `?`
    /// - Non-capturing alternation groups `(BUY|SELL|HOLD)` and optional groups `(-[0-9]{4})?`
    pub fn compile(pattern: &str) -> Result<Self, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let (prog, pos) = parse_seq(&chars, 0, false)?;
        if pos != chars.len() {
            return Err(format!("unexpected trailing pattern token at offset {pos} in `{pattern}`"));
        }
        Ok(prog)
    }

    /// Generates a deterministic string conforming to this pattern program.
    #[must_use]
    pub fn generate(&self, rng: &mut CellRng) -> String {
        let mut out = String::with_capacity(self.ops.len() * 4);
        self.write_into(rng, &mut out);
        out
    }

    fn write_into(&self, rng: &mut CellRng, out: &mut String) {
        for op in &self.ops {
            emit_op(op, rng, out);
        }
    }
}

fn emit_op(op: &PatternOp, rng: &mut CellRng, out: &mut String) {
    match op {
        PatternOp::Literal(s) => out.push_str(s),
        PatternOp::CharPool(pool) => {
            if !pool.is_empty() {
                out.push(pool[rng.next_usize(pool.len())]);
            }
        }
        PatternOp::Repeat { inner, min, max } => {
            let count = if min == max {
                *min
            } else {
                *min + rng.next_usize(max.saturating_sub(*min) + 1)
            };
            for _ in 0..count {
                emit_op(inner, rng, out);
            }
        }
        PatternOp::Alt(branches) => {
            if !branches.is_empty() {
                let idx = rng.next_usize(branches.len());
                branches[idx].write_into(rng, out);
            }
        }
    }
}

fn parse_seq(chars: &[char], mut i: usize, stop_at_rparen: bool) -> Result<(PatternProgram, usize), String> {
    let mut branches: Vec<Vec<PatternOp>> = vec![Vec::new()];

    while i < chars.len() {
        let ch = chars[i];
        if stop_at_rparen && ch == ')' {
            break;
        }
        if ch == '|' {
            branches.push(Vec::new());
            i += 1;
            continue;
        }

        let (atom, next_i) = match ch {
            '[' => parse_char_class(chars, i + 1)?,
            '(' => {
                let (inner, end_i) = parse_seq(chars, i + 1, true)?;
                if end_i >= chars.len() || chars[end_i] != ')' {
                    return Err("unclosed `(` in pattern".to_owned());
                }
                let op = if inner.ops.len() == 1 {
                    inner.ops.into_iter().next().unwrap_or_else(|| PatternOp::Literal(String::new()))
                } else {
                    PatternOp::Alt(vec![inner])
                };
                (op, end_i + 1)
            }
            '\\' => parse_escape(chars, i + 1)?,
            '^' | '$' => {
                // Anchors are ignored during constructive synthesis
                i += 1;
                continue;
            }
            lit => (PatternOp::Literal(lit.to_string()), i + 1),
        };
        i = next_i;

        // Optional quantifier `{n}`, `{m,n}`, or `?`
        let op = if i < chars.len() && chars[i] == '{' {
            let (min, max, q_end) = parse_quantifier(chars, i + 1)?;
            i = q_end;
            PatternOp::Repeat {
                inner: Box::new(atom),
                min,
                max,
            }
        } else if i < chars.len() && chars[i] == '?' {
            i += 1;
            PatternOp::Repeat {
                inner: Box::new(atom),
                min: 0,
                max: 1,
            }
        } else {
            atom
        };

        if let Some(cur) = branches.last_mut() {
            cur.push(op);
        }
    }

    if branches.len() == 1 {
        let ops = branches.into_iter().next().unwrap_or_default();
        Ok((PatternProgram { ops }, i))
    } else {
        let progs = branches
            .into_iter()
            .map(|ops| PatternProgram { ops })
            .collect();
        Ok((
            PatternProgram {
                ops: vec![PatternOp::Alt(progs)],
            },
            i,
        ))
    }
}

fn parse_escape(chars: &[char], i: usize) -> Result<(PatternOp, usize), String> {
    let Some(&esc) = chars.get(i) else {
        return Err("dangling `\\` at end of pattern".to_owned());
    };
    let op = match esc {
        'd' => PatternOp::CharPool(('0'..='9').collect()),
        'u' => PatternOp::CharPool(('A'..='Z').collect()),
        'l' => PatternOp::CharPool(('a'..='z').collect()),
        'x' => PatternOp::CharPool("0123456789ABCDEF".chars().collect()),
        'w' => PatternOp::CharPool(
            ('0'..='9')
                .chain('A'..='Z')
                .chain('a'..='z')
                .collect(),
        ),
        other => PatternOp::Literal(other.to_string()),
    };
    Ok((op, i + 1))
}

fn parse_char_class(chars: &[char], mut i: usize) -> Result<(PatternOp, usize), String> {
    let mut pool = Vec::new();
    while i < chars.len() && chars[i] != ']' {
        let start = if chars[i] == '\\' {
            i += 1;
            *chars
                .get(i)
                .ok_or_else(|| "unterminated escape in `[...]`".to_owned())?
        } else {
            chars[i]
        };
        if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
            let end = chars[i + 2];
            if start <= end {
                pool.extend(start..=end);
            }
            i += 3;
        } else {
            pool.push(start);
            i += 1;
        }
    }
    if i >= chars.len() || chars[i] != ']' {
        return Err("unclosed `[` character class in pattern".to_owned());
    }
    if pool.is_empty() {
        return Err("empty `[]` character class in pattern".to_owned());
    }
    Ok((PatternOp::CharPool(pool), i + 1))
}

fn parse_quantifier(chars: &[char], mut i: usize) -> Result<(usize, usize, usize), String> {
    let start = i;
    while i < chars.len() && chars[i] != '}' {
        i += 1;
    }
    if i >= chars.len() {
        return Err("unclosed `{` quantifier in pattern".to_owned());
    }
    let inner: String = chars[start..i].iter().collect();
    let (min, max) = if let Some((a, b)) = inner.split_once(',') {
        let min = a
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid quantifier min `{a}`"))?;
        let max = b
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid quantifier max `{b}`"))?;
        if max < min || max > 256 {
            return Err(format!("invalid quantifier range {{{min},{max}}}"));
        }
        (min, max)
    } else {
        let n = inner
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid quantifier `{inner}`"))?;
        if n > 256 {
            return Err(format!("quantifier {{{n}}} exceeds safety cap 256"));
        }
        (n, n)
    };
    Ok((min, max, i + 1))
}

/// Generates a deterministic constructive CUSIP (9 chars, valid Mod-10 check digit).
#[must_use]
pub fn generate_cusip(rng: &mut CellRng, issuer_prefix: Option<&str>) -> String {
    const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const DIGITS: &[u8] = b"0123456789";
    let mut base = String::with_capacity(8);
    if let Some(pref) = issuer_prefix {
        for b in pref.bytes().take(6) {
            if b.is_ascii_alphanumeric() {
                base.push(b.to_ascii_uppercase() as char);
            }
        }
    }
    while base.len() < 3 {
        base.push(DIGITS[rng.next_usize(DIGITS.len())] as char);
    }
    while base.len() < 6 {
        base.push(ALNUM[rng.next_usize(ALNUM.len())] as char);
    }
    while base.len() < 8 {
        base.push(DIGITS[rng.next_usize(DIGITS.len())] as char);
    }
    let check = compute_cusip_check_digit(&base).unwrap_or('0');
    base.push(check);
    base
}

/// Generates a deterministic constructive ISIN (12 chars: `country[2]` + 9-char NSIN + Mod-10 check).
#[must_use]
pub fn generate_isin(rng: &mut CellRng, country_code: &str, cusip_or_nsin: Option<&str>) -> String {
    let cc = if country_code.len() == 2 && country_code.bytes().all(|b| b.is_ascii_alphabetic()) {
        country_code.to_ascii_uppercase()
    } else {
        "US".to_owned()
    };
    let nsin = match cusip_or_nsin {
        Some(s) if s.len() == 9 && s.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            s.to_ascii_uppercase()
        }
        _ => generate_cusip(rng, None),
    };
    let base11 = format!("{cc}{nsin}");
    let check = compute_isin_check_digit(&base11).unwrap_or('0');
    format!("{base11}{check}")
}

/// Generates a deterministic constructive UK SEDOL (7 chars, no vowels, valid weighted Mod-10).
#[must_use]
pub fn generate_sedol(rng: &mut CellRng) -> String {
    const SEDOL_CHARS: &[u8] = b"0123456789BCDFGHJKLMNPQRSTVWXYZ";
    let mut base6 = String::with_capacity(6);
    // Start with a consonant or digit (modern SEDOLs typically begin with B)
    base6.push(SEDOL_CHARS[10 + rng.next_usize(SEDOL_CHARS.len() - 10)] as char);
    for _ in 1..6 {
        base6.push(SEDOL_CHARS[rng.next_usize(SEDOL_CHARS.len())] as char);
    }
    let check = compute_sedol_check_digit(&base6).unwrap_or('0');
    base6.push(check);
    base6
}

/// Generates a deterministic constructive 20-character ISO 17442 LEI (valid ISO 7064 Mod 97-10).
#[must_use]
pub fn generate_lei(rng: &mut CellRng) -> String {
    const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const DIGITS: &[u8] = b"0123456789";
    let mut base18 = String::with_capacity(18);
    // 4-char LOU prefix + "00" reserved + 12-char entity ID
    for _ in 0..4 {
        base18.push(DIGITS[rng.next_usize(DIGITS.len())] as char);
    }
    base18.push_str("00");
    for _ in 0..12 {
        base18.push(ALNUM[rng.next_usize(ALNUM.len())] as char);
    }
    let check = compute_lei_check_digits(&base18).unwrap_or_else(|_| "01".to_owned());
    format!("{base18}{check}")
}

/// Generates a deterministic constructive Luhn-valid numeric identifier of `total_len` digits.
#[must_use]
pub fn generate_luhn(rng: &mut CellRng, prefix: &str, total_len: usize) -> String {
    let target = total_len.clamp(2, 32);
    let mut base: String = prefix
        .chars()
        .filter(char::is_ascii_digit)
        .take(target - 1)
        .collect();
    while base.len() < target - 1 {
        let d = u8::try_from(rng.next_usize(10)).unwrap_or(0);
        base.push(char::from(b'0' + d));
    }
    let check = compute_luhn_check_digit(&base).unwrap_or('0');
    base.push(check);
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_world_financial_check_digits_validate() {
        // Apple Inc. CUSIP: 037833100 & ISIN: US0378331005
        assert_eq!(compute_cusip_check_digit("03783310").unwrap(), '0');
        assert!(validate_cusip("037833100"));
        assert!(!validate_cusip("037833101"));

        assert_eq!(compute_isin_check_digit("US037833100").unwrap(), '5');
        assert!(validate_isin("US0378331005"));
        assert!(!validate_isin("US0378331004"));

        // Microsoft US5949181045 / CUSIP 594918104
        assert!(validate_cusip("594918104"));
        assert!(validate_isin("US5949181045"));

        // BAE Systems SEDOL: 0263494
        assert!(validate_sedol("0263494"));
        assert!(!validate_sedol("0263495"));

        // Constructive generators always produce valid IDs
        let mut rng = CellRng::from_seed(777);
        for _ in 0..200 {
            assert!(validate_cusip(&generate_cusip(&mut rng, None)));
            assert!(validate_isin(&generate_isin(&mut rng, "US", None)));
            assert!(validate_sedol(&generate_sedol(&mut rng)));
            assert!(validate_lei(&generate_lei(&mut rng)));
            assert!(validate_luhn(&generate_luhn(&mut rng, "4242", 16)));
        }
    }

    #[test]
    fn pattern_program_compiles_and_generates_matching_strings() {
        let prog = PatternProgram::compile("[A-Z]{2}-[0-9]{5}(-[0-9]{4})?").unwrap();
        let re = regex::Regex::new("^[A-Z]{2}-[0-9]{5}(-[0-9]{4})?$").unwrap();
        let mut rng = CellRng::from_seed(42);
        for _ in 0..100 {
            let s = prog.generate(&mut rng);
            assert!(re.is_match(&s), "generated `{s}` failed regex");
        }
    }
}
