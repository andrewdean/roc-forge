//! Zero-dependency `cargo`/`rustc` JSON diagnostic parser & `.roc` source-line remapper.
//!
//! Reads `--message-format=json` lines from `cargo check` / `cargo build` / `cargo test --no-run`,
//! locates `// roc:L<N>` markers emitted by `emit_rust_module_with_source`, translates Rust type
//! names back to Roc terminology (`Dict`, `Set`, `List`, `Str`, `U64`, ...), and formats crisp
//! diagnostics with exact token column highlights and surrounding `.roc` context.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Parsed compiler diagnostic remapped back to its originating `.roc` location (when available).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemappedRustDiagnostic {
    pub level: String,
    pub code: Option<String>,
    pub message: String,
    pub roc_file: Option<PathBuf>,
    pub roc_line: Option<usize>,
    pub roc_col: Option<usize>,
    pub roc_highlight_len: Option<usize>,
    pub rs_file: Option<String>,
    pub rs_line: Option<usize>,
    pub label: Option<String>,
    pub notes: Vec<String>,
    pub raw_rendered: Option<String>,
}

impl RemappedRustDiagnostic {
    /// Render a Rust-style diagnostic pointing directly at the `.roc` source line (with exact
    /// column highlight and surrounding context lines) when mapped, falling back to the original
    /// `rustc` rendered output otherwise.
    #[must_use]
    pub fn format_display(&self) -> String {
        let roc_msg = translate_rust_types_to_roc(&self.message);
        let (Some(roc_file), Some(roc_line)) = (&self.roc_file, self.roc_line) else {
            return self.raw_rendered.clone().unwrap_or_else(|| {
                format!("{}: {roc_msg}", self.level)
            });
        };

        let mut out = String::new();
        match &self.code {
            Some(code) => {
                let _ = writeln!(out, "{}[{code}]: {roc_msg}", self.level);
            }
            None => {
                let _ = writeln!(out, "{}: {roc_msg}", self.level);
            }
        }
        let gen_hint = match (&self.rs_file, self.rs_line) {
            (Some(rsf), Some(rsl)) => format!(" (generated: {rsf}:{rsl})"),
            _ => String::new(),
        };
        let loc_col = self.roc_col.map_or(String::new(), |c| format!(":{c}"));
        let _ = writeln!(
            out,
            "  --> {}:{roc_line}{loc_col}{gen_hint}",
            roc_file.display()
        );

        if let Ok(raw_roc) = fs::read_to_string(roc_file) {
            let lines: Vec<&str> = raw_roc.lines().collect();
            let line_idx = roc_line.saturating_sub(1);
            if let Some(src_line) = lines.get(line_idx).copied() {
                let max_ln = (roc_line + 1).min(lines.len()).max(roc_line);
                let width = max_ln.to_string().len();
                let gutter = " ".repeat(width);

                let (caret_start, caret_len) = match (self.roc_col, self.roc_highlight_len) {
                    (Some(col), Some(len)) if col >= 1 && len >= 1 => (col - 1, len),
                    _ => {
                        let start = src_line.len() - src_line.trim_start().len();
                        let len = src_line.trim().len().max(1);
                        (start, len)
                    }
                };
                let caret_pad = " ".repeat(caret_start);
                let carets = "^".repeat(caret_len);

                let _ = writeln!(out, " {gutter} |");
                if line_idx > 0
                    && let Some(prev_line) = lines.get(line_idx - 1)
                    && !prev_line.trim().is_empty()
                {
                    let _ = writeln!(out, " {:>width$} | {prev_line}", roc_line - 1);
                }
                let _ = writeln!(out, " {roc_line:>width$} | {src_line}");
                let roc_label = self
                    .label
                    .as_deref()
                    .map(translate_rust_types_to_roc)
                    .unwrap_or_default();
                if roc_label.is_empty() {
                    let _ = writeln!(out, " {gutter} | {caret_pad}{carets}");
                } else {
                    let _ = writeln!(out, " {gutter} | {caret_pad}{carets} {roc_label}");
                }
                if let Some(next_line) = lines.get(line_idx + 1)
                    && !next_line.trim().is_empty()
                {
                    let _ = writeln!(out, " {:>width$} | {next_line}", roc_line + 1);
                }
                let _ = writeln!(out, " {gutter} |");
            }
        }

        for note in &self.notes {
            let _ = writeln!(out, "  = {}", translate_rust_types_to_roc(note));
        }

        out
    }
}

/// Translate Rust type terminology in compiler messages and span labels back to Roc type names
/// while preserving non-type identifiers intact via identifier-boundary checks.
#[must_use]
pub fn translate_rust_types_to_roc(text: &str) -> String {
    const WORD_MAP: &[(&str, &str)] = &[
        ("BTreeMap", "Dict"),
        ("BTreeSet", "Set"),
        ("Vec", "List"),
        ("String", "Str"),
        ("bool", "Bool"),
        ("u8", "U8"),
        ("u16", "U16"),
        ("u32", "U32"),
        ("u64", "U64"),
        ("u128", "U128"),
        ("i8", "I8"),
        ("i16", "I16"),
        ("i32", "I32"),
        ("i64", "I64"),
        ("i128", "I128"),
        ("f32", "F32"),
        ("f64", "F64"),
    ];
    let mut s = text
        .replace("std::collections::BTreeMap", "Dict")
        .replace("alloc::collections::btree_map::BTreeMap", "Dict")
        .replace("std::collections::BTreeSet", "Set")
        .replace("alloc::collections::btree_set::BTreeSet", "Set")
        .replace("alloc::vec::Vec", "List")
        .replace("std::vec::Vec", "List")
        .replace("alloc::string::String", "Str")
        .replace("std::string::String", "Str")
        .replace("&str", "Str")
        .replace("()", "{}");

    for &(from, to) in WORD_MAP {
        s = replace_whole_ident(&s, from, to);
    }
    s
}

fn replace_whole_ident(input: &str, needle: &str, replacement: &str) -> String {
    if !input.contains(needle) {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let nlen = needle.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if input[i..].starts_with(needle) {
            let prev_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let next_ok = i + nlen >= bytes.len() || !is_ident_byte(bytes[i + nlen]);
            if prev_ok && next_ok {
                out.push_str(replacement);
                i += nlen;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Extract the built binary executable path from `cargo build --message-format=json` stdout.
#[must_use]
pub fn extract_cargo_executable(cargo_json_stdout: &str, bin_name: Option<&str>) -> Option<PathBuf> {
    let mut last_exec: Option<PathBuf> = None;
    for line in cargo_json_stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("\"reason\":\"compiler-artifact\"") {
            continue;
        }
        let Some(exec) = extract_json_string(trimmed, "\"executable\":") else {
            continue;
        };
        if exec.is_empty() {
            continue;
        }
        let path = PathBuf::from(exec);
        if let Some(wanted) = bin_name
            && path.file_stem().and_then(|s| s.to_str()) == Some(wanted)
        {
            return Some(path);
        }
        last_exec = Some(path);
    }
    last_exec
}

/// Parse `cargo --message-format=json` stdout and remap compiler errors to `.roc` lines using
/// `// roc:L<N>` comments in the generated `.rs` files.
#[must_use]
pub fn remap_cargo_json_errors(
    cargo_json_stdout: &str,
    rs_to_roc: &BTreeMap<PathBuf, PathBuf>,
    manifest_dir: Option<&Path>,
) -> Vec<RemappedRustDiagnostic> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for line in cargo_json_stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("\"reason\":\"compiler-message\"") {
            continue;
        }
        let Some(msg_obj_idx) = trimmed.find("\"message\":{") else {
            continue;
        };
        let msg_slice = &trimmed[msg_obj_idx + "\"message\":".len()..];
        let Some(level) = extract_top_level_string(msg_slice, "level") else {
            continue;
        };
        if level != "error" {
            continue;
        }
        let message = extract_top_level_string(msg_slice, "message").unwrap_or_default();
        // Skip Cargo's trailing summary line ("aborting due to N previous errors").
        if message.starts_with("aborting due to ")
            || message.starts_with("could not compile ")
            || message.starts_with("For more information about this error")
        {
            continue;
        }
        let code = extract_top_level_field(msg_slice, "code")
            .and_then(|v| extract_top_level_string(v, "code"));
        let raw_rendered = extract_top_level_string(msg_slice, "rendered");
        let notes = extract_top_level_field(msg_slice, "children")
            .map(extract_child_notes)
            .unwrap_or_default();

        let primary = extract_top_level_field(msg_slice, "spans")
            .map(extract_primary_span_from_array)
            .unwrap_or_default();
        let resolved_rs = primary
            .file
            .as_deref()
            .and_then(|f| resolve_rs_path(f, manifest_dir, rs_to_roc));

        let (roc_file, roc_line, roc_col, roc_highlight_len) = match (&resolved_rs, primary.line) {
            (Some((full_rs, roc_path)), Some(line_no)) => {
                let mapped_line = find_roc_line_marker(full_rs, line_no);
                let (col, hlen) = mapped_line
                    .and_then(|ln| {
                        locate_roc_column_highlight(
                            roc_path,
                            ln,
                            primary.snippet_token.as_deref(),
                        )
                    })
                    .map_or((None, None), |(c, l)| (Some(c), Some(l)));
                (Some(roc_path.clone()), mapped_line, col, hlen)
            }
            _ => (None, None, None, None),
        };

        let dedup_key = (
            code.clone(),
            message.clone(),
            roc_file.clone(),
            roc_line,
            primary.file.clone(),
            primary.line,
        );
        if !seen.insert(dedup_key) {
            continue;
        }

        out.push(RemappedRustDiagnostic {
            level,
            code,
            message,
            roc_file,
            roc_line,
            roc_col,
            roc_highlight_len,
            rs_file: primary.file,
            rs_line: primary.line,
            label: primary.label,
            notes,
            raw_rendered,
        });
    }
    out
}

/// Attempt to locate the offending token from the Rust primary span (e.g. `"oops"`, `foo_var`,
/// `42`) inside the mapped `.roc` source line so carets point at the exact column range.
fn locate_roc_column_highlight(
    roc_path: &Path,
    roc_line: usize,
    rs_token: Option<&str>,
) -> Option<(usize, usize)> {
    let raw_token = rs_token?.trim();
    if raw_token.is_empty() {
        return None;
    }
    let raw_roc = fs::read_to_string(roc_path).ok()?;
    let src_line = raw_roc.lines().nth(roc_line.saturating_sub(1))?;

    // Normalize common codegen wrappers around a Roc token (e.g. `"oops".to_string()`, `x.clone()`).
    let stripped = raw_token
        .strip_suffix(".to_string()")
        .or_else(|| raw_token.strip_suffix(".clone()"))
        .or_else(|| raw_token.strip_suffix(".as_str()"))
        .unwrap_or(raw_token)
        .trim();

    for cand in [stripped, raw_token] {
        if cand.is_empty() {
            continue;
        }
        if let Some(byte_pos) = src_line.find(cand) {
            let col = src_line[..byte_pos].chars().count() + 1;
            let len = cand.chars().count().max(1);
            return Some((col, len));
        }
    }
    None
}

fn resolve_rs_path(
    rs_file: &str,
    manifest_dir: Option<&Path>,
    rs_to_roc: &BTreeMap<PathBuf, PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let direct = PathBuf::from(rs_file);
    let candidate = if direct.is_absolute() {
        direct
    } else if let Some(base) = manifest_dir {
        base.join(&direct)
    } else {
        direct
    };
    let canon_cand = fs::canonicalize(&candidate).ok();

    for (rs_path, roc_path) in rs_to_roc {
        if rs_path == &candidate {
            return Some((rs_path.clone(), roc_path.clone()));
        }
        if let (Some(c1), Ok(c2)) = (&canon_cand, fs::canonicalize(rs_path))
            && c1 == &c2
        {
            return Some((rs_path.clone(), roc_path.clone()));
        }
        if rs_path.ends_with(rs_file) {
            return Some((rs_path.clone(), roc_path.clone()));
        }
    }
    None
}

/// Scan the generated `.rs` file at `rs_line` (1-based) and up to 12 preceding lines for a
/// `// roc:L<N>` marker emitted by `emit_rust_module_with_source`.
#[must_use]
pub fn find_roc_line_marker(rs_path: &Path, rs_line: usize) -> Option<usize> {
    let raw = fs::read_to_string(rs_path).ok()?;
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() || rs_line == 0 {
        return None;
    }
    let start_idx = (rs_line - 1).min(lines.len() - 1);
    let min_idx = start_idx.saturating_sub(12);
    for idx in (min_idx..=start_idx).rev() {
        if let Some(n) = parse_roc_line_tag(lines[idx]) {
            return Some(n);
        }
    }
    None
}

fn parse_roc_line_tag(line: &str) -> Option<usize> {
    let (_, rest) = line.rsplit_once("// roc:L")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<usize>().ok()
}

#[derive(Debug, Default)]
struct PrimarySpanInfo {
    file: Option<String>,
    line: Option<usize>,
    label: Option<String>,
    snippet_token: Option<String>,
}

fn extract_primary_span_from_array(array_slice: &str) -> PrimarySpanInfo {
    let trimmed = array_slice.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return PrimarySpanInfo::default();
    };
    let mut search_from = 0usize;
    let mut first_span: Option<PrimarySpanInfo> = None;

    while let Some(obj_rel) = rest[search_from..].find('{') {
        let obj_start = search_from + obj_rel;
        let Some(obj_end) = find_matching_brace(rest, obj_start) else {
            break;
        };
        let slice = &rest[obj_start..=obj_end];
        let file = extract_top_level_string(slice, "file_name");
        let line = extract_top_level_field(slice, "line_start").and_then(parse_leading_usize);
        let label = extract_top_level_string(slice, "label");
        let snippet_token = extract_top_level_field(slice, "text").and_then(extract_span_highlight);
        let is_primary = extract_top_level_field(slice, "is_primary")
            .is_some_and(|v| v.trim_start().starts_with("true"));
        let info = PrimarySpanInfo {
            file,
            line,
            label,
            snippet_token,
        };
        if is_primary {
            return info;
        }
        if first_span.is_none() {
            first_span = Some(info);
        }
        search_from = obj_end + 1;
        if rest[search_from..].trim_start().starts_with(']') {
            break;
        }
    }

    first_span.unwrap_or_default()
}

fn extract_span_highlight(text_array_slice: &str) -> Option<String> {
    let trimmed = text_array_slice.trim_start().strip_prefix('[')?;
    let obj_start = trimmed.find('{')?;
    let obj_end = find_matching_brace(trimmed, obj_start)?;
    let obj = &trimmed[obj_start..=obj_end];
    let text = extract_top_level_string(obj, "text")?;
    let h_start = extract_top_level_field(obj, "highlight_start").and_then(parse_leading_usize)?;
    let h_end = extract_top_level_field(obj, "highlight_end").and_then(parse_leading_usize)?;
    if h_start == 0 || h_end < h_start {
        return None;
    }
    let token: String = text
        .chars()
        .skip(h_start - 1)
        .take(h_end - h_start)
        .collect();
    (!token.trim().is_empty()).then_some(token)
}

fn extract_child_notes(children_slice: &str) -> Vec<String> {
    let mut notes = Vec::new();
    let trimmed = children_slice.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return notes;
    };
    let mut search_from = 0usize;
    while let Some(obj_rel) = rest[search_from..].find('{') {
        let obj_start = search_from + obj_rel;
        let Some(obj_end) = find_matching_brace(rest, obj_start) else {
            break;
        };
        let slice = &rest[obj_start..=obj_end];
        let level = extract_top_level_string(slice, "level").unwrap_or_default();
        if matches!(level.as_str(), "note" | "help")
            && let Some(msg) = extract_top_level_string(slice, "message")
            && !msg.is_empty()
            && !msg.starts_with("For more information")
        {
            notes.push(format!("{level}: {msg}"));
        }
        search_from = obj_end + 1;
        if rest[search_from..].trim_start().starts_with(']') {
            break;
        }
    }
    notes
}

/// Find a top-level field `"<key>":` inside a JSON object `{ ... }` (ignoring nested objects/arrays).
fn extract_top_level_field<'a>(obj: &'a str, target_key: &str) -> Option<&'a str> {
    let bytes = obj.as_bytes();
    let start = obj.find('{')?;
    let mut i = start + 1;
    let mut depth = 1usize;

    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'}' => {
                depth -= 1;
                i += 1;
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'"' => {
                let (parsed, next_i) = read_json_string_at(obj, i)?;
                i = next_i;
                if depth == 1 {
                    let after = obj[i..].trim_start();
                    if let Some(val_start) = after.strip_prefix(':') {
                        let val_trimmed = val_start.trim_start();
                        if parsed == target_key {
                            return Some(val_trimmed);
                        }
                        let colon_offset = obj.len() - after.len();
                        i = colon_offset + 1;
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    None
}

fn extract_top_level_string(obj: &str, target_key: &str) -> Option<String> {
    let val = extract_top_level_field(obj, target_key)?;
    if !val.starts_with('"') {
        return None;
    }
    read_json_string_at(val, 0).map(|(s, _)| s)
}

fn read_json_string_at(s: &str, quote_idx: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(quote_idx) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = s[quote_idx + 1..].char_indices();
    while let Some((rel, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, quote_idx + 1 + rel + 1)),
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            hex.push(chars.next()?.1);
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16)
                            && let Some(c) = char::from_u32(code)
                        {
                            out.push(c);
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_leading_usize(s: &str) -> Option<usize> {
    let digits: String = s.trim_start().chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<usize>().ok()
}

fn find_matching_brace(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn extract_json_string(json: &str, key_prefix: &str) -> Option<String> {
    let idx = json.find(key_prefix)?;
    let rest = json[idx + key_prefix.len()..].trim_start();
    read_json_string_at(rest, 0).map(|(s, _)| s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_rust_types_to_roc_names_without_corrupting_identifiers() {
        assert_eq!(
            translate_rust_types_to_roc(
                "expected `u64`, found `std::collections::BTreeMap<String, Vec<bool>>`"
            ),
            "expected `U64`, found `Dict<Str, List<Bool>>`"
        );
        assert_eq!(
            translate_rust_types_to_roc("string_len expects bool_val and &str or ()"),
            "string_len expects bool_val and Str or {}"
        );
    }

    #[test]
    fn remaps_cargo_json_error_back_to_exact_roc_source_line_and_column() {
        let tmp = std::env::temp_dir().join(format!("roc-diag-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let roc_path = tmp.join("bad.roc");
        let rs_path = tmp.join("bad.rs");
        fs::write(
            &roc_path,
            "add_one : U64 -> U64\nadd_one = |n| n + 1\n\nmain = add_one(\"oops\")\n",
        )
        .expect("write roc");
        fs::write(
            &rs_path,
            "pub fn add_one(n: u64) -> u64 { // roc:L2\n    n + 1\n}\npub fn main() -> u64 { // roc:L4\n    add_one(\"oops\".to_string()) // roc:L4\n}\n",
        )
        .expect("write rs");

        let json_line = format!(
            r#"{{"reason":"compiler-message","message":{{"rendered":"raw","message":"mismatched types","code":{{"code":"E0308"}},"level":"error","spans":[{{"file_name":"{}","line_start":5,"is_primary":true,"label":"expected `u64`, found `String`","text":[{{"text":"    add_one(\"oops\".to_string()) // roc:L4","highlight_start":13,"highlight_end":31}}]}}],"children":[{{"level":"note","message":"expected due to type `Vec<u64>`"}}]}}}}"#,
            rs_path.display()
        );
        let mut map = BTreeMap::new();
        map.insert(rs_path.clone(), roc_path.clone());

        let diags = remap_cargo_json_errors(&json_line, &map, None);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].roc_line, Some(4));
        assert_eq!(diags[0].roc_col, Some(16));
        assert_eq!(diags[0].roc_highlight_len, Some(6));
        assert_eq!(diags[0].code.as_deref(), Some("E0308"));
        let rendered = diags[0].format_display();
        assert!(rendered.contains("bad.roc:4:16"), "missing roc line:col:\n{rendered}");
        assert!(
            rendered.contains("main = add_one(\"oops\")"),
            "missing roc snippet:\n{rendered}"
        );
        assert!(
            rendered.contains("^^^^^^ expected `U64`, found `Str`"),
            "missing exact token highlight + Roc type translation:\n{rendered}"
        );
        assert!(
            rendered.contains("= note: expected due to type `List<U64>`"),
            "missing translated child note:\n{rendered}"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}
