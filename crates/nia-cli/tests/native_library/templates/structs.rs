// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

#[test]
fn nominal_fields_survive_source_removal() {
    compare_source_and_interface(
        "['first']",
        r#"
pub struct Pair[T,N:usize] { values:[T;N] }
pub fun first[T,N:usize](p:Pair[T,N]) T where T:Sized { p.values[0] }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let p = data::Pair[i32,2] { values:[42,7] };
    process::ExitCode(data::first[i32,2](p))!
}
"#,
    );
}

#[test]
fn nominal_construction_substitutes_nested_aliases_and_private_calls() {
    compare_source_and_interface(
        "['wrap','read']",
        r#"
pub struct Packet[N:usize,T] { items:[T;N], tag:i32 }
type Alias[T] = Packet[2,T];
pub struct Envelope[T] { payload:Alias[T] }
fun inner[T](xs:[T;2], tag:i32) Alias[T] { Packet[2,T] { tag:tag, items:xs } }
pub fun wrap[T](xs:[T;2], tag:i32) Envelope[T] { Envelope[T] { payload:inner[T](xs,tag) } }
pub fun read[T](x:Envelope[T]) T where T:Sized { x.payload.items[1] }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let p = data::wrap[i32]([3,37],5);
    process::ExitCode(data::read[i32](p) + p.payload.tag)!
}
"#,
    );
}

#[test]
fn nominal_dependencies_reject_private_and_conflicting_declarations() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-struct-rejection");
    for module in ["left", "right"] {
        fs::write(
            root.join(format!("{module}.nia")),
            "pub struct Pair[T] { value:T }",
        )
        .unwrap();
    }
    for (source, reason) in [
        (
            "struct Hidden[T] { value:T } fun inner[T](x:Hidden[T]) T { x.value } pub fun read[T](x:T) T { inner[T](Hidden[T] { value:x }) }",
            "public top-level",
        ),
        (
            "module left; module right; pub fun read[T](x:left::Pair[T],y:right::Pair[T]) (T,T) { (x.value,y.value) }",
            "conflicting template type Pair",
        ),
    ] {
        let out = publish(
            &root,
            "dist",
            source,
            "linkage='interface'\ntemplates=['read']",
        );
        let log = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && log.contains(reason), "{log}");
        assert!(!root.join("dist").exists());
    }
}

#[test]
fn nominal_dependency_reachable_only_from_a_trait_implementation() {
    compare_source_and_interface(
        "['read']",
        r#"
pub struct Value[T] { inner:T }
pub trait Get[T] { fun get(self) T; }
extend[T] Value[T] : Get[T] { fun get(self) T { self.inner } }
pub fun read[X,T](x:X) T where X:Get[T] { x.get() }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let p = data::Value[i32] { inner:42 };
    process::ExitCode(data::read[data::Value[i32],i32](p))!
}
"#,
    );
}

#[test]
fn nominal_layout_only_edit_invalidates_the_client() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-struct-layout");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::width[u8]() as i32)!
}
"#,
    )
    .unwrap();
    let index = root.join("interface.nialib");
    let cache = root.join("cache");
    for (dir, expected) in [("before", 42), ("after", 37)] {
        let dependency = root.join("dep.nia");
        fs::write(
            &dependency,
            format!(
                "pub struct Block[T] {{ head:T, bytes:[u8;{}] }}",
                expected - 1
            ),
        )
        .unwrap();
        success(publish(
            &root,
            dir,
            "module dep; pub fun width[T]() usize where T:Sized, dep::Block[T]:Sized { std::builtin::size[dep::Block[T]]() }",
            "linkage='interface'\ntemplates=['width']",
        ));
        fs::remove_file(dependency).unwrap();
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("clean-struct-layout"),
            Some(expected),
            false,
        );
    }
}

#[test]
fn nominal_arguments_preserve_client_associated_constants() {
    compare_source_and_interface(
        "['first']",
        r#"
pub trait Count { const N:usize; }
pub struct Packet[N:usize,T] { items:[T;N] }
pub fun first[X,T](value:Packet[[X as Count]::N,T]) T where X:Count,T:Sized { value.items[0] }
"#,
        r#"using data;
using std::process;
struct Two {}
extend Two : data::Count { const N:usize = 2usize; }
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let value = data::Packet[2,i32] { items:[42,7] };
    process::ExitCode(data::first[Two,i32](value))!
}
"#,
    );
}

#[test]
fn nominal_predicates_reach_impl_helpers_and_nested_fields() {
    compare_source_and_interface(
        "['read']",
        r#"
pub trait Allowed { fun bonus(self) i32; }
fun answer() i32 { 42 }
extend i32 : Allowed { fun bonus(self) i32 { answer() } }
pub struct Item[T] where T:Allowed { value:T }
pub struct Wrapper { item:Item[i32] }
pub fun read[X](value:Wrapper, key:X) i32 { value.item.value }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let value = data::Wrapper { item:data::Item[i32] { value:42 } };
    process::ExitCode(data::read[i32](value, 0))!
}
"#,
    );
}

#[test]
fn generated_binders_do_not_reserve_public_type_names() {
    compare_source_and_interface(
        "['read']",
        r#"
pub struct G0[T] { value:T }
pub fun read[T](p:G0[T]) T { p.value }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[i32](data::G0[i32] { value:42 }))!
}
"#,
    );
}
