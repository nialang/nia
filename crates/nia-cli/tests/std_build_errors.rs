// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, test_dir as temp_dir};

#[test]
fn build_configuration_does_not_execute_compiler_actions() {
    let root = temp_dir("build_configuration_does_not_execute_compiler_actions");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::build;
using std::fs;
using std::mem;
using std::process;

fun target() build::TargetView {
    let empty = "";
    build::TargetView::init(&empty, &empty, 64u32)
}

fun initBuild(
    init: process::Init,
    allocator: &mut mem::Allocator,
    toolchain: fs::PathView,
) build::Error!build::Build {
    let empty = "";
    let emptyPath = fs::PathView::init(&empty);
    let currentTarget = target();
    let mut initialization = build::Build::init(
        allocator,
        emptyPath,
        emptyPath,
        emptyPath,
        toolchain,
        emptyPath,
        &[currentTarget],
        0usize,
        0usize,
        build::OptimizationMode::O0,
        1u32,
        null,
        false,
    );
    initialization.finish()
}

fun addCheck(api: &mut build::Build, source: fs::PathView) build::Error!() {
    let moduleHandle = api.addModule(build::ModuleOptions::init(&"root", source)).?;
    let executable = api.addExecutable(build::ExecutableOptions::init(&"app", moduleHandle)).?;
    let check = api.addCheckExecutableStep(&"check", executable).?;
    api.setDefaultStep(check)
}

fun checkConfigurationDoesNotExecuteCompiler(
    init: process::Init,
    allocator: &mut mem::Allocator,
) process::ExitCode!() {
    let mut api = initBuild(
        init,
        allocator,
        fs::PathView::init(&"/definitely/missing/nia-compiler"),
    ).?;
    defer api.deinit().?;
    addCheck(&mut api, fs::PathView::init(&"main.nia")).?;
    api.validatePlan().?;
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    let mut pageAllocator = mem::PageAllocator::init();
    checkConfigurationDoesNotExecuteCompiler(init, &mut pageAllocator).?;
    !()
}
"#,
    )
    .expect("write contextual build error source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("compile contextual build error fixture");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output =
        Command::new(&exe).output_timeout_for_runtime("run contextual build error fixture");
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn build_process_errors_preserve_exit_codes_and_diagnostics() {
    let root = temp_dir("build_process_errors_preserve_exit_codes_and_diagnostics");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::build;
using std::fmt::template;
using std::io;
using std::process;

fun buildError(cause: process::Error) build::Error {
    build::Error::Failure {
        operation: build::ErrorOperation::ExecuteCommand,
        subject: build::ErrorSubject::Compiler,
        cause: build::ErrorCause::Process(cause),
    }
}

fun exitCode[E](error: E) i32
where E: std::builtin::IntoError[process::ExitCode]
{
    let code: process::ExitCode = error.intoError();
    code.0
}

pub fun main(init: process::Init) process::ExitCode!() {
    let spawn = buildError(process::Error::Spawn(process::SpawnError::Exec(process::SystemError::NotFound)));
    if exitCode(spawn) != 2 {
        return process::ExitCode(1)!;
    }
    let close = buildError(process::Error::Close {
        stream: process::StdStream::Stdout,
        cause: io::Error::System(io::SystemError::BadFd),
    });
    if exitCode(close) != 9 {
        return process::ExitCode(2)!;
    }
    let environment = buildError(process::Error::Environment {
        index: 1,
        cause: process::EnvEntryError::DuplicateName(0),
    });
    if exitCode(environment) != 22 {
        return process::ExitCode(3)!;
    }

    let mut buffer: [u8; 256] = [0; 256];
    let mut stdout = io::FileWriter::stdout(&mut buffer);
    stdout.print(&"{}\n{}\n{}\n", &[&spawn, &close, &environment]).?;
    stdout.flush().?;
    !()
}
"#,
    )
    .expect("write process build error source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("compile process build error fixture");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = Command::new(&exe).output_timeout_for_runtime("run process build error fixture");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        concat!(
            "execute command compiler: process/spawn/executable/not found\n",
            "execute command compiler: process/close/stdout/bad file descriptor\n",
            "execute command compiler: process/environment[1]/duplicates environment[0]\n",
        )
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn build_filesystem_operation_errors_preserve_context() {
    let root = temp_dir("build_filesystem_operation_errors_preserve_context");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::build;
using std::fmt::template;
using std::fs;
using std::io;
using std::process;

fun pathFailure() fs::OperationError!() {
    fs::OperationError::Path {
        operation: fs::Operation::OpenFile,
        cause: fs::PathError::ContainsNul,
    }!
}

fun systemFailure() fs::OperationError!() {
    fs::OperationError::System {
        operation: fs::Operation::OpenFile,
        cause: fs::Error::NotFound,
    }!
}

fun exitCode[E](error: E) i32
where E: std::builtin::IntoError[process::ExitCode]
{
    let code: process::ExitCode = error.intoError();
    code.0
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let path = match pathFailure().withBuildContext(
        build::ErrorOperation::Publish,
        build::ErrorSubject::BuildPlan,
    ) {
        !ok => { _ = ok; return process::ExitCode(1)!; },
        cause! => cause,
    };
    let system = match systemFailure().withBuildContext(
        build::ErrorOperation::Publish,
        build::ErrorSubject::BuildPlan,
    ) {
        !ok => { _ = ok; return process::ExitCode(2)!; },
        cause! => cause,
    };
    if exitCode(path) != 22
        or exitCode(system) != 2
    {
        return process::ExitCode(3)!;
    }

    let mut buffer: [u8; 384] = [0; 384];
    let mut stdout = io::FileWriter::stdout(&mut buffer);
    stdout.print(&"{}\n{}\n", &[&path, &system]).?;
    stdout.flush().?;
    !()
}
"#,
    )
    .expect("write filesystem build error source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("compile filesystem build error fixture");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output =
        Command::new(&exe).output_timeout_for_runtime("run filesystem build error fixture");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        concat!(
            "publish build plan: filesystem/open file/path/contains NUL\n",
            "publish build plan: filesystem/open file/not found\n",
        )
    );
    assert!(output.stderr.is_empty());
}
