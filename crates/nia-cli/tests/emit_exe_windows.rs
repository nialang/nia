// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(windows)]

use crate::support;
use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn emit(root: &Path, name: &str, source: &str) -> PathBuf {
    emit_with_args(root, name, source, &[])
}

// Win32 functions these fixtures call beyond the standard library's own
// imports. The toolchain describes only the functions its sources use, so a
// program calling others links their import library explicitly, as it would
// any native dependency.
const FIXTURE_KERNEL32_IMPORTS: [&str; 4] = [
    "CreateEventW",
    "GetProcessHandleCount",
    "OpenEventW",
    "SetEvent",
];

fn emit_with_fixture_imports(root: &Path, name: &str, source: &str) -> PathBuf {
    let library = root.join("fixture-kernel32.lib");
    if !library.exists() {
        let definition = root.join("fixture-kernel32.def");
        let mut contents = String::from("LIBRARY kernel32.dll\nEXPORTS\n");
        for export in FIXTURE_KERNEL32_IMPORTS {
            contents.push_str(&format!("    {export}\n"));
        }
        std::fs::write(&definition, contents).expect("write fixture module definition");
        let status = Command::new("lld-link")
            .arg("-lib")
            .arg(if cfg!(target_arch = "aarch64") {
                "-machine:arm64"
            } else {
                "-machine:x64"
            })
            .arg(format!("-def:{}", definition.display()))
            .arg(format!("-out:{}", library.display()))
            .status_timeout("generate fixture import library");
        assert!(status.success(), "lld-link -lib failed: {status}");
    }
    let search = format!("-L{}", root.display());
    emit_with_args(root, name, source, &[&search, "-lfixture-kernel32"])
}

fn emit_with_args(root: &Path, name: &str, source: &str, args: &[&str]) -> PathBuf {
    let main = root.join(format!("{name}.nia"));
    let exe = root.join(format!("{name}.exe"));
    std::fs::write(&main, source).expect("write Windows regression source");
    let output = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&main)
        .args(args)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit Windows regression executable");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    exe
}

fn byte_literal(text: &str) -> String {
    text.as_bytes()
        .iter()
        .map(|byte| format!("\\x{byte:02x}"))
        .collect()
}

#[test]
fn windows_unicode_paths_and_directory_handles_round_trip() {
    let root = temp_dir("windows_unicode_paths_and_directory_handles");
    let directory = "\u{76ee}\u{5f55}-\u{1f680}";
    let filename = "\u{6587}\u{4ef6}-\u{1f680}.txt";
    let renamed = "\u{91cd}\u{547d}\u{540d}-\u{1f680}.txt";
    let working = root.join(directory);
    std::fs::create_dir(&working).expect("create Unicode working directory");
    let source = r#"
using std::fs;
using std::process;
using std::slice;

extern fun GetCurrentProcess() usize;
extern fun GetProcessHandleCount(process: usize, count: &mut u32) i32;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut pathBuffer: [u8; 4096] = [0; 4096];
    let path = fs::getCwd(&mut pathBuffer[..]).?;
    let suffix = b"$DIRECTORY_BYTES";
    if path.len() < suffix.len() or not (&path[path.len() - suffix.len()..]).equals(&suffix) {
        return process::ExitCode(1)!;
    }
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let oldPath = fs::RelativePathView::fromText(&"$FILE").?;
    let newPath = fs::RelativePathView::fromText(&"$RENAMED").?;
    let mut file = dir.createFile(oldPath, fs::CreateOptions::readWrite()).?;
    _ = file.seekTo(7).?;
    file.truncate(17).?;
    if file.seekBy(0).? != 7 { return process::ExitCode(2)!; }
    file.setPermissions(0o444).?;
    file.setPermissions(0o666).?;
    file.close().?;
    dir.rename(oldPath, newPath).?;
    if dir.metadata(newPath, fs::MetadataOptions::init()).?.size() != 17 {
        return process::ExitCode(3)!;
    }

    let mut buffer: [u8; 1024] = [0; 1024];
    let mut entries = dir.entries(&mut buffer[..]).?;
    defer entries.close().?;
    let mut count: usize = 0;
    loop {
        let result = match entries.next() { ?value => value, null => break };
        let entry = result.?;
        if entry.isDot() or entry.isDotDot() { continue; }
        if not entry.name().equals(&b"$RENAMED_BYTES") { return process::ExitCode(4)!; }
        count += 1;
    }
    if count != 1 { return process::ExitCode(5)!; }
    entries.close().?;

    let process = GetCurrentProcess();
    let mut before: u32 = 0;
    if GetProcessHandleCount(process, &mut before) == 0 { return process::ExitCode(6)!; }
    let mut iteration: usize = 0;
    while iteration < 64 {
        let mut partial = dir.entries(&mut buffer[..]).?;
        if partial.next() is ?result { _ = result.?; } else { return process::ExitCode(7)!; }
        partial.close().?;
        partial.close().?;
        if partial.next() is ?_ { return process::ExitCode(8)!; }
        // Opening by path takes no handle beyond the one it returns.
        let mut current = fs::Dir::cwd().?;
        current.close().?;
        let mut opened = fs::File::open(fs::PathView::init(&"$RENAMED"), fs::OpenOptions::readOnly()).?;
        opened.close().?;
        iteration += 1;
    }
    let mut after: u32 = 0;
    if GetProcessHandleCount(process, &mut after) == 0 or before != after {
        return process::ExitCode(9)!;
    }
    dir.deleteFile(newPath).?;
    !()
}
"#
    .replace("$DIRECTORY_BYTES", &byte_literal(directory))
    .replace("$RENAMED_BYTES", &byte_literal(renamed))
    .replace("$RENAMED", renamed)
    .replace("$FILE", filename);
    let exe = emit_with_fixture_imports(&root, "unicode", &source);
    let status = Command::new(exe)
        .current_dir(&working)
        .status_timeout("run Unicode paths and directory ownership regression");
    assert_eq!(status.code(), Some(0));
    assert_eq!(
        std::fs::read_dir(&working)
            .expect("read test directory")
            .count(),
        0
    );
}

#[test]
fn windows_spawn_limits_inheritance_and_releases_failed_attempts() {
    let root = temp_dir("windows_spawn_handle_ownership");
    // A per-run name keeps concurrent test processes from sharing the event.
    let event_name = format!(
        "Local\\nia-inherit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let name_units = event_name.encode_utf16().chain([0]).collect::<Vec<_>>();
    let name_literal = format!(
        "[{}]",
        name_units
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let name_len = name_units.len().to_string();
    let child = emit_with_fixture_imports(
        &root,
        "child",
        &r#"
using std::process;
extern fun GetStdHandle(which: i32) usize;
extern fun ReadFile(handle: usize, buffer: &mut u8, size: u32, read: &mut u32, overlapped: usize) i32;
extern fun WriteFile(handle: usize, buffer: &u8, size: u32, written: &mut u32, overlapped: usize) i32;
extern fun OpenEventW(access: u32, inherit: i32, name: &u16) usize;
extern fun SetEvent(handle: usize) i32;
extern fun WaitForSingleObject(handle: usize, milliseconds: u32) u32;
extern fun GetLastError() u32;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let input = GetStdHandle(-10);
    let mut bytes: [u8; 8] = [0; 8];
    let mut count: u32 = 0;
    if ReadFile(input, &mut bytes[0], 8, &mut count, 0) == 0 or count != 8 {
        return process::ExitCode(1)!;
    }
    let mut handle: usize = 0;
    let mut index: usize = 0;
    while index < 8 {
        handle = handle | ((bytes[index] as usize) << (index * 8));
        index += 1;
    }
    // The parent's event is unsignaled. If the parent's handle value named it
    // here, signaling our own handle would change what that value observes; an
    // unrelated handle of this process cannot pass both checks.
    let name: [u16; $NAME_LEN] = $NAME;
    let own = OpenEventW(0x00100002, 0, &name[0]);
    if own == 0 { return process::ExitCode(2)!; }
    if handle != own and WaitForSingleObject(handle, 0) == 258 {
        if SetEvent(own) == 0 { return process::ExitCode(2)!; }
        if WaitForSingleObject(handle, 0) == 0 { return process::ExitCode(2)!; }
    }
    let mut extra: u8 = 0;
    let result = ReadFile(input, &mut extra, 1, &mut count, 0);
    if result == 0 {
        if GetLastError() != 109 { return process::ExitCode(3)!; }
    } else if count != 0 { return process::ExitCode(4)!; }
    if WriteFile(GetStdHandle(-11), &bytes[0], 8, &mut count, 0) == 0 or count != 8 {
        return process::ExitCode(5)!;
    }
    !()
}
"#
        .replace("$NAME_LEN", &name_len)
        .replace("$NAME", &name_literal),
    );
    let parent_source = r#"
using std;
using std::process;
using std::io;
using std::slice;
extern struct Security { length: u32, descriptor: usize, inherit: i32 }
extern fun CreateEventW(security: &mut Security, manual: i32, initial: i32, name: &u16) usize;
extern fun CloseHandle(handle: usize) i32;
extern fun GetCurrentProcess() usize;
extern fun GetProcessHandleCount(process: usize, count: &mut u32) i32;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut security: Security = .{ length: std::builtin::size[Security]() as u32, descriptor: 0, inherit: 1 };
    // Manual reset and unsignaled, so the child can observe identity.
    let name: [u16; $NAME_LEN] = $NAME;
    let sentinel = CreateEventW(&mut security, 1, 0, &name[0]);
    if sentinel == 0 { return process::ExitCode(1)!; }
    defer _ = CloseHandle(sentinel);
    let process = GetCurrentProcess();
    // The first attempt loads process-lifetime state, and Windows loader
    // worker threads open and close a few handles asynchronously. That drift
    // is small and independent of the attempt count, whereas a leak of even
    // one handle per attempt exceeds the slack over this window.
    let mut before: u32 = 0;
    let mut iteration: usize = 0;
    while iteration < 257 {
        if iteration == 1 and GetProcessHandleCount(process, &mut before) == 0 {
            return process::ExitCode(2)!;
        }
        let command = process::Command::init(std::PathView::init(&"$MISSING"), init.env())
            .withStdin(.Pipe).withStdout(.Pipe).withStderr(.Pipe);
        let mut attempt = command.spawn();
        match attempt.finish() {
            !child => { _ = child; return process::ExitCode(3)!; },
            error! => {
                match error {
                    process::Error::Spawn(process::SpawnError::Exec(_)) => {},
                    _ => return process::ExitCode(4)!,
                }
            },
        }
        iteration += 1;
    }
    let mut after: u32 = 0;
    if GetProcessHandleCount(process, &mut after) == 0 or after > before + 32 {
        return process::ExitCode(5)!;
    }

    // The first successful child also loads one-time state. Sixteen more
    // children must not grow the handle count beyond the same bounded drift.
    let mut round: usize = 0;
    while round < 17 {
        let command = process::Command::init(std::PathView::init(&"$CHILD"), init.env())
            .withStdin(.Pipe).withStdout(.Pipe).withStderr(.Pipe);
        let mut attempt = command.spawn();
        let mut child = attempt.finish().?;
        let mut stdin = match child.takeStdin() { ?value => value, null => return process::ExitCode(6)! };
        let mut stdout = match child.takeStdout() { ?value => value, null => return process::ExitCode(7)! };
        let mut bytes: [u8; 8] = [0; 8];
        let mut index: usize = 0;
        while index < 8 { bytes[index] = (sentinel >> (index * 8)) as u8; index += 1; }
        stdin.writeAll(&bytes).?;
        stdin.close().?;
        let mut echoed: [u8; 8] = [0; 8];
        // A child that rejects its handle set exits before echoing; report
        // that directly instead of as an end-of-stream read failure.
        if stdout.readExact(&mut echoed[..]) is error! {
            _ = error;
            _ = stdout.close();
            _ = child.closeStderr();
            _ = child.wait();
            return process::ExitCode(13)!;
        }
        if not (&echoed[..]).equals(&bytes) { return process::ExitCode(8)!; }
        if stdout.read(&mut echoed[..]).? != 0 { return process::ExitCode(9)!; }
        stdout.close().?;
        child.closeStderr().?;
        if not child.wait().?.succeeded() { return process::ExitCode(10)!; }
        if round == 0 {
            if GetProcessHandleCount(process, &mut before) == 0 { return process::ExitCode(12)!; }
        }
        round += 1;
    }
    if GetProcessHandleCount(process, &mut after) == 0 or after > before + 8 {
        return process::ExitCode(11)!;
    }
    !()
}
"#
        .replace("$CHILD", &child.to_string_lossy().replace('\\', "\\\\"))
        .replace("$MISSING", &root.join("missing.exe").to_string_lossy().replace('\\', "\\\\"))
        .replace("$NAME_LEN", &name_len)
        .replace("$NAME", &name_literal);
    let parent = emit_with_fixture_imports(&root, "parent", &parent_source);
    assert_eq!(
        Command::new(parent)
            .status_timeout("run Windows pipe and handle ownership regression")
            .code(),
        Some(0)
    );
}

#[test]
fn windows_metadata_preserves_pre_unix_epoch_timestamps() {
    use std::time::{Duration, UNIX_EPOCH};
    let root = temp_dir("windows_metadata_before_epoch");
    let file = std::fs::File::create(root.join("old.txt")).expect("create dated file");
    file.set_times(
        std::fs::FileTimes::new().set_modified(UNIX_EPOCH - Duration::from_millis(1250)),
    )
    .expect("set pre-epoch modification time");
    drop(file);
    let exe = emit(
        &root,
        "timestamp",
        r#"
using std::fs;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let metadata = dir.metadata(fs::RelativePathView::fromText(&"old.txt").?, fs::MetadataOptions::init()).?;
    let modified = metadata.modified();
    if modified.seconds() != -2 or modified.nanos() != 750000000 { return process::ExitCode(1)!; }
    !()
}
"#,
    );
    assert_eq!(
        Command::new(exe)
            .current_dir(&root)
            .status_timeout("run Windows pre-epoch timestamp regression")
            .code(),
        Some(0)
    );
}

#[test]
fn windows_name_surrogate_reparse_points_are_links_and_directories_are_not() {
    let root = temp_dir("windows_reparse_point_kinds");
    std::fs::create_dir(root.join("target")).expect("create junction target");
    let junction = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J", "link", "target"])
        .current_dir(&root)
        .output_timeout_for_runtime("create directory junction");
    assert!(
        junction.status.success(),
        "{}",
        String::from_utf8_lossy(&junction.stderr)
    );
    let exe = emit(
        &root,
        "kinds",
        r#"
using std::fs;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let link = fs::RelativePathView::fromText(&"link").?;
    let target = fs::RelativePathView::fromText(&"target").?;
    if dir.metadata(link, fs::MetadataOptions::noFollow()).?.kind() != .Symlink {
        return process::ExitCode(1)!;
    }
    if dir.metadata(link, fs::MetadataOptions::init()).?.kind() != .Directory {
        return process::ExitCode(2)!;
    }
    if dir.metadata(target, fs::MetadataOptions::noFollow()).?.kind() != .Directory {
        return process::ExitCode(3)!;
    }
    let mut buffer: [u8; 1024] = [0; 1024];
    let mut entries = dir.entries(&mut buffer[..]).?;
    defer entries.close().?;
    let mut seen: usize = 0;
    loop {
        let result = match entries.next() { ?value => value, null => break };
        let entry = result.?;
        if entry.name().equals(&b"link") {
            if entry.kind() != .Symlink { return process::ExitCode(4)!; }
            seen += 1;
        } else if entry.name().equals(&b"target") {
            if entry.kind() != .Directory { return process::ExitCode(5)!; }
            seen += 1;
        }
    }
    if seen != 2 { return process::ExitCode(6)!; }
    !()
}

"#,
    );
    let status = Command::new(exe)
        .current_dir(&root)
        .status_timeout("run reparse point kind regression");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn windows_symbolic_links_read_and_resolve_like_posix_links() {
    let root = temp_dir("windows_symbolic_links");
    std::fs::create_dir_all(root.join("target")).expect("create link target directory");
    std::fs::create_dir(root.join("sub")).expect("create nested link directory");
    std::fs::write(root.join("five"), b"12345").expect("create link target file");
    // Creating a symbolic link needs Developer Mode or an elevated process.
    let hint = "creating a symbolic link needs Windows Developer Mode or elevation";
    std::os::windows::fs::symlink_dir("target", root.join("dirLink")).expect(hint);
    std::os::windows::fs::symlink_file("five", root.join("fileLink")).expect(hint);
    std::os::windows::fs::symlink_file(r"..\five", root.join(r"sub\up")).expect(hint);
    let exe = emit(
        &root,
        "symlinks",
        r#"
using std::fs;
using std::process;
using std::slice;


pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let mut buffer: [u8; 256] = [0; 256];
    if not dir.readLink(fs::RelativePathView::fromText(&"dirLink").?, &mut buffer[..]).?.equals(&b"target") {
        return process::ExitCode(1)!;
    }
    if not dir.readLink(fs::RelativePathView::fromText(&"fileLink").?, &mut buffer[..]).?.equals(&b"five") {
        return process::ExitCode(2)!;
    }
    if not dir.readLink(fs::RelativePathView::fromText(&"sub/up").?, &mut buffer[..]).?.equals(&b"..\\five") {
        return process::ExitCode(3)!;
    }

    let mut listing: [u8; 1024] = [0; 1024];
    let mut entries = dir.entries(&mut listing[..]).?;
    defer entries.close().?;
    let mut seen: usize = 0;
    for result in entries {
        let entry = result.?;
        let isDirLink = entry.name().equals(&b"dirLink");
        let isFileLink = entry.name().equals(&b"fileLink");
        if not isDirLink and not isFileLink {
            continue;
        }
        let own = entries.metadata(entry, fs::MetadataOptions::noFollow()).?;
        let followed = entries.metadata(entry, fs::MetadataOptions::init()).?;
        if entry.kind() != .Symlink or own.kind() != .Symlink {
            return process::ExitCode(4)!;
        }
        if isDirLink and followed.kind() != .Directory {
            return process::ExitCode(5)!;
        }
        if isFileLink and (followed.kind() != .File or followed.size() != 5) {
            return process::ExitCode(6)!;
        }
        seen += 1;
    }
    if seen != 2 {
        return process::ExitCode(7)!;
    }
    !()
}
"#,
    );
    let status = Command::new(exe)
        .current_dir(&root)
        .status_timeout("run symbolic link regression");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn windows_links_without_a_print_name_read_as_win32_paths() {
    let root = temp_dir("windows_links_without_a_print_name");
    std::fs::create_dir(root.join("local")).expect("create local junction directory");
    std::fs::create_dir(root.join("unc")).expect("create UNC junction directory");
    let exe = emit(
        &root,
        "substitute",
        r#"
using std::fs;
using std::process;
using std::slice;

extern fun CreateFileW(
    path: &u16,
    access: u32,
    share: u32,
    security: usize,
    disposition: u32,
    flags: u32,
    template: usize,
) usize;
extern fun DeviceIoControl(
    handle: usize,
    code: u32,
    input: usize,
    inputBytes: u32,
    output: usize,
    outputBytes: u32,
    returned: &mut u32,
    overlapped: usize,
) i32;
extern fun CloseHandle(handle: usize) i32;

const genericWrite: u32 = 0x40000000;
const shareAll: u32 = 7;
const openExisting: u32 = 3;
const backupSemantics: u32 = 0x02000000;
const openReparsePoint: u32 = 0x00200000;
const reparseTagMountPoint: u32 = 0xa0000003;
const setReparsePoint: u32 = 0x000900a4;

// Makes the empty directory `name` a junction to the ASCII NT path
// `substitute`, with an empty print name. Unlike a symbolic link, a junction
// needs no privilege.
fun makeJunction(name: &[u8], substitute: &[u8]) bool {
    let mut path: [u16; 16] = [0; 16];
    for index in 0..name.len() {
        path[index] = name[index] as u16;
    }
    let handle = CreateFileW(
        &path[0],
        genericWrite,
        shareAll,
        0,
        openExisting,
        backupSemantics | openReparsePoint,
        0,
    );
    if handle == (-1) as usize {
        return false;
    }
    // The tag and the data length, then the substitute name's offset and
    // length, then the empty print name's, then both names with their NULs.
    let units = substitute.len();
    let pathBytes = (units + 2) * 2;
    let mut data: [u16; 256] = [0; 256];
    data[0] = reparseTagMountPoint as u16;
    data[1] = (reparseTagMountPoint >> 16) as u16;
    data[2] = (8 + pathBytes) as u16;
    data[5] = (units * 2) as u16;
    data[6] = ((units + 1) * 2) as u16;
    for index in 0..units {
        data[8 + index] = substitute[index] as u16;
    }
    let mut returned: u32 = 0;
    let set = DeviceIoControl(
        handle,
        setReparsePoint,
        &data[0] as usize,
        (16 + pathBytes) as u32,
        0,
        0,
        &mut returned,
        0,
    );
    _ = CloseHandle(handle);
    set != 0
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if not makeJunction(&b"local", &b"\\??\\C:\\nowhere\\dir") {
        return process::ExitCode(1)!;
    }
    if not makeJunction(&b"unc", &b"\\??\\UNC\\server\\share\\dir") {
        return process::ExitCode(2)!;
    }
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let mut buffer: [u8; 256] = [0; 256];
    let local = dir.readLink(fs::RelativePathView::fromText(&"local").?, &mut buffer[..]).?;
    if not local.equals(&b"C:\\nowhere\\dir") {
        return process::ExitCode(3)!;
    }
    let unc = dir.readLink(fs::RelativePathView::fromText(&"unc").?, &mut buffer[..]).?;
    if not unc.equals(&b"\\\\server\\share\\dir") {
        return process::ExitCode(4)!;
    }
    !()
}
"#,
    );
    let status = Command::new(exe)
        .current_dir(&root)
        .status_timeout("run substitute name regression");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn windows_hidden_attribute_marks_directory_entries_hidden() {
    let root = temp_dir("windows_hidden_directory_entries");
    std::fs::write(root.join("hidden"), b"").expect("create hidden file");
    std::fs::write(root.join(".visible"), b"").expect("create dot file");
    let attrib = Command::new("attrib")
        .args(["+h", "hidden"])
        .current_dir(&root)
        .output_timeout_for_runtime("set hidden attribute");
    assert!(
        attrib.status.success(),
        "{}",
        String::from_utf8_lossy(&attrib.stderr)
    );
    let exe = emit(
        &root,
        "hidden",
        r#"
using std::fs;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let mut buffer: [u8; 1024] = [0; 1024];
    let mut entries = dir.entries(&mut buffer[..]).?;
    defer entries.close().?;
    let mut seen: usize = 0;
    for result in entries {
        let entry = result.?;
        if entry.name().equals(&b"hidden") {
            if not entry.isHidden() { return process::ExitCode(1)!; }
            seen += 1;
        } else if entry.name().equals(&b".visible") {
            if entry.isHidden() { return process::ExitCode(2)!; }
            seen += 1;
        }
    }
    if seen != 2 { return process::ExitCode(3)!; }
    !()
}
"#,
    );
    let status = Command::new(exe)
        .current_dir(&root)
        .status_timeout("run hidden entry regression");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn windows_directory_capabilities_reject_junction_escape() {
    let root = temp_dir("windows_directory_junction_escape");
    let outside = temp_dir("windows_directory_junction_escape_target");
    std::fs::create_dir(outside.join("target")).expect("create target directory");
    let junction = Command::new("cmd")
        .args([
            "/d",
            "/c",
            "mklink",
            "/J",
            "escape",
            outside.join("target").to_str().unwrap(),
        ])
        .current_dir(&root)
        .output_timeout_for_runtime("create directory escape junction");
    assert!(
        junction.status.success(),
        "{}",
        String::from_utf8_lossy(&junction.stderr)
    );
    let exe = emit(
        &root,
        "junction_escape",
        r#"
using std::fs;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut dir = fs::Dir::cwd().?;
    defer dir.close().?;
    let path = fs::RelativePathView::fromText(&"escape/target").?;
    match dir.openDir(path, fs::OpenDirOptions::init()) {
        !opened => {
            _ = opened;
            return process::ExitCode(1)!;
        },
        error! => {
            _ = error;
        },
    }
    !()
}
"#,
    );
    assert_eq!(
        Command::new(exe)
            .current_dir(&root)
            .status_timeout("run Windows junction escape regression")
            .code(),
        Some(0)
    );
}

#[test]
fn windows_directory_mutations_reject_junction_escape() {
    let root = temp_dir("windows_directory_mutation_junction_escape");
    let outside = temp_dir("windows_directory_mutation_junction_escape_target");
    std::fs::write(outside.join("sentinel.txt"), b"outside").expect("write outside sentinel");
    std::fs::create_dir(outside.join("sentinel-dir")).expect("create outside sentinel directory");
    std::fs::write(root.join("rename-source.txt"), b"source").expect("write rename source");
    let junction = Command::new("cmd")
        .args([
            "/d",
            "/c",
            "mklink",
            "/J",
            "escape",
            outside.to_str().unwrap(),
        ])
        .current_dir(&root)
        .output_timeout_for_runtime("create mutation escape junction");
    assert!(
        junction.status.success(),
        "{}",
        String::from_utf8_lossy(&junction.stderr)
    );
    // Creating a symbolic link needs Developer Mode or an elevated process.
    std::os::windows::fs::symlink_file(outside.join("made.txt"), root.join("dangling"))
        .expect("creating a symbolic link needs Windows Developer Mode or elevation");
    let exe = emit(
        &root,
        "mutation_junction_escape",
        r#"
using std::fs;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut cwd = fs::Dir::cwd().?;
    defer cwd.close().?;
    match cwd.metadata(
        fs::RelativePathView::fromText(&"escape/sentinel.txt").?,
        fs::MetadataOptions::init(),
    ) {
        !metadata => {
            _ = metadata;
            return process::ExitCode(1)!;
        },
        error! => { _ = error; },
    }
    let createPath = fs::RelativePathView::fromText(&"escape/new-dir").?;
    match cwd.createDir(createPath, fs::CreateDirOptions::init()) {
        !ok => { _ = ok; return process::ExitCode(2)!; },
        error! => { _ = error; },
    }
    let createFilePath = fs::RelativePathView::fromText(&"escape/new.txt").?;
    match cwd.createFile(createFilePath, fs::CreateOptions::init()) {
        !file => { _ = file; return process::ExitCode(14)!; },
        error! => { _ = error; },
    }
    let truncatePath = fs::RelativePathView::fromText(&"escape/sentinel.txt").?;
    match cwd.createFile(truncatePath, fs::CreateOptions::init()) {
        !file => { _ = file; return process::ExitCode(15)!; },
        error! => { _ = error; },
    }
    // A link to a file that does not exist yet, outside the directory.
    let danglingPath = fs::RelativePathView::fromText(&"dangling").?;
    match cwd.createFile(danglingPath, fs::CreateOptions::init()) {
        !file => { _ = file; return process::ExitCode(16)!; },
        error! => { _ = error; },
    }
    let deleteFilePath = fs::RelativePathView::fromText(&"escape/sentinel.txt").?;
    match cwd.deleteFile(deleteFilePath) {
        !ok => { _ = ok; return process::ExitCode(3)!; },
        error! => { _ = error; },
    }
    let deleteDirPath = fs::RelativePathView::fromText(&"escape/sentinel-dir").?;
    match cwd.deleteDir(deleteDirPath) {
        !ok => { _ = ok; return process::ExitCode(4)!; },
        error! => { _ = error; },
    }
    let localSource = fs::RelativePathView::fromText(&"rename-source.txt").?;
    let outsideDestination = fs::RelativePathView::fromText(&"escape/renamed.txt").?;
    match cwd.rename(localSource, outsideDestination) {
        !ok => { _ = ok; return process::ExitCode(5)!; },
        error! => { _ = error; },
    }
    let outsideSource = fs::RelativePathView::fromText(&"escape/sentinel.txt").?;
    let localDestination = fs::RelativePathView::fromText(&"stolen.txt").?;
    match cwd.rename(outsideSource, localDestination) {
        !ok => { _ = ok; return process::ExitCode(6)!; },
        error! => { _ = error; },
    }
    // Windows also parses `\`, a drive prefix, and `name:stream` inside the
    // final component, which is joined after the parent containment check.
    let backslashCreate = fs::RelativePathView::fromText(&"escape\x5cnew-dir").?;
    match cwd.createDir(backslashCreate, fs::CreateDirOptions::init()) {
        !ok => { _ = ok; return process::ExitCode(7)!; },
        error! => { _ = error; },
    }
    let backslashDelete = fs::RelativePathView::fromText(&"escape\x5csentinel.txt").?;
    match cwd.deleteFile(backslashDelete) {
        !ok => { _ = ok; return process::ExitCode(8)!; },
        error! => { _ = error; },
    }
    let backslashDeleteDir = fs::RelativePathView::fromText(&"escape\x5csentinel-dir").?;
    match cwd.deleteDir(backslashDeleteDir) {
        !ok => { _ = ok; return process::ExitCode(9)!; },
        error! => { _ = error; },
    }
    let backslashDestination = fs::RelativePathView::fromText(&"escape\x5crenamed.txt").?;
    match cwd.rename(localSource, backslashDestination) {
        !ok => { _ = ok; return process::ExitCode(10)!; },
        error! => { _ = error; },
    }
    let backslashSource = fs::RelativePathView::fromText(&"escape\x5csentinel.txt").?;
    match cwd.rename(backslashSource, localDestination) {
        !ok => { _ = ok; return process::ExitCode(11)!; },
        error! => { _ = error; },
    }
    let stream = fs::RelativePathView::fromText(&"rename-source.txt:stream").?;
    match cwd.deleteFile(stream) {
        !ok => { _ = ok; return process::ExitCode(12)!; },
        error! => { _ = error; },
    }
    let driveRelative = fs::RelativePathView::fromText(&"C:stolen-dir").?;
    match cwd.createDir(driveRelative, fs::CreateDirOptions::init()) {
        !ok => { _ = ok; return process::ExitCode(13)!; },
        error! => { _ = error; },
    }
    !()
}
"#,
    );
    assert_eq!(
        Command::new(exe)
            .current_dir(&root)
            .status_timeout("run Windows mutation junction escape regression")
            .code(),
        Some(0)
    );
    assert_eq!(
        std::fs::read(outside.join("sentinel.txt")).expect("read outside sentinel"),
        b"outside"
    );
    assert!(outside.join("sentinel-dir").is_dir());
    assert!(!outside.join("new-dir").exists());
    assert!(!outside.join("new.txt").exists());
    assert!(!outside.join("made.txt").exists());
    assert_eq!(
        std::fs::read(root.join("rename-source.txt")).expect("read rename source"),
        b"source"
    );
    assert!(!outside.join("renamed.txt").exists());
    assert!(!root.join("stolen.txt").exists());
}

#[test]
fn windows_startup_and_spawn_accept_environments_beyond_fixed_buffers() {
    let root = temp_dir("windows_large_environment");
    let value = "\u{4e2d}".repeat(30000);
    let check = r#"
fun hasLargeEntry(init: process::Init) bool {
    let prefix = b"NIA_TEST_ENV_LARGE_3=";
    let mut iter = init.env().iter();
    loop {
        let entry = match iter.next() { ?value => value, null => break };
        let bytes = entry.bytes();
        if bytes.len() == prefix.len() + 90000 and (&bytes[0..prefix.len()]).equals(&prefix) {
            return bytes[bytes.len() - 3] == 0xe4;
        }
    }
    false
}
"#;
    let child = emit(
        &root,
        "child",
        &format!(
            r#"
using std::process;
using std::slice;
{check}
pub fun main(init: process::Init) process::ExitCode!() {{
    if not hasLargeEntry(init) {{ return process::ExitCode(1)!; }}
    !()
}}
"#
        ),
    );
    let parent = emit(
        &root,
        "parent",
        &format!(
            r#"
using std;
using std::process;
using std::slice;
{check}
pub fun main(init: process::Init) process::ExitCode!() {{
    if not hasLargeEntry(init) {{ return process::ExitCode(2)!; }}
    let command = process::Command::init(std::PathView::init(&"$CHILD"), init.env());
    let mut attempt = command.spawn();
    let mut child = attempt.finish().?;
    if not child.wait().?.succeeded() {{ return process::ExitCode(3)!; }}
    !()
}}
"#
        )
        .replace("$CHILD", &child.to_string_lossy().replace('\\', "\\\\")),
    );
    let mut command = Command::new(parent);
    for index in 0..4 {
        command.env(format!("NIA_TEST_ENV_LARGE_{index}"), &value);
    }
    let status = command.status_timeout("run large environment regression");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn windows_spawn_resolves_programs_like_posix_execution() {
    let root = temp_dir("windows_spawn_resolution");
    std::fs::create_dir_all(root.join("tools")).expect("create tool directory");
    std::fs::create_dir_all(root.join("bin")).expect("create parent directory");
    let child = emit(
        &root,
        "child",
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(7)!
}
"#,
    );
    std::fs::create_dir_all(root.join("tools/bin")).expect("create relative PATH directory");
    std::fs::copy(&child, root.join("tools/bin/child.exe")).expect("place relative PATH child");
    std::fs::rename(&child, root.join("tools/child.exe")).expect("place child tool");
    let _cwd_child = emit(
        &root,
        "cwd-child",
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    !()
}
"#,
    );
    let tools = root.join("tools").to_string_lossy().replace('\\', "\\\\");
    // The parent image lives outside the working directory, so a lookup that
    // fell back to the parent's image directory or to Windows' own search
    // order would resolve differently from the POSIX rules.
    let parent = emit(
        &root,
        "parent",
        &r#"
using std;
using std::process;

fun status(command: process::Command) i32 {
    let mut attempt = command.spawn();
    let mut child = match attempt.finish() {
        !value => value,
        error! => return -1,
    };
    match child.wait() {
        !term => if term.succeeded() { 0 } else { 7 },
        error! => -2,
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    let env = init.env();
    // A relative path names a file under the working directory, with either
    // separator.
    if status(process::Command::init(std::PathView::init(&"tools/child.exe"), env)) != 7 {
        return process::ExitCode(1)!;
    }
    if status(process::Command::init(std::PathView::init(&"tools\x5cchild.exe"), env)) != 7 {
        return process::ExitCode(2)!;
    }
    // A requested working directory anchors the relative path.
    let inTools = process::Command::init(std::PathView::init(&"./child.exe"), env)
        .withCwd(std::PathView::init(&"tools"));
    if status(inTools) != 7 {
        return process::ExitCode(3)!;
    }
    // A bare name searches the child's `Path`, adding `PATHEXT` extensions.
    let search: [process::EnvEntry; 1] = [process::EnvEntry::init(&"Path", &"$TOOLS")];
    let searched = process::Command::init(std::PathView::init(&"child"), env)
        .withEnvironment(&search);
    if status(searched) != 7 {
        return process::ExitCode(4)!;
    }
    // An empty PATH segment names the child's inherited current directory.
    let current: [process::EnvEntry; 1] = [process::EnvEntry::init(&"Path", &";$TOOLS")];
    let currentDirectory = process::Command::init(std::PathView::init(&"cwd-child"), env)
        .withEnvironment(&current);
    if status(currentDirectory) != 0 {
        return process::ExitCode(6)!;
    }
    // A relative PATH entry is resolved against the child's working
    // directory: `bin` finds `tools\bin\child.exe`, while the parent's own
    // working directory has no `bin`.
    let relative: [process::EnvEntry; 1] = [process::EnvEntry::init(&"Path", &"bin")];
    let relativeEntry = process::Command::init(std::PathView::init(&"child"), env)
        .withEnvironment(&relative)
        .withCwd(std::PathView::init(&"tools"));
    if status(relativeEntry) != 7 {
        return process::ExitCode(8)!;
    }
    // A bare name outside that `Path` is not found, even in the working
    // directory or the parent's image directory.
    let missing = process::Command::init(std::PathView::init(&"parent.exe"), env)
        .withEnvironment(&search);
    if status(missing) != -1 {
        return process::ExitCode(5)!;
    }
    !()
}
"#
        .replace("$TOOLS", &tools),
    );
    let placed = root.join("bin/parent.exe");
    std::fs::rename(&parent, &placed).expect("place parent");
    std::fs::copy(&placed, root.join("parent.exe")).expect("expose parent beside the cwd");
    let status = Command::new(&placed)
        .current_dir(&root)
        .status_timeout("run Windows spawn resolution regression");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn windows_links_without_an_sdk_and_imports_only_documented_libraries() {
    let root = temp_dir("windows_links_without_an_sdk");
    let empty_kits = root.join("no-windows-kits");
    std::fs::create_dir(&empty_kits).expect("create empty kits directory");
    let main = root.join("main.nia");
    let exe = root.join("main.exe");
    // A random-seeded hash map draws its seed from `ProcessPrng`, and a
    // directory opens through `NtCreateFile`.
    std::fs::write(
        &main,
        r#"
using std::fs;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if std::HashMap[i32, i32]::tryInit() is !first {
        _ = first;
    } else {
        return process::ExitCode(1)!;
    }
    let mut dir = fs::Dir::cwd().?;
    dir.close().?;
    !()
}
"#,
    )
    .expect("write SDK-free source");
    let output = support::nia_command()
        .env_remove("LIB")
        .env("ProgramFiles(x86)", &empty_kits)
        .args(["emit", "--exe"])
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("emit SDK-free Windows executable");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status = Command::new(&exe)
        .status_timeout("run SDK-free Windows executable")
        .code();
    assert_eq!(status, Some(0));

    // Import directory DLL names are stored as ASCII in the image.
    let image = std::fs::read(&exe)
        .expect("read executable image")
        .to_ascii_lowercase();
    let contains = |name: &[u8]| image.windows(name.len()).any(|window| window == name);
    assert!(contains(b"kernel32.dll"));
    assert!(contains(b"ntdll.dll"));
    assert!(contains(b"bcryptprimitives.dll"));
    assert!(!contains(b"advapi32"));
}
