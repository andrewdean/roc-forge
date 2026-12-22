//! Native Rust microservice crate generator (`--target=rs-service`) for pure-Roc services.
//!
//! Emits a complete, ephemeral `#![forbid(unsafe_code)]` Rust crate wiring any pure-Roc
//! service directly into `roc-forge-serve` (`NativeServiceEngine` / `RocServiceHost`),
//! optionally compiling typed sibling `.roc` modules via `roc-forge-codegen --emit=rs`,
//! so Roc authors get a single static native binary without ever writing or editing Rust.

use std::collections::BTreeMap;
use std::path::Path;

use roc_forge_hir::{ProjectConfig, to_snake_case};

/// Generated files for a standalone `#![forbid(unsafe_code)]` native Rust service crate.
#[derive(Debug, Clone)]
pub struct NativeServiceCratePlan {
    pub crate_name: String,
    pub cargo_toml: String,
    pub main_rs: String,
}

/// Generates a self-contained `#![forbid(unsafe_code)]` native Rust microservice crate
/// backed by `roc-forge-serve` (HTTP/HTML/SSE/WS/gRPC/Arrow Flight + `Async.all!` outbound).
pub fn emit_native_service_crate(
    service_name: &str,
    entry_module_name: &str,
    entry_roc_source: &str,
    sibling_roc_sources: &BTreeMap<String, String>,
    source_sha256: &str,
    config: &ProjectConfig,
    roc_forge_serve_path: &Path,
) -> NativeServiceCratePlan {
    let crate_name = format!("roc_svc_{}", to_snake_case(service_name));
    let serve_dir = roc_forge_serve_path.display().to_string();
    let hir_dir = roc_forge_serve_path
        .parent()
        .map_or_else(|| roc_forge_serve_path.to_path_buf(), |p| p.join("roc-forge-hir"));
    let script_dir = roc_forge_serve_path
        .parent()
        .map_or_else(|| roc_forge_serve_path.to_path_buf(), |p| p.join("roc-forge-script"));
    let eval_dir = roc_forge_serve_path
        .parent()
        .map_or_else(|| roc_forge_serve_path.to_path_buf(), |p| p.join("roc-forge-eval"));

    let cargo_toml = format!(
        r#"[workspace]

[package]
name = "{crate_name}"
version = "0.1.0"
edition = "2024"

[dependencies]
async-trait = "0.1"
axum = {{ version = "0.8", features = ["ws"] }}
roc-forge-eval = {{ path = {eval:?} }}
roc-forge-hir = {{ path = {hir:?} }}
roc-forge-script = {{ path = {script:?} }}
roc-forge-serve = {{ path = {serve:?} }}
serde_json = "1"
tokio = {{ version = "1.44", features = ["full"] }}
tokio-stream = {{ version = "0.1", features = ["net", "sync"] }}
tonic = "0.14"
"#,
        eval = eval_dir.display().to_string(),
        hir = hir_dir.display().to_string(),
        script = script_dir.display().to_string(),
        serve = serve_dir,
    );

    let mut siblings_init = String::new();
    for (k, v) in sibling_roc_sources {
        siblings_init.push_str(&format!("    map.insert({k:?}.to_owned(), {v:?}.to_owned());\n"));
    }

    let main_rs = format!(
        r#"#![forbid(unsafe_code)]
//! Auto-generated native Rust microservice binary produced by `roc-forge build-service --target=rs`.
//! Do not edit by hand — regenerate from your pure-Roc service source.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::sync::Arc;

use async_trait::async_trait;
use roc_forge_eval::{{Evaluator, ModuleLoader}};
use roc_forge_hir::{{HtmlEmitConfig, Int64Mode, ProjectConfig}};
use roc_forge_script::{{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptError,
    ScriptPipeline, ScriptValue,
}};
use roc_forge_serve::{{
    DevOpenAuthHook, FlightDirective, FlightOp, GrpcDirective, HttpRequestData,
    NativeServiceDispatch, NativeServiceEngine, OutboundRegistry, OutboundServiceConfig,
    RocHttpResponse, RocServiceHost, ServiceError, ServiceIdentity, ServiceRuntimeResources,
    ServiceSpec, SseDirective, SseEventInput, WsEventInput, WsStepOutput,
    build_service_host_registry,
}};
use tokio::net::TcpListener;

const ENTRY_MODULE: &str = {entry_module_name:?};
const ENTRY_SOURCE: &str = {entry_roc_source:?};
const SOURCE_SHA256: &str = {source_sha256:?};
const KEY_ATTR: &str = {key_attr:?};
const HYPERMEDIA_PREFIX: &str = {hm_prefix:?};

struct EmbeddedLoader(BTreeMap<String, String>);

impl ModuleLoader for EmbeddedLoader {{
    fn load_source(&self, import_path: &str) -> Result<String, ScriptError> {{
        let cleaned = import_path
            .trim_start_matches("./")
            .trim_end_matches(".js")
            .trim_end_matches(".ts")
            .trim_end_matches(".roc");
        self.0
            .get(cleaned)
            .cloned()
            .ok_or_else(|| ScriptError::UndefinedSymbol {{
                name: format!("embedded sibling module `{{cleaned}}`"),
            }})
    }}
}}

struct GeneratedNativeDispatch {{
    pipeline: Arc<ScriptPipeline<Authorized>>,
    loader: Arc<EmbeddedLoader>,
    spec: ServiceSpec,
    project_config: ProjectConfig,
}}

impl GeneratedNativeDispatch {{
    fn init() -> Result<Self, ServiceError> {{
        let mut map = BTreeMap::new();
{siblings_init}        let loader = Arc::new(EmbeddedLoader(map));
        let mut project_config = ProjectConfig::default();
        project_config.html = HtmlEmitConfig {{
            key_attr: KEY_ATTR.to_owned(),
            hypermedia_prefix: HYPERMEDIA_PREFIX.to_owned(),
        }};
        let pipeline = ScriptPipeline::from_source(ENTRY_MODULE, ENTRY_SOURCE)
            .verify(&project_config, Int64Mode::Number)?
            .authorize(CapabilityProfile::Unrestricted)?;
        let host = HostRegistry::empty();
        let ctx = ScriptContext::default();
        let mut eval = Evaluator::new(&host, &ctx, EvalBudget::cli_default())
            .with_project_config(project_config.clone())
            .with_module_loader(loader.as_ref());
        let env = eval.load_module(&pipeline)?;
        let spec_sv = env
            .get("service")
            .ok_or_else(|| ServiceError::InvalidSpec("missing `service` binding".to_owned()))?
            .to_script_value()?;
        let spec = ServiceSpec::from_script_value(&spec_sv)?;
        Ok(Self {{
            pipeline: Arc::new(pipeline),
            loader,
            spec,
            project_config,
        }})
    }}

    async fn call(
        &self,
        fn_name: String,
        args: Vec<ScriptValue>,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<ScriptValue, ServiceError> {{
        let pipeline = Arc::clone(&self.pipeline);
        let loader = Arc::clone(&self.loader);
        let cfg = self.project_config.clone();
        let res = resources.clone();
        let out = outbound.clone();
        let id = identity.clone();
        let rt = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {{
            let host = build_service_host_registry(&res, &out, &id, &rt);
            let ctx = ScriptContext {{
                principal_id: id.principal.clone(),
                tenant_id: id.tenant_id.clone(),
                trace_id: id.traceparent.clone(),
                ..ScriptContext::default()
            }};
            let mut eval = Evaluator::new(&host, &ctx, EvalBudget::cli_default())
                .with_project_config(cfg)
                .with_module_loader(loader.as_ref());
            let env = eval.load_module(&pipeline)?;
            let outcome = eval.call_function(&env, &fn_name, &args)?;
            Ok(outcome.value)
        }})
        .await
        .map_err(|e| ServiceError::HandlerError(format!("native worker join error: {{e}}")))?
    }}
}}

#[async_trait]
impl NativeServiceDispatch for GeneratedNativeDispatch {{
    fn spec(&self) -> ServiceSpec {{
        self.spec.clone()
    }}

    fn source_sha256(&self) -> &'static str {{
        SOURCE_SHA256
    }}

    async fn dispatch_http(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<RocHttpResponse, ServiceError> {{
        let val = self
            .call(
                handler.to_owned(),
                vec![req.to_script_value(), identity.to_script_value()],
                identity,
                resources,
                outbound,
            )
            .await?;
        RocHttpResponse::from_script_value(&val)
    }}

    async fn dispatch_sse(
        &self,
        handler: &str,
        event: SseEventInput,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<SseDirective, ServiceError> {{
        let val = self
            .call(
                handler.to_owned(),
                vec![event.to_script_value(), identity.to_script_value()],
                identity,
                resources,
                outbound,
            )
            .await?;
        SseDirective::from_script_value(&val)
    }}

    async fn dispatch_ws_connect(
        &self,
        handler: &str,
        req: HttpRequestData,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<WsStepOutput, ServiceError> {{
        let val = self
            .call(
                handler.to_owned(),
                vec![req.to_script_value(), identity.to_script_value()],
                identity,
                resources,
                outbound,
            )
            .await?;
        WsStepOutput::from_script_value(&val)
    }}

    async fn dispatch_ws_message(
        &self,
        handler: &str,
        event: WsEventInput,
        conn_state: ScriptValue,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<WsStepOutput, ServiceError> {{
        let val = self
            .call(
                handler.to_owned(),
                vec![event.to_script_value(), conn_state, identity.to_script_value()],
                identity,
                resources,
                outbound,
            )
            .await?;
        WsStepOutput::from_script_value(&val)
    }}

    async fn dispatch_grpc(
        &self,
        handler: &str,
        method: &str,
        payload: serde_json::Value,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<GrpcDirective, ServiceError> {{
        let val = self
            .call(
                handler.to_owned(),
                vec![
                    ScriptValue::str(method),
                    ScriptValue::from_json(&payload),
                    identity.to_script_value(),
                ],
                identity,
                resources,
                outbound,
            )
            .await?;
        GrpcDirective::from_script_value(&val)
    }}

    async fn dispatch_flight(
        &self,
        op: FlightOp,
        identity: &ServiceIdentity,
        resources: &ServiceRuntimeResources,
        outbound: &OutboundRegistry,
    ) -> Result<FlightDirective, ServiceError> {{
        let (fn_name, arg) = match op {{
            FlightOp::GetFlightInfo {{ path, cmd }} => {{
                let mut rec = BTreeMap::new();
                rec.insert(
                    Arc::from("path"),
                    ScriptValue::list(path.into_iter().map(ScriptValue::str).collect()),
                );
                rec.insert(Arc::from("cmd"), ScriptValue::str(cmd));
                (
                    self.spec.flight.get_flight_info.clone().unwrap_or_else(|| "flight_get_info".to_owned()),
                    ScriptValue::record(rec),
                )
            }}
            FlightOp::DoGet {{ ticket_json }} => (
                self.spec.flight.do_get.clone().unwrap_or_else(|| "flight_do_get".to_owned()),
                ScriptValue::from_json(&ticket_json),
            ),
            FlightOp::DoPut {{ path, batch_handle }} => {{
                let mut rec = BTreeMap::new();
                rec.insert(
                    Arc::from("path"),
                    ScriptValue::list(path.into_iter().map(ScriptValue::str).collect()),
                );
                rec.insert(Arc::from("batch_handle"), ScriptValue::U64(batch_handle));
                (
                    self.spec.flight.do_put.clone().unwrap_or_else(|| "flight_do_put".to_owned()),
                    ScriptValue::record(rec),
                )
            }}
            FlightOp::DoAction {{ action_type, body_json }} => {{
                let mut rec = BTreeMap::new();
                rec.insert(Arc::from("action_type"), ScriptValue::str(action_type));
                rec.insert(Arc::from("body"), ScriptValue::from_json(&body_json));
                (
                    self.spec.flight.do_action.clone().unwrap_or_else(|| "flight_do_action".to_owned()),
                    ScriptValue::record(rec),
                )
            }}
        }};
        let val = self
            .call(fn_name, vec![arg, identity.to_script_value()], identity, resources, outbound)
            .await?;
        FlightDirective::from_script_value(&val)
    }}
}}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {{
    let port: u16 = env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3050);
    let flight_port: Option<u16> = env::var("FLIGHT_PORT")
        .ok()
        .and_then(|s| s.parse().ok());
    let outbound_configs: Vec<OutboundServiceConfig> = env::var("OUTBOUND_CONFIG")
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    let dispatch = GeneratedNativeDispatch::init()?;
    let engine = Arc::new(NativeServiceEngine::new(
        dispatch,
        String::new(),
        OutboundRegistry::new(outbound_configs),
    ));
    let host = RocServiceHost::new(engine, Arc::new(DevOpenAuthHook));

    if let Some(fp) = flight_port {{
        let flight_listener = TcpListener::bind(("0.0.0.0", fp)).await?;
        let flight_svc = host.arrow_flight_service();
        let incoming = tokio_stream::wrappers::TcpListenerStream::new(flight_listener);
        eprintln!("[{{}}] Arrow Flight listening on 0.0.0.0:{{fp}}", ENTRY_MODULE);
        tokio::spawn(async move {{
            let _ = tonic::transport::Server::builder()
                .add_service(flight_svc)
                .serve_with_incoming(incoming)
                .await;
        }});
    }}

    let addr = format!("0.0.0.0:{{port}}");
    let listener = TcpListener::bind(&addr).await?;
    eprintln!("[{{}}] native-rs HTTP/SSE/WS/gRPC listening on {{addr}}", ENTRY_MODULE);
    axum::serve(listener, host.into_axum_router()).await?;
    Ok(())
}}
"#,
        key_attr = config.html.key_attr,
        hm_prefix = config.html.hypermedia_prefix,
    );

    NativeServiceCratePlan {
        crate_name,
        cargo_toml,
        main_rs,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use roc_forge_hir::ProjectConfig;

    use super::emit_native_service_crate;

    #[test]
    fn emits_forbid_unsafe_native_service_crate() {
        let plan = emit_native_service_crate(
            "signal-watch",
            "SignalWatch",
            "module [service]\nservice = { name: \"signal_watch\", routes: [] }\n",
            &BTreeMap::new(),
            "abc123",
            &ProjectConfig::default(),
            Path::new("/tmp/roc-forge-serve"),
        );
        assert_eq!(plan.crate_name, "roc_svc_signal_watch");
        assert!(plan.cargo_toml.contains("roc-forge-serve"));
        assert!(plan.main_rs.starts_with("#![forbid(unsafe_code)]"));
        assert!(plan.main_rs.contains("NativeServiceEngine::new"));
        assert!(plan.main_rs.contains("arrow_flight_service"));
    }
}
