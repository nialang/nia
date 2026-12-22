// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

#[test]
fn while_rechecks_guards_and_recreates_locals() {
    compare_source_and_interface(
        "['last']",
        r#"
pub fun last[T,N:usize](xs:[T;N],stop:T,fallback:T) T where T:Sized + Eq[T] {
    let mut i:usize=0;
    let mut result=fallback;
    while i<N and xs[i]!=stop {
        let current=xs[i];
        i+=1;
        result=current;
    }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a=data::last[i32,2]([0,9],0,5);
    let b=data::last[i32,3]([4,0,9],0,1);
    let c=data::last[i32,2]([1,33],0,1);
    process::ExitCode(a+b+c)!
}
"#,
    );
}

#[test]
fn nested_jumps_target_the_nearest_loop() {
    compare_source_and_interface(
        "['sum']",
        r#"
pub fun sum[T](xs:[T;4],initial:T) T where T:Sized + Add[T,Output=T] {
    let mut value=initial;
    let mut i:usize=0;
    while i<4 {
        let x=xs[i];
        i+=1;
        if i==2 { continue; }
        let mut j:usize=0;
        loop {
            j+=1;
            if j==1 { continue; }
            if j==4 { break; }
            value+=x;
        }
        if i==3 { break; }
    }
    value
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::sum[i32]([3,99,17,1],2))!
}
"#,
    );
}

#[test]
fn match_jumps_coexist_with_payload_values_and_early_returns() {
    compare_source_and_interface(
        "['find']",
        r#"
pub enum Step[T] { Skip, Stop, Take(T) }
pub fun find[T](xs:[Step[T];3],fallback:T) T where T:Sized {
    let mut i:usize=0;
    while i<3 {
        let step=xs[i];
        i+=1;
        let value=match step { .Skip => continue, .Stop => break, .Take(x) => x, };
        return value;
    }
    fallback
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a=data::find[i32]([.Skip,.Take(37),.Stop],0);
    let b=data::find[i32]([.Stop,.Take(8),.Skip],5);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn early_returns_leave_the_current_method_only() {
    compare_source_and_interface(
        "['read']",
        r#"
pub trait Pick {
    fun pick[T](&self,x:T,y:T,b:bool) T { if b { return x; } else { return y; } }
}
extend i32 : Pick {}
pub fun read[R,T](r:R,x:T,y:T,b:bool) T where R:Pick {
    let selected=r.pick[T](x,y,b);
    if b { return selected; } else { selected }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[i32,i32](0,37,1,true)+data::read[i32,i32](0,1,5,false))!
}
"#,
    );
}

#[test]
fn condition_effects_run_before_each_iteration_and_on_exit() {
    compare_source_and_interface(
        "['count']",
        r#"
pub fun count[T](x:T) (T,i32) {
    let mut checks:i32=0;
    let mut total:i32=0;
    while { checks+=1; checks<4 } {
        total+=checks;
    }
    (x,total+checks)
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let pair=data::count[i32](32);
    process::ExitCode(pair.0+pair.1)!
}
"#,
    );
}

#[test]
fn editing_only_the_loop_guard_invalidates_cached_clients() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-loop-edit");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::last[i32]([37,42]))!
}
"#,
    )
    .unwrap();
    let index = root.join("interface.nialib");
    let cache = root.join("cache");
    for (dir, limit, expected) in [("before", 2, 42), ("after", 1, 37)] {
        success(publish(
            &root,
            dir,
            &format!(
                "pub fun last[T](xs:[T;2]) T where T:Sized {{ let mut i:usize=0; let mut x=xs[0]; while i<{limit} {{ x=xs[i]; i+=1; }} x }}"
            ),
            "linkage='interface'\ntemplates=['last']",
        ));
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("loop-clean"),
            Some(expected),
            false,
        );
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
    }
}

#[test]
fn return_from_loop_without_break_supplies_the_function_result() {
    compare_source_and_interface(
        "['first']",
        r#"
pub fun first[T](items:[T;2],skip:bool) T where T:Sized {
    let mut i:usize=0;
    loop {
        if skip and i==0 { i+=1; continue; }
        return items[i];
    }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a = data::first[i32]([37,0],false);
    let b = data::first[i32]([0,5],true);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn override_can_return_unit_without_skipping_the_callers_loop() {
    compare_source_and_interface(
        "['apply']",
        r#"
pub struct Cell { n:i32 }
pub trait Step { fun step(&mut self,i:usize) (); }
extend Cell : Step {
    fun step(&mut self,i:usize) () {
        if i==1 { return; }
        self.n+=5;
    }
}
pub fun apply[T](x:T) T where T:Step {
    let mut result=x;
    let mut i:usize=0;
    while i<3 {
        result.step(i);
        i+=1;
    }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::apply[data::Cell](data::Cell { n:32 }).n)!
}
"#,
    );
}

#[test]
fn all_match_arms_can_return_from_a_private_helper() {
    compare_source_and_interface(
        "['read']",
        r#"
pub enum Pick[T] { Empty, Use(T) }
fun choose[T](x:Pick[T],fallback:T) T {
    match x { .Empty => return fallback, .Use(v) => return v, }
}
pub fun read[T](x:Pick[T],y:T) T { choose[T](x,y) }
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::read[i32](.Use(37),0)+data::read[i32](.Empty,5))!
}
"#,
    );
}

#[test]
fn jumps_in_nested_guards_still_target_the_enclosing_loop() {
    compare_source_and_interface(
        "['select']",
        r#"
pub fun select[T](xs:[T;3],fallback:T) T where T:Sized {
    let mut i:usize=0;
    let mut chosen=fallback;
    loop {
        i+=1;
        while { if i==1 { continue; } if i==3 { break; } true } {
            chosen=xs[i-1];
            break;
        }
    }
    chosen
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::select[i32]([1,42,3],0))!
}
"#,
    );
}
