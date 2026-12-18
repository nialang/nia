// SPDX-License-Identifier: GPL-3.0-or-later
//! Allocation and input bounds shared by persisted binary formats.
//! Each format supplies its own limits and validates element semantics.

use std::io::{Cursor, Read};

const INITIAL_SEQUENCE_BYTES: usize = 4096;

/// Read a little-endian integer. Counts of external resources (e.g. source
/// lengths) need not fit in the record and use this directly.
pub fn read_u64(cursor: &mut Cursor<&[u8]>) -> Option<u64> {
    let mut bytes = [0; 8];
    cursor.read_exact(&mut bytes).ok()?;
    Some(u64::from_le_bytes(bytes))
}

/// Read a byte length or count whose elements each occupy at least one byte.
pub fn read_len(cursor: &mut Cursor<&[u8]>, limit: usize) -> Option<usize> {
    let len = usize::try_from(read_u64(cursor)?).ok()?;
    let position = usize::try_from(cursor.position()).ok()?;
    let remaining = cursor.get_ref().len().checked_sub(position)?;
    (len <= limit && len <= remaining).then_some(len)
}

/// Borrow one length-prefixed field without copying the record.
pub fn read_bytes<'a>(cursor: &mut Cursor<&'a [u8]>, limit: usize) -> Option<&'a [u8]> {
    let len = read_len(cursor, limit)?;
    let start = usize::try_from(cursor.position()).ok()?;
    let end = start.checked_add(len)?;
    let bytes = cursor.get_ref().get(start..end)?;
    cursor.set_position(u64::try_from(end).ok()?);
    Some(bytes)
}

/// Validate a length-prefixed string before consumers intern or own it.
pub fn read_str<'a>(cursor: &mut Cursor<&'a [u8]>, limit: usize) -> Option<&'a str> {
    std::str::from_utf8(read_bytes(cursor, limit)?).ok()
}

/// Reserve at most 4 KiB speculatively, growing as elements actually decode.
/// The element count alone does not guarantee that all elements are present.
pub fn decoded_sequence<T>(count: usize) -> Vec<T> {
    Vec::with_capacity(count.min(INITIAL_SEQUENCE_BYTES / size_of::<T>().max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_sequences_grow_only_as_elements_arrive() {
        let mut items = decoded_sequence::<[u8; 128]>(usize::MAX);
        assert!(items.capacity() <= 32);
        items.extend([[0; 128]; 64]);
        assert_eq!(items.len(), 64);
        assert_eq!(decoded_sequence::<[u8; 4097]>(1).capacity(), 0);
    }

    #[test]
    fn lengths_require_both_available_bytes_and_format_budget() {
        let mut bytes = 4u64.to_le_bytes().to_vec();
        bytes.extend_from_slice(b"abc");
        assert_eq!(read_len(&mut Cursor::new(bytes.as_slice()), 4), None);
        bytes.push(b'd');
        assert_eq!(read_len(&mut Cursor::new(bytes.as_slice()), 4), Some(4));
        assert_eq!(read_len(&mut Cursor::new(bytes.as_slice()), 3), None);
    }

    #[test]
    fn borrowed_fields_advance_exactly_and_validate_utf8() {
        let mut bytes = 2u64.to_le_bytes().to_vec();
        bytes.extend_from_slice(b"ok");
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.push(0xff);
        let mut cursor = Cursor::new(bytes.as_slice());
        let value = read_str(&mut cursor, 2).unwrap();
        assert_eq!(value.as_ptr(), bytes[8..].as_ptr());
        assert_eq!(value, "ok");
        assert_eq!(cursor.position(), 10);
        assert_eq!(read_str(&mut cursor, 1), None);
    }
}
