// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::{Binder, Binding, Bound, Op, Predicate, bindings};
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
            param[0],
            Op::Argument { index: 0 },
            Op::Dispatch {
                slot: 0,
                method: 0,
                values: 0,
            },
        ],
    };
    let decl = Trait {
        name: "Read".into(),
        arity: 0,
        predicates: vec![],
        associated: vec!["Item".into()],
        methods: vec![Method {
            name: "get".into(),
            receiver: Receiver::Value,
            parameters: vec![],
            result: MethodType::Associated { index: 0 },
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
            slot: 1,
            method: 0,
            values: 0,
        },
        Op::Dispatch {
            slot: 0,
            method: 1,
            values: 0,
        },
        Op::Dispatch {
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
    invalid.methods[0].result = MethodType::Associated { index: u32::MAX };
    assert!(bindings(std::slice::from_ref(&root), &[invalid]).is_err());
    let mut invalid = decl.clone();
    invalid.methods[0].name = "x() {}".into();
    assert!(bindings(&[root], &[invalid]).is_err());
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
        bodies: vec![MethodBody {
            method: 0,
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
    decl.methods[0].result = MethodType::SelfType;
    let mut root = root;
    root.result = root.parameters[0].clone();
    let check = |d: &Trait| bindings(std::slice::from_ref(&root), std::slice::from_ref(d));
    let body = MethodBody {
        method: 0,
        body: vec![Op::Argument { index: 0 }],
    };
    decl.defaults.push(body.clone());
    let param = Op::Param { index: 0 };
    decl.implementations.push(Implementation {
        binders: vec![Binder::Type],
        predicates: vec![],
        subject: vec![param, param, Op::TupleType { fields: 2 }],
        arguments: vec![],
        associated: vec![vec![param]],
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
        arity: 0,
        predicates: vec![],
        associated: vec!["Item".into()],
        methods: vec![Method {
            name: "get".into(),
            receiver: Receiver::Value,
            parameters: vec![],
            result: MethodType::Associated { index: 0 },
        }],
        supertraits: vec![],
        defaults: vec![],
        implementations: vec![],
    };
    let child = Trait {
        name: "Child".into(),
        arity: 0,
        predicates: vec![],
        associated: vec![],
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
            param[0],
            Op::Argument { index: 0 },
            Op::Dispatch {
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
