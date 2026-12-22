use std::collections::BTreeSet;

use roc_forge_hir::{HirBinding, HirModule, HirTypeModule, Int64Mode, ResolvedImport};
use roc_forge_syntax::ast::{NominalKind, TypeAliasDecl, TypeExpr};
use roc_forge_types::{PrimTy, Ty};

pub fn imported_module_aliases(hir: &HirModule) -> BTreeSet<String> {
    hir.imports
        .iter()
        .filter_map(|imp| match imp {
            ResolvedImport::RocModule { alias, .. } => Some(alias.clone()),
            ResolvedImport::ExternJs { .. }
            | ResolvedImport::ExternRust { .. }
            | ResolvedImport::BuiltinRuntime { .. } => None,
        })
        .collect()
}

/// Format a semantic `Ty` into idiomatic TypeScript type syntax.
pub fn format_ty(ty: &Ty, int64_mode: Int64Mode, imported: &BTreeSet<String>) -> String {
    match ty {
        Ty::Prim(prim) => {
            if prim.is_int64() && int64_mode == Int64Mode::BigInt {
                "bigint".into()
            } else {
                "number".into()
            }
        }
        Ty::Str => "string".into(),
        Ty::Bool => "boolean".into(),
        Ty::Unit => "Record<string, never>".into(),
        Ty::Bytes => "Uint8Array".into(),
        Ty::JsBigInt => "bigint".into(),
        Ty::List(elem) => format!("readonly ({})[]", format_ty(elem, int64_mode, imported)),
        Ty::Tuple(elems) => {
            let parts: Vec<String> = elems
                .iter()
                .map(|e| format_ty(e, int64_mode, imported))
                .collect();
            format!("readonly [{}]", parts.join(", "))
        }
        Ty::Record(fields) => {
            if fields.is_empty() {
                "Record<string, never>".into()
            } else {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(k, v)| format!("readonly {k}: {}", format_ty(v, int64_mode, imported)))
                    .collect();
                format!("{{ {} }}", parts.join("; "))
            }
        }
        Ty::TagUnion(variants) | Ty::OpenTagUnion(variants) => {
            if variants.is_empty() {
                "never".into()
            } else {
                variants
                    .iter()
                    .map(|(tag, payload)| match payload.len() {
                        0 => format!("{{ readonly tag: \"{tag}\" }}"),
                        1 => format!(
                            "{{ readonly tag: \"{tag}\"; readonly val: {} }}",
                            format_ty(&payload[0], int64_mode, imported)
                        ),
                        _ => {
                            let tup: Vec<String> = payload
                                .iter()
                                .map(|p| format_ty(p, int64_mode, imported))
                                .collect();
                            format!(
                                "{{ readonly tag: \"{tag}\"; readonly val: readonly [{}] }}",
                                tup.join(", ")
                            )
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" | ")
            }
        }
        Ty::Try { ok, err } => format!(
            "_roc.RocTry<{}, {}>",
            format_ty(ok, int64_mode, imported),
            format_ty(err, int64_mode, imported)
        ),
        Ty::Named {
            qualifier,
            name,
            args,
        } => {
            let base = if let Some(first) = qualifier.first()
                && imported.contains(first)
            {
                format!("{first}Types.{name}")
            } else {
                name.clone()
            };
            if args.is_empty() {
                base
            } else {
                let a: Vec<String> = args
                    .iter()
                    .map(|t| format_ty(t, int64_mode, imported))
                    .collect();
                format!("{base}<{}>", a.join(", "))
            }
        }
        Ty::Fn { params, ret } => {
            let ps: Vec<String> = params
                .iter()
                .enumerate()
                .map(|(i, p)| format!("p{i}: {}", format_ty(p, int64_mode, imported)))
                .collect();
            format!(
                "({}) => {}",
                ps.join(", "),
                format_ty(ret, int64_mode, imported)
            )
        }
        Ty::TypeVar(v) => v.clone(),
        Ty::Unknown => "unknown".into(),
    }
}

/// Collect generic type variables referenced inside a `TypeExpr`.
pub fn collect_type_vars(expr: &TypeExpr) -> Vec<String> {
    let mut vars = Vec::new();
    collect_type_vars_inner(expr, &mut vars);
    vars
}

fn collect_type_vars_inner(expr: &TypeExpr, out: &mut Vec<String>) {
    match expr {
        TypeExpr::TypeVar(v) => {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        TypeExpr::Named { args, .. } => {
            for a in args {
                collect_type_vars_inner(&a.node, out);
            }
        }
        TypeExpr::Record(fields) => {
            for f in fields {
                collect_type_vars_inner(&f.ty.node, out);
            }
        }
        TypeExpr::Tuple(elems) => {
            for e in elems {
                collect_type_vars_inner(&e.node, out);
            }
        }
        TypeExpr::TagUnion { tags, .. } => {
            for t in tags {
                for p in &t.payload {
                    collect_type_vars_inner(&p.node, out);
                }
            }
        }
        TypeExpr::Function { params, ret } => {
            for p in params {
                collect_type_vars_inner(&p.node, out);
            }
            collect_type_vars_inner(&ret.node, out);
        }
        TypeExpr::Wildcard => {}
    }
}

/// Emit `export type ...` declarations for top-level type aliases and type modules.
pub fn emit_type_decls(hir: &HirModule, int64_mode: Int64Mode, out: &mut String) {
    let imported = imported_module_aliases(hir);
    for alias in &hir.type_aliases {
        emit_alias_decl(alias, int64_mode, &imported, out);
    }
    for tm in &hir.type_modules {
        emit_type_module_decls(tm, int64_mode, &imported, out);
    }
}

fn emit_alias_decl(
    alias: &TypeAliasDecl,
    int64_mode: Int64Mode,
    imported: &BTreeSet<String>,
    out: &mut String,
) {
    let ty = Ty::from_ast(&alias.ty.node);
    let params = if alias.type_params.is_empty() {
        String::new()
    } else {
        format!("<{}>", alias.type_params.join(", "))
    };
    out.push_str(&format!(
        "export type {}{params} = {};\n",
        alias.name,
        format_ty(&ty, int64_mode, imported)
    ));
}

fn emit_type_module_decls(
    tm: &HirTypeModule,
    int64_mode: Int64Mode,
    imported: &BTreeSet<String>,
    out: &mut String,
) {
    let backing = Ty::from_ast(&tm.backing.node);
    let is_empty_ns = matches!(backing, Ty::Unit)
        || matches!(&backing, Ty::TagUnion(tags) if tags.is_empty());

    if !is_empty_ns {
        let params = if tm.type_params.is_empty() {
            String::new()
        } else {
            format!("<{}>", tm.type_params.join(", "))
        };
        let rendered = format_ty(&backing, int64_mode, imported);
        let rhs = match tm.kind {
            NominalKind::Opaque => {
                format!("({rendered}) & {{ readonly __brand: \"{}\" }}", tm.name)
            }
            NominalKind::Nominal => rendered,
        };
        out.push_str(&format!("export type {}{params} = {rhs};\n", tm.name));
    }

    for alias in &tm.type_aliases {
        emit_alias_decl(alias, int64_mode, imported, out);
    }
    for nested in &tm.nested_modules {
        emit_type_module_decls(nested, int64_mode, imported, out);
    }
}

/// Emit a complete companion `.d.ts` declaration file for `--emit=js+dts`.
pub fn emit_dts_file(
    hir: &HirModule,
    int64_mode: Int64Mode,
    runtime_specifier: &str,
    component_dts: Option<&str>,
) -> String {
    let imported = imported_module_aliases(hir);
    let mut out = String::new();
    out.push_str(&format!("import type * as _roc from \"{runtime_specifier}\";\n"));
    for imp in &hir.imports {
        if let ResolvedImport::RocModule {
            alias, import_path, ..
        } = imp
        {
            out.push_str(&format!(
                "import type * as {alias}Types from \"{import_path}\";\n"
            ));
            out.push_str(&format!("import type {{ {alias} }} from \"{import_path}\";\n"));
        }
    }
    out.push('\n');
    emit_type_decls(hir, int64_mode, &mut out);
    if !out.ends_with("\n\n") {
        out.push('\n');
    }

    for tm in &hir.type_modules {
        emit_dts_type_module_value(tm, int64_mode, &imported, &mut out);
    }

    for binding in &hir.bindings {
        emit_dts_binding(binding, int64_mode, &imported, &mut out);
    }

    if let Some(comp) = component_dts {
        out.push('\n');
        out.push_str(comp);
    }

    out
}

fn emit_dts_type_module_value(
    tm: &HirTypeModule,
    int64_mode: Int64Mode,
    imported: &BTreeSet<String>,
    out: &mut String,
) {
    out.push_str(&format!("export declare const {}: {{\n", tm.name));
    for nested in &tm.nested_modules {
        out.push_str(&format!("  readonly {}: {{\n", nested.name));
        for b in &nested.bindings {
            let ty_str = binding_ts_type(b, int64_mode, imported);
            out.push_str(&format!("    readonly {}: {ty_str};\n", b.name));
        }
        out.push_str("  };\n");
    }
    for b in &tm.bindings {
        let ty_str = binding_ts_type(b, int64_mode, imported);
        out.push_str(&format!("  readonly {}: {ty_str};\n", b.name));
    }
    out.push_str("};\n");
}

fn emit_dts_binding(
    b: &HirBinding,
    int64_mode: Int64Mode,
    imported: &BTreeSet<String>,
    out: &mut String,
) {
    let ty_str = binding_ts_type(b, int64_mode, imported);
    out.push_str(&format!("export declare const {}: {ty_str};\n", b.name));
}

fn binding_ts_type(
    b: &HirBinding,
    int64_mode: Int64Mode,
    imported: &BTreeSet<String>,
) -> String {
    b.annotation.as_ref().map_or_else(
        || "unknown".into(),
        |ann| {
            let ty = Ty::from_ast(&ann.node);
            let vars = collect_type_vars(&ann.node);
            if let Ty::Fn { params, ret } = ty {
                let generics = if vars.is_empty() {
                    String::new()
                } else {
                    format!("<{}>", vars.join(", "))
                };
                let ps: Vec<String> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| format!("p{i}: {}", format_ty(p, int64_mode, imported)))
                    .collect();
                format!(
                    "{generics}({}) => {}",
                    ps.join(", "),
                    format_ty(&ret, int64_mode, imported)
                )
            } else {
                format_ty(&ty, int64_mode, imported)
            }
        },
    )
}

#[allow(dead_code)]
fn _prim_check(_: PrimTy) {}
