use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use roc_forge_syntax::ast::{
    Expr, FileHeader, ImportDecl, ModuleFile, NominalKind, TopLevelItem, TypeAliasDecl, TypeExpr,
    TypeModuleDecl,
};
use roc_forge_syntax::span::{Span, Spanned};

use crate::config::{ExternModuleConfig, ProjectConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirError {
    DuplicateBinding { name: String, span: Span },
}

impl fmt::Display for HirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateBinding { name, span } => {
                write!(f, "duplicate binding `{name}` at byte {}", span.start.0)
            }
        }
    }
}

impl std::error::Error for HirError {}

/// Built-in JS/browser stdlib modules provided directly by `roc-runtime`.
pub fn is_builtin_runtime_module(name: &str) -> bool {
    matches!(name, "Js" | "Json" | "JsJson" | "Intl" | "Dict" | "JsDict" | "Regex")
}

/// Resolved import target: another Roc module, an external JS/TS ESM module, a Rust module binding, or a built-in runtime module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedImport {
    RocModule {
        alias: String,
        import_path: String,
        package: Option<String>,
        exposing: Vec<String>,
    },
    ExternJs {
        alias: String,
        config: ExternModuleConfig,
    },
    ExternRust {
        alias: String,
        rust_path: String,
    },
    BuiltinRuntime {
        alias: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirBinding {
    pub name: String,
    pub annotation: Option<Spanned<TypeExpr>>,
    pub value: Spanned<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirTypeModule {
    pub name: String,
    pub type_params: Vec<String>,
    pub kind: NominalKind,
    pub backing: Spanned<TypeExpr>,
    pub type_aliases: Vec<TypeAliasDecl>,
    pub nested_modules: Vec<HirTypeModule>,
    pub bindings: Vec<HirBinding>,
    pub expects: Vec<Spanned<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirModule {
    pub module_name: String,
    pub app_provides: Vec<String>,
    pub imports: Vec<ResolvedImport>,
    pub type_aliases: Vec<TypeAliasDecl>,
    pub type_modules: Vec<HirTypeModule>,
    pub bindings: Vec<HirBinding>,
    pub expects: Vec<Spanned<Expr>>,
}

/// Lower a parsed Roc 0.1.0 `ModuleFile` into an immutable resolved `HirModule`.
pub fn lower_module(
    module_name: impl Into<String>,
    file: &ModuleFile,
    config: &ProjectConfig,
) -> Result<HirModule, HirError> {
    let module_name = module_name.into();
    let app_provides = match &file.header {
        Some(FileHeader::App { provides }) => provides.clone(),
        _ => Vec::new(),
    };
    let imports = file
        .imports
        .iter()
        .map(|imp| resolve_import(&imp.node, config))
        .collect();

    let lowered = lower_item_list(&file.items)?;

    Ok(HirModule {
        module_name,
        app_provides,
        imports,
        type_aliases: lowered.type_aliases,
        type_modules: lowered.type_modules,
        bindings: lowered.bindings,
        expects: lowered.expects,
    })
}

fn resolve_import(decl: &ImportDecl, config: &ProjectConfig) -> ResolvedImport {
    let alias = decl
        .alias
        .clone()
        .unwrap_or_else(|| decl.path.default_alias().to_string());

    if let Some(rust_path) = config.rust_externs.get(&alias) {
        return ResolvedImport::ExternRust {
            alias,
            rust_path: rust_path.clone(),
        };
    }

    if let Some(ext) = config.externs.get(&alias) {
        return ResolvedImport::ExternJs {
            alias,
            config: ext.clone(),
        };
    }

    if is_builtin_runtime_module(&alias) {
        return ResolvedImport::BuiltinRuntime { alias };
    }

    if let roc_forge_syntax::ast::ImportPath::Package { package, module } = &decl.path
        && package == "web"
        && matches!(module.as_str(), "Html" | "Attr" | "Ui")
    {
        return ResolvedImport::BuiltinRuntime { alias };
    }

    let (package, import_path) = match &decl.path {
        roc_forge_syntax::ast::ImportPath::Package { package, module } => {
            (Some(package.clone()), format!("./{module}.js"))
        }
        roc_forge_syntax::ast::ImportPath::Local { segments } => {
            (None, format!("./{}.js", segments.join("/")))
        }
    };

    ResolvedImport::RocModule {
        alias,
        import_path,
        package,
        exposing: decl.exposing.clone(),
    }
}

struct LoweredItems {
    type_aliases: Vec<TypeAliasDecl>,
    type_modules: Vec<HirTypeModule>,
    bindings: Vec<HirBinding>,
    expects: Vec<Spanned<Expr>>,
}

fn lower_item_list(items: &[Spanned<TopLevelItem>]) -> Result<LoweredItems, HirError> {
    let annotations: BTreeMap<&str, Spanned<TypeExpr>> = items
        .iter()
        .filter_map(|item| match &item.node {
            TopLevelItem::TypeAnnotation { name, ty } => Some((name.as_str(), ty.clone())),
            _ => None,
        })
        .collect();

    let type_aliases: Vec<TypeAliasDecl> = items
        .iter()
        .filter_map(|item| match &item.node {
            TopLevelItem::TypeAlias(alias) => Some(alias.clone()),
            _ => None,
        })
        .collect();

    let type_modules = items
        .iter()
        .filter_map(|item| match &item.node {
            TopLevelItem::TypeModule(tm) => Some(lower_type_module(tm, item.span)),
            _ => None,
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut seen = BTreeSet::new();
    let mut bindings = Vec::new();
    for item in items {
        if let TopLevelItem::ValueDef { name, value } = &item.node {
            if !seen.insert(name.as_str()) {
                return Err(HirError::DuplicateBinding {
                    name: name.clone(),
                    span: item.span,
                });
            }
            bindings.push(HirBinding {
                name: name.clone(),
                annotation: annotations.get(name.as_str()).cloned(),
                value: value.clone(),
                span: item.span,
            });
        }
    }

    let expects: Vec<Spanned<Expr>> = items
        .iter()
        .filter_map(|item| match &item.node {
            TopLevelItem::Expect(expr) => Some(expr.clone()),
            _ => None,
        })
        .collect();

    Ok(LoweredItems {
        type_aliases,
        type_modules,
        bindings,
        expects,
    })
}

fn lower_type_module(tm: &TypeModuleDecl, span: Span) -> Result<HirTypeModule, HirError> {
    let inner = lower_item_list(&tm.members)?;
    Ok(HirTypeModule {
        name: tm.name.clone(),
        type_params: tm.type_params.clone(),
        kind: tm.kind,
        backing: tm.backing.clone(),
        type_aliases: inner.type_aliases,
        nested_modules: inner.type_modules,
        bindings: inner.bindings,
        expects: inner.expects,
        span,
    })
}
