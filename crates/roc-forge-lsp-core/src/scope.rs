//! Lexical scope resolution and structural type inference for `roc-forge-lsp-core`.
//!
//! Powers:
//! - Go-to-Definition on lambda parameters (`|cfg|`, `|{ a, b }|`), local `let`/`var` bindings,
//!   `match` arm pattern bindings, and `for` loop variables.
//! - Hover type signatures for local parameters and bindings (including open-record inference
//!   for unannotated record parameters like `build_wap_flow = |cfg| { ... cfg.dialect ... }`).
//! - Smart parameter template generation for the VS Code Flow & Procedure Runner (`Detect Params`).

use std::collections::BTreeMap;

use roc_forge_syntax::ast::{
    BinaryOp, Block, Expr, ModuleFile, Pattern, Stmt, StringPart, TopLevelItem, TypeExpr, UnaryOp,
};
use roc_forge_syntax::span::{BytePos, Span, Spanned};
use roc_forge_types::TypedModule;

/// Classification of a resolved lexical binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingKind {
    Param { owner: String },
    LocalLet,
    LocalVar,
    MatchPat,
    ForPat,
}

impl BindingKind {
    /// Human-readable label shown in hover cards.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Param { owner } => format!("parameter of `{owner}`"),
            Self::LocalLet => "local binding".to_owned(),
            Self::LocalVar => "local variable".to_owned(),
            Self::MatchPat => "pattern binding".to_owned(),
            Self::ForPat => "loop variable".to_owned(),
        }
    }
}

/// Resolved lexical binding in scope at a cursor position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinding {
    pub name: String,
    pub kind: BindingKind,
    pub def_span: Span,
    pub scope_span: Span,
    pub ty_display: String,
    pub fields: BTreeMap<String, String>,
}

/// Inferred parameter metadata for a top-level function / flow / procedure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferredParam {
    pub name: String,
    pub ty_display: String,
    pub fields: BTreeMap<String, String>,
    pub is_list_like: bool,
}

#[derive(Debug, Clone)]
struct ScopeEntry {
    name: String,
    kind: BindingKind,
    def_span: Span,
    scope_span: Span,
    ty_display: String,
    fields: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
struct UsageSummary {
    direct_ty: Option<String>,
    fields: BTreeMap<String, String>,
}

impl UsageSummary {
    fn note_direct(&mut self, ty: &str) {
        if self.direct_ty.is_none() || self.direct_ty.as_deref() == Some("_") {
            self.direct_ty = Some(ty.to_owned());
        }
    }

    fn note_field(&mut self, field: &str, ty: &str) {
        let entry = self
            .fields
            .entry(field.to_owned())
            .or_insert_with(|| "_".to_owned());
        if entry == "_" && ty != "_" {
            ty.clone_into(entry);
        }
    }

    fn format_type(&self) -> String {
        if self.fields.is_empty() {
            self.direct_ty.clone().unwrap_or_else(|| "_".to_owned())
        } else {
            let parts: Vec<String> = self
                .fields
                .iter()
                .map(|(k, v)| format!("{k} : {v}"))
                .collect();
            if parts.len() <= 3 {
                format!("{{ {}, .. }}", parts.join(", "))
            } else {
                format!("{{\n    {},\n    ..\n}}", parts.join(",\n    "))
            }
        }
    }
}

/// Resolves the innermost local lexical binding (parameter, `let`, `var`, `match` pattern, `for` var)
/// named `ident` visible at `byte_pos`.
#[must_use]
pub fn resolve_local_binding(
    module: &ModuleFile,
    typed: Option<&TypedModule>,
    byte_pos: BytePos,
    ident: &str,
) -> Option<ResolvedBinding> {
    let annotations = collect_type_annotations(module);
    let mut env: Vec<ScopeEntry> = Vec::new();

    for item in &module.items {
        if !span_contains(item.span, byte_pos) {
            continue;
        }
        match &item.node {
            TopLevelItem::ValueDef { name, value } => {
                let annotated_params = annotations
                    .get(name.as_str())
                    .map(|t| extract_fn_param_type_exprs(&t.node))
                    .unwrap_or_default();
                collect_scopes_in_expr(
                    value,
                    byte_pos,
                    name,
                    &annotated_params,
                    typed,
                    &mut env,
                );
            }
            TopLevelItem::TypeModule(tm) => {
                for member in &tm.members {
                    if !span_contains(member.span, byte_pos) {
                        continue;
                    }
                    if let TopLevelItem::ValueDef { name, value } = &member.node {
                        let owner = format!("{}.{name}", tm.name);
                        collect_scopes_in_expr(value, byte_pos, &owner, &[], typed, &mut env);
                    }
                }
            }
            TopLevelItem::Expect(expr) => {
                collect_scopes_in_expr(expr, byte_pos, "expect", &[], typed, &mut env);
            }
            TopLevelItem::TypeAlias(_) | TopLevelItem::TypeAnnotation { .. } => {}
        }
    }

    env.into_iter().rev().find(|e| e.name == ident).map(|e| ResolvedBinding {
        name: e.name,
        kind: e.kind,
        def_span: e.def_span,
        scope_span: e.scope_span,
        ty_display: e.ty_display,
        fields: e.fields,
    })
}

/// Infers all top-level entrypoints and their parameter structures (including structural record fields).
#[must_use]
pub fn infer_all_entrypoints(module: &ModuleFile) -> Vec<(String, Vec<InferredParam>)> {
    let annotations = collect_type_annotations(module);
    module
        .items
        .iter()
        .filter_map(|item| match &item.node {
            TopLevelItem::ValueDef { name, value } => {
                let ann_params = annotations
                    .get(name.as_str())
                    .map(|t| extract_fn_param_type_exprs(&t.node))
                    .unwrap_or_default();
                let params = match &value.node {
                    Expr::Lambda { params, body } => params
                        .iter()
                        .enumerate()
                        .map(|(idx, pat)| {
                            infer_lambda_param(pat, idx, body, ann_params.get(idx).copied())
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Some((name.clone(), params))
            }
            _ => None,
        })
        .collect()
}

/// Detects whether `fn_name` returns a `Flow` DAG and infers the fields expected on the
/// Flow's entry input payload (`Flow.run(flow, input)`).
#[must_use]
pub fn infer_flow_input_fields(
    module: &ModuleFile,
    fn_name: &str,
) -> (bool, BTreeMap<String, String>) {
    for item in &module.items {
        if let TopLevelItem::ValueDef { name, value } = &item.node
            && name == fn_name
        {
            let body = match &value.node {
                Expr::Lambda { body, .. } => &body.node,
                other => other,
            };
            let mut is_flow = false;
            let mut usage = UsageSummary::default();
            collect_entry_flow_input_usage(body, &mut is_flow, &mut usage);
            return (is_flow, usage.fields);
        }
    }
    (false, BTreeMap::new())
}

fn collect_entry_flow_input_usage(expr: &Expr, is_flow: &mut bool, out: &mut UsageSummary) {
    match expr {
        Expr::Call { callee, args } => {
            if let Expr::Qualified { path, member } = &callee.node
                && path.last().map(String::as_str) == Some("Flow")
            {
                *is_flow = true;
                match member.as_str() {
                    "step" | "step_with_comp" => {
                        // First step directly after `Flow.start(...)`: arg0 is `Flow.start(...)`, arg2 is handler `|inp| ...`
                        if let Some(prev) = args.first()
                            && is_flow_start(&prev.node)
                            && let Some(handler) = args.get(2)
                        {
                            analyze_first_lambda_param(&handler.node, out);
                        }
                    }
                    "fan_out" => {
                        // First fan_out directly after `Flow.start(...)`: inspect every `Flow.branch(_, |inp| ...)`!
                        if let Some(prev) = args.first()
                            && is_flow_start(&prev.node)
                            && let Some(branches_arg) = args.get(1)
                            && let Expr::List(branches) = &branches_arg.node
                        {
                            for b in branches {
                                if let Expr::Call {
                                    callee: b_callee,
                                    args: b_args,
                                } = &b.node
                                    && let Expr::Qualified {
                                        path: bp,
                                        member: bm,
                                    } = &b_callee.node
                                    && bp.last().map(String::as_str) == Some("Flow")
                                    && bm == "branch"
                                    && let Some(handler) = b_args.get(1)
                                {
                                    analyze_first_lambda_param(&handler.node, out);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            collect_entry_flow_input_usage(&callee.node, is_flow, out);
            for a in args {
                collect_entry_flow_input_usage(&a.node, is_flow, out);
            }
        }
        Expr::Block(block) => {
            for s in &block.stmts {
                match &s.node {
                    Stmt::Let { value, .. }
                    | Stmt::VarDecl { value, .. }
                    | Stmt::VarAssign { value, .. }
                    | Stmt::Return(value)
                    | Stmt::Expr(value) => collect_entry_flow_input_usage(&value.node, is_flow, out),
                    _ => {}
                }
            }
            if let Some(tail) = &block.tail {
                collect_entry_flow_input_usage(&tail.node, is_flow, out);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_entry_flow_input_usage(&then_branch.node, is_flow, out);
            if let Some(el) = else_branch {
                collect_entry_flow_input_usage(&el.node, is_flow, out);
            }
        }
        _ => {}
    }
}

fn is_flow_start(expr: &Expr) -> bool {
    if let Expr::Call { callee, .. } = expr
        && let Expr::Qualified { path, member } = &callee.node
    {
        return path.last().map(String::as_str) == Some("Flow") && member == "start";
    }
    false
}

fn analyze_first_lambda_param(expr: &Expr, out: &mut UsageSummary) {
    if let Expr::Lambda { params, body } = expr
        && let Some(first) = params.first()
    {
        match &first.node {
            Pattern::Ident(p_name) => analyze_param_usage(p_name, &body.node, out),
            Pattern::Record(fields) => {
                for f in fields {
                    let guessed = guess_field_type_from_name(&f.name);
                    out.note_field(&f.name, guessed);
                }
            }
            _ => {}
        }
    }
}

/// Formats a rich hover signature for a top-level value definition (combining explicit annotations,
/// inferred `TypedModule` types, and structural parameter inference).
#[must_use]
pub fn infer_top_level_signature(
    module: &ModuleFile,
    typed: Option<&TypedModule>,
    fn_name: &str,
) -> Option<String> {
    let annotations = collect_type_annotations(module);
    if let Some(ann) = annotations.get(fn_name) {
        return Some(format_type_expr(&ann.node));
    }

    for item in &module.items {
        if let TopLevelItem::ValueDef { name, value } = &item.node
            && name == fn_name
        {
            if let Expr::Lambda { params, body } = &value.node {
                let inferred_params: Vec<String> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let ip = infer_lambda_param(p, i, body, None);
                        if ip.fields.is_empty() {
                            format!("{}: {}", ip.name, ip.ty_display)
                        } else {
                            let fs: Vec<String> = ip
                                .fields
                                .iter()
                                .map(|(k, v)| format!("{k} : {v}"))
                                .collect();
                            format!("{}: {{ {}, .. }}", ip.name, fs.join(", "))
                        }
                    })
                    .collect();
                let ret = infer_expr_type(&body.node, &[]);
                let ret_str = if ret == "_" {
                    typed
                        .and_then(|t| t.env.bindings.get(fn_name))
                        .map_or_else(|| "_".to_owned(), ToString::to_string)
                } else {
                    ret
                };
                return Some(format!("({}) -> {ret_str}", inferred_params.join(", ")));
            }
            let val_ty = infer_expr_type(&value.node, &[]);
            if val_ty != "_" {
                return Some(val_ty);
            }
        }
    }

    typed
        .and_then(|t| t.env.bindings.get(fn_name))
        .map(ToString::to_string)
}

fn infer_lambda_param(
    pat: &Spanned<Pattern>,
    idx: usize,
    body: &Spanned<Expr>,
    ann_ty: Option<&TypeExpr>,
) -> InferredParam {
    match &pat.node {
        Pattern::Record(fields) => {
            let mut field_map = BTreeMap::new();
            for f in fields {
                let mut usage = UsageSummary::default();
                analyze_param_usage(&f.name, &body.node, &mut usage);
                field_map.insert(f.name.clone(), usage.format_type());
            }
            let label = format!(
                "{{{}}}",
                fields
                    .iter()
                    .map(|f| f.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let ty_display = ann_ty.map_or_else(
                || {
                    let parts: Vec<String> = field_map
                        .iter()
                        .map(|(k, v)| format!("{k} : {v}"))
                        .collect();
                    format!("{{ {} }}", parts.join(", "))
                },
                format_type_expr,
            );
            InferredParam {
                name: label,
                ty_display,
                fields: field_map,
                is_list_like: false,
            }
        }
        Pattern::Ident(name) => {
            let mut usage = UsageSummary::default();
            analyze_param_usage(name, &body.node, &mut usage);
            let is_list_like = matches!(name.as_str(), "args" | "_args" | "argv" | "_argv")
                || usage
                    .direct_ty
                    .as_deref()
                    .is_some_and(|t| t.starts_with("List"));
            let ty_display = ann_ty.map_or_else(|| usage.format_type(), format_type_expr);
            InferredParam {
                name: name.clone(),
                ty_display,
                fields: usage.fields,
                is_list_like,
            }
        }
        Pattern::Wildcard => InferredParam {
            name: "_".to_owned(),
            ty_display: ann_ty.map_or_else(|| "_".to_owned(), format_type_expr),
            fields: BTreeMap::new(),
            is_list_like: false,
        },
        Pattern::Unit => InferredParam {
            name: "{}".to_owned(),
            ty_display: "{}".to_owned(),
            fields: BTreeMap::new(),
            is_list_like: false,
        },
        Pattern::As { name, .. } => {
            let mut usage = UsageSummary::default();
            analyze_param_usage(name, &body.node, &mut usage);
            InferredParam {
                name: name.clone(),
                ty_display: ann_ty.map_or_else(|| usage.format_type(), format_type_expr),
                fields: usage.fields,
                is_list_like: false,
            }
        }
        _ => InferredParam {
            name: format!("arg{idx}"),
            ty_display: ann_ty.map_or_else(|| "_".to_owned(), format_type_expr),
            fields: BTreeMap::new(),
            is_list_like: false,
        },
    }
}

fn collect_type_annotations(module: &ModuleFile) -> BTreeMap<&str, &Spanned<TypeExpr>> {
    module
        .items
        .iter()
        .filter_map(|item| match &item.node {
            TopLevelItem::TypeAnnotation { name, ty } => Some((name.as_str(), ty)),
            _ => None,
        })
        .collect()
}

fn extract_fn_param_type_exprs(ty: &TypeExpr) -> Vec<&TypeExpr> {
    match ty {
        TypeExpr::Function { params, .. } => params.iter().map(|p| &p.node).collect(),
        _ => Vec::new(),
    }
}

fn format_type_expr(ty: &TypeExpr) -> String {
    match ty {
        TypeExpr::Named {
            qualifier,
            name,
            args,
        } => {
            let base = if qualifier.is_empty() {
                name.clone()
            } else {
                format!("{}.{name}", qualifier.join("."))
            };
            if args.is_empty() {
                base
            } else {
                let inner: Vec<String> = args.iter().map(|a| format_type_expr(&a.node)).collect();
                format!("{base}({})", inner.join(", "))
            }
        }
        TypeExpr::TypeVar(v) => v.clone(),
        TypeExpr::Record(fields) => {
            let fs: Vec<String> = fields
                .iter()
                .map(|f| format!("{} : {}", f.name, format_type_expr(&f.ty.node)))
                .collect();
            format!("{{ {} }}", fs.join(", "))
        }
        TypeExpr::Tuple(elems) => {
            let es: Vec<String> = elems.iter().map(|e| format_type_expr(&e.node)).collect();
            format!("({})", es.join(", "))
        }
        TypeExpr::TagUnion { tags, open } => {
            let ts: Vec<String> = tags
                .iter()
                .map(|t| {
                    if t.payload.is_empty() {
                        t.name.clone()
                    } else {
                        let ps: Vec<String> =
                            t.payload.iter().map(|p| format_type_expr(&p.node)).collect();
                        format!("{}({})", t.name, ps.join(", "))
                    }
                })
                .collect();
            if *open {
                format!("[{}, ..]", ts.join(", "))
            } else {
                format!("[{}]", ts.join(", "))
            }
        }
        TypeExpr::Function { params, ret } => {
            let ps: Vec<String> = params.iter().map(|p| format_type_expr(&p.node)).collect();
            format!("{} -> {}", ps.join(", "), format_type_expr(&ret.node))
        }
        TypeExpr::Wildcard => "_".to_owned(),
    }
}

#[allow(clippy::too_many_lines)]
fn collect_scopes_in_expr(
    expr: &Spanned<Expr>,
    byte_pos: BytePos,
    owner: &str,
    annotated_params: &[&TypeExpr],
    typed: Option<&TypedModule>,
    env: &mut Vec<ScopeEntry>,
) {
    if !span_contains(expr.span, byte_pos) {
        return;
    }
    match &expr.node {
        Expr::Lambda { params, body } => {
            for (idx, pat) in params.iter().enumerate() {
                let ann = annotated_params.get(idx).copied();
                bind_lambda_pattern(pat, body, expr.span, owner, ann, env);
            }
            collect_scopes_in_expr(body, byte_pos, owner, &[], typed, env);
        }
        Expr::Block(block) => {
            collect_scopes_in_block(block, expr.span, byte_pos, owner, typed, env);
        }
        Expr::Call { callee, args } => {
            collect_scopes_in_expr(callee, byte_pos, owner, &[], typed, env);
            for arg in args {
                collect_scopes_in_expr(arg, byte_pos, owner, &[], typed, env);
            }
        }
        Expr::MethodCall { receiver, args, .. } => {
            collect_scopes_in_expr(receiver, byte_pos, owner, &[], typed, env);
            for arg in args {
                collect_scopes_in_expr(arg, byte_pos, owner, &[], typed, env);
            }
        }
        Expr::FieldAccess { target, .. }
        | Expr::TupleIndex { target, .. } => {
            collect_scopes_in_expr(target, byte_pos, owner, &[], typed, env);
        }
        Expr::NominalWrap { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::Try(inner)
        | Expr::Return(inner) => {
            collect_scopes_in_expr(inner, byte_pos, owner, &[], typed, env);
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_scopes_in_expr(lhs, byte_pos, owner, &[], typed, env);
            collect_scopes_in_expr(rhs, byte_pos, owner, &[], typed, env);
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_scopes_in_expr(cond, byte_pos, owner, &[], typed, env);
            collect_scopes_in_expr(then_branch, byte_pos, owner, &[], typed, env);
            if let Some(el) = else_branch {
                collect_scopes_in_expr(el, byte_pos, owner, &[], typed, env);
            }
        }
        Expr::Match { scrutinee, arms } => {
            collect_scopes_in_expr(scrutinee, byte_pos, owner, &[], typed, env);
            let scrut_ty = infer_expr_type(&scrutinee.node, env);
            for arm in arms {
                let arm_span = arm.pattern.span.merge(arm.body.span);
                if span_contains(arm_span, byte_pos) {
                    bind_pattern_in_scope(
                        &arm.pattern,
                        BindingKind::MatchPat,
                        arm_span,
                        &scrut_ty,
                        Some(&arm.body.node),
                        env,
                    );
                    collect_scopes_in_expr(&arm.body, byte_pos, owner, &[], typed, env);
                }
            }
        }
        Expr::List(items) | Expr::Tuple(items) => {
            for it in items {
                collect_scopes_in_expr(it, byte_pos, owner, &[], typed, env);
            }
        }
        Expr::Record { spread, fields } => {
            if let Some(sp) = spread {
                collect_scopes_in_expr(sp, byte_pos, owner, &[], typed, env);
            }
            for f in fields {
                collect_scopes_in_expr(&f.value, byte_pos, owner, &[], typed, env);
            }
        }
        Expr::String(parts) => {
            for p in parts {
                if let StringPart::Interp(inner) = p {
                    collect_scopes_in_expr(inner, byte_pos, owner, &[], typed, env);
                }
            }
        }
        Expr::Int { .. }
        | Expr::Float { .. }
        | Expr::Bool(_)
        | Expr::Ident(_)
        | Expr::VarIdent(_)
        | Expr::Tag(_)
        | Expr::Qualified { .. }
        | Expr::Break => {}
    }
}

fn collect_scopes_in_block(
    block: &Block,
    block_span: Span,
    byte_pos: BytePos,
    owner: &str,
    typed: Option<&TypedModule>,
    env: &mut Vec<ScopeEntry>,
) {
    for stmt in &block.stmts {
        if stmt.span.start > byte_pos {
            break;
        }
        match &stmt.node {
            Stmt::Let { pattern, value } => {
                if span_contains(value.span, byte_pos) {
                    collect_scopes_in_expr(value, byte_pos, owner, &[], typed, env);
                    return;
                }
                let rhs_ty = infer_expr_type(&value.node, env);
                let rhs_fields = extract_record_fields_from_expr(&value.node, env);
                bind_let_pattern(pattern, block_span, &rhs_ty, &rhs_fields, env);
            }
            Stmt::VarDecl { name, value } => {
                if span_contains(value.span, byte_pos) {
                    collect_scopes_in_expr(value, byte_pos, owner, &[], typed, env);
                    return;
                }
                let rhs_ty = infer_expr_type(&value.node, env);
                let rhs_fields = extract_record_fields_from_expr(&value.node, env);
                env.push(ScopeEntry {
                    name: name.clone(),
                    kind: BindingKind::LocalVar,
                    def_span: stmt.span,
                    scope_span: block_span,
                    ty_display: rhs_ty,
                    fields: rhs_fields,
                });
            }
            Stmt::VarAssign { value, .. }
            | Stmt::Return(value)
            | Stmt::Expr(value) => {
                if span_contains(value.span, byte_pos) {
                    collect_scopes_in_expr(value, byte_pos, owner, &[], typed, env);
                    return;
                }
            }
            Stmt::For {
                pattern,
                iter,
                body,
            } => {
                if span_contains(iter.span, byte_pos) {
                    collect_scopes_in_expr(iter, byte_pos, owner, &[], typed, env);
                    return;
                }
                if span_contains(stmt.span, byte_pos) {
                    bind_pattern_in_scope(
                        pattern,
                        BindingKind::ForPat,
                        stmt.span,
                        "_",
                        None,
                        env,
                    );
                    collect_scopes_in_block(body, stmt.span, byte_pos, owner, typed, env);
                    return;
                }
            }
            Stmt::While { cond, body } => {
                if span_contains(cond.span, byte_pos) {
                    collect_scopes_in_expr(cond, byte_pos, owner, &[], typed, env);
                    return;
                }
                if span_contains(stmt.span, byte_pos) {
                    collect_scopes_in_block(body, stmt.span, byte_pos, owner, typed, env);
                    return;
                }
            }
            Stmt::Break => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_scopes_in_expr(tail, byte_pos, owner, &[], typed, env);
    }
}

fn bind_lambda_pattern(
    pat: &Spanned<Pattern>,
    body: &Spanned<Expr>,
    scope_span: Span,
    owner: &str,
    ann_ty: Option<&TypeExpr>,
    env: &mut Vec<ScopeEntry>,
) {
    let kind = BindingKind::Param {
        owner: owner.to_owned(),
    };
    match &pat.node {
        Pattern::Ident(name) => {
            let mut usage = UsageSummary::default();
            analyze_param_usage(name, &body.node, &mut usage);
            let ty_display = ann_ty.map_or_else(|| usage.format_type(), format_type_expr);
            env.push(ScopeEntry {
                name: name.clone(),
                kind,
                def_span: pat.span,
                scope_span,
                ty_display,
                fields: usage.fields,
            });
        }
        Pattern::Record(fields) => {
            for f in fields {
                let target_name = f
                    .pattern
                    .as_ref()
                    .and_then(|p| match &p.node {
                        Pattern::Ident(n) => Some(n.as_str()),
                        _ => None,
                    })
                    .unwrap_or(f.name.as_str());
                let def_span = f.pattern.as_ref().map_or(pat.span, |p| p.span);
                let mut usage = UsageSummary::default();
                analyze_param_usage(target_name, &body.node, &mut usage);
                env.push(ScopeEntry {
                    name: target_name.to_owned(),
                    kind: kind.clone(),
                    def_span,
                    scope_span,
                    ty_display: usage.format_type(),
                    fields: usage.fields,
                });
            }
        }
        Pattern::As { pattern, name } => {
            let mut usage = UsageSummary::default();
            analyze_param_usage(name, &body.node, &mut usage);
            env.push(ScopeEntry {
                name: name.clone(),
                kind: kind.clone(),
                def_span: pat.span,
                scope_span,
                ty_display: ann_ty.map_or_else(|| usage.format_type(), format_type_expr),
                fields: usage.fields,
            });
            bind_lambda_pattern(pattern, body, scope_span, owner, None, env);
        }
        Pattern::Tuple(elems) => {
            for e in elems {
                bind_lambda_pattern(e, body, scope_span, owner, None, env);
            }
        }
        _ => {}
    }
}

fn bind_let_pattern(
    pat: &Spanned<Pattern>,
    scope_span: Span,
    rhs_ty: &str,
    rhs_fields: &BTreeMap<String, String>,
    env: &mut Vec<ScopeEntry>,
) {
    match &pat.node {
        Pattern::Ident(name) => {
            env.push(ScopeEntry {
                name: name.clone(),
                kind: BindingKind::LocalLet,
                def_span: pat.span,
                scope_span,
                ty_display: rhs_ty.to_owned(),
                fields: rhs_fields.clone(),
            });
        }
        Pattern::Record(fields) => {
            for f in fields {
                let field_ty = rhs_fields
                    .get(&f.name)
                    .cloned()
                    .unwrap_or_else(|| "_".to_owned());
                let target_name = f
                    .pattern
                    .as_ref()
                    .and_then(|p| match &p.node {
                        Pattern::Ident(n) => Some(n.as_str()),
                        _ => None,
                    })
                    .unwrap_or(f.name.as_str());
                let def_span = f.pattern.as_ref().map_or(pat.span, |p| p.span);
                env.push(ScopeEntry {
                    name: target_name.to_owned(),
                    kind: BindingKind::LocalLet,
                    def_span,
                    scope_span,
                    ty_display: field_ty,
                    fields: BTreeMap::new(),
                });
            }
        }
        Pattern::Tuple(elems) => {
            for e in elems {
                bind_let_pattern(e, scope_span, "_", &BTreeMap::new(), env);
            }
        }
        _ => {}
    }
}

fn bind_pattern_in_scope(
    pat: &Spanned<Pattern>,
    kind: BindingKind,
    scope_span: Span,
    hint_ty: &str,
    usage_body: Option<&Expr>,
    env: &mut Vec<ScopeEntry>,
) {
    match &pat.node {
        Pattern::Ident(name) => {
            let mut usage = UsageSummary::default();
            if let Some(b) = usage_body {
                analyze_param_usage(name, b, &mut usage);
            }
            let ty_display = if !usage.fields.is_empty() {
                usage.format_type()
            } else if hint_ty != "_" {
                hint_ty.to_owned()
            } else {
                usage.format_type()
            };
            env.push(ScopeEntry {
                name: name.clone(),
                kind,
                def_span: pat.span,
                scope_span,
                ty_display,
                fields: usage.fields,
            });
        }
        Pattern::Tag { name, args, .. } => {
            let inner_hint = match name.as_str() {
                "Ok" => extract_try_ok_type(hint_ty),
                "Err" => extract_try_err_type(hint_ty),
                "Some" => extract_option_inner_type(hint_ty),
                _ => "_",
            };
            for a in args {
                bind_pattern_in_scope(a, kind.clone(), scope_span, inner_hint, usage_body, env);
            }
        }
        Pattern::Tuple(elems) => {
            for e in elems {
                bind_pattern_in_scope(e, kind.clone(), scope_span, "_", usage_body, env);
            }
        }
        Pattern::Record(fields) => {
            for f in fields {
                let target_name = f
                    .pattern
                    .as_ref()
                    .and_then(|p| match &p.node {
                        Pattern::Ident(n) => Some(n.as_str()),
                        _ => None,
                    })
                    .unwrap_or(f.name.as_str());
                let def_span = f.pattern.as_ref().map_or(pat.span, |p| p.span);
                env.push(ScopeEntry {
                    name: target_name.to_owned(),
                    kind: kind.clone(),
                    def_span,
                    scope_span,
                    ty_display: "_".to_owned(),
                    fields: BTreeMap::new(),
                });
            }
        }
        Pattern::As { pattern, name } => {
            env.push(ScopeEntry {
                name: name.clone(),
                kind: kind.clone(),
                def_span: pat.span,
                scope_span,
                ty_display: hint_ty.to_owned(),
                fields: BTreeMap::new(),
            });
            bind_pattern_in_scope(pattern, kind, scope_span, hint_ty, usage_body, env);
        }
        _ => {}
    }
}

fn extract_try_ok_type(ty: &str) -> &str {
    ty.strip_prefix("Try(")
        .and_then(|rest| rest.split(',').next())
        .map_or("_", str::trim)
}

fn extract_try_err_type(ty: &str) -> &str {
    ty.strip_prefix("Try(")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|rest| rest.rsplit(',').next())
        .map_or("_", str::trim)
}

fn extract_option_inner_type(ty: &str) -> &str {
    ty.strip_prefix("Option(")
        .and_then(|rest| rest.strip_suffix(')'))
        .map_or("_", str::trim)
}

fn extract_record_fields_from_expr(expr: &Expr, env: &[ScopeEntry]) -> BTreeMap<String, String> {
    match expr {
        Expr::Record { fields, .. } => fields
            .iter()
            .map(|f| (f.name.clone(), infer_expr_type(&f.value.node, env)))
            .collect(),
        Expr::Ident(name) => env
            .iter()
            .rev()
            .find(|e| e.name == *name)
            .map(|e| e.fields.clone())
            .unwrap_or_default(),
        _ => BTreeMap::new(),
    }
}

fn infer_expr_type(expr: &Expr, env: &[ScopeEntry]) -> String {
    match expr {
        Expr::Int { .. } => "I64".to_owned(),
        Expr::Float { .. } => "F64".to_owned(),
        Expr::Bool(_) => "Bool".to_owned(),
        Expr::String(_) => "Str".to_owned(),
        Expr::List(items) => {
            let elem = items
                .first()
                .map_or_else(|| "_".to_owned(), |e| infer_expr_type(&e.node, env));
            format!("List({elem})")
        }
        Expr::Tuple(items) => {
            let es: Vec<String> = items
                .iter()
                .map(|e| infer_expr_type(&e.node, env))
                .collect();
            format!("({})", es.join(", "))
        }
        Expr::Record { fields, .. } => {
            if fields.is_empty() {
                "{}".to_owned()
            } else {
                let fs: Vec<String> = fields
                    .iter()
                    .map(|f| format!("{} : {}", f.name, infer_expr_type(&f.value.node, env)))
                    .collect();
                if fs.len() <= 3 {
                    format!("{{ {} }}", fs.join(", "))
                } else {
                    format!("{{\n    {}\n}}", fs.join(",\n    "))
                }
            }
        }
        Expr::Ident(name) => env
            .iter()
            .rev()
            .find(|e| e.name == *name)
            .map_or_else(|| "_".to_owned(), |e| e.ty_display.clone()),
        Expr::FieldAccess { target, field } => {
            if let Expr::Ident(base) = &target.node
                && let Some(entry) = env.iter().rev().find(|e| e.name == *base)
                && let Some(ft) = entry.fields.get(field)
            {
                return ft.clone();
            }
            "_".to_owned()
        }
        Expr::Call { callee, args } => infer_call_return_type(&callee.node, args, env),
        Expr::Unary { op, .. } => match op {
            UnaryOp::Not => "Bool".to_owned(),
            UnaryOp::Neg => "Num".to_owned(),
        },
        Expr::Binary { op, lhs, rhs } => match op {
            BinaryOp::Or
            | BinaryOp::And
            | BinaryOp::Eq
            | BinaryOp::Neq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq => "Bool".to_owned(),
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::IntDiv
            | BinaryOp::Rem => {
                let lt = infer_expr_type(&lhs.node, env);
                let rt = infer_expr_type(&rhs.node, env);
                if lt == "F64" || rt == "F64" {
                    "F64".to_owned()
                } else if lt == "I64" || rt == "I64" {
                    "I64".to_owned()
                } else {
                    "Num".to_owned()
                }
            }
        },
        Expr::Block(block) => block
            .tail
            .as_ref()
            .map_or_else(|| "{}".to_owned(), |t| infer_expr_type(&t.node, env)),
        Expr::If { then_branch, .. } => infer_expr_type(&then_branch.node, env),
        Expr::Match { arms, .. } => arms
            .first()
            .map_or_else(|| "_".to_owned(), |a| infer_expr_type(&a.body.node, env)),
        _ => "_".to_owned(),
    }
}

fn infer_call_return_type(callee: &Expr, args: &[Spanned<Expr>], env: &[ScopeEntry]) -> String {
    match callee {
        Expr::Qualified { path, member } => {
            let module = path.last().map_or("", String::as_str);
            match (module, member.as_str()) {
                ("Str", "contains" | "starts_with" | "ends_with" | "is_empty")
                | ("List", "is_empty" | "any" | "all") => "Bool".to_owned(),
                ("Str", "len" | "count_utf8_bytes") | ("List", "len") => "U64".to_owned(),
                ("Str", _) | ("DqSql", "bitemporal_invariants") => "Str".to_owned(),
                ("Sql", "query" | "raw" | "bind") => "SqlQuery".to_owned(),
                ("Sql", "compile") => "Try(CompiledSql, Str)".to_owned(),
                ("Sql", "date" | "str" | "f64" | "i64" | "bool") => "SqlParam".to_owned(),
                (
                    "Flow",
                    "start" | "step" | "step_with_comp" | "fan_out" | "join" | "gate"
                    | "hitl_gate" | "sql_step",
                ) => "Flow".to_owned(),
                ("Flow", "to_mermaid") | ("DqSql", "compile_fused") => "Try(Str, Str)".to_owned(),
                ("Flow", "run") => "FlowRunOutcome".to_owned(),
                ("Model", "define") => "SqlModel".to_owned(),
                _ => "_".to_owned(),
            }
        }
        Expr::Tag(tag) => match tag.as_str() {
            "Ok" => {
                let inner = args
                    .first()
                    .map_or_else(|| "_".to_owned(), |a| infer_expr_type(&a.node, env));
                format!("Try({inner}, _)")
            }
            "Err" => {
                let inner = args
                    .first()
                    .map_or_else(|| "_".to_owned(), |a| infer_expr_type(&a.node, env));
                format!("Try(_, {inner})")
            }
            "Some" => {
                let inner = args
                    .first()
                    .map_or_else(|| "_".to_owned(), |a| infer_expr_type(&a.node, env));
                format!("Option({inner})")
            }
            _ => tag.clone(),
        },
        _ => "_".to_owned(),
    }
}

/// Walks an expression tree and records every structural field access & type constraint on `target_name`
/// (stopping whenever `target_name` is shadowed by an inner binding).
#[allow(clippy::too_many_lines)]
fn analyze_param_usage(target_name: &str, expr: &Expr, out: &mut UsageSummary) {
    match expr {
        Expr::FieldAccess { target, field } => {
            if let Expr::Ident(name) = &target.node
                && name == target_name
            {
                let guessed = guess_field_type_from_name(field);
                out.note_field(field, guessed);
            }
            analyze_param_usage(target_name, &target.node, out);
        }
        Expr::Call { callee, args } => {
            if let Expr::Qualified { path, member } = &callee.node {
                let module = path.last().map_or("", String::as_str);
                for (i, arg) in args.iter().enumerate() {
                    if let Some(expected) = expected_arg_type(module, member, i) {
                        apply_expected_type(target_name, &arg.node, expected, out);
                    }
                }
            }
            analyze_param_usage(target_name, &callee.node, out);
            for arg in args {
                analyze_param_usage(target_name, &arg.node, out);
            }
        }
        Expr::MethodCall {
            receiver,
            method,
            args,
        } => {
            if matches!(method.as_str(), "map" | "filter" | "len" | "join") {
                apply_expected_type(target_name, &receiver.node, "List(_)", out);
            }
            analyze_param_usage(target_name, &receiver.node, out);
            for arg in args {
                analyze_param_usage(target_name, &arg.node, out);
            }
        }
        Expr::Lambda { params, body } => {
            if !params.iter().any(|p| pattern_binds(&p.node, target_name)) {
                analyze_param_usage(target_name, &body.node, out);
            }
        }
        Expr::Block(block) => {
            for stmt in &block.stmts {
                match &stmt.node {
                    Stmt::Let { pattern, value } => {
                        analyze_param_usage(target_name, &value.node, out);
                        if pattern_binds(&pattern.node, target_name) {
                            return;
                        }
                    }
                    Stmt::VarDecl { name, value } => {
                        analyze_param_usage(target_name, &value.node, out);
                        if name == target_name {
                            return;
                        }
                    }
                    Stmt::VarAssign { value, .. }
                    | Stmt::Return(value)
                    | Stmt::Expr(value) => {
                        analyze_param_usage(target_name, &value.node, out);
                    }
                    Stmt::For {
                        pattern,
                        iter,
                        body,
                    } => {
                        apply_expected_type(target_name, &iter.node, "List(_)", out);
                        analyze_param_usage(target_name, &iter.node, out);
                        if !pattern_binds(&pattern.node, target_name) {
                            analyze_param_usage_in_block(target_name, body, out);
                        }
                    }
                    Stmt::While { cond, body } => {
                        apply_expected_type(target_name, &cond.node, "Bool", out);
                        analyze_param_usage(target_name, &cond.node, out);
                        analyze_param_usage_in_block(target_name, body, out);
                    }
                    Stmt::Break => {}
                }
            }
            if let Some(tail) = &block.tail {
                analyze_param_usage(target_name, &tail.node, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            apply_expected_type(target_name, &cond.node, "Bool", out);
            analyze_param_usage(target_name, &cond.node, out);
            analyze_param_usage(target_name, &then_branch.node, out);
            if let Some(el) = else_branch {
                analyze_param_usage(target_name, &el.node, out);
            }
        }
        Expr::Match { scrutinee, arms } => {
            analyze_param_usage(target_name, &scrutinee.node, out);
            for arm in arms {
                if !pattern_binds(&arm.pattern.node, target_name) {
                    analyze_param_usage(target_name, &arm.body.node, out);
                }
            }
        }
        Expr::Binary { op, lhs, rhs } => {
            match op {
                BinaryOp::And | BinaryOp::Or => {
                    apply_expected_type(target_name, &lhs.node, "Bool", out);
                    apply_expected_type(target_name, &rhs.node, "Bool", out);
                }
                BinaryOp::Add
                | BinaryOp::Sub
                | BinaryOp::Mul
                | BinaryOp::Div
                | BinaryOp::IntDiv
                | BinaryOp::Rem
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq => {
                    let numeric_ty = if matches!(lhs.node, Expr::Float { .. })
                        || matches!(rhs.node, Expr::Float { .. })
                    {
                        "F64"
                    } else {
                        "I64"
                    };
                    apply_expected_type(target_name, &lhs.node, numeric_ty, out);
                    apply_expected_type(target_name, &rhs.node, numeric_ty, out);
                }
                BinaryOp::Eq | BinaryOp::Neq => {}
            }
            analyze_param_usage(target_name, &lhs.node, out);
            analyze_param_usage(target_name, &rhs.node, out);
        }
        Expr::Unary { op, expr: inner } => {
            if *op == UnaryOp::Not {
                apply_expected_type(target_name, &inner.node, "Bool", out);
            }
            analyze_param_usage(target_name, &inner.node, out);
        }
        Expr::List(items) | Expr::Tuple(items) => {
            for it in items {
                analyze_param_usage(target_name, &it.node, out);
            }
        }
        Expr::Record { spread, fields } => {
            if let Some(sp) = spread {
                analyze_param_usage(target_name, &sp.node, out);
            }
            for f in fields {
                analyze_param_usage(target_name, &f.value.node, out);
            }
        }
        Expr::String(parts) => {
            for p in parts {
                if let StringPart::Interp(inner) = p {
                    analyze_param_usage(target_name, &inner.node, out);
                }
            }
        }
        Expr::Try(inner)
        | Expr::Return(inner)
        | Expr::NominalWrap { inner, .. }
        | Expr::TupleIndex { target: inner, .. } => {
            analyze_param_usage(target_name, &inner.node, out);
        }
        Expr::Int { .. }
        | Expr::Float { .. }
        | Expr::Bool(_)
        | Expr::Ident(_)
        | Expr::VarIdent(_)
        | Expr::Tag(_)
        | Expr::Qualified { .. }
        | Expr::Break => {}
    }
}

fn analyze_param_usage_in_block(target_name: &str, block: &Block, out: &mut UsageSummary) {
    analyze_param_usage(target_name, &Expr::Block(block.clone()), out);
}

fn apply_expected_type(target_name: &str, arg: &Expr, expected: &str, out: &mut UsageSummary) {
    match arg {
        Expr::Ident(n) if n == target_name => out.note_direct(expected),
        Expr::FieldAccess { target, field } => {
            if let Expr::Ident(n) = &target.node
                && n == target_name
            {
                out.note_field(field, expected);
            }
        }
        _ => {}
    }
}

fn expected_arg_type(module: &str, member: &str, arg_idx: usize) -> Option<&'static str> {
    match (module, member, arg_idx) {
        ("Str", "concat" | "contains" | "starts_with" | "ends_with" | "split" | "trim", _)
        | ("Flow", "start" | "step" | "step_with_comp" | "branch" | "join" | "gate" | "hitl_gate", 0)
        | ("Sql", "query" | "raw" | "date" | "str", 0)
        | ("DqSql", "compile_fused" | "bitemporal_invariants", 0 | 2)
        | ("Model", "define" | "ref", 0) => Some("Str"),
        ("List", _, 0)
        | ("DqSql", "compile_fused" | "bitemporal_invariants", 1) => Some("List(_)"),
        ("Sql", "f64", 0) => Some("F64"),
        ("Sql", "i64", 0) => Some("I64"),
        ("Sql", "bool", 0) => Some("Bool"),
        _ => None,
    }
}

fn guess_field_type_from_name(field: &str) -> &'static str {
    if field.ends_with("_keys")
        || field.ends_with("_list")
        || matches!(field, "checks" | "columns" | "compensations" | "tags" | "items")
    {
        "List(_)"
    } else if field.starts_with("is_")
        || field.starts_with("has_")
        || matches!(field, "approved" | "published" | "enabled")
    {
        "Bool"
    } else if field.ends_with("_count")
        || field.ends_with("_violations")
        || field.ends_with("_rows")
    {
        "I64"
    } else if field.ends_with("_notional")
        || field.ends_with("_amount")
        || field.ends_with("_rate")
        || field.ends_with("_tolerance")
        || field.ends_with("_bps")
        || field.ends_with("_threshold")
        || field.ends_with("_total")
    {
        "F64"
    } else if field.ends_with("_name")
        || field.ends_with("_table")
        || field.ends_with("_sql")
        || field.ends_with("_prefix")
        || field.ends_with("_date")
        || field.ends_with("_tag")
        || matches!(field, "dialect" | "status" | "env" | "verdict")
    {
        "Str"
    } else {
        "_"
    }
}

fn pattern_binds(pat: &Pattern, name: &str) -> bool {
    match pat {
        Pattern::Ident(n) => n == name,
        Pattern::Record(fields) => fields.iter().any(|f| {
            f.pattern
                .as_ref()
                .map_or(f.name == name, |p| pattern_binds(&p.node, name))
        }),
        Pattern::Tuple(elems) | Pattern::Tag { args: elems, .. } => {
            elems.iter().any(|e| pattern_binds(&e.node, name))
        }
        Pattern::As { pattern, name: n } => n == name || pattern_binds(&pattern.node, name),
        Pattern::List { before, after, .. } => {
            before.iter().any(|e| pattern_binds(&e.node, name))
                || after.iter().any(|e| pattern_binds(&e.node, name))
        }
        _ => false,
    }
}

const fn span_contains(span: Span, pos: BytePos) -> bool {
    pos.0 >= span.start.0 && pos.0 <= span.end.0
}
