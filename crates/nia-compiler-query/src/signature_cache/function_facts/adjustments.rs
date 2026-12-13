// SPDX-License-Identifier: GPL-3.0-or-later
//! Preserve the ordered adjustment chain. Endpoints come from its steps.
use super::*;
use nia_sema_ir::{
    AddressOfCoercion, ExprAdjustment as Step, ExprAdjustmentPlan, FunctionItemToPointerCoercion,
    FunctionPointerToCallableCoercion, MutableToReadonlyCoercion, PointerArrayToSliceCoercion,
    TraitObjectCoercion, TraitObjectUpcast,
};

pub(super) fn write(
    out: &mut Vec<u8>,
    plan: &ExprAdjustmentPlan,
    g: &mut TypeGraphEncoder<'_>,
) -> io::Result<()> {
    if plan.steps.is_empty() {
        return Err(unsupported());
    }
    write_u64(out, plan.steps.len() as u64);
    let mut current = plan.source_ty;
    for &step in &plan.steps {
        if step.source_ty() != current {
            return Err(unsupported());
        }
        current = step.target_ty();
        write_type_index(out, g.intern(step.source_ty())?);
        write_type_index(out, g.intern(current)?);
        match step {
            Step::AddressOf(v) => {
                out.push(0);
                write_bool(out, v.is_readonly);
            }
            Step::FunctionItemToPointer(_) => out.push(1),
            Step::PointerArrayToSlice(v) => {
                out.push(2);
                write_type_index(out, g.intern(v.array_ty)?);
                write_bool(out, v.is_readonly);
            }
            Step::MutableToReadonly(_) => out.push(3),
            Step::FunctionPointerToCallable(_) => out.push(4),
            Step::TraitObject(v) => {
                out.push(5);
                write_type_index(out, g.intern(v.self_ty)?);
            }
            Step::TraitObjectUpcast(_) => out.push(6),
            Step::ClosureCallableView(v) => {
                if closure_id(g.type_store, v.source_ty) != Some(v.closure_id) {
                    return Err(unsupported());
                }
                out.push(7);
                write_type_index(out, g.intern(v.state_ty)?);
                write_bool(out, v.is_readonly);
            }
            Step::ClosureToFunctionPointer(v) => {
                if closure_id(g.type_store, v.closure_ty) != Some(v.closure_id) {
                    return Err(unsupported());
                }
                out.push(8);
            }
        }
    }
    if current != plan.target_ty {
        return Err(unsupported());
    }
    Ok(())
}

fn closure_id(store: &TypeStore, ty: InternedTyId) -> Option<nia_ids::ClosureId> {
    let TyKind::ClosureState { closure_id, .. } = store.get(ty)? else {
        return None;
    };
    Some(*closure_id)
}

pub(super) fn read(
    c: &mut Cursor<&[u8]>,
    types: &[InternedTyId],
    store: &TypeStore,
) -> Option<ExprAdjustmentPlan> {
    let mut steps = Vec::new();
    for _ in 0..read_len(c, MAX_SEQUENCE_LEN)? {
        let source_ty = read_type_index(c, types)?;
        let target_ty = read_type_index(c, types)?;
        if steps
            .last()
            .is_some_and(|step: &Step| step.target_ty() != source_ty)
        {
            return None;
        }
        steps.push(match read_u8(c)? {
            0 => Step::AddressOf(AddressOfCoercion {
                source_ty,
                target_ty,
                is_readonly: read_bool(c)?,
            }),
            1 => Step::FunctionItemToPointer(FunctionItemToPointerCoercion {
                function_ty: source_ty,
                pointer_ty: target_ty,
            }),
            2 => Step::PointerArrayToSlice(PointerArrayToSliceCoercion {
                pointer_ty: source_ty,
                array_ty: read_type_index(c, types)?,
                slice_ty: target_ty,
                is_readonly: read_bool(c)?,
            }),
            3 => Step::MutableToReadonly(MutableToReadonlyCoercion {
                source_ty,
                target_ty,
            }),
            4 => Step::FunctionPointerToCallable(FunctionPointerToCallableCoercion {
                function_ty: source_ty,
                callable_ty: target_ty,
            }),
            5 => Step::TraitObject(TraitObjectCoercion {
                source_ty,
                target_ty,
                self_ty: read_type_index(c, types)?,
            }),
            6 => Step::TraitObjectUpcast(TraitObjectUpcast {
                source_ty,
                target_ty,
            }),
            7 => Step::ClosureCallableView(nia_sema_ir::ClosureCallableViewCoercion {
                closure_id: closure_id(store, source_ty)?,
                source_ty,
                state_ty: read_type_index(c, types)?,
                target_ty,
                is_readonly: read_bool(c)?,
            }),
            8 => Step::ClosureToFunctionPointer(nia_sema_ir::ClosureToFunctionPointerCoercion {
                closure_id: closure_id(store, source_ty)?,
                closure_ty: source_ty,
                pointer_ty: target_ty,
            }),
            _ => return None,
        });
    }
    Some(ExprAdjustmentPlan {
        source_ty: steps.first()?.source_ty(),
        target_ty: steps.last()?.target_ty(),
        steps,
    })
}
