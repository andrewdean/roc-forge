//! Embedded pure-Roc `basic-cli` compatibility shim layer.
//!
//! Lets Roc 0.1.0 scripts written against `roc-lang/basic-cli` (`pf.Stdout`, `pf.Stderr`,
//! `pf.Stdin`, `pf.Arg`, `pf.Env`, `pf.File`, `pf.Dir`, `pf.Path`, `pf.Cmd`, `pf.Http`,
//! `pf.Sleep`, `pf.Utc`, `pf.Url`) execute directly on `roc-forge` with zero Rust boilerplate:
//! every shim is ordinary `.roc` code calling `host.*` primitives from `roc-cli-std`.

use roc_forge_eval::ModuleLoader;
use roc_forge_script::ScriptError;

const MOD_STDOUT: &str = include_str!("basic_cli/Stdout.roc");
const MOD_STDERR: &str = include_str!("basic_cli/Stderr.roc");
const MOD_STDIN: &str = include_str!("basic_cli/Stdin.roc");
const MOD_ARG: &str = include_str!("basic_cli/Arg.roc");
const MOD_ENV: &str = include_str!("basic_cli/Env.roc");
const MOD_FILE: &str = include_str!("basic_cli/File.roc");
const MOD_DIR: &str = include_str!("basic_cli/Dir.roc");
const MOD_PATH: &str = include_str!("basic_cli/Path.roc");
const MOD_CMD: &str = include_str!("basic_cli/Cmd.roc");
const MOD_HTTP: &str = include_str!("basic_cli/Http.roc");
const MOD_SLEEP: &str = include_str!("basic_cli/Sleep.roc");
const MOD_UTC: &str = include_str!("basic_cli/Utc.roc");
const MOD_URL: &str = include_str!("basic_cli/Url.roc");

/// Looks up one of the 13 embedded pure-Roc `basic-cli` shim modules by name.
pub fn lookup_basic_cli_module(module_name: &str) -> Option<&'static str> {
    match module_name {
        "Stdout" => Some(MOD_STDOUT),
        "Stderr" => Some(MOD_STDERR),
        "Stdin" => Some(MOD_STDIN),
        "Arg" => Some(MOD_ARG),
        "Env" => Some(MOD_ENV),
        "File" => Some(MOD_FILE),
        "Dir" => Some(MOD_DIR),
        "Path" => Some(MOD_PATH),
        "Cmd" => Some(MOD_CMD),
        "Http" => Some(MOD_HTTP),
        "Sleep" => Some(MOD_SLEEP),
        "Utc" => Some(MOD_UTC),
        "Url" => Some(MOD_URL),
        _ => None,
    }
}

/// Inspects a Roc script's `app [...] { <alias>: platform "<spec>" }` header to determine which
/// package alias should route to the embedded `basic-cli` shims.
///
/// - If `<spec>` mentions `basic-cli`, returns `Some(<alias>)` regardless of the alias name.
/// - If `<spec>` explicitly binds `pf` to `roc-cli-std` or `roc-ops-std`, returns `None` so
///   native `roc-cli-std` host modules are used directly.
/// - Otherwise defaults to `Some("pf")` so `import pf.Stdout` / `import pf.File` works cleanly
///   even in snippet/headerless scripts.
pub fn detect_basic_cli_alias(source: &str) -> Option<String> {
    if let Some((alias, spec)) = extract_platform_header(source) {
        let lower_spec = spec.to_ascii_lowercase();
        if lower_spec.contains("basic-cli") || lower_spec.contains("basic_cli") {
            return Some(alias);
        }
        if lower_spec.contains("roc-cli-std") || lower_spec.contains("roc-ops-std") {
            return if alias == "pf" {
                None
            } else {
                Some("pf".to_owned())
            };
        }
        // Standard Roc tutorial header `app [main!] { pf: platform "..." }`
        return Some(alias);
    }
    Some("pf".to_owned())
}

fn extract_platform_header(source: &str) -> Option<(String, String)> {
    let app_idx = source.find("app ")?;
    let after_app = &source[app_idx..];
    let brace_open = after_app.find('{')?;
    let after_open = &after_app[brace_open + 1..];
    let brace_close = after_open.find('}')?;
    let body = &after_open[..brace_close];

    let plat_idx = body.find("platform ")?;
    let before_plat = body[..plat_idx].trim();
    let alias_part = before_plat.strip_suffix(':')?.trim();
    let alias = alias_part
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()?
        .trim();
    if alias.is_empty() {
        return None;
    }

    let after_plat = body[plat_idx + "platform ".len()..].trim();
    let first_quote = after_plat.find('"')?;
    let rest = &after_plat[first_quote + 1..];
    let end_quote = rest.find('"')?;
    let spec = &rest[..end_quote];
    Some((alias.to_owned(), spec.to_owned()))
}

/// Standalone [`ModuleLoader`] resolving embedded `basic-cli` package shims for a given alias.
#[derive(Debug, Clone)]
pub struct BasicCliModuleLoader {
    alias: Option<String>,
}

impl BasicCliModuleLoader {
    /// Creates a `BasicCliModuleLoader` configured from `source`'s `app` header.
    pub fn for_source(source: &str) -> Self {
        Self {
            alias: detect_basic_cli_alias(source),
        }
    }
}

impl ModuleLoader for BasicCliModuleLoader {
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError> {
        Err(ScriptError::UndefinedSymbol {
            name: format!("module `{import_path}`"),
        })
    }

    fn load_package_source(&self, package: &str, module: &str) -> Option<String> {
        if self.alias.as_deref() == Some(package) {
            lookup_basic_cli_module(module).map(str::to_owned)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_host::{CliHostPolicy, run_roc_cli_script};
    use roc_forge_script::EvalBudget;
    use std::sync::{Arc, Mutex};

    #[test]
    fn detects_basic_cli_platform_alias_including_custom_names() {
        assert_eq!(
            detect_basic_cli_alias(
                r#"app [main!] { cli: platform "https://github.com/roc-lang/basic-cli/releases/download/0.19.0/tar.br" }"#
            ),
            Some("cli".to_owned())
        );
        assert_eq!(
            detect_basic_cli_alias(r#"app [main!] { ops: platform "roc-ops-std" }"#),
            Some("pf".to_owned())
        );
        assert_eq!(
            detect_basic_cli_alias(r#"app [main!] { pf: platform "roc-cli-std" }"#),
            None
        );
    }

    #[test]
    fn executes_real_basic_cli_script_with_pure_roc_shims() {
        let tmp = std::env::temp_dir().join(format!("roc-basic-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let tmp_str = tmp.to_string_lossy().into_owned();

        let src = format!(
            r#"
app [main!] {{ pf: platform "https://github.com/roc-lang/basic-cli/releases/download/0.19.0/basic-cli.tar.br" }}

import pf.Stdout
import pf.Arg
import pf.Dir
import pf.File
import pf.Path
import pf.Cmd
import pf.Utc
import pf.Url

main! = |args| {{
    _ = Dir.create_all!("{tmp_str}")?
    file_path = Path.from_str("{tmp_str}/greeting.txt")
    _ = File.write_utf8!("hello basic-cli", file_path)?
    content = File.read_utf8!(file_path)?
    is_f = Path.is_file!(file_path)?
    renamed = Path.with_extension(file_path, "md")

    out = Cmd.new("printf") -> Cmd.arg("from-cmd") -> Cmd.exec_output!()?
    iso = Utc.to_iso_8601(Utc.from_millis_since_epoch(1735689600000))
    url = Url.from_str("https://example.com/api") -> Url.append("v1") -> Url.append_param("q", "roc")
    arg_list = Arg.list!({{}})

    _ = Dir.delete_all!("{tmp_str}")?

    if content == "hello basic-cli"
        and is_f
        and Path.display(renamed) == "{tmp_str}/greeting.md"
        and out.stdout_utf8 == "from-cmd"
        and iso == "2025-01-01T00:00:00.000Z"
        and Url.to_str(url) == "https://example.com/api/v1?q=roc"
        and arg_list == args
        and args.len() == 2
    {{
        _ = Stdout.line!("basic-cli OK")?
        Ok({{}})
    }} else {{
        Err(Exit(9, "assertion failed"))
    }}
}}
"#
        );

        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let loader = BasicCliModuleLoader::for_source(&src);
        let code = run_roc_cli_script(
            "BasicCliDemo",
            &src,
            &["one".to_owned(), "two".to_owned()],
            CliHostPolicy::with_capture(Arc::clone(&stdout_buf), Arc::clone(&stderr_buf)),
            EvalBudget::cli_default(),
            Some(&loader),
        )
        .expect("basic-cli script executes cleanly");
        assert_eq!(code, 0);
        assert!(!tmp.exists());
    }
}
