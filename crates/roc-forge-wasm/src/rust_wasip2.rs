//! Path B1: Full-feature Roc 0.1.0 → `emit_rust` → `wasm32-wasip2` WebAssembly Component compiler.
//!
//! Compiles any pure Roc module through `roc-forge-codegen`'s Rust backend and links a minimal
//! JSON stdin/stdout WASI Preview 2 Component harness with content-addressed disk caching.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use roc_forge_codegen::emit_module_with_source;
use roc_forge_codegen::options::CodegenOptions;
use roc_forge_hir::{EmitTarget, Int64Mode, ProjectConfig, to_snake_case};
use roc_forge_script::{Authorized, ScriptError, ScriptPipeline, sha256_hex};
use roc_forge_syntax::ast::Expr;
use serde::{Deserialize, Serialize};

/// Selects which WebAssembly compilation backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WasmCompileMode {
    /// Path B2: In-process zero-`rustc` `wasm-encoder` emitter (`< 5 ms` compile time).
    #[default]
    Direct,
    /// Path B1: Full-feature `emit_rust` → `wasm32-wasip2` Component Model binary (LLVM `-O3`).
    RustWasiP2,
}

/// Compiled `.wasm` binary artifact plus its content-addressed SHA-256 digest.
#[derive(Debug, Clone)]
pub struct WasmArtifact {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub mode: WasmCompileMode,
    pub is_component: bool,
}

/// Specification of a top-level Roc function signature exposed through the WASI P2 JSON harness.
#[derive(Debug, Clone)]
pub struct ExportedFnSpec {
    pub roc_name: String,
    pub rust_name: String,
    pub param_types: Vec<RustParamKind>,
    pub return_kind: RustReturnKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustParamKind {
    I64,
    F64,
    Bool,
    Str,
    Unit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustReturnKind {
    I64,
    F64,
    Bool,
    Str,
    Unit,
}

/// Compiles an authorized pure Roc module to a genuine `wasm32-wasip2` WebAssembly Component
/// binary via `roc-forge-codegen` (`EmitTarget::Rust`) + `cargo build --target wasm32-wasip2`.
///
/// Results are cached by SHA-256 in `$TMPDIR/roc-forge-wasip2-cache/<sha256>.wasm`.
pub fn compile_rust_wasip2(
    pipeline: &ScriptPipeline<Authorized>,
    config: &ProjectConfig,
    exports: &[ExportedFnSpec],
) -> Result<WasmArtifact, ScriptError> {
    let opts = CodegenOptions {
        target: EmitTarget::Rust,
        int64: Int64Mode::Number,
        runtime_import: config.runtime_import.clone(),
        web_component_runtime_import: config.web_component_runtime_import.clone(),
        html: config.html.clone(),
    };
    let emitted = emit_module_with_source(
        pipeline.typed_module(),
        &opts,
        None,
        Some(pipeline.source()),
    );

    let effective_exports = if exports.is_empty() {
        infer_exports_from_hir(pipeline)
    } else {
        exports.to_vec()
    };

    let main_rs = build_wasip2_guest_main(&emitted.primary_code, &effective_exports);
    let cache_key = sha256_hex(format!("wasip2-v4\n{main_rs}").as_bytes());

    let cache_root = env::temp_dir().join("roc-forge-wasip2-cache");
    fs::create_dir_all(&cache_root).map_err(|err| ScriptError::WasmError {
        message: format!("failed to create wasm cache dir: {err}"),
    })?;
    let cached_wasm = cache_root.join(format!("{cache_key}.wasm"));
    if cached_wasm.is_file()
        && let Ok(bytes) = fs::read(&cached_wasm)
    {
        let sha256 = sha256_hex(&bytes);
        return Ok(WasmArtifact {
            is_component: crate::engine::is_wasm_component(&bytes),
            bytes,
            sha256,
            mode: WasmCompileMode::RustWasiP2,
        });
    }

    let build_dir = cache_root.join(format!("build-{cache_key}"));
    let src_dir = build_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|err| ScriptError::WasmError {
        message: format!("failed to create build dir: {err}"),
    })?;

    let short_key = &cache_key[..16];
    let pkg_name = format!("roc_wasm_{short_key}");
    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "{pkg_name}"
version = "0.1.0"
edition = "2024"

[profile.release]
opt-level = "s"
lto = true
strip = true
"#
    );
    fs::write(build_dir.join("Cargo.toml"), cargo_toml).map_err(|err| ScriptError::WasmError {
        message: format!("failed to write guest Cargo.toml: {err}"),
    })?;
    fs::write(src_dir.join("main.rs"), &main_rs).map_err(|err| ScriptError::WasmError {
        message: format!("failed to write guest main.rs: {err}"),
    })?;

    // Share a single target directory across guest builds so stdlib/incremental work is reused,
    // while each content-addressed package gets its own unique output filename (`roc_wasm_<key>.wasm`).
    let shared_target_dir: PathBuf = cache_root.join("target");
    let manifest_path = build_dir.join("Cargo.toml");
    let output = Command::new("cargo")
        .arg("build")
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--release")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .env("CARGO_TARGET_DIR", &shared_target_dir)
        .output()
        .map_err(|err| ScriptError::WasmError {
            message: format!("failed to invoke cargo for wasm32-wasip2: {err}"),
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ScriptError::WasmError {
            message: format!(
                "wasm32-wasip2 build failed (ensure `rustup target add wasm32-wasip2` is installed):\n{stderr}"
            ),
        });
    }

    let built_wasm = shared_target_dir
        .join("wasm32-wasip2")
        .join("release")
        .join(format!("{pkg_name}.wasm"));
    let bytes = fs::read(&built_wasm).map_err(|err| ScriptError::WasmError {
        message: format!("failed to read compiled component `{}`: {err}", built_wasm.display()),
    })?;
    let tmp_cached = cache_root.join(format!("{cache_key}.wasm.tmp"));
    if fs::write(&tmp_cached, &bytes).is_ok() {
        let _ = fs::rename(&tmp_cached, &cached_wasm);
    }
    let _ = fs::remove_dir_all(&build_dir);

    let sha256 = sha256_hex(&bytes);
    Ok(WasmArtifact {
        is_component: crate::engine::is_wasm_component(&bytes),
        bytes,
        sha256,
        mode: WasmCompileMode::RustWasiP2,
    })
}

fn infer_exports_from_hir(pipeline: &ScriptPipeline<Authorized>) -> Vec<ExportedFnSpec> {
    let mut specs = Vec::new();
    for binding in &pipeline.hir().bindings {
        if let Expr::Lambda { params, .. } = &binding.value.node {
            let mut param_types = Vec::new();
            let mut return_kind = RustReturnKind::I64;

            if let Some(ann) = &binding.annotation
                && let roc_forge_syntax::ast::TypeExpr::Function {
                    params: ty_params,
                    ret,
                } = &ann.node
            {
                for p in ty_params {
                    param_types.push(type_expr_to_param(&p.node));
                }
                return_kind = type_expr_to_ret(&ret.node);
            }
            if param_types.is_empty() {
                for _ in params {
                    param_types.push(RustParamKind::I64);
                }
            }
            specs.push(ExportedFnSpec {
                roc_name: binding.name.clone(),
                rust_name: to_snake_case(&binding.name),
                param_types,
                return_kind,
            });
        }
    }
    specs
}

fn type_expr_to_param(te: &roc_forge_syntax::ast::TypeExpr) -> RustParamKind {
    match te {
        roc_forge_syntax::ast::TypeExpr::Named { name, .. } => match name.as_str() {
            "F64" | "F32" | "Dec" => RustParamKind::F64,
            "Bool" => RustParamKind::Bool,
            "Str" => RustParamKind::Str,
            _ => RustParamKind::I64,
        },
        roc_forge_syntax::ast::TypeExpr::Record(fields) if fields.is_empty() => {
            RustParamKind::Unit
        }
        roc_forge_syntax::ast::TypeExpr::Tuple(items) if items.is_empty() => RustParamKind::Unit,
        _ => RustParamKind::I64,
    }
}

fn type_expr_to_ret(te: &roc_forge_syntax::ast::TypeExpr) -> RustReturnKind {
    match te {
        roc_forge_syntax::ast::TypeExpr::Named { name, .. } => match name.as_str() {
            "F64" | "F32" | "Dec" => RustReturnKind::F64,
            "Bool" => RustReturnKind::Bool,
            "Str" => RustReturnKind::Str,
            _ => RustReturnKind::I64,
        },
        roc_forge_syntax::ast::TypeExpr::Record(fields) if fields.is_empty() => {
            RustReturnKind::Unit
        }
        roc_forge_syntax::ast::TypeExpr::Tuple(items) if items.is_empty() => RustReturnKind::Unit,
        _ => RustReturnKind::I64,
    }
}

/// Parsed Rust `pub struct` metadata extracted directly from `roc-forge-codegen` output.
#[derive(Debug, Clone)]
struct EmittedStruct {
    name: String,
    fields: Vec<(String, String)>,
}

/// Parsed Rust `pub fn` signature extracted directly from `roc-forge-codegen` output.
#[derive(Debug, Clone)]
struct EmittedFnSig {
    rust_name: String,
    param_types: Vec<String>,
    return_type: String,
}

fn parse_emitted_structs(rust_src: &str) -> Vec<EmittedStruct> {
    let mut out = Vec::new();
    let lines: Vec<&str> = rust_src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some(rest) = trimmed.strip_prefix("pub struct ")
            && let Some(brace_pos) = rest.find('{')
        {
            let name = rest[..brace_pos].trim();
            // Skip generic structs in automatic JSON codecs
            if !name.contains('<') && !name.is_empty() {
                let mut fields = Vec::new();
                i += 1;
                while i < lines.len() {
                    let fline = lines[i].trim();
                    if fline.starts_with('}') {
                        break;
                    }
                    if let Some(field_rest) = fline.strip_prefix("pub ")
                        && let Some(colon) = field_rest.find(':')
                    {
                        let fname = field_rest[..colon].trim().to_owned();
                        let fty = field_rest[colon + 1..]
                            .trim()
                            .trim_end_matches(',')
                            .trim()
                            .to_owned();
                        if !fname.is_empty() && !fty.is_empty() {
                            fields.push((fname, fty));
                        }
                    }
                    i += 1;
                }
                out.push(EmittedStruct {
                    name: name.to_owned(),
                    fields,
                });
            }
        }
        i += 1;
    }
    out
}

fn parse_emitted_fn_sigs(rust_src: &str) -> std::collections::BTreeMap<String, EmittedFnSig> {
    let mut out = std::collections::BTreeMap::new();
    for line in rust_src.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("pub fn ") else {
            continue;
        };
        let Some(open_paren) = rest.find('(') else {
            continue;
        };
        let fn_name = rest[..open_paren].trim();
        if fn_name.contains('<') || fn_name.is_empty() {
            continue;
        }
        let after_open = &rest[open_paren + 1..];
        let Some(close_paren) = find_matching_paren(after_open) else {
            continue;
        };
        let params_str = &after_open[..close_paren];
        let after_close = after_open[close_paren + 1..].trim();
        let ret_ty = if let Some(arrow_rest) = after_close.strip_prefix("->") {
            let body_brace = arrow_rest.find('{').unwrap_or(arrow_rest.len());
            arrow_rest[..body_brace].trim().to_owned()
        } else {
            "()".to_owned()
        };

        let mut param_types = Vec::new();
        for p in split_top_level_commas(params_str) {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            if let Some(colon) = p.find(':') {
                param_types.push(p[colon + 1..].trim().to_owned());
            }
        }
        out.insert(
            fn_name.to_owned(),
            EmittedFnSig {
                rust_name: fn_name.to_owned(),
                param_types,
                return_type: ret_ty,
            },
        );
    }
    out
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(idx),
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < s.len() {
        parts.push(&s[start..]);
    }
    parts
}

fn gen_parse_expr(ty: &str, raw_expr: &str, known_structs: &std::collections::BTreeSet<String>) -> String {
    let t = ty.trim();
    if t == "i64" {
        return format!("parse_i64_raw({raw_expr})");
    }
    if t == "u64" {
        return format!("parse_u64_raw({raw_expr})");
    }
    if t == "f64" {
        return format!("parse_f64_raw({raw_expr})");
    }
    if t == "bool" {
        return format!("parse_bool_raw({raw_expr})");
    }
    if t == "String" {
        return format!("parse_str_raw({raw_expr})");
    }
    if t == "&str" {
        return format!("parse_str_raw({raw_expr})");
    }
    if t == "()" {
        return "()".to_owned();
    }
    if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        let elem = gen_parse_expr(inner, "&__item", known_structs);
        return format!(
            "parse_json_array_raw({raw_expr}).into_iter().map(|__item| {elem}).collect::<Vec<_>>()"
        );
    }
    if let Some(inner) = t.strip_prefix("&[").and_then(|s| s.strip_suffix(']')) {
        let elem = gen_parse_expr(inner, "&__item", known_structs);
        return format!(
            "parse_json_array_raw({raw_expr}).into_iter().map(|__item| {elem}).collect::<Vec<_>>()"
        );
    }
    let bare = t.strip_prefix('&').unwrap_or(t).trim();
    if known_structs.contains(bare) {
        return format!("parse_struct_{bare}({raw_expr})");
    }
    format!("parse_i64_raw({raw_expr})")
}

fn gen_to_json_expr(ty: &str, val_expr: &str, known_structs: &std::collections::BTreeSet<String>) -> String {
    let t = ty.trim();
    if matches!(t, "i64" | "u64" | "f64") {
        return format!("format!(\"{{}}\", {val_expr})");
    }
    if t == "bool" {
        return format!("(if {val_expr} {{ \"true\".to_owned() }} else {{ \"false\".to_owned() }})");
    }
    if t == "String" || t == "&str" {
        return format!("format!(\"\\\"{{}}\\\"\", escape_json(&({val_expr})))");
    }
    if t == "()" {
        return "\"null\".to_owned()".to_owned();
    }
    if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        let elem_json = gen_to_json_expr(inner, "__el", known_structs);
        return format!(
            "format!(\"[{{}}]\", ({val_expr}).iter().map(|__el| {elem_json}).collect::<Vec<_>>().join(\",\"))"
        );
    }
    if let Some(inner_pair) = t.strip_prefix("Result<").and_then(|s| s.strip_suffix('>')) {
        let parts = split_top_level_commas(inner_pair);
        if parts.len() == 2 {
            let ok_j = gen_to_json_expr(parts[0], "__ok_v", known_structs);
            let err_j = gen_to_json_expr(parts[1], "__err_v", known_structs);
            return format!(
                "(match &({val_expr}) {{ Ok(__ok_v) => format!(\"{{\\\"Ok\\\":{{}}}}\", {ok_j}), Err(__err_v) => format!(\"{{\\\"Err\\\":{{}}}}\", {err_j}) }})"
            );
        }
    }
    let bare = t.strip_prefix('&').unwrap_or(t).trim();
    if known_structs.contains(bare) {
        return format!("to_json_struct_{bare}(&({val_expr}))");
    }
    format!("format!(\"\\\"{{:?}}\\\"\", {val_expr})")
}

/// Generates a zero-external-dependency WASI P2 guest `main.rs` wrapping the transpiled Roc module.
///
/// Automatically inspects emitted Rust `pub struct` definitions and `pub fn` signatures so
/// scalar, `Str`, `List<Record>` / `&[Record]`, `Record`, and `Result` functions marshal cleanly
/// over WASI Preview 2 `stdin`/`stdout` JSON with ZERO crates.io dependencies!
fn build_wasip2_guest_main(roc_rust_mod: &str, exports: &[ExportedFnSpec]) -> String {
    let emitted_structs = parse_emitted_structs(roc_rust_mod);
    let known_structs: std::collections::BTreeSet<String> =
        emitted_structs.iter().map(|s| s.name.clone()).collect();
    let fn_sigs = parse_emitted_fn_sigs(roc_rust_mod);

    let mut struct_codecs = String::new();
    for st in &emitted_structs {
        struct_codecs.push_str(&format!(
            "fn parse_struct_{name}(raw: &str) -> roc_mod::{name} {{\n    let fields = parse_json_object_raw(raw);\n    roc_mod::{name} {{\n",
            name = st.name
        ));
        for (fname, fty) in &st.fields {
            let parse_expr = gen_parse_expr(
                fty,
                &format!("fields.get(\"{fname}\").map(String::as_str).unwrap_or(\"\")"),
                &known_structs,
            );
            struct_codecs.push_str(&format!("        {fname}: {parse_expr},\n"));
        }
        struct_codecs.push_str("    }\n}\n\n");

        struct_codecs.push_str(&format!(
            "fn to_json_struct_{name}(v: &roc_mod::{name}) -> String {{\n    let mut parts: Vec<String> = Vec::new();\n",
            name = st.name
        ));
        for (fname, fty) in &st.fields {
            let val_access = if matches!(fty.trim(), "i64" | "u64" | "f64" | "bool") {
                format!("v.{fname}")
            } else {
                format!("v.{fname}.clone()")
            };
            let to_j = gen_to_json_expr(fty, &val_access, &known_structs);
            struct_codecs.push_str(&format!(
                "    parts.push(format!(\"\\\"{fname}\\\":{{}}\", {to_j}));\n"
            ));
        }
        struct_codecs.push_str("    format!(\"{{{}}}\", parts.join(\",\"))\n}\n\n");
    }

    let mut dispatch = String::new();
    for spec in exports {
        dispatch.push_str(&format!("        \"{}\" => {{\n", spec.roc_name));
        let mut call_args = Vec::new();
        if let Some(sig) = fn_sigs.get(&spec.rust_name) {
            for (idx, pty) in sig.param_types.iter().enumerate() {
                let raw_arg = format!("args.get({idx}).map(String::as_str).unwrap_or(\"\")");
                let parsed = gen_parse_expr(pty, &raw_arg, &known_structs);
                dispatch.push_str(&format!("            let a{idx} = {parsed};\n"));
                let trimmed_ty = pty.trim();
                if trimmed_ty.starts_with("&[")
                    || trimmed_ty == "&str"
                    || trimmed_ty.starts_with('&')
                {
                    call_args.push(format!("&a{idx}"));
                } else {
                    call_args.push(format!("a{idx}"));
                }
            }
            dispatch.push_str(&format!(
                "            let res = roc_mod::{}({});\n",
                sig.rust_name,
                call_args.join(", ")
            ));
            let res_json = gen_to_json_expr(&sig.return_type, "res", &known_structs);
            dispatch.push_str(&format!(
                "            println!(\"{{{{\\\"ok\\\":{{}}}}}}\", {res_json});\n"
            ));
        } else {
            for (idx, kind) in spec.param_types.iter().enumerate() {
                match kind {
                    RustParamKind::I64 => {
                        dispatch.push_str(&format!(
                            "            let a{idx} = parse_i64_arg(&args, {idx});\n"
                        ));
                        call_args.push(format!("a{idx}"));
                    }
                    RustParamKind::F64 => {
                        dispatch.push_str(&format!(
                            "            let a{idx} = parse_f64_arg(&args, {idx});\n"
                        ));
                        call_args.push(format!("a{idx}"));
                    }
                    RustParamKind::Bool => {
                        dispatch.push_str(&format!(
                            "            let a{idx} = parse_bool_arg(&args, {idx});\n"
                        ));
                        call_args.push(format!("a{idx}"));
                    }
                    RustParamKind::Str => {
                        dispatch.push_str(&format!(
                            "            let a{idx} = parse_str_arg(&args, {idx});\n"
                        ));
                        call_args.push(format!("a{idx}"));
                    }
                    RustParamKind::Unit => {
                        call_args.push("()".to_owned());
                    }
                }
            }
            dispatch.push_str(&format!(
                "            let res = roc_mod::{}({});\n",
                spec.rust_name,
                call_args.join(", ")
            ));
            match spec.return_kind {
                RustReturnKind::I64 | RustReturnKind::F64 => {
                    dispatch.push_str("            println!(\"{{\\\"ok\\\":{}}}\", res);\n");
                }
                RustReturnKind::Bool => {
                    dispatch.push_str(
                        "            println!(\"{{\\\"ok\\\":{}}}\", if res { \"true\" } else { \"false\" });\n",
                    );
                }
                RustReturnKind::Str => {
                    dispatch.push_str(
                        "            println!(\"{{\\\"ok\\\":\\\"{}\\\"}}\", escape_json(&res));\n",
                    );
                }
                RustReturnKind::Unit => {
                    dispatch.push_str("            let _ = res;\n            println!(\"{{\\\"ok\\\":null}}\");\n");
                }
            }
        }
        dispatch.push_str("        }\n");
    }

    format!(
        r#"#![allow(dead_code, unused_variables, unused_imports, clippy::all)]
use std::collections::BTreeMap;
use std::io::Read;

mod roc_mod {{
{roc_rust_mod}
}}

{struct_codecs}

fn main() {{
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let func = extract_json_str(&input, "\"func\"").unwrap_or_default();
    let args = extract_json_array_items(&input, "\"args\"");
    match func.as_str() {{
{dispatch}        other => {{
            println!("{{{{\"error\":\"undefined exported function `{{}}`\"}}}}", escape_json(other));
        }}
    }}
}}

fn escape_json(s: &str) -> String {{
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {{
        match c {{
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }}
    }}
    out
}}

fn extract_json_str(src: &str, key: &str) -> Option<String> {{
    let pos = src.find(key)?;
    let rest = &src[pos + key.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let after = after.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = after.chars();
    while let Some(c) = chars.next() {{
        if c == '\\' {{
            if let Some(esc) = chars.next() {{
                match esc {{
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }}
            }}
        }} else if c == '"' {{
            return Some(out);
        }} else {{
            out.push(c);
        }}
    }}
    None
}}

fn extract_json_array_items(src: &str, key: &str) -> Vec<String> {{
    let Some(pos) = src.find(key) else {{
        return Vec::new();
    }};
    let rest = &src[pos + key.len()..];
    let Some(open) = rest.find('[') else {{
        return Vec::new();
    }};
    parse_json_array_raw(&rest[open..])
}}

fn parse_json_array_raw(raw: &str) -> Vec<String> {{
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('[') else {{
        return Vec::new();
    }};
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for ch in inner.chars() {{
        if in_str {{
            cur.push(ch);
            if esc {{
                esc = false;
            }} else if ch == '\\' {{
                esc = true;
            }} else if ch == '"' {{
                in_str = false;
            }}
            continue;
        }}
        match ch {{
            '"' => {{
                in_str = true;
                cur.push(ch);
            }}
            '[' | '{{' => {{
                depth += 1;
                cur.push(ch);
            }}
            ']' if depth == 0 => {{
                let t = cur.trim();
                if !t.is_empty() {{
                    items.push(t.to_owned());
                }}
                break;
            }}
            ']' | '}}' => {{
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }}
            ',' if depth == 0 => {{
                items.push(cur.trim().to_owned());
                cur.clear();
            }}
            other => cur.push(other),
        }}
    }}
    items
}}

fn parse_json_object_raw(raw: &str) -> BTreeMap<String, String> {{
    let mut map = BTreeMap::new();
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('{{') else {{
        return map;
    }};
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut pairs = Vec::new();
    for ch in inner.chars() {{
        if in_str {{
            cur.push(ch);
            if esc {{
                esc = false;
            }} else if ch == '\\' {{
                esc = true;
            }} else if ch == '"' {{
                in_str = false;
            }}
            continue;
        }}
        match ch {{
            '"' => {{
                in_str = true;
                cur.push(ch);
            }}
            '[' | '{{' => {{
                depth += 1;
                cur.push(ch);
            }}
            '}}' if depth == 0 => {{
                let t = cur.trim();
                if !t.is_empty() {{
                    pairs.push(t.to_owned());
                }}
                break;
            }}
            ']' | '}}' => {{
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }}
            ',' if depth == 0 => {{
                pairs.push(cur.trim().to_owned());
                cur.clear();
            }}
            other => cur.push(other),
        }}
    }}
    for p in pairs {{
        let mut p_in_str = false;
        let mut p_esc = false;
        let mut split_at = None;
        for (idx, ch) in p.char_indices() {{
            if p_in_str {{
                if p_esc {{
                    p_esc = false;
                }} else if ch == '\\' {{
                    p_esc = true;
                }} else if ch == '"' {{
                    p_in_str = false;
                }}
            }} else if ch == '"' {{
                p_in_str = true;
            }} else if ch == ':' {{
                split_at = Some(idx);
                break;
            }}
        }}
        if let Some(colon) = split_at {{
            let k = parse_str_raw(&p[..colon]);
            let v = p[colon + 1..].trim().to_owned();
            map.insert(k, v);
        }}
    }}
    map
}}

fn parse_i64_raw(raw: &str) -> i64 {{
    let t = raw.trim();
    t.parse::<i64>()
        .or_else(|_| t.parse::<f64>().map(|f| f as i64))
        .unwrap_or(0)
}}

fn parse_u64_raw(raw: &str) -> u64 {{
    let t = raw.trim();
    t.parse::<u64>()
        .or_else(|_| t.parse::<f64>().map(|f| f.max(0.0) as u64))
        .unwrap_or(0)
}}

fn parse_f64_raw(raw: &str) -> f64 {{
    raw.trim().parse::<f64>().unwrap_or(0.0)
}}

fn parse_bool_raw(raw: &str) -> bool {{
    raw.trim() == "true"
}}

fn parse_str_raw(raw: &str) -> String {{
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {{
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {{
            if c == '\\' {{
                if let Some(esc) = chars.next() {{
                    match esc {{
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        other => out.push(other),
                    }}
                }}
            }} else {{
                out.push(c);
            }}
        }}
        out
    }} else {{
        trimmed.to_owned()
    }}
}}

fn parse_i64_arg(args: &[String], idx: usize) -> i64 {{
    args.get(idx).map(|s| parse_i64_raw(s)).unwrap_or(0)
}}

fn parse_f64_arg(args: &[String], idx: usize) -> f64 {{
    args.get(idx).map(|s| parse_f64_raw(s)).unwrap_or(0.0)
}}

fn parse_bool_arg(args: &[String], idx: usize) -> bool {{
    args.get(idx).is_some_and(|s| parse_bool_raw(s))
}}

fn parse_str_arg(args: &[String], idx: usize) -> String {{
    args.get(idx).map(|s| parse_str_raw(s)).unwrap_or_default()
}}
"#
    )
}
