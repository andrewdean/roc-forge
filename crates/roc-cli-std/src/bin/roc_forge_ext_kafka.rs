//! Opt-in `roc-forge-ext-kafka` NDJSON stdio plugin binary exposing `Kafka.*` (pure-Rust rskafka).
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_cli_std::kafka_ext::KafkaExtension;
use roc_cli_std::script_host::serve_extension_stdio;

fn main() -> ExitCode {
    match serve_extension_stdio(&KafkaExtension::new()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("roc-forge-ext-kafka error: {err}");
            ExitCode::FAILURE
        }
    }
}
