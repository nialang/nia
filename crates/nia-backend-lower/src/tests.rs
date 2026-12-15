// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use nia_abi_check::check_module_abi;
use nia_body_check::{BodyCheckInput, check_module_bodies_with_program_signatures_and_layouts};
use nia_defs::{DefKind, VisibleExtensionMethod, VisibleExtensionMethods, collect_module_defs};
use nia_flow_check::check_module_flow;
use nia_function_ir::{
    FunctionArrayElements, FunctionBlockId, FunctionExpr, FunctionExprKind, FunctionOp,
    FunctionTerminator,
};
use nia_function_lower::{FunctionTypeContext, lower_function_body};
use nia_ids::{DefId, GlobalDefId, LocalId, ModuleIdAllocator};
use nia_item_signatures::{
    ItemSignatureInput, ItemSignatureSource, ProgramFunctionSignature, collect_item_signatures,
};
use nia_item_tree::{ActiveModuleItemTree, ModuleItemTree};
use nia_layout::TargetDataLayout;
use nia_local_resolve::resolve_module_locals;
use nia_node_id::NodeOriginTable;
use nia_parser::parse_module_with_symbols;
use nia_program_signatures::{ProgramSignatureContext, ProgramSignatureLookup};
use nia_sema_ir::SemanticUseTable;
use nia_source::SourcePath;
use nia_static_ir::StaticInit;
use nia_symbol::SymbolId;
use nia_symbol_table::SymbolTable;
use nia_type_lower::{
    ProgramDefsContext, TypeLowering, TypeLoweringContext, lower_module_types_with_context,
};
use nia_type_normalize::normalize_module_types;
use nia_type_resolve::resolve_module_types_with_symbols;
use nia_value_resolve::resolve_module_values;
use std::collections::HashMap;
use std::sync::Arc;

trait TestTypeStoreAppend {
    fn test_intern(&self, kind: nia_ty::TyKind) -> nia_ids::InternedTyId;
    fn test_primitive(&self, primitive: nia_ty::PrimitiveTy) -> nia_ids::InternedTyId;
}

impl TestTypeStoreAppend for nia_ty::TypeStoreAppend {
    fn test_intern(&self, kind: nia_ty::TyKind) -> nia_ids::InternedTyId {
        self.intern(kind).expect("intern backend-lower test type")
    }

    fn test_primitive(&self, primitive: nia_ty::PrimitiveTy) -> nia_ids::InternedTyId {
        self.primitive(primitive)
            .expect("intern primitive backend-lower test type")
    }
}

mod test_fixture;
use test_fixture::*;
mod test_assertions;
use test_assertions::*;
mod program_signature_fixture;
use program_signature_fixture::*;
mod program_facts_fixture;
use program_facts_fixture::*;
mod lowering_pipeline;
use lowering_pipeline::*;
mod lowering_wrappers;
use lowering_wrappers::*;

#[test]
fn vtable_owner_payloads_match_semantic_integer_consts() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let ty = type_store
        .append_for_module(module_id)
        .test_primitive(nia_ty::PrimitiveTy::I32);
    let trait_id = nia_ids::TraitId::Source(GlobalDefId {
        module_id,
        def_id: DefId(1),
    });
    let key = BackendTraitObjectVtableKey {
        self_ty: ty,
        object_ty: ty,
    };
    let signed = nia_ty::ConstGenericArg {
        ty,
        value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::signed_bits(7)),
    };
    let unsigned = nia_ty::ConstGenericArg {
        ty,
        value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(7)),
    };
    let left = BackendTraitObjectVtable {
        key: key.clone(),
        trait_id,
        trait_args: vec![ty],
        trait_const_args: vec![signed.clone()],
        entries: vec![],
        span: nia_span::Span::default(),
    };
    let right = BackendTraitObjectVtable {
        key,
        trait_id,
        trait_args: vec![ty],
        trait_const_args: vec![unsigned],
        entries: vec![],
        span: nia_span::Span::default(),
    };

    assert!(backend_vtable_payloads_match(
        &type_store,
        &HashMap::new(),
        &left,
        &right
    ));
    let mut conflicting = right;
    conflicting.trait_id = nia_ids::TraitId::Builtin(nia_ids::BuiltinTrait::Sized);
    assert!(!backend_vtable_payloads_match(
        &type_store,
        &HashMap::new(),
        &left,
        &conflicting
    ));
}

#[test]
fn vtable_owner_payloads_match_structural_array_layout_operands() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let module_id = module_ids.allocate().expect("allocate module ID");
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let append = type_store.append_for_module(module_id);
    let u8_ty = append.test_primitive(nia_ty::PrimitiveTy::U8);
    let i32_ty = append.test_primitive(nia_ty::PrimitiveTy::I32);
    let usize_ty = append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let nominal_def = GlobalDefId {
        module_id,
        def_id: DefId(2),
    };
    let signed_arg = nia_ty::ConstGenericArg {
        ty: usize_ty,
        value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::signed_bits(7)),
    };
    let unsigned_arg = nia_ty::ConstGenericArg {
        ty: usize_ty,
        value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(7)),
    };
    let left_operand = append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: vec![i32_ty],
        const_args: vec![signed_arg],
    });
    let right_operand = append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: vec![i32_ty],
        const_args: vec![unsigned_arg],
    });
    let left_array = append.test_intern(nia_ty::TyKind::Array {
        len: nia_ty::ArrayLenTy::Builtin {
            builtin: nia_ty::LayoutBuiltin::Size,
            ty: left_operand,
        },
        elem: u8_ty,
    });
    let right_array = append.test_intern(nia_ty::TyKind::Array {
        len: nia_ty::ArrayLenTy::Builtin {
            builtin: nia_ty::LayoutBuiltin::Size,
            ty: right_operand,
        },
        elem: u8_ty,
    });
    let trait_id = nia_ids::TraitId::Source(nominal_def);
    let left = BackendTraitObjectVtable {
        key: BackendTraitObjectVtableKey {
            self_ty: left_array,
            object_ty: left_array,
        },
        trait_id,
        trait_args: vec![left_array],
        trait_const_args: vec![],
        entries: vec![],
        span: nia_span::Span::default(),
    };
    let right = BackendTraitObjectVtable {
        key: BackendTraitObjectVtableKey {
            self_ty: right_array,
            object_ty: right_array,
        },
        trait_id,
        trait_args: vec![right_array],
        trait_const_args: vec![],
        entries: vec![],
        span: nia_span::Span::default(),
    };

    assert!(backend_vtable_payloads_match(
        &type_store,
        &HashMap::new(),
        &left,
        &right
    ));
}

#[test]
fn vtable_owner_matches_evaluated_const_expression_array_lengths() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let left_module = module_ids.allocate().expect("allocate module ID");
    let right_module = module_ids.allocate().expect("allocate module ID");
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let left_append = type_store.append_for_module(left_module);
    let right_append = type_store.append_for_module(right_module);
    let left_u8 = left_append.test_primitive(nia_ty::PrimitiveTy::U8);
    let right_u8 = right_append.test_primitive(nia_ty::PrimitiveTy::U8);
    let left_expr = nia_ids::GlobalConstExprId {
        module_id: left_module,
        const_expr_id: nia_ids::ConstExprId::synthetic(1),
    };
    let right_expr = nia_ids::GlobalConstExprId {
        module_id: right_module,
        const_expr_id: nia_ids::ConstExprId::synthetic(2),
    };
    let left_array = left_append.test_intern(nia_ty::TyKind::Array {
        len: nia_ty::ArrayLenTy::ConstExpr(left_expr.clone()),
        elem: left_u8,
    });
    let right_array = right_append.test_intern(nia_ty::TyKind::Array {
        len: nia_ty::ArrayLenTy::ConstExpr(right_expr.clone()),
        elem: right_u8,
    });
    let key = |ty| BackendTraitObjectVtableKey {
        self_ty: ty,
        object_ty: ty,
    };
    let left = key(left_array);
    let right = key(right_array);
    let lengths = HashMap::from([(left_expr.clone(), 4), (right_expr.clone(), 4)]);

    assert!(backend_vtable_keys_match(
        &type_store,
        &lengths,
        &left,
        &right
    ));

    let nominal_def = GlobalDefId {
        module_id: left_module,
        def_id: DefId(90),
    };
    let left_usize = left_append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let right_usize = right_append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let left_nominal = left_append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: left_usize,
            value: nia_ty::ConstGenericValue::ConstExpr(left_expr.clone()),
        }],
    });
    let right_nominal = right_append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: right_usize,
            value: nia_ty::ConstGenericValue::ConstExpr(right_expr.clone()),
        }],
    });
    assert!(backend_vtable_keys_match(
        &type_store,
        &lengths,
        &key(left_nominal),
        &key(right_nominal),
    ));
    let unresolved_expr = nia_ids::GlobalConstExprId {
        module_id: right_module,
        const_expr_id: nia_ids::ConstExprId::synthetic(3),
    };
    let unresolved_nominal = right_append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: right_usize,
            value: nia_ty::ConstGenericValue::ConstExpr(unresolved_expr),
        }],
    });
    assert!(!backend_vtable_keys_match(
        &type_store,
        &lengths,
        &key(left_nominal),
        &key(unresolved_nominal),
    ));
}

#[test]
fn vtable_owner_deduplicates_semantically_equal_rebuilt_keys() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let left_module = module_ids.allocate().expect("allocate module ID");
    let right_module = module_ids.allocate().expect("allocate module ID");
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let left_append = type_store.append_for_module(left_module);
    let right_append = type_store.append_for_module(right_module);
    let left_i32 = left_append.test_primitive(nia_ty::PrimitiveTy::I32);
    let right_i32 = right_append.test_primitive(nia_ty::PrimitiveTy::I32);
    let left_usize = left_append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let right_usize = right_append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let nominal_def = GlobalDefId {
        module_id: left_module,
        def_id: DefId(91),
    };
    let left_object = left_append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: left_usize,
            value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::signed(7)),
        }],
    });
    let right_object = right_append.test_intern(nia_ty::TyKind::Nominal {
        def_id: nominal_def,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: right_usize,
            value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(7)),
        }],
    });
    let trait_id = nia_ids::TraitId::Source(nominal_def);
    let vtable = |self_ty, object_ty| nia_backend_ir::BackendTraitObjectVtable {
        key: BackendTraitObjectVtableKey { self_ty, object_ty },
        trait_id,
        trait_args: Vec::new(),
        trait_const_args: Vec::new(),
        entries: Vec::new(),
        span: nia_span::Span::default(),
    };
    let empty_layouts = || nia_backend_ir::BackendLayouts {
        target: TargetDataLayout::LP64,
        types: Vec::new(),
        structs: Vec::new(),
        unions: Vec::new(),
        enums: Vec::new(),
        enum_instances: Vec::new(),
        struct_instances: Vec::new(),
        union_instances: Vec::new(),
    };
    let empty_module =
        |id: nia_ids::ModuleId,
         source_identity: &str,
         table: Vec<nia_backend_ir::BackendTraitObjectVtable>| {
            nia_backend_ir::BackendModule {
                id,
                source_identity: nia_source::SourceIdentity::new(source_identity),
                symbol_package_identity: "test/package@0".into(),
                name: source_identity.to_string(),
                trap_locations: None,
                const_eval: nia_backend_ir::BackendConstFacts::default(),
                layouts: empty_layouts(),
                structs: Vec::new(),
                unions: Vec::new(),
                struct_instances: Vec::new(),
                union_instances: Vec::new(),
                enums: Vec::new(),
                globals: Vec::new(),
                global_instances: Vec::new(),
                functions: Vec::new(),
                function_instances: Vec::new(),
                closure_entries: Vec::new(),
                trait_object_vtables: table,
                generic_instantiations: Vec::new(),
            }
        };
    let mut modules = vec![
        empty_module(right_module, "b", vec![vtable(right_i32, right_object)]),
        empty_module(left_module, "a", vec![vtable(left_i32, left_object)]),
    ];

    assert!(assign_unique_vtable_owners(&mut modules, &type_store).is_empty());

    assert!(modules[0].trait_object_vtables.is_empty());
    assert_eq!(modules[1].trait_object_vtables.len(), 1);

    let mut conflicting = modules[1].trait_object_vtables[0].clone();
    conflicting.trait_id = nia_ids::TraitId::Builtin(nia_ids::BuiltinTrait::Sized);
    modules[0].trait_object_vtables.push(conflicting);
    let diagnostics = assign_unique_vtable_owners(&mut modules, &type_store);
    assert_eq!(diagnostics.len(), 1);
    assert!(
        diagnostics[0]
            .summary
            .contains("conflicting backend trait-object")
    );
}

#[test]
fn aggregate_owner_deduplicates_semantically_equal_instance_keys() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let left_module = module_ids.allocate().expect("allocate module ID");
    let right_module = module_ids.allocate().expect("allocate module ID");
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let left_append = type_store.append_for_module(left_module);
    let right_append = type_store.append_for_module(right_module);
    let left_i32 = left_append.test_primitive(nia_ty::PrimitiveTy::I32);
    let right_i32 = right_append.test_primitive(nia_ty::PrimitiveTy::I32);
    let left_usize = left_append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let right_usize = right_append.test_primitive(nia_ty::PrimitiveTy::Usize);
    let def_id = GlobalDefId {
        module_id: left_module,
        def_id: DefId(92),
    };
    let left_arg = left_append.test_intern(nia_ty::TyKind::Nominal {
        def_id,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: left_usize,
            value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::signed(5)),
        }],
    });
    let right_arg = right_append.test_intern(nia_ty::TyKind::Nominal {
        def_id,
        args: Vec::new(),
        const_args: vec![nia_ty::ConstGenericArg {
            ty: right_usize,
            value: nia_ty::ConstGenericValue::Int(nia_ty::IntConst::unsigned(5)),
        }],
    });
    let field_id = GlobalDefId {
        module_id: left_module,
        def_id: DefId(93),
    };
    let field = |ty| nia_backend_ir::BackendField {
        def_id: field_id,
        name: SymbolId::EMPTY,
        ty,
        span: nia_span::Span::default(),
    };
    let instance = |args, field_ty, symbol: &str| nia_backend_ir::BackendStructInstance {
        def_id,
        name: SymbolId::EMPTY,
        args: vec![args],
        const_args: Vec::new(),
        symbol: symbol.to_string(),
        fields: vec![field(field_ty)],
        is_extern: false,
        span: nia_span::Span::default(),
    };
    let empty_layouts = || nia_backend_ir::BackendLayouts {
        target: TargetDataLayout::LP64,
        types: Vec::new(),
        structs: Vec::new(),
        unions: Vec::new(),
        enums: Vec::new(),
        enum_instances: Vec::new(),
        struct_instances: Vec::new(),
        union_instances: Vec::new(),
    };
    let module = |id: nia_ids::ModuleId,
                  source_identity: &str,
                  instances: Vec<nia_backend_ir::BackendStructInstance>| {
        nia_backend_ir::BackendModule {
            id,
            source_identity: nia_source::SourceIdentity::new(source_identity),
            symbol_package_identity: "test/package@0".into(),
            name: source_identity.to_string(),
            trap_locations: None,
            const_eval: nia_backend_ir::BackendConstFacts::default(),
            layouts: empty_layouts(),
            structs: Vec::new(),
            unions: Vec::new(),
            struct_instances: instances,
            union_instances: Vec::new(),
            enums: Vec::new(),
            globals: Vec::new(),
            global_instances: Vec::new(),
            functions: Vec::new(),
            function_instances: Vec::new(),
            closure_entries: Vec::new(),
            trait_object_vtables: Vec::new(),
            generic_instantiations: Vec::new(),
        }
    };
    let mut modules = vec![
        module(
            right_module,
            "b",
            vec![instance(right_arg, right_i32, "instance")],
        ),
        module(
            left_module,
            "a",
            vec![instance(left_arg, left_i32, "instance")],
        ),
    ];

    assert!(assign_unique_aggregate_instance_owners(&mut modules, &type_store).is_empty());

    assert!(modules[0].struct_instances.is_empty());
    assert_eq!(modules[1].struct_instances.len(), 1);

    let mut conflicting = modules[1].struct_instances[0].clone();
    conflicting.symbol = "conflicting-instance".to_string();
    modules[0].struct_instances.push(conflicting);
    let diagnostics = assign_unique_aggregate_instance_owners(&mut modules, &type_store);
    assert_eq!(diagnostics.len(), 1);
    assert!(
        diagnostics[0]
            .summary
            .contains("conflicting backend struct instance")
    );
}

#[test]
fn aggregate_owner_deduplicates_enum_layouts_and_rejects_conflicts() {
    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let first_module = module_ids.allocate().expect("allocate module ID");
    let second_module = module_ids.allocate().expect("allocate module ID");
    let type_store = nia_ty::TypeStore::new().expect("create type store");
    let first_i32 = type_store
        .append_for_module(first_module)
        .test_primitive(nia_ty::PrimitiveTy::I32);
    let second_i32 = type_store
        .append_for_module(second_module)
        .test_primitive(nia_ty::PrimitiveTy::I32);
    let def_id = GlobalDefId {
        module_id: first_module,
        def_id: DefId(94),
    };
    let first_key = nia_backend_ir::BackendStructInstanceKey {
        def_id,
        args: vec![first_i32],
        const_args: Vec::new(),
    };
    let second_key = nia_backend_ir::BackendStructInstanceKey {
        def_id,
        args: vec![second_i32],
        const_args: Vec::new(),
    };
    let layout = nia_layout::EnumLayout {
        layout: nia_layout::TypeLayout { size: 4, align: 4 },
        tag: nia_layout::TypeLayout { size: 1, align: 1 },
        payload_offset: None,
        variants: Vec::new(),
    };
    let module = |id: nia_ids::ModuleId,
                  source_identity: &str,
                  enum_instances: Vec<(
        nia_backend_ir::BackendStructInstanceKey,
        nia_layout::EnumLayout,
    )>| {
        nia_backend_ir::BackendModule {
            id,
            source_identity: nia_source::SourceIdentity::new(source_identity),
            symbol_package_identity: "test/package@0".into(),
            name: source_identity.to_string(),
            trap_locations: None,
            const_eval: nia_backend_ir::BackendConstFacts::default(),
            layouts: nia_backend_ir::BackendLayouts {
                target: TargetDataLayout::LP64,
                types: Vec::new(),
                structs: Vec::new(),
                unions: Vec::new(),
                enums: Vec::new(),
                enum_instances,
                struct_instances: Vec::new(),
                union_instances: Vec::new(),
            },
            structs: Vec::new(),
            unions: Vec::new(),
            struct_instances: Vec::new(),
            union_instances: Vec::new(),
            enums: Vec::new(),
            globals: Vec::new(),
            global_instances: Vec::new(),
            functions: Vec::new(),
            function_instances: Vec::new(),
            closure_entries: Vec::new(),
            trait_object_vtables: Vec::new(),
            generic_instantiations: Vec::new(),
        }
    };
    let mut modules = vec![
        module(
            second_module,
            "b",
            vec![(second_key.clone(), layout.clone())],
        ),
        module(first_module, "a", vec![(first_key, layout.clone())]),
    ];

    assert!(assign_unique_aggregate_instance_owners(&mut modules, &type_store).is_empty());
    assert!(modules[0].layouts.enum_instances.is_empty());
    assert_eq!(modules[1].layouts.enum_instances.len(), 1);

    let mut conflicting = layout;
    conflicting.layout.size += 1;
    modules[0]
        .layouts
        .enum_instances
        .push((second_key, conflicting));
    let diagnostics = assign_unique_aggregate_instance_owners(&mut modules, &type_store);
    assert_eq!(diagnostics.len(), 1);
    assert!(
        diagnostics[0]
            .summary
            .contains("conflicting backend enum instance")
    );
}

mod cfg_and_scalar_passes;
mod diagnostics;
mod finalization_contracts;
mod inlining_and_cross_function;
mod local_optimizations;
mod lowering;
mod reachability_and_instances;
mod static_initializers;
