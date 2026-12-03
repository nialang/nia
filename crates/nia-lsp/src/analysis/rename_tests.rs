// SPDX-License-Identifier: GPL-3.0-or-later

use nia_test_support::{TestWorkload, acquire_test_resources, test_dir};

use super::{tests::test_session, *};

#[cfg(windows)]
#[test]
fn rename_accepts_lowercase_drive_uris_from_editors() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-lowercase-drive");
    let entry = root.join("root.nia");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    )
    .unwrap();
    std::fs::write(
        &entry,
        "fun amount() i32 { 1 }\nfun run() i32 { amount() }\n",
    )
    .unwrap();
    let mut editor_path = normalized(&entry);
    editor_path[..1].make_ascii_lowercase();
    let editor_uri = uri(Path::new(&editor_path)).unwrap();
    let decoded = path(&editor_uri).unwrap();
    assert_eq!(normalized(&decoded), normalized(&entry));
    assert!(rename_at(&decoded, "amount()", "quantity").is_ok());
}

#[test]
fn unreadable_plan_keeps_manifest_navigation_available() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-unreadable-build-plan");
    let entry = root.join("root.nia");
    let source = "fun amount() i32 { 1 }\nfun run() i32 { amount() }\n";
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    )
    .unwrap();
    std::fs::write(&entry, source).unwrap();
    let output = root.join("build/out");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("build-plan.bin"), b"invalid plan").unwrap();
    let mut session = test_session();
    let documents = Documents::new();
    let analysis = session.analyze(&documents, &entry).unwrap();
    assert_eq!(analysis.first_error(), None);
    assert_eq!(
        analysis
            .definition(&entry, Position::new(1, 18))
            .unwrap()
            .range
            .start,
        Position::new(0, 4)
    );
    let diagnostics = analysis.diagnostics(&entry, &Document::new(1, source.into()));
    let end = Position::new(1, 22);
    let file = analysis.file(&entry).unwrap();
    let offset = file.lines.offset(&file.text, end).unwrap();
    let (_, name) = analysis
        .rename_symbol_at(file, offset)
        .expect("callee at its end");
    assert_eq!(name.end, offset);
    assert_eq!(
        analysis.definition(&entry, end).unwrap().range.start,
        Position::new(0, 4)
    );
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::WARNING));
    assert!(
        diagnostics[0]
            .message
            .contains(&normalized(&output.join("build-plan.bin")))
    );
    let cancel = Cancellation::default();
    let index = session
        .workspace_index(&entry, &documents, &[], &cancel)
        .unwrap();
    assert_eq!(
        index
            .references(&analysis, &entry, Position::new(1, 18), false, &cancel)
            .unwrap()
            .len(),
        1
    );
    assert!(
        index
            .reference_coverage_warning(&normalized(&entry))
            .unwrap()
            .contains("build-plan.bin")
    );
    assert!(
        rename_at(&entry, "amount()", "quantity")
            .unwrap_err()
            .contains("build-plan.bin")
    );
}

#[test]
fn rename_checks_workspace_configuration_without_file_notifications() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-changed-configuration");
    let entry = root.join("root.nia");
    let manifest =
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n";
    std::fs::write(root.join("nia.toml"), manifest).unwrap();
    std::fs::write(
        &entry,
        "fun amount() i32 { 1 }\nfun run() i32 { amount() }\n",
    )
    .unwrap();
    let mut session = test_session();
    let documents = Documents::new();
    let cancel = Cancellation::default();
    let analysis = session.analyze(&documents, &entry).unwrap();
    let rename = |session: &mut Session| {
        session.rename(
            &analysis,
            &documents,
            crate::rename::Rename {
                path: &entry,
                position: Position::new(0, 4),
                new_name: "quantity",
                folders: &[],
                versioned: true,
                resource_rename: false,
            },
            &cancel,
        )
    };
    assert!(rename(&mut session).is_ok());

    let output = root.join("build/out");
    std::fs::create_dir_all(&output).unwrap();
    let plan = output.join("build-plan.bin");
    std::fs::write(&plan, b"invalid plan").unwrap();
    let error = rename(&mut session).unwrap_err();
    assert!(
        error.contains("build plan is corrupt") && error.contains("build-plan.bin"),
        "{error}"
    );
    std::fs::remove_file(&plan).unwrap();
    assert!(rename(&mut session).is_ok());

    std::fs::write(root.join("checks.nia"), "fun check() i32 { 42 }\n").unwrap();
    let updated = format!("{manifest}\n[[test]]\nname = \"check\"\npath = \"checks.nia\"\n");
    std::fs::write(root.join("nia.toml"), updated).unwrap();
    let error = rename(&mut session).unwrap_err();
    assert!(
        error.contains("Workspace build configuration changed"),
        "{error}"
    );
    assert!(rename(&mut session).is_ok());
}

#[test]
fn build_named_library_module_keeps_its_owner_in_navigation_and_rename() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-build-module-owner");
    let entry = root.join("root.nia");
    let build = root.join("build.nia");
    let commands = root.join("build/commands.nia");
    std::fs::create_dir(root.join("build")).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    )
    .unwrap();
    std::fs::write(&entry, "module build;\nfun run() i32 { build::amount() }\n").unwrap();
    std::fs::write(
        &build,
        "module commands;\npub fun amount() i32 { commands::value() }\n",
    )
    .unwrap();
    std::fs::write(&commands, "pub fun value() i32 { 1 }\n").unwrap();
    let documents = Documents::from([(
        build.clone(),
        OpenDocument {
            uri: uri(&build).unwrap(),
            document: Document::new(
                2,
                "module commands;\npub fun amount() i32 { commands::value() + 1 }\n".into(),
            ),
        },
    )]);
    let mut session = test_session();
    let analysis = session.analyze(&documents, &build).unwrap();
    assert_eq!(analysis.first_error(), None);
    assert_eq!(
        analysis
            .definition(&build, Position::new(1, 34))
            .unwrap()
            .uri,
        uri(&commands).unwrap()
    );
    let edit = session
        .rename(
            &analysis,
            &documents,
            crate::rename::Rename {
                path: &build,
                position: Position::new(1, 34),
                new_name: "quantity",
                folders: &[],
                versioned: true,
                resource_rename: false,
            },
            &Cancellation::default(),
        )
        .unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].text_document.version, Some(2));
    assert_eq!(edits[1].text_document.uri, uri(&commands).unwrap());
}

#[test]
fn build_hook_still_contributes_its_independent_context() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-build-hook-owner");
    let entry = root.join("root.nia");
    let build = root.join("build.nia");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    )
    .unwrap();
    std::fs::write(&entry, "module build;\n").unwrap();
    std::fs::write(
        &build,
        "using std::build;\npub fun build(b: &mut build::Build) build::Error!() { _ = b; !() }\n",
    )
    .unwrap();
    let mut session = test_session();
    let symbols = session
        .workspace_symbols(
            &Documents::new(),
            &[root.to_path_buf()],
            &Cancellation::default(),
        )
        .unwrap();
    assert!(symbols.files.is_empty());
    assert!(
        symbols
            .entries
            .iter()
            .any(|entry| entry.request.check.entry_path.as_str() == normalized(&build))
    );
    let index = session
        .workspace_index(&entry, &Documents::new(), &[], &Cancellation::default())
        .unwrap();
    let build_entry = index
        .entries
        .iter()
        .find(|entry| entry.request.check.entry_path.as_str() == normalized(&build))
        .expect("build candidate is indexed");
    assert!(matches!(
        build_entry.coverage,
        crate::workspace::Coverage::Complete
    ));
    assert_eq!(
        build_entry.request.context.runtime,
        nia_build_plan::Runtime::Bare
    );
    let warning = index
        .reference_coverage_warning(&normalized(&entry))
        .unwrap();
    assert!(warning.contains("no configured build plan"), "{warning}");
    let documents = Documents::new();
    let analysis = session.analyze(&documents, &entry).unwrap();
    assert_eq!(analysis.first_error(), None);
    assert!(
        analysis
            .diagnostics(&entry, &Document::new(1, "module build;\n".into()))
            .iter()
            .any(|diagnostic| diagnostic.message.contains("no configured build plan"))
    );
}

#[test]
fn opening_a_build_script_child_uses_the_build_dependency_scope() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-build-child-owner");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    write(
        "nia.toml",
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n\
         [library]\npath = \"root.nia\"\n\
         [build-dependencies]\nhelper = { path = \"helper\" }\n",
    );
    write("root.nia", "pub fun library() i32 { 0 }\n");
    write(
        "build.nia",
        "using std::build;\nmodule options;\n\
         pub fun build(b: &mut build::Build) build::Error!() { _ = b; _ = options::value(); !() }\n",
    );
    let child = write("options.nia", "pub fun value() i32 { 0 }\n");
    write(
        "helper/nia.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    );
    let helper = write("helper/root.nia", "pub fun amount() i32 { 42 }\n");
    let edited = "pub fun value() i32 { helper::amount() }\n";
    let documents = Documents::from([(
        child.clone(),
        OpenDocument {
            uri: uri(&child).unwrap(),
            document: Document::new(1, edited.into()),
        },
    )]);
    let analysis = test_session().analyze(&documents, &child).unwrap();
    assert_eq!(analysis.first_error(), None);
    assert_eq!(
        analysis
            .definition(&child, Position::new(0, 31))
            .unwrap()
            .uri,
        uri(&helper).unwrap()
    );
}

#[test]
fn unopened_callers_remain_indexed_beside_a_broken_package() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-unopened-caller");
    let write = |relative: &str, text: &str| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    write(
        "api/nia.toml",
        "[package]\nname='api'\nversion='1.0.0'\n[library]\npath='root.nia'\n",
    );
    write(
        "client/nia.toml",
        "[package]\nname='client'\nversion='1.0.0'\n[library]\npath='root.nia'\n[dependencies]\napi={path='../api'}\n",
    );
    write("broken/nia.toml", "[package\n");
    let api = write("api/root.nia", "pub fun amount() i32 { 1 }");
    let client = write(
        "client/root.nia",
        "using api; pub fun read() i32 { api::amount() }",
    );
    let broken = write("broken/root.nia", "fun incomplete() {}");
    let documents = Documents::new();
    let cancel = Cancellation::default();
    let folders = [root.to_path_buf()];
    for explicit in [false, true] {
        if explicit {
            write(
                "nia.toml",
                "[workspace]\nmembers=['api','client','broken']\n",
            );
        }
        let mut session = test_session();
        let analysis = session.analyze(&documents, &api).unwrap();
        assert_eq!(analysis.first_error(), None);
        let index = session
            .workspace_index(&api, &documents, &folders, &cancel)
            .unwrap();
        let broken_root = broken.parent().unwrap();
        let manifest_error =
            &index.configuration.package_errors[Path::new(&normalized(broken_root))];
        assert!(
            manifest_error
                .replace('\\', "/")
                .starts_with(&normalized(&broken_root.join("nia.toml"))),
            "{manifest_error}"
        );
        assert_eq!(index.symbols("amount", &cancel).unwrap().len(), 1);
        let position = Position::new(0, 8);
        let refs = index
            .references(&analysis, &api, position, false, &cancel)
            .unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].uri, uri(&client).unwrap());
        let edit = session
            .rename(
                &analysis,
                &documents,
                crate::rename::Rename {
                    path: &api,
                    position,
                    new_name: "quantity",
                    folders: &folders,
                    versioned: true,
                    resource_rename: false,
                },
                &cancel,
            )
            .unwrap();
        let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
            panic!("expected document edits")
        };
        assert_eq!(
            edits
                .iter()
                .map(|edit| edit.text_document.uri.clone())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([uri(&api).unwrap(), uri(&client).unwrap()])
        );
        let err = session
            .analyze(&documents, &broken)
            .err()
            .expect("broken manifest");
        assert!(err.replace('\\', "/").contains("broken/nia.toml"), "{err}");
        if explicit {
            let generated = root.join("build/out/client/generated.nia");
            assert_eq!(
                session
                    .projects
                    .package(&generated)
                    .unwrap()
                    .unwrap()
                    .source_root(),
                PathBuf::from(normalized(client.parent().unwrap()))
            );
        }
    }
    // This caller still declares its dependency on api, but loading its
    // other dependency now prevents the compiler from indexing any uses.
    write(
        "client/nia.toml",
        "[package]\nname='client'\nversion='1.0.0'\n[library]\npath='root.nia'\n[dependencies]\napi={path='../api'}\nbroken={path='../broken'}\n",
    );
    let mut session = test_session();
    let analysis = session.analyze(&documents, &api).unwrap();
    let error = session
        .rename(
            &analysis,
            &documents,
            crate::rename::Rename {
                path: &api,
                position: Position::new(0, 8),
                new_name: "quantity",
                folders: &folders,
                versioned: true,
                resource_rename: false,
            },
            &cancel,
        )
        .unwrap_err();
    assert!(
        error.contains("client") && error.contains("broken"),
        "{error}"
    );
}

#[test]
fn workspace_implementation_search_follows_trait_and_member_bindings_across_packages() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-workspace-implementations");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    write("nia.toml", "[workspace]\nmembers = [\"api\", \"client\"]\n");
    write(
        "api/nia.toml",
        "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    );
    let api = write(
        "api/root.nia",
        "pub trait Source { fun read(&self) i32; }\n",
    );
    write(
        "client/nia.toml",
        "[package]\nname = \"client\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n\
         [dependencies]\napi = { path = \"../api\" }\n",
    );
    let client = write("client/root.nia", "pub struct Value {}\n");
    let documents = Documents::from([(
        client.clone(),
        OpenDocument {
            uri: uri(&client).unwrap(),
            document: Document::new(
                1,
                concat!(
                    "pub struct Value {}\n",
                    "extend Value : api::Source { fun read(&self) i32 { 42 } }\n",
                    "fun consume[T](src: &T) i32 where T: api::Source { src.read() + src.read() }\n",
                ).into(),
            ),
        },
    )]);
    let mut session = test_session();
    let analysis = session.analyze(&documents, &api).unwrap();
    let cancel = Cancellation::default();
    let index = session
        .workspace_index(&api, &documents, &[root.to_path_buf()], &cancel)
        .unwrap();
    for (position, expected_column) in [(Position::new(0, 12), 15), (Position::new(0, 24), 33)] {
        let locations = index
            .implementations(&analysis, &api, position, &cancel)
            .unwrap();
        assert_eq!(locations.len(), 1, "{position:?}");
        assert_eq!(locations[0].uri, uri(&client).unwrap());
        assert_eq!(locations[0].range.start, Position::new(1, expected_column));
    }
    let method = analysis
        .prepare_call_hierarchy(&api, Position::new(0, 24), 1)
        .unwrap();
    assert_eq!(method.kind, lsp_types::SymbolKind::METHOD);
    let context: crate::workspace::CallHierarchyContext =
        serde_json::from_value(method.data.clone().unwrap()).unwrap();
    let incoming = index
        .call_relations(&method, &context, true, &cancel)
        .unwrap();
    let [(caller, spans)] = incoming.as_slice() else {
        panic!("expected one caller from the client package, got {incoming:?}");
    };
    assert_eq!(caller.uri, uri(&client).unwrap());
    assert_eq!(caller.name, "consume");
    assert_eq!(spans.len(), 2);
    assert_eq!(
        index
            .call_relations(caller, &context, false, &cancel)
            .unwrap(),
        vec![(method, spans.clone())]
    );
}

#[test]
fn rename_updates_associated_types_in_implementations_projections_and_bounds() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-associated-types");
    let path = root.join("root.nia");
    std::fs::write(&path, concat!(
        "trait Source { type Item; fun get(&self) [Self as Source]::Item; }\n",
        "struct Value {}\n",
        "extend Value : Source { type Item = i32; fun get(&self) i32 { 1 } }\n",
        "fun read[T](source: &T) [T as Source]::Item where T: Source[Item = i32] { source.get() }\n",
    )).unwrap();
    let edit = rename_at(&path, "Item;", "Output").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(edits[0].edits.len(), 5);
}

#[test]
fn rename_updates_trait_constants_in_implementations_and_projections() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-associated-constants");
    let path = root.join("root.nia");
    std::fs::write(
        &path,
        concat!(
            "trait Lanes { const COUNT: usize; }\n",
            "struct Value {}\n",
            "extend Value : Lanes { const COUNT: usize = 1; }\n",
            "fun count[T]() usize where T: Lanes { [T as Lanes]::COUNT }\n",
            "fun count_value() usize { Value::COUNT }\n",
        ),
    )
    .unwrap();
    let edit = rename_at(&path, "COUNT:", "SIZE").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(edits[0].edits.len(), 4);
}

fn rename_at(path: &Path, token: &str, new_name: &str) -> Result<lsp_types::WorkspaceEdit, String> {
    let documents = Documents::new();
    let analysis = test_session().analyze(&documents, path)?;
    let file = analysis.file(path).unwrap();
    let start = file.text.find(token).unwrap();
    test_session().rename(
        &analysis,
        &documents,
        crate::rename::Rename {
            path,
            position: file.lines.range(&file.text, Span::new(start, start)).start,
            new_name,
            folders: &[],
            versioned: true,
            resource_rename: true,
        },
        &Cancellation::default(),
    )
}

#[test]
fn rename_tracks_local_names_through_shorthand_fields_and_nested_captures() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-captures");
    let entry = root.join("root.nia");
    let source = concat!(
        "struct P { x: i32 }\n",
        "fun read() i32 {\n",
        "    let x = 2;\n",
        "    let add = \\[x] a -> { let f = \\[x] b -> x + b; f(a) };\n",
        "    let pair = P { x };\n",
        "    add(pair.x)\n",
        "}\n",
    );
    std::fs::write(&entry, source).unwrap();
    let edit = rename_at(&entry, "x = 2", "value").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(changes)) = edit.document_changes else {
        panic!("expected source edits");
    };
    let document = Document::new(0, source.into());
    let mut edited = source.to_owned();
    for edit in changes[0].edits.iter().rev() {
        let lsp_types::OneOf::Left(edit) = edit else {
            panic!("expected plain edit")
        };
        let start = document.lines.offset(source, edit.range.start).unwrap();
        let end = document.lines.offset(source, edit.range.end).unwrap();
        edited.replace_range(start..end, &edit.new_text);
    }
    assert!(edited.contains(r"\[value] a -> { let f = \[value] b -> value + b;"));
    assert!(edited.contains("let pair = P { x: value };"));
    assert!(edited.contains("add(pair.x)"));
}

#[test]
fn rename_accepts_source_modules_under_target() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-editable-target-module");
    std::fs::create_dir(root.join("target")).unwrap();
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname='fixture'\nversion='1.0.0'\n[library]\npath='root.nia'\n",
    )
    .unwrap();
    std::fs::write(root.join("root.nia"), "pub module target;").unwrap();
    std::fs::write(root.join("target.nia"), "pub module item;").unwrap();
    let source = root.join("target/item.nia");
    std::fs::write(&source, "pub fun amount() i32 { 42 }").unwrap();
    rename_at(&source, "amount()", "quantity").unwrap();
}

#[test]
fn generic_parameter_references_stay_in_their_declaring_scope() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-generic-definition");
    let entry = root.join("root.nia");
    let source = concat!(
        "fun first[T, N: usize](xs: &[T; N]) usize { N }\n",
        "fun other[T, N: usize](xs: &[T; N]) usize { let N = 2usize; N }\n",
    );
    std::fs::write(&entry, source).unwrap();
    let analysis = test_session().analyze(&Documents::new(), &entry).unwrap();
    assert_eq!(analysis.first_error(), None);
    let lines = Lines::new(source);
    for (needle, declaration) in [("T; N", "T, N"), ("N])", "N: usize"), ("N }", "N: usize")] {
        let position = lines.position(source, source.find(needle).unwrap());
        let target = analysis.definition(&entry, position).expect(needle);
        assert_eq!(
            target.range.start,
            lines.position(source, source.find(declaration).unwrap())
        );
    }
    let shadow = lines.position(source, source.rfind("N }").unwrap());
    assert_eq!(
        analysis.definition(&entry, shadow).unwrap().range.start,
        lines.position(source, source.find("N = 2").unwrap())
    );
    for (needle, replacement, count) in [("T, N", "Element", 2), ("N: usize", "Count", 3)] {
        let edit = rename_at(&entry, needle, replacement).unwrap();
        let Some(lsp_types::DocumentChanges::Edits(files)) = edit.document_changes else {
            panic!("expected versioned edits")
        };
        assert_eq!(files[0].edits.len(), count);
    }
}

#[test]
fn rename_indexes_associated_function_calls() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-associated-function-uses");
    let source = root.join("root.nia");
    std::fs::write(&source, "struct Point { x: i32 }\nextend Point { fun origin() Point { .{ x: 0 } } }\nfun read() Point { Point::origin() }").unwrap();
    let analysis = test_session().analyze(&Documents::new(), &source).unwrap();
    let position = Position::new(2, 29);
    let location = analysis
        .definition(&source, position)
        .expect("definition of associated call");
    assert_eq!(location.range.start.line, 1);
    assert_eq!(analysis.references(&source, position, true).len(), 2);
    let edit = rename_at(&source, "origin()", "zero").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(files)) = edit.document_changes else {
        panic!("expected versioned edits")
    };
    assert_eq!(files[0].edits.len(), 2);
}

#[test]
fn rename_checks_the_new_name_in_inactive_statements() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-inactive-rename-capture");
    let source = root.join("root.nia");
    std::fs::write(
        &source,
        "static total: i32 = 10;\nfun run() i32 { let sum = 1; @[release] return total; sum }",
    )
    .unwrap();
    assert!(rename_at(&source, "sum =", "total").is_err());
    assert!(rename_at(&source, "sum =", "amount").is_ok());
}

#[test]
fn rename_rejects_edits_when_parse_recovery_hides_name_conflicts() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-syntax-error");
    let source = root.join("root.nia");
    std::fs::write(
        &source,
        "fun make() i32 { 1 }\nfun broken() i32 { let x = ; 2 }\n",
    )
    .unwrap();
    let error = rename_at(&source, "make()", "broken").unwrap_err();
    assert!(error.contains("syntax errors"), "{error}");
}

#[test]
fn rename_preserves_the_native_symbol_of_an_extern_declaration() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-ffi");
    let path = root.join("root.nia");
    std::fs::write(
        &path,
        concat!(
            "extern fun native() i32;\n",
            "@[linkName(\"other_native\")] extern fun explicit() i32;\n",
            "pub extern fun exported() i32 { native() + explicit() }\n",
        ),
    )
    .unwrap();
    for (old, new, expected) in [
        (
            "native()",
            "call_native",
            vec!["@[linkName(\"native\")] ", "call_native", "call_native"],
        ),
        (
            "explicit()",
            "call_explicit",
            vec!["call_explicit", "call_explicit"],
        ),
        (
            "exported()",
            "call_exported",
            vec!["@[exportName(\"exported\")] ", "call_exported"],
        ),
    ] {
        let edit = rename_at(&path, old, new).unwrap();
        let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
            panic!("expected text edits");
        };
        let actual: Vec<_> = edits[0]
            .edits
            .iter()
            .map(|edit| match edit {
                lsp_types::OneOf::Left(edit) => edit.new_text.as_str(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn rename_follows_a_public_alias_through_an_explicit_import() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-public-alias");
    let entry = root.join("root.nia");
    std::fs::write(
        &entry,
        concat!(
            "module facade;\nmodule original;\n",
            "using facade::amount;\n",
            "fun use_it() i32 { amount() + facade::amount() + original::amount() }\n",
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("facade.nia"),
        "pub using super::original::amount as amount;\n",
    )
    .unwrap();
    std::fs::write(root.join("original.nia"), "pub fun amount() i32 { 1 }\n").unwrap();
    let edit = rename_at(&entry, "amount;", "quantity").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(
        edits
            .iter()
            .map(|edit| edit.edits.len())
            .collect::<Vec<_>>(),
        [1, 3]
    );
    std::fs::write(
        &entry,
        concat!(
            "module outer;\nmodule facade;\nmodule original;\n",
            "using outer::*;\n",
            "fun use_it() i32 { amount() + outer::amount() + original::amount() }\n",
        ),
    )
    .unwrap();
    std::fs::write(root.join("outer.nia"), "pub using super::facade::*;\n").unwrap();
    let edit = rename_at(&entry, "amount()", "quantity").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(
        edits
            .iter()
            .map(|edit| edit.edits.len())
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn rename_follows_a_public_module_alias_through_chained_imports() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-public-module-alias");
    let path = root.join("root.nia");
    std::fs::write(&path, concat!(
        "module origin;\nmodule aliases;\nmodule forward;\n",
        "using forward::visible;\n",
        "fun value() i32 { visible::amount() + aliases::visible::amount() + origin::amount() }\n",
    )).unwrap();
    std::fs::write(root.join("origin.nia"), "pub fun amount() i32 { 1 }\n").unwrap();
    std::fs::write(
        root.join("aliases.nia"),
        "pub using super::origin as visible;\n",
    )
    .unwrap();
    std::fs::write(
        root.join("forward.nia"),
        "pub using super::aliases::visible;\n",
    )
    .unwrap();
    let edit = rename_at(&path, "visible;", "renamed").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(
        edits
            .iter()
            .map(|edit| edit.edits.len())
            .collect::<Vec<_>>(),
        [1, 1, 3]
    );
}

#[test]
fn rename_preserves_earlier_diagnostics_and_rejects_new_ones() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-diagnostics");
    let entry = root.join("root.nia");
    let source = concat!(
        "pub fun amount() i32 { 1 }\n",
        "pub fun taken() i32 { 2 }\n",
        "fun use_it() i32 { _ = amount(); missing() }\n",
        "fun wrong_type() bool { amount() }\n",
    );
    std::fs::write(&entry, source).unwrap();
    let documents = Documents::new();
    let mut session = test_session();
    let analysis = session.analyze(&documents, &entry).unwrap();
    assert!(
        analysis
            .errors()
            .any(|item| item.diagnostic.summary.contains("missing"))
    );
    let folders = [root.to_path_buf()];
    let mut rename = |new_name| {
        session.rename(
            &analysis,
            &documents,
            crate::rename::Rename {
                path: &entry,
                position: Position::new(0, 9),
                new_name,
                folders: &folders,
                versioned: false,
                resource_rename: false,
            },
            &Cancellation::default(),
        )
    };
    let edit = rename("available_quantity").unwrap();
    assert_eq!(edit.changes.unwrap()[&uri(&entry).unwrap()].len(), 3);
    assert!(rename("taken").unwrap_err().contains("Rename would break"),);
}

#[test]
fn rename_only_requires_bindings_in_entries_that_can_reach_the_declaration() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-reachable-entries");
    std::fs::write(
        root.join("nia.toml"),
        "[workspace]\nmembers = [\"api\", \"client\"]\n",
    )
    .unwrap();
    for name in ["api", "client"] {
        let package = root.join(name);
        std::fs::create_dir(&package).unwrap();
        std::fs::write(
            package.join("nia.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n[library]\npath = \"root.nia\"\n"),
        )
        .unwrap();
    }
    let entry = root.join("api/root.nia");
    std::fs::write(&entry, "pub fun amount() i32 { 42 }\n").unwrap();
    std::fs::write(root.join("client/root.nia"), "fun run() i32 { amount() }\n").unwrap();
    let coverage = || {
        test_session()
            .workspace_index(&entry, &Documents::new(), &[], &Cancellation::default())
            .unwrap()
            .reference_coverage_warning(&normalized(&entry))
    };
    assert_eq!(coverage(), None);
    let edit = rename_at(&entry, "amount()", "quantity").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].text_document.uri, uri(&entry).unwrap());

    let manifest = root.join("client/nia.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        format!("{text}\n[dependencies]\napi = {{ path = \"../api\" }}\n"),
    )
    .unwrap();
    assert!(coverage().is_some_and(|warning| warning.contains("client/root.nia")));
    let error = rename_at(&entry, "amount()", "quantity").unwrap_err();
    assert!(
        error.contains("Cannot determine every use") && error.contains("client/root.nia"),
        "{error}"
    );
}

#[test]
fn rename_moves_a_module_and_its_child_directory() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-module");
    let entry = root.join("root.nia");
    std::fs::create_dir(root.join("outer")).unwrap();
    std::fs::write(
        &entry,
        concat!(
            "module outer;\n",
            "using root::outer as local;\n",
            "fun use_it() i32 { outer::inner::value() + local::inner::value() }\n",
        ),
    )
    .unwrap();
    std::fs::write(root.join("outer.nia"), "pub module inner;\n").unwrap();
    std::fs::write(root.join("outer/inner.nia"), "pub fun value() i32 { 2 }\n").unwrap();
    let edit = rename_at(&entry, "outer;", "moved").unwrap();
    let Some(lsp_types::DocumentChanges::Operations(ops)) = edit.document_changes else {
        panic!("expected a module move");
    };
    assert_eq!(ops.len(), 3);
    assert!(
        matches!(&ops[0], lsp_types::DocumentChangeOperation::Edit(edit) if edit.edits.len() == 3)
    );
    for (operation, from, to) in [
        (&ops[1], "outer.nia", "moved.nia"),
        (&ops[2], "outer", "moved"),
    ] {
        assert!(
            matches!(operation, lsp_types::DocumentChangeOperation::Op(lsp_types::ResourceOp::Rename(rename))
            if rename.old_uri == uri(&root.join(from)).unwrap() && rename.new_uri == uri(&root.join(to)).unwrap())
        );
    }
    assert!(root.join("outer/inner.nia").is_file());
    assert!(!root.join("moved.nia").exists());
}

#[test]
fn moving_manifest_entries_preserves_their_modules_and_updates_each_artifact() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-move-manifest-entries");
    let manifest = concat!(
        "[package]\nname = \"fixture\"\nversion = \"1.0.0\"\n",
        "[library]\npath = \"src/root.nia\" # public API\n",
        "[[executable]]\nname = \"app\"\npath = \"src/main.nia\"\n",
        "[[test]]\nname = \"suite\"\npath = \"src/check.nia\"\n",
    );
    std::fs::write(root.join("nia.toml"), manifest).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    for (file, source) in [
        ("root.nia", "pub module util;\n"),
        ("util.nia", "pub fun value() i32 { 1 }\n"),
        ("main.nia", "fun main() { _ = fixture::util::value(); }\n"),
        (
            "check.nia",
            "fun testValue() i32 { fixture::util::value() }\n",
        ),
    ] {
        std::fs::write(root.join("src").join(file), source).unwrap();
    }
    for (from, to) in [("src/root.nia", "src/api.nia"), ("src", "lib")] {
        let result = test_session()
            .will_rename_files(
                vec![lsp_types::FileRename {
                    old_uri: uri(&root.join(from)).unwrap().to_string(),
                    new_uri: uri(&root.join(to)).unwrap().to_string(),
                }],
                &Documents::new(),
                &[root.to_owned()],
                true,
                &Cancellation::default(),
            )
            .unwrap()
            .unwrap();
        let Some(lsp_types::DocumentChanges::Edits(edits)) = result.document_changes else {
            panic!("missing manifest edit")
        };
        assert_eq!(edits.len(), 1);
        assert_eq!(
            edits[0].text_document.uri,
            uri(&root.join("nia.toml")).unwrap()
        );
        let [lsp_types::OneOf::Left(edit)] = &edits[0].edits[..] else {
            panic!("expected a single edit")
        };
        assert_eq!(edit.new_text, manifest.replace(from, to));
    }
}

#[test]
fn files_can_move_between_declaring_modules() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-move-between-modules");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"fixture\"\nversion = \"1.0.0\"\n[library]\npath = \"root.nia\"\n",
    )
    .unwrap();
    let entry = root.join("root.nia");
    let source = concat!(
        "module left;\nmodule right;\n",
        "using root::left::{value as reading, retained};\n",
        "fun calculate() i32 { left::value::number() + reading::number() + retained() }\n",
    );
    std::fs::write(&entry, source).unwrap();
    std::fs::create_dir(root.join("left")).unwrap();
    std::fs::create_dir(root.join("right")).unwrap();
    let payload = root.join("left/value.nia");
    let destination = root.join("right/amount.nia");
    std::fs::write(&payload, "pub fun number() i32 { 42 }\n").unwrap();
    std::fs::write(
        root.join("left.nia"),
        "/// A reading.\npub module value; // exported\npub fun retained() i32 { 0 }\n",
    )
    .unwrap();
    std::fs::write(root.join("right.nia"), "// Destination\n").unwrap();
    let documents = Documents::from([(
        payload.clone(),
        OpenDocument {
            uri: uri(&payload).unwrap(),
            document: Document::new(3, "pub fun number() i32 { 99 }\n".into()),
        },
    )]);
    let mut session = test_session();
    let edit = session
        .will_rename_files(
            vec![lsp_types::FileRename {
                old_uri: uri(&payload).unwrap().to_string(),
                new_uri: uri(&destination).unwrap().to_string(),
            }],
            &documents,
            &[root.to_path_buf()],
            true,
            &Cancellation::default(),
        )
        .unwrap()
        .unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected versioned document edits");
    };
    let edits_for = |name| {
        let source = uri(&root.join(name)).unwrap();
        edits
            .iter()
            .find(|change| change.text_document.uri == source)
            .unwrap()
            .edits
            .iter()
            .map(|edit| match edit {
                lsp_types::OneOf::Left(edit) => edit.new_text.as_str(),
                _ => panic!("expected a plain text edit"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(edits_for("left.nia"), [""]);
    assert_eq!(
        edits_for("right.nia"),
        ["/// A reading.\npub module amount; // exported\n"]
    );
    assert_eq!(
        edits_for("root.nia"),
        [
            "",
            "\nusing root::right::amount as reading;",
            "root::right::amount"
        ]
    );
}

#[test]
fn moving_a_module_preserves_its_embedded_resource() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-move-embedded-input");
    std::fs::create_dir(root.join("net")).unwrap();
    for (name, text) in [
        (
            "nia.toml",
            "[package]\nname='fixture'\nversion='1.0.0'\n[library]\npath='root.nia'\n",
        ),
        (
            "root.nia",
            "pub module util; pub module net; pub fun run() u8 { util::first() }",
        ),
        (
            "util.nia",
            "using std::builtin; const data: [u8; 3] = builtin::embed(\"x.bin\"); pub fun first() u8 { data[0] }",
        ),
        ("net.nia", "pub fun send() i32 { 0 }"),
        ("x.bin", "abc"),
        ("net/x.bin", "abc"),
    ] {
        std::fs::write(root.join(name), text).unwrap();
    }
    let error = test_session()
        .will_rename_files(
            vec![lsp_types::FileRename {
                old_uri: uri(&root.join("util.nia")).unwrap().to_string(),
                new_uri: uri(&root.join("net/util.nia")).unwrap().to_string(),
            }],
            &Documents::new(),
            &[root.to_path_buf()],
            true,
            &Cancellation::default(),
        )
        .unwrap_err();
    assert!(error.contains("embedded file `x.bin`"), "{error}");
}

#[test]
fn files_can_move_to_an_existing_package_dependency() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-move-to-dependency");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    write("nia.toml", "[workspace]\nmembers = [\"api\", \"kit\"]\n");
    write(
        "api/nia.toml",
        "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n[dependencies]\nhelper = { path = \"../kit\" }\n",
    );
    write(
        "kit/nia.toml",
        "[package]\nname = \"kit\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    );
    let api = write(
        "api/root.nia",
        "pub module data;\nfun run() i32 { data::value() + helper::base() }\npub fun base() i32 { 24 }\n",
    );
    let kit = write("kit/root.nia", "pub fun base() i32 { 12 }\n");
    let old = write(
        "api/data.nia",
        "fun local() i32 { 42 }\npub fun value() i32 { root::data::local() }\n",
    );
    let new = root.join("kit/reading.nia");
    let move_file = || {
        test_session().will_rename_files(
            vec![lsp_types::FileRename {
                old_uri: uri(&old).unwrap().to_string(),
                new_uri: uri(&new).unwrap().to_string(),
            }],
            &Documents::new(),
            &[root.to_path_buf()],
            true,
            &Cancellation::default(),
        )
    };
    let result = move_file().unwrap().unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = result.document_changes else {
        panic!("expected versioned document edits");
    };
    let edits_for = |path: &Path| {
        let target = uri(path).unwrap();
        edits
            .iter()
            .find(|edit| edit.text_document.uri == target)
            .unwrap()
            .edits
            .iter()
            .map(|edit| match edit {
                lsp_types::OneOf::Left(edit) => edit.new_text.as_str(),
                _ => panic!("expected a plain text edit"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(edits_for(&api), ["", "helper::reading"]);
    assert_eq!(edits_for(&old), ["root::reading"]);
    assert_eq!(edits_for(&kit), ["pub module reading;\n"],);

    write("api/data.nia", "pub fun value() i32 { root::base() }\n");
    let error = move_file().unwrap_err();
    assert!(error.contains("package dependency cycle"), "{error}");
}

#[test]
fn package_move_preserves_paths_to_the_original_package() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-move-with-original-package-paths");
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    write("nia.toml", "[workspace]\nmembers = [\"api\", \"kit\"]\n");
    write(
        "api/nia.toml",
        "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    );
    write(
        "kit/nia.toml",
        "[package]\nname = \"kit\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    );
    write(
        "api/root.nia",
        "pub module data;\npub fun base() i32 { 42 }\n",
    );
    write("kit/root.nia", "pub fun base() i32 { 12 }\n");
    let old = write(
        "api/data.nia",
        "pub module child;\npub fun value() i32 { root::base() + super::base() + child::value() }\n",
    );
    let child = write(
        "api/data/child.nia",
        "pub fun value() i32 { root::base() }\n",
    );
    let new = root.join("kit/reading.nia");
    let moves = [
        (&old, &new),
        (&old.with_extension(""), &new.with_extension("")),
    ];
    let result = test_session()
        .will_rename_files(
            moves
                .into_iter()
                .map(|(old, new)| lsp_types::FileRename {
                    old_uri: uri(old).unwrap().to_string(),
                    new_uri: uri(new).unwrap().to_string(),
                })
                .collect(),
            &Documents::new(),
            &[root.to_path_buf()],
            true,
            &Cancellation::default(),
        )
        .unwrap()
        .unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = result.document_changes else {
        panic!("expected versioned document edits");
    };
    for (path, expected) in [(old, 2), (child, 1)] {
        let target = uri(&path).unwrap();
        let changes = edits
            .iter()
            .find(|change| change.text_document.uri == target)
            .unwrap();
        assert_eq!(changes.edits.len(), expected);
        for edit in &changes.edits {
            let lsp_types::OneOf::Left(edit) = edit else {
                panic!("expected a plain text edit");
            };
            assert_eq!(edit.new_text, "api");
        }
    }
}

#[test]
fn file_rename_updates_the_live_module_declaration_and_imports() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-file-rename-module");
    let entry = root.join("root.nia");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"example\"\nversion = \"0.1.0\"\n[library]\npath = \"root.nia\"\n",
    )
    .unwrap();
    let source = "module outer;\nfun use_it() i32 { outer::inner::value() + other::value() }\nmodule other;\n";
    std::fs::write(&entry, source).unwrap();
    std::fs::create_dir(root.join("outer")).unwrap();
    std::fs::write(root.join("outer.nia"), "pub module inner;\n").unwrap();
    std::fs::write(root.join("outer/inner.nia"), "pub fun value() i32 { 2 }\n").unwrap();
    std::fs::write(root.join("other.nia"), "pub fun value() i32 { 3 }\n").unwrap();
    let entry_uri = uri(&entry).unwrap();
    let documents = Documents::from([(
        entry,
        OpenDocument {
            uri: entry_uri.clone(),
            document: Document::new(7, format!("// Unsaved comment\n{source}")),
        },
    )]);
    let rename = |from: &str, to: &str| lsp_types::FileRename {
        old_uri: uri(&root.join(from)).unwrap().to_string(),
        new_uri: uri(&root.join(to)).unwrap().to_string(),
    };
    let file = rename("outer.nia", "moved.nia");
    let directory = rename("outer", "moved");
    let mut session = test_session();
    let folders = [root.to_path_buf()];
    let mut request = |moves, versioned| {
        session.will_rename_files(
            moves,
            &documents,
            &folders,
            versioned,
            &Cancellation::default(),
        )
    };
    let edit = request(vec![file.clone(), directory.clone()], true)
        .unwrap()
        .unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits only");
    };
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].text_document.uri, entry_uri);
    assert_eq!(edits[0].text_document.version, Some(7));
    let lines: Vec<_> = edits[0]
        .edits
        .iter()
        .map(|edit| match edit {
            lsp_types::OneOf::Left(edit) => {
                assert_eq!(edit.new_text, "moved");
                edit.range.start.line
            }
            _ => panic!("expected a plain text edit"),
        })
        .collect();
    assert_eq!(lines, [1, 2]);
    assert!(
        request(vec![file.clone()], true)
            .unwrap_err()
            .contains("child directory")
    );
    assert!(
        request(vec![directory.clone()], true)
            .unwrap_err()
            .contains("source file")
    );
    assert!(
        request(vec![rename("outer.nia", "sub/moved.nia")], true)
            .unwrap_err()
            .contains("unique declaring parent")
    );
    assert!(
        request(vec![rename("README.md", "README.txt")], true)
            .unwrap()
            .is_none()
    );
    let edit = request(vec![file.clone(), directory.clone()], false)
        .unwrap()
        .unwrap();
    assert_eq!(edit.changes.unwrap()[&entry_uri].len(), 2);
    let batch = [
        file.clone(),
        directory.clone(),
        rename("other.nia", "renamed.nia"),
    ];
    let edit = request(batch.to_vec(), true).unwrap().unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected a single set of versioned text edits");
    };
    let [edit] = edits.as_slice() else {
        panic!("expected one edited document");
    };
    assert_eq!(edit.text_document.version, Some(7));
    assert_eq!(
        edit.edits
            .iter()
            .map(|edit| match edit {
                lsp_types::OneOf::Left(edit) => (edit.range.start.line, edit.new_text.as_str()),
                _ => panic!("expected a plain text edit"),
            })
            .collect::<Vec<_>>(),
        [(1, "moved"), (2, "moved"), (2, "renamed"), (3, "renamed")]
    );
    let nested = request(
        vec![
            file.clone(),
            directory.clone(),
            rename("outer/inner.nia", "moved/leaf.nia"),
        ],
        false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        nested.changes.unwrap()[&entry_uri]
            .iter()
            .map(|edit| edit.new_text.as_str())
            .collect::<Vec<_>>(),
        ["moved", "moved", "leaf"],
    );
    let transported = request(
        vec![
            file.clone(),
            directory.clone(),
            rename("outer/inner.nia", "moved/inner.nia"),
        ],
        false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(transported.changes.unwrap()[&entry_uri].len(), 2);
    let shared_destination = vec![
        file.clone(),
        directory.clone(),
        rename("other.nia", "moved.nia"),
    ];
    assert!(
        request(shared_destination, false)
            .unwrap_err()
            .contains("Overlapping module moves")
    );
    let case_only = request(
        vec![rename("outer.nia", "Outer.nia"), rename("outer", "Outer")],
        false,
    )
    .unwrap()
    .unwrap();
    assert!(
        case_only.changes.unwrap()[&entry_uri]
            .iter()
            .all(|edit| edit.new_text == "Outer")
    );
    std::fs::write(root.join("moved.nia"), "").unwrap();
    assert!(
        request(vec![file, directory], true)
            .unwrap_err()
            .contains("destination already exists")
    );
}

#[test]
fn rename_uses_bindings_from_the_library_for_unreached_dependency_bodies() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-unreached-dependency-body");
    let library = root.join("lib.nia");
    std::fs::write(
        root.join("nia.toml"),
        concat!(
            "[package]\nname = \"example\"\nversion = \"0.1.0\"\n",
            "[library]\npath = \"lib.nia\"\n",
            "[[executable]]\nname = \"main\"\npath = \"main.nia\"\n",
        ),
    )
    .unwrap();
    std::fs::write(
        &library,
        concat!(
            "pub struct Document {}\n",
            "extend Document { pub fun parse(self) i32 { 1 } }\n",
            "struct Input {}\n",
            "extend Input { fun parse[T](self, value: T) T { value } }\n",
            "pub fun unrelated() i32 { (Input {}).parse[i32](2) }\n",
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("main.nia"),
        "using example;\nfun main() i32 { (example::Document {}).parse() }\n",
    )
    .unwrap();

    let edit = rename_at(&library, "parse(self)", "parseInput").unwrap();
    let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
        panic!("expected text edits");
    };
    assert_eq!(edits.len(), 2);
    assert!(edits.iter().all(|file| file.edits.len() == 1));
}

#[test]
fn rename_updates_fields_and_trait_methods_at_their_semantic_uses() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-members");
    let path = root.join("root.nia");
    std::fs::write(&path, concat!(
        "struct Point { width: i32 }\n",
        "struct Box { width: i32 }\n",
        "trait Read { fun read(&self) i32; }\n",
        "extend Point : Read { fun read(&self) i32 { self.width } }\n",
            "fun use_it() i32 { let width = 1; let a = Point { width }; let b = Box { width: 2 }; a.read() + b.width }\n",
    )).unwrap();
    for (token, replacement, count) in [("width:", "size", 3), ("read(", "get", 3)] {
        let edit = rename_at(&path, token, replacement).unwrap();
        let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
            panic!("expected text edits");
        };
        assert_eq!(edits[0].edits.len(), count);
    }
}

#[test]
fn rename_updates_enum_constructors_and_named_patterns() {
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let root = test_dir("lsp-rename-enum-members");
    let path = root.join("root.nia");
    std::fs::write(&path, concat!(
        "enum Event { Close, Resize { width: i32 } }\n",
        "fun create() Event { Event::Resize { width: 3 } }\n",
        "fun size(event: Event) i32 { match event { .Close => 0, .Resize { width } => width } }\n",
        "fun another() Event { .Resize { width: 1 } }\n",
    )).unwrap();
    for (old, new) in [("Resize", "Scale"), ("width:", "extent")] {
        let edit = rename_at(&path, old, new).unwrap();
        let Some(lsp_types::DocumentChanges::Edits(edits)) = edit.document_changes else {
            panic!("expected text edits");
        };
        assert_eq!(edits[0].edits.len(), 4);
    }
}

#[test]
fn configured_imports_respect_the_scopes_of_local_plan_packages() {
    use nia_build_plan::{
        ActionKey, ActionKind, ArtifactConfiguration, BuildPlan, BuildPlanDraft, CompilationMode,
        LogicalPath, LogicalPathRoot, ModuleImport, ModuleKey, OptimizationMode, PackageKey,
        PlanAction, PlanModule, PlanPackage, PlanPackageSource, PlanStep, Runtime, StepKey,
        StepVisibility, publish_build_plan,
    };
    let _resources = acquire_test_resources(TestWorkload::Compiler);
    let directory = test_dir("lsp-configured-dependency-scopes");
    std::fs::write(
        directory.join("nia.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\n\
         [build-dependencies]\nhelper = { path = \"helper\" }\n\
         [dev-dependencies]\nfixture = { path = \"fixture\" }\n",
    )
    .unwrap();
    let root = PackageKey::root();
    let module = ModuleKey::new(root.clone(), "app").unwrap();
    let mut packages = vec![PlanPackage {
        key: root.clone(),
        source: PlanPackageSource::Local(String::new()),
    }];
    let mut imports = Vec::new();
    for name in ["helper", "fixture", "independent"] {
        let path = directory.join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join("nia.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n[library]\npath = \"root.nia\"\n"),
        )
        .unwrap();
        let key = PackageKey::new(name).unwrap();
        packages.push(PlanPackage {
            key: key.clone(),
            source: PlanPackageSource::Local(name.into()),
        });
        imports.push(ModuleImport {
            name: format!("{name}Import"),
            path: LogicalPath::new(LogicalPathRoot::Package(key), "root.nia").unwrap(),
        });
    }
    let target = test_session().toolchain.host_target().to_owned();
    let alternate_target = nia_target::SUPPORTED_TARGETS
        .into_iter()
        .find(|candidate| {
            candidate.os() != target.os() && candidate.arch() == nia_target::Arch::X86_64
        })
        .unwrap();
    let mut actions = Vec::new();
    let mut steps = Vec::new();
    for (name, mode, action_target) in [
        ("check", CompilationMode::Normal, target),
        ("test", CompilationMode::Test, alternate_target),
    ] {
        let action = ActionKey::new(root.clone(), name).unwrap();
        actions.push(PlanAction {
            key: action.clone(),
            kind: ActionKind::CompilerCheck {
                module: module.clone(),
                target: action_target,
                runtime: Runtime::Bare,
                mode,
                configuration: ArtifactConfiguration {
                    cpu: (mode == CompilationMode::Test).then_some(nia_target::CpuLevel::X86_64V3),
                    ..ArtifactConfiguration::default()
                },
            },
        });
        steps.push(PlanStep {
            key: StepKey::new(root.clone(), name).unwrap(),
            visibility: StepVisibility::Public,
            action,
            dependencies: Vec::new(),
        });
    }
    let verify_step = StepKey::new(root.clone(), "verify").unwrap();
    let verify_action = ActionKey::new(root.clone(), "verify").unwrap();
    actions.push(PlanAction {
        key: verify_action.clone(),
        kind: ActionKind::Aggregate,
    });
    steps.push(PlanStep {
        key: verify_step.clone(),
        visibility: StepVisibility::Public,
        action: verify_action,
        dependencies: vec![StepKey::new(root.clone(), "test").unwrap()],
    });
    let plan = BuildPlan::freeze(BuildPlanDraft {
        root_package: root.clone(),
        packages,
        host_target: target,
        artifact_target: target,
        modules: vec![PlanModule {
            key: module,
            root_source: LogicalPath::new(LogicalPathRoot::Package(root), "root.nia").unwrap(),
            optimization: OptimizationMode::O0,
            imports,
        }],
        artifacts: Vec::new(),
        actions,
        steps,
        default_step: Some(StepKey::new(PackageKey::root(), "check").unwrap()),
        selected_step: Some(verify_step),
    })
    .unwrap();
    let output = directory.join("build/out");
    std::fs::create_dir_all(&output).unwrap();
    let plan_path = output.join("build-plan.bin");
    let mut draft = nia_build_plan::BuildDraft {
        plan,
        observations: Vec::new(),
    };
    let config = nia_build_plan::PlanConfiguration {
        profile: nia_target_config::BuildProfile::Release,
        ..Default::default()
    };
    publish_build_plan(&plan_path, &draft, config).unwrap();

    let mut session = test_session();
    let toolchain = Arc::clone(&session.toolchain);
    let entry = directory.join("root.nia");
    let error = session
        .projects
        .package(&entry)
        .unwrap()
        .unwrap()
        .configured_requests(&toolchain)
        .err()
        .expect("plan has no configuration evidence");
    assert!(error.contains("build plan is corrupt"), "{error}");

    let mut observations =
        nia_build::ConfigureManifest::new(nia_build::ObservationPolicy::Disallow);
    observations
        .push(nia_build::observe_file_contents(&directory, "nia.toml").unwrap())
        .unwrap();
    draft.observations = observations.encode().unwrap();
    publish_build_plan(&plan_path, &draft, config).unwrap();
    session.reload();
    let package = session.projects.package(&entry).unwrap().unwrap();
    let requests = package.configured_requests(&toolchain).unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].context.target, alternate_target,
        "the selected step's check takes precedence over the default step"
    );
    assert_eq!(
        requests[0].check.compilation_mode,
        nia_target_config::CompilationMode::Test
    );
    for request in requests {
        let request = request.check;
        let modules = request.module_map.for_source(&request.entry_path);
        assert!(modules.get("independentImport").is_some());
        assert!(modules.get("helperImport").is_none());
        assert_eq!(
            modules.get("fixtureImport").is_some(),
            request.compilation_mode == nia_target_config::CompilationMode::Test
        );
    }
    assert!(!directory.join("nia.lock").exists());

    let source = concat!(
        "@[release] pub fun amount() i32 { 1 }\n",
        "fun sample() i32 { amount() }\n",
        "@[test] @[if hasFeature(\"avx2\")] fun feature() i32 { 1 }\n",
        "@[test] @[if hasFeature(\"avx2\")] fun feature_use() i32 { feature() }\n",
        "@[if not hasFeature(\"avx2\")] pub fun taken() i32 { 2 }\n",
        "@[test] fun test_use() i32 { amount() }\n",
        "fun test_statement() () { @[test] _ = amount(); }\n",
    );
    std::fs::write(&entry, source).unwrap();
    let documents = Documents::new();
    let analysis = session.analyze(&documents, &entry).unwrap();
    assert_eq!(analysis.first_error(), None);
    let lines = Lines::new(source);
    let feature = lines.position(source, source.rfind("feature()").unwrap());
    assert_eq!(
        analysis
            .definition(&entry, feature)
            .unwrap()
            .range
            .start
            .line,
        2
    );
    let position = lines.position(source, source.rfind("amount").unwrap());
    assert_eq!(
        analysis
            .definition(&entry, position)
            .unwrap()
            .range
            .start
            .line,
        0
    );
    let cancel = Cancellation::default();
    let index = session
        .workspace_index(&entry, &documents, &[], &cancel)
        .unwrap();
    assert_eq!(index.entries.len(), 2);
    assert!(
        index
            .reference_coverage_warning(&normalized(&entry))
            .is_none()
    );
    let mut rename = |new_name| {
        session.rename(
            &analysis,
            &documents,
            crate::rename::Rename {
                path: &entry,
                position,
                new_name,
                folders: &[],
                versioned: false,
                resource_rename: false,
            },
            &cancel,
        )
    };
    let edit = rename("quantity").unwrap();
    assert_eq!(edit.changes.unwrap()[&uri(&entry).unwrap()].len(), 4);
    let error = rename("taken").unwrap_err();
    let native_context =
        format!("target {target}, CPU baseline, Bare runtime, Release profile, Normal mode");
    assert!(
        error.contains("Rename would break") && error.contains(&native_context),
        "{error}"
    );

    let edited = source.replace("{ 2 }", "{ missing() }");
    let documents = Documents::from([(
        entry.clone(),
        OpenDocument {
            uri: uri(&entry).unwrap(),
            document: Document::new(1, edited),
        },
    )]);
    let index = session
        .workspace_index(&entry, &documents, &[], &cancel)
        .unwrap();
    let warning = index
        .reference_coverage_warning(&normalized(&entry))
        .unwrap();
    assert!(
        warning.contains(&native_context) && warning.contains("missing"),
        "{warning}"
    );
}

#[test]
fn configured_generated_modules_are_indexed_and_restrict_rename() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("lsp-generated-module");
    let path = root.join("root.nia");
    let manifest = root.join("nia.toml");
    let manifest_text = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";
    std::fs::write(&manifest, manifest_text).unwrap();
    let source = "using generated::amount as local;\nfun use_it() i32 { local() }\n";
    std::fs::write(&path, source).unwrap();
    std::fs::write(
        root.join("build.nia"),
        r#"using std::build;
using std::fs;

pub fun build(b: &mut build::Build) build::Error!() {
    let generated = build::BuildPathView::init(&"generated.nia");
    let imports = [build::ModuleImport::fromBuild(&"generated", generated)];
    let source = b.addModule(
        build::ModuleOptions::init(&"source", fs::PathView::init(&"root.nia"))
            .withImports(&imports[..]),
    ).?;
    let generate = b.addGeneratedFileStep(
        &"generate",
        generated,
        &b"@[release]\npub fun amount() i32 { 42 }\n"[..],
    ).?;
    let check = b.addCheckModuleStep(&"check", source).?;
    b.dependOn(check, generate).?;
    b.setDefaultStep(check).?;
    !()
}
"#,
    )
    .unwrap();

    let mut session = test_session();
    nia_build::run_build(
        nia_build::BuildRequest::new(Arc::clone(&session.toolchain))
            .with_root(&root)
            .with_profile(nia_target_config::BuildProfile::Release),
    )
    .unwrap();
    let generated = root.join("build/out/generated.nia");
    let generated_text = "@[release]\npub fun amount() i32 { 42 }\n";
    let documents = Documents::new();
    let completions = session
        .complete_names(
            &documents,
            &path,
            Position::new(1, 22),
            &Cancellation::default(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].label, "local");
    assert_eq!(completions[0].detail.as_deref(), Some("fun amount() i32"));
    let analyzed = session.analyze(&documents, &path).unwrap();
    assert_eq!(
        analyzed.complete(&path, Position::new(1, 22)),
        Some(completions)
    );
    assert_eq!(analyzed.first_error(), None);
    assert_eq!(
        analyzed
            .definition(&path, Position::new(1, 19))
            .unwrap()
            .uri,
        uri(&generated).unwrap()
    );
    assert!(rename_at(&path, "local;", "renamed").is_ok());
    assert!(
        rename_at(&path, "amount as", "renamed")
            .unwrap_err()
            .contains("Missing generated source map")
    );
    assert_eq!(std::fs::read_to_string(&generated).unwrap(), generated_text);

    std::fs::write(
        &manifest,
        format!("{manifest_text}# configuration changed\n"),
    )
    .unwrap();
    session.reload();
    let analyzed = session.analyze(&documents, &path).unwrap();
    assert!(analyzed.definition(&path, Position::new(1, 19)).is_none());
    let diagnostics = analyzed.diagnostics(&path, &Document::new(1, source.into()));
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.message.contains("build plan is stale")
            && diagnostic.message.contains("nia.toml")
    }));
}
