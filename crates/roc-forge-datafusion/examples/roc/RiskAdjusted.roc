module [risk_adjusted_notional]

risk_adjusted_notional : F64, I64, F64 -> F64
risk_adjusted_notional = |notional, rating_tier, spread_bps| {
    haircut = match rating_tier {
        1 => 0.02
        2 => 0.05
        3 => 0.12
        _ => 0.25
    }
    liq_penalty = if spread_bps > 50.0 { (spread_bps - 50.0) * 0.0005 } else { 0.0 }
    effective = 1.0 - haircut - liq_penalty
    if effective < 0.0 { 0.0 } else { notional * effective }
}
