// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded graph history for a single module, namespace, item set and product.
//! A graph binding can only be added with its own freshly encoded payload.

use super::*;

const MAX_VERSIONS: usize = 8;
const PATH_DOMAIN: FingerprintDomain = FingerprintDomain::new("nia.signature.history");

#[derive(Clone, Copy)]
pub(super) struct HistoryKey<'a> {
    magic: &'static [u8; 8],
    checksum: fn(&[u8]) -> QueryFingerprint,
    directory: &'static str,
    extension: &'static str,
    namespace: [u64; 2],
    module: &'a str,
    set: u8,
    version: Version,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    key: [u64; 2],
    graph: [u64; 2],
    source_len: u64,
}

macro_rules! history_key {
    ($ty:ident, $format:ident, $checksum:ident, $dir:literal, $ext:literal) => {
        impl<'a> From<$ty<'a>> for HistoryKey<'a> {
            fn from(id: $ty<'a>) -> Self {
                Self {
                    magic: $format.magic,
                    checksum: $checksum,
                    directory: $dir,
                    extension: $ext,
                    namespace: id.namespace.parts(),
                    module: id.module.source_identity().normalized_path(),
                    set: signature_set_tag(id.set),
                    version: Version {
                        key: id.key.parts(),
                        graph: id.program_sources.parts(),
                        source_len: id.source_len as u64,
                    },
                }
            }
        }
    };
}

history_key!(
    SignatureTypeResolutionIdentity,
    SIGNATURE_TYPE_RESOLUTION,
    checksum,
    "signature-type-resolutions",
    "str"
);
history_key!(
    SignatureTypeLoweringIdentity,
    SIGNATURE_TYPE_LOWERING,
    type_lowering_checksum,
    "signature-type-lowerings",
    "stl"
);
history_key!(
    SignatureItemSignaturesIdentity,
    SIGNATURE_ITEM_SIGNATURES,
    item_signatures_checksum,
    "signature-item-signatures",
    "sis"
);

#[derive(Default)]
pub(super) struct History<'a>(Vec<(Version, &'a [u8])>);

impl HistoryKey<'_> {
    pub(super) fn path(&self, root: &Path) -> PathBuf {
        let mut hash = QueryFingerprintBuilder::new(PATH_DOMAIN);
        hash.write_u64(self.namespace[0]);
        hash.write_u64(self.namespace[1]);
        hash.write_str(self.module);
        hash.write_u8(self.set);
        let [a, b] = hash.finish().parts();
        storage::signature_product_directory(root, self.directory)
            .join(format!("{a:016x}{b:016x}-history.{}", self.extension))
    }

    pub(super) fn decode<'a>(&self, encoded: &'a [u8]) -> Option<History<'a>> {
        let (body, digest) = encoded.split_at_checked(encoded.len().checked_sub(16)?)?;
        if read_parts(&mut Cursor::new(digest))? != (self.checksum)(body).parts() {
            return None;
        }
        let mut cursor = Cursor::new(body.strip_prefix(self.magic)?);
        if read_parts(&mut cursor)? != self.namespace
            || read_str(&mut cursor, MAX_ENTRY_BYTES)? != self.module
            || read_u8(&mut cursor)? != self.set
        {
            return None;
        }
        let count = usize::from(read_u8(&mut cursor)?);
        if !(1..=MAX_VERSIONS).contains(&count) {
            return None;
        }
        let mut history = History::default();
        for index in 0..count {
            let version = Version {
                key: read_parts(&mut cursor)?,
                graph: read_parts(&mut cursor)?,
                source_len: read_u64(&mut cursor)?,
            };
            if history.0.iter().any(|(other, _)| other.key == version.key) {
                return None;
            }
            let owner = usize::from(read_u8(&mut cursor)?);
            let payload = if owner == index {
                read_bytes(&mut cursor, MAX_ENTRY_BYTES)?
            } else {
                history.0.get(owner)?.1
            };
            history.0.push((version, payload));
        }
        (cursor.position() == cursor.get_ref().len() as u64).then_some(history)
    }
}

impl<'a> History<'a> {
    pub(super) fn get(&self, id: HistoryKey<'_>) -> Option<&'a [u8]> {
        self.0
            .iter()
            .find(|(version, _)| *version == id.version)
            .map(|(_, bytes)| *bytes)
    }

    pub(super) fn remove(&mut self, id: HistoryKey<'_>) {
        self.0.retain(|(version, _)| *version != id.version);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn insert(&mut self, id: HistoryKey<'_>, payload: &'a [u8]) {
        self.0.retain(|(version, _)| version.key != id.version.key);
        self.0.insert(0, (id.version, payload));
        self.0.truncate(MAX_VERSIONS);
    }

    pub(super) fn encode(&self, id: HistoryKey<'_>) -> io::Result<Vec<u8>> {
        self.encode_with_limit(id, MAX_ENTRY_BYTES)
    }

    fn encode_with_limit(&self, id: HistoryKey<'_>, limit: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(id.magic);
        write_parts(&mut bytes, id.namespace);
        write_string(&mut bytes, id.module);
        bytes.push(id.set);
        let count_offset = bytes.len();
        bytes.push(0);
        // Newest first. A retained version always refers backwards or owns
        // its data, so trimming the tail can never leave a dangling reference.
        for (index, (version, payload)) in self.0.iter().enumerate() {
            let owner = self.0[..index]
                .iter()
                .position(|(_, other)| other == payload);
            // Two fingerprints, source length and owner index. Leave room
            // for the checksum even if this is the last retained version.
            let extra = 16 + 16 + 8 + 1 + owner.map_or(8 + payload.len(), |_| 0);
            if bytes.len() + extra + 16 > limit {
                if index == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "signature history exceeds entry limit",
                    ));
                }
                break;
            }
            write_parts(&mut bytes, version.key);
            write_parts(&mut bytes, version.graph);
            write_u64(&mut bytes, version.source_len);
            bytes.push(owner.unwrap_or(index) as u8);
            if owner.is_none() {
                write_u64(&mut bytes, payload.len() as u64);
                bytes.extend_from_slice(payload);
            }
            bytes[count_offset] += 1;
        }
        let digest = (id.checksum)(&bytes);
        write_parts(&mut bytes, digest.parts());
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u64) -> HistoryKey<'static> {
        HistoryKey {
            magic: SIGNATURE_ITEM_SIGNATURES.magic,
            checksum: item_signatures_checksum,
            directory: "signature-item-signatures",
            extension: "sis",
            namespace: [1, 2],
            module: "lib.nia",
            set: 0,
            version: Version {
                key: [n, 0],
                graph: [n, 1],
                source_len: 3,
            },
        }
    }

    #[test]
    fn references_share_only_equal_bytes_and_survive_owner_removal() {
        let mut history = History::default();
        history.insert(key(1), b"abc");
        history.insert(key(2), b"xyz");
        history.insert(key(3), b"abc");
        let encoded = history.encode(key(1)).unwrap();
        let mut decoded = key(1).decode(&encoded).unwrap();
        assert!(std::ptr::eq(
            decoded.get(key(1)).unwrap(),
            decoded.get(key(3)).unwrap()
        ));
        assert_eq!(decoded.get(key(2)), Some(b"xyz".as_slice()));
        decoded.remove(key(3));
        let encoded = decoded.encode(key(1)).unwrap();
        let decoded = key(1).decode(&encoded).unwrap();
        assert_eq!(decoded.get(key(1)), Some(b"abc".as_slice()));
        assert_eq!(decoded.get(key(3)), None);
    }

    #[test]
    fn size_pressure_preserves_newest_and_rejects_oversized_singletons() {
        let mut history = History::default();
        history.insert(key(1), b"old");
        let limit = history.encode(key(1)).unwrap().len();
        history.insert(key(2), b"new");
        let encoded = history.encode_with_limit(key(2), limit).unwrap();
        let decoded = key(2).decode(&encoded).unwrap();
        assert_eq!(decoded.get(key(1)), None);
        assert_eq!(decoded.get(key(2)), Some(b"new".as_slice()));
        assert!(history.encode_with_limit(key(2), limit - 1).is_err());
    }

    #[test]
    fn checked_history_rejects_forward_references() {
        let mut history = History::default();
        history.insert(key(1), b"x");
        let mut encoded = history.encode(key(1)).unwrap();
        encoded.truncate(encoded.len() - 16);
        let owner = encoded.len() - 1 - 8 - 1;
        encoded[owner] = 1;
        let digest = item_signatures_checksum(&encoded);
        write_parts(&mut encoded, digest.parts());
        assert!(key(1).decode(&encoded).is_none());
    }
}
