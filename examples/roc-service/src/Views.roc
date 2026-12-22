module [render_dashboard, render_rows]

render_dashboard = |model| {
    Html.section(
        [Attr.id("weather-pulse-root"), Attr.class("pulse-card")],
        [
            Html.h2([], [Html.text("Weather Pulse (Pure Roc Standalone Service)")]),
            Html.p(
                [Attr.class("meta")],
                [Html.text("Region: ${model.region} · Viewer: ${model.viewer}")],
            ),
            Html.div([Attr.id("weather-rows")], [render_rows(model.readings)]),
        ],
    )
}

render_rows = |readings| {
    rows = List.map(readings, |r| {
        Html.keyed(
            "tr",
            r.id,
            [],
            [
                Html.td([], [Html.text(r.station)]),
                Html.td([], [Html.text(r.region)]),
                Html.td([], [Html.text(r.level)]),
                Html.td([], [Html.text(r.summary)]),
            ],
        )
    })
    Html.table(
        [Attr.class("pulse-table")],
        [
            Html.thead(
                [],
                [
                    Html.tr(
                        [],
                        [
                            Html.th([], [Html.text("Station")]),
                            Html.th([], [Html.text("Region")]),
                            Html.th([], [Html.text("Level")]),
                            Html.th([], [Html.text("Summary")]),
                        ],
                    ),
                ],
            ),
            Html.tbody([], rows),
        ],
    )
}
