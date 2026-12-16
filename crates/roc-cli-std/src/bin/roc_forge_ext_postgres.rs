//! Opt-in `roc-forge-ext-postgres` NDJSON stdio plugin binary exposing `Pg.*` + Arrow IPC bridge.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::postgres_ext::PostgresExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&PostgresExtension::new()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-postgres error: {err}");
            ExitCode::FAILURE
        }
    }
}
