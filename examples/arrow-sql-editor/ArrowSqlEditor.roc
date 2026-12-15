# Pure Roc 0.1.0 Web Component: `<arrow-sql-editor>` — zero hand-written JS!
# Combines `SqlFormatter`, `ExplainPlan`, direct CodeMirror 6 Mount slot + Effect commands,
# localStorage persistence, clipboard copy, declarative EXPLAIN WebSocket streaming,
# and `sql-run`/`sql-explain` CustomEvents.

import CodeMirrorAdapter
import ExplainPlan
import Js
import SqlFormatter

ArrowSqlEditor :: {}.{
    AttrEntry : { name : Str, value : Str }

    Sub : [
        Ws({ id : Str, url : Str, binary : Bool }),
    ]

    Cmd : [
        DispatchEvent({ name : Str, detail_json : Str, bubbles : Bool }),
        WsSend({ id : Str, payload : Str }),
        StorageSet({ key : Str, value : Str }),
        StorageGet({ id : Str, key : Str }),
        ClipboardWrite(Str),
        FetchText({ id : Str, url : Str }),
        Effect((Msg -> {}) -> {}),
    ]

    VNode :: [
        Element({ tag : Str, attrs : List(AttrEntry), children : List(VNode) }),
        Mount({ id : Str, tag : Str, attrs : List(AttrEntry) }),
        Text(Str),
    ]

    Model : {
        ws_path : Str,
        sql_value : Str,
        explain : Bool,
        role : Str,
        ticket : Str,
        active : Bool,
        storage_seq : Str,
        history_json : Str,
        saved_json : Str,
        schema_open : Bool,
        cursor_line : U64,
        cursor_col : U64,
        explain_tab : ExplainPlan.PlanTab,
        explain_line_wrap : Bool,
        logical_plan : Str,
        physical_plan : Str,
        editor : Try(CodeMirrorAdapter.EditorHandle, [Unmounted]),
    }

    Msg : [
        AttrChanged(Str, Str),
        Mounted(Str, Js.Val),
        Unmounted(Str),
        EditorReady(CodeMirrorAdapter.EditorHandle),
        StorageLoaded(Str, Try(Str, [Missing])),
        FormatSql,
        ToggleSchemaDrawer,
        SetExplainTab(ExplainPlan.PlanTab),
        ToggleExplainWrap,
        CopyPlan,
        RunSql(Str, Bool),
        PlanReceived(Str, Str),
        CursorMoved(U64, U64),
    ]

    workbench_storage_key : Str
    workbench_storage_key = "roc_arrow_sql_workbench_v1"

    get_attr : List(AttrEntry), Str -> Str
    get_attr = |attrs, key| {
        var $found = ""
        for entry in attrs {
            if entry.name == key {
                $found = entry.value
            }
        }
        $found
    }

    json_escape : Str -> Str
    json_escape = |s|
        s
            .replace_each("\\", "\\\\")
            .replace_each("\"", "\\\"")
            .replace_each("\n", "\\n")
            .replace_each("\r", "\\r")
            .replace_each("\t", "\\t")

    storage_payload : Str, Str -> Str
    storage_payload = |history_json, saved_json| {
        h = if history_json.is_empty() { "[]" } else { history_json }
        s = if saved_json.is_empty() { "[]" } else { saved_json }
        "{\"history\":${h},\"saved\":${s}}"
    }

    init : List(AttrEntry) -> (Model, List(Cmd))
    init = |attrs| {
        ws_raw = get_attr(attrs, "ws-url")
        role_raw = get_attr(attrs, "role").trim()
        role = if role_raw.is_empty() { "admin" } else { role_raw }
        model = {
            ws_path: if ws_raw.is_empty() { "/ws/flight" } else { ws_raw },
            sql_value: get_attr(attrs, "sql-value"),
            explain: get_attr(attrs, "explain") == "true",
            role,
            ticket: get_attr(attrs, "ticket").trim(),
            active: get_attr(attrs, "active") == "true",
            storage_seq: get_attr(attrs, "storage-seq"),
            history_json: get_attr(attrs, "history-json"),
            saved_json: get_attr(attrs, "saved-json"),
            schema_open: False,
            cursor_line: 1,
            cursor_col: 1,
            explain_tab: Both,
            explain_line_wrap: False,
            logical_plan: "",
            physical_plan: "",
            editor: Err(Unmounted),
        }
        (
            model,
            [
                FetchText({ id: "schema", url: "/api/schema?role=${CodeMirrorAdapter.encode_uri(role)}" }),
                StorageGet({ id: "workbench", key: workbench_storage_key }),
            ],
        )
    }

    update : Model, Msg -> (Model, List(Cmd))
    update = |model, msg| match msg {
        AttrChanged(name, val) => match name {
            "sql-value" => ({ ..model, sql_value: val }, [])
            "explain" => ({ ..model, explain: val == "true" }, [])
            "ticket" => ({ ..model, ticket: val.trim(), logical_plan: "", physical_plan: "" }, [])
            "active" => ({ ..model, active: val == "true" }, [])
            "role" => {
                next_role = if val.trim().is_empty() { "admin" } else { val.trim() }
                (
                    { ..model, role: next_role },
                    [FetchText({ id: "schema", url: "/api/schema?role=${CodeMirrorAdapter.encode_uri(next_role)}" })],
                )
            }
            "storage-seq" => {
                next = { ..model, storage_seq: val }
                if next.active and val != "0" and !val.is_empty() {
                    (
                        next,
                        [StorageSet({ key: workbench_storage_key, value: storage_payload(next.history_json, next.saved_json) })],
                    )
                } else {
                    (next, [])
                }
            }
            "history-json" => ({ ..model, history_json: val }, [])
            "saved-json" => ({ ..model, saved_json: val }, [])
            _ => (model, [])
        }

        Mounted("cm-editor", host_el) => (
            model,
            [
                Effect(|dispatch| {
                    handle = CodeMirrorAdapter.mount_sql_editor(
                        host_el,
                        model.sql_value,
                        {
                            on_run: |sql| dispatch(RunSql(sql, False)),
                            on_explain: |sql| dispatch(RunSql(sql, True)),
                            on_format: |{}| dispatch(FormatSql),
                            on_cursor: |ln, col| dispatch(CursorMoved(ln, col)),
                        },
                    )
                    _ = dispatch(EditorReady(handle))
                    {}
                }),
            ],
        )

        Mounted(_, _) => (model, [])

        EditorReady(handle) => ({ ..model, editor: Ok(handle) }, [])

        Unmounted("cm-editor") => match model.editor {
            Ok(handle) => (
                { ..model, editor: Err(Unmounted) },
                [Effect(|_| CodeMirrorAdapter.destroy_editor(handle.view))],
            )
            Err(_) => (model, [])
        }

        Unmounted(_) => (model, [])

        StorageLoaded(_, _) => (model, [])

        FormatSql => {
            formatted = SqlFormatter.format_sql(model.sql_value)
            cmds = match model.editor {
                Ok(handle) => [Effect(|_| CodeMirrorAdapter.replace_doc(handle.view, formatted))]
                Err(_) => []
            }
            ({ ..model, sql_value: formatted }, cmds)
        }

        ToggleSchemaDrawer => ({ ..model, schema_open: !model.schema_open }, [])
        SetExplainTab(tab) => ({ ..model, explain_tab: tab }, [])
        ToggleExplainWrap => ({ ..model, explain_line_wrap: !model.explain_line_wrap }, [])

        CopyPlan => {
            txt = ExplainPlan.format_text(model.explain_tab, model.logical_plan, model.physical_plan)
            (model, [ClipboardWrite(txt)])
        }

        RunSql(sql_text, is_explain) => {
            ev_name = if is_explain { "sql-explain" } else { "sql-run" }
            detail = "{\"sql\":\"${json_escape(sql_text)}\"}"
            (
                { ..model, sql_value: sql_text, explain: is_explain },
                [DispatchEvent({ name: ev_name, detail_json: detail, bubbles: True })],
            )
        }

        PlanReceived(logical, physical) => (
            { ..model, logical_plan: logical, physical_plan: physical },
            [],
        )

        CursorMoved(line, col) => ({ ..model, cursor_line: line, cursor_col: col }, [])
    }

    subscriptions : Model -> List(Sub)
    subscriptions = |model|
        if model.explain and !model.ticket.is_empty() {
            url = "${model.ws_path}?ticket=${CodeMirrorAdapter.encode_uri(model.ticket)}&mode=paged"
            [Ws({ id: "explain", url, binary: True })]
        } else {
            []
        }

    view : Model -> VNode
    view = |model| {
        summary = ExplainPlan.analyze(model.logical_plan, model.physical_plan)
        badge = ExplainPlan.summary_badge(summary)
        Element({
            tag: "div",
            attrs: [
                { name: "class", value: "sql-island-shell" },
                { name: "data-cursor", value: "Ln ${model.cursor_line.to_str()}, Col ${model.cursor_col.to_str()}" },
                { name: "data-explain-badge", value: badge },
            ],
            children: [
                Mount({
                    id: "cm-editor",
                    tag: "div",
                    attrs: [{ name: "class", value: "cm-editor-host" }],
                }),
            ],
        })
    }
}

expect {
    (m0, init_cmds) = ArrowSqlEditor.init([
        { name: "role", value: "emea_desk" },
        { name: "sql-value", value: "select symbol, count(*) from trades where side = 'BUY' group by symbol" },
    ])
    (m1, _) = ArrowSqlEditor.update(m0, FormatSql)
    init_cmds.len() == 2
        and m1.sql_value.starts_with("SELECT symbol,")
        and m1.sql_value.contains("\nFROM trades\nWHERE side = 'BUY'\nGROUP BY symbol")
}

expect {
    (m0, _) = ArrowSqlEditor.init([
        { name: "ticket", value: "tkt_exp" },
        { name: "explain", value: "true" },
    ])
    subs = ArrowSqlEditor.subscriptions(m0)
    (m1, _) = ArrowSqlEditor.update(m0, PlanReceived("Filter: venue = 'IEX'", "FilterExec\nParquetExec"))
    (_, copy_cmds) = ArrowSqlEditor.update(m1, CopyPlan)
    subs.len() == 1 and copy_cmds.len() == 1
}

expect {
    (m0, _) = ArrowSqlEditor.init([{ name: "active", value: "true" }])
    (_, run_cmds) = ArrowSqlEditor.update(m0, RunSql("SELECT 1", True))
    match run_cmds.get(0) {
        Ok(DispatchEvent(ev)) => ev.name == "sql-explain" and ev.detail_json == "{\"sql\":\"SELECT 1\"}"
        _ => False
    }
}

expect {
    (m0, _) = ArrowSqlEditor.init([{ name: "sql-value", value: "select 1" }])
    (m1, mount_cmds) = ArrowSqlEditor.update(m0, Mounted("cm-editor", Handle("div")))
    handle = CodeMirrorAdapter.mount_sql_editor(
        Handle("div"),
        "select 1",
        {
            on_run: |_| {},
            on_explain: |_| {},
            on_format: |{}| {},
            on_cursor: |_, _| {},
        },
    )
    (m2, _) = ArrowSqlEditor.update(m1, EditorReady(handle))
    (m3, fmt_cmds) = ArrowSqlEditor.update(m2, FormatSql)
    (m4, unmount_cmds) = ArrowSqlEditor.update(m3, Unmounted("cm-editor"))
    mount_cmds.len() == 1 and fmt_cmds.len() == 1 and unmount_cmds.len() == 1 and m4.editor == Err(Unmounted)
}
