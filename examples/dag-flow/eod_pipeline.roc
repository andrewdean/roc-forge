#!/usr/bin/env -S roc-forge run
app [main!] { cli: platform "roc-cli-std" }

# Pure Roc 0.1.0 Multi-Step DAG Flow + Railway-Oriented Programming (ROP) + Saga Showcase.
#
# Zero Rust code! Runs directly via:
#   roc-forge run examples/dag-flow/eod_pipeline.roc

import cli.Assert
import cli.Par
import cli.Term

# ---------------------------------------------------------------------------
# Inline Railway-Oriented Programming (`|?>` bind sugar) inside step logic
# ---------------------------------------------------------------------------

check_positive = |t|
    if t.notional > 0.0 {
        Ok(t)
    } else {
        Err("non_positive_notional")
    }

apply_haircut = |t, bps_penalty| {
    haircut = if t.tier <= 2 { 0.04 } else { 0.15 }
    adj = t.notional * (1.0 - haircut - bps_penalty)
    Ok({ desk: t.desk, notional: t.notional, adj_notional: adj })
}

price_trade = |raw|
    Ok(raw)
    |?> check_positive
    |?> apply_haircut(0.01)
    |> Result.map_err(|code| Flow.domain_err(code, "trade pricing rejected: ${code}"))

# ---------------------------------------------------------------------------
# DAG Step Functions
# ---------------------------------------------------------------------------

load_trades = |req| {
    trades = [
        { desk: "EMEA_CREDIT", notional: 4000000.0, tier: 1 },
        { desk: "US_RATES", notional: 5500000.0, tier: 2 },
        { desk: "APAC_EQ", notional: 3000000.0, tier: 3 },
    ]
    Ok({ batch_id: req.batch_id, trades: trades })
}

run_dq_checks = |batch| {
    var $valid = 0
    for t in batch.trades {
        if t.notional > 0.0 {
            $valid = $valid + 1
        } else {
            {}
        }
    }
    Ok({ checked: $valid, dq_passed: $valid == List.len(batch.trades) })
}

run_risk_agg = |batch| {
    var $gross = 0.0
    var $adj = 0.0
    for t in batch.trades {
        priced = price_trade(t)?
        $gross = $gross + priced.notional
        $adj = $adj + priced.adj_notional
    }
    Ok({ gross_notional: $gross, risk_adj_notional: $adj })
}

run_fk_check = |batch|
    Ok({ batch_id: batch.batch_id, orphans: 0, fk_clean: True })

merge_verdict = |branches|
    Ok({
        dq_passed: branches.dq_checks.dq_passed,
        gross_notional: branches.risk_agg.gross_notional,
        risk_adj_notional: branches.risk_agg.risk_adj_notional,
        fk_clean: branches.fk_check.fk_clean,
    })

main! = |_args| {
    threads = Par.thread_count!({})
    Term.println!("==========================================================================")
    Term.println!("  Pure Roc 0.1.0 DAG Flows + ROP (`|?>`) + Saga Compensation Showcase")
    Term.println!("==========================================================================")
    Term.println!("Host CPU threads: ${threads}\n")

    # -----------------------------------------------------------------------
    # 1. Parallel Fan-Out + Join + HITL Gate Pause + Checkpoint Resume
    # -----------------------------------------------------------------------
    eod_flow =
        Flow.start("eod_settlement_dag")
        |> Flow.step("load_trades", load_trades)
        |> Flow.fan_out([
            Flow.branch("dq_checks", run_dq_checks),
            Flow.branch("risk_agg", run_risk_agg),
            Flow.branch("fk_check", run_fk_check),
        ])
        |> Flow.join("merge_verdict", merge_verdict)
        |> Flow.gate("cfo_hitl_gate", |v|
            if v.gross_notional > 10000000.0 {
                RequireApproval("EOD gross notional ${v.gross_notional} exceeds 10M threshold")
            } else {
                Proceed
            }
        )
        |> Flow.step_with_comp(
            "stage_wap",
            |v| Ok({ branch: "wap_eod_20261217", verdict: v }),
            |out, _err| Ok("dropped_${out.branch}"),
        )
        |> Flow.step("publish_wap", |staged|
            Ok({ published_branch: staged.branch, risk_adj: staged.verdict.risk_adj_notional })
        )

    valid = Flow.validate(eod_flow)?
    Term.println!("[1] Static DAG Validation & Topological Waves")
    Term.println!("    name=${valid.name} · nodes=${valid.node_count} · waves=${List.len(valid.waves)} · sha256=${valid.dag_sha256}")

    paused = Flow.run!(eod_flow, { batch_id: "EOD-2026-12-17" })
    Term.println!("\n[2] Live Parallel Wave Execution + HITL Gate Pause")
    Term.println!("    status=${paused.status} · paused_node=${paused.paused_node}")
    Term.println!("    reason=${paused.pause_reason}")
    Assert.is_true!(paused.status == "hitl_paused", "expected hitl_paused")

    resumed = Flow.resume!(eod_flow, { batch_id: "EOD-2026-12-17" }, paused.checkpoint, ["cfo_hitl_gate"])
    pub_val = Result.with_default(resumed.result, { published_branch: "none", risk_adj: 0.0 })
    Term.println!("    Resumed after CFO approval -> status=${resumed.status} · branch=${pub_val.published_branch} · risk_adj=${pub_val.risk_adj}")
    Assert.is_true!(resumed.status == "completed", "expected completed after resume")

    # -----------------------------------------------------------------------
    # 2. Mid-DAG Failure -> Reverse-Order Saga Compensation + Dead-Letter Sink
    # -----------------------------------------------------------------------
    saga_flow =
        Flow.start("wap_saga_rollback")
        |> Flow.step_with_comp(
            "reserve_risk_limit",
            |x| Ok({ reservation_id: "RES-901", amount: x }),
            |out, _err| {
                Term.println!("      [Saga] Releasing reservation ${out.reservation_id}")
                Ok("released_${out.reservation_id}")
            },
        )
        |> Flow.step_with_comp(
            "stage_wap_branch",
            |r| Ok({ wap_branch: "wap_tmp_42", res: r.reservation_id }),
            |out, _err| {
                Term.println!("      [Saga] Dropping staging branch ${out.wap_branch}")
                Ok("dropped_${out.wap_branch}")
            },
        )
        |> Flow.step("commit_wap", |_s|
            Err(Flow.domain_err("DQ_GATE_FAIL", "late CUSIP orphan detected"))
        )
        |> Flow.on_err("dead_letter_sink", |ctx| {
            Term.println!("      [DLQ]  Alert emitted for step=${ctx.error.step_id} code=${ctx.error.code} compensations=${List.len(ctx.compensations)}")
            Ok({})
        })

    Term.println!("\n[3] Railway Failure Track -> Reverse-Order Saga Compensation + DLQ")
    saga_report = Flow.run!(saga_flow, 12500000.0)
    Term.println!("    status=${saga_report.status} · compensations_run=${List.len(saga_report.compensations)}")
    Assert.is_true!(saga_report.status == "compensated", "expected compensated")

    # -----------------------------------------------------------------------
    # 3. CollectAllErrors Fan-Out + ROP `Flow.recover` Back to Ok Track
    # -----------------------------------------------------------------------
    recover_flow =
        Flow.start("dq_collect_all_and_recover")
        |> Flow.fan_out_with({ error_mode: "collect_all" }, [
            Flow.branch("check_nulls", |_x| Err(Flow.domain_err("NULL_BREACH", "3 null CUSIPs"))),
            Flow.branch("check_spreads", |_x| Err(Flow.domain_err("SPREAD_BREACH", "5 wide spreads"))),
            Flow.branch("check_dates", |_x| Ok("dates_ok")),
        ])
        |> Flow.join("skipped_join", |b| Ok(b))
        |> Flow.recover("fallback_snapshot", |err|
            Ok({ recovered_from: err.code, branch_failures: List.len(err.errors), used_prior_eod: True })
        )

    rec_report = Flow.run!(recover_flow, {})
    rec_val = Result.with_default(rec_report.result, { recovered_from: "", branch_failures: 0, used_prior_eod: False })
    Term.println!("\n[4] CollectAllErrors Fan-Out + Flow.recover Back to Ok Track")
    Term.println!("    status=${rec_report.status} · recovered_from=${rec_val.recovered_from} · branch_failures=${rec_val.branch_failures}")
    Assert.is_true!(rec_report.status == "completed" and rec_val.branch_failures == 2, "expected recovery from 2 errors")

    # -----------------------------------------------------------------------
    # 4. Mermaid DAG Export
    # -----------------------------------------------------------------------
    mermaid = Flow.to_mermaid(eod_flow)?
    Term.println!("\n[5] Auto-Generated Mermaid DAG:")
    Term.println!(mermaid)

    Term.println!("All pure Roc DAG + ROP + Saga examples completed cleanly!")
    Ok({})
}
