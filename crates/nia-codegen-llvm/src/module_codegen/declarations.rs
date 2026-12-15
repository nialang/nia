// SPDX-License-Identifier: GPL-3.0-or-later
use super::{AbiParam, AbiReturn, FunctionSignature, ModuleCodegen, checked_vtable_array_len};
use nia_backend_ir::{
    BackendClosureEntryKey, BackendFunction, BackendFunctionInstance, BackendParam,
    BackendTraitObjectVtableEntry, BackendTraitObjectVtableFunction,
};
use nia_diagnostic::Diagnostic;
use nia_ids::{GlobalDefId, InternedTyId, ModuleId};
use nia_llvm::{
    Attribute, AttributeLoc,
    module::{Linkage, Visibility},
    types::{BasicTypeEnum, FunctionType, StructType},
    values::{FunctionValue, GlobalValue},
};
use nia_span::Span;
use nia_ty::{ConstGenericArg, FunctionPointerAbi, TyKind};
use std::collections::HashSet;

enum AdapterFunction<'a> {
    Function(&'a BackendFunction),
    Instance(&'a BackendFunctionInstance),
}

struct TraitObjectAdapterTarget<'ctx, 'a> {
    def_id: GlobalDefId,
    arg_module_id: ModuleId,
    self_arg: Option<InternedTyId>,
    args: &'a [InternedTyId],
    const_args: &'a [ConstGenericArg],
    function: FunctionValue<'ctx>,
}

impl<'a> AdapterFunction<'a> {
    fn params(&self) -> &'a [BackendParam] {
        match self {
            AdapterFunction::Function(function) => &function.params,
            AdapterFunction::Instance(instance) => &instance.params,
        }
    }

    fn return_type(&self) -> InternedTyId {
        match self {
            AdapterFunction::Function(function) => function.return_type,
            AdapterFunction::Instance(instance) => instance.return_type,
        }
    }

    fn tracks_caller(&self) -> bool {
        let attributes = match self {
            AdapterFunction::Function(function) => &function.attributes,
            AdapterFunction::Instance(instance) => &instance.attributes,
        };
        attributes.contains(&nia_backend_ir::BackendFunctionAttribute::TrackCaller)
    }
}

impl<'ctx, 'a> ModuleCodegen<'ctx, 'a> {
    pub(crate) fn enum_constructor_function(
        &self,
        variant_id: GlobalDefId,
        function_pointer_ty: InternedTyId,
        span: Span,
    ) -> Result<FunctionValue<'ctx>, Diagnostic> {
        let Some(info) = self.program.enum_variant_info(variant_id) else {
            return Err(self.error(span, "missing enum constructor variant"));
        };
        let payload_types_template = match &info.variant.payload {
            nia_backend_ir::BackendEnumVariantPayload::Unit => {
                return Err(self.error(span, "unit enum variant has no constructor function"));
            }
            nia_backend_ir::BackendEnumVariantPayload::Tuple(fields) => fields.clone(),
            nia_backend_ir::BackendEnumVariantPayload::Named(fields) => {
                fields.iter().map(|field| field.ty).collect()
            }
        };
        let owner_id = info.owner.def_id;
        let backing_type = info.owner.backing_type;
        let tag_value = info.variant.value.unwrap_or(info.index as i128);
        let Some(TyKind::FunctionPointer {
            params,
            return_type,
            is_variadic: false,
            ..
        }) = self.ty_kind(function_pointer_ty)
        else {
            return Err(self.error(span, "enum constructor is not a function pointer"));
        };
        let instance_key = (variant_id, *return_type);
        if let Some(function) = self
            .enum_constructor_functions
            .borrow()
            .get(&instance_key)
            .copied()
        {
            return Ok(function);
        }
        let payload_types = self.instantiate_enum_payload_types(
            &info.owner.generics,
            &info.owner.const_generics,
            &payload_types_template,
            *return_type,
            span,
        )?;
        if params.len() != payload_types.len()
            || !params
                .iter()
                .zip(&payload_types)
                .all(|(param, field)| self.same_type(*param, *field))
            || !matches!(
                self.ty_kind(*return_type),
                Some(TyKind::Nominal { def_id, .. }) if *def_id == owner_id
            )
        {
            return Err(self.error(
                span,
                "enum constructor function pointer has the wrong signature",
            ));
        }
        let layout = self
            .program
            .enum_layout_for_type(owner_id, *return_type)
            .cloned()
            .ok_or_else(|| self.error(span, "missing enum constructor layout"))?;
        let variant_layout = layout
            .variants
            .iter()
            .find(|variant| variant.def_id == variant_id.def_id)
            .cloned()
            .ok_or_else(|| self.error(span, "missing enum constructor variant layout"))?;

        let function_ty = self.function_pointer_type_in(
            params,
            *return_type,
            false,
            FunctionPointerAbi::Nia,
            span,
        )?;
        let name = nia_mangle::mangle_derived_symbol_canonical(
            self.symbol_package_identity(variant_id.module_id, span)?,
            self.mangle_module_id(variant_id.module_id),
            nia_mangle::stable_definition_key(variant_id),
            "enum_ctor",
            nia_mangle::MangleSymbolKind::Function,
            [
                format!("owner:{}", nia_mangle::stable_definition_key(owner_id)),
                format!("result:{}", self.mangle_ty(*return_type)),
            ],
        )
        .map_err(Diagnostic::from)?;
        let function = self.add_internal_helper_function(&name, function_ty)?;
        let builder = self
            .context
            .create_builder()
            .map_err(Self::diagnostic_from_llvm_error)?;
        let entry = self.context.append_basic_block(function, "entry")?;
        builder.position_at_end(entry);

        let return_class = self.classify_function_return(*return_type);
        let mut llvm_param_index = 0;
        let out_ptr = if matches!(return_class, AbiReturn::IndirectOut(_)) {
            let ptr = function
                .get_nth_param(llvm_param_index)
                .ok_or_else(|| self.error(span, "missing enum constructor out pointer"))?
                .map_err(Self::diagnostic_from_llvm_error)?
                .into_pointer_value()?;
            llvm_param_index += 1;
            Some(ptr)
        } else {
            None
        };

        let Some(TyKind::Primitive(primitive)) = self.ty_kind(backing_type) else {
            return Err(self.error(span, "enum constructor backing type is not primitive"));
        };
        let tag = self
            .integer_llvm_type(*primitive, span)?
            .const_u128(tag_value as u128)?;
        let Some(payload_offset) = layout.payload_offset else {
            if !matches!(return_class, AbiReturn::Direct(_)) {
                return Err(self.error(span, "payloadless enum constructor must return directly"));
            }
            builder
                .build_return(Some(&tag))
                .map_err(|_| self.error(span, "failed to return enum constructor result"))?;
            self.enum_constructor_functions
                .borrow_mut()
                .insert(instance_key, function);
            return Ok(function);
        };
        // An enum with payloads lives in memory: build it in the caller's
        // result slot.
        let Some(enum_ptr) = out_ptr else {
            return Err(self.error(span, "enum constructor with payloads lacks an out pointer"));
        };
        let enum_ty = self.llvm_basic_type(*return_type, span)?;
        let tag_ptr =
            unsafe { builder.build_struct_gep(enum_ty, enum_ptr, 0, "enum.ctor.tag.ptr") }
                .map_err(|_| self.error(span, "failed to address enum constructor tag"))?;
        builder
            .build_store(tag_ptr, tag)
            .map_err(|_| self.error(span, "failed to store enum constructor tag"))?;
        for ((field_ty, field_layout), classification) in payload_types
            .iter()
            .zip(&variant_layout.fields)
            .zip(self.classify_function_params(payload_types.iter().copied()))
        {
            if classification == AbiParam::Omit {
                continue;
            }
            let arg = function
                .get_nth_param(llvm_param_index)
                .ok_or_else(|| self.error(span, "missing enum constructor argument"))?
                .map_err(Self::diagnostic_from_llvm_error)?;
            llvm_param_index += 1;
            let field_offset = payload_offset
                .checked_add(field_layout.offset)
                .ok_or_else(|| self.error(span, "enum constructor field offset overflowed"))?;
            let offset = self.context.i64_type().const_int(field_offset, false)?;
            let field_ptr = unsafe {
                builder.build_gep(
                    self.context.i8_type(),
                    enum_ptr,
                    &[offset],
                    "enum.ctor.field.ptr",
                )
            }
            .map_err(|_| self.error(span, "failed to address enum constructor field"))?;
            match classification {
                AbiParam::Direct(_) => {
                    builder
                        .build_store(field_ptr, arg)
                        .map_err(|_| self.error(span, "failed to store enum constructor field"))?;
                }
                AbiParam::Indirect(_) => {
                    let field = self
                        .layout_of(*field_ty)
                        .ok_or_else(|| self.error(span, "enum constructor field has no layout"))?;
                    let align = u32::try_from(field.align)
                        .map_err(|_| self.error(span, "enum field alignment is too large"))?;
                    let size = self.usize_llvm_type(span)?.const_int(field.size, false)?;
                    builder
                        .build_memcpy(field_ptr, align, arg.into_pointer_value()?, align, size)
                        .map_err(|_| self.error(span, "failed to copy enum constructor field"))?;
                }
                AbiParam::Omit => {}
            }
        }
        builder
            .build_return(None)
            .map_err(|_| self.error(span, "failed to return from enum constructor"))?;
        self.enum_constructor_functions
            .borrow_mut()
            .insert(instance_key, function);
        Ok(function)
    }

    fn instantiate_enum_payload_types(
        &self,
        generics: &[nia_symbol::SymbolId],
        const_generics: &[nia_symbol::SymbolId],
        fields: &[InternedTyId],
        result_ty: InternedTyId,
        span: Span,
    ) -> Result<Vec<InternedTyId>, Diagnostic> {
        let Some(TyKind::Nominal {
            args, const_args, ..
        }) = self.ty_kind(result_ty)
        else {
            return Ok(fields.to_vec());
        };
        let store = self.program.type_store();
        let append = store.append_for_module(self.source.id);
        fields
            .iter()
            .map(|field| {
                nia_ty::substitute_ty(
                    store,
                    &append,
                    *field,
                    &|name| {
                        generics
                            .iter()
                            .position(|generic| generic == name)
                            .and_then(|i| args.get(i).copied())
                    },
                    &|name| {
                        const_generics
                            .iter()
                            .position(|generic| generic == name)
                            .and_then(|index| const_args.get(index).cloned())
                    },
                    None,
                )
                .map_err(|error| {
                    self.error(
                        span,
                        format!("failed to instantiate enum payload type: {error}"),
                    )
                })
            })
            .collect()
    }

    pub(crate) fn closure_function_pointer_adapter(
        &self,
        key: &BackendClosureEntryKey,
        function_pointer_ty: InternedTyId,
        span: Span,
    ) -> Result<FunctionValue<'ctx>, Diagnostic> {
        if let Some(adapter) = self
            .closure_function_pointer_adapters
            .borrow()
            .get(key)
            .copied()
        {
            return Ok(adapter);
        }
        let Some(entry) = self.closure_entry_item(key) else {
            return Err(self.error(span, "missing generated closure entry ABI"));
        };
        let Some(target) = self.closure_entry_value(key) else {
            return Err(self.error(span, "missing generated closure entry function"));
        };
        if !matches!(
            self.ty_kind(entry.abi.state_type),
            Some(TyKind::ClosureState { captures, .. }) if captures.is_empty()
        ) {
            return Err(self.error(
                span,
                "capturing closure reached thin function pointer materialization",
            ));
        }
        let Some(TyKind::FunctionPointer {
            params,
            return_type,
            is_variadic: false,
            ..
        }) = self.ty_kind(function_pointer_ty)
        else {
            return Err(self.error(span, "closure adapter target is not a function pointer"));
        };
        if *params != entry.abi.params || *return_type != entry.abi.return_type {
            return Err(self.error(
                span,
                "closure adapter signature does not match its generated entry",
            ));
        }

        let function_ty = self.function_pointer_type_in(
            params,
            *return_type,
            false,
            FunctionPointerAbi::Nia,
            span,
        )?;
        let name = format!("{}__fn_adapter", entry.symbol);
        let adapter = self.add_internal_helper_function(&name, function_ty)?;
        let builder = self
            .context
            .create_builder()
            .map_err(Self::diagnostic_from_llvm_error)?;
        let block = self.context.append_basic_block(adapter, "entry")?;
        builder.position_at_end(block);

        let mut param_index = 0;
        let mut call_args = Vec::new();
        if let AbiReturn::IndirectOut(_) = self.classify_function_return(*return_type) {
            let out_ptr = adapter
                .get_nth_param(param_index)
                .ok_or_else(|| self.error(span, "missing closure adapter out pointer"))?
                .map_err(Self::diagnostic_from_llvm_error)?;
            call_args.push(out_ptr);
            param_index += 1;
        }
        let state = builder
            .build_alloca(self.context.i8_type(), "closure.empty_state")
            .map_err(|_| self.error(span, "failed to allocate empty closure state token"))?;
        call_args.push(state.into());
        for classification in self.classify_function_params(params.iter().copied()) {
            match classification {
                AbiParam::Direct(_) | AbiParam::Indirect(_) => {
                    let arg = adapter
                        .get_nth_param(param_index)
                        .ok_or_else(|| self.error(span, "missing closure adapter argument"))?
                        .map_err(Self::diagnostic_from_llvm_error)?;
                    call_args.push(arg);
                    param_index += 1;
                }
                AbiParam::Omit => {}
            }
        }
        let call = builder
            .build_call(target, &call_args, "closure.fun.call")
            .map_err(|_| self.error(span, "failed to build closure adapter call"))?;
        match self.classify_function_return(*return_type) {
            AbiReturn::Direct(_) => {
                let value = call
                    .try_as_basic_value()
                    .unwrap_basic()
                    .map_err(|_| self.error(span, "closure adapter call did not return a value"))?;
                builder
                    .build_return(Some(&value))
                    .map_err(|_| self.error(span, "failed to return closure adapter value"))?;
            }
            AbiReturn::Void | AbiReturn::IndirectOut(_) => {
                builder
                    .build_return(None)
                    .map_err(|_| self.error(span, "failed to return from closure adapter"))?;
            }
            AbiReturn::Never => {
                builder
                    .build_unreachable()
                    .map_err(|_| self.error(span, "failed to terminate closure adapter"))?;
            }
        }
        self.closure_function_pointer_adapters
            .borrow_mut()
            .insert(key.clone(), adapter);
        Ok(adapter)
    }

    /// Build the erased callable entry used when a thin Nia function pointer
    /// is converted to `&Fn(...)`. The function pointer is carried in the
    /// callable state slot; this keeps the callable ABI uniform with captured
    /// closures and avoids a null-state dispatch branch at every call site.
    pub(crate) fn function_pointer_callable_adapter(
        &self,
        function_pointer_ty: InternedTyId,
        span: Span,
    ) -> Result<FunctionValue<'ctx>, Diagnostic> {
        if let Some(adapter) = self
            .function_pointer_callable_adapters
            .borrow()
            .get(&function_pointer_ty)
            .copied()
        {
            return Ok(adapter);
        }
        let Some(TyKind::FunctionPointer {
            params,
            return_type,
            is_variadic: false,
            abi: FunctionPointerAbi::Nia,
        }) = self.ty_kind(function_pointer_ty)
        else {
            return Err(self.error(
                span,
                "callable adapter target is not a non-variadic Nia function pointer",
            ));
        };
        let entry_ty = self.callable_entry_function_type_in(params, *return_type, span)?;
        let name = format!("{}__callable_adapter", self.mangle_ty(function_pointer_ty));
        let adapter = self.add_internal_helper_function(&name, entry_ty)?;
        let builder = self
            .context
            .create_builder()
            .map_err(Self::diagnostic_from_llvm_error)?;
        let block = self.context.append_basic_block(adapter, "entry")?;
        builder.position_at_end(block);

        let mut param_index = 0;
        let mut call_args = Vec::new();
        if let AbiReturn::IndirectOut(_) = self.classify_function_return(*return_type) {
            let out_ptr = adapter
                .get_nth_param(param_index)
                .ok_or_else(|| self.error(span, "missing callable adapter out pointer"))?
                .map_err(Self::diagnostic_from_llvm_error)?;
            call_args.push(out_ptr);
            param_index += 1;
        }
        let state = adapter
            .get_nth_param(param_index)
            .ok_or_else(|| self.error(span, "missing callable adapter state pointer"))?
            .map_err(Self::diagnostic_from_llvm_error)?
            .into_pointer_value()?;
        param_index += 1;

        for classification in self.classify_function_params(params.iter().copied()) {
            match classification {
                AbiParam::Direct(_) | AbiParam::Indirect(_) => {
                    let arg = adapter
                        .get_nth_param(param_index)
                        .ok_or_else(|| self.error(span, "missing callable adapter argument"))?
                        .map_err(Self::diagnostic_from_llvm_error)?;
                    call_args.push(arg);
                    param_index += 1;
                }
                AbiParam::Omit => {}
            }
        }
        let function_ty = self.function_pointer_type_in(
            params,
            *return_type,
            false,
            FunctionPointerAbi::Nia,
            span,
        )?;
        let call = builder
            .build_indirect_call(function_ty, state, &call_args, "callable.fun.call")
            .map_err(|_| self.error(span, "failed to build callable function adapter call"))?;
        match self.classify_function_return(*return_type) {
            AbiReturn::Direct(_) => {
                let value = call.try_as_basic_value().unwrap_basic().map_err(|_| {
                    self.error(span, "callable adapter call did not return a value")
                })?;
                builder
                    .build_return(Some(&value))
                    .map_err(|_| self.error(span, "failed to return callable adapter value"))?;
            }
            AbiReturn::Void | AbiReturn::IndirectOut(_) => {
                builder
                    .build_return(None)
                    .map_err(|_| self.error(span, "failed to return from callable adapter"))?;
            }
            AbiReturn::Never => {
                builder
                    .build_unreachable()
                    .map_err(|_| self.error(span, "failed to terminate callable adapter"))?;
            }
        }
        self.function_pointer_callable_adapters
            .borrow_mut()
            .insert(function_pointer_ty, adapter);
        Ok(adapter)
    }

    pub(super) fn declare_structs(&mut self) -> Result<(), Diagnostic> {
        for &def_id in &self.declarations.structs {
            let item = self.program.struct_item(def_id).ok_or_else(|| {
                self.error(
                    Span::default(),
                    format!("missing declared struct {def_id:?}"),
                )
            })?;
            let name = self.struct_symbol_name(item.def_id, item.name)?;
            let ty = self
                .context
                .opaque_struct_type(&name)
                .map_err(Self::diagnostic_from_llvm_error)?;
            self.structs.insert(item.def_id, ty);
        }
        for key in &self.declarations.struct_instances {
            let item = self
                .program
                .struct_instance(key.def_id, &key.args, &key.const_args)
                .ok_or_else(|| self.error(Span::default(), "missing declared struct instance"))?;
            let ty = self
                .context
                .opaque_struct_type(&item.symbol)
                .map_err(Self::diagnostic_from_llvm_error)?;
            self.struct_instances
                .entry(item.def_id)
                .or_default()
                .insert((item.args.clone(), item.const_args.clone()), ty);
            self.struct_instances_by_def
                .entry(item.def_id)
                .or_default()
                .push((item.args.clone(), item.const_args.clone(), ty));
            self.struct_instance_type_lookups.borrow_mut().clear();
        }
        for &def_id in &self.declarations.unions {
            let item = self.program.union_item(def_id).ok_or_else(|| {
                self.error(
                    Span::default(),
                    format!("missing declared union {def_id:?}"),
                )
            })?;
            let name = self.struct_symbol_name(item.def_id, item.name)?;
            let ty = self
                .context
                .opaque_struct_type(&name)
                .map_err(Self::diagnostic_from_llvm_error)?;
            self.unions.insert(item.def_id, ty);
        }
        for key in &self.declarations.union_instances {
            let item = self
                .program
                .union_instance(key.def_id, &key.args, &key.const_args)
                .ok_or_else(|| self.error(Span::default(), "missing declared union instance"))?;
            let ty = self
                .context
                .opaque_struct_type(&item.symbol)
                .map_err(Self::diagnostic_from_llvm_error)?;
            self.union_instances
                .entry(item.def_id)
                .or_default()
                .insert((item.args.clone(), item.const_args.clone()), ty);
            self.union_instances_by_def
                .entry(item.def_id)
                .or_default()
                .push((item.args.clone(), item.const_args.clone(), ty));
            self.union_instance_type_lookups.borrow_mut().clear();
        }
        Ok(())
    }

    pub(super) fn define_struct_bodies(&mut self) -> Result<(), Diagnostic> {
        for &def_id in &self.declarations.structs {
            let item = self.program.struct_item(def_id).ok_or_else(|| {
                self.error(
                    Span::default(),
                    format!("missing declared struct {def_id:?}"),
                )
            })?;
            let Some(struct_ty) = self.structs.get(&item.def_id).copied() else {
                return Err(self.error(
                    item.span,
                    format!(
                        "missing LLVM struct for `{}`",
                        self.symbol_debug_name(item.name)
                    ),
                ));
            };
            let mut fields = Vec::new();
            for field in self.physical_struct_fields(item.def_id, &[], &[], item.span)? {
                fields.push(self.llvm_basic_type_in(field.ty, field.span)?);
            }
            struct_ty
                .set_body(&fields, false)
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        for key in &self.declarations.struct_instances {
            let item = self
                .program
                .struct_instance(key.def_id, &key.args, &key.const_args)
                .ok_or_else(|| self.error(Span::default(), "missing declared struct instance"))?;
            let Some(struct_ty) = self
                .struct_instances
                .get(&item.def_id)
                .and_then(|instances| instances.get(&(item.args.clone(), item.const_args.clone())))
                .copied()
            else {
                return Err(self.error(item.span, "missing LLVM struct instance"));
            };
            let mut fields = Vec::new();
            for field in
                self.physical_struct_fields(item.def_id, &item.args, &item.const_args, item.span)?
            {
                fields.push(self.llvm_basic_type_in(field.ty, field.span)?);
            }
            struct_ty
                .set_body(&fields, false)
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        for &def_id in &self.declarations.unions {
            let item = self.program.union_item(def_id).ok_or_else(|| {
                self.error(
                    Span::default(),
                    format!("missing declared union {def_id:?}"),
                )
            })?;
            let Some(union_ty) = self.unions.get(&item.def_id).copied() else {
                return Err(self.error(
                    item.span,
                    format!(
                        "missing LLVM union for `{}`",
                        self.symbol_debug_name(item.name)
                    ),
                ));
            };
            union_ty
                .set_body(
                    &self.union_storage_fields(item.def_id, &[], &[], item.span)?,
                    false,
                )
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        for key in &self.declarations.union_instances {
            let item = self
                .program
                .union_instance(key.def_id, &key.args, &key.const_args)
                .ok_or_else(|| self.error(Span::default(), "missing declared union instance"))?;
            let Some(union_ty) = self
                .union_instances
                .get(&item.def_id)
                .and_then(|instances| instances.get(&(item.args.clone(), item.const_args.clone())))
                .copied()
            else {
                return Err(self.error(item.span, "missing LLVM union instance"));
            };
            union_ty
                .set_body(
                    &self.union_storage_fields(
                        item.def_id,
                        &item.args,
                        &item.const_args,
                        item.span,
                    )?,
                    false,
                )
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        Ok(())
    }

    /// Checks that LLVM places every aggregate body exactly where the Nia
    /// layout does. Code generation addresses fields through LLVM element
    /// indices and sizes values through Nia layouts; the two only agree while
    /// the target's LLVM data layout places each type like the Nia target data
    /// model.
    pub(super) fn verify_aggregate_bodies(
        &self,
        data: &nia_llvm::target::TargetData,
    ) -> Result<(), Diagnostic> {
        for &def_id in &self.declarations.structs {
            if let (Some(ty), Some(layout)) = (
                self.structs.get(&def_id).copied(),
                self.struct_layout(def_id, &[], &[]),
            ) {
                self.verify_aggregate_body(data, def_id, ty, layout, false)?;
            }
        }
        for key in &self.declarations.struct_instances {
            if let (Some(ty), Some(layout)) = (
                self.struct_instances
                    .get(&key.def_id)
                    .and_then(|instances| {
                        instances.get(&(key.args.clone(), key.const_args.clone()))
                    })
                    .copied(),
                self.struct_layout(key.def_id, &key.args, &key.const_args),
            ) {
                self.verify_aggregate_body(data, key.def_id, ty, layout, false)?;
            }
        }
        for &def_id in &self.declarations.unions {
            if let (Some(ty), Some(layout)) = (
                self.unions.get(&def_id).copied(),
                self.union_layout(def_id, &[], &[]),
            ) {
                self.verify_aggregate_body(data, def_id, ty, layout, true)?;
            }
        }
        for key in &self.declarations.union_instances {
            if let (Some(ty), Some(layout)) = (
                self.union_instances
                    .get(&key.def_id)
                    .and_then(|instances| {
                        instances.get(&(key.args.clone(), key.const_args.clone()))
                    })
                    .copied(),
                self.union_layout(key.def_id, &key.args, &key.const_args),
            ) {
                self.verify_aggregate_body(data, key.def_id, ty, layout, true)?;
            }
        }
        Ok(())
    }

    fn verify_aggregate_body(
        &self,
        data: &nia_llvm::target::TargetData,
        def_id: GlobalDefId,
        ty: StructType<'ctx>,
        layout: &nia_layout::StructLayout,
        is_union: bool,
    ) -> Result<(), Diagnostic> {
        let mismatch = |what: &str| {
            self.error(
                Span::default(),
                format!("LLVM places aggregate {def_id:?} differently from its Nia layout: {what}"),
            )
        };
        if data.abi_size(ty) != layout.layout.size {
            return Err(mismatch("size"));
        }
        // LLVM omits zero-sized fields, so it may align a type less strictly
        // than Nia does, never more.
        if data.abi_align(ty) > layout.layout.align {
            return Err(mismatch("alignment"));
        }
        if is_union {
            return Ok(());
        }
        let offsets = layout
            .fields
            .iter()
            .filter(|field| field.layout.size != 0)
            .map(|field| field.offset)
            .collect::<Vec<_>>();
        if usize::try_from(ty.count_fields()) != Ok(offsets.len()) {
            return Err(mismatch("field count"));
        }
        for (index, offset) in (0..ty.count_fields()).zip(offsets) {
            if data.element_offset(ty, index) != offset {
                return Err(mismatch("field offset"));
            }
        }
        Ok(())
    }

    // A definition of a support routine's name replaces Nia's routine for
    // the calls code generation makes, which assume its signature on the
    // target; any other signature would miscompile those calls silently.
    fn check_support_routine_definition(
        &self,
        symbol: &str,
        ty: FunctionType<'ctx>,
        def_id: GlobalDefId,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let source = self.definition_source(def_id);
        let Some(contract) =
            crate::compiler_builtins::support_routine_contract(self.context, self.target, symbol)?
        else {
            return Ok(());
        };
        match contract {
            crate::compiler_builtins::SupportRoutineContract::Function(expected)
                if expected == ty =>
            {
                Ok(())
            }
            crate::compiler_builtins::SupportRoutineContract::Function(expected) => {
                Err(Diagnostic::user_error(
                    nia_diagnostic::codes::LLVM_CODEGEN,
                    format!("definition of support routine `{symbol}` has the wrong signature"),
                )
                .primary(span, format!("lowers to `{}`", ty.print_to_string()))
                .note(format!(
                    "generated code calls `{symbol}` as `{}` on this target",
                    expected.print_to_string()
                ))
                .help("give the definition the routine's C signature")
                .in_source(source)
                .finish())
            }
            crate::compiler_builtins::SupportRoutineContract::Data(_) => {
                Err(Diagnostic::user_error(
                    nia_diagnostic::codes::LLVM_CODEGEN,
                    format!("support symbol `{symbol}` is data on this target"),
                )
                .primary(span, "a function cannot define it")
                .help("define it with an `extern static` of the symbol's type")
                .in_source(source)
                .finish())
            }
        }
    }

    // A static defining a support symbol replaces Nia's definition, so it
    // must be the data symbol code generation expects, with its type.
    fn check_support_data_definition(
        &self,
        symbol: &str,
        ty: BasicTypeEnum<'ctx>,
        def_id: GlobalDefId,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let source = self.definition_source(def_id);
        let Some(contract) =
            crate::compiler_builtins::support_routine_contract(self.context, self.target, symbol)?
        else {
            return Ok(());
        };
        match contract {
            crate::compiler_builtins::SupportRoutineContract::Data(expected) if expected == ty => {
                Ok(())
            }
            crate::compiler_builtins::SupportRoutineContract::Data(expected) => {
                Err(Diagnostic::user_error(
                    nia_diagnostic::codes::LLVM_CODEGEN,
                    format!("definition of support symbol `{symbol}` has the wrong type"),
                )
                .primary(span, format!("lowers to `{}`", ty.print_to_string()))
                .note(format!(
                    "code for this target expects `{symbol}` to be `{}`",
                    expected.print_to_string()
                ))
                .in_source(source)
                .finish())
            }
            crate::compiler_builtins::SupportRoutineContract::Function(_) => {
                Err(Diagnostic::user_error(
                    nia_diagnostic::codes::LLVM_CODEGEN,
                    format!("support routine `{symbol}` is a function on this target"),
                )
                .primary(span, "a static cannot define it")
                .help("define it with an `extern fun` of the routine's signature")
                .in_source(source)
                .finish())
            }
        }
    }

    // Declarations of one external symbol in a module share one LLVM value,
    // so they must lower to the same type.
    fn conflicting_symbol_types(
        &self,
        symbol: &str,
        existing: GlobalValue<'ctx>,
        existing_ty: &str,
        ty: &str,
        def_id: GlobalDefId,
        span: Span,
    ) -> Diagnostic {
        let previous = self
            .functions
            .iter()
            .filter(|(_, value)| value.as_global_value() == existing)
            .map(|(def_id, _)| *def_id)
            .chain(
                self.globals
                    .iter()
                    .filter(|(_, value)| **value == existing)
                    .map(|(def_id, _)| *def_id),
            )
            .min()
            .and_then(|def_id| {
                self.program
                    .function(def_id)
                    .map(|function| (def_id, function.span))
                    .or_else(|| {
                        self.program
                            .global(def_id)
                            .map(|global| (def_id, global.span))
                    })
            });
        let mut diagnostic = Diagnostic::user_error(
            nia_diagnostic::codes::LLVM_CODEGEN,
            format!("external symbol `{symbol}` is declared with conflicting types"),
        )
        .primary(span, format!("lowers to `{ty}`"))
        .in_source(self.definition_source(def_id));
        if let Some((previous, previous_span)) = previous {
            diagnostic = diagnostic.related_at(
                self.definition_source(previous),
                previous_span,
                format!("`{symbol}` lowers to `{existing_ty}` here"),
            );
        } else {
            diagnostic = diagnostic.note(format!("`{symbol}` already lowers to `{existing_ty}`"));
        }
        diagnostic
            .help("declare every use of the symbol with the same C type")
            .finish()
    }

    // The normalized source path of the module that defines `def_id`.
    fn definition_source(&self, def_id: GlobalDefId) -> String {
        self.program
            .module(def_id.module_id)
            .map(|module| module.source_identity.normalized_path().to_owned())
            .unwrap_or_default()
    }

    // Places an external definition in the section `@[section]` named. A
    // Mach-O section is named `segment,section`, each part at most 16
    // bytes; other formats take any name.
    fn place_in_section(
        &self,
        value: GlobalValue<'ctx>,
        linkage: &nia_backend_ir::BackendLinkage,
        def_id: GlobalDefId,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let Some(section) = linkage.section() else {
            return Ok(());
        };
        if self.target.object_format() == nia_target::ObjectFormat::MachO
            && !is_mach_o_section_name(section)
        {
            return Err(Diagnostic::user_error(
                nia_diagnostic::codes::LLVM_CODEGEN,
                format!("section `{section}` is not a Mach-O section name"),
            )
            .primary(span, "placed in this section")
            .note("a Mach-O section is named `segment,section`, each part 1 to 16 bytes")
            .help("name the section as `__SEGMENT,__section`, such as `__DATA,__vectors`")
            .in_source(self.definition_source(def_id))
            .finish());
        }
        value
            .set_section(Some(section))
            .map_err(Self::diagnostic_from_llvm_error)
    }

    // Keeps the external definitions of this unit in the linked image even
    // when nothing the linker sees references them: users Nia cannot see,
    // such as a linker script, may use them by name. Objects give each
    // function and data object a section of its own and the linker drops the
    // unreferenced ones; `llvm.used` marks these as roots of that collection,
    // as SHF_GNU_RETAIN sections on ELF, `/INCLUDE` directives on COFF, and
    // no-dead-strip symbols on Mach-O. It also keeps them through LTO.
    pub(super) fn retain_external_definitions(&self) -> Result<(), Diagnostic> {
        let mut retained = Vec::new();
        for &index in self.partition.function_definitions() {
            let function = &self.source.functions[index];
            if matches!(
                function.linkage,
                nia_backend_ir::BackendLinkage::ExternExport { .. }
            ) && function.function_body.is_some()
            {
                let value = self.functions.get(&function.def_id).ok_or_else(|| {
                    self.error(function.span, "missing external function definition")
                })?;
                if !retained.contains(&value.as_global_value()) {
                    retained.push(value.as_global_value());
                }
            }
        }
        for &index in self.partition.global_definitions() {
            let global = &self.source.globals[index];
            if matches!(
                global.linkage,
                nia_backend_ir::BackendLinkage::ExternExport { .. }
            ) && global.init.is_some()
            {
                let value = self
                    .globals
                    .get(&global.def_id)
                    .ok_or_else(|| self.error(global.span, "missing external static definition"))?;
                // Declarations of one symbol share its LLVM value.
                if !retained.contains(value) {
                    retained.push(*value);
                }
            }
        }
        if retained.is_empty() {
            return Ok(());
        }
        let ptr_ty = self.context.ptr_type(Default::default());
        let pointers = retained
            .iter()
            .map(|value| value.as_pointer_value())
            .collect::<Vec<_>>();
        let len = u32::try_from(pointers.len())
            .map_err(|_| self.error(Span::default(), "too many external definitions for LLVM"))?;
        let array_ty = ptr_ty
            .array_type(len)
            .map_err(Self::diagnostic_from_llvm_error)?;
        let used = self
            .module
            .add_global(array_ty.into(), None, "llvm.used")
            .map_err(Self::diagnostic_from_llvm_error)?;
        used.set_initializer(
            &ptr_ty
                .const_array(&pointers)
                .map_err(Self::diagnostic_from_llvm_error)?,
        )
        .map_err(Self::diagnostic_from_llvm_error)?;
        used.set_linkage(Linkage::Appending);
        used.set_section(Some("llvm.metadata"))
            .map_err(Self::diagnostic_from_llvm_error)
    }

    pub(super) fn declare_functions(&mut self) -> Result<(), Diagnostic> {
        for &def_id in &self.declarations.functions {
            let function = self.program.function(def_id).ok_or_else(|| {
                self.error(
                    Span::default(),
                    format!("missing declared function {def_id:?}"),
                )
            })?;
            if !function.generics.is_empty() {
                continue;
            }
            let ty = self.function_type_in(function)?;
            let is_definition = self
                .partition
                .function_definitions()
                .iter()
                .any(|&index| self.source.functions[index].def_id == function.def_id);
            if is_definition
                && let nia_backend_ir::BackendLinkage::ExternExport { symbol, .. } =
                    &function.linkage
            {
                self.check_support_routine_definition(symbol, ty, function.def_id, function.span)?;
            }
            let linkage = if is_definition
                && matches!(&function.linkage, nia_backend_ir::BackendLinkage::Nia)
            {
                None
            } else {
                Some(Linkage::External)
            };
            let symbol = self.function_symbol_name(function)?;
            let existing = if function.linkage.is_extern() {
                self.module
                    .get_function(&symbol)
                    .map_err(Self::diagnostic_from_llvm_error)?
            } else {
                None
            };
            let value = if let Some(existing) = existing {
                let existing_ty = existing
                    .get_type()
                    .map_err(Self::diagnostic_from_llvm_error)?;
                if existing_ty != ty {
                    return Err(self.conflicting_symbol_types(
                        &symbol,
                        existing.as_global_value(),
                        &existing_ty.print_to_string(),
                        &ty.print_to_string(),
                        function.def_id,
                        function.span,
                    ));
                }
                existing
            } else {
                self.module
                    .add_function(&symbol, ty, linkage)
                    .map_err(Self::diagnostic_from_llvm_error)?
            };
            value
                .as_global_value()
                .set_visibility(symbol_visibility(&function.linkage));
            if is_definition {
                self.place_in_section(
                    value.as_global_value(),
                    &function.linkage,
                    function.def_id,
                    function.span,
                )?;
            }
            self.declare_function_attributes(value, &function.attributes)?;
            if function.linkage.is_extern() {
                self.apply_c_declaration_attributes(
                    value,
                    function
                        .params
                        .iter()
                        .map(|param| (param.passing_ty, param.span)),
                    function.return_type,
                    function.span,
                )?;
            }
            self.functions.insert(function.def_id, value);
        }
        for key in &self.declarations.function_instances {
            let instance = self
                .program
                .function_instance(
                    key.def_id,
                    key.arg_module_id,
                    key.self_arg,
                    &key.args,
                    &key.const_args,
                )
                .ok_or_else(|| self.error(Span::default(), "missing declared function instance"))?;
            let ty = self.function_signature_type_in(FunctionSignature {
                param_tys: instance
                    .params
                    .iter()
                    .map(|param| (param.passing_ty, param.span)),
                return_type: instance.return_type,
                is_extern: instance.linkage.is_extern(),
                is_variadic: instance.is_variadic,
                tracks_caller: instance
                    .attributes
                    .contains(&nia_backend_ir::BackendFunctionAttribute::TrackCaller),
                span: instance.span,
            })?;
            let value = self
                .module
                .add_function(&instance.symbol, ty, Some(Linkage::External))
                .map_err(Self::diagnostic_from_llvm_error)?;
            value
                .as_global_value()
                .set_visibility(symbol_visibility(&instance.linkage));
            self.declare_function_attributes(value, &instance.attributes)?;
            if instance.linkage.is_extern() {
                self.apply_c_declaration_attributes(
                    value,
                    instance
                        .params
                        .iter()
                        .map(|param| (param.passing_ty, param.span)),
                    instance.return_type,
                    instance.span,
                )?;
            }
            self.function_instances
                .entry((instance.def_id, instance.arg_module_id))
                .or_default()
                .insert(
                    (
                        instance.self_arg,
                        instance.args.clone(),
                        instance.const_args.clone(),
                    ),
                    value,
                );
            self.function_instances_by_def
                .entry(instance.def_id)
                .or_default()
                .push((
                    instance.arg_module_id,
                    instance.self_arg,
                    instance.args.clone(),
                    instance.const_args.clone(),
                    value,
                ));
            self.function_instance_value_lookups.borrow_mut().clear();
        }
        for &index in self.partition.closure_entry_definitions() {
            let entry = &self.source.closure_entries[index];
            let ty = self.function_signature_type_in(FunctionSignature {
                param_tys: std::iter::once((entry.abi.state_pointer_type, entry.span)).chain(
                    entry
                        .abi
                        .params
                        .iter()
                        .copied()
                        .map(|param| (param, entry.span)),
                ),
                return_type: entry.abi.return_type,
                is_extern: false,
                is_variadic: false,
                tracks_caller: false,
                span: entry.span,
            })?;
            let value = self
                .module
                .add_function(&entry.symbol, ty, Some(Linkage::External))
                .map_err(Self::diagnostic_from_llvm_error)?;
            hide_compiler_symbol(value.as_global_value());
            self.declare_function_attributes(value, &entry.attributes)?;
            self.closure_entries
                .borrow_mut()
                .insert(entry.key.clone(), value);
        }
        Ok(())
    }

    pub(super) fn apply_function_attributes(
        &self,
        value: nia_llvm::values::FunctionValue<'_>,
        attributes: &[nia_backend_ir::BackendFunctionAttribute],
    ) -> Result<(), Diagnostic> {
        for attribute in attributes {
            match attribute {
                nia_backend_ir::BackendFunctionAttribute::CpuFeatures(features) => {
                    let additions = features
                        .iter()
                        .map(|feature| format!("+{}", feature.llvm_name()))
                        .collect::<Vec<_>>()
                        .join(",");
                    let features = if self.cpu_identity.features.is_empty() {
                        additions
                    } else {
                        format!("{},{additions}", self.cpu_identity.features)
                    };
                    value.add_attribute(
                        AttributeLoc::Function,
                        self.context
                            .create_string_attribute("target-cpu", &self.cpu_identity.cpu)
                            .map_err(Self::diagnostic_from_llvm_error)?,
                    );
                    value.add_attribute(
                        AttributeLoc::Function,
                        self.context
                            .create_string_attribute("target-features", &features)
                            .map_err(Self::diagnostic_from_llvm_error)?,
                    );
                }
                nia_backend_ir::BackendFunctionAttribute::Naked => {
                    let kind = Attribute::get_named_enum_kind_id("naked");
                    if kind != 0 {
                        value.add_attribute(
                            AttributeLoc::Function,
                            self.context
                                .create_enum_attribute(kind, 0)
                                .map_err(Self::diagnostic_from_llvm_error)?,
                        );
                    }
                }
                nia_backend_ir::BackendFunctionAttribute::TrackCaller => {}
                nia_backend_ir::BackendFunctionAttribute::InlineNever
                | nia_backend_ir::BackendFunctionAttribute::InlineAlways => {
                    // Feature-specific always-inline is a direct-call promise.
                    // Keeping it on the function would also force calls through
                    // pointers, whose callers need not have these features.
                    if matches!(
                        attribute,
                        nia_backend_ir::BackendFunctionAttribute::InlineAlways
                    ) && attributes.iter().any(|attribute| {
                        matches!(
                            attribute,
                            nia_backend_ir::BackendFunctionAttribute::CpuFeatures(_)
                        )
                    }) {
                        continue;
                    }
                    let name = if matches!(
                        attribute,
                        nia_backend_ir::BackendFunctionAttribute::InlineNever
                    ) {
                        "noinline"
                    } else {
                        "alwaysinline"
                    };
                    let kind = Attribute::get_named_enum_kind_id(name);
                    value.add_attribute(
                        AttributeLoc::Function,
                        self.context
                            .create_enum_attribute(kind, 0)
                            .map_err(Self::diagnostic_from_llvm_error)?,
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn declare_globals(&mut self) -> Result<(), Diagnostic> {
        // External symbols whose definition is in this module: the
        // definition, not a declaration, decides whether storage is constant.
        let mut defined_symbols = HashSet::new();
        for &def_id in &self.declarations.globals {
            let global = self.program.global(def_id).ok_or_else(|| {
                self.error(
                    Span::default(),
                    format!("missing declared global {def_id:?}"),
                )
            })?;
            let ty = self.llvm_basic_type_in(global.ty, global.span)?;
            let symbol = self.global_symbol_name(global)?;
            let is_definition = self
                .partition
                .global_definitions()
                .iter()
                .any(|&index| self.source.globals[index].def_id == global.def_id);
            let existing = if global.linkage.is_extern() {
                self.module
                    .get_global(&symbol)
                    .map_err(Self::diagnostic_from_llvm_error)?
            } else {
                None
            };
            let value = if let Some(existing) = existing {
                let existing_ty = existing
                    .value_type()
                    .map_err(Self::diagnostic_from_llvm_error)?;
                if existing_ty != ty {
                    return Err(self.conflicting_symbol_types(
                        &symbol,
                        existing,
                        &existing_ty.print_to_string(),
                        &ty.print_to_string(),
                        global.def_id,
                        global.span,
                    ));
                }
                existing
            } else {
                self.module
                    .add_global(ty, None, &symbol)
                    .map_err(Self::diagnostic_from_llvm_error)?
            };
            if !is_definition || global.linkage.is_extern() {
                value.set_linkage(Linkage::External);
            }
            value.set_visibility(symbol_visibility(&global.linkage));
            if is_definition {
                if matches!(
                    global.linkage,
                    nia_backend_ir::BackendLinkage::ExternExport { .. }
                ) {
                    self.check_support_data_definition(&symbol, ty, global.def_id, global.span)?;
                }
                self.place_in_section(value, &global.linkage, global.def_id, global.span)?;
                defined_symbols.insert(symbol.clone());
                value.set_constant(global.is_let);
            } else if existing.is_none() {
                value.set_constant(global.is_let);
            } else if !global.is_let && !defined_symbols.contains(&symbol) {
                // Declarations of one symbol share its storage; it is
                // constant only if every declaration says so.
                value.set_constant(false);
            }
            self.globals.insert(global.def_id, value);
        }
        for key in &self.declarations.global_instances {
            let global = self
                .program
                .global_instance(key.def_id, key.arg_module_id, &key.args, &key.const_args)
                .ok_or_else(|| self.error(Span::default(), "missing declared global instance"))?;
            let ty = self.llvm_basic_type_in(global.ty, global.span)?;
            let value = self
                .module
                .add_global(ty, None, &global.symbol)
                .map_err(Self::diagnostic_from_llvm_error)?;
            value.set_linkage(Linkage::External);
            hide_compiler_symbol(value);
            if global.is_let {
                value.set_constant(true);
            }
            self.global_instances.insert(
                (
                    global.def_id,
                    global.arg_module_id,
                    global.args.clone(),
                    global.const_args.clone(),
                ),
                value,
            );
        }
        for &index in self.partition.global_definitions() {
            let global = &self.source.globals[index];
            let ty = self.llvm_basic_type_in(global.ty, global.span)?;
            let Some(value) = self.globals.get(&global.def_id).copied() else {
                return Err(self.error(global.span, "missing global declaration"));
            };
            let init = match &global.init {
                Some(init) => self.static_init_value_in(
                    global.ty,
                    init,
                    global.span,
                    global.def_id.module_id,
                )?,
                None => ty.const_zero().map_err(Self::diagnostic_from_llvm_error)?,
            };
            let init_ty = init.get_type().map_err(Self::diagnostic_from_llvm_error)?;
            if init_ty != ty {
                return Err(self.error(
                    global.span,
                    format!(
                        "global `{}` initializer type does not match declaration: expected {ty:?}, got {init_ty:?}",
                        self.symbol_debug_name(global.name)
                    ),
                ));
            }
            value
                .set_initializer(&init)
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        for &index in self.partition.global_instance_definitions() {
            let global = &self.source.global_instances[index];
            let ty = self.llvm_basic_type_in(global.ty, global.span)?;
            let Some(value) = self
                .global_instances
                .get(&(
                    global.def_id,
                    global.arg_module_id,
                    global.args.clone(),
                    global.const_args.clone(),
                ))
                .copied()
            else {
                return Err(self.error(global.span, "missing global instance declaration"));
            };
            let init = match &global.init {
                Some(init) => {
                    self.static_init_value_in(global.ty, init, global.span, global.arg_module_id)?
                }
                None => ty.const_zero().map_err(Self::diagnostic_from_llvm_error)?,
            };
            let init_ty = init.get_type().map_err(Self::diagnostic_from_llvm_error)?;
            if init_ty != ty {
                return Err(self.error(
                    global.span,
                    format!(
                        "global instance `{}` initializer type does not match declaration: expected {ty:?}, got {init_ty:?}",
                        self.symbol_debug_name(global.name)
                    ),
                ));
            }
            value
                .set_initializer(&init)
                .map_err(Self::diagnostic_from_llvm_error)?;
        }
        Ok(())
    }

    pub(super) fn declare_trait_object_vtables(&mut self) -> Result<(), Diagnostic> {
        let ptr_ty = self.context.ptr_type(Default::default());
        let mut inserted_vtable = false;
        for key in &self.declarations.vtables {
            let vtable = self.program.trait_object_vtable(key).ok_or_else(|| {
                self.error(Span::default(), format!("missing declared vtable {key:?}"))
            })?;
            if self
                .trait_object_vtables
                .contains_key(&(vtable.key.self_ty, vtable.key.object_ty))
            {
                continue;
            }
            let array_len = checked_vtable_array_len(vtable.entries.len()).ok_or_else(|| {
                self.error(
                    vtable.span,
                    "trait-object vtable has too many entries for LLVM",
                )
            })?;
            let array_ty = ptr_ty
                .array_type(array_len)
                .map_err(Self::diagnostic_from_llvm_error)?;
            let global = self
                .module
                .add_global(
                    array_ty.into(),
                    None,
                    &self.trait_object_vtable_symbol(vtable.key.self_ty, vtable.key.object_ty)?,
                )
                .map_err(Self::diagnostic_from_llvm_error)?;
            let is_definition = self
                .partition
                .vtable_definitions()
                .iter()
                .any(|&index| self.source.trait_object_vtables[index].key == vtable.key);
            if is_definition {
                let mut values = Vec::new();
                for entry in &vtable.entries {
                    let value = self
                        .trait_object_vtable_entry_function(vtable.key.self_ty, entry, vtable.span)?
                        .as_global_value()
                        .as_pointer_value();
                    values.push(value);
                }
                global
                    .set_initializer(
                        &ptr_ty
                            .const_array(&values)
                            .map_err(Self::diagnostic_from_llvm_error)?,
                    )
                    .map_err(Self::diagnostic_from_llvm_error)?;
                global.set_constant(true);
                global.set_linkage(Linkage::External);
            } else {
                global.set_linkage(Linkage::External);
            }
            hide_compiler_symbol(global);
            self.trait_object_vtables
                .insert((vtable.key.self_ty, vtable.key.object_ty), global);
            inserted_vtable = true;
        }
        if inserted_vtable {
            self.trait_object_vtable_lookups.borrow_mut().clear();
        }
        Ok(())
    }

    fn trait_object_vtable_entry_function(
        &self,
        self_ty: InternedTyId,
        entry: &BackendTraitObjectVtableEntry,
        span: Span,
    ) -> Result<FunctionValue<'ctx>, Diagnostic> {
        let (def_id, arg_module_id, self_arg, args, const_args, function) = match &entry.function {
            BackendTraitObjectVtableFunction::Function(def_id) => {
                let function = self
                    .function(*def_id)
                    .ok_or_else(|| self.error(span, "missing vtable method function"))?;
                (
                    *def_id,
                    self.source.id,
                    None,
                    Vec::new(),
                    Vec::new(),
                    function,
                )
            }
            BackendTraitObjectVtableFunction::FunctionInstance {
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
            } => {
                let function = self
                    .function_instance_value(*def_id, *arg_module_id, *self_arg, args, const_args)
                    .ok_or_else(|| self.error(span, "missing vtable method function instance"))?;
                (
                    *def_id,
                    *arg_module_id,
                    *self_arg,
                    args.clone(),
                    const_args.clone(),
                    function,
                )
            }
        };
        if !matches!(self.ty_kind(self_ty), Some(TyKind::SlicePointee { .. })) {
            return Ok(function);
        }
        self.trait_object_slice_adapter(
            self_ty,
            TraitObjectAdapterTarget {
                def_id,
                arg_module_id,
                self_arg,
                args: &args,
                const_args: &const_args,
                function,
            },
            span,
        )
    }

    fn trait_object_slice_adapter(
        &self,
        self_ty: InternedTyId,
        target: TraitObjectAdapterTarget<'ctx, '_>,
        span: Span,
    ) -> Result<FunctionValue<'ctx>, Diagnostic> {
        let TraitObjectAdapterTarget {
            def_id,
            arg_module_id,
            self_arg,
            args,
            const_args,
            function: target,
        } = target;
        let key = (
            self_ty,
            def_id,
            arg_module_id,
            self_arg,
            args.to_vec(),
            const_args.to_vec(),
        );
        if let Some(function) = self.trait_object_adapters.borrow().get(&key).copied() {
            return Ok(function);
        }
        let Some(item) = (if self_arg.is_none() && args.is_empty() && const_args.is_empty() {
            self.function_item(def_id).map(AdapterFunction::Function)
        } else {
            self.function_instance_item_with_arg_module(
                def_id,
                arg_module_id,
                self_arg,
                args,
                const_args,
            )
            .map(AdapterFunction::Instance)
        }) else {
            return Err(self.error(span, "missing vtable adapter target"));
        };
        let params = item.params();
        let Some(receiver) = params.first() else {
            return Err(self.error(span, "vtable adapter target has no receiver"));
        };
        let value_params = params
            .iter()
            .skip(1)
            .map(|param| param.passing_ty)
            .collect::<Vec<_>>();
        let function_ty = self.dynamic_trait_method_type(
            self_ty,
            &value_params,
            item.return_type(),
            item.tracks_caller(),
            span,
        )?;
        let name = nia_mangle::mangle_derived_symbol_canonical(
            self.symbol_package_identity(def_id.module_id, span)?,
            self.mangle_module_id(def_id.module_id),
            nia_mangle::stable_definition_key(def_id),
            "trait_object_adapter",
            nia_mangle::MangleSymbolKind::Adapter,
            [
                self.mangle_ty(self_ty),
                format!("ordinal:{}", self.trait_object_adapters.borrow().len()),
            ],
        )
        .map_err(Diagnostic::from)?;
        let adapter = self.add_internal_helper_function(&name, function_ty)?;
        let builder = self
            .context
            .create_builder()
            .map_err(Self::diagnostic_from_llvm_error)?;
        let entry = self.context.append_basic_block(adapter, "entry")?;
        builder.position_at_end(entry);
        let mut param_index = 0;
        let mut call_args = Vec::new();
        if let AbiReturn::IndirectOut(_) = self.classify_function_return(item.return_type()) {
            let out_ptr = adapter
                .get_nth_param(param_index)
                .ok_or_else(|| self.error(span, "missing vtable adapter out pointer"))?
                .map_err(Self::diagnostic_from_llvm_error)?;
            call_args.push(out_ptr);
            param_index += 1;
        }
        let self_ptr = adapter
            .get_nth_param(param_index)
            .ok_or_else(|| self.error(span, "missing vtable adapter self pointer"))?
            .map_err(Self::diagnostic_from_llvm_error)?
            .into_pointer_value()?;
        param_index += 1;
        let slice_ty = self.llvm_basic_type(receiver.passing_ty, receiver.span)?;
        let slice_value = builder
            .build_load(slice_ty, self_ptr, "traitobj.self")
            .map_err(|_| self.error(receiver.span, "failed to load trait object self"))?;
        call_args.push(slice_value);
        for classification in self.classify_function_params(value_params.iter().copied()) {
            match classification {
                AbiParam::Direct(_) | AbiParam::Indirect(_) => {
                    let arg = adapter
                        .get_nth_param(param_index)
                        .ok_or_else(|| self.error(span, "missing vtable adapter argument"))?
                        .map_err(Self::diagnostic_from_llvm_error)?;
                    call_args.push(arg);
                    param_index += 1;
                }
                AbiParam::Omit => {}
            }
        }
        if item.tracks_caller() {
            let caller_location = adapter
                .get_nth_param(param_index)
                .ok_or_else(|| self.error(span, "missing vtable adapter caller location"))?
                .map_err(Self::diagnostic_from_llvm_error)?;
            call_args.push(caller_location);
        }
        let call = builder
            .build_call(target, &call_args, "traitobj.call")
            .map_err(|_| self.error(span, "failed to build vtable adapter call"))?;
        match self.classify_function_return(item.return_type()) {
            AbiReturn::Direct(_) => {
                let value = call
                    .try_as_basic_value()
                    .unwrap_basic()
                    .map_err(|_| self.error(span, "vtable adapter call did not return a value"))?;
                builder
                    .build_return(Some(&value))
                    .map_err(|_| self.error(span, "failed to return vtable adapter value"))?;
            }
            AbiReturn::Void | AbiReturn::IndirectOut(_) | AbiReturn::Never => {
                builder
                    .build_return(None)
                    .map_err(|_| self.error(span, "failed to return from vtable adapter"))?;
            }
        }
        self.trait_object_adapters.borrow_mut().insert(key, adapter);
        Ok(adapter)
    }
}

/// Reports whether `section` is a Mach-O section name, `segment,section`
/// with each part 1 to 16 bytes. LLVM aborts on a malformed one, and Nia
/// accepts no section type or attributes after the two parts.
fn is_mach_o_section_name(section: &str) -> bool {
    section.split_once(',').is_some_and(|(segment, section)| {
        (1..=16).contains(&segment.len())
            && (1..=16).contains(&section.len())
            && !section.contains(',')
    })
}

/// Visibility of a symbol the backend declares or defines. Only `extern`
/// declarations and definitions carry an external ABI name; every canonical
/// `_N` symbol binds within the linked image, so it is hidden and `dso_local`
/// and a program exports exactly its `extern` functions and statics.
fn symbol_visibility(linkage: &nia_backend_ir::BackendLinkage) -> Visibility {
    match linkage {
        nia_backend_ir::BackendLinkage::Nia => Visibility::Hidden,
        nia_backend_ir::BackendLinkage::ExternImport { .. }
        | nia_backend_ir::BackendLinkage::ExternExport { .. } => Visibility::Default,
    }
}

/// Hides a compiler-generated symbol, which never has an external ABI name.
/// Keeps a compiler-generated symbol with external linkage out of the
/// image's exports. Local linkage must keep default visibility, as LLVM
/// requires; a local symbol is never exported anyway.
pub(super) fn hide_compiler_symbol(global: GlobalValue<'_>) {
    global.set_visibility(Visibility::Hidden);
}
