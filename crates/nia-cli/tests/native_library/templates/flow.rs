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
fn bounds_guards_short_circuit_before_indexing() {
    compare_source_and_interface(
        "['guard']",
        r#"
pub fun guard[N:usize,T](xs:[T;N],i:usize,fallback:T,enabled:bool) T where T:Sized + Eq[T] {
    let valid = i < N and xs[i] != fallback;
    if not enabled or not valid { fallback } else { xs[i] }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::guard[2,i32]([0,30],1,0,true);
    let b = data::guard[2,i32]([0,5],2,7,true);
    let c = data::guard[1,i32]([9],0,5,false);
    process::ExitCode(a+b+c)!
}
"#,
    );
}

#[test]
fn client_comparison_impls_supply_the_branch_condition() {
    compare_source_and_interface(
        "['select']",
        r#"
pub fun select[T,U](x:T,y:U,a:i32,b:i32) i32 where T:Ord[U] + Eq[U],U:Sized {
    if x == y { a } else if x >= y { b } else { 0 }
}
"#,
        r#"using data;
using std::process;
struct Key { n:i32 }
extend Key : Eq[i32] {
    fun eq(self,rhs:i32) bool { self.n == rhs }
    fun ne(self,rhs:i32) bool { self.n != rhs }
}
extend Key : Ord[i32] {
    fun lt(self,rhs:i32) bool { self.n < rhs }
    fun le(self,rhs:i32) bool { self.n <= rhs }
    fun gt(self,rhs:i32) bool { self.n > rhs }
    fun ge(self,rhs:i32) bool { self.n >= rhs }
}
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::select[Key,i32](Key { n:3 },3,35,0);
    let b = data::select[Key,i32](Key { n:5 },3,0,7);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn comparison_operators_preserve_order_and_lazy_disjunction() {
    compare_source_and_interface(
        "['check']",
        r#"
pub fun check[T](x:T,y:T,xs:[bool;1],i:usize) bool where T:Ord[T] {
    (x > y and y <= x) or xs[i]
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let ok = data::check[i32](7,3,[false],9) and data::check[i32](3,7,[true],0);
    if ok { process::ExitCode(42)! } else { process::ExitCode(0)! }
}
"#,
    );
}

#[test]
fn conditions_can_use_fieldless_enums_and_client_constants() {
    compare_source_and_interface(
        "['read']",
        r#"
pub enum Mode:i16 { Skip = -1, Read = 7 }
pub trait Config { const ENABLED:bool; }
pub fun read[C,T](mode:Mode,x:T,y:T) T where C:Config {
    if [C as Config]::ENABLED and mode == .Read { x } else { y }
}
"#,
        r#"using data;
using std::process;
struct On {}
struct Off {}
extend On : data::Config { const ENABLED:bool = true; }
extend Off : data::Config { const ENABLED:bool = false; }
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::read[On,i32](.Read,30,0);
    let b = data::read[On,i32](.Skip,0,5);
    let c = data::read[Off,i32](.Read,0,7);
    process::ExitCode(a+b+c)!
}
"#,
    );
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
fn unsupported_deferred_dependencies_never_publish_an_index() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-deferred-exit");
    let out = publish(
        &root,
        "dist",
        "pub fun read[T](flag:bool,x:T,y:T) T { defer { if flag { for i in { 0..1 } { _ = i; } } }; y }",
        "linkage='interface'\ntemplates=['read']",
    );
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && log.contains("iterator loop in templates"),
        "{log}"
    );
    assert!(!root.join("dist").exists());
}
