// SPDX-License-Identifier: GPL-3.0-or-later
//! Stateless ABI layout arithmetic shared by semantic layout consumers.

use nia_ty::{LayoutBuiltin, PrimitiveTy, RangeTyKind};

/// Pointer representation parameters used by target-dependent layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetDataLayout {
    /// Pointer storage width in bytes.
    pub pointer_size: u64,
    /// Required pointer alignment in bytes.
    pub pointer_align: u64,
    /// Alignment of the 8-byte scalars `i64`, `u64` and `f64`. The i386
    /// System V data model aligns them to 4, every other maintained target to
    /// 8, so Nia and C aggregates share one placement rule on every target.
    pub wide_scalar_align: u64,
}

impl TargetDataLayout {
    /// Storage for a thin data or function pointer.
    pub fn pointer(self) -> TypeLayout {
        TypeLayout {
            size: self.pointer_size,
            align: self.pointer_align,
        }
    }

    /// The conventional 64-bit pointer layout used by LP64 targets.
    pub const LP64: Self = Self {
        pointer_size: 8,
        pointer_align: 8,
        wide_scalar_align: 8,
    };

    /// The data layout of a maintained target.
    pub fn for_target(target: nia_target::TargetConfig) -> Self {
        let pointer_size = u64::from(target.pointer_width() / 8);
        Self {
            pointer_size,
            pointer_align: pointer_size,
            wide_scalar_align: if target.arch() == nia_target::Arch::X86 {
                4
            } else {
                8
            },
        }
    }
}

/// Size and ABI alignment of one concrete type, measured in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeLayout {
    /// Storage occupied by the type, including tail padding.
    pub size: u64,
    /// Required starting alignment. Valid computed layouts always use a
    /// positive value.
    pub align: u64,
}

impl TypeLayout {
    /// Selects the numeric value exposed by a layout builtin.
    pub fn builtin_value(&self, builtin: LayoutBuiltin) -> u64 {
        match builtin {
            LayoutBuiltin::Size => self.size,
            LayoutBuiltin::Align => self.align,
        }
    }
}

impl TypeLayout {
    /// Stable sort key for named Nia records. Equal keys retain declaration order.
    pub fn record_key(&self) -> std::cmp::Reverse<(u64, u64)> {
        std::cmp::Reverse((self.align, self.size))
    }
}

/// Computes the scalar representation for one primitive type.
pub fn primitive_layout(primitive: PrimitiveTy, target: TargetDataLayout) -> TypeLayout {
    let (size, align) = match primitive {
        PrimitiveTy::I8 | PrimitiveTy::U8 | PrimitiveTy::Bool => (1, 1),
        PrimitiveTy::I16 | PrimitiveTy::U16 => (2, 2),
        PrimitiveTy::I32 | PrimitiveTy::U32 | PrimitiveTy::F32 | PrimitiveTy::Char => (4, 4),
        PrimitiveTy::I64 | PrimitiveTy::U64 | PrimitiveTy::F64 => (8, target.wide_scalar_align),
        PrimitiveTy::I128 | PrimitiveTy::U128 => (16, 16),
        PrimitiveTy::Isize | PrimitiveTy::Usize => (target.pointer_size, target.pointer_align),
        PrimitiveTy::Never => (0, 1),
    };
    TypeLayout { size, align }
}

/// Computes the two-word representation used by fat pointers and callable
/// views. A malformed target description must not wrap `pointer_size * 2` or
/// produce a layout with zero alignment.
pub fn fat_pointer_layout(target: TargetDataLayout) -> Option<TypeLayout> {
    (target.pointer_align != 0).then_some(TypeLayout {
        size: target.pointer_size.checked_mul(2)?,
        align: target.pointer_align,
    })
}

/// Computes a contiguous array representation with checked arithmetic.
pub fn array_layout(element: &TypeLayout, len: u64) -> Option<TypeLayout> {
    if element.align == 0 {
        return None;
    }
    Some(TypeLayout {
        size: element.size.checked_mul(len)?,
        align: element.align,
    })
}

/// Computes the product layout implied by a range kind.
///
/// A full range has no bound storage, one-sided ranges store one bound, and
/// two-sided ranges store both. A missing bound is only valid for `Full`.
pub fn range_layout(kind: RangeTyKind, bound: Option<&TypeLayout>) -> Option<TypeLayout> {
    let field_count = match kind {
        RangeTyKind::Exclusive | RangeTyKind::Inclusive => 2,
        RangeTyKind::From | RangeTyKind::To | RangeTyKind::ToInclusive => 1,
        RangeTyKind::Full => 0,
    };
    match (field_count, bound) {
        (0, None) => Some(TypeLayout { size: 0, align: 1 }),
        (0, Some(_)) | (_, None) => None,
        (_, Some(bound)) => array_layout(bound, field_count),
    }
}

/// Checked placement in physical field order. Callers choose the order
/// before placing fields and can retain each offset without a second pass.
pub struct SequentialLayout {
    end: u64,
    align: u64,
}

impl Default for SequentialLayout {
    fn default() -> Self {
        Self { end: 0, align: 1 }
    }
}

impl SequentialLayout {
    /// Return the aligned start of this field and advance past its storage.
    /// A zero-sized field still contributes alignment.
    pub fn place(&mut self, field: &TypeLayout) -> Option<u64> {
        let offset = align_to(self.end, field.align)?;
        self.end = offset.checked_add(field.size)?;
        self.align = self.align.max(field.align);
        Some(offset)
    }

    /// Include tail padding so adjacent array elements remain aligned.
    pub fn finish(self) -> Option<TypeLayout> {
        Some(TypeLayout {
            size: align_to(self.end, self.align)?,
            align: self.align,
        })
    }
}

/// Computes the layout of a sequential product without retaining offsets.
pub fn sequential_layout<'a>(
    fields: impl IntoIterator<Item = &'a TypeLayout>,
) -> Option<TypeLayout> {
    let mut layout = SequentialLayout::default();
    for field in fields {
        layout.place(field)?;
    }
    layout.finish()
}

/// Computes the storage contract for a native vector.
///
/// Boolean lanes occupy one bit; other lanes use their primitive storage
/// width. Allocation is byte-rounded, aligned to the next power of two, and
/// finally padded to that alignment so all layout consumers agree with LLVM.
pub fn vector_layout(
    element: PrimitiveTy,
    lanes: u32,
    target: TargetDataLayout,
) -> Option<TypeLayout> {
    if !element.is_vector_element() || lanes == 0 {
        return None;
    }
    let lane_bits = if element == PrimitiveTy::Bool {
        1
    } else {
        primitive_layout(element, target).size.checked_mul(8)?
    };
    let store_bits = lane_bits.checked_mul(u64::from(lanes))?;
    let store_size = store_bits.checked_add(7)?.checked_div(8)?;
    let align = store_size.checked_next_power_of_two()?;
    Some(TypeLayout {
        size: align_to(store_size, align)?,
        align,
    })
}

/// Computes a union representation with all fields overlaid at offset zero.
pub fn union_layout_from_fields<'a>(
    fields: impl IntoIterator<Item = &'a TypeLayout>,
) -> Option<TypeLayout> {
    let mut max_size = 0u64;
    let mut max_align = 1u64;
    for field in fields {
        max_size = max_size.max(field.size);
        max_align = max_align.max(field.align);
    }
    Some(TypeLayout {
        size: align_to(max_size, max_align)?,
        align: max_align,
    })
}

fn align_to(value: u64, align: u64) -> Option<u64> {
    if align == 0 {
        return None;
    }
    let remainder = value % align;
    if remainder == 0 {
        Some(value)
    } else {
        value.checked_add(align - remainder)
    }
}

/// Computes a tagged-union representation with a one-byte discriminant.
pub fn tagged_union_layout(payloads: &[TypeLayout]) -> Option<TypeLayout> {
    let tag = TypeLayout { size: 1, align: 1 };
    tagged_union_layout_with_tag(&tag, payloads).map(|(layout, _)| layout)
}

/// Return the padded union and its payload start, even for zero-sized payloads.
pub fn tagged_union_layout_with_tag(
    tag: &TypeLayout,
    payloads: &[TypeLayout],
) -> Option<(TypeLayout, u64)> {
    let payload_size = payloads.iter().map(|layout| layout.size).max().unwrap_or(0);
    let payload_align = payloads
        .iter()
        .map(|layout| layout.align)
        .max()
        .unwrap_or(1);
    let align = tag.align.max(payload_align);
    let payload_offset = align_to(tag.size, payload_align)?;
    Some((
        TypeLayout {
            size: align_to(payload_offset.checked_add(payload_size)?, align)?,
            align,
        },
        payload_offset,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_alignment_rejects_rounding_overflow() {
        assert_eq!(align_to(u64::MAX, 8), None);
        assert_eq!(align_to(u64::MAX, 1), Some(u64::MAX));
        assert_eq!(align_to(9, 8), Some(16));
        assert_eq!(align_to(9, 0), None);
    }

    #[test]
    fn sequential_placement_aligns_each_field_and_pads_the_tail() {
        let mut fields = SequentialLayout::default();
        let byte = TypeLayout { size: 1, align: 1 };
        let wide = TypeLayout {
            size: 16,
            align: 16,
        };
        let empty = TypeLayout { size: 0, align: 8 };
        assert_eq!(fields.place(&byte), Some(0));
        assert_eq!(fields.place(&empty), Some(8));
        assert_eq!(fields.place(&wide), Some(16));
        assert_eq!(fields.place(&byte), Some(32));
        assert_eq!(
            fields.finish(),
            Some(TypeLayout {
                size: 48,
                align: 16
            })
        );
        assert_eq!(sequential_layout([&empty]), Some(empty));
        assert_eq!(sequential_layout([&TypeLayout { size: 1, align: 0 }]), None);
    }

    #[test]
    fn aggregate_abi_helpers_reject_size_overflow() {
        assert_eq!(
            sequential_layout([
                &TypeLayout {
                    size: u64::MAX,
                    align: 1,
                },
                &TypeLayout { size: 1, align: 1 },
            ]),
            None
        );
        assert_eq!(
            union_layout_from_fields([&TypeLayout {
                size: u64::MAX,
                align: 8,
            }]),
            None
        );
        assert_eq!(
            union_layout_from_fields([&TypeLayout {
                size: u64::MAX,
                align: 1,
            }]),
            Some(TypeLayout {
                size: u64::MAX,
                align: 1,
            })
        );
        assert_eq!(
            tagged_union_layout_with_tag(
                &TypeLayout { size: 1, align: 1 },
                &[TypeLayout {
                    size: u64::MAX,
                    align: 1,
                }],
            ),
            None
        );
    }

    #[test]
    fn array_layout_rejects_zero_alignment() {
        assert_eq!(array_layout(&TypeLayout { size: 4, align: 0 }, 2,), None);
    }

    #[test]
    fn fat_pointer_layout_rejects_malformed_target_arithmetic() {
        assert_eq!(
            fat_pointer_layout(TargetDataLayout::LP64),
            Some(TypeLayout { size: 16, align: 8 })
        );
        assert_eq!(
            fat_pointer_layout(TargetDataLayout {
                pointer_size: u64::MAX,
                pointer_align: 8,
                wide_scalar_align: 8,
            }),
            None
        );
        assert_eq!(
            fat_pointer_layout(TargetDataLayout {
                pointer_size: 8,
                pointer_align: 0,
                wide_scalar_align: 8,
            }),
            None
        );
    }

    #[test]
    fn range_layout_tracks_the_number_of_stored_bounds() {
        let bound = TypeLayout { size: 8, align: 8 };
        for kind in [RangeTyKind::Exclusive, RangeTyKind::Inclusive] {
            assert_eq!(
                range_layout(kind, Some(&bound)),
                Some(TypeLayout { size: 16, align: 8 })
            );
        }
        for kind in [RangeTyKind::From, RangeTyKind::To, RangeTyKind::ToInclusive] {
            assert_eq!(
                range_layout(kind, Some(&bound)),
                Some(TypeLayout { size: 8, align: 8 })
            );
        }
        assert_eq!(
            range_layout(RangeTyKind::Full, None),
            Some(TypeLayout { size: 0, align: 1 })
        );
        assert_eq!(range_layout(RangeTyKind::From, None), None);
        assert_eq!(range_layout(RangeTyKind::Full, Some(&bound)), None);
    }
}
