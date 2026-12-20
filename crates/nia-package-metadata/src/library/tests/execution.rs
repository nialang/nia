// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

#[test]
fn stack_probe_service_tracks_the_final_image_across_replacements() {
    for target in nia_target::SUPPORTED_TARGETS {
        let mut library = requirements_library();
        library.target = target;
        let image = library.requirements(&["read"]).unwrap();
        let image_domain = query::domain(&library);
        library.linkage = Linkage::Static;
        let archive = library.requirements(&["read"]).unwrap();
        let archive_domain = query::domain(&library);
        let windows = target.os() == Os::Windows;
        assert_eq!(image_domain != archive_domain, windows, "{target}");
        for (old, replacement) in [(image, Linkage::Static), (archive, Linkage::Shared)] {
            library.linkage = replacement;
            let saved = ClientRequirements::decode(&old.encode().unwrap(), target).unwrap();
            let result = library.check_requirements(&saved);
            let expected = match (windows, replacement) {
                (true, Linkage::Static) => Err(CompatibilityError::StackProbe {
                    required: StackProbeService::ImageChkstk,
                    provided: StackProbeService::FinalLinkChkstk,
                }),
                (true, Linkage::Shared) => Err(CompatibilityError::StackProbe {
                    required: StackProbeService::FinalLinkChkstk,
                    provided: StackProbeService::ImageChkstk,
                }),
                _ => Ok(()),
            };
            assert_eq!(result, expected, "{target} {replacement:?}");
        }
    }
}

#[test]
fn library_and_client_records_require_the_exact_target_execution_contract() {
    let root = nia_test_support::test_dir("library-stack-service");
    let path = root.join("interface.nialib");
    for target in nia_target::SUPPORTED_TARGETS {
        let (index, saved) = records(&root, target);
        let (shared, archive, invalid) = if target.os() == Os::Windows {
            ("image_chkstk", "final_link_chkstk", "none")
        } else {
            ("none", "none", "image_chkstk")
        };
        assert_eq!(
            index["execution"]["services"]["stack_probe"].as_str(),
            Some(shared)
        );
        assert_eq!(
            saved["execution"]["services"]["stack_probe"].as_str(),
            Some(archive)
        );
        for record in [&index, &saved] {
            let services = &record["execution"]["services"];
            assert_eq!(services["startup"].as_str(), Some("bare"));
            assert_eq!(services["trap"].as_str(), Some("direct"));
            assert_eq!(services["allocator"].as_str(), Some("explicit"));
        }
        assert_eq!(index["dependencies"][0]["requirements"], saved);
        for (field, value) in [
            ("execution", None),
            ("activation", None),
            ("cpu", Some(toml::Value::String("native".into()))),
            ("features", Some(toml::Value::Integer(1 << 31))),
            ("minimum_os", Some(toml::Value::String("99.0".into()))),
            ("services", None),
            ("services", Some("bare".into())),
            ("startup", None),
            ("startup", Some("freestanding".into())),
            ("startup", Some(1.into())),
            ("trap", None),
            ("trap", Some("report".into())),
            ("trap", Some(1.into())),
            ("allocator", None),
            ("allocator", Some("host".into())),
            ("allocator", Some(1.into())),
            ("stack_probe", None),
            ("stack_probe", Some(toml::Value::String("unknown".into()))),
            ("stack_probe", Some(toml::Value::String(invalid.into()))),
            ("stack_probe", Some(toml::Value::Integer(1))),
        ] {
            let change = |record: &mut toml::Value| {
                let table = if field == "execution" {
                    record.as_table_mut().unwrap()
                } else if matches!(field, "startup" | "trap" | "allocator" | "stack_probe") {
                    record["execution"]["services"].as_table_mut().unwrap()
                } else {
                    record["execution"].as_table_mut().unwrap()
                };
                assert!(table.remove(field).is_some() || field == "minimum_os");
                if let Some(value) = &value {
                    table.insert(field.into(), value.clone());
                }
            };
            let mut requirements = saved.clone();
            change(&mut requirements);
            let bytes = Record::Requirements.encode(&requirements).unwrap();
            let error = ClientRequirements::decode(&bytes, target).unwrap_err();
            let expected = if matches!(
                field,
                "services" | "startup" | "trap" | "allocator" | "stack_probe"
            ) {
                field
            } else {
                "execution"
            };
            assert!(error.contains(expected), "{target} {field}: {error}");
            for nested in [false, true] {
                let mut modified = index.clone();
                if nested {
                    modified["dependencies"][0]["requirements"] = requirements.clone();
                } else {
                    change(&mut modified);
                }
                fs::write(&path, Record::Index.encode(&modified).unwrap()).unwrap();
                let error = Library::open(&path, target).unwrap_err();
                assert!(
                    error.contains(expected),
                    "{target} {field} {nested}: {error}"
                );
            }
        }
        if target.os() == Os::Windows {
            let mut modified = index;
            modified["execution"]["services"]["stack_probe"] = archive.into();
            fs::write(&path, Record::Index.encode(&modified).unwrap()).unwrap();
            let error = Library::open(&path, target).unwrap_err();
            assert!(error.contains("stack_probe"), "{error}");
        }
    }
}

fn records(root: &std::path::Path, target: TargetConfig) -> (toml::Value, toml::Value) {
    let path = root.join("interface.nialib");
    let mut child = requirements_library();
    child.target = target;
    child.linkage = Linkage::Static;
    let client = child.requirements(&["read"]).unwrap();
    let edge = NativeDependency {
        alias: "child".into(),
        identity: child.identity(),
        index_path: format!(
            "dependencies/{}/interface.nialib",
            blake3::hash(child.identity().as_bytes()).to_hex()
        ),
        requirements: Some(client.clone()),
    };
    let mut parent = requirements_library();
    parent.target = target;
    parent.interface.name = "parent".into();
    let ArtifactPaths::Shared { image, imports } = parent.artifact_paths(root) else {
        unreachable!()
    };
    fs::write(image, b"image").unwrap();
    if let Some(imports) = imports {
        fs::write(imports, b"imports").unwrap();
    }
    parent.seal_with_dependencies(root, vec![edge]).unwrap();
    let imported = Library::open(&path, target).unwrap();
    assert_eq!(
        imported.dependencies()[0].requirements.as_ref(),
        Some(&client)
    );
    let index: toml::Value = Record::Index.decode(&fs::read(&path).unwrap(), Ok).unwrap();
    let saved: toml::Value = Record::Requirements
        .decode(&client.encode().unwrap(), Ok)
        .unwrap();

    (index, saved)
}

#[test]
fn every_native_record_checks_layout_against_the_artifact_target() {
    let root = nia_test_support::test_dir("library-physical-evidence");
    let path = root.join("interface.nialib");
    for target in nia_target::SUPPORTED_TARGETS {
        let (index, saved) = records(&root, target);
        let scalar = |size, align| LayoutNode {
            size,
            align,
            fields: vec![],
            tag: None,
            payload_offset: None,
            variants: vec![],
        };
        let i32_part = ValuePart::Scalar { ty: Scalar::I32 };
        let mut gap = scalar(12, 4);
        gap.fields = [("0", 0), ("1", 8)]
            .into_iter()
            .map(|(name, offset)| LayoutField {
                name: name.into(),
                offset,
                layout: scalar(4, 4),
            })
            .collect();
        let tuple = ValuePart::Tuple { fields: 2 };
        let wrong_pointer = if target.pointer_width() == 32 { 8 } else { 4 };

        for (case, layout, parts) in [
            ("size", Some(scalar(8, 4)), vec![i32_part.clone()]),
            ("alignment", Some(scalar(4, 2)), vec![i32_part.clone()]),
            (
                "tuple gap",
                Some(gap),
                vec![tuple, i32_part.clone(), i32_part.clone()],
            ),
            (
                "pointer width",
                Some(scalar(wrong_pointer, wrong_pointer)),
                vec![ValuePart::Pointer { is_mutable: false }, ValuePart::Opaque],
            ),
            (
                "wide scalar alignment",
                Some(scalar(8, wrong_pointer)),
                vec![ValuePart::Scalar { ty: Scalar::F64 }],
            ),
            (
                "vector padding",
                Some(scalar(12, 4)),
                vec![ValuePart::Vector {
                    elem: Scalar::U32,
                    lanes: 3,
                }],
            ),
            (
                "array stride",
                Some(scalar(8, 4)),
                vec![ValuePart::Array { length: 3 }, i32_part.clone()],
            ),
            (
                "optional payload",
                Some(scalar(4, 4)),
                vec![ValuePart::Optional, i32_part.clone()],
            ),
            (
                "error payload",
                Some(scalar(4, 4)),
                vec![
                    ValuePart::ErrorUnion,
                    ValuePart::Scalar { ty: Scalar::U8 },
                    i32_part.clone(),
                ],
            ),
            (
                "callback",
                Some(scalar(wrong_pointer, wrong_pointer)),
                vec![
                    ValuePart::Callback {
                        parameters: 0,
                        abi: CallbackAbi::Nia,
                    },
                    i32_part.clone(),
                ],
            ),
            ("missing", None, vec![i32_part]),
        ] {
            for result in [false, true] {
                let change = |export: &mut toml::Value| {
                    let slot = if result {
                        &mut export["result"]
                    } else {
                        &mut export["parameters"][0]
                    };
                    slot["parts"] = toml::Value::try_from(&parts).unwrap();
                    if let Some(layout) = &layout {
                        slot["layout"] = toml::Value::try_from(layout).unwrap();
                    } else {
                        slot.as_table_mut().unwrap().remove("layout").unwrap();
                    }
                };
                let mut required = saved.clone();
                change(&mut required["exports"][0]);
                let bad = Record::Requirements.encode(&required).unwrap();
                let check = |error: Option<String>| {
                    let error = error
                        .unwrap_or_else(|| panic!("accepted {case} on {target}, result={result}"));
                    if layout.is_none() {
                        assert!(error.contains("missing field `layout`"), "{error}");
                        return;
                    }
                    let position = if result { "result" } else { "parameter 1" };
                    assert!(
                        error.contains("physical layout")
                            && error.contains("read")
                            && error.contains(position),
                        "{case}: {error}"
                    );
                };
                check(ClientRequirements::decode(&bad, target).err());
                for nested in [false, true] {
                    let mut modified = index.clone();
                    if nested {
                        modified["dependencies"][0]["requirements"] = required.clone();
                    } else {
                        change(&mut modified["interface"]["exports"][0]);
                    }
                    fs::write(&path, Record::Index.encode(&modified).unwrap()).unwrap();
                    check(Library::open(&path, target).err());
                }
            }
        }
    }
}

#[test]
fn record_order_and_nested_storage_are_derived_from_semantics() {
    let target = TargetConfig::parse("x86-unknown-linux").unwrap();
    let parts = vec![
        ValuePart::Record {
            name: "Measure".into(),
            fields: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        },
        ValuePart::Scalar { ty: Scalar::U8 },
        ValuePart::Scalar { ty: Scalar::U32 },
        ValuePart::Scalar { ty: Scalar::F64 },
        ValuePart::Scalar { ty: Scalar::I32 },
    ];
    let value = Value::for_target(target, parts.clone()).unwrap();
    let layout = value.layout();
    assert_eq!((layout.size, layout.align), (20, 4));
    assert_eq!(
        layout
            .fields
            .iter()
            .map(|f| (f.name.as_str(), f.offset))
            .collect::<Vec<_>>(),
        [("c", 0), ("b", 8), ("d", 12), ("a", 16)]
    );
    let mut forged = layout.clone();
    forged.fields[1].name = "d".into();
    forged.fields[2].name = "b".into();
    let reordered = Value::try_from_parts_with_layout(parts, forged).unwrap();
    assert!(
        reordered
            .validate_contract(target)
            .unwrap_err()
            .contains("physical layout")
    );
    let mut nested = vec![ValuePart::Optional, ValuePart::Array { length: 3 }];
    nested.extend(value.parts);
    let wrapped = Value::for_target(target, nested).unwrap();
    assert_eq!((wrapped.layout().size, wrapped.layout().align), (64, 4));
    assert!(
        Value::from_compiler(vec![ValuePart::Optional; 40], || panic!(
            "unbounded layout walk"
        ))
        .is_err()
    );
}

#[test]
fn invalid_array_storage_is_rejected_inside_a_thin_callback() {
    let target = TargetConfig::parse("x86_64-unknown-linux").unwrap();
    let parts = vec![
        ValuePart::Callback {
            parameters: 0,
            abi: CallbackAbi::Nia,
        },
        ValuePart::Array { length: u64::MAX },
        ValuePart::Scalar { ty: Scalar::U64 },
    ];
    assert!(Value::for_target(target, parts).is_err());
}
