# Pure Roc 0.1.0 stdlib stub for built-in `roc-runtime` `Js` helpers.
# - `roc test` runs this file natively.
# - `roc-forge build` & `roc-forge test` lower `Js.*` directly to `_roc.js*` (zero extra imports).

Js :: {}.{
    Val : [NumVal(F64), StrVal(Str), BoolVal(Bool), NullVal, Handle(Str)]

    try_call : ({} -> a) -> Try(a, [JsError(Str)])
    try_call = |fn| Ok(fn({}))

    is_null : Val -> Bool
    is_null = |v| match v {
        NullVal => True
        _ => False
    }

    to_f64 : Val -> F64
    to_f64 = |v| match v {
        NumVal(n) => n
        _ => 0.0
    }

    to_u64 : Val -> U64
    to_u64 = |v| match v {
        NumVal(n) => round_u64(n)
        _ => 0.U64
    }

    to_str : Val -> Str
    to_str = |v| match v {
        StrVal(s) => s
        NumVal(n) => n.to_str()
        BoolVal(b) => if b { "true" } else { "false" }
        _ => ""
    }

    encode_uri : Str -> Str
    encode_uri = |s| s

    round_u64 : F64 -> U64
    round_u64 = |v|
        if v <= 0.0 {
            0.U64
        } else {
            s = (v + 0.5).to_str()
            whole_str = match s.split_on(".").get(0) {
                Ok(p) => p
                Err(_) => "0"
            }
            var $acc = 0.U64
            for b in whole_str.to_utf8() {
                if b >= 48 and b <= 57 {
                    $acc = $acc * 10 + (b - 48).to_u64()
                }
            }
            $acc
        }

    object_from_pairs : List((Str, Val)) -> Val
    object_from_pairs = |_| Handle("object")
}
