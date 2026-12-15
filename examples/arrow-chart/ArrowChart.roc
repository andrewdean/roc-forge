# Pure Roc 0.1.0 Web Component: `<arrow-chart>` (zero React!)
# Replaces `static/arrow-chart.js` (650 LOC React 19) with pure Roc TEA:
# - Local `chart_mode` (Bars / Columns / Scatter SVG), `sort_mode`, `metric`, & `hovered_group`
#   survive Datastar SSE attribute morphs automatically.
# - Keyed DOM & SVG reconciliation preserves CSS width/height transitions and keyboard focus.

import ChartIpc
import Ui

ArrowChart :: {}.{
    ChartMode : [HBar, VBar, Scatter]
    SortMode : [ValDesc, ValAsc, LabelAsc]
    Metric : [Count, Total]
    Status : [Loading, Live, Error]

    Model : {
        ws_path : Str,
        ticket : Str,
        group_by : Str,
        value_col : Str,
        chart_title : Str,
        value_label : Str,
        active_value : Str,
        filter_key : Str,
        live : Bool,
        chart_mode : ChartMode,
        sort_mode : SortMode,
        metric : Metric,
        hovered_group : Str,
        status : Status,
        got_ready : Bool,
        total_rows : U64,
        query_ms : Try(F64, [None]),
        live_ticks : U64,
        schema_bytes : ChartIpc.Bytes,
        staged_bars : List(ChartIpc.Bar),
        bars : List(ChartIpc.Bar),
    }

    Msg : [
        AttrChanged(Str, Str),
        WsText(Str, Str),
        WsBinary(Str, ChartIpc.Bytes),
        WsError(Str),
        WsClosed(Str, U64),
        SetChartMode(ChartMode),
        CycleSort,
        SetMetric(Metric),
        SetHovered(Str),
        SelectBar(Str, Bool),
        NoOp,
    ]

    op_schema : U8
    op_schema = 0

    op_add : U8
    op_add = 1

    op_upsert : U8
    op_upsert = 2

    bar_color : U64 -> Str
    bar_color = |idx| match idx % 7 {
        0 => "#0969da"
        1 => "#1a7f37"
        2 => "#8250df"
        3 => "#bf8700"
        4 => "#cf222e"
        5 => "#0e8a9c"
        _ => "#6e7781"
    }

    effective_metric : Model -> Metric
    effective_metric = |m|
        if m.value_col.is_empty() {
            Count
        } else {
            m.metric
        }

    bar_val : ChartIpc.Bar, Metric -> F64
    bar_val = |b, metric| match metric {
        Total => b.total
        Count => b.count
    }

    str_lt : Str, Str -> Bool
    str_lt = |a, b| {
        ba = a.to_utf8()
        bb = b.to_utf8()
        min_len = if ba.len() < bb.len() { ba.len() } else { bb.len() }
        var $i = 0.U64
        while $i < min_len {
            match (ba.get($i), bb.get($i)) {
                (Ok(ca), Ok(cb)) =>
                    if ca != cb {
                        return ca < cb
                    }
                _ => {}
            }
            $i = $i + 1
        }
        ba.len() < bb.len()
    }

    ascii_lower : Str -> Str
    ascii_lower = |s| {
        var $out = []
        for b in s.to_utf8() {
            if b >= 65 and b <= 90 {
                $out = $out.append(b + 32)
            } else {
                $out = $out.append(b)
            }
        }
        Str.from_utf8_lossy($out)
    }

    should_come_before : ChartIpc.Bar, ChartIpc.Bar, SortMode, Metric -> Bool
    should_come_before = |a, b, sort_mode, metric| match sort_mode {
        ValAsc => {
            va = bar_val(a, metric)
            vb = bar_val(b, metric)
            if va != vb { va < vb } else { str_lt(a.group, b.group) }
        }
        LabelAsc => str_lt(a.group, b.group)
        ValDesc => {
            va = bar_val(a, metric)
            vb = bar_val(b, metric)
            if va != vb { va > vb } else { str_lt(a.group, b.group) }
        }
    }

    sort_bars : List(ChartIpc.Bar), SortMode, Metric -> List(ChartIpc.Bar)
    sort_bars = |bars, sort_mode, metric| {
        # Insertion sort — fast and stable for chart group lists (typically 2..50 groups).
        var $sorted = []
        for item in bars {
            var $next = []
            var $inserted = False
            for existing in $sorted {
                if !$inserted and should_come_before(item, existing, sort_mode, metric) {
                    $next = $next.append(item)
                    $inserted = True
                }
                $next = $next.append(existing)
            }
            if !$inserted {
                $next = $next.append(item)
            }
            $sorted = $next
        }
        $sorted
    }

    next_sort : SortMode -> SortMode
    next_sort = |s| match s {
        ValDesc => ValAsc
        ValAsc => LabelAsc
        LabelAsc => ValDesc
    }

    sort_label : SortMode -> Str
    sort_label = |s| match s {
        ValDesc => "Sort: Value ↓"
        ValAsc => "Sort: Value ↑"
        LabelAsc => "Sort: A–Z"
    }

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

    format_metric : F64, Bool -> Str
    format_metric = |v, use_compact|
        if use_compact and v >= 1000000.0 {
            scaled = ChartIpc.round_u64(v / 10000.0)
            whole = scaled // 100
            frac = scaled % 100
            frac_str = if frac < 10 { "0${frac.to_str()}" } else { frac.to_str() }
            "${format_commas(whole)}.${frac_str}M"
        } else if use_compact and v >= 10000.0 {
            scaled = ChartIpc.round_u64(v / 10.0)
            whole = scaled // 100
            frac = scaled % 100
            frac_str = if frac < 10 { "0${frac.to_str()}" } else { frac.to_str() }
            "${format_commas(whole)}.${frac_str}K"
        } else {
            format_commas(ChartIpc.round_u64(v))
        }

    ws_url_for : Model -> Str
    ws_url_for = |m| {
        base = "${m.ws_path}?ticket=${ChartIpc.encode_uri(m.ticket)}&mode=aggregate&group_by=${ChartIpc.encode_uri(m.group_by)}"
        with_val = if m.value_col.is_empty() { base } else { "${base}&value_col=${ChartIpc.encode_uri(m.value_col)}" }
        if m.live { "${with_val}&live=true" } else { with_val }
    }

    init : List(Ui.AttrEntry) -> (Model, List(Ui.Cmd))
    init = |attrs| {
        ws_raw = Ui.get_attr(attrs, "ws-url")
        title_raw = Ui.get_attr(attrs, "chart-title")
        val_lbl = Ui.get_attr(attrs, "value-label")
        model = {
            ws_path: if ws_raw.is_empty() { "/ws/flight" } else { ws_raw },
            ticket: Ui.get_attr(attrs, "ticket"),
            group_by: Ui.get_attr(attrs, "group-by"),
            value_col: Ui.get_attr(attrs, "value-col"),
            chart_title: if title_raw.is_empty() { "Distribution" } else { title_raw },
            value_label: if val_lbl.is_empty() { "Total" } else { val_lbl },
            active_value: Ui.get_attr(attrs, "active-value"),
            filter_key: Ui.get_attr(attrs, "filter-key"),
            live: Ui.get_attr(attrs, "live") == "true",
            chart_mode: HBar,
            sort_mode: ValDesc,
            metric: Count,
            hovered_group: "",
            status: Loading,
            got_ready: False,
            total_rows: 0,
            query_ms: Err(None),
            live_ticks: 0,
            schema_bytes: ChartIpc.empty_bytes({}),
            staged_bars: [],
            bars: [],
        }
        (model, [])
    }

    reset_stream : Model -> Model
    reset_stream = |model| {
        ..model,
        status: Loading,
        got_ready: False,
        live_ticks: 0,
        schema_bytes: ChartIpc.empty_bytes({}),
        staged_bars: [],
    }

    update : Model, Msg -> (Model, List(Ui.Cmd))
    update = |model, msg| match msg {
        AttrChanged(name, val) => match name {
            "ticket" => (reset_stream({ ..model, ticket: val }), [])
            "group-by" => (reset_stream({ ..model, group_by: val }), [])
            "value-col" => (reset_stream({ ..model, value_col: val }), [])
            "live" => (reset_stream({ ..model, live: val == "true" }), [])
            "chart-title" => ({ ..model, chart_title: if val.is_empty() { "Distribution" } else { val } }, [])
            "value-label" => ({ ..model, value_label: if val.is_empty() { "Total" } else { val } }, [])
            "active-value" => ({ ..model, active_value: val }, [])
            "filter-key" => ({ ..model, filter_key: val }, [])
            _ => (model, [])
        }

        SetChartMode(mode) => ({ ..model, chart_mode: mode }, [])
        CycleSort => ({ ..model, sort_mode: next_sort(model.sort_mode) }, [])
        SetMetric(m) => ({ ..model, metric: m }, [])
        SetHovered(group) => ({ ..model, hovered_group: group }, [])
        NoOp => (model, [])

        SelectBar(group_name, was_selected) =>
            if model.filter_key.is_empty() {
                (model, [])
            } else {
                next_val = if was_selected { "all" } else { group_name }
                detail = "{\"filterKey\":\"${model.filter_key}\",\"filterVal\":\"${next_val}\"}"
                (
                    model,
                    [Ui.dispatch_event("chart-slice-selected", detail, True)],
                )
            }

        WsBinary(_, bytes) => match ChartIpc.frame_op(bytes) {
            Ok(op) =>
                if op == op_schema {
                    ({ ..model, schema_bytes: ChartIpc.frame_payload(bytes), staged_bars: [] }, [])
                } else if (op == op_add or op == op_upsert) and ChartIpc.has_bytes(model.schema_bytes) {
                    payload = ChartIpc.frame_payload(bytes)
                    match ChartIpc.decode_bars(model.schema_bytes, payload) {
                        Ok(parsed) => ({ ..model, staged_bars: parsed }, [])
                        Err(_) => (model, [])
                    }
                } else {
                    (model, [])
                }
            Err(_) => (model, [])
        }

        WsText(_, text) => match ChartIpc.parse_control_frame(text) {
            Ready({ total_rows, query_ms }) => (
                {
                    ..model,
                    bars: model.staged_bars,
                    total_rows,
                    query_ms: Ok(query_ms),
                    got_ready: True,
                    status: Live,
                },
                [],
            )
            Tick({ total_rows, live_ticks }) => (
                {
                    ..model,
                    bars: model.staged_bars,
                    total_rows,
                    live_ticks,
                    status: Live,
                },
                [],
            )
            Ignored => (model, [])
        }

        WsError(_) => ({ ..model, status: Error }, [])

        WsClosed(_, _) =>
            if !model.got_ready and !model.ticket.is_empty() {
                (model, [Ui.dispatch_event("ticket-expired", "", True)])
            } else {
                (model, [])
            }
    }

    subscriptions : Model -> List(Ui.Sub)
    subscriptions = |model|
        if model.ticket.is_empty() or model.group_by.is_empty() {
            []
        } else {
            [Ui.ws_sub("chart", ws_url_for(model))]
        }

    is_selected_group : Str, Str -> Bool
    is_selected_group = |active, group|
        !active.is_empty() and ascii_lower(active) == ascii_lower(group)

    render_scatter : Model, List(ChartIpc.Bar), Metric, F64 -> Ui(Msg)
    render_scatter = |model, bars, metric, metric_sum| {
        w = 640.0
        h = 205.0
        pad_left = 56.0
        pad_right = 24.0
        pad_top = 18.0
        pad_bottom = 34.0
        plot_w = w - pad_left - pad_right
        plot_h = h - pad_top - pad_bottom
        has_val = !model.value_col.is_empty()

        var $max_x = 1.0
        var $max_y = 1.0
        var $idx = 0.U64
        for b in bars {
            xv = if has_val { b.count } else { ($idx + 1).to_f64() }
            yv = if has_val { b.total } else { b.count }
            if xv > $max_x { $max_x = xv }
            if yv > $max_y { $max_y = yv }
            $idx = $idx + 1
        }

        x_label = if has_val { "Row Count" } else { "Rank" }
        y_label = if has_val { model.value_label } else { "Row Count" }

        var $svg_nodes = [
            Ui.el("title", "", [], [], [], [Ui.text("${model.chart_title}: ${x_label} vs. ${y_label}")]),
        ]

        # Gridlines at 0%, 50%, 100%
        for t in [0.0, 0.5, 1.0] {
            ty = pad_top + plot_h - t * plot_h
            tx = pad_left + t * plot_w
            $svg_nodes = $svg_nodes
                .append(Ui.svg_line([
                    Ui.attr("x1", pad_left.to_str()),
                    Ui.attr("y1", ty.to_str()),
                    Ui.attr("x2", (w - pad_right).to_str()),
                    Ui.attr("y2", ty.to_str()),
                    Ui.class("chart-grid-line"),
                ]))
                .append(Ui.svg_text(
                    [Ui.attr("x", (pad_left - 8.0).to_str()), Ui.attr("y", (ty + 4.0).to_str()), Ui.attr("text-anchor", "end"), Ui.class("chart-axis-text")],
                    format_metric(t * $max_y, True),
                ))
                .append(Ui.svg_line([
                    Ui.attr("x1", tx.to_str()),
                    Ui.attr("y1", pad_top.to_str()),
                    Ui.attr("x2", tx.to_str()),
                    Ui.attr("y2", (pad_top + plot_h).to_str()),
                    Ui.class("chart-grid-line"),
                ]))
                .append(Ui.svg_text(
                    [Ui.attr("x", tx.to_str()), Ui.attr("y", (h - 14.0).to_str()), Ui.attr("text-anchor", "middle"), Ui.class("chart-axis-text")],
                    format_metric(t * $max_x, True),
                ))
        }

        # Interactive keyed scatter points
        var $pt_idx = 0.U64
        var $caption = "${bars.len().to_str()} groups plotted"
        for bar in bars {
            xv = if has_val { bar.count } else { ($pt_idx + 1).to_f64() }
            yv = if has_val { bar.total } else { bar.count }
            cx = pad_left + (xv / $max_x) * plot_w
            cy = pad_top + plot_h - (yv / $max_y) * plot_h
            mv = bar_val(bar, metric)
            share = if metric_sum > 0.0 { mv / metric_sum } else { 0.0 }
            raw_r = 5.0 + share.sqrt() * 14.0
            r = raw_r.max(5.0).min(18.0)
            selected = is_selected_group(model.active_value, bar.group)
            is_hot = model.hovered_group == bar.group or selected
            color = bar_color($pt_idx)
            pct = ChartIpc.format_pct_1(share)

            if is_hot or $pt_idx == 0 {
                $caption = "${bar.group} · Count: ${format_metric(bar.count, False)} · Share: ${pct}%"
            }

            point_node = Ui.svg_g(
                bar.group,
                [
                    Ui.class(if is_hot { "chart-scatter-point active" } else { "chart-scatter-point" }),
                    Ui.role("button"),
                    Ui.attr("tabindex", "0"),
                    Ui.aria_label("${bar.group}: ${format_metric(bar.count, False)} rows (${pct}%)"),
                ],
                [
                    Ui.on_mouse_enter(SetHovered(bar.group)),
                    Ui.on_mouse_leave(SetHovered("")),
                    Ui.on_focus(SetHovered(bar.group)),
                    Ui.on_blur(SetHovered("")),
                    Ui.on_click(SelectBar(bar.group, selected)),
                    Ui.on_key_down("Enter", False, SelectBar(bar.group, selected)),
                    Ui.on_key_down(" ", True, NoOp),
                    Ui.on_key_up(" ", SelectBar(bar.group, selected)),
                ],
                [
                    Ui.svg_circle([
                        Ui.attr("cx", cx.to_str()),
                        Ui.attr("cy", cy.to_str()),
                        Ui.attr("r", r.to_str()),
                        Ui.attr("fill", color),
                        Ui.attr("fill-opacity", if is_hot { "0.92" } else { "0.72" }),
                        Ui.attr("stroke", if selected { "var(--text)" } else { color }),
                        Ui.attr("stroke-width", if selected { "2.5" } else { "1.2" }),
                    ]),
                    Ui.svg_text(
                        [
                            Ui.attr("x", cx.to_str()),
                            Ui.attr("y", (cy - r - 4.0).to_str()),
                            Ui.attr("text-anchor", "middle"),
                            Ui.class("chart-point-label"),
                        ],
                        bar.group,
                    ),
                ],
            )
            $svg_nodes = $svg_nodes.append(point_node)
            $pt_idx = $pt_idx + 1
        }

        Ui.el(
            "figure",
            "",
            [Ui.class("chart-scatter-figure")],
            [],
            [],
            [
                Ui.svg(
                    [
                        Ui.class("chart-scatter-svg"),
                        Ui.attr("viewBox", "0 0 640 205"),
                        Ui.role("img"),
                        Ui.aria_label("${model.chart_title} scatter plot of ${x_label} versus ${y_label}"),
                    ],
                    $svg_nodes,
                ),
                Ui.el("figcaption", "", [Ui.class("chart-scatter-caption")], [], [], [Ui.text($caption)]),
            ],
        )
    }

    render_bars : Model, List(ChartIpc.Bar), Metric, F64, F64, Bool -> Ui(Msg)
    render_bars = |model, bars, metric, max_val, metric_sum, vertical| {
        var $items = []
        var $idx = 0.U64
        for bar in bars {
            val = bar_val(bar, metric)
            pct_num = if max_val > 0.0 { ((val / max_val) * 100.0).max(if vertical { 4.0 } else { 2.0 }) } else { 0.0 }
            share = if metric_sum > 0.0 { val / metric_sum } else { 0.0 }
            share_pct = ChartIpc.format_pct_1(share)
            selected = is_selected_group(model.active_value, bar.group)
            color = bar_color($idx)

            item_node =
                if vertical {
                    Ui.button(
                        bar.group,
                        [
                            Ui.role("listitem"),
                            Ui.class(if selected { "chart-col-item selected" } else { "chart-col-item" }),
                        ],
                        [Ui.on_click(SelectBar(bar.group, selected))],
                        [
                            Ui.span([Ui.class("chart-col-val")], [Ui.text(format_metric(val, True))]),
                            Ui.span(
                                [Ui.class("chart-col-track"), Ui.attr("aria-hidden", "true")],
                                [Ui.el("span", "", [Ui.class("chart-col-fill")], [Ui.style("height", "${pct_num.to_str()}%"), Ui.style("background-color", color)], [], [])],
                            ),
                            Ui.span([Ui.class("chart-col-label")], [Ui.text(bar.group)]),
                            Ui.span([Ui.class("chart-col-share")], [Ui.text("${share_pct}%")]),
                        ],
                    )
                } else {
                    Ui.button(
                        bar.group,
                        [
                            Ui.role("listitem"),
                            Ui.class(if selected { "chart-bar-row selected" } else { "chart-bar-row" }),
                        ],
                        [Ui.on_click(SelectBar(bar.group, selected))],
                        [
                            Ui.span([Ui.class("chart-bar-label")], [Ui.text(bar.group)]),
                            Ui.span(
                                [Ui.class("chart-bar-track"), Ui.attr("aria-hidden", "true")],
                                [Ui.el("span", "", [Ui.class("chart-bar-fill")], [Ui.style("width", "${pct_num.to_str()}%"), Ui.style("background-color", color)], [], [])],
                            ),
                            Ui.span([Ui.class("chart-bar-value")], [Ui.text("${format_metric(val, True)} (${share_pct}%)")]),
                        ],
                    )
                }

            $items = $items.append(item_node)
            $idx = $idx + 1
        }

        if vertical {
            Ui.div([Ui.class("chart-columns"), Ui.role("list"), Ui.aria_label("${model.chart_title} vertical columns")], $items)
        } else {
            Ui.div([Ui.class("chart-bars"), Ui.role("list"), Ui.aria_label(model.chart_title)], $items)
        }
    }

    view : Model -> Ui(Msg)
    view = |model| {
        metric = effective_metric(model)
        sorted = sort_bars(model.bars, model.sort_mode, metric)

        var $max_val = 0.0
        var $metric_sum = 0.0
        for b in sorted {
            v = bar_val(b, metric)
            if v > $max_val { $max_val = v }
            $metric_sum = $metric_sum + v
        }

        badge_text =
            if model.live {
                "● LIVE CDC (${format_commas(model.live_ticks)} ticks) · Pure Roc TEA"
            } else {
                "Pure Roc TEA Island · Light DOM"
            }

        mode_buttons = [
            Ui.button("hbar", [Ui.attr("data-chart-mode", "hbar"), Ui.class(if model.chart_mode == HBar { "chart-toggle-btn active" } else { "chart-toggle-btn" }), Ui.aria_pressed(model.chart_mode == HBar)], [Ui.on_click(SetChartMode(HBar))], [Ui.text("Bars")]),
            Ui.button("vbar", [Ui.attr("data-chart-mode", "vbar"), Ui.class(if model.chart_mode == VBar { "chart-toggle-btn active" } else { "chart-toggle-btn" }), Ui.aria_pressed(model.chart_mode == VBar)], [Ui.on_click(SetChartMode(VBar))], [Ui.text("Columns")]),
            Ui.button("scatter", [Ui.attr("data-chart-mode", "scatter"), Ui.class(if model.chart_mode == Scatter { "chart-toggle-btn active" } else { "chart-toggle-btn" }), Ui.aria_pressed(model.chart_mode == Scatter)], [Ui.on_click(SetChartMode(Scatter))], [Ui.text("Scatter")]),
        ]

        var $controls = [Ui.div([Ui.class("chart-metric-toggle"), Ui.role("group"), Ui.aria_label("Chart view mode")], mode_buttons)]

        if model.chart_mode != Scatter {
            $controls = $controls.append(
                Ui.button("sort", [Ui.class("chart-sort-btn")], [Ui.on_click(CycleSort)], [Ui.text(sort_label(model.sort_mode))]),
            )
        }

        if !model.value_col.is_empty() {
            $controls = $controls.append(
                Ui.div(
                    [Ui.class("chart-metric-toggle"), Ui.role("group"), Ui.aria_label("Chart metric")],
                    [
                        Ui.button("count", [Ui.class(if metric == Count { "chart-toggle-btn active" } else { "chart-toggle-btn" }), Ui.aria_pressed(metric == Count)], [Ui.on_click(SetMetric(Count))], [Ui.text("Row Count")]),
                        Ui.button("total", [Ui.class(if metric == Total { "chart-toggle-btn active" } else { "chart-toggle-btn" }), Ui.aria_pressed(metric == Total)], [Ui.on_click(SetMetric(Total))], [Ui.text(model.value_label)]),
                    ],
                ),
            )
        }

        meta_text = match model.status {
            Loading => "Aggregating…"
            _ => {
                ms_str = match model.query_ms {
                    Ok(ms) => if ms < 1.0 { " · <1 ms" } else { " · ${ChartIpc.round_u64(ms).to_str()} ms" }
                    Err(_) => ""
                }
                "${format_commas(model.total_rows)} rows${ms_str}"
            }
        }
        $controls = $controls.append(Ui.span([Ui.class("chart-meta")], [Ui.text(meta_text)]))

        body =
            if sorted.is_empty() {
                Ui.div([Ui.class("chart-empty")], [Ui.text(match model.status { Loading => "Loading Arrow IPC summary…" _ => "No matching rows for current table filters." })])
            } else {
                match model.chart_mode {
                    Scatter => render_scatter(model, sorted, metric, $metric_sum)
                    VBar => render_bars(model, sorted, metric, $max_val, $metric_sum, True)
                    HBar => render_bars(model, sorted, metric, $max_val, $metric_sum, False)
                }
            }

        Ui.div(
            [Ui.class("chart-card")],
            [
                Ui.div(
                    [Ui.class("chart-header")],
                    [
                        Ui.div(
                            [Ui.class("chart-title-wrap")],
                            [
                                Ui.h2([Ui.class("chart-title")], [Ui.text(model.chart_title)]),
                                Ui.span([Ui.class(if model.live { "chart-badge chart-badge-live" } else { "chart-badge" })], [Ui.text(badge_text)]),
                            ],
                        ),
                        Ui.div([Ui.class("chart-controls")], $controls),
                    ],
                ),
                body,
            ],
        )
    }
}

expect {
    (m0, _) = ArrowChart.init([
        { name: "ticket", value: "tkt_1" },
        { name: "group-by", value: "symbol" },
        { name: "value-col", value: "quantity" },
        { name: "filter-key", value: "symbol" },
    ])
    (m1, _) = ArrowChart.update(m0, WsBinary("chart", [0.U8, 1.U8]))
    (m2, _) = ArrowChart.update(m1, WsBinary("chart", [1.U8, 2.U8]))
    (m3, _) = ArrowChart.update(m2, WsText("chart", "{\"type\":\"ready\",\"totalRows\":1100,\"queryMs\":3}"))
    sorted_desc = ArrowChart.sort_bars(m3.bars, ValDesc, Count)
    sorted_alpha = ArrowChart.sort_bars(m3.bars, LabelAsc, Count)
    sorted_total = ArrowChart.sort_bars(m3.bars, ValDesc, Total)
    match (sorted_desc.get(0), sorted_alpha.get(0), sorted_total.get(0)) {
        (Ok(a), Ok(b), Ok(c)) => a.group == "NVDA" and b.group == "AAPL" and c.group == "BRK"
        _ => False
    }
}

expect {
    # Switching to Scatter mode + toggling metric + live CDC tick preserves local UI state
    (m0, _) = ArrowChart.init([{ name: "ticket", value: "tkt_live" }, { name: "group-by", value: "symbol" }, { name: "live", value: "true" }])
    (m1, _) = ArrowChart.update(m0, SetChartMode(Scatter))
    (m2, _) = ArrowChart.update(m1, CycleSort)
    (m3, _) = ArrowChart.update(m2, WsText("chart", "{\"type\":\"tick\",\"totalRows\":1125,\"liveTicks\":5}"))
    m3.chart_mode == Scatter and m3.sort_mode == ValAsc and m3.live_ticks == 5
}

expect {
    # Clicking a selected slice clears the filter ("all"); clicking an unselected slice filters by group
    (m0, _) = ArrowChart.init([{ name: "filter-key", value: "symbol" }])
    (_, cmds_select) = ArrowChart.update(m0, SelectBar("NVDA", False))
    (_, cmds_clear) = ArrowChart.update(m0, SelectBar("NVDA", True))
    match (cmds_select.get(0), cmds_clear.get(0)) {
        (Ok(DispatchEvent(e1)), Ok(DispatchEvent(e2))) =>
            e1.name == "chart-slice-selected"
                and e1.detail_json == "{\"filterKey\":\"symbol\",\"filterVal\":\"NVDA\"}"
                and e2.detail_json == "{\"filterKey\":\"symbol\",\"filterVal\":\"all\"}"
        _ => False
    }
}
