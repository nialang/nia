use super::fs_util::*;
use super::lock::*;
use super::*;
use std::fs::{self, OpenOptions};

#[test]
fn registry_package_identity_cannot_mix_registry_sources() {
    let package = RegistryPackageName {
        namespace: "acme".into(),
        name: "json".into(),
    };
    let mut sources = BTreeMap::new();

    record_registry_source(&mut sources, &package, "public").unwrap();
    record_registry_source(&mut sources, &package, "public").unwrap();
    let error = record_registry_source(&mut sources, &package, "internal").unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("acme/json"));
    assert!(error.to_string().contains("`public` and `internal`"));
}

#[test]
fn metadata_errors_use_semantic_messages() {
    assert_eq!(
        MetadataError::BadMagic.to_string(),
        "invalid stable metadata header"
    );
    assert_eq!(
        MetadataError::Schema(99).to_string(),
        "unsupported stable metadata schema version 99"
    );
    assert_eq!(
        MetadataError::InvalidManifest.to_string(),
        "stable metadata manifest is invalid"
    );
    assert!(!MetadataError::Schema(99).to_string().contains("Schema("));
}

fn package() -> PackageId {
    PackageId {
        namespace: "example".into(),
        name: "identity".into(),
        version: "1.0.0".parse().unwrap(),
    }
}

#[test]
fn package_canonical_text_escapes_component_delimiters_injectively() {
    let first = PackageId {
        namespace: "acme".into(),
        name: "lib@tools".into(),
        version: "1.0.0".parse().unwrap(),
    };
    let second = PackageId {
        namespace: "acme".into(),
        name: "lib".into(),
        version: "1.0.0".parse().unwrap(),
    };

    assert_eq!(first.canonical_text(), "acme/lib%40tools@1.0.0");
    assert_eq!(second.canonical_text(), "acme/lib@1.0.0");
    assert_ne!(first.canonical_text(), second.canonical_text());

    let escaped = PackageId {
        namespace: "acme/team".into(),
        name: "%40@\0\u{7f}".into(),
        version: "1.0.0".parse().unwrap(),
    };
    assert_eq!(escaped.canonical_text(), "acme%2Fteam/%2540%40%00%7F@1.0.0");
    assert_ne!(canonical_component("%40"), canonical_component("@"));
}

#[test]
fn package_identity_requires_strict_semver_for_every_source() {
    for version in ["0.3.0-dev", "1.2.3+metadata", "1.2.3-alpha.1"] {
        let id = PackageId {
            namespace: "example".into(),
            name: "valid".into(),
            version: PackageVersion::parse(version).unwrap(),
        };
        assert!(validate_package_id(&id).is_ok(), "{version}");
        assert!(validate_id(&id).is_ok(), "{version}");
    }

    for version in ["", "1", "1.2", "01.2.3", "1.2.3-01", "v1.2.3"] {
        assert!(PackageVersion::parse(version).is_err(), "{version:?}");
    }

    assert!(Version::parse(PackageId::toolchain("std").version.as_str()).is_ok());

    let first = PackageVersion::parse("1.2.3+one").unwrap();
    let second = PackageVersion::parse("1.2.3+two").unwrap();
    assert_ne!(first, second);
    assert_ne!(first.cmp(&second), Ordering::Equal);
}

#[test]
fn package_version_requirements_follow_semver_prerelease_rules() {
    let requirement = PackageVersionRequirement::parse("^1.4").unwrap();
    assert!(requirement.matches(&PackageVersion::parse("1.4.0").unwrap()));
    assert!(requirement.matches(&PackageVersion::parse("1.9.2").unwrap()));
    assert!(!requirement.matches(&PackageVersion::parse("2.0.0").unwrap()));
    assert!(!requirement.matches(&PackageVersion::parse("1.5.0-beta.1").unwrap()));

    let prerelease = PackageVersionRequirement::parse("=1.5.0-beta.1").unwrap();
    assert!(prerelease.matches(&PackageVersion::parse("1.5.0-beta.1").unwrap()));
    assert!(!prerelease.matches(&PackageVersion::parse("1.5.0-beta.2").unwrap()));
    assert!(PackageVersionRequirement::parse("1.4").is_err());
    assert!(PackageVersionRequirement::parse("1.4.*").is_ok());
    assert!(PackageVersionRequirement::parse("not a requirement").is_err());
}

#[test]
fn lockfile_round_trips_and_rejects_unknown_schema() {
    let root = std::env::temp_dir().join(format!("nia-lock-roundtrip-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let path = root.join("nia.lock");
    let lock = PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![LockedPackage {
            name: "regex".into(),
            source: LockedSource::Git {
                url: "https://example.com/regex.git".into(),
                selector: "branch:main".into(),
                revision: "0123456789012345678901234567890123456789".into(),
                source_fingerprint: format!("blake3:{}", "a".repeat(64)),
            },
        }],
    };
    lock.write_atomic(&path).unwrap();
    assert_eq!(PackageLock::read(&path).unwrap(), lock);
    fs::write(&path, "version = 99\n").unwrap();
    assert_eq!(
        PackageLock::read(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::write(&path, "version = 1\npackage = []\n").unwrap();
    assert!(
        PackageLock::read(&path).is_err(),
        "lock schema v1 is obsolete"
    );
    fs::write(
        &path,
        r#"version = 2
[[package]]
name = "regex"
[package.source]
kind = "git"
url = "https://example.com/regex.git/"
selector = "branch:main"
revision = "0123456789012345678901234567890123456789"
source_fingerprint = "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
    )
    .unwrap();
    assert!(
        PackageLock::read(&path).is_err(),
        "Git URLs must be canonical"
    );
    fs::write(
        &path,
        r#"version = 2
[[package]]
name = "regex"
[package.source]
kind = "path"
owner = "local/app@1.0.0"
path = "/outside"
namespace = "local"
package = "regex"
version = "1.0.0"
source_fingerprint = "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
    )
    .unwrap();
    assert!(
        PackageLock::read(&path).is_err(),
        "path lock roots must be relative"
    );
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn lockfile_rejects_symlinked_reads_and_writes() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!(
        "nia-lock-symlink-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let target = root.join("outside.lock");
    let link = root.join("nia.lock");
    fs::write(&target, "version = 2\npackage = []\n").unwrap();
    symlink(&target, &link).unwrap();

    assert!(PackageLock::read(&link).is_err());
    assert!(PackageLock::default().write_atomic(&link).is_err());
    assert_eq!(
        fs::read_to_string(target).unwrap(),
        "version = 2\npackage = []\n"
    );

    fs::remove_file(link).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn lockfile_rejects_junctioned_reads_and_writes() {
    let root = std::env::temp_dir().join(format!(
        "nia-lock-junction-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let outside = root.join("outside");
    let link = root.join("nia.lock");
    fs::create_dir_all(&outside).unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(PackageLock::read(&link).is_err());
    assert!(PackageLock::default().write_atomic(&link).is_err());
    let parent_link = root.join("linked-parent");
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&parent_link)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(PackageLock::read(&parent_link.join("nia.lock")).is_err());
    assert!(
        PackageLock::default()
            .write_atomic(&parent_link.join("nia.lock"))
            .is_err()
    );
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    fs::remove_dir(parent_link).unwrap();
    fs::remove_dir(link).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn lockfile_rejects_symlinked_parent_writes() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!(
        "nia-lock-parent-link-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let outside = root.join("outside");
    let link = root.join("linked-parent");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, &link).unwrap();

    assert!(PackageLock::read(&link.join("nia.lock")).is_err());
    assert!(
        PackageLock::default()
            .write_atomic(&link.join("nia.lock"))
            .is_err()
    );
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    fs::remove_file(link).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn build_layout_places_all_state_under_the_state_roots_build_directory() {
    let root = lock_test_root("build-layout");
    fs::create_dir_all(root.join("members/app")).unwrap();
    fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"members/app\"]\n",
    )
    .unwrap();
    fs::write(
        root.join("members/app/nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let canonical = root.canonicalize().unwrap();
    let build = canonical.join("build");

    let member = BuildLayout::for_package(&root.join("members/app")).unwrap();
    assert_eq!(member.state_root(), canonical);
    assert_eq!(
        member.out_dir(),
        build.join("out").join("members").join("app")
    );
    assert_eq!(member.cache_dir(), build.join("cache"));
    assert_eq!(member.tmp_dir(), build.join("tmp"));
    assert_eq!(member.packages_dir(), build.join("packages"));
    assert_eq!(member.registry_dir(), build.join("registry"));
    assert_eq!(member.state_lock(), build.join("packages.lock"));

    let workspace = BuildLayout::for_package(&root).unwrap();
    assert_eq!(workspace.out_dir(), build.join("out"));

    fs::create_dir_all(root.join("loose")).unwrap();
    assert_eq!(
        BuildLayout::for_package(&root.join("loose"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_state_lock_serializes_concurrent_first_and_existing_opens() {
    use std::sync::Barrier;

    for _ in 0..32 {
        let root = lock_test_root("concurrent-state-lock");
        let layout = state_layout(&root);
        let counter = root.join("counter");
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    barrier.wait();
                    // The first acquisition races directory and lock creation;
                    // subsequent acquisitions must use the same lock inode.
                    for _ in 0..2 {
                        let _guard = layout.lock_state().unwrap();
                        let previous = match fs::read_to_string(&counter) {
                            Ok(text) => text.parse::<u32>().unwrap(),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
                            Err(error) => panic!("cannot read counter: {error}"),
                        };
                        std::thread::yield_now();
                        fs::write(&counter, (previous + 1).to_string()).unwrap();
                    }
                });
            }
        });
        assert_eq!(fs::read_to_string(counter).unwrap(), "16");
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn package_state_lock_rejects_linked_directories_and_files() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!(
        "nia-state-lock-links-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let outside = root.join("outside");
    let linked_directory = root.join("linked-state");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, &linked_directory).unwrap();
    assert!(open_package_state_lock(&linked_directory.join("packages.lock")).is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    let target = outside.join("lock-target");
    let linked_file = root.join("linked.lock");
    fs::write(&target, b"untouched").unwrap();
    symlink(&target, &linked_file).unwrap();
    assert!(open_package_state_lock(&linked_file).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"untouched");

    fs::remove_file(&linked_file).unwrap();
    let absent = outside.join("absent");
    symlink(&absent, &linked_file).unwrap();
    assert!(open_package_state_lock(&linked_file).is_err());
    assert!(
        !absent.exists(),
        "opening a lock must not create a link target"
    );

    fs::remove_file(linked_file).unwrap();
    fs::remove_file(linked_directory).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_state_lock_rejects_junctioned_directories() {
    let root = std::env::temp_dir().join(format!(
        "nia-state-lock-junction-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let outside = root.join("outside");
    let linked_directory = root.join("linked-state");
    fs::create_dir_all(&outside).unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&linked_directory)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(open_package_state_lock(&linked_directory.join("packages.lock")).is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    fs::remove_dir(linked_directory).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn registry_lock_records_pin_release_archive_and_source_fingerprint() {
    let root = std::env::temp_dir().join(format!(
        "nia-registry-lock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("nia.lock");
    let entry = LockedPackage {
        name: "json".into(),
        source: LockedSource::Registry {
            registry: "nia".into(),
            namespace: "acme".into(),
            package: "json".into(),
            version: "1.4.2".into(),
            archive_digest: format!("blake3:{}", "a".repeat(64)),
            source_fingerprint: format!("blake3:{}", "b".repeat(64)),
        },
    };
    let lock = PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![entry],
    };
    lock.write_atomic(&path).unwrap();
    assert_eq!(PackageLock::read(&path).unwrap(), lock);
    let mut invalid = lock;
    let LockedSource::Registry { version, .. } = &mut invalid.package[0].source else {
        unreachable!();
    };
    *version = "1.4".into();
    assert!(invalid.write_atomic(&path).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn lockfile_rejects_registry_package_coordinates_from_multiple_registries() {
    let entry = |name: &str, registry: &str| LockedPackage {
        name: name.into(),
        source: LockedSource::Registry {
            registry: registry.into(),
            namespace: "acme".into(),
            package: "json".into(),
            version: "1.0.0".into(),
            archive_digest: format!("blake3:{}", "a".repeat(64)),
            source_fingerprint: format!("blake3:{}", "b".repeat(64)),
        },
    };
    let lock = PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![entry("public_json", "nia"), entry("internal_json", "corp")],
    };

    let error = lock.validate(io::ErrorKind::InvalidInput).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("one registry package from multiple registries")
    );
}

#[test]
fn lockfile_rejects_registry_aliases_with_different_content_bindings() {
    let entry = |name: &str, archive_byte: char, source_byte: char| LockedPackage {
        name: name.into(),
        source: LockedSource::Registry {
            registry: "nia".into(),
            namespace: "acme".into(),
            package: "json".into(),
            version: "1.0.0".into(),
            archive_digest: format!("blake3:{}", archive_byte.to_string().repeat(64)),
            source_fingerprint: format!("blake3:{}", source_byte.to_string().repeat(64)),
        },
    };
    let error = PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![entry("json", 'a', 'b'), entry("json_alias", 'c', 'd')],
    }
    .validate(io::ErrorKind::InvalidInput)
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("multiple archive or source fingerprints")
    );
}

#[test]
fn lockfile_allows_distinct_selectors_and_rejects_duplicate_identity() {
    let root = std::env::temp_dir().join(format!(
        "nia-lock-selectors-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("nia.lock");
    let entry = |selector: &str| LockedPackage {
        name: "regex".into(),
        source: LockedSource::Git {
            url: "https://example.com/regex.git".into(),
            selector: selector.into(),
            revision: "0123456789012345678901234567890123456789".into(),
            source_fingerprint: format!("blake3:{}", "a".repeat(64)),
        },
    };
    let lock = PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![entry("tag:v1"), entry("branch:main")],
    };
    lock.write_atomic(&path).unwrap();
    assert_eq!(PackageLock::read(&path).unwrap(), lock);

    let duplicate = PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![entry("branch:main"), entry("branch:main")],
    };
    assert_eq!(
        duplicate.write_atomic(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    let duplicate_text = toml::to_string(&duplicate).unwrap();
    fs::write(&path, duplicate_text).unwrap();
    assert_eq!(
        PackageLock::read(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn fetching_selector_preserves_other_lock_entries_for_same_source() {
    use std::process::Command;

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "nia-fetch-selectors-{}-{nonce}",
        std::process::id()
    ));
    let repository = root.join("upstream");
    let consumer = root.join("consumer");
    fs::create_dir_all(repository.join("src")).unwrap();
    fs::create_dir_all(&consumer).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&repository)
            .output()
            .expect("Git executable is required for the test fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["-c", "init.defaultBranch=main", "init", "-q"]);
    git(&["config", "user.email", "nia-test@example.invalid"]);
    git(&["config", "user.name", "Nia Test"]);
    fs::write(
        repository.join("nia.toml"),
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    fs::write(repository.join("src/root.nia"), "pub fun dependency() {}\n").unwrap();
    git(&["add", "nia.toml", "src"]);
    git(&["commit", "-qm", "fixture"]);
    let repository_url = format!(
        "file:///{}",
        repository.to_string_lossy().replace('\\', "/")
    );
    let old_entry = LockedPackage {
        name: "dep".into(),
        source: LockedSource::Git {
            url: repository_url.clone(),
            selector: "tag:previous".into(),
            revision: "0123456789012345678901234567890123456789".into(),
            source_fingerprint: format!("blake3:{}", "b".repeat(64)),
        },
    };
    PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![old_entry.clone()],
    }
    .write_atomic(&consumer.join("nia.lock"))
    .unwrap();

    let dependency = PackageDependency {
        name: "dep".into(),
        source: DependencySource::Git {
            url: repository_url,
            rev: None,
            tag: None,
            branch: Some("main".into()),
        },
        scope: DependencyScope::Runtime,
    };
    let mut fetcher = PackageFetcher::for_root(&consumer, LockPolicy::default()).unwrap();
    fetcher
        .resolve(
            &consumer,
            &PackageManifest::implicit("consumer").package,
            &dependency,
            &[],
        )
        .unwrap();
    assert!(fetcher.lock.package.contains(&old_entry));
    assert!(fetcher.lock.package.iter().any(|entry| {
        entry.name == "dep"
            && matches!(
                &entry.source,
                LockedSource::Git { selector, .. } if selector == "branch:main"
            )
    }));

    fs::remove_dir_all(root).unwrap();
}

fn definition(name: &str, kind: u8, owner: Option<DefinitionId>) -> DefinitionId {
    DefinitionId {
        module: ModuleId {
            package: package(),
            path: "src/root.nia".into(),
        },
        name: name.into(),
        kind,
        disambiguator: u64::from(kind),
        owner: owner.map(Box::new),
    }
}

#[test]
fn stable_identity_codecs_round_trip_nested_definitions() {
    let module = ModuleId {
        package: package(),
        path: "src/root.nia".into(),
    };
    let owner = definition("Container", 5, None);
    let member = definition("field", 6, Some(owner));

    assert_eq!(
        decode_module_id(&encode_module_id(&module).unwrap()).unwrap(),
        module
    );
    assert_eq!(
        decode_definition_id(&encode_definition_id(&member).unwrap()).unwrap(),
        member
    );
}

#[test]
fn stable_identity_codecs_reject_trailing_bytes_and_cross_module_owners() {
    let mut bytes = encode_module_id(&ModuleId {
        package: package(),
        path: "src/root.nia".into(),
    })
    .unwrap();
    bytes.push(0);
    assert_eq!(
        decode_module_id(&bytes),
        Err(MetadataError::InvalidManifest)
    );

    let mut member = definition("field", 6, None);
    member.owner = Some(Box::new(DefinitionId {
        module: ModuleId {
            package: package(),
            path: "src/other.nia".into(),
        },
        name: "Container".into(),
        kind: 5,
        disambiguator: 5,
        owner: None,
    }));
    assert_eq!(
        encode_definition_id(&member),
        Err(MetadataError::InvalidManifest)
    );
}

#[test]
fn stable_type_graph_round_trips_identity_rich_nodes() {
    let owner = definition("call", 2, None);
    let graph = StableTypeGraph {
        nodes: vec![
            StableTypeNode::Primitive(3),
            StableTypeNode::Named(owner.clone()),
            StableTypeNode::TraitObject {
                readonly: true,
                trait_id: StableTraitId::Source(owner.clone()),
                trait_arguments: vec![0],
                trait_const_arguments: vec![],
                associated_type_bindings: vec![StableAssociatedTypeBinding {
                    trait_id: None,
                    trait_arguments: vec![],
                    trait_const_arguments: vec![],
                    name: 42,
                    ty: 1,
                }],
            },
            StableTypeNode::ClosureState {
                owner,
                ordinal: 1,
                owner_instance: None,
                captures: vec![0],
                parameters: vec![1],
                result: 2,
            },
        ],
        roots: vec![3],
    };

    let bytes = encode_type_graph(&graph).unwrap();
    assert_eq!(decode_type_graph(&bytes).unwrap(), graph);
}

#[test]
fn stable_type_graph_rejects_forward_references_and_trailing_bytes() {
    let forward = StableTypeGraph {
        nodes: vec![
            StableTypeNode::Pointer {
                target: 1,
                readonly: true,
            },
            StableTypeNode::Primitive(3),
        ],
        roots: vec![0],
    };
    assert_eq!(forward.validate(), Err(MetadataError::InvalidManifest));

    let graph = StableTypeGraph {
        nodes: vec![StableTypeNode::Primitive(3)],
        roots: vec![0],
    };
    let mut bytes = encode_type_graph(&graph).unwrap();
    bytes.push(0);
    assert_eq!(
        decode_type_graph(&bytes),
        Err(MetadataError::InvalidManifest)
    );
}

#[test]
fn package_source_identity_is_stable_and_excludes_generated_trees() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-source-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("src/nested")).unwrap();
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::fs::create_dir_all(root.join("build/cache")).unwrap();
    std::fs::write(root.join("src/main.nia"), "main").unwrap();
    std::fs::write(root.join("src/nested/root.nia"), "lib").unwrap();
    std::fs::write(root.join("target/generated"), "one").unwrap();
    std::fs::write(root.join("build/cache/old"), "one").unwrap();
    let package = package();
    let first = package_source_identity(&root, package.clone()).unwrap();
    std::fs::write(root.join("target/generated"), "two").unwrap();
    std::fs::write(root.join("build/cache/old"), "two").unwrap();
    let second = package_source_identity(&root, package.clone()).unwrap();
    assert_eq!(first.source_fingerprint, second.source_fingerprint);
    assert_eq!(first.files, second.files);
    assert_eq!(first.files.len(), 2);
    std::fs::write(root.join("src/main.nia"), "changed").unwrap();
    let changed = package_source_identity(&root, package.clone()).unwrap();
    assert_ne!(first.source_fingerprint, changed.source_fingerprint);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_source_identity_streams_large_files() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-source-large-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let contents = vec![b'x'; 128 * 1024 + 17];
    let path = root.join("large.nia");
    std::fs::write(&path, &contents).unwrap();

    let identity = package_source_identity(&root, package()).unwrap();

    assert_eq!(identity.files.len(), 1);
    assert_eq!(identity.files[0].byte_len, contents.len() as u64);
    assert_eq!(
        identity.files[0].fingerprint,
        *blake3::hash(&contents).as_bytes()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_source_identity_does_not_follow_symlinks() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("nia-package-symlink-{}", std::process::id()));
    let outside = std::env::temp_dir().join(format!("nia-package-outside-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&outside, b"outside").unwrap();
    symlink(&outside, root.join("linked.nia")).unwrap();
    let root_directory = open_cache_root(&root.canonicalize().unwrap(), false).unwrap();
    assert!(
        open_source_file(&root_directory, OsStr::new("linked.nia"))
            .unwrap()
            .is_none()
    );
    let identity = package_source_identity(&root, package()).unwrap();
    assert!(identity.files.iter().all(|file| file.path != "linked.nia"));
    std::fs::remove_file(root.join("linked.nia")).unwrap();
    std::fs::remove_file(outside).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_source_identity_ignores_linked_source_roots() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!(
        "nia-package-linked-source-roots-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("actual")).unwrap();
    std::fs::create_dir_all(root.join("nested/actual")).unwrap();
    std::fs::write(root.join("actual/main.nia"), "actual").unwrap();
    std::fs::write(root.join("nested/actual/root.nia"), "nested").unwrap();
    symlink(root.join("actual"), root.join("linked")).unwrap();
    symlink(root.join("nested/actual"), root.join("nested/linked")).unwrap();

    let identity = package_source_identity_with_selection(
        &root,
        package(),
        &PackageSourceSelection {
            source_roots: vec!["linked".into(), "nested/linked".into()],
            excludes: Vec::new(),
        },
    )
    .unwrap();

    assert!(identity.files.is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_source_identity_ignores_junctioned_source_roots() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-junctioned-source-roots-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("actual")).unwrap();
    std::fs::create_dir_all(root.join("nested/actual")).unwrap();
    std::fs::write(root.join("actual/main.nia"), "actual").unwrap();
    std::fs::write(root.join("nested/actual/root.nia"), "nested").unwrap();
    for (link, target) in [
        (root.join("linked"), root.join("actual")),
        (
            root.join("nested").join("linked"),
            root.join("nested").join("actual"),
        ),
    ] {
        let output = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let identity = package_source_identity_with_selection(
        &root,
        package(),
        &PackageSourceSelection {
            source_roots: vec!["linked".into(), "nested/linked".into()],
            excludes: Vec::new(),
        },
    )
    .unwrap();

    assert!(identity.files.is_empty());
    std::fs::remove_dir(root.join("linked")).unwrap();
    std::fs::remove_dir(root.join("nested").join("linked")).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_source_identity_rejects_linked_package_roots() {
    use std::os::unix::fs::symlink;

    let root = lock_test_root("linked-source-root");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    fs::write(actual.join("main.nia"), "main").unwrap();
    symlink(&actual, &linked).unwrap();

    assert!(package_source_identity(&linked, package()).is_err());
    fs::remove_file(linked).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_source_identity_rejects_junctioned_package_roots() {
    let root = lock_test_root("junctioned-source-root");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    fs::write(actual.join("main.nia"), "main").unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&linked)
        .arg(&actual)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(package_source_identity(&linked, package()).is_err());
    fs::remove_dir(linked).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_source_identity_rejects_non_utf8_paths() {
    use std::os::unix::ffi::OsStrExt;

    let root = std::env::temp_dir().join(format!(
        "nia-package-non-utf8-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let invalid_name = std::ffi::OsStr::from_bytes(b"invalid-\xff.nia");
    match std::fs::write(root.join(invalid_name), b"source") {
        Ok(()) => {}
        // Darwin filesystems can reject a non-UTF-8 filename at creation,
        // before it can become an input to package source discovery.
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => {
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        Err(error) => panic!("cannot create non-UTF-8 source fixture: {error}"),
    }

    let error = package_source_identity(&root, package()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "package source paths must be valid UTF-8"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn selected_source_roots_and_excludes_are_canonical_inputs() {
    let root = std::env::temp_dir().join(format!("nia-package-selection-{}", std::process::id()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("examples")).unwrap();
    std::fs::write(root.join("src/root.nia"), "lib").unwrap();
    std::fs::write(root.join("examples/demo.nia"), "demo").unwrap();
    let package = package();
    let selection = PackageSourceSelection {
        source_roots: vec![".".into(), "examples".into(), "src/".into(), "src".into()],
        excludes: vec!["src/generated/".into(), "src/generated".into()],
    };
    let equivalent = PackageSourceSelection {
        source_roots: vec![".".into(), "src".into(), "examples".into()],
        excludes: vec!["src/generated".into()],
    };
    let first = package_source_identity_with_selection(&root, package.clone(), &selection).unwrap();
    let second =
        package_source_identity_with_selection(&root, package.clone(), &equivalent).unwrap();
    assert_eq!(first.source_fingerprint, second.source_fingerprint);
    assert_eq!(first.files.len(), 2);
    std::fs::write(root.join("examples/demo.nia"), "changed").unwrap();
    let changed = package_source_identity_with_selection(&root, package, &equivalent).unwrap();
    assert_ne!(first.source_fingerprint, changed.source_fingerprint);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_selection_normalizes_redundant_components() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-selection-normalize-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("src/generated")).unwrap();
    std::fs::write(root.join("src/root.nia"), "lib").unwrap();
    std::fs::write(root.join("src/generated/out.nia"), "generated").unwrap();

    let canonical = PackageSourceSelection {
        source_roots: vec!["src".into()],
        excludes: vec!["src/generated".into()],
    };
    let redundant = PackageSourceSelection {
        source_roots: vec!["./src//".into()],
        excludes: vec!["src/./generated//".into()],
    };
    let first = package_source_identity_with_selection(&root, package(), &canonical).unwrap();
    let second = package_source_identity_with_selection(&root, package(), &redundant).unwrap();
    assert_eq!(first.source_fingerprint, second.source_fingerprint);
    assert_eq!(first.files, second.files);

    for invalid in ["../src", "src/../lib", "/tmp/src", "C:/src", "src\\lib"] {
        let selection = PackageSourceSelection {
            source_roots: vec![invalid.into()],
            excludes: Vec::new(),
        };
        assert!(package_source_identity_with_selection(&root, package(), &selection).is_err());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_identity_covers_nested_output_named_modules() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-nested-output-names-{}",
        std::process::id()
    ));
    for directory in [
        "src/lib/build",
        "src/target",
        "src/dist",
        "target",
        "build",
        "src/.git",
    ] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(root.join("src/lib/build/util.nia"), "one").unwrap();
    std::fs::write(root.join("src/target/x.nia"), "x").unwrap();
    std::fs::write(root.join("src/dist/y.nia"), "y").unwrap();
    std::fs::write(root.join("target/out"), "out").unwrap();
    std::fs::write(root.join("build/out"), "out").unwrap();
    std::fs::write(root.join("src/.git/HEAD"), "head").unwrap();
    std::fs::write(root.join("src/nia.lock"), "lock").unwrap();

    let first = package_source_identity(&root, package()).unwrap();
    let paths = first
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            "src/dist/y.nia",
            "src/lib/build/util.nia",
            "src/target/x.nia"
        ]
    );
    std::fs::write(root.join("src/lib/build/util.nia"), "two").unwrap();
    let changed = package_source_identity(&root, package()).unwrap();
    assert_ne!(first.source_fingerprint, changed.source_fingerprint);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicitly_selected_reserved_source_root_is_included() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-reserved-source-root-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("build/nested/target")).unwrap();
    std::fs::create_dir_all(root.join("src/build")).unwrap();
    std::fs::write(root.join("build/main.nia"), "main").unwrap();
    std::fs::write(root.join("build/nested/target/generated.nia"), "generated").unwrap();
    std::fs::write(root.join("src/build/ignored.nia"), "ignored").unwrap();

    let package = package();
    let paths = |identity: &PackageSourceIdentity| {
        identity
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>()
    };
    // Only the package-root `build/` is skipped; nested ones are modules.
    let default_identity = package_source_identity(&root, package.clone()).unwrap();
    assert_eq!(paths(&default_identity), ["src/build/ignored.nia"]);

    let selected = PackageSourceSelection {
        source_roots: vec!["build".into(), "src/build".into()],
        excludes: Vec::new(),
    };
    let identity = package_source_identity_with_selection(&root, package, &selected).unwrap();
    assert_eq!(
        paths(&identity),
        [
            "build/main.nia",
            "build/nested/target/generated.nia",
            "src/build/ignored.nia"
        ]
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_identity_keeps_root_and_exclude_lists_distinct() {
    let root = std::env::temp_dir().join(format!(
        "nia-package-selection-boundary-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::create_dir_all(root.join("b")).unwrap();
    let first = PackageSourceSelection {
        source_roots: vec!["a".into()],
        excludes: vec!["b".into(), "c".into()],
    };
    let second = PackageSourceSelection {
        source_roots: vec!["a".into(), "b".into()],
        excludes: vec!["c".into()],
    };
    let first = package_source_identity_with_selection(&root, package(), &first).unwrap();
    let second = package_source_identity_with_selection(&root, package(), &second).unwrap();
    assert_ne!(first.source_fingerprint, second.source_fingerprint);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_manifest_reads_identity_selection_and_exact_protocol_epoch() {
    let root = std::env::temp_dir().join(format!("nia-manifest-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"demo\"\nversion = \"1.2.3\"\nprotocol-epoch = {PROTOCOL_EPOCH}\n[source]\nroots = [\"src\"]\nexclude = [\"src/generated\"]\n[build-dependencies]\nhelper = {{ path = \"../helper\" }}\n"
            ),
        )
        .unwrap();
    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(manifest.package.canonical_text(), "acme/demo@1.2.3");
    assert_eq!(manifest.source.source_roots, vec!["src"]);
    assert_eq!(manifest.source.excludes, vec!["src/generated"]);
    assert_eq!(manifest.dependencies[0].scope, DependencyScope::Build);
    manifest.validate_protocol_epoch().unwrap();
    for epoch in [PROTOCOL_EPOCH - 1, PROTOCOL_EPOCH + 1] {
        std::fs::write(
            root.join("nia.toml"),
            format!("[package]\nname = \"demo\"\nversion = \"1.0.0\"\nprotocol-epoch = {epoch}\n"),
        )
        .unwrap();
        assert!(
            PackageManifest::read(&root)
                .unwrap()
                .validate_protocol_epoch()
                .is_err()
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_manifest_requires_an_explicit_package_version() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-version-required-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("nia.toml"), "[package]\nname = \"demo\"\n").unwrap();
    let error = PackageManifest::read(&root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("package.version"));
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_manifest_rejects_symlinked_manifest_files() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!(
        "nia-manifest-symlink-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("outside.toml");
    std::fs::write(&target, "[package]\nname = \"demo\"\nversion = \"1.0.0\"\n").unwrap();
    symlink(&target, root.join("nia.toml")).unwrap();

    assert!(PackageManifest::read(&root).is_err());

    std::fs::remove_file(root.join("nia.toml")).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_manifest_rejects_junctioned_manifest_files() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-junction-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let target = root.join("outside");
    let link = root.join("nia.toml");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(
        target.join("manifest.toml"),
        "[package]\nname = \"demo\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(PackageManifest::read(&root).is_err());

    std::fs::remove_dir(link).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_manifest_enforces_byte_limit_before_utf8_decoding() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-bounds-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("nia.toml");
    let mut contents = vec![b'#'; MAX_MANIFEST_BYTES];
    std::fs::write(&path, &contents).unwrap();
    assert!(PackageManifest::read(&root).is_err());

    contents.push(0xff);
    std::fs::write(&path, &contents).unwrap();
    let error = PackageManifest::read(&root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "package manifest is too large");

    std::fs::write(&path, [0xff]).unwrap();
    assert_eq!(
        PackageManifest::read(&root).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn dependency_parser_keeps_colons_in_relative_paths_and_rejects_absolute_paths() {
    let root = std::env::temp_dir().join(format!("nia-dependency-path-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\nhelper = { path = \"../third:party\" }\n",
        )
        .unwrap();
    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(manifest.dependencies[0].name, "helper");
    assert_eq!(
        manifest.dependencies[0].source,
        DependencySource::Path("../third:party".into())
    );
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\nhelper = { path = \"/tmp/helper\" }\n",
        )
        .unwrap();
    assert!(PackageManifest::read(&root).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_members_inherit_package_fields_and_dependencies_explicitly() {
    let root = std::env::temp_dir().join(format!(
        "nia-workspace-inheritance-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let member = root.join("packages/app");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = [\"packages/app\"]\n[workspace.package]\nnamespace = \"example\"\nversion = \"0.3.0-dev\"\nprotocol-epoch = 1\n[workspace.dependencies]\njson = { path = \"vendor/json\" }\n",
        )
        .unwrap();
    std::fs::write(
            member.join("nia.toml"),
            "[package]\nname = \"app\"\nnamespace.workspace = true\nversion.workspace = true\nprotocol-epoch.workspace = true\n[dependencies]\njson.workspace = true\n",
        )
        .unwrap();

    let workspace = WorkspaceManifest::read(&root).unwrap();
    assert_eq!(workspace.members, ["packages/app"]);
    assert_eq!(workspace.package.namespace.as_deref(), Some("example"));
    let manifest = PackageManifest::read(&member).unwrap();
    assert_eq!(manifest.package.namespace, "example");
    assert_eq!(manifest.package.version.as_str(), "0.3.0-dev");
    assert_eq!(manifest.protocol_epoch, Some(1));
    assert_eq!(manifest.dependencies[0].name, "json");
    assert_eq!(
        manifest.dependencies[0].source,
        DependencySource::Path("../../vendor/json".into())
    );
    assert_eq!(
        WorkspaceManifest::discover_for_package(&member)
            .unwrap()
            .unwrap()
            .root,
        root.canonicalize().unwrap()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_members_cannot_configure_registries() {
    let root = std::env::temp_dir().join(format!(
        "nia-workspace-member-registries-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let member = root.join("app");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(root.join("nia.toml"), "[workspace]\nmembers = [\"app\"]\n").unwrap();
    std::fs::write(
            member.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[registries]\nnia = \"https://packages.example.test\"\n",
        )
        .unwrap();

    let error = PackageManifest::read(&member).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(
        error.to_string().contains("workspace root nia.toml"),
        "{error}"
    );

    // The same table is accepted on the workspace root.
    std::fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"app\"]\n[registries]\nnia = \"https://packages.example.test\"\n",
    )
    .unwrap();
    std::fs::write(
        member.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    PackageManifest::read(&member).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

fn profile_test_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "nia-profiles-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn profiles_declare_named_cpu_levels() {
    let root = profile_test_root("levels");
    let write = |profiles: &str| {
        std::fs::write(
            root.join("nia.toml"),
            format!("[package]\nname = \"app\"\nversion = \"1.0.0\"\n{profiles}"),
        )
        .unwrap();
    };
    write("[profile.release]\ncpu = \"x86_64-v3\"\n");
    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(
        manifest.profiles,
        BuildProfiles {
            debug: ProfileSettings::default(),
            release: ProfileSettings {
                cpu: Some(nia_target::CpuLevel::X86_64V3),
            },
        }
    );

    let rejected = |profiles: &str, expected: &str| {
        write(profiles);
        let error = PackageManifest::read(&root).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{profiles}");
        assert!(error.to_string().contains(expected), "{profiles}: {error}");
    };
    // A committed manifest cannot describe the machine that builds it.
    rejected(
        "[profile.release]\ncpu = \"native\"\n",
        "profile.release.cpu: `native` describes the machine running a build",
    );
    rejected(
        "[profile.debug]\ncpu = \"x86-64-v3\"\n",
        "profile.debug.cpu: unknown CPU level `x86-64-v3`",
    );
    rejected(
        "[profile.bench]\ncpu = \"x86_64-v2\"\n",
        "unknown build profile `bench`; profiles are `debug` and `release`",
    );
    rejected(
        "[profile.release]\nopt-level = 3\n",
        "unknown field `opt-level`",
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_members_build_under_the_root_profiles() {
    let root = profile_test_root("workspace");
    let member = root.join("app");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"app\"]\n[profile.release]\ncpu = \"x86_64-v2\"\n",
    )
    .unwrap();
    std::fs::write(
        member.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let manifest = PackageManifest::read(&member).unwrap();
    assert_eq!(
        manifest.profiles.release.cpu,
        Some(nia_target::CpuLevel::X86_64V2)
    );

    // A member's own table would never apply, so it is an error.
    std::fs::write(
        member.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[profile.release]\ncpu = \"x86_64-v3\"\n",
    )
    .unwrap();
    let error = PackageManifest::read(&member).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(
            error.to_string().contains(
                "workspace member `app` declares `[profile]`; configure profiles in the workspace root nia.toml"
            ),
            "{error}"
        );
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn workspace_members_reject_linked_directories() {
    use std::os::unix::fs::symlink;

    let root = lock_test_root("linked-workspace-member");
    let member_parent = root.join("packages");
    let outside = root.join("outside");
    let linked_member = member_parent.join("app");
    fs::create_dir_all(&member_parent).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"packages/app\"]\n",
    )
    .unwrap();
    fs::write(
        outside.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    symlink(&outside, &linked_member).unwrap();

    assert!(WorkspaceManifest::read(&root).is_err());
    assert!(!root.join("nia.lock").exists());
    fs::remove_file(linked_member).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_entry_points_reject_linked_start_directories() {
    use std::os::unix::fs::symlink;

    let root = lock_test_root("linked-package-entry");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    fs::write(
        actual.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    symlink(&actual, &linked).unwrap();

    assert!(WorkspaceManifest::discover(&linked).is_err());
    assert!(WorkspaceManifest::discover_for_package(&linked).is_err());
    assert!(update_lock(&linked, &[]).is_err());
    assert!(!actual.join("nia.lock").exists());
    assert!(!actual.join("build/packages.lock").exists());

    fs::remove_file(linked).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_entry_points_reject_junctioned_start_directories() {
    let root = lock_test_root("junctioned-package-entry");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    fs::write(
        actual.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&linked)
        .arg(&actual)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(WorkspaceManifest::discover(&linked).is_err());
    assert!(WorkspaceManifest::discover_for_package(&linked).is_err());
    assert!(update_lock(&linked, &[]).is_err());
    assert!(!actual.join("nia.lock").exists());
    assert!(!actual.join("build/packages.lock").exists());

    fs::remove_dir(linked).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn workspace_members_reject_junctioned_directories() {
    let root = lock_test_root("junctioned-workspace-member");
    let member_parent = root.join("packages");
    let outside = root.join("outside");
    let linked_member = member_parent.join("app");
    fs::create_dir_all(&member_parent).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"packages/app\"]\n",
    )
    .unwrap();
    fs::write(
        outside.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&linked_member)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(WorkspaceManifest::read(&root).is_err());
    assert!(!root.join("nia.lock").exists());
    fs::remove_dir(linked_member).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_can_also_be_a_package_and_inherit_its_own_fields() {
    let root = std::env::temp_dir().join(format!(
        "nia-workspace-root-package-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = [\".\"]\ndefault-members = [\".\"]\n[workspace.package]\nnamespace = \"example\"\nversion = \"1.2.3\"\n[package]\nname = \"root-app\"\nnamespace.workspace = true\nversion.workspace = true\n",
        )
        .unwrap();

    let workspace = WorkspaceManifest::read(&root).unwrap();
    let package = PackageManifest::read(&root).unwrap();
    assert_eq!(
        workspace.default_members.as_deref(),
        Some([".".to_owned()].as_slice())
    );
    assert_eq!(package.package.namespace, "example");
    assert_eq!(package.package.version.as_str(), "1.2.3");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_members_share_lock_and_package_cache_roots() {
    let root = std::env::temp_dir().join(format!(
        "nia-workspace-state-root-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let member = root.join("crates/app");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"crates/app\"]\n",
    )
    .unwrap();
    std::fs::write(
        member.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();

    let fetcher = PackageFetcher::for_root(&member, LockPolicy::default()).unwrap();
    assert_eq!(
        fetcher.lock_path,
        root.canonicalize().unwrap().join("nia.lock")
    );
    assert_eq!(
        fetcher.cache_root,
        root.canonicalize().unwrap().join("build/packages")
    );
    let cached = fetcher.cache_root.join("cached");
    fs::create_dir_all(&cached).unwrap();
    fs::write(
        cached.join("nia.toml"),
        "[package]\nname = \"cached\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    assert!(PackageManifest::read(&cached).is_ok());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_cache_rejects_linked_roots_and_entries() {
    let root = lock_test_root("package-cache-links");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let fetcher = PackageFetcher::for_root(&root, LockPolicy::default()).unwrap();
    let state = fetcher.cache_root.parent().unwrap();
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(state).unwrap();
    std::os::unix::fs::symlink(&outside, &fetcher.cache_root).unwrap();
    assert!(fetcher.package_cache(true).is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    fs::remove_file(&fetcher.cache_root).unwrap();
    fs::create_dir(&fetcher.cache_root).unwrap();
    std::os::unix::fs::symlink(&outside, fetcher.cache_root.join("cached")).unwrap();
    let cache = fetcher.package_cache(false).unwrap().unwrap();
    assert!(fetcher.cached_package(&cache, "cached").is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    fs::remove_file(fetcher.cache_root.join("cached")).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_cache_rejects_junctioned_roots_and_entries() {
    let root = lock_test_root("package-cache-junctions");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let fetcher = PackageFetcher::for_root(&root, LockPolicy::default()).unwrap();
    let state = fetcher.cache_root.parent().unwrap();
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(state).unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&fetcher.cache_root)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(fetcher.package_cache(true).is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());

    fs::remove_dir(&fetcher.cache_root).unwrap();
    fs::create_dir(&fetcher.cache_root).unwrap();
    let entry = fetcher.cache_root.join("cached");
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&entry)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let cache = fetcher.package_cache(false).unwrap().unwrap();
    assert!(fetcher.cached_package(&cache, "cached").is_err());
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    drop(cache);
    fs::remove_dir(entry).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_member_graph_resolves_all_declared_roots_together() {
    let root = lock_test_root("workspace-member-graph");
    for name in ["left", "right"] {
        let member = root.join(name);
        fs::create_dir_all(&member).unwrap();
        fs::write(
            member.join("nia.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"left\", \"right\"]\n",
    )
    .unwrap();
    let members = WorkspaceManifest::read(&root)
        .unwrap()
        .member_packages()
        .unwrap();

    let graph = PackageGraph::resolve_members_with_policy(&members, LockPolicy::default()).unwrap();

    assert_eq!(
        graph
            .nodes
            .iter()
            .map(|node| (node.root.as_str(), node.manifest.package.name.as_str()))
            .collect::<Vec<_>>(),
        [("left", "left"), ("right", "right")]
    );
    let outsider = WorkspaceMember {
        name: "outsider".into(),
        root: root.clone(),
    };
    let error =
        PackageGraph::resolve_members_with_policy(&[outsider], LockPolicy::default()).unwrap_err();
    assert!(error.to_string().contains("not a member of this workspace"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_globs_exclusions_and_independent_nested_workspaces() {
    let root = std::env::temp_dir().join(format!("nia-workspace-globs-{}", std::process::id()));
    for name in ["app", "core", "excluded"] {
        fs::create_dir_all(root.join("packages").join(name)).unwrap();
        fs::write(
            root.join("packages").join(name).join("nia.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n"),
        )
        .unwrap();
    }
    fs::write(root.join("nia.toml"), "[workspace]\nmembers = [\"packages/*\"]\ndefault-members = [\"packages/a*\"]\nexclude = [\"packages/excluded\"]\n").unwrap();
    let workspace = WorkspaceManifest::read(&root).unwrap();
    assert_eq!(workspace.members, ["packages/app", "packages/core"]);
    assert!(workspace.is_excluded_path("packages/excluded"));
    assert!(workspace.is_excluded_path("packages/excluded/nested"));
    assert!(!workspace.is_excluded_path("packages/app"));
    assert!(
        workspace
            .member_pattern_matches_path("packages/future")
            .unwrap()
    );
    assert!(
        !workspace
            .member_pattern_matches_path("packages/tools/future")
            .unwrap()
    );
    assert!(
        workspace
            .member_pattern_matches_path("packages/excluded")
            .unwrap()
    );
    assert_eq!(workspace.default_members.unwrap(), ["packages/app"]);
    assert!(
        WorkspaceManifest::discover(&root.join("packages/excluded"))
            .unwrap()
            .is_none()
    );
    assert!(PackageManifest::read(&root.join("packages/excluded")).is_ok());

    fs::write(
        root.join("packages/excluded/nia.toml"),
        "[workspace]\n[package]\nname = \"excluded\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    assert_eq!(
        WorkspaceManifest::discover(&root.join("packages/excluded"))
            .unwrap()
            .unwrap()
            .root,
        root.join("packages/excluded").canonicalize().unwrap()
    );
    fs::write(
        root.join("packages/core/nia.toml"),
        "[workspace]\n[package]\nname = \"core\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    assert!(
        WorkspaceManifest::read(&root)
            .unwrap_err()
            .to_string()
            .contains("nested workspace")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_rejects_unlisted_packages_invalid_patterns_and_ambiguous_names() {
    let root = std::env::temp_dir().join(format!("nia-workspace-invalid-{}", std::process::id()));
    for name in ["app", "other"] {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(
            root.join(name).join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
    }
    fs::write(root.join("nia.toml"), "[workspace]\nmembers = [\"app\"]\n").unwrap();
    assert!(
        WorkspaceManifest::discover(&root.join("other"))
            .unwrap_err()
            .to_string()
            .contains("not listed")
    );
    for pattern in ["../app", "..\\app", "[", "absent/*"] {
        fs::write(
            root.join("nia.toml"),
            format!("[workspace]\nmembers = ['{pattern}']\n"),
        )
        .unwrap();
        assert!(WorkspaceManifest::read(&root).is_err(), "{pattern}");
    }
    fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"app\", \"other\"]\n",
    )
    .unwrap();
    assert!(
        WorkspaceManifest::read(&root)
            .unwrap()
            .member_packages()
            .unwrap_err()
            .to_string()
            .contains("more than one package")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn root_package_source_identity_excludes_workspace_member_trees() {
    let root = std::env::temp_dir().join(format!(
        "nia-workspace-source-identity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("crates/lib/src")).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = [\"crates/lib\"]\n[package]\nname = \"root\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
    std::fs::write(
        root.join("crates/lib/nia.toml"),
        "[package]\nname = \"lib\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/main.nia"), "root").unwrap();
    std::fs::write(root.join("crates/lib/src/root.nia"), "one").unwrap();
    let first = package_source_identity(&root, package()).unwrap();
    std::fs::write(root.join("crates/lib/src/root.nia"), "two").unwrap();
    let second = package_source_identity(&root, package()).unwrap();
    assert_eq!(first.source_fingerprint, second.source_fingerprint);
    assert!(
        !first
            .files
            .iter()
            .any(|file| file.path.starts_with("crates/lib/"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_inheritance_requires_an_explicit_existing_value() {
    let root = std::env::temp_dir().join(format!(
        "nia-workspace-invalid-inheritance-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let member = root.join("app");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"app\"]\n[workspace.package]\nnamespace = \"example\"\n",
    )
    .unwrap();
    std::fs::write(
        member.join("nia.toml"),
        "[package]\nname = \"app\"\nversion.workspace = true\n",
    )
    .unwrap();
    let error = PackageManifest::read(&member).unwrap_err();
    assert!(
        error.to_string().contains("workspace.package"),
        "unexpected error: {error}"
    );

    std::fs::write(
        member.join("nia.toml"),
        "[package]\nname = \"app\"\nversion.workspace = false\n",
    )
    .unwrap();
    let error = PackageManifest::read(&member).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`package.version.workspace` must be true")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn workspace_dependency_references_reject_source_overrides() {
    let root = lock_test_root("workspace-dependency-source-overrides");
    let member = root.join("app");
    fs::create_dir_all(&member).unwrap();
    fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = [\"app\"]\n[workspace.dependencies]\njson = { path = \"vendor/json\" }\n",
        )
        .unwrap();
    for scope in ["build-dependencies", "dependencies", "dev-dependencies"] {
        for override_field in [
            "path = \"other\"",
            "git = \"https://example.test/json.git\"",
            "registry = \"nia\"",
            "package = \"acme/json\"",
            "version = \"^1.0\"",
            "rev = \"0123456789abcdef0123456789abcdef01234567\"",
            "tag = \"v1.0.0\"",
            "branch = \"main\"",
        ] {
            fs::write(
                    member.join("nia.toml"),
                    format!(
                        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[{scope}]\njson = {{ workspace = true, {override_field} }}\n"
                    ),
                )
                .unwrap();
            let error = PackageManifest::read(&member).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(
                error
                    .to_string()
                    .contains("cannot combine workspace inheritance"),
                "{scope}: {override_field}: {error}"
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_accepts_git_sources_with_one_optional_revision_selector() {
    let root = std::env::temp_dir().join(format!("nia-git-manifest-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[build-dependencies]\njson = { git = \"https://example.test/json.git\", tag = \"v1\" }\n[dependencies]\nregex = { git = \"ssh://git@example.test/regex.git\", rev = \"0123456789abcdef0123456789abcdef01234567\" }\n",
        )
        .unwrap();
    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(
        manifest.dependencies[0].source,
        DependencySource::Git {
            url: "https://example.test/json.git".into(),
            rev: None,
            tag: Some("v1".into()),
            branch: None,
        }
    );
    assert_eq!(manifest.dependencies[0].scope, DependencyScope::Build);
    assert_eq!(manifest.dependencies[1].scope, DependencyScope::Runtime);
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\nregex = { git = \"git@example.test:org/regex.git\" }\n",
        )
        .unwrap();
    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(
        manifest.dependencies[0].source,
        DependencySource::Git {
            url: "ssh://git@example.test/org/regex.git".into(),
            rev: None,
            tag: None,
            branch: None,
        }
    );
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\ninvalid = { git = \"https://example.test/x.git\", rev = \"a\", branch = \"main\" }\n",
        )
        .unwrap();
    assert!(PackageManifest::read(&root).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_rejects_malformed_git_revision_and_refs() {
    let root = std::env::temp_dir().join(format!(
        "nia-git-manifest-invalid-selectors-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    for declaration in [
        "dep = { git = \"https://example.test/dep.git\", rev = \"abc\" }",
        "dep = { git = \"https://example.test/dep.git\", branch = \"../main\" }",
        "dep = { git = \"https://example.test/dep.git\", tag = \"release@{1}\" }",
        "dep = { git = \"https://example.test/dep.git\", branch = \"main\\\\next\" }",
    ] {
        std::fs::write(
            root.join("nia.toml"),
            format!(
                "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\n{declaration}\n"
            ),
        )
        .unwrap();
        assert!(PackageManifest::read(&root).is_err(), "{declaration}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn registry_manifest_requires_one_named_registry_and_semver_requirement() {
    let root = std::env::temp_dir().join(format!(
        "nia-registry-manifest-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\njson = { registry = \"nia\", package = \"acme/json\", version = \"^1.4\" }\n",
        )
        .unwrap();
    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(
        manifest.dependencies[0].source,
        DependencySource::Registry {
            registry: "nia".into(),
            package: RegistryPackageName {
                namespace: "acme".into(),
                name: "json".into(),
            },
            requirement: PackageVersionRequirement::parse("^1.4").unwrap(),
        }
    );

    for declaration in [
        "json = { registry = \"nia\", package = \"acme/json\" }",
        "json = { registry = \"nia\", package = \"acme/json\", version = \"latest\" }",
        "json = { registry = \"Nia\", package = \"acme/json\", version = \"^1.4\" }",
        "json = { registry = \"nia\", package = \"acme/json\", version = \"^1.4\", path = \"../json\" }",
        "json = { registry = \"nia\", version = \"^1.4\" }",
        "json = { registry = \"nia\", package = \"Acme/json\", version = \"^1.4\" }",
        "json = { registry = \"nia\", package = \"acme\", version = \"^1.4\" }",
        "json = { version = \"^1.4\" }",
        "json = { path = \"../json\", version = \"^1.4\" }",
    ] {
        std::fs::write(
            root.join("nia.toml"),
            format!(
                "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\n{declaration}\n"
            ),
        )
        .unwrap();
        assert!(PackageManifest::read(&root).is_err(), "{declaration}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_resolves_registry_dependency_from_offline_cache() {
    let root = std::env::temp_dir().join(format!(
        "nia-registry-graph-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let consumer = root.join("consumer");
    fs::create_dir_all(&consumer).unwrap();
    fs::write(
            consumer.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n[registries]\n nia = \"https://registry.example.test\"\n",
        )
        .unwrap();
    let archive = {
        let entries = [
            (
                0u8,
                "nia.toml",
                b"[package]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"1.0.0\"\n"
                    .as_slice(),
            ),
            (
                0u8,
                "src/root.nia",
                b"pub fun value() -> i32 = 1;\n".as_slice(),
            ),
        ];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"NIAPKG\0\0");
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (kind, path, contents) in entries {
            bytes.push(kind);
            bytes.extend_from_slice(&(path.len() as u32).to_le_bytes());
            bytes.extend_from_slice(path.as_bytes());
            bytes.extend_from_slice(&(contents.len() as u64).to_le_bytes());
            bytes.extend_from_slice(contents);
        }
        bytes
    };
    let digest = *blake3::hash(&archive).as_bytes();
    let digest_text = format!("blake3:{}", hex_digest(&digest));
    let index = format!(
        "schema_version = 1\n[[packages]]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"1.0.0\"\narchive_url = \"https://cdn.example.test/json.nia\"\narchive_digest = \"{digest_text}\"\n"
    );
    let cache = RegistryCache::new(consumer.join("build/registry"));
    cache.write_index("nia", index.as_bytes()).unwrap();
    cache.write_archive(&digest, &archive).unwrap();
    let graph = PackageGraph::resolve_with_policy(
        &consumer,
        LockPolicy {
            locked: false,
            offline: true,
        },
    )
    .unwrap();
    assert!(
        graph
            .nodes
            .iter()
            .any(|node| node.manifest.package.name == "json")
    );
    let lock = PackageLock::read(&consumer.join("nia.lock")).unwrap();
    assert!(lock.package.iter().any(|entry| {
        matches!(
            &entry.source,
            LockedSource::Registry {
                registry,
                namespace,
                package,
                version,
                archive_digest,
                ..
            } if registry == "nia"
                && namespace == "acme"
                && package == "json"
                && version == "1.0.0"
                && archive_digest == &digest_text
        )
    }));
    fs::remove_file(consumer.join("build/registry/indexes/nia/index.toml")).unwrap();
    let lock_bytes = fs::read(consumer.join("nia.lock")).unwrap();
    PackageGraph::resolve(&consumer).unwrap();
    assert_eq!(fs::read(consumer.join("nia.lock")).unwrap(), lock_bytes);
    let locked_graph = PackageGraph::resolve_with_policy_and_registries(
        &consumer,
        LockPolicy {
            locked: true,
            offline: false,
        },
        BTreeMap::new(),
    )
    .unwrap();
    assert!(
        locked_graph
            .nodes
            .iter()
            .any(|node| node.manifest.package.name == "json")
    );
    let source_fingerprint = match &lock.package[0].source {
        LockedSource::Registry {
            source_fingerprint, ..
        } => source_fingerprint,
        _ => panic!("expected registry lock entry"),
    };
    let cached_package = consumer
        .join("build/packages")
        .join(&source_fingerprint[7..]);
    fs::write(
        cached_package.join("src/root.nia"),
        "pub fun value() -> i32 = 2;\n",
    )
    .unwrap();
    assert!(
        PackageGraph::resolve_with_policy_and_registries(
            &consumer,
            LockPolicy {
                locked: true,
                offline: false,
            },
            BTreeMap::new(),
        )
        .is_err()
    );
    fs::write(
        consumer.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    PackageGraph::resolve(&consumer).unwrap();
    assert!(
        PackageLock::read(&consumer.join("nia.lock"))
            .unwrap()
            .package
            .is_empty()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_restarts_when_later_registry_constraints_change_selection() {
    check_registry_graph_with_late_constraints(false);
}

#[test]
fn package_graph_restarts_with_cached_registry_constraints() {
    check_registry_graph_with_late_constraints(true);
}

fn check_registry_graph_with_late_constraints(warm_cache: bool) {
    let root = std::env::temp_dir().join(format!(
        "nia-registry-backtracking-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let consumer = root.join("consumer");
    fs::create_dir_all(&consumer).unwrap();
    fs::write(
            consumer.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\na = { registry = \"nia\", package = \"acme/a\", version = \"^1.0\" }\nz = { registry = \"nia\", package = \"acme/z\", version = \"^1.0\" }\n[registries]\nnia = \"https://registry.example.test\"\n",
        )
        .unwrap();
    let archive = |name: &str, version: &str, dependency: Option<&str>| {
        let manifest = match dependency {
            Some(requirement) => format!(
                "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"{version}\"\n[dependencies]\nshared = {{ registry = \"nia\", package = \"acme/shared\", version = \"{requirement}\" }}\n"
            ),
            None => format!(
                "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"{version}\"\n"
            ),
        };
        let entries = [
            (0u8, "nia.toml", manifest.as_bytes()),
            (
                0u8,
                "src/root.nia",
                b"pub fun value() -> i32 = 1;".as_slice(),
            ),
        ];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"NIAPKG\0\0");
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (kind, path, contents) in entries {
            bytes.push(kind);
            bytes.extend_from_slice(&(path.len() as u32).to_le_bytes());
            bytes.extend_from_slice(path.as_bytes());
            bytes.extend_from_slice(&(contents.len() as u64).to_le_bytes());
            bytes.extend_from_slice(contents);
        }
        bytes
    };
    let releases = [
        ("a", "1.0.0", Some(">=1.0.0, <1.1.0")),
        ("shared", "1.0.0", None),
        ("shared", "1.1.0", None),
        ("z", "1.0.0", Some("^1.0")),
    ];
    let cache = RegistryCache::new(consumer.join("build/registry"));
    let mut records = Vec::new();
    for (name, version, dependency) in releases {
        let bytes = archive(name, version, dependency);
        let digest = *blake3::hash(&bytes).as_bytes();
        let digest_text = format!("blake3:{}", hex_digest(&digest));
        cache.write_archive(&digest, &bytes).unwrap();
        records.push((name, version, digest_text));
    }
    records.sort_by_key(|(name, version, _)| (*name, *version));
    let mut index = String::from("schema_version = 1\n");
    for (name, version, digest) in records {
        index.push_str(&format!(
                "[[packages]]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"{version}\"\narchive_url = \"https://cdn.example.test/{name}-{version}.nia\"\narchive_digest = \"{digest}\"\n"
            ));
    }
    cache.write_index("nia", index.as_bytes()).unwrap();

    if warm_cache {
        let manifest_path = consumer.join("nia.toml");
        let manifest = fs::read(&manifest_path).unwrap();
        fs::write(
                &manifest_path,
                "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\nz = { registry = \"nia\", package = \"acme/z\", version = \"^1.0\" }\n[registries]\nnia = \"https://registry.example.test\"\n",
            )
            .unwrap();
        let graph = PackageGraph::resolve_with_policy(
            &consumer,
            LockPolicy {
                locked: false,
                offline: true,
            },
        )
        .unwrap();
        assert!(graph.nodes.iter().any(|node| {
            node.manifest.package.name == "shared"
                && node.manifest.package.version.as_str() == "1.1.0"
        }));
        fs::write(manifest_path, manifest).unwrap();
    }

    let graph = PackageGraph::resolve_with_policy(
        &consumer,
        LockPolicy {
            locked: false,
            offline: true,
        },
    )
    .unwrap();
    let shared_versions = graph
        .nodes
        .iter()
        .filter(|node| node.manifest.package.name == "shared")
        .map(|node| node.manifest.package.version.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(shared_versions, BTreeSet::from(["1.0.0"]));
    let lock = PackageLock::read(&consumer.join("nia.lock")).unwrap();
    assert_eq!(
        lock.package
            .iter()
            .filter_map(|entry| match &entry.source {
                LockedSource::Registry {
                    package, version, ..
                } if package == "shared" => {
                    Some(version.as_str())
                }
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["1.0.0"]
    );
    let lock_path = consumer.join("nia.lock");
    let original_lock = fs::read(&lock_path).unwrap();
    let manifest_path = consumer.join("nia.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap().replace(
            "[registries]",
            "shared = { registry = \"nia\", package = \"acme/shared\", version = \">=1.1.0\" }\n[registries]",
        );
    fs::write(manifest_path, manifest).unwrap();
    let error = PackageGraph::resolve_with_policy(
        &consumer,
        LockPolicy {
            locked: false,
            offline: true,
        },
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("no single version of acme/shared"),
        "{message}"
    );
    assert!(message.contains("app@1.0.0 requires >=1.1.0"), "{message}");
    assert!(
        message.contains("acme/a@1.0.0 requires >=1.0.0, <1.1.0"),
        "{message}"
    );
    assert!(message.contains("acme/z@1.0.0 requires ^1.0"), "{message}");
    assert!(message.contains(" -> a -> shared"), "{message}");
    assert!(message.contains(" -> z -> shared"), "{message}");
    assert_eq!(fs::read(&lock_path).unwrap(), original_lock);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn registry_requirements_are_part_of_the_canonical_graph_fingerprint() {
    let graph = |package_name: &str, requirement: &str| PackageGraph {
        nodes: vec![PackageGraphNode {
            manifest: PackageManifest {
                package: package(),
                protocol_epoch: None,
                library_path: None,
                artifacts: Vec::new(),
                source: PackageSourceSelection::default(),
                profiles: BuildProfiles::default(),
                dependencies: vec![PackageDependency {
                    name: "json".into(),
                    source: DependencySource::Registry {
                        registry: "nia".into(),
                        package: RegistryPackageName {
                            namespace: "acme".into(),
                            name: package_name.into(),
                        },
                        requirement: PackageVersionRequirement::parse(requirement).unwrap(),
                    },
                    scope: DependencyScope::Runtime,
                }],
            },
            root: String::new(),
            source_fingerprint: [0; 32],
        }],
        dependencies: Vec::new(),
    };

    assert_ne!(
        graph("json", "^1.4").fingerprint(),
        graph("json", "^2.0").fingerprint()
    );
    assert_ne!(
        graph("json", "^1.4").fingerprint(),
        graph("serde", "^1.4").fingerprint()
    );
}

#[test]
fn registry_solver_intersects_constraints_and_prefers_highest_stable_release() {
    let package = RegistryPackageName {
        namespace: "acme".into(),
        name: "json".into(),
    };
    let requiring_package = |name: &str| PackageId {
        namespace: "acme".into(),
        name: name.into(),
        version: PackageVersion::parse("1.0.0").unwrap(),
    };
    let constraint = |name: &str, requirement: &str, chain: &[&str]| RegistryVersionConstraint {
        package: package.clone(),
        requirement: PackageVersionRequirement::parse(requirement).unwrap(),
        requiring_package: requiring_package(name),
        dependency_chain: chain.iter().map(|part| (*part).into()).collect(),
    };
    let candidates =
        ["1.4.0", "1.6.2", "1.9.0", "2.0.0", "1.7.0-beta.1"].map(|version| PackageId {
            namespace: package.namespace.clone(),
            name: package.name.clone(),
            version: PackageVersion::parse(version).unwrap(),
        });
    let solved = solve_registry_versions(
        &[
            constraint("app", "^1.4", &["app", "json"]),
            constraint("tools", ">=1.6, <2.0", &["app", "tools", "json"]),
        ],
        &candidates,
    )
    .unwrap();
    assert_eq!(solved[&package].version.as_str(), "1.9.0");

    let metadata_candidates = [
        PackageId {
            namespace: package.namespace.clone(),
            name: package.name.clone(),
            version: PackageVersion::parse("1.9.0+one").unwrap(),
        },
        PackageId {
            namespace: package.namespace.clone(),
            name: package.name.clone(),
            version: PackageVersion::parse("1.9.0+two").unwrap(),
        },
    ];
    let reversed_candidates = [
        metadata_candidates[1].clone(),
        metadata_candidates[0].clone(),
    ];
    for candidates in [&metadata_candidates[..], &reversed_candidates[..]] {
        let selected =
            solve_registry_versions(&[constraint("app", "^1.4", &["app", "json"])], candidates)
                .unwrap();
        assert_eq!(selected[&package].version.as_str(), "1.9.0+two");
    }
    let numeric_build_metadata = [
        PackageId {
            namespace: package.namespace.clone(),
            name: package.name.clone(),
            version: PackageVersion::parse("1.9.0+9").unwrap(),
        },
        PackageId {
            namespace: package.namespace.clone(),
            name: package.name.clone(),
            version: PackageVersion::parse("1.9.0+10").unwrap(),
        },
    ];
    let selected = solve_registry_versions(
        &[constraint("app", "^1.4", &["app", "json"])],
        &numeric_build_metadata,
    )
    .unwrap();
    assert_eq!(selected[&package].version.as_str(), "1.9.0+9");
}

#[test]
fn registry_solver_only_admits_explicit_prereleases_and_reports_all_chains() {
    let package = RegistryPackageName {
        namespace: "acme".into(),
        name: "json".into(),
    };
    let requiring = PackageId {
        namespace: "acme".into(),
        name: "app".into(),
        version: PackageVersion::parse("1.0.0").unwrap(),
    };
    let constraint = |requirement: &str, chain: &[&str]| RegistryVersionConstraint {
        package: package.clone(),
        requirement: PackageVersionRequirement::parse(requirement).unwrap(),
        requiring_package: requiring.clone(),
        dependency_chain: chain.iter().map(|part| (*part).into()).collect(),
    };
    let candidate = |version: &str| PackageId {
        namespace: package.namespace.clone(),
        name: package.name.clone(),
        version: PackageVersion::parse(version).unwrap(),
    };

    let selected = solve_registry_versions(
        &[constraint("=1.5.0-beta.1", &["app", "json"])],
        &[candidate("1.5.0-beta.1"), candidate("1.4.0")],
    )
    .unwrap();
    assert_eq!(selected[&package].version.as_str(), "1.5.0-beta.1");

    let error = solve_registry_versions(
        &[
            constraint("^1.0", &["app", "first", "json"]),
            constraint("^2.0", &["app", "second", "json"]),
        ],
        &[candidate("1.8.0"), candidate("2.3.0")],
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("app -> first -> json"));
    assert!(error.contains("app -> second -> json"));
}

/// Creates a one-commit Git repository holding package `name` and returns
/// its `file:///` URL.
fn local_git_package(parent: &Path, name: &str) -> String {
    use std::process::Command;

    let repository = parent.join(name);
    std::fs::create_dir_all(repository.join("src")).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&repository)
            .output()
            .expect("Git executable is required for the test fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["-c", "init.defaultBranch=main", "init", "-q"]);
    git(&["config", "user.email", "nia-test@example.invalid"]);
    git(&["config", "user.name", "Nia Test"]);
    std::fs::write(
        repository.join("nia.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n"),
    )
    .unwrap();
    std::fs::write(repository.join("src/root.nia"), "pub fun dependency() {}\n").unwrap();
    git(&["add", "nia.toml", "src"]);
    git(&["commit", "-qm", "fixture"]);
    format!(
        "file:///{}",
        repository.to_string_lossy().replace('\\', "/")
    )
}

/// Adds a commit to a repository made by [`local_git_package`].
fn commit_upstream_change(repository: &Path, contents: &str) {
    use std::process::Command;

    std::fs::write(repository.join("src/root.nia"), contents).unwrap();
    for args in [&["add", "src"][..], &["commit", "-qm", "change"][..]] {
        let output = Command::new("git")
            .args(args)
            .current_dir(repository)
            .output()
            .expect("Git executable is required for the test fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn locked_rev(root: &Path, name: &str) -> String {
    let lock = PackageLock::read(&root.join("nia.lock")).unwrap();
    let entry = lock
        .package
        .into_iter()
        .find(|entry| entry.name == name)
        .unwrap();
    match entry.source {
        LockedSource::Git { revision, .. } => revision,
        LockedSource::Path { .. } | LockedSource::Registry { .. } => {
            panic!("expected Git lock entry")
        }
    }
}

#[test]
fn update_lock_refetches_moved_selectors() {
    let root = lock_test_root("update");
    let upstream = root.join("upstream");
    let first = local_git_package(&upstream, "first");
    let second = local_git_package(&upstream, "second");
    let consumer = root.join("consumer");
    std::fs::create_dir_all(&consumer).unwrap();
    std::fs::write(
            consumer.join("nia.toml"),
            format!(
                "[package]\nname = \"consumer\"\nversion = \"1.0.0\"\n[dependencies]\nfirst = {{ git = \"{first}\", branch = \"main\" }}\nsecond = {{ git = \"{second}\" }}\n"
            ),
        )
        .unwrap();
    PackageGraph::resolve(&consumer).unwrap();
    let first_rev = locked_rev(&consumer, "first");
    let second_rev = locked_rev(&consumer, "second");
    commit_upstream_change(&upstream.join("first"), "pub fun changed() {}\n");
    commit_upstream_change(&upstream.join("second"), "pub fun changed() {}\n");

    // An ordinary resolve keeps the locked commits.
    PackageGraph::resolve(&consumer).unwrap();
    assert_eq!(locked_rev(&consumer, "first"), first_rev);

    // Updating one name leaves the other entry alone.
    let updates = update_lock(&consumer, &["first".into()]).unwrap();
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].name, "first");
    assert_eq!(updates[0].old_value.as_deref(), Some(first_rev.as_str()));
    assert_ne!(locked_rev(&consumer, "first"), first_rev);
    assert_eq!(locked_rev(&consumer, "second"), second_rev);

    // Updating everything picks up the rest, and a second run is a no-op.
    let updates = update_lock(&consumer, &[]).unwrap();
    assert_eq!(
        updates
            .iter()
            .map(|update| update.name.as_str())
            .collect::<Vec<_>>(),
        ["second"]
    );
    assert!(update_lock(&consumer, &[]).unwrap().is_empty());

    let error = update_lock(&consumer, &["missing".into()]).unwrap_err();
    assert!(error.to_string().contains("`missing`"), "{error}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn lock_updates_report_registry_version_changes() {
    let source = |version: &str| LockedPackage {
        name: "json".into(),
        source: LockedSource::Registry {
            registry: "nia".into(),
            namespace: "acme".into(),
            package: "json".into(),
            version: version.into(),
            archive_digest: format!("blake3:{}", "00".repeat(32)),
            source_fingerprint: format!("blake3:{}", "11".repeat(32)),
        },
    };
    let updates = collect_lock_updates(&[source("1.0.0")], &[source("1.1.0")]);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].kind, LockUpdateKind::Registry);
    assert_eq!(updates[0].selector, "registry:nia/acme/json");
    assert_eq!(updates[0].old_value.as_deref(), Some("1.0.0"));
    assert_eq!(updates[0].new_value.as_deref(), Some("1.1.0"));
}

#[test]
fn registry_update_fetches_a_new_release_and_rewrites_the_lock() {
    use std::sync::{Arc, Mutex, mpsc};

    let root = lock_test_root("registry-update");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n[registries]\nnia = \"https://packages.example.test\"\n",
        )
        .unwrap();
    let make_archive = |version: &str, value: u8| {
        let manifest =
            format!("[package]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"{version}\"\n");
        let entries = [
            ("nia.toml", manifest.as_bytes()),
            ("src/root.nia", &[value][..]),
        ];
        let mut archive = Vec::new();
        archive.extend_from_slice(b"NIAPKG\0\0");
        archive.extend_from_slice(&1u32.to_le_bytes());
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (path, contents) in entries {
            archive.push(0);
            archive.extend_from_slice(&(path.len() as u32).to_le_bytes());
            archive.extend_from_slice(path.as_bytes());
            archive.extend_from_slice(&(contents.len() as u64).to_le_bytes());
            archive.extend_from_slice(contents);
        }
        archive
    };
    let archive_1 = make_archive("1.0.0", 1);
    let archive_2 = make_archive("1.1.0", 2);
    let digest_1 = *blake3::hash(&archive_1).as_bytes();
    let digest_2 = *blake3::hash(&archive_2).as_bytes();
    let index = |version: &str, digest: &[u8; 32]| {
        format!(
                "schema_version = 1\n[[packages]]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"{version}\"\narchive_url = \"https://cdn.example.test/json-{version}.nia\"\narchive_digest = \"blake3:{}\"\n",
                hex_digest(digest)
            )
            .into_bytes()
    };
    let state = Arc::new(Mutex::new(index("1.0.0", &digest_1)));
    let lock_probe = Arc::new(Mutex::new(None));
    let archives = Arc::new(BTreeMap::from([
        (
            "https://cdn.example.test/json-1.0.0.nia".to_owned(),
            archive_1,
        ),
        (
            "https://cdn.example.test/json-1.1.0.nia".to_owned(),
            archive_2,
        ),
    ]));
    let fetch: RegistryFetch = {
        let state = state.clone();
        let archives = archives.clone();
        let lock_probe = lock_probe.clone();
        let lock_path = root.join("build/packages.lock");
        Arc::new(move |url: &str| {
            if url == "https://packages.example.test/index.toml" {
                let mut probe = lock_probe.lock().unwrap();
                if probe.is_none() {
                    let (started_tx, started_rx) = mpsc::channel();
                    let (acquired_tx, acquired_rx) = mpsc::channel();
                    let lock_path = lock_path.clone();
                    let contender = std::thread::spawn(move || {
                        let lock = OpenOptions::new()
                            .create(true)
                            .truncate(false)
                            .read(true)
                            .write(true)
                            .open(lock_path)?;
                        started_tx.send(()).unwrap();
                        lock.lock()?;
                        acquired_tx.send(()).unwrap();
                        Ok::<_, io::Error>(())
                    });
                    started_rx.recv().unwrap();
                    assert!(
                        matches!(
                            acquired_rx.recv_timeout(std::time::Duration::from_millis(50)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ),
                        "another resolver acquired the package state lock during update"
                    );
                    *probe = Some((acquired_rx, contender));
                }
                return Ok(state.lock().unwrap().clone());
            }
            if let Some(archive) = archives.get(url) {
                return Ok(archive.clone());
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "unexpected registry URL",
            ))
        })
    };

    let initial = update_lock_with_registry_fetcher(&root, &[], fetch.clone()).unwrap();
    let (acquired, contender) = lock_probe.lock().unwrap().take().unwrap();
    contender.join().unwrap().unwrap();
    acquired.recv().unwrap();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].new_value.as_deref(), Some("1.0.0"));
    let first_lock = PackageLock::read(&root.join("nia.lock")).unwrap();
    let first_fingerprint = match &first_lock.package[0].source {
        LockedSource::Registry {
            version,
            source_fingerprint,
            ..
        } => {
            assert_eq!(version, "1.0.0");
            source_fingerprint.clone()
        }
        _ => panic!("expected registry lock entry"),
    };

    *state.lock().unwrap() = index("1.1.0", &digest_2);
    let updates = update_lock_with_registry_fetcher(&root, &[], fetch).unwrap();
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].kind, LockUpdateKind::Registry);
    assert_eq!(updates[0].old_value.as_deref(), Some("1.0.0"));
    assert_eq!(updates[0].new_value.as_deref(), Some("1.1.0"));

    let updated_lock = PackageLock::read(&root.join("nia.lock")).unwrap();
    let (version, fingerprint, archive_digest) = match &updated_lock.package[0].source {
        LockedSource::Registry {
            version,
            source_fingerprint,
            archive_digest,
            ..
        } => (version, source_fingerprint, archive_digest),
        _ => panic!("expected registry lock entry"),
    };
    assert_eq!(version, "1.1.0");
    assert_ne!(fingerprint, &first_fingerprint);
    assert_eq!(archive_digest, &format!("blake3:{}", hex_digest(&digest_2)));
    let package = root.join("build/packages").join(&fingerprint[7..]);
    assert_eq!(
        PackageManifest::read(&package)
            .unwrap()
            .package
            .version
            .as_str(),
        "1.1.0"
    );
    assert_eq!(std::fs::read(package.join("src/root.nia")).unwrap(), [2]);
    assert!(
        std::fs::read_dir(root.join("build/packages"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".fetch-"))
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn registry_update_keeps_explicit_refresh_across_aliases() {
    use std::sync::{Arc, Mutex};

    let root = lock_test_root("registry-update-aliases");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\nalpha = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\nbeta = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n[registries]\nnia = \"https://packages.example.test\"\n",
        )
        .unwrap();
    let make_archive = |version: &str| {
        let manifest =
            format!("[package]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"{version}\"\n");
        let entries = [
            ("nia.toml", manifest.as_bytes()),
            ("src/root.nia", b"x".as_slice()),
        ];
        let mut archive = Vec::new();
        archive.extend_from_slice(b"NIAPKG\0\0");
        archive.extend_from_slice(&1u32.to_le_bytes());
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (path, contents) in entries {
            archive.push(0);
            archive.extend_from_slice(&(path.len() as u32).to_le_bytes());
            archive.extend_from_slice(path.as_bytes());
            archive.extend_from_slice(&(contents.len() as u64).to_le_bytes());
            archive.extend_from_slice(contents);
        }
        archive
    };
    let archive_1 = make_archive("1.0.0");
    let archive_2 = make_archive("1.1.0");
    let digest_1 = *blake3::hash(&archive_1).as_bytes();
    let digest_2 = *blake3::hash(&archive_2).as_bytes();
    let index = |version: &str, digest: &[u8; 32]| {
        format!(
                "schema_version = 1\n[[packages]]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"{version}\"\narchive_url = \"https://cdn.example.test/json-{version}.nia\"\narchive_digest = \"blake3:{}\"\n",
                hex_digest(digest)
            )
            .into_bytes()
    };
    let state = Arc::new(Mutex::new(index("1.0.0", &digest_1)));
    let archives = Arc::new(BTreeMap::from([
        (
            "https://cdn.example.test/json-1.0.0.nia".to_owned(),
            archive_1,
        ),
        (
            "https://cdn.example.test/json-1.1.0.nia".to_owned(),
            archive_2,
        ),
    ]));
    let fetch: RegistryFetch = {
        let state = state.clone();
        let archives = archives.clone();
        Arc::new(move |url: &str| {
            if url == "https://packages.example.test/index.toml" {
                return Ok(state.lock().unwrap().clone());
            }
            archives
                .get(url)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unexpected registry URL"))
        })
    };

    let initial = update_lock_with_registry_fetcher(&root, &[], fetch.clone()).unwrap();
    assert_eq!(initial.len(), 1);
    let initial_lock = PackageLock::read(&root.join("nia.lock")).unwrap();
    assert_eq!(initial_lock.package.len(), 1);
    assert!(initial_lock.package.iter().all(|entry| matches!(
        &entry.source,
        LockedSource::Registry { version, .. } if version == "1.0.0"
    )));
    assert_eq!(initial_lock.package[0].name, "alpha");

    *state.lock().unwrap() = index("1.1.0", &digest_2);
    let updates =
        update_lock_with_registry_fetcher(&root, &["beta".into()], fetch.clone()).unwrap();
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].name, "beta");
    let lock = PackageLock::read(&root.join("nia.lock")).unwrap();
    assert!(lock.package.iter().all(|entry| matches!(
        &entry.source,
        LockedSource::Registry { version, .. } if version == "1.1.0"
    )));
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\nbeta = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n[registries]\nnia = \"https://packages.example.test\"\n",
        )
        .unwrap();
    PackageGraph::resolve_with_policy(
        &root,
        LockPolicy {
            locked: true,
            offline: false,
        },
    )
    .unwrap();
    update_lock_with_registry_fetcher(&root, &[], fetch).unwrap();
    let lock = PackageLock::read(&root.join("nia.lock")).unwrap();
    assert_eq!(lock.package[0].name, "beta");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_registry_update_restores_the_original_lockfile() {
    let root = lock_test_root("registry-update-rollback");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n[registries]\nnia = \"http://invalid.example.test\"\n",
        )
        .unwrap();
    let lock_path = root.join("nia.lock");
    PackageLock {
        version: LOCKFILE_VERSION,
        package: vec![LockedPackage {
            name: "json".into(),
            source: LockedSource::Registry {
                registry: "nia".into(),
                namespace: "acme".into(),
                package: "json".into(),
                version: "1.0.0".into(),
                archive_digest: format!("blake3:{}", "00".repeat(32)),
                source_fingerprint: format!("blake3:{}", "11".repeat(32)),
            },
        }],
    }
    .write_atomic(&lock_path)
    .unwrap();
    let original = format!(
        "# Preserve this lockfile exactly when update fails.\r\n{}",
        std::fs::read_to_string(&lock_path)
            .unwrap()
            .replace("version = 2", "version=2")
    );
    std::fs::write(&lock_path, original.as_bytes()).unwrap();

    let error = update_lock(&root, &[]).unwrap_err();

    assert!(error.to_string().contains("HTTPS"), "{error}");
    assert_eq!(std::fs::read(&lock_path).unwrap(), original.as_bytes());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_update_without_a_lockfile_preserves_absence() {
    let root = lock_test_root("registry-update-no-lock");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n[registries]\nnia = \"http://invalid.example.test\"\n",
        )
        .unwrap();
    let lock_path = root.join("nia.lock");
    let error = update_lock(&root, &[]).unwrap_err();
    assert!(error.to_string().contains("HTTPS"), "{error}");
    assert!(!lock_path.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_rolls_back_failures_after_lockfile_publication() {
    for original in [
        None,
        Some(b"# original\r\nversion=2\r\npackages=[]\r\n".as_slice()),
    ] {
        let root = lock_test_root("update-published-lock-rollback");
        fs::create_dir_all(&root).unwrap();
        let lock_path = root.join("nia.lock");
        if let Some(bytes) = original {
            fs::write(&lock_path, bytes).unwrap();
        }
        let (_, original_bytes) = PackageLock::read_snapshot(&lock_path).unwrap();
        let error = with_lockfile_rollback(&lock_path, original_bytes.as_deref(), || {
            PackageLock::default().write_atomic(&lock_path)?;
            assert!(lock_path.is_file());
            Err::<(), _>(io::Error::other("injected failure after lock publication"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "injected failure after lock publication");
        match original {
            Some(bytes) => assert_eq!(fs::read(&lock_path).unwrap(), bytes),
            None => assert!(!lock_path.exists()),
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn workspace_update_intersects_registry_constraints_across_members() {
    use std::sync::Arc;

    let root = lock_test_root("workspace-registry-conflict");
    let left = root.join("left");
    let right = root.join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(
            root.join("nia.toml"),
            "[workspace]\nmembers = [\"left\", \"right\"]\n[registries]\nnia = \"https://packages.example.test\"\n",
        )
        .unwrap();
    for (member_root, name, requirement) in [(&left, "left", "^1.0"), (&right, "right", "^2.0")] {
        fs::write(
                member_root.join("nia.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n[dependencies]\njson = {{ registry = \"nia\", package = \"acme/json\", version = \"{requirement}\" }}\n"
                ),
            )
            .unwrap();
    }

    let mut archives = BTreeMap::new();
    let mut records = String::from("schema_version = 1\n");
    for version in ["1.5.0", "2.1.0"] {
        let manifest =
            format!("[package]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"{version}\"\n");
        let entries = [
            ("nia.toml", manifest.as_bytes()),
            ("src/root.nia", b"pub fun value() -> i32 = 1;".as_slice()),
        ];
        let mut archive = Vec::new();
        archive.extend_from_slice(b"NIAPKG\0\0");
        archive.extend_from_slice(&1u32.to_le_bytes());
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (path, contents) in entries {
            archive.push(0);
            archive.extend_from_slice(&(path.len() as u32).to_le_bytes());
            archive.extend_from_slice(path.as_bytes());
            archive.extend_from_slice(&(contents.len() as u64).to_le_bytes());
            archive.extend_from_slice(contents);
        }
        let digest = *blake3::hash(&archive).as_bytes();
        let url = format!("https://cdn.example.test/json-{version}.nia");
        archives.insert(url.clone(), archive);
        records.push_str(&format!(
                "[[packages]]\nnamespace = \"acme\"\nname = \"json\"\nversion = \"{version}\"\narchive_url = \"{url}\"\narchive_digest = \"blake3:{}\"\n",
                hex_digest(&digest)
            ));
    }
    let index_url = "https://packages.example.test/index.toml";
    let index = records.into_bytes();
    let fetch: RegistryFetch = Arc::new(move |url| {
        if url == index_url {
            return Ok(index.clone());
        }
        archives
            .get(url)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unexpected registry URL"))
    });
    let lock_path = root.join("nia.lock");
    PackageLock::default().write_atomic(&lock_path).unwrap();
    let original_lock = fs::read(&lock_path).unwrap();

    let error = update_lock_with_registry_fetcher(&root, &[], fetch.clone()).unwrap_err();

    let message = error.to_string();
    assert!(message.contains("no single version"), "{message}");
    assert!(message.contains("left@1.0.0 -> json"), "{message}");
    assert!(message.contains("right@1.0.0 -> json"), "{message}");
    assert_eq!(fs::read(&lock_path).unwrap(), original_lock);

    fs::write(
            right.join("nia.toml"),
            "[package]\nname = \"right\"\nversion = \"1.0.0\"\n[dependencies]\njson = { registry = \"nia\", package = \"acme/json\", version = \"^1.0\" }\n",
        )
        .unwrap();
    let updates = update_lock_with_registry_fetcher(&root, &[], fetch).unwrap();
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].new_value.as_deref(), Some("1.5.0"));
    let lock = PackageLock::read(&lock_path).unwrap();
    assert_eq!(lock.package.len(), 1);
    let LockedSource::Registry { version, .. } = &lock.package[0].source else {
        panic!("expected one registry source entry")
    };
    assert_eq!(version, "1.5.0");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn locked_policy_rejects_lockfile_changes() {
    let root = lock_test_root("locked");
    let upstream = root.join("upstream");
    let first = local_git_package(&upstream, "first");
    let second = local_git_package(&upstream, "second");
    let consumer = root.join("consumer");
    std::fs::create_dir_all(&consumer).unwrap();
    let manifest = |dependencies: &str| {
        std::fs::write(
                consumer.join("nia.toml"),
                format!("[package]\nname = \"consumer\"\nversion = \"1.0.0\"\n[dependencies]\n{dependencies}"),
            )
            .unwrap();
    };
    let locked = LockPolicy {
        locked: true,
        offline: false,
    };

    // A dependency missing from the lock cannot be added.
    manifest(&format!("first = {{ git = \"{first}\" }}\n"));
    let error = PackageGraph::resolve_with_policy(&consumer, locked).unwrap_err();
    assert!(error.to_string().contains("--locked"), "{error}");
    assert!(!consumer.join("nia.lock").exists());

    // A matching lock resolves from cache but cannot fetch a missing checkout.
    PackageGraph::resolve(&consumer).unwrap();
    let lock = std::fs::read(consumer.join("nia.lock")).unwrap();
    PackageGraph::resolve_with_policy(&consumer, locked).unwrap();
    std::fs::remove_dir_all(consumer.join("build/packages")).unwrap();
    let error = PackageGraph::resolve_with_policy(&consumer, locked).unwrap_err();
    assert!(error.to_string().contains("--locked"), "{error}");
    assert_eq!(std::fs::read(consumer.join("nia.lock")).unwrap(), lock);

    // Neither adding nor removing an entry is allowed.
    manifest(&format!(
        "first = {{ git = \"{first}\" }}\nsecond = {{ git = \"{second}\" }}\n"
    ));
    assert!(PackageGraph::resolve_with_policy(&consumer, locked).is_err());
    manifest("");
    let error = PackageGraph::resolve_with_policy(&consumer, locked).unwrap_err();
    assert!(error.to_string().contains("--locked"), "{error}");
    assert_eq!(std::fs::read(consumer.join("nia.lock")).unwrap(), lock);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn offline_policy_uses_only_the_package_cache() {
    let root = lock_test_root("offline");
    let first = local_git_package(&root.join("upstream"), "first");
    let consumer = root.join("consumer");
    std::fs::create_dir_all(&consumer).unwrap();
    std::fs::write(
            consumer.join("nia.toml"),
            format!(
                "[package]\nname = \"consumer\"\nversion = \"1.0.0\"\n[dependencies]\nfirst = {{ git = \"{first}\" }}\n"
            ),
        )
        .unwrap();
    let offline = LockPolicy {
        locked: false,
        offline: true,
    };

    let error = PackageGraph::resolve_with_policy(&consumer, offline).unwrap_err();
    assert!(error.to_string().contains("--offline"), "{error}");

    PackageGraph::resolve(&consumer).unwrap();
    PackageGraph::resolve_with_policy(&consumer, offline).unwrap();
    std::fs::remove_dir_all(consumer.join("build/packages")).unwrap();
    let error = PackageGraph::resolve_with_policy(&consumer, offline).unwrap_err();
    assert!(error.to_string().contains("--offline"), "{error}");
    std::fs::remove_dir_all(root).unwrap();
}

fn lock_test_root(label: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("nia-lock-{label}-{}-{nonce}", std::process::id()))
}

fn locked_names(root: &Path) -> Vec<String> {
    PackageLock::read(&root.join("nia.lock"))
        .unwrap()
        .package
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

#[test]
fn package_graph_prunes_lock_entries_for_removed_dependencies() {
    let root = lock_test_root("prune");
    let upstream = root.join("upstream");
    let first = local_git_package(&upstream, "first");
    let second = local_git_package(&upstream, "second");
    let consumer = root.join("consumer");
    std::fs::create_dir_all(&consumer).unwrap();
    let manifest = |dependencies: &str| {
        std::fs::write(
                consumer.join("nia.toml"),
                format!("[package]\nname = \"consumer\"\nversion = \"1.0.0\"\n[dependencies]\n{dependencies}"),
            )
            .unwrap();
    };
    manifest(&format!(
        "first = {{ git = \"{first}\" }}\nsecond = {{ git = \"{second}\" }}\n"
    ));
    PackageGraph::resolve(&consumer).unwrap();
    assert_eq!(locked_names(&consumer), ["first", "second"]);

    manifest(&format!("first = {{ git = \"{first}\" }}\n"));
    PackageGraph::resolve(&consumer).unwrap();
    assert_eq!(locked_names(&consumer), ["first"]);

    manifest("");
    PackageGraph::resolve(&consumer).unwrap();
    assert!(locked_names(&consumer).is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_locks_root_development_dependencies() {
    let root = lock_test_root("dev");
    let fixtures = local_git_package(&root.join("upstream"), "fixtures");
    let consumer = root.join("consumer");
    std::fs::create_dir_all(&consumer).unwrap();
    std::fs::write(
            consumer.join("nia.toml"),
            format!(
                "[package]\nname = \"consumer\"\nversion = \"1.0.0\"\n[dev-dependencies]\nfixtures = {{ git = \"{fixtures}\" }}\n"
            ),
        )
        .unwrap();
    PackageGraph::resolve(&consumer).unwrap();
    assert_eq!(locked_names(&consumer), ["fixtures"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_keeps_other_workspace_member_entries() {
    let root = lock_test_root("workspace");
    let upstream = root.join("upstream");
    let left_dep = local_git_package(&upstream, "leftdep");
    let right_dep = local_git_package(&upstream, "rightdep");
    let workspace = root.join("workspace");
    for (member, dependency, url) in [
        ("left", "leftdep", &left_dep),
        ("right", "rightdep", &right_dep),
    ] {
        std::fs::create_dir_all(workspace.join(member)).unwrap();
        std::fs::write(
                workspace.join(member).join("nia.toml"),
                format!(
                    "[package]\nname = \"{member}\"\nversion = \"1.0.0\"\n[dependencies]\n{dependency} = {{ git = \"{url}\" }}\n"
                ),
            )
            .unwrap();
    }
    std::fs::write(
        workspace.join("nia.toml"),
        "[workspace]\nmembers = [\"left\", \"right\"]\n",
    )
    .unwrap();
    PackageGraph::resolve(&workspace.join("left")).unwrap();
    PackageGraph::resolve(&workspace.join("right")).unwrap();
    assert_eq!(locked_names(&workspace), ["leftdep", "rightdep"]);

    PackageGraph::resolve(&workspace.join("left")).unwrap();
    assert_eq!(locked_names(&workspace), ["leftdep", "rightdep"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_fetches_and_locks_a_local_git_dependency() {
    use std::process::Command;

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "nia-package-git-graph-{}-{nonce}",
        std::process::id()
    ));
    let repository = root.join("upstream");
    let consumer = root.join("consumer");
    std::fs::create_dir_all(repository.join("src")).unwrap();
    std::fs::create_dir_all(&consumer).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&repository)
            .output()
            .expect("Git executable is required for the test fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["-c", "init.defaultBranch=main", "init", "-q"]);
    git(&["config", "user.email", "nia-test@example.invalid"]);
    git(&["config", "user.name", "Nia Test"]);
    std::fs::write(
        repository.join("nia.toml"),
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    std::fs::write(repository.join("src/root.nia"), "pub fun dependency() {}\n").unwrap();
    git(&["add", "nia.toml", "src"]);
    git(&["commit", "-qm", "fixture"]);
    let repository_url = format!(
        "file:///{}",
        repository.to_string_lossy().replace('\\', "/")
    );
    std::fs::write(
            consumer.join("nia.toml"),
            format!(
                "[package]\nname = \"consumer\"\nversion = \"1.0.0\"\n[dependencies]\ndep = {{ git = \"{repository_url}\", branch = \"main\" }}\n"
            ),
        )
        .unwrap();

    let graph = PackageGraph::resolve(&consumer).unwrap();
    assert_eq!(graph.nodes.len(), 2);
    assert!(
        graph
            .nodes
            .iter()
            .any(|node| node.manifest.package.name == "dep")
    );
    let dependency_cache = consumer.join("build/packages");
    assert!(dependency_cache.is_dir());
    assert!(
        std::fs::read_dir(dependency_cache)
            .unwrap()
            .next()
            .is_some()
    );
    let lock = PackageLock::read(&consumer.join("nia.lock")).unwrap();
    assert_eq!(lock.package.len(), 1);
    let LockedSource::Git {
        selector,
        revision,
        source_fingerprint,
        ..
    } = &lock.package[0].source
    else {
        panic!("expected a Git lock entry");
    };
    assert_eq!(selector, "branch:main");
    assert_eq!(revision.len(), 40);
    assert!(source_fingerprint.starts_with("blake3:"));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_package_graph_resolves_without_loading_sources() {
    let root = std::env::temp_dir().join(format!("nia-graph-{}", std::process::id()));
    let dep = root.join("dep");
    std::fs::create_dir_all(&dep).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\ndep = { path = \"dep\" }\n",
        )
        .unwrap();
    std::fs::write(
        dep.join("nia.toml"),
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let graph = PackageGraph::resolve(&root).unwrap();
    assert_eq!(graph.nodes.len(), 2);
    assert!(
        graph
            .nodes
            .iter()
            .any(|node| node.manifest.package.name == "dep")
    );
    let first_fingerprint = graph.fingerprint();
    std::fs::write(dep.join("src.nia"), "changed").unwrap();
    let changed = PackageGraph::resolve(&root).unwrap();
    assert_ne!(first_fingerprint, changed.fingerprint());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_package_graph_reports_dependency_cycles() {
    let root = std::env::temp_dir().join(format!("nia-cycle-{}", std::process::id()));
    let dep = root.join("dep");
    std::fs::create_dir_all(&dep).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\ndep = { path = \"dep\" }\n",
        )
        .unwrap();
    std::fs::write(
            dep.join("nia.toml"),
            "[package]\nname = \"dep\"\nversion = \"1.0.0\"\n[dependencies]\nroot = { path = \"..\" }\n",
        )
        .unwrap();
    let error = PackageGraph::resolve(&root).unwrap_err();
    assert!(error.to_string().contains("dependency cycle"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_installed_manifest_edits_checks_cycles_without_writing_state() {
    let root = std::env::temp_dir().join(format!("nia-preview-deps-{}", std::process::id()));
    let dep = root.join("dep");
    std::fs::create_dir_all(&dep).unwrap();
    let root_manifest = "[package]\nname = \"root\"\nversion = \"1.0.0\"\n";
    let dep_manifest = "[package]\nname = \"dep\"\nversion = \"1.0.0\"\n";
    let root_file = root.join("nia.toml");
    let dep_file = dep.join("nia.toml");
    std::fs::write(&root_file, root_manifest).unwrap();
    std::fs::write(&dep_file, dep_manifest).unwrap();

    let mut edits = BTreeMap::from([(
        root.clone(),
        format!("{root_manifest}[dependencies]\ndep = {{ path = \"dep\" }}\n"),
    )]);
    PackageGraph::verify_installed_manifest_edits(&root, &edits).unwrap();

    edits.insert(
        dep.clone(),
        format!("{dep_manifest}[dependencies]\nroot = {{ path = \"..\" }}\n"),
    );
    let error = PackageGraph::verify_installed_manifest_edits(&root, &edits).unwrap_err();
    assert!(error.to_string().contains("dependency cycle"));
    assert_eq!(std::fs::read_to_string(root_file).unwrap(), root_manifest);
    assert_eq!(std::fs::read_to_string(dep_file).unwrap(), dep_manifest);
    assert!(!root.join("nia.lock").exists());
    assert!(!root.join("build").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_package_graph_names_dependency_without_manifest() {
    let root = std::env::temp_dir().join(format!("nia-no-manifest-{}", std::process::id()));
    std::fs::create_dir_all(root.join("vendor/mathlib")).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\nmathlib = { path = \"vendor/mathlib\" }\n",
        )
        .unwrap();
    let error = PackageGraph::resolve(&root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let message = error.to_string();
    assert!(message.contains("dependency `mathlib`"), "{message}");
    assert!(message.contains("does not contain nia.toml"), "{message}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_package_graph_names_missing_dependency_path() {
    let root = std::env::temp_dir().join(format!("nia-missing-dep-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\nmathlib = { path = \"vendor/mathlib\" }\n",
        )
        .unwrap();
    let error = PackageGraph::resolve(&root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let message = error.to_string();
    assert!(message.contains("dependency `mathlib`"), "{message}");
    assert!(message.contains("mathlib`:"), "{message}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn path_dependencies_are_locked_by_owner_path_and_source_fingerprint() {
    let root = lock_test_root("path-lock");
    let consumer = root.join("consumer");
    let dependency = root.join("vendor/json");
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::create_dir_all(dependency.join("src")).unwrap();
    fs::write(
            consumer.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { path = \"../vendor/json\" }\n",
        )
        .unwrap();
    fs::write(
        dependency.join("nia.toml"),
        "[package]\nname = \"json\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    fs::write(
        dependency.join("src/root.nia"),
        "pub fun value() -> i32 = 1;\n",
    )
    .unwrap();

    PackageGraph::resolve(&consumer).unwrap();
    let lock_path = consumer.join("nia.lock");
    let first_lock = fs::read(&lock_path).unwrap();
    let lock = PackageLock::read(&lock_path).unwrap();
    assert!(matches!(
        &lock.package[0].source,
        LockedSource::Path {
            owner,
            path,
            namespace,
            package,
            version,
            source_fingerprint,
        } if owner == "local/app@1.0.0"
            && path == "../vendor/json"
            && namespace == "local"
            && package == "json"
            && version == "1.0.0"
            && source_fingerprint.starts_with("blake3:")
    ));

    let locked = LockPolicy {
        locked: true,
        offline: true,
    };
    PackageGraph::resolve_with_policy(&consumer, locked).unwrap();
    fs::write(
        dependency.join("src/root.nia"),
        "pub fun value() -> i32 = 2;\n",
    )
    .unwrap();
    assert!(PackageGraph::resolve_with_policy(&consumer, locked).is_err());
    assert_eq!(fs::read(&lock_path).unwrap(), first_lock);
    PackageGraph::resolve(&consumer).unwrap();
    assert_ne!(fs::read(&lock_path).unwrap(), first_lock);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn path_dependencies_reject_linked_package_roots() {
    use std::os::unix::fs::symlink;

    let root = lock_test_root("linked-path-dependency");
    let consumer = root.join("consumer");
    let outside = root.join("outside");
    let link = consumer.join("vendor").join("json");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
            consumer.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { path = \"vendor/json\" }\n",
        )
        .unwrap();
    fs::write(
        outside.join("nia.toml"),
        "[package]\nname = \"json\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    symlink(&outside, &link).unwrap();

    assert!(PackageGraph::resolve(&consumer).is_err());
    assert!(!consumer.join("nia.lock").exists());
    fs::remove_file(link).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_graph_rejects_linked_root_directories() {
    use std::os::unix::fs::symlink;

    let root = lock_test_root("linked-graph-root");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    fs::write(
        actual.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    symlink(&actual, &linked).unwrap();

    assert!(PackageGraph::resolve(&linked).is_err());
    assert!(!actual.join("nia.lock").exists());
    fs::remove_file(linked).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn path_dependencies_reject_junctioned_package_roots() {
    let root = lock_test_root("junctioned-path-dependency");
    let consumer = root.join("consumer");
    let outside = root.join("outside");
    let link = consumer.join("vendor").join("json");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(
            consumer.join("nia.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n[dependencies]\njson = { path = \"vendor/json\" }\n",
        )
        .unwrap();
    fs::write(
        outside.join("nia.toml"),
        "[package]\nname = \"json\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(PackageGraph::resolve(&consumer).is_err());
    assert!(!consumer.join("nia.lock").exists());
    fs::remove_dir(link).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_graph_rejects_junctioned_root_directories() {
    let root = lock_test_root("junctioned-graph-root");
    let actual = root.join("actual");
    let linked = root.join("linked");
    fs::create_dir_all(&actual).unwrap();
    fs::write(
        actual.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&linked)
        .arg(&actual)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    assert!(PackageGraph::resolve(&linked).is_err());
    assert!(!actual.join("nia.lock").exists());
    fs::remove_dir(linked).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn local_package_graph_names_nested_dependency_chain() {
    let root = std::env::temp_dir().join(format!("nia-nested-dep-{}", std::process::id()));
    let json = root.join("vendor/json");
    let regex = json.join("vendor/regex");
    std::fs::create_dir_all(&regex).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\njson = { path = \"vendor/json\" }\n",
        )
        .unwrap();
    std::fs::write(
            json.join("nia.toml"),
            "[package]\nname = \"json\"\nversion = \"1.0.0\"\n[dependencies]\nregex = { path = \"vendor/regex\" }\n",
        )
        .unwrap();
    std::fs::write(
        regex.join("nia.toml"),
        "[package]\nname = \"regex\"\nversion = \"1.0.0\"\nunknown = 1\n",
    )
    .unwrap();
    let error = PackageGraph::resolve(&root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(
        error.to_string().contains("dependency `json/regex`"),
        "{error}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn dependency_scopes_require_explicit_development_selection() {
    let root = std::env::temp_dir().join(format!("nia-scopes-{}", std::process::id()));
    let build = root.join("build-dependency");
    let runtime = root.join("runtime");
    let development = root.join("development");
    std::fs::create_dir_all(&build).unwrap();
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&development).unwrap();
    std::fs::write(root.join("nia.toml"), "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[build-dependencies]\nbuild = { path = \"build-dependency\" }\n[dependencies]\nruntime = { path = \"runtime\" }\n[dev-dependencies]\ndevelopment = { path = \"development\" }\n").unwrap();
    for (dir, name) in [
        (&build, "build"),
        (&runtime, "runtime"),
        (&development, "development"),
    ] {
        std::fs::write(
            dir.join("nia.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n"),
        )
        .unwrap();
    }
    let graph = PackageGraph::resolve(&root).unwrap();
    assert_eq!(graph.nodes.len(), 4);
    assert!(graph.nodes.iter().any(|node| node.root == "development"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_root_packages_resolve_their_development_dependencies() {
    let root = std::env::temp_dir().join(format!("nia-report-{}", std::process::id()));
    let dependency = root.join("dependency");
    let tooling = root.join("tooling");
    std::fs::create_dir_all(&dependency).unwrap();
    std::fs::create_dir_all(&tooling).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\ndependency = { path = \"dependency\" }\n",
        )
        .unwrap();
    std::fs::write(
            dependency.join("nia.toml"),
            "[package]\nname = \"dependency\"\nversion = \"1.0.0\"\n[dev-dependencies]\ntooling = { path = \"../tooling\" }\n",
        )
        .unwrap();
    std::fs::write(
        tooling.join("nia.toml"),
        "[package]\nname = \"tooling\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let report = PackageGraph::resolve(&root).unwrap().report();
    assert_eq!(report.resolved.len(), 2);
    // A dependency's tests are never built, so its dev-dependency stays a
    // declared, unresolved edge.
    let edge = report
        .declared
        .iter()
        .find(|edge| edge.dependency.name == "tooling")
        .unwrap();
    assert_eq!(edge.dependency.scope, DependencyScope::Development);
    assert_eq!(edge.resolved_root, None);
    assert_eq!(edge.source_root, Some(tooling.canonicalize().unwrap()));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_checkout_keeps_each_dependency_class_decision() {
    let root = std::env::temp_dir().join(format!(
        "nia-shared-checkout-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[dependencies]\nruntime = { path = \"shared\" }\n[dev-dependencies]\ndevelopment = { path = \"shared\" }\n",
        )
        .unwrap();
    std::fs::write(
        shared.join("nia.toml"),
        "[package]\nname = \"shared\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();

    let graph = PackageGraph::resolve(&root).unwrap();
    // One checkout reached under two names is two logical package roots.
    assert_eq!(graph.nodes.len(), 3);
    let report = graph.report();
    let runtime = report
        .declared
        .iter()
        .find(|edge| edge.dependency.name == "runtime")
        .unwrap();
    let development = report
        .declared
        .iter()
        .find(|edge| edge.dependency.name == "development")
        .unwrap();
    assert_eq!(runtime.source_root, development.source_root);
    let selected_edges = report.declared;
    assert_eq!(
        selected_edges
            .iter()
            .find(|edge| edge.dependency.name == "runtime")
            .and_then(|edge| edge.resolved_root.as_deref()),
        Some("runtime")
    );
    assert_eq!(
        selected_edges
            .iter()
            .find(|edge| edge.dependency.name == "development")
            .and_then(|edge| edge.resolved_root.as_deref()),
        Some("development")
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_fingerprint_includes_library_manifest_semantics() {
    let root = std::env::temp_dir().join(format!(
        "nia-graph-library-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"src/first.nia\"\n[source]\nroots = [\"src\"]\n",
        )
        .unwrap();
    std::fs::write(root.join("src/first.nia"), "pub const value: u8 = 1;").unwrap();
    std::fs::write(root.join("src/second.nia"), "pub const value: u8 = 1;").unwrap();
    let first = PackageGraph::resolve(&root).unwrap().fingerprint();

    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"src/second.nia\"\n[source]\nroots = [\"src\"]\n",
        )
        .unwrap();
    let second = PackageGraph::resolve(&root).unwrap().fingerprint();

    assert_ne!(first, second);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_manifest_rejects_library_paths_outside_the_package() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-library-path-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"../outside.nia\"\n",
    )
    .unwrap();

    let error = PackageManifest::read(&root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("invalid package library path"));

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_manifest_requires_library_entry_in_selected_sources() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-library-selection-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    for manifest in [
        "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"root.nia\"\n[source]\nroots = [\"src\"]\n",
        "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"src/root.nia\"\n[source]\nroots = [\"src\"]\nexclude = [\"src/root.nia\"]\n",
    ] {
        std::fs::write(root.join("nia.toml"), manifest).unwrap();
        let error = PackageManifest::read(&root).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("included by source roots"));
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_manifest_reads_executables_and_tests_in_declaration_order() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-artifacts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"root\"\nversion = \"1.0.0\"\n\
             [[executable]]\nname = \"tool\"\npath = \"src/main.nia\"\n\
             [[executable]]\nname = \"boot\"\npath = \"src/boot.nia\"\nruntime = \"bare\"\n\
             [[test]]\nname = \"unit\"\npath = \"tests/./unit.nia\"\n",
    )
    .unwrap();

    let manifest = PackageManifest::read(&root).unwrap();
    assert_eq!(
        manifest.artifacts,
        [
            ManifestArtifact {
                kind: ArtifactKind::Executable,
                name: "tool".into(),
                path: "src/main.nia".into(),
                runtime: ArtifactRuntime::Freestanding,
            },
            ManifestArtifact {
                kind: ArtifactKind::Executable,
                name: "boot".into(),
                path: "src/boot.nia".into(),
                runtime: ArtifactRuntime::Bare,
            },
            ManifestArtifact {
                kind: ArtifactKind::Test,
                name: "unit".into(),
                path: "tests/unit.nia".into(),
                runtime: ArtifactRuntime::Freestanding,
            },
        ]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_artifact_names_must_be_publicly_selectable_steps() {
    for table in ["executable", "test"] {
        for name in [
            "-app",
            "--help",
            "-",
            ".",
            "..",
            "nia-internal-test-compile.app",
        ] {
            let source = format!(
                "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[[{table}]]\nname = {name:?}\npath = \"main.nia\"\n"
            );
            let raw: RawPackageManifest = toml::from_str(&source).unwrap();
            let error = PackageManifest::from_raw(Path::new("root"), raw, None).unwrap_err();
            assert!(
                error.to_string().contains("public build step"),
                "{table} {name}: {error}"
            );
        }
        for name in ["app", "unit.compile", ".hidden", "_", "0", "..."] {
            let source = format!(
                "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[[{table}]]\nname = {name:?}\npath = \"main.nia\"\n"
            );
            let raw: RawPackageManifest = toml::from_str(&source).unwrap();
            assert!(
                PackageManifest::from_raw(Path::new("root"), raw, None).is_ok(),
                "{table} {name}"
            );
        }
    }
}

#[test]
fn package_manifest_rejects_invalid_artifacts() {
    let root = std::env::temp_dir().join(format!(
        "nia-manifest-invalid-artifacts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let package = "[package]\nname = \"root\"\nversion = \"1.0.0\"\n";
    for (artifacts, expected) in [
        (
            "[[executable]]\nname = \"a b\"\npath = \"a.nia\"\n",
            "must be letters",
        ),
        (
            "[[executable]]\nname = \"test\"\npath = \"a.nia\"\n",
            "reserved",
        ),
        ("[[test]]\nname = \"all\"\npath = \"a.nia\"\n", "reserved"),
        ("[[test]]\nname = \"main\"\npath = \"a.nia\"\n", "reserved"),
        (
            "[[executable]]\nname = \"library\"\npath = \"a.nia\"\n",
            "reserved",
        ),
        (
            "[[executable]]\nname = \"run-a\"\npath = \"a.nia\"\n",
            "reserved",
        ),
        (
            "[[executable]]\nname = \"a\"\npath = \"a.nia\"\n[[test]]\nname = \"a\"\npath = \"b.nia\"\n",
            "declared more than once",
        ),
        (
            "[[test]]\nname = \"a\"\npath = \"../a.nia\"\n",
            "normalized relative",
        ),
        (
            "[[executable]]\nname = \"a\"\npath = \"a.nia\"\nruntime = \"hosted\"\n",
            "must be `freestanding` or `bare`",
        ),
        ("[[executable]]\nname = \"a\"\n", "missing field `path`"),
        (
            "[source]\nroots = [\"src\"]\n[[executable]]\nname = \"a\"\npath = \"a.nia\"\n",
            "included by source roots",
        ),
    ] {
        std::fs::write(root.join("nia.toml"), format!("{package}{artifacts}")).unwrap();
        let error = PackageManifest::read(&root).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{artifacts}");
        assert!(error.to_string().contains(expected), "{artifacts}: {error}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_graph_requires_root_artifact_files() {
    let root = std::env::temp_dir().join(format!(
        "nia-graph-artifact-files-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[[executable]]\nname = \"app\"\npath = \"src/main.nia\"\n",
        )
        .unwrap();
    assert!(PackageGraph::resolve(&root).is_err());
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.nia"), "").unwrap();
    PackageGraph::resolve(&root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn package_graph_rejects_library_symlinks_outside_the_package() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!(
        "nia-graph-library-symlink-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("src")).unwrap();
    let outside = root.with_extension("outside.nia");
    std::fs::write(&outside, "pub const value: u8 = 1;").unwrap();
    symlink(&outside, root.join("src/root.nia")).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"src/root.nia\"\n",
    )
    .unwrap();

    let error = PackageGraph::resolve(&root).unwrap_err();
    assert!(error.to_string().contains("must be a regular file"));

    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_file(outside).unwrap();
}

#[cfg(unix)]
#[test]
fn package_graph_rejects_library_paths_through_linked_directories() {
    use std::os::unix::fs::symlink;

    let root = lock_test_root("linked-library-directory");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("real")).unwrap();
    std::fs::write(root.join("real/root.nia"), "pub const value: u8 = 1;").unwrap();
    symlink(root.join("real"), root.join("src/linked")).unwrap();
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"src/linked/root.nia\"\n",
        )
        .unwrap();

    let error = PackageGraph::resolve(&root).unwrap_err();
    assert!(error.to_string().contains("must use real directories"));

    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn package_graph_rejects_library_paths_through_junctioned_directories() {
    let root = lock_test_root("junctioned-library-directory");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("real")).unwrap();
    std::fs::write(root.join("real/root.nia"), "pub const value: u8 = 1;").unwrap();
    let link = root.join("src").join("linked");
    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "New-Item",
            "-ItemType",
            "Junction",
            "-Path",
        ])
        .arg(&link)
        .args(["-Target"])
        .arg(root.join("real"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    std::fs::write(
            root.join("nia.toml"),
            "[package]\nname = \"root\"\nversion = \"1.0.0\"\n[library]\npath = \"src/linked/root.nia\"\n",
        )
        .unwrap();

    let error = PackageGraph::resolve(&root).unwrap_err();
    assert!(error.to_string().contains("must use real directories"));

    std::fs::remove_dir(link).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn type_graph_wire_fields_follow_the_protocol() {
    let graph = StableTypeGraph {
        nodes: vec![
            StableTypeNode::Primitive(7),
            StableTypeNode::Unit,
            StableTypeNode::Tuple(vec![1, 0]),
        ],
        roots: vec![0, 2],
    };
    let encoded = encode_type_graph(&graph).unwrap();
    // Inspect the wire fields independently of the production decoder.
    let mut input = encoded.as_slice();
    fn word(input: &mut &[u8]) -> u32 {
        u32::from_le_bytes(input.split_off(..4).unwrap().try_into().unwrap())
    }
    assert_eq!(input.split_off(..8).unwrap(), b"NIATYP\0\0");
    assert_eq!(word(&mut input), nia_compat::PROTOCOL_EPOCH, "schema");
    assert_eq!(word(&mut input), 3, "node count");
    assert_eq!(word(&mut input), 2, "root count");
    for root in graph.roots {
        assert_eq!(word(&mut input), root, "root index");
    }
    assert_eq!(input.split_off_first(), Some(&1), "primitive tag");
    assert_eq!(input.split_off_first(), Some(&7), "primitive payload");
    assert_eq!(input.split_off_first(), Some(&3), "unit tag");
    assert_eq!(input.split_off_first(), Some(&5), "tuple tag");
    assert_eq!(word(&mut input), 2, "tuple length");
    assert_eq!(word(&mut input), 1, "first element");
    assert_eq!(word(&mut input), 0, "second element");
    assert!(input.is_empty());
}

#[test]
fn type_graph_decoder_rejects_incomplete_and_incompatible_records() {
    let graph = StableTypeGraph {
        nodes: vec![StableTypeNode::Unit],
        roots: vec![0],
    };
    let bytes = encode_type_graph(&graph).unwrap();
    for end in 0..bytes.len() {
        assert_eq!(
            decode_type_graph(&bytes[..end]),
            Err(MetadataError::Truncated),
            "prefix {end}"
        );
    }
    let mut bad = bytes.clone();
    bad[0] ^= 1;
    assert_eq!(decode_type_graph(&bad), Err(MetadataError::BadMagic));
    let mut bad = bytes.clone();
    let incompatible = nia_compat::PROTOCOL_EPOCH.wrapping_add(1);
    bad[8..12].copy_from_slice(&incompatible.to_le_bytes());
    assert_eq!(
        decode_type_graph(&bad),
        Err(MetadataError::Schema(incompatible))
    );
    let mut bad = bytes;
    *bad.last_mut().unwrap() = u8::MAX;
    assert_eq!(decode_type_graph(&bad), Err(MetadataError::InvalidManifest));
}
