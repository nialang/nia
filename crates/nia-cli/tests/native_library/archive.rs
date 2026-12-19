// SPDX-License-Identifier: GPL-3.0-or-later
use super::PublishedIndex;
use nia_target::{ObjectFormat, TargetConfig};
use nia_test_support::CommandExt;
use std::{path::Path, process::Command};

const OBJECTS: [&str; 2] = ["0000_nia_compiler_builtins.o", "0001_query.o"];

pub(super) fn check(directory: &Path, index: &PublishedIndex, imports: &[&str]) {
    check_imports(directory, index, imports, &[]);
}

pub(super) fn check_imports(
    directory: &Path,
    index: &PublishedIndex,
    imports: &[&str],
    absent: &[&str],
) {
    let format = TargetConfig::parse(&index.target).unwrap().object_format();
    let symbol = index.symbol();
    let extension = if format == ObjectFormat::Coff {
        "lib"
    } else {
        "a"
    };
    let archive = directory.join(format!("lib{symbol}.{extension}"));
    // Choose the tools for the host, but interpret their output for the artifact.
    let (ar, nm) = if cfg!(windows) {
        ("llvm-ar", "llvm-nm")
    } else {
        ("ar", "nm")
    };
    let inspect = |tool: &str, flag: &str| {
        let output = Command::new(tool)
            .arg(flag)
            .arg(&archive)
            .output_timeout_in_session("inspect published static archive");
        assert!(
            output.status.success(),
            "{tool}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let listing = inspect(ar, "t");
    let mut members = object_members(&listing, format);
    members.sort_unstable();
    assert_eq!(members, OBJECTS, "unexpected archive members: {listing}");
    let symbols = inspect(nm, "-A");
    assert_eq!(
        symbol_count(&symbols, format, "T", &symbol),
        1,
        "expected one query owner: {symbols}"
    );
    for import in imports {
        assert_eq!(
            symbol_count(&symbols, format, "U", import),
            1,
            "expected one unresolved {import}: {symbols}"
        );
        assert_eq!(
            symbol_count(&symbols, format, "T", import),
            0,
            "archive also defines {import}: {symbols}"
        );
    }
    for symbol in absent {
        assert_eq!(
            symbol_count(&symbols, format, "U", symbol),
            0,
            "unexpected service reference {symbol}: {symbols}"
        );
    }
}

fn object_members(listing: &str, format: ObjectFormat) -> Vec<&str> {
    let mut members = listing.lines().peekable();
    // Apple's ar lists the leading ranlib table, while llvm-ar omits it.
    if format == ObjectFormat::MachO {
        members.next_if(|name| {
            matches!(
                *name,
                "__.SYMDEF" | "__.SYMDEF SORTED" | "__.SYMDEF_64" | "__.SYMDEF_64 SORTED"
            )
        });
    }
    members.collect()
}

fn symbol_count(symbols: &str, format: ObjectFormat, kind: &str, name: &str) -> usize {
    let prefix = if format == ObjectFormat::MachO {
        "_"
    } else {
        ""
    };
    let expected = format!("{prefix}{name}");
    symbols
        .lines()
        .filter(|line| {
            let mut fields = line.split_whitespace().rev();
            fields.next() == Some(expected.as_str()) && fields.next() == Some(kind)
        })
        .count()
}

#[test]
fn darwin_index_is_optional_and_only_recognized_once() {
    let objects = OBJECTS.join("\n");
    for index in [
        "__.SYMDEF",
        "__.SYMDEF SORTED",
        "__.SYMDEF_64",
        "__.SYMDEF_64 SORTED",
    ] {
        let listing = format!("{index}\n{objects}\n");
        assert_eq!(object_members(&listing, ObjectFormat::MachO), OBJECTS);
        for format in [ObjectFormat::Elf, ObjectFormat::Coff] {
            assert_eq!(object_members(&listing, format).len(), 3);
        }
        let duplicate = format!("{index}\n{listing}");
        assert_eq!(object_members(&duplicate, ObjectFormat::MachO).len(), 3);
    }
    for extra in ["__.SYMDEF.o", "other.o", OBJECTS[1]] {
        let listing = format!("{extra}\n{objects}");
        assert_eq!(object_members(&listing, ObjectFormat::MachO).len(), 3);
    }
    assert_eq!(object_members(&objects, ObjectFormat::MachO), OBJECTS);
}

#[test]
fn symbol_counts_respect_target_spelling_and_multiplicity() {
    let symbols = "lib.a(query.o): 0000 T _entry\nlib.a(other.o): 0001 T _entry\nlib.a(query.o): U _service\nlib.a:query.o: 0000 T entry\n";
    assert_eq!(symbol_count(symbols, ObjectFormat::MachO, "T", "entry"), 2);
    assert_eq!(
        symbol_count(symbols, ObjectFormat::MachO, "U", "service"),
        1
    );
    assert_eq!(
        symbol_count(symbols, ObjectFormat::MachO, "T", "service"),
        0
    );
    assert_eq!(symbol_count(symbols, ObjectFormat::Elf, "T", "entry"), 1);
    assert_eq!(symbol_count(symbols, ObjectFormat::Coff, "U", "service"), 0);
}
