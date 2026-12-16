//! Functional test suite runner with filtering, timing, and formatted summaries.

use std::time::Instant;

use crate::term;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub total_ms: u64,
    pub failures: Vec<(String, String)>,
}

pub type SuiteSummary = Summary;

pub fn empty_summary(_unit: ()) -> Summary {
    Summary {
        passed: 0,
        failed: 0,
        skipped: 0,
        total_ms: 0,
        failures: Vec::new(),
    }
}

pub fn run_case<F>(name: String, filter: String, body: F, mut summary: Summary) -> Summary
where
    F: FnOnce(()) -> Result<(), String>,
{
    if !filter.is_empty() && !name.to_ascii_lowercase().contains(&filter.to_ascii_lowercase()) {
        summary.skipped += 1;
        return summary;
    }
    let t0 = Instant::now();
    let res = body(());
    let elapsed_ms = u64::try_from(t0.elapsed().as_millis()).unwrap_or(0);
    summary.total_ms += elapsed_ms;
    match res {
        Ok(()) => {
            summary.passed += 1;
            println!("  [PASS] {name} ({elapsed_ms} ms)");
        }
        Err(err) => {
            summary.failed += 1;
            eprintln!("  [FAIL] {name} ({elapsed_ms} ms): {err}");
            summary.failures.push((name, err));
        }
    }
    summary
}

pub fn finish(suite_name: String, summary: Summary) -> Result<(), String> {
    if summary.failed == 0 {
        term::step(format!(
            "{suite_name} PASSED: {} passed, {} skipped ({} ms)",
            summary.passed, summary.skipped, summary.total_ms
        ));
        Ok(())
    } else {
        term::fail(format!(
            "{suite_name} FAILED: {} passed, {} failed, {} skipped ({} ms)",
            summary.passed, summary.failed, summary.skipped, summary.total_ms
        ));
        Err(format!("{} test case(s) failed", summary.failed))
    }
}
