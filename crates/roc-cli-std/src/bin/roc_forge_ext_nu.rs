//! Opt-in `roc-forge-ext-nu` NDJSON stdio plugin binary exposing `Nu.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::nu_ext::NuExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&NuExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-nu error: {err}");
            ExitCode::FAILURE
        }
    }
}
