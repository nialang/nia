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
    let block = vec![Op::Block, ty.clone(), arg(1), Op::Let, arg(3), Op::EndBlock];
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
        vec![ty.clone(), arg(1), Op::Let, arg(3)],
        vec![Op::Block, ty.clone(), arg(1), Op::Let, Op::EndBlock],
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
