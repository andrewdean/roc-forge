use std::collections::BTreeMap;

use roc_forge_hir::{HirBinding, HirModule, HirTypeModule, Int64Mode, ResolvedImport};
use roc_forge_syntax::ast::{BinaryOp, Expr, ListRest, Pattern, Stmt, TypeExpr, UnaryOp};
use roc_forge_syntax::span::Spanned;

use crate::ty::{MethodDomain, NominalInfo, PrimTy, Ty};

/// Exported type & binding interface of a type-checked Roc module, used for cross-module
/// type checking (aliases, opaque/nominal types with defining module origin, and function signatures).
#[derive(Debug, Clone, Default)]
pub struct ModuleInterface {
    pub module_name: String,
    pub aliases: BTreeMap<String, Ty>,
    pub alias_params: BTreeMap<String, Vec<String>>,
    pub nominals: BTreeMap<String, NominalInfo>,
    pub bindings: BTreeMap<String, Ty>,
}

/// Type-checked module carrying resolved type environment & binding signatures.
#[derive(Debug, Clone)]
pub struct TypedModule {
    pub hir: HirModule,
    pub int64_mode: Int64Mode,
    pub env: TypeEnv,
}

impl TypedModule {
    /// Export this module's types and binding signatures so downstream modules can type-check
    /// against its opaque/nominal types, type aliases, and function signatures.
    #[must_use]
    pub fn export_interface(&self) -> ModuleInterface {
        ModuleInterface {
            module_name: self.hir.module_name.clone(),
            aliases: self.env.aliases.clone(),
            alias_params: self.env.alias_params.clone(),
            nominals: self.env.nominals.clone(),
            bindings: self.env.bindings.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TypeEnv {
    pub aliases: BTreeMap<String, Ty>,
    pub alias_params: BTreeMap<String, Vec<String>>,
    pub nominals: BTreeMap<String, NominalInfo>,
    pub bindings: BTreeMap<String, Ty>,
}

impl TypeEnv {
    /// Look up a nominal/opaque type descriptor by optional module qualifier and name.
    #[must_use]
    pub fn lookup_nominal(&self, qualifier: &[String], name: &str) -> Option<&NominalInfo> {
        if !qualifier.is_empty() {
            let full = format!("{}.{name}", qualifier.join("."));
            if let Some(info) = self.nominals.get(&full) {
                return Some(info);
            }
            // Handle `Service.Service` when module `Service` exports primary type `Service`.
            if qualifier.len() == 1
                && qualifier[0] == name
                && let Some(info) = self.nominals.get(name)
            {
                return Some(info);
            }
        }
        self.nominals.get(name)
    }

    /// Canonical identity key (`defining_module::name`) for a nominal type reference.
    #[must_use]
    pub fn canonical_nominal_key(&self, qualifier: &[String], name: &str) -> String {
        if let Some(info) = self.lookup_nominal(qualifier, name) {
            format!("{}::{}", info.defining_module, info.name)
        } else if qualifier.is_empty() {
            name.to_owned()
        } else {
            format!("{}.{name}", qualifier.join("."))
        }
    }

    /// Resolve `TypeAlias` entries ONLY (never unwrapping `Nominal`/`Opaque` types),
    /// instantiating parameterized aliases when `args` are supplied.
    #[must_use]
    pub fn resolve_alias_only(&self, ty: &Ty) -> Ty {
        self.resolve_alias_only_depth(ty, 0)
    }

    fn resolve_alias_only_depth(&self, ty: &Ty, depth: usize) -> Ty {
        if depth > 16 {
            return ty.clone();
        }
        match ty {
            Ty::Named {
                qualifier,
                name,
                args,
            } => {
                let full = if qualifier.is_empty() {
                    name.clone()
                } else {
                    format!("{}.{name}", qualifier.join("."))
                };
                if let Some(target) = self.aliases.get(&full).or_else(|| self.aliases.get(name)) {
                    let params = self
                        .alias_params
                        .get(&full)
                        .or_else(|| self.alias_params.get(name));
                    let instantiated = if let Some(ps) = params
                        && !ps.is_empty()
                        && !args.is_empty()
                    {
                        let subst: BTreeMap<String, Ty> = ps
                            .iter()
                            .zip(args.iter())
                            .map(|(p, a)| (p.clone(), self.resolve_alias_only_depth(a, depth + 1)))
                            .collect();
                        target.substitute(&subst)
                    } else {
                        target.clone()
                    };
                    return self.resolve_alias_only_depth(&instantiated, depth + 1);
                }
                Ty::Named {
                    qualifier: qualifier.clone(),
                    name: name.clone(),
                    args: args
                        .iter()
                        .map(|a| self.resolve_alias_only_depth(a, depth + 1))
                        .collect(),
                }
            }
            _ => ty.clone(),
        }
    }

    /// Bind polymorphic/phantom type variables in `pattern` by matching against `actual`.
    pub fn unify_type_vars(&self, pattern: &Ty, actual: &Ty, subst: &mut BTreeMap<String, Ty>) {
        let pat = self.resolve_alias_only(pattern);
        let act = self.resolve_alias_only(actual);
        if act == Ty::Unknown {
            return;
        }
        match (&pat, &act) {
            (Ty::TypeVar(v), _) => {
                subst.entry(v.clone()).or_insert(act);
            }
            (Ty::List(p_el), Ty::List(a_el)) => self.unify_type_vars(p_el, a_el, subst),
            (Ty::Tuple(ps), Ty::Tuple(as_)) => {
                for (p, a) in ps.iter().zip(as_.iter()) {
                    self.unify_type_vars(p, a, subst);
                }
            }
            (
                Ty::Try {
                    ok: p_ok,
                    err: p_err,
                },
                Ty::Try {
                    ok: a_ok,
                    err: a_err,
                },
            ) => {
                self.unify_type_vars(p_ok, a_ok, subst);
                self.unify_type_vars(p_err, a_err, subst);
            }
            (
                Ty::Named {
                    qualifier: pq,
                    name: pn,
                    args: pa,
                },
                Ty::Named {
                    qualifier: aq,
                    name: an,
                    args: aa,
                },
            ) if self.canonical_nominal_key(pq, pn) == self.canonical_nominal_key(aq, an) => {
                for (p, a) in pa.iter().zip(aa.iter()) {
                    self.unify_type_vars(p, a, subst);
                }
            }
            (Ty::Record(p_fields), Ty::Record(a_fields)) => {
                for (pk, pv) in p_fields {
                    if let Some((_, av)) = a_fields.iter().find(|(ak, _)| ak == pk) {
                        self.unify_type_vars(pv, av, subst);
                    }
                }
            }
            (
                Ty::Fn {
                    params: pp,
                    ret: pr,
                },
                Ty::Fn {
                    params: ap,
                    ret: ar,
                },
            ) => {
                for (p, a) in pp.iter().zip(ap.iter()) {
                    self.unify_type_vars(p, a, subst);
                }
                self.unify_type_vars(pr, ar, subst);
            }
            _ => {}
        }
    }

    /// Look up an associated method signature for a nominal receiver type.
    #[must_use]
    pub fn lookup_method_sig(&self, recv_ty: &Ty, method: &str) -> Option<Ty> {
        let resolved = self.resolve_alias_only(recv_ty);
        if let Ty::Named {
            qualifier, name, ..
        } = &resolved
        {
            if !qualifier.is_empty() {
                let qualified_key = format!("{}.{name}.{method}", qualifier.join("."));
                if let Some(sig) = self.bindings.get(&qualified_key) {
                    return Some(sig.clone());
                }
                let mod_key = format!("{}.{method}", qualifier.join("."));
                if let Some(sig) = self.bindings.get(&mod_key) {
                    return Some(sig.clone());
                }
            }
            let short_key = format!("{name}.{method}");
            if let Some(sig) = self.bindings.get(&short_key) {
                return Some(sig.clone());
            }
            if let Some(info) = self.lookup_nominal(qualifier, name) {
                let def_key = format!("{}.{method}", info.defining_module);
                if let Some(sig) = self.bindings.get(&def_key) {
                    return Some(sig.clone());
                }
            }
        }
        None
    }

    pub fn resolve_alias<'a>(&'a self, ty: &'a Ty) -> &'a Ty {
        match ty {
            Ty::Named {
                qualifier, name, ..
            } => {
                let full = if qualifier.is_empty() {
                    name.clone()
                } else {
                    format!("{}.{name}", qualifier.join("."))
                };
                if let Some(target) = self.aliases.get(&full).or_else(|| self.aliases.get(name)) {
                    return self.resolve_alias(target);
                }
                if let Some(nom) = self.nominals.get(&full).or_else(|| self.nominals.get(name)) {
                    return self.resolve_alias(&nom.backing);
                }
                ty
            }
            _ => ty,
        }
    }

    pub fn infer_expr(&self, expr: &Spanned<Expr>, locals: &BTreeMap<String, Ty>) -> Ty {
        match &expr.node {
            Expr::Int { suffix, .. } => {
                let prim = suffix.as_ref().map_or(PrimTy::U64, PrimTy::from_suffix);
                Ty::Prim(prim)
            }
            Expr::Float { suffix, .. } => {
                let prim = suffix.as_ref().map_or(PrimTy::F64, PrimTy::from_suffix);
                Ty::Prim(prim)
            }
            Expr::Bool(_) => Ty::Bool,
            Expr::String(_) => Ty::Str,
            Expr::Ident(name) | Expr::VarIdent(name) => locals
                .get(name)
                .or_else(|| self.bindings.get(name))
                .cloned()
                .unwrap_or(Ty::Unknown),
            Expr::Tag(name) => Ty::TagUnion(vec![(name.clone(), Vec::new())]),
            Expr::Qualified { path, member } => {
                let key = format!("{}.{member}", path.join("."));
                if let Some(ty) = self.bindings.get(&key) {
                    return ty.clone();
                }
                if path.len() > 1
                    && let Some(last) = path.last()
                {
                    let short = format!("{last}.{member}");
                    if let Some(ty) = self.bindings.get(&short) {
                        return ty.clone();
                    }
                }
                Ty::Unknown
            }
            Expr::NominalWrap { path, .. } => Ty::Named {
                qualifier: path[..path.len().saturating_sub(1)].to_vec(),
                name: path.last().cloned().unwrap_or_default(),
                args: Vec::new(),
            },
            Expr::List(items) => {
                let elem = items
                    .first()
                    .map_or(Ty::Unknown, |first| self.infer_expr(first, locals));
                Ty::List(Box::new(elem))
            }
            Expr::Tuple(elems) => Ty::Tuple(
                elems.iter().map(|e| self.infer_expr(e, locals)).collect(),
            ),
            Expr::Record { spread: None, fields } if fields.is_empty() => Ty::Unit,
            Expr::Record { spread, fields } => {
                if let Some(base) = spread {
                    let base_ty = self.infer_expr(base, locals);
                    match self.resolve_alias(&base_ty) {
                        Ty::Record(base_fields) => {
                            let mut merged: BTreeMap<String, Ty> = base_fields
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect();
                            for f in fields {
                                merged.insert(f.name.clone(), self.infer_expr(&f.value, locals));
                            }
                            Ty::Record(merged.into_iter().collect())
                        }
                        _ => Ty::Unknown,
                    }
                } else {
                    Ty::Record(
                        fields
                            .iter()
                            .map(|f| (f.name.clone(), self.infer_expr(&f.value, locals)))
                            .collect(),
                    )
                }
            }
            Expr::Unary { op, expr } => match op {
                UnaryOp::Not => Ty::Bool,
                UnaryOp::Neg => self.infer_expr(expr, locals),
            },
            Expr::Binary { op, lhs, rhs } => match op {
                BinaryOp::Or
                | BinaryOp::And
                | BinaryOp::Eq
                | BinaryOp::Neq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq => Ty::Bool,
                BinaryOp::Add
                | BinaryOp::Sub
                | BinaryOp::Mul
                | BinaryOp::Div
                | BinaryOp::IntDiv
                | BinaryOp::Rem => {
                    let lt = self.infer_expr(lhs, locals);
                    if lt == Ty::Unknown {
                        self.infer_expr(rhs, locals)
                    } else {
                        lt
                    }
                }
            },
            Expr::Try(inner) => match self.infer_expr(inner, locals) {
                Ty::Try { ok, .. } => *ok,
                _ => Ty::Unknown,
            },
            Expr::FieldAccess { target, field } => {
                let target_ty = self.infer_expr(target, locals);
                match self.resolve_alias(&target_ty) {
                    Ty::Record(fields) => fields
                        .iter()
                        .find(|(k, _)| k == field)
                        .map_or(Ty::Unknown, |(_, t)| t.clone()),
                    _ => Ty::Unknown,
                }
            }
            Expr::TupleIndex { target, index } => {
                let target_ty = self.infer_expr(target, locals);
                match self.resolve_alias(&target_ty) {
                    Ty::Tuple(elems) => elems.get(*index).cloned().unwrap_or(Ty::Unknown),
                    _ => Ty::Unknown,
                }
            }
            Expr::Call { callee, args } => {
                if let Expr::Tag(tag) = &callee.node {
                    if tag == "Ok" {
                        let ok = args
                            .first()
                            .map_or(Ty::Unit, |a| self.infer_expr(a, locals));
                        return Ty::Try {
                            ok: Box::new(ok),
                            err: Box::new(Ty::Unknown),
                        };
                    }
                    if tag == "Err" {
                        let err = args
                            .first()
                            .map_or(Ty::Unit, |a| self.infer_expr(a, locals));
                        return Ty::Try {
                            ok: Box::new(Ty::Unknown),
                            err: Box::new(err),
                        };
                    }
                    let payload: Vec<Ty> = args.iter().map(|a| self.infer_expr(a, locals)).collect();
                    return Ty::TagUnion(vec![(tag.clone(), payload)]);
                }
                let callee_ty = self.resolve_alias_only(&self.infer_expr(callee, locals));
                match callee_ty {
                    Ty::Fn { params, ret } => {
                        let mut subst = BTreeMap::new();
                        for (p, a) in params.iter().zip(args.iter()) {
                            let arg_ty = self.infer_expr(a, locals);
                            self.unify_type_vars(p, &arg_ty, &mut subst);
                        }
                        ret.substitute(&subst)
                    }
                    _ => Ty::Unknown,
                }
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => {
                let recv_ty = self.infer_expr(receiver, locals);
                if let Some(Ty::Fn { params, ret }) = self.lookup_method_sig(&recv_ty, method) {
                    let mut subst = BTreeMap::new();
                    if let Some(first_param) = params.first() {
                        self.unify_type_vars(first_param, &recv_ty, &mut subst);
                    }
                    for (p, a) in params.iter().skip(1).zip(args.iter()) {
                        let arg_ty = self.infer_expr(a, locals);
                        self.unify_type_vars(p, &arg_ty, &mut subst);
                    }
                    return ret.substitute(&subst);
                }
                let domain = self.resolve_alias(&recv_ty).method_domain();
                infer_method_return(domain, &recv_ty, method)
            }
            Expr::If { then_branch, .. } => self.infer_expr(then_branch, locals),
            Expr::Match { arms, .. } => arms
                .first()
                .map_or(Ty::Unknown, |arm| self.infer_expr(&arm.body, locals)),
            Expr::Block(block) => {
                let mut scoped = locals.clone();
                for stmt in &block.stmts {
                    match &stmt.node {
                        Stmt::Let { pattern, value } => {
                            let val_ty = self.infer_expr(value, &scoped);
                            bind_pattern_types(pattern, &val_ty, &mut scoped);
                        }
                        Stmt::VarDecl { name, value } => {
                            let val_ty = self.infer_expr(value, &scoped);
                            scoped.insert(name.clone(), val_ty);
                        }
                        _ => {}
                    }
                }
                block
                    .tail
                    .as_ref()
                    .map_or(Ty::Unit, |tail| self.infer_expr(tail, &scoped))
            }
            Expr::Lambda { params, body } => Ty::Fn {
                params: vec![Ty::Unknown; params.len()],
                ret: Box::new(self.infer_expr(body, locals)),
            },
            Expr::Return(_) | Expr::Break => Ty::Unknown,
        }
    }
}

fn infer_method_return(domain: MethodDomain, recv_ty: &Ty, method: &str) -> Ty {
    match (domain, method) {
        (
            MethodDomain::Str,
            "trim" | "drop_prefix" | "drop_suffix" | "replace_each" | "concat" | "to_lowercase"
            | "to_uppercase",
        )
        | (_, "to_str") => Ty::Str,
        (MethodDomain::Str, "starts_with" | "ends_with" | "contains")
        | (MethodDomain::List, "any" | "all" | "contains")
        | (_, "is_empty") => Ty::Bool,
        (MethodDomain::Str, "split_on") => Ty::List(Box::new(Ty::Str)),
        (MethodDomain::Str, "to_utf8") => Ty::List(Box::new(Ty::Prim(PrimTy::U8))),
        (MethodDomain::Str, "count_utf8_bytes")
        | (MethodDomain::Num, "to_u64")
        | (_, "len") => Ty::Prim(PrimTy::U64),
        (MethodDomain::List, "get" | "first" | "last" | "find_first") => {
            let elem = match recv_ty {
                Ty::List(e) => (**e).clone(),
                _ => Ty::Unknown,
            };
            Ty::Try {
                ok: Box::new(elem),
                err: Box::new(Ty::Unknown),
            }
        }
        (
            MethodDomain::List,
            "append" | "prepend" | "concat" | "keep_if" | "drop_if" | "reverse" | "sublist"
            | "take_first" | "drop_first" | "sort_with",
        )
        | (
            MethodDomain::Num,
            "shl_wrap" | "shr_zf_wrap" | "bitwise_or" | "bitwise_and" | "bitwise_xor",
        ) => recv_ty.clone(),
        (MethodDomain::List, "map" | "map_with_index") => Ty::List(Box::new(Ty::Unknown)),
        (MethodDomain::Bytes, "subarray" | "slice") => Ty::Bytes,
        (MethodDomain::Bytes, "get") => Ty::Try {
            ok: Box::new(Ty::Prim(PrimTy::U8)),
            err: Box::new(Ty::Unknown),
        },
        (MethodDomain::Bytes, "read_u32_le") => Ty::Try {
            ok: Box::new(Ty::Prim(PrimTy::U32)),
            err: Box::new(Ty::Unknown),
        },
        (MethodDomain::Num, "to_u8_wrap") => Ty::Prim(PrimTy::U8),
        (MethodDomain::Num, "to_u32_wrap") => Ty::Prim(PrimTy::U32),
        (MethodDomain::Num, "to_f64" | "sqrt") => Ty::Prim(PrimTy::F64),
        _ => Ty::Unknown,
    }
}

pub fn bind_pattern_types(pattern: &Spanned<Pattern>, ty: &Ty, locals: &mut BTreeMap<String, Ty>) {
    bind_pattern_types_in_env(pattern, ty, None, locals);
}

pub fn bind_pattern_types_in_env(
    pattern: &Spanned<Pattern>,
    ty: &Ty,
    env: Option<&TypeEnv>,
    locals: &mut BTreeMap<String, Ty>,
) {
    let resolved_owned;
    let resolved_ty = if let Some(e) = env {
        resolved_owned = e.resolve_alias_only(ty);
        &resolved_owned
    } else {
        ty
    };
    match &pattern.node {
        Pattern::Ident(name) => {
            locals.insert(name.clone(), resolved_ty.clone());
        }
        Pattern::Tuple(pats) => {
            if let Ty::Tuple(elem_tys) = resolved_ty {
                for (p, t) in pats.iter().zip(elem_tys.iter()) {
                    bind_pattern_types_in_env(p, t, env, locals);
                }
            }
        }
        Pattern::Record(fields) => {
            let rec_ty = env.map_or(resolved_ty, |e| e.resolve_alias(resolved_ty));
            if let Ty::Record(ty_fields) = rec_ty {
                for f in fields {
                    let ft = ty_fields
                        .iter()
                        .find(|(k, _)| k == &f.name)
                        .map_or(Ty::Unknown, |(_, t)| t.clone());
                    if let Some(sub) = &f.pattern {
                        bind_pattern_types_in_env(sub, &ft, env, locals);
                    } else {
                        locals.insert(f.name.clone(), ft);
                    }
                }
            }
        }
        Pattern::NominalUnwrap { path, inner } => {
            let unwrapped = if let Some(e) = env {
                let name = path.last().map_or("", String::as_str);
                let qual = &path[..path.len().saturating_sub(1)];
                if let Some(info) = e.lookup_nominal(qual, name) {
                    info.backing.clone()
                } else {
                    e.resolve_alias(resolved_ty).clone()
                }
            } else {
                resolved_ty.clone()
            };
            bind_pattern_types_in_env(inner, &unwrapped, env, locals);
        }
        Pattern::List {
            before,
            rest,
            after,
        } => {
            let elem_ty = match resolved_ty {
                Ty::List(e) => e.as_ref(),
                _ => &Ty::Unknown,
            };
            for p in before {
                bind_pattern_types_in_env(p, elem_ty, env, locals);
            }
            if let Some(ListRest::Named(name)) = rest {
                locals.insert(name.clone(), Ty::List(Box::new(elem_ty.clone())));
            }
            for p in after {
                bind_pattern_types_in_env(p, elem_ty, env, locals);
            }
        }
        Pattern::As { pattern, name } => {
            locals.insert(name.clone(), resolved_ty.clone());
            bind_pattern_types_in_env(pattern, resolved_ty, env, locals);
        }
        _ => {}
    }
}

/// Type-reconstruct an HIR module into a `TypedModule`.
pub fn typecheck_module(hir: HirModule, int64_mode: Int64Mode) -> TypedModule {
    typecheck_module_with_imports(hir, int64_mode, &BTreeMap::new())
}

/// Type-reconstruct an HIR module using exported [`ModuleInterface`]s from its imported modules.
/// Keys in `imported` are matched by import alias, full import path (`package.Module` or `Module`),
/// or module name.
pub fn typecheck_module_with_imports(
    hir: HirModule,
    int64_mode: Int64Mode,
    imported: &BTreeMap<String, ModuleInterface>,
) -> TypedModule {
    let mut env = TypeEnv::default();

    // 1. Seed imported module types, nominals (preserving defining_module), and signatures.
    for imp in &hir.imports {
        if let ResolvedImport::RocModule {
            alias,
            import_path,
            package,
            exposing,
        } = imp
        {
            let qualified_pkg = package
                .as_ref()
                .map(|p| format!("{p}.{import_path}"));
            let iface = imported
                .get(alias)
                .or_else(|| qualified_pkg.as_ref().and_then(|k| imported.get(k)))
                .or_else(|| imported.get(import_path));
            if let Some(iface) = iface {
                import_interface_into_env(alias, exposing, iface, &mut env);
            }
        }
    }

    // 2. Collect local type aliases, nominal/opaque type modules, and bindings.
    for alias in &hir.type_aliases {
        env.aliases
            .insert(alias.name.clone(), Ty::from_ast(&alias.ty.node));
        if !alias.type_params.is_empty() {
            env.alias_params
                .insert(alias.name.clone(), alias.type_params.clone());
        }
    }

    let defining_module = hir.module_name.clone();
    for tm in &hir.type_modules {
        collect_type_module(tm, None, &defining_module, &mut env);
    }

    // Pass 1: register annotated bindings first so unannotated bindings can infer through them.
    for binding in &hir.bindings {
        if let Some(ann) = &binding.annotation {
            env.bindings
                .insert(binding.name.clone(), Ty::from_ast(&ann.node));
        }
    }
    for binding in &hir.bindings {
        if binding.annotation.is_none() {
            collect_binding(binding, None, &mut env);
        }
    }

    TypedModule {
        hir,
        int64_mode,
        env,
    }
}

fn qualify_imported_ty(ty: &Ty, alias: &str, iface: &ModuleInterface) -> Ty {
    match ty {
        Ty::Named {
            qualifier,
            name,
            args,
        } => {
            let new_args: Vec<Ty> = args
                .iter()
                .map(|a| qualify_imported_ty(a, alias, iface))
                .collect();
            if qualifier.is_empty()
                && (iface.nominals.contains_key(name) || iface.aliases.contains_key(name))
            {
                Ty::Named {
                    qualifier: vec![alias.to_owned()],
                    name: name.clone(),
                    args: new_args,
                }
            } else {
                Ty::Named {
                    qualifier: qualifier.clone(),
                    name: name.clone(),
                    args: new_args,
                }
            }
        }
        Ty::List(inner) => Ty::List(Box::new(qualify_imported_ty(inner, alias, iface))),
        Ty::Tuple(elems) => Ty::Tuple(
            elems
                .iter()
                .map(|e| qualify_imported_ty(e, alias, iface))
                .collect(),
        ),
        Ty::Record(fields) => Ty::Record(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), qualify_imported_ty(v, alias, iface)))
                .collect(),
        ),
        Ty::TagUnion(tags) => Ty::TagUnion(
            tags.iter()
                .map(|(n, payload)| {
                    (
                        n.clone(),
                        payload
                            .iter()
                            .map(|p| qualify_imported_ty(p, alias, iface))
                            .collect(),
                    )
                })
                .collect(),
        ),
        Ty::OpenTagUnion(tags) => Ty::OpenTagUnion(
            tags.iter()
                .map(|(n, payload)| {
                    (
                        n.clone(),
                        payload
                            .iter()
                            .map(|p| qualify_imported_ty(p, alias, iface))
                            .collect(),
                    )
                })
                .collect(),
        ),
        Ty::Try { ok, err } => Ty::Try {
            ok: Box::new(qualify_imported_ty(ok, alias, iface)),
            err: Box::new(qualify_imported_ty(err, alias, iface)),
        },
        Ty::Fn { params, ret } => Ty::Fn {
            params: params
                .iter()
                .map(|p| qualify_imported_ty(p, alias, iface))
                .collect(),
            ret: Box::new(qualify_imported_ty(ret, alias, iface)),
        },
        _ => ty.clone(),
    }
}

fn import_interface_into_env(
    alias: &str,
    exposing: &[String],
    iface: &ModuleInterface,
    env: &mut TypeEnv,
) {
    let exposed = |name: &str| exposing.iter().any(|e| e == name);

    for (name, ty) in &iface.aliases {
        let qualified_ty = qualify_imported_ty(ty, alias, iface);
        let qname = format!("{alias}.{name}");
        env.aliases.insert(qname.clone(), qualified_ty.clone());
        if let Some(params) = iface.alias_params.get(name) {
            env.alias_params.insert(qname, params.clone());
        }
        if exposed(name) {
            env.aliases.insert(name.clone(), qualified_ty);
            if let Some(params) = iface.alias_params.get(name) {
                env.alias_params.insert(name.clone(), params.clone());
            }
        }
    }

    for (name, info) in &iface.nominals {
        let mut qinfo = info.clone();
        qinfo.backing = qualify_imported_ty(&info.backing, alias, iface);
        let qname = format!("{alias}.{name}");
        env.nominals.insert(qname, qinfo.clone());
        // If this is the module's primary nominal type (e.g. `Service` in `Service.roc`),
        // also register it directly under `alias` so `Service(Http)` resolves cleanly!
        if name == alias || name == &iface.module_name || exposed(name) {
            env.nominals.entry(name.clone()).or_insert(qinfo.clone());
            if name == &iface.module_name {
                env.nominals.entry(alias.to_owned()).or_insert(qinfo);
            }
        }
    }

    for (name, ty) in &iface.bindings {
        let qualified_ty = qualify_imported_ty(ty, alias, iface);
        let qname = if name.contains('.') {
            // Associated method inside a type module, e.g. `Service.uses_postgres`:
            // register both `Service.uses_postgres` AND `{alias}.{name}`.
            if name.starts_with(&format!("{alias}.")) {
                name.clone()
            } else {
                env.bindings.insert(name.clone(), qualified_ty.clone());
                format!("{alias}.{name}")
            }
        } else {
            format!("{alias}.{name}")
        };
        env.bindings.insert(qname, qualified_ty.clone());
        // If `name` is `{module_name}.{member}` and module alias differs, also map `{alias}.{member}`.
        if let Some(rest) = name.strip_prefix(&format!("{}.", iface.module_name)) {
            env.bindings
                .insert(format!("{alias}.{rest}"), qualified_ty.clone());
        }
        if exposed(name) {
            env.bindings.insert(name.clone(), qualified_ty);
        }
    }
}

fn collect_type_module(
    tm: &HirTypeModule,
    prefix: Option<&str>,
    defining_module: &str,
    env: &mut TypeEnv,
) {
    let full_name = prefix.map_or_else(|| tm.name.clone(), |p| format!("{p}.{}", tm.name));
    let backing = Ty::from_ast(&tm.backing.node);
    let is_module_namespace = matches!(
        tm.backing.node,
        TypeExpr::Record(ref fs) if fs.is_empty()
    ) || matches!(
        tm.backing.node,
        TypeExpr::TagUnion { ref tags, .. } if tags.is_empty()
    );

    let info = NominalInfo {
        name: tm.name.clone(),
        type_params: tm.type_params.clone(),
        kind: tm.kind,
        backing,
        is_module_namespace,
        defining_module: defining_module.to_owned(),
    };
    env.nominals.insert(full_name.clone(), info.clone());
    env.nominals.insert(tm.name.clone(), info);

    for alias in &tm.type_aliases {
        let ty = Ty::from_ast(&alias.ty.node);
        let qname = format!("{full_name}.{}", alias.name);
        env.aliases.insert(qname.clone(), ty.clone());
        env.aliases.insert(alias.name.clone(), ty);
        if !alias.type_params.is_empty() {
            env.alias_params.insert(qname, alias.type_params.clone());
            env.alias_params
                .insert(alias.name.clone(), alias.type_params.clone());
        }
    }

    for nested in &tm.nested_modules {
        collect_type_module(nested, Some(&full_name), defining_module, env);
    }

    for binding in &tm.bindings {
        collect_binding(binding, Some(&full_name), env);
        if prefix.is_some() {
            collect_binding(binding, Some(&tm.name), env);
        }
    }
}

fn collect_binding(binding: &HirBinding, prefix: Option<&str>, env: &mut TypeEnv) {
    let ty = binding.annotation.as_ref().map_or_else(
        || env.infer_expr(&binding.value, &BTreeMap::new()),
        |ann| Ty::from_ast(&ann.node),
    );
    if let Some(p) = prefix {
        env.bindings
            .insert(format!("{p}.{}", binding.name), ty.clone());
        env.bindings.entry(binding.name.clone()).or_insert(ty);
    } else {
        env.bindings.insert(binding.name.clone(), ty);
    }
}
