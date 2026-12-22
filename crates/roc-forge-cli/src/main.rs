mod cli_host;
mod extension_host;
mod scaffold;
mod script_cli;
mod service_cli;
mod synth_cli;

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io::{Read as _, Write as _};
use std::marker::PhantomData;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use roc_forge_bindgen::{generate_roc_extern, parse_ts_exports};
use roc_forge_codegen::options::CodegenOptions;
use roc_forge_codegen::runtime::{
    ROC_RUNTIME_JS, ROC_RUNTIME_TS, ROC_WEB_COMPONENT_JS, ROC_WEB_COMPONENT_TS,
};
use roc_forge_codegen::rust_diag::{
    RemappedRustDiagnostic, extract_cargo_executable, remap_cargo_json_errors,
};
use roc_forge_codegen::sourcemap::build_source_map;
use roc_forge_codegen::{EmitResult, emit_module, emit_module_with_source};
use roc_forge_hir::{
    ConfigError, EmitTarget, HirError, HirModule, Int64Mode, ProjectConfig, lower_module,
    to_pascal_case, to_snake_case,
};
use roc_forge_syntax::{ModuleFile, SyntaxError, parse_module};
use roc_forge_types::{SemanticDiagnostic, TypedModule, check_semantics, typecheck_module};
use extension_host::{
    ExtensionPolicy, run_ext_build, run_ext_disable, run_ext_enable, run_ext_info, run_ext_init,
    run_ext_install,
};
use roc_forge_wasm::WasmCompileMode;
use scaffold::{InitMode, UiPreset, plan_scaffold, sync_std_package, write_scaffold};
use script_cli::{
    EvalOutputFormat, ScriptEngine, build_wasm_file, parse_wasm_backend, run_eval_inline,
    run_eval_script,
    run_eval_tests, run_ext_list, run_repl, run_wasm_script,
};

// --- Typestate Compiler Pipeline ---

struct Parsed;
struct Resolved;
struct Typed;

struct Pipeline<State, Payload> {
    module_name: String,
    source: String,
    payload: Payload,
    _state: PhantomData<State>,
}

impl Pipeline<Parsed, ModuleFile> {
    fn parse(module_name: String, source: &str) -> Result<Self, CliError> {
        let ast = parse_module(source).map_err(|err| CliError::Syntax {
            file: module_name.clone(),
            source: source.to_string(),
            err,
        })?;
        Ok(Self {
            module_name,
            source: source.to_string(),
            payload: ast,
            _state: PhantomData,
        })
    }

    fn resolve(self, config: &ProjectConfig) -> Result<Pipeline<Resolved, HirModule>, CliError> {
        let hir = lower_module(self.module_name.clone(), &self.payload, config).map_err(|err| {
            CliError::Hir {
                file: self.module_name.clone(),
                source: self.source.clone(),
                err,
            }
        })?;
        Ok(Pipeline {
            module_name: self.module_name,
            source: self.source,
            payload: hir,
            _state: PhantomData,
        })
    }
}

impl Pipeline<Resolved, HirModule> {
    fn typecheck(self, int64: Int64Mode) -> Result<Pipeline<Typed, TypedModule>, CliError> {
        let typed = typecheck_module(self.payload, int64);
        let diagnostics = check_semantics(&typed);
        if !diagnostics.is_empty() {
            return Err(CliError::Semantic {
                file: self.module_name,
                source: self.source,
                diagnostics,
            });
        }
        Ok(Pipeline {
            module_name: self.module_name,
            source: self.source,
            payload: typed,
            _state: PhantomData,
        })
    }
}

impl Pipeline<Typed, TypedModule> {
    fn emit(self, opts: &CodegenOptions, config: &ProjectConfig) -> EmitResult {
        let component = config.component_for_module(&self.module_name);
        emit_module_with_source(&self.payload, opts, component, Some(&self.source))
    }
}

// --- Parse-Don't-Validate CLI Command ADT ---

#[derive(Debug, Clone)]
enum CliCommand {
    Help,
    Init {
        dir: PathBuf,
        mode: InitMode,
        force: bool,
    },
    Stubs {
        dir: PathBuf,
        rust: bool,
    },
    Build {
        input: PathBuf,
        out_dir: Option<PathBuf>,
        emit: Option<EmitTarget>,
        int64: Option<Int64Mode>,
        sourcemap: bool,
        bin: bool,
        wasm: bool,
        wasm_backend: WasmCompileMode,
        release: bool,
        config_path: Option<PathBuf>,
    },
    Check {
        input: PathBuf,
        emit: Option<EmitTarget>,
        config_path: Option<PathBuf>,
    },
    Test {
        input: PathBuf,
        emit: Option<EmitTarget>,
        engine: Option<ScriptEngine>,
        int64: Option<Int64Mode>,
        config_path: Option<PathBuf>,
        ext_policy: ExtensionPolicy,
    },
    Run {
        input: PathBuf,
        emit: Option<EmitTarget>,
        engine: Option<ScriptEngine>,
        wasm_backend: WasmCompileMode,
        entry_fn: Option<String>,
        release: bool,
        config_path: Option<PathBuf>,
        ext_policy: ExtensionPolicy,
        run_args: Vec<String>,
    },
    Eval {
        expr: String,
        config_path: Option<PathBuf>,
        ext_policy: ExtensionPolicy,
        output_format: EvalOutputFormat,
        run_args: Vec<String>,
    },
    Repl {
        config_path: Option<PathBuf>,
        ext_policy: ExtensionPolicy,
    },
    Synth {
        args: Vec<String>,
    },
    ExtList {
        config_path: Option<PathBuf>,
    },
    ExtInfo {
        name: String,
        config_path: Option<PathBuf>,
    },
    ExtEnable {
        names: Vec<String>,
        local: bool,
        config_path: Option<PathBuf>,
    },
    ExtDisable {
        names: Vec<String>,
        local: bool,
        config_path: Option<PathBuf>,
    },
    ExtInit {
        name: String,
        dir: PathBuf,
        force: bool,
    },
    ExtBuild {
        dir: PathBuf,
        features: Option<String>,
        ext_bin: Option<String>,
    },
    ExtInstall {
        dir: PathBuf,
        features: Option<String>,
        ext_bin: Option<String>,
    },
    Bindgen {
        input: PathBuf,
        module_name: Option<String>,
        from: Option<String>,
        out_dir: Option<PathBuf>,
    },
    Watch {
        input: PathBuf,
        out_dir: Option<PathBuf>,
        emit: Option<EmitTarget>,
        int64: Option<Int64Mode>,
        sourcemap: bool,
        check_rust: bool,
        interval_ms: u64,
        config_path: Option<PathBuf>,
        exec_cmd: Option<String>,
        notify_url: Option<String>,
    },
    Serve(service_cli::ServeArgs),
    Proto(service_cli::ProtoArgs),
    BuildService(service_cli::BuildServiceArgs),
    Lsp,
}

#[derive(Debug)]
enum CliError {
    Usage(String),
    Io(std::io::Error),
    Config(ConfigError),
    Syntax {
        file: String,
        source: String,
        err: SyntaxError,
    },
    Hir {
        file: String,
        source: String,
        err: HirError,
    },
    Semantic {
        file: String,
        source: String,
        diagnostics: Vec<SemanticDiagnostic>,
    },
    RustCompile {
        diagnostics: Vec<String>,
    },
    Script(roc_forge_script::ScriptError),
    TestFailed(i32),
    RunFailed(i32),
}

impl From<roc_forge_script::ScriptError> for CliError {
    fn from(value: roc_forge_script::ScriptError) -> Self {
        Self::Script(value)
    }
}

impl From<std::io::Error> for CliError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<ConfigError> for CliError {
    fn from(value: ConfigError) -> Self {
        Self::Config(value)
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) => write!(f, "{msg}\n\n{USAGE}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Config(err) => write!(f, "config error: {err}"),
            Self::Syntax { file, source, err } => write!(f, "{}", err.format_with_source(file, source)),
            Self::Hir { file, source, err } => match err {
                HirError::DuplicateBinding { name, span } => write!(
                    f,
                    "{}",
                    span.format_diagnostic(
                        file,
                        source,
                        "resolution error",
                        &format!("duplicate binding `{name}`")
                    )
                ),
            },
            Self::Semantic {
                file,
                source,
                diagnostics,
            } => {
                for (idx, diag) in diagnostics.iter().enumerate() {
                    if idx > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{}", diag.format_with_source(file, source))?;
                }
                Ok(())
            }
            Self::RustCompile { diagnostics } => {
                for (idx, d) in diagnostics.iter().enumerate() {
                    if idx > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{d}")?;
                }
                Ok(())
            }
            Self::Script(err) => write!(f, "{err}"),
            Self::TestFailed(code) => write!(f, "test runner exited with status {code}"),
            Self::RunFailed(code) => write!(f, "program exited with status {code}"),
        }
    }
}

const USAGE: &str = "\
roc-forge — Roc 0.1.0 to TypeScript / JavaScript / Web Components / Rust transpiler

USAGE:
  roc-forge init    [dir] [--template web-component|roc-cli] [--cli-std <path>] [--ui minimal|wa|daisy] [--hmr|--no-hmr] [--stubs-only] [--force]
  roc-forge stubs   [dir] [--rust]
  roc-forge build   <file.roc|dir> [--out <dir|bin>] [--emit ts|js|js+dts|test|rs] [--wasm] [--wasm-backend direct|rust-wasip2] [--bin] [--release] [--int64 number|bigint] [--sourcemap] [--config <roc-forge.toml>]
  roc-forge watch   <file.roc|dir> [--out <dir>] [--emit ts|js|js+dts|rs] [--check] [--int64 number|bigint] [--sourcemap] [--interval <ms>] [--exec <cmd>] [--notify <url>] [--config <roc-forge.toml>]
  roc-forge check   <file.roc|dir> [--emit rs] [--config <roc-forge.toml>]
  roc-forge test    <file.roc|dir> [--emit test|rs] [--engine eval|rs] [--ext <name,...>] [--no-ext] [--int64 number|bigint] [--config <roc-forge.toml>]
  roc-forge run     <file.roc> [--engine eval|wasm|rs] [--ext <name,...>] [--no-ext] [--wasm-backend direct|rust-wasip2] [--fn <name>] [--emit rs] [--release] [--config <roc-forge.toml>] [-- <args...>]
  roc-forge run     -e <expr> [--ext <name,...>] [--no-ext] [--json|--output roc|json|yaml|csv|table] [--config <roc-forge.toml>] [-- <args...>]
  roc-forge eval    <expr> [--ext <name,...>] [--no-ext] [--json|--output roc|json|yaml|csv|table] [--config <roc-forge.toml>] [-- <args...>]
  roc-forge repl    [--ext <name,...>] [--no-ext] [--config <roc-forge.toml>]
  roc-forge ext     list | info <name> | enable [--local] <name...> | disable [--local] <name...> | init <name> [dir] [--force] | build [dir] [--features <csv>] [--bin <name>] | install [dir] [--features <csv>] [--bin <name>]
  roc-forge bindgen <file.ts|.d.ts> [--module <Name>] [--from <specifier>] [--out <dir>]
  roc-forge serve   <Service.roc|Service.wasm> [--port 3050] [--flight-port 50051] [--engine eval|wasm] [--watch] [--outbound <file.json>]
  roc-forge proto   <Service.roc> [--package pkg.v1] [--service Name] [--methods M1,M2] [--out file.proto]
  roc-forge build-service <Service.roc> --target <wasm|rs> [--out <path>] [--release]
  roc-forge synth   corpora [name] | preview <file.roc> [--table=T] [--rows=N] [--seed=S] | export <file.roc> --out=<.parquet|.csv|.jsonl> | from-schema --cols=c:t,...
  roc-forge lsp     [--stdio]
";

fn parse_cli(args: &[String]) -> Result<CliCommand, CliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Ok(CliCommand::Help);
    };
    if matches!(sub, "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }
    if sub == "serve" {
        return service_cli::parse_serve_args(args)
            .map(CliCommand::Serve)
            .map_err(CliError::Usage);
    }
    if sub == "proto" {
        return service_cli::parse_proto_args(args)
            .map(CliCommand::Proto)
            .map_err(CliError::Usage);
    }
    if sub == "build-service" {
        return service_cli::parse_build_service_args(args)
            .map(CliCommand::BuildService)
            .map_err(CliError::Usage);
    }
    if sub == "lsp" {
        return Ok(CliCommand::Lsp);
    }
    if sub == "synth" {
        return Ok(CliCommand::Synth {
            args: args[1..].to_vec(),
        });
    }

    let mut input: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut emit: Option<EmitTarget> = None;
    let mut engine: Option<ScriptEngine> = None;
    let mut int64: Option<Int64Mode> = None;
    let mut sourcemap = false;
    let mut interval_ms: u64 = 250;
    let mut config_path: Option<PathBuf> = None;
    let mut module_name: Option<String> = None;
    let mut from: Option<String> = None;
    let mut exec_cmd: Option<String> = None;
    let mut notify_url: Option<String> = None;
    let mut template: Option<String> = None;
    let mut cli_std_path: Option<String> = None;
    let mut ui_preset = UiPreset::Minimal;
    let mut hmr_flag: Option<bool> = None;
    let mut rust_stubs = false;
    let mut check_rust = false;
    let mut stubs_only = false;
    let mut force = false;
    let mut bin = false;
    let mut wasm = false;
    let mut wasm_backend = WasmCompileMode::Direct;
    let mut entry_fn: Option<String> = None;
    let mut release = false;
    let mut extensions: Vec<String> = Vec::new();
    let mut no_ext = false;
    let mut local_scope = false;
    let mut eval_expr: Option<String> = None;
    let mut output_format = EvalOutputFormat::Roc;
    let mut features: Option<String> = None;
    let mut ext_bin: Option<String> = None;
    let mut extra_positionals: Vec<String> = Vec::new();
    let mut run_args: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            run_args.extend(args[i + 1..].iter().cloned());
            break;
        }
        let (flag_name, inline_val) = if arg.starts_with('-') {
            arg.split_once('=')
                .map_or((arg, None), |(k, v)| (k, Some(v)))
        } else {
            (arg, None)
        };
        let next_val = |flag: &str, idx: &mut usize| -> Result<String, CliError> {
            if let Some(v) = inline_val {
                Ok(v.to_string())
            } else {
                *idx += 1;
                args.get(*idx)
                    .cloned()
                    .ok_or_else(|| CliError::Usage(format!("missing value for {flag}")))
            }
        };
        match flag_name {
            "--out" | "-o" => {
                out_dir = Some(PathBuf::from(next_val("--out", &mut i)?));
            }
            "--emit" => {
                emit = Some(next_val("--emit", &mut i)?.parse()?);
            }
            "--engine" => {
                engine = Some(next_val("--engine", &mut i)?.parse().map_err(CliError::Usage)?);
            }
            "--int64" => {
                int64 = Some(next_val("--int64", &mut i)?.parse()?);
            }
            "--sourcemap" => {
                sourcemap = true;
            }
            "--interval" => {
                let raw = next_val("--interval", &mut i)?;
                interval_ms = raw.parse::<u64>().map_err(|_| {
                    CliError::Usage(format!("invalid --interval `{raw}` (expected ms integer)"))
                })?;
            }
            "--config" | "-c" => {
                config_path = Some(PathBuf::from(next_val("--config", &mut i)?));
            }
            "--module" | "-m" => {
                module_name = Some(next_val("--module", &mut i)?);
            }
            "--from" => {
                from = Some(next_val("--from", &mut i)?);
            }
            "--exec" | "-x" => {
                exec_cmd = Some(next_val("--exec", &mut i)?);
            }
            "--notify" => {
                notify_url = Some(next_val("--notify", &mut i)?);
            }
            "--template" | "-t" => {
                template = Some(next_val("--template", &mut i)?);
            }
            "--cli-std" | "--ops-std" | "--with-ops-std" => {
                cli_std_path = Some(next_val("--cli-std", &mut i)?);
            }
            "--rust" => {
                rust_stubs = true;
            }
            "--check" => {
                check_rust = true;
            }
            "--ui" => {
                let raw = next_val("--ui", &mut i)?;
                ui_preset = raw.parse().map_err(CliError::Usage)?;
            }
            "--hmr" => {
                hmr_flag = Some(true);
            }
            "--no-hmr" => {
                hmr_flag = Some(false);
            }
            "--stubs-only" => {
                stubs_only = true;
            }
            "--force" | "-f" => {
                force = true;
            }
            "--bin" => {
                if sub == "ext" {
                    ext_bin = Some(next_val("--bin", &mut i)?);
                } else {
                    bin = true;
                }
            }
            "--ext-bin" => {
                ext_bin = Some(next_val("--ext-bin", &mut i)?);
            }
            "--features" => {
                features = Some(next_val("--features", &mut i)?);
            }
            "--wasm" => {
                wasm = true;
            }
            "--wasm-backend" => {
                wasm_backend =
                    parse_wasm_backend(&next_val("--wasm-backend", &mut i)?).map_err(CliError::Usage)?;
            }
            "--fn" => {
                entry_fn = Some(next_val("--fn", &mut i)?);
            }
            "--ext" => {
                let raw = next_val("--ext", &mut i)?;
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        extensions.push(trimmed.to_owned());
                    }
                }
            }
            "--no-ext" => {
                no_ext = true;
            }
            "--local" => {
                local_scope = true;
            }
            "-e" | "--eval" => {
                eval_expr = Some(next_val("--eval", &mut i)?);
            }
            "--json" => {
                output_format = EvalOutputFormat::Json;
            }
            "-O" | "--output" => {
                let raw = next_val("--output", &mut i)?;
                output_format = EvalOutputFormat::parse(&raw).map_err(CliError::Usage)?;
            }
            val if val.starts_with("--output=") => {
                let raw = &val["--output=".len()..];
                output_format = EvalOutputFormat::parse(raw).map_err(CliError::Usage)?;
            }
            val if val.starts_with("-O=") => {
                let raw = &val["-O=".len()..];
                output_format = EvalOutputFormat::parse(raw).map_err(CliError::Usage)?;
            }
            "--release" => {
                release = true;
            }
            flag if flag.starts_with('-') => {
                if sub == "eval"
                    && input.is_none()
                    && flag.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
                {
                    input = Some(PathBuf::from(arg));
                } else {
                    return Err(CliError::Usage(format!("unknown flag `{arg}`")));
                }
            }
            positional => {
                if input.is_some() {
                    if sub == "ext" {
                        extra_positionals.push(positional.to_owned());
                    } else {
                        return Err(CliError::Usage(format!(
                            "unexpected extra argument `{positional}`"
                        )));
                    }
                } else {
                    input = Some(PathBuf::from(positional));
                }
            }
        }
        i += 1;
    }

    if sub == "init" {
        let dir = input.unwrap_or_else(|| PathBuf::from("."));
        let mode = match template.as_deref() {
            Some("web-component" | "widget") => InitMode::WebComponent,
            Some("roc-cli") => InitMode::RocCli { cli_std_path },
            Some(other) => {
                return Err(CliError::Usage(format!(
                    "unknown --template `{other}` (supported: `web-component`, `roc-cli`)"
                )));
            }
            None => {
                let default_hmr = !stubs_only && !matches!(ui_preset, UiPreset::Minimal);
                let hmr = hmr_flag.unwrap_or(default_hmr);
                if stubs_only {
                    InitMode::StubsOnly { hmr }
                } else {
                    InitMode::FullProject {
                        ui: ui_preset,
                        hmr,
                    }
                }
            }
        };
        return Ok(CliCommand::Init { dir, mode, force });
    }

    if sub == "stubs" {
        let dir = input.unwrap_or_else(|| PathBuf::from("."));
        return Ok(CliCommand::Stubs {
            dir,
            rust: rust_stubs,
        });
    }

    let ext_policy = ExtensionPolicy {
        cli_exts: extensions,
        no_defaults: no_ext,
    };

    if sub == "eval" {
        let expr = eval_expr
            .or_else(|| input.map(|p| p.to_string_lossy().into_owned()))
            .ok_or_else(|| {
                CliError::Usage("`roc-forge eval` requires an expression argument".into())
            })?;
        return Ok(CliCommand::Eval {
            expr,
            config_path,
            ext_policy,
            output_format,
            run_args,
        });
    }

    if sub == "run"
        && let Some(expr) = eval_expr
    {
        return Ok(CliCommand::Eval {
            expr,
            config_path,
            ext_policy,
            output_format,
            run_args,
        });
    }

    if sub == "repl" {
        return Ok(CliCommand::Repl {
            config_path,
            ext_policy,
        });
    }

    if sub == "ext" {
        let action = input
            .as_deref()
            .and_then(|p| p.to_str())
            .unwrap_or("list");
        return match action {
            "list" | "ls" => Ok(CliCommand::ExtList { config_path }),
            "info" => {
                let name = extra_positionals.first().cloned().ok_or_else(|| {
                    CliError::Usage("`roc-forge ext info` requires an extension <name>".into())
                })?;
                Ok(CliCommand::ExtInfo { name, config_path })
            }
            "enable" => {
                if extra_positionals.is_empty() {
                    return Err(CliError::Usage(
                        "`roc-forge ext enable` requires one or more extension <name>s".into(),
                    ));
                }
                Ok(CliCommand::ExtEnable {
                    names: extra_positionals,
                    local: local_scope,
                    config_path,
                })
            }
            "disable" => {
                if extra_positionals.is_empty() {
                    return Err(CliError::Usage(
                        "`roc-forge ext disable` requires one or more extension <name>s".into(),
                    ));
                }
                Ok(CliCommand::ExtDisable {
                    names: extra_positionals,
                    local: local_scope,
                    config_path,
                })
            }
            "init" => {
                let name = extra_positionals.first().cloned().ok_or_else(|| {
                    CliError::Usage("`roc-forge ext init` requires an extension <name>".into())
                })?;
                let dir = extra_positionals
                    .get(1)
                    .map_or_else(|| PathBuf::from(format!("roc-forge-ext-{name}")), PathBuf::from);
                Ok(CliCommand::ExtInit { name, dir, force })
            }
            "build" => {
                let dir = extra_positionals
                    .first()
                    .map_or_else(|| PathBuf::from("."), PathBuf::from);
                Ok(CliCommand::ExtBuild {
                    dir,
                    features,
                    ext_bin,
                })
            }
            "install" => {
                let dir = extra_positionals
                    .first()
                    .map_or_else(|| PathBuf::from("."), PathBuf::from);
                Ok(CliCommand::ExtInstall {
                    dir,
                    features,
                    ext_bin,
                })
            }
            other => Err(CliError::Usage(format!(
                "unknown `ext` subcommand `{other}` (supported: `list`, `info`, `enable`, `disable`, `init`, `build`, `install`)"
            ))),
        };
    }

    let input =
        input.ok_or_else(|| CliError::Usage("missing input file or directory".into()))?;
    match sub {
        "build" => Ok(CliCommand::Build {
            input,
            out_dir,
            emit,
            int64,
            sourcemap,
            bin,
            wasm,
            wasm_backend,
            release,
            config_path,
        }),
        "check" => Ok(CliCommand::Check {
            input,
            emit,
            config_path,
        }),
        "test" => Ok(CliCommand::Test {
            input,
            emit,
            engine,
            int64,
            config_path,
            ext_policy,
        }),
        "run" => Ok(CliCommand::Run {
            input,
            emit,
            engine,
            wasm_backend,
            entry_fn,
            release,
            config_path,
            ext_policy,
            run_args,
        }),
        "bindgen" => Ok(CliCommand::Bindgen {
            input,
            module_name,
            from,
            out_dir,
        }),
        "watch" => Ok(CliCommand::Watch {
            input,
            out_dir,
            emit,
            int64,
            sourcemap,
            check_rust,
            interval_ms: interval_ms.max(50),
            config_path,
            exec_cmd,
            notify_url,
        }),
        other => Err(CliError::Usage(format!("unknown subcommand `{other}`"))),
    }
}

const SKIPPED_DIRS: &[&str] = &["target", "node_modules", ".git", ".cargo", "dist"];

fn find_ancestor_file(start: &Path, file_name: &str) -> Option<PathBuf> {
    let start_dir = if start.is_dir() {
        start
    } else {
        start.parent().unwrap_or_else(|| Path::new("."))
    };
    let mut cur = if start_dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        start_dir
    };
    loop {
        let candidate = cur.join(file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != cur => cur = parent,
            _ => return None,
        }
    }
}

fn find_config_path(input: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(cfg_path) = explicit {
        return Some(cfg_path.to_path_buf());
    }
    find_ancestor_file(input, "roc-forge.toml")
}

fn find_project_root(input: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    find_config_path(input, explicit)
        .or_else(|| find_ancestor_file(input, "main.roc"))
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Automatically materializes `<project_root>/target/roc-forge/std/` when the project uses a Roc
/// `main.roc` package manifest so native `roc check`, `roc test`, and Roc LSP resolve `import web.*`
/// with zero duplicated stub files in slice directories.
fn maybe_sync_std_package(
    input: &Path,
    explicit: Option<&Path>,
    _config: &ProjectConfig,
) -> Result<(), CliError> {
    if let Some(root) = find_project_root(input, explicit)
        && root.join("main.roc").is_file()
    {
        let _ = sync_std_package(&root)?;
    }
    Ok(())
}

fn is_roc_package_manifest(path: &Path) -> bool {
    if path.file_name().and_then(|n| n.to_str()) != Some("main.roc") {
        return false;
    }
    fs::read_to_string(path).is_ok_and(|raw| {
        raw.lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            .is_some_and(|first| first.starts_with("package "))
    })
}

fn load_config(input: &Path, explicit: Option<&Path>) -> Result<ProjectConfig, CliError> {
    if let Some(cfg_path) = find_config_path(input, explicit) {
        let raw = fs::read_to_string(&cfg_path)?;
        return Ok(ProjectConfig::parse_toml(&raw)?);
    }
    Ok(ProjectConfig::default())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchDiff {
    Unchanged,
    ConfigChanged,
    RocFilesChanged(Vec<PathBuf>),
}

#[derive(Debug, Clone, Default)]
struct WatchSnapshot {
    config: Option<(PathBuf, FileStamp)>,
    roc_files: BTreeMap<PathBuf, FileStamp>,
}

impl WatchSnapshot {
    fn capture(input: &Path, explicit_cfg: Option<&Path>) -> Result<Self, CliError> {
        let config_path = find_config_path(input, explicit_cfg);
        let config = config_path
            .as_ref()
            .and_then(|p| read_stamp(p).map(|stamp| (p.clone(), stamp)));
        let parsed_cfg = load_config(input, explicit_cfg).unwrap_or_default();
        let roc_files = collect_build_files(input, &parsed_cfg)?
            .into_iter()
            .filter_map(|(p, _)| read_stamp(&p).map(|stamp| (p, stamp)))
            .collect();
        Ok(Self { config, roc_files })
    }

    fn diff(&self, next: &Self) -> WatchDiff {
        if self.config != next.config {
            return WatchDiff::ConfigChanged;
        }
        let changed: Vec<PathBuf> = next
            .roc_files
            .iter()
            .filter(|(path, stamp)| self.roc_files.get(*path) != Some(*stamp))
            .map(|(path, _)| path.clone())
            .collect();
        if changed.is_empty() {
            WatchDiff::Unchanged
        } else {
            WatchDiff::RocFilesChanged(changed)
        }
    }
}

fn read_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some(FileStamp {
        modified,
        len: meta.len(),
    })
}

fn emit_single_file(
    file: &Path,
    rel_path: &Path,
    config: &ProjectConfig,
    base_opts: &CodegenOptions,
    out_dir: &Path,
    emit_map: bool,
) -> Result<Option<PathBuf>, CliError> {
    let mod_name = module_name_from_path(file);
    if config.externs.contains_key(&mod_name) || roc_forge_hir::is_builtin_runtime_module(&mod_name) {
        return Ok(None);
    }
    let source = fs::read_to_string(file)?;
    let typed = Pipeline::parse(mod_name.clone(), &source)?
        .resolve(config)?
        .typecheck(base_opts.int64)?;
    let hir_for_map = typed.payload.hir.clone();

    // Adjust relative runtime imports when emitting inside subdirectories (e.g. `Shared/Codec.js`).
    let depth = rel_path
        .parent()
        .map_or(0, |p| p.components().count());
    let mut opts = base_opts.clone();
    if depth > 0 {
        let prefix = "../".repeat(depth);
        if let Some(rest) = opts.runtime_import.strip_prefix("./") {
            opts.runtime_import = format!("{prefix}{rest}");
        }
        if let Some(rest) = opts.web_component_runtime_import.strip_prefix("./") {
            opts.web_component_runtime_import = format!("{prefix}{rest}");
        }
    }

    let artifacts = typed.emit(&opts, config);

    let sub_dir = rel_path.parent().map_or_else(
        || out_dir.to_path_buf(),
        |p| out_dir.join(p),
    );
    fs::create_dir_all(&sub_dir)?;

    let out_stem = if opts.target == EmitTarget::Rust {
        to_snake_case(&mod_name)
    } else {
        mod_name.clone()
    };
    let out_file_name = format!("{out_stem}.{}", artifacts.primary_ext);
    let out_path = sub_dir.join(&out_file_name);
    let mut primary_code = artifacts.primary_code;

    if emit_map && opts.target != EmitTarget::Rust {
        let map_name = format!("{out_file_name}.map");
        let src_name = file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&out_file_name);
        let map_json = build_source_map(
            &out_file_name,
            src_name,
            &source,
            &primary_code,
            &hir_for_map,
        );
        fs::write(sub_dir.join(&map_name), map_json)?;
        primary_code.push_str(&format!("\n//# sourceMappingURL={map_name}\n"));
    }

    fs::write(&out_path, primary_code)?;
    if let Some(dts) = artifacts.dts_code {
        let dts_path = sub_dir.join(format!("{mod_name}.d.ts"));
        fs::write(&dts_path, dts)?;
    }
    Ok(Some(out_path))
}

fn collect_roc_files(input: &Path) -> Result<Vec<PathBuf>, CliError> {
    if input.is_file() {
        return Ok(vec![input.to_path_buf()]);
    }
    let mut files = Vec::new();
    collect_roc_files_rec(input, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_build_files(
    input: &Path,
    config: &ProjectConfig,
) -> Result<Vec<(PathBuf, PathBuf)>, CliError> {
    // Returns `(source_file_path, relative_output_stem_path)` preserving subdirectories
    // across `input` and any configured `include_dirs`.
    let mut pairs = Vec::new();
    let base_dir = if input.is_dir() {
        input.to_path_buf()
    } else {
        input.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
    };

    for file in collect_roc_files(input)? {
        let rel = file
            .strip_prefix(&base_dir)
            .unwrap_or_else(|_| Path::new(file.file_name().unwrap_or_default()))
            .to_path_buf();
        pairs.push((file, rel));
    }

    for inc in &config.include_dirs {
        let inc_path = base_dir.join(inc);
        if inc_path.exists() {
            let inc_root = inc_path.parent().unwrap_or(&inc_path);
            for file in collect_roc_files(&inc_path)? {
                let rel = file
                    .strip_prefix(inc_root)
                    .unwrap_or_else(|_| Path::new(file.file_name().unwrap_or_default()))
                    .to_path_buf();
                pairs.push((file, rel));
            }
        }
    }

    Ok(pairs)
}

fn collect_roc_files_rec(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CliError> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if !SKIPPED_DIRS.contains(&name) {
                collect_roc_files_rec(&path, out)?;
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("roc")
            && !is_roc_package_manifest(&path)
        {
            out.push(path);
        }
    }
    Ok(())
}

fn module_name_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main")
        .to_string()
}

fn write_runtimes(out_dir: &Path, target: EmitTarget, has_components: bool) -> Result<(), CliError> {
    fs::create_dir_all(out_dir)?;
    match target {
        EmitTarget::TypeScript => {
            fs::write(out_dir.join("roc-runtime.ts"), ROC_RUNTIME_TS)?;
            if has_components {
                fs::write(out_dir.join("roc-web-component.ts"), ROC_WEB_COMPONENT_TS)?;
            }
        }
        EmitTarget::JavaScript { emit_dts } => {
            fs::write(out_dir.join("roc-runtime.js"), ROC_RUNTIME_JS)?;
            if emit_dts {
                fs::write(out_dir.join("roc-runtime.d.ts"), ROC_RUNTIME_TS)?;
            }
            if has_components {
                fs::write(out_dir.join("roc-web-component.js"), ROC_WEB_COMPONENT_JS)?;
                if emit_dts {
                    fs::write(
                        out_dir.join("roc-web-component.d.ts"),
                        ROC_WEB_COMPONENT_TS,
                    )?;
                }
            }
        }
        EmitTarget::Test => {
            fs::write(out_dir.join("roc-runtime.js"), ROC_RUNTIME_JS)?;
            if has_components {
                fs::write(out_dir.join("roc-web-component.js"), ROC_WEB_COMPONENT_JS)?;
            }
        }
        EmitTarget::Rust => {}
    }
    Ok(())
}

fn run_watch_hook(cmd: &str) {
    let t0 = Instant::now();
    #[cfg(windows)]
    let status = Command::new("cmd").args(["/C", cmd]).status();
    #[cfg(not(windows))]
    let status = Command::new("sh").args(["-c", cmd]).status();

    match status {
        Ok(s) if s.success() => println!(
            "[watch] Hook `{cmd}` succeeded in {} ms",
            t0.elapsed().as_millis()
        ),
        Ok(s) => eprintln!(
            "[watch] Hook `{cmd}` exited with status {} ({} ms)",
            s.code().unwrap_or(1),
            t0.elapsed().as_millis()
        ),
        Err(err) => eprintln!("[watch] Failed to run hook `{cmd}`: {err}"),
    }
}

/// Sends a zero-dependency HTTP/1.1 JSON POST notification to a local dev portal endpoint
/// (e.g. `http://127.0.0.1:3040/api/dev/widget-rebuilt`) after `roc-forge watch` rebuilds widgets.
fn notify_http_endpoint(url: &str, modules: &[String]) -> Result<u16, String> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| format!("--notify requires an http:// loopback URL, got `{url}`"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let host_only = host_port
        .split_once(':')
        .map_or(host_port, |(h, _)| h);
    if host_only != "127.0.0.1" && !host_only.eq_ignore_ascii_case("localhost") {
        return Err(format!(
            "--notify refuses non-loopback host `{host_only}` for safety"
        ));
    }
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let primary = modules.first().map_or("roc-widget", String::as_str);
    let mods_json: Vec<String> = modules
        .iter()
        .map(|m| format!("\"{}\"", m.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    let esc_primary = primary.replace('\\', "\\\\").replace('"', "\\\"");
    let body = format!(
        "{{\"widget\":\"{esc_primary}\",\"path\":\"/static/gen/{esc_primary}.js\",\"modules\":[{}]}}",
        mods_json.join(",")
    );

    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("failed to connect to {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write error: {e}"))?;
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    Ok(status)
}

fn run(cmd: CliCommand) -> Result<(), CliError> {
    match cmd {
        CliCommand::Help => {
            print!("{USAGE}");
            Ok(())
        }
        CliCommand::Serve(args) => service_cli::run_serve(args).map_err(CliError::Usage),
        CliCommand::Proto(args) => service_cli::run_proto(args).map_err(CliError::Usage),
        CliCommand::BuildService(args) => {
            service_cli::run_build_service(args).map_err(CliError::Usage)
        }
        CliCommand::Lsp => {
            let mut server = roc_forge_lsp::LspServer::new().map_err(CliError::Io)?;
            server.run_stdio().map_err(CliError::Io)
        }
        CliCommand::Init { dir, mode, force } => {
            let project_name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty() && *s != ".")
                .map_or_else(
                    || {
                        env::current_dir()
                            .ok()
                            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .unwrap_or_else(|| "roc-forge-app".to_string())
                    },
                    ToOwned::to_owned,
                );
            let is_web_component = matches!(mode, InitMode::WebComponent);
            let files = plan_scaffold(mode, &project_name);
            let summary = write_scaffold(&dir, &files, force)?;
            if is_web_component {
                let _ = sync_std_package(&dir)?;
            }
            for path in &summary.written {
                println!("Created {}", path.display());
            }
            for path in &summary.skipped {
                println!("Skipped {} (already exists; pass --force to overwrite)", path.display());
            }
            println!(
                "Initialized {} file(s) in {} ({} skipped).",
                summary.written.len(),
                dir.display(),
                summary.skipped.len()
            );
            Ok(())
        }
        CliCommand::Stubs { dir, rust } => {
            let config_path = dir.join("roc-forge.toml");
            let toml_raw = fs::read_to_string(&config_path).ok();
            let parsed_cfg = toml_raw
                .as_deref()
                .and_then(|raw| ProjectConfig::parse_toml(raw).ok());
            let has_rust_externs = parsed_cfg
                .as_ref()
                .is_some_and(|cfg| !cfg.rust_externs.is_empty());
            if rust || has_rust_externs {
                let cfg = parsed_cfg.ok_or_else(|| {
                    CliError::Usage(format!(
                        "missing or invalid {} for `--rust` extern stub generation",
                        config_path.display()
                    ))
                })?;
                let (out_dir, count) = sync_rust_extern_stubs(&dir, &cfg)?;
                println!(
                    "Generated {count} Rust extern Roc stub(s) in {}",
                    out_dir.display()
                );
                if rust {
                    return Ok(());
                }
            }
            let std_dir = sync_std_package(&dir)?;
            println!("Synced native Roc stdlib package in {}", std_dir.display());
            Ok(())
        }
        CliCommand::Check {
            input,
            emit,
            config_path,
        } => {
            let config = load_config(&input, config_path.as_deref())?;
            let effective_target = emit.unwrap_or(config.emit);
            if effective_target == EmitTarget::Rust {
                return run_rust_check(&input, config_path.as_deref(), &config);
            }
            maybe_sync_std_package(&input, config_path.as_deref(), &config)?;
            let files = collect_roc_files(&input)?;
            for file in &files {
                let source = fs::read_to_string(file)?;
                let mod_name = module_name_from_path(file);
                let _typed = Pipeline::parse(mod_name, &source)?
                    .resolve(&config)?
                    .typecheck(config.int64)?;
            }
            println!("Checked {} Roc file(s) with 0 errors.", files.len());
            Ok(())
        }
        CliCommand::Build {
            input,
            out_dir,
            emit,
            int64,
            sourcemap,
            bin,
            wasm,
            wasm_backend,
            release,
            config_path,
        } => {
            let config = load_config(&input, config_path.as_deref())?;
            if wasm {
                let target_dir = out_dir.unwrap_or_else(|| PathBuf::from(&config.out_dir));
                let _ = build_wasm_file(&input, &target_dir, &config, wasm_backend)?;
                return Ok(());
            }
            let target = emit.unwrap_or(config.emit);
            if target == EmitTarget::Rust && (bin || release) {
                return build_rust_binary(
                    &input,
                    out_dir.as_deref(),
                    config_path.as_deref(),
                    &config,
                    release,
                );
            }
            maybe_sync_std_package(&input, config_path.as_deref(), &config)?;
            let int64_mode = int64.unwrap_or(config.int64);
            let emit_map = sourcemap || config.sourcemap;
            let out_dir = out_dir.unwrap_or_else(|| PathBuf::from(&config.out_dir));
            let files = collect_build_files(&input, &config)?;

            let opts = CodegenOptions {
                target,
                int64: int64_mode,
                runtime_import: config.runtime_import.clone(),
                web_component_runtime_import: config.web_component_runtime_import.clone(),
                html: config.html.clone(),
            };

            write_runtimes(&out_dir, target, !config.components.is_empty())?;

            for (file, rel) in &files {
                if let Some(out_path) =
                    emit_single_file(file, rel, &config, &opts, &out_dir, emit_map)?
                {
                    println!("Emitted {}", out_path.display());
                }
            }
            Ok(())
        }
        CliCommand::Watch {
            input,
            out_dir,
            emit,
            int64,
            sourcemap,
            check_rust,
            interval_ms,
            config_path,
            exec_cmd,
            notify_url,
        } => {
            let build_files = |targets: Option<&[PathBuf]>| -> Result<Vec<String>, CliError> {
                run_watch_build_cycle(
                    &input,
                    out_dir.as_deref(),
                    emit,
                    int64,
                    sourcemap,
                    check_rust,
                    config_path.as_deref(),
                    targets,
                )
            };

            let send_notify = |modules: &[String]| {
                if let Some(ref url) = notify_url
                    && !modules.is_empty()
                {
                    match notify_http_endpoint(url, modules) {
                        Ok(code) => println!("[watch] Notified {url} (HTTP {code})"),
                        Err(err) => eprintln!("[watch] Notify failed ({url}): {err}"),
                    }
                }
            };

            let start = Instant::now();
            match build_files(None) {
                Ok(rebuilt) => {
                    println!(
                        "[watch] Initial build: {} module(s) in {} ms. Watching {}...",
                        rebuilt.len(),
                        start.elapsed().as_millis(),
                        input.display()
                    );
                    if let Some(ref hook) = exec_cmd {
                        run_watch_hook(hook);
                    }
                    send_notify(&rebuilt);
                }
                Err(err) => eprintln!("[watch] Initial build error: {err}"),
            }

            let mut prev = WatchSnapshot::capture(&input, config_path.as_deref())?;
            let poll = Duration::from_millis(interval_ms);
            loop {
                thread::sleep(poll);
                let Ok(next) = WatchSnapshot::capture(&input, config_path.as_deref()) else {
                    continue;
                };
                match prev.diff(&next) {
                    WatchDiff::Unchanged => {}
                    WatchDiff::ConfigChanged => {
                        let t0 = Instant::now();
                        match build_files(None) {
                            Ok(rebuilt) => {
                                println!(
                                    "[watch] Config changed -> rebuilt {} module(s) in {} ms",
                                    rebuilt.len(),
                                    t0.elapsed().as_millis()
                                );
                                if let Some(ref hook) = exec_cmd {
                                    run_watch_hook(hook);
                                }
                                send_notify(&rebuilt);
                            }
                            Err(err) => eprintln!("[watch] Rebuild error: {err}"),
                        }
                        prev = next;
                    }
                    WatchDiff::RocFilesChanged(changed) => {
                        let t0 = Instant::now();
                        match build_files(Some(&changed)) {
                            Ok(rebuilt) => {
                                println!(
                                    "[watch] Rebuilt {} changed module(s) in {} ms",
                                    rebuilt.len(),
                                    t0.elapsed().as_millis()
                                );
                                if let Some(ref hook) = exec_cmd {
                                    run_watch_hook(hook);
                                }
                                send_notify(&rebuilt);
                            }
                            Err(err) => eprintln!("[watch] Rebuild error: {err}"),
                        }
                        prev = next;
                    }
                }
            }
        }
        CliCommand::Bindgen {
            input,
            module_name,
            from,
            out_dir,
        } => {
            let source = fs::read_to_string(&input)?;
            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Extern")
                .trim_end_matches(".d");
            let mod_name = module_name.unwrap_or_else(|| to_pascal_case(stem));
            let from_spec = from.unwrap_or_else(|| {
                format!(
                    "./{}",
                    input
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("extern.js")
                        .replace(".d.ts", ".js")
                        .replace(".ts", ".js")
                )
            });
            let exported = parse_ts_exports(&source);
            let generated = generate_roc_extern(&mod_name, &from_spec, &exported);

            if let Some(dir) = out_dir {
                fs::create_dir_all(&dir)?;
                let roc_path = dir.join(format!("{mod_name}.roc"));
                fs::write(&roc_path, &generated.roc_source)?;
                println!("Generated {}", roc_path.display());
                println!("\nAdd to roc-forge.toml:\n{}", generated.toml_snippet);
            } else {
                println!("{}", generated.roc_source);
                println!("# --- roc-forge.toml ---\n{}", generated.toml_snippet);
            }
            Ok(())
        }
        CliCommand::Test {
            input,
            emit,
            engine,
            int64,
            config_path,
            ext_policy,
        } => {
            let mut config = load_config(&input, config_path.as_deref())?;
            if engine == Some(ScriptEngine::Eval) {
                let int64_mode = int64.unwrap_or(config.int64);
                let files = collect_roc_files(&input)?;
                let ok = run_eval_tests(&files, &config, int64_mode, &ext_policy)?;
                if !ok {
                    return Err(CliError::TestFailed(1));
                }
                return Ok(());
            }
            let effective_target = if engine == Some(ScriptEngine::Rs) {
                EmitTarget::Rust
            } else {
                emit.unwrap_or(config.emit)
            };
            if effective_target == EmitTarget::Rust {
                return run_rust_tests(&input, config_path.as_deref(), &config, int64);
            }
            maybe_sync_std_package(&input, config_path.as_deref(), &config)?;
            let int64_mode = int64.unwrap_or(config.int64);
            let files = collect_roc_files(&input)?;
            let tmp_dir = env::temp_dir().join(format!("roc-forge-test-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp_dir);
            fs::create_dir_all(&tmp_dir)?;

            // For `roc-forge test`, extern modules that have a local `.roc` stub file (and no
            // explicit `test_from`) are compiled as regular Roc modules so offline tests run
            // identically to native `roc test` without requiring browser `/vendor/` URLs.
            let local_stems: std::collections::BTreeSet<String> =
                files.iter().map(|f| module_name_from_path(f)).collect();
            let mut test_externs = std::collections::BTreeMap::new();
            for (name, mut ext) in config.externs.clone() {
                if let Some(tf) = ext.test_from.clone() {
                    ext.from = tf;
                    test_externs.insert(name, ext);
                } else if !local_stems.contains(&name) {
                    test_externs.insert(name, ext);
                }
            }
            config.externs = test_externs;

            let js_opts = CodegenOptions {
                target: EmitTarget::JavaScript { emit_dts: false },
                int64: int64_mode,
                runtime_import: "./roc-runtime.js".into(),
                web_component_runtime_import: "./roc-web-component.js".into(),
                html: config.html.clone(),
            };
            let test_opts = CodegenOptions {
                target: EmitTarget::Test,
                int64: int64_mode,
                runtime_import: "./roc-runtime.js".into(),
                web_component_runtime_import: "./roc-web-component.js".into(),
                html: config.html.clone(),
            };
            write_runtimes(&tmp_dir, EmitTarget::Test, !config.components.is_empty())?;

            let mut test_files = Vec::new();
            for file in &files {
                let mod_name = module_name_from_path(file);
                if config.externs.contains_key(&mod_name)
                    || roc_forge_hir::is_builtin_runtime_module(&mod_name)
                {
                    continue;
                }
                let source = fs::read_to_string(file)?;
                let typed = Pipeline::parse(mod_name.clone(), &source)?
                    .resolve(&config)?
                    .typecheck(int64_mode)?;
                let has_expects = !typed.payload.hir.expects.is_empty();
                let component = config.component_for_module(&mod_name);

                // Always emit `<Mod>.js` so sibling Roc imports (`./Html.js`) resolve cleanly.
                let js_art = emit_module(&typed.payload, &js_opts, component);
                fs::write(tmp_dir.join(format!("{mod_name}.js")), js_art.primary_code)?;

                if has_expects {
                    let test_art = emit_module(&typed.payload, &test_opts, component);
                    let test_path = tmp_dir.join(format!("{mod_name}.{}", test_art.primary_ext));
                    fs::write(&test_path, test_art.primary_code)?;
                    test_files.push(test_path);
                }
            }

            let status = Command::new("node")
                .arg("--test")
                .args(&test_files)
                .status()?;
            let _ = fs::remove_dir_all(&tmp_dir);
            if !status.success() {
                return Err(CliError::TestFailed(status.code().unwrap_or(1)));
            }
            Ok(())
        }
        CliCommand::Run {
            input,
            emit,
            engine,
            wasm_backend,
            entry_fn,
            release,
            config_path,
            ext_policy,
            run_args,
        } => {
            let config = load_config(&input, config_path.as_deref())?;
            let effective_engine = engine.unwrap_or_else(|| {
                if emit == Some(EmitTarget::Rust) {
                    ScriptEngine::Rs
                } else {
                    ScriptEngine::Eval
                }
            });
            match effective_engine {
                ScriptEngine::Eval => {
                    let exit_code = run_eval_script(&input, &config, &ext_policy, &run_args)?;
                    if exit_code != 0 {
                        return Err(CliError::RunFailed(exit_code));
                    }
                    Ok(())
                }
                ScriptEngine::Wasm => {
                    let exit_code = run_wasm_script(
                        &input,
                        &config,
                        wasm_backend,
                        entry_fn.as_deref(),
                        &run_args,
                    )?;
                    if exit_code != 0 {
                        return Err(CliError::RunFailed(exit_code));
                    }
                    Ok(())
                }
                ScriptEngine::Rs => {
                    run_rust_app(&input, config_path.as_deref(), &config, release, &run_args)
                }
            }
        }
        CliCommand::Eval {
            expr,
            config_path,
            ext_policy,
            output_format,
            run_args,
        } => {
            let config = load_config(Path::new("."), config_path.as_deref())?;
            let exit_code =
                run_eval_inline(&expr, &config, &ext_policy, &run_args, output_format)?;
            if exit_code != 0 {
                return Err(CliError::RunFailed(exit_code));
            }
            Ok(())
        }
        CliCommand::Repl {
            config_path,
            ext_policy,
        } => {
            let config = load_config(Path::new("."), config_path.as_deref())?;
            run_repl(&config, &ext_policy)?;
            Ok(())
        }
        CliCommand::Synth { args } => synth_cli::run_synth_cli(&args).map_err(CliError::Io),
        CliCommand::ExtList { config_path } => {
            let config = load_config(Path::new("."), config_path.as_deref())?;
            run_ext_list(&config);
            Ok(())
        }
        CliCommand::ExtInfo { name, config_path } => {
            let config = load_config(Path::new("."), config_path.as_deref())?;
            run_ext_info(&name, &config.extensions)?;
            Ok(())
        }
        CliCommand::ExtEnable {
            names,
            local,
            config_path,
        } => {
            let resolved_project_cfg = find_config_path(Path::new("."), config_path.as_deref());
            let config = load_config(Path::new("."), config_path.as_deref())?;
            run_ext_enable(
                &names,
                local,
                resolved_project_cfg.as_deref(),
                &config.extensions,
            )?;
            Ok(())
        }
        CliCommand::ExtDisable {
            names,
            local,
            config_path,
        } => {
            let resolved_project_cfg = find_config_path(Path::new("."), config_path.as_deref());
            run_ext_disable(&names, local, resolved_project_cfg.as_deref())?;
            Ok(())
        }
        CliCommand::ExtInit { name, dir, force } => {
            run_ext_init(&name, &dir, force)?;
            Ok(())
        }
        CliCommand::ExtBuild {
            dir,
            features,
            ext_bin,
        } => {
            let _ = run_ext_build(&dir, features.as_deref(), ext_bin.as_deref())?;
            Ok(())
        }
        CliCommand::ExtInstall {
            dir,
            features,
            ext_bin,
        } => {
            run_ext_install(&dir, features.as_deref(), ext_bin.as_deref())?;
            Ok(())
        }
    }
}

fn find_package_cargo_toml(input: &Path, config_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(cfg) = config_path
        && let Some(dir) = cfg.parent()
    {
        let cand = dir.join("Cargo.toml");
        if is_package_cargo_toml(&cand) {
            return Some(cand);
        }
    }
    if let Some(cfg) = find_config_path(input, config_path)
        && let Some(dir) = cfg.parent()
    {
        let cand = dir.join("Cargo.toml");
        if is_package_cargo_toml(&cand) {
            return Some(cand);
        }
    }
    let start_dir = if input.is_dir() {
        input
    } else {
        input.parent().unwrap_or_else(|| Path::new("."))
    };
    let mut cur = if start_dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        start_dir
    };
    for _ in 0..4 {
        let cand = cur.join("Cargo.toml");
        if is_package_cargo_toml(&cand) {
            return Some(cand);
        }
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != cur => cur = parent,
            _ => break,
        }
    }
    None
}

fn is_package_cargo_toml(path: &Path) -> bool {
    path.is_file()
        && fs::read_to_string(path).is_ok_and(|raw| raw.lines().any(|l| l.trim() == "[package]"))
}

fn find_bin_name_in_cargo_toml(cargo_toml: &Path, rs_file_name: &str) -> Option<String> {
    let raw = fs::read_to_string(cargo_toml).ok()?;
    let mut in_bin = false;
    let mut cur_name: Option<String> = None;
    let mut cur_path: Option<String> = None;
    let flush = |name: &Option<String>, path: &Option<String>| -> Option<String> {
        if let (Some(n), Some(p)) = (name, path)
            && p.ends_with(rs_file_name)
        {
            return Some(n.clone());
        }
        None
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "[[bin]]" {
            if let Some(found) = flush(&cur_name, &cur_path) {
                return Some(found);
            }
            in_bin = true;
            cur_name = None;
            cur_path = None;
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(found) = flush(&cur_name, &cur_path) {
                return Some(found);
            }
            in_bin = false;
            cur_name = None;
            cur_path = None;
            continue;
        }
        if in_bin && let Some((k, v)) = trimmed.split_once('=') {
            let val = v.trim().trim_matches('"').to_string();
            match k.trim() {
                "name" => cur_name = Some(val),
                "path" => cur_path = Some(val),
                _ => {}
            }
        }
    }
    flush(&cur_name, &cur_path)
}

struct EmittedRustTree {
    rs_to_roc: BTreeMap<PathBuf, PathBuf>,
    modules: Vec<(String, bool)>,
}

fn emit_rust_tree(
    files: &[(PathBuf, PathBuf)],
    config: &ProjectConfig,
    int64: Int64Mode,
    out_dir: &Path,
) -> Result<EmittedRustTree, CliError> {
    let opts = CodegenOptions {
        target: EmitTarget::Rust,
        int64,
        runtime_import: config.runtime_import.clone(),
        web_component_runtime_import: config.web_component_runtime_import.clone(),
        html: config.html.clone(),
    };
    let mut rs_to_roc = BTreeMap::new();
    let mut modules = Vec::new();
    for (file, rel) in files {
        let mod_name = module_name_from_path(file);
        if config.externs.contains_key(&mod_name)
            || roc_forge_hir::is_builtin_runtime_module(&mod_name)
        {
            continue;
        }
        let source = fs::read_to_string(file)?;
        let typed = Pipeline::parse(mod_name.clone(), &source)?
            .resolve(config)?
            .typecheck(int64)?;
        let is_app = !typed.payload.hir.app_provides.is_empty();
        let artifacts = typed.emit(&opts, config);

        let sub_dir = rel
            .parent()
            .map_or_else(|| out_dir.to_path_buf(), |p| out_dir.join(p));
        fs::create_dir_all(&sub_dir)?;
        let snake = to_snake_case(&mod_name);
        let out_path = sub_dir.join(format!("{snake}.rs"));
        write_if_changed(&out_path, artifacts.primary_code.as_bytes())?;
        rs_to_roc.insert(out_path, file.clone());
        modules.push((snake, is_app));
    }
    Ok(EmittedRustTree { rs_to_roc, modules })
}

fn write_if_changed(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Ok(existing) = fs::read(path)
        && existing == content
    {
        return Ok(());
    }
    fs::write(path, content)
}

fn run_cargo_json_checked(
    args: &[&str],
    manifest_dir: Option<&Path>,
    rs_to_roc: &BTreeMap<PathBuf, PathBuf>,
) -> Result<String, CliError> {
    let output = Command::new("cargo").args(args).output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let remapped = remap_cargo_json_errors(&stdout, rs_to_roc, manifest_dir);
    if !remapped.is_empty() {
        return Err(CliError::RustCompile {
            diagnostics: remapped
                .iter()
                .map(RemappedRustDiagnostic::format_display)
                .collect(),
        });
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(CliError::RustCompile {
        diagnostics: vec![if stderr.is_empty() {
            format!("cargo exited with status {}", output.status.code().unwrap_or(1))
        } else {
            stderr
        }],
    })
}

static RUST_TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn run_rust_check(
    input: &Path,
    config_path: Option<&Path>,
    config: &ProjectConfig,
) -> Result<(), CliError> {
    let files = collect_build_files(input, config)?;
    if let Some(cargo_toml) = find_package_cargo_toml(input, config_path) {
        let project_root = cargo_toml
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let out_dir = project_root.join(&config.out_dir);
        let emitted = emit_rust_tree(&files, config, config.int64, &out_dir)?;
        let manifest_str = cargo_toml.to_string_lossy().into_owned();
        run_cargo_json_checked(
            &[
                "check",
                "--all-targets",
                "--manifest-path",
                &manifest_str,
                "--message-format=json",
            ],
            Some(&project_root),
            &emitted.rs_to_roc,
        )?;
        println!(
            "Checked {} Roc file(s) via rustc with 0 errors.",
            emitted.modules.len()
        );
        return Ok(());
    }

    let seq = RUST_TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_dir = env::temp_dir().join(format!("roc-forge-rs-check-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    let src_dir = tmp_dir.join("src");
    fs::create_dir_all(&src_dir)?;
    let emitted = emit_rust_tree(&files, config, config.int64, &src_dir)?;

    let mut cargo_toml_src = String::from(
        "[workspace]\n\n[package]\nname = \"roc_forge_check_harness\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    );
    let mut lib_rs = String::from("#![forbid(unsafe_code)]\n");
    for (snake, is_app) in &emitted.modules {
        if *is_app {
            cargo_toml_src.push_str(&format!(
                "\n[[bin]]\nname = \"{snake}\"\npath = \"src/{snake}.rs\"\n"
            ));
        } else {
            lib_rs.push_str(&format!("pub mod {snake};\n"));
        }
    }
    let cargo_toml_path = tmp_dir.join("Cargo.toml");
    fs::write(&cargo_toml_path, cargo_toml_src)?;
    fs::write(src_dir.join("lib.rs"), lib_rs)?;

    let manifest_str = cargo_toml_path.to_string_lossy().into_owned();
    let check_res = run_cargo_json_checked(
        &[
            "check",
            "--all-targets",
            "--manifest-path",
            &manifest_str,
            "--message-format=json",
        ],
        Some(&tmp_dir),
        &emitted.rs_to_roc,
    );
    let _ = fs::remove_dir_all(&tmp_dir);
    check_res?;
    println!(
        "Checked {} Roc file(s) via rustc with 0 errors.",
        emitted.modules.len()
    );
    Ok(())
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn hash_file_metadata(hash: &mut u64, path: &Path) {
    fnv1a_update(hash, path.to_string_lossy().as_bytes());
    fnv1a_update(hash, b"\x1f");
    if let Ok(meta) = fs::metadata(path) {
        fnv1a_update(hash, &meta.len().to_le_bytes());
        if let Ok(mod_time) = meta.modified()
            && let Ok(dur) = mod_time.duration_since(SystemTime::UNIX_EPOCH)
        {
            fnv1a_update(hash, &dur.as_secs().to_le_bytes());
            fnv1a_update(hash, &dur.subsec_nanos().to_le_bytes());
        }
    }
    fnv1a_update(hash, b"\x1e");
}

fn extract_local_path_deps(cargo_toml: &Path) -> Vec<PathBuf> {
    let Ok(raw) = fs::read_to_string(cargo_toml) else {
        return Vec::new();
    };
    let Some(base_dir) = cargo_toml.parent() else {
        return Vec::new();
    };
    let mut deps = Vec::new();
    let mut in_deps = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]"
                || trimmed == "[dev-dependencies]"
                || trimmed.starts_with("[dependencies.");
            continue;
        }
        if !in_deps {
            continue;
        }
        if let Some(idx) = trimmed.find("path") {
            let after = trimmed[idx + 4..].trim_start();
            if let Some(val_part) = after.strip_prefix('=') {
                let val_part = val_part.trim_start();
                if let Some(rest) = val_part.strip_prefix('"')
                    && let Some(end_q) = rest.find('"')
                {
                    let rel = &rest[..end_q];
                    if !rel.is_empty() {
                        deps.push(base_dir.join(rel));
                    }
                }
            }
        }
    }
    deps
}

fn hash_rust_dep_tree(hash: &mut u64, dir: &Path) {
    let cargo = dir.join("Cargo.toml");
    if cargo.is_file() {
        hash_file_metadata(hash, &cargo);
    }
    let src_dir = dir.join("src");
    if !src_dir.is_dir() {
        return;
    }
    let mut stack = vec![src_dir];
    let mut rs_files = Vec::new();
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                rs_files.push(path);
            }
        }
    }
    rs_files.sort();
    for f in rs_files {
        hash_file_metadata(hash, &f);
    }
}

fn compute_rust_run_fingerprint(
    input: &Path,
    sibling_files: &[(PathBuf, PathBuf)],
    config_file: Option<&Path>,
    cargo_toml: Option<&Path>,
    bin_name: &str,
    release: bool,
) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_update(&mut hash, b"roc-forge-run-v1:");
    fnv1a_update(&mut hash, bin_name.as_bytes());
    fnv1a_update(&mut hash, if release { b":release:" } else { b":debug:" });
    if let Ok(exe) = env::current_exe() {
        hash_file_metadata(&mut hash, &exe);
    }
    let canon_input = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    fnv1a_update(&mut hash, canon_input.to_string_lossy().as_bytes());
    fnv1a_update(&mut hash, b"\x1e");

    if let Some(cfg) = config_file
        && let Ok(bytes) = fs::read(cfg)
    {
        fnv1a_update(&mut hash, cfg.to_string_lossy().as_bytes());
        fnv1a_update(&mut hash, b"\x1f");
        fnv1a_update(&mut hash, &bytes);
        fnv1a_update(&mut hash, b"\x1e");
    }
    if let Some(cargo) = cargo_toml {
        if let Ok(bytes) = fs::read(cargo) {
            fnv1a_update(&mut hash, cargo.to_string_lossy().as_bytes());
            fnv1a_update(&mut hash, b"\x1f");
            fnv1a_update(&mut hash, &bytes);
            fnv1a_update(&mut hash, b"\x1e");
        }
        for dep_dir in extract_local_path_deps(cargo) {
            hash_rust_dep_tree(&mut hash, &dep_dir);
        }
    }
    let mut sorted_files: Vec<&(PathBuf, PathBuf)> = sibling_files.iter().collect();
    sorted_files.sort_by(|a, b| a.0.cmp(&b.0));
    for (file, _) in sorted_files {
        fnv1a_update(&mut hash, file.to_string_lossy().as_bytes());
        fnv1a_update(&mut hash, b"\x1f");
        if let Ok(bytes) = fs::read(file) {
            fnv1a_update(&mut hash, &bytes);
        }
        fnv1a_update(&mut hash, b"\x1e");
    }
    format!("{hash:016x}")
}

fn run_cache_stamp_path(scope_key: &str, bin_name: &str, release: bool) -> PathBuf {
    let mut key_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_update(&mut key_hash, scope_key.as_bytes());
    let profile = if release { "release" } else { "debug" };
    env::temp_dir()
        .join("roc-forge-run-cache")
        .join(format!("{bin_name}-{profile}-{key_hash:016x}.stamp"))
}

fn read_run_cache_hit(stamp_path: &Path, expected_fp: &str) -> Option<PathBuf> {
    let raw = fs::read_to_string(stamp_path).ok()?;
    let mut lines = raw.lines();
    let stored_fp = lines.next()?;
    let exe_str = lines.next()?;
    if stored_fp != expected_fp || exe_str.is_empty() {
        return None;
    }
    let exe = PathBuf::from(exe_str);
    exe.is_file().then_some(exe)
}

fn write_run_cache_stamp(stamp_path: &Path, fp: &str, exe: &Path) {
    if let Some(parent) = stamp_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(stamp_path, format!("{fp}\n{}\n", exe.display()));
}

fn run_rust_tests(
    input: &Path,
    config_path: Option<&Path>,
    config: &ProjectConfig,
    int64: Option<Int64Mode>,
) -> Result<(), CliError> {
    let int64_mode = int64.unwrap_or(config.int64);
    if let Some(cargo_toml) = find_package_cargo_toml(input, config_path) {
        let project_root = cargo_toml
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let out_dir = project_root.join(&config.out_dir);
        let files = collect_build_files(input, config)?;
        let emitted = emit_rust_tree(&files, config, int64_mode, &out_dir)?;
        let manifest_str = cargo_toml.to_string_lossy().into_owned();
        run_cargo_json_checked(
            &["test", "--no-run", "--manifest-path", &manifest_str, "--message-format=json"],
            Some(&project_root),
            &emitted.rs_to_roc,
        )?;
        let status = Command::new("cargo")
            .args(["test", "--manifest-path", &manifest_str])
            .status()?;
        if !status.success() {
            return Err(CliError::TestFailed(status.code().unwrap_or(1)));
        }
        return Ok(());
    }

    // Standalone `.roc` file/dir without a Cargo.toml: synthesize a minimal temp Cargo crate.
    let seq = RUST_TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let files = collect_build_files(input, config)?;
    let tmp_dir = env::temp_dir().join(format!("roc-forge-rs-test-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    let src_dir = tmp_dir.join("src");
    fs::create_dir_all(&src_dir)?;
    let emitted = emit_rust_tree(&files, config, int64_mode, &src_dir)?;

    let mut cargo_toml_src = String::from(
        "[workspace]\n\n[package]\nname = \"roc_forge_test_harness\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    );
    let mut lib_rs = String::from("#![forbid(unsafe_code)]\n");
    for (snake, is_app) in &emitted.modules {
        if *is_app {
            cargo_toml_src.push_str(&format!(
                "\n[[bin]]\nname = \"{snake}\"\npath = \"src/{snake}.rs\"\n"
            ));
        } else {
            lib_rs.push_str(&format!("pub mod {snake};\n"));
        }
    }
    let cargo_toml_path = tmp_dir.join("Cargo.toml");
    fs::write(&cargo_toml_path, cargo_toml_src)?;
    fs::write(src_dir.join("lib.rs"), lib_rs)?;

    let manifest_str = cargo_toml_path.to_string_lossy().into_owned();
    let check_res = run_cargo_json_checked(
        &["test", "--no-run", "--manifest-path", &manifest_str, "--message-format=json"],
        Some(&tmp_dir),
        &emitted.rs_to_roc,
    );
    if let Err(err) = check_res {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(err);
    }

    let status = Command::new("cargo")
        .args(["test", "--manifest-path", &manifest_str])
        .status()?;
    let _ = fs::remove_dir_all(&tmp_dir);
    if !status.success() {
        return Err(CliError::TestFailed(status.code().unwrap_or(1)));
    }
    Ok(())
}

fn build_rust_binary(
    input: &Path,
    out_path: Option<&Path>,
    config_path: Option<&Path>,
    config: &ProjectConfig,
    release: bool,
) -> Result<(), CliError> {
    if !input.is_file() {
        return Err(CliError::Usage(format!(
            "`roc-forge build --emit=rs --bin` expects a single `.roc` app file, got `{}`",
            input.display()
        )));
    }
    let target_mod = module_name_from_path(input);
    let target_snake = to_snake_case(&target_mod);
    let target_rs_name = format!("{target_snake}.rs");
    let parent_dir = input.parent().unwrap_or_else(|| Path::new("."));
    let sibling_files = collect_build_files(parent_dir, config)?;

    let (bin_name, built_exe) = if let Some(cargo_toml) = find_package_cargo_toml(input, config_path)
    {
        let project_root = cargo_toml
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let bin_name = find_bin_name_in_cargo_toml(&cargo_toml, &target_rs_name)
            .unwrap_or_else(|| target_snake.clone());
        let out_dir = project_root.join(&config.out_dir);
        let emitted = emit_rust_tree(&sibling_files, config, config.int64, &out_dir)?;
        let manifest_str = cargo_toml.to_string_lossy().into_owned();
        let mut build_args = vec![
            "build",
            "--manifest-path",
            &manifest_str,
            "--bin",
            &bin_name,
            "--message-format=json",
        ];
        if release {
            build_args.push("--release");
        }
        let json_out =
            run_cargo_json_checked(&build_args, Some(&project_root), &emitted.rs_to_roc)?;
        let exe = extract_cargo_executable(&json_out, Some(&bin_name)).ok_or_else(|| {
            CliError::RustCompile {
                diagnostics: vec![format!(
                    "cargo build succeeded but did not report an executable for bin `{bin_name}`"
                )],
            }
        })?;
        (bin_name, exe)
    } else {
        let canon_input = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
        let mut scope_hash: u64 = 0xcbf2_9ce4_8422_2325;
        fnv1a_update(&mut scope_hash, canon_input.to_string_lossy().as_bytes());
        let cache_dir = env::temp_dir()
            .join("roc-forge-rs-build")
            .join(format!("{target_snake}-{scope_hash:016x}"));
        let src_dir = cache_dir.join("src");
        fs::create_dir_all(&src_dir)?;
        let emitted = emit_rust_tree(&sibling_files, config, config.int64, &src_dir)?;

        let cargo_toml_path = cache_dir.join("Cargo.toml");
        let cargo_toml_src = format!(
            "[workspace]\n\n[package]\nname = \"{target_snake}_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"{target_snake}\"\npath = \"src/{target_rs_name}\"\n"
        );
        write_if_changed(&cargo_toml_path, cargo_toml_src.as_bytes())?;

        let manifest_str = cargo_toml_path.to_string_lossy().into_owned();
        let mut build_args = vec![
            "build",
            "--manifest-path",
            &manifest_str,
            "--bin",
            &target_snake,
            "--message-format=json",
        ];
        if release {
            build_args.push("--release");
        }
        let json_out = run_cargo_json_checked(&build_args, Some(&cache_dir), &emitted.rs_to_roc)?;
        let exe = extract_cargo_executable(&json_out, Some(&target_snake)).ok_or_else(|| {
            CliError::RustCompile {
                diagnostics: vec![format!(
                    "cargo build succeeded but did not report an executable for `{target_snake}`"
                )],
            }
        })?;
        (target_snake, exe)
    };

    let dest = match out_path {
        Some(p) if p.is_dir() => p.join(&bin_name),
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(&bin_name),
    };
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&built_exe, &dest)?;
    let profile = if release { "release" } else { "debug" };
    println!("Built native binary {} ({profile})", dest.display());
    Ok(())
}

fn run_rust_app(
    input: &Path,
    config_path: Option<&Path>,
    config: &ProjectConfig,
    release: bool,
    run_args: &[String],
) -> Result<(), CliError> {
    if !input.is_file() {
        return Err(CliError::Usage(format!(
            "`roc-forge run` expects a single `.roc` app file, got `{}`",
            input.display()
        )));
    }
    let target_mod = module_name_from_path(input);
    let target_snake = to_snake_case(&target_mod);
    let target_rs_name = format!("{target_snake}.rs");

    // Emit the target file and any sibling `.roc` files in its parent directory so local imports resolve.
    let parent_dir = input.parent().unwrap_or_else(|| Path::new("."));
    let sibling_files = collect_build_files(parent_dir, config)?;
    let resolved_cfg = find_config_path(input, config_path);

    if let Some(cargo_toml) = find_package_cargo_toml(input, config_path) {
        let project_root = cargo_toml
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let bin_name = find_bin_name_in_cargo_toml(&cargo_toml, &target_rs_name)
            .unwrap_or_else(|| target_snake.clone());
        let canon_cargo = fs::canonicalize(&cargo_toml).unwrap_or_else(|_| cargo_toml.clone());
        let stamp_path =
            run_cache_stamp_path(&canon_cargo.to_string_lossy(), &bin_name, release);
        let fp = compute_rust_run_fingerprint(
            input,
            &sibling_files,
            resolved_cfg.as_deref(),
            Some(&cargo_toml),
            &bin_name,
            release,
        );
        let exe = if let Some(cached_exe) = read_run_cache_hit(&stamp_path, &fp) {
            cached_exe
        } else {
            let out_dir = project_root.join(&config.out_dir);
            let emitted = emit_rust_tree(&sibling_files, config, config.int64, &out_dir)?;
            let manifest_str = cargo_toml.to_string_lossy().into_owned();
            let mut build_args = vec![
                "build",
                "--manifest-path",
                &manifest_str,
                "--bin",
                &bin_name,
                "--message-format=json",
            ];
            if release {
                build_args.push("--release");
            }
            let json_out =
                run_cargo_json_checked(&build_args, Some(&project_root), &emitted.rs_to_roc)?;
            let built_exe = extract_cargo_executable(&json_out, Some(&bin_name)).ok_or_else(|| {
                CliError::RustCompile {
                    diagnostics: vec![format!(
                        "cargo build succeeded but did not report an executable for bin `{bin_name}`"
                    )],
                }
            })?;
            write_run_cache_stamp(&stamp_path, &fp, &built_exe);
            built_exe
        };
        let status = Command::new(exe).args(run_args).status()?;
        if !status.success() {
            return Err(CliError::RunFailed(status.code().unwrap_or(1)));
        }
        return Ok(());
    }

    // Standalone `app [main!]` `.roc` file without a Cargo.toml: use a cached temp crate.
    let canon_input = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    let stamp_path = run_cache_stamp_path(&canon_input.to_string_lossy(), &target_snake, release);
    let fp = compute_rust_run_fingerprint(
        input,
        &sibling_files,
        resolved_cfg.as_deref(),
        None,
        &target_snake,
        release,
    );
    let exe = if let Some(cached_exe) = read_run_cache_hit(&stamp_path, &fp) {
        cached_exe
    } else {
        let mut scope_hash: u64 = 0xcbf2_9ce4_8422_2325;
        fnv1a_update(&mut scope_hash, canon_input.to_string_lossy().as_bytes());
        let cache_dir = env::temp_dir()
            .join("roc-forge-rs-run")
            .join(format!("{target_snake}-{scope_hash:016x}"));
        let src_dir = cache_dir.join("src");
        fs::create_dir_all(&src_dir)?;
        let emitted = emit_rust_tree(&sibling_files, config, config.int64, &src_dir)?;

        let cargo_toml_path = cache_dir.join("Cargo.toml");
        let cargo_toml_src = format!(
            "[workspace]\n\n[package]\nname = \"{target_snake}_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"{target_snake}\"\npath = \"src/{target_rs_name}\"\n"
        );
        write_if_changed(&cargo_toml_path, cargo_toml_src.as_bytes())?;

        let manifest_str = cargo_toml_path.to_string_lossy().into_owned();
        let mut build_args = vec![
            "build",
            "--manifest-path",
            &manifest_str,
            "--bin",
            &target_snake,
            "--message-format=json",
        ];
        if release {
            build_args.push("--release");
        }
        let json_out = run_cargo_json_checked(&build_args, Some(&cache_dir), &emitted.rs_to_roc)?;
        let built_exe = extract_cargo_executable(&json_out, Some(&target_snake)).ok_or_else(|| {
            CliError::RustCompile {
                diagnostics: vec![format!(
                    "cargo build succeeded but did not report an executable for `{target_snake}`"
                )],
            }
        })?;
        write_run_cache_stamp(&stamp_path, &fp, &built_exe);
        built_exe
    };
    let status = Command::new(exe).args(run_args).status()?;
    if !status.success() {
        return Err(CliError::RunFailed(status.code().unwrap_or(1)));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_watch_build_cycle(
    input: &Path,
    out_dir: Option<&Path>,
    emit: Option<EmitTarget>,
    int64: Option<Int64Mode>,
    sourcemap: bool,
    check_rust: bool,
    config_path: Option<&Path>,
    targets: Option<&[PathBuf]>,
) -> Result<Vec<String>, CliError> {
    let config = load_config(input, config_path)?;
    maybe_sync_std_package(input, config_path, &config)?;
    let target = emit.unwrap_or(config.emit);
    let int64_mode = int64.unwrap_or(config.int64);
    let emit_map = sourcemap || config.sourcemap;
    let project_base = find_config_path(input, config_path)
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let dest = match out_dir {
        Some(dir) => dir.to_path_buf(),
        None => match &project_base {
            Some(base) if target == EmitTarget::Rust => base.join(&config.out_dir),
            _ => PathBuf::from(&config.out_dir),
        },
    };
    let opts = CodegenOptions {
        target,
        int64: int64_mode,
        runtime_import: config.runtime_import.clone(),
        web_component_runtime_import: config.web_component_runtime_import.clone(),
        html: config.html.clone(),
    };
    write_runtimes(&dest, target, !config.components.is_empty())?;
    let all_files = collect_build_files(input, &config)?;
    let mut rebuilt = Vec::new();
    for (file, rel) in &all_files {
        if let Some(subset) = targets
            && !subset.contains(file)
        {
            continue;
        }
        if emit_single_file(file, rel, &config, &opts, &dest, emit_map)?.is_some() {
            rebuilt.push(module_name_from_path(file));
        }
    }
    if target == EmitTarget::Rust && check_rust {
        run_rust_check(input, config_path, &config)?;
    }
    Ok(rebuilt)
}

fn rust_type_to_roc_stub(raw: &str) -> String {
    let t = raw.trim().trim_start_matches("pub ").trim();
    if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
        return format!("List({})", rust_type_to_roc_stub(inner));
    }
    if let Some(inner) = t.strip_prefix("Result<").and_then(|s| s.strip_suffix('>'))
        && let Some((ok, err)) = split_top_level_comma(inner)
    {
        return format!(
            "Try({}, {})",
            rust_type_to_roc_stub(ok),
            rust_type_to_roc_stub(err)
        );
    }
    if let Some(inner) = t.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        if inner.trim().is_empty() {
            return "{}".to_string();
        }
        let parts = split_top_level_commas(inner)
            .into_iter()
            .map(rust_type_to_roc_stub)
            .collect::<Vec<_>>();
        return format!("({})", parts.join(", "));
    }
    match t {
        "String" | "&str" => "Str".to_string(),
        "bool" => "Bool".to_string(),
        "u8" => "U8".to_string(),
        "u16" => "U16".to_string(),
        "u32" => "U32".to_string(),
        "u64" | "usize" => "U64".to_string(),
        "i8" => "I8".to_string(),
        "i16" => "I16".to_string(),
        "i32" => "I32".to_string(),
        "i64" | "isize" => "I64".to_string(),
        "f32" => "F32".to_string(),
        "f64" => "F64".to_string(),
        "()" => "{}".to_string(),
        other => other
            .rsplit("::")
            .next()
            .unwrap_or(other)
            .trim()
            .to_string(),
    }
}

fn split_top_level_comma(s: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' | ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return Some((&s[..idx], &s[idx + 1..])),
            _ => {}
        }
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' | ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(s[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn render_rust_extern_stub(mod_name: &str, rust_path: &str, rust_src: Option<&str>) -> String {
    let mut out = format!(
        "# Auto-generated Roc 0.1.0 extern interface stub for `{rust_path}`.\n# Regenerate with `roc-forge stubs --rust`.\n\n{mod_name} :: [].{{\n"
    );
    let Some(src) = rust_src else {
        out.push_str("    # Rust source not found locally; mapped via `[rust.extern]`.\n}\n");
        return out;
    };

    // 1. Scan top-level `pub struct Name { pub field: Ty, ... }`
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = src[pos..].find("pub struct ") {
        let start = pos + rel;
        let line_start = src[..start].rfind('\n').map_or(0, |i| i + 1);
        if src[line_start..start].trim_start().starts_with("//") {
            pos = start + 11;
            continue;
        }
        let rest = &src[start + 11..];
        let name_end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let struct_name = &rest[..name_end];
        if let Some(open) = rest[name_end..].find('{')
            && rest[name_end..name_end + open].trim().is_empty()
            && let Some(close) = rest[name_end + open + 1..].find('}')
        {
            let body = &rest[name_end + open + 1..name_end + open + 1 + close];
            let mut fields = Vec::new();
            for line in body.lines() {
                let t = line.trim().trim_end_matches(',');
                if let Some(after_pub) = t.strip_prefix("pub ")
                    && let Some((fname, fty)) = after_pub.split_once(':')
                {
                    fields.push(format!(
                        "        {} : {},",
                        fname.trim(),
                        rust_type_to_roc_stub(fty)
                    ));
                }
            }
            if !fields.is_empty() {
                out.push_str(&format!("    {struct_name} : {{\n{}\n    }}\n\n", fields.join("\n")));
            }
            pos = start + 11 + name_end + open + close + 2;
        } else {
            pos = start + 11;
        }
    }

    // 2. Scan top-level `pub fn name(...) -> Ret`
    pos = 0;
    while pos < bytes.len() {
        let Some(rel) = src[pos..].find("pub fn ") else {
            break;
        };
        let start = pos + rel;
        let line_start = src[..start].rfind('\n').map_or(0, |i| i + 1);
        let indent = &src[line_start..start];
        if !indent.is_empty() {
            pos = start + 7;
            continue;
        }
        let rest = &src[start + 7..];
        let name_end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let fn_name = &rest[..name_end];
        let after_name = &rest[name_end..];
        let Some(open_paren) = after_name.find('(') else {
            pos = start + 7;
            continue;
        };
        // Find matching ')'
        let mut depth = 0usize;
        let mut close_paren = None;
        for (idx, ch) in after_name[open_paren..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        close_paren = Some(open_paren + idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(cp) = close_paren else {
            pos = start + 7;
            continue;
        };
        let raw_params = &after_name[open_paren + 1..cp];
        let after_params = &after_name[cp + 1..];
        let sig_end = after_params.find('{').unwrap_or(after_params.len());
        let ret_part = after_params[..sig_end]
            .split_once("->")
            .map_or("()", |(_, r)| r.split("where").next().unwrap_or(r).trim());

        let roc_params: Vec<String> = split_top_level_commas(raw_params)
            .into_iter()
            .filter_map(|p| p.split_once(':').map(|(_, ty)| rust_type_to_roc_stub(ty)))
            .collect();
        let params_rendered = if roc_params.is_empty() {
            "{}".to_string()
        } else {
            roc_params.join(", ")
        };
        let roc_ret = rust_type_to_roc_stub(ret_part);
        out.push_str(&format!("    {fn_name}! : {params_rendered} => {roc_ret}\n"));
        pos = start + 7 + name_end + cp + 1;
    }

    out.push_str("}\n");
    out
}

fn resolve_rust_extern_source(project_dir: &Path, rust_path: &str) -> Option<String> {
    let cargo_toml = project_dir.join("Cargo.toml");
    let parts: Vec<&str> = rust_path.split("::").collect();
    let crate_ident = parts.first()?;
    let mod_parts = &parts[1..];
    let dep_dirs = extract_local_path_deps(&cargo_toml);
    for dep_dir in dep_dirs {
        let dep_cargo = dep_dir.join("Cargo.toml");
        let Ok(raw) = fs::read_to_string(&dep_cargo) else {
            continue;
        };
        let pkg_matches = raw.lines().any(|line| {
            let t = line.trim();
            t.starts_with("name")
                && t.split_once('=').is_some_and(|(_, v)| {
                    v.trim().trim_matches('"').replace('-', "_") == *crate_ident
                })
        });
        if !pkg_matches {
            continue;
        }
        let mut candidate = dep_dir.join("src");
        if mod_parts.is_empty() {
            candidate = candidate.join("lib.rs");
        } else {
            for seg in &mod_parts[..mod_parts.len() - 1] {
                candidate = candidate.join(seg);
            }
            let last = mod_parts[mod_parts.len() - 1];
            let file_cand = candidate.join(format!("{last}.rs"));
            candidate = if file_cand.is_file() {
                file_cand
            } else {
                candidate.join(last).join("mod.rs")
            };
        }
        if let Ok(src) = fs::read_to_string(&candidate) {
            return Some(src);
        }
    }
    None
}

fn sync_rust_extern_stubs(
    project_dir: &Path,
    config: &ProjectConfig,
) -> Result<(PathBuf, usize), CliError> {
    let out_dir = project_dir.join("target").join("roc-forge").join("rust-externs");
    fs::create_dir_all(&out_dir)?;
    let mut count = 0usize;
    for (mod_name, rust_path) in &config.rust_externs {
        let src = resolve_rust_extern_source(project_dir, rust_path);
        let stub = render_rust_extern_stub(mod_name, rust_path, src.as_deref());
        let out_path = out_dir.join(format!("{mod_name}.roc"));
        write_if_changed(&out_path, stub.as_bytes())?;
        count += 1;
    }
    Ok((out_dir, count))
}

fn main() -> ExitCode {
    // Register live DataFusion 56 SQL unit-test executor so `Model.unit_test(...)` runs real
    // Arrow/DataFusion SQL against inline mock fixtures inside `roc-forge test --engine=eval`!
    roc_forge_eval::register_global_sql_unit_test_executor(std::sync::Arc::new(|spec| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime init failed: {e}"))?;
        rt.block_on(roc_forge_datafusion::run_sql_unit_test_in_datafusion(spec))
            .map_err(|e| e.to_string())
    }));

    let args: Vec<String> = env::args().skip(1).collect();
    match parse_cli(&args).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::RunFailed(code)) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_snapshot_diffs_config_and_incremental_roc_changes() {
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let t2 = SystemTime::UNIX_EPOCH + Duration::from_secs(20);
        let s1 = WatchSnapshot {
            config: Some((PathBuf::from("roc-forge.toml"), FileStamp { modified: t1, len: 50 })),
            roc_files: BTreeMap::from([
                (PathBuf::from("A.roc"), FileStamp { modified: t1, len: 100 }),
                (PathBuf::from("B.roc"), FileStamp { modified: t1, len: 200 }),
            ]),
        };
        assert_eq!(s1.diff(&s1), WatchDiff::Unchanged);

        let mut s2 = s1.clone();
        s2.roc_files
            .insert(PathBuf::from("B.roc"), FileStamp { modified: t2, len: 210 });
        assert_eq!(
            s1.diff(&s2),
            WatchDiff::RocFilesChanged(vec![PathBuf::from("B.roc")])
        );

        let mut s3 = s1.clone();
        s3.config = Some((PathBuf::from("roc-forge.toml"), FileStamp { modified: t2, len: 60 }));
        assert_eq!(s1.diff(&s3), WatchDiff::ConfigChanged);
    }

    #[test]
    fn parse_cli_handles_init_presets_and_watch_exec() {
        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        let cmd = parse_cli(&args(&["init", "my-app", "--ui=wa"])).expect("init wa");
        assert!(matches!(
            cmd,
            CliCommand::Init {
                ref dir,
                mode: InitMode::FullProject { ui: UiPreset::Wa, hmr: true },
                force: false,
            } if dir == Path::new("my-app")
        ));

        let cmd = parse_cli(&args(&["init", "--stubs-only", "--hmr", "--force"])).expect("stubs");
        assert!(matches!(
            cmd,
            CliCommand::Init {
                ref dir,
                mode: InitMode::StubsOnly { hmr: true },
                force: true,
            } if dir == Path::new(".")
        ));

        let cmd = parse_cli(&args(&["init", "--ui=minimal"])).expect("minimal");
        assert!(matches!(
            cmd,
            CliCommand::Init {
                ref dir,
                mode: InitMode::FullProject { ui: UiPreset::Minimal, hmr: false },
                force: false,
            } if dir == Path::new(".")
        ));

        let cmd = parse_cli(&args(&[
            "watch",
            "App.roc",
            "--exec",
            "mise run bundle-wa",
        ]))
        .expect("watch exec");
        assert!(matches!(
            cmd,
            CliCommand::Watch {
                exec_cmd: Some(ref hook),
                ..
            } if hook == "mise run bundle-wa"
        ));
    }

    #[test]
    fn scaffold_presets_compile_cleanly_through_roc_forge_pipeline() {
        for (ui, expect_pkg) in [
            (UiPreset::Minimal, false),
            (UiPreset::Wa, true),
            (UiPreset::Daisy, true),
        ] {
            let files = plan_scaffold(InitMode::FullProject { ui, hmr: true }, "demo-app");
            assert_eq!(
                files.iter().any(|f| f.rel_path == "package.json"),
                expect_pkg
            );

            let toml_raw = files
                .iter()
                .find(|f| f.rel_path == "roc-forge.toml")
                .expect("roc-forge.toml");
            let config = ProjectConfig::parse_toml(&toml_raw.content).expect("valid toml");
            assert!(config.component_for_module("HelloIsland").is_some());
            assert!(config.component_for_module("DevReload").is_some());

            let opts = CodegenOptions {
                target: EmitTarget::JavaScript { emit_dts: true },
                int64: Int64Mode::Number,
                runtime_import: config.runtime_import.clone(),
                web_component_runtime_import: config.web_component_runtime_import.clone(),
                html: config.html.clone(),
            };

            for file in &files {
                if !Path::new(file.rel_path)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("roc"))
                {
                    continue;
                }
                let mod_name = file.rel_path.trim_end_matches(".roc").to_string();
                if roc_forge_hir::is_builtin_runtime_module(&mod_name) {
                    continue;
                }
                let typed = Pipeline::parse(mod_name, &file.content)
                    .expect("parse scaffold roc")
                    .resolve(&config)
                    .expect("resolve scaffold roc")
                    .typecheck(Int64Mode::Number)
                    .expect("typecheck");
                let emitted = typed.emit(&opts, &config);
                assert!(!emitted.primary_code.is_empty());
            }
        }
    }

    #[test]
    fn write_scaffold_skips_existing_unless_forced() {
        let tmp = env::temp_dir().join(format!("roc-forge-init-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let files = plan_scaffold(InitMode::StubsOnly { hmr: true }, "demo");

        let first = write_scaffold(&tmp, &files, false).expect("first write");
        assert_eq!(first.written.len(), 4);
        assert!(first.skipped.is_empty());

        let second = write_scaffold(&tmp, &files, false).expect("second write");
        assert!(second.written.is_empty());
        assert_eq!(second.skipped.len(), 4);

        let forced = write_scaffold(&tmp, &files, true).expect("forced write");
        assert_eq!(forced.written.len(), 4);
        assert!(forced.skipped.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn target_std_package_sync_is_idempotent_and_skipped_by_collect() {
        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let cmd = parse_cli(&args(&["stubs", "."])).expect("parse stubs");
        assert!(matches!(
            cmd,
            CliCommand::Stubs { ref dir, rust: false } if dir == Path::new(".")
        ));

        let tmp = env::temp_dir().join(format!("roc-forge-std-pkg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("slices/demo/ui")).expect("mkdir");
        fs::write(
            tmp.join("main.roc"),
            "package [] {\n    web: \"./target/roc-forge/std/main.roc\",\n}\n",
        )
        .expect("write main.roc");
        fs::write(
            tmp.join("slices/demo/ui/Demo.roc"),
            "import web.Js\nimport web.JsJson\nDemo :: {}.{ f = |s| Js.encode_uri(s) }\n",
        )
        .expect("write Demo.roc");

        let std_dir = sync_std_package(&tmp).expect("first sync");
        assert!(std_dir.join("main.roc").is_file());
        assert!(std_dir.join("Js.roc").is_file());
        assert!(std_dir.join("JsJson.roc").is_file());
        assert!(std_dir.join("Attr.roc").is_file());
        assert!(std_dir.join("Html.roc").is_file());
        assert!(std_dir.join("Ui.roc").is_file());
        let first_stamp = read_stamp(&std_dir.join("Js.roc")).expect("stamp");

        let _ = sync_std_package(&tmp).expect("second sync");
        let second_stamp = read_stamp(&std_dir.join("Js.roc")).expect("stamp");
        assert_eq!(first_stamp, second_stamp);

        // `collect_roc_files` must skip `target/roc-forge/std/` and root package `main.roc`.
        let discovered = collect_roc_files(&tmp).expect("collect");
        assert_eq!(discovered, vec![tmp.join("slices/demo/ui/Demo.roc")]);

        // `import web.Js` and `import web.JsJson` resolve to BuiltinRuntime and emit cleanly.
        let src = fs::read_to_string(tmp.join("slices/demo/ui/Demo.roc")).expect("read Demo");
        let cfg = ProjectConfig::default();
        let typed = Pipeline::parse("Demo".to_string(), &src)
            .expect("parse")
            .resolve(&cfg)
            .expect("resolve")
            .typecheck(Int64Mode::Number)
            .expect("typecheck");
        let emitted = typed.emit(
            &CodegenOptions {
                target: EmitTarget::JavaScript { emit_dts: false },
                int64: Int64Mode::Number,
                runtime_import: cfg.runtime_import.clone(),
                web_component_runtime_import: cfg.web_component_runtime_import.clone(),
                html: cfg.html.clone(),
            },
            &cfg,
        );
        assert!(emitted.primary_code.contains("_roc.strEncodeUriComponent"));
        assert!(!emitted.primary_code.contains("./Js.js"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn web_component_template_scaffolds_and_compiles_cleanly() {
        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let cmd = parse_cli(&args(&["init", "risk-ticker", "--template=web-component"]))
            .expect("parse init --template=web-component");
        assert!(matches!(
            cmd,
            CliCommand::Init {
                mode: InitMode::WebComponent,
                ..
            }
        ));

        let files = plan_scaffold(InitMode::WebComponent, "risk-ticker");
        let toml = files
            .iter()
            .find(|f| f.rel_path == "roc-forge.toml")
            .expect("roc-forge.toml");
        let widget = files
            .iter()
            .find(|f| f.rel_path == "Widget.roc")
            .expect("Widget.roc");
        let cfg = ProjectConfig::parse_toml(&toml.content).expect("valid web-component roc-forge.toml");
        assert!(cfg.components.iter().any(|c| c.tag.as_str() == "risk-ticker"));

        let typed = Pipeline::parse("Widget".to_string(), &widget.content)
            .expect("parse Widget.roc")
            .resolve(&cfg)
            .expect("resolve Widget.roc")
            .typecheck(Int64Mode::Number)
            .expect("typecheck");
        let emitted = typed.emit(
            &CodegenOptions {
                target: EmitTarget::JavaScript { emit_dts: false },
                int64: Int64Mode::Number,
                runtime_import: cfg.runtime_import.clone(),
                web_component_runtime_import: cfg.web_component_runtime_import.clone(),
                html: cfg.html.clone(),
            },
            &cfg,
        );
        assert!(emitted.primary_code.contains("customElements.define(\"risk-ticker\""));
    }

    #[test]
    fn watch_notify_flag_posts_json_to_loopback_and_rejects_external_hosts() {
        use std::net::TcpListener;

        let args = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let cmd = parse_cli(&args(&[
            "watch",
            "src",
            "--notify",
            "http://127.0.0.1:3040/api/dev/widget-rebuilt",
        ]))
        .expect("parse watch --notify");
        assert!(matches!(
            cmd,
            CliCommand::Watch {
                notify_url: Some(ref u),
                ..
            } if u == "http://127.0.0.1:3040/api/dev/widget-rebuilt"
        ));

        // Non-loopback host must be refused
        assert!(notify_http_endpoint("http://example.com/api/dev", &["Demo".into()]).is_err());

        // Loopback round-trip
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).expect("read");
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
            req
        });

        let status = notify_http_endpoint(
            &format!("http://{addr}/api/dev/widget-rebuilt"),
            &["TradesTable".to_string()],
        )
        .expect("notify loopback");
        assert_eq!(status, 200);
        let received = handle.join().expect("server thread");
        assert!(received.starts_with("POST /api/dev/widget-rebuilt HTTP/1.1"));
        assert!(received.contains("\"widget\":\"TradesTable\""));
    }

    #[test]
    fn hir_duplicate_binding_formats_rust_style_snippet_with_carets() {
        let src = "x = 1\nx = 2\n";
        let cfg = ProjectConfig::default();
        let Err(err) = Pipeline::parse("Dup.roc".to_string(), src)
            .expect("parse")
            .resolve(&cfg)
        else {
            panic!("expected duplicate binding error");
        };
        let rendered = err.to_string();
        assert!(rendered.contains("resolution error: duplicate binding `x`"), "{rendered}");
        assert!(rendered.contains("--> Dup.roc:2:1"), "{rendered}");
        assert!(rendered.contains('^'), "{rendered}");
    }

    #[test]
    fn build_emit_rs_outputs_snake_case_rust_without_js_runtimes() {
        let tmp = env::temp_dir().join(format!("roc-forge-emit-rs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let src_path = tmp.join("SampleDomain.roc");
        let out_dir = tmp.join("gen");
        fs::write(
            &src_path,
            "SampleDomain :: {}.{\n    Status : [Ready, Done]\n    is_ready : Status -> Bool\n    is_ready = |s| match s {\n        Ready => True\n        Done => False\n    }\n}\nexpect {\n    SampleDomain.is_ready(Ready)\n}\n",
        )
        .expect("write roc");

        let args = vec![
            "build".to_string(),
            src_path.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
            "--out".to_string(),
            out_dir.to_string_lossy().into_owned(),
        ];
        let cmd = parse_cli(&args).expect("parse build --emit=rs");
        assert!(matches!(
            cmd,
            CliCommand::Build {
                emit: Some(EmitTarget::Rust),
                ..
            }
        ));
        run(cmd).expect("run build --emit=rs");

        let rs_path = out_dir.join("sample_domain.rs");
        assert!(rs_path.is_file(), "expected {}", rs_path.display());
        assert!(!out_dir.join("roc-runtime.js").exists());
        let code = fs::read_to_string(&rs_path).expect("read rs");
        assert!(code.contains("pub enum Status"));
        assert!(code.contains("pub fn is_ready(s: Status) -> bool"));
        assert!(code.contains("fn expect_1()"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_emit_rs_runs_standalone_dict_set_and_slice_pattern_expects() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-standalone-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let src_path = tmp.join("WordStats.roc");
        fs::write(
            &src_path,
            r#"
count_words : List(Str) -> Dict(Str, U64)
count_words = |words| {
    var $counts = Dict.empty({})
    for w in words {
        prev = match Dict.get($counts, w) {
            Ok(n) => n
            Err(_) => 0.U64
        }
        $counts = Dict.insert($counts, w, prev + 1)
    }
    $counts
}

unique_count : List(Str) -> U64
unique_count = |words| Set.from_list(words).len()

describe_args : List(Str) -> Str
describe_args = |xs| match xs {
    [] => "none"
    ["-h" | "--help"] => "help"
    [head, .. as tail] => "${head}:${tail.len().to_str()}"
}

expect {
    m = count_words(["a", "b", "a", "c", "a"])
    Dict.get(m, "a") == Ok(3.U64)
        and Dict.contains(m, "b")
        and unique_count(["x", "y", "x"]) == 2.U64
        and describe_args([]) == "none"
        and describe_args(["--help"]) == "help"
        and describe_args(["run", "a", "b"]) == "run:2"
}
"#,
        )
        .expect("write roc");

        let args = vec![
            "test".to_string(),
            src_path.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
        ];
        let cmd = parse_cli(&args).expect("parse test --emit=rs");
        run(cmd).expect("standalone rust test should pass");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_emit_rs_remaps_rustc_type_error_to_exact_roc_line() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-diag-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let src_path = tmp.join("TypeMismatch.roc");
        fs::write(
            &src_path,
            "add_one : U64 -> U64\nadd_one = |n| n + 1\n\nbad_call : {} -> U64\nbad_call = |{}| {\n    add_one(\"not_a_num\")\n}\n",
        )
        .expect("write roc");

        let args = vec![
            "test".to_string(),
            src_path.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
        ];
        let cmd = parse_cli(&args).expect("parse");
        let Err(err) = run(cmd) else {
            panic!("expected rustc type error to fail");
        };
        let rendered = err.to_string();
        assert!(
            rendered.contains("TypeMismatch.roc:6"),
            "expected remapped diagnostic pointing to TypeMismatch.roc:6, got:\n{rendered}"
        );
        assert!(
            rendered.contains("add_one(\"not_a_num\")"),
            "expected original Roc source line in diagnostic, got:\n{rendered}"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn run_emit_rs_executes_standalone_app_and_forwards_args_and_exit_code() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-run-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let src_path = tmp.join("MiniCli.roc");
        fs::write(
            &src_path,
            r#"
app [main!] { pf: platform "std" }

main! : List(Str) => Try({}, [Exit(I32)])
main! = |argv| match argv {
    ["ok"] => Ok({})
    ["fail"] => Err(Exit(7))
    _ => Err(Exit(2))
}
"#,
        )
        .expect("write roc");

        let ok_cmd = parse_cli(&[
            "run".to_string(),
            src_path.to_string_lossy().into_owned(),
            "--".to_string(),
            "ok".to_string(),
        ])
        .expect("parse run ok");
        run(ok_cmd).expect("run with `ok` should exit 0");

        let fail_cmd = parse_cli(&[
            "run".to_string(),
            src_path.to_string_lossy().into_owned(),
            "--".to_string(),
            "fail".to_string(),
        ])
        .expect("parse run fail");
        assert!(matches!(run(fail_cmd), Err(CliError::RunFailed(7))));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn check_emit_rs_verifies_generics_and_nominal_methods_and_remaps_errors() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-check-cli-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let ok_path = tmp.join("ValidDomain.roc");
        fs::write(
            &ok_path,
            r#"
ValidDomain :: [].{
    Email := Str.{
        parse : Str -> Try(Email, [InvalidEmail])
        parse = |raw| if raw.contains("@") { Ok(Email(raw)) } else { Err(InvalidEmail) }

        as_str : Email -> Str
        as_str = |Email(s)| s
    }

    first_or : List(a), a -> a
    first_or = |xs, fallback| match xs.get(0) {
        Ok(v) => v
        Err(_) => fallback
    }

    expect {
        first_or(["a", "b"], "z") == "a"
            and match Email.parse("alice@caspian.io") {
                Ok(e) => e.as_str() == "alice@caspian.io"
                Err(_) => False
            }
    }
}
"#,
        )
        .expect("write valid roc");

        let ok_cmd = parse_cli(&[
            "check".to_string(),
            ok_path.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
        ])
        .expect("parse check");
        run(ok_cmd).expect("check --emit=rs should pass");

        let test_cmd = parse_cli(&[
            "test".to_string(),
            ok_path.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
        ])
        .expect("parse test");
        run(test_cmd).expect("test --emit=rs should pass");

        let bad_path = tmp.join("BadCheck.roc");
        fs::write(
            &bad_path,
            "need_u64 : U64 -> U64\nneed_u64 = |n| n + 1\n\ncaller : {} -> U64\ncaller = |{}| need_u64(\"wrong\")\n",
        )
        .expect("write bad roc");
        let bad_cmd = parse_cli(&[
            "check".to_string(),
            bad_path.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
        ])
        .expect("parse bad check");
        let Err(err) = run(bad_cmd) else {
            panic!("expected check --emit=rs to fail");
        };
        let rendered = err.to_string();
        assert!(rendered.contains("BadCheck.roc:5"), "expected line 5:\n{rendered}");
        assert!(rendered.contains("`U64`"), "expected Roc type U64:\n{rendered}");
        assert!(rendered.contains("`Str`"), "expected Roc type Str:\n{rendered}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn run_emit_rs_fast_path_cache_hits_and_invalidates_on_source_edit() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let src_path = tmp.join("CacheCli.roc");
        fs::write(
            &src_path,
            "app [main!] { pf: platform \"std\" }\nmain! : List(Str) => Try({}, [Exit(I32)])\nmain! = |_| Err(Exit(3))\n",
        )
        .expect("write v1");

        let run_once = || {
            let cmd = parse_cli(&[
                "run".to_string(),
                "--engine=rs".to_string(),
                src_path.to_string_lossy().into_owned(),
            ])
            .expect("parse run");
            run(cmd)
        };
        assert!(matches!(run_once(), Err(CliError::RunFailed(3))));
        // Second invocation hits the fast-path cache and still returns exit 3.
        let t0 = Instant::now();
        assert!(matches!(run_once(), Err(CliError::RunFailed(3))));
        let warm_ms = t0.elapsed().as_millis();
        assert!(
            warm_ms < 250,
            "expected warm fast-path cache hit <250ms, took {warm_ms}ms"
        );

        // Editing the .roc file MUST invalidate the cache and produce the new exit code.
        fs::write(
            &src_path,
            "app [main!] { pf: platform \"std\" }\nmain! : List(Str) => Try({}, [Exit(I32)])\nmain! = |_| Err(Exit(9))\n",
        )
        .expect("write v2");
        assert!(matches!(run_once(), Err(CliError::RunFailed(9))));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn roc_cli_template_scaffolds_checks_tests_and_runs_cleanly() {
        let tmp = env::temp_dir().join(format!("roc-forge-roc-cli-tpl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let init_cmd = parse_cli(&[
            "init".to_string(),
            tmp.to_string_lossy().into_owned(),
            "--template=roc-cli".to_string(),
        ])
        .expect("parse init roc-cli");
        run(init_cmd).expect("init --template roc-cli should succeed");

        let roc_dir = tmp.join("roc");
        let check_cmd = parse_cli(&["check".to_string(), roc_dir.to_string_lossy().into_owned()])
            .expect("parse check");
        run(check_cmd).expect("check on scaffolded roc-cli should pass");

        let test_cmd = parse_cli(&["test".to_string(), roc_dir.to_string_lossy().into_owned()])
            .expect("parse test");
        run(test_cmd).expect("test on scaffolded roc-cli should pass");

        let main_roc = roc_dir.join("main.roc");
        let run_ok = parse_cli(&[
            "run".to_string(),
            main_roc.to_string_lossy().into_owned(),
            "--".to_string(),
            "count".to_string(),
            "a".to_string(),
            "b".to_string(),
            "a".to_string(),
        ])
        .expect("parse run");
        run(run_ok).expect("run on scaffolded roc-cli should succeed");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_emit_rs_bin_compiles_and_executes_standalone_native_binary() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-build-bin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");
        let src = tmp.join("SoloTool.roc");
        fs::write(
            &src,
            r#"
app [main!] { pf: platform "std" }

main! : List(Str) => Try({}, [Exit(I32)])
main! = |argv| match argv {
    ["ping"] => Ok({})
    _ => Err(Exit(5))
}
"#,
        )
        .expect("write solo tool");

        let out_bin = tmp.join("out").join("solo-tool");
        let build_cmd = parse_cli(&[
            "build".to_string(),
            src.to_string_lossy().into_owned(),
            "--emit=rs".to_string(),
            "--bin".to_string(),
            "--out".to_string(),
            out_bin.to_string_lossy().into_owned(),
        ])
        .expect("parse build --bin");
        run(build_cmd).expect("build --emit=rs --bin should succeed");
        assert!(out_bin.is_file(), "expected standalone native binary at {}", out_bin.display());

        let ok_status = Command::new(&out_bin).arg("ping").status().expect("exec ping");
        assert!(ok_status.success());
        let err_status = Command::new(&out_bin).arg("other").status().expect("exec other");
        assert_eq!(err_status.code(), Some(5));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn roc_cli_ops_std_template_and_watch_check_and_rust_stubs_work() {
        let tmp = env::temp_dir().join(format!("roc-forge-rs-levelup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);

        // 1. `roc-forge init --template roc-cli --cli-std ../roc-cli-std`
        let init_cmd = parse_cli(&[
            "init".to_string(),
            tmp.to_string_lossy().into_owned(),
            "--template=roc-cli".to_string(),
            "--cli-std=../roc-cli-std".to_string(),
        ])
        .expect("parse init --cli-std");
        run(init_cmd).expect("init --cli-std should succeed");
        let cargo_raw = fs::read_to_string(tmp.join("Cargo.toml")).expect("read Cargo.toml");
        assert!(cargo_raw.contains("roc-cli-std = { path = \"../roc-cli-std\" }"));
        let toml_raw = fs::read_to_string(tmp.join("roc-forge.toml")).expect("read roc-forge.toml");
        assert!(toml_raw.contains("[rust.extern.Cedar]"));
        assert!(toml_raw.contains("[rust.extern.K8s]"));
        assert!(toml_raw.contains("[rust.extern.Aws]"));

        // 2. `roc-forge stubs --rust` scanning a local path dep crate
        let stub_dep = tmp.join("my_ext");
        fs::create_dir_all(stub_dep.join("src")).expect("mkdir ext");
        fs::write(
            stub_dep.join("Cargo.toml"),
            "[package]\nname = \"my-ext\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("write ext Cargo.toml");
        fs::write(
            stub_dep.join("src").join("demo.rs"),
            "pub struct Item {\n    pub name: String,\n    pub count: u64,\n}\n\npub fn fetch(url: String) -> Result<Vec<Item>, String> {\n    let _ = url;\n    Ok(Vec::new())\n}\n",
        )
        .expect("write ext demo.rs");
        let stub_proj = tmp.join("stub_proj");
        fs::create_dir_all(&stub_proj).expect("mkdir stub_proj");
        fs::write(
            stub_proj.join("Cargo.toml"),
            "[package]\nname = \"stub_proj\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nmy-ext = { path = \"../my_ext\" }\n",
        )
        .expect("write stub_proj Cargo.toml");
        fs::write(
            stub_proj.join("roc-forge.toml"),
            "[emit]\nformat = \"rs\"\nout_dir = \"src/gen\"\n\n[rust.extern.Demo]\npath = \"my_ext::demo\"\n",
        )
        .expect("write stub_proj roc-forge.toml");
        let stubs_cmd = parse_cli(&[
            "stubs".to_string(),
            stub_proj.to_string_lossy().into_owned(),
            "--rust".to_string(),
        ])
        .expect("parse stubs --rust");
        run(stubs_cmd).expect("stubs --rust should succeed");
        let generated_stub = fs::read_to_string(
            stub_proj
                .join("target")
                .join("roc-forge")
                .join("rust-externs")
                .join("Demo.roc"),
        )
        .expect("read Demo.roc stub");
        assert!(generated_stub.contains("Item : {"), "stub missing Item struct:\n{generated_stub}");
        assert!(
            generated_stub.contains("fetch! : Str => Try(List(Item), Str)"),
            "stub missing typed fetch! signature:\n{generated_stub}"
        );

        // 3. `roc-forge watch --emit=rs --check` incremental build + rustc verification cycle
        let watch_proj = tmp.join("watch_proj");
        let init_standalone = parse_cli(&[
            "init".to_string(),
            watch_proj.to_string_lossy().into_owned(),
            "--template=roc-cli".to_string(),
        ])
        .expect("parse watch init");
        run(init_standalone).expect("init watch proj");
        let rebuilt = run_watch_build_cycle(
            &watch_proj.join("roc"),
            None,
            Some(EmitTarget::Rust),
            None,
            false,
            true,
            None,
            None,
        )
        .expect("watch --emit=rs --check cycle should succeed");
        assert!(rebuilt.len() >= 2);
        assert!(watch_proj.join("src").join("gen").join("main.rs").is_file());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_cli_supports_eval_and_run_dash_e_one_liners() {
        let cmd = parse_cli(&[
            "eval".to_string(),
            "--ext=aws,k8s".to_string(),
            "--json".to_string(),
            "x = 21\nx * 2".to_string(),
            "--".to_string(),
            "alpha".to_string(),
            "beta".to_string(),
        ])
        .expect("parse eval with assignment expression");
        match cmd {
            CliCommand::Eval {
                expr,
                ext_policy,
                output_format,
                run_args,
                ..
            } => {
                assert_eq!(expr, "x = 21\nx * 2");
                assert_eq!(ext_policy.cli_exts, vec!["aws", "k8s"]);
                assert!(!ext_policy.no_defaults);
                assert_eq!(output_format, EvalOutputFormat::Json);
                assert_eq!(run_args, vec!["alpha", "beta"]);
            }
            other => panic!("expected Eval, got {other:?}"),
        }

        let cmd = parse_cli(&[
            "run".to_string(),
            "-e".to_string(),
            "1 + 2 == 3".to_string(),
            "--no-ext".to_string(),
            "--ext".to_string(),
            "aws".to_string(),
            "--output=table".to_string(),
        ])
        .expect("parse run -e --no-ext --output=table");
        match cmd {
            CliCommand::Eval {
                expr,
                ext_policy,
                output_format,
                ..
            } => {
                assert_eq!(expr, "1 + 2 == 3");
                assert_eq!(ext_policy.cli_exts, vec!["aws"]);
                assert!(ext_policy.no_defaults);
                assert_eq!(output_format, EvalOutputFormat::Table);
            }
            other => panic!("expected Eval from run -e, got {other:?}"),
        }

        let cmd = parse_cli(&["eval".to_string(), "-5 + 10".to_string()])
            .expect("parse eval starting with negative number");
        match cmd {
            CliCommand::Eval { expr, .. } => assert_eq!(expr, "-5 + 10"),
            other => panic!("expected Eval, got {other:?}"),
        }

        let cmd = parse_cli(&[
            "ext".to_string(),
            "enable".to_string(),
            "--local".to_string(),
            "k8s".to_string(),
            "aws".to_string(),
        ])
        .expect("parse ext enable --local");
        match cmd {
            CliCommand::ExtEnable { names, local, .. } => {
                assert_eq!(names, vec!["k8s", "aws"]);
                assert!(local);
            }
            other => panic!("expected ExtEnable, got {other:?}"),
        }

        let cmd = parse_cli(&["ext".to_string(), "disable".to_string(), "aws".to_string()])
            .expect("parse ext disable");
        match cmd {
            CliCommand::ExtDisable { names, local, .. } => {
                assert_eq!(names, vec!["aws"]);
                assert!(!local);
            }
            other => panic!("expected ExtDisable, got {other:?}"),
        }
    }
}
