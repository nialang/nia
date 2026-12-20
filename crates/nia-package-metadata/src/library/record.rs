// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded wire envelope shared by library indexes and client requirements.
use super::MAX_RECORD;
use nia_compat::formats::{LIBRARY_INTERFACE, LIBRARY_REQUIREMENTS};
use serde::{Serialize, de::DeserializeOwned};
use std::{fs, io::Read, path::Path};

const HEADER_BYTES: usize = 8 + blake3::OUT_LEN;
const MAX_BYTES: usize = HEADER_BYTES + MAX_RECORD;

#[derive(Clone, Copy)]
pub(super) enum Record {
    Index,
    Requirements,
}

impl Record {
    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::Index => LIBRARY_INTERFACE.magic,
            Self::Requirements => LIBRARY_REQUIREMENTS.magic,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Index => "library index",
            Self::Requirements => "library requirements",
        }
    }

    pub(super) fn encode(self, value: &impl Serialize) -> Result<Vec<u8>, String> {
        // Preserve the full unsigned words used by enum tags and template
        // literals. toml::Value would narrow integers to signed 64 bits.
        let mut payload = String::from("record = ");
        value
            .serialize(toml::ser::ValueSerializer::new(&mut payload))
            .map_err(|error| error.to_string())?;
        payload.push('\n');
        if payload.len() > MAX_RECORD {
            return Err(self.limit_error());
        }
        let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
        bytes.extend_from_slice(self.magic());
        bytes.extend_from_slice(blake3::hash(payload.as_bytes()).as_bytes());
        bytes.extend_from_slice(payload.as_bytes());
        Ok(bytes)
    }

    pub(super) fn decode<T: DeserializeOwned>(self, bytes: &[u8]) -> Result<T, String> {
        if bytes.len() > MAX_BYTES {
            return Err(self.limit_error());
        }
        let (header, payload) = bytes
            .split_at_checked(HEADER_BYTES)
            .ok_or_else(|| format!("truncated {}", self.name()))?;
        if &header[..8] != self.magic() || &header[8..] != blake3::hash(payload).as_bytes() {
            return Err(format!("{} integrity check failed", self.name()));
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document<T> {
            record: T,
        }
        toml::from_str::<Document<T>>(str::from_utf8(payload).map_err(|error| error.to_string())?)
            .map(|document| document.record)
            .map_err(|error| format!("invalid {}: {error}", self.name()))
    }

    fn limit_error(self) -> String {
        format!("{} size limit exceeded", self.name())
    }

    pub(super) fn read(self, path: &Path) -> Result<Vec<u8>, String> {
        let context = |error: std::io::Error| {
            format!("cannot read {} {}: {error}", self.name(), path.display())
        };
        if !fs::metadata(path).map_err(context)?.is_file() {
            return Err(format!(
                "{} is not a regular file: {}",
                self.name(),
                path.display()
            ));
        }
        let file = fs::File::open(path).map_err(context)?;
        self.read_bounded(file)
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    fn read_bounded(self, input: impl Read) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        input
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", self.name()))?;
        if bytes.len() > MAX_BYTES {
            return Err(self.limit_error());
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_records_consume_only_one_byte_past_the_limit() {
        for record in [Record::Index, Record::Requirements] {
            let mut input = std::io::repeat(0).take(MAX_BYTES as u64 + 100);
            assert!(
                record
                    .read_bounded(&mut input)
                    .unwrap_err()
                    .contains("size limit")
            );
            assert_eq!(input.limit(), 99);
        }
    }
}
