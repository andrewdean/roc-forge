//! Opt-in Arrow 58 / Apache `DataFusion` 53 / Parquet 58 / Delta Lake 0.32 / Apache Iceberg 0.10
//! [`ScriptExtension`] exposing `DataGen.*` (2 functions) and `Data.*` (24 functions) under
//! `#![forbid(unsafe_code)]`.
//!
//! Large tabular datasets remain inside the extension process behind opaque `U64` table handles
//! so zero rows cross the NDJSON stdio control plane; cross-extension handoffs (`Sqlite`, `Pg`,
//! `Kafka`) use zero-copy Arrow IPC files (`Data.read_ipc!`, `Data.write_ipc!`).

use std::collections::BTreeMap;
use std::sync::Arc;

use roc_forge_script::{
    ExtensionFnMeta, ExtensionMeta, HostRegistry, ScriptError, ScriptExtension, ScriptValue,
};

use crate::arrow_ipc::arrow_ref_to_sv;
use crate::datagen::{self, ColSpecDoc, GeneratedAsset, ParquetGenResult, VectorPoint};
use crate::datagen_advanced::{self, OdcsTableSpec};
#[cfg(feature = "lakehouse")]
use crate::datagen_advanced::{
    AnomalyRule, ColumnProfile, ColumnProfileDiff, RegimeShift, RelationalTableDef, TimeSeriesSpec,
    clone_stats_batches, diff_table_profiles, generate_from_odcs_file, generate_relational_tables,
    generate_timeseries_batches, inject_anomalies_batches, profile_batches,
};
#[cfg(feature = "lakehouse")]
use crate::lakehouse::{
    ColumnSchema, DeltaCommitEntry, DeltaWriteSummary, FileWriteSummary, IcebergSnapshotEntry,
    IcebergWriteSummary, LakehouseSession, TableSlot,
};

/// Backwards-compatible alias for [`DataExtension`].
pub type DataGenExtension = DataExtension;

/// Opt-in columnar lakehouse & synthetic Parquet data extension (`Data.*` + `DataGen.*`).
#[derive(Clone, Default)]
pub struct DataExtension {
    #[cfg(feature = "lakehouse")]
    session: LakehouseSession,
}

impl DataExtension {
    /// Creates a new `DataExtension` with an empty handle session.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "lakehouse")]
            session: LakehouseSession::new(),
        }
    }
}

impl ScriptExtension for DataExtension {
    fn meta(&self) -> ExtensionMeta {
        #[cfg_attr(not(feature = "lakehouse"), allow(unused_mut))]
        let mut modules = vec!["DataGen".to_owned()];
        #[cfg_attr(not(feature = "lakehouse"), allow(unused_mut))]
        let mut functions = vec![
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "generate_parquet".to_owned(),
                doc: "Generate a deterministic schema-driven Parquet dataset in parallel"
                    .to_owned(),
            },
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "generate_ipc".to_owned(),
                doc: "Generate a deterministic schema-driven Arrow 58 IPC file in parallel (returns ArrowRef)"
                    .to_owned(),
            },
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "generate_stream_chunks".to_owned(),
                doc: "Generate a bounded-RAM sequence of continuous Arrow IPC chunk files for streaming into Kafka/Pg/Flight/Delta"
                    .to_owned(),
            },
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "odcs_specs".to_owned(),
                doc: "Parse an ODCS v2/v3 YAML/JSON data contract into inferred synthetic column specs"
                    .to_owned(),
            },
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "generate_vectors".to_owned(),
                doc: "Generate deterministic L2-normalized embedding points ready for Qdrant.upsert!"
                    .to_owned(),
            },
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "generate_media_corpus".to_owned(),
                doc: "Generate synthetic PNG/WAV/MP4/PDF/CSV/JSON test media corpus".to_owned(),
            },
            ExtensionFnMeta {
                module: "DataGen".to_owned(),
                function: "column_specs".to_owned(),
                doc: "List all supported synthetic column distribution specs and examples".to_owned(),
            },
        ];

        #[cfg(feature = "lakehouse")]
        {
            functions.extend([
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "generate_table".to_owned(),
                    doc: "Generate deterministic Arrow batches in memory and return a Data.* table handle"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "generate_relational".to_owned(),
                    doc: "Generate correlated multi-table datasets with fk:/fk_zipf:/derived:/conditional: returning { table: handle }"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "generate_timeseries".to_owned(),
                    doc: "Generate multi-series time-series with seasonality, regime shifts, and labeled anomalies"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "inject_anomalies".to_owned(),
                    doc: "Inject DQ faults (null_spike, duplicates, outliers, corrupt_values, late_arrival) non-destructively"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "from_odcs".to_owned(),
                    doc: "Generate synthetic Arrow table handle directly from an ODCS v2/v3 YAML/JSON data contract"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "profile".to_owned(),
                    doc: "Profile column statistics (nulls, cardinality, mean, stddev, p50/p95/p99, inferred spec) of a table handle"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "clone_stats".to_owned(),
                    doc: "Synthesize a privacy-safe statistical twin table matching a source handle's distributions without copying PII"
                        .to_owned(),
                },
                ExtensionFnMeta {
                    module: "DataGen".to_owned(),
                    function: "diff_profiles".to_owned(),
                    doc: "Compare column profiles of two table handles and flag completeness or distribution drift"
                        .to_owned(),
                },
            ]);
            modules.push("Data".to_owned());
            let data_fns: &[(&str, &str)] = &[
                (
                    "read_parquet",
                    "Read a Parquet file or directory (local or s3://) into an Arrow table handle",
                ),
                (
                    "read_csv",
                    "Read a CSV file (local or s3://) into an Arrow table handle",
                ),
                (
                    "read_json",
                    "Read an NDJSON file (local or s3://) into an Arrow table handle",
                ),
                (
                    "read_ipc",
                    "Read an Arrow IPC file (.arrow/.ipc) into an Arrow table handle",
                ),
                (
                    "read_delta",
                    "Read the latest version of a Delta Lake table (local or s3://) into a handle",
                ),
                (
                    "read_delta_version",
                    "Time-travel read of a specific Delta Lake version into a handle",
                ),
                (
                    "read_iceberg_metadata",
                    "Read an Apache Iceberg table directly from a local or s3:// metadata.json file",
                ),
                (
                    "read_iceberg_rest",
                    "Read an Apache Iceberg table through an Iceberg REST Catalog",
                ),
                (
                    "write_parquet",
                    "Write an Arrow table handle to a Zstd-compressed Parquet file",
                ),
                (
                    "write_csv",
                    "Write an Arrow table handle to an RFC-4180 CSV file",
                ),
                (
                    "write_json",
                    "Write an Arrow table handle to a newline-delimited JSON (NDJSON) file",
                ),
                (
                    "write_ipc",
                    "Write an Arrow table handle to a zero-copy Arrow IPC file (returns ArrowRef)",
                ),
                (
                    "write_delta",
                    "Write an Arrow table handle to a Delta Lake table (append or overwrite)",
                ),
                (
                    "write_iceberg_local",
                    "Write an Arrow table handle as a self-contained local or s3:// Iceberg v2 table",
                ),
                (
                    "write_iceberg_rest",
                    "Write/append an Arrow table handle to an Iceberg table via REST Catalog",
                ),
                (
                    "sql",
                    "Execute vectorized DataFusion SQL over named Arrow table handles",
                ),
                (
                    "schema",
                    "Inspect Arrow schema columns (name, data_type, nullable) of a table handle",
                ),
                ("count", "Return total row count of an Arrow table handle"),
                (
                    "head",
                    "Return the first N rows of an Arrow table handle as List(Record)",
                ),
                (
                    "show",
                    "Render the first N rows of an Arrow table handle as a Unicode box table",
                ),
                (
                    "delta_history",
                    "Inspect commit log history of a Delta Lake table",
                ),
                (
                    "iceberg_snapshots",
                    "List snapshots of an Apache Iceberg table from a local or s3:// metadata.json",
                ),
                (
                    "iceberg_rest_snapshots",
                    "List snapshots of an Apache Iceberg table via REST Catalog",
                ),
                ("drop", "Free an Arrow table handle from the session"),
            ];
            for (func, doc) in data_fns {
                functions.push(ExtensionFnMeta {
                    module: "Data".to_owned(),
                    function: (*func).to_owned(),
                    doc: (*doc).to_owned(),
                });
            }
        }

        ExtensionMeta {
            name: "data".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "Arrow 58 / DataFusion 53 columnar lakehouse (Parquet, Delta Lake, Apache Iceberg REST & metadata, CSV, JSON, Arrow IPC) and synthetic dataset generator"
                .to_owned(),
            modules,
            functions,
        }
    }

    fn register(&self, reg: &mut HostRegistry) -> Result<(), ScriptError> {
        register_datagen(reg);
        #[cfg(feature = "lakehouse")]
        register_lakehouse(reg, &self.session);
        Ok(())
    }
}

fn parse_col_spec_pairs(arg: Option<&ScriptValue>) -> Vec<(String, String)> {
    match arg {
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
    }
}

fn register_datagen(reg: &mut HostRegistry) {
    reg.register("DataGen", "generate_parquet", |_ctx, args| {
        let out_path = arg_str(args, 0);
        let total_rows = arg_u64(args, 1);
        let row_group_size = arg_u64(args, 2);
        let master_seed = arg_u64(args, 3);
        let compression = arg_str(args, 4);
        let col_specs = parse_col_spec_pairs(args.get(5));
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

    reg.register("DataGen", "generate_ipc", |_ctx, args| {
        let out_path = arg_str(args, 0);
        let total_rows = arg_u64(args, 1);
        let row_group_size = arg_u64(args, 2);
        let master_seed = arg_u64(args, 3);
        let col_specs = parse_col_spec_pairs(args.get(4));
        Ok(res_to_sv(
            datagen::generate_ipc(out_path, total_rows, row_group_size, master_seed, col_specs)
                .map(|r| arrow_ref_to_sv(&r)),
        ))
    });

    reg.register("DataGen", "generate_stream_chunks", |_ctx, args| {
        let out_dir = arg_str(args, 0);
        let total_rows = arg_u64(args, 1);
        let chunk_rows = arg_u64(args, 2);
        let master_seed = arg_u64(args, 3);
        let col_specs = parse_col_spec_pairs(args.get(4));
        Ok(res_to_sv(
            datagen::generate_stream_chunks(out_dir, total_rows, chunk_rows, master_seed, col_specs)
                .map(|refs| {
                    ScriptValue::list(refs.iter().map(arrow_ref_to_sv).collect())
                }),
        ))
    });

    reg.register("DataGen", "odcs_specs", |_ctx, args| {
        let path = arg_str(args, 0);
        Ok(res_to_sv(
            datagen_advanced::parse_odcs_contract_file(&path)
                .map(|tables| ScriptValue::list(tables.into_iter().map(odcs_spec_to_sv).collect())),
        ))
    });

    reg.register("DataGen", "generate_vectors", |_ctx, args| {
        let count = arg_u64(args, 0);
        let dim = usize::try_from(arg_u64(args, 1)).unwrap_or(0);
        let master_seed = arg_u64(args, 2);
        let prefix = arg_str(args, 3);
        let pfx = if prefix.is_empty() { "vec" } else { prefix.as_str() };
        Ok(res_to_sv(
            datagen::generate_vectors(count, dim, master_seed, pfx)
                .map(|pts| ScriptValue::list(pts.into_iter().map(vector_point_to_sv).collect())),
        ))
    });

    reg.register("DataGen", "generate_media_corpus", |_ctx, args| {
        let out_dir = arg_str(args, 0);
        Ok(res_to_sv(datagen::generate_media_corpus(out_dir).map(
            |assets| ScriptValue::list(assets.into_iter().map(asset_to_sv).collect()),
        )))
    });

    reg.register("DataGen", "column_specs", |_ctx, _args| {
        Ok(ScriptValue::list(
            datagen::column_specs_catalog()
                .into_iter()
                .map(col_spec_doc_to_sv)
                .collect(),
        ))
    });
}

#[cfg(feature = "lakehouse")]
#[allow(clippy::too_many_lines)]
fn register_lakehouse(reg: &mut HostRegistry, session: &LakehouseSession) {
    // In-memory synthetic table generation directly into a Data.* handle
    let s = session.clone();
    reg.register("DataGen", "generate_table", move |_ctx, args| {
        let total_rows = arg_u64(args, 0);
        let row_group_size = arg_u64(args, 1);
        let master_seed = arg_u64(args, 2);
        let col_specs = parse_col_spec_pairs(args.get(3));
        let res = datagen::generate_batches(total_rows, row_group_size, master_seed, col_specs)
            .and_then(|(schema, batches)| s.insert(TableSlot { schema, batches }))
            .map(ScriptValue::U64);
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "generate_relational", move |_ctx, args| {
        let seed = arg_u64(args, 0);
        let defs = parse_relational_defs(args.get(1));
        let res = generate_relational_tables(seed, &defs).and_then(|tables| {
            let mut out: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
            for (name, (schema, batches)) in tables {
                let id = s.insert(TableSlot { schema, batches })?;
                out.insert(Arc::from(name), ScriptValue::U64(id));
            }
            Ok(ScriptValue::record(out))
        });
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "generate_timeseries", move |_ctx, args| {
        let res = parse_timeseries_spec(args.first())
            .and_then(|spec| generate_timeseries_batches(&spec))
            .and_then(|(schema, batches)| s.insert(TableSlot { schema, batches }))
            .map(ScriptValue::U64);
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "inject_anomalies", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let seed = arg_u64(args, 1);
        let rules = parse_anomaly_rules(args.get(2));
        let res = s
            .get(handle)
            .and_then(|slot| inject_anomalies_batches(&slot.schema, &slot.batches, seed, &rules))
            .and_then(|(schema, batches)| s.insert(TableSlot { schema, batches }))
            .map(ScriptValue::U64);
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "from_odcs", move |_ctx, args| {
        let path = arg_str(args, 0);
        let rows = arg_u64(args, 1);
        let seed = arg_u64(args, 2);
        let res = generate_from_odcs_file(&path, rows, seed)
            .and_then(|(_, schema, batches)| s.insert(TableSlot { schema, batches }))
            .map(ScriptValue::U64);
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "profile", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let res = s
            .get(handle)
            .and_then(|slot| profile_batches(&slot.schema, &slot.batches))
            .map(|cols| ScriptValue::list(cols.into_iter().map(col_profile_to_sv).collect()));
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "clone_stats", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let rows = arg_u64(args, 1);
        let seed = arg_u64(args, 2);
        let res = s
            .get(handle)
            .and_then(|slot| clone_stats_batches(&slot.schema, &slot.batches, rows, seed))
            .and_then(|(schema, batches)| s.insert(TableSlot { schema, batches }))
            .map(ScriptValue::U64);
        Ok(res_to_sv(res))
    });

    let s = session.clone();
    reg.register("DataGen", "diff_profiles", move |_ctx, args| {
        let handle_a = arg_u64(args, 0);
        let handle_b = arg_u64(args, 1);
        let res = s.get(handle_a).and_then(|slot_a| {
            let slot_b = s.get(handle_b)?;
            diff_table_profiles(
                &slot_a.schema,
                &slot_a.batches,
                &slot_b.schema,
                &slot_b.batches,
            )
            .map(|diffs| ScriptValue::list(diffs.into_iter().map(col_diff_to_sv).collect()))
        });
        Ok(res_to_sv(res))
    });

    // Readers
    let s = session.clone();
    reg.register("Data", "read_parquet", move |_ctx, args| {
        let path = arg_str(args, 0);
        Ok(res_to_sv(s.read_parquet(&path).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "read_csv", move |_ctx, args| {
        let path = arg_str(args, 0);
        Ok(res_to_sv(s.read_csv(&path).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "read_json", move |_ctx, args| {
        let path = arg_str(args, 0);
        Ok(res_to_sv(s.read_json(&path).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "read_ipc", move |_ctx, args| {
        let path = arg_str(args, 0);
        Ok(res_to_sv(s.read_ipc(&path).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "read_delta", move |_ctx, args| {
        let uri = arg_str(args, 0);
        Ok(res_to_sv(s.read_delta(&uri, None).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "read_delta_version", move |_ctx, args| {
        let uri = arg_str(args, 0);
        let version = arg_u64(args, 1);
        Ok(res_to_sv(
            s.read_delta(&uri, Some(version)).map(ScriptValue::U64),
        ))
    });

    let s = session.clone();
    reg.register("Data", "read_iceberg_metadata", move |_ctx, args| {
        let metadata_location = arg_str(args, 0);
        Ok(res_to_sv(
            s.read_iceberg_metadata(&metadata_location)
                .map(ScriptValue::U64),
        ))
    });

    let s = session.clone();
    reg.register("Data", "read_iceberg_rest", move |_ctx, args| {
        let catalog_uri = arg_str(args, 0);
        let namespace = arg_str(args, 1);
        let table = arg_str(args, 2);
        Ok(res_to_sv(
            s.read_iceberg_rest(&catalog_uri, &namespace, &table)
                .map(ScriptValue::U64),
        ))
    });

    // Writers
    let s = session.clone();
    reg.register("Data", "write_parquet", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let path = arg_str(args, 1);
        Ok(res_to_sv(
            s.write_parquet(handle, &path).map(file_write_to_sv),
        ))
    });

    let s = session.clone();
    reg.register("Data", "write_csv", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let path = arg_str(args, 1);
        Ok(res_to_sv(s.write_csv(handle, &path).map(file_write_to_sv)))
    });

    let s = session.clone();
    reg.register("Data", "write_json", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let path = arg_str(args, 1);
        Ok(res_to_sv(
            s.write_json(handle, &path).map(file_write_to_sv),
        ))
    });

    let s = session.clone();
    reg.register("Data", "write_ipc", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let path = arg_str(args, 1);
        Ok(res_to_sv(
            s.write_ipc(handle, &path).map(|r| arrow_ref_to_sv(&r)),
        ))
    });

    let s = session.clone();
    reg.register("Data", "write_delta", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let uri = arg_str(args, 1);
        let mode = arg_str(args, 2);
        Ok(res_to_sv(
            s.write_delta(handle, &uri, &mode).map(delta_write_to_sv),
        ))
    });

    let s = session.clone();
    reg.register("Data", "write_iceberg_local", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let table_dir = arg_str(args, 1);
        Ok(res_to_sv(
            s.write_iceberg_local(handle, &table_dir)
                .map(iceberg_write_to_sv),
        ))
    });

    let s = session.clone();
    reg.register("Data", "write_iceberg_rest", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let catalog_uri = arg_str(args, 1);
        let namespace = arg_str(args, 2);
        let table = arg_str(args, 3);
        Ok(res_to_sv(
            s.write_iceberg_rest(handle, &catalog_uri, &namespace, &table)
                .map(iceberg_write_to_sv),
        ))
    });

    // Vectorized DataFusion SQL & inspection
    let s = session.clone();
    reg.register("Data", "sql", move |_ctx, args| {
        let tables = parse_table_bindings(args.first());
        let sql = arg_str(args, 1);
        Ok(res_to_sv(s.sql(&tables, &sql).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "schema", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        Ok(res_to_sv(s.schema(handle).map(|cols| {
            ScriptValue::list(cols.into_iter().map(col_schema_to_sv).collect())
        })))
    });

    let s = session.clone();
    reg.register("Data", "count", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        Ok(res_to_sv(s.count(handle).map(ScriptValue::U64)))
    });

    let s = session.clone();
    reg.register("Data", "head", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let limit = arg_usize_or(args, 1, 20);
        Ok(res_to_sv(s.head_json(handle, limit).map(|rows| {
            ScriptValue::list(rows.into_iter().map(json_map_to_sv).collect())
        })))
    });

    let s = session.clone();
    reg.register("Data", "show", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        let limit = arg_usize_or(args, 1, 20);
        Ok(res_to_sv(s.show(handle, limit).map(ScriptValue::str)))
    });

    let s = session.clone();
    reg.register("Data", "delta_history", move |_ctx, args| {
        let uri = arg_str(args, 0);
        let limit = args.get(1).and_then(sv_opt_usize);
        Ok(res_to_sv(s.delta_history(&uri, limit).map(|commits| {
            ScriptValue::list(commits.into_iter().map(delta_commit_to_sv).collect())
        })))
    });

    let s = session.clone();
    reg.register("Data", "iceberg_snapshots", move |_ctx, args| {
        let metadata_location = arg_str(args, 0);
        Ok(res_to_sv(
            s.iceberg_snapshots(&metadata_location).map(|snaps| {
                ScriptValue::list(snaps.into_iter().map(iceberg_snap_to_sv).collect())
            }),
        ))
    });

    let s = session.clone();
    reg.register("Data", "iceberg_rest_snapshots", move |_ctx, args| {
        let catalog_uri = arg_str(args, 0);
        let namespace = arg_str(args, 1);
        let table = arg_str(args, 2);
        Ok(res_to_sv(
            s.iceberg_rest_snapshots(&catalog_uri, &namespace, &table)
                .map(|snaps| {
                    ScriptValue::list(snaps.into_iter().map(iceberg_snap_to_sv).collect())
                }),
        ))
    });

    let s = session.clone();
    reg.register("Data", "drop", move |_ctx, args| {
        let handle = arg_u64(args, 0);
        Ok(res_to_sv(s.drop_handle(handle).map(ScriptValue::Bool)))
    });
}

// ===========================================================================
// ScriptValue marshaling helpers
// ===========================================================================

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

#[cfg(feature = "lakehouse")]
fn sv_opt_usize(v: &ScriptValue) -> Option<usize> {
    match v {
        ScriptValue::U64(n) if *n > 0 => usize::try_from(*n).ok(),
        ScriptValue::I64(n) if *n > 0 => usize::try_from(*n).ok(),
        _ => None,
    }
}

#[cfg(feature = "lakehouse")]
fn arg_usize_or(args: &[ScriptValue], idx: usize, default: usize) -> usize {
    args.get(idx).and_then(sv_opt_usize).unwrap_or(default)
}

#[cfg(feature = "lakehouse")]
fn parse_table_bindings(arg: Option<&ScriptValue>) -> Vec<(String, u64)> {
    match arg {
        Some(ScriptValue::Record(map)) => map
            .iter()
            .filter_map(|(k, v)| match v {
                ScriptValue::U64(h) => Some((k.to_string(), *h)),
                ScriptValue::I64(h) => u64::try_from(*h).ok().map(|u| (k.to_string(), u)),
                _ => None,
            })
            .collect(),
        Some(ScriptValue::List(items)) => items
            .iter()
            .filter_map(|item| match item {
                ScriptValue::Tuple(pair) if pair.len() == 2 => {
                    let h = match &pair[1] {
                        ScriptValue::U64(u) => *u,
                        ScriptValue::I64(i) => u64::try_from(*i).ok()?,
                        _ => return None,
                    };
                    Some((sv_str(&pair[0]), h))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(feature = "lakehouse")]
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

#[cfg(feature = "lakehouse")]
fn json_map_to_sv(map: BTreeMap<String, serde_json::Value>) -> ScriptValue {
    let mut out: BTreeMap<Arc<str>, ScriptValue> = BTreeMap::new();
    for (k, v) in map {
        out.insert(Arc::from(k), json_val_to_sv(v));
    }
    ScriptValue::record(out)
}

#[cfg(feature = "lakehouse")]
fn file_write_to_sv(s: FileWriteSummary) -> ScriptValue {
    record([
        ("path", ScriptValue::str(s.path)),
        ("rows", ScriptValue::U64(s.rows)),
        ("bytes", ScriptValue::U64(s.bytes)),
    ])
}

#[cfg(feature = "lakehouse")]
fn delta_write_to_sv(s: DeltaWriteSummary) -> ScriptValue {
    record([
        ("uri", ScriptValue::str(s.uri)),
        ("version", ScriptValue::U64(s.version)),
        ("rows", ScriptValue::U64(s.rows)),
    ])
}

#[cfg(feature = "lakehouse")]
fn iceberg_write_to_sv(s: IcebergWriteSummary) -> ScriptValue {
    record([
        ("location", ScriptValue::str(s.location)),
        ("metadata_location", ScriptValue::str(s.metadata_location)),
        ("snapshot_id", ScriptValue::I64(s.snapshot_id)),
        ("rows", ScriptValue::U64(s.rows)),
        ("files", ScriptValue::U64(s.files)),
    ])
}

#[cfg(feature = "lakehouse")]
fn col_schema_to_sv(c: ColumnSchema) -> ScriptValue {
    record([
        ("name", ScriptValue::str(c.name)),
        ("data_type", ScriptValue::str(c.data_type)),
        ("nullable", ScriptValue::Bool(c.nullable)),
    ])
}

#[cfg(feature = "lakehouse")]
fn delta_commit_to_sv(c: DeltaCommitEntry) -> ScriptValue {
    record([
        ("version", ScriptValue::U64(c.version)),
        ("timestamp_ms", ScriptValue::I64(c.timestamp_ms)),
        ("operation", ScriptValue::str(c.operation)),
        ("user_name", ScriptValue::str(c.user_name)),
    ])
}

#[cfg(feature = "lakehouse")]
fn iceberg_snap_to_sv(s: IcebergSnapshotEntry) -> ScriptValue {
    record([
        ("snapshot_id", ScriptValue::I64(s.snapshot_id)),
        ("parent_snapshot_id", ScriptValue::I64(s.parent_snapshot_id)),
        ("timestamp_ms", ScriptValue::I64(s.timestamp_ms)),
        ("operation", ScriptValue::str(s.operation)),
        ("manifest_list", ScriptValue::str(s.manifest_list)),
    ])
}

fn asset_to_sv(a: GeneratedAsset) -> ScriptValue {
    record([
        ("rel_path", ScriptValue::str(a.rel_path)),
        ("bytes", ScriptValue::U64(a.bytes)),
    ])
}

fn vector_point_to_sv(p: VectorPoint) -> ScriptValue {
    record([
        ("id", ScriptValue::U64(p.id)),
        (
            "vector",
            ScriptValue::list(p.vector.into_iter().map(ScriptValue::F64).collect()),
        ),
        (
            "payload",
            record([
                ("label", ScriptValue::str(p.label)),
                ("bucket", ScriptValue::str(p.bucket)),
            ]),
        ),
    ])
}

#[cfg(feature = "lakehouse")]
fn col_profile_to_sv(p: ColumnProfile) -> ScriptValue {
    record([
        ("column", ScriptValue::str(p.column)),
        ("data_type", ScriptValue::str(p.data_type)),
        ("rows", ScriptValue::U64(p.rows)),
        ("nulls", ScriptValue::U64(p.nulls)),
        ("null_pct", ScriptValue::F64(p.null_pct)),
        ("distinct", ScriptValue::U64(p.distinct)),
        ("min", ScriptValue::str(p.min)),
        ("max", ScriptValue::str(p.max)),
        ("mean", ScriptValue::F64(p.mean)),
        ("stddev", ScriptValue::F64(p.stddev)),
        ("p50", ScriptValue::F64(p.p50)),
        ("p95", ScriptValue::F64(p.p95)),
        ("p99", ScriptValue::F64(p.p99)),
        ("top_values", ScriptValue::str(p.top_values)),
        ("inferred_spec", ScriptValue::str(p.inferred_spec)),
    ])
}

#[cfg(feature = "lakehouse")]
fn col_diff_to_sv(d: ColumnProfileDiff) -> ScriptValue {
    record([
        ("column", ScriptValue::str(d.column)),
        ("rows_a", ScriptValue::U64(d.rows_a)),
        ("rows_b", ScriptValue::U64(d.rows_b)),
        ("null_pct_a", ScriptValue::F64(d.null_pct_a)),
        ("null_pct_b", ScriptValue::F64(d.null_pct_b)),
        ("null_pct_delta", ScriptValue::F64(d.null_pct_delta)),
        ("mean_delta_pct", ScriptValue::F64(d.mean_delta_pct)),
        ("p95_delta_pct", ScriptValue::F64(d.p95_delta_pct)),
        ("distinct_a", ScriptValue::U64(d.distinct_a)),
        ("distinct_b", ScriptValue::U64(d.distinct_b)),
        ("drift_status", ScriptValue::str(d.drift_status)),
    ])
}

fn col_spec_doc_to_sv(d: ColSpecDoc) -> ScriptValue {
    record([
        ("spec", ScriptValue::str(d.spec)),
        ("arrow_type", ScriptValue::str(d.arrow_type)),
        ("description", ScriptValue::str(d.description)),
        ("example", ScriptValue::str(d.example)),
    ])
}

fn odcs_spec_to_sv(t: OdcsTableSpec) -> ScriptValue {
    record([
        ("table", ScriptValue::str(t.table)),
        ("physical_name", ScriptValue::str(t.physical_name)),
        (
            "columns",
            ScriptValue::list(
                t.columns
                    .into_iter()
                    .map(|(n, s)| ScriptValue::tuple(vec![ScriptValue::str(n), ScriptValue::str(s)]))
                    .collect(),
            ),
        ),
    ])
}

#[cfg(feature = "lakehouse")]
fn sv_f64(v: &ScriptValue) -> Option<f64> {
    match v {
        ScriptValue::F64(f) => Some(*f),
        #[allow(clippy::cast_precision_loss)]
        ScriptValue::I64(i) => Some(*i as f64),
        #[allow(clippy::cast_precision_loss)]
        ScriptValue::U64(u) => Some(*u as f64),
        _ => None,
    }
}

#[cfg(feature = "lakehouse")]
fn sv_i64(v: &ScriptValue) -> Option<i64> {
    match v {
        ScriptValue::I64(i) => Some(*i),
        ScriptValue::U64(u) => i64::try_from(*u).ok(),
        _ => None,
    }
}

#[cfg(feature = "lakehouse")]
fn sv_u64(v: &ScriptValue) -> Option<u64> {
    match v {
        ScriptValue::U64(u) => Some(*u),
        ScriptValue::I64(i) => u64::try_from(*i).ok(),
        _ => None,
    }
}

#[cfg(feature = "lakehouse")]
fn parse_relational_defs(arg: Option<&ScriptValue>) -> Vec<RelationalTableDef> {
    let Some(ScriptValue::List(items)) = arg else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let ScriptValue::Record(map) = item else {
                return None;
            };
            let name = map.get("name").map(sv_str)?;
            let rows = map.get("rows").and_then(sv_u64).unwrap_or(0);
            let columns = parse_col_spec_pairs(map.get("columns"));
            Some(RelationalTableDef {
                name,
                rows,
                columns,
            })
        })
        .collect()
}

#[cfg(feature = "lakehouse")]
fn parse_timeseries_spec(arg: Option<&ScriptValue>) -> Result<TimeSeriesSpec, String> {
    let Some(ScriptValue::Record(map)) = arg else {
        return Err("DataGen.generate_timeseries! expects a spec record".to_owned());
    };
    let series: Vec<String> = match map.get("series") {
        Some(ScriptValue::List(items)) => items.iter().map(sv_str).collect(),
        _ => vec!["S1".to_owned()],
    };
    let start_ms = if let Some(iso_val) = map.get("start_iso") {
        let iso = sv_str(iso_val);
        let ts: jiff::Timestamp = iso
            .parse()
            .map_err(|e| format!("generate_timeseries invalid start_iso `{iso}`: {e}"))?;
        ts.as_millisecond()
    } else {
        map.get("start_ms")
            .and_then(sv_i64)
            .unwrap_or(1_735_689_600_000)
    };
    let step_ms = map.get("step_ms").and_then(sv_i64).unwrap_or(60_000);
    let points = map.get("points").and_then(sv_u64).unwrap_or(100);
    let seed = map.get("seed").and_then(sv_u64).unwrap_or(42);
    let base_value = map.get("base_value").and_then(sv_f64).unwrap_or(100.0);
    let drift = map.get("drift").and_then(sv_f64).unwrap_or(0.0);
    let volatility = map.get("volatility").and_then(sv_f64).unwrap_or(1.0);
    let seasonality_amp = map.get("seasonality_amp").and_then(sv_f64).unwrap_or(0.0);
    let seasonality_period = map
        .get("seasonality_period")
        .and_then(sv_f64)
        .unwrap_or(24.0);
    let anomaly_rate = map.get("anomaly_rate").and_then(sv_f64).unwrap_or(0.0);

    let regimes: Vec<RegimeShift> = match map.get("regimes") {
        Some(ScriptValue::List(items)) => items
            .iter()
            .filter_map(|item| {
                let ScriptValue::Record(rm) = item else {
                    return None;
                };
                Some(RegimeShift {
                    at_step: rm.get("at_step").and_then(sv_u64).unwrap_or(0),
                    drift_delta: rm.get("drift_delta").and_then(sv_f64).unwrap_or(0.0),
                    vol_mult: rm.get("vol_mult").and_then(sv_f64).unwrap_or(1.0),
                    level_shift: rm.get("level_shift").and_then(sv_f64).unwrap_or(0.0),
                })
            })
            .collect(),
        _ => Vec::new(),
    };

    Ok(TimeSeriesSpec {
        series,
        start_ms,
        step_ms,
        points,
        seed,
        base_value,
        drift,
        volatility,
        seasonality_amp,
        seasonality_period,
        regimes,
        anomaly_rate,
    })
}

#[cfg(feature = "lakehouse")]
fn parse_anomaly_rules(arg: Option<&ScriptValue>) -> Vec<AnomalyRule> {
    let Some(ScriptValue::List(items)) = arg else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let ScriptValue::Record(map) = item else {
                return None;
            };
            let kind = map.get("kind").map(sv_str).unwrap_or_default();
            let rate = map.get("rate").and_then(sv_f64).unwrap_or(0.05);
            match kind.as_str() {
                "null_spike" => Some(AnomalyRule::NullSpike {
                    column: map.get("column").map(sv_str).unwrap_or_default(),
                    rate,
                }),
                "duplicates" => Some(AnomalyRule::Duplicates { rate }),
                "outliers" => Some(AnomalyRule::Outliers {
                    column: map.get("column").map(sv_str).unwrap_or_default(),
                    rate,
                    factor: map.get("factor").and_then(sv_f64).unwrap_or(10.0),
                }),
                "corrupt_values" => Some(AnomalyRule::CorruptValues {
                    column: map.get("column").map(sv_str).unwrap_or_default(),
                    rate,
                    bad_value: map
                        .get("bad_value")
                        .map_or_else(|| "CORRUPT".to_owned(), sv_str),
                }),
                "late_arrival" => Some(AnomalyRule::LateArrival {
                    column: map.get("column").map(sv_str).unwrap_or_default(),
                    rate,
                    delay_ms: map
                        .get("delay_ms")
                        .and_then(sv_i64)
                        .unwrap_or(86_400_000),
                }),
                _ => None,
            }
        })
        .collect()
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

#[cfg(all(test, feature = "lakehouse"))]
mod tests {
    use super::*;
    use crate::temp;

    #[test]
    fn lakehouse_roundtrips_csv_sql_parquet_delta_iceberg_json_and_arrow_ipc() {
        temp::with_dir("roc-forge-lakehouse-".into(), |dir| {
            let session = LakehouseSession::new();

            // 1. Seed CSV & read into Arrow handle
            let csv_in = format!("{dir}/trades.csv");
            std::fs::write(
                &csv_in,
                "id,desk,notional\n1,Rates,1000.5\n2,Credit,500.0\n3,Rates,250.5\n",
            )
            .expect("write csv");
            let h_csv = session.read_csv(&csv_in).expect("read_csv");
            assert_eq!(session.count(h_csv).expect("count"), 3);

            // 2. Vectorized DataFusion SQL aggregation
            let h_agg = session
                .sql(
                    &[("trades".to_owned(), h_csv)],
                    "SELECT desk, COUNT(*) AS cnt, SUM(notional) AS total_notional \
                     FROM trades GROUP BY desk ORDER BY desk",
                )
                .expect("DataFusion SQL");
            assert_eq!(session.count(h_agg).expect("agg count"), 2);
            let preview = session.show(h_agg, 10).expect("show");
            assert!(preview.contains("Credit"));
            assert!(preview.contains("Rates"));

            // 3. Parquet roundtrip
            let pq_path = format!("{dir}/agg.parquet");
            let pq_sum = session.write_parquet(h_agg, &pq_path).expect("write_parquet");
            assert_eq!(pq_sum.rows, 2);
            let h_pq = session.read_parquet(&pq_path).expect("read_parquet");
            assert_eq!(session.count(h_pq).expect("pq count"), 2);

            // 4. Delta Lake write (v0) + append (v1) + time-travel + history
            let delta_dir = format!("{dir}/delta_trades");
            let d0 = session
                .write_delta(h_csv, &delta_dir, "overwrite")
                .expect("write_delta v0");
            assert_eq!(d0.version, 0);
            let d1 = session
                .write_delta(h_csv, &delta_dir, "append")
                .expect("write_delta v1");
            assert_eq!(d1.version, 1);

            let h_delta_latest = session.read_delta(&delta_dir, None).expect("read_delta");
            assert_eq!(session.count(h_delta_latest).expect("delta latest"), 6);
            let h_delta_v0 = session
                .read_delta(&delta_dir, Some(0))
                .expect("read_delta time-travel v0");
            assert_eq!(session.count(h_delta_v0).expect("delta v0"), 3);

            let history = session
                .delta_history(&delta_dir, None)
                .expect("delta_history");
            assert_eq!(history.len(), 2);

            // 5. Apache Iceberg v2 local write + direct metadata read + snapshots
            let ice_dir = format!("{dir}/iceberg_agg");
            let ice_sum = session
                .write_iceberg_local(h_agg, &ice_dir)
                .expect("write_iceberg_local");
            assert_eq!(ice_sum.rows, 2);
            assert!(ice_sum.files >= 1);
            assert!(ice_sum.metadata_location.ends_with(".metadata.json"));

            let h_ice = session
                .read_iceberg_metadata(&ice_sum.metadata_location)
                .expect("read_iceberg_metadata");
            assert_eq!(session.count(h_ice).expect("iceberg count"), 2);
            let snaps = session
                .iceberg_snapshots(&ice_sum.metadata_location)
                .expect("iceberg_snapshots");
            assert_eq!(snaps.len(), 1);
            assert_eq!(snaps[0].snapshot_id, ice_sum.snapshot_id);

            // 6. NDJSON & Arrow IPC handoff roundtrip
            let json_path = format!("{dir}/agg.ndjson");
            let j_sum = session.write_json(h_ice, &json_path).expect("write_json");
            assert_eq!(j_sum.rows, 2);
            let h_json = session.read_json(&json_path).expect("read_json");
            assert_eq!(session.count(h_json).expect("json count"), 2);

            let ipc_path = format!("{dir}/agg.arrow");
            let ipc_ref = session.write_ipc(h_ice, &ipc_path).expect("write_ipc");
            assert_eq!(ipc_ref.rows, 2);
            let h_ipc = session.read_ipc(&ipc_ref.path).expect("read_ipc");
            assert_eq!(session.count(h_ipc).expect("ipc count"), 2);

            let rows = session.head_json(h_ipc, 5).expect("head_json");
            assert_eq!(rows.len(), 2);

            assert!(session.drop_handle(h_ipc).expect("drop"));
            assert!(!session.drop_handle(h_ipc).expect("drop second time"));
            Ok::<(), String>(())
        })
        .expect("temp dir ok");
    }
}
