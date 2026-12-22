#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::helm_ext::HelmExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&HelmExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-helm error: {err}");
            ExitCode::FAILURE
        }
    }
}
