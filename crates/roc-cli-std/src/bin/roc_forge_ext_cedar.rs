//! Opt-in `roc-forge-ext-cedar` NDJSON stdio plugin binary exposing `Cedar.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::cedar_ext::CedarExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&CedarExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-cedar error: {err}");
            ExitCode::FAILURE
        }
    }
}
