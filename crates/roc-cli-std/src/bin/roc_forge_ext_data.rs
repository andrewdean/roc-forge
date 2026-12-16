//! Opt-in `roc-forge-ext-data` NDJSON stdio plugin binary exposing `DataGen.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::data_ext::DataGenExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&DataGenExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-data error: {err}");
            ExitCode::FAILURE
        }
    }
}
