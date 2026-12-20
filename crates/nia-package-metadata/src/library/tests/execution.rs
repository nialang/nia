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
        let ArtifactPaths::Shared { image, imports } = parent.artifact_paths(&root) else {
            unreachable!()
        };
        fs::write(image, b"image").unwrap();
        if let Some(imports) = imports {
            fs::write(imports, b"imports").unwrap();
        }
        parent.seal_with_dependencies(&root, vec![edge]).unwrap();
        let imported = Library::open(&path, target).unwrap();
        assert_eq!(
            imported.dependencies()[0].requirements.as_ref(),
            Some(&client)
        );
        let index: toml::Value = Record::Index.decode(&fs::read(&path).unwrap()).unwrap();
        let saved: toml::Value = Record::Requirements
            .decode(&client.encode().unwrap())
            .unwrap();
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
