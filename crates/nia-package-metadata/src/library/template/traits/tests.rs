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
        associated: vec!["Item".into()],
        methods: vec![Method {
            name: "get".into(),
            receiver: Receiver::Value,
            parameters: vec![],
            result: MethodType::Associated { index: 0 },
        }],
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
fn implementation_bodies_are_checked_private_roots() {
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
        subject: Scalar::Usize,
        arguments: vec![],
        associated: vec![Scalar::Usize],
        bodies: vec![1],
    };
    decl.implementations.push(implementation.clone());
    let decoded: Trait = toml::from_str(&toml::to_string(&decl).unwrap()).unwrap();
    assert_eq!(decoded, decl);
    check(&decoded).unwrap();
    for bad in [
        Implementation {
            bodies: vec![u32::MAX],
            ..implementation.clone()
        },
        Implementation {
            bodies: vec![0],
            ..implementation.clone()
        },
        Implementation {
            associated: vec![Scalar::Bool],
            ..implementation.clone()
        },
        Implementation {
            subject: Scalar::Bool,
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
