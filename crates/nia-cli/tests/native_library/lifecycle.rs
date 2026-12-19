// SPDX-License-Identifier: GPL-3.0-or-later
use super::{Command, CommandExt, TestWorkload, fs, support};
use nia_test_support::{acquire_test_resources, test_dir};

#[test]
fn activation_rolls_back_only_new_nodes_and_rejects_reentry() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("library-activation");
    let source = root.join("client.nia");
    fs::write(&source, include_str!("activation.nia")).unwrap();
    for profile in ["--debug", "--release"] {
        let exe = root.join(format!("client{profile}{}", std::env::consts::EXE_SUFFIX));
        let output = support::nia_command()
            .args(["emit", "--exe", profile])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output_timeout_in_session("compile activation transaction");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = Command::new(exe).output_timeout_for_runtime("run activation transaction");
        assert_eq!(run.status.code(), Some(0), "{profile}: {run:?}");
    }
}

#[test]
fn shared_diamond_rolls_back_then_reuses_a_pinned_leaf() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("activation-diamond");
    let index = |name: &str| root.join(name).join("interface.nialib");
    let mapping = |name: &str| format!("{name}={}", index(name).display());
    let publish_at = |dir: &std::path::Path, name: &str, body: &str, deps: &[&str], hooks: bool| {
        let source = root.join(format!("{name}.nia"));
        let selection = root.join(format!("{name}.toml"));
        let dest = dir.join(name);
        let (exports, lifecycle) = if hooks {
            ("'answer'", "[lifecycle]\ninit='start'\nshutdown='stop'\n")
        } else {
            ("'record','take','allow','observe'", "")
        };
        fs::write(&source, body).unwrap();
        fs::write(&selection,format!("publisher='example'\nname='{name}'\nseries='stable'\nlinkage='shared'\nexports=[{exports}]\n{lifecycle}")).unwrap();
        let mut cmd = support::nia_command();
        cmd.args(["emit", "--obj", "--release"]).arg(&source);
        for dep in deps {
            cmd.arg("-M").arg(mapping(dep));
        }
        let output = cmd
            .arg("--publish-library")
            .arg(&selection)
            .arg("--out-dir")
            .arg(&dest)
            .output_timeout_in_session("publish activation graph");
        assert!(output.status.success(), "{name}: {output:?}");
        fs::remove_file(source).unwrap();
        fs::remove_file(selection).unwrap();
        let image = super::copy_image_to_client(dir, &dest);
        dir.join(image.file_name().unwrap())
    };
    let publish = |name: &str, body: &str, deps: &[&str], hooks: bool| {
        publish_at(&root, name, body, deps, hooks)
    };
    let log = publish(
        "journal",
        r#"
static mut events: u64 = 0;
static mut allowed: bool = false;
static mut nextFailure: u64 = 2;
type Observer = &fun() bool;
static mut observeAddress: usize = 0;
pub fun observe(check: &fun() bool) () { observeAddress = check as usize; }
pub fun record(n: u64) bool {
    events = events * 10 + n;
    if n == nextFailure and n < 4 { nextFailure += 1; return false; }
    if n == 4 {
        let check = (&observeAddress as &Observer).*;
        if not check() { events = 999; }
        return allowed;
    }
    true
}
pub fun take() u64 { let result = events; events = 0; result }
pub fun allow() () { allowed = true; }
"#,
        &[],
        false,
    );
    let leaf = publish(
        "leaf",
        r#"
using journal;
pub fun start() bool { _ = journal::record(1); true }
pub fun stop() () { _ = journal::record(5); }
pub fun answer() i32 { 21 }
"#,
        &["journal"],
        true,
    );
    for (name, start, stop) in [("left", 2, 6), ("right", 3, 7)] {
        publish(
            name,
            &format!(
                r#"
using journal;
using leaf;
pub fun start() bool {{ journal::record({start}) and leaf::answer() == 21 }}
pub fun stop() () {{ _ = journal::record({stop}); }}
pub fun answer() i32 {{ leaf::answer() }}
"#
            ),
            &["journal", "leaf"],
            true,
        );
    }
    let tree = publish(
        "tree",
        r#"
using journal;
using left;
using right;
pub fun start() bool { journal::record(4) }
pub fun stop() () { _ = journal::record(8); }
pub fun answer() i32 { left::answer() + right::answer() }
"#,
        &["right", "left", "journal"],
        true,
    );
    let source = root.join("client.nia");
    let identity = |name| super::PublishedIndex::read(&index(name)).identity();
    let program = include_str!("diamond.nia")
        .replace("LEFT_IDENTITY", &identity("left"))
        .replace("RIGHT_IDENTITY", &identity("right"))
        .replace("TREE_IDENTITY", &identity("tree"));
    fs::write(&source, program).unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = support::nia_command();
    cmd.args(["emit", "--exe"]).arg(&source).arg("-o").arg(&exe);
    for name in ["journal", "leaf", "tree"] {
        cmd.arg("--plugin").arg(mapping(name));
    }
    let output = cmd.output_timeout_in_session("compile activation graph client");
    assert!(output.status.success(), "{output:?}");
    let mut client = Command::new(&exe);
    // The last sibling is incompatible after successful checks of the
    // journal, left branch and shared leaf. Even the first hook must wait.
    let skew = root.join("skew");
    fs::create_dir(&skew).unwrap();
    for name in ["tree", "left", "leaf"] {
        super::copy_image_to_client(&skew, &root.join(name));
    }
    publish_at(
        &skew,
        "right",
        "pub fun start() bool { std::builtin::trap(); false } pub fun stop() () {} pub fun answer() u32 { 21 }",
        &[],
        true,
    );
    client
        .arg(log)
        .arg(leaf)
        .arg(&tree)
        .arg(skew.join(tree.file_name().unwrap()));
    #[cfg(any(all(windows, target_arch = "x86_64"), unix))]
    {
        let symbol = super::PublishedIndex::read(&index("tree")).symbol();
        for (id, address, length) in [
            ("foreign", "(uintptr_t)request", "capacity"),
            ("short", "(uintptr_t)&answer", "capacity - 1"),
            ("zero", "0", "capacity"),
        ] {
            let dir = root.join(id);
            fs::create_dir(&dir).unwrap();
            let body = format!(
                r#"
    if (read_little(request + 12, 4) == 3 && capacity == sizeof(uintptr_t)) {{
        write_little(response, capacity, {address});
        *written = {length};
        return 0;
    }}
    {}"#,
                super::plugin::query_reply("(uintptr_t)&answer")
            );
            client.arg(super::plugin::build_query_probe_image(
                &dir, &symbol, "", &body,
            ));
        }
    }
    // A replacement with the same exported signature cannot silently drop
    // the transaction captured by this existing client.
    let alternative = root.join("alternative");
    fs::create_dir(&alternative).unwrap();
    let plain = super::shared::publish_for(
        &alternative,
        "tree",
        "pub fun answer() i32 { 42 }",
        None,
        "shared",
        None,
    );
    client.arg(super::shared_image(&plain));
    let run = client.output_timeout_for_runtime("run activation graph");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    let original = fs::read(&exe).unwrap();
    let changed = support::nia_command()
        .args(["emit", "--exe"])
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .arg("--plugin")
        .arg(mapping("journal"))
        .arg("--plugin")
        .arg(mapping("leaf"))
        .arg("--plugin")
        .arg(format!("tree={}", plain.join("interface.nialib").display()))
        .output_timeout_in_session("check historical activation policy");
    assert!(
        !changed.status.success()
            && String::from_utf8_lossy(&changed.stderr).contains("activation requirement changed"),
        "{changed:?}"
    );
    assert_eq!(original, fs::read(&exe).unwrap());
}

#[test]
fn linked_activation_crosses_an_archive_without_running_during_validation() {
    let _resources = acquire_test_resources(TestWorkload::Build);
    let root = test_dir("linked-activation");
    let counter = super::shared::publish_for(
        &root,
        "counter",
        "static mut calls: i32 = 0; pub fun answer() i32 { calls += 1; calls }",
        None,
        "shared",
        None,
    );
    let source = root.join("active.nia");
    let selection = root.join("active.toml");
    let active = root.join("active");
    let map = |name: &str| {
        format!(
            "{name}={}",
            root.join(name).join("interface.nialib").display()
        )
    };
    fs::write(
        &source,
        r#"
using counter;
static mut first: i32 = 0;
pub fun start() bool { first = counter::answer(); true }
pub fun stop() () { first = 0; }
pub fun answer() i32 { first }
"#,
    )
    .unwrap();
    fs::write(&selection,"publisher='example'\nname='active'\nseries='stable'\nlinkage='static'\nexports=['answer']\n[lifecycle]\ninit='start'\nshutdown='stop'\n").unwrap();
    let output = support::nia_command()
        .args(["emit", "--obj"])
        .arg(&source)
        .arg("-M")
        .arg(map("counter"))
        .arg("--publish-library")
        .arg(&selection)
        .arg("--out-dir")
        .arg(&active)
        .output_timeout_in_session("publish archive with hooks");
    assert!(output.status.success(), "{output:?}");
    fs::remove_file(source).unwrap();
    fs::remove_file(selection).unwrap();
    let outer = super::shared::publish_for(
        &root,
        "outer",
        "using active; pub fun answer() i32 { active::answer() }",
        Some(&active),
        "shared",
        None,
    );
    for name in ["active", "outer"] {
        assert!(
            super::PublishedIndex::read(&root.join(name).join("interface.nialib"))
                .execution
                .activation
        );
    }
    super::copy_image_to_client(&root, &outer);
    super::copy_image_to_client(&root, &counter);
    let source = root.join("client.nia");
    fs::write(
        &source,
        r#"
using outer;
using counter;
using std::process;
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if not outer::isCompatible() or counter::answer() != 1 { return process::ExitCode(1)!; }
    if outer::answer() != 2 or outer::answer() != 2 { return process::ExitCode(2)!; }
    if not outer::isCompatible() or counter::answer() != 3 { return process::ExitCode(3)!; }
    process::ExitCode(0)!
}"#,
    )
    .unwrap();
    let exe = root.join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let output = support::nia_command()
        .args(["emit", "--exe", "--release"])
        .arg(&source)
        .arg("-M")
        .arg(map("outer"))
        .arg("-M")
        .arg(map("counter"))
        .arg("-o")
        .arg(&exe)
        .output_timeout_in_session("compile linked activation client");
    assert!(output.status.success(), "{output:?}");
    let run = Command::new(exe).output_timeout_for_runtime("run linked activation client");
    assert_eq!(run.status.code(), Some(0), "{run:?}");
}
