//! Opt-in `roc-forge-ext-qdrant` NDJSON stdio plugin binary exposing `Qdrant.*`.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::qdrant_ext::QdrantExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&QdrantExtension) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-qdrant error: {err}");
            ExitCode::FAILURE
        }
    }
}
