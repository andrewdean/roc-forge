//! Multi-service Tokio supervisor with 100% safe POSIX process-group teardown
//! via `nix::sys::signal::killpg` (`#![forbid(unsafe_code)]`).

use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use crate::posix;
use crate::proc::CmdSpec;
use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadyProbe {
    None,
    HttpGet {
        url: String,
        status: u16,
        timeout_ms: u64,
    },
    Exec {
        program: String,
        args: Vec<String>,
        expect_contains: String,
        timeout_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    pub name: String,
    pub cmd: CmdSpec,
    pub ready: ReadyProbe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorConfig {
    pub services: Vec<ServiceSpec>,
    pub stop_on_first_exit: bool,
    pub grace_ms: u64,
    pub ready_banner: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorResult {
    pub stopped_by_signal: bool,
    pub exit_code: i32,
    pub exited_service: String,
}

pub fn no_probe(_unit: ()) -> ReadyProbe {
    ReadyProbe::None
}

pub fn http_get(url: String, status: u16, timeout_ms: u64) -> ReadyProbe {
    ReadyProbe::HttpGet {
        url,
        status,
        timeout_ms,
    }
}

pub fn exec_probe(
    program: String,
    args: Vec<String>,
    expect_contains: String,
    timeout_ms: u64,
) -> ReadyProbe {
    ReadyProbe::Exec {
        program,
        args,
        expect_contains,
        timeout_ms,
    }
}

pub fn service(name: String, cmd: CmdSpec, ready: ReadyProbe) -> ServiceSpec {
    ServiceSpec { name, cmd, ready }
}

pub fn config(
    services: Vec<ServiceSpec>,
    stop_on_first_exit: bool,
    grace_ms: u64,
    ready_banner: String,
) -> SupervisorConfig {
    SupervisorConfig {
        services,
        stop_on_first_exit,
        grace_ms,
        ready_banner,
    }
}

pub fn probe_ready(name: String, probe: ReadyProbe) -> Result<(), String> {
    runtime().block_on(wait_for_probe(&name, &probe))
}

pub fn run(cfg: SupervisorConfig) -> Result<SupervisorResult, String> {
    runtime().block_on(run_async(cfg))
}

/// Handle to a running set of supervised child services, torn down cleanly via `stop_services_group`
/// or `Drop`.
pub struct ServiceGroupHandle(Vec<ManagedChild>);

impl Drop for ServiceGroupHandle {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            runtime().block_on(teardown_all(&mut self.0, 1_500));
            self.0.clear();
        }
    }
}

/// Starts all services and waits for their readiness probes, returning a live [`ServiceGroupHandle`].
pub fn start_services_group(services: Vec<ServiceSpec>) -> Result<ServiceGroupHandle, String> {
    let started = runtime().block_on(async move {
        let mut started = Vec::with_capacity(services.len());
        let mut probes = Vec::with_capacity(services.len());
        for spec in services {
            match spawn_managed(&spec) {
                Ok(child) => {
                    probes.push((spec.name, spec.ready));
                    started.push(child);
                }
                Err(err) => {
                    teardown_all(&mut started, 1_500).await;
                    return Err(err);
                }
            }
        }
        let mut probe_tasks = Vec::with_capacity(probes.len());
        for (name, probe) in probes {
            probe_tasks.push(tokio::spawn(async move { wait_for_probe(&name, &probe).await }));
        }
        for task in probe_tasks {
            match task.await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    teardown_all(&mut started, 1_500).await;
                    return Err(err);
                }
                Err(e) => {
                    teardown_all(&mut started, 1_500).await;
                    return Err(format!("readiness probe panicked: {e}"));
                }
            }
        }
        Ok(started)
    })?;
    Ok(ServiceGroupHandle(started))
}

/// Gracefully tears down all services in `handle` via POSIX process-group signaling.
pub fn stop_services_group(mut handle: ServiceGroupHandle) {
    if !handle.0.is_empty() {
        runtime().block_on(teardown_all(&mut handle.0, 1_500));
        handle.0.clear();
    }
}

/// Starts all services, waits for their readiness probes, executes `body(())` synchronously
/// (safe to invoke Tokio-backed `Http`/`Ws`/`Proc` functions), and guarantees safe POSIX
/// process-group teardown via `nix::sys::signal::killpg` regardless of outcome.
pub fn with_services<T, F>(services: Vec<ServiceSpec>, body: F) -> Result<T, String>
where
    F: FnOnce(()) -> Result<T, String>,
{
    let handle = start_services_group(services)?;
    let result = body(());
    stop_services_group(handle);
    result
}

struct ManagedChild {
    name: String,
    pgid: Option<i32>,
    child: Child,
}

fn spawn_managed(spec: &ServiceSpec) -> Result<ManagedChild, String> {
    let mut cmd = Command::new(&spec.cmd.program);
    cmd.args(&spec.cmd.args);
    if let Some(dir) = &spec.cmd.cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in &spec.cmd.env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    // Safe Rust since 1.64: isolate each child into its own POSIX process group (pgid == pid).
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn service `{}` (`{}`): {e}", spec.name, spec.cmd.program))?;
    let pgid = child.id().and_then(|id| i32::try_from(id).ok());

    if let Some(stdout) = child.stdout.take() {
        let label = spec.name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                println!("[{label}] {line}");
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let label = spec.name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("[{label}] {line}");
            }
        });
    }

    Ok(ManagedChild {
        name: spec.name.clone(),
        pgid,
        child,
    })
}

async fn teardown_all(children: &mut [ManagedChild], grace_ms: u64) {
    // 1. Safe POSIX SIGTERM to every service's process group via `nix::sys::signal::killpg`.
    for child in children.iter() {
        if let Some(pgid) = child.pgid {
            let _ = posix::kill_process_group(pgid, false);
        }
    }

    let deadline = Instant::now() + Duration::from_millis(grace_ms.max(200));
    while Instant::now() < deadline {
        let mut any_alive = false;
        for child in children.iter_mut() {
            if let Ok(None) = child.child.try_wait() {
                any_alive = true;
            }
        }
        if !any_alive {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 2. Escalate to safe SIGKILL via `nix::sys::signal::killpg` for any stragglers.
    for child in children.iter_mut() {
        if let Some(pgid) = child.pgid {
            let _ = posix::kill_process_group(pgid, true);
        }
        let _ = child.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(500), child.child.wait()).await;
    }
}

async fn wait_for_probe(name: &str, probe: &ReadyProbe) -> Result<(), String> {
    match probe {
        ReadyProbe::None => Ok(()),
        ReadyProbe::HttpGet {
            url,
            status,
            timeout_ms,
        } => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .map_err(|e| format!("http client for `{name}`: {e}"))?;
            let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
            loop {
                if let Ok(resp) = client.get(url).send().await
                    && resp.status().as_u16() == *status
                {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "readiness timeout for `{name}`: GET {url} did not return {status} within {timeout_ms}ms"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        ReadyProbe::Exec {
            program,
            args,
            expect_contains,
            timeout_ms,
        } => {
            let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
            loop {
                if let Ok(out) = Command::new(program).args(args).output().await
                    && out.status.success()
                {
                    let combined = format!(
                        "{}{}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                    if expect_contains.is_empty() || combined.contains(expect_contains.as_str()) {
                        return Ok(());
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "readiness timeout for `{name}`: `{program}` did not succeed within {timeout_ms}ms"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

async fn run_async(cfg: SupervisorConfig) -> Result<SupervisorResult, String> {
    let mut children = Vec::with_capacity(cfg.services.len());
    for spec in &cfg.services {
        match spawn_managed(spec) {
            Ok(child) => children.push(child),
            Err(err) => {
                teardown_all(&mut children, cfg.grace_ms).await;
                return Err(err);
            }
        }
    }

    // Run all readiness probes concurrently on Tokio while listening for SIGINT/SIGTERM.
    let probe_futs = cfg
        .services
        .iter()
        .map(|s| wait_for_probe(&s.name, &s.ready));
    let all_probes = async {
        let mut handles = Vec::new();
        for spec in &cfg.services {
            let name = spec.name.clone();
            let probe = spec.ready.clone();
            handles.push(tokio::spawn(async move {
                wait_for_probe(&name, &probe).await
            }));
        }
        drop(probe_futs);
        for handle in handles {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(e) => return Err(format!("probe task panicked: {e}")),
            }
        }
        Ok::<(), String>(())
    };

    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|e| format!("install SIGTERM handler: {e}"))?;

    let probe_res = tokio::select! {
        res = all_probes => Some(res),
        _ = tokio::signal::ctrl_c() => None,
        _ = sigterm.recv() => None,
    };

    match probe_res {
        None => {
            teardown_all(&mut children, cfg.grace_ms).await;
            return Ok(SupervisorResult {
                stopped_by_signal: true,
                exit_code: 0,
                exited_service: String::new(),
            });
        }
        Some(Err(err)) => {
            teardown_all(&mut children, cfg.grace_ms).await;
            return Err(err);
        }
        Some(Ok(())) => {
            if !cfg.ready_banner.is_empty() {
                println!("{}", cfg.ready_banner);
            }
        }
    }

    // Wait for first service exit or SIGINT/SIGTERM.
    let (tx, mut rx) = mpsc::channel::<(String, i32)>(children.len().max(1));
    let mut waiters = Vec::with_capacity(children.len());
    let pgids: Vec<Option<i32>> = children.iter().map(|c| c.pgid).collect();
    let names: Vec<String> = children.iter().map(|c| c.name.clone()).collect();

    for mut managed in children {
        let tx = tx.clone();
        let name = managed.name.clone();
        waiters.push(tokio::spawn(async move {
            let code = managed
                .child
                .wait()
                .await
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(1);
            let _ = tx.send((name, code)).await;
        }));
    }
    drop(tx);

    let outcome = tokio::select! {
        _ = tokio::signal::ctrl_c() => SupervisorResult {
            stopped_by_signal: true,
            exit_code: 0,
            exited_service: String::new(),
        },
        _ = sigterm.recv() => SupervisorResult {
            stopped_by_signal: true,
            exit_code: 0,
            exited_service: String::new(),
        },
        maybe_exit = rx.recv() => {
            let (svc, code) = maybe_exit.unwrap_or_default();
            if cfg.stop_on_first_exit {
                SupervisorResult {
                    stopped_by_signal: false,
                    exit_code: code,
                    exited_service: svc,
                }
            } else {
                // Drain remaining children if stop_on_first_exit is false.
                while rx.recv().await.is_some() {}
                SupervisorResult {
                    stopped_by_signal: false,
                    exit_code: code,
                    exited_service: svc,
                }
            }
        }
    };

    // Safe POSIX process-group teardown across all services using `nix::sys::signal::killpg`.
    for pgid in pgids.iter().flatten() {
        let _ = posix::kill_process_group(*pgid, false);
    }
    let grace = Duration::from_millis(cfg.grace_ms.max(200));
    let wait_all = async {
        for w in &mut waiters {
            let _ = w.await;
        }
    };
    if tokio::time::timeout(grace, wait_all).await.is_err() {
        for (pgid, name) in pgids.iter().zip(names.iter()) {
            if let Some(p) = pgid {
                eprintln!("[supervisor] escalating SIGKILL to process group {p} ({name})");
                let _ = posix::kill_process_group(*p, true);
            }
        }
        for w in waiters {
            let _ = tokio::time::timeout(Duration::from_millis(500), w).await;
        }
    }

    Ok(outcome)
}
