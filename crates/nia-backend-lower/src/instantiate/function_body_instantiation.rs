// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

impl<'a> ModuleLowerer<'a> {
    pub(super) fn instantiate_defer_body(
        &mut self,
        body: FunctionDeferBody,
        substitutions: TypeSubstitutionId,
    ) -> FunctionDeferBody {
        FunctionDeferBody {
            span: body.span,
            scopes: body.scopes,
            blocks: body
                .blocks
                .into_iter()
                .map(|block| nia_function_ir::FunctionBlock {
                    id: block.id,
                    scope: block.scope,
                    span: block.span,
                    ops: block
                        .ops
                        .into_iter()
                        .map(|op| self.instantiate_op(op, substitutions))
                        .collect(),
                    terminator: self.instantiate_terminator(block.terminator, substitutions),
                })
                .collect(),
            entry: body.entry,
        }
    }

    pub(super) fn instantiate_op(
        &mut self,
        op: FunctionOp,
        substitutions: TypeSubstitutionId,
    ) -> FunctionOp {
        match op {
            FunctionOp::Binding(binding) => {
                FunctionOp::Binding(self.instantiate_binding(binding, substitutions))
            }
            FunctionOp::StoreLocal {
                local_id,
                value,
                span,
            } => FunctionOp::StoreLocal {
                local_id,
                value: self.instantiate_expr(value, substitutions),
                span,
            },
            FunctionOp::MemoryIntrinsic(memory) => {
                FunctionOp::MemoryIntrinsic(Box::new(nia_function_ir::FunctionMemoryIntrinsic {
                    span: memory.span,
                    op: memory.op,
                    elem_ty: self.instantiate_ty_with_id(memory.elem_ty, substitutions),
                    dest: self.instantiate_expr(memory.dest, substitutions),
                    source: match memory.source {
                        nia_function_ir::FunctionMemoryIntrinsicSource::Slice(source) => {
                            nia_function_ir::FunctionMemoryIntrinsicSource::Slice(
                                self.instantiate_expr(source, substitutions),
                            )
                        }
                        nia_function_ir::FunctionMemoryIntrinsicSource::Byte(value) => {
                            nia_function_ir::FunctionMemoryIntrinsicSource::Byte(
                                self.instantiate_expr(value, substitutions),
                            )
                        }
                    },
                }))
            }
            FunctionOp::Expr(expr) => FunctionOp::Expr(self.instantiate_expr(expr, substitutions)),
            FunctionOp::Defer(body) => {
                FunctionOp::Defer(self.instantiate_defer_body(body, substitutions))
            }
        }
    }

    pub(super) fn instantiate_binding(
        &mut self,
        binding: FunctionBinding,
        substitutions: TypeSubstitutionId,
    ) -> FunctionBinding {
        FunctionBinding {
            local_id: binding.local_id,
            name: binding.name,
            ty: self.instantiate_ty_with_id(binding.ty, substitutions),
            value: binding
                .value
                .map(|value| self.instantiate_expr(value, substitutions)),
            is_let: binding.is_let,
        }
    }

    pub(super) fn instantiate_terminator(
        &mut self,
        terminator: FunctionTerminator,
        substitutions: TypeSubstitutionId,
    ) -> FunctionTerminator {
        match terminator {
            FunctionTerminator::Error { span } => FunctionTerminator::Error { span },
            FunctionTerminator::Branch { target, span } => {
                FunctionTerminator::Branch { target, span }
            }
            FunctionTerminator::Next { target, span } => FunctionTerminator::Next { target, span },
            FunctionTerminator::If {
                cond,
                then_target,
                else_target,
                span,
            } => FunctionTerminator::If {
                cond: self.instantiate_expr(cond, substitutions),
                then_target,
                else_target,
                span,
            },
            FunctionTerminator::Switch {
                target,
                arms,
                default,
                fallback,
                span,
            } => FunctionTerminator::Switch {
                target: self.instantiate_expr(target, substitutions),
                arms: arms
                    .into_iter()
                    .map(|arm| nia_function_ir::FunctionSwitchArm {
                        pattern: self.instantiate_expr(arm.pattern, substitutions),
                        target: arm.target,
                    })
                    .collect(),
                default,
                fallback,
                span,
            },
            FunctionTerminator::Try {
                value,
                kind,
                error_conversion,
                success_local,
                success_target,
                span,
            } => FunctionTerminator::Try {
                value: self.instantiate_expr(value, substitutions),
                kind,
                error_conversion: error_conversion
                    .map(|conversion| Box::new(self.instantiate_expr(*conversion, substitutions))),
                success_local,
                success_target,
                span,
            },
            FunctionTerminator::Loop {
                header,
                body,
                continue_target,
                break_target,
                span,
            } => FunctionTerminator::Loop {
                header: self.instantiate_for_header(header, substitutions),
                body,
                continue_target,
                break_target,
                span,
            },
            FunctionTerminator::Return { value, span } => FunctionTerminator::Return {
                value: value.map(|value| self.instantiate_expr(value, substitutions)),
                span,
            },
            FunctionTerminator::Tail { value, span } => FunctionTerminator::Tail {
                value: value.map(|value| self.instantiate_expr(value, substitutions)),
                span,
            },
        }
    }

    pub(super) fn instantiate_for_header(
        &mut self,
        header: FunctionForHeader,
        substitutions: TypeSubstitutionId,
    ) -> FunctionForHeader {
        match header {
            FunctionForHeader::Infinite => FunctionForHeader::Infinite,
            FunctionForHeader::Condition(expr) => {
                FunctionForHeader::Condition(Box::new(self.instantiate_expr(*expr, substitutions)))
            }
        }
    }

    pub(super) fn instantiate_expr(
        &mut self,
        expr: FunctionExpr,
        substitutions: TypeSubstitutionId,
    ) -> FunctionExpr {
        // A tracked builtin trait method call is dispatched like an untracked
        // one; the location then goes to the implementation it selects.
        let expr = match expr {
            FunctionExpr {
                span,
                ty,
                kind:
                    FunctionExprKind::Call {
                        callee: FunctionCallee::Tracked { callee, location },
                        args,
                    },
            } if matches!(*callee, FunctionCallee::BuiltinTraitMethodCall { .. }) => {
                let dispatched = self.instantiate_expr(
                    FunctionExpr {
                        span,
                        ty,
                        kind: FunctionExprKind::Call {
                            callee: *callee,
                            args,
                        },
                    },
                    substitutions,
                );
                return FunctionExpr {
                    kind: crate::operator_dispatch::track_selected_implementation(
                        dispatched.kind,
                        location,
                    ),
                    ..dispatched
                };
            }
            expr => expr,
        };
        let span = expr.span;
        let ty = self.instantiate_ty_with_id(expr.ty, substitutions);
        FunctionExpr {
            span,
            ty,
            kind: match expr.kind {
                FunctionExprKind::Error => FunctionExprKind::Error,
                FunctionExprKind::Integer(text) => FunctionExprKind::Integer(text),
                FunctionExprKind::Float(text) => FunctionExprKind::Float(text),
                FunctionExprKind::String(scalars) => FunctionExprKind::String(scalars),
                FunctionExprKind::ByteString(bytes) => FunctionExprKind::ByteString(bytes),
                FunctionExprKind::Char(value) => FunctionExprKind::Char(value),
                FunctionExprKind::ByteChar(text) => FunctionExprKind::ByteChar(text),
                FunctionExprKind::Bool(value) => FunctionExprKind::Bool(value),
                FunctionExprKind::Null => FunctionExprKind::Null,
                FunctionExprKind::CallerLocation(location) => {
                    FunctionExprKind::CallerLocation(location)
                }
                FunctionExprKind::CurrentPackage {
                    namespace,
                    name,
                    version,
                } => FunctionExprKind::CurrentPackage {
                    namespace,
                    name,
                    version,
                },
                FunctionExprKind::Local(local) => FunctionExprKind::Local(local),
                FunctionExprKind::ConstGeneric(arg) => {
                    let arg = self.instantiate_const_generic_arg(&arg, substitutions);
                    self.const_generic_expr_from_arg(arg)
                }
                FunctionExprKind::AssociatedConstProjection(projection) => self
                    .instantiate_associated_const_projection(projection, substitutions, ty, span),
                FunctionExprKind::Global(def_id) => {
                    if let Some((arg_module_id, args, const_args)) =
                        self.global_instance_args_for_def(def_id, substitutions)
                    {
                        FunctionExprKind::GlobalInstance {
                            def_id,
                            arg_module_id,
                            args,
                            const_args,
                        }
                    } else {
                        FunctionExprKind::Global(def_id)
                    }
                }
                FunctionExprKind::GlobalInstance {
                    def_id,
                    arg_module_id: _,
                    args,
                    const_args,
                } => FunctionExprKind::GlobalInstance {
                    def_id,
                    arg_module_id: self.current_arg_module_id(),
                    args: {
                        let instantiated_args = args
                            .into_iter()
                            .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                            .collect::<Vec<_>>();
                        self.canonicalize_instance_args(&instantiated_args)
                    },
                    const_args: const_args
                        .into_iter()
                        .map(|arg| {
                            self.instantiate_const_generic_arg_with_id(
                                &arg,
                                substitutions,
                                &mut Vec::new(),
                            )
                        })
                        .collect(),
                },
                FunctionExprKind::Function(def_id) => {
                    let args = self.effective_instance_type_args_for_def(def_id, substitutions);
                    let const_args =
                        self.effective_instance_const_args_for_def(def_id, substitutions);
                    if let (Some(args), Some(const_args)) = (args, const_args)
                        && (!args.is_empty() || !const_args.is_empty())
                    {
                        FunctionExprKind::FunctionInstance {
                            def_id,
                            arg_module_id: self.current_arg_module_id(),
                            self_arg: None,
                            args,
                            const_args,
                        }
                    } else {
                        FunctionExprKind::Function(def_id)
                    }
                }
                FunctionExprKind::EnumConstructor(variant) => {
                    FunctionExprKind::EnumConstructor(variant)
                }
                FunctionExprKind::FunctionInstance {
                    def_id,
                    arg_module_id: _,
                    self_arg,
                    args,
                    const_args,
                } => {
                    let self_arg = self_arg
                        .map(|self_arg| self.instantiate_ty_with_id(self_arg, substitutions));
                    let args = args
                        .into_iter()
                        .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                        .collect::<Vec<_>>();
                    FunctionExprKind::FunctionInstance {
                        def_id,
                        arg_module_id: self.current_arg_module_id(),
                        self_arg: self.canonicalize_instance_self_arg(self_arg),
                        args: self.canonicalize_instance_args(&args),
                        const_args: const_args
                            .into_iter()
                            .map(|arg| {
                                self.instantiate_const_generic_arg_with_id(
                                    &arg,
                                    substitutions,
                                    &mut Vec::new(),
                                )
                            })
                            .collect(),
                    }
                }
                FunctionExprKind::EnumVariant { variant, fields } => {
                    FunctionExprKind::EnumVariant {
                        variant,
                        fields: fields
                            .into_iter()
                            .map(|field| self.instantiate_expr(field, substitutions))
                            .collect(),
                    }
                }
                FunctionExprKind::EnumVariantTag(variant) => {
                    FunctionExprKind::EnumVariantTag(variant)
                }
                FunctionExprKind::EnumTag { value } => FunctionExprKind::EnumTag {
                    value: Box::new(self.instantiate_expr(*value, substitutions)),
                },
                FunctionExprKind::EnumPayloadField {
                    value,
                    variant,
                    field,
                } => FunctionExprKind::EnumPayloadField {
                    value: Box::new(self.instantiate_expr(*value, substitutions)),
                    variant,
                    field,
                },
                FunctionExprKind::BuiltinValue(value) => FunctionExprKind::BuiltinValue(
                    self.instantiate_builtin_value(value, substitutions),
                ),
                FunctionExprKind::Trap => FunctionExprKind::Trap,
                FunctionExprKind::Range(range) => {
                    FunctionExprKind::Range(self.instantiate_range(range, substitutions))
                }
                FunctionExprKind::RangeBound { range, bound } => FunctionExprKind::RangeBound {
                    range: Box::new(self.instantiate_expr(*range, substitutions)),
                    bound,
                },
                FunctionExprKind::InlineAsm(asm) => {
                    FunctionExprKind::InlineAsm(FunctionInlineAsm {
                        code: asm.code,
                        inputs: asm
                            .inputs
                            .into_iter()
                            .map(|input| FunctionAsmInput {
                                constraint: input.constraint,
                                value: self.instantiate_expr(input.value, substitutions),
                                span: input.span,
                            })
                            .collect(),
                        outputs: asm
                            .outputs
                            .into_iter()
                            .map(|output| FunctionAsmOutput {
                                constraint: output.constraint,
                                place: self.instantiate_place(output.place, substitutions),
                                span: output.span,
                            })
                            .collect(),
                        clobbers: asm.clobbers,
                        options: asm.options,
                    })
                }
                FunctionExprKind::Atomic(atomic) => {
                    FunctionExprKind::Atomic(self.instantiate_atomic(atomic, substitutions))
                }
                FunctionExprKind::StaticArrayPointer {
                    allocation,
                    array,
                    is_readonly,
                } => FunctionExprKind::StaticArrayPointer {
                    allocation,
                    array: Box::new(self.instantiate_expr(*array, substitutions)),
                    is_readonly,
                },
                FunctionExprKind::ArrayLiteral { elems } => FunctionExprKind::ArrayLiteral {
                    elems: self.instantiate_array_elements(elems, substitutions),
                },
                FunctionExprKind::Tuple(elems) => FunctionExprKind::Tuple(
                    elems
                        .into_iter()
                        .map(|elem| self.instantiate_expr(elem, substitutions))
                        .collect(),
                ),
                FunctionExprKind::TupleField { value, index } => FunctionExprKind::TupleField {
                    value: Box::new(self.instantiate_expr(*value, substitutions)),
                    index,
                },
                FunctionExprKind::StructLiteral { def_id, fields } => {
                    FunctionExprKind::StructLiteral {
                        def_id,
                        fields: fields
                            .into_iter()
                            .map(|field| FunctionFieldInit {
                                field: field.field,
                                name: field.name,
                                value: self.instantiate_expr(field.value, substitutions),
                                span: field.span,
                            })
                            .collect(),
                    }
                }
                FunctionExprKind::UnionLiteral { def_id, field } => {
                    FunctionExprKind::UnionLiteral {
                        def_id,
                        field: Box::new(FunctionFieldInit {
                            field: field.field,
                            name: field.name,
                            value: self.instantiate_expr(field.value, substitutions),
                            span: field.span,
                        }),
                    }
                }
                FunctionExprKind::UnionStorageLiteral { bytes, relocations } => {
                    FunctionExprKind::UnionStorageLiteral {
                        bytes,
                        relocations: relocations
                            .into_iter()
                            .map(|relocation| nia_function_ir::FunctionUnionRelocation {
                                offset: relocation.offset,
                                width: relocation.width,
                                allocation: relocation.allocation,
                                pointee: Box::new(
                                    self.instantiate_expr(*relocation.pointee, substitutions),
                                ),
                            })
                            .collect(),
                    }
                }
                FunctionExprKind::Unary { op, expr } => FunctionExprKind::Unary {
                    op,
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                },
                FunctionExprKind::OptionalSome { expr } => FunctionExprKind::OptionalSome {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                },
                FunctionExprKind::ErrorOk { expr } => FunctionExprKind::ErrorOk {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                },
                FunctionExprKind::ErrorErr { expr } => FunctionExprKind::ErrorErr {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                },
                FunctionExprKind::TaggedUnionTag { expr } => FunctionExprKind::TaggedUnionTag {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                },
                FunctionExprKind::TaggedUnionPayload { expr } => {
                    FunctionExprKind::TaggedUnionPayload {
                        expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                    }
                }
                FunctionExprKind::Try { expr } => FunctionExprKind::Try {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                },
                // The result type, which an unaligned load reads, is the
                // expression's type and was instantiated above.
                FunctionExprKind::Intrinsic { op, args } => FunctionExprKind::Intrinsic {
                    op,
                    args: args
                        .into_iter()
                        .map(|arg| self.instantiate_expr(arg, substitutions))
                        .collect(),
                },
                FunctionExprKind::CharFromU32 { value } => FunctionExprKind::CharFromU32 {
                    value: Box::new(self.instantiate_expr(*value, substitutions)),
                },
                FunctionExprKind::AddrOf(place) => {
                    FunctionExprKind::AddrOf(self.instantiate_place(place, substitutions))
                }
                FunctionExprKind::Binary { lhs, op, rhs } => FunctionExprKind::Binary {
                    lhs: Box::new(self.instantiate_expr(*lhs, substitutions)),
                    op,
                    rhs: Box::new(self.instantiate_expr(*rhs, substitutions)),
                },
                FunctionExprKind::Assign { place, op, rhs } => FunctionExprKind::Assign {
                    place: self.instantiate_place(place, substitutions),
                    op,
                    rhs: Box::new(self.instantiate_expr(*rhs, substitutions)),
                },
                FunctionExprKind::Discard(expr) => {
                    FunctionExprKind::Discard(Box::new(self.instantiate_expr(*expr, substitutions)))
                }
                FunctionExprKind::Cast { expr, ty } => FunctionExprKind::Cast {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                    ty: self.instantiate_ty_with_id(ty, substitutions),
                },
                FunctionExprKind::TraitObjectUpcast {
                    expr,
                    source_ty,
                    target_ty,
                } => FunctionExprKind::TraitObjectUpcast {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                    source_ty: self.instantiate_ty_with_id(source_ty, substitutions),
                    target_ty: self.instantiate_ty_with_id(target_ty, substitutions),
                },
                FunctionExprKind::TraitObjectCoercion {
                    expr,
                    target_ty,
                    self_ty,
                } => FunctionExprKind::TraitObjectCoercion {
                    expr: Box::new(self.instantiate_expr(*expr, substitutions)),
                    target_ty: self.instantiate_ty_with_id(target_ty, substitutions),
                    self_ty: self.instantiate_ty_with_id(self_ty, substitutions),
                },
                FunctionExprKind::CallableCoercion { state, closure_id } => {
                    FunctionExprKind::CallableCoercion {
                        state: Box::new(self.instantiate_expr(*state, substitutions)),
                        closure_id,
                    }
                }
                FunctionExprKind::FunctionCallable { function } => {
                    FunctionExprKind::FunctionCallable {
                        function: Box::new(self.instantiate_expr(*function, substitutions)),
                    }
                }
                FunctionExprKind::ClosureFunctionPointer { closure_id } => {
                    FunctionExprKind::ClosureFunctionPointer { closure_id }
                }
                FunctionExprKind::Call { callee, args } => {
                    let args = args
                        .into_iter()
                        .map(|arg| self.instantiate_expr(arg, substitutions))
                        .collect::<Vec<_>>();
                    let callee = self.instantiate_callee(callee, substitutions);
                    if let FunctionCallee::BuiltinTraitMethodCall {
                        trait_id,
                        method,
                        self_ty,
                        trait_args,
                        receiver,
                        ..
                    } = &callee
                        && let Some(intrinsic_expr) = self
                            .lower_intrinsic_builtin_trait_method_call(
                                *trait_id,
                                *method,
                                *self_ty,
                                trait_args,
                                receiver.as_ref().clone(),
                                &args,
                            )
                    {
                        return intrinsic_expr;
                    }
                    if let FunctionCallee::BuiltinTraitMethodCall {
                        trait_id,
                        method,
                        self_ty,
                        trait_args,
                        receiver,
                    } = callee
                    {
                        let resolution =
                            self.resolve_builtin_trait_goal(self_ty, trait_id, trait_args.clone());
                        match resolution {
                            TraitResolution::User(_) => {
                                let resolved = self.resolve_builtin_trait_method_call_impl(
                                    trait_id,
                                    &trait_args,
                                    nia_symbol::ToSymbolId::symbol_id(method),
                                    self_ty,
                                );
                                if let Some((def_id, target_args, target_const_args)) = resolved {
                                    return FunctionExpr {
                                        span,
                                        ty,
                                        kind: FunctionExprKind::Call {
                                            callee: FunctionCallee::Method {
                                                def_id,
                                                arg_module_id: self.current_arg_module_id(),
                                                self_arg: None,
                                                args: target_args,
                                                const_args: target_const_args,
                                                receiver_kind: self
                                                    .receiver_kind_for_method_or_diagnose(
                                                        def_id,
                                                        receiver.span,
                                                    ),
                                                receiver,
                                            },
                                            args,
                                        },
                                    };
                                }
                            }
                            TraitResolution::Assumed(_) => {
                                return FunctionExpr {
                                    span,
                                    ty,
                                    kind: FunctionExprKind::Call {
                                        callee: FunctionCallee::BuiltinTraitMethodCall {
                                            trait_id,
                                            method,
                                            self_ty,
                                            trait_args,
                                            receiver,
                                        },
                                        args,
                                    },
                                };
                            }
                            TraitResolution::Intrinsic(_) => {
                                return FunctionExpr {
                                    span,
                                    ty,
                                    kind: FunctionExprKind::Call {
                                        callee: FunctionCallee::BuiltinTraitMethodCall {
                                            trait_id,
                                            method,
                                            self_ty,
                                            trait_args,
                                            receiver,
                                        },
                                        args,
                                    },
                                };
                            }
                            TraitResolution::Unsatisfied | TraitResolution::Ambiguous => {}
                        }
                        if self.builtin_trait_method_call_requires_concrete_impl(
                            self_ty,
                            trait_id,
                            &trait_args,
                            &[],
                        ) {
                            self.diagnostics.push(
                                nia_diagnostic::Diagnostic::user_error(
                                    nia_diagnostic::codes::LLVM_CODEGEN,
                                    "no visible implementation found for builtin place method call",
                                )
                                .primary(
                                    receiver.span,
                                    "no implementation matched this place method call",
                                )
                                .note(
                                    "the receiver became concrete during backend lowering, but no visible builtin implementation matched its type",
                                )
                                .help(
                                    "provide a matching implementation or fix the preceding trait-resolution diagnostic",
                                )
                                .finish(),
                            );
                        }
                        return FunctionExpr {
                            span,
                            ty,
                            kind: FunctionExprKind::Call {
                                callee: FunctionCallee::BuiltinTraitMethodCall {
                                    trait_id,
                                    method,
                                    self_ty,
                                    trait_args,
                                    receiver,
                                },
                                args,
                            },
                        };
                    }
                    FunctionExprKind::Call { callee, args }
                }
                FunctionExprKind::Field { lhs, field } => FunctionExprKind::Field {
                    lhs: Box::new(self.instantiate_expr(*lhs, substitutions)),
                    field,
                },
                FunctionExprKind::Index { lhs, index } => FunctionExprKind::Index {
                    lhs: Box::new(self.instantiate_expr(*lhs, substitutions)),
                    index: Box::new(self.instantiate_expr(*index, substitutions)),
                },
                FunctionExprKind::Slice {
                    lhs,
                    range,
                    is_readonly,
                } => FunctionExprKind::Slice {
                    lhs: Box::new(self.instantiate_expr(*lhs, substitutions)),
                    range: self.instantiate_slice_range(range, substitutions),
                    is_readonly,
                },
            },
        }
    }

    fn instantiate_associated_const_projection(
        &mut self,
        projection: nia_function_ir::FunctionAssociatedConstProjection,
        substitutions: TypeSubstitutionId,
        ty: InternedTyId,
        span: nia_span::Span,
    ) -> FunctionExprKind {
        let projection = ProjectionInstantiationKey {
            self_ty: self.instantiate_ty_with_id(projection.self_ty, substitutions),
            trait_id: projection.trait_id,
            trait_args: projection
                .trait_args
                .into_iter()
                .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                .collect(),
            trait_const_args: projection
                .trait_const_args
                .into_iter()
                .map(|arg| {
                    self.instantiate_const_generic_arg_with_id(&arg, substitutions, &mut Vec::new())
                })
                .collect(),
            name: projection.name,
        };
        let unresolved = || {
            FunctionExprKind::AssociatedConstProjection(
                nia_function_ir::FunctionAssociatedConstProjection {
                    self_ty: projection.self_ty,
                    trait_id: projection.trait_id,
                    trait_args: projection.trait_args.clone(),
                    trait_const_args: projection.trait_const_args.clone(),
                    name: projection.name,
                },
            )
        };
        let Some(resolution) = self.resolve_associated_const_projection(&projection) else {
            return unresolved();
        };
        match resolution {
            nia_trait_solve::AssociatedConstResolution::Const(arg) => {
                self.function_expr_kind_from_const_arg(arg)
            }
            nia_trait_solve::AssociatedConstResolution::User(user) => {
                let value = self
                    .input
                    .program
                    .const_value(user.def_id)
                    .cloned()
                    .or_else(|| self.input.program.associated_const_value(&user));
                value
                    .and_then(|value| self.function_expr_kind_from_const_value(value, ty, span))
                    .unwrap_or_else(unresolved)
            }
        }
    }

    fn function_expr_kind_from_const_arg(
        &mut self,
        arg: nia_ty::ConstGenericArg,
    ) -> FunctionExprKind {
        match arg.value {
            nia_ty::ConstGenericValue::Int(value) => {
                if matches!(
                    self.ty_kind(arg.ty),
                    Some(TyKind::Primitive(PrimitiveTy::Usize))
                ) {
                    let Ok(value) = u64::try_from(value.bits()) else {
                        return FunctionExprKind::Error;
                    };
                    FunctionExprKind::BuiltinValue(nia_function_ir::FunctionBuiltinValue::Usize(
                        value,
                    ))
                } else {
                    FunctionExprKind::BuiltinValue(nia_function_ir::FunctionBuiltinValue::Int(
                        value,
                    ))
                }
            }
            nia_ty::ConstGenericValue::Bool(value) => FunctionExprKind::Bool(value),
            nia_ty::ConstGenericValue::Char(value) => FunctionExprKind::Char(value as u32),
            nia_ty::ConstGenericValue::Layout { builtin, ty } => {
                let substitutions = self.empty_type_substitution_id();
                FunctionExprKind::BuiltinValue(self.instantiate_builtin_value(
                    nia_function_ir::FunctionBuiltinValue::Layout { builtin, ty },
                    substitutions,
                ))
            }
            nia_ty::ConstGenericValue::GenericParam(_)
            | nia_ty::ConstGenericValue::Computation(_)
            | nia_ty::ConstGenericValue::ConstExpr(_) => FunctionExprKind::Error,
        }
    }

    fn function_expr_kind_from_const_value(
        &mut self,
        value: nia_const_check::ConstValue,
        ty: InternedTyId,
        span: nia_span::Span,
    ) -> Option<FunctionExprKind> {
        use nia_const_check::{ConstEnumPayload, ConstPointerValue, ConstValue};
        use nia_ty::{ArrayLenTy, PrimitiveTy, RangeTyKind, TyKind};

        match value {
            ConstValue::Int(value) => {
                if matches!(self.ty_kind(ty), Some(TyKind::Primitive(PrimitiveTy::Char))) {
                    Some(FunctionExprKind::Char(u32::try_from(value.bits()).ok()?))
                } else {
                    Some(FunctionExprKind::BuiltinValue(
                        nia_function_ir::FunctionBuiltinValue::Int(value),
                    ))
                }
            }
            ConstValue::Float(value) => Some(FunctionExprKind::Float(value.to_string())),
            ConstValue::Bool(value) => Some(FunctionExprKind::Bool(value)),
            ConstValue::String(value) => Some(FunctionExprKind::String(
                value.chars().map(u32::from).collect(),
            )),
            ConstValue::Tuple(values) => {
                let TyKind::Tuple(types) = self.ty_kind(ty)?.clone() else {
                    return None;
                };
                (types.len() == values.len()).then_some(())?;
                Some(FunctionExprKind::Tuple(
                    values
                        .into_iter()
                        .zip(types)
                        .map(|(value, ty)| {
                            Some(FunctionExpr {
                                span,
                                ty,
                                kind: self.function_expr_kind_from_const_value(value, ty, span)?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                ))
            }
            ConstValue::Array(values) => {
                let TyKind::Array { elem, len } = self.ty_kind(ty)?.clone() else {
                    return None;
                };
                let expected = match len {
                    ArrayLenTy::ConstValue(value) => Some(value),
                    ArrayLenTy::ConstExpr(id) => self
                        .input
                        .program
                        .const_array_lengths(id.module_id)
                        .and_then(|lengths| lengths.get(&id).copied()),
                    _ => None,
                };
                if expected
                    .is_some_and(|expected| usize::try_from(expected).ok() != Some(values.len()))
                {
                    return None;
                }
                Some(FunctionExprKind::ArrayLiteral {
                    elems: nia_function_ir::FunctionArrayElements::List(
                        values
                            .into_iter()
                            .map(|value| {
                                Some(FunctionExpr {
                                    span,
                                    ty: elem,
                                    kind: self
                                        .function_expr_kind_from_const_value(value, elem, span)?,
                                })
                            })
                            .collect::<Option<Vec<_>>>()?,
                    ),
                })
            }
            ConstValue::Vector(values) => {
                let TyKind::Vector { elem, lanes } = self.ty_kind(ty)?.clone() else {
                    return None;
                };
                (usize::try_from(lanes).ok()? == values.len()).then_some(())?;
                let lane_ty = self.type_context.intern(TyKind::Primitive(elem));
                let mut values = values.into_iter();
                let first = values.next()?;
                let first = FunctionExpr {
                    span,
                    ty: lane_ty,
                    kind: self.function_expr_kind_from_const_value(first, lane_ty, span)?,
                };
                let mut result = FunctionExprKind::Intrinsic {
                    op: nia_ids::IntrinsicOp::Splat,
                    args: vec![first],
                };
                let usize_ty = self
                    .type_context
                    .intern(TyKind::Primitive(PrimitiveTy::Usize));
                for (index, value) in values.enumerate() {
                    let lane = FunctionExpr {
                        span,
                        ty: lane_ty,
                        kind: self.function_expr_kind_from_const_value(value, lane_ty, span)?,
                    };
                    result = FunctionExprKind::Intrinsic {
                        op: nia_ids::IntrinsicOp::InsertElement,
                        args: vec![
                            FunctionExpr {
                                span,
                                ty,
                                kind: result,
                            },
                            FunctionExpr {
                                span,
                                ty: usize_ty,
                                kind: FunctionExprKind::BuiltinValue(
                                    nia_function_ir::FunctionBuiltinValue::Usize(
                                        u64::try_from(index + 1).ok()?,
                                    ),
                                ),
                            },
                            lane,
                        ],
                    };
                }
                Some(result)
            }
            ConstValue::Optional(value) => match value {
                Some(value) => {
                    let TyKind::Optional { elem } = self.ty_kind(ty)?.clone() else {
                        return None;
                    };
                    Some(FunctionExprKind::OptionalSome {
                        expr: Box::new(FunctionExpr {
                            span,
                            ty: elem,
                            kind: self.function_expr_kind_from_const_value(*value, elem, span)?,
                        }),
                    })
                }
                None => Some(FunctionExprKind::Null),
            },
            ConstValue::ErrorUnion(value) => {
                let TyKind::ErrorUnion {
                    error,
                    value: value_ty,
                } = self.ty_kind(ty)?.clone()
                else {
                    return None;
                };
                match value {
                    Ok(value) => Some(FunctionExprKind::ErrorOk {
                        expr: Box::new(FunctionExpr {
                            span,
                            ty: value_ty,
                            kind: self
                                .function_expr_kind_from_const_value(*value, value_ty, span)?,
                        }),
                    }),
                    Err(error_value) => Some(FunctionExprKind::ErrorErr {
                        expr: Box::new(FunctionExpr {
                            span,
                            ty: error,
                            kind: self.function_expr_kind_from_const_value(
                                *error_value,
                                error,
                                span,
                            )?,
                        }),
                    }),
                }
            }
            ConstValue::Struct(values) => {
                let TyKind::Nominal {
                    def_id,
                    args,
                    const_args,
                } = self.ty_kind(ty)?.clone()
                else {
                    return None;
                };
                let signature = self.input.program.structs().get(&def_id)?.signature.clone();
                let (type_substitutions, const_substitutions) =
                    self.generic_substitutions_and_consts_for_def(def_id, &args, &const_args);
                let substitution_id = self
                    .intern_type_and_const_substitutions(&type_substitutions, &const_substitutions);
                Some(FunctionExprKind::StructLiteral {
                    def_id,
                    fields: signature
                        .fields
                        .into_iter()
                        .map(|field| {
                            let value = values.get(&field.name)?.clone();
                            let field_ty = self.instantiate_ty_with_id(field.ty, substitution_id);
                            Some(nia_function_ir::FunctionFieldInit {
                                field: Some(GlobalDefId {
                                    module_id: def_id.module_id,
                                    def_id: field.def_id,
                                }),
                                name: self.symbol_name(field.name),
                                value: FunctionExpr {
                                    span,
                                    ty: field_ty,
                                    kind: self.function_expr_kind_from_const_value(
                                        value, field_ty, span,
                                    )?,
                                },
                                span,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                })
            }
            ConstValue::Enum { variant, payload } => {
                let TyKind::Nominal {
                    def_id,
                    args,
                    const_args,
                } = self.ty_kind(ty)?.clone()
                else {
                    return None;
                };
                let signature = self.input.program.enums().get(&def_id)?.signature.clone();
                let (type_substitutions, const_substitutions) =
                    self.generic_substitutions_and_consts_for_def(def_id, &args, &const_args);
                let substitution_id = self
                    .intern_type_and_const_substitutions(&type_substitutions, &const_substitutions);
                let variant_signature = signature.variants.into_iter().find(|candidate| {
                    GlobalDefId {
                        module_id: def_id.module_id,
                        def_id: candidate.def_id,
                    } == variant
                })?;
                let fields = match (variant_signature.payload, payload) {
                    (
                        nia_item_signatures::EnumVariantPayloadSignature::Unit,
                        ConstEnumPayload::Unit,
                    ) => Vec::new(),
                    (
                        nia_item_signatures::EnumVariantPayloadSignature::Tuple(types),
                        ConstEnumPayload::Tuple(values),
                    ) if types.len() == values.len() => types
                        .into_iter()
                        .zip(values)
                        .map(|(field_ty, value)| {
                            let field_ty = self.instantiate_ty_with_id(field_ty, substitution_id);
                            Some(FunctionExpr {
                                span,
                                ty: field_ty,
                                kind: self
                                    .function_expr_kind_from_const_value(value, field_ty, span)?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                    (
                        nia_item_signatures::EnumVariantPayloadSignature::Named(fields),
                        ConstEnumPayload::Named(values),
                    ) => fields
                        .into_iter()
                        .map(|field| {
                            let value = values.get(&field.name)?.clone();
                            let field_ty = self.instantiate_ty_with_id(field.ty, substitution_id);
                            Some(FunctionExpr {
                                span,
                                ty: field_ty,
                                kind: self
                                    .function_expr_kind_from_const_value(value, field_ty, span)?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?,
                    _ => return None,
                };
                Some(FunctionExprKind::EnumVariant { variant, fields })
            }
            ConstValue::Range(value) => {
                let TyKind::Range { kind, bound } = self.ty_kind(ty)?.clone() else {
                    return None;
                };
                let bound = bound?;
                let bound_expr = |value: nia_ty::IntConst, this: &mut Self| {
                    Some(Box::new(FunctionExpr {
                        span,
                        ty: bound,
                        kind: this.function_expr_kind_from_const_value(
                            ConstValue::Int(value),
                            bound,
                            span,
                        )?,
                    }))
                };
                Some(FunctionExprKind::Range(nia_function_ir::FunctionRange {
                    start: value.start.and_then(|value| bound_expr(value, self)),
                    end: value.end.and_then(|value| bound_expr(value, self)),
                    inclusive: matches!(kind, RangeTyKind::Inclusive | RangeTyKind::ToInclusive),
                }))
            }
            ConstValue::Pointer(ConstPointerValue::Frozen {
                pointee,
                is_readonly,
                ..
            }) => {
                let TyKind::Pointer { elem, .. } = self.ty_kind(ty)?.clone() else {
                    return None;
                };
                if !matches!(self.ty_kind(elem), Some(TyKind::Array { .. })) {
                    return None;
                }
                let pointee = self.function_expr_kind_from_const_value(*pointee, elem, span)?;
                Some(FunctionExprKind::StaticArrayPointer {
                    allocation: nia_function_ir::PromotedAllocationId::new(
                        self.input.module_id,
                        span,
                    ),
                    array: Box::new(FunctionExpr {
                        span,
                        ty: elem,
                        kind: pointee,
                    }),
                    is_readonly,
                })
            }
            ConstValue::Union(value) => {
                let relocations = value
                    .relocations()
                    .iter()
                    .map(|relocation| {
                        let ConstPointerValue::Frozen {
                            origin, pointee, ..
                        } = relocation.pointer()
                        else {
                            return None;
                        };
                        let pointee_ty = relocation.pointee();
                        Some(nia_function_ir::FunctionUnionRelocation {
                            offset: relocation.offset(),
                            width: relocation.width(),
                            allocation: nia_function_ir::PromotedAllocationId::new(
                                origin.module_id().unwrap_or(self.input.module_id),
                                origin.span(),
                            ),
                            pointee: Box::new(FunctionExpr {
                                span,
                                ty: pointee_ty,
                                kind: self.function_expr_kind_from_const_value(
                                    (**pointee).clone(),
                                    pointee_ty,
                                    span,
                                )?,
                            }),
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(FunctionExprKind::UnionStorageLiteral {
                    bytes: value
                        .bytes()
                        .iter()
                        .zip(value.initialized())
                        .map(|(byte, initialized)| initialized.then_some(*byte))
                        .collect(),
                    relocations,
                })
            }
            ConstValue::Pointer(ConstPointerValue::Place { .. }) => None,
        }
    }

    fn instantiate_atomic(
        &mut self,
        atomic: nia_function_ir::FunctionAtomic,
        substitutions: TypeSubstitutionId,
    ) -> nia_function_ir::FunctionAtomic {
        match atomic {
            nia_function_ir::FunctionAtomic::Load { ty, ptr, order } => {
                nia_function_ir::FunctionAtomic::Load {
                    ty: self.instantiate_ty_with_id(ty, substitutions),
                    ptr: Box::new(self.instantiate_expr(*ptr, substitutions)),
                    order,
                }
            }
            nia_function_ir::FunctionAtomic::Store {
                ty,
                ptr,
                value,
                order,
            } => nia_function_ir::FunctionAtomic::Store {
                ty: self.instantiate_ty_with_id(ty, substitutions),
                ptr: Box::new(self.instantiate_expr(*ptr, substitutions)),
                value: Box::new(self.instantiate_expr(*value, substitutions)),
                order,
            },
            nia_function_ir::FunctionAtomic::Rmw {
                ty,
                ptr,
                op,
                value,
                order,
            } => nia_function_ir::FunctionAtomic::Rmw {
                ty: self.instantiate_ty_with_id(ty, substitutions),
                ptr: Box::new(self.instantiate_expr(*ptr, substitutions)),
                op,
                value: Box::new(self.instantiate_expr(*value, substitutions)),
                order,
            },
            nia_function_ir::FunctionAtomic::Cmpxchg {
                ty,
                ptr,
                expected,
                desired,
                success,
                failure,
                weak,
            } => nia_function_ir::FunctionAtomic::Cmpxchg {
                ty: self.instantiate_ty_with_id(ty, substitutions),
                ptr: Box::new(self.instantiate_expr(*ptr, substitutions)),
                expected: Box::new(self.instantiate_expr(*expected, substitutions)),
                desired: Box::new(self.instantiate_expr(*desired, substitutions)),
                success,
                failure,
                weak,
            },
            nia_function_ir::FunctionAtomic::Fence { order } => {
                nia_function_ir::FunctionAtomic::Fence { order }
            }
        }
    }

    pub(super) fn instantiate_callee(
        &mut self,
        callee: FunctionCallee,
        substitutions: TypeSubstitutionId,
    ) -> FunctionCallee {
        match callee {
            FunctionCallee::Tracked { callee, location } => FunctionCallee::Tracked {
                callee: Box::new(self.instantiate_callee(*callee, substitutions)),
                location,
            },
            FunctionCallee::ClosureEntry { closure_id, state } => FunctionCallee::ClosureEntry {
                closure_id,
                state: Box::new(self.instantiate_expr(*state, substitutions)),
            },
            FunctionCallee::Function(def_id) => {
                let args = self.effective_instance_type_args_for_def(def_id, substitutions);
                let const_args = self.effective_instance_const_args_for_def(def_id, substitutions);
                if let (Some(args), Some(const_args)) = (args, const_args)
                    && (!args.is_empty() || !const_args.is_empty())
                {
                    FunctionCallee::FunctionInstance {
                        def_id,
                        arg_module_id: self.current_arg_module_id(),
                        self_arg: None,
                        args,
                        const_args,
                    }
                } else {
                    FunctionCallee::Function(def_id)
                }
            }
            FunctionCallee::FunctionInstance {
                def_id,
                arg_module_id: _,
                self_arg,
                args,
                const_args,
            } => {
                let self_arg =
                    self_arg.map(|self_arg| self.instantiate_ty_with_id(self_arg, substitutions));
                let args = args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let const_args = const_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect::<Vec<_>>();
                FunctionCallee::FunctionInstance {
                    def_id,
                    arg_module_id: self.current_arg_module_id(),
                    self_arg: self.canonicalize_instance_self_arg(self_arg),
                    args: self.canonicalize_instance_args(&args),
                    const_args: const_args
                        .into_iter()
                        .map(|arg| {
                            self.instantiate_const_generic_arg_with_id(
                                &arg,
                                substitutions,
                                &mut Vec::new(),
                            )
                        })
                        .collect(),
                }
            }
            FunctionCallee::Method {
                def_id,
                arg_module_id: _,
                self_arg,
                args,
                const_args,
                receiver_kind,
                receiver,
            } => {
                let self_arg =
                    self_arg.map(|self_arg| self.instantiate_ty_with_id(self_arg, substitutions));
                let args = args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let args = if args.is_empty() {
                    self.effective_instance_type_args_for_def(def_id, substitutions)
                        .unwrap_or_default()
                } else {
                    self.canonicalize_instance_args(&args)
                };
                let const_args = const_args
                    .into_iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            &arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect();
                FunctionCallee::Method {
                    def_id,
                    arg_module_id: self.current_arg_module_id(),
                    self_arg: self.canonicalize_instance_self_arg(self_arg),
                    args,
                    const_args,
                    receiver_kind,
                    receiver: Box::new(self.instantiate_expr(*receiver, substitutions)),
                }
            }
            FunctionCallee::TraitMethod {
                trait_id,
                method_id,
                method_name,
                self_ty,
                trait_args,
                trait_const_args,
                args,
                const_args,
                receiver_kind,
                receiver,
            } => {
                let self_ty = self.instantiate_ty_with_id(self_ty, substitutions);
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let trait_const_args = trait_const_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect::<Vec<_>>();
                let args = args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let receiver = Box::new(self.instantiate_expr(*receiver, substitutions));
                let const_args = const_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect::<Vec<_>>();
                if let Some((def_id, target_args, target_const_args)) = self
                    .resolve_trait_method_impl(
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        method_id,
                        &method_name,
                        self_ty,
                    )
                {
                    let mut instance_args = target_args;
                    instance_args.extend(args);
                    let mut instance_const_args = target_const_args;
                    instance_const_args.extend(const_args);
                    FunctionCallee::Method {
                        def_id,
                        arg_module_id: self.current_arg_module_id(),
                        self_arg: None,
                        args: instance_args,
                        const_args: instance_const_args,
                        receiver_kind,
                        receiver,
                    }
                } else if self.trait_method_has_default(method_id)
                    && self.trait_method_call_is_concrete(
                        self_ty,
                        &trait_args,
                        &trait_const_args,
                        &args,
                    )
                {
                    let default_self_ty = self.default_trait_method_self_arg(
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        self_ty,
                    );
                    let mut instance_args = trait_args.clone();
                    instance_args.extend(args);
                    let mut instance_const_args = trait_const_args.clone();
                    instance_const_args.extend(const_args);
                    FunctionCallee::Method {
                        def_id: method_id,
                        arg_module_id: self.current_arg_module_id(),
                        self_arg: Some(default_self_ty),
                        args: instance_args,
                        const_args: instance_const_args,
                        receiver_kind,
                        receiver,
                    }
                } else {
                    if self.trait_method_call_requires_concrete_impl(
                        self_ty,
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        &args,
                    ) {
                        let method_name = self.symbol_name(method_name);
                        self.diagnostics
                            .push(nia_diagnostic::Diagnostic::user_error(nia_diagnostic::codes::LLVM_CODEGEN,
                                format!(
                                    "no visible implementation found for trait method call `{method_name}`"
                                ),
                            )
                            .primary(receiver.span, format!("no implementation matched `{method_name}` for this receiver"))
                            .note("the receiver became concrete during backend lowering, but no visible implementation matched the trait obligation")
                            .help("provide a matching implementation, add the required trait bound, or fix the preceding trait-resolution diagnostic")
                            .debug("trait_id", trait_id)
                            .finish());
                    }
                    FunctionCallee::TraitMethod {
                        trait_id,
                        method_id,
                        method_name,
                        self_ty,
                        trait_args,
                        trait_const_args,
                        args,
                        const_args,
                        receiver_kind,
                        receiver,
                    }
                }
            }
            FunctionCallee::TraitAssociatedFunction {
                trait_id,
                method_id,
                method_name,
                self_ty,
                trait_args,
                trait_const_args,
                args,
                const_args,
            } => {
                let self_ty = self.instantiate_ty_with_id(self_ty, substitutions);
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let trait_const_args = trait_const_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect::<Vec<_>>();
                let args = args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let const_args = const_args
                    .iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect::<Vec<_>>();
                if let Some((def_id, target_args, target_const_args)) = self
                    .resolve_trait_method_impl(
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        method_id,
                        &method_name,
                        self_ty,
                    )
                {
                    let mut instance_args = target_args;
                    instance_args.extend(args);
                    let mut instance_const_args = target_const_args;
                    instance_const_args.extend(const_args);
                    if instance_args.is_empty() && instance_const_args.is_empty() {
                        FunctionCallee::Function(def_id)
                    } else {
                        FunctionCallee::FunctionInstance {
                            def_id,
                            arg_module_id: self.current_arg_module_id(),
                            self_arg: None,
                            args: instance_args,
                            const_args: instance_const_args,
                        }
                    }
                } else if self.trait_method_has_default(method_id)
                    && self.trait_method_call_is_concrete(
                        self_ty,
                        &trait_args,
                        &trait_const_args,
                        &args,
                    )
                {
                    let default_self_ty = self.default_trait_method_self_arg(
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        self_ty,
                    );
                    let mut instance_args = trait_args.clone();
                    instance_args.extend(args);
                    let mut instance_const_args = trait_const_args.clone();
                    instance_const_args.extend(const_args);
                    FunctionCallee::FunctionInstance {
                        def_id: method_id,
                        arg_module_id: self.current_arg_module_id(),
                        self_arg: Some(default_self_ty),
                        args: instance_args,
                        const_args: instance_const_args,
                    }
                } else {
                    if self.trait_method_call_requires_concrete_impl(
                        self_ty,
                        trait_id,
                        &trait_args,
                        &trait_const_args,
                        &args,
                    ) {
                        let method_name = self.symbol_name(method_name);
                        self.diagnostics
                                .push(nia_diagnostic::Diagnostic::user_error(nia_diagnostic::codes::LLVM_CODEGEN,
                                format!(
                                    "no visible implementation found for trait associated function call `{method_name}`"
                                ),
                            )
                            .note("the concrete associated-function call has no visible implementation or usable default method")
                            .help("provide a matching implementation, add the required trait bound, or fix the preceding trait-resolution diagnostic")
                            .finish());
                    }
                    FunctionCallee::TraitAssociatedFunction {
                        trait_id,
                        method_id,
                        method_name,
                        self_ty,
                        trait_args,
                        trait_const_args,
                        args,
                        const_args,
                    }
                }
            }
            FunctionCallee::BuiltinTraitMethodCall {
                trait_id,
                method,
                self_ty,
                trait_args,
                receiver,
            } => {
                let self_ty = self.instantiate_ty_with_id(self_ty, substitutions);
                let trait_args = trait_args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect::<Vec<_>>();
                let receiver = Box::new(self.instantiate_expr(*receiver, substitutions));
                FunctionCallee::BuiltinTraitMethodCall {
                    trait_id,
                    method,
                    self_ty,
                    trait_args,
                    receiver,
                }
            }
            FunctionCallee::BuiltinMethod {
                method,
                self_ty,
                receiver,
            } => FunctionCallee::BuiltinMethod {
                method,
                self_ty: self.instantiate_ty_with_id(self_ty, substitutions),
                receiver: Box::new(self.instantiate_expr(*receiver, substitutions)),
            },
            FunctionCallee::DynamicTraitMethod {
                object_ty,
                trait_id,
                method_id,
                method_name,
                trait_args,
                trait_const_args,
                slot,
                params,
                return_type,
                receiver_kind,
                receiver,
            } => FunctionCallee::DynamicTraitMethod {
                object_ty: self.instantiate_ty_with_id(object_ty, substitutions),
                trait_id,
                method_id,
                method_name,
                trait_args: trait_args
                    .into_iter()
                    .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                    .collect(),
                trait_const_args: trait_const_args
                    .into_iter()
                    .map(|arg| {
                        self.instantiate_const_generic_arg_with_id(
                            &arg,
                            substitutions,
                            &mut Vec::new(),
                        )
                    })
                    .collect(),
                slot,
                params: params
                    .into_iter()
                    .map(|param| self.instantiate_ty_with_id(param, substitutions))
                    .collect(),
                return_type: self.instantiate_ty_with_id(return_type, substitutions),
                receiver_kind,
                receiver: Box::new(self.instantiate_expr(*receiver, substitutions)),
            },
            FunctionCallee::BuiltinOperator(operator) => FunctionCallee::BuiltinOperator(operator),
            FunctionCallee::Callable(expr) => {
                FunctionCallee::Callable(Box::new(self.instantiate_expr(*expr, substitutions)))
            }
            FunctionCallee::FunctionPointer(expr) => FunctionCallee::FunctionPointer(Box::new(
                self.instantiate_expr(*expr, substitutions),
            )),
        }
    }

    pub(super) fn instantiate_builtin_value(
        &mut self,
        value: nia_function_ir::FunctionBuiltinValue,
        substitutions: TypeSubstitutionId,
    ) -> nia_function_ir::FunctionBuiltinValue {
        match value {
            nia_function_ir::FunctionBuiltinValue::Layout { builtin, ty } => {
                let ty = self.instantiate_ty_with_id(ty, substitutions);
                if let Some(layout) = self.layout_of(ty) {
                    let value = match builtin {
                        LayoutBuiltin::Size => layout.size,
                        LayoutBuiltin::Align => layout.align,
                    };
                    nia_function_ir::FunctionBuiltinValue::Usize(value)
                } else {
                    nia_function_ir::FunctionBuiltinValue::Layout { builtin, ty }
                }
            }
            nia_function_ir::FunctionBuiltinValue::FieldOffset { ty, field } => {
                let ty = self.instantiate_ty_with_id(ty, substitutions);
                if let Some(offset) = self.field_offset(ty, field) {
                    nia_function_ir::FunctionBuiltinValue::Usize(offset)
                } else {
                    nia_function_ir::FunctionBuiltinValue::FieldOffset { ty, field }
                }
            }
            nia_function_ir::FunctionBuiltinValue::Usize(value) => {
                nia_function_ir::FunctionBuiltinValue::Usize(value)
            }
            nia_function_ir::FunctionBuiltinValue::Int(value) => {
                nia_function_ir::FunctionBuiltinValue::Int(value)
            }
        }
    }

    pub(crate) fn trait_method_has_default(&self, method_id: GlobalDefId) -> bool {
        self.trait_context
            .trait_methods_with_defaults
            .contains(&method_id)
            || self
                .shared
                .program_trait_methods_with_defaults
                .contains(&method_id)
    }

    pub(crate) fn resolve_trait_method_impl(
        &mut self,
        trait_id: GlobalDefId,
        trait_args: &[InternedTyId],
        trait_const_args: &[nia_ty::ConstGenericArg],
        trait_method_id: GlobalDefId,
        trait_method_name: &SymbolId,
        self_ty: InternedTyId,
    ) -> Option<(GlobalDefId, Vec<InternedTyId>, Vec<nia_ty::ConstGenericArg>)> {
        let self_ty = self.canonicalize_instance_arg(self_ty);
        let trait_args = self.canonicalize_instance_args(trait_args);
        let trait_const_args = trait_const_args
            .iter()
            .map(|arg| self.canonicalize_instance_const_arg(arg))
            .collect::<Vec<_>>();
        let trait_method_name = self
            .method_symbol_for_def(trait_method_id)
            .unwrap_or(*trait_method_name);
        let key = crate::ExtensionTraitMethodKey {
            trait_id: TraitId::Source(trait_id),
            method_name: trait_method_name,
        };
        if let Some(candidate) =
            self.selected_user_trait_method_impl(&key, &trait_args, &trait_const_args, self_ty)
        {
            return Some(candidate);
        }
        if let Some(pointee) = self.pointer_elem_ty(self_ty)
            && let Some(candidate) =
                self.selected_user_trait_method_impl(&key, &trait_args, &trait_const_args, pointee)
        {
            return Some(candidate);
        }
        None
    }

    pub(super) fn instantiate_place(
        &mut self,
        place: FunctionPlace,
        substitutions: TypeSubstitutionId,
    ) -> FunctionPlace {
        FunctionPlace {
            span: place.span,
            ty: self.instantiate_ty_with_id(place.ty, substitutions),
            base: match place.base {
                FunctionPlaceBase::Local(local_id) => FunctionPlaceBase::Local(local_id),
                FunctionPlaceBase::Global(def_id) => {
                    if let Some((arg_module_id, args, const_args)) =
                        self.global_instance_args_for_def(def_id, substitutions)
                    {
                        FunctionPlaceBase::GlobalInstance {
                            def_id,
                            arg_module_id,
                            args,
                            const_args,
                        }
                    } else {
                        FunctionPlaceBase::Global(def_id)
                    }
                }
                FunctionPlaceBase::GlobalInstance {
                    def_id,
                    arg_module_id: _,
                    args,
                    const_args,
                } => FunctionPlaceBase::GlobalInstance {
                    def_id,
                    arg_module_id: self.current_arg_module_id(),
                    args: {
                        let instantiated_args = args
                            .into_iter()
                            .map(|arg| self.instantiate_ty_with_id(arg, substitutions))
                            .collect::<Vec<_>>();
                        self.canonicalize_instance_args(&instantiated_args)
                    },
                    const_args: const_args
                        .into_iter()
                        .map(|arg| {
                            self.instantiate_const_generic_arg_with_id(
                                &arg,
                                substitutions,
                                &mut Vec::new(),
                            )
                        })
                        .collect(),
                },
                FunctionPlaceBase::Deref(expr) => {
                    FunctionPlaceBase::Deref(Box::new(self.instantiate_expr(*expr, substitutions)))
                }
                FunctionPlaceBase::Error => FunctionPlaceBase::Error,
            },
            elems: place
                .elems
                .into_iter()
                .map(|elem| match elem {
                    FunctionPlaceElem::Field(field) => FunctionPlaceElem::Field(field),
                    FunctionPlaceElem::TupleField(index) => FunctionPlaceElem::TupleField(index),
                    FunctionPlaceElem::Index(expr) => FunctionPlaceElem::Index(Box::new(
                        self.instantiate_expr(*expr, substitutions),
                    )),
                    FunctionPlaceElem::Error => FunctionPlaceElem::Error,
                })
                .collect(),
        }
    }

    pub(super) fn instantiate_slice_range(
        &mut self,
        range: FunctionSliceRange,
        substitutions: TypeSubstitutionId,
    ) -> FunctionSliceRange {
        FunctionSliceRange {
            start: range
                .start
                .map(|start| Box::new(self.instantiate_expr(*start, substitutions))),
            end: range
                .end
                .map(|end| Box::new(self.instantiate_expr(*end, substitutions))),
            inclusive: range.inclusive,
        }
    }

    pub(super) fn instantiate_range(
        &mut self,
        range: FunctionRange,
        substitutions: TypeSubstitutionId,
    ) -> FunctionRange {
        FunctionRange {
            start: range
                .start
                .map(|start| Box::new(self.instantiate_expr(*start, substitutions))),
            end: range
                .end
                .map(|end| Box::new(self.instantiate_expr(*end, substitutions))),
            inclusive: range.inclusive,
        }
    }

    pub(super) fn instantiate_array_elements(
        &mut self,
        elems: FunctionArrayElements,
        substitutions: TypeSubstitutionId,
    ) -> FunctionArrayElements {
        match elems {
            FunctionArrayElements::List(elems) => FunctionArrayElements::List(
                elems
                    .into_iter()
                    .map(|elem| self.instantiate_expr(elem, substitutions))
                    .collect(),
            ),
            FunctionArrayElements::Repeat { value, count } => FunctionArrayElements::Repeat {
                value: Box::new(self.instantiate_expr(*value, substitutions)),
                count: self.instantiate_array_len(count, substitutions),
            },
        }
    }
}
