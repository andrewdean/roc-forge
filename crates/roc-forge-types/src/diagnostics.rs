use std::collections::{BTreeMap, BTreeSet};

use roc_forge_hir::{HirBinding, HirTypeModule, ResolvedImport};
use roc_forge_syntax::ast::{Block, Expr, ListRest, NominalKind, Pattern, Stmt, StringPart};
use roc_forge_syntax::span::{Span, Spanned};

use crate::infer::{TypeEnv, TypedModule, bind_pattern_types_in_env};
use crate::ty::{PrimTy, Ty};

/// A static semantic diagnostic with source span and optional suggestion hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticDiagnostic {
    pub span: Span,
    pub message: String,
    pub hint: Option<String>,
}

impl SemanticDiagnostic {
    /// Formats this diagnostic as a Rust-style multi-line source snippet with carets.
    #[must_use]
    pub fn format_with_source(&self, filename: &str, source: &str) -> String {
        let rendered = self
            .span
            .format_diagnostic(filename, source, "semantic error", &self.message);
        match &self.hint {
            Some(hint) => format!("{rendered}\n   = help: {hint}"),
            None => rendered,
        }
    }
}

/// Runs static semantic checks (duplicate record fields, undefined identifiers with
/// Levenshtein "did you mean?" suggestions, and direct call arity mismatches) over `typed`.
#[must_use]
pub fn check_semantics(typed: &TypedModule) -> Vec<SemanticDiagnostic> {
    let mut global_names: BTreeSet<String> = builtin_names()
        .iter()
        .copied()
        .chain(roc_forge_catalog::all_builtin_module_names())
        .map(str::to_owned)
        .collect();
    let mut global_arities: BTreeMap<String, usize> = BTreeMap::new();

    for imp in &typed.hir.imports {
        match imp {
            ResolvedImport::RocModule {
                alias, exposing, ..
            } => {
                global_names.insert(alias.clone());
                for item in exposing {
                    global_names.insert(item.clone());
                }
            }
            ResolvedImport::ExternJs { alias, config } => {
                global_names.insert(alias.clone());
                for sym in config.symbols.keys() {
                    global_names.insert(sym.clone());
                }
            }
            ResolvedImport::ExternRust { alias, .. } | ResolvedImport::BuiltinRuntime { alias } => {
                global_names.insert(alias.clone());
            }
        }
    }

    for alias in &typed.hir.type_aliases {
        global_names.insert(alias.name.clone());
    }
    for tm in &typed.hir.type_modules {
        global_names.insert(tm.name.clone());
    }
    for binding in &typed.hir.bindings {
        global_names.insert(binding.name.clone());
        if let Expr::Lambda { params, .. } = &binding.value.node {
            global_arities.insert(binding.name.clone(), params.len());
        }
    }

    let mut diags = Vec::new();
    let mut checker = Checker {
        current_module: &typed.hir.module_name,
        env: &typed.env,
        scopes: vec![global_names],
        arities: vec![global_arities],
        local_types: vec![BTreeMap::new()],
        diags: &mut diags,
    };

    for binding in &typed.hir.bindings {
        checker.check_binding(binding);
    }
    for tm in &typed.hir.type_modules {
        checker.check_type_module(tm);
    }
    for expect_expr in &typed.hir.expects {
        checker.check_expr(expect_expr);
    }

    diags
}

fn builtin_names() -> &'static [&'static str] {
    &[
        "True", "False", "Ok", "Err", "Some", "None", "Str", "List", "Dict", "Set", "Num", "Bool",
        "I8", "I16", "I32", "I64", "I128", "U8", "U16", "U32", "U64", "U128", "F32", "F64", "Dec",
        "Result", "Try", "Box", "Js", "Json", "JsJson", "Intl", "JsDict", "Regex", "Html", "Attr",
        "Datastar", "Response", "Sse", "Ws", "Grpc", "Flight", "Call", "Async", "State", "PubSub",
        "Http", "Rest", "GraphQl", "Sql", "Data", "Flow",
        "Ui", "dbg", "crash", "inspect", "echo!",
    ]
}

struct Checker<'a> {
    current_module: &'a str,
    env: &'a TypeEnv,
    scopes: Vec<BTreeSet<String>>,
    arities: Vec<BTreeMap<String, usize>>,
    local_types: Vec<BTreeMap<String, Ty>>,
    diags: &'a mut Vec<SemanticDiagnostic>,
}

impl Checker<'_> {
    fn push_scope(&mut self) {
        self.scopes.push(BTreeSet::new());
        self.arities.push(BTreeMap::new());
        self.local_types.push(BTreeMap::new());
    }

    fn pop_scope(&mut self) {
        let _ = self.scopes.pop();
        let _ = self.arities.pop();
        let _ = self.local_types.pop();
    }

    fn flat_local_types(&self) -> BTreeMap<String, Ty> {
        let mut out = BTreeMap::new();
        for scope in &self.local_types {
            for (k, v) in scope {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    fn define_type(&mut self, name: String, ty: Ty) {
        if ty != Ty::Unknown
            && let Some(top) = self.local_types.last_mut()
        {
            top.insert(name, ty);
        }
    }

    fn define(&mut self, name: String) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name);
        }
    }

    fn define_arity(&mut self, name: String, arity: usize) {
        if let Some(top) = self.arities.last_mut() {
            top.insert(name, arity);
        }
    }

    fn is_defined(&self, name: &str) -> bool {
        self.scopes.iter().rev().any(|scope| scope.contains(name))
    }

    fn lookup_arity(&self, name: &str) -> Option<usize> {
        self.arities
            .iter()
            .rev()
            .find_map(|map| map.get(name).copied())
    }

    fn suggest_similar(&self, target: &str) -> Option<String> {
        let mut best: Option<(usize, &str)> = None;
        let max_dist = if target.len() <= 3 { 1 } else { 2 };
        for scope in self.scopes.iter().rev() {
            for candidate in scope {
                if candidate.starts_with('_') {
                    continue;
                }
                let d = levenshtein(target, candidate);
                if d > 0 && d <= max_dist && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, candidate.as_str()));
                }
            }
        }
        best.map(|(_, cand)| format!("did you mean `{cand}`?"))
    }

    fn bind_pattern(&mut self, pat: &Pattern) {
        match pat {
            Pattern::Ident(name) => self.define(name.clone()),
            Pattern::Tag { args, .. } => {
                for a in args {
                    self.bind_pattern(&a.node);
                }
            }
            Pattern::NominalUnwrap { path, inner } => {
                self.check_opaque_access(path, inner.span, "unwrap");
                self.bind_pattern(&inner.node);
            }
            Pattern::Tuple(elems) => {
                for e in elems {
                    self.bind_pattern(&e.node);
                }
            }
            Pattern::Record(fields) => {
                for f in fields {
                    match &f.pattern {
                        Some(p) => self.bind_pattern(&p.node),
                        None => self.define(f.name.clone()),
                    }
                }
            }
            Pattern::List {
                before,
                rest,
                after,
            } => {
                for p in before {
                    self.bind_pattern(&p.node);
                }
                if let Some(ListRest::Named(name)) = rest {
                    self.define(name.clone());
                }
                for p in after {
                    self.bind_pattern(&p.node);
                }
            }
            Pattern::As { pattern, name } => {
                self.bind_pattern(&pattern.node);
                self.define(name.clone());
            }
            Pattern::Or(alts) => {
                if let Some(first) = alts.first() {
                    self.bind_pattern(&first.node);
                }
            }
            Pattern::Wildcard
            | Pattern::Unit
            | Pattern::Int(_)
            | Pattern::String(_)
            | Pattern::Bool(_) => {}
        }
    }

    fn check_type_module(&mut self, tm: &HirTypeModule) {
        self.push_scope();
        for b in &tm.bindings {
            self.define(b.name.clone());
            if let Expr::Lambda { params, .. } = &b.value.node {
                self.define_arity(b.name.clone(), params.len());
            }
        }
        for nested in &tm.nested_modules {
            self.define(nested.name.clone());
        }
        for b in &tm.bindings {
            self.check_binding(b);
        }
        for nested in &tm.nested_modules {
            self.check_type_module(nested);
        }
        self.pop_scope();
    }

    fn check_opaque_access(&mut self, path: &[String], span: Span, action: &str) {
        let Some(name) = path.last() else {
            return;
        };
        let qualifier = &path[..path.len().saturating_sub(1)];
        if let Some(info) = self.env.lookup_nominal(qualifier, name)
            && info.kind == NominalKind::Opaque
            && info.defining_module != self.current_module
        {
            self.diags.push(SemanticDiagnostic {
                span,
                message: format!(
                    "cannot {action} opaque type `{}` outside its defining module `{}`",
                    info.name, info.defining_module
                ),
                hint: Some(format!(
                    "use the constructor/combinator functions exported by `{}` instead",
                    info.defining_module
                )),
            });
        }
    }

    fn suggest_in_list<'s>(target: &str, candidates: impl Iterator<Item = &'s str>) -> Option<String> {
        let max_dist = if target.len() <= 3 { 1 } else { 2 };
        candidates
            .filter_map(|cand| {
                let d = levenshtein(target, cand);
                (d > 0 && d <= max_dist).then_some((d, cand))
            })
            .min_by_key(|(d, _)| *d)
            .map(|(_, cand)| format!("did you mean `{cand}`?"))
    }

    fn check_binding(&mut self, binding: &HirBinding) {
        if let Some(ann) = &binding.annotation {
            let expected_ann = self.env.resolve_alias_only(&Ty::from_ast(&ann.node));
            if let (
                Expr::Lambda { params, body },
                Ty::Fn {
                    params: param_tys,
                    ret,
                },
            ) = (&binding.value.node, &expected_ann)
            {
                self.push_scope();
                for (idx, p) in params.iter().enumerate() {
                    self.bind_pattern(&p.node);
                    if let Some(pty) = param_tys.get(idx) {
                        let mut bound = BTreeMap::new();
                        bind_pattern_types_in_env(p, pty, Some(self.env), &mut bound);
                        for (k, v) in bound {
                            self.define_type(k, v);
                        }
                    }
                }
                self.check_expr(body);
                self.check_expr_against(body, ret);
                self.pop_scope();
                return;
            }
            self.check_expr(&binding.value);
            self.check_expr_against(&binding.value, &expected_ann);
            return;
        }
        self.check_expr(&binding.value);
    }

    /// Bidirectionally check `expr` against an expected `Ty`, emitting crisp type mismatch,
    /// missing/unknown record field, closed tag-union, list element, and phantom-type errors.
    fn check_expr_against(&mut self, expr: &Spanned<Expr>, expected_raw: &Ty) {
        let mut expected = self.env.resolve_alias_only(expected_raw);
        // Unresolved imported types (from modules not loaded into `TypeEnv` during single-file
        // checking) stay gradual (`Unknown`) so imported aliases like `Ui.AttrEntry` don't
        // false-positive; transparent `Nominal` (`::`) types unwrap to their backing type for
        // literal construction, whereas `Opaque` (`:=`) types strictly preserve encapsulation!
        if let Ty::Named {
            qualifier,
            name,
            args,
        } = &expected
        {
            match self.env.lookup_nominal(qualifier, name) {
                None => return,
                Some(info) if info.kind == NominalKind::Nominal => {
                    let subst: BTreeMap<String, Ty> = info
                        .type_params
                        .iter()
                        .zip(args.iter())
                        .map(|(p, a)| (p.clone(), a.clone()))
                        .collect();
                    let backing = self.env.resolve_alias_only(&info.backing.substitute(&subst));
                    if !matches!(expr.node, Expr::NominalWrap { .. }) {
                        expected = backing;
                    }
                }
                Some(_) => {}
            }
        }
        if matches!(expected, Ty::Unknown | Ty::TypeVar(_)) {
            return;
        }

        match &expr.node {
            Expr::Int { suffix, .. } => {
                let ok = match (&expected, suffix) {
                    (Ty::Prim(p), None) => p.is_int() || p.is_float(),
                    (Ty::Prim(p), Some(s)) => *p == PrimTy::from_suffix(s),
                    (Ty::JsBigInt, _) => true,
                    _ => false,
                };
                if !ok {
                    let found = suffix
                        .as_ref()
                        .map_or_else(|| "Int".to_owned(), |s| PrimTy::from_suffix(s).to_string());
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found `{found}`"),
                        hint: None,
                    });
                }
            }
            Expr::Float { suffix, .. } => {
                let ok = match (&expected, suffix) {
                    (Ty::Prim(p), None) => p.is_float(),
                    (Ty::Prim(p), Some(s)) => *p == PrimTy::from_suffix(s),
                    _ => false,
                };
                if !ok {
                    let found = suffix
                        .as_ref()
                        .map_or_else(|| "Float".to_owned(), |s| PrimTy::from_suffix(s).to_string());
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found `{found}`"),
                        hint: None,
                    });
                }
            }
            Expr::Bool(_) => {
                let ok = matches!(&expected, Ty::Bool | Ty::OpenTagUnion(_))
                    || matches!(&expected, Ty::TagUnion(tags) if tags.iter().any(|(n, p)| (n == "True" || n == "False") && p.is_empty()));
                if !ok {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found `Bool`"),
                        hint: None,
                    });
                }
            }
            Expr::String(_) => {
                if !matches!(&expected, Ty::Str) {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found `Str`"),
                        hint: None,
                    });
                }
            }
            Expr::List(items) => match &expected {
                Ty::List(elem_ty) => {
                    for item in items {
                        self.check_expr_against(item, elem_ty);
                    }
                }
                Ty::Bytes => {
                    for item in items {
                        self.check_expr_against(item, &Ty::Prim(PrimTy::U8));
                    }
                }
                _ => {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found `List`"),
                        hint: None,
                    });
                }
            },
            Expr::Tuple(elems) => match &expected {
                Ty::Tuple(exp_elems) => {
                    if elems.len() == exp_elems.len() {
                        for (el, ety) in elems.iter().zip(exp_elems.iter()) {
                            self.check_expr_against(el, ety);
                        }
                    } else {
                        self.diags.push(SemanticDiagnostic {
                            span: expr.span,
                            message: format!(
                                "tuple arity mismatch: expected {} element(s), found {}",
                                exp_elems.len(),
                                elems.len()
                            ),
                            hint: None,
                        });
                    }
                }
                _ => {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found `Tuple`"),
                        hint: None,
                    });
                }
            },
            Expr::Record { spread, fields } => {
                if spread.is_none() && fields.is_empty() && matches!(expected, Ty::Unit) {
                    return;
                }
                if let Ty::Record(exp_fields) = &expected {
                    let mut provided: BTreeSet<String> = BTreeSet::new();
                    let mut spread_known = spread.is_none();
                    if let Some(sp) = spread {
                        let sp_ty = self.env.infer_expr(sp, &self.flat_local_types());
                        if let Ty::Record(sp_fields) = self.env.resolve_alias(&sp_ty) {
                            spread_known = true;
                            for (k, _) in sp_fields {
                                provided.insert(k.clone());
                            }
                        }
                    }
                    for f in fields {
                        provided.insert(f.name.clone());
                        if let Some((_, exp_fty)) = exp_fields.iter().find(|(k, _)| k == &f.name) {
                            self.check_expr_against(&f.value, exp_fty);
                        } else {
                            let hint = Self::suggest_in_list(
                                &f.name,
                                exp_fields.iter().map(|(k, _)| k.as_str()),
                            );
                            self.diags.push(SemanticDiagnostic {
                                span: f.value.span,
                                message: format!("unknown field `{}` in record", f.name),
                                hint,
                            });
                        }
                    }
                    if spread_known {
                        for (req_name, _) in exp_fields {
                            if !provided.contains(req_name.as_str()) {
                                self.diags.push(SemanticDiagnostic {
                                    span: expr.span,
                                    message: format!("missing required field `{req_name}` in record"),
                                    hint: Some(format!("add `{req_name}: ...` to this record")),
                                });
                            }
                        }
                    }
                } else {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found record literal"),
                        hint: None,
                    });
                }
            }
            Expr::Tag(tag_name) => match &expected {
                Ty::TagUnion(variants) | Ty::OpenTagUnion(variants) => {
                    let is_open = matches!(&expected, Ty::OpenTagUnion(_));
                    if let Some((_, payload)) = variants.iter().find(|(n, _)| n == tag_name) {
                        if !payload.is_empty() {
                            self.diags.push(SemanticDiagnostic {
                                span: expr.span,
                                message: format!(
                                    "tag `{tag_name}` expects {} payload argument(s), found 0",
                                    payload.len()
                                ),
                                hint: None,
                            });
                        }
                    } else if !is_open {
                        let hint = Self::suggest_in_list(
                            tag_name,
                            variants.iter().map(|(n, _)| n.as_str()),
                        );
                        self.diags.push(SemanticDiagnostic {
                            span: expr.span,
                            message: format!(
                                "unknown tag `{tag_name}` for expected type `{expected}`"
                            ),
                            hint,
                        });
                    }
                }
                Ty::Bool if tag_name == "True" || tag_name == "False" => {}
                _ => {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("type mismatch: expected `{expected}`, found tag `{tag_name}`"),
                        hint: None,
                    });
                }
            },
            Expr::Call { callee, args } if matches!(&callee.node, Expr::Tag(_)) => {
                let Expr::Tag(tag_name) = &callee.node else {
                    return;
                };
                match &expected {
                    Ty::Try { ok, err } => {
                        if tag_name == "Ok" {
                            if let Some(a) = args.first() {
                                self.check_expr_against(a, ok);
                            }
                        } else if tag_name == "Err" {
                            if let Some(a) = args.first() {
                                self.check_expr_against(a, err);
                            }
                        } else {
                            self.diags.push(SemanticDiagnostic {
                                span: expr.span,
                                message: format!(
                                    "unknown tag `{tag_name}` for expected type `{expected}`"
                                ),
                                hint: Some("expected `Ok(...)` or `Err(...)`".to_owned()),
                            });
                        }
                    }
                    Ty::TagUnion(variants) | Ty::OpenTagUnion(variants) => {
                        let is_open = matches!(&expected, Ty::OpenTagUnion(_));
                        if let Some((_, payload)) = variants.iter().find(|(n, _)| n == tag_name) {
                            if args.len() == payload.len() {
                                for (a, pty) in args.iter().zip(payload.iter()) {
                                    self.check_expr_against(a, pty);
                                }
                            } else {
                                self.diags.push(SemanticDiagnostic {
                                    span: expr.span,
                                    message: format!(
                                        "tag `{tag_name}` expects {} payload argument(s), found {}",
                                        payload.len(),
                                        args.len()
                                    ),
                                    hint: None,
                                });
                            }
                        } else if !is_open {
                            let hint = Self::suggest_in_list(
                                tag_name,
                                variants.iter().map(|(n, _)| n.as_str()),
                            );
                            self.diags.push(SemanticDiagnostic {
                                span: expr.span,
                                message: format!(
                                    "unknown tag `{tag_name}` for expected type `{expected}`"
                                ),
                                hint,
                            });
                        }
                    }
                    _ => {
                        self.diags.push(SemanticDiagnostic {
                            span: expr.span,
                            message: format!(
                                "type mismatch: expected `{expected}`, found tag `{tag_name}(...)`"
                            ),
                            hint: None,
                        });
                    }
                }
            }
            Expr::NominalWrap { path, inner } => {
                let wrap_name = path.last().map_or("", String::as_str);
                let wrap_qual = &path[..path.len().saturating_sub(1)];
                if let Ty::Named {
                    qualifier: eq,
                    name: en,
                    ..
                } = &expected
                {
                    let actual_key = self.env.canonical_nominal_key(wrap_qual, wrap_name);
                    let expected_key = self.env.canonical_nominal_key(eq, en);
                    if actual_key != expected_key {
                        self.diags.push(SemanticDiagnostic {
                            span: expr.span,
                            message: format!(
                                "type mismatch: expected `{expected}`, found `{}`",
                                path.join(".")
                            ),
                            hint: None,
                        });
                        return;
                    }
                }
                if let Some(info) = self.env.lookup_nominal(wrap_qual, wrap_name) {
                    let backing = info.backing.clone();
                    self.check_expr_against(inner, &backing);
                }
            }
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.check_expr_against(then_branch, &expected);
                if let Some(eb) = else_branch {
                    self.check_expr_against(eb, &expected);
                }
            }
            Expr::Match { arms, .. } => {
                for arm in arms {
                    self.check_expr_against(&arm.body, &expected);
                }
            }
            Expr::Block(block) => {
                if let Some(tail) = &block.tail {
                    self.check_expr_against(tail, &expected);
                }
            }
            _ => {
                let actual = self.env.infer_expr(expr, &self.flat_local_types());
                if actual != Ty::Unknown && !self.types_compatible(&actual, &expected) {
                    let actual_disp = self.env.resolve_alias_only(&actual);
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!(
                            "type mismatch: expected `{expected}`, found `{actual_disp}`"
                        ),
                        hint: None,
                    });
                }
            }
        }
    }

    fn types_compatible(&self, actual_raw: &Ty, expected_raw: &Ty) -> bool {
        let actual = self.env.resolve_alias_only(actual_raw);
        let expected = self.env.resolve_alias_only(expected_raw);
        if matches!(actual, Ty::Unknown | Ty::TypeVar(_))
            || matches!(expected, Ty::Unknown | Ty::TypeVar(_))
        {
            return true;
        }
        match (&actual, &expected) {
            (Ty::Prim(a), Ty::Prim(e)) => {
                a == e || (a.is_int() && e.is_int()) || (a.is_float() && e.is_float())
            }
            (Ty::Str, Ty::Str)
            | (Ty::Bool, Ty::Bool)
            | (Ty::Unit, Ty::Unit)
            | (Ty::Bytes, Ty::Bytes)
            | (Ty::JsBigInt, Ty::JsBigInt) => true,
            (Ty::List(a), Ty::List(e)) => self.types_compatible(a, e),
            (Ty::Tuple(as_), Ty::Tuple(es)) => {
                as_.len() == es.len()
                    && as_
                        .iter()
                        .zip(es.iter())
                        .all(|(a, e)| self.types_compatible(a, e))
            }
            (
                Ty::Try {
                    ok: a_ok,
                    err: a_err,
                },
                Ty::Try {
                    ok: e_ok,
                    err: e_err,
                },
            ) => self.types_compatible(a_ok, e_ok) && self.types_compatible(a_err, e_err),
            (
                Ty::Named {
                    qualifier: aq,
                    name: an,
                    args: aa,
                },
                Ty::Named {
                    qualifier: eq,
                    name: en,
                    args: ea,
                },
            ) => {
                if self.env.canonical_nominal_key(aq, an) != self.env.canonical_nominal_key(eq, en) {
                    return false;
                }
                if !aa.is_empty() && !ea.is_empty() {
                    if aa.len() != ea.len() {
                        return false;
                    }
                    return aa
                        .iter()
                        .zip(ea.iter())
                        .all(|(a, e)| self.types_compatible(a, e));
                }
                true
            }
            // Unresolved imported type (from an unloaded module) remains gradual in single-file mode.
            (Ty::Named { qualifier, name, .. }, _) | (_, Ty::Named { qualifier, name, .. })
                if self.env.lookup_nominal(qualifier, name).is_none() =>
            {
                true
            }
            // Transparent `Nominal` (`::`) types remain structurally compatible with their backing type.
            (Ty::Named { qualifier, name, args }, other)
                if self
                    .env
                    .lookup_nominal(qualifier, name)
                    .is_some_and(|i| i.kind == NominalKind::Nominal) =>
            {
                let info = self.env.lookup_nominal(qualifier, name).expect("checked");
                let subst: BTreeMap<String, Ty> = info
                    .type_params
                    .iter()
                    .zip(args.iter())
                    .map(|(p, a)| (p.clone(), a.clone()))
                    .collect();
                self.types_compatible(&info.backing.substitute(&subst), other)
            }
            (other, Ty::Named { qualifier, name, args })
                if self
                    .env
                    .lookup_nominal(qualifier, name)
                    .is_some_and(|i| i.kind == NominalKind::Nominal) =>
            {
                let info = self.env.lookup_nominal(qualifier, name).expect("checked");
                let subst: BTreeMap<String, Ty> = info
                    .type_params
                    .iter()
                    .zip(args.iter())
                    .map(|(p, a)| (p.clone(), a.clone()))
                    .collect();
                self.types_compatible(other, &info.backing.substitute(&subst))
            }
            (Ty::Record(af), Ty::Record(ef)) => {
                af.len() == ef.len()
                    && ef.iter().all(|(ek, ev)| {
                        af.iter()
                            .find(|(ak, _)| ak == ek)
                            .is_some_and(|(_, av)| self.types_compatible(av, ev))
                    })
            }
            (Ty::TagUnion(atags) | Ty::OpenTagUnion(atags), Ty::TagUnion(etags)) => {
                atags.iter().all(|(an, ap)| {
                    etags.iter().any(|(en, ep)| {
                        an == en
                            && ap.len() == ep.len()
                            && ap
                                .iter()
                                .zip(ep.iter())
                                .all(|(a, e)| self.types_compatible(a, e))
                    })
                })
            }
            (Ty::TagUnion(atags) | Ty::OpenTagUnion(atags), Ty::OpenTagUnion(etags)) => {
                atags.iter().all(|(an, ap)| {
                    etags
                        .iter()
                        .find(|(en, _)| en == an)
                        .is_none_or(|(_, ep)| {
                            ap.len() == ep.len()
                                && ap
                                    .iter()
                                    .zip(ep.iter())
                                    .all(|(a, e)| self.types_compatible(a, e))
                        })
                })
            }
            (
                Ty::Fn {
                    params: ap,
                    ret: ar,
                },
                Ty::Fn {
                    params: ep,
                    ret: er,
                },
            ) => {
                ap.len() == ep.len()
                    && ap
                        .iter()
                        .zip(ep.iter())
                        .all(|(a, e)| self.types_compatible(a, e))
                    && self.types_compatible(ar, er)
            }
            _ => false,
        }
    }

    fn check_block(&mut self, block: &Block) {
        self.push_scope();
        for stmt in &block.stmts {
            match &stmt.node {
                Stmt::Let { pattern, value } => {
                    self.check_expr(value);
                    let inferred = self.env.infer_expr(value, &self.flat_local_types());
                    self.bind_pattern(&pattern.node);
                    let mut bound = BTreeMap::new();
                    bind_pattern_types_in_env(pattern, &inferred, Some(self.env), &mut bound);
                    for (k, v) in bound {
                        self.define_type(k, v);
                    }
                    if let (Pattern::Ident(name), Expr::Lambda { params, .. }) =
                        (&pattern.node, &value.node)
                    {
                        self.define_arity(name.clone(), params.len());
                    }
                }
                Stmt::VarDecl { name, value } => {
                    self.check_expr(value);
                    let inferred = self.env.infer_expr(value, &self.flat_local_types());
                    self.define(name.clone());
                    self.define_type(name.clone(), inferred);
                }
                Stmt::VarAssign { name, value } => {
                    if !self.is_defined(name) {
                        self.diags.push(SemanticDiagnostic {
                            span: stmt.span,
                            message: format!("cannot assign to undefined variable `${name}`"),
                            hint: self.suggest_similar(name),
                        });
                    }
                    self.check_expr(value);
                }
                Stmt::For {
                    pattern,
                    iter,
                    body,
                } => {
                    self.check_expr(iter);
                    self.push_scope();
                    self.bind_pattern(&pattern.node);
                    self.check_block(body);
                    self.pop_scope();
                }
                Stmt::While { cond, body } => {
                    self.check_expr(cond);
                    self.check_block(body);
                }
                Stmt::Return(expr) | Stmt::Expr(expr) => self.check_expr(expr),
                Stmt::Break => {}
            }
        }
        if let Some(tail) = &block.tail {
            self.check_expr(tail);
        }
        self.pop_scope();
    }

    fn check_expr(&mut self, expr: &Spanned<Expr>) {
        match &expr.node {
            Expr::Ident(name) | Expr::VarIdent(name) => {
                if !name.starts_with('_') && !self.is_defined(name) {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("undefined identifier `{name}`"),
                        hint: self.suggest_similar(name),
                    });
                }
            }
            Expr::String(parts) => {
                for p in parts {
                    if let StringPart::Interp(inner) = p {
                        self.check_expr(inner);
                    }
                }
            }
            Expr::NominalWrap { path, inner } => {
                self.check_opaque_access(path, expr.span, "construct");
                self.check_expr(inner);
            }
            Expr::Try(inner) | Expr::Return(inner) => {
                self.check_expr(inner);
            }
            Expr::List(items) | Expr::Tuple(items) => {
                for item in items {
                    self.check_expr(item);
                }
            }
            Expr::Record { spread, fields } => {
                let mut base_fields: Option<Vec<(String, Ty)>> = None;
                if let Some(sp) = spread {
                    self.check_expr(sp);
                    let sp_ty = self.env.infer_expr(sp, &self.flat_local_types());
                    if let Ty::Record(bf) = self.env.resolve_alias(&sp_ty)
                        && !bf.is_empty()
                    {
                        base_fields = Some(bf.clone());
                    }
                }
                let mut seen = BTreeSet::new();
                for f in fields {
                    if !seen.insert(f.name.as_str()) {
                        self.diags.push(SemanticDiagnostic {
                            span: f.value.span,
                            message: format!("duplicate field `{}` in record literal", f.name),
                            hint: Some(format!("remove the duplicate `{}` field", f.name)),
                        });
                    }
                    self.check_expr(&f.value);
                    if let Some(bf) = &base_fields {
                        if let Some((_, expected_fty)) = bf.iter().find(|(k, _)| k == &f.name) {
                            self.check_expr_against(&f.value, expected_fty);
                        } else {
                            let hint = Self::suggest_in_list(
                                &f.name,
                                bf.iter().map(|(k, _)| k.as_str()),
                            );
                            self.diags.push(SemanticDiagnostic {
                                span: f.value.span,
                                message: format!("unknown field `{}` in record update", f.name),
                                hint,
                            });
                        }
                    }
                }
            }
            Expr::Lambda { params, body } => {
                self.push_scope();
                for p in params {
                    self.bind_pattern(&p.node);
                }
                self.check_expr(body);
                self.pop_scope();
            }
            Expr::Call { callee, args } => {
                self.check_expr(callee);
                for a in args {
                    self.check_expr(a);
                }
                if let Expr::Ident(fn_name) = &callee.node
                    && let Some(expected) = self.lookup_arity(fn_name)
                    && args.len() != expected
                {
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!(
                            "function `{fn_name}` expects {expected} argument(s), found {}",
                            args.len()
                        ),
                        hint: None,
                    });
                    return;
                }
                // Check call arguments against annotated function signature (including qualified/imported fns).
                if !matches!(&callee.node, Expr::Tag(_)) {
                    let locals = self.flat_local_types();
                    let callee_ty = self
                        .env
                        .resolve_alias_only(&self.env.infer_expr(callee, &locals));
                    if let Ty::Fn { params, .. } = callee_ty {
                        if args.len() == params.len() {
                            let mut subst = BTreeMap::new();
                            for (a, p) in args.iter().zip(params.iter()) {
                                let instantiated = p.substitute(&subst);
                                self.check_expr_against(a, &instantiated);
                                let arg_ty = self.env.infer_expr(a, &locals);
                                self.env.unify_type_vars(p, &arg_ty, &mut subst);
                            }
                        } else {
                            self.diags.push(SemanticDiagnostic {
                                span: expr.span,
                                message: format!(
                                    "function expects {} argument(s), found {}",
                                    params.len(),
                                    args.len()
                                ),
                                hint: None,
                            });
                        }
                    }
                }
            }
            Expr::FieldAccess { target, field } => {
                self.check_expr(target);
                let target_ty = self.env.infer_expr(target, &self.flat_local_types());
                if let Ty::Record(fields) = self.env.resolve_alias(&target_ty)
                    && !fields.is_empty()
                    && fields.iter().all(|(k, _)| k != field)
                {
                    let hint = fields
                        .iter()
                        .filter_map(|(k, _)| {
                            let d = levenshtein(field, k);
                            let max_d = if field.len() <= 3 { 1 } else { 2 };
                            (d > 0 && d <= max_d).then_some((d, k.as_str()))
                        })
                        .min_by_key(|(d, _)| *d)
                        .map(|(_, cand)| format!("did you mean `{cand}`?"));
                    self.diags.push(SemanticDiagnostic {
                        span: expr.span,
                        message: format!("unknown field `{field}` on record"),
                        hint,
                    });
                }
            }
            Expr::TupleIndex { target, .. } => {
                self.check_expr(target);
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => {
                self.check_expr(receiver);
                for a in args {
                    self.check_expr(a);
                }
                let locals = self.flat_local_types();
                let recv_ty = self.env.infer_expr(receiver, &locals);
                if let Some(Ty::Fn { params, .. }) = self.env.lookup_method_sig(&recv_ty, method) {
                    let expected_args = params.len().saturating_sub(1);
                    if args.len() == expected_args {
                        let mut subst = BTreeMap::new();
                        if let Some(first_param) = params.first() {
                            self.env.unify_type_vars(first_param, &recv_ty, &mut subst);
                        }
                        for (a, p) in args.iter().zip(params.iter().skip(1)) {
                            let instantiated = p.substitute(&subst);
                            self.check_expr_against(a, &instantiated);
                            let arg_ty = self.env.infer_expr(a, &locals);
                            self.env.unify_type_vars(p, &arg_ty, &mut subst);
                        }
                    } else {
                        self.diags.push(SemanticDiagnostic {
                            span: expr.span,
                            message: format!(
                                "method `{method}` expects {expected_args} argument(s), found {}",
                                args.len()
                            ),
                            hint: None,
                        });
                    }
                }
            }
            Expr::Unary { expr: inner, .. } => self.check_expr(inner),
            Expr::Binary { lhs, rhs, .. } => {
                self.check_expr(lhs);
                self.check_expr(rhs);
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr(cond);
                self.check_expr(then_branch);
                if let Some(eb) = else_branch {
                    self.check_expr(eb);
                }
            }
            Expr::Match { scrutinee, arms } => {
                self.check_expr(scrutinee);
                let mut seen_catch_all = false;
                let mut seen_literals = BTreeSet::<String>::new();
                for arm in arms {
                    if seen_catch_all {
                        self.diags.push(SemanticDiagnostic {
                            span: arm.pattern.span,
                            message: "unreachable match arm after catch-all pattern".to_owned(),
                            hint: Some("move specific patterns above `_` or catch-all bindings".to_owned()),
                        });
                    } else if matches!(arm.pattern.node, Pattern::Wildcard | Pattern::Ident(_)) {
                        seen_catch_all = true;
                    } else if let Some(lit_key) = literal_pattern_key(&arm.pattern.node)
                        && !seen_literals.insert(lit_key.clone())
                    {
                        self.diags.push(SemanticDiagnostic {
                            span: arm.pattern.span,
                            message: format!("duplicate match arm pattern `{lit_key}`"),
                            hint: Some("remove or merge the duplicate match arm".to_owned()),
                        });
                    }
                    self.push_scope();
                    self.bind_pattern(&arm.pattern.node);
                    self.check_expr(&arm.body);
                    self.pop_scope();
                }
            }
            Expr::Block(block) => self.check_block(block),
            Expr::Int { .. }
            | Expr::Float { .. }
            | Expr::Bool(_)
            | Expr::Tag(_)
            | Expr::Qualified { .. }
            | Expr::Break => {}
        }
    }
}

fn literal_pattern_key(pat: &Pattern) -> Option<String> {
    match pat {
        Pattern::Int(s) => Some(s.clone()),
        Pattern::String(s) => Some(format!("\"{s}\"")),
        Pattern::Bool(b) => Some(if *b { "True" } else { "False" }.to_owned()),
        Pattern::Tag {
            qualifier,
            name,
            args,
        } if args.is_empty() => {
            if qualifier.is_empty() {
                Some(name.clone())
            } else {
                Some(format!("{}.{name}", qualifier.join(".")))
            }
        }
        _ => None,
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0; b_chars.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

#[cfg(test)]
mod tests {
    use roc_forge_hir::{Int64Mode, ProjectConfig, lower_module};
    use roc_forge_syntax::parse_module;

    use crate::typecheck_module;

    use super::*;

    fn analyze(src: &str) -> Vec<SemanticDiagnostic> {
        let ast = parse_module(src).expect("parse");
        let cfg = ProjectConfig::default();
        let hir = lower_module("Test".to_owned(), &ast, &cfg).expect("lower");
        let typed = typecheck_module(hir, Int64Mode::Number);
        check_semantics(&typed)
    }

    #[test]
    fn detects_undefined_identifier_with_levenshtein_suggestion() {
        let src = "add = |count| countt + 1\n";
        let diags = analyze(src);
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("undefined identifier `countt`"));
        assert_eq!(diags[0].hint.as_deref(), Some("did you mean `count`?"));
        let formatted = diags[0].format_with_source("Demo.roc", src);
        assert!(formatted.contains("semantic error: undefined identifier `countt`"));
        assert!(formatted.contains("help: did you mean `count`?"));
        assert!(formatted.contains("^^^^^^"));
    }

    #[test]
    fn detects_duplicate_record_field_and_arity_mismatch() {
        let src = "\
pair = |a, b| { x: a, x: b }
bad = pair(1)
";
        let diags = analyze(src);
        assert_eq!(diags.len(), 2, "{diags:?}");
        assert!(diags.iter().any(|d| d.message.contains("duplicate field `x`")));
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("expects 2 argument(s), found 1"))
        );
    }

    #[test]
    fn valid_roc_module_produces_zero_diagnostics() {
        let src = "\
Counter :: { count : I64 } .{
    inc = |m| { ..m, count: m.count + 1 }
}
expect Counter.inc({ count: 1 }).count == 2
";
        assert!(analyze(src).is_empty());
    }

    #[test]
    fn detects_unknown_record_field_typo_with_suggestion_and_unreachable_match_arms() {
        let src = "\
Model : { symbol : Str, price : F64 }
read_sym : Model -> Str
read_sym = |m| m.symbl

classify = |s| match s {
    \"BUY\" => 1
    \"BUY\" => 2
    _ => 0
    \"SELL\" => 3
}
";
        let diags = analyze(src);
        assert_eq!(diags.len(), 3, "{diags:?}");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("unknown field `symbl`")
                    && d.hint.as_deref() == Some("did you mean `symbol`?"))
        );
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("duplicate match arm pattern `\"BUY\"`"))
        );
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("unreachable match arm after catch-all"))
        );
    }

    fn analyze_with_imports(
        module_name: &str,
        src: &str,
        imports: &BTreeMap<String, crate::ModuleInterface>,
    ) -> (TypedModule, Vec<SemanticDiagnostic>) {
        let ast = parse_module(src).expect("parse");
        let cfg = ProjectConfig::default();
        let hir = lower_module(module_name.to_owned(), &ast, &cfg).expect("lower");
        let typed = crate::typecheck_module_with_imports(hir, Int64Mode::Number, imports);
        let diags = check_semantics(&typed);
        (typed, diags)
    }

    #[test]
    fn enforces_closed_records_tag_unions_phantoms_and_opaque_encapsulation_cross_module() {
        let service_src = r"
module [Service, Http, GrpcFlight, UsdtProvider, HttpConfig, http, grpc_flight, calls_grpc, backed_by]

Http := {}
GrpcFlight := {}
UsdtProvider : [RocFlow, DqMedia, PorticoCompute]

HttpConfig : {
    name : Str,
    port : U16,
    usdt : List(UsdtProvider),
}

Service(proto) := { name : Str, port : U16 }.{
    http : HttpConfig -> Service(Http)
    http = |cfg| Service.({ name: cfg.name, port: cfg.port })

    grpc_flight : { name : Str, port : U16 } -> Service(GrpcFlight)
    grpc_flight = |cfg| Service.({ name: cfg.name, port: cfg.port })

    calls_grpc : Service(proto), Service(GrpcFlight) -> Service(proto)
    calls_grpc = |svc, _worker| svc

    backed_by : Str, Service(Http) -> Str
    backed_by = |slice_id, _svc| slice_id
}
";
        let empty = BTreeMap::new();
        let (service_typed, service_diags) = analyze_with_imports("Service", service_src, &empty);
        assert!(
            service_diags.is_empty(),
            "Service module should have zero diagnostics, got: {service_diags:?}"
        );

        let mut imports = BTreeMap::new();
        imports.insert("Service".to_owned(), service_typed.export_interface());

        // 1. Valid cross-module phantom-typed pipeline using `|>`
        let valid_src = r#"
module [ok_slice]
import Service

worker : Service.Service(Service.GrpcFlight)
worker = Service.grpc_flight({ name: "dq-worker", port: 50051 })

ctrl : Service.Service(Service.Http)
ctrl =
    Service.http({ name: "dq-control", port: 4045, usdt: [RocFlow, DqMedia] })
    |> Service.calls_grpc(worker)

ok_slice : Str
ok_slice = Service.backed_by("data_quality", ctrl)
"#;
        let (_, valid_diags) = analyze_with_imports("ValidComponent", valid_src, &imports);
        assert!(
            valid_diags.is_empty(),
            "Valid component should have zero diagnostics, got: {valid_diags:?}"
        );

        // 2. Compile-fail: misspelled field, wrong primitive type, missing field, bad tag variant
        let bad_record_src = r#"
module [bad]
import Service

bad = Service.http({ nme: "dq", port: "4045", usdt: [RocFlow, BadProbe] })
"#;
        let (_, bad_rec_diags) = analyze_with_imports("BadRec", bad_record_src, &imports);
        assert!(
            bad_rec_diags
                .iter()
                .any(|d| d.message.contains("unknown field `nme`") && d.hint.as_deref() == Some("did you mean `name`?")),
            "{bad_rec_diags:?}"
        );
        assert!(
            bad_rec_diags
                .iter()
                .any(|d| d.message.contains("missing required field `name`")),
            "{bad_rec_diags:?}"
        );
        assert!(
            bad_rec_diags
                .iter()
                .any(|d| d.message.contains("expected `U16`, found `Str`")),
            "{bad_rec_diags:?}"
        );
        assert!(
            bad_rec_diags
                .iter()
                .any(|d| d.message.contains("unknown tag `BadProbe`")),
            "{bad_rec_diags:?}"
        );

        // 3. Compile-fail: phantom protocol mismatch (Http passed where GrpcFlight required, and vice versa)
        let bad_phantom_src = r#"
module [bad_slice, bad_call]
import Service

worker = Service.grpc_flight({ name: "dq-worker", port: 50051 })
ctrl = Service.http({ name: "dq-control", port: 4045, usdt: [RocFlow] })

bad_slice = Service.backed_by("data_quality", worker)
bad_call = ctrl |> Service.calls_grpc(ctrl)
"#;
        let (_, bad_phantom_diags) = analyze_with_imports("BadPhantom", bad_phantom_src, &imports);
        assert!(
            bad_phantom_diags
                .iter()
                .any(|d| d.message.contains("expected `Service.Service(Service.Http)`")
                    && d.message.contains("Service.GrpcFlight")),
            "{bad_phantom_diags:?}"
        );
        assert!(
            bad_phantom_diags
                .iter()
                .any(|d| d.message.contains("expected `Service.Service(Service.GrpcFlight)`")
                    && d.message.contains("Service.Http")),
            "{bad_phantom_diags:?}"
        );

        // 4. Compile-fail: forging an opaque type outside its defining module
        let bad_opaque_src = r#"
module [forged]
import Service

forged = Service.({ name: "forged", port: 80 })
"#;
        let (_, bad_opaque_diags) = analyze_with_imports("BadOpaque", bad_opaque_src, &imports);
        assert!(
            bad_opaque_diags.iter().any(|d| {
                d.message
                    .contains("cannot construct opaque type `Service` outside its defining module `Service`")
            }),
            "{bad_opaque_diags:?}"
        );
    }

    #[test]
    fn open_tag_unions_allow_extra_tags_while_checking_known_payloads() {
        let src = r"
module [extra, bad_payload]

extra : [Ready(Str), ..]
extra = Timeout(42)

bad_payload : [Ready(Str), ..]
bad_payload = Ready(123)
";
        let diags = analyze(src);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].message.contains("expected `Str`, found `Int`"));
    }
}
