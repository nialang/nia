// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::ConstValue;
use nia_ty::ConstGenericValue;

#[test]
fn symbolic_local_aliases_are_facts_before_body_checking() {
    let fixture = check_source(
        r#"
fun lengths[N: usize]() usize {
    const M = N;
    const K: usize = M;
    let bytes: [u8; K] = [0; M];
    K
}
fun flags[N: bool]() bool { const M = N; M }
"#,
    );
    assert!(
        fixture.checked.diagnostics.is_empty(),
        "{:?}",
        fixture.checked.diagnostics
    );
    assert_eq!(fixture.checked.symbolic_locals.len(), 3);
    assert_eq!(fixture.checked.symbolic_const_exprs.len(), 1);
    assert!(
        fixture.checked.symbolic_const_exprs.values().all(
            |arg| matches!(arg.value, ConstGenericValue::GenericParam(name) if name == sym("N"))
        )
    );
    for (id, arg) in fixture.checked.symbolic_locals.iter() {
        assert_eq!(arg.value, ConstGenericValue::GenericParam(sym("N")));
        assert!(!fixture.checked.values.contains_key(&ConstKey::Local(*id)));
        assert!(!fixture.checked.failed.contains(&ConstKey::Local(*id)));
    }
    assert!(
        fixture.checked.symbolic_locals.values().any(
            |arg| fixture.type_store.get(arg.ty) == Some(&TyKind::Primitive(PrimitiveTy::Bool))
        )
    );
}

#[test]
fn const_function_locals_execute_with_each_invocations_substitution() {
    let fixture = check_source(
        r#"
const fun length[N: usize]() usize { const M = N; M }
const A: usize = length[3]();
const B: usize = length[7]();
"#,
    );
    assert!(
        fixture.checked.diagnostics.is_empty(),
        "{:?}",
        fixture.checked.diagnostics
    );
    let values = fixture
        .checked
        .values
        .iter()
        .filter_map(|(key, value)| matches!(key, ConstKey::Global(_)).then_some(value))
        .collect::<Vec<_>>();
    assert!(
        values
            .iter()
            .any(|value| matches!(value, ConstValue::Int(n) if n.bits() == 3)),
        "{values:?}"
    );
    assert!(
        values
            .iter()
            .any(|value| matches!(value, ConstValue::Int(n) if n.bits() == 7)),
        "{values:?}"
    );
}

#[test]
fn extension_const_parameters_have_their_declared_type_in_local_aliases() {
    let fixture = check_source(
        r#"
struct Buffer[N: usize] {}
extend[N: usize] Buffer[N] {
    fun length() usize { const M = N; M }
}
trait Flag[B: bool] {
    fun flag() bool { const M = B; M }
}
"#,
    );
    assert!(
        fixture.checked.diagnostics.is_empty(),
        "{:?}",
        fixture.checked.diagnostics
    );
    assert_eq!(fixture.checked.symbolic_locals.len(), 2);
    assert!(
        fixture.checked.symbolic_locals.values().any(
            |arg| fixture.type_store.get(arg.ty) == Some(&TyKind::Primitive(PrimitiveTy::Bool))
        )
    );
    assert!(
        fixture
            .checked
            .symbolic_locals
            .values()
            .any(|arg| fixture.type_store.get(arg.ty)
                == Some(&TyKind::Primitive(PrimitiveTy::Usize)))
    );
}

#[test]
fn associated_const_array_lengths_remain_symbolic_until_instantiation() {
    use nia_const_ir::{ConstNameResolution, ResolvedConstExpr};
    use nia_ty::{AssociatedConstProjection, ConstComputationKind, TraitId};

    check_source_with_input(
        "trait Measure[A] { const Value: A; } fun echo[T](value: [u8; 3]) () {}",
        |input| {
            let module_id = input.defs.module_id;
            let append = input.type_store.append_for_module(module_id);
            let usize_ty = append.primitive(PrimitiveTy::Usize).unwrap();
            let subject = append.intern(TyKind::GenericParam(sym("T"))).unwrap();
            let projection = AssociatedConstProjection {
                trait_id: TraitId::Source(GlobalDefId {
                    module_id,
                    def_id: *input.signatures.traits.keys().next().unwrap(),
                }),
                self_ty: subject,
                trait_args: vec![usize_ty],
                trait_const_args: vec![],
                name: sym("Value"),
            };
            // Inject the resolved term at a real type site. Collecting trait
            // projections from syntax belongs to the compiler query tests.
            let (id, site) = input.lowered.const_exprs.iter().next().unwrap();
            let mut module = input.module.clone();
            module.insert_const_expr(
                id.clone(),
                ResolvedConstExpr::name(
                    site.span,
                    ConstNameResolution::AssociatedConstProjection(projection.clone()),
                ),
            );
            let lengths = crate::compute_module_const_array_lengths(ConstInput {
                module: &module,
                ..input
            })
            .unwrap();
            assert!(lengths.diagnostics.is_empty(), "{:?}", lengths.diagnostics);
            assert!(!lengths.values.contains_key(id));
            let arg = &lengths.symbolic[id];
            assert_eq!(
                input.type_store.get(arg.ty),
                Some(&TyKind::Primitive(PrimitiveTy::Usize))
            );
            let ConstGenericValue::Computation(term) = &arg.value else {
                panic!("expected a deferred projection, got {arg:?}")
            };
            assert_eq!(term.kind, ConstComputationKind::AssociatedConst(projection));
        },
    );
}
