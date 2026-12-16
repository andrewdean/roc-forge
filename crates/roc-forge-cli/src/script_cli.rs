//! Instant Roc 0.1.0 scripting (`roc-forge eval`, `roc-forge run`, `roc-forge repl`, `roc-forge test --engine=eval`).

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use roc_forge_eval::{Evaluator, ModuleLoader, ReplSession, run_script_main};
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError, ScriptPipeline,
    ScriptValue, sha256_hex,
};
use roc_forge_wasm::{WasmCompileMode, WasmScriptEngine, compile_wasm};

use crate::extension_host::{
    ExtensionPolicy, LazyExtensionClient, discover_installed_extensions, env_enabled_extensions,
    load_enabled_extensions, load_global_extensions_config,
};

/// Built-in CLI host modules automatically imported in `roc-forge eval` and `roc-forge repl`.
const BUILTIN_CLI_MODULES: &[&str] = &[
    "Term", "Stdout", "Stderr", "Args", "Env", "Fs", "Path", "Hash",
];

/// Execution engine selected for `roc-forge run` / `roc-forge test`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScriptEngine {
    /// Instant in-process HIR interpreter (`< 5 ms` startup, zero compilation).
    #[default]
    Eval,
    /// Sandboxed WebAssembly engine (Wasmtime with fuel & memory caps).
    Wasm,
    /// Native Rust transpilation via `cargo run` / `cargo test`.
    Rs,
}

impl FromStr for ScriptEngine {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "eval" | "interp" | "interpreter" => Ok(Self::Eval),
            "wasm" | "wasmtime" => Ok(Self::Wasm),
            "rs" | "rust" | "native" => Ok(Self::Rs),
            other => Err(format!(
                "unknown --engine `{other}` (expected `eval`, `wasm`, or `rs`)"
            )),
        }
    }
}

/// Filesystem-backed `ModuleLoader` resolving sibling `.roc` imports from a root directory.
pub struct FsModuleLoader {
    roots: Vec<PathBuf>,
}

impl FsModuleLoader {
    pub fn new(base_dir: &Path, include_dirs: &[String]) -> Self {
        let mut roots = vec![base_dir.to_path_buf()];
        for inc in include_dirs {
            let candidate = base_dir.join(inc);
            if candidate.is_dir() {
                roots.push(candidate);
            }
        }
        Self { roots }
    }
}

impl ModuleLoader for FsModuleLoader {
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError> {
        let rel = format!("{}.roc", import_path.replace('.', "/"));
        for root in &self.roots {
            let candidate = root.join(&rel);
            if candidate.is_file() {
                return fs::read_to_string(&candidate).map_err(|err| ScriptError::HostError {
                    module: "Loader".to_owned(),
                    function: "load_source".to_owned(),
                    message: format!("failed to read `{}`: {err}", candidate.display()),
                });
            }
        }
        Err(ScriptError::UndefinedSymbol {
            name: format!("module `{import_path}` (searched {})", self.roots.len()),
        })
    }
}

/// Builds the built-in CLI scripting host (`Term`, `Args`, `Env`, `Fs`, `Path`, `Hash`).
pub fn build_cli_host(run_args: Vec<String>) -> HostRegistry {
    let mut reg = HostRegistry::empty();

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
    reg.register("Env", "cwd", |_ctx, _args| match env::current_dir() {
        Ok(p) => Ok(ScriptValue::ok(ScriptValue::str(
            p.to_string_lossy().into_owned(),
        ))),
        Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
    });

    // Fs.*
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
    reg.register("Fs", "exists", |_ctx, args| {
        let path = args.first().map_or(String::new(), script_val_display);
        Ok(ScriptValue::Bool(Path::new(&path).exists()))
    });
    reg.register("Fs", "list_dir", |_ctx, args| {
        let path = args.first().map_or_else(|| ".".to_owned(), script_val_display);
        match fs::read_dir(&path) {
            Ok(entries) => {
                let mut names = Vec::new();
                for entry in entries.flatten() {
                    names.push(ScriptValue::str(
                        entry.file_name().to_string_lossy().into_owned(),
                    ));
                }
                Ok(ScriptValue::ok(ScriptValue::list(names)))
            }
            Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
        }
    });

    // Path.*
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

    // Hash.*
    reg.register("Hash", "sha256_utf8", |_ctx, args| {
        let text = args.first().map_or(String::new(), script_val_display);
        Ok(ScriptValue::str(sha256_hex(text.as_bytes())))
    });

    reg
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
    let mut rec: BTreeMap<std::sync::Arc<str>, ScriptValue> = BTreeMap::new();
    rec.insert(std::sync::Arc::from("flags"), ScriptValue::list(flags));
    rec.insert(
        std::sync::Arc::from("positionals"),
        ScriptValue::list(positionals),
    );
    ScriptValue::record(rec)
}

fn script_val_display(val: &ScriptValue) -> String {
    match val {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn collect_auto_imports(ext_clients: &[LazyExtensionClient]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut modules = Vec::new();
    for &m in BUILTIN_CLI_MODULES {
        if seen.insert(m.to_owned()) {
            modules.push(m.to_owned());
        }
    }
    for client in ext_clients {
        for m in &client.meta().modules {
            if seen.insert(m.clone()) {
                modules.push(m.clone());
            }
        }
    }
    modules
}

fn wrap_inline_eval_module(expr_src: &str, auto_imports: &[String]) -> String {
    let mut user_imports: Vec<&str> = Vec::new();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut in_header = true;

    for line in expr_src.lines() {
        let trimmed = line.trim();
        if in_header {
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with("import ") {
                user_imports.push(trimmed);
                continue;
            }
            in_header = false;
        }
        body_lines.push(line);
    }

    let user_imported_aliases: BTreeSet<&str> = user_imports
        .iter()
        .filter_map(|imp| {
            let rest = imp.strip_prefix("import ")?.trim();
            let head = rest.split_whitespace().next()?;
            Some(head.rsplit('.').next().unwrap_or(head))
        })
        .collect();

    let mut src = String::from("module [__eval]\n");
    for mod_name in auto_imports {
        if !user_imported_aliases.contains(mod_name.as_str()) {
            src.push_str("import ext.");
            src.push_str(mod_name);
            src.push('\n');
        }
    }
    for imp in &user_imports {
        src.push_str(imp);
        src.push('\n');
    }
    src.push_str("\n__eval = |args| {\n");
    if body_lines.iter().all(|l| l.trim().is_empty()) {
        src.push_str("    {}\n");
    } else {
        for line in body_lines {
            if line.trim().is_empty() {
                src.push('\n');
            } else {
                src.push_str("    ");
                src.push_str(line);
                src.push('\n');
            }
        }
    }
    src.push_str("}\n");
    src
}

/// Evaluates an inline Roc 0.1.0 one-liner expression or block instantaneously via `roc-forge-eval`.
///
/// Built-in CLI host modules (`Term`, `Fs`, `Env`, `Args`, `Path`, `Hash`, `Stdout`, `Stderr`)
/// and any explicitly opted-in `--ext` modules are auto-imported without boilerplate; un-enabled
/// extensions remain strictly out of scope.
pub fn run_eval_inline(
    expr_src: &str,
    config: &ProjectConfig,
    ext_policy: &ExtensionPolicy,
    run_args: &[String],
    json_output: bool,
) -> Result<i32, ScriptError> {
    let loader = FsModuleLoader::new(Path::new("."), &config.include_dirs);
    let mut host = build_cli_host(run_args.to_vec());
    let ext_clients = load_enabled_extensions(ext_policy, &config.extensions, &mut host)?;
    let auto_imports = collect_auto_imports(&ext_clients);
    let wrapped = wrap_inline_eval_module(expr_src, &auto_imports);

    let ctx = ScriptContext {
        argv: run_args.to_vec(),
        ..ScriptContext::default()
    };
    let pipeline = ScriptPipeline::from_source("<eval>", &wrapped)
        .verify(config, config.int64)?
        .authorize(CapabilityProfile::Unrestricted)?;
    let mut eval =
        Evaluator::new(&host, &ctx, EvalBudget::cli_default()).with_module_loader(&loader);
    let env = eval.load_module(&pipeline)?;

    let argv_val = ScriptValue::list(run_args.iter().map(|a| ScriptValue::str(a.clone())).collect());
    let outcome = eval.call_function(&env, "__eval", &[argv_val])?;

    if let ScriptValue::Tag { name, payload } = &outcome.value
        && name.as_ref() == "Err"
    {
        if let Some(ScriptValue::Tag {
            name: inner_name,
            payload: inner_payload,
        }) = payload.first()
            && inner_name.as_ref() == "Exit"
        {
            return match inner_payload.first() {
                Some(ScriptValue::I64(code)) => Ok(i32::try_from(*code).unwrap_or(1)),
                Some(ScriptValue::U64(code)) => Ok(i32::try_from(*code).unwrap_or(1)),
                _ => Ok(1),
            };
        }
        if let Some(first) = payload.first() {
            eprintln!("error: {first}");
        }
        return Ok(1);
    }

    if json_output {
        let rendered = serde_json::to_string(&outcome.value.to_json()).map_err(|err| {
            ScriptError::HostError {
                module: "Cli".to_owned(),
                function: "json_encode".to_owned(),
                message: err.to_string(),
            }
        })?;
        println!("{rendered}");
        return Ok(0);
    }

    match outcome.value {
        ScriptValue::Unit => Ok(0),
        ScriptValue::Tag { name, payload }
            if name.as_ref() == "Ok"
                && (payload.is_empty()
                    || (payload.len() == 1 && matches!(payload[0], ScriptValue::Unit))) =>
        {
            Ok(0)
        }
        other => {
            println!("{other}");
            Ok(0)
        }
    }
}

/// Executes a `.roc` script instantaneously via `roc-forge-eval`.
pub fn run_eval_script(
    input: &Path,
    config: &ProjectConfig,
    ext_policy: &ExtensionPolicy,
    run_args: &[String],
) -> Result<i32, ScriptError> {
    let source = fs::read_to_string(input).map_err(|err| ScriptError::HostError {
        module: "Cli".to_owned(),
        function: "read_script".to_owned(),
        message: format!("failed to read `{}`: {err}", input.display()),
    })?;
    let mod_name = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main")
        .to_owned();
    let base_dir = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let loader = FsModuleLoader::new(&base_dir, &config.include_dirs);
    let mut host = build_cli_host(run_args.to_vec());
    let _ext_clients = load_enabled_extensions(ext_policy, &config.extensions, &mut host)?;
    let ctx = ScriptContext {
        argv: run_args.to_vec(),
        ..ScriptContext::default()
    };

    let pipeline = ScriptPipeline::from_source(&mod_name, &source)
        .verify(config, config.int64)?
        .authorize(CapabilityProfile::Unrestricted)?;
    let mut eval = Evaluator::new(&host, &ctx, EvalBudget::cli_default()).with_module_loader(&loader);
    let env = eval.load_module(&pipeline)?;

    let entry_fn = if env.get("main!").is_some() {
        "main!"
    } else if env.get("main").is_some() {
        "main"
    } else {
        // Fallback to `run_script_main` error reporting.
        let _ = run_script_main(
            &mod_name,
            &source,
            CapabilityProfile::Unrestricted,
            &host,
            &ctx,
            EvalBudget::cli_default(),
            Some(&loader),
        )?;
        return Ok(0);
    };

    let argv_val = ScriptValue::list(run_args.iter().map(|a| ScriptValue::str(a.clone())).collect());
    let outcome = eval.call_function(&env, entry_fn, &[argv_val])?;
    match outcome.value {
        ScriptValue::Unit => Ok(0),
        ScriptValue::I64(code) => Ok(i32::try_from(code).unwrap_or(1)),
        ScriptValue::U64(code) => Ok(i32::try_from(code).unwrap_or(1)),
        ScriptValue::Tag { name, payload } if name.as_ref() == "Ok" => match payload.first() {
            Some(ScriptValue::I64(code)) => Ok(i32::try_from(*code).unwrap_or(0)),
            Some(ScriptValue::U64(code)) => Ok(i32::try_from(*code).unwrap_or(0)),
            _ => Ok(0),
        },
        ScriptValue::Tag { name, payload } if name.as_ref() == "Err" => {
            if let Some(ScriptValue::Tag {
                name: inner_name,
                payload: inner_payload,
            }) = payload.first()
                && inner_name.as_ref() == "Exit"
            {
                match inner_payload.first() {
                    Some(ScriptValue::I64(code)) => return Ok(i32::try_from(*code).unwrap_or(1)),
                    Some(ScriptValue::U64(code)) => return Ok(i32::try_from(*code).unwrap_or(1)),
                    _ => return Ok(1),
                }
            }
            if let Some(first) = payload.first() {
                eprintln!("script error: {first}");
            }
            Ok(1)
        }
        other => {
            println!("{other}");
            Ok(0)
        }
    }
}

/// Evaluates `expect` assertions in all collected `.roc` files using `roc-forge-eval`.
pub fn run_eval_tests(
    files: &[PathBuf],
    config: &ProjectConfig,
    int64_mode: Int64Mode,
    ext_policy: &ExtensionPolicy,
) -> Result<bool, ScriptError> {
    let mut host = build_cli_host(Vec::new());
    let _ext_clients = load_enabled_extensions(ext_policy, &config.extensions, &mut host)?;
    let ctx = ScriptContext::default();
    let mut total_passed = 0usize;
    let mut total_failed = 0usize;

    for file in files {
        let mod_name = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Test")
            .to_owned();
        if config.externs.contains_key(&mod_name)
            || roc_forge_hir::is_builtin_runtime_module(&mod_name)
        {
            continue;
        }
        let source = fs::read_to_string(file).map_err(|err| ScriptError::HostError {
            module: "Test".to_owned(),
            function: "read_file".to_owned(),
            message: format!("failed to read `{}`: {err}", file.display()),
        })?;
        let pipeline = ScriptPipeline::from_source(&mod_name, &source)
            .verify(config, int64_mode)?
            .authorize(CapabilityProfile::Unrestricted)?;
        if pipeline.hir().expects.is_empty() {
            continue;
        }
        let base_dir = file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let loader = FsModuleLoader::new(&base_dir, &config.include_dirs);
        let mut eval =
            Evaluator::new(&host, &ctx, EvalBudget::cli_default()).with_module_loader(&loader);
        let report = eval.run_expects(&pipeline)?;
        total_passed += report.passed_count();
        total_failed += report.failed_count();
        if report.is_ok() {
            println!(
                "  PASS {} ({} expect{}, {} steps)",
                file.display(),
                report.passed_count(),
                if report.passed_count() == 1 { "" } else { "s" },
                report.steps_consumed
            );
        } else {
            eprintln!(
                "  FAIL {} ({} passed, {} failed)",
                file.display(),
                report.passed_count(),
                report.failed_count()
            );
            for r in &report.results {
                if !r.passed {
                    eprintln!(
                        "    expect #{}: {}",
                        r.index + 1,
                        r.detail.as_deref().unwrap_or("assertion evaluated to False")
                    );
                }
            }
        }
    }

    println!(
        "\nroc-forge test (eval): {total_passed} passed, {total_failed} failed."
    );
    Ok(total_failed == 0)
}

/// Parses `--wasm-backend=direct|rust-wasip2`.
pub fn parse_wasm_backend(raw: &str) -> Result<WasmCompileMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "direct" | "arena" | "encoder" => Ok(WasmCompileMode::Direct),
        "rust-wasip2" | "wasip2" | "component" => Ok(WasmCompileMode::RustWasiP2),
        other => Err(format!(
            "unknown --wasm-backend `{other}` (expected `direct` or `rust-wasip2`)"
        )),
    }
}

/// Compiles a `.roc` script into a `.wasm` binary (direct bump-arena or WASI P2 Component)
/// and writes it to `out_dir/<ModuleName>.wasm`.
pub fn build_wasm_file(
    input: &Path,
    out_dir: &Path,
    config: &ProjectConfig,
    mode: WasmCompileMode,
) -> Result<PathBuf, ScriptError> {
    let source = fs::read_to_string(input).map_err(|err| ScriptError::HostError {
        module: "Cli".to_owned(),
        function: "read_script".to_owned(),
        message: format!("failed to read `{}`: {err}", input.display()),
    })?;
    let mod_name = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main")
        .to_owned();
    let pipeline = ScriptPipeline::from_source(&mod_name, &source)
        .verify(config, config.int64)?
        .authorize(CapabilityProfile::Unrestricted)?;
    let artifact = compile_wasm(&pipeline, config, mode)?;
    fs::create_dir_all(out_dir).map_err(|err| ScriptError::HostError {
        module: "Cli".to_owned(),
        function: "create_dir_all".to_owned(),
        message: format!("failed to create `{}`: {err}", out_dir.display()),
    })?;
    let out_path = out_dir.join(format!("{mod_name}.wasm"));
    fs::write(&out_path, &artifact.bytes).map_err(|err| ScriptError::HostError {
        module: "Cli".to_owned(),
        function: "write_wasm".to_owned(),
        message: format!("failed to write `{}`: {err}", out_path.display()),
    })?;
    println!(
        "Built {} ({} bytes, mode={:?}, component={}, sha256={})",
        out_path.display(),
        artifact.bytes.len(),
        artifact.mode,
        artifact.is_component,
        &artifact.sha256[..12]
    );
    Ok(out_path)
}

/// Compiles and executes a `.roc` script inside the sandboxed Wasmtime engine.
pub fn run_wasm_script(
    input: &Path,
    config: &ProjectConfig,
    mode: WasmCompileMode,
    entry_fn: Option<&str>,
    run_args: &[String],
) -> Result<i32, ScriptError> {
    let source = fs::read_to_string(input).map_err(|err| ScriptError::HostError {
        module: "Cli".to_owned(),
        function: "read_script".to_owned(),
        message: format!("failed to read `{}`: {err}", input.display()),
    })?;
    let mod_name = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main")
        .to_owned();
    let pipeline = ScriptPipeline::from_source(&mod_name, &source)
        .verify(config, config.int64)?
        .authorize(CapabilityProfile::Unrestricted)?;

    let target_fn = entry_fn.map_or_else(
        || {
            pipeline
                .hir()
                .bindings
                .iter()
                .find(|b| b.name == "main!" || b.name == "main")
                .or_else(|| pipeline.hir().bindings.first())
                .map_or_else(|| "main".to_owned(), |b| b.name.clone())
        },
        str::to_owned,
    );

    let artifact = compile_wasm(&pipeline, config, mode)?;
    let engine = WasmScriptEngine::new()?;
    let budget = EvalBudget::cli_default();

    if artifact.is_component {
        let sv_args: Vec<ScriptValue> = run_args.iter().map(|s| parse_cli_scalar(s)).collect();
        let outcome = engine.call_component_json(&artifact.bytes, &target_fn, &sv_args, budget)?;
        println!("{}", outcome.value);
        Ok(0)
    } else {
        let i64_args: Vec<i64> = run_args
            .iter()
            .map(|s| s.parse::<i64>().unwrap_or(0))
            .collect();
        let (val, _fuel) = engine.call_core_i64(
            &artifact.bytes,
            &target_fn,
            &i64_args,
            build_cli_host(run_args.to_vec()),
            ScriptContext {
                argv: run_args.to_vec(),
                ..ScriptContext::default()
            },
            budget,
        )?;
        println!("{val}");
        Ok(0)
    }
}

fn parse_cli_scalar(raw: &str) -> ScriptValue {
    if raw == "true" {
        return ScriptValue::Bool(true);
    }
    if raw == "false" {
        return ScriptValue::Bool(false);
    }
    if let Ok(n) = raw.parse::<i64>() {
        return ScriptValue::I64(n);
    }
    if let Ok(f) = raw.parse::<f64>() {
        return ScriptValue::F64(f);
    }
    ScriptValue::str(raw.to_owned())
}

/// Runs an interactive Roc 0.1.0 REPL loop on stdin/stdout.
pub fn run_repl(config: &ProjectConfig, ext_policy: &ExtensionPolicy) -> Result<(), ScriptError> {
    let mut host = build_cli_host(Vec::new());
    let ext_clients = load_enabled_extensions(ext_policy, &config.extensions, &mut host)?;
    let auto_imports = collect_auto_imports(&ext_clients);
    let mut repl = ReplSession::new(EvalBudget::cli_default(), CapabilityProfile::Unrestricted)
        .with_auto_imports(auto_imports);
    let ctx = ScriptContext::default();

    if ext_clients.is_empty() {
        println!("roc-forge repl (Roc 0.1.0 eval engine) — type :help or :quit");
    } else {
        let names: Vec<&str> = ext_clients.iter().map(|c| c.meta().name.as_str()).collect();
        println!(
            "roc-forge repl (Roc 0.1.0 eval engine, extensions: [{}]) — type :help or :quit",
            names.join(", ")
        );
    }
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut line = String::new();

    loop {
        print!("roc> ");
        stdout.flush().map_err(|e| ScriptError::HostError {
            module: "Repl".to_owned(),
            function: "flush".to_owned(),
            message: e.to_string(),
        })?;
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| ScriptError::HostError {
            module: "Repl".to_owned(),
            function: "read_line".to_owned(),
            message: e.to_string(),
        })?;
        if n == 0 {
            println!();
            break;
        }
        let trimmed = line.trim();
        match trimmed {
            "" => {}
            ":quit" | ":q" | ":exit" => break,
            ":reset" => {
                repl.reset();
                println!("(session reset)");
            }
            ":vars" => {
                let syms = repl.defined_symbols();
                if syms.is_empty() {
                    println!("(no definitions)");
                } else {
                    for (k, v) in syms {
                        println!("  {k} => {v}");
                    }
                }
            }
            ":ext" => {
                if ext_clients.is_empty() {
                    println!("(no extensions loaded — launch with `--ext <name>`)");
                } else {
                    for c in &ext_clients {
                        let m = c.meta();
                        let state = if c.is_running() { "running" } else { "standby" };
                        println!(
                            "  {} v{} [{state}] — modules=[{}] ({} functions)",
                            m.name,
                            m.version,
                            m.modules.join(", "),
                            m.functions.len()
                        );
                    }
                }
            }
            ":help" | ":h" => {
                println!("Commands: :vars, :ext, :reset, :load <file.roc>, :quit");
            }
            other if other.starts_with(":load ") => {
                let path = other.trim_start_matches(":load ").trim();
                match fs::read_to_string(path) {
                    Ok(src) => {
                        for def_line in src.lines() {
                            let d = def_line.trim();
                            if d.is_empty()
                                || d.starts_with('#')
                                || d.starts_with("module ")
                                || d.starts_with("app ")
                                || d.starts_with("import ")
                            {
                                continue;
                            }
                            if let Err(err) = repl.eval_line(d, &host, &ctx) {
                                eprintln!("error loading `{d}`: {err}");
                                break;
                            }
                        }
                        println!("loaded {path}");
                    }
                    Err(err) => eprintln!("failed to read `{path}`: {err}"),
                }
            }
            expr => match repl.eval_line(expr, &host, &ctx) {
                Ok(ScriptValue::Unit) => {}
                Ok(val) => println!("{val}"),
                Err(err) => eprintln!("error: {err}"),
            },
        }
    }
    Ok(())
}

/// Lists all discovered `roc-forge-ext-*` plugins on `$PATH` / `$HOME/.cargo/bin` / config files.
pub fn run_ext_list(config: &ProjectConfig) {
    let discovered = discover_installed_extensions(&config.extensions);
    if discovered.is_empty() {
        println!(
            "No roc-forge extensions installed (searched PATH and ~/.cargo/bin for `roc-forge-ext-*`)."
        );
        return;
    }
    let global_cfg = load_global_extensions_config();
    let env_exts = env_enabled_extensions();
    println!("Installed roc-forge extensions ({}):", discovered.len());
    for ext in discovered {
        let mut sources = Vec::new();
        if global_cfg.enabled.iter().any(|e| e == &ext.name) {
            sources.push("global");
        }
        if config.extensions.enabled.iter().any(|e| e == &ext.name) {
            sources.push("roc-forge.toml");
        }
        if env_exts.iter().any(|e| e == &ext.name) {
            sources.push("ROC_FORGE_EXT");
        }
        let enabled_mark = if sources.is_empty() {
            String::new()
        } else {
            format!(" [enabled: {}]", sources.join(", "))
        };
        match ext.manifest {
            Ok(meta) => {
                println!(
                    "  {} v{}{enabled_mark}\n    modules:   {}\n    functions: {}\n    path:      {}",
                    meta.name,
                    meta.version,
                    meta.modules.join(", "),
                    meta.functions.len(),
                    ext.path.display()
                );
                if !meta.description.is_empty() {
                    println!("    about:     {}", meta.description);
                }
            }
            Err(err) => {
                println!(
                    "  {} (manifest error: {err})\n    path:      {}",
                    ext.name,
                    ext.path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_inline_eval_lifts_user_imports_and_deduplicates_auto_imports() {
        let wrapped = wrap_inline_eval_module(
            "import MyUtil\nimport cli.Fs\nx = 21\nx * 2",
            &["Term".to_owned(), "Fs".to_owned(), "Aws".to_owned()],
        );
        assert!(wrapped.contains("import ext.Term\n"));
        assert!(wrapped.contains("import ext.Aws\n"));
        assert!(!wrapped.contains("import ext.Fs\n"));
        assert!(wrapped.contains("import MyUtil\n"));
        assert!(wrapped.contains("import cli.Fs\n"));
        assert!(wrapped.contains("__eval = |args| {\n    x = 21\n    x * 2\n}\n"));
    }

    #[test]
    fn run_eval_inline_handles_pure_blocks_args_and_fail_closed_extensions() {
        let cfg = ProjectConfig::default();
        let no_ext = ExtensionPolicy {
            cli_exts: Vec::new(),
            no_defaults: true,
        };

        // Pure expression + multi-line block
        let code = run_eval_inline("x = 21\nx * 2", &cfg, &no_ext, &[], false).expect("eval block");
        assert_eq!(code, 0);

        // Bound `args` + `--json`
        let code = run_eval_inline(
            "args.len()",
            &cfg,
            &no_ext,
            &["alpha".to_owned(), "beta".to_owned()],
            true,
        )
        .expect("eval args json");
        assert_eq!(code, 0);

        // Explicit `Err(Exit(7))` propagates exit code cleanly
        let code = run_eval_inline("Err(Exit(7))", &cfg, &no_ext, &[], false).expect("eval exit");
        assert_eq!(code, 7);

        // Un-enabled extension MUST fail closed during verification
        let err = run_eval_inline("Aws.parse_arn(\"arn:aws:s3:::b/k\")", &cfg, &no_ext, &[], false)
            .expect_err("un-enabled Aws extension must fail closed");
        assert!(
            err.to_string().contains("Aws"),
            "unexpected error: {err}"
        );
    }
}
