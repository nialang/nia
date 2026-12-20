// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Command, CommandExt, TestWorkload, fs, support};

#[test]
fn payload_enum_exports_bind_and_run_without_provider_source() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("native-library-enum-source-free");
    fs::create_dir_all(&root).unwrap();
    let provider = root.join("provider.nia");
    let selection = root.join("exports.toml");
    let distribution = root.join("dist");
    fs::write(
        &provider,
        r#"
pub enum Event: i16 {
    Empty = -4,
    Pair(u8, i32),
    Named { flag: bool, count: u32 } = 12,
    Last,
}

pub enum Wide: u64 { Zero = 0, Last = 18446744073709551615, }
pub fun keep_wide(value: Wide) Wide { value }
pub fun keep_event(value: Event) Event { value }
"#,
    )
    .unwrap();
    fs::write(
        &selection,
        r#"publisher = "example"
name = "events"
series = "stable"
linkage = "static"
exports = ["keep_event", "keep_wide"]
"#,
    )
    .unwrap();
    let published = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&provider)
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(&distribution)
        .output_timeout_in_session("publish payload enum library");
    assert!(
        published.status.success(),
        "{}",
        String::from_utf8_lossy(&published.stderr)
    );
    fs::remove_file(&provider).unwrap();
    fs::remove_file(&selection).unwrap();

    let client = root.join("client.nia");
    fs::write(
        &client,
        r#"
using std::process;

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let tuple = events::keep_event(.Pair(7u8, 35i32));
    let tuple_ok = match tuple {
        events::Event::Pair(left, right) => left == 7u8 and right == 35i32,
        _ => false,
    };
    let named = events::keep_event(.Named { flag: true, count: 13u32 });
    let named_ok = match named {
        events::Event::Named { flag, count } => flag and count == 13u32,
        _ => false,
    };
    let wide_ok = match events::keep_wide(.Last) {
        events::Wide::Last => true,
        _ => false,
    };
    if tuple_ok and named_ok and wide_ok {
        process::ExitCode(0)!
    } else {
        process::ExitCode(3)!
    }
}
"#,
    )
    .unwrap();
    let executable = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let imported = format!("events={}", distribution.join("interface.nialib").display());
    let emitted = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&client)
        .args(["-M", &imported, "-o"])
        .arg(&executable)
        .output_timeout_in_session("build source-free payload enum client");
    assert!(
        emitted.status.success(),
        "{}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    assert!(!provider.exists(), "provider source must stay absent");

    let output = Command::new(executable).output_timeout_for_runtime("run enum client");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}
