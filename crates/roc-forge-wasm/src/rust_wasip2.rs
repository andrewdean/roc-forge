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
    let cache_key = sha256_hex(format!("wasip2-v1\n{main_rs}").as_bytes());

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

    let cargo_toml = r#"[workspace]

[package]
name = "roc_wasm_guest"
version = "0.1.0"
edition = "2024"

[profile.release]
opt-level = "s"
lto = true
strip = true
"#;
    fs::write(build_dir.join("Cargo.toml"), cargo_toml).map_err(|err| ScriptError::WasmError {
        message: format!("failed to write guest Cargo.toml: {err}"),
    })?;
    fs::write(src_dir.join("main.rs"), &main_rs).map_err(|err| ScriptError::WasmError {
        message: format!("failed to write guest main.rs: {err}"),
    })?;

    // Share a single target directory across guest builds so stdlib/incremental work is reused.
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
        .join("roc_wasm_guest.wasm");
    let bytes = fs::read(&built_wasm).map_err(|err| ScriptError::WasmError {
        message: format!("failed to read compiled component `{}`: {err}", built_wasm.display()),
    })?;
    let _ = fs::write(&cached_wasm, &bytes);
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

/// Generates a zero-external-dependency WASI P2 guest `main.rs` wrapping the transpiled Roc module.
///
/// Using a minimal self-contained JSON reader/writer inside the guest means ZERO crates.io
/// downloads or serde compilation overhead inside the `wasm32-wasip2` guest build!
fn build_wasip2_guest_main(roc_rust_mod: &str, exports: &[ExportedFnSpec]) -> String {
    let mut dispatch = String::new();
    for spec in exports {
        dispatch.push_str(&format!("        \"{}\" => {{\n", spec.roc_name));
        let mut call_args = Vec::new();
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
        dispatch.push_str("        }\n");
    }

    format!(
        r#"#![allow(dead_code, unused_variables, unused_imports, clippy::all)]
use std::io::Read;

mod roc_mod {{
{roc_rust_mod}
}}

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
    let slice = &rest[open + 1..];
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for ch in slice.chars() {{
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

fn parse_i64_arg(args: &[String], idx: usize) -> i64 {{
    args.get(idx).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0)
}}

fn parse_f64_arg(args: &[String], idx: usize) -> f64 {{
    args.get(idx).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0)
}}

fn parse_bool_arg(args: &[String], idx: usize) -> bool {{
    args.get(idx).is_some_and(|s| s == "true")
}}

fn parse_str_arg(args: &[String], idx: usize) -> String {{
    let Some(raw) = args.get(idx) else {{
        return String::new();
    }};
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
"#
    )
}
