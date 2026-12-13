// SPDX-License-Identifier: GPL-3.0-or-later
//! Call targets, generic substitutions and trait obligations are replayed by
//! reachability in the receiving session. Never persist an impl table index.
use super::*;
use nia_ids::BuiltinTraitMethod;
use nia_sema_ir::{
    AssociatedConstProjection, BuiltinMethod, BuiltinOperatorOp, FunctionReference,
    GenericInstantiation, ResolvedCall, SemanticTraitMethodRef,
};
use nia_symbol::ToSymbolId;

pub(super) fn write_call(
    out: &mut Vec<u8>,
    value: &ResolvedCall,
    g: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    match value {
        ResolvedCall::BuiltinFunction { builtin, type_arg } => {
            out.push(0);
            out.push(builtin.stable_tag());
            write_optional_type(out, *type_arg, g)?;
        }
        ResolvedCall::Function(id) => {
            out.push(1);
            write_global_def(out, *id, g.module_paths)?;
        }
        ResolvedCall::FunctionInstance {
            def_id,
            arg_module_id,
            args,
            const_args,
        } => {
            out.push(2);
            write_global_def(out, *def_id, g.module_paths)?;
            write_string(
                out,
                g.module_paths.get(arg_module_id).ok_or_else(unsupported)?,
            );
            write_types(out, args, g)?;
            write_const_args(out, const_args, g)?;
        }
        ResolvedCall::Method {
            def_id,
            args,
            const_args,
            receiver_kind,
        } => {
            out.push(3);
            write_global_def(out, *def_id, g.module_paths)?;
            write_types(out, args, g)?;
            write_const_args(out, const_args, g)?;
            write_optional_receiver(out, Some(*receiver_kind));
        }
        ResolvedCall::TraitMethod {
            trait_id,
            method_id,
            method_name,
            self_ty,
            trait_args,
            trait_const_args,
            args,
            const_args,
            receiver_kind,
        } => {
            out.push(4);
            write_global_def(out, *trait_id, g.module_paths)?;
            write_global_def(out, *method_id, g.module_paths)?;
            g.write_symbol(out, *method_name)?;
            write_type_index(out, g.intern(*self_ty)?);
            write_types(out, trait_args, g)?;
            write_const_args(out, trait_const_args, g)?;
            write_types(out, args, g)?;
            write_const_args(out, const_args, g)?;
            write_optional_receiver(out, Some(*receiver_kind));
        }
        ResolvedCall::TraitAssociatedFunction {
            trait_id,
            method_id,
            method_name,
            self_ty,
            trait_args,
            trait_const_args,
            args,
            const_args,
        } => {
            out.push(5);
            write_global_def(out, *trait_id, g.module_paths)?;
            write_global_def(out, *method_id, g.module_paths)?;
            g.write_symbol(out, *method_name)?;
            write_type_index(out, g.intern(*self_ty)?);
            write_types(out, trait_args, g)?;
            write_const_args(out, trait_const_args, g)?;
            write_types(out, args, g)?;
            write_const_args(out, const_args, g)?;
        }
        ResolvedCall::DynamicTraitMethod {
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
        } => {
            out.push(6);
            write_type_index(out, g.intern(*object_ty)?);
            write_trait_id(out, *trait_id, g.module_paths)?;
            write_global_def(out, *method_id, g.module_paths)?;
            g.write_symbol(out, *method_name)?;
            write_types(out, trait_args, g)?;
            write_const_args(out, trait_const_args, g)?;
            write_u64(out, *slot as u64);
            write_types(out, params, g)?;
            write_type_index(out, g.intern(*return_type)?);
            write_optional_receiver(out, Some(*receiver_kind));
        }
        ResolvedCall::BuiltinTraitMethod {
            trait_id,
            op,
            self_ty,
            trait_args,
        } => {
            out.push(7);
            out.push(builtin_trait_tag(*trait_id));
            write_u32(out, op.method().ok_or_else(unsupported)?.stable_tag());
            write_type_index(out, g.intern(*self_ty)?);
            write_types(out, trait_args, g)?;
        }
        ResolvedCall::BuiltinMethod { method, self_ty } => {
            out.push(8);
            out.push(match method {
                BuiltinMethod::SliceLen => 0,
                BuiltinMethod::SlicePtr => 1,
                BuiltinMethod::SlicePtrMut => 2,
                BuiltinMethod::Start => 3,
                BuiltinMethod::End => 4,
                BuiltinMethod::Iter => 5,
            });
            write_type_index(out, g.intern(*self_ty)?);
        }
        ResolvedCall::BuiltinTraitMethodCall {
            trait_id,
            method,
            self_ty,
            trait_args,
        } => {
            out.push(9);
            out.push(builtin_trait_tag(*trait_id));
            write_u32(out, method.stable_tag());
            write_type_index(out, g.intern(*self_ty)?);
            write_types(out, trait_args, g)?;
        }
        ResolvedCall::Closure => {
            out.push(10);
        }
        ResolvedCall::Callable => {
            out.push(11);
        }
        ResolvedCall::FunctionPointer => {
            out.push(12);
        }
    }
    Ok(())
}

pub(super) fn write_reference(
    out: &mut Vec<u8>,
    value: &FunctionReference,
    g: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    let FunctionReference {
        def_id,
        arg_module_id,
        args,
        const_args,
    } = value;
    write_global_def(out, *def_id, g.module_paths)?;
    write_string(
        out,
        g.module_paths.get(arg_module_id).ok_or_else(unsupported)?,
    );
    write_types(out, args, g)?;
    write_const_args(out, const_args, g)?;
    Ok(())
}

pub(super) fn write_instance(
    out: &mut Vec<u8>,
    value: &GenericInstantiation,
    g: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    let GenericInstantiation {
        def_id,
        self_arg,
        args,
        const_args,
        generics,
        span,
        source_def_id,
    } = value;
    write_global_def(out, *def_id, g.module_paths)?;
    write_optional_type(out, *self_arg, g)?;
    write_types(out, args, g)?;
    write_const_args(out, const_args, g)?;
    write_symbols(out, generics, g)?;
    write_span(out, *span);
    write_bool(out, source_def_id.is_some());
    if let Some(id) = source_def_id {
        write_global_def(out, *id, g.module_paths)?;
    }
    Ok(())
}

pub(super) fn write_trait_reference(
    out: &mut Vec<u8>,
    value: &SemanticTraitMethodRef,
    g: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    let SemanticTraitMethodRef {
        module_id,
        trait_id,
        method_name,
        self_ty,
        trait_args,
        trait_const_args,
    } = value;
    write_string(out, g.module_paths.get(module_id).ok_or_else(unsupported)?);
    write_trait_id(out, *trait_id, g.module_paths)?;
    match trait_id {
        // Builtin operator names need not have been interned as source tokens.
        TraitId::Builtin(id) => {
            let method = BuiltinTraitMethod::ALL
                .into_iter()
                .find(|m| m.trait_id() == *id && m.symbol_id() == *method_name)
                .ok_or_else(unsupported)?;
            write_u32(out, method.stable_tag());
        }
        TraitId::Source(_) => g.write_symbol(out, *method_name)?,
    }
    write_type_index(out, g.intern(*self_ty)?);
    write_types(out, trait_args, g)?;
    write_const_args(out, trait_const_args, g)?;
    Ok(())
}

pub(super) fn write_projection(
    out: &mut Vec<u8>,
    value: &AssociatedConstProjection,
    g: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    let AssociatedConstProjection {
        self_ty,
        trait_id,
        trait_args,
        trait_const_args,
        name,
    } = value;
    write_type_index(out, g.intern(*self_ty)?);
    write_trait_id(out, *trait_id, g.module_paths)?;
    write_types(out, trait_args, g)?;
    write_const_args(out, trait_const_args, g)?;
    g.write_symbol(out, *name)?;
    Ok(())
}

impl Context<'_> {
    pub(super) fn read_call(
        &self,
        c: &mut Cursor<&[u8]>,
        types: &[InternedTyId],
    ) -> Option<ResolvedCall> {
        let call = match read_u8(c)? {
            0 => ResolvedCall::BuiltinFunction {
                builtin: BuiltinFunction::from_stable_tag(read_u8(c)?)?,
                type_arg: read_optional_type(c, types)?,
            },
            1 => ResolvedCall::Function(read_global_def(c, self.modules)?),
            2 => ResolvedCall::FunctionInstance {
                def_id: read_global_def(c, self.modules)?,
                arg_module_id: *self.modules.get(&read_string(c, c.get_ref().len())?)?,
                args: read_types(c, types)?,
                const_args: read_const_args(c, types, &self.symbols)?,
            },
            3 => ResolvedCall::Method {
                def_id: read_global_def(c, self.modules)?,
                args: read_types(c, types)?,
                const_args: read_const_args(c, types, &self.symbols)?,
                receiver_kind: read_optional_receiver(c)??,
            },
            4 => ResolvedCall::TraitMethod {
                trait_id: read_global_def(c, self.modules)?,
                method_id: read_global_def(c, self.modules)?,
                method_name: read_symbol(c, &self.symbols)?,
                self_ty: read_type_index(c, types)?,
                trait_args: read_types(c, types)?,
                trait_const_args: read_const_args(c, types, &self.symbols)?,
                args: read_types(c, types)?,
                const_args: read_const_args(c, types, &self.symbols)?,
                receiver_kind: read_optional_receiver(c)??,
            },
            5 => ResolvedCall::TraitAssociatedFunction {
                trait_id: read_global_def(c, self.modules)?,
                method_id: read_global_def(c, self.modules)?,
                method_name: read_symbol(c, &self.symbols)?,
                self_ty: read_type_index(c, types)?,
                trait_args: read_types(c, types)?,
                trait_const_args: read_const_args(c, types, &self.symbols)?,
                args: read_types(c, types)?,
                const_args: read_const_args(c, types, &self.symbols)?,
            },
            6 => ResolvedCall::DynamicTraitMethod {
                object_ty: read_type_index(c, types)?,
                trait_id: read_trait_id(c, self.modules)?,
                method_id: read_global_def(c, self.modules)?,
                method_name: read_symbol(c, &self.symbols)?,
                trait_args: read_types(c, types)?,
                trait_const_args: read_const_args(c, types, &self.symbols)?,
                slot: usize::try_from(read_u64(c)?).ok()?,
                params: read_types(c, types)?,
                return_type: read_type_index(c, types)?,
                receiver_kind: read_optional_receiver(c)??,
            },
            7 => ResolvedCall::BuiltinTraitMethod {
                trait_id: read_builtin_trait(c)?,
                op: BuiltinOperatorOp::from_method(BuiltinTraitMethod::from_stable_tag(
                    read_u32(c)?,
                )?)?,
                self_ty: read_type_index(c, types)?,
                trait_args: read_types(c, types)?,
            },
            8 => ResolvedCall::BuiltinMethod {
                method: match read_u8(c)? {
                    0 => BuiltinMethod::SliceLen,
                    1 => BuiltinMethod::SlicePtr,
                    2 => BuiltinMethod::SlicePtrMut,
                    3 => BuiltinMethod::Start,
                    4 => BuiltinMethod::End,
                    5 => BuiltinMethod::Iter,
                    _ => return None,
                },
                self_ty: read_type_index(c, types)?,
            },
            9 => ResolvedCall::BuiltinTraitMethodCall {
                trait_id: read_builtin_trait(c)?,
                method: BuiltinTraitMethod::from_stable_tag(read_u32(c)?)?,
                self_ty: read_type_index(c, types)?,
                trait_args: read_types(c, types)?,
            },
            10 => ResolvedCall::Closure,
            11 => ResolvedCall::Callable,
            12 => ResolvedCall::FunctionPointer,
            _ => return None,
        };
        match &call {
            ResolvedCall::BuiltinTraitMethod { trait_id, op, .. }
                if op.trait_id() != Some(*trait_id) =>
            {
                None
            }
            ResolvedCall::BuiltinTraitMethodCall {
                trait_id, method, ..
            } if method.trait_id() != *trait_id => None,
            _ => Some(call),
        }
    }
    pub(super) fn read_reference(
        &self,
        c: &mut Cursor<&[u8]>,
        types: &[InternedTyId],
    ) -> Option<FunctionReference> {
        Some(FunctionReference {
            def_id: read_global_def(c, self.modules)?,
            arg_module_id: *self.modules.get(&read_string(c, c.get_ref().len())?)?,
            args: read_types(c, types)?,
            const_args: read_const_args(c, types, &self.symbols)?,
        })
    }

    pub(super) fn read_instance(
        &self,
        c: &mut Cursor<&[u8]>,
        types: &[InternedTyId],
    ) -> Option<GenericInstantiation> {
        Some(GenericInstantiation {
            def_id: read_global_def(c, self.modules)?,
            self_arg: read_optional_type(c, types)?,
            args: read_types(c, types)?,
            const_args: read_const_args(c, types, &self.symbols)?,
            generics: read_symbols(c, &self.symbols)?,
            span: read_span(c, self.len)?,
            source_def_id: if read_bool(c)? {
                Some(read_global_def(c, self.modules)?)
            } else {
                None
            },
        })
    }

    pub(super) fn read_trait_reference(
        &self,
        c: &mut Cursor<&[u8]>,
        types: &[InternedTyId],
    ) -> Option<SemanticTraitMethodRef> {
        let module_id = *self.modules.get(&read_string(c, c.get_ref().len())?)?;
        let trait_id = read_trait_id(c, self.modules)?;
        let method_name = match trait_id {
            TraitId::Builtin(id) => {
                let method = BuiltinTraitMethod::from_stable_tag(read_u32(c)?)?;
                if method.trait_id() != id {
                    return None;
                }
                method.symbol_id()
            }
            TraitId::Source(_) => read_symbol(c, &self.symbols)?,
        };
        Some(SemanticTraitMethodRef {
            module_id,
            trait_id,
            method_name,
            self_ty: read_type_index(c, types)?,
            trait_args: read_types(c, types)?,
            trait_const_args: read_const_args(c, types, &self.symbols)?,
        })
    }

    pub(super) fn read_projection(
        &self,
        c: &mut Cursor<&[u8]>,
        types: &[InternedTyId],
    ) -> Option<AssociatedConstProjection> {
        Some(AssociatedConstProjection {
            self_ty: read_type_index(c, types)?,
            trait_id: read_trait_id(c, self.modules)?,
            trait_args: read_types(c, types)?,
            trait_const_args: read_const_args(c, types, &self.symbols)?,
            name: read_symbol(c, &self.symbols)?,
        })
    }
}
