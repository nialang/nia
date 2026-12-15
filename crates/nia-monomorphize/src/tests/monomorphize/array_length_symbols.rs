use super::*;

#[test]
fn unresolved_array_lengths_in_symbols_are_diagnostic_not_panic() {
    let (module, errors) = parse_module("fun take[T](value: T) T { value }");
    assert!(errors.is_empty(), "{errors:?}");
    let fixture = test_fixture();
    let defs = collect_module_defs(fixture.module_id, &module).expect("collect definitions");
    let take_id = GlobalDefId {
        module_id: fixture.module_id,
        def_id: value_def(&defs, "take"),
    };
    let len_id = GlobalConstExprId {
        module_id: fixture.module_id,
        const_expr_id: ConstExprId::synthetic(0),
    };
    let elem = fixture.types.primitive(PrimitiveTy::I32);
    let array_ty = fixture.types.intern(TyKind::Array {
        len: ArrayLenTy::ConstExpr(len_id.clone()),
        elem,
    });
    let instantiations = vec![inst(take_id, vec![array_ty], Span::new(1, 2), None)];
    let mut const_expr_summaries = HashMap::new();
    const_expr_summaries.insert(
        len_id,
        ConstExprSummary {
            span: Span::new(10, 12),
            literal_array_len: None,
        },
    );

    let normalization = normalization_for();
    let const_eval = ConstCheck::default();
    let mono = collect_test_monomorphizations(
        &[mono_input(
            &defs,
            &normalization,
            &const_eval,
            &const_expr_summaries,
            &instantiations,
        )],
        &fixture.type_store,
    );

    assert_eq!(mono.instances.len(), 1);
    let decoded = nia_mangle::demangle_stable_symbol(&mono.instances[0].symbol)
        .expect("canonical monomorphization symbol");
    assert!(
        decoded
            .generic_args
            .iter()
            .any(|arg| arg.contains("len_unresolved"))
    );
    assert_eq!(mono.diagnostics.len(), 1);
    assert!(
        mono.diagnostics[0]
            .summary
            .contains("was not evaluated before monomorphization")
    );
    assert_eq!(mono.diagnostics[0].primary_span(), Some(Span::new(10, 12)));
    assert!(
        mono.diagnostics[0]
            .notes
            .iter()
            .any(|note| note.contains("concrete element count"))
    );
    assert!(
        mono.diagnostics[0]
            .help
            .iter()
            .any(|help| help.contains("compile-time constant"))
    );
}

#[test]
fn missing_source_identity_in_symbols_is_diagnostic_not_panic() {
    let (module, errors) = parse_module("fun take[T](value: T) T { value }");
    assert!(errors.is_empty(), "{errors:?}");
    let fixture = test_fixture();
    let defs = collect_module_defs(fixture.module_id, &module).expect("collect definitions");
    let take_id = GlobalDefId {
        module_id: fixture.module_id,
        def_id: value_def(&defs, "take"),
    };
    let elem = fixture.types.primitive(PrimitiveTy::I32);
    let instantiations = vec![inst(take_id, vec![elem], Span::new(1, 2), None)];
    let normalization = normalization_for();
    let const_eval = ConstCheck::default();
    let const_exprs = HashMap::new();

    let mono = collect_monomorphizations(
        &[mono_input(
            &defs,
            &normalization,
            &const_eval,
            &const_exprs,
            &instantiations,
        )],
        std::iter::empty(),
        &fixture.type_store,
        nia_layout::TargetDataLayout::LP64,
        ConstInstantiationContext::default(),
    )
    .expect("collect monomorphizations");

    assert_eq!(mono.instances.len(), 1);
    assert!(nia_mangle::demangle_stable_symbol(&mono.instances[0].symbol).is_some());
    assert_eq!(mono.diagnostics.len(), 1);
    assert!(
        mono.diagnostics[0]
            .summary
            .contains("missing source identity")
    );
}

#[test]
fn repeated_unresolved_array_length_symbol_reuses_cached_diagnostic() {
    let (module, errors) = parse_module(
        r#"
fun take[T](value: T) T { value }
fun wrap[T](value: T) T { value }
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    let fixture = test_fixture();
    let defs = collect_module_defs(fixture.module_id, &module).expect("collect definitions");
    let take_id = GlobalDefId {
        module_id: fixture.module_id,
        def_id: value_def(&defs, "take"),
    };
    let wrap_id = GlobalDefId {
        module_id: fixture.module_id,
        def_id: value_def(&defs, "wrap"),
    };
    let len_id = GlobalConstExprId {
        module_id: fixture.module_id,
        const_expr_id: ConstExprId::synthetic(0),
    };
    let elem = fixture.types.primitive(PrimitiveTy::I32);
    let array_ty = fixture.types.intern(TyKind::Array {
        len: ArrayLenTy::ConstExpr(len_id),
        elem,
    });
    let instantiations = vec![
        inst(take_id, vec![array_ty], Span::new(1, 2), None),
        inst(wrap_id, vec![array_ty], Span::new(3, 4), None),
    ];

    let normalization = normalization_for();
    let const_eval = ConstCheck::default();
    let const_exprs = HashMap::new();
    let mono = collect_test_monomorphizations(
        &[mono_input(
            &defs,
            &normalization,
            &const_eval,
            &const_exprs,
            &instantiations,
        )],
        &fixture.type_store,
    );

    assert_eq!(mono.instances.len(), 2);
    assert_eq!(mono.diagnostics.len(), 1);
}

#[test]
fn rejects_usize_instance_values_outside_the_requested_target_width() {
    let (module, errors) = parse_module("fun take[N: usize]() () {}");
    assert!(errors.is_empty(), "{errors:?}");
    let fixture = test_fixture();
    let defs = collect_module_defs(fixture.module_id, &module).expect("collect definitions");
    let take_id = GlobalDefId {
        module_id: fixture.module_id,
        def_id: value_def(&defs, "take"),
    };
    let usize_ty = fixture.types.primitive(PrimitiveTy::Usize);
    let too_wide = ConstGenericArg {
        ty: usize_ty,
        value: ConstGenericValue::Int(IntConst::unsigned((u64::from(u32::MAX) + 1).into())),
    };
    let instantiations = vec![GenericInstantiation {
        def_id: take_id,
        self_arg: None,
        args: Vec::new(),
        const_args: vec![too_wide],
        generics: vec![sym("N")],
        span: Span::new(1, 2),
        source_def_id: None,
    }];
    let normalization = normalization_for();
    let const_eval = ConstCheck::default();
    let const_exprs = HashMap::new();
    let error = collect_monomorphizations(
        &[mono_input(
            &defs,
            &normalization,
            &const_eval,
            &const_exprs,
            &instantiations,
        )],
        std::iter::once((
            fixture.module_id,
            nia_source::SourceIdentity::new("test/module.nia"),
        )),
        &fixture.type_store,
        nia_layout::TargetDataLayout {
            pointer_size: 4,
            pointer_align: 4,
            wide_scalar_align: 4,
        },
        ConstInstantiationContext::default(),
    )
    .expect_err("a 32-bit target must reject an out-of-range usize instance");
    assert!(
        error.to_string().contains("checked const argument"),
        "{error}"
    );
}
