use super::*;
use nia_toolchain::RuntimeExport;

#[test]
fn windows_startup_loads_separate_entry_and_native_support_only_when_selected() {
    let root = temp_dir("windows_startup_module_boundaries");
    let main = root.join("main.nia");
    write(
        &main,
        "using std::process; pub fun main(init: process::Init) process::ExitCode!() { _ = init; !() }",
    );
    for (target_name, startup_module, builtin_module) in [
        (
            "x86_64-pc-windows-msvc",
            "lib/runtime/start/freestanding/windows/x86_64.nia",
            "lib/runtime/builtins/windows/x86_64.nia",
        ),
        (
            "aarch64-pc-windows-msvc",
            "lib/runtime/start/freestanding/windows/aarch64.nia",
            "lib/runtime/builtins/windows/aarch64.nia",
        ),
    ] {
        let target = TargetConfig::parse(target_name).unwrap();
        let load = |runtime| {
            load_program_request(
                LoadRequest::new(main.to_string_lossy().into_owned())
                    .with_target(target)
                    .with_runtime(runtime)
                    .with_toolchain_layout(test_toolchain_layout()),
            )
            .expect("Windows program load")
        };
        let program = load(
            RuntimeSpec::freestanding(&test_toolchain_layout(), &target)
                .expect("Windows freestanding startup"),
        );
        assert_no_error_diagnostics(&program);
        for module in [
            "lib/runtime/main.nia",
            startup_module,
            "lib/runtime/start/freestanding/windows/startup.nia",
            "lib/runtime/start/freestanding/windows/arguments.nia",
            builtin_module,
        ] {
            assert_module_loaded(&program, module);
        }
        assert_module_not_loaded(&program, "lib/runtime/start/freestanding/linux/x86_64.nia");
        assert_module_not_loaded(&program, "lib/std/os/macos/bindings.nia");

        let bare = load(RuntimeSpec::Bare);
        assert_no_error_diagnostics(&bare);
        assert!(
            bare.modules
                .iter()
                .all(|module| !module.path.as_str().contains("lib/runtime/"))
        );
    }
}

#[test]
fn darwin_startup_selects_main_entry_and_libsystem_runtime_modules() {
    let root = temp_dir("darwin_startup_module_boundaries");
    let main = root.join("main.nia");
    write(
        &main,
        "using std::process; pub fun main(init: process::Init) process::ExitCode!() { _ = init; !() }",
    );
    let target = TargetConfig::parse("aarch64-apple-macos").unwrap();
    let runtime = RuntimeSpec::freestanding(&test_toolchain_layout(), &target)
        .expect("Darwin freestanding startup");
    let source = runtime.source().expect("source runtime");
    assert_eq!(source.entry_point().definition_name(), "main");
    assert_eq!(source.entry_point().linker_symbol(), "_main");
    assert_eq!(
        source.required_exports(),
        [
            RuntimeExport::new(
                "toolchain:/runtime/start/freestanding/macos/startup.nia",
                "niaDarwinStart",
            ),
            RuntimeExport::new("toolchain:/runtime/builtins/trap.nia", "__nia_trap"),
        ]
    );

    let program = load_program_request(
        LoadRequest::new(main.to_string_lossy().into_owned())
            .with_target(target)
            .with_runtime(runtime)
            .with_toolchain_layout(test_toolchain_layout()),
    )
    .expect("Darwin program load");
    assert_no_error_diagnostics(&program);
    for module in [
        "lib/runtime/main.nia",
        "lib/runtime/start/freestanding/macos/aarch64.nia",
        "lib/runtime/start/freestanding/macos/startup.nia",
        "lib/std/os.nia",
        "lib/std/os/macos.nia",
    ] {
        assert_module_loaded(&program, module);
    }
    assert_module_not_loaded(&program, "lib/runtime/start/freestanding/linux/aarch64.nia");
}

fn host_freestanding_start_module() -> &'static str {
    let platform = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let architecture = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        "x86_64"
    };
    match (platform, architecture) {
        ("windows", "aarch64") => "lib/runtime/start/freestanding/windows/aarch64.nia",
        ("windows", _) => "lib/runtime/start/freestanding/windows/x86_64.nia",
        ("macos", "aarch64") => "lib/runtime/start/freestanding/macos/aarch64.nia",
        ("macos", _) => "lib/runtime/start/freestanding/macos/x86_64.nia",
        ("linux", "aarch64") => "lib/runtime/start/freestanding/linux/aarch64.nia",
        ("linux", "x86") => "lib/runtime/start/freestanding/linux/x86.nia",
        _ => "lib/runtime/start/freestanding/linux/x86_64.nia",
    }
}

#[test]
fn query_loader_injects_freestanding_entry_runtime_through_runtime_start() {
    let root = temp_dir("query_loader_injects_freestanding_entry_runtime_through_runtime_start");
    let main_path = root.join("main.nia");
    write(
        &main_path,
        "using std::process; pub fun main(init: process::Init) process::ExitCode!() { _ = init; !() }",
    );

    let program = load_program_with_map_and_runtime(
        main_path.to_string_lossy().into_owned(),
        ModuleMap::default(),
        test_freestanding_runtime(),
    );

    assert_no_error_diagnostics(&program);
    assert_eq!(program.runtime, test_freestanding_runtime());
    assert!(
        program
            .modules
            .iter()
            .any(|module| module.path.as_str().ends_with("lib/runtime/start.nia")),
        "{:?}",
        program
            .modules
            .iter()
            .map(|module| module.path.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        program.modules.iter().any(|module| module
            .path
            .as_str()
            .ends_with(host_freestanding_start_module())),
        "{:?}",
        program
            .modules
            .iter()
            .map(|module| module.path.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        program
            .graph
            .modules()
            .any(|module| module.path.as_str().ends_with("lib/runtime/start.nia"))
    );
    let runtime_root = program
        .graph
        .runtime_package_root()
        .expect("runtime package root");
    let runtime = program
        .graph
        .get(runtime_root)
        .expect("runtime package root module");
    let start_declaration = runtime
        .declarations
        .iter()
        .find(|declaration| declaration.name == sym("start"))
        .expect("injected runtime start declaration");
    assert_eq!(
        start_declaration.visibility,
        nia_imports::Visibility::PublicRoot
    );
}

#[test]
fn query_loader_loads_std_package_root_children_on_demand() {
    let root = temp_dir("query_loader_loads_std_package_root_children_on_demand");
    let main_path = root.join("main.nia");
    write(
        &main_path,
        "using std::process; pub fun main(init: process::Init) process::ExitCode!() { _ = init; !() }",
    );

    let program = load_program_with_map_and_runtime(
        main_path.to_string_lossy().into_owned(),
        ModuleMap::default(),
        test_freestanding_runtime(),
    );

    assert_no_error_diagnostics(&program);
    assert!(!program.graph.package_facade_active(&sym("std")));
    let process = module_by_suffix(&program, "lib/std/process.nia");
    assert!(
        !process.process_used_paths,
        "process facade should stay shallow while selected exports load their source modules: {process:?}"
    );
    assert!(
        process
            .declarations
            .iter()
            .any(|declaration| declaration.name == sym("types")),
        "process should record the selected types child: {process:?}"
    );
    let process_types = module_by_suffix(&program, "lib/std/process/types.nia");
    assert!(process_types.process_used_paths);
    assert_module_loaded(&program, "lib/std/process/types.nia");
    assert_module_not_loaded(&program, "lib/std/process/command.nia");
    assert_module_loaded(&program, host_freestanding_start_module());
    assert_module_not_loaded(&program, "lib/std/build/core.nia");
    // The runtime's trap reporter claims its report through std::trap, whose
    // claim uses atomic operations. Declared imports are part of loading even
    // before executable reachability selects the reporter body; the selected
    // export loads only its own child, and unrelated std children stay lazy.
    assert_module_loaded(&program, "lib/std/trap/report.nia");
    assert_module_loaded(&program, "lib/std/atomic.nia");
    assert_module_not_loaded(&program, "lib/std/trap/stop.nia");
    assert_module_not_loaded(&program, "lib/std/io/debug_output.nia");
}

#[test]
fn query_loader_selects_i686_freestanding_start_and_syscall_facades() {
    let root = temp_dir("query_loader_selects_i686_freestanding_start_and_syscall_facades");
    let main_path = root.join("main.nia");
    write(
        &main_path,
        "using std::process; pub fun main(init: process::Init) process::ExitCode!() { _ = init; !() }",
    );

    let target = nia_target::TargetConfig::parse("x86-unknown-linux").unwrap();
    let runtime = RuntimeSpec::freestanding(&test_toolchain_layout(), &target)
        .expect("i686 freestanding runtime");
    let program = load_program_request(
        LoadRequest::new(main_path.to_string_lossy().into_owned())
            .with_target(target)
            .with_runtime(runtime)
            .with_toolchain_layout(test_toolchain_layout()),
    )
    .expect("i686 freestanding program load must succeed");

    assert_no_error_diagnostics(&program);
    assert_module_loaded(&program, "lib/runtime/start/freestanding/linux/x86.nia");
    assert_module_loaded(&program, "lib/std/os/linux/x86/syscall.nia");
    assert_module_not_loaded(&program, "lib/runtime/start/freestanding/linux/x86_64.nia");
    assert_module_not_loaded(&program, "lib/std/os/linux/x86_64/syscall.nia");
}

#[test]
fn query_loader_rejects_runtime_selected_for_a_different_target() {
    let root = temp_dir("query_loader_rejects_mismatched_runtime_target");
    let main_path = root.join("main.nia");
    write(&main_path, "fun main() i32 { 0 }");
    let runtime_target = TargetConfig::parse("x86_64-unknown-linux").unwrap();
    let runtime = RuntimeSpec::freestanding(&test_toolchain_layout(), &runtime_target)
        .expect("host freestanding runtime");
    let request_target = TargetConfig::parse("x86-unknown-linux").unwrap();

    let error = load_program_request(
        LoadRequest::new(main_path.to_string_lossy().into_owned())
            .with_target(request_target)
            .with_runtime(runtime)
            .with_toolchain_layout(test_toolchain_layout()),
    )
    .expect_err("mismatched runtime target must be rejected");

    assert!(
        error.to_string().contains("runtime target"),
        "unexpected query error: {error}"
    );
}
