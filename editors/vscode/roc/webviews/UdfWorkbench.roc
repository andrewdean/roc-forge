# Pure Roc 0.1.0 VS Code Webview Component: `<rf-udf-workbench>`
# Strictly `postMessage`-only (zero localhost fetches — 100% Coder Remote safe!).

import web.Attr
import web.Html
import web.JsJson
import web.Ui

UdfWorkbench :: {}.{
    EngineRun : {
        engine : Str,
        ok : Bool,
        elapsed_us : Str,
        parity_match : Bool,
        preview : Str,
        error : Str,
    }

    Model : {
        udf_name : Str,
        udf_kind : Str,
        engine : Str,
        sample_sql : Str,
        running : Bool,
        status : Str,
        runs : List(EngineRun),
    }

    Msg : [
        AttrChanged(Str, Str),
        SetEngine(Str),
        SetSampleSql(Str),
        RunClicked,
        DeployDraftClicked,
        VscodeMessage(Str, Str),
    ]

    init : List(Ui.AttrEntry) -> (Model, List(Ui.Cmd(Msg)))
    init = |attrs| {
        udf_name = Ui.get_attr(attrs, "udf-name")
        udf_kind = Ui.get_attr(attrs, "udf-kind")
        default_sql = if udf_name != "" { "SELECT ${udf_name}(100.0) AS result" } else { "SELECT roc_fee(100.0) AS result" }
        model = {
            udf_name,
            udf_kind: if udf_kind != "" { udf_kind } else { "Scalar" },
            engine: "CompareAll",
            sample_sql: default_sql,
            running: False,
            status: "Ready — click Run & Compare to benchmark Eval vs DirectWASM in DataFusion 56.",
            runs: [],
        }
        (model, [Ui.post_vscode_message("{\"type\":\"ready\",\"view\":\"udf_workbench\"}")])
    }

    parse_runs : Str -> List(EngineRun)
    parse_runs = |raw| {
        arr = JsJson.array_at(raw, "results")
        arr.map(|item| {
            engine: JsJson.str_at(item, "engine"),
            ok: JsJson.bool_at(item, "ok"),
            elapsed_us: JsJson.str_at(item, "elapsed_us"),
            parity_match: JsJson.bool_at(item, "parity_match"),
            preview: JsJson.str_at(item, "rows_json"),
            error: JsJson.str_at(item, "error"),
        })
    }

    update : Model, Msg -> (Model, List(Ui.Cmd(Msg)))
    update = |model, msg| match msg {
        AttrChanged(name, val) => {
            if name == "udf-name" {
                ({ ..model, udf_name: val }, [])
            } else if name == "udf-kind" {
                ({ ..model, udf_kind: val }, [])
            } else {
                (model, [])
            }
        }
        SetEngine(eng) => ({ ..model, engine: eng }, [])
        SetSampleSql(sql) => ({ ..model, sample_sql: sql }, [])
        RunClicked => {
            payload = JsJson.stringify({
                type: "run_udf",
                sql_name: model.udf_name,
                engine: model.engine,
                sample_sql: model.sample_sql,
            })
            ({ ..model, running: True, status: "Executing in DataFusion 56..." }, [Ui.post_vscode_message(payload)])
        }
        DeployDraftClicked => {
            payload = JsJson.stringify({
                type: "deploy_udf_draft",
                udf_name: model.udf_name,
                udf_kind: model.udf_kind,
            })
            ({ ..model, status: "Submitting Draft UDF to connected Portal..." }, [Ui.post_vscode_message(payload)])
        }
        VscodeMessage(_, raw) => {
            msg_type = JsJson.str_at(raw, "type")
            if msg_type == "udf_result" {
                runs = parse_runs(raw)
                ok = JsJson.bool_at(raw, "ok")
                status = if ok { "Parity verified across engines." } else { "Execution completed with discrepancies or errors." }
                ({ ..model, running: False, status, runs }, [])
            } else if msg_type == "set_context" {
                name = JsJson.str_at(raw, "udf_name")
                kind = JsJson.str_at(raw, "udf_kind")
                ({ ..model, udf_name: name, udf_kind: kind }, [])
            } else {
                (model, [])
            }
        }
        _ => (model, [])
    }

    subscriptions : Model -> List(Ui.Sub(Msg))
    subscriptions = |_| [Ui.vscode_message_sub("host")]

    view_run_row : EngineRun -> Html.Node(Msg)
    view_run_row = |r| {
        badge = if r.ok and r.parity_match { "PASS" } else { "FAIL" }
        Html.tr([], [
            Html.td([], [Html.strong([], [Html.text(r.engine)])]),
            Html.td([], [Html.text(badge)]),
            Html.td([], [Html.text("${r.elapsed_us} us")]),
            Html.td([], [Html.code([], [Html.text(if r.error != "" { r.error } else { r.preview })])]),
        ])
    }

    view : Model -> Html.Node(Msg)
    view = |model|
        Html.div([Attr.class("rf-panel")], [
            Html.header([Attr.class("rf-header")], [
                Html.h2([], [Html.text("UDF Workbench: ${model.udf_name} (${model.udf_kind})")]),
                Html.div([Attr.class("rf-actions")], [
                    Html.select([Attr.value(model.engine), Attr.on_change(SetEngine)], [
                        Html.option([Attr.value("CompareAll")], [Html.text("Compare Eval vs DirectWASM")]),
                        Html.option([Attr.value("Eval")], [Html.text("Eval Interpreter")]),
                        Html.option([Attr.value("DirectWasm")], [Html.text("DirectWASM Columnar")]),
                    ]),
                    Html.button([Attr.class("rf-btn-primary"), Attr.on_click(RunClicked)], [
                        Html.text(if model.running { "Running..." } else { "Run & Compare" }),
                    ]),
                    Html.button([Attr.class("rf-btn-secondary"), Attr.on_click(DeployDraftClicked)], [
                        Html.text("Register Draft in Portal"),
                    ]),
                ]),
            ]),
            Html.p([Attr.class("rf-status")], [Html.text(model.status)]),
            Html.label([], [Html.text("DataFusion Test SQL")]),
            Html.textarea([
                Attr.class("rf-sql-box"),
                Attr.value(model.sample_sql),
                Attr.on_input(SetSampleSql),
            ], []),
            Html.table([Attr.class("rf-table")], [
                Html.thead([], [
                    Html.tr([], [
                        Html.th([], [Html.text("Engine")]),
                        Html.th([], [Html.text("Parity")]),
                        Html.th([], [Html.text("Latency")]),
                        Html.th([], [Html.text("Output / Error")]),
                    ]),
                ]),
                Html.tbody([], model.runs.map(view_run_row)),
            ]),
        ])
}
