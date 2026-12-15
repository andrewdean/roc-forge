use roc_forge_hir::{ComponentConfig, DomMode, LightMount, to_camel_case};

use crate::options::CodegenOptions;

/// Emit a first-class Custom Element (`HTMLElement` subclass + `customElements.define`)
/// wired directly to a pure Roc TEA module (`init`, `update`, `subscriptions`, `view`).
pub fn emit_web_component_class(
    comp: &ComponentConfig,
    opts: &CodegenOptions,
    has_subscriptions: bool,
) -> String {
    let is_ts = opts.emit_ts_types();
    let mut out = String::new();

    let (dom_str, mount_str) = match comp.dom {
        DomMode::Shadow => ("shadow", "self"),
        DomMode::Light {
            mount: LightMount::FirstChild,
        } => ("light", "first-child"),
        DomMode::Light {
            mount: LightMount::SelfElement,
        } => ("light", "self"),
    };

    let obs_items: Vec<String> = comp
        .observed_attributes
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect();

    let safe_class_name = if comp.class_name == comp.roc_module {
        format!("{}Element", comp.class_name)
    } else {
        comp.class_name.clone()
    };

    if is_ts {
        out.push_str(&format!(
            "export class {safe_class_name} extends RocElement<Model, Msg> {{\n",
        ));
        out.push_str(&format!(
            "  static readonly observedAttributes = [{}] as const;\n\n",
            obs_items.join(", ")
        ));
        out.push_str(
            "  protected readonly rocConfig: RocComponentProgram<Model, Msg> = {\n",
        );
    } else {
        out.push_str(&format!(
            "export class {safe_class_name} extends RocElement {{\n",
        ));
        out.push_str(&format!(
            "  static observedAttributes = [{}];\n\n",
            obs_items.join(", ")
        ));
        out.push_str("  rocConfig = {\n");
    }

    let mod_ref = &comp.roc_module;
    out.push_str(&format!("    dom: \"{dom_str}\",\n"));
    out.push_str(&format!("    mount: \"{mount_str}\",\n"));
    if !comp.stylesheets.is_empty() {
        let sheet_items: Vec<String> = comp
            .stylesheets
            .iter()
            .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        out.push_str(&format!("    stylesheets: [{}],\n", sheet_items.join(", ")));
    }
    out.push_str(&format!("    init: {mod_ref}.init,\n"));
    out.push_str(&format!("    update: {mod_ref}.update,\n"));
    if has_subscriptions {
        out.push_str(&format!("    subscriptions: {mod_ref}.subscriptions,\n"));
    }
    out.push_str(&format!("    view: {mod_ref}.view,\n"));
    out.push_str("  };\n");

    for attr_name in &comp.properties {
        let prop_name = to_camel_case(&attr_name.replace('-', "_"));
        out.push('\n');
        if is_ts {
            out.push_str(&format!(
                "  get {prop_name}(): string {{ return this.getAttribute(\"{attr_name}\") ?? \"\"; }}\n"
            ));
            out.push_str(&format!(
                "  set {prop_name}(v: string) {{ if (v) this.setAttribute(\"{attr_name}\", v); else this.removeAttribute(\"{attr_name}\"); }}\n"
            ));
        } else {
            out.push_str(&format!(
                "  get {prop_name}() {{ return this.getAttribute(\"{attr_name}\") ?? \"\"; }}\n"
            ));
            out.push_str(&format!(
                "  set {prop_name}(v) {{ if (v) this.setAttribute(\"{attr_name}\", v); else this.removeAttribute(\"{attr_name}\"); }}\n"
            ));
        }
    }

    out.push_str("}\n\n");
    out.push_str(&format!(
        "if (typeof customElements !== \"undefined\" && !customElements.get(\"{}\")) {{\n",
        comp.tag
    ));
    out.push_str(&format!(
        "  customElements.define(\"{}\", {safe_class_name});\n",
        comp.tag
    ));
    out.push_str("}\n");

    out
}

/// Emit `.d.ts` declaration for a generated Web Component class.
pub fn emit_web_component_dts(comp: &ComponentConfig, wc_runtime_specifier: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "import type {{ RocElement }} from \"{wc_runtime_specifier}\";\n"
    ));
    let safe_class_name = if comp.class_name == comp.roc_module {
        format!("{}Element", comp.class_name)
    } else {
        comp.class_name.clone()
    };
    out.push_str(&format!(
        "export declare class {safe_class_name} extends RocElement<Model, Msg> {{\n",
    ));
    let obs: Vec<String> = comp
        .observed_attributes
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect();
    out.push_str(&format!(
        "  static readonly observedAttributes: readonly [{}];\n",
        obs.join(", ")
    ));
    for attr_name in &comp.properties {
        let prop_name = to_camel_case(&attr_name.replace('-', "_"));
        out.push_str(&format!("  get {prop_name}(): string;\n"));
        out.push_str(&format!("  set {prop_name}(v: string);\n"));
    }
    out.push_str("}\n");
    out
}
