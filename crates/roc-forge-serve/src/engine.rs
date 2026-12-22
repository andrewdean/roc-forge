//! Protocol-agnostic `ServiceEngine` trait plus `EvalServiceEngine` (with `< 50ms` live
//! hot-reload and multi-file sibling `.roc` resolution) and `NativeServiceEngine`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use arrow_array::{ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use async_trait::async_trait;
use roc_forge_eval::{Evaluator, ModuleLoader};
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError,
    ScriptPipeline, ScriptValue, sha256_hex,
};

use crate::outbound::{FanOutMode, OutboundCallSpec, OutboundRegistry, record_batch_to_script_rows};
use crate::spec::{
    FlightColumnDef, FlightDirective, FlightOp, GrpcDirective, HttpRequestData, RocHttpResponse,
    ServiceError, ServiceIdentity, ServiceSpec, SseDirective, SseEventInput, WsEventInput,
    WsStepOutput,
};
use crate::state::ServiceRuntimeResources;

/// Unified execution backend implemented identically by:
/// 1. `EvalServiceEngine` (`--engine=eval`, rapid prototyping + live hot-reload)
/// 2. `WasmServiceEngine` (`--engine=wasm`, sandboxed WASI P2 Component Model)
/// 3. `NativeServiceEngine` (`--engine=rs`, compiled native Rust handlers)
#[async_trait]
pub trait ServiceEngine: Send + Sync + 'static {
    /// Human-readable engine identifier (`"eval"`, `"wasm"`, or `"native-rs"`).
    fn engine_name(&self) -> &'static str;

    /// Content-addressed SHA-256 hash of the loaded service source / bundle.
    fn bundle_sha256(&self) -> String;

    /// Declarative routes, SSE/WS endpoints, gRPC services, and Arrow Flight datasets.
    fn service_spec(&self) -> ServiceSpec;

    /// Host-managed state, PubSub, and Arrow batch resources owned by this service instance.
    fn resources(&self) -> &ServiceRuntimeResources;

    /// Execute an HTTP / HTML-fragment / REST route handler.
    async fn handle_http(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
    ) -> Result<RocHttpResponse, ServiceError>;

    /// Execute a single SSE lifecycle event (`OnConnect`, `OnTopic`, `OnTick`).
    async fn handle_sse_event(
        &self,
        handler: &str,
        event: SseEventInput,
        identity: &ServiceIdentity,
    ) -> Result<SseDirective, ServiceError>;

    /// Execute a WebSocket `on_connect` handler returning initial per-connection state + frames.
    async fn handle_ws_connect(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
    ) -> Result<WsStepOutput, ServiceError>;

    /// Advance a per-connection WebSocket Elmish state machine.
    async fn handle_ws_message(
        &self,
        handler: &str,
        event: WsEventInput,
        conn_state: ScriptValue,
        identity: &ServiceIdentity,
    ) -> Result<WsStepOutput, ServiceError>;

    /// Execute a gRPC / ConnectRPC method handler.
    async fn handle_grpc(
        &self,
        handler: &str,
        method: &str,
        payload: serde_json::Value,
        identity: &ServiceIdentity,
    ) -> Result<GrpcDirective, ServiceError>;

    /// Execute an Arrow Flight control/data handler.
    async fn handle_flight(
        &self,
        op: FlightOp,
        identity: &ServiceIdentity,
    ) -> Result<FlightDirective, ServiceError>;
}

/// Filesystem `ModuleLoader` resolving sibling `.roc` imports relative to the service entry directory.
#[derive(Debug, Clone)]
pub struct FsModuleLoader {
    root_dir: PathBuf,
}

impl FsModuleLoader {
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }
}

impl ModuleLoader for FsModuleLoader {
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError> {
        let cleaned = import_path
            .trim_start_matches("./")
            .trim_end_matches(".js")
            .trim_end_matches(".ts")
            .trim_end_matches(".roc");
        let direct = self.root_dir.join(format!("{cleaned}.roc"));
        if direct.is_file() {
            return fs::read_to_string(&direct).map_err(|e| ScriptError::HostError {
                module: "ModuleLoader".to_owned(),
                function: "load_source".to_owned(),
                message: format!("failed reading {}: {e}", direct.display()),
            });
        }
        let nested = self.root_dir.join("src").join(format!("{cleaned}.roc"));
        if nested.is_file() {
            return fs::read_to_string(&nested).map_err(|e| ScriptError::HostError {
                module: "ModuleLoader".to_owned(),
                function: "load_source".to_owned(),
                message: format!("failed reading {}: {e}", nested.display()),
            });
        }
        Err(ScriptError::UndefinedSymbol {
            name: format!("module `{import_path}` (searched {})", self.root_dir.display()),
        })
    }
}

struct LoadedEvalService {
    pipeline: ScriptPipeline<Authorized>,
    spec: ServiceSpec,
    sha256: String,
    last_mtime: Option<SystemTime>,
}

/// Configuration for [`EvalServiceEngine`].
#[derive(Debug, Clone)]
pub struct EvalServiceConfig {
    pub project_config: ProjectConfig,
    pub capability_profile: CapabilityProfile,
    pub budget: EvalBudget,
    pub state_prefix: String,
    pub outbound: OutboundRegistry,
}

impl Default for EvalServiceConfig {
    fn default() -> Self {
        Self {
            project_config: ProjectConfig::default(),
            capability_profile: CapabilityProfile::Unrestricted,
            budget: EvalBudget::cli_default(),
            state_prefix: String::new(),
            outbound: OutboundRegistry::default(),
        }
    }
}

/// Interpreted pure-Roc service engine backed by `roc-forge-eval` with atomic `< 50ms` hot-reload.
pub struct EvalServiceEngine {
    entry_path: Option<PathBuf>,
    module_name: String,
    loader: Option<FsModuleLoader>,
    config: EvalServiceConfig,
    resources: ServiceRuntimeResources,
    loaded: Arc<RwLock<Arc<LoadedEvalService>>>,
}

impl EvalServiceEngine {
    /// Creates an in-memory `EvalServiceEngine` directly from Roc source code.
    pub fn from_source(
        module_name: impl Into<String>,
        source: &str,
        config: EvalServiceConfig,
    ) -> Result<Self, ServiceError> {
        let module_name = module_name.into();
        let resources = ServiceRuntimeResources {
            state: crate::state::ServiceStateStore::new(&config.state_prefix),
            pubsub: crate::state::ServicePubSub::default(),
            batches: crate::state::ArrowBatchStore::new(),
        };
        let loaded = compile_and_extract_spec(&module_name, source, None, &config, None)?;
        Ok(Self {
            entry_path: None,
            module_name,
            loader: None,
            config,
            resources,
            loaded: Arc::new(RwLock::new(Arc::new(loaded))),
        })
    }

    /// Loads a pure-Roc service from a `.roc` entry file on disk (resolving sibling `.roc` modules).
    pub fn from_file(
        entry_path: impl AsRef<Path>,
        config: EvalServiceConfig,
    ) -> Result<Self, ServiceError> {
        let path = entry_path.as_ref().to_path_buf();
        let source = fs::read_to_string(&path)
            .map_err(|e| ServiceError::Io(format!("failed reading {}: {e}", path.display())))?;
        let module_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Service")
            .to_owned();
        let root_dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        let loader = FsModuleLoader::new(root_dir);
        let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
        let resources = ServiceRuntimeResources {
            state: crate::state::ServiceStateStore::new(&config.state_prefix),
            pubsub: crate::state::ServicePubSub::default(),
            batches: crate::state::ArrowBatchStore::new(),
        };
        let compiled_svc =
            compile_and_extract_spec(&module_name, &source, Some(&loader), &config, mtime)?;
        Ok(Self {
            entry_path: Some(path),
            module_name,
            loader: Some(loader),
            config,
            resources,
            loaded: Arc::new(RwLock::new(Arc::new(compiled_svc))),
        })
    }

    /// Atomically reloads the Roc source if the file on disk has changed (preserving SSE/WS connections!).
    /// Returns `Ok(true)` if a reload occurred, `Ok(false)` if unchanged.
    pub fn reload_if_changed(&self) -> Result<bool, ServiceError> {
        let Some(path) = &self.entry_path else {
            return Ok(false);
        };
        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
        let current_mtime = self
            .loaded
            .read()
            .ok()
            .and_then(|g| g.last_mtime);
        if mtime.is_some() && mtime == current_mtime {
            return Ok(false);
        }
        let source = fs::read_to_string(path)
            .map_err(|e| ServiceError::Io(format!("hot-reload read {}: {e}", path.display())))?;
        let next = compile_and_extract_spec(
            &self.module_name,
            &source,
            self.loader.as_ref(),
            &self.config,
            mtime,
        )?;
        if let Ok(mut guard) = self.loaded.write() {
            *guard = Arc::new(next);
        }
        Ok(true)
    }

    /// Spawns a lightweight background hot-reload watcher (polling every `interval_ms`).
    pub fn spawn_hot_reload_watcher(self: &Arc<Self>, interval_ms: u64) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(interval_ms.max(100)));
            loop {
                ticker.tick().await;
                if let Err(err) = engine.reload_if_changed() {
                    eprintln!("[roc-forge-serve] hot-reload failed (keeping previous healthy bundle): {err}");
                }
            }
        })
    }

    fn current_loaded(&self) -> Arc<LoadedEvalService> {
        self.loaded
            .read()
            .expect("eval service lock poisoned")
            .clone()
    }

    async fn invoke_roc_fn(
        &self,
        fn_name: String,
        args: Vec<ScriptValue>,
        identity: ServiceIdentity,
    ) -> Result<ScriptValue, ServiceError> {
        let compiled_svc = self.current_loaded();
        let loader = self.loader.clone();
        let project_config = self.config.project_config.clone();
        let budget = self.config.budget;
        let resources = self.resources.clone();
        let outbound = self.config.outbound.clone();
        let rt_handle = tokio::runtime::Handle::current();

        tokio::task::spawn_blocking(move || {
            let host = build_service_host_registry(&resources, &outbound, &identity, &rt_handle);
            let ctx = ScriptContext {
                principal_id: identity.principal.clone(),
                tenant_id: identity.tenant_id.clone(),
                trace_id: identity.traceparent.clone(),
                ..ScriptContext::default()
            };
            let mut evaluator =
                Evaluator::new(&host, &ctx, budget).with_project_config(project_config);
            if let Some(ref l) = loader {
                evaluator = evaluator.with_module_loader(l);
            }
            let env = evaluator.load_module(&compiled_svc.pipeline)?;
            let outcome = evaluator.call_function(&env, &fn_name, &args)?;
            Ok(outcome.value)
        })
        .await
        .map_err(|e| ServiceError::HandlerError(format!("eval worker join error: {e}")))?
    }
}

#[async_trait]
impl ServiceEngine for EvalServiceEngine {
    fn engine_name(&self) -> &'static str {
        "eval"
    }

    fn bundle_sha256(&self) -> String {
        self.current_loaded().sha256.clone()
    }

    fn service_spec(&self) -> ServiceSpec {
        self.current_loaded().spec.clone()
    }

    fn resources(&self) -> &ServiceRuntimeResources {
        &self.resources
    }

    async fn handle_http(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
    ) -> Result<RocHttpResponse, ServiceError> {
        let val = self
            .invoke_roc_fn(
                handler.to_owned(),
                vec![req.to_script_value(), identity.to_script_value()],
                identity.clone(),
            )
            .await?;
        RocHttpResponse::from_script_value(&val)
    }

    async fn handle_sse_event(
        &self,
        handler: &str,
        event: SseEventInput,
        identity: &ServiceIdentity,
    ) -> Result<SseDirective, ServiceError> {
        let val = self
            .invoke_roc_fn(
                handler.to_owned(),
                vec![event.to_script_value(), identity.to_script_value()],
                identity.clone(),
            )
            .await?;
        SseDirective::from_script_value(&val)
    }

    async fn handle_ws_connect(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
    ) -> Result<WsStepOutput, ServiceError> {
        let val = self
            .invoke_roc_fn(
                handler.to_owned(),
                vec![req.to_script_value(), identity.to_script_value()],
                identity.clone(),
            )
            .await?;
        WsStepOutput::from_script_value(&val)
    }

    async fn handle_ws_message(
        &self,
        handler: &str,
        event: WsEventInput,
        conn_state: ScriptValue,
        identity: &ServiceIdentity,
    ) -> Result<WsStepOutput, ServiceError> {
        let val = self
            .invoke_roc_fn(
                handler.to_owned(),
                vec![
                    event.to_script_value(),
                    conn_state,
                    identity.to_script_value(),
                ],
                identity.clone(),
            )
            .await?;
        WsStepOutput::from_script_value(&val)
    }

    async fn handle_grpc(
        &self,
        handler: &str,
        method: &str,
        payload: serde_json::Value,
        identity: &ServiceIdentity,
    ) -> Result<GrpcDirective, ServiceError> {
        let val = self
            .invoke_roc_fn(
                handler.to_owned(),
                vec![
                    ScriptValue::str(method),
                    ScriptValue::from_json(&payload),
                    identity.to_script_value(),
                ],
                identity.clone(),
            )
            .await?;
        GrpcDirective::from_script_value(&val)
    }

    async fn handle_flight(
        &self,
        op: FlightOp,
        identity: &ServiceIdentity,
    ) -> Result<FlightDirective, ServiceError> {
        let spec = self.service_spec().flight;
        let (fn_name, arg) = match op {
            FlightOp::GetFlightInfo { path, cmd } => {
                let mut rec = BTreeMap::new();
                rec.insert(
                    Arc::from("path"),
                    ScriptValue::list(path.into_iter().map(ScriptValue::str).collect()),
                );
                rec.insert(Arc::from("cmd"), ScriptValue::str(cmd));
                (
                    spec.get_flight_info
                        .unwrap_or_else(|| "flight_get_info".to_owned()),
                    ScriptValue::record(rec),
                )
            }
            FlightOp::DoGet { ticket_json } => (
                spec.do_get.unwrap_or_else(|| "flight_do_get".to_owned()),
                ScriptValue::from_json(&ticket_json),
            ),
            FlightOp::DoPut { path, batch_handle } => {
                let mut rec = BTreeMap::new();
                rec.insert(
                    Arc::from("path"),
                    ScriptValue::list(path.into_iter().map(ScriptValue::str).collect()),
                );
                rec.insert(
                    Arc::from("batch_handle"),
                    ScriptValue::U64(batch_handle),
                );
                (
                    spec.do_put.unwrap_or_else(|| "flight_do_put".to_owned()),
                    ScriptValue::record(rec),
                )
            }
            FlightOp::DoAction {
                action_type,
                body_json,
            } => {
                let mut rec = BTreeMap::new();
                rec.insert(Arc::from("action_type"), ScriptValue::str(action_type));
                rec.insert(Arc::from("body"), ScriptValue::from_json(&body_json));
                (
                    spec.do_action
                        .unwrap_or_else(|| "flight_do_action".to_owned()),
                    ScriptValue::record(rec),
                )
            }
        };
        let val = self
            .invoke_roc_fn(
                fn_name,
                vec![arg, identity.to_script_value()],
                identity.clone(),
            )
            .await?;
        FlightDirective::from_script_value(&val)
    }
}

fn compile_and_extract_spec(
    module_name: &str,
    source: &str,
    loader: Option<&FsModuleLoader>,
    config: &EvalServiceConfig,
    last_mtime: Option<SystemTime>,
) -> Result<LoadedEvalService, ServiceError> {
    let sha256 = sha256_hex(source.as_bytes());
    let pipeline = ScriptPipeline::from_source(module_name, source)
        .verify(&config.project_config, Int64Mode::Number)?
        .authorize(config.capability_profile.clone())?;

    let host = HostRegistry::empty();
    let ctx = ScriptContext::default();
    let mut eval = Evaluator::new(&host, &ctx, config.budget)
        .with_project_config(config.project_config.clone());
    if let Some(l) = loader {
        eval = eval.with_module_loader(l);
    }

    let env = eval
        .load_module(&pipeline)
        .map_err(|e| ServiceError::InvalidSpec(format!("failed loading service module: {e}")))?;
    let spec_sv = if let Some(val) = env.get("service") {
        if matches!(val, roc_forge_eval::env::Val::Closure(_)) {
            eval.call_function(&env, "service", &[ScriptValue::Unit])
                .map_err(|e| ServiceError::InvalidSpec(format!("failed calling `service`: {e}")))?
                .value
        } else {
            val.to_script_value()
                .map_err(|e| ServiceError::InvalidSpec(format!("invalid `service` value: {e}")))?
        }
    } else {
        return Err(ServiceError::InvalidSpec(
            "pure-Roc service module must export a `service` binding".to_owned(),
        ));
    };
    let spec = ServiceSpec::from_script_value(&spec_sv)?;

    Ok(LoadedEvalService {
        pipeline,
        spec,
        sha256,
        last_mtime,
    })
}

/// Builds a capability-scoped `HostRegistry` for one Roc handler invocation.
///
/// Wires:
/// - `State.get!`, `State.put!`, `State.delete!`, `State.keys!`
/// - `PubSub.publish!`
/// - `Async.all!`, `Async.race!`, `Async.settled!` (concurrent Tokio fan-out!)
/// - `Http.request!`, `Rest.get_json!`, `Rest.post_json!`, `GraphQl.query!`, `Grpc.call!`, `Flight.query!`
/// - `Data.store_batch!`, `Data.to_records!` (zero-copy Arrow batch handle helpers)
pub fn build_service_host_registry(
    resources: &ServiceRuntimeResources,
    outbound: &OutboundRegistry,
    identity: &ServiceIdentity,
    rt_handle: &tokio::runtime::Handle,
) -> HostRegistry {
    let mut reg = HostRegistry::empty();

    // --- State.*! ---
    {
        let st = resources.state.clone();
        reg.register("State", "get!", move |_ctx, args| {
            let key = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            Ok(st.get(key).map_or_else(ScriptValue::none, ScriptValue::some))
        });
    }
    {
        let st = resources.state.clone();
        reg.register("State", "put!", move |_ctx, args| {
            let key = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let val = args.get(1).cloned().unwrap_or(ScriptValue::Unit);
            st.put(key, val);
            Ok(ScriptValue::ok(ScriptValue::Unit))
        });
    }
    {
        let st = resources.state.clone();
        reg.register("State", "delete!", move |_ctx, args| {
            let key = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            Ok(ScriptValue::Bool(st.delete(key)))
        });
    }
    {
        let st = resources.state.clone();
        reg.register("State", "keys!", move |_ctx, _args| {
            Ok(ScriptValue::list(
                st.keys().into_iter().map(ScriptValue::str).collect(),
            ))
        });
    }

    // --- PubSub.publish! ---
    {
        let ps = resources.pubsub.clone();
        reg.register("PubSub", "publish!", move |_ctx, args| {
            let topic = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let payload = args
                .get(1)
                .map_or(serde_json::Value::Null, ScriptValue::to_json);
            let receivers = ps.publish(topic, payload);
            Ok(ScriptValue::ok(ScriptValue::I64(
                i64::try_from(receivers).unwrap_or(i64::MAX),
            )))
        });
    }

    // --- Data.store_batch! / Data.to_records! ---
    {
        let batches = resources.batches.clone();
        reg.register("Data", "store_batch!", move |_ctx, args| {
            let schema_val = args.first().and_then(ScriptValue::as_list).unwrap_or(&[]);
            let rows_val = args.get(1).and_then(ScriptValue::as_list).unwrap_or(&[]);
            let cols: Vec<FlightColumnDef> = schema_val
                .iter()
                .filter_map(|c| {
                    let r = c.as_record()?;
                    Some(FlightColumnDef {
                        name: r.get("name")?.as_str()?.to_owned(),
                        data_type: r
                            .get("type")
                            .or_else(|| r.get("data_type"))
                            .and_then(ScriptValue::as_str)
                            .unwrap_or("utf8")
                            .to_owned(),
                    })
                })
                .collect();
            let json_rows: Vec<serde_json::Value> =
                rows_val.iter().map(ScriptValue::to_json).collect();
            let batch = build_record_batch_from_json(&cols, &json_rows, &[]).map_err(|e| {
                ScriptError::HostError {
                    module: "Data".to_owned(),
                    function: "store_batch!".to_owned(),
                    message: e,
                }
            })?;
            let id = batches.insert(batch);
            Ok(ScriptValue::ok(ScriptValue::U64(id)))
        });
    }
    {
        let batches = resources.batches.clone();
        reg.register("Data", "to_records!", move |_ctx, args| {
            let handle = args
                .first()
                .and_then(|v| match v {
                    ScriptValue::U64(n) => Some(*n),
                    ScriptValue::I64(n) => u64::try_from(*n).ok(),
                    _ => None,
                })
                .unwrap_or(0);
            let Some(batch) = batches.get(handle) else {
                return Err(ScriptError::HostError {
                    module: "Data".to_owned(),
                    function: "to_records!".to_owned(),
                    message: format!("unknown batch handle {handle}"),
                });
            };
            Ok(ScriptValue::ok(ScriptValue::list(
                record_batch_to_script_rows(&batch),
            )))
        });
    }

    // --- Async.all! / Async.race! / Async.settled! (Concurrent Tokio Fan-Out) ---
    for (fn_name, mode) in [
        ("all!", FanOutMode::All),
        ("race!", FanOutMode::Race),
        ("settled!", FanOutMode::Settled),
    ] {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("Async", fn_name, move |_ctx, args| {
            let calls = args.first().ok_or_else(|| ScriptError::InvalidArity {
                callee: format!("Async.{fn_name}"),
                expected: 1,
                found: 0,
            })?;
            match rt.block_on(out_reg.execute_batch(mode, calls, &id)) {
                Ok(val) => Ok(ScriptValue::ok(val)),
                Err(err) => Ok(ScriptValue::err(ScriptValue::str(err.to_string()))),
            }
        });
    }

    // --- Direct Outbound Clients: Http, Rest, GraphQl, Grpc.call!, Flight.query! ---
    {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("Http", "request!", move |_ctx, args| {
            let spec_val = args.first().ok_or_else(|| ScriptError::InvalidArity {
                callee: "Http.request!".to_owned(),
                expected: 1,
                found: 0,
            })?;
            let spec = OutboundCallSpec::from_script_value(spec_val).map_err(|e| {
                ScriptError::HostError {
                    module: "Http".to_owned(),
                    function: "request!".to_owned(),
                    message: e.to_string(),
                }
            })?;
            match rt.block_on(out_reg.execute_one(&spec, &id)) {
                Ok(v) => Ok(ScriptValue::ok(v)),
                Err(e) => Ok(ScriptValue::err(ScriptValue::str(e.to_string()))),
            }
        });
    }
    {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("Rest", "get_json!", move |_ctx, args| {
            let service = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let path = args.get(1).and_then(ScriptValue::as_str).unwrap_or("/");
            let spec = OutboundCallSpec {
                protocol: crate::outbound::OutboundProtocol::Rest,
                service: service.to_owned(),
                method: "GET".to_owned(),
                path: path.to_owned(),
                query: None,
                variables: None,
                payload: None,
                sql: None,
                params: Vec::new(),
                headers: BTreeMap::new(),
                timeout_ms: None,
            };
            match rt.block_on(out_reg.execute_one(&spec, &id)) {
                Ok(v) => Ok(ScriptValue::ok(v)),
                Err(e) => Ok(ScriptValue::err(ScriptValue::str(e.to_string()))),
            }
        });
    }
    {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("Rest", "post_json!", move |_ctx, args| {
            let service = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let path = args.get(1).and_then(ScriptValue::as_str).unwrap_or("/");
            let body = args.get(2).map(ScriptValue::to_json);
            let spec = OutboundCallSpec {
                protocol: crate::outbound::OutboundProtocol::Rest,
                service: service.to_owned(),
                method: "POST".to_owned(),
                path: path.to_owned(),
                query: None,
                variables: None,
                payload: body,
                sql: None,
                params: Vec::new(),
                headers: BTreeMap::new(),
                timeout_ms: None,
            };
            match rt.block_on(out_reg.execute_one(&spec, &id)) {
                Ok(v) => Ok(ScriptValue::ok(v)),
                Err(e) => Ok(ScriptValue::err(ScriptValue::str(e.to_string()))),
            }
        });
    }
    {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("GraphQl", "query!", move |_ctx, args| {
            let service = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let query = args.get(1).and_then(ScriptValue::as_str).unwrap_or("");
            let vars = args.get(2).map(ScriptValue::to_json);
            let spec = OutboundCallSpec {
                protocol: crate::outbound::OutboundProtocol::Graphql,
                service: service.to_owned(),
                method: "POST".to_owned(),
                path: "/graphql".to_owned(),
                query: Some(query.to_owned()),
                variables: vars,
                payload: None,
                sql: None,
                params: Vec::new(),
                headers: BTreeMap::new(),
                timeout_ms: None,
            };
            match rt.block_on(out_reg.execute_one(&spec, &id)) {
                Ok(v) => Ok(ScriptValue::ok(v)),
                Err(e) => Ok(ScriptValue::err(ScriptValue::str(e.to_string()))),
            }
        });
    }
    {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("Grpc", "call!", move |_ctx, args| {
            let service = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let method = args.get(1).and_then(ScriptValue::as_str).unwrap_or("");
            let payload = args.get(2).map(ScriptValue::to_json);
            let spec = OutboundCallSpec {
                protocol: crate::outbound::OutboundProtocol::Grpc,
                service: service.to_owned(),
                method: method.to_owned(),
                path: format!("/{}", method.trim_start_matches('/')),
                query: None,
                variables: None,
                payload,
                sql: None,
                params: Vec::new(),
                headers: BTreeMap::new(),
                timeout_ms: None,
            };
            match rt.block_on(out_reg.execute_one(&spec, &id)) {
                Ok(v) => Ok(ScriptValue::ok(v)),
                Err(e) => Ok(ScriptValue::err(ScriptValue::str(e.to_string()))),
            }
        });
    }
    {
        let out_reg = outbound.clone();
        let id = identity.clone();
        let rt = rt_handle.clone();
        reg.register("Flight", "query!", move |_ctx, args| {
            let service = args.first().and_then(ScriptValue::as_str).unwrap_or("");
            let sql = args.get(1).and_then(ScriptValue::as_str).unwrap_or("");
            let params = args
                .get(2)
                .and_then(ScriptValue::as_list)
                .map(|l| l.iter().map(ScriptValue::to_json).collect())
                .unwrap_or_default();
            let spec = OutboundCallSpec {
                protocol: crate::outbound::OutboundProtocol::ArrowFlight,
                service: service.to_owned(),
                method: "POST".to_owned(),
                path: "/flight/query".to_owned(),
                query: None,
                variables: None,
                payload: None,
                sql: Some(sql.to_owned()),
                params,
                headers: BTreeMap::new(),
                timeout_ms: None,
            };
            match rt.block_on(out_reg.execute_one(&spec, &id)) {
                Ok(v) => Ok(ScriptValue::ok(v)),
                Err(e) => Ok(ScriptValue::err(ScriptValue::str(e.to_string()))),
            }
        });
    }

    reg
}

/// Builds an Apache Arrow `RecordBatch` from pure-Roc column definitions and JSON row values,
/// automatically applying Column-Level Security (`cls_drop`) projection!
pub fn build_record_batch_from_json(
    columns: &[FlightColumnDef],
    rows: &[serde_json::Value],
    cls_drop: &[String],
) -> Result<RecordBatch, String> {
    let visible_cols: Vec<&FlightColumnDef> = columns
        .iter()
        .filter(|c| !cls_drop.iter().any(|d| d.eq_ignore_ascii_case(&c.name)))
        .collect();

    if visible_cols.is_empty() {
        let schema = Arc::new(Schema::empty());
        return RecordBatch::try_new(schema, Vec::new()).map_err(|e| e.to_string());
    }

    let mut fields = Vec::with_capacity(visible_cols.len());
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(visible_cols.len());

    for col in visible_cols {
        match col.data_type.to_ascii_lowercase().as_str() {
            "i64" | "int64" | "int" => {
                fields.push(Field::new(&col.name, DataType::Int64, true));
                let vals: Vec<Option<i64>> = rows
                    .iter()
                    .map(|r| r.get(&col.name).and_then(serde_json::Value::as_i64))
                    .collect();
                arrays.push(Arc::new(Int64Array::from(vals)));
            }
            "f64" | "float64" | "float" | "dec" => {
                fields.push(Field::new(&col.name, DataType::Float64, true));
                let vals: Vec<Option<f64>> = rows
                    .iter()
                    .map(|r| r.get(&col.name).and_then(serde_json::Value::as_f64))
                    .collect();
                arrays.push(Arc::new(Float64Array::from(vals)));
            }
            "bool" | "boolean" => {
                fields.push(Field::new(&col.name, DataType::Boolean, true));
                let vals: Vec<Option<bool>> = rows
                    .iter()
                    .map(|r| r.get(&col.name).and_then(serde_json::Value::as_bool))
                    .collect();
                arrays.push(Arc::new(BooleanArray::from(vals)));
            }
            _ => {
                fields.push(Field::new(&col.name, DataType::Utf8, true));
                let vals: Vec<Option<String>> = rows
                    .iter()
                    .map(|r| {
                        r.get(&col.name).and_then(|v| match v {
                            serde_json::Value::Null => None,
                            serde_json::Value::String(s) => Some(s.clone()),
                            other => Some(other.to_string()),
                        })
                    })
                    .collect();
                arrays.push(Arc::new(StringArray::from(vals)));
            }
        }
    }

    let schema = Arc::new(Schema::new(fields));
    RecordBatch::try_new(schema, arrays).map_err(|e| format!("Arrow RecordBatch build failed: {e}"))
}

/// Callback interface implemented by generated `--target=rs-service` native Rust crates.
#[async_trait]
pub trait NativeServiceDispatch: Send + Sync + 'static {
    fn spec(&self) -> ServiceSpec;
    fn source_sha256(&self) -> &'static str;
    async fn dispatch_http(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<RocHttpResponse, ServiceError>;

    async fn dispatch_sse(
        &self,
        _handler: &str,
        _event: SseEventInput,
        _identity: &ServiceIdentity,
        _resources: &ServiceRuntimeResources,
        _outbound: &OutboundRegistry,
    ) -> Result<SseDirective, ServiceError> {
        Ok(SseDirective::Noop)
    }

    async fn dispatch_ws_connect(
        &self,
        _handler: &str,
        _req: HttpRequestData,
        _identity: &ServiceIdentity,
        _resources: &ServiceRuntimeResources,
        _outbound: &OutboundRegistry,
    ) -> Result<WsStepOutput, ServiceError> {
        Ok(WsStepOutput {
            state: ScriptValue::Unit,
            emit: Vec::new(),
        })
    }

    async fn dispatch_ws_message(
        &self,
        _handler: &str,
        _event: WsEventInput,
        conn_state: ScriptValue,
        _identity: &ServiceIdentity,
        _resources: &ServiceRuntimeResources,
        _outbound: &OutboundRegistry,
    ) -> Result<WsStepOutput, ServiceError> {
        Ok(WsStepOutput {
            state: conn_state,
            emit: Vec::new(),
        })
    }

    async fn dispatch_grpc(
        &self,
        _handler: &str,
        method: &str,
        _payload: serde_json::Value,
        _identity: &ServiceIdentity,
        _resources: &ServiceRuntimeResources,
        _outbound: &OutboundRegistry,
    ) -> Result<GrpcDirective, ServiceError> {
        Ok(GrpcDirective::Error {
            code: 12,
            message: format!("unimplemented gRPC method `{method}`"),
        })
    }

    async fn dispatch_flight(
        &self,
        _op: FlightOp,
        _identity: &ServiceIdentity,
        _resources: &ServiceRuntimeResources,
        _outbound: &OutboundRegistry,
    ) -> Result<FlightDirective, ServiceError> {
        Ok(FlightDirective::Error {
            code: "UNIMPLEMENTED".to_owned(),
            message: "Arrow Flight not implemented by this native service".to_owned(),
        })
    }
}

/// Native compiled Rust engine (`--engine=rs`) wrapping generated `NativeServiceDispatch`.
pub struct NativeServiceEngine<D: NativeServiceDispatch> {
    dispatch: Arc<D>,
    resources: ServiceRuntimeResources,
    outbound: OutboundRegistry,
}

impl<D: NativeServiceDispatch> NativeServiceEngine<D> {
    pub fn new(dispatch: D, state_prefix: impl Into<String>, outbound: OutboundRegistry) -> Self {
        Self {
            dispatch: Arc::new(dispatch),
            resources: ServiceRuntimeResources {
                state: crate::state::ServiceStateStore::new(state_prefix),
                pubsub: crate::state::ServicePubSub::default(),
                batches: crate::state::ArrowBatchStore::new(),
            },
            outbound,
        }
    }
}

#[async_trait]
impl<D: NativeServiceDispatch> ServiceEngine for NativeServiceEngine<D> {
    fn engine_name(&self) -> &'static str {
        "native-rs"
    }

    fn bundle_sha256(&self) -> String {
        self.dispatch.source_sha256().to_owned()
    }

    fn service_spec(&self) -> ServiceSpec {
        self.dispatch.spec()
    }

    fn resources(&self) -> &ServiceRuntimeResources {
        &self.resources
    }

    async fn handle_http(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
    ) -> Result<RocHttpResponse, ServiceError> {
        self.dispatch
            .dispatch_http(handler, req, identity, &self.resources, &self.outbound)
            .await
    }

    async fn handle_sse_event(
        &self,
        handler: &str,
        event: SseEventInput,
        identity: &ServiceIdentity,
    ) -> Result<SseDirective, ServiceError> {
        self.dispatch
            .dispatch_sse(handler, event, identity, &self.resources, &self.outbound)
            .await
    }

    async fn handle_ws_connect(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
    ) -> Result<WsStepOutput, ServiceError> {
        self.dispatch
            .dispatch_ws_connect(handler, req, identity, &self.resources, &self.outbound)
            .await
    }

    async fn handle_ws_message(
        &self,
        handler: &str,
        event: WsEventInput,
        conn_state: ScriptValue,
        identity: &ServiceIdentity,
    ) -> Result<WsStepOutput, ServiceError> {
        self.dispatch
            .dispatch_ws_message(
                handler,
                event,
                conn_state,
                identity,
                &self.resources,
                &self.outbound,
            )
            .await
    }

    async fn handle_grpc(
        &self,
        handler: &str,
        method: &str,
        payload: serde_json::Value,
        identity: &ServiceIdentity,
    ) -> Result<GrpcDirective, ServiceError> {
        self.dispatch
            .dispatch_grpc(handler, method, payload, identity, &self.resources, &self.outbound)
            .await
    }

    async fn handle_flight(
        &self,
        op: FlightOp,
        identity: &ServiceIdentity,
    ) -> Result<FlightDirective, ServiceError> {
        self.dispatch
            .dispatch_flight(op, identity, &self.resources, &self.outbound)
            .await
    }
}
