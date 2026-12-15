/// Embedded zero-dependency runtime files shipped inside the `roc-forge` binary.
pub const ROC_RUNTIME_TS: &str = include_str!("../../../runtime/roc-runtime.ts");
pub const ROC_RUNTIME_JS: &str = include_str!("../../../runtime/roc-runtime.js");
pub const ROC_WEB_COMPONENT_TS: &str = include_str!("../../../runtime/roc-web-component.ts");
pub const ROC_WEB_COMPONENT_JS: &str = include_str!("../../../runtime/roc-web-component.js");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_web_component_runtimes_export_core_api() {
        for src in [ROC_WEB_COMPONENT_TS, ROC_WEB_COMPONENT_JS] {
            assert!(src.contains("RocElement"));
            assert!(src.contains("registerSharedStylesheet"));
            assert!(src.contains("getSharedStylesheet"));
        }
    }
}
