// SPDX-License-Identifier: GPL-3.0-or-later
//! Reconstruct the physical contract from a bounded, closed type. Recorded
//! sizes and offsets never participate in calculating the expected layout.
use super::{LayoutField, LayoutNode, LayoutVariant, Scalar, ValueType};
use nia_abi_layout::{
    SequentialLayout, TargetDataLayout, TypeLayout, array_layout, primitive_layout,
    tagged_union_layout, tagged_union_layout_with_tag, vector_layout,
};
use nia_ty::PrimitiveTy;

impl Scalar {
    fn primitive(self) -> PrimitiveTy {
        match self {
            Self::Bool => PrimitiveTy::Bool,
            Self::Char => PrimitiveTy::Char,
            Self::I8 => PrimitiveTy::I8,
            Self::I16 => PrimitiveTy::I16,
            Self::I32 => PrimitiveTy::I32,
            Self::I64 => PrimitiveTy::I64,
            Self::I128 => PrimitiveTy::I128,
            Self::Isize => PrimitiveTy::Isize,
            Self::U8 => PrimitiveTy::U8,
            Self::U16 => PrimitiveTy::U16,
            Self::U32 => PrimitiveTy::U32,
            Self::U64 => PrimitiveTy::U64,
            Self::U128 => PrimitiveTy::U128,
            Self::Usize => PrimitiveTy::Usize,
            Self::F32 => PrimitiveTy::F32,
            Self::F64 => PrimitiveTy::F64,
        }
    }
}

impl LayoutNode {
    fn leaf(layout: TypeLayout) -> Self {
        Self {
            size: layout.size,
            align: layout.align,
            fields: Vec::new(),
            tag: None,
            payload_offset: None,
            variants: Vec::new(),
        }
    }

    fn storage(&self) -> TypeLayout {
        TypeLayout {
            size: self.size,
            align: self.align,
        }
    }

    fn product(fields: impl IntoIterator<Item = (String, Self)>) -> Option<Self> {
        let mut placement = SequentialLayout::default();
        let mut placed = Vec::new();
        for (name, layout) in fields {
            placed.push(LayoutField {
                name,
                offset: placement.place(&layout.storage())?,
                layout,
            });
        }
        Some(Self {
            fields: placed,
            ..Self::leaf(placement.finish()?)
        })
    }
}

impl ValueType {
    pub(super) fn physical_layout(&self, target: TargetDataLayout) -> Option<LayoutNode> {
        let child = |ty: &Self| ty.physical_layout(target);
        let storage = |ty: &Self| Some(child(ty)?.storage());
        let named = |fields: &[(String, Self)]| {
            fields
                .iter()
                .map(|(name, ty)| Some((name.clone(), child(ty)?)))
                .collect::<Option<Vec<_>>>()
        };
        let layout = match self {
            Self::Scalar(scalar) => primitive_layout(scalar.primitive(), target),
            Self::Opaque => return None,
            Self::Pointer { .. } | Self::VolatilePointer { .. } => target.pointer(),
            Self::Callback {
                parameters, result, ..
            } => {
                // The callback itself is thin. Its argument and result storage
                // must still be representable on this target.
                for parameter in parameters {
                    storage(parameter)?;
                }
                storage(result)?;
                target.pointer()
            }
            Self::Vector { elem, lanes } => vector_layout(elem.primitive(), *lanes, target)?,
            Self::Array { elem, length } => array_layout(&storage(elem)?, *length)?,
            Self::Optional(elem) => tagged_union_layout(&[storage(elem)?])?,
            Self::ErrorUnion { error, value } => {
                tagged_union_layout(&[storage(error)?, storage(value)?])?
            }
            Self::Tuple(fields) => {
                let fields = fields
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| Some((i.to_string(), child(ty)?)))
                    .collect::<Option<Vec<_>>>()?;
                return LayoutNode::product(fields);
            }
            Self::Record { fields, .. } => {
                let mut fields = named(fields)?;
                fields.sort_by_key(|(_, node)| node.storage().record_key());
                return LayoutNode::product(fields);
            }
            Self::Enum {
                backing, variants, ..
            } => {
                let tag = primitive_layout(backing.primitive(), target);
                let mut placed = Vec::with_capacity(variants.len());
                for (variant, fields) in variants {
                    let mut payload = LayoutNode::product(named(fields)?)?;
                    placed.push(LayoutVariant {
                        name: variant.name.clone(),
                        tag: variant.tag,
                        fields: std::mem::take(&mut payload.fields),
                        payload,
                    });
                }
                let (layout, payload_offset) = if placed.iter().any(|v| !v.fields.is_empty()) {
                    let payloads = placed
                        .iter()
                        .map(|v| v.payload.storage())
                        .collect::<Vec<_>>();
                    let (layout, offset) = tagged_union_layout_with_tag(&tag, &payloads)?;
                    (layout, Some(offset))
                } else {
                    (tag.clone(), None)
                };
                return Some(LayoutNode {
                    tag: Some(Box::new(LayoutNode::leaf(tag))),
                    payload_offset,
                    variants: placed,
                    ..LayoutNode::leaf(layout)
                });
            }
        };
        Some(LayoutNode::leaf(layout))
    }
}
