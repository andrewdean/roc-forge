# Pure Roc 0.1.0 VS Code Webview Component: `<rf-flow-runner>`
# Visual ROP Railway Track, Environment & Cedar Principal Selector, and HITL Gate Controls.

import web.Attr
import web.Html
import web.JsJson
import web.Ui

FlowRunner :: {}.{
    Model : {
        entrypoint : Str,
        env_name : Str,
        principal : Str,
        params_json : Str,
        flow_input_json : Str,
        param_hint : Str,
        mermaid_dag : Str,
        phase : Str,
        hitl_gate_id : Str,
        output_json : Str,
        running : Bool,
    }

    Msg : [
        AttrChanged(Str, Str),
        SetEntrypoint(Str),
        SetEnv(Str),
        SetPrincipal(Str),
        SetParamsJson(Str),
        SetFlowInputJson(Str),
        DetectParamsClicked,
        RunClicked,
        ApproveHitlClicked,
        VscodeMessage(Str, Str),
    ]

    init : List(Ui.AttrEntry) -> (Model, List(Ui.Cmd(Msg)))
    init = |attrs| {
        entry = Ui.get_attr(attrs, "entrypoint")
        env_name = Ui.get_attr(attrs, "env")
        model = {
            entrypoint: if entry != "" { entry } else { "main" },
            env_name: if env_name != "" { env_name } else { "dev" },
            principal: "alice",
            params_json: "{}",
            flow_input_json: "",
            param_hint: "Pass a JSON object keyed by parameter name, a JSON array for positional arguments, or a single JSON value.",
            mermaid_dag: "",
            phase: "idle",
            hitl_gate_id: "",
            output_json: "{}",
            running: False,
        }
        (model, [Ui.post_vscode_message("{\"type\":\"ready\",\"view\":\"flow_runner\"}")])
    }

    update : Model, Msg -> (Model, List(Ui.Cmd(Msg)))
    update = |model, msg| match msg {
        AttrChanged(_, _) => (model, [])
        SetEntrypoint(e) => ({ ..model, entrypoint: e }, [])
        SetEnv(env_name) => ({ ..model, env_name }, [])
        SetPrincipal(principal) => ({ ..model, principal }, [])
        SetParamsJson(p) => ({ ..model, params_json: p }, [])
        SetFlowInputJson(inp) => ({ ..model, flow_input_json: inp }, [])
        DetectParamsClicked => {
            payload = JsJson.stringify({
                type: "detect_flow_params",
                entrypoint: model.entrypoint,
            })
            ({ ..model, param_hint: "Detecting parameters from active .roc file..." }, [Ui.post_vscode_message(payload)])
        }
        RunClicked => {
            payload = JsJson.stringify({
                type: "run_flow",
                entrypoint: model.entrypoint,
                env: model.env_name,
                principal: model.principal,
                params_json: model.params_json,
                flow_input_json: model.flow_input_json,
            })
            ({ ..model, running: True, phase: "running" }, [Ui.post_vscode_message(payload)])
        }
        ApproveHitlClicked => {
            payload = JsJson.stringify({
                type: "approve_hitl",
                gate_id: model.hitl_gate_id,
            })
            ({ ..model, phase: "resuming" }, [Ui.post_vscode_message(payload)])
        }
        VscodeMessage(_, raw) => {
            msg_type = JsJson.str_at(raw, "type")
            if msg_type == "flow_context" {
                ep = JsJson.str_at(raw, "entrypoint")
                hint = JsJson.str_at(raw, "param_hint")
                tpl = JsJson.str_at(raw, "params_json")
                flow_inp = JsJson.str_at(raw, "flow_input_json")
                next_ep = if ep != "" { ep } else { model.entrypoint }
                next_hint = if hint != "" { hint } else { model.param_hint }
                next_params = if tpl != "" { tpl } else { model.params_json }
                ({ ..model, entrypoint: next_ep, param_hint: next_hint, params_json: next_params, flow_input_json: flow_inp }, [])
            } else if msg_type == "flow_event" {
                phase = JsJson.str_at(raw, "phase")
                gate = JsJson.str_at(raw, "gate_id")
                ({ ..model, phase, hitl_gate_id: gate, output_json: raw, running: phase == "started" or phase == "running" }, [])
            } else if msg_type == "flow_result" {
                ok = JsJson.bool_at(raw, "ok")
                dag = JsJson.str_at(raw, "mermaid_dag")
                gate = JsJson.str_at(raw, "hitl_gate_id")
                pretty = JsJson.str_at(raw, "formatted_result")
                out_text = if pretty != "" { pretty } else { raw }
                next_phase = if gate != "" { "awaiting_hitl" } else if ok { "ok_track" } else { "err_track" }
                ({ ..model, running: False, phase: next_phase, mermaid_dag: dag, hitl_gate_id: gate, output_json: out_text }, [])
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
                Html.h2([], [Html.text("Flow & Procedure Runner (${model.phase})")]),
                Html.div([Attr.class("rf-actions")], [
                    Html.input([Attr.value(model.entrypoint), Attr.on_input(SetEntrypoint)]),
                    Html.button([Attr.class("rf-btn-secondary"), Attr.on_click(DetectParamsClicked)], [
                        Html.text("Detect Params"),
                    ]),
                    Html.select([Attr.value(model.env_name), Attr.on_change(SetEnv)], [
                        Html.option([Attr.value("dev")], [Html.text("env: dev")]),
                        Html.option([Attr.value("staging")], [Html.text("env: staging")]),
                        Html.option([Attr.value("prod")], [Html.text("env: prod (guarded)")]),
                    ]),
                    Html.select([Attr.value(model.principal), Attr.on_change(SetPrincipal)], [
                        Html.option([Attr.value("alice")], [Html.text("principal: alice")]),
                        Html.option([Attr.value("elena")], [Html.text("principal: elena")]),
                        Html.option([Attr.value("marcus")], [Html.text("principal: marcus")]),
                        Html.option([Attr.value("claude")], [Html.text("principal: claude (OBO)")]),
                    ]),
                    Html.button([Attr.class("rf-btn-primary"), Attr.on_click(RunClicked)], [
                        Html.text(if model.running { "Running..." } else { "Run Flow" }),
                    ]),
                ]),
            ]),
            Html.h3([], [Html.text("Parameters (JSON)")]),
            Html.p([Attr.class("rf-status")], [Html.text(model.param_hint)]),
            Html.textarea([Attr.class("rf-sql-box"), Attr.value(model.params_json), Attr.on_input(SetParamsJson)], []),
            Html.h3([], [Html.text("Flow Input Payload (JSON — optional, runs Flow.run when entrypoint returns a Flow)")]),
            Html.textarea([Attr.class("rf-sql-box"), Attr.value(model.flow_input_json), Attr.on_input(SetFlowInputJson)], []),
            if model.hitl_gate_id != "" {
                Html.div([Attr.class("rf-hitl-banner")], [
                    Html.strong([], [Html.text("HITL Gate Paused: ${model.hitl_gate_id}")]),
                    Html.button([Attr.class("rf-btn-primary"), Attr.on_click(ApproveHitlClicked)], [
                        Html.text("Approve & Resume"),
                    ]),
                ])
            } else {
                Html.span([], [])
            },
            if model.mermaid_dag != "" {
                Html.div([], [
                    Html.h3([], [Html.text("Flow DAG")]),
                    Html.mount("dag-canvas", "div", [Attr.class("rf-mount")], []),
                ])
            } else {
                Html.span([], [])
            },
            Html.h3([], [Html.text("Railway Execution Output")]),
            Html.pre([Attr.class("rf-code")], [Html.code([], [Html.text(model.output_json)])]),
        ])
}
