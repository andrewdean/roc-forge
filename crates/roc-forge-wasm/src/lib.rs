//! Sandboxed WebAssembly compilation and execution for Roc 0.1.0 scripts.
//!
//! Supports BOTH compilation paths approved in the dual-engine design:
//! - **Path B1 (`WasmCompileMode::RustWasiP2`)**: full-feature `roc-forge-codegen` Rust
//!   transpilation compiled to a genuine `wasm32-wasip2` WebAssembly Component Model binary
//!   (LLVM `-O3`, supports nominal types, generics, `Dict`, `Set`, closures, string interpolation).
//! - **Path B2 (`WasmCompileMode::Direct`)**: in-process, zero-`rustc` `wasm-encoder` emitter
//!   targeting MVP WebAssembly 1.0 with a linear bump-allocated memory arena (`< 5 ms` compile
//!   time, vectorized Arrow columnar `eval_batch_f64` / `eval_batch_i64` exports).
//!
//! Both paths execute inside [`WasmScriptEngine`] (Wasmtime) with deterministic fuel metering,
//! `ResourceLimiter` RAM caps, epoch interruption, SHA-256 compiled artifact caching, and
//! zero ambient capabilities.

pub mod direct_emitter;
pub mod engine;
pub mod rust_wasip2;
pub mod service_wasm;

pub use direct_emitter::compile_direct_wasm;
pub use engine::{
    CompiledWasm, CoreBatchOutput, CoreBatchReturn, CoreColumnSlice, WasmExecOutcome,
    WasmInstancePool, WasmScriptEngine, is_wasm_component,
};
pub use rust_wasip2::{
    ExportedFnSpec, RustParamKind, RustReturnKind, WasmArtifact, WasmCompileMode,
    compile_rust_wasip2,
};
pub use service_wasm::{
    CompiledServiceWasm, SERVICE_BUNDLE_SECTION, ServiceSourceBundle, WasmServiceRequest,
    WasmServiceStep, append_wasm_custom_section, compile_service_wasm_component,
    decode_script_value_wire, encode_script_value_wire, extract_wasm_custom_section,
    read_service_bundle_from_wasm,
};

use roc_forge_hir::ProjectConfig;
use roc_forge_script::{Authorized, ScriptError, ScriptPipeline};

/// Canonical `roc-forge:script@0.2.0` WIT interface specification embedded at compile time.
pub const WIT_CONTRACT: &str = include_str!("../../../wit/roc-script.wit");

/// Canonical `roc-forge:service@0.4.0` WIT interface specification embedded at compile time.
pub const SERVICE_WIT_CONTRACT: &str = include_str!("../../../wit/roc-service.wit");

/// Compiles an authorized Roc 0.1.0 module using the requested [`WasmCompileMode`].
pub fn compile_wasm(
    pipeline: &ScriptPipeline<Authorized>,
    config: &ProjectConfig,
    mode: WasmCompileMode,
) -> Result<WasmArtifact, ScriptError> {
    match mode {
        WasmCompileMode::Direct => compile_direct_wasm(pipeline),
        WasmCompileMode::RustWasiP2 => compile_rust_wasip2(pipeline, config, &[]),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use roc_forge_eval::eval_module_function;
    use roc_forge_hir::{Int64Mode, ProjectConfig};
    use roc_forge_script::{
        CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptPipeline, ScriptValue,
    };

    use super::*;

    #[test]
    fn direct_wasm_matches_eval_oracle_on_recursion_loops_match_and_floats() {
        let src = r"
module [fact, sum_to, tier_code, risk_fee]

fact : I64 -> I64
fact = |n| if n <= 1 { 1 } else { n * fact(n - 1) }

sum_to : I64 -> I64
sum_to = |n| {
    var $acc = 0
    var $i = 1
    while $i <= n {
        $acc = $acc + $i
        $i = $i + 1
    }
    $acc
}

tier_code : I64 -> I64
tier_code = |code| match code {
    1 => 100
    2 => 250
    _ => 10
}

risk_fee : F64 -> F64
risk_fee = |notional| if notional > 1000000.0 {
    notional * 0.05
} else {
    Num.max(notional * 0.01, 25.0)
}
";
        let cfg = ProjectConfig::default();
        let pipeline = ScriptPipeline::from_source("Oracle", src)
            .verify(&cfg, Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::Pure)
            .expect("authorize");

        let t0 = Instant::now();
        let artifact = compile_direct_wasm(&pipeline).expect("direct wasm compile");
        let compile_ms = t0.elapsed().as_millis();
        assert!(!artifact.is_component);
        assert!(compile_ms < 50, "direct WASM compile should be instant, took {compile_ms}ms");

        let engine = WasmScriptEngine::new().expect("wasmtime engine");
        let budget = EvalBudget::pure_default();
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();

        // Differential oracle: fact(10), sum_to(100), tier_code(2), risk_fee(...)
        for (fn_name, arg) in [("fact", 10i64), ("sum_to", 100), ("tier_code", 2), ("tier_code", 9)] {
            let eval_out = eval_module_function(
                "Oracle",
                src,
                fn_name,
                &[ScriptValue::I64(arg)],
                CapabilityProfile::Pure,
                &host,
                &ctx,
                budget,
            )
            .expect("eval oracle");
            let (wasm_out, _fuel) = engine
                .call_core_i64(
                    &artifact.bytes,
                    fn_name,
                    &[arg],
                    HostRegistry::empty(),
                    ScriptContext::default(),
                    budget,
                )
                .expect("wasm exec");
            assert_eq!(ScriptValue::I64(wasm_out), eval_out.value, "parity for {fn_name}({arg})");
        }

        // Vectorized columnar batch f64 test (1,000 rows in ONE linear-memory WASM call)
        let inputs: Vec<f64> = (0..1_000).map(|i| f64::from(i) * 2_500.0).collect();
        let (batch_out, fuel) = engine
            .call_core_batch_f64(&artifact.bytes, "risk_fee_batch_f64", &inputs, EvalBudget::data_udf_default())
            .expect("batch f64");
        assert_eq!(batch_out.len(), inputs.len());
        assert!(fuel > 0);
        for &idx in &[0usize, 1, 10, 400, 999] {
            let eval_out = eval_module_function(
                "Oracle",
                src,
                "risk_fee",
                &[ScriptValue::F64(inputs[idx])],
                CapabilityProfile::Pure,
                &host,
                &ctx,
                budget,
            )
            .expect("eval f64 oracle");
            let ScriptValue::F64(expected) = eval_out.value else {
                panic!("expected f64");
            };
            assert!(
                (batch_out[idx] - expected).abs() < 1e-9,
                "batch[{idx}]: wasm={} eval={expected}",
                batch_out[idx]
            );
        }
        assert_eq!(engine.cache_len(), 1, "SHA-256 module cache should deduplicate");
    }

    #[test]
    fn direct_wasm_enforces_fuel_stack_and_host_revocation_sandboxing() {
        let cfg = ProjectConfig::default();
        let engine = WasmScriptEngine::new().expect("engine");

        // 1. Infinite loop -> ERR_SCRIPT_FUEL_EXHAUSTED
        let spin_src = r"
module [spin]
spin : I64 -> I64
spin = |n| {
    var $i = n
    while True {
        $i = $i + 1
    }
    $i
}
";
        let spin_pipe = ScriptPipeline::from_source("Spin", spin_src)
            .verify(&cfg, Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::Pure)
            .expect("auth");
        let spin_wasm = compile_direct_wasm(&spin_pipe).expect("compile spin");
        let err = engine
            .call_core_i64(
                &spin_wasm.bytes,
                "spin",
                &[0],
                HostRegistry::empty(),
                ScriptContext::default(),
                EvalBudget {
                    max_steps: 10_000,
                    ..EvalBudget::pure_default()
                },
            )
            .expect_err("infinite loop must trap on fuel");
        assert_eq!(err.code(), "ERR_SCRIPT_FUEL_EXHAUSTED");

        // 2. Host call capability + OBO revocation enforcement
        let host_src = r#"
app [check] { host: platform "portico" }
import host.Risk

check : I64 -> I64
check = |x| Risk.score!(x) + 1
"#;
        let host_pipe = ScriptPipeline::from_source("HostCheck", host_src)
            .verify(&cfg, Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::allow_list(["Risk"]))
            .expect("auth allowlisted Risk");
        let host_wasm = compile_direct_wasm(&host_pipe).expect("compile host");

        // Active host succeeds
        let mut active_host = HostRegistry::empty();
        active_host.register("Risk", "score", |_ctx, args| {
            let Some(ScriptValue::I64(v)) = args.first() else {
                return Ok(ScriptValue::I64(0));
            };
            Ok(ScriptValue::I64(v * 10))
        });
        let (val, _) = engine
            .call_core_i64(
                &host_wasm.bytes,
                "check",
                &[4],
                active_host,
                ScriptContext::default(),
                EvalBudget::portal_default(),
            )
            .expect("active host succeeds");
        assert_eq!(val, 41);

        // Revoked delegation fails closed with ERR_DELEGATION_REVOKED
        let mut revoked_host = HostRegistry::empty();
        revoked_host.register("Risk", "score", |_ctx, _args| Ok(ScriptValue::I64(999)));
        let revoked_host = revoked_host.with_revocation_check(|| {
            Err(ScriptError::Revoked {
                reason: "OBO grant revoked mid-flight".to_owned(),
            })
        });
        let rev_err = engine
            .call_core_i64(
                &host_wasm.bytes,
                "check",
                &[4],
                revoked_host,
                ScriptContext::default(),
                EvalBudget::portal_default(),
            )
            .expect_err("revoked delegation MUST fail closed");
        assert_eq!(rev_err.code(), "ERR_DELEGATION_REVOKED");
    }

    #[test]
    fn rust_wasip2_component_compiles_and_matches_eval_oracle() {
        let src = r#"
module [greet, compute]

greet : Str -> Str
greet = |name| "Hello, ${name}!"

compute : I64, I64 -> I64
compute = |a, b| a * b + 7
"#;
        let cfg = ProjectConfig::default();
        let pipeline = ScriptPipeline::from_source("ComponentDemo", src)
            .verify(&cfg, Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::Pure)
            .expect("authorize");

        let artifact = compile_wasm(&pipeline, &cfg, WasmCompileMode::RustWasiP2)
            .expect("wasm32-wasip2 component compile");
        assert!(
            artifact.is_component,
            "wasm32-wasip2 build must produce a WebAssembly Component Model binary"
        );

        let engine = WasmScriptEngine::new().expect("wasmtime engine");
        let budget = EvalBudget::portal_default();

        let comp_greet = engine
            .call_component_json(
                &artifact.bytes,
                "greet",
                &[ScriptValue::str("Caspian")],
                budget,
            )
            .expect("component greet");
        let eval_greet = eval_module_function(
            "ComponentDemo",
            src,
            "greet",
            &[ScriptValue::str("Caspian")],
            CapabilityProfile::Pure,
            &HostRegistry::empty(),
            &ScriptContext::default(),
            budget,
        )
        .expect("eval greet");
        assert_eq!(comp_greet.value, eval_greet.value);
        assert_eq!(comp_greet.value, ScriptValue::str("Hello, Caspian!"));

        let comp_num = engine
            .call_component_json(
                &artifact.bytes,
                "compute",
                &[ScriptValue::I64(6), ScriptValue::I64(7)],
                budget,
            )
            .expect("component compute");
        assert_eq!(comp_num.value, ScriptValue::I64(49));
        assert!(WIT_CONTRACT.contains("package roc-forge:script@0.3.0;"));
        assert!(WIT_CONTRACT.contains("world data-udf-v2"));
        assert!(WIT_CONTRACT.contains("world hosted-procedure"));
    }

    #[test]
    fn direct_wasm_multi_column_batch_and_instance_pool_reuse() {
        let src = r"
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
";
        let cfg = ProjectConfig::default();
        let pipeline = ScriptPipeline::from_source("RiskAdjusted", src)
            .verify(&cfg, Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::Pure)
            .expect("authorize");

        let artifact = compile_direct_wasm(&pipeline).expect("direct wasm");
        let engine = WasmScriptEngine::new().expect("wasmtime engine");
        let budget = EvalBudget::data_udf_default();

        let notionals = [100_000.0, 250_000.0, 500_000.0, 1_000_000.0];
        let tiers = [1i64, 2, 3, 5];
        let spreads = [20.0, 50.0, 90.0, 150.0];

        let (out1, fuel1) = engine
            .call_core_batch_cols(
                &artifact.bytes,
                "risk_adjusted_notional_batch_cols",
                &[
                    CoreColumnSlice::F64(&notionals),
                    CoreColumnSlice::I64(&tiers),
                    CoreColumnSlice::F64(&spreads),
                ],
                CoreBatchReturn::F64,
                budget,
            )
            .expect("batch_cols call 1");
        assert!(fuel1 > 0);
        assert_eq!(engine.instance_pool().idle_instances(), 1);

        // Second call reuses warm pooled instance with zero cross-call leakage.
        let (out2, _fuel2) = engine
            .call_core_batch_cols(
                &artifact.bytes,
                "risk_adjusted_notional_batch_cols",
                &[
                    CoreColumnSlice::F64(&notionals),
                    CoreColumnSlice::I64(&tiers),
                    CoreColumnSlice::F64(&spreads),
                ],
                CoreBatchReturn::F64,
                budget,
            )
            .expect("batch_cols call 2");
        assert_eq!(out1, out2);
        assert_eq!(engine.instance_pool().idle_instances(), 1);

        let CoreBatchOutput::F64(vals) = out1 else {
            panic!("expected F64 batch output");
        };
        assert_eq!(vals.len(), 4);
        // Differential check against eval oracle for every row
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        for i in 0..4 {
            let eval_out = eval_module_function(
                "RiskAdjusted",
                src,
                "risk_adjusted_notional",
                &[
                    ScriptValue::F64(notionals[i]),
                    ScriptValue::I64(tiers[i]),
                    ScriptValue::F64(spreads[i]),
                ],
                CapabilityProfile::Pure,
                &host,
                &ctx,
                budget,
            )
            .expect("eval oracle");
            let ScriptValue::F64(expected) = eval_out.value else {
                panic!("expected F64 from eval");
            };
            assert!(
                (vals[i] - expected).abs() < 1e-6,
                "row {i}: wasm={} != eval={}",
                vals[i],
                expected
            );
        }
    }

    #[test]
    fn wasip2_component_marshals_typed_roc_records_and_lists_end_to_end() {
        let src = r"
module [map_portfolio_split, merge_portfolio_state]

TradeRow : {
    tier : I64,
    notional : F64,
}

PortfolioState : {
    gross_notional : F64,
    risk_adj_notional : F64,
    trade_count : I64,
}

map_portfolio_split : List(TradeRow) -> PortfolioState
map_portfolio_split = |rows| {
    var $gross = 0.0
    var $risk_adj = 0.0
    var $count = 0
    for r in rows {
        haircut = if r.tier <= 2 { 0.04 } else { 0.15 }
        $gross = $gross + r.notional
        $risk_adj = $risk_adj + (r.notional * (1.0 - haircut))
        $count = $count + 1
    }
    { gross_notional: $gross, risk_adj_notional: $risk_adj, trade_count: $count }
}

merge_portfolio_state : PortfolioState, PortfolioState -> PortfolioState
merge_portfolio_state = |a, b| {
    gross_notional: a.gross_notional + b.gross_notional,
    risk_adj_notional: a.risk_adj_notional + b.risk_adj_notional,
    trade_count: a.trade_count + b.trade_count,
}
";
        let cfg = ProjectConfig::default();
        let pipeline = ScriptPipeline::from_source("PortfolioWasiP2", src)
            .verify(&cfg, Int64Mode::Number)
            .expect("verify")
            .authorize(CapabilityProfile::Pure)
            .expect("authorize");

        let artifact =
            compile_wasm(&pipeline, &cfg, WasmCompileMode::RustWasiP2).expect("compile wasip2");
        assert!(artifact.is_component, "expected WASI P2 component binary");

        let engine = WasmScriptEngine::new().expect("engine");
        let budget = EvalBudget {
            max_steps: 20_000_000,
            max_memory_bytes: 32 * 1024 * 1024,
            ..EvalBudget::pure_default()
        };

        let split1 = ScriptValue::from_json(&serde_json::json!([
            {"tier": 1, "notional": 1000.0},
            {"tier": 3, "notional": 2000.0},
        ]));
        let split2 = ScriptValue::from_json(&serde_json::json!([
            {"tier": 2, "notional": 500.0},
        ]));

        let out1 = engine
            .call_component_json(&artifact.bytes, "map_portfolio_split", &[split1], budget)
            .expect("map_portfolio_split 1");
        let out2 = engine
            .call_component_json(&artifact.bytes, "map_portfolio_split", &[split2], budget)
            .expect("map_portfolio_split 2");
        let merged = engine
            .call_component_json(
                &artifact.bytes,
                "merge_portfolio_state",
                &[out1.value, out2.value],
                budget,
            )
            .expect("merge_portfolio_state");

        let j = merged.value.to_json();
        assert_eq!(j["trade_count"], 3);
        assert!((j["gross_notional"].as_f64().unwrap() - 3500.0).abs() < 1e-6);
        // 1000*0.96 + 2000*0.85 + 500*0.96 = 960 + 1700 + 480 = 3140.0
        assert!((j["risk_adj_notional"].as_f64().unwrap() - 3140.0).abs() < 1e-6);
    }
}
