#!/usr/bin/env -S roc-forge run
app [main!] { cli: platform "roc-cli-std" }

# Pure Roc 0.1.0 Multi-Threaded Parallel Map + Associative Tree-Reduce Showcase.
#
# Zero Rust code! Runs directly via:
#   roc-forge run examples/parallel-roc/parallel_demo.roc

import cli.Assert
import cli.Par
import cli.Term
import PortfolioStats

build_partitions = |num_parts, rows_per_part| {
    var $i = 0
    var $parts = []
    while $i < num_parts {
        $parts = List.append($parts, {
            name: "split-${$i}",
            start_id: $i * rows_per_part,
            count: rows_per_part,
        })
        $i = $i + 1
    }
    $parts
}

main! = |_args| {
    threads = Par.thread_count!({})
    num_parts = 16
    rows_per_part = 500
    total_rows = num_parts * rows_per_part
    parts = build_partitions(num_parts, rows_per_part)

    Term.println!("==========================================================================")
    Term.println!("  Pure Roc 0.1.0 Parallel Map + Associative Tree-Reduce (`roc-forge run`)")
    Term.println!("==========================================================================")
    Term.println!("Host CPU threads: ${threads} · Splits: ${num_parts} · Total trades: ${total_rows}\n")

    # 1. Sequential baseline (single-threaded List.map + tree_reduce)
    t0 = Term.now_ms!({})
    seq_partials = List.map(parts, |p| PortfolioStats.eval_partition(p))
    seq_total = PortfolioStats.tree_reduce(seq_partials)
    seq_ms = Term.now_ms!({}) - t0

    Term.println!("[1] Sequential (`List.map` + `tree_reduce`)")
    Term.println!("    elapsed=${seq_ms} ms · trades=${seq_total.trade_count} · wide_spreads=${seq_total.wide_spread_count}")
    Term.println!("    gross_notional=${seq_total.gross_notional} · risk_adj_notional=${seq_total.risk_adj_notional}")

    # 2. Multi-threaded parallel execution (`Par.map!` across OS threads + `tree_reduce`)
    t1 = Term.now_ms!({})
    par_partials = Par.map!(parts, |p| PortfolioStats.eval_partition(p))
    par_total = PortfolioStats.tree_reduce(par_partials)
    par_ms = Term.now_ms!({}) - t1

    Term.println!("\n[2] Multi-Threaded Parallel (`Par.map!` across OS threads + `tree_reduce`)")
    Term.println!("    elapsed=${par_ms} ms · trades=${par_total.trade_count} · wide_spreads=${par_total.wide_spread_count}")
    Term.println!("    gross_notional=${par_total.gross_notional} · risk_adj_notional=${par_total.risk_adj_notional}")

    # Exact parity assertion between sequential and parallel tree-reduce
    Assert.is_true!(seq_total.trade_count == par_total.trade_count, "trade_count parity")
    Assert.is_true!(seq_total.wide_spread_count == par_total.wide_spread_count, "wide_spread_count parity")
    Assert.is_true!(seq_total.gross_notional == par_total.gross_notional, "gross_notional parity")
    Term.println!("    Exact parity (Sequential == Parallel): true")

    # 3. Fallible parallel validation (`Par.try_map!`)
    checked = Par.try_map!(parts, |p| PortfolioStats.eval_partition_checked(p))
    checked_ok = match checked {
        Ok(list) => List.len(list) == num_parts
        Err(_) => False
    }
    Assert.is_true!(checked_ok, "Par.try_map! ok path")

    bad_parts = List.append(parts, { name: "bad-split", start_id: 0, count: -1 })
    bad_res = Par.try_map!(bad_parts, |p| PortfolioStats.eval_partition_checked(p))
    bad_msg = match bad_res {
        Ok(_) => "unexpected ok"
        Err(msg) => msg
    }
    Term.println!("\n[3] Fallible Parallel Map (`Par.try_map!`)")
    Term.println!("    Valid batch: Ok(${num_parts} splits) · Invalid split caught: Err(\"${bad_msg}\")")

    Term.println!("\nPure Roc 0.1.0 parallel showcase completed cleanly!")
    Ok({})
}
