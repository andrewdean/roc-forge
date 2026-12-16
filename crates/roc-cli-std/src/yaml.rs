//! Built-in YAML parsing and serialization backed by `serde_yaml` under `#![forbid(unsafe_code)]`.

use serde::Deserialize as _;
use serde_json::Value;

/// Parses a single YAML document into a `serde_json::Value`.
pub fn parse(raw: String) -> Result<Value, String> {
    serde_yaml::from_str::<Value>(&raw).map_err(|e| format!("invalid YAML: {e}"))
}

/// Parses a multi-document (`---`-delimited) YAML stream into a list of `serde_json::Value`s.
pub fn parse_all(raw: String) -> Result<Vec<Value>, String> {
    let mut docs = Vec::new();
    for doc in serde_yaml::Deserializer::from_str(&raw) {
        let val = Value::deserialize(doc).map_err(|e| format!("invalid YAML document: {e}"))?;
        if !val.is_null() {
            docs.push(val);
        }
    }
    Ok(docs)
}

/// Serializes a `serde_json::Value` to YAML text.
pub fn stringify(val: &Value) -> Result<String, String> {
    serde_yaml::to_string(val).map_err(|e| format!("YAML serialize error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_parses_single_multidoc_and_roundtrips() {
        let v = parse("name: roc-forge\nversion: 3\ntags:\n  - fast\n  - safe\n".into()).unwrap();
        assert_eq!(v["name"], "roc-forge");
        assert_eq!(v["version"], 3);

        let multi = parse_all("kind: A\n---\nkind: B\n".into()).unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[1]["kind"], "B");

        let rendered = stringify(&v).unwrap();
        assert!(rendered.contains("name: roc-forge"));
    }
}
