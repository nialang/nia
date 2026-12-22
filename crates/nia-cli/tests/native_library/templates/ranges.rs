// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

#[test]
fn bounds_use_the_outer_prefix_once_and_items_live_through_cleanup() {
    compare_source_and_interface(
        "['sum']",
        r#"
pub fun sum[T](xs:[T;4],zero:T) T where T:Sized + Add[T,Output=T] {
    let mut result=zero;
    let i:usize=1;
    let mut end:usize=3;
    for i in i..=end {
        end=0;
        let item=xs[i];
        defer result+=item;
        if i==1 { continue; }
        if i==2 { break; }
    }
    for _ in 3..1 { result=zero; }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::sum[i32]([9,37,5,0],0))!
}
"#,
    );
}

#[test]
fn nested_ranges_restore_each_item_and_include_the_last_integer() {
    compare_source_and_interface(
        "['sum']",
        r#"
pub fun sum[T](x:T,zero:T) T where T:Add[T,Output=T] {
    let mut result=zero;
    for i in 254u8..=255u8 {
        for i in 0..2 {
            if i==1 { result+=x; }
        }
        if i==255u8 { result+=x; }
    }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::sum[i32](14,0))!
}
"#,
    );
}

#[test]
fn open_range_stops_after_the_maximum_value() {
    compare_source_and_interface(
        "['sum']",
        r#"
pub fun sum[T](x:T,zero:T) T where T:Add[T,Output=T] {
    let mut result=zero;
    for _ in 254u8.. { result+=x; }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::sum[i32](21,0))!
}
"#,
    );
}

#[test]
fn changing_only_the_upper_bound_kind_invalidates_the_client() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-range-edit");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::sum[i32](37,5))!
}
"#,
    )
    .unwrap();
    let cache = root.join("cache");
    let index = root.join("interface.nialib");
    for (dir, range, expected) in [("inclusive", "1..=1", 42), ("exclusive", "1..1", 37)] {
        success(publish(
            &root,
            dir,
            &format!(
                "pub fun sum[T](x:T,y:T) T where T:Add[T,Output=T] {{ let mut v=x; for _ in {range} {{ v+=y; }} v }}"
            ),
            "linkage='interface'\ntemplates=['sum']",
        ));
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("range-clean"),
            Some(expected),
            false,
        );
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
    }
}

#[test]
fn private_range_helper_uses_the_clients_const_argument() {
    compare_source_and_interface(
        "['first']",
        r#"
fun find[T,N:usize](xs:[T;N],empty:T,fallback:T) T where T:Sized + Eq[T] {
    for i in 0usize..N {
        if xs[i]!=empty { return xs[i]; }
    }
    fallback
}
pub fun first[T,N:usize](xs:[T;N],empty:T,fallback:T) T where T:Sized + Eq[T] {
    find[T,N](xs,empty,fallback)
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a=data::first[i32,2]([0,0],0,5);
    let b=data::first[i32,3]([0,0,37],0,1);
    process::ExitCode(a+b)!
}
"#,
    );
}

#[test]
fn range_bounds_run_left_to_right_before_the_item_is_bound() {
    compare_source_and_interface(
        "['sum']",
        r#"
pub fun sum[T](x:T,zero:T) T where T:Add[T,Output=T] {
    let mut result=zero;
    let mut n:usize=0;
    for _ in ({ n+=1; n })..({ n+=2; n }) {
        n=0;
        result+=x;
    }
    result
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::sum[i32](21,0))!
}
"#,
    );
}
