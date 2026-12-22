//! Pure, deterministic, XSS-safe `Html`, `Attr`, and `Datastar` DSL for `roc-forge-eval`.
//!
//! Produces HTML5 output byte-for-byte identical to `roc-forge-codegen`'s embedded
//! `roc_html` runtime (`--emit=rs`) so pure-Roc portlet views render identically across
//! interpreted (`eval`), WebAssembly (`wasm`), and compiled Rust (`rs`) engines.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use roc_forge_hir::HtmlEmitConfig;
use roc_forge_script::{ScriptError, ScriptValue};

use crate::env::Val;

/// HTML5 void elements that must not emit closing tags.
const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Boolean HTML attributes rendered bare when true and omitted when false.
const BOOLEAN_ATTRS: &[&str] = &[
    "disabled", "hidden", "checked", "selected", "readonly", "required", "multiple", "open",
    "autofocus", "novalidate",
];

/// Escapes untrusted text for safe insertion into HTML element bodies and quoted attribute values.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Evaluates `Html.<func>(args...)` with full parity to `roc-forge-codegen --emit=rs`.
pub fn call_html(func: &str, args: &[Val], html_cfg: &HtmlEmitConfig) -> Result<Val, ScriptError> {
    match func {
        "none" => Ok(Val::tag("HtmlFragment", vec![Val::list(Vec::new())])),
        "text" => {
            let s = args
                .first()
                .map(val_to_text)
                .unwrap_or_default();
            Ok(Val::tag("HtmlText", vec![Val::str(s)]))
        }
        "fragment" => {
            let children = expect_list_arg("Html.fragment", args.first())?;
            Ok(Val::tag("HtmlFragment", vec![Val::list(children)]))
        }
        "to_html" | "render" => {
            let node = args.first().ok_or_else(|| ScriptError::InvalidArity {
                callee: format!("Html.{func}"),
                expected: 1,
                found: 0,
            })?;
            let html = render_val_to_html(node, &html_cfg.key_attr)?;
            Ok(Val::str(html))
        }
        "keyed" => {
            let tag = args.first().map(val_to_text).unwrap_or_else(|| "div".to_owned());
            let key = args.get(1).map(val_to_text).unwrap_or_default();
            let attrs = expect_list_arg("Html.keyed", args.get(2))?;
            let children = expect_list_arg("Html.keyed", args.get(3))?;
            Ok(make_element(tag, key, attrs, children))
        }
        "node" | "element" => {
            let tag = args.first().map(val_to_text).unwrap_or_else(|| "div".to_owned());
            let attrs = expect_list_arg("Html.node", args.get(1))?;
            let children = expect_list_arg("Html.node", args.get(2))?;
            Ok(make_element(tag, String::new(), attrs, children))
        }
        tag_fn => {
            let tag_name = match tag_fn {
                "main_" => "main",
                "svg_text" => "text",
                other => other,
            };
            let attrs = expect_list_arg(&format!("Html.{tag_fn}"), args.first())?;
            let children = expect_list_arg(&format!("Html.{tag_fn}"), args.get(1))?;
            Ok(make_element(tag_name.to_owned(), String::new(), attrs, children))
        }
    }
}

/// Evaluates `Attr.<func>(args...)` with full parity to `roc-forge-codegen --emit=rs`.
pub fn call_attr(func: &str, args: &[Val], html_cfg: &HtmlEmitConfig) -> Result<Val, ScriptError> {
    match func {
        "none" => Ok(Val::tag("AttrNone", Vec::new())),
        "attr" => {
            let k = args.first().map(val_to_text).unwrap_or_default();
            let v = args.get(1).map(val_to_text).unwrap_or_default();
            Ok(Val::tag("AttrPair", vec![Val::str(k), Val::str(v)]))
        }
        "data" => {
            let k = args.first().map(val_to_text).unwrap_or_default();
            let v = args.get(1).map(val_to_text).unwrap_or_default();
            Ok(Val::tag(
                "AttrPair",
                vec![Val::str(format!("data-{k}")), Val::str(v)],
            ))
        }
        "style" => {
            let k = args.first().map(val_to_text).unwrap_or_default();
            let v = args.get(1).map(val_to_text).unwrap_or_default();
            Ok(Val::tag("AttrStyle", vec![Val::str(k), Val::str(v)]))
        }
        "disabled" | "hidden" | "selected" | "checked" | "readonly" | "required" | "open" => {
            let enabled = match args.first() {
                Some(Val::Bool(b)) => *b,
                Some(other) => {
                    return Err(ScriptError::TypeMismatch {
                        expected: "Bool".to_owned(),
                        found: other.type_name().to_owned(),
                        context: format!("Attr.{func}"),
                    });
                }
                None => false,
            };
            if enabled {
                Ok(Val::tag(
                    "AttrPair",
                    vec![Val::str(func), Val::str("true")],
                ))
            } else {
                Ok(Val::tag("AttrNone", Vec::new()))
            }
        }
        "aria_pressed" => {
            let pressed = match args.first() {
                Some(Val::Bool(b)) => *b,
                Some(other) => {
                    return Err(ScriptError::TypeMismatch {
                        expected: "Bool".to_owned(),
                        found: other.type_name().to_owned(),
                        context: "Attr.aria_pressed".to_owned(),
                    });
                }
                None => false,
            };
            Ok(Val::tag(
                "AttrPair",
                vec![
                    Val::str("aria-pressed"),
                    Val::str(if pressed { "true" } else { "false" }),
                ],
            ))
        }
        "colspan" => {
            let n = args.first().map(val_to_text).unwrap_or_else(|| "1".to_owned());
            Ok(Val::tag("AttrPair", vec![Val::str("colspan"), Val::str(n)]))
        }
        "tabindex" => {
            let n = args.first().map(val_to_text).unwrap_or_else(|| "0".to_owned());
            Ok(Val::tag("AttrPair", vec![Val::str("tabindex"), Val::str(n)]))
        }
        named => {
            let prefix = &html_cfg.hypermedia_prefix;
            let attr_name = match named {
                "type_" => "type".to_owned(),
                "aria_label" => "aria-label".to_owned(),
                "view_box" => "viewBox".to_owned(),
                "hm_get" => format!("{prefix}get"),
                "hm_post" => format!("{prefix}post"),
                "hm_target" => format!("{prefix}target"),
                "hm_swap" => format!("{prefix}swap"),
                "hm_key" | "key" => html_cfg.key_attr.clone(),
                "hm_trigger" => format!("{prefix}trigger"),
                "hm_include" => format!("{prefix}include"),
                "hm_push_url" => format!("{prefix}push-url"),
                other => other.replace('_', "-"),
            };
            let v = args.first().map(val_to_text).unwrap_or_default();
            Ok(Val::tag("AttrPair", vec![Val::str(attr_name), Val::str(v)]))
        }
    }
}

/// Evaluates `Datastar.<func>(args...)` helpers for Datastar & JSON-envelope SSE patch formatting.
pub fn call_datastar(
    func: &str,
    args: &[Val],
    html_cfg: &HtmlEmitConfig,
) -> Result<Val, ScriptError> {
    match func {
        "patch_elements" => {
            let selector = args.first().map(val_to_text).unwrap_or_default();
            let mode = args
                .get(1)
                .map(val_to_text)
                .unwrap_or_else(|| "outer".to_owned());
            let html = match args.get(2) {
                Some(node) => render_val_or_str(node, &html_cfg.key_attr)?,
                None => String::new(),
            };
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str("datastar-patch-elements"));
            rec.insert(Arc::from("selector"), Val::str(selector));
            rec.insert(Arc::from("mode"), Val::str(mode));
            rec.insert(Arc::from("html"), Val::str(html));
            Ok(Val::tag("SsePatch", vec![Val::record(rec)]))
        }
        "json_patch" | "json_patch_elements" => {
            let selector = args
                .first()
                .map(val_to_text)
                .unwrap_or_else(|| "host".to_owned());
            let mode = args
                .get(1)
                .map(val_to_text)
                .unwrap_or_else(|| "innerHTML".to_owned());
            let html = match args.get(2) {
                Some(node) => render_val_or_str(node, &html_cfg.key_attr)?,
                None => String::new(),
            };
            let mut rec = BTreeMap::new();
            rec.insert(Arc::from("event"), Val::str("roc-patch-elements"));
            rec.insert(Arc::from("selector"), Val::str(selector));
            rec.insert(Arc::from("mode"), Val::str(mode));
            rec.insert(Arc::from("html"), Val::str(html));
            Ok(Val::tag("SsePatch", vec![Val::record(rec)]))
        }
        "format_sse" => {
            let selector = args.first().map(val_to_text).unwrap_or_default();
            let mode = args
                .get(1)
                .map(val_to_text)
                .unwrap_or_else(|| "outer".to_owned());
            let html = match args.get(2) {
                Some(node) => render_val_or_str(node, &html_cfg.key_attr)?,
                None => String::new(),
            };
            Ok(Val::str(format_datastar_sse_frame(&selector, &mode, &html)))
        }
        other => Err(ScriptError::UndefinedSymbol {
            name: format!("Datastar.{other}"),
        }),
    }
}

/// Formats a complete Datastar `datastar-patch-elements` SSE frame.
pub fn format_datastar_sse_frame(selector: &str, mode: &str, html: &str) -> String {
    let mut out = String::from("event: datastar-patch-elements\n");
    if !selector.is_empty() {
        let _ = writeln!(out, "data: selector {selector}");
    }
    if !mode.is_empty() {
        let _ = writeln!(out, "data: mode {mode}");
    }
    for line in html.lines() {
        let _ = writeln!(out, "data: elements {line}");
    }
    out.push('\n');
    out
}

/// Serializes an evaluated `Val` VNode into an XSS-escaped HTML5 string.
pub fn render_val_to_html(val: &Val, key_attr: &str) -> Result<String, ScriptError> {
    let mut out = String::new();
    write_val_html(val, key_attr, &mut out)?;
    Ok(out)
}

/// Serializes a `Val` that is either a `VNode` or already an HTML `Str`.
pub fn render_val_or_str(val: &Val, key_attr: &str) -> Result<String, ScriptError> {
    match val {
        Val::Str(s) => Ok(s.as_ref().to_owned()),
        other => render_val_to_html(other, key_attr),
    }
}

/// Serializes a `ScriptValue` VNode (e.g., returned across the `ServiceEngine` boundary) to HTML5.
pub fn render_script_vnode_to_html(
    val: &ScriptValue,
    key_attr: &str,
) -> Result<String, ScriptError> {
    let mut out = String::new();
    write_script_html(val, key_attr, &mut out)?;
    Ok(out)
}

fn make_element(tag: String, key: String, attrs: Vec<Val>, children: Vec<Val>) -> Val {
    let mut fields = BTreeMap::new();
    fields.insert(Arc::from("tag"), Val::str(tag));
    fields.insert(Arc::from("key"), Val::str(key));
    fields.insert(Arc::from("attrs"), Val::list(attrs));
    fields.insert(Arc::from("children"), Val::list(children));
    Val::tag("HtmlElement", vec![Val::record(fields)])
}

fn expect_list_arg(callee: &str, arg: Option<&Val>) -> Result<Vec<Val>, ScriptError> {
    match arg {
        None => Ok(Vec::new()),
        Some(Val::List(items)) => Ok(items.to_vec()),
        Some(other) => Err(ScriptError::TypeMismatch {
            expected: "List".to_owned(),
            found: other.type_name().to_owned(),
            context: callee.to_owned(),
        }),
    }
}

fn val_to_text(val: &Val) -> String {
    match val {
        Val::Str(s) => s.as_ref().to_owned(),
        Val::I64(n) => n.to_string(),
        Val::U64(n) => n.to_string(),
        Val::F64(n) => n.to_string(),
        Val::Bool(b) => b.to_string(),
        Val::Nominal { inner, .. } => val_to_text(inner),
        other => format!("{other:?}"),
    }
}

fn write_val_html(val: &Val, key_attr: &str, out: &mut String) -> Result<(), ScriptError> {
    match val {
        Val::Tag { name, payload } if name.as_ref() == "HtmlText" => {
            if let Some(Val::Str(s)) = payload.first() {
                out.push_str(&escape_html(s));
            }
            Ok(())
        }
        Val::Tag { name, payload } if name.as_ref() == "HtmlFragment" => {
            if let Some(Val::List(nodes)) = payload.first() {
                for node in nodes.iter() {
                    write_val_html(node, key_attr, out)?;
                }
            }
            Ok(())
        }
        Val::Tag { name, payload } if name.as_ref() == "HtmlElement" => {
            let Some(Val::Record(fields)) = payload.first() else {
                return Err(ScriptError::TypeMismatch {
                    expected: "HtmlElement record".to_owned(),
                    found: "malformed HtmlElement".to_owned(),
                    context: "Html.to_html".to_owned(),
                });
            };
            let tag = fields
                .get("tag")
                .map(val_to_text)
                .unwrap_or_else(|| "div".to_owned());
            let key = fields.get("key").map(val_to_text).unwrap_or_default();
            let attrs = match fields.get("attrs") {
                Some(Val::List(a)) => a.as_ref(),
                _ => &[],
            };
            let children = match fields.get("children") {
                Some(Val::List(c)) => c.as_ref(),
                _ => &[],
            };

            let _ = write!(out, "<{tag}");
            let mut classes: Vec<String> = Vec::new();
            let mut styles: Vec<(String, String)> = Vec::new();
            let mut has_explicit_key = false;

            for attr in attrs {
                if let Val::Tag { name, payload } = attr {
                    match name.as_ref() {
                        "AttrNone" => {}
                        "AttrStyle" => {
                            let k = payload.first().map(val_to_text).unwrap_or_default();
                            let v = payload.get(1).map(val_to_text).unwrap_or_default();
                            styles.push((k, v));
                        }
                        "AttrPair" => {
                            let k = payload.first().map(val_to_text).unwrap_or_default();
                            let v = payload.get(1).map(val_to_text).unwrap_or_default();
                            if k == "class" {
                                if !v.trim().is_empty() {
                                    classes.push(v);
                                }
                                continue;
                            }
                            if k == key_attr {
                                has_explicit_key = true;
                            }
                            if BOOLEAN_ATTRS.contains(&k.as_str()) {
                                if v == "true" || v == k || v.is_empty() {
                                    let _ = write!(out, " {k}");
                                }
                                continue;
                            }
                            let _ = write!(out, " {k}=\"{}\"", escape_html(&v));
                        }
                        _ => {}
                    }
                }
            }

            if !key.is_empty() && !has_explicit_key {
                let _ = write!(out, " {key_attr}=\"{}\"", escape_html(&key));
            }
            if !classes.is_empty() {
                let merged = classes.join(" ");
                let _ = write!(out, " class=\"{}\"", escape_html(&merged));
            }
            if !styles.is_empty() {
                out.push_str(" style=\"");
                for (k, v) in styles {
                    let _ = write!(out, "{}:{};", escape_html(&k), escape_html(&v));
                }
                out.push('"');
            }

            out.push('>');
            if VOID_TAGS.contains(&tag.as_str()) {
                return Ok(());
            }
            for child in children {
                write_val_html(child, key_attr, out)?;
            }
            let _ = write!(out, "</{tag}>");
            Ok(())
        }
        Val::Str(s) => {
            out.push_str(&escape_html(s));
            Ok(())
        }
        Val::List(nodes) => {
            for node in nodes.iter() {
                write_val_html(node, key_attr, out)?;
            }
            Ok(())
        }
        other => Err(ScriptError::TypeMismatch {
            expected: "Html.VNode".to_owned(),
            found: other.type_name().to_owned(),
            context: "Html.to_html".to_owned(),
        }),
    }
}

fn script_val_to_text(val: &ScriptValue) -> String {
    match val {
        ScriptValue::Str(s) => s.as_ref().to_owned(),
        ScriptValue::I64(n) => n.to_string(),
        ScriptValue::U64(n) => n.to_string(),
        ScriptValue::F64(n) => n.to_string(),
        ScriptValue::Bool(b) => b.to_string(),
        ScriptValue::Nominal { inner, .. } => script_val_to_text(inner),
        other => format!("{other:?}"),
    }
}

fn write_script_html(
    val: &ScriptValue,
    key_attr: &str,
    out: &mut String,
) -> Result<(), ScriptError> {
    match val {
        ScriptValue::Tag { name, payload } if name.as_ref() == "HtmlText" => {
            if let Some(ScriptValue::Str(s)) = payload.first() {
                out.push_str(&escape_html(s));
            }
            Ok(())
        }
        ScriptValue::Tag { name, payload } if name.as_ref() == "HtmlFragment" => {
            if let Some(ScriptValue::List(nodes)) = payload.first() {
                for node in nodes.iter() {
                    write_script_html(node, key_attr, out)?;
                }
            }
            Ok(())
        }
        ScriptValue::Tag { name, payload } if name.as_ref() == "HtmlElement" => {
            let Some(ScriptValue::Record(fields)) = payload.first() else {
                return Err(ScriptError::TypeMismatch {
                    expected: "HtmlElement record".to_owned(),
                    found: "malformed HtmlElement".to_owned(),
                    context: "render_script_vnode_to_html".to_owned(),
                });
            };
            let tag = fields
                .get("tag")
                .map(script_val_to_text)
                .unwrap_or_else(|| "div".to_owned());
            let key = fields
                .get("key")
                .map(script_val_to_text)
                .unwrap_or_default();
            let attrs = match fields.get("attrs") {
                Some(ScriptValue::List(a)) => a.as_ref(),
                _ => &[],
            };
            let children = match fields.get("children") {
                Some(ScriptValue::List(c)) => c.as_ref(),
                _ => &[],
            };

            let _ = write!(out, "<{tag}");
            let mut classes: Vec<String> = Vec::new();
            let mut styles: Vec<(String, String)> = Vec::new();
            let mut has_explicit_key = false;

            for attr in attrs {
                if let ScriptValue::Tag { name, payload } = attr {
                    match name.as_ref() {
                        "AttrNone" => {}
                        "AttrStyle" => {
                            let k = payload.first().map(script_val_to_text).unwrap_or_default();
                            let v = payload.get(1).map(script_val_to_text).unwrap_or_default();
                            styles.push((k, v));
                        }
                        "AttrPair" => {
                            let k = payload.first().map(script_val_to_text).unwrap_or_default();
                            let v = payload.get(1).map(script_val_to_text).unwrap_or_default();
                            if k == "class" {
                                if !v.trim().is_empty() {
                                    classes.push(v);
                                }
                                continue;
                            }
                            if k == key_attr {
                                has_explicit_key = true;
                            }
                            if BOOLEAN_ATTRS.contains(&k.as_str()) {
                                if v == "true" || v == k || v.is_empty() {
                                    let _ = write!(out, " {k}");
                                }
                                continue;
                            }
                            let _ = write!(out, " {k}=\"{}\"", escape_html(&v));
                        }
                        _ => {}
                    }
                }
            }

            if !key.is_empty() && !has_explicit_key {
                let _ = write!(out, " {key_attr}=\"{}\"", escape_html(&key));
            }
            if !classes.is_empty() {
                let merged = classes.join(" ");
                let _ = write!(out, " class=\"{}\"", escape_html(&merged));
            }
            if !styles.is_empty() {
                out.push_str(" style=\"");
                for (k, v) in styles {
                    let _ = write!(out, "{}:{};", escape_html(&k), escape_html(&v));
                }
                out.push('"');
            }

            out.push('>');
            if VOID_TAGS.contains(&tag.as_str()) {
                return Ok(());
            }
            for child in children {
                write_script_html(child, key_attr, out)?;
            }
            let _ = write!(out, "</{tag}>");
            Ok(())
        }
        ScriptValue::Str(s) => {
            out.push_str(&escape_html(s));
            Ok(())
        }
        ScriptValue::List(nodes) => {
            for node in nodes.iter() {
                write_script_html(node, key_attr, out)?;
            }
            Ok(())
        }
        other => Err(ScriptError::TypeMismatch {
            expected: "Html.VNode".to_owned(),
            found: other.type_name().to_owned(),
            context: "render_script_vnode_to_html".to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use roc_forge_script::{CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptValue};

    use crate::eval_module_function;

    #[test]
    fn html_and_attr_dsl_escapes_xss_merges_classes_and_handles_void_and_booleans() {
        let src = r#"
module [render_card]

render_card = |title| {
    node = Html.div(
        [
            Attr.class("card"),
            Attr.class("card-active"),
            Attr.id("c-1"),
            Attr.style("color", "red"),
            Attr.style("gap", "8px"),
            Attr.hm_post("/mfe/demo/ack"),
            Attr.disabled(Bool.false),
        ],
        [
            Html.h3([], [Html.text(title)]),
            Html.input([Attr.type_("text"), Attr.disabled(Bool.true), Attr.none], []),
            Html.keyed("span", "row-1", [Attr.aria_pressed(Bool.true)], [Html.text("ok")]),
            Html.none,
        ],
    )
    Html.to_html(node)
}
"#;
        let out = eval_module_function(
            "Card",
            src,
            "render_card",
            &[ScriptValue::str("<script>alert('x')</script>")],
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::pure_default(),
        )
        .expect("eval html");
        assert_eq!(
            out.value,
            ScriptValue::str(
                "<div id=\"c-1\" data-hx-post=\"/mfe/demo/ack\" class=\"card card-active\" style=\"color:red;gap:8px;\"><h3>&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;</h3><input type=\"text\" disabled><span aria-pressed=\"true\" data-key=\"row-1\">ok</span></div>"
            )
        );
    }

    #[test]
    fn service_dsl_builders_construct_http_sse_ws_grpc_flight_and_outbound_calls() {
        let src = r##"
module [demo]

demo = |_| {
    resp = Response.html_fragment(Html.p([], [Html.text("hi")]), { swap: "morph", target: "#root" })
    sse = Sse.patch_elements("#list", "innerHTML", Html.span([], [Html.text("live")]))
    ws = Ws.send_json({ ok: Bool.true })
    grpc = Grpc.unary({ count: 3 })
    flight = Flight.info({ dataset: "alerts" })
    call = Call.graphql("lineage_gql", "{ health }", {})
    { resp, sse, ws, grpc, flight, call }
}
"##;
        let out = eval_module_function(
            "SvcDsl",
            src,
            "demo",
            &[ScriptValue::Unit],
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            EvalBudget::pure_default(),
        )
        .expect("eval service dsl");
        let rec = out.value.as_record().expect("record");
        assert!(matches!(rec.get("resp"), Some(ScriptValue::Tag { name, .. }) if name.as_ref() == "HttpResponse"));
        assert!(matches!(rec.get("sse"), Some(ScriptValue::Tag { name, .. }) if name.as_ref() == "SsePatch"));
        assert!(matches!(rec.get("ws"), Some(ScriptValue::Tag { name, .. }) if name.as_ref() == "WsSendText"));
        assert!(matches!(rec.get("grpc"), Some(ScriptValue::Tag { name, .. }) if name.as_ref() == "GrpcUnary"));
        assert!(matches!(rec.get("flight"), Some(ScriptValue::Tag { name, .. }) if name.as_ref() == "FlightInfo"));
        assert!(matches!(rec.get("call"), Some(ScriptValue::Tag { name, .. }) if name.as_ref() == "OutboundCall"));
    }
}
