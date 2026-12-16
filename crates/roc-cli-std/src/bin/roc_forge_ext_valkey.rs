//! Opt-in `roc-forge-ext-valkey` NDJSON stdio plugin binary exposing `Valkey.*` and `Redis.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::script_host::serve_extension_stdio;
use roc_cli_std::valkey_ext::ValkeyExtension;

fn main() -> ExitCode {
    match serve_extension_stdio(&ValkeyExtension::new()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-valkey error: {err}");
            ExitCode::FAILURE
        }
    }
}
