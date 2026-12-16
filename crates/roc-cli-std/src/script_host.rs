//! Capability-bounded `roc-forge-script` host bindings for `roc-cli-std`.
//!
//! Enables instant (`< 5 ms`) execution of ALL `roc-cli-std` Roc 0.1.0 scripts via
//! `roc-forge-eval` without transpiling to Rust — while keeping `roc-forge build --emit=rs`
//! available whenever you want a compiled native binary.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::UNIX_EPOCH;

use nix::fcntl::Flock;
use roc_forge_eval::{Evaluator, ModuleLoader};
use roc_forge_script::{
    CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError, ScriptPipeline,
    ScriptValue, sha256_hex as script_sha256_hex,
};
pub use roc_forge_script::serve_extension_stdio;

use crate::{
    args, assert as cli_assert, csv_doc, datetime, env as cli_env, fs as cli_fs, hash, json_doc,
    par, path as cli_path, posix, proc as cli_proc, regex, term, test_runner, wire, yaml,
};

#[cfg(feature = "http")]
use crate::{bench, http, net, supervisor, ws};

/// Built-in CLI host modules automatically imported in `roc-forge eval` and `roc-forge repl`.
pub const BUILTIN_CLI_MODULES: &[&str] = &[
    "Term",
    "Stdout",
    "Stderr",
    "Stdin",
    "Args",
    "Assert",
    "Bench",
    "Csv",
    "DateTime",
    "Env",
    "Fs",
    "Hash",
    "Http",
    "Json",
    "JsonDoc",
    "Net",
    "Par",
    "Path",
    "Posix",
    "Proc",
    "Regex",
    "Supervisor",
    "Sys",
    "Temp",
    "Test",
    "Time",
    "Wire",
    "Ws",
    "Yaml",
];

/// Capability policy governing what a `roc-cli-std` script host may access.
#[derive(Debug, Clone, Default)]
pub struct CliHostPolicy {
    /// Optional directory allowlist for `Fs.*` reads/writes (`None` = unrestricted CLI mode).
    pub allowed_fs_roots: Option<Vec<PathBuf>>,
    /// Optional stdout sink capturing `Term.println!` lines (defaults to real process stdout).
    pub stdout_capture: Option<Arc<Mutex<Vec<String>>>>,
    /// Optional stderr sink capturing `Term.eprintln!` / `Term.fail!` lines.
    pub stderr_capture: Option<Arc<Mutex<Vec<String>>>>,
    /// Explicit argv passed to `Args.all`.
    pub argv: Vec<String>,
}

impl CliHostPolicy {
    /// Creates an unrestricted local CLI policy writing to real stdout/stderr.
    pub fn unrestricted() -> Self {
        Self::default()
    }

    /// Creates an unrestricted local CLI policy seeded with `argv`.
    pub fn with_argv(argv: Vec<String>) -> Self {
        Self {
            argv,
            ..Self::default()
        }
    }

    /// Creates a policy with captured stdout/stderr buffers (ideal for embedding and tests).
    pub fn with_capture(
        stdout: Arc<Mutex<Vec<String>>>,
        stderr: Arc<Mutex<Vec<String>>>,
    ) -> Self {
        Self {
            allowed_fs_roots: None,
            stdout_capture: Some(stdout),
            stderr_capture: Some(stderr),
            argv: Vec::new(),
        }
    }

    fn check_fs_path(&self, raw_path: &str) -> Result<(), ScriptError> {
        let Some(roots) = &self.allowed_fs_roots else {
            return Ok(());
        };
        let target = Path::new(raw_path);
        let permitted = roots.iter().any(|root| target.starts_with(root));
        if permitted {
            Ok(())
        } else {
            Err(ScriptError::CapabilityDenied {
                module: "Fs".to_owned(),
                reason: format!("path `{raw_path}` is outside allowed_fs_roots"),
            })
        }
    }
}

/// Registers the full `roc-cli-std` scripting host (`Args`, `Assert`, `Bench`, `Env`, `Fs`,
/// `Hash`, `Http`, `Json`, `JsonDoc`, `Net`, `Par`, `Path`, `Posix`, `Proc`, `Regex`, `Stdout`,
/// `Stderr`, `Supervisor`, `Sys`, `Temp`, `Term`, `Test`, `Time`, `Wire`, `Ws`) onto a
/// [`HostRegistry`].
pub fn register_cli_host(reg: &mut HostRegistry, policy: CliHostPolicy) {
    register_term_and_stdio(reg, &policy);
    register_args(reg, &policy);
    register_assert(reg);
    register_csv_and_yaml(reg);
    register_datetime(reg);
    register_env(reg);
    register_fs(reg, &policy);
    register_hash(reg);
    register_json_and_jsondoc(reg);
    register_par_and_path(reg);
    register_posix(reg);
    register_proc(reg);
    register_regex_and_wire(reg);
    register_sys_and_time(reg);
    register_temp(reg);
    register_test_runner(reg);

    #[cfg(feature = "http")]
    {
        register_http(reg);
        register_bench(reg);
        register_net(reg);
        register_ws(reg);
        register_supervisor(reg);
    }

    #[cfg(feature = "cedar")]
    {
        let _ = crate::cedar_ext::CedarExtension.register_into_unchecked(reg);
    }
}

#[cfg(feature = "cedar")]
trait ExtHelper {
    fn register_into_unchecked(&self, reg: &mut HostRegistry) -> Result<(), ScriptError>;
}

#[cfg(feature = "cedar")]
impl ExtHelper for crate::cedar_ext::CedarExtension {
    fn register_into_unchecked(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        use roc_forge_script::ScriptExtension as _;
        self.register(reg)
    }
}

fn register_term_and_stdio(reg: &mut HostRegistry, policy: &CliHostPolicy) {
    let stdout_cap = policy.stdout_capture.clone();
    reg.register("Term", "println", move |_ctx, vals| {
        let line = vals.first().map_or_else(String::new, sv_to_string);
        if let Some(buf) = &stdout_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(line);
            }
        } else {
            term::println(line);
        }
        Ok(ScriptValue::Unit)
    });

    let print_cap = policy.stdout_capture.clone();
    reg.register("Term", "print", move |_ctx, vals| {
        let text = vals.first().map_or_else(String::new, sv_to_string);
        if let Some(buf) = &print_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(text);
            }
        } else {
            print!("{text}");
            let _ = io::stdout().flush();
        }
        Ok(ScriptValue::Unit)
    });

    let stdout_raw_cap = policy.stdout_capture.clone();
    reg.register("Term", "stdout", move |_ctx, vals| {
        let text = vals.first().map_or_else(String::new, sv_to_string);
        if let Some(buf) = &stdout_raw_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(text);
            }
        } else {
            term::stdout(text);
            let _ = io::stdout().flush();
        }
        Ok(ScriptValue::Unit)
    });

    let stderr_cap = policy.stderr_capture.clone();
    reg.register("Term", "eprintln", move |_ctx, vals| {
        let line = vals.first().map_or_else(String::new, sv_to_string);
        if let Some(buf) = &stderr_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(line);
            }
        } else {
            term::eprintln(line);
        }
        Ok(ScriptValue::Unit)
    });

    let step_cap = policy.stdout_capture.clone();
    reg.register("Term", "step", move |_ctx, vals| {
        let line = vals.first().map_or_else(String::new, sv_to_string);
        if let Some(buf) = &step_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(format!("==> {line}"));
            }
        } else {
            term::step(line);
        }
        Ok(ScriptValue::Unit)
    });

    let fail_cap = policy.stderr_capture.clone();
    reg.register("Term", "fail", move |_ctx, vals| {
        let line = vals.first().map_or_else(String::new, sv_to_string);
        if let Some(buf) = &fail_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(format!("error: {line}"));
            }
        } else {
            term::fail(line);
        }
        Ok(ScriptValue::Unit)
    });

    reg.register("Term", "is_tty", |_ctx, _vals| {
        Ok(ScriptValue::Bool(posix::isatty_stdout(())))
    });
    reg.register("Term", "now_ms", |_ctx, _vals| {
        Ok(ScriptValue::U64(term::now_ms(())))
    });
    reg.register("Term", "sleep_ms", |_ctx, vals| {
        term::sleep_ms(arg_u64(vals, 0));
        Ok(ScriptValue::Unit)
    });
    reg.register("Term", "format_table", |_ctx, vals| {
        let rendered = vals
            .first()
            .map_or_else(|| "(empty table)".to_owned(), format_script_value_table);
        Ok(ScriptValue::str(rendered))
    });
    let table_cap = policy.stdout_capture.clone();
    reg.register("Term", "table", move |_ctx, vals| {
        let rendered = vals
            .first()
            .map_or_else(|| "(empty table)".to_owned(), format_script_value_table);
        if let Some(buf) = &table_cap {
            if let Ok(mut guard) = buf.lock() {
                guard.push(rendered);
            }
        } else {
            println!("{rendered}");
        }
        Ok(ScriptValue::Unit)
    });

    // Stdout / Stderr (Roc 0.1.0 basic-cli compatibility)
    reg.register("Stdout", "line", |_ctx, vals| {
        println!("{}", vals.first().map_or_else(String::new, sv_to_string));
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
    reg.register("Stdout", "write", |_ctx, vals| {
        print!("{}", vals.first().map_or_else(String::new, sv_to_string));
        let _ = io::stdout().flush();
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
    reg.register("Stderr", "line", |_ctx, vals| {
        eprintln!("{}", vals.first().map_or_else(String::new, sv_to_string));
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
    reg.register("Stderr", "write", |_ctx, vals| {
        eprint!("{}", vals.first().map_or_else(String::new, sv_to_string));
        let _ = io::stderr().flush();
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });

    // Stdin (Roc basic-cli compatibility)
    reg.register("Stdin", "line", |_ctx, _vals| {
        let mut buf = String::new();
        let stdin = io::stdin();
        match stdin.lock().read_line(&mut buf) {
            Ok(0) => Ok(ScriptValue::err(ScriptValue::tag("End", Vec::new()))),
            Ok(_) => {
                while buf.ends_with('\n') || buf.ends_with('\r') {
                    buf.pop();
                }
                Ok(ScriptValue::ok(ScriptValue::str(buf)))
            }
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Stdin", "bytes", |_ctx, _vals| {
        let mut buf = Vec::new();
        match io::stdin().read_to_end(&mut buf) {
            Ok(_) => Ok(ScriptValue::ok(ScriptValue::Bytes(Arc::from(buf)))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
}

fn register_args(reg: &mut HostRegistry, policy: &CliHostPolicy) {
    let argv_all = policy.argv.clone();
    reg.register("Args", "all", move |ctx, _vals| {
        let items = if ctx.argv.is_empty() {
            &argv_all
        } else {
            &ctx.argv
        };
        Ok(ScriptValue::list(
            items.iter().cloned().map(ScriptValue::str).collect(),
        ))
    });

    reg.register("Args", "parse", |ctx, vals| {
        let argv: Vec<String> = match vals.first() {
            Some(ScriptValue::List(items)) => items.iter().map(sv_to_string).collect(),
            _ => ctx.argv.clone(),
        };
        let parsed = args::parse(argv);
        let flags: Vec<ScriptValue> = parsed.flags.into_iter().map(ScriptValue::str).collect();
        let options: Vec<ScriptValue> = parsed
            .options
            .into_iter()
            .map(|(k, v)| ScriptValue::tuple(vec![ScriptValue::str(k), ScriptValue::str(v)]))
            .collect();
        let positionals: Vec<ScriptValue> = parsed
            .positionals
            .into_iter()
            .map(ScriptValue::str)
            .collect();
        Ok(record([
            ("flags", ScriptValue::list(flags)),
            ("options", ScriptValue::list(options)),
            ("positionals", ScriptValue::list(positionals)),
        ]))
    });

    reg.register("Args", "has_flag", |_ctx, vals| {
        let parsed = parse_arg_record(vals.first());
        Ok(ScriptValue::Bool(args::has_flag(parsed, arg_str(vals, 1))))
    });
    reg.register("Args", "has_any_flag", |_ctx, vals| {
        let parsed = parse_arg_record(vals.first());
        Ok(ScriptValue::Bool(args::has_any_flag(
            parsed,
            extract_str_list(vals.get(1)),
        )))
    });
    reg.register("Args", "unknown_flags", |_ctx, vals| {
        let parsed = parse_arg_record(vals.first());
        Ok(str_list(args::unknown_flags(
            parsed,
            extract_str_list(vals.get(1)),
        )))
    });
    reg.register("Args", "get_opt", |_ctx, vals| {
        let parsed = parse_arg_record(vals.first());
        Ok(res_to_sv(
            args::get_opt(parsed, arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("Args", "get_opt_or", |_ctx, vals| {
        let parsed = parse_arg_record(vals.first());
        Ok(ScriptValue::str(args::get_opt_or(
            parsed,
            arg_str(vals, 1),
            arg_str(vals, 2),
        )))
    });
}

fn register_assert(reg: &mut HostRegistry) {
    reg.register("Assert", "is_true", |_ctx, vals| {
        let cond = matches!(vals.first(), Some(ScriptValue::Bool(true)));
        Ok(res_unit(cli_assert::is_true(cond, arg_str(vals, 1))))
    });
    reg.register("Assert", "eq_str", |_ctx, vals| {
        Ok(res_unit(cli_assert::eq_str(
            arg_str(vals, 0),
            arg_str(vals, 1),
            arg_str(vals, 2),
        )))
    });
    reg.register("Assert", "eq_u64", |_ctx, vals| {
        Ok(res_unit(cli_assert::eq_u64(
            arg_u64(vals, 0),
            arg_u64(vals, 1),
            arg_str(vals, 2),
        )))
    });
    reg.register("Assert", "contains", |_ctx, vals| {
        Ok(res_unit(cli_assert::contains(
            arg_str(vals, 0),
            arg_str(vals, 1),
            arg_str(vals, 2),
        )))
    });
}

fn register_csv_and_yaml(reg: &mut HostRegistry) {
    // Yaml.*
    reg.register("Yaml", "parse", |_ctx, vals| {
        Ok(res_to_sv(
            yaml::parse(arg_str(vals, 0)).map(|v| ScriptValue::from_json(&v)),
        ))
    });
    reg.register("Yaml", "parse_all", |_ctx, vals| {
        Ok(res_to_sv(yaml::parse_all(arg_str(vals, 0)).map(|docs| {
            ScriptValue::list(docs.iter().map(ScriptValue::from_json).collect())
        })))
    });
    reg.register("Yaml", "stringify", |_ctx, vals| {
        let val = vals.first().unwrap_or(&ScriptValue::Unit).to_json();
        Ok(res_to_sv(yaml::stringify(&val).map(ScriptValue::str)))
    });

    // Csv.*
    reg.register("Csv", "parse", |_ctx, vals| {
        let raw = arg_str(vals, 0);
        Ok(res_to_sv(csv_doc::parse_records(&raw).map(|rows| {
            let list = rows
                .into_iter()
                .map(|m| {
                    let rec: BTreeMap<Arc<str>, ScriptValue> = m
                        .into_iter()
                        .map(|(k, v)| (Arc::from(k), ScriptValue::str(v)))
                        .collect();
                    ScriptValue::record(rec)
                })
                .collect();
            ScriptValue::list(list)
        })))
    });
    reg.register("Csv", "parse_rows", |_ctx, vals| {
        let raw = arg_str(vals, 0);
        Ok(res_to_sv(csv_doc::parse_rows(&raw).map(|rows| {
            ScriptValue::list(rows.into_iter().map(str_list).collect())
        })))
    });
    reg.register("Csv", "stringify", |_ctx, vals| {
        let rendered = vals
            .first()
            .map_or_else(String::new, stringify_script_value_csv);
        Ok(ScriptValue::str(rendered))
    });
}

fn register_datetime(reg: &mut HostRegistry) {
    reg.register("DateTime", "now_utc", |_ctx, _vals| {
        Ok(ScriptValue::str(datetime::now_utc(())))
    });
    reg.register("DateTime", "now_in", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::now_in(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "today", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::today(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "parse", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::parse(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "parse_fmt", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::parse_fmt(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "in_tz", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::in_tz(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "format", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::format(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "components", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::components(arg_str(vals, 0), arg_str(vals, 1)).map(|c| {
                record([
                    ("year", ScriptValue::I64(c.year)),
                    ("month", ScriptValue::U64(c.month)),
                    ("day", ScriptValue::U64(c.day)),
                    ("hour", ScriptValue::U64(c.hour)),
                    ("minute", ScriptValue::U64(c.minute)),
                    ("second", ScriptValue::U64(c.second)),
                    ("weekday", ScriptValue::str(c.weekday)),
                    ("weekday_num", ScriptValue::U64(c.weekday_num)),
                    ("day_of_year", ScriptValue::U64(c.day_of_year)),
                    ("quarter", ScriptValue::U64(c.quarter)),
                    ("is_leap_year", ScriptValue::Bool(c.is_leap_year)),
                    ("offset_secs", ScriptValue::I64(c.offset_secs)),
                    ("tz", ScriptValue::str(c.tz)),
                    ("iso", ScriptValue::str(c.iso)),
                ])
            }),
        ))
    });
    reg.register("DateTime", "add_days", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::add_days(arg_str(vals, 0), arg_i64(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "add_months", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::add_months(arg_str(vals, 0), arg_i64(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "add_years", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::add_years(arg_str(vals, 0), arg_i64(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "add_seconds", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::add_seconds(arg_str(vals, 0), arg_i64(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "diff_days", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::diff_days(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::I64),
        ))
    });
    reg.register("DateTime", "diff_seconds", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::diff_seconds(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::I64),
        ))
    });
    reg.register("DateTime", "start_of_month", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::start_of_month(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "end_of_month", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::end_of_month(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "start_of_quarter", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::start_of_quarter(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "end_of_quarter", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::end_of_quarter(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "is_weekend", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::is_weekend(arg_str(vals, 0)).map(ScriptValue::Bool),
        ))
    });
    reg.register("DateTime", "add_business_days", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::add_business_days(arg_str(vals, 0), arg_i64(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("DateTime", "days_in_month", |_ctx, vals| {
        Ok(res_to_sv(
            datetime::days_in_month(arg_i64(vals, 0), arg_i64(vals, 1)).map(ScriptValue::U64),
        ))
    });
    reg.register("DateTime", "is_leap_year", |_ctx, vals| {
        Ok(ScriptValue::Bool(datetime::is_leap_year(arg_i64(vals, 0))))
    });
}

fn format_script_value_table(val: &ScriptValue) -> String {
    match val {
        ScriptValue::List(items) if !items.is_empty() => {
            if let ScriptValue::Record(_) = &items[0] {
                let mut headers: Vec<String> = Vec::new();
                for item in items.iter() {
                    if let ScriptValue::Record(map) = item {
                        for k in map.keys() {
                            let ks = k.to_string();
                            if !headers.contains(&ks) {
                                headers.push(ks);
                            }
                        }
                    }
                }
                let rows: Vec<Vec<String>> = items
                    .iter()
                    .map(|item| match item {
                        ScriptValue::Record(map) => headers
                            .iter()
                            .map(|h| map.get(h.as_str()).map_or_else(String::new, sv_to_string))
                            .collect(),
                        other => vec![sv_to_string(other)],
                    })
                    .collect();
                term::format_box_table(&headers, &rows)
            } else {
                let headers = vec!["value".to_owned()];
                let rows: Vec<Vec<String>> = items.iter().map(|i| vec![sv_to_string(i)]).collect();
                term::format_box_table(&headers, &rows)
            }
        }
        ScriptValue::Record(map) => {
            let headers = vec!["key".to_owned(), "value".to_owned()];
            let rows: Vec<Vec<String>> = map
                .iter()
                .map(|(k, v)| vec![k.to_string(), sv_to_string(v)])
                .collect();
            term::format_box_table(&headers, &rows)
        }
        other => sv_to_string(other),
    }
}

fn stringify_script_value_csv(val: &ScriptValue) -> String {
    let ScriptValue::List(items) = val else {
        return String::new();
    };
    if items.is_empty() {
        return String::new();
    }
    if let ScriptValue::Record(_) = &items[0] {
        let mut headers: Vec<String> = Vec::new();
        for item in items.iter() {
            if let ScriptValue::Record(map) = item {
                for k in map.keys() {
                    let ks = k.to_string();
                    if !headers.contains(&ks) {
                        headers.push(ks);
                    }
                }
            }
        }
        let mut all_rows = Vec::with_capacity(items.len() + 1);
        all_rows.push(headers.clone());
        for item in items.iter() {
            if let ScriptValue::Record(map) = item {
                all_rows.push(
                    headers
                        .iter()
                        .map(|h| map.get(h.as_str()).map_or_else(String::new, sv_to_string))
                        .collect(),
                );
            }
        }
        csv_doc::stringify_rows(&all_rows)
    } else {
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|item| match item {
                ScriptValue::List(cells) => cells.iter().map(sv_to_string).collect(),
                other => vec![sv_to_string(other)],
            })
            .collect();
        csv_doc::stringify_rows(&rows)
    }
}

fn register_env(reg: &mut HostRegistry) {
    reg.register("Env", "var", |_ctx, vals| {
        Ok(res_to_sv(
            cli_env::var(arg_str(vals, 0)).map(ScriptValue::str),
        ))
    });
    reg.register("Env", "var_or", |_ctx, vals| {
        Ok(ScriptValue::str(cli_env::var_or(
            arg_str(vals, 0),
            arg_str(vals, 1),
        )))
    });
    reg.register("Env", "cwd", |_ctx, _vals| {
        Ok(res_to_sv(cli_env::cwd(()).map(ScriptValue::str)))
    });
    reg.register("Env", "all", |_ctx, _vals| {
        let pairs: Vec<ScriptValue> = env::vars()
            .map(|(k, v)| ScriptValue::tuple(vec![ScriptValue::str(k), ScriptValue::str(v)]))
            .collect();
        Ok(ScriptValue::list(pairs))
    });
}

fn register_fs(reg: &mut HostRegistry, policy: &CliHostPolicy) {
    let p = policy.clone();
    reg.register("Fs", "read_utf8", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_to_sv(cli_fs::read_utf8(target).map(ScriptValue::str)))
    });

    let p = policy.clone();
    reg.register("Fs", "read_bytes", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_to_sv(
            cli_fs::read_bytes(target).map(|b| ScriptValue::Bytes(Arc::from(b))),
        ))
    });

    let p = policy.clone();
    reg.register("Fs", "write_utf8", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::write_utf8(target, arg_str(vals, 1))))
    });

    let p = policy.clone();
    reg.register("Fs", "write_bytes", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        let bytes = vals.get(1).map_or_else(Vec::new, sv_to_bytes);
        Ok(res_unit(cli_fs::write_bytes(target, bytes)))
    });

    let p = policy.clone();
    reg.register("Fs", "write_atomic", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::write_atomic(target, arg_str(vals, 1))))
    });

    let p = policy.clone();
    reg.register("Fs", "append_utf8", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        let content = arg_str(vals, 1);
        p.check_fs_path(&target)?;
        let res = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target)
            .and_then(|mut f| f.write_all(content.as_bytes()))
            .map_err(|e| format!("append `{target}`: {e}"));
        Ok(res_unit(res))
    });

    let p = policy.clone();
    reg.register("Fs", "exists", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_to_sv(cli_fs::exists(target).map(ScriptValue::Bool)))
    });

    let p = policy.clone();
    reg.register("Fs", "list_dir", move |_ctx, vals| {
        let target = {
            let raw = arg_str(vals, 0);
            if raw.is_empty() { ".".to_owned() } else { raw }
        };
        p.check_fs_path(&target)?;
        Ok(res_to_sv(cli_fs::list_dir(target).map(str_list)))
    });

    let p = policy.clone();
    reg.register("Fs", "stat", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                let is_symlink = meta.file_type().is_symlink();
                let target_meta = if is_symlink {
                    fs::metadata(&target).ok()
                } else {
                    None
                };
                let eff = target_meta.as_ref().unwrap_or(&meta);
                let mode = extract_unix_mode(eff);
                let modified_ms = eff
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                Ok(ScriptValue::ok(record([
                    ("exists", ScriptValue::Bool(true)),
                    ("size", ScriptValue::U64(eff.len())),
                    ("is_file", ScriptValue::Bool(eff.is_file())),
                    ("is_dir", ScriptValue::Bool(eff.is_dir())),
                    ("is_symlink", ScriptValue::Bool(is_symlink)),
                    ("readonly", ScriptValue::Bool(eff.permissions().readonly())),
                    ("mode", ScriptValue::U64(mode)),
                    ("modified_ms", ScriptValue::U64(modified_ms)),
                ])))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(ScriptValue::ok(record([
                ("exists", ScriptValue::Bool(false)),
                ("size", ScriptValue::U64(0)),
                ("is_file", ScriptValue::Bool(false)),
                ("is_dir", ScriptValue::Bool(false)),
                ("is_symlink", ScriptValue::Bool(false)),
                ("readonly", ScriptValue::Bool(false)),
                ("mode", ScriptValue::U64(0)),
                ("modified_ms", ScriptValue::U64(0)),
            ]))),
            Err(e) => Ok(ScriptValue::err(ScriptValue::str(format!(
                "stat `{target}`: {e}"
            )))),
        }
    });

    let p = policy.clone();
    reg.register("Fs", "mkdir_all", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::mkdir_all(target)))
    });

    let p = policy.clone();
    reg.register("Fs", "mkdir_p", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::mkdir_all(target)))
    });

    let p = policy.clone();
    reg.register("Fs", "create_dir", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::create_dir(target)))
    });

    let p = policy.clone();
    reg.register("Fs", "remove_dir", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::remove_dir(target)))
    });

    let p = policy.clone();
    reg.register("Fs", "remove_dir_all", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::remove_dir_all(target)))
    });

    let p = policy.clone();
    reg.register("Fs", "copy", move |_ctx, vals| {
        let from = arg_str(vals, 0);
        let to = arg_str(vals, 1);
        p.check_fs_path(&from)?;
        p.check_fs_path(&to)?;
        Ok(res_to_sv(cli_fs::copy(from, to).map(ScriptValue::U64)))
    });

    let p = policy.clone();
    reg.register("Fs", "remove_file", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_unit(cli_fs::remove_file(target)))
    });

    let p = policy.clone();
    reg.register("Fs", "rm", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        let path = Path::new(&target);
        let res = if path.is_dir() && !path.is_symlink() {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
        .map_err(|e| format!("rm `{target}`: {e}"));
        Ok(res_unit(res))
    });

    let p = policy.clone();
    reg.register("Fs", "rm_rf", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        let path = Path::new(&target);
        let res = if !path.exists() && !path.is_symlink() {
            Ok(())
        } else if path.is_dir() && !path.is_symlink() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
        .map_err(|e| format!("rm_rf `{target}`: {e}"));
        Ok(res_unit(res))
    });

    let p = policy.clone();
    reg.register("Fs", "rename", move |_ctx, vals| {
        let from = arg_str(vals, 0);
        let to = arg_str(vals, 1);
        p.check_fs_path(&from)?;
        p.check_fs_path(&to)?;
        Ok(res_unit(
            fs::rename(&from, &to).map_err(|e| format!("rename `{from}` -> `{to}`: {e}")),
        ))
    });

    let p = policy.clone();
    reg.register("Fs", "symlink", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        let link = arg_str(vals, 1);
        p.check_fs_path(&link)?;
        Ok(res_unit(
            create_symlink(Path::new(&target), Path::new(&link))
                .map_err(|e| format!("symlink `{link}`: {e}")),
        ))
    });

    let p = policy.clone();
    reg.register("Fs", "read_link", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_to_sv(
            fs::read_link(&target)
                .map(|p| ScriptValue::str(p.to_string_lossy().into_owned()))
                .map_err(|e| format!("read_link `{target}`: {e}")),
        ))
    });

    let p = policy.clone();
    reg.register("Fs", "chmod", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        let Some(mode) = arg_u32_opt(vals, 1) else {
            return Ok(ScriptValue::err(ScriptValue::str(
                "Fs.chmod! expects a numeric permission mode",
            )));
        };
        Ok(res_unit(
            set_unix_mode(Path::new(&target), mode).map_err(|e| format!("chmod `{target}`: {e}")),
        ))
    });

    let p = policy.clone();
    reg.register("Fs", "canonicalize", move |_ctx, vals| {
        let target = arg_str(vals, 0);
        p.check_fs_path(&target)?;
        Ok(res_to_sv(
            fs::canonicalize(&target)
                .map(|p| ScriptValue::str(p.to_string_lossy().into_owned()))
                .map_err(|e| format!("canonicalize `{target}`: {e}")),
        ))
    });

    reg.register("Fs", "temp_dir", |_ctx, _vals| {
        Ok(ScriptValue::str(
            env::temp_dir().to_string_lossy().into_owned(),
        ))
    });

    let p = policy.clone();
    reg.register("Fs", "glob", move |_ctx, vals| {
        let pattern = arg_str(vals, 0);
        if p.allowed_fs_roots.is_some() {
            p.check_fs_path(&pattern)?;
        }
        Ok(res_to_sv(eval_glob(&pattern).map(str_list)))
    });
}

fn register_hash(reg: &mut HostRegistry) {
    reg.register("Hash", "sha256_utf8", |_ctx, vals| {
        let text = arg_str(vals, 0);
        Ok(ScriptValue::str(script_sha256_hex(text.as_bytes())))
    });
    reg.register("Hash", "sha256_hex", |_ctx, vals| {
        let bytes = vals.first().map_or_else(Vec::new, sv_to_bytes);
        Ok(ScriptValue::str(hash::sha256_hex(bytes)))
    });
    reg.register("Hash", "sri_sha256", |_ctx, vals| {
        let bytes = vals.first().map_or_else(Vec::new, sv_to_bytes);
        Ok(ScriptValue::str(hash::sri_sha256(bytes)))
    });
    reg.register("Hash", "base64_encode", |_ctx, vals| {
        Ok(ScriptValue::str(hash::base64_encode(arg_str(vals, 0))))
    });
    reg.register("Hash", "hmac_sha256_hex", |_ctx, vals| {
        Ok(res_to_sv(
            hash::hmac_sha256_hex(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("Hash", "hash_files_par", |_ctx, vals| {
        let paths = extract_str_list(vals.first());
        Ok(res_to_sv(hash::hash_files_par(paths).map(|pairs| {
            ScriptValue::list(
                pairs
                    .into_iter()
                    .map(|(p, h)| {
                        ScriptValue::tuple(vec![ScriptValue::str(p), ScriptValue::str(h)])
                    })
                    .collect(),
            )
        })))
    });
}

fn register_json_and_jsondoc(reg: &mut HostRegistry) {
    // Json.*
    reg.register("Json", "parse", |_ctx, vals| {
        let raw = arg_str(vals, 0);
        Ok(res_to_sv(
            serde_json::from_str::<serde_json::Value>(&raw)
                .map(|v| ScriptValue::from_json(&v))
                .map_err(|e| e.to_string()),
        ))
    });
    reg.register("Json", "stringify", |_ctx, vals| {
        let val = vals.first().unwrap_or(&ScriptValue::Unit);
        let rendered =
            serde_json::to_string(&val.to_json()).unwrap_or_else(|_| "null".to_owned());
        Ok(ScriptValue::str(rendered))
    });
    reg.register("Json", "stringify_pretty", |_ctx, vals| {
        let val = vals.first().unwrap_or(&ScriptValue::Unit);
        let rendered =
            serde_json::to_string_pretty(&val.to_json()).unwrap_or_else(|_| "null".to_owned());
        Ok(ScriptValue::str(rendered))
    });

    // JsonDoc.*
    reg.register("JsonDoc", "validate", |_ctx, vals| {
        Ok(res_unit(json_doc::validate(arg_str(vals, 0))))
    });
    reg.register("JsonDoc", "query", |_ctx, vals| {
        Ok(res_to_sv(
            json_doc::query(arg_str(vals, 0), arg_str(vals, 1)).map(|q| {
                record([
                    ("kind", ScriptValue::str(q.kind)),
                    ("text", ScriptValue::str(q.text)),
                    ("bool_val", ScriptValue::Bool(q.bool_val)),
                    ("int_val", ScriptValue::I64(q.int_val)),
                    ("len", ScriptValue::U64(q.len)),
                    ("raw_json", ScriptValue::str(q.raw_json)),
                ])
            }),
        ))
    });
    reg.register("JsonDoc", "get_str", |_ctx, vals| {
        Ok(res_to_sv(
            json_doc::get_str(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("JsonDoc", "get_bool", |_ctx, vals| {
        Ok(res_to_sv(
            json_doc::get_bool(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::Bool),
        ))
    });
    reg.register("JsonDoc", "get_i64", |_ctx, vals| {
        Ok(res_to_sv(
            json_doc::get_i64(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::I64),
        ))
    });
    reg.register("JsonDoc", "array_len", |_ctx, vals| {
        Ok(res_to_sv(
            json_doc::array_len(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::U64),
        ))
    });
}

fn register_par_and_path(reg: &mut HostRegistry) {
    reg.register("Par", "thread_count", |_ctx, _vals| {
        Ok(ScriptValue::U64(par::thread_count(())))
    });

    reg.register("Path", "join", |_ctx, vals| {
        Ok(ScriptValue::str(cli_path::join(
            arg_str(vals, 0),
            arg_str(vals, 1),
        )))
    });
    reg.register("Path", "basename", |_ctx, vals| {
        Ok(ScriptValue::str(cli_path::basename(arg_str(vals, 0))))
    });
    reg.register("Path", "dirname", |_ctx, vals| {
        Ok(ScriptValue::str(cli_path::dirname(arg_str(vals, 0))))
    });
    reg.register("Path", "ext", |_ctx, vals| {
        let a = arg_str(vals, 0);
        let ext = Path::new(&a)
            .extension()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        Ok(ScriptValue::str(ext))
    });
}

fn register_posix(reg: &mut HostRegistry) {
    let locks: Arc<Mutex<BTreeMap<u64, Flock<File>>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let next_lock_id = Arc::new(AtomicU64::new(1));

    reg.register("Posix", "isatty_stdout", |_ctx, _vals| {
        Ok(ScriptValue::Bool(posix::isatty_stdout(())))
    });
    reg.register("Posix", "pid", |_ctx, _vals| {
        Ok(ScriptValue::I64(i64::from(posix::pid(()))))
    });
    reg.register("Posix", "statvfs_avail_mb", |_ctx, vals| {
        Ok(res_to_sv(
            posix::statvfs_avail_mb(arg_str(vals, 0)).map(ScriptValue::U64),
        ))
    });
    reg.register("Posix", "kill_process_group", |_ctx, vals| {
        let pgid = i32::try_from(arg_i64(vals, 0)).unwrap_or(0);
        let force = matches!(vals.get(1), Some(ScriptValue::Bool(true)));
        Ok(res_unit(posix::kill_process_group(pgid, force)))
    });

    // Backing primitives for evaluator-native `Posix.with_exclusive_lock!`
    let locks_acq = Arc::clone(&locks);
    let seq = Arc::clone(&next_lock_id);
    reg.register("Posix", "acquire_lock", move |_ctx, vals| {
        let lock_path = arg_str(vals, 0);
        match posix::acquire_flock(&lock_path, true, true) {
            Ok(mut locked) => {
                let _ = locked.set_len(0);
                let _ = writeln!(&*locked, "pid={}", posix::pid(()));
                let _ = locked.flush();
                let id = seq.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut map) = locks_acq.lock() {
                    map.insert(id, locked);
                }
                Ok(ScriptValue::ok(ScriptValue::U64(id)))
            }
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err))),
        }
    });

    let locks_rel = Arc::clone(&locks);
    reg.register("Posix", "release_lock", move |_ctx, vals| {
        let id = arg_u64(vals, 0);
        if let Ok(mut map) = locks_rel.lock() {
            map.remove(&id);
        }
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
}

fn register_proc(reg: &mut HostRegistry) {
    reg.register("Proc", "cmd", |_ctx, vals| {
        let spec = cli_proc::cmd(arg_str(vals, 0), extract_str_list(vals.get(1)));
        Ok(cmd_spec_to_sv(&spec))
    });
    reg.register("Proc", "with_cwd", |_ctx, vals| {
        let spec = sv_to_cmd_spec(vals.first());
        Ok(cmd_spec_to_sv(&cli_proc::with_cwd(spec, arg_str(vals, 1))))
    });
    reg.register("Proc", "with_env", |_ctx, vals| {
        let spec = sv_to_cmd_spec(vals.first());
        let extra = extract_kv_pairs(vals.get(1));
        Ok(cmd_spec_to_sv(&cli_proc::with_env(spec, extra)))
    });
    reg.register("Proc", "with_inherit_io", |_ctx, vals| {
        let spec = sv_to_cmd_spec(vals.first());
        Ok(cmd_spec_to_sv(&cli_proc::with_inherit_io(spec)))
    });
    reg.register("Proc", "with_clear_envs", |_ctx, vals| {
        let spec = sv_to_cmd_spec(vals.first());
        Ok(cmd_spec_to_sv(&cli_proc::with_clear_envs(spec)))
    });
    reg.register("Proc", "which", |_ctx, vals| {
        let bin = arg_str(vals, 0);
        match cli_proc::which(bin) {
            Ok(Ok(path)) => Ok(ScriptValue::ok(ScriptValue::ok(ScriptValue::str(path)))),
            Ok(Err(())) => Ok(ScriptValue::ok(ScriptValue::err(ScriptValue::Unit))),
            Err(e) => Ok(ScriptValue::err(ScriptValue::str(e))),
        }
    });

    // Supports BOTH `roc-cli-std` 1-arg `Proc.run!(spec)` AND one-liner 2-arg `Proc.run!(cmd, args)`
    reg.register("Proc", "run", |_ctx, vals| {
        let spec = if vals.len() == 1 && matches!(vals.first(), Some(ScriptValue::Record(_))) {
            sv_to_cmd_spec(vals.first())
        } else {
            cli_proc::cmd(arg_str(vals, 0), extract_str_list(vals.get(1)))
        };
        Ok(res_to_sv(cli_proc::run(spec).map(proc_output_to_sv)))
    });

    reg.register("Proc", "exec", |_ctx, vals| {
        let spec = if vals.len() == 1 && matches!(vals.first(), Some(ScriptValue::Record(_))) {
            sv_to_cmd_spec(vals.first())
        } else {
            cli_proc::cmd(arg_str(vals, 0), extract_str_list(vals.get(1)))
        };
        Ok(res_to_sv(cli_proc::exec(spec).map(proc_output_to_sv)))
    });

    reg.register("Proc", "run_env", |_ctx, vals| {
        let mut spec = cli_proc::cmd(arg_str(vals, 0), extract_str_list(vals.get(1)));
        spec = cli_proc::with_env(spec, extract_kv_pairs(vals.get(2)));
        let cwd = arg_str(vals, 3);
        if !cwd.is_empty() {
            spec = cli_proc::with_cwd(spec, cwd);
        }
        Ok(res_to_sv(cli_proc::run(spec).map(proc_output_to_sv)))
    });

    reg.register("Proc", "shell", |_ctx, vals| {
        let command = arg_str(vals, 0);
        #[cfg(unix)]
        let (shell, flag) = ("/bin/sh", "-c");
        #[cfg(windows)]
        let (shell, flag) = ("cmd", "/C");
        let spec = cli_proc::cmd(shell.to_owned(), vec![flag.to_owned(), command]);
        Ok(res_to_sv(cli_proc::run(spec).map(proc_output_to_sv)))
    });

    reg.register("Proc", "status", |_ctx, vals| {
        let spec = cli_proc::with_inherit_io(cli_proc::cmd(
            arg_str(vals, 0),
            extract_str_list(vals.get(1)),
        ));
        Ok(res_to_sv(
            cli_proc::run(spec).map(|o| ScriptValue::I64(i64::from(o.exit_code))),
        ))
    });

    reg.register("Proc", "pipe", |_ctx, vals| {
        let Some(ScriptValue::List(raw_stages)) = vals.first() else {
            return Ok(ScriptValue::err(ScriptValue::str(
                "Proc.pipe! expects a non-empty list of stages",
            )));
        };
        Ok(run_pipeline(raw_stages))
    });
}

fn register_regex_and_wire(reg: &mut HostRegistry) {
    reg.register("Regex", "is_match", |_ctx, vals| {
        Ok(res_to_sv(
            regex::is_match(arg_str(vals, 0), arg_str(vals, 1)).map(ScriptValue::Bool),
        ))
    });
    reg.register("Regex", "replace_all", |_ctx, vals| {
        Ok(res_to_sv(
            regex::replace_all(arg_str(vals, 0), arg_str(vals, 1), arg_str(vals, 2))
                .map(ScriptValue::str),
        ))
    });
    reg.register("Wire", "fmt_err", |_ctx, vals| {
        Ok(ScriptValue::str(wire::fmt_err(arg_str(vals, 0))))
    });
}

fn register_sys_and_time(reg: &mut HostRegistry) {
    reg.register("Sys", "os", |_ctx, _vals| {
        Ok(ScriptValue::str(env::consts::OS))
    });
    reg.register("Sys", "arch", |_ctx, _vals| {
        Ok(ScriptValue::str(env::consts::ARCH))
    });
    reg.register("Sys", "pid", |_ctx, _vals| {
        Ok(ScriptValue::U64(u64::from(std::process::id())))
    });
    reg.register("Sys", "cpu_count", |_ctx, _vals| {
        let count = thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        Ok(ScriptValue::U64(count as u64))
    });
    reg.register("Sys", "chdir", |_ctx, vals| {
        let path = arg_str(vals, 0);
        Ok(res_unit(
            env::set_current_dir(&path).map_err(|e| format!("chdir `{path}`: {e}")),
        ))
    });
    reg.register("Sys", "hostname", |_ctx, _vals| {
        Ok(res_to_sv(posix::hostname(()).map(ScriptValue::str)))
    });
    reg.register("Sys", "exe_path", |_ctx, _vals| {
        Ok(res_to_sv(
            env::current_exe()
                .map(|p| ScriptValue::str(p.to_string_lossy().into_owned()))
                .map_err(|e| format!("current_exe: {e}")),
        ))
    });

    reg.register("Time", "now_ms", |_ctx, _vals| {
        Ok(ScriptValue::U64(term::now_ms(())))
    });
    reg.register("Time", "now_secs", |_ctx, _vals| {
        let secs = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Ok(ScriptValue::U64(secs))
    });
    reg.register("Time", "sleep_ms", |_ctx, vals| {
        term::sleep_ms(arg_u64(vals, 0));
        Ok(ScriptValue::Unit)
    });
}

fn register_temp(reg: &mut HostRegistry) {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    reg.register("Temp", "create_dir", |_ctx, vals| {
        let prefix = arg_str(vals, 0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("{prefix}{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Ok(res_to_sv(
            fs::create_dir_all(&dir)
                .map(|()| ScriptValue::str(dir.to_string_lossy().into_owned()))
                .map_err(|e| format!("create temp dir `{}`: {e}", dir.display())),
        ))
    });

    reg.register("Temp", "remove_dir", |_ctx, vals| {
        let dir = arg_str(vals, 0);
        let _ = fs::remove_dir_all(&dir);
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
}

fn register_test_runner(reg: &mut HostRegistry) {
    reg.register("Test", "empty_summary", |_ctx, _vals| {
        Ok(summary_to_sv(&test_runner::empty_summary(())))
    });

    reg.register("Test", "should_run_case", |_ctx, vals| {
        let name = arg_str(vals, 0);
        let filter = arg_str(vals, 1);
        let run =
            filter.is_empty() || name.to_ascii_lowercase().contains(&filter.to_ascii_lowercase());
        Ok(ScriptValue::Bool(run))
    });

    reg.register("Test", "record_skipped", |_ctx, vals| {
        let mut s = sv_to_summary(vals.first());
        s.skipped += 1;
        Ok(summary_to_sv(&s))
    });

    reg.register("Test", "record_case", |_ctx, vals| {
        let mut s = sv_to_summary(vals.first());
        let name = arg_str(vals, 1);
        let start_ms = arg_u64(vals, 2);
        let end_ms = arg_u64(vals, 3);
        let elapsed_ms = end_ms.saturating_sub(start_ms);
        s.total_ms += elapsed_ms;
        match vals.get(4) {
            Some(ScriptValue::Tag {
                name: tag,
                payload,
            }) if tag.as_ref() == "Err" => {
                let err = payload.first().map_or_else(String::new, sv_to_string);
                s.failed += 1;
                eprintln!("  [FAIL] {name} ({elapsed_ms} ms): {err}");
                s.failures.push((name, err));
            }
            _ => {
                s.passed += 1;
                println!("  [PASS] {name} ({elapsed_ms} ms)");
            }
        }
        Ok(summary_to_sv(&s))
    });

    reg.register("Test", "finish", |_ctx, vals| {
        let suite_name = arg_str(vals, 0);
        let summary = sv_to_summary(vals.get(1));
        Ok(res_unit(test_runner::finish(suite_name, summary)))
    });
}

#[cfg(feature = "http")]
fn register_http(reg: &mut HostRegistry) {
    reg.register("Http", "req", |_ctx, vals| {
        Ok(http_req_to_sv(&http::req(arg_str(vals, 0), arg_str(vals, 1))))
    });
    reg.register("Http", "with_headers", |_ctx, vals| {
        let r = sv_to_http_req(vals.first());
        Ok(http_req_to_sv(&http::with_headers(
            r,
            extract_kv_pairs(vals.get(1)),
        )))
    });
    reg.register("Http", "with_body", |_ctx, vals| {
        let r = sv_to_http_req(vals.first());
        Ok(http_req_to_sv(&http::with_body(r, arg_str(vals, 1))))
    });
    reg.register("Http", "header", |_ctx, vals| {
        let resp = sv_to_http_resp(vals.first());
        Ok(res_to_sv(
            http::header(resp, arg_str(vals, 1)).map(ScriptValue::str),
        ))
    });
    reg.register("Http", "headers_all", |_ctx, vals| {
        let resp = sv_to_http_resp(vals.first());
        Ok(str_list(http::headers_all(resp, arg_str(vals, 1))))
    });
    reg.register("Http", "request", |_ctx, vals| {
        let r = sv_to_http_req(vals.first());
        Ok(res_to_sv(http::request(r).map(http_resp_to_sv)))
    });
    reg.register("Http", "send", |_ctx, vals| {
        let r = sv_to_http_req(vals.first());
        Ok(res_to_sv(http::send(r).map(http_resp_to_sv)))
    });
    reg.register("Http", "get", |_ctx, vals| {
        Ok(res_to_sv(http::get(arg_str(vals, 0)).map(http_resp_to_sv)))
    });
    reg.register("Http", "get_headers", |_ctx, vals| {
        Ok(res_to_sv(
            http::get_headers(arg_str(vals, 0), extract_kv_pairs(vals.get(1)))
                .map(http_resp_to_sv),
        ))
    });
    reg.register("Http", "post_json", |_ctx, vals| {
        Ok(res_to_sv(
            http::post_json(
                arg_str(vals, 0),
                extract_kv_pairs(vals.get(1)),
                arg_str(vals, 2),
            )
            .map(http_resp_to_sv),
        ))
    });
    reg.register("Http", "batch", |_ctx, vals| {
        let reqs = match vals.first() {
            Some(ScriptValue::List(items)) => {
                items.iter().map(|v| sv_to_http_req(Some(v))).collect()
            }
            _ => Vec::new(),
        };
        let conc = arg_u64(vals, 1);
        Ok(res_to_sv(http::batch(reqs, conc).map(|resps| {
            ScriptValue::list(resps.into_iter().map(http_resp_to_sv).collect())
        })))
    });
}

#[cfg(feature = "http")]
fn register_bench(reg: &mut HostRegistry) {
    reg.register("Bench", "run_http_pool", |_ctx, vals| {
        let reqs = match vals.first() {
            Some(ScriptValue::List(items)) => {
                items.iter().map(|v| sv_to_http_req(Some(v))).collect()
            }
            _ => Vec::new(),
        };
        let conc = arg_u64(vals, 1);
        let iters = arg_u64(vals, 2);
        let status = u16::try_from(arg_u64(vals, 3)).unwrap_or(200);
        Ok(res_to_sv(
            bench::run_http_pool(reqs, conc, iters, status).map(bench_stats_to_sv),
        ))
    });
    reg.register("Bench", "fmt_us_as_ms", |_ctx, vals| {
        Ok(ScriptValue::str(bench::fmt_us_as_ms(arg_u64(vals, 0))))
    });
    reg.register("Bench", "fmt_rate_x100", |_ctx, vals| {
        Ok(ScriptValue::str(bench::fmt_rate_x100(arg_u64(vals, 0))))
    });
}

#[cfg(feature = "http")]
fn register_net(reg: &mut HostRegistry) {
    reg.register("Net", "pg_wire_query", |_ctx, vals| {
        let port = u16::try_from(arg_u64(vals, 1)).unwrap_or(5432);
        Ok(res_to_sv(
            net::pg_wire_query(
                arg_str(vals, 0),
                port,
                arg_str(vals, 2),
                arg_str(vals, 3),
                arg_str(vals, 4),
            )
            .map(ScriptValue::U64),
        ))
    });
    reg.register("Net", "http2_preface_probe", |_ctx, vals| {
        let port = u16::try_from(arg_u64(vals, 1)).unwrap_or(50051);
        Ok(res_to_sv(
            net::http2_preface_probe(arg_str(vals, 0), port).map(ScriptValue::U64),
        ))
    });
}

#[cfg(feature = "http")]
fn register_ws(reg: &mut HostRegistry) {
    reg.register("Ws", "exchange", |_ctx, vals| {
        let req_tags = vals.get(2).map_or_else(Vec::new, sv_to_bytes);
        let expect_tag = u8::try_from(arg_u64(vals, 5)).unwrap_or(0xFF);
        let timeout_ms = arg_u64(vals, 6);
        Ok(res_to_sv(
            ws::exchange(
                arg_str(vals, 0),
                arg_str(vals, 1),
                req_tags,
                arg_str(vals, 3),
                arg_str(vals, 4),
                expect_tag,
                timeout_ms,
            )
            .map(|r| {
                record([
                    ("completed", ScriptValue::Bool(r.completed)),
                    ("binary_frames", ScriptValue::U64(u64::from(r.binary_frames))),
                    ("binary_bytes", ScriptValue::U64(r.binary_bytes)),
                    (
                        "seen_tags",
                        ScriptValue::list(
                            r.seen_tags
                                .into_iter()
                                .map(|b| ScriptValue::U64(u64::from(b)))
                                .collect(),
                        ),
                    ),
                    ("text_messages", str_list(r.text_messages)),
                    ("duration_ms", ScriptValue::U64(r.duration_ms)),
                ])
            }),
        ))
    });
}

#[cfg(feature = "http")]
fn register_supervisor(reg: &mut HostRegistry) {
    let groups: Arc<Mutex<BTreeMap<u64, supervisor::ServiceGroupHandle>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let next_group_id = Arc::new(AtomicU64::new(1));

    reg.register("Supervisor", "no_probe", |_ctx, _vals| {
        Ok(ready_probe_to_sv(&supervisor::no_probe(())))
    });
    reg.register("Supervisor", "http_get", |_ctx, vals| {
        let status = u16::try_from(arg_u64(vals, 1)).unwrap_or(200);
        let probe = supervisor::http_get(arg_str(vals, 0), status, arg_u64(vals, 2));
        Ok(ready_probe_to_sv(&probe))
    });
    reg.register("Supervisor", "exec_probe", |_ctx, vals| {
        let probe = supervisor::exec_probe(
            arg_str(vals, 0),
            extract_str_list(vals.get(1)),
            arg_str(vals, 2),
            arg_u64(vals, 3),
        );
        Ok(ready_probe_to_sv(&probe))
    });
    reg.register("Supervisor", "service", |_ctx, vals| {
        let spec = supervisor::service(
            arg_str(vals, 0),
            sv_to_cmd_spec(vals.get(1)),
            sv_to_ready_probe(vals.get(2)),
        );
        Ok(service_spec_to_sv(&spec))
    });
    reg.register("Supervisor", "config", |_ctx, vals| {
        let services = sv_to_service_specs(vals.first());
        let stop_first = matches!(vals.get(1), Some(ScriptValue::Bool(true)));
        let cfg = supervisor::config(services, stop_first, arg_u64(vals, 2), arg_str(vals, 3));
        Ok(record([
            (
                "services",
                ScriptValue::list(cfg.services.iter().map(service_spec_to_sv).collect()),
            ),
            (
                "stop_on_first_exit",
                ScriptValue::Bool(cfg.stop_on_first_exit),
            ),
            ("grace_ms", ScriptValue::U64(cfg.grace_ms)),
            ("ready_banner", ScriptValue::str(cfg.ready_banner)),
        ]))
    });
    reg.register("Supervisor", "probe_ready", |_ctx, vals| {
        Ok(res_unit(supervisor::probe_ready(
            arg_str(vals, 0),
            sv_to_ready_probe(vals.get(1)),
        )))
    });
    reg.register("Supervisor", "run", |_ctx, vals| {
        let cfg = sv_to_supervisor_config(vals.first());
        Ok(res_to_sv(supervisor::run(cfg).map(|r| {
            record([
                (
                    "stopped_by_signal",
                    ScriptValue::Bool(r.stopped_by_signal),
                ),
                ("exit_code", ScriptValue::I64(i64::from(r.exit_code))),
                ("exited_service", ScriptValue::str(r.exited_service)),
            ])
        })))
    });

    // Backing primitives for evaluator-native `Supervisor.with_services!`
    let groups_start = Arc::clone(&groups);
    let seq = Arc::clone(&next_group_id);
    reg.register("Supervisor", "start_services", move |_ctx, vals| {
        let services = sv_to_service_specs(vals.first());
        match supervisor::start_services_group(services) {
            Ok(handle) => {
                let id = seq.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut map) = groups_start.lock() {
                    map.insert(id, handle);
                }
                Ok(ScriptValue::ok(ScriptValue::U64(id)))
            }
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err))),
        }
    });

    let groups_stop = Arc::clone(&groups);
    reg.register("Supervisor", "stop_services", move |_ctx, vals| {
        let id = arg_u64(vals, 0);
        let removed = groups_stop.lock().ok().and_then(|mut m| m.remove(&id));
        if let Some(handle) = removed {
            supervisor::stop_services_group(handle);
        }
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
}

// --- Conversion & Utility Helpers ---

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn res_unit(res: Result<(), String>) -> ScriptValue {
    res_to_sv(res.map(|()| ScriptValue::Unit))
}

fn str_list(items: Vec<String>) -> ScriptValue {
    ScriptValue::list(items.into_iter().map(ScriptValue::str).collect())
}

fn sv_to_string(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn arg_str(vals: &[ScriptValue], idx: usize) -> String {
    vals.get(idx).map_or_else(String::new, sv_to_string)
}

fn arg_u64(vals: &[ScriptValue], idx: usize) -> u64 {
    match vals.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn arg_i64(vals: &[ScriptValue], idx: usize) -> i64 {
    match vals.get(idx) {
        Some(ScriptValue::I64(n)) => *n,
        Some(ScriptValue::U64(n)) => i64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn arg_u32_opt(vals: &[ScriptValue], idx: usize) -> Option<u32> {
    match vals.get(idx) {
        Some(ScriptValue::U64(n)) => u32::try_from(*n).ok(),
        Some(ScriptValue::I64(n)) => u32::try_from(*n).ok(),
        _ => None,
    }
}

fn sv_to_bytes(v: &ScriptValue) -> Vec<u8> {
    match v {
        ScriptValue::Bytes(b) => b.to_vec(),
        ScriptValue::Str(s) => s.as_bytes().to_vec(),
        ScriptValue::List(items) => items
            .iter()
            .filter_map(|item| match item {
                ScriptValue::I64(n) => u8::try_from(*n).ok(),
                ScriptValue::U64(n) => u8::try_from(*n).ok(),
                _ => None,
            })
            .collect(),
        other => other.to_string().into_bytes(),
    }
}

fn extract_str_list(val: Option<&ScriptValue>) -> Vec<String> {
    match val {
        Some(ScriptValue::List(items) | ScriptValue::Tuple(items)) => {
            items.iter().map(sv_to_string).collect()
        }
        Some(other) => vec![sv_to_string(other)],
        None => Vec::new(),
    }
}

fn extract_kv_pairs(val: Option<&ScriptValue>) -> Vec<(String, String)> {
    match val {
        Some(ScriptValue::Record(map)) => map
            .iter()
            .map(|(k, v)| (k.to_string(), sv_to_string(v)))
            .collect(),
        Some(ScriptValue::List(items)) => items
            .iter()
            .filter_map(|item| match item {
                ScriptValue::Tuple(pair) if pair.len() == 2 => {
                    Some((sv_to_string(&pair[0]), sv_to_string(&pair[1])))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_arg_record(val: Option<&ScriptValue>) -> args::ParsedArgs {
    let mut flags = Vec::new();
    let mut options = Vec::new();
    let mut positionals = Vec::new();
    if let Some(ScriptValue::Record(map)) = val {
        if let Some(ScriptValue::List(flag_items)) = map.get("flags") {
            for item in flag_items.iter() {
                flags.push(sv_to_string(item));
            }
        }
        if let Some(ScriptValue::List(opt_items)) = map.get("options") {
            for item in opt_items.iter() {
                if let ScriptValue::Tuple(pair) = item
                    && pair.len() == 2
                {
                    options.push((sv_to_string(&pair[0]), sv_to_string(&pair[1])));
                }
            }
        }
        if let Some(ScriptValue::List(pos_items)) = map.get("positionals") {
            for item in pos_items.iter() {
                positionals.push(sv_to_string(item));
            }
        }
    }
    args::ParsedArgs {
        flags,
        options,
        positionals,
    }
}

fn cmd_spec_to_sv(spec: &cli_proc::CmdSpec) -> ScriptValue {
    let env_list = spec
        .env
        .iter()
        .map(|(k, v)| {
            ScriptValue::tuple(vec![ScriptValue::str(k.clone()), ScriptValue::str(v.clone())])
        })
        .collect();
    record([
        ("program", ScriptValue::str(spec.program.clone())),
        ("args", str_list(spec.args.clone())),
        (
            "cwd",
            ScriptValue::str(spec.cwd.clone().unwrap_or_default()),
        ),
        ("env", ScriptValue::list(env_list)),
        ("inherit_io", ScriptValue::Bool(spec.inherit_io)),
        ("clear_envs", ScriptValue::Bool(spec.clear_envs)),
    ])
}

fn sv_to_cmd_spec(val: Option<&ScriptValue>) -> cli_proc::CmdSpec {
    let Some(ScriptValue::Record(map)) = val else {
        return cli_proc::cmd(String::new(), Vec::new());
    };
    let program = map
        .get("program")
        .map(sv_to_string)
        .unwrap_or_default();
    let argv = extract_str_list(map.get("args"));
    let cwd = map
        .get("cwd")
        .map(sv_to_string)
        .filter(|s| !s.is_empty());
    let env_pairs = extract_kv_pairs(map.get("env"));
    let inherit_io = matches!(map.get("inherit_io"), Some(ScriptValue::Bool(true)));
    let clear_envs = matches!(map.get("clear_envs"), Some(ScriptValue::Bool(true)));
    cli_proc::CmdSpec {
        program,
        args: argv,
        cwd,
        env: env_pairs,
        inherit_io,
        clear_envs,
    }
}

fn proc_output_to_sv(o: cli_proc::ProcOutput) -> ScriptValue {
    record([
        ("exit_code", ScriptValue::I64(i64::from(o.exit_code))),
        ("stdout", ScriptValue::str(o.stdout)),
        ("stderr", ScriptValue::str(o.stderr)),
        ("success", ScriptValue::Bool(o.exit_code == 0)),
    ])
}

fn summary_to_sv(s: &test_runner::Summary) -> ScriptValue {
    let failures = s
        .failures
        .iter()
        .map(|(k, v)| {
            ScriptValue::tuple(vec![ScriptValue::str(k.clone()), ScriptValue::str(v.clone())])
        })
        .collect();
    record([
        ("passed", ScriptValue::U64(s.passed)),
        ("failed", ScriptValue::U64(s.failed)),
        ("skipped", ScriptValue::U64(s.skipped)),
        ("total_ms", ScriptValue::U64(s.total_ms)),
        ("failures", ScriptValue::list(failures)),
    ])
}

fn sv_to_summary(val: Option<&ScriptValue>) -> test_runner::Summary {
    let Some(ScriptValue::Record(map)) = val else {
        return test_runner::empty_summary(());
    };
    let u = |k: &str| match map.get(k) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    };
    test_runner::Summary {
        passed: u("passed"),
        failed: u("failed"),
        skipped: u("skipped"),
        total_ms: u("total_ms"),
        failures: extract_kv_pairs(map.get("failures")),
    }
}

#[cfg(feature = "http")]
fn http_req_to_sv(r: &http::HttpRequest) -> ScriptValue {
    let hdrs = r
        .headers
        .iter()
        .map(|(k, v)| {
            ScriptValue::tuple(vec![ScriptValue::str(k.clone()), ScriptValue::str(v.clone())])
        })
        .collect();
    record([
        ("method", ScriptValue::str(r.method.clone())),
        ("url", ScriptValue::str(r.url.clone())),
        ("headers", ScriptValue::list(hdrs)),
        ("body", ScriptValue::str(r.body.clone())),
        ("timeout_ms", ScriptValue::U64(r.timeout_ms)),
    ])
}

#[cfg(feature = "http")]
fn sv_to_http_req(val: Option<&ScriptValue>) -> http::HttpRequest {
    let Some(ScriptValue::Record(map)) = val else {
        return http::req("GET".to_owned(), String::new());
    };
    http::HttpRequest {
        method: map
            .get("method")
            .map_or_else(|| "GET".to_owned(), sv_to_string),
        url: map.get("url").map(sv_to_string).unwrap_or_default(),
        headers: extract_kv_pairs(map.get("headers")),
        body: map.get("body").map(sv_to_string).unwrap_or_default(),
        timeout_ms: match map.get("timeout_ms") {
            Some(ScriptValue::U64(n)) => *n,
            Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(15_000),
            _ => 15_000,
        },
    }
}

#[cfg(feature = "http")]
fn http_resp_to_sv(r: http::HttpResponse) -> ScriptValue {
    let hdrs = r
        .headers
        .into_iter()
        .map(|(k, v)| ScriptValue::tuple(vec![ScriptValue::str(k), ScriptValue::str(v)]))
        .collect();
    record([
        ("status", ScriptValue::U64(u64::from(r.status))),
        ("headers", ScriptValue::list(hdrs)),
        ("body", ScriptValue::str(r.body)),
        ("error", ScriptValue::str(r.error)),
    ])
}

#[cfg(feature = "http")]
fn sv_to_http_resp(val: Option<&ScriptValue>) -> http::HttpResponse {
    let Some(ScriptValue::Record(map)) = val else {
        return http::HttpResponse {
            status: 0,
            headers: Vec::new(),
            body: String::new(),
            error: String::new(),
        };
    };
    let status = match map.get("status") {
        Some(ScriptValue::U64(n)) => u16::try_from(*n).unwrap_or(0),
        Some(ScriptValue::I64(n)) => u16::try_from(*n).unwrap_or(0),
        _ => 0,
    };
    http::HttpResponse {
        status,
        headers: extract_kv_pairs(map.get("headers")),
        body: map.get("body").map(sv_to_string).unwrap_or_default(),
        error: map.get("error").map(sv_to_string).unwrap_or_default(),
    }
}

#[cfg(feature = "http")]
fn bench_stats_to_sv(b: bench::BenchStats) -> ScriptValue {
    record([
        ("iterations", ScriptValue::U64(b.iterations)),
        ("ok_count", ScriptValue::U64(b.ok_count)),
        ("err_count", ScriptValue::U64(b.err_count)),
        ("total_ms", ScriptValue::U64(b.total_ms)),
        ("ops_per_sec_x100", ScriptValue::U64(b.ops_per_sec_x100)),
        ("p50_us", ScriptValue::U64(b.p50_us)),
        ("p95_us", ScriptValue::U64(b.p95_us)),
        ("p99_us", ScriptValue::U64(b.p99_us)),
        ("avg_bytes", ScriptValue::U64(b.avg_bytes)),
        ("errors", str_list(b.errors)),
    ])
}

#[cfg(feature = "http")]
fn ready_probe_to_sv(p: &supervisor::ReadyProbe) -> ScriptValue {
    match p {
        supervisor::ReadyProbe::None => record([("kind", ScriptValue::str("none"))]),
        supervisor::ReadyProbe::HttpGet {
            url,
            status,
            timeout_ms,
        } => record([
            ("kind", ScriptValue::str("http_get")),
            ("url", ScriptValue::str(url.clone())),
            ("status", ScriptValue::U64(u64::from(*status))),
            ("timeout_ms", ScriptValue::U64(*timeout_ms)),
        ]),
        supervisor::ReadyProbe::Exec {
            program,
            args,
            expect_contains,
            timeout_ms,
        } => record([
            ("kind", ScriptValue::str("exec")),
            ("program", ScriptValue::str(program.clone())),
            ("args", str_list(args.clone())),
            ("expect_contains", ScriptValue::str(expect_contains.clone())),
            ("timeout_ms", ScriptValue::U64(*timeout_ms)),
        ]),
    }
}

#[cfg(feature = "http")]
fn sv_to_ready_probe(val: Option<&ScriptValue>) -> supervisor::ReadyProbe {
    let Some(ScriptValue::Record(map)) = val else {
        return supervisor::ReadyProbe::None;
    };
    match map.get("kind").and_then(ScriptValue::as_str) {
        Some("http_get") => supervisor::ReadyProbe::HttpGet {
            url: map.get("url").map(sv_to_string).unwrap_or_default(),
            status: match map.get("status") {
                Some(ScriptValue::U64(n)) => u16::try_from(*n).unwrap_or(200),
                Some(ScriptValue::I64(n)) => u16::try_from(*n).unwrap_or(200),
                _ => 200,
            },
            timeout_ms: match map.get("timeout_ms") {
                Some(ScriptValue::U64(n)) => *n,
                Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(15_000),
                _ => 15_000,
            },
        },
        Some("exec") => supervisor::ReadyProbe::Exec {
            program: map.get("program").map(sv_to_string).unwrap_or_default(),
            args: extract_str_list(map.get("args")),
            expect_contains: map
                .get("expect_contains")
                .map(sv_to_string)
                .unwrap_or_default(),
            timeout_ms: match map.get("timeout_ms") {
                Some(ScriptValue::U64(n)) => *n,
                Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(15_000),
                _ => 15_000,
            },
        },
        _ => supervisor::ReadyProbe::None,
    }
}

#[cfg(feature = "http")]
fn service_spec_to_sv(s: &supervisor::ServiceSpec) -> ScriptValue {
    record([
        ("name", ScriptValue::str(s.name.clone())),
        ("cmd", cmd_spec_to_sv(&s.cmd)),
        ("ready", ready_probe_to_sv(&s.ready)),
    ])
}

#[cfg(feature = "http")]
fn sv_to_service_specs(val: Option<&ScriptValue>) -> Vec<supervisor::ServiceSpec> {
    let Some(ScriptValue::List(items)) = val else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let ScriptValue::Record(map) = item else {
                return None;
            };
            Some(supervisor::ServiceSpec {
                name: map.get("name").map(sv_to_string).unwrap_or_default(),
                cmd: sv_to_cmd_spec(map.get("cmd")),
                ready: sv_to_ready_probe(map.get("ready")),
            })
        })
        .collect()
}

#[cfg(feature = "http")]
fn sv_to_supervisor_config(val: Option<&ScriptValue>) -> supervisor::SupervisorConfig {
    let Some(ScriptValue::Record(map)) = val else {
        return supervisor::config(Vec::new(), true, 1_500, String::new());
    };
    supervisor::SupervisorConfig {
        services: sv_to_service_specs(map.get("services")),
        stop_on_first_exit: matches!(map.get("stop_on_first_exit"), Some(ScriptValue::Bool(true))),
        grace_ms: match map.get("grace_ms") {
            Some(ScriptValue::U64(n)) => *n,
            Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(1_500),
            _ => 1_500,
        },
        ready_banner: map
            .get("ready_banner")
            .map(sv_to_string)
            .unwrap_or_default(),
    }
}

fn parse_pipe_stage(stage: &ScriptValue) -> Result<(String, Vec<String>), String> {
    match stage {
        ScriptValue::Record(map) => {
            let cmd = map
                .get("cmd")
                .or_else(|| map.get("program"))
                .map(sv_to_string)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "pipe stage record missing non-empty `cmd` field".to_owned())?;
            let args = extract_str_list(map.get("args"));
            Ok((cmd, args))
        }
        ScriptValue::List(items) if !items.is_empty() => {
            let cmd = sv_to_string(&items[0]);
            let args = items[1..].iter().map(sv_to_string).collect();
            Ok((cmd, args))
        }
        _ => Err(
            "each Proc.pipe! stage must be `{ cmd: Str, args: List(Str) }` or `[\"cmd\", ...]`"
                .to_owned(),
        ),
    }
}

fn run_pipeline(raw_stages: &[ScriptValue]) -> ScriptValue {
    if raw_stages.is_empty() {
        return ScriptValue::err(ScriptValue::str("Proc.pipe! requires at least one stage"));
    }
    let mut stages = Vec::with_capacity(raw_stages.len());
    for raw in raw_stages {
        match parse_pipe_stage(raw) {
            Ok(parsed) => stages.push(parsed),
            Err(msg) => return ScriptValue::err(ScriptValue::str(msg)),
        }
    }

    let mut children: Vec<std::process::Child> = Vec::with_capacity(stages.len());
    let mut prev_stdout: Option<Stdio> = None;

    for (idx, (cmd, argv)) in stages.iter().enumerate() {
        let is_last = idx + 1 == stages.len();
        let mut command = Command::new(cmd);
        command.args(argv);
        if let Some(stdin_pipe) = prev_stdout.take() {
            command.stdin(stdin_pipe);
        } else {
            command.stdin(Stdio::null());
        }
        command.stdout(Stdio::piped());
        if is_last {
            command.stderr(Stdio::piped());
        } else {
            command.stderr(Stdio::inherit());
        }
        match command.spawn() {
            Ok(mut child) => {
                if !is_last {
                    prev_stdout = child.stdout.take().map(Stdio::from);
                }
                children.push(child);
            }
            Err(err) => {
                for mut prev in children {
                    let _ = prev.kill();
                    let _ = prev.wait();
                }
                return ScriptValue::err(ScriptValue::str(format!(
                    "pipeline stage #{idx} (`{cmd}`) failed to spawn: {err}"
                )));
            }
        }
    }

    let Some(last_child) = children.pop() else {
        return ScriptValue::err(ScriptValue::str("empty pipeline"));
    };
    let last_output = last_child.wait_with_output();
    for mut earlier in children {
        let _ = earlier.wait();
    }

    match last_output {
        Ok(out) => {
            let code = i64::from(out.status.code().unwrap_or(1));
            ScriptValue::ok(record([
                (
                    "stdout",
                    ScriptValue::str(String::from_utf8_lossy(&out.stdout).into_owned()),
                ),
                (
                    "stderr",
                    ScriptValue::str(String::from_utf8_lossy(&out.stderr).into_owned()),
                ),
                ("exit_code", ScriptValue::I64(code)),
                ("success", ScriptValue::Bool(out.status.success())),
            ]))
        }
        Err(err) => ScriptValue::err(ScriptValue::str(format!("pipeline failed: {err}"))),
    }
}

#[cfg(unix)]
fn extract_unix_mode(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::PermissionsExt as _;
    u64::from(meta.permissions().mode())
}

#[cfg(not(unix))]
fn extract_unix_mode(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_unix_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Fs.chmod! is only supported on Unix platforms",
    ))
}

#[cfg(unix)]
fn create_symlink(target: &Path, link_path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link_path)
}

#[cfg(not(unix))]
fn create_symlink(target: &Path, link_path: &Path) -> io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link_path)
    } else {
        std::os::windows::fs::symlink_file(target, link_path)
    }
}

fn eval_glob(pattern: &str) -> Result<Vec<String>, String> {
    if pattern.trim().is_empty() {
        return Err("Fs.glob! pattern must not be empty".to_owned());
    }
    let is_abs = pattern.starts_with('/');
    let segments: Vec<&str> = pattern
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let root = if is_abs {
        PathBuf::from("/")
    } else {
        PathBuf::from(".")
    };

    let mut results = Vec::new();
    glob_walk(&root, &segments, is_abs, &mut results);
    results.sort();
    results.dedup();
    Ok(results)
}

fn glob_walk(dir: &Path, segments: &[&str], is_abs: bool, out: &mut Vec<String>) {
    let Some((&first, rest)) = segments.split_first() else {
        if dir.exists() {
            out.push(format_glob_path(dir, is_abs));
        }
        return;
    };

    if first == "**" {
        glob_walk(dir, rest, is_abs, out);
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    glob_walk(&path, segments, is_abs, out);
                }
            }
        }
        return;
    }

    if !first.contains('*') && !first.contains('?') {
        let next = dir.join(first);
        if rest.is_empty() {
            if next.exists() || next.is_symlink() {
                out.push(format_glob_path(&next, is_abs));
            }
        } else if next.is_dir() {
            glob_walk(&next, rest, is_abs, out);
        }
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if wildcard_match(first, &fname) {
            let next = entry.path();
            if rest.is_empty() {
                out.push(format_glob_path(&next, is_abs));
            } else if next.is_dir() {
                glob_walk(&next, rest, is_abs, out);
            }
        }
    }
}

fn format_glob_path(path: &Path, is_abs: bool) -> String {
    let raw = path.to_string_lossy();
    if is_abs {
        raw.into_owned()
    } else {
        raw.strip_prefix("./").unwrap_or(&raw).to_owned()
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Executes a `roc-cli-std` Roc 0.1.0 script instantaneously via `roc-forge-eval`
/// and returns the Unix exit code (`0` for `Ok({})`, `code` for `Err(Exit(code))`).
pub fn run_roc_cli_script(
    module_name: &str,
    source: &str,
    argv: &[String],
    policy: CliHostPolicy,
    budget: EvalBudget,
    loader: Option<&dyn ModuleLoader>,
) -> Result<i32, ScriptError> {
    let mut host = HostRegistry::empty();
    register_cli_host(&mut host, policy);
    let ctx = ScriptContext {
        argv: argv.to_vec(),
        ..ScriptContext::default()
    };

    #[allow(clippy::default_trait_access)]
    let pipeline = ScriptPipeline::from_source(module_name, source)
        .verify(&Default::default(), Default::default())?
        .authorize(CapabilityProfile::Unrestricted)?;

    let mut eval = Evaluator::new(&host, &ctx, budget);
    if let Some(l) = loader {
        eval = eval.with_module_loader(l);
    }
    let env = eval.load_module(&pipeline)?;
    let entry_fn = if env.get("main!").is_some() {
        "main!"
    } else {
        "main"
    };
    let argv_sv = ScriptValue::list(argv.iter().map(|s| ScriptValue::str(s.clone())).collect());
    let outcome = eval.call_function(&env, entry_fn, &[argv_sv])?;

    match outcome.value {
        ScriptValue::I64(c) => Ok(i32::try_from(c).unwrap_or(1)),
        ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => match payload.first() {
            Some(ScriptValue::I64(c)) => Ok(i32::try_from(*c).unwrap_or(0)),
            _ => Ok(0),
        },
        ScriptValue::Tag { name, payload } if name.as_ref() == "Err" => {
            if let Some(ScriptValue::Tag {
                name: inner,
                payload: inner_payload,
            }) = payload.first()
                && inner.as_ref() == "Exit"
            {
                if let Some(msg) = inner_payload.get(1) {
                    let rendered = sv_to_string(msg);
                    if !rendered.is_empty() {
                        eprintln!("{rendered}");
                    }
                }
                return Ok(match inner_payload.first() {
                    Some(ScriptValue::I64(c)) => i32::try_from(*c).unwrap_or(1),
                    Some(ScriptValue::U64(c)) => i32::try_from(*c).unwrap_or(1),
                    _ => 1,
                });
            }
            Ok(1)
        }
        _ => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLI_DEMO_MAIN: &str = r#"
app [main!] { cli: platform "roc-cli-std" }

import cli.Args
import cli.Hash
import cli.Term

main! : List(Str) => Try({}, [Exit(I32)])
main! = |argv| {
    parsed = Args.parse(argv)
    if Args.has_any_flag(parsed, ["-h", "--help"]) {
        Term.println!("Usage: roc-cli-demo <words...>")
        return Ok({})
    }
    if parsed.positionals.is_empty() {
        Term.fail!("provide at least one word")
        return Err(Exit(2))
    }
    uniq = Set.from_list(parsed.positionals)
    joined = Str.join_with(parsed.positionals, ",")
    digest = Hash.sha256_hex(joined)
    Term.println!("count=${parsed.positionals.len().to_str()} unique=${uniq.len().to_str()} items=[${joined}] sha256=${digest}")
    Ok({})
}
"#;

    #[test]
    fn executes_cli_demo_roc_script_instantaneously_via_eval_host() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let err = Arc::new(Mutex::new(Vec::new()));
        let code = run_roc_cli_script(
            "CliDemo",
            CLI_DEMO_MAIN,
            &["--help".to_owned()],
            CliHostPolicy::with_capture(Arc::clone(&out), Arc::clone(&err)),
            EvalBudget::cli_default(),
            None,
        )
        .expect("--help runs cleanly");
        assert_eq!(code, 0);
        assert!(out.lock().unwrap()[0].contains("Usage: roc-cli-demo"));

        let out2 = Arc::new(Mutex::new(Vec::new()));
        let err2 = Arc::new(Mutex::new(Vec::new()));
        let code2 = run_roc_cli_script(
            "CliDemo",
            CLI_DEMO_MAIN,
            &[],
            CliHostPolicy::with_capture(Arc::clone(&out2), Arc::clone(&err2)),
            EvalBudget::cli_default(),
            None,
        )
        .expect("empty argv runs cleanly");
        assert_eq!(code2, 2);
        assert!(err2.lock().unwrap()[0].contains("provide at least one word"));

        let out3 = Arc::new(Mutex::new(Vec::new()));
        let err3 = Arc::new(Mutex::new(Vec::new()));
        let code3 = run_roc_cli_script(
            "CliDemo",
            CLI_DEMO_MAIN,
            &["alpha".to_owned(), "beta".to_owned(), "alpha".to_owned()],
            CliHostPolicy::with_capture(Arc::clone(&out3), Arc::clone(&err3)),
            EvalBudget::cli_default(),
            None,
        )
        .expect("words run cleanly");
        assert_eq!(code3, 0);
        let line = &out3.lock().unwrap()[0];
        assert!(
            line.starts_with("count=3 unique=2 items=[alpha,beta,alpha] sha256="),
            "unexpected output: {line}"
        );
        assert_eq!(line.split("sha256=").nth(1).map(str::len), Some(64));
    }

    #[test]
    fn enforces_fs_root_allowlist_in_script_host() {
        let mut reg = HostRegistry::empty();
        let policy = CliHostPolicy {
            allowed_fs_roots: Some(vec![PathBuf::from("/tmp/allowed-only")]),
            ..CliHostPolicy::default()
        };
        register_cli_host(&mut reg, policy);
        let err = reg
            .invoke(
                &ScriptContext::default(),
                "Fs",
                "read_utf8!",
                &[ScriptValue::str("/etc/passwd")],
            )
            .expect_err("path outside allowlist must be denied");
        assert_eq!(err.code(), "ERR_SCRIPT_CAPABILITY_DENIED");
    }

    #[test]
    fn higher_order_par_temp_and_test_combinators_execute_in_eval() {
        let src = r#"
app [main!] { ops: platform "roc-cli-std" }
import ops.Fs
import ops.Par
import ops.Path
import ops.Temp
import ops.Test

main! = |_argv| {
    mapped = Par.try_map!([1, 2, 3], |n| Ok(n * 10))?
    res = Temp.with_dir!("roc-eval-ho-", |dir| {
        p = Path.join(dir, "ok.txt")
        Fs.write_utf8!(p, "hello")?
        txt = Fs.read_utf8!(p)?
        Ok(txt)
    })?
    s0 = Test.empty_summary({})
    s1 = Test.run_case!("sample case", "", |_| Ok({}), s0)
    if mapped == [10, 20, 30] and res == "hello" and s1.passed == 1 {
        Ok({})
    } else {
        Err(Exit(9))
    }
}
"#;
        let code = run_roc_cli_script(
            "HigherOrderTest",
            src,
            &[],
            CliHostPolicy::unrestricted(),
            EvalBudget::cli_default(),
            None,
        )
        .expect("higher-order script runs");
        assert_eq!(code, 0);
    }
}
