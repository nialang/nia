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
