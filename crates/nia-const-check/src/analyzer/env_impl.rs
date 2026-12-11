use crate::{
    ConstKey, ConstValueType,
    analyzer::{
        Analyzer, ConstCallFrame, ConstFunctionInstantiationInput, ResolvedConstCallee,
        ResolvedConstCalleeSelection, ResolvedConstExprFacts,
    },
    scalar_const_generic_value,
    support::{
        cast_const_integer, cast_float_to_float, cast_float_to_integer, cast_int_to_float,
        const_string_to_char_array, enum_next_value, is_float_primitive, primitive_integer_layout,
        validate_assignment_shape,
    },
};
use nia_const_eval::{
    ConstAbiField, ConstAbiType, ConstAllocationId, ConstAllocationOrigin, ConstCommonEnv,
    ConstError, ConstPointerValue, ConstScalarType, ConstUnionValue, ConstValue, ResolvedConstEnv,
    ResolvedConstPlace, ResolvedConstPlaceBase, ResolvedConstPlaceElem,
};
use nia_const_ir::{
    ConstNameResolution, ResolvedConstBinding, ResolvedConstExpr, ResolvedConstGenericArg,
    ResolvedConstParam, ResolvedConstPatternBinding, ResolvedConstTypeArg,
};
use nia_defs::DefKind;
use nia_ids::{
    BuiltinConstValue, BuiltinFunction, GlobalDefId, InternedTyId, LayoutBuiltin, LocalId,
    ModuleId, TraitId, ValueBuiltin,
};
use nia_item_signatures::{FunctionAttribute, FunctionSignature};
use nia_local_resolve::LocalKind;
use nia_sema_ir::BuiltinAssociatedValue;
use nia_span::Span;
use nia_symbol::symbol_identity_key;
use nia_symbol::{SymbolId, SymbolMap};
use nia_ty::{IntConst, PrimitiveTy, TyKind};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

impl ConstCommonEnv for Analyzer<'_> {
    fn begin_const_eval(&mut self) {
        if !self.const_eval_budget.is_active() {
            self.const_error_origin = None;
            self.const_error_function = None;
        }
        self.const_eval_budget.begin_session();
    }

    fn observe_const_error(&mut self, error: &ConstError) {
        if self.const_error_origin.is_none() {
            self.const_error_origin = self
                .current_execution_source_path()
                .map(|path| (error.clone(), path));
            self.const_error_function = self.current_execution_function_id();
        }
    }

    fn end_const_eval(&mut self) {
        self.const_eval_budget.end_session();
    }

    fn consume_const_eval_step(&mut self, span: Span) -> Result<(), ConstError> {
        self.const_eval_budget.consume_step(span)
    }

    fn symbol_name(&self, symbol: SymbolId) -> String {
        Analyzer::symbol_name(self, symbol)
    }

    fn local_name(&self, local: LocalId) -> Option<SymbolId> {
        self.input
            .locals
            .locals
            .get(local)
            .and_then(|binding| binding.name.symbol())
    }

    fn is_enum_variant(&self, def_id: GlobalDefId) -> bool {
        self.def_kind_of(def_id) == Some(DefKind::EnumVariant)
    }

    fn enum_variant_for_associated_target(
        &mut self,
        span: Span,
        target: &nia_const_ir::ResolvedConstAssociatedTarget,
        name: SymbolId,
    ) -> Option<GlobalDefId> {
        let target_ty = self.resolved_const_associated_target_type(target, span)?;
        let TyKind::Nominal {
            def_id: enum_id, ..
        } = self.ty_kind(target_ty)?
        else {
            return None;
        };
        let signatures = self.signatures_for_module(enum_id.module_id)?;
        let variant = signatures
            .as_ref()
            .enums
            .get(&enum_id.def_id)?
            .variants
            .iter()
            .find(|variant| variant.name == name)?;
        Some(GlobalDefId {
            module_id: enum_id.module_id,
            def_id: variant.def_id,
        })
    }

    fn global_value_restriction(
        &self,
        def_id: GlobalDefId,
    ) -> Option<nia_sema::ConstValueRestriction> {
        let callable = match self.def_kind_of(def_id)? {
            DefKind::Function | DefKind::Method | DefKind::TraitMethod => true,
            DefKind::EnumVariant => {
                self.const_enum_variant_signature(def_id)
                    .is_some_and(|(_, variant)| {
                        !matches!(
                            variant.payload,
                            nia_item_signatures::EnumVariantPayloadSignature::Unit
                        )
                    })
            }
            _ => false,
        };
        callable.then_some(nia_sema::ConstValueRestriction::Callable)
    }

    fn resolve_builtin_const(
        &mut self,
        span: Span,
        builtin: BuiltinConstValue,
    ) -> Result<ConstValue, ConstError> {
        let value = match builtin {
            BuiltinConstValue::TargetArch => {
                ConstValue::String(self.input.target.arch().name().to_string())
            }
            BuiltinConstValue::TargetVendor => {
                ConstValue::String(self.input.target.vendor().to_string())
            }
            BuiltinConstValue::TargetOs => {
                ConstValue::String(self.input.target.os().name().to_string())
            }
            BuiltinConstValue::TargetEnv => ConstValue::String(self.input.target.env().to_string()),
            BuiltinConstValue::TargetEndian => {
                ConstValue::String(self.input.target.endian().name().to_string())
            }
            BuiltinConstValue::TargetPointerWidth => ConstValue::Int(IntConst::unsigned(
                u128::from(self.input.target.pointer_width()),
            )),
        };
        let _ = span;
        Ok(value)
    }

    fn resolve_builtin_value(
        &mut self,
        span: Span,
        builtin: ValueBuiltin,
    ) -> Result<ConstValue, ConstError> {
        let _ = span;
        match builtin {
            ValueBuiltin::Error => Err(ConstError {
                span,
                message: "builtin `error` must be called with a message".to_string(),
            }),
        }
    }

    fn resolve_embed(&mut self, span: Span, path: &str) -> Result<ConstValue, ConstError> {
        if path.is_empty() {
            return Err(ConstError {
                span,
                message: "builtin `embed` path cannot be empty".to_string(),
            });
        }
        let Some(source) = self.current_execution_source_path() else {
            return Err(ConstError {
                span,
                message: "builtin `embed` cannot resolve the current source path".to_string(),
            });
        };
        let (resource, bytes) = nia_source::EmbeddedResource::read_bytes(source, path);
        let resolved = resource.resolve_at(std::path::Path::new(resource.source.as_str()));
        self.embedded_resources.insert(resource);
        let bytes = bytes.map_err(|error| ConstError {
            span,
            message: format!("failed to embed `{}`: {error}", resolved.display()),
        })?;
        Ok(ConstValue::Array(
            bytes
                .into_iter()
                .map(|byte| ConstValue::Int(IntConst::unsigned(byte as u128)))
                .collect(),
        ))
    }

    fn cast_value(
        &mut self,
        span: Span,
        value: ConstValue,
        ty: InternedTyId,
    ) -> Result<ConstValue, ConstError> {
        let ty = self.substitute_ty_generics(ty);
        let Some(TyKind::Primitive(primitive)) = self.ty_kind(ty) else {
            return Ok(self.normalize_runtime_typed_const_value(value, ty));
        };
        let value = match value {
            ConstValue::Enum {
                variant,
                payload: nia_const_eval::ConstEnumPayload::Unit,
            } => ConstValue::Int(self.const_enum_variant_integer_value(span, variant)?),
            value => value,
        };
        let value = match value {
            ConstValue::Int(value) => {
                if is_float_primitive(primitive) {
                    let Some(value) = cast_int_to_float(value, primitive) else {
                        return Err(ConstError {
                            span,
                            message: format!(
                                "const cast result cannot be represented as `{}`",
                                primitive.name()
                            ),
                        });
                    };
                    ConstValue::Float(value)
                } else {
                    let Some(value) =
                        cast_const_integer(value, primitive, self.input.target.pointer_width())
                    else {
                        return Err(ConstError {
                            span,
                            message: format!(
                                "const cast result cannot be represented as `{}`",
                                primitive.name()
                            ),
                        });
                    };
                    ConstValue::Int(value)
                }
            }
            ConstValue::Float(value) => {
                if is_float_primitive(primitive) {
                    let Some(value) = cast_float_to_float(value, primitive) else {
                        return Err(ConstError {
                            span,
                            message: format!(
                                "const cast result cannot be represented as `{}`",
                                primitive.name()
                            ),
                        });
                    };
                    ConstValue::Float(value)
                } else if primitive_integer_layout(primitive, self.input.target.pointer_width())
                    .is_some()
                {
                    let Some(value) =
                        cast_float_to_integer(value, primitive, self.input.target.pointer_width())
                    else {
                        return Err(ConstError {
                            span,
                            message: format!(
                                "const cast result cannot be represented as `{}`",
                                primitive.name()
                            ),
                        });
                    };
                    ConstValue::Int(value)
                } else {
                    ConstValue::Float(value)
                }
            }
            value => value,
        };
        Ok(value)
    }

    fn reference_const_value(
        &mut self,
        span: Span,
        value: ConstValue,
        is_readonly: bool,
    ) -> Result<ConstValue, ConstError> {
        // String literals have array storage whenever their address is formed.
        let value = match value {
            ConstValue::String(value) => ConstValue::Array(const_string_to_char_array(&value)),
            value => value,
        };
        if !self
            .call_locals
            .iter()
            .any(|frame| frame.is_execution_frame)
        {
            return Ok(ConstValue::Pointer(ConstPointerValue::Frozen {
                origin: ConstAllocationOrigin::new(Some(self.current_execution_module_id()), span),
                is_readonly,
                pointee: Box::new(value),
            }));
        }
        let allocation = self.next_const_allocation_id(span)?;
        let Some(frame) = self.call_locals.last_mut() else {
            self.record_internal_error(nia_ice::Ice::new(
                "const execution frame stack became empty while allocating a temporary",
            ));
            return Err(ConstError {
                span,
                message: "cannot allocate const temporary after an internal compiler error"
                    .to_string(),
            });
        };
        Rc::make_mut(&mut frame.temporary_allocations).insert(allocation, value);
        Ok(ConstValue::Pointer(ConstPointerValue::Place {
            allocation,
            path: Vec::new(),
            is_readonly,
        }))
    }

    fn dereference_const_pointer(
        &mut self,
        span: Span,
        pointer: &ConstPointerValue,
    ) -> Result<ConstValue, ConstError> {
        match pointer {
            ConstPointerValue::Frozen { pointee, .. } => Ok((**pointee).clone()),
            ConstPointerValue::Place {
                allocation, path, ..
            } => {
                let root = self
                    .call_locals
                    .iter()
                    .rev()
                    .find_map(|frame| {
                        let local =
                            frame
                                .allocation_ids
                                .iter()
                                .find_map(|(local_id, candidate)| {
                                    (candidate == allocation)
                                        .then(|| frame.locals.get(local_id))
                                        .flatten()
                                });
                        local.or_else(|| frame.temporary_allocations.get(allocation))
                    })
                    .ok_or_else(|| ConstError {
                        span,
                        message: "const pointer refers to storage whose lifetime has ended"
                            .to_string(),
                    })?;
                nia_const_eval::read_resolved_const_place_path(span, root, path, self)
            }
        }
    }

    fn validate_const_root_result(
        &mut self,
        span: Span,
        value: &ConstValue,
    ) -> Result<(), ConstError> {
        validate_const_pointer_escape(value, &|_| false)
            .map_err(|message| ConstError { span, message })
    }

    fn validate_const_function_result(
        &mut self,
        span: Span,
        value: &ConstValue,
    ) -> Result<(), ConstError> {
        let Some(function_frame) = self.call_locals.last() else {
            return Err(ConstError {
                span,
                message: "const function frame is missing during pointer escape validation"
                    .to_string(),
            });
        };
        let owned = function_frame
            .allocation_ids
            .values()
            .copied()
            .chain(function_frame.temporary_allocations.keys().copied())
            .collect::<HashSet<_>>();
        let alive = self
            .call_locals
            .iter()
            .flat_map(|frame| {
                frame
                    .allocation_ids
                    .values()
                    .copied()
                    .chain(frame.temporary_allocations.keys().copied())
            })
            .collect::<HashSet<_>>();
        validate_const_pointer_escape(value, &|allocation| {
            alive.contains(&allocation) && !owned.contains(&allocation)
        })
        .map_err(|message| ConstError { span, message })
    }

    fn push_const_scope(&mut self, _span: Span) -> Result<(), ConstError> {
        self.call_locals.push(ConstCallFrame {
            is_execution_frame: true,
            ..ConstCallFrame::default()
        });
        Ok(())
    }

    fn pop_const_scope(&mut self) {
        self.call_locals.pop();
    }

    fn push_function_frame(&mut self, span: Span) -> Result<(), ConstError> {
        // Charge call depth before mutating either parallel stack. If the
        // budget rejects the call, the environment remains unchanged.
        self.const_eval_budget.enter_call(span)?;
        self.call_locals.push(ConstCallFrame {
            is_execution_frame: true,
            diagnostic_start: self.diagnostics.len(),
            ..ConstCallFrame::default()
        });
        self.resolved_expr_facts
            .push(ResolvedConstExprFacts::default());
        Ok(())
    }

    fn pop_function_frame(&mut self) {
        // Function locals and their expression-type cache have identical
        // lifetimes. Pop both before releasing the budget depth so an
        // imbalance fails close to the frame operation that caused it.
        if let Some(frame) = self.call_locals.pop() {
            // What executing the body found belongs to the function, and is
            // located in the file that defines it.
            if let Some(module_id) = frame.module_id
                && module_id != self.input.defs.module_id
                && let Some(path) = self
                    .input
                    .program
                    .source_path
                    .and_then(|source_path| source_path(module_id))
            {
                self.diagnostics
                    .locate_unlocated_since(frame.diagnostic_start, path.as_str());
            }
            if let Some(function_id) = frame.function_id {
                self.diagnostics
                    .file_function(frame.diagnostic_start, function_id);
            }
        }
        self.resolved_expr_facts.pop();
        self.const_eval_budget.leave_call();
    }

    fn bind_function_context(
        &mut self,
        span: Span,
        module_id: ModuleId,
        function_id: Option<GlobalDefId>,
        substitutions: Vec<(SymbolId, InternedTyId)>,
        const_substitutions: Vec<(SymbolId, nia_ty::ConstGenericArg)>,
    ) -> Result<(), ConstError> {
        let caller_location = function_id
            .filter(|function_id| self.function_tracks_caller(*function_id))
            .map(|_| {
                self.current_caller_location()
                    .map(Ok)
                    .unwrap_or_else(|| self.source_location_at(span))
            })
            .transpose()?;
        let resolved_const_substitutions = const_substitutions
            .into_iter()
            .map(|(name, arg)| {
                self.resolve_const_const_generic_arg(span, arg)
                    .map(|arg| (name, arg))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let Some(frame) = self.call_locals.last_mut() else {
            return Err(ConstError {
                span,
                message: "failed to bind const function type substitutions".to_string(),
            });
        };
        frame.module_id = Some(module_id);
        frame.function_id = function_id;
        frame.caller_location = caller_location;
        frame.type_substitutions.extend(substitutions);
        frame
            .const_substitutions
            .extend(resolved_const_substitutions);
        if let Some(function_id) = function_id {
            let return_type = self
                .function_signature(function_id)
                .map(|signature| signature.return_type)
                .map(|return_type| self.substitute_ty_generics(return_type));
            if let Some(return_type) = return_type
                && let Some(frame) = self.call_locals.last_mut()
            {
                frame.return_type = Some(return_type);
            }
        }
        Ok(())
    }
}

impl Analyzer<'_> {
    pub(super) fn implicit_readonly_address_value(
        &mut self,
        value: ConstValue,
        ty: InternedTyId,
        span: Span,
        static_initializer: bool,
    ) -> Result<ConstValue, ConstError> {
        let Some(kind) = self.ty_kind(ty) else {
            return Ok(value);
        };
        match kind {
            TyKind::Pointer {
                is_readonly: true,
                elem,
            } => {
                if matches!(value, ConstValue::Pointer(_)) {
                    return Ok(value);
                }
                let pointee = self.normalize_runtime_typed_const_value(value, elem);
                if static_initializer {
                    Ok(ConstValue::Pointer(ConstPointerValue::Frozen {
                        origin: ConstAllocationOrigin::new(
                            Some(self.current_execution_module_id()),
                            span,
                        ),
                        is_readonly: true,
                        pointee: Box::new(pointee),
                    }))
                } else {
                    self.reference_const_value(span, pointee, true)
                }
            }
            TyKind::Slice {
                is_readonly: true,
                elem,
            } => {
                if matches!(value, ConstValue::Pointer(_)) {
                    return Ok(value);
                }
                let values = match value {
                    ConstValue::Array(values) => values,
                    ConstValue::String(value) => const_string_to_char_array(&value),
                    value => return Ok(value),
                };
                let array_ty = self
                    .intern_current_ty(TyKind::Array {
                        len: nia_ty::ArrayLenTy::ConstValue(values.len() as u64),
                        elem,
                    })
                    .ok_or_else(|| ConstError {
                        span,
                        message: "failed to construct array type for implicit readonly address"
                            .to_string(),
                    })?;
                let pointee =
                    self.normalize_runtime_typed_const_value(ConstValue::Array(values), array_ty);
                if static_initializer {
                    Ok(ConstValue::Pointer(ConstPointerValue::Frozen {
                        origin: ConstAllocationOrigin::new(
                            Some(self.current_execution_module_id()),
                            span,
                        ),
                        is_readonly: true,
                        pointee: Box::new(pointee),
                    }))
                } else {
                    self.reference_const_value(span, pointee, true)
                }
            }
            _ => Ok(value),
        }
    }

    fn const_enum_variant_integer_value(
        &mut self,
        span: Span,
        variant_id: GlobalDefId,
    ) -> Result<IntConst, ConstError> {
        if variant_id.module_id == self.input.defs.module_id
            && let Some(ConstValue::Int(value)) = self.enum_values.get(&variant_id.def_id)
        {
            return Ok(*value);
        }
        let enums = if variant_id.module_id == self.input.defs.module_id {
            self.input.module.enums().to_vec()
        } else {
            let module = self
                .input
                .program
                .module
                .and_then(|query| query(variant_id.module_id))
                .ok_or_else(|| ConstError {
                    span,
                    message: "const enum module is unavailable during cast".to_string(),
                })?;
            module.enums().to_vec()
        };
        let item_enum = enums
            .into_iter()
            .find(|item_enum| {
                item_enum
                    .variants()
                    .iter()
                    .any(|variant| variant.def_id() == variant_id)
            })
            .ok_or_else(|| ConstError {
                span,
                message: "const enum variant is unavailable during cast".to_string(),
            })?;
        let mut next_value = IntConst::from_i128(0);
        for variant in item_enum.variants() {
            let value = if let Some(expr) = variant.value() {
                self.with_execution_module(variant_id.module_id, |this| {
                    nia_const_eval::eval_resolved_const_int_expr(expr, this)
                })?
            } else {
                next_value
            };
            if variant.def_id() == variant_id {
                return Ok(value);
            }
            next_value = enum_next_value(value);
        }
        Err(ConstError {
            span,
            message: "const enum variant is unavailable during cast".to_string(),
        })
    }

    fn resolved_expr_runtime_primitive(&mut self, expr: &ResolvedConstExpr) -> Option<PrimitiveTy> {
        if let nia_const_ir::ResolvedConstExprKind::ConstArgument(arg) = expr.kind() {
            return match self.ty_kind(arg.ty)? {
                TyKind::Primitive(primitive) => Some(primitive),
                _ => None,
            };
        }
        let cached = self
            .resolved_expr_facts
            .last()
            .and_then(|facts| facts.types.get(&expr.span()).copied());
        // Contextual roots prepare their operands before execution. Metadata
        // lookup must never infer a containing expression: it may be the call
        // whose generic argument is currently being evaluated.
        let ty = cached.or_else(|| self.resolved_const_expr_type(expr, None)?.runtime())?;
        let TyKind::Primitive(primitive) = self.ty_kind(ty)? else {
            return None;
        };
        Some(primitive)
    }

    fn resolved_assignment_target_primitive(
        &mut self,
        assign: &nia_const_ir::ResolvedConstAssign,
    ) -> Option<PrimitiveTy> {
        let place = assign.lhs().place_expr();
        let ty = self.resolved_const_arg_runtime_type(&place, None)?;
        match self.ty_kind(ty)? {
            TyKind::Primitive(primitive) => Some(primitive),
            _ => None,
        }
    }
}

impl Analyzer<'_> {
    pub(super) fn embedded_length(&mut self, path: &str) -> Option<u64> {
        let (resource, length) =
            nia_source::EmbeddedResource::read_length(self.current_execution_source_path()?, path);
        self.embedded_resources.insert(resource);
        length.ok()
    }
}

impl ResolvedConstEnv for Analyzer<'_> {
    type BindingType = Option<ConstValueType>;

    fn resolved_local_value(&self, local: LocalId) -> Option<&ConstValue> {
        self.active_execution_frames()
            .find_map(|frame| frame.locals.get(&local))
    }

    fn reference_resolved_place(
        &mut self,
        span: Span,
        place: &nia_const_eval::ResolvedConstPlace,
        is_readonly: bool,
    ) -> Result<ConstValue, ConstError> {
        let (allocation, mut path, source_is_readonly) = match &place.base {
            nia_const_eval::ResolvedConstPlaceBase::Local(local_id) => (
                self.call_local_allocation(*local_id)
                    .ok_or_else(|| ConstError {
                        span,
                        message: "const reference target has no live allocation".to_string(),
                    })?,
                Vec::new(),
                self.const_local_is_mutable(*local_id) != Some(true),
            ),
            nia_const_eval::ResolvedConstPlaceBase::Pointer(ConstPointerValue::Place {
                allocation,
                path,
                is_readonly,
            }) => (*allocation, path.clone(), *is_readonly),
            nia_const_eval::ResolvedConstPlaceBase::Pointer(ConstPointerValue::Frozen {
                ..
            }) => {
                if !is_readonly {
                    return Err(ConstError {
                        span,
                        message: "const mutable reference requires live writable storage"
                            .to_string(),
                    });
                }
                let value = nia_const_eval::read_resolved_const_place(span, place, self)?;
                return self.reference_const_value(span, value, true);
            }
        };
        if !is_readonly && source_is_readonly {
            return Err(ConstError {
                span,
                message: "const mutable reference requires writable storage".to_string(),
            });
        }
        path.extend_from_slice(&place.path);
        Ok(ConstValue::Pointer(ConstPointerValue::Place {
            allocation,
            path,
            is_readonly,
        }))
    }

    fn prepare_resolved_binding(
        &mut self,
        binding: &ResolvedConstBinding,
    ) -> Result<Self::BindingType, ConstError> {
        let start = self.diagnostics.len();
        let inferred = self.resolved_const_binding_type(binding);
        self.prepared(start, binding.value().span())?;
        Ok(binding
            .explicit_type()
            .map(|ty| ConstValueType::Runtime(self.substitute_ty_generics(ty)))
            .or(inferred))
    }

    fn prepare_resolved_pattern_binding(
        &mut self,
        binding: &ResolvedConstPatternBinding,
    ) -> Result<Self::BindingType, ConstError> {
        let expected = binding
            .explicit_type()
            .map(|ty| self.substitute_ty_generics(ty));
        let start = self.diagnostics.len();
        let inferred = self.resolved_const_expr_type(binding.value(), expected);
        self.prepared(start, binding.value().span())?;
        Ok(expected.map(ConstValueType::Runtime).or(inferred))
    }

    fn prepare_resolved_function_result(
        &mut self,
        expr: &ResolvedConstExpr,
    ) -> Result<(), ConstError> {
        // Block tails also pass here inside local initializers and arguments.
        // Their enclosing contextual root has already typed them; replacing
        // that context with the function return type would change arithmetic.
        if self
            .resolved_expr_facts
            .last()
            .is_some_and(|facts| facts.types.contains_key(&expr.span()))
        {
            return Ok(());
        }
        let expected = self
            .active_execution_frames()
            .find_map(|frame| frame.return_type);
        let start = self.diagnostics.len();
        let _ = self.resolved_const_expr_type(expr, expected);
        self.prepared(start, expr.span())
    }

    fn prepare_resolved_call_arguments(
        &mut self,
        span: Span,
        callee: &ResolvedConstExpr,
        generic_args: &[ResolvedConstGenericArg],
        args: &[ResolvedConstExpr],
    ) -> Result<(), ConstError> {
        if self.call_instantiations().contains_key(&span) {
            return Ok(());
        }
        let expected = self
            .resolved_expr_facts
            .last()
            .and_then(|facts| facts.types.get(&span).copied());
        let start = self.diagnostics.len();
        let _ =
            self.resolved_const_call_expr_runtime_type(span, callee, generic_args, args, expected);
        self.prepared(start, span)
    }

    fn prepare_resolved_assignment(
        &mut self,
        assign: &nia_const_ir::ResolvedConstAssign,
    ) -> Result<(), ConstError> {
        let start = self.diagnostics.len();
        self.check_resolved_const_assignment(assign.rhs().span(), assign);
        self.prepared(start, assign.rhs().span())
    }

    fn prepare_resolved_try(
        &mut self,
        span: Span,
        expr: &ResolvedConstExpr,
    ) -> Result<(), ConstError> {
        let start = self.diagnostics.len();
        if let Some(inner_ty) = self.resolved_const_arg_runtime_type(expr, None) {
            self.prepare_resolved_const_try_error_conversion(span, inner_ty);
        }
        self.prepared(start, span)
    }

    fn convert_resolved_try_error(
        &mut self,
        span: Span,
        value: ConstValue,
    ) -> Result<ConstValue, ConstError> {
        let Some(callee) = self
            .active_execution_frames()
            .find_map(|frame| frame.try_error_conversions.get(&span).cloned())
        else {
            return Ok(value);
        };
        self.eval_selected_const_method(span, callee, vec![value])
            .map(|output| output.value)
    }

    fn build_resolved_aggregate(
        &mut self,
        span: Span,
        ty: InternedTyId,
        mut fields: BTreeMap<SymbolId, ConstValue>,
    ) -> Result<ConstValue, ConstError> {
        let module_id = self.current_execution_module_id();
        self.type_context(module_id);
        // Execute the same instantiated aggregate that preparation checked.
        // This matters for omitted generic unions, whose field ABI depends
        // on arguments inferred at the current contextual root.
        let ty = self
            .resolved_expr_facts
            .last()
            .and_then(|facts| facts.types.get(&span).copied())
            .unwrap_or_else(|| self.substitute_ty_generics(ty));
        let Some((def_id, args, const_args)) = self.expected_nominal_parts(ty) else {
            return Ok(ConstValue::Struct(fields));
        };
        if self.def_kind_of(def_id) != Some(DefKind::Union) {
            return Ok(ConstValue::Struct(fields));
        }
        let signature = self.union_signature_for(def_id).ok_or_else(|| ConstError {
            span,
            message: "const union signature is unavailable".to_string(),
        })?;
        let field_tys = self
            .const_union_field_types(&signature, &args, &const_args)
            .ok_or_else(|| ConstError {
                span,
                message: "const union field types are unavailable".to_string(),
            })?;
        if fields.len() != 1 {
            return Err(ConstError {
                span,
                message: format!(
                    "const union literal requires exactly one field, got {}",
                    fields.len()
                ),
            });
        }
        let target = nia_layout::TargetDataLayout::for_target(*self.input.target);
        let mut abi_fields = BTreeMap::new();
        let mut field_layouts = Vec::with_capacity(field_tys.len());
        for (name, field_ty) in field_tys {
            let (abi, layout) = self
                .const_union_abi_type(span, field_ty, target)
                .ok_or_else(|| ConstError {
                    span,
                    message: format!(
                        "const union field `{}` requires a supported const ABI type",
                        self.symbol_name(name)
                    ),
                })?;
            abi_fields.insert(name, abi);
            field_layouts.push(layout);
        }
        let layout =
            nia_layout::union_layout_from_fields(field_layouts.iter()).ok_or_else(|| {
                ConstError {
                    span,
                    message: "const union layout size overflowed".to_string(),
                }
            })?;
        let endianness = super::const_endianness(self.input.target.endian());
        let Some((initial_field, value)) = fields.pop_first() else {
            return Err(ConstError {
                span,
                message: "const union literal requires exactly one field, got 0".to_string(),
            });
        };
        let storage_size = usize::try_from(layout.size).map_err(|_| ConstError {
            span,
            message: "const union storage size is not representable".to_string(),
        })?;
        ConstUnionValue::new(abi_fields, storage_size, initial_field, value, endianness)
            .map(ConstValue::Union)
            .map_err(|message| ConstError { span, message })
    }

    fn resolved_integer_semantics(
        &mut self,
        expr: &ResolvedConstExpr,
    ) -> Option<nia_const_eval::ConstIntegerSemantics> {
        let primitive = self.resolved_expr_runtime_primitive(expr)?;
        let (bits, signed) =
            primitive_integer_layout(primitive, self.input.target.pointer_width())?;
        Some(nia_const_eval::ConstIntegerSemantics { bits, signed })
    }

    fn resolved_float_semantics(
        &mut self,
        expr: &ResolvedConstExpr,
    ) -> Option<nia_const_eval::ConstFloatSemantics> {
        match self.resolved_expr_runtime_primitive(expr)? {
            PrimitiveTy::F32 => Some(nia_const_eval::ConstFloatSemantics::F32),
            PrimitiveTy::F64 => Some(nia_const_eval::ConstFloatSemantics::F64),
            _ => None,
        }
    }

    fn resolved_assignment_float_semantics(
        &mut self,
        assign: &nia_const_ir::ResolvedConstAssign,
    ) -> Option<nia_const_eval::ConstFloatSemantics> {
        match self.resolved_assignment_target_primitive(assign)? {
            PrimitiveTy::F32 => Some(nia_const_eval::ConstFloatSemantics::F32),
            PrimitiveTy::F64 => Some(nia_const_eval::ConstFloatSemantics::F64),
            _ => None,
        }
    }

    fn resolved_assignment_integer_semantics(
        &mut self,
        assign: &nia_const_ir::ResolvedConstAssign,
    ) -> Option<nia_const_eval::ConstIntegerSemantics> {
        let primitive = self.resolved_assignment_target_primitive(assign)?;
        let (bits, signed) =
            primitive_integer_layout(primitive, self.input.target.pointer_width())?;
        Some(nia_const_eval::ConstIntegerSemantics { bits, signed })
    }

    fn resolve_resolved_name(
        &mut self,
        span: Span,
        resolution: ConstNameResolution,
    ) -> Result<ConstValue, ConstError> {
        match resolution {
            ConstNameResolution::Local(local_id) => {
                if let Some(value) = self.call_local_value(local_id) {
                    return Ok(value);
                }
                if !self
                    .input
                    .locals
                    .locals
                    .get(local_id)
                    .is_some_and(|local| local.kind == LocalKind::ConstBinding)
                {
                    return Err(ConstError {
                        span,
                        message: "resolved const expression can only use const bindings"
                            .to_string(),
                    });
                }
                self.eval_key(ConstKey::Local(local_id), span)
                    .ok_or_else(|| ConstError {
                        span,
                        message: "failed to evaluate resolved const local".to_string(),
                    })
            }
            ConstNameResolution::Global(global_id) => {
                if self.def_kind_of(global_id) == Some(DefKind::Const) {
                    return self
                        .eval_key(ConstKey::Global(global_id), span)
                        .ok_or_else(|| ConstError {
                            span,
                            message: "failed to evaluate resolved const global".to_string(),
                        });
                }
                Err(ConstError {
                    span,
                    message: "resolved const expression can only use const bindings".to_string(),
                })
            }
            ConstNameResolution::GenericParam(name) => {
                // A substitution may itself be a layout query or computation
                // that is closed in this frame; evaluate it like any argument.
                let substitution = self
                    .active_execution_frames()
                    .find_map(|frame| frame.const_substitutions.get(&name))
                    .cloned();
                match substitution {
                    Some(arg) if !arg.contains_generic(|ty| self.type_contains_generic(ty)) => {
                        self.eval_const_generic_arg(span, &arg)
                    }
                    _ => {
                        self.open_reads += 1;
                        Err(ConstError {
                            span,
                            message: format!(
                                "const generic parameter `{}` has no value before its generic \
                                 body is instantiated",
                                self.symbol_name(name)
                            ),
                        })
                    }
                }
            }
            ConstNameResolution::BuiltinAssociatedValue(value) => {
                let BuiltinAssociatedValue::PrimitiveIntLimit { primitive, kind } = value;
                let Some(value) = kind.value(primitive, self.input.target.pointer_width()) else {
                    return Err(ConstError {
                        span,
                        message: "builtin associated value is not representable at const"
                            .to_string(),
                    });
                };
                Ok(ConstValue::Int(value))
            }
            ConstNameResolution::AssociatedConstProjection(projection) => {
                match self.resolve_associated_const_projection(&projection) {
                    Some(nia_trait_solve::AssociatedConstResolution::Const(arg))
                        if !arg.contains_generic(|ty| self.type_contains_generic(ty)) =>
                    {
                        self.eval_const_generic_arg(span, &arg)
                    }
                    Some(nia_trait_solve::AssociatedConstResolution::Const(_)) => {
                        self.open_reads += 1;
                        Err(ConstError {
                            span,
                            message: format!(
                                "associated const `{}` has no value before its generic body \
                                 is instantiated",
                                self.symbol_name(projection.name)
                            ),
                        })
                    }
                    Some(nia_trait_solve::AssociatedConstResolution::User(user)) => {
                        self.eval_user_associated_const(span, *user)
                    }
                    None => Err(ConstError {
                        span,
                        message: format!(
                            "failed to resolve associated const value `{}`",
                            self.symbol_name(projection.name)
                        ),
                    }),
                }
            }
        }
    }

    fn resolve_resolved_layout_builtin(
        &mut self,
        span: Span,
        builtin: LayoutBuiltin,
        type_arg: &ResolvedConstTypeArg,
    ) -> Result<ConstValue, ConstError> {
        let module_id = self.current_execution_module_id();
        self.type_context(module_id);
        let ty_id = self
            .type_for_module_or_none(type_arg.ty(), module_id)
            .map(|ty| self.substitute_ty_generics(ty));
        let Some(ty_id) = ty_id else {
            return Err(ConstError {
                span,
                message: format!(
                    "cannot resolve type argument for const builtin `@{}`",
                    builtin.name()
                ),
            });
        };
        if self.type_contains_generic(ty_id) {
            self.open_reads += 1;
        }
        self.resolve_layout_builtin_for_ty(span, builtin, ty_id)
    }

    fn resolve_resolved_field_offset_builtin(
        &mut self,
        span: Span,
        type_arg: &ResolvedConstTypeArg,
        field: &SymbolId,
    ) -> Result<ConstValue, ConstError> {
        let module_id = self.current_execution_module_id();
        self.type_context(module_id);
        let ty_id = self
            .type_for_module_or_none(type_arg.ty(), module_id)
            .map(|ty| self.substitute_ty_generics(ty));
        let Some(ty_id) = ty_id else {
            return Err(ConstError {
                span,
                message: "cannot resolve type argument for const builtin `offset`".to_string(),
            });
        };
        self.resolve_field_offset_builtin_for_ty(span, ty_id, field)
    }

    fn resolve_const_argument(
        &mut self,
        span: Span,
        arg: &nia_ty::ConstGenericArg,
    ) -> Result<ConstValue, ConstError> {
        self.eval_const_generic_arg(span, arg)
    }

    fn call_resolved_function(
        &mut self,
        span: Span,
        callee: &ResolvedConstExpr,
        generic_args: &[ResolvedConstGenericArg],
        arg_exprs: &[ResolvedConstExpr],
        receiver_place: Option<&nia_const_eval::ResolvedConstPlace>,
        args: Vec<ConstValue>,
    ) -> Result<ConstValue, ConstError> {
        let resolved_callee = match self.resolved_const_callee(callee) {
            ResolvedConstCalleeSelection::Unique(callee) => callee,
            ResolvedConstCalleeSelection::NoMatch => {
                if let Some((want_start, _)) =
                    self.resolved_const_range_method(callee, generic_args, arg_exprs)
                {
                    let [receiver] = args.as_slice() else {
                        return Err(ConstError {
                            span,
                            message: "const range method requires one receiver".to_string(),
                        });
                    };
                    let receiver = match receiver {
                        ConstValue::Pointer(pointer) => {
                            self.dereference_const_pointer(span, pointer)?
                        }
                        value => value.clone(),
                    };
                    return nia_const_eval::eval_const_range_bound_value(
                        span, receiver, want_start,
                    );
                }
                if let Some((mutable, _)) =
                    self.resolved_const_slice_pointer_method(callee, generic_args, arg_exprs)
                {
                    let [receiver] = args.as_slice() else {
                        return Err(ConstError {
                            span,
                            message: "const slice pointer method requires one receiver".to_string(),
                        });
                    };
                    let receiver = if matches!(receiver, ConstValue::Pointer(_)) {
                        receiver.clone()
                    } else if let Some(place) = receiver_place {
                        self.reference_resolved_place(span, place, !mutable)?
                    } else {
                        if mutable {
                            return Err(ConstError {
                                span,
                                message: "const mutable slice pointer requires a writable place"
                                    .to_string(),
                            });
                        }
                        self.reference_const_value(span, receiver.clone(), true)?
                    };
                    let ConstValue::Pointer(pointer) = &receiver else {
                        return Err(ConstError {
                            span,
                            message: "const slice pointer method requires a slice pointer"
                                .to_string(),
                        });
                    };
                    if matches!(
                        self.dereference_const_pointer(span, pointer)?,
                        ConstValue::Array(values) if values.is_empty()
                    ) {
                        return Err(ConstError {
                            span,
                            message: "const slice pointer method cannot project an empty slice"
                                .to_string(),
                        });
                    }
                    return nia_const_eval::eval_const_slice_pointer_value(span, receiver, mutable);
                }
                return Err(ConstError {
                    span,
                    message: "const expression can only call `const fun`".to_string(),
                });
            }
            ResolvedConstCalleeSelection::Ambiguous => {
                return Err(ConstError {
                    span,
                    message: "ambiguous const method call".to_string(),
                });
            }
        };
        let function_id = resolved_callee.function_id;
        let Some(signature) = self.function_signature(function_id) else {
            return Err(ConstError {
                span,
                message: "const expression can only call `const fun`".to_string(),
            });
        };
        if !signature.is_const {
            return Err(ConstError {
                span,
                message: "const expression can only call `const fun`".to_string(),
            });
        }
        let call_arg_exprs = resolved_callee
            .receiver
            .into_iter()
            .map(|receiver| *receiver)
            .chain(arg_exprs.iter().cloned())
            .collect::<Vec<_>>();
        let instantiation =
            if let Some(instantiation) = self.call_instantiations().get(&span).cloned() {
                instantiation
            } else {
                self.instantiate_resolved_function_generics(
                    span,
                    ConstFunctionInstantiationInput {
                        signature_module_id: function_id.module_id,
                        signature: &signature,
                        generic_args,
                        arg_exprs: &call_arg_exprs,
                        expected_return: None,
                        initial: resolved_callee.target_instantiation,
                    },
                )?
            };
        let return_ty = self
            .substitute_ty_into_current_module(
                function_id.module_id,
                signature.return_type,
                &instantiation.type_substitutions,
                &instantiation.const_substitutions,
            )
            .ok_or_else(|| ConstError {
                span,
                message: "cannot resolve const function return type".to_string(),
            })?;
        if let Some(value) = self.try_call_builtin_function(
            span,
            &signature,
            return_ty,
            generic_args,
            &call_arg_exprs,
            &args,
        )? {
            if builtin_function(&signature).is_some_and(|builtin| {
                matches!(
                    builtin,
                    BuiltinFunction::Splat
                        | BuiltinFunction::Extract
                        | BuiltinFunction::Insert
                        | BuiltinFunction::Bitmask
                        | BuiltinFunction::SaturatingAdd
                        | BuiltinFunction::SaturatingSub
                        | BuiltinFunction::WrappingAdd
                        | BuiltinFunction::WrappingSub
                        | BuiltinFunction::WrappingMul
                        | BuiltinFunction::TruncatingShl
                )
            }) {
                let return_ty = ConstValueType::Runtime(return_ty);
                let value = match &return_ty {
                    ConstValueType::Runtime(runtime_ty) => {
                        self.implicit_readonly_address_value(value, *runtime_ty, span, false)?
                    }
                    _ => value,
                };
                let value = self.normalize_typed_const_value(value, &return_ty);
                self.validate_typed_value(span, &value, &return_ty);
                return Ok(value);
            }
            return Ok(value);
        }
        let Some(function) = self.const_function_body(function_id) else {
            return Err(ConstError {
                span,
                message: "selected `const fun` body is unavailable during constant evaluation"
                    .to_string(),
            });
        };
        let output = nia_const_eval::eval_resolved_const_function_call(
            nia_const_eval::ResolvedConstCallInput {
                span,
                function_id,
                function_module_id: function_id.module_id,
                function: &function,
                type_substitutions: instantiation.type_substitutions.into_iter().collect(),
                const_substitutions: instantiation.const_substitutions.into_iter().collect(),
                args,
            },
            self,
        )?;
        if let Some(receiver) = output.mutable_receiver {
            let Some(receiver_place) = receiver_place else {
                return Err(ConstError {
                    span,
                    message: "mutable const receiver requires a place".to_string(),
                });
            };
            nia_const_eval::write_resolved_const_place(span, receiver_place, receiver, self)?;
        }
        let return_ty = ConstValueType::Runtime(return_ty);
        let value = match &return_ty {
            ConstValueType::Runtime(runtime_ty) => {
                self.implicit_readonly_address_value(output.value, *runtime_ty, span, false)?
            }
            _ => output.value,
        };
        let value = self.normalize_typed_const_value(value, &return_ty);
        self.validate_typed_value(span, &value, &return_ty);
        Ok(value)
    }

    fn resolved_for_iterator(
        &mut self,
        span: Span,
        iterable: &ResolvedConstExpr,
        value: ConstValue,
    ) -> Result<nia_const_eval::ResolvedConstIterator, ConstError> {
        let iterable_ty = self
            .resolved_const_expr_type(iterable, None)
            .and_then(|ty| ty.runtime())
            .ok_or_else(|| ConstError {
                span,
                message: "cannot resolve const Iterable type".to_string(),
            })?;
        if self.proves_trait_obligation(
            iterable_ty,
            TraitId::Builtin(nia_ty::BuiltinTrait::Iterator),
            Vec::new(),
        ) {
            return Ok(nia_const_eval::ResolvedConstIterator {
                ty: iterable_ty,
                value,
            });
        }
        let iterator_ty = self
            .intern_current_ty(TyKind::Projection {
                self_ty: iterable_ty,
                trait_id: TraitId::Builtin(nia_ty::BuiltinTrait::Iterable),
                trait_args: Vec::new(),
                trait_const_args: Vec::new(),
                name: nia_symbol::known::ITER,
            })
            .map(|ty| self.normalize_projection(ty))
            .ok_or_else(|| ConstError {
                span,
                message: "cannot resolve const Iterable::Iter type".to_string(),
            })?;
        let callee = self
            .resolved_const_builtin_trait_method(
                span,
                iterable_ty,
                nia_ty::BuiltinTrait::Iterable,
                nia_symbol::known::ITER_METHOD,
            )
            .ok_or_else(|| ConstError {
                span,
                message: "const Iterable::iter requires a const trait implementation".to_string(),
            })?;
        let output = self.eval_selected_const_method(span, callee, vec![value])?;
        Ok(nia_const_eval::ResolvedConstIterator {
            ty: iterator_ty,
            value: output.value,
        })
    }

    fn resolved_iterator_next(
        &mut self,
        span: Span,
        iterator: nia_const_eval::ResolvedConstIterator,
    ) -> Result<(nia_const_eval::ResolvedConstIterator, ConstValue), ConstError> {
        let callee = self
            .resolved_const_builtin_trait_method(
                span,
                iterator.ty,
                nia_ty::BuiltinTrait::Iterator,
                nia_symbol::known::NEXT,
            )
            .ok_or_else(|| ConstError {
                span,
                message: "const Iterator::next requires a const trait implementation".to_string(),
            })?;
        let output = self.eval_selected_const_method(span, callee, vec![iterator.value])?;
        let value = output.mutable_receiver.ok_or_else(|| ConstError {
            span,
            message: "const Iterator::next must use a mutable receiver".to_string(),
        })?;
        Ok((
            nia_const_eval::ResolvedConstIterator {
                ty: iterator.ty,
                value,
            },
            output.value,
        ))
    }

    fn bind_resolved_function_param(
        &mut self,
        span: Span,
        param: &ResolvedConstParam,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        let receiver = param.receiver();
        let target_ty = receiver
            .and_then(|_| {
                let function_id = self.current_execution_function_id()?;
                self.extension_method_target_ty(function_id)
            })
            .map(|ty| self.substitute_ty_generics(ty));
        // A receiver value that is a pointer is the address of the target,
        // unless the target is itself a pointer type.
        let addresses_target = matches!(value, ConstValue::Pointer(_))
            && target_ty.is_some_and(|ty| {
                !matches!(
                    self.ty_kind(ty),
                    Some(TyKind::Pointer { .. } | TyKind::VolatilePointer { .. })
                )
            });
        match receiver {
            Some(nia_ids::ReceiverKind::RefReadOnly) => {
                // `&self` is a read-only pointer, as at runtime. Without a
                // writer, a pointer to a copy cannot be told apart from a
                // pointer to the caller's value.
                let pointer = match value {
                    ConstValue::Pointer(mut pointer) if addresses_target => {
                        pointer.restrict_readonly(true);
                        ConstValue::Pointer(pointer)
                    }
                    value => self.reference_const_value(span, value, true)?,
                };
                let ty = target_ty
                    .and_then(|elem| {
                        self.intern_current_ty(TyKind::Pointer {
                            is_readonly: true,
                            elem,
                        })
                    })
                    .map(ConstValueType::Runtime);
                return self.bind_local_value(span, param.local_id(), false, pointer, ty);
            }
            Some(nia_ids::ReceiverKind::Value) if addresses_target => {
                let ConstValue::Pointer(pointer) = &value else {
                    unreachable!("addresses_target requires a pointer value");
                };
                let value = self.dereference_const_pointer(span, pointer)?;
                let ty = target_ty.map(ConstValueType::Runtime);
                return self.bind_local_value(span, param.local_id(), true, value, ty);
            }
            _ => {}
        }
        let declared_ty = param
            .ty()
            .filter(|ty| !matches!(self.ty_kind(*ty), Some(TyKind::Error)))
            .or(target_ty);
        let ty = declared_ty.map(|ty| ConstValueType::Runtime(self.substitute_ty_generics(ty)));
        self.bind_local_value(
            span,
            param.local_id(),
            // Value parameters own writable local storage, just as runtime
            // parameters do.
            true,
            value,
            ty,
        )
    }

    fn bind_resolved_function_local(
        &mut self,
        span: Span,
        binding: &ResolvedConstBinding,
        ty: Self::BindingType,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        self.bind_local_value(span, binding.local_id(), binding.is_mutable(), value, ty)
    }

    fn bind_resolved_pattern_local(
        &mut self,
        span: Span,
        _name: &SymbolId,
        local_id: LocalId,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        let ty = self
            .find_local_binding_type(local_id)
            .map(|ty| ConstValueType::Runtime(self.substitute_ty_generics(ty)));
        self.bind_local_value(span, local_id, false, value, ty)
    }

    fn bind_resolved_function_pattern_local(
        &mut self,
        span: Span,
        binding: &ResolvedConstPatternBinding,
        prepared: &Self::BindingType,
        _name: &SymbolId,
        local_id: LocalId,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        let ty = prepared
            .as_ref()
            .and_then(ConstValueType::runtime)
            .and_then(|target_ty| {
                self.resolved_pattern_binding_type(binding.pattern(), target_ty, local_id)
            })
            .map(ConstValueType::Runtime);
        self.bind_local_value(span, local_id, binding.is_mutable(), value, ty)
    }

    fn assign_resolved_pointer(
        &mut self,
        span: Span,
        pointer: &ConstPointerValue,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        let ConstPointerValue::Place {
            allocation,
            path,
            is_readonly,
        } = pointer
        else {
            return Err(ConstError {
                span,
                message: "const pointer assignment requires live writable storage".to_string(),
            });
        };
        if *is_readonly {
            return Err(ConstError {
                span,
                message: "const assignment target is not assignable: pointer is read-only"
                    .to_string(),
            });
        }
        let (frame_index, local_id) = self
            .call_locals
            .iter()
            .enumerate()
            .rev()
            .find_map(|(frame_index, frame)| {
                if let Some(local_id) =
                    frame
                        .allocation_ids
                        .iter()
                        .find_map(|(local_id, candidate)| {
                            (candidate == allocation).then_some(*local_id)
                        })
                {
                    Some((frame_index, Some(local_id)))
                } else {
                    frame
                        .temporary_allocations
                        .contains_key(allocation)
                        .then_some((frame_index, None))
                }
            })
            .ok_or_else(|| ConstError {
                span,
                message: "const pointer refers to storage whose lifetime has ended".to_string(),
            })?;
        let frame = &self.call_locals[frame_index];
        let root = if let Some(local_id) = local_id {
            if !frame.mutable_locals.contains(&local_id) {
                return Err(ConstError {
                    span,
                    message: "const pointer assignment requires writable storage".to_string(),
                });
            }
            frame.locals[&local_id].clone()
        } else {
            frame.temporary_allocations[allocation].clone()
        };
        let value = nia_const_eval::write_resolved_const_place_path(span, root, path, value, self)?;
        if let Some(local_id) = local_id {
            let ty = self.call_locals[frame_index]
                .local_types
                .get(&local_id)
                .cloned();
            let value = if let Some(ty) = ty {
                let value = self.normalize_typed_const_value(value, &ty);
                self.validate_typed_value(span, &value, &ty);
                value
            } else {
                value
            };
            Rc::make_mut(&mut self.call_locals[frame_index].locals).insert(local_id, value);
        } else {
            Rc::make_mut(&mut self.call_locals[frame_index].temporary_allocations)
                .insert(*allocation, value);
        }
        Ok(())
    }

    fn assign_resolved_place_local(
        &mut self,
        span: Span,
        local_id: LocalId,
        name: Option<SymbolId>,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        self.assign_local_value(span, local_id, name.as_ref(), value)
    }

    fn write_resolved_place(
        &mut self,
        span: Span,
        place: &ResolvedConstPlace,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        let Some((frame, local, element_ty, previous)) = self.local_array_element(place) else {
            return nia_const_eval::write_resolved_const_place(span, place, value, self);
        };
        let ty = ConstValueType::Runtime(element_ty);
        let value = self.normalize_typed_const_value(value, &ty);
        self.validate_typed_value(span, &value, &ty);
        let resolver = self.input.symbols.resolver();
        validate_assignment_shape(&mut self.diagnostics, span, &value, &previous, &|name| {
            resolver.display(name).to_string()
        });
        let root = Rc::make_mut(&mut self.call_locals[frame].locals)
            .get_mut(&local)
            .unwrap();
        *indexed_value_mut(root, &place.path).expect("validated array projection") = value;
        Ok(())
    }
}

fn indexed_value_mut<'a>(
    mut value: &'a mut ConstValue,
    path: &[ResolvedConstPlaceElem],
) -> Option<&'a mut ConstValue> {
    for projection in path {
        let (ConstValue::Array(values), ResolvedConstPlaceElem::Index(index)) = (value, projection)
        else {
            return None;
        };
        value = values.get_mut(*index)?;
    }
    Some(value)
}

fn const_union_scalar_type(primitive: PrimitiveTy, pointer_width: u32) -> Option<ConstScalarType> {
    match primitive {
        PrimitiveTy::F32 => Some(ConstScalarType::Float32),
        PrimitiveTy::F64 => Some(ConstScalarType::Float64),
        PrimitiveTy::Bool => Some(ConstScalarType::Bool),
        PrimitiveTy::Char => Some(ConstScalarType::Char),
        PrimitiveTy::Never => None,
        primitive => primitive_integer_layout(primitive, pointer_width)
            .map(|(bits, signed)| ConstScalarType::Integer { bits, signed }),
    }
}

impl Analyzer<'_> {
    pub(super) fn const_union_abi_type(
        &mut self,
        span: Span,
        ty: InternedTyId,
        target: nia_layout::TargetDataLayout,
    ) -> Option<(ConstAbiType, nia_layout::TypeLayout)> {
        let ty = self.substitute_ty_generics(ty);
        let ty = self.normalized_ty(ty);
        match self.active_ty_kind(ty) {
            TyKind::Primitive(primitive) => {
                let scalar = const_union_scalar_type(primitive, self.input.target.pointer_width())?;
                Some((
                    ConstAbiType::Scalar(scalar),
                    nia_layout::primitive_layout(primitive, target),
                ))
            }
            TyKind::Pointer { elem, .. } => {
                let size = usize::try_from(target.pointer_size).ok()?;
                Some((
                    ConstAbiType::Pointer {
                        size,
                        pointee: elem,
                    },
                    nia_layout::TypeLayout {
                        size: target.pointer_size,
                        align: target.pointer_align,
                    },
                ))
            }
            TyKind::Array { len, elem } => {
                let len = match len {
                    nia_ty::ArrayLenTy::Builtin { builtin, ty } => {
                        let ty = self.substitute_ty_generics(ty);
                        let ConstValue::Int(value) =
                            self.resolve_layout_builtin_for_ty(span, builtin, ty).ok()?
                        else {
                            return None;
                        };
                        u64::try_from(value.bits()).ok()?
                    }
                    len => self.array_len_const_value(len)?,
                };
                let value_len = usize::try_from(len).ok()?;
                let (element, element_layout) = self.const_union_abi_type(span, elem, target)?;
                let layout = nia_layout::array_layout(&element_layout, len)?;
                let _ = element.byte_len()?.checked_mul(value_len)?;
                Some((
                    ConstAbiType::Array {
                        element: Box::new(element),
                        len: value_len,
                    },
                    layout,
                ))
            }
            TyKind::Vector { elem, lanes } => {
                let lane = const_union_scalar_type(elem, self.input.target.pointer_width())?;
                if lane == ConstScalarType::Char {
                    return None;
                }
                let layout = nia_layout::vector_layout(elem, lanes, target)?;
                Some((
                    ConstAbiType::Vector {
                        lane,
                        lanes: usize::try_from(lanes).ok()?,
                        size: usize::try_from(layout.size).ok()?,
                    },
                    layout,
                ))
            }
            TyKind::Nominal {
                def_id,
                args,
                const_args,
            } if self.def_kind_of(def_id) == Some(DefKind::Struct) => {
                let signature = self.struct_signature_for(def_id)?;
                let field_tys = self.const_struct_field_types(&signature, &args, &const_args)?;
                let struct_layout =
                    self.const_struct_instance_layout(ty, def_id, &args, &const_args, target)?;
                let size = usize::try_from(struct_layout.layout.size).ok()?;
                let mut fields = Vec::with_capacity(signature.fields.len());
                for field in &signature.fields {
                    let field_ty = field_tys.get(&field.name).copied()?;
                    let (abi, abi_layout) = self.const_union_abi_type(span, field_ty, target)?;
                    let field_layout = struct_layout
                        .fields
                        .iter()
                        .find(|layout| layout.def_id == field.def_id)?;
                    if field_layout.layout != abi_layout {
                        return None;
                    }
                    fields.push(ConstAbiField {
                        name: field.name,
                        offset: usize::try_from(field_layout.offset).ok()?,
                        ty: abi,
                    });
                }
                Some((ConstAbiType::Struct { fields, size }, struct_layout.layout))
            }
            TyKind::Nominal {
                def_id,
                args,
                const_args,
            } if self.def_kind_of(def_id) == Some(DefKind::Union) => {
                let signature = self.union_signature_for(def_id)?;
                let field_tys = self.const_union_field_types(&signature, &args, &const_args)?;
                let mut fields = BTreeMap::new();
                let mut field_layouts = Vec::with_capacity(signature.fields.len());
                for field in &signature.fields {
                    let field_ty = field_tys.get(&field.name).copied()?;
                    let (abi, layout) = self.const_union_abi_type(span, field_ty, target)?;
                    fields.insert(field.name, abi);
                    field_layouts.push(layout);
                }
                let layout = nia_layout::union_layout_from_fields(field_layouts.iter())?;
                let size = usize::try_from(layout.size).ok()?;
                Some((ConstAbiType::Union { fields, size }, layout))
            }
            _ => None,
        }
    }

    fn const_struct_instance_layout(
        &mut self,
        ty: InternedTyId,
        def_id: GlobalDefId,
        args: &[InternedTyId],
        const_args: &[nia_ty::ConstGenericArg],
        target: nia_layout::TargetDataLayout,
    ) -> Option<nia_layout::StructLayout> {
        let module_id = self.current_execution_module_id();
        let array_lengths = self.program_array_lengths_for_layout(ty);
        let defs = self.global_defs(module_id)?;
        let signatures = self.signatures_for_module(module_id)?;
        let normalization = self.type_normalization_for_module(module_id)?;
        let array_length =
            |id| crate::array_length_value(&array_lengths, &self.failed_const_exprs, &id);
        let layout_query = |module_id| self.compute_program_layout(module_id, &array_lengths);
        let program_struct = |def_id| {
            self.struct_signature_for(def_id)
                .map(|signature| nia_item_signatures::ProgramStructSignature { signature })
        };
        self.recover_internal(
            nia_layout::compute_struct_instance_layout_with_program_context(
                &nia_layout::LayoutComputationInput {
                    type_store: self.input.type_store,
                    defs: defs.as_ref(),
                    signatures: signatures.as_ref(),
                    root_types: &[],
                    normalized: &normalization.as_ref().normalized,
                    array_lengths: &array_length,
                    target,
                    program: nia_layout::ProgramLayoutContext {
                        symbols: Some(self.input.symbols),
                        layouts: Some(&layout_query),
                        array_lengths: Some(&array_length),
                        struct_: Some(&program_struct),
                        ..Default::default()
                    },
                },
                nia_layout::InstanceLayoutRequest {
                    def_id,
                    args,
                    const_args,
                },
            ),
        )
        .flatten()
    }

    fn eval_selected_const_method(
        &mut self,
        span: Span,
        callee: ResolvedConstCallee,
        args: Vec<ConstValue>,
    ) -> Result<nia_const_eval::ResolvedConstCallOutput, ConstError> {
        let function_id = callee.function_id;
        let signature = self
            .function_signature(function_id)
            .ok_or_else(|| ConstError {
                span,
                message: "selected const trait method signature is unavailable".to_string(),
            })?;
        let function = self
            .const_function_body(function_id)
            .ok_or_else(|| ConstError {
                span,
                message: "selected const trait method body is unavailable".to_string(),
            })?;
        let type_substitutions = callee.target_instantiation.type_substitutions;
        let const_substitutions = callee.target_instantiation.const_substitutions;
        self.validate_const_call_where_predicates(
            span,
            function_id.module_id,
            &signature.where_predicates,
            &type_substitutions,
            &const_substitutions,
        )?;
        let mut output = nia_const_eval::eval_resolved_const_function_call(
            nia_const_eval::ResolvedConstCallInput {
                span,
                function_id,
                function_module_id: function_id.module_id,
                function: &function,
                type_substitutions: type_substitutions.clone().into_iter().collect(),
                const_substitutions: const_substitutions.clone().into_iter().collect(),
                args,
            },
            self,
        )?;
        let return_ty = self
            .substitute_ty_into_current_module(
                function_id.module_id,
                signature.return_type,
                &type_substitutions,
                &const_substitutions,
            )
            .ok_or_else(|| ConstError {
                span,
                message: "cannot resolve const trait method return type".to_string(),
            })?;
        let return_ty = ConstValueType::Runtime(return_ty);
        output.value = match &return_ty {
            ConstValueType::Runtime(runtime_ty) => {
                self.implicit_readonly_address_value(output.value, *runtime_ty, span, false)?
            }
            _ => output.value,
        };
        output.value = self.normalize_typed_const_value(output.value, &return_ty);
        self.validate_typed_value(span, &output.value, &return_ty);
        Ok(output)
    }
}

impl Analyzer<'_> {
    pub(crate) fn eval_user_associated_const(
        &mut self,
        span: Span,
        user: nia_trait_solve::UserAssociatedConst,
    ) -> Result<ConstValue, ConstError> {
        let key = ConstKey::Global(user.def_id);
        if !self.active.insert(key) {
            return Err(ConstError {
                span,
                message: "cyclic const dependency".to_string(),
            });
        }
        let Some(expr) = self.initializer_for_key(key) else {
            self.active.remove(&key);
            return Err(ConstError {
                span,
                message: "associated const value has no initializer".to_string(),
            });
        };
        self.type_context(user.impl_module_id);
        let type_substitutions = user.substitutions.into_iter().collect::<SymbolMap<_>>();
        let const_substitutions = user
            .const_substitutions
            .into_iter()
            .collect::<SymbolMap<_>>();
        let impl_where_predicates = self
            .trait_impls_for_solver_module(user.impl_module_id)
            .into_iter()
            .find(|signature| {
                signature.module_id == user.impl_module_id
                    && signature
                        .associated_values
                        .iter()
                        .any(|value| value.def_id == user.def_id.def_id)
            })
            .map(|signature| signature.where_predicates)
            .unwrap_or_default();
        let trait_goals = self.trait_goals_from_where_predicates(
            &impl_where_predicates,
            &type_substitutions,
            &const_substitutions,
        );
        let frame = ConstCallFrame {
            module_id: Some(user.impl_module_id),
            function_id: None,
            type_substitutions,
            const_substitutions,
            trait_goals,
            ..ConstCallFrame::default()
        };
        self.call_locals.push(frame);
        let result = self.with_execution_module(user.impl_module_id, |this| {
            let expected_ty = this
                .explicit_type_for_key(key)
                .map(|ty| this.substitute_ty_generics(ty));
            let expected = expected_ty.map(ConstValueType::Runtime);
            this.resolved_expr_facts
                .push(ResolvedConstExprFacts::default());
            let _ = this.resolved_const_expr_type(&expr, expected_ty);
            let evaluated = nia_const_eval::eval_resolved_const_expr(&expr, this);
            this.resolved_expr_facts.pop();
            let value = evaluated?;
            let value = if let Some(expected) = expected {
                let value = match &expected {
                    ConstValueType::Runtime(runtime_ty) => {
                        this.implicit_readonly_address_value(value, *runtime_ty, span, false)?
                    }
                    _ => value,
                };
                let value = this.normalize_typed_const_value(value, &expected);
                this.validate_typed_value(span, &value, &expected);
                value
            } else {
                value
            };
            Ok(value)
        });
        self.call_locals.pop();
        self.active.remove(&key);
        result
    }

    fn resolve_const_const_generic_arg(
        &mut self,
        span: Span,
        arg: nia_ty::ConstGenericArg,
    ) -> Result<nia_ty::ConstGenericArg, ConstError> {
        let (types, consts) = self.current_execution_substitutions();
        let mut arg = self.substitute_const_generic_arg_from_maps(arg, &types, &consts);
        let value = self.eval_const_generic_arg(span, &arg)?;
        arg.value = scalar_const_generic_value(
            value,
            arg.ty,
            self.input.type_store,
            self.input.target.pointer_width(),
        )
        .map_err(|message| ConstError { span, message })?;
        Ok(arg)
    }
}

impl Analyzer<'_> {
    fn try_call_builtin_function(
        &mut self,
        span: Span,
        signature: &FunctionSignature,
        return_ty: InternedTyId,
        generic_args: &[ResolvedConstGenericArg],
        _arg_exprs: &[ResolvedConstExpr],
        args: &[ConstValue],
    ) -> Result<Option<ConstValue>, ConstError> {
        let Some(builtin) = builtin_function(signature) else {
            return Ok(None);
        };
        let type_args = generic_args
            .iter()
            .map(|arg| match arg {
                ResolvedConstGenericArg::Infer(span) => Err(ConstError {
                    span: *span,
                    message: format!(
                        "builtin `{}` generic argument could not be inferred",
                        builtin.name()
                    ),
                }),
                ResolvedConstGenericArg::Type(arg) => Ok(arg),
                ResolvedConstGenericArg::Const(expr) => Err(ConstError {
                    span: expr.span(),
                    message: format!(
                        "builtin `{}` expects type generic arguments",
                        builtin.name()
                    ),
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        match builtin {
            BuiltinFunction::CallerLocation => {
                if !type_args.is_empty() || !args.is_empty() {
                    return Err(ConstError {
                        span,
                        message: "builtin `callerLocation` does not take arguments".to_string(),
                    });
                }
                let location = self
                    .current_caller_location()
                    .map(Ok)
                    .unwrap_or_else(|| self.source_location_at(span))?;
                self.const_source_location_value(span, location).map(Some)
            }
            BuiltinFunction::CurrentPackage => {
                if !type_args.is_empty() || !args.is_empty() {
                    return Err(ConstError {
                        span,
                        message: "builtin `currentPackage` does not take arguments".to_string(),
                    });
                }
                let module_id = self.current_execution_module_id();
                let (namespace, name, version) = self
                    .input
                    .program
                    .package_for_module
                    .and_then(|f| f(module_id))
                    .ok_or_else(|| ConstError {
                        span,
                        message:
                            "package identity is unavailable while evaluating `currentPackage`"
                                .to_string(),
                    })?;
                self.const_package_value(span, &namespace, &name, &version)
                    .map(Some)
            }
            BuiltinFunction::ConstError => {
                if !type_args.is_empty() || args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `error` expects exactly one message argument".to_string(),
                    });
                }
                let Some(message) = self.resolve_const_string_message(span, &args[0])? else {
                    return Err(ConstError {
                        span,
                        message: "builtin `error` requires a const string message".to_string(),
                    });
                };
                Err(ConstError { span, message })
            }
            BuiltinFunction::Embed => {
                if !type_args.is_empty() || args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `embed` expects exactly one path argument".to_string(),
                    });
                }
                let Some(path) = self.resolve_const_string_message(span, &args[0])? else {
                    return Err(ConstError {
                        span,
                        message: "builtin `embed` requires a const string path".to_string(),
                    });
                };
                self.resolve_embed(span, &path).map(Some)
            }
            BuiltinFunction::SizeOf => {
                if !args.is_empty() || type_args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: format!(
                            "builtin `{}` expects exactly one type argument and no value arguments",
                            builtin.name()
                        ),
                    });
                }
                self.resolve_resolved_layout_builtin(span, LayoutBuiltin::Size, type_args[0])
                    .map(Some)
            }
            BuiltinFunction::AlignOf => {
                if !args.is_empty() || type_args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: format!(
                            "builtin `{}` expects exactly one type argument and no value arguments",
                            builtin.name()
                        ),
                    });
                }
                self.resolve_resolved_layout_builtin(span, LayoutBuiltin::Align, type_args[0])
                    .map(Some)
            }
            BuiltinFunction::Offset => {
                if type_args.len() != 1 || args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `offset` expects one type argument and one field name"
                            .to_string(),
                    });
                }
                let Some(field) = self.const_string_symbol(span, &args[0])? else {
                    return Err(ConstError {
                        span,
                        message: "builtin `offset` requires a const string field name".to_string(),
                    });
                };
                self.resolve_resolved_field_offset_builtin(span, type_args[0], &field)
                    .map(Some)
            }
            BuiltinFunction::CharFromU32 => {
                if !type_args.is_empty() || args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `charFromU32` expects exactly one value argument"
                            .to_string(),
                    });
                }
                let ConstValue::Int(value) = args[0] else {
                    return Err(ConstError {
                        span,
                        message: "builtin `charFromU32` requires a u32 value".to_string(),
                    });
                };
                let scalar = u32::try_from(value.bits()).ok().and_then(char::from_u32);
                Ok(Some(ConstValue::Optional(scalar.map(|value| {
                    Box::new(ConstValue::Int(nia_ty::IntConst::unsigned(
                        value as u32 as u128,
                    )))
                }))))
            }
            BuiltinFunction::Splat => {
                if args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `splat` expects exactly one lane value".to_string(),
                    });
                }
                let TyKind::Vector { lanes, .. } = self.active_ty_kind(return_ty) else {
                    return Err(ConstError {
                        span,
                        message: "builtin `splat` requires a concrete vector return type"
                            .to_string(),
                    });
                };
                let lane_count = usize::try_from(lanes).map_err(|_| ConstError {
                    span,
                    message: "builtin `splat` lane count is too large for the host".to_string(),
                })?;
                Ok(Some(ConstValue::Vector(vec![args[0].clone(); lane_count])))
            }
            BuiltinFunction::Extract => {
                if args.len() != 2 {
                    return Err(ConstError {
                        span,
                        message: "builtin `extract` expects a vector and lane index".to_string(),
                    });
                }
                let ConstValue::Vector(values) = &args[0] else {
                    return Err(ConstError {
                        span,
                        message: "builtin `extract` requires a vector value".to_string(),
                    });
                };
                let index = const_vector_index(span, &args[1], "extract")?;
                values
                    .get(index)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| ConstError {
                        span,
                        message: format!(
                            "builtin `extract` lane index {index} is out of range for {} lanes",
                            values.len()
                        ),
                    })
            }
            BuiltinFunction::Insert => {
                if args.len() != 3 {
                    return Err(ConstError {
                        span,
                        message: "builtin `insert` expects a vector, lane index, and lane value"
                            .to_string(),
                    });
                }
                let ConstValue::Vector(mut values) = args[0].clone() else {
                    return Err(ConstError {
                        span,
                        message: "builtin `insert` requires a vector value".to_string(),
                    });
                };
                let index = const_vector_index(span, &args[1], "insert")?;
                let lane_count = values.len();
                let Some(lane) = values.get_mut(index) else {
                    return Err(ConstError {
                        span,
                        message: format!(
                            "builtin `insert` lane index {index} is out of range for {lane_count} lanes"
                        ),
                    });
                };
                *lane = args[2].clone();
                Ok(Some(ConstValue::Vector(values)))
            }
            BuiltinFunction::Bitmask => {
                if args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `bitmask` expects exactly one mask vector".to_string(),
                    });
                }
                let ConstValue::Vector(values) = &args[0] else {
                    return Err(ConstError {
                        span,
                        message: "builtin `bitmask` requires a mask vector".to_string(),
                    });
                };
                if values.len() > 128 {
                    return Err(ConstError {
                        span,
                        message: "builtin `bitmask` supports at most 128 mask lanes".to_string(),
                    });
                }
                let mut mask = 0u128;
                for (index, value) in values.iter().enumerate() {
                    let ConstValue::Bool(value) = value else {
                        return Err(ConstError {
                            span,
                            message: "builtin `bitmask` requires boolean mask lanes".to_string(),
                        });
                    };
                    if *value {
                        mask |= 1u128 << index;
                    }
                }
                Ok(Some(ConstValue::Int(nia_ty::IntConst::unsigned(mask))))
            }
            BuiltinFunction::Ctz | BuiltinFunction::Clz | BuiltinFunction::Popcount => {
                let Some(bit_intrinsic) = BitIntrinsic::from_builtin(builtin) else {
                    self.record_internal_error(nia_ice::Ice::new(
                        "non-bit builtin reached const bit intrinsic evaluation",
                    ));
                    return Err(ConstError {
                        span,
                        message: "cannot evaluate bit intrinsic after an internal compiler error"
                            .to_string(),
                    });
                };
                let TyKind::Primitive(primitive) = self.active_ty_kind(return_ty) else {
                    return Err(ConstError {
                        span,
                        message: format!(
                            "builtin `{}` requires an integer primitive return type",
                            builtin.name()
                        ),
                    });
                };
                eval_bit_intrinsic_const(
                    span,
                    bit_intrinsic,
                    primitive,
                    type_args.as_slice(),
                    args,
                    self.input.target.pointer_width(),
                )
                .map(Some)
            }
            BuiltinFunction::Lookup16 => {
                let [ConstValue::Vector(table), ConstValue::Vector(indices)] = args else {
                    return Err(ConstError {
                        span,
                        message: "builtin `lookup16` expects a table and indices".to_string(),
                    });
                };
                indices
                    .iter()
                    .map(|index| {
                        let ConstValue::Int(index) = index else {
                            return Err(ConstError {
                                span,
                                message: "builtin `lookup16` requires byte indices".to_string(),
                            });
                        };
                        Ok(usize::try_from(index.bits())
                            .ok()
                            .and_then(|index| table.get(index).cloned())
                            .unwrap_or(ConstValue::Int(IntConst::unsigned(0))))
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map(|lanes| Some(ConstValue::Vector(lanes)))
            }
            BuiltinFunction::Shuffle => {
                let [
                    ConstValue::Vector(first),
                    ConstValue::Vector(second),
                    indices,
                ] = args
                else {
                    return Err(ConstError {
                        span,
                        message: "builtin `shuffle` expects two vectors and lane indices"
                            .to_string(),
                    });
                };
                let ConstValue::Array(indices) = indices else {
                    return Err(ConstError {
                        span,
                        message: "builtin `shuffle` requires an array of lane indices".to_string(),
                    });
                };
                indices
                    .iter()
                    .map(|index| {
                        let index = const_vector_index(span, index, "shuffle")?;
                        first
                            .iter()
                            .chain(second)
                            .nth(index)
                            .cloned()
                            .ok_or_else(|| ConstError {
                                span,
                                message: format!(
                                    "builtin `shuffle` lane index {index} is out of range"
                                ),
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map(|lanes| Some(ConstValue::Vector(lanes)))
            }
            BuiltinFunction::SaturatingAdd
            | BuiltinFunction::SaturatingSub
            | BuiltinFunction::WrappingAdd
            | BuiltinFunction::WrappingSub
            | BuiltinFunction::WrappingMul
            | BuiltinFunction::TruncatingShl => {
                let name = builtin.name();
                let Some(op) = LanewiseIntOp::of(builtin) else {
                    return Err(ConstError {
                        span,
                        message: format!("builtin `{name}` is not an integer builtin"),
                    });
                };
                let pointer_width = self.input.target.pointer_width();
                let [lhs, rhs] = args else {
                    return Err(ConstError {
                        span,
                        message: format!("builtin `{name}` expects exactly two operands"),
                    });
                };
                match self.active_ty_kind(return_ty) {
                    TyKind::Primitive(primitive) => {
                        lanewise_int_const_value(span, name, op, primitive, lhs, rhs, pointer_width)
                            .map(Some)
                    }
                    TyKind::Vector { elem, .. } => {
                        let (ConstValue::Vector(lhs), ConstValue::Vector(rhs)) = (lhs, rhs) else {
                            return Err(ConstError {
                                span,
                                message: format!("builtin `{name}` requires vector operands"),
                            });
                        };
                        if lhs.len() != rhs.len() {
                            return Err(ConstError {
                                span,
                                message: format!(
                                    "builtin `{name}` operands have different lane counts"
                                ),
                            });
                        }
                        lhs.iter()
                            .zip(rhs)
                            .map(|(lhs, rhs)| {
                                lanewise_int_const_value(
                                    span,
                                    name,
                                    op,
                                    elem,
                                    lhs,
                                    rhs,
                                    pointer_width,
                                )
                            })
                            .collect::<Result<Vec<_>, _>>()
                            .map(|lanes| Some(ConstValue::Vector(lanes)))
                    }
                    _ => Err(ConstError {
                        span,
                        message: format!(
                            "builtin `{name}` requires an integer or integer vector result type"
                        ),
                    }),
                }
            }
            BuiltinFunction::SliceLen => {
                if type_args.len() > 1 || args.len() != 1 {
                    return Err(ConstError {
                        span,
                        message: "builtin `sliceLen` expects exactly one value argument"
                            .to_string(),
                    });
                }
                let mut value = args[0].clone();
                loop {
                    value = match value {
                        ConstValue::Pointer(pointer) => {
                            self.dereference_const_pointer(span, &pointer)?
                        }
                        ConstValue::Array(values) => {
                            break Ok(Some(ConstValue::Int(nia_ty::IntConst::unsigned(
                                u128::try_from(values.len()).map_err(|_| ConstError {
                                    span,
                                    message: "const slice length is too large".to_string(),
                                })?,
                            ))));
                        }
                        _ => {
                            break Err(ConstError {
                                span,
                                message: "builtin `sliceLen` requires a slice pointer".to_string(),
                            });
                        }
                    };
                }
            }
            _ => Err(ConstError {
                span,
                message: format!(
                    "builtin `{}` is not supported in const function-call form",
                    builtin.name()
                ),
            }),
        }
    }
}

impl Analyzer<'_> {
    /// Whether `function_id` tracks its caller: declared `@[trackCaller]`,
    /// or implementing a trait method whose declaration is.
    fn function_tracks_caller(&self, function_id: GlobalDefId) -> bool {
        if self
            .function_signature(function_id)
            .is_some_and(|signature| signature.tracks_caller())
        {
            return true;
        }
        let Some(method) = self.trait_impl_method(function_id) else {
            return false;
        };
        let Some(trait_id) = method.trait_id else {
            return false;
        };
        nia_item_signatures::implemented_method_tracks_caller(trait_id, method.name, |trait_id| {
            self.signatures_for_module(trait_id.module_id)?
                .as_ref()
                .traits
                .get(&trait_id.def_id)
                .cloned()
        })
    }

    fn source_location_at(&self, span: Span) -> Result<nia_source::SourceLocation, ConstError> {
        let source_path = self
            .current_execution_source_path()
            .ok_or_else(|| ConstError {
                span,
                message: "source path is unavailable while evaluating `callerLocation`".to_string(),
            })?;
        let source_text = self
            .current_execution_source_text()
            .ok_or_else(|| ConstError {
                span,
                message: "source text is unavailable while evaluating `callerLocation`".to_string(),
            })?;
        Ok(nia_source::SourceLocation::at(
            &source_path,
            &source_text,
            span.start,
        ))
    }

    fn const_source_location_value(
        &self,
        span: Span,
        location: nia_source::SourceLocation,
    ) -> Result<ConstValue, ConstError> {
        let field = |name| {
            self.input
                .symbols
                .intern(name)
                .map_err(|collision| ConstError {
                    span,
                    message: collision.to_string(),
                })
        };
        let file = ConstValue::Pointer(ConstPointerValue::Frozen {
            origin: ConstAllocationOrigin::new(Some(self.current_execution_module_id()), span),
            is_readonly: true,
            pointee: Box::new(ConstValue::Array(
                location
                    .file
                    .bytes()
                    .map(|byte| ConstValue::Int(IntConst::unsigned(u128::from(byte))))
                    .collect(),
            )),
        });
        Ok(ConstValue::Struct(BTreeMap::from([
            (field("file")?, file),
            (
                field("line")?,
                ConstValue::Int(IntConst::unsigned(u128::from(location.line))),
            ),
            (
                field("column")?,
                ConstValue::Int(IntConst::unsigned(u128::from(location.column))),
            ),
        ])))
    }

    fn const_package_value(
        &self,
        span: Span,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> Result<ConstValue, ConstError> {
        let field = |s| {
            self.input
                .symbols
                .intern(s)
                .map_err(|collision| ConstError {
                    span,
                    message: collision.to_string(),
                })
        };
        // Each string needs a distinct ConstAllocationOrigin so promoted
        // allocations get unique identities. Use synthetic spans with the
        // same end but different starts (0, 1, 2) so they cannot collide
        // with real source spans while remaining within the same call site.
        let make_origin = |index: usize| {
            ConstAllocationOrigin::new(
                // Package identity is lexical to the executing module, while
                // the generated bytes belong to the module being const-checked.
                Some(self.input.defs.module_id),
                Span {
                    start: span.start.wrapping_add(index),
                    end: span.end,
                },
            )
        };
        let byte_slice = |text: &str, index: usize| {
            ConstValue::Pointer(ConstPointerValue::Frozen {
                origin: make_origin(index),
                is_readonly: true,
                pointee: Box::new(ConstValue::Array(
                    text.bytes()
                        .map(|byte| ConstValue::Int(IntConst::unsigned(u128::from(byte))))
                        .collect(),
                )),
            })
        };
        Ok(ConstValue::Struct(BTreeMap::from([
            (field("namespace")?, byte_slice(namespace, 0)),
            (field("name")?, byte_slice(name, 1)),
            (field("version")?, byte_slice(version, 2)),
        ])))
    }
}

#[derive(Clone, Copy)]
enum BitIntrinsic {
    Ctz,
    Clz,
    Popcount,
}

impl BitIntrinsic {
    fn from_builtin(builtin: BuiltinFunction) -> Option<Self> {
        match builtin {
            BuiltinFunction::Ctz => Some(Self::Ctz),
            BuiltinFunction::Clz => Some(Self::Clz),
            BuiltinFunction::Popcount => Some(Self::Popcount),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ctz => BuiltinFunction::Ctz.name(),
            Self::Clz => BuiltinFunction::Clz.name(),
            Self::Popcount => BuiltinFunction::Popcount.name(),
        }
    }
}

fn eval_bit_intrinsic_const(
    span: Span,
    builtin: BitIntrinsic,
    primitive: PrimitiveTy,
    type_args: &[&ResolvedConstTypeArg],
    args: &[ConstValue],
    pointer_width: u32,
) -> Result<ConstValue, ConstError> {
    if type_args.len() != 1 || args.len() != 1 {
        return Err(ConstError {
            span,
            message: format!(
                "builtin `{}` expects exactly one type argument and one value argument",
                builtin.name()
            ),
        });
    }
    let Some((bits, signed)) =
        primitive_integer_layout(primitive, pointer_width).filter(|_| primitive.is_integer())
    else {
        return Err(ConstError {
            span,
            message: format!(
                "builtin `{}` requires an integer primitive argument",
                builtin.name()
            ),
        });
    };
    if !(1..=u128::BITS).contains(&bits) {
        return Err(ConstError {
            span,
            message: format!(
                "builtin `{}` does not support an integer width of {} bits",
                builtin.name(),
                bits
            ),
        });
    }
    let ConstValue::Int(value) = args[0] else {
        return Err(ConstError {
            span,
            message: format!(
                "builtin `{}` requires an integer primitive argument",
                builtin.name()
            ),
        });
    };
    // Count only bits represented by the target type. This is important for
    // signed narrow values, whose IntConst may retain sign-extended bits.
    let mask = if bits == u128::BITS {
        u128::MAX
    } else {
        (1u128 << bits) - 1
    };
    let raw = value.bits() & mask;
    let count = match builtin {
        BitIntrinsic::Ctz if raw == 0 => bits,
        BitIntrinsic::Ctz => raw.trailing_zeros(),
        BitIntrinsic::Clz if raw == 0 => bits,
        BitIntrinsic::Clz => bits - (u128::BITS - raw.leading_zeros()),
        BitIntrinsic::Popcount => raw.count_ones(),
    };
    let count = i128::from(count);
    Ok(ConstValue::Int(if signed {
        IntConst::from_i128(count)
    } else {
        IntConst::unsigned(count as u128)
    }))
}

/// An integer builtin that combines two operands of one integer type, lane by
/// lane for a vector.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LanewiseIntOp {
    SaturatingAdd,
    SaturatingSub,
    WrappingAdd,
    WrappingSub,
    WrappingMul,
    TruncatingShl,
}

impl LanewiseIntOp {
    fn of(builtin: BuiltinFunction) -> Option<Self> {
        Some(match builtin {
            BuiltinFunction::SaturatingAdd => Self::SaturatingAdd,
            BuiltinFunction::SaturatingSub => Self::SaturatingSub,
            BuiltinFunction::WrappingAdd => Self::WrappingAdd,
            BuiltinFunction::WrappingSub => Self::WrappingSub,
            BuiltinFunction::WrappingMul => Self::WrappingMul,
            BuiltinFunction::TruncatingShl => Self::TruncatingShl,
            _ => return None,
        })
    }
}

/// Applies `op` to two integers of `primitive`.
///
/// Saturating results are exact and then clamped, which fits `i128` or `u128`
/// for every width up to 128 bits. The others are computed on the canonical
/// 128-bit two's-complement bits, whose low bits are the low bits of the
/// result whatever the signedness, and then cast to the width as `as` does.
fn lanewise_int_const_value(
    span: Span,
    name: &str,
    op: LanewiseIntOp,
    primitive: PrimitiveTy,
    lhs: &ConstValue,
    rhs: &ConstValue,
    pointer_width: u32,
) -> Result<ConstValue, ConstError> {
    let error = |message: String| ConstError {
        span,
        message: format!("builtin `{name}` {message}"),
    };
    let Some((bits, signed)) =
        primitive_integer_layout(primitive, pointer_width).filter(|_| primitive.is_integer())
    else {
        return Err(error("requires integer operands".to_string()));
    };
    if !(1..=u128::BITS).contains(&bits) {
        return Err(error("does not support this integer width".to_string()));
    }
    let (ConstValue::Int(lhs), ConstValue::Int(rhs)) = (lhs, rhs) else {
        return Err(error("requires integer operands".to_string()));
    };
    let wrapped = |raw: u128| {
        IntConst::signed_bits(raw)
            .cast_to_primitive_int(primitive, pointer_width)
            .map(ConstValue::Int)
            .ok_or_else(|| error("does not support this integer width".to_string()))
    };
    match op {
        LanewiseIntOp::SaturatingAdd | LanewiseIntOp::SaturatingSub => {
            let subtract = op == LanewiseIntOp::SaturatingSub;
            if signed {
                let (Some(lhs), Some(rhs)) = (lhs.as_i128(), rhs.as_i128()) else {
                    return Err(error("operand is out of range".to_string()));
                };
                let (min, max) = if bits == i128::BITS {
                    (i128::MIN, i128::MAX)
                } else {
                    (-(1_i128 << (bits - 1)), (1_i128 << (bits - 1)) - 1)
                };
                let exact = if subtract {
                    lhs.saturating_sub(rhs)
                } else {
                    lhs.saturating_add(rhs)
                };
                Ok(ConstValue::Int(IntConst::from_i128(exact.clamp(min, max))))
            } else {
                let max = if bits == u128::BITS {
                    u128::MAX
                } else {
                    (1_u128 << bits) - 1
                };
                let (lhs, rhs) = (lhs.bits() & max, rhs.bits() & max);
                let exact = if subtract {
                    lhs.saturating_sub(rhs)
                } else {
                    lhs.saturating_add(rhs)
                };
                Ok(ConstValue::Int(IntConst::unsigned(exact.min(max))))
            }
        }
        LanewiseIntOp::WrappingAdd => wrapped(lhs.bits().wrapping_add(rhs.bits())),
        LanewiseIntOp::WrappingSub => wrapped(lhs.bits().wrapping_sub(rhs.bits())),
        LanewiseIntOp::WrappingMul => wrapped(lhs.bits().wrapping_mul(rhs.bits())),
        LanewiseIntOp::TruncatingShl => {
            // The count follows the rules of `<<`: it is not negative and is
            // below the width. Only the bits shifted out are not checked.
            let count = rhs
                .as_i128()
                .and_then(|count| u32::try_from(count).ok())
                .filter(|count| *count < bits)
                .ok_or_else(|| {
                    let count = rhs
                        .as_i128()
                        .map_or_else(|| rhs.bits().to_string(), |count| count.to_string());
                    error(format!(
                        "shift count {count} is out of range for a {bits}-bit integer"
                    ))
                })?;
            wrapped(lhs.bits() << count)
        }
    }
}

fn const_vector_index(span: Span, value: &ConstValue, builtin: &str) -> Result<usize, ConstError> {
    let ConstValue::Int(value) = value else {
        return Err(ConstError {
            span,
            message: format!("builtin `{builtin}` requires an integer lane index"),
        });
    };
    if value.is_signed() && value.as_i128().is_some_and(|value| value < 0) {
        return Err(ConstError {
            span,
            message: format!("builtin `{builtin}` lane index cannot be negative"),
        });
    }
    usize::try_from(value.bits()).map_err(|_| ConstError {
        span,
        message: format!("builtin `{builtin}` lane index is not representable"),
    })
}

impl Analyzer<'_> {
    fn const_string_symbol(
        &mut self,
        span: Span,
        value: &ConstValue,
    ) -> Result<Option<SymbolId>, ConstError> {
        let Some(name) = self.resolve_const_string_message(span, value)? else {
            return Ok(None);
        };
        self.input
            .symbols
            .intern(&name)
            .map(Some)
            .map_err(|collision| ConstError {
                span,
                message: format!(
                    "symbol collision for {}: `{}` and `{}`",
                    symbol_identity_key(collision.symbol),
                    collision.existing,
                    collision.incoming
                ),
            })
    }

    fn resolve_const_string_message(
        &mut self,
        span: Span,
        value: &ConstValue,
    ) -> Result<Option<String>, ConstError> {
        if let ConstValue::Pointer(pointer) = value {
            let value = self.dereference_const_pointer(span, pointer)?;
            return self.resolve_const_string_message(span, &value);
        }
        Ok(const_string_message(value))
    }
}

pub(super) fn builtin_function(signature: &FunctionSignature) -> Option<BuiltinFunction> {
    signature
        .attributes
        .iter()
        .find_map(|attribute| match attribute {
            FunctionAttribute::Builtin(builtin) => Some(*builtin),
            FunctionAttribute::Naked
            | FunctionAttribute::TrackCaller
            | FunctionAttribute::InlineNever
            | FunctionAttribute::InlineAlways
            | FunctionAttribute::CpuFeatures(_) => None,
        })
}

fn const_string_message(value: &ConstValue) -> Option<String> {
    match value {
        ConstValue::String(value) => Some(value.clone()),
        ConstValue::Array(values) => values
            .iter()
            .map(|value| match value {
                ConstValue::Int(value) => {
                    let scalar = u32::try_from(value.bits()).ok()?;
                    char::from_u32(scalar)
                }
                _ => None,
            })
            .collect(),
        ConstValue::Pointer(ConstPointerValue::Frozen { pointee, .. }) => {
            const_string_message(pointee)
        }
        ConstValue::Pointer(ConstPointerValue::Place { .. }) => None,
        _ => None,
    }
}

fn validate_const_pointer_escape(
    value: &ConstValue,
    place_may_escape: &impl Fn(ConstAllocationId) -> bool,
) -> Result<(), String> {
    fn validate(
        value: &ConstValue,
        place_may_escape: &impl Fn(ConstAllocationId) -> bool,
        inside_frozen_allocation: bool,
    ) -> Result<(), String> {
        match value {
            ConstValue::Pointer(ConstPointerValue::Frozen {
                is_readonly,
                pointee,
                ..
            }) => {
                if !is_readonly {
                    return Err(
                        "const value cannot retain a writable pointer to promoted temporary storage"
                            .to_string(),
                    );
                }
                validate(pointee, place_may_escape, true)
            }
            ConstValue::Pointer(ConstPointerValue::Place { allocation, .. }) => {
                if inside_frozen_allocation || !place_may_escape(*allocation) {
                    return Err(
                        "const value cannot retain a pointer to storage whose lifetime ends here"
                            .to_string(),
                    );
                }
                Ok(())
            }
            ConstValue::Tuple(values) | ConstValue::Array(values) | ConstValue::Vector(values) => {
                values.iter().try_for_each(|value| {
                    validate(value, place_may_escape, inside_frozen_allocation)
                })
            }
            ConstValue::Struct(fields) => fields
                .values()
                .try_for_each(|value| validate(value, place_may_escape, inside_frozen_allocation)),
            ConstValue::Enum { payload, .. } => match payload {
                nia_const_eval::ConstEnumPayload::Unit => Ok(()),
                nia_const_eval::ConstEnumPayload::Tuple(values) => {
                    values.iter().try_for_each(|value| {
                        validate(value, place_may_escape, inside_frozen_allocation)
                    })
                }
                nia_const_eval::ConstEnumPayload::Named(fields) => {
                    fields.values().try_for_each(|value| {
                        validate(value, place_may_escape, inside_frozen_allocation)
                    })
                }
            },
            ConstValue::Optional(Some(value)) => {
                validate(value, place_may_escape, inside_frozen_allocation)
            }
            ConstValue::ErrorUnion(Ok(value)) | ConstValue::ErrorUnion(Err(value)) => {
                validate(value, place_may_escape, inside_frozen_allocation)
            }
            ConstValue::Union(union) => union.relocations().iter().try_for_each(|relocation| {
                validate(
                    &ConstValue::Pointer(relocation.pointer().clone()),
                    place_may_escape,
                    inside_frozen_allocation,
                )
            }),
            ConstValue::Int(_)
            | ConstValue::Float(_)
            | ConstValue::Bool(_)
            | ConstValue::String(_)
            | ConstValue::Range(_)
            | ConstValue::Optional(None) => Ok(()),
        }
    }

    validate(value, place_may_escape, false)
}

impl Analyzer<'_> {
    fn local_array_element(
        &self,
        place: &ResolvedConstPlace,
    ) -> Option<(usize, LocalId, InternedTyId, ConstValue)> {
        let ResolvedConstPlaceBase::Local(local) = place.base else {
            return None;
        };
        if place.path.is_empty()
            || self
                .evaluation_roots
                .last()
                .is_some_and(|start| self.diagnostics.has_errors_since(*start))
        {
            return None;
        }
        for (index, frame) in self.call_locals.iter().enumerate().rev() {
            if let Some(mut value) = frame.locals.get(&local) {
                if !frame.mutable_locals.contains(&local) {
                    return None;
                }
                let ConstValueType::Runtime(mut ty) = *frame.local_types.get(&local)? else {
                    return None;
                };
                // The root was validated when it entered this typed slot.
                // A write can reuse that validation for untouched elements
                // when the array needs no whole-value conversion.
                if self.runtime_value_needs_normalization(ty) {
                    return None;
                }
                for projection in &place.path {
                    let (ConstValue::Array(values), ResolvedConstPlaceElem::Index(index)) =
                        (value, projection)
                    else {
                        return None;
                    };
                    let TyKind::Array { elem, .. } = self.ty_kind(ty)? else {
                        return None;
                    };
                    value = values.get(*index)?;
                    ty = elem;
                }
                return Some((index, local, ty, value.clone()));
            }
            if frame.module_id.is_some() {
                break;
            }
        }
        None
    }

    fn next_const_allocation_id(&mut self, span: Span) -> Result<ConstAllocationId, ConstError> {
        let allocation = ConstAllocationId::new(
            self.current_execution_module_id(),
            self.next_const_allocation_serial,
        );
        self.next_const_allocation_serial = self
            .next_const_allocation_serial
            .checked_add(1)
            .ok_or_else(|| ConstError {
                span,
                message: "const allocation identity space was exhausted".to_string(),
            })?;
        Ok(allocation)
    }

    fn bind_local_value(
        &mut self,
        span: Span,
        local_id: LocalId,
        is_mutable: bool,
        value: ConstValue,
        ty: Option<ConstValueType>,
    ) -> Result<(), ConstError> {
        let (value, ty) = if let Some(ty) = ty {
            let value = match &ty {
                ConstValueType::Runtime(runtime_ty) => {
                    self.implicit_readonly_address_value(value, *runtime_ty, span, false)?
                }
                _ => value,
            };
            let value = self.normalize_typed_const_value(value, &ty);
            self.validate_typed_value(span, &value, &ty);
            (value, Some(ty))
        } else {
            (value, None)
        };
        let allocation = self.next_const_allocation_id(span)?;
        let Some(frame) = self.call_locals.last_mut() else {
            return Err(ConstError {
                span,
                message: "internal const function frame is missing".to_string(),
            });
        };
        if is_mutable {
            frame.mutable_locals.insert(local_id);
        }
        Rc::make_mut(&mut frame.locals).insert(local_id, value);
        frame.allocation_ids.insert(local_id, allocation);
        if let Some(ty) = ty {
            frame.local_types.insert(local_id, ty);
        }
        Ok(())
    }

    fn assign_local_value(
        &mut self,
        span: Span,
        local_id: LocalId,
        name: Option<&SymbolId>,
        value: ConstValue,
    ) -> Result<(), ConstError> {
        for index in (0..self.call_locals.len()).rev() {
            let execution_boundary = self.call_locals[index].module_id.is_some();
            if !self.call_locals[index].locals.contains_key(&local_id) {
                if execution_boundary {
                    break;
                }
                continue;
            }
            if !self.call_locals[index].mutable_locals.contains(&local_id) {
                let name = name
                    .map(|name| self.symbol_name(*name))
                    .unwrap_or_else(|| "receiver".to_string());
                return Err(ConstError {
                    span,
                    message: format!("cannot assign to immutable const local `{name}`"),
                });
            }
            let previous_ty = self.call_locals[index].local_types.get(&local_id).cloned();
            let value = if let Some(previous_ty) = previous_ty.as_ref() {
                let value = match previous_ty {
                    ConstValueType::Runtime(runtime_ty) => {
                        self.implicit_readonly_address_value(value, *runtime_ty, span, false)?
                    }
                    _ => value,
                };
                let value = self.normalize_typed_const_value(value, previous_ty);
                self.validate_typed_value(span, &value, previous_ty);
                value
            } else {
                value
            };
            if let Some(previous_value) = self.call_locals[index].locals.get(&local_id) {
                let resolver = self.input.symbols.resolver();
                let symbol_name = |symbol| resolver.display(symbol).to_string();
                validate_assignment_shape(
                    &mut self.diagnostics,
                    span,
                    &value,
                    previous_value,
                    &symbol_name,
                );
            }
            let frame = &mut self.call_locals[index];
            Rc::make_mut(&mut frame.locals).insert(local_id, value);
            return Ok(());
        }
        Err(ConstError {
            span,
            message: name.map_or_else(
                || "unknown const receiver writeback target".to_string(),
                |name| {
                    format!(
                        "unknown const assignment target `{}`",
                        self.symbol_name(*name)
                    )
                },
            ),
        })
    }
}
