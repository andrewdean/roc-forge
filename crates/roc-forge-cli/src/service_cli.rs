//! Pure-Roc microservice CLI subcommands for `roc-forge`:
//! - `roc-forge serve <Service.roc|Service.wasm> [--port 3050] [--flight-port 50051] [--engine eval|wasm] [--watch] [--outbound <file.json>]`
//! - `roc-forge proto <Service.roc> [--package pkg.v1] [--service Name] [--methods A,B] [--out path.proto]`
//! - `roc-forge build-service <Service.roc> --target <wasm|rs> [--out <path>] [--release]`

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use roc_forge_codegen::emit_proto::emit_proto3_from_hir;
use roc_forge_codegen::emit_service_rust::emit_native_service_crate;
use roc_forge_hir::{ProjectConfig, lower_module};
use roc_forge_serve::{
    DevOpenAuthHook, EvalServiceConfig, EvalServiceEngine, OutboundRegistry,
    OutboundServiceConfig, RocServiceHost, ServiceEngine, WasmServiceConfig, WasmServiceEngine,
};
use roc_forge_syntax::parse_module;
use roc_forge_wasm::{ServiceSourceBundle, compile_service_wasm_component};

#[derive(Debug, Clone)]
pub struct ServeArgs {
    pub input: PathBuf,
    pub port: u16,
    pub flight_port: Option<u16>,
    pub engine: String,
    pub watch: bool,
    pub outbound_path: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ProtoArgs {
    pub input: PathBuf,
    pub package: String,
    pub service: Option<String>,
    pub methods: Vec<String>,
    pub out: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct BuildServiceArgs {
    pub input: PathBuf,
    pub target: String,
    pub out: Option<PathBuf>,
    pub release: bool,
    pub config_path: Option<PathBuf>,
}

pub fn parse_serve_args(args: &[String]) -> Result<ServeArgs, String> {
    let mut input: Option<PathBuf> = None;
    let mut port: u16 = 3050;
    let mut flight_port: Option<u16> = None;
    let mut engine = "eval".to_owned();
    let mut watch = false;
    let mut outbound_path: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                i += 1;
                port = args
                    .get(i)
                    .ok_or("--port requires a value")?
                    .parse()
                    .map_err(|_| "invalid --port number")?;
            }
            "--flight-port" => {
                i += 1;
                flight_port = Some(
                    args.get(i)
                        .ok_or("--flight-port requires a value")?
                        .parse()
                        .map_err(|_| "invalid --flight-port number")?,
                );
            }
            "--engine" => {
                i += 1;
                engine = args.get(i).ok_or("--engine requires eval|wasm")?.clone();
            }
            "--watch" => watch = true,
            "--outbound" => {
                i += 1;
                outbound_path = Some(PathBuf::from(
                    args.get(i).ok_or("--outbound requires a JSON file path")?,
                ));
            }
            "--config" => {
                i += 1;
                config_path = Some(PathBuf::from(
                    args.get(i).ok_or("--config requires a path")?,
                ));
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(PathBuf::from(other));
            }
            other => return Err(format!("unknown `serve` option `{other}`")),
        }
        i += 1;
    }

    Ok(ServeArgs {
        input: input.ok_or("usage: roc-forge serve <Service.roc|Service.wasm> [--port 3050] [--flight-port 50051] [--engine eval|wasm] [--watch]")?,
        port,
        flight_port,
        engine,
        watch,
        outbound_path,
        config_path,
    })
}

pub fn parse_proto_args(args: &[String]) -> Result<ProtoArgs, String> {
    let mut input: Option<PathBuf> = None;
    let mut package = "service.v1".to_owned();
    let mut service: Option<String> = None;
    let mut methods: Vec<String> = Vec::new();
    let mut out: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--package" => {
                i += 1;
                package = args.get(i).ok_or("--package requires a value")?.clone();
            }
            "--service" => {
                i += 1;
                service = Some(args.get(i).ok_or("--service requires a value")?.clone());
            }
            "--methods" => {
                i += 1;
                let csv = args.get(i).ok_or("--methods requires a comma-separated list")?;
                methods = csv
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out requires a path")?));
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(PathBuf::from(other));
            }
            other => return Err(format!("unknown `proto` option `{other}`")),
        }
        i += 1;
    }

    Ok(ProtoArgs {
        input: input.ok_or("usage: roc-forge proto <Service.roc> [--package pkg.v1] [--service Name] [--methods M1,M2] [--out file.proto]")?,
        package,
        service,
        methods,
        out,
    })
}

pub fn parse_build_service_args(args: &[String]) -> Result<BuildServiceArgs, String> {
    let mut input: Option<PathBuf> = None;
    let mut target = "wasm".to_owned();
    let mut out: Option<PathBuf> = None;
    let mut release = false;
    let mut config_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--target" => {
                i += 1;
                target = args.get(i).ok_or("--target requires wasm|rs")?.clone();
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).ok_or("--out requires a path")?));
            }
            "--release" => release = true,
            "--config" => {
                i += 1;
                config_path = Some(PathBuf::from(args.get(i).ok_or("--config requires a path")?));
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(PathBuf::from(other));
            }
            other => return Err(format!("unknown `build-service` option `{other}`")),
        }
        i += 1;
    }

    Ok(BuildServiceArgs {
        input: input.ok_or("usage: roc-forge build-service <Service.roc> --target <wasm|rs> [--out <path>] [--release]")?,
        target,
        out,
        release,
        config_path,
    })
}

pub fn run_proto(args: ProtoArgs) -> Result<(), String> {
    let source = fs::read_to_string(&args.input)
        .map_err(|e| format!("failed reading {}: {e}", args.input.display()))?;
    let mod_name = args
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Service")
        .to_owned();
    let ast = parse_module(&source).map_err(|e| format!("syntax error: {e}"))?;
    let hir = lower_module(mod_name, &ast, &ProjectConfig::default())
        .map_err(|e| format!("HIR error: {e}"))?;
    let emitted = emit_proto3_from_hir(&hir, &args.package, args.service.as_deref(), &args.methods);
    if let Some(out_path) = args.out {
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating dir {}: {e}", parent.display()))?;
        }
        fs::write(&out_path, &emitted.proto_source)
            .map_err(|e| format!("failed writing {}: {e}", out_path.display()))?;
        println!(
            "wrote {} ({} messages, {} enums, {} rpcs)",
            out_path.display(),
            emitted.messages.len(),
            emitted.enums.len(),
            emitted.rpcs.len()
        );
    } else {
        print!("{}", emitted.proto_source);
    }
    Ok(())
}

pub fn run_build_service(args: BuildServiceArgs) -> Result<(), String> {
    let config = load_cfg(args.config_path.as_deref())?;
    let bundle = ServiceSourceBundle::from_file(&args.input, &config)
        .map_err(|e| format!("service bundle verification failed: {e}"))?;

    match args.target.as_str() {
        "wasm" | "wasm-service" => {
            let artifact = compile_service_wasm_component(&bundle)
                .map_err(|e| format!("WASI P2 service build failed: {e}"))?;
            let out_path = args.out.unwrap_or_else(|| {
                let stem = args
                    .input
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("service");
                PathBuf::from(format!("dist/{stem}.wasm"))
            });
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
            }
            fs::write(&out_path, &artifact.bytes)
                .map_err(|e| format!("failed writing {}: {e}", out_path.display()))?;
            println!(
                "built WASI P2 service component {} ({} bytes, sha256={})",
                out_path.display(),
                artifact.bytes.len(),
                &artifact.sha256[..12]
            );
            Ok(())
        }
        "rs" | "rs-service" => {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let serve_path = manifest_dir
                .parent()
                .ok_or("cannot locate roc-forge crates directory")?
                .join("roc-forge-serve");
            let plan = emit_native_service_crate(
                &bundle.module_name,
                &bundle.module_name,
                &bundle.entry_source,
                &bundle.sibling_modules,
                &bundle.source_sha256,
                &config,
                &serve_path,
            );
            let build_root = env::temp_dir()
                .join("roc-forge-native-service")
                .join(&plan.crate_name);
            let src_dir = build_root.join("src");
            fs::create_dir_all(&src_dir)
                .map_err(|e| format!("failed creating {}: {e}", src_dir.display()))?;
            fs::write(build_root.join("Cargo.toml"), &plan.cargo_toml)
                .map_err(|e| format!("failed writing Cargo.toml: {e}"))?;
            fs::write(src_dir.join("main.rs"), &plan.main_rs)
                .map_err(|e| format!("failed writing main.rs: {e}"))?;

            let mut cmd = Command::new("cargo");
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(build_root.join("Cargo.toml"));
            if args.release {
                cmd.arg("--release");
            }
            let status = cmd
                .status()
                .map_err(|e| format!("failed invoking cargo build: {e}"))?;
            if !status.success() {
                return Err("native Rust service compilation failed".to_owned());
            }
            let profile = if args.release { "release" } else { "debug" };
            let built_bin = build_root
                .join("target")
                .join(profile)
                .join(&plan.crate_name);
            let out_path = args.out.unwrap_or_else(|| {
                PathBuf::from(format!("dist/{}", plan.crate_name))
            });
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
            }
            fs::copy(&built_bin, &out_path).map_err(|e| {
                format!(
                    "failed copying {} -> {}: {e}",
                    built_bin.display(),
                    out_path.display()
                )
            })?;
            println!(
                "built native Rust service binary {} (sha256={})",
                out_path.display(),
                &bundle.source_sha256[..12]
            );
            Ok(())
        }
        other => Err(format!("unsupported --target `{other}`; expected `wasm` or `rs`")),
    }
}

pub fn run_serve(args: ServeArgs) -> Result<(), String> {
    let config = load_cfg(args.config_path.as_deref())?;
    let outbound_configs: Vec<OutboundServiceConfig> = if let Some(p) = &args.outbound_path {
        let raw = fs::read_to_string(p)
            .map_err(|e| format!("failed reading outbound config {}: {e}", p.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("invalid outbound JSON {}: {e}", p.display()))?
    } else {
        Vec::new()
    };
    let outbound = OutboundRegistry::new(outbound_configs);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio init failed: {e}"))?;

    rt.block_on(async move {
        let is_wasm_file = args.input.extension().and_then(|e| e.to_str()) == Some("wasm");
        let engine: Arc<dyn ServiceEngine> = if is_wasm_file || args.engine == "wasm" {
            let wasm_eng = if is_wasm_file {
                WasmServiceEngine::from_wasm_file(
                    &args.input,
                    WasmServiceConfig {
                        outbound,
                        ..WasmServiceConfig::default()
                    },
                )
                .map_err(|e| e.to_string())?
            } else {
                let bundle = ServiceSourceBundle::from_file(&args.input, &config)
                    .map_err(|e| e.to_string())?;
                let artifact =
                    compile_service_wasm_component(&bundle).map_err(|e| e.to_string())?;
                WasmServiceEngine::from_wasm_bytes(
                    &artifact.bytes,
                    WasmServiceConfig {
                        outbound,
                        ..WasmServiceConfig::default()
                    },
                )
                .map_err(|e| e.to_string())?
            };
            Arc::new(wasm_eng)
        } else {
            let eval_eng = Arc::new(
                EvalServiceEngine::from_file(
                    &args.input,
                    EvalServiceConfig {
                        project_config: config,
                        outbound,
                        ..EvalServiceConfig::default()
                    },
                )
                .map_err(|e| e.to_string())?,
            );
            if args.watch {
                let _ = eval_eng.spawn_hot_reload_watcher(200);
            }
            eval_eng
        };

        let host = RocServiceHost::new(engine.clone(), Arc::new(DevOpenAuthHook));
        if let Some(fp) = args.flight_port {
            let fl = tokio::net::TcpListener::bind(("0.0.0.0", fp))
                .await
                .map_err(|e| format!("Flight bind 0.0.0.0:{fp} failed: {e}"))?;
            let svc = host.arrow_flight_service();
            let incoming = tokio_stream::wrappers::TcpListenerStream::new(fl);
            eprintln!("[roc-forge serve] Arrow Flight listening on 0.0.0.0:{fp}");
            tokio::spawn(async move {
                let _ = tonic::transport::Server::builder()
                    .add_service(svc)
                    .serve_with_incoming(incoming)
                    .await;
            });
        }

        let addr = format!("0.0.0.0:{}", args.port);
        let listener = tokio::net::TcpListener::bind(&addr)
            .await
            .map_err(|e| format!("HTTP bind {addr} failed: {e}"))?;
        eprintln!(
            "[roc-forge serve] {} ({}) listening on {addr} (watch={})",
            engine.service_spec().name,
            engine.engine_name(),
            args.watch
        );
        axum::serve(listener, host.into_axum_router())
            .await
            .map_err(|e| format!("HTTP server error: {e}"))
    })
}

fn load_cfg(path: Option<&Path>) -> Result<ProjectConfig, String> {
    if let Some(p) = path {
        let raw = fs::read_to_string(p).map_err(|e| format!("failed reading {}: {e}", p.display()))?;
        ProjectConfig::parse_toml(&raw).map_err(|e| e.to_string())
    } else {
        Ok(ProjectConfig::default())
    }
}
