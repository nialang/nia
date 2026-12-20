// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn round_trip(name: &str, value: Value, count: usize) {
    let root = nia_test_support::test_dir(name);
    let mut library = requirements_library();
    library.interface.exports = (0..count)
        .map(|i| Export {
            name: format!("read{i:03}"),
            parameters: vec![value.clone()],
            result: value.clone(),
            effects: ExportEffects::default(),
        })
        .collect();
    let names = library
        .interface
        .exports
        .iter()
        .map(|e| e.name.as_str())
        .collect::<Vec<_>>();
    let requirements = library.requirements(&names).unwrap();
    let bytes = requirements.encode().unwrap();
    let target = library.target;
    assert_eq!(
        ClientRequirements::decode(&bytes, target).unwrap(),
        requirements
    );
    let ArtifactPaths::Shared { image, imports } = library.artifact_paths(&root) else {
        unreachable!()
    };
    fs::write(image, b"image").unwrap();
    if let Some(imports) = imports {
        fs::write(imports, b"imports").unwrap();
    }
    library.seal(&root).unwrap();
    let path = root.join("interface.nialib");
    let imported = Library::open(&path, target).unwrap();
    assert_eq!(imported.library.interface.exports, requirements.exports);
}

#[test]
fn repeated_product_paths_fit_the_native_record_budget() {
    let value = host_value(vec![
        ValuePart::Tuple { fields: 4 },
        ValuePart::Scalar { ty: Scalar::U8 },
        ValuePart::Scalar { ty: Scalar::U128 },
        ValuePart::Tuple { fields: 0 },
        ValuePart::Tuple { fields: 2 },
        ValuePart::Scalar { ty: Scalar::U8 },
        ValuePart::Scalar { ty: Scalar::U32 },
    ])
    .unwrap();
    round_trip("library-repeated-products", value, 128);
}

#[test]
fn deepest_product_round_trips_without_exhausting_the_wire_depth() {
    let mut parts = Vec::new();
    for _ in 1..MAX_VALUE_DEPTH {
        parts.push(ValuePart::Tuple { fields: 2 });
        parts.push(ValuePart::Scalar { ty: Scalar::U8 });
    }
    parts.push(ValuePart::Scalar { ty: Scalar::U32 });
    round_trip("library-deep-product", host_value(parts).unwrap(), 1);
}

#[test]
fn physical_rows_require_one_bounded_tree() {
    let library = requirements_library();
    let required = library.requirements(&["read"]).unwrap();
    let original = toml::Value::try_from(&required).unwrap();
    let leaf = original["exports"][0]["result"]["layout"][0].clone();
    let mut branch = leaf.clone();
    branch.as_table_mut().unwrap().insert(
        "fields".into(),
        toml::Value::try_from(vec![("0", 0)]).unwrap(),
    );
    let mut unknown = leaf.clone();
    unknown
        .as_table_mut()
        .unwrap()
        .insert("extra".into(), true.into());
    let mut deep = vec![branch.clone(); MAX_VALUE_DEPTH];
    deep.push(leaf.clone());
    for (rows, expected) in [
        (vec![], "missing library physical layout row"),
        (vec![branch], "missing library physical layout row"),
        (
            vec![leaf.clone(), leaf],
            "trailing library physical layout rows",
        ),
        (vec![unknown], "unknown field"),
        (deep, "nesting limit"),
    ] {
        let mut forged = original.clone();
        forged["exports"][0]["result"]["layout"] = toml::Value::Array(rows);
        let sealed = Record::Requirements.encode(&forged).unwrap();
        let error = ClientRequirements::decode(&sealed, library.target).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn enum_tags_keep_both_unsigned_words_in_indexes_and_requirements() {
    for (backing, high) in [(Scalar::U64, 0), (Scalar::U128, u64::MAX)] {
        let value = host_value(vec![ValuePart::Enum {
            name: "Wide".into(),
            backing,
            variants: vec![EnumVariant {
                name: "Last".into(),
                tag: EnumTag {
                    negative: false,
                    high,
                    low: u64::MAX,
                },
                payload: EnumPayload::Unit,
            }],
        }])
        .unwrap();
        round_trip("library-wide-discriminant", value, 1);
    }
}

fn at_limit(record: Record, body: &str) -> Vec<u8> {
    let mut payload = format!("{body} # unrelated-provider-text");
    payload.push_str(&".".repeat(MAX_RECORD - payload.len()));
    let magic = match record {
        Record::Index => nia_compat::formats::LIBRARY_INTERFACE.magic,
        Record::Requirements => nia_compat::formats::LIBRARY_REQUIREMENTS.magic,
    };
    let mut bytes = magic.to_vec();
    bytes.extend(blake3::hash(payload.as_bytes()).as_bytes());
    bytes.extend(payload.as_bytes());
    bytes
}

#[test]
fn record_errors_keep_the_location_and_reason_without_rendering_the_input() {
    let root = nia_test_support::test_dir("library-bounded-errors");
    let path = root.join("interface.nialib");
    let library = requirements_library();
    let target = library.target;
    let client = library.requirements(&["read"]).unwrap();
    let required = toml::Value::try_from(&client).unwrap();
    let index = toml::Value::try_from(Manifest {
        epoch: nia_compat::PROTOCOL_EPOCH,
        execution: library.execution(),
        compiler: library.compiler.clone(),
        target: target.name(),
        interface: library.interface,
        artifacts: ArtifactDigests::Static {
            archive: "0".repeat(64),
        },
        dependencies: vec![],
    })
    .unwrap();
    for (kind, label, original) in [
        (Record::Index, "library index", index),
        (Record::Requirements, "library requirements", required),
    ] {
        let check = |body: &str, reason: &str| {
            let bytes = at_limit(kind, body);
            let error = match kind {
                Record::Index => {
                    fs::write(&path, bytes).unwrap();
                    Library::open(&path, target).unwrap_err()
                }
                Record::Requirements => ClientRequirements::decode(&bytes, target).unwrap_err(),
            };
            assert!(error.len() <= 512, "{label} produced {} bytes", error.len());
            assert!(!error.contains("unrelated-provider-text"));
            assert_eq!(error.lines().count(), 1, "{error}");
            for detail in [label, "payload byte ", reason] {
                assert!(error.contains(detail), "{detail}: {error}");
            }
        };
        for missing in [true, false] {
            let mut bad = original.clone();
            let exports = match kind {
                Record::Index => &mut bad["interface"]["exports"],
                Record::Requirements => &mut bad["exports"],
            };
            let rows = exports[0]["result"]["layout"].as_array_mut().unwrap();
            let reason = if missing {
                rows.clear();
                "missing library physical layout row"
            } else {
                rows[0]
                    .as_table_mut()
                    .unwrap()
                    .insert("extra".into(), true.into());
                "unknown field `extra`"
            };
            check(&format!("record = {bad}"), reason);
        }
        check("obsolete = true", "unknown field `obsolete`");
        check(
            &format!("record = {{ '{}' = true }}", "界".repeat(5000)),
            "unknown field",
        );
    }
}

#[test]
fn declaration_and_semantic_errors_do_not_echo_arbitrary_input() {
    let root = nia_test_support::test_dir("library-bounded-declaration");
    let path = root.join("selection.toml");
    let target = TargetConfig::host().unwrap();
    fs::write(
        &path,
        format!(
            "linkage = 'wrong' # unrelated-provider-text{}",
            "x".repeat(8000)
        ),
    )
    .unwrap();
    let error =
        Library::declaration(&path, target, false, |_| panic!("invalid declaration")).unwrap_err();
    assert!(
        error.len() <= 512,
        "declaration produced {} bytes",
        error.len()
    );
    assert!(
        error.contains("unknown variant") && error.contains("linkage"),
        "{error}"
    );
    assert!(!error.contains("unrelated-provider-text"));

    let mut required = requirements_library().requirements(&["read"]).unwrap();
    required.exports[0].name = "bad\nname".repeat(1000);
    let bytes = Record::Requirements.encode(&required).unwrap();
    let error = ClientRequirements::decode(&bytes, target).unwrap_err();
    assert!(
        error.len() <= 512 && error.lines().count() == 1,
        "semantic error produced {} bytes",
        error.len()
    );
    assert!(
        error.contains("reserved or duplicate library export"),
        "{error}"
    );
}

#[test]
fn library_locations_count_payload_bytes_and_exclude_the_digest() {
    let text = "record = { publisher = '界', extra = true }";
    let mut bytes = at_limit(Record::Requirements, text);
    let target = TargetConfig::host().unwrap();
    let offset = text.find("extra").unwrap();
    let error = ClientRequirements::decode(&bytes, target).unwrap_err();
    assert!(
        error.contains(&format!("payload byte {offset}: unknown field `extra`")),
        "{error}"
    );
    let start = bytes.len() - MAX_RECORD;
    bytes[start + offset] = 0xff;
    let hash = blake3::hash(&bytes[start..]);
    bytes[8..start].copy_from_slice(hash.as_bytes());
    let error = ClientRequirements::decode(&bytes, target).unwrap_err();
    assert_eq!(
        error,
        format!("invalid library requirements at payload byte {offset}: invalid UTF-8")
    );
}
