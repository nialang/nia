// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

#[test]
fn cleanup_reads_exit_values_and_keeps_the_original_binding() {
    compare_source_and_interface(
        "['apply']",
        r#"
pub fun apply[T](x:T,y:T,z:T) T where T:Add[T,Output=T] + Mul[T,Output=T] {
    let mut total=x;
    {
        let amount=y;
        defer total+=amount;
        let amount=z;
        defer { total*=amount; };
        total+=x;
    }
    total
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::apply[i32](4,2,5))!
}
"#,
    );
}

#[test]
fn each_iteration_registers_cleanup_only_after_reaching_it() {
    compare_source_and_interface(
        "['run']",
        r#"
pub fun run[T](items:[T;4],initial:T) T where T:Sized + Add[T,Output=T] {
    let mut sum=initial;
    let mut i:usize=0;
    while i<4 {
        let item=items[i];
        i+=1;
        if i==1 { continue; }
        defer sum+=item;
        if i==2 { continue; }
        if i==4 { break; }
    }
    sum
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::run[i32]([99,12,20,9],1))!
}
"#,
    );
}

#[test]
fn deferred_return_overrides_inner_breaks_in_reverse_order() {
    compare_source_and_interface(
        "['choose']",
        r#"
pub fun choose[T](early:bool,x:T,y:T) T {
    loop {
        if early { return x; }
        defer { return y; };
        defer { break; };
        continue;
    }
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a=data::choose[i32](true,37,0);
    let b=data::choose[i32](false,0,5);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn deferred_break_overrides_inner_return_without_escaping_an_outer_loop() {
    compare_source_and_interface(
        "['choose']",
        r#"
pub fun choose[T](x:T,y:T) T {
    let mut i:usize=0;
    let mut result=x;
    while i<2 {
        i+=1;
        loop {
            defer { break; };
            defer { return x; };
            continue;
        }
        if i==2 { result=y; }
    }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::choose[i32](0,42))!
}
"#,
    );
}

#[test]
fn cleanup_in_a_default_method_uses_the_clients_mutable_receiver() {
    compare_source_and_interface(
        "['apply']",
        r#"
pub trait Change {
    fun add(&mut self,x:i32) ();
    fun run(&mut self,stop:bool) () {
        defer self.add(5);
        if stop { return; }
        self.add(9);
    }
}
pub fun apply[T](x:T) T where T:Change {
    let mut value=x;
    value.run(true);
    value
}
"#,
        r#"using data;
using std::process;
struct Cell { n:i32 }
extend Cell : data::Change { fun add(&mut self,x:i32) () { self.n+=x; } }
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::apply[Cell](Cell { n:37 }).n)!
}
"#,
    );
}

#[test]
fn changing_just_the_registration_order_invalidates_the_client() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-defer-edit");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::choose[i32](37,42))!
}
"#,
    )
    .unwrap();
    let cache = root.join("cache");
    let index = root.join("interface.nialib");
    for (dir, first, second, expected) in [("before", "y", "x", 42), ("after", "x", "y", 37)] {
        success(publish(
            &root,
            dir,
            &format!(
                "pub fun choose[T](x:T,y:T) T {{ let mut v=x; {{ defer v={first}; defer v={second}; }} v }}"
            ),
            "linkage='interface'\ntemplates=['choose']",
        ));
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("defer-clean"),
            Some(expected),
            false,
        );
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
    }
}

#[test]
fn deferred_assignment_delays_the_index_and_the_value() {
    compare_source_and_interface(
        "['select']",
        r#"
pub fun select[T](xs:[T;2],x:T,y:T) T where T:Sized {
    let mut items=xs;
    let mut i:usize=0;
    let mut value=x;
    {
        defer items[i]=value;
        i=1;
        value=y;
    }
    items[1]
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::select[i32]([0,1],2,42))!
}
"#,
    );
}

#[test]
fn deferred_return_can_supply_the_only_result_or_override_a_tail() {
    compare_source_and_interface(
        "['choose','only']",
        r#"
pub fun only[T](x:T) T { defer { return x; }; }
pub fun choose[T](flag:bool,x:T,y:T) T {
    defer { if flag { return y; } };
    x
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a=data::only[i32](30);
    let b=data::choose[i32](true,0,5);
    let c=data::choose[i32](false,7,0);
    process::ExitCode(a+b+c)!
}
"#,
    );
}
