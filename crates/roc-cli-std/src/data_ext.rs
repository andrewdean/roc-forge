//! Opt-in Arrow/Parquet Data Synthesis [`ScriptExtension`] exposing `DataGen.*` (2 functions)
//! backed by `arrow` + `parquet` + `rayon` under `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::datagen::{self, GeneratedAsset, ParquetGenResult};

/// Opt-in synthetic Parquet & media corpus generator extension (`DataGen.*`).
#[derive(Debug, Default, Clone, Copy)]
pub struct DataGenExtension;

impl ScriptExtension for DataGenExtension {
    fn meta(&self) -> ExtensionMeta {
        ExtensionMeta {
            name: "data".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Deterministic Arrow/Parquet dataset and media corpus synthesis (parquet + rayon)"
                .to_owned(),
            modules: vec!["DataGen".to_owned()],
            functions: vec![
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "generate_parquet".to_owned(),
                    doc: "Generate a deterministic schema-driven Parquet dataset in parallel".to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "generate_media_corpus".to_owned(),
                    doc: "Generate synthetic PNG/WAV/MP4/PDF/CSV/JSON test media corpus".to_owned(),
                },
            ],
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        reg.register("DataGen", "generate_parquet", |_ctx, args| {
            let out_path = arg_str(args, 0);
            let total_rows = arg_u64(args, 1);
            let row_group_size = arg_u64(args, 2);
            let master_seed = arg_u64(args, 3);
            let compression = arg_str(args, 4);
            let col_specs = match args.get(5) {
                Some(ScriptValue::List(items)) => items
                    .iter()
                    .filter_map(|item| match item {
                        ScriptValue::Tuple(pair) if pair.len() == 2 => {
                            Some((sv_str(&pair[0]), sv_str(&pair[1])))
                        }
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Ok(res_to_sv(
                datagen::generate_parquet(
                    out_path,
                    total_rows,
                    row_group_size,
                    master_seed,
                    compression,
                    col_specs,
                )
                .map(parquet_res_to_sv),
            ))
        });

        reg.register("DataGen", "generate_media_corpus", |_ctx, args| {
            let out_dir = arg_str(args, 0);
            Ok(res_to_sv(datagen::generate_media_corpus(out_dir).map(
                |assets| ScriptValue::list(assets.into_iter().map(asset_to_sv).collect()),
            )))
        });

        Ok(())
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

fn sv_str(v: &ScriptValue) -> String {
    match v {
        ScriptValue::Str(s) => s.to_string(),
        other => other.to_string(),
    }
}

fn arg_str(args: &[ScriptValue], idx: usize) -> String {
    args.get(idx).map_or_else(String::new, sv_str)
}

fn arg_u64(args: &[ScriptValue], idx: usize) -> u64 {
    match args.get(idx) {
        Some(ScriptValue::U64(n)) => *n,
        Some(ScriptValue::I64(n)) => u64::try_from(*n).unwrap_or(0),
        _ => 0,
    }
}

fn asset_to_sv(a: GeneratedAsset) -> ScriptValue {
    record([
        ("rel_path", ScriptValue::str(a.rel_path)),
        ("bytes", ScriptValue::U64(a.bytes)),
    ])
}

fn parquet_res_to_sv(r: ParquetGenResult) -> ScriptValue {
    record([
        ("path", ScriptValue::str(r.path)),
        ("rows", ScriptValue::U64(r.rows)),
        ("row_groups", ScriptValue::U64(r.row_groups)),
        ("bytes", ScriptValue::U64(r.bytes)),
        ("duration_ms", ScriptValue::U64(r.duration_ms)),
    ])
}
