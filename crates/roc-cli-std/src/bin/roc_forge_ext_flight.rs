//! Opt-in `roc-forge-ext-flight` NDJSON stdio plugin binary exposing `Flight.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::flight_ext::FlightExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    let ext = FlightExtension::new();
    match serve_extension_stdio(&ext) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-flight error: {err}");
            ExitCode::FAILURE
        }
    }
}
