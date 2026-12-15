# Pure Roc 0.1.0 Web Component: `<arrow-kpi>`
# Drop-in replacement for `static/arrow-kpi.js` with full binary Arrow IPC (`OP_SCHEMA` / `OP_ADD`)
# and JSON `ready` control frame decoding, declarative WebSocket subscription diffing, Cedar CLS/export
# badges, and `ticket-expired` recovery.

import ArrowIpc
import Html
import WebComponent

ArrowKpi :: {}.{
    Status : [Loading, Live, Error]

    Model : {
        ws_path : Str,
        ticket : Str,
        price_col : Str,
        value_col : Str,
        value_label : Str,
        price_label : Str,
        can_export : Bool,
        cls_hidden : Str,
        engine : Str,
        query_ms : Try(F64, [None]),
        got_ready : Bool,
        status : Status,
        schema_bytes : ArrowIpc.Bytes,
        staged_metrics : Try(ArrowIpc.KpiMetrics, [NoMetrics]),
        metrics : Try(ArrowIpc.KpiMetrics, [NoMetrics]),
    }

    Msg : [
        AttrChanged(Str, Str),
        WsText(Str, Str),
        WsBinary(Str, ArrowIpc.Bytes),
        WsError(Str),
        WsClosed(Str, U64),
    ]

    Card : { label : Str, value : Str }

    op_schema : U8
    op_schema = 0

    op_add : U8
    op_add = 1

    format_commas : U64 -> Str
    format_commas = |n| {
        raw = n.to_str()
        bytes = raw.to_utf8()
        len = bytes.len()
        if len <= 3 {
            raw
        } else {
            var $out = []
            var $i = 0.U64
            for b in bytes {
                rem = len - $i
                if $i > 0 and rem % 3 == 0 {
                    $out = $out.append(44.U8)
                }
                $out = $out.append(b)
                $i = $i + 1
            }
            match Str.from_utf8($out) {
                Ok(s) => s
                Err(_) => raw
            }
        }
    }

    format_cents_usd : U64 -> Str
    format_cents_usd = |cents| {
        dollars = cents // 100
        rem = cents % 100
        rem_str = if rem < 10 { "0${rem.to_str()}" } else { rem.to_str() }
        "\$${format_commas(dollars)}.${rem_str}"
    }

    round_u64 : F64 -> U64
    round_u64 = |v| ArrowIpc.round_u64(v)

    format_f64_usd : F64 -> Str
    format_f64_usd = |v| {
        if v < 0.0 {
            "—"
        } else if v >= 1000000.0 {
            scaled = round_u64(v / 10000.0)
            whole = scaled // 100
            frac = scaled % 100
            frac_str = if frac < 10 { "0${frac.to_str()}" } else { frac.to_str() }
            "\$${format_commas(whole)}.${frac_str}M"
        } else {
            cents = round_u64(v * 100.0)
            format_cents_usd(cents)
        }
    }

    format_f64_compact : F64 -> Str
    format_f64_compact = |v| {
        if v >= 1000000.0 {
            scaled = round_u64(v / 10000.0)
            whole = scaled // 100
            frac = scaled % 100
            frac_str = if frac < 10 { "0${frac.to_str()}" } else { frac.to_str() }
            "${format_commas(whole)}.${frac_str}M"
        } else if v >= 10000.0 {
            scaled = round_u64(v / 10.0)
            whole = scaled // 100
            frac = scaled % 100
            frac_str = if frac < 10 { "0${frac.to_str()}" } else { frac.to_str() }
            "${format_commas(whole)}.${frac_str}K"
        } else {
            format_commas(round_u64(v))
        }
    }

    ws_url_for : Model -> Str
    ws_url_for = |m| {
        base = "${m.ws_path}?ticket=${ArrowIpc.encode_uri(m.ticket)}&mode=summary"
        with_price =
            if m.price_col.is_empty() {
                base
            } else {
                "${base}&price_col=${ArrowIpc.encode_uri(m.price_col)}"
            }
        if m.value_col.is_empty() {
            with_price
        } else {
            "${with_price}&value_col=${ArrowIpc.encode_uri(m.value_col)}"
        }
    }

    init : List(WebComponent.AttrEntry) -> (Model, List(WebComponent.Cmd))
    init = |attrs| {
        ws_raw = WebComponent.get_attr(attrs, "ws-url")
        val_lbl = WebComponent.get_attr(attrs, "value-label")
        price_lbl = WebComponent.get_attr(attrs, "price-label")
        can_exp_raw = WebComponent.get_attr(attrs, "can-export")
        model = {
            ws_path: if ws_raw.is_empty() { "/ws/flight" } else { ws_raw },
            ticket: WebComponent.get_attr(attrs, "ticket"),
            price_col: WebComponent.get_attr(attrs, "price-col"),
            value_col: WebComponent.get_attr(attrs, "value-col"),
            value_label: if val_lbl.is_empty() { "Total" } else { val_lbl },
            price_label: if price_lbl.is_empty() { "Price" } else { price_lbl },
            can_export: can_exp_raw != "false",
            cls_hidden: WebComponent.get_attr(attrs, "cls-hidden").trim(),
            engine: "DataFusion",
            query_ms: Err(None),
            got_ready: False,
            status: Loading,
            schema_bytes: ArrowIpc.empty_bytes({}),
            staged_metrics: Err(NoMetrics),
            metrics: Err(NoMetrics),
        }
        (model, [])
    }

    reset_stream : Model -> Model
    reset_stream = |model| {
        ..model,
        status: Loading,
        got_ready: False,
        schema_bytes: ArrowIpc.empty_bytes({}),
        staged_metrics: Err(NoMetrics),
    }

    update : Model, Msg -> (Model, List(WebComponent.Cmd))
    update = |model, msg| match msg {
        AttrChanged(name, val) => match name {
            "ticket" => (reset_stream({ ..model, ticket: val }), [])
            "price-col" => (reset_stream({ ..model, price_col: val }), [])
            "value-col" => (reset_stream({ ..model, value_col: val }), [])
            "value-label" => (
                { ..model, value_label: if val.is_empty() { "Total" } else { val } },
                [],
            )
            "price-label" => (
                { ..model, price_label: if val.is_empty() { "Price" } else { val } },
                [],
            )
            "can-export" => ({ ..model, can_export: val != "false" }, [])
            "cls-hidden" => ({ ..model, cls_hidden: val.trim() }, [])
            _ => (model, [])
        }

        WsBinary(_, bytes) => match ArrowIpc.frame_op(bytes) {
            Ok(op) =>
                if op == op_schema {
                    ({ ..model, schema_bytes: ArrowIpc.frame_payload(bytes) }, [])
                } else if op == op_add and ArrowIpc.has_bytes(model.schema_bytes) {
                    payload = ArrowIpc.frame_payload(bytes)
                    match ArrowIpc.decode_kpi_summary(model.schema_bytes, payload) {
                        Ok(next_m) => ({ ..model, staged_metrics: Ok(next_m) }, [])
                        Err(_) => (model, [])
                    }
                } else {
                    (model, [])
                }
            Err(_) => (model, [])
        }

        WsText(_, text) => match ArrowIpc.parse_ready_frame(text) {
            Ok({ engine, query_ms }) => (
                {
                    ..model,
                    engine,
                    query_ms: Ok(query_ms),
                    metrics: model.staged_metrics,
                    got_ready: True,
                    status: Live,
                },
                [],
            )
            Err(_) => (model, [])
        }

        WsError(_) => ({ ..model, status: Error }, [])

        WsClosed(_, _) =>
            if !model.got_ready and !model.ticket.is_empty() {
                (model, [WebComponent.dispatch_event("ticket-expired", "", True)])
            } else {
                (model, [])
            }
    }

    subscriptions : Model -> List(WebComponent.Sub)
    subscriptions = |model|
        if model.ticket.is_empty() {
            []
        } else {
            [WebComponent.ws_sub("kpi", ws_url_for(model))]
        }

    kpi_cards : Model -> List(Card)
    kpi_cards = |model| {
        matched_val = match model.metrics {
            Ok(m) => format_commas(m.row_count)
            Err(_) => "…"
        }
        var $cards = [{ label: "Matched Rows", value: matched_val }]

        if !model.value_col.is_empty() {
            qty_val = match model.metrics {
                Ok(m) => format_f64_compact(m.total_qty)
                Err(_) => "…"
            }
            $cards = $cards.append({ label: model.value_label, value: qty_val })
        }

        if !model.price_col.is_empty() and !model.value_col.is_empty() {
            vwap_val = match model.metrics {
                Ok(m) => if m.vwap > 0.0 { format_f64_usd(m.vwap) } else { "—" }
                Err(_) => "—"
            }
            notional_val = match model.metrics {
                Ok(m) => if m.notional > 0.0 { format_f64_usd(m.notional) } else { "—" }
                Err(_) => "—"
            }
            range_val = match model.metrics {
                Ok(m) =>
                    if m.row_count > 0 {
                        "${format_f64_usd(m.min_val)} – ${format_f64_usd(m.max_val)}"
                    } else {
                        "—"
                    }
                Err(_) => "—"
            }
            $cards = $cards
                .append({ label: "VWAP", value: vwap_val })
                .append({ label: "Total Notional", value: notional_val })
                .append({ label: "${model.price_label} Range", value: range_val })
        } else if !model.value_col.is_empty() {
            avg_val = match model.metrics {
                Ok(m) => format_f64_compact(m.avg_val)
                Err(_) => "…"
            }
            range_val = match model.metrics {
                Ok(m) =>
                    if m.row_count > 0 {
                        "${format_f64_compact(m.min_val)} – ${format_f64_compact(m.max_val)}"
                    } else {
                        "—"
                    }
                Err(_) => "—"
            }
            $cards = $cards
                .append({ label: "Avg ${model.value_label}", value: avg_val })
                .append({ label: "Range", value: range_val })
        }

        $cards
    }

    render_card : Card -> Html
    render_card = |c|
        Html.div(
            [Html.class("kpi-card")],
            [
                Html.span([Html.class("kpi-label")], [Html.text(c.label)]),
                Html.strong([Html.class("kpi-value")], [Html.text(c.value)]),
            ],
        )

    view : Model -> Html
    view = |model| {
        cards_dom = kpi_cards(model).map(render_card)
        timing = match model.query_ms {
            Ok(ms) =>
                if ms < 1.0 {
                    "<1 ms"
                } else {
                    "${round_u64(ms).to_str()} ms"
                }
            Err(_) => match model.status {
                Loading => "Computing…"
                _ => ""
            }
        }
        badge_text = if timing.is_empty() { model.engine } else { "${model.engine} · ${timing}" }

        var $meta = [Html.span([Html.class("kpi-engine-badge")], [Html.text(badge_text)])]

        if !model.cls_hidden.is_empty() {
            $meta = $meta.append(
                Html.span(
                    [
                        Html.class("cls-badge"),
                        Html.title("Hidden by AWS Cedar Column-Level Security (Action::ViewColumn)"),
                    ],
                    [Html.text("CLS: ${model.cls_hidden} hidden")],
                ),
            )
        }

        encoded_tkt = ArrowIpc.encode_uri(model.ticket)
        if !model.ticket.is_empty() and model.can_export {
            $meta = $meta
                .append(Html.a([Html.class("export-link"), Html.href("/export?ticket=${encoded_tkt}&format=csv"), Html.download], [Html.text("Export CSV")]))
                .append(Html.a([Html.class("export-link"), Html.href("/export?ticket=${encoded_tkt}&format=parquet"), Html.download], [Html.text("Export Parquet")]))
                .append(Html.a([Html.class("export-link"), Html.href("/export?ticket=${encoded_tkt}&format=arrow"), Html.download], [Html.text("Export Arrow")]))
        } else if !model.ticket.is_empty() and !model.can_export {
            $meta = $meta.append(
                Html.span(
                    [
                        Html.class("export-denied-badge"),
                        Html.title("Denied by AWS Cedar policy (Action::Export)"),
                    ],
                    [Html.text("Export Denied (Cedar)")],
                ),
            )
        }

        Html.div(
            [Html.class("kpi-strip")],
            [
                Html.div([Html.class("kpi-cards")], cards_dom),
                Html.div([Html.class("kpi-actions")], $meta),
            ],
        )
    }
}

expect ArrowKpi.format_commas(42) == "42"
expect ArrowKpi.format_commas(10000000) == "10,000,000"
expect ArrowKpi.format_f64_usd(182.45) == "\$182.45"
expect ArrowKpi.format_f64_usd(2500000.0) == "\$2.50M"
expect ArrowKpi.format_f64_compact(12500.0) == "12.50K"

expect {
    (m0, _) = ArrowKpi.init([
        { name: "ticket", value: "tkt_123" },
        { name: "price-col", value: "price" },
        { name: "value-col", value: "quantity" },
        { name: "value-label", value: "Share Volume" },
    ])
    # Binary OP_SCHEMA (0x00) -> OP_ADD (0x01) -> Text ready control frame
    (m1, _) = ArrowKpi.update(m0, WsBinary("kpi", [0.U8, 1.U8, 2.U8]))
    (m2, _) = ArrowKpi.update(m1, WsBinary("kpi", [1.U8, 42.U8, 195.U8]))
    (m3, _) = ArrowKpi.update(m2, WsText("kpi", "{\"type\":\"ready\",\"queryMs\":4}"))
    cards = ArrowKpi.kpi_cards(m3)
    match (cards.get(0), cards.get(2), cards.get(3), cards.get(4)) {
        (Ok(c0), Ok(c2), Ok(c3), Ok(c4)) =>
            c0.value == "42"
                and c2.label == "VWAP"
                and c2.value == "\$195.00"
                and c3.value == "\$2.50M"
                and c4.label == "Price Range"
        _ => False
    }
}

expect {
    (m0, _) = ArrowKpi.init([{ name: "ticket", value: "tkt_expired" }])
    (_, cmds) = ArrowKpi.update(m0, WsClosed("kpi", 1006))
    cmds.len() == 1
}
