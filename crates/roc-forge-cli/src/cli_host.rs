//! Built-in CLI scripting host delegating cleanly to `roc-cli-std::script_host`.
//!
//! Exposes the full portable `roc-cli-std` + CLI surface (`Term`, `Stdout`, `Stderr`, `Args`,
//! `Assert`, `Bench`, `Env`, `Fs`, `Hash`, `Http`, `Json`, `JsonDoc`, `Net`, `Par`, `Path`,
//! `Posix`, `Proc`, `Regex`, `Supervisor`, `Sys`, `Temp`, `Test`, `Time`, `Wire`, `Ws`) with
//! zero code duplication between interpreted Roc scripts and transpiled Rust CLIs.

use roc_cli_std::script_host::{CliHostPolicy, register_cli_host};
use roc_forge_script::HostRegistry;

pub use roc_cli_std::script_host::BUILTIN_CLI_MODULES;

/// Builds the full built-in CLI scripting host seeded with `run_args`.
pub fn build_cli_host(run_args: Vec<String>) -> HostRegistry {
    let mut reg = HostRegistry::empty();
    register_cli_host(&mut reg, CliHostPolicy::with_argv(run_args));
    reg
}

#[cfg(test)]
mod tests {
    use super::*;
    use roc_forge_script::{ScriptContext, ScriptValue};

    #[test]
    fn built_in_host_exposes_proc_pipe_sys_time_json_and_roc_cli_std_modules() {
        let host = build_cli_host(vec!["--flag=1".to_owned(), "pos".to_owned()]);
        let ctx = ScriptContext::default();

        let os = host.invoke(&ctx, "Sys", "os", &[]).expect("Sys.os");
        assert!(!os.as_str().unwrap_or("").is_empty());

        let piped = host
            .invoke(
                &ctx,
                "Proc",
                "pipe",
                &[ScriptValue::list(vec![
                    ScriptValue::list(vec![
                        ScriptValue::str("printf"),
                        ScriptValue::str("b\na\nc\n"),
                    ]),
                    ScriptValue::list(vec![ScriptValue::str("sort")]),
                ])],
            )
            .expect("Proc.pipe");
        let ScriptValue::Tag { name, payload } = piped else {
            panic!("expected Ok from Proc.pipe");
        };
        assert_eq!(name.as_ref(), "Ok");
        let rec = payload[0].as_record().expect("record");
        assert_eq!(
            rec.get("stdout").and_then(ScriptValue::as_str),
            Some("a\nb\nc\n")
        );

        let parsed_args = host
            .invoke(
                &ctx,
                "Args",
                "parse",
                &[ScriptValue::list(vec![
                    ScriptValue::str("--keda-dir=deploy/k8s/keda"),
                    ScriptValue::str("--help"),
                ])],
            )
            .expect("Args.parse");
        let opt = host
            .invoke(
                &ctx,
                "Args",
                "get_opt_or",
                &[
                    parsed_args,
                    ScriptValue::str("keda-dir"),
                    ScriptValue::str("fallback"),
                ],
            )
            .expect("Args.get_opt_or");
        assert_eq!(opt.as_str(), Some("deploy/k8s/keda"));
    }
}
