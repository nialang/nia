// SPDX-License-Identifier: GPL-3.0-or-later
//! The compiler's support routines: the memory routines and integer and float
//! helpers that LLVM calls by their C and compiler-rt names.
//!
//! Every program's objects include one object that defines the routines the
//! program needs. These names belong to the platform's C ABI, not to Nia, so
//! the definitions are fallbacks: any other definition of a name in the link,
//! such as a C runtime's `memcpy`, takes precedence without a duplicate
//! definition, and the support objects of several Nia programs linked into
//! one image coexist.
//!
//! - ELF and Mach-O definitions are weak and hidden. A weak definition yields
//!   to a strong one even when the strong one arrives later, in an archive
//!   member pulled in for another symbol.
//! - A COFF weak definition does not survive a second copy (both copies
//!   define the same `.weak.<name>.default` symbol). The support object
//!   therefore defines `__nia_<name>` in a COMDAT that keeps any one copy, and
//!   every Nia object carries `/alternatename:<name>=__nia_<name>`, which the
//!   linker applies only after its library search finds no `<name>`.
//!
//! The support object is always a native object, never an LTO input: LLVM
//! introduces most calls to these routines during code generation, after LTO
//! has decided which definitions are used.
use nia_ast::{AssignOp, BinaryOp};
use nia_diagnostic::Diagnostic;
use nia_function_ir::{
    FunctionArrayElements, FunctionBody, FunctionBuiltinOperatorOp, FunctionCallee,
    FunctionDeferBody, FunctionExpr, FunctionExprKind, FunctionForHeader,
    FunctionMemoryIntrinsicSource, FunctionOp, FunctionPlace, FunctionPlaceBase, FunctionPlaceElem,
    FunctionSliceRange, FunctionTerminator,
};
use nia_llvm::{
    Context, FloatPredicate, IntPredicate, LlvmError,
    module::{Linkage, Visibility},
    pipeline::{PipelineLevel, optimize_module},
    target::TargetMachine,
    types::{BasicTypeEnum, FunctionType},
    values::{BasicMetadataValueEnum, BasicValueEnum, IntValue, PointerValue},
};
use nia_ty::{PrimitiveTy, TyKind};

use crate::program_index::ProgramIndex;

mod memory;
mod shifts;

pub(crate) fn required_symbols(
    index: &ProgramIndex,
    target: nia_target::TargetConfig,
) -> CompilerBuiltinSymbols {
    let mut collector = CompilerBuiltinCollector {
        symbols: CompilerBuiltinSymbols {
            zero_fill: memory::zero_fill_symbol(target),
            ..CompilerBuiltinSymbols::default()
        },
        // 32-bit targets lower 64-bit division through helper calls.
        wide_i64_div_rem: target.pointer_width() < 64,
        // MSVC-ABI objects that use floating point reference `_fltused`.
        windows_fltused: target.object_format() == nia_target::ObjectFormat::Coff,
    };
    collector.collect_program(index);
    // Wide arithmetic/conversion helpers also contain shifts that LLVM may
    // lower to libcalls, especially under size optimization.
    collector.symbols.u128_shifts |= collector.symbols.u128_div_rem
        || collector.symbols.i128_div_rem
        || collector.symbols.u128_from_f32
        || collector.symbols.u128_from_f64
        || collector.symbols.i128_from_f32
        || collector.symbols.i128_from_f64
        || collector.symbols.f32_from_u128
        || collector.symbols.f64_from_u128
        || collector.symbols.f32_from_i128
        || collector.symbols.f64_from_i128;
    collector.symbols.u64_shifts |= target.pointer_width() < 64
        && (collector.symbols.u128_shifts
            || collector.symbols.u64_div_rem
            || collector.symbols.i64_div_rem);
    collector.symbols
}

/// The support routines a program's code may call: the memory routines,
/// which every program has (see [`memory`]), and the helpers its operations
/// need.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CompilerBuiltinSymbols {
    /// The target's zero-fill routine, when it is not `memset`; see
    /// [`memory::zero_fill_symbol`].
    pub(crate) zero_fill: Option<&'static str>,
    pub(crate) windows_fltused: bool,
    pub(crate) u64_div_rem: bool,
    pub(crate) i64_div_rem: bool,
    pub(crate) u64_shifts: bool,
    pub(crate) u128_shifts: bool,
    pub(crate) u128_div_rem: bool,
    pub(crate) i128_div_rem: bool,
    pub(crate) u128_from_f32: bool,
    pub(crate) u128_from_f64: bool,
    pub(crate) i128_from_f32: bool,
    pub(crate) i128_from_f64: bool,
    pub(crate) f32_from_u128: bool,
    pub(crate) f64_from_u128: bool,
    pub(crate) f32_from_i128: bool,
    pub(crate) f64_from_i128: bool,
}

impl CompilerBuiltinSymbols {
    /// Returns every support routine that code generated for `target` may
    /// call, whatever the program.
    pub(crate) fn callable(target: nia_target::TargetConfig) -> Self {
        // 32-bit targets lower 64-bit division and shifts through helpers.
        let narrow = target.pointer_width() < 64;
        Self {
            zero_fill: memory::zero_fill_symbol(target),
            windows_fltused: target.object_format() == nia_target::ObjectFormat::Coff,
            u64_div_rem: narrow,
            i64_div_rem: narrow,
            u64_shifts: narrow,
            u128_shifts: true,
            u128_div_rem: true,
            i128_div_rem: true,
            u128_from_f32: true,
            u128_from_f64: true,
            i128_from_f32: true,
            i128_from_f64: true,
            f32_from_u128: true,
            f64_from_u128: true,
            f32_from_i128: true,
            f64_from_i128: true,
        }
    }

    /// Returns the names of the routines in this set.
    ///
    /// Keep this list beside the emitter flags: native-program validation uses
    /// it to reserve only helpers that the compiler-builtins object will own.
    pub(crate) fn external_definitions(self) -> impl Iterator<Item = &'static str> {
        [
            self.windows_fltused.then_some("_fltused"),
            self.u64_div_rem.then_some("__udivdi3"),
            self.u64_div_rem.then_some("__umoddi3"),
            self.i64_div_rem.then_some("__divdi3"),
            self.i64_div_rem.then_some("__moddi3"),
            self.u64_shifts.then_some("__ashldi3"),
            self.u64_shifts.then_some("__lshrdi3"),
            self.u64_shifts.then_some("__ashrdi3"),
            self.u128_shifts.then_some("__ashlti3"),
            self.u128_shifts.then_some("__lshrti3"),
            self.u128_shifts.then_some("__ashrti3"),
            self.u128_div_rem.then_some("__udivti3"),
            self.u128_div_rem.then_some("__umodti3"),
            self.i128_div_rem.then_some("__divti3"),
            self.i128_div_rem.then_some("__modti3"),
            self.u128_from_f32.then_some("__fixunssfti"),
            self.u128_from_f64.then_some("__fixunsdfti"),
            self.i128_from_f32.then_some("__fixsfti"),
            self.i128_from_f64.then_some("__fixdfti"),
            self.f32_from_u128.then_some("__floatuntisf"),
            self.f64_from_u128.then_some("__floatuntidf"),
            self.f32_from_i128.then_some("__floattisf"),
            self.f64_from_i128.then_some("__floattidf"),
        ]
        .into_iter()
        .flatten()
        .chain(memory::MEMORY_ROUTINES)
        .chain(self.zero_fill)
    }
}

#[derive(Debug, Default)]
struct CompilerBuiltinCollector {
    symbols: CompilerBuiltinSymbols,
    wide_i64_div_rem: bool,
    windows_fltused: bool,
}

impl CompilerBuiltinCollector {
    fn collect_program(&mut self, index: &ProgramIndex) {
        for module_id in index.module_ids() {
            let Some(module) = index.module(*module_id) else {
                // The module store lists registered owners before every payload is
                // published. Builtin discovery must only inspect visible modules.
                continue;
            };
            for function in &module.functions {
                if let Some(body) = &function.function_body {
                    self.collect_body(index, body);
                }
            }
            for function in &module.function_instances {
                if let Some(body) = &function.function_body {
                    self.collect_body(index, body);
                }
            }
        }
    }

    fn collect_body(&mut self, index: &ProgramIndex, body: &FunctionBody) {
        for block in &body.blocks {
            for op in &block.ops {
                self.collect_op(index, op);
            }
            self.collect_terminator(index, &block.terminator);
        }
    }

    fn collect_defer_body(&mut self, index: &ProgramIndex, body: &FunctionDeferBody) {
        for block in &body.blocks {
            for op in &block.ops {
                self.collect_op(index, op);
            }
            self.collect_terminator(index, &block.terminator);
        }
    }

    fn collect_op(&mut self, index: &ProgramIndex, op: &FunctionOp) {
        match op {
            FunctionOp::Binding(binding) => {
                if let Some(value) = &binding.value {
                    self.collect_expr(index, value);
                }
            }
            FunctionOp::StoreLocal { value, .. } | FunctionOp::Expr(value) => {
                self.collect_expr(index, value);
            }
            FunctionOp::MemoryIntrinsic(memory) => {
                self.collect_expr(index, &memory.dest);
                match &memory.source {
                    FunctionMemoryIntrinsicSource::Slice(expr)
                    | FunctionMemoryIntrinsicSource::Byte(expr) => {
                        self.collect_expr(index, expr);
                    }
                }
            }
            FunctionOp::Defer(body) => self.collect_defer_body(index, body),
        }
    }

    fn collect_terminator(&mut self, index: &ProgramIndex, terminator: &FunctionTerminator) {
        match terminator {
            FunctionTerminator::If { cond, .. } => self.collect_expr(index, cond),
            FunctionTerminator::Switch { target, arms, .. } => {
                self.collect_expr(index, target);
                for arm in arms {
                    self.collect_expr(index, &arm.pattern);
                }
            }
            FunctionTerminator::Try {
                value,
                error_conversion,
                ..
            } => {
                self.collect_expr(index, value);
                if let Some(conversion) = error_conversion {
                    self.collect_expr(index, conversion);
                }
            }
            FunctionTerminator::Loop { header, .. } => match header {
                FunctionForHeader::Infinite => {}
                FunctionForHeader::Condition(expr) => self.collect_expr(index, expr),
            },
            FunctionTerminator::Return { value, .. } | FunctionTerminator::Tail { value, .. } => {
                if let Some(value) = value {
                    self.collect_expr(index, value);
                }
            }
            FunctionTerminator::Error { .. }
            | FunctionTerminator::Branch { .. }
            | FunctionTerminator::Next { .. } => {}
        }
    }

    fn collect_expr(&mut self, index: &ProgramIndex, expr: &FunctionExpr) {
        match index.ty_kind(expr.ty) {
            Some(TyKind::Primitive(PrimitiveTy::U128 | PrimitiveTy::I128)) => {
                self.symbols.u128_shifts = true;
            }
            Some(TyKind::Primitive(PrimitiveTy::U64 | PrimitiveTy::I64))
                if self.wide_i64_div_rem =>
            {
                self.symbols.u64_shifts = true;
            }
            _ => {}
        }
        if self.windows_fltused
            && matches!(
                index.ty_kind(expr.ty),
                Some(TyKind::Primitive(PrimitiveTy::F32 | PrimitiveTy::F64))
            )
        {
            self.symbols.windows_fltused = true;
        }
        match &expr.kind {
            FunctionExprKind::Binary { lhs, op, rhs } => {
                self.collect_binary(index, lhs, *op);
                self.collect_expr(index, lhs);
                self.collect_expr(index, rhs);
            }
            FunctionExprKind::Assign { place, op, rhs } => {
                self.collect_assign(index, place, *op);
                self.collect_place(index, place);
                self.collect_expr(index, rhs);
            }
            FunctionExprKind::Range(range) => {
                if let Some(start) = &range.start {
                    self.collect_expr(index, start);
                }
                if let Some(end) = &range.end {
                    self.collect_expr(index, end);
                }
            }
            FunctionExprKind::RangeBound { range, .. } => self.collect_expr(index, range),
            FunctionExprKind::InlineAsm(asm) => {
                for input in &asm.inputs {
                    self.collect_expr(index, &input.value);
                }
                for output in &asm.outputs {
                    self.collect_place(index, &output.place);
                }
            }
            FunctionExprKind::Atomic(atomic) => self.collect_atomic(index, atomic),
            FunctionExprKind::StaticArrayPointer { array, .. } => self.collect_expr(index, array),
            FunctionExprKind::ArrayLiteral { elems } => match elems {
                FunctionArrayElements::List(elems) => {
                    for elem in elems {
                        self.collect_expr(index, elem);
                    }
                }
                FunctionArrayElements::Repeat { value, .. } => self.collect_expr(index, value),
            },
            FunctionExprKind::Tuple(elems) => {
                for elem in elems {
                    self.collect_expr(index, elem);
                }
            }
            FunctionExprKind::TupleField { value, .. } => self.collect_expr(index, value),
            FunctionExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.collect_expr(index, &field.value);
                }
            }
            FunctionExprKind::UnionLiteral { field, .. } => {
                self.collect_expr(index, &field.value);
            }
            FunctionExprKind::Unary { expr, .. }
            | FunctionExprKind::OptionalSome { expr }
            | FunctionExprKind::ErrorOk { expr }
            | FunctionExprKind::ErrorErr { expr }
            | FunctionExprKind::TaggedUnionTag { expr }
            | FunctionExprKind::TaggedUnionPayload { expr }
            | FunctionExprKind::Try { expr }
            | FunctionExprKind::CharFromU32 { value: expr }
            | FunctionExprKind::Discard(expr)
            | FunctionExprKind::TraitObjectUpcast { expr, .. }
            | FunctionExprKind::TraitObjectCoercion { expr, .. }
            | FunctionExprKind::CallableCoercion { state: expr, .. } => {
                self.collect_expr(index, expr)
            }
            FunctionExprKind::FunctionCallable { function } => self.collect_expr(index, function),
            FunctionExprKind::Cast {
                expr: inner,
                ty: target_ty,
            } => {
                self.collect_cast(index, inner.ty, *target_ty);
                self.collect_expr(index, inner);
            }
            FunctionExprKind::AddrOf(place) => self.collect_place(index, place),
            FunctionExprKind::Intrinsic { args, .. } => {
                for arg in args {
                    self.collect_expr(index, arg);
                }
            }
            FunctionExprKind::Call { callee, args } => {
                self.collect_callee(index, callee, args);
                for arg in args {
                    self.collect_expr(index, arg);
                }
            }
            FunctionExprKind::Field { lhs, .. } => self.collect_expr(index, lhs),
            FunctionExprKind::Index {
                lhs,
                index: element_index,
            } => {
                self.collect_expr(index, lhs);
                self.collect_expr(index, element_index);
            }
            FunctionExprKind::Slice { lhs, range, .. } => {
                self.collect_expr(index, lhs);
                self.collect_slice_range(index, range);
            }
            FunctionExprKind::EnumVariant { fields, .. } => {
                for field in fields {
                    self.collect_expr(index, field);
                }
            }
            FunctionExprKind::EnumTag { value }
            | FunctionExprKind::EnumPayloadField { value, .. } => self.collect_expr(index, value),
            FunctionExprKind::Error
            | FunctionExprKind::Integer(_)
            | FunctionExprKind::Float(_)
            | FunctionExprKind::String(_)
            | FunctionExprKind::ByteString(_)
            | FunctionExprKind::Char(_)
            | FunctionExprKind::ByteChar(_)
            | FunctionExprKind::Bool(_)
            | FunctionExprKind::Null
            | FunctionExprKind::ConstGeneric(_)
            | FunctionExprKind::AssociatedConstProjection(_)
            | FunctionExprKind::Local(_)
            | FunctionExprKind::Global(_)
            | FunctionExprKind::GlobalInstance { .. }
            | FunctionExprKind::Function(_)
            | FunctionExprKind::EnumConstructor(_)
            | FunctionExprKind::FunctionInstance { .. }
            | FunctionExprKind::ClosureFunctionPointer { .. }
            | FunctionExprKind::EnumVariantTag(_)
            | FunctionExprKind::BuiltinValue(_)
            | FunctionExprKind::CallerLocation(_)
            | FunctionExprKind::CurrentPackage { .. }
            | FunctionExprKind::Trap => {}
            FunctionExprKind::UnionStorageLiteral { relocations, .. } => {
                for relocation in relocations {
                    self.collect_expr(index, &relocation.pointee);
                }
            }
        }
    }

    fn collect_binary(&mut self, index: &ProgramIndex, lhs: &FunctionExpr, op: BinaryOp) {
        if !matches!(op, BinaryOp::Div | BinaryOp::Rem) {
            return;
        }
        match index.ty_kind(lhs.ty) {
            Some(TyKind::Primitive(PrimitiveTy::U64)) if self.wide_i64_div_rem => {
                self.symbols.u64_div_rem = true;
            }
            Some(TyKind::Primitive(PrimitiveTy::I64)) if self.wide_i64_div_rem => {
                self.symbols.i64_div_rem = true;
            }
            Some(TyKind::Primitive(PrimitiveTy::U128)) => self.symbols.u128_div_rem = true,
            Some(TyKind::Primitive(PrimitiveTy::I128)) => self.symbols.i128_div_rem = true,
            _ => {}
        }
    }

    fn collect_assign(&mut self, index: &ProgramIndex, place: &FunctionPlace, op: AssignOp) {
        if !matches!(op, AssignOp::Div | AssignOp::Rem) {
            return;
        }
        match index.ty_kind(place.ty) {
            Some(TyKind::Primitive(PrimitiveTy::U64)) if self.wide_i64_div_rem => {
                self.symbols.u64_div_rem = true;
            }
            Some(TyKind::Primitive(PrimitiveTy::I64)) if self.wide_i64_div_rem => {
                self.symbols.i64_div_rem = true;
            }
            Some(TyKind::Primitive(PrimitiveTy::U128)) => self.symbols.u128_div_rem = true,
            Some(TyKind::Primitive(PrimitiveTy::I128)) => self.symbols.i128_div_rem = true,
            _ => {}
        }
    }

    fn collect_cast(
        &mut self,
        index: &ProgramIndex,
        source_ty: nia_ids::InternedTyId,
        target_ty: nia_ids::InternedTyId,
    ) {
        match (index.ty_kind(source_ty), index.ty_kind(target_ty)) {
            (
                Some(TyKind::Primitive(PrimitiveTy::F32)),
                Some(TyKind::Primitive(PrimitiveTy::U128)),
            ) => self.symbols.u128_from_f32 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::F64)),
                Some(TyKind::Primitive(PrimitiveTy::U128)),
            ) => self.symbols.u128_from_f64 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::F32)),
                Some(TyKind::Primitive(PrimitiveTy::I128)),
            ) => self.symbols.i128_from_f32 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::F64)),
                Some(TyKind::Primitive(PrimitiveTy::I128)),
            ) => self.symbols.i128_from_f64 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::U128)),
                Some(TyKind::Primitive(PrimitiveTy::F32)),
            ) => self.symbols.f32_from_u128 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::U128)),
                Some(TyKind::Primitive(PrimitiveTy::F64)),
            ) => self.symbols.f64_from_u128 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::I128)),
                Some(TyKind::Primitive(PrimitiveTy::F32)),
            ) => self.symbols.f32_from_i128 = true,
            (
                Some(TyKind::Primitive(PrimitiveTy::I128)),
                Some(TyKind::Primitive(PrimitiveTy::F64)),
            ) => self.symbols.f64_from_i128 = true,
            _ => {}
        }
    }

    fn collect_atomic(&mut self, index: &ProgramIndex, atomic: &nia_function_ir::FunctionAtomic) {
        match atomic {
            nia_function_ir::FunctionAtomic::Load { ptr, .. } => self.collect_expr(index, ptr),
            nia_function_ir::FunctionAtomic::Store { ptr, value, .. }
            | nia_function_ir::FunctionAtomic::Rmw { ptr, value, .. } => {
                self.collect_expr(index, ptr);
                self.collect_expr(index, value);
            }
            nia_function_ir::FunctionAtomic::Cmpxchg {
                ptr,
                expected,
                desired,
                ..
            } => {
                self.collect_expr(index, ptr);
                self.collect_expr(index, expected);
                self.collect_expr(index, desired);
            }
            nia_function_ir::FunctionAtomic::Fence { .. } => {}
        }
    }

    fn collect_callee(
        &mut self,
        index: &ProgramIndex,
        callee: &FunctionCallee,
        args: &[FunctionExpr],
    ) {
        match callee {
            FunctionCallee::Tracked { callee, .. } => self.collect_callee(index, callee, args),
            FunctionCallee::BuiltinOperator(operator) => {
                if let FunctionBuiltinOperatorOp::Binary(op) = operator.op
                    && let Some(lhs) = args.first()
                {
                    self.collect_binary(index, lhs, op);
                }
            }
            FunctionCallee::ClosureEntry {
                state: receiver, ..
            }
            | FunctionCallee::Method { receiver, .. }
            | FunctionCallee::TraitMethod { receiver, .. }
            | FunctionCallee::DynamicTraitMethod { receiver, .. }
            | FunctionCallee::BuiltinMethod { receiver, .. }
            | FunctionCallee::BuiltinTraitMethodCall { receiver, .. }
            | FunctionCallee::Callable(receiver)
            | FunctionCallee::FunctionPointer(receiver) => self.collect_expr(index, receiver),
            FunctionCallee::Function(_)
            | FunctionCallee::FunctionInstance { .. }
            | FunctionCallee::TraitAssociatedFunction { .. } => {}
        }
    }

    fn collect_place(&mut self, index: &ProgramIndex, place: &FunctionPlace) {
        match &place.base {
            FunctionPlaceBase::Deref(expr) => self.collect_expr(index, expr),
            FunctionPlaceBase::Local(_)
            | FunctionPlaceBase::Global(_)
            | FunctionPlaceBase::GlobalInstance { .. }
            | FunctionPlaceBase::Error => {}
        }
        for elem in &place.elems {
            match elem {
                FunctionPlaceElem::Index(expr) => self.collect_expr(index, expr),
                FunctionPlaceElem::Field(_)
                | FunctionPlaceElem::TupleField(_)
                | FunctionPlaceElem::Error => {}
            }
        }
    }

    fn collect_slice_range(&mut self, index: &ProgramIndex, range: &FunctionSliceRange) {
        if let Some(start) = &range.start {
            self.collect_expr(index, start);
        }
        if let Some(end) = &range.end {
            self.collect_expr(index, end);
        }
    }
}

/// The pipeline the support routines are compiled with. They are toolchain
/// code that nothing debugs, so a program built for debugging still gets
/// optimized copies; the size levels keep their size goal.
pub(crate) fn pipeline_level(level: nia_opt::NiaOptimizationLevel) -> PipelineLevel {
    match crate::llvm_pipeline_level(level) {
        PipelineLevel::O0 | PipelineLevel::O1 => PipelineLevel::O2,
        level => level,
    }
}

pub(crate) fn emit_object(
    target: &TargetMachine,
    artifact_target: nia_target::TargetConfig,
    symbols: CompilerBuiltinSymbols,
    level: PipelineLevel,
) -> Result<Vec<u8>, Diagnostic> {
    let context = Context::create().map_err(diagnostic_from_llvm_error)?;
    let module = context
        .create_module("nia.compiler_builtins")
        .map_err(diagnostic_from_llvm_error)?;
    target
        .configure_module(&module)
        .map_err(|error| error.diagnostic())?;
    emit_routines(&context, &module, symbols, artifact_target)?;
    yield_to_other_definitions(&module, symbols, artifact_target)?;
    module.verify().map_err(diagnostic_from_llvm_error)?;
    optimize_module(&module, target, level).map_err(diagnostic_from_llvm_error)?;
    target
        .emit_object(&module)
        .map_err(diagnostic_from_llvm_error)
}

/// What a program's own definition of a support routine must be.
pub(crate) enum SupportRoutineContract<'ctx> {
    /// A function with this signature, the one code generation calls.
    Function(FunctionType<'ctx>),
    /// A data symbol of this type, such as MSVC's `_fltused`.
    Data(BasicTypeEnum<'ctx>),
}

/// The contract for `symbol` when it names a support routine that code for
/// `target` may call, or `None`. A program may define the routine itself,
/// and its definition then replaces Nia's for every call code generation
/// makes, so it must have the signature of Nia's own definition.
pub(crate) fn support_routine_contract<'ctx>(
    context: &'ctx Context,
    target: nia_target::TargetConfig,
    symbol: &str,
) -> Result<Option<SupportRoutineContract<'ctx>>, Diagnostic> {
    let callable = CompilerBuiltinSymbols::callable(target);
    if !callable
        .external_definitions()
        .any(|routine| routine == symbol)
    {
        return Ok(None);
    }
    let module = context
        .create_module("support_routine_contract")
        .map_err(diagnostic_from_llvm_error)?;
    emit_routines(context, &module, callable, target)?;
    Ok(Some(
        match module
            .get_function(symbol)
            .map_err(diagnostic_from_llvm_error)?
        {
            Some(function) => SupportRoutineContract::Function(
                function.get_type().map_err(diagnostic_from_llvm_error)?,
            ),
            None => SupportRoutineContract::Data(
                module
                    .get_global(symbol)
                    .map_err(diagnostic_from_llvm_error)?
                    .ok_or_else(|| {
                        diagnostic_from_llvm_error(LlvmError::ice(format!(
                            "support routine `{symbol}` was not defined"
                        )))
                    })?
                    .value_type()
                    .map_err(diagnostic_from_llvm_error)?,
            ),
        },
    ))
}

// Defines `symbols` for `target` under their platform names.
fn emit_routines<'ctx>(
    context: &'ctx Context,
    module: &nia_llvm::module::Module<'ctx>,
    symbols: CompilerBuiltinSymbols,
    target: nia_target::TargetConfig,
) -> Result<(), Diagnostic> {
    let windows_i128_abi =
        target.os() == nia_target::Os::Windows && target.arch() == nia_target::Arch::X86_64;
    let pointer_bits = target.pointer_width();
    memory::emit_memory_routines(context, module, pointer_bits, symbols.zero_fill)?;
    if symbols.u64_shifts {
        shifts::emit(context, module, 64, false).map_err(diagnostic_from_llvm_error)?;
    }
    if symbols.u128_shifts {
        shifts::emit(context, module, 128, windows_i128_abi).map_err(diagnostic_from_llvm_error)?;
    }
    if symbols.windows_fltused {
        let global = module
            .add_global(context.i32_type().into(), None, "_fltused")
            .map_err(diagnostic_from_llvm_error)?;
        let zero = context
            .i32_type()
            .const_int(0, false)
            .map_err(diagnostic_from_llvm_error)?;
        global
            .set_initializer(&zero)
            .map_err(diagnostic_from_llvm_error)?;
    }
    if symbols.u64_div_rem {
        emit_wide_div_rem(context, module, 64, false, false)?;
    }
    if symbols.i64_div_rem {
        emit_wide_div_rem(context, module, 64, true, false)?;
    }
    if symbols.u128_div_rem {
        emit_wide_div_rem(context, module, 128, false, windows_i128_abi)?;
    }
    if symbols.i128_div_rem {
        emit_wide_div_rem(context, module, 128, true, windows_i128_abi)?;
    }
    if symbols.u128_from_f32 {
        emit_i128_from_float(context, module, PrimitiveTy::F32, false, windows_i128_abi)?;
    }
    if symbols.u128_from_f64 {
        emit_i128_from_float(context, module, PrimitiveTy::F64, false, windows_i128_abi)?;
    }
    if symbols.i128_from_f32 {
        emit_i128_from_float(context, module, PrimitiveTy::F32, true, windows_i128_abi)?;
    }
    if symbols.i128_from_f64 {
        emit_i128_from_float(context, module, PrimitiveTy::F64, true, windows_i128_abi)?;
    }
    if symbols.f32_from_u128 {
        emit_i128_to_float(context, module, PrimitiveTy::F32, false, windows_i128_abi)?;
    }
    if symbols.f64_from_u128 {
        emit_i128_to_float(context, module, PrimitiveTy::F64, false, windows_i128_abi)?;
    }
    if symbols.f32_from_i128 {
        emit_i128_to_float(context, module, PrimitiveTy::F32, true, windows_i128_abi)?;
    }
    if symbols.f64_from_i128 {
        emit_i128_to_float(context, module, PrimitiveTy::F64, true, windows_i128_abi)?;
    }
    Ok(())
}

// Gives the definitions of `symbols` the linkage that lets every other
// definition of their names win; see the module documentation.
fn yield_to_other_definitions(
    module: &nia_llvm::module::Module<'_>,
    symbols: CompilerBuiltinSymbols,
    target: nia_target::TargetConfig,
) -> Result<(), Diagnostic> {
    for symbol in symbols.external_definitions() {
        let global = match module
            .get_function(symbol)
            .map_err(diagnostic_from_llvm_error)?
        {
            Some(function) => function.as_global_value(),
            None => module
                .get_global(symbol)
                .map_err(diagnostic_from_llvm_error)?
                .ok_or_else(|| {
                    diagnostic_from_llvm_error(LlvmError::ice(format!(
                        "support routine `{symbol}` was not defined"
                    )))
                })?,
        };
        match target.object_format() {
            nia_target::ObjectFormat::Elf | nia_target::ObjectFormat::MachO => {
                global.set_linkage(Linkage::WeakAny);
                global.set_visibility(Visibility::Hidden);
            }
            nia_target::ObjectFormat::Coff => {
                global.set_name(&coff_fallback_name(symbol));
                global.set_linkage(Linkage::WeakOdr);
                global.set_comdat_any(module);
            }
        }
    }
    add_fallback_directives(module, target);
    Ok(())
}

/// Names the definition that stands in for the support routine `symbol` on
/// COFF, where `symbol` itself stays undefined in Nia objects.
fn coff_fallback_name(symbol: &str) -> String {
    format!("__nia_{symbol}")
}

/// Directs a COFF link to the support routines for every routine name that
/// no other input defines. Every object Nia emits for `target` carries these
/// directives, so an object pulls in the support routines it calls even from
/// a static library.
pub(crate) fn add_fallback_directives(
    module: &nia_llvm::module::Module<'_>,
    target: nia_target::TargetConfig,
) {
    if target.object_format() != nia_target::ObjectFormat::Coff {
        return;
    }
    for symbol in CompilerBuiltinSymbols::callable(target).external_definitions() {
        module.add_linker_option(&format!(
            "/alternatename:{symbol}={}",
            coff_fallback_name(symbol)
        ));
    }
}

fn emit_i128_to_float<'ctx>(
    context: &'ctx Context,
    module: &nia_llvm::module::Module<'ctx>,
    target: PrimitiveTy,
    signed: bool,
    windows_i128_abi: bool,
) -> Result<(), Diagnostic> {
    let (format, precision) = match target {
        PrimitiveTy::F32 => (
            I128ToFloatFormat {
                target_ty: context.f32_type(),
                storage_ty: context.i32_type(),
                exponent_bias: 127,
                fraction_bits: 23,
                storage_bits: 32,
            },
            24_u32,
        ),
        PrimitiveTy::F64 => (
            I128ToFloatFormat {
                target_ty: context.f64_type(),
                storage_ty: context.i64_type(),
                exponent_bias: 1023,
                fraction_bits: 52,
                storage_bits: 64,
            },
            53_u32,
        ),
        _ => {
            return Err(diagnostic_from_llvm_error(LlvmError::ice(
                "i128 integer conversion builtin requires f32 or f64",
            )));
        }
    };
    let i128_ty = context.i128_type();
    let i128_argument_ty: BasicTypeEnum<'ctx> = if windows_i128_abi {
        windows_i128_result_type(context)
            .map_err(diagnostic_from_llvm_error)?
            .into()
    } else {
        i128_ty.into()
    };
    let fn_ty = format
        .target_ty
        .fn_type(&[i128_argument_ty], false)
        .map_err(diagnostic_from_llvm_error)?;
    let function_name = match (target, signed) {
        (PrimitiveTy::F32, true) => "__floattisf",
        (PrimitiveTy::F64, true) => "__floattidf",
        (PrimitiveTy::F32, false) => "__floatuntisf",
        (PrimitiveTy::F64, false) => "__floatuntidf",
        _ => {
            return Err(diagnostic_from_llvm_error(LlvmError::ice(
                "unsupported i128 integer conversion target",
            )));
        }
    };
    let function = module
        .add_function(function_name, fn_ty, Some(Linkage::External))
        .map_err(diagnostic_from_llvm_error)?;
    let entry = context
        .append_basic_block(function, "entry")
        .map_err(diagnostic_from_llvm_error)?;
    let zero_block = context
        .append_basic_block(function, "zero")
        .map_err(diagnostic_from_llvm_error)?;
    let classify_block = context
        .append_basic_block(function, "classify")
        .map_err(diagnostic_from_llvm_error)?;
    let exact_block = context
        .append_basic_block(function, "exact")
        .map_err(diagnostic_from_llvm_error)?;
    let round_block = context
        .append_basic_block(function, "round")
        .map_err(diagnostic_from_llvm_error)?;
    let builder = context
        .create_builder()
        .map_err(diagnostic_from_llvm_error)?;
    builder.position_at_end(entry);
    let value: BasicValueEnum<'ctx> = function
        .get_nth_param(0)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?;
    let value = if windows_i128_abi {
        builder
            .build_bit_cast(value, i128_ty, "value.i128")
            .and_then(BasicValueEnum::into_int_value)
            .map_err(diagnostic_from_llvm_error)?
    } else {
        value.into_int_value().map_err(diagnostic_from_llvm_error)?
    };
    let false_value = context
        .bool_type()
        .const_int(0, false)
        .map_err(diagnostic_from_llvm_error)?;
    let (magnitude, is_negative) = if signed {
        let is_negative = builder
            .build_int_compare(
                IntPredicate::SLT,
                value,
                i128_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
                "is_negative",
            )
            .map_err(diagnostic_from_llvm_error)?;
        let negative = builder
            .build_int_neg(value, "magnitude.negative")
            .map_err(diagnostic_from_llvm_error)?;
        let magnitude = builder
            .build_select(
                is_negative.into(),
                negative.into(),
                value.into(),
                "magnitude",
            )
            .and_then(|value| value.into_int_value())
            .map_err(diagnostic_from_llvm_error)?;
        (magnitude, is_negative)
    } else {
        (value, false_value)
    };
    let is_zero = builder
        .build_int_compare(
            IntPredicate::EQ,
            magnitude,
            i128_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
            "is_zero",
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_conditional_branch(is_zero, zero_block, classify_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(zero_block);
    let zero = format
        .target_ty
        .const_zero()
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_return(Some(&zero))
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(classify_block);
    let ctlz = nia_llvm::intrinsics::Intrinsic::find("llvm.ctlz")
        .and_then(|intrinsic| intrinsic.get_declaration(module, &[i128_ty.into()]))
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing ctlz intrinsic")))?;
    let leading = builder
        .build_call(
            ctlz,
            &[magnitude.into(), false_value.into()],
            "leading_zeros",
        )
        .map_err(diagnostic_from_llvm_error)?
        .try_as_basic_value()
        .unwrap_basic()
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let exponent = builder
        .build_int_sub(
            i128_ty
                .const_int(127, false)
                .map_err(diagnostic_from_llvm_error)?,
            leading,
            "exponent",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let requires_rounding = builder
        .build_int_compare(
            IntPredicate::UGE,
            exponent,
            i128_ty
                .const_int(u64::from(precision), false)
                .map_err(diagnostic_from_llvm_error)?,
            "requires_rounding",
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_conditional_branch(requires_rounding, round_block, exact_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(exact_block);
    let left_shift = builder
        .build_int_sub(
            i128_ty
                .const_int(u64::from(precision - 1), false)
                .map_err(diagnostic_from_llvm_error)?,
            exponent,
            "left_shift",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let significand = builder
        .build_left_shift(magnitude, left_shift, "significand")
        .map_err(diagnostic_from_llvm_error)?;
    emit_i128_to_float_return(
        &builder,
        i128_ty,
        format,
        significand,
        exponent,
        is_negative,
    )?;

    builder.position_at_end(round_block);
    let shift = builder
        .build_int_sub(
            exponent,
            i128_ty
                .const_int(u64::from(precision - 1), false)
                .map_err(diagnostic_from_llvm_error)?,
            "right_shift",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let significand = builder
        .build_right_shift(magnitude, shift, false, "significand")
        .map_err(diagnostic_from_llvm_error)?;
    let half_shift = builder
        .build_int_sub(
            shift,
            i128_ty
                .const_int(1, false)
                .map_err(diagnostic_from_llvm_error)?,
            "half_shift",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let one = i128_ty
        .const_int(1, false)
        .map_err(diagnostic_from_llvm_error)?;
    let halfway = builder
        .build_left_shift(one, half_shift, "halfway")
        .map_err(diagnostic_from_llvm_error)?;
    let remainder_mask = builder
        .build_left_shift(one, shift, "remainder_limit")
        .and_then(|limit| builder.build_int_sub(limit, one, "remainder_mask"))
        .map_err(diagnostic_from_llvm_error)?;
    let remainder = builder
        .build_and(magnitude, remainder_mask, "remainder")
        .map_err(diagnostic_from_llvm_error)?;
    let above_half = builder
        .build_int_compare(IntPredicate::UGT, remainder, halfway, "above_half")
        .map_err(diagnostic_from_llvm_error)?;
    let exactly_half = builder
        .build_int_compare(IntPredicate::EQ, remainder, halfway, "exactly_half")
        .map_err(diagnostic_from_llvm_error)?;
    let odd = builder
        .build_and(significand, one, "odd_bit")
        .and_then(|odd| {
            builder.build_int_compare(IntPredicate::NE, odd, i128_ty.const_zero()?, "odd")
        })
        .map_err(diagnostic_from_llvm_error)?;
    let tied_odd = builder
        .build_and(exactly_half, odd, "tied_odd")
        .map_err(diagnostic_from_llvm_error)?;
    let round_up = builder
        .build_or(above_half, tied_odd, "round_up")
        .map_err(diagnostic_from_llvm_error)?;
    let round_increment = builder
        .build_int_z_extend(round_up, i128_ty, "round_increment")
        .map_err(diagnostic_from_llvm_error)?;
    let rounded = builder
        .build_int_add(significand, round_increment, "rounded")
        .map_err(diagnostic_from_llvm_error)?;
    let carried = builder
        .build_int_compare(
            IntPredicate::EQ,
            rounded,
            i128_ty
                .const_u128(1_u128 << precision)
                .map_err(diagnostic_from_llvm_error)?,
            "carried",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let carried_significand = builder
        .build_right_shift(rounded, one, false, "carried_significand")
        .map_err(diagnostic_from_llvm_error)?;
    let final_significand = builder
        .build_select(
            carried.into(),
            carried_significand.into(),
            rounded.into(),
            "final_significand",
        )
        .and_then(|value| value.into_int_value())
        .map_err(diagnostic_from_llvm_error)?;
    let incremented_exponent = builder
        .build_int_add(exponent, one, "incremented_exponent")
        .map_err(diagnostic_from_llvm_error)?;
    let final_exponent = builder
        .build_select(
            carried.into(),
            incremented_exponent.into(),
            exponent.into(),
            "final_exponent",
        )
        .and_then(|value| value.into_int_value())
        .map_err(diagnostic_from_llvm_error)?;
    emit_i128_to_float_return(
        &builder,
        i128_ty,
        format,
        final_significand,
        final_exponent,
        is_negative,
    )
}

#[derive(Clone, Copy)]
struct I128ToFloatFormat<'ctx> {
    target_ty: nia_llvm::types::FloatType<'ctx>,
    storage_ty: nia_llvm::types::IntType<'ctx>,
    exponent_bias: u64,
    fraction_bits: u32,
    storage_bits: u32,
}

fn emit_i128_to_float_return<'ctx>(
    builder: &nia_llvm::builder::Builder<'ctx>,
    i128_ty: nia_llvm::types::IntType<'ctx>,
    format: I128ToFloatFormat<'ctx>,
    significand: IntValue<'ctx>,
    exponent: IntValue<'ctx>,
    is_negative: IntValue<'ctx>,
) -> Result<(), Diagnostic> {
    let fraction_mask = i128_ty
        .const_u128((1_u128 << format.fraction_bits) - 1)
        .map_err(diagnostic_from_llvm_error)?;
    let fraction = builder
        .build_and(significand, fraction_mask, "fraction")
        .and_then(|fraction| {
            builder.build_int_truncate(fraction, format.storage_ty, "fraction.bits")
        })
        .map_err(diagnostic_from_llvm_error)?;
    let exponent = builder
        .build_int_truncate(exponent, format.storage_ty, "exponent.bits")
        .and_then(|exponent| {
            builder.build_int_add(
                exponent,
                format.storage_ty.const_int(format.exponent_bias, false)?,
                "biased_exponent",
            )
        })
        .and_then(|exponent| {
            builder.build_left_shift(
                exponent,
                format
                    .storage_ty
                    .const_int(u64::from(format.fraction_bits), false)?,
                "exponent.field",
            )
        })
        .map_err(diagnostic_from_llvm_error)?;
    let sign = builder
        .build_int_z_extend(is_negative, format.storage_ty, "sign.bits")
        .and_then(|sign| {
            builder.build_left_shift(
                sign,
                format
                    .storage_ty
                    .const_int(u64::from(format.storage_bits - 1), false)?,
                "sign.field",
            )
        })
        .map_err(diagnostic_from_llvm_error)?;
    let bits = builder
        .build_or(exponent, fraction, "magnitude.bits")
        .and_then(|magnitude| builder.build_or(sign, magnitude, "result.bits"))
        .map_err(diagnostic_from_llvm_error)?;
    let result = builder
        .build_bit_cast(bits, format.target_ty, "result")
        .and_then(|value| value.into_float_value())
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_return(Some(&result))
        .map(|_| ())
        .map_err(diagnostic_from_llvm_error)
}

fn emit_i128_from_float<'ctx>(
    context: &'ctx Context,
    module: &nia_llvm::module::Module<'ctx>,
    source: PrimitiveTy,
    signed: bool,
    windows_i128_abi: bool,
) -> Result<(), Diagnostic> {
    let source_ty = match source {
        PrimitiveTy::F32 => context.f32_type(),
        PrimitiveTy::F64 => context.f64_type(),
        _ => {
            return Err(diagnostic_from_llvm_error(LlvmError::ice(
                "i128 float conversion builtin requires f32 or f64",
            )));
        }
    };
    let i64_ty = context.i64_type();
    let i128_ty = context.i128_type();
    let result_ty: BasicTypeEnum<'ctx> = if windows_i128_abi {
        windows_i128_result_type(context)
            .map_err(diagnostic_from_llvm_error)?
            .into()
    } else {
        i128_ty.into()
    };
    let fn_ty = result_ty
        .fn_type(&[source_ty.into()], false)
        .map_err(diagnostic_from_llvm_error)?;
    let function_name = match (source, signed) {
        (PrimitiveTy::F32, true) => "__fixsfti",
        (PrimitiveTy::F64, true) => "__fixdfti",
        (PrimitiveTy::F32, false) => "__fixunssfti",
        (PrimitiveTy::F64, false) => "__fixunsdfti",
        _ => {
            return Err(diagnostic_from_llvm_error(LlvmError::ice(
                "unsupported i128 float conversion source",
            )));
        }
    };
    let function = module
        .add_function(function_name, fn_ty, Some(Linkage::External))
        .map_err(diagnostic_from_llvm_error)?;
    let entry = context
        .append_basic_block(function, "entry")
        .map_err(diagnostic_from_llvm_error)?;
    let builder = context
        .create_builder()
        .map_err(diagnostic_from_llvm_error)?;
    builder.position_at_end(entry);
    let value = function
        .get_nth_param(0)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?
        .into_float_value()
        .map_err(diagnostic_from_llvm_error)?;
    let (magnitude, is_negative) = if signed {
        let is_negative = builder
            .build_float_compare(
                FloatPredicate::OLT,
                value,
                source_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
                "is_negative",
            )
            .map_err(diagnostic_from_llvm_error)?;
        let negative = builder
            .build_float_neg(value, "negative")
            .map_err(diagnostic_from_llvm_error)?;
        let magnitude = builder
            .build_select(
                is_negative.into(),
                negative.into(),
                value.into(),
                "magnitude",
            )
            .and_then(|value| value.into_float_value())
            .map_err(diagnostic_from_llvm_error)?;
        (magnitude, Some(is_negative))
    } else {
        (value, None)
    };
    let two_to_64 = source_ty
        .const_float(18_446_744_073_709_551_616.0)
        .map_err(diagnostic_from_llvm_error)?;
    let high_float = builder
        .build_float_div(magnitude, two_to_64, "high.float")
        .map_err(diagnostic_from_llvm_error)?;
    let high = builder
        .build_float_to_unsigned_int(high_float, i64_ty, "high")
        .map_err(diagnostic_from_llvm_error)?;
    let high_as_float = builder
        .build_unsigned_int_to_float(high, source_ty, "high.as_float")
        .map_err(diagnostic_from_llvm_error)?;
    let high_value = builder
        .build_float_mul(high_as_float, two_to_64, "high.value")
        .map_err(diagnostic_from_llvm_error)?;
    let low_float = builder
        .build_float_sub(magnitude, high_value, "low.float")
        .map_err(diagnostic_from_llvm_error)?;
    let low = builder
        .build_float_to_unsigned_int(low_float, i64_ty, "low")
        .map_err(diagnostic_from_llvm_error)?;
    let high = builder
        .build_int_z_extend(high, i128_ty, "high.wide")
        .and_then(|high| {
            builder.build_left_shift(high, i128_ty.const_int(64, false)?, "high.shifted")
        })
        .map_err(diagnostic_from_llvm_error)?;
    let low = builder
        .build_int_z_extend(low, i128_ty, "low.wide")
        .map_err(diagnostic_from_llvm_error)?;
    let magnitude = builder
        .build_or(high, low, "result")
        .map_err(diagnostic_from_llvm_error)?;
    let result = if let Some(is_negative) = is_negative {
        let negative = builder
            .build_int_neg(magnitude, "result.negative")
            .map_err(diagnostic_from_llvm_error)?;
        builder
            .build_select(
                is_negative.into(),
                negative.into(),
                magnitude.into(),
                "result.signed",
            )
            .and_then(|value| value.into_int_value())
            .map_err(diagnostic_from_llvm_error)?
    } else {
        magnitude
    };
    let result = if windows_i128_abi {
        builder
            .build_bit_cast(
                result,
                windows_i128_result_type(context).map_err(diagnostic_from_llvm_error)?,
                "result.abi",
            )
            .map_err(diagnostic_from_llvm_error)?
    } else {
        result.into()
    };
    builder
        .build_return(Some(&result))
        .map_err(diagnostic_from_llvm_error)?;
    Ok(())
}

fn emit_wide_div_rem<'ctx>(
    context: &'ctx Context,
    module: &nia_llvm::module::Module<'ctx>,
    bits: u32,
    signed: bool,
    windows_i128_abi: bool,
) -> Result<(), Diagnostic> {
    let int_ty = context
        .custom_width_int_type(bits)
        .map_err(diagnostic_from_llvm_error)?;
    let (div_name, rem_name, divmod_name) = match (bits, signed) {
        (64, false) => ("__udivdi3", "__umoddi3", "__nia_udivmoddi4"),
        (64, true) => ("__divdi3", "__moddi3", "__nia_sdivmoddi4"),
        (128, false) => ("__udivti3", "__umodti3", "__nia_udivmodti4"),
        (128, true) => ("__divti3", "__modti3", "__nia_sdivmodti4"),
        _ => {
            return Err(diagnostic_from_llvm_error(LlvmError::ice(
                "unsupported wide integer builtin width",
            )));
        }
    };
    let fn_ty = if windows_i128_abi && bits == 128 {
        windows_i128_result_type(context)
            .and_then(|result_ty| {
                result_ty.fn_type(
                    &[
                        context.ptr_type(nia_llvm::AddressSpace(0)).into(),
                        context.ptr_type(nia_llvm::AddressSpace(0)).into(),
                    ],
                    false,
                )
            })
            .map_err(diagnostic_from_llvm_error)?
    } else {
        int_ty
            .fn_type(&[int_ty.into(), int_ty.into()], false)
            .map_err(diagnostic_from_llvm_error)?
    };
    let div = module
        .add_function(div_name, fn_ty, Some(Linkage::External))
        .map_err(diagnostic_from_llvm_error)?;
    let rem = module
        .add_function(rem_name, fn_ty, Some(Linkage::External))
        .map_err(diagnostic_from_llvm_error)?;

    let divmod_ty = int_ty
        .fn_type(
            &[int_ty.into(), int_ty.into(), context.bool_type().into()],
            false,
        )
        .map_err(diagnostic_from_llvm_error)?;
    let divmod = module
        .add_function(divmod_name, divmod_ty, Some(Linkage::Internal))
        .map_err(diagnostic_from_llvm_error)?;

    let builder = context
        .create_builder()
        .map_err(diagnostic_from_llvm_error)?;
    let a = divmod
        .get_nth_param(0)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let b = divmod
        .get_nth_param(1)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let want_rem = divmod
        .get_nth_param(2)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;

    let entry = context
        .append_basic_block(divmod, "entry")
        .map_err(diagnostic_from_llvm_error)?;
    let loop_block = context
        .append_basic_block(divmod, "loop")
        .map_err(diagnostic_from_llvm_error)?;
    let body_block = context
        .append_basic_block(divmod, "body")
        .map_err(diagnostic_from_llvm_error)?;
    let sub_block = context
        .append_basic_block(divmod, "sub")
        .map_err(diagnostic_from_llvm_error)?;
    let cont_block = context
        .append_basic_block(divmod, "cont")
        .map_err(diagnostic_from_llvm_error)?;
    let done_block = context
        .append_basic_block(divmod, "done")
        .map_err(diagnostic_from_llvm_error)?;
    let trap_block = context
        .append_basic_block(divmod, "trap")
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(entry);
    let quotient = builder
        .build_alloca(int_ty, "quotient")
        .map_err(diagnostic_from_llvm_error)?;
    let remainder = builder
        .build_alloca(int_ty, "remainder")
        .map_err(diagnostic_from_llvm_error)?;
    let shift = builder
        .build_alloca(int_ty, "shift")
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(
            quotient,
            int_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(
            remainder,
            int_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(
            shift,
            int_ty
                .const_int(u64::from(bits), false)
                .map_err(diagnostic_from_llvm_error)?,
        )
        .map_err(diagnostic_from_llvm_error)?;
    let div_by_zero = builder
        .build_int_compare(
            IntPredicate::EQ,
            b,
            int_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
            "divzero",
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_conditional_branch(div_by_zero, trap_block, loop_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(trap_block);
    builder
        .build_unreachable()
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(loop_block);
    let current_shift = load_int(&builder, int_ty, shift, "shift.load")?;
    let keep_going = builder
        .build_int_compare(
            IntPredicate::UGT,
            current_shift,
            int_ty.const_zero().map_err(diagnostic_from_llvm_error)?,
            "keepgoing",
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_conditional_branch(keep_going, body_block, done_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(body_block);
    let next_shift = builder
        .build_int_sub(
            current_shift,
            int_ty
                .const_int(1, false)
                .map_err(diagnostic_from_llvm_error)?,
            "nextshift",
        )
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(shift, next_shift)
        .map_err(diagnostic_from_llvm_error)?;
    let rem_value = load_int(&builder, int_ty, remainder, "rem.load")?;
    let rem_carry = builder
        .build_right_shift(
            rem_value,
            int_ty
                .const_int(u64::from(bits - 1), false)
                .map_err(diagnostic_from_llvm_error)?,
            false,
            "rem.carry",
        )
        .and_then(|value| {
            builder.build_int_compare(
                IntPredicate::NE,
                value,
                int_ty.const_zero()?,
                "rem.carry.set",
            )
        })
        .map_err(diagnostic_from_llvm_error)?;
    let rem_shifted = builder
        .build_left_shift(
            rem_value,
            int_ty
                .const_int(1, false)
                .map_err(diagnostic_from_llvm_error)?,
            "rem.shift",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let one = int_ty
        .const_int(1, false)
        .map_err(diagnostic_from_llvm_error)?;
    let bit = builder
        .build_right_shift(a, next_shift, false, "bit.shift")
        .and_then(|value| builder.build_and(value, one, "bit"))
        .map_err(diagnostic_from_llvm_error)?;
    let rem_next = builder
        .build_or(rem_shifted, bit, "rem.next")
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(remainder, rem_next)
        .map_err(diagnostic_from_llvm_error)?;
    // Preserve the 129th bit separately so the remainder stays native-width.
    let rem_at_least_divisor = builder
        .build_int_compare(IntPredicate::UGE, rem_next, b, "rem.ge.divisor")
        .map_err(diagnostic_from_llvm_error)?;
    let can_sub = builder
        .build_or(rem_carry, rem_at_least_divisor, "cansub")
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_conditional_branch(can_sub, sub_block, cont_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(sub_block);
    let rem_sub = builder
        .build_int_sub(rem_next, b, "rem.sub")
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(remainder, rem_sub)
        .map_err(diagnostic_from_llvm_error)?;
    let quotient_value = load_int(&builder, int_ty, quotient, "quo.load")?;
    let quotient_bit = builder
        .build_left_shift(
            int_ty
                .const_int(1, false)
                .map_err(diagnostic_from_llvm_error)?,
            next_shift,
            "quo.bit",
        )
        .map_err(diagnostic_from_llvm_error)?;
    let quotient_next = builder
        .build_or(quotient_value, quotient_bit, "quo.next")
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_store(quotient, quotient_next)
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_unconditional_branch(cont_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(cont_block);
    builder
        .build_unconditional_branch(loop_block)
        .map_err(diagnostic_from_llvm_error)?;

    builder.position_at_end(done_block);
    let final_quotient = load_int(&builder, int_ty, quotient, "final.quo")?;
    let final_remainder = load_int(&builder, int_ty, remainder, "final.rem")?;
    let result = builder
        .build_select(
            want_rem.into(),
            final_remainder.into(),
            final_quotient.into(),
            "result",
        )
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    builder
        .build_return(Some(&result))
        .map_err(diagnostic_from_llvm_error)?;

    if signed {
        emit_wide_builtin_wrapper(context, div, divmod, bits, true, false, windows_i128_abi)?;
        emit_wide_builtin_wrapper(context, rem, divmod, bits, true, true, windows_i128_abi)?;
    } else {
        emit_wide_builtin_wrapper(context, div, divmod, bits, false, false, windows_i128_abi)?;
        emit_wide_builtin_wrapper(context, rem, divmod, bits, false, true, windows_i128_abi)?;
    }
    Ok(())
}

fn emit_wide_builtin_wrapper<'ctx>(
    context: &'ctx Context,
    function: nia_llvm::values::FunctionValue<'ctx>,
    divmod: nia_llvm::values::FunctionValue<'ctx>,
    bits: u32,
    signed: bool,
    want_rem: bool,
    windows_i128_abi: bool,
) -> Result<(), Diagnostic> {
    if signed {
        return emit_signed_wide_builtin_wrapper(
            context,
            function,
            divmod,
            bits,
            want_rem,
            windows_i128_abi,
        );
    }
    let int_ty = context
        .custom_width_int_type(bits)
        .map_err(diagnostic_from_llvm_error)?;
    let i1_ty = context.bool_type();
    let entry = context
        .append_basic_block(function, "entry")
        .map_err(diagnostic_from_llvm_error)?;
    let builder = context
        .create_builder()
        .map_err(diagnostic_from_llvm_error)?;
    builder.position_at_end(entry);
    let a = function
        .get_nth_param(0)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?;
    let a = if windows_i128_abi && bits == 128 {
        builder
            .build_load(
                int_ty,
                a.into_pointer_value().map_err(diagnostic_from_llvm_error)?,
                "arg.a",
            )
            .and_then(BasicValueEnum::into_int_value)
            .map_err(diagnostic_from_llvm_error)?
    } else {
        a.into_int_value().map_err(diagnostic_from_llvm_error)?
    };
    let b = function
        .get_nth_param(1)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?;
    let b = if windows_i128_abi && bits == 128 {
        builder
            .build_load(
                int_ty,
                b.into_pointer_value().map_err(diagnostic_from_llvm_error)?,
                "arg.b",
            )
            .and_then(BasicValueEnum::into_int_value)
            .map_err(diagnostic_from_llvm_error)?
    } else {
        b.into_int_value().map_err(diagnostic_from_llvm_error)?
    };
    let args: [BasicMetadataValueEnum<'ctx>; 3] = [
        a.into(),
        b.into(),
        i1_ty
            .const_int(want_rem as u64, false)
            .map_err(diagnostic_from_llvm_error)?
            .into(),
    ];
    let result = builder
        .build_call(divmod, &args, "builtin")
        .map_err(diagnostic_from_llvm_error)?
        .try_as_basic_value()
        .unwrap_basic()
        .map_err(diagnostic_from_llvm_error)?;
    let result = if windows_i128_abi && bits == 128 {
        let result_ty = windows_i128_result_type(context).map_err(diagnostic_from_llvm_error)?;
        builder
            .build_bit_cast(result, result_ty, "result.abi")
            .map_err(diagnostic_from_llvm_error)?
    } else {
        result
    };
    builder
        .build_return(Some(&result))
        .map_err(diagnostic_from_llvm_error)?;
    Ok(())
}

fn emit_signed_wide_builtin_wrapper<'ctx>(
    context: &'ctx Context,
    function: nia_llvm::values::FunctionValue<'ctx>,
    divmod: nia_llvm::values::FunctionValue<'ctx>,
    bits: u32,
    want_rem: bool,
    windows_i128_abi: bool,
) -> Result<(), Diagnostic> {
    let int_ty = context
        .custom_width_int_type(bits)
        .map_err(diagnostic_from_llvm_error)?;
    let i1_ty = context.bool_type();
    let entry = context
        .append_basic_block(function, "entry")
        .map_err(diagnostic_from_llvm_error)?;
    let builder = context
        .create_builder()
        .map_err(diagnostic_from_llvm_error)?;
    builder.position_at_end(entry);
    let a = function
        .get_nth_param(0)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?;
    let a = if windows_i128_abi && bits == 128 {
        builder
            .build_load(
                int_ty,
                a.into_pointer_value().map_err(diagnostic_from_llvm_error)?,
                "arg.a",
            )
            .and_then(BasicValueEnum::into_int_value)
            .map_err(diagnostic_from_llvm_error)?
    } else {
        a.into_int_value().map_err(diagnostic_from_llvm_error)?
    };
    let b = function
        .get_nth_param(1)
        .ok_or_else(|| diagnostic_from_llvm_error(LlvmError::ice("missing builtin param")))?
        .map_err(diagnostic_from_llvm_error)?;
    let b = if windows_i128_abi && bits == 128 {
        builder
            .build_load(
                int_ty,
                b.into_pointer_value().map_err(diagnostic_from_llvm_error)?,
                "arg.b",
            )
            .and_then(BasicValueEnum::into_int_value)
            .map_err(diagnostic_from_llvm_error)?
    } else {
        b.into_int_value().map_err(diagnostic_from_llvm_error)?
    };
    let zero = int_ty.const_zero().map_err(diagnostic_from_llvm_error)?;
    let a_neg = builder
        .build_int_compare(IntPredicate::SLT, a, zero, "a.neg")
        .map_err(diagnostic_from_llvm_error)?;
    let b_neg = builder
        .build_int_compare(IntPredicate::SLT, b, zero, "b.neg")
        .map_err(diagnostic_from_llvm_error)?;
    let neg_a = builder
        .build_int_neg(a, "neg.a")
        .map_err(diagnostic_from_llvm_error)?;
    let neg_b = builder
        .build_int_neg(b, "neg.b")
        .map_err(diagnostic_from_llvm_error)?;
    let abs_a = builder
        .build_select(a_neg.into(), neg_a.into(), a.into(), "abs.a")
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let abs_b = builder
        .build_select(b_neg.into(), neg_b.into(), b.into(), "abs.b")
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let args: [BasicMetadataValueEnum<'ctx>; 3] = [
        abs_a.into(),
        abs_b.into(),
        i1_ty
            .const_int(want_rem as u64, false)
            .map_err(diagnostic_from_llvm_error)?
            .into(),
    ];
    let unsigned = builder
        .build_call(divmod, &args, "unsigned")
        .map_err(diagnostic_from_llvm_error)?
        .try_as_basic_value()
        .unwrap_basic()
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let result_neg = if want_rem {
        a_neg
    } else {
        builder
            .build_xor(a_neg, b_neg, "result.neg")
            .map_err(diagnostic_from_llvm_error)?
    };
    let neg_unsigned = builder
        .build_int_neg(unsigned, "neg.unsigned")
        .map_err(diagnostic_from_llvm_error)?;
    let result = builder
        .build_select(
            result_neg.into(),
            neg_unsigned.into(),
            unsigned.into(),
            "result",
        )
        .map_err(diagnostic_from_llvm_error)?
        .into_int_value()
        .map_err(diagnostic_from_llvm_error)?;
    let result = if windows_i128_abi && bits == 128 {
        let result_ty = windows_i128_result_type(context).map_err(diagnostic_from_llvm_error)?;
        builder
            .build_bit_cast(result, result_ty, "result.abi")
            .map_err(diagnostic_from_llvm_error)?
    } else {
        result.into()
    };
    builder
        .build_return(Some(&result))
        .map_err(diagnostic_from_llvm_error)?;
    Ok(())
}

fn windows_i128_result_type<'ctx>(
    context: &'ctx Context,
) -> nia_llvm::LlvmResult<nia_llvm::types::VectorType<'ctx>> {
    BasicTypeEnum::from(context.i64_type()).vector_type(2)
}

fn load_int<'ctx>(
    builder: &nia_llvm::builder::Builder<'ctx>,
    ty: nia_llvm::types::IntType<'ctx>,
    ptr: PointerValue<'ctx>,
    name: &str,
) -> Result<IntValue<'ctx>, Diagnostic> {
    builder
        .build_load(ty, ptr, name)
        .and_then(BasicValueEnum::into_int_value)
        .map_err(diagnostic_from_llvm_error)
}

fn diagnostic_from_llvm_error(error: LlvmError) -> Diagnostic {
    error.diagnostic()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nia_backend_ir::BackendModuleStore;
    use nia_ids::ModuleIdAllocator;
    use nia_ty::TypeStore;

    use super::*;

    // The support object's definitions, as `emit_object` gives them.
    fn emit_definitions<'ctx>(
        context: &'ctx Context,
        module: &nia_llvm::module::Module<'ctx>,
        symbols: CompilerBuiltinSymbols,
        target: nia_target::TargetConfig,
    ) -> Result<(), Diagnostic> {
        emit_routines(context, module, symbols, target)?;
        yield_to_other_definitions(module, symbols, target)
    }

    #[test]
    fn support_routines_are_optimized_at_every_level() {
        use nia_opt::NiaOptimizationLevel as Nia;
        for (level, expected) in [
            (Nia::O0, PipelineLevel::O2),
            (Nia::O1, PipelineLevel::O2),
            (Nia::O2, PipelineLevel::O2),
            (Nia::O3, PipelineLevel::O3),
            (Nia::Os, PipelineLevel::Os),
            (Nia::Oz, PipelineLevel::Oz),
        ] {
            assert_eq!(pipeline_level(level), expected, "{level:?}");
        }
    }

    #[test]
    fn builtin_scan_skips_registered_but_unpublished_modules() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let store =
            Arc::new(BackendModuleStore::new([module_id]).expect("create backend module store"));
        let (index, _publisher) = ProgramIndex::new(
            store,
            Arc::new(TypeStore::new().expect("create type store")),
        );

        let target = nia_target::TargetConfig::parse("x86_64-unknown-linux").unwrap();
        assert_eq!(
            required_symbols(&index, target),
            CompilerBuiltinSymbols::default()
        );
    }

    #[test]
    fn darwin_images_define_the_zero_fill_routine_their_code_generator_calls() {
        let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
        let module_id = module_ids.allocate().expect("allocate module ID");
        let store =
            Arc::new(BackendModuleStore::new([module_id]).expect("create backend module store"));
        let (index, _publisher) = ProgramIndex::new(
            store,
            Arc::new(TypeStore::new().expect("create type store")),
        );
        for (target, expected) in [
            ("aarch64-apple-macos", Some("bzero")),
            ("x86_64-apple-macos", Some("__bzero")),
            ("aarch64-unknown-linux", None),
            ("x86_64-pc-windows-msvc", None),
        ] {
            let target = nia_target::TargetConfig::parse(target).unwrap();
            let symbols = required_symbols(&index, target);
            assert_eq!(symbols.zero_fill, expected, "{target:?}");
            assert_eq!(
                symbols
                    .external_definitions()
                    .any(|symbol| Some(symbol) == expected),
                expected.is_some(),
                "{target:?}"
            );
        }

        let context = Context::create().expect("create LLVM context");
        let module = context
            .create_module("nia.darwin.compiler_builtins")
            .expect("create LLVM module");
        emit_definitions(
            &context,
            &module,
            CompilerBuiltinSymbols {
                zero_fill: Some("bzero"),
                ..CompilerBuiltinSymbols::default()
            },
            nia_target::TargetConfig::parse("aarch64-apple-macos").unwrap(),
        )
        .expect("emit Darwin builtins");
        module.verify().expect("verify Darwin builtin module");
        let ir = module.ir_string().expect("render builtin IR");
        assert!(ir.contains("define weak hidden void @bzero(ptr "), "{ir}");
        assert!(ir.contains("define weak hidden ptr @memset(ptr "), "{ir}");
    }

    #[test]
    fn windows_i128_builtins_use_the_compiler_rt_vector_abi() {
        let context = Context::create().expect("create LLVM context");
        let module = context
            .create_module("nia.windows.compiler_builtins")
            .expect("create LLVM module");
        emit_definitions(
            &context,
            &module,
            CompilerBuiltinSymbols {
                u128_div_rem: true,
                i128_div_rem: true,
                u128_shifts: true,
                u128_from_f64: true,
                f64_from_u128: true,
                ..CompilerBuiltinSymbols::default()
            },
            nia_target::TargetConfig::parse("x86_64-pc-windows-msvc").unwrap(),
        )
        .expect("emit Windows i128 builtins");
        module.verify().expect("verify Windows builtin module");

        let ir = module.ir_string().expect("render builtin IR");
        for symbol in ["__udivti3", "__umodti3", "__divti3", "__modti3"] {
            let signature = ir
                .lines()
                .find(|line| line.contains(&format!("@__nia_{symbol}(")))
                .unwrap_or_else(|| panic!("missing {symbol} definition:\n{ir}"));
            assert!(
                signature.starts_with("define weak_odr <2 x i64> ")
                    && signature.contains("(ptr ")
                    && signature.matches("ptr ").count() == 2,
                "{symbol} does not use the Windows compiler-rt ABI:\n{signature}"
            );
        }
        for symbol in ["__ashlti3", "__lshrti3", "__ashrti3"] {
            assert!(
                ir.contains(&format!("define weak_odr <2 x i64> @__nia_{symbol}(ptr ")),
                "{symbol} must use the Windows compiler-rt ABI:\n{ir}"
            );
        }
        assert!(
            ir.contains("define weak_odr <2 x i64> @__nia___fixunsdfti(double "),
            "Windows float-to-i128 helper must return the vector ABI:\n{ir}"
        );
        assert!(
            ir.contains("define weak_odr double @__nia___floatuntidf(<2 x i64> "),
            "Windows i128-to-float helper must accept the vector ABI:\n{ir}"
        );
        assert!(
            ir.contains("%rem.carry") && !ir.contains("i129"),
            "wide division must preserve carry without widening the remainder:\n{ir}"
        );
    }

    #[test]
    fn wide_shift_builtins_use_compiler_rt_abi_without_recursive_wide_shifts() {
        let context = Context::create().expect("create LLVM context");
        let module = context
            .create_module("nia.shift.compiler_builtins")
            .expect("create LLVM module");
        emit_definitions(
            &context,
            &module,
            CompilerBuiltinSymbols {
                u64_shifts: true,
                u128_shifts: true,
                ..CompilerBuiltinSymbols::default()
            },
            nia_target::TargetConfig::parse("x86_64-unknown-linux").unwrap(),
        )
        .expect("emit shift builtins");
        module.verify().expect("verify shift builtin module");

        let ir = module.ir_string().expect("render shift builtin IR");
        for symbol in ["__ashldi3", "__lshrdi3", "__ashrdi3"] {
            assert!(
                ir.contains(&format!("define weak hidden i64 @{symbol}(i64 ")),
                "{symbol}:\n{ir}"
            );
        }
        for symbol in ["__ashlti3", "__lshrti3", "__ashrti3"] {
            assert!(
                ir.contains(&format!("define weak hidden i128 @{symbol}(i128 ")),
                "{symbol}:\n{ir}"
            );
        }
        assert!(
            !ir.lines()
                .any(|line| line.contains("call") && line.contains("@__ashl")),
            "{ir}"
        );
        assert!(
            !ir.lines().any(|line| line.contains("shl i128")
                || line.contains("lshr i128")
                || line.contains("ashr i128")),
            "{ir}"
        );
    }

    #[test]
    fn windows_builtin_runtime_defines_fltused_as_data() {
        let context = Context::create().expect("create LLVM context");
        let module = context
            .create_module("nia.windows.fltused")
            .expect("create LLVM module");
        emit_definitions(
            &context,
            &module,
            CompilerBuiltinSymbols {
                windows_fltused: true,
                ..CompilerBuiltinSymbols::default()
            },
            nia_target::TargetConfig::parse("x86_64-pc-windows-msvc").unwrap(),
        )
        .expect("emit Windows ABI support");

        module.verify().expect("verify Windows ABI support");
        let ir = module.ir_string().expect("render Windows ABI support");
        assert!(
            ir.contains("@__nia__fltused = weak_odr global i32 0, comdat"),
            "{ir}"
        );
    }

    // Each routine yields to any other definition of its name in the link: a
    // weak definition on ELF and Mach-O, and on COFF a COMDAT fallback that an
    // `/alternatename` directive names only when nothing else defines it.
    #[test]
    fn support_routines_yield_to_other_definitions_of_their_names() {
        let symbols = CompilerBuiltinSymbols {
            u128_div_rem: true,
            ..CompilerBuiltinSymbols::default()
        };
        for target in ["x86_64-unknown-linux", "aarch64-apple-macos"] {
            let context = Context::create().expect("create LLVM context");
            let module = context.create_module("support").expect("create module");
            let target = nia_target::TargetConfig::parse(target).unwrap();
            emit_definitions(&context, &module, symbols, target).expect("emit support");
            module.verify().expect("verify support module");
            let ir = module.ir_string().expect("render support IR");
            for symbol in symbols.external_definitions() {
                assert!(
                    ir.lines()
                        .any(|line| line.starts_with("define weak hidden ")
                            && line.contains(&format!(" @{symbol}("))),
                    "{target:?} {symbol}:\n{ir}"
                );
            }
            assert!(
                !ir.contains("comdat") && !ir.contains("llvm.linker.options"),
                "{ir}"
            );
        }

        let context = Context::create().expect("create LLVM context");
        let module = context.create_module("support").expect("create module");
        let target = nia_target::TargetConfig::parse("x86_64-pc-windows-msvc").unwrap();
        emit_definitions(&context, &module, symbols, target).expect("emit support");
        module.verify().expect("verify support module");
        let ir = module.ir_string().expect("render support IR");
        for symbol in symbols.external_definitions() {
            let fallback = format!("__nia_{symbol}");
            assert!(
                ir.contains(&format!("${fallback} = comdat any")),
                "{symbol}:\n{ir}"
            );
            assert!(
                ir.lines().any(|line| line.starts_with("define weak_odr ")
                    && line.contains(&format!(" @{fallback}("))),
                "{symbol}:\n{ir}"
            );
            assert!(!ir.contains(&format!(" @{symbol}(")), "{symbol}:\n{ir}");
            assert!(
                ir.contains(&format!("!\"/alternatename:{symbol}={fallback}\"")),
                "{symbol}:\n{ir}"
            );
        }
    }

    // A COFF object names a fallback for every routine any program may call,
    // so a static library's objects find the routines they use.
    #[test]
    fn coff_directives_cover_every_callable_routine() {
        let cases: [(&str, &[&str], &[&str]); 2] = [
            (
                "x86_64-pc-windows-msvc",
                &["memcpy", "_fltused", "__udivti3"],
                &["__udivdi3", "bzero"],
            ),
            (
                "aarch64-pc-windows-msvc",
                &["memmove", "__floattidf"],
                &["__ashldi3"],
            ),
        ];
        for (target, present, absent) in cases {
            let context = Context::create().expect("create LLVM context");
            let module = context.create_module("unit").expect("create module");
            add_fallback_directives(&module, nia_target::TargetConfig::parse(target).unwrap());
            let ir = module.ir_string().expect("render unit IR");
            for symbol in present {
                assert!(
                    ir.contains(&format!("/alternatename:{symbol}=__nia_{symbol}\"")),
                    "{target} {symbol}:\n{ir}"
                );
            }
            for symbol in absent {
                assert!(
                    !ir.contains(&format!(":{symbol}=")),
                    "{target} {symbol}:\n{ir}"
                );
            }
        }
        let context = Context::create().expect("create LLVM context");
        let module = context.create_module("unit").expect("create module");
        add_fallback_directives(
            &module,
            nia_target::TargetConfig::parse("x86_64-unknown-linux").unwrap(),
        );
        let ir = module.ir_string().expect("render unit IR");
        assert!(!ir.contains("llvm.linker.options"), "{ir}");
    }
}
