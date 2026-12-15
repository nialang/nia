// SPDX-License-Identifier: GPL-3.0-or-later
mod associated_types;
mod block_usings;
mod builtin_traits;
mod callable_pointers;
mod cases;
mod common;
mod const_eval;
mod const_generics;
mod const_initializers;
mod const_regressions;
mod const_values;
mod generic_enums;
mod import_recovery;
mod imports;
mod orphan;
mod recovery_matrix;
mod report_sources;
mod soundness;
mod supertraits;
mod trait_impls;
mod trait_objects;
mod type_system;
mod using;
mod value_inference_matrix;
mod visibility_matrix;

#[test]
fn package_identity_changes_invalidate_an_existing_compiler_session() {
    let root = common::temp_dir("package_identity_session");
    let main = root.join("main.nia");
    common::write(
        &main,
        r#"
using std::package;
pub fun version() &[u8] { package::currentPackage().version() }
"#,
    );
    let driver = common::test_driver();
    let request = crate::CheckRequest::new(main.to_string_lossy().into_owned());
    let scope = nia_source::SourceIdentity::new(root.to_string_lossy());
    for (version, old_version) in [("1.0.0+first", None), ("1.0.0+second", Some("1.0.0+first"))] {
        let mut packages = crate::SourcePackageIdentities::default();
        packages.insert(
            &scope,
            nia_package_metadata::PackageId {
                namespace: "test".into(),
                name: "incremental".into(),
                version: version.parse().unwrap(),
            },
        );
        let artifact = driver
            .emit_llvm_ir(crate::EmitLlvmRequest::new(
                request.clone().with_source_packages(packages),
            ))
            .result
            .expect("emit with package identity");
        assert!(
            artifact
                .modules
                .iter()
                .any(|module| module.ir.contains(version))
        );
        if let Some(old_version) = old_version {
            assert!(
                artifact
                    .modules
                    .iter()
                    .all(|module| !module.ir.contains(old_version))
            );
        }
    }
    assert!(
        driver.check(request).result.is_err(),
        "expected a diagnostic without package metadata"
    );
}

#[test]
fn checking_long_left_associative_expression_does_not_overflow_the_process_stack() {
    let root = common::temp_dir("deep_left_associative_expression");
    let main = root.join("main.nia");
    let expression = std::iter::repeat_n("a", 1_000)
        .collect::<Vec<_>>()
        .join(" + ");
    common::write(
        &main,
        &format!("pub fun sum(a: i32) i32 {{ {expression} }}\n"),
    );

    let output = common::test_driver().check(crate::CheckRequest::new(
        main.to_string_lossy().into_owned(),
    ));

    assert!(output.result.is_ok(), "{output:?}");
}

// The syntax-tree depth limit is what keeps recursive passes within the
// compiler stack, so a program at the limit must compile all the way to
// objects. Query tasks run on worker threads too, which emission uses.
#[test]
fn llvm_emission_completes_at_the_syntax_tree_depth_limit() {
    let root = common::temp_dir("deep_llvm_emission");
    let main = root.join("main.nia");
    let source = |terms: usize| {
        let expression = std::iter::repeat_n("a", terms)
            .collect::<Vec<_>>()
            .join(" + ");
        format!("pub fun sum(a: i32) i32 {{ {expression} }}\n")
    };
    let within_limit = |terms: usize| {
        nia_syntax::parse(&source(terms), None)
            .expect("parse")
            .errors
            .iter()
            .all(|error| !error.message.contains("depth limit"))
    };
    // Longer chains are deeper, so the admitted lengths are a prefix.
    let lengths = (1..=2_048).collect::<Vec<usize>>();
    let terms = lengths.partition_point(|&terms| within_limit(terms));
    assert!(terms > 900, "the depth limit admits only {terms} terms");
    common::write(&main, &source(terms));

    let driver = common::test_driver();
    let request = crate::CheckRequest::new(main.to_string_lossy().into_owned());
    let output = driver.emit_llvm_ir(crate::EmitLlvmRequest::new(request.clone()));

    assert!(output.result.is_ok(), "{output:?}");

    let program = driver.codegen(request).result.expect("codegen program");
    let output = driver.emit_llvm_ir_from_codegen(&program);
    assert!(output.result.is_ok(), "{output:?}");
    let output = driver.emit_native_objects_from_codegen(&program);
    assert!(output.result.is_ok(), "{output:?}");
}

#[test]
fn checking_deep_unary_expression_within_the_syntax_limit_succeeds() {
    let root = common::temp_dir("deep_unary_expression");
    let main = root.join("main.nia");
    common::write(
        &main,
        &format!("pub fun negate(a: i32) i32 {{ {}a }}\n", "-".repeat(1_000)),
    );

    let output = common::test_driver().check(crate::CheckRequest::new(
        main.to_string_lossy().into_owned(),
    ));

    assert!(output.result.is_ok(), "{output:?}");
}

#[test]
fn checking_long_method_chain_does_not_overflow_the_process_stack() {
    let root = common::temp_dir("deep_method_chain");
    let main = root.join("main.nia");
    let chain = ".step()".repeat(500);
    common::write(
        &main,
        &format!(
            "pub struct S {{}}\nextend S {{ pub fun step(self) S {{ self }} }}\npub fun chain(value: S) S {{ value{chain} }}\n"
        ),
    );

    let output = common::test_driver().check(crate::CheckRequest::new(
        main.to_string_lossy().into_owned(),
    ));

    assert!(output.result.is_ok(), "{output:?}");
}

#[test]
fn checking_excessively_deep_expression_returns_diagnostic_without_overflowing() {
    let root = common::temp_dir("excessively_deep_expression");
    let main = root.join("main.nia");
    let expression = std::iter::repeat_n("a", 2_500)
        .collect::<Vec<_>>()
        .join(" + ");
    common::write(
        &main,
        &format!("pub fun sum(a: i32) i32 {{ {expression} }}\n"),
    );

    let output = common::test_driver().check(crate::CheckRequest::new(
        main.to_string_lossy().into_owned(),
    ));

    assert!(
        output.result.is_err(),
        "deep source should return a diagnostic"
    );
    assert!(
        format!("{output:?}").contains("syntax-tree depth limit"),
        "{output:?}"
    );
}

#[test]
fn editor_graph_rebuild_preserves_handles_and_the_prepared_loader_snapshot() {
    let root = common::temp_dir("editor_graph_rebuild");
    let main = root.join("main.nia");
    common::write(&main, "fun main() i32 { 0 }\n");
    common::write(&root.join("added.nia"), "pub fun value() i32 { 1 }\n");
    let driver = common::test_driver();
    let path = main.to_string_lossy().into_owned();
    let request = crate::CheckRequest::new(path.clone());
    let initial = driver
        .inspect_for_editor(request.clone(), None, |_, loader| loader.module_graph())
        .expect("load initial graph");
    driver
        .set_source(path, "module added;\nfun main() i32 { added::value() }\n")
        .expect("edit module declaration");

    let (session, graph, trace) = driver
        .inspect_for_editor(request.clone(), None, |db, loader| {
            let graph = loader.module_graph()?;
            assert_eq!(graph.modules().count(), 2);
            Ok((db.query_session(), graph, loader.query_trace()?))
        })
        .expect("load graph after edit");
    assert_eq!(initial.entry(), graph.entry());
    assert!(!initial.ptr_eq(&graph));
    assert_eq!(initial.modules().count(), 1);
    assert!(
        trace
            .queries
            .iter()
            .any(|query| { query.frame.name == "module_graph" && query.stats.executions == 2 })
    );
    driver
        .inspect_for_editor(request, None, |db, loader| {
            assert!(session.ptr_eq(&db.query_session()));
            assert!(graph.ptr_eq(&loader.module_graph()?));
            Ok(())
        })
        .expect("reuse prepared graph");
}

#[test]
fn editor_consumer_cancellation_leaves_the_snapshot_reusable() {
    let root = common::temp_dir("editor_consumer_cancellation");
    let main = root.join("main.nia");
    common::write(&main, "fun main() i32 { 0 }\n");
    let driver = common::test_driver();
    let request = crate::CheckRequest::new(main.to_string_lossy().into_owned());
    let cancel = nia_query::CancellationToken::default();
    let interrupted = driver.analyze_for_editor(request.clone(), Some(&cancel), |_, _, loader| {
        cancel.cancel();
        assert!(matches!(
            loader.module_graph(),
            Err(nia_query::QueryError::Canceled)
        ));
        Ok(())
    });
    assert!(matches!(interrupted, Err(nia_query::QueryError::Canceled)));

    let retry = nia_query::CancellationToken::default();
    let module_count = driver
        .analyze_for_editor(request, Some(&retry), |_, analysis, loader| {
            assert!(analysis.diagnostics.is_empty());
            Ok(loader.module_graph()?.modules().count())
        })
        .unwrap();
    assert_eq!(module_count, 1);
}

#[test]
fn source_manifest_checks_keep_the_requested_root_scope() {
    let root = common::temp_dir("source_manifest_root_scope");
    let path = root.join("main.nia");
    let source = r#"
using std::build;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#;
    common::write(&path, source);
    let driver = common::test_driver();
    let request = crate::CheckRequest::new(path.to_string_lossy().into_owned())
        .with_runtime(common::test_freestanding_runtime());
    for scope in [
        crate::RootScope::Entry,
        crate::RootScope::Tree,
        crate::RootScope::Entry,
    ] {
        let checked = driver
            .check_with_source_manifest(request.clone(), scope)
            .result
            .expect("both scopes accept a program with an unused import");
        match scope {
            crate::RootScope::Entry => assert!(checked.program.diagnostics.is_empty()),
            crate::RootScope::Tree => assert!(
                checked
                    .program
                    .diagnostics
                    .iter()
                    .any(|diagnostic| { diagnostic.diagnostic.code.as_str() == "W0201" })
            ),
        }
    }

    driver
        .set_source(
            path.to_string_lossy().into_owned(),
            format!("{source}\nfun unreachable() i32 {{ true }}\n"),
        )
        .expect("edit source");
    for scope in [
        crate::RootScope::Entry,
        crate::RootScope::Tree,
        crate::RootScope::Entry,
    ] {
        let output = driver.check_with_source_manifest(request.clone(), scope);
        match scope {
            crate::RootScope::Entry => assert!(
                output
                    .result
                    .expect("unreachable body is outside entry roots")
                    .program
                    .diagnostics
                    .is_empty()
            ),
            crate::RootScope::Tree => match output.result {
                Err(crate::DriverError::CheckDiagnostics(program)) => assert!(
                    program
                        .diagnostics
                        .iter()
                        .any(|diagnostic| { diagnostic.diagnostic.code.as_str() == "E0301" })
                ),
                other => panic!("tree roots must check the unreachable body: {other:?}"),
            },
        }
    }
}

#[test]
fn persistent_provider_demand_replay_materializes_float_format_modules() {
    let root = common::temp_dir("persistent_float_format_provider_demand_replay");
    let source = root.join("main.nia");
    common::write(
        &source,
        r#"
using std::fmt;

struct Sink {}

extend Sink : fmt::FormatWriter {
    fun writeFmtBytes(&mut self, bytes: &[u8]) fmt::Error!() {
        _ = bytes;
        !()
    }
}

fun main() fmt::Error!() {
    let mut sink = Sink {};
    let mut formatter = fmt::Formatter::init(&mut sink);
    formatter.writeFloat(1.5f64)
}
"#,
    );
    let cache = root.join("cache");
    for phase in ["cold", "warm"] {
        let driver = crate::Driver::with_config(crate::DriverConfig {
            artifact_cache_dir: Some(cache.clone()),
            ..crate::DriverConfig::new(common::test_toolchain_layout())
        });
        let output = driver.emit_llvm_ir(crate::EmitLlvmRequest::new(crate::CheckRequest::new(
            source.to_string_lossy().into_owned(),
        )));
        assert!(
            output.result.is_ok(),
            "{phase} float-format build: {output:?}"
        );
    }
}

#[test]
fn driver_invocation_target_overrides_toolchain_default() {
    let toolchain = common::test_toolchain_layout();
    // A target whose OS differs from the toolchain default proves the override
    // reaches loader pruning.
    let invocation_target = nia_target::SUPPORTED_TARGETS
        .into_iter()
        .find(|target| target.os() != toolchain.artifact_target().os())
        .expect("the matrix spans several operating systems");
    let driver = crate::Driver::with_config(
        crate::DriverConfig::new(toolchain).with_artifact_target(invocation_target),
    );
    driver
        .set_source(
            "main.nia",
            format!(
                r#"
@[if os == "{os}"]
fun selected() i32 {{ 1 }}

fun main() i32 {{ selected() }}
"#,
                os = invocation_target.os().name()
            ),
        )
        .expect("set source");

    let output = driver.check(crate::CheckRequest::new("main.nia"));

    assert_eq!(driver.config().artifact_target, invocation_target);
    output
        .result
        .expect("invocation target must drive loader target pruning");
}

#[test]
fn darwin_std_facade_checks_against_the_artifact_target() {
    let root = common::temp_dir("darwin_std_facade_checks_against_the_artifact_target");
    let source = root.join("main.nia");
    common::write(
        &source,
        r#"
using std::fs;
using std::process;

fun inspect(dir: &fs::Dir, path: fs::RelativePathView) fs::OperationError!() {
    _ = dir.metadata(path, fs::MetadataOptions::init()).?;
    !()
}

fun inspectProcess(init: process::Init) () {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    _ = command.spawn();
}

fun main() () {}
"#,
    );

    for target_name in ["aarch64-apple-macos", "x86_64-apple-macos"] {
        let target =
            nia_target::TargetConfig::parse(target_name).expect("maintained Darwin target");
        let driver = crate::Driver::with_config(
            crate::DriverConfig::new(common::test_toolchain_layout()).with_artifact_target(target),
        );
        let checked = driver.analyze_all_modules(crate::CheckRequest::new(
            source.to_string_lossy().into_owned(),
        ));

        common::assert_no_error_diagnostics(&checked.diagnostics);
        assert!(
            checked
                .modules
                .iter()
                .any(|module| module.path.as_str().ends_with("lib/std/os/macos.nia")),
            "Darwin standard-library facade was not selected for {target_name}"
        );
    }
}

#[test]
fn driver_exposes_loader_owned_recursive_source_manifest() {
    let root = common::temp_dir("recursive-source-manifest");
    let source_dir = root.join("src");
    std::fs::create_dir_all(&source_dir).expect("create manifest source directory");
    common::write(&source_dir.join("main.nia"), "module child;");
    common::write(&source_dir.join("child.nia"), "fun value() i32 { 1 }");
    let entry = crate::SourcePath::with_identity(
        source_dir.join("main.nia").to_string_lossy(),
        "build-package:root:/src/main.nia",
    );
    let driver = common::test_driver();

    let manifest = driver
        .source_input_manifest(&crate::CheckRequest::from_source_path(entry))
        .result
        .expect("Driver source manifest");

    assert!(manifest.fingerprint().is_some());
    assert_eq!(
        manifest
            .sources()
            .iter()
            .map(|source| source.path.identity())
            .map(|identity| identity.normalized_path().to_string())
            .collect::<Vec<_>>(),
        [
            "build-package:root:/src/child.nia".to_string(),
            "build-package:root:/src/main.nia".to_string(),
        ]
    );
}

// Runs on every host: on Windows the floating-point use makes code generation
// reference `_fltused`, a compiler builtin that LTO must keep for the linker.
#[test]
fn lto_modes_link_and_run_a_freestanding_executable() {
    let root = common::temp_dir("lto-freestanding-executable");
    let source = root.join("main.nia");
    common::write(
        &root.join("generic.nia"),
        r#"
pub fun identity[T](value: T) T { value }
"#,
    );
    common::write(
        &source,
        r#"
module generic;
using root::generic;
using std::process;

fun helper0() i32 { 0 }
fun helper1() i32 { 1 }
fun helper2() i32 { 2 }
fun helper3() i32 { 3 }
fun helper4() i32 { 4 }
fun helper5() i32 { 5 }
fun helper6() i32 { 6 }

fun clearAndRead(index: usize) u8 {
    let mut bytes: [u8; 256] = [1; 256];
    std::builtin::memset(&mut bytes[..], 0);
    bytes[index]
}

fun half(count: usize) f64 {
    count as f64 / 2.0
}

pub fun main(init: process::Init) process::ExitCode!() {
    if helper0() + helper1() + helper2() + helper3()
        + helper4() + helper5() + helper6() + generic::identity[i32](1) != 22
        or clearAndRead(init.argc() % 256) != 0
        or half(init.argc() * 2) != init.argc() as f64
    {
        return process::ExitCode(9)!;
    }
    !()
}

"#,
    );
    let driver = common::test_driver();
    for (name, policy) in [
        ("thin", crate::LinkTimeOptimization::Thin),
        ("full", crate::LinkTimeOptimization::Full),
    ] {
        let output = root.join(format!("{name}-runner{}", std::env::consts::EXE_SUFFIX));
        let artifact = driver
            .link_executable(
                crate::LinkExecutableRequest::new(
                    crate::CheckRequest::new(source.to_string_lossy().into_owned())
                        .with_optimization(crate::NiaOptimizationLevel::O2)
                        .with_runtime(common::test_freestanding_runtime()),
                    &output,
                )
                .with_link_time_optimization(policy),
            )
            .result
            .unwrap_or_else(|error| panic!("{name} LTO executable link failed: {error:?}"));

        let status = std::process::Command::new(&artifact.path)
            .status()
            .unwrap_or_else(|error| panic!("run {name} LTO executable: {error}"));
        assert_eq!(status.code(), Some(0), "{name} LTO executable failed");
    }
}

#[test]
#[cfg(unix)]
fn bare_link_preserves_caller_entry_symbol() {
    use std::os::unix::fs::PermissionsExt;

    use nia_linker::{ExecutableLinker, LinkOptions};

    let root = common::temp_dir("bare-link-entry");
    let source = root.join("main.nia");
    common::write(&source, "fun main() () {}\n");
    let linker = root.join("linker.sh");
    let arguments = root.join("arguments");
    std::fs::write(
        &linker,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nout=\nprev=\nfor arg in \"$@\"; do if [ \"$prev\" = \"-o\" ]; then out=\"$arg\"; fi; prev=\"$arg\"; done\nprintf linked > \"$out\"\nchmod +x \"$out\"\n",
            arguments.display()
        ),
    )
    .expect("write mock linker");
    let mut permissions = std::fs::metadata(&linker)
        .expect("mock linker metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&linker, permissions).expect("make mock linker executable");

    let output = root.join("runner");
    common::test_driver()
        .link_executable(
            crate::LinkExecutableRequest::new(
                crate::CheckRequest::new(source.to_string_lossy().into_owned()),
                &output,
            )
            .with_link_options(LinkOptions {
                linker: ExecutableLinker::with_program(linker.to_string_lossy()),
                entry: Some("custom_entry".to_string()),
                ..LinkOptions::default()
            }),
        )
        .result
        .expect("bare executable link");

    let args = std::fs::read_to_string(arguments).expect("read mock linker arguments");
    assert!(args.lines().any(|arg| arg == "custom_entry"));
}

#[test]
#[cfg(unix)]
fn native_object_cache_reuses_and_recovers_corrupt_objects() {
    fn files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        fn visit(path: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(path).expect("read cache directory") {
                let path = entry.expect("read cache entry").path();
                if path.is_dir() {
                    visit(&path, files);
                } else {
                    files.push(path);
                }
            }
        }

        let mut files = Vec::new();
        visit(root, &mut files);
        files.sort_unstable();
        files
    }

    let root = common::temp_dir("native-object-cache");
    let source = root.join("main.nia");
    common::write(
        &source,
        r#"
using std::process;

fun helper(value: i32) i32 { value + 1 }

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if helper(41) != 42 { return process::ExitCode(1)!; }
    !()
}
"#,
    );
    let cache_root = root.join("cache");
    let driver = crate::Driver::with_config(crate::DriverConfig {
        artifact_cache_dir: Some(cache_root.clone()),
        ..crate::DriverConfig::new(common::test_toolchain_layout())
    });
    let build = |name: &str| {
        driver
            .link_executable(crate::LinkExecutableRequest::new(
                crate::CheckRequest::new(source.to_string_lossy().into_owned())
                    .with_runtime(common::test_freestanding_runtime()),
                root.join(name),
            ))
            .result
            .unwrap_or_else(|error| panic!("link {name}: {error:?}"))
    };

    let first = build("first");
    let object_cache = cache_root.join("artifacts/objects/protocol");
    let objects = files_under(&object_cache)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "o"))
        .collect::<Vec<_>>();
    assert!(!objects.is_empty(), "missing native object cache entries");
    let cached = objects
        .iter()
        .map(|path| {
            (
                path.clone(),
                std::fs::read(path).expect("read cached native object"),
            )
        })
        .collect::<Vec<_>>();

    let second = build("second");
    assert_eq!(
        std::fs::read(&first.path).expect("read first executable"),
        std::fs::read(&second.path).expect("read second executable")
    );
    for (path, bytes) in &cached {
        assert_eq!(
            &std::fs::read(path).expect("read reused native object"),
            bytes
        );
    }

    let (corrupt_path, original) = &cached[0];
    let mut corrupt = original.clone();
    *corrupt.last_mut().expect("cached object byte") ^= 0xff;
    std::fs::write(corrupt_path, corrupt).expect("corrupt native object cache entry");
    let third = build("third");
    assert_eq!(
        std::fs::read(corrupt_path).expect("read regenerated native object"),
        *original
    );
    assert_eq!(
        std::fs::read(&first.path).expect("read first executable"),
        std::fs::read(&third.path).expect("read recovered executable")
    );
    assert_eq!(
        std::process::Command::new(&third.path)
            .status()
            .expect("run recovered executable")
            .code(),
        Some(0)
    );
}

#[test]
#[cfg(unix)]
fn lto_prelink_cache_reuses_and_recovers_corrupt_modules() {
    fn files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        fn visit(path: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(path).expect("read cache directory") {
                let path = entry.expect("read cache entry").path();
                if path.is_dir() {
                    visit(&path, files);
                } else {
                    files.push(path);
                }
            }
        }

        let mut files = Vec::new();
        visit(root, &mut files);
        files.sort_unstable();
        files
    }

    let root = common::temp_dir("lto-prelink-cache");
    let source = root.join("main.nia");
    common::write(
        &source,
        r#"
using std::process;

fun helper(value: i32) i32 { value + 1 }

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if helper(41) != 42 { return process::ExitCode(1)!; }
    !()
}
"#,
    );
    let cache_root = root.join("cache");
    let driver = crate::Driver::with_config(crate::DriverConfig {
        artifact_cache_dir: Some(cache_root.clone()),
        ..crate::DriverConfig::new(common::test_toolchain_layout())
    });
    let build = |name: &str, policy| {
        driver
            .link_executable(
                crate::LinkExecutableRequest::new(
                    crate::CheckRequest::new(source.to_string_lossy().into_owned())
                        .with_runtime(common::test_freestanding_runtime()),
                    root.join(name),
                )
                .with_link_time_optimization(policy),
            )
            .result
            .unwrap_or_else(|error| panic!("link {name}: {error:?}"))
    };

    let first = build("thin-first", crate::LinkTimeOptimization::Thin);
    let thin_cache = cache_root.join("artifacts/thin-lto-modules/protocol");
    let thin_modules = files_under(&thin_cache)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "bc"))
        .collect::<Vec<_>>();
    assert!(!thin_modules.is_empty(), "missing ThinLTO pre-link cache");
    let cached = thin_modules
        .iter()
        .map(|path| {
            (
                path.clone(),
                std::fs::read(path).expect("read cached module"),
            )
        })
        .collect::<Vec<_>>();

    let second = build("thin-second", crate::LinkTimeOptimization::Thin);
    assert_eq!(
        std::fs::read(&first.path).expect("read first ThinLTO executable"),
        std::fs::read(&second.path).expect("read second ThinLTO executable")
    );
    for (path, bytes) in &cached {
        assert_eq!(&std::fs::read(path).expect("read reused module"), bytes);
    }

    let (corrupt_path, original) = &cached[0];
    let mut corrupt = original.clone();
    *corrupt.last_mut().expect("cached payload byte") ^= 0xff;
    std::fs::write(corrupt_path, corrupt).expect("corrupt cached module");
    let third = build("thin-third", crate::LinkTimeOptimization::Thin);
    assert_eq!(
        std::fs::read(corrupt_path).expect("read regenerated module"),
        *original
    );
    assert_eq!(
        std::fs::read(&first.path).expect("read first executable"),
        std::fs::read(&third.path).expect("read recovered executable")
    );

    let full = build("full", crate::LinkTimeOptimization::Full);
    assert_eq!(
        std::process::Command::new(full.path)
            .status()
            .expect("run full-LTO executable")
            .code(),
        Some(0)
    );
    let full_cache = cache_root.join("artifacts/full-lto-modules/protocol");
    assert!(
        files_under(&full_cache)
            .iter()
            .any(|path| path.extension().is_some_and(|extension| extension == "bc")),
        "missing full-LTO pre-link cache"
    );
}

#[test]
fn writing_native_object_preserves_incremental_link_identity() {
    use nia_backend_ir::{
        CodegenUnitFingerprint, CodegenUnitId, CodegenUnitKey, IncrementalLinkInput,
        IncrementalLinkInputs,
    };
    use nia_codegen_llvm::NativeObject;

    let root = common::temp_dir("writing_native_object_preserves_incremental_link_identity");
    let key = CodegenUnitKey::CompilerBuiltins;
    let fingerprint = CodegenUnitFingerprint::from_parts([7, 8]);
    let artifact = crate::ObjectArtifact {
        diagnostic_sources: Default::default(),
        link_inputs: IncrementalLinkInputs::new(vec![IncrementalLinkInput {
            key: key.clone(),
            fingerprint,
            object: NativeObject {
                unit: CodegenUnitId::CompilerBuiltins,
                name: "nia.compiler_builtins".to_string(),
                bytes: b"native-object".to_vec(),
            },
        }])
        .expect("build incremental link inputs"),
        optimization: crate::OptimizationPolicy::default(),
        optimization_report: crate::BackendOptimizationReport::default(),
        diagnostics: Vec::new(),
    };

    let written = crate::Driver::new(common::test_toolchain_layout())
        .write_native_objects(&artifact, &root.join("objects"))
        .result
        .expect("write native object");

    let path = root.join("objects").join("0000_nia_compiler_builtins.o");

    assert_eq!(
        std::fs::read(&path).expect("read native object"),
        b"native-object"
    );
    assert_eq!(written.link_inputs.as_slice().len(), 1);
    let input = &written.link_inputs.as_slice()[0];
    assert_eq!(input.key, key);
    assert_eq!(input.fingerprint, fingerprint);
    assert_eq!(input.object, path);
}

#[cfg(unix)]
fn static_archive_test_objects(first_fingerprint: [u64; 2]) -> crate::ObjectArtifact {
    use nia_backend_ir::{
        CodegenUnitFingerprint, CodegenUnitId, CodegenUnitKey, IncrementalLinkInput,
        IncrementalLinkInputs,
    };
    use nia_codegen_llvm::NativeObject;
    use nia_ids::ModuleIdAllocator;
    use nia_source::SourceIdentity;

    let module_ids = ModuleIdAllocator::new().expect("create module ID allocator");
    let input = |fingerprint, source: &str, name: &str, bytes: &[u8]| IncrementalLinkInput {
        key: CodegenUnitKey::SourceModule {
            source_identity: SourceIdentity::new(source),
            ordinal: 0,
        },
        fingerprint: CodegenUnitFingerprint::from_parts(fingerprint),
        object: NativeObject {
            unit: CodegenUnitId::SourceModule {
                module_id: module_ids.allocate().expect("allocate module ID"),
                ordinal: 0,
            },
            name: name.to_string(),
            bytes: bytes.to_vec(),
        },
    };
    crate::ObjectArtifact {
        diagnostic_sources: Default::default(),
        link_inputs: IncrementalLinkInputs::new(vec![
            input(
                first_fingerprint,
                "first.nia",
                "backend_first_name",
                b"first-object",
            ),
            input(
                [3, 4],
                "second.nia",
                "backend_second_name",
                b"second-object",
            ),
        ])
        .expect("build incremental link inputs"),
        optimization: crate::OptimizationPolicy::default(),
        optimization_report: crate::BackendOptimizationReport::default(),
        diagnostics: Vec::new(),
    }
}

#[cfg(unix)]
fn write_static_archive_test_tool(path: &std::path::Path, source: impl AsRef<[u8]>) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, source).expect("write mock archive tool");
    let mut permissions = std::fs::metadata(path)
        .expect("mock archive tool metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).expect("make mock archive tool executable");
}

#[test]
#[cfg(unix)]
fn static_archive_materializes_canonical_members_through_typed_archive_tool() {
    use nia_linker::{ArchiveOptions, ArchiveTool};

    let root = common::temp_dir("static_archive_materializes_objects_through_typed_archive_tool");
    let tool = root.join("archive.sh");
    let log = root.join("members.log");
    write_static_archive_test_tool(
        &tool,
        format!(
            "#!/bin/sh\ntest \"$1\" = rcsD || exit 9\ntest ! -e \"$2\" || exit 10\ntest \"$(cat \"$3\")\" = first-object || exit 11\ntest \"$(cat \"$4\")\" = second-object || exit 12\nprintf '%s\\n%s\\n' \"$3\" \"$4\" > '{}'\nprintf static-archive > \"$2\"\n",
            log.display()
        ),
    );
    let objects = static_archive_test_objects([1, 2]);
    let output = root.join("nested/libsample.a");

    let archived = crate::Driver::new(common::test_toolchain_layout())
        .archive_static_library_from_objects(
            &objects,
            output.clone(),
            ArchiveOptions::default().with_tool(ArchiveTool::with_program(tool.to_string_lossy())),
        )
        .result
        .expect("create static archive");

    assert_eq!(archived.path, output);
    assert_eq!(archived.cache_reference, None);
    assert_eq!(std::fs::read(&archived.path).unwrap(), b"static-archive");
    let members = std::fs::read_to_string(log).unwrap();
    let names = members
        .lines()
        .map(|path| {
            std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(names, ["0000_first.o", "0001_second.o"]);
}

#[test]
#[cfg(unix)]
fn static_archive_failure_preserves_existing_output() {
    use nia_linker::{ArchiveOptions, ArchiveTool};

    let root = common::temp_dir("static_archive_failure_preserves_existing_output");
    let tool = root.join("archive.sh");
    write_static_archive_test_tool(
        &tool,
        "#!/bin/sh\nprintf 'archive input is invalid\\n' >&2\nexit 23\n",
    );
    let objects = static_archive_test_objects([1, 2]);
    let output = root.join("libsample.a");
    std::fs::write(&output, b"existing-archive").expect("seed existing archive");

    let error = crate::Driver::new(common::test_toolchain_layout())
        .archive_static_library_from_objects(
            &objects,
            output.clone(),
            ArchiveOptions::default().with_tool(ArchiveTool::with_program(tool.to_string_lossy())),
        )
        .result
        .unwrap_err();

    assert!(matches!(
        error,
        crate::DriverError::ArchiveStatus {
            status,
            stderr,
            ..
        } if status.code() == Some(23) && stderr.contains("archive input is invalid")
    ));
    assert_eq!(std::fs::read(output).unwrap(), b"existing-archive");
}

#[test]
#[cfg(unix)]
fn static_archive_requires_successful_tool_to_produce_output() {
    use nia_linker::{ArchiveOptions, ArchiveTool};

    let root = common::temp_dir("static_archive_requires_successful_tool_to_produce_output");
    let tool = root.join("archive.sh");
    write_static_archive_test_tool(&tool, "#!/bin/sh\nexit 0\n");
    let objects = static_archive_test_objects([1, 2]);
    let output = root.join("libsample.a");
    std::fs::write(&output, b"existing-archive").expect("seed existing archive");

    let error = crate::Driver::new(common::test_toolchain_layout())
        .archive_static_library_from_objects(
            &objects,
            output.clone(),
            ArchiveOptions::default().with_tool(ArchiveTool::with_program(tool.to_string_lossy())),
        )
        .result
        .unwrap_err();

    assert!(matches!(
        error,
        crate::DriverError::Io {
            operation: "install temporary static archive",
            ..
        }
    ));
    assert_eq!(std::fs::read(output).unwrap(), b"existing-archive");
}

#[test]
#[cfg(unix)]
fn static_archive_cache_skips_tool_until_typed_input_changes() {
    use nia_linker::{ArchiveOptions, ArchiveTool};

    let root = common::temp_dir("static_archive_cache_skips_tool_until_typed_input_changes");
    let tool = root.join("archive.sh");
    let invocation_log = root.join("archive-invocations");
    write_static_archive_test_tool(
        &tool,
        format!(
            "#!/bin/sh\nprintf x >> '{}'\nprintf cached-archive > \"$2\"\n",
            invocation_log.display()
        ),
    );
    let driver = crate::Driver::with_config(crate::DriverConfig {
        artifact_cache_dir: Some(root.join("cache")),
        ..crate::DriverConfig::new(common::test_toolchain_layout())
    });
    let options =
        ArchiveOptions::default().with_tool(ArchiveTool::with_program(tool.to_string_lossy()));
    let first_objects = static_archive_test_objects([1, 2]);

    let first = driver
        .archive_static_library_from_objects(&first_objects, root.join("first.a"), options.clone())
        .result
        .expect("first archive");
    let reference = first.cache_reference.expect("archive cache reference");
    let encoded = reference.encode();
    assert_eq!(
        crate::StaticArchiveCacheReference::decode(&encoded),
        Some(reference)
    );
    for end in 0..encoded.len() {
        assert!(crate::StaticArchiveCacheReference::decode(&encoded[..end]).is_none());
    }
    let mut trailing = encoded.to_vec();
    trailing.push(0);
    assert!(crate::StaticArchiveCacheReference::decode(&trailing).is_none());

    let second = driver
        .archive_static_library_from_objects(&first_objects, root.join("second.a"), options.clone())
        .result
        .expect("cached archive");
    assert_eq!(second.cache_reference, Some(reference));
    assert_eq!(std::fs::read(second.path).unwrap(), b"cached-archive");
    assert_eq!(std::fs::read_to_string(&invocation_log).unwrap(), "x");

    let changed_objects = static_archive_test_objects([9, 10]);
    driver
        .archive_static_library_from_objects(&changed_objects, root.join("changed.a"), options)
        .result
        .expect("changed archive");
    assert_eq!(std::fs::read_to_string(invocation_log).unwrap(), "xx");
}

#[test]
#[cfg(unix)]
fn link_result_cache_skips_linker_until_typed_input_changes() {
    use std::os::unix::fs::PermissionsExt;

    use nia_backend_ir::{
        CodegenUnitFingerprint, CodegenUnitId, CodegenUnitKey, IncrementalLinkInput,
        IncrementalLinkInputs,
    };
    use nia_codegen_llvm::NativeObject;
    use nia_linker::{ExecutableLinker, LinkOptions, StaticArchiveLinkInput};

    let root = common::temp_dir("link_result_cache_skips_linker_until_typed_input_changes");
    let linker = root.join("linker.sh");
    let invocation_log = root.join("linker-invocations");
    std::fs::write(
        &linker,
        format!(
            "#!/bin/sh\nprintf x >> '{}'\nfor output in \"$@\"; do :; done\nprintf linked-executable > \"$output\"\nchmod +x \"$output\"\n",
            invocation_log.display()
        ),
    )
    .expect("write mock linker");
    let mut permissions = std::fs::metadata(&linker)
        .expect("mock linker metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&linker, permissions).expect("make mock linker executable");
    let driver = crate::Driver::with_config(crate::DriverConfig {
        artifact_cache_dir: Some(root.join("cache")),
        ..crate::DriverConfig::new(common::test_toolchain_layout())
    });
    let archive = root.join("libsupport.a");
    std::fs::write(&archive, b"archive-v1").expect("write static archive input");
    let options = LinkOptions {
        linker: ExecutableLinker::with_program(linker.to_string_lossy()),
        ..LinkOptions::default()
    }
    .with_static_archives(vec![StaticArchiveLinkInput::from_bytes(
        "root",
        "support",
        &archive,
        b"archive-v1",
    )]);
    let object = |fingerprint| crate::ObjectArtifact {
        diagnostic_sources: Default::default(),
        link_inputs: IncrementalLinkInputs::new(vec![IncrementalLinkInput {
            key: CodegenUnitKey::CompilerBuiltins,
            fingerprint,
            object: NativeObject {
                unit: CodegenUnitId::CompilerBuiltins,
                name: "nia.compiler_builtins".to_string(),
                bytes: b"object".to_vec(),
            },
        }])
        .expect("build incremental link inputs"),
        optimization: crate::OptimizationPolicy::default(),
        optimization_report: crate::BackendOptimizationReport::default(),
        diagnostics: Vec::new(),
    };
    let first_objects = object(CodegenUnitFingerprint::from_parts([1, 2]));
    let first_output = root.join("first");
    let second_output = root.join("second");

    let first = driver
        .link_executable_from_objects(
            &first_objects,
            first_output.clone(),
            options.clone(),
            crate::TimingMode::Off,
        )
        .result
        .expect("first link");
    let reference = first
        .cache_reference
        .expect("published link cache reference");
    let encoded = reference.encode();
    assert_eq!(
        crate::ExecutableCacheReference::decode(&encoded),
        Some(reference)
    );
    for end in 0..encoded.len() {
        assert!(crate::ExecutableCacheReference::decode(&encoded[..end]).is_none());
    }
    let mut trailing = encoded.to_vec();
    trailing.push(0);
    assert!(crate::ExecutableCacheReference::decode(&trailing).is_none());

    let second = driver
        .link_executable_from_objects(
            &first_objects,
            second_output.clone(),
            options.clone(),
            crate::TimingMode::Off,
        )
        .result
        .expect("cached link");
    assert_eq!(second.cache_reference, Some(reference));

    assert_eq!(
        std::fs::read_to_string(&invocation_log).expect("read linker invocations"),
        "x"
    );
    assert_eq!(
        std::fs::read(&second_output).expect("read restored executable"),
        b"linked-executable"
    );

    std::fs::write(&archive, b"archive-v2").expect("change static archive input");
    let changed_archive_options = LinkOptions {
        linker: ExecutableLinker::with_program(linker.to_string_lossy()),
        ..LinkOptions::default()
    }
    .with_static_archives(vec![StaticArchiveLinkInput::from_bytes(
        "root",
        "support",
        &archive,
        b"archive-v2",
    )]);
    driver
        .link_executable_from_objects(
            &first_objects,
            root.join("changed-archive"),
            changed_archive_options.clone(),
            crate::TimingMode::Off,
        )
        .result
        .expect("changed archive link");
    assert_eq!(
        std::fs::read_to_string(&invocation_log).expect("read archive invocations"),
        "xx"
    );

    let changed_objects = object(CodegenUnitFingerprint::from_parts([3, 4]));
    driver
        .link_executable_from_objects(
            &changed_objects,
            root.join("changed"),
            changed_archive_options,
            crate::TimingMode::Off,
        )
        .result
        .expect("changed link");
    assert_eq!(
        std::fs::read_to_string(invocation_log).expect("read changed invocations"),
        "xxx"
    );
}

// The build system checks cached executables against the environment the
// driver computes before linking; that environment must be exactly the one a
// link records, including the bundled LLD and system import libraries.
#[test]
#[cfg(unix)]
fn cache_environment_matches_the_link_it_describes_for_every_object_format() {
    use std::os::unix::fs::PermissionsExt;

    use nia_backend_ir::{
        CodegenUnitFingerprint, CodegenUnitId, CodegenUnitKey, IncrementalLinkInput,
        IncrementalLinkInputs,
    };
    use nia_codegen_llvm::NativeObject;
    use nia_linker::{ExecutableLinker, LinkOptions};

    let root = common::temp_dir("cache_environment_matches_the_link_it_describes");
    let linker = root.join("linker.sh");
    std::fs::write(
        &linker,
        "#!/bin/sh\nfor output in \"$@\"; do :; done\noutput=\"${output#/OUT:}\"\nprintf linked > \"$output\"\n",
    )
    .expect("write mock linker");
    let mut permissions = std::fs::metadata(&linker)
        .expect("mock linker metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&linker, permissions).expect("make mock linker executable");
    let options = LinkOptions {
        linker: ExecutableLinker::with_program(linker.to_string_lossy()),
        ..LinkOptions::default()
    };
    let objects = crate::ObjectArtifact {
        diagnostic_sources: Default::default(),
        link_inputs: IncrementalLinkInputs::new(vec![IncrementalLinkInput {
            key: CodegenUnitKey::CompilerBuiltins,
            fingerprint: CodegenUnitFingerprint::from_parts([1, 2]),
            object: NativeObject {
                unit: CodegenUnitId::CompilerBuiltins,
                name: "nia.compiler_builtins".to_string(),
                bytes: b"object".to_vec(),
            },
        }])
        .expect("build incremental link inputs"),
        optimization: crate::OptimizationPolicy::default(),
        optimization_report: crate::BackendOptimizationReport::default(),
        diagnostics: Vec::new(),
    };
    for name in ["x86_64-unknown-linux", "x86_64-pc-windows-msvc"] {
        let target = nia_target::TargetConfig::parse(name).expect("maintained target");
        let driver = crate::Driver::with_config(
            crate::DriverConfig {
                artifact_cache_dir: Some(root.join(name).join("cache")),
                ..crate::DriverConfig::new(common::test_toolchain_layout())
            }
            .with_artifact_target(target),
        );
        let linked = driver
            .link_executable_from_objects(
                &objects,
                root.join(name).join("app"),
                options.clone(),
                crate::TimingMode::Off,
            )
            .result
            .unwrap_or_else(|error| panic!("{name} link: {error:?}"));
        let recorded = linked
            .cache_reference
            .expect("published link cache reference")
            .encode();
        let environment = driver
            .executable_cache_environment_for(&options)
            .expect("cache environment")
            .encode();
        // A reference encodes the cache key, inputs and toolchain before the
        // target, linker and option components an environment carries.
        let components = 3 * 2 * size_of::<u64>();
        assert_eq!(
            environment[..],
            recorded[components..components + environment.len()],
            "{name}"
        );
    }
}
