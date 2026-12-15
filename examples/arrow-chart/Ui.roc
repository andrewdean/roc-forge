# Pure Roc 0.1.0 Keyed Virtual DOM + SVG + Typed Event DSL for `roc-web-component`.

Ui(msg) :: [
    Element({
        tag : Str,
        key : Str,
        attrs : List({ name : Str, value : Str }),
        styles : List({ name : Str, value : Str }),
        events : List({ name : Str, key : Str, prevent_default : Bool, msg : msg }),
        children : List(Ui(msg)),
    }),
    Text(Str),
].{
    Attr : { name : Str, value : Str }
    Style : { name : Str, value : Str }
    AttrEntry : { name : Str, value : Str }

    Sub : [
        Ws({ id : Str, url : Str, binary : Bool }),
        Interval({ id : Str, ms : U64 }),
    ]

    Cmd : [
        DispatchEvent({ name : Str, detail_json : Str, bubbles : Bool }),
        WsSend({ id : Str, payload : Str }),
        StorageSet({ key : Str, value : Str }),
        ClipboardWrite(Str),
        FetchText({ id : Str, url : Str }),
    ]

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

    ws_sub : Str, Str -> Sub
    ws_sub = |id, url| Ws({ id, url, binary: True })

    dispatch_event : Str, Str, Bool -> Cmd
    dispatch_event = |name, detail_json, bubbles|
        DispatchEvent({ name, detail_json, bubbles })

    attr : Str, Str -> Attr
    attr = |name, value| { name, value }

    class : Str -> Attr
    class = |v| attr("class", v)

    role : Str -> Attr
    role = |v| attr("role", v)

    aria_label : Str -> Attr
    aria_label = |v| attr("aria-label", v)

    aria_pressed : Bool -> Attr
    aria_pressed = |b| attr("aria-pressed", if b { "true" } else { "false" })

    style : Str, Str -> Style
    style = |name, value| { name, value }

    on : Str, m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on = |name, msg| { name, key: "", prevent_default: False, msg }

    on_click : m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_click = |msg| on("click", msg)

    on_mouse_enter : m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_mouse_enter = |msg| on("mouseenter", msg)

    on_mouse_leave : m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_mouse_leave = |msg| on("mouseleave", msg)

    on_focus : m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_focus = |msg| on("focus", msg)

    on_blur : m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_blur = |msg| on("blur", msg)

    on_key_down : Str, Bool, m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_key_down = |key, prevent_default, msg| { name: "keydown", key, prevent_default, msg }

    on_key_up : Str, m -> { name : Str, key : Str, prevent_default : Bool, msg : m }
    on_key_up = |key, msg| { name: "keyup", key, prevent_default: False, msg }

    text : Str -> Ui(m)
    text = |s| Text(s)

    el : Str, Str, List(Attr), List(Style), List({ name : Str, key : Str, prevent_default : Bool, msg : m }), List(Ui(m)) -> Ui(m)
    el = |tag, key, attrs, styles, events, children|
        Element({ tag, key, attrs, styles, events, children })

    div : List(Attr), List(Ui(m)) -> Ui(m)
    div = |attrs, children| el("div", "", attrs, [], [], children)

    span : List(Attr), List(Ui(m)) -> Ui(m)
    span = |attrs, children| el("span", "", attrs, [], [], children)

    h2 : List(Attr), List(Ui(m)) -> Ui(m)
    h2 = |attrs, children| el("h2", "", attrs, [], [], children)

    button : Str, List(Attr), List({ name : Str, key : Str, prevent_default : Bool, msg : m }), List(Ui(m)) -> Ui(m)
    button = |key, attrs, events, children|
        el("button", key, [attr("type", "button")].concat(attrs), [], events, children)

    svg : List(Attr), List(Ui(m)) -> Ui(m)
    svg = |attrs, children| el("svg", "", attrs, [], [], children)

    svg_g : Str, List(Attr), List({ name : Str, key : Str, prevent_default : Bool, msg : m }), List(Ui(m)) -> Ui(m)
    svg_g = |key, attrs, events, children| el("g", key, attrs, [], events, children)

    svg_line : List(Attr) -> Ui(m)
    svg_line = |attrs| el("line", "", attrs, [], [], [])

    svg_circle : List(Attr) -> Ui(m)
    svg_circle = |attrs| el("circle", "", attrs, [], [], [])

    svg_text : List(Attr), Str -> Ui(m)
    svg_text = |attrs, content| el("text", "", attrs, [], [], [Text(content)])
}
