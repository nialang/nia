// SPDX-License-Identifier: GPL-3.0-or-later
use std::process::Command;

use crate::support;

use nia_test_support::{CommandExt, CommandStatusExt, test_dir as temp_dir};

// Each failing check returns its own exit code, so a failure names the case.
#[test]
fn emit_exe_std_ascii_classifies_bytes_and_chars_alike() {
    let root = temp_dir("emit_exe_std_ascii_classifies_bytes_and_chars_alike");
    let main = root.join("main.nia");
    let exe = root.join(format!("main{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &main,
        r#"
using std::ascii;
using std::process;
using std::slice;

// Every ASCII code point, checked on the byte and on the scalar: both
// receivers must agree on each class.
fun classesAgree() bool {
    let mut code: u32 = 0;
    while code < 128 {
        let byte = code as u8;
        let ch = match std::builtin::charFromU32(code) {
            ?ch => ch,
            null => return false,
        };
        if byte.isAsciiDigit() != ch.isAsciiDigit()
            or byte.isAsciiAlphabetic() != ch.isAsciiAlphabetic()
            or byte.isAsciiWhitespace() != ch.isAsciiWhitespace()
            or byte.isAsciiPunctuation() != ch.isAsciiPunctuation()
            or byte.isAsciiControl() != ch.isAsciiControl()
            or byte.isAsciiGraphic() != ch.isAsciiGraphic()
            or byte.toAsciiUppercase() as u32 != ch.toAsciiUppercase() as u32
        {
            return false;
        }
        // Every code point is in exactly one of control, space, or graphic.
        let classes = (if byte.isAsciiControl() { 1 } else { 0 })
            + (if byte == b' ' { 1 } else { 0 })
            + (if byte.isAsciiGraphic() { 1 } else { 0 });
        if classes != 1 {
            return false;
        }
        code += 1;
    }
    true
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if not classesAgree() {
        return process::ExitCode(1)!;
    }
    if not b'7'.isAsciiDigit() or b'a'.isAsciiDigit() or not 'f'.isAsciiHexDigit() {
        return process::ExitCode(2)!;
    }
    // Bytes above 0x7f and non-ASCII scalars belong to no class.
    if 0xe9u8.isAsciiAlphabetic() or 0xa0u8.isAsciiWhitespace() or 'é'.isAscii() {
        return process::ExitCode(3)!;
    }
    if 'é'.toAsciiUppercase() != 'é' or 'q'.toAsciiUppercase() != 'Q' {
        return process::ExitCode(4)!;
    }
    // Vertical tab is not whitespace; form feed is.
    if b'\x0b'.isAsciiWhitespace() or not b'\x0c'.isAsciiWhitespace() {
        return process::ExitCode(5)!;
    }
    if 'z'.asciiDigitValue(36) != ?35 or 'Z'.asciiDigitValue(36) != ?35 {
        return process::ExitCode(6)!;
    }
    if '8'.asciiDigitValue(8) != null or '7'.asciiDigitValue(8) != ?7 {
        return process::ExitCode(7)!;
    }
    // A radix outside 2..=36 has no digits.
    if '0'.asciiDigitValue(1) != null or '0'.asciiDigitValue(37) != null {
        return process::ExitCode(8)!;
    }
    if not b"Content-Type".equalsIgnoreAsciiCase(b"content-TYPE")
        or "ab".equalsIgnoreAsciiCase("abc")
    {
        return process::ExitCode(9)!;
    }
    if not "\t key \r\n".trimAscii().equals("key") or not " \n".trimAscii().isAscii() {
        return process::ExitCode(10)!;
    }
    !()
}
"#,
    )
    .expect("write ascii source");

    let output = support::nia_command()
        .arg("emit")
        .arg("--exe")
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output_timeout_for_build("run nia emit -- ascii");
    assert!(
        output.status.success(),
        "stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new(&exe).status_timeout("run emitted ascii executable");
    assert_eq!(run.code(), Some(0));
}
