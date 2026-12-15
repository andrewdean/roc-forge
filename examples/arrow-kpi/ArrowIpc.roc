# 100% Pure Roc 0.1.0 Arrow IPC decoder for `<arrow-kpi>` — zero hand-written JS!
# Compiles directly against `/vendor/apache-arrow.mjs` + built-in `Json` & `Js` runtime helpers.

import ApacheArrow
import Js
import JsJson

ArrowIpc :: {}.{
    Bytes : List(U8)

    KpiMetrics : {
        row_count : U64,
        total_qty : F64,
        avg_val : F64,
        min_val : F64,
        max_val : F64,
        vwap : F64,
        notional : F64,
    }

    ReadyFrame : {
        engine : Str,
        query_ms : F64,
    }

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

    cell_f64 : ApacheArrow.Table, U64 -> F64
    cell_f64 = |table, col_idx|
        Js.to_f64(ApacheArrow.col_get(ApacheArrow.get_child_at(table, col_idx), 0))

    decode_kpi_summary : Bytes, Bytes -> Try(KpiMetrics, [InvalidBatch])
    decode_kpi_summary = |schema, payload|
        if schema.is_empty() or payload.is_empty() {
            Err(InvalidBatch)
        } else {
            decoded = Js.try_call(|{}| {
                table = ApacheArrow.table_from_ipc([schema, payload])
                if ApacheArrow.num_rows(table) == 0 {
                    Err(InvalidBatch)
                } else {
                    rc_val = ApacheArrow.col_get(ApacheArrow.get_child_at(table, 0), 0)
                    Ok({
                        row_count: Js.to_u64(rc_val),
                        total_qty: cell_f64(table, 1),
                        avg_val: cell_f64(table, 2),
                        min_val: cell_f64(table, 3),
                        max_val: cell_f64(table, 4),
                        vwap: cell_f64(table, 5),
                        notional: cell_f64(table, 6),
                    })
                }
            })
            match decoded {
                Ok(inner) => inner
                Err(_) => Err(InvalidBatch)
            }
        }

    parse_ready_frame : Str -> Try(ReadyFrame, [NotReady])
    parse_ready_frame = |raw| match JsJson.parse(raw) {
        Ok(doc) => match JsJson.get_str(doc, "type") {
            Ok("ready") => {
                engine = match JsJson.get_str(doc, "engine") {
                    Ok(e) => if e.is_empty() { "DataFusion" } else { e }
                    Err(_) => "DataFusion"
                }
                query_ms = match JsJson.get_f64(doc, "queryMs") {
                    Ok(ms) => ms
                    Err(_) => 0.0
                }
                Ok({ engine, query_ms })
            }
            _ => Err(NotReady)
        }
        Err(_) => Err(NotReady)
    }

    encode_uri : Str -> Str
    encode_uri = |s| Js.encode_uri(s)

    round_u64 : F64 -> U64
    round_u64 = |v| Js.round_u64(v)
}
