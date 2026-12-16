//! Opt-in `NuShell` interoperability [`ScriptExtension`] exposing `Nu.*` (6 functions)
//! under `#![forbid(unsafe_code)]`.
//!
//! Bridges structured Roc values (`ScriptValue`) directly to and from `NuShell` (`nu`) pipelines
//! via lossless JSON streaming (`from json` / `to json --raw`), plus zero-quoting file loading
//! (`Nu.open!`) and native `NuShell` table rendering (`Nu.table!`).

use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::term::format_box_table;

/// Opt-in `NuShell` bridge extension (`Nu.*`, 6 functions).
#[derive(Debug, Default, Clone, Copy)]
pub struct NuExtension;

impl ScriptExtension for NuExtension {
    fn meta(&self) -> ExtensionMeta {
        let fn_defs: &[(&str, &str)] = &[
            (
                "available",
                "Check whether `nu` (NuShell) is installed on PATH and return its version and path",
            ),
            (
                "eval",
                "Evaluate a NuShell pipeline (`<pipeline> | to json --raw`) and decode into structured Roc values",
            ),
            (
                "eval_with",
                "Pipe a Roc value into a NuShell pipeline (`from json | <pipeline> | to json --raw`) and return structured Roc values",
            ),
            (
                "eval_raw",
                "Run a raw NuShell script (`nu --no-config-file -c <script>`) returning { status, stdout, stderr }",
            ),
            (
                "open",
                "Open any NuShell-supported file (TOML, XML, INI, XLSX, Nuon, SQLite, Parquet, YAML, CSV) into structured Roc values",
            ),
            (
                "table",
                "Render a structured Roc value using NuShell's native `table --expand` formatter (falls back to Unicode box table)",
            ),
        ];
        ExtensionMeta {
            name: "nu".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Bidirectional NuShell (nu) structured pipeline, file loader, and table formatter bridge"
                .to_owned(),
            modules: vec!["Nu".to_owned()],
            functions: fn_defs
                .iter()
                .map(|(f, doc)| ExtensionFnMeta {
                    module: "Nu".to_owned(),
                    function: (*f).to_owned(),
                    doc: (*doc).to_owned(),
                })
                .collect(),
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("Nu", "available", |_ctx, _args| {
            let info = probe_nu();
            Ok(ScriptValue::ok(record([
                ("available", ScriptValue::Bool(info.available)),
                ("version", ScriptValue::str(info.version)),
                ("path", ScriptValue::str(info.path)),
            ])))
        });

        reg.register("Nu", "eval", |_ctx, args| {
            let pipeline = arg_str(args, 0);
            Ok(res_to_sv(nu_eval_json(&pipeline, None)))
        });

        reg.register("Nu", "eval_with", |_ctx, args| {
            let input = args.first().cloned().unwrap_or(ScriptValue::Unit);
            let pipeline = arg_str(args, 1);
            Ok(res_to_sv(nu_eval_json(&pipeline, Some(&input))))
        });

        reg.register("Nu", "eval_raw", |_ctx, args| {
            let script = arg_str(args, 0);
            Ok(res_to_sv(nu_eval_raw(&script, None, None).map(|out| {
                record([
                    ("status", ScriptValue::I64(out.status)),
                    ("stdout", ScriptValue::str(out.stdout)),
                    ("stderr", ScriptValue::str(out.stderr)),
                ])
            })))
        });

        reg.register("Nu", "open", |_ctx, args| {
            let path = arg_str(args, 0);
            let res = nu_eval_raw(
                "open $env.ROC_FORGE_NU_PATH | to json --raw",
                None,
                Some(("ROC_FORGE_NU_PATH", path.as_str())),
            )
            .and_then(|out| {
                if out.status != 0 {
                    return Err(format!(
                        "nu open `{path}` exited with {}: {}",
                        out.status,
                        out.stderr.trim()
                    ));
                }
                parse_nu_json_output(&out.stdout)
            });
            Ok(res_to_sv(res))
        });

        reg.register("Nu", "table", |_ctx, args| {
            let val = args.first().cloned().unwrap_or(ScriptValue::Unit);
            let res = nu_render_table(&val);
            Ok(res_to_sv(res.map(ScriptValue::str)))
        });

        Ok(())
    }
}

struct NuProbe {
    available: bool,
    version: String,
    path: String,
}

struct RawNuOutput {
    status: i64,
    stdout: String,
    stderr: String,
}

fn find_nu_binary() -> Option<String> {
    if let Ok(explicit) = std::env::var("ROC_FORGE_NU_BIN")
        && !explicit.is_empty()
    {
        return Some(explicit);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("nu");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn probe_nu() -> NuProbe {
    let Some(path) = find_nu_binary() else {
        return NuProbe {
            available: false,
            version: String::new(),
            path: String::new(),
        };
    };
    let version = Command::new(&path)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_else(String::new, |o| {
            String::from_utf8_lossy(&o.stdout).trim().to_owned()
        });
    NuProbe {
        available: !version.is_empty(),
        version,
        path,
    }
}

fn nu_eval_raw(
    script: &str,
    stdin_payload: Option<&[u8]>,
    extra_env: Option<(&str, &str)>,
) -> Result<RawNuOutput, String> {
    let bin = find_nu_binary().ok_or_else(|| {
        "NuShell (`nu`) was not found on PATH; install NuShell or set ROC_FORGE_NU_BIN".to_owned()
    })?;
    let mut cmd = Command::new(&bin);
    cmd.arg("--no-config-file");
    if stdin_payload.is_some() {
        cmd.arg("--stdin").stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.arg("-c")
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some((k, v)) = extra_env {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn `{bin}`: {e}"))?;
    if let Some(bytes) = stdin_payload
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin
            .write_all(bytes)
            .map_err(|e| format!("failed writing stdin to `nu`: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for `nu`: {e}"))?;
    let status = i64::from(output.status.code().unwrap_or(-1));
    Ok(RawNuOutput {
        status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn nu_eval_json(pipeline: &str, input: Option<&ScriptValue>) -> Result<ScriptValue, String> {
    let trimmed = pipeline.trim();
    if trimmed.is_empty() {
        return Err("Nu.eval!: pipeline must not be empty".to_owned());
    }
    let (script, stdin_bytes) = if let Some(val) = input {
        let payload = serde_json::to_vec(&val.to_json())
            .map_err(|e| format!("serialize Roc value for NuShell: {e}"))?;
        (
            format!("from json | {trimmed} | to json --raw"),
            Some(payload),
        )
    } else {
        (format!("{trimmed} | to json --raw"), None)
    };
    let out = nu_eval_raw(&script, stdin_bytes.as_deref(), None)?;
    if out.status != 0 {
        return Err(format!(
            "nu pipeline exited with {}: {}",
            out.status,
            out.stderr.trim()
        ));
    }
    parse_nu_json_output(&out.stdout)
}

fn parse_nu_json_output(raw: &str) -> Result<ScriptValue, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(ScriptValue::Unit);
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("parse NuShell JSON output: {e}"))?;
    Ok(json_val_to_sv(val))
}

fn nu_render_table(val: &ScriptValue) -> Result<String, String> {
    if find_nu_binary().is_some() {
        let payload = serde_json::to_vec(&val.to_json())
            .map_err(|e| format!("serialize value for Nu.table!: {e}"))?;
        let out = nu_eval_raw(
            "from json | table --expand",
            Some(&payload),
            Some(("NO_COLOR", "1")),
        )?;
        if out.status == 0 {
            return Ok(out.stdout.trim_end_matches('\n').to_owned());
        }
    }
    Ok(fallback_box_table(val))
}

fn fallback_box_table(val: &ScriptValue) -> String {
    match val {
        ScriptValue::List(items) => {
            let mut headers = Vec::new();
            for item in items.iter() {
                if let ScriptValue::Record(map) = item {
                    for k in map.keys() {
                        let ks = k.to_string();
                        if !headers.contains(&ks) {
                            headers.push(ks);
                        }
                    }
                }
            }
            if headers.is_empty() {
                let rows: Vec<Vec<String>> = items.iter().map(|i| vec![i.to_string()]).collect();
                return format_box_table(&["value".to_owned()], &rows);
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|item| match item {
                    ScriptValue::Record(map) => headers
                        .iter()
                        .map(|h| map.get(h.as_str()).map_or_else(String::new, sv_cell))
                        .collect(),
                    other => vec![other.to_string()],
                })
                .collect();
            format_box_table(&headers, &rows)
        }
        ScriptValue::Record(map) => {
            let rows: Vec<Vec<String>> = map
                .iter()
                .map(|(k, v)| vec![k.to_string(), sv_cell(v)])
                .collect();
            format_box_table(&["field".to_owned(), "value".to_owned()], &rows)
        }
        other => other.to_string(),
    }
}

fn sv_cell(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn json_val_to_sv(val: serde_json::Value) -> ScriptValue {
    match val {
        serde_json::Value::Null => ScriptValue::Unit,
        serde_json::Value::Bool(b) => ScriptValue::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                ScriptValue::I64(i)
            } else if let Some(u) = n.as_u64() {
                ScriptValue::U64(u)
            } else {
                ScriptValue::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => ScriptValue::str(s),
        serde_json::Value::Array(arr) => {
            ScriptValue::list(arr.into_iter().map(json_val_to_sv).collect())
        }
        serde_json::Value::Object(obj) => {
            let mut out: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
            for (k, v) in obj {
                out.insert(Arc::from(k), json_val_to_sv(v));
            }
            ScriptValue::record(out)
        }
    }
}

fn record<const N: usize>(fields: [(&str, ScriptValue); N]) -> ScriptValue {
    let mut map: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in fields {
        map.insert(Arc::from(k), v);
    }
    ScriptValue::record(map)
}

fn res_to_sv(res: Result<ScriptValue, String>) -> ScriptValue {
    match res {
        Ok(v) => ScriptValue::ok(v),
        Err(e) => ScriptValue::err(ScriptValue::str(e)),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    match args.get(idx) {
        Some(ScriptValue::Str(s)) => s.to_string(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp;

    #[test]
    fn nu_extension_bridges_structured_pipelines_open_and_tables() {
        let probe = probe_nu();
        if !probe.available {
            return;
        }

        // 1. Nu.eval! returns structured Roc List(Record)
        let eval_res =
            nu_eval_json("[[desk notional]; [Rates 100] [Credit 250]] | sort-by desk", None)
                .expect("nu eval");
        let ScriptValue::List(rows) = &eval_res else {
            panic!("expected List, got {eval_res:?}");
        };
        assert_eq!(rows.len(), 2);

        // 2. Nu.eval_with! pipes Roc value through NuShell and back
        let filtered = nu_eval_json("where notional > 150 | get desk", Some(&eval_res))
            .expect("nu eval_with");
        assert_eq!(filtered, ScriptValue::list(vec![ScriptValue::str("Credit")]));

        // 3. Nu.open! reads TOML directly into structured Roc record
        temp::with_dir("roc-forge-nu-".into(), |dir| {
            let toml_path = format!("{dir}/sample.toml");
            std::fs::write(&toml_path, "project = \"roc-forge\"\nphase = 4\n")
                .expect("write toml");
            let out = nu_eval_raw(
                "open $env.ROC_FORGE_NU_PATH | to json --raw",
                None,
                Some(("ROC_FORGE_NU_PATH", toml_path.as_str())),
            )
            .expect("nu open");
            assert_eq!(out.status, 0);
            let parsed = parse_nu_json_output(&out.stdout).expect("parse toml json");
            let ScriptValue::Record(map) = parsed else {
                panic!("expected Record");
            };
            assert_eq!(map.get("project"), Some(&ScriptValue::str("roc-forge")));
            assert_eq!(map.get("phase"), Some(&ScriptValue::I64(4)));
            Ok::<(), String>(())
        })
        .expect("temp dir ok");

        // 4. Nu.table! renders clean table output
        let rendered = nu_render_table(&eval_res).expect("nu table");
        assert!(rendered.contains("Credit"));
        assert!(rendered.contains("Rates"));
    }
}
