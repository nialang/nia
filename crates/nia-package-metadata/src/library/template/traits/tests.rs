// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::{Binder, Binding, Bound, Op, Predicate, tests::bindings};
use super::*;

fn fixture() -> (Template, Trait) {
    let param = vec![Op::Param { index: 0 }];
    let ty = vec![Op::Primitive { ty: Scalar::Usize }];
    let root = Template {
        name: Some("read".into()),
        binders: vec![Binder::Type],
        parameters: vec![param.clone()],
        result: ty.clone(),
        predicates: vec![Predicate {
            subject: param.clone(),
            bounds: vec![Bound {
                target: TraitRef::Declared { slot: 0 },
                arguments: vec![],
                bindings: vec![Binding {
                    name: "Item".into(),
                    ty,
                }],
            }],
        }],
        body: vec![
            param[0].clone(),
            Op::Argument { index: 0 },
            Op::Dispatch {
                types: 0,
                constants: 0,
                slot: 0,
                method: 0,
                values: 0,
            },
        ],
    };
    let decl = Trait {
        name: "Read".into(),
        binders: vec![],
        predicates: vec![],
        associated: vec!["Item".into()],
        associated_values: vec![],
        methods: vec![Method {
            binders: vec![],
            name: "get".into(),
            receiver: Receiver::Value,
            predicates: vec![],
            parameters: vec![],
            result: vec![
                Op::SelfType,
                Op::Projection {
                    slot: 0,
                    associated: 0,
                    arguments: 0,
                },
            ],
        }],
        supertraits: vec![],
        defaults: vec![],
        implementations: vec![],
    };
    (root, decl)
}

#[test]
fn dispatch_requires_an_exact_bound_and_declared_method() {
    let (root, decl) = fixture();
    let check = |t: &Template| bindings(std::slice::from_ref(t), std::slice::from_ref(&decl));
    check(&root).unwrap();
    let mut invalid = root.clone();
    invalid.predicates[0].bounds[0].bindings.clear();
    assert!(check(&invalid).is_err());
    for op in [
        Op::Dispatch {
            types: 0,
            constants: 0,
            slot: 1,
            method: 0,
            values: 0,
        },
        Op::Dispatch {
            types: 0,
            constants: 0,
            slot: 0,
            method: 1,
            values: 0,
        },
        Op::Dispatch {
            types: 0,
            constants: 0,
            slot: 0,
            method: 0,
            values: u32::MAX,
        },
    ] {
        invalid = root.clone();
        invalid.body[2] = op;
        assert!(check(&invalid).is_err());
    }
    invalid = root.clone();
    invalid.body[0] = Op::Primitive { ty: Scalar::Usize };
    assert!(check(&invalid).is_err());
    let mut invalid = decl.clone();
    invalid.methods[0].result = vec![
        Op::SelfType,
        Op::Projection {
            slot: 0,
            associated: u32::MAX,
            arguments: 0,
        },
    ];
    assert!(bindings(std::slice::from_ref(&root), &[invalid]).is_err());
    let mut invalid = decl.clone();
    invalid.methods[0].name = "x() {}".into();
    assert!(bindings(&[root], &[invalid]).is_err());
}

#[test]
fn serialized_method_predicate_records_are_required() {
    let method = Method {
        binders: vec![],
        name: "get".into(),
        receiver: Receiver::Value,
        predicates: vec![],
        parameters: vec![],
        result: vec![Op::Primitive { ty: Scalar::Usize }],
    };
    let encoded = toml::to_string(&method).unwrap();
    let missing_binders = encoded.replacen("binders = []\n", "", 1);
    assert!(toml::from_str::<Method>(&missing_binders).is_err());
    assert!(encoded.contains("predicates = []"));
    let missing = encoded.replacen("predicates = []\n", "", 1);
    assert_ne!(missing, encoded);
    assert!(toml::from_str::<Method>(&missing).is_err());

    let body = MethodBody {
        method: 0,
        predicates: vec![],
        body: vec![],
    };
    let encoded = toml::to_string(&body).unwrap();
    assert!(encoded.contains("predicates = []"));
    let missing = encoded.replacen("predicates = []\n", "", 1);
    assert_ne!(missing, encoded);
    assert!(toml::from_str::<MethodBody>(&missing).is_err());
}

#[test]
fn implementation_methods_must_preserve_declared_where_predicates() {
    let (root, mut decl) = fixture();
    let predicate = Predicate {
        subject: vec![Op::SelfType],
        bounds: vec![Bound {
            target: TraitRef::Builtin {
                tag: nia_ids::BuiltinTrait::Sized.stable_tag(),
            },
            arguments: vec![],
            bindings: vec![],
        }],
    };
    decl.methods[0].predicates = vec![predicate.clone()];
    decl.implementations.push(Implementation {
        binders: vec![],
        predicates: vec![],
        subject: vec![Op::Primitive { ty: Scalar::Usize }],
        arguments: vec![],
        associated: vec![vec![Op::Primitive { ty: Scalar::Usize }]],
        associated_values: vec![],
        bodies: vec![MethodBody {
            method: 0,
            predicates: vec![predicate.clone()],
            body: vec![Op::Literal { value: 13 }],
        }],
    });
    bindings(std::slice::from_ref(&root), std::slice::from_ref(&decl)).unwrap();

    let mut invalid = decl.clone();
    invalid.implementations[0].bodies[0].predicates.clear();
    assert!(bindings(std::slice::from_ref(&root), &[invalid]).is_err());

    let mut invalid = decl;
    invalid.implementations[0].bodies[0].predicates[0].subject =
        vec![Op::Primitive { ty: Scalar::Usize }];
    assert!(bindings(std::slice::from_ref(&root), &[invalid]).is_err());
}

#[test]
fn associated_projection_requires_a_matching_bound_and_member() {
    let (mut root, decl) = fixture();
    root.predicates[0].bounds[0].bindings.clear();
    root.result = vec![
        Op::Param { index: 0 },
        Op::Projection {
            slot: 0,
            associated: 0,
            arguments: 0,
        },
    ];
    bindings(std::slice::from_ref(&root), std::slice::from_ref(&decl)).unwrap();

    let mut invalid = root.clone();
    invalid.result[1] = Op::Projection {
        slot: 1,
        associated: 0,
        arguments: 0,
    };
    assert!(bindings(std::slice::from_ref(&invalid), std::slice::from_ref(&decl)).is_err());
    invalid = root.clone();
    invalid.result[1] = Op::Projection {
        slot: 0,
        associated: u32::MAX,
        arguments: 0,
    };
    assert!(bindings(std::slice::from_ref(&invalid), std::slice::from_ref(&decl)).is_err());
    invalid = root.clone();
    invalid.result[1] = Op::Projection {
        slot: 0,
        associated: 0,
        arguments: 1,
    };
    assert!(bindings(std::slice::from_ref(&invalid), std::slice::from_ref(&decl)).is_err());
    let mut invalid = root;
    invalid.predicates.clear();
    assert!(bindings(std::slice::from_ref(&invalid), std::slice::from_ref(&decl)).is_err());
}

#[test]
fn associated_projection_survives_direct_template_calls() {
    let (mut root, decl) = fixture();
    root.parameters = vec![vec![
        Op::Param { index: 0 },
        Op::Projection {
            slot: 0,
            associated: 0,
            arguments: 0,
        },
    ]];
    root.result = root.parameters[0].clone();
    root.body = vec![
        Op::Param { index: 0 },
        Op::Argument { index: 0 },
        Op::Call {
            target: 1,
            types: 1,
            constants: 0,
            values: 1,
        },
    ];
    let helper = Template {
        name: None,
        binders: vec![Binder::Type],
        predicates: root.predicates.clone(),
        parameters: root.parameters.clone(),
        result: root.result.clone(),
        body: vec![Op::Argument { index: 0 }],
    };
    bindings(&[root, helper], &[decl]).unwrap();
}

#[test]
fn associated_const_projection_round_trips_types_and_requires_a_bound() {
    let parameter = |index| Op::Param { index };
    let mut decl = Trait {
        name: "Measure".into(),
        binders: vec![Binder::Type],
        predicates: vec![],
        associated: vec![],
        associated_values: vec![AssociatedValue {
            name: "Value".into(),
            ty: MemberType::Parameter { index: 0 },
        }],
        methods: vec![],
        supertraits: vec![],
        defaults: vec![],
        implementations: vec![],
    };
    let implementation = Implementation {
        binders: vec![],
        predicates: vec![],
        subject: vec![Op::Primitive { ty: Scalar::Usize }],
        arguments: vec![vec![Op::Primitive { ty: Scalar::Usize }]],
        associated: vec![],
        associated_values: vec![vec![Op::Literal { value: 7 }]],
        bodies: vec![],
    };
    decl.implementations.push(implementation.clone());
    let root = Template {
        name: Some("value".into()),
        binders: vec![Binder::Type, Binder::Type],
        predicates: vec![Predicate {
            subject: vec![parameter(0)],
            bounds: vec![Bound {
                target: TraitRef::Declared { slot: 0 },
                arguments: vec![vec![parameter(1)]],
                bindings: vec![],
            }],
        }],
        parameters: vec![],
        result: vec![parameter(1)],
        body: vec![
            parameter(0),
            parameter(1),
            Op::ConstProjection {
                slot: 0,
                associated: 0,
                arguments: 1,
            },
        ],
    };
    let serialized = toml::to_string(&decl).unwrap();
    let decoded: Trait = toml::from_str(&serialized).unwrap();
    assert_eq!(decoded, decl);
    let generated = bindings(std::slice::from_ref(&root), &[decoded]).unwrap();
    assert!(generated.contains("pub trait Measure[nia_query_g0] {\nconst Value: nia_query_g0;"));
    assert!(generated.contains("[nia_query_g0 as Measure[nia_query_g1]]::Value"));
    assert!(generated.contains("const Value: usize = 7usize;"));

    for (predicate, projection) in [
        (
            root.predicates.clone(),
            Op::ConstProjection {
                slot: 0,
                associated: 1,
                arguments: 1,
            },
        ),
        (Vec::new(), root.body[2].clone()),
        (
            root.predicates.clone(),
            Op::ConstProjection {
                slot: 0,
                associated: 0,
                arguments: 0,
            },
        ),
    ] {
        let invalid = Template {
            predicates: predicate,
            body: vec![parameter(0), parameter(1), projection],
            ..root.clone()
        };
        assert!(bindings(&[invalid], std::slice::from_ref(&decl)).is_err());
    }
    let invalid_decl = Trait {
        associated_values: vec![AssociatedValue {
            name: "Value".into(),
            ty: MemberType::Parameter { index: 1 },
        }],
        ..decl.clone()
    };
    assert!(bindings(std::slice::from_ref(&root), &[invalid_decl]).is_err());
    let invalid_impl = Implementation {
        associated_values: vec![vec![Op::Integer {
            ty: Scalar::I32,
            negative: false,
            high: 0,
            low: 7,
        }]],
        ..implementation
    };
    let mut invalid_decl = decl;
    invalid_decl.implementations[0] = invalid_impl;
    assert!(bindings(&[root], &[invalid_decl]).is_err());
}

#[test]
fn associated_const_array_lengths_require_a_usize_projection_and_bound() {
    let subject = vec![Op::Param { index: 0 }];
    let projection = Op::ConstProjection {
        slot: 0,
        associated: 0,
        arguments: 0,
    };
    let array = vec![
        Op::Primitive { ty: Scalar::U8 },
        Op::Param { index: 0 },
        projection,
        Op::Array,
    ];
    let template = Template {
        name: Some("array".into()),
        binders: vec![Binder::Type],
        predicates: vec![Predicate {
            subject: subject.clone(),
            bounds: vec![Bound {
                target: TraitRef::Declared { slot: 0 },
                arguments: vec![],
                bindings: vec![],
            }],
        }],
        parameters: vec![array.clone()],
        result: array,
        body: vec![Op::Argument { index: 0 }],
    };
    let decl = Trait {
        name: "Measure".into(),
        binders: vec![],
        predicates: vec![],
        associated: vec![],
        associated_values: vec![AssociatedValue {
            name: "Value".into(),
            ty: MemberType::Primitive { ty: Scalar::Usize },
        }],
        methods: vec![],
        supertraits: vec![],
        defaults: vec![],
        implementations: vec![],
    };
    let generated = bindings(std::slice::from_ref(&template), std::slice::from_ref(&decl))
        .expect("type-position projection is a symbolic array length");
    assert!(generated.contains("[u8; [nia_query_g0 as Measure]::Value]"));

    let invalid_projection = |projection| {
        let array = vec![
            Op::Primitive { ty: Scalar::U8 },
            Op::Param { index: 0 },
            projection,
            Op::Array,
        ];
        Template {
            parameters: vec![array.clone()],
            result: array,
            ..template.clone()
        }
    };
    for projection in [
        Op::ConstProjection {
            slot: 1,
            associated: 0,
            arguments: 0,
        },
        Op::ConstProjection {
            slot: 0,
            associated: u32::MAX,
            arguments: 0,
        },
        Op::ConstProjection {
            slot: 0,
            associated: 0,
            arguments: 1,
        },
    ] {
        assert!(
            bindings(
                &[invalid_projection(projection)],
                std::slice::from_ref(&decl)
            )
            .is_err()
        );
    }
    let mut missing_bound = template.clone();
    missing_bound.predicates.clear();
    assert!(bindings(&[missing_bound], std::slice::from_ref(&decl)).is_err());

    let wrong_type = Trait {
        associated_values: vec![AssociatedValue {
            name: "Value".into(),
            ty: MemberType::Primitive { ty: Scalar::U8 },
        }],
        ..decl
    };
    assert!(bindings(std::slice::from_ref(&template), &[wrong_type]).is_err());
}

#[test]
fn implementation_bodies_validate_helper_calls_and_signatures() {
    let (root, mut decl) = fixture();
    let helper = Template {
        name: None,
        binders: vec![],
        predicates: vec![],
        parameters: vec![root.result.clone()],
        result: root.result.clone(),
        body: vec![Op::Argument { index: 0 }],
    };
    let functions = [root, helper];
    let check = |d: &Trait| bindings(&functions, std::slice::from_ref(d));
    let implementation = Implementation {
        binders: vec![],
        predicates: vec![],
        subject: vec![Op::Primitive { ty: Scalar::Usize }],
        arguments: vec![],
        associated: vec![vec![Op::Primitive { ty: Scalar::Usize }]],
        associated_values: vec![],
        bodies: vec![MethodBody {
            method: 0,
            predicates: vec![],
            body: vec![
                Op::Argument { index: 0 },
                Op::Call {
                    target: 1,
                    types: 0,
                    constants: 0,
                    values: 1,
                },
            ],
        }],
    };
    decl.implementations.push(implementation.clone());
    let decoded: Trait = toml::from_str(&toml::to_string(&decl).unwrap()).unwrap();
    assert_eq!(decoded, decl);
    check(&decoded).unwrap();
    for bad in [
        Implementation {
            bodies: vec![MethodBody {
                method: u32::MAX,
                predicates: vec![],
                body: vec![],
            }],
            ..implementation.clone()
        },
        Implementation {
            bodies: vec![],
            ..implementation.clone()
        },
        Implementation {
            associated: vec![vec![Op::Primitive { ty: Scalar::Bool }]],
            ..implementation.clone()
        },
        Implementation {
            subject: vec![Op::Primitive { ty: Scalar::Bool }],
            ..implementation.clone()
        },
    ] {
        let mut invalid = decl.clone();
        invalid.implementations[0] = bad;
        assert!(check(&invalid).is_err());
    }
    decl.implementations.push(implementation);
    assert!(check(&decl).is_err());
}

#[test]
fn generic_defaults_check_binders_and_override_slots() {
    let (root, mut decl) = fixture();
    decl.methods[0].result = vec![Op::SelfType];
    let mut root = root;
    root.result = root.parameters[0].clone();
    let check = |d: &Trait| bindings(std::slice::from_ref(&root), std::slice::from_ref(d));
    let body = MethodBody {
        method: 0,
        predicates: vec![],
        body: vec![Op::Argument { index: 0 }],
    };
    decl.defaults.push(body.clone());
    let param = Op::Param { index: 0 };
    decl.implementations.push(Implementation {
        binders: vec![Binder::Type],
        predicates: vec![],
        subject: vec![param.clone(), param.clone(), Op::TupleType { fields: 2 }],
        arguments: vec![],
        associated: vec![vec![param.clone()]],
        associated_values: vec![],
        bodies: vec![],
    });
    check(&decl).unwrap();
    let mut invalid = decl.clone();
    invalid.defaults.push(body.clone());
    assert!(check(&invalid).is_err());
    invalid = decl.clone();
    invalid.implementations[0].binders.clear();
    assert!(check(&invalid).is_err());
    decl.implementations[0].bodies.push(body.clone());
    check(&decl).unwrap();
    decl.implementations[0].bodies.push(body);
    assert!(check(&decl).is_err());
}

#[test]
fn supertrait_bounds_expand_and_reject_cycles_or_conflicts() {
    let param = vec![Op::Param { index: 0 }];
    let item = vec![Op::Primitive { ty: Scalar::I32 }];
    let parent = Trait {
        name: "Base".into(),
        binders: vec![],
        predicates: vec![],
        associated: vec!["Item".into()],
        associated_values: vec![],
        methods: vec![Method {
            binders: vec![],
            name: "get".into(),
            receiver: Receiver::Value,
            predicates: vec![],
            parameters: vec![],
            result: vec![
                Op::SelfType,
                Op::Projection {
                    slot: 1,
                    associated: 0,
                    arguments: 0,
                },
            ],
        }],
        supertraits: vec![],
        defaults: vec![],
        implementations: vec![],
    };
    let child = Trait {
        name: "Child".into(),
        binders: vec![],
        predicates: vec![],
        associated: vec![],
        associated_values: vec![],
        methods: vec![],
        supertraits: vec![Bound {
            target: TraitRef::Declared { slot: 1 },
            arguments: vec![],
            bindings: vec![Binding {
                name: "Item".into(),
                ty: item.clone(),
            }],
        }],
        defaults: vec![],
        implementations: vec![],
    };
    let root = Template {
        name: Some("read".into()),
        binders: vec![Binder::Type],
        parameters: vec![param.clone()],
        result: item.clone(),
        predicates: vec![Predicate {
            subject: param.clone(),
            bounds: vec![Bound {
                target: TraitRef::Declared { slot: 0 },
                arguments: vec![],
                bindings: vec![],
            }],
        }],
        body: vec![
            param[0].clone(),
            Op::Argument { index: 0 },
            Op::Dispatch {
                types: 0,
                constants: 0,
                slot: 1,
                method: 0,
                values: 0,
            },
        ],
    };
    bindings(
        std::slice::from_ref(&root),
        &[child.clone(), parent.clone()],
    )
    .unwrap();
    let mut cycle = child.clone();
    cycle.supertraits.push(Bound {
        target: TraitRef::Declared { slot: 0 },
        arguments: vec![],
        bindings: vec![],
    });
    assert!(bindings(std::slice::from_ref(&root), &[cycle, parent.clone()]).is_err());
    let mut conflict = root.clone();
    conflict.predicates[0].bounds.push(Bound {
        target: TraitRef::Declared { slot: 1 },
        arguments: vec![],
        bindings: vec![Binding {
            name: "Item".into(),
            ty: vec![Op::Primitive { ty: Scalar::Bool }],
        }],
    });
    assert!(bindings(std::slice::from_ref(&conflict), &[child, parent]).is_err());
}

#[test]
fn associated_value_initializers_reject_runtime_operations_and_cycles() {
    let (root, mut decl) = fixture();
    let usize_ty = Op::Primitive { ty: Scalar::Usize };
    decl.associated_values = vec![AssociatedValue {
        name: "Width".into(),
        ty: MemberType::Primitive { ty: Scalar::Usize },
    }];
    let mut implementation = Implementation {
        binders: vec![],
        predicates: vec![],
        subject: vec![usize_ty.clone()],
        arguments: vec![],
        associated: vec![vec![usize_ty.clone()]],
        associated_values: vec![vec![Op::Literal { value: 9 }]],
        bodies: vec![MethodBody {
            method: 0,
            predicates: vec![],
            body: vec![Op::Argument { index: 0 }],
        }],
    };
    let check = |implementation: &Implementation| {
        let mut d = decl.clone();
        d.implementations.push(implementation.clone());
        bindings(std::slice::from_ref(&root), &[d])
    };
    check(&implementation).unwrap();
    for invalid in [
        vec![
            usize_ty.clone(),
            Op::ConstProjection {
                slot: 0,
                associated: 0,
                arguments: 0,
            },
        ],
        vec![
            Op::Literal { value: 1 },
            Op::Literal { value: 2 },
            Op::Tuple { fields: 2 },
            Op::TupleField { index: 0 },
        ],
        vec![Op::Constant { index: 0 }],
        vec![Op::Argument { index: 0 }],
    ] {
        implementation.associated_values[0] = invalid;
        assert!(check(&implementation).is_err(), "{implementation:?}");
    }
}

#[test]
fn scalar_template_literals_round_trip_every_bit_and_validate_the_declared_range() {
    let int = |ty, negative, magnitude: u128| Op::Integer {
        ty,
        negative,
        high: (magnitude >> 64) as u64,
        low: magnitude as u64,
    };
    let scope = Scope::new(&[], Context::host());
    let decode = |op| scope.decode(&[op], &[], &Constraints::default(), &[]);
    for op in [
        int(Scalar::I128, true, 1u128 << 127),
        int(Scalar::U128, false, u128::MAX),
        Op::Float {
            ty: Scalar::F64,
            bits: (-0.0f64).to_bits(),
        },
        Op::Literal { value: u64::MAX },
        Op::Char { value: 0x1f680 },
    ] {
        let text = toml::to_string(&op).unwrap();
        assert_eq!(toml::from_str::<Op>(&text).unwrap(), op);
        assert!(decode(op.clone()).is_ok());
    }
    for op in [
        int(Scalar::I8, true, 129),
        int(Scalar::I8, false, 128),
        int(Scalar::U8, false, 256),
        int(Scalar::I128, false, 1u128 << 127),
        int(Scalar::U32, true, 1),
        int(Scalar::I64, true, 0),
        Op::Char { value: 0xd800 },
        Op::Float {
            ty: Scalar::F32,
            bits: u64::MAX,
        },
        Op::Float {
            ty: Scalar::F64,
            bits: f64::NAN.to_bits(),
        },
    ] {
        assert!(decode(op.clone()).is_err(), "{op:?}");
    }
}

#[test]
fn override_predicates_use_trait_arguments_once_in_every_position() {
    let (_, mut decl) = fixture();
    decl.binders = vec![Binder::Type; 2];
    decl.methods[0].result = vec![Op::Primitive { ty: Scalar::Usize }];
    let param = |index| vec![Op::Param { index }];
    let predicate = Predicate {
        subject: param(0),
        bounds: vec![Bound {
            target: TraitRef::Builtin {
                tag: nia_ids::BuiltinTrait::Add.stable_tag(),
            },
            arguments: vec![param(1)],
            bindings: vec![Binding {
                name: "Output".into(),
                ty: param(0),
            }],
        }],
    };
    decl.methods[0].predicates.push(predicate.clone());
    decl.implementations.push(Implementation {
        binders: vec![Binder::Type, Binder::Type],
        predicates: vec![],
        subject: vec![
            Op::Param { index: 0 },
            Op::Param { index: 1 },
            Op::TupleType { fields: 2 },
        ],
        arguments: vec![param(1), param(0)],
        associated: vec![vec![Op::Primitive { ty: Scalar::Usize }]],
        associated_values: vec![],
        bodies: vec![MethodBody {
            method: 0,
            predicates: vec![predicate],
            body: vec![Op::Literal { value: 13 }],
        }],
    });
    let render = |decl: &Trait| declarations(std::slice::from_ref(decl), &[], Context::host());
    let code = render(&decl).unwrap();
    assert!(
        code.contains("where nia_query_g1: Add[nia_query_g0, Output = nia_query_g1]"),
        "{code}"
    );
    let implementation = &mut decl.implementations[0];
    implementation.binders.clear();
    implementation.subject = vec![Op::Primitive { ty: Scalar::Usize }];
    implementation.arguments = vec![
        vec![Op::Primitive { ty: Scalar::I32 }],
        vec![Op::Primitive { ty: Scalar::U8 }],
    ];
    let code = render(&decl).unwrap();
    assert!(code.contains("where i32: Add[u8, Output = i32]"), "{code}");
}

#[test]
fn inherited_bounds_instantiate_layout_operands_and_limit_expansion() {
    let (_, mut parent) = fixture();
    parent.binders = vec![Binder::Type];
    let (_, mut child) = fixture();
    child.name = "Child".into();
    child.binders = vec![Binder::Type];
    let byte = Op::Primitive { ty: Scalar::U8 };
    child.supertraits.push(Bound {
        target: TraitRef::Declared { slot: 0 },
        arguments: vec![vec![
            byte.clone(),
            Op::Param { index: 0 },
            Op::Layout {
                builtin: nia_ids::LayoutBuiltin::Size.stable_tag(),
            },
            Op::Array,
        ]],
        bindings: vec![],
    });
    let traits = [parent, child];
    let target = Context::host();
    let instantiate = |arg| {
        Constraints::decode(
            &Scope::new(&[], target),
            &[Predicate {
                subject: vec![byte.clone()],
                bounds: vec![Bound {
                    target: TraitRef::Declared { slot: 1 },
                    arguments: vec![arg],
                    bindings: vec![],
                }],
            }],
            &traits,
        )
    };
    let constraints = instantiate(vec![Op::Primitive { ty: Scalar::I32 }]).unwrap();
    assert_eq!(
        constraints.entries[1].arguments[0].spelling(),
        "[u8; std::builtin::size[i32]()]"
    );
    let mut wide = vec![byte.clone(); 64];
    wide.push(Op::TupleType { fields: 64 });
    let mut arg = Vec::new();
    for _ in 0..3 {
        arg.extend(wide.iter().cloned());
    }
    arg.extend(vec![byte.clone(); 56]);
    arg.push(Op::TupleType { fields: 56 });
    arg.push(Op::TupleType { fields: 4 });
    assert_eq!(arg.len(), 253);
    instantiate(arg.clone()).unwrap();
    arg.insert(0, byte.clone());
    *arg.last_mut().unwrap() = Op::TupleType { fields: 5 };
    assert_eq!(
        instantiate(arg).err().unwrap(),
        "expanded template type too large"
    );
    let mut deep = vec![byte.clone()];
    for _ in 0..30 {
        deep.extend([Op::Literal { value: 1 }, Op::Array]);
    }
    assert_eq!(
        instantiate(deep).err().unwrap(),
        "template expression too deep"
    );
}

#[test]
fn supertrait_expansion_shares_the_direct_bound_budget() {
    let (_, mut child) = fixture();
    let bound = |slot| Bound {
        target: TraitRef::Declared { slot },
        arguments: vec![],
        bindings: vec![],
    };
    child.supertraits = (1..=64).map(bound).collect();
    let mut traits = vec![child];
    traits.extend((1..=64).map(|_| fixture().1));
    let check = |traits: &[Trait]| {
        Constraints::decode(
            &Scope::new(&[], Context::host()),
            &[Predicate {
                subject: vec![Op::Primitive { ty: Scalar::I32 }],
                bounds: vec![bound(0)],
            }],
            traits,
        )
        .map(|facts| facts.entries.len())
    };
    assert_eq!(
        check(&traits).unwrap_err(),
        "invalid number of template bounds"
    );
    traits[0].supertraits.pop();
    assert_eq!(check(&traits).unwrap(), 64);
}

#[test]
fn dispatch_checks_method_binders_before_decoding_arguments() {
    let (mut root, mut decl) = fixture();
    let method = &mut decl.methods[0];
    method.binders = vec![Binder::Type, Binder::Usize, Binder::Type];
    method.parameters = vec![vec![
        Op::Param { index: 0 },
        Op::Constant { index: 1 },
        Op::Array,
    ]];
    method.result = vec![Op::Param { index: 2 }];
    let byte = Op::Primitive { ty: Scalar::U8 };
    let len = Op::Literal { value: 2 };
    let word = Op::Primitive { ty: Scalar::Usize };
    root.parameters
        .push(vec![byte.clone(), len.clone(), Op::Array]);
    let dispatch = |types, constants| Op::Dispatch {
        slot: 0,
        method: 0,
        types,
        constants,
        values: 1,
    };
    root.body = vec![
        Op::Param { index: 0 },
        byte.clone(),
        word.clone(),
        len,
        Op::Argument { index: 0 },
        Op::Argument { index: 1 },
        dispatch(2, 1),
    ];
    let check =
        |r: &Template, d: &Trait| bindings(std::slice::from_ref(r), std::slice::from_ref(d));
    let code = check(&root, &decl).unwrap();
    assert!(
        code.contains("get[u8, 2usize, usize](nia_query_arg1)"),
        "{code}"
    );
    for (index, bad) in [
        (6, dispatch(1, 2)),
        (6, dispatch(u32::MAX, 1)),
        (3, word.clone()),
        (3, Op::Literal { value: 3 }),
        (1, word),
        (2, byte),
    ] {
        let mut broken = root.clone();
        broken.body[index] = bad;
        assert!(check(&broken, &decl).is_err());
    }
    for bad in [
        vec![Op::Param { index: 1 }],
        vec![Op::Param { index: 3 }],
        vec![dispatch(2, 1)],
        vec![Op::Argument { index: 0 }],
    ] {
        let mut broken = decl.clone();
        broken.methods[0].result = bad;
        assert!(check(&root, &broken).is_err());
    }
    decl.methods[0].binders = vec![Binder::Type; 65];
    assert!(check(&root, &decl).is_err());
}

#[test]
fn method_only_constraints_keep_their_trait_reachable() {
    let (root, mut decl) = fixture();
    decl.methods[0].predicates.push(Predicate {
        subject: vec![Op::SelfType],
        bounds: vec![Bound {
            target: TraitRef::Declared { slot: 1 },
            arguments: vec![],
            bindings: vec![],
        }],
    });
    let (_, mut extra) = fixture();
    extra.name = "Extra".into();
    extra.methods.clear();
    bindings(&[root], &[decl, extra]).unwrap();
}

#[test]
fn mixed_trait_binders_validate_witness_kinds_and_values() {
    let (mut root, mut decl) = fixture();
    decl.binders = vec![Binder::Usize, Binder::Type];
    let ty = Op::Primitive { ty: Scalar::Usize };
    let n = Op::Literal { value: 2 };
    root.predicates[0].bounds[0].arguments = vec![vec![n.clone()], vec![ty.clone()]];
    root.body.splice(1..1, [n.clone(), ty.clone()]);
    decl.methods[0].result = vec![
        Op::SelfType,
        Op::Constant { index: 0 },
        Op::Param { index: 1 },
        Op::Projection {
            slot: 0,
            associated: 0,
            arguments: 2,
        },
    ];
    let check =
        |t: &Template, d: &Trait| bindings(std::slice::from_ref(t), std::slice::from_ref(d));
    let text = check(&root, &decl).unwrap();
    assert!(
        text.contains("trait Read[nia_query_g0: usize, nia_query_g1]"),
        "{text}"
    );
    assert!(
        text.contains("[Self as Read[nia_query_g0, nia_query_g1]]::Item"),
        "{text}"
    );
    assert!(text.contains("Read[2usize, usize, Item = usize]"), "{text}");
    let mut wrong = root.clone();
    wrong.body[1] = Op::Literal { value: 3 };
    assert!(check(&wrong, &decl).is_err());
    wrong.body[1] = ty.clone();
    assert!(check(&wrong, &decl).is_err());
    let mut wrong = root.clone();
    wrong.predicates[0].bounds[0].arguments.swap(0, 1);
    assert!(check(&wrong, &decl).is_err());
    let mut bad = decl.clone();
    bad.methods[0].result[1] = Op::Param { index: 0 };
    assert!(check(&root, &bad).is_err());
    let mut bad = decl.clone();
    bad.associated_values.push(AssociatedValue {
        name: "Value".into(),
        ty: MemberType::Parameter { index: 0 },
    });
    assert!(check(&root, &bad).is_err());
    let mut bad = decl.clone();
    bad.binders = vec![Binder::Usize; 65];
    assert!(check(&root, &bad).is_err());
    let serialized = toml::to_string(&decl).unwrap();
    assert_eq!(toml::from_str::<Trait>(&serialized).unwrap(), decl);
    assert!(toml::from_str::<Trait>(&serialized.replacen("binders =", "arity =", 1)).is_err());
}

#[test]
fn mutable_dispatch_requires_a_writable_receiver() {
    let (mut root, mut decl) = fixture();
    decl.methods[0].receiver = Receiver::Mutable;
    let check = |t: &Template| bindings(std::slice::from_ref(t), std::slice::from_ref(&decl));
    assert!(check(&root).unwrap_err().contains("writable"));
    let dispatch = root.body.pop().unwrap();
    let ty = Op::Param { index: 0 };
    root.body = vec![
        Op::Block,
        ty.clone(),
        Op::Argument { index: 0 },
        Op::Let { mutable: true },
        ty,
        Op::Argument { index: 1 },
        dispatch,
        Op::EndBlock,
    ];
    assert!(check(&root).unwrap().contains("get(&mut self)"));
    root.body[3] = Op::Let { mutable: false };
    assert!(check(&root).unwrap_err().contains("writable"));
}

#[test]
fn borrowed_self_is_not_a_value_or_reassignable_local() {
    let (mut root, mut decl) = fixture();
    let arg = Op::Argument { index: 0 };
    let ty = Op::Param { index: 0 };
    root.result = vec![ty.clone()];
    decl.methods[0].result = vec![Op::SelfType];
    let dispatch = root.body.pop().unwrap();
    root.body = vec![
        Op::Block,
        ty.clone(),
        arg.clone(),
        Op::Let { mutable: true },
        ty,
        Op::Argument { index: 1 },
        dispatch,
        Op::EndBlock,
    ];
    for receiver in [Receiver::ReadOnly, Receiver::Mutable] {
        decl.methods[0].receiver = receiver;
        for body in [
            vec![arg.clone()],
            vec![
                Op::Block,
                arg.clone(),
                arg.clone(),
                Op::Assign,
                arg.clone(),
                Op::EndBlock,
            ],
        ] {
            decl.defaults = vec![MethodBody {
                method: 0,
                predicates: vec![],
                body,
            }];
            assert!(bindings(std::slice::from_ref(&root), std::slice::from_ref(&decl)).is_err());
        }
    }
}

#[test]
fn array_receiver_pointer_does_not_index_the_borrowed_array() {
    let array = Shape::Array(Box::new(Shape::USIZE), super::super::Length::Literal(2));
    let mut scope = Scope::new(&[], Context::host());
    scope.self_ty = Some(array.clone());
    for receiver in [Receiver::ReadOnly, Receiver::Mutable] {
        scope.receiver = receiver;
        let result = scope.decode(
            &[
                Op::Argument { index: 0 },
                Op::Literal { value: 0 },
                Op::Index,
            ],
            std::slice::from_ref(&array),
            &Constraints::default(),
            &[],
        );
        assert!(result.is_err());
    }
}

#[test]
fn early_returns_use_the_substituted_override_result_type() {
    let (root, mut decl) = fixture();
    decl.implementations.push(Implementation {
        binders: vec![],
        predicates: vec![],
        subject: vec![Op::Primitive { ty: Scalar::Bool }],
        arguments: vec![],
        associated: vec![root.result.clone()],
        associated_values: vec![],
        bodies: vec![MethodBody {
            method: 0,
            predicates: vec![],
            body: vec![
                Op::Block,
                Op::Literal { value: 2 },
                Op::Return,
                Op::EndBlock,
            ],
        }],
    });
    let check = |decl: &Trait| bindings(std::slice::from_ref(&root), std::slice::from_ref(decl));
    assert!(check(&decl).is_ok());
    decl.implementations[0].bodies[0].body[1] = Op::Argument { index: 0 };
    assert!(check(&decl).unwrap_err().contains("return type mismatch"));
}
