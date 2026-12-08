// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

use nia_imports::{ModuleMap, SourcePath};
use nia_loader_query::load_program;
use nia_span::Span;
use std::collections::BTreeSet;
use std::{fs, path::Path, sync::Arc};

const VISIBILITY_MATRIX: &str = include_str!("../../../../formal/NiaFormal/visibility_matrix.json");

#[test]
fn reexported_nominal_loop_discovers_its_iterator_provider_on_semantic_demand() {
    let root = temp_dir("reexported_nominal_loop_provider_demand");
    let main = root.join("main.nia");
    write(
        &main,
        r#"
using std::collections::TreeMap;
fun count(values: TreeMap[i32, i32]) usize {
    let mut count = 0usize;
    for _ in values { count += 1; }
    count
}
"#,
    );
    let program = check_program(main.to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
    assert!(program.graph.modules().any(|module| {
        module
            .path
            .as_str()
            .ends_with("collections/tree_map/iterators.nia")
    }));
}

#[test]
fn formal_visibility_manifest_matches_import_regression_groups() {
    let matrix: serde_json::Value =
        serde_json::from_str(VISIBILITY_MATRIX).expect("formal visibility matrix is valid JSON");
    let expected = [
        (
            "nominal_type_cases",
            vec!["importing_a_nominal_type_does_not_import_its_external_extension_provider"],
        ),
        (
            "public_reexport_cases",
            vec![
                "imports_public_extension_methods_through_explicit_reexport",
                "public_module_reexports_scope_associated_extension_members",
                "package_root_facade_provider_reexport_activates_for_a_sibling_import",
            ],
        ),
        (
            "isolation_cases",
            vec![
                "private_using_of_a_child_does_not_publish_its_extensions",
                "an_unrelated_import_does_not_publish_a_provider",
            ],
        ),
        (
            "unused_import_cases",
            vec![
                "unused_import_ignores_providers_selected_for_other_calls",
                "unused_import_keeps_imports_whose_extension_methods_are_called",
                "unused_import_keeps_an_item_import_whose_facade_publishes_the_method",
                "unused_import_counts_an_import_named_by_another_using",
                "unused_import_reports_the_first_of_two_imports_with_the_same_methods",
            ],
        ),
    ];
    for (group, expected_cases) in expected {
        let actual = matrix[group]
            .as_array()
            .unwrap_or_else(|| panic!("visibility matrix has `{group}` cases"))
            .iter()
            .map(|case| case.as_str().expect("case names are strings"))
            .collect::<Vec<_>>();
        assert_eq!(
            actual, expected_cases,
            "formal visibility case group `{group}`"
        );
    }
}

trait TestModulePath {
    fn path(&self) -> &SourcePath;
}

impl TestModulePath for crate::LoadedModule {
    fn path(&self) -> &SourcePath {
        &self.path
    }
}

impl TestModulePath for crate::CheckedModule {
    fn path(&self) -> &SourcePath {
        &self.path
    }
}

impl TestModulePath for Arc<crate::CheckedModule> {
    fn path(&self) -> &SourcePath {
        &self.path
    }
}

fn modules_under<'a, M: TestModulePath + 'a>(
    modules: impl IntoIterator<Item = &'a M>,
    root: &Path,
) -> usize {
    let root = root
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    modules
        .into_iter()
        .filter(|module| {
            module
                .path()
                .as_str()
                .replace('\\', "/")
                .to_ascii_lowercase()
                .starts_with(&root)
        })
        .count()
}

fn toolchain_compiler_work(
    program: &crate::CodegenProgram,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut semantic_modules = program
        .graph
        .modules()
        .filter(|module| module.semantic_selected)
        .filter_map(|module| toolchain_identity(module.path.identity().normalized_path()))
        .collect::<Vec<_>>();
    let mut body_modules = program
        .modules
        .iter()
        .filter_map(|module| toolchain_identity(module.path.identity().normalized_path()))
        .collect::<Vec<_>>();
    let mut backend_modules = program
        .backend_lowering
        .program
        .modules
        .iter()
        .filter_map(|module| toolchain_identity(module.source_identity.normalized_path()))
        .collect::<Vec<_>>();
    semantic_modules.sort_unstable();
    body_modules.sort_unstable();
    backend_modules.sort_unstable();
    (semantic_modules, body_modules, backend_modules)
}

fn toolchain_identity(identity: &str) -> Option<String> {
    identity
        .starts_with("toolchain:/")
        .then(|| identity.to_string())
}

fn assert_same_compiler_work(label: &str, broad: &[String], narrow: &[String]) {
    let broad = broad.iter().collect::<BTreeSet<_>>();
    let narrow = narrow.iter().collect::<BTreeSet<_>>();
    let broad_only = broad.difference(&narrow).copied().collect::<Vec<_>>();
    let narrow_only = narrow.difference(&broad).copied().collect::<Vec<_>>();
    assert!(
        broad_only.is_empty() && narrow_only.is_empty(),
        "public import spelling changed {label} std work:\n  broad only: {broad_only:#?}\n  narrow only: {narrow_only:#?}"
    );
}

#[test]
fn loads_entry_and_imported_modules_once() {
    let root = temp_dir("loads_entry_and_imported_modules_once");
    write(
        &root.join("main.nia"),
        r#"module math; using root::math; fun main() i32 { 0 }"#,
    );
    write(
        &root.join("math.nia"),
        r#"fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = load_program(
        root.join("main.nia").to_string_lossy().into_owned(),
        test_toolchain_layout(),
    )
    .expect("test program load");
    assert_no_error_diagnostics(&program.diagnostics);
    assert_eq!(modules_under(&program.modules, &root), 2);
    assert!(
        program
            .modules
            .iter()
            .all(|module| module.parse_errors.is_empty())
    );
    assert_eq!(
        program
            .graph
            .get(program.graph.entry())
            .expect("entry module")
            .declarations
            .len(),
        1
    );
    let math = program
        .graph
        .get(program.graph.entry())
        .and_then(|root| root.children.get(&sym("math")).copied())
        .expect("math child module");
    let math_path = SourcePath::new(root.join("math.nia").to_string_lossy());
    let math_module = program
        .modules
        .iter()
        .find(|module| module.path == math_path)
        .expect("math module");
    assert_eq!(math, math_module.id);
    assert_ne!(math, program.graph.entry());
}

#[test]
fn reports_missing_imported_modules() {
    let root = temp_dir("reports_missing_imported_modules");
    write(
        &root.join("main.nia"),
        r#"module missing;
using root::missing; fun main() {}"#,
    );

    let program = load_program(
        root.join("main.nia").to_string_lossy().into_owned(),
        test_toolchain_layout(),
    )
    .expect("test program load");
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.diagnostic.code.as_str() == "E0102")
        .unwrap_or_else(|| panic!("missing load error: {:?}", program.diagnostics));
    assert_eq!(
        diagnostic.diagnostic.summary,
        "module `missing` has no readable source file"
    );
    assert_eq!(
        diagnostic.diagnostic.primary_span(),
        Some(nia_span::Span::new(0, "module missing;".len()))
    );
    assert!(
        diagnostic
            .diagnostic
            .notes
            .iter()
            .any(|note| note.contains("failed to read")),
        "{diagnostic:?}"
    );
}

#[test]
fn package_root_names_current_mapped_package() {
    let root = temp_dir("package_root_names_current_mapped_package");
    let dep_root = root.join("dep/root.nia");
    write(
        &root.join("main.nia"),
        r#"
using dep::api;

fun main() i32 {
    api::answer()
}
"#,
    );
    fs::create_dir_all(root.join("dep")).expect("create dep dir");
    write(&dep_root, "pub module api; pub module helper;");
    write(
        &root.join("dep/api.nia"),
        r#"
using root::helper;

pub fun answer() i32 {
    helper::answer()
}
"#,
    );
    write(&root.join("dep/helper.nia"), "pub fun answer() i32 { 42 }");
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );

    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn mapped_package_cannot_reach_back_into_the_program() {
    let root = temp_dir("mapped_package_cannot_reach_back_into_the_program");
    let dep_root = root.join("dep/root.nia");
    write(
        &root.join("main.nia"),
        r#"
using dep::api;

pub fun main_value() i32 { 31 }

fun main() i32 {
    api::answer()
}
"#,
    );
    fs::create_dir_all(root.join("dep")).expect("create dep dir");
    write(&dep_root, "pub module api; pub fun main_value() i32 { 7 }");
    // Dependencies point away from the program: `root` is the dependency's
    // own root, and neither `entry` nor `program` names the program.
    for (body, expected) in [
        ("root::main_value()", None),
        (
            "entry::main_value()",
            Some("requires `entry` to be a module namespace"),
        ),
        (
            "program::main_value()",
            Some("requires `program` to be a module namespace"),
        ),
    ] {
        let using = expected
            .and_then(|_| body.split_once("::"))
            .map_or(String::new(), |(name, _)| format!("using {name};\n"));
        write(
            &root.join("dep/api.nia"),
            &format!("{using}pub fun answer() i32 {{ {body} }}\n"),
        );
        let mut module_map = ModuleMap::new();
        module_map
            .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
            .expect("insert module map entry");
        let program = check_program_with_map(
            root.join("main.nia").to_string_lossy().into_owned(),
            module_map,
        );
        match expected {
            None => assert_no_error_diagnostics(&program.diagnostics),
            Some(message) => assert!(
                program
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.diagnostic.summary.contains(message)),
                "{body}: {:?}",
                program.diagnostics
            ),
        }
    }
}

#[test]
fn checks_each_loaded_module() {
    let root = temp_dir("checks_each_loaded_module");
    write(
        &root.join("main.nia"),
        r#"module math;
using root::math; fun main() i32 { 0 }"#,
    );
    write(&root.join("math.nia"), r#"fun bad() i32 { true }"#);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_eq!(modules_under(&program.modules, &root), 2);
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("function body"))
    );
}

#[test]
fn std_io_file_writer_does_not_require_process_capability_plumbing() {
    let root = temp_dir("std_io_file_writer_does_not_require_process_capability_plumbing");
    write(
        &root.join("main.nia"),
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 0] = [];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    match stdout.writeAll(&b"nia\n") {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(1)!;
        },
    }
    !()
}
"#,
    );

    let program = check_freestanding_executable_with_options(
        root.join("main.nia").to_string_lossy().into_owned(),
        crate::NiaOptimizationLevel::default(),
    );
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_io_buffered_file_writer_flushes_explicitly() {
    let root = temp_dir("std_io_buffered_file_writer_flushes_explicitly");
    write(
        &root.join("main.nia"),
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 64] = [0; 64];
    let mut raw_buffer: [u8; 0] = [];
    let mut raw = io::FileWriter::stdout(&mut raw_buffer[..]);
    let mut stdout = io::BufferedWriter[io::FileWriter]::init(&mut raw, &mut buffer[..]);
    match stdout.writeAll(&b"nia\n") {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(1)!;
        },
    }
    match stdout.flush() {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(2)!;
        },
    }
    !()
}
"#,
    );

    let program = check_freestanding_executable_with_options(
        root.join("main.nia").to_string_lossy().into_owned(),
        crate::NiaOptimizationLevel::default(),
    );
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_fs_file_requires_an_explicit_writer_adapter() {
    let root = temp_dir("std_fs_file_requires_an_explicit_writer_adapter");
    write(
        &root.join("main.nia"),
        r#"
using std::fs;
using std::process;

fun reject_file_writer(file: fs::File) process::ExitCode!() {
    match file.writeAll(&b"nia\n") {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(1)!;
        },
    }
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
    );

    let program = check_freestanding_executable_with_options(
        root.join("main.nia").to_string_lossy().into_owned(),
        crate::NiaOptimizationLevel::default(),
    );
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown method `writeAll`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn std_process_child_pipes_enforce_read_and_write_roles() {
    let root = temp_dir("std_process_child_pipes_enforce_read_and_write_roles");
    write(
        &root.join("main.nia"),
        r#"
using std::io;
using std::process;

fun reject(stdout: process::ChildStdout, stdin: process::ChildStdin, bytes: &mut [u8]) () {
    _ = stdout.write(bytes);
    _ = stdin.read(bytes);
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let summaries: Vec<_> = program
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect();
    assert!(
        summaries
            .iter()
            .any(|summary| summary.contains("unknown method `write`")),
        "{summaries:?}"
    );
    assert!(
        summaries
            .iter()
            .any(|summary| summary.contains("unknown method `read`")),
        "{summaries:?}"
    );
}

#[test]
fn std_io_file_reader_does_not_require_process_capability_plumbing() {
    let root = temp_dir("std_io_file_reader_does_not_require_process_capability_plumbing");
    write(
        &root.join("main.nia"),
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 64] = [0; 64];
    let mut reader = io::FileReader::stdin(&mut buffer[..]);
    let mut bytes: [u8; 1] = [0];
    match reader.read(&mut bytes[..]) {
        !ok => {
            _ = ok;
        },
        error! => {
            return process::ExitCode(1)!;
        },
    }
    !()
}
"#,
    );

    let program = check_freestanding_executable_with_options(
        root.join("main.nia").to_string_lossy().into_owned(),
        crate::NiaOptimizationLevel::default(),
    );
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_io_file_writer_does_not_require_a_runtime_backend_object() {
    let root = temp_dir("std_io_file_writer_does_not_require_a_runtime_backend_object");
    write(
        &root.join("main.nia"),
        r#"
using std::io;

fun main(buffer: &mut [u8]) () {
    let writer = io::FileWriter::stdout(buffer);
    _ = writer;
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_cycles_do_not_load_or_cycle_modules() {
    let root = temp_dir("using_cycles_do_not_load_or_cycle_modules");
    write(
        &root.join("main.nia"),
        r#"module b;
module a;
using root::a; fun main() {}"#,
    );
    write(&root.join("a.nia"), r#"using root::b;"#);
    write(&root.join("b.nia"), r#"using root::a;"#);

    let program = load_program(
        root.join("main.nia").to_string_lossy().into_owned(),
        test_toolchain_layout(),
    )
    .expect("test program load");
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn self_referential_reexports_report_unresolved_names() {
    // A re-export whose source names the re-exported item itself, directly,
    // through an alias, through a wildcard, or across two facades, can never
    // discover a module. Loading must stop and leave one name diagnostic.
    for (index, (main, a, b)) in [
        (
            "pub using x;
fun main() {}",
            "",
            "",
        ),
        (
            "using root::impl; pub using impl;
fun main() {}",
            "",
            "",
        ),
        (
            "using root::impl as q; pub using q;
fun main() {}",
            "",
            "",
        ),
        (
            "fun x() {} pub using x;
fun main() {}",
            "",
            "",
        ),
        (
            "pub using x::*;
fun main() {}",
            "",
            "",
        ),
        (
            "module a;
module b;
using root::a::m::z;
fun main() {}",
            "using root::b::m;
pub using m;",
            "using root::a::m;
pub using m;",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let root = temp_dir(&format!("self_referential_reexports_{index}"));
        write(&root.join("main.nia"), main);
        write(&root.join("a.nia"), a);
        write(&root.join("b.nia"), b);
        let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
        assert!(
            !program.diagnostics.is_empty()
                && program.diagnostics.iter().all(|diagnostic| {
                    diagnostic.diagnostic.code.as_str()
                        == nia_diagnostic::codes::NAME_RESOLUTION.code
                }),
            "{main}: {:?}",
            program.diagnostics
        );
    }
}

#[test]
fn builtin_module_exposes_target_const_values() {
    let root = temp_dir("builtin_module_exposes_target_const_values");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::target;

fun main() usize {
    if target::pointerWidth == 64usize or target::pointerWidth == 32usize {
        target::os.len()
    } else {
        0usize
    }
}
"#,
    );

    let checked = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&checked.diagnostics);
    assert!(
        checked
            .modules
            .iter()
            .any(|module| module.path.as_str().ends_with("lib/std/builtin/target.nia"))
    );
}

#[test]
fn child_module_reaches_root_items_through_root() {
    let root = temp_dir("child_module_reaches_root_items_through_root");
    write(
        &root.join("main.nia"),
        r#"
module runner;
using root::runner;

pub fun app_main() i32 {
    42
}

fun main() i32 {
    runner::call_app_main()
}
"#,
    );
    write(
        &root.join("runner.nia"),
        r#"
pub fun call_app_main() i32 {
    root::app_main()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn entry_and_program_are_ordinary_names_outside_the_runtime() {
    let root = temp_dir("entry_and_program_are_ordinary_names_outside_the_runtime");
    for name in ["entry", "program"] {
        write(
            &root.join("main.nia"),
            &format!("using {name};\nfun main() i32 {{ 0 }}\n"),
        );
        let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
        assert!(
            program.diagnostics.iter().any(|diagnostic| {
                diagnostic
                    .diagnostic
                    .summary
                    .contains(&format!("requires `{name}` to be a module namespace"))
            }),
            "{name}: {:?}",
            program.diagnostics
        );
    }
}

#[test]
fn freestanding_start_can_call_public_entry_main() {
    let root = temp_dir("freestanding_start_can_call_public_entry_main");
    write(
        &root.join("main.nia"),
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
    );

    let program = check_freestanding_executable_with_map_and_options(
        root.join("main.nia").to_string_lossy().into_owned(),
        nia_imports::ModuleMap::default(),
        nia_opt::NiaOptimizationLevel::default(),
    );
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn resolves_imported_extension_method_function_pointers() {
    let root = temp_dir("resolves_imported_extension_method_function_pointers");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;

fun call(p: & math::Point, f: &fun(& math::Point) i32) i32 {
    f(p)
}

fun main(p: math::Point) i32 {
    call(& p, & math::Point::len2)
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub struct Point {
    x: i32,
    y: i32,
}

extend Point {
    pub fun len2(& self) i32 {
        self.x * self.x + self.y * self.y
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn complex_using_graph_does_not_create_load_cycle() {
    let root = temp_dir("complex_using_graph_does_not_create_load_cycle");
    write(
        &root.join("main.nia"),
        r#"
module ops;
module math;
module helpers;
module core;
module app;
using root::core;
using root::app;

fun main(p: core::Point) i32 {
    app::score(p)
}
"#,
    );
    write(
        &root.join("core.nia"),
        r#"
using root::ops;

pub struct Point {
    x: i32,
    y: i32,
}

pub fun base() i32 {
    10
}
"#,
    );
    write(
        &root.join("app.nia"),
        r#"
using root::core;
using root::math;
using root::ops;

pub fun score(p: core::Point) i32 {
    p.len2() + math::via_helpers() + ops::from_cycle()
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
using root::helpers;

pub fun via_helpers() i32 {
    helpers::call_core()
}
"#,
    );
    write(
        &root.join("helpers.nia"),
        r#"
using root::core;
using root::ops;

pub fun call_core() i32 {
    core::base() + ops::from_cycle()
}
"#,
    );
    write(
        &root.join("ops.nia"),
        r#"
using root::core;
using root::helpers;

extend core::Point {
    pub fun len2(& self) i32 {
        helpers::call_core()
    }
}

pub fun from_cycle() i32 {
    core::base()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn deduplicates_imported_paths() {
    let root = temp_dir("deduplicates_imported_paths");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math as math_a;
using root::math as math_b;
fun main() {}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = load_program(
        root.join("main.nia").to_string_lossy().into_owned(),
        test_toolchain_layout(),
    )
    .expect("test program load");
    assert_no_error_diagnostics(&program.diagnostics);
    assert_eq!(modules_under(&program.modules, &root), 2);
}

#[test]
fn resolves_qualified_imported_type_paths() {
    let root = temp_dir("resolves_qualified_imported_type_paths");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
fun origin(p: math::Point) math::Point { p }
"#,
    );
    write(&root.join("math.nia"), r#"pub struct Point { x: i32 }"#);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
    let entry_id = program.graph.entry();
    let main = program
        .modules
        .iter()
        .find(|module| module.id == entry_id)
        .expect("main module");
    assert_eq!(main.type_resolution.node_qualified_type_names.len(), 2);
}

#[test]
fn resolves_qualified_imported_function_calls() {
    let root = temp_dir("resolves_qualified_imported_function_calls");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;
fun main() i32 {
    math::add(40, 2)
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub fun add(a: i32, b: i32) i32 { a + b }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
    let entry_id = program.graph.entry();
    let main = program
        .modules
        .iter()
        .find(|module| module.id == entry_id)
        .expect("main module");
    assert_eq!(main.value_resolution.node_qualified_values.len(), 1);
}

#[test]
fn extends_imported_type_in_current_module() {
    let root = temp_dir("extends_imported_type_in_current_module");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;

extend math::Point {
    fun len2(& self) i32 {
        4
    }
}

fun main(p: math::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imports_public_extension_methods() {
    let root = temp_dir("imports_public_extension_methods");
    write(
        &root.join("main.nia"),
        r#"
module math;
module point_ext;
using root::math;
using root::point_ext;

fun main(p: math::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(
        &root.join("point_ext.nia"),
        r#"
using root::math;

extend math::Point {
    pub fun len2(& self) i32 {
        4
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn merges_public_extensions_for_one_type_from_multiple_modules() {
    let root = temp_dir("merges_public_extensions_for_one_type_from_multiple_modules");
    write(
        &root.join("main.nia"),
        r#"
module math;
module first;
module second;
using root::math;
using root::first;
using root::second;

fun main(p: math::Point) i32 {
    p.first() + p.second()
}
"#,
    );
    write(&root.join("math.nia"), r#"pub struct Point { value: i32 }"#);
    write(
        &root.join("first.nia"),
        r#"
using root::math;

extend math::Point {
    pub fun first(& self) i32 { 1 }
}
"#,
    );
    write(
        &root.join("second.nia"),
        r#"
using root::math;

extend math::Point {
    pub fun second(& self) i32 { 2 }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imports_public_extension_associated_const_values() {
    let root = temp_dir("imports_public_extension_associated_const_values");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;

fun main() usize {
    math::Marker::LIMIT
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
pub struct Marker {}

extend Marker {
    pub const LIMIT: usize = 123usize;
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imports_public_extension_associated_const_values_with_builtin_initializer() {
    let root =
        temp_dir("imports_public_extension_associated_const_values_with_builtin_initializer");
    write(
        &root.join("main.nia"),
        r#"
module math;
using root::math;

fun main() usize {
    math::Marker::LIMIT
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"
using std::builtin::target;

pub struct Marker {}

extend Marker {
    pub const LIMIT: usize = if target::pointerWidth == 64usize {
        usize::MAX
    } else {
        u32::MAX as usize
    };
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_math_usize_max_remains_available_with_array_list_imported() {
    let root = temp_dir("std_math_usize_max_remains_available_with_array_list_imported");
    write(
        &root.join("main.nia"),
        r#"
using std::collections;
using std::math;

fun main() usize {
    usize::MAX
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn equivalent_public_std_imports_select_the_same_compiler_work() {
    let root = temp_dir("equivalent_public_std_imports_select_the_same_compiler_work");
    let broad_path = root.join("broad.nia");
    let narrow_path = root.join("narrow.nia");
    write(
        &broad_path,
        r#"
using std::collections;

fun consume(values: collections::ArrayList[i32]) usize {
    values.len()
}
"#,
    );
    write(
        &narrow_path,
        r#"
using std::collections::ArrayList;

fun consume(values: ArrayList[i32]) usize {
    values.len()
}
"#,
    );

    let broad = codegen_program(broad_path.to_string_lossy().into_owned());
    let narrow = codegen_program(narrow_path.to_string_lossy().into_owned());

    assert_no_error_diagnostics(&broad.diagnostics);
    assert_no_error_diagnostics(&narrow.diagnostics);
    let raw_dependency = broad
        .graph
        .modules()
        .find(|module| {
            module.path.identity().normalized_path()
                == "toolchain:/std/collections/array_list/raw.nia"
        })
        .expect("ArrayList semantic dependency");
    assert!(raw_dependency.semantic_selected, "{raw_dependency:?}");
    assert!(!raw_dependency.process_used_paths, "{raw_dependency:?}");
    let broad_work = toolchain_compiler_work(&broad);
    assert!(!broad_work.0.is_empty(), "missing semantic std work");
    assert!(!broad_work.1.is_empty(), "missing body std work");
    assert!(!broad_work.2.is_empty(), "missing backend std work");
    // Imported aliases require signature facts before a conservative provider
    // can be ruled out. They must not cause unrelated executable work.
    for module in broad_work.1.iter().chain(&broad_work.2) {
        assert!(
            !module.starts_with("toolchain:/std/build")
                && !module.starts_with("toolchain:/std/collections/hash_map")
                && !module.starts_with("toolchain:/std/os"),
            "ArrayList::len must not select unrelated build, hash-map, or OS work: {module}"
        );
    }
    assert_eq!(
        broad_work,
        toolchain_compiler_work(&narrow),
        "public import spelling must not change semantic, body, or backend std work"
    );
}

#[test]
fn equivalent_text_workflow_imports_select_only_demanded_compiler_work() {
    let root = temp_dir("equivalent_text_workflow_imports_select_only_demanded_compiler_work");
    let broad_path = root.join("broad.nia");
    let narrow_path = root.join("narrow.nia");
    write(
        &broad_path,
        r#"
using std::string;
using std::fmt;
using std::fs;
using std::io;
using std::mem;
using std::process;
using std::unicode;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut allocationStorage: [u8; 512] = [0; 512];
    let mut fixed = mem::FixedBufferAllocator::init(&mut allocationStorage[..]);
    let allocator: &mut mem::Allocator = &mut fixed;

    let encodedText: [u8; 6] = [b'N', b'i', b'a', b' ', 0xceu8, 0xbbu8];
    let utf8 = match unicode::Utf8View::fromBytes(&encodedText) {
        !value => value,
        error! => {
            _ = error;
            return process::ExitCode(3)!;
        },
    };
    let mut text = string::String::fromUtf8View(allocator, utf8).?;
    defer text.deinit(allocator).?;
    let answer = 42;
    let formatArgs: [&fmt::Format; 1] = [&answer];
    match text.appendFormat(allocator, &" {}", &formatArgs) {
        !ok => { _ = ok; },
        error! => {
            _ = error;
            return process::ExitCode(1)!;
        },
    }

    let pathText = string::String::fromSlice(allocator, &"workflow-位.txt").?;
    let mut path = fs::Path::fromString(pathText);
    defer path.deinit(allocator).?;

    let mut file = fs::File::create(path.view(), fs::CreateOptions::init()).?;
    let mut fileOpen = true;
    defer if fileOpen {
        file.close().?;
    };
    let mut fileBuffer: [u8; 16] = [0; 16];
    let mut writer: io::FileWriter = file.writer(&mut fileBuffer[..]).?;
    writer.writeUtf8(text.text()).?;
    writer.flush().?;
    file.close().?;
    fileOpen = false;

    let arguments: [&[char]; 1] = [path.text()];
    let command = process::Command::init(fs::PathView::init(&"/bin/cat"), init.env())
        .withArguments(&arguments)
        .withStdout(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = child.wait().?;
    if not term.succeeded() {
        return process::ExitCode(2)!;
    }
    !()
}
"#,
    );
    write(
        &narrow_path,
        r#"
using std::{Path, PathView, String};
using std::fmt::Format;
using std::fs::{CreateOptions, File};
using std::io::{FileWriter, Writer};
using std::mem::{Allocator, FixedBufferAllocator};
using std::process::{Command, ExitCode, Init, StdIo};
using std::unicode::Utf8View;

pub fun main(init: Init) ExitCode!() {
    let mut allocationStorage: [u8; 512] = [0; 512];
    let mut fixed = FixedBufferAllocator::init(&mut allocationStorage[..]);
    let allocator: &mut Allocator = &mut fixed;

    let encodedText: [u8; 6] = [b'N', b'i', b'a', b' ', 0xceu8, 0xbbu8];
    let utf8 = match Utf8View::fromBytes(&encodedText) {
        !value => value,
        error! => {
            _ = error;
            return ExitCode(3)!;
        },
    };
    let mut text = String::fromUtf8View(allocator, utf8).?;
    defer text.deinit(allocator).?;
    let answer = 42;
    let formatArgs: [&Format; 1] = [&answer];
    match text.appendFormat(allocator, &" {}", &formatArgs) {
        !ok => { _ = ok; },
        error! => {
            _ = error;
            return ExitCode(1)!;
        },
    }

    let pathText = String::fromSlice(allocator, &"workflow-位.txt").?;
    let mut path = Path::fromString(pathText);
    defer path.deinit(allocator).?;

    let mut file = File::create(path.view(), CreateOptions::init()).?;
    let mut fileOpen = true;
    defer if fileOpen {
        file.close().?;
    };
    let mut fileBuffer: [u8; 16] = [0; 16];
    let mut writer: FileWriter = file.writer(&mut fileBuffer[..]).?;
    writer.writeUtf8(text.text()).?;
    writer.flush().?;
    file.close().?;
    fileOpen = false;

    let arguments: [&[char]; 1] = [path.text()];
    let command = Command::init(PathView::init(&"/bin/cat"), init.env())
        .withArguments(&arguments)
        .withStdout(StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = child.wait().?;
    if not term.succeeded() {
        return ExitCode(2)!;
    }
    !()
}
"#,
    );

    let broad = codegen_program(broad_path.to_string_lossy().into_owned());
    let narrow = codegen_program(narrow_path.to_string_lossy().into_owned());

    assert_no_error_diagnostics(&broad.diagnostics);
    assert_no_error_diagnostics(&narrow.diagnostics);
    let broad_work = toolchain_compiler_work(&broad);
    let narrow_work = toolchain_compiler_work(&narrow);
    let unrelated = broad_work
        .0
        .iter()
        .map(|module| ("semantic", module))
        .chain(broad_work.1.iter().map(|module| ("body", module)))
        .chain(broad_work.2.iter().map(|module| ("backend", module)))
        .filter(|(phase, module)| {
            // Package-wide impl lookup may inspect conservative headers with
            // aliases or colliding names. It must not demand their bodies.
            (*phase != "semantic"
                && (module.starts_with("toolchain:/std/build")
                    || module.starts_with("toolchain:/std/collections/hash_map")))
                || (module.starts_with("toolchain:/std/parse")
                    && *module != "toolchain:/std/parse/core.nia"
                    && *module != "toolchain:/std/parse/ascii.nia")
        })
        .collect::<Vec<_>>();
    assert!(
        unrelated.is_empty(),
        "text workflow selected unrelated compiler work: {unrelated:#?}"
    );
    // The narrow spelling imports `Path`, `PathView`, and `String` through
    // the std root facade, so its semantic work also reads that facade; the
    // broad spelling never names it. Everything else is the same work.
    let narrow_semantic = narrow_work
        .0
        .iter()
        .filter(|module| *module != "toolchain:/std/root.nia")
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        narrow_work
            .0
            .iter()
            .any(|module| module == "toolchain:/std/root.nia"),
        "items imported through the std root facade must read it"
    );
    assert_same_compiler_work("semantic", &broad_work.0, &narrow_semantic);
    assert_same_compiler_work("body", &broad_work.1, &narrow_work.1);
    assert_same_compiler_work("backend", &broad_work.2, &narrow_work.2);

    for demanded in [
        "toolchain:/std/string.nia",
        "toolchain:/std/unicode.nia",
        "toolchain:/std/fmt/template.nia",
        "toolchain:/std/fs/path.nia",
        "toolchain:/std/fs/file.nia",
        "toolchain:/std/io/file_adapter.nia",
        "toolchain:/std/process/command.nia",
        "toolchain:/std/parse/core.nia",
    ] {
        assert!(
            broad_work
                .0
                .iter()
                .chain(&broad_work.1)
                .chain(&broad_work.2)
                .any(|module| module == demanded),
            "text workflow did not select demanded provider {demanded}: {broad_work:#?}"
        );
    }
}

#[test]
fn std_math_usize_max_can_be_compared() {
    let root = temp_dir("std_math_usize_max_can_be_compared");
    write(
        &root.join("main.nia"),
        r#"
using std::math;

fun main() bool {
    1usize != usize::MAX
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_option_map_accepts_a_stack_backed_callback() {
    let root = temp_dir("std_option_map_accepts_a_stack_backed_callback");
    write(
        &root.join("main.nia"),
        r#"
using std::option;

fun main(base: i32) i32 {
    let callback = \[base] value: i32 -> { base + value };
    let value: ?i32 = ?1;
    match value.map[i32, _](callback) {
        ?mapped => mapped,
        null => 0,
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_range_iterates_half_open_usize_ranges() {
    let root = temp_dir("std_facade_range_iterates_half_open_usize_ranges");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() usize {
    let mut total = 0usize;
    for i in 0usize..4usize {
        total += i;
    }
    total
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_for_in_iterates_range_literals() {
    let root = temp_dir("std_facade_for_in_iterates_range_literals");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() usize {
    let mut total = 0usize;
    let mut naked_count = 0usize;
    for i in 0..10 {
        naked_count += 1usize;
    }
    total += naked_count;
    for i in 0usize..4usize {
        total += i;
    }
    for i in 2usize..=4usize {
        total += i;
    }
    let mut count = 0usize;
    for i in 5usize.. {
        total += i;
        count += 1usize;
        if count == 3usize {
            break;
        }
    }
    total
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_iterator_adaptors_work_on_range_literals() {
    let root = temp_dir("std_facade_iterator_adaptors_work_on_range_literals");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() usize {
    let mut total = 0usize;
    for i in (0usize..10usize).iter().take(3usize) {
        total += i;
    }
    for i in (1usize..=3usize).iter().rev() {
        total = total * 10usize + i;
    }
    total + (20usize..25usize).iter().count()
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_range_iterates_half_open_i64_ranges_with_expected_bound_type() {
    let root = temp_dir("std_facade_range_iterates_half_open_i64_ranges_with_expected_bound_type");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() i64 {
    let mut total = 0i64;
    for i in 1i64..4i64 {
        total += i;
    }
    total
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_range_iterates_inclusive_i32_ranges() {
    let root = temp_dir("std_facade_range_iterates_inclusive_i32_ranges");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() i32 {
    let mut total = 0i32;
    for i in 2i32..=4i32 {
        total += i;
    }
    total
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_range_iterates_inclusive_and_from_usize_ranges() {
    let root = temp_dir("std_facade_range_iterates_inclusive_and_from_usize_ranges");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() usize {
    let mut total = 0usize;
    for i in 2usize..=4usize {
        total += i;
    }
    let mut count = 0usize;
    for i in 5usize.. {
        total += i;
        count += 1usize;
        if count == 3usize {
            break;
        }
    }
    total
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn iterator_method_inference_preserves_literal_range_bounds() {
    for (name, imports, body) in [
        ("range_count", "using std::iter;", "(1..5).iter().count()"),
        (
            "range_map",
            "using std::iter;",
            "(1..5).iter().map(\\value -> value * value).count()",
        ),
        (
            "range_map_function_item",
            "using std::iter;",
            "(1..5).iter().map(projected[std::iter::Range[i32]]).count()",
        ),
        (
            "slice_count",
            "using std::iter;",
            "let values: &[i32] = [1, 2]; values.iter().count()",
        ),
        (
            "range_map_fold",
            "using std::iter;",
            "let squares = (1..5).iter().map(\\value -> value * value); squares.fold(0, \\total, value -> total + value) as usize",
        ),
        (
            "range_position",
            "using std::iter;",
            "let found = (1..10).iter().position(\\value -> value * value > 20); if found is ?index { index } else { 0 }",
        ),
        (
            "range_count_with_closure",
            "using std::iter;",
            "let unrelated = \\value -> value + 1; _ = unrelated(0); (1..5).iter().count()",
        ),
    ] {
        let root = temp_dir(name);
        write(
            &root.join("main.nia"),
            &format!(
                "{imports}\n\
                 fun projected[I](value: [I as Iterator]::Item) [I as Iterator]::Item\n\
                 where I: Iterator {{ value }}\n\
                 fun main() usize {{ {body} }}\n"
            ),
        );
        let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
        assert_no_error_diagnostics(&program.diagnostics);
    }
}

#[test]
fn iterator_consumers_require_the_extension_module_in_scope() {
    for body in [
        "(1..5).iter().count()",
        "let values: &[i32] = [1, 2]; values.iter().count()",
        "let unrelated = \\value -> value + 1; _ = unrelated(0); (1..5).iter().count()",
    ] {
        let root = temp_dir("iterator_consumers_require_extension_scope");
        write(
            &root.join("main.nia"),
            &format!("fun main() usize {{ {body} }}\n"),
        );
        let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
        let errors = program
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.diagnostic.severity() == nia_diagnostic::Severity::Error
            })
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), 1, "{body}: {:?}", program.diagnostics);
        assert_eq!(
            errors[0].diagnostic.summary, "unknown method `count`",
            "{body}"
        );
        assert!(
            errors[0]
                .diagnostic
                .help
                .iter()
                .any(|help| help.contains("using"))
        );
    }
}

#[test]
fn imported_modules_do_not_leak_their_private_extension_imports() {
    let cases = [
        (
            "io_import_without_use",
            "using std::io;\n",
            "(1..5).iter().count()",
            false,
        ),
        (
            "io_import_with_io_use",
            "using std::io;\n",
            "_ = io::debugPrint(\"hello\", []); (1..5).iter().count()",
            false,
        ),
        (
            "process_import_with_init_use",
            "using std::process;\n",
            "_ = init; (1..5).iter().count()",
            false,
        ),
        (
            "explicit_iter_import_with_io_use",
            "using std::io;\nusing std::iter;\n",
            "_ = io::debugPrint(\"hello\", []); (1..5).iter().count()",
            true,
        ),
    ];

    let matrix: serde_json::Value =
        serde_json::from_str(VISIBILITY_MATRIX).expect("formal visibility matrix is valid JSON");
    let manifest_cases = matrix["runtime_cases"]
        .as_array()
        .expect("visibility matrix lists runtime cases")
        .iter()
        .map(|case| case.as_str().expect("case names are strings"))
        .collect::<Vec<_>>();
    let test_cases = cases
        .iter()
        .map(|(name, _, _, _)| *name)
        .collect::<Vec<_>>();
    assert_eq!(
        test_cases, manifest_cases,
        "runtime cases and formal visibility manifest must cover the same matrix"
    );

    for (name, imports, body, should_succeed) in cases {
        let root = temp_dir(name);
        let parameters = if name == "process_import_with_init_use" {
            "init: process::Init"
        } else {
            ""
        };
        write(
            &root.join("main.nia"),
            &format!("{imports}fun main({parameters}) usize {{ {body} }}\n"),
        );

        let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
        if should_succeed {
            assert_no_error_diagnostics(&program.diagnostics);
            continue;
        }
        let errors = program
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                diagnostic.diagnostic.severity() == nia_diagnostic::Severity::Error
            })
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), 1, "{name}: {:?}", program.diagnostics);
        assert_eq!(
            errors[0].diagnostic.summary, "unknown method `count`",
            "{name}"
        );
        assert!(
            errors[0]
                .diagnostic
                .help
                .iter()
                .any(|help| help.contains("using"))
        );
    }
}

#[test]
fn std_facade_exposes_iter_range_types_under_iter_namespace() {
    let root = temp_dir("std_facade_exposes_iter_range_types_under_iter_namespace");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::*;

fun main() usize {
    let mut iter: std::iter::Range[usize] = (1usize..3usize).iter();
    let mut total = 0usize;
    for i in iter {
        total += i;
    }
    total
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_does_not_reexport_range_module_namespace() {
    let root = temp_dir("std_facade_does_not_reexport_range_module_namespace");
    write(
        &root.join("main.nia"),
        r#"
using std;

fun main() () {
    let mut iter: std::range::Range[usize] = (1usize..3usize).iter();
    _ = iter;
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown namespace `range`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn std_facade_exposes_array_list_type_directly() {
    let root = temp_dir("std_facade_exposes_array_list_type_directly");
    write(
        &root.join("main.nia"),
        r#"
using std;

fun main() usize {
    let mut list = std::ArrayList[i32]::init();
    list.len()
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_type_can_be_imported_directly() {
    let root = temp_dir("std_facade_type_can_be_imported_directly");
    write(
        &root.join("main.nia"),
        r#"
using std::CStringView;

fun main() () {
    match CStringView::fromBytes(&b"nia\0") {
        !text => {
            _ = text;
        },
        error! => {},
    }
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_type_can_be_named_by_package_root_path() {
    let root = temp_dir("std_facade_type_can_be_named_by_package_root_path");
    write(
        &root.join("main.nia"),
        r#"
fun main() () {
    match std::CStringView::fromBytes(&b"nia\0") {
        !text => {
            _ = text;
        },
        error! => {},
    }
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imported_type_alias_can_be_used_as_associated_call_prefix() {
    let root = temp_dir("imported_type_alias_can_be_used_as_associated_call_prefix");
    write(
        &root.join("main.nia"),
        r#"
using std::collections::ArrayList;

fun main() usize {
    let mut list = ArrayList[i32]::init();
    list.len()
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_facade_does_not_reexport_standard_library_module_namespaces() {
    let root = temp_dir("std_facade_does_not_reexport_standard_library_module_namespaces");
    write(
        &root.join("main.nia"),
        r#"
using std;

fun main() usize {
    let writer = io::DiscardingWriter::init();
    writer.len()
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown namespace `io`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn std_facade_does_not_reexport_array_list_module_namespace() {
    let root = temp_dir("std_facade_does_not_reexport_array_list_module_namespace");
    write(
        &root.join("main.nia"),
        r#"
using std;

fun main() usize {
    let mut list = std::array_list::ArrayList[i32]::init();
    list.len()
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown namespace `array_list`")
            || diagnostic
                .diagnostic
                .summary
                .contains("unknown value `array_list`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn std_root_facade_does_not_reexport_collection_detail_types() {
    let root = temp_dir("std_root_facade_does_not_reexport_collection_detail_types");
    write(
        &root.join("main.nia"),
        r#"
using std;

struct Key {}

extend Key : std::HashMapContext[i32] {
    fun hash(&self, key: &i32) u64 {
        _ = key;
        0u64
    }

    fun equal(&self, left: &i32, right: &i32) bool {
        left.* == right.*
    }
}

fun main() () {}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown type `HashMapContext`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn std_os_does_not_expose_platform_implementation_modules() {
    let root = temp_dir("std_os_does_not_expose_platform_implementation_modules");
    write(
        &root.join("main.nia"),
        r#"
using std::os;

fun main() () {
    _ = os::pageSize();
}
"#,
    );

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);

    let active_platform = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    write(
        &root.join("private.nia"),
        &format!("using std::os::{active_platform}::stat;\n\nfun main() () {{}}\n"),
    );

    let program = check_entry_program(root.join("private.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("private")
            || diagnostic
                .diagnostic
                .summary
                .contains("unknown namespace `stat`")
            || diagnostic
                .diagnostic
                .summary
                .contains("could not be resolved")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn std_facades_do_not_expose_package_private_implementation_modules() {
    let root = temp_dir("std_facades_do_not_expose_package_private_implementation_modules");
    let private_paths = [
        "std::io::traits",
        "std::collections::array_list",
        "std::collections::hash_map::map",
        "std::fs::convert",
        "std::hash::impls",
    ];
    let mut source = String::new();
    for path in private_paths {
        source.push_str(&format!("using {path};\n"));
    }
    source.push_str("\nfun main() () {}\n");
    write(&root.join("main.nia"), &source);

    let program = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    let hidden_namespace_diagnostics = program
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.diagnostic.summary.contains("unknown namespace")
                || diagnostic
                    .diagnostic
                    .summary
                    .contains("could not be resolved")
        })
        .count();
    assert!(
        hidden_namespace_diagnostics >= private_paths.len(),
        "private std facade namespaces should not be visible: {:?}",
        program.diagnostics
    );
}

#[test]
fn std_hash_facade_exposes_builtin_hash_impls() {
    let root = temp_dir("std_hash_facade_exposes_builtin_hash_impls");
    write(
        &root.join("main.nia"),
        r#"
using std::hash;

fun main() u64 {
    let mut hasher = hash::Wyhash::init(1u64);
    42usize.hash(&mut hasher);
    true.hash(&mut hasher);
    hasher.finish()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_hash_facade_enables_default_hash_map_key_impls() {
    let root = temp_dir("std_hash_facade_enables_default_hash_map_key_impls");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::collections;
using std::hash;
using std::mem;

fun main() mem::Error!usize {
    let mut buffer: [u8; 4096] = [0; 4096];
    let mut allocator = mem::FixedBufferAllocator::init(&mut buffer[..]);
    let mut map = collections::HashMapWithContext[i32, i32, collections::DefaultHashMapContext]::initSeed(1u64);
    defer map.deinit(&mut allocator).?;
    _ = map.insert(&mut allocator, 1, 2).?;
    !map.len()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn signature_trait_impl_loads_nested_provider_dependency() {
    let root = temp_dir("signature_trait_impl_loads_nested_provider_dependency");
    fs::create_dir_all(root.join("dep")).unwrap();
    write(
        &root.join("main.nia"),
        "using dep::{Box, Widget}; fun consume(value: Box[Widget]) () { _ = value; }",
    );
    write(
        &root.join("dep/root.nia"),
        "pub module api; module outer; module middle; module leaf; pub using api::{Box, Widget};",
    );
    write(
        &root.join("dep/api.nia"),
        "pub trait Outer {} pub trait Middle {} pub trait Leaf {} pub struct Widget {} pub struct Box[T] where T: Outer { value: T }",
    );
    write(
        &root.join("dep/outer.nia"),
        "using root::api; extend[T] T : api::Outer where T: api::Middle {}",
    );
    write(
        &root.join("dep/middle.nia"),
        "using root::api; extend[T] T : api::Middle where T: api::Leaf {}",
    );
    write(
        &root.join("dep/leaf.nia"),
        "using root::api; extend api::Widget : api::Leaf {}",
    );
    let mut module_map = nia_imports::ModuleMap::new();
    module_map
        .insert(
            "dep",
            SourcePath::new(root.join("dep/root.nia").to_string_lossy()),
        )
        .unwrap();
    let program = check_program_with_map(root.join("main.nia").to_string_lossy(), module_map);
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn package_owned_trait_impl_in_private_modules_satisfies_external_obligations() {
    let root = temp_dir("package_owned_trait_impl_in_private_modules");
    write(
        &root.join("main.nia"),
        r#"
using dep::{Widget, Show};
fun need[T](value: T) i32 where T: Show[Output = i32] { value.show() }
fun main(value: Widget) i32 { need(value) }
"#,
    );
    fs::create_dir_all(root.join("dep")).unwrap();
    write(
        &root.join("dep/root.nia"),
        "pub module api; module impls; pub using api::{Widget, Show};",
    );
    write(
        &root.join("dep/api.nia"),
        r#"
pub struct Widget { value: i32 }
pub trait Show {
    type Output;
    fun show(&self) [Self as Show]::Output;
}
"#,
    );
    write(
        &root.join("dep/impls.nia"),
        r#"
using root::api;
type Alias = api::Widget;
type ShowAlias = api::Show;
type StoredOutput = i32;
extend Alias : ShowAlias {
    type Output = StoredOutput;
    fun show(&self) i32 { self.value }
}
"#,
    );
    let mut module_map = nia_imports::ModuleMap::new();
    module_map
        .insert(
            "dep",
            SourcePath::new(root.join("dep/root.nia").to_string_lossy()),
        )
        .unwrap();
    let program = check_program_with_map(root.join("main.nia").to_string_lossy(), module_map);
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn package_owned_trait_providers_resolve_qualified_and_imported_aliases() {
    let root = temp_dir("package_owned_trait_providers_resolve_qualified_and_imported_aliases");
    fs::create_dir_all(root.join("dep")).expect("create dependency package");
    write(
        &root.join("main.nia"),
        r#"
using dep::api::{Widget, Show};
fun need[T](value: T) i32 where T: Show { value.show() }
fun main(value: Widget) i32 { need(value) }
"#,
    );
    write(
        &root.join("dep/root.nia"),
        "pub module api; module providers;",
    );
    write(
        &root.join("dep/api.nia"),
        r#"
pub struct Widget { value: i32 }
pub trait Show { fun show(&self) i32; }
pub type Alias = Widget;
pub type TraitAlias = Show;
"#,
    );
    for provider in [
        "using root::api; extend api::Widget : api::Show { fun show(&self) i32 { self.value } }",
        "using root::api::{Alias as Renamed, TraitAlias as RenamedTrait}; extend Renamed : RenamedTrait { fun show(&self) i32 { self.value } }",
    ] {
        write(&root.join("dep/providers.nia"), provider);
        let mut module_map = nia_imports::ModuleMap::new();
        module_map
            .insert(
                "dep",
                SourcePath::new(root.join("dep/root.nia").to_string_lossy()),
            )
            .expect("mount dependency package");
        let program = check_program_with_map(root.join("main.nia").to_string_lossy(), module_map);
        assert_no_error_diagnostics(&program.diagnostics);
    }
}

#[test]
fn qualified_nominal_members_do_not_import_structural_extensions() {
    let root = temp_dir("qualified_nominal_members_do_not_import_structural_extensions");
    write(
        &root.join("dep.nia"),
        r#"
pub struct Widget { value: i32 }
extend Widget { pub fun own(&self) i32 { self.value } }
extend &Widget { pub fun hidden(self) i32 { self.value } }
"#,
    );
    for (import, call, should_succeed) in [
        ("", "value.own()", true),
        ("", "(&value).hidden()", false),
        ("using dep;", "(&value).hidden()", true),
    ] {
        write(
            &root.join("main.nia"),
            &format!("{import} fun main(value: dep::Widget) i32 {{ {call} }}"),
        );
        let mut module_map = nia_imports::ModuleMap::new();
        module_map
            .insert(
                "dep",
                SourcePath::new(root.join("dep.nia").to_string_lossy()),
            )
            .expect("mount dependency package");
        let program = check_program_with_map(root.join("main.nia").to_string_lossy(), module_map);
        if should_succeed {
            assert_no_error_diagnostics(&program.diagnostics);
        } else {
            assert!(
                program
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.diagnostic.summary.contains("hidden")),
                "structural extension must require its import: {:?}",
                program.diagnostics,
            );
        }
    }
}

#[test]
fn predeclared_trait_method_names_still_load_scoped_user_extensions() {
    let root = temp_dir("predeclared_trait_method_names_still_load_scoped_user_extensions");
    write(
        &root.join("main.nia"),
        r#"
module types;
module extensions;
using root::types;
using root::extensions;
fun main(value: types::Widget) usize { value.len() }
"#,
    );
    write(
        &root.join("types.nia"),
        "pub struct Widget { value: usize }",
    );
    write(
        &root.join("extensions.nia"),
        "using root::types; extend types::Widget { pub fun len(&self) usize { self.value } }",
    );
    let program = check_program(root.join("main.nia").to_string_lossy());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn package_owned_trait_impl_satisfies_generic_obligation_without_using() {
    let root = temp_dir("package_owned_trait_impl_satisfies_generic_obligation_without_using");
    write(
        &root.join("main.nia"),
        r#"
module api;
module types;
module impls;

using root::api;
using root::types;

fun need[T](value: T) i32
where T: api::Show
{
    value.show()
}

fun main(value: types::Box) i32 {
    need[types::Box](value)
}
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub trait Show {
    fun show(&self) i32;
}
"#,
    );
    write(&root.join("types.nia"), r#"pub struct Box { value: i32 }"#);
    write(
        &root.join("impls.nia"),
        r#"
using root::api;
using root::types;

extend types::Box : api::Show {
    fun show(&self) i32 {
        self.value
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imported_trait_impl_satisfies_generic_obligation() {
    let root = temp_dir("imported_trait_impl_satisfies_generic_obligation");
    write(
        &root.join("main.nia"),
        r#"
module api;
module types;
module impls;

using root::api;
using root::types;
using root::impls;

fun need[T](value: T) i32
where T: api::Show
{
    value.show()
}

fun main(value: types::Box) i32 {
    need[types::Box](value)
}
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub trait Show {
    fun show(&self) i32;
}
"#,
    );
    write(&root.join("types.nia"), r#"pub struct Box { value: i32 }"#);
    write(
        &root.join("impls.nia"),
        r#"
using root::api;
using root::types;

extend types::Box : api::Show {
    pub fun show(&self) i32 {
        self.value
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_root_facade_enables_default_hash_map_key_impls() {
    let root = temp_dir("std_root_facade_enables_default_hash_map_key_impls");
    write(
        &root.join("main.nia"),
        r#"
using std;
using std::collections;
using std::mem;

fun main() mem::Error!usize {
    let mut buffer: [u8; 4096] = [0; 4096];
    let mut allocator = mem::FixedBufferAllocator::init(&mut buffer[..]);
    let mut map = collections::HashMapWithContext[i32, i32, collections::DefaultHashMapContext]::initSeed(1u64);
    defer map.deinit(&mut allocator).?;
    _ = map.insert(&mut allocator, 1, 2).?;
    !map.len()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn std_package_private_implementation_module_is_not_resolved_from_root_package() {
    let root =
        temp_dir("std_package_private_implementation_module_is_not_resolved_from_root_package");
    write(
        &root.join("main.nia"),
        r#"
using std::io::traits;

fun main() () {}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("could not be resolved")
            || diagnostic.diagnostic.summary.contains("unknown namespace")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn runtime_start_injected_for_executables_is_not_public_api() {
    let root = temp_dir("runtime_start_injected_for_executables_is_not_public_api");
    write(
        &root.join("main.nia"),
        r#"
using std::process;
using runtime::start;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
    );

    let program = check_freestanding_executable_with_options(
        root.join("main.nia").to_string_lossy().into_owned(),
        crate::NiaOptimizationLevel::default(),
    );
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("requires `runtime` to be a module namespace")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn reexported_module_and_value_with_same_name_resolve_by_context() {
    let root = temp_dir("reexported_module_and_value_with_same_name_resolve_by_context");
    write(
        &root.join("main.nia"),
        r#"
module range;
module facade;
using root::facade;

fun main() usize {
    let mut iter: facade::range::Range[usize] = facade::range(1usize..4usize);
    let mut total = 0usize;
    for i in iter {
        total += i;
    }
    total
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
using root::range;

pub using range;
pub using range::range;
"#,
    );
    write(
        &root.join("range.nia"),
        r#"
pub trait Step {
    fun next(self) ?Self;
}

pub struct Range[T] {
    current: T,
    end: T,
}

extend[T] Range[T] {
    pub fun init(current: T, end: T) Range[T] {
        Self { current, end }
    }
}

extend[T] Range[T] : Iterator
where T: Step + Ord[T]
{
    type Item = T;

    pub fun next(&mut self) ?T {
        if self.current >= self.end {
            null
        } else {
            let value = self.current;
            self.current = match self.current.next() {
                ?next => {
                    next
                },
                null => {
                    self.end
                },
            };
            ?value
        }
    }
}

pub fun range[T](bounds: T..T) Range[T]
where T: Step + Ord[T]
{
    Range[T]::init(bounds.start(), bounds.end())
}

extend usize : Step {
    pub fun next(self) ?usize {
        ?(self + 1usize)
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn primitive_integer_limits_are_builtin_associated_values() {
    let root = temp_dir("primitive_integer_limits_are_builtin_associated_values");
    write(
        &root.join("main.nia"),
        r#"
fun main() bool {
    usize::MIN == 0usize
        and usize::MAX > 0usize
        and isize::MIN < 0isize
        and i32::MAX == 2147483647i32
        and i32::MIN < 0i32
        and u128::MAX > 0u128
        and i128::MIN < 0i128
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn lowercase_primitive_integer_limits_are_not_builtin_associated_values() {
    let root = temp_dir("lowercase_primitive_integer_limits_are_not_builtin_associated_values");
    write(
        &root.join("main.nia"),
        r#"
fun main() usize {
    usize::max
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("qualified access is not a value expression")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn u128_max_is_a_builtin_associated_value() {
    let root = temp_dir("u128_max_is_a_builtin_associated_value");
    write(
        &root.join("main.nia"),
        r#"
fun main() u128 {
    u128::MAX
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imports_public_extension_methods_through_explicit_reexport() {
    let root = temp_dir("imports_public_extension_methods_through_explicit_reexport");
    write(
        &root.join("main.nia"),
        r#"
module point_ext;
module math;
module facade;
using root::math;
using root::facade;

fun main(p: math::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(&root.join("facade.nia"), r#"pub using root::point_ext;"#);
    write(
        &root.join("point_ext.nia"),
        r#"
using root::math;

extend math::Point {
    pub fun len2(& self) i32 {
        4
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn does_not_import_private_extension_methods_from_an_imported_module() {
    let root = temp_dir("does_not_import_private_extension_methods_from_an_imported_module");
    write(
        &root.join("main.nia"),
        r#"
module point_ext;
module math;
module facade;
using root::math;
using root::facade;

fun main(p: math::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(&root.join("facade.nia"), r#"using root::point_ext;"#);
    write(
        &root.join("point_ext.nia"),
        r#"
using root::math;

extend math::Point {
    pub fun len2(&self) i32 { 4 }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.diagnostic.summary == "unknown method `len2`" }),
        "private imported-module using leaked an extension method: {:?}",
        program.diagnostics
    );
}

#[test]
fn facade_reexported_type_uses_an_explicit_extension_provider_import() {
    let root = temp_dir("facade_reexported_type_uses_an_explicit_extension_provider_import");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impls;
module types;
using root::facade;
using root::impls;

fun main(p: facade::Point) i32 {
    p.len2()
}
"#,
    );
    write(&root.join("facade.nia"), r#"pub using root::types::Point;"#);
    write(
        &root.join("types.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::types;

extend types::Point {
    pub fun len2(& self) i32 {
        4
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn package_root_facade_provider_reexport_activates_for_a_sibling_import() {
    let root = temp_dir("package_root_facade_provider_reexport_activates_for_a_sibling_import");
    write(
        &root.join("main.nia"),
        r#"
module impls;
module types;
pub using root::types::Point;
pub using root::impls;
using root::types;

fun main(p: root::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("types.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::types;

extend types::Point {
    pub fun len2(&self) i32 { 4 }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn importing_a_nominal_type_does_not_import_its_external_extension_provider() {
    let root = temp_dir("nominal_type_import_does_not_import_external_extension_provider");
    write(
        &root.join("main.nia"),
        r#"
module impls;
module types;
using root::types;

fun main(p: types::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("types.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::types;

extend types::Point {
    pub fun len2(&self) i32 { 4 }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.diagnostic.summary == "unknown method `len2`" }),
        "importing only the nominal type exposed an external extension provider: {:?}",
        program.diagnostics
    );
}

#[test]
fn executable_facade_reexport_does_not_compile_unused_reexport_extension_providers() {
    let root = temp_dir(
        "executable_facade_reexport_does_not_body_check_unused_reexport_extension_providers",
    );
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impls;
module types;
using root::facade;

fun consume(used: facade::Used) i32 {
    _ = used;
    1
}

fun main() i32 {
    consume(facade::Used {})
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"
pub using root::types::{Used, Unused};
"#,
    );
    write(
        &root.join("types.nia"),
        r#"
pub struct Used {}
pub struct Unused {}
"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::types;

extend types::Unused {
    pub fun expensive_or_invalid(&self) i32 {
        missing_symbol
    }
}
"#,
    );

    // Code generation compiles what the entry reaches, so the provider an
    // unused re-export names stays out of it.
    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
    assert!(
        program
            .modules
            .iter()
            .all(|module| { !module.path.as_str().ends_with("impls.nia") }),
        "unused facade re-export extension provider should not enter code generation: {:?}",
        program
            .modules
            .iter()
            .map(|module| module.path.as_str())
            .collect::<Vec<_>>()
    );

    // Checking covers every body of the program's own tree, used or not.
    let checked = check_entry_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        checked.diagnostics.iter().any(|diagnostic| {
            diagnostic.path.as_str().ends_with("impls.nia")
                && diagnostic.diagnostic.summary.contains("missing_symbol")
        }),
        "{:?}",
        checked.diagnostics
    );
}

#[test]
fn facade_reexported_generic_alias_exposes_methods_and_contextual_constructors() {
    let root =
        temp_dir("facade_reexported_generic_alias_exposes_methods_and_contextual_constructors");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impls;
module types;
using root::facade;
using root::impls;

fun main() usize {
    let mut bag = facade::Bag[i32]::init();
    let contextual: facade::Bag[i32] = .init();
    bag.len() + contextual.len()
}
"#,
    );
    write(&root.join("facade.nia"), r#"pub using root::types::Bag;"#);
    write(
        &root.join("types.nia"),
        r#"
pub struct RawBag[T] {
    len: usize,
}

pub type Bag[T] = RawBag[T];
"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::types;

extend[T] types::RawBag[T] {
    pub fun init() types::RawBag[T] {
        types::RawBag[T] { len: 0usize }
    }

    pub fun len(&self) usize {
        self.len
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn const_generic_alias_associated_methods_keep_nominal_identity() {
    let root = temp_dir("const_generic_alias_associated_methods_keep_nominal_identity");
    write(
        &root.join("main.nia"),
        r#"
module facade;
module impls;
module types;
using root::facade;
using root::impls;

fun main() u64 {
    facade::One::hash(3) + facade::Two::hash(4)
}
"#,
    );
    write(
        &root.join("facade.nia"),
        r#"pub using root::types::{One, Two};"#,
    );
    write(
        &root.join("types.nia"),
        r#"
pub struct Sip[C: usize, D: usize] { value: u64 }
pub type One = Sip[1, 3];
pub type Two = Sip[2, 4];
"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::types;

extend types::One {
    pub fun hash(value: u64) u64 { value + 1 }
}

extend types::Two {
    pub fun hash(value: u64) u64 { value + 2 }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imports_generic_structural_extension_methods() {
    let root = temp_dir("imports_generic_structural_extension_methods");
    write(
        &root.join("main.nia"),
        r#"
module ptr;
using root::ptr;

extern fun read_readonly() &u8;

fun main(mut_ptr: &mut u8) i32 {
    let mut readonly_ptr = read_readonly();
    if mut_ptr.is_null() {
        return 1;
    }
    if readonly_ptr.is_null() {
        return 2;
    }
    0
}
"#,
    );
    write(
        &root.join("ptr.nia"),
        r#"
extend[T] &mut T {
    pub fun is_null(self) bool {
        self as usize == 0
    }
}

extend[T] &T {
    pub fun is_null(self) bool {
        self as usize == 0
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imported_enum_extension_method_function_pointer_uses_nominal_prefix() {
    let root = temp_dir("imported_enum_extension_method_function_pointer_uses_nominal_prefix");
    write(
        &root.join("main.nia"),
        r#"
module errors;
using root::errors;

fun main() i32 {
    let code: &fun(errors::Error) i32 = &errors::Error::code;
    code(errors::Error::Invalid)
}
"#,
    );
    write(
        &root.join("errors.nia"),
        r#"
pub enum Error: i32 {
    Invalid = 22,
    _,
}

extend Error {
    pub fun code(self) i32 {
        self as i32
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imported_extension_method_where_clause_constrains_candidates() {
    let root = temp_dir("imported_extension_method_where_clause_constrains_candidates");
    write(
        &root.join("main.nia"),
        r#"
module containers;
using root::containers;

fun main(boxed: containers::Box[bool]) i32 {
    boxed.tag()
}
"#,
    );
    write(
        &root.join("containers.nia"),
        r#"
pub trait Marker {}

extend i32 : Marker {}

pub struct Box[T] {
    value: T,
}

extend[T] Box[T]
where T: Marker {
    pub fun tag(& self) i32 {
        _ = self;
        1
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let unavailable = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("method `tag` is not available for `Box[bool]`")
        })
        .unwrap_or_else(|| panic!("{:?}", program.diagnostics));
    assert!(
        unavailable
            .diagnostic
            .primary_message()
            .is_some_and(|message| message.contains("requires `bool: Marker`")),
        "{unavailable:?}"
    );
    assert!(
        unavailable
            .diagnostic
            .related
            .iter()
            .any(|related| related.message.contains("the method is declared here")),
        "{unavailable:?}"
    );
}

#[test]
fn imported_extension_method_where_clause_allows_satisfied_candidates() {
    let root = temp_dir("imported_extension_method_where_clause_allows_satisfied_candidates");
    write(
        &root.join("main.nia"),
        r#"
module containers;
module impls;
using root::containers;
using root::impls;

fun need[T](value: T) i32
where T: containers::Marker
{
    value.mark()
}

fun main(value: i32) i32 {
    need[i32](value)
}
"#,
    );
    write(
        &root.join("containers.nia"),
        r#"
pub trait Marker {
    fun mark(self) i32;
}
"#,
    );
    write(
        &root.join("impls.nia"),
        r#"
using root::containers;

extend i32 : containers::Marker {
    fun mark(self) i32 {
        self
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn imports_generic_structural_extension_methods_through_public_reexport() {
    let root = temp_dir("imports_generic_structural_extension_methods_through_public_reexport");
    write(
        &root.join("main.nia"),
        r#"
module ptr;
module share;
using root::share;

extern fun read_readonly() &u8;

fun main(mut_ptr: &mut u8) i32 {
    let mut readonly_ptr = read_readonly();
    if mut_ptr.is_null() {
        return 1;
    }
    if readonly_ptr.is_null() {
        return 2;
    }
    0
}
"#,
    );
    write(&root.join("share.nia"), r#"pub using root::ptr;"#);
    write(
        &root.join("ptr.nia"),
        r#"
extend[T] &mut T {
    pub fun is_null(self) bool {
        self as usize == 0
    }
}

extend[T] &T {
    pub fun is_null(self) bool {
        self as usize == 0
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn lowers_imported_generic_structural_extension_instances_through_public_reexport() {
    let root = temp_dir("lowers_imported_generic_structural_extension_instances");
    write(
        &root.join("main.nia"),
        r#"
module ptr;
module share;
using root::share;

extern fun read_readonly() &u8;

fun main(mut_ptr: &mut u8) i32 {
    let mut readonly_ptr = read_readonly();
    if mut_ptr.is_null() {
        return 1;
    }
    if readonly_ptr.is_null() {
        return 2;
    }
    0
}
"#,
    );
    write(&root.join("share.nia"), r#"pub using root::ptr;"#);
    write(
        &root.join("ptr.nia"),
        r#"
extend[T] &mut T {
    pub fun is_null(self) bool {
        self as usize == 0
    }
}

extend[T] &T {
    pub fun is_null(self) bool {
        self as usize == 0
    }
}
"#,
    );

    let program = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);

    let instances = program
        .backend_lowering
        .program
        .modules
        .iter()
        .flat_map(|module| module.function_instances.iter())
        .collect::<Vec<_>>();
    assert_eq!(instances.len(), 2, "{instances:?}");
    for instance in instances {
        assert_eq!(instance.args.len(), 1, "{instance:?}");
        assert!(
            program.type_store.get(instance.args[0]).is_some(),
            "{instance:?}"
        );
    }
}

#[test]
fn imports_generic_structural_extension_methods_with_alias_targets() {
    let root = temp_dir("imports_generic_structural_extension_methods_with_alias_targets");
    write(
        &root.join("main.nia"),
        r#"
module ptr;
using root::ptr;

fun main(ptr: &u8) i32 {
    if ptr.alias_null() {
        return 1;
    }
    0
}
"#,
    );
    write(
        &root.join("ptr.nia"),
        r#"
type RawPtr[T] = &T;

extend[T] RawPtr[T] {
    pub fun alias_null(self) bool {
        self as usize == 0
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn does_not_import_private_extension_methods_through_a_private_module_import() {
    let root =
        temp_dir("does_not_import_private_extension_methods_through_a_private_module_import");
    write(
        &root.join("main.nia"),
        r#"
module point_ext;
module math;
module facade;
using root::math;
using root::facade;

fun main(p: math::Point) i32 {
    p.len2()
}
"#,
    );
    write(
        &root.join("math.nia"),
        r#"pub struct Point { x: i32, y: i32 }"#,
    );
    write(&root.join("facade.nia"), r#"using root::point_ext;"#);
    write(
        &root.join("point_ext.nia"),
        r#"
using root::math;

extend math::Point {
    fun len2(& self) i32 {
        4
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let missing_method = program
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.diagnostic.summary == "unknown method `len2`")
        .expect("unknown extension method diagnostic");
    assert!(
        missing_method
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("using")),
        "unknown method should explain its import requirement: {:?}",
        missing_method.diagnostic
    );
}

#[test]
fn public_module_reexports_scope_associated_extension_members() {
    let source = r#"
module math;
module ext;
module facade;
using root::math;
using root::facade;

fun main() usize {
    let marker = math::Marker::make();
    _ = marker;
    math::Marker::LIMIT
}
"#;
    let extension = r#"
using root::math;

extend math::Marker {
    pub fun make() math::Marker { .{} }
    pub const LIMIT: usize = 12usize;
}
"#;

    let private_root = temp_dir("private_reexport_hides_associated_extension_members");
    write(&private_root.join("main.nia"), source);
    write(&private_root.join("math.nia"), "pub struct Marker {}\n");
    write(&private_root.join("facade.nia"), "using root::ext;\n");
    write(&private_root.join("ext.nia"), extension);
    let private_program =
        check_program(private_root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        private_program.diagnostics.iter().any(|diagnostic| {
            diagnostic.diagnostic.summary == "unknown associated function `make`"
        }),
        "private imported-module using exposed an associated function: {:?}",
        private_program.diagnostics
    );
    assert!(
        private_program
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.diagnostic.summary.contains("LIMIT") }),
        "private imported-module using exposed an associated value: {:?}",
        private_program.diagnostics
    );

    let public_root = temp_dir("public_reexport_exposes_associated_extension_members");
    write(&public_root.join("main.nia"), source);
    write(&public_root.join("math.nia"), "pub struct Marker {}\n");
    write(&public_root.join("facade.nia"), "pub using root::ext;\n");
    write(&public_root.join("ext.nia"), extension);
    let public_program = check_program(public_root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&public_program.diagnostics);
}

#[test]
fn rejects_private_cross_module_items() {
    let root = temp_dir("rejects_private_cross_module_items");
    let source = r#"
module math;
using root::math;
fun take(p: math::Point) i32 {
    math::add(1, 2)
}
"#;
    write(&root.join("main.nia"), source);
    let math_source = r#"
struct Point { x: i32 }
fun add(a: i32, b: i32) i32 { a + b }
"#;
    write(&root.join("math.nia"), math_source);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let private_type = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("type `math::Point` is private")
        })
        .expect("private type diagnostic");
    let private_value = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("value `math::add` is private")
        })
        .expect("private value diagnostic");
    assert_eq!(
        private_type.diagnostic.primary_span().unwrap().start,
        source.find("Point").expect("Point source span")
    );
    assert_eq!(
        private_value.diagnostic.primary_span().unwrap().start,
        source.find("add").expect("add source span")
    );
    assert!(
        private_type.diagnostic.related.iter().any(|related| {
            related.message.contains("private type is declared")
                && related.span.start == math_source.find("struct Point").unwrap()
        }),
        "missing private type declaration evidence: {:?}",
        private_type.diagnostic
    );
    assert!(
        private_value.diagnostic.related.iter().any(|related| {
            related.message.contains("private value is declared")
                && related.span.start == math_source.find("fun add").unwrap()
        }),
        "missing private value declaration evidence: {:?}",
        private_value.diagnostic
    );
}

#[test]
fn reports_imported_value_used_as_type() {
    let root = temp_dir("reports_imported_value_used_as_type");
    let source = r#"module values;
using root::values::answer;

fun main(value: answer) () {
    _ = value;
}
"#;
    write(&root.join("main.nia"), source);
    write(&root.join("values.nia"), "pub const answer: i32 = 42;\n");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("value `answer` cannot be used as a type")
        })
        .unwrap_or_else(|| panic!("wrong namespace diagnostic: {:?}", program.diagnostics));
    assert_eq!(
        diagnostic.diagnostic.primary_span().unwrap().start,
        source.find("answer)").expect("type-use span")
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message.contains("imported value")),
        "missing imported value evidence: {:?}",
        diagnostic.diagnostic
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message.contains("using")),
        "missing using directive evidence: {:?}",
        diagnostic.diagnostic
    );
    assert!(
        diagnostic
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("import a type")),
        "missing namespace remediation: {:?}",
        diagnostic.diagnostic
    );
}

#[test]
fn reports_local_value_used_as_type() {
    let root = temp_dir("reports_local_value_used_as_type");
    let source = r#"const answer: i32 = 42;

fun main(value: answer) () {
    _ = value;
}
"#;
    write(&root.join("main.nia"), source);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("value `answer` cannot be used as a type")
        })
        .unwrap_or_else(|| panic!("wrong namespace diagnostic: {:?}", program.diagnostics));
    assert_eq!(
        diagnostic.diagnostic.primary_span().unwrap().start,
        source.find("answer)").expect("type-use span")
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message.contains("declared here")),
        "missing value declaration evidence: {:?}",
        diagnostic.diagnostic
    );
}

#[test]
fn reports_imported_type_used_as_value() {
    let root = temp_dir("reports_imported_type_used_as_value");
    let source = r#"module types;
using root::types::Point;

fun main() () {
    Point;
}
"#;
    write(&root.join("main.nia"), source);
    write(&root.join("types.nia"), "pub struct Point {}\n");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("type `Point` cannot be used as a value")
        })
        .unwrap_or_else(|| panic!("wrong namespace diagnostic: {:?}", program.diagnostics));
    assert_eq!(
        diagnostic.diagnostic.primary_span().unwrap().start,
        source.rfind("Point;").expect("value-use span")
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message.contains("imported type")),
        "missing imported type evidence: {:?}",
        diagnostic.diagnostic
    );
    assert!(
        diagnostic
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("value import")),
        "missing namespace remediation: {:?}",
        diagnostic.diagnostic
    );
}

#[test]
fn self_import_loads_child_module_by_stem_path() {
    let root = temp_dir("self_import_loads_child_module_by_stem_path");
    write(
        &root.join("main.nia"),
        r#"
module hash_map;
using root::hash_map;

fun main() i32 {
    hash_map::score()
}
"#,
    );
    write(
        &root.join("hash_map.nia"),
        r#"
module probe;
using self::probe;

pub fun score() i32 {
    probe::value()
}
"#,
    );
    std::fs::create_dir_all(root.join("hash_map")).expect("create child module dir");
    write(
        &root.join("hash_map/probe.nia"),
        r#"
pub(super) fun value() i32 {
    7
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn super_import_loads_sibling_under_parent_module_stem() {
    let root = temp_dir("super_import_loads_sibling_under_parent_module_stem");
    write(
        &root.join("main.nia"),
        r#"
module hash_map;
using root::hash_map;

fun main() i32 {
    hash_map::score()
}
"#,
    );
    write(
        &root.join("hash_map.nia"),
        r#"
module probe;
module iter;
using self::iter;

pub fun score() i32 {
    iter::score()
}
"#,
    );
    std::fs::create_dir_all(root.join("hash_map")).expect("create child module dir");
    write(
        &root.join("hash_map/iter.nia"),
        r#"
using super::probe;

pub(super) fun score() i32 {
    probe::value()
}
"#,
    );
    write(
        &root.join("hash_map/probe.nia"),
        r#"
pub(super) fun value() i32 {
    11
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn pub_super_items_are_hidden_outside_parent_subtree() {
    let root = temp_dir("pub_super_items_are_hidden_outside_parent_subtree");
    write(
        &root.join("main.nia"),
        r#"
module hash_map;
using root::hash_map::probe;

fun main() i32 {
    probe::value()
}
"#,
    );
    std::fs::create_dir_all(root.join("hash_map")).expect("create child module dir");
    write(&root.join("hash_map.nia"), "pub module probe;");
    write(
        &root.join("hash_map/probe.nia"),
        r#"
pub(super) fun value() i32 {
    13
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("restricted to its parent module and descendants")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn using_can_import_pub_super_items_visible_from_parent_subtree() {
    let root = temp_dir("using_can_import_pub_super_items_visible_from_parent_subtree");
    write(
        &root.join("main.nia"),
        r#"
module command;
using root::command;

fun main() i32 {
    command::score()
}
"#,
    );
    write(
        &root.join("command.nia"),
        r#"
module types;
pub module cli;
using self::cli;

pub fun score() i32 {
    cli::score()
}
"#,
    );
    std::fs::create_dir_all(root.join("command")).expect("create command dir");
    write(
        &root.join("command/types.nia"),
        r#"
pub(super) struct ElfHeader {
    value: i32,
}

pub(super) fun make_header() ElfHeader {
    ElfHeader { value: 42 }
}

pub(super) fun header_score(header: ElfHeader) i32 {
    header.value
}
"#,
    );
    write(
        &root.join("command/cli.nia"),
        r#"
using super::types::{ElfHeader, make_header, header_score};

pub(super) fun score() i32 {
    let header: ElfHeader = make_header();
    header_score(header)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_can_import_pub_package_items_inside_package() {
    let root = temp_dir("using_can_import_pub_package_items_inside_package");
    let dep_root = root.join("dep/root.nia");
    write(
        &root.join("main.nia"),
        r#"
using dep::api;

fun main() i32 {
    api::inside()
}
"#,
    );
    write(&dep_root, "pub module api; pub module types;");
    std::fs::create_dir_all(root.join("dep")).expect("create dep dir");
    write(
        &root.join("dep/types.nia"),
        r#"
pub(root) struct Token {
    value: i32,
}

pub(root) fun make_token() Token {
    Token { value: 31 }
}

pub(root) fun token_value(token: Token) i32 {
    token.value
}
"#,
    );
    write(
        &root.join("dep/api.nia"),
        r#"
using root::types::{Token, make_token, token_value};

pub fun inside() i32 {
    let token: Token = make_token();
    token_value(token)
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn using_super_after_first_segment_reports_specific_diagnostic() {
    let root = temp_dir("using_super_after_first_segment_reports_specific_diagnostic");
    write(
        &root.join("main.nia"),
        r#"
module command;
module output;
using root::command::cli;

fun main() () {}
"#,
    );
    write(&root.join("output.nia"), "pub fun write() () {}");
    write(&root.join("command.nia"), "pub module cli;");
    std::fs::create_dir_all(root.join("command")).expect("create command dir");
    write(
        &root.join("command/cli.nia"),
        r#"
using super::super::output;

pub fun run() () {}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("`super` can only be used as the first path segment")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn failed_explicit_using_suppresses_dependent_name_cascades() {
    let root = temp_dir("failed_explicit_using_suppresses_dependent_name_cascades");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api::{MissingType, missing_value};

fun main() () {
    let value: MissingType = missing_value();
    _ = value;
}
"#,
    );
    write(&root.join("api.nia"), "");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("could not be resolved")),
        "{:?}",
        program.diagnostics
    );
    assert!(
        !program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("unknown type `MissingType`")),
        "{:?}",
        program.diagnostics
    );
    assert!(
        !program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary == "name is unresolved"),
        "{:?}",
        program.diagnostics
    );
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary == "type `MissingType` is unavailable"),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn failed_using_call_reports_call_and_import_evidence() {
    let root = temp_dir("failed_using_call_reports_call_and_import_evidence");
    let source = r#"using root::api::missing_value;

fun main() i32 {
    missing_value()
}
"#;
    write(&root.join("main.nia"), source);
    write(&root.join("api.nia"), "");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("unavailable because its `using` directive did not find it")
        })
        .expect("failed using call diagnostic");
    let call_start = source.find("missing_value()").expect("call span");
    assert!(
        diagnostic.diagnostic.labels.iter().any(|label| {
            label.span == Span::new(call_start, call_start + "missing_value".len())
        })
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message == "the imported name is selected here")
    );
    assert!(
        diagnostic
            .diagnostic
            .related
            .iter()
            .any(|related| related.message == "the `using` directive is here")
    );
    assert!(
        diagnostic
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("check the imported module path"))
    );
    let cause = diagnostic
        .diagnostic
        .cause
        .as_ref()
        .expect("failed import use should retain its emitted root identity");
    let root = program
        .diagnostics
        .iter()
        .find(|candidate| {
            candidate.path.as_str() == cause.source_path
                && candidate.diagnostic.code.as_str() == cause.code
                && candidate.diagnostic.primary_span() == Some(cause.span)
        })
        .expect("failed import root diagnostic");
    assert_eq!(root.diagnostic.primary_span(), Some(cause.span));
    assert_ne!(root.diagnostic.summary, diagnostic.diagnostic.summary);
}

#[test]
fn failed_using_assignment_reports_import_evidence() {
    let root = temp_dir("failed_using_assignment_reports_import_evidence");
    let source = r#"using root::api::missing_value;

fun main() () {
    missing_value = 1;
}
"#;
    write(&root.join("main.nia"), source);
    write(&root.join("api.nia"), "");

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("unavailable because its `using` directive did not find it")
        }),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn pub_package_extension_methods_are_visible_only_inside_package() {
    let root = temp_dir("pub_package_extension_methods_are_visible_only_inside_package");
    let dep_root = root.join("dep/root.nia");
    write(
        &root.join("main.nia"),
        r#"
using dep::api;

fun main() i32 {
    api::inside()
}
"#,
    );
    write(&dep_root, "pub module api; pub module model;");
    std::fs::create_dir_all(root.join("dep")).expect("create dep dir");
    write(
        &root.join("dep/model.nia"),
        r#"
pub struct Value {
    data: i32,
}

extend Value {
    pub fun init(data: i32) Value {
        Self { data }
    }

    pub(root) fun package_score(&self) i32 {
        self.data + 1
    }
}
"#,
    );
    write(
        &root.join("dep/api.nia"),
        r#"
using root::model;

pub fun inside() i32 {
    model::Value::init(41).package_score()
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    assert_no_error_diagnostics(&program.diagnostics);

    write(
        &root.join("main.nia"),
        r#"
using dep::model;

fun main() i32 {
    model::Value::init(41).package_score()
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    let inaccessible_method = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic.diagnostic.summary
                == "method `package_score` is restricted to its module tree"
        })
        .expect("package-restricted extension method diagnostic");
    assert!(
        inaccessible_method
            .diagnostic
            .related
            .iter()
            .any(|related| related
                .source_path
                .as_deref()
                .is_some_and(|path| path.ends_with("dep/model.nia")
                    && related.message.contains("restricted method is declared"))),
        "missing extension method declaration evidence: {:?}",
        inaccessible_method.diagnostic
    );
}

#[test]
fn pub_package_trait_witnesses_are_visible_inside_package() {
    let root = temp_dir("pub_package_trait_witnesses_are_visible_inside_package");
    let dep_root = root.join("dep/root.nia");
    write(
        &root.join("main.nia"),
        r#"
using dep::api;

fun main() i32 {
    api::inside()
}
"#,
    );
    write(&dep_root, "pub module api; pub module model;");
    std::fs::create_dir_all(root.join("dep")).expect("create dep dir");
    write(
        &root.join("dep/model.nia"),
        r#"
pub struct Value { data: i32 }

pub(root) trait PackageTag {
    fun tag(&self) i32;
}

extend Value : PackageTag {
    fun tag(&self) i32 { self.data + 1 }
}
"#,
    );
    write(
        &root.join("dep/api.nia"),
        r#"
using root::model;

pub fun inside() i32 {
    let value = model::Value { data: 41 };
    value.tag()
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    assert_no_error_diagnostics(&program.diagnostics);

    write(
        &root.join("main.nia"),
        r#"
using dep::model;

fun main() i32 {
    let value = model::Value { data: 41 };
    value.tag()
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    assert!(
        program.diagnostics.iter().any(|diagnostic| {
            diagnostic.diagnostic.summary.contains("unknown method")
                || diagnostic.diagnostic.summary.contains("trait bound")
        }),
        "package-private trait witness must not be visible outside package: {:?}",
        program.diagnostics
    );
}

#[test]
fn pub_package_extension_associated_values_are_visible_only_inside_package() {
    let root = temp_dir("pub_package_extension_associated_values_are_visible_only_inside_package");
    let dep_root = root.join("dep/root.nia");
    write(
        &root.join("main.nia"),
        r#"
using dep::api;

fun main() usize {
    api::inside()
}
"#,
    );
    write(&dep_root, "pub module api; pub module model;");
    std::fs::create_dir_all(root.join("dep")).expect("create dep dir");
    write(
        &root.join("dep/model.nia"),
        r#"
pub struct Marker {}

extend Marker {
    pub(root) const LIMIT: usize = 123usize;
}
"#,
    );
    write(
        &root.join("dep/api.nia"),
        r#"
using root::model;

pub fun inside() usize {
    model::Marker::LIMIT
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    assert_no_error_diagnostics(&program.diagnostics);

    write(
        &root.join("main.nia"),
        r#"
using dep::model;

fun main() usize {
    model::Marker::LIMIT
}
"#,
    );
    let mut module_map = ModuleMap::new();
    module_map
        .insert("dep", SourcePath::new(dep_root.to_string_lossy()))
        .expect("insert module map entry");
    let program = check_program_with_map(
        root.join("main.nia").to_string_lossy().into_owned(),
        module_map,
    );
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("associated value `LIMIT` is restricted to its module tree")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn omitted_const_associated_calls_use_external_struct_result_types() {
    let root = temp_dir("omitted_const_associated_calls_use_external_struct_result_types");
    write(
        &root.join("main.nia"),
        r#"
module model;
using root::model;

const fun make() model::Value {
    .init(42)
}

fun main() i32 {
    make().0
}
"#,
    );
    write(
        &root.join("model.nia"),
        r#"
pub struct Value(i32)

extend Value {
    pub(root) const fun init(value: i32) Value {
        Value(value)
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
}

#[test]
fn omitted_const_cross_module_function_aggregate_argument_is_typed() {
    let root = temp_dir("omitted_const_cross_module_function_aggregate_argument_is_typed");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

const fun make() i32 {
    api::take(.{ value: 41 })
}

const fun make_generic() i32 {
    api::take_generic[i32](.{ value: 42 })
}

const fun make_inferred_generic() i32 {
    api::take_generic(.{ value: 43 })
}

const result: i32 = make();
const generic_result: i32 = make_generic();
const inferred_generic_result: i32 = make_inferred_generic();

fun main() i32 { result + generic_result + inferred_generic_result - 126 }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub struct Value { value: i32 }

pub const fun take(value: Value) i32 {
    value.value
}

pub struct GenericValue[T] { value: T }

pub const fun take_generic[T](value: GenericValue[T]) T {
    value.value
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn omitted_const_cross_module_method_aggregate_argument_is_typed() {
    let root = temp_dir("omitted_const_cross_module_method_aggregate_argument_is_typed");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

const fun make() i32 {
    let receiver: api::Value = .{ value: 1 };
    receiver.take(.{ value: 41 })
}

const result: i32 = make();

fun main() i32 { result }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub struct Value { value: i32 }

extend Value {
    pub const fun take(self, other: Value) i32 {
        other.value
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn omitted_const_cross_module_generic_method_aggregate_argument_is_typed() {
    let root = temp_dir("omitted_const_cross_module_generic_method_aggregate_argument_is_typed");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

const fun make() i32 {
    let receiver: api::Box[i32] = .{ value: 1 };
    receiver.take(.{ value: 41 })
}

const result: i32 = make();

fun main() i32 { result }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub struct Box[T] { value: T }

extend[T] Box[T] {
    pub const fun take(self, other: Box[T]) i32 {
        41
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn const_lowering_substitutes_cross_module_generic_method_return_fields() {
    let root = temp_dir("const_lowering_substitutes_cross_module_generic_method_return_fields");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

const fun read(value: i32) i32 {
    let receiver: api::Box[i32] = .{ value: value };
    receiver.make(41).value
}

const result: i32 = read(1);

fun main() i32 { result }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub struct Box[T] { value: T }

extend[T] Box[T] {
    pub const fun make(self, value: T) Box[T] {
        Box[T] { value: value }
    }
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn const_lowering_propagates_explicit_cross_module_const_generic_arguments() {
    let root = temp_dir("const_lowering_propagates_explicit_cross_module_const_generic_arguments");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

const fun read() i32 {
    api::take[3](.{ values: [1, 2, 3] })
}

const result: i32 = read();

fun main() i32 { result }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub struct Buffer[N: usize] { values: [i32; N] }

pub const fun take[N: usize](value: Buffer[N]) i32 {
    value.values[2]
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn omitted_const_cross_module_aggregate_combinations_are_typed() {
    let root = temp_dir("omitted_const_cross_module_aggregate_combinations_are_typed");
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

const fun result() i32 {
    api::take_point(.{ value: 1 })
        + api::take_union(.{ point: .{ value: 2 } })
        + api::take_tuple((.{ value: 3 }, [4, 5]))
        + api::take_event(.Data { point: .{ value: 4 } })
}

const value: i32 = result();

fun main() i32 { value }
"#,
    );
    write(
        &root.join("api.nia"),
        r#"
pub struct Point { value: i32 }
pub union Slot { point: Point, bytes: [u8; 4] }
pub enum Event { Data { point: Point } }

pub const fun take_point(value: Point) i32 { value.value }
pub const fun take_union(value: Slot) i32 { 2 }
pub const fun take_tuple(value: (Point, [i32; 2])) i32 { value.0.value }
pub const fun take_event(value: Event) i32 { 4 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn missing_child_module_reports_the_declaration_once() {
    let root = temp_dir("missing_child_module_reports_the_declaration_once");
    let source = "module child;\nusing child::helper;\n\nfun main() i32 {\n    helper()\n}\n";
    write(&root.join("main.nia"), source);

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let load = program
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.diagnostic.code.as_str() == "E0102")
        .collect::<Vec<_>>();
    let [load] = load.as_slice() else {
        panic!("expected one load error: {:?}", program.diagnostics);
    };
    assert!(load.path.as_str().ends_with("main.nia"), "{load:?}");
    assert_eq!(
        load.diagnostic.primary_span(),
        Some(nia_span::Span::new(0, "module child;".len()))
    );
    assert!(
        load.diagnostic
            .help
            .iter()
            .any(|help| help.contains("remove the `module child;` declaration")),
        "{load:?}"
    );
    assert!(
        program
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.diagnostic.category()
                == nia_diagnostic::DiagnosticCategory::User
                && !diagnostic
                    .diagnostic
                    .summary
                    .contains("could not be resolved")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn creating_a_missing_child_module_matches_a_clean_check() {
    let main = "module child;\nusing child::helper;\n\nfun main() i32 {\n    helper()\n}\n";
    let child = "pub fun helper() i32 { 1 }\n";
    let driver = test_driver();
    driver.set_source("main.nia", main).expect("main source");
    let missing = driver.analyze_all_modules(crate::CheckRequest::new("main.nia"));
    assert!(
        missing
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.code.as_str() == "E0102"),
        "{:?}",
        missing.diagnostics
    );

    driver.set_source("child.nia", child).expect("child source");
    let incremental = driver.analyze_all_modules(crate::CheckRequest::new("main.nia"));
    let clean_driver = test_driver();
    clean_driver
        .set_source("main.nia", main)
        .expect("clean main");
    clean_driver
        .set_source("child.nia", child)
        .expect("clean child");
    let clean = clean_driver.analyze_all_modules(crate::CheckRequest::new("main.nia"));

    assert!(clean.diagnostics.is_empty(), "{:?}", clean.diagnostics);
    assert_eq!(incremental.diagnostics, clean.diagnostics);
}

#[test]
fn changing_a_facade_import_matches_a_clean_check() {
    let install = |driver: &crate::Driver| {
        for (path, text) in [
            (
                "root.nia",
                "module geometry; module text; pub module api; module consumer;",
            ),
            ("geometry.nia", "pub struct Point { x: i32, y: i32 }"),
            (
                "text.nia",
                "extend [char] { pub fun countOf(&self, target: char) usize { let mut n: usize = 0; for &ch in self { if ch == target { n += 1; } } n } }",
            ),
            (
                "api.nia",
                "using root::geometry; using root::text; pub using geometry::Point; pub using text;",
            ),
        ] {
            driver.set_source(path, text).expect("module source");
        }
    };
    let driver = test_driver();
    install(&driver);
    for import in ["root::api", "root::api::Point", "root::api"] {
        let source = format!("using {import};\nfun letters() usize {{ \"banana\".countOf('a') }}");
        let check = |driver: &crate::Driver| {
            driver
                .set_source("consumer.nia", source.clone())
                .expect("consumer source");
            driver
                .analyze_all_modules(crate::CheckRequest::new("root.nia"))
                .diagnostics
        };
        let clean = test_driver();
        install(&clean);
        let expected = check(&clean);
        assert!(
            expected
                .iter()
                .all(|d| d.diagnostic.category() == nia_diagnostic::DiagnosticCategory::User),
            "{expected:?}"
        );
        assert_eq!(check(&driver), expected, "{import}");
    }
}

#[test]
fn slice_access_keeps_ordering_provider_out_of_compiler_work() {
    let root = temp_dir("slice_import_spelling_keeps_unneeded_ordering_out_of_compiler_work");
    let broad_path = root.join("broad.nia");
    let aliased_path = root.join("aliased.nia");
    write(
        &broad_path,
        "using std::slice;\nfun main(values: &[i32]) ?&i32 { values.first() }\n",
    );
    write(
        &aliased_path,
        "using std::slice as slices;\nfun main(values: &[i32]) ?&i32 { values.first() }\n",
    );

    let broad = codegen_program(broad_path.to_string_lossy().into_owned());
    let aliased = codegen_program(aliased_path.to_string_lossy().into_owned());
    assert_no_error_diagnostics(&broad.diagnostics);
    assert_no_error_diagnostics(&aliased.diagnostics);
    let broad_work = toolchain_compiler_work(&broad);
    let aliased_work = toolchain_compiler_work(&aliased);
    assert_eq!(
        broad_work, aliased_work,
        "renaming a module import must not change compiler work for the same extension call"
    );
    let ordering_node = broad
        .graph
        .modules()
        .find(|module| module.path.identity().normalized_path() == "toolchain:/std/slice/order.nia")
        .expect("ordering module should be discoverable in the import graph");
    assert!(!ordering_node.semantic_selected, "{ordering_node:?}");
    assert!(!ordering_node.process_used_paths, "{ordering_node:?}");
    assert!(
        broad_work
            .0
            .iter()
            .any(|path| path == "toolchain:/std/slice.nia"),
        "slice access must select slice semantic work: {broad_work:#?}"
    );
    assert!(
        broad_work
            .1
            .iter()
            .any(|path| path == "toolchain:/std/slice.nia"),
        "slice access must check slice body: {broad_work:#?}"
    );
    assert!(
        broad_work
            .2
            .iter()
            .any(|path| path == "toolchain:/std/slice.nia"),
        "slice access must lower slice backend: {broad_work:#?}"
    );
    for (phase, modules) in [
        ("semantic", &broad_work.0),
        ("body", &broad_work.1),
        ("backend", &broad_work.2),
    ] {
        assert!(
            !modules
                .iter()
                .any(|path| path == "toolchain:/std/slice/order.nia"),
            "slice access selected ordering {phase} work: {broad_work:#?}"
        );
    }
}

#[test]
fn slice_sorting_demand_activates_ordering_provider_compiler_work() {
    let root = temp_dir("slice_sorting_demand_activates_ordering_provider_compiler_work");
    let broad_path = root.join("broad.nia");
    let aliased_path = root.join("aliased.nia");
    write(
        &broad_path,
        "using std::slice;\nfun main(values: &mut [i32]) () { values.sort(); }\n",
    );
    write(
        &aliased_path,
        "using std::slice as slices;\nfun main(values: &mut [i32]) () { values.sort(); }\n",
    );
    let broad = codegen_program(broad_path.to_string_lossy().into_owned());
    let aliased = codegen_program(aliased_path.to_string_lossy().into_owned());
    assert_no_error_diagnostics(&broad.diagnostics);
    assert_no_error_diagnostics(&aliased.diagnostics);
    let broad_work = toolchain_compiler_work(&broad);
    let aliased_work = toolchain_compiler_work(&aliased);
    assert_eq!(
        broad_work, aliased_work,
        "renaming a module import must not change compiler work for a sorting demand"
    );
    for (phase, modules) in [
        ("semantic", &broad_work.0),
        ("body", &broad_work.1),
        ("backend", &broad_work.2),
    ] {
        assert!(
            modules
                .iter()
                .any(|path| path == "toolchain:/std/slice/order.nia"),
            "sorting demand must activate ordering {phase} work: {broad_work:#?}"
        );
    }
}

/// Reports the unknown-method diagnostics of checking `main.nia` in `root`.
fn unknown_methods(root: &Path) -> Vec<String> {
    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    program
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.clone())
        .filter(|summary| summary.starts_with("unknown method"))
        .collect()
}

#[test]
fn private_using_of_a_child_does_not_publish_its_extensions() {
    // `facade` declares a child and imports it privately. Importing the
    // facade, or a type through it, never reaches the child's methods; only
    // `pub using` publishes them, and then both forms of import see them.
    let root = temp_dir("private_using_of_a_child_does_not_publish_its_extensions");
    let facade = |publication: &str| {
        format!(
            "module point_ext;\n{publication} root::facade::point_ext;\npub using root::math::Point;\n"
        )
    };
    write(
        &root.join("math.nia"),
        "pub struct Point { x: i32, y: i32 }",
    );
    write(
        &root.join("facade/point_ext.nia"),
        r#"
using root::math;

extend math::Point {
    pub fun len2(&self) i32 { 4 }
}
"#,
    );
    for main in [
        "module math;\nmodule facade;\nusing root::facade;\n\nfun main(p: facade::Point) i32 { p.len2() }\n",
        "module math;\nmodule facade;\nusing root::facade::Point;\n\nfun main(p: Point) i32 { p.len2() }\n",
    ] {
        write(&root.join("main.nia"), main);
        write(&root.join("facade.nia"), &facade("using"));
        assert_eq!(
            unknown_methods(&root),
            vec!["unknown method `len2`".to_string()],
            "{main}"
        );
        write(&root.join("facade.nia"), &facade("pub using"));
        assert_eq!(unknown_methods(&root), Vec::<String>::new(), "{main}");
    }
}

#[test]
fn an_unrelated_import_does_not_publish_a_provider() {
    // `equals` is declared by `std::slice`. `std::builtin` declares the
    // traits `std::slice` implements but does not publish it, so importing
    // `std::builtin` does not make `equals` visible; importing `std::slice`
    // does.
    let root = temp_dir("an_unrelated_import_does_not_publish_a_provider");
    let source = |imports: &str| {
        format!(
            "{imports}\nfun main() bool {{\n    let text = b\"nia\";\n    text.equals(b\"nia\")\n}}\n"
        )
    };
    write(&root.join("main.nia"), &source("using std::builtin;"));
    assert_eq!(
        unknown_methods(&root),
        vec!["unknown method `equals`".to_string()]
    );

    write(
        &root.join("main.nia"),
        &source("using std::builtin;\nusing std::slice;"),
    );
    assert_eq!(unknown_methods(&root), Vec::<String>::new());
}
