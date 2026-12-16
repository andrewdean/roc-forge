use std::collections::{BTreeMap, BTreeSet};

use roc_forge_hir::{HirBinding, HirTypeModule, ResolvedImport};
use roc_forge_syntax::ast::{Block, Expr, ListRest, Pattern, Stmt, StringPart};
use roc_forge_syntax::span::{Span, Spanned};

use crate::infer::{TypeEnv, TypedModule, bind_pattern_types};
use crate::ty::Ty;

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
        .map(|s| (*s).to_owned())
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
        "Ui", "dbg", "crash", "inspect", "echo!",
    ]
}

struct Checker<'a> {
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
            Pattern::NominalUnwrap { inner, .. } => self.bind_pattern(&inner.node),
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

    fn check_binding(&mut self, binding: &HirBinding) {
        // If this binding has a function type annotation and lambda value, seed param types!
        if let (Some(ann), Expr::Lambda { params, body }) =
            (&binding.annotation, &binding.value.node)
            && let Ty::Fn {
                params: param_tys, ..
            } = self.env.resolve_alias(&Ty::from_ast(&ann.node))
        {
            self.push_scope();
            for (idx, p) in params.iter().enumerate() {
                self.bind_pattern(&p.node);
                if let Some(pty) = param_tys.get(idx) {
                    let mut bound = BTreeMap::new();
                    bind_pattern_types(p, pty, &mut bound);
                    for (k, v) in bound {
                        self.define_type(k, v);
                    }
                }
            }
            self.check_expr(body);
            self.pop_scope();
            return;
        }
        self.check_expr(&binding.value);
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
                    bind_pattern_types(pattern, &inferred, &mut bound);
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
            Expr::NominalWrap { inner, .. } | Expr::Try(inner) | Expr::Return(inner) => {
                self.check_expr(inner);
            }
            Expr::List(items) | Expr::Tuple(items) => {
                for item in items {
                    self.check_expr(item);
                }
            }
            Expr::Record { spread, fields } => {
                if let Some(sp) = spread {
                    self.check_expr(sp);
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
            Expr::MethodCall { receiver, args, .. } => {
                self.check_expr(receiver);
                for a in args {
                    self.check_expr(a);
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
}
