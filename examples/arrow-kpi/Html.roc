# Pure Roc 0.1.0 Virtual DOM / SVG DSL consumed by `roc-web-component`.
# Valid standalone Roc 0.1.0 — passes `roc check` and `roc test` natively.

Html :: [
    Element({
        tag : Str,
        attrs : List({ name : Str, value : Str }),
        children : List(Html),
    }),
    Text(Str),
].{
    Attr : { name : Str, value : Str }

    attr : Str, Str -> Attr
    attr = |name, value| { name, value }

    class : Str -> Attr
    class = |v| attr("class", v)

    href : Str -> Attr
    href = |v| attr("href", v)

    title : Str -> Attr
    title = |v| attr("title", v)

    download : Attr
    download = attr("download", "")

    text : Str -> Html
    text = |s| Text(s)

    element : Str, List(Attr), List(Html) -> Html
    element = |tag, attrs, children| Element({ tag, attrs, children })

    div : List(Attr), List(Html) -> Html
    div = |attrs, children| element("div", attrs, children)

    span : List(Attr), List(Html) -> Html
    span = |attrs, children| element("span", attrs, children)

    strong : List(Attr), List(Html) -> Html
    strong = |attrs, children| element("strong", attrs, children)

    a : List(Attr), List(Html) -> Html
    a = |attrs, children| element("a", attrs, children)
}
