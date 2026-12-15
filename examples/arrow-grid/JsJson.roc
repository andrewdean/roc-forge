# Pure Roc 0.1.0 stdlib stub for built-in `roc-runtime` `JsJson` helpers.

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

    get_u64 : Doc, Str -> Try(U64, [Missing])
    get_u64 = |doc, key| {
        needle = "\"${key}\":"
        parts = doc.split_on(needle)
        if parts.len() < 2 {
            Err(Missing)
        } else {
            match parts.get(1) {
                Ok(rest) => {
                    var $acc = 0.U64
                    for b in rest.to_utf8() {
                        if b >= 48 and b <= 57 {
                            $acc = $acc * 10 + (b - 48).to_u64()
                        } else {
                            break
                        }
                    }
                    Ok($acc)
                }
                Err(_) => Err(Missing)
            }
        }
    }

    get_f64 : Doc, Str -> Try(F64, [Missing])
    get_f64 = |doc, key| match get_u64(doc, key) {
        Ok(n) => Ok(n.to_f64())
        Err(_) => Err(Missing)
    }
}
