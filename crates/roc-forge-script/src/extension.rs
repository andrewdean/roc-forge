//! Opt-in `ScriptExtension` trait and canonical NDJSON stdio plugin wire protocol.
//!
//! Zero OS-specific dependencies (`wasm32-unknown-unknown` clean). Extensions are NEVER
//! loaded implicitly — callers opt in either in-process via [`crate::HostRegistry::install_extension`]
//! or out-of-process via `roc-forge run --ext=<name>` / `roc-forge.toml` `[extensions]`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::ScriptError;
use crate::host::{HostRegistry, ScriptContext};
use crate::value::ScriptValue;

/// Lossless JSON wire representation of [`ScriptValue`] preserving `Tag` (`Ok`/`Err`),
/// `Tuple`, `Record`, `List`, `Bytes`, `Unit`, and numeric types across NDJSON extension calls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum WireValue {
    Unit,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<WireValue>),
    Tuple(Vec<WireValue>),
    Record(BTreeMap<String, WireValue>),
    Tag { name: String, payload: Vec<WireValue> },
    Nominal { type_name: String, inner: Box<WireValue> },
}

impl WireValue {
    /// Converts a [`ScriptValue`] into its lossless [`WireValue`] wire encoding.
    pub fn from_script_value(sv: &ScriptValue) -> Self {
        match sv {
            ScriptValue::Unit => Self::Unit,
            ScriptValue::Bool(b) => Self::Bool(*b),
            ScriptValue::I64(n) => Self::I64(*n),
            ScriptValue::U64(n) => Self::U64(*n),
            ScriptValue::F64(n) => Self::F64(*n),
            ScriptValue::Str(s) => Self::Str(s.to_string()),
            ScriptValue::Bytes(b) => Self::Bytes(b.to_vec()),
            ScriptValue::List(items) => {
                Self::List(items.iter().map(Self::from_script_value).collect())
            }
            ScriptValue::Tuple(items) => {
                Self::Tuple(items.iter().map(Self::from_script_value).collect())
            }
            ScriptValue::Record(map) => Self::Record(
                map.iter()
                    .map(|(k, v)| (k.to_string(), Self::from_script_value(v)))
                    .collect(),
            ),
            ScriptValue::Tag { name, payload } => Self::Tag {
                name: name.to_string(),
                payload: payload.iter().map(Self::from_script_value).collect(),
            },
            ScriptValue::Nominal { type_name, inner } => Self::Nominal {
                type_name: type_name.to_string(),
                inner: Box::new(Self::from_script_value(inner)),
            },
        }
    }

    /// Reconstructs the original [`ScriptValue`] losslessly.
    pub fn into_script_value(self) -> ScriptValue {
        match self {
            Self::Unit => ScriptValue::Unit,
            Self::Bool(b) => ScriptValue::Bool(b),
            Self::I64(n) => ScriptValue::I64(n),
            Self::U64(n) => ScriptValue::U64(n),
            Self::F64(n) => ScriptValue::F64(n),
            Self::Str(s) => ScriptValue::str(s),
            Self::Bytes(b) => ScriptValue::Bytes(Arc::from(b)),
            Self::List(items) => {
                ScriptValue::list(items.into_iter().map(Self::into_script_value).collect())
            }
            Self::Tuple(items) => {
                ScriptValue::tuple(items.into_iter().map(Self::into_script_value).collect())
            }
            Self::Record(map) => ScriptValue::record(
                map.into_iter()
                    .map(|(k, v)| (Arc::from(k), v.into_script_value()))
                    .collect(),
            ),
            Self::Tag { name, payload } => ScriptValue::tag(
                name,
                payload.into_iter().map(Self::into_script_value).collect(),
            ),
            Self::Nominal { type_name, inner } => ScriptValue::Nominal {
                type_name: Arc::from(type_name),
                inner: Box::new(inner.into_script_value()),
            },
        }
    }
}

/// Describes one host function exported by a [`ScriptExtension`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionFnMeta {
    pub module: String,
    pub function: String,
    #[serde(default)]
    pub doc: String,
}

/// Self-describing manifest returned by an extension during discovery or handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionMeta {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub modules: Vec<String>,
    #[serde(default)]
    pub functions: Vec<ExtensionFnMeta>,
}

/// Opt-in capability extension registered onto a [`HostRegistry`].
///
/// Implemented by in-process capability packs (e.g. `roc-cli-std`'s `K8sExtension`,
/// portal domain capability extensions) and served out-of-process over NDJSON stdio
/// by `roc-forge-ext-<name>` binaries.
pub trait ScriptExtension: Send + Sync {
    /// Returns static metadata advertising this extension's modules and functions.
    fn meta(&self) -> ExtensionMeta;

    /// Registers this extension's host functions onto `registry`.
    fn register(&self, registry: &mut HostRegistry) -> Result<(), ScriptError>;
}

/// Wire protocol version for out-of-process `roc-forge-ext-<name>` NDJSON stdio plugins.
pub const EXTENSION_PROTOCOL_VERSION: u32 = 1;

/// Single-line JSON request sent from `roc-forge` to a `roc-forge-ext-<name>` child process.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ExtensionRequest {
    /// Initial handshake querying the extension's manifest and exported `(module, function)` list.
    Manifest {
        #[serde(default = "default_proto_version")]
        protocol_version: u32,
    },
    /// Invokes a single exported host function with lossless `WireValue` args.
    Call {
        module: String,
        function: String,
        args: Vec<WireValue>,
        ctx: ScriptContext,
    },
}

const fn default_proto_version() -> u32 {
    EXTENSION_PROTOCOL_VERSION
}

/// Single-line JSON response returned from a `roc-forge-ext-<name>` child process.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExtensionResponse {
    Manifest {
        protocol_version: u32,
        manifest: ExtensionMeta,
    },
    Ok {
        value: WireValue,
    },
    Error {
        code: String,
        message: String,
    },
}

impl ExtensionResponse {
    /// Converts a `Result<ScriptValue, ScriptError>` into a canonical wire response.
    pub fn from_result(res: Result<ScriptValue, ScriptError>) -> Self {
        match res {
            Ok(val) => Self::Ok {
                value: WireValue::from_script_value(&val),
            },
            Err(err) => Self::Error {
                code: err.code().to_owned(),
                message: err.to_string(),
            },
        }
    }

    /// Converts a wire response back into a `Result<ScriptValue, ScriptError>`.
    pub fn into_result(self, module: &str, function: &str) -> Result<ScriptValue, ScriptError> {
        match self {
            Self::Ok { value } => Ok(value.into_script_value()),
            Self::Error { code, message } => match code.as_str() {
                "ERR_SCRIPT_CAPABILITY_DENIED" => Err(ScriptError::CapabilityDenied {
                    module: module.to_owned(),
                    reason: message,
                }),
                "ERR_DELEGATION_REVOKED" => Err(ScriptError::Revoked { reason: message }),
                _ => Err(ScriptError::HostError {
                    module: module.to_owned(),
                    function: function.to_owned(),
                    message,
                }),
            },
            Self::Manifest { .. } => Err(ScriptError::HostError {
                module: module.to_owned(),
                function: function.to_owned(),
                message: "unexpected manifest response to call request".to_owned(),
            }),
        }
    }
}

/// Serves any [`ScriptExtension`] over the canonical NDJSON stdio plugin protocol
/// (`roc-forge-ext-<name>`). Exits cleanly on stdin EOF.
///
/// Enabled via the opt-in `stdio-server` Cargo feature so default `roc-forge-script`
/// builds stay 100% OS-independent and `wasm32-unknown-unknown` clean.
#[cfg(feature = "stdio-server")]
pub fn serve_extension_stdio(ext: &dyn ScriptExtension) -> std::io::Result<()> {
    use std::io::{self, BufRead as _, Write as _};

    let mut registry = HostRegistry::empty();
    let meta = registry
        .install_extension(ext)
        .map_err(|err| io::Error::other(err.to_string()))?;

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut line = String::new();
    let mut reader = stdin.lock();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<ExtensionRequest>(trimmed) {
            Ok(ExtensionRequest::Manifest { .. }) => ExtensionResponse::Manifest {
                protocol_version: EXTENSION_PROTOCOL_VERSION,
                manifest: meta.clone(),
            },
            Ok(ExtensionRequest::Call {
                module,
                function,
                args,
                ctx,
            }) => {
                let sv_args: Vec<ScriptValue> =
                    args.into_iter().map(WireValue::into_script_value).collect();
                ExtensionResponse::from_result(registry.invoke(&ctx, &module, &function, &sv_args))
            }
            Err(err) => ExtensionResponse::Error {
                code: "ERR_SCRIPT_HOST".to_owned(),
                message: format!("invalid extension request JSON: {err}"),
            },
        };
        let encoded = serde_json::to_string(&resp)
            .map_err(|err| io::Error::other(format!("encode extension response: {err}")))?;
        writeln!(out, "{encoded}")?;
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyExt;

    impl ScriptExtension for DummyExt {
        fn meta(&self) -> ExtensionMeta {
            ExtensionMeta {
                name: "dummy".to_owned(),
                version: "0.1.0".to_owned(),
                description: "test extension".to_owned(),
                modules: vec!["Dummy".to_owned()],
                functions: vec![ExtensionFnMeta {
                    module: "Dummy".to_owned(),
                    function: "ping".to_owned(),
                    doc: "returns pong".to_owned(),
                }],
            }
        }

        fn register(&self, registry: &mut HostRegistry) -> Result<(), ScriptError> {
            registry.register("Dummy", "ping", |_ctx, _args| Ok(ScriptValue::str("pong")));
            Ok(())
        }
    }

    #[test]
    fn host_registry_installs_opt_in_extension_cleanly() {
        let mut reg = HostRegistry::empty();
        assert!(!reg.contains("Dummy", "ping!"));
        let meta = reg.install_extension(&DummyExt).expect("install");
        assert_eq!(meta.name, "dummy");
        assert!(reg.contains("Dummy", "ping!"));
        let out = reg
            .invoke(&ScriptContext::default(), "Dummy", "ping!", &[])
            .expect("invoke");
        assert_eq!(out, ScriptValue::str("pong"));
    }

    #[test]
    fn extension_wire_protocol_round_trips_json() {
        let req = ExtensionRequest::Call {
            module: "K8s".to_owned(),
            function: "cluster_version".to_owned(),
            args: vec![WireValue::Str(String::new())],
            ctx: ScriptContext::default(),
        };
        let encoded = serde_json::to_string(&req).expect("encode");
        let decoded: ExtensionRequest = serde_json::from_str(&encoded).expect("decode");
        assert!(matches!(decoded, ExtensionRequest::Call { module, .. } if module == "K8s"));

        let ok_tag = ScriptValue::ok(ScriptValue::tuple(vec![
            ScriptValue::str("v1.32.2"),
            ScriptValue::I64(2),
        ]));
        let resp = ExtensionResponse::from_result(Ok(ok_tag.clone()));
        let resp_json = serde_json::to_string(&resp).expect("encode resp");
        let parsed: ExtensionResponse = serde_json::from_str(&resp_json).expect("decode resp");
        assert_eq!(parsed.into_result("K8s", "cluster_version").expect("ok"), ok_tag);
    }
}
