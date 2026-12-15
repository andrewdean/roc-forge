# Pure Roc 0.1.0 extern interface + offline test stub for `/vendor/apache-arrow.mjs`.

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
        if payload.is_empty() {
            { num_rows: 0, columns: [] }
        } else {
            {
                num_rows: 3,
                columns: [
                    [StrVal("AAPL"), StrVal("NVDA"), StrVal("BRK")],
                    [NumVal(400.0), NumVal(600.0), NumVal(100.0)],
                    [NumVal(12000.0), NumVal(9000.0), NumVal(15000.0)],
                ],
            }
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
