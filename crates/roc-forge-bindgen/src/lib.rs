use std::collections::BTreeMap;

/// Parsed TypeScript type representation for Roc 0.1.0 extern stub generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TsType {
    Str,
    Bool,
    Num,
    BigInt,
    Bytes,
    Void,
    List(Box<TsType>),
    Nullable(Box<TsType>),
    Record(Vec<(String, TsType)>),
    Named(String),
}

impl TsType {
    pub fn parse(raw: &str) -> Self {
        let s = raw.trim();
        let s = s.strip_prefix("readonly ").map_or(s, str::trim);

        // Union with null/undefined -> Nullable
        if let Some(inner) = strip_nullable_union(s) {
            return Self::Nullable(Box::new(Self::parse(inner)));
        }

        // Array syntax: `T[]` or `(T)[]`
        if let Some(inner) = s.strip_suffix("[]") {
            let elem = inner
                .trim()
                .strip_prefix('(')
                .and_then(|x| x.strip_suffix(')'))
                .unwrap_or(inner);
            return Self::List(Box::new(Self::parse(elem)));
        }

        // Generic `Array<T>` / `ReadonlyArray<T>`
        if let Some(inner) = strip_generic(s, "Array")
            .or_else(|| strip_generic(s, "ReadonlyArray"))
        {
            return Self::List(Box::new(Self::parse(inner)));
        }

        // Inline object type `{ a: string; b: number }`
        if let Some(inner) = s.strip_prefix('{').and_then(|x| x.strip_suffix('}')) {
            let fields = parse_object_fields(inner);
            if !fields.is_empty() {
                return Self::Record(fields);
            }
            return Self::Void;
        }

        match s {
            "string" => Self::Str,
            "boolean" => Self::Bool,
            "number" => Self::Num,
            "bigint" => Self::BigInt,
            "Uint8Array" => Self::Bytes,
            "void" | "undefined" | "null" | "never" => Self::Void,
            other => {
                // Strip generic args on external opaque handle names (e.g., `Table<any>` -> `Table`)
                let base = other
                    .split('<')
                    .next()
                    .unwrap_or(other)
                    .trim();
                let valid_ident = base
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase())
                    && base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if valid_ident {
                    Self::Named(base.to_string())
                } else {
                    Self::Void
                }
            }
        }
    }

    pub fn to_roc_type(&self) -> String {
        match self {
            Self::Str => "Str".into(),
            Self::Bool => "Bool".into(),
            Self::Num => "F64".into(),
            Self::BigInt => "I64".into(),
            Self::Bytes => "List(U8)".into(),
            Self::Void => "{}".into(),
            Self::List(inner) => format!("List({})", inner.to_roc_type()),
            Self::Nullable(inner) => format!("Try({}, [Null])", inner.to_roc_type()),
            Self::Record(fields) => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(k, v)| format!("{k} : {}", v.to_roc_type()))
                    .collect();
                format!("{{ {} }}", parts.join(", "))
            }
            Self::Named(name) => name.clone(),
        }
    }

    pub fn stub_value(&self, defined_types: &BTreeMap<String, StubKind>) -> String {
        match self {
            Self::Str => "\"\"".into(),
            Self::Bool => "False".into(),
            Self::Num => "0.0".into(),
            Self::BigInt => "0.I64".into(),
            Self::Bytes | Self::List(_) => "[]".into(),
            Self::Void => "{}".into(),
            Self::Nullable(_) => "Err(Null)".into(),
            Self::Record(fields) => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(k, v)| format!("{k}: {}", v.stub_value(defined_types)))
                    .collect();
                format!("{{ {} }}", parts.join(", "))
            }
            Self::Named(name) => match defined_types.get(name) {
                Some(StubKind::OpaqueHandle) => name.clone(),
                Some(StubKind::Alias(ty)) => ty.stub_value(defined_types),
                None => "{}".into(),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub enum StubKind {
    OpaqueHandle,
    Alias(TsType),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFn {
    pub js_name: String,
    pub roc_name: String,
    pub params: Vec<(String, TsType)>,
    pub ret: TsType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedConst {
    pub js_name: String,
    pub roc_name: String,
    pub ty: TsType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedInterface {
    pub name: String,
    pub fields: Vec<(String, TsType)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedModule {
    pub classes: Vec<String>,
    pub interfaces: Vec<ExportedInterface>,
    pub consts: Vec<ExportedConst>,
    pub functions: Vec<ExportedFn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedExtern {
    pub roc_source: String,
    pub toml_snippet: String,
}

/// Extract exported TypeScript functions, constants, interfaces, and classes from `.ts`/`.d.ts`.
pub fn parse_ts_exports(source: &str) -> ExportedModule {
    let cleaned = strip_ts_comments(source);
    let mut classes = Vec::new();
    let mut interfaces = Vec::new();
    let mut consts = Vec::new();
    let mut functions = Vec::new();

    let lines: Vec<&str> = cleaned.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some(rest) = line
            .strip_prefix("export declare function ")
            .or_else(|| line.strip_prefix("export function "))
        {
            // Collect full signature up to `{` or `;`.
            let mut sig = rest.to_string();
            while !sig.contains('{') && !sig.contains(';') && i + 1 < lines.len() {
                i += 1;
                sig.push(' ');
                sig.push_str(lines[i].trim());
            }
            if let Some(func) = parse_fn_signature(&sig) {
                functions.push(func);
            }
        } else if let Some(rest) = line
            .strip_prefix("export declare const ")
            .or_else(|| line.strip_prefix("export const "))
            && let Some(c) = parse_const_decl(rest)
        {
            consts.push(c);
        } else if let Some(rest) = line
            .strip_prefix("export declare class ")
            .or_else(|| line.strip_prefix("export class "))
            .or_else(|| line.strip_prefix("export abstract class "))
        {
            if let Some(name) = rest
                .split([' ', '<', '{'])
                .next()
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                classes.push(name.to_string());
            }
        } else if let Some(rest) = line
            .strip_prefix("export interface ")
            .or_else(|| line.strip_prefix("export type "))
        {
            let mut block = rest.to_string();
            let mut depth = brace_delta(&block);
            while (depth > 0 || (!block.contains('{') && !block.contains(';')))
                && i + 1 < lines.len()
            {
                i += 1;
                block.push(' ');
                block.push_str(lines[i].trim());
                depth += brace_delta(lines[i]);
            }
            if let Some(iface) = parse_interface_or_record_type(&block) {
                interfaces.push(iface);
            }
        }
        i += 1;
    }

    ExportedModule {
        classes,
        interfaces,
        consts,
        functions,
    }
}

/// Generate a valid Roc 0.1.0 extern stub module + matching `roc-forge.toml` config block.
pub fn generate_roc_extern(
    module_name: &str,
    from_specifier: &str,
    exported: &ExportedModule,
) -> GeneratedExtern {
    let mut defined_types: BTreeMap<String, StubKind> = BTreeMap::new();
    let mut opaque_handles: Vec<String> = exported.classes.clone();
    for cls in &exported.classes {
        defined_types.insert(cls.clone(), StubKind::OpaqueHandle);
    }
    for iface in &exported.interfaces {
        defined_types.insert(
            iface.name.clone(),
            StubKind::Alias(TsType::Record(iface.fields.clone())),
        );
    }
    // Auto-declare any referenced external/generic named types (e.g. `Table`, `RocTry`, `T`)
    // as opaque handles so the generated `.roc` stub ALWAYS passes `roc check` with 0 errors.
    for iface in &exported.interfaces {
        for (_, t) in &iface.fields {
            collect_missing_named_types(t, &mut defined_types, &mut opaque_handles);
        }
    }
    for c in &exported.consts {
        collect_missing_named_types(&c.ty, &mut defined_types, &mut opaque_handles);
    }
    for f in &exported.functions {
        for (_, t) in &f.params {
            collect_missing_named_types(t, &mut defined_types, &mut opaque_handles);
        }
        collect_missing_named_types(&f.ret, &mut defined_types, &mut opaque_handles);
    }

    let mut roc = String::new();
    roc.push_str(&format!(
        "# Generated by `roc-forge bindgen` from `{from_specifier}`.\n"
    ));
    roc.push_str("# Valid Roc 0.1.0 extern stub — safe for `roc check` and `roc test`.\n\n");
    roc.push_str(&format!("{module_name} :: {{}}.{{\n"));

    for cls in &opaque_handles {
        roc.push_str(&format!("    {cls} : [{cls}]\n"));
    }
    for iface in &exported.interfaces {
        let fields: Vec<String> = iface
            .fields
            .iter()
            .map(|(k, v)| format!("{k} : {}", v.to_roc_type()))
            .collect();
        roc.push_str(&format!(
            "    {} : {{ {} }}\n",
            iface.name,
            fields.join(", ")
        ));
    }
    if !opaque_handles.is_empty() || !exported.interfaces.is_empty() {
        roc.push('\n');
    }

    let mut symbols: BTreeMap<String, String> = BTreeMap::new();

    for c in &exported.consts {
        symbols.insert(c.roc_name.clone(), c.js_name.clone());
        roc.push_str(&format!("    {} : {}\n", c.roc_name, c.ty.to_roc_type()));
        roc.push_str(&format!(
            "    {} = {}\n\n",
            c.roc_name,
            c.ty.stub_value(&defined_types)
        ));
    }

    for f in &exported.functions {
        symbols.insert(f.roc_name.clone(), f.js_name.clone());
        let param_types: Vec<String> = if f.params.is_empty() {
            vec!["{}".into()]
        } else {
            f.params.iter().map(|(_, t)| t.to_roc_type()).collect()
        };
        let param_names: Vec<String> = if f.params.is_empty() {
            vec!["{}".into()]
        } else {
            f.params
                .iter()
                .map(|(n, _)| {
                    let clean = to_snake_case(n);
                    let trimmed = clean.trim_start_matches('_');
                    if trimmed.is_empty() {
                        "_".into()
                    } else {
                        format!("_{trimmed}")
                    }
                })
                .collect()
        };
        roc.push_str(&format!(
            "    {} : {} -> {}\n",
            f.roc_name,
            param_types.join(", "),
            f.ret.to_roc_type()
        ));
        roc.push_str(&format!(
            "    {} = |{}| {}\n\n",
            f.roc_name,
            param_names.join(", "),
            f.ret.stub_value(&defined_types)
        ));
    }

    roc.push_str("}\n");

    let mut toml = String::new();
    toml.push_str(&format!("[extern.{module_name}]\n"));
    toml.push_str(&format!("from = \"{from_specifier}\"\n"));
    if !symbols.is_empty() {
        toml.push_str(&format!("\n[extern.{module_name}.symbols]\n"));
        for (roc_sym, js_sym) in &symbols {
            toml.push_str(&format!("{roc_sym} = \"{js_sym}\"\n"));
        }
    }

    GeneratedExtern {
        roc_source: roc,
        toml_snippet: toml,
    }
}

fn collect_missing_named_types(
    ty: &TsType,
    defined: &mut BTreeMap<String, StubKind>,
    handles: &mut Vec<String>,
) {
    match ty {
        TsType::Named(name) => {
            if !defined.contains_key(name) {
                defined.insert(name.clone(), StubKind::OpaqueHandle);
                handles.push(name.clone());
            }
        }
        TsType::List(inner) | TsType::Nullable(inner) => {
            collect_missing_named_types(inner, defined, handles);
        }
        TsType::Record(fields) => {
            for (_, v) in fields {
                collect_missing_named_types(v, defined, handles);
            }
        }
        TsType::Str
        | TsType::Bool
        | TsType::Num
        | TsType::BigInt
        | TsType::Bytes
        | TsType::Void => {}
    }
}

fn parse_fn_signature(sig: &str) -> Option<ExportedFn> {
    let open_paren = sig.find('(')?;
    let name_part = sig[..open_paren].trim();
    let js_name = name_part.split('<').next()?.trim().to_string();
    if js_name.is_empty() {
        return None;
    }

    // Find matching `)` respecting nested parens.
    let mut depth = 0usize;
    let mut close_paren = None;
    for (idx, ch) in sig[open_paren..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_paren = Some(open_paren + idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_paren = close_paren?;
    let params_raw = &sig[open_paren + 1..close_paren];
    let after = sig[close_paren + 1..].trim();
    let ret_raw = after
        .strip_prefix(':')
        .map_or("void", |r| r.split(['{', ';']).next().unwrap_or("void").trim());

    let params = split_top_level(params_raw, ',')
        .into_iter()
        .filter_map(|p| {
            let p = p.trim().trim_start_matches("...");
            if p.is_empty() {
                return None;
            }
            let (raw_name, raw_ty) = p.split_once(':')?;
            let clean_name = raw_name.trim().trim_end_matches('?').to_string();
            let ty_clean = raw_ty.split('=').next().unwrap_or(raw_ty).trim();
            Some((clean_name, TsType::parse(ty_clean)))
        })
        .collect();

    Some(ExportedFn {
        roc_name: to_snake_case(&js_name),
        js_name,
        params,
        ret: TsType::parse(ret_raw),
    })
}

fn parse_const_decl(rest: &str) -> Option<ExportedConst> {
    let head = rest.split(['=', ';']).next()?.trim();
    let (name_raw, ty_raw) = head.split_once(':')?;
    let js_name = name_raw.trim().to_string();
    if js_name.is_empty() || ty_raw.contains("=>") {
        return None;
    }
    Some(ExportedConst {
        roc_name: to_snake_case(&js_name),
        js_name,
        ty: TsType::parse(ty_raw),
    })
}

fn parse_interface_or_record_type(block: &str) -> Option<ExportedInterface> {
    let open = block.find('{')?;
    let close = block.rfind('}')?;
    if close <= open {
        return None;
    }
    let header = block[..open].trim().trim_end_matches('=').trim();
    let name = header.split([' ', '<']).next()?.trim().to_string();
    if !name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let fields = parse_object_fields(&block[open + 1..close]);
    if fields.is_empty() {
        return None;
    }
    Some(ExportedInterface { name, fields })
}

fn parse_object_fields(inner: &str) -> Vec<(String, TsType)> {
    inner
        .split([';', ','])
        .filter_map(|part| {
            let trimmed = part.trim();
            let trimmed = trimmed.strip_prefix("readonly ").map_or(trimmed, str::trim);
            let (raw_k, raw_v) = trimmed.split_once(':')?;
            let k = raw_k.trim().trim_end_matches('?');
            if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return None;
            }
            Some((to_snake_case(k), TsType::parse(raw_v)))
        })
        .collect()
}

fn strip_nullable_union(s: &str) -> Option<&str> {
    let parts = split_top_level(s, '|');
    if parts.len() < 2 {
        return None;
    }
    let mut non_null = Vec::new();
    let mut saw_null = false;
    for part in parts {
        let t = part.trim();
        if t == "null" || t == "undefined" {
            saw_null = true;
        } else {
            non_null.push(t);
        }
    }
    if saw_null && non_null.len() == 1 {
        Some(non_null[0])
    } else {
        None
    }
}

fn strip_generic<'a>(s: &'a str, wrapper: &str) -> Option<&'a str> {
    s.strip_prefix(wrapper)?
        .strip_prefix('<')?
        .strip_suffix('>')
}

fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                out.push(&s[start..idx]);
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn brace_delta(s: &str) -> isize {
    s.chars().fold(0isize, |acc, c| match c {
        '{' => acc + 1,
        '}' => acc - 1,
        _ => acc,
    })
}

fn strip_ts_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
                if c == '\n' {
                    out.push('\n');
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Convert JS `camelCase` / `PascalCase` into Roc `snake_case` (e.g. `tableFromIPC` -> `table_from_ipc`).
pub fn to_snake_case(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() {
            let prev_lower_or_digit =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let next_lower = i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase();
            if i > 0 && (prev_lower_or_digit || (chars[i - 1].is_ascii_uppercase() && next_lower)) {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_roc_extern_from_typescript_declarations() {
        let ts = r"
export declare class Table {}

export interface SummaryRow {
  readonly rowCount: number;
  readonly vwap: number;
}

export declare function tableFromIPC(buffers: readonly Uint8Array[]): Table;
export declare function formatUsd(amount: number, compact: boolean): string;
export declare function lookupLabel(key: string): string | null;
export declare const maxOverlayRows: number;
";
        let parsed = parse_ts_exports(ts);
        assert_eq!(parsed.classes, vec!["Table"]);
        assert_eq!(parsed.interfaces.len(), 1);
        assert_eq!(parsed.functions.len(), 3);
        assert_eq!(parsed.consts.len(), 1);

        let generated = generate_roc_extern("Arrow", "/vendor/apache-arrow.mjs", &parsed);
        assert!(generated.roc_source.contains("Arrow :: {}.{"));
        assert!(generated.roc_source.contains("Table : [Table]"));
        assert!(generated
            .roc_source
            .contains("SummaryRow : { row_count : F64, vwap : F64 }"));
        assert!(generated
            .roc_source
            .contains("table_from_ipc : List(List(U8)) -> Table"));
        assert!(generated
            .roc_source
            .contains("lookup_label : Str -> Try(Str, [Null])"));
        assert!(generated
            .toml_snippet
            .contains("table_from_ipc = \"tableFromIPC\""));
    }

    #[test]
    fn snake_case_handles_acronyms() {
        assert_eq!(to_snake_case("tableFromIPC"), "table_from_ipc");
        assert_eq!(to_snake_case("formatISO8601Date"), "format_iso8601_date");
        assert_eq!(to_snake_case("parseURL"), "parse_url");
    }
}
