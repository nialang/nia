use super::*;

#[test]
fn lowers_primitive_pointer_array_function_and_nominal_types() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
struct Box[T] {
value: T,
}

fun make(ptr: &u8, cb: &fun(i32) ()) [i32] {
let mut tmp: [i32; _] = [1, 2, 3];
[Box[i32] { value: 0 }; 4]
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    let append = type_store.append_for_module(module_id);
    assert!(matches!(
        type_store.get(append.intern(TyKind::Error).expect("intern error type")),
        Some(TyKind::Error)
    ));
    assert!(matches!(
        type_store.get(
            append
                .intern(TyKind::Primitive(PrimitiveTy::I8))
                .expect("intern i8 type")
        ),
        Some(TyKind::Primitive(PrimitiveTy::I8))
    ));
    assert!(
        lowered
            .type_uses
            .values()
            .any(|ty_id| matches!(type_store.get(*ty_id), Some(TyKind::Nominal { .. })))
    );
    assert!(
        lowered
            .type_uses
            .values()
            .any(|ty_id| matches!(type_store.get(*ty_id), Some(TyKind::Array { .. })))
    );
    assert!(
        lowered
            .type_uses
            .values()
            .any(|ty_id| matches!(type_store.get(*ty_id), Some(TyKind::Pointer { .. })))
    );
}

#[test]
fn lowers_const_generic_array_lengths_and_nominal_args() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
struct Buffer[T, N: usize] {
data: [T; N],
}

fun use_buffer(buf: Buffer[u8, 4]) () {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    assert!(defs.diagnostics.is_empty(), "{:?}", defs.diagnostics);
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    assert!(
        lowered
            .type_uses
            .values()
            .filter_map(|ty| type_store.get(*ty))
            .any(|ty| {
                matches!(
                    ty,
                    TyKind::Array {
                        len: ArrayLenTy::GenericParam(name),
                        ..
                    } if *name == sym("N")
                )
            })
    );
    assert!(
        lowered
            .type_uses
            .values()
            .filter_map(|ty| type_store.get(*ty))
            .any(|ty| {
                matches!(
                    ty,
                    TyKind::Nominal { const_args, .. }
                        if matches!(
                            const_args.as_slice(),
                            [ConstGenericArg {
                                value: ConstGenericValue::Int(value),
                                ..
                            }] if value.bits() == 4
                        )
                )
            })
    );
}

#[test]
fn lowers_interleaved_type_and_const_alias_arguments() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
type Mixed[T, N: usize, U] = ([T; N], U);
fun consume(value: Mixed[u8, 4, u16]) () {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);

    let ItemKind::Function(function) = &module.items[1].kind else {
        panic!("expected function");
    };
    let mixed_ty = function.params[0].ty.as_ref().expect("parameter type");
    let lowered_mixed = lowered
        .ty_for_key(&mixed_ty.node_key)
        .expect("lowered Mixed type");
    let Some(TyKind::Nominal {
        args, const_args, ..
    }) = type_store.get(lowered_mixed)
    else {
        panic!("expected nominal Mixed type");
    };
    assert!(matches!(
        args.as_slice(),
        [first, second]
            if type_store.get(*first) == Some(&TyKind::Primitive(PrimitiveTy::U8))
                && type_store.get(*second) == Some(&TyKind::Primitive(PrimitiveTy::U16))
    ));
    assert!(matches!(
        const_args.as_slice(),
        [ConstGenericArg {
            value: ConstGenericValue::Int(value),
            ..
        }] if value.bits() == 4
    ));
}

#[test]
fn lowers_external_const_generic_parameter_types_in_their_defining_module() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let defining_module_id = module_ids.allocate().expect("allocate module ID");
    let consuming_module_id = module_ids.allocate().expect("allocate module ID");
    let (defining_module, defining_errors) = parse_module(
        r#"
pub struct Packet[T, N: usize, U] {
    marker: T,
    values: [U; N],
}
"#,
    );
    assert!(defining_errors.is_empty(), "{defining_errors:?}");
    let defining_defs =
        collect_module_defs(defining_module_id, &defining_module).expect("collect definitions");
    let packet_id = defining_defs
        .module_scope
        .types
        .get(&sym("Packet"))
        .expect("Packet definition");

    let (consuming_module, consuming_errors) = parse_module(
        r#"
fun consume(packet: Packet[u8, 2, u16]) () {}
"#,
    );
    assert!(consuming_errors.is_empty(), "{consuming_errors:?}");
    let consuming_defs =
        collect_module_defs(consuming_module_id, &consuming_module).expect("collect definitions");
    let mut resolved = resolve_module_types(&consuming_module, &consuming_defs);
    let ItemKind::Function(function) = &consuming_module.items[0].kind else {
        panic!("expected function");
    };
    let packet_ty = function.params[0]
        .ty
        .as_ref()
        .expect("packet parameter type");
    resolved.node_type_names.insert(
        packet_ty.node_key.site().clone(),
        TypeNameResolution::External(GlobalDefId {
            module_id: defining_module_id,
            def_id: packet_id,
        }),
    );

    let program_defs = HashMap::from([
        (defining_module_id, Arc::new(defining_defs)),
        (consuming_module_id, Arc::new(consuming_defs.clone())),
    ]);
    let program_defs_by_module = |module_id| program_defs.get(&module_id).cloned();
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let lowered = lower_module_types_with_context(
        consuming_module_id,
        &consuming_module,
        &resolved,
        TypeLoweringContext::from_program_defs(
            &type_store,
            ProgramDefsContext {
                defs: Some(&program_defs_by_module),
            },
        ),
    )
    .expect("lower consuming module types");
    let lowered_packet = lowered
        .ty_for_key(&packet_ty.node_key)
        .expect("lowered Packet type");
    let Some(TyKind::Nominal { const_args, .. }) = type_store.get(lowered_packet) else {
        panic!("expected nominal Packet type");
    };
    let [const_arg] = const_args.as_slice() else {
        panic!("expected one const argument");
    };
    assert_eq!(
        type_store.get(const_arg.ty),
        Some(&TyKind::Primitive(PrimitiveTy::Usize))
    );
}

#[test]
fn lowers_trait_associated_type_shorthand_to_projection() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
trait Writer {
type Error;

fun write(& self) Error!();
}

enum BufferError: i32 {
Bad = 1,
_,
}

struct Sink {}

extend Sink : Writer {
type Error = BufferError;

fun write(& self) Error!() {
    _ = self;
    !()
}
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    let shorthand_projections = lowered
        .type_uses
        .values()
        .filter(|ty_id| {
            matches!(
                type_store.get(**ty_id),
                Some(TyKind::Projection { name, .. }) if *name == sym("Error")
            )
        })
        .count();
    assert!(shorthand_projections >= 2, "{:?}", lowered.type_uses);
}

#[test]
fn lowers_slice_extend_target_to_slice_pointee() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
extend[T] [T] {
fun len2(& self) usize {
    self.len()
}
}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    let nia_ast::ItemKind::Extend(extend) = &module.items[0].kind else {
        panic!("expected extend");
    };
    let target_ty = lowered
        .ty_for_key(&extend.target.node_key)
        .expect("expected lowered extend target");
    assert!(matches!(
        type_store.get(target_ty),
        Some(TyKind::SlicePointee { .. })
    ));
}

#[test]
fn lowers_callable_interfaces_and_views_with_distinct_identity() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module(
        r#"
type Callback = Fun(i32, bool) i32;
type Reordered = Fun(bool, i32) i32;
type CallbackRef = &Fun(i32, bool) i32;
type CallbackMut = &mut Fun(i32, bool) i32;
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);

    let callable_pointees = lowered
        .type_uses
        .values()
        .copied()
        .filter(|ty| matches!(type_store.get(*ty), Some(TyKind::CallablePointee { .. })))
        .collect::<Vec<_>>();
    assert_eq!(callable_pointees.len(), 2);
    assert_ne!(callable_pointees[0], callable_pointees[1]);

    let callable_views = lowered
        .type_uses
        .values()
        .copied()
        .filter(|ty| matches!(type_store.get(*ty), Some(TyKind::Callable { .. })))
        .collect::<Vec<_>>();
    assert_eq!(callable_views.len(), 2);
    assert_ne!(callable_views[0], callable_views[1]);
    assert!(callable_views.iter().any(|ty| matches!(
        type_store.get(*ty),
        Some(TyKind::Callable {
            is_readonly: true,
            ..
        })
    )));
    assert!(callable_views.iter().any(|ty| matches!(
        type_store.get(*ty),
        Some(TyKind::Callable {
            is_readonly: false,
            ..
        })
    )));
}

#[test]
fn rejects_bare_callable_interfaces_in_value_positions() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let (module, errors) = parse_module("fun invoke(callback: Fun(i32) i32) {}");
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(module_id, &module).expect("collect definitions");
    let resolved = resolve_module_types(&module, &defs);
    let (type_store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.iter().any(|diagnostic| {
        diagnostic
            .summary
            .contains("callable interface types are unsized")
    }));
    assert!(
        lowered
            .type_uses
            .values()
            .any(|ty| matches!(type_store.get(*ty), Some(TyKind::CallablePointee { .. })))
    );
}

#[test]
fn projection_arguments_follow_the_owning_parameter_kind() {
    let ids = ModuleIdAllocator::new().unwrap();
    let id = ids.allocate().unwrap();
    let (module, errors) = parse_module(
        r#"
trait Source { type Item; const Count:usize; }
struct Packet[N:usize,T] { items:[T;N] }
fun read[X](x:Packet[[X as Source]::Count,[X as Source]::Item]) () where X:Source {}
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(id, &module).unwrap();
    let resolved = resolve_module_types(&module, &defs);
    assert!(
        resolved.diagnostics.is_empty(),
        "{:?}",
        resolved.diagnostics
    );
    let (store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(lowered.diagnostics.is_empty(), "{:?}", lowered.diagnostics);
    let ItemKind::Function(f) = &module.items[2].kind else {
        panic!()
    };
    let ty = lowered
        .ty_for_key(&f.params[0].ty.as_ref().unwrap().node_key)
        .unwrap();
    let Some(TyKind::Nominal {
        args, const_args, ..
    }) = store.get(ty)
    else {
        panic!()
    };
    assert!(
        matches!(args.as_slice(),[ty] if matches!(store.get(*ty),Some(TyKind::Projection{..})))
    );
    let [
        ConstGenericArg {
            value: ConstGenericValue::ConstExpr(expr),
            ..
        },
    ] = const_args.as_slice()
    else {
        panic!()
    };
    let ExprKind::Qualified { lhs, .. } = &lowered.const_exprs[expr].kind else {
        panic!()
    };
    let ExprKind::TraitTarget { ty, trait_ref } = &lhs.kind else {
        panic!()
    };
    let subject = lowered.ty_for_key(&ty.node_key).unwrap();
    assert!(
        matches!(store.get(subject), Some(TyKind::GenericParam(_))),
        "{:?}",
        store.get(subject)
    );
    let owner = lowered.ty_for_key(&trait_ref.node_key).unwrap();
    assert!(
        matches!(store.get(owner), Some(TyKind::Nominal { .. })),
        "{:?}",
        store.get(owner)
    );
}

#[test]
fn malformed_nominal_arguments_do_not_leave_partial_layout_roots() {
    let ids = ModuleIdAllocator::new().unwrap();
    let id = ids.allocate().unwrap();
    let (module, errors) = parse_module(
        "struct Packet[N:usize,T] { items:[T;N] } fun bad(x:Packet[&i32,i32],y:Packet[2,3]) () {}",
    );
    assert!(errors.is_empty(), "{errors:?}");
    let defs = collect_module_defs(id, &module).unwrap();
    let resolved = resolve_module_types(&module, &defs);
    let (store, lowered) = lower_test_module(&module, &defs, &resolved);
    assert!(!lowered.diagnostics.is_empty());
    let ItemKind::Function(f) = &module.items[1].kind else {
        panic!()
    };
    for param in &f.params {
        let ty = lowered
            .ty_for_key(&param.ty.as_ref().unwrap().node_key)
            .unwrap();
        assert_eq!(store.get(ty), Some(&TyKind::Error));
    }
}
