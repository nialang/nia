// SPDX-License-Identifier: GPL-3.0-or-later
use nia_ast::AssignOp;
use nia_diagnostic::Diagnostic;
use nia_function_ir::{
    FunctionExpr, FunctionExprKind, FunctionPlace, FunctionPlaceBase, FunctionPlaceElem,
    FunctionSliceRange,
};
use nia_ids::InternedTyId;
use nia_llvm::{
    types::BasicTypeEnum,
    values::{BasicValueEnum, IntValue, PointerValue, StructValue},
};
use nia_span::Span;
use nia_ty::TyKind;

use super::FunctionCodegen;
use super::traps::TrapCause;

impl<'m, 'ctx, 'a> FunctionCodegen<'m, 'ctx, 'a> {
    pub(super) fn emit_addr_of(
        &mut self,
        expr: &FunctionExpr,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        match &expr.kind {
            FunctionExprKind::AddrOf(place) => self.emit_typed_place_addr(place),
            FunctionExprKind::Global(_)
            | FunctionExprKind::GlobalInstance { .. }
            | FunctionExprKind::Local(_)
            | FunctionExprKind::Unary {
                op: nia_ast::UnaryOp::Deref,
                ..
            }
            | FunctionExprKind::Field { .. }
            | FunctionExprKind::Index { .. } => self.emit_place_addr(expr.span, expr),
            FunctionExprKind::StaticArrayPointer {
                allocation, array, ..
            } => self
                .emit_static_array_pointer(expr.span, *allocation, array)?
                .into_pointer_value()
                .map_err(|_| self.error(expr.span, "static array pointer value is not a pointer")),
            _ => Err(self.error(expr.span, "expression is not a place")),
        }
    }

    fn emit_place_addr(
        &mut self,
        span: Span,
        expr: &FunctionExpr,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        match &expr.kind {
            FunctionExprKind::Global(def_id) => self
                .module
                .globals
                .get(def_id)
                .map(|global| global.as_pointer_value())
                .ok_or_else(|| self.error(span, "missing global value")),
            FunctionExprKind::GlobalInstance {
                def_id,
                arg_module_id,
                args,
                const_args,
            } => self
                .module
                .global_instances
                .get(&(*def_id, *arg_module_id, args.clone(), const_args.clone()))
                .map(|global| global.as_pointer_value())
                .ok_or_else(|| self.error(span, "missing global instance value")),
            FunctionExprKind::Local(local_id) => self.local_addr(*local_id, span),
            FunctionExprKind::Unary {
                op: nia_ast::UnaryOp::Deref,
                expr,
            } => Ok(self.emit_expr(expr)?.into_pointer_value()?),
            FunctionExprKind::Field { lhs, field } => {
                let (base_ty, base_ptr) = self.emit_struct_base_addr(lhs)?;
                if let Some((def_id, _)) = self.module_field_base_type(lhs.ty)
                    && self.module.is_union_def(def_id)
                {
                    return Ok(base_ptr);
                }
                if self.is_zero_sized_field(lhs.ty, *field, span)? {
                    return Ok(base_ptr);
                }
                let field_index = self.field_index(lhs.ty, *field, span)?;
                unsafe {
                    self.builder
                        .build_struct_gep(base_ty, base_ptr, field_index, "fieldptr")
                }
                .map_err(|_| self.error(span, "failed to build field address"))
            }
            FunctionExprKind::Index { lhs, index } => self.emit_index_expr_addr(span, lhs, index),
            FunctionExprKind::AddrOf(place) => self.emit_typed_place_addr(place),
            _ => Err(self.error(span, "expression is not a place")),
        }
    }

    fn module_field_base_type(
        &self,
        ty: InternedTyId,
    ) -> Option<(nia_ids::GlobalDefId, Vec<InternedTyId>)> {
        match self.module.ty_kind(ty) {
            Some(TyKind::Nominal { def_id, args, .. }) => Some((*def_id, args.clone())),
            Some(TyKind::Pointer { elem, .. }) => self.module_field_base_type(*elem),
            _ => None,
        }
    }

    pub(super) fn emit_slice(
        &mut self,
        span: Span,
        result_ty: InternedTyId,
        lhs: &FunctionExpr,
        range: &FunctionSliceRange,
    ) -> Result<BasicValueEnum<'ctx>, Diagnostic> {
        let elem_ty = match self.module.ty_kind(result_ty) {
            Some(TyKind::Slice { elem, .. }) => *elem,
            _ => return Err(self.error(span, "slice result is not a slice type")),
        };
        let (base_ptr, base_len) = self.emit_slice_base(span, lhs, elem_ty)?;
        let start = self.emit_range_start(range)?;
        // Array and slice bases know their length. A pointer base is a run
        // of elements whose length the program guarantees, so its explicit
        // range is not checked.
        let checked = matches!(
            self.module.ty_kind(lhs.ty),
            Some(TyKind::Array { .. } | TyKind::Slice { .. })
        );
        let end = self.emit_checked_range_end(span, range, base_len, start, checked)?;
        // A checked range has `start <= end`, so its length cannot wrap;
        // saying so lets the optimizer carry the base's bounds into the
        // slice, where they prove later checks against its length.
        let len = if checked {
            self.builder.build_int_nuw_sub(end, start, "slicelen")
        } else {
            self.builder.build_int_sub(end, start, "slicelen")
        }
        .map_err(|_| self.error(span, "failed to compute slice length"))?;
        let ptr = self.emit_elem_offset_ptr(span, elem_ty, base_ptr, start, "sliceptr")?;
        self.build_slice_value(ptr, len)
    }

    fn emit_index_expr_addr(
        &mut self,
        span: Span,
        lhs: &FunctionExpr,
        index: &FunctionExpr,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let index_value = self.emit_usize_value(index)?;
        match self.module.ty_kind(lhs.ty) {
            Some(TyKind::Array { len, .. }) => {
                let len = self.module.array_len(len, span)?;
                let base_ptr = self.emit_array_base_addr(lhs)?;
                self.emit_index_check(span, index_value, len)?;
                self.emit_array_elem_ptr(span, lhs.ty, base_ptr, index_value, "elemptr")
            }
            Some(TyKind::Pointer { elem, .. }) => {
                let base_ptr = self.emit_expr(lhs)?.into_pointer_value()?;
                let elem_ty = self.module.llvm_basic_type(*elem, span)?;
                unsafe {
                    self.builder
                        .build_gep(elem_ty, base_ptr, &[index_value], "ptrelem")
                        .map_err(|_| self.error(span, "failed to build pointer element address"))
                }
            }
            Some(TyKind::Slice { elem, .. }) => {
                let slice = self
                    .emit_expr(lhs)?
                    .into_struct_value()
                    .map_err(|_| self.error(span, "index base slice value is not a struct"))?;
                let base_ptr = self.extract_slice_ptr(span, slice)?;
                let len = self.extract_slice_len(span, slice)?;
                self.emit_bound_check(span, TrapCause::Index, index_value, len, false)?;
                let elem_ty = self.module.llvm_basic_type(*elem, span)?;
                unsafe {
                    self.builder
                        .build_gep(elem_ty, base_ptr, &[index_value], "sliceelem")
                        .map_err(|_| self.error(span, "failed to build slice element address"))
                }
            }
            _ => Err(self.error(span, "index base must be an array, pointer, or slice")),
        }
    }

    /// The address of the first element and the element count of a slice
    /// base, viewed as a run of `elem` values.
    ///
    /// `elem` comes from the slice's type. Slicing a pointer `&P` with a range
    /// yields `&[P]`, a run of `P` values that starts at the pointee, even
    /// when `P` is an array. A pointer to an array `&[E; N]` converted where
    /// `&[E]` is expected yields the array's own elements instead; that
    /// conversion is the only way a pointer base has an element type other
    /// than its pointee.
    fn emit_slice_base(
        &mut self,
        span: Span,
        lhs: &FunctionExpr,
        elem: InternedTyId,
    ) -> Result<(PointerValue<'ctx>, IntValue<'ctx>), Diagnostic> {
        let usize_ty = self.module.usize_llvm_type(span)?;
        match self.module.ty_kind(lhs.ty) {
            Some(TyKind::Array { len, .. }) => {
                let base_ptr = self.emit_array_base_addr(lhs)?;
                let len = usize_ty.const_int(self.module.array_len(len, span)?, false)?;
                Ok((base_ptr, len))
            }
            Some(TyKind::Pointer { elem: pointee, .. }) => {
                let ptr = self.emit_expr(lhs)?.into_pointer_value()?;
                let len = if self.module.same_type(*pointee, elem) {
                    1
                } else {
                    match self.module.ty_kind(*pointee) {
                        Some(TyKind::Array { len, .. }) => self.module.array_len(len, span)?,
                        _ => {
                            return Err(self.error(
                                span,
                                "slice element is neither the pointee nor its array element",
                            ));
                        }
                    }
                };
                Ok((ptr, usize_ty.const_int(len, false)?))
            }
            Some(TyKind::Slice { .. }) => {
                let slice = self
                    .emit_expr(lhs)?
                    .into_struct_value()
                    .map_err(|_| self.error(span, "slice base value is not a struct"))?;
                let ptr = self.extract_slice_ptr(span, slice)?;
                let len = self.extract_slice_len(span, slice)?;
                Ok((ptr, len))
            }
            Some(TyKind::Error) => Err(self.error(span, "invalid slice base")),
            None => Err(self.error(
                span,
                "slice base type is missing from backend type interner",
            )),
            _ => Err(self.error(span, "slice base must be an array, pointer, or slice")),
        }
    }

    /// The address of element `index` of the array of type `array_ty` at
    /// `base_ptr`. Elements are addressed by their own type, which also
    /// covers arrays that occupy no storage: a zero-length array, or one of
    /// zero-sized elements, lowers to an empty LLVM type that cannot be
    /// indexed.
    pub(super) fn emit_array_elem_ptr(
        &self,
        span: Span,
        array_ty: InternedTyId,
        base_ptr: PointerValue<'ctx>,
        index: IntValue<'ctx>,
        name: &str,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let elem_ty = self.array_elem_ty(array_ty, span)?;
        self.emit_elem_offset_ptr(span, elem_ty, base_ptr, index, name)
    }

    fn emit_elem_offset_ptr(
        &self,
        span: Span,
        elem_ty: InternedTyId,
        base_ptr: PointerValue<'ctx>,
        index: IntValue<'ctx>,
        name: &str,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        if self.is_zero_sized(elem_ty) {
            return Ok(base_ptr);
        }
        let elem_llvm_ty = self.module.llvm_basic_type(elem_ty, span)?;
        unsafe {
            self.builder
                .build_gep(elem_llvm_ty, base_ptr, &[index], name)
                .map_err(|_| self.error(span, "failed to build element pointer"))
        }
    }

    fn emit_array_base_addr(
        &mut self,
        lhs: &FunctionExpr,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        self.emit_memory_operand(lhs)
    }

    pub(super) fn emit_static_array_pointer(
        &mut self,
        span: Span,
        allocation: nia_function_ir::PromotedAllocationId,
        array: &FunctionExpr,
    ) -> Result<BasicValueEnum<'ctx>, Diagnostic> {
        self.emit_promoted_array_allocation(allocation, array, span)
            .map(Into::into)
    }

    fn emit_range_start(
        &mut self,
        range: &FunctionSliceRange,
    ) -> Result<IntValue<'ctx>, Diagnostic> {
        if let Some(start) = &range.start {
            self.emit_usize_value(start)
        } else {
            Ok(self
                .module
                .usize_llvm_type(Span::default())?
                .const_int(0, false)?)
        }
    }

    /// Traps unless `index < len` for an array of constant length `len`.
    fn emit_index_check(
        &mut self,
        span: Span,
        index: IntValue<'ctx>,
        len: u64,
    ) -> Result<(), Diagnostic> {
        let len = index.get_type()?.const_int(len, false)?;
        self.emit_bound_check(span, TrapCause::Index, index, len, false)
    }

    /// The exclusive end of `range` over a base of `base_len` elements. When
    /// `checked`, the end must not pass `base_len` and the start must not pass
    /// the end. An inclusive end is compared before adding one, so
    /// `..=usize::MAX` cannot wrap around.
    fn emit_checked_range_end(
        &mut self,
        span: Span,
        range: &FunctionSliceRange,
        base_len: IntValue<'ctx>,
        start: IntValue<'ctx>,
        checked: bool,
    ) -> Result<IntValue<'ctx>, Diagnostic> {
        let written = if let Some(end) = &range.end {
            self.emit_usize_value(end)?
        } else {
            base_len
        };
        if checked {
            let (cause, order) = if range.inclusive {
                (TrapCause::SliceInclusiveEnd, TrapCause::SliceInclusiveOrder)
            } else {
                (TrapCause::SliceEnd, TrapCause::SliceOrder)
            };
            self.emit_bound_check(span, cause, written, base_len, !range.inclusive)?;
            // `start <= end`; for `a..=b`, `start <= b + 1`, which cannot
            // overflow now that `b < len`.
            let end = self.emit_range_end_from(range, written, true)?;
            self.emit_bound_check_reporting(span, order, start, end, written)?;
            return Ok(end);
        }
        self.emit_range_end_from(range, written, false)
    }

    /// Traps unless `start <= end`, reporting `start` against `written`, the
    /// end as the program wrote it.
    fn emit_bound_check_reporting(
        &mut self,
        span: Span,
        cause: TrapCause,
        start: IntValue<'ctx>,
        end: IntValue<'ctx>,
        written: IntValue<'ctx>,
    ) -> Result<(), Diagnostic> {
        let in_order = self
            .builder
            .build_int_compare(nia_llvm::IntPredicate::ULE, start, end, "slice.ordered")
            .map_err(|_| self.error(span, "failed to compare slice bounds"))?;
        let context = self.module.context;
        let fail = context.append_basic_block(self.llvm_function, "slice.unordered")?;
        let ok = context.append_basic_block(self.llvm_function, "slice.ordered")?;
        self.builder
            .build_conditional_branch(in_order, ok, fail)
            .map_err(|_| self.error(span, "failed to branch on slice bounds"))?;
        self.builder.position_at_end(fail);
        self.emit_trap(span, super::traps::TrapCheck::bound(cause, start, written))?;
        self.builder.position_at_end(ok);
        Ok(())
    }

    /// The exclusive end for the end `end` the range wrote. `below_len` is
    /// whether `end` was checked to be below the base's length, so that one
    /// past an inclusive end cannot wrap.
    fn emit_range_end_from(
        &mut self,
        range: &FunctionSliceRange,
        end: IntValue<'ctx>,
        below_len: bool,
    ) -> Result<IntValue<'ctx>, Diagnostic> {
        if !range.inclusive {
            return Ok(end);
        }
        let one = self
            .module
            .usize_llvm_type(Span::default())?
            .const_int(1, false)?;
        if below_len {
            self.builder.build_int_nuw_add(end, one, "sliceend")
        } else {
            self.builder.build_int_add(end, one, "sliceend")
        }
        .map_err(|_| self.error(Span::default(), "failed to compute inclusive slice end"))
    }

    fn emit_usize_value(&mut self, expr: &FunctionExpr) -> Result<IntValue<'ctx>, Diagnostic> {
        let value = self.emit_expr(expr)?.into_int_value()?;
        let target = self.module.usize_llvm_type(expr.span)?;
        let bits = value.get_type()?.bit_width();
        let target_bits = target.bit_width();
        if bits == target_bits {
            Ok(value)
        } else if bits > target_bits {
            self.builder
                .build_int_truncate(value, target, "usizecast")
                .map_err(|_| self.error(expr.span, "failed to truncate range bound"))
        } else {
            self.builder
                .build_int_z_extend(value, target, "usizecast")
                .map_err(|_| self.error(expr.span, "failed to extend range bound"))
        }
    }

    fn build_slice_value(
        &self,
        ptr: PointerValue<'ctx>,
        len: IntValue<'ctx>,
    ) -> Result<BasicValueEnum<'ctx>, Diagnostic> {
        let undef = self.module.slice_type(Span::default())?.get_undef()?;
        let value = self
            .builder
            .build_insert_value(undef, ptr, 0, "slice.ptr")
            .map_err(|_| self.error(Span::default(), "failed to insert slice pointer"))?
            .into_struct_value()
            .map_err(|_| self.error(Span::default(), "slice value is not a struct"))?;
        self.builder
            .build_insert_value(value, len, 1, "slice.len")
            .map_err(|_| self.error(Span::default(), "failed to insert slice length"))
    }

    pub(super) fn extract_slice_ptr(
        &self,
        span: Span,
        slice: StructValue<'ctx>,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let value = self
            .builder
            .build_extract_value(slice, 0, "slice.ptr")
            .map_err(|_| self.error(span, "failed to extract slice pointer"))?;
        Ok(value.into_pointer_value()?)
    }

    pub(super) fn extract_slice_len(
        &self,
        span: Span,
        slice: StructValue<'ctx>,
    ) -> Result<IntValue<'ctx>, Diagnostic> {
        let value = self
            .builder
            .build_extract_value(slice, 1, "slice.len")
            .map_err(|_| self.error(span, "failed to extract slice length"))?;
        Ok(value.into_int_value()?)
    }

    pub(super) fn emit_assign(
        &mut self,
        span: Span,
        place: &FunctionPlace,
        op: AssignOp,
        rhs_ty: InternedTyId,
        value: BasicValueEnum<'ctx>,
    ) -> Result<(), Diagnostic> {
        if matches!(place.base, FunctionPlaceBase::Error) {
            return Ok(());
        }
        let ptr = self.emit_typed_place_addr(place)?;
        let is_volatile = self.place_access_is_volatile(place);
        let stored = if op == AssignOp::Assign {
            value
        } else {
            let ty = self.module.llvm_basic_type(place.ty, place.span)?;
            let current = self
                .build_place_load(ty, ptr, "loadtmp", is_volatile)
                .map_err(|_| self.error(span, "failed to load assignment target"))?;
            self.emit_compound_assignment(span, place.ty, current, op, rhs_ty, value)?
        };
        self.build_place_store(ptr, stored, is_volatile)
            .map_err(|_| self.error(span, "failed to store assignment"))?;
        Ok(())
    }

    pub(super) fn emit_typed_place_addr(
        &mut self,
        place: &FunctionPlace,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let mut ptr = match &place.base {
            FunctionPlaceBase::Local(local_id) => self.local_addr(*local_id, place.span)?,
            FunctionPlaceBase::Global(def_id) => self
                .module
                .globals
                .get(def_id)
                .map(|global| global.as_pointer_value())
                .ok_or_else(|| self.error(place.span, "missing global value"))?,
            FunctionPlaceBase::GlobalInstance {
                def_id,
                arg_module_id,
                args,
                const_args,
            } => self
                .module
                .global_instances
                .get(&(*def_id, *arg_module_id, args.clone(), const_args.clone()))
                .map(|global| global.as_pointer_value())
                .ok_or_else(|| self.error(place.span, "missing global instance value"))?,
            FunctionPlaceBase::Deref(expr) => self.emit_expr(expr)?.into_pointer_value()?,
            FunctionPlaceBase::Error => return Err(self.error(place.span, "invalid place")),
        };
        let mut current_ty = self.place_base_ty(place);
        for elem in &place.elems {
            match elem {
                FunctionPlaceElem::Field(field) => {
                    if let Some(
                        TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. },
                    ) = self.module.ty_kind(current_ty)
                    {
                        let ptr_ty = self.module.llvm_basic_type(current_ty, place.span)?;
                        ptr = self
                            .builder
                            .build_load(ptr_ty, ptr, "autoderef")
                            .map_err(|_| {
                                self.error(place.span, "failed to load pointer for field access")
                            })?
                            .into_pointer_value()?;
                        current_ty = *elem;
                    }
                    let base_ty = self.module.llvm_basic_type(current_ty, place.span)?;
                    if !self.is_union_ty(current_ty) {
                        if self.is_zero_sized_field(current_ty, *field, place.span)? {
                            current_ty = self.field_ty(current_ty, *field, place.span)?;
                            continue;
                        }
                        let field_index = self.field_index(current_ty, *field, place.span)?;
                        ptr = unsafe {
                            self.builder
                                .build_struct_gep(base_ty, ptr, field_index, "fieldptr")
                        }
                        .map_err(|_| self.error(place.span, "failed to build field address"))?;
                    }
                    current_ty = self.field_ty(current_ty, *field, place.span)?;
                }
                FunctionPlaceElem::TupleField(index) => {
                    let Some(
                        TyKind::Tuple(elems)
                        | TyKind::ClosureState {
                            captures: elems, ..
                        },
                    ) = self.module.ty_kind(current_ty)
                    else {
                        return Err(
                            self.error(place.span, "tuple place projection target is not a tuple")
                        );
                    };
                    let elem_ty = elems.get(*index).copied().ok_or_else(|| {
                        self.error(place.span, "tuple place projection is out of bounds")
                    })?;
                    if !self.is_zero_sized(elem_ty) {
                        let base_ty = self.module.llvm_basic_type(current_ty, place.span)?;
                        let index = u32::try_from(*index).map_err(|_| {
                            self.error(place.span, "tuple field index is too large for LLVM")
                        })?;
                        ptr = unsafe {
                            self.builder.build_struct_gep(
                                base_ty,
                                ptr,
                                index,
                                "tuple.place.field.ptr",
                            )
                        }
                        .map_err(|_| {
                            self.error(place.span, "failed to build tuple field address")
                        })?;
                    }
                    current_ty = elem_ty;
                }
                FunctionPlaceElem::Index(index) => {
                    ptr = self.emit_index_addr(place.span, current_ty, ptr, index)?;
                    current_ty = self.array_elem_ty(current_ty, place.span)?;
                }
                FunctionPlaceElem::Error => return Err(self.error(place.span, "invalid place")),
            }
        }
        Ok(ptr)
    }

    fn is_zero_sized_field(
        &self,
        base_ty: InternedTyId,
        field: nia_ids::GlobalDefId,
        span: Span,
    ) -> Result<bool, Diagnostic> {
        let field_ty = self.field_ty(base_ty, field, span)?;
        Ok(self.is_zero_sized(field_ty))
    }

    fn emit_struct_base_addr(
        &mut self,
        expr: &FunctionExpr,
    ) -> Result<(BasicTypeEnum<'ctx>, PointerValue<'ctx>), Diagnostic> {
        match self.module.ty_kind(expr.ty) {
            Some(TyKind::Pointer { elem, .. }) => {
                let ptr = self.emit_expr(expr)?.into_pointer_value()?;
                let ty = self.module.llvm_basic_type(*elem, expr.span)?;
                Ok((ty, ptr))
            }
            _ => {
                let ptr = self.emit_memory_operand(expr)?;
                let ty = self.module.llvm_basic_type(expr.ty, expr.span)?;
                Ok((ty, ptr))
            }
        }
    }

    fn place_base_ty(&self, place: &FunctionPlace) -> InternedTyId {
        match &place.base {
            FunctionPlaceBase::Local(local_id) => {
                self.local_tys.get(local_id).copied().unwrap_or(place.ty)
            }
            FunctionPlaceBase::Global(def_id) => self
                .module
                .program
                .global(*def_id)
                .map(|global| global.ty)
                .unwrap_or(place.ty),
            FunctionPlaceBase::GlobalInstance {
                def_id,
                arg_module_id,
                args,
                const_args,
            } => self
                .module
                .program
                .global_instance(*def_id, *arg_module_id, args, const_args)
                .map(|global| global.ty)
                .unwrap_or(place.ty),
            FunctionPlaceBase::Deref(expr) => match self.module.ty_kind(expr.ty) {
                Some(TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. }) => *elem,
                _ => place.ty,
            },
            FunctionPlaceBase::Error => place.ty,
        }
    }

    pub(super) fn place_access_is_volatile(&self, place: &FunctionPlace) -> bool {
        match &place.base {
            FunctionPlaceBase::Deref(expr) => matches!(
                self.module.ty_kind(expr.ty),
                Some(TyKind::VolatilePointer { .. })
            ),
            FunctionPlaceBase::Local(_)
            | FunctionPlaceBase::Global(_)
            | FunctionPlaceBase::GlobalInstance { .. }
            | FunctionPlaceBase::Error => false,
        }
    }

    pub(super) fn build_place_load<T: nia_llvm::types::BasicType<'ctx>>(
        &self,
        ty: T,
        ptr: PointerValue<'ctx>,
        name: &str,
        is_volatile: bool,
    ) -> nia_llvm::LlvmResult<BasicValueEnum<'ctx>> {
        if is_volatile {
            self.builder.build_volatile_load(ty, ptr, name)
        } else {
            self.builder.build_load(ty, ptr, name)
        }
    }

    pub(super) fn build_place_store<V: nia_llvm::values::BasicValue<'ctx>>(
        &self,
        ptr: PointerValue<'ctx>,
        value: V,
        is_volatile: bool,
    ) -> nia_llvm::LlvmResult<nia_llvm::values::InstructionValue<'ctx>> {
        if is_volatile {
            self.builder.build_volatile_store(ptr, value)
        } else {
            self.builder.build_store(ptr, value)
        }
    }

    fn is_union_ty(&self, ty: InternedTyId) -> bool {
        self.module_field_base_type(ty)
            .is_some_and(|(def_id, _)| self.module.is_union_def(def_id))
    }

    fn emit_index_addr(
        &mut self,
        span: Span,
        base_ty: InternedTyId,
        base_ptr: PointerValue<'ctx>,
        index: &FunctionExpr,
    ) -> Result<PointerValue<'ctx>, Diagnostic> {
        let index_value = self.emit_usize_value(index)?;
        match self.module.ty_kind(base_ty) {
            Some(TyKind::Array { len, .. }) => {
                let len = self.module.array_len(len, span)?;
                self.emit_index_check(span, index_value, len)?;
                self.emit_array_elem_ptr(span, base_ty, base_ptr, index_value, "elemptr")
            }
            Some(TyKind::Pointer { elem, .. } | TyKind::VolatilePointer { elem, .. }) => {
                let ptr_ty = self.module.llvm_basic_type(base_ty, span)?;
                let ptr = self
                    .builder
                    .build_load(ptr_ty, base_ptr, "loadptr")
                    .map_err(|_| self.error(span, "failed to load pointer base"))?
                    .into_pointer_value()?;
                let elem_ty = self.module.llvm_basic_type(*elem, span)?;
                unsafe {
                    self.builder
                        .build_gep(elem_ty, ptr, &[index_value], "ptrelem")
                        .map_err(|_| self.error(span, "failed to build pointer element address"))
                }
            }
            Some(TyKind::Slice { elem, .. }) => {
                let slice_ty = self.module.llvm_basic_type(base_ty, span)?;
                let slice = self
                    .builder
                    .build_load(slice_ty, base_ptr, "loadslice")
                    .map_err(|_| self.error(span, "failed to load slice base"))?
                    .into_struct_value()
                    .map_err(|_| self.error(span, "loaded slice base is not a struct"))?;
                let ptr = self.extract_slice_ptr(span, slice)?;
                let len = self.extract_slice_len(span, slice)?;
                self.emit_bound_check(span, TrapCause::Index, index_value, len, false)?;
                let elem_ty = self.module.llvm_basic_type(*elem, span)?;
                unsafe {
                    self.builder
                        .build_gep(elem_ty, ptr, &[index_value], "sliceelem")
                        .map_err(|_| self.error(span, "failed to build slice element address"))
                }
            }
            _ => Err(self.error(span, "index base must be an array, pointer, or slice")),
        }
    }
}
