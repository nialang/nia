// SPDX-License-Identifier: GPL-3.0-or-later
//! One isolated operand stack per arm. Bindings extend the enclosing
//! argument prefix only while that arm is active.
use super::{Argument, Constraints, Pattern, Scope, Shape, Substitution, Term, Variant, pop};
use std::collections::BTreeSet;

type Stack = Vec<(Term, usize)>;

pub(super) struct Frame<'a> {
    outer: Stack,
    depth: usize,
    base: usize,
    target: String,
    arguments: Vec<Argument>,
    variants: &'a [Variant],
    covered: BTreeSet<u32>,
    fallback: bool,
    pattern: Option<String>,
    result: Option<Shape>,
    arms: Vec<String>,
}

impl<'a> Frame<'a> {
    pub(super) fn new(
        scope: &Scope<'a>,
        slot: u32,
        (ty, target): (Shape, String),
        depth: usize,
        base: usize,
        outer: Stack,
    ) -> Result<Self, String> {
        let variants = scope.context.declaration(slot)?.variants()?;
        let arguments = ty.nominal_arguments(slot)?.to_vec();
        Ok(Self {
            outer,
            depth,
            base,
            target,
            arguments,
            variants,
            covered: BTreeSet::new(),
            fallback: false,
            pattern: None,
            result: None,
            arms: Vec::new(),
        })
    }

    fn close_arm(&mut self, stack: &mut Stack, locals: &mut Vec<Shape>) -> Result<(), String> {
        if let Some(pattern) = self.pattern.take() {
            let (ty, body) = pop(stack, &mut self.depth)?.into_value()?;
            if let Some(previous) = &self.result
                && *previous != ty
            {
                return Err("template match arm result mismatch".into());
            }
            self.result = Some(ty);
            self.arms.push(format!("{pattern} => {body},"));
        }
        if !stack.is_empty() {
            return Err("unexpected template match operands".into());
        }
        locals.truncate(self.base);
        Ok(())
    }

    pub(super) fn arm(
        &mut self,
        stack: &mut Stack,
        locals: &mut Vec<Shape>,
        params: usize,
        pattern: &Pattern,
        scope: &Scope<'_>,
        constraints: &Constraints<'_>,
    ) -> Result<(), String> {
        self.close_arm(stack, locals)?;
        if self.fallback || self.covered.len() == self.variants.len() {
            return Err("unreachable template match arm".into());
        }
        let Pattern::Variant { index, bindings } = pattern else {
            self.fallback = true;
            self.pattern = Some("_".into());
            return Ok(());
        };
        let variant = self
            .variants
            .get(*index as usize)
            .ok_or("unknown template variant")?;
        if !self.covered.insert(*index) || bindings.len() != variant.types.len() {
            return Err("duplicate variant or wrong pattern arity".into());
        }
        let substitution = Substitution {
            owner: None,
            arguments: &self.arguments,
        };
        let mut fields = Vec::new();
        for (&bind, ty) in bindings.iter().zip(&variant.types) {
            if bind {
                fields.push(super::local_name(params + locals.len()));
                locals.push(substitution.instantiate_type(scope, ty, constraints)?);
            } else {
                fields.push("_".into());
            }
        }
        self.pattern = Some(format!(".{}", variant.render(&fields)?));
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        stack: &mut Stack,
        locals: &mut Vec<Shape>,
    ) -> Result<(Term, usize), String> {
        self.close_arm(stack, locals)?;
        if !self.fallback && self.covered.len() != self.variants.len() {
            return Err("non-exhaustive template match".into());
        }
        *stack = self.outer;
        let ty = self.result.ok_or("empty template match")?;
        let text = format!("(match ({}) {{ {} }})", self.target, self.arms.join(" "));
        Ok((Term::Value(ty, text), self.depth))
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{EnumPayload, EnumTag, EnumVariant, Scalar};
    use super::super::{Binder, Nominal, NominalKind, Op, Pattern, Template, Variant, bindings};
    use nia_target::TargetConfig;

    fn fixture() -> (Nominal, Template) {
        let variant = |name: &str, low, types: Vec<Vec<Op>>| Variant {
            declaration: EnumVariant {
                name: name.into(),
                tag: EnumTag {
                    negative: false,
                    high: 0,
                    low,
                },
                payload: if types.is_empty() {
                    EnumPayload::Unit
                } else {
                    EnumPayload::Tuple { fields: 1 }
                },
            },
            types,
        };
        let ty = vec![Op::Param { index: 0 }];
        let decl = Nominal {
            name: "Pick".into(),
            binders: vec![Binder::Type],
            predicates: vec![],
            kind: NominalKind::Enum {
                backing: Scalar::U8,
                variants: vec![
                    variant("Use", 1, vec![ty.clone()]),
                    variant("Skip", 2, vec![]),
                ],
            },
        };
        let root = Template {
            name: Some("choose".into()),
            binders: decl.binders.clone(),
            predicates: vec![],
            parameters: vec![
                vec![Op::Param { index: 0 }, Op::NominalType { slot: 0 }],
                ty.clone(),
            ],
            result: ty,
            body: vec![
                Op::Argument { index: 0 },
                Op::Match { slot: 0 },
                Op::Arm {
                    pattern: Pattern::Variant {
                        index: 0,
                        bindings: vec![true],
                    },
                },
                Op::Argument { index: 2 },
                Op::Arm {
                    pattern: Pattern::Variant {
                        index: 1,
                        bindings: vec![],
                    },
                },
                Op::Argument { index: 1 },
                Op::EndMatch,
            ],
        };
        (decl, root)
    }

    fn render(decl: &Nominal, root: &Template) -> Result<String, String> {
        bindings(
            std::slice::from_ref(root),
            &[],
            std::slice::from_ref(decl),
            TargetConfig::host().unwrap(),
        )
    }

    #[test]
    fn arm_needs_an_explicit_pattern() {
        for invalid in [
            "kind='arm'\nbindings=[]",
            "kind='arm'\npattern={kind='variant',bindings=[]}",
            "kind='arm'\npattern={kind='wildcard',bindings=[true]}",
        ] {
            assert!(toml::from_str::<Op>(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn match_frames_enforce_scope_stack_and_coverage() {
        let (decl, root) = fixture();
        let text = render(&decl, &root).unwrap();
        assert!(
            text.contains(".Use(nia_query_arg2) => nia_query_arg2"),
            "{text}"
        );
        for (i, op) in [
            (1, Op::Match { slot: 1 }),
            (
                2,
                Op::Arm {
                    pattern: Pattern::Variant {
                        index: 9,
                        bindings: vec![true],
                    },
                },
            ),
            (
                2,
                Op::Arm {
                    pattern: Pattern::Variant {
                        index: 0,
                        bindings: vec![],
                    },
                },
            ),
            (
                2,
                Op::Arm {
                    pattern: Pattern::Variant {
                        index: 0,
                        bindings: vec![false],
                    },
                },
            ),
            (
                4,
                Op::Arm {
                    pattern: Pattern::Variant {
                        index: 0,
                        bindings: vec![true],
                    },
                },
            ),
            (5, Op::Argument { index: 2 }),
            (5, Op::Bool { value: true }),
            (5, Op::EndMatch),
        ] {
            let mut bad = root.clone();
            bad.body[i] = op;
            assert!(render(&decl, &bad).is_err(), "{bad:?}");
        }
        for range in [4..6, 6..7, 3..4, 1..2] {
            let mut bad = root.clone();
            bad.body.drain(range);
            assert!(render(&decl, &bad).is_err(), "{bad:?}");
        }
        let mut bad = root.clone();
        bad.body.insert(4, Op::Argument { index: 1 });
        assert!(render(&decl, &bad).is_err());
        bad.body = root.body.clone();
        bad.body[2] = Op::Arm {
            pattern: Pattern::Wildcard {},
        };
        bad.body[3] = Op::Argument { index: 1 };
        assert!(render(&decl, &bad).is_err());
    }

    #[test]
    fn enum_cast_checks_owner_operand_and_destination() {
        let (decl, mut root) = fixture();
        let ty = Scalar::I32;
        root.result = vec![Op::Primitive { ty }];
        root.body = vec![Op::Argument { index: 0 }, Op::EnumCast { slot: 0, ty }];
        assert!(render(&decl, &root).unwrap().contains("as i32"));
        for (index, slot, ty) in [(1, 0, ty), (0, 1, ty), (0, 0, Scalar::Bool)] {
            root.result = vec![Op::Primitive { ty }];
            root.body = vec![Op::Argument { index }, Op::EnumCast { slot, ty }];
            assert!(render(&decl, &root).is_err());
        }
    }

    #[test]
    fn constructors_and_declarations_require_exact_variant_contracts() {
        let (decl, mut root) = fixture();
        root.result = root.parameters[0].clone();
        root.body = root.result.clone();
        root.body.extend([
            Op::Argument { index: 1 },
            Op::EnumVariant {
                slot: 0,
                variant: 0,
            },
        ]);
        let text = render(&decl, &root).unwrap();
        assert!(
            text.contains("Pick[nia_query_g0]::Use(nia_query_arg1)"),
            "{text}"
        );
        for (i, op) in [
            (2, Op::Bool { value: false }),
            (
                3,
                Op::EnumVariant {
                    slot: 0,
                    variant: 1,
                },
            ),
            (
                3,
                Op::EnumVariant {
                    slot: 0,
                    variant: u32::MAX,
                },
            ),
            (
                3,
                Op::EnumVariant {
                    slot: 1,
                    variant: 0,
                },
            ),
            (
                3,
                Op::StructLiteral {
                    slot: 0,
                    fields: vec![0],
                },
            ),
        ] {
            let mut bad = root.clone();
            bad.body[i] = op;
            assert!(render(&decl, &bad).is_err());
        }
        for case in 0..8 {
            let mut bad = decl.clone();
            let NominalKind::Enum { variants, backing } = &mut bad.kind else {
                panic!()
            };
            match case {
                0 => variants[1].declaration.tag.low = 256,
                1 => variants[1].declaration.tag.low = 1,
                2 => variants[1].declaration.name = "Use".into(),
                3 => variants[1].declaration.payload = EnumPayload::Tuple { fields: 1 },
                4 => {
                    variants[0].declaration.payload = EnumPayload::Named {
                        fields: vec!["x".into(), "x".into()],
                    }
                }
                5 => *backing = Scalar::Bool,
                6 => variants[0].types[0] = root.result.clone(),
                _ => variants[0].types[0] = vec![Op::EndMatch],
            }
            assert!(render(&bad, &root).is_err(), "{case}");
        }
    }
}
