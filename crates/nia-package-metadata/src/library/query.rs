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
/// Provider-to-provider check. The bounded traversal returns no native slots.
pub const CHECK_DEPENDENCY: u32 = 2;
/// Return a same-compiler plan collector without calling it or any hook.
pub const COLLECTOR: u32 = 3;
/// Report a transitive mismatch without exposing slots or running hooks.
pub const DIAGNOSE: u32 = 4;
// Two u32 words, two u8 lengths, a canonical identity and an export name.
pub const DIAGNOSTIC_SIZE: usize = (10usize + 205 + 64).next_multiple_of(8);
pub const MAX_DEPENDENCY_DEPTH: usize = 32;
pub const MAX_DEPENDENCY_VISITS: usize = 65_536;

pub struct Query {
    request: Vec<u8>,
    reply_prefix: Vec<u8>,
    reply_size: usize,
}

impl Query {
    /// Builds the request for a sorted subset of the library's exports.
    pub fn new(library: &Library, exports: &[Export]) -> Result<Self, String> {
        let request = encode_request(library, exports, 0)?;
        let request_size = request.len();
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

    pub fn dependency_request(library: &Library, exports: &[Export]) -> Result<Vec<u8>, String> {
        if exports.is_empty() {
            return Err("a dependency query requires at least one native export".into());
        }
        encode_request(library, exports, CHECK_DEPENDENCY)
    }

    /// The root supplies only its domain. Each nested request repeats the
    /// exact callable subset checked by the corresponding dependency query.
    pub fn diagnostic_request(library: &Library, exports: &[Export]) -> Result<Vec<u8>, String> {
        encode_request(library, exports, DIAGNOSE)
    }

    pub fn collector_request(library: &Library) -> Result<Vec<u8>, String> {
        if !library.requires_activation() {
            return Err("library does not require activation".into());
        }
        encode_request(library, &[], COLLECTOR)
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

fn encode_request(library: &Library, exports: &[Export], kind: u32) -> Result<Vec<u8>, String> {
    if exports.len() > MAX_SLOTS || !exports.windows(2).all(|pair| pair[0].name < pair[1].name) {
        return Err("native library query requires unique exports in name order".into());
    }
    let mut request = vec![0; HEADER_SIZE];
    request[..MAGIC.len()].copy_from_slice(MAGIC);
    request[8..12].copy_from_slice(&PROTOCOL_EPOCH.to_le_bytes());
    request[12..16].copy_from_slice(&kind.to_le_bytes());
    request[24..28].copy_from_slice(&(exports.len() as u32 + 1).to_le_bytes());
    append_record(&mut request, DOMAIN, &domain(library));
    for export in exports {
        append_record(&mut request, CALLABLE, &callable(export)?);
    }
    if request.len() > MAX_REQUEST_SIZE {
        return Err("native library query exceeds its size limit".into());
    }
    let request_size = request.len();
    request[16..24].copy_from_slice(&(request_size as u64).to_le_bytes());
    Ok(request)
}

pub fn domain(library: &Library) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_text(&mut bytes, &library.identity());
    append_text(&mut bytes, &library.target.name());
    append_text(&mut bytes, &library.compiler);
    let contract = library.execution();
    append_text(&mut bytes, &contract.cpu);
    append_text(
        &mut bytes,
        contract.minimum_os.as_deref().unwrap_or_default(),
    );
    bytes.push(u8::from(contract.activation));
    bytes.extend(contract.services.query_tags());
    bytes.extend_from_slice(&contract.features.to_le_bytes());
    bytes
}

pub fn callable(export: &Export) -> Result<Vec<u8>, String> {
    let mut bytes = callable_prefix(export);
    for effect_mask in effect_masks(export)? {
        bytes.extend_from_slice(&effect_mask.to_le_bytes());
    }
    Ok(bytes)
}

/// Encodes the exact exported name, signature and nominal definitions.
/// Parameter effect masks follow this prefix in the callable query payload.
pub fn callable_prefix(export: &Export) -> Vec<u8> {
    let mut bytes = callable_name(export);
    append_text(&mut bytes, &export.canonical_contract());
    bytes
}

/// The length-prefixed key lets the provider distinguish an absent export
/// from a changed contract without parsing a client-supplied length.
pub fn callable_name(export: &Export) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_text(&mut bytes, &export.name);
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
    use crate::library::{ExportEffects, LayoutNode, Scalar, Value, ValuePart};

    #[test]
    fn callable_query_carries_canonical_parameter_effect_masks() {
        let integer = || {
            Value::for_target(
                nia_target::TargetConfig::host().unwrap(),
                vec![ValuePart::Scalar { ty: Scalar::Usize }],
            )
            .unwrap()
        };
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
        let prefix = callable_prefix(&export);
        let masks = effect_masks(&export).unwrap();
        let payload = callable(&export).unwrap();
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
        let payload = callable_prefix(&export);
        let text = String::from_utf8(payload).unwrap();
        assert!(text.contains("|layout=4:4[],4:4[]"));
    }
}
