//! Built-in RFC-4180 CSV parsing and serialization (pure Rust, zero extra dependencies)
//! for quick scripting configs and small tables. For multi-million-row CSV analytics, use
//! `Data.read_csv!` / `Data.write_csv!` in `roc-forge-ext-data` (Arrow/DataFusion).

use std::collections::BTreeMap;

/// Parses RFC-4180 CSV text into raw rows (`Vec<Vec<String>>`), honoring quoted fields,
/// escaped quotes (`""`), and embedded newlines.
pub fn parse_rows(raw: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_field = String::new();
    let mut in_quotes = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    cur_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur_field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if cur_field.is_empty() => {
                in_quotes = true;
            }
            ',' => {
                cur_row.push(std::mem::take(&mut cur_field));
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                cur_row.push(std::mem::take(&mut cur_field));
                rows.push(std::mem::take(&mut cur_row));
            }
            '\n' => {
                cur_row.push(std::mem::take(&mut cur_field));
                rows.push(std::mem::take(&mut cur_row));
            }
            other => cur_field.push(other),
        }
    }
    if in_quotes {
        return Err("unterminated quoted field in CSV".to_owned());
    }
    if !cur_field.is_empty() || !cur_row.is_empty() {
        cur_row.push(cur_field);
        rows.push(cur_row);
    }
    Ok(rows)
}

/// Parses RFC-4180 CSV with a header row into a list of key-value maps.
pub fn parse_records(raw: &str) -> Result<Vec<BTreeMap<String, String>>, String> {
    let mut rows = parse_rows(raw)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let headers = rows.remove(0);
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() == 1 && row[0].is_empty() {
            continue;
        }
        let mut map = BTreeMap::new();
        for (idx, h) in headers.iter().enumerate() {
            let val = row.get(idx).cloned().unwrap_or_default();
            map.insert(h.clone(), val);
        }
        out.push(map);
    }
    Ok(out)
}

/// Formats rows (`headers` + `rows`) as RFC-4180 CSV text.
pub fn stringify_rows(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            if cell.contains(',') || cell.contains('"') || cell.contains('\n') || cell.contains('\r')
            {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parses_quoted_commas_newlines_and_headers() {
        let input = "name,note,score\n\"Alice, M.\",\"says \"\"hi\"\"\",98\nBob,ok,87\n";
        let recs = parse_records(input).expect("parse records");
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].get("name").map(String::as_str), Some("Alice, M."));
        assert_eq!(recs[0].get("note").map(String::as_str), Some("says \"hi\""));
        assert_eq!(recs[1].get("score").map(String::as_str), Some("87"));

        let csv_out = stringify_rows(&[
            vec!["a".into(), "b,c".into()],
            vec!["1".into(), "\"q\"".into()],
        ]);
        assert_eq!(csv_out, "a,\"b,c\"\n1,\"\"\"q\"\"\"\n");
    }
}
