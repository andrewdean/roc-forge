# Pure Roc 0.1.0 extern interface + offline test stub for `/vendor/apache-arrow.mjs`.

import Js

ApacheArrow :: {}.{
    FieldType : { kind : Str }
    Field : { name : Str, field_type : FieldType }
    Column : List(Js.Val)
    Table : { num_rows : U64, fields : List(Field), columns : List(Column) }

    table_from_ipc : List(List(U8)) -> Table
    table_from_ipc = |_| {
        num_rows: 1,
        fields: [
            { name: "trade_id", field_type: { kind: "int" } },
            { name: "symbol", field_type: { kind: "utf8" } },
        ],
        columns: [[NumVal(101.0)], [StrVal("AAPL")]],
    }

    schema_fields : Table -> List(Field)
    schema_fields = |t| t.fields

    num_rows : Table -> U64
    num_rows = |t| t.num_rows

    get_child_at : Table, U64 -> Column
    get_child_at = |t, idx| match t.columns.get(idx) {
        Ok(c) => c
        Err(_) => []
    }

    col_get : Column, U64 -> Js.Val
    col_get = |col, row| match col.get(row) {
        Ok(v) => v
        Err(_) => NullVal
    }

    field_name : Field -> Str
    field_name = |f| f.name

    field_type : Field -> FieldType
    field_type = |f| f.field_type

    is_date : FieldType -> Bool
    is_date = |t| t.kind == "date"
}
