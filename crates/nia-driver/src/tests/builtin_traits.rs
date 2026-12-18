// SPDX-License-Identifier: GPL-3.0-or-later
use super::common::*;

#[test]
fn builtin_operator_traits_allow_constrained_generic_arithmetic() {
    let root = temp_dir("builtin_operator_traits_allow_constrained_generic_arithmetic");
    write(
        &root.join("main.nia"),
        r#"
fun add_same[T](a: T, b: T) T
where T: Add[T, Output = T] {
    a + b
}

fun add_method[T](a: T, b: T) T
where T: Add[T, Output = T] {
    a.add(b)
}

fun add_associated[T](a: T, b: T) T
where T: Add[T, Output = T] {
    [T]::add(a, b)
}

fun main() i32 {
    add_same[i32](1, 2) + add_method[i32](3, 4) + add_associated[i32](5, 6)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_operator_traits_reject_unconstrained_generic_arithmetic() {
    let root = temp_dir("builtin_operator_traits_reject_unconstrained_generic_arithmetic");
    write(
        &root.join("main.nia"),
        r#"
fun add_bad[T](a: T, b: T) T {
    a + b
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("trait bound not satisfied")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_operator_projection_can_name_primitive_output() {
    let root = temp_dir("builtin_operator_projection_can_name_primitive_output");
    write(
        &root.join("main.nia"),
        r#"
fun add_i32(a: i32, b: i32) [i32 as Add[i32]]::Output {
    a + b
}

fun main() i32 {
    add_i32(1, 2)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_operator_traits_allow_struct_operator_impls() {
    let root = temp_dir("builtin_operator_traits_allow_struct_operator_impls");
    write(
        &root.join("main.nia"),
        r#"
struct Number {
    value: i32,
}

extend Number : Add[Number] {
    type Output = Number;

    fun add(self, rhs: Number) Number {
        Self { value: self.value + rhs.value }
    }
}

fun main() i32 {
    let mut one = Number { value: 1 };
    let mut two = Number { value: 2 };
    let mut three = one + two;
    let mut seven = three.add(Number { value: 4 });
    let mut nine = [Number]::add(seven, Number { value: 2 });
    nine.value
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_operator_method_names_do_not_shadow_plain_extension_methods() {
    let root = temp_dir("builtin_operator_method_names_do_not_shadow_plain_extension_methods");
    write(
        &root.join("main.nia"),
        r#"
struct Number {
    value: i32,
}

extend Number {
    fun add(self, rhs: Number) Number {
        Self { value: self.value + rhs.value + 10 }
    }
}

fun main() i32 {
    let mut one = Number { value: 1 };
    let mut two = Number { value: 2 };
    one.add(two).value
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_operator_traits_reject_struct_operator_without_impl() {
    let root = temp_dir("builtin_operator_traits_reject_struct_operator_without_impl");
    write(
        &root.join("main.nia"),
        r#"
struct Number {
    value: i32,
}

fun main() i32 {
    let mut one = Number { value: 1 };
    let mut two = Number { value: 2 };
    let mut three = one + two;
    three.value
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("trait bound not satisfied")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_comparison_traits_allow_constrained_generic_comparison() {
    let root = temp_dir("builtin_comparison_traits_allow_constrained_generic_comparison");
    write(
        &root.join("main.nia"),
        r#"
fun same[T](a: T, b: T) bool
where T: Eq[T] {
    a == b
}

fun ordered[T](a: T, b: T) bool
where T: Ord[T] {
    a <= b
}

fun main() bool {
    same[i32](1, 1) and ordered[i32](1, 2)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_comparison_traits_reject_unconstrained_generic_comparison() {
    let root = temp_dir("builtin_comparison_traits_reject_unconstrained_generic_comparison");
    write(
        &root.join("main.nia"),
        r#"
fun same_bad[T](a: T, b: T) bool {
    a == b
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("trait bound not satisfied")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_unary_traits_allow_constrained_generic_unary_ops() {
    let root = temp_dir("builtin_unary_traits_allow_constrained_generic_unary_ops");
    write(
        &root.join("main.nia"),
        r#"
fun neg[T](value: T) [T as Neg]::Output
where T: Neg {
    -value
}

fun invert[T](value: T) [T as BitNot]::Output
where T: BitNot {
    ~value
}

fun main() i32 {
    let mut a: i32 = neg[i32](1);
    let mut b: i32 = invert[i32](0);
    a + b
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_not_trait_uses_non_keyword_method_name() {
    let root = temp_dir("builtin_not_trait_uses_non_keyword_method_name");
    write(
        &root.join("main.nia"),
        r#"
struct Flag {
    value: bool,
}

extend Flag : Not {
    fun logicalNot(self) bool {
        not self.value
    }
}

fun flip[T](value: T) bool
where T: Not {
    not value
}

fun main() bool {
    flip(Flag { value: false })
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_sized_trait_allows_generic_layout_builtins() {
    let root = temp_dir("builtin_sized_trait_allows_generic_layout_builtins");
    write(
        &root.join("main.nia"),
        r#"
fun bytes[T]() usize
where T: Sized {
    std::builtin::size[T]() + std::builtin::align[T]()
}

fun main() usize {
    bytes[i32]()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_sized_trait_rejects_unconstrained_generic_layout_builtins() {
    let root = temp_dir("builtin_sized_trait_rejects_unconstrained_generic_layout_builtins");
    write(
        &root.join("main.nia"),
        r#"
fun bytes[T]() usize {
    std::builtin::size[T]()
}

fun main() usize {
    bytes[i32]()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("requires T: Sized")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn memory_intrinsics_expose_their_sized_element_requirement() {
    let root = temp_dir("memory_intrinsics_expose_their_sized_element_requirement");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::{loadUnaligned, memcpy, memmove};

fun read[T](ptr: &u8) T {
    loadUnaligned[T](ptr)
}

fun copy[T](dest: &mut [T], source: &[T]) () {
    memcpy(dest, source);
    memmove(dest, source);
}

fun main(ptr: &u8, dest: &mut [u8], source: &[u8]) u32 {
    copy(dest, source);
    read[u32](ptr)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("Sized")),
        "{:?}",
        program.diagnostics
    );
}

/// A layout query in a generic function measures an instance of its
/// operand, as `W[u8]` for `offset[W[T]]("y")` with `T = u8`. The backend
/// collected each body's types in three separate walks that all skipped
/// layout queries, so no layout or declaration was made for `W[u8]` and
/// codegen stopped with an internal error. The program builds and runs.
#[test]
fn layout_queries_lay_out_their_operand_in_generic_instances() {
    let root = temp_dir("layout_queries_lay_out_their_operand_in_generic_instances");
    write(
        &root.join("main.nia"),
        r#"
using std::process;
struct W[T] { x: T, y: T }
struct Outer[T] { tag: u8, inner: W[T] }
fun offset[T]() usize where T: Sized { std::builtin::offset[W[T]]("y") }
fun nested[T]() usize where T: Sized { std::builtin::offset[Outer[T]]("inner") }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    // Ordinary layout is Nia's to choose; a generic instance measures the
    // same layout as a constant and a direct query of that type.
    const Y: usize = std::builtin::offset[W[u32]]("y");
    const INNER: usize = std::builtin::offset[Outer[u16]]("inner");
    let direct = std::builtin::offset[Outer[u16]]("inner");
    if offset[u32]() != Y or nested[u16]() != INNER or nested[u16]() != direct {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    let source = root.join("main.nia");
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(source.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("runner.exe"),
        ))
        .result
        .expect("layout queries over generic instances build");
    let status = std::process::Command::new(&artifact.path)
        .status()
        .expect("run layout query executable");
    assert_eq!(status.code(), Some(0));
}

/// A `T: Sized` obligation met during const evaluation lays out the
/// signature roots of the modules involved. Each module's roots were laid
/// out with the others' layouts as a cache, so two modules whose roots name
/// each other's types, as `std::process` does through `ExitCode!()`,
/// recomputed each other without end and the compiler overflowed its stack.
#[test]
fn const_sized_obligations_terminate_across_mutually_referencing_modules() {
    let root = temp_dir("const_sized_obligations_terminate");
    write(
        &root.join("main.nia"),
        r#"
using std::process;
const fun four[T]() usize where T: Sized { 4 }
const GLOBAL: usize = four[u32]();
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    const LOCAL: usize = four[u8]();
    if GLOBAL != 4 or LOCAL != 4 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    let source = root.join("main.nia");
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(source.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("runner.exe"),
        ))
        .result
        .expect("const Sized obligations build");
    let status = std::process::Command::new(&artifact.path)
        .status()
        .expect("run const Sized obligation executable");
    assert_eq!(status.code(), Some(0));
}

/// `Sized` for a type that substitution creates while checking a call: the
/// instance `W[u8]` of a bound `W[T]: Sized`, an imported const-generic
/// instance, or an array whose length is still a const expression. No layout
/// product rooted these, and checking rejected them as unsized; they are
/// laid out on demand. The program builds and runs.
#[test]
fn sized_bounds_hold_for_instances_created_by_substitution() {
    let root = temp_dir("sized_bounds_hold_for_instances_created_by_substitution");
    write(
        &root.join("types.nia"),
        "pub struct Packet[N: usize] { marker: u8, values: [u32; N] }\n",
    );
    write(
        &root.join("main.nia"),
        r#"
using std::process;
module types;
using root::types;
struct W[T] { x: T }
const fun wrapped[T]() usize where W[T]: Sized { std::builtin::size[W[T]]() }
const fun paired[T]() usize where [T; 2]: Sized { std::builtin::size[[T; 2]]() }
const fun packet[N: usize]() usize where types::Packet[N]: Sized {
    std::builtin::size[types::Packet[N]]()
}
const PACKET: usize = packet[3]();
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    const LOCAL: usize = wrapped[u32]();
    if wrapped[u8]() != 1 or paired[u16]() != 4 or packet[2]() != 12 or PACKET != 16
        or LOCAL != 4
    {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    let source = root.join("main.nia");
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(source.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("runner.exe"),
        ))
        .result
        .expect("Sized instances created by substitution build");
    let status = std::process::Command::new(&artifact.path)
        .status()
        .expect("run Sized instance executable");
    assert_eq!(status.code(), Some(0));
}

/// A composite is sized when each component is, and a generic component is
/// sized when the scope assumes `T: Sized`. The solver asked only whether a
/// component had a layout, which a generic parameter never has, so
/// `(T, T)`, `?T`, `E!T` and `[T; 2]` were unsized under `T: Sized`. An
/// array whose length is a const call was unsized too.
#[test]
fn sized_composites_follow_assumed_sized_components() {
    let root = temp_dir("sized_composites_follow_assumed_sized_components");
    write(
        &root.join("main.nia"),
        r#"
using std::process;
enum Failure { Oops }
fun pair[T]() usize where T: Sized { std::builtin::size[(T, T)]() }
fun optional[T]() usize where T: Sized { std::builtin::size[?T]() }
fun result[T]() usize where T: Sized { std::builtin::size[Failure!T]() }
fun array[T]() usize where T: Sized { std::builtin::size[[T; 2]]() }
fun sized_array[T, N: usize]() usize where T: Sized { std::builtin::size[[T; N]]() }
const fun three() usize { 3 }
fun called[T]() usize where [T; three()]: Sized { std::builtin::size[[T; three()]]() }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if pair[u16]() != std::builtin::size[(u16, u16)]()
        or optional[u32]() != std::builtin::size[?u32]()
        or result[u8]() != std::builtin::size[Failure!u8]()
        or array[u16]() != 4
        or sized_array[u8, 3]() != 3
        or called[u16]() != 6
    {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    let source = root.join("main.nia");
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(source.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("runner.exe"),
        ))
        .result
        .expect("sized composites of assumed-sized components build");
    let status = std::process::Command::new(&artifact.path)
        .status()
        .expect("run sized composite executable");
    assert_eq!(status.code(), Some(0));
    // Without the assumption a generic component is not sized.
    let path = root.join("unbounded.nia");
    write(
        &path,
        "fun pair[T]() usize { std::builtin::size[(T, T)]() }\nfun main() usize { pair[u8]() }\n",
    );
    let program = check_program(path.to_string_lossy().into_owned());
    let errors = program
        .diagnostics
        .iter()
        .filter(|d| d.diagnostic.severity() == nia_diagnostic::Severity::Error)
        .map(|d| d.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert_eq!(errors, ["builtin `size` requires (T, T): Sized"]);
}

/// An array whose length is a layout query of a generic parameter, such as
/// `[u8; @size[T]()]`, is instantiated like every other type: its operand
/// takes the instance's argument and the length becomes that size. The
/// backend left the operand generic, and codegen stopped with an internal
/// error because `T` has no layout.
#[test]
fn layout_query_array_lengths_instantiate_their_operand() {
    let root = temp_dir("layout_query_array_lengths_instantiate_their_operand");
    write(
        &root.join("main.nia"),
        r#"
using std::process;
fun measured[T]() usize where T: Sized { std::builtin::size[[u8; std::builtin::size[T]()]]() }
fun aligned[T]() usize where T: Sized { std::builtin::size[[u16; std::builtin::align[T]()]]() }
pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if measured[u32]() != 4 or measured[u64]() != 8 or aligned[u16]() != 4 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    let source = root.join("main.nia");
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(source.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("runner.exe"),
        ))
        .result
        .expect("layout-query array lengths build");
    let status = std::process::Command::new(&artifact.path)
        .status()
        .expect("run layout-query array length executable");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn memory_intrinsics_accept_sized_generic_elements() {
    let root = temp_dir("memory_intrinsics_accept_sized_generic_elements");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::{loadUnaligned, memcpy, memmove};

fun read[T](ptr: &u8) T
where T: Sized {
    loadUnaligned[T](ptr)
}

fun copy[T](dest: &mut [T], source: &[T]) ()
where T: Sized {
    memcpy(dest, source);
    memmove(dest, source);
}

fun main(ptr: &u8, dest: &mut [u8], source: &[u8]) u32 {
    copy(dest, source);
    read[u32](ptr)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn extend_where_clause_allows_generic_layout_builtins_in_methods() {
    let root = temp_dir("extend_where_clause_allows_generic_layout_builtins_in_methods");
    write(
        &root.join("main.nia"),
        r#"
struct ArrayList[T] {
    ptr: &mut T,
    len: usize,
}

extend[T] ArrayList[T]
where T: Sized {
    fun elem_size(& self) usize {
        _ = self;
        std::builtin::size[T]()
    }
}

fun main(list: &ArrayList[i32]) usize {
    list.elem_size()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn method_where_clause_allows_extra_generic_layout_builtins_in_extension_methods() {
    let root =
        temp_dir("method_where_clause_allows_extra_generic_layout_builtins_in_extension_methods");
    write(
        &root.join("main.nia"),
        r#"
struct ArrayList[T] {
    ptr: &mut T,
    len: usize,
}

extend[T] ArrayList[T] {
    fun other_size[U](& self) usize
    where U: Sized {
        _ = self;
        std::builtin::size[U]()
    }
}

fun main(list: &ArrayList[i32]) usize {
    list.other_size[u8]()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn struct_where_clause_allows_generic_layout_builtins_in_structural_extension_methods() {
    let root = temp_dir(
        "struct_where_clause_allows_generic_layout_builtins_in_structural_extension_methods",
    );
    write(
        &root.join("main.nia"),
        r#"
struct ArrayList[T]
where T: Sized {
    ptr: &mut T,
    len: usize,
}

extend[T] ArrayList[T] {
    fun elem_size(& self) usize {
        _ = self;
        std::builtin::size[T]()
    }
}

fun main(list: &ArrayList[i32]) usize {
    list.elem_size()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_place_traits_allow_constrained_generic_deref_index_and_slice() {
    let root = temp_dir("builtin_place_traits_allow_constrained_generic_deref_index_and_slice");
    write(
        &root.join("main.nia"),
        r##"
using std::builtin::Len;

fun length[T](value: &[T]) usize
where &[T]: Len {
    value.len()
}

fun read_ptr[P](ptr: P) [P as Deref]::Target
where P: Deref {
    ptr.*
}

fun write_ptr[P](ptr: P, value: [P as DerefMut]::Target) ()
where P: DerefMut {
    ptr.* = value;
}

fun read_index[C](items: C, index: usize) [C as Index[usize]]::Output
where C: Index[usize] {
    items[index]
}

fun write_index[C](items: C, index: usize, value: [C as IndexMut[usize]]::Output) ()
where C: IndexMut[usize] {
    items[index] = value;
}

fun write_index_i32[C](items: C, index: i32, value: [C as IndexMut[i32]]::Output) ()
where C: IndexMut[i32] {
    items[index] = value;
}

fun slice[S](items: S) [S as Slice[..]]::Output
where S: Slice[..] {
    & items[..]
}

fun sliceMut[S](items: S) [S as SliceMut[..]]::Output
where S: SliceMut[..] {
    &mut items[..]
}

fun main(ptr: &mut i32, ro: & [i32], rw: &mut [i32]) i32 {
    let mut x = read_ptr[&mut i32](ptr);
    write_ptr[&mut i32](ptr, x);
    let mut y = read_index[& [i32]](ro, 0);
    write_index[&mut [i32]](rw, 0, y);
    write_index_i32[&mut [i32]](rw, 0, y);
    let mut a = slice[& [i32]](ro);
    let mut b = sliceMut[&mut [i32]](rw);
    length(a) as i32 + length(b) as i32 + x + y
}
"##,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn len_and_inherent_pointer_methods_model_arrays_and_slices() {
    let root = temp_dir("len_and_inherent_pointer_methods_model_arrays_and_slices");
    write(
        &root.join("main.nia"),
        r##"
using std::builtin::Len;

fun length[T](value: &[T]) usize
where &[T]: Len {
    value.len()
}

fun main(slice: & [usize], sliceMut: &mut [usize]) usize {
    let mut array: [i32; 4] = [1, 2, 3, 4];
    let mut literal_ptr = (&b"nia\0").ptr();
    let mut read_ptr = slice.ptr();
    let mut write_ptr = sliceMut.ptrMut();
    array.len()
        + length(slice)
        + length(sliceMut)
        + read_ptr.*
        + write_ptr.*
        + literal_ptr[0] as usize
}
"##,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn inherent_pointer_methods_auto_address_array_values() {
    let root = temp_dir("inherent_pointer_methods_auto_address_array_values");
    write(
        &root.join("main.nia"),
        r#"
fun main() i32 {
    let mut array: [i32; 4] = [1, 2, 3, 4];
    let mut pointer = array.ptr();
    let mut write_pointer = array.ptrMut();
    write_pointer.* = 5;
    pointer.* + write_pointer.* + b"text\0".ptr()[0] as i32
}

"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn ordinary_slice_extensions_take_priority_over_pointer_fallbacks() {
    let root = temp_dir("ordinary_slice_extensions_take_priority_over_pointer_fallbacks");
    write(
        &root.join("main.nia"),
        r#"
extend[T] [T] {
    fun ptr(&self) usize {
        41usize
    }

    fun ptrMut(&mut self) usize {
        42usize
    }
}

fun main(read: &[usize], write: &mut [usize]) usize {
    let array = [1usize, 2];
    let mut mutableArray = [3usize, 4];
    read.ptr() + write.ptrMut() + array.ptr() + mutableArray.ptrMut()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn readonly_slices_cannot_call_mutable_pointer_projection() {
    let root = temp_dir("readonly_slices_cannot_call_mutable_pointer_projection");
    write(
        &root.join("main.nia"),
        r#"
fun main(values: &[usize]) usize {
    values.ptrMut().*
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("slice method `ptrMut` requires a writable slice")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_place_traits_reject_unconstrained_generic_operations() {
    let root = temp_dir("builtin_place_traits_reject_unconstrained_generic_operations");
    write(
        &root.join("main.nia"),
        r##"
fun bad_deref[T](value: T) () {
    _ = value.*;
}

fun bad_index[T](value: T) () {
    _ = value[0];
}

fun bad_slice[T](value: T) () {
    _ = & value[..];
}

fun main() i32 { 0 }
"##,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let messages = program
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        messages.iter().any(|message| message.contains("Deref")),
        "{:?}",
        program.diagnostics
    );
    assert!(
        messages.iter().any(|message| message.contains("Index")),
        "{:?}",
        program.diagnostics
    );
    assert!(
        messages.iter().any(|message| message.contains("Slice")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_deref_and_index_traits_allow_user_place_overloads() {
    let root = temp_dir("builtin_deref_and_index_traits_allow_user_place_overloads");
    write(
        &root.join("main.nia"),
        r##"
struct Cell {
    value: i32,
}

extend Cell : Deref {
    type Target = i32;

    fun deref(& self) & i32 {
        & self.value
    }
}

extend Cell : DerefMut {
    type Target = i32;

    fun derefMut(&mut self) &mut i32 {
        &mut self.value
    }
}

extend Cell : Index[usize] {
    type Output = i32;

    fun index(& self, index: usize) & i32 {
        & self.value
    }
}

extend Cell : IndexMut[usize] {
    type Output = i32;

    fun indexMut(&mut self, index: usize) &mut i32 {
        &mut self.value
    }
}

fun read_deref[P](value: P) [P as Deref]::Target
where P: Deref {
    value.*
}

fun write_deref[P](value: P, next: [P as DerefMut]::Target) ()
where P: DerefMut {
    value.* = next;
}

fun read_index[C](value: C) [C as Index[usize]]::Output
where C: Index[usize] {
    value[0]
}

fun write_index[C](value: C, next: [C as IndexMut[usize]]::Output) ()
where C: IndexMut[usize] {
    value[0] = next;
}

fun main() i32 {
    let mut cell = Cell { value: 1 };
    let mut first = read_deref[Cell](cell);
    write_deref[Cell](cell, 3);
    let mut second = read_index[Cell](cell);
    write_index[Cell](cell, 5);
    first + second + cell.value
}
"##,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn index_literal_inference_rejects_ambiguous_index_bounds() {
    let root = temp_dir("index_literal_inference_rejects_ambiguous_index_bounds");
    write(
        &root.join("main.nia"),
        r##"
struct Cell {
    value: i32,
}

extend Cell : Index[usize] {
    type Output = i32;

    fun index(& self, index: usize) & i32 {
        & self.value
    }
}

extend Cell : Index[i32] {
    type Output = i32;

    fun index(& self, index: i32) & i32 {
        & self.value
    }
}

fun read_index(value: Cell) i32 {
    value[0]
}

fun main() i32 {
    read_index(Cell { value: 1 })
}
"##,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("ambiguous index literal type")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn ambiguous_index_literal_keeps_structured_suffix_suggestion() {
    let root = temp_dir("ambiguous_index_literal_keeps_structured_suffix_suggestion");
    write(
        &root.join("main.nia"),
        r#"
struct Cell {
    value: i32,
}

extend Cell : Index[usize] {
    type Output = i32;

    fun index(& self, index: usize) & i32 {
        & self.value
    }
}

extend Cell : Index[i32] {
    type Output = i32;

    fun index(& self, index: i32) & i32 {
        & self.value
    }
}

fun main() i32 {
    let cell = Cell { value: 1 };
    cell[0]
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let diagnostic = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("ambiguous index literal type")
        })
        .expect("ambiguous index diagnostic");

    assert_eq!(diagnostic.diagnostic.code.as_str(), "E0301");
    assert_eq!(diagnostic.diagnostic.suggestions.len(), 1);
    let suggestion = &diagnostic.diagnostic.suggestions[0];
    assert_eq!(
        suggestion.applicability,
        nia_diagnostic::SuggestionApplicability::MaybeIncorrect
    );
    assert_eq!(suggestion.message, "make the index type explicit");
    assert_eq!(suggestion.edits.len(), 1);
    assert_eq!(suggestion.edits[0].replacement, "0usize");
    let primary = diagnostic
        .diagnostic
        .labels
        .iter()
        .find(|label| label.style == nia_diagnostic::LabelStyle::Primary)
        .expect("primary index label");
    assert_eq!(suggestion.edits[0].span, primary.span);
}

#[test]
fn mutable_builtin_place_traits_require_read_supertrait_impls() {
    let root = temp_dir("mutable_builtin_place_traits_require_read_supertrait_impls");
    write(
        &root.join("main.nia"),
        r#"
struct Cell {
    value: i32,
}

extend Cell : DerefMut {
    type Target = i32;

    fun derefMut(&mut self) &mut i32 {
        &mut self.value
    }
}

extend Cell : IndexMut[usize] {
    type Output = i32;

    fun indexMut(&mut self, index: usize) &mut i32 {
        &mut self.value
    }
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let messages = program
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.as_str())
        .collect::<Vec<_>>();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("supertrait `Deref`")),
        "{:?}",
        program.diagnostics
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("supertrait `Index`")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_slice_traits_allow_user_container_impls() {
    let root = temp_dir("builtin_slice_traits_allow_user_container_impls");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::Len;

struct Cell {}

static mut backing: [i32; 3] = [1, 2, 3];

extend Cell : Slice[..] {
    type Output = & [i32];

    fun slice(& self, range: ..) & [i32] {
        & backing[..]
    }
}

fun take[T](value: T) [T as Slice[..]]::Output
where T: Slice[..] {
    & value[..]
}

fun length[T](value: &[T]) usize
where &[T]: Len {
    value.len()
}

fun main(cell: Cell) i32 {
    let mut part = take(cell);
    length(part) as i32
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_trait_impls_cannot_overlap_compiler_proven_impls() {
    let root = temp_dir("builtin_trait_impls_cannot_overlap_compiler_proven_impls");
    write(
        &root.join("main.nia"),
        r#"
extend[T] [T; 4] : Slice[..] {
    type Output = & [T];

    fun slice(& self, range: ..) & [T] {
        self.slice(range)
    }
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    let overlap_count = program
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("overlaps a compiler-proven implementation")
        })
        .count();
    assert_eq!(overlap_count, 1, "{:?}", program.diagnostics);
    let overlap = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("overlaps a compiler-proven implementation")
        })
        .expect("builtin overlap diagnostic");
    assert!(
        overlap
            .diagnostic
            .primary_message()
            .is_some_and(|message| message.contains("overlaps an intrinsic implementation")),
        "{overlap:?}"
    );
    assert!(
        overlap
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("use the compiler-provided")),
        "{overlap:?}"
    );
}

#[test]
fn ordinary_len_trait_constrains_array_and_slice_length() {
    let root = temp_dir("ordinary_len_trait_constrains_array_and_slice_length");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::Len;

fun len_of[T](value: T) usize
where T: Len {
    value.len()
}

fun main(slice: & [usize]) usize {
    let mut array = [1usize, 2usize, 3usize, 4usize];
    len_of(array) + slice.len()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn len_needs_no_import() {
    let root = temp_dir("len_needs_no_import");
    write(
        &root.join("main.nia"),
        r#"
fun main(values: &[i32]) usize {
    values.len()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn unused_len_import_is_reported() {
    let root = temp_dir("unused_len_import_is_reported");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::Len;
fun main() usize {
    0usize
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.diagnostic.summary == "unused import `Len`" }),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn imported_generic_len_bound_uses_the_demand_loaded_source_trait() {
    let root = temp_dir("imported_generic_len_bound_uses_the_demand_loaded_source_trait");
    write(
        &root.join("api.nia"),
        r#"
using std::builtin::Len;

pub fun lenOf[T](value: T) usize
where T: Len {
    value.len()
}
"#,
    );
    write(
        &root.join("main.nia"),
        r#"
module api;
using root::api;

fun main(slice: &[u8]) usize {
    let array = [1u8, 2u8, 3u8];
    api::lenOf(array) + slice.len()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn unicode_char_api_models_checked_scalar_conversion() {
    let root = temp_dir("unicode_char_api_models_checked_scalar_conversion");
    write(
        &root.join("main.nia"),
        r#"
using std::unicode;

fun main() i32 {
    let a = match unicode::fromScalarValue(65) {
        ?ch => {
            ch
        },
        null => {
            return 1;
        },
    };
    let b = match unicode::fromScalarValue(0x10ffff) {
        ?ch => {
            ch
        },
        null => {
            return 2;
        },
    };
    if a.codepoint() != 65 or b.codepoint() != 0x10ffff {
        return 3;
    }
    match unicode::fromScalarValue(0xd800) {
        ?ch => {
            _ = ch;
            return 4;
        },
        null => {},
    }
    0
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn simd_builtins_execute_in_const_and_materialize_at_runtime() {
    let root = temp_dir("simd_builtins_execute_in_const_and_materialize_at_runtime");
    write(
        &root.join("main.nia"),
        r#"
const filled: u8x4 = std::builtin::splat[u8x4](3);
const changed: u8x4 = std::builtin::insert(filled, 2, 9);
const lane: u8 = std::builtin::extract(changed, 2);
const mask: boolx4 = std::builtin::insert(
    std::builtin::splat[boolx4](false),
    1,
    true,
);
const bits: u8 = std::builtin::bitmask(mask);
const wide: u128 = std::builtin::bitmask(std::builtin::insert(
    std::builtin::splat[boolx128](false),
    127,
    true,
));

fun main() bool {
    lane == 9
        and bits == 2
        and wide == 1u128 << 127
        and std::builtin::extract(changed, 0) == 3
        and std::builtin::extract(changed, 2) == 9
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn const_simd_lane_access_rejects_out_of_range_indexes() {
    let root = temp_dir("const_simd_lane_access_rejects_out_of_range_indexes");
    write(
        &root.join("main.nia"),
        r#"
const invalid: u8 = std::builtin::extract(
    std::builtin::splat[u8x4](0),
    4,
);

fun main() u8 { invalid }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("lane index 4 is out of range for 4 lanes")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn char_conversion_builtin_requires_u32() {
    let root = temp_dir("char_conversion_builtin_requires_u32");
    write(
        &root.join("main.nia"),
        r#"
fun main() ?char {
    std::builtin::charFromU32(65usize)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("Unicode scalar value")
                && diagnostic.diagnostic.summary.contains("u32")
        }),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_slice_ranges_infer_usize_bounds() {
    let root = temp_dir("builtin_slice_ranges_infer_usize_bounds");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::Len;

fun length[T](value: &[T]) usize
where &[T]: Len {
    value.len()
}

fun main() i32 {
    let mut items: [i32; 4] = [1, 2, 3, 4];
    let mut part = & items[0..2];
    length(part) as i32
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn builtin_slice_ranges_require_usize_bounds() {
    let root = temp_dir("builtin_slice_ranges_require_usize_bounds");
    write(
        &root.join("main.nia"),
        r#"

fun main() i32 {
    let mut items: [i32; 4] = [1, 2, 3, 4];
    let mut end: i32 = 2;
    let mut part = & items[0..end];
    part.len() as i32
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains("slice range end")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn range_expressions_are_runtime_values() {
    let root = temp_dir("range_expressions_are_runtime_values");
    write(
        &root.join("main.nia"),
        r#"
fun main() i32 {
    let mut range: usize..usize = 0..2;
    0
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn range_start_and_end_methods_expose_present_bounds() {
    let root = temp_dir("range_start_and_end_methods_expose_present_bounds");
    write(
        &root.join("main.nia"),
        r#"
fun main() usize {
    let exclusive = 2usize..5usize;
    let inclusive = 3usize..=7usize;
    let from = 3usize..;
    let to = ..7usize;
    let toInclusive = ..=9usize;
    exclusive.start() + exclusive.end()
        + inclusive.start() + inclusive.end()
        + from.start() + to.end() + toInclusive.end()
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn range_bounds_only_expose_present_start_or_end() {
    let root = temp_dir("range_bounds_only_expose_present_start_or_end");
    write(
        &root.join("main.nia"),
        r#"
fun main() usize {
    let from = 1usize..;
    let to = ..2usize;
    _ = from.end();
    _ = to.start();
    0usize
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_eq!(
        program
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.diagnostic.summary.contains("range method"))
            .count(),
        2,
        "{:?}",
        program.diagnostics
    );
    assert!(
        program.diagnostics.iter().all(|diagnostic| !diagnostic
            .diagnostic
            .summary
            .contains("trait bound not satisfied")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn ordinary_extension_takes_priority_over_builtin_range_method() {
    let root = temp_dir("ordinary_extension_takes_priority_over_builtin_range_method");
    write(
        &root.join("main.nia"),
        r#"
extend[T] T..T {
    fun start(&self, replacement: T) T {
        replacement
    }
}

fun main() usize {
    (1usize..2usize).start(9usize)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn ordinary_len_trait_allows_user_impls() {
    let root = temp_dir("ordinary_len_trait_allows_user_impls");
    write(
        &root.join("main.nia"),
        r#"
struct Window {
    lo: usize,
    hi: usize,
}

using std::builtin::Len;

extend Window : Len {
    const fun len(& self) usize {
        self.hi - self.lo
    }
}

fun len_of[T](value: T) usize
where T: Len {
    value.len()
}

fun main() usize {
    let window = Window { lo: 3usize, hi: 9usize };
    len_of(window)
}
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(program.diagnostics.is_empty(), "{:?}", program.diagnostics);
}

#[test]
fn ordinary_len_trait_validates_method_signatures() {
    let root = temp_dir("ordinary_len_trait_validates_method_signatures");
    write(
        &root.join("main.nia"),
        r#"
struct BadLen {}

using std::builtin::Len;

extend BadLen : Len {
    const fun len(self) i32 {
        1
    }
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains(
                "implementation of trait method `len` does not match the trait signature"
            )),
        "{:?}",
        program.diagnostics
    );
    let mismatch = program
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic
                .diagnostic
                .summary
                .contains("implementation of trait method `len` does not match the trait signature")
        })
        .expect("builtin method mismatch diagnostic");
    assert!(
        mismatch
            .diagnostic
            .primary_message()
            .is_some_and(|message| message.contains("has a different signature")),
        "{mismatch:?}"
    );
    assert!(
        mismatch
            .diagnostic
            .help
            .iter()
            .any(|help| help.contains("change method `len`")),
        "{mismatch:?}"
    );
}

#[test]
fn builtin_sized_trait_cannot_be_implemented_manually() {
    let root = temp_dir("builtin_sized_trait_cannot_be_implemented_manually");
    write(
        &root.join("main.nia"),
        r#"
struct Number {
    value: i32,
}

extend Number : Sized {}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("overlaps a compiler-proven implementation")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_unsized_trait_cannot_be_implemented_manually() {
    let root = temp_dir("builtin_unsized_trait_cannot_be_implemented_manually");
    write(
        &root.join("main.nia"),
        r#"
struct Number {
    value: i32,
}

extend Number : Unsized {}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program.diagnostics.iter().any(|diagnostic| diagnostic
            .diagnostic
            .summary
            .contains("overlaps a compiler-proven implementation")),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_iterator_requires_optional_item_return() {
    let root = temp_dir("builtin_iterator_requires_optional_item_return");
    write(
        &root.join("main.nia"),
        r#"
struct Counter {}

extend Counter : Iterator {
    type Item = i32;

    fun next(&mut self) i32 {
        1
    }
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains(
                "implementation of trait method `next` does not match the trait signature"
            )),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn builtin_iterator_requires_mutable_receiver() {
    let root = temp_dir("builtin_iterator_requires_mutable_receiver");
    write(
        &root.join("main.nia"),
        r#"
struct Counter {}

extend Counter : Iterator {
    type Item = i32;

    fun next(&self) ?i32 {
        null
    }
}

fun main() i32 { 0 }
"#,
    );

    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    assert!(
        program
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.diagnostic.summary.contains(
                "implementation of trait method `next` does not match the trait signature"
            )),
        "{:?}",
        program.diagnostics
    );
}

#[test]
fn sized_obligations_query_indirect_foreign_type_layouts() {
    let root = temp_dir("sized_obligations_query_indirect_foreign_type_layouts");
    write(
        &root.join("data.nia"),
        r#"
pub struct Payload { value: i32 }
pub struct View { items: &[Payload] }
"#,
    );
    write(
        &root.join("main.nia"),
        r#"
module data;
using root::data;
using std::builtin::size;

trait Measure { fun measure(&self) usize; }
trait Project {
    type Output;
    const Tag: usize;
    fun project(&self) [Self as Project]::Output;
}
extend[T] T : Project where T: Sized {
    type Output = usize;
    const Tag: usize = 7usize;
    fun project(&self) usize { size[T]() }
}
extend[T] T : Measure where T: Sized {
    fun measure(&self) usize { size[T]() }
}
fun sizeOf[T](value: &T) usize where T: Sized {
    _ = value;
    size[T]()
}
const PayloadTag: usize = [data::Payload as Project]::Tag;
fun readObject(value: &Measure) usize { value.measure() }
fun main(view: data::View) usize {
    // Payload occurs only through a slice element, so laying out View does
    // not require its layout. It must be queried when Sized is demanded.
    let projected: usize = view.items[0].project();
    sizeOf(&view.items[0]) + view.items[0].measure() + projected
        + readObject(&view.items[0]) + PayloadTag
}
"#,
    );
    let path = root.join("main.nia").to_string_lossy().into_owned();
    let all = check_all_modules(path.clone());
    assert_no_error_diagnostics(&all.diagnostics);
    let entry = check_program(path.clone());
    assert_no_error_diagnostics(&entry.diagnostics);
    let generated = codegen_program(path);
    assert_no_error_diagnostics(&generated.diagnostics);
}

#[test]
fn runtime_trait_associated_const_projection_lowers() {
    let root = temp_dir("runtime_trait_associated_const_projection_lowers");
    write(
        &root.join("main.nia"),
        r#"
trait Project { const Tag: usize; }
using std::builtin::size;
struct Payload {}
extend Payload : Project { const Tag: usize = 7usize; }
struct Boxed[T] { value: T }
extend[T] Boxed[T] : Project where T: Sized { const Tag: usize = size[T](); }
trait PairProject { const Value: Pair; }
struct Pair { x: usize }
extend[T] Boxed[T] : PairProject where T: Sized {
    const Value: Pair = Pair { x: size[T]() };
}
fun read[T]() usize where T: Project { [T as Project]::Tag }
fun readBox[T]() usize where Boxed[T]: Project { [Boxed[T] as Project]::Tag }
fun readPair[T]() usize where Boxed[T]: PairProject {
    [Boxed[T] as PairProject]::Value.x
}
fun readAnyPair[T]() Pair where T: PairProject {
    [T as PairProject]::Value
}
fun main() usize {
    [Payload as Project]::Tag + read[Payload]() + readBox[i32]() + readPair[i32]()
        + readAnyPair[Boxed[i32]]().x
}
"#,
    );
    let generated = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&generated.diagnostics);
    let instances = generated
        .backend_lowering
        .program
        .modules
        .iter()
        .flat_map(|module| module.function_instances.iter())
        .collect::<Vec<_>>();
    let read_pair = instances
        .iter()
        .find(|instance| instance.name == sym("readPair"))
        .and_then(|instance| instance.function_body.as_ref())
        .and_then(|body| match &body.blocks[0].terminator {
            nia_function_ir::FunctionTerminator::Tail {
                value: Some(value), ..
            } => Some(value),
            _ => None,
        })
        .expect("readPair instance body");
    assert!(
        matches!(
            &read_pair.kind,
            nia_function_ir::FunctionExprKind::Field { lhs, .. }
                if matches!(lhs.kind, nia_function_ir::FunctionExprKind::StructLiteral { .. })
        ),
        "readPair kind: {:?}",
        read_pair.kind
    );
    let read_any_pair = instances
        .iter()
        .find(|instance| instance.name == sym("readAnyPair"))
        .and_then(|instance| instance.function_body.as_ref())
        .and_then(|body| match &body.blocks[0].terminator {
            nia_function_ir::FunctionTerminator::Tail {
                value: Some(value), ..
            } => Some(value),
            _ => None,
        })
        .expect("readAnyPair instance body");
    assert!(matches!(
        &read_any_pair.kind,
        nia_function_ir::FunctionExprKind::StructLiteral { .. }
    ));
}

#[test]
fn imported_layout_intrinsics_use_common_generic_call_checking() {
    let root = temp_dir("imported_layout_intrinsics_use_common_generic_call_checking");
    write(
        &root.join("main.nia"),
        r#"
using std::builtin::{size as bytes, align as alignment};
fun measure[T]() usize where T: Sized {
    bytes[T]() + alignment[T]()
}
fun main() usize { measure[i32]() }
"#,
    );
    let generated = codegen_program(root.join("main.nia").to_string_lossy().into_owned());
    assert_no_error_diagnostics(&generated.diagnostics);
}

fn error_summaries(name: &str, source: &str) -> Vec<String> {
    let root = temp_dir(name);
    write(&root.join("main.nia"), source);
    let program = check_program(root.join("main.nia").to_string_lossy().into_owned());
    program
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.diagnostic.summary.clone())
        .collect()
}

#[test]
fn builtin_trait_implementations_follow_the_std_declaration() {
    // `Add` declares `fun add(self, rhs: Rhs) Output`; this method takes a
    // pointer, and the `IntoError` method returns another type.
    let summaries = error_summaries(
        "builtin_trait_implementations_follow_the_std_declaration",
        r#"
using std::builtin;

struct C { v: i32 }
enum A { X }
enum B { Y }

extend C : Add[C] {
    type Output = C;

    fun add(self, rhs: &C) C {
        C { v: self.v + rhs.v }
    }
}

extend A : builtin::IntoError[B] {
    fun intoError(self) i32 {
        1
    }
}

fun main() i32 { 0 }
"#,
    );
    assert!(
        summaries.contains(
            &"implementation of trait method `add` does not match the trait signature".to_string()
        ) && summaries.contains(
            &"implementation of trait method `intoError` does not match the trait signature"
                .to_string()
        ),
        "{summaries:?}"
    );
}

#[test]
fn builtin_trait_implementation_cannot_add_track_caller() {
    let summaries = error_summaries(
        "builtin_trait_implementation_cannot_add_track_caller",
        r#"
using std::source;

struct Meters(i32)

extend Meters : Add[Meters] {
    type Output = Meters;

    @[trackCaller]
    fun add(self, other: Meters) Meters {
        _ = source::callerLocation();
        Meters(self.0 + other.0)
    }
}

fun main() i32 {
    (Meters(1) + Meters(2)).0
}
"#,
    );
    assert_eq!(
        summaries,
        vec![
            "implementation of trait method `add` tracks its caller, but the trait method does not"
                .to_string()
        ]
    );
}

#[test]
fn builtin_marker_outside_std_declares_nothing() {
    // Only std declares builtin traits, as name resolution reads them, so
    // the local trait, which agrees with the compiler but not with the std
    // declaration, neither replaces `Add`'s declaration nor rejects an
    // implementation that follows the std one.
    let summaries = error_summaries(
        "builtin_marker_outside_std_declares_nothing",
        r#"
@[builtin("Add")]
trait Fake {
    fun add(self, rhs: i32) i32;
}

struct Meters(i32)

extend Meters : Add[Meters] {
    type Output = Meters;

    fun add(self, other: Meters) Meters {
        Meters(self.0 + other.0)
    }
}

fun main() i32 {
    (Meters(1) + Meters(2)).0
}
"#,
    );
    assert!(summaries.is_empty(), "{summaries:?}");
}

/// Links `source` as `main.nia` with the freestanding runtime and returns
/// the program's exit status.
fn run_exit_code(name: &str, source: &str) -> Option<i32> {
    let root = temp_dir(name);
    let main = root.join("main.nia");
    write(&main, source);
    let artifact = test_driver()
        .link_executable(crate::LinkExecutableRequest::new(
            crate::CheckRequest::new(main.to_string_lossy().into_owned())
                .with_runtime(test_freestanding_runtime()),
            root.join("main.exe"),
        ))
        .result
        .expect("program must link");
    std::process::Command::new(&artifact.path)
        .status()
        .expect("run the program")
        .code()
}

#[test]
fn builtin_operator_dispatch_selects_the_most_specific_implementation() {
    // Both implementations apply to `Wrapper[i32]`; trait selection prefers
    // the concrete one there and the generic one elsewhere, in generic and
    // concrete callers alike.
    let code = run_exit_code(
        "builtin_operator_dispatch_selects_the_most_specific_implementation",
        r#"
using std::process;

struct Wrapper[T] { value: T }

extend[T] Wrapper[T] : Add[Wrapper[T]] {
    type Output = i32;

    fun add(self, rhs: Wrapper[T]) i32 {
        _ = self;
        _ = rhs;
        1
    }
}

extend Wrapper[i32] : Add[Wrapper[i32]] {
    type Output = i32;

    fun add(self, rhs: Wrapper[i32]) i32 {
        self.value + rhs.value
    }
}

fun sum[T](a: Wrapper[T], b: Wrapper[T]) i32 {
    a + b
}

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    let concrete = Wrapper[i32] { value: 20 } + Wrapper[i32] { value: 22 };
    let generic = sum(Wrapper[i32] { value: 20 }, Wrapper[i32] { value: 22 });
    let other = Wrapper[bool] { value: true } + Wrapper[bool] { value: false };
    if concrete != 42 or generic != 42 or other != 1 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    assert_eq!(code, Some(0));
}

#[test]
fn successful_error_propagation_retains_the_conversion_provider() {
    let root = temp_dir("propagation-provider");
    let path = root.join("main.nia");
    write(
        &path,
        r#"
using std::builtin::IntoError;
enum Inner { Bad }
enum Outer { Wrapped }
extend Inner : IntoError[Outer] {
    fun intoError(self) Outer { _ = self; Outer::Wrapped }
}
fun propagate(value: Inner!i32) Outer!i32 { !(value.?) }
"#,
    );
    let program = check_program(path.to_string_lossy().into_owned());
    assert_no_error_diagnostics(&program.diagnostics);
    let entry = program
        .modules
        .iter()
        .find(|module| module.id == program.graph.entry())
        .unwrap();
    assert!(entry.provider_demands.iter().any(|demand| matches!(
        &demand.request,
        nia_compiler_query::ProviderRequest::TraitImpl {
            target_type_name: Some(source), trait_name, trait_type_arguments, ..
        } if *source == sym("Inner")
            && *trait_name == nia_symbol::known::INTO_ERROR_TRAIT
            && matches!(trait_type_arguments.as_slice(), [argument] if argument.name == Some(sym("Outer")))
    )), "{:?}", entry.provider_demands);
}

#[test]
fn error_propagation_passes_its_location_to_the_conversion() {
    // `intoError` tracks its caller, so a conversion records the `.?` that
    // propagated the error: in concrete, generic, and constant code.
    let code = run_exit_code(
        "error_propagation_passes_its_location_to_the_conversion",
        r#"
using std::builtin::IntoError;
using std::process;
using std::source::{SourceLocation, callerLocation};

enum Inner { Bad }
enum Outer { Wrapped(SourceLocation) }

extend Inner : IntoError[Outer] {
    const fun intoError(self) Outer {
        _ = self;
        .Wrapped(callerLocation())
    }
}

const fun fail() Inner!u32 { Inner::Bad! }

const fun concrete() Outer!u32 {
    let value = fail().?;
    !value
}

fun generic[E](result: E!u32) Outer!u32
where E: IntoError[Outer]
{
    let value = result.?;
    !value
}

const fun line(result: Outer!u32) u32 {
    match result {
        !_ => 0,
        Outer::Wrapped(location)! => location.line,
    }
}

const CONCRETE_LINE: u32 = line(concrete());

pub fun main(init: process::Init) process::ExitCode!() {
    _ = init;
    if line(concrete()) != 19 or CONCRETE_LINE != 19 or line(generic(fail())) != 26 {
        return process::ExitCode(1)!;
    }
    !()
}
"#,
    );
    assert_eq!(code, Some(0));
}

#[test]
fn into_error_without_a_target_type_names_the_candidates() {
    let summaries = error_summaries(
        "into_error_without_a_target_type_names_the_candidates",
        r#"
using std::builtin::IntoError;

enum Source { Bad }
struct First(i32)
struct Second(i32)

extend Source : IntoError[First] {
    fun intoError(self) First { First(1) }
}

extend Source : IntoError[Second] {
    fun intoError(self) Second { Second(2) }
}

fun main() i32 {
    let chosen: First = Source::Bad.intoError();
    chosen.0 + Source::Bad.intoError().0
}
"#,
    );
    assert_eq!(
        summaries,
        vec!["cannot infer the type `Source` converts into".to_string()]
    );
}

#[test]
fn enum_constructor_callable_reports_a_payload_that_does_not_fit() {
    // The constructor names its enum whatever its payload, so `Target` is
    // inferred and the mismatch is reported once, at the constructor; a
    // constructor whose payload is the source error fits.
    let summaries = error_summaries(
        "enum_constructor_callable_reports_a_payload_that_does_not_fit",
        r#"
using std::result;

enum PointerError { NotFound }

enum ConfigError {
    Field(&[u8]),
    Pointer(PointerError),
}

fun lookup() PointerError!i32 { PointerError::NotFound! }

fun omitted() ConfigError!i32 { !lookup().mapError(.Field).? }

fun qualified() ConfigError!i32 { !lookup().mapError(ConfigError::Field).? }

fun fitting() ConfigError!i32 {
    let first = lookup().mapError(.Pointer).?;
    !(first + lookup().mapError(ConfigError::Pointer).?)
}

fun main() i32 { 0 }
"#,
    );
    let mismatch = "type mismatch in call argument 1: expected &Fun(PointerError) ConfigError, got &fun(&[u8]) ConfigError";
    assert_eq!(summaries, vec![mismatch.to_string(), mismatch.to_string()]);
}
