#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::iac_ext::IacExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&IacExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-iac error: {err}");
            ExitCode::FAILURE
        }
    }
}
