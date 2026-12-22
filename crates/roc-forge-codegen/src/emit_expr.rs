use std::collections::{BTreeMap, BTreeSet};

use roc_forge_hir::{
    ExternBinding, ExternModuleConfig, HirBinding, HirModule, HirTypeModule, Int64Mode,
    ResolvedImport, to_camel_case,
};
use roc_forge_syntax::ast::{
    BinaryOp, Block, Expr, ListRest, MatchArm, Pattern, Stmt, StringPart, UnaryOp,
};
use roc_forge_syntax::span::Spanned;
use roc_forge_syntax::token::NumSuffix;
use roc_forge_types::{MethodDomain, PrimTy, Ty, TypeEnv, TypedModule, bind_pattern_types};

use crate::emit_types::{collect_type_vars, format_ty, imported_module_aliases};
use crate::options::CodegenOptions;

pub struct Emitter<'a> {
    module: &'a TypedModule,
    opts: &'a CodegenOptions,
    externs: BTreeMap<String, ExternModuleConfig>,
    used_extern_symbols: BTreeMap<String, BTreeSet<String>>,
    /// Map `(NominalShortName, method_name) -> full path segments` for user-defined associated
    /// methods (e.g. `("Writer", "u8") -> ["Wire", "Writer", "u8"]`).
    associated_methods: BTreeMap<(String, String), Vec<String>>,
    imported_modules: BTreeSet<String>,
    builtin_modules: BTreeSet<String>,
    scope_stack: Vec<String>,
    temp_counter: usize,
}

impl<'a> Emitter<'a> {
    pub fn new(module: &'a TypedModule, opts: &'a CodegenOptions) -> Self {
        let externs = module
            .hir
            .imports
            .iter()
            .filter_map(|imp| match imp {
                ResolvedImport::ExternJs { alias, config } => Some((alias.clone(), config.clone())),
                ResolvedImport::RocModule { .. }
                | ResolvedImport::ExternRust { .. }
                | ResolvedImport::BuiltinRuntime { .. } => None,
            })
            .collect();

        let mut associated_methods = BTreeMap::new();
        for tm in &module.hir.type_modules {
            collect_associated_methods(tm, &[], &mut associated_methods);
        }

        let imported_modules = imported_module_aliases(&module.hir);
        let builtin_modules = module
            .hir
            .imports
            .iter()
            .filter_map(|imp| match imp {
                ResolvedImport::BuiltinRuntime { alias } => Some(alias.clone()),
                ResolvedImport::RocModule { .. }
                | ResolvedImport::ExternJs { .. }
                | ResolvedImport::ExternRust { .. } => None,
            })
            .collect();

        Self {
            module,
            opts,
            externs,
            used_extern_symbols: BTreeMap::new(),
            associated_methods,
            imported_modules,
            builtin_modules,
            scope_stack: Vec::new(),
            temp_counter: 0,
        }
    }

    fn fresh_temp(&mut self, prefix: &str) -> String {
        let id = self.temp_counter;
        self.temp_counter += 1;
        format!("_{prefix}{id}")
    }

    pub fn used_extern_symbols(&self) -> &BTreeMap<String, BTreeSet<String>> {
        &self.used_extern_symbols
    }

    pub fn emit_hir_body(&mut self, hir: &HirModule) -> String {
        let mut out = String::new();

        // Emit top-level non-module bindings first (so hoisted helpers & constants like `tag_u8`
        // in `Wire.roc` are initialized before type modules execute!).
        emit_bindings_ordered(&hir.bindings, true, 0, self, &mut out);

        for tm in &hir.type_modules {
            self.emit_type_module(tm, true, 0, &mut out);
        }

        out
    }

    pub fn emit_expects(&mut self, hir: &HirModule) -> String {
        let mut out = String::new();
        let locals = BTreeMap::new();
        for (idx, expr) in hir.expects.iter().enumerate() {
            let n = idx + 1;
            let mut pre = Vec::new();
            let rendered = self.emit_expr(expr, &locals, &mut pre, 1);
            out.push_str(&format!("test(\"expect #{n}\", () => {{\n"));
            for stmt in pre {
                out.push_str("  ");
                out.push_str(&stmt);
                out.push('\n');
            }
            out.push_str(&format!(
                "  _roc.assertExpect({rendered}, \"expect #{n}\");\n"
            ));
            out.push_str("});\n\n");
        }
        out
    }

    fn emit_type_module(
        &mut self,
        tm: &HirTypeModule,
        export: bool,
        indent: usize,
        out: &mut String,
    ) {
        let pad = "  ".repeat(indent);
        let kw = if export { "export const" } else { "const" };
        let js_name = safe_js_ident(&tm.name);
        out.push_str(&format!("{pad}{kw} {js_name} = (() => {{\n"));
        self.scope_stack.push(tm.name.clone());

        // Nested modules first (or functions hoist automatically).
        for nested in &tm.nested_modules {
            self.emit_type_module(nested, false, indent + 1, out);
        }

        emit_bindings_ordered(&tm.bindings, false, indent + 1, self, out);
        self.scope_stack.pop();

        // Return exported namespace object with exact Roc member names.
        let mut exports: Vec<String> = Vec::new();
        for nested in &tm.nested_modules {
            let local = safe_js_ident(&nested.name);
            if local == nested.name {
                exports.push(local);
            } else {
                exports.push(format!("{}: {local}", nested.name));
            }
        }
        for b in &tm.bindings {
            let local = safe_js_ident(&b.name);
            if local == b.name {
                exports.push(local);
            } else {
                exports.push(format!("{}: {local}", b.name));
            }
        }
        let inner_pad = "  ".repeat(indent + 1);
        out.push_str(&format!(
            "{inner_pad}return {{ {} }};\n",
            exports.join(", ")
        ));
        out.push_str(&format!("{pad}}})();\n\n"));
    }

    fn emit_binding(&mut self, b: &HirBinding, export: bool, indent: usize, out: &mut String) {
        let pad = "  ".repeat(indent);
        let js_name = safe_js_ident(&b.name);
        let export_kw = if export { "export " } else { "" };

        // Emit lambda bindings as hoisted `function` declarations so forward references and
        // mutual recursion inside Roc modules work naturally!
        if let Expr::Lambda { params, body } = &b.value.node {
            let ann_ty = b.annotation.as_ref().map(|a| Ty::from_ast(&a.node));
            let (param_tys, ret_ty) = match &ann_ty {
                Some(Ty::Fn { params: pt, ret }) => (pt.clone(), Some((**ret).clone())),
                _ => (Vec::new(), None),
            };
            let generics = if self.opts.emit_ts_types() {
                b.annotation
                    .as_ref()
                    .map(|a| collect_type_vars(&a.node))
                    .filter(|vs| !vs.is_empty())
                    .map_or_else(String::new, |vs| format!("<{}>", vs.join(", ")))
            } else {
                String::new()
            };

            let mut locals = BTreeMap::new();
            let mut param_strs = Vec::new();
            let mut prelude = Vec::new();

            for (i, pat) in params.iter().enumerate() {
                let pty = param_tys.get(i).cloned().unwrap_or(Ty::Unknown);
                bind_pattern_types(pat, &pty, &mut locals);
                let ty_ann = if self.opts.emit_ts_types() {
                    format!(": {}", format_ty(&pty, self.opts.int64, &self.imported_modules))
                } else {
                    String::new()
                };
                match &pat.node {
                    Pattern::Ident(name) => {
                        param_strs.push(format!("{}{ty_ann}", safe_js_ident(name)));
                    }
                    Pattern::Wildcard | Pattern::Unit => {
                        let tmp = format!("_p{i}");
                        param_strs.push(format!("{tmp}{ty_ann}"));
                    }
                    _ => {
                        let tmp = format!("_p{i}");
                        param_strs.push(format!("{tmp}{ty_ann}"));
                        emit_pattern_bindings(pat, &tmp, &mut prelude);
                    }
                }
            }

            let ret_ann = if self.opts.emit_ts_types() {
                ret_ty.as_ref().map_or_else(String::new, |rt| {
                    format!(": {}", format_ty(rt, self.opts.int64, &self.imported_modules))
                })
            } else {
                String::new()
            };

            let async_kw = if expr_contains_js_await(&body.node) {
                "async "
            } else {
                ""
            };
            out.push_str(&format!(
                "{pad}{export_kw}{async_kw}function {js_name}{generics}({}){ret_ann} {{\n",
                param_strs.join(", ")
            ));
            for stmt in prelude {
                out.push_str(&format!("{pad}  {stmt}\n"));
            }
            self.emit_return_expr(body, &locals, indent + 1, out);
            out.push_str(&format!("{pad}}}\n"));
            return;
        }

        let locals = BTreeMap::new();
        let mut pre = Vec::new();
        let val_code = self.emit_expr(&b.value, &locals, &mut pre, indent);
        for stmt in pre {
            out.push_str(&format!("{pad}{stmt}\n"));
        }
        let ty_ann = if self.opts.emit_ts_types() {
            b.annotation
                .as_ref()
                .map(|a| {
                    format!(
                        ": {}",
                        format_ty(&Ty::from_ast(&a.node), self.opts.int64, &self.imported_modules)
                    )
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        out.push_str(&format!(
            "{pad}{export_kw}const {js_name}{ty_ann} = {val_code};\n"
        ));
    }

    /// Emit an expression in tail/return position, avoiding unnecessary IIFEs for blocks, `if`, and `match`.
    fn emit_return_expr(
        &mut self,
        expr: &Spanned<Expr>,
        locals: &BTreeMap<String, Ty>,
        indent: usize,
        out: &mut String,
    ) {
        let pad = "  ".repeat(indent);
        match &expr.node {
            Expr::Block(block) => {
                self.emit_block_body(block, locals, indent, true, out);
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let mut pre = Vec::new();
                let cond_js = self.emit_expr(cond, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                out.push_str(&format!("{pad}if ({cond_js}) {{\n"));
                self.emit_return_expr(then_branch, locals, indent + 1, out);
                if let Some(eb) = else_branch {
                    out.push_str(&format!("{pad}}} else {{\n"));
                    self.emit_return_expr(eb, locals, indent + 1, out);
                }
                out.push_str(&format!("{pad}}}\n"));
            }
            Expr::Match { scrutinee, arms } => {
                self.emit_match_stmt(scrutinee, arms, locals, indent, MatchTarget::Return, out);
            }
            Expr::Return(inner) => {
                self.emit_return_expr(inner, locals, indent, out);
            }
            Expr::Break => {
                out.push_str(&format!("{pad}break;\n"));
            }
            _ => {
                let mut pre = Vec::new();
                let rendered = self.emit_expr(expr, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                out.push_str(&format!("{pad}return {rendered};\n"));
            }
        }
    }

    fn emit_block_body(
        &mut self,
        block: &Block,
        outer_locals: &BTreeMap<String, Ty>,
        indent: usize,
        is_return: bool,
        out: &mut String,
    ) {
        let pad = "  ".repeat(indent);
        let mut locals = outer_locals.clone();

        for stmt in &block.stmts {
            self.emit_stmt(stmt, &mut locals, indent, out);
        }

        if let Some(tail) = &block.tail {
            if is_return {
                self.emit_return_expr(tail, &locals, indent, out);
            } else {
                self.emit_stmt_branch(tail, &locals, indent, out);
            }
        } else if is_return {
            out.push_str(&format!("{pad}return {{}};\n"));
        }
    }

    fn emit_stmt(
        &mut self,
        stmt: &Spanned<Stmt>,
        locals: &mut BTreeMap<String, Ty>,
        indent: usize,
        out: &mut String,
    ) {
        let pad = "  ".repeat(indent);
        match &stmt.node {
            Stmt::Let { pattern, value } => {
                let val_ty = self.module.env.infer_expr(value, locals);
                bind_pattern_types(pattern, &val_ty, locals);
                let mut pre = Vec::new();
                let val_js = self.emit_expr(value, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                match &pattern.node {
                    Pattern::Ident(name) => {
                        out.push_str(&format!("{pad}const {} = {val_js};\n", safe_js_ident(name)));
                    }
                    Pattern::Wildcard | Pattern::Unit => {
                        out.push_str(&format!("{pad}void ({val_js});\n"));
                    }
                    _ => {
                        let tmp = self.fresh_temp("pat");
                        out.push_str(&format!("{pad}const {tmp} = {val_js};\n"));
                        let mut bindings = Vec::new();
                        emit_pattern_bindings(pattern, &tmp, &mut bindings);
                        for b in bindings {
                            out.push_str(&format!("{pad}{b}\n"));
                        }
                    }
                }
            }
            Stmt::VarDecl { name, value } => {
                let val_ty = self.module.env.infer_expr(value, locals);
                locals.insert(name.clone(), val_ty);
                let mut pre = Vec::new();
                let val_js = self.emit_expr(value, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                out.push_str(&format!("{pad}let ${name} = {val_js};\n"));
            }
            Stmt::VarAssign { name, value } => {
                let mut pre = Vec::new();
                let val_js = self.emit_expr(value, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                out.push_str(&format!("{pad}${name} = {val_js};\n"));
            }
            Stmt::For {
                pattern,
                iter,
                body,
            } => {
                let iter_ty = self.module.env.infer_expr(iter, locals);
                let elem_ty = match self.module.env.resolve_alias(&iter_ty) {
                    Ty::List(e) => (**e).clone(),
                    Ty::Bytes => Ty::Prim(PrimTy::U8),
                    _ => Ty::Unknown,
                };
                let mut pre = Vec::new();
                let iter_js = self.emit_expr(iter, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                let mut loop_locals = locals.clone();
                bind_pattern_types(pattern, &elem_ty, &mut loop_locals);
                if let Pattern::Ident(name) = &pattern.node {
                    out.push_str(&format!(
                        "{pad}for (const {} of {iter_js}) {{\n",
                        safe_js_ident(name)
                    ));
                } else {
                    let tmp = self.fresh_temp("item");
                    out.push_str(&format!("{pad}for (const {tmp} of {iter_js}) {{\n"));
                    let mut bindings = Vec::new();
                    emit_pattern_bindings(pattern, &tmp, &mut bindings);
                    for b in bindings {
                        out.push_str(&format!("{pad}  {b}\n"));
                    }
                }
                self.emit_block_body(body, &loop_locals, indent + 1, false, out);
                out.push_str(&format!("{pad}}}\n"));
            }
            Stmt::While { cond, body } => {
                let mut pre = Vec::new();
                let cond_js = self.emit_expr(cond, locals, &mut pre, indent);
                for s in pre {
                    out.push_str(&format!("{pad}{s}\n"));
                }
                out.push_str(&format!("{pad}while ({cond_js}) {{\n"));
                self.emit_block_body(body, locals, indent + 1, false, out);
                out.push_str(&format!("{pad}}}\n"));
            }
            Stmt::Break => {
                out.push_str(&format!("{pad}break;\n"));
            }
            Stmt::Return(expr) => {
                self.emit_return_expr(expr, locals, indent, out);
            }
            Stmt::Expr(expr) => match &expr.node {
                Expr::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    let mut pre = Vec::new();
                    let cond_js = self.emit_expr(cond, locals, &mut pre, indent);
                    for s in pre {
                        out.push_str(&format!("{pad}{s}\n"));
                    }
                    out.push_str(&format!("{pad}if ({cond_js}) {{\n"));
                    self.emit_stmt_branch(then_branch, locals, indent + 1, out);
                    if let Some(eb) = else_branch {
                        out.push_str(&format!("{pad}}} else {{\n"));
                        self.emit_stmt_branch(eb, locals, indent + 1, out);
                    }
                    out.push_str(&format!("{pad}}}\n"));
                }
                Expr::Match { scrutinee, arms } => {
                    self.emit_match_stmt(scrutinee, arms, locals, indent, MatchTarget::Void, out);
                }
                _ => {
                    let mut pre = Vec::new();
                    let rendered = self.emit_expr(expr, locals, &mut pre, indent);
                    for s in pre {
                        out.push_str(&format!("{pad}{s}\n"));
                    }
                    out.push_str(&format!("{pad}{rendered};\n"));
                }
            },
        }
    }

    fn emit_stmt_branch(
        &mut self,
        expr: &Spanned<Expr>,
        locals: &BTreeMap<String, Ty>,
        indent: usize,
        out: &mut String,
    ) {
        if let Expr::Block(b) = &expr.node {
            self.emit_block_body(b, locals, indent, false, out);
        } else {
            let mut l = locals.clone();
            self.emit_stmt(
                &Spanned::new(Stmt::Expr(expr.clone()), expr.span),
                &mut l,
                indent,
                out,
            );
        }
    }

    fn emit_match_stmt(
        &mut self,
        scrutinee: &Spanned<Expr>,
        arms: &[MatchArm],
        locals: &BTreeMap<String, Ty>,
        indent: usize,
        target: MatchTarget<'_>,
        out: &mut String,
    ) {
        let pad = "  ".repeat(indent);
        let scrut_ty = self.module.env.infer_expr(scrutinee, locals);
        let mut pre = Vec::new();
        let scrut_js = self.emit_expr(scrutinee, locals, &mut pre, indent);
        for s in pre {
            out.push_str(&format!("{pad}{s}\n"));
        }
        let tmp = self.fresh_temp("m");
        out.push_str(&format!("{pad}const {tmp} = {scrut_js};\n"));

        for (idx, arm) in arms.iter().enumerate() {
            let cond = emit_pattern_condition(&arm.pattern, &tmp, self.opts.int64);
            let mut arm_locals = locals.clone();
            bind_match_pattern_types(&arm.pattern, &scrut_ty, &self.module.env, &mut arm_locals);

            let prefix = match (idx, &cond) {
                (0, Some(c)) => format!("{pad}if ({c}) {{\n"),
                (0, None) => format!("{pad}{{\n"),
                (_, Some(c)) => format!("{pad}}} else if ({c}) {{\n"),
                (_, None) => format!("{pad}}} else {{\n"),
            };
            out.push_str(&prefix);

            let mut bindings = Vec::new();
            emit_pattern_bindings(&arm.pattern, &tmp, &mut bindings);
            for b in bindings {
                out.push_str(&format!("{pad}  {b}\n"));
            }

            match target {
                MatchTarget::Return => {
                    self.emit_return_expr(&arm.body, &arm_locals, indent + 1, out);
                }
                MatchTarget::Void => {
                    if matches!(arm.body.node, Expr::Break) {
                        out.push_str(&format!("{pad}  break;\n"));
                    } else {
                        self.emit_stmt_branch(&arm.body, &arm_locals, indent + 1, out);
                    }
                }
                MatchTarget::Assign(var_name) => {
                    if let Expr::Return(ret_inner) = &arm.body.node {
                        self.emit_return_expr(ret_inner, &arm_locals, indent + 1, out);
                    } else {
                        let mut arm_pre = Vec::new();
                        let body_js =
                            self.emit_expr(&arm.body, &arm_locals, &mut arm_pre, indent + 1);
                        for s in arm_pre {
                            out.push_str(&format!("{pad}  {s}\n"));
                        }
                        out.push_str(&format!("{pad}  {var_name} = {body_js};\n"));
                    }
                }
            }
        }
        if !arms.is_empty() {
            out.push_str(&format!("{pad}}}\n"));
        }
    }

    fn emit_expr(
        &mut self,
        expr: &Spanned<Expr>,
        locals: &BTreeMap<String, Ty>,
        pre: &mut Vec<String>,
        indent: usize,
    ) -> String {
        match &expr.node {
            Expr::Int { raw, suffix } => {
                // In BigInt mode, U64/I64 literals (and unsuffixed literals in Roc 0.1.0, which
                // default to U64/I64 unless explicitly suffixed U8/U32/F64) emit with `n` when
                // explicitly 64-bit.
                let is_i64 = matches!(suffix, Some(NumSuffix::U64 | NumSuffix::I64));
                if is_i64 && self.opts.int64 == Int64Mode::BigInt {
                    format!("{raw}n")
                } else {
                    raw.clone()
                }
            }
            Expr::Float { raw, .. } => raw.clone(),
            Expr::Bool(b) => if *b { "true" } else { "false" }.into(),
            Expr::String(parts) => self.emit_string_parts(parts, locals, pre, indent),
            Expr::Ident(name) => safe_js_ident(name),
            Expr::VarIdent(name) => format!("${name}"),
            Expr::Tag(name) => format!("{{ tag: \"{name}\" }}"),
            Expr::Qualified { path, member } => {
                // Qualified uppercase tag (e.g. `Event.HttpAction`) -> tag literal
                if member.chars().next().is_some_and(char::is_uppercase) {
                    return format!("{{ tag: \"{member}\" }}");
                }
                // Extern JS module member (value reference without call, e.g. `CodeMirror.postgresql`)
                if path.len() == 1
                    && let Some(ext) = self.externs.get(&path[0])
                {
                    let binding = ext
                        .symbols
                        .get(member)
                        .cloned()
                        .unwrap_or_else(|| ExternBinding::Fn(to_camel_case(member)));
                    if let Some(sym) = binding.imported_symbol() {
                        self.used_extern_symbols
                            .entry(path[0].clone())
                            .or_default()
                            .insert(sym.to_string());
                    }
                    return match binding {
                        ExternBinding::Fn(sym) | ExternBinding::New(sym) => {
                            format!("{}${sym}", path[0])
                        }
                        ExternBinding::Value { root, path: sub } => sub.map_or_else(
                            || format!("{}${root}", path[0]),
                            |p| format!("{}${root}.{p}", path[0]),
                        ),
                        ExternBinding::StaticMethod { target, method } => {
                            format!("{}${target}.{method}", path[0])
                        }
                        ExternBinding::Global(name) => name,
                        ExternBinding::Method(m) => {
                            format!("((_o, ..._a) => _o.{m}(..._a))")
                        }
                        ExternBinding::Get(prop) => format!("((_o) => _o.{prop})"),
                        ExternBinding::Set(prop) => {
                            format!("((_o, _v) => {{ _o.{prop} = _v; return _o; }})")
                        }
                    };
                }
                // Builtin stdlib module reference?
                if path.len() == 1
                    && self.builtin_modules.contains(&path[0])
                    && let Some(web_sym) = resolve_web_ui_builtin(&path[0], member)
                {
                    return web_sym;
                }
                if let Some(rt_fn) = resolve_builtin_module_fn(path, member, self.opts.int64) {
                    return rt_fn.into();
                }
                let joined = path.join(".");
                format!("{joined}.{member}")
            }
            Expr::NominalWrap { inner, .. } => {
                // Nominal/opaque single-wrapper types are zero-cost unboxed at runtime!
                self.emit_expr(inner, locals, pre, indent)
            }
            Expr::List(items) => {
                let rendered: Vec<String> = items
                    .iter()
                    .map(|it| self.emit_expr(it, locals, pre, indent))
                    .collect();
                format!("[{}]", rendered.join(", "))
            }
            Expr::Tuple(elems) => {
                let rendered: Vec<String> = elems
                    .iter()
                    .map(|e| self.emit_expr(e, locals, pre, indent))
                    .collect();
                format!("[{}]", rendered.join(", "))
            }
            Expr::Record { spread, fields } => {
                let mut parts = Vec::new();
                if let Some(base) = spread {
                    let b = self.emit_expr(base, locals, pre, indent);
                    parts.push(format!("...{b}"));
                }
                for f in fields {
                    let v = self.emit_expr(&f.value, locals, pre, indent);
                    parts.push(format!("{}: {v}", f.name));
                }
                if parts.is_empty() {
                    "{}".into()
                } else {
                    format!("{{ {} }}", parts.join(", "))
                }
            }
            Expr::Lambda { params, body } => {
                let mut lambda_locals = locals.clone();
                let mut p_strs = Vec::new();
                let mut prelude = Vec::new();
                for (i, pat) in params.iter().enumerate() {
                    bind_pattern_types(pat, &Ty::Unknown, &mut lambda_locals);
                    match &pat.node {
                        Pattern::Ident(name) => p_strs.push(safe_js_ident(name)),
                        Pattern::Wildcard | Pattern::Unit => p_strs.push(format!("_p{i}")),
                        _ => {
                            let tmp = format!("_p{i}");
                            p_strs.push(tmp.clone());
                            emit_pattern_bindings(pat, &tmp, &mut prelude);
                        }
                    }
                }
                let needs_block = !prelude.is_empty()
                    || matches!(
                        body.node,
                        Expr::Block(_) | Expr::Match { .. } | Expr::If { .. }
                    );
                let async_kw = if expr_contains_js_await(&body.node) {
                    "async "
                } else {
                    ""
                };
                if needs_block {
                    let mut buf = String::new();
                    for stmt in prelude {
                        buf.push_str(&format!("{}{stmt}\n", "  ".repeat(indent + 1)));
                    }
                    self.emit_return_expr(body, &lambda_locals, indent + 1, &mut buf);
                    format!(
                        "{async_kw}({}) => {{\n{buf}{}}}",
                        p_strs.join(", "),
                        "  ".repeat(indent)
                    )
                } else {
                    let mut b_pre = Vec::new();
                    let body_js = self.emit_expr(body, &lambda_locals, &mut b_pre, indent);
                    if b_pre.is_empty() {
                        format!("{async_kw}({}) => ({body_js})", p_strs.join(", "))
                    } else {
                        let pad = "  ".repeat(indent + 1);
                        let stmts = b_pre.into_iter().fold(String::new(), |mut acc, s| {
                            acc.push_str(&pad);
                            acc.push_str(&s);
                            acc.push('\n');
                            acc
                        });
                        format!(
                            "{async_kw}({}) => {{\n{stmts}{pad}return {body_js};\n{}}}",
                            p_strs.join(", "),
                            "  ".repeat(indent)
                        )
                    }
                }
            }
            Expr::Call { callee, args } => self.emit_call(callee, args, locals, pre, indent),
            Expr::FieldAccess { target, field } => {
                let t = self.emit_expr(target, locals, pre, indent);
                format!("{t}.{field}")
            }
            Expr::TupleIndex { target, index } => {
                let t = self.emit_expr(target, locals, pre, indent);
                format!("{t}[{index}]")
            }
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => self.emit_method_call(receiver, method, args, locals, pre, indent),
            Expr::Unary { op, expr } => {
                let inner = self.emit_expr(expr, locals, pre, indent);
                match op {
                    UnaryOp::Not => format!("(!({inner}))"),
                    UnaryOp::Neg => format!("(-({inner}))"),
                }
            }
            Expr::Binary { op, lhs, rhs } => self.emit_binary(*op, lhs, rhs, locals, pre, indent),
            Expr::Try(inner) => {
                let inner_js = self.emit_expr(inner, locals, pre, indent);
                let tmp = self.fresh_temp("try");
                pre.push(format!("const {tmp} = {inner_js};"));
                pre.push(format!("if ({tmp}.tag === \"Err\") return {tmp};"));
                format!("{tmp}.val")
            }
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_js = self.emit_expr(cond, locals, pre, indent);
                let simple_then = is_simple_inline_expr(then_branch);
                let simple_else = else_branch
                    .as_ref()
                    .is_some_and(|e| is_simple_inline_expr(e));
                if simple_then && simple_else {
                    let t = self.emit_inline_branch(then_branch, locals, pre, indent);
                    let e = self.emit_inline_branch(
                        else_branch.as_ref().expect("checked"),
                        locals,
                        pre,
                        indent,
                    );
                    format!("({cond_js} ? {t} : {e})")
                } else {
                    let mut buf = String::new();
                    self.emit_return_expr(expr, locals, indent + 1, &mut buf);
                    format!("(() => {{\n{buf}{}}})()", "  ".repeat(indent))
                }
            }
            Expr::Match { scrutinee, arms } => {
                let res = self.fresh_temp("res");
                pre.push(format!("let {res};"));
                let mut m_buf = String::new();
                self.emit_match_stmt(
                    scrutinee,
                    arms,
                    locals,
                    0,
                    MatchTarget::Assign(&res),
                    &mut m_buf,
                );
                for line in m_buf.lines() {
                    pre.push(line.to_string());
                }
                res
            }
            Expr::Block(block) => {
                if block.stmts.is_empty()
                    && let Some(tail) = &block.tail
                {
                    return self.emit_expr(tail, locals, pre, indent);
                }
                let mut buf = String::new();
                self.emit_block_body(block, locals, indent + 1, true, &mut buf);
                format!("(() => {{\n{buf}{}}})()", "  ".repeat(indent))
            }
            Expr::Return(inner) => {
                let inner_js = self.emit_expr(inner, locals, pre, indent);
                pre.push(format!("return {inner_js};"));
                "undefined".into()
            }
            Expr::Break => {
                pre.push("break;".into());
                "undefined".into()
            }
        }
    }

    fn emit_inline_branch(
        &mut self,
        expr: &Spanned<Expr>,
        locals: &BTreeMap<String, Ty>,
        pre: &mut Vec<String>,
        indent: usize,
    ) -> String {
        if let Expr::Block(b) = &expr.node
            && b.stmts.is_empty()
            && let Some(tail) = &b.tail
        {
            return self.emit_expr(tail, locals, pre, indent);
        }
        self.emit_expr(expr, locals, pre, indent)
    }

    fn emit_call(
        &mut self,
        callee: &Spanned<Expr>,
        args: &[Spanned<Expr>],
        locals: &BTreeMap<String, Ty>,
        pre: &mut Vec<String>,
        indent: usize,
    ) -> String {
        let rendered_args: Vec<String> = args
            .iter()
            .map(|a| self.emit_expr(a, locals, pre, indent))
            .collect();

        // Tag constructor call: `Ok(x)`, `Err(e)`, `Element({ ... })`, `Event.HttpAction({ ... })`
        match &callee.node {
            Expr::Tag(tag_name) => {
                if tag_name == "Ok" && rendered_args.len() == 1 {
                    return format!("_roc.ok({})", rendered_args[0]);
                }
                if tag_name == "Err" && rendered_args.len() == 1 {
                    return format!("_roc.err({})", rendered_args[0]);
                }
                return format_tag_ctor(tag_name, &rendered_args);
            }
            Expr::Qualified { path, member }
                if member.chars().next().is_some_and(char::is_uppercase) =>
            {
                let _ = path;
                return format_tag_ctor(member, &rendered_args);
            }
            Expr::Qualified { path, member }
                if path.len() == 1 && self.externs.contains_key(&path[0]) =>
            {
                let alias = &path[0];
                let ext = &self.externs[alias];
                let binding = ext
                    .symbols
                    .get(member)
                    .cloned()
                    .unwrap_or_else(|| ExternBinding::Fn(to_camel_case(member)));
                if let Some(sym) = binding.imported_symbol() {
                    self.used_extern_symbols
                        .entry(alias.clone())
                        .or_default()
                        .insert(sym.to_string());
                }
                let is_sole_unit_arg = args.len() == 1
                    && matches!(
                        &args[0].node,
                        Expr::Record {
                            spread: None,
                            fields
                        } if fields.is_empty()
                    );
                return match binding {
                    ExternBinding::Fn(sym) => {
                        if is_sole_unit_arg {
                            format!("{alias}${sym}()")
                        } else {
                            format!("{alias}${sym}({})", rendered_args.join(", "))
                        }
                    }
                    ExternBinding::New(sym) => {
                        if is_sole_unit_arg {
                            format!("new {alias}${sym}()")
                        } else {
                            format!("new {alias}${sym}({})", rendered_args.join(", "))
                        }
                    }
                    ExternBinding::StaticMethod { target, method } => {
                        if is_sole_unit_arg {
                            format!("{alias}${target}.{method}()")
                        } else {
                            format!("{alias}${target}.{method}({})", rendered_args.join(", "))
                        }
                    }
                    ExternBinding::Method(method) => {
                        if let Some((recv, rest)) = rendered_args.split_first() {
                            format!("{recv}.{method}({})", rest.join(", "))
                        } else {
                            format!("undefined.{method}()")
                        }
                    }
                    ExternBinding::Get(prop) => {
                        if let Some(recv) = rendered_args.first() {
                            format!("{recv}.{prop}")
                        } else {
                            "undefined".into()
                        }
                    }
                    ExternBinding::Set(prop) => {
                        if rendered_args.len() >= 2 {
                            format!(
                                "((_o, _v) => {{ _o.{prop} = _v; return _o; }})({}, {})",
                                rendered_args[0], rendered_args[1]
                            )
                        } else {
                            "undefined".into()
                        }
                    }
                    ExternBinding::Value { root, path: sub } => sub.map_or_else(
                        || format!("{alias}${root}"),
                        |p| format!("{alias}${root}.{p}"),
                    ),
                    ExternBinding::Global(name) => {
                        if is_sole_unit_arg {
                            format!("{name}()")
                        } else {
                            format!("{name}({})", rendered_args.join(", "))
                        }
                    }
                };
            }
            Expr::Qualified { path, member }
                if path.as_slice() == ["Js"]
                    && matches!(member.as_str(), "await!" | "await")
                    && rendered_args.len() == 1 =>
            {
                return format!("(await {})", rendered_args[0]);
            }
            Expr::Qualified { path, member }
                if path.as_slice() == ["Box"]
                    && matches!(member.as_str(), "box" | "unbox")
                    && rendered_args.len() == 1 =>
            {
                return rendered_args[0].clone();
            }
            _ => {}
        }

        let callee_js = self.emit_expr(callee, locals, pre, indent);
        format!("{callee_js}({})", rendered_args.join(", "))
    }

    fn emit_method_call(
        &mut self,
        receiver: &Spanned<Expr>,
        method: &str,
        args: &[Spanned<Expr>],
        locals: &BTreeMap<String, Ty>,
        pre: &mut Vec<String>,
        indent: usize,
    ) -> String {
        let recv_ty = self.module.env.infer_expr(receiver, locals);
        let recv_js = self.emit_expr(receiver, locals, pre, indent);
        let arg_strs: Vec<String> = args
            .iter()
            .map(|a| self.emit_expr(a, locals, pre, indent))
            .collect();

        // 1. Check user-defined associated methods on nominal types (e.g. `Wire.Writer.u8`).
        if let Ty::Named { name, .. } = &recv_ty
            && let Some(full_path) = self
                .associated_methods
                .get(&(name.clone(), method.to_string()))
        {
            // Strip any leading module segments already in the lexical scope stack.
            let mut slice = full_path.as_slice();
            for scope in &self.scope_stack {
                if slice.len() > 2 && slice[0] == *scope {
                    slice = &slice[1..];
                } else {
                    break;
                }
            }
            let fn_path = slice.join(".");
            return if arg_strs.is_empty() {
                format!("{fn_path}({recv_js})")
            } else {
                format!("{fn_path}({recv_js}, {})", arg_strs.join(", "))
            };
        }

        // 2. Dispatch standard Roc 0.1.0 builtin methods.
        let resolved_ty = self.module.env.resolve_alias(&recv_ty);
        let domain = resolved_ty.method_domain();

        let all_args = || {
            if arg_strs.is_empty() {
                recv_js.clone()
            } else {
                format!("{recv_js}, {}", arg_strs.join(", "))
            }
        };

        let int64 = self.opts.int64;
        match (domain, method) {
            // Str methods
            (MethodDomain::Str | MethodDomain::Unknown, "trim") => format!("_roc.strTrim({recv_js})"),
            (MethodDomain::Str, "is_empty") => format!("_roc.strIsEmpty({recv_js})"),
            (MethodDomain::Str | MethodDomain::Unknown, "starts_with") => {
                format!("_roc.strStartsWith({})", all_args())
            }
            (MethodDomain::Str | MethodDomain::Unknown, "ends_with") => {
                format!("_roc.strEndsWith({})", all_args())
            }
            (MethodDomain::Str, "contains") => format!("_roc.strContains({})", all_args()),
            (MethodDomain::Str | MethodDomain::Unknown, "drop_prefix") => {
                format!("_roc.strDropPrefix({})", all_args())
            }
            (MethodDomain::Str | MethodDomain::Unknown, "drop_suffix") => {
                format!("_roc.strDropSuffix({})", all_args())
            }
            (MethodDomain::Str | MethodDomain::Unknown, "replace_each") => {
                format!("_roc.strReplaceEach({})", all_args())
            }
            (MethodDomain::Str | MethodDomain::Unknown, "split_on") => {
                format!("_roc.strSplitOn({})", all_args())
            }
            (MethodDomain::Str | MethodDomain::Unknown, "to_utf8") => {
                format!("_roc.strToUtf8({recv_js})")
            }
            (MethodDomain::Str | MethodDomain::Unknown, "to_lowercase") => {
                format!("_roc.strToLowercase({recv_js})")
            }
            (MethodDomain::Str | MethodDomain::Unknown, "to_uppercase") => {
                format!("_roc.strToUppercase({recv_js})")
            }
            (MethodDomain::Str | MethodDomain::Unknown, "count_utf8_bytes") => {
                format!("_roc.strCountUtf8Bytes({recv_js})")
            }
            (MethodDomain::Str, "concat") => format!("_roc.strConcat({})", all_args()),

            // List methods
            (MethodDomain::List | MethodDomain::Unknown, "len") => {
                if int64 == Int64Mode::BigInt {
                    format!("_roc.listLenBigInt({recv_js})")
                } else {
                    format!("_roc.listLen({recv_js})")
                }
            }
            (MethodDomain::List, "is_empty") => format!("_roc.listIsEmpty({recv_js})"),
            (MethodDomain::List | MethodDomain::Unknown, "get") => {
                format!("_roc.listGet({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "first") => {
                format!("_roc.listFirst({recv_js})")
            }
            (MethodDomain::List | MethodDomain::Unknown, "last") => {
                format!("_roc.listLast({recv_js})")
            }
            (MethodDomain::List | MethodDomain::Unknown, "append") => {
                format!("_roc.listAppend({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "prepend") => {
                format!("_roc.listPrepend({})", all_args())
            }
            (MethodDomain::List, "concat") => format!("_roc.listConcat({})", all_args()),
            (MethodDomain::List | MethodDomain::Unknown, "map") => {
                format!("_roc.listMap({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "map_with_index") => {
                format!("_roc.listMapWithIndex({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "keep_if") => {
                format!("_roc.listKeepIf({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "drop_if") => {
                format!("_roc.listDropIf({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "fold") => {
                format!("_roc.listFold({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "fold_rev") => {
                format!("_roc.listFoldRev({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "any") => {
                format!("_roc.listAny({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "all") => {
                format!("_roc.listAll({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "find_first") => {
                format!("_roc.listFindFirst({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "reverse") => {
                format!("_roc.listReverse({recv_js})")
            }
            (MethodDomain::List | MethodDomain::Unknown, "sublist") => {
                format!("_roc.listSublist({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "take_first") => {
                format!("_roc.listTakeFirst({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "drop_first") => {
                format!("_roc.listDropFirst({})", all_args())
            }
            (MethodDomain::List | MethodDomain::Unknown, "sort_with") => {
                format!("_roc.listSortWith({})", all_args())
            }
            (MethodDomain::List, "contains") => format!("_roc.listContains({})", all_args()),

            // Bytes (zero-copy Uint8Array or List(U8)) methods
            (MethodDomain::Bytes, "len") => format!("_roc.bytesLen({recv_js})"),
            (MethodDomain::Bytes, "is_empty") => format!("(_roc.bytesLen({recv_js}) === 0)"),
            (MethodDomain::Bytes, "get") => format!("_roc.bytesGet({})", all_args()),
            (MethodDomain::Bytes, "sublist") => format!("_roc.listSublist({})", all_args()),
            (MethodDomain::Bytes, "subarray") => format!("_roc.bytesSubarray({})", all_args()),
            (MethodDomain::Bytes, "slice") => format!("_roc.bytesSlice({})", all_args()),
            (MethodDomain::Bytes, "read_u32_le") => format!("_roc.bytesReadU32Le({})", all_args()),

            // Try methods
            (MethodDomain::Try | MethodDomain::Unknown, "map_ok") => {
                format!("_roc.tryMapOk({})", all_args())
            }
            (MethodDomain::Try | MethodDomain::Unknown, "map_err") => {
                format!("_roc.tryMapErr({})", all_args())
            }
            (MethodDomain::Try | MethodDomain::Unknown, "with_default" | "ok_or") => {
                format!("_roc.tryWithDefault({})", all_args())
            }
            (MethodDomain::Try | MethodDomain::Unknown, "is_ok") => {
                format!("_roc.tryIsOk({recv_js})")
            }
            (MethodDomain::Try | MethodDomain::Unknown, "is_err") => {
                format!("_roc.tryIsErr({recv_js})")
            }

            // Numeric methods
            (_, "to_str") => format!("_roc.numToStr({recv_js})"),
            (_, "to_u8" | "to_u8_wrap") => format!("_roc.toU8Wrap({recv_js})"),
            (_, "to_u16" | "to_u16_wrap") => format!("((Number({recv_js}) >>> 0) & 0xffff)"),
            (_, "to_u32" | "to_u32_wrap") => format!("_roc.toU32Wrap({recv_js})"),
            (_, "to_i16" | "to_i32") => format!("(Number({recv_js}) | 0)"),
            (_, "to_u64" | "to_u64_wrap" | "to_u64_trunc") => {
                if int64 == Int64Mode::BigInt {
                    format!("_roc.toU64BigInt({recv_js})")
                } else {
                    format!("_roc.toU64({recv_js})")
                }
            }
            (_, "to_i64" | "to_i64_wrap" | "to_i64_trunc") => {
                if int64 == Int64Mode::BigInt {
                    format!("BigInt(Math.trunc(Number({recv_js})))")
                } else {
                    format!("_roc.toI64Trunc({recv_js})")
                }
            }
            (_, "to_f64") => format!("_roc.toF64({recv_js})"),
            (_, "shl_wrap") => format!("_roc.u64ShlWrap({})", all_args()),
            (_, "shr_zf_wrap") => format!("_roc.u64ShrZfWrap({})", all_args()),
            (_, "bitwise_or") => format!("_roc.u64BitOr({})", all_args()),
            (_, "bitwise_and") => format!("_roc.u64BitAnd({})", all_args()),
            (_, "bitwise_xor") => format!("_roc.u64BitXor({})", all_args()),
            (_, "abs") => format!("_roc.numAbs({recv_js})"),
            (_, "min") => format!("_roc.numMin({})", all_args()),
            (_, "max") => format!("_roc.numMax({})", all_args()),
            (_, "round") => format!("_roc.numRound({recv_js})"),
            (_, "floor") => format!("_roc.numFloor({recv_js})"),
            (_, "ceiling") => format!("_roc.numCeiling({recv_js})"),
            (_, "sqrt") => format!("_roc.numSqrt({recv_js})"),
            (_, "to_fixed") => format!("_roc.numToFixed({})", all_args()),
            (MethodDomain::Str, "compare") => format!("_roc.strCompare({})", all_args()),
            (MethodDomain::Num, "compare") => format!("_roc.numCompare({})", all_args()),

            // Polymorphic / Unknown-domain fallbacks
            (MethodDomain::Unknown, "is_empty") => {
                format!("((typeof {recv_js} === \"string\" ? _roc.strIsEmpty : _roc.listIsEmpty)({recv_js}))")
            }
            (MethodDomain::Unknown, "concat") => {
                let rhs = arg_strs.first().map_or("[]", String::as_str);
                format!("(typeof {recv_js} === \"string\" ? _roc.strConcat({recv_js}, {rhs}) : _roc.listConcat({recv_js}, {rhs}))")
            }
            (MethodDomain::Unknown, "contains") => {
                let rhs = arg_strs.first().map_or("\"\"", String::as_str);
                format!("(typeof {recv_js} === \"string\" ? _roc.strContains({recv_js}, {rhs}) : _roc.listContains({recv_js}, {rhs}))")
            }
            _ => {
                // Direct JS/extern object method call fallback (e.g., `table.getChildAt(0)`).
                format!("{recv_js}.{method}({})", arg_strs.join(", "))
            }
        }
    }

    fn emit_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Spanned<Expr>,
        rhs: &Spanned<Expr>,
        locals: &BTreeMap<String, Ty>,
        pre: &mut Vec<String>,
        indent: usize,
    ) -> String {
        let lt = self.module.env.infer_expr(lhs, locals);
        let rt = self.module.env.infer_expr(rhs, locals);
        let l = self.emit_expr(lhs, locals, pre, indent);
        let r = self.emit_expr(rhs, locals, pre, indent);

        match op {
            BinaryOp::Eq => {
                if self.opts.int64 == Int64Mode::BigInt
                    && (is_int64_ty(&lt) || is_int64_ty(&rt))
                {
                    format!("(BigInt({l}) === BigInt({r}))")
                } else if lt.supports_strict_eq() || rt.supports_strict_eq() {
                    format!("({l} === {r})")
                } else {
                    format!("_roc.eq({l}, {r})")
                }
            }
            BinaryOp::Neq => {
                if self.opts.int64 == Int64Mode::BigInt
                    && (is_int64_ty(&lt) || is_int64_ty(&rt))
                {
                    format!("(BigInt({l}) !== BigInt({r}))")
                } else if lt.supports_strict_eq() || rt.supports_strict_eq() {
                    format!("({l} !== {r})")
                } else {
                    format!("(!_roc.eq({l}, {r}))")
                }
            }
            BinaryOp::And => format!("({l} && {r})"),
            BinaryOp::Or => format!("({l} || {r})"),
            BinaryOp::Lt => format!("({l} < {r})"),
            BinaryOp::LtEq => format!("({l} <= {r})"),
            BinaryOp::Gt => format!("({l} > {r})"),
            BinaryOp::GtEq => format!("({l} >= {r})"),
            BinaryOp::Add => {
                if self.opts.int64 == Int64Mode::BigInt
                    && (is_int64_ty(&lt) || is_int64_ty(&rt))
                {
                    format!("(BigInt({l}) + BigInt({r}))")
                } else {
                    format!("({l} + {r})")
                }
            }
            BinaryOp::Sub => {
                if self.opts.int64 == Int64Mode::BigInt
                    && (is_int64_ty(&lt) || is_int64_ty(&rt))
                {
                    format!("(BigInt({l}) - BigInt({r}))")
                } else {
                    format!("({l} - {r})")
                }
            }
            BinaryOp::Mul => {
                if self.opts.int64 == Int64Mode::BigInt
                    && (is_int64_ty(&lt) || is_int64_ty(&rt))
                {
                    format!("(BigInt({l}) * BigInt({r}))")
                } else {
                    format!("({l} * {r})")
                }
            }
            BinaryOp::Div => format!("({l} / {r})"),
            BinaryOp::IntDiv => format!("_roc.intDiv({l}, {r})"),
            BinaryOp::Rem => format!("({l} % {r})"),
        }
    }

    fn emit_string_parts(
        &mut self,
        parts: &[StringPart],
        locals: &BTreeMap<String, Ty>,
        pre: &mut Vec<String>,
        indent: usize,
    ) -> String {
        let has_interp = parts
            .iter()
            .any(|p| matches!(p, StringPart::Interp(_)));
        if !has_interp {
            let joined: String = parts
                .iter()
                .filter_map(|p| match p {
                    StringPart::Literal(s) => Some(s.as_str()),
                    StringPart::Interp(_) => None,
                })
                .collect();
            return js_string_literal(&joined);
        }

        let mut out = String::from("`");
        for part in parts {
            match part {
                StringPart::Literal(s) => {
                    out.push_str(&escape_template_chunk(s));
                }
                StringPart::Interp(expr) => {
                    let rendered = self.emit_expr(expr, locals, pre, indent);
                    out.push_str("${");
                    out.push_str(&rendered);
                    out.push('}');
                }
            }
        }
        out.push('`');
        out
    }
}

#[derive(Clone, Copy)]
enum MatchTarget<'a> {
    Return,
    Void,
    Assign(&'a str),
}

fn emit_bindings_ordered(
    bindings: &[HirBinding],
    export: bool,
    indent: usize,
    emitter: &mut Emitter<'_>,
    out: &mut String,
) {
    // Emit functions first (they also hoist), then constant bindings in declaration order.
    for b in bindings {
        if matches!(b.value.node, Expr::Lambda { .. }) {
            emitter.emit_binding(b, export, indent, out);
        }
    }
    for b in bindings {
        if !matches!(b.value.node, Expr::Lambda { .. }) {
            emitter.emit_binding(b, export, indent, out);
        }
    }
}

fn collect_associated_methods(
    tm: &HirTypeModule,
    prefix: &[String],
    out: &mut BTreeMap<(String, String), Vec<String>>,
) {
    let mut cur = prefix.to_vec();
    cur.push(safe_js_ident(&tm.name));
    for b in &tm.bindings {
        let mut full = cur.clone();
        full.push(b.name.clone());
        out.insert((tm.name.clone(), b.name.clone()), full);
    }
    for nested in &tm.nested_modules {
        collect_associated_methods(nested, &cur, out);
    }
}

/// Lower Elm/Elmish-style `import web.Html`, `import web.Attr`, and `import web.Ui` references
/// directly onto `_roc.html.*`, `_roc.attr.*`, and `_roc.ui.*` in `@roc-forge/runtime`.
fn resolve_web_ui_builtin(module: &str, member: &str) -> Option<String> {
    match module {
        "Html" => {
            let js_member = match member {
                "main_" => "main",
                "svg_text" => "svgText",
                other => other,
            };
            Some(format!("_roc.html.{js_member}"))
        }
        "Attr" => {
            let js_member = match member {
                "type_" => "type",
                other => return Some(format!("_roc.attr.{}", to_camel_case(other))),
            };
            Some(format!("_roc.attr.{js_member}"))
        }
        "Ui" => Some(format!("_roc.ui.{}", to_camel_case(member))),
        _ => None,
    }
}

fn resolve_builtin_module_fn(path: &[String], member: &str, int64: Int64Mode) -> Option<&'static str> {
    match (path.iter().map(String::as_str).collect::<Vec<_>>().as_slice(), member) {
        (["Str"], "join_with") => Some("_roc.strJoinWith"),
        (["Str"], "from_utf8") => Some("_roc.strFromUtf8"),
        (["Str"], "from_utf8_lossy") => Some("_roc.strFromUtf8Lossy"),
        (["Str"], "to_utf8") => Some("_roc.strToUtf8"),
        (["Str"], "trim") => Some("_roc.strTrim"),
        (["Str"], "is_empty") => Some("_roc.strIsEmpty"),
        (["Str"], "starts_with") => Some("_roc.strStartsWith"),
        (["Str"], "ends_with") => Some("_roc.strEndsWith"),
        (["Str"], "contains") => Some("_roc.strContains"),
        (["Str"], "replace_each") => Some("_roc.strReplaceEach"),
        (["Str"], "split_on") => Some("_roc.strSplitOn"),
        (["Str"], "concat") => Some("_roc.strConcat"),
        (["Str"], "to_f64") => Some("_roc.strToF64"),
        (["Str"], "to_u64") => Some("_roc.strToU64"),
        (["Str"], "to_i64") => Some("_roc.strToI64"),
        (["Str"], "encode_uri_component") | (["Js"], "encode_uri") => {
            Some("_roc.strEncodeUriComponent")
        }
        (["Str"], "compare") => Some("_roc.strCompare"),
        (["List"], "with_capacity") => Some("_roc.listWithCapacity"),
        (["List"], "len") => Some(if int64 == Int64Mode::BigInt {
            "_roc.listLenBigInt"
        } else {
            "_roc.listLen"
        }),
        (["List"], "is_empty") => Some("_roc.listIsEmpty"),
        (["List"], "get") => Some("_roc.listGet"),
        (["List"], "first") => Some("_roc.listFirst"),
        (["List"], "last") => Some("_roc.listLast"),
        (["List"], "append") => Some("_roc.listAppend"),
        (["List"], "prepend") => Some("_roc.listPrepend"),
        (["List"], "concat") => Some("_roc.listConcat"),
        (["List"], "map") => Some("_roc.listMap"),
        (["List"], "map_with_index") => Some("_roc.listMapWithIndex"),
        (["List"], "keep_if") => Some("_roc.listKeepIf"),
        (["List"], "drop_if") => Some("_roc.listDropIf"),
        (["List"], "fold") => Some("_roc.listFold"),
        (["List"], "fold_rev") => Some("_roc.listFoldRev"),
        (["List"], "any") => Some("_roc.listAny"),
        (["List"], "all") => Some("_roc.listAll"),
        (["List"], "find_first") => Some("_roc.listFindFirst"),
        (["List"], "reverse") => Some("_roc.listReverse"),
        (["List"], "sublist") => Some("_roc.listSublist"),
        (["List"], "take_first") => Some("_roc.listTakeFirst"),
        (["List"], "drop_first") => Some("_roc.listDropFirst"),
        (["List"], "sort_with") => Some("_roc.listSortWith"),
        (["List"], "contains") => Some("_roc.listContains"),
        (["List"], "repeat") => Some("_roc.listRepeat"),
        (["Try"], "map_ok") => Some("_roc.tryMapOk"),
        (["Try"], "map_err") => Some("_roc.tryMapErr"),
        (["Try"], "ok_or" | "with_default") => Some("_roc.tryWithDefault"),
        (["Try"], "is_ok") => Some("_roc.tryIsOk"),
        (["Try"], "is_err") => Some("_roc.tryIsErr"),
        (["Bytes"], "empty") => Some("_roc.bytesEmpty"),
        (["Bytes"], "len") => Some("_roc.bytesLen"),
        (["Bytes"], "get") => Some("_roc.bytesGet"),
        (["Bytes"], "subarray") => Some("_roc.bytesSubarray"),
        (["Bytes"], "slice") => Some("_roc.bytesSlice"),
        (["Bytes"], "read_u32_le") => Some("_roc.bytesReadU32Le"),
        (["Num"], "to_str") => Some("_roc.numToStr"),
        (["Num" | "Js"], "to_fixed") => Some("_roc.numToFixed"),
        (["Num"], "compare") => Some("_roc.numCompare"),
        (["Num"], "abs") => Some("_roc.numAbs"),
        (["Num"], "min") => Some("_roc.numMin"),
        (["Num"], "max") => Some("_roc.numMax"),
        (["Num"], "round") => Some("_roc.numRound"),
        (["Num"], "floor") => Some("_roc.numFloor"),
        (["Num"], "ceiling") => Some("_roc.numCeiling"),
        (["Num"], "sqrt") => Some("_roc.numSqrt"),
        // Js interop helpers
        (["Js"], "from_nullable") => Some("_roc.jsFromNullable"),
        (["Js"], "is_null") => Some("_roc.jsIsNull"),
        (["Js"], "try_call") => Some("_roc.jsTryCall"),
        (["Js"], "try_call_1") => Some("_roc.jsTryCall1"),
        (["Js"], "to_f64") => Some("_roc.jsToF64"),
        (["Js"], "to_f64_try") => Some("_roc.jsToF64Try"),
        (["Js"], "to_u64") => Some("_roc.jsToU64"),
        (["Js"], "to_str") => Some("_roc.jsToStr"),
        (["Js"], "from_str" | "from_f64" | "from_bool") => Some("_roc.jsIdentity"),
        (["Js"], "round_u64") => Some("_roc.jsRoundU64"),
        (["Js"], "date_iso") => Some("_roc.jsDateIso"),
        (["Js"], "as_list" | "to_list") => Some("_roc.jsAsList"),
        (["Js"], "get_prop" | "get") => Some("_roc.jsGetProp"),
        (["Js"], "object_from_pairs") => Some("_roc.jsObjectFromPairs"),
        (["Js"], "event_target_value") => Some("_roc.jsEventTargetValue"),
        (["Js"], "event_target_checked") => Some("_roc.jsEventTargetChecked"),
        (["Js"], "event_detail") => Some("_roc.jsEventDetail"),
        (["Js"], "event_detail_str") => Some("_roc.jsEventDetailStr"),
        (["Js"], "event_scroll_top") => Some("_roc.jsEventScrollTop"),
        (["Js"], "event_client_height") => Some("_roc.jsEventClientHeight"),
        (["Js"], "event_scroll_height") => Some("_roc.jsEventScrollHeight"),
        (["Js"], "event_current_target") => Some("_roc.jsEventCurrentTarget"),
        (["Js"], "set_scroll_top") => Some("_roc.jsSetScrollTop"),
        (["Js"], "set_doc_attr") => Some("_roc.jsSetDocAttr"),
        (["Js"], "toggle_doc_class") => Some("_roc.jsToggleDocClass"),
        (["Js"], "hot_reload_css") => Some("_roc.jsHotReloadCss"),
        (["Js"], "reload_page") => Some("_roc.jsReloadPage"),
        // Json / JsJson helpers (`JsJson` avoids Roc 0.1.0's reserved `Json` builtin name)
        (["Json" | "JsJson"], "parse") => Some("_roc.jsonParse"),
        (["Json" | "JsJson"], "stringify") => Some("_roc.jsonStringify"),
        (["Json" | "JsJson"], "str_at") => Some("_roc.jsonStrAt"),
        (["Json" | "JsJson"], "bool_at") => Some("_roc.jsonBoolAt"),
        (["Json" | "JsJson"], "array_at") => Some("_roc.jsonArrayAt"),
        (["Json" | "JsJson"], "get_str") => Some("_roc.jsonGetStr"),
        (["Json" | "JsJson"], "get_f64") => Some("_roc.jsonGetF64"),
        (["Json" | "JsJson"], "get_u64") => Some("_roc.jsonGetU64"),
        (["Json" | "JsJson"], "get_bool") => Some("_roc.jsonGetBool"),
        (["Json" | "JsJson"], "get_dict") => Some("_roc.jsonGetDict"),
        (["Json" | "JsJson"], "get_list") => Some("_roc.jsonGetList"),
        // Intl formatting helpers
        (["Intl"], "format_int") => Some("_roc.intlFormatInt"),
        (["Intl"], "format_compact") => Some("_roc.intlFormatCompact"),
        (["Intl"], "format_usd") => Some("_roc.intlFormatUsd"),
        (["Intl"], "format_compact_usd") => Some("_roc.intlFormatCompactUsd"),
        (["Intl"], "format_dec") => Some("_roc.intlFormatDec"),
        // Dict / JsDict helpers
        (["Dict" | "JsDict"], "empty") => Some("_roc.dictEmpty"),
        (["Dict" | "JsDict"], "get") => Some("_roc.dictGet"),
        (["Dict" | "JsDict"], "insert") => Some("_roc.dictInsert"),
        (["Dict" | "JsDict"], "remove") => Some("_roc.dictRemove"),
        (["Dict" | "JsDict"], "keys") => Some("_roc.dictKeys"),
        (["Dict" | "JsDict"], "values") => Some("_roc.dictValues"),
        (["Dict" | "JsDict"], "entries") => Some("_roc.dictEntries"),
        (["Dict" | "JsDict"], "from_list") => Some("_roc.dictFromList"),
        (["Dict" | "JsDict"], "from_json") => Some("_roc.dictFromJson"),
        // Regex helpers
        (["Regex"], "test") => Some("_roc.regexTest"),
        (["Regex"], "replace_all") => Some("_roc.regexReplaceAll"),
        (["Regex"], "match_count") => Some("_roc.regexMatchCount"),
        _ => None,
    }
}

fn format_tag_ctor(tag: &str, args: &[String]) -> String {
    match args.len() {
        0 => format!("{{ tag: \"{tag}\" }}"),
        1 => format!("{{ tag: \"{tag}\", val: {} }}", args[0]),
        _ => format!("{{ tag: \"{tag}\", val: [{}] }}", args.join(", ")),
    }
}

fn emit_pattern_condition(
    pat: &Spanned<Pattern>,
    target: &str,
    int64: Int64Mode,
) -> Option<String> {
    match &pat.node {
        Pattern::Wildcard | Pattern::Ident(_) | Pattern::Unit => None,
        Pattern::Int(raw) => {
            if int64 == Int64Mode::BigInt {
                Some(format!("({target} === {raw} || {target} === {raw}n)"))
            } else {
                Some(format!("{target} === {raw}"))
            }
        }
        Pattern::String(s) => Some(format!("{target} === {}", js_string_literal(s))),
        Pattern::Bool(b) => Some(format!("{target} === {}", if *b { "true" } else { "false" })),
        Pattern::NominalUnwrap { inner, .. } => emit_pattern_condition(inner, target, int64),
        Pattern::Tag { name, args, .. } => {
            let mut checks = vec![format!("{target}.tag === \"{name}\"")];
            match args.len() {
                0 => {}
                1 => {
                    if let Some(c) =
                        emit_pattern_condition(&args[0], &format!("{target}.val"), int64)
                    {
                        checks.push(c);
                    }
                }
                _ => {
                    for (i, a) in args.iter().enumerate() {
                        if let Some(c) =
                            emit_pattern_condition(a, &format!("{target}.val[{i}]"), int64)
                        {
                            checks.push(c);
                        }
                    }
                }
            }
            Some(checks.join(" && "))
        }
        Pattern::Tuple(elems) => {
            let checks: Vec<String> = elems
                .iter()
                .enumerate()
                .filter_map(|(i, e)| emit_pattern_condition(e, &format!("{target}[{i}]"), int64))
                .collect();
            if checks.is_empty() {
                None
            } else {
                Some(checks.join(" && "))
            }
        }
        Pattern::Record(fields) => {
            let checks: Vec<String> = fields
                .iter()
                .filter_map(|f| {
                    f.pattern.as_ref().and_then(|p| {
                        emit_pattern_condition(p, &format!("{target}.{}", f.name), int64)
                    })
                })
                .collect();
            if checks.is_empty() {
                None
            } else {
                Some(checks.join(" && "))
            }
        }
        Pattern::Or(alts) => {
            let checks: Vec<String> = alts
                .iter()
                .filter_map(|a| emit_pattern_condition(a, target, int64))
                .collect();
            if checks.len() < alts.len() {
                None
            } else {
                Some(format!("({})", checks.join(" || ")))
            }
        }
        Pattern::List {
            before,
            rest,
            after,
        } => {
            let min_len = before.len() + after.len();
            let mut checks = vec![format!("Array.isArray({target})")];
            if rest.is_some() {
                checks.push(format!("{target}.length >= {min_len}"));
            } else {
                checks.push(format!("{target}.length === {min_len}"));
            }
            for (i, p) in before.iter().enumerate() {
                if let Some(c) = emit_pattern_condition(p, &format!("{target}[{i}]"), int64) {
                    checks.push(c);
                }
            }
            for (i, p) in after.iter().enumerate() {
                let from_end = after.len() - i;
                if let Some(c) = emit_pattern_condition(
                    p,
                    &format!("{target}[{target}.length - {from_end}]"),
                    int64,
                ) {
                    checks.push(c);
                }
            }
            Some(checks.join(" && "))
        }
        Pattern::As { pattern, .. } => emit_pattern_condition(pattern, target, int64),
    }
}

fn emit_pattern_bindings(pat: &Spanned<Pattern>, target: &str, out: &mut Vec<String>) {
    match &pat.node {
        Pattern::Wildcard
        | Pattern::Unit
        | Pattern::Int(_)
        | Pattern::String(_)
        | Pattern::Bool(_)
        | Pattern::Or(_) => {}
        Pattern::Ident(name) => {
            out.push(format!("const {} = {target};", safe_js_ident(name)));
        }
        Pattern::NominalUnwrap { inner, .. } => {
            emit_pattern_bindings(inner, target, out);
        }
        Pattern::Tag { args, .. } => match args.len() {
            0 => {}
            1 => emit_pattern_bindings(&args[0], &format!("{target}.val"), out),
            _ => {
                for (i, a) in args.iter().enumerate() {
                    emit_pattern_bindings(a, &format!("{target}.val[{i}]"), out);
                }
            }
        },
        Pattern::Tuple(elems) => {
            for (i, e) in elems.iter().enumerate() {
                emit_pattern_bindings(e, &format!("{target}[{i}]"), out);
            }
        }
        Pattern::Record(fields) => {
            for f in fields {
                let access = format!("{target}.{}", f.name);
                if let Some(sub) = &f.pattern {
                    emit_pattern_bindings(sub, &access, out);
                } else {
                    out.push(format!("const {} = {access};", safe_js_ident(&f.name)));
                }
            }
        }
        Pattern::List {
            before,
            rest,
            after,
        } => {
            for (i, p) in before.iter().enumerate() {
                emit_pattern_bindings(p, &format!("{target}[{i}]"), out);
            }
            if let Some(ListRest::Named(name)) = rest {
                let safe = safe_js_ident(name);
                if after.is_empty() {
                    out.push(format!("const {safe} = {target}.slice({});", before.len()));
                } else {
                    out.push(format!(
                        "const {safe} = {target}.slice({}, {target}.length - {});",
                        before.len(),
                        after.len()
                    ));
                }
            }
            for (i, p) in after.iter().enumerate() {
                let from_end = after.len() - i;
                emit_pattern_bindings(
                    p,
                    &format!("{target}[{target}.length - {from_end}]"),
                    out,
                );
            }
        }
        Pattern::As { pattern, name } => {
            out.push(format!("const {} = {target};", safe_js_ident(name)));
            emit_pattern_bindings(pattern, target, out);
        }
    }
}

fn bind_match_pattern_types(
    pat: &Spanned<Pattern>,
    scrut_ty: &Ty,
    env: &TypeEnv,
    locals: &mut BTreeMap<String, Ty>,
) {
    let resolved = env.resolve_alias(scrut_ty);
    match &pat.node {
        Pattern::As { pattern, name } => {
            locals.insert(name.clone(), resolved.clone());
            bind_match_pattern_types(pattern, resolved, env, locals);
        }
        Pattern::Tag { name, args, .. } => match resolved {
            Ty::Try { ok, err } => {
                if name == "Ok"
                    && let Some(a) = args.first()
                {
                    bind_pattern_types(a, ok, locals);
                } else if name == "Err"
                    && let Some(a) = args.first()
                {
                    bind_pattern_types(a, err, locals);
                }
            }
            Ty::TagUnion(variants) | Ty::OpenTagUnion(variants) => {
                if let Some((_, payload)) = variants.iter().find(|(v, _)| v == name) {
                    for (a, t) in args.iter().zip(payload.iter()) {
                        bind_pattern_types(a, t, locals);
                    }
                }
            }
            _ => {}
        },
        _ => bind_pattern_types(pat, resolved, locals),
    }
}

fn is_int64_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::Prim(p) if p.is_int64())
}

fn is_simple_inline_expr(expr: &Spanned<Expr>) -> bool {
    match &expr.node {
        Expr::Block(b) => b.stmts.is_empty() && b.tail.as_ref().is_some_and(|t| is_simple_inline_expr(t)),
        Expr::Match { .. } | Expr::Try(_) => false,
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            is_simple_inline_expr(then_branch)
                && else_branch.as_ref().is_some_and(|e| is_simple_inline_expr(e))
        }
        _ => true,
    }
}

pub fn js_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn escape_template_chunk(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            '$' if chars.get(i + 1) == Some(&'{') => out.push_str("\\$"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// Returns true when an expression contains a `Js.await!` / `Js.await` call outside nested lambdas.
fn expr_contains_js_await(expr: &Expr) -> bool {
    match expr {
        Expr::Call { callee, args } => {
            if let Expr::Qualified { path, member } = &callee.node
                && path.as_slice() == ["Js"]
                && matches!(member.as_str(), "await!" | "await")
            {
                return true;
            }
            expr_contains_js_await(&callee.node)
                || args.iter().any(|a| expr_contains_js_await(&a.node))
        }
        Expr::Block(block) => {
            block.stmts.iter().any(|s| match &s.node {
                Stmt::Let { value, .. }
                | Stmt::VarDecl { value, .. }
                | Stmt::VarAssign { value, .. }
                | Stmt::Return(value)
                | Stmt::Expr(value) => expr_contains_js_await(&value.node),
                Stmt::For { iter, body, .. } => {
                    expr_contains_js_await(&iter.node)
                        || expr_contains_js_await(&Expr::Block(body.clone()))
                }
                Stmt::While { cond, body } => {
                    expr_contains_js_await(&cond.node)
                        || expr_contains_js_await(&Expr::Block(body.clone()))
                }
                Stmt::Break => false,
            }) || block
                .tail
                .as_ref()
                .is_some_and(|t| expr_contains_js_await(&t.node))
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_js_await(&cond.node)
                || expr_contains_js_await(&then_branch.node)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| expr_contains_js_await(&e.node))
        }
        Expr::Match { scrutinee, arms } => {
            expr_contains_js_await(&scrutinee.node)
                || arms
                    .iter()
                    .any(|arm| expr_contains_js_await(&arm.body.node))
        }
        Expr::Binary { lhs, rhs, .. } => {
            expr_contains_js_await(&lhs.node) || expr_contains_js_await(&rhs.node)
        }
        Expr::Unary { expr: inner, .. }
        | Expr::Try(inner)
        | Expr::FieldAccess { target: inner, .. }
        | Expr::TupleIndex { target: inner, .. }
        | Expr::NominalWrap { inner, .. } => expr_contains_js_await(&inner.node),
        Expr::MethodCall { receiver, args, .. } => {
            expr_contains_js_await(&receiver.node)
                || args.iter().any(|a| expr_contains_js_await(&a.node))
        }
        Expr::List(items) | Expr::Tuple(items) => {
            items.iter().any(|e| expr_contains_js_await(&e.node))
        }
        Expr::Record { spread, fields } => {
            spread
                .as_ref()
                .is_some_and(|s| expr_contains_js_await(&s.node))
                || fields
                    .iter()
                    .any(|f| expr_contains_js_await(&f.value.node))
        }
        _ => false,
    }
}

pub fn safe_js_ident(name: &str) -> String {
    let mangled = if name.contains('!') {
        name.replace('!', "_bang")
    } else {
        name.to_string()
    };
    match mangled.as_str() {
        "break" | "case" | "catch" | "class" | "const" | "continue" | "debugger" | "default"
        | "delete" | "do" | "else" | "enum" | "export" | "extends" | "false" | "finally"
        | "for" | "function" | "if" | "import" | "in" | "instanceof" | "let" | "new" | "null"
        | "return" | "super" | "switch" | "this" | "throw" | "true" | "try" | "typeof"
        | "var" | "void" | "while" | "with" | "yield" | "await" | "static" | "implements"
        | "interface" | "package" | "private" | "protected" | "public" => {
            format!("r_{mangled}")
        }
        _ => mangled,
    }
}
