# Pure Roc 0.1.0 VS Code Webview Component: `<rf-sql-explorer>`
# 5-Dialect SQL DSL Preview, Mermaid DAG Mount Island, Column Lineage, and DataFusion Grid.

import web.Attr
import web.Html
import web.JsJson
import web.Ui

SqlExplorer :: {}.{
    Model : {
        dialect : Str,
        compiled_sql : Str,
        mermaid_dag : Str,
        lineage_json : Str,
        rows_json : Str,
        status : Str,
        running : Bool,
    }

    Msg : [
        AttrChanged(Str, Str),
        SetDialect(Str),
        CompileClicked,
        ExecuteClicked,
        VscodeMessage(Str, Str),
    ]

    init : List(Ui.AttrEntry) -> (Model, List(Ui.Cmd(Msg)))
    init = |attrs| {
        d = Ui.get_attr(attrs, "dialect")
        model = {
            dialect: if d != "" { d } else { "datafusion" },
            compiled_sql: "-- Click Compile SQL to inspect dialect output --",
            mermaid_dag: "",
            lineage_json: "[]",
            rows_json: "[]",
            status: "Connected via postMessage (Coder Remote safe).",
            running: False,
        }
        (model, [Ui.post_vscode_message("{\"type\":\"ready\",\"view\":\"sql_explorer\"}")])
    }

    update : Model, Msg -> (Model, List(Ui.Cmd(Msg)))
    update = |model, msg| match msg {
        AttrChanged(_, _) => (model, [])
        SetDialect(d) => (
            { ..model, dialect: d, status: "Recompiling for ${d}..." },
            [Ui.post_vscode_message(JsJson.stringify({ type: "compile_sql", dialect: d }))],
        )
        CompileClicked => (
            { ..model, running: True, status: "Compiling SQL models for ${model.dialect}..." },
            [Ui.post_vscode_message(JsJson.stringify({ type: "compile_sql", dialect: model.dialect }))],
        )
        ExecuteClicked => (
            { ..model, running: True, status: "Executing SQL in DataFusion 56..." },
            [Ui.post_vscode_message(JsJson.stringify({ type: "execute_sql", sql: model.compiled_sql }))],
        )
        VscodeMessage(_, raw) => {
            msg_type = JsJson.str_at(raw, "type")
            if msg_type == "sql_preview" {
                sql = JsJson.str_at(raw, "compiled_sql")
                dag = JsJson.str_at(raw, "mermaid_dag")
                lineage = JsJson.str_at(raw, "column_lineage")
                ({ ..model, running: False, compiled_sql: sql, mermaid_dag: dag, lineage_json: lineage, status: "Compiled for ${model.dialect}." }, [])
            } else if msg_type == "sql_rows" {
                rows = JsJson.str_at(raw, "rows")
                cnt = JsJson.str_at(raw, "row_count")
                ({ ..model, running: False, rows_json: rows, status: "Returned ${cnt} rows." }, [])
            } else {
                (model, [])
            }
        }
        _ => (model, [])
    }

    subscriptions : Model -> List(Ui.Sub(Msg))
    subscriptions = |_| [Ui.vscode_message_sub("host")]

    view : Model -> Html.Node(Msg)
    view = |model|
        Html.div([Attr.class("rf-panel")], [
            Html.header([Attr.class("rf-header")], [
                Html.h2([], [Html.text("SQL DSL & Lineage Explorer")]),
                Html.div([Attr.class("rf-actions")], [
                    Html.select([Attr.value(model.dialect), Attr.on_change(SetDialect)], [
                        Html.option([Attr.value("datafusion")], [Html.text("DataFusion 56")]),
                        Html.option([Attr.value("databricks")], [Html.text("Databricks SQL")]),
                        Html.option([Attr.value("snowflake")], [Html.text("Snowflake SQL")]),
                        Html.option([Attr.value("postgresql")], [Html.text("PostgreSQL")]),
                    ]),
                    Html.button([Attr.class("rf-btn-primary"), Attr.on_click(CompileClicked)], [
                        Html.text("Compile & Lineage"),
                    ]),
                    Html.button([Attr.class("rf-btn-secondary"), Attr.on_click(ExecuteClicked)], [
                        Html.text("Execute SQL"),
                    ]),
                ]),
            ]),
            Html.p([Attr.class("rf-status")], [Html.text(model.status)]),
            Html.h3([], [Html.text("Compiled SQL (${model.dialect})")]),
            Html.pre([Attr.class("rf-code")], [Html.code([], [Html.text(model.compiled_sql)])]),
            Html.h3([], [Html.text("Model DAG")]),
            Html.mount("dag-canvas", "div", [Attr.class("rf-mount")]),
            Html.details([Attr.class("rf-details")], [
                Html.summary([], [Html.text("Mermaid Source")]),
                Html.pre([Attr.class("rf-code")], [Html.code([], [Html.text(model.mermaid_dag)])]),
            ]),
            Html.h3([], [Html.text("Column Lineage & Results")]),
            Html.pre([Attr.class("rf-code")], [Html.code([], [Html.text(model.rows_json)])]),
        ])
}
