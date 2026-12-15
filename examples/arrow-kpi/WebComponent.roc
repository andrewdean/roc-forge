# Pure Roc 0.1.0 TEA Web Component effect & subscription types.
# Consumed by `runtime/roc-web-component.{ts,js}` at runtime.

WebComponent :: {}.{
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
}
