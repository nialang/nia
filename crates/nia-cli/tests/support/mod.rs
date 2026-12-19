// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI-specific helpers that use the compiler binary built by Cargo.
pub(crate) mod call_matrix;
use std::process::Command;

/// The compiler under test, using this checkout's toolchain resources.
pub(crate) fn nia_command() -> Command {
    static COMPILER: std::sync::LazyLock<nia_test_support::TestCompiler> =
        std::sync::LazyLock::new(|| nia_test_support::TestCompiler::new(env!("CARGO_BIN_EXE_nia")));
    COMPILER.command()
}

#[cfg(windows)]
pub(crate) fn assert_zero_pe_timestamp(bytes: &[u8]) {
    let header = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;
    assert_eq!(&bytes[header..header + 4], b"PE\0\0");
    assert_eq!(&bytes[header + 8..header + 12], &[0; 4]);
}

pub(crate) fn inventory(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<u64>> {
    use std::{collections::BTreeMap, fs};
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            assert!(!nia_compat::is_link_or_reparse_point(&metadata));
            if metadata.is_dir() {
                pending.push(entry.path());
            }
            assert!(entries.len() < 16_384, "unexpected shared cache growth");
            entries.insert(entry.path(), metadata.is_file().then_some(metadata.len()));
        }
    }

    entries
}
