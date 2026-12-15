# 100% Pure Roc 0.1.0 AG Grid 33 + Apache Arrow IPC bridge — zero hand-written JS!

import AgGrid
import ApacheArrow
import Js
import JsJson

GridAdapter :: {}.{
    ControlFrame : [
        Ready({ total_rows : U64, query_ms : F64 }),
        ErrorMsg(Str),
        Ignored,
    ]

    encode_uri : Str -> Str
    encode_uri = |s| Js.encode_uri(s)

    round_u64 : F64 -> U64
    round_u64 = |v| Js.round_u64(v)

    parse_control_frame : Str -> ControlFrame
    parse_control_frame = |raw| match JsJson.parse(raw) {
        Ok(doc) => match JsJson.get_str(doc, "type") {
            Ok("ready") => {
                total_rows = match JsJson.get_u64(doc, "totalRows") {
                    Ok(n) => n
                    Err(_) => 0.U64
                }
                query_ms = match JsJson.get_f64(doc, "queryMs") {
                    Ok(ms) => ms
                    Err(_) => 0.0
                }
                Ready({ total_rows, query_ms })
            }
            Ok("error") => {
                msg = match JsJson.get_str(doc, "message") {
                    Ok(m) => if m.is_empty() { "Query error" } else { m }
                    Err(_) => "Query error"
                }
                ErrorMsg(msg)
            }
            _ => Ignored
        }
        Err(_) => Ignored
    }

    # High-throughput columnar Arrow IPC -> JS row object materializer written 100% in Roc!
    materialize_rows : List(U8), List(U8) -> List(Js.Val)
    materialize_rows = |schema_bytes, payload_bytes| {
        table = ApacheArrow.table_from_ipc([schema_bytes, payload_bytes])
        fields = ApacheArrow.schema_fields(table)
        num_rows = ApacheArrow.num_rows(table)
        num_cols = fields.len()
        var $rows = []
        var $r = 0.U64
        while $r < num_rows {
            var $pairs = []
            var $c = 0.U64
            while $c < num_cols {
                match fields.get($c) {
                    Ok(field) => {
                        col = ApacheArrow.get_child_at(table, $c)
                        cell = ApacheArrow.col_get(col, $r)
                        val =
                            if ApacheArrow.is_date(ApacheArrow.field_type(field)) and !Js.is_null(cell) {
                                Js.from_str(Js.date_iso(Js.to_f64(cell)))
                            } else {
                                cell
                            }
                        $pairs = $pairs.append((ApacheArrow.field_name(field), val))
                    }
                    Err(_) => {}
                }
                $c = $c + 1
            }
            $rows = $rows.append(Js.object_from_pairs($pairs))
            $r = $r + 1
        }
        $rows
    }

    mount_grid : Js.Val -> AgGrid.GridApi
    mount_grid = |host_el| {
        _ = AgGrid.register_modules([AgGrid.all_community_module({})])
        AgGrid.create_grid(
            host_el,
            {
                rowModelType: "infinite",
                cacheBlockSize: 500,
                maxBlocksInCache: 20,
                animateRows: False,
                rowSelection: { mode: "singleRow" },
            },
        )
    }

    destroy_grid : AgGrid.GridApi -> {}
    destroy_grid = |api| AgGrid.destroy(api)
}
