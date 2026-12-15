use roc_forge_hir::{EmitTarget, HtmlEmitConfig, Int64Mode};

/// Code generation options derived from `ProjectConfig` / CLI flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenOptions {
    pub target: EmitTarget,
    pub int64: Int64Mode,
    pub runtime_import: String,
    pub web_component_runtime_import: String,
    pub html: HtmlEmitConfig,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            target: EmitTarget::TypeScript,
            int64: Int64Mode::Number,
            runtime_import: "./roc-runtime.js".into(),
            web_component_runtime_import: "./roc-web-component.js".into(),
            html: HtmlEmitConfig::default(),
        }
    }
}

impl CodegenOptions {
    pub fn runtime_specifier(&self) -> String {
        match self.target {
            EmitTarget::TypeScript => self.runtime_import.replace(".js", ".ts"),
            EmitTarget::JavaScript { .. } | EmitTarget::Test | EmitTarget::Rust => {
                self.runtime_import.clone()
            }
        }
    }

    pub fn web_component_runtime_specifier(&self) -> String {
        match self.target {
            EmitTarget::TypeScript => self.web_component_runtime_import.replace(".js", ".ts"),
            EmitTarget::JavaScript { .. } | EmitTarget::Test | EmitTarget::Rust => {
                self.web_component_runtime_import.clone()
            }
        }
    }

    pub const fn emit_ts_types(&self) -> bool {
        matches!(self.target, EmitTarget::TypeScript)
    }
}

/// Generated output artifacts for a single Roc module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmittedArtifacts {
    /// Primary code file content (`.ts`, `.js`, `.test.mjs`, or `.rs`).
    pub primary_code: String,
    /// Primary file extension (`"ts"`, `"js"`, `"test.mjs"`, or `"rs"`).
    pub primary_ext: &'static str,
    /// Companion TypeScript declaration file (`.d.ts`) when `EmitTarget::JavaScript { emit_dts: true }`.
    pub dts_code: Option<String>,
}
