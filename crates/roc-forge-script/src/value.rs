//! WIT-aligned canonical value representation shared between `roc-forge-eval` and `roc-forge-wasm`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Canonical immutable value exchanged across Roc scripting engines and host capabilities.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptValue {
    /// Unit `{}` / `()`.
    Unit,
    /// Boolean `True` / `False`.
    Bool(bool),
    /// Signed 64-bit integer (`I64`).
    I64(i64),
    /// Unsigned 64-bit integer (`U64`).
    U64(u64),
    /// IEEE-754 64-bit float (`F64` / `Dec`).
    F64(f64),
    /// Immutable UTF-8 string (`Str`).
    Str(Arc<str>),
    /// Immutable byte buffer (`List(U8)` / binary payloads).
    Bytes(Arc<[u8]>),
    /// Immutable homogeneous/heterogeneous list (`List(a)`).
    List(Arc<[ScriptValue]>),
    /// Fixed-arity tuple (`(a, b, ...)`).
    Tuple(Arc<[ScriptValue]>),
    /// Immutable field-sorted record (`{ a: 1, b: "x" }`).
    Record(Arc<BTreeMap<Arc<str>, ScriptValue>>),
    /// Algebraic data type / tag union value (`Ok(42)`, `Some("a")`, `Q1`).
    Tag {
        name: Arc<str>,
        payload: Arc<[ScriptValue]>,
    },
    /// Nominal / opaque wrapper value (`TypeName.wrap(inner)`).
    Nominal {
        type_name: Arc<str>,
        inner: Box<ScriptValue>,
    },
}

impl ScriptValue {
    /// Constructs a `ScriptValue::Str`.
    pub fn str(s: impl Into<Arc<str>>) -> Self {
        Self::Str(s.into())
    }

    /// Constructs a `ScriptValue::List`.
    pub fn list(items: Vec<Self>) -> Self {
        Self::List(items.into())
    }

    /// Constructs a `ScriptValue::Tuple`.
    pub fn tuple(items: Vec<Self>) -> Self {
        Self::Tuple(items.into())
    }

    /// Constructs a `ScriptValue::Record`.
    pub fn record(fields: BTreeMap<Arc<str>, Self>) -> Self {
        Self::Record(Arc::new(fields))
    }

    /// Constructs a `ScriptValue::Tag`.
    pub fn tag(name: impl Into<Arc<str>>, payload: Vec<Self>) -> Self {
        Self::Tag {
            name: name.into(),
            payload: payload.into(),
        }
    }

    /// Constructs `Ok(val)`.
    pub fn ok(val: Self) -> Self {
        Self::tag("Ok", vec![val])
    }

    /// Constructs `Err(val)`.
    pub fn err(val: Self) -> Self {
        Self::tag("Err", vec![val])
    }

    /// Constructs `Some(val)`.
    pub fn some(val: Self) -> Self {
        Self::tag("Some", vec![val])
    }

    /// Constructs `None`.
    pub fn none() -> Self {
        Self::tag("None", Vec::new())
    }

    /// Returns a human-readable type name for error diagnostics.
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Unit => "{}",
            Self::Bool(_) => "Bool",
            Self::I64(_) => "I64",
            Self::U64(_) => "U64",
            Self::F64(_) => "F64",
            Self::Str(_) => "Str",
            Self::Bytes(_) => "Bytes",
            Self::List(_) => "List",
            Self::Tuple(_) => "Tuple",
            Self::Record(_) => "Record",
            Self::Tag { .. } => "Tag",
            Self::Nominal { .. } => "Nominal",
        }
    }

    /// Extracts boolean value if `Bool`.
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Extracts signed integer value if `I64` or fits from `U64`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::I64(n) => Some(*n),
            Self::U64(n) => i64::try_from(*n).ok(),
            _ => None,
        }
    }

    /// Extracts float value if `F64`, or widens from `I64` / `U64`.
    #[allow(clippy::cast_precision_loss)]
    pub const fn as_f64(&self) -> Option<f64> {
        match self {
            Self::F64(n) => Some(*n),
            Self::I64(n) => Some(*n as f64),
            Self::U64(n) => Some(*n as f64),
            _ => None,
        }
    }

    /// Extracts string slice if `Str`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    /// Extracts list slice if `List`.
    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(xs) => Some(xs.as_ref()),
            _ => None,
        }
    }

    /// Extracts record map if `Record`.
    pub fn as_record(&self) -> Option<&BTreeMap<Arc<str>, Self>> {
        match self {
            Self::Record(map) => Some(map.as_ref()),
            _ => None,
        }
    }

    /// Approximate heap footprint in bytes for `EvalBudget` memory accounting.
    pub fn approx_bytes(&self) -> usize {
        const BASE: usize = 32;
        match self {
            Self::Unit | Self::Bool(_) | Self::I64(_) | Self::U64(_) | Self::F64(_) => BASE,
            Self::Str(s) => BASE + s.len(),
            Self::Bytes(b) => BASE + b.len(),
            Self::List(items) | Self::Tuple(items) => {
                BASE + items.iter().map(Self::approx_bytes).sum::<usize>()
            }
            Self::Record(map) => {
                BASE + map
                    .iter()
                    .map(|(k, v)| k.len() + v.approx_bytes() + 16)
                    .sum::<usize>()
            }
            Self::Tag { name, payload } => {
                BASE + name.len() + payload.iter().map(Self::approx_bytes).sum::<usize>()
            }
            Self::Nominal { type_name, inner } => BASE + type_name.len() + inner.approx_bytes(),
        }
    }

    /// Converts into a `serde_json::Value` for WIT JSON / HTTP / workflow interop.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Unit => serde_json::Value::Null,
            Self::Bool(b) => serde_json::Value::Bool(*b),
            Self::I64(n) => serde_json::Value::Number((*n).into()),
            Self::U64(n) => serde_json::Value::Number((*n).into()),
            Self::F64(n) => serde_json::Number::from_f64(*n)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            Self::Str(s) => serde_json::Value::String(s.to_string()),
            Self::Bytes(b) => serde_json::Value::Array(
                b.iter()
                    .map(|byte| serde_json::Value::Number((*byte).into()))
                    .collect(),
            ),
            Self::List(items) | Self::Tuple(items) => {
                serde_json::Value::Array(items.iter().map(Self::to_json).collect())
            }
            Self::Record(map) => {
                let mut obj = serde_json::Map::with_capacity(map.len());
                for (k, v) in map.as_ref() {
                    obj.insert(k.to_string(), v.to_json());
                }
                serde_json::Value::Object(obj)
            }
            Self::Tag { name, payload } => match (name.as_ref(), payload.as_ref()) {
                ("None", []) => serde_json::Value::Null,
                ("Some", [inner]) => inner.to_json(),
                (_, []) => serde_json::json!({ "tag": name.as_ref() }),
                (_, [single]) => serde_json::json!({
                    "tag": name.as_ref(),
                    "value": single.to_json(),
                }),
                (_, many) => serde_json::json!({
                    "tag": name.as_ref(),
                    "values": many.iter().map(Self::to_json).collect::<Vec<_>>(),
                }),
            },
            Self::Nominal { inner, .. } => inner.to_json(),
        }
    }

    /// Parses a `serde_json::Value` into a `ScriptValue`.
    pub fn from_json(v: &serde_json::Value) -> Self {
        match v {
            serde_json::Value::Null => Self::none(),
            serde_json::Value::Bool(b) => Self::Bool(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Self::I64(i)
                } else if let Some(u) = n.as_u64() {
                    Self::U64(u)
                } else {
                    Self::F64(n.as_f64().unwrap_or(0.0))
                }
            }
            serde_json::Value::String(s) => Self::str(s.as_str()),
            serde_json::Value::Array(items) => {
                Self::list(items.iter().map(Self::from_json).collect())
            }
            serde_json::Value::Object(map) => {
                let mut fields = BTreeMap::new();
                for (k, val) in map {
                    fields.insert(Arc::from(k.as_str()), Self::from_json(val));
                }
                Self::record(fields)
            }
        }
    }

    /// Converts to a string representation suitable for string interpolation (`${expr}`).
    pub fn to_interp_string(&self) -> String {
        match self {
            Self::Str(s) => s.to_string(),
            other => other.to_string(),
        }
    }
}

impl fmt::Display for ScriptValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => f.write_str("{}"),
            Self::Bool(true) => f.write_str("True"),
            Self::Bool(false) => f.write_str("False"),
            Self::I64(n) => write!(f, "{n}"),
            Self::U64(n) => write!(f, "{n}"),
            Self::F64(n) => write!(f, "{n}"),
            Self::Str(s) => write!(f, "\"{s}\""),
            Self::Bytes(b) => write!(f, "<bytes:{}>", b.len()),
            Self::List(items) => {
                f.write_str("[")?;
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Self::Tuple(items) => {
                f.write_str("(")?;
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str(")")
            }
            Self::Record(map) => {
                f.write_str("{ ")?;
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                f.write_str(" }")
            }
            Self::Tag { name, payload } => {
                f.write_str(name)?;
                if !payload.is_empty() {
                    f.write_str("(")?;
                    for (idx, item) in payload.iter().enumerate() {
                        if idx > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{item}")?;
                    }
                    f.write_str(")")?;
                }
                Ok(())
            }
            Self::Nominal { type_name, inner } => write!(f, "{type_name}({inner})"),
        }
    }
}

/// Serializable envelope for script execution telemetry & audit records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptExecReceipt {
    pub script_sha256: String,
    pub engine: String,
    pub steps_consumed: u64,
    pub approx_bytes_allocated: usize,
}
