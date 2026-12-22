//! Sandboxed WebAssembly (`--engine=wasm`) `ServiceEngine` running genuine `wasm32-wasip2`
//! Components inside Wasmtime with fuel caps, `ResourceLimiter` RAM isolation, durable
//! capability effect bridging, and zero-downtime hot-swapping (single- or multi-slice).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use roc_forge_hir::ProjectConfig;
use roc_forge_script::{ScriptContext, ScriptValue};
use roc_forge_wasm::{
    CompiledServiceWasm, ServiceSourceBundle, WasmServiceRequest, WasmServiceStep,
    compile_service_wasm_component, decode_script_value_wire, encode_script_value_wire,
};

use crate::engine::{ServiceEngine, build_service_host_registry};
use crate::outbound::OutboundRegistry;
use crate::spec::{
    FlightDirective, FlightOp, GrpcDirective, HttpRequestData, RocHttpResponse, ServiceError,
    ServiceIdentity, ServiceSpec, SseDirective, SseEventInput, WsEventInput, WsStepOutput,
};
use crate::state::ServiceRuntimeResources;

/// Configuration for [`WasmServiceEngine`].
#[derive(Debug, Clone)]
pub struct WasmServiceConfig {
    pub state_prefix: String,
    pub outbound: OutboundRegistry,
    pub wasm_fuel: u64,
    pub max_linear_mem_bytes: usize,
    pub max_eval_steps: u64,
    pub max_effect_hops: usize,
}

impl Default for WasmServiceConfig {
    fn default() -> Self {
        Self {
            state_prefix: String::new(),
            outbound: OutboundRegistry::default(),
            wasm_fuel: 250_000_000,
            max_linear_mem_bytes: 64 * 1024 * 1024,
            max_eval_steps: 2_000_000,
            max_effect_hops: 32,
        }
    }
}

/// Wasmtime-sandboxed `ServiceEngine` executing a self-contained `wasm32-wasip2` pure-Roc service.
pub struct WasmServiceEngine {
    compiled: Arc<CompiledServiceWasm>,
    spec: ServiceSpec,
    config: WasmServiceConfig,
    resources: ServiceRuntimeResources,
}

impl WasmServiceEngine {
    /// Compiles a pure-Roc source string to a genuine `wasm32-wasip2` Component and loads it.
    pub fn compile_from_source(
        module_name: impl Into<String>,
        source: &str,
        project_config: &ProjectConfig,
        config: WasmServiceConfig,
    ) -> Result<Self, ServiceError> {
        let bundle = ServiceSourceBundle::from_source(
            module_name,
            source,
            BTreeMap::new(),
            project_config,
        )?;
        let artifact = compile_service_wasm_component(&bundle)?;
        Self::from_wasm_bytes(&artifact.bytes, config)
    }

    /// Loads a precompiled self-contained `.wasm` service component from disk.
    pub fn from_wasm_file(
        path: impl AsRef<Path>,
        config: WasmServiceConfig,
    ) -> Result<Self, ServiceError> {
        let bytes = fs::read(path.as_ref()).map_err(|e| {
            ServiceError::Io(format!("failed reading WASM file {}: {e}", path.as_ref().display()))
        })?;
        Self::from_wasm_bytes(&bytes, config)
    }

    /// Validates, JIT-compiles, and initializes a `.wasm` service component from bytes.
    pub fn from_wasm_bytes(
        wasm_bytes: &[u8],
        config: WasmServiceConfig,
    ) -> Result<Self, ServiceError> {
        let compiled = Arc::new(CompiledServiceWasm::from_bytes(wasm_bytes)?);
        let init_req = WasmServiceRequest {
            bundle: compiled.bundle.clone(),
            fn_name: None,
            args_json: Vec::new(),
            effect_results: Vec::new(),
            max_steps: config.max_eval_steps,
            max_memory_bytes: config.max_linear_mem_bytes,
        };
        let step = compiled.run_step(&init_req, config.wasm_fuel, config.max_linear_mem_bytes)?;
        let spec_sv = match step {
            WasmServiceStep::Done { value_json } => decode_script_value_wire(&value_json),
            WasmServiceStep::Error { message } => {
                return Err(ServiceError::InvalidSpec(format!(
                    "WASM service spec evaluation failed: {message}"
                )));
            }
            WasmServiceStep::NeedEffect { module, function, .. } => {
                return Err(ServiceError::InvalidSpec(format!(
                    "`service` spec must be pure (attempted {module}.{function})"
                )));
            }
        };
        let spec = ServiceSpec::from_script_value(&spec_sv)?;
        let resources = ServiceRuntimeResources {
            state: crate::state::ServiceStateStore::new(&config.state_prefix),
            pubsub: crate::state::ServicePubSub::default(),
            batches: crate::state::ArrowBatchStore::new(),
        };
        Ok(Self {
            compiled,
            spec,
            config,
            resources,
        })
    }

    async fn invoke_wasm_fn(
        &self,
        fn_name: String,
        args: Vec<ScriptValue>,
        identity: ServiceIdentity,
    ) -> Result<ScriptValue, ServiceError> {
        let compiled = Arc::clone(&self.compiled);
        let resources = self.resources.clone();
        let outbound = self.config.outbound.clone();
        let wasm_fuel = self.config.wasm_fuel;
        let max_mem = self.config.max_linear_mem_bytes;
        let max_steps = self.config.max_eval_steps;
        let max_hops = self.config.max_effect_hops;
        let rt_handle = tokio::runtime::Handle::current();

        tokio::task::spawn_blocking(move || {
            let host = build_service_host_registry(&resources, &outbound, &identity, &rt_handle);
            let ctx = ScriptContext {
                principal_id: identity.principal.clone(),
                tenant_id: identity.tenant_id.clone(),
                trace_id: identity.traceparent.clone(),
                ..ScriptContext::default()
            };
            let encoded_args: Vec<serde_json::Value> =
                args.iter().map(encode_script_value_wire).collect();
            let mut effect_results: Vec<serde_json::Value> = Vec::new();

            for _ in 0..=max_hops {
                let req = WasmServiceRequest {
                    bundle: compiled.bundle.clone(),
                    fn_name: Some(fn_name.clone()),
                    args_json: encoded_args.clone(),
                    effect_results: effect_results.clone(),
                    max_steps,
                    max_memory_bytes: max_mem,
                };
                match compiled.run_step(&req, wasm_fuel, max_mem)? {
                    WasmServiceStep::Done { value_json } => {
                        return Ok(decode_script_value_wire(&value_json));
                    }
                    WasmServiceStep::Error { message } => {
                        return Err(ServiceError::HandlerError(message));
                    }
                    WasmServiceStep::NeedEffect {
                        module,
                        function,
                        args_json,
                        ..
                    } => {
                        let eff_args: Vec<ScriptValue> =
                            args_json.iter().map(decode_script_value_wire).collect();
                        let eff_out = host.invoke(&ctx, &module, &function, &eff_args)?;
                        effect_results.push(encode_script_value_wire(&eff_out));
                    }
                }
            }
            Err(ServiceError::HandlerError(format!(
                "WASM handler `{fn_name}` exceeded max capability effect hops ({max_hops})"
            )))
        })
        .await
        .map_err(|e| ServiceError::HandlerError(format!("wasm worker join error: {e}")))?
    }
}

#[async_trait]
impl ServiceEngine for WasmServiceEngine {
    fn engine_name(&self) -> &'static str {
        "wasm"
    }

    fn bundle_sha256(&self) -> String {
        self.compiled.sha256.clone()
    }

    fn service_spec(&self) -> ServiceSpec {
        self.spec.clone()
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
            .invoke_wasm_fn(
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
            .invoke_wasm_fn(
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
            .invoke_wasm_fn(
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
            .invoke_wasm_fn(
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
            .invoke_wasm_fn(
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
        let spec = self.spec.flight.clone();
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
                rec.insert(Arc::from("batch_handle"), ScriptValue::U64(batch_handle));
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
            .invoke_wasm_fn(
                fn_name,
                vec![arg, identity.to_script_value()],
                identity.clone(),
            )
            .await?;
        FlightDirective::from_script_value(&val)
    }
}
