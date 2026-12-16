//! Opt-in `roc-forge-ext-perf` NDJSON stdio plugin binary exposing `Perf.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::perf_ext::PerfExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&PerfExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-perf error: {err}");
            ExitCode::FAILURE
        }
    }
}
