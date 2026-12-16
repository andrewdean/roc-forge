//! Built-in portable & process-local CLI scripting host modules for `roc-forge`.
//!
//! Modules exposed here are available to every `roc-forge eval`, `roc-forge run`, `roc-forge repl`,
//! and `roc-forge test --engine=eval` invocation without needing external plugins:
//! - `Term`, `Stdout`, `Stderr` — terminal & basic-cli I/O
//! - `Args`, `Env` — CLI arguments and environment
//! - `Fs`, `Path` — portable filesystem, metadata, symlink, chmod, and glob operations
//! - `Proc` — in-process subprocess execution, pipelines, TTY status, and `PATH` lookup
//! - `Sys` — process-local OS identity (`os`, `arch`, `pid`, `hostname`, `chdir`, `cpu_count`)
//! - `Time` — Unix epoch timestamps and sleep
//! - `Json` — structured JSON parsing & serialization to/from Roc values
//! - `Hash` — SHA-256 hashing

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use roc_forge_script::{HostRegistry, ScriptValue, sha256_hex};

/// Built-in CLI host modules automatically imported in `roc-forge eval` and `roc-forge repl`.
pub const BUILTIN_CLI_MODULES: &[&str] = &[
    "Term", "Stdout", "Stderr", "Args", "Env", "Fs", "Path", "Proc", "Sys", "Time", "Json",
    "Hash",
];

/// Builds the built-in CLI scripting host (`Term`, `Stdout`, `Stderr`, `Args`, `Env`, `Fs`,
/// `Path`, `Proc`, `Sys`, `Time`, `Json`, `Hash`).
pub fn build_cli_host(run_args: Vec<String>) -> HostRegistry {
    let mut reg = HostRegistry::empty();
    register_term_and_stdio(&mut reg);
    register_args_and_env(&mut reg, run_args);
    register_fs(&mut reg);
    register_path(&mut reg);
    register_proc(&mut reg);
    register_sys(&mut reg);
    register_time(&mut reg);
    register_json(&mut reg);
    register_hash(&mut reg);
    reg
}

fn register_term_and_stdio(reg: &mut HostRegistry) {
    // Term.*
    reg.register("Term", "println", |_ctx, args| {
        let line = args.first().map_or(String::new(), script_val_display);
        println!("{line}");
        Ok(ScriptValue::Unit)
    });
    reg.register("Term", "print", |_ctx, args| {
        let text = args.first().map_or(String::new(), script_val_display);
        print!("{text}");
        let _ = io::stdout().flush();
        Ok(ScriptValue::Unit)
    });
    reg.register("Term", "eprintln", |_ctx, args| {
        let line = args.first().map_or(String::new(), script_val_display);
        eprintln!("{line}");
        Ok(ScriptValue::Unit)
    });
    reg.register("Term", "is_tty", |_ctx, _args| {
        Ok(ScriptValue::Bool(io::IsTerminal::is_terminal(&io::stdout())))
    });

    // Stdout.* / Stderr.* (Roc 0.1.0 basic-cli tutorial compatibility)
    reg.register("Stdout", "line", |_ctx, args| {
        let line = args.first().map_or(String::new(), script_val_display);
        println!("{line}");
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
    reg.register("Stdout", "write", |_ctx, args| {
        let text = args.first().map_or(String::new(), script_val_display);
        print!("{text}");
        let _ = io::stdout().flush();
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
    reg.register("Stderr", "line", |_ctx, args| {
        let line = args.first().map_or(String::new(), script_val_display);
        eprintln!("{line}");
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
    reg.register("Stderr", "write", |_ctx, args| {
        let text = args.first().map_or(String::new(), script_val_display);
        eprint!("{text}");
        let _ = io::stderr().flush();
        Ok(ScriptValue::ok(ScriptValue::Unit))
    });
}

fn register_args_and_env(reg: &mut HostRegistry, run_args: Vec<String>) {
    // Args.*
    let argv_for_all = run_args.clone();
    reg.register("Args", "all", move |_ctx, _args| {
        Ok(ScriptValue::list(
            argv_for_all
                .iter()
                .map(|a| ScriptValue::str(a.clone()))
                .collect(),
        ))
    });
    reg.register("Args", "parse", move |_ctx, args| {
        let raw_argv: Vec<String> = match args.first() {
            Some(ScriptValue::List(items)) => items.iter().map(script_val_display).collect(),
            _ => run_args.clone(),
        };
        Ok(parse_cli_argv(&raw_argv))
    });

    // Env.*
    reg.register("Env", "var", |_ctx, args| {
        let key = args.first().map_or(String::new(), script_val_display);
        match env::var(&key) {
            Ok(v) => Ok(ScriptValue::ok(ScriptValue::str(v))),
            Err(_) => Ok(ScriptValue::err(ScriptValue::tag("NotFound", Vec::new()))),
        }
    });
    reg.register("Env", "all", |_ctx, _args| {
        let pairs: Vec<ScriptValue> = env::vars()
            .map(|(k, v)| ScriptValue::tuple(vec![ScriptValue::str(k), ScriptValue::str(v)]))
            .collect();
        Ok(ScriptValue::list(pairs))
    });
    reg.register("Env", "cwd", |_ctx, _args| match env::current_dir() {
        Ok(p) => Ok(ScriptValue::ok(ScriptValue::str(
            p.to_string_lossy().into_owned(),
        ))),
        Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
    });
}

fn register_fs(reg: &mut HostRegistry) {
    reg.register("Fs", "read_utf8", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        match fs::read_to_string(&path) {
            Ok(text) => Ok(ScriptValue::ok(ScriptValue::str(text))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "write_utf8", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        let content = args.get(1).map_or(String::new(), script_val_display);
        match fs::write(&path, content) {
            Ok(()) => Ok(ScriptValue::ok(ScriptValue::Unit)),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "append_utf8", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        let content = args.get(1).map_or(String::new(), script_val_display);
        let res = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(content.as_bytes()));
        Ok(io_unit_result(res))
    });
    reg.register("Fs", "exists", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        Ok(ScriptValue::Bool(Path::new(&path).exists()))
    });
    reg.register("Fs", "list_dir", |_ctx, args| {
        let path = args.first().map_or_else(|| ".".to_owned(), script_val_display);
        match fs::read_dir(&path) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                Ok(ScriptValue::ok(ScriptValue::list(
                    names.into_iter().map(ScriptValue::str).collect(),
                )))
            }
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "stat", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                let ft = meta.file_type();
                let is_symlink = ft.is_symlink();
                // For symlinks, also inspect target metadata when available for size/type.
                let target_meta = if is_symlink {
                    fs::metadata(&path).ok()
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
                    ("size", ScriptValue::U64(eff.len())),
                    ("is_file", ScriptValue::Bool(eff.is_file())),
                    ("is_dir", ScriptValue::Bool(eff.is_dir())),
                    ("is_symlink", ScriptValue::Bool(is_symlink)),
                    ("readonly", ScriptValue::Bool(eff.permissions().readonly())),
                    ("mode", ScriptValue::U64(mode)),
                    ("modified_ms", ScriptValue::U64(modified_ms)),
                ])))
            }
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "mkdir_p", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        Ok(io_unit_result(fs::create_dir_all(&path)))
    });
    reg.register("Fs", "rm", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        let p = Path::new(&path);
        let res = if p.is_dir() && !p.is_symlink() {
            fs::remove_dir(p)
        } else {
            fs::remove_file(p)
        };
        Ok(io_unit_result(res))
    });
    reg.register("Fs", "rm_rf", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        let p = Path::new(&path);
        let res = if !p.exists() && !p.is_symlink() {
            Ok(())
        } else if p.is_dir() && !p.is_symlink() {
            fs::remove_dir_all(p)
        } else {
            fs::remove_file(p)
        };
        Ok(io_unit_result(res))
    });
    reg.register("Fs", "rename", |_ctx, args| {
        let from = args.first().map_or(String::new(), script_val_display);
        let to = args.get(1).map_or(String::new(), script_val_display);
        Ok(io_unit_result(fs::rename(&from, &to)))
    });
    reg.register("Fs", "copy", |_ctx, args| {
        let from = args.first().map_or(String::new(), script_val_display);
        let to = args.get(1).map_or(String::new(), script_val_display);
        match fs::copy(&from, &to) {
            Ok(bytes) => Ok(ScriptValue::ok(ScriptValue::U64(bytes))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "symlink", |_ctx, args| {
        let target = args.first().map_or(String::new(), script_val_display);
        let link_path = args.get(1).map_or(String::new(), script_val_display);
        Ok(io_unit_result(create_symlink(
            Path::new(&target),
            Path::new(&link_path),
        )))
    });
    reg.register("Fs", "read_link", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        match fs::read_link(&path) {
            Ok(target) => Ok(ScriptValue::ok(ScriptValue::str(
                target.to_string_lossy().into_owned(),
            ))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "chmod", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        let Some(mode) = args.get(1).and_then(script_val_u32) else {
            return Ok(ScriptValue::err(ScriptValue::str(
                "Fs.chmod! expects a numeric permission mode (e.g. 493 for 0o755)",
            )));
        };
        Ok(io_unit_result(set_unix_mode(Path::new(&path), mode)))
    });
    reg.register("Fs", "canonicalize", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        match fs::canonicalize(&path) {
            Ok(p) => Ok(ScriptValue::ok(ScriptValue::str(
                p.to_string_lossy().into_owned(),
            ))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Fs", "temp_dir", |_ctx, _args| {
        Ok(ScriptValue::str(
            env::temp_dir().to_string_lossy().into_owned(),
        ))
    });
    reg.register("Fs", "glob", |_ctx, args| {
        let pattern = args.first().map_or(String::new(), script_val_display);
        match eval_glob(&pattern) {
            Ok(matches) => Ok(ScriptValue::ok(ScriptValue::list(
                matches.into_iter().map(ScriptValue::str).collect(),
            ))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err))),
        }
    });
}

fn register_path(reg: &mut HostRegistry) {
    reg.register("Path", "join", |_ctx, args| {
        let a = args.first().map_or(String::new(), script_val_display);
        let b = args.get(1).map_or(String::new(), script_val_display);
        Ok(ScriptValue::str(
            Path::new(&a).join(&b).to_string_lossy().into_owned(),
        ))
    });
    reg.register("Path", "basename", |_ctx, args| {
        let a = args.first().map_or(String::new(), script_val_display);
        let name = Path::new(&a)
            .file_name()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        Ok(ScriptValue::str(name))
    });
    reg.register("Path", "dirname", |_ctx, args| {
        let a = args.first().map_or(String::new(), script_val_display);
        let parent = Path::new(&a)
            .parent()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        Ok(ScriptValue::str(parent))
    });
    reg.register("Path", "ext", |_ctx, args| {
        let a = args.first().map_or(String::new(), script_val_display);
        let ext = Path::new(&a)
            .extension()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        Ok(ScriptValue::str(ext))
    });
}

fn register_proc(reg: &mut HostRegistry) {
    // Proc.run!(cmd, args) -> Try({ stdout, stderr, exit_code, success }, Str)
    reg.register("Proc", "run", |_ctx, args| {
        let cmd = args.first().map_or(String::new(), script_val_display);
        let argv = args.get(1).map(extract_str_list).unwrap_or_default();
        Ok(run_captured_command(&cmd, &argv, &[], None))
    });

    // Proc.run_env!(cmd, args, env_map_or_pairs) -> Try({ stdout, stderr, exit_code, success }, Str)
    reg.register("Proc", "run_env", |_ctx, args| {
        let cmd = args.first().map_or(String::new(), script_val_display);
        let argv = args.get(1).map(extract_str_list).unwrap_or_default();
        let envs = args.get(2).map(extract_env_pairs).unwrap_or_default();
        let cwd = args.get(3).map(script_val_display).filter(|s| !s.is_empty());
        Ok(run_captured_command(&cmd, &argv, &envs, cwd.as_deref()))
    });

    // Proc.shell!(command) -> Try({ stdout, stderr, exit_code, success }, Str)
    reg.register("Proc", "shell", |_ctx, args| {
        let command = args.first().map_or(String::new(), script_val_display);
        #[cfg(unix)]
        let (shell, flag) = ("/bin/sh", "-c");
        #[cfg(windows)]
        let (shell, flag) = ("cmd", "/C");
        Ok(run_captured_command(
            shell,
            &[flag.to_owned(), command],
            &[],
            None,
        ))
    });

    // Proc.status!(cmd, args) -> Try(I64, Str) (inherits live TTY stdin/stdout/stderr)
    reg.register("Proc", "status", |_ctx, args| {
        let cmd = args.first().map_or(String::new(), script_val_display);
        let argv = args.get(1).map(extract_str_list).unwrap_or_default();
        match Command::new(&cmd).args(&argv).status() {
            Ok(st) => Ok(ScriptValue::ok(ScriptValue::I64(i64::from(
                st.code().unwrap_or(1),
            )))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(format!(
                "failed to run `{cmd}`: {err}"
            )))),
        }
    });

    // Proc.pipe!(stages) -> Try({ stdout, stderr, exit_code, success }, Str)
    // `stages` is List({ cmd: Str, args: List(Str) }) or List(List(Str))
    reg.register("Proc", "pipe", |_ctx, args| {
        let Some(ScriptValue::List(raw_stages)) = args.first() else {
            return Ok(ScriptValue::err(ScriptValue::str(
                "Proc.pipe! expects a non-empty list of stages (`[{ cmd, args }, ...]` or `[[\"cmd\", \"arg\"], ...]`)",
            )));
        };
        Ok(run_pipeline(raw_stages))
    });

    // Proc.which(name) -> Try(Str, [NotFound])
    reg.register("Proc", "which", |_ctx, args| {
        let name = args.first().map_or(String::new(), script_val_display);
        match find_executable_on_path(&name) {
            Some(path) => Ok(ScriptValue::ok(ScriptValue::str(
                path.to_string_lossy().into_owned(),
            ))),
            None => Ok(ScriptValue::err(ScriptValue::tag("NotFound", Vec::new()))),
        }
    });
}

fn register_sys(reg: &mut HostRegistry) {
    reg.register("Sys", "os", |_ctx, _args| {
        Ok(ScriptValue::str(env::consts::OS))
    });
    reg.register("Sys", "arch", |_ctx, _args| {
        Ok(ScriptValue::str(env::consts::ARCH))
    });
    reg.register("Sys", "pid", |_ctx, _args| {
        Ok(ScriptValue::U64(u64::from(std::process::id())))
    });
    reg.register("Sys", "cpu_count", |_ctx, _args| {
        let count = thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        Ok(ScriptValue::U64(count as u64))
    });
    reg.register("Sys", "chdir", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        Ok(io_unit_result(env::set_current_dir(&path)))
    });
    reg.register("Sys", "hostname", |_ctx, _args| {
        if let Ok(h) = env::var("HOSTNAME")
            && !h.trim().is_empty()
        {
            return Ok(ScriptValue::ok(ScriptValue::str(h.trim().to_owned())));
        }
        if let Ok(h) = fs::read_to_string("/etc/hostname")
            && !h.trim().is_empty()
        {
            return Ok(ScriptValue::ok(ScriptValue::str(h.trim().to_owned())));
        }
        match Command::new("hostname").output() {
            Ok(out) if out.status.success() => {
                let h = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                Ok(ScriptValue::ok(ScriptValue::str(h)))
            }
            Ok(out) => Ok(ScriptValue::err(ScriptValue::str(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
}

fn register_time(reg: &mut HostRegistry) {
    reg.register("Time", "now_ms", |_ctx, _args| {
        let ms = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        Ok(ScriptValue::U64(ms))
    });
    reg.register("Time", "now_secs", |_ctx, _args| {
        let secs = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Ok(ScriptValue::U64(secs))
    });
    reg.register("Time", "sleep_ms", |_ctx, args| {
        let ms = args.first().and_then(script_val_u64).unwrap_or(0);
        thread::sleep(Duration::from_millis(ms));
        Ok(ScriptValue::Unit)
    });
}

fn register_json(reg: &mut HostRegistry) {
    reg.register("Json", "parse", |_ctx, args| {
        let raw = args.first().map_or(String::new(), script_val_display);
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(v) => Ok(ScriptValue::ok(ScriptValue::from_json(&v))),
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });
    reg.register("Json", "stringify", |_ctx, args| {
        let val = args.first().unwrap_or(&ScriptValue::Unit);
        let rendered =
            serde_json::to_string(&val.to_json()).unwrap_or_else(|_| "null".to_owned());
        Ok(ScriptValue::str(rendered))
    });
    reg.register("Json", "stringify_pretty", |_ctx, args| {
        let val = args.first().unwrap_or(&ScriptValue::Unit);
        let rendered =
            serde_json::to_string_pretty(&val.to_json()).unwrap_or_else(|_| "null".to_owned());
        Ok(ScriptValue::str(rendered))
    });
}

fn register_hash(reg: &mut HostRegistry) {
    reg.register("Hash", "sha256_utf8", |_ctx, args| {
        let text = args.first().map_or(String::new(), script_val_display);
        Ok(ScriptValue::str(sha256_hex(text.as_bytes())))
    });
}

// --- Helpers ---

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn io_unit_result(res: io::Result<()>) -> ScriptValue {
    match res {
        Ok(()) => ScriptValue::ok(ScriptValue::Unit),
        Err(err) => ScriptValue::err(ScriptValue::str(err.to_string())),
    }
}

pub(crate) fn script_val_display(val: &ScriptValue) -> String {
    match val {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn script_val_u64(val: &ScriptValue) -> Option<u64> {
    match val {
        ScriptValue::U64(n) => Some(*n),
        ScriptValue::I64(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

fn script_val_u32(val: &ScriptValue) -> Option<u32> {
    script_val_u64(val).and_then(|n| u32::try_from(n).ok())
}

fn extract_str_list(val: &ScriptValue) -> Vec<String> {
    match val {
        ScriptValue::List(items) | ScriptValue::Tuple(items) => {
            items.iter().map(script_val_display).collect()
        }
        other => vec![script_val_display(other)],
    }
}

fn extract_env_pairs(val: &ScriptValue) -> Vec<(String, String)> {
    match val {
        ScriptValue::Record(map) => map
            .iter()
            .map(|(k, v)| (k.to_string(), script_val_display(v)))
            .collect(),
        ScriptValue::List(items) => items
            .iter()
            .filter_map(|item| match item {
                ScriptValue::Tuple(pair) if pair.len() == 2 => {
                    Some((script_val_display(&pair[0]), script_val_display(&pair[1])))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn run_captured_command(
    cmd: &str,
    argv: &[String],
    envs: &[(String, String)],
    cwd: Option<&str>,
) -> ScriptValue {
    let mut command = Command::new(cmd);
    command.args(argv);
    for (k, v) in envs {
        command.env(k, v);
    }
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    match command.output() {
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
        Err(err) => ScriptValue::err(ScriptValue::str(format!("failed to run `{cmd}`: {err}"))),
    }
}

fn parse_pipe_stage(stage: &ScriptValue) -> Result<(String, Vec<String>), String> {
    match stage {
        ScriptValue::Record(map) => {
            let cmd = map
                .get("cmd")
                .map(script_val_display)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "pipe stage record missing non-empty `cmd` field".to_owned())?;
            let args = map.get("args").map(extract_str_list).unwrap_or_default();
            Ok((cmd, args))
        }
        ScriptValue::List(items) if !items.is_empty() => {
            let cmd = script_val_display(&items[0]);
            let args = items[1..].iter().map(script_val_display).collect();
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

fn find_executable_on_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let candidate = Path::new(name);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(name);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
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

fn parse_cli_argv(argv: &[String]) -> ScriptValue {
    let mut flags: Vec<ScriptValue> = Vec::new();
    let mut positionals: Vec<ScriptValue> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let cur = &argv[i];
        if let Some(rest) = cur.strip_prefix("--") {
            if let Some((k, v)) = rest.split_once('=') {
                flags.push(ScriptValue::tuple(vec![
                    ScriptValue::str(k.to_owned()),
                    ScriptValue::str(v.to_owned()),
                ]));
            } else if argv.get(i + 1).is_some_and(|n| !n.starts_with('-')) {
                flags.push(ScriptValue::tuple(vec![
                    ScriptValue::str(rest.to_owned()),
                    ScriptValue::str(argv[i + 1].clone()),
                ]));
                i += 1;
            } else {
                flags.push(ScriptValue::tuple(vec![
                    ScriptValue::str(rest.to_owned()),
                    ScriptValue::str("true"),
                ]));
            }
        } else {
            positionals.push(ScriptValue::str(cur.clone()));
        }
        i += 1;
    }
    record([
        ("flags", ScriptValue::list(flags)),
        ("positionals", ScriptValue::list(positionals)),
    ])
}

/// Pure-Rust recursive glob supporting `*`, `?`, and `**` segments.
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
        // Zero directories matched by `**`
        glob_walk(dir, rest, is_abs, out);
        // One or more directories matched by `**`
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

#[cfg(test)]
mod tests {
    use super::*;
    use roc_forge_script::ScriptContext;

    #[test]
    fn proc_run_pipe_which_sys_time_json_and_fs_work_end_to_end() {
        let host = build_cli_host(vec!["--flag=1".to_owned(), "pos".to_owned()]);
        let ctx = ScriptContext::default();

        // Sys.*
        let os = host.invoke(&ctx, "Sys", "os", &[]).expect("Sys.os");
        assert!(!os.as_str().unwrap_or("").is_empty());
        let pid = host.invoke(&ctx, "Sys", "pid", &[]).expect("Sys.pid");
        assert_eq!(pid, ScriptValue::U64(u64::from(std::process::id())));
        let cpus = host
            .invoke(&ctx, "Sys", "cpu_count", &[])
            .expect("Sys.cpu_count");
        assert!(matches!(cpus, ScriptValue::U64(n) if n >= 1));

        // Time.*
        let now_ms = host
            .invoke(&ctx, "Time", "now_ms", &[])
            .expect("Time.now_ms");
        assert!(matches!(now_ms, ScriptValue::U64(n) if n > 1_700_000_000_000));

        // Json.*
        let parsed = host
            .invoke(
                &ctx,
                "Json",
                "parse",
                &[ScriptValue::str(r#"{"a":42,"xs":[1,2]}"#)],
            )
            .expect("Json.parse");
        let ScriptValue::Tag { name, payload } = parsed else {
            panic!("expected Ok");
        };
        assert_eq!(name.as_ref(), "Ok");
        let roundtrip = host
            .invoke(&ctx, "Json", "stringify", &[payload[0].clone()])
            .expect("Json.stringify");
        assert_eq!(roundtrip.as_str(), Some(r#"{"a":42,"xs":[1,2]}"#));

        // Proc.which + Proc.run + Proc.pipe
        let which_sh = host
            .invoke(&ctx, "Proc", "which", &[ScriptValue::str("sh")])
            .expect("Proc.which");
        assert!(matches!(which_sh, ScriptValue::Tag { ref name, .. } if name.as_ref() == "Ok"));

        let piped = host
            .invoke(
                &ctx,
                "Proc",
                "pipe",
                &[ScriptValue::list(vec![
                    ScriptValue::list(vec![ScriptValue::str("printf"), ScriptValue::str("b\na\nc\n")]),
                    ScriptValue::list(vec![ScriptValue::str("sort")]),
                ])],
            )
            .expect("Proc.pipe");
        let ScriptValue::Tag { name, payload } = piped else {
            panic!("expected Ok from Proc.pipe");
        };
        assert_eq!(name.as_ref(), "Ok");
        let rec = payload[0].as_record().expect("record");
        assert_eq!(rec.get("stdout").and_then(ScriptValue::as_str), Some("a\nb\nc\n"));
        assert_eq!(rec.get("success"), Some(&ScriptValue::Bool(true)));

        // Extended Fs.* + glob
        let tmp = env::temp_dir().join(format!("roc-forge-cli-host-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let sub = tmp.join("nested");
        let _ = host
            .invoke(
                &ctx,
                "Fs",
                "mkdir_p",
                &[ScriptValue::str(sub.to_string_lossy().into_owned())],
            )
            .expect("mkdir_p");
        let fpath = sub.join("hello.txt");
        let _ = host
            .invoke(
                &ctx,
                "Fs",
                "write_utf8",
                &[
                    ScriptValue::str(fpath.to_string_lossy().into_owned()),
                    ScriptValue::str("hi"),
                ],
            )
            .expect("write");
        let _ = host
            .invoke(
                &ctx,
                "Fs",
                "append_utf8",
                &[
                    ScriptValue::str(fpath.to_string_lossy().into_owned()),
                    ScriptValue::str(" roc"),
                ],
            )
            .expect("append");
        assert_eq!(fs::read_to_string(&fpath).expect("read"), "hi roc");

        let st = host
            .invoke(
                &ctx,
                "Fs",
                "stat",
                &[ScriptValue::str(fpath.to_string_lossy().into_owned())],
            )
            .expect("stat");
        let ScriptValue::Tag { name, payload } = st else {
            panic!("expected Ok stat");
        };
        assert_eq!(name.as_ref(), "Ok");
        let st_rec = payload[0].as_record().expect("stat rec");
        assert_eq!(st_rec.get("size"), Some(&ScriptValue::U64(6)));
        assert_eq!(st_rec.get("is_file"), Some(&ScriptValue::Bool(true)));

        let glob_pat = format!("{}/**/*.txt", tmp.display());
        let globbed = host
            .invoke(&ctx, "Fs", "glob", &[ScriptValue::str(glob_pat)])
            .expect("glob");
        let ScriptValue::Tag { name, payload } = globbed else {
            panic!("expected Ok glob");
        };
        assert_eq!(name.as_ref(), "Ok");
        let found = payload[0].as_list().expect("glob list");
        assert_eq!(found.len(), 1);

        let _ = host
            .invoke(
                &ctx,
                "Fs",
                "rm_rf",
                &[ScriptValue::str(tmp.to_string_lossy().into_owned())],
            )
            .expect("rm_rf");
        assert!(!tmp.exists());
    }
}
