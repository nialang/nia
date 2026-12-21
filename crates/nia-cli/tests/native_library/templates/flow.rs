// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

#[test]
fn branches_select_only_one_result() {
    compare_source_and_interface(
        "['choose','read']",
        r#"
pub fun choose[T](flag:bool,x:T,y:T) T { if flag { x } else { y } }
pub fun read[T](a:bool,b:bool,xs:[T;2],i:usize) T where T:Sized {
    if a { xs[0] } else if b { xs[1] } else { xs[i] }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let x = data::choose[i32](true,1,0) + data::choose[i32](false,0,2);
    let a = data::read[i32](true,false,[3,4],9);
    let b = data::read[i32](false,true,[4,5],9);
    let c = data::read[i32](false,false,[31,6],0);
    process::ExitCode(x+a+b+c)!
}
"#,
    );
}

#[test]
fn branch_blocks_keep_lexical_bindings_across_match_arms() {
    compare_source_and_interface(
        "['read']",
        r#"
pub enum Pick[T] { Skip, Use(T) }
fun save[T](value:T) T { let result:T = value; return result; }
pub fun read[T](x:Pick[T],flag:bool,y:T) T {
    let original = y;
    let answer = match x {
        .Use(value) => {
            let chosen = if flag { let tmp = save[T](value); tmp } else { let tmp = original; tmp };
            chosen
        },
        _ => { let tmp = original; tmp },
    };
    if flag { match x { .Use(_) => answer, _ => original, } } else { answer }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[i32](.Use(30),true,0);
    let b = data::read[i32](.Use(0),false,7);
    let c = data::read[i32](.Skip,true,5);
    process::ExitCode(a+b+c)!
}
"#,
    );
}

#[test]
fn trait_default_can_bind_receiver_and_branch() {
    compare_source_and_interface(
        "['read']",
        r#"
pub trait Pick {
    fun choose(self,flag:bool,other:Self) Self {
        let first = self;
        if flag { first } else { other }
    }
}
extend i32 : Pick {}
pub fun read[T](x:T,y:T) T where T:Pick { x.choose(true,y) }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[i32](42,0))!
}
"#,
    );
}

#[test]
fn changing_only_a_branch_invalidates_the_client() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-branch-edit");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::choose[i32](true,42,37))!
}
"#,
    )
    .unwrap();
    let index = root.join("interface.nialib");
    let cache = root.join("cache");
    for (dir, selected, expected) in [("before", "x", 42), ("after", "y", 37)] {
        success(publish(
            &root,
            dir,
            &format!(
                "pub fun choose[T](flag:bool,x:T,y:T) T {{ if flag {{ {selected} }} else {{ y }} }}"
            ),
            "linkage='interface'\ntemplates=['choose']",
        ));
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("clean-branch"),
            Some(expected),
            false,
        );
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
    }
}

#[test]
fn generated_locals_do_not_capture_selected_function_names() {
    compare_source_and_interface(
        "['arg0','arg1','read']",
        r#"
pub fun arg0[T](x:T) T { x }
pub fun arg1[T](x:T) T { x }
pub fun read[T](x:T) T {
    let saved = arg0[T](x);
    arg1[T](saved)
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[i32](42))!
}
"#,
    );
}

#[test]
fn unsupported_returns_in_branches_never_publish_an_index() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-early-return");
    let out = publish(
        &root,
        "dist",
        "pub fun read[T](flag:bool,x:T,y:T) T { if flag { return x; } else { y } }",
        "linkage='interface'\ntemplates=['read']",
    );
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && log.contains("block result"),
        "{log}"
    );
    assert!(!root.join("dist").exists());
}
