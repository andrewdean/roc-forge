module [
    risk_adjusted_notional,
    empty_state,
    eval_partition,
    eval_partition_checked,
    merge_state,
    tree_reduce,
]

# Pure Roc 0.1.0 Risk & Associative Monoid Library.
#
# Run unit tests (including monoid identity & associativity laws) directly with:
#   roc-forge test --engine=eval examples/parallel-roc/PortfolioStats.roc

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

empty_state = |{}| {
    gross_notional: 0.0,
    risk_adj_notional: 0.0,
    wide_spread_count: 0,
    trade_count: 0,
}

# Evaluates a synthetic deterministic partition `[start_id, start_id + count)` in pure Roc.
eval_partition = |part| {
    var $i = 0
    var $gross = 0.0
    var $risk_adj = 0.0
    var $wide = 0
    while $i < part.count {
        gid = part.start_id + $i
        notional = 50000.0 + ((gid % 20) * 25000)
        tier = (gid % 4) + 1
        spread_bps = 15.0 + ((gid % 12) * 10)
        adj = risk_adjusted_notional(notional, tier, spread_bps)
        $gross = $gross + notional
        $risk_adj = $risk_adj + adj
        if spread_bps > 75.0 {
            $wide = $wide + 1
        } else {
            {}
        }
        $i = $i + 1
    }
    {
        gross_notional: $gross,
        risk_adj_notional: $risk_adj,
        wide_spread_count: $wide,
        trade_count: part.count,
    }
}

# Fallible partition evaluator for `Par.try_map!` (rejects negative counts).
eval_partition_checked = |part|
    if part.count < 0 {
        Err("partition ${part.name} has negative row count")
    } else {
        Ok(eval_partition(part))
    }

# Associative monoid merge: merge(a, merge(b, c)) == merge(merge(a, b), c).
merge_state = |a, b| {
    gross_notional: a.gross_notional + b.gross_notional,
    risk_adj_notional: a.risk_adj_notional + b.risk_adj_notional,
    wide_spread_count: a.wide_spread_count + b.wide_spread_count,
    trade_count: a.trade_count + b.trade_count,
}

# Pairwise associative tree-reduce over partial partition states.
tree_reduce = |states| {
    var $layer = states
    if List.len($layer) == 0 {
        empty_state({})
    } else {
        while List.len($layer) > 1 {
            var $next = []
            var $idx = 0
            n = List.len($layer)
            while $idx < n {
                if $idx + 1 < n {
                    a = match List.get($layer, $idx) {
                        Ok(v) => v
                        Err(_) => empty_state({})
                    }
                    b = match List.get($layer, $idx + 1) {
                        Ok(v) => v
                        Err(_) => empty_state({})
                    }
                    $next = List.append($next, merge_state(a, b))
                    $idx = $idx + 2
                } else {
                    a = match List.get($layer, $idx) {
                        Ok(v) => v
                        Err(_) => empty_state({})
                    }
                    $next = List.append($next, a)
                    $idx = $idx + 1
                }
            }
            $layer = $next
        }
        match List.get($layer, 0) {
            Ok(v) => v
            Err(_) => empty_state({})
        }
    }
}

# Monoid identity law: merge(empty, x) == x
expect {
    s = eval_partition({ name: "p0", start_id: 0, count: 10 })
    m = merge_state(empty_state({}), s)
    m.trade_count == s.trade_count and m.wide_spread_count == s.wide_spread_count
}

# Monoid split-merge law: single pass [0..20) == tree_reduce([0..7), [7..14), [14..20))
expect {
    single = eval_partition({ name: "all", start_id: 0, count: 20 })
    parts = [
        eval_partition({ name: "a", start_id: 0, count: 7 }),
        eval_partition({ name: "b", start_id: 7, count: 7 }),
        eval_partition({ name: "c", start_id: 14, count: 6 }),
    ]
    merged = tree_reduce(parts)
    single.trade_count == merged.trade_count
        and single.wide_spread_count == merged.wide_spread_count
        and single.gross_notional == merged.gross_notional
}
