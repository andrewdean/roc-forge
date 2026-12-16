//! Opt-in `roc-forge-ext-sqlite` NDJSON stdio plugin binary exposing `Sqlite.*` + Arrow IPC bridge.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::script_host::serve_extension_stdio;
use roc_cli_std::sqlite_ext::SqliteExtension;

fn main() -> ExitCode {
    match serve_extension_stdio(&SqliteExtension::new()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-sqlite error: {err}");
            ExitCode::FAILURE
        }
    }
}
