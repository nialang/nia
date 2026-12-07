// SPDX-License-Identifier: GPL-3.0-or-later
#[cfg(windows)]
use std::os::windows::process::CommandExt as _;
use std::process::Command;

mod support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

#[cfg(windows)]
const TRACKED_TEST_REPORTER_SOURCE: &str = r#"using std::{io, process, test};

fun failingCase() test::Error!() {
    test::fail()
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let cases = [test::Case::init("failure", failingCase)];
    let mut report = \result: test::CaseResult -> {
        if result.error() is ?failure {
            _ = io::debugPrint("FAIL {}: {}\n", [result.name(), failure]);
        }
    };
    let summary = test::Runner::init(cases).runWith(report);
    _ = io::debugPrint("{} passed, {} failed\n", [summary.passed(), summary.failed()]);
    if not summary.isSuccessful() {
        return process::ExitCode(1)!;
    }
    !()
}
"#;

#[cfg(windows)]
#[test]
fn tracked_test_reporter_links_with_emit_and_manifest_build() {
    let root = temp_dir("tracked_test_reporter_windows_linkage");
    let source = root.join("main.nia");
    let emitted = root.join(format!("emit-reporter{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&source, TRACKED_TEST_REPORTER_SOURCE).expect("write reporter source");

    let emit = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .arg("-o")
        .arg(&emitted)
        .output_timeout_for_build("link a tracked test reporter with nia emit --exe");
    assert!(
        emit.status.success(),
        "{}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let run = Command::new(&emitted).output_timeout_for_runtime("run emitted test reporter");
    assert_eq!(run.status.code(), Some(1));
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(report.contains("FAIL failure:"), "{report}");

    let package = root.join("package");
    std::fs::create_dir_all(package.join("src")).expect("create package source directory");
    std::fs::write(
        package.join("nia.toml"),
        "[package]\nname = \"reporter\"\nversion = \"1.0.0\"\n\
         [[executable]]\nname = \"reporter\"\npath = \"src/main.nia\"\n",
    )
    .expect("write package manifest");
    std::fs::write(package.join("src/main.nia"), TRACKED_TEST_REPORTER_SOURCE)
        .expect("write package reporter source");
    let build = support::nia_command()
        .args(["build", "reporter", "--root"])
        .arg(&package)
        .output_timeout_for_build("link a tracked test reporter through nia build");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
}

#[test]
fn emit_exe_can_write_stdout_through_std_io() {
    let root = temp_dir("emit_exe_can_write_stdout_through_std_io");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 0] = [];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    match stdout.writeAll(&b"nia\n") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    match stdout.writeUtf8(&"lambda: λ\n") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(2)!; },
    }
    let mut storage: [u8; 1] = [0];
    let mut bounded = io::FixedBufferWriter::init(&mut storage[..]);
    match bounded.writeUtf8(&"λ") {
        !ok => {
            _ = ok;
            return process::ExitCode(3)!;
        },
        io::BufferError::NoSpace! => {},
        error! => {
            _ = error;
            return process::ExitCode(4)!;
        },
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

    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "nia\nlambda: λ\n");
}

#[test]
fn emit_exe_can_format_to_stdout() {
    let root = temp_dir("emit_exe_can_format_to_stdout");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::fmt;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut buffer: [u8; 128] = [0; 128];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    match stdout.print(&"A¢€😀, {}\n", &[&'λ']) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    match stdout.flush() {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(2)!; },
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

    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "A¢€😀, λ\n");
}

/// Redirected standard output is a file or pipe, not a console: it receives
/// the bytes unchanged, ill-formed UTF-8 and escape sequences included, and
/// enabling ANSI escapes changes nothing.
#[test]
fn emit_exe_redirected_stdout_receives_bytes_unchanged() {
    let root = temp_dir("emit_exe_redirected_stdout_receives_bytes_unchanged");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut buffer: [u8; 3] = [0; 3];
    let mut stdout = io::FileWriter::stdout(&mut buffer[..]);
    stdout.enableAnsiEscapes().?;
    stdout.writeAll(b"\xe4\xb8\xad\xff\x1b[1m\xe4\xb8").?;
    stdout.flush().?;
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
        .output_timeout_for_build("emit redirected stdout executable");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).output_timeout_for_runtime("run redirected stdout executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(run.stdout, b"\xe4\xb8\xad\xff\x1b[1m\xe4\xb8");
}

#[test]
fn emit_exe_can_use_std_io_fixed_buffers() {
    let root = temp_dir("emit_exe_can_use_std_io_fixed_buffers");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::fmt;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 0];
    let mut writer = io::FixedBufferWriter::init(&mut storage[..]);
    writer.writeAll(&b"ni").?;
    match writer.print(&"nia {}", &[&7]) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    if writer.len() != 7 {
        return process::ExitCode(2)!;
    }
    match writer.writeAll(&b"++") {
        !ok => {
            _ = ok;
            return process::ExitCode(5)!;
        },
        error! => {
            if error != io::BufferError::NoSpace {
                return process::ExitCode(6)!;
            }
        },
    }

    let mut copied: [u8; 7] = [0, 0, 0, 0, 0, 0, 0];
    let mut reader = io::FixedBufferReader::init(writer.written());
    match reader.readExact(&mut copied[..]) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(3)!; },
    }
    let mut expected: &[u8] = &b"ninia 7";
    if copied[0] != expected[0] or copied[1] != expected[1] or copied[2] != expected[2] or copied[3] != expected[3] or copied[4] != expected[4] or copied[5] != expected[5] or copied[6] != expected[6] {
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
fn std_io_writers_write_bytes_and_runs_directly() {
    // Every in-memory writer implements `writeAll` and `writeByte` itself,
    // with one meaning whether called directly or through `Writer`: a fixed
    // buffer writes every byte or none, and a zero-capacity buffered writer
    // passes bytes straight through.
    let root = temp_dir("std_io_writers_write_bytes_and_runs_directly");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;
using std::slice;

fun viaTrait[W](writer: &mut W, bytes: &[u8]) bool
where W: io::Writer
{
    match writer.writeAll(bytes) { !ok => { _ = ok; false }, error! => { _ = error; true } }
}

fun byteViaTrait[W](writer: &mut W, byte: u8) bool
where W: io::Writer
{
    match writer.writeByte(byte) { !ok => { _ = ok; false }, error! => { _ = error; true } }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 4] = [0, 0, 0, 0];
    let mut fixed = io::FixedBufferWriter::init(&mut storage[..]);
    if fixed.writeAll(&b"ab") is error! { return process::ExitCode(1)!; }
    // Two bytes do not fit in the one left: nothing is written.
    if fixed.writeAll(&b"cde") is error! {} else { return process::ExitCode(2)!; }
    if not viaTrait(&mut fixed, &b"cde") { return process::ExitCode(3)!; }
    if fixed.len() != 2 { return process::ExitCode(4)!; }
    if byteViaTrait(&mut fixed, b'c') { return process::ExitCode(5)!; }
    if fixed.writeByte(b'd') is error! { return process::ExitCode(6)!; }
    if not byteViaTrait(&mut fixed, b'e') { return process::ExitCode(7)!; }
    if not fixed.written().equals(&b"abcd") { return process::ExitCode(8)!; }

    let mut discarding = io::DiscardingWriter::init();
    if viaTrait(&mut discarding, &b"abc") or byteViaTrait(&mut discarding, b'd') {
        return process::ExitCode(9)!;
    }
    if discarding.len() != 4 { return process::ExitCode(10)!; }

    let mut inner: [u8; 4] = [0, 0, 0, 0];
    let mut target = io::FixedBufferWriter::init(&mut inner[..]);
    let mut none: [u8; 0] = [];
    let mut passing = io::BufferedWriter[io::FixedBufferWriter]::init(&mut target, &mut none[..]);
    if byteViaTrait(&mut passing, b'x') or viaTrait(&mut passing, &b"yz") {
        return process::ExitCode(11)!;
    }
    if passing.flush() is error! { return process::ExitCode(12)!; }
    if not target.written().equals(&b"xyz") { return process::ExitCode(13)!; }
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
fn emit_exe_std_fmt_formats_primitives_and_array_list() {
    let root = temp_dir("emit_exe_std_fmt_formats_primitives_and_array_list");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::collections;
using std::fmt;
using std::io;
using std::mem;
using std::process;
using std::slice;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut raw: [u8; 256] = [0; 256];
    let mut stdout = io::FileWriter::stdout(&mut raw);

    let mut allocator = mem::PageAllocator::init();
    let mut values = std::ArrayList[i32]::init();
    defer values.deinit(&mut allocator).?;

    values.push(&mut allocator, 10).?;
    values.push(&mut allocator, 20).?;
    values.push(&mut allocator, 30).?;

    let mut total = 0;
    for &value in values.iter() {
        total += value;
    }

    let signed: i8 = -5i8;
    let wide: u64 = 123456789u64;
    let max_u128 = u128::MAX;
    let ok = true;
    let ch = 'λ';
    let byte = 171u8;
    let neg = -171i32;
    let numbers: [i32; 3] = [4, 5, 6];
    stdout.print(&"list={} slice={} total={} signed={} wide={} max_u128={} ok={} ch={} hex={x} HEX={X} bin={b} oct={o} neg_hex={x}\n", &[
        &values,
        &numbers[..],
        &total,
        &signed,
        &wide,
        &max_u128,
        &ok,
        &ch,
        &byte,
        &byte,
        &byte,
        &byte,
        &neg,
    ]).?;
    stdout.flush().?;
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

    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "list=[10, 20, 30] slice=[4, 5, 6] total=60 signed=-5 wide=123456789 max_u128=340282366920938463463374607431768211455 ok=true ch=λ hex=ab HEX=AB bin=10101011 oct=253 neg_hex=-ab\n"
    );
}

#[test]
fn emit_exe_std_fmt_formats_alignment_and_width() {
    let root = temp_dir("emit_exe_std_fmt_formats_alignment_and_width");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std;
using std::fmt;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut raw: [u8; 256] = [0; 256];
    let mut stdout = io::FileWriter::stdout(&mut raw);
    let value: i32 = 7;
    let neg: i32 = -7;
    let byte = 171u8;
    let text = "nia";
    let text_slice: &[char] = &text;
    let ch = 'λ';
    let flag = true;
    let width = 5usize;
    let precision = 2usize;
    stdout.print(&"r='{>5}' l='{<5}' c='{^5}' fr='{_>5}' fl='{_<5}' fc='{*^5}' z='{05}' ez='{0>5}' plus='{+}' plusw='{+5}' plusz='{+05}' nz='{05}' hx='{08x}' alt='{#x}' altw='{#08x}' bin='{#b}' oct='{#o}' text='{>5}' trunc='{.2}' trw='{>5.2}' tf='{_>5.2}' ch='{<3}' ch0='{.0}' bool='{>6}' btr='{>4.2}' hex='{x}' dw='{<*}' dp='{.*}' dwp='{>*.*}' bare='{*}' literal='{{}}'\n", &[
        &value,
        &value,
        &value,
        &value,
        &value,
        &value,
        &value,
        &value,
        &value,
        &value,
        &value,
        &neg,
        &byte,
        &byte,
        &byte,
        &byte,
        &byte,
        text_slice,
        text_slice,
        text_slice,
        text_slice,
        &ch,
        &ch,
        &flag,
        &flag,
        &byte,
        text_slice,
        &width,
        text_slice,
        &precision,
        text_slice,
        &width,
        &precision,
        text_slice,
        &width,
    ]).?;
    stdout.flush().?;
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

    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "r='    7' l='7    ' c='  7  ' fr='____7' fl='7____' fc='**7**' z='00007' ez='00007' plus='+7' plusw='   +7' plusz='+0007' nz='-0007' hx='000000ab' alt='0xab' altw='0x0000ab' bin='0b10101011' oct='0253' text='  nia' trunc='ni' trw='   ni' tf='___ni' ch='λ  ' ch0='' bool='  true' btr='  tr' hex='ab' dw='nia  ' dp='ni' dwp='   ni' bare='  nia' literal='{}'\n"
    );
}

#[test]
fn emit_exe_std_fmt_keeps_sign_and_radix_prefix_before_zero_padding() {
    let root = temp_dir("emit_exe_std_fmt_keeps_sign_and_radix_prefix_before_zero_padding");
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
    let mut raw: [u8; 256] = [0; 256];
    let mut stdout = io::FileWriter::stdout(&mut raw);
    let positive = 42i128;
    let negative = -42i128;
    let unsigned = 42u128;
    let zero = 0i128;
    stdout.print("", []).?;
    stdout.print("{#0>8x}|{#0>8x}|{+#08X}|{#08b}|{#08o}|{#08x}|{#08x}|{#3x}|{#<8x}|{*^9x}\n", [
        positive, negative, positive, positive, positive,
        unsigned, zero, positive, positive, negative,
    ]).?;
    stdout.flush().?;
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
    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "0x00002a|-0x0002a|+0X0002A|0b101010|00000052|0x00002a|0x000000|0x2a|2a######|***-2a***\n"
    );
}

#[test]
fn emit_exe_std_fmt_formats_byte_slices_as_bytes() {
    let root = temp_dir("emit_exe_std_fmt_formats_byte_slices_as_bytes");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    let mut raw: [u8; 128] = [0; 128];
    let mut stdout = io::FileWriter::stdout(&mut raw);
    let bytes: &[u8] = &b"nia";
    stdout.print(&"bytes={} right='{>5}' left='{<5}' trunc='{.2}'\n", &[
        bytes,
        bytes,
        bytes,
        bytes,
    ]).?;
    stdout.flush().?;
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

    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "bytes=nia right='  nia' left='nia  ' trunc='ni'\n"
    );
}

#[test]
fn emit_exe_std_fmt_formats_pointers() {
    let root = temp_dir("emit_exe_std_fmt_formats_pointers");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::io;
using std::process;

fun eq_bytes(left: &[u8], right: &[u8]) bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0usize;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1usize;
    }
    true
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut value = 1234i32;
    let ptr = &value;
    let addr = ptr as usize;

    let mut pointer_storage: [u8; 64] = [0; 64];
    let mut pointer_writer = io::FixedBufferWriter::init(&mut pointer_storage[..]);
    pointer_writer.print(&"{p}", &[&ptr]).?;

    let mut addr_storage: [u8; 64] = [0; 64];
    let mut addr_writer = io::FixedBufferWriter::init(&mut addr_storage[..]);
    addr_writer.print(&"{#x}", &[&addr]).?;

    if not eq_bytes(pointer_writer.written(), addr_writer.written()) {
        return process::ExitCode(1)!;
    }

    let mut display_storage: [u8; 64] = [0; 64];
    let mut display_writer = io::FixedBufferWriter::init(&mut display_storage[..]);
    display_writer.print(&"{}", &[&ptr]).?;
    if not eq_bytes(display_writer.written(), addr_writer.written()) {
        return process::ExitCode(2)!;
    }

    let mut mut_ptr = &mut value;
    let mut mut_storage: [u8; 64] = [0; 64];
    let mut mut_writer = io::FixedBufferWriter::init(&mut mut_storage[..]);
    mut_writer.print(&"{p}", &[&mut_ptr]).?;
    if mut_writer.len() < 3usize or mut_writer.written()[0] != b'0' or mut_writer.written()[1] != b'x' {
        return process::ExitCode(3)!;
    }

    let mut padded_storage: [u8; 80] = [0; 80];
    let mut padded_writer = io::FixedBufferWriter::init(&mut padded_storage[..]);
    padded_writer.print(&"{_>20p}", &[&ptr]).?;
    if padded_writer.len() != 20usize {
        return process::ExitCode(4)!;
    }
    let written = padded_writer.written();
    let mut index = 0usize;
    while index + pointer_writer.len() < 20usize {
        if written[index] != b'_' {
            return process::ExitCode(5)!;
        }
        index += 1usize;
    }
    let mut pointer_index = 0usize;
    while pointer_index < pointer_writer.len() {
        if written[index + pointer_index] != pointer_writer.written()[pointer_index] {
            return process::ExitCode(6)!;
        }
        pointer_index += 1usize;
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

    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn emit_exe_std_fmt_reports_template_errors() {
    let root = temp_dir("emit_exe_std_fmt_reports_template_errors");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::io;
using std::process;

fun expect_error(result: fmt::Error!(), expected: fmt::Error) bool {
    match result {
        !ok => { _ = ok;
                false },
        error! => { error == expected },
    }
}

struct CountingFormatWriter {
    len: usize,
}

extend CountingFormatWriter : fmt::FormatWriter {
    fun writeFmtBytes(&mut self, bytes: &[u8]) fmt::Error!() {
        self.len += bytes.len();
        !()
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 32] = [0; 32];
    let mut writer = io::FixedBufferWriter::init(&mut storage[..]);
    let value = 7;

    if not expect_error(writer.print(&"{}", &[]), fmt::Error::MissingArgument) {
        return process::ExitCode(1)!;
    }
    if not expect_error(writer.print(&"", &[&value]), fmt::Error::ExtraArgument) {
        return process::ExitCode(2)!;
    }
    if not expect_error(writer.print(&"{", &[]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(3)!;
    }
    if not expect_error(writer.print(&"}", &[]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(4)!;
    }
    match writer.print(&"{{{}}}", &[&value]) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(5)!; },
    }
    if writer.len() != 3 {
        return process::ExitCode(6)!;
    }
    let written = writer.written();
    if written[0] != b'{' or written[1] != b'7' or written[2] != b'}' {
        return process::ExitCode(7)!;
    }
    if not expect_error(writer.print(&"{q}", &[&value]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(8)!;
    }
    let flag = true;
    if not expect_error(writer.print(&"{x}", &[&flag]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(9)!;
    }
    if not expect_error(writer.print(&"{z}", &[&value]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(10)!;
    }
    match writer.print(&"{X}", &[&value]) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(11)!; },
    }
    if not expect_error(writer.print(&"{q}", &[&value]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(12)!;
    }
    let byte = 7u8;
    if not expect_error(writer.print(&"{08", &[&value]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(13)!;
    }
    if not expect_error(writer.print(&"{+}", &[&byte]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(14)!;
    }
    if not expect_error(writer.print(&"{+}", &[&flag]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(15)!;
    }
    if not expect_error(writer.print(&"{#}", &[&value]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(16)!;
    }
    if not expect_error(writer.print(&"{#}", &[&flag]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(17)!;
    }
    if not expect_error(writer.print(&"{.}", &[&flag]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(18)!;
    }
    if not expect_error(writer.print(&"{.2}", &[&value]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(19)!;
    }
    if not expect_error(writer.print(&"{_5}", &[&flag]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(20)!;
    }
    let ptr = &value;
    if not expect_error(writer.print(&"{+p}", &[&ptr]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(21)!;
    }
    if not expect_error(writer.print(&"{#p}", &[&ptr]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(22)!;
    }
    if not expect_error(writer.print(&"{.2p}", &[&ptr]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(23)!;
    }
    if not expect_error(writer.print(&"{<*}", &[&value]), fmt::Error::MissingArgument) {
        return process::ExitCode(24)!;
    }
    let bad_width = 5u32;
    if not expect_error(writer.print(&"{<*}", &[&value, &bad_width]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(25)!;
    }
    if not expect_error(writer.print(&"{.*}", &[&flag]), fmt::Error::MissingArgument) {
        return process::ExitCode(26)!;
    }
    if not expect_error(writer.print(&"{.*}", &[&flag, &bad_width]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(27)!;
    }
    if not expect_error(
        writer.print(&"{999999999999999999999999999999}", &[&value]),
        fmt::Error::InvalidTemplate,
    ) {
        return process::ExitCode(28)!;
    }
    if not expect_error(
        writer.print(&"{.999999999999999999999999999999}", &[&value]),
        fmt::Error::InvalidTemplate,
    ) {
        return process::ExitCode(29)!;
    }

    let invalidRadixSpec = fmt::FormatSpec::init(
        fmt::FormatPresentation::Display,
        8usize,
        null,
        '_',
        fmt::FormatAlignment::Right,
        false,
        false,
    );
    let mut radixWriter = CountingFormatWriter { len: 0usize };
    let mut formatter = fmt::Formatter::init(&mut radixWriter);
    if not expect_error(
        formatter.writeUnsignedRadixSpec(7u128, 0u128, false, invalidRadixSpec),
        fmt::Error::InvalidTemplate,
    ) or radixWriter.len != 0usize {
        return process::ExitCode(30)!;
    }
    if not expect_error(
        formatter.writeUnsignedRadixSpec(7u128, 1u128, false, invalidRadixSpec),
        fmt::Error::InvalidTemplate,
    ) or radixWriter.len != 0usize {
        return process::ExitCode(31)!;
    }
    if not expect_error(
        formatter.writeUnsignedRadixSpec(7u128, 3u128, false, invalidRadixSpec),
        fmt::Error::InvalidTemplate,
    ) or radixWriter.len != 0usize {
        return process::ExitCode(32)!;
    }
    if not expect_error(
        formatter.writeSignedRadix(-7i128, 3u128, false),
        fmt::Error::InvalidTemplate,
    ) or radixWriter.len != 0usize {
        return process::ExitCode(33)!;
    }
    let invalidAlignmentSpec = fmt::FormatSpec::init(
        fmt::FormatPresentation::Display,
        8usize,
        null,
        '_',
        17i32 as fmt::FormatAlignment,
        false,
        false,
    );
    if not expect_error(invalidAlignmentSpec.validate(), fmt::Error::InvalidTemplate) {
        return process::ExitCode(34)!;
    }
    if not expect_error(
        formatter.writeUnsignedRadixSpec(7u128, 10u128, false, invalidAlignmentSpec),
        fmt::Error::InvalidTemplate,
    ) or radixWriter.len != 0usize {
        return process::ExitCode(35)!;
    }
    let invalidPresentationSpec = fmt::FormatSpec::init(
        17i32 as fmt::FormatPresentation,
        8usize,
        null,
        '_',
        fmt::FormatAlignment::Right,
        false,
        false,
    );
    if not expect_error(
        formatter.writePaddingBefore(1usize, invalidPresentationSpec),
        fmt::Error::InvalidTemplate,
    ) or radixWriter.len != 0usize {
        return process::ExitCode(36)!;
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
fn emit_exe_std_fmt_default_format_spec_rejects_unsupported_width() {
    let root = temp_dir("emit_exe_std_fmt_default_format_spec_rejects_unsupported_width");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::fmt;
using std::io;
using std::process;

struct Point {
    value: i32,
}

extend Point : fmt::Format {
    fun format(&self, formatter: &mut fmt::Formatter) fmt::Error!() {
        self.value.format(formatter)
    }
}

fun expect_error(result: fmt::Error!(), expected: fmt::Error) bool {
    match result {
        !ok => { _ = ok; false },
        error! => { error == expected },
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut raw: [u8; 32] = [0; 32];
    let mut writer = io::FixedBufferWriter::init(&mut raw[..]);
    let point = Point { value: 7 };
    if not expect_error(writer.print(&"{>6}", [point]), fmt::Error::InvalidTemplate) {
        return process::ExitCode(1)!;
    }
    if writer.len() != 0 {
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
    let run = Command::new(&exe).output_timeout_for_runtime("run emitted executable");
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn emit_exe_std_debug_print_returns_format_and_flush_errors() {
    let root = temp_dir("emit_exe_std_debug_print_returns_format_and_flush_errors");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::fmt;
using std::fs;
using std::process;

fun exitCode[E](error: E) i32
where E: std::builtin::IntoError[process::ExitCode]
{
    let code: process::ExitCode = error.intoError();
    code.0
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    match io::debugPrint(&"{", &[]) {
        !ok => {
            _ = ok;
            return process::ExitCode(1)!;
        },
        io::DebugPrintError::Format(fmt::Error::InvalidTemplate)! => {},
        error! => {
            _ = error;
            return process::ExitCode(2)!;
        },
    }

    match io::debugPrint(&"closed stderr\n", &[]) {
        !ok => {
            _ = ok;
            return process::ExitCode(3)!;
        },
        io::DebugPrintError::Flush(fs::Error::BadFd)! => {},
        error! => {
            _ = error;
            return process::ExitCode(4)!;
        },
    }

    if exitCode(io::DebugPrintError::Format(fmt::Error::MissingArgument)) != 22 {
        return process::ExitCode(5)!;
    }
    if exitCode(io::DebugPrintError::Flush(fs::Error::BadFd)) != 9 {
        return process::ExitCode(6)!;
    }
    if exitCode(std::TextFormatError::InvalidUtf8(
        std::unicode::Utf8DecodeError::InvalidLeadingByte,
    )) != 22 {
        return process::ExitCode(7)!;
    }
    if exitCode(std::TextFormatError::Allocation(std::mem::Error::OutOfMemory)) != 12 {
        return process::ExitCode(8)!;
    }
    if exitCode(std::TextFormatError::Format(fmt::Error::InvalidTemplate)) != 22 {
        return process::ExitCode(9)!;
    }

    !()
}
"#,
    )
    .expect("write debug error source");

    let emit = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe std debug errors");
    assert!(
        emit.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&emit.stderr)
    );

    #[cfg(unix)]
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg("exec 2>&-; exec \"$1\"")
        .arg("sh")
        .arg(&exe)
        .status_timeout("run emitted std debug error executable with closed stderr");
    #[cfg(windows)]
    let status = Command::new(&exe)
        .creation_flags(0x08000000)
        .status_timeout("run emitted std debug error executable with closed stderr");
    #[cfg(unix)]
    assert_eq!(status.code(), Some(0));
    #[cfg(windows)]
    assert_eq!(status.code(), Some(3));
}

#[test]
fn emit_exe_std_parse_parses_primitives() {
    let root = temp_dir("emit_exe_std_parse_parses_primitives");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::parse;
using std::process;
using std::slice;

enum LevelError: i32 {
    Invalid = 1,
    _,
}

struct Level {
    code: u8,
}

extend Level : parse::From[&[char]] {
    type Error = LevelError;

    fun from(input: &[char]) LevelError!Level {
        if input.equals(&"high") {
            !Level { code: 1 }
        } else {
            LevelError::Invalid!
        }
    }
}

fun expect_i32(result: parse::Error!i32, expected: i32) bool {
    match result {
        !value => { value == expected },
        error! => { _ = error;
                false },
    }
}

fun expect_error_i32(result: parse::Error!i32, expected: parse::Error) bool {
    match result {
        !value => { _ = value;
                false },
        error! => { error == expected },
    }
}

fun expect_error_u8(result: parse::Error!u8, expected: parse::Error) bool {
    match result {
        !value => { _ = value;
                false },
        error! => { error == expected },
    }
}

fun expect_u8(result: parse::Error!u8, expected: u8) bool {
    match result {
        !value => { value == expected },
        error! => { _ = error;
                false },
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    if not expect_i32((&"-2147483648").parse[i32](), i32::MIN) {
        return process::ExitCode(1)!;
    }
    if not expect_i32((&"+2147483647").parse[i32](), i32::MAX) {
        return process::ExitCode(2)!;
    }
    match (&"340282366920938463463374607431768211455").parse[u128]() {
        !value => { if value != u128::MAX {
                return process::ExitCode(3)!;
            } },
        error! => { return process::ExitCode(4)!; },
    }
    match (&"12345").parse[usize]() {
        !value => { if value != 12345 {
                return process::ExitCode(5)!;
            } },
        error! => { return process::ExitCode(6)!; },
    }
    match (&"false").parse[bool]() {
        !value => { if value {
                return process::ExitCode(7)!;
            } },
        error! => { return process::ExitCode(8)!; },
    }

    if not expect_error_i32((&"").parse[i32](), parse::Error::Empty) {
        return process::ExitCode(9)!;
    }
    if not expect_error_i32((&"-").parse[i32](), parse::Error::InvalidDigit) {
        return process::ExitCode(10)!;
    }
    if not expect_error_i32((&"12x").parse[i32](), parse::Error::InvalidDigit) {
        return process::ExitCode(11)!;
    }
    if not expect_error_i32((&"2147483648").parse[i32](), parse::Error::Overflow) {
        return process::ExitCode(12)!;
    }
    if not expect_error_u8((&"-1").parse[u8](), parse::Error::InvalidSign) {
        return process::ExitCode(13)!;
    }
    if not expect_error_u8((&"256").parse[u8](), parse::Error::Overflow) {
        return process::ExitCode(14)!;
    }
    if not expect_u8((&"ff").parseRadix[u8](16), 255) {
        return process::ExitCode(15)!;
    }
    if not expect_u8((&"0xff").parse[u8](), 255) {
        return process::ExitCode(16)!;
    }
    if not expect_u8((&"10101010").parseRadix[u8](2), 170) {
        return process::ExitCode(17)!;
    }
    if not expect_u8((&"0b10101010").parse[u8](), 170) {
        return process::ExitCode(18)!;
    }
    if not expect_u8((&"0o377").parse[u8](), 255) {
        return process::ExitCode(19)!;
    }
    if not expect_i32((&"-7B").parseRadix[i32](16), -123) {
        return process::ExitCode(20)!;
    }
    if not expect_i32((&"-0x7B").parse[i32](), -123) {
        return process::ExitCode(21)!;
    }
    if not expect_i32((&"+0b1111011").parse[i32](), 123) {
        return process::ExitCode(22)!;
    }
    if not expect_error_u8((&"2").parseRadix[u8](2), parse::Error::InvalidDigit) {
        return process::ExitCode(23)!;
    }
    if not expect_error_u8((&"10").parseRadix[u8](1), parse::Error::InvalidRadix) {
        return process::ExitCode(24)!;
    }
    match (&"yes").parse[bool]() {
        !value => { _ = value;
                return process::ExitCode(25)!; },
        error! => { if error != parse::Error::InvalidValue {
                return process::ExitCode(25)!;
            } },
    }
    match (&"high").parse[Level]() {
        !level => { if level.code != 1 {
                return process::ExitCode(41)!;
            } },
        error! => { return process::ExitCode(42)!; },
    }
    match (&"low").parse[Level]() {
        !level => { _ = level;
                return process::ExitCode(43)!; },
        error! => { if error != LevelError::Invalid {
                return process::ExitCode(44)!;
            } },
    }
    match (&"ffffffffffffffffffffffffffffffff").parseRadix[u128](16) {
        !value => { if value != u128::MAX {
                return process::ExitCode(26)!;
            } },
        error! => { return process::ExitCode(27)!; },
    }
    match (&"100000000000000000000000000000000").parseRadix[u128](16) {
        !value => { _ = value;
                return process::ExitCode(28)!; },
        error! => { if error != parse::Error::Overflow {
                return process::ExitCode(29)!;
            } },
    }
    if not expect_error_u8((&"+1").parse[u8](), parse::Error::InvalidSign) {
        return process::ExitCode(30)!;
    }
    if not expect_error_u8((&"0xff").parseRadix[u8](16), parse::Error::InvalidDigit) {
        return process::ExitCode(31)!;
    }
    if not expect_error_u8((&"0x").parse[u8](), parse::Error::InvalidDigit) {
        return process::ExitCode(32)!;
    }
    if not expect_error_u8((&"0b2").parse[u8](), parse::Error::InvalidDigit) {
        return process::ExitCode(33)!;
    }
    if not expect_u8((&b"255").parse[u8](), 255) {
        return process::ExitCode(34)!;
    }
    if not expect_u8((&b"0xff").parse[u8](), 255) {
        return process::ExitCode(35)!;
    }
    if not expect_u8((&b"ff").parseRadix[u8](16), 255) {
        return process::ExitCode(36)!;
    }
    match (&b"true").parse[bool]() {
        !value => { if not value {
                return process::ExitCode(37)!;
            } },
        error! => { return process::ExitCode(38)!; },
    }
    if not expect_error_u8((&b"0xff").parseRadix[u8](16), parse::Error::InvalidDigit) {
        return process::ExitCode(39)!;
    }
    let invalidBytes: [u8; 1] = [255];
    if not expect_error_u8((&invalidBytes).parse[u8](), parse::Error::InvalidDigit) {
        return process::ExitCode(40)!;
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
fn emit_exe_std_io_read_to_end_is_bounded_and_allocator_failures_are_retryable() {
    let root = temp_dir("emit_exe_std_io_read_to_end_and_failing_allocator");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::{collections, io, mem, process, test};

enum ReadFault { End, Invalid, Source(u32) }
struct FaultReader { calls: usize, invalidCount: bool }
extend FaultReader : io::Reader {
    type Error = ReadFault;
    fun endOfStream(&self) ReadFault { .End }
    fun invalidRead(&self) ReadFault { .Invalid }
    fun read(&mut self, bytes: &mut [u8]) ReadFault!usize {
        self.calls += 1;
        if self.invalidCount { return !(bytes.len() + 1); }
        if self.calls > 1 { return .Source(123)!; }
        bytes[0] = b'x';
        !1usize
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut outputStorage: [u8; 8192] = [0; 8192];
    let mut backing = mem::FixedBufferAllocator::init(&mut outputStorage[..]);
    let allocator: &mut mem::Allocator = &mut backing;
    let mut output = collections::ArrayList[u8]::init();
    defer output.deinit(allocator).?;

    let mut exactReader = io::FixedBufferReader::init(&b"abcdef");
    match io::readToEnd(&mut exactReader, allocator, 6, &mut output) {
        !() => {},
        error! => {
            match error {
                .Memory(_) => return process::ExitCode(12)!,
                _ => return process::ExitCode(13)!,
            }
        },
    }
    if output.len() != 6usize or output.asSlice()[0] != b'a' or output.asSlice()[5] != b'f' {
        return process::ExitCode(2)!;
    }

    output.clear();
    let mut limitedReader = io::FixedBufferReader::init(&b"abcdef");
    match io::readToEnd(&mut limitedReader, allocator, 3, &mut output) {
        !() => return process::ExitCode(3)!,
        error! => {
            match error {
                .LimitExceeded => {},
                _ => return process::ExitCode(4)!,
            }
        },
    }
    if output.len() != 3usize or output.asSlice()[2] != b'c' or limitedReader.remaining() != 2usize {
        return process::ExitCode(5)!;
    }

    output.clear();
    let mut unlimited = io::FixedBufferReader::init(b"ok");
    match io::readToEnd(&mut unlimited, allocator, usize::MAX, &mut output) {
        !() => {},
        _ => return process::ExitCode(21)!,
    }
    if output.len() != 2usize { return process::ExitCode(22)!; }
    output.clear();
    let mut faulty: FaultReader = .{ calls: 0, invalidCount: false };
    match io::readToEnd(&mut faulty, allocator, 4, &mut output) {
        io::ReadToEndError[ReadFault]::Read(ReadFault::Source(123))! => {},
        _ => return process::ExitCode(23)!,
    }
    if output.len() != 1usize or output.asSlice()[0] != b'x' {
        return process::ExitCode(24)!;
    }
    output.clear();
    let mut invalid: FaultReader = .{ calls: 0, invalidCount: true };
    match io::readToEnd(&mut invalid, allocator, 4, &mut output) {
        io::ReadToEndError[ReadFault]::Read(ReadFault::Invalid)! => {},
        _ => return process::ExitCode(25)!,
    }
    if output.len() != 0usize { return process::ExitCode(26)!; }

    let mut smallStorage: [u8; 8] = [0; 8];
    let mut smallBacking = mem::FixedBufferAllocator::init(&mut smallStorage[..]);
    let backing: &mut mem::Allocator = &mut smallBacking;
    let mut failing = test::FailingAllocator::init(backing);
    let block = failing.alloc(mem::Layout::init(4, 1).?).?;
    failing.failNextFree();
    match failing.free(block) {
        !() => return process::ExitCode(6)!,
        mem::Error::Invalid! => {},
        error! => { _ = error; return process::ExitCode(7)!; },
    }
    if failing.activeBlocks() != 1usize {
        return process::ExitCode(8)!;
    }
    failing.clearFailures();
    failing.free(block).?;
    if failing.activeBlocks() != 0usize {
        return process::ExitCode(9)!;
    }
    let block = failing.alloc(mem::Layout::init(4, 1).?).?;
    failing.failNextResize();
    if failing.remap(block, mem::Layout::init(8, 1).?) is ?unexpected {
        _ = unexpected;
        return process::ExitCode(19)!;
    }
    failing.clearFailures();
    let resized = match failing.remap(block, mem::Layout::init(8, 1).?) {
        ?resized => resized,
        null => return process::ExitCode(20)!,
    };
    failing.free(resized).?;
    failing.failNextAllocation();
    match failing.alloc(mem::Layout::init(4, 1).?) {
        !block => { _ = block; return process::ExitCode(10)!; },
        mem::Error::OutOfMemory! => {},
        error! => { _ = error; return process::ExitCode(11)!; },
    }

    let mut retryStorage: [u8; 16] = [0; 16];
    let mut retryBacking = mem::FixedBufferAllocator::init(&mut retryStorage[..]);
    let backing: &mut mem::Allocator = &mut retryBacking;
    let mut retryAllocator = test::FailingAllocator::init(backing);
    let allocator: &mut mem::Allocator = &mut retryAllocator;
    let mut retryOutput = collections::ArrayList[u8]::init();
    let mut retryReader = io::FixedBufferReader::init(&b"xyz");
    retryAllocator.failNextAllocation();
    match io::readToEnd(&mut retryReader, allocator, 3, &mut retryOutput) {
        !() => return process::ExitCode(14)!,
        error! => {
            match error {
                .Memory(_) => {},
                _ => return process::ExitCode(15)!,
            }
        },
    }
    if retryReader.remaining() != 3usize or retryOutput.len() != 0usize {
        return process::ExitCode(16)!;
    }
    retryAllocator.clearFailures();
    match io::readToEnd(&mut retryReader, allocator, 3, &mut retryOutput) {
        !() => {},
        error! => { _ = error; return process::ExitCode(18)!; },
    }
    if retryOutput.len() != 3usize or retryReader.remaining() != 0usize {
        return process::ExitCode(17)!;
    }
    retryOutput.deinit(allocator).?;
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
        .output_timeout_for_build("emit bounded read-to-end and failing allocator tests");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status = Command::new(&exe).status_timeout("run read-to-end and allocator tests");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_can_use_std_io_discarding_writer_and_limited_reader() {
    let root = temp_dir("emit_exe_can_use_std_io_discarding_writer_and_limited_reader");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut discard = io::DiscardingWriter::init();
    match discard.writeAll(&b"abcdef") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    if discard.len() != 6 {
        return process::ExitCode(2)!;
    }

    let mut source = io::FixedBufferReader::init(&b"abcdef");
    let mut limited = io::LimitedReader[io::FixedBufferReader]::init(
        &mut source,
        io::Limit::limited(3),
    );
    let mut copied: [u8; 4] = [0, 0, 0, 0];
    let mut n: usize;
    match limited.read(&mut copied[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(3)!; },
    }
    if n != 3 {
        return process::ExitCode(4)!;
    }
    if copied[0] != b'a' or copied[1] != b'b' or copied[2] != b'c' {
        return process::ExitCode(5)!;
    }
    match limited.read(&mut copied[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(6)!; },
    }
    if n != 0 {
        return process::ExitCode(7)!;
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
fn emit_exe_can_use_std_io_buffered_writer() {
    let root = temp_dir("emit_exe_can_use_std_io_buffered_writer");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 16] = [0; 16];
    let mut backing = io::FixedBufferWriter::init(&mut storage[..]);
    let mut buffer_storage: [u8; 4] = [0; 4];
    let mut writer = io::BufferedWriter[io::FixedBufferWriter]::init(
        &mut backing,
        &mut buffer_storage[..],
    );

    match writer.writeAll(&b"abc") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    if writer.len() != 3 or backing.len() != 0 {
        return process::ExitCode(2)!;
    }

    match writer.writeByte(b'd') {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(3)!; },
    }
    if writer.len() != 4 or backing.len() != 0 {
        return process::ExitCode(4)!;
    }

    match writer.writeAll(&b"efghij") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(5)!; },
    }
    if writer.len() != 0 or backing.len() != 10 {
        return process::ExitCode(6)!;
    }

    match writer.flush() {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(7)!; },
    }
    if backing.len() != 10 {
        return process::ExitCode(8)!;
    }

    let mut expected: &[u8] = &b"abcdefghij";
    let mut written = backing.written();
    let mut index = 0usize;
    while index < written.len() {
        if written[index] != expected[index] {
            return process::ExitCode(9)!;
        }
        index += 1usize;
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
fn emit_exe_std_io_buffered_writer_flushes_partial_writes() {
    let root = temp_dir("emit_exe_std_io_buffered_writer_flushes_partial_writes");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

struct PartialWriter {
    inner: io::FixedBufferWriter,
}

extend PartialWriter {
    fun init(buffer: &mut [u8]) PartialWriter {
        Self { inner: io::FixedBufferWriter::init(buffer) }
    }

    fun len(&self) usize {
        self.inner.len()
    }

    fun written(&self) &[u8] {
        self.inner.written()
    }
}

extend PartialWriter : io::Writer {
    type Error = io::BufferError;

    fun shortWrite(&self) Error {
        io::BufferError::ShortWrite
    }

    fun write(&mut self, bytes: &[u8]) Error!usize {
        let mut count = bytes.len();
        if count > 2usize {
            count = 2usize;
        }
        self.inner.write(&bytes[0..count])
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 16] = [0; 16];
    let mut backing = PartialWriter::init(&mut storage[..]);
    let mut buffer_storage: [u8; 8] = [0; 8];
    let mut writer = io::BufferedWriter[PartialWriter]::init(
        &mut backing,
        &mut buffer_storage[..],
    );

    match writer.writeAll(&b"abcdef") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    if writer.len() != 6 or backing.len() != 0 {
        return process::ExitCode(2)!;
    }

    match writer.flush() {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(3)!; },
    }
    if writer.len() != 0 or backing.len() != 6 {
        return process::ExitCode(4)!;
    }

    let expected: &[u8] = &b"abcdef";
    let written = backing.written();
    let mut index = 0usize;
    while index < expected.len() {
        if written[index] != expected[index] {
            return process::ExitCode(5)!;
        }
        index += 1usize;
    }

    let mut direct_storage: [u8; 16] = [0; 16];
    let mut direct_backing = PartialWriter::init(&mut direct_storage[..]);
    let mut direct_buffer_storage: [u8; 4] = [0; 4];
    let mut direct_writer = io::BufferedWriter[PartialWriter]::init(
        &mut direct_backing,
        &mut direct_buffer_storage[..],
    );
    match direct_writer.writeAll(&b"ghijkl") {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(6)!; },
    }
    if direct_writer.len() != 0 or direct_backing.len() != 6 {
        return process::ExitCode(7)!;
    }
    let direct_expected: &[u8] = &b"ghijkl";
    let direct_written = direct_backing.written();
    index = 0usize;
    while index < direct_expected.len() {
        if direct_written[index] != direct_expected[index] {
            return process::ExitCode(8)!;
        }
        index += 1usize;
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
fn emit_exe_std_io_buffered_writer_retains_only_unwritten_bytes_after_failure() {
    let root =
        temp_dir("emit_exe_std_io_buffered_writer_retains_only_unwritten_bytes_after_failure");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;
using std::slice;

enum RetryError {
    Injected,
    ShortWrite,
}

struct RetryWriter {
    inner: io::FixedBufferWriter,
    attempt: usize,
}

extend RetryWriter {
    fun init(buffer: &mut [u8]) RetryWriter {
        Self { inner: io::FixedBufferWriter::init(buffer), attempt: 0 }
    }

    fun written(&self) &[u8] {
        self.inner.written()
    }
}

extend RetryWriter : io::Writer {
    type Error = RetryError;

    fun shortWrite(&self) Error {
        RetryError::ShortWrite
    }

    fun write(&mut self, bytes: &[u8]) Error!usize {
        if self.attempt == 1usize {
            self.attempt += 1usize;
            return RetryError::Injected!;
        }
        self.attempt += 1usize;
        let mut count = bytes.len();
        if count > 2usize {
            count = 2usize;
        }
        match self.inner.write(&bytes[0..count]) {
            !written => { !written },
            error! => { _ = error; RetryError::ShortWrite! },
        }
    }
}

struct ZeroWriter {
    attempts: usize,
}

extend ZeroWriter : io::Writer {
    type Error = RetryError;

    fun shortWrite(&self) Error {
        RetryError::ShortWrite
    }

    fun write(&mut self, bytes: &[u8]) Error!usize {
        _ = bytes;
        self.attempts += 1usize;
        !0usize
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut storage: [u8; 16] = [0; 16];
    let mut backing = RetryWriter::init(&mut storage[..]);
    let mut bufferedStorage: [u8; 8] = [0; 8];
    let mut writer = io::BufferedWriter[RetryWriter]::init(
        &mut backing,
        &mut bufferedStorage[..],
    );
    match writer.writeAll(&b"abcdef") {
        !ok => { _ = ok; },
        error! => { _ = error; return process::ExitCode(1)!; },
    }
    match writer.flush() {
        !ok => { _ = ok; return process::ExitCode(2)!; },
        RetryError::Injected! => {},
        RetryError::ShortWrite! => { return process::ExitCode(3)!; },
    }
    if writer.len() != 4usize
        or not writer.buffered().equals(&b"cdef")
        or not backing.written().equals(&b"ab")
    {
        return process::ExitCode(4)!;
    }
    match writer.flush() {
        !ok => { _ = ok; },
        error! => { _ = error; return process::ExitCode(5)!; },
    }
    if writer.len() != 0usize or not backing.written().equals(&b"abcdef") {
        return process::ExitCode(6)!;
    }

    let mut zero = ZeroWriter { attempts: 0 };
    let mut zeroStorage: [u8; 4] = [0; 4];
    let mut stalled = io::BufferedWriter[ZeroWriter]::init(&mut zero, &mut zeroStorage[..]);
    match stalled.writeAll(&b"xy") {
        !ok => { _ = ok; },
        error! => { _ = error; return process::ExitCode(7)!; },
    }
    match stalled.flush() {
        !ok => { _ = ok; return process::ExitCode(8)!; },
        RetryError::ShortWrite! => {},
        RetryError::Injected! => { return process::ExitCode(9)!; },
    }
    if stalled.len() != 2usize or not stalled.buffered().equals(&b"xy") or zero.attempts != 1usize {
        return process::ExitCode(10)!;
    }
    !()
}
"#,
    )
    .expect("write buffered writer recovery source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit --exe buffered writer recovery");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run buffered writer recovery executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_can_use_std_io_buffered_reader() {
    let root = temp_dir("emit_exe_can_use_std_io_buffered_reader");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut source = io::FixedBufferReader::init(&b"abcdefghij");
    let mut buffer_storage: [u8; 4] = [0; 4];
    let mut reader = io::BufferedReader[io::FixedBufferReader]::init(
        &mut source,
        &mut buffer_storage[..],
    );

    let mut first: [u8; 2] = [0; 2];
    let mut n: usize;
    match reader.read(&mut first[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(1)!; },
    }
    if n != 2 or first[0] != b'a' or first[1] != b'b' {
        return process::ExitCode(2)!;
    }
    if reader.len() != 2 {
        return process::ExitCode(3)!;
    }

    let mut second: [u8; 3] = [0; 3];
    match reader.read(&mut second[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(4)!; },
    }
    if n != 2 or second[0] != b'c' or second[1] != b'd' {
        return process::ExitCode(5)!;
    }
    if reader.len() != 0 {
        return process::ExitCode(6)!;
    }

    let mut third: [u8; 5] = [0; 5];
    match reader.read(&mut third[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(7)!; },
    }
    if n != 5 {
        return process::ExitCode(8)!;
    }
    if third[0] != b'e' or third[1] != b'f' or third[2] != b'g' or third[3] != b'h' or third[4] != b'i' {
        return process::ExitCode(9)!;
    }

    let mut fourth: [u8; 2] = [0; 2];
    match reader.read(&mut fourth[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(10)!; },
    }
    if n != 1 or fourth[0] != b'j' {
        return process::ExitCode(11)!;
    }

    match reader.read(&mut fourth[..]) {
        !value => { n = value; },
        error! => { return process::ExitCode(12)!; },
    }
    if n != 0 {
        return process::ExitCode(13)!;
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
fn emit_exe_std_io_read_exact_handles_partial_reads() {
    let root = temp_dir("emit_exe_std_io_read_exact_handles_partial_reads");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

struct PartialReader {
    inner: io::FixedBufferReader,
}

extend PartialReader {
    fun init(bytes: &[u8]) PartialReader {
        Self { inner: io::FixedBufferReader::init(bytes) }
    }
}

extend PartialReader : io::Reader {
    type Error = io::BufferError;

    fun endOfStream(&self) Error {
        io::BufferError::EndOfStream
    }

    fun read(&mut self, bytes: &mut [u8]) Error!usize {
        let mut count = bytes.len();
        if count > 2usize {
            count = 2usize;
        }
        self.inner.read(&mut bytes[0..count])
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let mut source = PartialReader::init(&b"abcdef");
    let mut bytes: [u8; 6] = [0; 6];
    match source.readExact(&mut bytes[..]) {
        !ok => { _ = ok; },
        error! => { return process::ExitCode(1)!; },
    }
    let expected: &[u8] = &b"abcdef";
    let mut index = 0usize;
    while index < expected.len() {
        if bytes[index] != expected[index] {
            return process::ExitCode(2)!;
        }
        index += 1usize;
    }

    let mut short = PartialReader::init(&b"xy");
    let mut too_many: [u8; 3] = [0; 3];
    match short.readExact(&mut too_many[..]) {
        !ok => { _ = ok;
                return process::ExitCode(3)!; },
        error! => { },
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
fn emit_exe_std_io_rejects_invalid_transfer_counts() {
    let root = temp_dir("emit_exe_std_io_rejects_invalid_transfer_counts");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::io;
using std::process;

enum TransferError {
    End,
    Short,
    InvalidRead,
    InvalidWrite,
}

struct BadReader {
    marker: bool,
}

extend BadReader : io::Reader {
    type Error = TransferError;

    fun endOfStream(&self) Error {
        TransferError::End
    }

    fun invalidRead(&self) Error {
        TransferError::InvalidRead
    }

    fun read(&mut self, bytes: &mut [u8]) Error!usize {
        !(bytes.len() + 1usize)
    }
}

struct BadWriter {
    marker: bool,
}

extend BadWriter : io::Writer {
    type Error = TransferError;

    fun shortWrite(&self) Error {
        TransferError::Short
    }

    fun invalidWrite(&self) Error {
        TransferError::InvalidWrite
    }

    fun write(&mut self, bytes: &[u8]) Error!usize {
        !(bytes.len() + 1usize)
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;

    let mut reader = BadReader { marker: false };
    let mut destination: [u8; 2] = [0; 2];
    match reader.readExact(&mut destination[..]) {
        !ok => { _ = ok; return process::ExitCode(1)!; },
        TransferError::InvalidRead! => {},
        error! => { _ = error; return process::ExitCode(10)!; },
    }

    let mut bufferedStorage: [u8; 4] = [0; 4];
    let mut bufferedReader = io::BufferedReader[BadReader]::init(
        &mut reader,
        &mut bufferedStorage[..],
    );
    match bufferedReader.read(&mut destination[..]) {
        !ok => { _ = ok; return process::ExitCode(2)!; },
        TransferError::InvalidRead! => {},
        error! => { _ = error; return process::ExitCode(11)!; },
    }
    if bufferedReader.len() != 0 {
        return process::ExitCode(3)!;
    }

    let mut limitedReader = io::LimitedReader[BadReader]::init(
        &mut reader,
        io::Limit::limited(2usize),
    );
    match limitedReader.read(&mut destination[..]) {
        !ok => { _ = ok; return process::ExitCode(4)!; },
        TransferError::InvalidRead! => {},
        error! => { _ = error; return process::ExitCode(12)!; },
    }
    match limitedReader.remaining() {
        ?remaining => {
            if remaining != 2usize {
                return process::ExitCode(5)!;
            }
        },
        null => {
            return process::ExitCode(6)!;
        },
    }

    let mut writer = BadWriter { marker: false };
    match writer.writeAll(&b"ab") {
        !ok => { _ = ok; return process::ExitCode(7)!; },
        TransferError::InvalidWrite! => {},
        error! => { _ = error; return process::ExitCode(13)!; },
    }

    let mut directBacking = BadWriter { marker: false };
    let mut directBuffer: [u8; 1] = [0];
    let mut direct = io::BufferedWriter[BadWriter]::init(
        &mut directBacking,
        &mut directBuffer[..],
    );
    match direct.write(&b"ab") {
        !ok => { _ = ok; return process::ExitCode(18)!; },
        TransferError::InvalidWrite! => {},
        error! => { _ = error; return process::ExitCode(19)!; },
    }

    let mut bufferedWriterStorage: [u8; 4] = [0; 4];
    let mut bufferedWriter = io::BufferedWriter[BadWriter]::init(
        &mut writer,
        &mut bufferedWriterStorage[..],
    );
    match bufferedWriter.writeAll(&b"ab") {
        !ok => { _ = ok; },
        error! => { _ = error; return process::ExitCode(15)!; },
    }
    match bufferedWriter.flush() {
        !ok => { _ = ok; return process::ExitCode(8)!; },
        TransferError::InvalidWrite! => {},
        error! => { _ = error; return process::ExitCode(17)!; },
    }
    if bufferedWriter.len() != 2usize {
        return process::ExitCode(9)!;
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
        .output_timeout_for_build("run nia emit --exe invalid transfer counts");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let status = Command::new(&exe).status_timeout("run invalid transfer count executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn emit_exe_std_io_read_to_end_grows_storage_geometrically() {
    let root = temp_dir("emit_exe_std_io_read_to_end_grows_storage_geometrically");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    // A one-megabyte input read 1000 bytes at a time. Growing by a fixed step
    // would take hundreds of allocations, each copying everything read so
    // far; doubling takes about log2(1 MiB / 4 KiB) = 8.
    std::fs::write(
        &main,
        r#"
using std::{collections, io, mem, process, test};

struct Pattern { remaining: usize }
extend Pattern : io::Reader {
    type Error = ();
    fun endOfStream(&self) () { () }
    fun invalidRead(&self) () { () }
    fun read(&mut self, bytes: &mut [u8]) ()!usize {
        let mut count = 1000usize;
        if count > bytes.len() { count = bytes.len(); }
        if count > self.remaining { count = self.remaining; }
        let mut index = 0usize;
        while index < count {
            bytes[index] = (self.remaining - index) as u8;
            index += 1;
        }
        self.remaining -= count;
        !count
    }
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let total = 1usize << 20;
    let mut page = mem::PageAllocator::init();
    let mut counting = test::FailingAllocator::init(&mut page);
    let allocator: &mut mem::Allocator = &mut counting;
    let mut output = collections::ArrayList[u8]::init();
    defer output.deinit(allocator).?;

    let mut reader: Pattern = .{ remaining: total };
    if io::readToEnd(&mut reader, allocator, usize::MAX, &mut output) is error! {
        _ = error;
        return process::ExitCode(1)!;
    }
    if output.len() != total {
        return process::ExitCode(2)!;
    }
    let bytes = output.asSlice();
    if bytes[0] != total as u8 or bytes[total - 1] != 1 {
        return process::ExitCode(3)!;
    }
    let growths = counting.allocationAttempts() + counting.resizeAttempts();
    if growths > 24 {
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
        .output_timeout_for_build("run nia emit --exe read to end growth");

    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted executable");
    assert_eq!(run.code(), Some(0));
}
