# Pure Roc 0.1.0 Extension Host Logic for `roc-forge-vscode`
# Compiled directly to JS via `roc-forge build --emit=js`!

ExtensionLogic :: {}.{
    ProfileSafety : [Allowed, ConfirmProdMutation(Str), Blocked(Str)]

    ## Enforces Cross-Axis safety guardrails before running mutating Flows/Procedures in Coder or local workspaces.
    check_profile_mutation_safety : Str, Bool -> ProfileSafety
    check_profile_mutation_safety = |env_name, is_mutating| {
        if !is_mutating {
            Allowed
        } else if env_name == "prod" or env_name == "production" {
            ConfirmProdMutation("Target profile '${env_name}' is production. Explicit confirmation required before executing mutating Flow/Procedure.")
        } else {
            Allowed
        }
    }

    ## Formats a human-readable Status Bar label for the active `profiles.toml` environment and SQL dialect.
    format_status_bar : Str, Str, Bool -> Str
    format_status_bar = |env_name, dialect, lsp_ready| {
        badge = if lsp_ready { "$(beaker)" } else { "$(sync~spin)" }
        "${badge} Roc-Forge: ${env_name} (${dialect})"
    }

    ## Computes a VS Code Test Explorer summary line from a `rocForge/runTests` result.
    format_test_summary : U64, U64, Str -> Str
    format_test_summary = |passed, failed, uri| {
        if failed == 0 {
            "PASS (${passed.to_str()} expects) — ${uri}"
        } else {
            "FAIL (${passed.to_str()} passed, ${failed.to_str()} failed) — ${uri}"
        }
    }

    ## Resolves the target LSP RPC method name for a Webview message type (strictly `postMessage`-only for Coder Remote!).
    route_webview_action : Str -> Str
    route_webview_action = |msg_type| match msg_type {
        "run_udf" => "rocForge/runUdf"
        "compile_sql" => "rocForge/compileSqlPreview"
        "execute_sql" => "rocForge/executeSql"
        "run_flow" => "rocForge/runFlow"
        "run_tests" => "rocForge/runTests"
        "deploy_udf_draft" => "porticoStudio.deployUdfDraft"
        "approve_hitl" => "porticoStudio.approveHitl"
        _ => ""
    }

    ## Classifies a workspace file path into an Explorer group for the Sidebar TreeView.
    classify_workspace_item : Str -> Str
    classify_workspace_item = |kind| match kind {
        "Scalar" => "UDFs (Scalar)"
        "MonoidalAggregate" => "UDFs (Monoidal UDAF)"
        "Window" => "UDFs (Window UDWF)"
        "Table" => "UDFs (Table UDTF)"
        "Model" => "SQL Models"
        "Flow" => "Flows & Procedures"
        _ => "Roc Modules"
    }
}
