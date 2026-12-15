# Pure Roc 0.1.0 extern interface + offline test stub for `/vendor/apache-arrow.mjs`.
# - `roc test` & `roc-forge test` execute this mock table directly.
# - `roc-forge build` swaps `import ApacheArrow` for `/vendor/apache-arrow.mjs` via `roc-forge.toml`!

import Js

ApacheArrow :: {}.{
    Column : List(Js.Val)

    Table : {
        num_rows : U64,
        columns : List(Column),
    }

    table_from_ipc : List(List(U8)) -> Table
    table_from_ipc = |chunks| {
        payload = match chunks.get(1) {
            Ok(p) => p
            Err(_) => []
        }
        rc = match payload.get(0) {
            Ok(n) => n.to_u64().to_f64()
            Err(_) => 0.0
        }
        vwap_v = match payload.get(1) {
            Ok(n) => n.to_u64().to_f64()
            Err(_) => 0.0
        }
        {
            num_rows: if payload.is_empty() { 0.U64 } else { 1.U64 },
            columns: [
                [NumVal(rc)],
                [NumVal(12500.0)],
                [NumVal(50.0)],
                [NumVal(100.0)],
                [NumVal(250.0)],
                [NumVal(vwap_v)],
                [NumVal(2500000.0)],
            ],
        }
    }

    num_rows : Table -> U64
    num_rows = |t| t.num_rows

    get_child_at : Table, U64 -> Column
    get_child_at = |t, idx| match t.columns.get(idx) {
        Ok(col) => col
        Err(_) => []
    }

    col_get : Column, U64 -> Js.Val
    col_get = |col, row| match col.get(row) {
        Ok(v) => v
        Err(_) => NullVal
    }
}
