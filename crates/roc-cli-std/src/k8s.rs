//! Safe (`#![forbid(unsafe_code)]`) Kubernetes manifest parsing, kubeconfig inspection, and
//! live Kubernetes API client (including dynamic CRDs, Server-Side Apply, Deployment readiness,
//! and Pod logs) backed by `kube` + `k8s-openapi` + `serde_yaml`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt as _;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{
    Api, AttachParams, DeleteParams, DynamicObject, GroupVersionKind, ListParams, LogParams, Patch,
    PatchParams, WatchEvent, WatchParams,
};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::discovery::ApiResource;
use kube::{Client, Config};
use serde::Deserialize as _;
use tokio::io::AsyncReadExt as _;

use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct K8sResourceMeta {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub namespace: String,
    pub labels: Vec<(String, String)>,
    pub annotations: Vec<(String, String)>,
    pub json_body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeContextInfo {
    pub current_context: String,
    pub cluster_name: String,
    pub server_url: String,
    pub namespace: String,
    pub user_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterInfo {
    pub git_version: String,
    pub major: String,
    pub minor: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct K8sApplyResult {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub namespace: String,
    pub dry_run: bool,
    pub resource_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentStatus {
    pub name: String,
    pub namespace: String,
    pub desired_replicas: i32,
    pub ready_replicas: i32,
    pub updated_replicas: i32,
    pub available_replicas: i32,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutStatus {
    pub name: String,
    pub namespace: String,
    pub desired_replicas: i32,
    pub ready_replicas: i32,
    pub updated_replicas: i32,
    pub available_replicas: i32,
    pub generation: i64,
    pub observed_generation: i64,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct K8sExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct K8sWatchEvent {
    pub event_type: String,
    pub kind: String,
    pub name: String,
    pub namespace: String,
    pub resource_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestDiff {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub namespace: String,
    pub status: String,
    pub summary: String,
}

fn split_api_version(api_version: &str) -> (String, String) {
    match api_version.split_once('/') {
        Some((g, v)) => (g.to_owned(), v.to_owned()),
        None => (String::new(), api_version.to_owned()),
    }
}

fn api_resource_for(api_version: &str, kind: &str) -> ApiResource {
    let (group, version) = split_api_version(api_version);
    let gvk = GroupVersionKind::gvk(&group, &version, kind);
    ApiResource::from_gvk(&gvk)
}

fn meta_from_value(val: &serde_json::Value) -> Result<K8sResourceMeta, String> {
    let api_version = val
        .get("apiVersion")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Kubernetes manifest missing `apiVersion`".to_owned())?
        .to_owned();
    let kind = val
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Kubernetes manifest missing `kind`".to_owned())?
        .to_owned();
    let metadata = val.get("metadata");
    let name = metadata
        .and_then(|m| m.get("name"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let namespace = metadata
        .and_then(|m| m.get("namespace"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let labels = extract_str_map(metadata.and_then(|m| m.get("labels")));
    let annotations = extract_str_map(metadata.and_then(|m| m.get("annotations")));
    let json_body = serde_json::to_string(val).unwrap_or_default();

    Ok(K8sResourceMeta {
        api_version,
        kind,
        name,
        namespace,
        labels,
        annotations,
        json_body,
    })
}

fn extract_str_map(val: Option<&serde_json::Value>) -> Vec<(String, String)> {
    let Some(obj) = val.and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    let ordered: BTreeMap<&str, String> = obj
        .iter()
        .map(|(k, v)| {
            let s = v
                .as_str()
                .map_or_else(|| v.to_string(), ToOwned::to_owned);
            (k.as_str(), s)
        })
        .collect();
    ordered
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

fn meta_from_dynamic(obj: &DynamicObject) -> K8sResourceMeta {
    let api_version = obj
        .types
        .as_ref()
        .map(|t| t.api_version.clone())
        .unwrap_or_default();
    let kind = obj
        .types
        .as_ref()
        .map(|t| t.kind.clone())
        .unwrap_or_default();
    let name = obj.metadata.name.clone().unwrap_or_default();
    let namespace = obj.metadata.namespace.clone().unwrap_or_default();
    let labels: Vec<(String, String)> = obj
        .metadata
        .labels
        .as_ref()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let annotations: Vec<(String, String)> = obj
        .metadata
        .annotations
        .as_ref()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let json_body = serde_json::to_string(obj).unwrap_or_default();
    K8sResourceMeta {
        api_version,
        kind,
        name,
        namespace,
        labels,
        annotations,
        json_body,
    }
}

async fn load_client(context: &str) -> Result<Client, String> {
    let cfg = if context.trim().is_empty() {
        Config::infer()
            .await
            .map_err(|e| format!("infer kubeconfig: {e}"))?
    } else if context.starts_with("http://") || context.starts_with("https://") {
        let uri: http::Uri = context
            .parse()
            .map_err(|e| format!("invalid k8s cluster URL `{context}`: {e}"))?;
        Config::new(uri)
    } else {
        let opts = KubeConfigOptions {
            context: Some(context.to_owned()),
            cluster: None,
            user: None,
        };
        Config::from_kubeconfig(&opts)
            .await
            .map_err(|e| format!("load kubeconfig context `{context}`: {e}"))?
    };
    Client::try_from(cfg).map_err(|e| format!("init Kubernetes client: {e}"))
}

/// Parse a multi-document Kubernetes YAML manifest into typed resource metadata records.
pub fn parse_manifest(yaml_src: String) -> Result<Vec<K8sResourceMeta>, String> {
    let mut out = Vec::new();
    for doc in serde_yaml::Deserializer::from_str(&yaml_src) {
        let val = serde_json::Value::deserialize(doc)
            .map_err(|e| format!("invalid Kubernetes YAML: {e}"))?;
        if val.is_null() {
            continue;
        }
        out.push(meta_from_value(&val)?);
    }
    if out.is_empty() {
        return Err("Kubernetes manifest contained 0 resources".to_owned());
    }
    Ok(out)
}

/// Inspect a kubeconfig file (or default `~/.kube/config` when `kubeconfig_path` is empty)
/// without making network calls.
pub fn current_context(kubeconfig_path: String) -> Result<KubeContextInfo, String> {
    let kc = if kubeconfig_path.trim().is_empty() {
        Kubeconfig::read().map_err(|e| format!("read default kubeconfig: {e}"))?
    } else {
        Kubeconfig::read_from(Path::new(&kubeconfig_path))
            .map_err(|e| format!("read kubeconfig `{kubeconfig_path}`: {e}"))?
    };
    let ctx_name = kc
        .current_context
        .clone()
        .ok_or_else(|| "kubeconfig has no `current-context` set".to_owned())?;
    let named_ctx = kc
        .contexts
        .iter()
        .find(|c| c.name == ctx_name)
        .and_then(|c| c.context.as_ref())
        .ok_or_else(|| format!("context `{ctx_name}` not found in kubeconfig"))?;
    let cluster_name = named_ctx.cluster.clone();
    let namespace = named_ctx
        .namespace
        .clone()
        .unwrap_or_else(|| "default".to_owned());
    let user_name = named_ctx.user.clone().unwrap_or_default();
    let server_url = kc
        .clusters
        .iter()
        .find(|c| c.name == cluster_name)
        .and_then(|c| c.cluster.as_ref())
        .and_then(|c| c.server.clone())
        .unwrap_or_default();

    Ok(KubeContextInfo {
        current_context: ctx_name,
        cluster_name,
        server_url,
        namespace,
        user_name,
    })
}

/// Query `/version` on the target Kubernetes cluster (`context` may be empty for default, a
/// kubeconfig context name, or an `http(s)://` API server URL).
pub fn cluster_version(context: String) -> Result<ClusterInfo, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let info = client
            .apiserver_version()
            .await
            .map_err(|e| format!("k8s /version failed: {e}"))?;
        Ok(ClusterInfo {
            git_version: info.git_version,
            major: info.major,
            minor: info.minor,
            platform: info.platform,
        })
    })
}

/// List core or CRD Kubernetes resources via the dynamic API (empty `namespace` lists cluster-wide).
pub fn list_resources(
    context: String,
    api_version: String,
    kind: String,
    namespace: String,
    label_selector: String,
) -> Result<Vec<K8sResourceMeta>, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ar = api_resource_for(&api_version, &kind);
        let api: Api<DynamicObject> = if namespace.trim().is_empty() {
            Api::all_with(client, &ar)
        } else {
            Api::namespaced_with(client, &namespace, &ar)
        };
        let mut lp = ListParams::default();
        if !label_selector.trim().is_empty() {
            lp = lp.labels(&label_selector);
        }
        let list = api
            .list(&lp)
            .await
            .map_err(|e| format!("k8s list {api_version}/{kind}: {e}"))?;
        Ok(list.items.iter().map(meta_from_dynamic).collect())
    })
}

/// Fetch a single core or CRD Kubernetes resource by name.
pub fn get_resource(
    context: String,
    api_version: String,
    kind: String,
    namespace: String,
    name: String,
) -> Result<K8sResourceMeta, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ar = api_resource_for(&api_version, &kind);
        let api: Api<DynamicObject> = if namespace.trim().is_empty() {
            Api::all_with(client, &ar)
        } else {
            Api::namespaced_with(client, &namespace, &ar)
        };
        let obj = api
            .get(&name)
            .await
            .map_err(|e| format!("k8s get {api_version}/{kind} `{name}`: {e}"))?;
        Ok(meta_from_dynamic(&obj))
    })
}

/// Server-Side Apply all YAML documents in `yaml_src` (supports core resources and CRDs such as
/// KEDA `ScaledObject`, with optional `dry_run`).
pub fn apply_manifest(
    context: String,
    yaml_src: String,
    field_manager: String,
    dry_run: bool,
) -> Result<Vec<K8sApplyResult>, String> {
    let parsed = parse_manifest(yaml_src)?;
    let manager = if field_manager.trim().is_empty() {
        "roc-ops".to_owned()
    } else {
        field_manager
    };

    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let mut results = Vec::with_capacity(parsed.len());
        let mut params = PatchParams::apply(&manager).force();
        if dry_run {
            params = params.dry_run();
        }
        for item in parsed {
            if item.name.is_empty() {
                return Err(format!(
                    "cannot apply {}/{} without `metadata.name`",
                    item.api_version, item.kind
                ));
            }
            let ar = api_resource_for(&item.api_version, &item.kind);
            let api: Api<DynamicObject> = if item.namespace.is_empty() {
                Api::all_with(client.clone(), &ar)
            } else {
                Api::namespaced_with(client.clone(), &item.namespace, &ar)
            };
            let body: serde_json::Value = serde_json::from_str(&item.json_body)
                .map_err(|e| format!("parse resource JSON: {e}"))?;
            let applied = api
                .patch(&item.name, &params, &Patch::Apply(&body))
                .await
                .map_err(|e| {
                    format!(
                        "k8s apply {}/{} `{}`: {e}",
                        item.api_version, item.kind, item.name
                    )
                })?;
            results.push(K8sApplyResult {
                api_version: item.api_version,
                kind: item.kind,
                name: item.name,
                namespace: item.namespace,
                dry_run,
                resource_version: applied.metadata.resource_version.unwrap_or_default(),
            });
        }
        Ok(results)
    })
}

/// Delete a single core or CRD Kubernetes resource by name.
pub fn delete_resource(
    context: String,
    api_version: String,
    kind: String,
    namespace: String,
    name: String,
) -> Result<String, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ar = api_resource_for(&api_version, &kind);
        let api: Api<DynamicObject> = if namespace.trim().is_empty() {
            Api::all_with(client, &ar)
        } else {
            Api::namespaced_with(client, &namespace, &ar)
        };
        api.delete(&name, &DeleteParams::default())
            .await
            .map_err(|e| format!("k8s delete {api_version}/{kind} `{name}`: {e}"))?;
        Ok(format!("deleted {api_version}/{kind} `{name}`"))
    })
}

/// Poll a Kubernetes `Deployment` until `readyReplicas >= desired` or `timeout_secs` expires.
pub fn wait_deployment_ready(
    context: String,
    namespace: String,
    name: String,
    timeout_secs: u64,
) -> Result<DeploymentStatus, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ns = if namespace.trim().is_empty() {
            "default".to_owned()
        } else {
            namespace
        };
        let api: Api<Deployment> = Api::namespaced(client, &ns);
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));

        loop {
            let dep = api
                .get(&name)
                .await
                .map_err(|e| format!("k8s get deployment `{ns}/{name}`: {e}"))?;
            let desired = dep.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let st = dep.status.unwrap_or_default();
            let ready_replicas = st.ready_replicas.unwrap_or(0);
            let updated_replicas = st.updated_replicas.unwrap_or(0);
            let available_replicas = st.available_replicas.unwrap_or(0);
            let ready = ready_replicas >= desired && updated_replicas >= desired;

            let status = DeploymentStatus {
                name: name.clone(),
                namespace: ns.clone(),
                desired_replicas: desired,
                ready_replicas,
                updated_replicas,
                available_replicas,
                ready,
            };
            if ready {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "deployment `{ns}/{name}` not ready after {timeout_secs}s (ready={ready_replicas}/{desired})"
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
}

/// Fetch trailing logs from a Pod (and optional container name).
pub fn pod_logs(
    context: String,
    namespace: String,
    pod_name: String,
    container: String,
    tail_lines: i64,
) -> Result<String, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ns = if namespace.trim().is_empty() {
            "default".to_owned()
        } else {
            namespace
        };
        let api: Api<Pod> = Api::namespaced(client, &ns);
        let mut lp = LogParams::default();
        if !container.trim().is_empty() {
            lp.container = Some(container);
        }
        if tail_lines > 0 {
            lp.tail_lines = Some(tail_lines);
        }
        api.logs(&pod_name, &lp)
            .await
            .map_err(|e| format!("k8s logs `{ns}/{pod_name}`: {e}"))
    })
}

fn default_ns(namespace: String) -> String {
    if namespace.trim().is_empty() {
        "default".to_owned()
    } else {
        namespace
    }
}

/// Inspect a `Deployment`'s rollout status (including `generation` vs `observedGeneration`).
pub fn rollout_status(
    context: String,
    namespace: String,
    name: String,
) -> Result<RolloutStatus, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ns = default_ns(namespace);
        let api: Api<Deployment> = Api::namespaced(client, &ns);
        let dep = api
            .get(&name)
            .await
            .map_err(|e| format!("k8s rollout_status `{ns}/{name}`: {e}"))?;
        let desired = dep.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
        let generation = dep.metadata.generation.unwrap_or(0);
        let st = dep.status.unwrap_or_default();
        let ready_replicas = st.ready_replicas.unwrap_or(0);
        let updated_replicas = st.updated_replicas.unwrap_or(0);
        let available_replicas = st.available_replicas.unwrap_or(0);
        let observed_generation = st.observed_generation.unwrap_or(0);
        let ready = observed_generation >= generation
            && updated_replicas >= desired
            && ready_replicas >= desired
            && available_replicas >= desired;
        Ok(RolloutStatus {
            name,
            namespace: ns,
            desired_replicas: desired,
            ready_replicas,
            updated_replicas,
            available_replicas,
            generation,
            observed_generation,
            ready,
        })
    })
}

/// Trigger a rolling restart of a `Deployment` by patching
/// `spec.template.metadata.annotations["kubectl.kubernetes.io/restartedAt"]`.
pub fn rollout_restart(
    context: String,
    namespace: String,
    name: String,
) -> Result<String, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ns = default_ns(namespace);
        let api: Api<Deployment> = Api::namespaced(client, &ns);
        let epoch_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let stamp = format!("epoch-{epoch_secs}");
        let patch_body = serde_json::json!({
            "spec": {
                "template": {
                    "metadata": {
                        "annotations": {
                            "kubectl.kubernetes.io/restartedAt": stamp
                        }
                    }
                }
            }
        });
        api.patch(
            &name,
            &PatchParams::apply("roc-ops-std"),
            &Patch::Merge(&patch_body),
        )
        .await
        .map_err(|e| format!("k8s rollout_restart `{ns}/{name}`: {e}"))?;
        Ok(format!("restarted deployment `{ns}/{name}` at {stamp}"))
    })
}

/// Scale a Kubernetes `Deployment` to `replicas`.
pub fn scale_deployment(
    context: String,
    namespace: String,
    name: String,
    replicas: i32,
) -> Result<DeploymentStatus, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ns = default_ns(namespace);
        let api: Api<Deployment> = Api::namespaced(client, &ns);
        let patch_body = serde_json::json!({ "spec": { "replicas": replicas } });
        let dep = api
            .patch(
                &name,
                &PatchParams::apply("roc-ops-std"),
                &Patch::Merge(&patch_body),
            )
            .await
            .map_err(|e| format!("k8s scale `{ns}/{name}` to {replicas}: {e}"))?;
        let desired = dep.spec.as_ref().and_then(|s| s.replicas).unwrap_or(replicas);
        let st = dep.status.unwrap_or_default();
        let ready_replicas = st.ready_replicas.unwrap_or(0);
        let updated_replicas = st.updated_replicas.unwrap_or(0);
        let available_replicas = st.available_replicas.unwrap_or(0);
        Ok(DeploymentStatus {
            name,
            namespace: ns,
            desired_replicas: desired,
            ready_replicas,
            updated_replicas,
            available_replicas,
            ready: ready_replicas >= desired && updated_replicas >= desired,
        })
    })
}

/// Execute a non-interactive command inside a running Pod container over the Kubernetes exec
/// WebSocket subresource and capture stdout, stderr, and completion status.
pub fn pod_exec(
    context: String,
    namespace: String,
    pod_name: String,
    container: String,
    command: Vec<String>,
) -> Result<K8sExecOutput, String> {
    if command.is_empty() {
        return Err("k8s pod_exec requires at least one command argument".to_owned());
    }
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ns = default_ns(namespace);
        let api: Api<Pod> = Api::namespaced(client, &ns);
        let mut ap = AttachParams::default()
            .stdin(false)
            .stdout(true)
            .stderr(true)
            .tty(false);
        if !container.trim().is_empty() {
            ap = ap.container(container);
        }
        let mut attached = api
            .exec(&pod_name, command, &ap)
            .await
            .map_err(|e| format!("k8s exec `{ns}/{pod_name}`: {e}"))?;

        let mut stdout_buf = Vec::new();
        if let Some(mut out) = attached.stdout() {
            out.read_to_end(&mut stdout_buf)
                .await
                .map_err(|e| format!("k8s exec read stdout: {e}"))?;
        }
        let mut stderr_buf = Vec::new();
        if let Some(mut err) = attached.stderr() {
            err.read_to_end(&mut stderr_buf)
                .await
                .map_err(|e| format!("k8s exec read stderr: {e}"))?;
        }
        let status = match attached.take_status() {
            Some(status_fut) => status_fut
                .await
                .and_then(|s| s.status)
                .unwrap_or_else(|| "Success".to_owned()),
            None => "Success".to_owned(),
        };
        let _ = attached.join().await;
        Ok(K8sExecOutput {
            stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
            status,
        })
    })
}

/// Watch Kubernetes API events for any core or CRD resource up to `max_events` or `timeout_ms`.
pub fn watch_events(
    context: String,
    api_version: String,
    kind: String,
    namespace: String,
    max_events: u64,
    timeout_ms: u64,
) -> Result<Vec<K8sWatchEvent>, String> {
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let ar = api_resource_for(&api_version, &kind);
        let api: Api<DynamicObject> = if namespace.trim().is_empty() {
            Api::all_with(client, &ar)
        } else {
            Api::namespaced_with(client, &namespace, &ar)
        };
        let timeout_secs = u32::try_from((timeout_ms / 1000).clamp(1, 300)).unwrap_or(5);
        let wp = WatchParams::default().timeout(timeout_secs);
        let mut stream = api
            .watch(&wp, "")
            .await
            .map_err(|e| format!("k8s watch {api_version}/{kind}: {e}"))?
            .boxed();

        let cap = usize::try_from(max_events.max(1)).unwrap_or(16);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms.max(100));
        let mut out = Vec::new();

        while out.len() < cap {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, stream.next()).await {
                Ok(Some(Ok(ev))) => {
                    let (ev_type, obj) = match ev {
                        WatchEvent::Added(o) => ("ADDED", o),
                        WatchEvent::Modified(o) => ("MODIFIED", o),
                        WatchEvent::Deleted(o) => ("DELETED", o),
                        WatchEvent::Bookmark(_) => continue,
                        WatchEvent::Error(e) => {
                            return Err(format!("k8s watch error: {e}"));
                        }
                    };
                    out.push(K8sWatchEvent {
                        event_type: ev_type.to_owned(),
                        kind: kind.clone(),
                        name: obj.metadata.name.unwrap_or_default(),
                        namespace: obj.metadata.namespace.unwrap_or_default(),
                        resource_version: obj.metadata.resource_version.unwrap_or_default(),
                    });
                }
                Ok(Some(Err(e))) => return Err(format!("k8s watch stream error: {e}")),
                Ok(None) | Err(_) => break,
            }
        }
        Ok(out)
    })
}

fn strip_volatile_metadata(val: &mut serde_json::Value) {
    if let Some(obj) = val.as_object_mut() {
        obj.remove("status");
        if let Some(meta) = obj.get_mut("metadata").and_then(serde_json::Value::as_object_mut) {
            for k in [
                "resourceVersion",
                "uid",
                "generation",
                "creationTimestamp",
                "managedFields",
            ] {
                meta.remove(k);
            }
        }
    }
}

/// Server-Side Apply dry-run diff of a multi-document YAML manifest against live cluster state.
pub fn diff_manifest(context: String, yaml_text: String) -> Result<Vec<ManifestDiff>, String> {
    let parsed = parse_manifest(yaml_text)?;
    runtime().block_on(async move {
        let client = load_client(&context).await?;
        let dry_params = PatchParams::apply("roc-ops-std").force().dry_run();
        let mut diffs = Vec::with_capacity(parsed.len());

        for item in parsed {
            if item.name.is_empty() {
                return Err(format!(
                    "cannot diff {}/{} without `metadata.name`",
                    item.api_version, item.kind
                ));
            }
            let ar = api_resource_for(&item.api_version, &item.kind);
            let api: Api<DynamicObject> = if item.namespace.is_empty() {
                Api::all_with(client.clone(), &ar)
            } else {
                Api::namespaced_with(client.clone(), &item.namespace, &ar)
            };
            let desired_body: serde_json::Value = serde_json::from_str(&item.json_body)
                .map_err(|e| format!("parse resource JSON: {e}"))?;

            let existing = api.get_opt(&item.name).await.map_err(|e| {
                format!(
                    "k8s diff get {}/{} `{}`: {e}",
                    item.api_version, item.kind, item.name
                )
            })?;
            let dry_applied = api
                .patch(&item.name, &dry_params, &Patch::Apply(&desired_body))
                .await
                .map_err(|e| {
                    format!(
                        "k8s diff dry-run {}/{} `{}`: {e}",
                        item.api_version, item.kind, item.name
                    )
                })?;

            let (status, summary) = match existing {
                None => (
                    "created".to_owned(),
                    format!("+ {}/{} `{}` would be created", item.api_version, item.kind, item.name),
                ),
                Some(live_obj) => {
                    let mut live_val = serde_json::to_value(&live_obj).unwrap_or_default();
                    let mut dry_val = serde_json::to_value(&dry_applied).unwrap_or_default();
                    strip_volatile_metadata(&mut live_val);
                    strip_volatile_metadata(&mut dry_val);
                    if live_val == dry_val {
                        ("unchanged".to_owned(), format!("= {}/{} `{}` unchanged", item.api_version, item.kind, item.name))
                    } else {
                        let changed_keys: Vec<String> = dry_val
                            .as_object()
                            .map(|m| {
                                m.iter()
                                    .filter(|(k, v)| live_val.get(k.as_str()) != Some(*v))
                                    .map(|(k, _)| k.clone())
                                    .collect()
                            })
                            .unwrap_or_default();
                        (
                            "changed".to_owned(),
                            format!(
                                "~ {}/{} `{}` modified sections: [{}]",
                                item.api_version,
                                item.kind,
                                item.name,
                                changed_keys.join(", ")
                            ),
                        )
                    }
                }
            };

            diffs.push(ManifestDiff {
                api_version: item.api_version,
                kind: item.kind,
                name: item.name,
                namespace: item.namespace,
                status,
                summary,
            });
        }
        Ok(diffs)
    })
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("read manifest dir `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_yaml_files(&path, out)?;
        } else if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            let is_yaml = path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
            });
            let is_kustomization = name.eq_ignore_ascii_case("kustomization.yaml")
                || name.eq_ignore_ascii_case("kustomization.yml");
            if is_yaml && !is_kustomization {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// Recursively parse all Kubernetes `.yaml`/`.yml` manifests under `dir_path` (skipping
/// `kustomization.yaml`).
pub fn parse_manifest_dir(dir_path: String) -> Result<Vec<K8sResourceMeta>, String> {
    let mut files = Vec::new();
    collect_yaml_files(Path::new(&dir_path), &mut files)?;
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let raw = std::fs::read_to_string(&file)
            .map_err(|e| format!("read manifest `{}`: {e}", file.display()))?;
        let parsed = parse_manifest(raw)
            .map_err(|e| format!("manifest `{}`: {e}", file.display()))?;
        out.extend(parsed);
    }
    Ok(out)
}
