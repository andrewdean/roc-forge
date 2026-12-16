//! Opt-in `roc-forge-ext-nix` NDJSON stdio plugin binary exposing `Nix.*` (Nix flakes / store / eval).
//!
//! NOT loaded by default. Install once via
//! `cargo install --path crates/roc-cli-std --features script-host --bin roc-forge-ext-nix --force`,
//! then opt in per script with `--ext=nix` or persistently via `roc-forge ext enable nix`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::nix_ext::NixExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&NixExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-nix error: {err}");
            ExitCode::FAILURE
        }
    }
}
