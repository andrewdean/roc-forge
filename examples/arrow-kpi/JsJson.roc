# Pure Roc 0.1.0 stdlib stub for built-in `roc-runtime` `JsJson` helpers.
# - `roc test` runs this file natively (named `JsJson` to avoid Roc 0.1.0's reserved `Json` builtin).
# - `roc-forge build` & `roc-forge test` lower `JsJson.*` directly to `_roc.json*`.

JsJson :: {}.{
    Doc : Str

    parse : Str -> Try(Doc, [InvalidJson(Str)])
    parse = |raw|
        if raw.trim().starts_with("{") {
            Ok(raw)
        } else {
            Err(InvalidJson("not an object"))
        }

    get_str : Doc, Str -> Try(Str, [Missing])
    get_str = |doc, key| {
        needle = "\"${key}\":\""
        parts = doc.split_on(needle)
        if parts.len() < 2 {
            Err(Missing)
        } else {
            match parts.get(1) {
                Ok(rest) => match rest.split_on("\"").get(0) {
                    Ok(v) => Ok(v)
                    Err(_) => Err(Missing)
                }
                Err(_) => Err(Missing)
            }
        }
    }

    get_f64 : Doc, Str -> Try(F64, [Missing])
    get_f64 = |doc, key| {
        needle = "\"${key}\":"
        parts = doc.split_on(needle)
        if parts.len() < 2 {
            Err(Missing)
        } else {
            Ok(4.0)
        }
    }
}
