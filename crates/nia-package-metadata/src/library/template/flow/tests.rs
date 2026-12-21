// SPDX-License-Identifier: GPL-3.0-or-later
use super::super::{Binder, Op, Scalar, Template, tests::bindings};

fn arg(index: u32) -> Op {
    Op::Argument { index }
}

fn render(body: Vec<Op>) -> Result<String, String> {
    let ty = vec![Op::Param { index: 0 }];
    let definition = Template {
        name: Some("choose".into()),
        binders: vec![Binder::Type],
        predicates: vec![],
        parameters: vec![
            vec![Op::Primitive { ty: Scalar::Bool }],
            ty.clone(),
            ty.clone(),
        ],
        result: ty,
        body,
    };
    bindings(&[definition], &[])
}

#[test]
fn conditional_requires_a_boolean_and_two_equal_value_types() {
    let body = vec![arg(0), arg(1), arg(2), Op::IfElse];
    let text = render(body.clone()).unwrap();
    assert!(
        text.contains("if (nia_query_arg0) { nia_query_arg1 } else { nia_query_arg2 }"),
        "{text}"
    );
    for (index, op) in [
        (0, arg(1)),
        (1, arg(0)),
        (2, Op::Param { index: 0 }),
        (2, arg(0)),
        (0, Op::Literal { value: 1 }),
    ] {
        let mut bad = body.clone();
        bad[index] = op;
        assert!(render(bad).is_err());
    }
    assert!(render(body[1..].to_vec()).is_err());
}

#[test]
fn bindings_require_a_typed_initializer_and_cannot_escape() {
    let ty = Op::Param { index: 0 };
    let block = vec![
        Op::Block,
        ty.clone(),
        arg(1),
        Op::Let { mutable: false },
        arg(3),
        Op::EndBlock,
    ];
    let text = render(block.clone()).unwrap();
    assert!(
        text.contains("let nia_query_arg3: nia_query_g0 = nia_query_arg1; nia_query_arg3"),
        "{text}"
    );
    for (index, op) in [
        (1, arg(0)),
        (2, arg(0)),
        (2, arg(3)),
        (4, arg(4)),
        (4, ty.clone()),
        (5, Op::EndMatch),
    ] {
        let mut bad = block.clone();
        bad[index] = op;
        assert!(render(bad).is_err());
    }
    for bad in [
        vec![ty.clone(), arg(1), Op::Let { mutable: false }, arg(3)],
        vec![
            Op::Block,
            ty.clone(),
            arg(1),
            Op::Let { mutable: false },
            Op::EndBlock,
        ],
        vec![Op::Block, arg(1), arg(2), Op::EndBlock],
        vec![arg(1), Op::Block, Op::EndBlock],
        vec![Op::Block, arg(1)],
        vec![arg(1), Op::EndBlock],
        vec![
            Op::Block,
            Op::Arm {
                pattern: super::super::Pattern::Wildcard {},
            },
            arg(2),
            Op::EndBlock,
        ],
        [vec![arg(0)], block, vec![arg(3), Op::IfElse]].concat(),
    ] {
        assert!(render(bad.clone()).is_err(), "{bad:?}");
    }
}

#[test]
fn nested_scopes_and_branches_share_the_expression_depth_limit() {
    let mut body = vec![arg(1)];
    for _ in 0..15 {
        body = [
            vec![arg(0), Op::Block],
            body,
            vec![Op::EndBlock, arg(2), Op::IfElse],
        ]
        .concat();
    }
    assert!(render(body.clone()).is_ok());
    body = [vec![Op::Block], body, vec![Op::EndBlock]].concat();
    assert!(render(body.clone()).is_ok());
    assert!(render([vec![Op::Block], body, vec![Op::EndBlock]].concat()).is_err());
}

#[test]
fn boolean_operators_check_every_operand() {
    use super::super::Comparison;
    let choose = |mut condition: Vec<Op>| {
        condition.extend([arg(1), arg(2), Op::IfElse]);
        render(condition)
    };
    for op in [Op::And, Op::Or] {
        assert!(choose(vec![arg(0), Op::Bool { value: false }, op.clone()]).is_ok());
        assert!(choose(vec![arg(0), arg(1), op.clone()]).is_err());
        assert!(choose(vec![arg(1), arg(0), op]).is_err());
    }
    assert!(choose(vec![arg(0), Op::Not]).is_ok());
    assert!(choose(vec![arg(1), Op::Not]).is_err());
    let eq = Op::Compare { op: Comparison::Eq };
    let lt = Op::Compare { op: Comparison::Lt };
    assert!(choose(vec![arg(0), arg(0), eq.clone()]).is_ok());
    assert!(choose(vec![arg(1), arg(1), eq.clone()]).is_err());
    assert!(choose(vec![arg(0), arg(0), lt.clone()]).is_err());
    assert!(choose(vec![Op::Literal { value: 3 }, Op::Literal { value: 7 }, lt]).is_ok());
    assert!(choose(vec![Op::Literal { value: 3 }, arg(0), eq]).is_err());
}

#[test]
fn comparison_needs_the_exact_ordered_witness() {
    use super::super::{Bound, Comparison, Predicate, TraitRef};
    use nia_ids::BuiltinTrait;
    let param = |index| vec![Op::Param { index }];
    let bound = Bound {
        target: TraitRef::Builtin {
            tag: BuiltinTrait::Ord.stable_tag(),
        },
        arguments: vec![param(1)],
        bindings: vec![],
    };
    let mut def = Template {
        name: Some("test".into()),
        binders: vec![Binder::Type; 2],
        predicates: vec![Predicate {
            subject: param(0),
            bounds: vec![bound],
        }],
        parameters: vec![param(0), param(1)],
        result: vec![Op::Primitive { ty: Scalar::Bool }],
        body: vec![arg(0), arg(1), Op::Compare { op: Comparison::Ge }],
    };
    assert!(def.validate().is_ok());
    def.body.swap(0, 1);
    assert!(def.validate().is_err());
    def.body.swap(0, 1);
    def.body[2] = Op::Compare { op: Comparison::Eq };
    assert!(def.validate().is_err());
}

#[test]
fn stores_require_a_live_mutable_place_and_a_matching_value() {
    let ty = Op::Param { index: 0 };
    let prefix = vec![Op::Block, ty.clone(), arg(1), Op::Let { mutable: true }];
    let block = |ops: Vec<Op>| [prefix.clone(), ops, vec![arg(3), Op::EndBlock]].concat();
    let text = render(block(vec![arg(3), arg(2), Op::Assign])).unwrap();
    let expected =
        "let mut nia_query_arg3: nia_query_g0 = nia_query_arg1; nia_query_arg3 = nia_query_arg2;";
    assert!(text.contains(expected), "{text}");
    for ops in [
        vec![arg(1), arg(2), Op::Assign],
        vec![arg(3), arg(0), Op::Assign],
        vec![
            arg(3),
            arg(2),
            Op::CompoundAssign {
                op: super::super::Arithmetic::Add,
            },
        ],
        vec![arg(3), arg(3), arg(2), Op::Assign],
        vec![arg(3), Op::Assign],
        vec![arg(3), Op::Statement],
        vec![Op::Block, arg(3), Op::EndBlock, arg(1), Op::Assign],
        vec![arg(0), arg(3), arg(3), Op::IfElse, arg(1), Op::Assign],
        vec![
            arg(3),
            arg(3),
            Op::Tuple { fields: 2 },
            Op::TupleField { index: 0 },
            arg(1),
            Op::Assign,
        ],
        vec![
            ty.clone(),
            arg(3),
            Op::Let { mutable: false },
            arg(4),
            arg(2),
            Op::Assign,
        ],
        vec![
            Op::Block,
            ty,
            arg(2),
            Op::Let { mutable: true },
            arg(4),
            Op::EndBlock,
            Op::Discard,
            arg(4),
            arg(1),
            Op::Assign,
        ],
    ] {
        assert!(render(block(ops.clone())).is_err(), "{ops:?}");
    }
    assert!(render(vec![arg(1), arg(2), Op::Assign, arg(2)]).is_err());
}
