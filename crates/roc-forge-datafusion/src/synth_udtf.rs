//! Streaming Apache DataFusion 56 virtual tables (`dxp.synth.*`) and parameterized UDTFs
//! (`synth_table`, `synth_values`, `synth_corpora`) backed by `roc-forge-datagen` and pure Roc 0.1.0.
//!
//! Features:
//! - True streaming multi-partition `ExecutionPlan` (`8,192`-row Arrow `RecordBatch` chunks)
//! - Projection pushdown with automatic intra-row dependency closure
//! - `LIMIT` pushdown (`SELECT * FROM dxp.synth.trades LIMIT 25` generates only 25 rows!)
//! - Coordinate-addressed SplitMix64 + Philox4x32-10 determinism across any partition count
//! - O(1)-memory foreign-key synthesis across related virtual tables
//! - Tier 2 custom pure-Roc generator, check-digit, and validation-guard execution

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};

use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, Int64Builder, StringBuilder,
    TimestampMillisecondBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use async_trait::async_trait;
use datafusion::catalog::{Session, TableFunctionImpl};
use datafusion::common::{DataFusionError, Result as DfResult, ScalarValue};
use datafusion::datasource::{MemTable, TableProvider, TableType};
use datafusion::execution::context::SessionContext;
use datafusion::execution::{RecordBatchStream, SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::Expr;
use datafusion::physical_expr::EquivalenceProperties;
use datafusion::physical_plan::execution_plan::{Boundedness, EmissionType};
use datafusion::physical_plan::{
    DisplayAs, DisplayFormatType, ExecutionPlan, Partitioning, PhysicalExpr, PlanProperties,
};
use datafusion::common::tree_node::TreeNodeRecursion;
use futures::Stream;
use roc_forge_datagen::{
    EvalContext, FaultConfig, NoopRocHook, SynthArrowType, SynthValue, TableGenSpec, ValueGen,
    builtin_value_generator, evaluate_row, get_builtin_corpus, list_builtin_corpora,
    sample_standalone_value,
};
use roc_forge_eval::datagen_dsl::{
    CompiledRocSynthBundle, RocEvalHook, compile_roc_synth_module,
};
use roc_forge_hir::{Int64Mode, ProjectConfig};
use roc_forge_script::{
    Authorized, CapabilityProfile, EvalBudget, HostRegistry, ScriptContext, ScriptPipeline,
};
use roc_forge_sql::CalendarRegistry;

use crate::calendar_udtf::VersionedCalendarRegistry;

/// Default streaming Arrow batch size per partition poll.
pub const DEFAULT_SYNTH_BATCH_SIZE: usize = 8_192;

/// Hard default safety ceiling on rows requested via `synth_table` / `synth_values` UDTFs.
pub const DEFAULT_MAX_SYNTH_ROWS: u64 = 10_000_000;

/// Canonical SQL UDTF names registered by [`register_synth_functions`] (exported for federated routers).
pub const SYNTH_SQL_FUNCTION_NAMES: &[&str] = &["synth_table", "synth_values", "synth_corpora"];

/// Snapshot of registered synthetic tables and custom value generators.
#[derive(Debug, Clone, Default)]
pub struct SynthRegistrySnapshot {
    pub epoch: u64,
    pub tables: BTreeMap<String, TableGenSpec>,
    pub value_gens: BTreeMap<String, (ValueGen, Option<String>)>,
    pub modules: BTreeMap<String, String>,
}

/// Thread-safe, epoch-versioned registry of Roc synthetic table & value generators.
#[derive(Debug)]
pub struct VersionedSynthRegistry {
    inner: RwLock<SynthRegistryInner>,
    calendars: Arc<VersionedCalendarRegistry>,
    epoch: AtomicU64,
    max_rows_cap: AtomicU64,
}

#[derive(Debug, Default)]
struct SynthRegistryInner {
    tables: BTreeMap<String, TableGenSpec>,
    /// Named value generators: `name -> (ValueGen, optional originating module_name)`.
    value_gens: BTreeMap<String, (ValueGen, Option<String>)>,
    /// Originating Roc module source keyed by module name.
    modules: BTreeMap<String, String>,
}

impl VersionedSynthRegistry {
    /// Creates an empty registry linked to `calendars`.
    #[must_use]
    pub fn new(calendars: Arc<VersionedCalendarRegistry>) -> Self {
        Self {
            inner: RwLock::new(SynthRegistryInner::default()),
            calendars,
            epoch: AtomicU64::new(1),
            max_rows_cap: AtomicU64::new(DEFAULT_MAX_SYNTH_ROWS),
        }
    }

    /// Returns the linked [`VersionedCalendarRegistry`].
    #[must_use]
    pub fn calendars(&self) -> Arc<VersionedCalendarRegistry> {
        Arc::clone(&self.calendars)
    }

    /// Sets the safety row ceiling for UDTF invocations.
    pub fn set_max_rows_cap(&self, max_rows: u64) {
        self.max_rows_cap.store(max_rows.max(1), Ordering::Release);
    }

    /// Current row safety ceiling.
    #[must_use]
    pub fn max_rows_cap(&self) -> u64 {
        self.max_rows_cap.load(Ordering::Acquire)
    }

    /// Monotonic generation counter bumped on every registration/removal.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Compiles a pure Roc 0.1.0 generator module, runs all `expect` tests, and registers every
    /// exported [`TableGenSpec`] and named [`ValueGen`] atomically.
    pub fn register_roc_module(
        &self,
        module_name: &str,
        source: &str,
    ) -> Result<CompiledRocSynthBundle, String> {
        let bundle = compile_roc_synth_module(module_name, source, EvalBudget::data_udf_default())?;
        {
            let mut guard = self
                .inner
                .write()
                .map_err(|_| "synth registry lock poisoned".to_owned())?;
            guard
                .modules
                .insert(module_name.to_owned(), source.to_owned());
            for tbl in &bundle.tables {
                guard.tables.insert(tbl.name.clone(), tbl.clone());
            }
            for (vname, vg) in &bundle.value_gens {
                guard
                    .value_gens
                    .insert(vname.clone(), (vg.clone(), Some(module_name.to_owned())));
            }
        }
        self.epoch.fetch_add(1, Ordering::AcqRel);
        Ok(bundle)
    }

    /// Registers an already-validated [`TableGenSpec`] directly.
    pub fn register_table(&self, spec: TableGenSpec) -> Result<u64, String> {
        spec.validate().map_err(|e| e.to_string())?;
        {
            let mut guard = self
                .inner
                .write()
                .map_err(|_| "synth registry lock poisoned".to_owned())?;
            if let (Some(m), Some(src)) = (&spec.roc_module, &spec.roc_source) {
                guard.modules.insert(m.clone(), src.clone());
            }
            guard.tables.insert(spec.name.clone(), spec);
        }
        Ok(self.epoch.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Removes a registered virtual table generator by name.
    pub fn remove_table(&self, table_name: &str) -> bool {
        let removed = self
            .inner
            .write()
            .ok()
            .is_some_and(|mut g| g.tables.remove(table_name).is_some());
        if removed {
            self.epoch.fetch_add(1, Ordering::AcqRel);
        }
        removed
    }

    /// Looks up a registered table spec by name.
    #[must_use]
    pub fn get_table(&self, name: &str) -> Option<TableGenSpec> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.tables.get(name).cloned())
    }

    /// Looks up a named value generator (user-defined Roc generator first, then built-in types).
    #[must_use]
    pub fn resolve_value_gen(&self, name: &str) -> Option<(ValueGen, Option<(String, String)>)> {
        if let Ok(g) = self.inner.read()
            && let Some((vg, mod_name)) = g.value_gens.get(name)
        {
            let mod_src = mod_name
                .as_ref()
                .and_then(|m| g.modules.get(m).map(|s| (m.clone(), s.clone())));
            return Some((vg.clone(), mod_src));
        }
        builtin_value_generator(name).map(|vg| (vg, None))
    }

    /// Returns a consistent point-in-time snapshot of all tables, value generators, and modules.
    #[must_use]
    pub fn snapshot(&self) -> SynthRegistrySnapshot {
        let ep = self.epoch();
        self.inner
            .read()
            .map_or_else(
                |_| SynthRegistrySnapshot {
                    epoch: ep,
                    ..SynthRegistrySnapshot::default()
                },
                |g| SynthRegistrySnapshot {
                    epoch: ep,
                    tables: g.tables.clone(),
                    value_gens: g.value_gens.clone(),
                    modules: g.modules.clone(),
                },
            )
    }
}

/// Converts a [`SynthArrowType`] to Arrow 60 [`DataType`].
#[must_use]
pub fn synth_type_to_arrow(ty: SynthArrowType) -> DataType {
    match ty {
        SynthArrowType::Int64 => DataType::Int64,
        SynthArrowType::Float64 => DataType::Float64,
        SynthArrowType::Boolean => DataType::Boolean,
        SynthArrowType::Utf8 => DataType::Utf8,
        SynthArrowType::Date32 => DataType::Date32,
        SynthArrowType::TimestampMs => DataType::Timestamp(TimeUnit::Millisecond, None),
    }
}

/// Builds the Arrow [`SchemaRef`] for a [`TableGenSpec`].
#[must_use]
pub fn table_spec_to_arrow_schema(spec: &TableGenSpec) -> SchemaRef {
    let fields: Vec<Field> = spec
        .columns
        .iter()
        .map(|c| {
            Field::new(
                &c.name,
                synth_type_to_arrow(c.arrow_type()),
                c.generator.is_nullable() || true,
            )
        })
        .collect();
    Arc::new(Schema::new(fields))
}

// ===========================================================================
// 1. Streaming Multi-Partition `SynthTableProvider` + `SynthExecutionPlan`
// ===========================================================================

/// Streaming Apache DataFusion 56 [`TableProvider`] that materializes synthetic rows on demand.
pub struct SynthTableProvider {
    spec: TableGenSpec,
    schema: SchemaRef,
    row_count: u64,
    seed: u64,
    faults: FaultConfig,
    fk_tables: Arc<BTreeMap<String, TableGenSpec>>,
    calendars: Arc<CalendarRegistry>,
    batch_size: usize,
}

impl fmt::Debug for SynthTableProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SynthTableProvider")
            .field("table", &self.spec.name)
            .field("row_count", &self.row_count)
            .field("seed", &self.seed)
            .finish()
    }
}

impl SynthTableProvider {
    /// Builds a streaming provider from a validated [`TableGenSpec`] and registry snapshot.
    #[must_use]
    pub fn new(
        spec: TableGenSpec,
        row_count: u64,
        seed: u64,
        faults: FaultConfig,
        fk_tables: Arc<BTreeMap<String, TableGenSpec>>,
        calendars: Arc<CalendarRegistry>,
    ) -> Self {
        let schema = table_spec_to_arrow_schema(&spec);
        Self {
            spec,
            schema,
            row_count,
            seed,
            faults,
            fk_tables,
            calendars,
            batch_size: DEFAULT_SYNTH_BATCH_SIZE,
        }
    }
}

#[async_trait]
impl TableProvider for SynthTableProvider {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&[usize]>,
        _filters: &[Expr],
        limit: Option<usize>,
    ) -> DfResult<Arc<dyn ExecutionPlan>> {
        let proj_indices: Vec<usize> = match projection {
            Some(p) => p.to_vec(),
            None => (0..self.spec.columns.len()).collect(),
        };
        let projected_schema = match projection {
            Some(p) => Arc::new(self.schema.project(p)?),
            None => Arc::clone(&self.schema),
        };
        let eval_order = self
            .spec
            .projected_evaluation_order(&proj_indices)
            .map_err(|e| DataFusionError::Plan(e.to_string()))?;

        // Limit pushdown: if query only asks for LIMIT N, only synthesize N rows!
        let effective_rows = match limit {
            Some(l) => self.row_count.min(u64::try_from(l).unwrap_or(u64::MAX)),
            None => self.row_count,
        };

        let target_parts = state.config().target_partitions().max(1);
        let batch_u64 = u64::try_from(self.batch_size).unwrap_or(8_192).max(1);
        let num_partitions = if effective_rows <= batch_u64 {
            1
        } else {
            let needed = usize::try_from(effective_rows.div_ceil(batch_u64)).unwrap_or(target_parts);
            needed.min(target_parts).max(1)
        };

        let properties = Arc::new(PlanProperties::new(
            EquivalenceProperties::new(Arc::clone(&projected_schema)),
            Partitioning::UnknownPartitioning(num_partitions),
            EmissionType::Incremental,
            Boundedness::Bounded,
        ));

        Ok(Arc::new(SynthExecutionPlan {
            spec: Arc::new(self.spec.clone()),
            projected_schema,
            proj_indices,
            eval_order,
            effective_rows,
            num_partitions,
            seed: self.seed,
            faults: Arc::new(self.faults.clone()),
            fk_tables: Arc::clone(&self.fk_tables),
            calendars: Arc::clone(&self.calendars),
            batch_size: self.batch_size,
            properties,
        }))
    }
}

struct SynthExecutionPlan {
    spec: Arc<TableGenSpec>,
    projected_schema: SchemaRef,
    proj_indices: Vec<usize>,
    eval_order: Vec<usize>,
    effective_rows: u64,
    num_partitions: usize,
    seed: u64,
    faults: Arc<FaultConfig>,
    fk_tables: Arc<BTreeMap<String, TableGenSpec>>,
    calendars: Arc<CalendarRegistry>,
    batch_size: usize,
    properties: Arc<PlanProperties>,
}

impl fmt::Debug for SynthExecutionPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SynthExecutionPlan")
            .field("table", &self.spec.name)
            .field("effective_rows", &self.effective_rows)
            .field("partitions", &self.num_partitions)
            .field("seed", &self.seed)
            .finish()
    }
}

impl DisplayAs for SynthExecutionPlan {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SynthExec: table=dxp.synth.{}, rows={}, seed={}, partitions={}, tier={}, cols={}",
            self.spec.name,
            self.effective_rows,
            self.seed,
            self.num_partitions,
            self.spec.execution_tier(),
            self.proj_indices.len()
        )
    }
}

impl ExecutionPlan for SynthExecutionPlan {
    fn name(&self) -> &'static str {
        "SynthExec"
    }

    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.projected_schema)
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        Vec::new()
    }

    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> DfResult<TreeNodeRecursion>,
    ) -> DfResult<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> DfResult<Arc<dyn ExecutionPlan>> {
        if !children.is_empty() {
            return Err(DataFusionError::Plan(
                "SynthExec is a leaf node and cannot accept children".to_owned(),
            ));
        }
        Ok(self)
    }

    fn execute(
        &self,
        partition: usize,
        _context: Arc<TaskContext>,
    ) -> DfResult<SendableRecordBatchStream> {
        let total = self.effective_rows;
        let parts = u64::try_from(self.num_partitions.max(1)).unwrap_or(1);
        let p_idx = u64::try_from(partition).unwrap_or(0);
        let per_part = total / parts;
        let rem = total % parts;
        let start_row = p_idx * per_part + p_idx.min(rem);
        let end_row = start_row + per_part + u64::from(p_idx < rem);

        // Pre-verify Tier 2 Roc pipeline once per partition if any column uses custom Roc hooks
        let authorized_roc = if self.spec.uses_custom_roc() {
            let mod_name = self.spec.roc_module.as_deref().unwrap_or(&self.spec.name);
            let src = self.spec.roc_source.as_deref().ok_or_else(|| {
                DataFusionError::Execution(format!(
                    "synth table `{}` uses Tier 2 Roc functions but has no attached roc_source",
                    self.spec.name
                ))
            })?;
            let pipe = ScriptPipeline::from_source(mod_name, src)
                .verify(&ProjectConfig::default(), Int64Mode::Number)
                .map_err(|e| DataFusionError::Execution(format!("Roc verify error: {e}")))?
                .authorize(CapabilityProfile::Pure)
                .map_err(|e| DataFusionError::Execution(format!("Roc auth error: {e}")))?;
            Some(Arc::new(pipe))
        } else {
            None
        };

        Ok(Box::pin(SynthPartitionStream {
            spec: Arc::clone(&self.spec),
            projected_schema: Arc::clone(&self.projected_schema),
            proj_indices: self.proj_indices.clone(),
            eval_order: self.eval_order.clone(),
            next_row: start_row,
            end_row,
            seed: self.seed,
            faults: Arc::clone(&self.faults),
            fk_tables: Arc::clone(&self.fk_tables),
            calendars: Arc::clone(&self.calendars),
            batch_size: self.batch_size,
            authorized_roc,
        }))
    }
}

struct SynthPartitionStream {
    spec: Arc<TableGenSpec>,
    projected_schema: SchemaRef,
    proj_indices: Vec<usize>,
    eval_order: Vec<usize>,
    next_row: u64,
    end_row: u64,
    seed: u64,
    faults: Arc<FaultConfig>,
    fk_tables: Arc<BTreeMap<String, TableGenSpec>>,
    calendars: Arc<CalendarRegistry>,
    batch_size: usize,
    authorized_roc: Option<Arc<ScriptPipeline<Authorized>>>,
}

impl Stream for SynthPartitionStream {
    type Item = DfResult<RecordBatch>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.next_row >= self.end_row {
            return Poll::Ready(None);
        }
        let remaining = self.end_row - self.next_row;
        let chunk_len = usize::try_from(remaining.min(u64::try_from(self.batch_size).unwrap_or(8_192)))
            .unwrap_or(0);
        if chunk_len == 0 {
            return Poll::Ready(None);
        }
        let chunk_start = self.next_row;
        self.next_row += u64::try_from(chunk_len).unwrap_or(0);

        let batch_res = build_chunk_record_batch(
            &self.spec,
            &self.projected_schema,
            &self.proj_indices,
            &self.eval_order,
            chunk_start,
            chunk_len,
            self.seed,
            &self.faults,
            &self.fk_tables,
            &self.calendars,
            self.authorized_roc.as_deref(),
        );
        Poll::Ready(Some(batch_res))
    }
}

impl RecordBatchStream for SynthPartitionStream {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.projected_schema)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_chunk_record_batch(
    spec: &TableGenSpec,
    projected_schema: &SchemaRef,
    proj_indices: &[usize],
    eval_order: &[usize],
    start_row: u64,
    chunk_len: usize,
    seed: u64,
    faults: &FaultConfig,
    fk_tables: &BTreeMap<String, TableGenSpec>,
    calendars: &CalendarRegistry,
    authorized_roc: Option<&ScriptPipeline<Authorized>>,
) -> DfResult<RecordBatch> {
    let mut ctx = EvalContext::new(seed, calendars, fk_tables, faults);

    // Prepare typed Arrow builders for projected columns
    let mut builders: Vec<ColBuilder> = proj_indices
        .iter()
        .map(|&idx| ColBuilder::new(spec.columns[idx].arrow_type(), chunk_len))
        .collect();

    if let Some(auth_pipe) = authorized_roc {
        let host = HostRegistry::empty();
        let sc = ScriptContext::default();
        let budget = EvalBudget {
            max_steps: 20_000_000,
            max_memory_bytes: 32 * 1024 * 1024,
            max_call_depth: 128,
            ..EvalBudget::data_udf_default()
        };
        let mut hook = RocEvalHook::from_authorized(auth_pipe, &host, &sc, budget)
            .map_err(|e| DataFusionError::Execution(e.to_string()))?;
        for offset in 0..chunk_len {
            let row_idx = start_row + u64::try_from(offset).unwrap_or(0);
            let row_vals = evaluate_row(spec, eval_order, row_idx, &mut ctx, &mut hook)
                .map_err(|e| DataFusionError::Execution(e.to_string()))?;
            for (b, &col_idx) in builders.iter_mut().zip(proj_indices.iter()) {
                b.push(row_vals[col_idx].as_ref());
            }
        }
    } else {
        let mut hook = NoopRocHook;
        for offset in 0..chunk_len {
            let row_idx = start_row + u64::try_from(offset).unwrap_or(0);
            let row_vals = evaluate_row(spec, eval_order, row_idx, &mut ctx, &mut hook)
                .map_err(|e| DataFusionError::Execution(e.to_string()))?;
            for (b, &col_idx) in builders.iter_mut().zip(proj_indices.iter()) {
                b.push(row_vals[col_idx].as_ref());
            }
        }
    }

    if proj_indices.is_empty() {
        // Projection = [] (e.g., `SELECT COUNT(*) FROM dxp.synth.trades`)
        let opts = arrow_array::RecordBatchOptions::new().with_row_count(Some(chunk_len));
        return RecordBatch::try_new_with_options(Arc::clone(projected_schema), Vec::new(), &opts)
            .map_err(DataFusionError::from);
    }

    let arrays: Vec<ArrayRef> = builders.into_iter().map(ColBuilder::finish).collect();
    RecordBatch::try_new(Arc::clone(projected_schema), arrays).map_err(DataFusionError::from)
}

enum ColBuilder {
    Int64(Int64Builder),
    Float64(Float64Builder),
    Boolean(BooleanBuilder),
    Utf8(StringBuilder),
    Date32(Date32Builder),
    TimestampMs(TimestampMillisecondBuilder),
}

impl ColBuilder {
    fn new(ty: SynthArrowType, cap: usize) -> Self {
        match ty {
            SynthArrowType::Int64 => Self::Int64(Int64Builder::with_capacity(cap)),
            SynthArrowType::Float64 => Self::Float64(Float64Builder::with_capacity(cap)),
            SynthArrowType::Boolean => Self::Boolean(BooleanBuilder::with_capacity(cap)),
            SynthArrowType::Utf8 => Self::Utf8(StringBuilder::with_capacity(cap, cap * 16)),
            SynthArrowType::Date32 => Self::Date32(Date32Builder::with_capacity(cap)),
            SynthArrowType::TimestampMs => {
                Self::TimestampMs(TimestampMillisecondBuilder::with_capacity(cap))
            }
        }
    }

    fn push(&mut self, val: Option<&SynthValue>) {
        match (self, val) {
            (Self::Int64(b), Some(SynthValue::Int64(v))) => b.append_value(*v),
            (Self::Int64(b), _) => b.append_null(),
            (Self::Float64(b), Some(SynthValue::Float64(v))) => b.append_value(*v),
            #[allow(clippy::cast_precision_loss)]
            (Self::Float64(b), Some(SynthValue::Int64(v))) => b.append_value(*v as f64),
            (Self::Float64(b), _) => b.append_null(),
            (Self::Boolean(b), Some(SynthValue::Bool(v))) => b.append_value(*v),
            (Self::Boolean(b), _) => b.append_null(),
            (Self::Utf8(b), Some(SynthValue::Null) | None) => b.append_null(),
            (Self::Utf8(b), Some(v)) => b.append_value(v.to_display_string()),
            (Self::Date32(b), Some(SynthValue::Date32(d))) => b.append_value(*d),
            (Self::Date32(b), _) => b.append_null(),
            (Self::TimestampMs(b), Some(SynthValue::TimestampMs(ms))) => b.append_value(*ms),
            (Self::TimestampMs(b), _) => b.append_null(),
        }
    }

    fn finish(self) -> ArrayRef {
        match self {
            Self::Int64(mut b) => Arc::new(b.finish()),
            Self::Float64(mut b) => Arc::new(b.finish()),
            Self::Boolean(mut b) => Arc::new(b.finish()),
            Self::Utf8(mut b) => Arc::new(b.finish()),
            Self::Date32(mut b) => Arc::new(b.finish()),
            Self::TimestampMs(mut b) => Arc::new(b.finish()),
        }
    }
}

// ===========================================================================
// 2. Parameterized SQL UDTFs: `synth_table`, `synth_values`, `synth_corpora`
// ===========================================================================

fn expect_str_lit(fn_name: &str, expr: &Expr) -> DfResult<String> {
    match expr {
        Expr::Literal(ScalarValue::Utf8(Some(s)) | ScalarValue::LargeUtf8(Some(s)) | ScalarValue::Utf8View(Some(s)), _) => {
            Ok(s.clone())
        }
        other => Err(DataFusionError::Plan(format!(
            "`{fn_name}` expects string literal argument, got `{other}`"
        ))),
    }
}

fn expect_u64_lit(fn_name: &str, expr: &Expr) -> DfResult<u64> {
    match expr {
        Expr::Literal(ScalarValue::Int64(Some(n)), _) if *n >= 0 => {
            Ok(u64::try_from(*n).unwrap_or(0))
        }
        Expr::Literal(ScalarValue::UInt64(Some(n)), _) => Ok(*n),
        Expr::Literal(ScalarValue::Int32(Some(n)), _) if *n >= 0 => {
            Ok(u64::try_from(*n).unwrap_or(0))
        }
        other => Err(DataFusionError::Plan(format!(
            "`{fn_name}` expects non-negative integer literal argument, got `{other}`"
        ))),
    }
}

/// DataFusion UDTF: `synth_table(table_name [, rows [, seed [, options_json]]])`.
#[derive(Debug)]
pub struct SynthTableUdtf {
    registry: Arc<VersionedSynthRegistry>,
}

impl SynthTableUdtf {
    #[must_use]
    pub fn new(registry: Arc<VersionedSynthRegistry>) -> Self {
        Self { registry }
    }
}

impl TableFunctionImpl for SynthTableUdtf {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if !(1..=4).contains(&args.len()) {
            return Err(DataFusionError::Plan(
                "synth_table expects 1 to 4 arguments: synth_table(table_name [, rows [, seed [, options_json]]])".to_owned(),
            ));
        }
        let table_name = expect_str_lit("synth_table", &args[0])?;
        let snap = self.registry.snapshot();
        let spec = snap.tables.get(&table_name).cloned().ok_or_else(|| {
            let available: Vec<&str> = snap.tables.keys().map(String::as_str).collect();
            DataFusionError::Plan(format!(
                "unknown synth table `{table_name}`; registered tables: [{}]",
                available.join(", ")
            ))
        })?;
        let rows = if let Some(arg) = args.get(1) {
            expect_u64_lit("synth_table", arg)?
        } else {
            spec.default_rows
        };
        let cap = self.registry.max_rows_cap();
        if rows > cap {
            return Err(DataFusionError::Plan(format!(
                "synth_table requested {rows} rows exceeding safety cap {cap}"
            )));
        }
        let seed = if let Some(arg) = args.get(2) {
            expect_u64_lit("synth_table", arg)?
        } else {
            spec.default_seed
        };
        let faults = if let Some(arg) = args.get(3) {
            let raw = expect_str_lit("synth_table", arg)?;
            serde_json::from_str::<FaultConfig>(&raw).map_err(|e| {
                DataFusionError::Plan(format!("invalid synth_table options_json: {e}"))
            })?
        } else {
            FaultConfig::default()
        };

        let calendars = Arc::new(self.registry.calendars().snapshot());
        let provider = SynthTableProvider::new(
            spec,
            rows,
            seed,
            faults,
            Arc::new(snap.tables),
            calendars,
        );
        Ok(Arc::new(provider))
    }
}

/// DataFusion UDTF: `synth_values(type_name [, rows [, seed]]) -> Table(row_id, value)`.
#[derive(Debug)]
pub struct SynthValuesUdtf {
    registry: Arc<VersionedSynthRegistry>,
}

impl SynthValuesUdtf {
    #[must_use]
    pub fn new(registry: Arc<VersionedSynthRegistry>) -> Self {
        Self { registry }
    }
}

impl TableFunctionImpl for SynthValuesUdtf {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if !(1..=3).contains(&args.len()) {
            return Err(DataFusionError::Plan(
                "synth_values expects 1 to 3 arguments: synth_values(type_name [, rows [, seed]])".to_owned(),
            ));
        }
        let type_name = expect_str_lit("synth_values", &args[0])?;
        let rows = if let Some(arg) = args.get(1) {
            expect_u64_lit("synth_values", arg)?
        } else {
            100
        };
        let cap = self.registry.max_rows_cap();
        if rows > cap {
            return Err(DataFusionError::Plan(format!(
                "synth_values requested {rows} rows exceeding safety cap {cap}"
            )));
        }
        let seed = if let Some(arg) = args.get(2) {
            expect_u64_lit("synth_values", arg)?
        } else {
            42
        };

        let (vg, mod_src) = self.registry.resolve_value_gen(&type_name).ok_or_else(|| {
            DataFusionError::Plan(format!(
                "unknown synth value type `{type_name}` (examples: us_state, us_zip, male_first_name, female_first_name, cusip, isin, sedol, lei, luhn, company, ticker, market_index, iso_country, iso_currency, iso_mic, iso_cfi, gics_sector, credit_rating, nyse_holiday)"
            ))
        })?;

        let (roc_module, roc_source) = match mod_src {
            Some((m, s)) => (Some(m), Some(s)),
            None => (None, None),
        };

        let synthetic_spec = TableGenSpec {
            name: format!("synth_values_{type_name}"),
            description: format!("Ad-hoc value generator stream for `{type_name}`"),
            default_rows: rows,
            default_seed: seed,
            spec_version: 1,
            columns: vec![
                roc_forge_datagen::ColumnGen {
                    name: "row_id".to_owned(),
                    generator: ValueGen::SeqInt { start: 1, step: 1 },
                    arrow_type_override: None,
                },
                roc_forge_datagen::ColumnGen {
                    name: "value".to_owned(),
                    generator: vg,
                    arrow_type_override: None,
                },
            ],
            roc_module,
            roc_source,
        };
        let snap = self.registry.snapshot();
        let calendars = Arc::new(self.registry.calendars().snapshot());
        Ok(Arc::new(SynthTableProvider::new(
            synthetic_spec,
            rows,
            seed,
            FaultConfig::default(),
            Arc::new(snap.tables),
            calendars,
        )))
    }
}

/// DataFusion UDTF: `synth_corpora([corpus_name])`.
/// - With 0 arguments: returns the catalog of all 17 built-in static reference corpora.
/// - With 1 argument (e.g., `synth_corpora('market_indexes')` or `synth_corpora('us_states')`):
///   returns the full static reference table as a directly queryable SQL table!
#[derive(Debug, Default)]
pub struct SynthCorporaUdtf;

impl TableFunctionImpl for SynthCorporaUdtf {
    fn call(&self, args: &[Expr]) -> DfResult<Arc<dyn TableProvider>> {
        if args.len() > 1 {
            return Err(DataFusionError::Plan(
                "synth_corpora expects 0 or 1 arguments: synth_corpora([corpus_name])".to_owned(),
            ));
        }
        if let Some(arg) = args.first() {
            let name = expect_str_lit("synth_corpora", arg)?;
            let corpus = get_builtin_corpus(&name).ok_or_else(|| {
                let names: Vec<String> = list_builtin_corpora().into_iter().map(|c| c.name).collect();
                DataFusionError::Plan(format!(
                    "unknown static corpus `{name}`; available: [{}]",
                    names.join(", ")
                ))
            })?;
            let mut fields: Vec<Field> = corpus
                .info
                .fields
                .iter()
                .map(|f| Field::new(f, DataType::Utf8, false))
                .collect();
            fields.push(Field::new("weight", DataType::Float64, false));
            let schema = Arc::new(Schema::new(fields));

            let mut arrays: Vec<ArrayRef> = corpus
                .info
                .fields
                .iter()
                .map(|fname| {
                    let mut sb = StringBuilder::with_capacity(corpus.entries.len(), corpus.entries.len() * 16);
                    for e in &corpus.entries {
                        sb.append_value(e.fields.get(fname).map_or("", String::as_str));
                    }
                    Arc::new(sb.finish()) as ArrayRef
                })
                .collect();
            let mut wb = Float64Builder::with_capacity(corpus.entries.len());
            for e in &corpus.entries {
                wb.append_value(e.weight);
            }
            arrays.push(Arc::new(wb.finish()));

            let batch = RecordBatch::try_new(Arc::clone(&schema), arrays)?;
            return Ok(Arc::new(MemTable::try_new(schema, vec![vec![batch]])?));
        }

        // 0 arguments: return catalog metadata of all built-in corpora
        let list = list_builtin_corpora();
        let schema = Arc::new(Schema::new(vec![
            Field::new("corpus_name", DataType::Utf8, false),
            Field::new("category", DataType::Utf8, false),
            Field::new("row_count", DataType::Int64, false),
            Field::new("fields_csv", DataType::Utf8, false),
            Field::new("source_standard", DataType::Utf8, false),
            Field::new("description", DataType::Utf8, false),
        ]));
        let mut names = StringBuilder::new();
        let mut cats = StringBuilder::new();
        let mut counts = Int64Builder::new();
        let mut fields_csv = StringBuilder::new();
        let mut standards = StringBuilder::new();
        let mut descs = StringBuilder::new();
        for c in list {
            names.append_value(&c.name);
            cats.append_value(&c.category);
            counts.append_value(i64::try_from(c.row_count).unwrap_or(0));
            fields_csv.append_value(c.fields.join(","));
            standards.append_value(&c.source_standard);
            descs.append_value(&c.description);
        }
        let batch = RecordBatch::try_new(
            Arc::clone(&schema),
            vec![
                Arc::new(names.finish()),
                Arc::new(cats.finish()),
                Arc::new(counts.finish()),
                Arc::new(fields_csv.finish()),
                Arc::new(standards.finish()),
                Arc::new(descs.finish()),
            ],
        )?;
        Ok(Arc::new(MemTable::try_new(schema, vec![vec![batch]])?))
    }
}

/// Registers `synth_table`, `synth_values`, and `synth_corpora` UDTFs on a DataFusion [`SessionContext`].
pub fn register_synth_functions(ctx: &SessionContext, registry: Arc<VersionedSynthRegistry>) {
    ctx.register_udtf("synth_table", Arc::new(SynthTableUdtf::new(Arc::clone(&registry))));
    ctx.register_udtf("synth_values", Arc::new(SynthValuesUdtf::new(registry)));
    ctx.register_udtf("synth_corpora", Arc::new(SynthCorporaUdtf));
}

/// Helper to preview a standalone [`ValueGen`] cleanly in Rust/HTTP handlers.
pub fn preview_value_gen(
    type_name: &str,
    vg: &ValueGen,
    rows: usize,
    seed: u64,
    calendars: &CalendarRegistry,
) -> Result<Vec<SynthValue>, String> {
    let fk = BTreeMap::new();
    let faults = FaultConfig::default();
    let mut ctx = EvalContext::new(seed, calendars, &fk, &faults);
    let mut hook = NoopRocHook;
    let mut out = Vec::with_capacity(rows);
    for i in 0..rows {
        let v = sample_standalone_value(
            type_name,
            vg,
            seed,
            u64::try_from(i).unwrap_or(0),
            &mut ctx,
            &mut hook,
        )
        .map_err(|e| e.to_string())?;
        out.push(v);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::Array as _;
    use arrow_array::cast::AsArray;
    use arrow_array::types::Int64Type;

    #[tokio::test]
    async fn streaming_synth_virtual_tables_udtfs_joins_and_tier2_roc_guards_work_in_datafusion() {
        let cal_reg = Arc::new(VersionedCalendarRegistry::default());
        let synth_reg = Arc::new(VersionedSynthRegistry::new(Arc::clone(&cal_reg)));

        let roc_src = r#"
module [validate_us_cusip, guarded_cusip, customers, synth_trades]

validate_us_cusip = |s|
    Str.len(s) == 9 and !Str.starts_with(s, "999")

guarded_cusip =
    Gen.cusip()
    |> Gen.with_guard(Guard.roc_fn(validate_us_cusip), 32)

customers =
    SynthTable.define({
        name: "customers",
        description: "US Asset Management clients",
        default_rows: 200,
        default_seed: 2026,
        columns: [
            SynthTable.col("customer_id", Gen.seq_id("CUST-", 6)),
            SynthTable.col("gender", Gen.weighted_cat([("F", 50.0), ("M", 50.0)])),
            SynthTable.col("first_name", Gen.switch("gender", [
                ("F", Corpus.female_first_names()),
                ("M", Corpus.male_first_names()),
            ])),
            SynthTable.col("state_code", Corpus.us_states("code", "addr")),
            SynthTable.col("zip_code", Gen.us_zip_for_state("state_code")),
        ],
    })

synth_trades =
    SynthTable.define({
        name: "synth_trades",
        description: "Synthetic trades with Zipfian customer FK, guarded CUSIP, and NYSE dates",
        default_rows: 1000,
        default_seed: 2026,
        columns: [
            SynthTable.col("trade_id", Gen.seq_id("TRD-", 8)),
            SynthTable.col("customer_id", Gen.fk_zipf("customers.customer_id", 1.25)),
            SynthTable.col("cusip", guarded_cusip),
            SynthTable.col("trade_date", Gen.trading_day("NYSE", "2025-01-01", "2025-12-31")),
            SynthTable.col("qty", Gen.int_range(10, 5000)),
            SynthTable.col("price", Gen.lognormal(4.0, 0.5, 2)),
            SynthTable.col("notional", Gen.derived_mul("qty", "price", 2)),
        ],
    })
"#;

        let bundle = synth_reg
            .register_roc_module("AssetMgmtSynth", roc_src)
            .expect("register roc module");
        assert_eq!(bundle.tables.len(), 2);

        let ctx = SessionContext::new();
        register_synth_functions(&ctx, Arc::clone(&synth_reg));

        // 1. Register as virtual tables & verify LIMIT pushdown + deterministic seed consistency
        let snap = synth_reg.snapshot();
        for (tname, spec) in &snap.tables {
            let provider = SynthTableProvider::new(
                spec.clone(),
                spec.default_rows,
                spec.default_seed,
                FaultConfig::default(),
                Arc::new(snap.tables.clone()),
                Arc::new(cal_reg.snapshot()),
            );
            ctx.register_table(tname.as_str(), Arc::new(provider))
                .expect("register virtual table");
        }

        // 2. Join virtual synthetic tables (100% FK referential integrity!)
        let join_batches = ctx
            .sql(
                "SELECT c.state_code, COUNT(*) AS cnt, SUM(t.notional) AS total_notional \
                 FROM synth_trades t JOIN customers c ON t.customer_id = c.customer_id \
                 GROUP BY c.state_code ORDER BY cnt DESC",
            )
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let total_joined: i64 = join_batches
            .iter()
            .flat_map(|b| b.column(1).as_primitive::<Int64Type>().values().iter().copied())
            .sum();
        assert_eq!(total_joined, 1000, "every synthetic trade must join to its parent customer");

        // 3. Verify seed determinism across synth_table(...) calls and projection pruning!
        let run1 = ctx
            .sql("SELECT cusip FROM synth_table('synth_trades', 20, 777)")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let run2 = ctx
            .sql("SELECT cusip FROM synth_table('synth_trades', 20, 777)")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(run1, run2, "same seed must produce identical Arrow RecordBatches");

        // Verify Tier 2 Roc guard + CUSIP Mod-10 held on every generated CUSIP
        for b in &run1 {
            let arr = b.column(0).as_string::<i32>();
            for i in 0..arr.len() {
                let c = arr.value(i);
                assert!(roc_forge_datagen::validate_cusip(c), "invalid cusip {c}");
                assert!(!c.starts_with("999"), "Roc guard violated: {c}");
            }
        }

        // 4. Verify synth_values() & synth_corpora() UDTFs
        let vals = ctx
            .sql("SELECT row_id, value FROM synth_values('lei', 15, 99)")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let leis = vals[0].column(1).as_string::<i32>();
        assert_eq!(leis.len(), 15);
        for i in 0..leis.len() {
            assert!(roc_forge_datagen::validate_lei(leis.value(i)));
        }

        let spx = ctx
            .sql("SELECT code, name FROM synth_corpora('market_indexes') WHERE code = 'SPX'")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        assert_eq!(spx[0].num_rows(), 1);
    }
}
