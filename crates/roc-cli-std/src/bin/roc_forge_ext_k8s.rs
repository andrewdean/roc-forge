//! Opt-in `roc-forge-ext-k8s` NDJSON stdio plugin binary.
//!
//! Install once via `cargo install --path crates/roc-cli-std --features script-host,k8s --bin roc-forge-ext-k8s --force`,
//! then opt in per script with `roc-forge run --ext=k8s script.roc` or `[extensions] enabled = ["k8s"]`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::k8s_ext::K8sExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&K8sExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-k8s error: {err}");
            ExitCode::FAILURE
        }
    }
}
