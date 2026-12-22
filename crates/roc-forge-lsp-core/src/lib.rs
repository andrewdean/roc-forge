#![forbid(unsafe_code)]
//! `roc-forge-lsp-core`: Transport-agnostic, `wasm32`-clean Language Server analysis engine
//! for Roc 0.1.0, UDFs, SQL DSL, Model DAGs, Flows, Procedures, and HTML DSL.

pub mod protocol;
pub mod scope;
pub mod sql_embed;

use std::collections::BTreeMap;

use roc_forge_catalog::{
    BUILTIN_CATALOG, lookup_function, lookup_module, parse_extension_doc_signature,
};
use roc_forge_hir::{Int64Mode, ProjectConfig, lower_module};
use roc_forge_script::{
    CapabilityProfile, EvalBudget, ExtensionMeta, HostRegistry, ScriptContext,
};
use roc_forge_sql::{
    Materialization, ModelDef, ModelId, SqlCompileContext, SqlDialect, SqlQuerySpec,
    ValidatedModelDag, compile_sql_query, extract_dag_column_lineage, extract_sql_column_lineage,
};
use roc_forge_syntax::{
    BytePos, DocComment, LossyParseResult, Span, ast::TopLevelItem, parse_module_lossy,
};
use roc_forge_types::{SemanticDiagnostic, TypedModule, check_semantics, typecheck_module};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::protocol::{
    CodeAction, CodeLens, Command, CompletionItem, Diagnostic, DiagnosticSeverity, DocumentSymbol,
    Hover, INLAY_HINT_TYPE, INSERT_TEXT_FORMAT_SNIPPET, InlayHint, Location, MarkupContent,
    ParameterInformation, Position, Range, SemanticTokens, SignatureHelp, SignatureInformation,
    TextEdit, WorkspaceEdit, completion_kind, symbol_kind,
};
use crate::sql_embed::{DocumentDomainIndex, EmbeddedSqlKind, extract_domain_index};

/// Analyzed state of one open/indexed Roc document.
#[derive(Debug, Clone)]
pub struct DocumentState {
    pub uri: String,
    pub text: String,
    pub parsed: LossyParseResult,
    pub typed: Option<TypedModule>,
    pub semantic_diagnostics: Vec<SemanticDiagnostic>,
    pub domain: DocumentDomainIndex,
}

/// Preview payload returned by `rocForge/compileSqlPreview` (works identically in native & wasm32).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlPreviewResult {
    pub dialect: String,
    pub models_compiled: Vec<CompiledModelPreview>,
    pub ad_hoc_queries: Vec<CompiledAdHocSql>,
    pub mermaid_dag: Option<String>,
    pub column_lineage: Value,
    pub warnings: Vec<String>,
}

/// Single compiled model entry in [`SqlPreviewResult`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledModelPreview {
    pub name: String,
    pub materialization: String,
    pub compiled_sql: String,
    pub refs: Vec<String>,
}

/// Single compiled ad-hoc `Sql.query`/`Sql.raw` entry in [`SqlPreviewResult`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledAdHocSql {
    pub sql: String,
    pub compiled_sql: String,
    pub params: Vec<String>,
    pub syntax_error: Option<String>,
}

/// Pure `roc-forge-eval` dry-run preview (works identically in native & wasm32).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PureEvalPreview {
    pub ok: bool,
    pub value_json: Option<Value>,
    pub error: Option<String>,
    pub steps: u64,
}

/// Workspace-wide incremental analysis engine shared by native `roc-forge lsp` and `roc-forge-lsp-wasm`.
#[derive(Debug, Default)]
pub struct WorkspaceState {
    documents: BTreeMap<String, DocumentState>,
    extensions: Vec<ExtensionMeta>,
    /// Catalog table -> columns map (sourced from local ODCS/Parquet or connected Portal `/api/sql/schema`).
    catalog_schemas: BTreeMap<String, Vec<String>>,
    /// Active SQL dialect for hover & previews.
    active_dialect: String,
}

impl WorkspaceState {
    /// Creates an empty workspace state defaulting to the `datafusion` SQL dialect.
    #[must_use]
    pub fn new() -> Self {
        Self {
            documents: BTreeMap::new(),
            extensions: Vec::new(),
            catalog_schemas: BTreeMap::new(),
            active_dialect: "datafusion".to_owned(),
        }
    }

    /// Registers discovered `roc-forge-ext-*` or Portal MCP extension metadata for completions & hover.
    pub fn set_extensions(&mut self, extensions: Vec<ExtensionMeta>) {
        self.extensions = extensions;
    }

    /// Returns currently registered extension manifests.
    #[must_use]
    pub fn extensions(&self) -> &[ExtensionMeta] {
        &self.extensions
    }

    /// Registers table -> columns metadata (from local files, ODCS contracts, or Portal Meta-Catalog).
    pub fn register_catalog_schema(&mut self, table: impl Into<String>, columns: Vec<String>) {
        self.catalog_schemas.insert(table.into(), columns);
    }

    /// Sets active SQL dialect (`datafusion`, `databricks`, `snowflake`, `postgres`, `duckdb`).
    pub fn set_active_dialect(&mut self, dialect: impl Into<String>) {
        self.active_dialect = dialect.into();
    }

    /// Returns a stored document by URI.
    #[must_use]
    pub fn document(&self, uri: &str) -> Option<&DocumentState> {
        self.documents.get(uri)
    }

    /// Lists all indexed document URIs.
    pub fn document_uris(&self) -> impl Iterator<Item = &str> {
        self.documents.keys().map(String::as_str)
    }

    /// Inserts or updates a document and returns all computed LSP diagnostics (syntax + semantic + embedded SQL + Model.ref).
    pub fn upsert_document(&mut self, uri: impl Into<String>, text: impl Into<String>) -> Vec<Diagnostic> {
        let uri = uri.into();
        let text = text.into();
        let parsed = parse_module_lossy(&text);
        let domain = extract_domain_index(&parsed.module);

        let module_name = module_name_from_uri(&uri);
        let config = ProjectConfig::default();
        let (typed, semantic_diagnostics) = match lower_module(&module_name, &parsed.module, &config) {
            Ok(hir) => {
                let tm = typecheck_module(hir, Int64Mode::Number);
                let sem = check_semantics(&tm);
                (Some(tm), sem)
            }
            Err(_) => (None, Vec::new()),
        };

        let state = DocumentState {
            uri: uri.clone(),
            text,
            parsed,
            typed,
            semantic_diagnostics,
            domain,
        };
        self.documents.insert(uri.clone(), state);
        self.diagnostics_for(&uri)
    }

    /// Removes a closed document from the workspace cache.
    pub fn remove_document(&mut self, uri: &str) {
        self.documents.remove(uri);
    }

    /// Computes full LSP diagnostics for `uri` (including cross-file `Model.ref` checks).
    #[must_use]
    pub fn diagnostics_for(&self, uri: &str) -> Vec<Diagnostic> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let idx = &doc.parsed.line_index;

        // 1. Syntax diagnostics.
        for err in &doc.parsed.errors {
            out.push(Diagnostic {
                range: idx.range(&doc.text, err.span).into(),
                severity: DiagnosticSeverity::ERROR,
                code: Some("roc-syntax".to_owned()),
                source: "roc-forge".to_owned(),
                message: err.message.clone(),
                data: None,
            });
        }

        // 2. Semantic diagnostics (with optional typo quick-fix data).
        for sem in &doc.semantic_diagnostics {
            let msg = match &sem.hint {
                Some(h) => format!("{} (hint: {h})", sem.message),
                None => sem.message.clone(),
            };
            let data = sem.hint.as_ref().and_then(|h| {
                // Extract `did you mean \`foo\`?` suggestion for quick-fix CodeActions.
                let start = h.find('`')? + 1;
                let end = h[start..].find('`')? + start;
                Some(json!({ "replacement": &h[start..end] }))
            });
            out.push(Diagnostic {
                range: idx.range(&doc.text, sem.span).into(),
                severity: DiagnosticSeverity::ERROR,
                code: Some("roc-semantic".to_owned()),
                source: "roc-forge".to_owned(),
                message: msg,
                data,
            });
        }

        // 3. Embedded SQL syntax & unbound `:param` diagnostics.
        for site in &doc.domain.sql_sites {
            if let Some(sql_err) = &site.syntax_error {
                out.push(Diagnostic {
                    range: idx.range(&doc.text, site.sql_span).into(),
                    severity: DiagnosticSeverity::ERROR,
                    code: Some("roc-sql-syntax".to_owned()),
                    source: "roc-forge-sql".to_owned(),
                    message: format!("Embedded SQL syntax error: {sql_err}"),
                    data: None,
                });
            }
            for param in &site.unbound_params {
                out.push(Diagnostic {
                    range: idx.range(&doc.text, site.call_span).into(),
                    severity: DiagnosticSeverity::ERROR,
                    code: Some("roc-sql-unbound-param".to_owned()),
                    source: "roc-forge-sql".to_owned(),
                    message: format!(
                        "SQL parameter `:{param}` is not declared in the `params` record"
                    ),
                    data: None,
                });
            }
        }

        // 4. Cross-workspace `Model.ref("...")` validation (warning when workspace has models).
        let all_known_models: std::collections::BTreeSet<&str> = self
            .documents
            .values()
            .flat_map(|d| d.domain.models.iter().map(|m| m.name.as_str()))
            .collect();
        if !all_known_models.is_empty() {
            for r in &doc.domain.model_refs {
                if !all_known_models.contains(r.target_model.as_str()) {
                    out.push(Diagnostic {
                        range: idx.range(&doc.text, r.span).into(),
                        severity: DiagnosticSeverity::WARNING,
                        code: Some("roc-sql-unresolved-ref".to_owned()),
                        source: "roc-forge-sql".to_owned(),
                        message: format!(
                            "Model reference `{}` not found in currently indexed workspace models",
                            r.target_model
                        ),
                        data: None,
                    });
                }
            }
        }

        out
    }

    /// Computes markdown hover documentation for the symbol under `pos`.
    #[must_use]
    pub fn hover(&self, uri: &str, pos: Position) -> Option<Hover> {
        let doc = self.documents.get(uri)?;
        let byte_pos = doc.parsed.line_index.byte_pos(&doc.text, pos.into());

        // 1. Hover over a `Model.ref("name")` string shows upstream model SQL preview.
        if let Some(mref) = doc
            .domain
            .model_refs
            .iter()
            .find(|r| span_contains(r.span, byte_pos))
        {
            if let Some((target_uri, model)) = self.find_model(&mref.target_model) {
                let sql_preview = model.sql.as_deref().unwrap_or("(dynamic SQL)");
                let mat = model.materialization.as_deref().unwrap_or("view");
                return Some(Hover {
                    contents: MarkupContent::markdown(format!(
                        "### Model `{}` (`{mat}`)\nDefined in `{target_uri}`\n\n```sql\n{sql_preview}\n```",
                        model.name
                    )),
                    range: Some(doc.parsed.line_index.range(&doc.text, mref.span).into()),
                });
            }
        }

        // 2. Qualified `Module.member` hover (built-in catalog + dynamic host extensions).
        if let Some((module, member, word_span)) = qualified_ident_at(&doc.text, byte_pos.0 as usize) {
            if let Some(fn_doc) = lookup_function(&module, &member) {
                let mut md = format!("```roc\n{}\n```\n\n{}", fn_doc.signature, fn_doc.doc);
                if !fn_doc.params.is_empty() {
                    md.push_str("\n\n**Parameters:**\n");
                    for p in fn_doc.params {
                        md.push_str(&format!("- `{}` (`{}`): {}\n", p.name, p.ty, p.doc));
                    }
                }
                return Some(Hover {
                    contents: MarkupContent::markdown(md),
                    range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
                });
            }
            for ext in &self.extensions {
                if let Some(ef) = ext
                    .functions
                    .iter()
                    .find(|f| f.module == module && f.function == member)
                {
                    let parsed = parse_extension_doc_signature(&ef.doc);
                    let params_s = parsed
                        .params
                        .iter()
                        .map(|(n, t)| format!("{n}: {t}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let ret_s = parsed.returns.as_deref().unwrap_or("Try(Value, Str)");
                    return Some(Hover {
                        contents: MarkupContent::markdown(format!(
                            "```roc\n{module}.{member} : ({params_s}) -> {ret_s}\n```\n\n{}\n\n*Extension `{}` v{}*",
                            parsed.summary, ext.name, ext.version
                        )),
                        range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
                    });
                }
            }
            // Record field hover on local parameter/binding (e.g. `cfg.dialect`, `staged.stage_table`)!
            if let Some(local) =
                scope::resolve_local_binding(&doc.parsed.module, doc.typed.as_ref(), byte_pos, &module)
            {
                let field_ty = local
                    .fields
                    .get(&member)
                    .map_or("_", String::as_str);
                return Some(Hover {
                    contents: MarkupContent::markdown(format!(
                        "```roc\n{module}.{member} : {field_ty}\n```\n\n*field on `{module}` ({})*",
                        local.kind.label()
                    )),
                    range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
                });
            }
        }

        // 3. Single word hover: built-in module, local parameter/binding, or top-level binding with Ty + doc comment.
        let (word, word_span) = ident_at(&doc.text, byte_pos.0 as usize)?;
        if let Some(mod_doc) = lookup_module(&word) {
            let fn_list = if mod_doc.functions.is_empty() {
                String::new()
            } else {
                let names = mod_doc
                    .functions
                    .iter()
                    .map(|f| format!("`{}`", f.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("\n\n**Members:** {names}")
            };
            return Some(Hover {
                contents: MarkupContent::markdown(format!(
                    "### Module `{}`\n{}{fn_list}",
                    mod_doc.name, mod_doc.doc
                )),
                range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
            });
        }

        if let Some(local) =
            scope::resolve_local_binding(&doc.parsed.module, doc.typed.as_ref(), byte_pos, &word)
        {
            return Some(Hover {
                contents: MarkupContent::markdown(format!(
                    "```roc\n{} : {}\n```\n\n*{}*",
                    local.name,
                    local.ty_display,
                    local.kind.label()
                )),
                range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
            });
        }

        if let Some(sig) =
            scope::infer_top_level_signature(&doc.parsed.module, doc.typed.as_ref(), &word)
        {
            let doc_comment = doc_comment_for_binding(doc, &word)
                .map(|c| format!("\n\n{c}"))
                .unwrap_or_default();
            return Some(Hover {
                contents: MarkupContent::markdown(format!("```roc\n{word} : {sig}\n```{doc_comment}")),
                range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
            });
        }

        if let Some(typed) = &doc.typed {
            if let Some(ty) = typed.env.bindings.get(&word) {
                let doc_comment = doc_comment_for_binding(doc, &word)
                    .map(|c| format!("\n\n{c}"))
                    .unwrap_or_default();
                return Some(Hover {
                    contents: MarkupContent::markdown(format!("```roc\n{word} : {ty}\n```{doc_comment}")),
                    range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
                });
            }
            if let Some(alias_ty) = typed.env.aliases.get(&word) {
                return Some(Hover {
                    contents: MarkupContent::markdown(format!("```roc\n{word} : {alias_ty}\n```")),
                    range: Some(doc.parsed.line_index.range(&doc.text, word_span).into()),
                });
            }
        }

        None
    }

    /// Computes context-aware completions (Module members, top-level modules, locals, Model.ref names, SQL schema columns).
    #[must_use]
    pub fn completions(&self, uri: &str, pos: Position) -> Vec<CompletionItem> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let byte_pos = doc.parsed.line_index.byte_pos(&doc.text, pos.into());
        let offset = (byte_pos.0 as usize).min(doc.text.len());
        let prefix_before = &doc.text[..offset];

        // 1. Inside an embedded SQL string -> offer SQL keywords + workspace models + catalog tables/columns!
        if doc
            .domain
            .sql_sites
            .iter()
            .any(|s| span_contains(s.sql_span, byte_pos))
        {
            return self.sql_string_completions();
        }

        // 2. Inside `Model.ref("...")` -> offer all workspace model names!
        if let Some(tail) = prefix_before.rsplit_once("Model.ref(\"")
            && !tail.1.contains('"')
        {
            return self
                .documents
                .values()
                .flat_map(|d| d.domain.models.iter())
                .map(|m| CompletionItem {
                    label: m.name.clone(),
                    kind: completion_kind::STRUCT,
                    detail: Some(format!(
                        "Model ({})",
                        m.materialization.as_deref().unwrap_or("view")
                    )),
                    documentation: m
                        .sql
                        .as_ref()
                        .map(|s| MarkupContent::markdown(format!("```sql\n{s}\n```"))),
                    insert_text: None,
                    insert_text_format: None,
                })
                .collect();
        }

        // 3. Qualified member completion after `Module.` (e.g. `Model.`, `Flow.`, `Html.`, `K8s.`).
        if let Some(module_prefix) = trailing_module_dot(prefix_before) {
            let mut items = Vec::new();
            if let Some(mod_doc) = lookup_module(module_prefix) {
                for func in mod_doc.functions {
                    items.push(CompletionItem {
                        label: func.name.to_owned(),
                        kind: completion_kind::FUNCTION,
                        detail: Some(func.signature.to_owned()),
                        documentation: Some(MarkupContent::markdown(func.doc)),
                        insert_text: func.snippet.map(str::to_owned),
                        insert_text_format: func.snippet.map(|_| INSERT_TEXT_FORMAT_SNIPPET),
                    });
                }
            }
            for ext in &self.extensions {
                for ef in &ext.functions {
                    if ef.module == module_prefix {
                        items.push(CompletionItem {
                            label: ef.function.clone(),
                            kind: completion_kind::FUNCTION,
                            detail: Some(format!("{} (ext: {})", ef.module, ext.name)),
                            documentation: Some(MarkupContent::markdown(&ef.doc)),
                            insert_text: None,
                            insert_text_format: None,
                        });
                    }
                }
            }
            if !items.is_empty() {
                return items;
            }
        }

        // 4. General completions: built-in modules + registered extensions + document bindings.
        let mut items = Vec::new();
        for mod_doc in BUILTIN_CATALOG {
            items.push(CompletionItem {
                label: mod_doc.name.to_owned(),
                kind: completion_kind::MODULE,
                detail: Some(format!("{:?}", mod_doc.category)),
                documentation: Some(MarkupContent::markdown(mod_doc.doc)),
                insert_text: None,
                insert_text_format: None,
            });
        }
        for ext in &self.extensions {
            for m in &ext.modules {
                items.push(CompletionItem {
                    label: m.clone(),
                    kind: completion_kind::MODULE,
                    detail: Some(format!("Extension `{}` v{}", ext.name, ext.version)),
                    documentation: Some(MarkupContent::markdown(&ext.description)),
                    insert_text: None,
                    insert_text_format: None,
                });
            }
        }
        if let Some(typed) = &doc.typed {
            for (name, ty) in &typed.env.bindings {
                items.push(CompletionItem {
                    label: name.clone(),
                    kind: completion_kind::VARIABLE,
                    detail: Some(ty.to_string()),
                    documentation: None,
                    insert_text: None,
                    insert_text_format: None,
                });
            }
        }
        items
    }

    fn sql_string_completions(&self) -> Vec<CompletionItem> {
        let mut items = Vec::new();
        for kw in [
            "SELECT", "FROM", "WHERE", "GROUP BY", "ORDER BY", "HAVING", "JOIN", "LEFT JOIN",
            "WITH", "AS", "QUALIFY", "WINDOW", "OVER", "PARTITION BY", "UNION ALL",
        ] {
            items.push(CompletionItem {
                label: kw.to_owned(),
                kind: completion_kind::KEYWORD,
                detail: Some("SQL keyword".to_owned()),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
            });
        }
        for doc in self.documents.values() {
            for model in &doc.domain.models {
                items.push(CompletionItem {
                    label: format!("ref.{}", model.name),
                    kind: completion_kind::STRUCT,
                    detail: Some("Workspace SQL Model".to_owned()),
                    documentation: model
                        .sql
                        .as_ref()
                        .map(|s| MarkupContent::markdown(format!("```sql\n{s}\n```"))),
                    insert_text: None,
                    insert_text_format: None,
                });
            }
        }
        for (table, cols) in &self.catalog_schemas {
            items.push(CompletionItem {
                label: table.clone(),
                kind: completion_kind::STRUCT,
                detail: Some(format!("Catalog table ({} cols)", cols.len())),
                documentation: Some(MarkupContent::markdown(format!(
                    "**Columns:** {}",
                    cols.join(", ")
                ))),
                insert_text: None,
                insert_text_format: None,
            });
            for col in cols {
                items.push(CompletionItem {
                    label: col.clone(),
                    kind: completion_kind::FIELD,
                    detail: Some(format!("Column on `{table}`")),
                    documentation: None,
                    insert_text: None,
                    insert_text_format: None,
                });
            }
        }
        items
    }

    /// Computes LSP signature help when the cursor is inside `Module.fn(arg1, ...)`.
    #[must_use]
    pub fn signature_help(&self, uri: &str, pos: Position) -> Option<SignatureHelp> {
        let doc = self.documents.get(uri)?;
        let byte_pos = doc.parsed.line_index.byte_pos(&doc.text, pos.into());
        let offset = (byte_pos.0 as usize).min(doc.text.len());
        let prefix = &doc.text[..offset];

        // Scan backwards for unmatched `(`.
        let mut depth = 0i32;
        let mut commas = 0u32;
        let mut open_idx = None;
        for (i, ch) in prefix.char_indices().rev() {
            match ch {
                ')' => depth += 1,
                '(' => {
                    if depth == 0 {
                        open_idx = Some(i);
                        break;
                    }
                    depth -= 1;
                }
                ',' if depth == 0 => commas += 1,
                _ => {}
            }
        }
        let open_idx = open_idx?;
        let before_paren = prefix[..open_idx].trim_end();
        let (module, member, _) = qualified_ident_at(before_paren, before_paren.len().saturating_sub(1))?;

        if let Some(fn_doc) = lookup_function(&module, &member) {
            return Some(SignatureHelp {
                signatures: vec![SignatureInformation {
                    label: fn_doc.signature.to_owned(),
                    documentation: Some(MarkupContent::markdown(fn_doc.doc)),
                    parameters: fn_doc
                        .params
                        .iter()
                        .map(|p| ParameterInformation {
                            label: format!("{}: {}", p.name, p.ty),
                            documentation: Some(MarkupContent::markdown(p.doc)),
                        })
                        .collect(),
                }],
                active_signature: 0,
                active_parameter: commas,
            });
        }

        for ext in &self.extensions {
            if let Some(ef) = ext
                .functions
                .iter()
                .find(|f| f.module == module && f.function == member)
            {
                let parsed = parse_extension_doc_signature(&ef.doc);
                let params: Vec<ParameterInformation> = parsed
                    .params
                    .iter()
                    .map(|(n, t)| ParameterInformation {
                        label: format!("{n}: {t}"),
                        documentation: None,
                    })
                    .collect();
                let sig_label = format!(
                    "{module}.{member}({}) -> {}",
                    params
                        .iter()
                        .map(|p| p.label.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    parsed.returns.as_deref().unwrap_or("Try(Value, Str)")
                );
                return Some(SignatureHelp {
                    signatures: vec![SignatureInformation {
                        label: sig_label,
                        documentation: Some(MarkupContent::markdown(parsed.summary)),
                        parameters: params,
                    }],
                    active_signature: 0,
                    active_parameter: commas,
                });
            }
        }

        None
    }

    /// Resolves Go-to-Definition for local/cross-file bindings AND `Model.ref("...")` calls!
    #[must_use]
    pub fn goto_definition(&self, uri: &str, pos: Position) -> Option<Location> {
        let doc = self.documents.get(uri)?;
        let byte_pos = doc.parsed.line_index.byte_pos(&doc.text, pos.into());

        // 1. Cross-file `Model.ref("upstream")` -> `Model.define({ name: "upstream" })`!
        if let Some(mref) = doc
            .domain
            .model_refs
            .iter()
            .find(|r| span_contains(r.span, byte_pos))
        {
            if let Some((target_uri, model)) = self.find_model(&mref.target_model)
                && let Some(target_doc) = self.documents.get(target_uri)
            {
                return Some(Location {
                    uri: target_uri.to_owned(),
                    range: target_doc.parsed.line_index.range(&target_doc.text, model.span).into(),
                });
            }
        }

        // 2. Local lexical binding (lambda parameter, `let`, `var`, `match` pattern, `for` var).
        let (word, _) = ident_at(&doc.text, byte_pos.0 as usize)?;
        if let Some(local) =
            scope::resolve_local_binding(&doc.parsed.module, doc.typed.as_ref(), byte_pos, &word)
        {
            return Some(Location {
                uri: uri.to_owned(),
                range: doc
                    .parsed
                    .line_index
                    .range(&doc.text, local.def_span)
                    .into(),
            });
        }

        // 3. Local or workspace top-level binding/type-module definition.
        if let Some(span) = find_item_def_span(doc, &word) {
            return Some(Location {
                uri: uri.to_owned(),
                range: doc.parsed.line_index.range(&doc.text, span).into(),
            });
        }
        for (other_uri, other_doc) in &self.documents {
            if other_uri == uri {
                continue;
            }
            if let Some(span) = find_item_def_span(other_doc, &word) {
                return Some(Location {
                    uri: other_uri.clone(),
                    range: other_doc.parsed.line_index.range(&other_doc.text, span).into(),
                });
            }
        }

        None
    }

    /// Finds workspace-wide references (including downstream `Model.ref` impact references).
    #[must_use]
    pub fn references(&self, uri: &str, pos: Position) -> Vec<Location> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let byte_pos = doc.parsed.line_index.byte_pos(&doc.text, pos.into());

        // If cursor is on a Model name or `Model.ref`, find all Model.ref sites across workspace!
        if let Some(model_name) = doc
            .domain
            .model_refs
            .iter()
            .find(|r| span_contains(r.span, byte_pos))
            .map(|r| r.target_model.as_str())
            .or_else(|| {
                doc.domain
                    .models
                    .iter()
                    .find(|m| span_contains(m.span, byte_pos))
                    .map(|m| m.name.as_str())
            })
        {
            let mut locs = Vec::new();
            for (d_uri, d) in &self.documents {
                for r in &d.domain.model_refs {
                    if r.target_model == model_name {
                        locs.push(Location {
                            uri: d_uri.clone(),
                            range: d.parsed.line_index.range(&d.text, r.span).into(),
                        });
                    }
                }
            }
            if !locs.is_empty() {
                return locs;
            }
        }

        let Some((word, _)) = ident_at(&doc.text, byte_pos.0 as usize) else {
            return Vec::new();
        };
        // If the cursor is on a local lexical binding (e.g. `cfg` in `build_wap_flow = |cfg|`),
        // scope references cleanly to its enclosing lexical scope!
        if let Some(local) =
            scope::resolve_local_binding(&doc.parsed.module, doc.typed.as_ref(), byte_pos, &word)
        {
            let scope_start = local.scope_span.start.0 as usize;
            let scope_end = (local.scope_span.end.0 as usize).min(doc.text.len());
            return find_ident_occurrences(&doc.text, &word)
                .into_iter()
                .filter(|(s, e)| *s >= scope_start && *e <= scope_end)
                .map(|(start, end)| Location {
                    uri: uri.to_owned(),
                    range: doc
                        .parsed
                        .line_index
                        .range(
                            &doc.text,
                            Span::new(
                                u32::try_from(start).unwrap_or(0),
                                u32::try_from(end).unwrap_or(0),
                            ),
                        )
                        .into(),
                })
                .collect();
        }
        let mut locs = Vec::new();
        for (d_uri, d) in &self.documents {
            for (start, end) in find_ident_occurrences(&d.text, &word) {
                locs.push(Location {
                    uri: d_uri.clone(),
                    range: d
                        .parsed
                        .line_index
                        .range(
                            &d.text,
                            Span::new(
                                u32::try_from(start).unwrap_or(0),
                                u32::try_from(end).unwrap_or(0),
                            ),
                        )
                        .into(),
                });
            }
        }
        locs
    }

    /// Builds hierarchical LSP `DocumentSymbols` for the editor Outline view.
    #[must_use]
    pub fn document_symbols(&self, uri: &str) -> Vec<DocumentSymbol> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let idx = &doc.parsed.line_index;
        let mut out = Vec::new();

        for item in &doc.parsed.module.items {
            let range: Range = idx.range(&doc.text, item.span).into();
            match &item.node {
                TopLevelItem::ValueDef { name, .. } => {
                    let detail = doc
                        .typed
                        .as_ref()
                        .and_then(|t| t.env.bindings.get(name))
                        .map(ToString::to_string);
                    out.push(DocumentSymbol {
                        name: name.clone(),
                        detail,
                        kind: symbol_kind::FUNCTION,
                        range,
                        selection_range: range,
                        children: Vec::new(),
                    });
                }
                TopLevelItem::TypeAlias(ta) => {
                    out.push(DocumentSymbol {
                        name: ta.name.clone(),
                        detail: Some("type alias".to_owned()),
                        kind: symbol_kind::STRUCT,
                        range,
                        selection_range: range,
                        children: Vec::new(),
                    });
                }
                TopLevelItem::TypeModule(tm) => {
                    let children = tm
                        .members
                        .iter()
                        .filter_map(|sub| match &sub.node {
                            TopLevelItem::ValueDef { name, .. } => {
                                let r: Range = idx.range(&doc.text, sub.span).into();
                                Some(DocumentSymbol {
                                    name: name.clone(),
                                    detail: None,
                                    kind: symbol_kind::FUNCTION,
                                    range: r,
                                    selection_range: r,
                                    children: Vec::new(),
                                })
                            }
                            _ => None,
                        })
                        .collect();
                    out.push(DocumentSymbol {
                        name: tm.name.clone(),
                        detail: Some("type module".to_owned()),
                        kind: symbol_kind::MODULE,
                        range,
                        selection_range: range,
                        children,
                    });
                }
                TopLevelItem::Expect(_) => {
                    out.push(DocumentSymbol {
                        name: "expect".to_owned(),
                        detail: Some("inline test".to_owned()),
                        kind: symbol_kind::EVENT,
                        range,
                        selection_range: range,
                        children: Vec::new(),
                    });
                }
                TopLevelItem::TypeAnnotation { .. } => {}
            }
        }
        out
    }

    /// Generates actionable inline `CodeLenses` for expects, `Model.unit_test`, UDFs, Models, and Flows.
    #[must_use]
    pub fn code_lenses(&self, uri: &str) -> Vec<CodeLens> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let idx = &doc.parsed.line_index;
        let mut lenses = Vec::new();

        for (i, &span) in doc.domain.expect_spans.iter().enumerate() {
            lenses.push(CodeLens {
                range: idx.range(&doc.text, span).into(),
                command: Some(Command {
                    title: "▶ Run expect".to_owned(),
                    command: "rocForge.runExpect".to_owned(),
                    arguments: vec![json!({ "uri": uri, "index": i })],
                }),
            });
        }

        for ut in &doc.domain.unit_tests {
            lenses.push(CodeLens {
                range: idx.range(&doc.text, ut.span).into(),
                command: Some(Command {
                    title: format!("▶ Test `{}` in DataFusion", ut.test_name),
                    command: "rocForge.runSqlUnitTest".to_owned(),
                    arguments: vec![json!({ "uri": uri, "testName": ut.test_name })],
                }),
            });
        }

        for model in &doc.domain.models {
            let range: Range = idx.range(&doc.text, model.span).into();
            lenses.push(CodeLens {
                range,
                command: Some(Command {
                    title: format!("📊 Preview SQL & Lineage ({})", model.name),
                    command: "rocForge.previewSqlModel".to_owned(),
                    arguments: vec![json!({ "uri": uri, "modelName": model.name })],
                }),
            });
        }

        for udf in &doc.domain.udfs {
            let range: Range = idx.range(&doc.text, udf.span).into();
            lenses.push(CodeLens {
                range,
                command: Some(Command {
                    title: format!("⚡ Test UDF `{}` ({})", udf.name, udf.kind),
                    command: "rocForge.openUdfWorkbench".to_owned(),
                    arguments: vec![json!({ "uri": uri, "udfName": udf.name, "udfKind": udf.kind })],
                }),
            });
            lenses.push(CodeLens {
                range,
                command: Some(Command {
                    title: "🚀 Deploy Draft to Portal".to_owned(),
                    command: "porticoStudio.deployUdfDraft".to_owned(),
                    arguments: vec![json!({ "uri": uri, "udfName": udf.name, "udfKind": udf.kind })],
                }),
            });
        }

        for flow in &doc.domain.flows {
            let range: Range = idx.range(&doc.text, flow.span).into();
            lenses.push(CodeLens {
                range,
                command: Some(Command {
                    title: format!(
                        "▶ Run Flow `{}` ({} steps)",
                        flow.binding_name,
                        flow.step_names.len()
                    ),
                    command: "rocForge.openFlowRunner".to_owned(),
                    arguments: vec![json!({ "uri": uri, "flowName": flow.binding_name })],
                }),
            });
        }

        lenses
    }

    /// Generates quick-fix `CodeActions` for diagnostics in `range`.
    #[must_use]
    pub fn code_actions(&self, uri: &str, range: Range) -> Vec<CodeAction> {
        let mut actions = Vec::new();
        for diag in self.diagnostics_for(uri) {
            if diag.range.start.line > range.end.line || diag.range.end.line < range.start.line {
                continue;
            }
            if let Some(repl) = diag
                .data
                .as_ref()
                .and_then(|d| d.get("replacement"))
                .and_then(Value::as_str)
            {
                let mut changes = BTreeMap::new();
                changes.insert(
                    uri.to_owned(),
                    vec![TextEdit {
                        range: diag.range,
                        new_text: repl.to_owned(),
                    }],
                );
                actions.push(CodeAction {
                    title: format!("Replace with `{repl}`"),
                    kind: "quickfix".to_owned(),
                    edit: Some(WorkspaceEdit { changes }),
                    command: None,
                });
            }
        }
        actions
    }

    /// Produces inferred type `InlayHints` for top-level bindings lacking explicit annotations.
    #[must_use]
    pub fn inlay_hints(&self, uri: &str, range: Range) -> Vec<InlayHint> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let Some(typed) = &doc.typed else {
            return Vec::new();
        };
        let idx = &doc.parsed.line_index;
        let mut hints = Vec::new();

        for item in &doc.parsed.module.items {
            if let TopLevelItem::ValueDef { name, .. } = &item.node {
                let r = idx.range(&doc.text, item.span);
                if r.start.line < range.start.line || r.start.line > range.end.line {
                    continue;
                }
                if let Some(ty) = typed.env.bindings.get(name) {
                    let rendered = ty.to_string();
                    if rendered != "_" {
                        hints.push(InlayHint {
                            position: Position {
                                line: r.start.line,
                                character: r.start.character
                                    + u32::try_from(name.encode_utf16().count()).unwrap_or(0),
                            },
                            label: format!(" : {rendered}"),
                            kind: INLAY_HINT_TYPE,
                            padding_left: Some(false),
                        });
                    }
                }
            }
        }
        hints
    }

    /// Computes delta-encoded LSP `SemanticTokens` for `uri`.
    #[must_use]
    pub fn semantic_tokens(&self, uri: &str) -> SemanticTokens {
        let Some(doc) = self.documents.get(uri) else {
            return SemanticTokens { data: Vec::new() };
        };
        let mut raw: Vec<(u32, u32, u32, u32, u32)> = Vec::new();
        let idx = &doc.parsed.line_index;

        // Highlight embedded SQL strings as string tokens (type 6) and module names as namespace (type 0).
        for site in &doc.domain.sql_sites {
            let r = idx.range(&doc.text, site.sql_span);
            if r.start.line == r.end.line && r.end.character > r.start.character {
                raw.push((
                    r.start.line,
                    r.start.character,
                    r.end.character - r.start.character,
                    6,
                    0,
                ));
            }
        }

        raw.sort_by_key(|t| (t.0, t.1));
        let mut data = Vec::with_capacity(raw.len() * 5);
        let mut prev_line = 0u32;
        let mut prev_start = 0u32;
        for (line, start, len, token_type, modifiers) in raw {
            let delta_line = line.saturating_sub(prev_line);
            let delta_start = if delta_line == 0 {
                start.saturating_sub(prev_start)
            } else {
                start
            };
            data.extend_from_slice(&[delta_line, delta_start, len, token_type, modifiers]);
            prev_line = line;
            prev_start = start;
        }
        SemanticTokens { data }
    }

    /// Compiles all embedded SQL models & ad-hoc SQL queries in `uri` for `dialect` (works in BOTH native & wasm32!).
    #[must_use]
    pub fn compile_sql_preview(&self, uri: &str, dialect_name: &str) -> SqlPreviewResult {
        let dialect = parse_dialect(dialect_name);
        let Some(doc) = self.documents.get(uri) else {
            return SqlPreviewResult {
                dialect: dialect_name.to_owned(),
                models_compiled: Vec::new(),
                ad_hoc_queries: Vec::new(),
                mermaid_dag: None,
                column_lineage: json!([]),
                warnings: vec![format!("Document `{uri}` is not open in workspace")],
            };
        };

        let mut warnings = Vec::new();
        let mut ad_hoc_queries = Vec::new();
        let ctx = SqlCompileContext {
            dialect,
            env: "dev".to_owned(),
            ..SqlCompileContext::default()
        };

        for site in &doc.domain.sql_sites {
            if matches!(site.kind, EmbeddedSqlKind::SqlQuery | EmbeddedSqlKind::SqlRaw) {
                let spec = SqlQuerySpec::new(&site.sql);
                let compiled_sql = compile_sql_query(&spec, &ctx)
                    .map_or_else(|_| site.sql.clone(), |p| p.rendered_sql);
                ad_hoc_queries.push(CompiledAdHocSql {
                    sql: site.sql.clone(),
                    compiled_sql,
                    params: site.referenced_params.iter().cloned().collect(),
                    syntax_error: site.syntax_error.clone(),
                });
            }
        }

        // Gather workspace models (preferring models in `uri` + any referenced models).
        let mut model_defs = Vec::new();
        let mut models_compiled = Vec::new();
        for m in &doc.domain.models {
            if let Some(sql) = &m.sql {
                let mat = match m.materialization.as_deref() {
                    Some("table") => Materialization::Table {
                        target: m.name.clone(),
                    },
                    Some("ephemeral") => Materialization::Ephemeral,
                    _ => Materialization::View {
                        target: m.name.clone(),
                    },
                };
                let mut q_spec = SqlQuerySpec::new(sql);
                if let Ok(refs) = roc_forge_sql::extract_sql_refs(&q_spec, dialect) {
                    for pname in refs.param_names {
                        if let Ok(bound) = q_spec.clone().bind(
                            pname.as_str(),
                            roc_forge_sql::SqlParam::Str(format!(":{}", pname.as_str())),
                        ) {
                            q_spec = bound;
                        }
                    }
                }
                if let Ok(def) = ModelDef::new(&m.name, q_spec, mat) {
                    model_defs.push(def);
                }
                models_compiled.push(CompiledModelPreview {
                    name: m.name.clone(),
                    materialization: m.materialization.clone().unwrap_or_else(|| "view".to_owned()),
                    compiled_sql: sql.clone(),
                    refs: m.refs.clone(),
                });
            }
        }

        let fallback_model_id = ModelId::parse("query").expect("valid static id");
        let (mermaid_dag, column_lineage) = if model_defs.is_empty() {
            let single_lineage: Vec<Value> = doc
                .domain
                .sql_sites
                .iter()
                .filter_map(|s| {
                    extract_sql_column_lineage(&fallback_model_id, &s.sql, dialect).ok()
                })
                .filter_map(|l| serde_json::to_value(l).ok())
                .collect();
            (None, Value::Array(single_lineage))
        } else {
            match ValidatedModelDag::compile("workspace_preview", model_defs, &ctx) {
                Ok(dag) => {
                    for compiled_item in &mut models_compiled {
                        if let Ok(mid) = ModelId::parse(&compiled_item.name)
                            && let Some(plan) = dag.compiled_plans.get(&mid)
                        {
                            compiled_item.compiled_sql.clone_from(&plan.rendered_sql);
                        }
                    }
                    let mermaid = dag.to_mermaid();
                    let lineage = extract_dag_column_lineage(&dag, dialect).map_or_else(
                        |_| json!([]),
                        |l| serde_json::to_value(l).unwrap_or_else(|_| json!([])),
                    );
                    (Some(mermaid), lineage)
                }
                Err(e) => {
                    warnings.push(format!("Model DAG validation warning: {e}"));
                    let single_lineage: Vec<Value> = doc
                        .domain
                        .sql_sites
                        .iter()
                        .filter_map(|s| {
                            extract_sql_column_lineage(&fallback_model_id, &s.sql, dialect).ok()
                        })
                        .filter_map(|l| serde_json::to_value(l).ok())
                        .collect();
                    (None, Value::Array(single_lineage))
                }
            }
        };

        SqlPreviewResult {
            dialect: dialect_name.to_owned(),
            models_compiled,
            ad_hoc_queries,
            mermaid_dag,
            column_lineage,
            warnings,
        }
    }

    /// Evaluates a pure Roc expression or zero-arg binding inside `roc-forge-eval` (works in native & wasm32!).
    #[must_use]
    pub fn eval_pure_preview(&self, source: &str, entrypoint: &str) -> PureEvalPreview {
        let host = HostRegistry::default();
        let ctx = ScriptContext::default();
        let outcome = roc_forge_eval::eval_module_function(
            "ide_preview",
            source,
            entrypoint,
            &[],
            CapabilityProfile::Pure,
            &host,
            &ctx,
            EvalBudget::default(),
        )
        .or_else(|_| {
            roc_forge_eval::eval_module_function(
                "ide_preview",
                source,
                entrypoint,
                &[roc_forge_script::ScriptValue::Unit],
                CapabilityProfile::Pure,
                &host,
                &ctx,
                EvalBudget::default(),
            )
        });
        match outcome {
            Ok(outcome) => PureEvalPreview {
                ok: true,
                value_json: Some(outcome.value.to_json()),
                error: None,
                steps: outcome.steps_consumed,
            },
            Err(e) => PureEvalPreview {
                ok: false,
                value_json: None,
                error: Some(e.to_string()),
                steps: 0,
            },
        }
    }

    fn find_model(&self, name: &str) -> Option<(&str, &crate::sql_embed::ModelDeclInfo)> {
        for (uri, doc) in &self.documents {
            if let Some(m) = doc.domain.models.iter().find(|m| m.name == name) {
                return Some((uri.as_str(), m));
            }
        }
        None
    }
}

/// Returns the standard LSP `InitializeResult` server capabilities JSON.
#[must_use]
pub fn server_capabilities_json() -> Value {
    json!({
        "textDocumentSync": 1,
        "hoverProvider": true,
        "completionProvider": {
            "triggerCharacters": [".", "\"", ":"],
            "resolveProvider": false
        },
        "signatureHelpProvider": {
            "triggerCharacters": ["(", ","]
        },
        "definitionProvider": true,
        "referencesProvider": true,
        "documentSymbolProvider": true,
        "codeLensProvider": { "resolveProvider": false },
        "codeActionProvider": true,
        "inlayHintProvider": true,
        "semanticTokensProvider": {
            "legend": {
                "tokenTypes": crate::protocol::SEMANTIC_TOKEN_TYPES,
                "tokenModifiers": []
            },
            "full": true
        }
    })
}

fn parse_dialect(name: &str) -> SqlDialect {
    SqlDialect::parse(name).unwrap_or(SqlDialect::DataFusion)
}

fn module_name_from_uri(uri: &str) -> String {
    uri.rsplit('/')
        .next()
        .unwrap_or("Main")
        .trim_end_matches(".roc")
        .to_owned()
}

const fn span_contains(span: Span, pos: BytePos) -> bool {
    pos.0 >= span.start.0 && pos.0 <= span.end.0
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'!' || b == b'$'
}

fn ident_at(source: &str, offset: usize) -> Option<(String, Span)> {
    let bytes = source.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut idx = offset.min(bytes.len().saturating_sub(1));
    if !is_ident_char(bytes[idx]) && idx > 0 && is_ident_char(bytes[idx - 1]) {
        idx -= 1;
    }
    if !is_ident_char(bytes[idx]) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_ident_char(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < bytes.len() && is_ident_char(bytes[end]) {
        end += 1;
    }
    let word = source.get(start..end)?.to_owned();
    Some((
        word,
        Span::new(
            u32::try_from(start).unwrap_or(0),
            u32::try_from(end).unwrap_or(0),
        ),
    ))
}

fn qualified_ident_at(source: &str, offset: usize) -> Option<(String, String, Span)> {
    let (member, member_span) = ident_at(source, offset)?;
    let start = member_span.start.0 as usize;
    if start >= 2 && source.as_bytes().get(start - 1) == Some(&b'.') {
        let (module, mod_span) = ident_at(source, start - 2)?;
        return Some((module, member, mod_span.merge(member_span)));
    }
    None
}

fn trailing_module_dot(prefix: &str) -> Option<&str> {
    let before_dot = prefix.strip_suffix('.')?;
    let bytes = before_dot.as_bytes();
    let mut start = bytes.len();
    while start > 0 && is_ident_char(bytes[start - 1]) {
        start -= 1;
    }
    let module = &before_dot[start..];
    if module.is_empty() {
        None
    } else {
        Some(module)
    }
}

fn doc_comment_for_binding(doc: &DocumentState, name: &str) -> Option<String> {
    let span = find_item_def_span(doc, name)?;
    let def_line = doc.parsed.line_index.position(&doc.text, span.start).line;
    doc.parsed
        .doc_comments
        .iter()
        .find(|c: &&DocComment| c.end_line + 1 == def_line || c.end_line + 2 == def_line)
        .map(|c| c.text.clone())
}

fn find_item_def_span(doc: &DocumentState, name: &str) -> Option<Span> {
    for item in &doc.parsed.module.items {
        let matched = match &item.node {
            TopLevelItem::ValueDef { name: n, .. } if n == name => true,
            TopLevelItem::TypeAlias(ta) if ta.name == name => true,
            TopLevelItem::TypeModule(tm) if tm.name == name => true,
            _ => false,
        };
        if matched {
            let start = item.span.start.0 as usize;
            let end = (item.span.end.0 as usize).min(doc.text.len());
            if let Some(slice) = doc.text.get(start..end)
                && let Some(rel) = slice.find(name)
            {
                let s = start + rel;
                let e = s + name.len();
                return Some(Span::new(
                    u32::try_from(s).unwrap_or(item.span.start.0),
                    u32::try_from(e).unwrap_or(item.span.end.0),
                ));
            }
            return Some(item.span);
        }
    }
    None
}

fn find_ident_occurrences(source: &str, word: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = source[search_from..].find(word) {
        let start = search_from + rel;
        let end = start + word.len();
        let left_ok = start == 0 || !is_ident_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_char(bytes[end]);
        if left_ok && right_ok {
            out.push((start, end));
        }
        search_from = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_core_provides_embedded_sql_diagnostics_cross_file_model_ref_goto_def_hover_and_codelens() {
        let mut ws = WorkspaceState::new();
        ws.register_catalog_schema("raw_trades", vec!["trade_id".into(), "notional".into()]);

        let stg_src = r#"
## Staging trades model.
stg_trades = Model.define({
    name: "stg_trades",
    materialization: "table",
    sql: "SELECT trade_id, notional FROM raw_trades WHERE notional > 0",
})
"#;
        let diags_stg = ws.upsert_document("file:///ws/StgTrades.roc", stg_src);
        assert!(diags_stg.is_empty(), "expected clean staging model, got: {diags_stg:?}");

        let mart_src = r#"
upstream = Model.ref("stg_trades")
bad_q = Sql.query("SELECT trade_id FROM ref.stg_trades WHERE desk = :desk", {})
udf_fee = |notional| notional * 0.0025
t1 = Model.unit_test(stg_trades, { name: "positive_only", fixtures: {}, expected: [] })
"#;
        let diags_mart = ws.upsert_document("file:///ws/MartTrades.roc", mart_src);
        assert!(
            diags_mart.iter().any(|d| d.code.as_deref() == Some("roc-sql-unbound-param")),
            "expected unbound `:desk` diagnostic, got: {diags_mart:?}"
        );

        // Cross-file Go-to-Definition from `Model.ref("stg_trades")` -> StgTrades.roc!
        let ref_offset = mart_src.find("stg_trades").expect("ref");
        let ref_pos: Position = ws
            .document("file:///ws/MartTrades.roc")
            .expect("doc")
            .parsed
            .line_index
            .position(mart_src, BytePos(u32::try_from(ref_offset + 2).expect("u32")))
            .into();
        let def = ws
            .goto_definition("file:///ws/MartTrades.roc", ref_pos)
            .expect("should jump to StgTrades.roc");
        assert_eq!(def.uri, "file:///ws/StgTrades.roc");

        // Hover over `Model.ref("stg_trades")` renders upstream SQL preview.
        let hover = ws
            .hover("file:///ws/MartTrades.roc", ref_pos)
            .expect("hover on Model.ref");
        assert!(hover.contents.value.contains("SELECT trade_id, notional"));

        // CodeLenses detect both UDF and Model.unit_test!
        let lenses = ws.code_lenses("file:///ws/MartTrades.roc");
        assert!(
            lenses.iter().any(|l| l.command.as_ref().is_some_and(|c| c.command == "rocForge.openUdfWorkbench")),
            "expected UDF CodeLens: {lenses:?}"
        );
        assert!(
            lenses.iter().any(|l| l.command.as_ref().is_some_and(|c| c.command == "rocForge.runSqlUnitTest")),
            "expected Model.unit_test CodeLens: {lenses:?}"
        );

        // Completions after `Model.` include `unit_test` and `clone_env`.
        let comp_doc = "x = Model.";
        ws.upsert_document("file:///ws/Comp.roc", comp_doc);
        let comps = ws.completions(
            "file:///ws/Comp.roc",
            Position {
                line: 0,
                character: 10,
            },
        );
        assert!(comps.iter().any(|c| c.label == "unit_test"));
        assert!(comps.iter().any(|c| c.label == "clone_env"));

        // Pure SQL preview compiles cleanly in wasm32-compatible core.
        let preview = ws.compile_sql_preview("file:///ws/StgTrades.roc", "snowflake");
        assert_eq!(preview.models_compiled.len(), 1);
        assert!(preview.mermaid_dag.is_some());
    }
}
