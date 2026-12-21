// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

const PACKET: &str = r#"
pub struct Cell[T] { value:T }
pub enum Packet[N:usize,T]:i16 { Empty = -7, Single(Cell[T]), Batch { xs:[T;N], key:i32 } = 300 }
type Pair[T] = Packet[2,T];
pub fun empty[T]() Pair[T] { .Empty }
pub fun single[T](x:T) Pair[T] { .Single(Cell[T] { value:x }) }
pub fun batch[T](xs:[T;2],key:i32) Pair[T] { .Batch { key:key, xs:xs } }
"#;

#[test]
fn constructors_preserve_all_payloads_and_explicit_tags() {
    compare_source_and_interface(
        "['empty','single','batch']",
        PACKET,
        r#"using data;
using std::process;
fun score(p:data::Packet[2,i32]) i32 {
    match p {
        .Empty => p as i32,
        .Single(cell) => cell.value,
        .Batch { xs, key } => xs[1] + key,
    }
}
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let batch = data::batch[i32]([2,37],5);
    process::ExitCode(score(data::empty[i32]()) + score(data::single[i32](7)) + score(batch) + (batch as i32) - 300)!
}
"#,
    );
}

#[test]
fn template_match_reads_payloads_and_parameters() {
    let provider = format!(
        "{PACKET}{}",
        r#"
pub fun read[T](p:Packet[2,T],fallback:T) T where T:Sized {
    match p {
        .Empty => fallback,
        .Single(cell) => cell.value,
        .Batch { key:_, xs } => xs[1],
    }
}
"#
    );
    compare_source_and_interface(
        "['read']",
        &provider,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[i32](.Empty, 2);
    let b = data::read[i32](.Single(data::Cell[i32] { value:3 }), 0);
    let c = data::read[i32](.Batch { xs:[1,37], key:5 }, 0);
    process::ExitCode(a+b+c)!
}
"#,
    );
}

#[test]
fn nested_match_keeps_outer_bindings_and_lazy_fallback() {
    compare_source_and_interface(
        "['read']",
        r#"
pub enum Pick[T] { Skip, Use(T) }
pub fun read[T](x:Pick[T],y:Pick[T],fallback:[T;1],i:usize) T where T:Sized {
    match x {
        .Use(outer) => match y { .Use(inner) => inner, _ => outer, },
        _ => fallback[i],
    }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[i32](.Use(31),.Skip,[0],9) + data::read[i32](.Use(0),.Use(9),[0],9) + data::read[i32](.Skip,.Skip,[2],0))!
}
"#,
    );
}

#[test]
fn unsupported_enum_dependencies_never_publish_an_index() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-enum-rejection");
    for (provider, expected) in [
        (
            "enum Private { A } pub fun read[T](x:T) Private { .A }",
            "public top-level",
        ),
        (
            "pub enum Open:u8 { A, _ } pub fun read[T](x:T) Open { .A }",
            "open enums",
        ),
        (
            "pub enum Event { A, B } pub fun read[T](x:Event,y:T) T { match x { .A, .B => y, } }",
            "one pattern",
        ),
    ] {
        let out = publish(
            &root,
            "dist",
            provider,
            "linkage='interface'\ntemplates=['read']",
        );
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && log.contains(expected), "{log}");
        assert!(!root.join("dist").exists());
    }
}

#[test]
fn discriminant_only_edit_invalidates_client_code() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-enum-edit");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::tag[i32](data::make[i32](3)))!
}
"#,
    )
    .unwrap();
    let index = root.join("interface.nialib");
    let cache = root.join("cache");
    for (dir, expected) in [("before", 42), ("after", 37)] {
        success(publish(
            &root,
            dir,
            &format!(
                "pub enum Code[T]:i16 {{ Empty, Value(T) = {expected} }} pub fun make[T](x:T) Code[T] {{ .Value(x) }} pub fun tag[T](x:Code[T]) i32 {{ x as i32 }}"
            ),
            "linkage='interface'\ntemplates=['make','tag']",
        ));
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("clean-enum-tag"),
            Some(expected),
            false,
        );
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
    }
}
