module [
    AlertLevel,
    StationReading,
    AckResult,
    seed_readings,
    filter_readings
]

# Pure-Roc domain types (also compiled to `proto/weather_pulse.proto` via `roc-forge proto`)

AlertLevel : [Normal, Advisory, Severe]

StationReading : {
    id : Str,
    station : Str,
    region : Str,
    level : AlertLevel,
    tempC : F64,
    summary : Str,
}

AckResult : [Acknowledged({ readingId : Str, by : Str }), Rejected(Str)]

seed_readings = |_| [
    {
        id: "st-01",
        station: "SFO-01",
        region: "WEST",
        level: "Advisory",
        temp_c: 14.2,
        summary: "Coastal fog advisory — visibility 0.8 km",
    },
    {
        id: "st-02",
        station: "JFK-04",
        region: "EAST",
        level: "Severe",
        temp_c: 3.1,
        summary: "Crosswind gusts 42 kt on Runway 31L",
    },
    {
        id: "st-03",
        station: "SEA-02",
        region: "WEST",
        level: "Normal",
        temp_c: 11.8,
        summary: "Light drizzle, nominal operations",
    },
]

filter_readings = |readings, region| {
    if region == "" or region == "ALL" {
        readings
    } else {
        List.keep_if(readings, |r| r.region == region)
    }
}
