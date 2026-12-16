//! Out-of-process opt-in CLI extension loader (`roc-forge-ext-<name>`) speaking NDJSON over stdio.
//!
//! Zero extensions are loaded by default. Callers opt in via `--ext=<name>` or `roc-forge.toml`
//! `[extensions] enabled = [...]`. Each enabled extension spawns ONE persistent child process for
//! the lifetime of the script or REPL session and closes stdin cleanly on drop.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use roc_forge_hir::ExtensionsConfig;
use roc_forge_script::{
    EXTENSION_PROTOCOL_VERSION, ExtensionMeta, ExtensionRequest, ExtensionResponse, HostRegistry,
    ScriptContext, ScriptError, ScriptValue, WireValue,
};

const EXT_BIN_PREFIX: &str = "roc-forge-ext-";

struct LiveExtProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for LiveExtProc {
    fn drop(&mut self) {
        // Close stdin first by waiting; if it doesn't exit cleanly, kill it.
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Thread-safe handle to a single running `roc-forge-ext-<name>` child process.
#[derive(Clone)]
pub struct StdioExtensionClient {
    name: String,
    meta: ExtensionMeta,
    proc: Arc<Mutex<LiveExtProc>>,
}

impl StdioExtensionClient {
    /// Spawns the extension executable at `bin_path` and completes the `manifest` handshake.
    pub fn spawn(name: &str, bin_path: &Path) -> Result<Self, ScriptError> {
        let mut child = Command::new(bin_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| ScriptError::HostError {
                module: format!("ext:{name}"),
                function: "spawn".to_owned(),
                message: format!(
                    "failed to spawn extension `{}` at `{}`: {err}",
                    name,
                    bin_path.display()
                ),
            })?;
        let stdin = child.stdin.take().ok_or_else(|| ScriptError::HostError {
            module: format!("ext:{name}"),
            function: "spawn".to_owned(),
            message: "extension child stdin unavailable".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| ScriptError::HostError {
            module: format!("ext:{name}"),
            function: "spawn".to_owned(),
            message: "extension child stdout unavailable".to_owned(),
        })?;

        let mut live = LiveExtProc {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        };

        let manifest_resp = send_roundtrip(
            &mut live,
            name,
            &ExtensionRequest::Manifest {
                protocol_version: EXTENSION_PROTOCOL_VERSION,
            },
        )?;

        let meta = match manifest_resp {
            ExtensionResponse::Manifest { manifest, .. } => manifest,
            ExtensionResponse::Error { message, .. } => {
                return Err(ScriptError::HostError {
                    module: format!("ext:{name}"),
                    function: "manifest".to_owned(),
                    message,
                });
            }
            ExtensionResponse::Ok { .. } => {
                return Err(ScriptError::HostError {
                    module: format!("ext:{name}"),
                    function: "manifest".to_owned(),
                    message: "extension returned `ok` instead of `manifest` during handshake"
                        .to_owned(),
                });
            }
        };

        Ok(Self {
            name: name.to_owned(),
            meta,
            proc: Arc::new(Mutex::new(live)),
        })
    }

    pub fn meta(&self) -> &ExtensionMeta {
        &self.meta
    }

    /// Invokes a single host function over the persistent NDJSON stdio channel.
    pub fn call(
        &self,
        ctx: &ScriptContext,
        module: &str,
        function: &str,
        args: &[ScriptValue],
    ) -> Result<ScriptValue, ScriptError> {
        let req = ExtensionRequest::Call {
            module: module.to_owned(),
            function: function.to_owned(),
            args: args.iter().map(WireValue::from_script_value).collect(),
            ctx: ctx.clone(),
        };
        let mut guard = self.proc.lock().map_err(|_| ScriptError::HostError {
            module: module.to_owned(),
            function: function.to_owned(),
            message: format!("extension `{}` mutex poisoned", self.name),
        })?;
        let resp = send_roundtrip(&mut guard, &self.name, &req)?;
        resp.into_result(module, function)
    }

    /// Registers every function advertised by this extension's manifest onto `host`.
    pub fn register_into(&self, host: &mut HostRegistry) {
        for fn_meta in &self.meta.functions {
            let client = self.clone();
            let module = fn_meta.module.clone();
            let function = fn_meta.function.clone();
            host.register(module.clone(), function.clone(), move |ctx, args| {
                client.call(ctx, &module, &function, args)
            });
        }
    }
}

fn send_roundtrip(
    live: &mut LiveExtProc,
    ext_name: &str,
    req: &ExtensionRequest,
) -> Result<ExtensionResponse, ScriptError> {
    let mut payload = serde_json::to_string(req).map_err(|err| ScriptError::HostError {
        module: format!("ext:{ext_name}"),
        function: "encode".to_owned(),
        message: format!("failed to encode extension request: {err}"),
    })?;
    payload.push('\n');
    live.stdin
        .write_all(payload.as_bytes())
        .and_then(|()| live.stdin.flush())
        .map_err(|err| ScriptError::HostError {
            module: format!("ext:{ext_name}"),
            function: "write".to_owned(),
            message: format!("failed to send request to extension `{ext_name}`: {err}"),
        })?;

    let mut raw_resp = String::new();
    let n = live
        .stdout
        .read_line(&mut raw_resp)
        .map_err(|err| ScriptError::HostError {
            module: format!("ext:{ext_name}"),
            function: "read".to_owned(),
            message: format!("failed to read response from extension `{ext_name}`: {err}"),
        })?;
    if n == 0 {
        return Err(ScriptError::HostError {
            module: format!("ext:{ext_name}"),
            function: "read".to_owned(),
            message: format!("extension `{ext_name}` exited unexpectedly (EOF)"),
        });
    }
    serde_json::from_str(raw_resp.trim()).map_err(|err| ScriptError::HostError {
        module: format!("ext:{ext_name}"),
        function: "decode".to_owned(),
        message: format!(
            "invalid JSON response from extension `{ext_name}`: {err} (raw=`{}`)",
            raw_resp.trim()
        ),
    })
}

/// Resolves an extension executable by name:
/// 1. Explicit `[extensions.<name>] path = "..."` in `roc-forge.toml`
/// 2. `roc-forge-ext-<name>` on `$PATH`
/// 3. `$HOME/.cargo/bin/roc-forge-ext-<name>`
pub fn resolve_extension_binary(name: &str, cfg: &ExtensionsConfig) -> Result<PathBuf, ScriptError> {
    if let Some(explicit) = cfg.paths.get(name) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Ok(p);
        }
        return Err(ScriptError::CapabilityDenied {
            module: format!("ext:{name}"),
            reason: format!(
                "configured extension `{name}` binary not found at `{}`",
                p.display()
            ),
        });
    }

    let bin_name = format!("{EXT_BIN_PREFIX}{name}");
    for dir in candidate_search_dirs() {
        let cand = dir.join(&bin_name);
        if cand.is_file() {
            return Ok(cand);
        }
    }

    Err(ScriptError::CapabilityDenied {
        module: format!("ext:{name}"),
        reason: format!(
            "extension `{name}` not found (expected `{bin_name}` on PATH or `[extensions.{name}] path = ...` in roc-forge.toml)"
        ),
    })
}

/// Merges CLI `--ext` names with `roc-forge.toml` `[extensions] enabled`, deduplicating in order,
/// spawns each opt-in extension, and registers its modules/functions onto `host`.
///
/// Returns the live client handles (caller keeps them alive for the duration of script execution).
pub fn load_enabled_extensions(
    cli_exts: &[String],
    cfg: &ExtensionsConfig,
    host: &mut HostRegistry,
) -> Result<Vec<StdioExtensionClient>, ScriptError> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for name in cfg.enabled.iter().chain(cli_exts.iter()) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            ordered.push(trimmed.to_owned());
        }
    }
    let mut clients = Vec::with_capacity(ordered.len());
    for name in ordered {
        let bin = resolve_extension_binary(&name, cfg)?;
        let client = StdioExtensionClient::spawn(&name, &bin)?;
        client.register_into(host);
        clients.push(client);
    }
    Ok(clients)
}

/// Discovered extension summary returned by `roc-forge ext list`.
#[derive(Debug, Clone)]
pub struct DiscoveredExtension {
    pub name: String,
    pub path: PathBuf,
    pub manifest: Result<ExtensionMeta, String>,
}

/// Scans `$PATH` and `$HOME/.cargo/bin` for installed `roc-forge-ext-*` plugins and queries
/// each plugin's self-describing manifest.
pub fn discover_installed_extensions(cfg: &ExtensionsConfig) -> Vec<DiscoveredExtension> {
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (name, raw_path) in &cfg.paths {
        let p = PathBuf::from(raw_path);
        if p.is_file() {
            found.insert(name.clone(), p);
        }
    }
    for dir in candidate_search_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(ext_name) = fname.strip_prefix(EXT_BIN_PREFIX)
                && !ext_name.is_empty()
                && !found.contains_key(ext_name)
            {
                found.insert(ext_name.to_owned(), path);
            }
        }
    }

    found
        .into_iter()
        .map(|(name, path)| {
            let manifest = StdioExtensionClient::spawn(&name, &path)
                .map(|client| client.meta().clone())
                .map_err(|e| e.to_string());
            DiscoveredExtension {
                name,
                path,
                manifest,
            }
        })
        .collect()
}

fn candidate_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(path_env) = env::var("PATH") {
        dirs.extend(env::split_paths(&path_env));
    }
    if let Ok(home) = env::var("HOME") {
        let cargo_bin = PathBuf::from(home).join(".cargo").join("bin");
        if !dirs.contains(&cargo_bin) {
            dirs.push(cargo_bin);
        }
    }
    dirs
}

/// Prints detailed metadata and every exported `Module.fn!` of an installed extension.
pub fn run_ext_info(name: &str, cfg: &ExtensionsConfig) -> Result<(), ScriptError> {
    let bin = resolve_extension_binary(name, cfg)?;
    let client = StdioExtensionClient::spawn(name, &bin)?;
    let meta = client.meta();
    println!("Extension:   {} v{}", meta.name, meta.version);
    println!("Binary:      {}", bin.display());
    println!("Modules:     {}", meta.modules.join(", "));
    if !meta.description.is_empty() {
        println!("Description: {}", meta.description);
    }
    println!("Functions ({}):", meta.functions.len());
    for f in &meta.functions {
        if f.doc.is_empty() {
            println!("  {}.{}!", f.module, f.function);
        } else {
            println!("  {}.{}! — {}", f.module, f.function, f.doc);
        }
    }
    Ok(())
}

/// Scaffolds a standalone `roc-forge-ext-<name>` Rust crate ready for `roc-forge ext build` / `install`.
pub fn run_ext_init(name: &str, target_dir: &Path, force: bool) -> Result<(), ScriptError> {
    let clean = name.trim().to_ascii_lowercase();
    let valid = !clean.is_empty()
        && clean
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase())
        && clean
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !valid {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "init".to_owned(),
            message: format!(
                "invalid extension name `{name}` (use lowercase ASCII `[a-z0-9_-]` starting with a-z)"
            ),
        });
    }

    let pkg_name = format!("{EXT_BIN_PREFIX}{clean}");
    let mod_pascal = roc_forge_hir::to_pascal_case(&clean);
    let struct_name = format!("{mod_pascal}Extension");

    // Prefer local git checkout of roc-forge if present (matches local workspace setups),
    // falling back to the versioned crate dependency.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script_dep = manifest_dir
        .parent()
        .and_then(Path::parent)
        .filter(|root| root.join("crates/roc-forge-script/Cargo.toml").is_file())
        .map_or_else(
            || {
                format!(
                    "{{ version = \"{}\", features = [\"stdio-server\"] }}",
                    env!("CARGO_PKG_VERSION")
                )
            },
            |root| {
                format!(
                    "{{ path = \"{}\", features = [\"stdio-server\"] }}",
                    root.join("crates/roc-forge-script").display()
                )
            },
        );

    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "{pkg_name}"
version = "0.1.0"
edition = "2024"
description = "Opt-in roc-forge scripting extension `{clean}` ({mod_pascal}.*)"

[[bin]]
name = "{pkg_name}"
path = "src/main.rs"

[dependencies]
roc-forge-script = {script_dep}
"#
    );

    let main_rs = format!(
        r#"//! Opt-in `roc-forge` extension `{clean}` exposing `{mod_pascal}.*` to Roc 0.1.0 scripts.
//!
//! Build & verify:  `roc-forge ext build .`
//! Install locally: `roc-forge ext install .`
//! Run with Roc:    `roc-forge run --ext={clean} example.roc`
#![forbid(unsafe_code)]

use std::process::ExitCode;

use roc_forge_script::{{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
    serve_extension_stdio,
}};

pub struct {struct_name};

impl ScriptExtension for {struct_name} {{
    fn meta(&self) -> ExtensionMeta {{
        ExtensionMeta {{
            name: "{clean}".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Custom {mod_pascal} scripting extension for roc-forge".to_owned(),
            modules: vec!["{mod_pascal}".to_owned()],
            functions: vec![
                ExtensionFnMeta {{
                    module: "{mod_pascal}".to_owned(),
                    function: "ping".to_owned(),
                    doc: "Returns Ok(\"pong\") to verify extension connectivity".to_owned(),
                }},
                ExtensionFnMeta {{
                    module: "{mod_pascal}".to_owned(),
                    function: "upper".to_owned(),
                    doc: "Returns Ok(UPPERCASED) for the provided string argument".to_owned(),
                }},
            ],
        }}
    }}

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {{
        reg.register("{mod_pascal}", "ping", |_ctx, _args| {{
            Ok(ScriptValue::ok(ScriptValue::str("pong")))
        }});
        reg.register("{mod_pascal}", "upper", |_ctx, args| {{
            let text = args
                .first()
                .map_or_else(String::new, ScriptValue::to_interp_string);
            Ok(ScriptValue::ok(ScriptValue::str(text.to_ascii_uppercase())))
        }});
        Ok(())
    }}
}}

fn main() -> ExitCode {{
    match serve_extension_stdio(&{struct_name}) {{
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {{
            eprintln!("{pkg_name} error: {{err}}");
            ExitCode::FAILURE
        }}
    }}
}}

#[cfg(test)]
mod tests {{
    use roc_forge_script::ScriptContext;

    use super::*;

    #[test]
    fn extension_registers_and_handles_calls() {{
        let mut reg = HostRegistry::empty();
        let meta = reg.install_extension(&{struct_name}).expect("install");
        assert_eq!(meta.name, "{clean}");
        let res = reg
            .invoke(
                &ScriptContext::default(),
                "{mod_pascal}",
                "upper!",
                &[ScriptValue::str("hello")],
            )
            .expect("call upper!");
        assert_eq!(res, ScriptValue::ok(ScriptValue::str("HELLO")));
    }}
}}
"#
    );

    let roc_forge_toml = format!(
        "[extensions]\nenabled = [\"{clean}\"]\n"
    );

    let example_roc = format!(
        r#"#!/usr/bin/env -S roc-forge run --ext={clean}
app [main!] {{ ext: platform "{pkg_name}" }}

import ext.{mod_pascal}

main! = |_args| {{
    pong = {mod_pascal}.ping!("")?
    shout = {mod_pascal}.upper!("hello from {clean}")?
    echo!("ping=${{pong}} | upper=${{shout}}")
    Ok({{}})
}}
"#
    );

    let src_dir = target_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|err| ScriptError::HostError {
        module: "ext".to_owned(),
        function: "init".to_owned(),
        message: format!("failed to create `{}`: {err}", src_dir.display()),
    })?;

    let files = [
        (target_dir.join("Cargo.toml"), cargo_toml),
        (src_dir.join("main.rs"), main_rs),
        (target_dir.join("roc-forge.toml"), roc_forge_toml),
        (target_dir.join("example.roc"), example_roc),
    ];
    for (path, content) in files {
        if path.exists() && !force {
            return Err(ScriptError::HostError {
                module: "ext".to_owned(),
                function: "init".to_owned(),
                message: format!(
                    "`{}` already exists (pass `--force` to overwrite)",
                    path.display()
                ),
            });
        }
        fs::write(&path, content).map_err(|err| ScriptError::HostError {
            module: "ext".to_owned(),
            function: "init".to_owned(),
            message: format!("failed to write `{}`: {err}", path.display()),
        })?;
        println!("Created {}", path.display());
    }
    println!(
        "\nScaffolded extension `{clean}` in {}.\nNext:\n  roc-forge ext install {}\n  roc-forge run --ext={clean} {}",
        target_dir.display(),
        target_dir.display(),
        target_dir.join("example.roc").display()
    );
    Ok(())
}

/// Builds an extension crate in release mode and verifies its live NDJSON `manifest` handshake.
pub fn run_ext_build(
    dir: &Path,
    features: Option<&str>,
    bin_override: Option<&str>,
) -> Result<PathBuf, ScriptError> {
    let manifest_path = dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "build".to_owned(),
            message: format!("missing `{}`", manifest_path.display()),
        });
    }
    let bin_name = resolve_ext_bin_name(&manifest_path, bin_override)?;

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--release")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .arg("--bin")
        .arg(&bin_name);
    if let Some(feats) = features
        && !feats.trim().is_empty()
    {
        cmd.arg("--features").arg(feats.trim());
    }
    let status = cmd.status().map_err(|err| ScriptError::HostError {
        module: "ext".to_owned(),
        function: "build".to_owned(),
        message: format!("failed to invoke cargo build: {err}"),
    })?;
    if !status.success() {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "build".to_owned(),
            message: format!(
                "cargo build failed with status {}",
                status.code().unwrap_or(1)
            ),
        });
    }

    let built_bin = locate_built_release_bin(dir, &bin_name)?;
    let ext_name = bin_name.strip_prefix(EXT_BIN_PREFIX).unwrap_or(&bin_name);
    let client = StdioExtensionClient::spawn(ext_name, &built_bin)?;
    let meta = client.meta();
    println!(
        "Built & verified `{}` v{} ({} functions in [{}]) at {}",
        meta.name,
        meta.version,
        meta.functions.len(),
        meta.modules.join(", "),
        built_bin.display()
    );
    Ok(built_bin)
}

/// Builds and installs an extension binary into `~/.cargo/bin`, then verifies its live handshake.
pub fn run_ext_install(
    dir: &Path,
    features: Option<&str>,
    bin_override: Option<&str>,
) -> Result<(), ScriptError> {
    let manifest_path = dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "install".to_owned(),
            message: format!("missing `{}`", manifest_path.display()),
        });
    }
    let bin_name = resolve_ext_bin_name(&manifest_path, bin_override)?;

    let mut cmd = Command::new("cargo");
    cmd.arg("install")
        .arg("--path")
        .arg(dir)
        .arg("--bin")
        .arg(&bin_name)
        .arg("--force");
    if let Some(feats) = features
        && !feats.trim().is_empty()
    {
        cmd.arg("--features").arg(feats.trim());
    }
    let status = cmd.status().map_err(|err| ScriptError::HostError {
        module: "ext".to_owned(),
        function: "install".to_owned(),
        message: format!("failed to invoke cargo install: {err}"),
    })?;
    if !status.success() {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "install".to_owned(),
            message: format!(
                "cargo install failed with status {}",
                status.code().unwrap_or(1)
            ),
        });
    }

    let ext_name = bin_name.strip_prefix(EXT_BIN_PREFIX).unwrap_or(&bin_name);
    let installed_bin = resolve_extension_binary(ext_name, &ExtensionsConfig::default())?;
    let client = StdioExtensionClient::spawn(ext_name, &installed_bin)?;
    let meta = client.meta();
    println!(
        "Installed & verified `{}` v{} ({} functions in [{}]) at {}\nUse via: roc-forge run --ext={} <script.roc>",
        meta.name,
        meta.version,
        meta.functions.len(),
        meta.modules.join(", "),
        installed_bin.display(),
        meta.name
    );
    Ok(())
}

fn resolve_ext_bin_name(manifest_path: &Path, explicit: Option<&str>) -> Result<String, ScriptError> {
    if let Some(name) = explicit {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return Ok(if trimmed.starts_with(EXT_BIN_PREFIX) {
                trimmed.to_owned()
            } else {
                format!("{EXT_BIN_PREFIX}{trimmed}")
            });
        }
    }
    let raw = fs::read_to_string(manifest_path).map_err(|err| ScriptError::HostError {
        module: "ext".to_owned(),
        function: "manifest".to_owned(),
        message: format!("failed to read `{}`: {err}", manifest_path.display()),
    })?;
    let mut found_bins: Vec<String> = Vec::new();
    let mut in_bin = false;
    for line in raw.lines() {
        let t = line.trim();
        if t == "[[bin]]" {
            in_bin = true;
            continue;
        }
        if t.starts_with('[') {
            in_bin = false;
            continue;
        }
        if in_bin
            && let Some((k, v)) = t.split_once('=')
            && k.trim() == "name"
        {
            let name = v.trim().trim_matches('"').to_owned();
            if name.starts_with(EXT_BIN_PREFIX) {
                found_bins.push(name);
            }
        }
    }
    if found_bins.len() == 1 {
        return Ok(found_bins.remove(0));
    }
    if found_bins.len() > 1 {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "manifest".to_owned(),
            message: format!(
                "multiple extension binaries found in `{}` ({}); specify `--ext-bin <name>`",
                manifest_path.display(),
                found_bins.join(", ")
            ),
        });
    }
    // Fallback to `[package] name` if it starts with `roc-forge-ext-`.
    let mut in_pkg = false;
    for line in raw.lines() {
        let t = line.trim();
        if t == "[package]" {
            in_pkg = true;
            continue;
        }
        if t.starts_with('[') {
            in_pkg = false;
            continue;
        }
        if in_pkg
            && let Some((k, v)) = t.split_once('=')
            && k.trim() == "name"
        {
            let name = v.trim().trim_matches('"').to_owned();
            if name.starts_with(EXT_BIN_PREFIX) {
                return Ok(name);
            }
        }
    }
    Err(ScriptError::HostError {
        module: "ext".to_owned(),
        function: "manifest".to_owned(),
        message: format!(
            "no `{EXT_BIN_PREFIX}*` binary found in `{}`; pass `--ext-bin <name>`",
            manifest_path.display()
        ),
    })
}

fn locate_built_release_bin(dir: &Path, bin_name: &str) -> Result<PathBuf, ScriptError> {
    let mut cur = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    for _ in 0..4 {
        let cand = cur.join("target").join("release").join(bin_name);
        if cand.is_file() {
            return Ok(cand);
        }
        if !cur.pop() {
            break;
        }
    }
    Err(ScriptError::HostError {
        module: "ext".to_owned(),
        function: "build".to_owned(),
        message: format!(
            "built binary `{bin_name}` not found under `{}/target/release/`",
            dir.display()
        ),
    })
}
