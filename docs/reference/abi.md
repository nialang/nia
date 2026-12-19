# ABI Reference

This reference describes how Nia values are represented in memory, how
functions and data are named in object files, and which values may cross the C
ABI boundary. The syntax of `extern` declarations is defined in the
[language reference](language.md#declarations); a practical walkthrough is in
[C interop](../guides/c-interop.md).

## ABI Domains

Nia has two ABI domains:

| Domain | Used by | Layout and calling convention | Symbol names |
| --- | --- | --- | --- |
| Nia ABI | ordinary functions, structs, unions, enums, globals | chosen by the compiler; struct fields may be reordered | internal, compiler-generated |
| C ABI | `extern fun`, `extern struct`, `extern union`, `extern static` | the C ABI of the artifact target | the source name, or `linkName` / `exportName` |

```nia
/// Nia ABI: fields may be reordered, the symbol name is internal.
struct Pair {
    a: u8,
    b: i64,
}

fun sum(pair: Pair) i64 {
    pair.b + pair.a as i64
}

/// C ABI: declaration-order layout, C calling convention, symbol `log_message`.
extern fun log_message(message: &u8);

extern struct CPoint {
    x: i32,
    y: i32,
}
```

The domains are separate. An ordinary `struct` never promises C layout, `pub`
never implies C layout or an unmangled symbol, and an `extern struct` never
receives Nia field reordering. Crossing from one domain to the other is always
explicit: the compiler rejects a Nia-only representation at a C boundary
rather than adapting it.

## Stability

The C ABI boundary is the only stable binary interface. Its rules follow the C
ABI of each target and do not change between compiler versions.

The Nia ABI is unstable. Layouts, parameter passing, and symbol names described
for Nia-owned types in this document are informative: they explain what the
compiler does, but programs must not depend on them, and objects produced by
different compiler versions cannot be linked together. Within one compiler
version, every module of a program uses the same Nia ABI.

The library distribution experiment does not add a runtime-shared generic ABI.
Published native entries are closed definitions. Generic templates are checked
semantic input specialized by the client, so their implementation continues to
use the client's types, const values, layout facts, and trait witnesses. A
provider that needs runtime replacement must expose a closed entry with an
explicit descriptor contract or publish each supported closed instance.

Use `std::builtin::size[T]()`, `std::builtin::align[T]()`, and
`std::builtin::offset[T]("field")` to query a layout instead of hard-coding it.

Optimization never changes layout, ABI classification, or symbol identity. Every
optimization level produces the same sizes, alignments, field offsets,
parameter and return passing, static data layout, and symbol names. Neither
does the CPU level: vectors are passed the same way at every level (see
[SIMD Vectors](#simd-vectors)).

## Target Data Model

Layout is computed from the target, never from the host. Nia has no C `long`
type, so the difference between the LP64 (Linux, macOS) and LLP64 (Windows)
C data models does not affect any Nia type; it only affects how C's `long`
maps to Nia (see [C type mapping](../guides/c-interop.md#c-and-nia-type-mapping)).

| Target | C data model | Pointer and `usize` | `i64`/`u64`/`f64` alignment |
| --- | --- | --- | --- |
| `x86_64-unknown-linux` | LP64 | 8 bytes | 8 |
| `aarch64-unknown-linux` | LP64 | 8 bytes | 8 |
| `x86_64-apple-macos` | LP64 | 8 bytes | 8 |
| `aarch64-apple-macos` | LP64 | 8 bytes | 8 |
| `x86_64-pc-windows-msvc` | LLP64 | 8 bytes | 8 |
| `aarch64-pc-windows-msvc` | LLP64 | 8 bytes | 8 |
| `x86-unknown-linux` | ILP32 (System V i386) | 4 bytes | 4 |

Nia-owned and `extern` aggregates use the same primitive alignments, so a
scalar has the same placement in both.

## Primitives

| Type | Size | Alignment |
| --- | --- | --- |
| `i8`, `u8`, `bool` | 1 | 1 |
| `i16`, `u16` | 2 | 2 |
| `i32`, `u32`, `f32`, `char` | 4 | 4 |
| `i64`, `u64`, `f64` | 8 | 8, or 4 on `x86-unknown-linux` |
| `i128`, `u128` | 16 | 16 |
| `isize`, `usize` | pointer size | pointer alignment |
| `()` | 0 | 1 |

`()` is a zero-sized type (ZST) with one value. `never` has no values and no
layout that a program can query.
Function items (a function name used as a value before `&` is applied) are also
zero-sized.

Crosses the C boundary: integers and floats yes; `bool` and `char` no (use an
integer type); `i128`/`u128` yes except on `x86-unknown-linux`, whose C ABI has
no 128-bit integer; `()` only as a return type; `never` no.

## Pointers

Every thin pointer is one pointer-sized scalar:

```text
&T  &mut T  ^T  ^mut T  &opaque  &mut opaque  ^opaque  ^mut opaque
```

`&opaque` erases the pointee type; it cannot be dereferenced, and erasure is
an explicit cast (`&value as &opaque`). The null pointer is written as a cast
from zero, such as `0usize as &u8`.

Volatile pointers `^T` and `^mut T` have the same representation as ordinary
pointers. Volatility is a property of each access: loads and stores through
them are volatile memory operations. It does not change size, alignment, or
parameter passing.

Crosses the C boundary: yes, including volatile pointers. The compiler does not
inspect the pointee, so a pointer to a Nia-owned type is accepted; it is only
meaningful if the C side treats it as an opaque handle.

## Function Pointers

Function pointers are pointer-sized scalars. The calling convention is part of
the type:

| Type | Produced by | Convention |
| --- | --- | --- |
| `&fun(A) R` | an ordinary function, method, payload enum variant, or closure without captures, where this type is expected or through `&` | Nia |
| `&extern fun(A) R` | an `extern fun`, where this type is expected or through `&` | target C |

A function pointer type consists of its parameter types, return type, variadic
marker, and convention. Functions marked `@[trackCaller]` cannot be converted to
function pointers.

Crosses the C boundary: `&extern fun(...)` yes; `&fun(...)` no; variadic function
pointer types no (declare the variadic function directly with `extern fun`).

## Callable Views And Closures

A closure value is an anonymous closure state whose fields are its captured
values, laid out in capture order. `Fun(A) R` is unsized and has no value
layout.

`&Fun(A) R` and `&mut Fun(A) R` are two-word, non-owning views:

```text
callable view = { state pointer, entry pointer }
```

Both words are pointer-sized, so a view is 16 bytes with 8-byte alignment on a
64-bit target. A view never allocates, frees, or extends the lifetime of the
closure state. A pointer to a view, such as `&mut &Fun(i32) i32`, is a thin
pointer to the 16-byte view.

Crosses the C boundary: no. Pass an `&extern fun(...)` together with an explicit
context pointer instead.

## Arrays

`[T; N]` stores `N` elements contiguously:

```text
size  = N * size(T)
align = align(T)
```

Arrays of zero-sized elements have size 0.

Crosses the C boundary: not by value. Arrays are allowed as `extern struct`
fields and as the type of an `extern static`, where C stores them the same way;
pass a pointer to the first element (`array.ptr()`) as a parameter.

## Slices

`&[T]` and `&mut [T]` are two-word descriptors:

```text
slice = { pointer to first element, usize element count }
```

A slice is 16 bytes with 8-byte alignment on a 64-bit target. The fields are
not source-level members; use `.ptr()` and `.len()`.

Trait object pointers (`&Trait`) are also two words: a data pointer and a
vtable pointer.

Crosses the C boundary: no. Pass `slice.ptr()` and `slice.len()` as separate
arguments.

## Optionals And Error Unions

Optionals and error unions are tagged aggregates: a one-byte tag followed by
payload storage aligned for the largest payload.

```text
?T   = { tag: u8, payload: T }
E!T  = { tag: u8, payload: storage for E or T }
```

There is no null-pointer niche: `?&T` is a tag plus a pointer (16 bytes on a
64-bit target), not a nullable pointer.

Crosses the C boundary: no. A nullable C pointer is an ordinary pointer that
is compared with `0usize as &T`.

## Structs

An ordinary `struct` uses Nia layout. Source field order is the declaration
order used by names, initializers, and diagnostics; physical order is chosen by
the compiler. The algorithm is informative and may change:

```text
sort fields by:
  1. descending alignment
  2. descending size
  3. ascending declaration index
place fields in that order with alignment padding;
round the size up to the largest field alignment
```

For example, `struct Mixed { a: u8, b: i64, c: u8 }` places `b` at offset 0,
`a` at 8, and `c` at 9, for a size of 16 on 64-bit targets (12 on
`x86-unknown-linux`, where `i64` is 4-byte aligned). Tuple structs and tuples keep
declaration order.

An `extern struct` uses C layout: fields stay in declaration order, each
aligned to its C alignment, with the size rounded up to the largest field
alignment. The same fields declared as `extern struct CMixed` have offsets 0,
8, and 16 and a size of 24 on x86_64. There is no packed or over-aligned
struct form.

`extern struct` fields must themselves be C-compatible: integers, floats,
pointers, `&extern fun(...)`, nested `extern struct` values, and fixed-length
arrays of those.

Crosses the C boundary: `extern struct` yes, by value or by pointer; ordinary
`struct` and tuples no by value.

### Empty Structs And Zero-Sized Fields

An empty struct is a ZST with size 0 and alignment 1. Zero-sized fields
consume no bytes, and a struct whose fields are all zero-sized is itself
zero-sized.

Crosses the C boundary: no; an empty aggregate has no portable C
representation.

## Unions

Unions are untagged. Every field is at offset 0:

```text
size  = max(size(field)) rounded up to align
align = max(align(field))
```

Empty unions are not part of Nia. `extern union` uses the C union layout of
the target, which is the same rule.

Crosses the C boundary: not by value, including `extern union`. Pass a pointer
to an `extern union`.

## Enums

A unit-only enum is represented exactly as its backing integer type (`u8` if
none is written). A payload-bearing enum is a tagged aggregate: the backing
integer tag followed by payload storage aligned for the largest variant, with
each variant's fields in declaration order.

A payload variant used as a function pointer, such as `Event::Data` where a
`&fun(i32) Event` is expected, is an ordinary `&fun(...)` pointer whose
parameters are the payload fields.

Crosses the C boundary: no. Pass the backing integer and convert explicitly.

## SIMD Vectors

A vector type such as `u8x16` stores its lanes at their native bit width;
boolean mask lanes use one bit each. The store width is the total lane width
rounded up to whole bytes; alignment is the next power of two of that width,
and the size is the store width rounded up to the alignment. `u8x16` is 16
bytes and `boolx16` is 2 bytes.

Vector parameters and results of Nia functions are passed independently of the
build CPU level. On x86_64 and AArch64, a vector that occupies at most 16 bytes
in registers is passed directly; a wider vector is passed as the address of a
caller-owned copy, and returned through a hidden result pointer. A `boolxN`
mask occupies one byte per lane in registers, although it is bit-packed in
memory, so a mask of more than 16 lanes uses an address. On
`x86-unknown-linux`, every vector uses an address because its baseline does
not guarantee SIMD registers. Inside a function, vector operations still work
on vector values.

Crosses the C boundary: not by value. Pass a pointer.

## The C ABI Boundary

Every `extern fun` declaration or definition, `extern static`, and
`extern struct` field is a C ABI boundary. The compiler validates each type at
the boundary and rejects anything without a C representation:

| At the boundary | Status | Use instead |
| --- | --- | --- |
| integers, `f32`, `f64` | allowed | |
| `i128`/`u128` on `x86-unknown-linux` | rejected | two 64-bit integers |
| pointers, volatile pointers, `&opaque` | allowed | |
| `&extern fun(...)` | allowed | |
| `extern struct` by value | allowed | |
| `()` return | allowed | |
| `()` parameter, tuples | rejected | `extern struct` or pointer |
| `bool` | rejected | `u8` or `i32` |
| `char` | rejected | `u32` |
| `never` return | rejected | `()` |
| ordinary or empty `struct` by value | rejected | `extern struct` or pointer |
| union by value, including `extern union` | rejected | pointer to `extern union` |
| enum by value | rejected | backing integer |
| array by value (outside a struct field or `extern static`) | rejected | pointer to first element |
| slice, trait object, callable view | rejected | pointer plus length or context |
| optional, error union, range | rejected | explicit `extern struct` |
| SIMD vector by value | rejected | pointer |
| `&fun(...)` (Nia convention) | rejected | `&extern fun(...)` |
| variadic function pointer type | rejected | direct `extern fun` declaration |
| generic `extern fun` | rejected | concrete signatures |
| variadic `extern fun` with a body | rejected | bodyless declaration |
| variadic `extern fun` without a fixed parameter | rejected | add a fixed parameter |
| `extern fun` inside `extend` (method) | rejected | free function |
| `extern static` without a type | rejected | write the type |

### Calling Conventions

Every C boundary uses the C calling convention of the artifact target, as clang
implements it:

| Target | Convention |
| --- | --- |
| `x86_64-unknown-linux`, `x86_64-apple-macos` | System V AMD64 |
| `x86-unknown-linux` | System V i386 |
| `x86_64-pc-windows-msvc` | Microsoft x64 |
| `aarch64-unknown-linux` | AAPCS64 |
| `aarch64-apple-macos` | Apple arm64 (AAPCS64 variant) |
| `aarch64-pc-windows-msvc` | Windows ARM64 (AAPCS64 variant; fixed-parameter functions) |

The convention classifies each argument and the result from its C byte layout.
Small aggregates travel in registers, larger ones by hidden pointer, and small
integers receive the sign or zero extension the convention requires. Calls,
declarations, and `extern fun` definitions use one classification, so both
sides of a boundary agree.

Arguments beyond the fixed parameters of a variadic declaration receive C's
default argument promotions: integers narrower than 32 bits widen to 32 bits
with the extension of their own signedness, and `f32` widens to `f64`.

### External Definitions

An external definition is an `extern fun` with a body or an `extern static`
with an initializer. Every external definition in a module of the program is
present in what the program is compiled into, even when no Nia code uses it,
because users Nia cannot see may use it by name: C or assembly linked into the
same image, a linker script, or the calls generated code makes to
[support routines](#compiler-support-routines). `pub` plays no part: it
controls which Nia modules can name the item, not whether it exists. Any other
function or static is present only when the program uses it. Objects mark
external definitions as retained, so a link that drops unreferenced sections
keeps them: as `SHF_GNU_RETAIN` sections on ELF, `/INCLUDE` directives on
COFF, and no-dead-strip symbols on Mach-O.

A program's modules are those it loads: the root module, the children it
declares, and the modules its `using` declarations import. Importing a module
that has external definitions brings them into the program even when no path
names the module, so such an import is never reported as unused.

One external symbol is either code or data, defined at most once in the
program. Its declarations may appear in several modules, and a module may both
define a symbol and declare it under another Nia name with
`@[linkName("...")]`; all of them then refer to the one definition. Within a
module, every declaration of one symbol must lower to the same C type.

`@[section("name")]` on an external definition places it in the named section
of the object file instead of the default one, for a linker script or the
linker's `__start_`/`__stop_` symbols to collect, as with a table of interrupt
vectors. The name is passed to the object file unchanged. On Mach-O targets a
section is named `segment,section`, such as `__DATA,__vectors`, each part at
most 16 bytes; any other form is an error. Placing a definition in a section
does not change whether it is present: every external definition already is.

A freestanding executable links the toolchain runtime, which exports the
platform entry symbol (`_start`, or `main` on macOS); defining the same
external symbol in the program is a duplicate definition. Bare compilation
omits executable startup. A bare program may export any entry symbol its
link configuration names. A published shared library exports its query
entry and supplies no process entry.

## Static Data

Top-level `static` and `static mut` declarations use the representation of
their type. Struct initializers are written in source order and stored in
physical order; padding is not addressable. A zero-sized static needs no
storage.

`extern static` and `extern static mut` without an initializer declare data
defined elsewhere, under the source name or `@[linkName("...")]`. With an
initializer they define it, under the source name or
`@[exportName("...")]`, initialized like any static. Their type must be written
and must be C-compatible. A definition without `mut` is read-only data, which C
code must not write either.

## Symbols

| Item | Symbol |
| --- | --- |
| function, method, global | internal Nia name |
| generic function or method instance | internal Nia name including the type arguments |
| bodyless `extern fun`, `extern static` without an initializer | the source name, or `@[linkName("...")]` |
| `extern fun` with a body, `extern static` with an initializer | the source name, or `@[exportName("...")]` |

Internal Nia names are deterministic for a given compiler version and contain
no version, layout, or calling-convention information. Their format is not part
of the language. There is no attribute that gives an ordinary function a C
name; write an `extern fun` definition instead.

Only `extern` symbols are visible outside the linked image. Every internal
symbol, including generic instances, closure entries, and vtables, has hidden
visibility: it links between the objects of one program but is never exported
from a shared object or preempted. A program's external interface is therefore
exactly its `extern` items.

Objects use the platform's position-independent code model on Linux and macOS,
so Nia objects link into position-independent executables and shared objects
without text relocations.

Objects give every function and every data object a section of its own, and an
executable keeps only the sections that its entry symbol and its
[external definitions](#external-definitions) reach: Nia links with
`--gc-sections` on ELF, `/OPT:REF` on COFF, and `-dead_strip` on Mach-O.
Code and data that the program compiles but never reaches, such as a function
whose only call the optimizer removed, are not in the executable. The link
does not fold identical functions into one. The Windows DLL linker follows
the same rule. Two distinct provider functions retain distinct addresses
in a query table even when their machine code is identical. The addresses
are local to the loaded image and can change across loads.

### Compiler Support Routines

Generated code calls a few routines by their C and compiler-rt names:
`memcpy`, `memmove`, and `memset` for large copies and fills, the routine that
zeroes memory on macOS (`bzero` on `aarch64-apple-macos`, `__bzero` on
`x86_64-apple-macos`), helpers for wide integer arithmetic and conversions,
and the MSVC `_fltused` marker. Every program's objects include one more
object, of its own, that defines the routines the program needs, with C
semantics.

These names belong to the platform, so the definitions give way. Any other
definition of the same name in the link takes precedence, whether it comes
from an object, a static library such as a C runtime, or the support routines
of another Nia program linked into the same image; none of these is a
duplicate definition. The routines are never exported:

- On ELF and Mach-O targets they are weak, hidden definitions of the names
  themselves.
- On COFF targets they are defined as `__nia_<name>`, in a COMDAT that keeps
  any one copy, and every object Nia emits directs the linker with
  `/alternatename:<name>=__nia_<name>` to use them only when the link defines
  no `<name>`.

Nia code may call a support routine through a bodyless `extern fun`
declaration, as C code linked into the image may. A program may also define
one itself as an `extern fun` with the routine's C semantics, in any of its
modules (see [External Definitions](#external-definitions)); that definition
takes precedence like any other. It must have the signature generated code
calls the routine with on the target; a definition whose signature lowers
differently is an error. `_fltused` is data, not a routine: a program defines
it with an `extern static` of type `i32`, and defining it with a function, or
a routine with a static, is an error. As in C, the definition must not itself copy or fill
enough memory that the compiler calls the routine being defined.

### Stack Probes

The Windows x86-64 and ARM64 backends can generate calls to `__chkstk`
for large stack frames. Each Nia executable or published DLL supplies its
own target-specific implementation. An archive can carry an unresolved
reference, which the final link must satisfy. The probe uses a special
register convention and is private to the image. It is never a callable
slot in the library query.

### Trap Reports

A debug build of an executable reports each failed runtime check (see
[Unchecked Operations And Traps](language.md#unchecked-operations-and-traps))
through the runtime routine `__nia_trap`, which writes the report and traps:

```c
void __nia_trap(const SourceLocation *location, uint32_t info, uint32_t lane,
                uint64_t lhs_low, uint64_t lhs_high,
                uint64_t rhs_low, uint64_t rhs_high);   /* never returns */
```

`location` has the layout of `std::SourceLocation`. `info` holds the cause in
bits 0-7, the lane type's width class in bits 8-11 (8, 16, 32, 64, 128 bits,
pointer width, `bool`), whether the lane type is signed in bit 12, whether
the left and the right operand are signed in bits 13 and 31, and the lane
count of a vector operation in bits 16-30 (0 for a scalar). `lane` is the
first failing lane of a vector operation. Each operand is passed zero- or
sign-extended to 128 bits, as low and high halves. The symbol belongs to the
Nia runtime; release code, separately compiled objects and libraries, and
bare programs do not reference it.

## Inline Assembly

Inline assembly operands use the ABI representation of their types. The operand
rules are in [`std::builtin::asm`](builtins.md#inline-assembly).
