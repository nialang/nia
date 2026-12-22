// SPDX-License-Identifier: GPL-3.0-or-later
use nia_diagnostic::Diagnostic;
use nia_function_ir::{
    FunctionBinding, FunctionBlock, FunctionBlockId, FunctionBody, FunctionErrorUnionTag,
    FunctionExpr, FunctionExprKind, FunctionForHeader, FunctionIrError, FunctionOp,
    FunctionOptionalTag, FunctionTerminator, FunctionTryKind, validate_function_body,
};
use nia_llvm::{
    IntPredicate,
    basic_block::BasicBlock,
    values::{BasicValueEnum, IntValue, PointerValue},
};
use nia_span::Span;

use super::{
    FunctionCodegen,
    defer::{Cleanups, Pending},
};

struct TryTerminatorInput<'b> {
    deferred: bool,
    span: Span,
    value: &'b FunctionExpr,
    kind: FunctionTryKind,
    error_conversion: Option<&'b FunctionExpr>,
    success_local: nia_ids::LocalId,
    success_target: FunctionBlockId,
}

/// The failed operand of a `.?` propagation and how its failure is returned.
#[derive(Clone, Copy)]
struct TryFailure<'b, 'ctx> {
    span: Span,
    aggregate: PointerValue<'ctx>,
    aggregate_ty: nia_ids::InternedTyId,
    kind: FunctionTryKind,
    error_conversion: Option<&'b FunctionExpr>,
}

impl<'m, 'ctx, 'a> FunctionCodegen<'m, 'ctx, 'a> {
    pub(crate) fn emit_function_body(&mut self, body: &FunctionBody) -> Result<(), Diagnostic> {
        validate_function_body(body).map_err(function_ir_diagnostic)?;
        let physical_entry = self
            .module
            .context
            .append_basic_block(self.llvm_function, "entry")?;
        self.builder.position_at_end(physical_entry);
        self.out_ptr = self.function_out_ptr()?;
        self.caller_location = self.function_caller_location()?;
        self.alloc_function_return_storage(body)?;
        self.alloc_function_locals(body)?;
        self.store_params()?;

        let mut cleanups = Cleanups::default();
        self.emit_graph(&mut cleanups, body, None)?;
        // Entries are reserved while building suffixes. Lay out each body
        // next to its entry in execution order. Only scan newly added blocks.
        let mut last = physical_entry;
        let mut place_entry = |entry: BasicBlock<'ctx>| -> Result<(), Diagnostic> {
            while let Some(next) = last.get_next_basic_block() {
                last = next;
            }
            if entry != last {
                entry
                    .move_after(last)
                    .map_err(super::ModuleCodegen::diagnostic_from_llvm_error)?;
                last = entry;
            }
            Ok(())
        };
        while let Some(pending) = cleanups.pending.pop_front() {
            place_entry(pending.entry)?;
            self.emit_graph(&mut cleanups, body, Some(pending))?;
        }
        if let Some((entry, span)) = cleanups.return_block {
            place_entry(entry)?;
            self.builder.position_at_end(entry);
            self.emit_stored_function_return(span)?;
        }
        Ok(())
    }

    fn emit_graph<'ir>(
        &mut self,
        cleanups: &mut Cleanups<'ir, 'ctx>,
        body: &'ir FunctionBody,
        mut pending: Option<Pending<'ctx>>,
    ) -> Result<(), Diagnostic> {
        let (entry, scopes, blocks) = if let Some(step) = &pending {
            let deferred = cleanups.body(step.registration);
            (deferred.entry, &deferred.scopes, &deferred.blocks)
        } else {
            (body.entry, &body.scopes, &body.blocks)
        };
        let mut targets = std::collections::HashMap::new();
        for block in blocks {
            let target = match &pending {
                Some(step) if block.id == entry => step.entry,
                _ => {
                    let name = if pending.is_some() {
                        format!("defer.bb{}", block.id.0)
                    } else if block.id == entry {
                        "fir.entry".to_owned()
                    } else {
                        format!("fir.bb{}", block.id.0)
                    };
                    self.module
                        .context
                        .append_basic_block(self.llvm_function, &name)?
                }
            };
            targets.insert(block.id, (block.scope, target));
        }
        if let Some(step) = &mut pending {
            if step.on_return
                && blocks
                    .iter()
                    .flat_map(FunctionBlock::deferred_targets)
                    .any(|id| targets.contains_key(&id))
            {
                self.preserve_pending_result(step, body.span)?;
            }
        } else {
            self.builder
                .build_unconditional_branch(targets[&entry].1)
                .map_err(|_| self.error(body.span, "failed to branch to function entry"))?;
        }
        cleanups.enter_graph(
            pending.as_ref().map(|step| step.registration),
            scopes,
            targets,
        );
        for block in blocks {
            self.builder
                .position_at_end(cleanups.enter_block(block.id, block.scope));
            for op in &block.ops {
                self.emit_function_op(block, op, cleanups)?;
                if self.current_block_has_terminator() {
                    break;
                }
            }
            if !self.current_block_has_terminator() {
                self.emit_function_terminator(&block.terminator, cleanups, pending.as_ref())?;
            }
        }
        Ok(())
    }

    // A nested cleanup can cancel a replacement return by jumping back
    // into this graph. Only its normal continuation restores the original
    // result. Transfers leaving this graph bypass the restore block.
    fn preserve_pending_result(
        &mut self,
        step: &mut Pending<'ctx>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let ty = self.function.return_type;
        let slot = if self.is_memory_value(ty) {
            self.return_slot(span)?
        } else if let Some(slot) = self.function_return_storage {
            slot
        } else {
            return Ok(());
        };
        let saved = self.temporary(ty, "defer.saved", span)?;
        self.builder.position_at_end(step.entry);
        self.transfer_value(saved, slot, ty, span)?;
        let restore = self
            .module
            .context
            .append_basic_block(self.llvm_function, "defer.restore")?;
        self.builder.position_at_end(restore);
        self.transfer_value(slot, saved, ty, span)?;
        self.builder
            .build_unconditional_branch(step.next)
            .map_err(|_| self.error(span, "failed to resume deferred return"))?;
        step.next = restore;
        Ok(())
    }

    /// Storage that keeps an immediate result while deferred code runs. A
    /// memory result is already in the result slot.
    fn alloc_function_return_storage(&mut self, body: &FunctionBody) -> Result<(), Diagnostic> {
        let has_defer = body
            .blocks
            .iter()
            .flat_map(|block| &block.ops)
            .any(|op| matches!(op, FunctionOp::Defer(_)));
        if !has_defer
            || !matches!(
                self.module
                    .classify_function_return(self.function.return_type),
                crate::module_codegen::AbiReturn::Direct(_)
                    | crate::module_codegen::AbiReturn::IndirectOut(_)
            )
            || self.is_memory_value(self.function.return_type)
        {
            return Ok(());
        }
        self.function_return_storage =
            Some(self.temporary(self.function.return_type, "return.cleanup", body.span)?);
        Ok(())
    }

    fn emit_function_op<'ir>(
        &mut self,
        block: &FunctionBlock,
        op: &'ir FunctionOp,
        cleanups: &mut Cleanups<'ir, 'ctx>,
    ) -> Result<(), Diagnostic> {
        let span = block.span;
        match op {
            FunctionOp::Binding(binding) => self.emit_binding(span, binding),
            FunctionOp::StoreLocal {
                local_id,
                value,
                span,
            } => self.emit_store_local(*span, *local_id, value),
            FunctionOp::MemoryIntrinsic(memory) => self.emit_memory_intrinsic(memory),
            FunctionOp::Expr(expr) => self.emit_effect_expr(expr),
            FunctionOp::Defer(expr) => {
                cleanups.register(block.scope, expr);
                Ok(())
            }
        }
    }

    fn emit_function_terminator(
        &mut self,
        terminator: &FunctionTerminator,
        cleanups: &mut Cleanups<'_, 'ctx>,
        pending: Option<&Pending<'ctx>>,
    ) -> Result<(), Diagnostic> {
        match terminator {
            FunctionTerminator::Error { span } => {
                self.builder
                    .build_unreachable()
                    .map_err(|_| self.error(*span, "failed to build unreachable"))?;
            }
            FunctionTerminator::Next { target, span }
            | FunctionTerminator::Branch { target, span } => {
                let target = cleanups.edge(self, *span, *target)?;
                self.builder
                    .build_unconditional_branch(target)
                    .map_err(|_| self.error(*span, "failed to build function branch"))?;
            }
            FunctionTerminator::Tail { value, span } => {
                if let Some(step) = pending {
                    let next = cleanups.resume(self, step.registration, step.next)?;
                    self.builder
                        .build_unconditional_branch(next)
                        .map_err(|_| self.error(*span, "failed to leave deferred body"))?;
                } else {
                    self.emit_function_return(cleanups, *span, value.as_ref())?;
                }
            }
            FunctionTerminator::Return { value, span } => {
                self.emit_function_return(cleanups, *span, value.as_ref())?;
            }
            FunctionTerminator::If {
                cond,
                then_target,
                else_target,
                span,
            } => {
                let cond = self.emit_expr(cond)?.into_int_value()?;
                let then_block = cleanups.edge(self, *span, *then_target)?;
                let else_block = cleanups.edge(self, *span, *else_target)?;
                self.builder
                    .build_conditional_branch(cond, then_block, else_block)
                    .map_err(|_| self.error(*span, "failed to build function if branch"))?;
            }
            FunctionTerminator::Switch {
                target,
                arms,
                default,
                fallback,
                span,
            } => {
                let target = self.emit_expr(target)?.into_int_value()?;
                let default = default.unwrap_or(*fallback);
                let default_block = cleanups.edge(self, *span, default)?;
                let mut cases = Vec::new();
                for arm in arms {
                    let value = self.emit_switch_pattern_value(&arm.pattern)?;
                    let block = cleanups.edge(self, *span, arm.target)?;
                    cases.push((value, block));
                }
                self.builder
                    .build_switch(target, default_block, &cases)
                    .map_err(|_| self.error(*span, "failed to build function switch"))?;
            }
            FunctionTerminator::Try {
                value,
                kind,
                error_conversion,
                success_local,
                success_target,
                span,
            } => self.emit_try_terminator(
                cleanups,
                TryTerminatorInput {
                    deferred: pending.is_some(),
                    span: *span,
                    value,
                    kind: *kind,
                    error_conversion: error_conversion.as_deref(),
                    success_local: *success_local,
                    success_target: *success_target,
                },
            )?,
            FunctionTerminator::Loop {
                header,
                body: loop_body,
                break_target,
                span,
                ..
            } => {
                let body_block = cleanups.edge(self, *span, *loop_body)?;
                let break_block = cleanups.edge(self, *span, *break_target)?;
                self.emit_function_loop_header(*span, header, body_block, break_block)?;
            }
        }
        Ok(())
    }

    fn emit_try_terminator(
        &mut self,
        cleanups: &mut Cleanups<'_, 'ctx>,
        input: TryTerminatorInput<'_>,
    ) -> Result<(), Diagnostic> {
        let TryTerminatorInput {
            deferred,
            span,
            value,
            kind,
            error_conversion,
            success_local,
            success_target,
        } = input;
        let aggregate = self.emit_memory_operand(value)?;
        let tag = self.load_tagged_union_tag(
            span,
            value.ty,
            aggregate,
            if deferred { "defer.try.tag" } else { "try.tag" },
        )?;
        let failure_tag = match kind {
            FunctionTryKind::Optional => FunctionOptionalTag::Null.discriminant(),
            FunctionTryKind::ErrorUnion => FunctionErrorUnionTag::Err.discriminant(),
        };
        let failure_tag = self
            .module
            .context
            .i8_type()
            .const_int(failure_tag.into(), false)?;
        let is_failure = self
            .builder
            .build_int_compare(
                IntPredicate::EQ,
                tag,
                failure_tag,
                if deferred {
                    "defer.try.failed"
                } else {
                    "try.failed"
                },
            )
            .map_err(|_| self.error(span, "failed to compare propagation tag"))?;
        let failure_block = self
            .module
            .context
            .append_basic_block(
                self.llvm_function,
                if deferred {
                    "defer.try.failure"
                } else {
                    "try.failure"
                },
            )
            .map_err(|_| self.error(span, "failed to create propagation failure block"))?;
        let success_block = cleanups.edge(self, span, success_target)?;
        self.builder
            .build_conditional_branch(is_failure, failure_block, success_block)
            .map_err(|_| self.error(span, "failed to build propagation branch"))?;

        self.builder.position_at_end(failure_block);
        let slot = self.return_slot(span)?;
        self.emit_try_failure_into(
            TryFailure {
                span,
                aggregate,
                aggregate_ty: value.ty,
                kind,
                error_conversion,
            },
            slot,
        )?;
        if !self.queue_return(cleanups, span, None)? {
            self.emit_memory_return(span)?;
        }

        self.builder.position_at_end(success_block);
        self.store_try_success(span, aggregate, value.ty, success_local)
    }

    /// Copies the payload of a successful propagation into its local.
    fn store_try_success(
        &mut self,
        span: Span,
        aggregate: PointerValue<'ctx>,
        aggregate_ty: nia_ids::InternedTyId,
        success_local: nia_ids::LocalId,
    ) -> Result<(), Diagnostic> {
        if self.is_zero_sized_local(success_local) {
            return Ok(());
        }
        let Some(ptr) = self.locals.get(&success_local).copied() else {
            return Err(self.error(span, "missing propagation success local"));
        };
        let Some(payload_ty) = self.local_tys.get(&success_local).copied() else {
            return Err(self.error(span, "missing propagation success local type"));
        };
        let payload = self.tagged_union_payload_addr(span, aggregate_ty, aggregate)?;
        self.transfer_value(ptr, payload, payload_ty, span)
    }

    /// Writes the failure that a `.?` propagates into the result slot.
    fn emit_try_failure_into(
        &mut self,
        failure: TryFailure<'_, 'ctx>,
        return_ptr: PointerValue<'ctx>,
    ) -> Result<(), Diagnostic> {
        let TryFailure {
            span,
            aggregate,
            aggregate_ty,
            kind,
            error_conversion,
        } = failure;
        let return_ty = self.function.return_type;
        let return_llvm_ty = self.module.llvm_basic_type(return_ty, span)?;
        let tag = match kind {
            FunctionTryKind::Optional => FunctionOptionalTag::Null.discriminant(),
            FunctionTryKind::ErrorUnion => FunctionErrorUnionTag::Err.discriminant(),
        };
        if kind == FunctionTryKind::ErrorUnion
            && let Some(payload_ty) = self.error_union_error_ty(return_ty)
        {
            let payload_ptr = self.tagged_union_payload_addr(span, return_ty, return_ptr)?;
            match error_conversion {
                Some(conversion) => self.emit_into(conversion, payload_ptr)?,
                None => {
                    let payload = self.tagged_union_payload_addr(span, aggregate_ty, aggregate)?;
                    self.transfer_value(payload_ptr, payload, payload_ty, span)?;
                }
            }
        } else if let Some(conversion) = error_conversion {
            self.emit_effect_expr(conversion)?;
        }
        let tag_ptr = unsafe {
            self.builder
                .build_struct_gep(return_llvm_ty, return_ptr, 0, "try.failure.tag")
        }
        .map_err(|_| self.error(span, "failed to build propagation return tag"))?;
        let tag = self.module.context.i8_type().const_int(tag.into(), false)?;
        self.builder
            .build_store(tag_ptr, tag)
            .map_err(|_| self.error(span, "failed to store propagation return tag"))?;
        Ok(())
    }

    fn emit_function_loop_header(
        &mut self,
        span: Span,
        header: &FunctionForHeader,
        body_block: BasicBlock<'ctx>,
        break_block: BasicBlock<'ctx>,
    ) -> Result<(), Diagnostic> {
        match header {
            FunctionForHeader::Infinite => {
                self.builder
                    .build_unconditional_branch(body_block)
                    .map_err(|_| self.error(span, "failed to build function loop branch"))?;
            }
            FunctionForHeader::Condition(cond) => {
                let cond = self.emit_expr(cond)?.into_int_value()?;
                self.builder
                    .build_conditional_branch(cond, body_block, break_block)
                    .map_err(|_| self.error(span, "failed to build function loop branch"))?;
            }
        }
        Ok(())
    }

    fn emit_function_return(
        &mut self,
        cleanups: &mut Cleanups<'_, 'ctx>,
        span: Span,
        value: Option<&FunctionExpr>,
    ) -> Result<(), Diagnostic> {
        let immediate = match value {
            Some(expr) if self.is_zero_sized(expr.ty) => {
                self.emit_effect_expr(expr)?;
                None
            }
            Some(expr) => self.emit_returned_value(span, expr)?,
            None => None,
        };
        if self.current_block_has_terminator() {
            return Ok(());
        }
        if value.is_none() && !self.is_unit(self.function.return_type) {
            // A tail with no value in a non-unit function can only be
            // reached if a pending cleanup takes over the exit.
            let unreachable = self
                .module
                .context
                .append_basic_block(self.llvm_function, "tail.unreachable")?;
            let next = cleanups.diverging(self, unreachable)?;
            self.builder
                .build_unconditional_branch(next)
                .map_err(|_| self.error(span, "failed to branch to diverging tail"))?;
            self.builder.position_at_end(unreachable);
            self.builder
                .build_unreachable()
                .map_err(|_| self.error(span, "failed to build diverging tail"))?;
            return Ok(());
        }
        if self.queue_return(cleanups, span, immediate)? {
            return Ok(());
        }
        if self.is_never(self.function.return_type) {
            self.builder
                .build_unreachable()
                .map_err(|_| self.error(span, "failed to build never return"))?;
        } else if self.is_zero_sized(self.function.return_type) {
            self.builder
                .build_return(None)
                .map_err(|_| self.error(span, "failed to build void return"))?;
        } else {
            self.emit_returned(span, immediate)?;
        }
        Ok(())
    }

    /// Evaluates a returned value: a memory value goes straight into the
    /// result slot, and an immediate one becomes an SSA value.
    fn emit_returned_value(
        &mut self,
        span: Span,
        value: &FunctionExpr,
    ) -> Result<Option<BasicValueEnum<'ctx>>, Diagnostic> {
        if !self.is_memory_value(value.ty) {
            return self.emit_expr(value).map(Some);
        }
        let slot = self.return_slot(span)?;
        self.emit_into(value, slot)?;
        Ok(None)
    }

    /// Returns what [`Self::emit_returned_value`] produced.
    fn emit_returned(
        &mut self,
        span: Span,
        value: Option<BasicValueEnum<'ctx>>,
    ) -> Result<(), Diagnostic> {
        match value {
            Some(value) => self.emit_return_value(span, value),
            None => self.emit_memory_return(span),
        }
    }

    fn queue_return(
        &mut self,
        cleanups: &mut Cleanups<'_, 'ctx>,
        span: Span,
        value: Option<BasicValueEnum<'ctx>>,
    ) -> Result<bool, Diagnostic> {
        if !cleanups.active() {
            return Ok(false);
        }
        if let Some(value) = value {
            let Some(storage) = self.function_return_storage else {
                return Err(self.error(span, "missing cleanup return storage"));
            };
            self.builder
                .build_store(storage, value)
                .map_err(|_| self.error(span, "failed to store cleanup return value"))?;
        }

        let next = cleanups.returning(self, span)?;
        self.builder
            .build_unconditional_branch(next)
            .map_err(|_| self.error(span, "failed to branch to return cleanup"))?;
        Ok(true)
    }

    fn emit_stored_function_return(&mut self, span: Span) -> Result<(), Diagnostic> {
        match self
            .module
            .classify_function_return(self.function.return_type)
        {
            crate::module_codegen::AbiReturn::IndirectOut(_)
                if self.is_memory_value(self.function.return_type) =>
            {
                self.emit_memory_return(span)?
            }
            crate::module_codegen::AbiReturn::Direct(_)
            | crate::module_codegen::AbiReturn::IndirectOut(_) => {
                let Some(storage) = self.function_return_storage else {
                    return Err(self.error(span, "missing cleanup return storage"));
                };
                let ty = self
                    .module
                    .llvm_basic_type(self.function.return_type, span)?;
                let value = self
                    .builder
                    .build_load(ty, storage, "return.cleanup.value")
                    .map_err(|_| self.error(span, "failed to load cleanup return value"))?;
                self.emit_return_value(span, value)?;
            }
            crate::module_codegen::AbiReturn::Void => {
                self.builder
                    .build_return(None)
                    .map_err(|_| self.error(span, "failed to build cleanup return"))?;
            }
            crate::module_codegen::AbiReturn::Never => {
                self.builder
                    .build_unreachable()
                    .map_err(|_| self.error(span, "failed to build cleanup never return"))?;
            }
        }
        Ok(())
    }

    pub(super) fn emit_switch_pattern_value(
        &mut self,
        pattern: &FunctionExpr,
    ) -> Result<IntValue<'ctx>, Diagnostic> {
        match &pattern.kind {
            FunctionExprKind::Null => {
                return Ok(self
                    .module
                    .context
                    .i8_type()
                    .const_int(FunctionOptionalTag::Null.discriminant().into(), false)?);
            }
            FunctionExprKind::OptionalSome { .. } => {
                return Ok(self
                    .module
                    .context
                    .i8_type()
                    .const_int(FunctionOptionalTag::Some.discriminant().into(), false)?);
            }
            FunctionExprKind::ErrorOk { .. } => {
                return Ok(self
                    .module
                    .context
                    .i8_type()
                    .const_int(FunctionErrorUnionTag::Ok.discriminant().into(), false)?);
            }
            FunctionExprKind::ErrorErr { .. } => {
                return Ok(self
                    .module
                    .context
                    .i8_type()
                    .const_int(FunctionErrorUnionTag::Err.discriminant().into(), false)?);
            }
            _ => {}
        }
        Ok(self.emit_expr(pattern)?.into_int_value()?)
    }

    pub(super) fn emit_binding(
        &mut self,
        span: Span,
        binding: &FunctionBinding,
    ) -> Result<(), Diagnostic> {
        if let Some(value) = &binding.value {
            if self.is_zero_sized(binding.ty) {
                return self.emit_effect_expr(value);
            }
            let Some(ptr) = self.locals.get(&binding.local_id).copied() else {
                return Err(self.error(span, "missing local binding storage"));
            };
            self.emit_into(value, ptr)?;
        }
        Ok(())
    }

    fn emit_store_local(
        &mut self,
        span: Span,
        local_id: nia_ids::LocalId,
        value: &FunctionExpr,
    ) -> Result<(), Diagnostic> {
        if self.is_zero_sized(value.ty) {
            return self.emit_effect_expr(value);
        }
        let Some(ptr) = self.locals.get(&local_id).copied() else {
            return Err(self.error(span, "missing local binding storage"));
        };
        self.emit_into(value, ptr)
    }

    pub(super) fn emit_effect_expr(&mut self, expr: &FunctionExpr) -> Result<(), Diagnostic> {
        match &expr.kind {
            FunctionExprKind::Assign { place, op, rhs } => {
                if self.is_memory_value(rhs.ty)
                    && !matches!(place.base, nia_function_ir::FunctionPlaceBase::Error)
                {
                    return self.emit_memory_assign(expr.span, place, rhs);
                }
                if self.is_zero_sized(rhs.ty) {
                    self.emit_effect_expr(rhs)?;
                    if self.current_block_has_terminator() {
                        return Ok(());
                    }
                    return Ok(());
                }
                let rhs_ty = rhs.ty;
                let value = self.emit_expr(rhs)?;
                self.emit_assign(expr.span, place, *op, rhs_ty, value)
            }
            FunctionExprKind::Discard(inner) => self.emit_effect_expr(inner),
            FunctionExprKind::Call { callee, args } => {
                if self.is_memory_value(expr.ty) {
                    let result = self.temporary(expr.ty, "discard.call.out", expr.span)?;
                    self.emit_call_into(expr, callee, args, result)
                } else {
                    self.emit_call_effect(expr, callee, args)
                }
            }
            FunctionExprKind::Trap => {
                self.emit_trap(expr.span, super::traps::TrapCheck::explicit())
            }
            FunctionExprKind::InlineAsm(asm) => self.emit_inline_asm(asm),
            FunctionExprKind::Atomic(atomic) => self.emit_atomic_effect(expr, atomic),
            FunctionExprKind::ArrayLiteral { elems } => self.emit_array_literal_effects(elems),
            FunctionExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.emit_effect_expr(&field.value)?;
                }
                Ok(())
            }
            FunctionExprKind::Tuple(elems)
            | FunctionExprKind::EnumVariant { fields: elems, .. } => {
                for elem in elems {
                    self.emit_effect_expr(elem)?;
                }
                Ok(())
            }
            FunctionExprKind::UnionLiteral { field, .. } => self.emit_effect_expr(&field.value),
            FunctionExprKind::UnionStorageLiteral { .. } => Ok(()),
            FunctionExprKind::OptionalSome { expr }
            | FunctionExprKind::ErrorOk { expr }
            | FunctionExprKind::ErrorErr { expr }
            | FunctionExprKind::TaggedUnionTag { expr }
            | FunctionExprKind::TaggedUnionPayload { expr }
            | FunctionExprKind::Try { expr } => self.emit_effect_expr(expr),
            FunctionExprKind::Local(_)
            | FunctionExprKind::Global(_)
            | FunctionExprKind::Function(_)
            | FunctionExprKind::FunctionInstance { .. }
            | FunctionExprKind::Null
            | FunctionExprKind::StaticArrayPointer { .. } => Ok(()),
            _ if self.is_memory_value(expr.ty) => self.emit_memory_operand(expr).map(|_| ()),
            _ => {
                let _ = self.emit_expr(expr)?;
                Ok(())
            }
        }
    }

    fn emit_array_literal_effects(
        &mut self,
        elems: &nia_function_ir::FunctionArrayElements,
    ) -> Result<(), Diagnostic> {
        match elems {
            nia_function_ir::FunctionArrayElements::List(values) => {
                for value in values {
                    self.emit_effect_expr(value)?;
                }
            }
            nia_function_ir::FunctionArrayElements::Repeat { value, count } => {
                let count = self.module.array_len(count, value.span)?;
                self.emit_const_count_loop(value.span, count, "array.repeat.effect", |this, _| {
                    this.emit_effect_expr(value)
                })?;
            }
        }
        Ok(())
    }
}

fn function_ir_diagnostic(error: FunctionIrError) -> Diagnostic {
    Diagnostic::internal_error(
        nia_diagnostic::codes::INVALID_FUNCTION_IR,
        "invalid function IR before LLVM codegen",
    )
    .primary(error.span, "function IR validation failed here")
    .debug("function_ir_error", error.message)
    .finish()
}
