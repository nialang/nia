// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    io::Read,
    process::{Command, Stdio},
};

#[cfg(target_os = "linux")]
use std::{os::fd::FromRawFd, thread};

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[test]
fn formatter_checks_and_writes_directory_sources() {
    let root = temp_dir("formatter_directory");
    let file = root.join("src/main.nia");
    let broken = root.join("broken.nia");
    let ignored = root.join("notes.txt");
    let original = "fun main() i32 { 1+2 }\n";
    let formatted = "fun main() i32 { 1 + 2 }\n";
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(&file, original).unwrap();
    std::fs::write(&ignored, "plain text").unwrap();
    let run = |args: &[&str], path: &std::path::Path| {
        support::nia_command()
            .arg("fmt")
            .args(args)
            .arg(path)
            .output_timeout_for_compiler("format sources")
    };

    let print = run(&[], &file);
    assert!(print.status.success());
    assert_eq!(print.stdout, formatted.as_bytes());
    let check = run(&["--check"], &root);
    assert_eq!(check.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&check.stdout).contains("main.nia"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);

    std::fs::write(&broken, "fun {").unwrap();
    let write = run(&["--write"], &root);
    assert_eq!(write.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    std::fs::remove_file(&broken).unwrap();

    let write = run(&["--write"], &root);
    assert!(write.status.success(), "{:?}", write);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), formatted);
    assert_eq!(std::fs::read_to_string(ignored).unwrap(), "plain text");
    assert!(run(&["--check"], &root).status.success());
}

fn assert_source_error_json(stderr: &str, code: &str, source: &std::path::Path) {
    let source = source.canonicalize().expect("canonical source path");
    let report: serde_json::Value = serde_json::from_str(stderr).expect("one complete JSON report");
    let diagnostics = report["diagnostics"]
        .as_array()
        .expect("diagnostic entries");
    let errors = diagnostics
        .iter()
        .filter(|item| item["severity"] == "error")
        .count();
    assert_eq!(report["summary"]["errors"], errors, "{stderr}");
    assert!(
        diagnostics.iter().any(|item| {
            item["code"] == code
                && item["category"] == "user"
                && item["kind"] == "root"
                && item["path"]
                    .as_str()
                    .and_then(|path| std::path::Path::new(path).canonicalize().ok())
                    .is_some_and(|path| path == source)
                && item["summary"]
                    .as_str()
                    .is_some_and(|summary| !summary.is_empty())
                && item["labels"].as_array().is_some_and(|labels| {
                    labels.iter().any(|label| {
                        label["style"] == "primary"
                            && label["source"] == "source"
                            && label["start"]
                                .as_u64()
                                .zip(label["end"].as_u64())
                                .is_some_and(|(start, end)| start <= end)
                    })
                })
        }),
        "{stderr}"
    );
}

#[test]
fn dependency_errors_preserve_identity_across_command_formats() {
    let root = temp_dir("dependency_error_formats");
    // `build.nia` and `src/main.nia` each root a tree, so each one's `dep`
    // sits beside it.
    let dependency = root.join("src/dep.nia");
    let build_dependency = root.join("dep.nia");
    let main = root.join("src/main.nia");
    std::fs::create_dir(root.join("src")).expect("source directory");
    std::fs::write(&dependency, "pub fun value() i32 { missing }\n").expect("invalid dependency");
    std::fs::copy(&dependency, &build_dependency).expect("build script dependency");
    std::fs::write(&main, "module dep; pub fun main() i32 { dep::value() }\n")
        .expect("entry source");
    std::fs::write(
        root.join("build.nia"),
        r#"
using std::build;
module dep;
using self::dep;
pub fun build(b: &mut build::Build) build::Error!() {
    _ = b;
    _ = self::dep::value();
    !()
}
"#,
    )
    .expect("build script");
    for args in [
        vec!["check"],
        vec!["emit", "--checked"],
        vec!["emit", "--llvm"],
        vec!["emit", "--obj"],
        vec!["build"],
        vec!["build", "--list"],
    ] {
        for format in ["text", "json"] {
            let mut command = support::nia_command();
            command
                .args(&args)
                .arg(format!("--diagnostics-format={format}"));
            if args.contains(&"--obj") {
                command.arg("--out-dir").arg(root.join("objects"));
            }
            if args[0] == "build" {
                command.arg("--root").arg(&*root);
            } else {
                command.arg(&main);
            }
            let output =
                command.output_timeout_for_build("report dependency errors across commands");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{args:?} {format}: {stderr}");
            assert!(output.stdout.is_empty(), "{args:?} {format}");
            assert!(!stderr.contains('\x1b'), "{stderr}");
            if format == "json" {
                let source = if args[0] == "build" {
                    &build_dependency
                } else {
                    &dependency
                };
                assert_source_error_json(&stderr, "E0201", source);
            } else {
                assert!(
                    stderr.contains("error[E0201]")
                        && stderr.contains("dep.nia")
                        && stderr.contains("unknown value `missing`"),
                    "{args:?}: {stderr}"
                );
            }
        }
    }
}

// A call's argument mismatch names the parameter that set the expectation, in
// the callee's file. When the caller is toolchain code, as with the runtime's
// call to `main`, the report is filed at the user's declaration instead.
#[test]
fn call_mismatches_name_the_callee_declaration() {
    let root = temp_dir("call_mismatches_name_the_callee_declaration");
    std::fs::write(
        root.join("main.nia"),
        "module util;\n\nfun main() i32 {\n    util::take(true)\n}\n",
    )
    .expect("write caller");
    std::fs::write(
        root.join("util.nia"),
        "pub fun take(value: i32) i32 {\n    value\n}\n",
    )
    .expect("write callee");
    let output = support::nia_command()
        .args(["--diagnostics-format=json", "check"])
        .arg(root.join("main.nia"))
        .output_timeout_for_compiler("check a cross-module argument mismatch");
    let report: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("JSON diagnostic report");
    let diagnostic = &report["diagnostics"][0];
    assert_eq!(diagnostic["code"], "E0301", "{report}");
    assert!(diagnostic["path"].as_str().unwrap().ends_with("main.nia"));
    let related = &diagnostic["related"][0];
    assert!(
        related["path"].as_str().unwrap().ends_with("util.nia"),
        "{report}"
    );
    assert_eq!(
        related["message"],
        "parameter `value` of `take` is declared here"
    );

    std::fs::create_dir_all(root.join("app/src")).expect("create package");
    std::fs::write(
        root.join("app/nia.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[[executable]]\nname = \"app\"\npath = \"src/main.nia\"\n",
    )
    .expect("write manifest");
    std::fs::write(
        root.join("app/src/main.nia"),
        "pub fun main(count: i32) i32 {\n    count\n}\n",
    )
    .expect("write wrong main");
    let output = support::nia_command()
        .args(["--diagnostics-format=json", "build", "--root"])
        .arg(root.join("app"))
        .output_timeout_for_build("build a package whose main has the wrong signature");
    assert_eq!(output.status.code(), Some(1));
    let report: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("JSON diagnostic report");
    let diagnostics = report["diagnostics"].as_array().expect("diagnostics");
    assert_eq!(diagnostics.len(), 2, "{report}");
    for (diagnostic, label, related) in [
        (
            &diagnostics[0],
            "declare this parameter as `Init`",
            "main is called here with `Init`",
        ),
        (
            &diagnostics[1],
            "change this return type",
            "the result of `main` is matched here",
        ),
    ] {
        assert!(
            diagnostic["path"]
                .as_str()
                .unwrap()
                .ends_with("src/main.nia"),
            "{report}"
        );
        assert_eq!(diagnostic["labels"][0]["message"], label, "{report}");
        let context = &diagnostic["related"][0];
        assert!(
            context["path"]
                .as_str()
                .unwrap()
                .ends_with("runtime/main.nia"),
            "{report}"
        );
        assert_eq!(context["message"], related, "{report}");
    }
}

#[test]
fn check_and_test_build_can_import_the_package_library_by_its_name() {
    let root = temp_dir("check_own_package_library");
    std::fs::create_dir_all(root.join("lib")).expect("create library directory");
    std::fs::create_dir_all(root.join("src")).expect("create source directory");
    std::fs::create_dir_all(root.join("tests")).expect("create test directory");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"self_library\"\nversion = \"1.0.0\"\n\
         [library]\npath = \"lib/root.nia\"\n\
         [[test]]\nname = \"unit\"\npath = \"tests/unit.nia\"\n",
    )
    .expect("write package manifest");
    std::fs::write(
        root.join("lib/root.nia"),
        "pub static greeting = \"hello\";\n",
    )
    .expect("write inferred static library value");
    std::fs::write(
        root.join("src/main.nia"),
        "using self_library;\n\npub fun value() [char; 5] { self_library::greeting }\n",
    )
    .expect("write executable source");
    std::fs::write(
        root.join("tests/unit.nia"),
        r#"using std::process;
using self_library;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    _ = self_library::greeting;
    !()
}
"#,
    )
    .expect("write suite source");

    let checked = support::nia_command()
        .arg("check")
        .arg(root.join("src/main.nia"))
        .output_timeout_for_compiler("check source importing its own package library");
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );

    let tested = support::nia_command()
        .args(["build", "unit", "--root"])
        .arg(&root)
        .output_timeout_for_build("build a test suite that imports its own package library");
    assert!(
        tested.status.success(),
        "{}",
        String::from_utf8_lossy(&tested.stderr)
    );
}

#[test]
fn relative_check_and_emit_paths_find_the_package_library_from_both_directories() {
    let root = temp_dir("relative_source_own_library");
    std::fs::create_dir_all(root.join("lib")).expect("create library directory");
    std::fs::create_dir_all(root.join("src")).expect("create source directory");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"relative_library\"\nversion = \"1.0.0\"\n\
         [library]\npath = \"lib/root.nia\"\n",
    )
    .expect("write package manifest");
    std::fs::write(
        root.join("lib/root.nia"),
        "pub static greeting = \"hello\";\n",
    )
    .expect("write package library");
    let dependency = root.join("extra.nia");
    std::fs::write(&dependency, "pub static answer = 42;\n").expect("write mapped library");
    std::fs::write(
        root.join("src/main.nia"),
        "using std::process;\nusing relative_library;\nusing extra;\n\n\
         pub fun main(init: process::Init) process::ExitCode!() {\n\
             _ = init;\n\
             _ = relative_library::greeting;\n\
             _ = extra::answer;\n\
             !()\n\
         }\n",
    )
    .expect("write package executable source");

    for (directory, path) in [
        (&*root, "src/main.nia"),
        (&*root, "./src/main.nia"),
        (&*root.join("src"), "main.nia"),
    ] {
        let check = support::nia_command()
            .current_dir(directory)
            .args(["check", "--runtime", "freestanding", path])
            .arg("-M")
            .arg(format!("extra={}", dependency.display()))
            .output_timeout_for_compiler("check relative source importing its package library");
        assert!(
            check.status.success(),
            "check {path} from {} failed:\n{}",
            directory.display(),
            String::from_utf8_lossy(&check.stderr)
        );

        let emit = support::nia_command()
            .current_dir(directory)
            .args(["emit", "--checked", "--runtime", "freestanding", path])
            .arg("-M")
            .arg(format!("extra={}", dependency.display()))
            .output_timeout_for_compiler("emit relative source importing its package library");
        assert!(
            emit.status.success(),
            "emit {path} from {} failed:\n{}",
            directory.display(),
            String::from_utf8_lossy(&emit.stderr)
        );
    }
}

#[test]
fn repository_nia_uses_the_exit_conversion_boundary() {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("nia-cli lives under crates/");
    for relative in ["lib", "examples", "benchmarks", "crates/nia-cli/tests"] {
        assert_no_direct_exit_code_casts(&workspace.join(relative));
    }
}

fn assert_no_direct_exit_code_casts(path: &std::path::Path) {
    if path.is_dir() {
        for entry in std::fs::read_dir(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        {
            let entry = entry.expect("read repository source entry");
            assert_no_direct_exit_code_casts(&entry.path());
        }
        return;
    }
    if !matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("nia" | "rs")
    ) {
        return;
    }
    let source = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let forbidden = ["as process", "::ExitCode"].concat();
    assert!(
        !source.contains(&forbidden),
        "{} bypasses process::exit; direct open-enum casts belong only in explicit cast tests",
        path.display()
    );
}

#[test]
fn std_os_and_native_platform_apis_are_public() {
    let root = temp_dir("std_os_and_native_platform_apis_are_public");
    let targets = [
        (
            "x86_64-unknown-linux",
            "pub fun nativeProbe() isize { std::os::linux::syscall::syscall0(usize::MAX) }\npub fun nativeStructProbe() u64 { let how = std::os::linux::types::OpenHow { flags: 0, mode: 0, resolve: 0 }; how.flags }",
        ),
        (
            "x86-unknown-linux",
            "pub fun nativeProbe() isize { std::os::linux::syscall::syscall0(usize::MAX) }\npub fun nativeStructProbe() u64 { let how = std::os::linux::types::OpenHow { flags: 0, mode: 0, resolve: 0 }; how.flags }",
        ),
        (
            "aarch64-unknown-linux",
            "pub fun nativeProbe() isize { std::os::linux::syscall::syscall0(usize::MAX) }\npub fun nativeStructProbe() u64 { let how = std::os::linux::types::OpenHow { flags: 0, mode: 0, resolve: 0 }; how.flags }",
        ),
        (
            "x86_64-pc-windows-msvc",
            "pub fun nativeProbe() u32 { std::os::windows::bindings::GetLastError() }\npub fun nativeStructProbe() u32 { let mut info: std::os::windows::bindings::SystemInfo; std::os::windows::bindings::GetSystemInfo(&mut info); info.pageSize }",
        ),
        (
            "x86_64-apple-macos",
            "pub fun nativeProbe() i32 { std::os::macos::bindings::close(-1) }\npub fun nativeStructProbe() u16 { let mut stat: std::os::macos::bindings::DarwinStat; _ = std::os::macos::bindings::fstat(-1, &mut stat); stat.mode }",
        ),
        (
            "aarch64-apple-macos",
            "pub fun nativeProbe() i32 { std::os::macos::bindings::close(-1) }\npub fun nativeStructProbe() u16 { let mut stat: std::os::macos::bindings::DarwinStat; _ = std::os::macos::bindings::fstat(-1, &mut stat); stat.mode }",
        ),
    ];

    for (index, (target, native_probe)) in targets.into_iter().enumerate() {
        let main = root.join(format!("main-{index}.nia"));
        let source = format!(
            "using std::os;\npub fun portablePageSize() usize {{ os::pageSize() }}\npub fun portableError() os::Error {{ .Unsupported }}\npub fun standardOutput() os::FileHandle {{ os::FileHandle::stdout() }}\n{native_probe}\n"
        );
        std::fs::write(&main, source).expect("write public std os module source");

        let output = support::nia_command()
            .args(["--target", target, "check"])
            .arg(&main)
            .output_timeout_for_compiler("check public std os and native platform APIs");
        assert!(
            output.status.success(),
            "{target}: stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let host_native_probe = match std::env::consts::OS {
        "windows" => "pub fun nativeProbe() u32 { std::os::windows::bindings::GetLastError() }",
        "linux" => "pub fun nativeProbe() isize { std::os::linux::syscall::syscall0(usize::MAX) }",
        "macos" => "pub fun nativeProbe() i32 { std::os::macos::bindings::close(-1) }",
        other => panic!("unsupported test host OS: {other}"),
    };
    let main = root.join(format!("linked{}", std::env::consts::EXE_SUFFIX));
    let source = root.join("linked.nia");
    let source_text = format!(
        "using std::process;\n{host_native_probe}\npub fun main(init: process::Init) process::ExitCode!() {{ _ = init; _ = std::os::pageSize(); _ = nativeProbe(); !() }}\n"
    );
    std::fs::write(&source, source_text).expect("write linked public std os probe");
    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&source)
        .arg("-o")
        .arg(&main)
        .output_timeout_for_build("link public std os and native platform APIs");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status = std::process::Command::new(&main).status_timeout("run public std os probe");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn check_reports_unused_import_warning_without_failing() {
    let root = temp_dir("check_reports_unused_import_warning_without_failing");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std::collections;

fun main() () {}
"#,
    )
    .expect("write source");

    let output = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("run nia check with unused import warning");

    assert!(
        output.status.success(),
        "check should succeed with warnings\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("warning[W0201]"), "{stderr}");
    assert!(stderr.contains("unused import `collections`"), "{stderr}");
}

#[test]
fn captured_diagnostic_reports_remain_deterministic_without_ansi() {
    let root = temp_dir("captured_diagnostic_reports_remain_deterministic_without_ansi");
    let main = root.join("main.nia");
    std::fs::write(&main, "fun main() i32 { let value = 0x_ff; value }\n")
        .expect("write invalid source");

    for format in ["text", "json"] {
        let output = support::nia_command()
            .arg("check")
            .arg(format!("--diagnostics-format={format}"))
            .arg(&main)
            .output_timeout_for_compiler("run nia check with captured diagnostics");
        assert!(!output.status.success(), "invalid source must fail");
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty(), "{format}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains('\x1b'),
            "captured {format} output: {stderr}"
        );
        if format == "json" {
            assert_source_error_json(&stderr, "E0101", &main);
        }
    }
}

#[test]
fn emit_checked_preserves_text_json_diagnostic_contract() {
    let root = temp_dir("emit_checked_preserves_text_json_diagnostic_contract");
    let main = root.join("main.nia");
    std::fs::write(&main, "fun main() i32 { let value = 0x_ff; value }\n")
        .expect("write invalid source");

    for format in ["text", "json"] {
        let output = support::nia_command()
            .arg("emit")
            .arg("--checked")
            .arg(format!("--diagnostics-format={format}"))
            .arg(&main)
            .output_timeout_for_compiler("run nia emit --checked with diagnostics");
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty(), "{format}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains('\x1b'), "{format}: {stderr}");
        if format == "json" {
            assert_source_error_json(&stderr, "E0101", &main);
        } else {
            assert!(stderr.contains("error[E0101]"), "{stderr}");
        }
    }
}

#[test]
fn build_preserves_text_json_diagnostic_contract() {
    let root = temp_dir("build_preserves_text_json_diagnostic_contract");
    std::fs::write(root.join("build.nia"), "fun main(\n").expect("write invalid build script");

    for command in [&["build"][..], &["build", "--list"]] {
        for format in ["text", "json"] {
            let output = support::nia_command()
                .args(command)
                .arg(format!("--diagnostics-format={format}"))
                .arg("--root")
                .arg(&*root)
                .output_timeout_for_build("run nia workflow with diagnostics");
            assert_eq!(output.status.code(), Some(1), "{command:?} {format}");
            assert!(output.stdout.is_empty(), "{command:?} {format}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!stderr.contains('\x1b'), "{command:?} {format}: {stderr}");
            if format == "json" {
                assert_source_error_json(&stderr, "E0101", &root.join("build.nia"));
            } else {
                assert!(stderr.contains("error[E0101]"), "{command:?} {stderr}");
            }
        }
    }
}

#[test]
fn failed_using_use_is_grouped_under_its_root_diagnostic() {
    let root = temp_dir("failed_using_use_is_grouped_under_its_root_diagnostic");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        "using root::api::missing_value;\n\nfun main() i32 { missing_value() }\n",
    )
    .expect("write source");
    std::fs::write(root.join("api.nia"), "").expect("write imported module");

    let text = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("group a failed import use in text diagnostics");
    assert_eq!(text.status.code(), Some(1));
    let text = String::from_utf8_lossy(&text.stderr);
    let root_message = text
        .find("unknown namespace `api`")
        .unwrap_or_else(|| panic!("missing import root message:\n{text}"));
    let use_message = text
        .find("name `missing_value` is unavailable")
        .unwrap_or_else(|| panic!("missing import use error:\n{text}"));
    let cause_note = text
        .find("note: caused by error[E0201] at ")
        .unwrap_or_else(|| panic!("missing cause note:\n{text}"));
    assert!(!text.contains("root diagnostic"), "{text}");
    assert!(
        root_message < use_message && use_message < cause_note,
        "{text}"
    );

    let json = support::nia_command()
        .arg("check")
        .arg("--diagnostics-format=json")
        .arg(&main)
        .output_timeout_for_compiler("group a failed import use in JSON diagnostics");
    assert_eq!(json.status.code(), Some(1));
    let json = String::from_utf8_lossy(&json.stderr);
    let root = json.find("\"kind\":\"root\"").expect("root JSON entry");
    let related = json
        .find("\"kind\":\"related\",\"parent\":0")
        .expect("related JSON entry");
    assert!(root < related, "{json}");
}

#[test]
fn emit_checked_exits_cleanly_when_stdout_pipe_closes() {
    let root = temp_dir("emit_checked_exits_cleanly_when_stdout_pipe_closes");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun main() i32 {
    0
}
"#,
    )
    .expect("write source");

    let mut child = support::nia_command()
        .arg("emit")
        .arg("--checked")
        .arg(&main)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nia emit --checked");
    let mut stdout = child.stdout.take().expect("capture nia stdout");
    let mut first_byte = [0_u8; 1];
    stdout
        .read_exact(&mut first_byte)
        .expect("checked output should produce bytes");
    drop(stdout);

    let output = child.wait_with_output().expect("wait for nia");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("This is a compiler bug"), "{stderr}");
    assert!(!stderr.contains("Broken pipe"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn interactive_terminal_reports_color_text_without_coloring_json() {
    let root = temp_dir("interactive_terminal_reports_color_text_without_coloring_json");
    let main = root.join("main.nia");
    std::fs::write(&main, "using root::missing;\nfun main() i32 { 0 }\n")
        .expect("write invalid import source");
    std::fs::write(root.join("entry.nia"), "").expect("write imported module");

    let mut text_command = support::nia_command();
    text_command
        .arg("check")
        .arg(&main)
        .env_remove("NO_COLOR")
        .stdout(Stdio::null());
    let (text_status, text_stderr) = run_with_terminal_stderr(text_command);
    assert_eq!(text_status.code(), Some(1));
    let text_stderr = String::from_utf8(text_stderr).expect("terminal text is UTF-8");
    assert!(
        text_stderr.contains("\x1b[1;31merror[E0201]"),
        "{text_stderr}"
    );
    assert!(text_stderr.contains("\x1b[36m  -->"), "{text_stderr}");
    assert!(text_stderr.contains("\x1b[0m"), "{text_stderr}");

    let mut no_color_command = support::nia_command();
    no_color_command
        .arg("check")
        .arg(&main)
        .env("NO_COLOR", "1")
        .stdout(Stdio::null());
    let (no_color_status, no_color_stderr) = run_with_terminal_stderr(no_color_command);
    assert_eq!(no_color_status.code(), Some(1));
    let no_color_stderr = String::from_utf8(no_color_stderr).expect("terminal text is UTF-8");
    assert!(
        no_color_stderr.contains("error[E0201]"),
        "{no_color_stderr}"
    );
    assert!(!no_color_stderr.contains('\x1b'), "{no_color_stderr}");

    let mut json_command = support::nia_command();
    json_command
        .arg("check")
        .arg("--diagnostics-format=json")
        .arg(&main)
        .env_remove("NO_COLOR")
        .stdout(Stdio::null());
    let (json_status, json_stderr) = run_with_terminal_stderr(json_command);
    assert_eq!(json_status.code(), Some(1));
    let json_stderr = String::from_utf8(json_stderr).expect("terminal JSON is UTF-8");
    assert!(
        json_stderr.trim_start().starts_with("{\"diagnostics\":"),
        "{json_stderr}"
    );
    assert!(!json_stderr.contains('\x1b'), "{json_stderr}");
    assert!(json_stderr.contains("\"code\":\"E0201\""), "{json_stderr}");
}

#[cfg(target_os = "linux")]
fn run_with_terminal_stderr(mut command: Command) -> (std::process::ExitStatus, Vec<u8>) {
    let mut master = -1;
    let mut slave = -1;
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(
        result,
        0,
        "openpty failed: {}",
        std::io::Error::last_os_error()
    );

    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    command.stderr(Stdio::from(slave));
    let mut child = command.spawn().expect("spawn nia with terminal stderr");
    drop(command);
    let reader = thread::spawn(move || {
        let mut master = unsafe { std::fs::File::from_raw_fd(master) };
        let mut stderr = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            match master.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => stderr.extend_from_slice(&buffer[..read]),
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => panic!("read terminal stderr: {error}"),
            }
        }
        stderr
    });
    let status = child.wait().expect("wait for nia");
    let stderr = reader.join().expect("join terminal stderr reader");
    (status, stderr)
}

#[test]
fn check_rejects_misplaced_numeric_separators() {
    let root = temp_dir("check_rejects_misplaced_numeric_separators");
    let main = root.join("main.nia");
    std::fs::write(&main, "fun main() i32 { let value = 0x_ff; value }\n")
        .expect("write invalid numeric separator source");

    let output = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("reject misplaced numeric separator");

    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("lexical error"), "{stderr}");
    assert!(stderr.contains("invalid numeric literal"), "{stderr}");
}

#[test]
fn emit_obj_leaves_unused_imports_to_check() {
    let root = temp_dir("emit_obj_leaves_unused_imports_to_check");
    let main = root.join("main.nia");
    let objects = root.join("objects");
    std::fs::write(
        &main,
        r#"
using std::collections;

pub fun main() () {}
"#,
    )
    .expect("write source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--obj")
        .arg(&main)
        .arg("--out-dir")
        .arg(&objects)
        .output_timeout_for_build("emit object with an unused import");

    // Emit checks only what the entry reaches, so it cannot tell whether an
    // import is needed; check sees every call and reports it.
    assert!(
        output.status.success(),
        "emit should succeed\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("W0201"), "{stderr}");
    let check = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("check a source with an unused import");
    assert!(check.status.success());
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stderr.contains("unused import `collections`"), "{stderr}");
    let objects = nia_test_support::object_files(&objects);
    assert!(!objects.is_empty(), "no object was emitted");
    for object in objects {
        let len = std::fs::metadata(&object)
            .expect("emitted object metadata")
            .len();
        assert!(len > 0, "{} is empty", object.display());
    }
}

#[test]
fn invalid_toolchain_layout_fails_before_source_loading() {
    let root = temp_dir("invalid_toolchain_layout_fails_before_source_loading");
    let missing_source = root.join("missing-source.nia");
    let missing_resources = root.join("missing-resources");
    let output = Command::new(env!("CARGO_BIN_EXE_nia"))
        .arg("--resource-root")
        .arg(&missing_resources)
        .arg("check")
        .arg(&missing_source)
        .output_timeout_for_compiler("reject missing toolchain layout");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid toolchain layout"), "{stderr}");
    assert!(stderr.contains("resource root"), "{stderr}");
    assert!(!stderr.contains("failed to read source"), "{stderr}");

    let incompatible = root.join("incompatible");
    std::fs::create_dir_all(&incompatible).expect("create incompatible resource root");
    std::fs::write(
        incompatible.join("toolchain.meta"),
        "compiler-version=0.0.0\nprotocol-epoch=0\n",
    )
    .expect("write incompatible resource manifest");
    let output = Command::new(env!("CARGO_BIN_EXE_nia"))
        .arg("--resource-root")
        .arg(&incompatible)
        .arg("check")
        .arg(&missing_source)
        .output_timeout_for_compiler("reject incompatible toolchain layout");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("incompatible toolchain resource manifest"),
        "{stderr}"
    );
    assert!(stderr.contains("`compiler-version`"), "{stderr}");
    assert!(!stderr.contains("failed to read source"), "{stderr}");
}

#[test]
fn help_and_version_use_nia_command_name() {
    let help = support::nia_command()
        .arg("--help")
        .output_timeout_for_runtime("run nia --help");
    assert!(
        help.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.starts_with("Nia compiler\n"), "{help_stdout}");
    assert!(help_stdout.contains("Usage:\n  nia"), "{help_stdout}");
    assert!(
        help_stdout.contains("emit --<target> <path>"),
        "{help_stdout}"
    );
    assert!(help_stdout.contains("build [step]"), "{help_stdout}");
    assert!(
        help_stdout.contains("--debug, --release, --profile <debug|release>"),
        "{help_stdout}"
    );
    assert!(!help_stdout.contains("step|dir"), "{help_stdout}");
    assert!(!help_stdout.contains("lex <file.nia>"), "{help_stdout}");
    assert!(!help_stdout.contains("parse <file.nia>"), "{help_stdout}");
    assert!(
        help_stdout.contains("-O, -O0, -O1, -O2, -O3, -Os, -Oz"),
        "{help_stdout}"
    );
    assert!(help_stdout.contains("--timings"), "{help_stdout}");
    assert!(help_stdout.contains("--timings-format"), "{help_stdout}");
    assert!(help_stdout.contains("--timing-trace"), "{help_stdout}");
    for level in ["-O0", "-O1", "-O2", "-O3", "-Os", "-Oz"] {
        assert!(help_stdout.contains(level), "{help_stdout}");
    }

    let check_help = support::nia_command()
        .arg("help")
        .arg("check")
        .output_timeout_for_runtime("run nia help check");
    assert!(
        check_help.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&check_help.stderr)
    );
    let check_stdout = String::from_utf8_lossy(&check_help.stdout);
    assert!(!check_stdout.contains("--exe"), "{check_stdout}");
    assert!(
        check_stdout.contains("--runtime <bare|freestanding>"),
        "{check_stdout}"
    );
    assert!(check_stdout.contains("--opt-report"), "{check_stdout}");
    assert!(
        check_stdout.contains("--cache-dir <path>"),
        "{check_stdout}"
    );
    assert!(
        check_stdout.contains("-O, -O0, -O1, -O2, -O3, -Os, -Oz"),
        "{check_stdout}"
    );
    assert!(
        check_stdout.contains("--debug, --release, --profile <debug|release>"),
        "{check_stdout}"
    );
    assert!(check_stdout.contains("--timings"), "{check_stdout}");

    let build_help = support::nia_command()
        .arg("help")
        .arg("build")
        .output_timeout_for_runtime("run nia help build");
    assert!(
        build_help.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&build_help.stderr)
    );
    let build_stdout = String::from_utf8_lossy(&build_help.stdout);
    assert!(build_stdout.contains("nia build [step]"), "{build_stdout}");
    assert!(build_stdout.contains("--root <dir>"), "{build_stdout}");
    assert!(build_stdout.contains("--jobs <count>"), "{build_stdout}");
    assert!(
        build_stdout.contains("--debug, --release, --profile <debug|release>"),
        "{build_stdout}"
    );
    assert!(build_stdout.contains("build.nia"), "{build_stdout}");
    assert!(!build_stdout.contains("std::build"), "{build_stdout}");
    assert!(!build_stdout.contains("build runner"), "{build_stdout}");
    assert!(!build_stdout.contains("build/cache/"), "{build_stdout}");

    assert!(build_stdout.contains("--keep-going"), "{build_stdout}");
    assert!(build_stdout.contains("--list"), "{build_stdout}");

    let emit_help = support::nia_command()
        .arg("help")
        .arg("emit")
        .output_timeout_for_runtime("run nia help emit");
    assert!(
        emit_help.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit_help.stderr)
    );
    let emit_stdout = String::from_utf8_lossy(&emit_help.stdout);
    for target in [
        "--tokens",
        "--ast",
        "--checked",
        "--backend",
        "--llvm",
        "--obj",
        "--exe",
    ] {
        assert!(emit_stdout.contains(target), "{emit_stdout}");
    }
    // The overview lists the options every target shares and points to each
    // target's own help for the rest.
    assert!(!emit_stdout.contains("--out-dir <dir>"), "{emit_stdout}");
    assert!(!emit_stdout.contains("--link-arg <arg>"), "{emit_stdout}");
    assert!(
        emit_stdout.contains("-M, --module <name=path>"),
        "{emit_stdout}"
    );
    assert!(
        emit_stdout.contains("nia help emit --<target>"),
        "{emit_stdout}"
    );

    let exe_help = support::nia_command()
        .args(["help", "emit", "--exe"])
        .output_timeout_for_runtime("run nia help emit --exe");
    assert!(
        exe_help.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&exe_help.stderr)
    );
    let exe_stdout = String::from_utf8_lossy(&exe_help.stdout);
    assert!(exe_stdout.starts_with("nia emit --exe\n"), "{exe_stdout}");
    assert!(exe_stdout.contains("--link-arg <arg>"), "{exe_stdout}");
    assert!(exe_stdout.contains("--linker <program>"), "{exe_stdout}");
    assert!(!exe_stdout.contains("--out-dir <dir>"), "{exe_stdout}");

    let obj_help = support::nia_command()
        .args(["emit", "--obj", "--help"])
        .output_timeout_for_runtime("run nia emit --obj --help");
    assert!(
        obj_help.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&obj_help.stderr)
    );
    let obj_stdout = String::from_utf8_lossy(&obj_help.stdout);
    assert!(obj_stdout.starts_with("nia emit --obj\n"), "{obj_stdout}");
    assert!(obj_stdout.contains("--out-dir <dir>"), "{obj_stdout}");
    assert!(!obj_stdout.contains("--linker <program>"), "{obj_stdout}");

    let version = support::nia_command()
        .arg("--version")
        .output_timeout_for_runtime("run nia --version");
    assert!(
        version.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&version.stderr)
    );
    let version_stdout = String::from_utf8_lossy(&version.stdout);
    assert!(version_stdout.starts_with("nia "), "{version_stdout}");

    let version_status = support::nia_command()
        .arg("--version")
        .status_timeout("run nia --version status");
    assert!(version_status.success());
}

#[test]
fn cli_errors_point_to_the_closest_help_topic() {
    let unknown = support::nia_command()
        .arg("frobnicate")
        .output_timeout_for_runtime("run unknown nia command");
    assert!(!unknown.status.success());
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        stderr.contains("error[E0105]: unknown command `frobnicate`"),
        "{stderr}"
    );
    assert!(stderr.contains("Usage:\n  nia <command>"), "{stderr}");
    assert!(stderr.contains("run `nia help`"), "{stderr}");
    assert!(!stderr.contains("Commands:"), "{stderr}");
    assert!(!stderr.contains("Examples:"), "{stderr}");

    let unknown_json = support::nia_command()
        .args(["--diagnostics-format=json", "frobnicate"])
        .output_timeout_for_runtime("run unknown nia command as JSON");
    assert!(!unknown_json.status.success());
    let json_stderr = String::from_utf8_lossy(&unknown_json.stderr);
    assert!(json_stderr.contains("\"code\":\"E0105\""), "{json_stderr}");
    assert!(json_stderr.contains("run `nia help`"), "{json_stderr}");
    assert!(!json_stderr.contains("Usage:"), "{json_stderr}");

    let build_path = support::nia_command()
        .args(["build", "."])
        .output_timeout_for_runtime("run nia build with a positional root");
    assert!(!build_path.status.success());
    let stderr = String::from_utf8_lossy(&build_path.stderr);
    assert!(stderr.contains("must be passed with `--root`"), "{stderr}");
    assert!(stderr.contains("nia build [step]"), "{stderr}");
    assert!(stderr.contains("run `nia help build`"), "{stderr}");

    let emit = support::nia_command()
        .args(["emit", "--llvm", "missing.nia", "extra"])
        .output_timeout_for_runtime("run invalid nia emit --llvm invocation");
    assert!(!emit.status.success());
    let stderr = String::from_utf8_lossy(&emit.stderr);
    assert!(stderr.contains("unexpected argument `extra`"), "{stderr}");
    assert!(
        stderr.contains("Usage:\n  nia emit --llvm <path>"),
        "{stderr}"
    );
    assert!(stderr.contains("run `nia help emit --llvm`"), "{stderr}");
    assert!(!stderr.contains("Targets:"), "{stderr}");
}

#[test]
fn usage_errors_exit_with_status_two_before_reading_sources() {
    let root = temp_dir("usage_errors_exit_with_status_two");
    let missing = root.join("missing.nia");
    let missing = missing.to_str().expect("UTF-8 temp path");
    for (args, expected) in [
        (
            vec!["emit", "--exe", missing, "--bogus"],
            "unknown `nia emit --exe` option `--bogus`",
        ),
        (vec!["build", "--root"], "missing value after `--root`"),
        (vec!["test"], "unknown command `test`"),
        (
            vec!["--diagnostics-format", "json", "check", missing, "--bogus"],
            "\"code\":\"E0105\"",
        ),
    ] {
        let output = support::nia_command()
            .args(&args)
            .output_timeout_for_runtime("run malformed nia invocation");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        // The option error wins over the missing source: nothing was read.
        assert!(!stderr.contains("failed to read"), "{args:?}: {stderr}");
    }
}

#[test]
fn successful_inspection_writes_nothing_to_stderr() {
    let root = temp_dir("successful_inspection_writes_nothing_to_stderr");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        "using std::process;\npub fun main(init: process::Init) process::ExitCode!() {\n    _ = init;\n    !()\n}\n",
    )
    .expect("write test source");
    for format in ["text", "json"] {
        let output = support::nia_command()
            .args(["emit", "--llvm"])
            .arg(&main)
            .arg(format!("--diagnostics-format={format}"))
            .output_timeout_for_compiler("run nia emit --llvm");
        assert!(output.status.success(), "{format}");
        assert!(
            output.stderr.is_empty(),
            "{format}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.stdout.is_empty(), "{format}");
    }
}

#[test]
fn timings_option_reports_stage_timings_to_stderr() {
    let root = temp_dir("timings_option_reports_stage_timings_to_stderr");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
fun main() i32 {
    0
}
"#,
    )
    .expect("write test source");

    let check = support::nia_command()
        .arg("check")
        .arg(&main)
        .arg("--timings")
        .output_timeout_for_compiler("run nia check --timings");
    assert!(
        check.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let stdout = String::from_utf8_lossy(&check.stdout);
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("timing summary stage check:"), "{stderr}");
    assert!(!stderr.contains("query timing"), "{stderr}");
    assert!(!stderr.contains("allocator."), "{stderr}");

    let tokens = support::nia_command()
        .arg("emit")
        .arg("--tokens")
        .arg(&main)
        .arg("--timings")
        .output_timeout_for_compiler("run nia emit --tokens --timings");
    assert!(
        tokens.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&tokens.stderr)
    );
    let stdout = String::from_utf8_lossy(&tokens.stdout);
    let stderr = String::from_utf8_lossy(&tokens.stderr);
    assert!(stdout.contains("Fun"), "{stdout}");
    assert!(!stdout.contains("timing "), "{stdout}");
    assert!(stderr.contains("timing summary stage lex:"), "{stderr}");

    let llvm = support::nia_command()
        .arg("--timings=detail")
        .arg("emit")
        .arg("--llvm")
        .arg(&main)
        .output_timeout_for_build("run nia --timings=detail emit --llvm");
    assert!(
        llvm.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&llvm.stderr)
    );
    let stdout = String::from_utf8_lossy(&llvm.stdout);
    let stderr = String::from_utf8_lossy(&llvm.stderr);
    assert!(stdout.contains("define hidden i32 @"), "{stdout}");
    assert!(!stdout.contains("timing "), "{stdout}");
    assert!(
        !stderr.contains("timing summary stage codegen:"),
        "{stderr}"
    );
    assert!(
        stderr.contains("timing summary stage emit_llvm_ir:"),
        "{stderr}"
    );
    assert!(
        stderr.contains("timing summary query codegen_preparation:"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("timing summary query backend_lowering:"),
        "{stderr}"
    );
    assert!(
        stderr.contains("timing summary counter llvm.memory_permits: 1"),
        "{stderr}"
    );
    assert!(
        stderr.contains("timing summary counter llvm.ready_task_submissions: 1"),
        "{stderr}"
    );

    let traced = support::nia_command()
        .arg("--timings")
        .arg("--timing-trace=events")
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("run nia check --timing-trace=events");
    assert!(
        traced.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&traced.stderr)
    );
    let stderr = String::from_utf8_lossy(&traced.stderr);
    assert!(stderr.contains("timing check:"), "{stderr}");
    assert!(stderr.contains("timing summary stage check:"), "{stderr}");

    let json = support::nia_command()
        .arg("--timings=detail")
        .arg("--timings-format=json")
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("run nia check with JSON timings");
    assert!(
        json.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let stderr = String::from_utf8_lossy(&json.stderr);
    let prefix = format!("{{\"protocol_epoch\":{},", nia_compat::PROTOCOL_EPOCH);
    let report = stderr
        .lines()
        .find(|line| line.starts_with(&prefix))
        .expect("missing JSON timing report");
    assert!(report.contains("\"max_rss_bytes\":"), "{report}");
    for counter in [
        "compiler.loaded_modules",
        "compiler.semantic_selected_modules",
        "query.dependency_edges",
        "query.green_validations",
        "query.max_dependency_fanout",
        "query.slots",
        "query.validations",
        "query.waits",
    ] {
        assert!(report.contains(&format!("\"{counter}\":")), "{report}");
    }
    if cfg!(feature = "perf-alloc") {
        assert!(report.contains("\"allocator.alloc_calls\":"), "{report}");
        assert!(
            report.contains("\"allocator.allocated_bytes\":"),
            "{report}"
        );
        assert!(report.contains("\"allocator.live_bytes\":"), "{report}");
        assert!(
            report.contains("\"allocator.peak_live_bytes\":"),
            "{report}"
        );
    } else {
        assert!(!report.contains("\"allocator."), "{report}");
    }
    assert!(report.contains("\"query.executions\":"), "{report}");
    assert!(
        report.contains("\"query.executions.parsed_module\":"),
        "{report}"
    );
    assert!(
        report.contains("\"query.executions.loader_public_surface_module_facts\":"),
        "{report}"
    );
    assert!(
        report.contains("\"driver.provider_demand_rounds\":"),
        "{report}"
    );
}

/// Without `--timings`, no timing output may reach stderr.
///
/// Counters are emitted from ordinary compiler paths rather than from a timed
/// stage, so this asserts the absence of the report as a whole instead of the
/// name of any single counter.
#[test]
fn timings_default_off_writes_no_timing_output() {
    let root = temp_dir("timings_default_off_writes_no_timing_output");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Point {
    x: i32,
    y: i32,
}

extend Point {
    fun sum(&self) i32 {
        self.x + self.y
    }
}

fun main() i32 {
    let point = Point { x: 1, y: 2 };
    point.sum() - 3
}
"#,
    )
    .expect("write test source");

    let check = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("run nia check without timings");
    assert!(
        check.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let stdout = String::from_utf8_lossy(&check.stdout);
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.is_empty(), "{stderr}");

    // A format selection alone must not enable reporting either.
    let json = support::nia_command()
        .arg("--timings-format=json")
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("run nia check with a format but no timings");
    assert!(
        json.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&json.stderr)
    );
    let stdout = String::from_utf8_lossy(&json.stdout);
    let stderr = String::from_utf8_lossy(&json.stderr);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn atomic_generic_builtin_rejects_non_atomic_instantiations_at_emit() {
    let root = temp_dir("atomic_generic_builtin_rejects_non_atomic_instantiations_at_emit");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
struct Point {
    x: i32,
}

fun load[T](ptr: &T) T
where T: Sized
{
    std::builtin::atomicLoad[T](ptr, 1usize)
}

fun main() i32 {
    let mut point = Point { x: 1 };
    _ = load[Point](&point);
    0
}
"#,
    )
    .expect("write test source");

    for format in ["text", "json"] {
        let output = support::nia_command()
            .arg("emit")
            .arg("--llvm")
            .arg(&main)
            .arg(format!("--diagnostics-format={format}"))
            .output_timeout_for_build("run nia emit --llvm invalid atomic");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(output.stdout.is_empty(), "{stderr}");
        assert!(!stderr.contains('\u{1b}'), "{stderr}");
        if format == "text" {
            assert!(stderr.contains("error internal[I0300]"), "{stderr}");
            assert!(
                stderr.contains("backend IR atomic operation has an invalid contract"),
                "{stderr}"
            );
        } else {
            let report: serde_json::Value =
                serde_json::from_str(&stderr).expect("complete backend JSON report");
            let diagnostics = report["diagnostics"].as_array().expect("diagnostics");
            assert_eq!(diagnostics.len(), 1, "{stderr}");
            let diagnostic = &diagnostics[0];
            assert_eq!(diagnostic["code"], "I0300", "{stderr}");
            assert_eq!(diagnostic["category"], "internal", "{stderr}");
            assert_eq!(diagnostic["severity"], "error", "{stderr}");
            assert_eq!(
                diagnostic["path"],
                main.to_string_lossy().as_ref(),
                "{stderr}"
            );
            assert!(
                diagnostic["labels"].as_array().is_some_and(|labels| {
                    labels.iter().any(|label| label["style"] == "primary")
                }),
                "{stderr}"
            );
            assert!(
                diagnostic["summary"].as_str().is_some_and(|summary| summary
                    .contains("backend IR atomic operation has an invalid contract")),
                "{stderr}"
            );
            assert_eq!(report["summary"]["errors"], 1, "{stderr}");
        }
    }
}

#[test]
fn emit_obj_writes_native_objects() {
    let root = temp_dir("emit_obj_writes_native_objects");
    let main = root.join("main.nia");
    let objects = root.join("objects");
    std::fs::write(
        &main,
        r#"
fun main() i32 {
    0
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--obj")
        .arg(&main)
        .arg("--out-dir")
        .arg(&objects)
        .output_timeout_for_build("run nia emit --obj");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The program's object, then the compiler builtins every image carries.
    let names = nia_test_support::object_files(&objects)
        .into_iter()
        .map(|object| {
            assert!(std::fs::metadata(&object).expect("object metadata").len() > 0);
            object.file_name().unwrap().to_string_lossy().into_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(names, ["0000_main.o", "0001_nia_compiler_builtins.o"]);
}

#[cfg(all(unix, target_os = "linux", target_arch = "x86_64"))]
#[test]
fn emit_obj_defaults_to_bare_runtime_and_can_emit_freestanding_startup() {
    let root = temp_dir("emit_obj_defaults_to_bare_runtime_and_can_emit_freestanding_startup");
    let main = root.join("main.nia");
    let bare_dir = root.join("bare");
    let freestanding_dir = root.join("freestanding");
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
    )
    .expect("write test source");

    let bare = support::nia_command()
        .arg("emit")
        .arg("--obj")
        .arg(&main)
        .arg("--out-dir")
        .arg(&bare_dir)
        .output_timeout_for_build("run nia emit --obj bare runtime");

    assert!(
        bare.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&bare.stderr)
    );
    assert!(
        !object_dir_defines_symbol(&bare_dir, "_start"),
        "bare object output unexpectedly defines _start"
    );

    let freestanding = support::nia_command()
        .arg("emit")
        .arg("--obj")
        .arg(&main)
        .arg("--runtime=freestanding")
        .arg("--out-dir")
        .arg(&freestanding_dir)
        .output_timeout_for_build("run nia emit --obj --runtime=freestanding");

    assert!(
        freestanding.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&freestanding.stderr)
    );
    assert!(
        object_dir_defines_symbol(&freestanding_dir, "_start"),
        "freestanding object output did not define _start"
    );
}

#[cfg(all(unix, target_os = "linux", target_arch = "x86_64"))]
fn object_dir_defines_symbol(dir: &std::path::Path, symbol: &str) -> bool {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read object dir {}: {error}", dir.display()));
    for entry in entries {
        let entry = entry.expect("read object entry");
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "o") {
            continue;
        }
        let output = Command::new("nm")
            .arg("--defined-only")
            .arg(&path)
            .output_timeout_for_runtime("run nm on emitted object");
        assert!(
            output.status.success(),
            "nm stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        if stdout
            .lines()
            .any(|line| line.split_whitespace().last() == Some(symbol))
        {
            return true;
        }
    }
    false
}

// `nia check` checks every body of the tree it is given, whether or not
// anything calls it: functions in child modules, methods, generic functions,
// and trait default methods. Imports a child module needs are not reported
// unused.
#[test]
fn check_reports_errors_in_every_body_of_the_tree() {
    let root = temp_dir("check_reports_errors_in_every_body_of_the_tree");
    std::fs::create_dir_all(root.join("lib")).expect("create library directory");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"tree\"\nversion = \"1.0.0\"\n[library]\npath = \"lib/root.nia\"\n",
    )
    .expect("write package manifest");
    std::fs::write(
        root.join("lib/root.nia"),
        r#"module helpers;
pub(root) module shapes;

struct Point { x: i32 }

extend Point {
    fun unusedMethod(&self) () {
        let inMethod: bool = 1;
    }
}

trait Describe {
    fun describe(&self) () {
        let inDefault: bool = 2;
    }
}

fun unusedGeneric[T](value: T) () {
    _ = value;
    let inGeneric: bool = 3;
}
"#,
    )
    .expect("write library root");
    std::fs::write(
        root.join("lib/helpers.nia"),
        r#"using std::slice;

pub(root) fun copyInto(target: &mut [u8], source: &[u8]) () {
    _ = target.copyFrom(source);
}

fun unusedHelper() () {
    let inChild: bool = 4;
}
"#,
    )
    .expect("write private child module");
    std::fs::write(
        root.join("lib/shapes.nia"),
        "pub fun area() i32 {\n    let inPublicChild: bool = 5;\n    0\n}\n",
    )
    .expect("write public child module");

    let output = support::nia_command()
        .arg("check")
        .arg(&root)
        .output_timeout_for_compiler("check a library tree");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    for (file, line) in [
        ("root.nia", 8),
        ("root.nia", 14),
        ("root.nia", 20),
        ("helpers.nia", 8),
        ("shapes.nia", 2),
    ] {
        assert!(
            stderr.contains(&format!("{file}:{line}:")),
            "missing the error at {file}:{line}:\n{stderr}"
        );
    }
    // `copyFrom` is an extension method of `std::slice`.
    assert!(!stderr.contains("unused import"), "{stderr}");
}

// `nia build` checks the package's library with step `library`, part of the
// default step, since no artifact compiles a library on its own.
#[test]
fn build_checks_the_package_library() {
    let root = temp_dir("build_checks_the_package_library");
    std::fs::create_dir_all(root.join("lib")).expect("create library directory");
    std::fs::write(
        root.join("nia.toml"),
        "[package]\nname = \"checked\"\nversion = \"1.0.0\"\n[library]\npath = \"lib/root.nia\"\n",
    )
    .expect("write package manifest");
    std::fs::write(
        root.join("lib/root.nia"),
        "module parts;\n\npub fun answer() i32 { 42 }\n",
    )
    .expect("write library root");
    std::fs::write(
        root.join("lib/parts.nia"),
        "fun broken() () {\n    let wrong: bool = 1;\n}\n",
    )
    .expect("write broken child module");

    let listed = support::nia_command()
        .args(["build", "--list", "--root"])
        .arg(&root)
        .output_timeout_for_build("list the steps of a library package");
    let listing = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed.status.success()
            && listing.contains("library")
            && listing.contains("compiler-check"),
        "{listing}\n{}",
        String::from_utf8_lossy(&listed.stderr)
    );

    let failed = support::nia_command()
        .args(["build", "--root"])
        .arg(&root)
        .output_timeout_for_build("build a library with a broken child module");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{stderr}");
    assert!(
        stderr.contains("parts.nia:2:") && stderr.contains("expected bool, got i32"),
        "{stderr}"
    );

    std::fs::write(root.join("lib/parts.nia"), "fun fixed() () {}\n").expect("fix child module");
    let built = support::nia_command()
        .args(["build", "--root"])
        .arg(&root)
        .output_timeout_for_build("build a library after the fix");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
}
