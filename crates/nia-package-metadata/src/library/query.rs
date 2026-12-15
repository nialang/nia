// SPDX-License-Identifier: GPL-3.0-or-later
//! Wire records for the native library query. Process addresses are supplied
//! by the provider and never belong to the persistent interface.

use super::{Export, Library};
use nia_compat::PROTOCOL_EPOCH;

pub const MAGIC: &[u8; 8] = b"NIAQUERY";
pub const HEADER_SIZE: usize = 40;
pub const RECORD_HEADER_SIZE: usize = 16;
pub const DOMAIN: u32 = 1;
pub const CALLABLE: u32 = 2;
pub const EFFECT_MASK_COUNT: usize = 6;
pub const EFFECT_MASK_BYTES: usize = EFFECT_MASK_COUNT * std::mem::size_of::<u64>();
pub const MAX_SLOTS: usize = super::MAX_EXPORTS;
pub const MAX_REQUEST_SIZE: usize = super::MAX_RECORD;

pub struct Query {
    request: Vec<u8>,
    reply_prefix: Vec<u8>,
    reply_size: usize,
}

impl Query {
    /// Builds the request for a sorted subset of the library's exports.
    pub fn new(library: &Library, exports: &[Export]) -> Result<Self, String> {
        if exports.len() > MAX_SLOTS || !exports.windows(2).all(|pair| pair[0].name < pair[1].name)
        {
            return Err("native library query requires unique exports in name order".into());
        }
        let mut request = vec![0; HEADER_SIZE];
        request[..MAGIC.len()].copy_from_slice(MAGIC);
        request[8..12].copy_from_slice(&PROTOCOL_EPOCH.to_le_bytes());
        request[24..28].copy_from_slice(&(exports.len() as u32 + 1).to_le_bytes());
        append_record(&mut request, DOMAIN, &domain(library));
        for export in exports {
            append_record(&mut request, CALLABLE, &callable(library, export)?);
        }
        if request.len() > MAX_REQUEST_SIZE {
            return Err("native library query exceeds its size limit".into());
        }
        let request_size = request.len();
        request[16..24].copy_from_slice(&(request_size as u64).to_le_bytes());
        let slot_width = (library.target.pointer_width() / 8) as usize;
        let slot_offset = if exports.is_empty() {
            0
        } else {
            request_size.next_multiple_of(slot_width)
        };
        let prefix_size = if exports.is_empty() {
            request_size
        } else {
            slot_offset
        };
        let reply_size = prefix_size + exports.len() * slot_width;
        let mut reply_prefix = request.clone();
        reply_prefix.resize(prefix_size, 0);
        reply_prefix[12..16].copy_from_slice(&1u32.to_le_bytes());
        reply_prefix[16..24].copy_from_slice(&(reply_size as u64).to_le_bytes());
        reply_prefix[28..32].copy_from_slice(&(exports.len() as u32).to_le_bytes());
        reply_prefix[32..40].copy_from_slice(&(slot_offset as u64).to_le_bytes());
        Ok(Self {
            request,
            reply_prefix,
            reply_size,
        })
    }

    pub fn request(&self) -> &[u8] {
        &self.request
    }

    pub fn reply_prefix(&self) -> &[u8] {
        &self.reply_prefix
    }

    pub fn reply_size(&self) -> usize {
        self.reply_size
    }
}

pub fn domain(library: &Library) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_text(&mut bytes, &library.identity());
    append_text(&mut bytes, &library.target.name());
    append_text(&mut bytes, &library.compiler);
    bytes
}

pub fn callable(library: &Library, export: &Export) -> Result<Vec<u8>, String> {
    let mut bytes = callable_prefix(library, export);
    for effect_mask in effect_masks(export)? {
        bytes.extend_from_slice(&effect_mask.to_le_bytes());
    }
    Ok(bytes)
}

/// Encodes the exact exported name, signature and nominal definitions.
/// Parameter effect masks follow this prefix in the callable query payload.
pub fn callable_prefix(library: &Library, export: &Export) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_text(&mut bytes, &export.name);
    append_text(&mut bytes, &library.contract(export));
    bytes
}

/// Packs the six source-parameter effect sets in their protocol order.
pub fn effect_masks(export: &Export) -> Result<[u64; EFFECT_MASK_COUNT], String> {
    fn mask(indices: &[u32], parameter_count: usize) -> Result<u64, String> {
        if indices.len() > parameter_count
            || indices.windows(2).any(|pair| pair[0] >= pair[1])
            || indices
                .iter()
                .any(|&index| usize::try_from(index).map_or(true, |index| index >= parameter_count))
        {
            return Err("invalid or out-of-range export parameter effect".into());
        }
        Ok(indices
            .iter()
            .fold(0, |mask, index| mask | (1u64 << *index)))
    }

    let parameter_count = export.parameters.len();
    if parameter_count > 64 {
        return Err("unsupported native library query arity".into());
    }
    Ok([
        mask(&export.effects.returned_value_parameters, parameter_count)?,
        mask(&export.effects.returned_error_parameters, parameter_count)?,
        mask(&export.effects.retained_parameters, parameter_count)?,
        mask(
            &export.effects.returned_value_captured_address_parameters,
            parameter_count,
        )?,
        mask(
            &export.effects.returned_error_captured_address_parameters,
            parameter_count,
        )?,
        mask(
            &export.effects.retained_captured_address_parameters,
            parameter_count,
        )?,
    ])
}

fn append_text(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
    bytes.extend_from_slice(text.as_bytes());
}

fn append_record(bytes: &mut Vec<u8>, kind: u32, payload: &[u8]) {
    bytes.extend_from_slice(&kind.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(payload);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{ExportEffects, Interface, LayoutNode, Linkage, Scalar, Value, ValuePart};
    use nia_target::TargetConfig;

    #[test]
    fn callable_query_carries_canonical_parameter_effect_masks() {
        let integer = || Value::try_from(vec![ValuePart::Scalar { ty: Scalar::Usize }]).unwrap();
        let export = Export {
            name: "read".into(),
            parameters: vec![integer(), integer()],
            result: integer(),
            effects: ExportEffects {
                returned_value_parameters: vec![0],
                returned_error_parameters: vec![1],
                retained_parameters: vec![0, 1],
                returned_value_captured_address_parameters: vec![1],
                returned_error_captured_address_parameters: vec![0],
                retained_captured_address_parameters: vec![0, 1],
            },
        };
        let target = TargetConfig::parse("x86_64-pc-windows-msvc").unwrap();
        let library = Library {
            interface: Interface {
                publisher: "example".into(),
                name: "library".into(),
                series: "stable".into(),
                exports: vec![export.clone()],
                templates: vec![],
                traits: vec![],
            },
            target,
            linkage: Linkage::Shared,
            compiler: "test compiler".into(),
        };

        let prefix = callable_prefix(&library, &export);
        let masks = effect_masks(&export).unwrap();
        let payload = callable(&library, &export).unwrap();
        assert_eq!(payload.len(), prefix.len() + EFFECT_MASK_BYTES);
        assert_eq!(&payload[..prefix.len()], prefix);
        for (index, mask) in masks.into_iter().enumerate() {
            let start = prefix.len() + index * std::mem::size_of::<u64>();
            let encoded = u64::from_le_bytes(payload[start..start + 8].try_into().unwrap());
            assert_eq!(encoded, mask);
        }
        assert_eq!(masks, [0b01, 0b10, 0b11, 0b10, 0b01, 0b11]);
    }

    #[test]
    fn callable_query_contract_carries_physical_layout_evidence() {
        let value = Value::try_from_parts_with_layout(
            vec![ValuePart::Scalar { ty: Scalar::I32 }],
            LayoutNode {
                size: 4,
                align: 4,
                fields: vec![],
                tag: None,
                payload_offset: None,
                variants: vec![],
            },
        )
        .unwrap();
        let export = Export {
            name: "read".into(),
            parameters: vec![value.clone()],
            result: value,
            effects: ExportEffects::default(),
        };
        let target = TargetConfig::parse("x86_64-pc-windows-msvc").unwrap();
        let library = Library {
            interface: Interface {
                publisher: "example".into(),
                name: "library".into(),
                series: "stable".into(),
                exports: vec![export.clone()],
                templates: vec![],
                traits: vec![],
            },
            target,
            linkage: Linkage::Shared,
            compiler: "test compiler".into(),
        };
        let payload = callable_prefix(&library, &export);
        let text = String::from_utf8(payload).unwrap();
        assert!(text.contains("|layout=4:4[],4:4[]"));
    }
}
