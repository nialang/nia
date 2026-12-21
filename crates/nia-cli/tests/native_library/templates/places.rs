// SPDX-License-Identifier: GPL-3.0-or-later
use super::{TestWorkload, compare_source_and_interface, emit, fs, publish, success};

#[test]
fn local_stores_preserve_copies_and_lexical_order() {
    compare_source_and_interface(
        "['replace']",
        r#"
fun save[T](x:T,y:T) T { let mut value=x; value=y; value }
pub fun replace[T](x:T,y:T) (T,T) {
    let mut value=x;
    let previous = value;
    let actual = { let mut tmp=x; tmp=save[T](previous,y); tmp };
    value=actual;
    (previous,value)
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let pair = data::replace[i32](5,37);
    process::ExitCode(pair.0 + pair.1)!
}
"#,
    );
}

#[test]
fn stores_project_through_struct_tuple_and_array() {
    compare_source_and_interface(
        "['replace']",
        r#"
pub struct Row[T,N:usize] { data:([T;N],T) }
pub fun replace[T,N:usize](row:Row[T,N],i:usize,y:T) Row[T,N] where T:Sized {
    let mut copy = row;
    copy.data.0[i] = copy.data.1;
    copy.data.1 = y;
    copy
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let row = data::Row[i32,2] { data:([1,2],35) };
    let updated = data::replace[i32,2](row,1,5);
    process::ExitCode(row.data.0[1]+updated.data.0[1]+updated.data.1)!
}
"#,
    );
}

#[test]
fn compound_store_evaluates_the_index_once_before_the_rhs() {
    compare_source_and_interface(
        "['update']",
        r#"
pub fun update[T](xs:[T;2],a:T,b:T) T where T:Sized + Add[T,Output=T] {
    let mut data = xs;
    let mut i:usize = 0;
    data[{ i += 1; i }] += if i == 1 { a } else { b };
    data[1]
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::update[i32]([0,35],7,2))!
}
"#,
    );
}

#[test]
fn client_mutable_receiver_updates_the_selected_element() {
    compare_source_and_interface(
        "['update']",
        r#"
pub trait Change {
    fun change(&mut self,x:i32) ();
    fun twice(&mut self,x:i32) () { self.change(x); self.change(x); }
}
pub fun update[T](xs:[T;2],i:usize) [T;2] where T:Sized + Change {
    let mut values=xs;
    values[i].twice(7);
    values
}
"#,
        r#"using data;
using std::process;
struct Cell { n:i32 }
extend Cell : data::Change { fun change(&mut self,x:i32) () { self.n += x; } }
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let values = data::update[Cell]([Cell { n:1 },Cell { n:27 }],1);
    process::ExitCode(values[0].n+values[1].n)!
}
"#,
    );
}

#[test]
fn changed_store_target_invalidates_the_client() {
    let _session = nia_test_support::acquire_test_resources(TestWorkload::Build);
    let root = nia_test_support::test_dir("template-store-edit");
    fs::write(
        root.join("app.nia"),
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let result = data::update[i32]([37,1],42);
    process::ExitCode(result[0])!
}
"#,
    )
    .unwrap();
    let index = root.join("interface.nialib");
    let cache = root.join("cache");
    for (dir, i, expected) in [("before", 0, 42), ("after", 1, 37)] {
        success(publish(
            &root,
            dir,
            &format!(
                "pub fun update[T](xs:[T;2],v:T) [T;2] where T:Sized {{ let mut values=xs; values[{i}]=v; values }}"
            ),
            "linkage='interface'\ntemplates=['update']",
        ));
        fs::copy(root.join(dir).join("interface.nialib"), &index).unwrap();
        emit(
            &root,
            &index,
            &nia_test_support::test_dir("clean-store"),
            Some(expected),
            false,
        );
        emit(&root, &index, &cache, Some(expected), false);
        emit(&root, &index, &cache, Some(expected), true);
    }
}

#[test]
fn provider_override_writes_through_self_and_calls_a_readonly_method() {
    compare_source_and_interface(
        "['update']",
        r#"
pub struct Cell { n:i32 }
pub trait Change {
    fun get(&self) i32;
    fun add(&mut self,x:i32) ();
    fun twice(&mut self,x:i32) i32 {
        self.add(x);
        self.add(x);
        self.get()
    }
}
extend Cell : Change {
    fun get(&self) i32 { self.n }
    fun add(&mut self,x:i32) () { self.n += x; }
}
pub fun update[T](v:T) i32 where T:Change {
    let mut copy=v;
    copy.twice(7)
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    process::ExitCode(data::update[data::Cell](data::Cell { n:28 }))!
}
"#,
    );
}

#[test]
fn unit_branches_and_discards_preserve_only_selected_effects() {
    compare_source_and_interface(
        "['choose']",
        r#"
pub fun choose[T](x:T,y:T,change:bool) T {
    let mut current=x;
    _ = { current=y; x };
    if change { current=x; };
    current
}
"#,
        r#"using data;
using std::process;
pub fun main(init:process::Init) process::ExitCode!() {
    _ = init;
    let a=data::choose[i32](40,1,true);
    let b=data::choose[i32](5,2,false);
    process::ExitCode(a+b)!
}
"#,
    );
}
