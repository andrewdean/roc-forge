//! Path B2: Direct in-process zero-`rustc` Roc 0.1.0 → MVP WebAssembly 1.0 emitter
//! using `wasm-encoder` with a linear bump-allocated memory arena (`roc_alloc` / `roc_reset`),
//! host capability imports (`env::host_call_i64`), and automatic vectorized batch exports
//! (`<fn>_batch_f64` / `<fn>_batch_i64`) for Arrow / `DataFusion` columnar UDFs.

use std::collections::BTreeMap;

use roc_forge_hir::HirBinding;
use roc_forge_script::{Authorized, ScriptError, ScriptPipeline, sha256_hex};
use roc_forge_syntax::ast::{BinaryOp, Block, Expr, Pattern, Stmt, TypeExpr, UnaryOp};
use roc_forge_syntax::span::Spanned;
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, DataSection, EntityType, ExportKind, ExportSection,
    Function, FunctionSection, GlobalSection, GlobalType, ImportSection, Instruction, MemArg,
    MemorySection, MemoryType, Module, TypeSection, ValType,
};

use crate::rust_wasip2::{WasmArtifact, WasmCompileMode};

const INITIAL_DATA_BASE: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScalarTy {
    I64,
    F64,
}

impl ScalarTy {
    const fn to_val_type(self) -> ValType {
        match self {
            Self::I64 => ValType::I64,
            Self::F64 => ValType::F64,
        }
    }
}

#[derive(Debug, Clone)]
struct FnMeta {
    name: String,
    wasm_fn_idx: u32,
    params: Vec<(String, ScalarTy)>,
    ret: ScalarTy,
    body: Spanned<Expr>,
}

struct DataPool {
    bytes: Vec<u8>,
    interned: BTreeMap<String, (u32, u32)>,
}

impl DataPool {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            interned: BTreeMap::new(),
        }
    }

    fn intern(&mut self, s: &str) -> (u32, u32) {
        if let Some(&loc) = self.interned.get(s) {
            return loc;
        }
        let offset = INITIAL_DATA_BASE + u32::try_from(self.bytes.len()).unwrap_or(0);
        let len = u32::try_from(s.len()).unwrap_or(0);
        self.bytes.extend_from_slice(s.as_bytes());
        self.interned.insert(s.to_owned(), (offset, len));
        (offset, len)
    }

    fn heap_start_aligned(&self) -> u32 {
        let raw = INITIAL_DATA_BASE + u32::try_from(self.bytes.len()).unwrap_or(0) + 64;
        (raw + 7) & !7
    }
}

/// Compiles an authorized Roc 0.1.0 module directly in-process to MVP WebAssembly 1.0 bytecode
/// (`< 5 ms`, zero `rustc` invocation, deterministic SHA-256).
pub fn compile_direct_wasm(pipeline: &ScriptPipeline<Authorized>) -> Result<WasmArtifact, ScriptError> {
    let hir = pipeline.hir();

    // 1. Collect all top-level functions and determine their scalar signatures.
    let mut fn_metas: Vec<FnMeta> = Vec::new();
    let mut fn_by_name: BTreeMap<String, usize> = BTreeMap::new();

    // Index 0 is reserved for imported `env::host_call_i64` if any host call is present;
    // we always import `env::host_call_i64` ONLY when the module has host imports so pure
    // modules have ZERO imports (strictly matching `pure-script` / `data-udf` WIT worlds!).
    let needs_host_import = !hir.imports.is_empty();
    let import_count: u32 = u32::from(needs_host_import);
    let roc_alloc_idx: u32 = import_count;
    let roc_reset_idx: u32 = import_count + 1;
    let user_fn_base: u32 = import_count + 2;

    for binding in &hir.bindings {
        if let Some(meta) = extract_fn_meta(binding, user_fn_base + u32::try_from(fn_metas.len()).unwrap_or(0)) {
            fn_by_name.insert(meta.name.clone(), fn_metas.len());
            fn_metas.push(meta);
        }
    }

    if fn_metas.is_empty() {
        return Err(ScriptError::WasmError {
            message: "module contains no compilable top-level functions for direct WASM emission"
                .to_owned(),
        });
    }

    // 2. Identify scalar functions eligible for automatic vectorized batch wrappers:
    //    - 1-arg homogeneous functions emit legacy `<fn>_batch_f64` / `<fn>_batch_i64`
    //    - Any 1..=8 arg primitive function emits `<fn>_batch_cols(desc_ptr: i32, out_ptr: i32, len: i32)`
    let mut batch_wrappers: Vec<(usize, String, ScalarTy, u32)> = Vec::new();
    let mut multi_batch_wrappers: Vec<(usize, String, u32)> = Vec::new();
    let mut next_fn_idx = user_fn_base + u32::try_from(fn_metas.len()).unwrap_or(0);
    for (idx, meta) in fn_metas.iter().enumerate() {
        if meta.params.len() == 1 && meta.params[0].1 == meta.ret {
            let suffix = match meta.ret {
                ScalarTy::F64 => "batch_f64",
                ScalarTy::I64 => "batch_i64",
            };
            batch_wrappers.push((idx, format!("{}_{suffix}", meta.name), meta.ret, next_fn_idx));
            next_fn_idx += 1;
        }
    }
    for (idx, meta) in fn_metas.iter().enumerate() {
        if (1..=8).contains(&meta.params.len()) {
            multi_batch_wrappers.push((idx, format!("{}_batch_cols", meta.name), next_fn_idx));
            next_fn_idx += 1;
        }
    }
    let _ = next_fn_idx;

    // 3. Emit all user function bodies first so we know exact interned static strings for heap start.
    let mut data_pool = DataPool::new();
    let mut compiled_user_bodies: Vec<Function> = Vec::with_capacity(fn_metas.len());
    for meta in &fn_metas {
        let compiled = emit_user_function(
            meta,
            &fn_metas,
            &fn_by_name,
            needs_host_import,
            &mut data_pool,
        )?;
        compiled_user_bodies.push(compiled);
    }

    let heap_start = data_pool.heap_start_aligned();

    // 4. Build WASM sections in canonical order:
    //    Type -> Import -> Function -> Memory -> Global -> Export -> Code -> Data.
    let mut types = TypeSection::new();
    let mut imports = ImportSection::new();
    let mut functions = FunctionSection::new();
    let mut memories = MemorySection::new();
    let mut globals = GlobalSection::new();
    let mut exports = ExportSection::new();
    let mut codes = CodeSection::new();

    // Type 0: host_call_i64(i32, i32, i32, i32, i64) -> i64
    let host_ty_idx = 0u32;
    types.ty().function(
        [
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I32,
            ValType::I64,
        ],
        [ValType::I64],
    );
    // Type 1: roc_alloc(i32) -> i32
    let alloc_ty_idx = 1u32;
    types.ty().function([ValType::I32], [ValType::I32]);
    // Type 2: roc_reset() -> ()
    let reset_ty_idx = 2u32;
    types.ty().function([], []);
    // Type 3: batch(in_ptr: i32, out_ptr: i32, len: i32) -> ()
    let batch_ty_idx = 3u32;
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], []);

    if needs_host_import {
        imports.import("env", "host_call_i64", EntityType::Function(host_ty_idx));
    }

    // Memory: 1 initial page (64 KiB), max 1024 pages (64 MiB — Wasmtime ResourceLimiter caps lower!)
    memories.memory(MemoryType {
        minimum: 1,
        maximum: Some(1024),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    exports.export("memory", ExportKind::Memory, 0);

    // Global 0: mutable i32 $heap_ptr initialized to heap_start
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(i32::try_from(heap_start).unwrap_or(1024)),
    );

    // Function: roc_alloc
    functions.function(alloc_ty_idx);
    exports.export("roc_alloc", ExportKind::Func, roc_alloc_idx);
    codes.function(&emit_roc_alloc_fn());

    // Function: roc_reset
    functions.function(reset_ty_idx);
    exports.export("roc_reset", ExportKind::Func, roc_reset_idx);
    codes.function(&emit_roc_reset_fn(heap_start));

    // User functions
    for (next_type_idx, (meta, body_fn)) in
        (4u32..).zip(fn_metas.iter().zip(compiled_user_bodies))
    {
        let param_vals: Vec<ValType> = meta.params.iter().map(|(_, t)| t.to_val_type()).collect();
        types
            .ty()
            .function(param_vals, [meta.ret.to_val_type()]);
        functions.function(next_type_idx);
        exports.export(&meta.name, ExportKind::Func, meta.wasm_fn_idx);
        codes.function(&body_fn);
    }

    // Vectorized 1-arg batch wrapper functions (legacy)
    for (meta_idx, export_name, scalar_ty, batch_fn_idx) in &batch_wrappers {
        let target_wasm_idx = fn_metas[*meta_idx].wasm_fn_idx;
        functions.function(batch_ty_idx);
        exports.export(export_name, ExportKind::Func, *batch_fn_idx);
        codes.function(&emit_batch_wrapper_fn(target_wasm_idx, *scalar_ty));
    }

    // Vectorized multi-column batch wrapper functions: `<fn>_batch_cols(desc_ptr, out_ptr, len)`
    for (meta_idx, export_name, batch_fn_idx) in &multi_batch_wrappers {
        let meta = &fn_metas[*meta_idx];
        functions.function(batch_ty_idx);
        exports.export(export_name, ExportKind::Func, *batch_fn_idx);
        codes.function(&emit_multi_batch_wrapper_fn(meta));
    }

    let mut module = Module::new();
    module.section(&types);
    if needs_host_import {
        module.section(&imports);
    }
    module.section(&functions);
    module.section(&memories);
    module.section(&globals);
    module.section(&exports);
    module.section(&codes);

    if !data_pool.bytes.is_empty() {
        let mut data = DataSection::new();
        data.active(
            0,
            &ConstExpr::i32_const(i32::try_from(INITIAL_DATA_BASE).unwrap_or(16)),
            data_pool.bytes.iter().copied(),
        );
        module.section(&data);
    }

    let bytes = module.finish();
    let sha256 = sha256_hex(&bytes);
    Ok(WasmArtifact {
        bytes,
        sha256,
        mode: WasmCompileMode::Direct,
        is_component: false,
    })
}

fn extract_fn_meta(binding: &HirBinding, wasm_fn_idx: u32) -> Option<FnMeta> {
    let Expr::Lambda { params, body } = &binding.value.node else {
        return None;
    };

    let mut annotated_params: Vec<ScalarTy> = Vec::new();
    let mut ret_ty: Option<ScalarTy> = None;

    if let Some(ann) = &binding.annotation
        && let TypeExpr::Function {
            params: ty_params,
            ret,
        } = &ann.node
    {
        for p in ty_params {
            annotated_params.push(type_expr_to_scalar(&p.node));
        }
        ret_ty = Some(type_expr_to_scalar(&ret.node));
    }

    // Heuristic inference when unannotated: if body contains any float literal or `/`, default to F64.
    let body_has_float = expr_uses_float(&body.node);
    let default_ty = if body_has_float {
        ScalarTy::F64
    } else {
        ScalarTy::I64
    };

    let mut resolved_params = Vec::with_capacity(params.len());
    for (idx, pat) in params.iter().enumerate() {
        let name = match &pat.node {
            Pattern::Ident(n) => n.clone(),
            Pattern::Wildcard => format!("__arg{idx}"),
            _ => return None,
        };
        let ty = annotated_params.get(idx).copied().unwrap_or(default_ty);
        resolved_params.push((name, ty));
    }

    let ret = ret_ty.unwrap_or(default_ty);
    Some(FnMeta {
        name: binding.name.clone(),
        wasm_fn_idx,
        params: resolved_params,
        ret,
        body: (**body).clone(),
    })
}

fn type_expr_to_scalar(te: &TypeExpr) -> ScalarTy {
    match te {
        TypeExpr::Named { name, .. } if matches!(name.as_str(), "F64" | "F32" | "Dec") => {
            ScalarTy::F64
        }
        _ => ScalarTy::I64,
    }
}

fn expr_uses_float(expr: &Expr) -> bool {
    match expr {
        Expr::Float { .. } => true,
        Expr::Binary { op, lhs, rhs } => {
            *op == BinaryOp::Div || expr_uses_float(&lhs.node) || expr_uses_float(&rhs.node)
        }
        Expr::Unary { expr: inner, .. } => expr_uses_float(&inner.node),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_uses_float(&cond.node)
                || expr_uses_float(&then_branch.node)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| expr_uses_float(&e.node))
        }
        Expr::Block(b) => {
            b.stmts.iter().any(|s| match &s.node {
                Stmt::Let { value, .. }
                | Stmt::VarDecl { value, .. }
                | Stmt::VarAssign { value, .. } => expr_uses_float(&value.node),
                Stmt::Expr(e) | Stmt::Return(e) => expr_uses_float(&e.node),
                _ => false,
            }) || b.tail.as_ref().is_some_and(|t| expr_uses_float(&t.node))
        }
        Expr::Call { args, .. } => args.iter().any(|a| expr_uses_float(&a.node)),
        _ => false,
    }
}

/// Emits `roc_alloc(size: i32) -> i32` bump allocator with 8-byte alignment and `memory.grow`.
fn emit_roc_alloc_fn() -> Function {
    // param 0: size (i32)
    // local 1: ptr (i32)
    // local 2: next (i32)
    // local 3: cur_bytes (i32)
    // local 4: pages_needed (i32)
    let mut f = Function::new([(4, ValType::I32)]);

    // ptr = ($heap_ptr + 7) & !7
    f.instruction(&Instruction::GlobalGet(0));
    f.instruction(&Instruction::I32Const(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(!7));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalTee(1));

    // next = ptr + size
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(2));

    // cur_bytes = memory.size(0) * 65536
    f.instruction(&Instruction::MemorySize(0));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalTee(3));

    // if next >u cur_bytes { grow }
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    // pages_needed = ((next - cur_bytes) + 65535) >> 16
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(65535));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::MemoryGrow(0));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // $heap_ptr = next; return ptr
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::GlobalSet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::End);
    f
}

/// Emits `roc_reset()` which resets `$heap_ptr` to `heap_start` in O(1).
fn emit_roc_reset_fn(heap_start: u32) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::I32Const(
        i32::try_from(heap_start).unwrap_or(1024),
    ));
    f.instruction(&Instruction::GlobalSet(0));
    f.instruction(&Instruction::End);
    f
}

/// Emits `<fn>_batch_{f64,i64}(in_ptr: i32, out_ptr: i32, len: i32)` vectorized loop.
fn emit_batch_wrapper_fn(target_wasm_idx: u32, scalar_ty: ScalarTy) -> Function {
    // params: 0 = in_ptr, 1 = out_ptr, 2 = len
    // locals: 3 = i (i32), 4 = byte_off (i32)
    let mut f = Function::new([(2, ValType::I32)]);

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));

    // if i >= len { break }
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // byte_off = i << 3
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalSet(4));

    // out_addr = out_ptr + byte_off
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);

    // load in_ptr[i], call target_wasm_idx
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);
    let mem_arg = MemArg {
        offset: 0,
        align: 3,
        memory_index: 0,
    };
    match scalar_ty {
        ScalarTy::F64 => {
            f.instruction(&Instruction::F64Load(mem_arg));
            f.instruction(&Instruction::Call(target_wasm_idx));
            f.instruction(&Instruction::F64Store(mem_arg));
        }
        ScalarTy::I64 => {
            f.instruction(&Instruction::I64Load(mem_arg));
            f.instruction(&Instruction::Call(target_wasm_idx));
            f.instruction(&Instruction::I64Store(mem_arg));
        }
    }

    // i = i + 1; continue
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));

    f.instruction(&Instruction::End); // loop
    f.instruction(&Instruction::End); // block
    f.instruction(&Instruction::End); // func
    f
}

/// Emits `<fn>_batch_cols(desc_ptr: i32, out_ptr: i32, len: i32)` vectorized multi-column loop.
///
/// `desc_ptr` points to `N` packed `i32` linear-memory pointers `[col0_ptr, col1_ptr, ...]`,
/// where each column holds `len` 8-byte values (`f64` or `i64` in little-endian layout).
fn emit_multi_batch_wrapper_fn(meta: &FnMeta) -> Function {
    // params: 0 = desc_ptr, 1 = out_ptr, 2 = len
    // locals: 3 = i (i32), 4 = byte_off (i32), 5..(5 + N) = cached col_k_ptr (i32)
    let arity = u32::try_from(meta.params.len()).unwrap_or(0);
    let mut f = Function::new([(2 + arity, ValType::I32)]);

    let ptr_mem = MemArg {
        offset: 0,
        align: 2,
        memory_index: 0,
    };
    let val_mem = MemArg {
        offset: 0,
        align: 3,
        memory_index: 0,
    };

    // Hoist column base pointers out of the hot loop: local[5 + k] = *(desc_ptr + 4 * k)
    for k in 0..arity {
        f.instruction(&Instruction::LocalGet(0));
        if k > 0 {
            f.instruction(&Instruction::I32Const(i32::try_from(k * 4).unwrap_or(0)));
            f.instruction(&Instruction::I32Add);
        }
        f.instruction(&Instruction::I32Load(ptr_mem));
        f.instruction(&Instruction::LocalSet(5 + k));
    }

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));

    // if i >= len { break }
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // byte_off = i << 3
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalSet(4));

    // Push destination address: out_ptr + byte_off
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);

    // Push each column argument k in order
    for (k, (_, param_ty)) in meta.params.iter().enumerate() {
        let local_idx = 5 + u32::try_from(k).unwrap_or(0);
        f.instruction(&Instruction::LocalGet(local_idx));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Add);
        match param_ty {
            ScalarTy::F64 => {
                f.instruction(&Instruction::F64Load(val_mem));
            }
            ScalarTy::I64 => {
                f.instruction(&Instruction::I64Load(val_mem));
            }
        }
    }

    f.instruction(&Instruction::Call(meta.wasm_fn_idx));
    match meta.ret {
        ScalarTy::F64 => {
            f.instruction(&Instruction::F64Store(val_mem));
        }
        ScalarTy::I64 => {
            f.instruction(&Instruction::I64Store(val_mem));
        }
    }

    // i = i + 1; continue
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));

    f.instruction(&Instruction::End); // loop
    f.instruction(&Instruction::End); // block
    f.instruction(&Instruction::End); // func
    f
}

struct FnEmitter<'a> {
    fn_metas: &'a [FnMeta],
    fn_by_name: &'a BTreeMap<String, usize>,
    has_host_import: bool,
    data_pool: &'a mut DataPool,
    locals: BTreeMap<String, (u32, ScalarTy)>,
    extra_local_types: Vec<ValType>,
    param_count: u32,
    insns: Vec<Instruction<'static>>,
    loop_break_depths: Vec<u32>,
    nesting: u32,
    ret_ty: ScalarTy,
}

impl<'a> FnEmitter<'a> {
    fn new(
        meta: &FnMeta,
        fn_metas: &'a [FnMeta],
        fn_by_name: &'a BTreeMap<String, usize>,
        has_host_import: bool,
        data_pool: &'a mut DataPool,
    ) -> Self {
        let mut locals = BTreeMap::new();
        for (idx, (name, ty)) in meta.params.iter().enumerate() {
            locals.insert(name.clone(), (u32::try_from(idx).unwrap_or(0), *ty));
        }
        Self {
            fn_metas,
            fn_by_name,
            has_host_import,
            data_pool,
            locals,
            extra_local_types: Vec::new(),
            param_count: u32::try_from(meta.params.len()).unwrap_or(0),
            insns: Vec::new(),
            loop_break_depths: Vec::new(),
            nesting: 0,
            ret_ty: meta.ret,
        }
    }

    fn alloc_local(&mut self, name: Option<&str>, ty: ScalarTy) -> u32 {
        let idx = self.param_count + u32::try_from(self.extra_local_types.len()).unwrap_or(0);
        self.extra_local_types.push(ty.to_val_type());
        if let Some(n) = name {
            self.locals.insert(n.to_owned(), (idx, ty));
        }
        idx
    }

    fn emit_coerce(&mut self, from: ScalarTy, to: ScalarTy) {
        match (from, to) {
            (ScalarTy::I64, ScalarTy::F64) => self.insns.push(Instruction::F64ConvertI64S),
            (ScalarTy::F64, ScalarTy::I64) => self.insns.push(Instruction::I64TruncF64S),
            _ => {}
        }
    }

    fn emit_expr(&mut self, expr: &Spanned<Expr>, expected: Option<ScalarTy>) -> Result<ScalarTy, ScriptError> {
        let actual = match &expr.node {
            Expr::Int { raw, .. } => {
                let cleaned = raw.replace('_', "");
                let val = if let Some(hex) = cleaned.strip_prefix("0x") {
                    i64::from_str_radix(hex, 16)
                } else {
                    cleaned.parse::<i64>()
                }
                .map_err(|e| ScriptError::WasmError {
                    message: format!("invalid int literal `{raw}`: {e}"),
                })?;
                if expected == Some(ScalarTy::F64) {
                    #[allow(clippy::cast_precision_loss)]
                    self.insns.push(Instruction::F64Const(val as f64));
                    ScalarTy::F64
                } else {
                    self.insns.push(Instruction::I64Const(val));
                    ScalarTy::I64
                }
            }
            Expr::Float { raw, .. } => {
                let v = raw.replace('_', "").parse::<f64>().map_err(|e| ScriptError::WasmError {
                    message: format!("invalid float literal `{raw}`: {e}"),
                })?;
                self.insns.push(Instruction::F64Const(v));
                ScalarTy::F64
            }
            Expr::Bool(b) => {
                self.insns.push(Instruction::I64Const(i64::from(*b)));
                ScalarTy::I64
            }
            Expr::Tag(name) if name == "True" => {
                self.insns.push(Instruction::I64Const(1));
                ScalarTy::I64
            }
            Expr::Tag(name) if name == "False" => {
                self.insns.push(Instruction::I64Const(0));
                ScalarTy::I64
            }
            Expr::Tuple(items) if items.is_empty() => {
                self.insns.push(Instruction::I64Const(0));
                ScalarTy::I64
            }
            Expr::Ident(name) => {
                let &(idx, ty) = self.locals.get(name).ok_or_else(|| ScriptError::WasmError {
                    message: format!("direct WASM compiler: unknown local `{name}`"),
                })?;
                self.insns.push(Instruction::LocalGet(idx));
                ty
            }
            Expr::VarIdent(name) => {
                let key = name.trim_start_matches('$');
                let &(idx, ty) = self.locals.get(key).ok_or_else(|| ScriptError::WasmError {
                    message: format!("direct WASM compiler: unknown var `${key}`"),
                })?;
                self.insns.push(Instruction::LocalGet(idx));
                ty
            }
            Expr::Unary { op, expr: inner } => match op {
                UnaryOp::Neg => {
                    let ty = self.emit_expr(inner, expected)?;
                    match ty {
                        ScalarTy::F64 => self.insns.push(Instruction::F64Neg),
                        ScalarTy::I64 => {
                            let tmp = self.alloc_local(None, ScalarTy::I64);
                            self.insns.push(Instruction::LocalSet(tmp));
                            self.insns.push(Instruction::I64Const(0));
                            self.insns.push(Instruction::LocalGet(tmp));
                            self.insns.push(Instruction::I64Sub);
                        }
                    }
                    ty
                }
                UnaryOp::Not => {
                    let ty = self.emit_expr(inner, Some(ScalarTy::I64))?;
                    self.emit_coerce(ty, ScalarTy::I64);
                    self.insns.push(Instruction::I64Eqz);
                    self.insns.push(Instruction::I64ExtendI32U);
                    ScalarTy::I64
                }
            },
            Expr::Binary { op, lhs, rhs } => self.emit_binary(*op, lhs, rhs, expected)?,
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_ty = self.emit_expr(cond, Some(ScalarTy::I64))?;
                self.emit_coerce(cond_ty, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(0));
                self.insns.push(Instruction::I64Ne);

                let branch_ty = expected.unwrap_or_else(|| {
                    if expr_uses_float(&then_branch.node)
                        || else_branch
                            .as_ref()
                            .is_some_and(|e| expr_uses_float(&e.node))
                    {
                        ScalarTy::F64
                    } else {
                        ScalarTy::I64
                    }
                });
                self.insns
                    .push(Instruction::If(BlockType::Result(branch_ty.to_val_type())));
                self.nesting += 1;
                let t_ty = self.emit_expr(then_branch, Some(branch_ty))?;
                self.emit_coerce(t_ty, branch_ty);
                self.insns.push(Instruction::Else);
                if let Some(eb) = else_branch {
                    let e_ty = self.emit_expr(eb, Some(branch_ty))?;
                    self.emit_coerce(e_ty, branch_ty);
                } else {
                    match branch_ty {
                        ScalarTy::I64 => self.insns.push(Instruction::I64Const(0)),
                        ScalarTy::F64 => self.insns.push(Instruction::F64Const(0.0)),
                    }
                }
                self.nesting -= 1;
                self.insns.push(Instruction::End);
                branch_ty
            }
            Expr::Match { scrutinee, arms } => self.emit_match(scrutinee, arms, expected)?,
            Expr::Block(block) => self.emit_block(block, expected)?,
            Expr::Call { callee, args } => self.emit_call(callee, args)?,
            Expr::MethodCall {
                receiver,
                method,
                args,
            } => {
                // Support `x.abs()`, `x.sqrt()`, etc.
                let mut all_args = Vec::with_capacity(args.len() + 1);
                all_args.push((**receiver).clone());
                all_args.extend(args.iter().cloned());
                self.emit_builtin_intrinsic("Num", method, &all_args)?
            }
            other => {
                return Err(ScriptError::WasmError {
                    message: format!(
                        "direct WASM emitter does not support `{other:?}` yet; use `--wasm-backend=rust-wasip2` or `--engine=eval`"
                    ),
                });
            }
        };

        if let Some(exp) = expected {
            self.emit_coerce(actual, exp);
            Ok(exp)
        } else {
            Ok(actual)
        }
    }

    fn emit_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Spanned<Expr>,
        rhs: &Spanned<Expr>,
        expected: Option<ScalarTy>,
    ) -> Result<ScalarTy, ScriptError> {
        match op {
            BinaryOp::And => {
                let lt = self.emit_expr(lhs, Some(ScalarTy::I64))?;
                self.emit_coerce(lt, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(0));
                self.insns.push(Instruction::I64Ne);
                self.insns.push(Instruction::If(BlockType::Result(ValType::I64)));
                self.nesting += 1;
                let rt = self.emit_expr(rhs, Some(ScalarTy::I64))?;
                self.emit_coerce(rt, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(0));
                self.insns.push(Instruction::I64Ne);
                self.insns.push(Instruction::I64ExtendI32U);
                self.insns.push(Instruction::Else);
                self.insns.push(Instruction::I64Const(0));
                self.nesting -= 1;
                self.insns.push(Instruction::End);
                return Ok(ScalarTy::I64);
            }
            BinaryOp::Or => {
                let lt = self.emit_expr(lhs, Some(ScalarTy::I64))?;
                self.emit_coerce(lt, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(0));
                self.insns.push(Instruction::I64Ne);
                self.insns.push(Instruction::If(BlockType::Result(ValType::I64)));
                self.nesting += 1;
                self.insns.push(Instruction::I64Const(1));
                self.insns.push(Instruction::Else);
                let rt = self.emit_expr(rhs, Some(ScalarTy::I64))?;
                self.emit_coerce(rt, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(0));
                self.insns.push(Instruction::I64Ne);
                self.insns.push(Instruction::I64ExtendI32U);
                self.nesting -= 1;
                self.insns.push(Instruction::End);
                return Ok(ScalarTy::I64);
            }
            _ => {}
        }

        let op_ty = if op == BinaryOp::Div
            || expr_uses_float(&lhs.node)
            || expr_uses_float(&rhs.node)
            || (matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul)
                && expected == Some(ScalarTy::F64))
            || self.expr_local_is_f64(&lhs.node)
            || self.expr_local_is_f64(&rhs.node)
        {
            ScalarTy::F64
        } else {
            ScalarTy::I64
        };

        let lt = self.emit_expr(lhs, Some(op_ty))?;
        self.emit_coerce(lt, op_ty);
        let rt = self.emit_expr(rhs, Some(op_ty))?;
        self.emit_coerce(rt, op_ty);

        match (op, op_ty) {
            (BinaryOp::Add, ScalarTy::I64) => {
                self.insns.push(Instruction::I64Add);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Add, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Add);
                Ok(ScalarTy::F64)
            }
            (BinaryOp::Sub, ScalarTy::I64) => {
                self.insns.push(Instruction::I64Sub);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Sub, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Sub);
                Ok(ScalarTy::F64)
            }
            (BinaryOp::Mul, ScalarTy::I64) => {
                self.insns.push(Instruction::I64Mul);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Mul, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Mul);
                Ok(ScalarTy::F64)
            }
            (BinaryOp::Div, _) => {
                self.insns.push(Instruction::F64Div);
                Ok(ScalarTy::F64)
            }
            (BinaryOp::IntDiv, _) => {
                self.insns.push(Instruction::I64DivS);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Rem, _) => {
                self.insns.push(Instruction::I64RemS);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Eq, ScalarTy::I64) => {
                self.insns.push(Instruction::I64Eq);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Eq, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Eq);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Neq, ScalarTy::I64) => {
                self.insns.push(Instruction::I64Ne);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Neq, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Ne);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Lt, ScalarTy::I64) => {
                self.insns.push(Instruction::I64LtS);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Lt, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Lt);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::LtEq, ScalarTy::I64) => {
                self.insns.push(Instruction::I64LeS);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::LtEq, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Le);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Gt, ScalarTy::I64) => {
                self.insns.push(Instruction::I64GtS);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::Gt, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Gt);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::GtEq, ScalarTy::I64) => {
                self.insns.push(Instruction::I64GeS);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::GtEq, ScalarTy::F64) => {
                self.insns.push(Instruction::F64Ge);
                self.insns.push(Instruction::I64ExtendI32U);
                Ok(ScalarTy::I64)
            }
            (BinaryOp::And | BinaryOp::Or, _) => unreachable!(),
        }
    }

    fn expr_local_is_f64(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Ident(n) => self.locals.get(n).is_some_and(|(_, t)| *t == ScalarTy::F64),
            Expr::VarIdent(n) => self
                .locals
                .get(n.trim_start_matches('$'))
                .is_some_and(|(_, t)| *t == ScalarTy::F64),
            Expr::Call { callee, .. } => {
                if let Expr::Ident(n) = &callee.node
                    && let Some(&idx) = self.fn_by_name.get(n)
                {
                    return self.fn_metas[idx].ret == ScalarTy::F64;
                }
                false
            }
            _ => false,
        }
    }

    fn emit_match(
        &mut self,
        scrutinee: &Spanned<Expr>,
        arms: &[roc_forge_syntax::ast::MatchArm],
        expected: Option<ScalarTy>,
    ) -> Result<ScalarTy, ScriptError> {
        let scrut_ty = self.emit_expr(scrutinee, None)?;
        let scrut_local = self.alloc_local(None, scrut_ty);
        self.insns.push(Instruction::LocalSet(scrut_local));
        let res_ty = expected.unwrap_or(self.ret_ty);
        self.emit_match_arms(scrut_local, scrut_ty, arms, res_ty)?;
        Ok(res_ty)
    }

    fn emit_match_arms(
        &mut self,
        scrut_local: u32,
        scrut_ty: ScalarTy,
        arms: &[roc_forge_syntax::ast::MatchArm],
        res_ty: ScalarTy,
    ) -> Result<(), ScriptError> {
        let Some((first, rest)) = arms.split_first() else {
            self.insns.push(Instruction::Unreachable);
            return Ok(());
        };
        match &first.pattern.node {
            Pattern::Wildcard => {
                let t = self.emit_expr(&first.body, Some(res_ty))?;
                self.emit_coerce(t, res_ty);
                Ok(())
            }
            Pattern::Ident(name) => {
                let bound = self.alloc_local(Some(name), scrut_ty);
                self.insns.push(Instruction::LocalGet(scrut_local));
                self.insns.push(Instruction::LocalSet(bound));
                let t = self.emit_expr(&first.body, Some(res_ty))?;
                self.emit_coerce(t, res_ty);
                Ok(())
            }
            Pattern::Int(raw) => {
                let val = raw.replace('_', "").parse::<i64>().map_err(|e| ScriptError::WasmError {
                    message: format!("invalid match int `{raw}`: {e}"),
                })?;
                self.insns.push(Instruction::LocalGet(scrut_local));
                self.emit_coerce(scrut_ty, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(val));
                self.insns.push(Instruction::I64Eq);
                self.insns
                    .push(Instruction::If(BlockType::Result(res_ty.to_val_type())));
                self.nesting += 1;
                let t = self.emit_expr(&first.body, Some(res_ty))?;
                self.emit_coerce(t, res_ty);
                self.insns.push(Instruction::Else);
                self.emit_match_arms(scrut_local, scrut_ty, rest, res_ty)?;
                self.nesting -= 1;
                self.insns.push(Instruction::End);
                Ok(())
            }
            Pattern::Bool(b) => {
                self.insns.push(Instruction::LocalGet(scrut_local));
                self.emit_coerce(scrut_ty, ScalarTy::I64);
                self.insns.push(Instruction::I64Const(i64::from(*b)));
                self.insns.push(Instruction::I64Eq);
                self.insns
                    .push(Instruction::If(BlockType::Result(res_ty.to_val_type())));
                self.nesting += 1;
                let t = self.emit_expr(&first.body, Some(res_ty))?;
                self.emit_coerce(t, res_ty);
                self.insns.push(Instruction::Else);
                self.emit_match_arms(scrut_local, scrut_ty, rest, res_ty)?;
                self.nesting -= 1;
                self.insns.push(Instruction::End);
                Ok(())
            }
            other => Err(ScriptError::WasmError {
                message: format!("direct WASM match does not support pattern `{other:?}`"),
            }),
        }
    }

    fn emit_block(
        &mut self,
        block: &Block,
        expected: Option<ScalarTy>,
    ) -> Result<ScalarTy, ScriptError> {
        for stmt in &block.stmts {
            match &stmt.node {
                Stmt::Let { pattern, value } => {
                    let Pattern::Ident(name) = &pattern.node else {
                        return Err(ScriptError::WasmError {
                            message: "direct WASM `let` supports simple identifier patterns".to_owned(),
                        });
                    };
                    let ty = self.emit_expr(value, None)?;
                    let idx = self.alloc_local(Some(name), ty);
                    self.insns.push(Instruction::LocalSet(idx));
                }
                Stmt::VarDecl { name, value } => {
                    let key = name.trim_start_matches('$');
                    let ty = self.emit_expr(value, None)?;
                    let idx = self.alloc_local(Some(key), ty);
                    self.insns.push(Instruction::LocalSet(idx));
                }
                Stmt::VarAssign { name, value } => {
                    let key = name.trim_start_matches('$');
                    let &(idx, target_ty) = self.locals.get(key).ok_or_else(|| ScriptError::WasmError {
                        message: format!("direct WASM assign to undeclared var `${key}`"),
                    })?;
                    let vt = self.emit_expr(value, Some(target_ty))?;
                    self.emit_coerce(vt, target_ty);
                    self.insns.push(Instruction::LocalSet(idx));
                }
                Stmt::Expr(e) => {
                    let _ = self.emit_expr(e, None)?;
                    self.insns.push(Instruction::Drop);
                }
                Stmt::While { cond, body } => {
                    self.insns.push(Instruction::Block(BlockType::Empty));
                    self.nesting += 1;
                    let break_level = self.nesting;
                    self.loop_break_depths.push(break_level);
                    self.insns.push(Instruction::Loop(BlockType::Empty));
                    self.nesting += 1;

                    let ct = self.emit_expr(cond, Some(ScalarTy::I64))?;
                    self.emit_coerce(ct, ScalarTy::I64);
                    self.insns.push(Instruction::I64Eqz);
                    self.insns.push(Instruction::BrIf(1));

                    let _ = self.emit_block(body, None)?;
                    self.insns.push(Instruction::Drop);
                    self.insns.push(Instruction::Br(0));

                    self.nesting -= 1;
                    self.insns.push(Instruction::End); // loop
                    self.loop_break_depths.pop();
                    self.nesting -= 1;
                    self.insns.push(Instruction::End); // block
                }
                Stmt::Break => {
                    let target = *self.loop_break_depths.last().ok_or_else(|| ScriptError::WasmError {
                        message: "`break` outside of `while` loop".to_owned(),
                    })?;
                    let rel = self.nesting - target;
                    self.insns.push(Instruction::Br(rel));
                }
                Stmt::Return(e) => {
                    let t = self.emit_expr(e, Some(self.ret_ty))?;
                    self.emit_coerce(t, self.ret_ty);
                    self.insns.push(Instruction::Return);
                }
                other @ Stmt::For { .. } => {
                    return Err(ScriptError::WasmError {
                        message: format!("direct WASM emitter does not support stmt `{other:?}`"),
                    });
                }
            }
        }
        if let Some(tail) = &block.tail {
            self.emit_expr(tail, expected)
        } else {
            let ty = expected.unwrap_or(ScalarTy::I64);
            match ty {
                ScalarTy::I64 => self.insns.push(Instruction::I64Const(0)),
                ScalarTy::F64 => self.insns.push(Instruction::F64Const(0.0)),
            }
            Ok(ty)
        }
    }

    fn emit_call(
        &mut self,
        callee: &Spanned<Expr>,
        args: &[Spanned<Expr>],
    ) -> Result<ScalarTy, ScriptError> {
        match &callee.node {
            Expr::Ident(name) => {
                let Some(&idx) = self.fn_by_name.get(name) else {
                    return Err(ScriptError::WasmError {
                        message: format!("direct WASM call to unknown function `{name}`"),
                    });
                };
                let target = self.fn_metas[idx].clone();
                if args.len() != target.params.len() {
                    return Err(ScriptError::InvalidArity {
                        callee: name.clone(),
                        expected: target.params.len(),
                        found: args.len(),
                    });
                }
                for (arg, (_, pty)) in args.iter().zip(target.params.iter()) {
                    let t = self.emit_expr(arg, Some(*pty))?;
                    self.emit_coerce(t, *pty);
                }
                self.insns.push(Instruction::Call(target.wasm_fn_idx));
                Ok(target.ret)
            }
            Expr::Qualified { path, member } => {
                let module_name = path.first().map_or("", String::as_str);
                if matches!(module_name, "Num" | "Math" | "I64" | "F64") {
                    return self.emit_builtin_intrinsic(module_name, member, args);
                }
                if !self.has_host_import {
                    return Err(ScriptError::CapabilityDenied {
                        module: module_name.to_owned(),
                        reason: "host calls require importing the capability module".to_owned(),
                    });
                }
                let (m_ptr, m_len) = self.data_pool.intern(module_name);
                let clean_fn = member.trim_end_matches('!');
                let (f_ptr, f_len) = self.data_pool.intern(clean_fn);
                self.insns
                    .push(Instruction::I32Const(i32::try_from(m_ptr).unwrap_or(0)));
                self.insns
                    .push(Instruction::I32Const(i32::try_from(m_len).unwrap_or(0)));
                self.insns
                    .push(Instruction::I32Const(i32::try_from(f_ptr).unwrap_or(0)));
                self.insns
                    .push(Instruction::I32Const(i32::try_from(f_len).unwrap_or(0)));
                if let Some(first_arg) = args.first() {
                    let at = self.emit_expr(first_arg, Some(ScalarTy::I64))?;
                    self.emit_coerce(at, ScalarTy::I64);
                } else {
                    self.insns.push(Instruction::I64Const(0));
                }
                // Imported host_call_i64 is always WASM function index 0.
                self.insns.push(Instruction::Call(0));
                Ok(ScalarTy::I64)
            }
            other => Err(ScriptError::WasmError {
                message: format!("direct WASM call unsupported callee `{other:?}`"),
            }),
        }
    }

    fn emit_builtin_intrinsic(
        &mut self,
        module: &str,
        func: &str,
        args: &[Spanned<Expr>],
    ) -> Result<ScalarTy, ScriptError> {
        match func {
            "abs" => {
                let arg = args.first().ok_or_else(|| ScriptError::InvalidArity {
                    callee: format!("{module}.abs"),
                    expected: 1,
                    found: 0,
                })?;
                let ty = self.emit_expr(arg, None)?;
                match ty {
                    ScalarTy::F64 => {
                        self.insns.push(Instruction::F64Abs);
                        Ok(ScalarTy::F64)
                    }
                    ScalarTy::I64 => {
                        let tmp = self.alloc_local(None, ScalarTy::I64);
                        self.insns.push(Instruction::LocalTee(tmp));
                        self.insns.push(Instruction::I64Const(0));
                        self.insns.push(Instruction::I64LtS);
                        self.insns.push(Instruction::If(BlockType::Result(ValType::I64)));
                        self.insns.push(Instruction::I64Const(0));
                        self.insns.push(Instruction::LocalGet(tmp));
                        self.insns.push(Instruction::I64Sub);
                        self.insns.push(Instruction::Else);
                        self.insns.push(Instruction::LocalGet(tmp));
                        self.insns.push(Instruction::End);
                        Ok(ScalarTy::I64)
                    }
                }
            }
            "sqrt" => {
                let arg = args.first().ok_or_else(|| ScriptError::InvalidArity {
                    callee: format!("{module}.sqrt"),
                    expected: 1,
                    found: 0,
                })?;
                let ty = self.emit_expr(arg, Some(ScalarTy::F64))?;
                self.emit_coerce(ty, ScalarTy::F64);
                self.insns.push(Instruction::F64Sqrt);
                Ok(ScalarTy::F64)
            }
            "floor" => {
                let arg = args.first().ok_or_else(|| ScriptError::InvalidArity {
                    callee: format!("{module}.floor"),
                    expected: 1,
                    found: 0,
                })?;
                let ty = self.emit_expr(arg, Some(ScalarTy::F64))?;
                self.emit_coerce(ty, ScalarTy::F64);
                self.insns.push(Instruction::F64Floor);
                Ok(ScalarTy::F64)
            }
            "ceil" => {
                let arg = args.first().ok_or_else(|| ScriptError::InvalidArity {
                    callee: format!("{module}.ceil"),
                    expected: 1,
                    found: 0,
                })?;
                let ty = self.emit_expr(arg, Some(ScalarTy::F64))?;
                self.emit_coerce(ty, ScalarTy::F64);
                self.insns.push(Instruction::F64Ceil);
                Ok(ScalarTy::F64)
            }
            "min" | "max" => {
                if args.len() != 2 {
                    return Err(ScriptError::InvalidArity {
                        callee: format!("{module}.{func}"),
                        expected: 2,
                        found: args.len(),
                    });
                }
                let ty = if expr_uses_float(&args[0].node)
                    || expr_uses_float(&args[1].node)
                    || self.expr_local_is_f64(&args[0].node)
                    || self.expr_local_is_f64(&args[1].node)
                {
                    ScalarTy::F64
                } else {
                    ScalarTy::I64
                };
                let t0 = self.emit_expr(&args[0], Some(ty))?;
                self.emit_coerce(t0, ty);
                let t1 = self.emit_expr(&args[1], Some(ty))?;
                self.emit_coerce(t1, ty);
                match (func, ty) {
                    ("min", ScalarTy::F64) => self.insns.push(Instruction::F64Min),
                    ("max", ScalarTy::F64) => self.insns.push(Instruction::F64Max),
                    (_, ScalarTy::I64) => {
                        let a = self.alloc_local(None, ScalarTy::I64);
                        let b = self.alloc_local(None, ScalarTy::I64);
                        self.insns.push(Instruction::LocalSet(b));
                        self.insns.push(Instruction::LocalSet(a));
                        self.insns.push(Instruction::LocalGet(a));
                        self.insns.push(Instruction::LocalGet(b));
                        if func == "min" {
                            self.insns.push(Instruction::I64LtS);
                        } else {
                            self.insns.push(Instruction::I64GtS);
                        }
                        self.insns.push(Instruction::If(BlockType::Result(ValType::I64)));
                        self.insns.push(Instruction::LocalGet(a));
                        self.insns.push(Instruction::Else);
                        self.insns.push(Instruction::LocalGet(b));
                        self.insns.push(Instruction::End);
                    }
                    _ => unreachable!(),
                }
                Ok(ty)
            }
            "to_f64" => {
                let arg = args.first().ok_or_else(|| ScriptError::InvalidArity {
                    callee: format!("{module}.to_f64"),
                    expected: 1,
                    found: 0,
                })?;
                let ty = self.emit_expr(arg, None)?;
                self.emit_coerce(ty, ScalarTy::F64);
                Ok(ScalarTy::F64)
            }
            "to_i64" => {
                let arg = args.first().ok_or_else(|| ScriptError::InvalidArity {
                    callee: format!("{module}.to_i64"),
                    expected: 1,
                    found: 0,
                })?;
                let ty = self.emit_expr(arg, None)?;
                self.emit_coerce(ty, ScalarTy::I64);
                Ok(ScalarTy::I64)
            }
            _ => Err(ScriptError::UndefinedSymbol {
                name: format!("{module}.{func}"),
            }),
        }
    }
}

fn emit_user_function(
    meta: &FnMeta,
    fn_metas: &[FnMeta],
    fn_by_name: &BTreeMap<String, usize>,
    has_host_import: bool,
    data_pool: &mut DataPool,
) -> Result<Function, ScriptError> {
    let mut emitter = FnEmitter::new(meta, fn_metas, fn_by_name, has_host_import, data_pool);
    let body_ty = emitter.emit_expr(&meta.body, Some(meta.ret))?;
    emitter.emit_coerce(body_ty, meta.ret);
    emitter.insns.push(Instruction::End);

    let locals_spec: Vec<(u32, ValType)> = emitter
        .extra_local_types
        .iter()
        .map(|&vt| (1u32, vt))
        .collect();
    let mut func = Function::new(locals_spec);
    for insn in &emitter.insns {
        func.instruction(insn);
    }
    Ok(func)
}
