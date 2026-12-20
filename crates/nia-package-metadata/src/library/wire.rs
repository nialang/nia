// SPDX-License-Identifier: GPL-3.0-or-later
//! Physical evidence on disk is a preorder stream. The wire depth is constant
//! even for the deepest legal product. Each child consumes exactly one subtree.
use super::{EnumTag, LayoutField, LayoutNode, LayoutVariant, MAX_VALUE_DEPTH};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    size: u64,
    align: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fields: Vec<(String, u64)>,
    #[serde(default)]
    payload_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    variants: Vec<Variant>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Variant {
    name: String,
    tag: EnumTag,
    fields: Vec<(String, u64)>,
}

fn descriptors(fields: &[LayoutField]) -> Vec<(String, u64)> {
    fields.iter().map(|f| (f.name.clone(), f.offset)).collect()
}

impl LayoutNode {
    fn write_rows(&self, rows: &mut Vec<Row>) {
        rows.push(Row {
            size: self.size,
            align: self.align,
            fields: descriptors(&self.fields),
            payload_offset: self.payload_offset,
            variants: self
                .variants
                .iter()
                .map(|v| Variant {
                    name: v.name.clone(),
                    tag: v.tag,
                    fields: descriptors(&v.fields),
                })
                .collect(),
        });
        for field in &self.fields {
            field.layout.write_rows(rows);
        }
        if let Some(tag) = &self.tag {
            tag.write_rows(rows);
        }
        for variant in &self.variants {
            variant.payload.write_rows(rows);
            for field in &variant.fields {
                field.layout.write_rows(rows);
            }
        }
    }

    fn read_rows(rows: &mut impl Iterator<Item = Row>, depth: usize) -> Result<Self, &'static str> {
        if depth >= MAX_VALUE_DEPTH {
            return Err("library physical layout exceeds nesting limit");
        }
        let row = rows.next().ok_or("missing library physical layout row")?;
        if row.variants.len() > 256 {
            return Err("too many library physical variants");
        }
        let fields = read_fields(row.fields, rows, depth + 1)?;
        let mut variants = Vec::with_capacity(row.variants.len());
        let tag = if row.variants.is_empty() {
            None
        } else {
            Some(Box::new(Self::read_rows(rows, depth + 1)?))
        };
        for variant in row.variants {
            variants.push(LayoutVariant {
                name: variant.name,
                tag: variant.tag,
                payload: Self::read_rows(rows, depth + 1)?,
                fields: read_fields(variant.fields, rows, depth + 2)?,
            });
        }
        Ok(Self {
            size: row.size,
            align: row.align,
            fields,
            tag,
            payload_offset: row.payload_offset,
            variants,
        })
    }
}

fn read_fields(
    fields: Vec<(String, u64)>,
    rows: &mut impl Iterator<Item = Row>,
    depth: usize,
) -> Result<Vec<LayoutField>, &'static str> {
    if fields.len() > 64 {
        return Err("too many library physical fields");
    }
    fields
        .into_iter()
        .map(|(name, offset)| {
            Ok(LayoutField {
                name,
                offset,
                layout: LayoutNode::read_rows(rows, depth)?,
            })
        })
        .collect()
}

impl Serialize for LayoutNode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.validate(0).map_err(serde::ser::Error::custom)?;
        let mut rows = Vec::new();
        self.write_rows(&mut rows);
        rows.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LayoutNode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut rows = Vec::<Row>::deserialize(deserializer)?.into_iter();
        let node = Self::read_rows(&mut rows, 0).map_err(D::Error::custom)?;
        if rows.next().is_some() {
            return Err(D::Error::custom("trailing library physical layout rows"));
        }
        node.validate(0).map_err(D::Error::custom)?;
        Ok(node)
    }
}
