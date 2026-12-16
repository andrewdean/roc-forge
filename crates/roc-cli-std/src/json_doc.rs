//! Typed JSON parsing & JSON-Pointer / dot-path querying backed by `serde_json`.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonQuery {
    /// `"null"`, `"bool"`, `"int"`, `"float"`, `"string"`, `"array"`, `"object"`.
    pub kind: String,
    pub text: String,
    pub bool_val: bool,
    pub int_val: i64,
    pub len: u64,
    pub raw_json: String,
}

pub type QueryResult = JsonQuery;

pub fn validate(raw: String) -> Result<(), String> {
    serde_json::from_str::<Value>(&raw)
        .map(|_| ())
        .map_err(|e| format!("invalid JSON: {e}"))
}

fn lookup<'a>(root: &'a Value, path: &str) -> Result<&'a Value, String> {
    if path.is_empty() || path == "." || path == "/" {
        return Ok(root);
    }
    if path.starts_with('/') {
        return root
            .pointer(path)
            .ok_or_else(|| format!("JSON pointer `{path}` not found"));
    }
    let mut cur = root;
    for seg in path.split('.') {
        cur = match cur {
            Value::Object(map) => map
                .get(seg)
                .ok_or_else(|| format!("JSON key `{seg}` not found in `{path}`"))?,
            Value::Array(arr) => {
                let idx = seg
                    .parse::<usize>()
                    .map_err(|_| format!("invalid array index `{seg}` in `{path}`"))?;
                arr.get(idx)
                    .ok_or_else(|| format!("array index {idx} out of bounds in `{path}`"))?
            }
            _ => return Err(format!("cannot traverse `{seg}` in `{path}`")),
        };
    }
    Ok(cur)
}

pub fn query(raw: String, path: String) -> Result<JsonQuery, String> {
    let root: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let val = lookup(&root, &path)?;
    let raw_json = serde_json::to_string(val).unwrap_or_default();
    let q = match val {
        Value::Null => JsonQuery {
            kind: "null".into(),
            text: String::new(),
            bool_val: false,
            int_val: 0,
            len: 0,
            raw_json,
        },
        Value::Bool(b) => JsonQuery {
            kind: "bool".into(),
            text: b.to_string(),
            bool_val: *b,
            int_val: i64::from(*b),
            len: 0,
            raw_json,
        },
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                JsonQuery {
                    kind: "int".into(),
                    text: i.to_string(),
                    bool_val: i != 0,
                    int_val: i,
                    len: 0,
                    raw_json,
                }
            } else {
                JsonQuery {
                    kind: "float".into(),
                    text: n.to_string(),
                    bool_val: false,
                    int_val: 0,
                    len: 0,
                    raw_json,
                }
            }
        }
        Value::String(s) => JsonQuery {
            kind: "string".into(),
            text: s.clone(),
            bool_val: !s.is_empty(),
            int_val: 0,
            len: s.len() as u64,
            raw_json,
        },
        Value::Array(arr) => JsonQuery {
            kind: "array".into(),
            text: String::new(),
            bool_val: !arr.is_empty(),
            int_val: 0,
            len: arr.len() as u64,
            raw_json,
        },
        Value::Object(map) => JsonQuery {
            kind: "object".into(),
            text: String::new(),
            bool_val: !map.is_empty(),
            int_val: 0,
            len: map.len() as u64,
            raw_json,
        },
    };
    Ok(q)
}

pub fn get_str(raw: String, path: String) -> Result<String, String> {
    let q = query(raw, path.clone())?;
    if q.kind == "string" {
        Ok(q.text)
    } else {
        Err(format!("expected JSON string at `{path}`, got {}", q.kind))
    }
}

pub fn get_bool(raw: String, path: String) -> Result<bool, String> {
    let q = query(raw, path.clone())?;
    if q.kind == "bool" {
        Ok(q.bool_val)
    } else {
        Err(format!("expected JSON bool at `{path}`, got {}", q.kind))
    }
}

pub fn get_i64(raw: String, path: String) -> Result<i64, String> {
    let q = query(raw, path.clone())?;
    if q.kind == "int" {
        Ok(q.int_val)
    } else {
        Err(format!("expected JSON int at `{path}`, got {}", q.kind))
    }
}

pub fn array_len(raw: String, path: String) -> Result<u64, String> {
    let q = query(raw, path.clone())?;
    if q.kind == "array" {
        Ok(q.len)
    } else {
        Err(format!("expected JSON array at `{path}`, got {}", q.kind))
    }
}
