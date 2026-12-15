use std::collections::BTreeMap;

use roc_forge_hir::{HirBinding, HirModule, HirTypeModule, Int64Mode};
use roc_forge_syntax::ast::{BinaryOp, Expr, ListRest, Pattern, Stmt, TypeExpr, UnaryOp};
use roc_forge_syntax::span::Spanned;

use crate::ty::{MethodDomain, NominalInfo, PrimTy, Ty};

/// Type-checked module carrying resolved type environment & binding signatures.
#[derive(Debug, Clone)]
pub struct TypedModule {
    pub hir: HirModule,
    pub int64_mode: Int64Mode,
    pub env: TypeEnv,
}

#[derive(Debug, Clone, Default)]
pub struct TypeEnv {
    pub aliases: BTreeMap<String, Ty>,
    pub nominals: BTreeMap<String, NominalInfo>,
    pub bindings: BTreeMap<String, Ty>,
}

impl TypeEnv {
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
                self.bindings
                    .get(&key)
                    .or_else(|| self.bindings.get(member))
                    .cloned()
                    .unwrap_or(Ty::Unknown)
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
                }
                match self.infer_expr(callee, locals) {
                    Ty::Fn { ret, .. } => *ret,
                    _ => Ty::Unknown,
                }
            }
            Expr::MethodCall {
                receiver, method, ..
            } => {
                let recv_ty = self.infer_expr(receiver, locals);
                if let Ty::Named {
                    qualifier, name, ..
                } = &recv_ty
                {
                    let qualified_key = if qualifier.is_empty() {
                        format!("{name}.{method}")
                    } else {
                        format!("{}.{name}.{method}", qualifier.join("."))
                    };
                    let short_key = format!("{name}.{method}");
                    if let Some(Ty::Fn { ret, .. }) = self
                        .bindings
                        .get(&qualified_key)
                        .or_else(|| self.bindings.get(&short_key))
                    {
                        return (**ret).clone();
                    }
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
    match &pattern.node {
        Pattern::Ident(name) => {
            locals.insert(name.clone(), ty.clone());
        }
        Pattern::Tuple(pats) => {
            if let Ty::Tuple(elem_tys) = ty {
                for (p, t) in pats.iter().zip(elem_tys.iter()) {
                    bind_pattern_types(p, t, locals);
                }
            }
        }
        Pattern::Record(fields) => {
            if let Ty::Record(ty_fields) = ty {
                for f in fields {
                    let ft = ty_fields
                        .iter()
                        .find(|(k, _)| k == &f.name)
                        .map_or(Ty::Unknown, |(_, t)| t.clone());
                    if let Some(sub) = &f.pattern {
                        bind_pattern_types(sub, &ft, locals);
                    } else {
                        locals.insert(f.name.clone(), ft);
                    }
                }
            }
        }
        Pattern::NominalUnwrap { inner, .. } => {
            bind_pattern_types(inner, ty, locals);
        }
        Pattern::List {
            before,
            rest,
            after,
        } => {
            let elem_ty = match ty {
                Ty::List(e) => e.as_ref(),
                _ => &Ty::Unknown,
            };
            for p in before {
                bind_pattern_types(p, elem_ty, locals);
            }
            if let Some(ListRest::Named(name)) = rest {
                locals.insert(name.clone(), Ty::List(Box::new(elem_ty.clone())));
            }
            for p in after {
                bind_pattern_types(p, elem_ty, locals);
            }
        }
        Pattern::As { pattern, name } => {
            locals.insert(name.clone(), ty.clone());
            bind_pattern_types(pattern, ty, locals);
        }
        _ => {}
    }
}

/// Type-reconstruct an HIR module into a `TypedModule`.
pub fn typecheck_module(hir: HirModule, int64_mode: Int64Mode) -> TypedModule {
    let mut env = TypeEnv::default();

    for alias in &hir.type_aliases {
        env.aliases
            .insert(alias.name.clone(), Ty::from_ast(&alias.ty.node));
    }

    for tm in &hir.type_modules {
        collect_type_module(tm, None, &mut env);
    }

    for binding in &hir.bindings {
        collect_binding(binding, None, &mut env);
    }

    TypedModule {
        hir,
        int64_mode,
        env,
    }
}

fn collect_type_module(tm: &HirTypeModule, prefix: Option<&str>, env: &mut TypeEnv) {
    let full_name = prefix.map_or_else(|| tm.name.clone(), |p| format!("{p}.{}", tm.name));
    let backing = Ty::from_ast(&tm.backing.node);
    let is_module_namespace = matches!(
        tm.backing.node,
        TypeExpr::Record(ref fs) if fs.is_empty()
    ) || matches!(
        tm.backing.node,
        TypeExpr::TagUnion { ref tags, .. } if tags.is_empty()
    );

    env.nominals.insert(
        full_name.clone(),
        NominalInfo {
            name: tm.name.clone(),
            kind: tm.kind,
            backing: backing.clone(),
            is_module_namespace,
        },
    );
    env.nominals.insert(
        tm.name.clone(),
        NominalInfo {
            name: tm.name.clone(),
            kind: tm.kind,
            backing,
            is_module_namespace,
        },
    );

    for alias in &tm.type_aliases {
        let ty = Ty::from_ast(&alias.ty.node);
        env.aliases
            .insert(format!("{full_name}.{}", alias.name), ty.clone());
        env.aliases.insert(alias.name.clone(), ty);
    }

    for nested in &tm.nested_modules {
        collect_type_module(nested, Some(&full_name), env);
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
    }
    env.bindings.insert(binding.name.clone(), ty);
}
