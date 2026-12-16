module [millis!]

import host.Time

millis! = |ms| {
    Time.sleep_ms!(ms)
    {}
}
