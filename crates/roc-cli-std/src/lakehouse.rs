//! Arrow 58 + Apache `DataFusion` 53.1 + Parquet 58 + Delta Lake 0.32 + Apache Iceberg 0.10
//! columnar lakehouse engine backing the `Data.*` scripting extension.
//!
//! All tabular datasets are stored in session-scoped [`TableSlot`] handles (`u64`) inside the
//! extension process so zero table rows ever cross the NDJSON stdio control plane. Cross-extension
//! handoffs (`Sqlite`, `Pg`, `Kafka`) use zero-copy Arrow IPC files (`ArrowRef`).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arrow_array::RecordBatch;
use arrow_cast::cast;
use arrow_csv::WriterBuilder as CsvWriterBuilder;
use arrow_json::LineDelimitedWriter as JsonLineWriter;
use arrow_schema::SchemaRef;
use datafusion::datasource::MemTable;
use datafusion::execution::context::SessionContext;
use datafusion::prelude::{CsvReadOptions, JsonReadOptions, ParquetReadOptions};
use deltalake::DeltaTable;
use deltalake::operations::collect_sendable_stream;
use deltalake::protocol::SaveMode;
use futures_util::TryStreamExt;
use iceberg::arrow::{arrow_schema_to_schema_auto_assign_ids, schema_to_arrow_schema};
use iceberg::io::{
    FileIO, FileIOBuilder, S3_ACCESS_KEY_ID, S3_ENDPOINT, S3_PATH_STYLE_ACCESS, S3_REGION,
    S3_SECRET_ACCESS_KEY, S3_SESSION_TOKEN,
};
use iceberg::memory::{MEMORY_CATALOG_WAREHOUSE, MemoryCatalogBuilder};
use iceberg::spec::{DataFileFormat, TableMetadata};
use iceberg::table::Table;
use iceberg::transaction::{ApplyTransactionAction, Transaction};
use iceberg::writer::base_writer::data_file_writer::DataFileWriterBuilder;
use iceberg::writer::file_writer::ParquetWriterBuilder;
use iceberg::writer::file_writer::location_generator::{
    DefaultFileNameGenerator, DefaultLocationGenerator,
};
use iceberg::writer::file_writer::rolling_writer::RollingFileWriterBuilder;
use iceberg::writer::partitioning::unpartitioned_writer::UnpartitionedWriter;
use iceberg::{Catalog, CatalogBuilder, NamespaceIdent, Runtime as IcebergRuntime, TableCreation, TableIdent};
use iceberg_catalog_rest::{REST_CATALOG_PROP_URI, RestCatalog, RestCatalogBuilder};
use iceberg_storage_opendal::OpenDalResolvingStorageFactory;
use object_store::aws::AmazonS3Builder;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use url::Url;

use crate::arrow_ipc::{
    ArrowRef, batches_head_json, format_batches_table, read_batches_ipc, write_batches_ipc,
};

/// In-memory columnar Arrow table slot held inside a [`LakehouseSession`].
#[derive(Debug, Clone)]
pub struct TableSlot {
    /// Canonical Arrow schema for all batches in this slot.
    pub schema: SchemaRef,
    /// Columnar Arrow record batches.
    pub batches: Vec<RecordBatch>,
}

impl TableSlot {
    /// Total row count across all batches.
    pub fn row_count(&self) -> u64 {
        self.batches
            .iter()
            .map(|b| u64::try_from(b.num_rows()).unwrap_or(0))
            .sum()
    }
}

/// Summary returned after writing a file format (Parquet, CSV, JSON).
#[derive(Debug, Clone)]
pub struct FileWriteSummary {
    pub path: String,
    pub rows: u64,
    pub bytes: u64,
}

/// Summary returned after writing to a Delta Lake table.
#[derive(Debug, Clone)]
pub struct DeltaWriteSummary {
    pub uri: String,
    pub version: u64,
    pub rows: u64,
}

/// Summary returned after committing to an Apache Iceberg table.
#[derive(Debug, Clone)]
pub struct IcebergWriteSummary {
    pub location: String,
    pub metadata_location: String,
    pub snapshot_id: i64,
    pub rows: u64,
    pub files: u64,
}

/// Column metadata descriptor returned by `Data.schema!`.
#[derive(Debug, Clone)]
pub struct ColumnSchema {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

/// Delta Lake commit history entry returned by `Data.delta_history!`.
#[derive(Debug, Clone)]
pub struct DeltaCommitEntry {
    pub version: u64,
    pub timestamp_ms: i64,
    pub operation: String,
    pub user_name: String,
}

/// Apache Iceberg snapshot entry returned by `Data.iceberg_snapshots!`.
#[derive(Debug, Clone)]
pub struct IcebergSnapshotEntry {
    pub snapshot_id: i64,
    pub parent_snapshot_id: i64,
    pub timestamp_ms: i64,
    pub operation: String,
    pub manifest_list: String,
}

/// Session-scoped registry of columnar Arrow [`TableSlot`] handles.
#[derive(Clone, Default)]
pub struct LakehouseSession {
    slots: Arc<Mutex<BTreeMap<u64, TableSlot>>>,
    next_id: Arc<AtomicU64>,
}

impl LakehouseSession {
    /// Creates a new empty lakehouse handle session.
    pub fn new() -> Self {
        Self {
            slots: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Inserts a [`TableSlot`] and returns its opaque handle ID.
    pub fn insert(&self, slot: TableSlot) -> Result<u64, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut map = self
            .slots
            .lock()
            .map_err(|_| "lakehouse handle table lock poisoned".to_owned())?;
        map.insert(id, slot);
        Ok(id)
    }

    /// Clones a [`TableSlot`] by handle ID (`Arc`-backed buffers, O(1) clone).
    pub fn get(&self, id: u64) -> Result<TableSlot, String> {
        let map = self
            .slots
            .lock()
            .map_err(|_| "lakehouse handle table lock poisoned".to_owned())?;
        map.get(&id)
            .cloned()
            .ok_or_else(|| format!("unknown Data table handle `{id}`"))
    }

    /// Drops a table handle from the session, freeing its Arrow buffers.
    pub fn drop_handle(&self, id: u64) -> Result<bool, String> {
        let mut map = self
            .slots
            .lock()
            .map_err(|_| "lakehouse handle table lock poisoned".to_owned())?;
        Ok(map.remove(&id).is_some())
    }

    // -----------------------------------------------------------------------
    // Readers
    // -----------------------------------------------------------------------

    /// Reads a Parquet file or directory (local path or `s3://` URI) via `DataFusion`.
    pub fn read_parquet(&self, path: &str) -> Result<u64, String> {
        let slot = crate::runtime().block_on(async {
            let ctx = build_datafusion_ctx_for_uri(path)?;
            let df = ctx
                .read_parquet(path, ParquetReadOptions::default())
                .await
                .map_err(|e| format!("read_parquet `{path}`: {e}"))?;
            collect_df_slot(df).await
        })?;
        self.insert(slot)
    }

    /// Reads a CSV file or directory (with header inference) via `DataFusion`.
    pub fn read_csv(&self, path: &str) -> Result<u64, String> {
        let slot = crate::runtime().block_on(async {
            let ctx = build_datafusion_ctx_for_uri(path)?;
            let df = ctx
                .read_csv(path, CsvReadOptions::new().has_header(true))
                .await
                .map_err(|e| format!("read_csv `{path}`: {e}"))?;
            collect_df_slot(df).await
        })?;
        self.insert(slot)
    }

    /// Reads a newline-delimited JSON (`.json`, `.ndjson`, `.jsonl`) file via `DataFusion`.
    pub fn read_json(&self, path: &str) -> Result<u64, String> {
        let slot = crate::runtime().block_on(async {
            let ctx = build_datafusion_ctx_for_uri(path)?;
            let mut opts = JsonReadOptions::default();
            let ext_owned;
            if let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) {
                ext_owned = format!(".{ext}");
                opts = opts.file_extension(ext_owned.as_str());
            }
            let df = ctx
                .read_json(path, opts)
                .await
                .map_err(|e| format!("read_json `{path}`: {e}"))?;
            collect_df_slot(df).await
        })?;
        self.insert(slot)
    }

    /// Reads a zero-copy Arrow IPC file (`.arrow` / `.ipc`) into a table handle.
    pub fn read_ipc(&self, path: &str) -> Result<u64, String> {
        let (schema, batches) = read_batches_ipc(path)?;
        self.insert(TableSlot { schema, batches })
    }

    /// Reads a Delta Lake table (latest version or specific `version` for time-travel).
    pub fn read_delta(&self, uri: &str, version: Option<u64>) -> Result<u64, String> {
        let slot = crate::runtime().block_on(async {
            let url = normalize_delta_url(uri)?;
            let opts = delta_env_storage_options(&url);
            let mut table = if opts.is_empty() {
                DeltaTable::try_from_url(url)
                    .await
                    .map_err(|e| format!("read_delta open `{uri}`: {e}"))?
            } else {
                DeltaTable::try_from_url_with_storage_options(url, opts)
                    .await
                    .map_err(|e| format!("read_delta open `{uri}`: {e}"))?
            };
            if let Some(ver) = version {
                table
                    .load_version(ver)
                    .await
                    .map_err(|e| format!("read_delta load_version({ver}) `{uri}`: {e}"))?;
            }
            let (_tbl, stream) = table
                .scan_table()
                .await
                .map_err(|e| format!("read_delta scan `{uri}`: {e}"))?;
            let batches: Vec<RecordBatch> = collect_sendable_stream(stream)
                .await
                .map_err(|e| format!("read_delta collect `{uri}`: {e}"))?;
            Ok::<TableSlot, String>(slot_from_batches(batches))
        })?;
        self.insert(slot)
    }

    /// Reads an Apache Iceberg table directly from a local or `s3://` `metadata.json` file.
    pub fn read_iceberg_metadata(&self, metadata_location: &str) -> Result<u64, String> {
        let slot = crate::runtime().block_on(async {
            let table = load_iceberg_metadata_table(metadata_location).await?;
            scan_iceberg_table(&table).await
        })?;
        self.insert(slot)
    }

    /// Reads an Apache Iceberg table through an Iceberg REST Catalog.
    pub fn read_iceberg_rest(
        &self,
        catalog_uri: &str,
        namespace: &str,
        table_name: &str,
    ) -> Result<u64, String> {
        let slot = crate::runtime().block_on(async {
            let catalog = connect_iceberg_rest(catalog_uri).await?;
            let ident = build_table_ident(namespace, table_name)?;
            let table = catalog
                .load_table(&ident)
                .await
                .map_err(|e| format!("iceberg rest load_table `{namespace}.{table_name}`: {e}"))?;
            scan_iceberg_table(&table).await
        })?;
        self.insert(slot)
    }

    // -----------------------------------------------------------------------
    // Writers
    // -----------------------------------------------------------------------

    /// Writes a table handle to a Zstd-compressed Parquet file.
    pub fn write_parquet(&self, handle: u64, path: &str) -> Result<FileWriteSummary, String> {
        let slot = self.get(handle)?;
        ensure_parent_dir(path)?;
        let file = File::create(path).map_err(|e| format!("write_parquet create `{path}`: {e}"))?;
        let level = ZstdLevel::try_new(3).map_err(|e| format!("zstd level: {e}"))?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(level))
            .build();
        let mut writer = ArrowWriter::try_new(file, Arc::clone(&slot.schema), Some(props))
            .map_err(|e| format!("write_parquet init `{path}`: {e}"))?;
        for batch in &slot.batches {
            writer
                .write(batch)
                .map_err(|e| format!("write_parquet batch `{path}`: {e}"))?;
        }
        writer
            .close()
            .map_err(|e| format!("write_parquet close `{path}`: {e}"))?;
        let bytes = fs::metadata(path).map_or(0, |m| m.len());
        Ok(FileWriteSummary {
            path: path.to_owned(),
            rows: slot.row_count(),
            bytes,
        })
    }

    /// Writes a table handle to an RFC-4180 CSV file with headers.
    pub fn write_csv(&self, handle: u64, path: &str) -> Result<FileWriteSummary, String> {
        let slot = self.get(handle)?;
        ensure_parent_dir(path)?;
        let file = File::create(path).map_err(|e| format!("write_csv create `{path}`: {e}"))?;
        let mut writer = CsvWriterBuilder::new().with_header(true).build(file);
        for batch in &slot.batches {
            writer
                .write(batch)
                .map_err(|e| format!("write_csv batch `{path}`: {e}"))?;
        }
        drop(writer);
        let bytes = fs::metadata(path).map_or(0, |m| m.len());
        Ok(FileWriteSummary {
            path: path.to_owned(),
            rows: slot.row_count(),
            bytes,
        })
    }

    /// Writes a table handle to a newline-delimited JSON (NDJSON) file.
    pub fn write_json(&self, handle: u64, path: &str) -> Result<FileWriteSummary, String> {
        let slot = self.get(handle)?;
        ensure_parent_dir(path)?;
        let file = File::create(path).map_err(|e| format!("write_json create `{path}`: {e}"))?;
        let mut writer = JsonLineWriter::new(file);
        let refs: Vec<&RecordBatch> = slot.batches.iter().collect();
        writer
            .write_batches(&refs)
            .map_err(|e| format!("write_json batches `{path}`: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("write_json finish `{path}`: {e}"))?;
        let bytes = fs::metadata(path).map_or(0, |m| m.len());
        Ok(FileWriteSummary {
            path: path.to_owned(),
            rows: slot.row_count(),
            bytes,
        })
    }

    /// Writes a table handle to a zero-copy Arrow IPC file (`ArrowRef`).
    pub fn write_ipc(&self, handle: u64, path: &str) -> Result<ArrowRef, String> {
        let slot = self.get(handle)?;
        write_batches_ipc(path, &slot.schema, &slot.batches)
    }

    /// Writes a table handle to a Delta Lake table (`mode`: `"append"` or `"overwrite"`).
    pub fn write_delta(
        &self,
        handle: u64,
        uri: &str,
        mode: &str,
    ) -> Result<DeltaWriteSummary, String> {
        let slot = self.get(handle)?;
        let save_mode = match mode.to_ascii_lowercase().as_str() {
            "" | "append" => SaveMode::Append,
            "overwrite" => SaveMode::Overwrite,
            "error" | "error_if_exists" => SaveMode::ErrorIfExists,
            "ignore" => SaveMode::Ignore,
            other => {
                return Err(format!(
                    "write_delta: unsupported mode `{other}` (expected append, overwrite, error, or ignore)"
                ));
            }
        };
        let rows = slot.row_count();
        let batches = normalize_batches_for_delta(&slot.batches)?;

        crate::runtime().block_on(async {
            if !uri.contains("://") {
                fs::create_dir_all(uri)
                    .map_err(|e| format!("write_delta mkdir `{uri}`: {e}"))?;
            }
            let url = normalize_delta_url(uri)?;
            let opts = delta_env_storage_options(&url);
            let table = if opts.is_empty() {
                DeltaTable::try_from_url(url.clone())
                    .await
                    .map_err(|e| format!("write_delta init `{uri}`: {e}"))?
            } else {
                DeltaTable::try_from_url_with_storage_options(url.clone(), opts)
                    .await
                    .map_err(|e| format!("write_delta init `{uri}`: {e}"))?
            };
            let level = ZstdLevel::try_new(3).map_err(|e| format!("zstd level: {e}"))?;
            let writer_props = WriterProperties::builder()
                .set_compression(Compression::ZSTD(level))
                .build();
            let updated = table
                .write(batches)
                .with_save_mode(save_mode)
                .with_writer_properties(writer_props)
                .await
                .map_err(|e| format!("write_delta `{uri}`: {e}"))?;
            let version = updated.version().unwrap_or(0);
            Ok(DeltaWriteSummary {
                uri: url.to_string(),
                version,
                rows,
            })
        })
    }

    /// Writes a table handle as a self-contained local/S3 Apache Iceberg v2 table, returning
    /// its written `metadata_location` (readable via `Data.read_iceberg_metadata!`).
    pub fn write_iceberg_local(
        &self,
        handle: u64,
        table_dir: &str,
    ) -> Result<IcebergWriteSummary, String> {
        let slot = self.get(handle)?;
        let rows = slot.row_count();
        crate::runtime().block_on(async {
            let location = normalize_iceberg_dir_url(table_dir)?;
            let mut props = iceberg_env_s3_props();
            props.insert(MEMORY_CATALOG_WAREHOUSE.to_owned(), location.clone());
            let catalog = MemoryCatalogBuilder::default()
                .with_storage_factory(Arc::new(OpenDalResolvingStorageFactory::new()))
                .load("local", props)
                .await
                .map_err(|e| format!("write_iceberg_local catalog init: {e}"))?;

            let ns = NamespaceIdent::new("local".to_owned());
            catalog
                .create_namespace(&ns, HashMap::new())
                .await
                .map_err(|e| format!("write_iceberg_local create_namespace: {e}"))?;

            let iceberg_schema = arrow_schema_to_schema_auto_assign_ids(&slot.schema)
                .map_err(|e| format!("write_iceberg_local schema convert: {e}"))?;
            let creation = TableCreation::builder()
                .name("table".to_owned())
                .location(location.clone())
                .schema(iceberg_schema)
                .properties(HashMap::new())
                .build();
            let table = catalog
                .create_table(&ns, creation)
                .await
                .map_err(|e| format!("write_iceberg_local create_table: {e}"))?;

            let (committed, file_count) =
                append_batches_to_iceberg(&catalog, table, &slot.batches).await?;
            let metadata_location = committed
                .metadata_location()
                .map_or_else(String::new, ToOwned::to_owned);
            let snapshot_id = committed
                .metadata()
                .current_snapshot_id()
                .unwrap_or_default();

            Ok(IcebergWriteSummary {
                location,
                metadata_location,
                snapshot_id,
                rows,
                files: file_count,
            })
        })
    }

    /// Writes/appends a table handle to an Apache Iceberg table managed by a REST Catalog
    /// (creating the namespace and table automatically if they do not exist yet).
    pub fn write_iceberg_rest(
        &self,
        handle: u64,
        catalog_uri: &str,
        namespace: &str,
        table_name: &str,
    ) -> Result<IcebergWriteSummary, String> {
        let slot = self.get(handle)?;
        let rows = slot.row_count();
        crate::runtime().block_on(async {
            let catalog = connect_iceberg_rest(catalog_uri).await?;
            let ns = build_namespace_ident(namespace)?;
            if !catalog
                .namespace_exists(&ns)
                .await
                .map_err(|e| format!("iceberg rest namespace_exists `{namespace}`: {e}"))?
            {
                catalog
                    .create_namespace(&ns, HashMap::new())
                    .await
                    .map_err(|e| format!("iceberg rest create_namespace `{namespace}`: {e}"))?;
            }

            let ident = TableIdent::new(ns.clone(), table_name.to_owned());
            let table = if catalog
                .table_exists(&ident)
                .await
                .map_err(|e| format!("iceberg rest table_exists `{namespace}.{table_name}`: {e}"))?
            {
                catalog
                    .load_table(&ident)
                    .await
                    .map_err(|e| format!("iceberg rest load_table: {e}"))?
            } else {
                let iceberg_schema = arrow_schema_to_schema_auto_assign_ids(&slot.schema)
                    .map_err(|e| format!("iceberg rest schema convert: {e}"))?;
                let creation = TableCreation::builder()
                    .name(table_name.to_owned())
                    .schema(iceberg_schema)
                    .properties(HashMap::new())
                    .build();
                catalog
                    .create_table(&ns, creation)
                    .await
                    .map_err(|e| format!("iceberg rest create_table `{namespace}.{table_name}`: {e}"))?
            };

            let (committed, file_count) =
                append_batches_to_iceberg(&catalog, table, &slot.batches).await?;
            let metadata_location = committed
                .metadata_location()
                .map_or_else(String::new, ToOwned::to_owned);
            let snapshot_id = committed
                .metadata()
                .current_snapshot_id()
                .unwrap_or_default();

            Ok(IcebergWriteSummary {
                location: committed.metadata().location().to_owned(),
                metadata_location,
                snapshot_id,
                rows,
                files: file_count,
            })
        })
    }

    // -----------------------------------------------------------------------
    // Vectorized DataFusion SQL & Inspection
    // -----------------------------------------------------------------------

    /// Executes a vectorized `DataFusion` SQL query over named table handles, returning a new handle.
    pub fn sql(&self, tables: &[(String, u64)], sql: &str) -> Result<u64, String> {
        let mut resolved = Vec::with_capacity(tables.len());
        for (name, handle) in tables {
            resolved.push((name.clone(), self.get(*handle)?));
        }

        let result_slot = crate::runtime().block_on(async {
            let ctx = SessionContext::new();
            for (name, slot) in resolved {
                let mem = MemTable::try_new(Arc::clone(&slot.schema), vec![slot.batches])
                    .map_err(|e| format!("Data.sql register `{name}`: {e}"))?;
                ctx.register_table(name.as_str(), Arc::new(mem))
                    .map_err(|e| format!("Data.sql register_table `{name}`: {e}"))?;
            }
            let df = ctx
                .sql(sql)
                .await
                .map_err(|e| format!("Data.sql parse/plan: {e}"))?;
            collect_df_slot(df).await
        })?;
        self.insert(result_slot)
    }

    /// Returns column descriptors (`name`, `data_type`, `nullable`) for a table handle.
    pub fn schema(&self, handle: u64) -> Result<Vec<ColumnSchema>, String> {
        let slot = self.get(handle)?;
        Ok(slot
            .schema
            .fields()
            .iter()
            .map(|f| ColumnSchema {
                name: f.name().clone(),
                data_type: f.data_type().to_string(),
                nullable: f.is_nullable(),
            })
            .collect())
    }

    /// Returns the total row count for a table handle.
    pub fn count(&self, handle: u64) -> Result<u64, String> {
        Ok(self.get(handle)?.row_count())
    }

    /// Returns the first `limit` rows as ordered JSON object maps.
    pub fn head_json(
        &self,
        handle: u64,
        limit: usize,
    ) -> Result<Vec<BTreeMap<String, serde_json::Value>>, String> {
        let slot = self.get(handle)?;
        batches_head_json(&slot.batches, limit)
    }

    /// Formats up to `limit` rows of a table handle as a NuShell-style Unicode box table.
    pub fn show(&self, handle: u64, limit: usize) -> Result<String, String> {
        let slot = self.get(handle)?;
        format_batches_table(&slot.batches, limit)
    }

    /// Lists commit history of a Delta Lake table.
    pub fn delta_history(
        &self,
        uri: &str,
        limit: Option<usize>,
    ) -> Result<Vec<DeltaCommitEntry>, String> {
        crate::runtime().block_on(async {
            let url = normalize_delta_url(uri)?;
            let opts = delta_env_storage_options(&url);
            let table = if opts.is_empty() {
                DeltaTable::try_from_url(url)
                    .await
                    .map_err(|e| format!("delta_history open `{uri}`: {e}"))?
            } else {
                DeltaTable::try_from_url_with_storage_options(url, opts)
                    .await
                    .map_err(|e| format!("delta_history open `{uri}`: {e}"))?
            };
            let latest = table.version().unwrap_or(0);
            let commits: Vec<DeltaCommitEntry> = table
                .history(limit)
                .await
                .map_err(|e| format!("delta_history `{uri}`: {e}"))?
                .enumerate()
                .map(|(idx, c)| DeltaCommitEntry {
                    version: latest.saturating_sub(u64::try_from(idx).unwrap_or(0)),
                    timestamp_ms: c.timestamp.unwrap_or(0),
                    operation: c.operation.unwrap_or_default(),
                    user_name: c.user_name.unwrap_or_default(),
                })
                .collect();
            Ok(commits)
        })
    }

    /// Lists snapshots of an Apache Iceberg table directly from a local or `s3://` `metadata.json`.
    pub fn iceberg_snapshots(
        &self,
        metadata_location: &str,
    ) -> Result<Vec<IcebergSnapshotEntry>, String> {
        crate::runtime().block_on(async {
            let table = load_iceberg_metadata_table(metadata_location).await?;
            Ok(extract_iceberg_snapshots(&table))
        })
    }

    /// Lists snapshots of an Apache Iceberg table via a REST Catalog.
    pub fn iceberg_rest_snapshots(
        &self,
        catalog_uri: &str,
        namespace: &str,
        table_name: &str,
    ) -> Result<Vec<IcebergSnapshotEntry>, String> {
        crate::runtime().block_on(async {
            let catalog = connect_iceberg_rest(catalog_uri).await?;
            let ident = build_table_ident(namespace, table_name)?;
            let table = catalog
                .load_table(&ident)
                .await
                .map_err(|e| format!("iceberg rest load_table: {e}"))?;
            Ok(extract_iceberg_snapshots(&table))
        })
    }
}

// ===========================================================================
// Internal Helpers
// ===========================================================================

fn ensure_parent_dir(path: &str) -> Result<(), String> {
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create parent dir `{}`: {e}", parent.display()))?;
    }
    Ok(())
}

async fn collect_df_slot(df: datafusion::dataframe::DataFrame) -> Result<TableSlot, String> {
    let schema = Arc::new(df.schema().as_arrow().clone());
    let batches = df
        .collect()
        .await
        .map_err(|e| format!("datafusion collect: {e}"))?;
    Ok(TableSlot { schema, batches })
}

fn slot_from_batches(batches: Vec<RecordBatch>) -> TableSlot {
    let schema = batches
        .first()
        .map_or_else(|| Arc::new(arrow_schema::Schema::empty()), RecordBatch::schema);
    TableSlot { schema, batches }
}

/// Builds a `DataFusion` `SessionContext`, registering an S3/RustFS `ObjectStore` automatically
/// when `uri` uses the `s3://` or `s3a://` scheme.
fn build_datafusion_ctx_for_uri(uri: &str) -> Result<SessionContext, String> {
    let ctx = SessionContext::new();
    if uri.starts_with("s3://") || uri.starts_with("s3a://") {
        let parsed = Url::parse(uri).map_err(|e| format!("invalid s3 uri `{uri}`: {e}"))?;
        let bucket = parsed
            .host_str()
            .ok_or_else(|| format!("missing bucket in s3 uri `{uri}`"))?;
        let mut builder = AmazonS3Builder::from_env().with_bucket_name(bucket);
        if let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL")
            && !endpoint.is_empty()
        {
            builder = builder.with_endpoint(&endpoint);
            if endpoint.starts_with("http://") {
                builder = builder.with_allow_http(true);
            }
            builder = builder.with_virtual_hosted_style_request(false);
        }
        let store = builder
            .build()
            .map_err(|e| format!("build S3 object_store for `{uri}`: {e}"))?;
        let store_url = Url::parse(&format!("{}://{bucket}", parsed.scheme()))
            .map_err(|e| format!("s3 store url: {e}"))?;
        ctx.register_object_store(&store_url, Arc::new(store));
    }
    Ok(ctx)
}

/// Normalizes a bare local path or URI into a `Url` suitable for `deltalake`.
fn normalize_delta_url(uri: &str) -> Result<Url, String> {
    if uri.contains("://") {
        Url::parse(uri).map_err(|e| format!("invalid Delta URI `{uri}`: {e}"))
    } else {
        let abs = to_abs_path(uri)?;
        Url::from_directory_path(&abs)
            .map_err(|()| format!("failed to convert `{}` to file:// URL", abs.display()))
    }
}

/// Collects S3/RustFS storage options from standard AWS env vars for `deltalake`.
fn delta_env_storage_options(url: &Url) -> HashMap<String, String> {
    let mut opts = HashMap::new();
    if matches!(url.scheme(), "s3" | "s3a") {
        if let Ok(v) = std::env::var("AWS_ENDPOINT_URL")
            && !v.is_empty()
        {
            if v.starts_with("http://") {
                opts.insert("aws_allow_http".to_owned(), "true".to_owned());
            }
            opts.insert("aws_endpoint_url".to_owned(), v);
            opts.insert("aws_virtual_hosted_style_request".to_owned(), "false".to_owned());
        }
        if let Ok(v) = std::env::var("AWS_ACCESS_KEY_ID") {
            opts.insert("aws_access_key_id".to_owned(), v);
        }
        if let Ok(v) = std::env::var("AWS_SECRET_ACCESS_KEY") {
            opts.insert("aws_secret_access_key".to_owned(), v);
        }
        if let Ok(v) = std::env::var("AWS_REGION") {
            opts.insert("aws_region".to_owned(), v);
        }
        if let Ok(v) = std::env::var("AWS_ALLOW_HTTP") {
            opts.insert("aws_allow_http".to_owned(), v);
        }
        if let Ok(v) = std::env::var("AWS_S3_ALLOW_UNSAFE_RENAME") {
            opts.insert("aws_s3_allow_unsafe_rename".to_owned(), v);
        }
    }
    opts
}

/// Converts `DataFusion` `Utf8View`/`BinaryView` columns into `Utf8`/`Binary` so Delta Lake
/// and Iceberg writers always receive universally supported Arrow types.
fn normalize_batches_for_delta(batches: &[RecordBatch]) -> Result<Vec<RecordBatch>, String> {
    batches.iter().map(cast_views_to_standard).collect()
}

fn cast_views_to_standard(batch: &RecordBatch) -> Result<RecordBatch, String> {
    let mut needs_cast = false;
    let new_fields: Vec<Arc<arrow_schema::Field>> = batch
        .schema()
        .fields()
        .iter()
        .map(|f| match f.data_type() {
            arrow_schema::DataType::Utf8View => {
                needs_cast = true;
                Arc::new(arrow_schema::Field::new(
                    f.name(),
                    arrow_schema::DataType::Utf8,
                    f.is_nullable(),
                ))
            }
            arrow_schema::DataType::BinaryView => {
                needs_cast = true;
                Arc::new(arrow_schema::Field::new(
                    f.name(),
                    arrow_schema::DataType::Binary,
                    f.is_nullable(),
                ))
            }
            _ => Arc::clone(f),
        })
        .collect();
    if !needs_cast {
        return Ok(batch.clone());
    }
    let new_schema = Arc::new(arrow_schema::Schema::new(new_fields));
    let cols: Result<Vec<_>, _> = batch
        .columns()
        .iter()
        .zip(new_schema.fields().iter())
        .map(|(col, field)| {
            if col.data_type() == field.data_type() {
                Ok(Arc::clone(col))
            } else {
                cast(col, field.data_type())
                    .map_err(|e| format!("cast column `{}` to {:?}: {e}", field.name(), field.data_type()))
            }
        })
        .collect();
    RecordBatch::try_new(new_schema, cols?)
        .map_err(|e| format!("rebuild normalized batch: {e}"))
}

fn to_abs_path(raw: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        Ok(p)
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .map_err(|e| format!("resolve cwd for `{raw}`: {e}"))
    }
}

fn normalize_iceberg_file_url(path: &str) -> Result<String, String> {
    if path.contains("://") {
        Ok(path.to_owned())
    } else {
        let abs = to_abs_path(path)?;
        Url::from_file_path(&abs)
            .map(Into::into)
            .map_err(|()| format!("failed to convert `{}` to file:// URL", abs.display()))
    }
}

fn normalize_iceberg_dir_url(dir: &str) -> Result<String, String> {
    if dir.contains("://") {
        Ok(dir.trim_end_matches('/').to_owned())
    } else {
        let abs = to_abs_path(dir)?;
        fs::create_dir_all(&abs)
            .map_err(|e| format!("create Iceberg directory `{}`: {e}", abs.display()))?;
        Url::from_directory_path(&abs)
            .map(|u| u.as_str().trim_end_matches('/').to_owned())
            .map_err(|()| format!("failed to convert `{}` to file:// URL", abs.display()))
    }
}

fn iceberg_env_s3_props() -> HashMap<String, String> {
    let mut props = HashMap::new();
    if let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL")
        && !endpoint.is_empty()
    {
        props.insert(S3_ENDPOINT.to_owned(), endpoint);
        props.insert(S3_PATH_STYLE_ACCESS.to_owned(), "true".to_owned());
    }
    if let Ok(v) = std::env::var("AWS_ACCESS_KEY_ID") {
        props.insert(S3_ACCESS_KEY_ID.to_owned(), v);
    }
    if let Ok(v) = std::env::var("AWS_SECRET_ACCESS_KEY") {
        props.insert(S3_SECRET_ACCESS_KEY.to_owned(), v);
    }
    if let Ok(v) = std::env::var("AWS_SESSION_TOKEN") {
        props.insert(S3_SESSION_TOKEN.to_owned(), v);
    }
    if let Ok(v) = std::env::var("AWS_REGION") {
        props.insert(S3_REGION.to_owned(), v);
    }
    if let Ok(v) = std::env::var("AWS_S3_PATH_STYLE_ACCESS") {
        props.insert(S3_PATH_STYLE_ACCESS.to_owned(), v);
    }
    props
}

fn build_iceberg_file_io() -> FileIO {
    FileIOBuilder::new(Arc::new(OpenDalResolvingStorageFactory::new()))
        .with_props(iceberg_env_s3_props())
        .build()
}

async fn load_iceberg_metadata_table(metadata_location: &str) -> Result<Table, String> {
    let file_io = build_iceberg_file_io();
    let url = normalize_iceberg_file_url(metadata_location)?;
    let metadata = TableMetadata::read_from(&file_io, &url)
        .await
        .map_err(|e| format!("read Iceberg metadata `{metadata_location}`: {e}"))?;
    let ident = TableIdent::from_strs(["static", "table"])
        .map_err(|e| format!("iceberg ident: {e}"))?;
    let runtime = IcebergRuntime::try_current()
        .map_err(|e| format!("iceberg runtime init: {e}"))?;
    Table::builder()
        .file_io(file_io)
        .metadata(metadata)
        .metadata_location(url)
        .identifier(ident)
        .runtime(runtime)
        .readonly(true)
        .build()
        .map_err(|e| format!("build Iceberg static table `{metadata_location}`: {e}"))
}

async fn connect_iceberg_rest(catalog_uri: &str) -> Result<RestCatalog, String> {
    let mut props = iceberg_env_s3_props();
    props.insert(REST_CATALOG_PROP_URI.to_owned(), catalog_uri.to_owned());
    if let Ok(warehouse) = std::env::var("ICEBERG_WAREHOUSE")
        && !warehouse.is_empty()
    {
        props.insert("warehouse".to_owned(), warehouse);
    }
    if let Ok(token) = std::env::var("ICEBERG_REST_TOKEN")
        && !token.is_empty()
    {
        props.insert("token".to_owned(), token);
    }
    RestCatalogBuilder::default()
        .with_storage_factory(Arc::new(OpenDalResolvingStorageFactory::new()))
        .load("rest", props)
        .await
        .map_err(|e| format!("connect Iceberg REST catalog `{catalog_uri}`: {e}"))
}

fn build_namespace_ident(namespace: &str) -> Result<NamespaceIdent, String> {
    let parts: Vec<String> = namespace
        .split('.')
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if parts.is_empty() {
        return Err("Iceberg namespace must not be empty".to_owned());
    }
    NamespaceIdent::from_vec(parts).map_err(|e| format!("invalid Iceberg namespace `{namespace}`: {e}"))
}

fn build_table_ident(namespace: &str, table_name: &str) -> Result<TableIdent, String> {
    let ns = build_namespace_ident(namespace)?;
    Ok(TableIdent::new(ns, table_name.to_owned()))
}

async fn scan_iceberg_table(table: &Table) -> Result<TableSlot, String> {
    let arrow_schema = Arc::new(
        schema_to_arrow_schema(table.metadata().current_schema())
            .map_err(|e| format!("iceberg schema_to_arrow: {e}"))?,
    );
    if table.metadata().current_snapshot().is_none() {
        return Ok(TableSlot {
            schema: arrow_schema,
            batches: Vec::new(),
        });
    }
    let scan = table
        .scan()
        .build()
        .map_err(|e| format!("iceberg scan build: {e}"))?;
    let stream = scan
        .to_arrow()
        .await
        .map_err(|e| format!("iceberg scan to_arrow: {e}"))?;
    let batches: Vec<RecordBatch> = stream
        .try_collect()
        .await
        .map_err(|e| format!("iceberg scan collect: {e}"))?;
    let schema = batches
        .first()
        .map_or(arrow_schema, RecordBatch::schema);
    Ok(TableSlot { schema, batches })
}

async fn append_batches_to_iceberg<C: Catalog>(
    catalog: &C,
    table: Table,
    batches: &[RecordBatch],
) -> Result<(Table, u64), String> {
    let iceberg_schema = Arc::clone(table.metadata().current_schema());
    let target_arrow_schema = Arc::new(
        schema_to_arrow_schema(&iceberg_schema)
            .map_err(|e| format!("iceberg target arrow schema: {e}"))?,
    );

    let location_gen = DefaultLocationGenerator::new(table.metadata())
        .map_err(|e| format!("iceberg location generator: {e}"))?;
    let unique_prefix = format!(
        "roc-forge-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let file_name_gen =
        DefaultFileNameGenerator::new(unique_prefix, None, DataFileFormat::Parquet);
    let level = ZstdLevel::try_new(3).map_err(|e| format!("zstd level: {e}"))?;
    let writer_props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(level))
        .build();
    let parquet_builder = ParquetWriterBuilder::new(writer_props, iceberg_schema);
    let rolling_builder = RollingFileWriterBuilder::new_with_default_file_size(
        parquet_builder,
        table.file_io().clone(),
        location_gen,
        file_name_gen,
    );
    let data_file_builder = DataFileWriterBuilder::new(rolling_builder);
    let mut writer = UnpartitionedWriter::new(data_file_builder);

    for batch in batches {
        if batch.num_rows() == 0 {
            continue;
        }
        let aligned = align_batch_to_schema(batch, &target_arrow_schema)?;
        writer
            .write(aligned)
            .await
            .map_err(|e| format!("iceberg write batch: {e}"))?;
    }
    let data_files = writer
        .close()
        .await
        .map_err(|e| format!("iceberg close writer: {e}"))?;
    let file_count = u64::try_from(data_files.len()).unwrap_or(0);
    if data_files.is_empty() {
        return Ok((table, 0));
    }

    let tx = Transaction::new(&table);
    let action = tx.fast_append().add_data_files(data_files);
    let tx = action
        .apply(tx)
        .map_err(|e| format!("iceberg fast_append apply: {e}"))?;
    let committed = tx
        .commit(catalog)
        .await
        .map_err(|e| format!("iceberg commit: {e}"))?;
    Ok((committed, file_count))
}

fn align_batch_to_schema(
    batch: &RecordBatch,
    target_schema: &SchemaRef,
) -> Result<RecordBatch, String> {
    let mut cols = Vec::with_capacity(target_schema.fields().len());
    for target_field in target_schema.fields() {
        let col_idx = batch
            .schema()
            .index_of(target_field.name())
            .map_err(|e| format!("column `{}` missing from batch: {e}", target_field.name()))?;
        let col = batch.column(col_idx);
        if col.data_type() == target_field.data_type() {
            cols.push(Arc::clone(col));
        } else {
            let casted = cast(col, target_field.data_type()).map_err(|e| {
                format!(
                    "cast column `{}` from {:?} to {:?}: {e}",
                    target_field.name(),
                    col.data_type(),
                    target_field.data_type()
                )
            })?;
            cols.push(casted);
        }
    }
    RecordBatch::try_new(Arc::clone(target_schema), cols)
        .map_err(|e| format!("align RecordBatch to Iceberg schema: {e}"))
}

fn extract_iceberg_snapshots(table: &Table) -> Vec<IcebergSnapshotEntry> {
    table
        .metadata()
        .snapshots()
        .map(|snap| IcebergSnapshotEntry {
            snapshot_id: snap.snapshot_id(),
            parent_snapshot_id: snap.parent_snapshot_id().unwrap_or(-1),
            timestamp_ms: snap.timestamp_ms(),
            operation: snap.summary().operation.as_str().to_owned(),
            manifest_list: snap.manifest_list().to_owned(),
        })
        .collect()
}
