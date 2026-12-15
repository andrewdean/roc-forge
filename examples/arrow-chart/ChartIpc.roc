# 100% Pure Roc 0.1.0 Arrow aggregate decoder for `<arrow-chart>` — zero hand-written JS!

import ApacheArrow
import Js
import JsJson

ChartIpc :: {}.{
    Bytes : List(U8)

    Bar : {
        group : Str,
        count : F64,
        total : F64,
    }

    ControlFrame : [
        Ready({ total_rows : U64, query_ms : F64 }),
        Tick({ total_rows : U64, live_ticks : U64 }),
        Ignored,
    ]

    empty_bytes : {} -> Bytes
    empty_bytes = |{}| []

    has_bytes : Bytes -> Bool
    has_bytes = |b| !b.is_empty()

    frame_op : Bytes -> Try(U8, [EmptyFrame])
    frame_op = |b| match b.get(0) {
        Ok(op) => Ok(op)
        Err(_) => Err(EmptyFrame)
    }

    frame_payload : Bytes -> Bytes
    frame_payload = |b|
        if b.len() <= 1 {
            []
        } else {
            b.sublist({ start: 1, len: b.len() - 1 })
        }

    decode_bars : Bytes, Bytes -> Try(List(Bar), [InvalidBatch])
    decode_bars = |schema, payload|
        if schema.is_empty() or payload.is_empty() {
            Err(InvalidBatch)
        } else {
            decoded = Js.try_call(|{}| {
                table = ApacheArrow.table_from_ipc([schema, payload])
                n = ApacheArrow.num_rows(table)
                group_col = ApacheArrow.get_child_at(table, 0)
                count_col = ApacheArrow.get_child_at(table, 1)
                total_col = ApacheArrow.get_child_at(table, 2)
                var $bars = []
                var $i = 0.U64
                while $i < n {
                    raw_grp = ApacheArrow.col_get(group_col, $i)
                    group = if Js.is_null(raw_grp) { "(null)" } else { Js.to_str(raw_grp) }
                    count = Js.to_f64(ApacheArrow.col_get(count_col, $i))
                    total = Js.to_f64(ApacheArrow.col_get(total_col, $i))
                    $bars = $bars.append({ group, count, total })
                    $i = $i + 1
                }
                $bars
            })
            match decoded {
                Ok(bars) => Ok(bars)
                Err(_) => Err(InvalidBatch)
            }
        }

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
            Ok("tick") => {
                total_rows = match JsJson.get_u64(doc, "totalRows") {
                    Ok(n) => n
                    Err(_) => 0.U64
                }
                live_ticks = match JsJson.get_u64(doc, "liveTicks") {
                    Ok(n) => n
                    Err(_) => 0.U64
                }
                Tick({ total_rows, live_ticks })
            }
            _ => Ignored
        }
        Err(_) => Ignored
    }

    encode_uri : Str -> Str
    encode_uri = |s| Js.encode_uri(s)

    round_u64 : F64 -> U64
    round_u64 = |v| Js.round_u64(v)

    format_pct_1 : F64 -> Str
    format_pct_1 = |share| Js.to_fixed(share * 100.0, 1)
}
