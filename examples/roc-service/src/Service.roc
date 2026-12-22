module [
    service,
    render_fragment,
    ack_reading,
    enriched_summary,
    sse_stream,
    ws_on_connect,
    ws_on_message,
    grpc_handler,
    flight_get_info,
    flight_do_get
]

import Domain
import Views

service = {
    name: "weather_pulse",
    routes: [
        { method: "GET",  path: "/fragment",         handler: "render_fragment" },
        { method: "POST", path: "/readings/:id/ack", handler: "ack_reading" },
        { method: "GET",  path: "/api/enriched",     handler: "enriched_summary" },
    ],
    sse: [
        { path: "/sse", topics: ["readings.updated"], tick_ms: 5000, handler: "sse_stream" },
    ],
    websockets: [
        {
            path: "/ws/stream",
            topics: ["readings.updated"],
            on_connect: "ws_on_connect",
            on_message: "ws_on_message",
        },
    ],
    grpc: [
        {
            service: "weather_pulse.v1.PulseService",
            methods: ["ListReadings", "AckReading"],
            handler: "grpc_handler",
        },
    ],
    flight: {
        datasets: ["station_readings"],
        actions: [],
        get_flight_info: "flight_get_info",
        do_get: "flight_do_get",
    },
}

render_fragment = |req, id| {
    region = match req.query {
        { region: r } => if r == "" { "ALL" } else { r }
        _ => "ALL"
    }
    readings = Domain.filter_readings(Domain.seed_readings({}), region)
    vnode = Views.render_dashboard({
        region: region,
        viewer: id.display_name,
        readings: readings,
    })
    Ok(Response.html_fragment(vnode, { swap: "morph", target: "#weather-pulse-root" }))
}

ack_reading = |req, id| {
    reading_id = req.params.id
    _ = State.put!("ack:${reading_id}", id.principal)
    _ = PubSub.publish!("readings.updated", { reading_id: reading_id, by: id.principal })
    Ok(Response.json({ ok: Bool.true, reading_id: reading_id, acked_by: id.principal }))
}

enriched_summary = |_req, _id| {
    fetched = Async.all!({
        forecast: Call.rest_get("forecast_rest", "/v1/forecast/SFO-01"),
        advisory: Call.graphql("advisory_gql", "{ advisory { level source } }", {}),
    })?
    Ok(Response.json({
        ok: Bool.true,
        forecast: fetched.forecast,
        advisory: fetched.advisory.data.advisory,
    }))
}

sse_stream = |ev, _id| match ev {
    OnConnect(_) | OnTopic("readings.updated", _) => {
        vnode = Views.render_rows(Domain.seed_readings({}))
        Ok(Sse.datastar_patch("#weather-rows", "inner", vnode))
    }
    OnTick(ts) => Ok(Sse.heartbeat(ts))
    _ => Ok(Sse.noop)
}

ws_on_connect = |_req, id| {
    Ok({
        state: { count: 0, viewer: id.principal },
        emit: [Ws.send_json({ kind: "hello", service: "weather_pulse", viewer: id.principal })],
    })
}

ws_on_message = |ev, state, _id| match ev {
    Text(msg) => {
        if msg == "arrow" {
            handle = Data.store_batch!(
                [
                    { name: "station", type: "utf8" },
                    { name: "region", type: "utf8" },
                    { name: "temp_c", type: "f64" },
                ],
                Domain.seed_readings({})
            )?
            Ok({ state: state, emit: [Ws.send_arrow_ipc(handle)] })
        } else {
            next = { count: state.count + 1, viewer: state.viewer }
            Ok({ state: next, emit: [Ws.send_json({ echo: msg, count: next.count })] })
        }
    }
    Topic(_, payload) => Ok({ state: state, emit: [Ws.send_json({ update: payload })] })
    _ => Ok({ state: state, emit: [] })
}

grpc_handler = |method, req, id| match method {
    "ListReadings" => Ok(Grpc.unary({ readings: Domain.seed_readings({}) }))
    "AckReading" => {
        _ = State.put!("ack:${req.reading_id}", id.principal)
        Ok(Grpc.unary({ ok: Bool.true, reading_id: req.reading_id }))
    }
    _ => Err(Grpc.unimplemented(method))
}

flight_get_info = |_desc, _id| {
    Ok(Flight.info({
        dataset: "station_readings",
        ticket: { dataset: "station_readings" },
        total_records: 3,
    }))
}

flight_do_get = |_ticket, _id| {
    Ok(Flight.records(
        [
            { name: "id", type: "utf8" },
            { name: "station", type: "utf8" },
            { name: "region", type: "utf8" },
            { name: "temp_c", type: "f64" },
        ],
        Domain.seed_readings({})
    ))
}
