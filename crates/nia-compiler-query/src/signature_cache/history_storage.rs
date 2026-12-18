// SPDX-License-Identifier: GPL-3.0-or-later
//! On-disk representation of a complete checksummed signature history.

use std::{
    borrow::Cow,
    io::{self, Write},
};

use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};

use super::MAX_ENTRY_BYTES;

// Plain histories start with their product magic. A zero byte selects
// exactly one zlib stream containing the same complete history.
const ZLIB: u8 = 0;
const MIN_COMPRESS_BYTES: usize = 4096;

pub(super) fn pack(bytes: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    if bytes.len() >= MIN_COMPRESS_BYTES {
        let mut encoder = ZlibEncoder::new(vec![ZLIB], Compression::fast());
        encoder.write_all(bytes)?;
        let compressed = encoder.finish()?;
        if compressed.len() < bytes.len() {
            return Ok(Cow::Owned(compressed));
        }
    }
    Ok(Cow::Borrowed(bytes))
}

pub(super) fn unpack(bytes: &[u8]) -> Option<Cow<'_, [u8]>> {
    match bytes.strip_prefix(&[ZLIB]) {
        None => Some(Cow::Borrowed(bytes)),
        Some(stream) => expand(stream, MAX_ENTRY_BYTES).map(Cow::Owned),
    }
}

fn expand(stream: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut output = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let start = usize::try_from(decoder.total_in()).ok()?;
        let status = decoder
            .decompress(stream.get(start..)?, &mut chunk, FlushDecompress::None)
            .ok()?;
        let end = usize::try_from(decoder.total_out()).ok()?;
        if end > limit {
            return None;
        }
        let produced = end.checked_sub(output.len())?;
        output.extend_from_slice(chunk.get(..produced)?);
        let consumed = usize::try_from(decoder.total_in()).ok()?;
        if status == Status::StreamEnd {
            return (consumed == stream.len()).then_some(output);
        }
        if produced == 0 && consumed == start {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_requires_one_complete_bounded_stream() {
        let input = vec![7; 16_385];
        let packed = pack(&input).unwrap();
        let stream = packed.strip_prefix(&[ZLIB]).unwrap();
        assert_eq!(expand(stream, input.len()).unwrap(), input);
        assert!(expand(stream, input.len() - 1).is_none());
        assert!(unpack(&packed[..packed.len() - 1]).is_none());
        let mut extra = packed.to_vec();
        extra.push(0);
        assert!(unpack(&extra).is_none());
        assert!(matches!(pack(b"NIA").unwrap(), Cow::Borrowed(_)));
        assert!(matches!(unpack(b"NIA"), Some(Cow::Borrowed(_))));
    }
}
