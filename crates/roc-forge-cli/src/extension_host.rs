//! Out-of-process opt-in CLI extension loader (`roc-forge-ext-<name>`) speaking NDJSON over stdio.
//!
//! Zero extensions are loaded by default. Callers opt in via:
//! 1. User-global config (`~/.config/roc-forge/config.toml` via `roc-forge ext enable <name>`)
//! 2. Per-project `roc-forge.toml` (`[extensions] enabled = [...]`)
//! 3. Environment variable (`ROC_FORGE_EXT=k8s,aws`)
//! 4. CLI flags (`--ext=k8s,aws`), with `--no-ext` ignoring layers 1–3 for strict isolation.
//!
//! Enabled extensions use a `(path, size, mtime)`-keyed manifest cache and spawn lazily on the
//! very first call to one of their host functions, so unused enabled extensions incur zero
//! process-spawn overhead.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use roc_forge_hir::{ExtensionsConfig, ProjectConfig};
use roc_forge_script::{
    EXTENSION_PROTOCOL_VERSION, ExtensionMeta, ExtensionRequest, ExtensionResponse, HostRegistry,
    ScriptContext, ScriptError, ScriptValue, WireValue,
};

const EXT_BIN_PREFIX: &str = "roc-forge-ext-";

/// Explicit CLI extension opt-in policy for a single invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionPolicy {
    /// Extensions explicitly requested on the CLI via `--ext=...`.
    pub cli_exts: Vec<String>,
    /// When true (`--no-ext`), ignores global config, project `roc-forge.toml`, and
    /// `ROC_FORGE_EXT`, loading ONLY `cli_exts`.
    pub no_defaults: bool,
}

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
    #[allow(dead_code)]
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

/// Lazy handle to an opt-in `roc-forge-ext-<name>` extension.
///
/// Manifest metadata (`modules` and `functions`) is resolved from a `(path, size, mtime)` cache
/// without spawning the child process. The persistent child process is spawned lazily on the
/// very first host function call and closed cleanly on drop.
#[derive(Clone)]
pub struct LazyExtensionClient {
    name: String,
    bin_path: PathBuf,
    meta: ExtensionMeta,
    live: Arc<Mutex<Option<StdioExtensionClient>>>,
}

impl LazyExtensionClient {
    /// Creates a lazy extension handle backed by cached metadata (zero child processes spawned).
    pub fn standby(name: String, bin_path: PathBuf, meta: ExtensionMeta) -> Self {
        Self {
            name,
            bin_path,
            meta,
            live: Arc::new(Mutex::new(None)),
        }
    }

    /// Creates a lazy extension handle wrapping an already-spawned client (used on cache miss).
    pub fn from_live(bin_path: PathBuf, client: StdioExtensionClient) -> Self {
        let name = client.name.clone();
        let meta = client.meta.clone();
        Self {
            name,
            bin_path,
            meta,
            live: Arc::new(Mutex::new(Some(client))),
        }
    }

    pub fn meta(&self) -> &ExtensionMeta {
        &self.meta
    }

    /// Returns `true` if the underlying child process has been spawned.
    pub fn is_running(&self) -> bool {
        self.live.lock().ok().is_some_and(|g| g.is_some())
    }

    /// Lazily spawns the extension process on first call and dispatches the host function.
    pub fn call(
        &self,
        ctx: &ScriptContext,
        module: &str,
        function: &str,
        args: &[ScriptValue],
    ) -> Result<ScriptValue, ScriptError> {
        let client = {
            let mut guard = self.live.lock().map_err(|_| ScriptError::HostError {
                module: module.to_owned(),
                function: function.to_owned(),
                message: format!("extension `{}` mutex poisoned", self.name),
            })?;
            if let Some(existing) = guard.as_ref() {
                existing.clone()
            } else {
                let spawned = StdioExtensionClient::spawn(&self.name, &self.bin_path)?;
                *guard = Some(spawned.clone());
                spawned
            }
        };
        client.call(ctx, module, function, args)
    }

    /// Registers every function advertised by this extension's manifest onto `host` with lazy spawn.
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

/// Resolves the user-global configuration path:
/// 1. `$ROC_FORGE_CONFIG`
/// 2. `$XDG_CONFIG_HOME/roc-forge/config.toml`
/// 3. `$HOME/.config/roc-forge/config.toml`
pub fn global_config_path() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("ROC_FORGE_CONFIG")
        && !explicit.is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("roc-forge").join("config.toml"));
    }
    env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("roc-forge")
                .join("config.toml")
        })
}

/// Loads the `[extensions]` table from the user-global config file if present.
pub fn load_global_extensions_config() -> ExtensionsConfig {
    let Some(path) = global_config_path() else {
        return ExtensionsConfig::default();
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return ExtensionsConfig::default();
    };
    ProjectConfig::parse_toml(&raw)
        .map(|cfg| cfg.extensions)
        .unwrap_or_default()
}

/// Parses comma-separated extension names from `$ROC_FORGE_EXT`.
pub fn env_enabled_extensions() -> Vec<String> {
    env::var("ROC_FORGE_EXT").map_or_else(
        |_| Vec::new(),
        |raw| parse_extension_csv(&raw),
    )
}

fn parse_extension_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Computes the deduplicated, ordered list of enabled extension names across all opt-in layers.
///
/// When `policy.no_defaults` is true (`--no-ext`), global config, project `roc-forge.toml`, and
/// `$ROC_FORGE_EXT` are ignored and only `policy.cli_exts` are returned.
pub fn effective_extension_names(
    policy: &ExtensionPolicy,
    project_cfg: &ExtensionsConfig,
    global_cfg: &ExtensionsConfig,
    env_exts: &[String],
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    let mut push_name = |name: &str| {
        let trimmed = name.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            ordered.push(trimmed.to_owned());
        }
    };
    if !policy.no_defaults {
        for name in &global_cfg.enabled {
            push_name(name);
        }
        for name in &project_cfg.enabled {
            push_name(name);
        }
        for name in env_exts {
            push_name(name);
        }
    }
    for name in &policy.cli_exts {
        push_name(name);
    }
    ordered
}

/// Merges project and global `[extensions.<name>] path = "..."` overrides (project wins).
pub fn merged_extensions_config(
    project_cfg: &ExtensionsConfig,
    global_cfg: &ExtensionsConfig,
) -> ExtensionsConfig {
    let mut paths = global_cfg.paths.clone();
    for (k, v) in &project_cfg.paths {
        paths.insert(k.clone(), v.clone());
    }
    ExtensionsConfig {
        enabled: project_cfg.enabled.clone(),
        paths,
    }
}

fn manifest_cache_path() -> PathBuf {
    if let Some(explicit) = env::var_os("ROC_FORGE_CACHE_DIR")
        && !explicit.is_empty()
    {
        return PathBuf::from(explicit).join("ext-manifests.json");
    }
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg)
            .join("roc-forge")
            .join("ext-manifests.json");
    }
    if let Some(home) = env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".cache")
            .join("roc-forge")
            .join("ext-manifests.json");
    }
    env::temp_dir().join("roc-forge-ext-manifests.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BinFingerprint {
    canon_path: String,
    len: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
}

fn binary_fingerprint(bin_path: &Path) -> Option<BinFingerprint> {
    let meta = fs::metadata(bin_path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let canon = fs::canonicalize(bin_path).unwrap_or_else(|_| bin_path.to_path_buf());
    Some(BinFingerprint {
        canon_path: canon.to_string_lossy().into_owned(),
        len: meta.len(),
        mtime_secs: modified.as_secs(),
        mtime_nanos: modified.subsec_nanos(),
    })
}

fn read_manifest_cache(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_manifest_cache(path: &Path, cache: &serde_json::Map<String, serde_json::Value>) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(&serde_json::Value::Object(cache.clone())) {
        let _ = fs::write(path, raw);
    }
}

fn lookup_cached_manifest(
    cache: &serde_json::Map<String, serde_json::Value>,
    fp: &BinFingerprint,
) -> Option<ExtensionMeta> {
    let entry = cache.get(&fp.canon_path)?.as_object()?;
    let len = entry.get("len")?.as_u64()?;
    let secs = entry.get("mtime_secs")?.as_u64()?;
    let nanos = u32::try_from(entry.get("mtime_nanos")?.as_u64()?).ok()?;
    if len != fp.len || secs != fp.mtime_secs || nanos != fp.mtime_nanos {
        return None;
    }
    serde_json::from_value::<ExtensionMeta>(entry.get("meta")?.clone()).ok()
}

fn store_cached_manifest(
    cache: &mut serde_json::Map<String, serde_json::Value>,
    fp: &BinFingerprint,
    meta: &ExtensionMeta,
) {
    if let Ok(meta_val) = serde_json::to_value(meta) {
        cache.insert(
            fp.canon_path.clone(),
            serde_json::json!({
                "len": fp.len,
                "mtime_secs": fp.mtime_secs,
                "mtime_nanos": fp.mtime_nanos,
                "meta": meta_val,
            }),
        );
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

/// Merges enabled extensions across user-global config, project `roc-forge.toml`,
/// `$ROC_FORGE_EXT`, and CLI `--ext` flags (respecting `--no-ext`), loads cached manifests with
/// zero startup spawns, and registers lazy function dispatchers onto `host`.
///
/// Returns the lazy client handles (caller keeps them alive for the duration of execution so
/// any spawned child process terminates cleanly on drop).
pub fn load_enabled_extensions(
    policy: &ExtensionPolicy,
    project_cfg: &ExtensionsConfig,
    host: &mut HostRegistry,
) -> Result<Vec<LazyExtensionClient>, ScriptError> {
    let global_cfg = load_global_extensions_config();
    let env_exts = env_enabled_extensions();
    let ordered = effective_extension_names(policy, project_cfg, &global_cfg, &env_exts);
    if ordered.is_empty() {
        return Ok(Vec::new());
    }

    let merged_cfg = merged_extensions_config(project_cfg, &global_cfg);
    let cache_path = manifest_cache_path();
    let mut cache = read_manifest_cache(&cache_path);
    let mut cache_dirty = false;

    let mut clients = Vec::with_capacity(ordered.len());
    for name in ordered {
        let bin = resolve_extension_binary(&name, &merged_cfg)?;
        let fp = binary_fingerprint(&bin);
        let client = if let Some(ref fp_val) = fp
            && let Some(meta) = lookup_cached_manifest(&cache, fp_val)
        {
            LazyExtensionClient::standby(name, bin, meta)
        } else {
            let live = StdioExtensionClient::spawn(&name, &bin)?;
            if let Some(ref fp_val) = fp {
                store_cached_manifest(&mut cache, fp_val, live.meta());
                cache_dirty = true;
            }
            LazyExtensionClient::from_live(bin, live)
        };
        client.register_into(host);
        clients.push(client);
    }

    if cache_dirty {
        write_manifest_cache(&cache_path, &cache);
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

/// Scans `$PATH` and `$HOME/.cargo/bin` for installed `roc-forge-ext-*` plugins and resolves
/// each plugin's manifest (using the `(path, size, mtime)` cache when fresh).
pub fn discover_installed_extensions(cfg: &ExtensionsConfig) -> Vec<DiscoveredExtension> {
    let global_cfg = load_global_extensions_config();
    let merged_cfg = merged_extensions_config(cfg, &global_cfg);
    let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (name, raw_path) in &merged_cfg.paths {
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

    let cache_path = manifest_cache_path();
    let mut cache = read_manifest_cache(&cache_path);
    let mut cache_dirty = false;

    let discovered = found
        .into_iter()
        .map(|(name, path)| {
            let fp = binary_fingerprint(&path);
            let manifest = if let Some(ref fp_val) = fp
                && let Some(meta) = lookup_cached_manifest(&cache, fp_val)
            {
                Ok(meta)
            } else {
                match StdioExtensionClient::spawn(&name, &path) {
                    Ok(client) => {
                        let meta = client.meta().clone();
                        if let Some(ref fp_val) = fp {
                            store_cached_manifest(&mut cache, fp_val, &meta);
                            cache_dirty = true;
                        }
                        Ok(meta)
                    }
                    Err(e) => Err(e.to_string()),
                }
            };
            DiscoveredExtension {
                name,
                path,
                manifest,
            }
        })
        .collect();

    if cache_dirty {
        write_manifest_cache(&cache_path, &cache);
    }
    discovered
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
    let global_cfg = load_global_extensions_config();
    let merged_cfg = merged_extensions_config(cfg, &global_cfg);
    let bin = resolve_extension_binary(name, &merged_cfg)?;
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

/// Enables one or more installed extensions in the user-global config (`~/.config/roc-forge/config.toml`)
/// or in the local project `roc-forge.toml` when `local` is `true`.
pub fn run_ext_enable(
    names: &[String],
    local: bool,
    project_cfg_path: Option<&Path>,
    project_cfg: &ExtensionsConfig,
) -> Result<(), ScriptError> {
    let global_cfg = load_global_extensions_config();
    let merged_cfg = merged_extensions_config(project_cfg, &global_cfg);

    let mut requested = Vec::new();
    for raw in names {
        requested.extend(parse_extension_csv(raw));
    }
    if requested.is_empty() {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "enable".to_owned(),
            message: "specify at least one extension name to enable".to_owned(),
        });
    }

    // Validate every requested extension is actually installed before persisting.
    for name in &requested {
        let _ = resolve_extension_binary(name, &merged_cfg)?;
    }

    let target_path = resolve_toggle_target_path(local, project_cfg_path)?;
    let existing_raw = fs::read_to_string(&target_path).unwrap_or_default();
    let mut enabled = ProjectConfig::parse_toml(&existing_raw)
        .map(|c| c.extensions.enabled)
        .unwrap_or_default();

    for name in &requested {
        if !enabled.iter().any(|e| e == name) {
            enabled.push(name.clone());
        }
    }

    let updated = update_extensions_enabled_toml(&existing_raw, &enabled);
    write_toml_file(&target_path, &updated)?;
    let scope = if local { "project" } else { "global" };
    println!(
        "Enabled [{}] in {scope} config ({})",
        requested.join(", "),
        target_path.display()
    );
    Ok(())
}

/// Disables one or more extensions in the user-global config (`~/.config/roc-forge/config.toml`)
/// or in the local project `roc-forge.toml` when `local` is `true`.
pub fn run_ext_disable(
    names: &[String],
    local: bool,
    project_cfg_path: Option<&Path>,
) -> Result<(), ScriptError> {
    let mut requested = Vec::new();
    for raw in names {
        requested.extend(parse_extension_csv(raw));
    }
    if requested.is_empty() {
        return Err(ScriptError::HostError {
            module: "ext".to_owned(),
            function: "disable".to_owned(),
            message: "specify at least one extension name to disable".to_owned(),
        });
    }

    let target_path = resolve_toggle_target_path(local, project_cfg_path)?;
    if !target_path.is_file() {
        println!(
            "Nothing to disable ({} does not exist).",
            target_path.display()
        );
        return Ok(());
    }

    let existing_raw = fs::read_to_string(&target_path).map_err(|err| ScriptError::HostError {
        module: "ext".to_owned(),
        function: "disable".to_owned(),
        message: format!("failed to read `{}`: {err}", target_path.display()),
    })?;
    let mut enabled = ProjectConfig::parse_toml(&existing_raw)
        .map(|c| c.extensions.enabled)
        .unwrap_or_default();
    enabled.retain(|e| !requested.iter().any(|rm| rm == e));

    let updated = update_extensions_enabled_toml(&existing_raw, &enabled);
    write_toml_file(&target_path, &updated)?;
    let scope = if local { "project" } else { "global" };
    println!(
        "Disabled [{}] in {scope} config ({})",
        requested.join(", "),
        target_path.display()
    );
    Ok(())
}

fn resolve_toggle_target_path(
    local: bool,
    project_cfg_path: Option<&Path>,
) -> Result<PathBuf, ScriptError> {
    if local {
        Ok(project_cfg_path.map_or_else(|| PathBuf::from("roc-forge.toml"), Path::to_path_buf))
    } else {
        global_config_path().ok_or_else(|| ScriptError::HostError {
            module: "ext".to_owned(),
            function: "config".to_owned(),
            message: "cannot determine global config path (set $HOME, $XDG_CONFIG_HOME, or $ROC_FORGE_CONFIG)".to_owned(),
        })
    }
}

fn write_toml_file(path: &Path, content: &str) -> Result<(), ScriptError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| ScriptError::HostError {
            module: "ext".to_owned(),
            function: "write_config".to_owned(),
            message: format!("failed to create `{}`: {err}", parent.display()),
        })?;
    }
    fs::write(path, content).map_err(|err| ScriptError::HostError {
        module: "ext".to_owned(),
        function: "write_config".to_owned(),
        message: format!("failed to write `{}`: {err}", path.display()),
    })
}

/// Surgically updates `[extensions] enabled = [...]` in a TOML document while preserving all
/// unrelated sections, comments, and keys.
pub fn update_extensions_enabled_toml(existing: &str, enabled: &[String]) -> String {
    let formatted_items: Vec<String> = enabled
        .iter()
        .map(|s| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    let enabled_line = format!("enabled = [{}]", formatted_items.join(", "));

    if existing.trim().is_empty() {
        return format!("[extensions]\n{enabled_line}\n");
    }

    let lines: Vec<&str> = existing.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 3);
    let mut in_extensions = false;
    let mut saw_extensions = false;
    let mut replaced_enabled = false;
    let mut idx = 0usize;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();

        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_extensions && !replaced_enabled {
                out.push(enabled_line.clone());
                replaced_enabled = true;
            }
            in_extensions = trimmed == "[extensions]";
            if in_extensions {
                saw_extensions = true;
            }
            out.push(line.to_owned());
            idx += 1;
            continue;
        }

        if in_extensions
            && let Some((lhs, rhs)) = trimmed.split_once('=')
            && lhs.trim() == "enabled"
        {
            out.push(enabled_line.clone());
            replaced_enabled = true;
            // Skip continuation lines if the existing `enabled = [...]` spanned multiple lines.
            let mut brackets = count_bracket_delta(rhs);
            idx += 1;
            while brackets > 0 && idx < lines.len() {
                brackets += count_bracket_delta(lines[idx]);
                idx += 1;
            }
            continue;
        }

        out.push(line.to_owned());
        idx += 1;
    }

    if in_extensions && !replaced_enabled {
        out.push(enabled_line.clone());
        replaced_enabled = true;
    }

    if !saw_extensions {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push("[extensions]".to_owned());
        out.push(enabled_line);
    } else if !replaced_enabled {
        out.push(enabled_line);
    }

    let mut rendered = out.join("\n");
    rendered.push('\n');
    rendered
}

fn count_bracket_delta(s: &str) -> isize {
    let mut delta = 0isize;
    let mut in_str = false;
    let mut prev_bs = false;
    for ch in s.chars() {
        if in_str {
            if ch == '"' && !prev_bs {
                in_str = false;
            }
            prev_bs = ch == '\\' && !prev_bs;
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                prev_bs = false;
            }
            '#' => break,
            '[' => delta += 1,
            ']' => delta -= 1,
            _ => {}
        }
    }
    delta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_extension_names_layers_global_project_env_cli_and_respects_no_defaults() {
        let global = ExtensionsConfig {
            enabled: vec!["k8s".to_owned(), "aws".to_owned()],
            paths: BTreeMap::new(),
        };
        let project = ExtensionsConfig {
            enabled: vec!["aws".to_owned(), "sql".to_owned()],
            paths: BTreeMap::new(),
        };
        let env_exts = vec!["git".to_owned(), "k8s".to_owned()];

        let policy = ExtensionPolicy {
            cli_exts: vec!["vault".to_owned()],
            no_defaults: false,
        };
        assert_eq!(
            effective_extension_names(&policy, &project, &global, &env_exts),
            vec!["k8s", "aws", "sql", "git", "vault"]
        );

        let isolated = ExtensionPolicy {
            cli_exts: vec!["k8s".to_owned()],
            no_defaults: true,
        };
        assert_eq!(
            effective_extension_names(&isolated, &project, &global, &env_exts),
            vec!["k8s"]
        );

        let pure = ExtensionPolicy {
            cli_exts: Vec::new(),
            no_defaults: true,
        };
        assert!(effective_extension_names(&pure, &project, &global, &env_exts).is_empty());
    }

    #[test]
    fn update_extensions_enabled_toml_preserves_other_sections_and_handles_multiline() {
        let empty = update_extensions_enabled_toml("", &["k8s".to_owned(), "aws".to_owned()]);
        assert_eq!(empty, "[extensions]\nenabled = [\"k8s\", \"aws\"]\n");
        let parsed = ProjectConfig::parse_toml(&empty).expect("parse empty update");
        assert_eq!(parsed.extensions.enabled, vec!["k8s", "aws"]);

        let existing = "\
[emit]
format = \"rs\"

[extensions]
enabled = [
  \"k8s\",
]

[extensions.custom]
path = \"/opt/roc-forge-ext-custom\"
";
        let updated = update_extensions_enabled_toml(
            existing,
            &["k8s".to_owned(), "aws".to_owned()],
        );
        let parsed = ProjectConfig::parse_toml(&updated).expect("parse updated project toml");
        assert_eq!(parsed.extensions.enabled, vec!["k8s", "aws"]);
        assert_eq!(
            parsed.extensions.paths.get("custom").map(String::as_str),
            Some("/opt/roc-forge-ext-custom")
        );
        assert!(updated.contains("format = \"rs\""));
    }

    #[test]
    fn lazy_extension_client_stays_standby_until_called() {
        let meta = ExtensionMeta {
            name: "demo".to_owned(),
            version: "0.1.0".to_owned(),
            description: "test".to_owned(),
            modules: vec!["Demo".to_owned()],
            functions: Vec::new(),
        };
        let client = LazyExtensionClient::standby(
            "demo".to_owned(),
            PathBuf::from("/nonexistent/roc-forge-ext-demo"),
            meta,
        );
        assert!(!client.is_running());
        assert_eq!(client.meta().modules, vec!["Demo"]);
    }
}
