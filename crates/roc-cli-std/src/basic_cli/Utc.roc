module [now!, to_millis_since_epoch, from_millis_since_epoch, delta_as_millis, delta_as_nanos, to_iso_8601]

import host.Time

now! = |{}| { millis: Time.now_ms!({}) }

to_millis_since_epoch = |utc| match utc {
    { millis: m } => m
    m => m
}

from_millis_since_epoch = |ms| { millis: ms }

delta_as_millis = |a, b| to_millis_since_epoch(a) - to_millis_since_epoch(b)

delta_as_nanos = |a, b| (to_millis_since_epoch(a) - to_millis_since_epoch(b)) * 1000000

pad2 = |n| if n < 10 { "0${n.to_str()}" } else { n.to_str() }

pad3 = |n| if n < 10 {
    "00${n.to_str()}"
} else if n < 100 {
    "0${n.to_str()}"
} else {
    n.to_str()
}

# Civil date from days since 1970-01-01 (Howard Hinnant algorithm, pure Roc).
to_iso_8601 = |utc| {
    ms = to_millis_since_epoch(utc)
    total_secs = ms // 1000
    rem_ms = ms % 1000
    days = total_secs // 86400
    day_secs = total_secs % 86400
    hour = day_secs // 3600
    minute = (day_secs % 3600) // 60
    second = day_secs % 60

    z = days + 719468
    era = z // 146097
    doe = z - era * 146097
    yoe = (doe - doe // 1460 + doe // 36524 - doe // 146096) // 365
    y = yoe + era * 400
    doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
    mp = (5 * doy + 2) // 153
    day = doy - (153 * mp + 2) // 5 + 1
    month = if mp < 10 { mp + 3 } else { mp - 9 }
    year = if month <= 2 { y + 1 } else { y }

    "${year.to_str()}-${pad2(month)}-${pad2(day)}T${pad2(hour)}:${pad2(minute)}:${pad2(second)}.${pad3(rem_ms)}Z"
}
