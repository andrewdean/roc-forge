#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::oci_ext::OciExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&OciExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-oci error: {err}");
            ExitCode::FAILURE
        }
    }
}
