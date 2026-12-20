// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[cfg(windows)]
#[test]
fn emit_exe_std_process_spawns_windows_child() {
    let root = temp_dir("emit_exe_std_process_spawns_windows_child");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 3] = [&"/c", &"exit", &"0"];
    let command = process::Command::init(
        std::PathView::init(&"C:\\Windows\\System32\\cmd.exe"),
        init.env(),
    ).withArguments(&arguments);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = child.wait().?;
    if not term.succeeded() {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write Windows child process source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe Windows child process");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe).status_timeout("run emitted Windows child process executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn emit_exe_std_process_windows_spawn_uses_explicit_environment() {
    let root = temp_dir("emit_exe_std_process_windows_spawn_uses_explicit_environment");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 3] = [&"/c", &"echo", &"%NIA_WINDOWS_EXPLICIT%"];
    let environment: [process::EnvEntry; 1] = [
        process::EnvEntry::init(&"NIA_WINDOWS_EXPLICIT", &"only-this-value"),
    ];
    let command = process::Command::init(
        std::PathView::init(&"C:\\Windows\\System32\\cmd.exe"),
        init.env(),
    ).withArguments(&arguments)
        .withEnvironment(&environment)
        .withStdout(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let mut stdout = match child.takeStdout() {
        ?pipe => pipe,
        null => return process::ExitCode(1)!,
    };
    let mut output: [u8; 17] = [0; 17];
    stdout.readExact(&mut output[..]).?;
    stdout.close().?;
    let term = child.wait().?;
    if not term.succeeded() {
        return process::ExitCode(2)!;
    }
    let expected = b"only-this-value\r\n";
    let mut index: usize = 0;
    while index < expected.len() {
        if output[index] != expected[index] {
            return process::ExitCode(3)!;
        }
        index += 1;
    }
    !()
}
"#,
    )
    .expect("write Windows explicit environment source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe Windows explicit environment");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status =
        Command::new(&exe).status_timeout("run emitted Windows explicit environment executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn emit_exe_std_process_windows_pipe_uses_parent_read_end() {
    let root = temp_dir("emit_exe_std_process_windows_pipe_uses_parent_read_end");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 3] = [&"/c", &"echo", &"two words"];
    let command = process::Command::init(
        std::PathView::init(&"C:\\Windows\\System32\\cmd.exe"),
        init.env(),
    ).withArguments(&arguments).withStdout(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let mut stdout = match child.takeStdout() {
        ?pipe => pipe,
        null => return process::ExitCode(1)!,
    };
    let mut output: [u8; 13] = [0; 13];
    stdout.readExact(&mut output[..]).?;
    stdout.close().?;
    let term = child.wait().?;
    if not term.succeeded() {
        return process::ExitCode(2)!;
    }
    if output[0] != b'"' or output[1] != b't' or output[2] != b'w'
        or output[3] != b'o' or output[4] != b' ' or output[5] != b'w'
        or output[6] != b'o' or output[7] != b'r' or output[8] != b'd'
        or output[9] != b's' or output[10] != b'"'
        or output[11] != b'\r' or output[12] != b'\n'
    {
        return process::ExitCode(3)!;
    }
    !()
}
"#,
    )
    .expect("write Windows child pipe source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe Windows child pipe");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe).status_timeout("run emitted Windows child pipe executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn emit_exe_windows_startup_decodes_arguments_and_environment() {
    let root = temp_dir("emit_exe_windows_startup_decodes_arguments_and_environment");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    if init.argc() != 3 or init.env().len() == 0 {
        return process::ExitCode(1)!;
    }
    let argument = match init.args().get(2) {
        ?value => value,
        null => return process::ExitCode(2)!,
    };
    let argumentBytes = argument.bytes();
    if argumentBytes.len() != 7 or argumentBytes[0] != b't'
        or argumentBytes[1] != b'w' or argumentBytes[2] != b'o'
        or argumentBytes[3] != b' ' or argumentBytes[4] != 0xe4
        or argumentBytes[5] != 0xbd or argumentBytes[6] != 0x8d
    {
        return process::ExitCode(3)!;
    }
    let mut found = false;
    let mut index: usize = 0;
    while index < init.env().len() {
        let variable = match init.env().get(index) {
            ?value => value,
            null => return process::ExitCode(5)!,
        };
        let bytes = variable.bytes();
        if bytes.len() == 32 and bytes[0] == b'N' and bytes[1] == b'I'
            and bytes[2] == b'A' and bytes[3] == b'_' and bytes[4] == b'W'
            and bytes[5] == b'I' and bytes[6] == b'N' and bytes[7] == b'D'
            and bytes[8] == b'O' and bytes[9] == b'W' and bytes[10] == b'S'
            and bytes[11] == b'_' and bytes[12] == b'S' and bytes[13] == b'E'
            and bytes[14] == b'N' and bytes[15] == b'T' and bytes[16] == b'I'
            and bytes[17] == b'N' and bytes[18] == b'E' and bytes[19] == b'L'
            and bytes[20] == b'=' and bytes[21] == b'p' and bytes[22] == b'r'
            and bytes[23] == b'e' and bytes[24] == b's' and bytes[25] == b'e'
            and bytes[26] == b'n' and bytes[27] == b't' and bytes[28] == b'-'
            and bytes[29] == 0xe4 and bytes[30] == 0xbd and bytes[31] == 0x8d
        {
            found = true;
        }
        index += 1;
    }
    if not found {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    )
    .expect("write Windows startup decoding source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe Windows startup decoding");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe)
        .args(["alpha", "two 位"])
        .env("NIA_WINDOWS_SENTINEL", "present-位")
        .status_timeout("run emitted Windows startup decoding executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
fn deny_wait4(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;

    // The generated executable inherits this filter. All syscalls except
    // wait4 remain available, so spawn reaches its real failed-child reap path.
    unsafe {
        command.pre_exec(|| {
            let mut filter = [
                libc::sock_filter {
                    code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
                    jt: 0,
                    jf: 0,
                    k: 0,
                },
                libc::sock_filter {
                    code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                    jt: 0,
                    jf: 1,
                    k: libc::SYS_wait4 as u32,
                },
                libc::sock_filter {
                    code: (libc::BPF_RET | libc::BPF_K) as u16,
                    jt: 0,
                    jf: 0,
                    k: libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
                },
                libc::sock_filter {
                    code: (libc::BPF_RET | libc::BPF_K) as u16,
                    jt: 0,
                    jf: 0,
                    k: libc::SECCOMP_RET_ALLOW,
                },
            ];
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_mut_ptr(),
            };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &program as *const libc::sock_fprog,
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(unix)]
#[test]
fn emit_exe_std_process_pipes_survive_closed_parent_standard_descriptors() {
    use std::os::unix::process::CommandExt as _;

    let root = temp_dir("emit_exe_std_process_pipes_survive_closed_parent_standard_descriptors");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"printf collision"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStdout(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let mut stdout = match child.takeStdout() {
        ?value => value,
        null => return process::ExitCode(2)!,
    };
    let mut bytes: [u8; 9] = [0; 9];
    match stdout.readExact(&mut bytes[..]) {
        !ok => { _ = ok; },
        error! => return process::ExitCode(3)!,
    }
    match stdout.close() {
        !ok => { _ = ok; },
        error! => return process::ExitCode(4)!,
    }
    let term = child.wait().?;
    if not term.succeeded() or bytes[0] != b'c' or bytes[1] != b'o'
        or bytes[2] != b'l' or bytes[3] != b'l' or bytes[4] != b'i'
        or bytes[5] != b's' or bytes[6] != b'i' or bytes[7] != b'o'
        or bytes[8] != b'n'
    {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process closed standard descriptors");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let mut run = Command::new(&exe);
    unsafe {
        run.pre_exec(|| {
            libc::close(1);
            Ok(())
        });
    }
    let status = run.status_timeout("run emitted executable with closed standard descriptors");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_spawn_and_wait() {
    let root = temp_dir("emit_exe_std_process_command_spawn_and_wait");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(1)!;
        },
    };
    let pid: process::ProcessId = child.pid();
    if pid.raw() <= 0 {
        return process::ExitCode(3)!;
    }
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(3)!;
    }
    let code = match term.exitCode() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(4)!;
        },
    };
    if code != 0 {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process spawn");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted std process spawn executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_wait_reports_exit_code() {
    let root = temp_dir("emit_exe_std_process_wait_reports_exit_code");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/false"), init.env());
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(1)!;
        },
    };
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    if term.succeeded() {
        return process::ExitCode(3)!;
    }
    let code = match term.exitCode() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(4)!;
        },
    };
    if code != 1 {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process false");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted std process false executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_encodes_text_arguments() {
    let root = temp_dir("emit_exe_std_process_command_encodes_text_arguments");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::mem;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let invalidPath = process::Command::init(std::PathView::init(&"bad\0path"), init.env());
    let mut invalidPathSpawn = invalidPath.spawn();
    match invalidPathSpawn.finish() {
        !child => {
            _ = child;
            return process::ExitCode(7)!;
        },
        process::Error::Path(std::fs::PathError::ContainsNul)! => {},
        error! => {
            _ = error;
            return process::ExitCode(8)!;
        },
    }

    let invalidArguments: [&[char]; 2] = [&"valid", &"bad\0argument"];
    let invalid = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withArguments(&invalidArguments);
    let mut invalidSpawn = invalid.spawn();
    match invalidSpawn.finish() {
        !child => {
            _ = child;
            return process::ExitCode(1)!;
        },
        process::Error::ArgumentContainsNul(1)! => {},
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    }

    let mut tinyStorage: [u8; 1] = [0];
    let mut fixed = mem::FixedBufferAllocator::init(&mut tinyStorage[..]);
    let allocator: &mut mem::Allocator = &mut fixed;
    let noMemory = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    let mut noMemorySpawn = noMemory.spawnWithAllocator(allocator);
    match noMemorySpawn.finish(allocator) {
        !child => {
            _ = child;
            return process::ExitCode(5)!;
        },
        process::Error::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(6)!;
        },
    }

    let arguments: [&[char]; 4] = [&"-c", &"test \"$1\" = \"λ\"", &"nia", &"λ"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(3)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process typed command arguments");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let status =
        Command::new(&exe).status_timeout("run emitted std process typed command executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_paths_lower_with_dynamic_storage() {
    let root = temp_dir("emit_exe_std_process_command_paths_lower_with_dynamic_storage");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::mem;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut page = mem::PageAllocator::init();
    let allocator: &mut mem::Allocator = &mut page;
    let mut longPath = std::Path::init();
    defer longPath.deinit(allocator).?;
    let mut index: usize = 0;
    while index < 5000usize {
        longPath.push(allocator, 'a').?;
        index += 1;
    }

    let executable = process::Command::init(longPath.view(), init.env());
    let mut executableSpawn = executable.spawnWithAllocator(allocator);
    match executableSpawn.finish(allocator) {
        !child => { _ = child; return process::ExitCode(1)!; },
        process::Error::Spawn(
            process::SpawnError::Exec(process::SystemError::TooLong),
        )! => {},
        error! => { _ = error; return process::ExitCode(2)!; },
    }

    let cwd = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withCwd(longPath.view());
    let mut cwdSpawn = cwd.spawnWithAllocator(allocator);
    match cwdSpawn.finish(allocator) {
        !child => { _ = child; return process::ExitCode(3)!; },
        process::Error::Spawn(
            process::SpawnError::Cwd(process::SystemError::TooLong),
        )! => {},
        error! => { _ = error; return process::ExitCode(4)!; },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process dynamic paths");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        Command::new(&exe)
            .status_timeout("run emitted std process dynamic paths executable")
            .code(),
        Some(0)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_configures_exact_environment() {
    let root = temp_dir("emit_exe_std_process_command_configures_exact_environment");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::mem;
using std::process;

fun expectEnvironmentError(
    init: process::Init,
    entries: &[process::EnvEntry],
    expectedIndex: usize,
    expectedCause: process::EnvEntryError,
) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withEnvironment(entries);
    let mut commandSpawn = command.spawn();
    match commandSpawn.finish() {
        !child => {
            _ = child;
            return process::ExitCode(20)!;
        },
        process::Error::Environment { index, cause }! => {
            if index != expectedIndex {
                return process::ExitCode(21)!;
            }
            match cause {
                process::EnvEntryError::EmptyName => match expectedCause {
                    process::EnvEntryError::EmptyName => {},
                    _ => return process::ExitCode(22)!,
                },
                process::EnvEntryError::NameContainsEquals => match expectedCause {
                    process::EnvEntryError::NameContainsEquals => {},
                    _ => return process::ExitCode(23)!,
                },
                process::EnvEntryError::NameContainsNul => match expectedCause {
                    process::EnvEntryError::NameContainsNul => {},
                    _ => return process::ExitCode(24)!,
                },
                process::EnvEntryError::ValueContainsNul => match expectedCause {
                    process::EnvEntryError::ValueContainsNul => {},
                    _ => return process::ExitCode(25)!,
                },
                process::EnvEntryError::DuplicateName(firstIndex) => match expectedCause {
                    process::EnvEntryError::DuplicateName(expectedFirstIndex) => {
                        if firstIndex != expectedFirstIndex {
                            return process::ExitCode(26)!;
                        }
                    },
                    _ => return process::ExitCode(27)!,
                },
            }
        },
        error! => {
            _ = error;
            return process::ExitCode(28)!;
        },
    }
    !()
}

pub fun main(init: process::Init) process::ExitCode!() {
    let exactEnvironment: [process::EnvEntry; 1] = [process::EnvEntry::init(&"MODE", &"λ")];
    let exactArguments: [&[char]; 2] = [
        &"-c",
        &"test \"$MODE\" = \"λ\" && test -z \"${NIA_INHERITED_SENTINEL+x}\"",
    ];
    let exact = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&exactArguments)
        .withEnvironment(&exactEnvironment);
    let mut exactSpawn = exact.spawn();
    let mut exactChild = exactSpawn.finish().?;
    let exactTerm = exactChild.wait().?;
    if not exactTerm.succeeded() {
        return process::ExitCode(1)!;
    }

    let emptyArguments: [&[char]; 2] = [
        &"-c",
        &"test -z \"${NIA_INHERITED_SENTINEL+x}\" && test -z \"${MODE+x}\"",
    ];
    let empty = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&emptyArguments)
        .withoutEnvironment();
    let mut emptySpawn = empty.spawn();
    let mut emptyChild = emptySpawn.finish().?;
    let emptyTerm = emptyChild.wait().?;
    if not emptyTerm.succeeded() {
        return process::ExitCode(2)!;
    }

    let emptyName: [process::EnvEntry; 1] = [process::EnvEntry::init(&"", &"value")];
    expectEnvironmentError(init, &emptyName, 0, process::EnvEntryError::EmptyName).?;

    let equalsName: [process::EnvEntry; 1] = [process::EnvEntry::init(&"BAD=NAME", &"value")];
    expectEnvironmentError(init, &equalsName, 0, process::EnvEntryError::NameContainsEquals).?;

    let nulName: [process::EnvEntry; 1] = [process::EnvEntry::init(&"BAD\0NAME", &"value")];
    expectEnvironmentError(init, &nulName, 0, process::EnvEntryError::NameContainsNul).?;

    let nulValue: [process::EnvEntry; 1] = [process::EnvEntry::init(&"NAME", &"bad\0value")];
    expectEnvironmentError(init, &nulValue, 0, process::EnvEntryError::ValueContainsNul).?;

    let duplicate: [process::EnvEntry; 2] = [
        process::EnvEntry::init(&"NAME", &"first"),
        process::EnvEntry::init(&"NAME", &"second"),
    ];
    expectEnvironmentError(init, &duplicate, 1, process::EnvEntryError::DuplicateName(0)).?;

    let largeValue: [char; 512] = ['x'; 512];
    let largeEnvironment: [process::EnvEntry; 1] = [process::EnvEntry::init(&"LARGE", &largeValue)];
    let mut storage: [u8; 128] = [0; 128];
    let mut fixed = mem::FixedBufferAllocator::init(&mut storage[..]);
    let allocator: &mut mem::Allocator = &mut fixed;
    let noMemory = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withEnvironment(&largeEnvironment);
    let mut noMemorySpawn = noMemory.spawnWithAllocator(allocator);
    match noMemorySpawn.finish(allocator) {
        !child => {
            _ = child;
            return process::ExitCode(3)!;
        },
        process::Error::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(4)!;
        },
    }
    !()
}
"#,
    )
    .expect("write exact command environment source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process exact environment");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let status = Command::new(&exe)
        .env("NIA_INHERITED_SENTINEL", "present")
        .status_timeout("run emitted std process environment executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_keeps_native_invocation_storage_stable() {
    let root = temp_dir("emit_exe_std_process_command_keeps_native_invocation_storage_stable");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::mem;
using std::process;

struct RejectPointerAllocator {
    backing: mem::PageAllocator,
    activeAllocations: usize,
    rejectedPointerTable: bool,
}

extend RejectPointerAllocator {
    fun init() RejectPointerAllocator {
        Self {
            backing: mem::PageAllocator::init(),
            activeAllocations: 0usize,
            rejectedPointerTable: false,
        }
    }

    fun active(&self) usize {
        self.activeAllocations
    }

    fun rejectedPointers(&self) bool {
        self.rejectedPointerTable
    }
}

extend RejectPointerAllocator : mem::Allocator {
    fun alloc(&mut self, layout: mem::Layout) mem::Error!mem::Block {
        if not layout.isEmpty()
            and layout.align() == std::builtin::align[&u8]()
            and not self.rejectedPointerTable
        {
            self.rejectedPointerTable = true;
            return mem::Error::OutOfMemory!;
        }
        let block = self.backing.alloc(layout).?;
        if not block.isEmpty() {
            self.activeAllocations += 1usize;
        }
        !block
    }

    fun free(&mut self, block: mem::Block) mem::Error!() {
        self.backing.free(block).?;
        if not block.isEmpty() {
            if self.activeAllocations == 0usize {
                return mem::Error::Invalid!;
            }
            self.activeAllocations -= 1usize;
        }
        !()
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 35] = [
        &"-c",
        &"test \"$#\" = 32 || exit 1; for value in \"$@\"; do test \"$value\" = \"payload-λ\" || exit 2; done; test \"$E00$E01$E02$E03$E04$E05$E06$E07$E08$E09$E10$E11$E12$E13$E14$E15\" = \"0123456789abcdef\"",
        &"nia",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
        &"payload-λ", &"payload-λ", &"payload-λ", &"payload-λ",
    ];
    let environment: [process::EnvEntry; 16] = [
        process::EnvEntry::init(&"E00", &"0"),
        process::EnvEntry::init(&"E01", &"1"),
        process::EnvEntry::init(&"E02", &"2"),
        process::EnvEntry::init(&"E03", &"3"),
        process::EnvEntry::init(&"E04", &"4"),
        process::EnvEntry::init(&"E05", &"5"),
        process::EnvEntry::init(&"E06", &"6"),
        process::EnvEntry::init(&"E07", &"7"),
        process::EnvEntry::init(&"E08", &"8"),
        process::EnvEntry::init(&"E09", &"9"),
        process::EnvEntry::init(&"E10", &"a"),
        process::EnvEntry::init(&"E11", &"b"),
        process::EnvEntry::init(&"E12", &"c"),
        process::EnvEntry::init(&"E13", &"d"),
        process::EnvEntry::init(&"E14", &"e"),
        process::EnvEntry::init(&"E15", &"f"),
    ];
    let dense = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withEnvironment(&environment);
    let mut denseSpawn = dense.spawn();
    let mut denseChild = denseSpawn.finish().?;
    let term = denseChild.wait().?;
    if not term.succeeded() {
        return process::ExitCode(3)!;
    }

    let mut rejecting = RejectPointerAllocator::init();
    let allocator: &mut mem::Allocator = &mut rejecting;
    let noPointers = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    let mut noPointersSpawn = noPointers.spawnWithAllocator(allocator);
    match noPointersSpawn.finish(allocator) {
        !child => {
            _ = child;
            return process::ExitCode(4)!;
        },
        process::Error::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(5)!;
        },
    }
    if not rejecting.rejectedPointers() {
        return process::ExitCode(6)!;
    }
    if rejecting.active() != 0usize {
        return process::ExitCode(7)!;
    }
    !()
}
"#,
    )
    .expect("write native process invocation ownership source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process native storage ownership");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let status = Command::new(&exe)
        .status_timeout("run emitted std process native storage ownership executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_spawn_attempt_retries_all_staging_owners() {
    let root = temp_dir("emit_exe_std_process_spawn_attempt_retries_all_staging_owners");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::mem;
using std::process;

struct RejectFreeAllocator {
    backing: mem::PageAllocator,
    rejectedFrees: usize,
    liveBlocks: usize,
}

extend RejectFreeAllocator {
    fun init() RejectFreeAllocator {
        Self {
            backing: mem::PageAllocator::init(),
            rejectedFrees: 0,
            liveBlocks: 0,
        }
    }

    fun rejectNext(&mut self, count: usize) () {
        self.rejectedFrees = count;
    }
}

extend RejectFreeAllocator : mem::Allocator {
    fun alloc(&mut self, layout: mem::Layout) mem::Error!mem::Block {
        let block = self.backing.alloc(layout).?;
        if not block.isEmpty() {
            self.liveBlocks += 1;
        }
        !block
    }

    fun free(&mut self, block: mem::Block) mem::Error!() {
        if self.rejectedFrees != 0usize and not block.isEmpty() {
            self.rejectedFrees -= 1;
            return mem::Error::Invalid!;
        }
        self.backing.free(block).?;
        if not block.isEmpty() {
            self.liveBlocks -= 1;
        }
        !()
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 1] = [&"argument"];
    let environment: [process::EnvEntry; 1] = [process::EnvEntry::init(&"NAME", &"value")];
    let failed = process::Command::init(
        std::PathView::init(&"/definitely/missing/nia-spawn-attempt"),
        init.env(),
    ).withArguments(&arguments)
        .withEnvironment(&environment)
        .withCwd(std::PathView::init(&"/"));
    let mut allocator = RejectFreeAllocator::init();
    let mut failedAttempt = failed.spawnWithAllocator(&mut allocator);
    if allocator.liveBlocks != 5usize {
        return process::ExitCode(1)!;
    }
    allocator.rejectNext(5usize);
    match failedAttempt.finish(&mut allocator) {
        !child => { _ = child; return process::ExitCode(2)!; },
        process::Error::Allocation(mem::Error::Invalid)! => {},
        error! => { _ = error; return process::ExitCode(3)!; },
    }
    if allocator.rejectedFrees != 0usize or allocator.liveBlocks != 5usize {
        return process::ExitCode(4)!;
    }
    match failedAttempt.finish(&mut allocator) {
        !child => { _ = child; return process::ExitCode(5)!; },
        process::Error::Spawn(
            process::SpawnError::Exec(process::SystemError::NotFound),
        )! => {},
        error! => { _ = error; return process::ExitCode(6)!; },
    }
    if allocator.liveBlocks != 0usize {
        return process::ExitCode(7)!;
    }

    let succeeded = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    let mut succeededAttempt = succeeded.spawnWithAllocator(&mut allocator);
    allocator.rejectNext(2usize);
    match succeededAttempt.finish(&mut allocator) {
        !child => { _ = child; return process::ExitCode(8)!; },
        process::Error::Allocation(mem::Error::Invalid)! => {},
        error! => { _ = error; return process::ExitCode(9)!; },
    }
    if allocator.rejectedFrees != 0usize or allocator.liveBlocks != 2usize {
        return process::ExitCode(10)!;
    }
    let mut child = succeededAttempt.finish(&mut allocator).?;
    if allocator.liveBlocks != 0usize {
        return process::ExitCode(11)!;
    }
    if not child.wait().?.succeeded() {
        return process::ExitCode(12)!;
    }
    !()
}
"#,
    )
    .expect("write retryable spawn attempt source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("compile retryable spawn attempt fixture");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe).status_timeout("run retryable spawn attempt executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn check_std_process_owner_discarding_spawn_shortcuts_are_absent() {
    let root = temp_dir("check_std_process_owner_discarding_spawn_shortcuts_are_absent");
    let main = root.join("main.nia");
    std::fs::write(
        &main,
        r#"
using std;
using std::mem;
using std::process;

fun probe(command: &process::Command, allocator: &mut mem::Allocator) () {
    _ = command.run();
    _ = command.runWithAllocator(allocator);
    _ = command.spawn().exit();
    _ = command.spawnWithAllocator(allocator).exit();
}

fun main() () {}
"#,
    )
    .expect("write obsolete process spawn shortcut source");

    let output = support::nia_command()
        .arg("check")
        .arg(&main)
        .output_timeout_for_compiler("check obsolete process spawn shortcuts");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    for name in ["run", "runWithAllocator", "exit"] {
        assert!(
            stderr.contains(name),
            "missing diagnostic for {name}:\n{stderr}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_spawn_reap_failure_retains_pid_for_retry() {
    let root = temp_dir("emit_exe_std_process_spawn_reap_failure_retains_pid_for_retry");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(
        std::PathView::init(&"/definitely/missing/nia-reap-owner"),
        init.env(),
    );
    let mut attempt = command.spawn();
    let firstPid = match attempt.finish() {
        !child => { _ = child; return process::ExitCode(1)!; },
        process::Error::Spawn(process::SpawnError::Reap {
            stage: process::SpawnStage::Exec,
            primary: process::SystemError::NotFound,
            cause: process::SystemError::PermissionDenied,
            pid,
        })! => pid.raw(),
        error! => { _ = error; return process::ExitCode(2)!; },
    };
    if firstPid <= 0 {
        return process::ExitCode(3)!;
    }
    match attempt.finish() {
        !child => { _ = child; return process::ExitCode(4)!; },
        process::Error::Spawn(process::SpawnError::Reap {
            stage: process::SpawnStage::Exec,
            primary: process::SystemError::NotFound,
            cause: process::SystemError::PermissionDenied,
            pid,
        })! => {
            if pid.raw() != firstPid {
                return process::ExitCode(5)!;
            }
        },
        error! => { _ = error; return process::ExitCode(6)!; },
    }
    !()
}
"#,
    )
    .expect("write retryable spawn reap owner source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("compile retryable spawn reap owner fixture");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let mut command = Command::new(&exe);
    deny_wait4(&mut command);
    let status = command.status_timeout("run retryable spawn reap owner executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_ignore_stdout() {
    let root = temp_dir("emit_exe_std_process_command_can_ignore_stdout");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 1] = [&"ignored-output"];
    let command = process::Command::init(std::PathView::init(&"/bin/echo"), init.env())
        .withArguments(&arguments)
        .withStdout(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(3)!;
    }
    let mut buffer: [u8; 64] = [0; 64];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.writeAll(&b"ok").?;
    stdout.flush().?;
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process ignore stdout");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output =
        Command::new(&exe).output_timeout_for_runtime("run emitted std process stdio executable");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"ok");
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_ignore_stderr() {
    let root = temp_dir("emit_exe_std_process_command_can_ignore_stderr");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"echo ignored-error >&2"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStderr(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(3)!;
    }
    let mut buffer: [u8; 64] = [0; 64];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.writeAll(&b"ok").?;
    stdout.flush().?;
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process ignore stderr");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output =
        Command::new(&exe).output_timeout_for_runtime("run emitted std process stderr executable");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"ok");
    assert_eq!(output.stderr, b"");
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_ignore_all_stdio() {
    let root = temp_dir("emit_exe_std_process_command_can_ignore_all_stdio");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"cat >/dev/null; echo ignored-output; echo ignored-error >&2"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStdin(process::StdIo::Ignore)
        .withStdout(process::StdIo::Ignore)
        .withStderr(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(3)!;
    }
    let mut buffer: [u8; 64] = [0; 64];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.writeAll(&b"ok").?;
    stdout.flush().?;
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process ignore all stdio");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process all stdio executable");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"ok");
    assert_eq!(output.stderr, b"");
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_spawn_reports_exec_error() {
    let root = temp_dir("emit_exe_std_process_command_spawn_reports_exec_error");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(
        std::PathView::init(&"/definitely/not/a/nia/process-test-binary"),
        init.env(),
    );
    let mut spawn = command.spawn();
    let child = match spawn.finish() {
        !value => {
            value
        },
        process::Error::Spawn(process::SpawnError::Exec(process::SystemError::NotFound))! => return !(),
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    };
    _ = child;
    return process::ExitCode(3)!;
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process exec error");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process exec error executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_failed_spawn_cleans_pipe_handles() {
    let root = temp_dir("emit_exe_std_process_failed_spawn_cleans_pipe_handles");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let badPath = std::PathView::init(&"/definitely/not/a/nia/process-test-binary");
    let mut index = 0;
    while index < 128 {
        let bad = process::Command::init(badPath, init.env())
            .withStdin(process::StdIo::Pipe)
            .withStdout(process::StdIo::Pipe)
            .withStderr(process::StdIo::Pipe);
        let mut spawn = bad.spawn();
        let child = match spawn.finish() {
            !value => {
                value
            },
            error! => {
                if error is process::Error::Spawn(process::SpawnError::Exec(_)) {
                    index += 1;
                    continue;
                } else {
                    return process::ExitCode(2)!;
                }
            },
        };
        _ = child;
        return process::ExitCode(3)!;
    }

    let good = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withStdin(process::StdIo::Ignore)
        .withStdout(process::StdIo::Ignore)
        .withStderr(process::StdIo::Ignore);
    let mut goodSpawn = good.spawn();
    let mut goodChild = goodSpawn.finish().?;
    let term = match goodChild.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(5)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(6)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process failed spawn cleanup");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process failed spawn cleanup executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_pipe_stdout() {
    let root = temp_dir("emit_exe_std_process_command_can_pipe_stdout");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"printf pipe-output"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStdout(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    let mut stdout = match child.takeStdout() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(3)!;
        },
    };
    let mut readBuffer: [u8; 16] = [0; 16];
    let mut output: [u8; 11] = [0; 11];
    {
        let mut reader = stdout.buffered(&mut readBuffer[..]);
        reader.readExact(&mut output[..]).?;
    }
    stdout.close().?;
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(4)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(5)!;
    }
    let expected: [u8; 11] = [
        b'p',
        b'i',
        b'p',
        b'e',
        b'-',
        b'o',
        b'u',
        b't',
        b'p',
        b'u',
        b't',
    ];
    let mut index = 0usize;
    while index < output.len() {
        if output[index] != expected[index] {
            return process::ExitCode(6)!;
        }
        index += 1usize;
    }
    !()
}

"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process pipe stdout");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process pipe stdout executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_pipe_stderr() {
    let root = temp_dir("emit_exe_std_process_command_can_pipe_stderr");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"printf pipe-error >&2"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStderr(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => value,
        error! => {
            _ = error;
            return process::ExitCode(1)!;
        },
    };
    let mut stderr = match child.takeStderr() {
        ?value => value,
        null => return process::ExitCode(2)!,
    };
    let mut output: [u8; 10] = [0; 10];
    stderr.readExact(&mut output[..]).?;
    stderr.close().?;
    let term = child.wait().?;
    if not term.succeeded() {
        return process::ExitCode(3)!;
    }
    let expected: [u8; 10] = [b'p', b'i', b'p', b'e', b'-', b'e', b'r', b'r', b'o', b'r'];
    if not (&output[..]).equals(&expected[..]) {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process pipe stderr");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process pipe stderr executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_pipe_stdout_reports_eof_after_child_exit() {
    let root = temp_dir("emit_exe_std_process_pipe_stdout_reports_eof_after_child_exit");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withStdout(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    let mut stdout = match child.takeStdout() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(3)!;
        },
    };
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(4)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(5)!;
    }
    let mut byte: [u8; 1] = [0];
    let amount = match stdout.read(&mut byte[..]) {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(6)!;
        },
    };
    stdout.close().?;
    stdout.close().?;
    match stdout.read(&mut byte[..]) {
        !value => {
            _ = value;
            return process::ExitCode(8)!;
        },
        io::Error::Closed! => {},
        error! => {
            _ = error;
            return process::ExitCode(9)!;
        },
    }
    if amount != 0usize {
        return process::ExitCode(7)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process pipe stdout eof");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process pipe stdout eof executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_pipe_stdin_and_stdout() {
    let root = temp_dir("emit_exe_std_process_command_can_pipe_stdin_and_stdout");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/cat"), init.env())
        .withStdin(process::StdIo::Pipe)
        .withStdout(process::StdIo::Pipe);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };

    let mut stdin = match child.takeStdin() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(3)!;
        },
    };
    let mut writeBuffer: [u8; 16] = [0; 16];
    {
        let mut writer = stdin.buffered(&mut writeBuffer[..]);
        writer.writeAll(&b"roundtrip").?;
        writer.flush().?;
    }
    stdin.close().?;

    let mut stdout = match child.takeStdout() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(4)!;
        },
    };
    let mut output: [u8; 9] = [0; 9];
    stdout.readExact(&mut output[..]).?;
    stdout.close().?;

    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(5)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(6)!;
    }

    let expected: [u8; 9] = [b'r', b'o', b'u', b'n', b'd', b't', b'r', b'i', b'p'];
    let mut index = 0usize;
    while index < output.len() {
        if output[index] != expected[index] {
            return process::ExitCode(7)!;
        }
        index += 1usize;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process pipe stdin stdout");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process pipe stdin stdout executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_wait_closes_owned_stdin_pipe() {
    let root = temp_dir("emit_exe_std_process_wait_closes_owned_stdin_pipe");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/cat"), init.env())
        .withStdin(process::StdIo::Pipe)
        .withStdout(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(3)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process wait closes stdin");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process wait closes stdin executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_wait_is_repeatable() {
    let root = temp_dir("emit_exe_std_process_wait_is_repeatable");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    let first = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(3)!;
        },
    };
    let second = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(4)!;
        },
    };
    if not first.succeeded() or not second.succeeded() {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process repeat wait");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process repeat wait executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_try_wait_reports_exit() {
    let root = temp_dir("emit_exe_std_process_try_wait_reports_exit");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env());
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    // Observe the exit without reaping it. Only tryWait may consume the
    // child's status. The harness bounds the entire process tree.
    let mut info: [u64; INFO_WORDS] = [0; INFO_WORDS];
    let mut ready: isize = -INTERRUPTED;
    while ready == -INTERRUPTED {
        ready = std::os::linux::syscall::syscall5(
            WAIT_ID, BY_PID, child.pid().raw() as usize,
            &mut info as usize, EXITED_NO_REAP, 0,
        );
    }
    if ready != 0 { return process::ExitCode(8)!; }
    let first = match child.tryWait() {
        !value => value,
        error! => return process::ExitCode(3)!,
    };
    match first {
        ?term => {
            if not term.succeeded() { return process::ExitCode(4)!; }
        },
        null => return process::ExitCode(9)!,
    }
    let again = match child.tryWait() {
        !value => value,
        error! => return process::ExitCode(5)!,
    };
    match again {
        ?cached => {
            if not cached.succeeded() { return process::ExitCode(6)!; }
        },
        null => return process::ExitCode(7)!,
    }
    !()
}
"#
        .replace(
            "INFO_WORDS",
            &size_of::<libc::siginfo_t>().div_ceil(8).to_string(),
        )
        .replace("INTERRUPTED", &libc::EINTR.to_string())
        .replace("WAIT_ID", &libc::SYS_waitid.to_string())
        .replace("BY_PID", &libc::P_PID.to_string())
        .replace(
            "EXITED_NO_REAP",
            &(libc::WEXITED | libc::WNOWAIT).to_string(),
        ),
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process try wait");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process try wait executable");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_try_wait_keeps_owned_stdin_pipe_open() {
    let root = temp_dir("emit_exe_std_process_try_wait_keeps_owned_stdin_pipe_open");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/cat"), init.env())
        .withStdin(process::StdIo::Pipe)
        .withStdout(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    let first = match child.tryWait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(3)!;
        },
    };
    match first {
        ?term => {
            _ = term;
            return process::ExitCode(4)!;
        },
        null => {},
    }
    child.closeStdin().?;
    let term = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(5)!;
        },
    };
    if not term.succeeded() {
        return process::ExitCode(6)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process try wait keeps stdin");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process try wait keeps stdin executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_kill_terminates_child() {
    let root = temp_dir("emit_exe_std_process_kill_terminates_child");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"while true; do sleep 1; done"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStdout(process::StdIo::Ignore)
        .withStderr(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    let term = match child.kill() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(3)!;
        },
    };
    let signal = match term.signalCode() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(4)!;
        },
    };
    if signal != 15 {
        return process::ExitCode(5)!;
    }
    let cached = match child.wait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(6)!;
        },
    };
    let cachedSignal = match cached.signalCode() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(7)!;
        },
    };
    if cachedSignal != 15 {
        return process::ExitCode(8)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process kill");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output =
        Command::new(&exe).output_timeout_for_runtime("run emitted std process kill executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_kill_with_uses_requested_signal() {
    let root = temp_dir("emit_exe_std_process_kill_with_uses_requested_signal");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-c", &"while true; do sleep 1; done"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withStdout(process::StdIo::Ignore)
        .withStderr(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = match spawn.finish() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(2)!;
        },
    };
    match child.killWith(999i32 as process::Signal) {
        !value => {
            _ = value;
            return process::ExitCode(10)!;
        },
        process::Error::Kill(process::SystemError::Invalid)! => {},
        error! => {
            _ = error;
            return process::ExitCode(11)!;
        },
    }
    let term = match child.killWith(process::Signal::Kill) {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(3)!;
        },
    };
    let signal = match term.signalCode() {
        ?value => {
            value
        },
        null => {
            return process::ExitCode(4)!;
        },
    };
    if signal != 9 {
        return process::ExitCode(5)!;
    }
    let cached = match child.tryWait() {
        !value => {
            value
        },
        error! => {
            return process::ExitCode(6)!;
        },
    };
    match cached {
        ?cachedTerm => {
            let cachedSignal = match cachedTerm.signalCode() {
                ?value => {
                    value
                },
                null => {
                    return process::ExitCode(7)!;
                },
            };
            if cachedSignal != 9 {
                return process::ExitCode(8)!;
            }
        },
        null => {
            return process::ExitCode(9)!;
        },
    }
    !()
}

"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process kill with signal");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process kill with signal executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn emit_exe_std_process_windows_kill_with_uses_windows_termination_semantics() {
    let root =
        temp_dir("emit_exe_std_process_windows_kill_with_uses_windows_termination_semantics");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let arguments: [&[char]; 2] = [&"-t", &"127.0.0.1"];
    let command = process::Command::init(
        std::PathView::init(&"C:\\Windows\\System32\\ping.exe"),
        init.env(),
    ).withArguments(&arguments)
        .withStdout(process::StdIo::Ignore)
        .withStderr(process::StdIo::Ignore);
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    match child.killWith(999i32 as process::Signal) {
        !value => {
            _ = value;
            return process::ExitCode(1)!;
        },
        process::Error::Kill(process::SystemError::Invalid)! => {},
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    }
    let term = child.killWith(process::Signal::Kill).?;
    match term.exitCode() {
        ?1 => {},
        _ => return process::ExitCode(3)!,
    }
    !()
}
"#,
    )
    .expect("write Windows kill semantics source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe Windows kill semantics");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe).status_timeout("run emitted Windows kill semantics executable");
    assert_eq!(status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_can_set_cwd() {
    let root = temp_dir("emit_exe_std_process_command_can_set_cwd");
    let child_dir = root.join("child-cwd");
    std::fs::create_dir(&child_dir).expect("create child cwd");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    let cwd_literal = child_dir.display().to_string();
    std::fs::write(
        &main,
        format!(
            r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {{
    let arguments: [&[char]; 2] = [&"-c", &"test \"$(basename \"$PWD\")\" = child-cwd"];
    let command = process::Command::init(std::PathView::init(&"/bin/sh"), init.env())
        .withArguments(&arguments)
        .withCwd(std::PathView::init(&"{cwd_literal}"));
    let mut spawn = command.spawn();
    let mut child = spawn.finish().?;
    let term = match child.wait() {{
        !value => {{
            value
        }},
        error! => {{
            return process::ExitCode(3)!;
        }},
    }};
    if not term.succeeded() {{
        return process::ExitCode(4)!;
    }}
    !{{}}
}}
"#,
            cwd_literal = cwd_literal
        ),
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process cwd");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output =
        Command::new(&exe).output_timeout_for_runtime("run emitted std process cwd executable");
    assert_eq!(output.status.code(), Some(0));
}

#[cfg(target_os = "linux")]
#[test]
fn emit_exe_std_process_command_reports_cwd_spawn_stage() {
    let root = temp_dir("emit_exe_std_process_command_reports_cwd_spawn_stage");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let command = process::Command::init(std::PathView::init(&"/bin/true"), init.env())
        .withCwd(std::PathView::init(&"/definitely/not/a/nia/process-test-cwd"));
    let mut spawn = command.spawn();
    let child = match spawn.finish() {
        !value => {
            value
        },
        process::Error::Spawn(process::SpawnError::Cwd(process::SystemError::NotFound))! => return !(),
        error! => {
            _ = error;
            return process::ExitCode(3)!;
        },
    };
    _ = child;
    return process::ExitCode(4)!;
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std process cwd stage");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let output = Command::new(&exe)
        .output_timeout_for_runtime("run emitted std process cwd stage executable");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn emit_exe_discards_indirect_return_call_in_loop() {
    let root = temp_dir("emit_exe_discards_indirect_return_call_in_loop");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process::{Init, ExitCode};

fun shouldSkip(arg: std::process::Arg) bool {
    _ = arg;
    false
}

pub fun main(init: Init) ExitCode!() {
    let args = init.args();
    let mut paths = args.skipProgram();
    while true {
        let path = match paths.next() {
            ?value => {
                value
            },
            null => {
                break;
            },
        };
        if shouldSkip(path) {
            _ = paths.next();
            continue;
        }
        _ = path;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe discarded indirect return call");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_resolves_unqualified_extension_helpers() {
    let root = temp_dir("emit_exe_resolves_unqualified_extension_helpers");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

struct S {}

extend S {
    fun helper() i32 {
        41
    }

    fun method(&self) i32 {
        helper() + 1
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let value = S {};
    if value.method() != 42 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe extension helper");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status = Command::new(&exe).status_timeout("run emitted extension helper executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_exposes_std_root_text_and_cstring() {
    let root = temp_dir("emit_exe_exposes_std_root_text_and_cstring");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::slice;
using std::unicode;
using std::fmt;
using std::mem;
using std::process;

struct FailFreeAllocator {
    backing: mem::PageAllocator,
    failNextFree: bool,
    liveBlocks: usize,
}

extend FailFreeAllocator {
    fun init() FailFreeAllocator {
        Self {
            backing: mem::PageAllocator::init(),
            failNextFree: false,
            liveBlocks: 0,
        }
    }

    fun failNext(&mut self) () {
        self.failNextFree = true;
    }
}

extend FailFreeAllocator : mem::Allocator {
    fun alloc(&mut self, layout: mem::Layout) mem::Error!mem::Block {
        let block = self.backing.alloc(layout).?;
        if not block.isEmpty() {
            self.liveBlocks += 1;
        }
        !block
    }

    fun free(&mut self, block: mem::Block) mem::Error!() {
        if self.failNextFree and not block.isEmpty() {
            self.failNextFree = false;
            return mem::Error::Invalid!;
        }
        self.backing.free(block).?;
        if not block.isEmpty() {
            self.liveBlocks -= 1;
        }
        !()
    }
}

fun hasUtf8Error(
    result: std::TextError!std::String,
    expected: std::unicode::Utf8DecodeError,
) bool {
    match result {
        !value => {
            _ = value;
            false
        },
        std::TextError::InvalidUtf8(actual)! => actual == expected,
        std::TextError::Allocation(error)! => {
            _ = error;
            false
        },
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    let mut pageAllocator = mem::PageAllocator::init();
    let page: &mut mem::Allocator = &mut pageAllocator;

    if std::CStringView::fromBytes(&b"nia\0") is !value {
        if value.len() != 3 {
            return process::ExitCode(1)!;
        }
        let bytes = value.bytes();
        if bytes[0] != b'n' or bytes[1] != b'i' or bytes[2] != b'a' {
            return process::ExitCode(2)!;
        }
    } else {
        return process::ExitCode(3)!;
    }
    match std::CStringView::fromBytes(&b"nia") {
        !invalid => {
            _ = invalid;
            return process::ExitCode(4)!;
        },
        std::CStringError::MissingTerminator! => {},
        error! => {
            return process::ExitCode(8)!;
        },
    }
    match std::CStringView::fromBytes(&b"") {
        !invalid => {
            _ = invalid;
            return process::ExitCode(9)!;
        },
        std::CStringError::EmptyInput! => {},
        error! => {
            return process::ExitCode(10)!;
        },
    }
    match std::CStringView::fromBytes(&b"n\0ia\0") {
        !invalid => {
            _ = invalid;
            return process::ExitCode(11)!;
        },
        std::CStringError::InteriorNul! => {},
        error! => {
            return process::ExitCode(12)!;
        },
    }
    if std::CStringView::fromBytes(&b"\0") is !empty {
        if not empty.isEmpty() {
            return process::ExitCode(13)!;
        }
    } else {
        return process::ExitCode(14)!;
    }
    let cstrBytes = b"nia\0";
    let ptr = (&cstrBytes).ptr();
    if ptr[0] != b'n' or ptr[1] != b'i' or ptr[2] != b'a' or ptr[3] != 0u8 {
        return process::ExitCode(5)!;
    }

    let mut ownedCstring = std::CString::fromBytes(page, &b"owned").?;
    defer ownedCstring.deinit(page).?;
    if ownedCstring.len() != 5
        or ownedCstring.bytes()[0] != b'o'
        or ownedCstring.rawPtr()[5] != 0
        or ownedCstring.view().len() != 5
    {
        return process::ExitCode(51)!;
    }
    let mut emptyCstring = std::CString::init(page).?;
    defer emptyCstring.deinit(page).?;
    if not emptyCstring.isEmpty() or emptyCstring.nulTerminatedBytes().len() != 1 {
        return process::ExitCode(58)!;
    }
    let borrowedCstring = match std::CStringView::fromBytes(&b"copy\0") {
        !value => value,
        error! => {
            _ = error;
            return process::ExitCode(52)!;
        },
    };
    let mut copiedCstring = std::CString::fromView(page, borrowedCstring).?;
    defer copiedCstring.deinit(page).?;
    if not copiedCstring.view().bytes().equals(&b"copy") {
        return process::ExitCode(52)!;
    }
    let mut unicodeCstring = std::CString::fromText(page, &"nia λ").?;
    defer unicodeCstring.deinit(page).?;
    if unicodeCstring.bytes().len() != 6 or unicodeCstring.rawPtr()[5] != 0xbbu8 {
        return process::ExitCode(53)!;
    }
    match std::CString::fromBytes(page, &b"bad\0input") {
        !value => {
            _ = value;
            return process::ExitCode(54)!;
        },
        std::CStringBuildError::ContainsNul! => {},
        error! => {
            _ = error;
            return process::ExitCode(55)!;
        },
    }
    match std::CString::fromText(page, &"bad\0input") {
        !value => {
            _ = value;
            return process::ExitCode(59)!;
        },
        std::CStringBuildError::ContainsNul! => {},
        error! => {
            _ = error;
            return process::ExitCode(60)!;
        },
    }
    let mut cstringTiny: [u8; 1] = [0];
    let mut cstringFixed = mem::FixedBufferAllocator::init(&mut cstringTiny[..]);
    match std::CString::fromText(&mut cstringFixed, &"out") {
        !value => {
            _ = value;
            return process::ExitCode(56)!;
        },
        std::CStringBuildError::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(57)!;
        },
    }

    let utf8: [u8; 6] = [b'n', b'i', b'a', b' ', 0xceu8, 0xbbu8];
    if std::String::fromUtf8(page, &utf8) is !value {
        let mut decoded = value;
        defer decoded.deinit(page).?;
        let expected = "nia lambda";
        let mut index = 0usize;
        for &ch in decoded.text().iter() {
            if index < 4usize {
                if ch != expected[index] {
                    return process::ExitCode(15)!;
                }
            } else if ch.codepoint() != 0x03bbu32 {
                return process::ExitCode(16)!;
            }
            index += 1usize;
        }
        if index != 5usize {
            return process::ExitCode(17)!;
        }
    } else {
        return process::ExitCode(18)!;
    }

    if std::String::fromUtf8(page, &b"") is !empty {
        let mut emptyText = empty;
        defer emptyText.deinit(page).?;
        if emptyText.text().len() != 0usize {
            return process::ExitCode(19)!;
        }
    } else {
        return process::ExitCode(20)!;
    }

    let truncated: [u8; 2] = [0xe2u8, 0x82u8];
    if not hasUtf8Error(
        std::String::fromUtf8(page, &truncated),
        std::unicode::Utf8DecodeError::Truncated,
    ) {
        return process::ExitCode(21)!;
    }
    let invalidLeading: [u8; 1] = [0xffu8];
    if not hasUtf8Error(
        std::String::fromUtf8(page, &invalidLeading),
        std::unicode::Utf8DecodeError::InvalidLeadingByte,
    ) {
        return process::ExitCode(22)!;
    }
    let invalidContinuation: [u8; 3] = [0xe2u8, 0x28u8, 0xa1u8];
    if not hasUtf8Error(
        std::String::fromUtf8(page, &invalidContinuation),
        std::unicode::Utf8DecodeError::InvalidContinuation,
    ) {
        return process::ExitCode(23)!;
    }
    let overlong: [u8; 2] = [0xc0u8, 0x80u8];
    if not hasUtf8Error(
        std::String::fromUtf8(page, &overlong),
        std::unicode::Utf8DecodeError::Overlong,
    ) {
        return process::ExitCode(24)!;
    }
    let invalidScalar: [u8; 3] = [0xedu8, 0xa0u8, 0x80u8];
    if not hasUtf8Error(
        std::String::fromUtf8(page, &invalidScalar),
        std::unicode::Utf8DecodeError::InvalidScalar,
    ) {
        return process::ExitCode(25)!;
    }

    let mut tiny: [u8; 1] = [0];
    let mut fixed = mem::FixedBufferAllocator::init(&mut tiny[..]);
    match std::String::fromUtf8(&mut fixed, &b"nia") {
        !value => {
            _ = value;
            return process::ExitCode(26)!;
        },
        std::TextError::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(27)!;
        },
    }

    let mut text = std::String::fromSlice(page, &"nia").?;
    defer text.deinit(page).?;
    text.append(page, &" std").?;
    if text.text().len() != 7usize {
        return process::ExitCode(6)!;
    }

    let suffix: [u8; 3] = [b' ', 0xceu8, 0xbbu8];
    match text.appendUtf8(page, &suffix) {
        !ok => { _ = ok; },
        error! => {
            _ = error;
            return process::ExitCode(28)!;
        },
    }
    if text.text().len() != 9usize or text.text()[8].codepoint() != 0x03bbu32 {
        return process::ExitCode(29)!;
    }

    let invalidSuffix: [u8; 4] = [b'x', 0xe2u8, 0x28u8, 0xa1u8];
    match text.appendUtf8(page, &invalidSuffix) {
        !ok => {
            _ = ok;
            return process::ExitCode(30)!;
        },
        std::TextError::InvalidUtf8(std::unicode::Utf8DecodeError::InvalidContinuation)! => {},
        error! => {
            _ = error;
            return process::ExitCode(31)!;
        },
    }
    if text.text().len() != 9usize or text.text()[8].codepoint() != 0x03bbu32 {
        return process::ExitCode(32)!;
    }

    let mut appendStorage: [u8; 12] = [0; 12];
    let mut appendAllocator = mem::FixedBufferAllocator::init(&mut appendStorage[..]);
    let mut boundedText = match std::String::fromUtf8(&mut appendAllocator, &b"ok") {
        !value => value,
        error! => {
            _ = error;
            return process::ExitCode(33)!;
        },
    };
    defer boundedText.deinit(&mut appendAllocator).?;
    match boundedText.appendUtf8(&mut appendAllocator, &b"!") {
        !ok => {
            _ = ok;
            return process::ExitCode(34)!;
        },
        std::TextError::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(35)!;
        },
    }
    if boundedText.text().len() != 2usize
        or boundedText.text()[0] != 'o'
        or boundedText.text()[1] != 'k'
    {
        return process::ExitCode(36)!;
    }

    let answer = 42;
    let formattedScalar = text.text()[8];
    let formatArgs: [&fmt::Format; 2] = [&answer, &formattedScalar];
    match text.appendFormat(page, &" value={} {}", &formatArgs) {
        !ok => { _ = ok; },
        error! => {
            _ = error;
            return process::ExitCode(37)!;
        },
    }
    if text.text().len() != 20usize
        or text.text()[8].codepoint() != 0x03bbu32
        or text.text()[16] != '4'
        or text.text()[17] != '2'
        or text.text()[19].codepoint() != 0x03bbu32
    {
        return process::ExitCode(38)!;
    }

    match text.appendFormat(page, &"partial {", &[]) {
        !ok => {
            _ = ok;
            return process::ExitCode(39)!;
        },
        std::TextFormatError::Format(fmt::Error::InvalidTemplate)! => {},
        error! => {
            _ = error;
            return process::ExitCode(40)!;
        },
    }
    if text.text().len() != 20usize or text.text()[19].codepoint() != 0x03bbu32 {
        return process::ExitCode(41)!;
    }

    let invalidFormattedBytes: [u8; 1] = [0xffu8];
    let invalidFormatArgs: [&fmt::Format; 1] = [&invalidFormattedBytes[..]];
    match text.appendFormat(page, &"{}", &invalidFormatArgs) {
        !ok => {
            _ = ok;
            return process::ExitCode(42)!;
        },
        std::TextFormatError::InvalidUtf8(std::unicode::Utf8DecodeError::InvalidLeadingByte)! => {},
        error! => {
            _ = error;
            return process::ExitCode(43)!;
        },
    }
    if text.text().len() != 20usize or text.text()[19].codepoint() != 0x03bbu32 {
        return process::ExitCode(44)!;
    }

    let boundedFormatArgs: [&fmt::Format; 1] = [&answer];
    match boundedText.appendFormat(&mut appendAllocator, &"{}", &boundedFormatArgs) {
        !ok => {
            _ = ok;
            return process::ExitCode(45)!;
        },
        std::TextFormatError::Allocation(mem::Error::OutOfMemory)! => {},
        error! => {
            _ = error;
            return process::ExitCode(46)!;
        },
    }
    if boundedText.text().len() != 2usize
        or boundedText.text()[0] != 'o'
        or boundedText.text()[1] != 'k'
    {
        return process::ExitCode(47)!;
    }

    let mut cleanupAllocator = FailFreeAllocator::init();
    let mut cleanupText = std::String::initCapacity(&mut cleanupAllocator, 32usize).?;
    cleanupText.append(&mut cleanupAllocator, &"base").?;
    cleanupAllocator.failNext();
    let cleanupFormatArgs: [&fmt::Format; 1] = [&answer];
    match cleanupText.appendFormat(&mut cleanupAllocator, &" {}", &cleanupFormatArgs) {
        !ok => {
            _ = ok;
            return process::ExitCode(48)!;
        },
        std::TextFormatError::Allocation(mem::Error::Invalid)! => {},
        error! => {
            _ = error;
            return process::ExitCode(49)!;
        },
    }
    if not cleanupText.equals(&"base") {
        return process::ExitCode(50)!;
    }

    match cleanupText.appendFormat(&mut cleanupAllocator, &" {}", &cleanupFormatArgs) {
        !ok => {
            _ = ok;
        },
        error! => {
            _ = error;
            return process::ExitCode(52)!;
        },
    }
    if not cleanupText.equals(&"base 42") {
        return process::ExitCode(53)!;
    }

    cleanupAllocator.failNext();
    match cleanupText.appendFormat(&mut cleanupAllocator, &"{}", &invalidFormatArgs) {
        !ok => {
            _ = ok;
            return process::ExitCode(54)!;
        },
        std::TextFormatError::InvalidUtf8(std::unicode::Utf8DecodeError::InvalidLeadingByte)! => {},
        error! => {
            _ = error;
            return process::ExitCode(55)!;
        },
    }
    if not cleanupText.equals(&"base 42") {
        return process::ExitCode(56)!;
    }
    cleanupAllocator.failNext();
    match cleanupText.deinit(&mut cleanupAllocator) {
        !ok => {
            _ = ok;
            return process::ExitCode(57)!;
        },
        mem::Error::Invalid! => {},
        error! => {
            _ = error;
            return process::ExitCode(58)!;
        },
    }
    if cleanupAllocator.liveBlocks != 1usize {
        return process::ExitCode(59)!;
    }
    cleanupText.deinit(&mut cleanupAllocator).?;
    if cleanupAllocator.liveBlocks != 0usize {
        return process::ExitCode(60)!;
    }

    let mut transferText = std::String::initCapacity(&mut cleanupAllocator, 32usize).?;
    transferText.append(&mut cleanupAllocator, &"move").?;
    cleanupAllocator.failNext();
    match transferText.appendFormat(&mut cleanupAllocator, &" {}", &cleanupFormatArgs) {
        !ok => {
            _ = ok;
            return process::ExitCode(161)!;
        },
        std::TextFormatError::Allocation(mem::Error::Invalid)! => {},
        error! => {
            _ = error;
            return process::ExitCode(162)!;
        },
    }
    cleanupAllocator.failNext();
    match transferText.intoOwnedSlice(&mut cleanupAllocator) {
        !unexpected => {
            _ = unexpected;
            return process::ExitCode(163)!;
        },
        mem::Error::Invalid! => {},
        error! => {
            _ = error;
            return process::ExitCode(164)!;
        },
    }
    if not transferText.equals(&"move") or cleanupAllocator.liveBlocks != 2usize {
        return process::ExitCode(165)!;
    }
    let mut transferredText = transferText.intoOwnedSlice(&mut cleanupAllocator).?;
    if not transferredText.asSlice().equals(&"move") {
        return process::ExitCode(166)!;
    }
    transferredText.deinit(&mut cleanupAllocator).?;
    if cleanupAllocator.liveBlocks != 0usize {
        return process::ExitCode(167)!;
    }

    let mut path = std::Path::fromView(page, std::PathView::init(&"root")).?;
    defer path.deinit(page).?;
    path.joinComponent(page, &"child").?;
    if path.view().text().len() != 10usize {
        return process::ExitCode(7)!;
    }
    _ = init;
    !()
}
"#,
    )
    .expect("write test source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std root text and CStringView");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let status =
        Command::new(&exe).status_timeout("run emitted std root text and CStringView executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_links_freestanding_executable() {
    let root = temp_dir("emit_exe_links_freestanding_executable");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(7)!
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(7));
}

#[test]
fn emit_exe_runs_slice_trait_object_dynamic_dispatch() {
    let root = temp_dir("emit_exe_runs_slice_trait_object_dynamic_dispatch");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

trait Source {
    fun get(& self) i32;
}

extend[T] [T] : Source {
    fun get(& self) i32 {
        self.len() as i32
    }
}

fun read(source: & Source) i32 {
    source.get()
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut values: [i32; 3] = [1, 2, 3];
    process::ExitCode(read(&values[..]))!
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(3));
}

#[test]
fn emit_exe_links_slice_trait_object_adapters_from_multiple_modules() {
    let root = temp_dir("emit_exe_links_slice_trait_object_adapters_from_multiple_modules");
    let main = root.join("main.nia");
    let left = root.join("left.nia");
    let right = root.join("right.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
pub module left;
pub module right;

using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    left::write(init).?;
    right::write(init).?;
    !()
}
"#,
    )
    .expect("write main source");
    std::fs::write(
        &left,
        r#"
using std::fmt;
using std::io;
using std::process;

pub fun write(init: process::Init) process::ExitCode!() {
    let mut buffer = [0u8; 128];
    let mut stdout = io::FileWriter::stdout(&mut buffer);
    defer stdout.flush().?;
    let text = b"left";
    !(stdout.print(&"{}\n", &[&text[..]]).?)
}
"#,
    )
    .expect("write left source");
    std::fs::write(
        &right,
        r#"
using std::fmt;
using std::io;
using std::process;

pub fun write(init: process::Init) process::ExitCode!() {
    let mut buffer = [0u8; 128];
    let mut stdout = io::FileWriter::stdout(&mut buffer);
    defer stdout.flush().?;
    let text = b"right";
    !(stdout.print(&"{}\n", &[&text[..]]).?)
}
"#,
    )
    .expect("write right source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_runs_slice_trait_object_dispatch_with_zst_argument() {
    let root = temp_dir("emit_exe_runs_slice_trait_object_dispatch_with_zst_argument");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

struct Empty {}

trait Source {
    fun add(& self, empty: Empty, rhs: i32) i32;
}

extend[T] [T] : Source {
    fun add(& self, empty: Empty, rhs: i32) i32 {
        _ = empty;
        self.len() as i32 + rhs
    }
}

fun read(source: & Source) i32 {
    source.add({}, 4)
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut values: [i32; 3] = [1, 2, 3];
    process::ExitCode(read(&values[..]))!
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(7));
}

#[test]
fn emit_exe_links_freestanding_u128_division_builtins() {
    let root = temp_dir("emit_exe_links_freestanding_u128_division_builtins");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let argc = init.argc();
    let value = (1u128 << 100u32) + 12345u128;
    let by = argc as u128 + 53u128;
    let q = value / by;
    let r = value % by;
    if q * by + r != value {
        return process::ExitCode(1)!;
    }
    if r >= by {
        return process::ExitCode(2)!;
    }

    let highBit = 1u128 << 127u32;
    let max = u128::MAX;
    if max / highBit != 1u128 or max % highBit != highBit - 1u128 {
        return process::ExitCode(3)!;
    }
    let highDivisor = highBit + 5u128;
    if max / highDivisor != 1u128 or max % highDivisor != highBit - 6u128 {
        return process::ExitCode(4)!;
    }
    if 123u128 / highDivisor != 0u128 or 123u128 % highDivisor != 123u128 {
        return process::ExitCode(5)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    // Size optimization can turn shifts inside the division runtime itself
    // into compiler-rt calls. Link and execute that dependency closure too.
    for level in ["-O0", "-Oz"] {
        let output = support::nia_command()
            .args(["emit", "--exe", level])
            .arg(&main)
            .arg("-o")
            .arg(&exe)
            .output_timeout_for_build("emit wide division executable");
        assert!(
            output.status.success(),
            "{level} stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = Command::new(&exe).status_timeout("run wide division executable");
        assert_eq!(status.code(), Some(0), "{level}");
    }
}

#[test]
fn emit_exe_links_freestanding_i128_division_builtins() {
    let root = temp_dir("emit_exe_links_freestanding_i128_division_builtins");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let argc = init.argc();
    let base = (1i128 << 100u32) + 12345i128;
    let divisor = argc as i128 + 53i128;

    let q0 = base / divisor;
    let r0 = base % divisor;
    if q0 * divisor + r0 != base {
        return process::ExitCode(1)!;
    }
    if r0 < 0i128 or r0 >= divisor {
        return process::ExitCode(2)!;
    }

    let negBase = -base;
    let q1 = negBase / divisor;
    let r1 = negBase % divisor;
    if q1 * divisor + r1 != negBase {
        return process::ExitCode(3)!;
    }
    if r1 > 0i128 or r1 <= -divisor {
        return process::ExitCode(4)!;
    }

    let negDivisor = -divisor;
    let q2 = base / negDivisor;
    let r2 = base % negDivisor;
    if q2 * negDivisor + r2 != base {
        return process::ExitCode(5)!;
    }
    if r2 < 0i128 or r2 >= divisor {
        return process::ExitCode(6)!;
    }

    let q3 = negBase / negDivisor;
    let r3 = negBase % negDivisor;
    if q3 * negDivisor + r3 != negBase {
        return process::ExitCode(7)!;
    }
    if r3 > 0i128 or r3 <= -divisor {
        return process::ExitCode(8)!;
    }

    let min = i128::MIN;
    let quarter = 1i128 << 126u32;
    if min / quarter != -2i128 or min % quarter != 0i128 {
        return process::ExitCode(9)!;
    }
    if min / -quarter != 2i128 or min % -quarter != 0i128 {
        return process::ExitCode(10)!;
    }
    let highPositive = quarter + 17i128;
    let highNegative = -highPositive;
    let qPositive = min / highPositive;
    let rPositive = min % highPositive;
    if qPositive * highPositive + rPositive != min {
        return process::ExitCode(11)!;
    }
    if rPositive > 0i128 or rPositive <= -highPositive {
        return process::ExitCode(12)!;
    }
    let qNegative = min / highNegative;
    let rNegative = min % highNegative;
    if qNegative * highNegative + rNegative != min {
        return process::ExitCode(13)!;
    }
    if rNegative > 0i128 or rNegative <= highNegative {
        return process::ExitCode(14)!;
    }

    !()
}
"#,
    )
    .expect("write test source");

    // Size optimization can turn shifts inside the division runtime itself
    // into compiler-rt calls. Link and execute that dependency closure too.
    for level in ["-O0", "-Oz"] {
        let output = support::nia_command()
            .args(["emit", "--exe", level])
            .arg(&main)
            .arg("-o")
            .arg(&exe)
            .output_timeout_for_build("emit wide division executable");
        assert!(
            output.status.success(),
            "{level} stderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = Command::new(&exe).status_timeout("run wide division executable");
        assert_eq!(status.code(), Some(0), "{level}");
    }
}

#[test]
fn emit_exe_exit_code_is_tuple_struct() {
    let root = temp_dir("emit_exe_exit_code_is_tuple_struct");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;
using std::fs;
using std::mem;
using process::{ExitCode};

fun pick(flag: bool) ExitCode {
    if flag {
        ExitCode(11)
    } else {
        ExitCode(0)
    }
}

fun pickResult() fs::Error!ExitCode {
    !pick(true)
}

fun failWithNoSpace() fs::Error!() {
    fs::Error::NoSpace!
}

fun exitCode[E](error: E) i32
where E: std::builtin::IntoError[process::ExitCode]
{
    let code: process::ExitCode = error.intoError();
    code.0
}

pub fun main(init: process::Init) ExitCode!() {
    _ = init;

    if ExitCode(0).0 != 0 {
        return ExitCode(1)!;
    }
    if ExitCode(11).0 != 11 {
        return ExitCode(2)!;
    }
    let notFoundCode: process::ExitCode = fs::Error::NotFound.intoError();
    if notFoundCode.0 != 2 {
        return ExitCode(3)!;
    }
    if exitCode(process::Error::Allocation(mem::Error::OutOfMemory)) != 12 {
        return ExitCode(5)!;
    }
    if exitCode(process::Error::Path(fs::PathError::TooLong)) != 36 {
        return ExitCode(6)!;
    }
    if exitCode(process::Error::ArgumentContainsNul(3)) != 22 {
        return ExitCode(7)!;
    }
    if exitCode(process::Error::Environment {
        index: 2,
        cause: process::EnvEntryError::EmptyName,
    }) != 22 {
        return ExitCode(10)!;
    }
    if exitCode(process::Error::Spawn(process::SpawnError::Exec(process::SystemError::NotFound))) != 2 {
        return ExitCode(8)!;
    }
    if exitCode(process::Error::Kill(process::SystemError::Invalid)) != 22 {
        return ExitCode(9)!;
    }
    let picked = pickResult().?;
    if picked.0 != 11 {
        return ExitCode(4)!;
    }
    !(failWithNoSpace().?)
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(28));
}

#[test]
fn emit_exe_can_use_direct_std_modules() {
    let root = temp_dir("emit_exe_can_use_direct_std_modules");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut writer = io::DiscardingWriter::init();
    match writer.writeAll(&b"nia") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    if writer.len() != 3 {
        return process::ExitCode(2)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_can_use_std_math_usize_helpers() {
    let root = temp_dir("emit_exe_can_use_std_math_usize_helpers");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::math;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let max = usize::MAX;
    if 0usize.isPowerOfTwo() {
        return process::ExitCode(1)!;
    }
    if not 4096usize.isPowerOfTwo() {
        return process::ExitCode(2)!;
    }
    if not 1usize.isPowerOfTwo() {
        return process::ExitCode(15)!;
    }
    if 3usize.isPowerOfTwo() {
        return process::ExitCode(16)!;
    }
    if not (usize::MAX / 2usize + 1usize).isPowerOfTwo() {
        return process::ExitCode(3)!;
    }
    if usize::MAX.isPowerOfTwo() {
        return process::ExitCode(4)!;
    }
    match 10usize.checkedAdd(5usize) {
        ?value => { if value != 15usize {
                    return process::ExitCode(3)!;
                } },
        null => { return process::ExitCode(4)!; },
    }
    match max.checkedAdd(1usize) {
        ?value => { _ = value;
                return process::ExitCode(5)!; },
        null => { },
    }
    match 12usize.checkedMul(3usize) {
        ?value => { if value != 36usize {
                    return process::ExitCode(6)!;
                } },
        null => { return process::ExitCode(7)!; },
    }
    match (max / 2usize + 1usize).checkedMul(4usize) {
        ?value => { _ = value;
                return process::ExitCode(8)!; },
        null => { },
    }
    match 17usize.alignForward(8usize) {
        ?value => { if value != 24usize {
                    return process::ExitCode(9)!;
                } },
        null => { return process::ExitCode(10)!; },
    }
    match 17usize.alignForward(3usize) {
        ?value => { _ = value;
                return process::ExitCode(11)!; },
        null => { },
    }
    match usize::MAX.alignForward(2usize) {
        ?value => { _ = value;
                return process::ExitCode(12)!; },
        null => { },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_can_use_std_math_checked_integer_helpers() {
    let root = temp_dir("emit_exe_can_use_std_math_checked_integer_helpers");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::math;
using std::process;

fun addCheckedSame[T](lhs: T, rhs: T) ?T
where T: math::CheckedAdd[T, Output = T]
{
    lhs.checkedAdd(rhs)
}

fun negationOverflows[T](value: T) bool
where T: math::CheckedNeg[Output = T]
{
    match value.checkedNeg() {
        null => true,
        ?result => { _ = result; false },
    }
}

fun absoluteValueOverflows[T](value: T) bool
where T: math::CheckedAbs[Output = T]
{
    match value.checkedAbs() {
        null => true,
        ?result => { _ = result; false },
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    match addCheckedSame[u8](250u8, 5u8) {
        ?value => { if value != 255u8 { return process::ExitCode(1)!; } },
        null => { return process::ExitCode(2)!; },
    }
    match 255u8.checkedAdd(1u8) {
        ?value => { _ = value; return process::ExitCode(3)!; },
        null => { },
    }
    match 10u16.checkedSub(3u16) {
        ?value => { if value != 7u16 { return process::ExitCode(4)!; } },
        null => { return process::ExitCode(5)!; },
    }
    match 0u16.checkedSub(1u16) {
        ?value => { _ = value; return process::ExitCode(6)!; },
        null => { },
    }
    match 70000u32.checkedMul(60000u32) {
        ?value => { if value != 4200000000u32 { return process::ExitCode(7)!; } },
        null => { return process::ExitCode(8)!; },
    }
    match 0xffffffffu32.checkedMul(2u32) {
        ?value => { _ = value; return process::ExitCode(9)!; },
        null => { },
    }
    match 100u64.checkedDiv(4u64) {
        ?value => { if value != 25u64 { return process::ExitCode(10)!; } },
        null => { return process::ExitCode(11)!; },
    }
    match 100u64.checkedDiv(0u64) {
        ?value => { _ = value; return process::ExitCode(12)!; },
        null => { },
    }
    match 100u128.checkedRem(7u128) {
        ?value => { if value != 2u128 { return process::ExitCode(13)!; } },
        null => { return process::ExitCode(14)!; },
    }
    match 100u128.checkedRem(0u128) {
        ?value => { _ = value; return process::ExitCode(15)!; },
        null => { },
    }
    match 9usize.checkedSub(4usize) {
        ?value => { if value != 5usize { return process::ExitCode(16)!; } },
        null => { return process::ExitCode(17)!; },
    }

    match (-5i8).checkedNeg() {
        ?value => { if value != 5i8 { return process::ExitCode(18)!; } },
        null => { return process::ExitCode(19)!; },
    }
    match (-123i16).checkedAbs() {
        ?value => { if value != 123i16 { return process::ExitCode(21)!; } },
        null => { return process::ExitCode(22)!; },
    }
    if not negationOverflows[i8](i8::MIN)
        or not negationOverflows[i16](i16::MIN)
        or not negationOverflows[i32](i32::MIN)
        or not negationOverflows[i64](i64::MIN)
        or not negationOverflows[i128](i128::MIN)
        or not negationOverflows[isize](isize::MIN)
    {
        return process::ExitCode(23)!;
    }
    if not absoluteValueOverflows[i8](i8::MIN)
        or not absoluteValueOverflows[i16](i16::MIN)
        or not absoluteValueOverflows[i32](i32::MIN)
        or not absoluteValueOverflows[i64](i64::MIN)
        or not absoluteValueOverflows[i128](i128::MIN)
        or not absoluteValueOverflows[isize](isize::MIN)
    {
        return process::ExitCode(24)!;
    }
    match i32::MAX.checkedAdd(1i32) {
        ?value => { _ = value; return process::ExitCode(24)!; },
        null => { },
    }
    match (-10i32).checkedAdd(5i32) {
        ?value => { if value != -5i32 { return process::ExitCode(25)!; } },
        null => { return process::ExitCode(26)!; },
    }
    match i64::MIN.checkedSub(1i64) {
        ?value => { _ = value; return process::ExitCode(27)!; },
        null => { },
    }
    match 10i64.checkedSub(-5i64) {
        ?value => { if value != 15i64 { return process::ExitCode(28)!; } },
        null => { return process::ExitCode(29)!; },
    }
    match i128::MIN.checkedMul(-1i128) {
        ?value => { _ = value; return process::ExitCode(30)!; },
        null => { },
    }
    match 12i128.checkedMul(-3i128) {
        ?value => { if value != -36i128 { return process::ExitCode(31)!; } },
        null => { return process::ExitCode(32)!; },
    }
    match isize::MIN.checkedDiv(-1isize) {
        ?value => { _ = value; return process::ExitCode(33)!; },
        null => { },
    }
    match (-9isize).checkedDiv(3isize) {
        ?value => { if value != -3isize { return process::ExitCode(34)!; } },
        null => { return process::ExitCode(35)!; },
    }
    match (-9isize).checkedRem(0isize) {
        ?value => { _ = value; return process::ExitCode(36)!; },
        null => { },
    }
    match isize::MIN.checkedRem(-1isize) {
        ?value => { _ = value; return process::ExitCode(25)!; },
        null => { },
    }

    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_exposes_process_args_as_values() {
    let root = temp_dir("emit_exe_exposes_process_args_as_values");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::io;
using std::parse;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut args = init.args();
    if args.isEmpty() {
        return process::ExitCode(23)!;
    }
    if args.len() != 3 {
        return process::ExitCode(1)!;
    }
    match args.program() {
        ?program => { if program.isEmpty() {
                return process::ExitCode(9)!;
            }
        },
        null => { return process::ExitCode(10)!; },
    }
    let mut iter = args.skipProgram();
    if iter.remaining() != 2 {
        return process::ExitCode(11)!;
    }
    let mut firstArg = match iter.next() {
        ?value => { value },
        null => { return process::ExitCode(2)!; },
    };
    if iter.remaining() != 1 {
        return process::ExitCode(12)!;
    }
    let mut secondArg = match iter.next() {
        ?value => { value },
        null => { return process::ExitCode(3)!; },
    };
    if iter.remaining() != 0 {
        return process::ExitCode(13)!;
    }
    if firstArg.isEmpty() or secondArg.isEmpty() {
        return process::ExitCode(26)!;
    }
    let mut forCount = 0;
    for arg in args.skipProgram() {
        if forCount == 0 {
            if arg.len() != 3 {
                return process::ExitCode(18)!;
            }
        } else if forCount == 1 {
            match arg.parse[u16]() {
                !value => {
                    if value != 1234 {
                        return process::ExitCode(19)!;
                    }
                },
                error! => {
                    return process::ExitCode(20)!;
                },
            }
        } else {
            return process::ExitCode(21)!;
        }
        forCount += 1;
    }
    if forCount != 2 {
        return process::ExitCode(22)!;
    }
    let mut first = firstArg.bytes();
    let mut second = secondArg.bytes();
    if first.len() != 3 {
        return process::ExitCode(4)!;
    }
    if first[0] != 110u8 or first[1] != 105u8 or first[2] != 97u8 {
        return process::ExitCode(5)!;
    }
    if second.len() != 4 {
        return process::ExitCode(6)!;
    }
    match secondArg.parse[u16]() {
        !value => { if value != 1234 {
                return process::ExitCode(14)!;
            } },
        error! => { return process::ExitCode(15)!; },
    }
    match secondArg.parseRadix[u16](16) {
        !value => { if value != 0x1234 {
                return process::ExitCode(16)!;
            } },
        error! => { return process::ExitCode(17)!; },
    }
    let mut storage: [u8; 16] = [0; 16];
    let mut writer = io::FixedBufferWriter::init(&mut storage[..]);
    writer.print(&"{_>5.2}", &[&firstArg]).?;
    let written = writer.written();
    if written.len() != 5 or written[0] != b'_' or written[1] != b'_' or written[2] != b'_' or written[3] != b'n' or written[4] != b'i' {
        return process::ExitCode(8)!;
    }
    match iter.next() {
        ?value => { _ = value;
                return process::ExitCode(7)!; },
        null => { },
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe)
        .arg("nia")
        .arg("1234")
        .status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_exposes_process_env_as_values() {
    let root = temp_dir("emit_exe_exposes_process_env_as_values");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

fun startsWithNeedle(bytes: &[u8]) bool {
    let needle: &[u8] = &b"NIA_TEST_ENV=ok";
    if bytes.len() < needle.len() {
        return false;
    }
    let mut index: usize = 0;
    while index < needle.len() {
        if bytes[index] != needle[index] {
            return false;
        }
        index += 1;
    }
    true
}

pub fun main(init: process::Init) process::ExitCode!() {
    let env = init.env();
    for item in env.iter() {
        if startsWithNeedle(item.bytes()) {
            if item.isEmpty() {
                return process::ExitCode(4)!;
            }
            return !();
        }
    }
    return process::ExitCode(2)!;
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe)
        .env("NIA_TEST_ENV", "ok")
        .status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_can_use_error_union_conversion_extension() {
    let root = temp_dir("emit_exe_can_use_error_union_conversion_extension");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

enum ParseError: i32 {
    Bad = 1,
    _
}

enum AppError: i32 {
    InvalidInput = 7,
    _
}

fun mapParseError(error: ParseError) AppError {
    _ = error;
    AppError::InvalidInput
}

fun parse() ParseError!i32 {
    ParseError::Bad!
}

extend[T] ParseError!T {
    fun asAppError(self) AppError!T {
        match self {
            !value => { !value },
            err! => { mapParseError(err)! },
        }
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    match parse().asAppError() {
        !value => { return process::ExitCode(value)!; },
        err! => { return process::ExitCode(err as i32)!; },
    }
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(7));
}

#[test]
fn emit_exe_local_pointer_binding_patterns_destructure_values() {
    let root = temp_dir("emit_exe_local_pointer_binding_patterns_destructure_values");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let pair = (20, 22);
    let mut writable = (10, 11);

    let &(x, y): &(i32, i32) = &pair;
    let mut &mut (left, right): &mut (i32, i32) = &mut writable;
    left += right;

    if x + y != 42 or left != 21 or right != 11 {
        return process::ExitCode(1)!;
    }
    if pair.0 != 20 or pair.1 != 22 or writable.0 != 10 or writable.1 != 11 {
        return process::ExitCode(2)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_if_pattern_matches_nested_error_optional_once() {
    let root = temp_dir("emit_exe_if_pattern_matches_nested_error_optional_once");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

static mut calls: i32 = 0;

fun next(flag: bool) ?(i32!i32) {
    calls += 1;
    if flag {
        let ok: i32!i32 = !7;
        ?ok
    } else {
        let err: i32!i32 = 5!;
        ?err
    }
}

fun classify(value: ?(i32!i32)) i32 {
    match value {
        ?!ok => {
            ok
        },
        ?err! => {
            err
        },
        null => {
            0
        },
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut total = 0;
    match next(true) {
        ?!value => {
            total = value;
        },
        ?err! => {
            total = err + 10;
        },
        null => {
            total = 20;
        },
    }
    if calls != 1 {
        return process::ExitCode(1)!;
    }
    if total != 7 {
        return process::ExitCode(2)!;
    }
    if classify(next(false)) != 5 {
        return process::ExitCode(3)!;
    }
    if calls != 2 {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_mut_ref_receiver_updates_original_aggregate() {
    let root = temp_dir("emit_exe_mut_ref_receiver_updates_original_aggregate");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

struct Counter {
    value: i32,
}

extend Counter {
    fun init() Counter {
        Self { value: 0 }
    }

    fun add(&mut self, amount: i32) () {
        self.value += amount;
    }

    fun get(&self) i32 {
        self.value
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut counter = Counter::init();
    counter.add(7);
    if counter.get() != 7 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_generic_local_static_has_per_instance_storage() {
    let root = temp_dir("emit_exe_generic_local_static_has_per_instance_storage");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::process;

fun slot[T]() &mut T {
    static mut item: T;
    &mut item
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut left = slot[i32]();
    let mut right = slot[u64]();
    left.* = 11;
    right.* = 99u64;

    let mut leftAgain = slot[i32]();
    let mut rightAgain = slot[u64]();
    if leftAgain.* != 11 {
        return process::ExitCode(1)!;
    }
    if rightAgain.* != 99u64 {
        return process::ExitCode(2)!;
    }

    leftAgain.* = 7;
    if slot[i32]().* != 7 {
        return process::ExitCode(3)!;
    }
    if slot[u64]().* != 99u64 {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    )
    .expect("write test source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(status.code(), Some(0));
}
