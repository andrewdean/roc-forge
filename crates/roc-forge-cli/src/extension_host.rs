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
