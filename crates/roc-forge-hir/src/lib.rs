pub mod config;
pub mod hir;

pub use config::{
    ComponentConfig, ComponentTag, ConfigError, DomMode, EmitTarget, ExtensionsConfig,
    ExternBinding, ExternModuleConfig, HtmlEmitConfig, Int64Mode, LightMount, ProjectConfig,
    to_camel_case, to_pascal_case, to_snake_case,
};
pub use hir::{
    HirBinding, HirError, HirModule, HirTypeModule, ResolvedImport, is_builtin_runtime_module,
    lower_module,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_project_config_with_externs_and_web_components() {
        let toml = r#"
[emit]
format = "js+dts"
int64 = "number"
out_dir = "static/gen"

[extern.Arrow]
from = "/vendor/apache-arrow.mjs"

[extern.Arrow.symbols]
table_from_ipc = "tableFromIPC"

[component.arrow-kpi]
module = "ArrowKpi"
dom = "light"
mount = "first-child"
observed_attributes = ["ticket", "price-col", "value-col"]
properties = ["ticket"]
"#;
        let cfg = ProjectConfig::parse_toml(toml).expect("valid config");
        assert_eq!(cfg.emit, EmitTarget::JavaScript { emit_dts: true });
        assert_eq!(cfg.int64, Int64Mode::Number);
        assert_eq!(
            cfg.externs["Arrow"].symbols["table_from_ipc"],
            ExternBinding::Fn("tableFromIPC".into())
        );
        assert_eq!(cfg.components.len(), 1);
        assert_eq!(cfg.components[0].class_name, "ArrowKpiElement");
        assert_eq!(
            cfg.components[0].dom,
            DomMode::Light {
                mount: LightMount::FirstChild
            }
        );
        assert!(cfg.components[0].stylesheets.is_empty());
    }

    #[test]
    fn parses_component_stylesheets_and_emit_html_config() {
        let toml = r#"
[emit.html]
hypermedia_prefix = "data-pt-"
key_attr = "data-pt-key"

[component.rf-widget]
module = "RfWidget"
dom = "shadow"
stylesheets = ["rf-base", "/static/dist/widget.css"]
"#;
        let cfg = ProjectConfig::parse_toml(toml).expect("valid config");
        assert_eq!(cfg.html.hypermedia_prefix, "data-pt-");
        assert_eq!(cfg.html.key_attr, "data-pt-key");
        assert_eq!(cfg.components.len(), 1);
        assert_eq!(cfg.components[0].tag.as_str(), "rf-widget");
        assert_eq!(cfg.components[0].dom, DomMode::Shadow);
        assert_eq!(
            cfg.components[0].stylesheets,
            vec!["rf-base", "/static/dist/widget.css"]
        );
    }

    #[test]
    fn rejects_invalid_custom_element_tag_names() {
        assert!(ComponentTag::parse("arrowkpi").is_err());
        assert!(ComponentTag::parse("Arrow-Kpi").is_err());
        assert!(ComponentTag::parse("arrow-kpi").is_ok());
    }

    #[test]
    fn parses_all_extern_binding_kinds_and_include_dirs() {
        let toml = r#"
[emit]
format = "js"
include = ["../shared", "../common"]

[extern.Cm]
from = "/vendor/codemirror-sql.mjs"

[extern.Cm.symbols]
basic_setup = "value:basicSetup"
line_wrapping = "value:EditorView.lineWrapping"
new_view = "new:EditorView"
new_state = "static:EditorState.create"
dispatch = "method:dispatch"
doc_text = "get:state.doc"
set_value = "set:value"
parse_json = "global:JSON.parse"
create_grid = "createGrid"
"#;
        let cfg = ProjectConfig::parse_toml(toml).expect("valid config");
        assert_eq!(cfg.include_dirs, vec!["../shared", "../common"]);
        let syms = &cfg.externs["Cm"].symbols;
        assert_eq!(
            syms["basic_setup"],
            ExternBinding::Value {
                root: "basicSetup".into(),
                path: None,
            }
        );
        assert_eq!(
            syms["line_wrapping"],
            ExternBinding::Value {
                root: "EditorView".into(),
                path: Some("lineWrapping".into()),
            }
        );
        assert_eq!(syms["new_view"], ExternBinding::New("EditorView".into()));
        assert_eq!(
            syms["new_state"],
            ExternBinding::StaticMethod {
                target: "EditorState".into(),
                method: "create".into(),
            }
        );
        assert_eq!(syms["dispatch"], ExternBinding::Method("dispatch".into()));
        assert_eq!(syms["doc_text"], ExternBinding::Get("state.doc".into()));
        assert_eq!(syms["set_value"], ExternBinding::Set("value".into()));
        assert_eq!(syms["parse_json"], ExternBinding::Global("JSON.parse".into()));
        assert_eq!(syms["create_grid"], ExternBinding::Fn("createGrid".into()));
    }

    #[test]
    fn parses_opt_in_extensions_config() {
        let toml = r#"
[extensions]
enabled = ["k8s", "custom"]

[extensions.custom]
path = "/opt/bin/roc-forge-ext-custom"
"#;
        let cfg = ProjectConfig::parse_toml(toml).expect("valid extensions config");
        assert_eq!(cfg.extensions.enabled, vec!["k8s", "custom"]);
        assert_eq!(
            cfg.extensions.paths.get("custom").map(String::as_str),
            Some("/opt/bin/roc-forge-ext-custom")
        );
    }
}
