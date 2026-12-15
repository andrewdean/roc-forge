use roc_forge_codegen::emit_module;
use roc_forge_codegen::options::CodegenOptions;
use roc_forge_hir::{EmitTarget, Int64Mode, ProjectConfig, lower_module};
use roc_forge_syntax::parse_module;
use roc_forge_types::typecheck_module;

#[test]
fn emits_typescript_js_dts_and_web_component_from_pure_roc() {
    let config = ProjectConfig::parse_toml(
        r#"
[emit]
format = "js+dts"
int64 = "number"

[extern.Arrow]
from = "/vendor/apache-arrow.mjs"

[extern.Arrow.symbols]
table_from_ipc = "tableFromIPC"

[component.arrow-kpi]
module = "ArrowKpi"
dom = "light"
mount = "first-child"
observed_attributes = ["ticket", "price-col"]
properties = ["ticket"]
"#,
    )
    .expect("valid config");

    let src = r#"
import Arrow

ArrowKpi :: {}.{
    Model : { ticket : Str, rows : U64 }
    Msg : [AttrChanged(Str, Str)]

    init : List({ name : Str, value : Str }) -> (Model, List({}))
    init = |_| ({ ticket: "", rows: 0 }, [])

    update : Model, Msg -> (Model, List({}))
    update = |m, msg| match msg {
        AttrChanged("ticket", t) => ({ ..m, ticket: t }, [])
        _ => (m, [])
    }

    decode_summary : Bytes -> U64
    decode_summary = |buf| Arrow.table_from_ipc([buf]).numRows

    view : Model -> [Text(Str)]
    view = |m| Text("Ticket: ${m.ticket}")
}
"#;

    let ast = parse_module(src).expect("parse");
    let hir = lower_module("ArrowKpi", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let comp = config.component_for_module("ArrowKpi");

    // 1. Emit TS
    let ts_opts = CodegenOptions {
        target: EmitTarget::TypeScript,
        ..CodegenOptions::default()
    };
    let ts_out = emit_module(&typed, &ts_opts, comp);
    assert_eq!(ts_out.primary_ext, "ts");
    assert!(ts_out
        .primary_code
        .contains("import { tableFromIPC as Arrow$tableFromIPC } from \"/vendor/apache-arrow.mjs\";"));
    assert!(ts_out
        .primary_code
        .contains("export class ArrowKpiElement extends RocElement<Model, Msg>"));
    assert!(ts_out
        .primary_code
        .contains("customElements.define(\"arrow-kpi\", ArrowKpiElement);"));
    assert!(ts_out.primary_code.contains("get ticket(): string"));

    // 2. Emit JS + d.ts
    let js_opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: true },
        ..CodegenOptions::default()
    };
    let js_out = emit_module(&typed, &js_opts, comp);
    assert_eq!(js_out.primary_ext, "js");
    let dts = js_out.dts_code.expect("should emit companion .d.ts");
    assert!(dts.contains("export type Model ="));
    assert!(dts.contains("export declare class ArrowKpiElement extends RocElement<Model, Msg>"));
}

#[test]
fn supports_shadow_dom_web_component_configuration() {
    let config = ProjectConfig::parse_toml(
        r#"
[component.metric-badge]
module = "MetricBadge"
dom = "shadow"
observed_attributes = ["label"]
"#,
    )
    .expect("valid shadow config");

    let src = r#"
MetricBadge :: {}.{
    Model : { label : Str }
    Msg : [AttrChanged(Str, Str)]
    init = |_| ({ label: "" }, [])
    update = |m, _| (m, [])
    view = |m| Text(m.label)
}
"#;
    let ast = parse_module(src).expect("parse");
    let hir = lower_module("MetricBadge", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        ..CodegenOptions::default()
    };
    let out = emit_module(&typed, &opts, config.component_for_module("MetricBadge"));
    assert!(out.primary_code.contains("dom: \"shadow\""));
    assert!(out
        .primary_code
        .contains("customElements.define(\"metric-badge\", MetricBadgeElement);"));
}

#[test]
fn emits_shadow_dom_component_stylesheets_in_js_and_ts() {
    let config = ProjectConfig::parse_toml(
        r#"
[component.rf-card]
module = "RfCard"
dom = "shadow"
stylesheets = ["rf-base", "./widget.css"]
observed_attributes = ["title"]
"#,
    )
    .expect("valid shadow stylesheet config");

    let src = r#"
RfCard :: {}.{
    Model : { title : Str }
    Msg : [AttrChanged(Str, Str)]
    init = |_| ({ title: "" }, [])
    update = |m, _| (m, [])
    view = |m| Text(m.title)
}
"#;
    let ast = parse_module(src).expect("parse");
    let hir = lower_module("RfCard", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let comp = config.component_for_module("RfCard");

    let js_opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        ..CodegenOptions::default()
    };
    let js_out = emit_module(&typed, &js_opts, comp);
    assert!(js_out.primary_code.contains("dom: \"shadow\","), "{}", js_out.primary_code);
    assert!(
        js_out
            .primary_code
            .contains("stylesheets: [\"rf-base\", \"./widget.css\"],"),
        "{}",
        js_out.primary_code
    );

    let ts_opts = CodegenOptions {
        target: EmitTarget::TypeScript,
        ..CodegenOptions::default()
    };
    let ts_out = emit_module(&typed, &ts_opts, comp);
    assert!(ts_out.primary_code.contains("dom: \"shadow\","), "{}", ts_out.primary_code);
    assert!(
        ts_out
            .primary_code
            .contains("stylesheets: [\"rf-base\", \"./widget.css\"],"),
        "{}",
        ts_out.primary_code
    );
}

#[test]
fn emits_all_extern_binding_kinds_cleanly() {
    let config = ProjectConfig::parse_toml(
        r#"
[extern.Cm]
from = "/vendor/codemirror-sql.mjs"

[extern.Cm.symbols]
basic_setup = "value:basicSetup"
new_view = "new:EditorView"
new_state = "static:EditorState.create"
dispatch = "method:dispatch"
doc_text = "get:state.doc"
set_theme = "set:theme"
now = "global:Date.now"
create_grid = "createGrid"
"#,
    )
    .expect("valid extern config");

    let src = r#"
import Cm

Demo :: {}.{
    build = |el, cfg| {
        st = Cm.new_state({ doc: "SELECT 1", extensions: [Cm.basic_setup({})] })
        view = Cm.new_view({ state: st, parent: el })
        Cm.dispatch(view, cfg)
        Cm.set_theme(view, "dark")
        _t = Cm.now({})
        _g = Cm.create_grid(el, cfg)
        Cm.doc_text(view)
    }
}
"#;

    let ast = parse_module(src).expect("parse");
    let hir = lower_module("Demo", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        ..CodegenOptions::default()
    };
    let out = emit_module(&typed, &opts, None).primary_code;

    assert!(out.contains("EditorState as Cm$EditorState"), "{out}");
    assert!(out.contains("EditorView as Cm$EditorView"), "{out}");
    assert!(out.contains("basicSetup as Cm$basicSetup"), "{out}");
    assert!(out.contains("createGrid as Cm$createGrid"), "{out}");
    assert!(out.contains("Cm$EditorState.create("), "{out}");
    assert!(out.contains("Cm$basicSetup"), "{out}");
    assert!(out.contains("new Cm$EditorView("), "{out}");
    assert!(out.contains("view.dispatch(cfg)"), "{out}");
    assert!(out.contains("_o.theme = _v; return _o;"), "{out}");
    assert!(out.contains("Date.now()"), "{out}");
    assert!(out.contains("view.state.doc"), "{out}");
}

#[test]
fn emits_list_patterns_as_patterns_and_pipes() {
    let config = ProjectConfig::default();
    let src = r#"
Patterns :: {}.{
    describe : List(I64) -> Str
    describe = |xs| match xs {
        [] => "empty"
        [-1] => "minus-one"
        [head, .. as tail] as all => "${head.to_str()}:${tail.len().to_str()}:${all.len().to_str()}"
    }

    pipe_test : Str -> Str
    pipe_test = |s|
        s
        |> Str.trim
        |> Str.concat("!")
}
"#;
    let ast = parse_module(src).expect("parse");
    let hir = lower_module("Patterns", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        ..CodegenOptions::default()
    };
    let out = emit_module(&typed, &opts, None).primary_code;

    assert!(out.contains("Array.isArray("), "{out}");
    assert!(out.contains("=== -1"), "{out}");
    assert!(out.contains(".slice(1)"), "{out}");
    assert!(out.contains("const all ="), "{out}");
    assert!(out.contains("_roc.strConcat(_roc.strTrim(s), \"!\")"), "{out}");
}

#[test]
fn lowers_builtin_js_json_intl_dict_regex_modules_without_extra_imports() {
    let config = ProjectConfig::default();
    let src = r#"
import Js
import Json
import Intl
import Dict
import Regex

StdDemo :: {}.{
    format_price = |n| Intl.format_usd(n)
    has_select = |sql| Regex.test("SELECT", sql)
    parse_obj = |raw| {
        obj = Json.parse(raw)?
        Json.get_str(obj, "name")
    }
    build_map = |k, v| Dict.insert(Dict.empty({}), k, v)
    unwrap_js = |x| Js.from_nullable(x)
}
"#;
    let ast = parse_module(src).expect("parse");
    let hir = lower_module("StdDemo", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        ..CodegenOptions::default()
    };
    let out = emit_module(&typed, &opts, None).primary_code;

    assert!(!out.contains("./Js.js"), "{out}");
    assert!(!out.contains("./Json.js"), "{out}");
    assert!(!out.contains("./Intl.js"), "{out}");
    assert!(!out.contains("./Dict.js"), "{out}");
    assert!(!out.contains("./Regex.js"), "{out}");
    assert!(out.contains("_roc.intlFormatUsd(n)"), "{out}");
    assert!(out.contains("_roc.regexTest(\"SELECT\", sql)"), "{out}");
    assert!(out.contains("_roc.jsonParse(raw)"), "{out}");
    assert!(out.contains("_roc.jsonGetStr(obj, \"name\")"), "{out}");
    assert!(out.contains("_roc.dictInsert(_roc.dictEmpty({}), k, v)"), "{out}");
    assert!(out.contains("_roc.jsFromNullable(x)"), "{out}");
}

#[test]
fn lowers_dom_event_extractors_and_document_theme_helpers() {
    let config = ProjectConfig::default();
    let src = r#"
import Js

WcEvents :: {}.{
    read_val = |ev| Js.event_target_value(ev)
    read_chk = |ev| Js.event_target_checked(ev)
    read_det = |ev| Js.event_detail_str(ev, "name")
    apply_theme = |t, dark| {
        _ = Js.set_doc_attr("data-theme", t)
        _ = Js.hot_reload_css("/static/dist/app-wa.css", "42")
        Js.toggle_doc_class("wa-dark", dark)
    }
    reload = |{}| Js.reload_page({})
}
"#;
    let ast = parse_module(src).expect("parse");
    let hir = lower_module("WcEvents", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        ..CodegenOptions::default()
    };
    let out = emit_module(&typed, &opts, None).primary_code;

    assert!(out.contains("_roc.jsEventTargetValue(ev)"), "{out}");
    assert!(out.contains("_roc.jsEventTargetChecked(ev)"), "{out}");
    assert!(out.contains("_roc.jsEventDetailStr(ev, \"name\")"), "{out}");
    assert!(out.contains("_roc.jsSetDocAttr(\"data-theme\", t)"), "{out}");
    assert!(out.contains("_roc.jsHotReloadCss(\"/static/dist/app-wa.css\", \"42\")"), "{out}");
    assert!(out.contains("_roc.jsToggleDocClass(\"wa-dark\", dark)"), "{out}");
    assert!(out.contains("_roc.jsReloadPage({})"), "{out}");
}

#[test]
fn lowers_web_host_api_extern_to_configured_module() {
    let config = ProjectConfig::parse_toml(
        r#"
[extern.HostApi]
from = "@app/host-api"

[extern.HostApi.symbols]
post_json = "postJson"
"#,
    )
    .expect("valid HostApi extern config");

    let src = r"
import web.HostApi

ApproveWidget :: {}.{
    submit : Str, Str -> {}
    submit = |url, payload|
        HostApi.post_json(url, payload, |_| {}, |_| {})
}
";
    let ast = parse_module(src).expect("parse");
    let hir = lower_module("ApproveWidget", &ast, &config).expect("lower");
    let typed = typecheck_module(hir, Int64Mode::Number);
    let opts = CodegenOptions {
        target: EmitTarget::JavaScript { emit_dts: false },
        runtime_import: "@roc-forge/runtime".into(),
        web_component_runtime_import: "@roc-forge/wc".into(),
        ..CodegenOptions::default()
    };
    let out = emit_module(&typed, &opts, None).primary_code;

    assert!(
        out.contains("import { postJson as HostApi$postJson } from \"@app/host-api\";"),
        "{out}"
    );
    assert!(out.contains("HostApi$postJson(url, payload,"), "{out}");
    assert!(!out.contains("./HostApi.js"), "{out}");
}
