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
            append_record(&mut request, CALLABLE, &callable(library, export));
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

pub fn callable(library: &Library, export: &Export) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_text(&mut bytes, &export.name);
    append_text(&mut bytes, &library.contract(export));
    bytes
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
