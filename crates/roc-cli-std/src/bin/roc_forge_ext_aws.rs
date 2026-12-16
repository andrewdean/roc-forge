//! Opt-in `roc-forge-ext-aws` NDJSON stdio plugin binary.
//!
//! Install via:
//!   `roc-forge ext install crates/roc-cli-std --features script-host,aws --bin roc-forge-ext-aws`
//! Opt in per script via:
//!   `roc-forge run --ext=aws script.roc` or `[extensions] enabled = ["aws"]` in `roc-forge.toml`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::aws_ext::AwsExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&AwsExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-aws error: {err}");
            ExitCode::FAILURE
        }
    }
}
