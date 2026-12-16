//! Criterion 0.7 benchmarks for `roc-cli-std` Arrow 58 `DataGen` synthesis, profiling,
//! time-series generation, and `roc-forge-eval` pure Roc evaluation.
#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use roc_cli_std::datagen;
use roc_cli_std::datagen_advanced::{
    RegimeShift, TimeSeriesSpec, generate_timeseries_batches, profile_batches,
};
use roc_forge_eval::{EvalBudget, Evaluator};
use roc_forge_hir::ProjectConfig;
use roc_forge_script::{CapabilityProfile, HostRegistry, ScriptContext, ScriptPipeline};

fn bench_datagen(c: &mut Criterion) {
    let specs: Vec<(String, String)> = vec![
        ("trade_id".into(), "seq_id:TRD-".into()),
        ("desk".into(), "weighted_cat:Rates=55|Credit=30|FX=15".into()),
        ("spread_bps".into(), "normal:12.5:3.2".into()),
        ("notional".into(), "lognormal:10.0:1.1".into()),
        ("lei".into(), "nullable:5:utf8:LEI".into()),
    ];

    c.bench_function("datagen_10k_rows", |b| {
        b.iter(|| {
            let res = datagen::generate_batches(10_000, 5_000, 42, specs.clone())
                .expect("generate_batches");
            black_box(res.1.len())
        });
    });

    let (schema, batches) =
        datagen::generate_batches(2_000, 2_000, 42, specs).expect("seed 2k");
    c.bench_function("datagen_profile_2k", |b| {
        b.iter(|| {
            let prof = profile_batches(&schema, &batches).expect("profile");
            black_box(prof.len())
        });
    });

    let ts_spec = TimeSeriesSpec {
        series: vec!["AAPL".into(), "MSFT".into()],
        start_ms: 1_735_689_600_000,
        step_ms: 60_000,
        points: 250,
        seed: 9,
        base_value: 200.0,
        drift: 0.03,
        volatility: 0.6,
        seasonality_amp: 2.0,
        seasonality_period: 60.0,
        regimes: vec![RegimeShift {
            at_step: 125,
            drift_delta: -0.1,
            vol_mult: 2.5,
            level_shift: -15.0,
        }],
        anomaly_rate: 0.03,
    };
    c.bench_function("datagen_timeseries_500", |b| {
        b.iter(|| {
            let out = generate_timeseries_batches(&ts_spec).expect("timeseries");
            black_box(out.1.len())
        });
    });
}

fn bench_roc_eval(c: &mut Criterion) {
    let src = "module [__bench]\n__bench = || List.fold([1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20], 0, |acc, x| acc + x)\n";
    let cfg = ProjectConfig::default();
    let pipeline = ScriptPipeline::from_source("<bench>", src)
        .verify(&cfg, cfg.int64)
        .expect("verify")
        .authorize(CapabilityProfile::Pure)
        .expect("authorize");
    let host = HostRegistry::empty();
    let ctx = ScriptContext::default();
    let mut eval = Evaluator::new(&host, &ctx, EvalBudget::cli_default());
    let env = eval.load_module(&pipeline).expect("load");

    c.bench_function("eval_roc_fold_20", |b| {
        b.iter(|| {
            let out = eval.call_function(&env, "__bench", &[]).expect("eval");
            black_box(out.value)
        });
    });
}

criterion_group!(benches, bench_datagen, bench_roc_eval);
criterion_main!(benches);
