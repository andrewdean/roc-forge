use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use roc_forge_hir::{
    HirBinding, HirModule, HirTypeModule, HtmlEmitConfig, ResolvedImport, to_pascal_case,
    to_snake_case,
};
use roc_forge_syntax::ast::{
    BinaryOp, Block, Expr, ListRest, NominalKind, Pattern, RecordTypeField, Stmt, StringPart,
    TagVariant, TypeAliasDecl, TypeExpr, UnaryOp,
};
use roc_forge_syntax::span::Spanned;
use roc_forge_syntax::token::NumSuffix;

/// Emit a standalone, `#![forbid(unsafe_code)]`-safe Rust source module from a lowered `HirModule`.
pub fn emit_rust_module(hir: &HirModule) -> String {
    emit_rust_module_with_options(hir, None, &HtmlEmitConfig::default())
}

/// Emit a `#![forbid(unsafe_code)]`-safe Rust module, optionally annotating functions and
/// statements with `// roc:L<line>` markers derived from the original `.roc` source.
pub fn emit_rust_module_with_source(hir: &HirModule, source: Option<&str>) -> String {
    emit_rust_module_with_options(hir, source, &HtmlEmitConfig::default())
}

/// Emit a `#![forbid(unsafe_code)]`-safe Rust module with custom HTML hypermedia configuration.
pub fn emit_rust_module_with_options(
    hir: &HirModule,
    source: Option<&str>,
    html: &HtmlEmitConfig,
) -> String {
    let mut ctx = RustEmitter::from_hir(hir, source, html.clone());
    ctx.emit_all(hir)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RustType {
    Unit,
    Bool,
    String,
    StrRef,
    U8,
    U16,
    U32,
    U64,
    U128,
    I8,
    I16,
    I32,
    I64,
    I128,
    F32,
    F64,
    Vec(Box<Self>),
    SliceRef(Box<Self>),
    BTreeMap(Box<Self>, Box<Self>),
    BTreeSet(Box<Self>),
    Result(Box<Self>, Box<Self>),
    Tuple(Vec<Self>),
    Fn(Vec<Self>, Box<Self>),
    Named(String),
    Applied(String, Vec<Self>),
    Generic(String),
    /// Untyped local binding (e.g. an unannotated lambda parameter) — conservatively treated as
    /// non-`Copy` so references inside nested `FnMut` closures emit `.clone()` safely.
    Unknown,
}

impl RustType {
    const fn is_copy(&self) -> bool {
        matches!(
            self,
            Self::Unit
                | Self::Bool
                | Self::StrRef
                | Self::SliceRef(_)
                | Self::U8
                | Self::U16
                | Self::U32
                | Self::U64
                | Self::U128
                | Self::I8
                | Self::I16
                | Self::I32
                | Self::I64
                | Self::I128
                | Self::F32
                | Self::F64
        )
    }

    const fn is_str_like(&self) -> bool {
        matches!(self, Self::String | Self::StrRef)
    }

    const fn is_float(&self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    fn named_type(&self) -> Option<&str> {
        match self {
            Self::Named(n) | Self::Applied(n, _) => Some(n.as_str()),
            _ => None,
        }
    }

    fn render(&self) -> String {
        match self {
            Self::Unit => "()".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "String".to_string(),
            Self::StrRef => "&str".to_string(),
            Self::U8 => "u8".to_string(),
            Self::U16 => "u16".to_string(),
            Self::U32 => "u32".to_string(),
            Self::U64 => "u64".to_string(),
            Self::U128 => "u128".to_string(),
            Self::I8 => "i8".to_string(),
            Self::I16 => "i16".to_string(),
            Self::I32 => "i32".to_string(),
            Self::I64 => "i64".to_string(),
            Self::I128 => "i128".to_string(),
            Self::F32 => "f32".to_string(),
            Self::F64 => "f64".to_string(),
            Self::Vec(inner) => format!("Vec<{}>", inner.render()),
            Self::SliceRef(inner) => format!("&[{}]", inner.render()),
            Self::BTreeMap(k, v) => {
                format!("std::collections::BTreeMap<{}, {}>", k.render(), v.render())
            }
            Self::BTreeSet(inner) => format!("std::collections::BTreeSet<{}>", inner.render()),
            Self::Result(ok, err) => format!("Result<{}, {}>", ok.render(), err.render()),
            Self::Tuple(items) => {
                let parts: Vec<String> = items.iter().map(Self::render).collect();
                format!("({})", parts.join(", "))
            }
            Self::Fn(params, ret) => {
                let parts: Vec<String> = params.iter().map(Self::render).collect();
                format!("impl Fn({}) -> {} + Sync", parts.join(", "), ret.render())
            }
            Self::Named(name) | Self::Generic(name) => name.clone(),
            Self::Applied(name, args) => {
                let parts: Vec<String> = args.iter().map(Self::render).collect();
                format!("{name}<{}>", parts.join(", "))
            }
            Self::Unknown => "_".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct EnumVariantInfo {
    name: String,
    payloads: Vec<RustType>,
}

#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<RustType>,
    ret: RustType,
}

#[derive(Debug, Clone)]
struct StructDecl {
    name: String,
    type_params: Vec<String>,
    is_pub: bool,
    fields: Vec<(String, RustType)>,
}

#[derive(Debug, Clone)]
struct OpaqueRecordDecl {
    name: String,
    type_params: Vec<String>,
    inner_name: String,
    is_opaque: bool,
}

#[derive(Debug, Clone)]
struct OpaqueScalarDecl {
    name: String,
    type_params: Vec<String>,
    inner_ty: RustType,
    is_opaque: bool,
}

#[derive(Debug, Clone)]
struct EnumDecl {
    name: String,
    type_params: Vec<String>,
    variants: Vec<EnumVariantInfo>,
}

#[derive(Debug, Clone)]
struct TypeAliasRust {
    name: String,
    type_params: Vec<String>,
    target: RustType,
}

#[derive(Debug, Clone)]
struct LoweredPattern {
    code: String,
    bound: Vec<(String, RustType)>,
    guards: Vec<String>,
    /// Optional bindings that came from a slice pattern (`&T` -> `.clone()`, `&[T]` -> `.to_vec()`).
    slice_rebinds: Vec<(String, bool)>,
}

impl LoweredPattern {
    fn simple(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            bound: Vec::new(),
            guards: Vec::new(),
            slice_rebinds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct LocalRustImport {
    alias: String,
    snake_segments: Vec<String>,
    exposing: Vec<String>,
}

struct RustEmitter {
    uses_html_dsl: bool,
    html: HtmlEmitConfig,
    line_starts: Vec<u32>,
    extern_rust_imports: Vec<(String, String)>,
    local_rust_imports: Vec<LocalRustImport>,
    app_main_name: Option<String>,
    current_fn_ret: Option<RustType>,
    namespace_modules: BTreeSet<String>,
    structs: BTreeMap<String, Vec<(String, RustType)>>,
    enums: BTreeMap<String, Vec<EnumVariantInfo>>,
    opaque_records: BTreeMap<String, String>,
    opaque_scalars: BTreeMap<String, RustType>,
    enum_nominals: BTreeSet<String>,
    tag_to_enums: BTreeMap<String, Vec<String>>,
    fn_sigs: BTreeMap<String, FnSig>,
    const_fns: BTreeMap<String, RustType>,
    nominal_methods: BTreeMap<String, BTreeMap<String, FnSig>>,
    nominal_method_decls: Vec<(String, Vec<String>, Vec<HirBinding>)>,
    current_impl_type: Option<String>,
    current_impl_generics: BTreeSet<String>,

    struct_decls: Vec<StructDecl>,
    opaque_record_decls: Vec<OpaqueRecordDecl>,
    opaque_scalar_decls: Vec<OpaqueScalarDecl>,
    enum_decls: Vec<EnumDecl>,
    type_alias_decls: Vec<TypeAliasRust>,
    bindings: Vec<HirBinding>,
    guard_counter: usize,
}

impl RustEmitter {
    fn from_hir(hir: &HirModule, source: Option<&str>, html: HtmlEmitConfig) -> Self {
        let line_starts = source.map_or_else(Vec::new, compute_line_starts);
        let uses_html_dsl = hir.imports.iter().any(|imp| match imp {
            ResolvedImport::BuiltinRuntime { alias } | ResolvedImport::RocModule { alias, .. } => {
                matches!(alias.as_str(), "Html" | "Attr")
            }
            ResolvedImport::ExternJs { .. } | ResolvedImport::ExternRust { .. } => false,
        });
        let extern_rust_imports: Vec<(String, String)> = hir
            .imports
            .iter()
            .filter_map(|imp| match imp {
                ResolvedImport::ExternRust { alias, rust_path } => {
                    Some((alias.clone(), rust_path.clone()))
                }
                _ => None,
            })
            .collect();
        let local_rust_imports: Vec<LocalRustImport> = hir
            .imports
            .iter()
            .filter_map(|imp| match imp {
                ResolvedImport::RocModule {
                    alias,
                    import_path,
                    exposing,
                    ..
                } if !matches!(alias.as_str(), "Html" | "Attr") => {
                    let trimmed = import_path
                        .trim_start_matches("./")
                        .trim_end_matches(".js")
                        .trim_end_matches(".ts");
                    let snake_segments: Vec<String> = trimmed
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .map(to_snake_case)
                        .collect();
                    if snake_segments.is_empty() {
                        None
                    } else {
                        Some(LocalRustImport {
                            alias: alias.clone(),
                            snake_segments,
                            exposing: exposing.clone(),
                        })
                    }
                }
                _ => None,
            })
            .collect();
        let app_main_name = hir
            .app_provides
            .iter()
            .find(|p| matches!(p.as_str(), "main!" | "main"))
            .cloned();
        let mut this = Self {
            uses_html_dsl,
            html,
            line_starts,
            extern_rust_imports,
            local_rust_imports,
            app_main_name,
            current_fn_ret: None,
            namespace_modules: BTreeSet::new(),
            structs: BTreeMap::new(),
            enums: BTreeMap::new(),
            opaque_records: BTreeMap::new(),
            opaque_scalars: BTreeMap::new(),
            enum_nominals: BTreeSet::new(),
            tag_to_enums: BTreeMap::new(),
            fn_sigs: BTreeMap::new(),
            const_fns: BTreeMap::new(),
            nominal_methods: BTreeMap::new(),
            nominal_method_decls: Vec::new(),
            current_impl_type: None,
            current_impl_generics: BTreeSet::new(),
            struct_decls: Vec::new(),
            opaque_record_decls: Vec::new(),
            opaque_scalar_decls: Vec::new(),
            enum_decls: Vec::new(),
            type_alias_decls: Vec::new(),
            bindings: Vec::new(),
            guard_counter: 0,
        };

        // Flatten empty-record / empty-tag namespace modules (e.g. `TradesDomain :: {}.{ ... }` or `E2eCommon :: [].{ ... }`).
        let mut all_aliases: Vec<TypeAliasDecl> = hir.type_aliases.clone();
        let mut all_nominals: Vec<HirTypeModule> = Vec::new();
        let mut all_bindings: Vec<HirBinding> = hir.bindings.clone();

        for tm in &hir.type_modules {
            if is_namespace_module_type(&tm.backing.node) {
                this.namespace_modules.insert(tm.name.clone());
                all_aliases.extend(tm.type_aliases.iter().cloned());
                all_nominals.extend(tm.nested_modules.iter().cloned());
                all_bindings.extend(tm.bindings.iter().cloned());
            } else {
                all_nominals.push(tm.clone());
            }
        }

        for nom in &all_nominals {
            this.register_nominal(nom);
        }
        for alias in &all_aliases {
            this.register_type_alias(alias);
        }
        for binding in &all_bindings {
            this.register_binding_sig(binding);
        }
        if this.app_main_name.is_some() {
            this.infer_borrowed_app_params(&all_bindings, &hir.expects);
        }
        this.bindings = all_bindings;
        this
    }

    /// Infer zero-copy `&str` / `&[T]` parameter types for pure read-only helper functions in
    /// `app` binaries (never changing `roc_main`, `const_fns`, module exports, or functions used
    /// as first-class values).
    fn infer_borrowed_app_params(
        &mut self,
        bindings: &[HirBinding],
        expects: &[Spanned<Expr>],
    ) {
        let mut first_class_fns = BTreeSet::new();
        for b in bindings {
            collect_first_class_idents(&b.value.node, &mut first_class_fns);
        }
        for ex in expects {
            collect_first_class_idents(&ex.node, &mut first_class_fns);
        }
        for b in bindings {
            if self.app_main_name.as_deref() == Some(b.name.as_str())
                || first_class_fns.contains(&b.name)
            {
                continue;
            }
            let Expr::Lambda { params, body } = &b.value.node else {
                continue;
            };
            let Some(sig) = self.fn_sigs.get_mut(&b.name) else {
                continue;
            };
            for (idx, pat) in params.iter().enumerate() {
                let Pattern::Ident(pname) = &pat.node else {
                    continue;
                };
                match sig.params.get(idx).cloned() {
                    Some(RustType::String) if is_str_param_read_only(pname, &body.node) => {
                        sig.params[idx] = RustType::StrRef;
                    }
                    Some(RustType::Vec(inner)) if is_slice_param_read_only(pname, &body.node) => {
                        sig.params[idx] = RustType::SliceRef(inner);
                    }
                    _ => {}
                }
            }
        }
    }

    fn register_nominal(&mut self, nom: &HirTypeModule) {
        let type_params: Vec<String> = nom.type_params.iter().map(|p| to_pascal_case(p)).collect();
        match &nom.backing.node {
            TypeExpr::Record(fields) => {
                let inner_name = format!("{}Inner", nom.name);
                let rust_fields = self.lower_record_fields(fields, &nom.name);
                let is_opaque = nom.kind == NominalKind::Opaque;
                self.structs.insert(inner_name.clone(), rust_fields.clone());
                self.opaque_records
                    .insert(nom.name.clone(), inner_name.clone());
                self.struct_decls.push(StructDecl {
                    name: inner_name.clone(),
                    type_params: type_params.clone(),
                    is_pub: !is_opaque,
                    fields: rust_fields,
                });
                self.opaque_record_decls.push(OpaqueRecordDecl {
                    name: nom.name.clone(),
                    type_params: type_params.clone(),
                    inner_name,
                    is_opaque,
                });
            }
            TypeExpr::TagUnion { tags, .. } => {
                self.enum_nominals.insert(nom.name.clone());
                self.register_enum(&nom.name, &type_params, tags);
            }
            other => {
                let inner_ty = self.lower_type_expr(other, &nom.name, false);
                let is_opaque = nom.kind == NominalKind::Opaque;
                self.opaque_scalars
                    .insert(nom.name.clone(), inner_ty.clone());
                self.opaque_scalar_decls.push(OpaqueScalarDecl {
                    name: nom.name.clone(),
                    type_params: type_params.clone(),
                    inner_ty,
                    is_opaque,
                });
            }
        }
        // Any nested items inside a nominal type module
        for alias in &nom.type_aliases {
            self.register_type_alias(alias);
        }
        for nested in &nom.nested_modules {
            self.register_nominal(nested);
        }
        if !nom.bindings.is_empty() {
            let mut methods_map = BTreeMap::new();
            for b in &nom.bindings {
                let hint_base = format!(
                    "{}{}",
                    nom.name,
                    to_pascal_case(b.name.strip_suffix('!').unwrap_or(&b.name))
                );
                if let Some(ann) = &b.annotation
                    && let TypeExpr::Function { params, ret } = &ann.node
                {
                    let rust_params: Vec<RustType> = params
                        .iter()
                        .enumerate()
                        .map(|(idx, p)| {
                            let hint = format!("{hint_base}Arg{idx}");
                            self.lower_type_expr(&p.node, &hint, false)
                        })
                        .collect();
                    let rust_ret = self.lower_type_expr(&ret.node, &hint_base, false);
                    methods_map.insert(
                        b.name.clone(),
                        FnSig {
                            params: rust_params,
                            ret: rust_ret,
                        },
                    );
                }
            }
            self.nominal_methods
                .entry(nom.name.clone())
                .or_default()
                .extend(methods_map);
            self.nominal_method_decls
                .push((nom.name.clone(), type_params, nom.bindings.clone()));
        }
    }

    fn register_type_alias(&mut self, alias: &TypeAliasDecl) {
        let type_params: Vec<String> = alias.type_params.iter().map(|p| to_pascal_case(p)).collect();
        match &alias.ty.node {
            TypeExpr::Record(fields) => {
                let rust_fields = self.lower_record_fields(fields, &alias.name);
                self.structs.insert(alias.name.clone(), rust_fields.clone());
                self.struct_decls.push(StructDecl {
                    name: alias.name.clone(),
                    type_params,
                    is_pub: true,
                    fields: rust_fields,
                });
            }
            TypeExpr::TagUnion { tags, .. } => {
                self.register_enum(&alias.name, &type_params, tags);
            }
            other => {
                let target = self.lower_type_expr(other, &alias.name, false);
                self.type_alias_decls.push(TypeAliasRust {
                    name: alias.name.clone(),
                    type_params,
                    target,
                });
            }
        }
    }

    fn register_enum(&mut self, enum_name: &str, type_params: &[String], tags: &[TagVariant]) {
        let mut variants = Vec::with_capacity(tags.len());
        for tag in tags {
            let mut payloads = Vec::with_capacity(tag.payload.len());
            for (idx, p) in tag.payload.iter().enumerate() {
                match &p.node {
                    TypeExpr::Record(fields) => {
                        let payload_struct_name = if tag.payload.len() == 1 {
                            format!("{enum_name}{}", tag.name)
                        } else {
                            format!("{enum_name}{}Payload{idx}", tag.name)
                        };
                        let rust_fields = self.lower_record_fields(fields, &payload_struct_name);
                        self.structs
                            .insert(payload_struct_name.clone(), rust_fields.clone());
                        self.struct_decls.push(StructDecl {
                            name: payload_struct_name.clone(),
                            type_params: Vec::new(),
                            is_pub: true,
                            fields: rust_fields,
                        });
                        payloads.push(RustType::Named(payload_struct_name));
                    }
                    other => {
                        let hint = format!("{enum_name}{}", tag.name);
                        payloads.push(self.lower_type_expr(other, &hint, false));
                    }
                }
            }
            self.tag_to_enums
                .entry(tag.name.clone())
                .or_default()
                .push(enum_name.to_string());
            variants.push(EnumVariantInfo {
                name: tag.name.clone(),
                payloads,
            });
        }
        self.enums.insert(enum_name.to_string(), variants.clone());
        self.enum_decls.push(EnumDecl {
            name: enum_name.to_string(),
            type_params: type_params.to_vec(),
            variants,
        });
    }

    fn register_binding_sig(&mut self, binding: &HirBinding) {
        let hint_base = to_pascal_case(binding.name.strip_suffix('!').unwrap_or(&binding.name));
        if let Some(ann) = &binding.annotation {
            match &ann.node {
                TypeExpr::Function { params, ret } => {
                    let rust_params: Vec<RustType> = params
                        .iter()
                        .enumerate()
                        .map(|(idx, p)| {
                            let hint = format!("{hint_base}Arg{idx}");
                            self.lower_type_expr(&p.node, &hint, false)
                        })
                        .collect();
                    let rust_ret = self.lower_type_expr(&ret.node, &hint_base, false);
                    self.fn_sigs.insert(
                        binding.name.clone(),
                        FnSig {
                            params: rust_params,
                            ret: rust_ret,
                        },
                    );
                }
                other => {
                    let ty = self.lower_type_expr(other, &hint_base, false);
                    self.const_fns.insert(binding.name.clone(), ty);
                }
            }
        }
    }

    fn lower_record_fields(
        &mut self,
        fields: &[RecordTypeField],
        parent_hint: &str,
    ) -> Vec<(String, RustType)> {
        fields
            .iter()
            .map(|f| {
                let hint = format!("{parent_hint}{}", to_pascal_case(&f.name));
                (
                    f.name.clone(),
                    self.lower_type_expr(&f.ty.node, &hint, false),
                )
            })
            .collect()
    }

    fn lower_type_expr(&mut self, ty: &TypeExpr, hint: &str, is_err_pos: bool) -> RustType {
        match ty {
            TypeExpr::Named {
                qualifier,
                name,
                args,
            } => {
                if name == "VNode"
                    && (self.uses_html_dsl
                        || qualifier.last().map(String::as_str) == Some("Html"))
                {
                    return RustType::Named("roc_html::VNode".to_string());
                }
                if name == "Attribute"
                    && (self.uses_html_dsl
                        || qualifier.last().map(String::as_str) == Some("Attr"))
                {
                    return RustType::Named("roc_html::Attr".to_string());
                }
                match name.as_str() {
                    "Str" => RustType::String,
                    "Bool" => RustType::Bool,
                    "U8" => RustType::U8,
                    "U16" => RustType::U16,
                    "U32" => RustType::U32,
                    "U64" => RustType::U64,
                    "U128" => RustType::U128,
                    "I8" => RustType::I8,
                    "I16" => RustType::I16,
                    "I32" => RustType::I32,
                    "I64" => RustType::I64,
                    "I128" => RustType::I128,
                    "F32" => RustType::F32,
                    "F64" | "Dec" => RustType::F64,
                    "List" => {
                        let elem = args.first().map_or(RustType::Unit, |a| {
                            self.lower_type_expr(&a.node, hint, false)
                        });
                        RustType::Vec(Box::new(elem))
                    }
                    "Dict" => {
                        let k = args.first().map_or(RustType::String, |a| {
                            self.lower_type_expr(&a.node, &format!("{hint}Key"), false)
                        });
                        let v = args.get(1).map_or(RustType::Unit, |a| {
                            self.lower_type_expr(&a.node, &format!("{hint}Val"), false)
                        });
                        RustType::BTreeMap(Box::new(k), Box::new(v))
                    }
                    "Set" => {
                        let elem = args.first().map_or(RustType::String, |a| {
                            self.lower_type_expr(&a.node, hint, false)
                        });
                        RustType::BTreeSet(Box::new(elem))
                    }
                    "Try" | "Result" => {
                        let ok = args.first().map_or(RustType::Unit, |a| {
                            self.lower_type_expr(&a.node, hint, false)
                        });
                        let err = args.get(1).map_or(RustType::Unit, |a| {
                            self.lower_type_expr(&a.node, hint, true)
                        });
                        RustType::Result(Box::new(ok), Box::new(err))
                    }
                    other => {
                        let base = if qualifier.is_empty()
                            || (qualifier.len() == 1
                                && self.namespace_modules.contains(&qualifier[0]))
                        {
                            other.to_string()
                        } else {
                            format!("{}::{other}", qualifier.join("::"))
                        };
                        if args.is_empty() {
                            RustType::Named(base)
                        } else {
                            let lowered_args = args
                                .iter()
                                .enumerate()
                                .map(|(i, a)| {
                                    self.lower_type_expr(&a.node, &format!("{hint}Arg{i}"), false)
                                })
                                .collect();
                            RustType::Applied(base, lowered_args)
                        }
                    }
                }
            }
            TypeExpr::Record(fields) if fields.is_empty() => RustType::Unit,
            TypeExpr::Record(fields) => {
                let name = format!("{hint}Record");
                if !self.structs.contains_key(&name) {
                    let rust_fields = self.lower_record_fields(fields, &name);
                    self.structs.insert(name.clone(), rust_fields.clone());
                    self.struct_decls.push(StructDecl {
                        name: name.clone(),
                        type_params: Vec::new(),
                        is_pub: true,
                        fields: rust_fields,
                    });
                }
                RustType::Named(name)
            }
            TypeExpr::TagUnion { tags, .. } => {
                let suffix = if is_err_pos { "Error" } else { "Tag" };
                let name = format!("{hint}{suffix}");
                if !self.enums.contains_key(&name) {
                    self.register_enum(&name, &[], tags);
                }
                RustType::Named(name)
            }
            TypeExpr::Tuple(items) => {
                if items.is_empty() {
                    RustType::Unit
                } else {
                    RustType::Tuple(
                        items
                            .iter()
                            .enumerate()
                            .map(|(i, t)| {
                                self.lower_type_expr(&t.node, &format!("{hint}T{i}"), false)
                            })
                            .collect(),
                    )
                }
            }
            TypeExpr::TypeVar(v) => RustType::Generic(to_pascal_case(v)),
            TypeExpr::Function { params, ret } => {
                let p = params
                    .iter()
                    .enumerate()
                    .map(|(i, t)| self.lower_type_expr(&t.node, &format!("{hint}FnArg{i}"), false))
                    .collect();
                let r = self.lower_type_expr(&ret.node, &format!("{hint}FnRet"), false);
                RustType::Fn(p, Box::new(r))
            }
            TypeExpr::Wildcard => RustType::Unit,
        }
    }

    fn type_contains_float(&self, ty: &RustType, visited: &mut BTreeSet<String>) -> bool {
        match ty {
            t if t.is_float() => true,
            RustType::Vec(inner) | RustType::BTreeSet(inner) => {
                self.type_contains_float(inner, visited)
            }
            RustType::BTreeMap(k, v) | RustType::Result(k, v) => {
                self.type_contains_float(k, visited) || self.type_contains_float(v, visited)
            }
            RustType::Tuple(items) => items
                .iter()
                .any(|item| self.type_contains_float(item, visited)),
            RustType::Applied(name, args) => {
                args.iter()
                    .any(|item| self.type_contains_float(item, visited))
                    || self.type_contains_float(&RustType::Named(name.clone()), visited)
            }
            RustType::Named(name) => {
                if !visited.insert(name.clone()) {
                    return false;
                }
                if let Some(fields) = self.structs.get(name) {
                    return fields
                        .iter()
                        .any(|(_, fty)| self.type_contains_float(fty, visited));
                }
                if let Some(variants) = self.enums.get(name) {
                    return variants.iter().any(|v| {
                        v.payloads
                            .iter()
                            .any(|pty| self.type_contains_float(pty, visited))
                    });
                }
                if let Some(inner_name) = self.opaque_records.get(name) {
                    return self.type_contains_float(&RustType::Named(inner_name.clone()), visited);
                }
                if let Some(inner_ty) = self.opaque_scalars.get(name) {
                    return self.type_contains_float(inner_ty, visited);
                }
                false
            }
            _ => false,
        }
    }

    fn derive_attr_for_named(&self, name: &str) -> &'static str {
        let mut visited = BTreeSet::new();
        if self.type_contains_float(&RustType::Named(name.to_string()), &mut visited) {
            "#[derive(Debug, Clone, PartialEq)]"
        } else {
            "#[derive(Debug, Clone, PartialEq, Eq)]"
        }
    }

    fn emit_all(&mut self, hir: &HirModule) -> String {
        let mut out = String::new();
        out.push_str(
            "//! Generated by roc-forge (--emit=rs) from Roc 0.1.0 source. Do not edit by hand.\n",
        );
        out.push_str("#![forbid(unsafe_code)]\n");
        out.push_str(
            "#![allow(dead_code, non_snake_case, unused_imports, unused_variables, unused_parens, clippy::all, clippy::pedantic)]\n\n",
        );

        if !self.extern_rust_imports.is_empty() || !self.local_rust_imports.is_empty() {
            for (alias, rust_path) in &self.extern_rust_imports {
                let _ = writeln!(out, "use {rust_path} as {alias};");
            }
            for imp in &self.local_rust_imports {
                if self.app_main_name.is_some() {
                    if imp.snake_segments.len() == 1 {
                        let m = &imp.snake_segments[0];
                        let _ = writeln!(out, "mod {m};");
                        let _ = writeln!(out, "use {m} as {};", imp.alias);
                        if !imp.exposing.is_empty() {
                            let items: Vec<String> =
                                imp.exposing.iter().map(|s| rust_ident(s)).collect();
                            let _ = writeln!(out, "use {m}::{{{}}};", items.join(", "));
                        }
                    } else {
                        let rel_file = format!("{}.rs", imp.snake_segments.join("/"));
                        let mod_ident = imp.snake_segments.join("_");
                        let _ = writeln!(out, "#[path = {rel_file:?}]");
                        let _ = writeln!(out, "mod {mod_ident};");
                        let _ = writeln!(out, "use {mod_ident} as {};", imp.alias);
                        if !imp.exposing.is_empty() {
                            let items: Vec<String> =
                                imp.exposing.iter().map(|s| rust_ident(s)).collect();
                            let _ = writeln!(out, "use {mod_ident}::{{{}}};", items.join(", "));
                        }
                    }
                } else {
                    let mod_path = imp.snake_segments.join("::");
                    let _ = writeln!(out, "use super::{mod_path} as {};", imp.alias);
                    if !imp.exposing.is_empty() {
                        let items: Vec<String> =
                            imp.exposing.iter().map(|s| rust_ident(s)).collect();
                        let _ =
                            writeln!(out, "pub use super::{mod_path}::{{{}}};", items.join(", "));
                    }
                }
            }
            out.push('\n');
        }

        if self.uses_html_dsl {
            if self.html.key_attr == "data-key" {
                out.push_str(EMBEDDED_ROC_HTML_RUNTIME);
            } else {
                out.push_str(&EMBEDDED_ROC_HTML_RUNTIME.replace("data-key", &self.html.key_attr));
            }
            out.push('\n');
        }

        // 1. Structs (record aliases, opaque inner structs, variant payload structs)
        for decl in &self.struct_decls {
            let vis = if decl.is_pub { "pub " } else { "" };
            let derive = self.derive_attr_for_named(&decl.name);
            let tp = format_type_params(&decl.type_params);
            let _ = writeln!(out, "{derive}");
            let _ = writeln!(out, "{vis}struct {}{tp} {{", decl.name);
            for (fname, fty) in &decl.fields {
                let fvis = if decl.is_pub { "pub " } else { "" };
                let _ = writeln!(out, "    {fvis}{}: {},", rust_ident(fname), fty.render());
            }
            out.push_str("}\n\n");
        }

        // 2. Opaque / nominal record wrappers
        for decl in &self.opaque_record_decls {
            let derive = self.derive_attr_for_named(&decl.name);
            let inner_vis = if decl.is_opaque { "" } else { "pub " };
            let tp = format_type_params(&decl.type_params);
            let _ = writeln!(out, "{derive}");
            let _ = writeln!(
                out,
                "pub struct {}{tp}({inner_vis}{}{tp});\n",
                decl.name, decl.inner_name
            );
        }

        // 3. Opaque / nominal scalar wrappers
        for decl in &self.opaque_scalar_decls {
            let derive = self.derive_attr_for_named(&decl.name);
            let inner_vis = if decl.is_opaque { "" } else { "pub " };
            let tp = format_type_params(&decl.type_params);
            let _ = writeln!(out, "{derive}");
            let _ = writeln!(
                out,
                "pub struct {}{tp}({inner_vis}{});\n",
                decl.name,
                decl.inner_ty.render()
            );
        }

        // 4. Enums (tag union aliases, nominal tag unions, synthesized inline error enums)
        for decl in &self.enum_decls {
            let derive = self.derive_attr_for_named(&decl.name);
            let tp = format_type_params(&decl.type_params);
            let _ = writeln!(out, "{derive}");
            let _ = writeln!(out, "pub enum {}{tp} {{", decl.name);
            for variant in &decl.variants {
                if variant.payloads.is_empty() {
                    let _ = writeln!(out, "    {},", variant.name);
                } else {
                    let rendered: Vec<String> =
                        variant.payloads.iter().map(RustType::render).collect();
                    let _ = writeln!(out, "    {}({}),", variant.name, rendered.join(", "));
                }
            }
            out.push_str("}\n\n");
        }

        // 5. Type aliases
        for decl in &self.type_alias_decls {
            let tp = format_type_params(&decl.type_params);
            let _ = writeln!(
                out,
                "pub type {}{tp} = {};\n",
                decl.name,
                decl.target.render()
            );
        }

        // 5b. Nominal type associated methods (`impl TypeName { ... }`)
        let nom_decls = self.nominal_method_decls.clone();
        for (nom_name, type_params, methods) in &nom_decls {
            let prev_impl = self.current_impl_type.replace(nom_name.clone());
            let prev_gens = std::mem::replace(
                &mut self.current_impl_generics,
                type_params.iter().cloned().collect(),
            );
            let impl_hdr = if type_params.is_empty() {
                format!("impl {nom_name} {{")
            } else {
                let bounds: Vec<String> = type_params
                    .iter()
                    .map(|p| format!("{p}: Clone + PartialEq"))
                    .collect();
                format!(
                    "impl<{}> {nom_name}<{}> {{",
                    bounds.join(", "),
                    type_params.join(", ")
                )
            };
            let _ = writeln!(out, "{impl_hdr}");
            for binding in methods {
                let sig = self
                    .nominal_methods
                    .get(nom_name)
                    .and_then(|m| m.get(&binding.name))
                    .cloned();
                self.emit_binding_with_sig(binding, sig, None, &rust_ident(&binding.name), 1, &mut out);
            }
            self.current_impl_type = prev_impl;
            self.current_impl_generics = prev_gens;
            out.push_str("}\n\n");
        }

        // 6. Functions & value bindings
        let bindings = self.bindings.clone();
        for binding in &bindings {
            self.emit_binding(binding, &mut out);
        }

        // 6b. Executable `fn main()` wrapper when `app [main!]` is declared
        if let Some(main_name) = self.app_main_name.clone() {
            self.emit_app_entrypoint(&main_name, &mut out);
        }

        // 7. `expect` blocks -> `#[cfg(test)] mod tests`
        let mut all_expects = hir.expects.clone();
        for tm in &hir.type_modules {
            all_expects.extend(tm.expects.iter().cloned());
        }
        if !all_expects.is_empty() {
            out.push_str("#[cfg(test)]\nmod tests {\n    use super::*;\n");
            for (idx, exp) in all_expects.iter().enumerate() {
                let mut locals = BTreeMap::new();
                let body = self.emit_expr(&exp.node, Some(&RustType::Bool), &mut locals, 2);
                let _ = writeln!(
                    out,
                    "\n    #[test]\n    fn expect_{}() {{\n        assert!({body});\n    }}",
                    idx + 1
                );
            }
            out.push_str("}\n");
        }

        out
    }

    fn emit_app_entrypoint(&self, main_name: &str, out: &mut String) {
        let ret_ty = self.fn_sigs.get(main_name).map(|s| &s.ret);
        out.push_str("fn main() -> std::process::ExitCode {\n");
        out.push_str("    let argv: Vec<String> = std::env::args().skip(1).collect();\n");
        if let Some(RustType::Result(_, err_ty)) = ret_ty {
            if let RustType::Named(enum_name) = err_ty.as_ref()
                && self
                    .enums
                    .get(enum_name)
                    .is_some_and(|vs| vs.iter().any(|v| v.name == "Exit"))
            {
                let _ = writeln!(out, "    match roc_main(argv) {{");
                let _ = writeln!(out, "        Ok(()) => std::process::ExitCode::SUCCESS,");
                let _ = writeln!(
                    out,
                    "        Err({enum_name}::Exit(code)) => std::process::ExitCode::from(code as u8),"
                );
                let _ = writeln!(out, "    }}");
            } else {
                out.push_str("    match roc_main(argv) {\n");
                out.push_str("        Ok(()) => std::process::ExitCode::SUCCESS,\n");
                out.push_str("        Err(err) => {\n");
                out.push_str("            eprintln!(\"{err:?}\");\n");
                out.push_str("            std::process::ExitCode::FAILURE\n");
                out.push_str("        }\n");
                out.push_str("    }\n");
            }
        } else {
            out.push_str("    let _ = roc_main(argv);\n");
            out.push_str("    std::process::ExitCode::SUCCESS\n");
        }
        out.push_str("}\n\n");
    }

    fn emit_binding(&mut self, binding: &HirBinding, out: &mut String) {
        let fn_name = if self.app_main_name.as_deref() == Some(binding.name.as_str()) {
            "roc_main".to_string()
        } else {
            rust_ident(&binding.name)
        };
        let sig = self.fn_sigs.get(&binding.name).cloned();
        let const_ty = self.const_fns.get(&binding.name).cloned();
        self.emit_binding_with_sig(binding, sig, const_ty, &fn_name, 0, out);
    }

    fn emit_binding_with_sig(
        &mut self,
        binding: &HirBinding,
        sig_opt: Option<FnSig>,
        const_ty_opt: Option<RustType>,
        fn_name: &str,
        base_indent: usize,
        out: &mut String,
    ) {
        let pad = "    ".repeat(base_indent);
        let body_pad = "    ".repeat(base_indent + 1);
        if let Some(sig) = sig_opt
            && let Expr::Lambda { params, body } = &binding.value.node
        {
            let prev_ret = self.current_fn_ret.replace(sig.ret.clone());
            let mut locals = BTreeMap::new();
            let mut param_strs = Vec::with_capacity(params.len());
            let mut preamble = Vec::new();

            for (idx, pat) in params.iter().enumerate() {
                let pty = sig.params.get(idx).cloned().unwrap_or(RustType::Unit);
                match &pat.node {
                    Pattern::Ident(name) => {
                        let rname = rust_ident(name);
                        locals.insert(name.clone(), pty.clone());
                        param_strs.push(format!("{rname}: {}", pty.render()));
                    }
                    Pattern::Wildcard | Pattern::Unit => {
                        param_strs.push(format!("_: {}", pty.render()));
                    }
                    Pattern::NominalUnwrap { path, inner } => {
                        let nom_name = path.last().map_or("", String::as_str);
                        if self.enum_nominals.contains(nom_name) {
                            // Nominal tag union emitted directly as `pub enum`.
                            match &inner.node {
                                Pattern::Ident(inner_name) => {
                                    let rname = rust_ident(inner_name);
                                    locals.insert(inner_name.clone(), pty.clone());
                                    param_strs.push(format!("{rname}: {}", pty.render()));
                                }
                                Pattern::Wildcard => {
                                    param_strs.push(format!("_: {}", pty.render()));
                                }
                                _ => {
                                    let arg_name = format!("_arg{idx}");
                                    param_strs.push(format!("{arg_name}: {}", pty.render()));
                                    let lp = self.emit_pattern(&inner.node, Some(&pty));
                                    for (bname, bty) in lp.bound {
                                        locals.insert(bname, bty);
                                    }
                                    preamble.push(format!("let {} = {arg_name};", lp.code));
                                }
                            }
                        } else {
                            let arg_name = format!("_arg{idx}");
                            param_strs.push(format!("{arg_name}: {}", pty.render()));
                            let inner_ty = self
                                .opaque_records
                                .get(nom_name)
                                .map(|s| RustType::Named(s.clone()))
                                .or_else(|| self.opaque_scalars.get(nom_name).cloned())
                                .unwrap_or_else(|| pty.clone());
                            let lp = self.emit_pattern(&inner.node, Some(&inner_ty));
                            for (bname, bty) in lp.bound {
                                locals.insert(bname, bty);
                            }
                            preamble.push(format!("let {} = {arg_name}.0;", lp.code));
                        }
                    }
                    _ => {
                        let arg_name = format!("_arg{idx}");
                        param_strs.push(format!("{arg_name}: {}", pty.render()));
                        let lp = self.emit_pattern(&pat.node, Some(&pty));
                        for (bname, bty) in lp.bound {
                            locals.insert(bname, bty);
                        }
                        preamble.push(format!("let {} = {arg_name};", lp.code));
                    }
                }
            }

            let generics = format_fn_generics(&sig, &self.current_impl_generics);
            let loc = self.roc_line_comment(binding.span.start.0);
            let _ = writeln!(
                out,
                "{pad}pub fn {fn_name}{generics}({}) -> {} {{{loc}",
                param_strs.join(", "),
                sig.ret.render()
            );
            for line in &preamble {
                let _ = writeln!(out, "{body_pad}{line}");
            }
            if let Expr::Block(block) = &body.node {
                self.emit_block_inner(block, Some(&sig.ret), &mut locals, base_indent, out);
            } else {
                let body_str =
                    self.emit_expr(&body.node, Some(&sig.ret), &mut locals, base_indent + 1);
                let _ = writeln!(out, "{body_pad}{body_str}");
            }
            self.current_fn_ret = prev_ret;
            let _ = writeln!(out, "{pad}}}\n");
            return;
        }

        // 0-arg value binding (e.g. `all_trade_columns : List(Str)`)
        let ret_ty = const_ty_opt
            .unwrap_or_else(|| self.infer_expr_type(&binding.value.node, &BTreeMap::new()));
        let mut locals = BTreeMap::new();
        let loc = self.roc_line_comment(binding.span.start.0);
        let _ = writeln!(out, "{pad}pub fn {fn_name}() -> {} {{{loc}", ret_ty.render());
        if let Expr::Block(block) = &binding.value.node {
            self.emit_block_inner(block, Some(&ret_ty), &mut locals, base_indent, out);
        } else {
            let body_str =
                self.emit_expr(&binding.value.node, Some(&ret_ty), &mut locals, base_indent + 1);
            let _ = writeln!(out, "{body_pad}{body_str}");
        }
        let _ = writeln!(out, "{pad}}}\n");
    }

    fn emit_expr(
        &mut self,
        expr: &Expr,
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        match expr {
            Expr::Int { raw, suffix } => {
                if let Some(suf) = suffix {
                    format!("{raw}{}", rust_num_suffix(suf))
                } else if expected.is_some_and(RustType::is_float) && !raw.contains('.') {
                    format!("{raw}.0")
                } else {
                    raw.clone()
                }
            }
            Expr::Float { raw, suffix } => match suffix {
                Some(NumSuffix::F32) => format!("{raw}f32"),
                Some(NumSuffix::F64) => format!("{raw}f64"),
                _ => raw.clone(),
            },
            Expr::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            Expr::String(parts) => self.emit_string(parts, locals, indent),
            Expr::Ident(name) | Expr::VarIdent(name) => {
                if self.const_fns.contains_key(name) {
                    format!("{}()", rust_ident(name))
                } else if let Some(ty) = locals.get(name) {
                    let rname = rust_ident(name);
                    if matches!(ty, RustType::StrRef) && matches!(expected, Some(RustType::String)) {
                        format!("{rname}.to_string()")
                    } else if matches!(ty, RustType::SliceRef(_))
                        && matches!(expected, Some(RustType::Vec(_)))
                    {
                        format!("{rname}.to_vec()")
                    } else if ty.is_copy() || expected.is_some_and(RustType::is_copy) {
                        rname
                    } else {
                        format!("{rname}.clone()")
                    }
                } else {
                    rust_ident(name)
                }
            }
            Expr::Tag(tag) => self.emit_tag_unit(tag, expected),
            Expr::Qualified { path, member } => {
                if path.len() == 1 && self.namespace_modules.contains(&path[0]) {
                    if self.const_fns.contains_key(member) {
                        format!("{}()", rust_ident(member))
                    } else {
                        rust_ident(member)
                    }
                } else {
                    format!("{}::{}", path.join("::"), rust_ident(member))
                }
            }
            Expr::NominalWrap { path, inner } => {
                let nom_name = path.last().map_or("", String::as_str);
                if let Some(inner_struct) = self.opaque_records.get(nom_name).cloned() {
                    let inner_ty = RustType::Named(inner_struct);
                    let inner_code = self.emit_expr(&inner.node, Some(&inner_ty), locals, indent);
                    format!("{nom_name}({inner_code})")
                } else if self.enum_nominals.contains(nom_name) {
                    let enum_ty = RustType::Named(nom_name.to_string());
                    self.emit_expr(&inner.node, Some(&enum_ty), locals, indent)
                } else if let Some(inner_ty) = self.opaque_scalars.get(nom_name).cloned() {
                    let inner_code = self.emit_expr(&inner.node, Some(&inner_ty), locals, indent);
                    format!("{nom_name}({inner_code})")
                } else {
                    let inner_code = self.emit_expr(&inner.node, expected, locals, indent);
                    format!("{nom_name}({inner_code})")
                }
            }
            Expr::List(items) => {
                let elem_ty = match expected {
                    Some(RustType::Vec(inner)) => Some(inner.as_ref()),
                    _ => None,
                };
                let parts: Vec<String> = items
                    .iter()
                    .map(|it| self.emit_expr(&it.node, elem_ty, locals, indent))
                    .collect();
                format!("vec![{}]", parts.join(", "))
            }
            Expr::Tuple(items) => {
                let parts: Vec<String> = items
                    .iter()
                    .enumerate()
                    .map(|(i, it)| {
                        let exp = match expected {
                            Some(RustType::Tuple(ts)) => ts.get(i),
                            _ => None,
                        };
                        self.emit_expr(&it.node, exp, locals, indent)
                    })
                    .collect();
                format!("({})", parts.join(", "))
            }
            Expr::Record { spread, fields } => {
                if spread.is_none() && fields.is_empty() {
                    "()".to_string()
                } else {
                    self.emit_record(spread.as_deref(), fields, expected, locals, indent)
                }
            }
            Expr::Call { callee, args } => {
                self.emit_call(&callee.node, args, expected, locals, indent)
            }
            Expr::FieldAccess { target, field } => {
                let target_ty = self.infer_expr_type(&target.node, locals);
                let field_ty = self.lookup_field_type(&target_ty, field);
                let base = self.emit_receiver(&target.node, locals, indent);
                let access = format!("{base}.{}", rust_ident(field));
                if field_ty.as_ref().is_some_and(RustType::is_copy)
                    || expected.is_some_and(RustType::is_copy)
                {
                    access
                } else {
                    format!("{access}.clone()")
                }
            }
            Expr::TupleIndex { target, index } => {
                let base = self.emit_receiver(&target.node, locals, indent);
                format!("{base}.{index}")
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => self.emit_method_call(&receiver.node, method, args, locals, indent),
            Expr::Unary { op, expr } => {
                let inner_exp = match op {
                    UnaryOp::Not => Some(&RustType::Bool),
                    UnaryOp::Neg => expected,
                };
                let inner = self.emit_expr(&expr.node, inner_exp, locals, indent);
                match op {
                    UnaryOp::Not => format!("!{inner}"),
                    UnaryOp::Neg => format!("-({inner})"),
                }
            }
            Expr::Binary { op, lhs, rhs } => {
                self.emit_binary(*op, &lhs.node, &rhs.node, expected, locals, indent)
            }
            Expr::Try(inner) => {
                let code = self.emit_expr(&inner.node, None, locals, indent);
                format!("{code}?")
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => self.emit_if(&cond.node, &then_branch.node, else_branch.as_deref(), expected, locals, indent),
            Expr::Match { scrutinee, arms } => {
                self.emit_match(&scrutinee.node, arms, expected, locals, indent)
            }
            Expr::Block(block) => self.emit_block(block, expected, locals, indent),
            Expr::Lambda { params, body } => {
                let mut inner_locals = locals.clone();
                let mut pnames = Vec::with_capacity(params.len());
                for pat in params {
                    match &pat.node {
                        Pattern::Ident(n) => {
                            pnames.push(rust_ident(n));
                            inner_locals.insert(n.clone(), RustType::Unknown);
                        }
                        Pattern::Tuple(elems) => {
                            let lp = self.emit_pattern(&Pattern::Tuple(elems.clone()), None);
                            for (bname, bty) in lp.bound {
                                inner_locals.insert(bname, bty);
                            }
                            pnames.push(lp.code);
                        }
                        _ => pnames.push("_".to_string()),
                    }
                }
                let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                format!("|{}| {body_code}", pnames.join(", "))
            }
            Expr::Return(inner) => {
                let ret_exp = self.current_fn_ret.clone().or_else(|| expected.cloned());
                let code = self.emit_expr(&inner.node, ret_exp.as_ref(), locals, indent);
                format!("return {code}")
            }
            Expr::Break => "break".to_string(),
        }
    }

    fn emit_if(
        &mut self,
        cond: &Expr,
        then_branch: &Expr,
        else_branch: Option<&Spanned<Expr>>,
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let pad = "    ".repeat(indent);
        let inner_pad = "    ".repeat(indent + 1);
        let cond_code = self.emit_expr(cond, Some(&RustType::Bool), locals, indent);
        let then_block = match then_branch {
            Expr::Block(block) => self.emit_block(block, expected, locals, indent),
            other => {
                let code = self.emit_expr(other, expected, locals, indent + 1);
                format!("{{\n{inner_pad}{code}\n{pad}}}")
            }
        };
        match else_branch.map(|e| &e.node) {
            None => format!("if {cond_code} {then_block}"),
            Some(Expr::If {
                cond: ec,
                then_branch: et,
                else_branch: ee,
            }) => {
                let nested = self.emit_if(&ec.node, &et.node, ee.as_deref(), expected, locals, indent);
                format!("if {cond_code} {then_block} else {nested}")
            }
            Some(Expr::Block(block)) => {
                let else_block = self.emit_block(block, expected, locals, indent);
                format!("if {cond_code} {then_block} else {else_block}")
            }
            Some(other) => {
                let code = self.emit_expr(other, expected, locals, indent + 1);
                format!("if {cond_code} {then_block} else {{\n{inner_pad}{code}\n{pad}}}")
            }
        }
    }

    /// Emit a receiver expression without trailing `.clone()` on simple local/field paths.
    fn emit_receiver(
        &mut self,
        expr: &Expr,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        match expr {
            Expr::Ident(name) | Expr::VarIdent(name) if !self.const_fns.contains_key(name) => {
                rust_ident(name)
            }
            Expr::FieldAccess { target, field } => {
                let base = self.emit_receiver(&target.node, locals, indent);
                format!("{base}.{}", rust_ident(field))
            }
            other => self.emit_expr(other, None, locals, indent),
        }
    }

    fn emit_string(
        &mut self,
        parts: &[StringPart],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        if parts.is_empty() {
            return "String::new()".to_string();
        }
        if let [StringPart::Literal(s)] = parts {
            return format!("{s:?}.to_string()");
        }
        let mut fmt_str = String::new();
        let mut fmt_args = Vec::new();
        for part in parts {
            match part {
                StringPart::Literal(s) => {
                    for ch in s.chars() {
                        if ch == '{' {
                            fmt_str.push_str("{{");
                        } else if ch == '}' {
                            fmt_str.push_str("}}");
                        } else {
                            fmt_str.push(ch);
                        }
                    }
                }
                StringPart::Interp(e) => {
                    fmt_str.push_str("{}");
                    fmt_args.push(self.emit_receiver(&e.node, locals, indent));
                }
            }
        }
        if fmt_args.is_empty() {
            format!("{fmt_str:?}.to_string()")
        } else {
            format!("format!({fmt_str:?}, {})", fmt_args.join(", "))
        }
    }

    fn emit_tag_unit(&self, tag: &str, expected: Option<&RustType>) -> String {
        if matches!(tag, "Ok" | "Err") {
            return tag.to_string();
        }
        if let Some(enum_name) = self.resolve_enum_for_tag(tag, expected) {
            format!("{enum_name}::{tag}")
        } else {
            tag.to_string()
        }
    }

    fn resolve_enum_for_tag(&self, tag: &str, expected: Option<&RustType>) -> Option<String> {
        if let Some(enum_name) = expected.and_then(RustType::named_type)
            && let Some(variants) = self.enums.get(enum_name)
            && variants.iter().any(|v| v.name == tag)
        {
            return Some(enum_name.to_string());
        }
        if let Some(candidates) = self.tag_to_enums.get(tag)
            && let Some(first) = candidates.first()
        {
            return Some(first.clone());
        }
        None
    }

    fn emit_record(
        &mut self,
        spread: Option<&Spanned<Expr>>,
        fields: &[roc_forge_syntax::ast::RecordFieldExpr],
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let struct_name = self.resolve_struct_name(spread, fields, expected, locals);
        let field_types: BTreeMap<String, RustType> = struct_name
            .as_ref()
            .and_then(|s| self.structs.get(s))
            .map(|fs| fs.iter().cloned().collect())
            .unwrap_or_default();

        let mut rendered_fields: Vec<String> = fields
            .iter()
            .map(|f| {
                let fty = field_types.get(&f.name);
                let val = self.emit_expr(&f.value.node, fty, locals, indent);
                format!("{}: {val}", rust_ident(&f.name))
            })
            .collect();

        if let Some(sp) = spread {
            let spread_code = self.emit_expr(
                &sp.node,
                struct_name.as_ref().map(|s| RustType::Named(s.clone())).as_ref(),
                locals,
                indent,
            );
            rendered_fields.push(format!("..{spread_code}"));
        }

        let name = struct_name.unwrap_or_else(|| "UnknownRecord".to_string());
        format!("{name} {{ {} }}", rendered_fields.join(", "))
    }

    fn resolve_struct_name(
        &self,
        spread: Option<&Spanned<Expr>>,
        fields: &[roc_forge_syntax::ast::RecordFieldExpr],
        expected: Option<&RustType>,
        locals: &BTreeMap<String, RustType>,
    ) -> Option<String> {
        if let Some(RustType::Named(name)) = expected
            && self.structs.contains_key(name)
        {
            return Some(name.clone());
        }
        if let Some(sp) = spread
            && let RustType::Named(name) = self.infer_expr_type(&sp.node, locals)
            && self.structs.contains_key(&name)
        {
            return Some(name);
        }
        let target_names: BTreeSet<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        self.structs
            .iter()
            .find(|(_, sfields)| {
                let sset: BTreeSet<&str> = sfields.iter().map(|(n, _)| n.as_str()).collect();
                sset == target_names
            })
            .map(|(name, _)| name.clone())
    }

    fn emit_call(
        &mut self,
        callee: &Expr,
        args: &[Spanned<Expr>],
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        // 1. Tag constructor (`Ok(...)`, `Err(...)`, `Approved(...)`, `FetchArrowPage(...)`)
        if let Expr::Tag(tag) = callee {
            if tag == "Ok" {
                let ok_ty = match expected {
                    Some(RustType::Result(ok, _)) => Some(ok.as_ref()),
                    _ => None,
                };
                let arg_code = args
                    .first()
                    .map_or_else(|| "()".to_string(), |a| self.emit_expr(&a.node, ok_ty, locals, indent));
                return format!("Ok({arg_code})");
            }
            if tag == "Err" {
                let err_ty = match expected {
                    Some(RustType::Result(_, err)) => Some(err.as_ref()),
                    _ => None,
                };
                let arg_code = args.first().map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, err_ty, locals, indent),
                );
                return format!("Err({arg_code})");
            }
            if let Some(enum_name) = self.resolve_enum_for_tag(tag, expected) {
                let payload_tys = self
                    .enums
                    .get(&enum_name)
                    .and_then(|vs| vs.iter().find(|v| v.name == *tag))
                    .map(|v| v.payloads.clone())
                    .unwrap_or_default();
                let rendered: Vec<String> = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| self.emit_expr(&a.node, payload_tys.get(i), locals, indent))
                    .collect();
                return format!("{enum_name}::{tag}({})", rendered.join(", "));
            }
        }

        // 2. Built-in `Html.*`, `Attr.*`, `List.*`, and `Str.*` calls (including desugared pipes `|>`)
        if let Expr::Qualified { path, member } = callee
            && path.len() == 1
        {
            if path[0] == "Html" {
                return self.emit_html_stdlib(member, args, locals, indent);
            }
            if path[0] == "Attr" {
                return self.emit_attr_stdlib(member, args, locals, indent);
            }
            if path[0] == "List" {
                return self.emit_list_stdlib(member, args, locals, indent);
            }
            if path[0] == "Dict" {
                return self.emit_dict_stdlib(member, args, locals, indent);
            }
            if path[0] == "Set" {
                return self.emit_set_stdlib(member, args, locals, indent);
            }
            if path[0] == "Str" {
                return self.emit_str_stdlib(member, args, locals, indent);
            }
            if path[0] == "Try" {
                return self.emit_try_stdlib(member, args, locals, indent);
            }
        }

        // 2b. Built-in `crash(...)` and `dbg(...)`
        if let Expr::Ident(name) = callee {
            if name == "crash" {
                let msg = args.first().map_or_else(
                    || "\"roc crash\"".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                return format!("panic!(\"{{}}\", {msg})");
            }
            if name == "dbg" {
                let val = args.first().map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                return format!("dbg!({val})");
            }
            if name == "echo!" {
                let msg = args.first().map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                return format!("println!(\"{{}}\", {msg})");
            }
        }

        // 3. Regular module, nominal associated fn, or local function call
        let (param_tys, callee_code) = match callee {
            Expr::Ident(n) => {
                if let Some(impl_ty) = self.current_impl_type.as_deref()
                    && let Some(sig) = self
                        .nominal_methods
                        .get(impl_ty)
                        .and_then(|m| m.get(n.as_str()))
                {
                    (sig.params.clone(), format!("Self::{}", rust_ident(n)))
                } else {
                    let params = self
                        .fn_sigs
                        .get(n.as_str())
                        .map(|sig| sig.params.clone())
                        .unwrap_or_default();
                    (params, rust_ident(n))
                }
            }
            Expr::Qualified { path, member }
                if path.len() == 1 && self.namespace_modules.contains(&path[0]) =>
            {
                let params = self
                    .fn_sigs
                    .get(member.as_str())
                    .map(|sig| sig.params.clone())
                    .unwrap_or_default();
                (params, rust_ident(member))
            }
            Expr::Qualified { path, member }
                if path.len() == 1 && self.nominal_methods.contains_key(&path[0]) =>
            {
                let params = self
                    .nominal_methods
                    .get(&path[0])
                    .and_then(|m| m.get(member.as_str()))
                    .map(|sig| sig.params.clone())
                    .unwrap_or_default();
                (params, format!("{}::{}", path[0], rust_ident(member)))
            }
            other => (Vec::new(), self.emit_expr(other, None, locals, indent)),
        };
        let rendered_args: Vec<String> = args
            .iter()
            .enumerate()
            .map(|(i, a)| match param_tys.get(i) {
                Some(RustType::StrRef) => self.emit_str_ref_arg(&a.node, locals, indent),
                Some(RustType::SliceRef(inner)) => {
                    self.emit_slice_ref_arg(&a.node, inner, locals, indent)
                }
                other => self.emit_expr(&a.node, other, locals, indent),
            })
            .collect();
        format!("{callee_code}({})", rendered_args.join(", "))
    }

    fn emit_html_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let attr_vec_ty = RustType::Vec(Box::new(RustType::Named("roc_html::Attr".into())));
        let node_ty = RustType::Named("roc_html::VNode".into());
        let node_vec_ty = RustType::Vec(Box::new(node_ty.clone()));
        match member {
            "none" => "roc_html::none()".to_string(),
            "text" => {
                let s = args.first().map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                format!("roc_html::text({s})")
            }
            "fragment" => {
                let c = args.first().map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&node_vec_ty), locals, indent),
                );
                format!("roc_html::fragment({c})")
            }
            "to_html" => {
                let n = args.first().map_or_else(
                    || "roc_html::none()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&node_ty), locals, indent),
                );
                format!("{n}.to_html()")
            }
            "keyed" => {
                let tag = args.first().map_or_else(
                    || "\"div\".to_string()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                let key = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                let attrs = args.get(2).map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&attr_vec_ty), locals, indent),
                );
                let children = args.get(3).map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&node_vec_ty), locals, indent),
                );
                format!("roc_html::keyed({tag}, {key}, {attrs}, {children})")
            }
            "node" => {
                let tag = args.first().map_or_else(
                    || "\"div\".to_string()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                let attrs = args.get(1).map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&attr_vec_ty), locals, indent),
                );
                let children = args.get(2).map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&node_vec_ty), locals, indent),
                );
                format!("roc_html::el({tag}, {attrs}, {children})")
            }
            tag_fn => {
                let tag_name = match tag_fn {
                    "main_" => "main",
                    "svg_text" => "text",
                    other => other,
                };
                let attrs = args.first().map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&attr_vec_ty), locals, indent),
                );
                let children = args.get(1).map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&node_vec_ty), locals, indent),
                );
                format!("roc_html::el({tag_name:?}.to_string(), {attrs}, {children})")
            }
        }
    }

    fn emit_attr_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let str_arg = |this: &mut Self, idx: usize, locals: &mut BTreeMap<String, RustType>| {
            args.get(idx).map_or_else(
                || "String::new()".to_string(),
                |a| this.emit_expr(&a.node, Some(&RustType::String), locals, indent),
            )
        };
        let bool_arg = |this: &mut Self, idx: usize, locals: &mut BTreeMap<String, RustType>| {
            args.get(idx).map_or_else(
                || "false".to_string(),
                |a| this.emit_expr(&a.node, Some(&RustType::Bool), locals, indent),
            )
        };
        match member {
            "none" => "roc_html::Attr::None".to_string(),
            "attr" => {
                let k = str_arg(self, 0, locals);
                let v = str_arg(self, 1, locals);
                format!("roc_html::attr({k}, {v})")
            }
            "data" => {
                let k = str_arg(self, 0, locals);
                let v = str_arg(self, 1, locals);
                format!("roc_html::data({k}, {v})")
            }
            "style" => {
                let k = str_arg(self, 0, locals);
                let v = str_arg(self, 1, locals);
                format!("roc_html::style({k}, {v})")
            }
            "disabled" => {
                let b = bool_arg(self, 0, locals);
                format!("roc_html::bool_attr(\"disabled\".to_string(), {b})")
            }
            "hidden" => {
                let b = bool_arg(self, 0, locals);
                format!("roc_html::bool_attr(\"hidden\".to_string(), {b})")
            }
            "selected" => {
                let b = bool_arg(self, 0, locals);
                format!("roc_html::bool_attr(\"selected\".to_string(), {b})")
            }
            "aria_pressed" => {
                let b = bool_arg(self, 0, locals);
                format!("roc_html::aria_pressed({b})")
            }
            "colspan" => {
                let n = args.first().map_or_else(
                    || "1".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("roc_html::attr(\"colspan\".to_string(), ({n}).to_string())")
            }
            "tabindex" => {
                let n = args.first().map_or_else(
                    || "0".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::I64), locals, indent),
                );
                format!("roc_html::attr(\"tabindex\".to_string(), ({n}).to_string())")
            }
            named => {
                let prefix = &self.html.hypermedia_prefix;
                let attr_name: String = match named {
                    "type_" => "type".to_string(),
                    "aria_label" => "aria-label".to_string(),
                    "view_box" => "viewBox".to_string(),
                    "hm_get" => format!("{prefix}get"),
                    "hm_post" => format!("{prefix}post"),
                    "hm_target" => format!("{prefix}target"),
                    "hm_swap" => format!("{prefix}swap"),
                    "hm_key" | "key" => self.html.key_attr.clone(),
                    "hm_trigger" => format!("{prefix}trigger"),
                    "hm_include" => format!("{prefix}include"),
                    "hm_push_url" => format!("{prefix}push-url"),
                    other => other.to_string(),
                };
                let v = str_arg(self, 0, locals);
                format!("roc_html::attr({attr_name:?}.to_string(), {v})")
            }
        }
    }

    fn emit_list_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let list_expr = args.first();
        let list_ty = list_expr.map(|e| self.infer_expr_type(&e.node, locals));
        let elem_ty = match list_ty {
            Some(RustType::Vec(inner)) => *inner,
            _ => RustType::String,
        };
        let list_code = list_expr
            .map_or_else(|| "Vec::new()".to_string(), |e| self.emit_expr(&e.node, None, locals, indent));

        match member {
            "first" => format!("{list_code}.first().cloned().ok_or_else(|| \"ListWasEmpty\".to_string())"),
            "last" => format!("{list_code}.last().cloned().ok_or_else(|| \"ListWasEmpty\".to_string())"),
            "get" => {
                let idx = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{list_code}.get({idx} as usize).cloned().ok_or_else(|| \"OutOfBounds\".to_string())")
            }
            "single" => {
                let item = args.first().map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("vec![{item}]")
            }
            "repeat" => {
                let val = args.first().map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                let count = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("vec![{val}; {count} as usize]")
            }
            "take_first" => {
                let n = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{list_code}.into_iter().take({n} as usize).collect::<Vec<_>>()")
            }
            "take_last" => {
                let n = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{{ let _v = {list_code}; let _n = ({n} as usize); _v[_v.len().saturating_sub(_n)..].to_vec() }}")
            }
            "drop_first" => {
                let n = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{list_code}.into_iter().skip({n} as usize).collect::<Vec<_>>()")
            }
            "drop_last" => {
                let n = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{{ let _v = {list_code}; let _n = ({n} as usize); _v[.._v.len().saturating_sub(_n)].to_vec() }}")
            }
            "sublist" => {
                let (start_code, len_code) = if let Some(spec) = args.get(1)
                    && let Expr::Record { fields, .. } = &spec.node
                {
                    let s = fields
                        .iter()
                        .find(|f| f.name == "start")
                        .map_or_else(|| "0u64".to_string(), |f| self.emit_expr(&f.value.node, Some(&RustType::U64), locals, indent));
                    let l = fields
                        .iter()
                        .find(|f| f.name == "len")
                        .map_or_else(|| "0u64".to_string(), |f| self.emit_expr(&f.value.node, Some(&RustType::U64), locals, indent));
                    (s, l)
                } else {
                    ("0u64".to_string(), "0u64".to_string())
                };
                format!("{{ let _v = {list_code}; let _s = ({start_code} as usize).min(_v.len()); let _e = _s.saturating_add({len_code} as usize).min(_v.len()); _v[_s.._e].to_vec() }}")
            }
            "join" => format!("{list_code}.into_iter().flatten().collect::<Vec<_>>()"),
            "sort_asc" => format!("{{ let mut _v = {list_code}; _v.sort(); _v }}"),
            "sort_desc" => format!("{{ let mut _v = {list_code}; _v.sort_by(|a, b| b.cmp(a)); _v }}"),
            "sum" => format!("{list_code}.into_iter().sum()"),
            "prepend" => {
                let item = args.get(1).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&elem_ty), locals, indent),
                );
                format!("{{ let mut _v = {list_code}; _v.insert(0, {item}); _v }}")
            }
            "count_if" => {
                if let Some(pred_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &pred_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty.clone());
                    let body_code = self.emit_expr(&body.node, Some(&RustType::Bool), &mut inner_locals, indent);
                    let bind_line = if elem_ty.is_copy() {
                        format!("let {rparam} = *{rparam};")
                    } else {
                        format!("let {rparam} = {rparam}.clone();")
                    };
                    return format!("({list_code}.into_iter().filter(|{rparam}| {{ {bind_line} {body_code} }}).count() as u64)");
                }
                let pred = args
                    .get(1)
                    .map_or_else(|| "|_| false".to_string(), |a| self.emit_expr(&a.node, None, locals, indent));
                format!("({list_code}.into_iter().filter(|x| ({pred})(x.clone())).count() as u64)")
            }
            "find_first" => {
                if let Some(pred_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &pred_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty.clone());
                    let body_code = self.emit_expr(&body.node, Some(&RustType::Bool), &mut inner_locals, indent);
                    let bind_line = if elem_ty.is_copy() {
                        format!("let {rparam} = *{rparam};")
                    } else {
                        format!("let {rparam} = {rparam}.clone();")
                    };
                    return format!("{list_code}.into_iter().find(|{rparam}| {{ {bind_line} {body_code} }}).ok_or_else(|| \"NotFound\".to_string())");
                }
                let pred = args
                    .get(1)
                    .map_or_else(|| "|_| false".to_string(), |a| self.emit_expr(&a.node, None, locals, indent));
                format!("{list_code}.into_iter().find(|x| ({pred})(x.clone())).ok_or_else(|| \"NotFound\".to_string())")
            }
            "map_with_index" => {
                if let Some(fn_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let item_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let idx_name = match params.get(1).map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_idx".to_string(),
                    };
                    let ritem = rust_ident(&item_name);
                    let ridx = rust_ident(&idx_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(item_name, elem_ty);
                    inner_locals.insert(idx_name, RustType::U64);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    return format!("{list_code}.into_iter().enumerate().map(|(_i, {ritem})| {{ let {ridx} = _i as u64; {body_code} }}).collect::<Vec<_>>()");
                }
                let f = args.get(1).map_or_else(
                    || "|x, _| x".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{list_code}.into_iter().enumerate().map(|(_i, _x)| ({f})(_x, _i as u64)).collect::<Vec<_>>()")
            }
            "drop_if" | "keep_if" => {
                let negate = member == "drop_if";
                if let Some(pred_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &pred_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty.clone());
                    let body_code = self.emit_expr(
                        &body.node,
                        Some(&RustType::Bool),
                        &mut inner_locals,
                        indent,
                    );
                    let bind_line = if elem_ty.is_copy() {
                        format!("let {rparam} = *{rparam};")
                    } else {
                        format!("let {rparam} = {rparam}.clone();")
                    };
                    let cond = if negate {
                        format!("!({body_code})")
                    } else {
                        body_code
                    };
                    return format!(
                        "{list_code}.into_iter().filter(|{rparam}| {{ {bind_line} {cond} }}).collect::<Vec<_>>()"
                    );
                }
                let pred = args
                    .get(1)
                    .map_or_else(|| "|_| true".to_string(), |a| self.emit_expr(&a.node, None, locals, indent));
                if negate {
                    format!("{list_code}.into_iter().filter(|x| !({pred})(x.clone())).collect::<Vec<_>>()")
                } else {
                    format!("{list_code}.into_iter().filter(|x| ({pred})(x.clone())).collect::<Vec<_>>()")
                }
            }
            "map" => {
                if let Some(fn_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    return format!(
                        "{list_code}.into_iter().map(|{rparam}| {body_code}).collect::<Vec<_>>()"
                    );
                }
                let f = args
                    .get(1)
                    .map_or_else(|| "|x| x".to_string(), |a| self.emit_expr(&a.node, None, locals, indent));
                format!("{list_code}.into_iter().map({f}).collect::<Vec<_>>()")
            }
            "fold" | "walk" | "fold_rev" => {
                let rev = member == "fold_rev";
                let init_arg = args.get(1);
                let init_ty = init_arg
                    .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals));
                let init_code = init_arg.map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                let iter_chain = if rev {
                    format!("{list_code}.into_iter().rev()")
                } else {
                    format!("{list_code}.into_iter()")
                };
                if let Some(fn_arg) = args.get(2)
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let acc_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_acc".to_string(),
                    };
                    let item_name = match params.get(1).map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let racc = rust_ident(&acc_name);
                    let ritem = rust_ident(&item_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(acc_name, init_ty);
                    inner_locals.insert(item_name, elem_ty);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    return format!("{iter_chain}.fold({init_code}, |{racc}, {ritem}| {body_code})");
                }
                let f = args.get(2).map_or_else(
                    || "|acc, _| acc".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{iter_chain}.fold({init_code}, {f})")
            }
            "len" => format!("({list_code}.len() as u64)"),
            "is_empty" => format!("{list_code}.is_empty()"),
            "contains" => {
                let needle = args.get(1).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&elem_ty), locals, indent),
                );
                format!("{list_code}.contains(&{needle})")
            }
            "append" => {
                let item = args.get(1).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&elem_ty), locals, indent),
                );
                format!("{{ let mut _v = {list_code}; _v.push({item}); _v }}")
            }
            "concat" => {
                let rhs = args.get(1).map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{{ let mut _v = {list_code}; _v.extend({rhs}); _v }}")
            }
            "reverse" => format!("{list_code}.into_iter().rev().collect::<Vec<_>>()"),
            "any" | "all" => {
                let method = member;
                if let Some(pred_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &pred_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty.clone());
                    let body_code = self.emit_expr(
                        &body.node,
                        Some(&RustType::Bool),
                        &mut inner_locals,
                        indent,
                    );
                    return format!("{list_code}.into_iter().{method}(|{rparam}| {body_code})");
                }
                let pred = args
                    .get(1)
                    .map_or_else(|| "|_| false".to_string(), |a| self.emit_expr(&a.node, None, locals, indent));
                format!("{list_code}.into_iter().{method}({pred})")
            }
            other => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr(&a.node, None, locals, indent))
                    .collect();
                format!("list_{other}({})", rendered.join(", "))
            }
        }
    }

    fn emit_dict_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        if member == "empty" {
            return "std::collections::BTreeMap::new()".to_string();
        }
        if member == "single" {
            let k = args.first().map_or_else(
                || "String::new()".to_string(),
                |a| self.emit_expr(&a.node, None, locals, indent),
            );
            let v = args.get(1).map_or_else(
                || "()".to_string(),
                |a| self.emit_expr(&a.node, None, locals, indent),
            );
            return format!("std::collections::BTreeMap::from([({k}, {v})])");
        }
        if member == "from_list" {
            let list = args.first().map_or_else(
                || "Vec::new()".to_string(),
                |a| self.emit_expr(&a.node, None, locals, indent),
            );
            return format!("{list}.into_iter().collect::<std::collections::BTreeMap<_, _>>()");
        }
        let dict_expr = args.first();
        let dict_ty = dict_expr.map(|e| self.infer_expr_type(&e.node, locals));
        let (key_ty, val_ty) = match dict_ty {
            Some(RustType::BTreeMap(k, v)) => (*k, *v),
            _ => (RustType::Unknown, RustType::Unknown),
        };
        let dict_code = dict_expr.map_or_else(
            || "std::collections::BTreeMap::new()".to_string(),
            |e| self.emit_expr(&e.node, None, locals, indent),
        );
        let dict_ref = dict_expr.map_or_else(
            || "std::collections::BTreeMap::new()".to_string(),
            |e| self.emit_receiver(&e.node, locals, indent),
        );
        match member {
            "len" => format!("({dict_ref}.len() as u64)"),
            "is_empty" => format!("{dict_ref}.is_empty()"),
            "keys" => format!("{dict_ref}.keys().cloned().collect::<Vec<_>>()"),
            "values" => format!("{dict_ref}.values().cloned().collect::<Vec<_>>()"),
            "to_list" => format!("{dict_code}.into_iter().collect::<Vec<_>>()"),
            "get" => {
                let k = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_receiver(&a.node, locals, indent),
                );
                format!("{{ fn _get<K: Ord, V: Clone>(m: &std::collections::BTreeMap<K, V>, k: &K) -> Result<V, String> {{ m.get(k).cloned().ok_or_else(|| \"KeyNotFound\".to_string()) }} _get(&({dict_ref}), &({k})) }}")
            }
            "contains" => {
                let k = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_receiver(&a.node, locals, indent),
                );
                format!("{{ fn _has<K: Ord, V>(m: &std::collections::BTreeMap<K, V>, k: &K) -> bool {{ m.contains_key(k) }} _has(&({dict_ref}), &({k})) }}")
            }
            "insert" => {
                let k = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&key_ty), locals, indent),
                );
                let v = args.get(2).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&val_ty), locals, indent),
                );
                format!("{{ let mut _m = {dict_code}; _m.insert({k}, {v}); _m }}")
            }
            "remove" => {
                let k = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&key_ty), locals, indent),
                );
                format!("{{ let mut _m = {dict_code}; _m.remove(&{k}); _m }}")
            }
            "insert_all" => {
                let other = args.get(1).map_or_else(
                    || "std::collections::BTreeMap::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{{ let mut _m = {dict_code}; _m.extend({other}); _m }}")
            }
            "walk" | "fold" => {
                let init_arg = args.get(1);
                let init_ty = init_arg
                    .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals));
                let init_code = init_arg.map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                if let Some(fn_arg) = args.get(2)
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let acc_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_acc".to_string(),
                    };
                    let k_name = match params.get(1).map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_k".to_string(),
                    };
                    let v_name = match params.get(2).map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_v".to_string(),
                    };
                    let racc = rust_ident(&acc_name);
                    let rk = rust_ident(&k_name);
                    let rv = rust_ident(&v_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(acc_name, init_ty);
                    inner_locals.insert(k_name, key_ty);
                    inner_locals.insert(v_name, val_ty);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    return format!(
                        "{dict_code}.into_iter().fold({init_code}, |{racc}, ({rk}, {rv})| {body_code})"
                    );
                }
                let f = args.get(2).map_or_else(
                    || "|acc, _, _| acc".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{dict_code}.into_iter().fold({init_code}, |acc, (k, v)| ({f})(acc, k, v))")
            }
            "map" => {
                if let Some(fn_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let k_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_k".to_string(),
                    };
                    let v_name = match params.get(1).map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_v".to_string(),
                    };
                    let rk = rust_ident(&k_name);
                    let rv = rust_ident(&v_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(k_name, key_ty);
                    inner_locals.insert(v_name, val_ty);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    return format!(
                        "{dict_code}.into_iter().map(|({rk}, {rv})| {{ let _nv = {body_code}; ({rk}, _nv) }}).collect::<std::collections::BTreeMap<_, _>>()"
                    );
                }
                let f = args.get(1).map_or_else(
                    || "|_, v| v".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{dict_code}.into_iter().map(|(k, v)| {{ let _nv = ({f})(k.clone(), v); (k, _nv) }}).collect::<std::collections::BTreeMap<_, _>>()")
            }
            other => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr(&a.node, None, locals, indent))
                    .collect();
                format!("dict_{other}({})", rendered.join(", "))
            }
        }
    }

    fn emit_set_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        if member == "empty" {
            return "std::collections::BTreeSet::new()".to_string();
        }
        if member == "single" {
            let item = args.first().map_or_else(
                || "()".to_string(),
                |a| self.emit_expr(&a.node, None, locals, indent),
            );
            return format!("std::collections::BTreeSet::from([{item}])");
        }
        if member == "from_list" {
            let list = args.first().map_or_else(
                || "Vec::new()".to_string(),
                |a| self.emit_expr(&a.node, None, locals, indent),
            );
            return format!("{list}.into_iter().collect::<std::collections::BTreeSet<_>>()");
        }
        let set_expr = args.first();
        let elem_ty = set_expr
            .map(|e| self.infer_expr_type(&e.node, locals))
            .and_then(|t| match t {
                RustType::BTreeSet(inner) => Some(*inner),
                _ => None,
            })
            .unwrap_or(RustType::Unknown);
        let set_code = set_expr.map_or_else(
            || "std::collections::BTreeSet::new()".to_string(),
            |e| self.emit_expr(&e.node, None, locals, indent),
        );
        let set_ref = set_expr.map_or_else(
            || "std::collections::BTreeSet::new()".to_string(),
            |e| self.emit_receiver(&e.node, locals, indent),
        );
        match member {
            "len" => format!("({set_ref}.len() as u64)"),
            "is_empty" => format!("{set_ref}.is_empty()"),
            "to_list" => format!("{set_code}.into_iter().collect::<Vec<_>>()"),
            "contains" => {
                let item = args.get(1).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_receiver(&a.node, locals, indent),
                );
                format!("{{ fn _has<T: Ord>(s: &std::collections::BTreeSet<T>, k: &T) -> bool {{ s.contains(k) }} _has(&({set_ref}), &({item})) }}")
            }
            "insert" => {
                let item = args.get(1).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&elem_ty), locals, indent),
                );
                format!("{{ let mut _s = {set_code}; _s.insert({item}); _s }}")
            }
            "remove" => {
                let item = args.get(1).map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&elem_ty), locals, indent),
                );
                format!("{{ let mut _s = {set_code}; _s.remove(&{item}); _s }}")
            }
            "union" => {
                let rhs = args.get(1).map_or_else(
                    || "std::collections::BTreeSet::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{set_code}.union(&{rhs}).cloned().collect::<std::collections::BTreeSet<_>>()")
            }
            "intersection" => {
                let rhs = args.get(1).map_or_else(
                    || "std::collections::BTreeSet::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{set_code}.intersection(&{rhs}).cloned().collect::<std::collections::BTreeSet<_>>()")
            }
            "difference" => {
                let rhs = args.get(1).map_or_else(
                    || "std::collections::BTreeSet::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{set_code}.difference(&{rhs}).cloned().collect::<std::collections::BTreeSet<_>>()")
            }
            other => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr(&a.node, None, locals, indent))
                    .collect();
                format!("set_{other}({})", rendered.join(", "))
            }
        }
    }

    fn emit_try_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let first = args.first().map_or_else(
            || "Err(String::new())".to_string(),
            |a| self.emit_expr(&a.node, None, locals, indent),
        );
        match member {
            "ok_or" | "with_default" => {
                let default_val = args.get(1).map_or_else(
                    || "Default::default()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{first}.unwrap_or({default_val})")
            }
            "is_ok" => format!("{first}.is_ok()"),
            "is_err" => format!("{first}.is_err()"),
            "map_ok" => {
                let f = args.get(1).map_or_else(
                    || "|x| x".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{first}.map({f})")
            }
            "map_err" => {
                let f = args.get(1).map_or_else(
                    || "|e| e".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{first}.map_err({f})")
            }
            "and_then" | "try" => {
                let f = args.get(1).map_or_else(
                    || "|x| Ok(x)".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{first}.and_then({f})")
            }
            "on_err" => {
                let f = args.get(1).map_or_else(
                    || "|e| Err(e)".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{first}.or_else({f})")
            }
            other => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr(&a.node, None, locals, indent))
                    .collect();
                format!("try_{other}({})", rendered.join(", "))
            }
        }
    }

    fn emit_str_stdlib(
        &mut self,
        member: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        if member == "from_utf8" {
            let bytes = args.first().map_or_else(
                || "Vec::new()".to_string(),
                |a| self.emit_expr(&a.node, Some(&RustType::Vec(Box::new(RustType::U8))), locals, indent),
            );
            return format!("String::from_utf8({bytes}).map_err(|_| \"BadUtf8\".to_string())");
        }
        if member == "from_utf8_lossy" {
            let bytes = args.first().map_or_else(
                || "Vec::new()".to_string(),
                |a| self.emit_expr(&a.node, Some(&RustType::Vec(Box::new(RustType::U8))), locals, indent),
            );
            return format!("String::from_utf8_lossy(&({bytes})).into_owned()");
        }
        let first = args.first().map_or_else(
            || "String::new()".to_string(),
            |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
        );
        match member {
            "is_empty" => format!("{first}.is_empty()"),
            "trim" => format!("{first}.trim().to_string()"),
            "trim_start" => format!("{first}.trim_start().to_string()"),
            "trim_end" => format!("{first}.trim_end().to_string()"),
            "to_lowercase" => format!("{first}.to_lowercase()"),
            "to_uppercase" => format!("{first}.to_uppercase()"),
            "to_utf8" => format!("{first}.into_bytes()"),
            "count_utf8_bytes" => format!("({first}.len() as u64)"),
            "to_u64" => format!("{first}.trim().parse::<u64>().map_err(|_| \"InvalidNumStr\".to_string())"),
            "to_i64" => format!("{first}.trim().parse::<i64>().map_err(|_| \"InvalidNumStr\".to_string())"),
            "to_i32" => format!("{first}.trim().parse::<i32>().map_err(|_| \"InvalidNumStr\".to_string())"),
            "to_u32" => format!("{first}.trim().parse::<u32>().map_err(|_| \"InvalidNumStr\".to_string())"),
            "to_u16" => format!("{first}.trim().parse::<u16>().map_err(|_| \"InvalidNumStr\".to_string())"),
            "to_f64" => format!("{first}.trim().parse::<f64>().map_err(|_| \"InvalidNumStr\".to_string())"),
            "repeat" => {
                let n = args.get(1).map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{first}.repeat({n} as usize)")
            }
            "with_prefix" => {
                let prefix = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                format!("format!(\"{{}}{{}}\", {prefix}, {first})")
            }
            "drop_prefix" => {
                let p = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{{ let _s = &({first}); _s.strip_prefix({p}).unwrap_or(_s.as_str()).to_string() }}")
            }
            "drop_suffix" => {
                let p = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{{ let _s = &({first}); _s.strip_suffix({p}).unwrap_or(_s.as_str()).to_string() }}")
            }
            "split_first" => {
                let sep = args.get(1).map_or_else(
                    || "\" \"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.split_once({sep}).map(|(_a, _b)| (_a.to_string(), _b.to_string())).ok_or_else(|| \"NotFound\".to_string())")
            }
            "split_last" => {
                let sep = args.get(1).map_or_else(
                    || "\" \"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.rsplit_once({sep}).map(|(_a, _b)| (_a.to_string(), _b.to_string())).ok_or_else(|| \"NotFound\".to_string())")
            }
            "concat" => {
                let second = args.get(1).map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::String), locals, indent),
                );
                format!("format!(\"{{}}{{}}\", {first}, {second})")
            }
            "ends_with" => {
                let second = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.ends_with({second})")
            }
            "starts_with" => {
                let second = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.starts_with({second})")
            }
            "contains" => {
                let second = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.contains({second})")
            }
            "join_with" => {
                let sep = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.join({sep})")
            }
            "replace_each" => {
                let from = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                let to = args.get(2).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.replace({from}, {to})")
            }
            "split_on" => {
                let sep = args.get(1).map_or_else(
                    || "\" \"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{first}.split({sep}).map(|_p| _p.to_string()).collect::<Vec<_>>()")
            }
            other => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr(&a.node, None, locals, indent))
                    .collect();
                format!("str_{other}({})", rendered.join(", "))
            }
        }
    }

    fn emit_str_ref_arg(
        &mut self,
        expr: &Expr,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        if let Expr::String(parts) = expr
            && let [StringPart::Literal(s)] = parts.as_slice()
        {
            return format!("{s:?}");
        }
        let ty = self.infer_expr_type(expr, locals);
        let code = self.emit_receiver(expr, locals, indent);
        if ty == RustType::StrRef {
            code
        } else {
            format!("{code}.as_str()")
        }
    }

    fn emit_slice_ref_arg(
        &mut self,
        expr: &Expr,
        elem_ty: &RustType,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        if let Expr::List(items) = expr {
            let parts: Vec<String> = items
                .iter()
                .map(|it| self.emit_expr(&it.node, Some(elem_ty), locals, indent))
                .collect();
            return format!("&[{}]", parts.join(", "));
        }
        let ty = self.infer_expr_type(expr, locals);
        let code = self.emit_receiver(expr, locals, indent);
        if matches!(ty, RustType::SliceRef(_)) {
            code
        } else {
            format!("{code}.as_slice()")
        }
    }

    fn emit_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Spanned<Expr>],
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let recv_ty = self.infer_expr_type(receiver, locals);
        if let Some(nom_name) = recv_ty.named_type()
            && let Some(sig) = self
                .nominal_methods
                .get(nom_name)
                .and_then(|m| m.get(method))
                .cloned()
        {
            let recv_owned = self.emit_expr(receiver, sig.params.first(), locals, indent);
            let mut call_args = Vec::with_capacity(args.len() + 1);
            call_args.push(recv_owned);
            for (idx, a) in args.iter().enumerate() {
                call_args.push(self.emit_expr(&a.node, sig.params.get(idx + 1), locals, indent));
            }
            return format!("{nom_name}::{}({})", rust_ident(method), call_args.join(", "));
        }
        let recv_code = self.emit_receiver(receiver, locals, indent);
        match method {
            "is_empty" => format!("{recv_code}.is_empty()"),
            "len" => format!("({recv_code}.len() as u64)"),
            "ends_with" => {
                let arg = args.first().map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{recv_code}.ends_with({arg})")
            }
            "starts_with" => {
                let arg = args.first().map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{recv_code}.starts_with({arg})")
            }
            "contains" => {
                if let RustType::BTreeMap(k, _) = &recv_ty {
                    let arg = args.first().map_or_else(
                        || "String::new()".to_string(),
                        |a| self.emit_expr(&a.node, Some(k.as_ref()), locals, indent),
                    );
                    return format!("{recv_code}.contains_key(&{arg})");
                }
                if let RustType::BTreeSet(inner) = &recv_ty {
                    let arg = args.first().map_or_else(
                        || "()".to_string(),
                        |a| self.emit_expr(&a.node, Some(inner.as_ref()), locals, indent),
                    );
                    return format!("{recv_code}.contains(&{arg})");
                }
                let first_is_str = args.first().is_some_and(|a| {
                    matches!(&a.node, Expr::String(_))
                        || self.infer_expr_type(&a.node, locals).is_str_like()
                });
                let treat_as_str = recv_ty.is_str_like()
                    || (recv_ty == RustType::Unknown && first_is_str);
                if treat_as_str {
                    let arg = args.first().map_or_else(
                        || "\"\"".to_string(),
                        |a| self.emit_str_ref_arg(&a.node, locals, indent),
                    );
                    format!("{recv_code}.contains({arg})")
                } else {
                    let elem_ty = match &recv_ty {
                        RustType::Vec(inner) | RustType::SliceRef(inner) => Some(inner.as_ref()),
                        _ => None,
                    };
                    let arg = args.first().map_or_else(
                        || "()".to_string(),
                        |a| self.emit_expr(&a.node, elem_ty, locals, indent),
                    );
                    format!("{recv_code}.contains(&{arg})")
                }
            }
            "trim" => format!("{recv_code}.trim().to_string()"),
            "trim_start" => format!("{recv_code}.trim_start().to_string()"),
            "trim_end" => format!("{recv_code}.trim_end().to_string()"),
            "to_str" => format!("{recv_code}.to_string()"),
            "to_lowercase" => format!("{recv_code}.to_lowercase()"),
            "to_uppercase" => format!("{recv_code}.to_uppercase()"),
            "to_utf8" => format!("{recv_code}.as_bytes().to_vec()"),
            "to_u8" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<u8>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as u8)")
            },
            "to_u16" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<u16>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as u16)")
            },
            "to_u32" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<u32>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as u32)")
            },
            "to_u64" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<u64>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as u64)")
            },
            "to_i32" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<i32>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as i32)")
            },
            "to_i64" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<i64>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as i64)")
            },
            "to_f32" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<f32>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as f32)")
            },
            "to_f64" => if recv_ty.is_str_like() {
                format!("{recv_code}.trim().parse::<f64>().map_err(|_| \"InvalidNumStr\".to_string())")
            } else {
                format!("({recv_code} as f64)")
            },
            "first" => format!("{recv_code}.first().cloned().ok_or_else(|| \"ListWasEmpty\".to_string())"),
            "sublist" => {
                let (start_code, len_code) = if let Some(spec) = args.first()
                    && let Expr::Record { fields, .. } = &spec.node
                {
                    let s = fields
                        .iter()
                        .find(|f| f.name == "start")
                        .map_or_else(
                            || "0u64".to_string(),
                            |f| self.emit_expr(&f.value.node, Some(&RustType::U64), locals, indent),
                        );
                    let l = fields
                        .iter()
                        .find(|f| f.name == "len")
                        .map_or_else(
                            || "0u64".to_string(),
                            |f| self.emit_expr(&f.value.node, Some(&RustType::U64), locals, indent),
                        );
                    (s, l)
                } else {
                    ("0u64".to_string(), "0u64".to_string())
                };
                format!(
                    "{{ let _v = {recv_code}.clone(); let _s = ({start_code} as usize).min(_v.len()); let _e = _s.saturating_add({len_code} as usize).min(_v.len()); _v[_s.._e].to_vec() }}"
                )
            }
            "last" => format!("{recv_code}.last().cloned().ok_or_else(|| \"ListWasEmpty\".to_string())"),
            "take_first" => {
                let n = args.first().map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{recv_code}.clone().into_iter().take({n} as usize).collect::<Vec<_>>()")
            }
            "drop_first" => {
                let n = args.first().map_or_else(
                    || "0usize".to_string(),
                    |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                );
                format!("{recv_code}.clone().into_iter().skip({n} as usize).collect::<Vec<_>>()")
            }
            "sort_asc" => format!("{{ let mut _v = {recv_code}.clone(); _v.sort(); _v }}"),
            "sort_desc" => format!("{{ let mut _v = {recv_code}.clone(); _v.sort_by(|a, b| b.cmp(a)); _v }}"),
            "drop_prefix" => {
                let arg = args.first().map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{{ let _s = &({recv_code}); _s.strip_prefix({arg}).unwrap_or(_s.as_str()).to_string() }}")
            }
            "drop_suffix" => {
                let arg = args.first().map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{{ let _s = &({recv_code}); _s.strip_suffix({arg}).unwrap_or(_s.as_str()).to_string() }}")
            }
            "get" => {
                if let RustType::BTreeMap(k, _) = &recv_ty {
                    let key = args.first().map_or_else(
                        || "String::new()".to_string(),
                        |a| self.emit_expr(&a.node, Some(k.as_ref()), locals, indent),
                    );
                    format!("{recv_code}.get(&{key}).cloned().ok_or_else(|| \"KeyNotFound\".to_string())")
                } else {
                    let idx = args.first().map_or_else(
                        || "0usize".to_string(),
                        |a| self.emit_expr(&a.node, Some(&RustType::U64), locals, indent),
                    );
                    format!("{recv_code}.get({idx} as usize).cloned().ok_or_else(|| \"OutOfBounds\".to_string())")
                }
            }
            "insert" => {
                if args.len() >= 2 {
                    let (k_ty, v_ty) = match &recv_ty {
                        RustType::BTreeMap(k, v) => (Some(k.as_ref()), Some(v.as_ref())),
                        _ => (None, None),
                    };
                    let k = self.emit_expr(&args[0].node, k_ty, locals, indent);
                    let v = self.emit_expr(&args[1].node, v_ty, locals, indent);
                    format!("{{ let mut _m = {recv_code}.clone(); _m.insert({k}, {v}); _m }}")
                } else {
                    let elem_ty = match &recv_ty {
                        RustType::BTreeSet(inner) => Some(inner.as_ref()),
                        _ => None,
                    };
                    let item = args.first().map_or_else(
                        || "()".to_string(),
                        |a| self.emit_expr(&a.node, elem_ty, locals, indent),
                    );
                    format!("{{ let mut _s = {recv_code}.clone(); _s.insert({item}); _s }}")
                }
            }
            "remove" => {
                let k_ty = match &recv_ty {
                    RustType::BTreeMap(k, _) | RustType::BTreeSet(k) => Some(k.as_ref()),
                    _ => None,
                };
                let k = args.first().map_or_else(
                    || "String::new()".to_string(),
                    |a| self.emit_expr(&a.node, k_ty, locals, indent),
                );
                format!("{{ let mut _c = {recv_code}.clone(); _c.remove(&{k}); _c }}")
            }
            "keys" => format!("{recv_code}.keys().cloned().collect::<Vec<_>>()"),
            "values" => format!("{recv_code}.values().cloned().collect::<Vec<_>>()"),
            "to_list" => format!("{recv_code}.clone().into_iter().collect::<Vec<_>>()"),
            "union" => {
                let rhs = args.first().map_or_else(
                    || "std::collections::BTreeSet::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{recv_code}.union(&{rhs}).cloned().collect::<std::collections::BTreeSet<_>>()")
            }
            "intersection" => {
                let rhs = args.first().map_or_else(
                    || "std::collections::BTreeSet::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{recv_code}.intersection(&{rhs}).cloned().collect::<std::collections::BTreeSet<_>>()")
            }
            "difference" => {
                let rhs = args.first().map_or_else(
                    || "std::collections::BTreeSet::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{recv_code}.difference(&{rhs}).cloned().collect::<std::collections::BTreeSet<_>>()")
            }
            "replace_each" => {
                let from = args.first().map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                let to = args.get(1).map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{recv_code}.replace({from}, {to})")
            }
            "split_on" => {
                let sep = args.first().map_or_else(
                    || "\" \"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{recv_code}.split({sep}).map(|_p| _p.to_string()).collect::<Vec<_>>()")
            }
            "join_with" => {
                let sep = args.first().map_or_else(
                    || "\"\"".to_string(),
                    |a| self.emit_str_ref_arg(&a.node, locals, indent),
                );
                format!("{recv_code}.join({sep})")
            }
            "append" => {
                let elem_ty = match &recv_ty {
                    RustType::Vec(inner) => Some(inner.as_ref()),
                    _ => None,
                };
                let item = args.first().map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, elem_ty, locals, indent),
                );
                format!("{{ let mut _v = {recv_code}.clone(); _v.push({item}); _v }}")
            }
            "concat" => {
                let rhs = args.first().map_or_else(
                    || "Vec::new()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                format!("{{ let mut _v = {recv_code}.clone(); _v.extend({rhs}); _v }}")
            }
            "reverse" => format!("{recv_code}.clone().into_iter().rev().collect::<Vec<_>>()"),
            "map" => {
                let elem_ty = match &recv_ty {
                    RustType::Vec(inner) => (**inner).clone(),
                    _ => RustType::Unknown,
                };
                if let Some(fn_arg) = args.first()
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    format!("{recv_code}.clone().into_iter().map(|{rparam}| {body_code}).collect::<Vec<_>>()")
                } else {
                    let f = args.first().map_or_else(
                        || "|x| x".to_string(),
                        |a| self.emit_expr(&a.node, None, locals, indent),
                    );
                    format!("{recv_code}.clone().into_iter().map({f}).collect::<Vec<_>>()")
                }
            }
            "keep_if" | "drop_if" => {
                let negate = method == "drop_if";
                let elem_ty = match &recv_ty {
                    RustType::Vec(inner) => (**inner).clone(),
                    _ => RustType::Unknown,
                };
                if let Some(pred_arg) = args.first()
                    && let Expr::Lambda { params, body } = &pred_arg.node
                {
                    let param_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let rparam = rust_ident(&param_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(param_name, elem_ty.clone());
                    let body_code =
                        self.emit_expr(&body.node, Some(&RustType::Bool), &mut inner_locals, indent);
                    let bind_line = if elem_ty.is_copy() {
                        format!("let {rparam} = *{rparam};")
                    } else {
                        format!("let {rparam} = {rparam}.clone();")
                    };
                    let cond = if negate {
                        format!("!({body_code})")
                    } else {
                        body_code
                    };
                    format!(
                        "{recv_code}.clone().into_iter().filter(|{rparam}| {{ {bind_line} {cond} }}).collect::<Vec<_>>()"
                    )
                } else {
                    let pred = args.first().map_or_else(
                        || "|_| true".to_string(),
                        |a| self.emit_expr(&a.node, None, locals, indent),
                    );
                    if negate {
                        format!(
                            "{recv_code}.clone().into_iter().filter(|x| !({pred})(x.clone())).collect::<Vec<_>>()"
                        )
                    } else {
                        format!(
                            "{recv_code}.clone().into_iter().filter(|x| ({pred})(x.clone())).collect::<Vec<_>>()"
                        )
                    }
                }
            }
            "fold" | "walk" => {
                let elem_ty = match &recv_ty {
                    RustType::Vec(inner) => (**inner).clone(),
                    _ => RustType::Unknown,
                };
                let init_arg = args.first();
                let init_ty = init_arg
                    .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals));
                let init_code = init_arg.map_or_else(
                    || "()".to_string(),
                    |a| self.emit_expr(&a.node, None, locals, indent),
                );
                if let Some(fn_arg) = args.get(1)
                    && let Expr::Lambda { params, body } = &fn_arg.node
                {
                    let acc_name = match params.first().map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_acc".to_string(),
                    };
                    let item_name = match params.get(1).map(|p| &p.node) {
                        Some(Pattern::Ident(n)) => n.clone(),
                        _ => "_item".to_string(),
                    };
                    let racc = rust_ident(&acc_name);
                    let ritem = rust_ident(&item_name);
                    let mut inner_locals = locals.clone();
                    inner_locals.insert(acc_name, init_ty);
                    inner_locals.insert(item_name, elem_ty);
                    let body_code = self.emit_expr(&body.node, None, &mut inner_locals, indent);
                    format!("{recv_code}.clone().into_iter().fold({init_code}, |{racc}, {ritem}| {body_code})")
                } else {
                    let f = args.get(1).map_or_else(
                        || "|acc, _| acc".to_string(),
                        |a| self.emit_expr(&a.node, None, locals, indent),
                    );
                    format!("{recv_code}.clone().into_iter().fold({init_code}, {f})")
                }
            }
            other => {
                let rendered: Vec<String> = args
                    .iter()
                    .map(|a| self.emit_expr(&a.node, None, locals, indent))
                    .collect();
                format!("{recv_code}.{}({})", rust_ident(other), rendered.join(", "))
            }
        }
    }

    fn emit_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Expr,
        rhs: &Expr,
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let op_str = match op {
            BinaryOp::Or => "||",
            BinaryOp::And => "&&",
            BinaryOp::Eq => "==",
            BinaryOp::Neq => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::LtEq => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::GtEq => ">=",
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div | BinaryOp::IntDiv => "/",
            BinaryOp::Rem => "%",
        };
        if matches!(op, BinaryOp::Eq | BinaryOp::Neq) {
            let lty = self.infer_expr_type(lhs, locals);
            let rty = self.infer_expr_type(rhs, locals);
            let lhs_is_lit_str = matches!(lhs, Expr::String(parts) if matches!(parts.as_slice(), [StringPart::Literal(_)]));
            let rhs_is_lit_str = matches!(rhs, Expr::String(parts) if matches!(parts.as_slice(), [StringPart::Literal(_)]));
            if (lty.is_str_like() || lhs_is_lit_str) && (rty.is_str_like() || rhs_is_lit_str) {
                let l = self.emit_str_ref_arg(lhs, locals, indent);
                let r = self.emit_str_ref_arg(rhs, locals, indent);
                return format!("({l} {op_str} {r})");
            }
            if lty == rty
                && !lty.is_copy()
                && !matches!(lty, RustType::Unknown)
                && is_borrowable_place(lhs, &self.const_fns)
                && is_borrowable_place(rhs, &self.const_fns)
            {
                let l = self.emit_receiver(lhs, locals, indent);
                let r = self.emit_receiver(rhs, locals, indent);
                return format!("(&{l} {op_str} &{r})");
            }
        }
        let (lhs_exp, rhs_exp) = match op {
            BinaryOp::And | BinaryOp::Or => (Some(RustType::Bool), Some(RustType::Bool)),
            BinaryOp::Eq | BinaryOp::Neq | BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                let lty = self.infer_expr_type(lhs, locals);
                let rty = self.infer_expr_type(rhs, locals);
                let shared = if !matches!(lty, RustType::Unit | RustType::Unknown) {
                    Some(lty)
                } else if !matches!(rty, RustType::Unit | RustType::Unknown) {
                    Some(rty)
                } else {
                    None
                };
                (shared.clone(), shared)
            }
            _ => (expected.cloned(), expected.cloned()),
        };
        let l = self.emit_expr(lhs, lhs_exp.as_ref(), locals, indent);
        let r = self.emit_expr(rhs, rhs_exp.as_ref(), locals, indent);
        format!("({l} {op_str} {r})")
    }

    fn emit_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[roc_forge_syntax::ast::MatchArm],
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let scrut_ty = self.infer_expr_type(scrutinee, locals);
        let is_list_match = arms
            .iter()
            .any(|arm| pattern_has_top_level_list(&arm.pattern.node));
        let is_str_match = !is_list_match
            && (scrut_ty.is_str_like()
                || arms
                    .iter()
                    .any(|arm| pattern_has_top_level_string(&arm.pattern.node)));

        let scrut_code = if is_list_match {
            let base = self.emit_receiver(scrutinee, locals, indent);
            if matches!(scrut_ty, RustType::SliceRef(_)) {
                base
            } else {
                format!("{base}.as_slice()")
            }
        } else if is_str_match {
            let base = self.emit_receiver(scrutinee, locals, indent);
            if scrut_ty == RustType::StrRef {
                base
            } else {
                format!("{base}.as_str()")
            }
        } else {
            self.emit_expr(scrutinee, None, locals, indent)
        };

        let pad = "    ".repeat(indent);
        let arm_pad = "    ".repeat(indent + 1);
        let mut out = format!("match {scrut_code} {{\n");

        for arm in arms {
            let mut arm_locals = locals.clone();
            if is_str_match {
                let (pat_str, str_bindings) = emit_str_match_pattern(&arm.pattern.node);
                for b in &str_bindings {
                    arm_locals.insert(b.clone(), RustType::String);
                }
                let body_code =
                    self.emit_expr(&arm.body.node, expected, &mut arm_locals, indent + 1);
                if str_bindings.is_empty() {
                    let _ = writeln!(out, "{arm_pad}{pat_str} => {body_code},");
                } else {
                    let convs: Vec<String> = str_bindings
                        .iter()
                        .map(|b| {
                            let rb = rust_ident(b);
                            format!("let {rb} = {rb}.to_string();")
                        })
                        .collect();
                    let _ = writeln!(
                        out,
                        "{arm_pad}{pat_str} => {{ {} {body_code} }},",
                        convs.join(" ")
                    );
                }
            } else {
                let mut lp = self.emit_pattern(&arm.pattern.node, Some(&scrut_ty));
                if is_list_match
                    && let Pattern::Ident(name) = &arm.pattern.node
                {
                    lp.slice_rebinds.push((name.clone(), true));
                }
                for (bname, bty) in lp.bound {
                    arm_locals.insert(bname, bty);
                }
                let raw_body =
                    self.emit_expr(&arm.body.node, expected, &mut arm_locals, indent + 1);
                let body_code = if lp.slice_rebinds.is_empty() {
                    raw_body
                } else {
                    let convs: Vec<String> = lp
                        .slice_rebinds
                        .iter()
                        .map(|(b, is_slice)| {
                            let rb = rust_ident(b);
                            if *is_slice {
                                format!("let {rb} = {rb}.to_vec();")
                            } else {
                                format!("let {rb} = {rb}.clone();")
                            }
                        })
                        .collect();
                    format!("{{ {} {raw_body} }}", convs.join(" "))
                };
                if lp.guards.is_empty() {
                    let _ = writeln!(out, "{arm_pad}{} => {body_code},", lp.code);
                } else {
                    let guard_expr = lp.guards.join(" && ");
                    let _ = writeln!(
                        out,
                        "{arm_pad}{} if {guard_expr} => {body_code},",
                        lp.code
                    );
                }
            }
        }

        let _ = write!(out, "{pad}}}");
        out
    }

    fn emit_pattern(&mut self, pat: &Pattern, expected: Option<&RustType>) -> LoweredPattern {
        match pat {
            Pattern::Unit => LoweredPattern::simple("()"),
            Pattern::Bool(b) => LoweredPattern::simple(if *b { "true" } else { "false" }),
            Pattern::Int(raw) => LoweredPattern::simple(raw.clone()),
            Pattern::String(lit) => {
                // Inside a non-str-scrutinee pattern (e.g. `Err(UnknownRole("guest"))` or `["-h"]`),
                // bind a fresh temp variable and emit a match guard `if _sN == "guest"`.
                let var = format!("_s{}", self.guard_counter);
                self.guard_counter += 1;
                LoweredPattern {
                    code: var.clone(),
                    bound: Vec::new(),
                    guards: vec![format!("{var} == {lit:?}")],
                    slice_rebinds: Vec::new(),
                }
            }
            Pattern::Ident(name) => {
                let rname = rust_ident(name);
                let ty = expected.cloned().unwrap_or(RustType::Unknown);
                LoweredPattern {
                    code: rname,
                    bound: vec![(name.clone(), ty)],
                    guards: Vec::new(),
                    slice_rebinds: Vec::new(),
                }
            }
            Pattern::Tag { name, args, .. } => {
                if name == "Ok" {
                    let ok_ty = match expected {
                        Some(RustType::Result(ok, _)) => Some(ok.as_ref()),
                        _ => None,
                    };
                    let inner = args.first().map_or_else(
                        || LoweredPattern::simple("_"),
                        |a| self.emit_pattern(&a.node, ok_ty),
                    );
                    return LoweredPattern {
                        code: format!("Ok({})", inner.code),
                        bound: inner.bound,
                        guards: inner.guards,
                        slice_rebinds: inner.slice_rebinds,
                    };
                }
                if name == "Err" {
                    let err_ty = match expected {
                        Some(RustType::Result(_, err)) => Some(err.as_ref()),
                        _ => None,
                    };
                    let inner = args.first().map_or_else(
                        || LoweredPattern::simple("_"),
                        |a| self.emit_pattern(&a.node, err_ty),
                    );
                    return LoweredPattern {
                        code: format!("Err({})", inner.code),
                        bound: inner.bound,
                        guards: inner.guards,
                        slice_rebinds: inner.slice_rebinds,
                    };
                }
                let enum_name = self.resolve_enum_for_tag(name, expected);
                if args.is_empty() {
                    let pat = enum_name.map_or_else(
                        || "_".to_string(),
                        |en| format!("{en}::{name}"),
                    );
                    return LoweredPattern::simple(pat);
                }
                let qualified = enum_name
                    .as_ref()
                    .map_or_else(|| name.clone(), |en| format!("{en}::{name}"));
                let payload_tys = enum_name
                    .as_ref()
                    .and_then(|en| self.enums.get(en))
                    .and_then(|vs| vs.iter().find(|v| v.name == *name))
                    .map(|v| v.payloads.clone())
                    .unwrap_or_default();

                let mut sub_pats = Vec::with_capacity(args.len());
                let mut bound = Vec::new();
                let mut guards = Vec::new();
                let mut slice_rebinds = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let sub = self.emit_pattern(&a.node, payload_tys.get(i));
                    sub_pats.push(sub.code);
                    bound.extend(sub.bound);
                    guards.extend(sub.guards);
                    slice_rebinds.extend(sub.slice_rebinds);
                }
                LoweredPattern {
                    code: format!("{qualified}({})", sub_pats.join(", ")),
                    bound,
                    guards,
                    slice_rebinds,
                }
            }
            Pattern::NominalUnwrap { path, inner } => {
                let nom_name = path.last().map_or("", String::as_str);
                if self.enum_nominals.contains(nom_name) {
                    let ty = RustType::Named(nom_name.to_string());
                    self.emit_pattern(&inner.node, Some(&ty))
                } else {
                    let inner_ty = self
                        .opaque_records
                        .get(nom_name)
                        .map(|s| RustType::Named(s.clone()))
                        .or_else(|| self.opaque_scalars.get(nom_name).cloned());
                    let ip = self.emit_pattern(&inner.node, inner_ty.as_ref());
                    LoweredPattern {
                        code: format!("{nom_name}({})", ip.code),
                        bound: ip.bound,
                        guards: ip.guards,
                        slice_rebinds: ip.slice_rebinds,
                    }
                }
            }
            Pattern::Tuple(items) => {
                let mut sub_pats = Vec::with_capacity(items.len());
                let mut bound = Vec::new();
                let mut guards = Vec::new();
                let mut slice_rebinds = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    let item_ty = match expected {
                        Some(RustType::Tuple(ts)) => ts.get(i),
                        _ => None,
                    };
                    let sub = self.emit_pattern(&item.node, item_ty);
                    sub_pats.push(sub.code);
                    bound.extend(sub.bound);
                    guards.extend(sub.guards);
                    slice_rebinds.extend(sub.slice_rebinds);
                }
                LoweredPattern {
                    code: format!("({})", sub_pats.join(", ")),
                    bound,
                    guards,
                    slice_rebinds,
                }
            }
            Pattern::Record(fields) => {
                let struct_name = match expected {
                    Some(RustType::Named(n)) => Some(n.clone()),
                    _ => None,
                };
                let field_map: BTreeMap<String, RustType> = struct_name
                    .as_ref()
                    .and_then(|s| self.structs.get(s))
                    .map(|fs| fs.iter().cloned().collect())
                    .unwrap_or_default();
                let mut parts = Vec::with_capacity(fields.len());
                let mut bound = Vec::new();
                let mut guards = Vec::new();
                let mut slice_rebinds = Vec::new();
                for f in fields {
                    let fty = field_map.get(&f.name);
                    if let Some(sub) = &f.pattern {
                        let sp = self.emit_pattern(&sub.node, fty);
                        parts.push(format!("{}: {}", rust_ident(&f.name), sp.code));
                        bound.extend(sp.bound);
                        guards.extend(sp.guards);
                        slice_rebinds.extend(sp.slice_rebinds);
                    } else {
                        let rf = rust_ident(&f.name);
                        parts.push(rf);
                        bound.push((f.name.clone(), fty.cloned().unwrap_or(RustType::Unknown)));
                    }
                }
                parts.push("..".to_string());
                let prefix = struct_name.unwrap_or_else(|| "UnknownRecord".to_string());
                LoweredPattern {
                    code: format!("{prefix} {{ {} }}", parts.join(", ")),
                    bound,
                    guards,
                    slice_rebinds,
                }
            }
            Pattern::Or(alts) => {
                // Special case: Or-pattern of string literals (e.g. `"-h" | "--help"` inside a list/tag pattern)
                if !alts.is_empty() && alts.iter().all(|a| matches!(a.node, Pattern::String(_))) {
                    let var = format!("_s{}", self.guard_counter);
                    self.guard_counter += 1;
                    let checks: Vec<String> = alts
                        .iter()
                        .filter_map(|a| match &a.node {
                            Pattern::String(lit) => Some(format!("{var} == {lit:?}")),
                            _ => None,
                        })
                        .collect();
                    return LoweredPattern {
                        code: var,
                        bound: Vec::new(),
                        guards: vec![format!("({})", checks.join(" || "))],
                        slice_rebinds: Vec::new(),
                    };
                }
                let mut parts = Vec::with_capacity(alts.len());
                let mut bound = Vec::new();
                let mut guards = Vec::new();
                let mut slice_rebinds = Vec::new();
                for (i, alt) in alts.iter().enumerate() {
                    let sub = self.emit_pattern(&alt.node, expected);
                    parts.push(sub.code);
                    if i == 0 {
                        bound.extend(sub.bound);
                        slice_rebinds.extend(sub.slice_rebinds);
                    }
                    guards.extend(sub.guards);
                }
                LoweredPattern {
                    code: parts.join(" | "),
                    bound,
                    guards,
                    slice_rebinds,
                }
            }
            Pattern::As { pattern, name } => {
                let mut sub = self.emit_pattern(&pattern.node, expected);
                let rname = rust_ident(name);
                sub.bound.push((
                    name.clone(),
                    expected.cloned().unwrap_or(RustType::Unknown),
                ));
                LoweredPattern {
                    code: format!("{rname} @ {}", sub.code),
                    bound: sub.bound,
                    guards: sub.guards,
                    slice_rebinds: sub.slice_rebinds,
                }
            }
            Pattern::List {
                before,
                rest,
                after,
            } => {
                let elem_ty = match expected {
                    Some(RustType::Vec(inner)) => Some(inner.as_ref()),
                    _ => None,
                };
                let mut parts = Vec::new();
                let mut bound = Vec::new();
                let mut guards = Vec::new();
                let mut slice_rebinds = Vec::new();
                for p in before {
                    let sub = self.emit_pattern(&p.node, elem_ty);
                    parts.push(sub.code);
                    for (bname, bty) in sub.bound {
                        slice_rebinds.push((bname.clone(), false));
                        bound.push((bname, bty));
                    }
                    guards.extend(sub.guards);
                    slice_rebinds.extend(sub.slice_rebinds);
                }
                if let Some(r) = rest {
                    match r {
                        ListRest::Unnamed => parts.push("..".to_string()),
                        ListRest::Named(name) => {
                            let rname = rust_ident(name);
                            parts.push(format!("{rname} @ .."));
                            let list_ty = expected.cloned().unwrap_or_else(|| {
                                RustType::Vec(Box::new(
                                    elem_ty.cloned().unwrap_or(RustType::Unknown),
                                ))
                            });
                            bound.push((name.clone(), list_ty));
                            slice_rebinds.push((name.clone(), true));
                        }
                    }
                }
                for p in after {
                    let sub = self.emit_pattern(&p.node, elem_ty);
                    parts.push(sub.code);
                    for (bname, bty) in sub.bound {
                        slice_rebinds.push((bname.clone(), false));
                        bound.push((bname, bty));
                    }
                    guards.extend(sub.guards);
                    slice_rebinds.extend(sub.slice_rebinds);
                }
                LoweredPattern {
                    code: format!("[{}]", parts.join(", ")),
                    bound,
                    guards,
                    slice_rebinds,
                }
            }
            Pattern::Wildcard => LoweredPattern::simple("_"),
        }
    }

    fn emit_block(
        &mut self,
        block: &Block,
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> String {
        let pad = "    ".repeat(indent);
        let mut out = String::from("{\n");
        self.emit_block_inner(block, expected, locals, indent, &mut out);
        let _ = write!(out, "{pad}}}");
        out
    }

    fn emit_block_inner(
        &mut self,
        block: &Block,
        expected: Option<&RustType>,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
        out: &mut String,
    ) {
        let mut block_locals = locals.clone();
        let inner_pad = "    ".repeat(indent + 1);

        for stmt in &block.stmts {
            let loc = self.roc_line_comment(stmt.span.start.0);
            match &stmt.node {
                Stmt::Let { pattern, value } => {
                    let inferred = self.infer_expr_type(&value.node, &block_locals);
                    let exp_opt =
                        (!matches!(inferred, RustType::Unit | RustType::Unknown)).then_some(&inferred);
                    let val_code = self.emit_expr(&value.node, exp_opt, &mut block_locals, indent + 1);
                    let lp = self.emit_pattern(&pattern.node, exp_opt);
                    for (bname, bty) in lp.bound {
                        block_locals.insert(bname, bty);
                    }
                    let _ = writeln!(out, "{inner_pad}let {} = {val_code};{loc}", lp.code);
                }
                Stmt::VarDecl { name, value } => {
                    let inferred = self.infer_expr_type(&value.node, &block_locals);
                    let exp_opt =
                        (!matches!(inferred, RustType::Unit | RustType::Unknown)).then_some(&inferred);
                    let val_code = self.emit_expr(&value.node, exp_opt, &mut block_locals, indent + 1);
                    block_locals.insert(name.clone(), inferred);
                    let _ = writeln!(out, "{inner_pad}let mut {} = {val_code};{loc}", rust_ident(name));
                }
                Stmt::VarAssign { name, value } => {
                    if let Some(inplace) =
                        self.try_emit_inplace_var_assign(name, &value.node, &mut block_locals, indent + 1)
                    {
                        let _ = writeln!(out, "{inner_pad}{inplace};{loc}");
                    } else {
                        let target_ty = block_locals.get(name).cloned();
                        let val_code =
                            self.emit_expr(&value.node, target_ty.as_ref(), &mut block_locals, indent + 1);
                        let _ = writeln!(out, "{inner_pad}{} = {val_code};{loc}", rust_ident(name));
                    }
                }
                Stmt::Expr(e) => {
                    let code = self.emit_expr(&e.node, None, &mut block_locals, indent + 1);
                    let needs_semi = !matches!(
                        &e.node,
                        Expr::If { .. } | Expr::Match { .. } | Expr::Block(_)
                    );
                    if needs_semi {
                        let _ = writeln!(out, "{inner_pad}{code};{loc}");
                    } else {
                        let _ = writeln!(out, "{inner_pad}{code}");
                    }
                }
                Stmt::Return(e) => {
                    let ret_exp = self.current_fn_ret.clone().or_else(|| expected.cloned());
                    let code = self.emit_expr(&e.node, ret_exp.as_ref(), &mut block_locals, indent + 1);
                    let _ = writeln!(out, "{inner_pad}return {code};{loc}");
                }
                Stmt::Break => {
                    let _ = writeln!(out, "{inner_pad}break;{loc}");
                }
                Stmt::For {
                    pattern,
                    iter,
                    body,
                } => {
                    let iter_ty = self.infer_expr_type(&iter.node, &block_locals);
                    let is_slice_ref = matches!(iter_ty, RustType::SliceRef(_));
                    let elem_ty = match iter_ty {
                        RustType::Vec(inner)
                        | RustType::SliceRef(inner)
                        | RustType::BTreeSet(inner) => *inner,
                        RustType::BTreeMap(k, v) => RustType::Tuple(vec![*k, *v]),
                        _ => RustType::Unknown,
                    };
                    let iter_code = if is_slice_ref {
                        let base = self.emit_receiver(&iter.node, &mut block_locals, indent + 1);
                        if elem_ty.is_copy() {
                            format!("{base}.iter().copied()")
                        } else {
                            format!("{base}.iter().cloned()")
                        }
                    } else {
                        self.emit_expr(&iter.node, None, &mut block_locals, indent + 1)
                    };
                    let mut for_locals = block_locals.clone();
                    let lp = self.emit_pattern(&pattern.node, Some(&elem_ty));
                    for (bname, bty) in lp.bound {
                        for_locals.insert(bname, bty);
                    }
                    let body_code = self.emit_block(body, None, &mut for_locals, indent + 1);
                    let _ = writeln!(out, "{inner_pad}for {} in {iter_code} {body_code}", lp.code);
                }
                Stmt::While { cond, body } => {
                    let cond_code = self.emit_expr(
                        &cond.node,
                        Some(&RustType::Bool),
                        &mut block_locals,
                        indent + 1,
                    );
                    let body_code = self.emit_block(body, None, &mut block_locals, indent + 1);
                    let _ = writeln!(out, "{inner_pad}while {cond_code} {body_code}");
                }
            }
        }

        if let Some(tail) = &block.tail {
            let loc = self.roc_line_comment(tail.span.start.0);
            let tail_code = self.emit_expr(&tail.node, expected, &mut block_locals, indent + 1);
            if loc.is_empty() || tail_code.contains('\n') {
                let _ = writeln!(out, "{inner_pad}{tail_code}");
            } else {
                let _ = writeln!(out, "{inner_pad}{tail_code}{loc}");
            }
        }
    }

    /// Lower idiomatic Roc 0.1.0 loop accumulators into O(1)/O(M) in-place Rust mutations:
    /// - `$xs = $xs.append(item)` / `List.append($xs, item)` -> `xs.push(item)`
    /// - `$xs = $xs.concat(other)` / `List.concat($xs, other)` -> `xs.extend(other)`
    /// - `$s = Str.concat($s, part)` -> `s.push_str(part)`
    /// - `$n = $n + k` / `$n = $n - k` -> `n += k` / `n -= k`
    fn try_emit_inplace_var_assign(
        &mut self,
        var_name: &str,
        value: &Expr,
        locals: &mut BTreeMap<String, RustType>,
        indent: usize,
    ) -> Option<String> {
        let is_same_var = |e: &Expr| matches!(e, Expr::VarIdent(n) | Expr::Ident(n) if n == var_name);
        let rname = rust_ident(var_name);
        let target_ty = locals.get(var_name).cloned();
        let elem_ty = match &target_ty {
            Some(RustType::Vec(inner)) => Some(inner.as_ref()),
            _ => None,
        };

        match value {
            Expr::MethodCall {
                receiver,
                method,
                args,
            } if is_same_var(&receiver.node) => match (method.as_str(), args.as_slice()) {
                ("append", [item]) => {
                    let arg = self.emit_expr(&item.node, elem_ty, locals, indent);
                    Some(format!("{rname}.push({arg})"))
                }
                ("concat", [other]) => {
                    let arg = self.emit_expr(&other.node, None, locals, indent);
                    Some(format!("{rname}.extend({arg})"))
                }
                ("insert", [k, v]) => {
                    let (k_ty, v_ty) = match &target_ty {
                        Some(RustType::BTreeMap(kt, vt)) => (Some(kt.as_ref()), Some(vt.as_ref())),
                        _ => (None, None),
                    };
                    let k_code = self.emit_expr(&k.node, k_ty, locals, indent);
                    let v_code = self.emit_expr(&v.node, v_ty, locals, indent);
                    Some(format!("{rname}.insert({k_code}, {v_code})"))
                }
                ("insert", [item]) => {
                    let s_ty = match &target_ty {
                        Some(RustType::BTreeSet(inner)) => Some(inner.as_ref()),
                        _ => None,
                    };
                    let item_code = self.emit_expr(&item.node, s_ty, locals, indent);
                    Some(format!("{rname}.insert({item_code})"))
                }
                ("remove", [k]) => {
                    let k_ty = match &target_ty {
                        Some(RustType::BTreeMap(kt, _) | RustType::BTreeSet(kt)) => {
                            Some(kt.as_ref())
                        }
                        _ => None,
                    };
                    let k_code = self.emit_expr(&k.node, k_ty, locals, indent);
                    Some(format!("{rname}.remove(&{k_code})"))
                }
                _ => None,
            },
            Expr::Call { callee, args } => {
                if let Expr::Qualified { path, member } = &callee.node
                    && path.len() == 1
                {
                    match (path[0].as_str(), member.as_str(), args.as_slice()) {
                        ("List", "append", [first, item]) if is_same_var(&first.node) => {
                            let arg = self.emit_expr(&item.node, elem_ty, locals, indent);
                            Some(format!("{rname}.push({arg})"))
                        }
                        ("List", "concat", [first, other]) if is_same_var(&first.node) => {
                            let arg = self.emit_expr(&other.node, None, locals, indent);
                            Some(format!("{rname}.extend({arg})"))
                        }
                        ("Dict", "insert", [first, k, v]) if is_same_var(&first.node) => {
                            let (k_ty, v_ty) = match &target_ty {
                                Some(RustType::BTreeMap(kt, vt)) => {
                                    (Some(kt.as_ref()), Some(vt.as_ref()))
                                }
                                _ => (None, None),
                            };
                            let k_code = self.emit_expr(&k.node, k_ty, locals, indent);
                            let v_code = self.emit_expr(&v.node, v_ty, locals, indent);
                            Some(format!("{rname}.insert({k_code}, {v_code})"))
                        }
                        ("Dict" | "Set", "remove", [first, k]) if is_same_var(&first.node) => {
                            let k_ty = match &target_ty {
                                Some(RustType::BTreeMap(kt, _) | RustType::BTreeSet(kt)) => {
                                    Some(kt.as_ref())
                                }
                                _ => None,
                            };
                            let k_code = self.emit_expr(&k.node, k_ty, locals, indent);
                            Some(format!("{rname}.remove(&{k_code})"))
                        }
                        ("Set", "insert", [first, item]) if is_same_var(&first.node) => {
                            let s_ty = match &target_ty {
                                Some(RustType::BTreeSet(inner)) => Some(inner.as_ref()),
                                _ => None,
                            };
                            let item_code = self.emit_expr(&item.node, s_ty, locals, indent);
                            Some(format!("{rname}.insert({item_code})"))
                        }
                        ("Str", "concat", [first, part]) if is_same_var(&first.node) => {
                            let arg = self.emit_str_ref_arg(&part.node, locals, indent);
                            Some(format!("{rname}.push_str({arg})"))
                        }
                        _ => None,
                    }
                } else {
                    None
                }
            }
            Expr::Binary {
                op: op @ (BinaryOp::Add | BinaryOp::Sub),
                lhs,
                rhs,
            } if is_same_var(&lhs.node) => {
                let rhs_code = self.emit_expr(&rhs.node, target_ty.as_ref(), locals, indent);
                let assign_op = if *op == BinaryOp::Add { "+=" } else { "-=" };
                Some(format!("{rname} {assign_op} {rhs_code}"))
            }
            _ => None,
        }
    }

    fn lookup_field_type(&self, target_ty: &RustType, field: &str) -> Option<RustType> {
        if let Some(struct_name) = target_ty.named_type()
            && let Some(fields) = self.structs.get(struct_name)
        {
            return fields
                .iter()
                .find(|(n, _)| n == field)
                .map(|(_, ty)| ty.clone());
        }
        None
    }

    fn infer_expr_type(&self, expr: &Expr, locals: &BTreeMap<String, RustType>) -> RustType {
        match expr {
            Expr::Bool(_) | Expr::Unary { op: UnaryOp::Not, .. } => RustType::Bool,
            Expr::Int { suffix, .. } => suffix.as_ref().map_or(RustType::U64, rust_type_from_suffix),
            Expr::Float { suffix, .. } => match suffix {
                Some(NumSuffix::F32) => RustType::F32,
                _ => RustType::F64,
            },
            Expr::String(_) => RustType::String,
            Expr::Ident(n) | Expr::VarIdent(n) => locals
                .get(n)
                .or_else(|| self.const_fns.get(n))
                .cloned()
                .unwrap_or(RustType::Unknown),
            Expr::Qualified { path, member } => {
                if path.len() == 1 && self.namespace_modules.contains(&path[0]) {
                    self.const_fns
                        .get(member)
                        .cloned()
                        .unwrap_or(RustType::Unknown)
                } else {
                    RustType::Unknown
                }
            }
            Expr::NominalWrap { path, .. } => path
                .last()
                .map_or(RustType::Unknown, |n| RustType::Named(n.clone())),
            Expr::Record { spread, fields } => {
                if spread.is_none() && fields.is_empty() {
                    RustType::Unit
                } else {
                    self.resolve_struct_name(spread.as_deref(), fields, None, locals)
                        .map_or(RustType::Unknown, RustType::Named)
                }
            }
            Expr::Tuple(items) => {
                if items.is_empty() {
                    RustType::Unit
                } else {
                    RustType::Tuple(
                        items
                            .iter()
                            .map(|it| self.infer_expr_type(&it.node, locals))
                            .collect(),
                    )
                }
            }
            Expr::FieldAccess { target, field } => {
                let target_ty = self.infer_expr_type(&target.node, locals);
                self.lookup_field_type(&target_ty, field)
                    .unwrap_or(RustType::Unknown)
            }
            Expr::Call { callee, args } => match &callee.node {
                Expr::Ident(n) => self
                    .current_impl_type
                    .as_deref()
                    .and_then(|nom| self.nominal_methods.get(nom))
                    .and_then(|m| m.get(n))
                    .or_else(|| self.fn_sigs.get(n))
                    .map_or(RustType::Unknown, |sig| sig.ret.clone()),
                Expr::Qualified { path, member } => {
                    if path.len() == 1 && self.namespace_modules.contains(&path[0]) {
                        self.fn_sigs
                            .get(member)
                            .map_or(RustType::Unknown, |sig| sig.ret.clone())
                    } else if path.len() == 1
                        && let Some(sig) = self
                            .nominal_methods
                            .get(&path[0])
                            .and_then(|m| m.get(member))
                    {
                        sig.ret.clone()
                    } else if path.len() == 1 && path[0] == "Html" {
                        if member == "to_html" {
                            RustType::String
                        } else {
                            RustType::Named("roc_html::VNode".to_string())
                        }
                    } else if path.len() == 1 && path[0] == "Attr" {
                        RustType::Named("roc_html::Attr".to_string())
                    } else if path.len() == 1 && path[0] == "List" {
                        match member.as_str() {
                            "len" | "count_if" => RustType::U64,
                            "is_empty" | "contains" | "any" | "all" => RustType::Bool,
                            "map" => args
                                .get(1)
                                .and_then(|f| match &f.node {
                                    Expr::Lambda { body, .. } => {
                                        let ret = self.infer_expr_type(&body.node, locals);
                                        (!matches!(ret, RustType::Unknown)).then(|| RustType::Vec(Box::new(ret)))
                                    }
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            "first" | "last" | "get" | "find_first" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::Vec(inner) => {
                                        Some(RustType::Result(inner, Box::new(RustType::String)))
                                    }
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            "keep_if" | "drop_if" | "reverse" | "sort_asc" | "sort_desc"
                            | "take_first" | "take_last" | "drop_first" | "drop_last"
                            | "sublist" | "append" | "prepend" | "concat" => args
                                .first()
                                .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals)),
                            _ => RustType::Unknown,
                        }
                    } else if path.len() == 1 && path[0] == "Dict" {
                        match member.as_str() {
                            "len" => RustType::U64,
                            "is_empty" | "contains" => RustType::Bool,
                            "empty" => RustType::BTreeMap(
                                Box::new(RustType::Unknown),
                                Box::new(RustType::Unknown),
                            ),
                            "single" => {
                                let k = args.first().map_or(RustType::Unknown, |a| {
                                    self.infer_expr_type(&a.node, locals)
                                });
                                let v = args.get(1).map_or(RustType::Unknown, |a| {
                                    self.infer_expr_type(&a.node, locals)
                                });
                                RustType::BTreeMap(Box::new(k), Box::new(v))
                            }
                            "from_list" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::Vec(inner) => match *inner {
                                        RustType::Tuple(mut elems) if elems.len() == 2 => {
                                            let v = elems.pop().unwrap_or(RustType::Unknown);
                                            let k = elems.pop().unwrap_or(RustType::Unknown);
                                            Some(RustType::BTreeMap(Box::new(k), Box::new(v)))
                                        }
                                        _ => None,
                                    },
                                    _ => None,
                                })
                                .unwrap_or_else(|| {
                                    RustType::BTreeMap(
                                        Box::new(RustType::Unknown),
                                        Box::new(RustType::Unknown),
                                    )
                                }),
                            "insert" | "remove" | "insert_all" => args
                                .first()
                                .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals)),
                            "get" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::BTreeMap(_, v) => {
                                        Some(RustType::Result(v, Box::new(RustType::String)))
                                    }
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            "keys" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::BTreeMap(k, _) => Some(RustType::Vec(k)),
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            "values" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::BTreeMap(_, v) => Some(RustType::Vec(v)),
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            _ => RustType::Unknown,
                        }
                    } else if path.len() == 1 && path[0] == "Set" {
                        match member.as_str() {
                            "len" => RustType::U64,
                            "is_empty" | "contains" => RustType::Bool,
                            "empty" => RustType::BTreeSet(Box::new(RustType::Unknown)),
                            "single" => {
                                let e = args.first().map_or(RustType::Unknown, |a| {
                                    self.infer_expr_type(&a.node, locals)
                                });
                                RustType::BTreeSet(Box::new(e))
                            }
                            "from_list" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::Vec(inner) => Some(RustType::BTreeSet(inner)),
                                    _ => None,
                                })
                                .unwrap_or_else(|| RustType::BTreeSet(Box::new(RustType::Unknown))),
                            "insert" | "remove" | "union" | "intersection" | "difference" => args
                                .first()
                                .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals)),
                            "to_list" => args
                                .first()
                                .map(|a| self.infer_expr_type(&a.node, locals))
                                .and_then(|t| match t {
                                    RustType::BTreeSet(inner) => Some(RustType::Vec(inner)),
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            _ => RustType::Unknown,
                        }
                    } else if path.len() == 1 && path[0] == "Par" {
                        match member.strip_suffix('!').unwrap_or(member.as_str()) {
                            "thread_count" => RustType::U64,
                            "map" => args
                                .get(1)
                                .and_then(|f| match &f.node {
                                    Expr::Lambda { body, .. } => {
                                        let ret = self.infer_expr_type(&body.node, locals);
                                        (!matches!(ret, RustType::Unknown)).then(|| RustType::Vec(Box::new(ret)))
                                    }
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            "try_map" => args
                                .get(1)
                                .and_then(|f| match &f.node {
                                    Expr::Lambda { body, .. } => match self.infer_expr_type(&body.node, locals) {
                                        RustType::Result(ok, err) => Some(RustType::Result(
                                            Box::new(RustType::Vec(ok)),
                                            err,
                                        )),
                                        _ => None,
                                    },
                                    _ => None,
                                })
                                .unwrap_or(RustType::Unknown),
                            _ => RustType::Unknown,
                        }
                    } else if path.len() == 1 && path[0] == "Str" {
                        match member.as_str() {
                            "is_empty" | "starts_with" | "ends_with" | "contains" => RustType::Bool,
                            "count_utf8_bytes" => RustType::U64,
                            "to_utf8" => RustType::Vec(Box::new(RustType::U8)),
                            "split_on" => RustType::Vec(Box::new(RustType::String)),
                            "from_utf8" => RustType::Result(
                                Box::new(RustType::String),
                                Box::new(RustType::String),
                            ),
                            "to_u64" => RustType::Result(
                                Box::new(RustType::U64),
                                Box::new(RustType::String),
                            ),
                            "to_i64" => RustType::Result(
                                Box::new(RustType::I64),
                                Box::new(RustType::String),
                            ),
                            "to_i32" => RustType::Result(
                                Box::new(RustType::I32),
                                Box::new(RustType::String),
                            ),
                            "to_u32" => RustType::Result(
                                Box::new(RustType::U32),
                                Box::new(RustType::String),
                            ),
                            "to_u16" => RustType::Result(
                                Box::new(RustType::U16),
                                Box::new(RustType::String),
                            ),
                            "to_f64" => RustType::Result(
                                Box::new(RustType::F64),
                                Box::new(RustType::String),
                            ),
                            "split_first" | "split_last" => RustType::Result(
                                Box::new(RustType::Tuple(vec![RustType::String, RustType::String])),
                                Box::new(RustType::String),
                            ),
                            _ => RustType::String,
                        }
                    } else if path.len() == 1 && path[0] == "Try" {
                        match member.as_str() {
                            "is_ok" | "is_err" => RustType::Bool,
                            "ok_or" | "with_default" => args
                                .get(1)
                                .map_or(RustType::Unknown, |a| self.infer_expr_type(&a.node, locals)),
                            _ => RustType::Unknown,
                        }
                    } else {
                        RustType::Unknown
                    }
                }
                _ => RustType::Unknown,
            },
            Expr::MethodCall {
                receiver, method, ..
            } => {
                if let Some(nom_name) = self.infer_expr_type(&receiver.node, locals).named_type()
                    && let Some(sig) = self
                        .nominal_methods
                        .get(nom_name)
                        .and_then(|m| m.get(method.as_str()))
                {
                    return sig.ret.clone();
                }
                match method.as_str() {
                "is_empty" | "ends_with" | "starts_with" | "contains" => RustType::Bool,
                "len" => RustType::U64,
                "to_u64" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::U64), Box::new(RustType::String))
                } else {
                    RustType::U64
                },
                "to_u8" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::U8), Box::new(RustType::String))
                } else {
                    RustType::U8
                },
                "to_u16" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::U16), Box::new(RustType::String))
                } else {
                    RustType::U16
                },
                "to_u32" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::U32), Box::new(RustType::String))
                } else {
                    RustType::U32
                },
                "to_i32" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::I32), Box::new(RustType::String))
                } else {
                    RustType::I32
                },
                "to_i64" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::I64), Box::new(RustType::String))
                } else {
                    RustType::I64
                },
                "to_f32" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::F32), Box::new(RustType::String))
                } else {
                    RustType::F32
                },
                "to_f64" => if self.infer_expr_type(&receiver.node, locals).is_str_like() {
                    RustType::Result(Box::new(RustType::F64), Box::new(RustType::String))
                } else {
                    RustType::F64
                },
                "trim" | "trim_start" | "trim_end" | "to_str" | "to_lowercase" | "to_uppercase"
                | "replace_each" | "join_with" | "drop_prefix" | "drop_suffix" => RustType::String,
                "split_on" => RustType::Vec(Box::new(RustType::String)),
                "to_utf8" => RustType::Vec(Box::new(RustType::U8)),
                "append" | "concat" | "reverse" | "keep_if" | "drop_if" | "take_first"
                | "drop_first" | "sublist" | "sort_asc" | "sort_desc" | "insert" | "remove"
                | "union" | "intersection" | "difference" => {
                    self.infer_expr_type(&receiver.node, locals)
                }
                "keys" => match self.infer_expr_type(&receiver.node, locals) {
                    RustType::BTreeMap(k, _) => RustType::Vec(k),
                    _ => RustType::Unknown,
                },
                "values" => match self.infer_expr_type(&receiver.node, locals) {
                    RustType::BTreeMap(_, v) => RustType::Vec(v),
                    _ => RustType::Unknown,
                },
                "to_list" => match self.infer_expr_type(&receiver.node, locals) {
                    RustType::BTreeSet(inner) => RustType::Vec(inner),
                    RustType::BTreeMap(k, v) => {
                        RustType::Vec(Box::new(RustType::Tuple(vec![*k, *v])))
                    }
                    _ => RustType::Unknown,
                },
                "get" | "first" | "last" => match self.infer_expr_type(&receiver.node, locals) {
                    RustType::Vec(inner) | RustType::SliceRef(inner) => {
                        RustType::Result(inner, Box::new(RustType::String))
                    }
                    RustType::BTreeMap(_, v) => {
                        RustType::Result(v, Box::new(RustType::String))
                    }
                    _ => RustType::Unknown,
                },
                _ => RustType::Unknown,
            }
            }
            Expr::List(items) => {
                let elem = items
                    .first()
                    .map_or(RustType::Unknown, |it| self.infer_expr_type(&it.node, locals));
                RustType::Vec(Box::new(elem))
            }
            Expr::Binary { op, lhs, .. } => match op {
                BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::Eq
                | BinaryOp::Neq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq => RustType::Bool,
                _ => self.infer_expr_type(&lhs.node, locals),
            },
            Expr::Unary { op: UnaryOp::Neg, expr } => self.infer_expr_type(&expr.node, locals),
            Expr::If { then_branch, .. } => self.infer_expr_type(&then_branch.node, locals),
            Expr::Match { scrutinee, arms } => {
                let scrut_ty = self.infer_expr_type(&scrutinee.node, locals);
                if let RustType::Result(ok_ty, _) = &scrut_ty
                    && !matches!(ok_ty.as_ref(), RustType::Unknown)
                {
                    for arm in arms {
                        if let Pattern::Tag { name, args, .. } = &arm.pattern.node
                            && name == "Ok"
                            && let Some(arg) = args.first()
                            && let Pattern::Ident(var) = &arg.node
                            && matches!(&arm.body.node, Expr::Ident(b) if b == var)
                        {
                            return (**ok_ty).clone();
                        }
                    }
                }
                arms.iter()
                    .map(|a| self.infer_expr_type(&a.body.node, locals))
                    .find(|t| !matches!(t, RustType::Unknown | RustType::Unit))
                    .unwrap_or(RustType::Unknown)
            }
            Expr::Block(block) => block
                .tail
                .as_ref()
                .map_or(RustType::Unit, |t| self.infer_expr_type(&t.node, locals)),
            Expr::Tag(tag) => self
                .resolve_enum_for_tag(tag, None)
                .map_or(RustType::Unknown, RustType::Named),
            _ => RustType::Unknown,
        }
    }
    fn roc_line_comment(&self, byte_offset: u32) -> String {
        if self.line_starts.is_empty() {
            return String::new();
        }
        let line = match self.line_starts.binary_search(&byte_offset) {
            Ok(idx) => idx + 1,
            Err(idx) => idx.max(1),
        };
        format!(" // roc:L{line}")
    }
}

fn compute_line_starts(source: &str) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(u32::try_from(idx + 1).unwrap_or(u32::MAX));
        }
    }
    starts
}

fn is_namespace_module_type(ty: &TypeExpr) -> bool {
    matches!(
        ty,
        TypeExpr::Record(fields) if fields.is_empty()
    ) || matches!(
        ty,
        TypeExpr::TagUnion { tags, .. } if tags.is_empty()
    )
}

fn format_type_params(params: &[String]) -> String {
    if params.is_empty() {
        String::new()
    } else {
        format!("<{}>", params.join(", "))
    }
}

fn format_fn_generics(sig: &FnSig, skip: &BTreeSet<String>) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut needs_ord: BTreeMap<String, bool> = BTreeMap::new();
    for p in &sig.params {
        collect_generic_bounds(p, false, &mut order, &mut needs_ord);
    }
    collect_generic_bounds(&sig.ret, false, &mut order, &mut needs_ord);
    let rendered: Vec<String> = order
        .into_iter()
        .filter(|name| !skip.contains(name))
        .map(|name| {
            if needs_ord.get(&name).copied().unwrap_or(false) {
                format!("{name}: Clone + PartialEq + Ord")
            } else {
                format!("{name}: Clone + PartialEq")
            }
        })
        .collect();
    if rendered.is_empty() {
        return String::new();
    }
    format!("<{}>", rendered.join(", "))
}

fn collect_generic_bounds(
    ty: &RustType,
    ord_ctx: bool,
    order: &mut Vec<String>,
    needs_ord: &mut BTreeMap<String, bool>,
) {
    match ty {
        RustType::Generic(name) => {
            if !needs_ord.contains_key(name) {
                order.push(name.clone());
            }
            let entry = needs_ord.entry(name.clone()).or_insert(false);
            *entry |= ord_ctx;
        }
        RustType::Vec(inner) | RustType::SliceRef(inner) => {
            collect_generic_bounds(inner, false, order, needs_ord);
        }
        RustType::BTreeSet(inner) => collect_generic_bounds(inner, true, order, needs_ord),
        RustType::BTreeMap(k, v) => {
            collect_generic_bounds(k, true, order, needs_ord);
            collect_generic_bounds(v, false, order, needs_ord);
        }
        RustType::Result(ok, err) => {
            collect_generic_bounds(ok, false, order, needs_ord);
            collect_generic_bounds(err, false, order, needs_ord);
        }
        RustType::Tuple(items) | RustType::Applied(_, items) => {
            for item in items {
                collect_generic_bounds(item, false, order, needs_ord);
            }
        }
        RustType::Fn(params, ret) => {
            for p in params {
                collect_generic_bounds(p, false, order, needs_ord);
            }
            collect_generic_bounds(ret, false, order, needs_ord);
        }
        _ => {}
    }
}

fn pattern_has_top_level_list(pat: &Pattern) -> bool {
    match pat {
        Pattern::List { .. } => true,
        Pattern::Or(alts) => alts.iter().any(|a| pattern_has_top_level_list(&a.node)),
        Pattern::As { pattern, .. } => pattern_has_top_level_list(&pattern.node),
        _ => false,
    }
}

fn is_borrowable_place(expr: &Expr, const_fns: &BTreeMap<String, RustType>) -> bool {
    match expr {
        Expr::Ident(name) | Expr::VarIdent(name) => !const_fns.contains_key(name),
        Expr::FieldAccess { target, .. } => is_borrowable_place(&target.node, const_fns),
        _ => false,
    }
}

fn collect_first_class_idents(expr: &Expr, out: &mut BTreeSet<String>) {
    match expr {
        Expr::Ident(name) | Expr::VarIdent(name) => {
            out.insert(name.clone());
        }
        Expr::Call { callee, args } => {
            if !matches!(&callee.node, Expr::Ident(_)) {
                collect_first_class_idents(&callee.node, out);
            }
            for a in args {
                collect_first_class_idents(&a.node, out);
            }
        }
        Expr::MethodCall { receiver, args, .. } => {
            collect_first_class_idents(&receiver.node, out);
            for a in args {
                collect_first_class_idents(&a.node, out);
            }
        }
        Expr::FieldAccess { target, .. }
        | Expr::TupleIndex { target, .. }
        | Expr::Unary { expr: target, .. }
        | Expr::Try(target)
        | Expr::Return(target)
        | Expr::NominalWrap { inner: target, .. } => {
            collect_first_class_idents(&target.node, out);
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_first_class_idents(&lhs.node, out);
            collect_first_class_idents(&rhs.node, out);
        }
        Expr::String(parts) => {
            for p in parts {
                if let StringPart::Interp(e) = p {
                    collect_first_class_idents(&e.node, out);
                }
            }
        }
        Expr::List(xs) | Expr::Tuple(xs) => {
            for x in xs {
                collect_first_class_idents(&x.node, out);
            }
        }
        Expr::Record { spread, fields } => {
            if let Some(sp) = spread {
                collect_first_class_idents(&sp.node, out);
            }
            for f in fields {
                collect_first_class_idents(&f.value.node, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_first_class_idents(&cond.node, out);
            collect_first_class_idents(&then_branch.node, out);
            if let Some(eb) = else_branch {
                collect_first_class_idents(&eb.node, out);
            }
        }
        Expr::Match { scrutinee, arms } => {
            collect_first_class_idents(&scrutinee.node, out);
            for arm in arms {
                collect_first_class_idents(&arm.body.node, out);
            }
        }
        Expr::Lambda { body, .. } => collect_first_class_idents(&body.node, out),
        Expr::Block(block) => collect_first_class_idents_block(block, out),
        Expr::Int { .. }
        | Expr::Float { .. }
        | Expr::Bool(_)
        | Expr::Tag(_)
        | Expr::Qualified { .. }
        | Expr::Break => {}
    }
}

fn collect_first_class_idents_block(block: &Block, out: &mut BTreeSet<String>) {
    for st in &block.stmts {
        match &st.node {
            Stmt::Let { value, .. }
            | Stmt::VarDecl { value, .. }
            | Stmt::VarAssign { value, .. }
            | Stmt::Expr(value)
            | Stmt::Return(value) => collect_first_class_idents(&value.node, out),
            Stmt::For { iter, body, .. } => {
                collect_first_class_idents(&iter.node, out);
                collect_first_class_idents_block(body, out);
            }
            Stmt::While { cond, body } => {
                collect_first_class_idents(&cond.node, out);
                collect_first_class_idents_block(body, out);
            }
            Stmt::Break => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_first_class_idents(&tail.node, out);
    }
}

fn pattern_binds_name(pat: &Pattern, name: &str) -> bool {
    match pat {
        Pattern::Ident(n) => n == name,
        Pattern::Tuple(xs) => xs.iter().any(|x| pattern_binds_name(&x.node, name)),
        Pattern::Record(fields) => fields.iter().any(|f| {
            f.pattern
                .as_ref()
                .map_or(f.name == name, |p| pattern_binds_name(&p.node, name))
        }),
        Pattern::Tag { args, .. } => args.iter().any(|a| pattern_binds_name(&a.node, name)),
        Pattern::List {
            before,
            rest,
            after,
        } => {
            before.iter().any(|i| pattern_binds_name(&i.node, name))
                || after.iter().any(|i| pattern_binds_name(&i.node, name))
                || matches!(rest, Some(ListRest::Named(n)) if n == name)
        }
        Pattern::Or(alts) => alts.iter().any(|a| pattern_binds_name(&a.node, name)),
        Pattern::As { pattern, name: an } => an == name || pattern_binds_name(&pattern.node, name),
        Pattern::NominalUnwrap { inner, .. } => pattern_binds_name(&inner.node, name),
        _ => false,
    }
}

fn is_str_read_only_method(method: &str) -> bool {
    matches!(
        method,
        "len"
            | "is_empty"
            | "starts_with"
            | "ends_with"
            | "contains"
            | "trim"
            | "trim_start"
            | "trim_end"
            | "to_lowercase"
            | "to_uppercase"
            | "to_utf8"
            | "split_on"
            | "drop_prefix"
            | "drop_suffix"
            | "replace_each"
            | "to_u8"
            | "to_u16"
            | "to_u32"
            | "to_u64"
            | "to_i32"
            | "to_i64"
            | "to_f32"
            | "to_f64"
    )
}

fn is_slice_read_only_method(method: &str) -> bool {
    matches!(method, "len" | "is_empty" | "get" | "first" | "last" | "contains")
}

/// Returns `true` if `name` is referenced at least once in `expr` and ONLY in read-only `&str`
/// positions (never moved, returned, stored, shadowed, or passed to an owned `String` parameter).
fn is_str_param_read_only(name: &str, expr: &Expr) -> bool {
    let mut seen = false;
    check_str_param_ro(name, expr, &mut seen) && seen
}

fn check_str_param_ro(name: &str, expr: &Expr, seen: &mut bool) -> bool {
    match expr {
        Expr::Ident(n) | Expr::VarIdent(n) => n != name,
        Expr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let recv_ok = match &receiver.node {
                Expr::Ident(n) if n == name => {
                    *seen = true;
                    is_str_read_only_method(method)
                }
                other => check_str_param_ro(name, other, seen),
            };
            if !recv_ok {
                return false;
            }
            for (idx, a) in args.iter().enumerate() {
                let arg_is_str_ref_pos = idx == 0
                    && matches!(
                        method.as_str(),
                        "starts_with" | "ends_with" | "contains" | "split_on" | "drop_prefix" | "drop_suffix"
                    );
                if arg_is_str_ref_pos && matches!(&a.node, Expr::Ident(n) if n == name) {
                    *seen = true;
                } else if !check_str_param_ro(name, &a.node, seen) {
                    return false;
                }
            }
            true
        }
        Expr::String(parts) => parts.iter().all(|p| match p {
            StringPart::Literal(_) => true,
            StringPart::Interp(e) => {
                if matches!(&e.node, Expr::Ident(n) if n == name) {
                    *seen = true;
                    true
                } else {
                    check_str_param_ro(name, &e.node, seen)
                }
            }
        }),
        Expr::Binary {
            op: BinaryOp::Eq | BinaryOp::Neq,
            lhs,
            rhs,
        } => {
            let l_is = matches!(&lhs.node, Expr::Ident(n) if n == name);
            let r_is = matches!(&rhs.node, Expr::Ident(n) if n == name);
            if l_is {
                *seen = true;
            }
            if r_is {
                *seen = true;
            }
            let l_ok = l_is || check_str_param_ro(name, &lhs.node, seen);
            let r_ok = r_is || check_str_param_ro(name, &rhs.node, seen);
            l_ok && r_ok
        }
        Expr::Binary { lhs, rhs, .. } => {
            check_str_param_ro(name, &lhs.node, seen) && check_str_param_ro(name, &rhs.node, seen)
        }
        Expr::Match { scrutinee, arms } => {
            let scrut_is_name = matches!(&scrutinee.node, Expr::Ident(n) if n == name);
            let is_str_arms = arms
                .iter()
                .any(|arm| pattern_has_top_level_string(&arm.pattern.node));
            let scrut_ok = if scrut_is_name {
                *seen = true;
                is_str_arms
            } else {
                check_str_param_ro(name, &scrutinee.node, seen)
            };
            scrut_ok
                && arms.iter().all(|arm| {
                    !pattern_binds_name(&arm.pattern.node, name)
                        && check_str_param_ro(name, &arm.body.node, seen)
                })
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            check_str_param_ro(name, &cond.node, seen)
                && check_str_param_ro(name, &then_branch.node, seen)
                && else_branch
                    .as_ref()
                    .is_none_or(|eb| check_str_param_ro(name, &eb.node, seen))
        }
        Expr::Block(block) => check_str_param_ro_block(name, block, seen),
        Expr::Call { callee, args } => {
            check_str_param_ro(name, &callee.node, seen)
                && args.iter().all(|a| check_str_param_ro(name, &a.node, seen))
        }
        Expr::FieldAccess { target, .. }
        | Expr::TupleIndex { target, .. }
        | Expr::Unary { expr: target, .. }
        | Expr::Try(target)
        | Expr::Return(target)
        | Expr::NominalWrap { inner: target, .. } => check_str_param_ro(name, &target.node, seen),
        Expr::List(xs) | Expr::Tuple(xs) => {
            xs.iter().all(|x| check_str_param_ro(name, &x.node, seen))
        }
        Expr::Record { spread, fields } => {
            spread
                .as_ref()
                .is_none_or(|s| check_str_param_ro(name, &s.node, seen))
                && fields
                    .iter()
                    .all(|f| check_str_param_ro(name, &f.value.node, seen))
        }
        Expr::Lambda { params, body } => {
            if params.iter().any(|p| pattern_binds_name(&p.node, name)) {
                return false;
            }
            // Conservatively disallow capturing borrowed `&str` inside nested closures (e.g. Rayon).
            !expr_mentions_ident(&body.node, name)
        }
        Expr::Int { .. }
        | Expr::Float { .. }
        | Expr::Bool(_)
        | Expr::Tag(_)
        | Expr::Qualified { .. }
        | Expr::Break => true,
    }
}

fn check_str_param_ro_block(name: &str, block: &Block, seen: &mut bool) -> bool {
    for st in &block.stmts {
        let ok = match &st.node {
            Stmt::Let { pattern, value } => {
                !pattern_binds_name(&pattern.node, name)
                    && check_str_param_ro(name, &value.node, seen)
            }
            Stmt::VarDecl { name: vn, value } | Stmt::VarAssign { name: vn, value } => {
                vn != name && check_str_param_ro(name, &value.node, seen)
            }
            Stmt::Expr(v) | Stmt::Return(v) => check_str_param_ro(name, &v.node, seen),
            Stmt::For {
                pattern,
                iter,
                body,
            } => {
                !pattern_binds_name(&pattern.node, name)
                    && check_str_param_ro(name, &iter.node, seen)
                    && check_str_param_ro_block(name, body, seen)
            }
            Stmt::While { cond, body } => {
                check_str_param_ro(name, &cond.node, seen)
                    && check_str_param_ro_block(name, body, seen)
            }
            Stmt::Break => true,
        };
        if !ok {
            return false;
        }
    }
    block
        .tail
        .as_ref()
        .is_none_or(|t| check_str_param_ro(name, &t.node, seen))
}

fn is_slice_param_read_only(name: &str, expr: &Expr) -> bool {
    let mut seen = false;
    check_slice_param_ro(name, expr, &mut seen) && seen
}

fn check_slice_param_ro(name: &str, expr: &Expr, seen: &mut bool) -> bool {
    match expr {
        Expr::Ident(n) | Expr::VarIdent(n) => n != name,
        Expr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let recv_ok = match &receiver.node {
                Expr::Ident(n) if n == name => {
                    *seen = true;
                    is_slice_read_only_method(method)
                }
                other => check_slice_param_ro(name, other, seen),
            };
            recv_ok
                && args
                    .iter()
                    .all(|a| check_slice_param_ro(name, &a.node, seen))
        }
        Expr::Block(block) => check_slice_param_ro_block(name, block, seen),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            check_slice_param_ro(name, &cond.node, seen)
                && check_slice_param_ro(name, &then_branch.node, seen)
                && else_branch
                    .as_ref()
                    .is_none_or(|eb| check_slice_param_ro(name, &eb.node, seen))
        }
        Expr::Binary { lhs, rhs, .. } => {
            check_slice_param_ro(name, &lhs.node, seen)
                && check_slice_param_ro(name, &rhs.node, seen)
        }
        Expr::Match { scrutinee, arms } => {
            check_slice_param_ro(name, &scrutinee.node, seen)
                && arms.iter().all(|arm| {
                    !pattern_binds_name(&arm.pattern.node, name)
                        && check_slice_param_ro(name, &arm.body.node, seen)
                })
        }
        Expr::Call { callee, args } => {
            check_slice_param_ro(name, &callee.node, seen)
                && args
                    .iter()
                    .all(|a| check_slice_param_ro(name, &a.node, seen))
        }
        Expr::FieldAccess { target, .. }
        | Expr::TupleIndex { target, .. }
        | Expr::Unary { expr: target, .. }
        | Expr::Try(target)
        | Expr::Return(target)
        | Expr::NominalWrap { inner: target, .. } => {
            check_slice_param_ro(name, &target.node, seen)
        }
        Expr::String(parts) => parts.iter().all(|p| match p {
            StringPart::Literal(_) => true,
            StringPart::Interp(e) => check_slice_param_ro(name, &e.node, seen),
        }),
        Expr::List(xs) | Expr::Tuple(xs) => {
            xs.iter().all(|x| check_slice_param_ro(name, &x.node, seen))
        }
        Expr::Record { spread, fields } => {
            spread
                .as_ref()
                .is_none_or(|s| check_slice_param_ro(name, &s.node, seen))
                && fields
                    .iter()
                    .all(|f| check_slice_param_ro(name, &f.value.node, seen))
        }
        Expr::Lambda { params, body } => {
            !params.iter().any(|p| pattern_binds_name(&p.node, name))
                && !expr_mentions_ident(&body.node, name)
        }
        Expr::Int { .. }
        | Expr::Float { .. }
        | Expr::Bool(_)
        | Expr::Tag(_)
        | Expr::Qualified { .. }
        | Expr::Break => true,
    }
}

fn check_slice_param_ro_block(name: &str, block: &Block, seen: &mut bool) -> bool {
    for st in &block.stmts {
        let ok = match &st.node {
            Stmt::Let { pattern, value } => {
                !pattern_binds_name(&pattern.node, name)
                    && check_slice_param_ro(name, &value.node, seen)
            }
            Stmt::VarDecl { name: vn, value } | Stmt::VarAssign { name: vn, value } => {
                vn != name && check_slice_param_ro(name, &value.node, seen)
            }
            Stmt::Expr(v) | Stmt::Return(v) => check_slice_param_ro(name, &v.node, seen),
            Stmt::For {
                pattern,
                iter,
                body,
            } => {
                let iter_ok = if matches!(&iter.node, Expr::Ident(n) if n == name) {
                    *seen = true;
                    true
                } else {
                    check_slice_param_ro(name, &iter.node, seen)
                };
                !pattern_binds_name(&pattern.node, name)
                    && iter_ok
                    && check_slice_param_ro_block(name, body, seen)
            }
            Stmt::While { cond, body } => {
                check_slice_param_ro(name, &cond.node, seen)
                    && check_slice_param_ro_block(name, body, seen)
            }
            Stmt::Break => true,
        };
        if !ok {
            return false;
        }
    }
    block
        .tail
        .as_ref()
        .is_none_or(|t| check_slice_param_ro(name, &t.node, seen))
}

fn expr_mentions_ident(expr: &Expr, name: &str) -> bool {
    let mut set = BTreeSet::new();
    collect_first_class_idents(expr, &mut set);
    set.contains(name)
}

fn pattern_has_top_level_string(pat: &Pattern) -> bool {
    match pat {
        Pattern::String(_) => true,
        Pattern::Or(alts) => alts.iter().any(|a| pattern_has_top_level_string(&a.node)),
        _ => false,
    }
}

fn emit_str_match_pattern(pat: &Pattern) -> (String, Vec<String>) {
    match pat {
        Pattern::String(s) => (format!("{s:?}"), Vec::new()),
        Pattern::Ident(name) => (rust_ident(name), vec![name.clone()]),
        Pattern::Or(alts) => {
            let mut parts = Vec::with_capacity(alts.len());
            let mut bindings = Vec::new();
            for alt in alts {
                let (p, b) = emit_str_match_pattern(&alt.node);
                parts.push(p);
                bindings.extend(b);
            }
            (parts.join(" | "), bindings)
        }
        _ => ("_".to_string(), Vec::new()),
    }
}

const fn rust_num_suffix(suffix: &NumSuffix) -> &'static str {
    match suffix {
        NumSuffix::U8 => "u8",
        NumSuffix::U16 => "u16",
        NumSuffix::U32 => "u32",
        NumSuffix::U64 => "u64",
        NumSuffix::I8 => "i8",
        NumSuffix::I16 => "i16",
        NumSuffix::I32 => "i32",
        NumSuffix::I64 => "i64",
        NumSuffix::F32 => "f32",
        NumSuffix::F64 | NumSuffix::Dec => "f64",
    }
}

const fn rust_type_from_suffix(suffix: &NumSuffix) -> RustType {
    match suffix {
        NumSuffix::U8 => RustType::U8,
        NumSuffix::U16 => RustType::U16,
        NumSuffix::U32 => RustType::U32,
        NumSuffix::U64 => RustType::U64,
        NumSuffix::I8 => RustType::I8,
        NumSuffix::I16 => RustType::I16,
        NumSuffix::I32 => RustType::I32,
        NumSuffix::I64 => RustType::I64,
        NumSuffix::F32 => RustType::F32,
        NumSuffix::F64 | NumSuffix::Dec => RustType::F64,
    }
}

fn rust_ident(name: &str) -> String {
    let name = name.strip_suffix('!').unwrap_or(name);
    match name {
        "as" | "async" | "await" | "break" | "const" | "continue" | "crate" | "dyn" | "else"
        | "enum" | "extern" | "false" | "fn" | "for" | "if" | "impl" | "in" | "let" | "loop"
        | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "self" | "Self"
        | "static" | "struct" | "super" | "trait" | "true" | "type" | "unsafe" | "use"
        | "where" | "while" | "abstract" | "become" | "box" | "do" | "final" | "macro"
        | "override" | "priv" | "try" | "typeof" | "unsized" | "virtual" | "yield" => {
            format!("r#{name}")
        }
        other => other.to_string(),
    }
}

const EMBEDDED_ROC_HTML_RUNTIME: &str = r#"pub mod roc_html {
    use std::fmt::Write as _;

    const VOID_TAGS: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    const BOOLEAN_ATTRS: &[&str] = &[
        "disabled", "hidden", "checked", "selected", "readonly", "required", "multiple", "open",
        "autofocus", "novalidate", "controls", "playsinline", "default",
    ];

    pub fn escape_html(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for ch in input.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&#39;"),
                _ => out.push(ch),
            }
        }
        out
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Attr {
        Attr(String, String),
        Style(String, String),
        None,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum VNode {
        Text(String),
        Element {
            tag: String,
            key: String,
            attrs: Vec<Attr>,
            children: Vec<Self>,
        },
        Fragment(Vec<Self>),
    }

    pub fn none() -> VNode {
        VNode::Text(String::new())
    }

    pub fn text(s: String) -> VNode {
        VNode::Text(s)
    }

    pub fn fragment(children: Vec<VNode>) -> VNode {
        VNode::Fragment(children)
    }

    pub fn el(tag: String, attrs: Vec<Attr>, children: Vec<VNode>) -> VNode {
        VNode::Element {
            tag,
            key: String::new(),
            attrs,
            children,
        }
    }

    pub fn keyed(tag: String, key: String, attrs: Vec<Attr>, children: Vec<VNode>) -> VNode {
        VNode::Element {
            tag,
            key,
            attrs,
            children,
        }
    }

    pub fn attr(name: String, value: String) -> Attr {
        Attr::Attr(name, value)
    }

    pub fn data(name: String, value: String) -> Attr {
        Attr::Attr(format!("data-{name}"), value)
    }

    pub fn style(name: String, value: String) -> Attr {
        Attr::Style(name, value)
    }

    pub fn bool_attr(name: String, flag: bool) -> Attr {
        if flag {
            Attr::Attr(name, "true".to_string())
        } else {
            Attr::None
        }
    }

    pub fn aria_pressed(flag: bool) -> Attr {
        Attr::Attr(
            "aria-pressed".to_string(),
            if flag { "true" } else { "false" }.to_string(),
        )
    }

    impl VNode {
        pub fn to_html(&self) -> String {
            let mut out = String::new();
            self.write_html(&mut out);
            out
        }

        fn write_html(&self, out: &mut String) {
            match self {
                Self::Text(s) => out.push_str(&escape_html(s)),
                Self::Fragment(nodes) => {
                    for node in nodes {
                        node.write_html(out);
                    }
                }
                Self::Element {
                    tag,
                    key,
                    attrs,
                    children,
                } => {
                    let _ = write!(out, "<{tag}");
                    let mut classes: Vec<&str> = Vec::new();
                    let mut styles: Vec<(&str, &str)> = Vec::new();
                    let mut has_explicit_key = false;

                    for a in attrs {
                        match a {
                            Attr::None => {}
                            Attr::Style(name, value) => styles.push((name.as_str(), value.as_str())),
                            Attr::Attr(name, value) => {
                                if name == "class" {
                                    if !value.trim().is_empty() {
                                        classes.push(value.as_str());
                                    }
                                    continue;
                                }
                                if name == "data-key" {
                                    has_explicit_key = true;
                                }
                                if BOOLEAN_ATTRS.contains(&name.as_str()) {
                                    if value == "true" || value == name.as_str() || value.is_empty() {
                                        let _ = write!(out, " {name}");
                                    }
                                    continue;
                                }
                                let _ = write!(out, " {name}=\"{}\"", escape_html(value));
                            }
                        }
                    }

                    if !key.is_empty() && !has_explicit_key {
                        let _ = write!(out, " data-key=\"{}\"", escape_html(key));
                    }
                    if !classes.is_empty() {
                        let merged = classes.join(" ");
                        let _ = write!(out, " class=\"{}\"", escape_html(&merged));
                    }
                    if !styles.is_empty() {
                        out.push_str(" style=\"");
                        for (name, value) in styles {
                            let _ = write!(out, "{}:{};", escape_html(name), escape_html(value));
                        }
                        out.push('"');
                    }

                    out.push('>');
                    if VOID_TAGS.contains(&tag.as_str()) {
                        return;
                    }
                    for child in children {
                        child.write_html(out);
                    }
                    let _ = write!(out, "</{tag}>");
                }
            }
        }
    }
}
"#;

#[cfg(test)]
mod tests {
    use roc_forge_hir::{EmitTarget, HtmlEmitConfig, Int64Mode, ProjectConfig, lower_module};
    use roc_forge_syntax::parse_module;
    use roc_forge_types::typecheck_module;

    use super::emit_rust_module_with_options;
    use crate::{emit_module, options::CodegenOptions};

    fn compile_to_rust(module_name: &str, src: &str) -> String {
        let ast = parse_module(src).expect("parse roc");
        let hir = lower_module(module_name, &ast, &ProjectConfig::default()).expect("lower hir");
        let typed = typecheck_module(hir, Int64Mode::Number);
        let opts = CodegenOptions {
            target: EmitTarget::Rust,
            int64: Int64Mode::Number,
            runtime_import: "./roc-runtime.js".into(),
            web_component_runtime_import: "./roc-web-component.js".into(),
            html: HtmlEmitConfig::default(),
        };
        let art = emit_module(&typed, &opts, None);
        assert_eq!(art.primary_ext, "rs");
        assert!(art.dts_code.is_none());
        art.primary_code
    }

    #[test]
    fn emits_opaque_capability_structs_enums_and_expect_tests() {
        let src = r#"
SampleDomain :: {}.{
    Cap := { actor : Str }
    Role : [Owner, Guest]
    User : { actor : Str, role : Role }
    CapErr : [EmptyActor, Forbidden]

    parse_role : Str -> Try(Role, [UnknownRole(Str)])
    parse_role = |raw| match raw {
        "owner" => Ok(Owner)
        "guest" => Ok(Guest)
        other => Err(UnknownRole(other))
    }

    mint_cap : User -> Try(Cap, CapErr)
    mint_cap = |u|
        if u.actor.is_empty() {
            Err(EmptyActor)
        } else {
            match u.role {
                Owner => Ok(Cap.({ actor: u.actor }))
                Guest => Err(Forbidden)
            }
        }

    cap_actor : Cap -> Str
    cap_actor = |Cap.(c)| c.actor
}

expect {
    u = { actor: "alice", role: Owner }
    ok_cap = match SampleDomain.mint_cap(u) {
        Ok(c) => SampleDomain.cap_actor(c) == "alice"
        Err(_) => False
    }
    bad_role = match SampleDomain.parse_role("nope") {
        Err(UnknownRole("nope")) => True
        _ => False
    }
    ok_cap and bad_role
}
"#;
        let rs = compile_to_rust("SampleDomain", src);
        assert!(rs.contains("struct CapInner {"), "missing private CapInner:\n{rs}");
        assert!(rs.contains("pub struct Cap(CapInner);"), "missing opaque Cap:\n{rs}");
        assert!(rs.contains("pub enum Role {"), "missing Role enum:\n{rs}");
        assert!(rs.contains("pub enum ParseRoleError {"), "missing synthesized error enum:\n{rs}");
        assert!(rs.contains("pub fn mint_cap(u: User) -> Result<Cap, CapErr>"), "missing mint_cap:\n{rs}");
        assert!(rs.contains("#[test]\n    fn expect_1()"), "missing expect test:\n{rs}");
        assert!(rs.contains("if _s0 == \"nope\""), "missing string pattern guard:\n{rs}");
    }

    #[test]
    fn emits_nominal_tag_union_with_record_payload_and_record_update() {
        let src = r#"
Bus :: {}.{
    Cmd := [
        Send({ target : Str, count : U64 }),
        Ping,
    ]

    State : { label : Str, active : Bool }

    topic : Cmd -> Str
    topic = |Cmd.(inner)| match inner {
        Send(s) => s.target
        Ping => "ping"
    }

    activate : State -> State
    activate = |st| { ..st, active: True }
}

expect {
    cmd = Bus.Cmd.(Send({ target: "desk-a", count: 3 }))
    st = Bus.activate({ label: "x", active: False })
    Bus.topic(cmd) == "desk-a" and st.active
}
"#;
        let rs = compile_to_rust("Bus", src);
        assert!(rs.contains("pub struct CmdSend {"), "missing payload struct:\n{rs}");
        assert!(rs.contains("pub enum Cmd {"), "missing Cmd enum:\n{rs}");
        assert!(rs.contains("Cmd::Send(CmdSend {"), "missing CmdSend ctor:\n{rs}");
        assert!(rs.contains("State { active: true, ..st.clone() }"), "missing record update:\n{rs}");
    }

    #[test]
    fn emits_ssr_html_dsl_with_configurable_hypermedia_attrs_and_to_html() {
        let src = r#"
import web.Html
import web.Attr

CardViews :: {}.{
    Item : { id : Str, title : Str, count : U64 }

    render_card : Item -> Html.VNode({})
    render_card = |item|
        Html.keyed(
            "article",
            item.id,
            [
                Attr.class("card"),
                Attr.hm_get("/api/items/${item.id}"),
                Attr.hm_swap("morph"),
            ],
            [
                Html.h3([], [Html.text(item.title)]),
                Html.span([], [Html.text("${item.count.to_str()} items")]),
            ],
        )
}

expect {
    html = Html.to_html(CardViews.render_card({ id: "p1", title: "A & B", count: 3 }))
    html.contains("data-key=\"p1\"")
        and html.contains("data-hx-swap=\"morph\"")
        and html.contains("A &amp; B")
}
"#;
        let rs = compile_to_rust("CardViews", src);
        assert!(rs.contains("pub mod roc_html"), "missing embedded roc_html:\n{rs}");
        assert!(rs.contains("pub fn render_card(item: Item) -> roc_html::VNode"), "missing sig:\n{rs}");
        assert!(rs.contains("roc_html::keyed"), "missing keyed el:\n{rs}");
        assert!(rs.contains("\"data-hx-get\""), "missing default hm_get:\n{rs}");
        assert!(rs.contains("\"data-hx-swap\""), "missing default hm_swap:\n{rs}");
        assert!(rs.contains("data-key="), "missing default key attr:\n{rs}");
        assert!(rs.contains(".to_html()"), "missing to_html:\n{rs}");

        // Custom `[emit.html]` prefix (e.g. portico `data-pt-` / `data-pt-key`)
        let ast = roc_forge_syntax::parse_module(src).expect("parse");
        let hir = roc_forge_hir::lower_module("CardViews", &ast, &roc_forge_hir::ProjectConfig::default())
            .expect("lower");
        let custom_html = HtmlEmitConfig {
            hypermedia_prefix: "data-pt-".into(),
            key_attr: "data-pt-key".into(),
        };
        let rs_custom = emit_rust_module_with_options(&hir, Some(src), &custom_html);
        assert!(rs_custom.contains("\"data-pt-get\""), "missing custom hm_get:\n{rs_custom}");
        assert!(rs_custom.contains("\"data-pt-swap\""), "missing custom hm_swap:\n{rs_custom}");
        assert!(rs_custom.contains("data-pt-key="), "missing custom key attr:\n{rs_custom}");
    }

    #[test]
    fn emits_list_fold_and_auto_clones_nested_closure_captures() {
        let src = r#"
FoldDemo :: {}.{
    sum_with_prefix : List(Str), Str -> Str
    sum_with_prefix = |items, sep| {
        tag_all = |prefix|
            items
            |> List.map(|it| "${prefix}:${it}")
        tagged = tag_all("k")
        tagged
        |> List.fold("", |acc, x| if acc.is_empty() { x } else { "${acc}${sep}${x}" })
    }
}

expect {
    FoldDemo.sum_with_prefix(["a", "b"], ",") == "k:a,k:b"
}
"#;
        let rs = compile_to_rust("FoldDemo", src);
        assert!(rs.contains(".into_iter().fold("), "missing List.fold lowering:\n{rs}");
        assert!(rs.contains("items.clone()"), "missing auto-clone on outer closure capture:\n{rs}");
        assert!(rs.contains("format!(\"{}:{}\", prefix, it)"), "format! should borrow without cloning:\n{rs}");
        assert!(!rs.contains("list_fold("), "should not emit undefined list_fold:\n{rs}");
    }

    #[test]
    fn emits_effectful_cli_app_with_rust_externs_pipes_and_exit_main() {
        let cfg = ProjectConfig::parse_toml(
            r#"
[emit]
format = "rs"

[rust.extern.Fs]
path = "roc_ops_std::fs"

[rust.extern.Par]
path = "roc_ops_std::par"

[rust.extern.Proc]
path = "roc_ops_std::proc"

[rust.extern.Term]
path = "roc_ops_std::term"
"#,
        )
        .expect("parse rust extern config");

        let src = r#"
app [main!] { ops: platform "roc-ops-std" }

import ops.Fs
import ops.Par
import ops.Proc
import ops.Term

check_one! : Str, Str => Try(U64, Str)
check_one! = |root, file| {
    raw = Fs.read_utf8!("${root}/${file}")?
    Ok(raw.to_utf8().len())
}

expect 1.U64 + 2 == 3

main! : List(Str) => Try({}, [Exit(I32)])
main! = |argv| {
    root = "/tmp"
    _ = Proc.cmd("echo", argv) -> Proc.with_inherit_io()
    _ = match Par.try_map!(["a", "b"], |f| check_one!(root, f)) {
        Ok(lens) => Term.println!("checked ${lens.len().to_str()} files")
        Err(msg) => {
            Term.fail!(msg)
            return Err(Exit(1))
        }
    }
    Ok({})
}
"#;
        let ast = parse_module(src).expect("parse effectful app");
        let hir = lower_module("CliSpike", &ast, &cfg).expect("lower hir");
        let typed = typecheck_module(hir, Int64Mode::Number);
        let opts = CodegenOptions {
            target: EmitTarget::Rust,
            ..CodegenOptions::default()
        };
        let art = emit_module(&typed, &opts, None);
        let rs = art.primary_code;
        assert!(rs.contains("#![forbid(unsafe_code)]"), "missing forbid unsafe:\n{rs}");
        assert!(rs.contains("use roc_ops_std::fs as Fs;"), "missing Fs use:\n{rs}");
        assert!(rs.contains("use roc_ops_std::par as Par;"), "missing Par use:\n{rs}");
        assert!(rs.contains("pub fn roc_main(argv: Vec<String>) -> Result<(), MainError>"), "missing roc_main:\n{rs}");
        assert!(rs.contains("fn main() -> std::process::ExitCode"), "missing Rust main:\n{rs}");
        assert!(rs.contains("Proc::with_inherit_io(Proc::cmd("), "missing -> pipe desugaring:\n{rs}");
        assert!(rs.contains("Par::try_map("), "missing Par::try_map:\n{rs}");
        assert!(rs.contains("Err(MainError::Exit(1))"), "missing MainError::Exit:\n{rs}");
    }

    #[test]
    fn emits_list_slice_patterns_inplace_pushes_and_local_module_imports() {
        let src = r#"
app [main!] { ops: platform "roc-ops-std" }

import DockerfileParser exposing [has_healthcheck]

dispatch_cli : List(Str) -> Str
dispatch_cli = |argv| match argv {
    [] => "empty"
    ["-h" | "--help"] => "help"
    ["build", target] => "build:${target}"
    [cmd, .. as rest] => "${cmd}:${rest.len().to_str()}"
}

collect_nums : List(U64) -> List(U64)
collect_nums = |xs| {
    var $out = []
    var $i = 0.U64
    for x in xs {
        $out = $out.append(x)
        $i = $i + 1
    }
    $out
}

main! : List(Str) => Try({}, [Exit(I32)])
main! = |argv| {
    _ = dispatch_cli(argv)
    _ = DockerfileParser.has_healthcheck("HEALTHCHECK CMD true")
    _ = collect_nums([1, 2, 3])
    Ok({})
}
"#;
        let rs = compile_to_rust("MultiModCli", src);
        assert!(rs.contains("mod dockerfile_parser;"), "missing local mod decl:\n{rs}");
        assert!(rs.contains("use dockerfile_parser as DockerfileParser;"), "missing alias:\n{rs}");
        assert!(rs.contains("use dockerfile_parser::{has_healthcheck};"), "missing exposing:\n{rs}");
        assert!(rs.contains("match argv.as_slice()"), "missing slice match:\n{rs}");
        assert!(rs.contains("[cmd, rest @ ..]"), "missing rest slice pattern:\n{rs}");
        assert!(rs.contains("let rest = rest.to_vec();"), "missing rest.to_vec():\n{rs}");
        assert!(rs.contains("== \"-h\" ||"), "missing Or-string guard:\n{rs}");
        assert!(rs.contains("out.push(x);"), "missing O(1) in-place Vec::push:\n{rs}");
        assert!(rs.contains("i += 1;"), "missing in-place +=:\n{rs}");
    }

    #[test]
    fn emits_dict_set_inplace_ops_and_roc_line_markers() {
        let src = r#"
count_words : List(Str) -> Dict(Str, U64)
count_words = |words| {
    var $counts = Dict.empty({})
    var $seen = Set.empty({})
    for w in words {
        prev = match Dict.get($counts, w) {
            Ok(n) => n
            Err(_) => 0.U64
        }
        $counts = Dict.insert($counts, w, prev + 1)
        $seen = Set.insert($seen, w)
    }
    $counts
}

expect {
    m = count_words(["a", "b", "a"])
    Dict.get(m, "a") == Ok(2.U64) and Dict.contains(m, "b")
}
"#;
        let ast = parse_module(src).expect("parse dict/set");
        let hir = lower_module("WordCount", &ast, &ProjectConfig::default()).expect("lower");
        let rs = super::emit_rust_module_with_source(&hir, Some(src));
        assert!(rs.contains("std::collections::BTreeMap<String, u64>"), "missing BTreeMap sig:\n{rs}");
        assert!(rs.contains("std::collections::BTreeMap::new()"), "missing Dict.empty:\n{rs}");
        assert!(rs.contains("std::collections::BTreeSet::new()"), "missing Set.empty:\n{rs}");
        assert!(rs.contains("counts.insert("), "missing in-place Dict::insert:\n{rs}");
        assert!(rs.contains("seen.insert("), "missing in-place Set::insert:\n{rs}");
        assert!(rs.contains("// roc:L"), "missing roc:L source line markers:\n{rs}");
    }

    #[test]
    fn emits_generics_nominal_methods_and_empty_tag_namespaces() {
        let src = r#"
DomainNs :: [].{
    Email := Str.{
        parse : Str -> Try(Email, [InvalidEmail])
        parse = |raw| if raw.contains("@") { Ok(Email(raw)) } else { Err(InvalidEmail) }

        as_str : Email -> Str
        as_str = |Email(s)| s
    }

    first_or : List(a), a -> a
    first_or = |xs, fallback| match xs.get(0) {
        Ok(v) => v
        Err(_) => fallback
    }

    put_entry : Dict(k, v), k, v -> Dict(k, v)
    put_entry = |m, key, val| Dict.insert(m, key, val)

    use_email : Str -> Str
    use_email = |raw| match Email.parse(raw) {
        Ok(e) => e.as_str()
        Err(_) => ""
    }
}
"#;
        let rs = compile_to_rust("DomainNs", src);
        assert!(rs.contains("pub struct Email(String);"), "missing private opaque newtype:\n{rs}");
        assert!(rs.contains("impl Email {"), "missing impl Email block:\n{rs}");
        assert!(
            rs.contains("pub fn first_or<A: Clone + PartialEq>(xs: Vec<A>, fallback: A) -> A"),
            "missing generic fn:\n{rs}"
        );
        assert!(
            rs.contains("pub fn put_entry<K: Clone + PartialEq + Ord, V: Clone + PartialEq>"),
            "missing Ord bound for Dict key generic:\n{rs}"
        );
        assert!(rs.contains("Email::parse(raw"), "missing Email::parse call:\n{rs}");
        assert!(rs.contains("Email::as_str(e"), "missing method dispatch Email::as_str:\n{rs}");
    }

    #[test]
    fn emits_generic_structs_enums_and_applied_types() {
        let src = r"
Maybe(a) : [Some(a), None]

Boxed(a) := { value : a }.{
    unwrap_or : Boxed(a), a -> a
    unwrap_or = |Boxed({ value }), _| value
}

unwrap_maybe : Maybe(Str), Str -> Str
unwrap_maybe = |m, fallback| match m {
    Some(v) => v
    None => fallback
}
";
        let rs = compile_to_rust("GenericAdt", src);
        assert!(rs.contains("pub enum Maybe<A> {"), "missing generic enum:\n{rs}");
        assert!(rs.contains("pub struct Boxed<A>(BoxedInner<A>);"), "missing generic opaque struct:\n{rs}");
        assert!(rs.contains("impl<A: Clone + PartialEq> Boxed<A> {"), "missing generic impl:\n{rs}");
        assert!(rs.contains("pub fn unwrap_maybe(m: Maybe<String>, fallback: String) -> String"), "missing applied type:\n{rs}");
        assert!(rs.contains("Maybe::Some(v)"), "missing variant resolution on Applied:\n{rs}");
    }

    #[test]
    fn infers_zero_copy_str_and_slice_borrows_in_app_helpers() {
        let src = r#"
app [main!] { pf: platform "cli" }

is_yaml : Str -> Bool
is_yaml = |p| p.ends_with(".yaml") or p == "kustomization"

count_matches : List(Str), Str -> U64
count_matches = |items, needle| {
    var $n = 0.U64
    for item in items {
        if item.contains(needle) {
            $n = $n + 1
        }
    }
    $n
}

expect is_yaml("deploy.yaml")
expect count_matches(["a.yaml", "b.txt", "c.yaml"], ".yaml") == 2

main! : List(Str) => Try({}, [Exit(I32)])
main! = |argv| {
    _ = count_matches(argv, "ok")
    Ok({})
}
"#;
        let rs = compile_to_rust("BorrowApp", src);
        assert!(
            rs.contains("pub fn is_yaml(p: &str) -> bool"),
            "expected &str borrow inference on is_yaml:\n{rs}"
        );
        assert!(
            rs.contains("(p == \"kustomization\")"),
            "expected zero-allocation literal str comparison:\n{rs}"
        );
        assert!(
            rs.contains("pub fn count_matches(items: &[String], needle: &str) -> u64"),
            "expected &[String] and &str borrow inference on count_matches:\n{rs}"
        );
        assert!(
            rs.contains("is_yaml(\"deploy.yaml\")"),
            "expected zero-allocation &str literal call site:\n{rs}"
        );
        assert!(
            rs.contains("count_matches(argv.as_slice(), \"ok\")"),
            "expected .as_slice() call site without cloning Vec:\n{rs}"
        );
    }
}
