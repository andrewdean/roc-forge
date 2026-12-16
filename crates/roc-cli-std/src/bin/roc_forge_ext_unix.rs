//! Opt-in `roc-forge-ext-unix` NDJSON stdio plugin binary exposing `Unix.*` POSIX/nix primitives.
//!
//! Install once via `cargo install --path crates/roc-cli-std --features script-host --bin roc-forge-ext-unix --force`,
//! then enable globally with `roc-forge ext enable unix` or per invocation with `--ext=unix`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::script_host::serve_extension_stdio;
use roc_cli_std::unix_ext::UnixExtension;

fn main() -> ExitCode {
    match serve_extension_stdio(&UnixExtension::new()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-unix error: {err}");
            ExitCode::FAILURE
        }
    }
}
