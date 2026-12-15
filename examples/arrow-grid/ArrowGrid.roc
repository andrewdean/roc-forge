# Pure Roc 0.1.0 Web Component & Domain Core: `<arrow-grid>`
# Moves column-def derivation, formatting, infinite-viewport + live CDC overlay pagination math,
# row-selection serialization, and WebSocket/stats state transitions from `static/arrow-grid.js`
# into pure, unit-testable Roc 0.1.0.

import AgGrid
import GridAdapter
import Js

ArrowGrid :: {}.{
    AttrEntry : { name : Str, value : Str }

    ArrowFieldKind : [
        IntKind,
        FloatKind,
        BoolKind,
        DateKind,
        Utf8Kind,
    ]

    ColFormat : [
        UsdFmt,
        IntFmt,
        DecFmt,
        IdFmt,
        DateFmt,
        BoolFmt,
        TextFmt,
    ]

    ColOverride : {
        header : Str,
        format : Str,
        align : Str,
        mono : Bool,
        min_width : U64,
        max_width : U64,
    }

    ColDef : {
        field : Str,
        header_name : Str,
        filter : Str,
        right_aligned : Bool,
        mono_cell : Bool,
        format : ColFormat,
        min_width : U64,
        max_width : U64,
    }

    PagePlan : [
        EmptyPage({ total : U64 }),
        OverlayOnly({ slice_start : U64, slice_end : U64, total : U64 }),
        FetchHistorical({
            overlay_start : U64,
            overlay_end : U64,
            hist_start : U64,
            hist_end : U64,
            total : U64,
        }),
    ]

    GridStatus : [Streaming, Live, Error]

    Sub : [
        Ws({ id : Str, url : Str, binary : Bool }),
    ]

    Cmd : [
        DispatchEvent({ name : Str, detail_json : Str, bubbles : Bool }),
        WsSend({ id : Str, payload : Str }),
        Effect((Msg -> {}) -> {}),
    ]

    VNode :: [
        Element({ tag : Str, attrs : List(AttrEntry), children : List(VNode) }),
        Mount({ id : Str, tag : Str, attrs : List(AttrEntry) }),
        Text(Str),
    ]

    Model : {
        ws_path : Str,
        ticket : Str,
        row_id_col : Str,
        live : Bool,
        clear_seq : Str,
        base_row_count : U64,
        live_delta_total : U64,
        live_ticks : U64,
        row_count : U64,
        query_ms : Try(F64, [None]),
        status : GridStatus,
        error_message : Str,
        received_ready : Bool,
        next_req_id : U64,
        grid_api : Try(AgGrid.GridApi, [Unmounted]),
    }

    Msg : [
        AttrChanged(Str, Str),
        Mounted(Str, Js.Val),
        Unmounted(Str),
        GridApiReady(AgGrid.GridApi),
        WsText(Str, Str),
        WsError(Str),
        WsClosed(Str, U64),
        LiveUpsert(U64),
        LiveRemove(U64),
    ]

    get_attr : List(AttrEntry), Str -> Str
    get_attr = |attrs, key| {
        var $found = ""
        for entry in attrs {
            if entry.name == key {
                $found = entry.value
            }
        }
        $found
    }

    title_case : Str -> Str
    title_case = |name| {
        parts = name.split_on("_")
        titled = parts.map(|word| {
            bytes = word.to_utf8()
            match bytes.get(0) {
                Ok(first) => {
                    upper = if first >= 97 and first <= 122 { first - 32 } else { first }
                    rest = if bytes.len() <= 1 { [] } else { bytes.sublist({ start: 1, len: bytes.len() - 1 }) }
                    Str.from_utf8_lossy([upper].concat(rest))
                }
                Err(_) => ""
            }
        })
        Str.join_with(titled, " ")
    }

    parse_format : Str, ArrowFieldKind -> ColFormat
    parse_format = |override_fmt, kind| match override_fmt {
        "usd" => UsdFmt
        "int" => IntFmt
        "dec" => DecFmt
        "id" => IdFmt
        "date" => DateFmt
        "bool" => BoolFmt
        "text" => TextFmt
        _ => match kind {
            DateKind => DateFmt
            BoolKind => BoolFmt
            FloatKind => DecFmt
            IntKind => IntFmt
            Utf8Kind => TextFmt
        }
    }

    default_override : ColOverride
    default_override = {
        header: "",
        format: "",
        align: "",
        mono: False,
        min_width: 0,
        max_width: 0,
    }

    column_def_for_field : Str, ArrowFieldKind, ColOverride -> ColDef
    column_def_for_field = |field_name, kind, cfg| {
        fmt = parse_format(cfg.format, kind)
        header_name = if cfg.header.is_empty() { title_case(field_name) } else { cfg.header }
        filter = match kind {
            IntKind | FloatKind => "agNumberColumnFilter"
            _ => "agTextColumnFilter"
        }
        right_aligned =
            cfg.align == "right"
                or fmt == UsdFmt
                or fmt == IntFmt
                or fmt == DecFmt
        mono_cell =
            cfg.mono
                or fmt == IdFmt
                or fmt == UsdFmt
                or fmt == IntFmt
                or fmt == DecFmt
                or fmt == DateFmt
        {
            field: field_name,
            header_name,
            filter,
            right_aligned,
            mono_cell,
            format: fmt,
            min_width: if cfg.min_width > 0 { cfg.min_width } else { 120 },
            max_width: cfg.max_width,
        }
    }

    # Exact infinite-viewport pagination planner combining prepended live CDC overlay rows
    # with historical Arrow IPC rows underneath.
    plan_page_request : U64, U64, U64, U64 -> PagePlan
    plan_page_request = |start_row, end_row, live_len, base_row_count| {
        total = base_row_count + live_len
        if total == 0 or start_row >= total {
            EmptyPage({ total: total })
        } else {
            overlay_start = if start_row < live_len { start_row } else { live_len }
            overlay_end = if end_row < live_len { end_row } else { live_len }
            hist_start = if start_row > live_len { start_row - live_len } else { 0.U64 }
            hist_end = if end_row > live_len { end_row - live_len } else { 0.U64 }
            if hist_end <= hist_start or hist_start >= base_row_count {
                OverlayOnly({ slice_start: overlay_start, slice_end: overlay_end, total })
            } else {
                FetchHistorical({
                    overlay_start,
                    overlay_end,
                    hist_start,
                    hist_end,
                    total,
                })
            }
        }
    }

    sanitize_field_key : Str -> Str
    sanitize_field_key = |raw|
        raw.replace_each("\r", " ").replace_each("\n", " ").replace_each("=", " ").trim()

    sanitize_field_val : Str -> Str
    sanitize_field_val = |raw| {
        cleaned = raw.replace_each("\r", " ").replace_each("\n", " ").trim()
        bytes = cleaned.to_utf8()
        if bytes.len() <= 120 {
            cleaned
        } else {
            Str.from_utf8_lossy(bytes.sublist({ start: 0, len: 120 }))
        }
    }

    format_selected_row : List({ key : Str, val : Str }) -> Str
    format_selected_row = |entries| {
        var $lines = []
        for entry in entries {
            if !entry.key.is_empty() and !entry.key.starts_with("__") and $lines.len() < 12 {
                k = sanitize_field_key(entry.key)
                v = if entry.val.is_empty() { "—" } else { sanitize_field_val(entry.val) }
                $lines = $lines.append("${k}=${v}")
            }
        }
        Str.join_with($lines, "\n")
    }

    status_to_str : GridStatus -> Str
    status_to_str = |s| match s {
        Streaming => "streaming"
        Live => "live"
        Error => "error"
    }

    stats_event : Model -> Cmd
    stats_event = |m| {
        ms_json = match m.query_ms {
            Ok(ms) => GridAdapter.round_u64(ms).to_str()
            Err(_) => "null"
        }
        live_json = if m.live { "true" } else { "false" }
        detail = "{\"rowCount\":${m.row_count.to_str()},\"queryMs\":${ms_json},\"status\":\"${status_to_str(m.status)}\",\"live\":${live_json},\"liveTicks\":${m.live_ticks.to_str()},\"errorMessage\":\"${m.error_message}\"}"
        DispatchEvent({ name: "grid-stats", detail_json: detail, bubbles: True })
    }

    ws_url_for : Model -> Str
    ws_url_for = |m| {
        live_param = if m.live { "&live=true" } else { "" }
        "${m.ws_path}?ticket=${GridAdapter.encode_uri(m.ticket)}&mode=paged${live_param}"
    }

    init : List(AttrEntry) -> (Model, List(Cmd))
    init = |attrs| {
        ws_raw = get_attr(attrs, "ws-url")
        row_id_raw = get_attr(attrs, "row-id")
        model = {
            ws_path: if ws_raw.is_empty() { "/ws/flight" } else { ws_raw },
            ticket: get_attr(attrs, "ticket"),
            row_id_col: if row_id_raw.is_empty() { "id" } else { row_id_raw },
            live: get_attr(attrs, "live") == "true",
            clear_seq: get_attr(attrs, "clear-seq"),
            base_row_count: 0,
            live_delta_total: 0,
            live_ticks: 0,
            row_count: 0,
            query_ms: Err(None),
            status: Streaming,
            error_message: "",
            received_ready: False,
            next_req_id: 0,
            grid_api: Err(Unmounted),
        }
        (model, [])
    }

    reset_connection : Model -> Model
    reset_connection = |m| {
        ..m,
        base_row_count: 0,
        live_delta_total: 0,
        live_ticks: 0,
        row_count: 0,
        query_ms: Err(None),
        status: Streaming,
        error_message: "",
        received_ready: False,
    }

    update : Model, Msg -> (Model, List(Cmd))
    update = |model, msg| match msg {
        AttrChanged(name, val) => match name {
            "ticket" =>
                if val.is_empty() {
                    next = { ..reset_connection(model), ticket: "", status: Live }
                    (next, [stats_event(next)])
                } else {
                    next = reset_connection({ ..model, ticket: val })
                    (next, [stats_event(next)])
                }
            "live" => {
                next = reset_connection({ ..model, live: val == "true" })
                (next, [stats_event(next)])
            }
            "clear-seq" => ({ ..model, clear_seq: val }, [])
            "row-id" => ({ ..model, row_id_col: if val.is_empty() { "id" } else { val } }, [])
            _ => (model, [])
        }

        Mounted("ag-grid", host_el) => (
            model,
            [
                Effect(|dispatch| {
                    api = GridAdapter.mount_grid(host_el)
                    _ = dispatch(GridApiReady(api))
                    {}
                }),
            ],
        )

        Mounted(_, _) => (model, [])

        GridApiReady(api) => ({ ..model, grid_api: Ok(api) }, [])

        Unmounted("ag-grid") => match model.grid_api {
            Ok(api) => (
                { ..model, grid_api: Err(Unmounted) },
                [Effect(|_| GridAdapter.destroy_grid(api))],
            )
            Err(_) => (model, [])
        }

        Unmounted(_) => (model, [])

        WsText(_, text) => match GridAdapter.parse_control_frame(text) {
            Ready({ total_rows, query_ms }) => {
                next = {
                    ..model,
                    received_ready: True,
                    base_row_count: total_rows,
                    row_count: total_rows + model.live_delta_total,
                    query_ms: Ok(query_ms),
                    status: Live,
                    error_message: "",
                }
                (next, [stats_event(next)])
            }
            ErrorMsg(err_txt) => {
                next = {
                    ..model,
                    received_ready: True,
                    base_row_count: 0,
                    row_count: 0,
                    status: Error,
                    error_message: err_txt,
                }
                (next, [stats_event(next)])
            }
            Ignored => (model, [])
        }

        LiveUpsert(added) => {
            next_delta = model.live_delta_total + added
            next = {
                ..model,
                live_delta_total: next_delta,
                live_ticks: model.live_ticks + added,
                row_count: model.base_row_count + next_delta,
                status: Live,
            }
            (next, [stats_event(next)])
        }

        LiveRemove(removed) => {
            next_delta = if model.live_delta_total > removed { model.live_delta_total - removed } else { 0.U64 }
            next = {
                ..model,
                live_delta_total: next_delta,
                row_count: model.base_row_count + next_delta,
                status: Live,
            }
            (next, [stats_event(next)])
        }

        WsError(_) => {
            next = { ..model, status: Error }
            (next, [stats_event(next)])
        }

        WsClosed(_, _) =>
            if !model.received_ready and !model.ticket.is_empty() {
                (model, [DispatchEvent({ name: "ticket-expired", detail_json: "", bubbles: True })])
            } else {
                (model, [])
            }
    }

    subscriptions : Model -> List(Sub)
    subscriptions = |model|
        if model.ticket.is_empty() {
            []
        } else {
            [Ws({ id: "grid", url: ws_url_for(model), binary: True })]
        }

    view : Model -> VNode
    view = |model|
        Element({
            tag: "div",
            attrs: [{ name: "data-grid-status", value: status_to_str(model.status) }],
            children: [
                Mount({
                    id: "ag-grid",
                    tag: "div",
                    attrs: [{ name: "class", value: "ag-theme-quartz grid-host" }],
                }),
            ],
        })
}

expect ArrowGrid.title_case("trade_id") == "Trade Id"
expect ArrowGrid.title_case("external_account_number") == "External Account Number"

expect {
    def = ArrowGrid.column_def_for_field(
        "price",
        FloatKind,
        { ..ArrowGrid.default_override, format: "usd", max_width: 135 },
    )
    def.header_name == "Price"
        and def.filter == "agNumberColumnFilter"
        and def.right_aligned
        and def.mono_cell
        and def.max_width == 135
}

expect {
    # Viewport 0..500 with 15 live CDC overlay rows + 10,000 historical rows
    ArrowGrid.plan_page_request(0, 500, 15, 10000)
        == FetchHistorical({ overlay_start: 0, overlay_end: 15, hist_start: 0, hist_end: 485, total: 10015 })
}

expect {
    # Viewport 0..10 entirely satisfied by 25 live CDC overlay rows (0 historical WS fetch!)
    ArrowGrid.plan_page_request(0, 10, 25, 10000)
        == OverlayOnly({ slice_start: 0, slice_end: 10, total: 10025 })
}

expect {
    ArrowGrid.format_selected_row([
        { key: "trade_id", val: "42" },
        { key: "__internal", val: "skip" },
        { key: "note=bad", val: "line1\nline2" },
    ]) == "trade_id=42\nnote bad=line1 line2"
}

expect {
    (m0, _) = ArrowGrid.init([{ name: "ticket", value: "tkt_10m" }, { name: "live", value: "true" }])
    (m1, cmds1) = ArrowGrid.update(m0, WsText("grid", "{\"type\":\"ready\",\"totalRows\":10000000,\"queryMs\":2}"))
    (m2, _) = ArrowGrid.update(m1, LiveUpsert(3))
    (m3, _) = ArrowGrid.update(m2, LiveRemove(1))
    cmds1.len() == 1 and m1.row_count == 10000000 and m2.row_count == 10000003 and m3.row_count == 10000002 and m3.live_ticks == 3
}

expect {
    (m0, _) = ArrowGrid.init([{ name: "ticket", value: "tkt_mount" }])
    (m1, mount_cmds) = ArrowGrid.update(m0, Mounted("ag-grid", Handle("div")))
    (m2, _) = ArrowGrid.update(m1, GridApiReady(MockGridApi))
    (m3, unmount_cmds) = ArrowGrid.update(m2, Unmounted("ag-grid"))
    rows = GridAdapter.materialize_rows([1.U8], [2.U8])
    mount_cmds.len() == 1 and unmount_cmds.len() == 1 and m3.grid_api == Err(Unmounted) and rows.len() == 1
}
