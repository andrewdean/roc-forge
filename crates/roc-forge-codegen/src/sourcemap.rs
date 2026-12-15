use std::collections::BTreeMap;

use roc_forge_hir::{HirBinding, HirModule, HirTypeModule};

use crate::emit_expr::{js_string_literal, safe_js_ident};

const BASE64_CHARS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode a signed integer into Base64 VLQ per the Source Map v3 specification.
pub fn encode_vlq(value: i64, out: &mut String) {
    let mut vlq: u64 = if value < 0 {
        (value.unsigned_abs() << 1) | 1
    } else {
        value.cast_unsigned() << 1
    };
    loop {
        let mut digit = (vlq & 0x1f) as usize;
        vlq >>= 5;
        if vlq > 0 {
            digit |= 0x20;
        }
        out.push(BASE64_CHARS[digit] as char);
        if vlq == 0 {
            break;
        }
    }
}

/// Build a Source Map v3 JSON document mapping emitted JS/TS declarations back to `.roc` lines.
pub fn build_source_map(
    generated_file: &str,
    roc_source_name: &str,
    roc_source: &str,
    generated_code: &str,
    hir: &HirModule,
) -> String {
    // Collect `(js_binding_name -> (0-based src_line, 0-based src_col))` from AST spans.
    let mut binding_locs: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    collect_binding_locs(&hir.bindings, roc_source, &mut binding_locs);
    for tm in &hir.type_modules {
        collect_tm_locs(tm, roc_source, &mut binding_locs);
    }

    let mut mappings = String::new();
    let mut prev_src_line: i64 = 0;
    let mut prev_src_col: i64 = 0;

    for (gen_idx, line) in generated_code.lines().enumerate() {
        if gen_idx > 0 {
            mappings.push(';');
        }
        if let Some(decl_name) = extract_decl_name(line)
            && let Some(&(src_line, src_col)) = binding_locs.get(decl_name)
        {
            let gen_col = line.bytes().take_while(|&b| b == b' ').count();
            let gen_col_i = i64::try_from(gen_col).unwrap_or(0);
            let src_line_i = i64::try_from(src_line).unwrap_or(0);
            let src_col_i = i64::try_from(src_col).unwrap_or(0);

            encode_vlq(gen_col_i, &mut mappings); // generated col (resets per line)
            encode_vlq(0, &mut mappings); // source index 0
            encode_vlq(src_line_i - prev_src_line, &mut mappings);
            encode_vlq(src_col_i - prev_src_col, &mut mappings);

            prev_src_line = src_line_i;
            prev_src_col = src_col_i;
        }
    }

    format!(
        "{{\n  \"version\": 3,\n  \"file\": {},\n  \"sources\": [{}],\n  \"sourcesContent\": [{}],\n  \"names\": [],\n  \"mappings\": {}\n}}\n",
        js_string_literal(generated_file),
        js_string_literal(roc_source_name),
        js_string_literal(roc_source),
        js_string_literal(&mappings),
    )
}

fn collect_binding_locs(
    bindings: &[HirBinding],
    roc_source: &str,
    out: &mut BTreeMap<String, (usize, usize)>,
) {
    for b in bindings {
        let (line, col) = b.span.line_col(roc_source);
        out.insert(
            safe_js_ident(&b.name),
            (line.saturating_sub(1), col.saturating_sub(1)),
        );
    }
}

fn collect_tm_locs(
    tm: &HirTypeModule,
    roc_source: &str,
    out: &mut BTreeMap<String, (usize, usize)>,
) {
    let (line, col) = tm.span.line_col(roc_source);
    out.insert(
        safe_js_ident(&tm.name),
        (line.saturating_sub(1), col.saturating_sub(1)),
    );
    collect_binding_locs(&tm.bindings, roc_source, out);
    for nested in &tm.nested_modules {
        collect_tm_locs(nested, roc_source, out);
    }
}

fn extract_decl_name(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix("export function ")
        .or_else(|| trimmed.strip_prefix("function "))
        .or_else(|| trimmed.strip_prefix("export const "))
        .or_else(|| trimmed.strip_prefix("const "))?;
    let name = rest.split(['(', '<', ':', ' ', '=']).next()?;
    if name.is_empty() || name.starts_with('_') {
        None
    } else {
        Some(name)
    }
}

/// Decode Base64 VLQ Source Map v3 `mappings` into 0-based `(gen_line, gen_col, src_line, src_col)` tuples.
pub fn decode_vlq_mappings(mappings: &str) -> Vec<(usize, usize, usize, usize)> {
    fn decode_char(b: u8) -> Option<u64> {
        match b {
            b'A'..=b'Z' => Some(u64::from(b - b'A')),
            b'a'..=b'z' => Some(u64::from(b - b'a') + 26),
            b'0'..=b'9' => Some(u64::from(b - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::new();
    let mut prev_src_line: i64 = 0;
    let mut prev_src_col: i64 = 0;

    for (gen_line, line_seg) in mappings.split(';').enumerate() {
        let mut prev_gen_col: i64 = 0;
        for seg in line_seg.split(',').filter(|s| !s.is_empty()) {
            let mut vals = Vec::new();
            let mut bytes = seg.bytes().peekable();
            while bytes.peek().is_some() {
                let mut result: u64 = 0;
                let mut shift: u32 = 0;
                for b in bytes.by_ref() {
                    let Some(digit) = decode_char(b) else {
                        break;
                    };
                    let continuation = (digit & 0x20) != 0;
                    result |= (digit & 0x1f) << shift;
                    shift += 5;
                    if !continuation {
                        break;
                    }
                }
                let signed = if (result & 1) == 1 {
                    -i64::try_from(result >> 1).unwrap_or(0)
                } else {
                    i64::try_from(result >> 1).unwrap_or(0)
                };
                vals.push(signed);
            }
            if vals.len() >= 4 {
                prev_gen_col += vals[0];
                prev_src_line += vals[2];
                prev_src_col += vals[3];
                if let (Ok(gc), Ok(sl), Ok(sc)) = (
                    usize::try_from(prev_gen_col),
                    usize::try_from(prev_src_line),
                    usize::try_from(prev_src_col),
                ) {
                    out.push((gen_line, gc, sl, sc));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use roc_forge_hir::{EmitTarget, Int64Mode, ProjectConfig, lower_module};
    use roc_forge_syntax::parse_module;
    use roc_forge_types::typecheck_module;

    use crate::{CodegenOptions, emit_module};

    use super::*;

    #[test]
    fn encodes_standard_vlq_values() {
        let mut buf = String::new();
        encode_vlq(0, &mut buf);
        assert_eq!(buf, "A");

        buf.clear();
        encode_vlq(1, &mut buf);
        assert_eq!(buf, "C");

        buf.clear();
        encode_vlq(-1, &mut buf);
        assert_eq!(buf, "D");

        buf.clear();
        encode_vlq(16, &mut buf);
        assert_eq!(buf, "gB");
    }

    #[test]
    fn sourcemap_v3_vlq_mappings_round_trip_to_exact_roc_source_lines() {
        let roc_src = "\
# header comment
first_fn = |x| x + 1

second_fn = |a, b| a * b
";
        let ast = parse_module(roc_src).expect("parse");
        let cfg = ProjectConfig::default();
        let hir = lower_module("Calc".to_owned(), &ast, &cfg).expect("lower");
        let typed = typecheck_module(hir.clone(), Int64Mode::Number);
        let emitted = emit_module(
            &typed,
            &CodegenOptions {
                target: EmitTarget::JavaScript { emit_dts: false },
                int64: Int64Mode::Number,
                runtime_import: cfg.runtime_import.clone(),
                web_component_runtime_import: cfg.web_component_runtime_import.clone(),
                html: cfg.html.clone(),
            },
            None,
        );
        let map_json = build_source_map(
            "Calc.js",
            "Calc.roc",
            roc_src,
            &emitted.primary_code,
            &hir,
        );
        assert!(map_json.contains("\"version\": 3"));
        let marker = "\"mappings\": \"";
        let start = map_json.find(marker).expect("mappings field") + marker.len();
        let end = map_json[start..].find('"').expect("closing quote") + start;
        let mappings = &map_json[start..end];

        let decoded = decode_vlq_mappings(mappings);
        let mapped_src_lines: Vec<usize> = decoded.iter().map(|(_, _, sl, _)| *sl).collect();
        // `first_fn` is on 0-based line 1; `second_fn` is on 0-based line 3!
        assert!(
            mapped_src_lines.contains(&1),
            "expected mapping to 0-based line 1 (first_fn), got {decoded:?}"
        );
        assert!(
            mapped_src_lines.contains(&3),
            "expected mapping to 0-based line 3 (second_fn), got {decoded:?}"
        );
    }
}
